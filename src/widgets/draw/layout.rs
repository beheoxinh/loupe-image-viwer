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

//! Geometric transforms, cropping, clipboard image encoding, and layout/collage types.

use std::f64::consts::PI;

use adw::prelude::*;

use crate::deps::*;

use super::layers::LayerStack;
use super::tools::normalized_selection;
use super::{MAX_CANVAS_SIDE, canvas_size_error};

/// Upper bound on output pixel count for layout/collage allocations (128 MP ≈ 512 MiB ARGB32).
pub(super) const MAX_LAYOUT_PIXELS: u64 = 128_000_000;

/// Validate layout/collage output dimensions against both per-side limits and
/// [`MAX_LAYOUT_PIXELS`] so huge square dimensions (e.g. 16k × 16k = 1 GiB) are
/// rejected before allocation.
fn layout_size_error(width: i32, height: i32) -> Option<String> {
    if let Some(err) = canvas_size_error(width, height) {
        return Some(err);
    }
    let pixels = (width as u64).saturating_mul(height as u64);
    if pixels > MAX_LAYOUT_PIXELS {
        return Some(format!(
            "Output dimensions {width}×{height} ({pixels} px) exceed maximum {MAX_LAYOUT_PIXELS} pixels"
        ));
    }
    None
}

/// Aspect ratio presets for interactive crop (consumed by WS-5/WS-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CropAspect {
    #[default]
    Free,
    Original,
    Square1x1,
    Ratio4x3,
    Ratio16x9,
    Ratio4x5,
    Ratio3x2,
    A4,
}

/// 3×3 anchor grid for canvas resize / framing (consumed by WS-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor9 {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    #[default]
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// Backdrop fill style for canvas expansion and collage frames (consumed by WS-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameBackdrop {
    #[default]
    Transparent,
    White,
    Black,
    Solid([u8; 4]),
    BlurredPhoto,
}

/// Image scaling mode inside a collage cell (consumed by WS-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CellFitMode {
    #[default]
    Cover,
    Contain,
}

/// Predefined multi-photo collage layouts (consumed by WS-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayoutTemplate {
    TwoColumns,
    TwoRows,
    OneLeftTwoRight,
    OneTopTwoBottom,
    #[default]
    Grid2x2,
    ThreeColumns,
    HeroLeftThreeRight,
    Grid3x2,
    Grid3x3,
}

/// Configuration for resizing/framing a canvas (consumed by WS-7).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasLayoutConfig {
    pub target_width: i32,
    pub target_height: i32,
    pub anchor: Anchor9,
    pub backdrop: FrameBackdrop,
    pub padding: i32,
    pub corner_radius: f64,
    pub shadow_radius: f64,
}

impl Default for CanvasLayoutConfig {
    fn default() -> Self {
        Self {
            target_width: 1920,
            target_height: 1080,
            anchor: Anchor9::Center,
            backdrop: FrameBackdrop::Transparent,
            padding: 0,
            corner_radius: 0.0,
            shadow_radius: 0.0,
        }
    }
}

/// Configuration for multi-image collage generation (consumed by WS-7).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollageConfig {
    pub template: LayoutTemplate,
    pub width: i32,
    pub height: i32,
    pub spacing: i32,
    pub margin: i32,
    pub corner_radius: f64,
    pub fit_mode: CellFitMode,
    pub backdrop: FrameBackdrop,
}

impl Default for CollageConfig {
    fn default() -> Self {
        Self {
            template: LayoutTemplate::Grid2x2,
            width: 1920,
            height: 1920,
            spacing: 16,
            margin: 24,
            corner_radius: 12.0,
            fit_mode: CellFitMode::Cover,
            backdrop: FrameBackdrop::White,
        }
    }
}

impl CropAspect {
    /// Numeric width/height aspect ratio for `orig_w × orig_h`, or `None` for `Free`.
    #[allow(dead_code)]
    pub fn ratio(self, orig_w: i32, orig_h: i32) -> Option<f64> {
        match self {
            CropAspect::Free => None,
            CropAspect::Original => {
                if orig_w > 0 && orig_h > 0 {
                    Some(orig_w as f64 / orig_h as f64)
                } else {
                    None
                }
            }
            CropAspect::Square1x1 => Some(1.0),
            CropAspect::Ratio4x3 => Some(4.0 / 3.0),
            CropAspect::Ratio16x9 => Some(16.0 / 9.0),
            CropAspect::Ratio4x5 => Some(4.0 / 5.0),
            CropAspect::Ratio3x2 => Some(3.0 / 2.0),
            CropAspect::A4 => Some(210.0 / 297.0),
        }
    }
}

impl Anchor9 {
    /// Compute top-left `(x, y)` offset for `child_w × child_h` inside `container_w × container_h`.
    #[allow(dead_code)]
    pub fn offset(self, container_w: f64, container_h: f64, child_w: f64, child_h: f64) -> (f64, f64) {
        let dx = container_w - child_w;
        let dy = container_h - child_h;
        let x = match self {
            Anchor9::TopLeft | Anchor9::MiddleLeft | Anchor9::BottomLeft => 0.0,
            Anchor9::TopCenter | Anchor9::Center | Anchor9::BottomCenter => dx * 0.5,
            Anchor9::TopRight | Anchor9::MiddleRight | Anchor9::BottomRight => dx,
        };
        let y = match self {
            Anchor9::TopLeft | Anchor9::TopCenter | Anchor9::TopRight => 0.0,
            Anchor9::MiddleLeft | Anchor9::Center | Anchor9::MiddleRight => dy * 0.5,
            Anchor9::BottomLeft | Anchor9::BottomCenter | Anchor9::BottomRight => dy,
        };
        (x, y)
    }
}

impl CanvasLayoutConfig {
    /// Construct a framed layout sized to fit `src_w × src_h` inside an optional target aspect ratio.
    #[allow(dead_code)]
    pub fn for_aspect(src_w: i32, src_h: i32, aspect: Option<CropAspect>, padding: i32) -> Self {
        let sw = src_w.max(1) as f64;
        let sh = src_h.max(1) as f64;
        let pad = padding.max(0);
        let (inner_w, inner_h) = match aspect.and_then(|a| a.ratio(src_w, src_h)) {
            Some(r) if r > 0.0 && r.is_finite() => {
                if sw / sh >= r {
                    (sw, (sw / r).round())
                } else {
                    ((sh * r).round(), sh)
                }
            }
            _ => (sw, sh),
        };
        let target_width = (inner_w as i32).saturating_add(pad.saturating_mul(2)).clamp(1, MAX_CANVAS_SIDE);
        let target_height = (inner_h as i32).saturating_add(pad.saturating_mul(2)).clamp(1, MAX_CANVAS_SIDE);
        Self {
            target_width,
            target_height,
            padding: pad,
            ..Self::default()
        }
    }
}

impl LayoutTemplate {
    /// All 9 predefined collage layout templates in display order.
    #[allow(dead_code)]
    pub const ALL: [LayoutTemplate; 9] = [
        LayoutTemplate::TwoColumns,
        LayoutTemplate::TwoRows,
        LayoutTemplate::OneLeftTwoRight,
        LayoutTemplate::OneTopTwoBottom,
        LayoutTemplate::Grid2x2,
        LayoutTemplate::ThreeColumns,
        LayoutTemplate::HeroLeftThreeRight,
        LayoutTemplate::Grid3x2,
        LayoutTemplate::Grid3x3,
    ];

    /// Number of photo slots in this template.
    #[allow(dead_code)]
    pub fn slot_count(self) -> usize {
        match self {
            LayoutTemplate::TwoColumns | LayoutTemplate::TwoRows => 2,
            LayoutTemplate::OneLeftTwoRight
            | LayoutTemplate::OneTopTwoBottom
            | LayoutTemplate::ThreeColumns => 3,
            LayoutTemplate::Grid2x2 | LayoutTemplate::HeroLeftThreeRight => 4,
            LayoutTemplate::Grid3x2 => 6,
            LayoutTemplate::Grid3x3 => 9,
        }
    }

    /// Human-readable template name.
    #[allow(dead_code)]
    pub fn display_name(self) -> &'static str {
        match self {
            LayoutTemplate::TwoColumns => "2 Columns",
            LayoutTemplate::TwoRows => "2 Rows",
            LayoutTemplate::OneLeftTwoRight => "1 Left + 2 Right",
            LayoutTemplate::OneTopTwoBottom => "1 Top + 2 Bottom",
            LayoutTemplate::Grid2x2 => "2×2 Grid",
            LayoutTemplate::ThreeColumns => "3 Columns",
            LayoutTemplate::HeroLeftThreeRight => "Hero Left + 3 Right",
            LayoutTemplate::Grid3x2 => "3×2 Grid",
            LayoutTemplate::Grid3x3 => "3×3 Grid",
        }
    }

    /// Normalized `[0..1]` `(x, y, w, h)` slot rectangles covering the collage canvas.
    #[allow(dead_code)]
    pub fn slot_rects(self) -> Vec<(f64, f64, f64, f64)> {
        match self {
            LayoutTemplate::TwoColumns => vec![
                (0.0, 0.0, 0.5, 1.0),
                (0.5, 0.0, 0.5, 1.0),
            ],
            LayoutTemplate::TwoRows => vec![
                (0.0, 0.0, 1.0, 0.5),
                (0.0, 0.5, 1.0, 0.5),
            ],
            LayoutTemplate::OneLeftTwoRight => vec![
                (0.0, 0.0, 0.5, 1.0),
                (0.5, 0.0, 0.5, 0.5),
                (0.5, 0.5, 0.5, 0.5),
            ],
            LayoutTemplate::OneTopTwoBottom => vec![
                (0.0, 0.0, 1.0, 0.5),
                (0.0, 0.5, 0.5, 0.5),
                (0.5, 0.5, 0.5, 0.5),
            ],
            LayoutTemplate::Grid2x2 => vec![
                (0.0, 0.0, 0.5, 0.5),
                (0.5, 0.0, 0.5, 0.5),
                (0.0, 0.5, 0.5, 0.5),
                (0.5, 0.5, 0.5, 0.5),
            ],
            LayoutTemplate::ThreeColumns => {
                let w = 1.0 / 3.0;
                vec![
                    (0.0, 0.0, w, 1.0),
                    (w, 0.0, w, 1.0),
                    (2.0 * w, 0.0, 1.0 - 2.0 * w, 1.0),
                ]
            }
            LayoutTemplate::HeroLeftThreeRight => {
                let h = 1.0 / 3.0;
                vec![
                    (0.0, 0.0, 0.6, 1.0),
                    (0.6, 0.0, 0.4, h),
                    (0.6, h, 0.4, h),
                    (0.6, 2.0 * h, 0.4, 1.0 - 2.0 * h),
                ]
            }
            LayoutTemplate::Grid3x2 => {
                let w = 1.0 / 3.0;
                let mut out = Vec::with_capacity(6);
                for row in 0..2 {
                    let y = row as f64 * 0.5;
                    for col in 0..3 {
                        let x = col as f64 * w;
                        let cw = if col == 2 { 1.0 - x } else { w };
                        out.push((x, y, cw, 0.5));
                    }
                }
                out
            }
            LayoutTemplate::Grid3x3 => {
                let s = 1.0 / 3.0;
                let mut out = Vec::with_capacity(9);
                for row in 0..3 {
                    let y = row as f64 * s;
                    let ch = if row == 2 { 1.0 - y } else { s };
                    for col in 0..3 {
                        let x = col as f64 * s;
                        let cw = if col == 2 { 1.0 - x } else { s };
                        out.push((x, y, cw, ch));
                    }
                }
                out
            }
        }
    }

    /// Compute exact pixel `(x, y, w, h)` slot rectangles respecting `margin` and `spacing`.
    fn pixel_slot_rects(self, out_w: i32, out_h: i32, margin: i32, spacing: i32) -> Vec<(f64, f64, f64, f64)> {
        let m = (margin.max(0) as f64).min((out_w.min(out_h) as f64) * 0.45);
        let ix = m;
        let iy = m;
        let iw = (out_w as f64 - 2.0 * m).max(1.0);
        let ih = (out_h as f64 - 2.0 * m).max(1.0);
        let gap = (spacing.max(0) as f64).min(iw * 0.4).min(ih * 0.4);

        let split = |origin: f64, total: f64, count: usize| -> Vec<(f64, f64)> {
            let n = count as f64;
            let cell = ((total - gap * (n - 1.0)) / n).max(1.0);
            (0..count)
                .map(|i| (origin + i as f64 * (cell + gap), cell))
                .collect()
        };

        match self {
            LayoutTemplate::TwoColumns => {
                split(ix, iw, 2).into_iter().map(|(x, w)| (x, iy, w, ih)).collect()
            }
            LayoutTemplate::TwoRows => {
                split(iy, ih, 2).into_iter().map(|(y, h)| (ix, y, iw, h)).collect()
            }
            LayoutTemplate::OneLeftTwoRight => {
                let cols = split(ix, iw, 2);
                let rows = split(iy, ih, 2);
                vec![
                    (cols[0].0, iy, cols[0].1, ih),
                    (cols[1].0, rows[0].0, cols[1].1, rows[0].1),
                    (cols[1].0, rows[1].0, cols[1].1, rows[1].1),
                ]
            }
            LayoutTemplate::OneTopTwoBottom => {
                let cols = split(ix, iw, 2);
                let rows = split(iy, ih, 2);
                vec![
                    (ix, rows[0].0, iw, rows[0].1),
                    (cols[0].0, rows[1].0, cols[0].1, rows[1].1),
                    (cols[1].0, rows[1].0, cols[1].1, rows[1].1),
                ]
            }
            LayoutTemplate::Grid2x2 => {
                let cols = split(ix, iw, 2);
                let rows = split(iy, ih, 2);
                let mut out = Vec::with_capacity(4);
                for &(y, h) in &rows {
                    for &(x, w) in &cols {
                        out.push((x, y, w, h));
                    }
                }
                out
            }
            LayoutTemplate::ThreeColumns => {
                split(ix, iw, 3).into_iter().map(|(x, w)| (x, iy, w, ih)).collect()
            }
            LayoutTemplate::HeroLeftThreeRight => {
                let avail_w = (iw - gap).max(2.0);
                let left_w = avail_w * 0.6;
                let right_w = (avail_w - left_w).max(1.0);
                let right_x = ix + left_w + gap;
                let rows = split(iy, ih, 3);
                vec![
                    (ix, iy, left_w, ih),
                    (right_x, rows[0].0, right_w, rows[0].1),
                    (right_x, rows[1].0, right_w, rows[1].1),
                    (right_x, rows[2].0, right_w, rows[2].1),
                ]
            }
            LayoutTemplate::Grid3x2 => {
                let cols = split(ix, iw, 3);
                let rows = split(iy, ih, 2);
                let mut out = Vec::with_capacity(6);
                for &(y, h) in &rows {
                    for &(x, w) in &cols {
                        out.push((x, y, w, h));
                    }
                }
                out
            }
            LayoutTemplate::Grid3x3 => {
                let cols = split(ix, iw, 3);
                let rows = split(iy, ih, 3);
                let mut out = Vec::with_capacity(9);
                for &(y, h) in &rows {
                    for &(x, w) in &cols {
                        out.push((x, y, w, h));
                    }
                }
                out
            }
        }
    }
}

