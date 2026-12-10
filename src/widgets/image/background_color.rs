// Copyright (c) 2023-2025 Sophie Herold
// Copyright (c) 2024 Maximiliano Sandoval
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

use super::*;

static SRGB_LINEAR_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let v = i as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
});

#[inline]
fn srgb_linear(v: f32) -> f32 {
    let idx = ((v.clamp(0.0, 1.0) * 255.0).round() as usize).min(255);
    SRGB_LINEAR_LUT[idx]
}

fn relative_luminance_rgb(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * srgb_linear(r) + 0.7152 * srgb_linear(g) + 0.0722 * srgb_linear(b)
}

fn download_format(format: gdk::MemoryFormat) -> gdk::MemoryFormat {
    match format {
        gdk::MemoryFormat::R8g8b8a8
        | gdk::MemoryFormat::R8g8b8a8Premultiplied
        | gdk::MemoryFormat::B8g8r8a8
        | gdk::MemoryFormat::B8g8r8a8Premultiplied => format,
        _ => gdk::MemoryFormat::R8g8b8a8,
    }
}

struct ContrastStats {
    bg_r: f32,
    bg_g: f32,
    bg_b: f32,
    bg_lum: f32,
    has_transparency: bool,
    completely_transparent: u64,
    bad_contrast: u64,
    total_pixels: u64,
}

impl ContrastStats {
    fn new(default_color: gdk::RGBA) -> Self {
        let bg_r = default_color.red();
        let bg_g = default_color.green();
        let bg_b = default_color.blue();
        Self {
            bg_r,
            bg_g,
            bg_b,
            bg_lum: relative_luminance_rgb(bg_r, bg_g, bg_b),
            has_transparency: false,
            completely_transparent: 0,
            bad_contrast: 0,
            total_pixels: 0,
        }
    }

    fn scan_pixels(
        &mut self,
        bytes: &[u8],
        width: usize,
        height: usize,
        row_stride: usize,
        step: usize,
        format: gdk::MemoryFormat,
    ) {
        let (is_bgra, is_premul) = match format {
            gdk::MemoryFormat::R8g8b8a8 => (false, false),
            gdk::MemoryFormat::R8g8b8a8Premultiplied => (false, true),
            gdk::MemoryFormat::B8g8r8a8 => (true, false),
            gdk::MemoryFormat::B8g8r8a8Premultiplied => (true, true),
            other => {
                tracing::warn!("Unexpected texture format for background guess: {other:?}");
                (false, false)
            }
        };

        let lut = &*SRGB_LINEAR_LUT;
        let step = step.max(1);
        for y in (0..height).step_by(step) {
            let Some(row_start) = y.checked_mul(row_stride) else {
                break;
            };
            let Some(row_end) = width.checked_mul(4).and_then(|w| row_start.checked_add(w)) else {
                break;
            };
            let Some(row) = bytes.get(row_start..row_end) else {
                break;
            };
            for x in (0..width).step_by(step) {
                let px = x * 4;
                let (r, g, b, a) = if is_bgra {
                    (row[px + 2], row[px + 1], row[px], row[px + 3])
                } else {
                    (row[px], row[px + 1], row[px + 2], row[px + 3])
                };

                self.total_pixels += 1;

                if a < 255 {
                    self.has_transparency = true;
                }

                if a == 0 {
                    self.completely_transparent += 1;
                } else {
                    let fg_lum = if a == 255 {
                        0.2126 * lut[r as usize] + 0.7152 * lut[g as usize] + 0.0722 * lut[b as usize]
                    } else {
                        let alpha = a as f32 / 255.;
                        let inv_alpha = 1. - alpha;
                        let (fg_r, fg_g, fg_b) = if is_premul {
                            (
                                (r as f32 / 255. + self.bg_r * inv_alpha).clamp(0., 1.),
                                (g as f32 / 255. + self.bg_g * inv_alpha).clamp(0., 1.),
                                (b as f32 / 255. + self.bg_b * inv_alpha).clamp(0., 1.),
                            )
                        } else {
                            (
                                (r as f32 / 255.) * alpha + self.bg_r * inv_alpha,
                                (g as f32 / 255.) * alpha + self.bg_g * inv_alpha,
                                (b as f32 / 255.) * alpha + self.bg_b * inv_alpha,
                            )
                        };
                        relative_luminance_rgb(fg_r, fg_g, fg_b)
                    };

                    let (l1, l2) = if self.bg_lum >= fg_lum {
                        (self.bg_lum, fg_lum)
                    } else {
                        (fg_lum, self.bg_lum)
                    };
                    let contrast = (l1 + 0.05) / (l2 + 0.05);

                    if contrast < BACKGROUND_GUESS_LOW_CONTRAST_RATIO {
                        self.bad_contrast += 1;
                    }
                }
            }
        }
    }

