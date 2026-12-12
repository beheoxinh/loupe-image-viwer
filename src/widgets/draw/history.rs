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

//! Unified undo/redo history with 256×256 tile-deduped pixel snapshots,
//! layer-stack snapshots, transforms, and non-destructive adjustments.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use crate::deps::*;

use super::filters::{Adjustments, FilterPreset};
use super::layers::{LayerMeta, LayerStack};
use super::layout::{
    flip_layer_stack_horizontal, flip_layer_stack_vertical, rotate_layer_stack_90,
};
#[cfg(test)]
use super::layout::{flip_surface_horizontal, flip_surface_vertical, rotate_surface_90};
use super::tools::{DrawTool, stroke_line_width};

/// Upper bounds for the undo history.
pub(super) const MAX_UNDO_STEPS: usize = 50;
pub(super) const MAX_UNDO_BYTES: usize = 512 * 1024 * 1024;
pub(super) const UNDO_TILE_SIZE: usize = 256;

/// Region of a surface about to be mutated.
#[derive(Clone, Copy)]
pub(super) enum Dirty {
    /// Whole surface.
    All,
    /// Image coordinates as `(x0, y0, x1, y1)`, already clamped and ordered.
    Rect(f64, f64, f64, f64),
}

impl Dirty {
    /// Region covering a freehand segment, including the stroke's half width
    /// and a pixel of antialiasing.
    pub(super) fn for_stroke(
        tool: DrawTool,
        line_width: f64,
        from: (f64, f64),
        to: (f64, f64),
    ) -> Self {
        let margin = stroke_line_width(tool, line_width) / 2. + 2.;
        Dirty::Rect(
            from.0.min(to.0) - margin,
            from.1.min(to.1) - margin,
            from.0.max(to.0) + margin,
            from.1.max(to.1) + margin,
        )
    }

    /// Resolve to clamped integer pixel bounds `(x0, y0, x1, y1)`.
    pub(super) fn resolve_bounds(self, surface_width: usize, surface_height: usize) -> (usize, usize, usize, usize) {
        match self {
            Dirty::All => (0, 0, surface_width, surface_height),
            Dirty::Rect(x0, y0, x1, y1) => {
                let x0 = (x0.floor().max(0.) as usize).min(surface_width);
                let y0 = (y0.floor().max(0.) as usize).min(surface_height);
                let x1 = (x1.ceil().max(0.) as usize).min(surface_width);
                let y1 = (y1.ceil().max(0.) as usize).min(surface_height);
                if x1 < x0 || y1 < y0 {
                    (x0, y0, x0, y0)
                } else {
                    (x0, y0, x1, y1)
                }
            }
        }
    }
}

/// A single 256×256 (or edge-clamped) tile captured from a surface.
#[derive(Clone)]
pub(super) struct UndoTile {
    pub(super) tx: usize,
    pub(super) ty: usize,
    pub(super) x0: usize,
    pub(super) y0: usize,
    pub(super) width: usize,
    pub(super) height: usize,
    /// `None` means the tile is fully transparent (`[0, 0, 0, 0]`).
    /// Shared via `Arc<[u8]>` so identical tiles deduplicate without copying.
    pub(super) data: Option<Arc<[u8]>>,
}

impl UndoTile {
    fn capture_cell(
        source: &[u8],
        surface_width: usize,
        surface_height: usize,
        surface_stride: usize,
        tx: usize,
        ty: usize,
        dedup_pool: &mut Vec<Arc<[u8]>>,
    ) -> Option<Self> {
        let x0 = tx * UNDO_TILE_SIZE;
        let y0 = ty * UNDO_TILE_SIZE;
        if x0 >= surface_width || y0 >= surface_height {
            return None;
        }
        let x1 = ((tx + 1) * UNDO_TILE_SIZE).min(surface_width);
        let y1 = ((ty + 1) * UNDO_TILE_SIZE).min(surface_height);
        let width = x1 - x0;
        let height = y1 - y0;
        if width == 0 || height == 0 {
            return None;
        }
        let row_bytes = width.checked_mul(4)?;
        let total_bytes = row_bytes.checked_mul(height)?;
        if surface_stride < x1.checked_mul(4)? || source.len() < y1.checked_mul(surface_stride)? {
            return None;
        }

        let mut is_transparent = true;
        for row in y0..y1 {
            let start = row * surface_stride + x0 * 4;
            if source[start..start + row_bytes].iter().any(|&b| b != 0) {
                is_transparent = false;
                break;
            }
        }

        let data = if is_transparent {
            None
        } else {
            let mut buf = Vec::with_capacity(total_bytes);
            for row in y0..y1 {
                let start = row * surface_stride + x0 * 4;
                buf.extend_from_slice(&source[start..start + row_bytes]);
            }
            if let Some(existing) = dedup_pool.iter().find(|arc| arc.as_ref() == buf.as_slice()) {
                Some(Arc::clone(existing))
            } else {
                let arc: Arc<[u8]> = Arc::from(buf);
                if dedup_pool.len() < 16 {
                    dedup_pool.push(Arc::clone(&arc));
                }
                Some(arc)
            }
        };

        Some(Self {
            tx,
            ty,
            x0,
            y0,
            width,
            height,
            data,
        })
    }

    fn restore_into(&self, target: &mut [u8], surface_width: usize, surface_height: usize, stride: usize) -> bool {
        if self.x0.saturating_add(self.width) > surface_width
            || self.y0.saturating_add(self.height) > surface_height
        {
            return false;
        }
        if self.width == 0 || self.height == 0 {
            return true;
        }
        let Some(row_bytes) = self.width.checked_mul(4) else {
            return false;
        };
        if stride < self.x0.saturating_mul(4).saturating_add(row_bytes)
            || target.len() < self.y0.saturating_add(self.height).saturating_mul(stride)
        {
            return false;
        }
        match self.data.as_ref() {
            None => {
                for row in self.y0..self.y0 + self.height {
                    let start = row * stride + self.x0 * 4;
                    target[start..start + row_bytes].fill(0);
                }
            }
            Some(data) => {
                if data.len() < self.height.saturating_mul(row_bytes) {
                    return false;
                }
                for row in 0..self.height {
                    let src_off = row * row_bytes;
                    let dst_off = (self.y0 + row) * stride + self.x0 * 4;
                    target[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&data[src_off..src_off + row_bytes]);
                }
            }
        }
        true
    }
}

/// Collection of deduplicated 256×256 tiles covering a dirty region.
#[derive(Clone, Default)]
pub(super) struct TiledUndoSnapshot {
    pub(super) tiles: Vec<UndoTile>,
}

impl TiledUndoSnapshot {
    /// Capture all 256×256 tiles intersecting `dirty`, deduplicating transparent and identical tiles.
    pub(super) fn capture(surface: &mut cairo::ImageSurface, dirty: Dirty) -> Self {
        surface.flush();
        let sw = surface.width().max(0) as usize;
        let sh = surface.height().max(0) as usize;
        let stride = surface.stride().max(0) as usize;
        if sw == 0 || sh == 0 {
            return Self::default();
        }
        let (x0, y0, x1, y1) = dirty.resolve_bounds(sw, sh);
        if x1 <= x0 || y1 <= y0 {
            return Self::default();
        }
        let Ok(source) = surface.data() else {
            return Self::default();
        };

        let tx0 = x0 / UNDO_TILE_SIZE;
        let ty0 = y0 / UNDO_TILE_SIZE;
        let tx1 = (x1 - 1) / UNDO_TILE_SIZE;
        let ty1 = (y1 - 1) / UNDO_TILE_SIZE;

        let mut tiles = Vec::with_capacity((tx1 - tx0 + 1) * (ty1 - ty0 + 1));
        let mut dedup_pool = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if let Some(tile) = UndoTile::capture_cell(&source, sw, sh, stride, tx, ty, &mut dedup_pool) {
                    tiles.push(tile);
                }
            }
        }
        Self { tiles }
    }

    pub(super) fn capture_current(&self, surface: &mut cairo::ImageSurface) -> Self {
        surface.flush();
        let sw = surface.width().max(0) as usize;
        let sh = surface.height().max(0) as usize;
        let stride = surface.stride().max(0) as usize;
        let Ok(source) = surface.data() else {
            return Self::default();
        };
        let mut tiles = Vec::with_capacity(self.tiles.len());
        let mut dedup_pool = Vec::new();
        for tile in &self.tiles {
            if let Some(cur) = UndoTile::capture_cell(&source, sw, sh, stride, tile.tx, tile.ty, &mut dedup_pool) {
                tiles.push(cur);
            }
        }
        Self { tiles }
    }

    pub(super) fn restore_into(&self, surface: &mut cairo::ImageSurface) -> bool {
        if self.tiles.is_empty() {
            return true;
        }
        surface.flush();
        let sw = surface.width().max(0) as usize;
        let sh = surface.height().max(0) as usize;
        let stride = surface.stride().max(0) as usize;
        let Ok(mut target) = surface.data() else {
            return false;
        };
        for tile in &self.tiles {
            if !tile.restore_into(&mut target, sw, sh, stride) {
                return false;
            }
        }
        drop(target);
        surface.mark_dirty();
        true
    }

    pub(super) fn byte_len(&self) -> u64 {
        let mut seen: HashSet<*const u8> = HashSet::new();
        let mut total = 0u64;
        for tile in &self.tiles {
            if let Some(ref data) = tile.data {
                let ptr = data.as_ptr();
                if seen.insert(ptr) {
                    total += data.len() as u64;
                }
            }
        }
        total
    }

    pub(super) fn dirty_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        if self.tiles.is_empty() {
            return None;
        }
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        for tile in &self.tiles {
            min_x = min_x.min(tile.x0);
            min_y = min_y.min(tile.y0);
            max_x = max_x.max(tile.x0 + tile.width);
            max_y = max_y.max(tile.y0 + tile.height);
        }
        Some((
            min_x as i32,
            min_y as i32,
            (max_x - min_x) as i32,
            (max_y - min_y) as i32,
        ))
    }
}

/// Incremental stroke accumulator that captures each touched 256×256 tile at most once.
#[derive(Default)]
pub(super) struct TiledStrokeCapture {
    pub(super) tiles: BTreeMap<(usize, usize), UndoTile>,
}