#[cfg(test)]
pub(super) fn crop_surface(
    surface: &mut cairo::ImageSurface,
    selection: (f64, f64, f64, f64),
) -> Option<cairo::ImageSurface> {
    surface.flush();
    let surf_w = surface.width();
    let surf_h = surface.height();
    if surf_w <= 0 || surf_h <= 0 {
        return None;
    }
    let (sx0, sy0, sx1, sy1) = normalized_selection(selection);
    let x0 = (sx0.floor() as i32).clamp(0, surf_w);
    let y0 = (sy0.floor() as i32).clamp(0, surf_h);
    let x1 = (sx1.ceil() as i32).clamp(0, surf_w);
    let y1 = (sy1.ceil() as i32).clamp(0, surf_h);

    let crop_w = x1 - x0;
    let crop_h = y1 - y0;
    if crop_w < 1 || crop_h < 1 {
        return None;
    }

    let src_stride = surface.stride().max(0) as usize;
    let row_bytes = (crop_w as usize).checked_mul(4)?;
    let src_data = surface.data().ok()?;

    let mut dst = cairo::ImageSurface::create(cairo::Format::ARgb32, crop_w, crop_h).ok()?;
    let dst_stride = dst.stride().max(0) as usize;
    if dst_stride < row_bytes
        || src_stride < (x0 as usize).saturating_mul(4).saturating_add(row_bytes)
    {
        return None;
    }
    {
        let mut dst_data = dst.data().ok()?;
        for row in 0..crop_h as usize {
            let src_off = (y0 as usize + row) * src_stride + (x0 as usize) * 4;
            let dst_off = row * dst_stride;
            dst_data[dst_off..dst_off + row_bytes]
                .copy_from_slice(&src_data[src_off..src_off + row_bytes]);
        }
    }
    dst.mark_dirty();
    Some(dst)
}

/// Crop an entire `LayerStack` to `selection`, preserving layer alignment.
pub(super) fn crop_layer_stack(
    stack: &mut LayerStack,
    selection: (f64, f64, f64, f64),
) -> bool {
    let cw = stack.width;
    let ch = stack.height;
    if cw <= 0 || ch <= 0 {
        return false;
    }
    let (sx0, sy0, sx1, sy1) = normalized_selection(selection);
    let x0 = (sx0.floor() as i32).clamp(0, cw);
    let y0 = (sy0.floor() as i32).clamp(0, ch);
    let x1 = (sx1.ceil() as i32).clamp(0, cw);
    let y1 = (sy1.ceil() as i32).clamp(0, ch);
    let crop_w = x1 - x0;
    let crop_h = y1 - y0;
    if crop_w < 1 || crop_h < 1 {
        return false;
    }

    let mut new_surfaces = Vec::with_capacity(stack.layers.len());
    for layer in &mut stack.layers {
        layer.surface.flush();
        let Ok(dst) = cairo::ImageSurface::create(cairo::Format::ARgb32, crop_w, crop_h) else {
            return false;
        };
        let Ok(cr) = cairo::Context::new(&dst) else {
            return false;
        };
        cr.set_operator(cairo::Operator::Source);
        let _ = cr.set_source_surface(
            &layer.surface,
            (layer.offset_x - x0) as f64,
            (layer.offset_y - y0) as f64,
        );
        let _ = cr.paint();
        drop(cr);
        dst.flush();
        new_surfaces.push(dst);
    }

    for (layer, surf) in stack.layers.iter_mut().zip(new_surfaces) {
        // Route through the choke point: it bakes live objects into the OLD surface
        // before the swap. A crop also zeroes the offsets below, so objects keeping
        // pre-crop layer-local coordinates would be sheared onto the wrong pixels by
        // the next rebake.
        layer.replace_surface(surf);
        layer.offset_x = 0;
        layer.offset_y = 0;
    }
    stack.width = crop_w;
    stack.height = crop_h;
    true
}

pub(super) fn rotate_surface_90(
    surface: &mut cairo::ImageSurface,
    clockwise: bool,
) -> Option<cairo::ImageSurface> {
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let src_stride = surface.stride().max(0) as usize;
    let src = surface.data().ok()?;

    let new_w = h;
    let new_h = w;
    let mut dst = cairo::ImageSurface::create(cairo::Format::ARgb32, new_w, new_h).ok()?;
    let dst_stride = dst.stride().max(0) as usize;
    {
        let mut dst_data = dst.data().ok()?;
        let w_u = w as usize;
        let h_u = h as usize;
        const TILE: usize = 32;
        for by in (0..h_u).step_by(TILE) {
            let y_end = (by + TILE).min(h_u);
            for bx in (0..w_u).step_by(TILE) {
                let x_end = (bx + TILE).min(w_u);
                for y in by..y_end {
                    let src_row = y * src_stride;
                    for x in bx..x_end {
                        let (dst_x, dst_y) = if clockwise {
                            (h_u - 1 - y, x)
                        } else {
                            (y, w_u - 1 - x)
                        };
                        let src_off = src_row + x * 4;
                        let dst_off = dst_y * dst_stride + dst_x * 4;
                        dst_data[dst_off..dst_off + 4].copy_from_slice(&src[src_off..src_off + 4]);
                    }
                }
            }
        }
    }
    dst.mark_dirty();
    Some(dst)
}

/// The bytes in one pixel row, when this surface can be flipped in place.
///
/// `None` means the flip must not be attempted. Both flips are pure in-place row
/// swaps: they allocate nothing and touch nothing outside the surface's own buffer,
/// so the checks here are the COMPLETE set of ways either one can fail. That is what
/// makes this usable as a probe: once it returns `Some`, the swap that follows cannot
/// fail. `flip_layer_stack_*` relies on exactly that to be atomic (see below).
///
/// Every check is repeated from the original in-body checks, including the stride
/// one, which the vertical flip did not have: a surface with fewer bytes per row than
/// `width * 4` (an `A8` mask, for instance) made the vertical swap index past the end
/// of the buffer and panic. Probing through one shared helper is what keeps the probe
/// and the swap from drifting apart.
fn flip_surface_viable_row_bytes(surface: &mut cairo::ImageSurface) -> Option<usize> {
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let stride = surface.stride().max(0) as usize;
    let row_bytes = (w as usize).checked_mul(4)?;
    if stride < row_bytes {
        return None;
    }
    // `data()` needs `&mut`; the guard ends with this statement and the flip below
    // re-acquires it. Only its availability is being tested here.
    if surface.data().is_err() {
        return None;
    }
    Some(row_bytes)
}

pub(super) fn flip_surface_horizontal(surface: &mut cairo::ImageSurface) -> bool {
    let Some(row_bytes) = flip_surface_viable_row_bytes(surface) else {
        return false;
    };
    let w = surface.width();
    let h = surface.height();
    let stride = surface.stride().max(0) as usize;
    let Ok(mut data) = surface.data() else {
        return false;
    };
    let w_u = w as usize;
    for y in 0..h as usize {
        let row_start = y * stride;
        let (pixels, _) = data[row_start..row_start + row_bytes].as_chunks_mut::<4>();
        for x in 0..(w_u / 2) {
            pixels.swap(x, w_u - 1 - x);
        }
    }
    drop(data);
    surface.mark_dirty();
    true
}

pub(super) fn flip_surface_vertical(surface: &mut cairo::ImageSurface) -> bool {
    let Some(row_bytes) = flip_surface_viable_row_bytes(surface) else {
        return false;
    };
    let h = surface.height();
    let stride = surface.stride().max(0) as usize;
    let Ok(mut data) = surface.data() else {
        return false;
    };
    let h_u = h as usize;
    let mut tmp = vec![0u8; row_bytes];
    for y in 0..(h_u / 2) {
        let top = y * stride;
        let bottom = (h_u - 1 - y) * stride;
        tmp.copy_from_slice(&data[top..top + row_bytes]);
        data.copy_within(bottom..bottom + row_bytes, top);
        data[bottom..bottom + row_bytes].copy_from_slice(&tmp);
    }
    drop(data);
    surface.mark_dirty();
    true
}

/// Rotate every layer in `stack` 90° clockwise or counter-clockwise.
pub(super) fn rotate_layer_stack_90(stack: &mut LayerStack, clockwise: bool) -> bool {
    let cw = stack.width;
    let ch = stack.height;
    let mut rotated = Vec::with_capacity(stack.layers.len());
    for layer in &mut stack.layers {
        let lw = layer.surface.width();
        let lh = layer.surface.height();
        let Some(surf) = rotate_surface_90(&mut layer.surface, clockwise) else {
            return false;
        };
        let (new_ox, new_oy) = if clockwise {
            (ch - (layer.offset_y + lh), layer.offset_x)
        } else {
            (layer.offset_y, cw - (layer.offset_x + lw))
        };
        rotated.push((surf, new_ox, new_oy));
    }
    for (layer, (surf, new_ox, new_oy)) in stack.layers.iter_mut().zip(rotated) {
        // Same choke point as crop: bake objects into the pre-rotation surface first,
        // or their unrotated layer-local geometry lands on rotated pixels.
        layer.replace_surface(surf);
        layer.offset_x = new_ox;
        layer.offset_y = new_oy;
    }
    stack.width = ch;
    stack.height = cw;
    true
}

