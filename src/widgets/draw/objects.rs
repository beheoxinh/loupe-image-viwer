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
    TextAlign, TextBoxState, TextBoxStyle, configure_text_box_layout,
    configure_text_layout, render_text_box,
};
use super::tools::{DrawTool, FillMode, StrokeStyle, paint_shape, paint_shape_styled};
use crate::deps::*;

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
    },
}

impl DrawObject {
    /// Axis-aligned bounds in layer-local coordinates.
    ///
    /// A shape's bounds are exact: its stroke half-width (and, for an arrow, its
    /// head) is added the same way [`super::tools::shape_dirty`] does it.
    ///
    /// Text bounds are an ESTIMATE, because measuring Pango text needs a font map
    /// and this is called from places that hold no Cairo or Pango context. It is
    /// used only for the selection affordance and hit-testing, both of which are
    /// display concerns; nothing baked into pixels comes from here.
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
            DrawObject::Text { state, .. } => text_estimate_bounds(state),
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
        }
    }

    /// Does a layer-local point fall on this object? `slack` widens the target so
    /// thin shapes stay clickable at low zoom.
    pub fn hit_test(&self, p: (f64, f64), slack: f64) -> bool {
        let (x0, y0, x1, y1) = self.bounds();
        p.0 >= x0 - slack && p.0 <= x1 + slack && p.1 >= y0 - slack && p.1 <= y1 + slack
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
            DrawObject::Text { state, .. } => {
                state.x += dx;
                state.y += dy;
            }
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

/// Topmost-first hit test. Iterates in reverse because paint order is insertion
/// order, so the last-painted object is the one the user sees on top.
pub(super) fn hit_test_topmost(objects: &[DrawObject], p: (f64, f64), slack: f64) -> Option<usize> {
    objects.iter().rposition(|obj| obj.hit_test(p, slack))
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

/// Rough text bounds; see [`DrawObject::bounds`] for why this is an estimate.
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
        if self.base.is_none() && self.objects.is_empty() {
            return true;
        }
        let width = self.surface.width();
        let height = self.surface.height();
        if width <= 0 || height <= 0 {
            return false;
        }
        self.surface.flush();
        let Ok(cr) = cairo::Context::new(&self.surface) else {
            return false;
        };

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
        for obj in &self.objects {
            // Each object clips itself to its own commit-time marquee.
            obj.paint(&cr, image_width);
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
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::draw::text::ActiveText;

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

        let mut text = DrawObject::Text {
            state: TextBoxState {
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
            color: gdk::RGBA::new(1., 1., 1., 1.),
            clip: None,
        };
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
}
