// Copyright (c) 2026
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

//! Image filters, non-destructive adjustment parameters, presets, and histograms.

use std::sync::LazyLock;

use gettextrs::gettext;

use crate::deps::*;

/// Pixel count threshold above which row-strip processing fans out via `std::thread::scope`.
const PARALLEL_PIXEL_THRESHOLD: usize = 262_144;

/// Image filters that can be applied to the whole canvas or to a selection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DrawFilter {
    /// Weighted average of the three color channels.
    Grayscale,
    /// Invert all color channels.
    Invert,
    /// Scale the distance from mid gray.
    Saturation(f64),
    /// Fraction added to every color channel.
    Brightness(f64),
    /// Scale every color channel.
    Contrast(f64),
    /// Horizontal and vertical pixel size.
    Pixelate(i32),
    /// Inverted, grayscale and blurred copy blended over the image.
    Sharpen(f64),
    /// Box blur radius in pixels.
    Blur(i32),
}

impl DrawFilter {
    pub fn label(self) -> String {
        match self {
            DrawFilter::Grayscale => gettext("Grayscale"),
            DrawFilter::Invert => gettext("Invert"),
            DrawFilter::Saturation(amount) => {
                format!("{} ({:+.0}%)", gettext("Saturation"), amount * 100.)
            }
            DrawFilter::Brightness(amount) => {
                format!("{} ({:+.0}%)", gettext("Brightness"), amount * 100.)
            }
            DrawFilter::Contrast(amount) => {
                format!("{} ({:+.0}%)", gettext("Contrast"), amount * 100.)
            }
            DrawFilter::Pixelate(block) => {
                format!("{} ({} px)", gettext("Pixelate"), block)
            }
            DrawFilter::Sharpen(amount) => {
                format!("{} ({:.1})", gettext("Sharpen"), amount)
            }
            DrawFilter::Blur(radius) => {
                format!("{} ({} px)", gettext("Blur"), radius)
            }
        }
    }
}

/// Curated one-click look presets (consumed by WS-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterPreset {
    #[default]
    Original,
    Vivid,
    WarmGolden,
    CoolCine,
    NoirBW,
    VintageFilm,
    MatteFade,
    CrispHDR,
    SepiaClassic,
}

impl FilterPreset {
    /// All presets in UI display order.
    pub const ALL: [Self; 9] = [
        Self::Original,
        Self::Vivid,
        Self::WarmGolden,
        Self::CoolCine,
        Self::NoirBW,
        Self::VintageFilm,
        Self::MatteFade,
        Self::CrispHDR,
        Self::SepiaClassic,
    ];

    /// Localized human-readable preset name.
    pub fn label(self) -> String {
        match self {
            Self::Original => gettext("Original"),
            Self::Vivid => gettext("Vivid"),
            Self::WarmGolden => gettext("Warm Golden"),
            Self::CoolCine => gettext("Cool Cine"),
            Self::NoirBW => gettext("Noir B&W"),
            Self::VintageFilm => gettext("Vintage Film"),
            Self::MatteFade => gettext("Matte Fade"),
            Self::CrispHDR => gettext("Crisp HDR"),
            Self::SepiaClassic => gettext("Sepia Classic"),
        }
    }

    /// Returns the `Adjustments` corresponding to this preset.
    pub fn adjustments(self) -> Adjustments {
        preset_adjustments(self)
    }
}

/// Non-destructive tone and color adjustment parameters (consumed by WS-6).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Adjustments {
    pub exposure: f64,
    pub brightness: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub vibrance: f64,
    pub temperature: f64,
    pub tint: f64,
    pub highlights: f64,
    pub shadows: f64,
    pub sharpness: f64,
    pub vignette: f64,
    pub grain: f64,
    pub sepia: f64,
}

impl Adjustments {
    /// Returns `true` when every adjustment parameter is effectively zero.
    pub fn is_identity(&self) -> bool {
        const EPS: f64 = 1e-9;
        self.exposure.abs() < EPS
            && self.brightness.abs() < EPS
            && self.contrast.abs() < EPS
            && self.saturation.abs() < EPS
            && self.vibrance.abs() < EPS
            && self.temperature.abs() < EPS
            && self.tint.abs() < EPS
            && self.highlights.abs() < EPS
            && self.shadows.abs() < EPS
            && self.sharpness.abs() < EPS
            && self.vignette.abs() < EPS
            && self.grain.abs() < EPS
            && self.sepia.abs() < EPS
    }
}

/// 64-bin RGB + luminance histogram (consumed by WS-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Histogram {
    pub red: [u32; 64],
    pub green: [u32; 64],
    pub blue: [u32; 64],
    pub luma: [u32; 64],
    pub max_bin: u32,
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            red: [0; 64],
            green: [0; 64],
            blue: [0; 64],
            luma: [0; 64],
            max_bin: 0,
        }
    }
}

impl Histogram {
    /// Compute a 64-bin RGB + luminance histogram from a premultiplied `ARgb32` surface.
    ///
    /// Transparent pixels (`alpha == 0`) are excluded; semi-transparent pixels are
    /// unpremultiplied before binning. `max_bin` is guaranteed `>= 1` whenever at least
    /// one visible pixel exists.
    pub fn from_surface(surface: &cairo::ImageSurface) -> Self {
        surface.flush();
        let w = surface.width();
        let h = surface.height();
        if w <= 0 || h <= 0 {
            return Self::default();
        }
        let width = w as usize;
        let height = h as usize;
        let stride = surface.stride().max(0) as usize;
        let Some(row_bytes) = width.checked_mul(4) else {
            return Self::default();
        };
        if stride < row_bytes {
            return Self::default();
        }
        let Some(min_len) = (height - 1)
            .checked_mul(stride)
            .and_then(|v| v.checked_add(row_bytes))
        else {
            return Self::default();
        };

        let mut hist = Self::default();
        let mut any_pixels = false;

        let _ = surface.with_data(|data| {
            if data.len() < min_len {
                return;
            }
            let total_pixels = width * height;
            let threads = worker_threads_for(total_pixels, height);
            if threads > 1 {
                let strip_rows = height.div_ceil(threads);
                let partials: Vec<(Self, bool)> = std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(threads);
                    let mut y0 = 0usize;
                    while y0 < height {
                        let y1 = (y0 + strip_rows).min(height);
                        handles.push(scope.spawn(move || {
                            accumulate_histogram_rows(data, width, stride, y0, y1)
                        }));
                        y0 = y1;
                    }
                    handles
                        .into_iter()
                        .map(|handle| handle.join().unwrap_or_default())
                        .collect()
                });
                for (part, part_any) in partials {
                    if part_any {
                        any_pixels = true;
                        for i in 0..64 {
                            hist.red[i] = hist.red[i].saturating_add(part.red[i]);
                            hist.green[i] = hist.green[i].saturating_add(part.green[i]);
                            hist.blue[i] = hist.blue[i].saturating_add(part.blue[i]);
                            hist.luma[i] = hist.luma[i].saturating_add(part.luma[i]);
                        }
                    }
                }
            } else {
                let (h_local, local_any) =
                    accumulate_histogram_rows(data, width, stride, 0, height);
                hist = h_local;
                any_pixels = local_any;
            }
        });

        if any_pixels {
            let max_v = hist
                .red
                .iter()
                .chain(hist.green.iter())
                .chain(hist.blue.iter())
                .chain(hist.luma.iter())
                .copied()
                .max()
                .unwrap_or(0);
            hist.max_bin = max_v.max(1);
        }
        hist
    }

    /// Render semi-transparent RGB channel curves + luminance curve into `cr` with zero
    /// heap allocations per frame.
    pub fn draw_cairo(&self, cr: &cairo::Context, width: f64, height: f64) {
        if width <= 0.0 || height <= 0.0 || self.max_bin == 0 {
            return;
        }
        let _ = cr.save();

        // Subtle quarter-grid lines.
        cr.set_line_width(1.0);
        cr.set_source_rgba(0.5, 0.5, 0.5, 0.16);
        for step in 1..4 {
            let x = width * (step as f64 / 4.0);
            cr.move_to(x, 0.0);
            cr.line_to(x, height);
        }
        let _ = cr.stroke();

        let inv_max = 1.0 / (self.max_bin as f64);

        draw_histogram_channel(
            cr,
            &self.red,
            width,
            height,
            inv_max,
            (0.92, 0.25, 0.25),
            0.22,
            0.80,
            1.2,
        );
        draw_histogram_channel(
            cr,
            &self.green,
            width,
            height,
            inv_max,
            (0.24, 0.82, 0.36),
            0.22,
            0.80,
            1.2,
        );
        draw_histogram_channel(
            cr,
            &self.blue,
            width,
            height,
            inv_max,
            (0.28, 0.55, 0.96),
            0.22,
            0.80,
            1.2,
        );
        draw_histogram_channel(
            cr,
            &self.luma,
            width,
            height,
            inv_max,
            (0.92, 0.92, 0.94),
            0.14,
            0.90,
            1.5,
        );

        let _ = cr.restore();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_histogram_channel(
    cr: &cairo::Context,
    bins: &[u32; 64],
    width: f64,
    height: f64,
    inv_max: f64,
    rgb: (f64, f64, f64),
    fill_alpha: f64,
    stroke_alpha: f64,
    line_width: f64,
) {
    let usable_h = (height - 2.0).max(1.0);
    let y_at = |idx: usize| -> f64 {
        let norm = (bins[idx] as f64 * inv_max).clamp(0.0, 1.0);
        height - norm * usable_h
    };

    cr.new_path();
    let y0 = y_at(0);
    cr.move_to(0.0, height);
    cr.line_to(0.0, y0);
    let mut prev_x = 0.0;
    let mut prev_y = y0;
    for i in 1..64 {
        let x = (i as f64 / 63.0) * width;
        let y = y_at(i);
        let mid_x = 0.5 * (prev_x + x);
        cr.curve_to(mid_x, prev_y, mid_x, y, x, y);
        prev_x = x;
        prev_y = y;
    }
    cr.line_to(width, height);
    cr.close_path();

    cr.set_source_rgba(rgb.0, rgb.1, rgb.2, fill_alpha);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(rgb.0, rgb.1, rgb.2, stroke_alpha);
    cr.set_line_width(line_width);
    let _ = cr.stroke();
}

fn accumulate_histogram_rows(
    data: &[u8],
    width: usize,
    stride: usize,
    y0: usize,
    y1: usize,
) -> (Histogram, bool) {
    let mut hist = Histogram::default();
    let mut any = false;
    for y in y0..y1 {
        let row = &data[y * stride..y * stride + width * 4];
        for px in row.as_chunks::<4>().0 {
            let a = px[3];
            if a == 0 {
                continue;
            }
            any = true;
            let (b, g, r) = if a == 255 {
                (px[0], px[1], px[2])
            } else {
                let a32 = a as u32;
                let half = a32 / 2;
                (
                    ((px[0] as u32 * 255 + half) / a32).min(255) as u8,
                    ((px[1] as u32 * 255 + half) / a32).min(255) as u8,
                    ((px[2] as u32 * 255 + half) / a32).min(255) as u8,
                )
            };
            let luma = ((77 * r as u32 + 150 * g as u32 + 29 * b as u32) >> 8).min(255) as usize;
            hist.red[(r >> 2) as usize] += 1;
            hist.green[(g >> 2) as usize] += 1;
            hist.blue[(b >> 2) as usize] += 1;
            hist.luma[luma >> 2] += 1;
        }
    }
    (hist, any)
}

/// Return the pixel margin required outside a selection for `filter`.
pub(super) fn filter_margin(filter: DrawFilter) -> i64 {
    match filter {
        DrawFilter::Blur(r) => r.clamp(1, 32) as i64,
        DrawFilter::Sharpen(_) => 1,
        _ => 0,
    }
}

/// A rectangle of RGBA pixels copied out of the canvas surface.
///
/// `inner` is the part the filter may modify, relative to the rectangle: a
/// blur reads `filter_margin(filter)` pixels outside it but must not smear
/// the surrounding pixels beyond the selection.
pub(super) struct ImageRegion {
    pub(super) left: usize,
    pub(super) top: usize,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) inner: (usize, usize, usize, usize),
    pub(super) data: Vec<u8>,
}