/// Flip every layer in `stack` horizontally.
///
/// ATOMIC: nothing is mutated unless every layer can be flipped. The probe in
/// `flip_surface_viable_row_bytes` runs over all layers FIRST, so a stack with even one
/// unflippable surface is refused with its objects and bases completely intact.
///
/// That order is a correctness requirement, not tidiness. The flatten below is
/// destructive — eager rebaking means dropping the object list *is* the bake, so the
/// objects stop being re-editable and the base `Rc` is released. If a later layer then
/// failed the flip, callers (`flip_horizontal` draw.rs:3771, and the undo path at
/// history.rs:1415) return `false` BEFORE pushing an undo entry, so the damage would be
/// recorded nowhere and no Ctrl+Z could recover it. Crop and rotate were already atomic
/// because they build every new surface before mutating any layer; this probe is what
/// gives the flips the same property.
///
/// `ImageSurface::new` is not called anywhere in the flip path, so the probe cannot be
/// invalidated by allocation failure between the two passes.
pub(super) fn flip_layer_stack_horizontal(stack: &mut LayerStack) -> bool {
    let cw = stack.width;
    // FIRST PASS — mutate nothing.
    for layer in &mut stack.layers {
        if flip_surface_viable_row_bytes(&mut layer.surface).is_none() {
            return false;
        }
    }
    // SECOND PASS — the flip can no longer fail, so the flatten is safe to commit.
    for layer in &mut stack.layers {
        let lw = layer.surface.width();
        // CHOICE: flatten first, then flip IN PLACE — not clone-then-replace_surface.
        // A flip has the same surface dimensions, so it can be done in place, and
        // eager rebaking means the surface already holds base + objects: dropping the
        // object model IS the bake, exactly what `replace_surface` would do before
        // assigning. Assigning a clone would be a no-op anyway, because
        // `ImageSurface::clone` only bumps a refcount — the flip would still land on
        // the one shared allocation. Order matters: without the flatten, the objects
        // keep pre-flip layer-local geometry and the next rebake shears them.
        layer.flatten_objects();
        // The flip itself is NOT inside the assert: `debug_assert!` compiles out in a
        // release build, so wrapping the call would delete the flip from release. The
        // probe above runs the identical checks and nothing between the two allocates,
        // so this cannot fail — the assert only documents that for a later reader.
        let flipped = flip_surface_horizontal(&mut layer.surface);
        debug_assert!(flipped, "probed as viable, so the horizontal swap cannot fail");
        layer.offset_x = cw - (layer.offset_x + lw);
    }
    true
}

/// Flip every layer in `stack` vertically.
///
/// ATOMIC, for the same reason as the horizontal version above: probe every layer
/// before flattening anything, so a failed flip cannot destroy objects with no undo
/// entry recording it.
pub(super) fn flip_layer_stack_vertical(stack: &mut LayerStack) -> bool {
    let ch = stack.height;
    // FIRST PASS — mutate nothing.
    for layer in &mut stack.layers {
        if flip_surface_viable_row_bytes(&mut layer.surface).is_none() {
            return false;
        }
    }
    // SECOND PASS — safe to flatten and flip.
    for layer in &mut stack.layers {
        let lh = layer.surface.height();
        // CHOICE: flatten first, then flip in place — see the horizontal version above.
        layer.flatten_objects();
        // See the horizontal version: the call stays outside the assert so it survives
        // a release build, where `debug_assert!` is compiled out entirely.
        let flipped = flip_surface_vertical(&mut layer.surface);
        debug_assert!(flipped, "probed as viable, so the vertical swap cannot fail");
        layer.offset_y = ch - (layer.offset_y + lh);
    }
    true
}

pub(super) fn render_cropped_surface(
    surface: Option<&mut cairo::ImageSurface>,
    float: Option<(&mut cairo::ImageSurface, (f64, f64))>,
    selection: (f64, f64, f64, f64),
) -> Option<cairo::ImageSurface> {
    let (x0, y0, x1, y1) = normalized_selection(selection);
    let width_f = (x1 - x0).round().max(1.);
    let height_f = (y1 - y0).round().max(1.);
    if !width_f.is_finite()
        || !height_f.is_finite()
        || width_f > MAX_CANVAS_SIDE as f64
        || height_f > MAX_CANVAS_SIDE as f64
    {
        return None;
    }
    let width = width_f as i32;
    let height = height_f as i32;
    if canvas_size_error(width, height).is_some() {
        return None;
    }

    let cropped = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).ok()?;
    let cr = cairo::Context::new(&cropped).ok()?;

    if let Some(surface) = surface {
        surface.flush();
        let _ = cr.set_source_surface(surface, -x0, -y0);
        let _ = cr.paint();
    }

    if let Some((float_surf, float_pos)) = float {
        float_surf.flush();
        let _ = cr.set_source_surface(float_surf, float_pos.0 - x0, float_pos.1 - y0);
        let _ = cr.paint();
    }

    drop(cr);
    Some(cropped)
}

pub(super) fn encode_cropped_png(
    surface: Option<&mut cairo::ImageSurface>,
    float: Option<(&mut cairo::ImageSurface, (f64, f64))>,
    selection: (f64, f64, f64, f64),
) -> Option<Vec<u8>> {
    let mut cropped = render_cropped_surface(surface, float, selection)?;
    let width = cropped.width();
    let height = cropped.height();
    let row_bytes = (width as usize).checked_mul(4)?;
    let total_bytes = row_bytes.checked_mul(height as usize)?;
    let row_stride = i32::try_from(row_bytes).ok()?;
    cropped.flush();

    let stride = cropped.stride().max(0) as usize;
    let source = cropped.data().ok()?;
    if stride < row_bytes || source.len() < stride.checked_mul(height as usize)? {
        return None;
    }

    let mut pixels = vec![0u8; total_bytes];
    for row in 0..height as usize {
        for col in 0..width as usize {
            let src_idx = row * stride + col * 4;
            let dst_idx = (row * width as usize + col) * 4;
            let blue = source[src_idx] as u32;
            let green = source[src_idx + 1] as u32;
            let red = source[src_idx + 2] as u32;
            let alpha = source[src_idx + 3] as u32;

            let unpremultiply = |channel: u32| {
                (channel * 255 + alpha / 2)
                    .checked_div(alpha)
                    .map_or(0, |v| v.min(255) as u8)
            };

            pixels[dst_idx] = unpremultiply(red);
            pixels[dst_idx + 1] = unpremultiply(green);
            pixels[dst_idx + 2] = unpremultiply(blue);
            pixels[dst_idx + 3] = alpha as u8;
        }
    }
    drop(source);

    let bytes = glib::Bytes::from_owned(pixels);
    let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
        &bytes,
        gdk_pixbuf::Colorspace::Rgb,
        true,
        8,
        width,
        height,
        row_stride,
    );
    pixbuf.save_to_bufferv("png", &[]).ok()
}

pub(super) fn compute_paste_placement(
    src_width: i32,
    src_height: i32,
    canvas_width: f64,
    canvas_height: f64,
    selection: Option<(f64, f64, f64, f64)>,
) -> Option<(i32, i32, i32, i32)> {
    if canvas_width < 1. || canvas_height < 1. || src_width < 1 || src_height < 1 {
        return None;
    }

    let (origin_x, origin_y, slot_width, slot_height) = match selection {
        Some((x0, y0, x1, y1)) => {
            let (x0, y0, x1, y1) = normalized_selection((x0, y0, x1, y1));
            let cx0 = x0.clamp(0., canvas_width);
            let cy0 = y0.clamp(0., canvas_height);
            let cx1 = x1.clamp(0., canvas_width);
            let cy1 = y1.clamp(0., canvas_height);
            (cx0, cy0, cx1 - cx0, cy1 - cy0)
        }
        None => (0., 0., canvas_width, canvas_height),
    };

    let target_x = (origin_x.round() as i32).clamp(0, canvas_width as i32);
    let target_y = (origin_y.round() as i32).clamp(0, canvas_height as i32);
    let avail_w = (canvas_width as i32 - target_x).min(slot_width.round() as i32);
    let avail_h = (canvas_height as i32 - target_y).min(slot_height.round() as i32);
    if avail_w < 1 || avail_h < 1 {
        return None;
    }

    let scale = (avail_w as f64 / src_width as f64)
        .min(avail_h as f64 / src_height as f64)
        .min(1.);

    let width = ((src_width as f64 * scale).round() as i32).clamp(1, avail_w);
    let height = ((src_height as f64 * scale).round() as i32).clamp(1, avail_h);
    Some((target_x, target_y, width, height))
}

pub(super) fn prepare_paste_pixbuf(
    pixbuf: &gdk_pixbuf::Pixbuf,
    canvas_width: f64,
    canvas_height: f64,
    selection: Option<(f64, f64, f64, f64)>,
) -> Result<Option<(i32, i32, gdk_pixbuf::Pixbuf)>, glib::Error> {
    let Some((target_x, target_y, width, height)) = compute_paste_placement(
        pixbuf.width(),
        pixbuf.height(),
        canvas_width,
        canvas_height,
        selection,
    ) else {
        return Ok(None);
    };

    let Some(scaled) = pixbuf.scale_simple(width, height, gdk_pixbuf::InterpType::Bilinear) else {
        return Ok(None);
    };
    let scaled = if scaled.has_alpha() {
        scaled
    } else {
        scaled
            .add_alpha(false, 0, 0, 0)
            .map_err(|e| glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string()))?
    };

    Ok(Some((target_x, target_y, scaled)))
}

pub(super) fn paste_pixbuf_onto_surface(
    surface: &mut cairo::ImageSurface,
    pixbuf: &gdk_pixbuf::Pixbuf,
    target_x: i32,
    target_y: i32,
) -> bool {
    let Ok(cr) = cairo::Context::new(&*surface) else {
        return false;
    };
    cr.rectangle(
        target_x as f64,
        target_y as f64,
        pixbuf.width() as f64,
        pixbuf.height() as f64,
    );
    cr.clip();
    cr.set_operator(cairo::Operator::Over);
    cr.set_source_pixbuf(pixbuf, target_x as f64, target_y as f64);
    let _ = cr.paint();
    drop(cr);
    surface.flush();
    true
}

// ============================================================================
// WS-7.1: Interactive Crop & -45°..+45° Straighten
// ============================================================================

/// Active drag handle on an interactive crop rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum CropHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Move,
}

/// Interactive crop and straighten state in image coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(dead_code)]
pub struct InteractiveCropState {
    /// Crop rectangle `(x, y, width, height)` in image pixel coordinates.
    pub rect: (f64, f64, f64, f64),
    pub aspect: CropAspect,
    pub straighten_deg: f64,
    pub auto_inscribe: bool,
    pub active_handle: Option<CropHandle>,
}

impl Default for InteractiveCropState {
    fn default() -> Self {
        Self {
            rect: (0.0, 0.0, 0.0, 0.0),
            aspect: CropAspect::Free,
            straighten_deg: 0.0,
            auto_inscribe: true,
            active_handle: None,
        }
    }
}

impl InteractiveCropState {
    const MIN_SIZE: f64 = 8.0;

    /// Initialize crop state covering the full `img_w × img_h` image.
    #[allow(dead_code)]
    pub fn new(img_w: i32, img_h: i32) -> Self {
        Self {
            rect: (0.0, 0.0, img_w.max(0) as f64, img_h.max(0) as f64),
            ..Self::default()
        }
    }

    /// Hit-test pointer `(px, py)` against the 8 crop handles and interior move region.
    #[allow(dead_code)]
    pub fn hit_test(&self, px: f64, py: f64, handle_radius: f64) -> Option<CropHandle> {
        let (x, y, w, h) = self.rect;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let r = handle_radius.max(1.0);
        let x1 = x + w;
        let y1 = y + h;

        let corners = [
            (CropHandle::TopLeft, x, y),
            (CropHandle::TopRight, x1, y),
            (CropHandle::BottomRight, x1, y1),
            (CropHandle::BottomLeft, x, y1),
        ];
        let mut best_corner: Option<(CropHandle, f64)> = None;
        for (handle, hx, hy) in corners {
            let dist = (px - hx).hypot(py - hy);
            if dist <= r && best_corner.is_none_or(|(_, best)| dist < best) {
                best_corner = Some((handle, dist));
            }
        }
        if let Some((handle, _)) = best_corner {
            return Some(handle);
        }

        let in_x = px >= x - r && px <= x1 + r;
        let in_y = py >= y - r && py <= y1 + r;
        if in_x && (py - y).abs() <= r {
            return Some(CropHandle::Top);
        }
        if in_x && (py - y1).abs() <= r {
            return Some(CropHandle::Bottom);
        }
        if in_y && (px - x).abs() <= r {
            return Some(CropHandle::Left);
        }
        if in_y && (px - x1).abs() <= r {
            return Some(CropHandle::Right);
        }

        if px >= x && px <= x1 && py >= y && py <= y1 {
            Some(CropHandle::Move)
        } else {
            None
        }
    }

