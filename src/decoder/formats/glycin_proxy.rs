// Copyright (c) 2023-2026 Sophie Herold
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <http://www.gnu.org/licenses/>.
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Decode using glycin

use std::sync::Arc;

use gtk::prelude::*;
use tracing::Instrument;

use super::*;
use crate::decoder::tiling::{self, SharedFrameBuffer};
use crate::deps::*;
use crate::metadata::Metadata;

/// Max number of frames kept in buffer for animations
pub const FRAME_BUFFER: usize = 10;

/// Max decoded byte budget for buffered animation frames (128 MiB)
const ANIMATION_BYTE_BUDGET: usize = 128 * 1024 * 1024;

/// Max side length for a single GPU texture before slicing into tiles
const MAX_SINGLE_TEXTURE_SIDE: u32 = 4096;

/// Tile size when slicing huge raster images
const RASTER_TILE_SIZE: u32 = 2048;

const fn memory_format_bytes(format: glycin::MemoryFormat) -> usize {
    match format {
        glycin::MemoryFormat::G8 => 1,
        glycin::MemoryFormat::G8a8Premultiplied
        | glycin::MemoryFormat::G8a8
        | glycin::MemoryFormat::G16 => 2,
        glycin::MemoryFormat::R8g8b8 | glycin::MemoryFormat::B8g8r8 => 3,
        glycin::MemoryFormat::B8g8r8a8Premultiplied
        | glycin::MemoryFormat::A8r8g8b8Premultiplied
        | glycin::MemoryFormat::R8g8b8a8Premultiplied
        | glycin::MemoryFormat::B8g8r8a8
        | glycin::MemoryFormat::A8r8g8b8
        | glycin::MemoryFormat::R8g8b8a8
        | glycin::MemoryFormat::A8b8g8r8
        | glycin::MemoryFormat::G16a16Premultiplied
        | glycin::MemoryFormat::G16a16 => 4,
        glycin::MemoryFormat::R16g16b16 | glycin::MemoryFormat::R16g16b16Float => 6,
        glycin::MemoryFormat::R16g16b16a16Premultiplied
        | glycin::MemoryFormat::R16g16b16a16
        | glycin::MemoryFormat::R16g16b16a16Float => 8,
        glycin::MemoryFormat::R32g32b32Float => 12,
        glycin::MemoryFormat::R32g32b32a32FloatPremultiplied
        | glycin::MemoryFormat::R32g32b32a32Float => 16,
    }
}

fn gdk_color_state(color_state: &glycin::ColorState) -> gdk::ColorState {
    match color_state {
        glycin::ColorState::Srgb => gdk::ColorState::srgb(),
        glycin::ColorState::Cicp(cicp) => {
            let cicp_params = gdk::CicpParams::new();
            cicp_params.set_color_primaries(u8::from(cicp.color_primaries).into());
            cicp_params.set_transfer_function(u8::from(cicp.transfer_characteristics).into());
            cicp_params.set_matrix_coefficients(u8::from(cicp.matrix_coefficients).into());

            let range = match cicp.video_full_range_flag {
                gufo::common::cicp::VideoRangeFlag::Full => gdk::CicpRange::Full,
                gufo::common::cicp::VideoRangeFlag::Narrow => gdk::CicpRange::Narrow,
            };
            cicp_params.set_range(range);

            cicp_params.build_color_state().unwrap_or_else(|err| {
                tracing::warn!("Unsupported CICP color state: {err}");
                gdk::ColorState::srgb()
            })
        }
        _ => {
            tracing::warn!("Unsupported color state: {color_state:?}");
            gdk::ColorState::srgb()
        }
    }
}

struct PreparedTile {
    position: tiling::Coordinates,
    width: i32,
    height: i32,
    stride: usize,
    bytes: glib::Bytes,
}

