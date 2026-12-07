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

//! A minimal painting canvas for the image editor.
//!
//! The canvas owns a Cairo image surface at the original image resolution.
//! Pointer input is translated into image coordinates, so strokes stay sharp
//! regardless of the zoom level used for displaying the image.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::LazyLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::pango;

use crate::deps::*;

/// Tools available in the drawing canvas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DrawTool {
    #[default]
    Pencil,
    Brush,
    Eraser,
    Highlight,
    Line,
    Arrow,
    Rectangle,
    RoundedRectangle,
    Ellipse,
    Text,
    Bucket,
    Picker,
    Select,
    Move,
}

struct FloatingSelection {
    surface: cairo::ImageSurface,
    start_pos: (f64, f64),
    current_pos: (f64, f64),
    width: f64,
    height: f64,
    src_undo: UndoSnapshot,
    orig_selection: Option<(f64, f64, f64, f64)>,
}

const STROKE_TILE_SIZE: i32 = 256;

struct StrokeTileOverlay {
    tiles: HashMap<(i32, i32), cairo::ImageSurface>,
    dirty_rect: Option<(i32, i32, i32, i32)>,
}

#[derive(Clone, PartialEq, Eq)]
struct TextLayoutKey {
    text_version: u64,
    is_placeholder: bool,
    family: String,
    font_size_bits: u64,
    bold: bool,
    italic: bool,
    wrap: bool,
    wrap_width_bits: u64,
}

struct CachedTextLayout {
    key: TextLayoutKey,
    layout: pango::Layout,
    rel_bounds: (f64, f64, f64, f64),
}

#[derive(Clone, Debug)]
struct ActiveText {
    x: f64,
    y: f64,
    text: String,
    family: String,
    font_size: f64,
    bold: bool,
    italic: bool,
    wrap: bool,
}

impl DrawTool {
    /// Tools that are dragged out into a shape instead of a freehand stroke.
    pub fn is_shape(self) -> bool {
        matches!(
            self,
            DrawTool::Line
                | DrawTool::Arrow
                | DrawTool::Rectangle
                | DrawTool::RoundedRectangle
                | DrawTool::Ellipse
                | DrawTool::Select
        )
    }
}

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

/// Upper bounds for the undo history.
const MAX_UNDO_STEPS: usize = 24;
const MAX_UNDO_BYTES: usize = 512 * 1024 * 1024;

/// Largest side cairo can back with an image surface. Anything bigger has to be
/// rejected before allocating, not after.
const MAX_CANVAS_SIDE: i32 = 32_767;

/// Largest side eligible for GPU texture caching in `snapshot()`. Canvases
/// above this keep the Cairo fallback to stay within common GPU texture limits.
const MAX_GPU_TEXTURE_SIDE: i32 = 8_192;

/// Why these dimensions cannot back a drawing canvas, if they cannot.
fn canvas_size_error(width: i32, height: i32) -> Option<String> {
    (width <= 0 || height <= 0 || width > MAX_CANVAS_SIDE || height > MAX_CANVAS_SIDE).then(|| {
        format!(
            "Image dimensions {width}x{height} are outside the {MAX_CANVAS_SIDE} px \
             per-side limit of the drawing canvas."
        )
    })
}

/// A full copy of the canvas is the safe fallback, but it costs one memcpy of
/// the whole image per stroke — 48 MB at 12 MP — which is what made drawing
/// feel laggy. When the touched region is known, only that rectangle is kept:
/// shapes, clipping and the filters know their bounds up front, and the
/// freehand tools record every segment they paint as the stroke goes on.
#[derive(Clone, Copy)]
enum Dirty {
    /// Whole surface.
    All,
    /// Image coordinates as `(x0, y0, x1, y1)`, already clamped and ordered.
    Rect(f64, f64, f64, f64),
}

impl Dirty {
    /// Region covering a freehand segment, including the stroke's half width
    /// and a pixel of antialiasing.
    fn for_stroke(tool: DrawTool, line_width: f64, from: (f64, f64), to: (f64, f64)) -> Self {
        let margin = stroke_line_width(tool, line_width) / 2. + 2.;
        Dirty::Rect(
            from.0.min(to.0) - margin,
            from.1.min(to.1) - margin,
            from.0.max(to.0) + margin,
            from.1.max(to.1) + margin,
        )
    }
}

/// The pixels captured for one undo step.
enum UndoPixels {
    /// Whole surface, or one contiguous rectangle of it.
    Snapshot(UndoSnapshot),
    /// Pieces of the surface that were painted over during a single drag.
    Segments(Vec<UndoSnapshot>),
    /// Source and destination rectangles for a Move tool operation.
    MovePair {
        src: UndoSnapshot,
        dst: UndoSnapshot,
    },
    /// Full-surface snapshot with dimensions, used for crop.
    Full {
        width: i32,
        height: i32,
        data: Vec<u8>,
    },
    /// Zero-byte lossless horizontal flip.
    FlipH,
    /// Zero-byte lossless vertical flip.
    FlipV,
    /// Zero-byte lossless 90-degree rotation.
    Rotate90 { clockwise: bool },
}

/// A rectangular piece of a surface, kept as a flat buffer of `width * 4`
/// bytes per row.
#[derive(Clone)]
struct UndoSnapshot {
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
    /// `None` means the region held fully transparent pixels, so restoring it
    /// is a clear instead of a copy.
    data: Option<Vec<u8>>,
}

impl UndoSnapshot {
    /// Capture the rectangle `dirty` covers, in image pixels.
    fn capture(surface: &mut cairo::ImageSurface, dirty: Dirty) -> Self {
        surface.flush();
        let surface_width = surface.width().max(0) as usize;
        let surface_height = surface.height().max(0) as usize;
        let surface_stride = surface.stride().max(0) as usize;

        let (x0, y0, x1, y1) = match dirty {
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
        };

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
    fn rect(&self) -> (f64, f64, f64, f64) {
        (
            self.x0 as f64,
            self.y0 as f64,
            (self.x0 + self.width) as f64,
            (self.y0 + self.height) as f64,
        )
    }
}

impl UndoPixels {
    /// Capture an entire surface into `UndoPixels::Full`.
    fn capture_full(surface: &mut cairo::ImageSurface) -> Option<Self> {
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
    ///
    /// Returns `false` when a piece does not fit the surface it is being
    /// restored into, so the caller can leave the canvas untouched instead of
    /// panicking on an out-of-bounds copy.
    fn restore_into(&self, surface: &mut cairo::ImageSurface) -> bool {
        match self {
            UndoPixels::Snapshot(snapshot) => restore_snapshot(surface, snapshot),
            UndoPixels::Segments(segments) => {
                // Back to front: a later segment was captured after the
                // earlier ones were painted, so it has to be laid down first
                // for overlapping pieces to end up in their original state.
                segments
                    .iter()
                    .rev()
                    .all(|snapshot| restore_snapshot(surface, snapshot))
            }
            UndoPixels::MovePair { src, dst } => {
                // Restore `dst` first, then `src`, so overlapping regions return
                // to `src`'s original pixels.
                restore_snapshot(surface, dst) && restore_snapshot(surface, src)
            }
            UndoPixels::FlipH => flip_surface_horizontal(surface),
            UndoPixels::FlipV => flip_surface_vertical(surface),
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

    /// Capture what `surface` holds right now over the same pixels this step
    /// covers, so the step can be reversed.
    fn capture_current(&self, surface: &mut cairo::ImageSurface) -> Option<Self> {
        let capture = |surface: &mut cairo::ImageSurface, snapshot: &UndoSnapshot| {
            let (x0, y0, x1, y1) = snapshot.rect();
            UndoSnapshot::capture(surface, Dirty::Rect(x0, y0, x1, y1))
        };

        match self {
            UndoPixels::Snapshot(snapshot) => Some(UndoPixels::Snapshot(capture(surface, snapshot))),
            UndoPixels::Segments(segments) => Some(UndoPixels::Segments(
                segments
                    .iter()
                    .map(|snapshot| capture(surface, snapshot))
                    .collect(),
            )),
            UndoPixels::MovePair { src, dst } => {
                // Capture dst then src from the pre-restore surface so redo restores cleanly even when overlapping.
                let cur_dst = capture(surface, dst);
                let cur_src = capture(surface, src);
                Some(UndoPixels::MovePair {
                    src: cur_src,
                    dst: cur_dst,
                })
            }
            UndoPixels::Full { .. } => UndoPixels::capture_full(surface),
            UndoPixels::FlipH => Some(UndoPixels::FlipH),
            UndoPixels::FlipV => Some(UndoPixels::FlipV),
            UndoPixels::Rotate90 { clockwise } => Some(UndoPixels::Rotate90 {
                clockwise: !*clockwise,
            }),
        }
    }

    fn byte_len(&self) -> u64 {
        let captured = |snapshot: &UndoSnapshot| {
            snapshot.data.as_ref().map_or(0, |data| data.len() as u64)
        };

        match self {
            UndoPixels::Snapshot(snapshot) => captured(snapshot),
            UndoPixels::Segments(segments) => segments.iter().map(captured).sum(),
            UndoPixels::MovePair { src, dst } => captured(src) + captured(dst),
            UndoPixels::Full { data, .. } => data.len() as u64,
            UndoPixels::FlipH | UndoPixels::FlipV | UndoPixels::Rotate90 { .. } => 0,
        }
    }
}

fn restore_snapshot(surface: &mut cairo::ImageSurface, snapshot: &UndoSnapshot) -> bool {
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

struct UndoEntry {
    pixels: UndoPixels,
    prev_revision: u64,
    next_revision: u64,
    selection_before: Option<(f64, f64, f64, f64)>,
    selection_after: Option<(f64, f64, f64, f64)>,
    sync_selection: bool,
}

enum UndoOutcome {
    Empty,
    Failed,
    Applied {
        dimensions_changed: bool,
        new_selection: Option<Option<(f64, f64, f64, f64)>>,
    },
}

#[derive(Default)]
struct UndoHistory {
    undo_stack: Vec<UndoEntry>,
    redo_stack: Vec<UndoEntry>,
    revision_seq: u64,
    current_revision: u64,
    saved_revision: Option<u64>,
}

impl UndoHistory {
    fn reset(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.revision_seq = 0;
        self.current_revision = 0;
        self.saved_revision = Some(0);
    }

    fn mark_saved(&mut self) {
        self.saved_revision = Some(self.current_revision);
    }

    fn is_changed(&self) -> bool {
        self.saved_revision != Some(self.current_revision)
    }

    #[allow(clippy::type_complexity)]
    fn push(
        &mut self,
        pixels: UndoPixels,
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
            pixels,
            prev_revision,
            next_revision,
            selection_before,
            selection_after,
            sync_selection,
        });

        while self.undo_stack.len() > 1
            && (self.undo_stack.len() > MAX_UNDO_STEPS
                || self
                    .undo_stack
                    .iter()
                    .map(|entry| entry.pixels.byte_len())
                    .sum::<u64>()
                    > MAX_UNDO_BYTES as u64)
        {
            self.undo_stack.remove(0);
        }

        self.redo_stack.clear();
    }

    fn discard_last(&mut self) {
        if let Some(popped) = self.undo_stack.pop() {
            self.current_revision = popped.prev_revision;
        }
    }

    fn undo(&mut self, surface_slot: &mut Option<cairo::ImageSurface>) -> UndoOutcome {
        let Some(entry) = self.undo_stack.pop() else {
            return UndoOutcome::Empty;
        };
        let Some(surface) = surface_slot.as_mut() else {
            self.undo_stack.push(entry);
            return UndoOutcome::Failed;
        };
        let Some(current) = entry.pixels.capture_current(surface) else {
            self.undo_stack.push(entry);
            return UndoOutcome::Failed;
        };
        let (restored, dimensions_changed) = entry.pixels.restore_into_slot(surface_slot);
        if !restored {
            self.undo_stack.push(entry);
            return UndoOutcome::Failed;
        }

        self.current_revision = entry.prev_revision;
        self.redo_stack.push(UndoEntry {
            pixels: current,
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

    fn redo(&mut self, surface_slot: &mut Option<cairo::ImageSurface>) -> UndoOutcome {
        let Some(entry) = self.redo_stack.pop() else {
            return UndoOutcome::Empty;
        };
        let Some(surface) = surface_slot.as_mut() else {
            self.redo_stack.push(entry);
            return UndoOutcome::Failed;
        };
        let Some(current) = entry.pixels.capture_current(surface) else {
            self.redo_stack.push(entry);
            return UndoOutcome::Failed;
        };
        let (restored, dimensions_changed) = entry.pixels.restore_into_slot(surface_slot);
        if !restored {
            self.redo_stack.push(entry);
            return UndoOutcome::Failed;
        }

        self.current_revision = entry.next_revision;
        self.undo_stack.push(UndoEntry {
            pixels: current,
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
}

#[derive(Clone, Copy)]
struct Preview {
    tool: DrawTool,
    start_widget: (f64, f64),
    start_image: (f64, f64),
    current_image: (f64, f64),
}

#[derive(Clone, Copy)]
struct Stroke {
    tool: DrawTool,
    start_widget: (f64, f64),
    last_image: (f64, f64),
    moved: bool,
}

mod imp {
    use super::*;

    pub struct LpDrawCanvas {
        pub(super) surface: RefCell<Option<cairo::ImageSurface>>,
        pub(super) cached_texture: RefCell<Option<gdk::MemoryTexture>>,
        pub(super) texture_dirty: Cell<bool>,
        pub(super) surface_generation: Cell<u64>,
        pub(super) history: RefCell<UndoHistory>,
        pub(super) preview: RefCell<Option<Preview>>,
        pub(super) stroke: RefCell<Option<Stroke>>,
        pub(super) stroke_tiles: RefCell<Option<StrokeTileOverlay>>,
        pub(super) stroke_overlay_alpha: Cell<f64>,
        pub(super) stroke_overlay_grouped: Cell<bool>,
        pub(super) tool: Cell<DrawTool>,
        pub(super) color: RefCell<gdk::RGBA>,
        pub(super) line_width: Cell<f64>,
        pub(super) fill_shape: Cell<bool>,
        pub(super) changed: Cell<bool>,
        /// Active selection in image coordinates: `(x0, y0, x1, y1)`.
        pub(super) selection: RefCell<Option<(f64, f64, f64, f64)>>,
        /// Set when a drag committed an edit, so the click that GTK delivers
        /// right after the drag ends does not repeat it.
        pub(super) suppress_click: Cell<bool>,
        /// Pixels touched by the freehand stroke in progress, captured one
        /// segment at a time. They become a single undo step on drag end.
        pub(super) stroke_undo: RefCell<Vec<UndoSnapshot>>,
        /// Deferred Move lift `(x0, y0, w, h)` waiting for actual pointer motion.
        pub(super) pending_move: Cell<Option<(f64, f64, i32, i32)>>,
        /// Floating selection lifted from the canvas for moving.
        pub(super) floating_selection: RefCell<Option<FloatingSelection>>,
        /// Live on-canvas active text edit state.
        pub(super) active_text: RefCell<Option<ActiveText>>,
        pub(super) text_version: Cell<u64>,
        pub(super) cached_text_layout: RefCell<Option<CachedTextLayout>>,
        /// Starting `(x, y)` in image coords while dragging the active text box.
        pub(super) text_drag_start: Cell<Option<(f64, f64)>>,
        /// Default text styling `(family, font_size, bold, italic, wrap)`.
        pub(super) text_style_defaults: RefCell<(String, f64, bool, bool, bool)>,
        /// Zoom multiplier (1.0 = best fit, up to 50.0).
        pub(super) zoom: Cell<f64>,
        /// Pan offset in display pixels.
        pub(super) pan: Cell<(f64, f64)>,
        /// Pan drag initial offset for `Move` tool pan.
        pub(super) pan_drag_start: Cell<(f64, f64)>,
        pub(super) is_panning: Cell<bool>,
        /// Pan drag initial offset for middle mouse button pan.
        pub(super) middle_pan_drag_start: Cell<(f64, f64)>,
        pub(super) is_middle_panning: Cell<bool>,
        /// Last known cursor position in widget coordinates.
        pub(super) pointer_pos: Cell<Option<(f64, f64)>>,
    }

    impl Default for LpDrawCanvas {
        fn default() -> Self {
            Self {
                surface: RefCell::new(None),
                cached_texture: RefCell::new(None),
                texture_dirty: Cell::new(true),
                surface_generation: Cell::new(0),
                history: RefCell::new(UndoHistory::default()),
                preview: RefCell::new(None),
                stroke: RefCell::new(None),
                stroke_tiles: RefCell::new(None),
                stroke_overlay_alpha: Cell::new(1.0),
                stroke_overlay_grouped: Cell::new(false),
                tool: Cell::new(DrawTool::default()),
                color: RefCell::new(gdk::RGBA::new(1., 0., 0., 1.)),
                line_width: Cell::new(4.),
                fill_shape: Cell::new(false),
                changed: Cell::new(false),
                selection: RefCell::new(None),
                suppress_click: Cell::new(false),
                stroke_undo: RefCell::new(Vec::new()),
                pending_move: Cell::new(None),
                floating_selection: RefCell::new(None),
                active_text: RefCell::new(None),
                text_version: Cell::new(0),
                cached_text_layout: RefCell::new(None),
                text_drag_start: Cell::new(None),
                text_style_defaults: RefCell::new(("Sans".to_string(), 24.0, false, false, true)),
                zoom: Cell::new(1.0),
                pan: Cell::new((0.0, 0.0)),
                pan_drag_start: Cell::new((0.0, 0.0)),
                is_panning: Cell::new(false),
                middle_pan_drag_start: Cell::new((0.0, 0.0)),
                is_middle_panning: Cell::new(false),
                pointer_pos: Cell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LpDrawCanvas {
        const NAME: &'static str = "LpDrawCanvas";
        type Type = super::LpDrawCanvas;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lpdrawcanvas");
        }
    }

    impl ObjectImpl for LpDrawCanvas {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            obj.set_focusable(true);

            let click = gtk::GestureClick::new();
            click.set_button(gdk::BUTTON_PRIMARY);
            // A new press starts a new sequence, so a suppression flag left
            // over from a drag that never produced a trailing click cannot
            // swallow this one.
            click.connect_pressed(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _, _, _| canvas.imp().suppress_click.set(false)
            ));
            click.connect_released(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _n, x, y| canvas.imp().handle_click(x, y)
            ));
            obj.add_controller(click);

            let drag = gtk::GestureDrag::new();
            drag.set_button(gdk::BUTTON_PRIMARY);
            drag.connect_drag_begin(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, x, y| canvas.imp().handle_drag_begin(x, y)
            ));
            drag.connect_drag_update(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |gesture, dx, dy| {
                    let shift = gesture
                        .current_event_state()
                        .contains(gdk::ModifierType::SHIFT_MASK);
                    canvas.imp().handle_drag_update(dx, dy, shift);
                }
            ));
            drag.connect_drag_end(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |gesture, dx, dy| {
                    let shift = gesture
                        .current_event_state()
                        .contains(gdk::ModifierType::SHIFT_MASK);
                    canvas.imp().handle_drag_end(dx, dy, shift);
                }
            ));
            drag.connect_cancel(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _| canvas.imp().cancel_primary_drag()
            ));
            obj.add_controller(drag);

            let middle_drag = gtk::GestureDrag::new();
            middle_drag.set_button(gdk::BUTTON_MIDDLE);
            middle_drag.connect_drag_begin(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _, _| {
                    let imp = canvas.imp();
                    imp.middle_pan_drag_start.set(imp.pan.get());
                    imp.is_middle_panning.set(true);
                }
            ));
            middle_drag.connect_drag_update(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, dx, dy| {
                    let imp = canvas.imp();
                    if !imp.is_middle_panning.get() {
                        return;
                    }
                    let start = imp.middle_pan_drag_start.get();
                    let new_pan = imp.clamp_pan((start.0 + dx, start.1 + dy), imp.zoom.get());
                    imp.pan.set(new_pan);
                    canvas.queue_draw();
                }
            ));
            middle_drag.connect_drag_end(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _, _| canvas.imp().is_middle_panning.set(false)
            ));
            middle_drag.connect_cancel(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _| canvas.imp().is_middle_panning.set(false)
            ));
            obj.add_controller(middle_drag);

            let motion = gtk::EventControllerMotion::new();
            motion.connect_enter(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, x, y| canvas.imp().pointer_pos.set(Some((x, y)))
            ));
            motion.connect_motion(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, x, y| canvas.imp().pointer_pos.set(Some((x, y)))
            ));
            motion.connect_leave(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_| canvas.imp().pointer_pos.set(None)
            ));
            obj.add_controller(motion);

            let scroll = gtk::EventControllerScroll::new(
                gtk::EventControllerScrollFlags::VERTICAL
                    | gtk::EventControllerScrollFlags::HORIZONTAL,
            );
            scroll.connect_scroll(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |controller, dx, dy| {
                    let modifiers = controller.current_event_state();
                    if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
                        if dy != 0.0 && dy.is_finite() {
                            let (anchor_x, anchor_y) = canvas
                                .imp()
                                .pointer_pos
                                .get()
                                .unwrap_or((canvas.width() as f64 / 2., canvas.height() as f64 / 2.));
                            let factor = 1.15_f64.powf(-dy.clamp(-20.0, 20.0));
                            let current = canvas.imp().zoom.get();
                            canvas.imp().set_zoom_at(current * factor, anchor_x, anchor_y);
                        }
                        glib::Propagation::Stop
                    } else {
                        if dx.is_finite() && dy.is_finite() {
                            let imp = canvas.imp();
                            let cur_pan = imp.pan.get();
                            let new_pan = imp.clamp_pan(
                                (cur_pan.0 - dx * 30., cur_pan.1 - dy * 30.),
                                imp.zoom.get(),
                            );
                            if new_pan != cur_pan {
                                imp.pan.set(new_pan);
                                canvas.queue_draw();
                            }
                        }
                        glib::Propagation::Stop
                    }
                }
            ));
            obj.add_controller(scroll);
        }

        fn dispose(&self) {
            self.obj().cancel_active_text();
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
            *self.surface.borrow_mut() = None;
            *self.cached_texture.borrow_mut() = None;
            *self.history.borrow_mut() = UndoHistory::default();
            *self.floating_selection.borrow_mut() = None;
            *self.stroke_tiles.borrow_mut() = None;
            {
                let mut undo = self.stroke_undo.borrow_mut();
                undo.clear();
                undo.shrink_to_fit();
            }
            *self.cached_text_layout.borrow_mut() = None;
        }

        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: LazyLock<Vec<glib::subclass::Signal>> = LazyLock::new(|| {
                vec![
                    glib::subclass::Signal::builder("changed").build(),
                    glib::subclass::Signal::builder("color-picked")
                        .param_types([gdk::RGBA::static_type()])
                        .build(),
                    glib::subclass::Signal::builder("selection-changed").build(),
                    glib::subclass::Signal::builder("zoom-changed")
                        .param_types([f64::static_type()])
                        .build(),
                    glib::subclass::Signal::builder("text-editing-changed")
                        .param_types([bool::static_type()])
                        .build(),
                ]
            });
            &SIGNALS
        }
    }

    impl WidgetImpl for LpDrawCanvas {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (1, 1, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let widget_width = obj.width() as f64;
            let widget_height = obj.height() as f64;
            if widget_width < 1. || widget_height < 1. {
                return;
            }
            let bounds = graphene::Rect::new(0., 0., widget_width as f32, widget_height as f32);

            let is_dark = adw::StyleManager::default().is_dark();
            let backdrop = if is_dark {
                gdk::RGBA::new(0.102, 0.102, 0.122, 1.0)
            } else {
                gdk::RGBA::new(0.878, 0.878, 0.902, 1.0)
            };
            snapshot.append_color(&backdrop, &bounds);

            let Some((scale, offset_x, offset_y)) = self.fit() else {
                return;
            };

            let eraser_dragging = self
                .stroke
                .borrow()
                .as_ref()
                .is_some_and(|s| s.tool == DrawTool::Eraser);

            let (width, height, use_gpu) = {
                let mut surface_slot = self.surface.borrow_mut();
                let Some(surface) = surface_slot.as_mut() else {
                    return;
                };
                let w = surface.width();
                let h = surface.height();
                if w < 1 || h < 1 {
                    return;
                }
                let gpu = w <= MAX_GPU_TEXTURE_SIDE && h <= MAX_GPU_TEXTURE_SIDE;
                if gpu {
                    if eraser_dragging {
                        *self.cached_texture.borrow_mut() = None;
                    } else if self.texture_dirty.get() || self.cached_texture.borrow().is_none() {
                        let tex = build_memory_texture_from_surface(surface);
                        *self.cached_texture.borrow_mut() = tex;
                        if self.cached_texture.borrow().is_some() {
                            self.texture_dirty.set(false);
                        }
                    }
                    (w, h, true)
                } else {
                    *self.cached_texture.borrow_mut() = None;
                    (w, h, false)
                }
            };

            let image_width = width as f64;
            let image_height = height as f64;
            let disp_width = image_width * scale;
            let disp_height = image_height * scale;
            let image_rect = graphene::Rect::new(
                offset_x as f32,
                offset_y as f32,
                disp_width as f32,
                disp_height as f32,
            );

            snapshot.push_clip(&bounds);

            let rounded = gsk::RoundedRect::from_rect(image_rect, 0.);
            snapshot.append_outset_shadow(
                &rounded,
                &gdk::RGBA::new(0., 0., 0., if is_dark { 0.45 } else { 0.22 }),
                0.,
                4.,
                0.,
                16.,
            );
            snapshot.append_border(
                &rounded,
                &[1.0; 4],
                &[gdk::RGBA::new(0.5, 0.5, 0.55, 0.28); 4],
            );

            if let Some(clipped_checker) = image_rect.intersection(&bounds)
                && let Some(tile_tex) = checkerboard_tile_texture(is_dark)
            {
                let tile_rect = graphene::Rect::new(offset_x as f32, offset_y as f32, 24.0, 24.0);
                snapshot.push_repeat(&clipped_checker, Some(&tile_rect));
                snapshot.append_scaled_texture(&tile_tex, gsk::ScalingFilter::Nearest, &tile_rect);
                snapshot.pop();
            }

            if use_gpu {
                let texture = self.cached_texture.borrow().clone();
                if let Some(texture) = texture {
                    let filter = if scale >= 2.0 {
                        gsk::ScalingFilter::Nearest
                    } else {
                        gsk::ScalingFilter::Linear
                    };
                    snapshot.append_scaled_texture(&texture, filter, &image_rect);
                } else if eraser_dragging
                    && let Some(visible_rect) = image_rect.intersection(&bounds)
                {
                    let cr = snapshot.append_cairo(&visible_rect);
                    let _ = cr.save();
                    cr.translate(offset_x, offset_y);
                    cr.scale(scale, scale);
                    if let Some(surface) = self.surface.borrow().as_ref() {
                        let pattern = cairo::SurfacePattern::create(surface);
                        pattern.set_filter(if scale >= 2.0 {
                            cairo::Filter::Nearest
                        } else {
                            cairo::Filter::Bilinear
                        });
                        let _ = cr.set_source(&pattern);
                        let _ = cr.paint();
                    }
                    let _ = cr.restore();
                }

                if let Some(overlay_bounds) =
                    self.compute_overlay_widget_bounds(&bounds, scale, offset_x, offset_y, image_width)
                {
                    let vis_img = (
                        (overlay_bounds.x() as f64 - offset_x) / scale,
                        (overlay_bounds.y() as f64 - offset_y) / scale,
                        ((overlay_bounds.x() + overlay_bounds.width()) as f64 - offset_x) / scale,
                        ((overlay_bounds.y() + overlay_bounds.height()) as f64 - offset_y) / scale,
                    );
                    let cr = snapshot.append_cairo(&overlay_bounds);
                    let _ = cr.save();
                    cr.translate(offset_x, offset_y);
                    cr.scale(scale, scale);
                    self.draw_overlays(&cr, scale, vis_img);
                    let _ = cr.restore();
                }
            } else {
                let cr = snapshot.append_cairo(&bounds);
                let _ = cr.save();
                cr.translate(offset_x, offset_y);
                cr.scale(scale, scale);

                if let Some(surface) = self.surface.borrow().as_ref() {
                    let pattern = cairo::SurfacePattern::create(surface);
                    pattern.set_filter(if scale >= 2.0 {
                        cairo::Filter::Nearest
                    } else {
                        cairo::Filter::Bilinear
                    });
                    let _ = cr.set_source(&pattern);
                    let _ = cr.paint();
                }

                let vis_img = (
                    -offset_x / scale,
                    -offset_y / scale,
                    (widget_width - offset_x) / scale,
                    (widget_height - offset_y) / scale,
                );
                self.draw_overlays(&cr, scale, vis_img);
                let _ = cr.restore();
            }

            snapshot.pop();
        }

        fn realize(&self) {
            self.parent_realize();
            self.obj().set_cursor_from_name(Some("crosshair"));
        }
    }
}

