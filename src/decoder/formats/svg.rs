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

//! Decode using librsvg

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_channel as mpsc;
use gtk::prelude::*;

use super::*;
use crate::decoder::TileRequest;
use crate::decoder::tiling::SharedFrameBuffer;
use crate::deps::*;
use crate::metadata::Metadata;

/// Current librsvg limit on maximum dimensions. See
/// <https://gitlab.gnome.org/GNOME/librsvg/-/issues/938>
pub const RSVG_MAX_SIZE: u32 = 32_767;

#[derive(Debug)]
pub struct Svg {
    wakeup: mpsc::Sender<()>,
    current_request: Arc<std::sync::RwLock<Request>>,
    request_gen: Arc<AtomicU64>,
    cancellable: gio::Cancellable,
}

#[derive(Default, Debug, Clone)]
enum Request {
    #[default]
    None,
    Tile(TileRequest),
}

async fn wait_for_request_change(
    wakeup_resv: &mpsc::Receiver<()>,
    request_gen: &AtomicU64,
    active_gen: u64,
) {
    loop {
        if request_gen.load(Ordering::Acquire) != active_gen {
            return;
        }
        if wakeup_resv.recv().await.is_err() {
            return;
        }
    }
}

impl Drop for Svg {
    fn drop(&mut self) {
        self.cancellable.cancel();
        let _ = self.wakeup.try_send(());
    }
}