impl TiledStrokeCapture {
    pub(super) fn clear(&mut self) {
        self.tiles.clear();
    }

    pub(super) fn capture_dirty(&mut self, surface: &mut cairo::ImageSurface, dirty: Dirty) {
        surface.flush();
        let sw = surface.width().max(0) as usize;
        let sh = surface.height().max(0) as usize;
        let stride = surface.stride().max(0) as usize;
        if sw == 0 || sh == 0 {
            return;
        }
        let (x0, y0, x1, y1) = dirty.resolve_bounds(sw, sh);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let Ok(source) = surface.data() else {
            return;
        };

        let tx0 = x0 / UNDO_TILE_SIZE;
        let ty0 = y0 / UNDO_TILE_SIZE;
        let tx1 = (x1 - 1) / UNDO_TILE_SIZE;
        let ty1 = (y1 - 1) / UNDO_TILE_SIZE;
        let mut dedup_pool = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if self.tiles.contains_key(&(tx, ty)) {
                    continue;
                }
                if let Some(tile) =
                    UndoTile::capture_cell(&source, sw, sh, stride, tx, ty, &mut dedup_pool)
                {
                    self.tiles.insert((tx, ty), tile);
                }
            }
        }
    }

    pub(super) fn finish(&mut self) -> TiledUndoSnapshot {
        let tiles = std::mem::take(&mut self.tiles).into_values().collect();
        TiledUndoSnapshot { tiles }
    }
}

/// The pixels captured for one undo step.
pub(super) enum UndoPixels {
    /// 256×256 tile-deduped snapshot.
    Tiles(TiledUndoSnapshot),
    /// Whole surface, or one contiguous rectangle of it.
    #[cfg(test)]
    Snapshot(UndoSnapshot),
    /// Source and destination rectangles for a Move tool operation.
    MovePair {
        src: UndoSnapshot,
        dst: UndoSnapshot,
    },
    /// Full-surface snapshot with dimensions, used for crop.
    #[cfg(test)]
    Full {
        width: i32,
        height: i32,
        data: Vec<u8>,
    },
    /// Zero-byte lossless horizontal flip.
    #[cfg(test)]
    FlipH,
    /// Zero-byte lossless vertical flip.
    #[cfg(test)]
    FlipV,
    /// Zero-byte lossless 90-degree rotation.
    #[cfg(test)]
    Rotate90 { clockwise: bool },
}

/// A rectangular piece of a surface, kept as a flat buffer of `width * 4`
/// bytes per row.
#[derive(Clone)]
pub(super) struct UndoSnapshot {
    pub(super) x0: usize,
    pub(super) y0: usize,
    pub(super) width: usize,
    pub(super) height: usize,
    /// `None` means the region held fully transparent pixels, so restoring it
    /// is a clear instead of a copy.
    pub(super) data: Option<Vec<u8>>,
}

impl UndoSnapshot {
    /// Capture the rectangle `dirty` covers, in image pixels.
    pub(super) fn capture(surface: &mut cairo::ImageSurface, dirty: Dirty) -> Self {
        surface.flush();
        let surface_width = surface.width().max(0) as usize;
        let surface_height = surface.height().max(0) as usize;
        let surface_stride = surface.stride().max(0) as usize;

        let (x0, y0, x1, y1) = dirty.resolve_bounds(surface_width, surface_height);

        let empty = UndoSnapshot {
            x0,
            y0,
            width: 0,
            height: 0,
            data: None,
        };

        let width = x1 - x0;
        let height = y1 - y0;
        if width == 0 || height == 0 {
            return empty;
        }

        let Some(row_bytes) = width.checked_mul(4) else {
            return empty;
        };
        let Some(total_bytes) = row_bytes.checked_mul(height) else {
            return empty;
        };
        if surface_stride < row_bytes {
            return empty;
        }
        let Some(required_bytes) = y1.checked_mul(surface_stride) else {
            return empty;
        };

        let Ok(source) = surface.data() else {
            return empty;
        };
        if source.len() < required_bytes {
            return empty;
        }

        // Scan before allocating so fully transparent regions cost zero heap memory.
        let mut is_transparent = true;
        for row in y0..y1 {
            let start = row * surface_stride + x0 * 4;
            if start + row_bytes > source.len() {
                return empty;
            }
            if source[start..start + row_bytes].iter().any(|&byte| byte != 0) {
                is_transparent = false;
                break;
            }
        }

        let data = if is_transparent {
            None
        } else {
            let mut buf = Vec::with_capacity(total_bytes);
            for row in y0..y1 {
                let start = row * surface_stride + x0 * 4;
                buf.extend_from_slice(&source[start..start + row_bytes]);
            }
            Some(buf)
        };

        drop(source);

        UndoSnapshot {
            x0,
            y0,
            width,
            height,
            data,
        }
    }

    /// The rectangle this piece covers, as `(x0, y0, x1, y1)` in image pixels.
    pub(super) fn rect(&self) -> (f64, f64, f64, f64) {
        (
            self.x0 as f64,
            self.y0 as f64,
            (self.x0 + self.width) as f64,
            (self.y0 + self.height) as f64,
        )
    }

    fn dirty_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        (self.width > 0 && self.height > 0).then_some((
            self.x0 as i32,
            self.y0 as i32,
            self.width as i32,
            self.height as i32,
        ))
    }
}

impl UndoPixels {
    /// Capture an entire surface into `UndoPixels::Full`.
    #[cfg(test)]
    pub(super) fn capture_full(surface: &mut cairo::ImageSurface) -> Option<Self> {
        surface.flush();
        let width = surface.width();
        let height = surface.height();
        if width <= 0 || height <= 0 {
            return None;
        }
        let w = width as usize;
        let h = height as usize;
        let row_bytes = w.checked_mul(4)?;
        let total_bytes = row_bytes.checked_mul(h)?;
        let stride = surface.stride().max(0) as usize;
        if stride < row_bytes {
            return None;
        }
        let source = surface.data().ok()?;
        if source.len() < stride.checked_mul(h)? {
            return None;
        }
        let mut data = Vec::with_capacity(total_bytes);
        for row in 0..h {
            let start = row * stride;
            data.extend_from_slice(&source[start..start + row_bytes]);
        }
        Some(UndoPixels::Full { width, height, data })
    }

    /// Restore pixels into `surface_slot`, replacing the surface if dimensions
    /// differ. Returns `(restored, dimensions_changed)`.
    fn restore_into_slot(&self, surface_slot: &mut Option<cairo::ImageSurface>) -> (bool, bool) {
        match self {
            #[cfg(test)]
            UndoPixels::Full {
                width,
                height,
                data,
            } => {
                let Some(surface) = surface_slot.as_mut() else {
                    return (false, false);
                };
                let dims_changed = surface.width() != *width || surface.height() != *height;
                if *width <= 0 || *height <= 0 {
                    return (false, false);
                }
                let Some(row_bytes) = (*width as usize).checked_mul(4) else {
                    return (false, false);
                };
                let Some(expected) = row_bytes.checked_mul(*height as usize) else {
                    return (false, false);
                };
                if data.len() != expected {
                    return (false, false);
                }

                if dims_changed {
                    let Ok(mut new_surface) =
                        cairo::ImageSurface::create(cairo::Format::ARgb32, *width, *height)
                    else {
                        return (false, false);
                    };
                    let target_stride = new_surface.stride().max(0) as usize;
                    if target_stride < row_bytes {
                        return (false, false);
                    }
                    let Ok(mut target) = new_surface.data() else {
                        return (false, false);
                    };
                    if target.len() < target_stride.saturating_mul(*height as usize) {
                        return (false, false);
                    }
                    for row in 0..*height as usize {
                        let src_off = row * row_bytes;
                        let dst_off = row * target_stride;
                        target[dst_off..dst_off + row_bytes]
                            .copy_from_slice(&data[src_off..src_off + row_bytes]);
                    }
                    drop(target);
                    new_surface.mark_dirty();
                    *surface = new_surface;
                    (true, true)
                } else {
                    surface.flush();
                    let target_stride = surface.stride().max(0) as usize;
                    if target_stride < row_bytes {
                        return (false, false);
                    }
                    let Ok(mut target) = surface.data() else {
                        return (false, false);
                    };
                    if target.len() < target_stride.saturating_mul(*height as usize) {
                        return (false, false);
                    }
                    for row in 0..*height as usize {
                        let src_off = row * row_bytes;
                        let dst_off = row * target_stride;
                        target[dst_off..dst_off + row_bytes]
                            .copy_from_slice(&data[src_off..src_off + row_bytes]);
                    }
                    drop(target);
                    surface.mark_dirty();
                    (true, false)
                }
            }
            #[cfg(test)]
            UndoPixels::Rotate90 { clockwise } => {
                let Some(surface) = surface_slot.as_mut() else {
                    return (false, false);
                };
                let old_w = surface.width();
                let old_h = surface.height();
                let Some(rotated) = rotate_surface_90(surface, *clockwise) else {
                    return (false, false);
                };
                let dims_changed = rotated.width() != old_w || rotated.height() != old_h;
                *surface = rotated;
                (true, dims_changed)
            }
            _ => {
                let Some(surface) = surface_slot.as_mut() else {
                    return (false, false);
                };
                let ok = self.restore_into(surface);
                if ok {
                    surface.mark_dirty();
                }
                (ok, false)
            }
        }
    }