glib::wrapper! {
    pub struct LpDrawCanvas(ObjectSubclass<imp::LpDrawCanvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LpDrawCanvas {
    /// Load an image at its original resolution into the canvas.
    pub async fn load(&self, file: gio::File) -> Result<(), glycin::Error> {
        self.load_with_cancellable(file, None).await
    }

    /// Load an image at its original resolution into the canvas, optionally
    /// cancelling the decode via `cancellable`.
    pub async fn load_with_cancellable(
        &self,
        file: gio::File,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<(), glycin::Error> {
        let mut loader = glycin::Loader::new(file);
        loader.accepted_memory_formats(glycin::MemoryFormatSelection::B8g8r8a8Premultiplied);
        if let Some(c) = cancellable {
            loader.cancellable(c.clone());
        }

        let mut image = loader.load().await?;
        let frame = image.next_frame().await?;
        if cancellable.is_some_and(|c| c.is_cancelled()) {
            return Err(glycin::Error::other("Image loading cancelled."));
        }
        if frame.memory_format() != glycin::MemoryFormat::B8g8r8a8Premultiplied {
            return Err(glycin::Error::other(&format!(
                "Unsupported pixel format: {:?}",
                frame.memory_format()
            )));
        }

        let width = frame.width() as i32;
        let height = frame.height() as i32;
        let source_stride = frame.stride() as usize;
        let source = frame.buf_slice();

        // A cairo image surface has a hard 32767 px side limit. Refuse
        // anything that would either fail to allocate or leave the canvas
        // unusable, instead of aborting the process from inside a template
        // callback.
        if let Some(message) = canvas_size_error(width, height) {
            return Err(glycin::Error::other(&message));
        }

        let row_bytes = (width as usize)
            .checked_mul(4)
            .ok_or_else(|| glycin::Error::other("Image row byte size overflows usize."))?;
        let required_bytes = source_stride
            .checked_mul(height as usize)
            .ok_or_else(|| glycin::Error::other("Image buffer size overflows usize."))?;
        if source_stride < row_bytes || source.len() < required_bytes {
            return Err(glycin::Error::other(
                "The decoded image buffer was shorter than its own dimensions claim.",
            ));
        }

        // The surface is ARgb32 and the loader was asked for premultiplied
        // B8g8r8a8, so the rows are byte-for-byte compatible.
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)
            .map_err(|err| {
                glycin::Error::other(&format!(
                    "Failed to allocate a {width}x{height} drawing surface: {err}"
                ))
            })?;
        let stride = surface.stride().max(0) as usize;
        if stride < row_bytes {
            return Err(glycin::Error::other(
                "Target surface stride is smaller than row byte width.",
            ));
        }

        {
            let mut data = surface.data().map_err(|err| {
                glycin::Error::other(&format!(
                    "Failed to access drawing surface pixels: {err}"
                ))
            })?;
            for row in 0..height as usize {
                let source_row = &source[row * source_stride..row * source_stride + row_bytes];
                let target_row = &mut data[row * stride..row * stride + row_bytes];
                target_row.copy_from_slice(source_row);
            }
        }
        surface.mark_dirty();

        self.cancel_active_text();
        let imp = self.imp();
        imp.surface.replace(Some(surface));
        *imp.cached_texture.borrow_mut() = None;
        imp.invalidate_texture();
        imp.bump_generation();
        imp.history.borrow_mut().reset();
        imp.selection.borrow_mut().take();
        imp.pending_move.set(None);
        imp.floating_selection.borrow_mut().take();
        imp.preview.borrow_mut().take();
        imp.stroke.borrow_mut().take();
        imp.stroke_undo.borrow_mut().clear();
        imp.stroke_tiles.borrow_mut().take();
        imp.cached_text_layout.borrow_mut().take();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        imp.is_panning.set(false);
        imp.is_middle_panning.set(false);
        imp.suppress_click.set(false);
        imp.changed.set(false);
        self.queue_draw();
        self.emit_by_name::<()>("changed", &[]);
        self.emit_by_name::<()>("selection-changed", &[]);
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);

        Ok(())
    }

    pub fn has_image(&self) -> bool {
        self.imp().surface.borrow().is_some()
    }

    pub fn canvas_dimensions(&self) -> Option<(i32, i32)> {
        self.imp()
            .surface
            .borrow()
            .as_ref()
            .map(|surface| (surface.width(), surface.height()))
    }

    pub fn is_text_editing(&self) -> bool {
        self.imp().active_text.borrow().is_some()
    }

    pub fn has_active_text_popover(&self) -> bool {
        self.is_text_editing()
    }

    pub fn begin_text_at(&self, image_x: f64, image_y: f64) {
        if self.is_text_editing() {
            self.commit_active_text();
        }
        let Some((img_w, img_h)) = self.imp().image_size() else {
            return;
        };
        let x = image_x.round().clamp(0., (img_w - 8.).max(0.));
        let y = image_y.round().clamp(0., (img_h - 8.).max(0.));
        let (family, font_size, bold, italic, wrap) =
            self.imp().text_style_defaults.borrow().clone();
        *self.imp().active_text.borrow_mut() = Some(ActiveText {
            x,
            y,
            text: String::new(),
            family,
            font_size,
            bold,
            italic,
            wrap,
        });
        let imp = self.imp();
        imp.text_version.set(imp.text_version.get().wrapping_add(1));
        imp.cached_text_layout.borrow_mut().take();
        imp.text_drag_start.set(None);
        self.queue_draw();
        self.emit_by_name::<()>("text-editing-changed", &[&true]);
    }

    pub fn set_active_text_content(&self, text: &str) {
        let changed = {
            let mut slot = self.imp().active_text.borrow_mut();
            let Some(at) = slot.as_mut() else {
                return;
            };
            if at.text == text {
                return;
            }
            at.text = text.to_string();
            true
        };
        if changed {
            let imp = self.imp();
            imp.text_version.set(imp.text_version.get().wrapping_add(1));
            self.queue_draw();
        }
    }

    pub fn set_active_text_style(
        &self,
        family: &str,
        font_size: f64,
        bold: bool,
        italic: bool,
        wrap: bool,
    ) {
        let clamped_size = if font_size.is_finite() {
            font_size.clamp(6., 400.)
        } else {
            24.0
        };
        *self.imp().text_style_defaults.borrow_mut() =
            (family.to_string(), clamped_size, bold, italic, wrap);
        let updated = {
            let mut slot = self.imp().active_text.borrow_mut();
            if let Some(at) = slot.as_mut() {
                at.family = family.to_string();
                at.font_size = clamped_size;
                at.bold = bold;
                at.italic = italic;
                at.wrap = wrap;
                true
            } else {
                false
            }
        };
        if updated {
            self.queue_draw();
        }
    }

    pub fn active_text_style(&self) -> (String, f64, bool, bool, bool) {
        if let Some(at) = self.imp().active_text.borrow().as_ref() {
            (at.family.clone(), at.font_size, at.bold, at.italic, at.wrap)
        } else {
            self.imp().text_style_defaults.borrow().clone()
        }
    }

    pub fn active_text_position(&self) -> Option<(f64, f64)> {
        self.imp().active_text.borrow().as_ref().map(|at| (at.x, at.y))
    }

    pub fn nudge_active_text(&self, dx: f64, dy: f64) {
        let (img_w, img_h) = self.imp().image_size().unwrap_or((1000., 1000.));
        let updated = {
            let mut slot = self.imp().active_text.borrow_mut();
            if let Some(at) = slot.as_mut() {
                at.x = (at.x + dx).round().clamp(-img_w * 0.5, (img_w - 8.).max(0.));
                at.y = (at.y + dy).round().clamp(-img_h * 0.5, (img_h - 8.).max(0.));
                true
            } else {
                false
            }
        };
        if updated {
            self.queue_draw();
        }
    }

    pub fn commit_active_text(&self) -> bool {
        let imp = self.imp();
        let at = imp.active_text.borrow_mut().take();
        imp.cached_text_layout.borrow_mut().take();
        imp.text_drag_start.set(None);
        let Some(at) = at else {
            return false;
        };
        self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));

        if at.text.trim().is_empty() {
            self.queue_draw();
            self.emit_by_name::<()>("text-editing-changed", &[&false]);
            return false;
        }

        let Some((image_width, _)) = imp.image_size() else {
            self.queue_draw();
            self.emit_by_name::<()>("text-editing-changed", &[&false]);
            return false;
        };
        let layout = self.create_pango_layout(None);
        let (rel_min_x, rel_min_y, rel_max_x, rel_max_y) =
            configure_text_layout(&layout, &at, &at.text, image_width);
        let min_x = at.x + rel_min_x;
        let min_y = at.y + rel_min_y;
        let max_x = (at.x + rel_max_x).max(min_x + 1.);
        let max_y = (at.y + rel_max_y).max(min_y + 1.);
        let dirty = Dirty::Rect(min_x, min_y, max_x, max_y);

        imp.push_undo(dirty);

        {
            let mut slot = imp.surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                imp.history.borrow_mut().discard_last();
                self.queue_draw();
                self.emit_by_name::<()>("text-editing-changed", &[&false]);
                return false;
            };
            let Ok(cr) = cairo::Context::new(&*surface) else {
                imp.history.borrow_mut().discard_last();
                self.queue_draw();
                self.emit_by_name::<()>("text-editing-changed", &[&false]);
                return false;
            };

            if let Some(sel) = *imp.selection.borrow() {
                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                cr.clip();
            }

            let [red, green, blue, alpha] = imp.surface_color();
            cr.set_source_rgba(red, green, blue, alpha);
            cr.move_to(at.x, at.y);
            pangocairo::functions::show_layout(&cr, &layout);
            drop(cr);
            surface.flush();
        }

        imp.invalidate_texture();
        imp.mark_changed();
        self.emit_by_name::<()>("text-editing-changed", &[&false]);
        true
    }

    pub fn cancel_active_text(&self) {
        let imp = self.imp();
        let had = imp.active_text.borrow_mut().take().is_some();
        imp.cached_text_layout.borrow_mut().take();
        imp.text_drag_start.set(None);
        if had {
            self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));
            self.queue_draw();
            self.emit_by_name::<()>("text-editing-changed", &[&false]);
        }
    }

    pub fn set_tool(&self, tool: DrawTool) {
        if tool != DrawTool::Move {
            self.commit_floating_selection();
        }
        if tool != DrawTool::Text {
            self.commit_active_text();
        }
        self.imp().abort_active_drawing();
        self.imp().tool.set(tool);
        self.set_cursor_from_name(Some(tool_cursor(tool)));
    }

    /// Bake any floating selection into the main image surface.
    pub fn commit_floating_selection(&self) {
        self.imp().finalize_floating_selection(false);
    }

    pub fn tool(&self) -> DrawTool {
        self.imp().tool.get()
    }

    pub fn set_color(&self, color: gdk::RGBA) {
        self.imp().color.replace(color);
        if self.imp().active_text.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn color(&self) -> gdk::RGBA {
        *self.imp().color.borrow()
    }

    pub fn set_line_width(&self, width: f64) {
        self.imp().line_width.set(width.clamp(1., 200.));
    }

    pub fn line_width(&self) -> f64 {
        self.imp().line_width.get()
    }

    pub fn set_fill_shape(&self, fill: bool) {
        self.imp().fill_shape.set(fill);
    }

    pub fn fill_shape(&self) -> bool {
        self.imp().fill_shape.get()
    }

    pub fn has_changes(&self) -> bool {
        self.imp().changed.get()
    }

    pub fn mark_saved(&self) {
        self.imp().history.borrow_mut().mark_saved();
        self.imp().changed.set(false);
    }

    pub fn can_undo(&self) -> bool {
        !self.imp().history.borrow().undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.imp().history.borrow().redo_stack.is_empty()
    }

    pub fn zoom_level(&self) -> f64 {
        self.imp().zoom.get()
    }

    pub fn zoom_in(&self) {
        let w = self.width() as f64 / 2.;
        let h = self.height() as f64 / 2.;
        let cur = self.imp().zoom.get();
        self.imp().set_zoom_at(cur * 1.25, w, h);
    }

    pub fn zoom_out(&self) {
        let w = self.width() as f64 / 2.;
        let h = self.height() as f64 / 2.;
        let cur = self.imp().zoom.get();
        self.imp().set_zoom_at(cur / 1.25, w, h);
    }

    pub fn zoom_reset(&self) {
        self.imp().zoom_reset();
    }

    pub fn undo(&self) {
        self.commit_active_text();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let outcome = {
            let mut surface_slot = imp.surface.borrow_mut();
            if surface_slot.is_none() {
                return;
            }
            imp.history.borrow_mut().undo(&mut surface_slot)
        };

        self.apply_undo_outcome(outcome);
    }

    pub fn redo(&self) {
        self.commit_active_text();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let outcome = {
            let mut surface_slot = imp.surface.borrow_mut();
            if surface_slot.is_none() {
                return;
            }
            imp.history.borrow_mut().redo(&mut surface_slot)
        };

        self.apply_undo_outcome(outcome);
    }

    fn apply_undo_outcome(&self, outcome: UndoOutcome) {
        let imp = self.imp();
        match outcome {
            UndoOutcome::Empty => (),
            UndoOutcome::Failed => {
                imp.changed.set(true);
                self.queue_draw();
                self.emit_by_name::<()>("changed", &[]);
            }
            UndoOutcome::Applied {
                dimensions_changed,
                new_selection,
            } => {
                imp.invalidate_texture();
                imp.bump_generation();
                let mut selection_changed = false;
                if let Some(sel) = new_selection {
                    let prev = *imp.selection.borrow();
                    if prev != sel {
                        *imp.selection.borrow_mut() = sel;
                        selection_changed = true;
                    }
                }
                if dimensions_changed {
                    *imp.cached_texture.borrow_mut() = None;
                    if new_selection.is_none() && imp.selection.borrow_mut().take().is_some() {
                        selection_changed = true;
                    }
                    imp.zoom.set(1.0);
                    imp.pan.set((0.0, 0.0));
                    self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
                }

                imp.changed.set(imp.history.borrow().is_changed());
                self.queue_draw();
                if selection_changed {
                    self.emit_by_name::<()>("selection-changed", &[]);
                }
                self.emit_by_name::<()>("changed", &[]);
            }
        }
    }

    /// Remove everything from the canvas.
    pub fn clear(&self) {
        self.commit_active_text();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        if imp.surface.borrow().is_none() {
            return;
        }
        imp.push_undo_all();

        let mut slot = imp.surface.borrow_mut();
        let Some(surface) = slot.as_mut() else {
            return;
        };
        if let Ok(cr) = cairo::Context::new(&*surface) {
            cr.set_operator(cairo::Operator::Clear);
            let _ = cr.paint();
        }
        surface.flush();
        drop(slot);

        imp.invalidate_texture();
        imp.bump_generation();
        imp.mark_changed();
    }

    /// Crop the canvas to the current selection.
    pub fn crop_to_selection(&self) -> bool {
        self.commit_active_text();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let Some(sel) = self.selection() else {
            return false;
        };

        let (full_undo, new_surface) = {
            let mut slot = imp.surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                return false;
            };
            let Some(undo) = UndoPixels::capture_full(surface) else {
                return false;
            };
            let Some(cropped) = crop_surface(surface, sel) else {
                return false;
            };
            (undo, cropped)
        };

        imp.history
            .borrow_mut()
            .push(full_undo, Some((Some(sel), None)));
        imp.surface.replace(Some(new_surface));
        *imp.cached_texture.borrow_mut() = None;
        imp.invalidate_texture();
        imp.bump_generation();

        let had_sel = imp.selection.borrow_mut().take().is_some();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        if had_sel {
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        true
    }

    /// Rotate the entire canvas 90 degrees clockwise (`clockwise == true`) or
    /// counter-clockwise (`clockwise == false`).
    pub fn rotate_90(&self, clockwise: bool) -> bool {
        self.commit_active_text();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let old_selection = *imp.selection.borrow();
        let (rotated, orig_w, orig_h) = {
            let mut slot = imp.surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                return false;
            };
            let w = surface.width() as f64;
            let h = surface.height() as f64;
            let Some(rotated) = rotate_surface_90(surface, clockwise) else {
                return false;
            };
            (rotated, w, h)
        };

        let new_selection = old_selection.and_then(|sel| {
            let (x0, y0, x1, y1) = normalized_selection(sel);
            let x0 = x0.clamp(0., orig_w);
            let y0 = y0.clamp(0., orig_h);
            let x1 = x1.clamp(0., orig_w);
            let y1 = y1.clamp(0., orig_h);
            let rotated_sel = if clockwise {
                (orig_h - y1, x0, orig_h - y0, x1)
            } else {
                (y0, orig_w - x1, y1, orig_w - x0)
            };
            (rotated_sel.2 - rotated_sel.0 >= 1. && rotated_sel.3 - rotated_sel.1 >= 1.)
                .then_some(rotated_sel)
        });

        imp.history.borrow_mut().push(
            UndoPixels::Rotate90 {
                clockwise: !clockwise,
            },
            Some((old_selection, new_selection)),
        );
        imp.surface.replace(Some(rotated));
        *imp.cached_texture.borrow_mut() = None;
        imp.invalidate_texture();
        imp.bump_generation();

        if new_selection != old_selection {
            *imp.selection.borrow_mut() = new_selection;
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        true
    }

    /// Mirror the canvas horizontally (left-to-right).
    pub fn flip_horizontal(&self) -> bool {
        self.commit_active_text();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let old_selection = *imp.selection.borrow();
        let width = {
            let mut slot = imp.surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                return false;
            };
            let w = surface.width() as f64;
            if !flip_surface_horizontal(surface) {
                return false;
            }
            w
        };

        let new_selection = old_selection.map(|sel| {
            let (x0, y0, x1, y1) = normalized_selection(sel);
            (width - x1, y0, width - x0, y1)
        });

        imp.history
            .borrow_mut()
            .push(UndoPixels::FlipH, Some((old_selection, new_selection)));
        if new_selection != old_selection {
            *imp.selection.borrow_mut() = new_selection;
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        imp.invalidate_texture();
        imp.bump_generation();
        imp.mark_changed();
        true
    }

    /// Mirror the canvas vertically (top-to-bottom).
    pub fn flip_vertical(&self) -> bool {
        self.commit_active_text();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let old_selection = *imp.selection.borrow();
        let height = {
            let mut slot = imp.surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                return false;
            };
            let h = surface.height() as f64;
            if !flip_surface_vertical(surface) {
                return false;
            }
            h
        };

        let new_selection = old_selection.map(|sel| {
            let (x0, y0, x1, y1) = normalized_selection(sel);
            (x0, height - y1, x1, height - y0)
        });

        imp.history
            .borrow_mut()
            .push(UndoPixels::FlipV, Some((old_selection, new_selection)));
        if new_selection != old_selection {
            *imp.selection.borrow_mut() = new_selection;
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        imp.invalidate_texture();
        imp.bump_generation();
        imp.mark_changed();
        true
    }

    /// Return a copy of the current pixels, its dimensions and stride.
    pub fn surface_snapshot(&self) -> Option<(Vec<u8>, i32, i32, i32)> {
        self.commit_active_text();
        self.commit_floating_selection();
        let mut slot = self.imp().surface.borrow_mut();
        let surface = slot.as_mut()?;
        surface.flush();
        let width = surface.width();
        let height = surface.height();
        let stride = surface.stride();
        let data = surface.data().ok()?.to_vec();

        Some((data, width, height, stride))
    }

    /// Current selection in image coordinates as `(x0, y0, x1, y1)`.
    pub fn selection(&self) -> Option<(f64, f64, f64, f64)> {
        *self.imp().selection.borrow()
    }

    /// Rounded pixel dimensions `(width, height)` of the current selection,
    /// clamped to canvas bounds when an image is loaded.
    pub fn selection_dimensions(&self) -> Option<(i32, i32)> {
        let sel = self.selection()?;
        let (mut x0, mut y0, mut x1, mut y1) = normalized_selection(sel);
        if let Some((cw, ch)) = self.imp().image_size() {
            x0 = x0.clamp(0., cw);
            y0 = y0.clamp(0., ch);
            x1 = x1.clamp(0., cw);
            y1 = y1.clamp(0., ch);
        }
        let w = (x1 - x0).round().max(1.) as i32;
        let h = (y1 - y0).round().max(1.) as i32;
        Some((w, h))
    }

    pub fn has_selection(&self) -> bool {
        self.imp().selection.borrow().is_some()
    }

    /// Drop the current selection without touching the image.
    pub fn clear_selection(&self) {
        self.commit_floating_selection();
        if self.imp().selection.borrow_mut().take().is_some() {
            self.queue_draw();
            self.emit_by_name::<()>("selection-changed", &[]);
        }
    }

    /// Select the whole image.
    pub fn select_all(&self) {
        self.commit_floating_selection();
        let Some((width, height)) = self.imp().image_size() else {
            return;
        };

        self.imp().selection.replace(Some((0., 0., width, height)));
        self.queue_draw();
        self.emit_by_name::<()>("selection-changed", &[]);
    }

    /// Fill the selection with a color, or select the whole image when nothing
    /// is selected so a second invocation still does something useful.
    pub fn fill_selection(&self, color: gdk::RGBA) -> bool {
        self.commit_floating_selection();
        self.imp().abort_active_drawing();

        let Some(selection) = self.selection() else {
            self.select_all();
            return false;
        };
        if !self.imp().selection_intersects_canvas(selection) {
            return false;
        }

        self.apply_selection(selection, |cr| {
            cr.set_source_rgba(
                color.red() as f64,
                color.green() as f64,
                color.blue() as f64,
                color.alpha() as f64,
            );
            cr.set_operator(cairo::Operator::Source);
            let _ = cr.paint();
        });
        true
    }

    /// Delete the selected pixels. Returns `false` when there is no selection,
    /// so the Delete key stays a no-op instead of wiping the whole image.
    pub fn delete_selection(&self) -> bool {
        self.commit_floating_selection();
        self.imp().abort_active_drawing();

        let Some(selection) = self.selection() else {
            return false;
        };
        if !self.imp().selection_intersects_canvas(selection) {
            return false;
        }

        self.apply_selection(selection, |cr| {
            cr.set_operator(cairo::Operator::Clear);
            let _ = cr.paint();
        });
        true
    }

    /// Cut the selection and return it as PNG data for the clipboard.
    pub fn cut_selection(&self) -> Option<Vec<u8>> {
        self.commit_floating_selection();
        let selection = self.selection()?;
        let cropped = self.cropped_png(selection)?;
        self.delete_selection();
        Some(cropped)
    }

    /// Copy the selection, or the whole image when nothing is selected.
    pub fn copy_selection(&self) -> Option<Vec<u8>> {
        self.commit_floating_selection();
        let selection = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        })?;

        self.cropped_png(selection)
    }

    /// Copy the selection (or whole image) directly as a `gdk::Texture`
    /// without encoding to PNG. Upcasts `MemoryTexture` to `gdk::Texture` so
    /// `GdkContentProvider` advertises standard image MIME serializers (`image/png`, etc.).
    pub fn cropped_texture(&self) -> Option<gdk::Texture> {
        self.commit_active_text();
        self.commit_floating_selection();
        let selection = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        })?;
        let mut surface_slot = self.imp().surface.borrow_mut();
        let mut float_slot = self.imp().floating_selection.borrow_mut();
        let float = float_slot
            .as_mut()
            .map(|f| (&mut f.surface, f.current_pos));
        let mut cropped = render_cropped_surface(surface_slot.as_mut(), float, selection)?;
        build_memory_texture_from_surface(&mut cropped).map(Cast::upcast)
    }

    /// Paste a `gdk::Texture` directly into the canvas without PNG round-trip.
    pub fn paste_texture(&self, texture: &gdk::Texture) -> bool {
        let tex_w = texture.width();
        let tex_h = texture.height();
        if tex_w < 1 || tex_h < 1 || canvas_size_error(tex_w, tex_h).is_some() {
            return false;
        }

        self.commit_active_text();
        self.commit_floating_selection();
        self.imp().abort_active_drawing();

        let Some((canvas_width, canvas_height)) = self.imp().image_size() else {
            return false;
        };
        let Some((target_x, target_y, width, height)) =
            compute_paste_placement(tex_w, tex_h, canvas_width, canvas_height, self.selection())
        else {
            return false;
        };

        let mut downloader = gdk::TextureDownloader::new(texture);
        downloader.set_format(gdk::MemoryFormat::B8g8r8a8Premultiplied);
        let (src_bytes, dl_stride) = downloader.download_bytes();
        let Some(row_bytes) = (tex_w as usize).checked_mul(4) else {
            return false;
        };
        let Some(dl_required) = dl_stride.checked_mul(tex_h as usize) else {
            return false;
        };
        if dl_stride < row_bytes || src_bytes.len() < dl_required {
            return false;
        }

        let Ok(mut src_surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, tex_w, tex_h)
        else {
            return false;
        };
        let src_stride = src_surface.stride().max(0) as usize;
        if src_stride < row_bytes {
            return false;
        }
        {
            let Ok(mut src_data) = src_surface.data() else {
                return false;
            };
            if src_data.len() < src_stride.saturating_mul(tex_h as usize) {
                return false;
            }
            for row in 0..tex_h as usize {
                let from = row * dl_stride;
                let to = row * src_stride;
                src_data[to..to + row_bytes].copy_from_slice(&src_bytes[from..from + row_bytes]);
            }
        }
        src_surface.mark_dirty();

        // Capture undo BEFORE mutating the surface.
        self.imp().push_undo(Dirty::Rect(
            target_x as f64,
            target_y as f64,
            (target_x + width) as f64,
            (target_y + height) as f64,
        ));

        let painted = {
            let mut slot = self.imp().surface.borrow_mut();
            if let Some(surface) = slot.as_mut()
                && let Ok(cr) = cairo::Context::new(&*surface)
            {
                cr.rectangle(
                    target_x as f64,
                    target_y as f64,
                    width as f64,
                    height as f64,
                );
                cr.clip();
                cr.set_operator(cairo::Operator::Over);
                cr.translate(target_x as f64, target_y as f64);
                if width != tex_w || height != tex_h {
                    cr.scale(width as f64 / tex_w as f64, height as f64 / tex_h as f64);
                }
                let pattern = cairo::SurfacePattern::create(&src_surface);
                pattern.set_filter(cairo::Filter::Bilinear);
                let _ = cr.set_source(&pattern);
                let _ = cr.paint();
                drop(cr);
                surface.flush();
                true
            } else {
                false
            }
        };

        if !painted {
            self.imp().history.borrow_mut().discard_last();
            return false;
        }

        self.imp().invalidate_texture();
        self.imp().bump_generation();
        self.clear_selection();
        self.imp().mark_changed();
        true
    }

    /// Paste PNG data into the selection, or at the top left corner.
    ///
    /// The pasted image is scaled down when it does not fit into the
    /// destination, so a large clipboard image is never silently clipped.
    pub fn paste_png(&self, data: &[u8]) -> Result<(), glib::Error> {
        let pixbuf = gdk_pixbuf::Pixbuf::from_stream(
            &gio::MemoryInputStream::from_bytes(&glib::Bytes::from(data)),
            gio::Cancellable::NONE,
        )?;

        if pixbuf.width() < 1 || pixbuf.height() < 1 {
            return Ok(());
        }

        self.commit_active_text();
        self.commit_floating_selection();
        self.imp().abort_active_drawing();

        let Some((canvas_width, canvas_height)) = self.imp().image_size() else {
            return Ok(());
        };

        let Some((target_x, target_y, scaled)) =
            prepare_paste_pixbuf(&pixbuf, canvas_width, canvas_height, self.selection())?
        else {
            return Ok(());
        };

        let width = scaled.width();
        let height = scaled.height();

        // Capture undo BEFORE mutating the surface.
        self.imp().push_undo(Dirty::Rect(
            target_x as f64,
            target_y as f64,
            (target_x + width) as f64,
            (target_y + height) as f64,
        ));

        {
            let mut slot = self.imp().surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                self.imp().history.borrow_mut().discard_last();
                return Ok(());
            };
            if !paste_pixbuf_onto_surface(surface, &scaled, target_x, target_y) {
                self.imp().history.borrow_mut().discard_last();
                return Ok(());
            }
        }

        self.imp().invalidate_texture();
        self.imp().bump_generation();
        self.clear_selection();
        self.imp().mark_changed();

        Ok(())
    }

    /// Filters that can be applied to the current selection or the whole image.
    pub fn available_filters(&self) -> Vec<DrawFilter> {
        vec![
            DrawFilter::Grayscale,
            DrawFilter::Invert,
            DrawFilter::Saturation(0.5),
            DrawFilter::Saturation(-1.),
            DrawFilter::Saturation(1.),
            DrawFilter::Brightness(0.15),
            DrawFilter::Brightness(-0.15),
            DrawFilter::Contrast(0.5),
            DrawFilter::Contrast(-0.5),
            DrawFilter::Pixelate(8),
            DrawFilter::Pixelate(16),
            DrawFilter::Sharpen(0.5),
            DrawFilter::Sharpen(1.),
            DrawFilter::Blur(2),
            DrawFilter::Blur(6),
            DrawFilter::Blur(12),
        ]
    }

    /// Apply a filter to the selection, or to the whole image when nothing is
    /// selected.
    pub fn apply_filter(&self, filter: DrawFilter) -> bool {
        self.commit_active_text();
        self.commit_floating_selection();
        let Some(selection) = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        }) else {
            return false;
        };

        // `filter_region` takes the undo snapshot and emits `changed` itself.
        self.imp().filter_region(filter, selection)
    }

    /// Invalidate any in-flight asynchronous filter so its result is discarded.
    pub fn cancel_pending_filter(&self) {
        self.imp().bump_generation();
    }

    /// Apply a filter without blocking the main thread.
    ///
    /// `on_done` is called on the main thread with `true` when the canvas was
    /// modified.
    pub fn apply_filter_async<F>(&self, filter: DrawFilter, on_done: F)
    where
        F: Fn(bool) + 'static,
    {
        self.commit_active_text();
        self.commit_floating_selection();
        let Some(selection) = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        }) else {
            on_done(false);
            return;
        };

        let Some(region) = self.imp().read_region(selection, filter_margin(filter)) else {
            on_done(false);
            return;
        };
        let generation = self.imp().surface_generation.get();

        let (send, receive) = async_channel::bounded(1);
        let spawn_result = std::thread::Builder::new()
            .name("filter".into())
            .spawn(move || {
                let mut region = region;
                filter_pixels(filter, &mut region);
                let _ = send.send_blocking(region);
            });

        if spawn_result.is_err() {
            // No worker thread available: filter in place rather than failing
            // the operation outright.
            on_done(self.apply_filter(filter));
            return;
        }

        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = canvas)]
            self,
            async move {
                let Ok(region) = receive.recv().await else {
                    on_done(false);
                    return;
                };
                if canvas.imp().surface_generation.get() != generation {
                    on_done(false);
                    return;
                }
                let applied = canvas.imp().write_region(region);
                on_done(applied);
            }
        ));
    }

    /// Run `paint` with a Cairo context clipped to `selection` in image
    /// coordinates. Undo is pushed once and the "changed" signal emitted.
    fn apply_selection<F>(&self, selection: (f64, f64, f64, f64), paint: F)
    where
        F: FnOnce(&cairo::Context),
    {
        let (x0, y0, x1, y1) = normalized_selection(selection);
        self.imp().push_undo(dirty_rect(selection));

        let mut slot = self.imp().surface.borrow_mut();
        let Some(surface) = slot.as_mut() else {
            return;
        };
        let Ok(cr) = cairo::Context::new(&*surface) else {
            return;
        };

        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        cr.clip();
        paint(&cr);
        drop(cr);
        surface.flush();

        drop(slot);
        self.imp().invalidate_texture();
        self.imp().bump_generation();
        self.imp().mark_changed();
    }

    /// Encode `selection` as PNG data, cropping it out of the surface.
    fn cropped_png(&self, selection: (f64, f64, f64, f64)) -> Option<Vec<u8>> {
        let mut surface_slot = self.imp().surface.borrow_mut();
        let mut float_slot = self.imp().floating_selection.borrow_mut();
        let float = float_slot
            .as_mut()
            .map(|f| (&mut f.surface, f.current_pos));
        encode_cropped_png(surface_slot.as_mut(), float, selection)
    }
}