async fn frame_to_tiles(
    frame: glycin::Frame,
    cancellable: &gio::Cancellable,
) -> Result<Vec<tiling::Tile>, glycin::Error> {
    let width = frame.width();
    let height = frame.height();

    if width <= MAX_SINGLE_TEXTURE_SIDE && height <= MAX_SINGLE_TEXTURE_SIDE {
        return Ok(vec![tiling::Tile {
            position: (0, 0),
            zoom_level: tiling::zoom_to_level(1.),
            bleed: 0,
            texture: frame.texture(),
        }]);
    }

    let memory_format = frame.memory_format();
    let frame_color_state = frame.color_state().clone();
    let bpp = memory_format_bytes(memory_format);
    let src_stride = frame.stride() as usize;
    let src_bytes = frame.buf_bytes();
    drop(frame);

    let cancellable_ = cancellable.clone();
    let prepared_tiles = gio::spawn_blocking(move || -> Result<Vec<PreparedTile>, glycin::Error> {
        let cols = width.div_ceil(RASTER_TILE_SIZE) as usize;
        let rows = height.div_ceil(RASTER_TILE_SIZE) as usize;
        let mut prepared = Vec::with_capacity(cols.saturating_mul(rows));

        let mut y = 0u32;
        while y < height {
            let tile_h = (height - y).min(RASTER_TILE_SIZE);
            if tile_h == 0 {
                break;
            }
            let mut x = 0u32;
            while x < width {
                if cancellable_.is_cancelled() {
                    return Ok(Vec::new());
                }

                let tile_w = (width - x).min(RASTER_TILE_SIZE);
                if tile_w == 0 {
                    break;
                }
                let Some(row_offset) = (y as usize).checked_mul(src_stride) else {
                    return Err(glycin::Error::other("Source row offset overflow"));
                };
                let Some(col_offset) = (x as usize).checked_mul(bpp) else {
                    return Err(glycin::Error::other("Source column offset overflow"));
                };
                let Some(start) = row_offset.checked_add(col_offset) else {
                    return Err(glycin::Error::other("Source offset overflow"));
                };
                let Some(tile_row_bytes) = (tile_w as usize).checked_mul(bpp) else {
                    return Err(glycin::Error::other("Tile row size overflow"));
                };
                let Some(slice_len) = (tile_h as usize - 1)
                    .checked_mul(src_stride)
                    .and_then(|rows| rows.checked_add(tile_row_bytes))
                else {
                    return Err(glycin::Error::other("Slice length overflow"));
                };

                let (tile_bytes, tile_stride) = match start.checked_add(slice_len) {
                    Some(end) if src_stride >= tile_row_bytes && end <= src_bytes.len() => {
                        (glib::Bytes::from_bytes(&src_bytes, start..end), src_stride)
                    }
                    _ => {
                        let Some(total_bytes) = tile_row_bytes.checked_mul(tile_h as usize) else {
                            return Err(glycin::Error::other("Tile buffer size overflow"));
                        };
                        let mut tile_buf = vec![0u8; total_bytes];
                        let src: &[u8] = src_bytes.as_ref();

                        for row in 0..tile_h as usize {
                            let Some(src_offset) = (y as usize + row)
                                .checked_mul(src_stride)
                                .and_then(|r| r.checked_add(col_offset))
                            else {
                                return Err(glycin::Error::other("Source offset overflow"));
                            };
                            let Some(src_end) = src_offset.checked_add(tile_row_bytes) else {
                                return Err(glycin::Error::other("Source end offset overflow"));
                            };
                            let Some(row_slice) = src.get(src_offset..src_end) else {
                                return Err(glycin::Error::other(
                                    "Frame buffer shorter than expected while slicing raster tile",
                                ));
                            };
                            let dst_offset = row * tile_row_bytes;
                            tile_buf[dst_offset..dst_offset + tile_row_bytes]
                                .copy_from_slice(row_slice);
                        }

                        (glib::Bytes::from_owned(tile_buf), tile_row_bytes)
                    }
                };

                prepared.push(PreparedTile {
                    position: (x, y),
                    width: tile_w as i32,
                    height: tile_h as i32,
                    stride: tile_stride,
                    bytes: tile_bytes,
                });

                x += tile_w;
            }
            y += tile_h;
        }

        Ok(prepared)
    })
    .await
    .map_err(|_| glycin::Error::other("Raster tile preparation task panicked"))??;

    if cancellable.is_cancelled() {
        return Ok(Vec::new());
    }

    let gdk_format = glycin::gdk_memory_format(memory_format);
    let color_state = gdk_color_state(&frame_color_state);
    let zoom_level = tiling::zoom_to_level(1.);
    let tiles = prepared_tiles
        .into_iter()
        .map(|prepared| {
            let texture = gdk::MemoryTextureBuilder::new()
                .set_bytes(Some(&prepared.bytes))
                .set_width(prepared.width)
                .set_height(prepared.height)
                .set_stride(prepared.stride)
                .set_format(gdk_format)
                .set_color_state(&color_state)
                .build();

            tiling::Tile {
                position: prepared.position,
                zoom_level,
                bleed: 0,
                texture,
            }
        })
        .collect();

    Ok(tiles)
}