    fn finish(&self, default_color: gdk::RGBA, alternate_color: gdk::RGBA) -> gdk::RGBA {
        if !self.has_transparency {
            tracing::trace!("This image does not have transparency");
            return default_color;
        }

        let part_bad_contrast = if self.completely_transparent < self.total_pixels {
            self.bad_contrast as f64 / (self.total_pixels as f64 - self.completely_transparent as f64)
        } else {
            1.
        };

        tracing::trace!(
            "Total: {}, transparent: {}, bad contrast: {}",
            self.total_pixels,
            self.completely_transparent,
            self.bad_contrast
        );
        tracing::trace!("Amount bad contrast: {part_bad_contrast}");

        if part_bad_contrast > BACKGROUND_GUESS_LOW_CONTRAST_TRHESHOLD {
            alternate_color
        } else {
            default_color
        }
    }
}

enum PreparedBackgroundGuess {
    Ready(gdk::RGBA),
    Blocking(gio::JoinHandle<Option<gdk::RGBA>>),
}

impl imp::LpImage {
    /// Returns the background color that should be used with this image
    ///
    /// Returns the default color if no one has been guessed yet
    pub fn background_color(&self) -> gdk::RGBA {
        if let Some(fixed) = *self.fixed_background_color.borrow() {
            return fixed;
        }

        (*self.background_color.borrow()).unwrap_or_else(Self::default_background_color)
    }

    pub(super) fn set_background_color(&self, color: Option<gdk::RGBA>) {
        self.background_color.replace(color);
    }

    pub fn default_background_color() -> gdk::RGBA {
        if adw::StyleManager::default().is_dark() {
            BACKGROUND_COLOR_DEFAULT
        } else {
            BACKGROUND_COLOR_DEFAULT_LIGHT_MODE
        }
    }

    pub fn alternate_background_color() -> gdk::RGBA {
        if adw::StyleManager::default().is_dark() {
            BACKGROUND_COLOR_ALTERNATE
        } else {
            BACKGROUND_COLOR_ALTERNATE_LIGHT_MODE
        }
    }

