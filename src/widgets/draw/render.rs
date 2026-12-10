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

//! 512×512 tiled GPU display cache, viewport culling, before/after compare curtain,
//! and composition guide overlays.

use std::cell::RefCell;

use adw::prelude::*;

use crate::deps::*;

use super::layers::{LayerStack, copy_surface_rect_to_bgra};
use super::layout::InteractiveCropState;
use super::text::{CalloutState, draw_callout_bubble, draw_callout_handles};
use super::tools::{
    DrawTool, FillMode, Preview, RedactMode, StrokeStyle, draw_preview, draw_preview_styled,
    draw_selection, normalized_selection,
};

/// GPU display tile size (512×512 fits every common GPU texture limit up to 32,767×32,767 canvases).
pub(super) const DISPLAY_TILE_SIZE: i32 = 512;

/// Before/after comparison display mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareMode {
    #[default]
    None,
    VerticalSplit,
    HorizontalSplit,
    HoldOriginal,
}

/// Composition guide overlay drawn over the canvas in widget space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuideOverlay {
    #[default]
    None,
    RuleOfThirds,
    GoldenRatio,
    Grid,
    CenterCross,
}

/// Sparse-dirty 512×512 tiled GPU texture cache for `LpDrawCanvas::snapshot()`.
pub struct TiledDisplayCache {
    pub tile_size: i32,
    pub canvas_width: i32,
    pub canvas_height: i32,
    pub cols: usize,
    pub rows: usize,
    pub tiles: Vec<Option<gdk::Texture>>,
    pub dirty: Vec<bool>,
}

impl Default for TiledDisplayCache {
    fn default() -> Self {
        Self {
            tile_size: DISPLAY_TILE_SIZE,
            canvas_width: 0,
            canvas_height: 0,
            cols: 0,
            rows: 0,
            tiles: Vec::new(),
            dirty: Vec::new(),
        }
    }
}

impl TiledDisplayCache {
    /// Allocate a tile grid covering `(width, height)`, initially marked dirty.
    pub fn new(width: i32, height: i32) -> Self {
        let mut cache = Self::default();
        cache.ensure_dimensions(width, height);
        cache
    }

    /// Resize the tile grid when canvas dimensions change, marking all tiles dirty.
    pub fn ensure_dimensions(&mut self, width: i32, height: i32) {
        if width < 1 || height < 1 {
            self.clear();
            return;
        }
        if self.canvas_width == width && self.canvas_height == height {
            return;
        }
        let tile = self.tile_size.max(1) as usize;
        let cols = (width as usize).div_ceil(tile);
        let rows = (height as usize).div_ceil(tile);
        let len = cols.saturating_mul(rows);
        self.canvas_width = width;
        self.canvas_height = height;
        self.cols = cols;
        self.rows = rows;
        self.tiles = vec![None; len];
        self.dirty = vec![true; len];
    }

    /// Reset to an empty cache.
    pub fn clear(&mut self) {
        self.canvas_width = 0;
        self.canvas_height = 0;
        self.cols = 0;
        self.rows = 0;
        self.tiles.clear();
        self.dirty.clear();
    }

    /// Mark all tiles dirty without dropping grid dimensions.
    pub fn invalidate_all(&mut self) {
        self.dirty.fill(true);
    }

    /// Mark only tiles intersecting the canvas-space rectangle `(x, y, w, h)` dirty.
    pub fn invalidate_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if self.cols == 0 || self.rows == 0 || w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add(w).min(self.canvas_width);
        let y1 = y.saturating_add(h).min(self.canvas_height);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let tile = self.tile_size.max(1);
        let tx0 = (x0 / tile) as usize;
        let ty0 = (y0 / tile) as usize;
        let tx1 = ((x1 - 1) / tile) as usize;
        let ty1 = ((y1 - 1) / tile) as usize;