    /// Drag the currently active handle to image point `(px, py)` within `(bounds_w, bounds_h)`.
    #[allow(dead_code)]
    pub fn drag_to(&mut self, px: f64, py: f64, bounds_w: f64, bounds_h: f64) {
        let Some(handle) = self.active_handle else {
            return;
        };
        let bw = bounds_w.max(1.0);
        let bh = bounds_h.max(1.0);
        let min_s = Self::MIN_SIZE.min(bw).min(bh);
        let (x0, y0, w0, h0) = self.rect;
        let x1 = x0 + w0;
        let y1 = y0 + h0;

        if handle == CropHandle::Move {
            let w = w0.clamp(min_s, bw);
            let h = h0.clamp(min_s, bh);
            let nx = (px - w * 0.5).clamp(0.0, bw - w);
            let ny = (py - h * 0.5).clamp(0.0, bh - h);
            self.rect = (nx, ny, w, h);
            return;
        }

        let px = px.clamp(0.0, bw);
        let py = py.clamp(0.0, bh);
        let ratio = self.aspect.ratio(bw.round() as i32, bh.round() as i32);

        let (mut nx0, mut ny0, mut nx1, mut ny1) = (x0, y0, x1, y1);
        match handle {
            CropHandle::TopLeft => {
                nx0 = px.min(x1 - min_s);
                ny0 = py.min(y1 - min_s);
            }
            CropHandle::TopRight => {
                nx1 = px.max(x0 + min_s);
                ny0 = py.min(y1 - min_s);
            }
            CropHandle::BottomRight => {
                nx1 = px.max(x0 + min_s);
                ny1 = py.max(y0 + min_s);
            }
            CropHandle::BottomLeft => {
                nx0 = px.min(x1 - min_s);
                ny1 = py.max(y0 + min_s);
            }
            CropHandle::Top => {
                ny0 = py.min(y1 - min_s);
            }
            CropHandle::Bottom => {
                ny1 = py.max(y0 + min_s);
            }
            CropHandle::Left => {
                nx0 = px.min(x1 - min_s);
            }
            CropHandle::Right => {
                nx1 = px.max(x0 + min_s);
            }
            CropHandle::Move => {}
        }

        if let Some(r) = ratio {
            let (mut w, mut h) = ((nx1 - nx0).max(min_s), (ny1 - ny0).max(min_s));
            let fit_aspect = |max_w: f64, max_h: f64, w: f64, h: f64, prefer_w: bool| -> (f64, f64) {
                let (mut fw, mut fh) = if prefer_w {
                    (w, w / r)
                } else {
                    (h * r, h)
                };
                if fw > max_w {
                    fw = max_w;
                    fh = fw / r;
                }
                if fh > max_h {
                    fh = max_h;
                    fw = fh * r;
                }
                if fw < min_s {
                    fw = min_s.min(max_w);
                    fh = (fw / r).min(max_h);
                }
                if fh < min_s {
                    fh = min_s.min(max_h);
                    fw = (fh * r).min(max_w);
                }
                (fw, fh)
            };

            match handle {
                CropHandle::TopLeft => {
                    let (fw, fh) = fit_aspect(x1, y1, w, h, (x1 - px) >= (y1 - py) * r);
                    nx0 = x1 - fw;
                    ny0 = y1 - fh;
                }
                CropHandle::TopRight => {
                    let (fw, fh) = fit_aspect(bw - x0, y1, w, h, (px - x0) >= (y1 - py) * r);
                    nx1 = x0 + fw;
                    ny0 = y1 - fh;
                }
                CropHandle::BottomRight => {
                    let (fw, fh) = fit_aspect(bw - x0, bh - y0, w, h, (px - x0) >= (py - y0) * r);
                    nx1 = x0 + fw;
                    ny1 = y0 + fh;
                }
                CropHandle::BottomLeft => {
                    let (fw, fh) = fit_aspect(x1, bh - y0, w, h, (x1 - px) >= (py - y0) * r);
                    nx0 = x1 - fw;
                    ny1 = y0 + fh;
                }
                CropHandle::Top | CropHandle::Bottom => {
                    let max_h = if handle == CropHandle::Top { y1 } else { bh - y0 };
                    let (fw, fh) = fit_aspect(bw, max_h, w, h, false);
                    let cx = ((x0 + x1) * 0.5).clamp(fw * 0.5, bw - fw * 0.5);
                    nx0 = cx - fw * 0.5;
                    nx1 = cx + fw * 0.5;
                    if handle == CropHandle::Top {
                        ny0 = y1 - fh;
                    } else {
                        ny1 = y0 + fh;
                    }
                }
                CropHandle::Left | CropHandle::Right => {
                    let max_w = if handle == CropHandle::Left { x1 } else { bw - x0 };
                    let (fw, fh) = fit_aspect(max_w, bh, w, h, true);
                    let cy = ((y0 + y1) * 0.5).clamp(fh * 0.5, bh - fh * 0.5);
                    ny0 = cy - fh * 0.5;
                    ny1 = cy + fh * 0.5;
                    if handle == CropHandle::Left {
                        nx0 = x1 - fw;
                    } else {
                        nx1 = x0 + fw;
                    }
                }
                CropHandle::Move => {
                    let _ = (&mut w, &mut h);
                }
            }
        }

        self.rect = (nx0, ny0, (nx1 - nx0).max(min_s), (ny1 - ny0).max(min_s));
        self.clamp_to_bounds(bw, bh);
    }

    /// Translate or resize the active handle by delta `(dx, dy)` within `(bounds_w, bounds_h)`.
    #[allow(dead_code)]
    pub fn drag_by(&mut self, dx: f64, dy: f64, bounds_w: f64, bounds_h: f64) {
        let Some(handle) = self.active_handle else {
            return;
        };
        let (x, y, w, h) = self.rect;
        let (tx, ty) = match handle {
            CropHandle::TopLeft => (x + dx, y + dy),
            CropHandle::Top => (x + w * 0.5, y + dy),
            CropHandle::TopRight => (x + w + dx, y + dy),
            CropHandle::Right => (x + w + dx, y + h * 0.5),
            CropHandle::BottomRight => (x + w + dx, y + h + dy),
            CropHandle::Bottom => (x + w * 0.5, y + h + dy),
            CropHandle::BottomLeft => (x + dx, y + h + dy),
            CropHandle::Left => (x + dx, y + h * 0.5),
            CropHandle::Move => (x + w * 0.5 + dx, y + h * 0.5 + dy),
        };
        self.drag_to(tx, ty, bounds_w, bounds_h);
    }

    /// Clamp `self.rect` inside `[0, bounds_w] × [0, bounds_h]` while preserving valid size.
    #[allow(dead_code)]
    pub fn clamp_to_bounds(&mut self, bounds_w: f64, bounds_h: f64) {
        let bw = bounds_w.max(1.0);
        let bh = bounds_h.max(1.0);
        let min_s = Self::MIN_SIZE.min(bw).min(bh);
        let (mut x, mut y, mut w, mut h) = self.rect;
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            self.rect = (0.0, 0.0, bw, bh);
            return;
        }
        w = w.clamp(min_s, bw);
        h = h.clamp(min_s, bh);
        x = x.clamp(0.0, bw - w);
        y = y.clamp(0.0, bh - h);
        self.rect = (x, y, w, h);
    }

    /// Enforce `self.aspect` on `self.rect` centered around its current center within `(orig_w, orig_h)`.
    #[allow(dead_code)]
    pub fn clamp_to_aspect(&mut self, orig_w: i32, orig_h: i32) {
        let bw = orig_w.max(1) as f64;
        let bh = orig_h.max(1) as f64;
        self.clamp_to_bounds(bw, bh);

        let Some(ratio) = self.aspect.ratio(orig_w, orig_h) else {
            return;
        };
        if !ratio.is_finite() || ratio <= 0.0 {
            return;
        }

        let (x, y, w, h) = self.rect;
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let area = (w * h).max(1.0);
        let mut nw = (area * ratio).sqrt();
        let mut nh = nw / ratio;
        if nw > bw {
            nw = bw;
            nh = nw / ratio;
        }
        if nh > bh {
            nh = bh;
            nw = nh * ratio;
        }
        let nx = (cx - nw * 0.5).clamp(0.0, (bw - nw).max(0.0));
        let ny = (cy - nh * 0.5).clamp(0.0, (bh - nh).max(0.0));
        self.rect = (nx, ny, nw, nh);
    }
}

/// Compute the largest axis-aligned inscribed rectangle `(x, y, width, height)` inside `w × h`
/// after rotating by `angle_deg` (`-45.0..=45.0`) so zero empty corners remain.
#[allow(dead_code)]
pub fn inscribed_straighten_rect(w: i32, h: i32, angle_deg: f64) -> (i32, i32, i32, i32) {
    if w <= 0 || h <= 0 {
        return (0, 0, 0, 0);
    }
    let clamped_deg = if angle_deg.is_finite() {
        angle_deg.clamp(-45.0, 45.0)
    } else {
        0.0
    };
    let theta = clamped_deg.abs().to_radians();
    if theta < 1e-9 {
        return (0, 0, w, h);
    }

    let w_f = w as f64;
    let h_f = h as f64;
    let (long_side, short_side) = if w >= h { (w_f, h_f) } else { (h_f, w_f) };
    let (sin_a, cos_a) = theta.sin_cos();
    let sin_2a = 2.0 * sin_a * cos_a;

    let (long_in, short_in) = if short_side <= long_side * sin_2a {
        (short_side / (2.0 * sin_a), short_side / (2.0 * cos_a))
    } else {
        let cos_2a = cos_a * cos_a - sin_a * sin_a;
        (
            (long_side * cos_a - short_side * sin_a) / cos_2a,
            (short_side * cos_a - long_side * sin_a) / cos_2a,
        )
    };

    let (in_w_f, in_h_f) = if w >= h {
        (long_in, short_in)
    } else {
        (short_in, long_in)
    };

    let out_w = (in_w_f.floor() as i32).clamp(1, w);
    let out_h = (in_h_f.floor() as i32).clamp(1, h);
    let x = (w - out_w) / 2;
    let y = (h - out_h) / 2;
    (x, y, out_w, out_h)
}

/// Read an immutable `cairo::ImageSurface` into tightly packed premultiplied BGRA bytes.
fn surface_to_argb32_bytes(src: &cairo::ImageSurface) -> anyhow::Result<(i32, i32, Vec<u8>)> {
    let w = src.width();
    let h = src.height();
    if let Some(err) = canvas_size_error(w, h) {
        anyhow::bail!("{err}");
    }
    src.flush();

    let mut copy = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)
        .map_err(|e| anyhow::anyhow!("Failed to allocate working surface: {e}"))?;
    {
        let cr = cairo::Context::new(&copy)
            .map_err(|e| anyhow::anyhow!("Failed to create Cairo context: {e}"))?;
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_surface(src, 0.0, 0.0)
            .map_err(|e| anyhow::anyhow!("Failed to copy source surface: {e}"))?;
        cr.paint()
            .map_err(|e| anyhow::anyhow!("Failed to paint source surface: {e}"))?;
    }
    copy.flush();

    let stride = copy.stride().max(0) as usize;
    let row_bytes = (w as usize)
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("Row byte count overflow"))?;
    let total_bytes = row_bytes
        .checked_mul(h as usize)
        .ok_or_else(|| anyhow::anyhow!("Total byte count overflow"))?;
    let data = copy
        .data()
        .map_err(|e| anyhow::anyhow!("Failed to lock surface pixels: {e}"))?;
    if stride < row_bytes || data.len() < stride.saturating_mul(h as usize) {
        anyhow::bail!("Unexpected Cairo surface stride {stride} for width {w}");
    }

    let mut out = vec![0u8; total_bytes];
    for row in 0..h as usize {
        let s_off = row * stride;
        let d_off = row * row_bytes;
        out[d_off..d_off + row_bytes].copy_from_slice(&data[s_off..s_off + row_bytes]);
    }
    Ok((w, h, out))
}

/// Write tightly packed premultiplied BGRA bytes into a new `ARgb32` Cairo image surface.
fn bytes_to_image_surface(w: i32, h: i32, bytes: &[u8]) -> anyhow::Result<cairo::ImageSurface> {
    if let Some(err) = canvas_size_error(w, h) {
        anyhow::bail!("{err}");
    }
    let row_bytes = (w as usize)
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("Row byte count overflow"))?;
    let expected = row_bytes
        .checked_mul(h as usize)
        .ok_or_else(|| anyhow::anyhow!("Total byte count overflow"))?;
    anyhow::ensure!(bytes.len() == expected, "Pixel buffer length mismatch");

    let mut dst = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)
        .map_err(|e| anyhow::anyhow!("Failed to create output surface: {e}"))?;
    let dst_stride = dst.stride().max(0) as usize;
    {
        let mut dst_data = dst
            .data()
            .map_err(|e| anyhow::anyhow!("Failed to lock output surface: {e}"))?;
        if dst_stride < row_bytes || dst_data.len() < dst_stride.saturating_mul(h as usize) {
            anyhow::bail!("Unexpected output surface stride {dst_stride}");
        }
        for row in 0..h as usize {
            let s_off = row * row_bytes;
            let d_off = row * dst_stride;
            dst_data[d_off..d_off + row_bytes].copy_from_slice(&bytes[s_off..s_off + row_bytes]);
        }
    }
    dst.mark_dirty();
    Ok(dst)
}