    /// Put every captured piece back where it came from.
    pub(super) fn restore_into(&self, surface: &mut cairo::ImageSurface) -> bool {
        match self {
            UndoPixels::Tiles(tiled) => tiled.restore_into(surface),
            #[cfg(test)]
            UndoPixels::Snapshot(snapshot) => restore_snapshot(surface, snapshot),
            UndoPixels::MovePair { src, dst } => {
                restore_snapshot(surface, dst) && restore_snapshot(surface, src)
            }
            #[cfg(test)]
            UndoPixels::FlipH => flip_surface_horizontal(surface),
            #[cfg(test)]
            UndoPixels::FlipV => flip_surface_vertical(surface),
            #[cfg(test)]
            UndoPixels::Rotate90 { clockwise } => {
                let Some(rotated) = rotate_surface_90(surface, *clockwise) else {
                    return false;
                };
                if rotated.width() != surface.width() || rotated.height() != surface.height() {
                    return false;
                }
                *surface = rotated;
                true
            }
            #[cfg(test)]
            UndoPixels::Full {
                width,
                height,
                data,
            } => {
                if *width <= 0
                    || *height <= 0
                    || surface.width() != *width
                    || surface.height() != *height
                {
                    return false;
                }
                let Some(row_bytes) = (*width as usize).checked_mul(4) else {
                    return false;
                };
                let Some(expected) = row_bytes.checked_mul(*height as usize) else {
                    return false;
                };
                if data.len() != expected {
                    return false;
                }
                surface.flush();
                let target_stride = surface.stride().max(0) as usize;
                if target_stride < row_bytes {
                    return false;
                }
                let Ok(mut target) = surface.data() else {
                    return false;
                };
                if target.len() < target_stride.saturating_mul(*height as usize) {
                    return false;
                }
                for row in 0..*height as usize {
                    let src_off = row * row_bytes;
                    let dst_off = row * target_stride;
                    target[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&data[src_off..src_off + row_bytes]);
                }
                drop(target);
                surface.mark_dirty();
                true
            }
        }
    }

    /// Capture what `surface` holds right now over the same pixels this step covers.
    fn capture_current(&self, surface: &mut cairo::ImageSurface) -> Option<Self> {
        let capture = |surface: &mut cairo::ImageSurface, snapshot: &UndoSnapshot| {
            let (x0, y0, x1, y1) = snapshot.rect();
            UndoSnapshot::capture(surface, Dirty::Rect(x0, y0, x1, y1))
        };

        match self {
            UndoPixels::Tiles(tiled) => Some(UndoPixels::Tiles(tiled.capture_current(surface))),
            #[cfg(test)]
            UndoPixels::Snapshot(snapshot) => Some(UndoPixels::Snapshot(capture(surface, snapshot))),
            UndoPixels::MovePair { src, dst } => {
                let cur_dst = capture(surface, dst);
                let cur_src = capture(surface, src);
                Some(UndoPixels::MovePair {
                    src: cur_src,
                    dst: cur_dst,
                })
            }
            #[cfg(test)]
            UndoPixels::Full { .. } => UndoPixels::capture_full(surface),
            #[cfg(test)]
            UndoPixels::FlipH => Some(UndoPixels::FlipH),
            #[cfg(test)]
            UndoPixels::FlipV => Some(UndoPixels::FlipV),
            #[cfg(test)]
            UndoPixels::Rotate90 { clockwise } => Some(UndoPixels::Rotate90 {
                clockwise: !*clockwise,
            }),
        }
    }

    pub(super) fn byte_len(&self) -> u64 {
        let captured = |snapshot: &UndoSnapshot| {
            snapshot.data.as_ref().map_or(0, |data| data.len() as u64)
        };

        match self {
            UndoPixels::Tiles(tiled) => tiled.byte_len(),
            #[cfg(test)]
            UndoPixels::Snapshot(snapshot) => captured(snapshot),
            UndoPixels::MovePair { src, dst } => captured(src) + captured(dst),
            #[cfg(test)]
            UndoPixels::Full { data, .. } => data.len() as u64,
            #[cfg(test)]
            UndoPixels::FlipH | UndoPixels::FlipV | UndoPixels::Rotate90 { .. } => 0,
        }
    }

    fn dirty_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        match self {
            UndoPixels::Tiles(tiled) => tiled.dirty_bounds(),
            #[cfg(test)]
            UndoPixels::Snapshot(snap) => snap.dirty_bounds(),
            UndoPixels::MovePair { src, dst } => {
                union_bounds([src.dirty_bounds(), dst.dirty_bounds()].into_iter().flatten())
            }
            #[cfg(test)]
            UndoPixels::Full { .. }
            | UndoPixels::FlipH
            | UndoPixels::FlipV
            | UndoPixels::Rotate90 { .. } => None,
        }
    }
}

fn union_bounds(iter: impl Iterator<Item = (i32, i32, i32, i32)>) -> Option<(i32, i32, i32, i32)> {
    let mut acc: Option<(i32, i32, i32, i32)> = None;
    for (x, y, w, h) in iter {
        if w <= 0 || h <= 0 {
            continue;
        }
        acc = Some(match acc {
            None => (x, y, x + w, y + h),
            Some((ax0, ay0, ax1, ay1)) => (ax0.min(x), ay0.min(y), ax1.max(x + w), ay1.max(y + h)),
        });
    }
    acc.map(|(x0, y0, x1, y1)| (x0, y0, x1 - x0, y1 - y0))
}

pub(super) fn restore_snapshot(surface: &mut cairo::ImageSurface, snapshot: &UndoSnapshot) -> bool {
    let surface_width = surface.width().max(0) as usize;
    let surface_height = surface.height().max(0) as usize;
    if snapshot.x0.saturating_add(snapshot.width) > surface_width
        || snapshot.y0.saturating_add(snapshot.height) > surface_height
    {
        return false;
    }
    if snapshot.width == 0 || snapshot.height == 0 {
        return true;
    }

    surface.flush();
    let Some(row_bytes) = snapshot.width.checked_mul(4) else {
        return false;
    };
    let target_stride = surface.stride().max(0) as usize;
    if target_stride < snapshot.x0.saturating_mul(4).saturating_add(row_bytes) {
        return false;
    }
    let Ok(mut target) = surface.data() else {
        return false;
    };
    if target.len() < snapshot.y0.saturating_add(snapshot.height).saturating_mul(target_stride) {
        return false;
    }

    match snapshot.data.as_ref() {
        None => {
            for row in snapshot.y0..snapshot.y0 + snapshot.height {
                let start = row * target_stride + snapshot.x0 * 4;
                target[start..start + row_bytes].fill(0);
            }
        }
        Some(data) => {
            if data.len() < snapshot.height.saturating_mul(row_bytes) {
                return false;
            }
            for row in 0..snapshot.height {
                let source = row * row_bytes;
                let target_offset = (snapshot.y0 + row) * target_stride + snapshot.x0 * 4;
                target[target_offset..target_offset + row_bytes]
                    .copy_from_slice(&data[source..source + row_bytes]);
            }
        }
    }

    drop(target);
    surface.mark_dirty();
    true
}

/// Geometric transform undo payload for multi-layer stacks.
pub(super) enum UndoTransform {
    FlipH,
    FlipV,
    Rotate90 { clockwise: bool },
    StackSnapshot(LayerStack),
}

impl UndoTransform {
    fn byte_len(&self) -> u64 {
        match self {
            UndoTransform::FlipH | UndoTransform::FlipV | UndoTransform::Rotate90 { .. } => 0,
            UndoTransform::StackSnapshot(stack) => layer_stack_bytes(stack),
        }
    }
}

fn base_surface_bytes(rc: &std::rc::Rc<cairo::ImageSurface>, seen_bases: &mut HashSet<usize>) -> u64 {
    let ptr = std::rc::Rc::as_ptr(rc) as usize;
    if seen_bases.insert(ptr) {
        let w = rc.width().max(0) as u64;
        let h = rc.height().max(0) as u64;
        w.saturating_mul(h).saturating_mul(4)
    } else {
        0
    }
}

fn layer_stack_bytes(stack: &LayerStack) -> u64 {
    layer_stack_bytes_with_seen(stack, &mut HashSet::new())
}

fn layer_stack_bytes_with_seen(stack: &LayerStack, seen_bases: &mut HashSet<usize>) -> u64 {
    stack
        .layers
        .iter()
        .map(|l| {
            let w = l.surface.width().max(0) as u64;
            let h = l.surface.height().max(0) as u64;
            let surface = w * h * 4;
            // The object base is a real allocation that the snapshot keeps alive via
            // its `Rc`, so the 512 MB guard must see it once per distinct allocation.
            let base = l
                .base
                .as_ref()
                .map(|b| base_surface_bytes(b, seen_bases))
                .unwrap_or(0);
            let objects = super::objects::objects_bytes(&l.objects);
            surface + base + objects
        })
        .sum()
}

/// The `base` surface an [`UndoAction::UndoObjects`] entry must install when applied.
///
/// # Why this is ONE field and not a three-way choice
///
/// Every entry stores, at PUSH time, the exact base it has to be baked against.
/// Applying it is then always the same operation — install that base — and the reverse
/// entry is derived from whatever was live just before, so N undo/redo cycles are safe.
///
/// This replaced a `Keep | Restore(rc) | Drop` enum, and then an `Option`, both of which
/// let an entry INHERIT the base the previous entry happened to leave behind. Two data
/// -loss bugs came from that:
///
/// - Undo of an ordinary object edit installed `None` over the live base, so `rebake`
///   skipped the base blit and repainted only the surviving objects: the photo
///   underneath was erased.
/// - Redo across a flatten ran with `base == None` for the same reason, i.e. the same
///   wipe reached through the other direction. `rebake` is clear-then-rebuild, so an
///   entry that installs objects while no base is present has nothing to rebuild FROM.
///
/// Carrying the base per entry removes the state that made both possible: an entry no
/// longer depends on what ran before it. The cost is one `Rc` refcount bump per entry,
/// never a pixel copy.
#[derive(Clone, Debug)]
pub(super) struct BaseChange(pub(super) Option<std::rc::Rc<cairo::ImageSurface>>);