        for ty in ty0..=ty1.min(self.rows - 1) {
            let row_off = ty * self.cols;
            for tx in tx0..=tx1.min(self.cols - 1) {
                self.dirty[row_off + tx] = true;
            }
        }
    }

    /// Returns `true` when at least one cached GPU tile texture is populated.
    #[cfg(test)]
    pub fn has_cached_tiles(&self) -> bool {
        self.tiles.iter().any(Option::is_some)
    }

    /// Returns `true` when any tile in the grid is currently dirty.
    #[cfg(test)]
    pub fn any_dirty(&self) -> bool {
        self.dirty.iter().any(|&d| d)
    }

    /// Pixel bounds `(rx, ry, rw, rh)` of tile `(tx, ty)` in canvas coordinates.
    pub fn tile_rect(&self, tx: usize, ty: usize) -> (i32, i32, i32, i32) {
        let rx = (tx as i32).saturating_mul(self.tile_size);
        let ry = (ty as i32).saturating_mul(self.tile_size);
        let rw = self.tile_size.min(self.canvas_width - rx).max(0);
        let rh = self.tile_size.min(self.canvas_height - ry).max(0);
        (rx, ry, rw, rh)
    }

    /// Inclusive `(tx0, ty0, tx1, ty1)` tile range intersecting the visible canvas rect.
    pub fn visible_tile_range(
        &self,
        vis_x0: f64,
        vis_y0: f64,
        vis_x1: f64,
        vis_y1: f64,
    ) -> Option<(usize, usize, usize, usize)> {
        if self.cols == 0 || self.rows == 0 || self.canvas_width < 1 || self.canvas_height < 1 {
            return None;
        }
        let x0 = (vis_x0.floor() as i32).clamp(0, self.canvas_width);
        let y0 = (vis_y0.floor() as i32).clamp(0, self.canvas_height);
        let x1 = (vis_x1.ceil() as i32).clamp(0, self.canvas_width);
        let y1 = (vis_y1.ceil() as i32).clamp(0, self.canvas_height);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let tile = self.tile_size.max(1);
        let tx0 = (x0 / tile) as usize;
        let ty0 = (y0 / tile) as usize;
        let tx1 = (((x1 - 1) / tile) as usize).min(self.cols - 1);
        let ty1 = (((y1 - 1) / tile) as usize).min(self.rows - 1);
        Some((tx0, ty0, tx1, ty1))
    }

    /// Lazily composite and upload tile `(tx, ty)` from `stack` if dirty, then return it.
    pub fn get_or_build_tile(
        &mut self,
        tx: usize,
        ty: usize,
        stack: &mut LayerStack,
    ) -> Option<gdk::Texture> {
        if tx >= self.cols || ty >= self.rows {
            return None;
        }
        let idx = ty * self.cols + tx;
        if !self.dirty[idx]
            && let Some(ref tex) = self.tiles[idx]
        {
            return Some(tex.clone());
        }

        let (rx, ry, rw, rh) = self.tile_rect(tx, ty);
        if rw < 1 || rh < 1 {
            return None;
        }
        let row_bytes = (rw as usize).checked_mul(4)?;
        let total_bytes = row_bytes.checked_mul(rh as usize)?;
        let mut buf = vec![0u8; total_bytes];
        if !stack.composite_into_bgra(rx, ry, rw, rh, &mut buf, row_bytes) {
            return None;
        }
        let bytes = glib::Bytes::from_owned(buf);
        let mem_tex = gdk::MemoryTexture::new(
            rw,
            rh,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &bytes,
            row_bytes,
        );
        let tex: gdk::Texture = mem_tex.upcast();
        self.tiles[idx] = Some(tex.clone());
        self.dirty[idx] = false;
        Some(tex)
    }

    /// Lazily upload tile `(tx, ty)` directly from a standalone `cairo::ImageSurface`.
    pub fn get_or_build_tile_from_surface(
        &mut self,
        tx: usize,
        ty: usize,
        surface: &mut cairo::ImageSurface,
    ) -> Option<gdk::Texture> {
        if tx >= self.cols || ty >= self.rows {
            return None;
        }
        let idx = ty * self.cols + tx;
        if !self.dirty[idx]
            && let Some(ref tex) = self.tiles[idx]
        {
            return Some(tex.clone());
        }

        let (rx, ry, rw, rh) = self.tile_rect(tx, ty);
        if rw < 1 || rh < 1 {
            return None;
        }
        let row_bytes = (rw as usize).checked_mul(4)?;
        let total_bytes = row_bytes.checked_mul(rh as usize)?;
        let mut buf = vec![0u8; total_bytes];
        if !copy_surface_rect_to_bgra(surface, rx, ry, rw, rh, &mut buf, row_bytes) {
            return None;
        }
        let bytes = glib::Bytes::from_owned(buf);
        let mem_tex = gdk::MemoryTexture::new(
            rw,
            rh,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &bytes,
            row_bytes,
        );
        let tex: gdk::Texture = mem_tex.upcast();
        self.tiles[idx] = Some(tex.clone());
        self.dirty[idx] = false;
        Some(tex)
    }
}