#[inline]
fn catmull_rom_weights(t: f64) -> [f64; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    ]
}

#[inline]
fn sample_bicubic_bgra(src: &[u8], w: i32, h: i32, sx: f64, sy: f64) -> [u8; 4] {
    let wf = w as f64;
    let hf = h as f64;
    if sx < -0.5 || sx > wf - 0.5 || sy < -0.5 || sy > hf - 0.5 {
        return [0, 0, 0, 0];
    }
    let sx_c = sx.clamp(0.0, wf - 1.0);
    let sy_c = sy.clamp(0.0, hf - 1.0);

    let ix = sx_c.floor() as i32;
    let iy = sy_c.floor() as i32;
    let wx = catmull_rom_weights(sx_c - ix as f64);
    let wy = catmull_rom_weights(sy_c - iy as f64);

    let w_usize = w as usize;
    let mut acc = [0.0_f64; 4];
    for dy in -1..=2 {
        let py = (iy + dy).clamp(0, h - 1) as usize;
        let wy_k = wy[(dy + 1) as usize];
        let row_off = py * w_usize;
        for dx in -1..=2 {
            let px = (ix + dx).clamp(0, w - 1) as usize;
            let weight = wx[(dx + 1) as usize] * wy_k;
            let idx = (row_off + px) * 4;
            acc[0] += src[idx] as f64 * weight;
            acc[1] += src[idx + 1] as f64 * weight;
            acc[2] += src[idx + 2] as f64 * weight;
            acc[3] += src[idx + 3] as f64 * weight;
        }
    }

    let a = acc[3].round().clamp(0.0, 255.0) as u8;
    let a_max = a as f64;
    [
        acc[0].round().clamp(0.0, a_max) as u8,
        acc[1].round().clamp(0.0, a_max) as u8,
        acc[2].round().clamp(0.0, a_max) as u8,
        a,
    ]
}

/// Rotate `src` smoothly by `angle_deg` (`-45.0..=45.0`) using Catmull-Rom bicubic sampling and
/// crop to `crop_rect` (or the largest inscribed rectangle when `auto_inscribe` is `true`).
#[allow(dead_code)]
pub fn apply_straighten_and_crop(
    src: &cairo::ImageSurface,
    angle_deg: f64,
    crop_rect: Option<(i32, i32, i32, i32)>,
    auto_inscribe: bool,
) -> anyhow::Result<cairo::ImageSurface> {
    let (src_w, src_h, src_bytes) = surface_to_argb32_bytes(src)?;
    let clamped_deg = if angle_deg.is_finite() {
        angle_deg.clamp(-45.0, 45.0)
    } else {
        anyhow::bail!("Invalid straighten angle: {angle_deg}");
    };

    let (rx, ry, out_w, out_h) = match crop_rect {
        Some((x, y, w, h)) => {
            if let Some(err) = canvas_size_error(w, h) {
                anyhow::bail!("{err}");
            }
            (x, y, w, h)
        }
        None if auto_inscribe => inscribed_straighten_rect(src_w, src_h, clamped_deg),
        None => (0, 0, src_w, src_h),
    };

    let out_w_u = out_w as usize;
    let out_h_u = out_h as usize;
    let out_row_bytes = out_w_u
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("Output row size overflow"))?;
    let out_total_bytes = out_row_bytes
        .checked_mul(out_h_u)
        .ok_or_else(|| anyhow::anyhow!("Output buffer size overflow"))?;

    if clamped_deg.abs() < 1e-6 && rx >= 0 && ry >= 0 && rx + out_w <= src_w && ry + out_h <= src_h {
        let mut out = vec![0u8; out_total_bytes];
        let src_row_bytes = (src_w as usize) * 4;
        for row in 0..out_h_u {
            let s_off = (ry as usize + row) * src_row_bytes + (rx as usize) * 4;
            let d_off = row * out_row_bytes;
            out[d_off..d_off + out_row_bytes]
                .copy_from_slice(&src_bytes[s_off..s_off + out_row_bytes]);
        }
        return bytes_to_image_surface(out_w, out_h, &out);
    }

    let theta = clamped_deg.to_radians();
    let (sin_a, cos_a) = theta.sin_cos();
    let cx = src_w as f64 * 0.5;
    let cy = src_h as f64 * 0.5;
    let mut out = vec![0u8; out_total_bytes];

    let render_rows = |y_start: usize, chunk: &mut [u8]| {
        for (local_y, row_buf) in chunk.chunks_exact_mut(out_row_bytes).enumerate() {
            let oy = y_start + local_y;
            let dy = (ry as f64 + oy as f64 + 0.5) - cy;
            for ox in 0..out_w_u {
                let dx = (rx as f64 + ox as f64 + 0.5) - cx;
                let sx = cx + dx * cos_a + dy * sin_a - 0.5;
                let sy = cy - dx * sin_a + dy * cos_a - 0.5;
                let px = sample_bicubic_bgra(&src_bytes, src_w, src_h, sx, sy);
                let off = ox * 4;
                row_buf[off..off + 4].copy_from_slice(&px);
            }
        }
    };

    let pixel_work = out_w_u.saturating_mul(out_h_u);
    if pixel_work >= 131_072 {
        let threads = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .clamp(1, 8)
            .min(out_h_u);
        let rows_per_chunk = out_h_u.div_ceil(threads);
        std::thread::scope(|s| {
            for (chunk_idx, chunk) in out
                .chunks_mut(rows_per_chunk * out_row_bytes)
                .enumerate()
            {
                let y_start = chunk_idx * rows_per_chunk;
                s.spawn(move || render_rows(y_start, chunk));
            }
        });
    } else {
        render_rows(0, &mut out);
    }

    bytes_to_image_surface(out_w, out_h, &out)
}

// ============================================================================
// WS-7.2: Lanczos-3 Image Resize
// ============================================================================

#[inline]
fn lanczos3_kernel(x: f64) -> f64 {
    const A: f64 = 3.0;
    let ax = x.abs();
    if ax < 1e-8 {
        1.0
    } else if ax >= A {
        0.0
    } else {
        let pix = PI * ax;
        (A * pix.sin() * (pix / A).sin()) / (pix * pix)
    }
}

struct ResampleTable {
    taps: Vec<(usize, usize)>, // (start_idx, len) into `weights`
    weights: Vec<f32>,
}

fn build_lanczos3_table(src_len: usize, dst_len: usize) -> ResampleTable {
    let scale = dst_len as f64 / src_len as f64;
    let filter_scale = scale.min(1.0);
    let support = 3.0 / filter_scale;
    let max_taps_per_dst = (support.ceil() as usize) * 2 + 2;

    let mut taps = Vec::with_capacity(dst_len);
    let mut weights = Vec::with_capacity(dst_len * max_taps_per_dst);

    for dst_i in 0..dst_len {
        let src_center = (dst_i as f64 + 0.5) / scale - 0.5;
        let tap_min = (src_center - support).floor() as isize;
        let tap_max = (src_center + support).ceil() as isize;

        let clamped_min = tap_min.clamp(0, src_len as isize - 1) as usize;
        let clamped_max = tap_max.clamp(0, src_len as isize - 1) as usize;
        let start_idx = weights.len();

        // Accumulate clamped-edge taps cleanly onto [0, src_len - 1]
        let span = clamped_max - clamped_min + 1;
        weights.resize(start_idx + span, 0.0_f32);
        let mut sum = 0.0_f64;
        for tap in tap_min..=tap_max {
            let clamped = tap.clamp(0, src_len as isize - 1) as usize;
            let w = lanczos3_kernel((src_center - tap as f64) * filter_scale);
            weights[start_idx + (clamped - clamped_min)] += w as f32;
            sum += w;
        }

        if sum.abs() > 1e-12 {
            let inv = (1.0 / sum) as f32;
            for w in &mut weights[start_idx..start_idx + span] {
                *w *= inv;
            }
        } else {
            weights[start_idx] = 1.0;
        }
        taps.push((clamped_min, span));
    }

    ResampleTable { taps, weights }
}

/// Resize `src` to `target_w × target_h` using two-pass separable Lanczos-3 resampling.
#[allow(dead_code)]
pub fn resize_image_lanczos3(
    src: &cairo::ImageSurface,
    target_w: i32,
    target_h: i32,
) -> anyhow::Result<cairo::ImageSurface> {
    if let Some(err) = canvas_size_error(target_w, target_h) {
        anyhow::bail!("{err}");
    }
    let (src_w, src_h, src_bytes) = surface_to_argb32_bytes(src)?;
    if src_w == target_w && src_h == target_h {
        return bytes_to_image_surface(target_w, target_h, &src_bytes);
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = target_w as usize;
    let dh = target_h as usize;

    let horiz = build_lanczos3_table(sw, dw);
    let vert = build_lanczos3_table(sh, dh);

    // Precompute prefix offsets into horiz.weights and vert.weights
    let mut h_offsets = Vec::with_capacity(dw);
    let mut acc_off = 0usize;
    for &(_, len) in &horiz.taps {
        h_offsets.push(acc_off);
        acc_off += len;
    }
    let mut v_offsets = Vec::with_capacity(dh);
    let mut v_acc_off = 0usize;
    for &(_, len) in &vert.taps {
        v_offsets.push(v_acc_off);
        v_acc_off += len;
    }

    let temp_pixels = dw
        .checked_mul(sh)
        .ok_or_else(|| anyhow::anyhow!("Resize intermediate dimensions overflow"))?;
    if temp_pixels > 128_000_000 {
        anyhow::bail!("Resize intermediate dimensions too large ({dw}x{sh})");
    }
    let temp_floats = temp_pixels
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("Resize intermediate buffer overflow"))?;
    let out_bytes = dw
        .checked_mul(dh)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("Resize output buffer overflow"))?;
    let mut temp = vec![0.0_f32; temp_floats];
    let horiz_row_pass = |y_start: usize, chunk: &mut [f32]| {
        let out_row_floats = dw * 4;
        for (local_y, dst_row) in chunk.chunks_exact_mut(out_row_floats).enumerate() {
            let y = y_start + local_y;
            let src_row = &src_bytes[y * sw * 4..(y + 1) * sw * 4];
            for dx in 0..dw {
                let (tap_start, tap_len) = horiz.taps[dx];
                let w_slice = &horiz.weights[h_offsets[dx]..h_offsets[dx] + tap_len];
                let mut acc = [0.0_f32; 4];
                for (k, &weight) in w_slice.iter().enumerate() {
                    let s_off = (tap_start + k) * 4;
                    acc[0] += src_row[s_off] as f32 * weight;
                    acc[1] += src_row[s_off + 1] as f32 * weight;
                    acc[2] += src_row[s_off + 2] as f32 * weight;
                    acc[3] += src_row[s_off + 3] as f32 * weight;
                }
                let d_off = dx * 4;
                dst_row[d_off..d_off + 4].copy_from_slice(&acc);
            }
        }
    };

    let work_pixels = (dw * sh).max(dw * dh);
    let parallel_threads = if work_pixels >= 131_072 {
        std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .clamp(1, 8)
    } else {
        1
    };

    if parallel_threads > 1 && sh >= parallel_threads {
        let rows_per_chunk = sh.div_ceil(parallel_threads);
        let row_floats = dw * 4;
        std::thread::scope(|s| {
            for (idx, chunk) in temp.chunks_mut(rows_per_chunk * row_floats).enumerate() {
                let y_start = idx * rows_per_chunk;
                let h_ref = &horiz;
                let h_off_ref = &h_offsets;
                let src_ref = &src_bytes;
                s.spawn(move || {
                    for (local_y, dst_row) in chunk.chunks_exact_mut(row_floats).enumerate() {
                        let y = y_start + local_y;
                        let src_row = &src_ref[y * sw * 4..(y + 1) * sw * 4];
                        for dx in 0..dw {
                            let (tap_start, tap_len) = h_ref.taps[dx];
                            let w_slice = &h_ref.weights[h_off_ref[dx]..h_off_ref[dx] + tap_len];
                            let mut acc = [0.0_f32; 4];
                            for (k, &weight) in w_slice.iter().enumerate() {
                                let s_off = (tap_start + k) * 4;
                                acc[0] += src_row[s_off] as f32 * weight;
                                acc[1] += src_row[s_off + 1] as f32 * weight;
                                acc[2] += src_row[s_off + 2] as f32 * weight;
                                acc[3] += src_row[s_off + 3] as f32 * weight;
                            }
                            let d_off = dx * 4;
                            dst_row[d_off..d_off + 4].copy_from_slice(&acc);
                        }
                    }
                });
            }
        });
    } else {
        horiz_row_pass(0, &mut temp);
    }

    let mut out = vec![0u8; out_bytes];
    let temp_stride = dw * 4;
    let out_row_bytes = dw * 4;

    if parallel_threads > 1 && dh >= parallel_threads {
        let rows_per_chunk = dh.div_ceil(parallel_threads);
        std::thread::scope(|s| {
            for (idx, chunk) in out.chunks_mut(rows_per_chunk * out_row_bytes).enumerate() {
                let y_start = idx * rows_per_chunk;
                let v_ref = &vert;
                let v_off_ref = &v_offsets;
                let temp_ref = &temp;
                s.spawn(move || {
                    for (local_y, dst_row) in chunk.chunks_exact_mut(out_row_bytes).enumerate() {
                        let dy = y_start + local_y;
                        let (tap_start, tap_len) = v_ref.taps[dy];
                        let w_slice = &v_ref.weights[v_off_ref[dy]..v_off_ref[dy] + tap_len];
                        for dx in 0..dw {
                            let mut acc = [0.0_f32; 4];
                            let col_off = dx * 4;
                            for (k, &weight) in w_slice.iter().enumerate() {
                                let s_off = (tap_start + k) * temp_stride + col_off;
                                acc[0] += temp_ref[s_off] * weight;
                                acc[1] += temp_ref[s_off + 1] * weight;
                                acc[2] += temp_ref[s_off + 2] * weight;
                                acc[3] += temp_ref[s_off + 3] * weight;
                            }
                            let a = acc[3].round().clamp(0.0, 255.0) as u8;
                            let a_f = a as f32;
                            dst_row[col_off] = acc[0].round().clamp(0.0, a_f) as u8;
                            dst_row[col_off + 1] = acc[1].round().clamp(0.0, a_f) as u8;
                            dst_row[col_off + 2] = acc[2].round().clamp(0.0, a_f) as u8;
                            dst_row[col_off + 3] = a;
                        }
                    }
                });
            }
        });
    } else {
        for (dy, dst_row) in out.chunks_exact_mut(out_row_bytes).enumerate() {
            let (tap_start, tap_len) = vert.taps[dy];
            let w_slice = &vert.weights[v_offsets[dy]..v_offsets[dy] + tap_len];
            for dx in 0..dw {
                let mut acc = [0.0_f32; 4];
                let col_off = dx * 4;
                for (k, &weight) in w_slice.iter().enumerate() {
                    let s_off = (tap_start + k) * temp_stride + col_off;
                    acc[0] += temp[s_off] * weight;
                    acc[1] += temp[s_off + 1] * weight;
                    acc[2] += temp[s_off + 2] * weight;
                    acc[3] += temp[s_off + 3] * weight;
                }
                let a = acc[3].round().clamp(0.0, 255.0) as u8;
                let a_f = a as f32;
                dst_row[col_off] = acc[0].round().clamp(0.0, a_f) as u8;
                dst_row[col_off + 1] = acc[1].round().clamp(0.0, a_f) as u8;
                dst_row[col_off + 2] = acc[2].round().clamp(0.0, a_f) as u8;
                dst_row[col_off + 3] = a;
            }
        }
    }

    bytes_to_image_surface(target_w, target_h, &out)
}

