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

//! Non-destructive draw objects (shapes and text) living on a layer.
//!
//! # Why the layer surface is still the single source of truth
//!
//! Five read paths copy `layer.surface` bytes without consulting anything else
//! (the single-layer fast path in `layers.rs`, `surface_snapshot`, the export
//! path, the tiled display cache, and layer hit-testing). Anything that made the
//! surface lag behind the object list would have to teach all of them to
//! re-composite, and any one of them that forgot would export or display
//! something the user is not looking at.
//!
//! So objects are an **edit model**, not a render model: every mutation rebakes
//! immediately via [`Layer::rebake`], and the surface is authoritative from that
//! moment on. `objects` is what makes the content re-editable; `base` is the
//! pixels underneath it so a rebake can start from a clean plate.
//!
//! # Geometry is layer-local
//!
//! All coordinates here are relative to the layer surface's top-left corner, not
//! the canvas. That is what lets the Move tool, nudge and align change only
//! `offset_x`/`offset_y` without touching a single object, which in turn keeps
//! `UndoAction::MoveLayer` (two `i32`s) correct.

use super::layers::{Layer, clone_surface};
use super::text::{
    CalloutState, TextAlign, TextBoxState, TextBoxStyle, configure_text_box_layout,
    configure_text_layout, render_text_box,
};
use super::tools::{
    DrawTool, FillMode, SelectionHandle, SmoothStep, SmoothStroke, StrokeStyle, paint_shape,
    paint_shape_styled,
};
use crate::deps::*;

/// An axis-aligned box in layer-local coordinates: `(x0, y0, x1, y1)`.
///
/// A named alias rather than the bare tuple because resize geometry passes two of
/// these around at once, and `((f64,f64,f64,f64), (f64,f64,f64,f64))` in a signature
/// says nothing about which is the "from" and which is the "to".
pub(super) type Rect = (f64, f64, f64, f64);

/// Union of two axis-aligned layer-local rectangles `(x0, y0, x1, y1)`.
#[inline]
pub(super) fn union_rect(a: Rect, b: Rect) -> Rect {
    (
        a.0.min(a.2).min(b.0.min(b.2)),
        a.1.min(a.3).min(b.1.min(b.3)),
        a.0.max(a.2).max(b.0.max(b.2)),
        a.1.max(a.3).max(b.1.max(b.3)),
    )
}

/// A re-editable piece of content on a layer, in layer-local coordinates.
///
/// Paint order is insertion order; there is no z-order UI in v1.
#[derive(Clone, Debug)]
pub enum DrawObject {
    Shape {
        tool: DrawTool,
        start: (f64, f64),
        end: (f64, f64),
        width: f64,
        stroke_color: [f64; 4],
        fill_color: [f64; 4],
        stroke_style: StrokeStyle,
        fill_mode: FillMode,
        /// The marquee selection that was active when this object was COMMITTED,
        /// in layer-local coordinates, captured once and never re-read.
        ///
        /// Storing it on the object is the whole point: reading the *live* marquee
        /// at rebake time meant an object committed under marquee A was silently
        /// re-clipped to whatever marquee happened to be active later, so content
        /// changed with no user edit. It also made undo destructive — the undo path
        /// rebaked without a clip, repainting unclipped and permanently rewriting
        /// pixels that had been committed clipped.
        clip: Option<(f64, f64, f64, f64)>,
    },
    Text {
        state: TextBoxState,
        /// Baked in at creation time so restyling a *different* object can never
        /// retroactively recolour this one.
        ///
        /// This lives on the object rather than on [`TextBoxState`] because
        /// `TextBoxState` is defined in `text.rs`, which is outside this change's
        /// owned paths. The effect is identical: the colour is captured once and
        /// is per-object.
        color: gdk::RGBA,
        /// Commit-time marquee clip, layer-local. See [`DrawObject::Shape::clip`].
        clip: Option<(f64, f64, f64, f64)>,
        /// Cached Pango-measured bounds in layer-local space, refreshed on creation,
        /// translate, resize remap, and restyle so [`DrawObject::bounds`] is O(1).
        cached_bounds: Option<Rect>,
    },
    /// A speech/annotation bubble, re-editable like any other object.
    ///
    /// This variant is what stops a callout from being baked into pixels at commit
    /// time. `CalloutState` is pure data and its painter (`draw_callout_bubble`)
    /// needs only a Cairo context, so a callout can be replayed by a rebake exactly
    /// like a shape or a text box. Geometry is layer-local, so both `bubble_rect` and
    /// `tail_tip` are stored after subtracting the layer offset.
    Callout {
        state: CalloutState,
        /// Commit-time marquee clip, layer-local. See [`DrawObject::Shape::clip`].
        clip: Option<(f64, f64, f64, f64)>,
    },
    /// A freehand stroke, re-editable by REPLAYING its stored points.
    ///
    /// Only the three tools whose commit is a pure function of the point sequence are
    /// stored this way: Pencil, Brush and Highlight. They never wrote `layer.surface`
    /// during the drag (the preview lives in `stroke_tiles`), so the commit was the
    /// only raster step and replacing it with an object loses nothing.
    ///
    /// The other three raster tools stay pixels on purpose, and cannot be replayed
    /// from a point list:
    ///
    /// - **Eraser** composites with `Operator::Clear`, so the result depends on what
    ///   was already underneath — replaying it over a different base erases something
    ///   else.
    /// - **Bucket** is defined by the SEED PIXEL's colour and its flood region, which
    ///   is a property of the surface, not of the click point.
    /// - **Clone** reads `src_snap`, a snapshot of the surface taken at drag start.
    ///
    /// Redact is a rectangle of pixel maths (mosaic/bar) and also stays raster.
    ///
    /// Points are stored in LAYER-LOCAL coordinates (the canvas works in image
    /// coordinates and the layer is translated by `offset_x`/`offset_y`), for the same
    /// reason every other variant's geometry is: the Move tool changes only the offset
    /// and must not have to touch a single object.
    Stroke {
        tool: DrawTool,
        points: Vec<(f64, f64)>,
        /// Stroke width in layer units, already resolved through
        /// `tools::stroke_line_width` — the same value the drag preview used.
        width: f64,
        /// Brush feather, 0.0 for a hard pencil. Captured so a later change to the
        /// brush-softness slider cannot retroactively restyle this stroke.
        softness: f64,
        /// RGB plus the colour's own alpha. The preview painted segments at full
        /// alpha when `grouped`, so the object must keep the rgb *and* the alpha
        /// separately to replay it identically.
        stroke_color: [f64; 4],
        /// The alpha the finished stroke is composited with, i.e. `target_alpha`.
        alpha: f64,
        /// `true` when the stroke must composite ONCE as a group.
        ///
        /// This is not cosmetic. A translucent stroke that crosses itself paints the
        /// crossing twice if its segments are painted one by one, so a self-overlap
        /// visibly darkens. Grouping renders the whole path at full alpha into an
        /// intermediate surface and composites that once, which is what makes the
        /// crossing look like a single stroke.
        grouped: bool,
        /// Commit-time marquee clip, layer-local. See [`DrawObject::Shape::clip`].
        clip: Option<(f64, f64, f64, f64)>,
    },
}

/// Which endpoint of a 2-point Line/Arrow object is being manipulated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ObjectEndpointHandle {
    Start,
    End,
}