    fn prepare_background_color_guess(
        &self,
        expected_load_id: u64,
    ) -> Option<PreparedBackgroundGuess> {
        if self.load_id.get() != expected_load_id || self.fixed_background_color.borrow().is_some() {
            return None;
        }

        let obj = self.obj();

        tracing::debug!("Determining background color");

        // Shortcut for formats that don't support transparency
        if !obj.metadata().is_potentially_transparent() {
            tracing::trace!("This format does not support transparency");
            return Some(PreparedBackgroundGuess::Ready(
                Self::default_background_color(),
            ));
        }

        let (width, height) = self.untransformed_dimensions();
        let max_size = i32::max(width, height);
        if max_size <= 0 {
            return None;
        }

        let frame_buffer = self.frame_buffer.load();
        if frame_buffer.is_empty() {
            return None;
        }

        // Only use max 200px size scaled image for analysis
        let zoom = f64::min(1., 201. / max_size as f64);

        // Get here because only available in main thread
        let alternate_color = Self::alternate_background_color();
        let default_color = Self::default_background_color();

        let memory_tiles: Option<Vec<(tiling::Coordinates, gdk::MemoryTexture)>> = frame_buffer
            .images
            .front()
            .and_then(|img| img.iter_tiles_rendering_priority(zoom).next())
            .and_then(|(_, tiles)| {
                if tiles.is_empty() {
                    return None;
                }
                tiles
                    .values()
                    .map(|tile| {
                        tile.texture
                            .downcast_ref::<gdk::MemoryTexture>()
                            .cloned()
                            .map(|tex| (tile.position, tex))
                    })
                    .collect()
            });

        if let Some(memory_tiles) = memory_tiles {
            let max_dim = memory_tiles
                .iter()
                .map(|((x, _), tex)| (*x as i32).saturating_add(tex.width()))
                .max()
                .unwrap_or(0)
                .max(
                    memory_tiles
                        .iter()
                        .map(|((_, y), tex)| (*y as i32).saturating_add(tex.height()))
                        .max()
                        .unwrap_or(0),
                );
            if max_dim <= 0 {
                return None;
            }
            let stride_px = (max_dim / 201).max(1) as usize;

            let handle = gio::spawn_blocking(move || {
                let mut stats = ContrastStats::new(default_color);
                for (_, tex) in memory_tiles {
                    let w = tex.width();
                    let h = tex.height();
                    if w <= 0 || h <= 0 {
                        continue;
                    }
                    let scan_format = download_format(tex.format());
                    let mut downloader = gdk::TextureDownloader::new(&tex);
                    downloader.set_format(scan_format);
                    let (bytes, row_stride) = downloader.download_bytes();
                    stats.scan_pixels(
                        bytes.as_ref(),
                        w as usize,
                        h as usize,
                        row_stride,
                        stride_px,
                        scan_format,
                    );
                }
                Some(stats.finish(default_color, alternate_color))
            });

            return Some(PreparedBackgroundGuess::Blocking(handle));
        }

        let snapshot = gtk::Snapshot::new();
        let render_options = tiling::RenderOptions {
            scaling_filter: gsk::ScalingFilter::Nearest,
            background_color: None,
            scaling: 1.,
        };
        frame_buffer.add_to_snapshot(&snapshot, zoom, &render_options, None);

        let node = snapshot.to_node()?;

        let renderer = obj.root()?.renderer()?;

        // Render the small version of the image and download to RAM
        let texture = renderer.render_texture(node, None);
        let tex_width = texture.width();
        let tex_height = texture.height();
        if tex_width <= 0 || tex_height <= 0 {
            return None;
        }
        let scan_format = download_format(texture.format());
        let mut downloader: gdk::TextureDownloader = gdk::TextureDownloader::new(&texture);
        downloader.set_format(scan_format);
        let (bytes, stride) = downloader.download_bytes();
        drop(downloader);
        drop(texture);

        let handle = gio::spawn_blocking(move || {
            let mut stats = ContrastStats::new(default_color);
            stats.scan_pixels(
                bytes.as_ref(),
                tex_width as usize,
                tex_height as usize,
                stride,
                1,
                scan_format,
            );
            Some(stats.finish(default_color, alternate_color))
        });

        Some(PreparedBackgroundGuess::Blocking(handle))
    }

    pub(super) fn spawn_background_color_guess(&self, expected_load_id: u64) {
        if self.load_id.get() != expected_load_id
            || self.bg_guess_in_flight.get()
            || self.fixed_background_color.borrow().is_some()
        {
            return;
        }

        let Some(prepared) = self.prepare_background_color_guess(expected_load_id) else {
            return;
        };

        match prepared {
            PreparedBackgroundGuess::Ready(color) => {
                let had_prev = self.background_color.borrow().is_some();
                self.set_background_color(Some(color));
                if had_prev && self.obj().is_mapped() {
                    self.obj().queue_draw();
                }
            }
            PreparedBackgroundGuess::Blocking(handle) => {
                let guess_id = self.bg_guess_id.get().wrapping_add(1);
                self.bg_guess_id.set(guess_id);
                self.bg_guess_in_flight.set(true);

                let weak_obj = self.obj().downgrade();
                glib::spawn_future_local(async move {
                    let color = handle.await.ok().flatten();
                    let Some(obj) = weak_obj.upgrade() else {
                        return;
                    };
                    let imp = obj.imp();
                    if imp.load_id.get() == expected_load_id && imp.bg_guess_id.get() == guess_id
                    {
                        imp.bg_guess_in_flight.set(false);
                        if let Some(color) = color {
                            imp.set_background_color(Some(color));
                            if obj.is_mapped() {
                                obj.queue_draw();
                            }
                        }
                    }
                });
            }
        }
    }

    /// Returns a background color that should give suitable contrast with
    /// transparent images
    ///
    /// For non-transparent images this always returns
    /// `BACKGROUND_COLOR_DEFAULT`
    pub async fn background_color_guess(&self, expected_load_id: u64) -> Option<gdk::RGBA> {
        let color = match self.prepare_background_color_guess(expected_load_id)? {
            PreparedBackgroundGuess::Ready(color) => color,
            PreparedBackgroundGuess::Blocking(handle) => handle.await.ok()??,
        };

        if self.load_id.get() != expected_load_id {
            return None;
        }

        Some(color)
    }
}

impl LpImage {
    pub fn set_fixed_background_color(&self, color: Option<gdk::RGBA>) {
        self.imp().fixed_background_color.replace(color);
        self.queue_draw();
    }
}