/// Append visible GPU tiles from `cache` + `stack` into `snapshot`.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_tiled_layer_stack(
    snapshot: &gtk::Snapshot,
    cache: &mut TiledDisplayCache,
    stack: &mut LayerStack,
    scale: f64,
    offset_x: f64,
    offset_y: f64,
    vis_image_rect: (f64, f64, f64, f64),
    filter: gsk::ScalingFilter,
) {
    cache.ensure_dimensions(stack.width, stack.height);
    let Some((tx0, ty0, tx1, ty1)) = cache.visible_tile_range(
        vis_image_rect.0,
        vis_image_rect.1,
        vis_image_rect.2,
        vis_image_rect.3,
    ) else {
        return;
    };

    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let Some(tex) = cache.get_or_build_tile(tx, ty, stack) else {
                continue;
            };
            let (rx, ry, rw, rh) = cache.tile_rect(tx, ty);
            let wx0 = (offset_x + rx as f64 * scale) as f32;
            let wy0 = (offset_y + ry as f64 * scale) as f32;
            let wx1 = (offset_x + (rx + rw) as f64 * scale) as f32;
            let wy1 = (offset_y + (ry + rh) as f64 * scale) as f32;
            let rect = graphene::Rect::new(wx0, wy0, (wx1 - wx0).max(0.0), (wy1 - wy0).max(0.0));
            snapshot.append_scaled_texture(&tex, filter, &rect);
        }
    }
}

/// Append visible GPU tiles from `cache` + standalone `surface` into `snapshot`.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_tiled_surface(
    snapshot: &gtk::Snapshot,
    cache: &mut TiledDisplayCache,
    surface: &mut cairo::ImageSurface,
    scale: f64,
    offset_x: f64,
    offset_y: f64,
    vis_image_rect: (f64, f64, f64, f64),
    filter: gsk::ScalingFilter,
) {
    cache.ensure_dimensions(surface.width(), surface.height());
    let Some((tx0, ty0, tx1, ty1)) = cache.visible_tile_range(
        vis_image_rect.0,
        vis_image_rect.1,
        vis_image_rect.2,
        vis_image_rect.3,
    ) else {
        return;
    };

    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let Some(tex) = cache.get_or_build_tile_from_surface(tx, ty, surface) else {
                continue;
            };
            let (rx, ry, rw, rh) = cache.tile_rect(tx, ty);
            let wx0 = (offset_x + rx as f64 * scale) as f32;
            let wy0 = (offset_y + ry as f64 * scale) as f32;
            let wx1 = (offset_x + (rx + rw) as f64 * scale) as f32;
            let wy1 = (offset_y + (ry + rh) as f64 * scale) as f32;
            let rect = graphene::Rect::new(wx0, wy0, (wx1 - wx0).max(0.0), (wy1 - wy0).max(0.0));
            snapshot.append_scaled_texture(&tex, filter, &rect);
        }
    }
}