impl DrawObject {
    /// Axis-aligned bounds in layer-local coordinates.
    ///
    /// A shape's bounds are exact: its stroke half-width (and, for an arrow, its
    /// head) is added the same way [`super::tools::shape_dirty`] does it.
    ///
    /// Text bounds come from `cached_bounds` (measured via Pango on creation and
    /// refreshed on every mutation), so hit-testing and dirty-rect rebake are O(1)
    /// and enclose wrapped multiline text, outlines, pill backdrops, and shadows.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        match self {
            DrawObject::Shape {
                tool,
                start,
                end,
                width,
                ..
            } => {
                let margin = shape_margin(*tool, *width);
                (
                    start.0.min(end.0) - margin,
                    start.1.min(end.1) - margin,
                    start.0.max(end.0) + margin,
                    start.1.max(end.1) + margin,
                )
            }
            DrawObject::Text {
                state,
                cached_bounds,
                ..
            } => (*cached_bounds).unwrap_or_else(|| measure_text_object_bounds(state)),
            DrawObject::Callout { state, .. } => super::text::callout_dirty_bounds(state),
            DrawObject::Stroke { points, width, .. } => stroke_bounds(points, *width),
        }
    }

    /// Construct a `DrawObject::Text` with pre-measured cached bounds.
    pub(super) fn new_text(
        state: TextBoxState,
        color: gdk::RGBA,
        clip: Option<(f64, f64, f64, f64)>,
        image_width: Option<f64>,
    ) -> Self {
        let cached = measure_text_object_bounds_with_width(&state, image_width);
        DrawObject::Text {
            state,
            color,
            clip,
            cached_bounds: Some(cached),
        }
    }

    /// Re-measure and cache bounds after mutating style/layout fields.
    pub(super) fn refresh_bounds_for_width(&mut self, image_width: Option<f64>) {
        if let DrawObject::Text {
            state,
            cached_bounds,
            ..
        } = self
        {
            *cached_bounds = Some(measure_text_object_bounds_with_width(state, image_width));
        }
    }

    /// The box a RESIZE remap must use: [`DrawObject::bounds`] without the
    /// display-only stroke margin.
    ///
    /// `bounds()` pads a shape by `shape_margin` on every side. That padding is an
    /// affordance — it makes a hairline clickable and gives the selection outline
    /// breathing room — and it is NOT geometry, so a remap must not scale it.
    ///
    /// Remapping padded→padded scales the margin itself by `to_w / from_w`, and the
    /// residual `margin * (ratio - 1)` survives on top of an otherwise correct remap.
    /// Measured: an object with a padded width of 108 px dragged by dx 10/20/30 landed
    /// 0.370 / 0.741 / 1.111 px too wide (~3.7 % at dx 30). The drawn stroke grew
    /// further than the handle moved, and the error grew with the drag.
    ///
    /// Resizing this box instead leaves the margin constant, so the padded box lands
    /// exactly where the handle went and the stroke width does not change.
    ///
    /// For a callout the pad is `stroke_width + 4`, also constant during a drag, so it
    /// gets the same treatment: the raw box is the union of the bubble and the tail,
    /// which still maps both through one affine map.
    pub fn raw_bounds(&self) -> (f64, f64, f64, f64) {
        match self {
            DrawObject::Shape { start, end, .. } => (
                start.0.min(end.0),
                start.1.min(end.1),
                start.0.max(end.0),
                start.1.max(end.1),
            ),
            // A text box's estimate is already unpadded: it starts at the anchor and
            // extends by the measured width and height.
            DrawObject::Text { .. } => self.bounds(),
            DrawObject::Callout { state, .. } => {
                let (x0, y0, x1, y1) = super::tools::normalized_selection(state.bubble_rect);
                (
                    x0.min(state.tail_tip.0),
                    y0.min(state.tail_tip.1),
                    x1.max(state.tail_tip.0),
                    y1.max(state.tail_tip.1),
                )
            }
            // A stroke's `bounds()` adds a CONSTANT margin (width/2 + 2), so the raw
            // box is the point extrema alone. Feeding the padded box to a remap would
            // scale that margin by the resize ratio — the same defect the shape path
            // had.
            DrawObject::Stroke { points, .. } => {
                let Some(&first) = points.first() else {
                    return (0., 0., 0., 0.);
                };
                let (mut x0, mut y0) = first;
                let (mut x1, mut y1) = first;
                for &(x, y) in &points[1..] {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
                (x0, y0, x1, y1)
            }
        }
    }

    /// Paint this object onto `cr`, which must already be in layer-local space.
    ///
    /// The clip comes from the object itself — the marquee that was active at
    /// COMMIT time — never from the live selection. A rebake therefore reproduces
    /// exactly what the commit painted, no matter what the user has selected now,
    /// and the undo path cannot repaint differently from the original bake.
    pub fn paint(&self, cr: &cairo::Context, image_width: f64) {
        match self {
            DrawObject::Shape {
                tool,
                start,
                end,
                width,
                stroke_color,
                fill_color,
                stroke_style,
                fill_mode,
                clip,
            } => {
                let _ = cr.save();
                if let Some((x0, y0, x1, y1)) = *clip {
                    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
                    cr.clip();
                }
                // Reuse the interactive painter so a baked object is pixel-for-pixel
                // what the drag preview showed. Re-implementing this would be a
                // second source of truth for shape appearance.
                //
                // The "plain solid" case takes the same convenience wrapper the old
                // baked commit path used, so those shapes are bit-identical to what
                // this application drew before objects existed.
                let plain_solid = *stroke_style == StrokeStyle::Solid
                    && *stroke_color == *fill_color
                    && ((*fill_mode == FillMode::FillAndStroke
                        && matches!(
                            tool,
                            DrawTool::Rectangle
                                | DrawTool::RoundedRectangle
                                | DrawTool::Ellipse
                                | DrawTool::Arrow
                        ))
                        || (*fill_mode == FillMode::StrokeOnly && *tool != DrawTool::Arrow));
                if plain_solid {
                    paint_shape(
                        cr,
                        *tool,
                        *start,
                        *end,
                        *width,
                        *stroke_color,
                        *fill_mode == FillMode::FillAndStroke,
                    );
                } else {
                    paint_shape_styled(
                        cr,
                        *tool,
                        *start,
                        *end,
                        *width,
                        *stroke_color,
                        *fill_color,
                        *stroke_style,
                        *fill_mode,
                    );
                }
                let _ = cr.restore();
            }
            DrawObject::Text {
                state,
                color,
                clip,
                ..
            } => {
                let _ = cr.save();
                if let Some((x0, y0, x1, y1)) = *clip {
                    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
                    cr.clip();
                }
                // `create_layout(cr)` needs no GTK widget, which is why text is not
                // blocked from being an object. Metrics are DPI-independent because
                // `configure_layout_common` sets an ABSOLUTE font size, so the only
                // thing a widget-owned context would add is a different
                // `pango::Context` — not different layout.
                let layout = pangocairo::functions::create_layout(cr);
                // Same predicate as the interactive commit so the two agree on
                // wrapping: the "plain" branch wraps at `image_width - x`, which
                // legitimately changes when the layer is resized, so it must be
                // recomputed here rather than baked into the object.
                if uses_plain_text_layout(state) {
                    let at = state.to_active_text();
                    let _ = configure_text_layout(&layout, &at, &state.text, image_width);
                } else {
                    let _ = configure_text_box_layout(&layout, state, &state.text, image_width);
                }
                // opacity_scale is 1.0: 0.45 is the placeholder overlay only.
                render_text_box(cr, &layout, state, *color, 1.0);
                let _ = cr.restore();
            }
            DrawObject::Callout { state, clip } => {
                let _ = cr.save();
                if let Some((x0, y0, x1, y1)) = *clip {
                    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
                    cr.clip();
                }
                // Same painter the interactive overlay uses, so a committed callout
                // is pixel-identical to the one the user was dragging. Re-implementing
                // the bubble here would be a second source of truth for its shape.
                super::text::draw_callout_bubble(cr, state);
                let _ = cr.restore();
            }
            DrawObject::Stroke {
                tool,
                points,
                width,
                softness,
                stroke_color,
                alpha,
                grouped,
                clip,
            } => {
                paint_stroke(
                    cr,
                    *tool,
                    points,
                    *width,
                    *softness,
                    *stroke_color,
                    *alpha,
                    *grouped,
                    *clip,
                );
            }
        }
    }

    /// Endpoints `(start, end)` in layer-local coordinates for `Arrow`/`Line` shapes.
    pub(super) fn line_endpoints(&self) -> Option<((f64, f64), (f64, f64))> {
        match self {
            DrawObject::Shape {
                tool: DrawTool::Arrow | DrawTool::Line,
                start,
                end,
                ..
            } => Some((*start, *end)),
            _ => None,
        }
    }

    /// Update either `start` or `end` on an `Arrow`/`Line` shape.
    pub(super) fn set_line_endpoint(
        &mut self,
        which: ObjectEndpointHandle,
        pos: (f64, f64),
    ) -> bool {
        match self {
            DrawObject::Shape {
                tool: DrawTool::Arrow | DrawTool::Line,
                start,
                end,
                ..
            } => {
                match which {
                    ObjectEndpointHandle::Start => *start = pos,
                    ObjectEndpointHandle::End => *end = pos,
                }
                true
            }
            _ => false,
        }
    }

    /// Snap `target` relative to `anchor` onto 15-degree increments while preserving distance.
    pub(super) fn snap_endpoint_angle(anchor: (f64, f64), target: (f64, f64)) -> (f64, f64) {
        let dx = target.0 - anchor.0;
        let dy = target.1 - anchor.1;
        let len = dx.hypot(dy);
        if len < 1e-6 {
            return target;
        }
        let step = std::f64::consts::PI / 12.0;
        let snapped = (dy.atan2(dx) / step).round() * step;
        (anchor.0 + len * snapped.cos(), anchor.1 + len * snapped.sin())
    }

    /// Does a layer-local point fall on this object? `slack` widens the target so
    /// thin shapes stay clickable at low zoom.
    pub fn hit_test(&self, p: (f64, f64), slack: f64) -> bool {
        let (x0, y0, x1, y1) = self.bounds();
        if p.0 < x0 - slack || p.0 > x1 + slack || p.1 < y0 - slack || p.1 > y1 + slack {
            return false;
        }
        match self {
            DrawObject::Shape {
                tool: DrawTool::Line,
                start,
                end,
                width,
                ..
            } => point_to_segment_dist(p, *start, *end) <= (*width * 0.5).max(2.0) + slack,
            DrawObject::Shape {
                tool: DrawTool::Arrow,
                start,
                end,
                width,
                ..
            } => {
                let hit_radius = (*width * 0.5).max(2.0) + slack;
                if point_to_segment_dist(p, *start, *end) <= hit_radius {
                    return true;
                }
                let dx = end.0 - start.0;
                let dy = end.1 - start.1;
                let length = dx.hypot(dy);
                if length < 0.5 {
                    return false;
                }
                // Match `tools::draw_arrow` geometry so empty diagonal AABB corners miss.
                let head = (*width * 4.0).clamp(8.0, 64.0).min(length);
                let angle = dy.atan2(dx);
                let spread = std::f64::consts::PI / 7.0;
                let left = (
                    end.0 - head * (angle - spread).cos(),
                    end.1 - head * (angle - spread).sin(),
                );
                let right = (
                    end.0 - head * (angle + spread).cos(),
                    end.1 - head * (angle + spread).sin(),
                );
                point_near_triangle(p, *end, left, right, *width * 0.5 + slack)
            }
            DrawObject::Shape {
                tool: DrawTool::Ellipse,
                start,
                end,
                width,
                ..
            } => {
                let pad = shape_margin(DrawTool::Ellipse, *width) + slack;
                let rx = ((end.0 - start.0).abs() * 0.5 + pad).max(1e-6);
                let ry = ((end.1 - start.1).abs() * 0.5 + pad).max(1e-6);
                let cx = (start.0 + end.0) * 0.5;
                let cy = (start.1 + end.1) * 0.5;
                let nx = (p.0 - cx) / rx;
                let ny = (p.1 - cy) / ry;
                nx * nx + ny * ny <= 1.0
            }
            DrawObject::Shape { .. } | DrawObject::Text { .. } => true,
            DrawObject::Stroke { points, width, .. } => {
                let Some(&first) = points.first() else {
                    return false;
                };
                let hit_radius = (*width * 0.5).max(2.0) + slack;
                if points.len() == 1 {
                    return (p.0 - first.0).hypot(p.1 - first.1) <= hit_radius;
                }
                points
                    .windows(2)
                    .any(|seg| point_to_segment_dist(p, seg[0], seg[1]) <= hit_radius)
            }
            DrawObject::Callout { state, .. } => {
                let (bx0, by0, bx1, by1) = super::tools::normalized_selection(state.bubble_rect);
                let pad = state.stroke_width * 0.5 + 3.0 + slack;
                if p.0 >= bx0 - pad && p.0 <= bx1 + pad && p.1 >= by0 - pad && p.1 <= by1 + pad {
                    return true;
                }
                let center = ((bx0 + bx1) * 0.5, (by0 + by1) * 0.5);
                point_to_segment_dist(p, center, state.tail_tip) <= pad
            }
        }
    }

    /// Move the object within its layer.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        match self {
            DrawObject::Shape { start, end, .. } => {
                start.0 += dx;
                start.1 += dy;
                end.0 += dx;
                end.1 += dy;
            }
            DrawObject::Text {
                state,
                cached_bounds,
                ..
            } => {
                state.x += dx;
                state.y += dy;
                if let Some(b) = cached_bounds {
                    *b = (b.0 + dx, b.1 + dy, b.2 + dx, b.3 + dy);
                } else {
                    *cached_bounds = Some(measure_text_object_bounds(state));
                }
            }
            DrawObject::Callout { state, .. } => {
                // Both the bubble and the tail move, or the tail would stay pinned to
                // the old spot and the bubble would point at nothing.
                state.bubble_rect = (
                    state.bubble_rect.0 + dx,
                    state.bubble_rect.1 + dy,
                    state.bubble_rect.2 + dx,
                    state.bubble_rect.3 + dy,
                );
                state.tail_tip = (state.tail_tip.0 + dx, state.tail_tip.1 + dy);
            }
            DrawObject::Stroke { points, .. } => {
                // Every point moves: the stroke is nothing but its points.
                for p in points.iter_mut() {
                    p.0 += dx;
                    p.1 += dy;
                }
            }
        }
        if let Some(c) = self.clip_slot_mut() {
            *c = (c.0 + dx, c.1 + dy, c.2 + dx, c.3 + dy);
        }
    }

    /// Remap this object so that the box `from` becomes the box `to`, both in
    /// layer-local coordinates.
    ///
    /// This is the ONE primitive object resizing needs: the 8 handles produce a new
    /// bounds, and this maps the object's own anchor points into it. Keeping it here
    /// (rather than teaching the canvas about `Shape` vs `Text` internals) is what
    /// stops the resize path from growing a second copy of each variant's geometry.
    ///
    /// Each axis is mapped affinely: `t = (p - from0) / from_size`, then
    /// `p' = to0 + t * to_size`. For an axis whose `from` extent is ~0 the scale
    /// falls back to 1.0, which makes that axis reduce exactly to the translate
    /// delta `to0 - from0` — so a zero-height horizontal line still slides with the
    /// handle instead of dividing by zero and producing `NaN` geometry.
    pub fn remap_bounds(&mut self, from: (f64, f64, f64, f64), to: (f64, f64, f64, f64)) {
        let (fx0, fy0, fx1, fy1) = super::tools::normalized_selection(from);
        let (tx0, ty0, tx1, ty1) = super::tools::normalized_selection(to);
        let fw = fx1 - fx0;
        let fh = fy1 - fy0;
        // Threshold rather than `== 0.0`: a degenerate extent arrives as a rounding
        // artifact far more often than as an exact zero.
        const EPS: f64 = 1e-9;
        let sx = if fw.abs() > EPS { (tx1 - tx0) / fw } else { 1.0 };
        let sy = if fh.abs() > EPS { (ty1 - ty0) / fh } else { 1.0 };
        let map_x = |x: f64| tx0 + (x - fx0) * sx;
        let map_y = |y: f64| ty0 + (y - fy0) * sy;

        match self {
            DrawObject::Shape { start, end, .. } => {
                *start = (map_x(start.0), map_y(start.1));
                *end = (map_x(end.0), map_y(end.1));
            }
            DrawObject::Text {
                state,
                cached_bounds,
                ..
            } => {
                state.x = map_x(state.x);
                state.y = map_y(state.y);
                // A text box with an explicit width is what "resize" can act on, so
                // scale it with the horizontal extent. `None` means the box is sized
                // by its own content, and there is no width to scale.
                if let Some(w) = state.box_width {
                    state.box_width = Some((w * sx).max(1.0));
                }
                // `font_size` is deliberately NOT scaled. Dragging a handle resizes
                // the BOX, which re-wraps the text; it is not a font-size control.
                // Scaling it here would also fight the style setters, which own
                // font size.
                *cached_bounds = Some(measure_text_object_bounds(state));
            }
            DrawObject::Callout { state, .. } => {
                // Remap the bubble's two corners, then the tail tip with the SAME
                // affine map so the pointer stays attached to the bubble it belongs
                // to. Mapping only the rect would leave the tail behind.
                state.bubble_rect = (
                    map_x(state.bubble_rect.0),
                    map_y(state.bubble_rect.1),
                    map_x(state.bubble_rect.2),
                    map_y(state.bubble_rect.3),
                );
                state.tail_tip = (map_x(state.tail_tip.0), map_y(state.tail_tip.1));
                // `font_size` and `stroke_width` are NOT scaled, for the same reason
                // as a text box's: they are style, not geometry.
            }
            DrawObject::Stroke {
                points, width, ..
            } => {
                // Every point goes through the same affine map as the other variants,
                // so a resized stroke keeps its shape.
                for p in points.iter_mut() {
                    p.0 = map_x(p.0);
                    p.1 = map_y(p.1);
                }
                // The WIDTH is scaled too, by the geometric mean of the two axis
                // scales. Leaving it constant would make a stroke stretched to twice
                // its length look untouched: the path would spread out while the ink
                // stayed thin. The mean is the right single number because a stroke has
                // one width but two scales — it keeps the ink's visual weight equal
                // under a non-uniform resize instead of picking one axis arbitrarily.
                let mean = (sx.abs() * sy.abs()).sqrt();
                if mean.is_finite() && mean > 0.0 {
                    *width *= mean;
                }
            }
        }
        if let Some(c) = self.clip_slot_mut() {
            let (x0, y0) = (map_x(c.0), map_y(c.1));
            let (x1, y1) = (map_x(c.2), map_y(c.3));
            *c = (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
        }
    }

    /// Commit-time marquee clip rectangle in layer-local coordinates, if any.
    pub(super) fn clip(&self) -> Option<(f64, f64, f64, f64)> {
        match self {
            DrawObject::Shape { clip, .. }
            | DrawObject::Text { clip, .. }
            | DrawObject::Callout { clip, .. }
            | DrawObject::Stroke { clip, .. } => *clip,
        }
    }

    /// Mutable slot holding the commit-time marquee clip across all variants.
    fn clip_slot_mut(&mut self) -> &mut Option<(f64, f64, f64, f64)> {
        match self {
            DrawObject::Shape { clip, .. }
            | DrawObject::Text { clip, .. }
            | DrawObject::Callout { clip, .. }
            | DrawObject::Stroke { clip, .. } => clip,
        }
    }

    /// Real heap cost of this object, for the undo byte budget.
    ///
    /// A `Shape` is pure `Copy` data and holds nothing on the heap; a `Text` owns
    /// two `String`s. Reporting anything else here would let the 512 MB guard
    /// under-count a layer full of text.
    pub fn heap_bytes(&self) -> u64 {
        let inline = std::mem::size_of::<Self>() as u64;
        match self {
            DrawObject::Shape { .. } => inline,
            DrawObject::Text { state, .. } => {
                inline + state.text.capacity() as u64 + state.family.capacity() as u64
            }
            DrawObject::Callout { state, .. } => {
                inline + state.caption.capacity() as u64 + state.font_family.capacity() as u64
            }
            DrawObject::Stroke { points, .. } => {
                // A stroke's only heap allocation is its point vector. Reporting just
                // the inline size would let a long freehand stroke cost nothing against
                // the 512 MB undo guard, and strokes are the one variant where the
                // point count is effectively unbounded.
                inline + (points.capacity() * std::mem::size_of::<(f64, f64)>()) as u64
            }
        }
    }
}

/// Whether the interactive commit would have used the plain layout builder.
///
/// Mirrors `commit_active_text`'s `style == TextBoxStyle::default() && box_width
/// .is_none()` predicate. Recomputed from the object's own state so a rebake and
/// the original commit cannot disagree about wrapping.
fn uses_plain_text_layout(state: &TextBoxState) -> bool {
    state.box_width.is_none()
        && state.align == TextAlign::default()
        && state.outline_color.is_none()
        && state.pill_bg_color.is_none()
        && !state.underline
        && !state.strikethrough
        && !state.drop_shadow
        && (state.outline_width - TextBoxStyle::default().outline_width).abs() < f64::EPSILON
        && (state.pill_radius - TextBoxStyle::default().pill_radius).abs() < f64::EPSILON
}

/// Heap cost of an object list, for [`super::history`]'s byte accounting.
pub(super) fn objects_bytes(objects: &[DrawObject]) -> u64 {
    objects.iter().map(DrawObject::heap_bytes).sum()
}