/// Determine worker thread count for a pixel job (`1` below `PARALLEL_PIXEL_THRESHOLD`).
#[inline]
fn worker_threads_for(pixel_count: usize, units: usize) -> usize {
    if pixel_count < PARALLEL_PIXEL_THRESHOLD || units <= 1 {
        return 1;
    }
    let avail = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 16);
    avail.min(units)
}

/// Unpremultiply `[B, G, R, A]` pixel into `(R, G, B)` in `0.0..=255.0`.
#[inline(always)]
fn unpremul_rgb_255(px: &[u8]) -> (f64, f64, f64) {
    let alpha = px[3];
    if alpha == 255 {
        (px[2] as f64, px[1] as f64, px[0] as f64)
    } else {
        let inv_a = 255.0 / alpha as f64;
        (
            (px[2] as f64 * inv_a).clamp(0.0, 255.0),
            (px[1] as f64 * inv_a).clamp(0.0, 255.0),
            (px[0] as f64 * inv_a).clamp(0.0, 255.0),
        )
    }
}

/// Write `(R, G, B)` in `0.0..=255.0` back into premultiplied `[B, G, R, A]`.
#[inline(always)]
fn write_premul_rgb_255(px: &mut [u8], out_r: f64, out_g: f64, out_b: f64) {
    let alpha = px[3];
    if alpha == 255 {
        px[0] = out_b.clamp(0.0, 255.0) as u8;
        px[1] = out_g.clamp(0.0, 255.0) as u8;
        px[2] = out_r.clamp(0.0, 255.0) as u8;
    } else {
        let a_f = alpha as f64 / 255.0;
        px[0] = ((out_b.clamp(0.0, 255.0) * a_f) as u8).min(alpha);
        px[1] = ((out_g.clamp(0.0, 255.0) * a_f) as u8).min(alpha);
        px[2] = ((out_r.clamp(0.0, 255.0) * a_f) as u8).min(alpha);
    }
}

/// Run a per-pixel closure over `inner` `(left..right, top..bottom)` in parallel strips.
fn run_inner_pixel_rows<F>(
    data: &mut [u8],
    stride: usize,
    inner: (usize, usize, usize, usize),
    op: F,
) where
    F: Fn(&mut [u8]) + Sync,
{
    let (left, top, right, bottom) = inner;
    let inner_w = right - left;
    let inner_h = bottom - top;
    let threads = worker_threads_for(inner_w * inner_h, inner_h);
    let region_slice = &mut data[top * stride..bottom * stride];
    let row_start = left * 4;
    let row_end = right * 4;

    if threads > 1 {
        let strip_rows = inner_h.div_ceil(threads);
        std::thread::scope(|scope| {
            for strip in region_slice.chunks_mut(strip_rows * stride) {
                let op_ref = &op;
                scope.spawn(move || {
                    for row in strip.chunks_mut(stride) {
                        for px in row[row_start..row_end].as_chunks_mut::<4>().0 {
                            op_ref(px);
                        }
                    }
                });
            }
        });
    } else {
        for row in region_slice.chunks_mut(stride) {
            for px in row[row_start..row_end].as_chunks_mut::<4>().0 {
                op(px);
            }
        }
    }
}

/// Apply an opaque 256-entry LUT when `alpha == 255` and a fallback float formula when
/// `0 < alpha < 255`.
#[inline]
fn apply_channel_lut_or_alpha(px: &mut [u8], lut: &[u8; 256], map_float: impl Fn(f64) -> f64) {
    let alpha = px[3];
    if alpha == 0 {
        px.fill(0);
        return;
    }
    if alpha == 255 {
        px[0] = lut[px[0] as usize];
        px[1] = lut[px[1] as usize];
        px[2] = lut[px[2] as usize];
    } else {
        let (r, g, b) = unpremul_rgb_255(px);
        write_premul_rgb_255(px, map_float(r), map_float(g), map_float(b));
    }
}