impl imp::LpDrawCanvas {
    fn invalidate_texture(&self) {
        self.texture_dirty.set(true);
    }

    fn rebuild_cached_texture(&self) {
        let mut slot = self.surface.borrow_mut();
        let Some(surface) = slot.as_mut() else {
            return;
        };
        let w = surface.width();
        let h = surface.height();
        if w > 0 && h > 0 && w <= MAX_GPU_TEXTURE_SIDE && h <= MAX_GPU_TEXTURE_SIDE {
            let tex = build_memory_texture_from_surface(surface);
            *self.cached_texture.borrow_mut() = tex;
            if self.cached_texture.borrow().is_some() {
                self.texture_dirty.set(false);
            }
        }
    }

    fn bump_generation(&self) {
        self.surface_generation
            .set(self.surface_generation.get().wrapping_add(1));
    }

    fn selection_intersects_canvas(&self, selection: (f64, f64, f64, f64)) -> bool {
        let Some((w, h)) = self.image_size() else {
            return false;
        };
        let (x0, y0, x1, y1) = normalized_selection(selection);
        let cx0 = x0.clamp(0., w);
        let cy0 = y0.clamp(0., h);
        let cx1 = x1.clamp(0., w);
        let cy1 = y1.clamp(0., h);
        cx1 > cx0 && cy1 > cy0
    }

    fn get_or_build_text_layout(
        &self,
        at: &ActiveText,
        image_width: f64,
    ) -> (pango::Layout, (f64, f64, f64, f64)) {
        let is_placeholder = at.text.is_empty();
        let wrap_width = if at.wrap {
            (image_width - at.x)
                .max(at.font_size.max(64.).min(image_width))
                .max(1.)
        } else {
            0.
        };
        let key = TextLayoutKey {
            text_version: self.text_version.get(),
            is_placeholder,
            family: at.family.clone(),
            font_size_bits: at.font_size.to_bits(),
            bold: at.bold,
            italic: at.italic,
            wrap: at.wrap,
            wrap_width_bits: wrap_width.to_bits(),
        };

        if let Some(cached) = self.cached_text_layout.borrow().as_ref()
            && cached.key == key
        {
            let (rel_min_x, rel_min_y, rel_max_x, rel_max_y) = cached.rel_bounds;
            let min_x = at.x + rel_min_x;
            let min_y = at.y + rel_min_y;
            let max_x = (at.x + rel_max_x).max(min_x + 1.);
            let max_y = (at.y + rel_max_y).max(min_y + 1.);
            return (cached.layout.clone(), (min_x, min_y, max_x, max_y));
        }

        let placeholder = gettext("Type text…");
        let display_text = if is_placeholder {
            placeholder.as_str()
        } else {
            at.text.as_str()
        };
        let layout = self.obj().create_pango_layout(None);
        let rel_bounds = configure_text_layout(&layout, at, display_text, image_width);
        let min_x = at.x + rel_bounds.0;
        let min_y = at.y + rel_bounds.1;
        let max_x = (at.x + rel_bounds.2).max(min_x + 1.);
        let max_y = (at.y + rel_bounds.3).max(min_y + 1.);
        *self.cached_text_layout.borrow_mut() = Some(CachedTextLayout {
            key,
            layout: layout.clone(),
            rel_bounds,
        });
        (layout, (min_x, min_y, max_x, max_y))
    }

    fn compute_overlay_widget_bounds(
        &self,
        bounds: &graphene::Rect,
        scale: f64,
        offset_x: f64,
        offset_y: f64,
        image_width: f64,
    ) -> Option<graphene::Rect> {
        let mut overlay_img_rect: Option<(f64, f64, f64, f64)> = None;
        let mut union_rect = |r: (f64, f64, f64, f64)| {
            overlay_img_rect = Some(match overlay_img_rect {
                Some((ax0, ay0, ax1, ay1)) => {
                    (ax0.min(r.0), ay0.min(r.1), ax1.max(r.2), ay1.max(r.3))
                }
                None => r,
            });
        };

        if let Some(ref float) = *self.floating_selection.borrow() {
            union_rect((
                float.current_pos.0 - 1.0,
                float.current_pos.1 - 1.0,
                float.current_pos.0 + float.width + 1.0,
                float.current_pos.1 + float.height + 1.0,
            ));
        }
        if let Some(ref tiles) = *self.stroke_tiles.borrow()
            && let Some((dx, dy, dw, dh)) = tiles.dirty_rect
        {
            union_rect((
                dx as f64 - 2.0,
                dy as f64 - 2.0,
                (dx + dw) as f64 + 2.0,
                (dy + dh) as f64 + 2.0,
            ));
        }
        let inv_scale = 2.0 / scale.max(1e-3);
        if let Some(preview) = *self.preview.borrow() {
            if preview.tool == DrawTool::Select {
                let (x0, y0, x1, y1) = normalized_selection((
                    preview.start_image.0,
                    preview.start_image.1,
                    preview.current_image.0,
                    preview.current_image.1,
                ));
                union_rect((x0 - inv_scale, y0 - inv_scale, x1 + inv_scale, y1 + inv_scale));
            } else if let Dirty::Rect(x0, y0, x1, y1) = shape_dirty(
                preview.tool,
                self.line_width.get(),
                preview.start_image,
                preview.current_image,
            ) {
                union_rect((x0 - inv_scale, y0 - inv_scale, x1 + inv_scale, y1 + inv_scale));
            }
        }
        if let Some(sel) = *self.selection.borrow() {
            let (x0, y0, x1, y1) = normalized_selection(sel);
            union_rect((x0 - inv_scale, y0 - inv_scale, x1 + inv_scale, y1 + inv_scale));
        }
        if let Some(at) = self.active_text.borrow().as_ref() {
            let (_, (min_x, min_y, max_x, max_y)) = self.get_or_build_text_layout(at, image_width);
            let text_pad = 10.0 / scale.max(1e-3);
            union_rect((
                min_x - text_pad,
                min_y - text_pad,
                max_x + text_pad,
                max_y + text_pad,
            ));
        }

        let (ix0, iy0, ix1, iy1) = overlay_img_rect?;
        let wx0 = (ix0 * scale + offset_x).floor() as f32;
        let wy0 = (iy0 * scale + offset_y).floor() as f32;
        let wx1 = (ix1 * scale + offset_x).ceil() as f32;
        let wy1 = (iy1 * scale + offset_y).ceil() as f32;
        let raw_overlay = graphene::Rect::new(wx0, wy0, (wx1 - wx0).max(0.), (wy1 - wy0).max(0.));
        raw_overlay.intersection(bounds)
    }