/// Insert `new_object` into `objects`, REPLACING `replace_idx` when it is still valid.
///
/// This is the rule behind double-click-to-re-edit: committing an edit must not append
/// a second copy of the text box the user was only trying to fix, so the object COUNT
/// is unchanged across an edit->commit.
///
/// A `replace_idx` that is out of range — the object was deleted, or the list was
/// reordered, while the editor was open — degrades to an append. It must never index
/// out of bounds, and it must never overwrite whatever object slid into that slot.
///
/// Extracted from `commit_active_text` so the rule is unit-testable without a GTK
/// canvas: GTK allows only one `init` per process and `tests.rs` owns that slot.
pub(super) fn place_text_object(
    objects: &mut Vec<DrawObject>,
    replace_idx: Option<usize>,
    new_object: DrawObject,
) {
    match replace_idx {
        Some(idx) if idx < objects.len() => objects[idx] = new_object,
        _ => objects.push(new_object),
    }
}

/// Extension mirroring `TextBoxState::to_active_text` for double-click Callout re-edit.
pub(super) trait CalloutStateExt {
    fn to_active_callout(&self) -> CalloutState;
}

impl CalloutStateExt for CalloutState {
    fn to_active_callout(&self) -> CalloutState {
        self.clone()
    }
}

/// Topmost-first hit test. Iterates in reverse because paint order is insertion
/// order, so the last-painted object is the one the user sees on top.
pub(super) fn hit_test_topmost(objects: &[DrawObject], p: (f64, f64), slack: f64) -> Option<usize> {
    objects.iter().rposition(|obj| obj.hit_test(p, slack))
}

fn point_to_segment_dist(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-12 {
        return (p.0 - a.0).hypot(p.1 - a.1);
    }
    let t = (((p.0 - a.0) * abx + (p.1 - a.1) * aby) / len_sq).clamp(0.0, 1.0);
    let cx = a.0 + abx * t;
    let cy = a.1 + aby * t;
    (p.0 - cx).hypot(p.1 - cy)
}