/// Unified undo payload covering pixels, layer stack mutations, transforms, and adjustments.
pub(super) enum UndoAction {
    Pixels {
        layer_index: usize,
        pixels: UndoPixels,
    },
    UndoLayerStack(LayerStack),
    /// Non-pixel metadata edit (visibility, lock, opacity, blend mode, rename)
    /// requiring zero surface clones.
    UndoLayerProps {
        layer_index: usize,
        before: LayerMeta,
        after: LayerMeta,
    },
    MoveLayer {
        layer_index: usize,
        offset: (i32, i32),
    },
    Transform(UndoTransform),
    /// Objects were added, moved, restyled or deleted on one layer.
    ///
    /// Pushed only AFTER a successful bake, so a failed bake cannot leave an undo
    /// entry that claims an edit which never reached the surface. The surface is
    /// re-derivable from `before`/`after`, which is why no pixels are stored.
    ///
    /// `base_change` carries the EXACT base this entry must be baked against, captured
    /// when the entry was pushed. Applying the entry installs it, unconditionally, and
    /// the reverse entry is derived from whatever was live just beforehand.
    ///
    /// Carrying the base per entry is what makes an entry replayable on its own. The
    /// two obvious alternative encodings both let an entry INHERIT whatever a previous
    /// undo/redo left in `layer.base`, and both produced the same data loss in opposite
    /// directions: undo of an ordinary edit installed `None` over the live base, and
    /// redo across a flatten ran with `None` for the same reason. `Layer::rebake` is
    /// clear-then-rebuild, so "objects with no base" is a state it cannot paint — it
    /// clears the surface and repaints only the objects, erasing the photo.
    ///
    /// The cost of carrying it is one `Rc` refcount bump per entry, never a pixel copy.
    ///
    /// Cloning an `Rc` base is a refcount bump, not a pixel copy. `byte_len` reports
    /// only object heap bytes, while `UndoHistory::undo_stack_bytes` deduplicates
    /// `BaseChange` across the stack by `Rc::as_ptr` so shared bases are charged once
    /// and distinct post-flatten bases are bounded by `MAX_UNDO_BYTES`.
    UndoObjects {
        layer_index: usize,
        before: Vec<crate::widgets::draw::objects::DrawObject>,
        after: Vec<crate::widgets::draw::objects::DrawObject>,
        base_change: BaseChange,
    },
    #[allow(dead_code)]
    UndoAdjustments {
        adjustments: Adjustments,
        preset: FilterPreset,
        layer_index: Option<usize>,
        pixels: Option<TiledUndoSnapshot>,
    },
}

impl UndoAction {
    pub(super) fn byte_len(&self) -> u64 {
        match self {
            UndoAction::Pixels { pixels, .. } => pixels.byte_len(),
            UndoAction::UndoLayerStack(stack) => layer_stack_bytes(stack),
            UndoAction::UndoLayerProps { before, after, .. } => {
                (std::mem::size_of::<LayerMeta>() * 2) as u64
                    + before.name.capacity() as u64
                    + after.name.capacity() as u64
            }
            UndoAction::MoveLayer { .. } => 0,
            UndoAction::Transform(tr) => tr.byte_len(),
            UndoAction::UndoObjects {
                before, after, ..
            } => {
                // Real heap cost of the object lists; `BaseChange` is deduplicated
                // across the stack in `UndoHistory::undo_stack_bytes` so a shared
                // `Rc` is counted once while distinct bases are still bounded.
                super::objects::objects_bytes(before) + super::objects::objects_bytes(after)
            }
            UndoAction::UndoAdjustments { pixels, .. } => {
                pixels.as_ref().map_or(0, TiledUndoSnapshot::byte_len)
            }
        }
    }

    fn stack_budget_bytes(&self, seen_bases: &mut HashSet<usize>) -> u64 {
        match self {
            UndoAction::UndoLayerStack(stack) => layer_stack_bytes_with_seen(stack, seen_bases),
            UndoAction::Transform(UndoTransform::StackSnapshot(stack)) => {
                layer_stack_bytes_with_seen(stack, seen_bases)
            }
            UndoAction::UndoObjects {
                before,
                after,
                base_change,
                ..
            } => {
                let obj_bytes =
                    super::objects::objects_bytes(before) + super::objects::objects_bytes(after);
                let base_bytes = base_change
                    .0
                    .as_ref()
                    .map_or(0, |rc| base_surface_bytes(rc, seen_bases));
                obj_bytes.saturating_add(base_bytes)
            }
            _ => self.byte_len(),
        }
    }
}

pub(super) struct UndoEntry {
    pub(super) action: UndoAction,
    pub(super) prev_revision: u64,
    pub(super) next_revision: u64,
    pub(super) selection_before: Option<(f64, f64, f64, f64)>,
    pub(super) selection_after: Option<(f64, f64, f64, f64)>,
    pub(super) sync_selection: bool,
}

#[cfg(test)]
pub(super) enum UndoOutcome {
    Empty,
    Failed,
    Applied {
        dimensions_changed: bool,
        new_selection: Option<Option<(f64, f64, f64, f64)>>,
    },
}

pub(super) enum LayerUndoOutcome {
    Empty,
    Failed,
    Applied {
        dimensions_changed: bool,
        layers_changed: bool,
        dirty_rect: Option<(i32, i32, i32, i32)>,
        new_selection: Option<Option<(f64, f64, f64, f64)>>,
    },
}

#[derive(Default)]
pub(super) struct UndoHistory {
    pub(super) undo_stack: Vec<UndoEntry>,
    pub(super) redo_stack: Vec<UndoEntry>,
    pub(super) revision_seq: u64,
    pub(super) current_revision: u64,
    pub(super) saved_revision: Option<u64>,
}

impl UndoHistory {
    pub(super) fn reset(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.revision_seq = 0;
        self.current_revision = 0;
        self.saved_revision = Some(0);
    }

    pub(super) fn mark_saved(&mut self) {
        self.saved_revision = Some(self.current_revision);
    }

    pub(super) fn is_changed(&self) -> bool {
        self.saved_revision != Some(self.current_revision)
    }

    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(super) fn push(
        &mut self,
        pixels: UndoPixels,
        selection_change: Option<(Option<(f64, f64, f64, f64)>, Option<(f64, f64, f64, f64)>)>,
    ) {
        self.push_action(
            UndoAction::Pixels {
                layer_index: 0,
                pixels,
            },
            selection_change,
        );
    }

    fn entries_budget_bytes(entries: &[UndoEntry], seen_bases: &mut HashSet<usize>) -> u64 {
        entries
            .iter()
            .map(|entry| entry.action.stack_budget_bytes(seen_bases))
            .fold(0u64, u64::saturating_add)
    }

    /// Total memory footprint of `undo_stack`, charging each distinct
    /// `Rc<cairo::ImageSurface>` base at most once across undo entries.
    #[cfg(test)]
    pub(super) fn undo_stack_bytes(&self) -> u64 {
        let mut seen_bases = HashSet::new();
        Self::entries_budget_bytes(&self.undo_stack, &mut seen_bases)
    }