    fn finalize_floating_selection(&self, from_drag_end: bool) -> bool {
        let float = self.floating_selection.borrow_mut().take();
        let Some(float) = float else {
            return false;
        };

        let drop_x = float.current_pos.0.round();
        let drop_y = float.current_pos.1.round();
        let dst_undo = {
            let mut slot = self.surface.borrow_mut();
            if let Some(surface) = slot.as_mut() {
                let dst = UndoSnapshot::capture(
                    surface,
                    Dirty::Rect(drop_x, drop_y, drop_x + float.width, drop_y + float.height),
                );
                if let Ok(cr) = cairo::Context::new(&*surface) {
                    let _ = cr.set_source_surface(&float.surface, drop_x, drop_y);
                    let _ = cr.paint();
                }
                surface.flush();
                Some(dst)
            } else {
                None
            }
        };

        let final_sel = if let Some((img_w, img_h)) = self.image_size() {
            let sx0 = drop_x.clamp(0., img_w);
            let sy0 = drop_y.clamp(0., img_h);
            let sx1 = (drop_x + float.width).clamp(0., img_w);
            let sy1 = (drop_y + float.height).clamp(0., img_h);
            if sx1 - sx0 >= 1. && sy1 - sy0 >= 1. {
                Some((sx0, sy0, sx1, sy1))
            } else {
                None
            }
        } else {
            None
        };

        let prev_sel = *self.selection.borrow();
        *self.selection.borrow_mut() = final_sel;
        if let Some(dst) = dst_undo {
            self.history.borrow_mut().push(
                UndoPixels::MovePair {
                    src: float.src_undo,
                    dst,
                },
                Some((float.orig_selection, final_sel)),
            );
        }

        self.invalidate_texture();
        self.bump_generation();
        self.mark_changed();
        if from_drag_end || prev_sel != final_sel {
            self.obj().emit_by_name::<()>("selection-changed", &[]);
        }
        true
    }