/// Draw the before/after split curtain hairline and grab handle pill.
pub(super) fn draw_compare_curtain(
    snapshot: &gtk::Snapshot,
    image_rect: &graphene::Rect,
    bounds: &graphene::Rect,
    mode: CompareMode,
    split: f64,
) {
    let split = split.clamp(0.0, 1.0) as f32;
    let Some(clipped) = image_rect.intersection(bounds) else {
        return;
    };
    let cr = snapshot.append_cairo(&clipped);
    let _ = cr.save();

    match mode {
        CompareMode::VerticalSplit => {
            let sx = (image_rect.x() + image_rect.width() * split) as f64;
            let top = clipped.y() as f64;
            let bottom = (clipped.y() + clipped.height()) as f64;
            let cy = (image_rect.y() + image_rect.height() * 0.5) as f64;

            cr.set_line_width(3.0);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.45);
            cr.move_to(sx, top);
            cr.line_to(sx, bottom);
            let _ = cr.stroke();

            cr.set_line_width(1.25);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.move_to(sx, top);
            cr.line_to(sx, bottom);
            let _ = cr.stroke();

            // Center handle pill.
            draw_handle_pill(&cr, sx, cy, 12.0, 28.0);
        }
        CompareMode::HorizontalSplit => {
            let sy = (image_rect.y() + image_rect.height() * split) as f64;
            let left = clipped.x() as f64;
            let right = (clipped.x() + clipped.width()) as f64;
            let cx = (image_rect.x() + image_rect.width() * 0.5) as f64;

            cr.set_line_width(3.0);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.45);
            cr.move_to(left, sy);
            cr.line_to(right, sy);
            let _ = cr.stroke();

            cr.set_line_width(1.25);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.move_to(left, sy);
            cr.line_to(right, sy);
            let _ = cr.stroke();

            draw_handle_pill(&cr, cx, sy, 28.0, 12.0);
        }
        CompareMode::None | CompareMode::HoldOriginal => {}
    }

    let _ = cr.restore();
}

fn draw_handle_pill(cr: &cairo::Context, cx: f64, cy: f64, w: f64, h: f64) {
    let r = (w.min(h)) / 2.0;
    let x0 = cx - w / 2.0;
    let y0 = cy - h / 2.0;
    let x1 = cx + w / 2.0;
    let y1 = cy + h / 2.0;
    const KAPPA: f64 = 0.552_284_749_8;

    cr.new_sub_path();
    cr.move_to(x0 + r, y0);
    cr.line_to(x1 - r, y0);
    cr.curve_to(x1 - r + KAPPA * r, y0, x1, y0 + r - KAPPA * r, x1, y0 + r);
    cr.line_to(x1, y1 - r);
    cr.curve_to(x1, y1 - r + KAPPA * r, x1 - r + KAPPA * r, y1, x1 - r, y1);
    cr.line_to(x0 + r, y1);
    cr.curve_to(x0 + r - KAPPA * r, y1, x0, y1 - r + KAPPA * r, x0, y1 - r);
    cr.line_to(x0, y0 + r);
    cr.curve_to(x0, y0 + r - KAPPA * r, x0 + r - KAPPA * r, y0, x0 + r, y0);
    cr.close_path();

    cr.set_source_rgba(0.12, 0.12, 0.14, 0.85);
    let _ = cr.fill_preserve();
    cr.set_line_width(1.25);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
    let _ = cr.stroke();
}