#[derive(Debug)]
pub struct Glycin {
    cancellable: gio::Cancellable,
    next_frame_send: async_channel::Sender<()>,
}

impl Drop for Glycin {
    fn drop(&mut self) {
        self.cancellable.cancel();
    }
}

impl Glycin {
    pub fn new(
        mut image: glycin::Image,
        updater: UpdateSender,
        tiles: Arc<SharedFrameBuffer>,
        still: bool,
    ) -> Self {
        let cancellable = image.cancellable();
        let cancellable_ = cancellable.clone();

        let (next_frame_send, next_frame_recv) = async_channel::bounded(1);

        let span = tracing::debug_span!(
            "proxy",
            image = image
                .file()
                .and_then(|x| x.basename())
                .map(|x| x.display().to_string())
        );
        updater.clone().spawn_error_handled(
            async move {
                let mut metadata: Metadata = Metadata::default();
                metadata.set_image_info(image.details().clone());
                metadata.set_mime_type(image.mime_type().to_string());
                updater.send(DecoderUpdate::Metadata(Box::new(metadata)));

                let dimensions = (image.details().width(), image.details().height());
                tiles.set_original_dimensions(dimensions);

                let frame = match image.next_frame().await {
                    Ok(frame) => frame,
                    Err(err) if cancellable_.is_cancelled() || err.is_cancelled() => return Ok(()),
                    Err(err) => return Err(err),
                };

                let mut metadata: Metadata = Metadata::default();
                metadata.set_frame_metadata(&frame);
                updater.send(DecoderUpdate::Metadata(Box::new(metadata)));

                let frame_dimensions = (frame.width(), frame.height());
                tiles.set_original_dimensions(frame_dimensions);

                if still || frame.delay().is_none() {
                    drop(image);
                    let frame_tiles = frame_to_tiles(frame, &cancellable_).await?;
                    if cancellable_.is_cancelled() {
                        return Ok(());
                    }

                    tiles.push_tiles(frame_tiles);
                    return Ok(());
                }

                let delay = frame.delay().expect("checked above");
                let frame_bytes = (frame.stride() as usize)
                    .saturating_mul(frame.height() as usize)
                    .max(1);
                let max_frames = (ANIMATION_BYTE_BUDGET / frame_bytes).clamp(2, FRAME_BUFFER);

                let frame_tiles = frame_to_tiles(frame, &cancellable_).await?;
                if cancellable_.is_cancelled() {
                    return Ok(());
                }

                tiles.push_frame_tiles(frame_tiles, frame_dimensions, delay);
                updater.send(DecoderUpdate::Redraw);
                updater.send(DecoderUpdate::Animated);

                loop {
                    if cancellable_.is_cancelled() {
                        return Ok(());
                    }

                    let recv_res = {
                        let mut cancel_fut = std::pin::pin!(cancellable_.future());
                        let mut recv_fut = std::pin::pin!(next_frame_recv.recv());
                        std::future::poll_fn(|cx| {
                            if cancel_fut.as_mut().poll(cx).is_ready() {
                                return std::task::Poll::Ready(None);
                            }
                            if let std::task::Poll::Ready(res) = recv_fut.as_mut().poll(cx) {
                                return std::task::Poll::Ready(Some(res));
                            }
                            std::task::Poll::Pending
                        })
                        .await
                    };

                    match recv_res {
                        None | Some(Err(_)) => {
                            tracing::debug!("Animation handler gone");
                            return Ok(());
                        }
                        Some(Ok(())) => {}
                    }

                    while tiles.n_frames() < max_frames {
                        let frame = match image.next_frame().await {
                            Ok(frame) => frame,
                            Err(err)
                                if cancellable_.is_cancelled()
                                    || err.is_cancelled()
                                    || err.has_no_more_frames() =>
                            {
                                return Ok(());
                            }
                            Err(err) => return Err(err),
                        };

                        let frame_dimensions = (frame.width(), frame.height());
                        let frame_delay = frame.delay().unwrap_or(delay);
                        let frame_tiles = frame_to_tiles(frame, &cancellable_).await?;
                        if cancellable_.is_cancelled() {
                            return Ok(());
                        }

                        tiles.push_frame_tiles(frame_tiles, frame_dimensions, frame_delay);
                    }
                }
            }
            .instrument(span),
        );

        Self {
            cancellable,
            next_frame_send,
        }
    }

    pub fn fill_frame_buffer(&self) {
        let _result = self.next_frame_send.try_send(());
    }
}