    fn draw_overlays(&self, cr: &cairo::Context, scale: f64, visible_image_rect: (f64, f64, f64, f64)) {
        if let Some(ref float) = *self.floating_selection.borrow() {
            let _ = cr.save();
            let _ = cr.set_source_surface(
                &float.surface,
                float.current_pos.0,
                float.current_pos.1,
            );
            let _ = cr.paint();
            let _ = cr.restore();
        }

        if let Some(ref tiles) = *self.stroke_tiles.borrow() {
            let _ = cr.save();
            if let Some(sel) = *self.selection.borrow() {
                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                cr.clip();
            }
            paint_stroke_tiles(
                cr,
                tiles,
                self.stroke_overlay_grouped.get(),
                self.stroke_overlay_alpha.get(),
                Some(visible_image_rect),
            );
            let _ = cr.restore();
        }

        if let Some(preview) = *self.preview.borrow() {
            if preview.tool == DrawTool::Select {
                draw_selection(cr, &preview.start_image, &preview.current_image, scale);
            } else {
                draw_preview(
                    cr,
                    &preview,
                    &self.color.borrow(),
                    self.line_width.get(),
                    self.fill_shape.get(),
                    *self.selection.borrow(),
                );
            }
        }

        if let Some((x0, y0, x1, y1)) = *self.selection.borrow() {
            draw_selection(cr, &(x0, y0), &(x1, y1), scale);
        }

        if let Some(at) = self.active_text.borrow().as_ref() {
            let is_placeholder = at.text.is_empty();
            let image_width = self.image_size().map(|(w, _)| w).unwrap_or(1000.);
            let (layout, (min_x, min_y, max_x, max_y)) =
                self.get_or_build_text_layout(at, image_width);

            let _ = cr.save();
            if let Some(sel) = *self.selection.borrow() {
                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                cr.clip();
            }
            let [red, green, blue, mut alpha] = self.surface_color();
            if is_placeholder {
                alpha *= 0.45;
            }
            cr.set_source_rgba(red, green, blue, alpha);
            cr.move_to(at.x, at.y);
            pangocairo::functions::show_layout(cr, &layout);
            let _ = cr.restore();

            let pad = 4.0 / scale.max(1e-3);
            let fx = min_x - pad;
            let fy = min_y - pad;
            let fw = (max_x - min_x) + 2.0 * pad;
            let fh = (max_y - min_y) + 2.0 * pad;

            let _ = cr.save();
            cr.rectangle(fx, fy, fw, fh);
            cr.set_line_width(2.0 / scale);
            cr.set_source_rgba(1., 1., 1., 0.7);
            let _ = cr.stroke();

            cr.rectangle(fx, fy, fw, fh);
            cr.set_line_width(1.5 / scale);
            cr.set_dash(&[6.0 / scale, 4.0 / scale], 0.);
            cr.set_source_rgba(0.21, 0.52, 0.89, 0.95);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.);

            let handle_r = 3.5 / scale;
            for (hx, hy) in [
                (fx, fy),
                (fx + fw, fy),
                (fx, fy + fh),
                (fx + fw, fy + fh),
            ] {
                cr.new_sub_path();
                cr.arc(hx, hy, handle_r, 0., std::f64::consts::TAU);
                cr.set_source_rgba(1., 1., 1., 1.);
                let _ = cr.fill_preserve();
                cr.set_line_width(1.25 / scale);
                cr.set_source_rgba(0.21, 0.52, 0.89, 0.95);
                let _ = cr.stroke();
            }
            let _ = cr.restore();
        }
    }

    /// Abort any in-progress drag or preview without leaving partial state.
    fn abort_active_drawing(&self) {
        let had_preview = self.preview.borrow_mut().take().is_some();
        self.pending_move.set(None);
        self.is_panning.set(false);
        let had_overlay = self.stroke_tiles.borrow_mut().take().is_some();

        let had_stroke = self.stroke.borrow_mut().take().is_some();
        let segments = std::mem::take(&mut *self.stroke_undo.borrow_mut());
        let mut restored = false;
        if !had_overlay && !segments.is_empty() {
            // If segments were painted directly onto `surface`, restore them
            // so the aborted stroke doesn't leave un-undoable marks.
            let mut slot = self.surface.borrow_mut();
            if let Some(surface) = slot.as_mut() {
                let pixels = UndoPixels::Segments(segments);
                if pixels.restore_into(surface) {
                    surface.mark_dirty();
                    self.invalidate_texture();
                    self.bump_generation();
                    restored = true;
                }
            }
        }

        if restored || had_overlay || had_preview || had_stroke {
            self.changed.set(self.history.borrow().is_changed());
            self.obj().emit_by_name::<()>("changed", &[]);
            self.obj().queue_draw();
        }
    }

    fn cancel_primary_drag(&self) {
        if self.text_drag_start.take().is_some() {
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }
        self.pending_move.set(None);
        self.is_panning.set(false);
        self.suppress_click.set(false);

        let float = self.floating_selection.borrow_mut().take();
        if let Some(float) = float {
            let mut slot = self.surface.borrow_mut();
            if let Some(surface) = slot.as_mut() {
                let _ = restore_snapshot(surface, &float.src_undo);
                surface.flush();
            }
            drop(slot);
            self.changed.set(self.history.borrow().is_changed());
            self.selection.replace(float.orig_selection);
            self.invalidate_texture();
            self.bump_generation();
            self.obj().emit_by_name::<()>("selection-changed", &[]);
            self.obj().emit_by_name::<()>("changed", &[]);
        }

        self.abort_active_drawing();
        self.obj().queue_draw();
    }

    /// Apply a per pixel filter to a rectangle of the surface, in place.
    ///
    /// Only used as the fallback when no worker thread can be spawned; the UI
    /// normally goes through `apply_filter_async`.
    fn filter_region(&self, filter: DrawFilter, selection: (f64, f64, f64, f64)) -> bool {
        let Some(mut region) = self.read_region(selection, filter_margin(filter)) else {
            return false;
        };
        filter_pixels(filter, &mut region);
        self.write_region(region)
    }

    /// Copy the pixels a filter is about to touch into an owned rectangle.
    ///
    /// The rectangle covers the selection plus `margin` pixels on every side,
    /// so blur and sharpen can still sample the real neighbours just outside
    /// the selection.
    fn read_region(&self, selection: (f64, f64, f64, f64), margin: i64) -> Option<ImageRegion> {
        let mut slot = self.surface.borrow_mut();
        let surface = slot.as_mut()?;
        surface.flush();
        let stride = surface.stride().max(0) as usize;
        let (surface_width, surface_height) = (surface.width(), surface.height());
        let (x0, y0, x1, y1) = normalized_selection(selection);
        let left = (x0.floor() as i64 - margin).clamp(0, surface_width as i64) as usize;
        let top = (y0.floor() as i64 - margin).clamp(0, surface_height as i64) as usize;
        let right = (x1.ceil() as i64 + margin).clamp(0, surface_width as i64) as usize;
        let bottom = (y1.ceil() as i64 + margin).clamp(0, surface_height as i64) as usize;

        if right <= left || bottom <= top {
            return None;
        }

        let source = surface.data().ok()?;
        let width = right - left;
        let height = bottom - top;
        let row_bytes = width.checked_mul(4)?;
        if stride < left.checked_mul(4)?.checked_add(row_bytes)? {
            return None;
        }
        let mut data = vec![0u8; row_bytes.checked_mul(height)?];
        for row in 0..height {
            let from = (top + row) * stride + left * 4;
            let to = row * row_bytes;
            data[to..to + row_bytes].copy_from_slice(&source[from..from + row_bytes]);
        }

        // The part of the copy the filter is actually allowed to modify,
        // relative to the copied rectangle.
        let inner_left = (x0.floor().max(0.) as usize).saturating_sub(left).min(width);
        let inner_top = (y0.floor().max(0.) as usize).saturating_sub(top).min(height);
        let inner_right = (x1.ceil().max(0.) as usize).saturating_sub(left).min(width);
        let inner_bottom = (y1.ceil().max(0.) as usize).saturating_sub(top).min(height);

        Some(ImageRegion {
            left,
            top,
            width,
            height,
            inner: (inner_left, inner_top, inner_right, inner_bottom),
            data,
        })
    }

    /// Write a processed rectangle back into the surface as one undo step.
    fn write_region(&self, region: ImageRegion) -> bool {
        let ImageRegion {
            left,
            top,
            width,
            height: reg_height,
            data,
            inner,
        } = region;
        let (inner_left, inner_top, inner_right, inner_bottom) = inner;
        if inner_right <= inner_left
            || inner_bottom <= inner_top
            || inner_right > width
            || inner_bottom > reg_height
        {
            return false;
        }

        let Some(row_bytes) = width.checked_mul(4) else {
            return false;
        };
        let Some(expected_data) = row_bytes.checked_mul(reg_height) else {
            return false;
        };
        if data.len() < expected_data {
            return false;
        }

        {
            let slot = self.surface.borrow();
            let Some(surface) = slot.as_ref() else {
                return false;
            };
            let surf_w = surface.width().max(0) as usize;
            let surf_h = surface.height().max(0) as usize;
            let stride = surface.stride().max(0) as usize;
            let Some(end_x) = left.checked_add(inner_right) else {
                return false;
            };
            let Some(end_y) = top.checked_add(inner_bottom) else {
                return false;
            };
            if end_x > surf_w || end_y > surf_h {
                return false;
            }
            let Some(inner_row_bytes) = (inner_right - inner_left).checked_mul(4) else {
                return false;
            };
            if stride < inner_row_bytes || end_x.saturating_mul(4) > stride {
                return false;
            }
        }

        // The undo snapshot has to be taken before the write, otherwise it
        // would record the filtered pixels and undo would do nothing.
        self.push_undo(Dirty::Rect(
            (left + inner_left) as f64,
            (top + inner_top) as f64,
            (left + inner_right) as f64,
            (top + inner_bottom) as f64,
        ));

        {
            let mut slot = self.surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                self.history.borrow_mut().discard_last();
                return false;
            };
            surface.flush();
            let stride = surface.stride().max(0) as usize;
            let len = (inner_right - inner_left) * 4;
            if stride < len {
                self.history.borrow_mut().discard_last();
                return false;
            }
            let Ok(mut target) = surface.data() else {
                self.history.borrow_mut().discard_last();
                return false;
            };

            for row in inner_top..inner_bottom {
                let from = row * width * 4 + inner_left * 4;
                let to = (top + row) * stride + (left + inner_left) * 4;
                if to + len > target.len() || from + len > data.len() {
                    self.history.borrow_mut().discard_last();
                    return false;
                }
                target[to..to + len].copy_from_slice(&data[from..from + len]);
            }
            drop(target);
            surface.mark_dirty();
        }

        self.invalidate_texture();
        self.bump_generation();
        self.mark_changed();
        true
    }

    fn image_size(&self) -> Option<(f64, f64)> {
        self.surface
            .borrow()
            .as_ref()
            .map(|surface| (surface.width() as f64, surface.height() as f64))
    }

    fn fit(&self) -> Option<(f64, f64, f64)> {
        let (image_width, image_height) = self.image_size()?;
        let widget_width = self.obj().width() as f64;
        let widget_height = self.obj().height() as f64;

        if image_width < 1. || image_height < 1. || widget_width < 1. || widget_height < 1. {
            return None;
        }

        let base_scale = (widget_width / image_width).min(widget_height / image_height);
        let zoom = self.zoom.get().clamp(0.05, 50.0);
        let scale = base_scale * zoom;
        let pan = self.pan.get();
        let offset_x = (widget_width - image_width * scale) / 2. + pan.0;
        let offset_y = (widget_height - image_height * scale) / 2. + pan.1;

        Some((scale, offset_x, offset_y))
    }

    fn clamp_pan(&self, pan: (f64, f64), zoom: f64) -> (f64, f64) {
        let Some((image_width, image_height)) = self.image_size() else {
            return (0.0, 0.0);
        };
        let widget_width = self.obj().width() as f64;
        let widget_height = self.obj().height() as f64;
        if image_width < 1. || image_height < 1. || widget_width < 1. || widget_height < 1. {
            return (0.0, 0.0);
        }

        let base_scale = (widget_width / image_width).min(widget_height / image_height);
        let scale = base_scale * zoom.clamp(0.05, 50.0);
        let disp_w = image_width * scale;
        let disp_h = image_height * scale;

        let margin_x = 32.0_f64.min(disp_w * 0.5).min(widget_width * 0.5);
        let margin_y = 32.0_f64.min(disp_h * 0.5).min(widget_height * 0.5);

        let max_pan_x = ((widget_width + disp_w) / 2. - margin_x).max(0.0);
        let max_pan_y = ((widget_height + disp_h) / 2. - margin_y).max(0.0);

        (
            pan.0.clamp(-max_pan_x, max_pan_x),
            pan.1.clamp(-max_pan_y, max_pan_y),
        )
    }

    pub(super) fn set_zoom_at(&self, new_zoom: f64, anchor_x: f64, anchor_y: f64) {
        if !new_zoom.is_finite() {
            return;
        }
        let Some((image_width, image_height)) = self.image_size() else {
            return;
        };
        let widget_width = self.obj().width() as f64;
        let widget_height = self.obj().height() as f64;
        if image_width < 1. || image_height < 1. || widget_width < 1. || widget_height < 1. {
            return;
        }

        let old_zoom = self.zoom.get();
        let clamped = new_zoom.clamp(0.05, 50.0);
        if (clamped - old_zoom).abs() < 1e-9 {
            return;
        }

        let base_scale = (widget_width / image_width).min(widget_height / image_height);
        let old_scale = base_scale * old_zoom;
        let old_pan = self.pan.get();
        let old_ox = (widget_width - image_width * old_scale) / 2. + old_pan.0;
        let old_oy = (widget_height - image_height * old_scale) / 2. + old_pan.1;

        let ix = (anchor_x - old_ox) / old_scale;
        let iy = (anchor_y - old_oy) / old_scale;

        let new_scale = base_scale * clamped;
        let new_pan_x = anchor_x - (widget_width - image_width * new_scale) / 2. - ix * new_scale;
        let new_pan_y = anchor_y - (widget_height - image_height * new_scale) / 2. - iy * new_scale;
        let clamped_pan = self.clamp_pan((new_pan_x, new_pan_y), clamped);

        self.zoom.set(clamped);
        self.pan.set(clamped_pan);
        self.obj().queue_draw();
        self.obj().emit_by_name::<()>("zoom-changed", &[&clamped]);
    }

    pub(super) fn zoom_reset(&self) {
        self.zoom.set(1.0);
        self.pan.set((0.0, 0.0));
        self.obj().queue_draw();
        self.obj().emit_by_name::<()>("zoom-changed", &[&1.0f64]);
    }

    fn widget_to_image(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let (scale, offset_x, offset_y) = self.fit()?;
        let (image_width, image_height) = self.image_size()?;
        let x = (x - offset_x) / scale;
        let y = (y - offset_y) / scale;

        if x < 0. || y < 0. || x > image_width || y > image_height {
            return None;
        }

        Some((x, y))
    }

    fn clamped_image_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let (scale, offset_x, offset_y) = self.fit()?;
        let (image_width, image_height) = self.image_size()?;
        let x = ((x - offset_x) / scale).clamp(0., image_width);
        let y = ((y - offset_y) / scale).clamp(0., image_height);

        Some((x, y))
    }

    /// Remember the pixels the next edit is about to touch.
    fn push_undo(&self, dirty: Dirty) {
        let mut slot = self.surface.borrow_mut();
        let Some(surface) = slot.as_mut() else {
            return;
        };

        let snapshot = UndoSnapshot::capture(surface, dirty);
        drop(slot);

        self.push_undo_pixels(UndoPixels::Snapshot(snapshot));
    }

    /// Push an undo step covering the whole surface.
    fn push_undo_all(&self) {
        self.push_undo(Dirty::All);
    }

    fn push_undo_pixels(&self, pixels: UndoPixels) {
        self.history.borrow_mut().push(pixels, None);
    }

    fn mark_changed(&self) {
        self.changed.set(true);
        self.bump_generation();
        self.obj().queue_draw();
        self.obj().emit_by_name::<()>("changed", &[]);
    }

    fn handle_click(&self, x: f64, y: f64) {
        if self.active_text.borrow().is_none() {
            self.obj().grab_focus();
        }
        // A drag is always followed by a click, so a drag that already applied
        // its edit swallows this one even if the pointer ended outside the image.
        if self.suppress_click.take() {
            return;
        }

        let tool = self.tool.get();
        let Some((image_x, image_y)) = self.widget_to_image(x, y) else {
            return;
        };

        match tool {
            DrawTool::Pencil | DrawTool::Brush | DrawTool::Eraser | DrawTool::Highlight => {
                if !self.point_in_selection(image_x, image_y) {
                    return;
                }
                let dirty = Dirty::for_stroke(
                    tool,
                    self.line_width.get(),
                    (image_x, image_y),
                    (image_x, image_y),
                );
                self.push_undo(dirty);
                self.draw_dot_direct(tool, image_x, image_y);
                self.mark_changed();
            }
            DrawTool::Bucket => {
                if !self.point_in_selection(image_x, image_y) {
                    return;
                }
                let color = *self.color.borrow();
                if self.bucket_fill(image_x, image_y, color) {
                    self.mark_changed();
                }
            }
            DrawTool::Picker => {
                if let Some(color) = self.pick_color(image_x, image_y) {
                    self.color.replace(color);
                    self.obj()
                        .emit_by_name::<()>("color-picked", &[&color]);
                }
            }
            DrawTool::Text => {
                if !self.point_in_selection(image_x, image_y) {
                    return;
                }
                let nx = image_x.round();
                let ny = image_y.round();
                let mut moved = false;
                if let Some(ref mut at) = *self.active_text.borrow_mut() {
                    at.x = nx;
                    at.y = ny;
                    moved = true;
                }
                if moved {
                    self.obj().queue_draw();
                } else {
                    self.obj().begin_text_at(nx, ny);
                }
            }
            DrawTool::Select => {
                // A click that did not drag clears the selection
                if self.selection.borrow_mut().take().is_some() {
                    self.obj().queue_draw();
                    self.obj().emit_by_name::<()>("selection-changed", &[]);
                }
            }
            DrawTool::Move => {}
            DrawTool::Line
            | DrawTool::Arrow
            | DrawTool::Rectangle
            | DrawTool::RoundedRectangle
            | DrawTool::Ellipse => {}
        }
    }

    fn uses_stroke_overlay(&self, tool: DrawTool) -> bool {
        if tool == DrawTool::Eraser {
            return false;
        }
        let target_alpha = if tool == DrawTool::Highlight {
            0.35
        } else {
            self.color.borrow().alpha() as f64
        };
        target_alpha < 1.0 - f64::EPSILON
    }

    fn active_text_hit(&self, image_x: f64, image_y: f64, scale: f64) -> bool {
        let active = self.active_text.borrow();
        let Some(at) = active.as_ref() else {
            return false;
        };
        let image_width = self.image_size().map(|(w, _)| w).unwrap_or(1000.);
        let (_, (min_x, min_y, max_x, max_y)) = self.get_or_build_text_layout(at, image_width);
        let pad = 18.0 / scale.max(1e-3);
        image_x >= min_x - pad
            && image_x <= max_x + pad
            && image_y >= min_y - pad
            && image_y <= max_y + pad
    }

    fn handle_drag_begin(&self, x: f64, y: f64) {
        if self.active_text.borrow().is_none() {
            self.obj().grab_focus();
        }
        let tool = self.tool.get();
        if let Some(at_pos) = self.active_text.borrow().as_ref().map(|at| (at.x, at.y))
            && let Some((scale, ox, oy)) = self.fit()
        {
            let raw_ix = (x - ox) / scale;
            let raw_iy = (y - oy) / scale;
            if (tool == DrawTool::Text && self.widget_to_image(x, y).is_some())
                || self.active_text_hit(raw_ix, raw_iy, scale)
            {
                self.text_drag_start.set(Some(at_pos));
                self.obj().set_cursor_from_name(Some("grabbing"));
                return;
            }
        }
        let image_pt = self.widget_to_image(x, y).or_else(|| {
            if tool.is_shape() && self.fit().is_some() {
                self.clamped_image_point(x, y)
            } else {
                None
            }
        });
        let Some((image_x, image_y)) = image_pt else {
            if tool == DrawTool::Move && self.image_size().is_some() {
                self.pan_drag_start.set(self.pan.get());
                self.is_panning.set(true);
            }
            return;
        };

        if tool == DrawTool::Move {
            if let Some((sx0, sy0, sx1, sy1)) = *self.selection.borrow() {
                let (x0, y0, x1, y1) = normalized_selection((sx0, sy0, sx1, sy1));
                let (img_w, img_h) = self.image_size().unwrap_or((0., 0.));
                let x0 = x0.floor().clamp(0., img_w);
                let y0 = y0.floor().clamp(0., img_h);
                let x1 = x1.ceil().clamp(0., img_w);
                let y1 = y1.ceil().clamp(0., img_h);
                let w = (x1 - x0) as i32;
                let h = (y1 - y0) as i32;
                let in_selection =
                    image_x >= x0 && image_x <= x1 && image_y >= y0 && image_y <= y1;

                if in_selection && w > 0 && h > 0 {
                    // Defer lifting and push_undo until the pointer actually moves.
                    self.pending_move.set(Some((x0, y0, w, h)));
                    return;
                }
            }
            // If no selection or dragging outside selection, drag pans the view.
            if self.image_size().is_some() {
                self.pan_drag_start.set(self.pan.get());
                self.is_panning.set(true);
            }
            return;
        }

        match tool {
            DrawTool::Pencil | DrawTool::Brush | DrawTool::Highlight => {
                self.stroke_undo.borrow_mut().clear();
                self.stroke_tiles.borrow_mut().take();

                let grouped = self.uses_stroke_overlay(tool);
                let target_alpha = if tool == DrawTool::Highlight {
                    0.35
                } else {
                    self.color.borrow().alpha() as f64
                };
                self.stroke_overlay_grouped.set(grouped);
                self.stroke_overlay_alpha.set(target_alpha);
                self.stroke_tiles.replace(Some(StrokeTileOverlay {
                    tiles: HashMap::new(),
                    dirty_rect: None,
                }));

                self.draw_tile_segment(tool, (image_x, image_y), (image_x, image_y));
                self.obj().queue_draw();

                self.stroke.replace(Some(Stroke {
                    tool,
                    start_widget: (x, y),
                    last_image: (image_x, image_y),
                    moved: false,
                }));
            }
            DrawTool::Eraser => {
                self.stroke_undo.borrow_mut().clear();
                self.stroke_tiles.borrow_mut().take();

                let width = self.line_width.get();
                if self.segment_intersects_selection((image_x, image_y), (image_x, image_y), width)
                {
                    *self.cached_texture.borrow_mut() = None;
                    let dirty = Dirty::for_stroke(tool, width, (image_x, image_y), (image_x, image_y));
                    if let Some(surface) = self.surface.borrow_mut().as_mut() {
                        let snapshot = UndoSnapshot::capture(surface, dirty);
                        self.stroke_undo.borrow_mut().push(snapshot);
                    }
                    self.draw_segment(tool, (image_x, image_y), (image_x, image_y));
                    self.mark_changed();
                }

                self.stroke.replace(Some(Stroke {
                    tool,
                    start_widget: (x, y),
                    last_image: (image_x, image_y),
                    moved: false,
                }));
            }
            DrawTool::Line
            | DrawTool::Arrow
            | DrawTool::Rectangle
            | DrawTool::RoundedRectangle
            | DrawTool::Ellipse
            | DrawTool::Select => {
                self.preview.replace(Some(Preview {
                    tool,
                    start_widget: (x, y),
                    start_image: (image_x, image_y),
                    current_image: (image_x, image_y),
                }));
                self.obj().queue_draw();
            }
            _ => {}
        }
    }

    fn handle_drag_update(&self, offset_x: f64, offset_y: f64, shift: bool) {
        if let Some((start_x, start_y)) = self.text_drag_start.get() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let (img_w, img_h) = self.image_size().unwrap_or((1000., 1000.));
            if let Some(ref mut at) = *self.active_text.borrow_mut() {
                at.x = (start_x + offset_x / scale)
                    .round()
                    .clamp(-img_w * 0.5, (img_w - 8.).max(0.));
                at.y = (start_y + offset_y / scale)
                    .round()
                    .clamp(-img_h * 0.5, (img_h - 8.).max(0.));
            }
            self.obj().queue_draw();
            return;
        }
        if self.tool.get() == DrawTool::Move {
            if let Some((x0, y0, w, h)) = self.pending_move.get()
                && offset_x.hypot(offset_y) > 0.0
            {
                self.pending_move.set(None);
                let old_sel = *self.selection.borrow();
                let mut slot = self.surface.borrow_mut();
                if let Some(surface) = slot.as_mut()
                    && let Ok(float_surf) =
                        cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)
                {
                    let src_undo = UndoSnapshot::capture(
                        surface,
                        Dirty::Rect(x0, y0, x0 + w as f64, y0 + h as f64),
                    );
                    if let Ok(cr_float) = cairo::Context::new(&float_surf) {
                        let _ = cr_float.set_source_surface(&*surface, -x0, -y0);
                        let _ = cr_float.paint();
                    }
                    if let Ok(cr_main) = cairo::Context::new(&*surface) {
                        cr_main.rectangle(x0, y0, w as f64, h as f64);
                        cr_main.set_operator(cairo::Operator::Clear);
                        let _ = cr_main.fill();
                    }
                    surface.flush();
                    drop(slot);
                    self.invalidate_texture();
                    self.bump_generation();
                    self.floating_selection.replace(Some(FloatingSelection {
                        surface: float_surf,
                        start_pos: (x0, y0),
                        current_pos: (x0, y0),
                        width: w as f64,
                        height: h as f64,
                        src_undo,
                        orig_selection: old_sel,
                    }));
                }
            }

            let mut float_slot = self.floating_selection.borrow_mut();
            if let Some(float) = float_slot.as_mut() {
                let (scale, _, _) = self.fit().unwrap_or((1., 0., 0.));
                let nx = (float.start_pos.0 + offset_x / scale).round();
                let ny = (float.start_pos.1 + offset_y / scale).round();
                float.current_pos = (nx, ny);
                let new_sel = (nx, ny, nx + float.width, ny + float.height);
                drop(float_slot);
                self.selection.replace(Some(new_sel));
                self.obj().queue_draw();
                return;
            } else if self.is_panning.get() {
                let start = self.pan_drag_start.get();
                let new_pan = self.clamp_pan((start.0 + offset_x, start.1 + offset_y), self.zoom.get());
                self.pan.set(new_pan);
                self.obj().queue_draw();
                return;
            }
        }

        let current_preview = *self.preview.borrow();
        if let Some(mut preview) = current_preview {
            let widget_x = preview.start_widget.0 + offset_x;
            let widget_y = preview.start_widget.1 + offset_y;

            if let Some(mut point) = self.clamped_image_point(widget_x, widget_y) {
                if shift && let Some(bounds) = self.image_size() {
                    point = constrain_point(preview.tool, preview.start_image, point, bounds);
                }
                preview.current_image = point;
                self.preview.replace(Some(preview));
                self.obj().queue_draw();
            }
            return;
        }

        let Some(mut stroke) = *self.stroke.borrow() else {
            return;
        };

        let widget_x = stroke.start_widget.0 + offset_x;
        let widget_y = stroke.start_widget.1 + offset_y;

        if let Some(point) = self.clamped_image_point(widget_x, widget_y) {
            if self.stroke_tiles.borrow().is_some() {
                self.draw_tile_segment(stroke.tool, stroke.last_image, point);
            } else {
                let width = self.line_width.get();
                if self.segment_intersects_selection(stroke.last_image, point, width) {
                    *self.cached_texture.borrow_mut() = None;
                    let dirty = Dirty::for_stroke(stroke.tool, width, stroke.last_image, point);
                    if let Some(surface) = self.surface.borrow_mut().as_mut() {
                        let snapshot = UndoSnapshot::capture(surface, dirty);
                        self.stroke_undo.borrow_mut().push(snapshot);
                    }
                    self.draw_segment(stroke.tool, stroke.last_image, point);
                    self.changed.set(true);
                    self.bump_generation();
                }
            }
            stroke.last_image = point;
            stroke.moved = true;
            self.stroke.replace(Some(stroke));
            self.obj().queue_draw();
        }
    }

    fn handle_drag_end(&self, offset_x: f64, offset_y: f64, shift: bool) {
        if self.text_drag_start.take().is_some() {
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            if offset_x.hypot(offset_y) > 1.0 {
                self.suppress_click.set(true);
            }
            return;
        }
        if self.tool.get() == DrawTool::Move {
            self.pending_move.set(None);
            if self.finalize_floating_selection(true) {
                self.suppress_click.set(true);
            }
            if self.is_panning.get() {
                self.is_panning.set(false);
                self.suppress_click.set(true);
            }
            return;
        }

        let stroke = self.stroke.borrow_mut().take();
        let tiles_overlay = self.stroke_tiles.borrow_mut().take();

        if let Some(overlay) = tiles_overlay {
            if let Some((dx, dy, dw, dh)) = overlay.dirty_rect {
                self.push_undo(Dirty::Rect(
                    dx as f64,
                    dy as f64,
                    (dx + dw) as f64,
                    (dy + dh) as f64,
                ));
                let grouped = self.stroke_overlay_grouped.get();
                let alpha = self.stroke_overlay_alpha.get();
                let mut slot = self.surface.borrow_mut();
                if let Some(surface) = slot.as_mut() {
                    if let Ok(cr) = cairo::Context::new(&*surface) {
                        if let Some(sel) = *self.selection.borrow() {
                            let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                            cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                            cr.clip();
                        }
                        paint_stroke_tiles(&cr, &overlay, grouped, alpha, None);
                    }
                    surface.flush();
                } else {
                    self.history.borrow_mut().discard_last();
                }
                drop(slot);
                self.invalidate_texture();
                self.suppress_click.set(true);
                self.mark_changed();
            }
        } else {
            // Every segment captured during the drag becomes one undo step, so a
            // single Ctrl+Z removes the whole stroke.
            let segments = std::mem::take(&mut *self.stroke_undo.borrow_mut());
            if stroke.is_some_and(|s| s.tool == DrawTool::Eraser)
                && self.cached_texture.borrow().is_none()
            {
                self.rebuild_cached_texture();
            }
            if !segments.is_empty() {
                self.push_undo_pixels(UndoPixels::Segments(segments));
                self.suppress_click.set(true);
                self.mark_changed();
            }
        }

        let preview = self.preview.borrow_mut().take();
        if let Some(preview) = preview {
            let widget_x = preview.start_widget.0 + offset_x;
            let widget_y = preview.start_widget.1 + offset_y;
            let mut end = self
                .clamped_image_point(widget_x, widget_y)
                .unwrap_or(preview.current_image);
            if shift && let Some(bounds) = self.image_size() {
                end = constrain_point(preview.tool, preview.start_image, end, bounds);
            }

            if preview.tool == DrawTool::Select {
                let (x0, y0, x1, y1) =
                    normalized_selection((preview.start_image.0, preview.start_image.1, end.0, end.1));
                let changed = if x1 - x0 > 1. && y1 - y0 > 1. {
                    self.selection.replace(Some((x0, y0, x1, y1)));
                    true
                } else {
                    self.selection.borrow_mut().take().is_some()
                };
                self.suppress_click.set(true);
                self.obj().queue_draw();
                if changed {
                    self.obj().emit_by_name::<()>("selection-changed", &[]);
                }
                return;
            }

            if (end.0 - preview.start_image.0).abs() > 0.5
                || (end.1 - preview.start_image.1).abs() > 0.5
            {
                self.push_undo(shape_dirty(
                    preview.tool,
                    self.line_width.get(),
                    preview.start_image,
                    end,
                ));
                self.commit_shape(preview.tool, preview.start_image, end);
                self.suppress_click.set(true);
                self.mark_changed();
            }

            self.obj().queue_draw();
        }
    }

    fn point_in_selection(&self, x: f64, y: f64) -> bool {
        let Some((x0, y0, x1, y1)) = *self.selection.borrow() else {
            return true;
        };

        x >= x0.min(x1) && x <= x0.max(x1) && y >= y0.min(y1) && y <= y0.max(y1)
    }

    fn segment_intersects_selection(&self, from: (f64, f64), to: (f64, f64), width: f64) -> bool {
        let Some(sel) = *self.selection.borrow() else {
            return true;
        };
        let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
        let pad = (width / 2.0).ceil() + 2.0;
        let bx0 = from.0.min(to.0) - pad;
        let by0 = from.1.min(to.1) - pad;
        let bx1 = from.0.max(to.0) + pad;
        let by1 = from.1.max(to.1) + pad;
        bx1 >= sx0 && bx0 <= sx1 && by1 >= sy0 && by0 <= sy1
    }

    fn surface_color(&self) -> [f64; 4] {
        let color = self.color.borrow();
        [
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
            color.alpha() as f64,
        ]
    }

    fn draw_dot_direct(&self, tool: DrawTool, x: f64, y: f64) {
        self.draw_segment(tool, (x, y), (x, y));
    }

    fn draw_tile_segment(&self, tool: DrawTool, from: (f64, f64), to: (f64, f64)) {
        let Some((cw, ch)) = self
            .surface
            .borrow()
            .as_ref()
            .map(|s| (s.width(), s.height()))
        else {
            return;
        };
        if cw < 1 || ch < 1 {
            return;
        }

        let width = stroke_line_width(tool, self.line_width.get());
        let pad = (width / 2.0).ceil() + 2.0;
        let mut bx0 = ((from.0.min(to.0) - pad).floor() as i32).max(0);
        let mut by0 = ((from.1.min(to.1) - pad).floor() as i32).max(0);
        let mut bx1 = ((from.0.max(to.0) + pad).ceil() as i32).min(cw);
        let mut by1 = ((from.1.max(to.1) + pad).ceil() as i32).min(ch);

        let selection = *self.selection.borrow();
        if let Some(sel) = selection {
            let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
            bx0 = bx0.max(sx0.floor() as i32);
            by0 = by0.max(sy0.floor() as i32);
            bx1 = bx1.min(sx1.ceil() as i32);
            by1 = by1.min(sy1.ceil() as i32);
        }

        if bx1 <= bx0 || by1 <= by0 {
            return;
        }

        let [red, green, blue, alpha] = self.surface_color();
        let draw_alpha = if self.stroke_overlay_grouped.get() {
            1.0
        } else {
            alpha
        };

        let mut overlay_slot = self.stroke_tiles.borrow_mut();
        let Some(overlay) = overlay_slot.as_mut() else {
            return;
        };

        let seg_rect = (bx0, by0, bx1 - bx0, by1 - by0);
        overlay.dirty_rect = Some(match overlay.dirty_rect {
            Some((dx, dy, dw, dh)) => {
                let rx = dx.min(seg_rect.0);
                let ry = dy.min(seg_rect.1);
                let rx1 = (dx + dw).max(seg_rect.0 + seg_rect.2);
                let ry1 = (dy + dh).max(seg_rect.1 + seg_rect.3);
                (rx, ry, rx1 - rx, ry1 - ry)
            }
            None => seg_rect,
        });

        let tx0 = bx0.div_euclid(STROKE_TILE_SIZE);
        let ty0 = by0.div_euclid(STROKE_TILE_SIZE);
        let tx1 = (bx1 - 1).div_euclid(STROKE_TILE_SIZE);
        let ty1 = (by1 - 1).div_euclid(STROKE_TILE_SIZE);

        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let tile = match overlay.tiles.entry((tx, ty)) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let Ok(surf) = cairo::ImageSurface::create(
                            cairo::Format::ARgb32,
                            STROKE_TILE_SIZE,
                            STROKE_TILE_SIZE,
                        ) else {
                            continue;
                        };
                        entry.insert(surf)
                    }
                };
                let Ok(cr) = cairo::Context::new(&*tile) else {
                    continue;
                };
                cr.translate(
                    -(tx * STROKE_TILE_SIZE) as f64,
                    -(ty * STROKE_TILE_SIZE) as f64,
                );
                if let Some(sel) = selection {
                    let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                    cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                    cr.clip();
                }
                cr.set_line_cap(cairo::LineCap::Round);
                cr.set_line_join(cairo::LineJoin::Round);
                cr.set_line_width(width);
                cr.set_operator(cairo::Operator::Over);
                cr.set_source_rgba(red, green, blue, draw_alpha);
                cr.move_to(from.0, from.1);
                cr.line_to(to.0, to.1);
                let _ = cr.stroke();
                drop(cr);
                tile.flush();
            }
        }
    }

    fn draw_segment(&self, tool: DrawTool, from: (f64, f64), to: (f64, f64)) {
        let mut slot = self.surface.borrow_mut();
        let Some(surface) = slot.as_mut() else {
            return;
        };
        let Ok(cr) = cairo::Context::new(&*surface) else {
            return;
        };

        if let Some(sel) = *self.selection.borrow() {
            let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
            cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
            cr.clip();
        }

        let [red, green, blue, alpha] = self.surface_color();
        let width = self.line_width.get();

        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_width(stroke_line_width(tool, width));

        match tool {
            DrawTool::Eraser => {
                cr.set_operator(cairo::Operator::Clear);
            }
            DrawTool::Highlight => {
                cr.set_source_rgba(red, green, blue, 0.35);
            }
            _ => {
                cr.set_source_rgba(red, green, blue, alpha);
            }
        }

        cr.move_to(from.0, from.1);
        cr.line_to(to.0, to.1);
        let _ = cr.stroke();
        drop(cr);
        surface.flush();
        drop(slot);
        self.invalidate_texture();
    }

    fn commit_shape(&self, tool: DrawTool, start: (f64, f64), end: (f64, f64)) {
        let mut slot = self.surface.borrow_mut();
        let Some(surface) = slot.as_mut() else {
            return;
        };
        let Ok(cr) = cairo::Context::new(&*surface) else {
            return;
        };

        if let Some(sel) = *self.selection.borrow() {
            let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
            cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
            cr.clip();
        }

        let [red, green, blue, alpha] = self.surface_color();
        let width = self.line_width.get();
        let fill_shape = self.fill_shape.get();

        paint_shape(&cr, tool, start, end, width, [red, green, blue, alpha], fill_shape);
        drop(cr);
        surface.flush();
        drop(slot);
        self.invalidate_texture();
    }

    fn bucket_fill(&self, x: f64, y: f64, color: gdk::RGBA) -> bool {
        let selection = *self.selection.borrow();
        let new_pixel = rgba_to_premultiplied_bgra(color);

        let snapshot = {
            let mut slot = self.surface.borrow_mut();
            let Some(surface) = slot.as_mut() else {
                return false;
            };
            surface.flush();
            let width = surface.width().max(0) as usize;
            let height = surface.height().max(0) as usize;
            let stride = surface.stride().max(0) as usize;
            if width == 0 || height == 0 {
                return false;
            }

            let px = (x.floor().max(0.) as usize).min(width - 1);
            let py = (y.floor().max(0.) as usize).min(height - 1);

            let bounds = selection.map(|sel| {
                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                let min_x = (sx0.floor().max(0.) as usize).min(width);
                let min_y = (sy0.floor().max(0.) as usize).min(height);
                let max_x = (sx1.ceil().max(0.) as usize).min(width);
                let max_y = (sy1.ceil().max(0.) as usize).min(height);
                (min_x, min_y, max_x, max_y)
            });

            if let Some((min_x, min_y, max_x, max_y)) = bounds
                && (px < min_x || px >= max_x || py < min_y || py >= max_y)
            {
                return false;
            }

            let Some((spans, (min_bx, min_by, max_bx, max_by))) = ({
                let Ok(data) = surface.data() else {
                    return false;
                };
                collect_flood_fill(&data, width, height, stride, px, py, new_pixel, bounds)
            }) else {
                return false;
            };

            let dirty = Dirty::Rect(
                min_bx as f64,
                min_by as f64,
                (max_bx + 1) as f64,
                (max_by + 1) as f64,
            );
            let snapshot = UndoSnapshot::capture(surface, dirty);

            let Ok(mut data) = surface.data() else {
                return false;
            };
            apply_flood_fill_spans(&mut data, stride, &spans, new_pixel);
            drop(data);
            surface.mark_dirty();
            snapshot
        };

        self.push_undo_pixels(UndoPixels::Snapshot(snapshot));
        self.invalidate_texture();
        true
    }

    fn pick_color(&self, x: f64, y: f64) -> Option<gdk::RGBA> {
        let mut slot = self.surface.borrow_mut();
        let surface = slot.as_mut()?;
        surface.flush();
        let width = surface.width().max(0) as usize;
        let height = surface.height().max(0) as usize;
        let stride = surface.stride().max(0) as usize;
        if width == 0 || height == 0 {
            return None;
        }

        let x = (x.floor().max(0.) as usize).min(width - 1);
        let y = (y.floor().max(0.) as usize).min(height - 1);

        let data = surface.data().ok()?;
        let index = y * stride + x * 4;
        if index + 4 > data.len() {
            return None;
        }
        let blue = data[index] as f64 / 255.;
        let green = data[index + 1] as f64 / 255.;
        let red = data[index + 2] as f64 / 255.;
        let alpha = data[index + 3] as f64 / 255.;

        let (red, green, blue) = if alpha > 0. {
            (
                (red / alpha).min(1.),
                (green / alpha).min(1.),
                (blue / alpha).min(1.),
            )
        } else {
            (0., 0., 0.)
        };

        Some(gdk::RGBA::new(
            red as f32,
            green as f32,
            blue as f32,
            alpha as f32,
        ))
    }
}

fn tool_cursor(tool: DrawTool) -> &'static str {
    match tool {
        DrawTool::Text => "text",
        DrawTool::Picker => "cell",
        DrawTool::Move => "move",
        _ => "crosshair",
    }
}

fn configure_text_layout(
    layout: &pango::Layout,
    at: &ActiveText,
    display_text: &str,
    image_width: f64,
) -> (f64, f64, f64, f64) {
    layout.set_text(display_text);

    let mut font = pango::FontDescription::new();
    font.set_family(&at.family);
    font.set_absolute_size(at.font_size * pango::SCALE as f64);
    if at.bold {
        font.set_weight(pango::Weight::Bold);
    }
    if at.italic {
        font.set_style(pango::Style::Italic);
    }
    layout.set_font_description(Some(&font));

    if at.wrap {
        let wrap_width = (image_width - at.x)
            .max(at.font_size.max(64.).min(image_width))
            .max(1.);
        layout.set_width((wrap_width * pango::SCALE as f64) as i32);
        layout.set_wrap(pango::WrapMode::WordChar);
    } else {
        layout.set_width(-1);
    }

    let (ink, logical) = layout.pixel_extents();
    let rel_min_x = (ink.x().min(logical.x()) as f64) - 2.;
    let rel_min_y = (ink.y().min(logical.y()) as f64) - 2.;
    let rel_max_x = ((ink.x() + ink.width()).max(logical.x() + logical.width()) as f64) + 2.;
    let rel_max_y = ((ink.y() + ink.height()).max(logical.y() + logical.height()) as f64) + 2.;
    (rel_min_x, rel_min_y, rel_max_x, rel_max_y)
}