/// Draw composition guides (`RuleOfThirds`, `GoldenRatio`, `Grid`, `CenterCross`) in widget space.
pub(super) fn draw_guide_overlay(
    snapshot: &gtk::Snapshot,
    image_rect: &graphene::Rect,
    bounds: &graphene::Rect,
    guide: GuideOverlay,
    scale: f64,
    grid_spacing: i32,
) {
    if guide == GuideOverlay::None {
        return;
    }
    let Some(clipped) = image_rect.intersection(bounds) else {
        return;
    };

    let ix = image_rect.x() as f64;
    let iy = image_rect.y() as f64;
    let iw = image_rect.width() as f64;
    let ih = image_rect.height() as f64;
    if iw < 2.0 || ih < 2.0 {
        return;
    }

    let cr = snapshot.append_cairo(&clipped);
    let _ = cr.save();

    let mut v_lines: Vec<f64> = Vec::new();
    let mut h_lines: Vec<f64> = Vec::new();

    match guide {
        GuideOverlay::None => {}
        GuideOverlay::RuleOfThirds => {
            v_lines.push(ix + iw / 3.0);
            v_lines.push(ix + 2.0 * iw / 3.0);
            h_lines.push(iy + ih / 3.0);
            h_lines.push(iy + 2.0 * ih / 3.0);
        }
        GuideOverlay::GoldenRatio => {
            const PHI_INV: f64 = 0.618_033_988_749_894_9;
            let a = 1.0 - PHI_INV;
            let b = PHI_INV;
            v_lines.push(ix + iw * a);
            v_lines.push(ix + iw * b);
            h_lines.push(iy + ih * a);
            h_lines.push(iy + ih * b);
        }
        GuideOverlay::CenterCross => {
            v_lines.push(ix + iw * 0.5);
            h_lines.push(iy + ih * 0.5);
        }
        GuideOverlay::Grid => {
            let spacing = grid_spacing.max(4) as f64;
            let step = spacing * scale.max(1e-3);
            if step >= 6.0 {
                let mut x = ix + step;
                while x < ix + iw - 1.0 {
                    v_lines.push(x);
                    x += step;
                }
                let mut y = iy + step;
                while y < iy + ih - 1.0 {
                    h_lines.push(y);
                    y += step;
                }
            }
        }
    }

    let left = clipped.x() as f64;
    let right = (clipped.x() + clipped.width()) as f64;
    let top = clipped.y() as f64;
    let bottom = (clipped.y() + clipped.height()) as f64;

    // Dark halo pass for contrast over bright areas.
    cr.set_line_width(2.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    for &vx in &v_lines {
        cr.move_to(vx, top);
        cr.line_to(vx, bottom);
    }
    for &hy in &h_lines {
        cr.move_to(left, hy);
        cr.line_to(right, hy);
    }
    let _ = cr.stroke();

    // Crisp light line pass.
    cr.set_line_width(1.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.72);
    for &vx in &v_lines {
        cr.move_to(vx, top);
        cr.line_to(vx, bottom);
    }
    for &hy in &h_lines {
        cr.move_to(left, hy);
        cr.line_to(right, hy);
    }
    let _ = cr.stroke();

    let _ = cr.restore();
}

pub(super) fn checkerboard_tile_texture(is_dark: bool) -> Option<gdk::MemoryTexture> {
    const CELL: usize = 12;
    const SIZE: usize = CELL * 2;

    thread_local! {
        /// 2×2 cell tiles (light, dark), built once and reused for GPU `push_repeat`.
        static TILES: RefCell<(Option<gdk::MemoryTexture>, Option<gdk::MemoryTexture>)> =
            const { RefCell::new((None, None)) };
    }

    TILES.with(|slot| {
        let mut tiles = slot.borrow_mut();
        let target = if is_dark { &mut tiles.1 } else { &mut tiles.0 };
        if target.is_none() {
            let (c1, c2): (u8, u8) = if is_dark { (51, 66) } else { (199, 219) };
            let mut buf = Vec::with_capacity(SIZE * SIZE * 4);
            for y in 0..SIZE {
                for x in 0..SIZE {
                    let v = if (x < CELL) == (y < CELL) { c2 } else { c1 };
                    buf.extend_from_slice(&[v, v, v, 255]);
                }
            }
            let bytes = glib::Bytes::from_owned(buf);
            *target = Some(gdk::MemoryTexture::new(
                SIZE as i32,
                SIZE as i32,
                gdk::MemoryFormat::B8g8r8a8Premultiplied,
                &bytes,
                SIZE * 4,
            ));
        }
        target.clone()
    })
}

pub(super) fn build_memory_texture_from_surface(
    surface: &mut cairo::ImageSurface,
) -> Option<gdk::MemoryTexture> {
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w < 1 || h < 1 {
        return None;
    }
    let stride = surface.stride().max(0) as usize;
    let row_bytes = (w as usize).checked_mul(4)?;
    let required = stride.checked_mul(h as usize)?;
    if stride < row_bytes {
        return None;
    }
    let data = surface.data().ok()?;
    if data.len() < required {
        return None;
    }
    let bytes = glib::Bytes::from(&*data);
    Some(gdk::MemoryTexture::new(
        w,
        h,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride,
    ))
}

/// Render the 60 FPS adjustment preview proxy texture scaled to `image_rect`.
pub(super) fn render_adjustment_proxy(
    snapshot: &gtk::Snapshot,
    tex: &gdk::Texture,
    image_rect: &graphene::Rect,
    filter: gsk::ScalingFilter,
) {
    snapshot.append_scaled_texture(tex, filter, image_rect);
}

/// Draw live drag preview for `Select`, `Redact`, and styled shape tools.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_styled_preview(
    cr: &cairo::Context,
    preview: &Preview,
    stroke_color: &gdk::RGBA,
    fill_color: &gdk::RGBA,
    width: f64,
    stroke_style: StrokeStyle,
    fill_mode: FillMode,
    redact_mode: RedactMode,
    selection: Option<(f64, f64, f64, f64)>,
    scale: f64,
) {
    match preview.tool {
        DrawTool::Select => {
            draw_selection(cr, &preview.start_image, &preview.current_image, scale);
        }
        DrawTool::Redact => {
            draw_redact_preview(
                cr,
                preview.start_image,
                preview.current_image,
                scale,
                redact_mode,
            );
        }
        _ => {
            if stroke_style == StrokeStyle::Solid
                && stroke_color == fill_color
                && ((fill_mode == FillMode::FillAndStroke
                    && matches!(
                        preview.tool,
                        DrawTool::Rectangle
                            | DrawTool::RoundedRectangle
                            | DrawTool::Ellipse
                            | DrawTool::Arrow
                    ))
                    || (fill_mode == FillMode::StrokeOnly && preview.tool != DrawTool::Arrow))
            {
                draw_preview(
                    cr,
                    preview,
                    stroke_color,
                    width,
                    fill_mode == FillMode::FillAndStroke,
                    selection,
                );
            } else {
                draw_preview_styled(
                    cr,
                    preview,
                    stroke_color,
                    fill_color,
                    width,
                    stroke_style,
                    fill_mode,
                    selection,
                );
            }
        }
    }
}