/// Run one filter over an isolated copy of the affected rectangle.
///
/// This runs on a worker thread and owns its pixels outright, so a filter can
/// take as long as it needs without freezing the window.
pub(super) fn filter_pixels(filter: DrawFilter, region: &mut ImageRegion) {
    let ImageRegion {
        width,
        height,
        data,
        inner,
        ..
    } = region;
    let (width, height) = (*width, *height);
    let (left, top, right, bottom) = *inner;
    if left >= right || top >= bottom || right > width || bottom > height {
        return;
    }
    let stride = width * 4;
    let data: &mut [u8] = data;

    match filter {
        DrawFilter::Grayscale => {
            static LUMA_R: LazyLock<[f64; 256]> =
                LazyLock::new(|| std::array::from_fn(|i| 0.299 * i as f64));
            static LUMA_G: LazyLock<[f64; 256]> =
                LazyLock::new(|| std::array::from_fn(|i| 0.587 * i as f64));
            static LUMA_B: LazyLock<[f64; 256]> =
                LazyLock::new(|| std::array::from_fn(|i| 0.114 * i as f64));
            let lr = &*LUMA_R;
            let lg = &*LUMA_G;
            let lb = &*LUMA_B;

            run_inner_pixel_rows(data, stride, (left, top, right, bottom), |px| {
                let alpha = px[3];
                if alpha == 0 {
                    px.fill(0);
                } else if alpha == 255 {
                    let luma = (lr[px[2] as usize] + lg[px[1] as usize] + lb[px[0] as usize])
                        .clamp(0.0, 255.0) as u8;
                    px[0] = luma;
                    px[1] = luma;
                    px[2] = luma;
                } else {
                    let (r, g, b) = unpremul_rgb_255(px);
                    let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                    write_premul_rgb_255(px, luma, luma, luma);
                }
            });
        }
        DrawFilter::Invert => {
            run_inner_pixel_rows(data, stride, (left, top, right, bottom), |px| {
                let alpha = px[3];
                if alpha == 0 {
                    px.fill(0);
                } else {
                    // For premultiplied (c, a): a * (1 - c/a) = a - c.
                    px[0] = alpha.saturating_sub(px[0]);
                    px[1] = alpha.saturating_sub(px[1]);
                    px[2] = alpha.saturating_sub(px[2]);
                }
            });
        }
        DrawFilter::Brightness(amount) => {
            let delta = amount * 255.0;
            let lut: [u8; 256] =
                std::array::from_fn(|i| (i as f64 + delta).clamp(0.0, 255.0) as u8);
            run_inner_pixel_rows(data, stride, (left, top, right, bottom), |px| {
                apply_channel_lut_or_alpha(px, &lut, |c| c + delta);
            });
        }
        DrawFilter::Contrast(amount) => {
            let factor = 1.0 + amount;
            let lut: [u8; 256] = std::array::from_fn(|i| {
                (127.5 + (i as f64 - 127.5) * factor).clamp(0.0, 255.0) as u8
            });
            run_inner_pixel_rows(data, stride, (left, top, right, bottom), |px| {
                apply_channel_lut_or_alpha(px, &lut, |c| 127.5 + (c - 127.5) * factor);
            });
        }
        DrawFilter::Saturation(amount) => {
            let scale = 1.0 + amount;
            run_inner_pixel_rows(data, stride, (left, top, right, bottom), |px| {
                let alpha = px[3];
                if alpha == 0 {
                    px.fill(0);
                    return;
                }
                let (r, g, b) = unpremul_rgb_255(px);
                let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                write_premul_rgb_255(
                    px,
                    luma + (r - luma) * scale,
                    luma + (g - luma) * scale,
                    luma + (b - luma) * scale,
                );
            });
        }
        DrawFilter::Pixelate(block) => {
            let block = block.max(1) as usize;
            let inner_w = right - left;
            let inner_h = bottom - top;
            let block_rows = inner_h.div_ceil(block);
            let threads = worker_threads_for(inner_w * inner_h, block_rows);

            let process_band = |band: &mut [u8], band_h: usize| {
                let mut y = 0usize;
                while y < band_h {
                    let end_y = (y + block).min(band_h);
                    let mut x = left;
                    while x < right {
                        let end_x = (x + block).min(right);
                        let mut sums = [0u32; 4];
                        let mut samples = 0u32;
                        for sy in y..end_y {
                            let row_off = sy * stride;
                            for sx in x..end_x {
                                let off = row_off + sx * 4;
                                sums[0] += band[off] as u32;
                                sums[1] += band[off + 1] as u32;
                                sums[2] += band[off + 2] as u32;
                                sums[3] += band[off + 3] as u32;
                                samples += 1;
                            }
                        }
                        if let Some(n) = std::num::NonZeroU32::new(samples) {
                            let avg = [
                                (sums[0] / n) as u8,
                                (sums[1] / n) as u8,
                                (sums[2] / n) as u8,
                                (sums[3] / n) as u8,
                            ];
                            for sy in y..end_y {
                                let row_off = sy * stride;
                                for sx in x..end_x {
                                    let off = row_off + sx * 4;
                                    band[off..off + 4].copy_from_slice(&avg);
                                }
                            }
                        }
                        x = end_x;
                    }
                    y = end_y;
                }
            };

            let region_slice = &mut data[top * stride..bottom * stride];
            if threads > 1 {
                let blocks_per_thread = block_rows.div_ceil(threads);
                let strip_rows = blocks_per_thread * block;
                std::thread::scope(|scope| {
                    for strip in region_slice.chunks_mut(strip_rows * stride) {
                        let strip_h = strip.len() / stride;
                        scope.spawn(move || process_band(strip, strip_h));
                    }
                });
            } else {
                process_band(region_slice, inner_h);
            }
        }
        DrawFilter::Blur(radius) => {
            let radius = radius.clamp(1, 32) as usize;
            box_blur_3pass_region(data, width, height, stride, (left, top, right, bottom), radius);
        }
        DrawFilter::Sharpen(amount) => {
            let inner_w = right - left;
            let inner_h = bottom - top;
            let threads = worker_threads_for(inner_w * inner_h, inner_h);
            if threads > 1 {
                let src = data.to_vec();
                let strip_rows = inner_h.div_ceil(threads);
                let out_slice = &mut data[top * stride..bottom * stride];
                std::thread::scope(|scope| {
                    let src_ref = &src;
                    for (idx, strip) in out_slice.chunks_mut(strip_rows * stride).enumerate() {
                        let y_start_out = top + idx * strip_rows;
                        let strip_h = strip.len() / stride;
                        scope.spawn(move || {
                            sharpen_strip_from_snapshot(
                                src_ref,
                                strip,
                                width,
                                height,
                                stride,
                                left,
                                right,
                                y_start_out,
                                strip_h,
                                amount,
                            );
                        });
                    }
                });
            } else {
                sharpen_ring_inplace(data, width, height, stride, (left, top, right, bottom), amount);
            }
        }
    }
}