// ============================================================================
// WS-7.3 & WS-7.4 Shared Helpers: Rounded Rect, Separable Blur, Backdrop
// ============================================================================

fn append_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, radius: f64) {
    let r = radius.max(0.0).min(w.min(h) * 0.5);
    if r < 0.01 {
        cr.rectangle(x, y, w, h);
        return;
    }
    let right = x + w;
    let bottom = y + h;
    let half_pi = PI * 0.5;
    cr.new_sub_path();
    cr.arc(right - r, y + r, r, -half_pi, 0.0);
    cr.arc(right - r, bottom - r, r, 0.0, half_pi);
    cr.arc(x + r, bottom - r, r, half_pi, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * half_pi);
    cr.close_path();
}

/// Fast 3-pass separable box blur on tightly packed premultiplied BGRA bytes.
fn box_blur_3pass_bgra(buf: &mut [u8], w: usize, h: usize, radius: usize) {
    let Some(total_bytes) = w.checked_mul(h).and_then(|p| p.checked_mul(4)) else {
        return;
    };
    if radius == 0 || w == 0 || h == 0 || buf.len() < total_bytes {
        return;
    }
    let mut tmp = vec![0u8; total_bytes];
    let window = (radius * 2 + 1) as u32;
    let half = window / 2;
    let max_x = w - 1;
    let max_y = h - 1;

    for _ in 0..3 {
        // Horizontal pass: buf -> tmp
        for y in 0..h {
            let row_off = y * w * 4;
            let mut sum = [0u32; 4];
            for dx in -(radius as isize)..=(radius as isize) {
                let sx = dx.clamp(0, max_x as isize) as usize;
                let off = row_off + sx * 4;
                sum[0] += buf[off] as u32;
                sum[1] += buf[off + 1] as u32;
                sum[2] += buf[off + 2] as u32;
                sum[3] += buf[off + 3] as u32;
            }
            for x in 0..w {
                let d_off = row_off + x * 4;
                tmp[d_off] = ((sum[0] + half) / window).min(255) as u8;
                tmp[d_off + 1] = ((sum[1] + half) / window).min(255) as u8;
                tmp[d_off + 2] = ((sum[2] + half) / window).min(255) as u8;
                tmp[d_off + 3] = ((sum[3] + half) / window).min(255) as u8;

                let rem_x = (x as isize - radius as isize).clamp(0, max_x as isize) as usize;
                let add_x = (x + radius + 1).min(max_x);
                let rem_off = row_off + rem_x * 4;
                let add_off = row_off + add_x * 4;
                for c in 0..4 {
                    sum[c] = sum[c] + buf[add_off + c] as u32 - buf[rem_off + c] as u32;
                }
            }
        }

        // Vertical pass: tmp -> buf
        for x in 0..w {
            let col_off = x * 4;
            let mut sum = [0u32; 4];
            for dy in -(radius as isize)..=(radius as isize) {
                let sy = dy.clamp(0, max_y as isize) as usize;
                let off = sy * w * 4 + col_off;
                sum[0] += tmp[off] as u32;
                sum[1] += tmp[off + 1] as u32;
                sum[2] += tmp[off + 2] as u32;
                sum[3] += tmp[off + 3] as u32;
            }
            for y in 0..h {
                let d_off = y * w * 4 + col_off;
                buf[d_off] = ((sum[0] + half) / window).min(255) as u8;
                buf[d_off + 1] = ((sum[1] + half) / window).min(255) as u8;
                buf[d_off + 2] = ((sum[2] + half) / window).min(255) as u8;
                buf[d_off + 3] = ((sum[3] + half) / window).min(255) as u8;

                let rem_y = (y as isize - radius as isize).clamp(0, max_y as isize) as usize;
                let add_y = (y + radius + 1).min(max_y);
                let rem_off = rem_y * w * 4 + col_off;
                let add_off = add_y * w * 4 + col_off;
                for c in 0..4 {
                    sum[c] = sum[c] + tmp[add_off + c] as u32 - tmp[rem_off + c] as u32;
                }
            }
        }
    }

    for px in buf.as_chunks_mut::<4>().0 {
        let a = px[3];
        px[0] = px[0].min(a);
        px[1] = px[1].min(a);
        px[2] = px[2].min(a);
    }
}

/// Generate a smooth, gently darkened blurred-photo backdrop covering `out_w × out_h`.
fn blurred_photo_backdrop(
    src: &cairo::ImageSurface,
    out_w: i32,
    out_h: i32,
) -> anyhow::Result<cairo::ImageSurface> {
    if let Some(err) = canvas_size_error(out_w, out_h) {
        anyhow::bail!("{err}");
    }
    let src_w = src.width().max(1) as f64;
    let src_h = src.height().max(1) as f64;

    // Downscale to <= 256px on the longest side for fast, smooth blur.
    let work_scale = (256.0 / out_w.max(out_h) as f64).min(1.0);
    let work_w = ((out_w as f64 * work_scale).round() as i32).clamp(8, 256);
    let work_h = ((out_h as f64 * work_scale).round() as i32).clamp(8, 256);

    let small = cairo::ImageSurface::create(cairo::Format::ARgb32, work_w, work_h)
        .map_err(|e| anyhow::anyhow!("Failed to create backdrop surface: {e}"))?;
    {
        let cr = cairo::Context::new(&small)
            .map_err(|e| anyhow::anyhow!("Failed to create backdrop context: {e}"))?;
        let cover_scale = (work_w as f64 / src_w).max(work_h as f64 / src_h);
        let draw_w = src_w * cover_scale;
        let draw_h = src_h * cover_scale;
        let ox = (work_w as f64 - draw_w) * 0.5;
        let oy = (work_h as f64 - draw_h) * 0.5;
        cr.translate(ox, oy);
        cr.scale(cover_scale, cover_scale);
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_surface(src, 0.0, 0.0)
            .map_err(|e| anyhow::anyhow!("Failed to set backdrop source: {e}"))?;
        cr.source().set_filter(cairo::Filter::Bilinear);
        cr.paint()
            .map_err(|e| anyhow::anyhow!("Failed to paint backdrop: {e}"))?;
    }

    let (_, _, mut bytes) = surface_to_argb32_bytes(&small)?;
    let blur_radius = (work_w.max(work_h) as usize / 18).clamp(4, 18);
    box_blur_3pass_bgra(&mut bytes, work_w as usize, work_h as usize, blur_radius);

    // Gently darken & ensure opaque fill so foreground content stands out cleanly.
    for px in bytes.as_chunks_mut::<4>().0 {
        let b = (px[0] as f64 * 0.72).round().clamp(0.0, 255.0) as u8;
        let g = (px[1] as f64 * 0.72).round().clamp(0.0, 255.0) as u8;
        let r = (px[2] as f64 * 0.72).round().clamp(0.0, 255.0) as u8;
        px[0] = b;
        px[1] = g;
        px[2] = r;
        px[3] = 255;
    }

    let blurred_small = bytes_to_image_surface(work_w, work_h, &bytes)?;
    let out = cairo::ImageSurface::create(cairo::Format::ARgb32, out_w, out_h)
        .map_err(|e| anyhow::anyhow!("Failed to create output backdrop: {e}"))?;
    {
        let cr = cairo::Context::new(&out)
            .map_err(|e| anyhow::anyhow!("Failed to create output backdrop context: {e}"))?;
        cr.scale(out_w as f64 / work_w as f64, out_h as f64 / work_h as f64);
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_surface(&blurred_small, 0.0, 0.0)
            .map_err(|e| anyhow::anyhow!("Failed to source blurred backdrop: {e}"))?;
        cr.source().set_filter(cairo::Filter::Bilinear);
        cr.paint()
            .map_err(|e| anyhow::anyhow!("Failed to paint blurred backdrop: {e}"))?;
    }
    out.flush();
    Ok(out)
}

fn paint_backdrop(
    cr: &cairo::Context,
    backdrop: FrameBackdrop,
    photo_for_blur: Option<&cairo::ImageSurface>,
    out_w: i32,
    out_h: i32,
) -> anyhow::Result<()> {
    match backdrop {
        FrameBackdrop::Transparent => {
            cr.set_operator(cairo::Operator::Clear);
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
        }
        FrameBackdrop::White => {
            cr.set_operator(cairo::Operator::Source);
            cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
        }
        FrameBackdrop::Black => {
            cr.set_operator(cairo::Operator::Source);
            cr.set_source_rgba(0.0, 0.0, 0.0, 1.0);
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
        }
        FrameBackdrop::Solid([r, g, b, a]) => {
            cr.set_operator(cairo::Operator::Source);
            cr.set_source_rgba(
                r as f64 / 255.0,
                g as f64 / 255.0,
                b as f64 / 255.0,
                a as f64 / 255.0,
            );
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
        }
        FrameBackdrop::BlurredPhoto => {
            if let Some(photo) = photo_for_blur {
                let bg = blurred_photo_backdrop(photo, out_w, out_h)?;
                cr.set_operator(cairo::Operator::Source);
                let _ = cr.set_source_surface(&bg, 0.0, 0.0);
                let _ = cr.paint();
                cr.set_operator(cairo::Operator::Over);
            } else {
                cr.set_operator(cairo::Operator::Source);
                cr.set_source_rgba(0.10, 0.11, 0.13, 1.0);
                let _ = cr.paint();
                cr.set_operator(cairo::Operator::Over);
            }
        }
    }
    Ok(())
}