    /// Total memory footprint across BOTH `undo_stack` and `redo_stack`, charging
    /// each distinct `Rc<cairo::ImageSurface>` base at most once across the entire
    /// history.
    pub(super) fn total_history_bytes(&self) -> u64 {
        let mut seen_bases = HashSet::new();
        let undo = Self::entries_budget_bytes(&self.undo_stack, &mut seen_bases);
        let redo = Self::entries_budget_bytes(&self.redo_stack, &mut seen_bases);
        undo.saturating_add(redo)
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn push_action(
        &mut self,
        action: UndoAction,
        selection_change: Option<(Option<(f64, f64, f64, f64)>, Option<(f64, f64, f64, f64)>)>,
    ) {
        let prev_revision = self.current_revision;
        self.revision_seq = self.revision_seq.wrapping_add(1);
        let next_revision = self.revision_seq;
        self.current_revision = next_revision;

        let (sync_selection, selection_before, selection_after) = match selection_change {
            Some((before, after)) => (true, before, after),
            None => (false, None, None),
        };

        self.undo_stack.push(UndoEntry {
            action,
            prev_revision,
            next_revision,
            selection_before,
            selection_after,
            sync_selection,
        });

        self.redo_stack.clear();

        while self.undo_stack.len() > MAX_UNDO_STEPS.max(1) {
            self.undo_stack.remove(0);
        }
        if self.undo_stack.len() > 1 {
            let mut total = self.total_history_bytes();
            while self.undo_stack.len() > 1 && total > MAX_UNDO_BYTES as u64 {
                self.undo_stack.remove(0);
                total = self.total_history_bytes();
            }
        }
    }

    pub(super) fn discard_last(&mut self) {
        if let Some(popped) = self.undo_stack.pop() {
            debug_assert_eq!(
                self.current_revision, popped.next_revision,
                "discard_last must only pop the step whose revision is currently live"
            );
            self.current_revision = popped.prev_revision;
        }
    }

    /// Single-surface undo used by standalone surface unit tests.
    #[cfg(test)]
    pub(super) fn undo(&mut self, surface_slot: &mut Option<cairo::ImageSurface>) -> UndoOutcome {
        let Some(entry) = self.undo_stack.pop() else {
            return UndoOutcome::Empty;
        };
        let UndoAction::Pixels {
            layer_index,
            pixels,
        } = entry.action
        else {
            self.undo_stack.push(entry);
            return UndoOutcome::Failed;
        };
        let Some(surface) = surface_slot.as_mut() else {
            self.undo_stack.push(UndoEntry {
                action: UndoAction::Pixels {
                    layer_index,
                    pixels,
                },
                ..entry
            });
            return UndoOutcome::Failed;
        };
        let Some(current) = pixels.capture_current(surface) else {
            self.undo_stack.push(UndoEntry {
                action: UndoAction::Pixels {
                    layer_index,
                    pixels,
                },
                ..entry
            });
            return UndoOutcome::Failed;
        };
        let (restored, dimensions_changed) = pixels.restore_into_slot(surface_slot);
        if !restored {
            self.undo_stack.push(UndoEntry {
                action: UndoAction::Pixels {
                    layer_index,
                    pixels,
                },
                ..entry
            });
            return UndoOutcome::Failed;
        }

        self.current_revision = entry.prev_revision;
        self.redo_stack.push(UndoEntry {
            action: UndoAction::Pixels {
                layer_index,
                pixels: current,
            },
            prev_revision: entry.prev_revision,
            next_revision: entry.next_revision,
            selection_before: entry.selection_before,
            selection_after: entry.selection_after,
            sync_selection: entry.sync_selection,
        });

        UndoOutcome::Applied {
            dimensions_changed,
            new_selection: entry.sync_selection.then_some(entry.selection_before),
        }
    }

    /// Single-surface redo used by standalone surface unit tests.
    #[cfg(test)]
    pub(super) fn redo(&mut self, surface_slot: &mut Option<cairo::ImageSurface>) -> UndoOutcome {
        let Some(entry) = self.redo_stack.pop() else {
            return UndoOutcome::Empty;
        };
        let UndoAction::Pixels {
            layer_index,
            pixels,
        } = entry.action
        else {
            self.redo_stack.push(entry);
            return UndoOutcome::Failed;
        };
        let Some(surface) = surface_slot.as_mut() else {
            self.redo_stack.push(UndoEntry {
                action: UndoAction::Pixels {
                    layer_index,
                    pixels,
                },
                ..entry
            });
            return UndoOutcome::Failed;
        };
        let Some(current) = pixels.capture_current(surface) else {
            self.redo_stack.push(UndoEntry {
                action: UndoAction::Pixels {
                    layer_index,
                    pixels,
                },
                ..entry
            });
            return UndoOutcome::Failed;
        };
        let (restored, dimensions_changed) = pixels.restore_into_slot(surface_slot);
        if !restored {
            self.redo_stack.push(UndoEntry {
                action: UndoAction::Pixels {
                    layer_index,
                    pixels,
                },
                ..entry
            });
            return UndoOutcome::Failed;
        }

        self.current_revision = entry.next_revision;
        self.undo_stack.push(UndoEntry {
            action: UndoAction::Pixels {
                layer_index,
                pixels: current,
            },
            prev_revision: entry.prev_revision,
            next_revision: entry.next_revision,
            selection_before: entry.selection_before,
            selection_after: entry.selection_after,
            sync_selection: entry.sync_selection,
        });

        UndoOutcome::Applied {
            dimensions_changed,
            new_selection: entry.sync_selection.then_some(entry.selection_after),
        }
    }

    /// Unified undo for `LpDrawCanvas` operating on `LayerStack` and `Adjustments`.
    pub(super) fn undo_layers(
        &mut self,
        stack_slot: &mut Option<LayerStack>,
        adjustments: &mut Adjustments,
        preset: &mut FilterPreset,
    ) -> LayerUndoOutcome {
        let Some(entry) = self.undo_stack.pop() else {
            return LayerUndoOutcome::Empty;
        };
        let Some(stack) = stack_slot.as_mut() else {
            self.undo_stack.push(entry);
            return LayerUndoOutcome::Failed;
        };

        let result = apply_action_on_stack(entry.action, stack, adjustments, preset);
        match result {
            Ok((reverse, dimensions_changed, layers_changed, dirty_rect)) => {
                self.current_revision = entry.prev_revision;
                self.redo_stack.push(UndoEntry {
                    action: reverse,
                    prev_revision: entry.prev_revision,
                    next_revision: entry.next_revision,
                    selection_before: entry.selection_before,
                    selection_after: entry.selection_after,
                    sync_selection: entry.sync_selection,
                });
                LayerUndoOutcome::Applied {
                    dimensions_changed,
                    layers_changed,
                    dirty_rect,
                    new_selection: entry.sync_selection.then_some(entry.selection_before),
                }
            }
            Err(orig) => {
                self.undo_stack.push(UndoEntry {
                    action: *orig,
                    ..entry
                });
                LayerUndoOutcome::Failed
            }
        }
    }

    /// Unified redo for `LpDrawCanvas` operating on `LayerStack` and `Adjustments`.
    pub(super) fn redo_layers(
        &mut self,
        stack_slot: &mut Option<LayerStack>,
        adjustments: &mut Adjustments,
        preset: &mut FilterPreset,
    ) -> LayerUndoOutcome {
        let Some(entry) = self.redo_stack.pop() else {
            return LayerUndoOutcome::Empty;
        };
        let Some(stack) = stack_slot.as_mut() else {
            self.redo_stack.push(entry);
            return LayerUndoOutcome::Failed;
        };

        let result = apply_action_on_stack(entry.action, stack, adjustments, preset);
        match result {
            Ok((reverse, dimensions_changed, layers_changed, dirty_rect)) => {
                self.current_revision = entry.next_revision;
                self.undo_stack.push(UndoEntry {
                    action: reverse,
                    prev_revision: entry.prev_revision,
                    next_revision: entry.next_revision,
                    selection_before: entry.selection_before,
                    selection_after: entry.selection_after,
                    sync_selection: entry.sync_selection,
                });
                LayerUndoOutcome::Applied {
                    dimensions_changed,
                    layers_changed,
                    dirty_rect,
                    new_selection: entry.sync_selection.then_some(entry.selection_after),
                }
            }
            Err(orig) => {
                self.redo_stack.push(UndoEntry {
                    action: *orig,
                    ..entry
                });
                LayerUndoOutcome::Failed
            }
        }
    }
}

type StackActionOutcome = (UndoAction, bool, bool, Option<(i32, i32, i32, i32)>);

fn apply_action_on_stack(
    action: UndoAction,
    stack: &mut LayerStack,
    adjustments: &mut Adjustments,
    preset: &mut FilterPreset,
) -> Result<StackActionOutcome, Box<UndoAction>> {
    match action {
        UndoAction::Pixels {
            layer_index,
            pixels,
        } => {
            let layer_count = stack.layers.len();
            let old_w = stack.width;
            let old_h = stack.height;
            let Some(layer) = stack.layers.get_mut(layer_index) else {
                return Err(Box::new(UndoAction::Pixels {
                    layer_index,
                    pixels,
                }));
            };
            let Some(current) = pixels.capture_current(&mut layer.surface) else {
                return Err(Box::new(UndoAction::Pixels {
                    layer_index,
                    pixels,
                }));
            };
            let local_dirty = pixels.dirty_bounds();
            let offset_x = layer.offset_x;
            let offset_y = layer.offset_y;
            let mut slot = Some(
                cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).map_err(|_| {
                    Box::new(UndoAction::Pixels {
                        layer_index,
                        pixels: current.clone_for_err(),
                    })
                })?,
            );
            // Swap layer surface into temporary slot to reuse restore_into_slot cleanly.
            if let Some(temp) = slot.as_mut() {
                std::mem::swap(&mut layer.surface, temp);
            }
            let (restored, dims_changed) = pixels.restore_into_slot(&mut slot);
            if let Some(temp) = slot.take() {
                // The snapshot being restored already has any objects BAKED into it, so
                // the object list must go with the swap: keeping it would make the next
                // rebake draw those objects a second time on top of themselves.
                layer.replace_surface(temp);
            }
            if !restored {
                return Err(Box::new(UndoAction::Pixels {
                    layer_index,
                    pixels,
                }));
            }
            let new_layer_w = layer.surface.width().max(1);
            let new_layer_h = layer.surface.height().max(1);
            if dims_changed && layer_count == 1 {
                stack.width = new_layer_w;
                stack.height = new_layer_h;
            }
            let canvas_dims_changed = stack.width != old_w || stack.height != old_h;
            let dirty = if canvas_dims_changed {
                None
            } else {
                local_dirty.map(|(x, y, w, h)| (x + offset_x, y + offset_y, w, h))
            };
            Ok((
                UndoAction::Pixels {
                    layer_index,
                    pixels: current,
                },
                canvas_dims_changed,
                false,
                dirty,
            ))
        }
        UndoAction::UndoLayerStack(mut prev_stack) => {
            let dims_changed =
                stack.width != prev_stack.width || stack.height != prev_stack.height;
            std::mem::swap(stack, &mut prev_stack);
            Ok((
                UndoAction::UndoLayerStack(prev_stack),
                dims_changed,
                true,
                None,
            ))
        }
        UndoAction::UndoLayerProps {
            layer_index,
            before,
            after,
        } => {
            let Some(layer) = stack.layers.get_mut(layer_index) else {
                return Err(Box::new(UndoAction::UndoLayerProps {
                    layer_index,
                    before,
                    after,
                }));
            };
            let current = layer.meta();
            layer.apply_meta(&before);
            Ok((
                UndoAction::UndoLayerProps {
                    layer_index,
                    before: current,
                    after: before,
                },
                false,
                true,
                None,
            ))
        }
        UndoAction::MoveLayer {
            layer_index,
            offset,
        } => {
            let Some(layer) = stack.layers.get_mut(layer_index) else {
                return Err(Box::new(UndoAction::MoveLayer {
                    layer_index,
                    offset,
                }));
            };
            let prev_offset = (layer.offset_x, layer.offset_y);
            layer.offset_x = offset.0;
            layer.offset_y = offset.1;
            Ok((
                UndoAction::MoveLayer {
                    layer_index,
                    offset: prev_offset,
                },
                false,
                true,
                None,
            ))
        }
        UndoAction::Transform(tr) => match tr {
            UndoTransform::FlipH => {
                if !flip_layer_stack_horizontal(stack) {
                    return Err(Box::new(UndoAction::Transform(UndoTransform::FlipH)));
                }
                Ok((
                    UndoAction::Transform(UndoTransform::FlipH),
                    false,
                    false,
                    None,
                ))
            }
            UndoTransform::FlipV => {
                if !flip_layer_stack_vertical(stack) {
                    return Err(Box::new(UndoAction::Transform(UndoTransform::FlipV)));
                }
                Ok((
                    UndoAction::Transform(UndoTransform::FlipV),
                    false,
                    false,
                    None,
                ))
            }
            UndoTransform::Rotate90 { clockwise } => {
                let old_w = stack.width;
                let old_h = stack.height;
                if !rotate_layer_stack_90(stack, clockwise) {
                    return Err(Box::new(UndoAction::Transform(UndoTransform::Rotate90 {
                        clockwise,
                    })));
                }
                let dims_changed = stack.width != old_w || stack.height != old_h;
                Ok((
                    UndoAction::Transform(UndoTransform::Rotate90 {
                        clockwise: !clockwise,
                    }),
                    dims_changed,
                    false,
                    None,
                ))
            }
            UndoTransform::StackSnapshot(mut prev_stack) => {
                let dims_changed =
                    stack.width != prev_stack.width || stack.height != prev_stack.height;
                std::mem::swap(stack, &mut prev_stack);
                Ok((
                    UndoAction::Transform(UndoTransform::StackSnapshot(prev_stack)),
                    dims_changed,
                    true,
                    None,
                ))
            }
        },
        UndoAction::UndoAdjustments {
            adjustments: prev_adj,
            preset: prev_preset,
            layer_index,
            pixels,
        } => {
            let mut next_pixels = None;
            let mut dirty = None;
            if let (Some(idx), Some(tiled)) = (layer_index, pixels.as_ref()) {
                let Some(layer) = stack.layers.get_mut(idx) else {
                    return Err(Box::new(UndoAction::UndoAdjustments {
                        adjustments: prev_adj,
                        preset: prev_preset,
                        layer_index,
                        pixels,
                    }));
                };
                let cur_tiled = tiled.capture_current(&mut layer.surface);
                if !tiled.restore_into(&mut layer.surface) {
                    return Err(Box::new(UndoAction::UndoAdjustments {
                        adjustments: prev_adj,
                        preset: prev_preset,
                        layer_index,
                        pixels,
                    }));
                }
                dirty = tiled
                    .dirty_bounds()
                    .map(|(x, y, w, h)| (x + layer.offset_x, y + layer.offset_y, w, h));
                next_pixels = Some(cur_tiled);
            }
            let cur_adj = *adjustments;
            let cur_preset = *preset;
            *adjustments = prev_adj;
            *preset = prev_preset;
            Ok((
                UndoAction::UndoAdjustments {
                    adjustments: cur_adj,
                    preset: cur_preset,
                    layer_index,
                    pixels: next_pixels,
                },
                false,
                false,
                dirty,
            ))
        }
        UndoAction::UndoObjects {
            layer_index,
            before,
            after,
            base_change,
        } => {
            let Some(layer) = stack.layers.get_mut(layer_index) else {
                return Err(Box::new(UndoAction::UndoObjects {
                    layer_index,
                    before,
                    after,
                    base_change,
                }));
            };
            // Install the object list, then the base this entry carries.
            //
            // The arm used to install `base_before` unconditionally while every
            // ordinary object edit carried `None`, so undoing a shape installed `None`
            // as the base, `Layer::rebake` skipped the base blit, and the photo
            // underneath was replaced by whatever objects survived. That is why the
            // base is now CAPTURED AT PUSH TIME and carried on the entry instead of
            // recomputed here.
            //
            // Clone the entry's own target list up front. `before` is moved INTO the
            // layer immediately below, so the rollback path can no longer read it.
            let target_objects = before.clone();
            let wanted = std::mem::replace(&mut layer.objects, before);
            // Install the base this entry carries, whatever it is.
            //
            // Always installing — rather than "leave it alone" for ordinary edits — is
            // what makes an entry independent of what ran before it. Two data-loss bugs
            // came from the opposite: undo of an ordinary edit installing `None` over
            // the live base, and redo across a flatten inheriting `None`. `rebake` is
            // clear-then-rebuild, so "objects with no base" is a state it cannot paint.
            let previous = layer.base.clone();
            layer.base = base_change.0.clone();
            // The reverse is derived from the LIVE value, never stored precomputed, so
            // any number of undo/redo cycles stays correct.
            let reverse_change = BaseChange(previous.clone());
            if !layer.rebake() {
                // Put both back and report the action unchanged, so the history
                // stacks keep whatever they had instead of silently losing a step.
                //
                // The re-pushed entry must carry the ORIGINAL target list, not
                // `layer.objects`: after the restore that is what `wanted` holds, so
                // re-pushing it would make a retried undo replace the list with itself,
                // rebake, and report success while undoing nothing.
                layer.objects = wanted;
                layer.base = previous;
                let _ = layer.rebake();
                return Err(Box::new(UndoAction::UndoObjects {
                    layer_index,
                    before: target_objects,
                    after,
                    base_change,
                }));
            }
            let dirty = layer_bounds_dirty(layer);
            Ok((
                UndoAction::UndoObjects {
                    layer_index,
                    before: wanted,
                    after,
                    base_change: reverse_change,
                },
                false,
                true,
                dirty,
            ))
        }
    }
}