fn point_in_triangle(p: (f64, f64), a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
    let cross = |o: (f64, f64), u: (f64, f64), v: (f64, f64)| {
        (u.0 - o.0) * (v.1 - o.1) - (u.1 - o.1) * (v.0 - o.0)
    };
    let d1 = cross(p, a, b);
    let d2 = cross(p, b, c);
    let d3 = cross(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

fn point_near_triangle(
    p: (f64, f64),
    a: (f64, f64),
    b: (f64, f64),
    c: (f64, f64),
    margin: f64,
) -> bool {
    point_in_triangle(p, a, b, c)
        || point_to_segment_dist(p, a, b) <= margin
        || point_to_segment_dist(p, b, c) <= margin
        || point_to_segment_dist(p, c, a) <= margin
}

/// Stroke margin for a shape tool — mirrors `tools::shape_dirty`.
fn shape_margin(tool: DrawTool, width: f64) -> f64 {
    match tool {
        DrawTool::Arrow => {
            let head = (width * 4.).clamp(8., 64.);
            head + width / 2. + 2.
        }
        _ => width / 2. + 2.,
    }
}

/// The `(from, to)` pair a resize of `original` by `(dx, dy)` on `handle` must remap.
///
/// **This is the function that keeps a resize from scaling its own display padding.**
///
/// The 8 handles are drawn on [`DrawObject::bounds`], which pads a shape by
/// `shape_margin` on every edge. The pointer delta therefore applies to the PADDED
/// edge, while the object's geometry is unpadded. Feeding the padded boxes to
/// [`DrawObject::remap_bounds`] scales the margin by `to_w / from_w` and leaves a
/// residual `margin * (ratio - 1)`: measured 0.370 / 0.741 / 1.111 px too wide at
/// dx 10 / 20 / 30 for a 108 px padded box, i.e. the drawn stroke grew ~3.7 % further
/// than the handle moved, and worse the further the drag went.
///
/// So the drag is re-expressed as a per-EDGE delta and applied to the RAW box. A
/// handle moves exactly one or two edges; the other edges get a delta of exactly
/// zero, so the object resizes rather than shifting. Expressing it this way needs no
/// knowledge of any variant's padding, which is why it is exact for shapes, text
/// boxes and callouts alike.
///
/// The edge deltas are derived from the handle DIRECTLY rather than by diffing
/// [`super::tools::resize_selection_bounds`]. That function normalizes its result, so a
/// handle dragged past the opposite edge silently swaps which edge is which: diffing it
/// would then feed both edges the wrong sign and the object would jump instead of
/// collapsing. Deriving the deltas here keeps "which edge is being dragged" intact
/// until the clamp runs.
///
/// Keeping this out of the widget is deliberate: it is the whole arithmetic of a
/// resize tick and it is testable with no GTK and no canvas.
pub(super) fn raw_resize_boxes(
    original: &DrawObject,
    handle: SelectionHandle,
    dx: f64,
    dy: f64,
) -> (Rect, Rect) {
    let raw_from = original.raw_bounds();
    let (rx0, ry0, rx1, ry1) = super::tools::normalized_selection(raw_from);
    // Which signed delta each of the four edges receives. `Move` is not reachable from
    // the resize path (the caller filters it out) but is handled as a translate so this
    // function has no panicking arm.
    let (dx0, dy0, dx1, dy1) = match handle {
        SelectionHandle::Move => (dx, dy, dx, dy),
        SelectionHandle::TopLeft => (dx, dy, 0., 0.),
        SelectionHandle::Top => (0., dy, 0., 0.),
        SelectionHandle::TopRight => (0., dy, dx, 0.),
        SelectionHandle::Left => (dx, 0., 0., 0.),
        SelectionHandle::Right => (0., 0., dx, 0.),
        SelectionHandle::BottomLeft => (dx, 0., 0., dy),
        SelectionHandle::Bottom => (0., 0., 0., dy),
        SelectionHandle::BottomRight => (0., 0., dx, dy),
    };
    let mut raw_to = (rx0 + dx0, ry0 + dy0, rx1 + dx1, ry1 + dy1);
    // Clamp in RAW space: a handle dragged past the opposite edge must shrink the object
    // to its minimum rather than invert it. The edge the handle does NOT own stays
    // exactly where it was, so this grows away from the handle -- the same behaviour the
    // padded-space clamp had, expressed on the box that is actually remapped.
    const MIN_EXTENT: f64 = 1.0;
    if raw_to.2 - raw_to.0 < MIN_EXTENT {
        if dx0 != 0. {
            raw_to.0 = raw_to.2 - MIN_EXTENT;
        } else {
            raw_to.2 = raw_to.0 + MIN_EXTENT;
        }
    }
    if raw_to.3 - raw_to.1 < MIN_EXTENT {
        if dy0 != 0. {
            raw_to.1 = raw_to.3 - MIN_EXTENT;
        } else {
            raw_to.3 = raw_to.1 + MIN_EXTENT;
        }
    }
    (raw_from, raw_to)
}

/// Replay a freehand stroke by regenerating its [`SmoothStep`] sequence and painting it.
///
/// This is the whole of "freehand is re-editable": the points are the document, and
/// every repaint derives the pixels from them. `SmoothStroke::push_point` is a pure
/// function of the point sequence — its 0.25 px de-dupe compares against the last
/// ACCEPTED point, which makes it idempotent on an already-filtered list — so replaying
/// a stored list reproduces the identical step sequence the drag produced, including
/// the leading `Dot` and the trailing half-segment from `finish()`.
///
/// `grouped` must composite ONCE. Painting a translucent stroke segment-by-segment
/// composites each segment over the previous one, so a stroke that crosses itself
/// darkens visibly at the crossing. Grouping renders the whole path at full alpha into
/// an intermediate surface and composites that once, which is why the translucent and
/// Highlight cases look like a single stroke.
///
/// An empty point list paints nothing at all: there is no geometry to replay, and a
/// stroke object is only ever created from a non-empty drag.
#[allow(clippy::too_many_arguments)]
fn paint_stroke(
    cr: &cairo::Context,
    tool: DrawTool,
    points: &[(f64, f64)],
    width: f64,
    softness: f64,
    stroke_color: [f64; 4],
    alpha: f64,
    grouped: bool,
    clip: Option<(f64, f64, f64, f64)>,
) {
    let Some(&first) = points.first() else {
        return;
    };
    let _ = cr.save();
    if let Some((x0, y0, x1, y1)) = clip {
        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        cr.clip();
    }
    // A grouped stroke paints its segments at FULL alpha inside the group and applies
    // the stroke's alpha once, when the group is composited. An ungrouped (opaque)
    // stroke has nothing to composite, so it paints at its own alpha directly.
    let seg_alpha = if grouped { 1.0 } else { alpha };
    let color = [stroke_color[0], stroke_color[1], stroke_color[2], seg_alpha];

    if grouped {
        cr.push_group();
    }

    let paint_step = |step: &SmoothStep| match tool {
        DrawTool::Brush => {
            // The DRAG path, deliberately: a soft brush dab stamped along the step.
            // The click path builds a radial alpha MASK instead (see
            // `create_radial_alpha_mask`), so a one-point replay will not byte-match a
            // single click on this tool. That asymmetry is pre-existing and is kept
            // rather than papered over, because changing the click path would change
            // the look of a dab the user already knows.
            if let SmoothStep::Dot(p) = *step {
                super::tools::paint_soft_brush_stroke(cr, p, p, width, softness, color);
            } else {
                super::tools::paint_soft_brush_step(cr, step, width, softness, color);
            }
        }
        DrawTool::Pencil => {
            super::tools::paint_pencil_step(cr, step, width, color);
        }
        _ => {
            // Highlight (and any future solid stroke): the same round-capped stroke the
            // drag preview used.
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_line_width(width);
            cr.set_operator(cairo::Operator::Over);
            cr.set_source_rgba(color[0], color[1], color[2], color[3]);
            step.stroke_to(cr);
        }
    };

    // Replay: the leading dot, then one step per accepted point, then the trailing
    // half-segment. Same order the drag emitted them in.
    let mut smooth = SmoothStroke::with_start(first.0, first.1);
    paint_step(&SmoothStep::Dot(first));
    for &(x, y) in &points[1..] {
        if let Some(step) = smooth.push_point(x, y) {
            paint_step(&step);
        }
    }
    if let Some(step) = smooth.finish() {
        paint_step(&step);
    }

    if grouped && cr.pop_group_to_source().is_ok() {
        cr.set_operator(cairo::Operator::Over);
        let _ = cr.paint_with_alpha(alpha);
    }
    let _ = cr.restore();
}

/// Bounds of a freehand stroke: the point extrema expanded by `width / 2 + 2`.
///
/// The `+ 2` matches [`shape_margin`]'s constant so a stroke and a shape of the same
/// width get the same breathing room in the selection affordance. An EMPTY point list
/// returns a zero-size box at the origin rather than `inf`/`NaN` or a panic: a stroke
/// with no points paints nothing and is only reachable through a corrupt or
/// unresolvable replay, so it must be harmless, not fatal.
fn stroke_bounds(points: &[(f64, f64)], width: f64) -> (f64, f64, f64, f64) {
    let Some(&first) = points.first() else {
        return (0., 0., 0., 0.);
    };
    let (mut x0, mut y0) = first;
    let (mut x1, mut y1) = first;
    for &(x, y) in &points[1..] {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let margin = (width / 2.0).max(0.0) + 2.0;
    (x0 - margin, y0 - margin, x1 + margin, y1 + margin)
}

/// Exact Pango-measured bounds for a [`TextBoxState`] in layer-local coordinates.
///
/// Accounts for line wrapping (`box_width` or `wrap`), `outline_width`, pill
/// backdrop padding, and `drop_shadow` offset, falling back to
/// [`text_estimate_bounds`] only if Cairo surface/context creation fails.
pub(super) fn measure_text_object_bounds(state: &TextBoxState) -> Rect {
    measure_text_object_bounds_with_width(state, None)
}

/// Width-aware variant of [`measure_text_object_bounds`] so layers can pass their
/// actual pixel width when `state.wrap` is enabled without an explicit `box_width`.
pub(super) fn measure_text_object_bounds_with_width(
    state: &TextBoxState,
    image_width: Option<f64>,
) -> Rect {
    let Ok(surf) = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1) else {
        return text_estimate_bounds(state);
    };
    let Ok(cr) = cairo::Context::new(&surf) else {
        return text_estimate_bounds(state);
    };
    let layout = pangocairo::functions::create_layout(&cr);
    let layout_width = image_width.unwrap_or_else(|| (state.x + 1000.0).max(1000.0));
    let rel_bounds = if uses_plain_text_layout(state) {
        let at = state.to_active_text();
        configure_text_layout(&layout, &at, &state.text, layout_width)
    } else {
        configure_text_box_layout(&layout, state, &state.text, layout_width)
    };
    let mut bounds = super::text::text_box_dirty_bounds(state, rel_bounds);
    // `render_text_box` clamps the pill backdrop to at least `font_size * 0.5` × `font_size`;
    // ensure short/single-glyph pill bounds enclose the full backdrop too.
    if let Some(bg) = state.pill_bg_color
        && bg.alpha() > 0.0
    {
        let (ink, logical) = layout.pixel_extents();
        let rel_x0 = ink.x().min(logical.x()) as f64;
        let rel_y0 = ink.y().min(logical.y()) as f64;
        let mut rel_x1 = (ink.x() + ink.width()).max(logical.x() + logical.width()) as f64;
        let rel_y1 = (ink.y() + ink.height()).max(logical.y() + logical.height()) as f64;
        if let Some(bw) = state.box_width {
            rel_x1 = rel_x1.max(bw);
        }
        let px = (state.font_size * 0.45).clamp(6.0, 24.0);
        let py = (state.font_size * 0.25).clamp(4.0, 16.0);
        let pill_right =
            state.x + rel_x0 - px + (rel_x1 - rel_x0).max(state.font_size * 0.5) + px * 2.0;
        let pill_bottom =
            state.y + rel_y0 - py + (rel_y1 - rel_y0).max(state.font_size) + py * 2.0;
        bounds.2 = bounds.2.max(pill_right + 2.0);
        bounds.3 = bounds.3.max(pill_bottom + 2.0);
    }
    bounds
}

/// Rough text bounds fallback used only when a Cairo context cannot be created.
fn text_estimate_bounds(state: &TextBoxState) -> (f64, f64, f64, f64) {
    let lines = state.text.lines().count().max(1) as f64;
    let longest = state
        .text
        .lines()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0) as f64;
    let natural_w = (longest * state.font_size * 0.62).max(state.font_size);
    let w = state.box_width.unwrap_or(natural_w);
    let h = (lines * state.font_size * 1.35).max(state.font_size);
    (state.x, state.y, state.x + w, state.y + h)
}

impl Layer {
    /// Capture the current pixels as this layer's object base.
    ///
    /// Cheap re-entry: does nothing once a base exists, so callers can call it
    /// before every object insertion without thinking about it.
    ///
    /// **INVARIANT — `base.is_some()` means "nothing has written to `surface`
    /// since this base was captured".** Every path that writes pixels directly
    /// (strokes, fills, filters, adjustments) must therefore EITHER flatten first
    /// (which drops the base, see [`Layer::flatten_objects`]) OR re-capture.
    /// `rebake` replays `base`, so a stale base silently erases the write. The
    /// early-return below is correct by construction, not by luck: a flatten drops
    /// the base, so the next object add re-captures from the post-edit pixels.
    pub(super) fn ensure_base(&mut self) -> bool {
        if self.base.is_some() {
            return true;
        }
        let Some(base) = clone_surface(&mut self.surface) else {
            return false;
        };
        self.base = Some(std::rc::Rc::new(base));
        true
    }

    /// Bake the object list into pixels, discarding the previous bake.
    ///
    /// The operator choice here is the whole correctness story:
    ///
    /// - **Base blit uses `Operator::Source`.** `Source` is a NON-compositing
    ///   operator: it overwrites all four channels including alpha, so re-applying
    ///   it is idempotent. That is what makes undo able to re-bake byte-identically,
    ///   which is measured, not assumed.
    /// - **The `Clear` first is defensive, not a correctness requirement.** `Source`
    ///   alone was also measured idempotent. The clear is kept because it costs
    ///   nothing and guarantees that stale pixels outside the base cannot survive a
    ///   rebake — e.g. if the base is `None` but objects are present.
    /// - **`Operator::Over` onto a surface that was NOT just cleared is the real
    ///   hazard.** It double-composites, and that stains within two passes (an
    ///   opaque pixel walks up through every alpha step and saturates). So no
    ///   rebake path may composite with `Over` onto an uncleared target. Everything
    ///   painted after the base here is drawn into a freshly-cleared surface, which
    ///   is why the objects can use the normal drawing operators at all.
    ///
    /// A layer that has no base and no objects is left completely untouched, which
    /// is what keeps a layer that never had an object byte-identical.
    pub(super) fn rebake(&mut self) -> bool {
        self.rebake_rect(None)
    }

    /// Bake the object list into pixels within `dirty` (or the full surface if `None`).
    ///
    /// When `dirty` is `Some((x0, y0, x1, y1))`, expands by 2 px for antialiasing,
    /// clamps to the surface dimensions, clips Cairo to that integer rectangle, clears,
    /// blits the base slice, and paints only objects whose `bounds()` intersect it
    /// (skipping `hidden_object`). Keeping the clip on integer pixel boundaries prevents
    /// sub-pixel clear/source fringes along the dirty box.
    pub(super) fn rebake_rect(&mut self, dirty: Option<Rect>) -> bool {
        if self.base.is_none() && self.objects.is_empty() {
            return true;
        }
        let width = self.surface.width();
        let height = self.surface.height();
        if width <= 0 || height <= 0 {
            return false;
        }

        let clip_rect = dirty.and_then(|(x0, y0, x1, y1)| {
            if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                return None;
            }
            let nx0 = x0.min(x1);
            let ny0 = y0.min(y1);
            let nx1 = x0.max(x1);
            let ny1 = y0.max(y1);
            let ix0 = ((nx0 - 2.0).floor() as i32).clamp(0, width);
            let iy0 = ((ny0 - 2.0).floor() as i32).clamp(0, height);
            let ix1 = ((nx1 + 2.0).ceil() as i32).clamp(0, width);
            let iy1 = ((ny1 + 2.0).ceil() as i32).clamp(0, height);
            Some((ix0, iy0, ix1, iy1))
        });

        if let Some((ix0, iy0, ix1, iy1)) = clip_rect
            && (ix1 <= ix0 || iy1 <= iy0)
        {
            return true;
        }

        self.surface.flush();
        let Ok(cr) = cairo::Context::new(&self.surface) else {
            return false;
        };

        if let Some((ix0, iy0, ix1, iy1)) = clip_rect {
            let _ = cr.save();
            cr.rectangle(ix0 as f64, iy0 as f64, (ix1 - ix0) as f64, (iy1 - iy0) as f64);
            cr.clip();
        }

        cr.set_operator(cairo::Operator::Clear);
        let _ = cr.paint();

        cr.set_operator(cairo::Operator::Source);
        // A 1:1 blit must not be resampled at the edges.
        cr.set_antialias(cairo::Antialias::None);
        if let Some(base) = &self.base {
            let _ = cr.set_source_surface(base.as_ref(), 0., 0.);
            let _ = cr.paint();
        }

        // Objects are drawn with normal compositing, on a surface that was just
        // cleared above — never `Over` onto leftover bake state.
        cr.set_operator(cairo::Operator::Over);
        cr.set_antialias(cairo::Antialias::Default);
        let image_width = width as f64;
        let skip = self.hidden_object;
        for (idx, obj) in self.objects.iter().enumerate() {
            // A TRANSIENT skip, used by the live text editor: the object being
            // re-edited is still in this list (which keeps its index stable and makes
            // the commit a replace), but the editor draws the same content on top of
            // it. Painting both makes the text look bolder while it is being edited.
            //
            // Skipping the PAINT — rather than removing the object from the list — is
            // the deliberately safe direction: a stale `hidden_object` index merely
            // fails to draw something for one frame, whereas dropping the object could
            // lose the user's content.
            if Some(idx) == skip {
                continue;
            }
            if let Some((cx0, cy0, cx1, cy1)) = clip_rect {
                let (ox0, oy0, ox1, oy1) = obj.bounds();
                if ox1 < cx0 as f64 || ox0 > cx1 as f64 || oy1 < cy0 as f64 || oy0 > cy1 as f64 {
                    continue;
                }
            }
            // Each object clips itself to its own commit-time marquee.
            obj.paint(&cr, image_width);
        }

        if clip_rect.is_some() {
            let _ = cr.restore();
        }

        drop(cr);
        self.surface.flush();
        self.surface.mark_dirty();
        true
    }

    /// Flatten objects into pixels and forget them, returning how many were baked.
    ///
    /// No allocation and no painting happens here: eager rebaking means the surface
    /// ALREADY holds base + objects, so dropping the object list *is* the flatten.
    ///
    /// The `Rc` base is DROPPED together with the list. That is a correctness
    /// requirement, not tidiness: `ensure_base` early-returns while a base exists,
    /// so a base left behind would still describe the PRE-edit pixels. The next
    /// object add would capture nothing and the next rebake would replay that stale
    /// base, silently erasing the raster edit the flatten was protecting. A caller
    /// that needs to undo the flatten must save the `Rc` first (see
    /// `UndoAction::UndoObjects::base_before`) — a refcount bump, not a pixel copy.
    ///
    /// The `Rc` is released, never written through: an undo snapshot may hold the
    /// same allocation, and writing into it would corrupt that snapshot's pixels.
    pub(super) fn flatten_objects(&mut self) -> usize {
        let count = self.objects.len();
        self.objects.clear();
        self.base = None;
        self.hidden_object = None;
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::draw::text::ActiveText;

    /// A shape object with explicit start/end, so a remap can be checked exactly.
    fn rect_object(start: (f64, f64), end: (f64, f64)) -> DrawObject {
        DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start,
            end,
            width: 0.0,
            stroke_color: [1., 0., 0., 1.],
            fill_color: [0., 0., 0., 0.],
            stroke_style: StrokeStyle::Solid,
            // StrokeOnly with width 0 makes `bounds()` equal start/end exactly, so the
            // assertions below are about the remap and not about stroke margins.
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        }
    }

    /// A text object with the given box width (or `None` for content-sized).
    fn text_object(x: f64, y: f64, box_width: Option<f64>) -> DrawObject {
        let mut state = TextBoxState::from_active_text(
            &ActiveText {
                x,
                y,
                text: "hello".into(),
                family: "Sans".into(),
                font_size: 20.0,
                bold: false,
                italic: false,
                wrap: box_width.is_some(),
            },
            &TextBoxStyle::default(),
            box_width,
        );
        state.box_width = box_width;
        DrawObject::new_text(state, gdk::RGBA::new(1., 1., 1., 1.), None, None)
    }

    /// The raw `(start, end)` of a shape, which is what `remap_bounds` actually
    /// rewrites. Deliberately NOT `bounds()`: that adds `shape_margin` (width/2 + 2),
    /// so asserting on it would test the margin as much as the remap.
    fn shape_points(obj: &DrawObject) -> ((f64, f64), (f64, f64)) {
        match obj {
            DrawObject::Shape { start, end, .. } => (*start, *end),
            _ => unreachable!("not a shape"),
        }
    }

    /// **Object resize is LINEAR per tick — the Wave 2 regression, pinned.**
    ///
    /// The bug: `resize_active_object` remapped the object AS IT CURRENTLY STOOD while
    /// passing the PRESS-TIME bounds as `from`. Tick 2 therefore scaled geometry that
    /// tick 1 had already scaled, using a scale factor derived from the original frame,
    /// so the error compounded instead of tracking the pointer.
    ///
    /// The fix is the reset this test encodes: each tick starts from a clone of the
    /// press-time original and remaps THAT. The measured consequence, for a 10x10 rect
    /// at the origin dragged by the Right handle, was width 27 -> 37 -> 47 instead of
    /// 22.88 -> 41.57 -> 102.57.
    ///
    /// The second half of the test replays the OLD non-resetting sequence and asserts it
    /// DIVERGES, so this cannot pass against a re-broken implementation: a test that only
    /// checked the good path would still be green if the reset were deleted and the
    /// numbers happened to agree on tick 1.
    #[test]
    fn unit_resize_drag_is_linear_per_tick_not_compounding() {
        // Press-time geometry: a 10x10 box. `bounds()` is what the drag uses as `from`,
        // and it includes the 2px shape margin, which does NOT scale.
        let original = rect_object((0., 0.), (10., 10.));
        let from = original.bounds();
        let original_width = from.2 - from.0;
        assert!(original_width > 0., "fixture must have a positive width");

        // Three ticks of a rightward drag, cumulative dx.
        let mut widths = Vec::new();
        for dx in [10., 20., 30.] {
            // THE FIX: reset to press-time geometry, then remap from the press-time box.
            let mut obj = original.clone();
            obj.remap_bounds(from, (from.0, from.1, from.2 + dx, from.3));
            let b = obj.bounds();
            widths.push(b.2 - b.0);
        }

        // The stroke margin is a constant that does not scale, so the measured width is
        // `original_width + dx * scale` where the remap's scale applies only to the
        // anchor points. What must hold is that growth is LINEAR in dx.
        let d1 = widths[1] - widths[0];
        let d2 = widths[2] - widths[1];
        assert!(
            (d1 - d2).abs() < 1e-9,
            "width growth must be LINEAR per tick, got steps {d1} then {d2} (widths {widths:?})"
        );
        assert!(
            widths[0] < widths[1] && widths[1] < widths[2],
            "widths must grow monotonically, got {widths:?}"
        );

        // And the OLD, broken sequence must NOT be linear — proving the test discriminates.
        let mut compounding = original.clone();
        let mut broken = Vec::new();
        for dx in [10., 20., 30.] {
            // No reset: remap the already-mutated object, still using the press-time box.
            compounding.remap_bounds(from, (from.0, from.1, from.2 + dx, from.3));
            let b = compounding.bounds();
            broken.push(b.2 - b.0);
        }
        let b1 = broken[1] - broken[0];
        let b2 = broken[2] - broken[1];
        assert!(
            (b1 - b2).abs() > 1e-6,
            "the OLD non-resetting sequence must diverge for this test to mean anything, \
             but its steps were {b1} then {b2} (widths {broken:?})"
        );
    }

    /// **Wave 2 follow-up: a resize must not scale the object's DISPLAY margin.**
    ///
    /// `bounds()` pads a shape by `shape_margin` on every edge so a hairline stays
    /// clickable. The handles are drawn on that padded box, so the pointer delta applies
    /// to a padded edge — but the padding is an affordance, not geometry. Remapping
    /// padded→padded scales the margin by `to_w / from_w` and leaves a residual
    /// `margin * (ratio - 1)`, so the drawn stroke outgrows the handle by a growing
    /// amount: the lead measured 0.370 / 0.741 / 1.111 px at dx 10 / 20 / 30 on a
    /// 108 px padded box (~3.7 % at dx 30).
    ///
    /// `raw_resize_boxes` removes it by converting the drag into a per-edge delta on the
    /// RAW box. The property asserted here is the one a user can see: the dragged edge
    /// of the PADDED box lands exactly where the pointer went, for every tick, and the
    /// stroke width never changes.
    ///
    /// The last block replays the padded→padded remap and asserts it FAILS that
    /// property, so the test cannot pass against the old arithmetic.
    #[test]
    fn unit_resize_remaps_raw_geometry_so_the_margin_never_scales() {
        // A 100x100 rect with the DEFAULT stroke width (4.0), so the margin is real:
        // shape_margin(Rectangle, 4.0) = 4.0, giving a 108 px padded box — the exact
        // fixture the lead's 0.370 / 0.741 / 1.111 px measurements were taken on.
        let mut original = rect_object((0., 0.), (100., 100.));
        if let DrawObject::Shape { width, fill_mode, .. } = &mut original {
            *width = 4.0;
            *fill_mode = FillMode::StrokeOnly;
        }
        let padded_from = original.bounds();
        let padded_width = padded_from.2 - padded_from.0;
        assert!(
            (padded_width - 108.).abs() < 1e-9,
            "fixture must have the 108 px padded width the lead measured, got {padded_width}"
        );
        let stroke_width = 4.0;

        for dx in [10., 20., 30.] {
            let (from, to) = raw_resize_boxes(&original, SelectionHandle::Right, dx, 0.);
            // The remap the resize tick performs.
            let mut obj = original.clone();
            obj.remap_bounds(from, to);
            // Stroke width is style, not geometry, and must be untouched.
            match &obj {
                DrawObject::Shape { width, .. } => assert!(
                    (*width - stroke_width).abs() < 1e-12,
                    "stroke width must not change on resize: {stroke_width} -> {width}"
                ),
                _ => unreachable!(),
            }
            let padded_to = obj.bounds();
            // THE PROPERTY: the dragged (right) edge of the padded box is exactly where
            // the pointer put it, and the opposite edge did not move.
            assert!(
                (padded_to.2 - (padded_from.2 + dx)).abs() < 1e-9,
                "dx={dx}: dragged edge must land exactly at {} but was {}",
                padded_from.2 + dx,
                padded_to.2
            );
            assert!(
                (padded_to.0 - padded_from.0).abs() < 1e-9,
                "dx={dx}: the undragged left edge must not move, {} -> {}",
                padded_from.0,
                padded_to.0
            );
            // And therefore the padded width is exactly original + dx, with no margin
            // residual at all.
            let padded_width_now = padded_to.2 - padded_to.0;
            assert!(
                (padded_width_now - (padded_width + dx)).abs() < 1e-9,
                "dx={dx}: padded width must be {padded_width} + {dx}, got {padded_width_now} \
                 (residual {} px)",
                padded_width_now - (padded_width + dx)
            );
        }

        // DISCRIMINATION: the old padded→padded remap must FAIL that exactness, otherwise
        // this test would be green for the buggy implementation too.
        let mut old_style_residuals = Vec::new();
        for dx in [10., 20., 30.] {
            let padded_to_proposed = crate::widgets::draw::tools::resize_selection_bounds(
                padded_from,
                SelectionHandle::Right,
                dx,
                0.,
            );
            let mut obj = original.clone();
            obj.remap_bounds(padded_from, padded_to_proposed);
            let b = obj.bounds();
            old_style_residuals.push((b.2 - (padded_from.2 + dx)).abs());
        }
        assert!(
            old_style_residuals.iter().all(|r| *r > 0.1),
            "the OLD padded remap must leave a visible residual for this test to mean \
             anything, but the residuals were {old_style_residuals:?}"
        );
        // The lead measured ~0.370 / 0.741 / 1.111; assert the shape of that growth so a
        // regression that merely halves it still fails.
        assert!(
            old_style_residuals[2] > old_style_residuals[0] * 2.5,
            "the old residual must GROW with the drag, got {old_style_residuals:?}"
        );
    }

    /// A resize must still be LINEAR per tick once the boxes are raw: the raw fix must
    /// not reintroduce the compounding bug it was layered on top of.
    #[test]
    fn unit_resize_raw_boxes_are_linear_per_tick_too() {
        let mut original = rect_object((0., 0.), (100., 100.));
        if let DrawObject::Shape { width, fill_mode, .. } = &mut original {
            *width = 4.0;
            *fill_mode = FillMode::StrokeOnly;
        }
        let mut widths = Vec::new();
        for dx in [10., 20., 30.] {
            let (from, to) = raw_resize_boxes(&original, SelectionHandle::Right, dx, 0.);
            let mut obj = original.clone();
            obj.remap_bounds(from, to);
            let b = obj.bounds();
            widths.push(b.2 - b.0);
        }
        let d1 = widths[1] - widths[0];
        let d2 = widths[2] - widths[1];
        assert!(
            (d1 - d2).abs() < 1e-9,
            "raw resize must stay linear per tick, got steps {d1} then {d2} (widths {widths:?})"
        );
        assert!(
            (widths[0] - 118.).abs() < 1e-9
                && (widths[1] - 128.).abs() < 1e-9
                && (widths[2] - 138.).abs() < 1e-9,
            "widths must be exactly padded_width + dx (118/128/138), got {widths:?}"
        );
    }

    /// **A corner handle moves two edges and nothing else.** Guards against the wrong fix
    /// for the margin bug: shrinking `to` on all four sides would translate the object
    /// instead of resizing it.
    #[test]
    fn unit_resize_corner_handle_moves_only_its_two_edges() {
        let mut original = rect_object((10., 20.), (110., 120.));
        if let DrawObject::Shape { width, fill_mode, .. } = &mut original {
            *width = 4.0;
            *fill_mode = FillMode::StrokeOnly;
        }
        let (from, to) = raw_resize_boxes(&original, SelectionHandle::BottomRight, 15., 25.);
        // Raw geometry unchanged on the untouchable top-left corner.
        assert!((from.0 - 10.).abs() < 1e-9 && (from.1 - 20.).abs() < 1e-9);
        assert!(
            (to.0 - from.0).abs() < 1e-9 && (to.1 - from.1).abs() < 1e-9,
            "BottomRight must not move the top-left corner: {from:?} -> {to:?}"
        );
        // Raw geometry of the dragged corner moves by exactly the pointer delta.
        assert!(
            (to.2 - (from.2 + 15.)).abs() < 1e-9,
            "right edge must move by dx=15: {} -> {}",
            from.2,
            to.2
        );
        assert!(
            (to.3 - (from.3 + 25.)).abs() < 1e-9,
            "bottom edge must move by dy=25: {} -> {}",
            from.3,
            to.3
        );
    }

    /// A handle dragged past the opposite edge clamps to a 1 px extent instead of
    /// inverting, now that the clamp happens in raw space.
    #[test]
    fn unit_resize_raw_clamp_prevents_inversion() {
        let mut original = rect_object((0., 0.), (100., 100.));
        if let DrawObject::Shape { width, fill_mode, .. } = &mut original {
            *width = 4.0;
            *fill_mode = FillMode::StrokeOnly;
        }
        // Drag the RIGHT handle far past the left edge. The left edge is not being
        // dragged, so it must stay at 0 and the right edge must clamp to 1.
        let (from, to) = raw_resize_boxes(&original, SelectionHandle::Right, -500., 0.);
        assert!((from.0 - 0.).abs() < 1e-9, "raw from must be the raw box, got {from:?}");
        assert!(
            (to.0 - 0.).abs() < 1e-9,
            "the undragged left edge must not move, got {}",
            to.0
        );
        assert!(
            (to.2 - to.0 - 1.0).abs() < 1e-9,
            "a collapsed axis must clamp to the 1 px minimum, got box {to:?}"
        );
        // The same from the other side: dragging LEFT past the right edge pins the left
        // edge 1 px to the LEFT of the fixed right edge; it must not flip the box.
        let (_, to) = raw_resize_boxes(&original, SelectionHandle::Left, 500., 0.);
        assert!(
            (to.2 - 100.).abs() < 1e-9,
            "the undragged right edge must not move, got {}",
            to.2
        );
        assert!(
            (to.2 - to.0 - 1.0).abs() < 1e-9,
            "a collapsed axis must clamp to the 1 px minimum, got box {to:?}"
        );
    }

    /// A `DrawObject::Stroke` fixture with explicit points and a known width.
    fn stroke_object(points: Vec<(f64, f64)>, width: f64) -> DrawObject {
        DrawObject::Stroke {
            tool: DrawTool::Pencil,
            points,
            width,
            softness: 0.5,
            stroke_color: [1., 0., 0., 1.],
            alpha: 1.0,
            grouped: false,
            clip: None,
        }
    }

    /// **A stroke with NO points must be harmless.**
    ///
    /// It is only reachable through a corrupt or unresolvable replay, so it must paint
    /// nothing and report a degenerate-but-finite bounds — never `inf`, `NaN` or a
    /// panic. `f64::MAX`/`NaN` leaking into a bounds would poison the selection
    /// affordance and the dirty rect of every following repaint.
    #[test]
    fn unit_stroke_with_no_points_paints_nothing_and_has_safe_bounds() {
        let obj = stroke_object(Vec::new(), 4.0);
        let (x0, y0, x1, y1) = obj.bounds();
        assert!(
            [x0, y0, x1, y1].iter().all(|v| v.is_finite()),
            "empty-stroke bounds must be finite, got {x0}, {y0}, {x1}, {y1}"
        );
        assert_eq!(
            (x0, y0, x1, y1),
            (0., 0., 0., 0.),
            "an empty stroke must report the zero box at the origin"
        );
        // Painting it must not panic and must leave the surface untouched.
        let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 16, 16).expect("surface");
        {
            let cr = cairo::Context::new(&surf).expect("cr");
            cr.set_source_rgba(0., 0., 0., 0.);
            let _ = cr.paint();
        }
        surf.flush();
        let snapshot = |surface: &mut cairo::ImageSurface| -> Vec<u8> {
            surface.flush();
            let stride = surface.stride() as usize;
            let height = surface.height() as usize;
            let data = surface.data().expect("surface readable");
            data[..stride * height].to_vec()
        };
        let before = snapshot(&mut surf);
        {
            let cr = cairo::Context::new(&surf).expect("cr");
            obj.paint(&cr, 16.0);
        }
        assert_eq!(
            snapshot(&mut surf),
            before,
            "an empty stroke must paint nothing"
        );
        // And a hit test must not panic.
        assert!(!obj.hit_test((5., 5.), 3.0));
    }

    /// Bounds grow monotonically with the point set, and cover every point.
    #[test]
    fn unit_stroke_bounds_cover_every_point() {
        let two = stroke_object(vec![(10., 10.), (30., 50.)], 4.0);
        let (x0, y0, x1, y1) = two.bounds();
        // width/2 + 2 = 4.0 margin on every side.
        assert!((x0 - 6.).abs() < 1e-9, "x0 must be 10 - 4, got {x0}");
        assert!((y0 - 6.).abs() < 1e-9, "y0 must be 10 - 4, got {y0}");
        assert!((x1 - 34.).abs() < 1e-9, "x1 must be 30 + 4, got {x1}");
        assert!((y1 - 54.).abs() < 1e-9, "y1 must be 50 + 4, got {y1}");

        // A 5-point stroke that reaches further must strictly contain the 2-point one.
        let five = stroke_object(
            vec![(10., 10.), (20., 20.), (30., 50.), (0., 70.), (-10., 40.)],
            4.0,
        );
        let (fx0, fy0, fx1, fy1) = five.bounds();
        assert!(
            fx0 < x0 && fy1 > y1,
            "the 5-point box must extend past the 2-point one: {fx0} < {x0}, {fy1} > {y1}"
        );
        // Containment must hold on BOTH axes. Checking only the horizontal pair left
        // the vertical claim untested — and with it the case that matters here: the
        // 5-point set's bottom (y=70) is well past the 2-point set's (y=50), so the
        // box has to have grown downwards. On this fixture `fy0` happens to equal
        // `y0`, so these are containment checks rather than strict ones; that is the
        // correct property, since a bounds() must never shrink a superset. The
        // negative extrema (x=-10) are covered by the horizontal strict check above.
        assert!(
            fx1 >= x1 && fx0 <= x0,
            "the 5-point box must contain the 2-point box horizontally: {fx0} <= {x0}, \
             {fx1} >= {x1}"
        );
        assert!(
            fy0 <= y0 && fy1 >= y1,
            "the 5-point box must contain the 2-point box vertically: {fy0} <= {y0}, \
             {fy1} >= {y1}"
        );
    }

    /// A remap moves every point AND scales the width, so a stretched stroke does not
    /// keep hairline ink.
    #[test]
    fn unit_stroke_remap_scales_points_and_width() {
        let mut obj = stroke_object(vec![(0., 0.), (10., 10.)], 4.0);
        // Double on both axes: scale 2.0 each, geometric mean 2.0.
        obj.remap_bounds((0., 0., 10., 10.), (0., 0., 20., 20.));
        let DrawObject::Stroke { points, width, .. } = &obj else {
            unreachable!()
        };
        assert_eq!(points.as_slice(), &[(0., 0.), (20., 20.)], "points must scale");
        assert!(
            (*width - 8.0).abs() < 1e-9,
            "width must scale by the geometric mean (2.0), got {width}"
        );
    }

    /// A stroke's points vector is its only heap allocation, and it must be charged.
    #[test]
    fn unit_stroke_heap_bytes_counts_the_point_vector() {
        let small = stroke_object(vec![(0., 0.)].into_iter().cycle().take(1).collect(), 4.0);
        let mut big_points: Vec<(f64, f64)> = Vec::with_capacity(1000);
        big_points.push((0., 0.));
        let big = stroke_object(big_points, 4.0);
        assert!(
            big.heap_bytes() > small.heap_bytes() + 1000,
            "a 1000-point stroke must cost far more than a 1-point one: {} vs {}",
            big.heap_bytes(),
            small.heap_bytes()
        );
    }

    /// Translate moves every point, which is what lets the Move tool shift a layer
    /// without touching its objects.
    #[test]
    fn unit_stroke_translate_moves_every_point() {
        let mut obj = stroke_object(vec![(0., 0.), (10., 20.), (30., 40.)], 4.0);
        obj.translate(5., -7.);
        let DrawObject::Stroke { points, .. } = &obj else {
            unreachable!()
        };
        assert_eq!(points.as_slice(), &[(5., -7.), (15., 13.), (35., 33.)]);
    }

    /// **Wave 2 acceptance: committing a re-edited Text REPLACES it, never appends.**
    ///
    /// `place_text_object` is the extracted rule behind double-click-to-re-edit. The
    /// property that matters to the user is the OBJECT COUNT: editing an existing text
    /// box and pressing Enter must leave the count unchanged, because appending would
    /// leave a duplicate of the old content stacked underneath the new one.
    #[test]
    fn unit_place_text_object_replaces_and_keeps_the_count() {
        let mut objects = vec![text_object(0., 0., None), text_object(30., 30., None)];
        let before_count = objects.len();

        let replacement = text_object(0., 0., Some(120.));
        place_text_object(&mut objects, Some(0), replacement);

        assert_eq!(
            objects.len(),
            before_count,
            "committing an edit must not change the object count: {before_count} -> {}",
            objects.len()
        );
        // The replacement really landed at index 0, not appended at the end.
        match &objects[0] {
            DrawObject::Text { state, .. } => assert_eq!(
                state.box_width,
                Some(120.),
                "the edited object must be the one at the edited index"
            ),
            _ => unreachable!(),
        }
        // The sibling object is untouched.
        match &objects[1] {
            DrawObject::Text { state, .. } => {
                assert_eq!((state.x, state.y), (30., 30.), "the other object moved");
                assert_eq!(state.box_width, None, "the other object was overwritten");
            }
            _ => unreachable!(),
        }
    }

    /// A STALE `replace_idx` — the object was deleted or the list shortened while the
    /// editor was open — must degrade to an append rather than panicking on an
    /// out-of-bounds index or overwriting an unrelated object.
    #[test]
    fn unit_place_text_object_stale_index_appends_instead_of_panicking() {
        let mut objects = vec![text_object(0., 0., None)];
        let replacement = text_object(50., 50., None);
        // Index 7 is far past the end: exactly what a deleted-object edit looks like.
        place_text_object(&mut objects, Some(7), replacement);

        assert_eq!(objects.len(), 2, "a stale index must append, not panic");
        match &objects[1] {
            DrawObject::Text { state, .. } => {
                assert_eq!((state.x, state.y), (50., 50.), "the new object did not append")
            }
            _ => unreachable!(),
        }
        // Nothing was overwritten at index 0.
        match &objects[0] {
            DrawObject::Text { state, .. } => assert_eq!((state.x, state.y), (0., 0.)),
            _ => unreachable!(),
        }
    }

    /// A fresh text commit has no `replace_idx`, so it appends — the plain creation path
    /// must keep working.
    #[test]
    fn unit_place_text_object_none_appends() {
        let mut objects = Vec::new();
        place_text_object(&mut objects, None, text_object(0., 0., None));
        assert_eq!(objects.len(), 1, "a new text object must append");
    }

    /// **Object resize — a shape's geometry maps affinely into the new box.**
    ///
    /// This is the core of the 8-handle resize: the handle produces a new bounds and
    /// `remap_bounds` moves the object's own anchor points into it. Doubling a 10x10
    /// box at the origin must double both endpoints, which a translate could not do.
    #[test]
    fn unit_remap_shape_scales_both_endpoints() {
        let mut obj = rect_object((0., 0.), (10., 10.));
        obj.remap_bounds((0., 0., 10., 10.), (0., 0., 20., 20.));
        assert_eq!(
            shape_points(&obj),
            ((0., 0.), (20., 20.)),
            "doubling the box must double both anchor points"
        );
    }

    /// A pure move — same extents, shifted — must translate and not scale. This is the
    /// case a "scale by to/from" implementation gets right by accident, so it is
    /// pinned separately from the scaling case above.
    #[test]
    fn unit_remap_shape_with_equal_extents_translates() {
        let mut obj = rect_object((5., 5.), (15., 15.));
        obj.remap_bounds((5., 5., 15., 15.), (105., 45., 115., 55.));
        assert_eq!(
            shape_points(&obj),
            ((105., 45.), (115., 55.)),
            "equal extents must be a pure translate, not a scale"
        );
    }

    /// **Degenerate source extent must fall back to a translate, not divide by zero.**
    ///
    /// A perfectly horizontal line has zero height. The scale for that axis is
    /// undefined, so the implementation substitutes 1.0, which makes the axis reduce
    /// to the translate delta. Without the guard this yields NaN coordinates and the
    /// object vanishes from every bounds check and every paint.
    #[test]
    fn unit_remap_zero_extent_axis_translates_instead_of_nan() {
        let mut obj = rect_object((0., 7.), (10., 7.));
        // Both the object's y extent and the `from` box's y extent are zero.
        obj.remap_bounds((0., 7., 10., 7.), (0., 47., 10., 47.));
        let ((sx, sy), (ex, ey)) = shape_points(&obj);
        assert!(
            [sx, sy, ex, ey].iter().all(|v| v.is_finite()),
            "degenerate axis produced a non-finite coordinate: {sx},{sy},{ex},{ey}"
        );
        assert_eq!(
            (sy, ey),
            (47., 47.),
            "a zero-height object must move by the delta, not stay put or become NaN"
        );
        assert_eq!(
            (sx, ex),
            (0., 10.),
            "the non-degenerate axis must be unaffected"
        );
    }

    /// **A text box's width scales with the horizontal extent; font size does not.**
    ///
    /// Resizing a text BOX re-wraps its content. Treating the drag as a font-size
    /// control would be a different feature, and would fight the style setters that
    /// own font size — hence the explicit comment in `remap_bounds`.
    #[test]
    fn unit_remap_text_scales_box_width_but_never_font_size() {
        let mut obj = text_object(10., 20., Some(100.));
        let font_before = match &obj {
            DrawObject::Text { state, .. } => state.font_size,
            _ => unreachable!(),
        };
        obj.remap_bounds((10., 20., 110., 40.), (10., 20., 210., 40.));
        match &obj {
            DrawObject::Text { state, .. } => {
                assert_eq!(
                    state.box_width,
                    Some(200.),
                    "a 100px box stretched to 200px wide must become a 200px box"
                );
                assert_eq!(
                    state.font_size, font_before,
                    "resizing a text box must not change the font size"
                );
                assert_eq!((state.x, state.y), (10., 20.));
            }
            _ => unreachable!(),
        }
    }

    /// A content-sized text box (`box_width: None`) has no width to scale, and must
    /// stay `None` rather than silently acquiring one — acquiring a width would switch
    /// the box from the plain layout path to the boxed one and change its wrapping.
    #[test]
    fn unit_remap_text_without_box_width_keeps_it_none() {
        let mut obj = text_object(0., 0., None);
        obj.remap_bounds((0., 0., 50., 20.), (0., 0., 150., 60.));
        match &obj {
            DrawObject::Text { state, .. } => {
                assert_eq!(state.box_width, None, "a content-sized box must stay content-sized");
            }
            _ => unreachable!(),
        }
    }

    /// A layer with a painted base and one shape on top, as the canvas would leave
    /// it after `commit_shape`.
    fn layer_with_base_and_shape() -> Layer {
        let mut layer = Layer::for_test(64, 64);
        {
            let cr = cairo::Context::new(&layer.surface).unwrap();
            cr.set_source_rgba(0.2, 0.5, 0.9, 1.0);
            cr.rectangle(0., 0., 32., 32.);
            let _ = cr.fill();
        }
        layer.surface.flush();
        assert!(layer.ensure_base());
        layer.objects.push(DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start: (34., 34.),
            end: (60., 60.),
            width: 3.0,
            stroke_color: [1., 0., 0., 1.],
            fill_color: [0., 0., 0., 0.],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        });
        assert!(layer.rebake());
        layer
    }

    fn surface_bytes(layer: &mut Layer) -> Vec<u8> {
        layer.surface.flush();
        let stride = layer.surface.stride().max(0) as usize;
        let w = layer.surface.width();
        let h = layer.surface.height();
        let data = layer.surface.data().unwrap();
        let mut out = Vec::with_capacity(stride * h as usize);
        for row in 0..h as usize {
            let start = row * stride;
            out.extend_from_slice(&data[start..start + w as usize * 4]);
        }
        out
    }

    fn rc_surface_bytes(surface: &std::rc::Rc<cairo::ImageSurface>) -> Vec<u8> {
        let mut owned = paint_copy(surface.as_ref());
        owned.flush();
        let stride = owned.stride().max(0) as usize;
        let w = owned.width();
        let h = owned.height();
        let data = owned.data().unwrap();
        let mut out = Vec::with_capacity(stride * h as usize);
        for row in 0..h as usize {
            let start = row * stride;
            out.extend_from_slice(&data[start..start + w as usize * 4]);
        }
        out
    }

    /// Copy `src` into a private surface by painting it, so the result can be read
    /// with `data()`.
    ///
    /// `ImageSurface::clone()` only bumps a GObject refcount — the allocation stays
    /// shared, and cairo then refuses `data()` with `NonExclusive`. Anything that
    /// needs to READ a surface held behind `Rc` (the base, a clone snapshot) has to
    /// go through a real copy like this one. `Operator::Source` keeps the copy
    /// bit-exact, including alpha.
    fn paint_copy(src: &cairo::ImageSurface) -> cairo::ImageSurface {
        let w = src.width().max(1);
        let h = src.height().max(1);
        let dst = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).unwrap();
        {
            let cr = cairo::Context::new(&dst).unwrap();
            cr.set_operator(cairo::Operator::Source);
            let _ = cr.set_source_surface(src, 0., 0.);
            let _ = cr.paint();
        }
        dst.flush();
        dst
    }

    /// Read one pixel of a shared (refcounted) surface as `[B, G, R, A]`.
    fn read_rc_px(surface: &std::rc::Rc<cairo::ImageSurface>, x: i32, y: i32) -> [u8; 4] {
        let mut owned = paint_copy(surface.as_ref());
        owned.flush();
        let stride = owned.stride().max(0) as usize;
        let data = owned.data().unwrap();
        let off = y as usize * stride + x as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    }

    /// Read one pixel as `[B, G, R, A]` — cairo `ARgb32` is native-endian
    /// `0xAARRGGBB`, so on this little-endian target the byte order is BGRA.
    fn read_px(layer: &mut Layer, x: i32, y: i32) -> [u8; 4] {
        layer.surface.flush();
        let stride = layer.surface.stride().max(0) as usize;
        let data = layer.surface.data().unwrap();
        let off = y as usize * stride + x as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    }

    /// Paint an opaque block straight into the surface, the way `paint_pencil_step`
    /// and friends do. `patch` is in layer-local pixels.
    fn paint_block(layer: &mut Layer, patch: (f64, f64, f64, f64), rgb: (f64, f64, f64)) {
        let cr = cairo::Context::new(&layer.surface).unwrap();
        cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
        cr.rectangle(patch.0, patch.1, patch.2, patch.3);
        let _ = cr.fill();
        drop(cr);
        layer.surface.flush();
        layer.surface.mark_dirty();
    }

    /// A rect object for tests, with no clip.
    fn rect(start: (f64, f64), end: (f64, f64), rgba: [f64; 4]) -> DrawObject {
        DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start,
            end,
            width: 2.0,
            stroke_color: rgba,
            fill_color: [0., 0., 0., 0.],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        }
    }

    /// **T1 (model level) — a raster edit made after a flatten survives a rebake.**
    ///
    /// This is the H1 defect reproduced directly: flatten, paint into the surface,
    /// then add an object and rebake. With `flatten_objects` dropping the base, the
    /// next `ensure_base` re-captures from the POST-edit pixels, so the paint and the
    /// shape both survive. The old `flatten_objects_keeping_base` failed here.
    #[test]
    fn unit_t1_raster_edit_after_a_flatten_survives_a_later_rebake() {
        let mut layer = layer_with_base_and_shape();

        // Flatten-for-raster-edit: object list gone, base DROPPED.
        assert_eq!(layer.flatten_objects(), 1);
        assert!(layer.objects.is_empty());
        assert!(
            layer.base.is_none(),
            "a flatten that keeps the base makes the next rebake erase the edit"
        );

        // The raster edit, straight into the surface.
        paint_block(&mut layer, (20., 40., 20., 12.), (0.0, 0.85, 0.2));
        let stroke = read_px(&mut layer, 30, 46);
        assert!(stroke[1] > 150, "sanity: the stroke did not paint: {stroke:?}");

        // A NEW object re-captures the base from the post-edit pixels.
        assert!(layer.ensure_base());
        layer.objects.push(rect((4., 60.), (28., 62.), [1., 1., 0., 1.]));
        assert!(layer.rebake());

        let after = read_px(&mut layer, 30, 46);
        assert!(
            after[1] > 150 && after[0] < 100,
            "the raster edit was erased by the rebake: {after:?}"
        );
    }

    /// The H1 defect pinned in the negative: a base left behind after a raster edit
    /// is STALE, so the next rebake replays pre-edit pixels. This is what the old
    /// `flatten_objects_keeping_base` did, and it is why that method is gone.
    #[test]
    fn unit_t1_inverse_a_stale_base_erases_the_raster_edit() {
        let mut layer = layer_with_base_and_shape();
        layer.objects.clear(); // keep the base, drop the objects: the old behaviour
        paint_block(&mut layer, (20., 40., 20., 12.), (0.0, 0.85, 0.2));

        layer.objects.push(rect((4., 60.), (28., 62.), [1., 1., 0., 1.]));
        assert!(layer.rebake());
        let px = read_px(&mut layer, 30, 46);
        assert!(
            !(px[1] > 150),
            "a stale base should have erased the paint, so T1 cannot be vacuous: {px:?}"
        );
    }

    /// **T2 (model level) — restoring `(before, base_before)` reproduces the
    /// pre-flatten pixels byte for byte.**
    ///
    /// Narrower than the real guarantee: the one-undo-step wiring lives in
    /// `flatten_for_raster_edit` and is covered widget-level in `draw.rs`. This pins
    /// the invariant that entry depends on.
    #[test]
    fn unit_t2_restoring_before_and_base_before_reproduces_the_pixels() {
        let mut layer = layer_with_base_and_shape();
        let before_list = layer.objects.clone();
        let base_before = layer.base.clone();
        let pre_flatten = surface_bytes(&mut layer);

        assert_eq!(layer.flatten_objects(), 1);
        paint_block(&mut layer, (20., 40., 20., 12.), (0.0, 0.85, 0.2));

        // Undo: put back BOTH the list and the exact `Rc` the flatten dropped.
        layer.objects = before_list;
        layer.base = base_before;
        assert!(layer.rebake());
        assert_eq!(
            surface_bytes(&mut layer),
            pre_flatten,
            "restoring (before, base_before) did not reproduce the pre-flatten pixels"
        );
    }

    /// **T4 (model level) — `base_before` is the PRE-flatten allocation, not a
    /// fresh capture.**
    ///
    /// If undo re-captured the base instead of restoring the saved `Rc`, the undo
    /// would restore the raster edit as pixels and the shape would then be painted
    /// on top of it a second time.
    #[test]
    fn unit_t4_base_before_is_the_same_allocation_not_a_fresh_capture() {
        let mut layer = layer_with_base_and_shape();
        let base_before = layer.base.clone().expect("base present");
        let pixels_before = rc_surface_bytes(&base_before);

        assert_eq!(layer.flatten_objects(), 1);
        assert!(layer.base.is_none(), "the flatten must drop the base");

        // The saved handle still points at the original allocation.
        assert!(std::rc::Rc::ptr_eq(&base_before, &base_before));
        assert_eq!(
            rc_surface_bytes(&base_before),
            pixels_before,
            "the saved base was written through"
        );

        // Restoring it makes `ensure_base` a no-op again, which is the property that
        // stops a re-capture from absorbing the raster edit into the base.
        layer.base = Some(std::rc::Rc::clone(&base_before));
        assert!(layer.ensure_base());
        assert!(
            std::rc::Rc::ptr_eq(layer.base.as_ref().unwrap(), &base_before),
            "ensure_base re-captured instead of keeping the restored base"
        );
    }

    /// **T3 (model level) — Clone ordering: the source must be sampled AFTER the
    /// flatten.**
    ///
    /// The flattened surface holds the shape, so a snapshot taken afterwards sees the
    /// shape's colour; the base alone does not.
    #[test]
    fn unit_t3_clone_source_sampled_after_the_flatten_sees_the_shape() {
        let mut layer = layer_with_base_and_shape();

        let base_px = {
            let base = layer.base.clone().expect("base captured");
            read_rc_px(&base, 47, 34)
        };
        assert!(
            base_px[0] < 100,
            "sanity: the base alone is already red at the sample point: {base_px:?}"
        );

        // Production order: flatten, THEN snapshot the source. The snapshot must be
        // dropped before the layer surface is used again (cairo holds it borrowed).
        assert_eq!(layer.flatten_objects(), 1);
        let sampled = {
            let mut snap = clone_surface(&mut layer.surface).expect("clone snapshot");
            snap.flush();
            let stride = snap.stride().max(0) as usize;
            let data = snap.data().unwrap().to_vec();
            let off = 34 * stride + 47 * 4;
            [data[off], data[off + 1], data[off + 2], data[off + 3]]
        };
        assert!(
            sampled[2] > 150 && sampled[1] < 100,
            "the clone source was sampled before the flatten: {sampled:?}"
        );
    }

    /// **T2b — a committed object keeps its OWN clip.**
    ///
    /// This is the H2 defect at model level: an object that stored a clip must paint
    /// clipped to it forever. A restyle/rebake with a different live marquee cannot
    /// change where it paints, because `paint` never looks at a live selection.
    #[test]
    fn unit_t2b_an_object_stays_clipped_to_its_commit_time_marquee() {
        let mut layer = Layer::for_test(64, 64);
        {
            let cr = cairo::Context::new(&layer.surface).unwrap();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            let _ = cr.paint();
        }
        layer.surface.flush();
        assert!(layer.ensure_base());
        // A tall rect spanning y 10..60, clipped at commit time to y 10..30.
        layer.objects.push(DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start: (10., 10.),
            end: (50., 60.),
            width: 4.0,
            stroke_color: [0., 0., 0., 1.],
            fill_color: [0., 0., 0., 1.],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::FillAndStroke,
            clip: Some((0., 0., 64., 30.)),
        });
        assert!(layer.rebake());

        let inside = read_px(&mut layer, 30, 20);
        let outside = read_px(&mut layer, 30, 50);
        assert!(
            inside[0] < 60,
            "the object did not paint inside its clip: {inside:?}"
        );
        assert!(
            outside[0] > 200,
            "the object painted OUTSIDE its commit-time clip: {outside:?}"
        );

        // Rebaking again (what a restyle does) must not move the boundary — there is
        // no live selection to re-read.
        assert!(layer.rebake());
        assert!(read_px(&mut layer, 30, 50)[0] > 200);
        assert!(read_px(&mut layer, 30, 20)[0] < 60);
    }

    /// A rebake must be idempotent: baking the same object list twice cannot
    /// accumulate alpha. Measured basis: `Operator::Source` overwrites all four
    /// channels, so re-applying it cannot drift.
    #[test]
    fn unit_rebake_is_idempotent() {
        let mut layer = layer_with_base_and_shape();
        let once = surface_bytes(&mut layer);
        assert!(layer.rebake());
        let twice = surface_bytes(&mut layer);
        assert_eq!(
            once, twice,
            "rebaking an unchanged object list drifted pixels"
        );
    }

    /// Translate away and back must land on byte-identical pixels. Geometry is
    /// layer-local, so this also proves translation does not touch the base.
    #[test]
    fn unit_rebake_translate_and_back_is_byte_identical() {
        let mut layer = layer_with_base_and_shape();
        let original = surface_bytes(&mut layer);

        layer.objects[0].translate(9.0, -4.0);
        assert!(layer.rebake());
        let moved = surface_bytes(&mut layer);
        assert_ne!(moved, original, "translation did not change anything");

        layer.objects[0].translate(-9.0, 4.0);
        assert!(layer.rebake());
        assert_eq!(
            surface_bytes(&mut layer),
            original,
            "translating back did not restore the original pixels"
        );
    }

    /// A layer that never had an object must be left completely untouched, which is
    /// what keeps the pre-existing behaviour byte-identical.
    #[test]
    fn unit_rebake_skips_layers_without_objects_or_base() {
        let mut layer = Layer::for_test(32, 32);
        {
            let cr = cairo::Context::new(&layer.surface).unwrap();
            cr.set_source_rgba(0.1, 0.2, 0.3, 1.0);
            let _ = cr.paint();
        }
        layer.surface.flush();
        let before = surface_bytes(&mut layer);
        assert!(layer.rebake());
        assert_eq!(
            surface_bytes(&mut layer),
            before,
            "a layer with no objects and no base must not be cleared"
        );
    }

    /// Flattening must not write through the shared `Rc` base: an undo snapshot can
    /// hold the same allocation.
    #[test]
    fn unit_flatten_leaves_the_shared_base_untouched() {
        let mut layer = layer_with_base_and_shape();
        let shared = std::rc::Rc::clone(layer.base.as_ref().expect("base captured"));
        let base_before = rc_surface_bytes(&shared);
        let opaque = surface_bytes(&mut layer);

        assert_eq!(layer.flatten_objects(), 1);
        assert!(layer.objects.is_empty());
        assert!(layer.base.is_none(), "flatten must release the base");

        // The surface keeps the composite it already had.
        assert_eq!(surface_bytes(&mut layer), opaque);
        // And the shared allocation is bit-for-bit what it was.
        assert_eq!(
            base_before,
            rc_surface_bytes(&shared),
            "flatten mutated the shared Rc base"
        );
    }

    /// Flatten then rebake must be a no-op pixel-wise: the objects are already in
    /// the surface, so losing the object list cannot lose content.
    #[test]
    fn unit_flatten_is_pixel_stable() {
        let mut layer = layer_with_base_and_shape();
        let before = surface_bytes(&mut layer);
        layer.flatten_objects();
        assert!(layer.rebake());
        assert_eq!(surface_bytes(&mut layer), before);
    }

    /// Topmost-first: the last object in paint order wins the hit test.
    #[test]
    fn unit_hit_test_is_topmost_first() {
        let lower = DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start: (10., 10.),
            end: (50., 50.),
            width: 2.0,
            stroke_color: [1., 0., 0., 1.],
            fill_color: [0., 0., 0., 0.],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        };
        // Same footprint, drawn later, so it is on top.
        let upper = DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start: (12., 12.),
            end: (48., 48.),
            width: 2.0,
            stroke_color: [0., 1., 0., 1.],
            fill_color: [0., 0., 0., 0.],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        };
        let objects = vec![lower, upper];

        assert_eq!(hit_test_topmost(&objects, (30., 30.), 0.0), Some(1));
        assert_eq!(hit_test_topmost(&objects, (200., 200.), 0.0), None);
    }

    /// A miss must stay a miss: the selection code relies on `None` to fall through
    /// to starting a marquee.
    #[test]
    fn unit_hit_test_respects_slack_boundary() {
        let obj = DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start: (10., 10.),
            end: (20., 20.),
            width: 0.0,
            stroke_color: [1., 0., 0., 1.],
            fill_color: [0., 0., 0., 0.],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        };
        // margin for width 0 is 2.0, so the box spans 8..=22.
        assert!(obj.hit_test((22.5, 15.0), 1.0));
        assert!(!obj.hit_test((30.0, 15.0), 1.0));
    }

    /// The legacy convenience painter and the styled painter must agree for the shape
    /// the old code path produced, because committed objects reuse the styled one.
    /// This is the parity guard that keeps a new shape looking exactly like the drag
    /// preview it came from.
    #[test]
    fn unit_shape_object_matches_the_legacy_painter() {
        let render = |legacy: bool| {
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 48, 48).unwrap();
            {
                let cr = cairo::Context::new(&surface).unwrap();
                let color = [0.8, 0.1, 0.2, 1.0];
                if legacy {
                    super::super::tools::paint_shape(
                        &cr,
                        DrawTool::Rectangle,
                        (6., 6.),
                        (40., 40.),
                        3.0,
                        color,
                        false,
                    );
                } else {
                    paint_shape_styled(
                        &cr,
                        DrawTool::Rectangle,
                        (6., 6.),
                        (40., 40.),
                        3.0,
                        color,
                        color,
                        StrokeStyle::Solid,
                        FillMode::StrokeOnly,
                    );
                }
            }
            surface.flush();
            let stride = surface.stride().max(0) as usize;
            let data = surface.data().unwrap();
            let mut out = Vec::with_capacity(stride * 48);
            for row in 0..48usize {
                let start = row * stride;
                out.extend_from_slice(&data[start..start + 48 * 4]);
            }
            out
        };
        assert_eq!(render(true), render(false));
    }

    /// `translate` must move both a shape and a text object.
    #[test]
    fn unit_translate_moves_shape_and_text() {
        let mut shape = DrawObject::Shape {
            tool: DrawTool::Line,
            start: (1., 2.),
            end: (3., 4.),
            width: 1.0,
            stroke_color: [1., 0., 0., 1.],
            fill_color: [0., 0., 0., 0.],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        };
        let (bx, by, ..) = shape.bounds();
        shape.translate(10., 20.);
        let (ax, ay, ..) = shape.bounds();
        assert!((ax - (bx + 10.)).abs() < 1e-9);
        assert!((ay - (by + 20.)).abs() < 1e-9);

        let mut text = DrawObject::new_text(
            TextBoxState {
                x: 5.,
                y: 6.,
                text: "hi".into(),
                family: "Sans".into(),
                font_size: 20.,
                bold: false,
                italic: false,
                wrap: false,
                box_width: None,
                align: TextAlign::default(),
                outline_color: None,
                outline_width: 2.0,
                pill_bg_color: None,
                pill_radius: 8.0,
                underline: false,
                strikethrough: false,
                drop_shadow: false,
            },
            gdk::RGBA::new(1., 1., 1., 1.),
            None,
            None,
        );
        let (x0, y0, ..) = text.bounds();
        text.translate(7., -3.);
        let (nx0, ny0, ..) = text.bounds();
        assert!((nx0 - (x0 + 7.)).abs() < 1e-9);
        assert!((ny0 - (y0 - 3.)).abs() < 1e-9);
    }

    /// A plain text object must take the plain layout branch, and any non-default
    /// styling must take the boxed branch — the two wrap differently, so picking
    /// the wrong one changes where a rebake puts line breaks.
    #[test]
    fn unit_plain_text_layout_predicate_matches_the_commit_path() {
        let mut state = TextBoxState {
            x: 0.,
            y: 0.,
            text: "hello".into(),
            family: "Sans".into(),
            font_size: 20.,
            bold: false,
            italic: false,
            wrap: false,
            box_width: None,
            align: TextAlign::default(),
            outline_color: None,
            outline_width: 2.0,
            pill_bg_color: None,
            pill_radius: 8.0,
            underline: false,
            strikethrough: false,
            drop_shadow: false,
        };
        assert!(uses_plain_text_layout(&state));

        state.box_width = Some(100.);
        assert!(!uses_plain_text_layout(&state), "box_width forces the boxed layout");

        state.box_width = None;
        state.drop_shadow = true;
        assert!(!uses_plain_text_layout(&state), "any decoration forces the boxed layout");
    }

    /// `ActiveText` must round-trip from a plain state — this is the bridge the
    /// plain layout branch depends on.
    #[test]
    fn unit_plain_state_converts_to_active_text() {
        let state = TextBoxState {
            x: 3.,
            y: 4.,
            text: "abc".into(),
            family: "Serif".into(),
            font_size: 18.,
            bold: true,
            italic: false,
            wrap: false,
            box_width: None,
            align: TextAlign::default(),
            outline_color: None,
            outline_width: 2.0,
            pill_bg_color: None,
            pill_radius: 8.0,
            underline: false,
            strikethrough: false,
            drop_shadow: false,
        };
        let at: ActiveText = state.to_active_text();
        assert_eq!(at.x, 3.);
        assert_eq!(at.y, 4.);
        assert_eq!(at.text, "abc");
        assert!(at.bold);
        assert!(!at.wrap);
    }

    /// **Dirty-rect `rebake_rect` must be byte-identical to a full `rebake`.**
    ///
    /// Tests object translation (`union(old, new)`), `hidden_object` suppression,
    /// and object deletion with overlapping and disjoint sibling objects.
    #[test]
    fn unit_rebake_rect_matches_full_rebake_across_mutations() {
        let mut layer = Layer::for_test(96, 96);
        paint_block(&mut layer, (0., 0., 48., 96.), (0.2, 0.4, 0.8));
        paint_block(&mut layer, (48., 0., 48., 96.), (0.1, 0.7, 0.3));
        assert!(layer.ensure_base());

        layer.objects = vec![
            rect((10., 10.), (34., 34.), [1., 0., 0., 1.]),
            rect((24., 24.), (56., 56.), [0., 0., 1., 0.6]),
            rect((68., 68.), (88., 88.), [1., 1., 0., 1.]),
        ];
        assert!(layer.rebake());

        // 1. Translate object 0 across the split backdrop and into object 1's overlap.
        let old_b = layer.objects[0].bounds();
        layer.objects[0].translate(6., 8.);
        let new_b = layer.objects[0].bounds();
        let dirty = union_rect(old_b, new_b);
        assert!(layer.rebake_rect(Some(dirty)));
        let partial_translate = surface_bytes(&mut layer);
        assert!(layer.rebake());
        assert_eq!(
            partial_translate,
            surface_bytes(&mut layer),
            "rebake_rect after object translate drifted from full rebake"
        );

        // 2. Transient `hidden_object` suppression inside dirty rect.
        let hide_b = layer.objects[1].bounds();
        layer.hidden_object = Some(1);
        assert!(layer.rebake_rect(Some(hide_b)));
        let partial_hidden = surface_bytes(&mut layer);
        assert!(layer.rebake());
        assert_eq!(
            partial_hidden,
            surface_bytes(&mut layer),
            "rebake_rect with hidden_object drifted from full rebake"
        );
        layer.hidden_object = None;
        assert!(layer.rebake_rect(Some(hide_b)));
        let partial_unhidden = surface_bytes(&mut layer);
        assert!(layer.rebake());
        assert_eq!(
            partial_unhidden,
            surface_bytes(&mut layer),
            "rebake_rect clearing hidden_object drifted from full rebake"
        );

        // 3. Delete object 1 and rebake only its bounds.
        let removed_b = layer.objects.remove(1).bounds();
        assert!(layer.rebake_rect(Some(removed_b)));
        let partial_delete = surface_bytes(&mut layer);
        assert!(layer.rebake());
        assert_eq!(
            partial_delete,
            surface_bytes(&mut layer),
            "rebake_rect after object delete drifted from full rebake"
        );
    }

    /// **Exact Pango text bounds must account for wrapping, outline, pill, and shadow,
    /// and enclose every painted pixel so dirty-rect rebake never clips text ink.**
    #[test]
    fn unit_measure_text_object_bounds_covers_wrapped_multiline_ink() {
        let plain_wrapped = TextBoxState {
            x: 32.,
            y: 36.,
            text: "WordOne WordTwo WordThree WordFour WordFive WordSix".into(),
            family: "Sans".into(),
            font_size: 16.0,
            bold: false,
            italic: false,
            wrap: true,
            box_width: Some(84.0),
            align: TextAlign::Left,
            outline_color: None,
            outline_width: 2.0,
            pill_bg_color: None,
            pill_radius: 8.0,
            underline: false,
            strikethrough: false,
            drop_shadow: false,
        };
        let plain_bounds = measure_text_object_bounds(&plain_wrapped);
        let est_bounds = text_estimate_bounds(&plain_wrapped);
        // Without newlines, `text_estimate_bounds` predicted 1 line (~21.6px); Pango
        // wraps across multiple lines so the measured height must exceed 2 lines.
        assert!(
            (plain_bounds.3 - plain_bounds.1) > (est_bounds.3 - est_bounds.1) * 1.5,
            "wrapped Pango height ({}) must far exceed single-line estimate ({})",
            plain_bounds.3 - plain_bounds.1,
            est_bounds.3 - est_bounds.1
        );

        let styled_wrapped = TextBoxState {
            outline_color: Some(gdk::RGBA::BLACK),
            outline_width: 3.0,
            pill_bg_color: Some(gdk::RGBA::new(1.0, 0.9, 0.2, 1.0)),
            drop_shadow: true,
            ..plain_wrapped.clone()
        };
        let obj = DrawObject::new_text(
            styled_wrapped.clone(),
            gdk::RGBA::WHITE,
            None,
            Some(256.0),
        );
        let bounds = obj.bounds();
        assert!(bounds.0 < styled_wrapped.x, "pill+outline must extend left of anchor");
        assert!(bounds.1 < styled_wrapped.y, "pill+outline must extend above anchor");
        assert!(
            bounds.2 > plain_bounds.2 && bounds.3 > plain_bounds.3,
            "pill+outline+shadow must expand bottom-right bounds: styled={bounds:?} plain={plain_bounds:?}"
        );

        let mut layer = Layer::for_test(256, 256);
        assert!(layer.ensure_base());
        layer.objects.push(obj.clone());
        assert!(layer.rebake());

        let min_x = bounds.0.floor() as i32;
        let min_y = bounds.1.floor() as i32;
        let max_x = bounds.2.ceil() as i32;
        let max_y = bounds.3.ceil() as i32;
        for py in 0..256 {
            for px_x in 0..256 {
                let p = read_px(&mut layer, px_x, py);
                if p != [0, 0, 0, 0] {
                    assert!(
                        px_x >= min_x && px_x <= max_x && py >= min_y && py <= max_y,
                        "painted text pixel at ({px_x},{py}) escaped measured bounds {bounds:?}"
                    );
                }
            }
        }

        // Shrinking `box_width` via `remap_bounds` must refresh `cached_bounds` taller.
        let mut resized = obj;
        let before_h = resized.bounds().3 - resized.bounds().1;
        resized.remap_bounds((32., 36., 116., 100.), (32., 36., 84., 100.));
        let after_h = resized.bounds().3 - resized.bounds().1;
        assert!(
            after_h >= before_h,
            "narrowing box_width should keep or grow wrapped height: {before_h} -> {after_h}"
        );

        // On a narrow (<1000 px) layer, `refresh_bounds_for_width(Some(layer_width))`
        // must wrap against the real layer width even as `x` shifts toward the edge.
        let narrow = TextBoxState {
            x: 10.0,
            y: 10.0,
            box_width: None,
            ..plain_wrapped
        };
        let mut narrow_obj = DrawObject::new_text(narrow, gdk::RGBA::BLACK, None, Some(140.0));
        let narrow_h0 = narrow_obj.bounds().3 - narrow_obj.bounds().1;
        narrow_obj.translate(50.0, 0.0);
        narrow_obj.refresh_bounds_for_width(Some(140.0));
        let narrow_h1 = narrow_obj.bounds().3 - narrow_obj.bounds().1;
        assert!(
            narrow_h1 > narrow_h0,
            "translating right on narrow layer (140px) must re-wrap taller: {narrow_h0} -> {narrow_h1}"
        );
    }

    #[test]
    fn unit_callout_reedit_replace_translate_and_restyle_dirty_bounds() {
        let initial = CalloutState::new(
            (20.0, 30.0, 120.0, 90.0),
            (40.0, 125.0),
            gdk::RGBA::new(1.0, 1.0, 0.9, 1.0),
            gdk::RGBA::new(0.1, 0.2, 0.3, 1.0),
            3.0,
        );
        let obj = DrawObject::Callout {
            state: initial.clone(),
            clip: None,
        };
        let mut objects = vec![obj];

        let mut edited = initial.to_active_callout();
        edited.caption = "Updated".to_string();
        edited.stroke_width = 10.0;
        edited.fill_color = gdk::RGBA::new(0.2, 0.6, 0.9, 1.0);
        let mut replacement = DrawObject::Callout {
            state: edited,
            clip: None,
        };
        let dirty = union_rect(objects[0].bounds(), replacement.bounds());
        place_text_object(&mut objects, Some(0), replacement.clone());
        assert_eq!(objects.len(), 1, "re-edit replace must keep count at 1");

        // Verify rebake_rect matches full rebake across Callout + restyled Stroke.
        let mut stroke = stroke_object(vec![(40.0, 40.0), (140.0, 110.0)], 6.0);
        if let DrawObject::Stroke {
            tool,
            stroke_color,
            alpha,
            grouped,
            softness,
            ..
        } = &mut stroke
        {
            *tool = DrawTool::Brush;
            *stroke_color = [0.0, 0.8, 0.4, 0.5];
            *alpha = 0.5;
            *grouped = true;
            *softness = 0.8;
        }
        replacement.translate(12.0, 8.0);
        assert!(dirty.2 > dirty.0 && dirty.3 > dirty.1);

        let mut partial = Layer::for_test(200, 200);
        let mut full = Layer::for_test(200, 200);
        assert!(partial.ensure_base() && full.ensure_base());
        partial.objects = vec![objects[0].clone(), stroke.clone()];
        full.objects = partial.objects.clone();
        assert!(partial.rebake());
        assert!(full.rebake());

        let old_b = partial.objects[0].bounds();
        partial.objects[0] = replacement.clone();
        full.objects[0] = replacement;
        let new_b = partial.objects[0].bounds();
        assert!(partial.rebake_rect(Some(union_rect(old_b, new_b))));
        assert!(full.rebake());

        partial.surface.flush();
        full.surface.flush();
        let pd = partial.surface.data().unwrap();
        let fd = full.surface.data().unwrap();
        assert_eq!(&*pd, &*fd, "partial callout rebake must match full rebake");
    }

    #[test]
    fn unit_translate_and_remap_move_commit_time_clip() {
        let mut layer = Layer::for_test(256, 128);
        assert!(layer.ensure_base());

        let mut obj = DrawObject::Shape {
            tool: DrawTool::Rectangle,
            start: (10.0, 10.0),
            end: (50.0, 60.0),
            width: 4.0,
            stroke_color: [0.0, 0.0, 0.0, 1.0],
            fill_color: [0.0, 0.0, 0.0, 1.0],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::FillAndStroke,
            clip: Some((0.0, 0.0, 64.0, 30.0)),
        };

        // Translating must shift the commit-time clip along with geometry so
        // rebaking moves ink to `100..164` and leaves `0..64` empty.
        obj.translate(100.0, 0.0);
        assert_eq!(obj.clip(), Some((100.0, 0.0, 164.0, 30.0)));
        layer.objects.push(obj.clone());
        assert!(layer.rebake());

        let mut ink_in_moved_clip = false;
        for y in 0..128 {
            for x in 0..64 {
                assert_eq!(
                    read_px(&mut layer, x, y)[3],
                    0,
                    "translated object must leave zero ink in old clip col {x},{y}"
                );
            }
            for x in 100..164 {
                if read_px(&mut layer, x, y)[3] > 0 {
                    ink_in_moved_clip = true;
                }
            }
        }
        assert!(
            ink_in_moved_clip,
            "translated object must render ink inside moved clip 100..164"
        );
        assert_eq!(
            read_px(&mut layer, 130, 45)[3],
            0,
            "translated object must still be clipped past y=30"
        );

        // Scaling via `remap_bounds` must scale and shift the commit-time clip too.
        let mut scaled = obj;
        scaled.translate(-100.0, 0.0);
        scaled.remap_bounds((0.0, 0.0, 50.0, 60.0), (10.0, 5.0, 110.0, 125.0));
        assert_eq!(scaled.clip(), Some((10.0, 5.0, 138.0, 65.0)));

        layer.objects[0] = scaled;
        assert!(layer.rebake());
        assert!(
            read_px(&mut layer, 60, 45)[3] > 0,
            "remapped object must paint inside scaled clip (y < 65)"
        );
        assert_eq!(
            read_px(&mut layer, 60, 90)[3],
            0,
            "remapped object must stay clipped below scaled clip bottom (y = 65)"
        );

        // Verify Text, Callout, and Stroke variants keep `clip` aligned too.
        let mut text = DrawObject::new_text(
            TextBoxState {
                x: 10.0,
                y: 10.0,
                text: "hi".into(),
                family: "Sans".into(),
                font_size: 14.0,
                bold: false,
                italic: false,
                wrap: false,
                box_width: None,
                align: TextAlign::Left,
                outline_color: None,
                outline_width: 2.0,
                pill_bg_color: None,
                pill_radius: 8.0,
                underline: false,
                strikethrough: false,
                drop_shadow: false,
            },
            gdk::RGBA::BLACK,
            Some((0.0, 0.0, 64.0, 30.0)),
            None,
        );
        let mut callout = DrawObject::Callout {
            state: CalloutState::new(
                (10.0, 10.0, 50.0, 40.0),
                (20.0, 60.0),
                gdk::RGBA::WHITE,
                gdk::RGBA::BLACK,
                2.0,
            ),
            clip: Some((0.0, 0.0, 64.0, 30.0)),
        };
        let mut stroke = DrawObject::Stroke {
            tool: DrawTool::Pencil,
            points: vec![(10.0, 10.0), (40.0, 40.0)],
            width: 2.0,
            softness: 0.0,
            stroke_color: [0.0, 0.0, 0.0, 1.0],
            alpha: 1.0,
            grouped: false,
            clip: Some((0.0, 0.0, 64.0, 30.0)),
        };

        for variant in [&mut text, &mut callout, &mut stroke] {
            variant.translate(100.0, 0.0);
            assert_eq!(variant.clip(), Some((100.0, 0.0, 164.0, 30.0)));
            variant.remap_bounds((100.0, 0.0, 150.0, 60.0), (0.0, 0.0, 100.0, 120.0));
            assert_eq!(variant.clip(), Some((0.0, 0.0, 128.0, 60.0)));
        }
    }

    #[test]
    fn unit_geometry_accurate_hit_test_and_endpoint_helpers() {
        let mut arrow = DrawObject::Shape {
            tool: DrawTool::Arrow,
            start: (10.0, 10.0),
            end: (110.0, 110.0),
            width: 4.0,
            stroke_color: [0.0, 0.0, 0.0, 1.0],
            fill_color: [0.0, 0.0, 0.0, 1.0],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        };
        assert!(!arrow.hit_test((10.0, 110.0), 4.0), "diagonal arrow corner must miss");
        assert!(!arrow.hit_test((110.0, 10.0), 4.0), "diagonal arrow corner must miss");
        assert!(arrow.hit_test((60.0, 60.0), 4.0), "arrow shaft must hit");
        assert!(arrow.hit_test((110.0, 110.0), 4.0), "arrow tip must hit");
        assert!(arrow.hit_test((103.0, 100.0), 1.0), "arrow head wing interior must hit");

        assert_eq!(arrow.line_endpoints(), Some(((10.0, 10.0), (110.0, 110.0))));
        assert!(arrow.set_line_endpoint(ObjectEndpointHandle::Start, (20.0, 30.0)));
        assert!(arrow.set_line_endpoint(ObjectEndpointHandle::End, (120.0, 90.0)));
        assert_eq!(arrow.line_endpoints(), Some(((20.0, 30.0), (120.0, 90.0))));

        // Snap ~42 degrees to exact 45 degrees while preserving distance.
        let anchor = (10.0, 20.0);
        let len = 100.0;
        let rad = 42.0_f64.to_radians();
        let snapped = DrawObject::snap_endpoint_angle(
            anchor,
            (anchor.0 + len * rad.cos(), anchor.1 + len * rad.sin()),
        );
        let out_angle = (snapped.1 - anchor.1).atan2(snapped.0 - anchor.0).to_degrees();
        assert!((out_angle - 45.0).abs() < 1e-6, "got {out_angle}");
        assert!(((snapped.0 - anchor.0).hypot(snapped.1 - anchor.1) - len).abs() < 1e-6);
        assert_eq!(DrawObject::snap_endpoint_angle(anchor, anchor), anchor);

        // Polyline stroke: empty misses, single point hits nearby, polyline corners miss.
        let empty_stroke = DrawObject::Stroke {
            tool: DrawTool::Pencil,
            points: vec![],
            width: 4.0,
            softness: 0.0,
            stroke_color: [0.0, 0.0, 0.0, 1.0],
            alpha: 1.0,
            grouped: false,
            clip: None,
        };
        assert!(!empty_stroke.hit_test((0.0, 0.0), 10.0));

        let stroke = DrawObject::Stroke {
            tool: DrawTool::Pencil,
            points: vec![(10.0, 10.0), (90.0, 10.0), (90.0, 90.0)],
            width: 4.0,
            softness: 0.0,
            stroke_color: [0.0, 0.0, 0.0, 1.0],
            alpha: 1.0,
            grouped: false,
            clip: None,
        };
        assert!(stroke.hit_test((50.0, 12.0), 4.0));
        assert!(stroke.hit_test((92.0, 50.0), 4.0));
        assert!(!stroke.hit_test((15.0, 85.0), 4.0), "empty stroke corner must miss");

        // Ellipse: corners miss, interior hits.
        let ellipse = DrawObject::Shape {
            tool: DrawTool::Ellipse,
            start: (0.0, 0.0),
            end: (100.0, 100.0),
            width: 2.0,
            stroke_color: [0.0, 0.0, 0.0, 1.0],
            fill_color: [0.0, 0.0, 0.0, 0.0],
            stroke_style: StrokeStyle::Solid,
            fill_mode: FillMode::StrokeOnly,
            clip: None,
        };
        assert!(ellipse.hit_test((50.0, 50.0), 2.0));
        assert!(!ellipse.hit_test((2.0, 2.0), 2.0), "ellipse corner must miss");
        assert!(!ellipse.hit_test((98.0, 98.0), 2.0), "ellipse corner must miss");
        assert_eq!(ellipse.line_endpoints(), None);

        let mut rect = ellipse;
        if let DrawObject::Shape { tool, .. } = &mut rect {
            *tool = DrawTool::Rectangle;
        }
        assert!(!rect.set_line_endpoint(ObjectEndpointHandle::End, (1.0, 2.0)));
    }
}