// ============================================================================
// WS-7.3: Canvas Frame / Social Card Layout
// ============================================================================

/// Frame `src` inside a canvas configured by `config` (anchor placement, padding,
/// rounded corners, soft drop shadow, and solid/transparent/blurred-photo backdrop).
#[allow(dead_code)]
pub fn apply_canvas_layout(
    src: &cairo::ImageSurface,
    config: &CanvasLayoutConfig,
) -> anyhow::Result<cairo::ImageSurface> {
    if let Some(err) = layout_size_error(config.target_width, config.target_height) {
        anyhow::bail!("{err}");
    }
    let src_w = src.width();
    let src_h = src.height();
    if let Some(err) = canvas_size_error(src_w, src_h) {
        anyhow::bail!("{err}");
    }
    src.flush();

    let out_w = config.target_width;
    let out_h = config.target_height;
    let pad = (config.padding.max(0) as f64).min((out_w.min(out_h) as f64) * 0.45);
    let avail_w = (out_w as f64 - 2.0 * pad).max(1.0);
    let avail_h = (out_h as f64 - 2.0 * pad).max(1.0);

    let scale = (avail_w / src_w as f64).min(avail_h / src_h as f64).min(1.0);
    let draw_w = (src_w as f64 * scale).round().clamp(1.0, avail_w);
    let draw_h = (src_h as f64 * scale).round().clamp(1.0, avail_h);
    let (off_x, off_y) = config.anchor.offset(avail_w, avail_h, draw_w, draw_h);
    let dx = pad + off_x;
    let dy = pad + off_y;
    let radius = config.corner_radius.max(0.0).min(draw_w.min(draw_h) * 0.5);

    let out = cairo::ImageSurface::create(cairo::Format::ARgb32, out_w, out_h)
        .map_err(|e| anyhow::anyhow!("Failed to create canvas layout surface: {e}"))?;
    {
        let cr = cairo::Context::new(&out)
            .map_err(|e| anyhow::anyhow!("Failed to create canvas layout context: {e}"))?;

        paint_backdrop(&cr, config.backdrop, Some(src), out_w, out_h)?;

        // Soft drop shadow behind the framed photo
        if config.shadow_radius > 0.5 {
            let shadow_scale = if out_w.max(out_h) > 1600 { 2.0 } else { 1.0 };
            let sw = ((out_w as f64 / shadow_scale).round() as i32).max(1);
            let sh = ((out_h as f64 / shadow_scale).round() as i32).max(1);
            let shadow_surf = cairo::ImageSurface::create(cairo::Format::ARgb32, sw, sh)
                .map_err(|e| anyhow::anyhow!("Failed to create shadow surface: {e}"))?;
            {
                let scr = cairo::Context::new(&shadow_surf)
                    .map_err(|e| anyhow::anyhow!("Failed to create shadow context: {e}"))?;
                let shadow_dy = (config.shadow_radius * 0.25).clamp(0.0, 12.0);
                append_rounded_rect(
                    &scr,
                    dx / shadow_scale,
                    (dy + shadow_dy) / shadow_scale,
                    draw_w / shadow_scale,
                    draw_h / shadow_scale,
                    radius / shadow_scale,
                );
                scr.set_source_rgba(0.0, 0.0, 0.0, 0.42);
                let _ = scr.fill();
            }
            let (_, _, mut shadow_bytes) = surface_to_argb32_bytes(&shadow_surf)?;
            let blur_r = ((config.shadow_radius * 0.55) / shadow_scale)
                .round()
                .clamp(1.0, 48.0) as usize;
            box_blur_3pass_bgra(&mut shadow_bytes, sw as usize, sh as usize, blur_r);
            let blurred_shadow = bytes_to_image_surface(sw, sh, &shadow_bytes)?;

            let _ = cr.save();
            cr.scale(out_w as f64 / sw as f64, out_h as f64 / sh as f64);
            let _ = cr.set_source_surface(&blurred_shadow, 0.0, 0.0);
            cr.source().set_filter(cairo::Filter::Bilinear);
            let _ = cr.paint();
            let _ = cr.restore();
        }

        // Clipped foreground photo
        let _ = cr.save();
        append_rounded_rect(&cr, dx, dy, draw_w, draw_h, radius);
        cr.clip();

        let target_pw = draw_w as i32;
        let target_ph = draw_h as i32;
        if target_pw == src_w && target_ph == src_h {
            let _ = cr.set_source_surface(src, dx, dy);
            let _ = cr.paint();
        } else {
            let resized = resize_image_lanczos3(src, target_pw, target_ph)?;
            let _ = cr.set_source_surface(&resized, dx, dy);
            let _ = cr.paint();
        }
        let _ = cr.restore();
    }
    out.flush();
    Ok(out)
}

// ============================================================================
// WS-7.4: 9-Template Photo Collage / Grid Layout Builder
// ============================================================================