fn build_memory_texture_from_surface(surface: &mut cairo::ImageSurface) -> Option<gdk::MemoryTexture> {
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

fn paint_stroke_tiles(
    cr: &cairo::Context,
    overlay: &StrokeTileOverlay,
    grouped: bool,
    alpha: f64,
    visible_image_rect: Option<(f64, f64, f64, f64)>,
) {
    let tile_range = visible_image_rect.map(|(vx0, vy0, vx1, vy1)| {
        let tx0 = (vx0.floor() as i32).div_euclid(STROKE_TILE_SIZE);
        let ty0 = (vy0.floor() as i32).div_euclid(STROKE_TILE_SIZE);
        let tx1 = (vx1.ceil() as i32).div_euclid(STROKE_TILE_SIZE);
        let ty1 = (vy1.ceil() as i32).div_euclid(STROKE_TILE_SIZE);
        (tx0, ty0, tx1, ty1)
    });

    let paint_tiles = |cr: &cairo::Context| {
        for (&(tx, ty), tile) in &overlay.tiles {
            if let Some((tx0, ty0, tx1, ty1)) = tile_range
                && (tx < tx0 || tx > tx1 || ty < ty0 || ty > ty1)
            {
                continue;
            }
            let _ = cr.set_source_surface(
                tile,
                (tx * STROKE_TILE_SIZE) as f64,
                (ty * STROKE_TILE_SIZE) as f64,
            );
            let _ = cr.paint();
        }
    };

    if grouped {
        cr.push_group();
        paint_tiles(cr);
        if cr.pop_group_to_source().is_ok() {
            cr.set_operator(cairo::Operator::Over);
            let _ = cr.paint_with_alpha(alpha);
        }
    } else {
        cr.set_operator(cairo::Operator::Over);
        paint_tiles(cr);
    }
}

fn crop_surface(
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

fn rotate_surface_90(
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

fn flip_surface_horizontal(surface: &mut cairo::ImageSurface) -> bool {
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return false;
    }
    let stride = surface.stride().max(0) as usize;
    let Some(row_bytes) = (w as usize).checked_mul(4) else {
        return false;
    };
    if stride < row_bytes {
        return false;
    }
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

fn flip_surface_vertical(surface: &mut cairo::ImageSurface) -> bool {
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return false;
    }
    let stride = surface.stride().max(0) as usize;
    let Some(row_bytes) = (w as usize).checked_mul(4) else {
        return false;
    };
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

fn render_cropped_surface(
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

fn encode_cropped_png(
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

fn compute_paste_placement(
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

fn prepare_paste_pixbuf(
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

fn paste_pixbuf_onto_surface(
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

fn checkerboard_tile_texture(is_dark: bool) -> Option<gdk::MemoryTexture> {
    const CELL: usize = 12;
    const SIZE: usize = CELL * 2;

    thread_local! {
        /// 2×2 cell tiles (light, dark), built once and reused for GPU `push_repeat`.
        static TILES: std::cell::RefCell<(Option<gdk::MemoryTexture>, Option<gdk::MemoryTexture>)> =
            const { std::cell::RefCell::new((None, None)) };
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

fn draw_selection(cr: &cairo::Context, start: &(f64, f64), end: &(f64, f64), scale: f64) {
    let (x0, y0, x1, y1) = normalized_selection((start.0, start.1, end.0, end.1));
    let inv = if scale > 0. && scale.is_finite() {
        1. / scale
    } else {
        1.
    };

    cr.set_line_width(inv);
    cr.set_dash(&[6. * inv, 4. * inv], 0.);

    cr.set_source_rgba(0., 0., 0., 0.8);
    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
    let _ = cr.stroke();

    cr.set_dash(&[6. * inv, 4. * inv], 6. * inv);
    cr.set_source_rgba(1., 1., 1., 0.9);
    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
    let _ = cr.stroke();

    cr.set_dash(&[], 0.);
}

fn normalized_selection((x0, y0, x1, y1): (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

fn constrain_point(
    tool: DrawTool,
    start: (f64, f64),
    end: (f64, f64),
    bounds: (f64, f64),
) -> (f64, f64) {
    match tool {
        DrawTool::Rectangle
        | DrawTool::RoundedRectangle
        | DrawTool::Ellipse
        | DrawTool::Select => {
            let dx = end.0 - start.0;
            let dy = end.1 - start.1;
            let max_x = if dx >= 0. { bounds.0 - start.0 } else { start.0 };
            let max_y = if dy >= 0. { bounds.1 - start.1 } else { start.1 };
            let side = dx.abs().max(dy.abs()).min(max_x).min(max_y);
            let sx = if dx >= 0. { 1. } else { -1. };
            let sy = if dy >= 0. { 1. } else { -1. };
            (start.0 + sx * side, start.1 + sy * side)
        }
        DrawTool::Line | DrawTool::Arrow => {
            let dx = end.0 - start.0;
            let dy = end.1 - start.1;
            let len = dx.hypot(dy);
            if len < 1e-6 {
                return end;
            }
            let step = std::f64::consts::FRAC_PI_4;
            let angle = (dy.atan2(dx) / step).round() * step;
            let cos = angle.cos();
            let sin = angle.sin();
            let max_x = if cos > 1e-6 {
                (bounds.0 - start.0) / cos
            } else if cos < -1e-6 {
                -start.0 / cos
            } else {
                f64::INFINITY
            };
            let max_y = if sin > 1e-6 {
                (bounds.1 - start.1) / sin
            } else if sin < -1e-6 {
                -start.1 / sin
            } else {
                f64::INFINITY
            };
            let clamped_len = len.min(max_x.max(0.)).min(max_y.max(0.));
            (
                (start.0 + clamped_len * cos).clamp(0., bounds.0),
                (start.1 + clamped_len * sin).clamp(0., bounds.1),
            )
        }
        _ => end,
    }
}

/// Turn an image-space rectangle into an undo region.
fn dirty_rect((x0, y0, x1, y1): (f64, f64, f64, f64)) -> Dirty {
    let (x0, y0, x1, y1) = normalized_selection((x0, y0, x1, y1));
    Dirty::Rect(x0, y0, x1, y1)
}

/// Region a drag-created shape can touch, including its stroke width and the
/// arrow head, which sticks out beyond the drag itself.
fn shape_dirty(tool: DrawTool, line_width: f64, start: (f64, f64), end: (f64, f64)) -> Dirty {
    let margin = match tool {
        DrawTool::Arrow => {
            let head = (line_width * 4.).clamp(8., 64.);
            head + line_width / 2. + 2.
        }
        _ => line_width / 2. + 2.,
    };

    Dirty::Rect(
        start.0.min(end.0) - margin,
        start.1.min(end.1) - margin,
        start.0.max(end.0) + margin,
        start.1.max(end.1) + margin,
    )
}

/// Stroke width actually painted for a tool, in image pixels.
fn stroke_line_width(tool: DrawTool, line_width: f64) -> f64 {
    match tool {
        DrawTool::Pencil => 1.5,
        DrawTool::Highlight => line_width * 2.,
        _ => line_width,
    }
}

/// Return the pixel margin required outside a selection for `filter`.
fn filter_margin(filter: DrawFilter) -> i64 {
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
struct ImageRegion {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
    inner: (usize, usize, usize, usize),
    data: Vec<u8>,
}

/// Run one filter over an isolated copy of the affected rectangle.
///
/// This runs on a worker thread and owns its pixels outright, so a filter can
/// take as long as it needs without freezing the window.
fn filter_pixels(filter: DrawFilter, region: &mut ImageRegion) {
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
        DrawFilter::Grayscale
        | DrawFilter::Invert
        | DrawFilter::Saturation(_)
        | DrawFilter::Brightness(_)
        | DrawFilter::Contrast(_) => {
            for y in top..bottom {
                for x in left..right {
                    let offset = y * stride + x * 4;
                    let alpha = data[offset + 3];
                    if alpha == 0 {
                        data[offset..offset + 4].fill(0);
                        continue;
                    }

                    let (red, green, blue) = if alpha == 255 {
                        (
                            data[offset + 2] as f64,
                            data[offset + 1] as f64,
                            data[offset] as f64,
                        )
                    } else {
                        let a_f = alpha as f64 / 255.;
                        (
                            (data[offset + 2] as f64 / a_f).clamp(0., 255.),
                            (data[offset + 1] as f64 / a_f).clamp(0., 255.),
                            (data[offset] as f64 / a_f).clamp(0., 255.),
                        )
                    };

                    let (out_r, out_g, out_b) = match filter {
                        DrawFilter::Grayscale => {
                            let luma = 0.299 * red + 0.587 * green + 0.114 * blue;
                            (luma, luma, luma)
                        }
                        DrawFilter::Invert => (255. - red, 255. - green, 255. - blue),
                        DrawFilter::Saturation(amount) => {
                            let luma = 0.299 * red + 0.587 * green + 0.114 * blue;
                            (
                                luma + (red - luma) * (1. + amount),
                                luma + (green - luma) * (1. + amount),
                                luma + (blue - luma) * (1. + amount),
                            )
                        }
                        DrawFilter::Brightness(amount) => {
                            let delta = amount * 255.;
                            (red + delta, green + delta, blue + delta)
                        }
                        DrawFilter::Contrast(amount) => {
                            let factor = 1. + amount;
                            (
                                127.5 + (red - 127.5) * factor,
                                127.5 + (green - 127.5) * factor,
                                127.5 + (blue - 127.5) * factor,
                            )
                        }
                        _ => unreachable!(),
                    };

                    if alpha == 255 {
                        data[offset] = out_b.clamp(0., 255.) as u8;
                        data[offset + 1] = out_g.clamp(0., 255.) as u8;
                        data[offset + 2] = out_r.clamp(0., 255.) as u8;
                    } else {
                        let a_f = alpha as f64 / 255.;
                        let premul = |c: f64| -> u8 { ((c.clamp(0., 255.) * a_f) as u8).min(alpha) };
                        data[offset] = premul(out_b);
                        data[offset + 1] = premul(out_g);
                        data[offset + 2] = premul(out_r);
                    }
                }
            }
        }
        DrawFilter::Pixelate(block) => {
            let block = block.max(1) as usize;
            let mut y = top;
            while y < bottom {
                let end_y = (y + block).min(bottom);
                let mut x = left;
                while x < right {
                    let end_x = (x + block).min(right);
                    let mut sums = [0u32; 4];
                    let mut samples = 0u32;

                    for sample_y in y..end_y {
                        for sample_x in x..end_x {
                            let offset = sample_y * stride + sample_x * 4;
                            for (index, sum) in sums.iter_mut().enumerate() {
                                *sum += data[offset + index] as u32;
                            }
                            samples += 1;
                        }
                    }

                    if samples > 0 {
                        let avg = sums.map(|sum| sum.checked_div(samples).unwrap_or(0) as u8);
                        for sample_y in y..end_y {
                            for sample_x in x..end_x {
                                let offset = sample_y * stride + sample_x * 4;
                                data[offset..offset + 4].copy_from_slice(&avg);
                            }
                        }
                    }

                    x = end_x;
                }
                y = end_y;
            }
        }
        DrawFilter::Blur(radius) => {
            // Strip-wise 2-pass separable sliding-window integer box blur:
            // holds only (STRIP_ROWS + 2 * r) * inner_w pixels in `horiz`.
            const STRIP_ROWS: usize = 256;
            let radius = radius.clamp(1, 32) as usize;
            let inner_w = right - left;
            let max_h_rows = (bottom - top).min(STRIP_ROWS) + 2 * radius;
            let mut horiz: Vec<[u8; 4]> = Vec::with_capacity(max_h_rows * inner_w);
            let mut prev_h_top = 0usize;
            let mut prev_h_bottom = 0usize;
            let mut has_prev = false;

            let mut strip_top = top;
            while strip_top < bottom {
                let strip_bottom = (strip_top + STRIP_ROWS).min(bottom);
                let h_top = strip_top.saturating_sub(radius);
                let h_bottom = (strip_bottom + radius).min(height);
                let h_rows = h_bottom - h_top;

                let new_h_start = if has_prev && h_top < prev_h_bottom {
                    let reuse_start = (h_top - prev_h_top) * inner_w;
                    let reuse_end = (prev_h_bottom - prev_h_top) * inner_w;
                    horiz.copy_within(reuse_start..reuse_end, 0);
                    horiz.resize(h_rows * inner_w, [0; 4]);
                    prev_h_bottom
                } else {
                    horiz.clear();
                    horiz.resize(h_rows * inner_w, [0; 4]);
                    h_top
                };

                for y in new_h_start..h_bottom {
                    let wx0 = left.saturating_sub(radius);
                    let wx1 = (left + radius + 1).min(width);
                    let mut sum = [0u32; 4];
                    for sx in wx0..wx1 {
                        let off = y * stride + sx * 4;
                        for c in 0..4 {
                            sum[c] += data[off + c] as u32;
                        }
                    }
                    let mut count = (wx1 - wx0) as u32;
                    let row_out = (y - h_top) * inner_w;
                    for c in 0..4 {
                        horiz[row_out][c] = ((sum[c] + count / 2) / count.max(1)).min(255) as u8;
                    }

                    for x in (left + 1)..right {
                        if x > radius {
                            let rem_x = x - radius - 1;
                            let off = y * stride + rem_x * 4;
                            for c in 0..4 {
                                sum[c] -= data[off + c] as u32;
                            }
                            count -= 1;
                        }
                        if x + radius < width {
                            let add_x = x + radius;
                            let off = y * stride + add_x * 4;
                            for c in 0..4 {
                                sum[c] += data[off + c] as u32;
                            }
                            count += 1;
                        }
                        let out_idx = row_out + (x - left);
                        for c in 0..4 {
                            horiz[out_idx][c] = ((sum[c] + count / 2) / count.max(1)).min(255) as u8;
                        }
                    }
                }

                for x in left..right {
                    let col = x - left;
                    let wy0 = strip_top.saturating_sub(radius);
                    let wy1 = (strip_top + radius + 1).min(height);
                    let mut sum = [0u32; 4];
                    for sy in wy0..wy1 {
                        let idx = (sy - h_top) * inner_w + col;
                        for c in 0..4 {
                            sum[c] += horiz[idx][c] as u32;
                        }
                    }
                    let mut count = (wy1 - wy0) as u32;
                    let out_off = strip_top * stride + x * 4;
                    for c in 0..4 {
                        data[out_off + c] = ((sum[c] + count / 2) / count.max(1)).min(255) as u8;
                    }

                    for y in (strip_top + 1)..strip_bottom {
                        if y > radius {
                            let rem_y = y - radius - 1;
                            let idx = (rem_y - h_top) * inner_w + col;
                            for c in 0..4 {
                                sum[c] -= horiz[idx][c] as u32;
                            }
                            count -= 1;
                        }
                        if y + radius < height {
                            let add_y = y + radius;
                            let idx = (add_y - h_top) * inner_w + col;
                            for c in 0..4 {
                                sum[c] += horiz[idx][c] as u32;
                            }
                            count += 1;
                        }
                        let out_off = y * stride + x * 4;
                        for c in 0..4 {
                            data[out_off + c] = ((sum[c] + count / 2) / count.max(1)).min(255) as u8;
                        }
                    }
                }

                prev_h_top = h_top;
                prev_h_bottom = h_bottom;
                has_prev = true;
                strip_top = strip_bottom;
            }
        }
        DrawFilter::Sharpen(amount) => {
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
                            for index in 0..3 {
                                sums[index] += ring[offset + index] as u32;
                            }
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
                        data[out_off + index] =
                            (value + (value - blurred) * amount).clamp(0., alpha) as u8;
                    }
                }
            }
        }
    }
}

fn paint_shape(
    cr: &cairo::Context,
    tool: DrawTool,
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    color: [f64; 4],
    fill_shape: bool,
) {
    let [red, green, blue, alpha] = color;
    let has_fill = (fill_shape
        && matches!(
            tool,
            DrawTool::Rectangle | DrawTool::RoundedRectangle | DrawTool::Ellipse
        ))
        || tool == DrawTool::Arrow;

    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_width(width);

    if has_fill && alpha < 1.0 - f64::EPSILON {
        cr.push_group();
        cr.set_source_rgba(red, green, blue, 1.0);
        if !shape_path(cr, tool, start, end, width) {
            let _ = cr.pop_group_to_source();
            return;
        }
        let _ = cr.fill_preserve();
        let _ = cr.stroke();
        if cr.pop_group_to_source().is_ok() {
            let _ = cr.paint_with_alpha(alpha);
        }
    } else {
        cr.set_source_rgba(red, green, blue, alpha);
        if !shape_path(cr, tool, start, end, width) {
            return;
        }
        if has_fill {
            let _ = cr.fill_preserve();
        }
        let _ = cr.stroke();
    }
}

/// Build the Cairo path for a drag-created shape. Returns `false` when the
/// tool is not a shape.
fn shape_path(
    cr: &cairo::Context,
    tool: DrawTool,
    start: (f64, f64),
    end: (f64, f64),
    line_width: f64,
) -> bool {
    let (x0, y0) = start;
    let (x1, y1) = end;

    match tool {
        DrawTool::Line => {
            cr.move_to(x0, y0);
            cr.line_to(x1, y1);
        }
        DrawTool::Arrow => arrow_path(cr, start, end, line_width),
        DrawTool::Rectangle => {
            cr.rectangle(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs());
        }
        DrawTool::RoundedRectangle => rounded_rect_path(cr, x0, y0, x1, y1, line_width),
        DrawTool::Ellipse => ellipse_path(cr, x0, y0, x1, y1),
        _ => return false,
    }

    true
}

/// A line from `start` to `end` with a filled triangular head at `end`.
///
/// The head is sized from the stroke width but never smaller than a few
/// pixels, so even a 1 px arrow stays visible when marking up a screenshot.
fn arrow_path(cr: &cairo::Context, start: (f64, f64), end: (f64, f64), line_width: f64) {
    let (x0, y0) = start;
    let (x1, y1) = end;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let length = dx.hypot(dy);

    if length < 0.5 {
        return;
    }

    let head = (line_width * 4.).clamp(8., 64.).min(length);
    let angle = dy.atan2(dx);
    let spread = std::f64::consts::PI / 7.;

    // Stop the shaft where the head begins so the join stays clean.
    let shaft_x = x1 - head * 0.85 * angle.cos();
    let shaft_y = y1 - head * 0.85 * angle.sin();

    cr.move_to(x0, y0);
    cr.line_to(shaft_x, shaft_y);

    let left = (
        x1 - head * (angle - spread).cos(),
        y1 - head * (angle - spread).sin(),
    );
    let right = (
        x1 - head * (angle + spread).cos(),
        y1 - head * (angle + spread).sin(),
    );

    cr.move_to(x1, y1);
    cr.line_to(left.0, left.1);
    cr.line_to(right.0, right.1);
    cr.close_path();
}

fn rounded_rect_path(cr: &cairo::Context, x0: f64, y0: f64, x1: f64, y1: f64, line_width: f64) {
    let left = x0.min(x1);
    let top = y0.min(y1);
    let width = (x1 - x0).abs();
    let height = (y1 - y0).abs();
    let radius = (line_width * 3.)
        .clamp(6., 48.)
        .min(width / 2.)
        .min(height / 2.);

    if radius <= 0.5 {
        cr.rectangle(left, top, width, height);
        return;
    }

    const KAPPA: f64 = 0.552_284_749_8;
    let r = radius;
    let right = left + width;
    let bottom = top + height;

    cr.new_sub_path();
    cr.move_to(left + r, top);
    cr.line_to(right - r, top);
    cr.curve_to(
        right - r + KAPPA * r,
        top,
        right,
        top + r - KAPPA * r,
        right,
        top + r,
    );
    cr.line_to(right, bottom - r);
    cr.curve_to(
        right,
        bottom - r + KAPPA * r,
        right - r + KAPPA * r,
        bottom,
        right - r,
        bottom,
    );
    cr.line_to(left + r, bottom);
    cr.curve_to(
        left + r - KAPPA * r,
        bottom,
        left,
        bottom - r + KAPPA * r,
        left,
        bottom - r,
    );
    cr.line_to(left, top + r);
    cr.curve_to(
        left,
        top + r - KAPPA * r,
        left + r - KAPPA * r,
        top,
        left + r,
        top,
    );
    cr.close_path();
}

fn draw_preview(
    cr: &cairo::Context,
    preview: &Preview,
    color: &gdk::RGBA,
    width: f64,
    fill_shape: bool,
    selection: Option<(f64, f64, f64, f64)>,
) {
    let _ = cr.save();
    if let Some(sel) = selection {
        let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
        cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
        cr.clip();
    }

    paint_shape(
        cr,
        preview.tool,
        preview.start_image,
        preview.current_image,
        width,
        [
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
            color.alpha() as f64,
        ],
        fill_shape,
    );
    let _ = cr.restore();
}

fn ellipse_path(cr: &cairo::Context, x0: f64, y0: f64, x1: f64, y1: f64) {
    const KAPPA: f64 = 0.552_284_749_8;

    let center_x = (x0 + x1) / 2.;
    let center_y = (y0 + y1) / 2.;
    let radius_x = (x1 - x0).abs() / 2.;
    let radius_y = (y1 - y0).abs() / 2.;

    cr.new_sub_path();
    cr.move_to(center_x + radius_x, center_y);
    cr.curve_to(
        center_x + radius_x,
        center_y + KAPPA * radius_y,
        center_x + KAPPA * radius_x,
        center_y + radius_y,
        center_x,
        center_y + radius_y,
    );
    cr.curve_to(
        center_x - KAPPA * radius_x,
        center_y + radius_y,
        center_x - radius_x,
        center_y + KAPPA * radius_y,
        center_x - radius_x,
        center_y,
    );
    cr.curve_to(
        center_x - radius_x,
        center_y - KAPPA * radius_y,
        center_x - KAPPA * radius_x,
        center_y - radius_y,
        center_x,
        center_y - radius_y,
    );
    cr.curve_to(
        center_x + KAPPA * radius_x,
        center_y - radius_y,
        center_x + radius_x,
        center_y - KAPPA * radius_y,
        center_x + radius_x,
        center_y,
    );
    cr.close_path();
}

fn rgba_to_premultiplied_bgra(color: gdk::RGBA) -> [u8; 4] {
    let r = (color.red() as f64).clamp(0., 1.);
    let g = (color.green() as f64).clamp(0., 1.);
    let b = (color.blue() as f64).clamp(0., 1.);
    let a = (color.alpha() as f64).clamp(0., 1.);
    let alpha = (a * 255.).round() as u8;
    [
        ((b * a * 255.).round() as u8).min(alpha),
        ((g * a * 255.).round() as u8).min(alpha),
        ((r * a * 255.).round() as u8).min(alpha),
        alpha,
    ]
}

fn unpremultiply_pixel(pixel: [u8; 4]) -> [u8; 4] {
    let a = pixel[3] as u32;
    let unpremul = |c: u8| {
        (c as u32 * 255 + a / 2)
            .checked_div(a)
            .map_or(0, |v| v.min(255) as u8)
    };
    [
        unpremul(pixel[0]),
        unpremul(pixel[1]),
        unpremul(pixel[2]),
        pixel[3],
    ]
}

fn pixel_matches(
    pixel: [u8; 4],
    target: [u8; 4],
    target_straight: [u8; 4],
    tolerance: u8,
) -> bool {
    if pixel == target {
        return true;
    }
    if pixel[3] == 255 && target[3] == 255 {
        return pixel[0].abs_diff(target[0]) <= tolerance
            && pixel[1].abs_diff(target[1]) <= tolerance
            && pixel[2].abs_diff(target[2]) <= tolerance;
    }
    if pixel[3].abs_diff(target[3]) > tolerance {
        return false;
    }
    if pixel[3] == 0 || target[3] == 0 {
        return true;
    }
    let straight = unpremultiply_pixel(pixel);
    straight[0].abs_diff(target_straight[0]) <= tolerance
        && straight[1].abs_diff(target_straight[1]) <= tolerance
        && straight[2].abs_diff(target_straight[2]) <= tolerance
}

struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn new(bits: usize) -> Self {
        Self {
            words: vec![0; bits.div_ceil(64)],
        }
    }

    #[inline]
    fn get(&self, idx: usize) -> bool {
        (self.words[idx >> 6] >> (idx & 63)) & 1 != 0
    }

    #[inline]
    fn set(&mut self, idx: usize) {
        self.words[idx >> 6] |= 1u64 << (idx & 63);
    }
}

type FloodFillResult = (Vec<(usize, usize, usize)>, (usize, usize, usize, usize));

#[allow(clippy::too_many_arguments)]
fn collect_flood_fill(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    start_x: usize,
    start_y: usize,
    new_pixel: [u8; 4],
    bounds: Option<(usize, usize, usize, usize)>,
) -> Option<FloodFillResult> {
    let (min_x, min_y, max_x, max_y) = bounds.unwrap_or((0, 0, width, height));
    let min_x = min_x.min(width);
    let max_x = max_x.min(width);
    let min_y = min_y.min(height);
    let max_y = max_y.min(height);

    if start_x < min_x || start_x >= max_x || start_y < min_y || start_y >= max_y {
        return None;
    }

    let index = start_y * stride + start_x * 4;
    if index + 4 > data.len() {
        return None;
    }
    let target = [data[index], data[index + 1], data[index + 2], data[index + 3]];
    if target == new_pixel {
        return None;
    }

    let target_straight = unpremultiply_pixel(target);
    let tolerance = 24u8;
    let region_w = max_x - min_x;
    let region_h = max_y - min_y;
    let total_pixels = region_w.checked_mul(region_h)?;

    let mut visited = BitSet::new(total_pixels);
    let mut stack = Vec::with_capacity(256);
    let mut spans = Vec::with_capacity(64);
    let mut bbox = (usize::MAX, usize::MAX, 0usize, 0usize);
    stack.push((start_x, start_y));

    let is_match = |x: usize, y: usize| -> bool {
        let idx = y * stride + x * 4;
        let pixel = [data[idx], data[idx + 1], data[idx + 2], data[idx + 3]];
        pixel_matches(pixel, target, target_straight, tolerance)
    };

    while let Some((x, y)) = stack.pop() {
        let vy = y - min_y;
        if visited.get(vy * region_w + (x - min_x)) || !is_match(x, y) {
            continue;
        }

        let mut span_left = x;
        while span_left > min_x
            && !visited.get(vy * region_w + (span_left - 1 - min_x))
            && is_match(span_left - 1, y)
        {
            span_left -= 1;
        }

        let mut span_right = x;
        while span_right + 1 < max_x
            && !visited.get(vy * region_w + (span_right + 1 - min_x))
            && is_match(span_right + 1, y)
        {
            span_right += 1;
        }

        spans.push((y, span_left, span_right));
        bbox.0 = bbox.0.min(span_left);
        bbox.1 = bbox.1.min(y);
        bbox.2 = bbox.2.max(span_right);
        bbox.3 = bbox.3.max(y);

        let mut above_added = false;
        let mut below_added = false;

        for cx in span_left..=span_right {
            visited.set(vy * region_w + (cx - min_x));

            if y > min_y {
                let ay = y - 1;
                let avis = (ay - min_y) * region_w + (cx - min_x);
                if !visited.get(avis) && is_match(cx, ay) {
                    if !above_added {
                        stack.push((cx, ay));
                        above_added = true;
                    }
                } else {
                    above_added = false;
                }
            }

            if y + 1 < max_y {
                let by = y + 1;
                let bvis = (by - min_y) * region_w + (cx - min_x);
                if !visited.get(bvis) && is_match(cx, by) {
                    if !below_added {
                        stack.push((cx, by));
                        below_added = true;
                    }
                } else {
                    below_added = false;
                }
            }
        }
    }

    (!spans.is_empty()).then_some((spans, bbox))
}

fn apply_flood_fill_spans(
    data: &mut [u8],
    stride: usize,
    spans: &[(usize, usize, usize)],
    new_pixel: [u8; 4],
) {
    for &(y, span_left, span_right) in spans {
        let row_start = y * stride + span_left * 4;
        let row_end = y * stride + (span_right + 1) * 4;
        for px in data[row_start..row_end].as_chunks_mut::<4>().0 {
            px.copy_from_slice(&new_pixel);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn flood_fill(
    data: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    start_x: usize,
    start_y: usize,
    new_pixel: [u8; 4],
    bounds: Option<(usize, usize, usize, usize)>,
) -> bool {
    let Some((spans, _)) =
        collect_flood_fill(data, width, height, stride, start_x, start_y, new_pixel, bounds)
    else {
        return false;
    };
    apply_flood_fill_spans(data, stride, &spans, new_pixel);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a region filled by `pixel`, with `inner` marking the sub rectangle
    /// the filter is allowed to modify.
    fn region(
        width: usize,
        height: usize,
        inner: (usize, usize, usize, usize),
        pixel: impl Fn(usize, usize) -> [u8; 4],
    ) -> ImageRegion {
        let mut data = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&pixel(x, y));
            }
        }
        ImageRegion {
            left: 0,
            top: 0,
            width,
            height,
            inner,
            data,
        }
    }

    fn pixel_at(region: &ImageRegion, x: usize, y: usize) -> [u8; 4] {
        let offset = (y * region.width + x) * 4;
        region.data[offset..offset + 4].try_into().unwrap()
    }

    fn make_surface(width: i32, height: i32, fill: impl Fn(i32, i32) -> [u8; 4]) -> cairo::ImageSurface {
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).unwrap();
        let stride = surface.stride().max(0) as usize;
        {
            let mut data = surface.data().unwrap();
            for y in 0..height {
                for x in 0..width {
                    let off = y as usize * stride + x as usize * 4;
                    data[off..off + 4].copy_from_slice(&fill(x, y));
                }
            }
        }
        surface.mark_dirty();
        surface
    }

    fn read_surface_pixel(surface: &mut cairo::ImageSurface, x: i32, y: i32) -> [u8; 4] {
        surface.flush();
        let stride = surface.stride().max(0) as usize;
        let data = surface.data().unwrap();
        let off = y as usize * stride + x as usize * 4;
        data[off..off + 4].try_into().unwrap()
    }

    /// Spatially uniform regions must survive the neighbourhood filters
    /// unchanged: blur, sharpen and pixelate have nothing to vary.
    #[test]
    fn uniform_region_is_unchanged() {
        for filter in [
            DrawFilter::Grayscale,
            DrawFilter::Saturation(0.5),
            DrawFilter::Pixelate(4),
            DrawFilter::Blur(2),
            DrawFilter::Sharpen(1.),
        ] {
            let mut area = region(6, 6, (0, 0, 6, 6), |_, _| [120, 120, 120, 255]);
            filter_pixels(filter, &mut area);
            assert_eq!(
                pixel_at(&area, 3, 3),
                [120, 120, 120, 255],
                "{filter:?} changed a uniform region"
            );
            assert_eq!(
                pixel_at(&area, 0, 0),
                [120, 120, 120, 255],
                "{filter:?} changed corner pixel of uniform region"
            );
        }

        // The point filters are checked with their exact arithmetic, which also
        // pins down the channel interpretation.
        let mut area = region(3, 3, (0, 0, 3, 3), |_, _| [120, 120, 120, 255]);
        filter_pixels(DrawFilter::Brightness(0.1), &mut area);
        assert_eq!(pixel_at(&area, 1, 1), [145, 145, 145, 255]);

        // 127.5 + (120 - 127.5) * 1.2 = 118.5, truncated to 118.
        let mut area = region(3, 3, (0, 0, 3, 3), |_, _| [120, 120, 120, 255]);
        filter_pixels(DrawFilter::Contrast(0.2), &mut area);
        assert_eq!(pixel_at(&area, 1, 1), [118, 118, 118, 255]);
    }

    /// Grayscale must use the luma weights, and invert must flip each channel.
    #[test]
    fn grayscale_and_invert_channels() {
        let mut area = region(2, 2, (0, 0, 2, 2), |_, _| [10, 20, 40, 255]);
        filter_pixels(DrawFilter::Grayscale, &mut area);
        // 0.299 * 40 + 0.587 * 20 + 0.114 * 10 = 24.74
        assert_eq!(pixel_at(&area, 0, 0), [24, 24, 24, 255]);

        let mut area = region(2, 2, (0, 0, 2, 2), |_, _| [10, 20, 40, 255]);
        // Region pixels are stored BGRA, so red is the third byte.
        filter_pixels(DrawFilter::Invert, &mut area);
        assert_eq!(pixel_at(&area, 0, 0), [255 - 10, 255 - 20, 255 - 40, 255]);
    }

    /// Filters must unpremultiply semi-transparent pixels, leave alpha==0
    /// untouched, and keep premultiplied channels <= alpha.
    #[test]
    fn filter_pixels_respects_premultiplied_alpha() {
        // Pure red at ~50% alpha: B=0, G=0, R=128, A=128.
        // Transparent pixel: [0, 0, 0, 0].
        let mut area = region(2, 2, (0, 0, 2, 2), |x, _| {
            if x == 0 { [0, 0, 128, 128] } else { [0, 0, 0, 0] }
        });
        filter_pixels(DrawFilter::Invert, &mut area);

        let semi = pixel_at(&area, 0, 0);
        assert_eq!(semi[3], 128);
        assert!(semi[0] <= semi[3] && semi[1] <= semi[3] && semi[2] <= semi[3]);
        // Inverted straight red (255,0,0) -> cyan (0,255,255), premul by 128/255 -> [128,128,0,128]
        assert_eq!(semi, [128, 128, 0, 128]);
        assert_eq!(pixel_at(&area, 1, 0), [0, 0, 0, 0]);

        // Brightness + Contrast + Saturation on semi-transparent must keep c <= alpha.
        for filter in [
            DrawFilter::Brightness(0.5),
            DrawFilter::Contrast(0.5),
            DrawFilter::Saturation(1.0),
            DrawFilter::Sharpen(1.0),
        ] {
            let mut area = region(3, 3, (0, 0, 3, 3), |x, _| {
                if x == 1 { [50, 100, 120, 128] } else { [0, 0, 0, 0] }
            });
            filter_pixels(filter, &mut area);
            for y in 0..3 {
                for x in 0..3 {
                    let p = pixel_at(&area, x, y);
                    assert!(
                        p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3],
                        "{filter:?} violated premultiplied invariant at ({x},{y}): {p:?}"
                    );
                }
            }
        }
    }

    /// The margin exists so blur can read real neighbours; the pixels outside
    /// `inner` must be left exactly as they were.
    #[test]
    fn filter_leaves_the_margin_untouched() {
        let mut area = region(8, 8, (2, 2, 6, 6), |x, y| {
            let value = if (x + y) % 2 == 0 { 0 } else { 240 };
            [value, value, value, 255]
        });
        let before = area.data.clone();

        filter_pixels(DrawFilter::Blur(1), &mut area);

        for y in 0..8 {
            for x in 0..8 {
                let inside = (2..6).contains(&x) && (2..6).contains(&y);
                let offset = (y * 8 + x) * 4;
                if inside {
                    assert_ne!(
                        area.data[offset..offset + 4],
                        before[offset..offset + 4],
                        "blur left the inner pixel at ({x}, {y}) unchanged"
                    );
                } else {
                    assert_eq!(
                        area.data[offset..offset + 4],
                        before[offset..offset + 4],
                        "blur modified the margin pixel at ({x}, {y})"
                    );
                }
            }
        }
    }

    /// Blur has to sample pixels just outside the inner rectangle, which is the
    /// whole reason `read_region` copies a margin.
    #[test]
    fn blur_samples_beyond_the_inner_rectangle() {
        let mut area = region(6, 6, (1, 3, 5, 5), |_, y| {
            if y == 2 {
                [240, 240, 240, 255]
            } else {
                [0, 0, 0, 255]
            }
        });
        filter_pixels(DrawFilter::Blur(2), &mut area);
        assert!(pixel_at(&area, 3, 3)[0] > 0, "blur ignored the row outside inner");
    }

    /// Pixelate averages whole blocks inside the inner rectangle.
    #[test]
    fn pixelate_averages_blocks() {
        let mut area = region(4, 4, (0, 0, 4, 4), |x, _| {
            if x < 2 { [0, 0, 0, 255] } else { [200, 200, 200, 255] }
        });
        filter_pixels(DrawFilter::Pixelate(2), &mut area);

        assert_eq!(pixel_at(&area, 0, 0)[0], 0);
        assert_eq!(pixel_at(&area, 0, 3)[0], 0);
        assert_eq!(pixel_at(&area, 3, 0)[0], 200);
        assert_eq!(pixel_at(&area, 2, 2)[0], 200);
    }

    #[test]
    fn oversized_and_empty_images_are_rejected() {
        assert!(canvas_size_error(0, 480).is_some());
        assert!(canvas_size_error(640, 0).is_some());
        assert!(canvas_size_error(-1, 480).is_some());
        assert!(canvas_size_error(MAX_CANVAS_SIDE + 1, 480).is_some());
        assert!(canvas_size_error(640, MAX_CANVAS_SIDE + 1).is_some());

        assert!(canvas_size_error(1, 1).is_none());
        assert!(canvas_size_error(640, 480).is_none());
        assert!(canvas_size_error(MAX_CANVAS_SIDE, MAX_CANVAS_SIDE).is_none());
    }

    #[test]
    fn cropped_png_overflow_safety() {
        let mut surface = make_surface(8, 8, |_, _| [10, 20, 30, 255]);
        // Huge selection exceeding MAX_CANVAS_SIDE must return None cleanly instead of overflowing.
        assert!(encode_cropped_png(
            Some(&mut surface),
            None,
            (0., 0., (MAX_CANVAS_SIDE + 10) as f64, 100.),
        )
        .is_none());
        assert!(encode_cropped_png(
            Some(&mut surface),
            None,
            (0., 0., f64::INFINITY, 100.),
        )
        .is_none());

        // Valid selection encodes a valid PNG.
        let png = encode_cropped_png(Some(&mut surface), None, (1., 1., 5., 5.)).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn paste_pixbuf_undo_order_and_rgb_handling() {
        let mut surface = make_surface(8, 8, |_, _| [10, 20, 30, 255]);
        let mut history = UndoHistory::default();
        history.reset();

        // Create a 3-channel (no alpha) RGB pixbuf.
        let rgb_bytes = glib::Bytes::from_owned([200u8, 100, 50].repeat(4 * 4));
        let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
            &rgb_bytes,
            gdk_pixbuf::Colorspace::Rgb,
            false,
            8,
            4,
            4,
            4 * 3,
        );

        let (tx, ty, scaled) =
            prepare_paste_pixbuf(&pixbuf, 8., 8., Some((2., 2., 6., 6.)))
                .unwrap()
                .unwrap();
        assert_eq!((tx, ty), (2, 2));

        // Undo snapshot MUST be captured before mutating surface.
        let snap = UndoSnapshot::capture(
            &mut surface,
            Dirty::Rect(tx as f64, ty as f64, (tx + scaled.width()) as f64, (ty + scaled.height()) as f64),
        );
        history.push(UndoPixels::Snapshot(snap), None);
        assert!(paste_pixbuf_onto_surface(&mut surface, &scaled, tx, ty));

        // Pasted pixel at (3, 3) is BGRA [50, 100, 200, 255].
        assert_eq!(read_surface_pixel(&mut surface, 3, 3), [50, 100, 200, 255]);
        assert_eq!(read_surface_pixel(&mut surface, 0, 0), [10, 20, 30, 255]);

        // Undo must restore the pre-paste pixel.
        let mut slot = Some(surface);
        assert!(matches!(history.undo(&mut slot), UndoOutcome::Applied { .. }));
        let mut surface = slot.unwrap();
        assert_eq!(read_surface_pixel(&mut surface, 3, 3), [10, 20, 30, 255]);
        assert!(!history.is_changed());
    }

    #[test]
    fn flood_fill_scanline_and_selection_bounds() {
        let width = 8usize;
        let height = 8usize;
        let stride = width * 4;
        let mut data = vec![0u8; width * height * 4];
        // Fill all pixels with opaque white [255, 255, 255, 255].
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&[255, 255, 255, 255]);
        }
        // Constrain fill to inner selection (2, 2, 6, 6).
        let changed = flood_fill(
            &mut data,
            width,
            height,
            stride,
            3,
            3,
            [0, 0, 255, 255],
            Some((2, 2, 6, 6)),
        );
        assert!(changed);

        for y in 0..height {
            for x in 0..width {
                let off = y * stride + x * 4;
                let px = &data[off..off + 4];
                if (2..6).contains(&x) && (2..6).contains(&y) {
                    assert_eq!(px, &[0, 0, 255, 255]);
                } else {
                    assert_eq!(px, &[255, 255, 255, 255]);
                }
            }
        }

        // Clicking an already-matching pixel must return false (no-op).
        assert!(!flood_fill(
            &mut data,
            width,
            height,
            stride,
            3,
            3,
            [0, 0, 255, 255],
            Some((2, 2, 6, 6)),
        ));
        // Clicking outside selection bounds must return false.
        assert!(!flood_fill(
            &mut data,
            width,
            height,
            stride,
            0,
            0,
            [0, 255, 0, 255],
            Some((2, 2, 6, 6)),
        ));
    }

    #[test]
    fn undo_snapshot_capture_uses_floor_and_ceil_and_skips_transparent_alloc() {
        let mut surface = make_surface(6, 6, |x, y| {
            if x == 3 && y == 3 {
                [10, 20, 30, 255]
            } else {
                [0, 0, 0, 0]
            }
        });

        // Fractional bounds covering (1.8, 1.8) .. (3.2, 3.2) must floor to 1 and ceil to 4.
        let snap = UndoSnapshot::capture(&mut surface, Dirty::Rect(1.8, 1.8, 3.2, 3.2));
        assert_eq!(snap.x0, 1);
        assert_eq!(snap.y0, 1);
        assert_eq!(snap.width, 3);
        assert_eq!(snap.height, 3);
        assert!(snap.data.is_some());

        // Fully transparent region must not allocate a buffer.
        let transparent_snap = UndoSnapshot::capture(&mut surface, Dirty::Rect(0.2, 0.2, 2.8, 2.8));
        assert_eq!(transparent_snap.width, 3);
        assert_eq!(transparent_snap.height, 3);
        assert!(transparent_snap.data.is_none());
    }

    #[test]
    fn arrow_shape_dirty_covers_full_arrowhead_and_stroke() {
        let Dirty::Rect(x0, y0, x1, y1) = shape_dirty(DrawTool::Arrow, 10., (50., 50.), (100., 50.))
        else {
            panic!("expected Dirty::Rect");
        };
        // head = (10 * 4).clamp(8, 64) = 40; margin = 40 + 5 + 2 = 47
        assert!((x0 - 3.).abs() < 1e-6);
        assert!((y0 - 3.).abs() < 1e-6);
        assert!((x1 - 147.).abs() < 1e-6);
        assert!((y1 - 97.).abs() < 1e-6);
    }

    #[test]
    fn crop_rotate_flip_and_full_undo_redo() {
        // 4x2 image with distinct corners.
        let mut surface = make_surface(4, 2, |x, y| [x as u8 * 10, y as u8 * 50, 100, 255]);
        let mut history = UndoHistory::default();
        history.reset();

        // 1. Crop to (1, 0, 3, 2) -> 2x2.
        let full = UndoPixels::capture_full(&mut surface).unwrap();
        let cropped = crop_surface(&mut surface, (1., 0., 3., 2.)).unwrap();
        assert_eq!((cropped.width(), cropped.height()), (2, 2));
        history.push(full, Some((Some((1., 0., 3., 2.)), None)));
        let mut slot = Some(cropped);
        assert_eq!(read_surface_pixel(slot.as_mut().unwrap(), 0, 0), [10, 0, 100, 255]);

        // 2. Rotate 90 CW -> 2x2, (0,0) had [10,0,100,255] -> moves to (1,0).
        let full = UndoPixels::capture_full(slot.as_mut().unwrap()).unwrap();
        let rotated = rotate_surface_90(slot.as_mut().unwrap(), true).unwrap();
        assert_eq!((rotated.width(), rotated.height()), (2, 2));
        history.push(full, None);
        slot = Some(rotated);
        assert_eq!(read_surface_pixel(slot.as_mut().unwrap(), 1, 0), [10, 0, 100, 255]);

        // 3. Flip horizontal & vertical.
        let full = UndoPixels::capture_full(slot.as_mut().unwrap()).unwrap();
        assert!(flip_surface_horizontal(slot.as_mut().unwrap()));
        history.push(full, None);
        assert_eq!(read_surface_pixel(slot.as_mut().unwrap(), 0, 0), [10, 0, 100, 255]);

        let full = UndoPixels::capture_full(slot.as_mut().unwrap()).unwrap();
        assert!(flip_surface_vertical(slot.as_mut().unwrap()));
        history.push(full, None);
        assert_eq!(read_surface_pixel(slot.as_mut().unwrap(), 0, 1), [10, 0, 100, 255]);

        // Undo all 4 steps back to original 4x2 and verify `is_changed()` clears!
        for _ in 0..4 {
            assert!(matches!(history.undo(&mut slot), UndoOutcome::Applied { .. }));
        }
        assert!(!history.is_changed());
        let orig = slot.as_mut().unwrap();
        assert_eq!((orig.width(), orig.height()), (4, 2));
        assert_eq!(read_surface_pixel(orig, 3, 1), [30, 50, 100, 255]);

        // Redo all 4 steps.
        for _ in 0..4 {
            assert!(matches!(history.redo(&mut slot), UndoOutcome::Applied { .. }));
        }
        assert!(history.is_changed());
        let final_surf = slot.as_mut().unwrap();
        assert_eq!((final_surf.width(), final_surf.height()), (2, 2));
        assert_eq!(read_surface_pixel(final_surf, 0, 1), [10, 0, 100, 255]);
    }

    fn flush_gtk_events() {
        let ctx = glib::MainContext::default();
        for _ in 0..50 {
            if !ctx.iteration(false) {
                break;
            }
        }
    }

    #[test]
    fn live_draw_canvas_text_apply_and_all_tools_no_crash() {
        if gtk::init().is_err() || adw::init().is_err() {
            // Skip gracefully only if no display server is available at all.
            return;
        }

        // Verify modernized UI templates instantiate cleanly with 0 GTK criticals.
        let props_view = glib::Object::new::<crate::widgets::LpPropertiesView>();
        props_view.set_image(None::<&crate::widgets::LpImage>);
        let img_view = glib::Object::new::<crate::widgets::LpImageView>();
        assert!(img_view.current_index_and_total().is_none());

        let window = gtk::Window::new();
        window.set_default_size(400, 300);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        window.set_child(Some(&canvas));
        window.present();
        flush_gtk_events();

        // Install a 200x150 opaque canvas surface and reset undo history.
        {
            let imp = canvas.imp();
            imp.surface
                .replace(Some(make_surface(200, 150, |_, _| [255, 255, 255, 255])));
            imp.history.borrow_mut().reset();
            imp.changed.set(false);
            imp.invalidate_texture();
            imp.bump_generation();
        }
        canvas.queue_draw();
        flush_gtk_events();

        // 1. Test live on-canvas WYSIWYG Text Tool: begin, type, style, drag, snapshot, commit, auto-commit, cancel.
        let text_events: std::rc::Rc<RefCell<Vec<bool>>> =
            std::rc::Rc::new(RefCell::new(Vec::new()));
        let events_clone = text_events.clone();
        canvas.connect_local("text-editing-changed", false, move |values| {
            let active = values[1].get::<bool>().expect("bool param");
            events_clone.borrow_mut().push(active);
            None
        });

        canvas.set_tool(DrawTool::Text);
        canvas.begin_text_at(50., 40.);
        flush_gtk_events();
        assert!(canvas.is_text_editing());
        assert!(canvas.has_active_text_popover());
        assert_eq!(canvas.active_text_position(), Some((50., 40.)));
        assert_eq!(*text_events.borrow(), vec![true]);

        // Simulate allocation resize while text editing is active (must not BorrowMutError).
        canvas.allocate(420, 320, -1, None);
        flush_gtk_events();

        canvas.set_active_text_content("Xin chào Tiếng Việt!");
        canvas.set_active_text_style("Sans", 20.0, true, false, true);
        assert_eq!(
            canvas.active_text_style(),
            ("Sans".to_string(), 20.0, true, false, true)
        );
        canvas.set_color(gdk::RGBA::new(0.1, 0.2, 0.8, 1.0));

        // Drag on canvas to reposition active text.
        let before_pos = canvas.active_text_position().unwrap();
        canvas.imp().handle_drag_begin(150., 120.);
        canvas.imp().handle_drag_update(20., 15., false);
        canvas.imp().handle_drag_end(20., 15., false);
        assert_ne!(canvas.active_text_position(), Some(before_pos));

        // Snapshot while active text overlay is visible.
        let active_snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&active_snap);
        let _ = active_snap.to_node();
        assert!(canvas.is_text_editing());

        // Commit active text onto surface.
        assert!(canvas.commit_active_text());
        flush_gtk_events();
        assert!(!canvas.is_text_editing());
        assert!(!canvas.has_active_text_popover());
        assert!(canvas.has_changes());
        assert!(canvas.can_undo());
        assert!(canvas.first_child().is_none());
        assert_eq!(*text_events.borrow(), vec![true, false]);

        // Re-open active text, type, then switch tool -> auto-commits cleanly.
        canvas.begin_text_at(20., 20.);
        canvas.set_active_text_content("Auto-commit on switch");
        canvas.set_tool(DrawTool::Brush);
        flush_gtk_events();
        assert!(!canvas.is_text_editing());

        // Re-open active text and cancel -> discards without error.
        canvas.set_tool(DrawTool::Text);
        canvas.begin_text_at(30., 30.);
        canvas.set_active_text_content("Cancelled text");
        canvas.cancel_active_text();
        flush_gtk_events();
        assert!(!canvas.is_text_editing());

        // Undo the two text commits to verify undo stack integrity before tool sweep.
        canvas.undo();
        canvas.undo();
        assert!(!canvas.has_changes());

        // 2. Exercise Select + preservation across tool switch + Paint/Highlight/Shapes/Move/Bucket/Picker.
        canvas.set_tool(DrawTool::Select);
        canvas.imp().handle_drag_begin(10., 10.);
        canvas.imp().handle_drag_update(120., 100., true);
        canvas.imp().handle_drag_end(120., 100., true);
        assert!(canvas.has_selection());

        // Switching to Brush/Highlight/Shapes/Bucket must preserve selection.
        for tool in [
            DrawTool::Pencil,
            DrawTool::Brush,
            DrawTool::Eraser,
            DrawTool::Highlight,
        ] {
            canvas.set_tool(tool);
            assert!(canvas.has_selection(), "selection lost switching to {tool:?}");
            canvas.imp().handle_drag_begin(120., 100.);
            canvas.imp().handle_drag_update(40., 30., false);
            canvas.imp().handle_drag_end(40., 30., false);
        }

        canvas.set_fill_shape(true);
        for tool in [
            DrawTool::Line,
            DrawTool::Arrow,
            DrawTool::Rectangle,
            DrawTool::RoundedRectangle,
            DrawTool::Ellipse,
        ] {
            canvas.set_tool(tool);
            canvas.imp().handle_drag_begin(110., 90.);
            canvas.imp().handle_drag_update(60., 40., true);
            canvas.imp().handle_drag_end(60., 40., true);
        }

        // Move drag + cancel must not corrupt UndoHistory::current_revision.
        let before_move_undo = canvas.can_undo();
        canvas.set_tool(DrawTool::Move);
        canvas.imp().handle_drag_begin(130., 110.);
        canvas.imp().handle_drag_update(20., 15., false);
        canvas.imp().cancel_primary_drag();
        assert_eq!(canvas.can_undo(), before_move_undo);

        // Move drag + commit via tool switch.
        canvas.imp().handle_drag_begin(130., 110.);
        canvas.imp().handle_drag_update(20., 15., false);
        canvas.imp().handle_drag_end(20., 15., false);

        // Bucket, Picker, Fill, Delete, Copy/Cut, Rotate, Flip, Crop, Filters.
        canvas.set_tool(DrawTool::Bucket);
        canvas.imp().handle_click(130., 110.);
        canvas.set_tool(DrawTool::Picker);
        canvas.imp().handle_click(130., 110.);

        assert!(canvas.fill_selection(gdk::RGBA::BLUE));
        assert!(canvas.delete_selection());
        assert!(canvas.copy_selection().is_some());
        assert!(canvas.rotate_90(true));
        assert!(canvas.flip_horizontal());
        assert!(canvas.flip_vertical());
        assert!(canvas.crop_to_selection());
        let tex = canvas.cropped_texture().expect("cropped_texture");
        let provider = gdk::ContentProvider::for_value(&tex.to_value());
        let serialized = provider.formats().union_serialize_mime_types();
        assert!(serialized.contain_mime_type("image/png"));
        assert!(serialized.contain_mime_type("image/jpeg"));
        assert!(serialized.contain_mime_type("image/bmp"));
        assert!(canvas.clipboard().set_content(Some(&provider)).is_ok());
        assert!(canvas.clipboard().formats().contain_mime_type("image/png"));
        assert!(canvas.paste_texture(&tex));

        // Snapshot render test.
        let snapshot = gtk::Snapshot::new();
        canvas.imp().snapshot(&snapshot);
        let _ = snapshot.to_node();

        // Undo all steps (< MAX_UNDO_STEPS=24) back to clean state.
        while canvas.can_undo() {
            canvas.undo();
        }
        assert!(!canvas.has_changes());
        assert_eq!(canvas.canvas_dimensions(), Some((200, 150)));

        // Eraser outside active selection must be a clean no-op (no phantom undo).
        canvas.imp().selection.replace(Some((100., 80., 160., 130.)));
        canvas.set_tool(DrawTool::Eraser);
        assert!(!canvas.has_changes());
        canvas.imp().handle_drag_begin(5., 5.);
        canvas.imp().handle_drag_update(15., 15., false);
        canvas.imp().handle_drag_end(10., 10., false);
        assert!(!canvas.has_changes());
        assert!(!canvas.can_undo());

        // Exercise all 8 filters on live canvas.
        assert!(canvas.apply_filter(DrawFilter::Blur(2)));
        assert!(canvas.apply_filter(DrawFilter::Sharpen(0.5)));
        assert!(canvas.apply_filter(DrawFilter::Pixelate(4)));
        assert!(canvas.apply_filter(DrawFilter::Grayscale));
        assert!(canvas.apply_filter(DrawFilter::Invert));
        assert!(canvas.apply_filter(DrawFilter::Brightness(0.1)));
        assert!(canvas.apply_filter(DrawFilter::Contrast(0.1)));
        assert!(canvas.apply_filter(DrawFilter::Saturation(0.1)));
        while canvas.can_undo() {
            canvas.undo();
        }
        assert!(!canvas.has_changes());

        // 3. Open active text, drag to reposition (must not steal focus), and destroy window cleanly.
        let focus_sentinel = gtk::Entry::new();
        window.set_child(None::<&gtk::Widget>);
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vbox.append(&focus_sentinel);
        vbox.append(&canvas);
        window.set_child(Some(&vbox));
        focus_sentinel.grab_focus();
        canvas.set_tool(DrawTool::Text);
        canvas.begin_text_at(50., 50.);
        canvas.set_active_text_content("Cleanup on destroy");
        canvas.imp().handle_drag_begin(55., 55.);
        canvas.imp().handle_drag_update(75., 75., false);
        canvas.imp().handle_drag_end(20., 20., false);
        assert!(
            !canvas.has_focus(),
            "dragging active text must not steal focus from the text editor"
        );
        flush_gtk_events();
        window.close();
        window.destroy();
        flush_gtk_events();
        run_sparse_tile_stroke_overlay_and_eraser_drag_check();
    }

    #[test]
    fn overlapping_move_pair_undo_redo() {
        // 8x4 canvas with distinct pixel markers in every column:
        // col 0..2: [10, x, 0, 255]
        // col 2..4 (overlap): [50, x, 0, 255]
        // col 4..6 (dst only): [90, x, 0, 255]
        let mut surface = make_surface(8, 4, |x, y| {
            [((x + 1) * 20) as u8, ((y + 1) * 30) as u8, 42, 255]
        });
        let initial: Vec<[u8; 4]> = (0..4)
            .flat_map(|y| (0..8).map(move |x| (x, y)))
            .map(|(x, y)| read_surface_pixel(&mut surface, x, y))
            .collect();

        let mut history = UndoHistory::default();
        history.reset();

        // Lift src = (1, 0, 4, 3) -> width 3, height 3, drop at dst = (2, 1, 5, 4) (overlapping 2..4 x 1..3).
        let src_undo = UndoSnapshot::capture(&mut surface, Dirty::Rect(1., 0., 4., 3.));
        let float_surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 3, 3).unwrap();
        {
            let cr_f = cairo::Context::new(&float_surf).unwrap();
            let _ = cr_f.set_source_surface(&surface, -1., 0.);
            let _ = cr_f.paint();
            let cr_m = cairo::Context::new(&surface).unwrap();
            cr_m.rectangle(1., 0., 3., 3.);
            cr_m.set_operator(cairo::Operator::Clear);
            let _ = cr_m.fill();
        }
        let dst_undo = UndoSnapshot::capture(&mut surface, Dirty::Rect(2., 1., 5., 4.));
        {
            let cr_m = cairo::Context::new(&surface).unwrap();
            let _ = cr_m.set_source_surface(&float_surf, 2., 1.);
            let _ = cr_m.paint();
        }
        let moved: Vec<[u8; 4]> = (0..4)
            .flat_map(|y| (0..8).map(move |x| (x, y)))
            .map(|(x, y)| read_surface_pixel(&mut surface, x, y))
            .collect();

        history.push(
            UndoPixels::MovePair {
                src: src_undo,
                dst: dst_undo,
            },
            Some((Some((1., 0., 4., 3.)), Some((2., 1., 5., 4.)))),
        );

        let mut slot = Some(surface);
        // Undo -> must match initial pixel-for-pixel.
        assert!(matches!(
            history.undo(&mut slot),
            UndoOutcome::Applied {
                dimensions_changed: false,
                new_selection: Some(Some((1.0, 0.0, 4.0, 3.0))),
            }
        ));
        assert!(!history.is_changed());
        for y in 0..4 {
            for x in 0..8 {
                assert_eq!(
                    read_surface_pixel(slot.as_mut().unwrap(), x, y),
                    initial[(y * 8 + x) as usize],
                    "undo mismatch at ({x}, {y})"
                );
            }
        }

        // Redo -> must match moved pixel-for-pixel.
        assert!(matches!(
            history.redo(&mut slot),
            UndoOutcome::Applied {
                dimensions_changed: false,
                new_selection: Some(Some((2.0, 1.0, 5.0, 4.0))),
            }
        ));
        assert!(history.is_changed());
        for y in 0..4 {
            for x in 0..8 {
                assert_eq!(
                    read_surface_pixel(slot.as_mut().unwrap(), x, y),
                    moved[(y * 8 + x) as usize],
                    "redo mismatch at ({x}, {y})"
                );
            }
        }

        // Second undo -> still exact.
        assert!(matches!(history.undo(&mut slot), UndoOutcome::Applied { .. }));
        for y in 0..4 {
            for x in 0..8 {
                assert_eq!(
                    read_surface_pixel(slot.as_mut().unwrap(), x, y),
                    initial[(y * 8 + x) as usize],
                    "second undo mismatch at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn zero_byte_transform_undo_redo() {
        let mut surface = make_surface(5, 3, |x, y| [(x * 40) as u8, (y * 70) as u8, 123, 255]);
        let initial: Vec<[u8; 4]> = (0..3)
            .flat_map(|y| (0..5).map(move |x| (x, y)))
            .map(|(x, y)| read_surface_pixel(&mut surface, x, y))
            .collect();

        let flip_h = UndoPixels::FlipH;
        let flip_v = UndoPixels::FlipV;
        let rot = UndoPixels::Rotate90 { clockwise: false };
        assert_eq!(flip_h.byte_len(), 0);
        assert_eq!(flip_v.byte_len(), 0);
        assert_eq!(rot.byte_len(), 0);

        let mut history = UndoHistory::default();
        history.reset();

        // 1. Rotate 90 CW (5x3 -> 3x5).
        let rotated = rotate_surface_90(&mut surface, true).unwrap();
        assert_eq!((rotated.width(), rotated.height()), (3, 5));
        history.push(UndoPixels::Rotate90 { clockwise: false }, None);
        let mut slot = Some(rotated);

        // 2. Flip H.
        assert!(flip_surface_horizontal(slot.as_mut().unwrap()));
        history.push(UndoPixels::FlipH, None);

        // 3. Flip V.
        assert!(flip_surface_vertical(slot.as_mut().unwrap()));
        history.push(UndoPixels::FlipV, None);

        let final_pixels: Vec<[u8; 4]> = (0..5)
            .flat_map(|y| (0..3).map(move |x| (x, y)))
            .map(|(x, y)| read_surface_pixel(slot.as_mut().unwrap(), x, y))
            .collect();

        // Undo all 3 steps -> back to 5x3 initial.
        assert!(matches!(
            history.undo(&mut slot),
            UndoOutcome::Applied {
                dimensions_changed: false,
                ..
            }
        ));
        assert!(matches!(
            history.undo(&mut slot),
            UndoOutcome::Applied {
                dimensions_changed: false,
                ..
            }
        ));
        assert!(matches!(
            history.undo(&mut slot),
            UndoOutcome::Applied {
                dimensions_changed: true,
                ..
            }
        ));
        assert!(!history.is_changed());
        let surf = slot.as_mut().unwrap();
        assert_eq!((surf.width(), surf.height()), (5, 3));
        for y in 0..3 {
            for x in 0..5 {
                assert_eq!(read_surface_pixel(surf, x, y), initial[(y * 5 + x) as usize]);
            }
        }

        // Redo all 3 steps -> back to 3x5 final_pixels.
        assert!(matches!(
            history.redo(&mut slot),
            UndoOutcome::Applied {
                dimensions_changed: true,
                ..
            }
        ));
        assert!(matches!(history.redo(&mut slot), UndoOutcome::Applied { .. }));
        assert!(matches!(history.redo(&mut slot), UndoOutcome::Applied { .. }));
        let surf = slot.as_mut().unwrap();
        assert_eq!((surf.width(), surf.height()), (3, 5));
        for y in 0..5 {
            for x in 0..3 {
                assert_eq!(
                    read_surface_pixel(surf, x, y),
                    final_pixels[(y * 3 + x) as usize]
                );
            }
        }
    }

    #[test]
    fn strip_blur_and_rolling_sharpen_correctness() {
        // Height > STRIP_ROWS (256) to exercise multi-strip reuse and boundary rows.
        let w = 16usize;
        let h = 540usize;
        let mut area = region(w, h, (2, 10, 14, 530), |x, y| {
            let a = if (x + y) % 5 == 0 { 128 } else { 255 };
            let r = (((x * 37 + y * 13) % 256) as u16 * a as u16 / 255) as u8;
            let g = (((x * 19 + y * 41) % 256) as u16 * a as u16 / 255) as u8;
            let b = (((x * 53 + y * 7) % 256) as u16 * a as u16 / 255) as u8;
            [b, g, r, a]
        });

        let mut blur_area = ImageRegion {
            left: 0,
            top: 0,
            width: w,
            height: h,
            inner: area.inner,
            data: area.data.clone(),
        };
        filter_pixels(DrawFilter::Blur(8), &mut blur_area);

        // Verify premultiplied invariant across entire blurred image including strip boundaries 256..270.
        for y in 0..h {
            for x in 0..w {
                let p = pixel_at(&blur_area, x, y);
                assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3], "at ({x},{y}): {p:?}");
            }
        }

        // Verify rolling sharpen produces bit-identical output to reference full-copy sharpen.
        let orig = area.data.clone();
        filter_pixels(DrawFilter::Sharpen(0.75), &mut area);
        let stride = w * 4;
        for y in 10usize..530 {
            for x in 2usize..14 {
                let mut sums = [0u32; 3];
                let mut samples = 0u32;
                for sy in y.saturating_sub(1)..(y + 2).min(h) {
                    for sx in x.saturating_sub(1)..(x + 2).min(w) {
                        let off = sy * stride + sx * 4;
                        for c in 0..3 {
                            sums[c] += orig[off + c] as u32;
                        }
                        samples += 1;
                    }
                }
                let off = y * stride + x * 4;
                let alpha = orig[off + 3] as f64;
                let samples = samples as f64;
                for c in 0..3 {
                    let blurred = sums[c] as f64 / samples;
                    let val = orig[off + c] as f64;
                    let expected = (val + (val - blurred) * 0.75).clamp(0., alpha) as u8;
                    assert_eq!(area.data[off + c], expected, "sharpen mismatch at ({x},{y})[{c}]");
                }
            }
        }
    }

    fn run_sparse_tile_stroke_overlay_and_eraser_drag_check() {
        let window = gtk::Window::new();
        window.set_default_size(600, 400);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        window.set_child(Some(&canvas));
        window.present();
        flush_gtk_events();

        // 600x400 canvas (> 256x256) so strokes touch sparse tiles only.
        {
            let imp = canvas.imp();
            imp.surface
                .replace(Some(make_surface(600, 400, |_, _| [255, 255, 255, 255])));
            imp.history.borrow_mut().reset();
            imp.changed.set(false);
            imp.invalidate_texture();
            imp.bump_generation();
        }
        canvas.allocate(600, 400, -1, None);
        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
        assert!(canvas.imp().cached_texture.borrow().is_some());

        // Highlight drag: uses StrokeTileOverlay without mutating surface or cached_texture during drag.
        canvas.set_tool(DrawTool::Highlight);
        canvas.set_color(gdk::RGBA::new(1.0, 0.0, 0.0, 1.0));
        canvas.imp().handle_drag_begin(50., 50.);
        assert!(canvas.imp().stroke_tiles.borrow().is_some());
        assert!(!canvas.imp().texture_dirty.get());
        canvas.imp().handle_drag_update(250., 250., false);
        let active_snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&active_snap);
        let _ = active_snap.to_node();
        assert!(canvas.imp().stroke_tiles.borrow().as_ref().unwrap().tiles.len() <= 4);
        canvas.imp().handle_drag_end(250., 250., false);
        assert!(canvas.imp().stroke_tiles.borrow().is_none());
        assert!(canvas.has_changes());
        assert!(canvas.can_undo());

        // Undo highlight cleanly.
        canvas.undo();
        assert!(!canvas.has_changes());

        // Eraser drag: clears cached_texture during drag, uses viewport fallback in snapshot(), rebuilds on drag_end.
        canvas.set_tool(DrawTool::Eraser);
        canvas.imp().handle_drag_begin(100., 100.);
        assert!(canvas.imp().cached_texture.borrow().is_none());
        let eraser_snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&eraser_snap);
        let _ = eraser_snap.to_node();
        assert!(canvas.imp().cached_texture.borrow().is_none());
        canvas.imp().handle_drag_end(40., 40., false);
        assert!(canvas.imp().cached_texture.borrow().is_some());

        window.close();
        window.destroy();
        flush_gtk_events();
    }
}