impl Svg {
    pub fn new(
        mut image: glycin::Image,
        updater: UpdateSender,
        tiles: Arc<SharedFrameBuffer>,
    ) -> Self {
        let current_request: Arc<std::sync::RwLock<Request>> = Default::default();
        let request_store = current_request.clone();
        let request_gen = Arc::new(AtomicU64::new(0));
        let request_gen_ = request_gen.clone();
        let cancellable = image.cancellable();
        let cancellable_ = cancellable.clone();
        let (wakeup, wakeup_resv) = mpsc::bounded(1);

        updater.clone().spawn_error_handled(async move {
            let mut metadata: Metadata = Metadata::default();
            metadata.set_image_info(image.details().clone());
            metadata.set_mime_type(image.mime_type().to_string());
            updater.send(DecoderUpdate::Metadata(Box::new(metadata)));

            tiles.set_original_dimensions((image.details().width(), image.details().height()));

            let mut is_first_frame = true;

            loop {
                let (tile_request, active_gen) = {
                    let mut request = request_store.write().unwrap_or_else(|e| e.into_inner());
                    let value = request.clone();
                    *request = Request::None;
                    let current_gen = request_gen_.load(Ordering::Acquire);
                    (value, current_gen)
                };

                if cancellable.is_cancelled() {
                    tracing::debug!("Terminating SVG decoder thread");
                    break;
                }

                match tile_request {
                    Request::None => {
                        let cancelled = {
                            let mut cancel_fut = std::pin::pin!(cancellable.future());
                            let mut recv_fut = std::pin::pin!(wakeup_resv.recv());
                            std::future::poll_fn(|cx| {
                                if cancel_fut.as_mut().poll(cx).is_ready() {
                                    return std::task::Poll::Ready(true);
                                }
                                match recv_fut.as_mut().poll(cx) {
                                    std::task::Poll::Ready(Ok(())) => std::task::Poll::Ready(false),
                                    std::task::Poll::Ready(Err(_)) => std::task::Poll::Ready(true),
                                    std::task::Poll::Pending => std::task::Poll::Pending,
                                }
                            })
                            .await
                        };
                        if cancelled {
                            tracing::debug!("Terminating SVG decoder thread");
                            break;
                        }
                    }

                    Request::Tile(tile_request) => {
                        let tiling = tiles
                            .get_layer_tiling_or_default(tile_request.zoom, tile_request.viewport);

                        let relevant_tiles = tiling.relevant_tiles(&tile_request.area);

                        for tile_instructions in relevant_tiles {
                            if cancellable.is_cancelled()
                                || request_gen_.load(Ordering::Acquire) != active_gen
                            {
                                break;
                            }

                            if tiles
                                .load()
                                .contains(tile_request.zoom, tile_instructions.coordinates)
                            {
                                continue;
                            }

                            let (total_width, total_height) =
                                tile_instructions.tiling.scaled_dimensions();
                            if total_width == 0 || total_height == 0 {
                                continue;
                            }
                            let area = tile_instructions.area_with_bleed();
                            if !area.x().is_finite()
                                || !area.y().is_finite()
                                || !area.width().is_finite()
                                || !area.height().is_finite()
                            {
                                continue;
                            }

                            let clip_x = (area.x().floor().max(0.) as u32)
                                .min(total_width.saturating_sub(1));
                            let clip_y = (area.y().floor().max(0.) as u32)
                                .min(total_height.saturating_sub(1));
                            let max_w = (total_width - clip_x).max(1);
                            let max_h = (total_height - clip_y).max(1);
                            let clip_w = (area.width().ceil().max(1.) as u32).clamp(1, max_w);
                            let clip_h = (area.height().ceil().max(1.) as u32).clamp(1, max_h);

                            let frame_request = glycin::FrameRequest::new()
                                .scale(total_width, total_height)
                                .clip(clip_x, clip_y, clip_w, clip_h);

                            let frame_result = {
                                let mut cancel_fut = std::pin::pin!(cancellable.future());
                                let mut req_fut = std::pin::pin!(wait_for_request_change(
                                    &wakeup_resv,
                                    &request_gen_,
                                    active_gen,
                                ));
                                let mut frame_fut =
                                    std::pin::pin!(image.specific_frame(frame_request));

                                std::future::poll_fn(|cx| {
                                    if cancel_fut.as_mut().poll(cx).is_ready() {
                                        return std::task::Poll::Ready(None);
                                    }
                                    if req_fut.as_mut().poll(cx).is_ready() {
                                        return std::task::Poll::Ready(None);
                                    }
                                    if let std::task::Poll::Ready(res) = frame_fut.as_mut().poll(cx)
                                    {
                                        return std::task::Poll::Ready(Some(res));
                                    }
                                    std::task::Poll::Pending
                                })
                                .await
                            };

                            let Some(frame_result) = frame_result else {
                                break;
                            };

                            if cancellable.is_cancelled()
                                || request_gen_.load(Ordering::Acquire) != active_gen
                            {
                                break;
                            }

                            match frame_result {
                                Ok(frame) => {
                                    if is_first_frame {
                                        is_first_frame = false;

                                        let mut metadata: Metadata = Metadata::default();
                                        metadata.set_frame_metadata(&frame);

                                        updater.send(DecoderUpdate::Metadata(Box::new(metadata)));
                                    }

                                    let position = (
                                        tile_instructions.area.x() as u32,
                                        tile_instructions.area.y() as u32,
                                    );

                                    tiles.push_tile(tiling, position, frame.texture());
                                }
                                Err(err) => {
                                    if !err.is_cancelled() && !cancellable.is_cancelled() {
                                        updater.send_error(err);
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            Ok(())
        });

        Self {
            wakeup,
            current_request,
            request_gen,
            cancellable: cancellable_,
        }
    }

    pub fn request(&self, request: TileRequest) -> anyhow::Result<()> {
        {
            let mut current_request = self
                .current_request
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *current_request = Request::Tile(request);
            self.request_gen.fetch_add(1, Ordering::Release);
        }
        match self.wakeup.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(mpsc::TrySendError::Closed(())) => {
                anyhow::bail!("SVG wakeup channel closed")
            }
        }
    }

    pub async fn render_print(
        file: &gio::File,
        width: i32,
        height: i32,
    ) -> anyhow::Result<gdk::Texture> {
        anyhow::ensure!(
            width > 0 && height > 0,
            "Invalid SVG print dimensions: {width}x{height}"
        );

        let mut target_width = width as u64;
        let mut target_height = height as u64;
        let max_size = RSVG_MAX_SIZE as u64;

        if target_width > max_size || target_height > max_size {
            let scale = (max_size as f64 / target_width as f64)
                .min(max_size as f64 / target_height as f64);
            target_width = ((target_width as f64 * scale).round() as u64).clamp(1, max_size);
            target_height = ((target_height as f64 * scale).round() as u64).clamp(1, max_size);
        }

        #[allow(unused_mut)]
        let loader = glycin::Loader::new(file.clone());

        let mut image = loader.load().await?;
        let frame_request =
            glycin::FrameRequest::new().scale(target_width as u32, target_height as u32);
        let frame = image.specific_frame(frame_request).await?;

        Ok(frame.texture())
    }
}