/// Sequential 3-row ring-buffer 3×3 unsharp mask matching exact neighborhood rounding.
fn sharpen_ring_inplace(
    data: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    inner: (usize, usize, usize, usize),
    amount: f64,
) {
    let (left, top, right, bottom) = inner;
    let mut ring = vec![0u8; 3 * stride];
    let load_row = |ring: &mut [u8], data: &[u8], row: usize| {
        let slot = (row % 3) * stride;
        let src = row * stride;
        ring[slot..slot + stride].copy_from_slice(&data[src..src + stride]);
    };
    if top > 0 {
        load_row(&mut ring, data, top - 1);
    }
    load_row(&mut ring, data, top);
    if top + 1 < height {
        load_row(&mut ring, data, top + 1);
    }

    for y in top..bottom {
        if y > top && y + 1 < height {
            load_row(&mut ring, data, y + 1);
        }
        let center_row = (y % 3) * stride;
        let y_start = y.saturating_sub(1);
        let y_end = (y + 2).min(height);

        for x in left..right {
            let mut sums = [0u32; 3];
            let mut samples = 0u32;
            let x_start = x.saturating_sub(1);
            let x_end = (x + 2).min(width);
            for sample_y in y_start..y_end {
                let row_off = (sample_y % 3) * stride;
                for sample_x in x_start..x_end {
                    let offset = row_off + sample_x * 4;
                    sums[0] += ring[offset] as u32;
                    sums[1] += ring[offset + 1] as u32;
                    sums[2] += ring[offset + 2] as u32;
                    samples += 1;
                }
            }

            let ring_off = center_row + x * 4;
            let out_off = y * stride + x * 4;
            let alpha = ring[ring_off + 3] as f64;
            let samples = samples.max(1) as f64;
            for index in 0..3 {
                let blurred = sums[index] as f64 / samples;
                let value = ring[ring_off + index] as f64;
                data[out_off + index] = (value + (value - blurred) * amount).clamp(0.0, alpha) as u8;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sharpen_strip_from_snapshot(
    src: &[u8],
    dst_strip: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    left: usize,
    right: usize,
    y_start_out: usize,
    strip_h: usize,
    amount: f64,
) {
    for local_y in 0..strip_h {
        let y = y_start_out + local_y;
        let y_start = y.saturating_sub(1);
        let y_end = (y + 2).min(height);
        let dst_row = local_y * stride;
        let center_row = y * stride;

        for x in left..right {
            let mut sums = [0u32; 3];
            let mut samples = 0u32;
            let x_start = x.saturating_sub(1);
            let x_end = (x + 2).min(width);
            for sy in y_start..y_end {
                let s_row = sy * stride;
                for sx in x_start..x_end {
                    let off = s_row + sx * 4;
                    sums[0] += src[off] as u32;
                    sums[1] += src[off + 1] as u32;
                    sums[2] += src[off + 2] as u32;
                    samples += 1;
                }
            }

            let src_off = center_row + x * 4;
            let out_off = dst_row + x * 4;
            let alpha = src[src_off + 3] as f64;
            let samples = samples.max(1) as f64;
            for index in 0..3 {
                let blurred = sums[index] as f64 / samples;
                let value = src[src_off + index] as f64;
                dst_strip[out_off + index] =
                    (value + (value - blurred) * amount).clamp(0.0, alpha) as u8;
            }
        }
    }
}

/// True 3-pass separable horizontal + vertical box blur (Gaussian approximation) in
/// `O(1)` time per pixel regardless of `radius`, operating directly on premultiplied
/// `ARgb32` (`[B, G, R, A]`) pixel bytes.
///
/// Kept as the whole-surface entry point for callers that do not need to limit the
/// written region; the internals live in `box_blur_3pass_region`.
#[allow(dead_code)]
pub(super) fn box_blur_3pass(
    data: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    radius: usize,
) {
    box_blur_3pass_region(data, width, height, stride, (0, 0, width, height), radius);
}

/// Convenience wrapper running the above in place over a Cairo `ImageSurface`.
#[allow(dead_code)]
pub(super) fn blur_surface_3pass(surface: &mut cairo::ImageSurface, radius: usize) -> bool {
    if radius == 0 {
        return true;
    }
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return false;
    }
    let stride = surface.stride().max(0) as usize;
    let Ok(mut data) = surface.data() else {
        return false;
    };
    box_blur_3pass_region(
        &mut data,
        w as usize,
        h as usize,
        stride,
        (0, 0, w as usize, h as usize),
        radius,
    );
    drop(data);
    surface.mark_dirty();
    true
}

/// 3-pass separable sliding-window box blur that reads the entire `(width, height)`
/// region (including margins) while writing only `inner` `(left..right, top..bottom)`
/// back into `data`.
fn box_blur_3pass_region(
    data: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    inner: (usize, usize, usize, usize),
    radius: usize,
) {
    let (left, top, right, bottom) = inner;
    if width == 0
        || height == 0
        || radius == 0
        || left >= right
        || top >= bottom
        || right > width
        || bottom > height
    {
        return;
    }
    let Some(packed_stride) = width.checked_mul(4) else {
        return;
    };
    if stride < packed_stride {
        return;
    }
    let Some(min_len) = (height - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(packed_stride))
    else {
        return;
    };
    if data.len() < min_len {
        return;
    }
    let Some(buf_len) = packed_stride.checked_mul(height) else {
        return;
    };

    let mut buf_a = vec![0u8; buf_len];
    let mut buf_b = vec![0u8; buf_len];

    // Pass 1: H (data -> buf_a), V (buf_a -> buf_b)
    box_blur_horiz_pass(data, stride, &mut buf_a, packed_stride, width, height, radius);
    box_blur_vert_pass(
        &buf_a,
        packed_stride,
        &mut buf_b,
        packed_stride,
        width,
        height,
        (0, 0, width, height),
        radius,
    );

    // Pass 2: H (buf_b -> buf_a), V (buf_a -> buf_b)
    box_blur_horiz_pass(
        &buf_b,
        packed_stride,
        &mut buf_a,
        packed_stride,
        width,
        height,
        radius,
    );
    box_blur_vert_pass(
        &buf_a,
        packed_stride,
        &mut buf_b,
        packed_stride,
        width,
        height,
        (0, 0, width, height),
        radius,
    );

    // Pass 3: H (buf_b -> buf_a), V (buf_a -> data, inner rectangle only)
    box_blur_horiz_pass(
        &buf_b,
        packed_stride,
        &mut buf_a,
        packed_stride,
        width,
        height,
        radius,
    );
    box_blur_vert_pass(
        &buf_a,
        packed_stride,
        data,
        stride,
        width,
        height,
        inner,
        radius,
    );
}

#[inline(always)]
fn box_blur_div_recip(count: usize) -> Option<(u64, u64)> {
    // Exact 24-bit fixed-point reciprocal for `count <= 8193`; larger radii fall back to
    // exact integer division.
    if count <= 8193 {
        let c = count as u64;
        Some((((1u64 << 24) + c / 2) / c, c))
    } else {
        None
    }
}

#[inline(always)]
fn box_blur_avg(sum: u32, count: u32, recip: Option<(u64, u64)>) -> u8 {
    match recip {
        Some((r, _)) => (((sum as u64 * r + (1u64 << 23)) >> 24).min(255)) as u8,
        None => ((sum + count / 2) / count.max(1)).min(255) as u8,
    }
}

fn box_blur_horiz_pass(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    width: usize,
    height: usize,
    radius: usize,
) {
    let count = 2 * radius + 1;
    let count_u32 = count as u32;
    let recip = box_blur_div_recip(count);

    let process_strip = |y0: usize, dst_strip: &mut [u8], strip_h: usize| {
        for ly in 0..strip_h {
            let y = y0 + ly;
            let s_row = &src[y * src_stride..y * src_stride + width * 4];
            let d_row = &mut dst_strip[ly * dst_stride..ly * dst_stride + width * 4];

            let mut sum = [0u32; 4];
            // Left border clamped to column 0 for [-radius .. 0].
            let left_rep = (radius + 1) as u32;
            for c in 0..4 {
                sum[c] = s_row[c] as u32 * left_rep;
            }
            for sx in 1..=radius {
                let cx = sx.min(width - 1) * 4;
                for c in 0..4 {
                    sum[c] += s_row[cx + c] as u32;
                }
            }
            for c in 0..4 {
                d_row[c] = box_blur_avg(sum[c], count_u32, recip);
            }

            if width > 2 * radius + 1 {
                // Left edge where removing pixel clamps to 0.
                for x in 1..=radius {
                    let add_off = (x + radius) * 4;
                    let out_off = x * 4;
                    for c in 0..4 {
                        sum[c] = sum[c] + s_row[add_off + c] as u32 - s_row[c] as u32;
                        d_row[out_off + c] = box_blur_avg(sum[c], count_u32, recip);
                    }
                }
                // Interior branch-free sliding window.
                let interior_end = width - radius;
                for x in (radius + 1)..interior_end {
                    let rem_off = (x - radius - 1) * 4;
                    let add_off = (x + radius) * 4;
                    let out_off = x * 4;
                    for c in 0..4 {
                        sum[c] = sum[c] + s_row[add_off + c] as u32 - s_row[rem_off + c] as u32;
                        d_row[out_off + c] = box_blur_avg(sum[c], count_u32, recip);
                    }
                }
                // Right edge where adding pixel clamps to width - 1.
                let last_off = (width - 1) * 4;
                for x in interior_end..width {
                    let rem_off = (x - radius - 1) * 4;
                    let out_off = x * 4;
                    for c in 0..4 {
                        sum[c] = sum[c] + s_row[last_off + c] as u32 - s_row[rem_off + c] as u32;
                        d_row[out_off + c] = box_blur_avg(sum[c], count_u32, recip);
                    }
                }
            } else {
                for x in 1..width {
                    let rem_x = x.saturating_sub(radius + 1);
                    let add_x = (x + radius).min(width - 1);
                    let rem_off = rem_x * 4;
                    let add_off = add_x * 4;
                    let out_off = x * 4;
                    for c in 0..4 {
                        sum[c] = sum[c] + s_row[add_off + c] as u32 - s_row[rem_off + c] as u32;
                        d_row[out_off + c] = box_blur_avg(sum[c], count_u32, recip);
                    }
                }
            }
        }
    };

    let threads = worker_threads_for(width * height, height);
    if threads > 1 {
        let strip_rows = height.div_ceil(threads);
        std::thread::scope(|scope| {
            for (idx, strip) in dst.chunks_mut(strip_rows * dst_stride).enumerate() {
                let y0 = idx * strip_rows;
                let strip_h = (height - y0).min(strip_rows);
                scope.spawn(move || process_strip(y0, strip, strip_h));
            }
        });
    } else {
        process_strip(0, dst, height);
    }
}

#[allow(clippy::too_many_arguments)]
fn box_blur_vert_pass(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    _width: usize,
    height: usize,
    inner: (usize, usize, usize, usize),
    radius: usize,
) {
    const TILE_W: usize = 256;
    let (left, top, right, bottom) = inner;
    let inner_w = right - left;
    let inner_h = bottom - top;
    let count = 2 * radius + 1;
    let count_u32 = count as u32;
    let recip = box_blur_div_recip(count);
    let r_isize = radius as isize;
    let h_max = height as isize - 1;

    let process_strip = |y0: usize, dst_strip: &mut [u8], strip_h: usize| {
        let mut col_sums = vec![[0u32; 4]; TILE_W.min(inner_w)];
        let mut tx = left;
        while tx < right {
            let tw = (right - tx).min(TILE_W);
            let sums = &mut col_sums[..tw];
            for s in sums.iter_mut() {
                *s = [0; 4];
            }

            // Initialize rolling column sums centered at row `y0`.
            for dy in -r_isize..=r_isize {
                let sy = (y0 as isize + dy).clamp(0, h_max) as usize;
                let s_row = &src[sy * src_stride + tx * 4..sy * src_stride + (tx + tw) * 4];
                for (i, spx) in s_row.as_chunks::<4>().0.iter().enumerate() {
                    sums[i][0] += spx[0] as u32;
                    sums[i][1] += spx[1] as u32;
                    sums[i][2] += spx[2] as u32;
                    sums[i][3] += spx[3] as u32;
                }
            }

            // Emit row `y0`.
            {
                let d_row = &mut dst_strip[tx * 4..tx * 4 + tw * 4];
                for (i, dpx) in d_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    dpx[0] = box_blur_avg(sums[i][0], count_u32, recip);
                    dpx[1] = box_blur_avg(sums[i][1], count_u32, recip);
                    dpx[2] = box_blur_avg(sums[i][2], count_u32, recip);
                    dpx[3] = box_blur_avg(sums[i][3], count_u32, recip);
                }
            }

            // Slide vertically across `y0 + 1 .. y0 + strip_h`.
            for ly in 1..strip_h {
                let y = y0 + ly;
                let rem_y = (y as isize - r_isize - 1).clamp(0, h_max) as usize;
                let add_y = (y + radius).min(height - 1);
                let rem_row =
                    &src[rem_y * src_stride + tx * 4..rem_y * src_stride + (tx + tw) * 4];
                let add_row =
                    &src[add_y * src_stride + tx * 4..add_y * src_stride + (tx + tw) * 4];
                let d_row =
                    &mut dst_strip[ly * dst_stride + tx * 4..ly * dst_stride + (tx + tw) * 4];

                for (i, sum) in sums.iter_mut().enumerate().take(tw) {
                    let s_off = i * 4;
                    for c in 0..4 {
                        sum[c] = sum[c] + add_row[s_off + c] as u32 - rem_row[s_off + c] as u32;
                        d_row[s_off + c] = box_blur_avg(sum[c], count_u32, recip);
                    }
                }
            }

            tx += tw;
        }
    };

    let threads = worker_threads_for(inner_w * inner_h, inner_h);
    let dst_region = &mut dst[top * dst_stride..];
    if threads > 1 {
        let strip_rows = inner_h.div_ceil(threads);
        std::thread::scope(|scope| {
            for (idx, strip) in dst_region.chunks_mut(strip_rows * dst_stride).enumerate() {
                let y0 = top + idx * strip_rows;
                if y0 >= bottom {
                    break;
                }
                let strip_h = (bottom - y0).min(strip_rows);
                scope.spawn(move || process_strip(y0, strip, strip_h));
            }
        });
    } else {
        process_strip(top, dst_region, inner_h);
    }
}

// ============================================================================
// WS-6.2: 13-Slider Non-Destructive Adjustments & 60 FPS Live Proxy
// ============================================================================

static SRGB_TO_LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
});