/// Render up to `config.template.slot_count()` images into a `out_w × out_h` collage surface.
#[allow(dead_code)]
pub fn render_collage(
    slots: &[Option<cairo::ImageSurface>],
    config: &CollageConfig,
    out_w: i32,
    out_h: i32,
) -> anyhow::Result<cairo::ImageSurface> {
    if let Some(err) = layout_size_error(out_w, out_h) {
        anyhow::bail!("{err}");
    }

    let first_photo = slots.iter().flatten().next();
    let out = cairo::ImageSurface::create(cairo::Format::ARgb32, out_w, out_h)
        .map_err(|e| anyhow::anyhow!("Failed to create collage surface: {e}"))?;
    {
        let cr = cairo::Context::new(&out)
            .map_err(|e| anyhow::anyhow!("Failed to create collage context: {e}"))?;
        paint_backdrop(&cr, config.backdrop, first_photo, out_w, out_h)?;

        let rects = config
            .template
            .pixel_slot_rects(out_w, out_h, config.margin, config.spacing);
        let placeholder_is_dark = matches!(
            config.backdrop,
            FrameBackdrop::Black | FrameBackdrop::BlurredPhoto
        );

        for (idx, &(sx, sy, sw, sh)) in rects.iter().enumerate() {
            let radius = config.corner_radius.max(0.0).min(sw.min(sh) * 0.5);
            let _ = cr.save();
            append_rounded_rect(&cr, sx, sy, sw, sh, radius);
            cr.clip();

            match slots.get(idx).and_then(|opt| opt.as_ref()) {
                Some(photo) if photo.width() > 0 && photo.height() > 0 => {
                    photo.flush();
                    let pw = photo.width() as f64;
                    let ph = photo.height() as f64;
                    let scale = match config.fit_mode {
                        CellFitMode::Cover => (sw / pw).max(sh / ph),
                        CellFitMode::Contain => (sw / pw).min(sh / ph),
                    };
                    let draw_w = (pw * scale).round().max(1.0);
                    let draw_h = (ph * scale).round().max(1.0);
                    let px = sx + (sw - draw_w) * 0.5;
                    let py = sy + (sh - draw_h) * 0.5;

                    let target_w = (draw_w as i32).clamp(1, MAX_CANVAS_SIDE);
                    let target_h = (draw_h as i32).clamp(1, MAX_CANVAS_SIDE);
                    if target_w == photo.width() && target_h == photo.height() {
                        let _ = cr.set_source_surface(photo, px, py);
                        let _ = cr.paint();
                    } else {
                        let resized = resize_image_lanczos3(photo, target_w, target_h)?;
                        let _ = cr.set_source_surface(&resized, px, py);
                        let _ = cr.paint();
                    }
                }
                _ => {
                    // Clean neutral placeholder card for empty slots
                    if placeholder_is_dark {
                        cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
                    } else {
                        cr.set_source_rgba(0.5, 0.52, 0.56, 0.18);
                    }
                    let _ = cr.paint();

                    append_rounded_rect(&cr, sx, sy, sw, sh, radius);
                    if placeholder_is_dark {
                        cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
                    } else {
                        cr.set_source_rgba(0.4, 0.42, 0.46, 0.30);
                    }
                    cr.set_line_width(1.5);
                    let _ = cr.stroke();
                }
            }

            let _ = cr.restore();
        }
    }
    out.flush();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_surface(w: i32, h: i32, r: u8, g: u8, b: u8, a: u8) -> cairo::ImageSurface {
        let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).unwrap();
        let stride = surf.stride() as usize;
        {
            let mut data = surf.data().unwrap();
            let pm = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
            let px = [pm(b), pm(g), pm(r), a];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let off = y * stride + x * 4;
                    data[off..off + 4].copy_from_slice(&px);
                }
            }
        }
        surf.mark_dirty();
        surf
    }

    #[test]
    fn crop_aspect_ratios() {
        assert_eq!(CropAspect::Free.ratio(100, 50), None);
        assert!((CropAspect::Original.ratio(1600, 800).unwrap() - 2.0).abs() < 1e-9);
        assert!((CropAspect::Square1x1.ratio(100, 50).unwrap() - 1.0).abs() < 1e-9);
        assert!((CropAspect::Ratio4x3.ratio(100, 50).unwrap() - 4.0 / 3.0).abs() < 1e-9);
        assert!((CropAspect::Ratio16x9.ratio(100, 50).unwrap() - 16.0 / 9.0).abs() < 1e-9);
        assert!((CropAspect::Ratio4x5.ratio(100, 50).unwrap() - 0.8).abs() < 1e-9);
        assert!((CropAspect::Ratio3x2.ratio(100, 50).unwrap() - 1.5).abs() < 1e-9);
        assert!((CropAspect::A4.ratio(100, 50).unwrap() - 210.0 / 297.0).abs() < 1e-9);
    }

    #[test]
    fn inscribed_straighten_has_no_empty_corners() {
        for &(w, h, deg) in &[
            (1000, 1000, 45.0),
            (1600, 900, 12.5),
            (1600, 900, -35.0),
            (400, 1200, 22.0),
            (800, 600, 0.0),
        ] {
            let (rx, ry, rw, rh) = inscribed_straighten_rect(w, h, deg);
            assert!(rw >= 1 && rh >= 1);
            assert!(rx >= 0 && ry >= 0 && rx + rw <= w && ry + rh <= h);

            let src = make_solid_surface(w, h, 200, 120, 60, 255);
            let out = apply_straighten_and_crop(&src, deg, None, true).unwrap();
            assert_eq!(out.width(), rw);
            assert_eq!(out.height(), rh);
            let (_, _, bytes) = surface_to_argb32_bytes(&out).unwrap();
            for px in bytes.as_chunks::<4>().0 {
                assert_eq!(px[3], 255, "corner leaked transparency at {w}x{h} {deg}°");
            }
        }
    }

    #[test]
    fn interactive_crop_handles_and_aspect() {
        let mut st = InteractiveCropState::new(1000, 800);
        assert_eq!(st.hit_test(0.0, 0.0, 10.0), Some(CropHandle::TopLeft));
        assert_eq!(st.hit_test(1000.0, 800.0, 10.0), Some(CropHandle::BottomRight));
        assert_eq!(st.hit_test(500.0, 0.0, 10.0), Some(CropHandle::Top));
        assert_eq!(st.hit_test(500.0, 400.0, 10.0), Some(CropHandle::Move));

        st.aspect = CropAspect::Square1x1;
        st.clamp_to_aspect(1000, 800);
        assert!((st.rect.2 - st.rect.3).abs() < 1e-6);

        st.active_handle = Some(CropHandle::BottomRight);
        st.drag_to(st.rect.0 + 300.0, st.rect.1 + 500.0, 1000.0, 800.0);
        assert!((st.rect.2 - st.rect.3).abs() < 1e-6);
    }

    #[test]
    fn lanczos3_resize_upscale_and_downscale() {
        let src = make_solid_surface(64, 48, 80, 160, 240, 255);
        let up = resize_image_lanczos3(&src, 128, 96).unwrap();
        assert_eq!((up.width(), up.height()), (128, 96));
        let down = resize_image_lanczos3(&src, 24, 18).unwrap();
        assert_eq!((down.width(), down.height()), (24, 18));

        let (_, _, bytes) = surface_to_argb32_bytes(&down).unwrap();
        for px in bytes.as_chunks::<4>().0 {
            assert!((px[0] as i32 - 240).abs() <= 1);
            assert!((px[1] as i32 - 160).abs() <= 1);
            assert!((px[2] as i32 - 80).abs() <= 1);
            assert_eq!(px[3], 255);
        }

        assert!(resize_image_lanczos3(&src, 0, 10).is_err());
        assert!(resize_image_lanczos3(&src, MAX_CANVAS_SIDE + 1, 10).is_err());
    }

    #[test]
    fn canvas_layout_anchors_and_blurred_backdrop() {
        let src = make_solid_surface(100, 100, 220, 40, 40, 255);
        let cfg = CanvasLayoutConfig {
            target_width: 240,
            target_height: 200,
            anchor: Anchor9::BottomRight,
            backdrop: FrameBackdrop::BlurredPhoto,
            padding: 20,
            corner_radius: 12.0,
            shadow_radius: 10.0,
        };
        let out = apply_canvas_layout(&src, &cfg).unwrap();
        assert_eq!((out.width(), out.height()), (240, 200));

        let (_, _, bytes) = surface_to_argb32_bytes(&out).unwrap();
        // Top-left corner is darkened blurred backdrop, not transparent
        assert_eq!(bytes[3], 255);
        assert!(bytes[2] < 200);
    }

    #[test]
    fn collage_templates_and_render() {
        let expected_counts = [2, 2, 3, 3, 4, 3, 4, 6, 9];
        for (&tmpl, &cnt) in LayoutTemplate::ALL.iter().zip(expected_counts.iter()) {
            assert_eq!(tmpl.slot_count(), cnt);
            let rects = tmpl.slot_rects();
            assert_eq!(rects.len(), cnt);
            let total_area: f64 = rects.iter().map(|r| r.2 * r.3).sum();
            assert!((total_area - 1.0).abs() < 1e-6, "{tmpl:?} area={total_area}");
            assert!(!tmpl.display_name().is_empty());
        }

        let p1 = make_solid_surface(80, 60, 255, 0, 0, 255);
        let p2 = make_solid_surface(60, 80, 0, 255, 0, 255);
        let cfg = CollageConfig {
            template: LayoutTemplate::HeroLeftThreeRight,
            fit_mode: CellFitMode::Contain,
            backdrop: FrameBackdrop::BlurredPhoto,
            ..CollageConfig::default()
        };
        let collage = render_collage(&[Some(p1), Some(p2), None, None], &cfg, 600, 400).unwrap();
        assert_eq!((collage.width(), collage.height()), (600, 400));
    }

    /// Build a stack of `w`x`h` with one re-editable shape object on the active
    /// layer, the way `commit_shape` would leave it.
    fn stack_with_object(w: i32, h: i32) -> LayerStack {
        let mut stack = LayerStack::from_surface(make_solid_surface(w, h, 255, 255, 255, 255), "Base");
        let layer = stack.active_layer_mut().expect("active layer");
        assert!(layer.ensure_base());
        layer.objects.push(crate::widgets::draw::objects::DrawObject::Shape {
            tool: crate::widgets::draw::tools::DrawTool::Rectangle,
            start: (4., 4.),
            end: (40., 40.),
            width: 2.0,
            stroke_color: [1., 0., 0., 1.],
            fill_color: [0., 0., 0., 0.],
            stroke_style: crate::widgets::draw::tools::StrokeStyle::Solid,
            fill_mode: crate::widgets::draw::tools::FillMode::StrokeOnly,
            clip: None,
        });
        assert!(layer.rebake());
        assert_eq!(layer.objects.len(), 1);
        stack
    }

    /// **U2 regression — crop must not leave objects with stale geometry.**
    ///
    /// Before the fix `crop_layer_stack` rewrote each surface and zeroed the offsets
    /// while the object list survived, so the next rebake painted objects using
    /// PRE-crop layer-local coordinates onto post-crop pixels — sheared content. The
    /// assertion is that no object survives at all: eager rebaking already baked it
    /// into the surface, so the pixels keep the object and only editability is lost.
    #[test]
    fn unit_u2_crop_leaves_no_object_behind() {
        let mut stack = stack_with_object(64, 64);
        // The object is painted into the pixels before the crop, so it is not lost.
        let before = {
            let l = stack.active_layer_mut().unwrap();
            l.surface.flush();
            let stride = l.surface.stride() as usize;
            let data = l.surface.data().unwrap();
            let off = 4 * stride + 4 * 4;
            [data[off], data[off + 1], data[off + 2], data[off + 3]]
        };
        assert!(before[2] > 200, "sanity: object not baked: {before:?}");

        assert!(crop_layer_stack(&mut stack, (0., 0., 48., 48.)));

        let layer = stack.active_layer_mut().unwrap();
        assert!(
            layer.objects.is_empty(),
            "crop left {} object(s) with pre-crop geometry",
            layer.objects.len()
        );
        assert!(layer.base.is_none(), "crop left a stale base behind");
        // And the object's pixels survived the crop (eager rebake = baked).
        layer.surface.flush();
        let stride = layer.surface.stride() as usize;
        let data = layer.surface.data().unwrap();
        let off = 4 * stride + 4 * 4;
        let after = [data[off], data[off + 1], data[off + 2], data[off + 3]];
        assert!(after[2] > 200, "crop discarded the object's pixels: {after:?}");
    }

    /// **U2 regression — rotate must not leave objects with stale geometry.**
    #[test]
    fn unit_u2_rotate_leaves_no_object_behind() {
        let mut stack = stack_with_object(64, 48);
        assert!(rotate_layer_stack_90(&mut stack, true));
        let layer = stack.active_layer_mut().unwrap();
        assert!(
            layer.objects.is_empty(),
            "rotate left {} object(s) with pre-rotation geometry",
            layer.objects.len()
        );
        assert!(layer.base.is_none(), "rotate left a stale base behind");
        assert_eq!((stack.width, stack.height), (48, 64));
    }

    /// **U2 regression — both flips must not leave objects behind.**
    #[test]
    fn unit_u2_flips_leave_no_object_behind() {
        let mut stack = stack_with_object(64, 48);
        assert!(flip_layer_stack_horizontal(&mut stack));
        {
            let layer = stack.active_layer_mut().unwrap();
            assert!(
                layer.objects.is_empty(),
                "horizontal flip left objects behind"
            );
            assert!(layer.base.is_none());
        }

        let mut stack = stack_with_object(64, 48);
        assert!(flip_layer_stack_vertical(&mut stack));
        let layer = stack.active_layer_mut().unwrap();
        assert!(
            layer.objects.is_empty(),
            "vertical flip left objects behind"
        );
        assert!(layer.base.is_none());
    }

    /// Every pixel of a layer's surface, row by row, as one flat buffer.
    ///
    /// Comparison-only helper: an exact `assert_eq!` on the whole layer is what makes
    /// "this flip did not happen" a claim about pixels rather than just about flags.
    fn all_pixels(layer: &mut crate::widgets::draw::layers::Layer) -> Vec<u8> {
        layer.surface.flush();
        let stride = layer.surface.stride().max(0) as usize;
        let row_bytes = layer.surface.width().max(0) as usize * 4;
        let height = layer.surface.height().max(0) as usize;
        let data = layer
            .surface
            .data()
            .expect("the flip tests only read ARgb32 surfaces");
        let mut out = Vec::with_capacity(row_bytes * height);
        for y in 0..height {
            let start = y * stride;
            out.extend_from_slice(&data[start..start + row_bytes]);
        }
        out
    }

    /// **N1 regression — a flip that cannot succeed must not flatten anything.**
    ///
    /// The flips were destructive before they were known to be possible: eager rebaking
    /// means `flatten_objects()` *is* the bake, so it drops the object list and the base
    /// `Rc` BEFORE the pixel swap runs. When the swap then failed, both callers
    /// (`flip_horizontal` draw.rs:3771 and the undo path at history.rs:1415) returned
    /// `false` BEFORE pushing an undo entry — so the destroyed objects were recorded
    /// nowhere and no Ctrl+Z could bring them back. Crop and rotate never had this hole
    /// because they build every new surface before mutating any layer.
    ///
    /// The unflippable surface here is an `A8` mask: its stride is `width` bytes where a
    /// flip needs `width * 4`, so the probe refuses it. The object-bearing layer is
    /// placed FIRST, which is what makes this pin the regression: a non-atomic
    /// implementation would flatten layer 0 and only then fail on layer 1.
    ///
    /// The assertions cover objects, base, offsets, canvas size AND every pixel, so the
    /// test fails on any partial mutation rather than only on the returned flag.
    #[test]
    fn unit_n1_a_failed_flip_leaves_objects_and_base_intact() {
        for horizontal in [true, false] {
            let mut stack = stack_with_object(64, 48);
            // Deliberately AFTER the object-bearing layer.
            let mask = cairo::ImageSurface::create(cairo::Format::A8, 64, 48).unwrap();
            let mut mask_layer = LayerStack::from_surface(mask, "Mask").layers.pop().unwrap();
            mask_layer.offset_y = 7;
            stack.layers.push(mask_layer);

            let pixels_before = all_pixels(stack.active_layer_mut().unwrap());

            let flipped = if horizontal {
                flip_layer_stack_horizontal(&mut stack)
            } else {
                flip_layer_stack_vertical(&mut stack)
            };
            assert!(
                !flipped,
                "a stack holding an A8 layer must refuse the flip (horizontal={horizontal})"
            );

            for (i, layer) in stack.layers.iter().enumerate() {
                let expect_object = usize::from(i == 0);
                assert_eq!(
                    layer.objects.len(),
                    expect_object,
                    "layer {i} lost its objects to a flip that never happened \
                     (horizontal={horizontal})"
                );
                assert_eq!(
                    layer.base.is_some(),
                    i == 0,
                    "layer {i} lost its base to a flip that never happened \
                     (horizontal={horizontal})"
                );
            }

            let layer = stack.layers.first().unwrap();
            assert_eq!(
                (layer.offset_x, layer.offset_y),
                (0, 0),
                "the refused flip moved the objects' layer (horizontal={horizontal})"
            );
            assert_eq!(
                stack.layers[1].offset_y, 7,
                "the refused flip moved the second layer (horizontal={horizontal})"
            );
            assert_eq!(
                (stack.width, stack.height),
                (64, 48),
                "the refused flip changed the canvas size (horizontal={horizontal})"
            );
            assert_eq!(
                all_pixels(stack.active_layer_mut().unwrap()),
                pixels_before,
                "the refused flip rewrote pixels (horizontal={horizontal})"
            );
        }
    }

    /// The inverse guard for the test above, so it cannot pass vacuously: an `A8` layer
    /// really is refused by the probe, while the very same stack without it flips fine.
    /// Without this, a probe that returned `None` for EVERY surface would make
    /// `unit_n1_*` green while breaking the flips outright.
    #[test]
    fn unit_n1_the_probe_rejects_a8_but_accepts_argb32() {
        let mut a8 = cairo::ImageSurface::create(cairo::Format::A8, 8, 8).unwrap();
        assert!(
            flip_surface_viable_row_bytes(&mut a8).is_none(),
            "an A8 surface must be refused: its stride cannot hold a 4-byte pixel row"
        );
        let mut argb = make_solid_surface(8, 8, 255, 255, 255, 255);
        assert_eq!(
            flip_surface_viable_row_bytes(&mut argb),
            Some(32),
            "an 8px ARgb32 surface must be viable with a 32-byte row"
        );
        // And the same stack that was refused above does flip once no A8 layer is present.
        let mut stack = stack_with_object(64, 48);
        assert!(flip_layer_stack_horizontal(&mut stack));
    }

    /// The inverse, so the three tests above cannot pass vacuously: a stack WITHOUT
    /// objects keeps none either, and the assertions would still be trivially true.
    /// What makes them meaningful is that the fixture DID have one — pinned here so a
    /// refactor that silently stops creating the object is caught.
    #[test]
    fn unit_u2_fixture_really_has_an_object() {
        let stack = stack_with_object(64, 48);
        let layer = stack.layers.first().expect("layer");
        assert_eq!(layer.objects.len(), 1, "the U2 fixture lost its object");
        assert!(layer.base.is_some(), "the U2 fixture lost its base");
    }

    #[test]
    fn unit_layout_and_collage_reject_excessive_total_pixels() {
        let src = make_solid_surface(16, 16, 100, 120, 140, 255);
        let cfg = CanvasLayoutConfig {
            target_width: 16_000,
            target_height: 16_000,
            ..CanvasLayoutConfig::default()
        };
        assert!(
            apply_canvas_layout(&src, &cfg).is_err(),
            "16000x16000 exceeds MAX_LAYOUT_PIXELS and must fail before allocation"
        );

        let collage_cfg = CollageConfig::default();
        assert!(
            render_collage(&[Some(src)], &collage_cfg, 16_000, 16_000).is_err(),
            "16000x16000 collage exceeds MAX_LAYOUT_PIXELS and must fail before allocation"
        );
    }
}