/// Draw a translucent redaction frame preview while dragging with `DrawTool::Redact`.
pub(super) fn draw_redact_preview(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    scale: f64,
    mode: RedactMode,
) {
    let (x0, y0, x1, y1) = normalized_selection((start.0, start.1, end.0, end.1));
    let w = x1 - x0;
    let h = y1 - y0;
    if w < 0.5 || h < 0.5 {
        return;
    }
    let inv = 1.0 / scale.max(1e-3);

    let _ = cr.save();
    match mode {
        RedactMode::SolidBlack => {
            cr.rectangle(x0, y0, w, h);
            cr.set_source_rgba(0.05, 0.05, 0.08, 0.58);
            let _ = cr.fill();
        }
        RedactMode::Pixelate => {
            cr.rectangle(x0, y0, w, h);
            cr.set_source_rgba(0.20, 0.42, 0.72, 0.24);
            let _ = cr.fill();

            let _ = cr.save();
            cr.rectangle(x0, y0, w, h);
            cr.clip();
            cr.set_line_width(inv);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
            let step = 12.0;
            let mut gx = x0 + step;
            while gx < x1 {
                cr.move_to(gx, y0);
                cr.line_to(gx, y1);
                gx += step;
            }
            let mut gy = y0 + step;
            while gy < y1 {
                cr.move_to(x0, gy);
                cr.line_to(x1, gy);
                gy += step;
            }
            let _ = cr.stroke();
            let _ = cr.restore();
        }
    }

    cr.rectangle(x0, y0, w, h);
    cr.set_line_width(2.0 * inv);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.6);
    let _ = cr.stroke();

    cr.rectangle(x0, y0, w, h);
    cr.set_line_width(1.25 * inv);
    cr.set_dash(&[6.0 * inv, 4.0 * inv], 0.0);
    cr.set_source_rgba(1.0, 0.35, 0.35, 0.95);
    let _ = cr.stroke();
    cr.set_dash(&[], 0.0);
    let _ = cr.restore();
}