/// Canvas-space rectangle covering every object on `layer`, or `None` when the
/// layer has no objects (so the caller invalidates the whole layer instead).
fn layer_bounds_dirty(layer: &super::layers::Layer) -> Option<(i32, i32, i32, i32)> {
    let mut it = layer.objects.iter();
    let first = it.next()?.bounds();
    let mut acc = first;
    for obj in it {
        let b = obj.bounds();
        acc = (acc.0.min(b.0), acc.1.min(b.1), acc.2.max(b.2), acc.3.max(b.3));
    }
    let x0 = (acc.0.floor() as i32).saturating_add(layer.offset_x).max(0);
    let y0 = (acc.1.floor() as i32).saturating_add(layer.offset_y).max(0);
    let x1 = (acc.2.ceil() as i32).saturating_add(layer.offset_x);
    let y1 = (acc.3.ceil() as i32).saturating_add(layer.offset_y);
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

impl UndoPixels {
    fn clone_for_err(&self) -> Self {
        match self {
            UndoPixels::Tiles(t) => UndoPixels::Tiles(t.clone()),
            #[cfg(test)]
            UndoPixels::Snapshot(s) => UndoPixels::Snapshot(s.clone()),
            UndoPixels::MovePair { src, dst } => UndoPixels::MovePair {
                src: src.clone(),
                dst: dst.clone(),
            },
            #[cfg(test)]
            UndoPixels::Full {
                width,
                height,
                data,
            } => UndoPixels::Full {
                width: *width,
                height: *height,
                data: data.clone(),
            },
            #[cfg(test)]
            UndoPixels::FlipH => UndoPixels::FlipH,
            #[cfg(test)]
            UndoPixels::FlipV => UndoPixels::FlipV,
            #[cfg(test)]
            UndoPixels::Rotate90 { clockwise } => UndoPixels::Rotate90 {
                clockwise: *clockwise,
            },
        }
    }
}

// Model-level tests for the `UndoObjects` base handling.
//
// These exist because the destructive bug was INVISIBLE to every pixel-free test: the
// object list was restored correctly, so geometry assertions passed while the photo
// underneath had been erased. The only property that separates "the undo worked" from
// "the undo ate the image" is what the BASE surface contains, so that is what these
// assert.
//
// They drive `apply_action_on_stack` directly rather than a `LpDrawCanvas`: that is the
// exact code the widget's Ctrl+Z reaches, so the real arm is under test, and it keeps
// the assertion on `base` instead of on whatever the widget happened to paint.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::draw::objects::DrawObject;
    use crate::widgets::draw::tools::{DrawTool, FillMode, StrokeStyle};

    /// A single-layer stack whose surface is filled with a known colour.
    fn stack_with_photo(width: i32, height: i32, rgb: (f64, f64, f64)) -> LayerStack {
        let surface =
            cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).expect("surface");
        {
            let cr = cairo::Context::new(&surface).expect("context");
            cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
            let _ = cr.paint();
        }
        surface.flush();
        LayerStack::from_surface(surface, "Photo")
    }

    /// Read one pixel of a layer's surface as `(r, g, b, a)` bytes.
    fn px(surface: &mut cairo::ImageSurface, x: i32, y: i32) -> [u8; 4] {
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().expect("surface readable");
        let off = (y as usize) * stride + (x as usize) * 4;
        // Cairo is little-endian ARGB32 on every platform this app ships to.
        [data[off + 2], data[off + 1], data[off], data[off + 3]]
    }

    fn rect(start: (f64, f64), end: (f64, f64)) -> DrawObject {
        DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start,
            end,
            width: 4.0,
            stroke_color: [1., 0., 0., 1.],
            fill_color: [1., 0., 0., 1.],
            stroke_style: StrokeStyle::Solid,
            // FILLED, so the object definitely writes inside its own box: a probe can
            // then tell "shape present" from "shape gone", which a stroke-only outline
            // would not allow at the point these tests sample.
            fill_mode: FillMode::FillAndStroke,
            clip: None,
        }
    }

    fn adjustments() -> (Adjustments, FilterPreset) {
        (Adjustments::default(), FilterPreset::default())
    }

    /// **THE DESTRUCTIVE DIRECTION: undoing an ordinary object edit must keep the base.**
    ///
    /// The bug: `UndoObjects` installed `base_before` unconditionally and every ordinary
    /// object edit carries none, so undo of a shape commit nulled the base. `rebake`
    /// then skipped the base blit and repainted only the surviving objects, replacing
    /// the photo with whatever remained.
    ///
    /// Asserted on the BASE, which is what was destroyed, and on a pixel far outside the
    /// objects, which is what the user sees vanish.
    #[test]
    fn unit_ordinary_object_undo_keeps_the_base_and_the_photo() {
        let mut stack = stack_with_photo(64, 64, (0.2, 0.6, 0.9));
        let (mut adj, mut preset) = adjustments();

        {
            let layer = stack.layers.get_mut(0).expect("layer");
            assert!(layer.ensure_base(), "the first object must capture a base");
            layer.objects = vec![rect((10., 10.), (30., 30.))];
            assert!(layer.rebake());
        }
        let photo_px = {
            let layer = stack.layers.get_mut(0).expect("layer");
            px(&mut layer.surface, 2, 2)
        };
        // An ordinary object edit captures the base live at PUSH time and carries it.
        let (before_second, base_before_second) = {
            let layer = stack.layers.get_mut(0).expect("layer");
            (
                layer.objects.clone(),
                layer.base.clone().expect("the live base is the one to carry"),
            )
        };
        {
            let layer = stack.layers.get_mut(0).expect("layer");
            layer.objects.push(rect((40., 40.), (58., 58.)));
            assert!(layer.rebake());
        }
        let after = {
            let layer = stack.layers.get_mut(0).expect("layer");
            layer.objects.clone()
        };

        let action = UndoAction::UndoObjects {
            layer_index: 0,
            before: before_second,
            after,
            base_change: BaseChange(Some(base_before_second)),
        };
        let Ok((reverse, _, _, _)) = apply_action_on_stack(action, &mut stack, &mut adj, &mut preset)
        else {
            panic!("the undo must apply");
        };

        let layer = stack.layers.get_mut(0).expect("layer");
        assert!(
            layer.base.is_some(),
            "ORDINARY OBJECT UNDO DROPPED THE BASE: `rebake` now skips the base blit, so \
             the photo is gone and only the objects survive"
        );
        let outside = px(&mut layer.surface, 2, 2);
        assert_eq!(
            outside, photo_px,
            "ORDINARY OBJECT UNDO ERASED THE PHOTO at (2,2): with the base dropped the \
             rebake repainted only objects. Expected the photo {photo_px:?}, got {outside:?}"
        );
        assert_eq!(
            layer.objects.len(),
            1,
            "the undo must still have removed exactly one object"
        );
        assert!(
            matches!(
                reverse,
                UndoAction::UndoObjects {
                    base_change: BaseChange(Some(_)),
                    ..
                }
            ),
            "the reverse of an ordinary object edit must carry a base too, otherwise redo \
             would run with none and `rebake` would erase the photo"
        );
    }

    /// **THE COUNTER-CASE: undoing a flatten must restore base AND objects, and redoing
    /// it must drop the base again.**
    ///
    /// Disjoint from the test above: that one fails if the base is dropped, this one
    /// fails if the base is not restored (or if redo fails to drop it). No single
    /// one-sided change satisfies both.
    #[test]
    fn unit_flatten_undo_restores_base_and_objects_and_redo_drops_it_again() {
        let mut stack = stack_with_photo(64, 64, (0.9, 0.3, 0.2));
        let (mut adj, mut preset) = adjustments();

        let objects_before = {
            let layer = stack.layers.get_mut(0).expect("layer");
            assert!(layer.ensure_base());
            layer.objects = vec![rect((10., 10.), (30., 30.))];
            assert!(layer.rebake());
            layer.objects.clone()
        };
        let captured_base = {
            let layer = stack.layers.get_mut(0).expect("layer");
            layer.base.clone().expect("base captured")
        };
        let photo_px = {
            let layer = stack.layers.get_mut(0).expect("layer");
            px(&mut layer.surface, 2, 2)
        };

        {
            let layer = stack.layers.get_mut(0).expect("layer");
            assert_eq!(layer.flatten_objects(), 1);
            assert!(layer.base.is_none(), "flatten must release the base");
        }

        let action = UndoAction::UndoObjects {
            layer_index: 0,
            before: objects_before,
            after: Vec::new(),
            base_change: BaseChange(Some(captured_base)),
        };
        let Ok((reverse, _, _, _)) = apply_action_on_stack(action, &mut stack, &mut adj, &mut preset)
        else {
            panic!("the undo must apply");
        };

        {
            let layer = stack.layers.get_mut(0).expect("layer");
            assert_eq!(
                layer.objects.len(),
                1,
                "undoing a flatten must RESTORE the re-editable object list"
            );
            assert!(
                layer.base.is_some(),
                "undoing a flatten must RESTORE the base it was baked against"
            );
            let restored = px(&mut layer.surface, 2, 2);
            assert_eq!(
                restored, photo_px,
                "the photo must come back outside the object: expected {photo_px:?}, got \
                 {restored:?}"
            );
        }

        // Redo has to DROP the base again. Keeping it would leave a base describing
        // PRE-raster-edit pixels; `ensure_base` would then early-return and the next
        // rebake would replay those stale pixels over the user's redaction.
        // The live base at the moment the undo ran was `None` (the flatten had released
        // it), so the entry the reverse derives must install `None` in turn.
        assert!(
            matches!(
                reverse,
                UndoAction::UndoObjects {
                    base_change: BaseChange(None),
                    ..
                }
            ),
            "the reverse of a flatten-undo must install NO base again, otherwise redo \
             resurrects a stale base and erases the raster edit"
        );

        let Ok((_, _, _, _)) = apply_action_on_stack(reverse, &mut stack, &mut adj, &mut preset)
        else {
            panic!("the redo must apply");
        };
        let layer = stack.layers.get_mut(0).expect("layer");
        assert!(
            layer.base.is_none(),
            "redoing the flatten must drop the base again, got a live base"
        );
        assert!(
            layer.objects.is_empty(),
            "redoing the flatten must leave no objects, got {}",
            layer.objects.len()
        );
    }

    /// An entry whose captured base was ABSENT (`BaseChange(None)`) must install exactly
    /// that, and must not lose the pixels either.
    ///
    /// A layer that never captured a base must not gain one from an ordinary object
    /// undo, and must not lose its pixels either: with no base and no objects
    /// `rebake` early-returns, which is what keeps the image intact on the one-object
    /// path the tester measured.
    #[test]
    fn unit_entry_carrying_no_base_never_conjures_one() {
        let mut stack = stack_with_photo(32, 32, (0.1, 0.4, 0.7));
        let (mut adj, mut preset) = adjustments();
        let photo_px = {
            let layer = stack.layers.get_mut(0).expect("layer");
            px(&mut layer.surface, 1, 1)
        };

        let action = UndoAction::UndoObjects {
            layer_index: 0,
            before: Vec::new(),
            after: vec![rect((5., 5.), (20., 20.))],
            base_change: BaseChange(None),
        };
        let Ok((_, _, _, _)) = apply_action_on_stack(action, &mut stack, &mut adj, &mut preset)
        else {
            panic!("the undo must apply");
        };

        let layer = stack.layers.get_mut(0).expect("layer");
        assert!(
            layer.base.is_none(),
            "the entry carried no base, so none may appear after it ran"
        );
        assert_eq!(
            px(&mut layer.surface, 1, 1),
            photo_px,
            "removing the last object with no base must not clear the surface"
        );
    }

    /// **THE REDO-DIRECTION REGRESSION: redoing an object entry across a flatten must
    /// keep the pixels it was baked against.**
    ///
    /// Repro, exactly as reported: rect, redact, rect, undo ×3, redo ×3.
    ///
    /// The bug was in the REDO direction only. `rebake` is CLEAR-then-rebuild, so an
    /// entry that installs objects while `layer.base` is `None` has nothing to rebuild
    /// FROM: the clear wins and the photo is gone, leaving only the repainted object.
    /// Before this fix the redo of the second object ran with `base == None` because the
    /// entry inherited whatever the previous entry left behind instead of carrying the
    /// base it had been baked against.
    ///
    /// The entry order and payloads mirror what the widget pushes:
    ///   E1 `UndoObjects` (base = BARE PHOTO, captured before the object was added)
    ///   F  `UndoObjects` from the flatten (base = the one the objects were baked on)
    ///   P  `Pixels`      (the redaction)
    ///   E2 `UndoObjects` (base = POST-REDACTION pixels)
    ///
    /// Four assertions, deliberately not one: a pixel outside every object (the photo),
    /// a pixel of the FIRST object (proving the base blit happened, not just the object
    /// paint), a pixel of the redaction (proving redo of `P` still lands), and a pixel of
    /// the REDONE object (proving the entry was not merely refused).
    #[test]
    fn unit_redo_after_undoing_a_flatten_keeps_photo_redaction_and_object() {
        let mut stack_slot = Some(stack_with_photo(64, 64, (0.2, 0.6, 0.9)));
        let (mut adj, mut preset) = adjustments();
        let mut history = UndoHistory::default();

        // (60,60) is outside every object and outside the redaction.
        let photo = {
            let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
            px(&mut layer.surface, 60, 60)
        };

        // --- E1: an ordinary object commit. `ensure_base` runs BEFORE the object is
        // added, so the captured base describes the bare photo.
        let base_after_first = {
            let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
            assert!(layer.ensure_base(), "the first object must capture a base");
            layer.objects = vec![rect((8., 8.), (20., 20.))];
            assert!(layer.rebake());
            layer.base.clone()
        };
        history.push_action(
            UndoAction::UndoObjects {
                layer_index: 0,
                before: Vec::new(),
                after: vec![rect((8., 8.), (20., 20.))],
                base_change: BaseChange(base_after_first),
            },
            None,
        );

        // --- F: the flatten a raster tool performs, pushed exactly the way
        // `flatten_for_raster_edit` pushes it: carrying the base the objects were baked
        // against, so undoing it can put the re-editable state back.
        let (objects_before_flatten, base_before_flatten) = {
            let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
            let captured = (layer.objects.clone(), layer.base.clone());
            assert_eq!(layer.flatten_objects(), 1);
            assert!(layer.base.is_none(), "the flatten must release the base");
            captured
        };
        history.push_action(
            UndoAction::UndoObjects {
                layer_index: 0,
                before: objects_before_flatten,
                after: Vec::new(),
                base_change: BaseChange(base_before_flatten),
            },
            None,
        );

        // --- P: the raster edit itself, painted straight into the pixels.
        let redacted_px = {
            let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
            {
                let cr = cairo::Context::new(&layer.surface).expect("context");
                cr.set_source_rgb(0., 0., 0.);
                cr.rectangle(30., 30., 20., 20.);
                let _ = cr.fill();
            }
            layer.surface.flush();
            let inside = px(&mut layer.surface, 40, 40);
            let captured = UndoPixels::capture_full(&mut layer.surface).expect("captured");
            history.push_action(
                UndoAction::Pixels {
                    layer_index: 0,
                    pixels: captured,
                },
                None,
            );
            inside
        };

        // --- E2: a second object, over the redaction. `ensure_base` captures the
        // POST-redaction pixels, which is what makes this entry's undo restore them.
        let base_after_second = {
            let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
            assert!(
                layer.ensure_base(),
                "the object after a flatten must re-capture a base"
            );
            layer.objects = vec![rect((2., 2.), (6., 6.))];
            assert!(layer.rebake());
            layer.base.clone()
        };
        history.push_action(
            UndoAction::UndoObjects {
                layer_index: 0,
                before: Vec::new(),
                after: vec![rect((2., 2.), (6., 6.))],
                base_change: BaseChange(base_after_second),
            },
            None,
        );

        let (first_px, second_px) = {
            let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
            (px(&mut layer.surface, 14, 14), px(&mut layer.surface, 4, 4))
        };

        for step in 1..=3 {
            let outcome = history.undo_layers(&mut stack_slot, &mut adj, &mut preset);
            assert!(
                matches!(outcome, LayerUndoOutcome::Applied { .. }),
                "undo {step} must apply, not fail"
            );
        }
        {
            let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
            assert_eq!(
                layer.objects.len(),
                1,
                "after undoing E2, P and F the first object must be re-editable again"
            );
        }

        for step in 1..=3 {
            let outcome = history.redo_layers(&mut stack_slot, &mut adj, &mut preset);
            assert!(
                matches!(outcome, LayerUndoOutcome::Applied { .. }),
                "redo {step} must apply, not fail"
            );
        }

        let layer = stack_slot.as_mut().expect("stack").layers.get_mut(0).expect("layer");
        assert_eq!(
            layer.objects.len(),
            1,
            "the third redo must have installed the second object again"
        );
        assert_eq!(
            px(&mut layer.surface, 60, 60),
            photo,
            "REDO ERASED THE PHOTO at (60,60): the entry installed objects while no base \
             was live, so `rebake`'s clear had nothing to rebuild from"
        );
        assert_eq!(
            px(&mut layer.surface, 14, 14),
            first_px,
            "the first object lives only in the base after the flatten; a wrong base \
             loses it"
        );
        assert_eq!(
            px(&mut layer.surface, 40, 40),
            redacted_px,
            "redoing the raster edit must put the redaction back"
        );
        assert_eq!(
            px(&mut layer.surface, 4, 4),
            second_px,
            "the redone object must actually be PAINTED, not just installed"
        );
    }

    /// **Shared `Rc` bases charge once across the undo stack; distinct bases charge per
    /// allocation and are trimmed against `MAX_UNDO_BYTES`.**
    #[test]
    fn unit_undo_stack_bytes_dedups_shared_base_and_trims_distinct_bases() {
        let make_base = |w: i32, h: i32| {
            std::rc::Rc::new(
                cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).expect("base surface"),
            )
        };

        // 1. 40 entries sharing ONE 64×64 Rc base must charge 64*64*4 = 16_384 bytes ONCE.
        let shared_base = make_base(64, 64);
        let expected_base_bytes = 64u64 * 64 * 4;
        let mut shared_hist = UndoHistory::default();
        shared_hist.reset();
        for i in 0..40 {
            let obj = rect((i as f64, 0.0), (i as f64 + 10.0, 10.0));
            shared_hist.push_action(
                UndoAction::UndoObjects {
                    layer_index: 0,
                    before: Vec::new(),
                    after: vec![obj],
                    base_change: BaseChange(Some(std::rc::Rc::clone(&shared_base))),
                },
                None,
            );
        }
        assert_eq!(shared_hist.undo_stack.len(), 40);
        let obj_only: u64 = shared_hist
            .undo_stack
            .iter()
            .map(|e| e.action.byte_len())
            .sum();
        assert_eq!(
            shared_hist.undo_stack_bytes(),
            obj_only + expected_base_bytes,
            "shared Rc base must be charged exactly once across 40 entries"
        );

        // 2. 40 entries with 40 DISTINCT 64×64 bases must charge 40× the base size.
        let mut distinct_hist = UndoHistory::default();
        distinct_hist.reset();
        for i in 0..40 {
            let obj = rect((i as f64, 0.0), (i as f64 + 10.0, 10.0));
            distinct_hist.push_action(
                UndoAction::UndoObjects {
                    layer_index: 0,
                    before: Vec::new(),
                    after: vec![obj],
                    base_change: BaseChange(Some(make_base(64, 64))),
                },
                None,
            );
        }
        let distinct_obj_only: u64 = distinct_hist
            .undo_stack
            .iter()
            .map(|e| e.action.byte_len())
            .sum();
        assert_eq!(
            distinct_hist.undo_stack_bytes(),
            distinct_obj_only + 40 * expected_base_bytes,
            "distinct Rc bases must each be charged"
        );

        // 3. Budget trim: 16000×2500 ARGB32 = 160_000_000 bytes (~152.6 MiB).
        //    6 shared entries stay (160 MB <= 512 MiB); 4 distinct entries exceed
        //    512 MiB (640 MB) so the oldest entry is evicted down to 3 entries.
        let big_shared = make_base(16_000, 2_500);
        let mut big_shared_hist = UndoHistory::default();
        big_shared_hist.reset();
        for _ in 0..6 {
            big_shared_hist.push_action(
                UndoAction::UndoObjects {
                    layer_index: 0,
                    before: Vec::new(),
                    after: vec![rect((0., 0.), (4., 4.))],
                    base_change: BaseChange(Some(std::rc::Rc::clone(&big_shared))),
                },
                None,
            );
        }
        assert_eq!(
            big_shared_hist.undo_stack.len(),
            6,
            "shared 160 MB base across 6 entries must not be evicted"
        );

        let mut big_distinct_hist = UndoHistory::default();
        big_distinct_hist.reset();
        for _ in 0..4 {
            big_distinct_hist.push_action(
                UndoAction::UndoObjects {
                    layer_index: 0,
                    before: Vec::new(),
                    after: vec![rect((0., 0.), (4., 4.))],
                    base_change: BaseChange(Some(make_base(16_000, 2_500))),
                },
                None,
            );
        }
        assert_eq!(
            big_distinct_hist.undo_stack.len(),
            3,
            "4 distinct 160 MB bases (640 MB > 512 MiB) must trim oldest to 3 entries"
        );
        assert!(
            big_distinct_hist.undo_stack_bytes() <= MAX_UNDO_BYTES as u64,
            "trimmed stack bytes ({}) must fit inside MAX_UNDO_BYTES ({MAX_UNDO_BYTES})",
            big_distinct_hist.undo_stack_bytes()
        );
    }

    /// **Lightweight `UndoLayerProps` round-trips all metadata fields with zero surface
    /// clones across multiple undo/redo cycles.**
    #[test]
    fn unit_undo_layer_props_roundtrip_and_zero_surface_bytes() {
        use crate::widgets::draw::layers::{BlendMode, LayerMeta};

        let mut stack = stack_with_photo(32, 32, (0.2, 0.4, 0.6));
        stack.add_empty_layer(Some("Overlay".into())).expect("layer 1");
        let before = stack.layers[1].meta();
        let after = LayerMeta {
            name: "Renamed".into(),
            visible: false,
            locked: true,
            opacity: 0.42,
            blend_mode: BlendMode::Multiply,
        };
        stack.layers[1].apply_meta(&after);

        let action = UndoAction::UndoLayerProps {
            layer_index: 1,
            before: before.clone(),
            after: after.clone(),
        };
        assert!(
            action.byte_len() < 1024,
            "UndoLayerProps must never clone surfaces (got {} bytes)",
            action.byte_len()
        );

        let mut history = UndoHistory::default();
        history.reset();
        history.push_action(action, None);

        let mut slot = Some(stack);
        let mut adj = Adjustments::default();
        let mut preset = FilterPreset::default();

        for cycle in 0..2 {
            let undo_out = history.undo_layers(&mut slot, &mut adj, &mut preset);
            assert!(
                matches!(
                    undo_out,
                    LayerUndoOutcome::Applied {
                        dimensions_changed: false,
                        layers_changed: true,
                        ..
                    }
                ),
                "cycle {cycle} undo must apply with layers_changed=true"
            );
            assert_eq!(
                slot.as_ref().unwrap().layers[1].meta(),
                before,
                "cycle {cycle} undo must restore original LayerMeta"
            );

            let redo_out = history.redo_layers(&mut slot, &mut adj, &mut preset);
            assert!(
                matches!(
                    redo_out,
                    LayerUndoOutcome::Applied {
                        dimensions_changed: false,
                        layers_changed: true,
                        ..
                    }
                ),
                "cycle {cycle} redo must apply with layers_changed=true"
            );
            assert_eq!(
                slot.as_ref().unwrap().layers[1].meta(),
                after,
                "cycle {cycle} redo must restore updated LayerMeta"
            );
        }

        // `discard_last` restores previous revision cleanly.
        let rev_before = history.current_revision;
        history.push_action(
            UndoAction::UndoLayerProps {
                layer_index: 1,
                before: after.clone(),
                after: before,
            },
            None,
        );
        assert_ne!(history.current_revision, rev_before);
        history.discard_last();
        assert_eq!(history.current_revision, rev_before);
    }

    /// **Entries moved onto `redo_stack` remain counted by `total_history_bytes()`, and
    /// `Rc` bases shared across undo + redo are deduplicated in one pass.**
    #[test]
    fn unit_total_history_bytes_counts_redo_and_dedups_shared_bases() {
        let mut stack_slot = Some(stack_with_photo(64, 64, (0.2, 0.4, 0.6)));
        let base_bytes = 64u64 * 64 * 4;
        let shared_base = std::rc::Rc::clone(
            stack_slot.as_mut().unwrap().layers[0]
                .ensure_base()
                .then(|| stack_slot.as_ref().unwrap().layers[0].base.as_ref().unwrap())
                .expect("shared base"),
        );
        let distinct_base = std::rc::Rc::new(
            cairo::ImageSurface::create(cairo::Format::ARgb32, 64, 64).expect("distinct base"),
        );

        let mut history = UndoHistory::default();
        history.reset();
        for i in 0..2 {
            let obj = rect((i as f64, 0.0), (i as f64 + 8.0, 8.0));
            history.push_action(
                UndoAction::UndoObjects {
                    layer_index: 0,
                    before: Vec::new(),
                    after: vec![obj],
                    base_change: BaseChange(Some(std::rc::Rc::clone(&shared_base))),
                },
                None,
            );
        }

        let initial_total = history.total_history_bytes();
        assert_eq!(initial_total, history.undo_stack_bytes());

        let mut adj = Adjustments::default();
        let mut preset = FilterPreset::Original;
        // Phase A: Undo puts `shared_base` onto `redo_stack` while `undo_stack[0]` also
        // holds `shared_base`. The shared Rc must count ONCE across both stacks.
        assert!(matches!(
            history.undo_layers(&mut stack_slot, &mut adj, &mut preset),
            LayerUndoOutcome::Applied { .. }
        ));
        assert_eq!(
            history.total_history_bytes(),
            initial_total,
            "shared base split across undo and redo must still count once"
        );

        // Phase B: Undo when the live layer carries a distinct Rc base swaps that
        // distinct base onto `redo_stack`, so `total_history_bytes()` exceeds
        // `undo_stack_bytes()` by that distinct 64x64 surface.
        assert!(matches!(
            history.redo_layers(&mut stack_slot, &mut adj, &mut preset),
            LayerUndoOutcome::Applied { .. }
        ));
        stack_slot.as_mut().unwrap().layers[0].base = Some(distinct_base);
        assert!(matches!(
            history.undo_layers(&mut stack_slot, &mut adj, &mut preset),
            LayerUndoOutcome::Applied { .. }
        ));
        assert!(
            history.total_history_bytes() >= history.undo_stack_bytes() + base_bytes,
            "total_history_bytes ({}) must count distinct redo base ({} + {})",
            history.total_history_bytes(),
            history.undo_stack_bytes(),
            base_bytes,
        );
    }
}