const LINEAR_LUT_LEN: usize = 4096;
static LINEAR_TO_SRGB_LUT: LazyLock<[f32; LINEAR_LUT_LEN + 1]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let l = i as f32 / LINEAR_LUT_LEN as f32;
        if l <= 0.003_130_8 {
            l * 12.92
        } else {
            1.055 * l.powf(1.0 / 2.4) - 0.055
        }
    })
});

#[inline(always)]
fn srgb_f32_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c.max(0.0) / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline(always)]
fn linear_to_srgb_fast(l: f32) -> f32 {
    if l <= 0.0 {
        0.0
    } else if l <= 1.0 {
        let idx = (l * LINEAR_LUT_LEN as f32) as usize;
        LINEAR_TO_SRGB_LUT[idx.min(LINEAR_LUT_LEN)]
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// Deterministic zero-allocation film grain in `[-1.0, 1.0]` for pixel `(x, y)`.
#[inline(always)]
fn deterministic_grain(x: usize, y: usize) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    let n1 = ((h & 0xFFFF) as f32) * (1.0 / 32767.5) - 1.0;
    let n2 = (((h >> 16) & 0xFFFF) as f32) * (1.0 / 32767.5) - 1.0;
    0.5 * (n1 + n2)
}

#[derive(Clone, Copy)]
struct CompiledAdjustments {
    has_exposure: bool,
    exp_gain: f32,
    exp_lut: [f32; 256],
    has_wb: bool,
    r_gain: f32,
    g_gain: f32,
    b_gain: f32,
    has_hl_sh: bool,
    highlights: f32,
    shadows: f32,
    has_bc: bool,
    brightness: f32,
    contrast_factor: f32,
    has_sat_vib: bool,
    sat_scale: f32,
    vibrance: f32,
    has_sepia: bool,
    sepia: f32,
    has_vignette: bool,
    vignette: f32,
    has_grain: bool,
    grain_amp: f32,
    has_sharpness: bool,
    sharpness: f64,
    only_per_channel_lut: bool,
    opaque_lut: [u8; 256],
}

impl CompiledAdjustments {
    fn from_adj(adj: &Adjustments) -> Self {
        const EPS: f64 = 1e-6;
        let has_exposure = adj.exposure.abs() > EPS;
        let exp_gain = 2.0_f32.powf(adj.exposure.clamp(-4.0, 4.0) as f32);
        let s2l = &*SRGB_TO_LINEAR;
        let exp_lut: [f32; 256] = if has_exposure {
            std::array::from_fn(|i| linear_to_srgb_fast(s2l[i] * exp_gain))
        } else {
            std::array::from_fn(|i| i as f32 / 255.0)
        };

        let temp = adj.temperature.clamp(-1.0, 1.0) as f32;
        let tint = adj.tint.clamp(-1.0, 1.0) as f32;
        let has_wb = adj.temperature.abs() > EPS || adj.tint.abs() > EPS;
        let r_gain = (1.0 + temp * 0.25) * (1.0 + tint * 0.10);
        let g_gain = 1.0 - tint * 0.22;
        let b_gain = (1.0 - temp * 0.25) * (1.0 + tint * 0.10);

        let highlights = adj.highlights.clamp(-1.0, 1.0) as f32;
        let shadows = adj.shadows.clamp(-1.0, 1.0) as f32;
        let has_hl_sh = adj.highlights.abs() > EPS || adj.shadows.abs() > EPS;

        let brightness = adj.brightness.clamp(-1.0, 1.0) as f32;
        let contrast_factor = (1.0 + adj.contrast).max(0.0) as f32;
        let has_bc = adj.brightness.abs() > EPS || adj.contrast.abs() > EPS;

        let sat_scale = (1.0 + adj.saturation).max(0.0) as f32;
        let vibrance = adj.vibrance.clamp(-1.0, 1.0) as f32;
        let has_sat_vib = adj.saturation.abs() > EPS || adj.vibrance.abs() > EPS;

        let sepia = adj.sepia.clamp(0.0, 1.0) as f32;
        let has_sepia = sepia > EPS as f32;

        let vignette = adj.vignette.clamp(-1.0, 1.0) as f32;
        let has_vignette = adj.vignette.abs() > EPS;

        let grain_amp = adj.grain.clamp(0.0, 1.0) as f32 * 0.18;
        let has_grain = adj.grain > EPS;

        let has_sharpness = adj.sharpness.abs() > EPS;
        let sharpness = adj.sharpness.clamp(0.0, 2.0);

        let only_per_channel_lut = !has_wb
            && !has_hl_sh
            && !has_sat_vib
            && !has_sepia
            && !has_vignette
            && !has_grain
            && !has_sharpness;

        let opaque_lut: [u8; 256] = if only_per_channel_lut {
            std::array::from_fn(|i| {
                let mut v = exp_lut[i].clamp(0.0, 1.0);
                if has_bc {
                    v = (0.5 + (v + brightness - 0.5) * contrast_factor).clamp(0.0, 1.0);
                }
                (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
            })
        } else {
            [0; 256]
        };

        Self {
            has_exposure,
            exp_gain,
            exp_lut,
            has_wb,
            r_gain,
            g_gain,
            b_gain,
            has_hl_sh,
            highlights,
            shadows,
            has_bc,
            brightness,
            contrast_factor,
            has_sat_vib,
            sat_scale,
            vibrance,
            has_sepia,
            sepia,
            has_vignette,
            vignette,
            has_grain,
            grain_amp,
            has_sharpness,
            sharpness,
            only_per_channel_lut,
            opaque_lut,
        }
    }

    #[inline(always)]
    fn process_rgb(
        &self,
        [mut r, mut g, mut b]: [f32; 3],
        x: usize,
        y: usize,
        (inv_w2, inv_h2): (f32, f32),
    ) -> (f32, f32, f32) {
        if self.has_wb {
            r *= self.r_gain;
            g *= self.g_gain;
            b *= self.b_gain;
        }

        if self.has_hl_sh {
            let luma = (0.299 * r + 0.587 * g + 0.114 * b).clamp(0.0, 1.0);
            if self.highlights.abs() > 1e-6 {
                let w_hi = luma * luma;
                let h = self.highlights * 0.5 * w_hi;
                if h >= 0.0 {
                    r += h * (1.0 - r.min(1.0));
                    g += h * (1.0 - g.min(1.0));
                    b += h * (1.0 - b.min(1.0));
                } else {
                    let s = 1.0 + h;
                    r *= s;
                    g *= s;
                    b *= s;
                }
            }
            if self.shadows.abs() > 1e-6 {
                let inv_l = 1.0 - luma;
                let w_sh = inv_l * inv_l;
                let s = self.shadows * 0.5 * w_sh;
                if s >= 0.0 {
                    let rc = r.clamp(0.0, 1.0);
                    let gc = g.clamp(0.0, 1.0);
                    let bc = b.clamp(0.0, 1.0);
                    r += s * rc.sqrt() * (1.0 - rc);
                    g += s * gc.sqrt() * (1.0 - gc);
                    b += s * bc.sqrt() * (1.0 - bc);
                } else {
                    let scale = 1.0 + s;
                    r *= scale;
                    g *= scale;
                    b *= scale;
                }
            }
        }

        r = r.clamp(0.0, 1.0);
        g = g.clamp(0.0, 1.0);
        b = b.clamp(0.0, 1.0);

        if self.has_bc {
            r = (0.5 + (r + self.brightness - 0.5) * self.contrast_factor).clamp(0.0, 1.0);
            g = (0.5 + (g + self.brightness - 0.5) * self.contrast_factor).clamp(0.0, 1.0);
            b = (0.5 + (b + self.brightness - 0.5) * self.contrast_factor).clamp(0.0, 1.0);
        }

        if self.has_sat_vib {
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            let mut scale = self.sat_scale;
            if self.vibrance.abs() > 1e-6 {
                let max_c = r.max(g).max(b);
                let min_c = r.min(g).min(b);
                let chroma = max_c - min_c;
                let vib_amt = self.vibrance * (1.0 - chroma);
                scale *= (1.0 + vib_amt).max(0.0);
            }
            r = (luma + (r - luma) * scale).clamp(0.0, 1.0);
            g = (luma + (g - luma) * scale).clamp(0.0, 1.0);
            b = (luma + (b - luma) * scale).clamp(0.0, 1.0);
        }

        if self.has_sepia {
            let sr = (0.393 * r + 0.769 * g + 0.189 * b).min(1.0);
            let sg = (0.349 * r + 0.686 * g + 0.168 * b).min(1.0);
            let sb = (0.272 * r + 0.534 * g + 0.131 * b).min(1.0);
            let t = self.sepia;
            r += (sr - r) * t;
            g += (sg - g) * t;
            b += (sb - b) * t;
        }

        if self.has_vignette {
            let nx = (x as f32 + 0.5) * inv_w2 - 1.0;
            let ny = (y as f32 + 0.5) * inv_h2 - 1.0;
            let dist2 = nx * nx + ny * ny;
            let falloff = ((dist2 - 0.25).max(0.0) * (1.0 / 1.75)).clamp(0.0, 1.0);
            let gain = if self.vignette >= 0.0 {
                1.0 - self.vignette * 0.85 * falloff
            } else {
                1.0 + (-self.vignette) * 0.50 * falloff
            };
            r = (r * gain).clamp(0.0, 1.0);
            g = (g * gain).clamp(0.0, 1.0);
            b = (b * gain).clamp(0.0, 1.0);
        }

        if self.has_grain {
            let delta = deterministic_grain(x, y) * self.grain_amp;
            r = (r + delta).clamp(0.0, 1.0);
            g = (g + delta).clamp(0.0, 1.0);
            b = (b + delta).clamp(0.0, 1.0);
        }

        (r, g, b)
    }

    #[inline(always)]
    fn transform_pixel(
        &self,
        spx: [u8; 4],
        x: usize,
        y: usize,
        inv_w2: f32,
        inv_h2: f32,
    ) -> [u8; 4] {
        let a = spx[3];
        if a == 0 {
            return [0, 0, 0, 0];
        }

        if self.only_per_channel_lut {
            if a == 255 {
                let lut = &self.opaque_lut;
                return [
                    lut[spx[0] as usize],
                    lut[spx[1] as usize],
                    lut[spx[2] as usize],
                    255,
                ];
            }
            let inv_a = 1.0 / a as f32;
            let mut r = (spx[2] as f32 * inv_a).clamp(0.0, 1.0);
            let mut g = (spx[1] as f32 * inv_a).clamp(0.0, 1.0);
            let mut b = (spx[0] as f32 * inv_a).clamp(0.0, 1.0);
            if self.has_exposure {
                r = linear_to_srgb_fast(srgb_f32_to_linear(r) * self.exp_gain).clamp(0.0, 1.0);
                g = linear_to_srgb_fast(srgb_f32_to_linear(g) * self.exp_gain).clamp(0.0, 1.0);
                b = linear_to_srgb_fast(srgb_f32_to_linear(b) * self.exp_gain).clamp(0.0, 1.0);
            }
            if self.has_bc {
                r = (0.5 + (r + self.brightness - 0.5) * self.contrast_factor).clamp(0.0, 1.0);
                g = (0.5 + (g + self.brightness - 0.5) * self.contrast_factor).clamp(0.0, 1.0);
                b = (0.5 + (b + self.brightness - 0.5) * self.contrast_factor).clamp(0.0, 1.0);
            }
            let a_f = a as f32;
            return [
                ((b * a_f + 0.5) as u8).min(a),
                ((g * a_f + 0.5) as u8).min(a),
                ((r * a_f + 0.5) as u8).min(a),
                a,
            ];
        }

        if a == 255 {
            let exp_lut = &self.exp_lut;
            let (r, g, b) = self.process_rgb(
                [
                    exp_lut[spx[2] as usize],
                    exp_lut[spx[1] as usize],
                    exp_lut[spx[0] as usize],
                ],
                x,
                y,
                (inv_w2, inv_h2),
            );
            return [
                (b * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                (g * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                (r * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                255,
            ];
        }

        let inv_a = 1.0 / a as f32;
        let mut r = (spx[2] as f32 * inv_a).clamp(0.0, 1.0);
        let mut g = (spx[1] as f32 * inv_a).clamp(0.0, 1.0);
        let mut b = (spx[0] as f32 * inv_a).clamp(0.0, 1.0);
        if self.has_exposure {
            r = linear_to_srgb_fast(srgb_f32_to_linear(r) * self.exp_gain);
            g = linear_to_srgb_fast(srgb_f32_to_linear(g) * self.exp_gain);
            b = linear_to_srgb_fast(srgb_f32_to_linear(b) * self.exp_gain);
        }
        let (r, g, b) = self.process_rgb([r, g, b], x, y, (inv_w2, inv_h2));
        let a_f = a as f32;
        [
            ((b * a_f + 0.5) as u8).min(a),
            ((g * a_f + 0.5) as u8).min(a),
            ((r * a_f + 0.5) as u8).min(a),
            a,
        ]
    }

    fn process_row(
        &self,
        src_row: &[u8],
        dst_row: &mut [u8],
        y: usize,
        width: usize,
        inv_w2: f32,
        inv_h2: f32,
    ) {
        for (x, (spx, dpx)) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            .take(width)
            .enumerate()
        {
            *dpx = self.transform_pixel(*spx, x, y, inv_w2, inv_h2);
        }
    }

    fn process_row_inplace(
        &self,
        row: &mut [u8],
        y: usize,
        width: usize,
        inv_w2: f32,
        inv_h2: f32,
    ) {
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().take(width).enumerate() {
            *px = self.transform_pixel(*px, x, y, inv_w2, inv_h2);
        }
    }
}

fn apply_sharpness_to_buffer(
    data: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    amount: f64,
) {
    let threads = worker_threads_for(width * height, height);
    if threads > 1 {
        let src = data.to_vec();
        let strip_rows = height.div_ceil(threads);
        std::thread::scope(|scope| {
            let src_ref = &src;
            for (idx, strip) in data.chunks_mut(strip_rows * stride).enumerate() {
                let y_start_out = idx * strip_rows;
                let strip_h = (height - y_start_out).min(strip_rows);
                scope.spawn(move || {
                    sharpen_strip_from_snapshot(
                        src_ref,
                        strip,
                        width,
                        height,
                        stride,
                        0,
                        width,
                        y_start_out,
                        strip_h,
                        amount,
                    );
                });
            }
        });
    } else {
        sharpen_ring_inplace(data, width, height, stride, (0, 0, width, height), amount);
    }
}

/// Apply all 13 non-destructive `Adjustments` from `src` into `dst` (premultiplied
/// `ARgb32`), parallelized across threads for `>= 262_144` pixels.
#[allow(dead_code)]
pub fn apply_adjustments_to_surface(
    src: &cairo::ImageSurface,
    dst: &mut cairo::ImageSurface,
    adj: &Adjustments,
) {
    src.flush();
    dst.flush();
    let w = src.width();
    let h = src.height();
    if w <= 0 || h <= 0 || dst.width() != w || dst.height() != h {
        return;
    }
    let width = w as usize;
    let height = h as usize;
    let src_stride = src.stride().max(0) as usize;
    let dst_stride = dst.stride().max(0) as usize;
    let Some(row_bytes) = width.checked_mul(4) else {
        return;
    };
    if src_stride < row_bytes || dst_stride < row_bytes {
        return;
    }
    let Some(req_src) = (height - 1)
        .checked_mul(src_stride)
        .and_then(|v| v.checked_add(row_bytes))
    else {
        return;
    };
    let Some(req_dst) = (height - 1)
        .checked_mul(dst_stride)
        .and_then(|v| v.checked_add(row_bytes))
    else {
        return;
    };

    if adj.is_identity() {
        let _ = src.with_data(|src_data| {
            if src_data.len() < req_src {
                return;
            }
            if let Ok(mut dst_data) = dst.data() {
                if dst_data.len() < req_dst {
                    return;
                }
                for y in 0..height {
                    let s_off = y * src_stride;
                    let d_off = y * dst_stride;
                    dst_data[d_off..d_off + row_bytes]
                        .copy_from_slice(&src_data[s_off..s_off + row_bytes]);
                }
            }
        });
        dst.mark_dirty();
        return;
    }

    let compiled = CompiledAdjustments::from_adj(adj);
    let inv_w2 = 2.0 / width as f32;
    let inv_h2 = 2.0 / height as f32;

    let _ = src.with_data(|src_data| {
        if src_data.len() < req_src {
            return;
        }
        let Ok(mut dst_data) = dst.data() else {
            return;
        };
        if dst_data.len() < req_dst {
            return;
        }
        let threads = worker_threads_for(width * height, height);
        if threads > 1 {
            let strip_rows = height.div_ceil(threads);
            std::thread::scope(|scope| {
                for (idx, d_strip) in dst_data.chunks_mut(strip_rows * dst_stride).enumerate() {
                    let y0 = idx * strip_rows;
                    if y0 >= height {
                        break;
                    }
                    let strip_h = (height - y0).min(strip_rows);
                    scope.spawn(move || {
                        for ly in 0..strip_h {
                            let y = y0 + ly;
                            let s_row = &src_data[y * src_stride..y * src_stride + row_bytes];
                            let d_row =
                                &mut d_strip[ly * dst_stride..ly * dst_stride + row_bytes];
                            compiled.process_row(s_row, d_row, y, width, inv_w2, inv_h2);
                        }
                    });
                }
            });
        } else {
            for y in 0..height {
                let s_row = &src_data[y * src_stride..y * src_stride + row_bytes];
                let d_row = &mut dst_data[y * dst_stride..y * dst_stride + row_bytes];
                compiled.process_row(s_row, d_row, y, width, inv_w2, inv_h2);
            }
        }

        if compiled.has_sharpness {
            apply_sharpness_to_buffer(&mut dst_data, width, height, dst_stride, compiled.sharpness);
        }
    });
    dst.mark_dirty();
}

/// Apply all 13 non-destructive `Adjustments` directly to `surface` in place.
#[allow(dead_code)]
pub fn apply_adjustments_inplace(surface: &mut cairo::ImageSurface, adj: &Adjustments) {
    if adj.is_identity() {
        return;
    }
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return;
    }
    let width = w as usize;
    let height = h as usize;
    let stride = surface.stride().max(0) as usize;
    let Some(row_bytes) = width.checked_mul(4) else {
        return;
    };
    if stride < row_bytes {
        return;
    }
    let Some(req_len) = (height - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(row_bytes))
    else {
        return;
    };
    let Ok(mut data) = surface.data() else {
        return;
    };
    if data.len() < req_len {
        return;
    }

    let compiled = CompiledAdjustments::from_adj(adj);
    let inv_w2 = 2.0 / width as f32;
    let inv_h2 = 2.0 / height as f32;
    let threads = worker_threads_for(width * height, height);

    if threads > 1 {
        let strip_rows = height.div_ceil(threads);
        std::thread::scope(|scope| {
            for (idx, strip) in data.chunks_mut(strip_rows * stride).enumerate() {
                let y0 = idx * strip_rows;
                if y0 >= height {
                    break;
                }
                let strip_h = (height - y0).min(strip_rows);
                scope.spawn(move || {
                    for ly in 0..strip_h {
                        let y = y0 + ly;
                        let row = &mut strip[ly * stride..ly * stride + row_bytes];
                        compiled.process_row_inplace(row, y, width, inv_w2, inv_h2);
                    }
                });
            }
        });
    } else {
        for y in 0..height {
            let row = &mut data[y * stride..y * stride + row_bytes];
            compiled.process_row_inplace(row, y, width, inv_w2, inv_h2);
        }
    }

    if compiled.has_sharpness {
        apply_sharpness_to_buffer(&mut data, width, height, stride, compiled.sharpness);
    }
    drop(data);
    surface.mark_dirty();
}

/// Create a downscaled bilinear proxy surface (at most `max_dim` on its longest side;
/// defaults to `1280` when `max_dim <= 0`) for 60 FPS interactive slider scrubbing.
#[allow(dead_code)]
pub fn create_proxy_surface(
    src: &cairo::ImageSurface,
    max_dim: i32,
) -> Option<cairo::ImageSurface> {
    src.flush();
    let w = src.width();
    let h = src.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let limit = (if max_dim <= 0 { 1280 } else { max_dim }).min(super::MAX_CANVAS_SIDE);
    let (dst_w, dst_h) = if w <= limit && h <= limit {
        (w, h)
    } else {
        let scale = (limit as f64 / w as f64).min(limit as f64 / h as f64);
        (
            ((w as f64 * scale).round() as i32).clamp(1, limit),
            ((h as f64 * scale).round() as i32).clamp(1, limit),
        )
    };

    let src_w = w as usize;
    let src_h = h as usize;
    let dst_w_u = dst_w as usize;
    let dst_h_u = dst_h as usize;
    let src_stride = src.stride().max(0) as usize;
    let src_row_bytes = src_w.checked_mul(4)?;
    let dst_row_bytes = dst_w_u.checked_mul(4)?;
    if src_stride < src_row_bytes {
        return None;
    }
    let req_src = (src_h - 1)
        .checked_mul(src_stride)?
        .checked_add(src_row_bytes)?;

    let mut dst = cairo::ImageSurface::create(cairo::Format::ARgb32, dst_w, dst_h).ok()?;
    let dst_stride = dst.stride().max(0) as usize;
    if dst_stride < dst_row_bytes {
        return None;
    }
    let req_dst = (dst_h_u - 1)
        .checked_mul(dst_stride)?
        .checked_add(dst_row_bytes)?;

    let mut ok = false;
    let _ = src.with_data(|src_data| {
        if src_data.len() < req_src {
            return;
        }
        let Ok(mut dst_data) = dst.data() else {
            return;
        };
        if dst_data.len() < req_dst {
            return;
        }

        if dst_w == w && dst_h == h {
            for y in 0..src_h {
                let s_off = y * src_stride;
                let d_off = y * dst_stride;
                dst_data[d_off..d_off + src_row_bytes]
                    .copy_from_slice(&src_data[s_off..s_off + src_row_bytes]);
            }
            ok = true;
            return;
        }

        let x_ratio = w as f64 / dst_w as f64;
        let y_ratio = h as f64 / dst_h as f64;
        let max_sx = (src_w - 1) as f64;
        let max_sy = (src_h - 1) as f64;
        let x_coords: Vec<(usize, usize, u32)> = (0..dst_w_u)
            .map(|dx| {
                let sx = ((dx as f64 + 0.5) * x_ratio - 0.5).clamp(0.0, max_sx);
                let x0 = sx.floor() as usize;
                let x1 = (x0 + 1).min(src_w - 1);
                let wx = ((sx - x0 as f64) * 256.0 + 0.5) as u32;
                (x0 * 4, x1 * 4, wx)
            })
            .collect();

        let render_row = |dy: usize, d_row: &mut [u8]| {
            let sy = ((dy as f64 + 0.5) * y_ratio - 0.5).clamp(0.0, max_sy);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(src_h - 1);
            let wy = ((sy - y0 as f64) * 256.0 + 0.5) as u32;
            let inv_wy = 256 - wy;
            let row0 = &src_data[y0 * src_stride..y0 * src_stride + src_row_bytes];
            let row1 = &src_data[y1 * src_stride..y1 * src_stride + src_row_bytes];

            for (dx, &(x0_off, x1_off, wx)) in x_coords.iter().enumerate() {
                let inv_wx = 256 - wx;
                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;
                let d_off = dx * 4;
                for c in 0..4 {
                    let v = row0[x0_off + c] as u32 * w00
                        + row0[x1_off + c] as u32 * w10
                        + row1[x0_off + c] as u32 * w01
                        + row1[x1_off + c] as u32 * w11
                        + 32_768;
                    d_row[d_off + c] = (v >> 16).min(255) as u8;
                }
            }
        };

        let threads = worker_threads_for(dst_w_u * dst_h_u, dst_h_u);
        if threads > 1 {
            let strip_rows = dst_h_u.div_ceil(threads);
            let render_ref = &render_row;
            std::thread::scope(|scope| {
                for (idx, strip) in dst_data.chunks_mut(strip_rows * dst_stride).enumerate() {
                    let y0 = idx * strip_rows;
                    if y0 >= dst_h_u {
                        break;
                    }
                    let strip_h = (dst_h_u - y0).min(strip_rows);
                    scope.spawn(move || {
                        for ly in 0..strip_h {
                            let d_row = &mut strip[ly * dst_stride..ly * dst_stride + dst_row_bytes];
                            render_ref(y0 + ly, d_row);
                        }
                    });
                }
            });
        } else {
            for dy in 0..dst_h_u {
                let d_row = &mut dst_data[dy * dst_stride..dy * dst_stride + dst_row_bytes];
                render_row(dy, d_row);
            }
        }
        ok = true;
    });

    if !ok {
        return None;
    }
    dst.mark_dirty();
    Some(dst)
}

// ============================================================================
// WS-6.3: 9 Filter Presets & Auto-Enhance
// ============================================================================

/// Returns the curated `Adjustments` profile for each of the 9 `FilterPreset`s.
pub fn preset_adjustments(preset: FilterPreset) -> Adjustments {
    match preset {
        FilterPreset::Original => Adjustments::default(),
        FilterPreset::Vivid => Adjustments {
            contrast: 0.14,
            saturation: 0.22,
            vibrance: 0.30,
            highlights: -0.08,
            shadows: 0.10,
            sharpness: 0.15,
            ..Adjustments::default()
        },
        FilterPreset::WarmGolden => Adjustments {
            exposure: 0.08,
            temperature: 0.35,
            tint: 0.04,
            saturation: 0.12,
            vibrance: 0.18,
            highlights: -0.10,
            shadows: 0.12,
            vignette: 0.15,
            ..Adjustments::default()
        },
        FilterPreset::CoolCine => Adjustments {
            contrast: 0.16,
            temperature: -0.32,
            tint: -0.08,
            saturation: -0.10,
            vibrance: 0.15,
            highlights: -0.15,
            shadows: -0.08,
            vignette: 0.25,
            ..Adjustments::default()
        },
        FilterPreset::NoirBW => Adjustments {
            contrast: 0.35,
            saturation: -1.0,
            highlights: -0.10,
            shadows: -0.15,
            sharpness: 0.20,
            vignette: 0.30,
            grain: 0.12,
            ..Adjustments::default()
        },
        FilterPreset::VintageFilm => Adjustments {
            brightness: 0.04,
            contrast: -0.08,
            saturation: -0.18,
            temperature: 0.20,
            tint: 0.06,
            shadows: 0.18,
            sepia: 0.22,
            vignette: 0.25,
            grain: 0.20,
            ..Adjustments::default()
        },
        FilterPreset::MatteFade => Adjustments {
            brightness: 0.05,
            contrast: -0.18,
            saturation: -0.12,
            vibrance: 0.08,
            highlights: -0.18,
            shadows: 0.28,
            vignette: 0.12,
            ..Adjustments::default()
        },
        FilterPreset::CrispHDR => Adjustments {
            contrast: 0.22,
            saturation: 0.08,
            vibrance: 0.25,
            highlights: -0.35,
            shadows: 0.35,
            sharpness: 0.35,
            ..Adjustments::default()
        },
        FilterPreset::SepiaClassic => Adjustments {
            contrast: 0.12,
            saturation: -0.30,
            temperature: 0.15,
            sepia: 0.85,
            vignette: 0.22,
            grain: 0.08,
            ..Adjustments::default()
        },
    }
}

/// Analyze 1%–99% luminance and RGB channel percentiles to derive balanced `exposure`,
/// `contrast`, `highlights`, `shadows`, and gentle `vibrance` adjustments.
#[allow(dead_code)]
pub fn auto_enhance_adjustments(surface: &cairo::ImageSurface) -> Adjustments {
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return Adjustments::default();
    }
    let width = w as usize;
    let height = h as usize;
    let stride = surface.stride().max(0) as usize;
    let Some(row_bytes) = width.checked_mul(4) else {
        return Adjustments::default();
    };
    if stride < row_bytes {
        return Adjustments::default();
    }
    let Some(min_len) = (height - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(row_bytes))
    else {
        return Adjustments::default();
    };

    let mut luma_hist = [0u64; 256];
    let mut r_hist = [0u64; 256];
    let mut g_hist = [0u64; 256];
    let mut b_hist = [0u64; 256];
    let mut luma_sum = 0u64;
    let mut chroma_sum = 0u64;
    let mut count = 0u64;

    let _ = surface.with_data(|data| {
        if data.len() < min_len {
            return;
        }
        // Stride sampling for huge images keeps analysis sub-millisecond while preserving
        // statistical accuracy.
        let step = if width * height > 2_000_000 { 2 } else { 1 };
        let mut y = 0usize;
        while y < height {
            let row = &data[y * stride..y * stride + row_bytes];
            let mut x = 0usize;
            while x < width {
                let off = x * 4;
                let a = row[off + 3];
                if a > 0 {
                    let (b, g, r) = if a == 255 {
                        (row[off], row[off + 1], row[off + 2])
                    } else {
                        let a32 = a as u32;
                        let half = a32 / 2;
                        (
                            ((row[off] as u32 * 255 + half) / a32).min(255) as u8,
                            ((row[off + 1] as u32 * 255 + half) / a32).min(255) as u8,
                            ((row[off + 2] as u32 * 255 + half) / a32).min(255) as u8,
                        )
                    };
                    let luma =
                        ((77 * r as u32 + 150 * g as u32 + 29 * b as u32) >> 8).min(255) as usize;
                    let max_c = r.max(g).max(b);
                    let min_c = r.min(g).min(b);
                    r_hist[r as usize] += 1;
                    g_hist[g as usize] += 1;
                    b_hist[b as usize] += 1;
                    luma_hist[luma] += 1;
                    luma_sum += luma as u64;
                    chroma_sum += (max_c - min_c) as u64;
                    count += 1;
                }
                x += step;
            }
            y += step;
        }
    });

    if count == 0 {
        return Adjustments::default();
    }

    let percentile = |hist: &[u64; 256], frac: f64| -> f64 {
        let target = ((count as f64) * frac).ceil().max(1.0) as u64;
        let mut acc = 0u64;
        for (bin, &c) in hist.iter().enumerate() {
            acc += c;
            if acc >= target {
                return bin as f64 / 255.0;
            }
        }
        1.0
    };

    let l_p01 = percentile(&luma_hist, 0.01);
    let l_p50 = percentile(&luma_hist, 0.50);
    let l_p99 = percentile(&luma_hist, 0.99);

    let r_p01 = percentile(&r_hist, 0.01);
    let g_p01 = percentile(&g_hist, 0.01);
    let b_p01 = percentile(&b_hist, 0.01);
    let chan_p01 = r_p01.min(g_p01).min(b_p01);

    let r_p99 = percentile(&r_hist, 0.99);
    let g_p99 = percentile(&g_hist, 0.99);
    let b_p99 = percentile(&b_hist, 0.99);
    let chan_p99 = r_p99.max(g_p99).max(b_p99);

    let mean_luma = (luma_sum as f64 / count as f64) / 255.0;
    let avg_chroma = (chroma_sum as f64 / count as f64) / 255.0;

    // Effective dynamic span combining luma and channel bounds.
    let low_bound = 0.5 * (l_p01 + chan_p01);
    let high_bound = 0.5 * (l_p99 + chan_p99);
    let span = (high_bound - low_bound).max(0.05);

    // Balanced exposure nudge toward healthy midtones (avoiding over-brightening).
    let target_mid = 0.48;
    let mid_luma = 0.5 * (mean_luma + l_p50);
    let exposure = if (mid_luma - target_mid).abs() < 0.04 {
        0.0
    } else {
        ((target_mid / mid_luma.clamp(0.08, 0.92)).log2() * 0.45).clamp(-0.55, 0.55)
    };

    // Expand narrow dynamic range with gentle contrast.
    let contrast = if span < 0.88 {
        ((0.90 - span) * 0.60).clamp(0.0, 0.35)
    } else {
        0.0
    };

    // Recover clipped highlights and lift crushed shadows.
    let highlights = if high_bound > 0.88 && l_p50 < 0.65 {
        -((high_bound - 0.85) * 1.4).clamp(0.0, 0.35)
    } else {
        0.0
    };
    let shadows = if low_bound < 0.12 && mean_luma < 0.55 {
        ((0.18 - low_bound) * 1.4).clamp(0.0, 0.35)
    } else {
        0.0
    };

    // Gentle vibrance boost only for color images (skip near-monochrome photos).
    let vibrance = if avg_chroma < 0.025 {
        0.0
    } else {
        ((0.36 - avg_chroma) * 0.60).clamp(0.08, 0.22)
    };

    Adjustments {
        exposure,
        contrast,
        vibrance,
        highlights,
        shadows,
        ..Adjustments::default()
    }
}