/// Draw the source crosshair reticle and brush radius ring for `DrawTool::Clone`.
pub(super) fn draw_clone_reticle(
    cr: &cairo::Context,
    source: (f64, f64),
    radius: f64,
    scale: f64,
) {
    let inv = 1.0 / scale.max(1e-3);
    let r = radius.max(3.0 * inv);
    let arm = (8.0 * inv).max(r * 0.45);
    let (sx, sy) = source;

    let _ = cr.save();
    let trace_reticle = |cr: &cairo::Context| {
        cr.new_sub_path();
        cr.arc(sx, sy, r, 0.0, std::f64::consts::TAU);
        cr.move_to(sx - arm, sy);
        cr.line_to(sx + arm, sy);
        cr.move_to(sx, sy - arm);
        cr.line_to(sx, sy + arm);
    };

    trace_reticle(cr);
    cr.set_line_width(2.5 * inv);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.65);
    let _ = cr.stroke();

    trace_reticle(cr);
    cr.set_line_width(1.25 * inv);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    let _ = cr.stroke();
    let _ = cr.restore();
}

/// Draw an active callout bubble (optionally clipped to selection) plus its interactive handles.
pub(super) fn draw_callout_overlay(
    cr: &cairo::Context,
    callout: &CalloutState,
    scale: f64,
    selection: Option<(f64, f64, f64, f64)>,
) {
    let _ = cr.save();
    if let Some(sel) = selection {
        let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
        cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
        cr.clip();
    }
    draw_callout_bubble(cr, callout);
    let _ = cr.restore();

    draw_callout_handles(cr, callout, scale);
}

/// Draw the interactive crop overlay: dimmed exterior mask, rule-of-thirds grid,
/// 8 crop handles, and live straighten angle preview indicator.
pub(super) fn draw_crop_overlay(
    cr: &cairo::Context,
    crop: &InteractiveCropState,
    img_w: f64,
    img_h: f64,
    scale: f64,
) {
    let (cx, cy, cw, ch) = crop.rect;
    if cw < 1.0 || ch < 1.0 || img_w < 1.0 || img_h < 1.0 {
        return;
    }
    let inv = 1.0 / scale.max(1e-3);

    let _ = cr.save();

    // Dimmed exterior mask outside the crop rectangle.
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.rectangle(0.0, 0.0, img_w, img_h);
    cr.rectangle(cx, cy, cw, ch);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    let _ = cr.fill();
    cr.set_fill_rule(cairo::FillRule::Winding);

    // Live straighten preview tilted reference lines when angle != 0.
    if crop.straighten_deg.abs() > 0.05 {
        let _ = cr.save();
        cr.rectangle(cx, cy, cw, ch);
        cr.clip();

        let mid_x = cx + cw * 0.5;
        let mid_y = cy + ch * 0.5;
        let diag = cw.hypot(ch);
        cr.translate(mid_x, mid_y);
        cr.rotate(crop.straighten_deg.to_radians());
        cr.set_line_width(1.0 * inv);
        cr.set_source_rgba(1.0, 0.85, 0.25, 0.55);
        for k in -2..=2 {
            let offset = k as f64 * (cw.min(ch) * 0.2);
            cr.move_to(-diag, offset);
            cr.line_to(diag, offset);
            cr.move_to(offset, -diag);
            cr.line_to(offset, diag);
        }
        let _ = cr.stroke();
        let _ = cr.restore();
    }

    // Rule-of-thirds guide grid inside crop box.
    let v1 = cx + cw / 3.0;
    let v2 = cx + 2.0 * cw / 3.0;
    let h1 = cy + ch / 3.0;
    let h2 = cy + 2.0 * ch / 3.0;
    let trace_thirds = |cr: &cairo::Context| {
        cr.move_to(v1, cy);
        cr.line_to(v1, cy + ch);
        cr.move_to(v2, cy);
        cr.line_to(v2, cy + ch);
        cr.move_to(cx, h1);
        cr.line_to(cx + cw, h1);
        cr.move_to(cx, h2);
        cr.line_to(cx + cw, h2);
    };
    trace_thirds(cr);
    cr.set_line_width(2.0 * inv);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    let _ = cr.stroke();

    trace_thirds(cr);
    cr.set_line_width(1.0 * inv);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.65);
    let _ = cr.stroke();

    // Crop rectangle border.
    cr.rectangle(cx, cy, cw, ch);
    cr.set_line_width(2.5 * inv);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    let _ = cr.stroke();

    cr.rectangle(cx, cy, cw, ch);
    cr.set_line_width(1.25 * inv);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    let _ = cr.stroke();

    // 8 crop handles (4 corners + 4 edge midpoints).
    let half = 4.0 * inv;
    let mx = cx + cw * 0.5;
    let my = cy + ch * 0.5;
    for (hx, hy) in [
        (cx, cy),
        (mx, cy),
        (cx + cw, cy),
        (cx, my),
        (cx + cw, my),
        (cx, cy + ch),
        (mx, cy + ch),
        (cx + cw, cy + ch),
    ] {
        cr.rectangle(hx - half, hy - half, half * 2.0, half * 2.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        let _ = cr.fill_preserve();
        cr.set_line_width(1.25 * inv);
        cr.set_source_rgba(0.21, 0.52, 0.89, 0.95);
        let _ = cr.stroke();
    }

    // Straighten angle pill indicator when straightening is non-zero.
    if crop.straighten_deg.abs() > 0.05 {
        let label = format!("{:+.1}°", crop.straighten_deg);
        let layout = pangocairo::functions::create_layout(cr);
        let mut font = gtk::pango::FontDescription::new();
        font.set_family("Sans");
        font.set_absolute_size(12.0 * inv * gtk::pango::SCALE as f64);
        font.set_weight(gtk::pango::Weight::Bold);
        layout.set_font_description(Some(&font));
        layout.set_text(&label);
        let (_, logical) = layout.pixel_extents();
        let tw = (logical.width() as f64).max(16.0 * inv);
        let th = (logical.height() as f64).max(10.0 * inv);
        let pad_x = 8.0 * inv;
        let pad_y = 4.0 * inv;
        let pill_w = tw + pad_x * 2.0;
        let pill_h = th + pad_y * 2.0;
        let px = mx - pill_w * 0.5;
        let py = (cy + 10.0 * inv).min(cy + ch - pill_h - 4.0 * inv).max(cy + 2.0 * inv);

        cr.rectangle(px, py, pill_w, pill_h);
        cr.set_source_rgba(0.10, 0.10, 0.12, 0.82);
        let _ = cr.fill_preserve();
        cr.set_line_width(inv);
        cr.set_source_rgba(1.0, 0.85, 0.25, 0.90);
        let _ = cr.stroke();

        cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
        cr.move_to(px + pad_x, py + pad_y);
        pangocairo::functions::show_layout(cr, &layout);
    }

    let _ = cr.restore();
}
