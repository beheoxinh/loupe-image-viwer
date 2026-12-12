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

//! Multi-layer image stack and premultiplied BGRA compositor.

use gettextrs::gettext;

use crate::deps::*;

use super::filters::{Adjustments, apply_adjustments_inplace};

/// Blend modes supported by the multi-layer compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
}

/// One layer kept RAW (adjustment-free) for live compositing in the preview.
///
/// A blend mode is a function of the BACKDROP, and the backdrop is exactly what
/// changes on every slider tick (the active layer is what is being adjusted). A
/// group of layers above the active one therefore cannot be pre-composited: doing
/// so blends them against a TRANSPARENT backdrop, where
/// [`blend_pixel_premul`]'s `ba == 0` branch skips the blend mode entirely and
/// degrades e.g. a Multiply layer into a plain Normal paint. They are kept here
/// one per layer, in ascending z-order, and blended live over the real backdrop.
pub struct ProxyLayer {
    /// The layer alone, downscaled to proxy space.
    pub surface: cairo::ImageSurface,
    /// Layer offset inside the canvas, already scaled to proxy space.
    pub offset: (i32, i32),
    pub opacity: f64,
    pub blend_mode: BlendMode,
    pub visible: bool,
}

/// The raw, adjustment-free proxy pieces that make up one live preview.
///
/// Caching these instead of one finished picture is what lets each slider tick
/// apply the adjustment exactly once at proxy resolution: the cache is
/// independent of `Adjustments`, so it survives an entire drag while the per-tick
/// work stays at ~1 MP.
pub struct LivePreviewProxies {
    /// Everything strictly below the active layer, composited together.
    ///
    /// Safe to pre-composite: this group is composited bottom-to-top starting from
    /// an empty canvas, which is exactly what the full-resolution compositor does
    /// for the same layers, so the two agree by construction.
    pub below: cairo::ImageSurface,
    /// The active layer alone, unadjusted.
    pub active: cairo::ImageSurface,
    /// Everything strictly above the active layer, RAW and in ascending z-order.
    ///
    /// Deliberately not composited: see [`ProxyLayer`]. Usually empty or a handful
    /// of entries, and an empty vector allocates nothing.
    pub above: Vec<ProxyLayer>,
    /// Active layer offset inside the canvas, already scaled to proxy space.
    pub active_offset: (i32, i32),
    pub active_opacity: f64,
    pub active_blend_mode: BlendMode,
    pub active_visible: bool,
    /// Proxy dimensions; all cached surfaces share them.
    pub dst_w: i32,
    pub dst_h: i32,
}

impl LivePreviewProxies {
    /// Render `adj` exactly once over the cached raw groups, into caller-provided
    /// buffers so a slider tick allocates nothing.
    ///
    /// `dst` must be `dst_w × dst_h`; `scratch` must be the active proxy's size.
    /// `below` is the backdrop, the adjusted active proxy is blended over it with
    /// the layer's own offset/opacity/blend mode, then every above-layer is blended
    /// in z-order at ITS own offset/opacity/blend mode. Only the active group is
    /// transformed, and it is transformed from its RAW cached form on every tick —
    /// so applying `a1` then `a2` yields `a2(img)`, never `a2(a1(img))`.
    ///
    /// The above-layers are blended one at a time against the accumulated backdrop,
    /// which is what the full-resolution compositor does (it walks `layers`
    /// bottom-to-top calling the same [`blend_pixel_premul`]). Every blend is
    /// therefore evaluated against the real backdrop, so a Multiply/Screen layer
    /// above the active one keeps its mode instead of becoming a Normal paint.
    pub fn render_into(
        &mut self,
        adj: &Adjustments,
        dst: &mut cairo::ImageSurface,
        scratch: &mut cairo::ImageSurface,
    ) -> bool {
        if dst.width() != self.dst_w || dst.height() != self.dst_h {
            return false;
        }
        if scratch.width() != self.active.width() || scratch.height() != self.active.height() {
            return false;
        }

        // scratch = RAW active layer, adjusted once.
        copy_surface_into(&mut self.active, scratch);
        if !adj.is_identity() {
            apply_adjustments_inplace(scratch, adj);
        }
        scratch.flush();

        // dst = below, then the adjusted active, then every above-layer in z-order.
        copy_surface_into(&mut self.below, dst);
        if self.active_visible && self.active_opacity > 0.0
            && blend_layer_proxy(
                scratch,
                dst,
                self.active_offset,
                self.active_opacity,
                self.active_blend_mode,
            )
            .is_none()
        {
            return false;
        }
        for layer in &mut self.above {
            // Same skip rule as `composite_into_bgra`, so hidden / fully transparent
            // layers cost nothing and cannot diverge from full-res.
            if !layer.visible || layer.opacity <= 0.0 {
                continue;
            }
            if blend_layer_proxy(
                &mut layer.surface,
                dst,
                layer.offset,
                layer.opacity,
                layer.blend_mode,
            )
            .is_none()
            {
                return false;
            }
        }
        true
    }
}

/// Copy `src` into `dst` byte-for-byte (both must already match in size).
fn copy_surface_into(src: &mut cairo::ImageSurface, dst: &mut cairo::ImageSurface) {
    src.flush();
    let w = dst.width();
    let h = dst.height();
    if src.width() != w || src.height() != h || w < 1 || h < 1 {
        return;
    }
    let s_stride = src.stride().max(0) as usize;
    let d_stride = dst.stride().max(0) as usize;
    let row_bytes = w as usize * 4;
    let Ok(s_data) = src.data() else {
        return;
    };
    let Ok(mut d_data) = dst.data() else {
        return;
    };
    for row in 0..h as usize {
        let s_off = row * s_stride;
        let d_off = row * d_stride;
        if s_off + row_bytes > s_data.len() || d_off + row_bytes > d_data.len() {
            return;
        }
        d_data[d_off..d_off + row_bytes].copy_from_slice(&s_data[s_off..s_off + row_bytes]);
    }
    drop(d_data);
    dst.mark_dirty();
}

/// Proxy dimensions for a canvas, matching `create_proxy_surface`'s rule: at most
/// `max_dim` on the longest side, otherwise unchanged.
fn proxy_dimensions(width: i32, height: i32, max_dim: i32) -> (i32, i32) {
    let w = width.max(1);
    let h = height.max(1);
    let limit = (if max_dim <= 0 { 1280 } else { max_dim }).min(super::MAX_CANVAS_SIDE);
    if w <= limit && h <= limit {
        return (w, h);
    }
    let scale = (limit as f64 / w as f64).min(limit as f64 / h as f64);
    (
        ((w as f64 * scale).round() as i32).clamp(1, limit),
        ((h as f64 * scale).round() as i32).clamp(1, limit),
    )
}

/// Downscale `surface` to exactly `(dst_w, dst_h)` with Cairo's bilinear filter.
///
/// Only the proxy path uses this; the full-resolution export paths keep their own
/// exact resamplers.
fn scale_surface_to_dims(
    surface: &mut cairo::ImageSurface,
    dst_w: i32,
    dst_h: i32,
) -> Option<cairo::ImageSurface> {
    surface.flush();
    if dst_w < 1 || dst_h < 1 || surface.width() < 1 || surface.height() < 1 {
        return None;
    }
    if surface.width() == dst_w && surface.height() == dst_h {
        return clone_surface(surface);
    }
    let dst = cairo::ImageSurface::create(cairo::Format::ARgb32, dst_w, dst_h).ok()?;
    {
        let cr = cairo::Context::new(&dst).ok()?;
        cr.set_operator(cairo::Operator::Source);
        cr.scale(
            dst_w as f64 / surface.width() as f64,
            dst_h as f64 / surface.height() as f64,
        );
        cr.source().set_filter(cairo::Filter::Bilinear);
        let _ = cr.set_source_surface(&*surface, 0.0, 0.0);
        let _ = cr.paint();
    }
    dst.mark_dirty();
    dst.flush();
    Some(dst)
}

/// Blend `src` over `dst` at `offset`, reusing [`blend_pixel_premul`] so proxy
/// blending and the full-resolution compositor agree.
fn blend_layer_proxy(
    src: &mut cairo::ImageSurface,
    dst: &mut cairo::ImageSurface,
    offset: (i32, i32),
    opacity: f64,
    mode: BlendMode,
) -> Option<()> {
    src.flush();
    dst.flush();
    let sw = src.width();
    let sh = src.height();
    let dw = dst.width();
    let dh = dst.height();
    if sw < 1 || sh < 1 || dw < 1 || dh < 1 {
        return None;
    }
    let (ox, oy) = offset;

    let x0 = ox.max(0);
    let y0 = oy.max(0);
    let x1 = (ox + sw).min(dw);
    let y1 = (oy + sh).min(dh);
    if x1 <= x0 || y1 <= y0 {
        return Some(());
    }

    let s_stride = src.stride().max(0) as usize;
    let d_stride = dst.stride().max(0) as usize;
    let s_data = src.data().ok()?;
    let mut d_data = dst.data().ok()?;

    for cy in y0..y1 {
        let sy = (cy - oy) as usize;
        let d_row = cy as usize * d_stride;
        let s_row = sy * s_stride;
        for cx in x0..x1 {
            let sx = (cx - ox) as usize;
            let s_off = s_row + sx * 4;
            let d_off = d_row + cx as usize * 4;
            if s_off + 4 > s_data.len() || d_off + 4 > d_data.len() {
                continue;
            }
            let s_px = [
                s_data[s_off],
                s_data[s_off + 1],
                s_data[s_off + 2],
                s_data[s_off + 3],
            ];
            if s_px[3] == 0 {
                continue;
            }
            let b_px = [
                d_data[d_off],
                d_data[d_off + 1],
                d_data[d_off + 2],
                d_data[d_off + 3],
            ];
            let out = blend_pixel_premul(b_px, s_px, opacity, mode);
            d_data[d_off..d_off + 4].copy_from_slice(&out);
        }
    }
    drop(d_data);
    dst.mark_dirty();
    Some(())
}

impl BlendMode {
    /// Human-readable label for layer blend mode selectors.
    pub fn label(self) -> String {
        match self {
            BlendMode::Normal => gettext("Normal"),
            BlendMode::Multiply => gettext("Multiply"),
            BlendMode::Screen => gettext("Screen"),
            BlendMode::Overlay => gettext("Overlay"),
            BlendMode::Darken => gettext("Darken"),
            BlendMode::Lighten => gettext("Lighten"),
        }
    }
}

/// Lightweight metadata snapshot of a layer's non-pixel properties for
/// [`super::history::UndoAction::UndoLayerProps`] so visibility, lock, opacity,
/// blend mode, and rename edits never clone full layer surfaces.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerMeta {
    pub name: String,
    pub visible: bool,
    pub locked: bool,
    pub opacity: f64,
    pub blend_mode: BlendMode,
}

/// Lightweight metadata snapshot of a layer for UI panels.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSummary {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    pub locked: bool,
    pub opacity: f64,
    pub blend_mode: BlendMode,
    pub active: bool,
    pub width: i32,
    pub height: i32,
    pub offset_x: i32,
    pub offset_y: i32,
    /// How many re-editable objects live on this layer, for the layer row.
    pub object_count: usize,
}

/// Single raster layer in the canvas stack.
pub struct Layer {
    pub id: u64,
    pub name: String,
    pub surface: cairo::ImageSurface,
    pub visible: bool,
    pub locked: bool,
    pub opacity: f64,
    pub blend_mode: BlendMode,
    pub offset_x: i32,
    pub offset_y: i32,
    /// Re-editable content drawn on top of [`Layer::base`].
    ///
    /// The surface is still the source of truth — every mutation rebakes
    /// immediately — so this is an EDIT model, not a render model. Geometry inside
    /// each object is layer-local, which is what lets a layer move change only
    /// `offset_x`/`offset_y`.
    pub objects: Vec<super::objects::DrawObject>,
    /// Pixels underneath the objects, so a rebake can start from a clean plate.
    ///
    /// `None` whenever `objects` is empty **and** no undo entry could restore
    /// objects. A flatten that undo can still revert keeps the base, so restoring the
    /// object list can rebake perfectly. Shared by `Rc` on purpose: `clone_layer`
    /// runs for EVERY undo stack snapshot and `MAX_UNDO_STEPS` is 50, so a deep
    /// copy here would blow the 512 MB budget by an order of magnitude. Cloning the
    /// `Rc` is a refcount bump and zero bytes.
    pub base: Option<std::rc::Rc<cairo::ImageSurface>>,
    /// Index of an object the next [`Layer::rebake`] must SKIP painting.
    ///
    /// Transient display state, never part of the document: it exists so re-editing a
    /// Text object does not draw it twice — the object is still in `objects`, so a
    /// rebake paints it, and the interactive editor overlays the same content on top,
    /// which reads as a bolder/darker glyph while the user is typing.
    ///
    /// Skipping the PAINT is deliberately safer than removing the object from the
    /// list: a stale index here merely fails to draw something for one frame, whereas
    /// a stale index into a list that shrank could drop the user's content. Nothing
    /// serialises this and `clone_layer` does not need to carry it, so it is cleared
    /// by the callers that own the editing session.
    pub hidden_object: Option<usize>,
}

impl Layer {
    /// Snapshot this layer's mutable metadata properties (no pixel clone).
    pub fn meta(&self) -> LayerMeta {
        LayerMeta {
            name: self.name.clone(),
            visible: self.visible,
            locked: self.locked,
            opacity: self.opacity,
            blend_mode: self.blend_mode,
        }
    }

    /// Restore metadata properties captured via [`Layer::meta`].
    pub fn apply_meta(&mut self, meta: &LayerMeta) {
        self.name = meta.name.clone();
        self.visible = meta.visible;
        self.locked = meta.locked;
        self.opacity = meta.opacity;
        self.blend_mode = meta.blend_mode;
    }

    /// Install a different surface, flattening any live objects into it first.
    ///
    /// This is the CHOKE POINT for every path that swaps a layer's pixels: resize
    /// ticks, rotations, crops, and the undo swap-back. Enumerating those call
    /// sites by hand is exactly the kind of list that goes stale (the reviewer
    /// already found one such list incomplete), so they all route here instead.
    ///
    /// The objects are baked into the OLD surface before it is dropped, so nothing
    /// is lost. `debug_assert!` then catches any path that somehow still holds
    /// objects, because geometry that survived a surface swap would be silently
    /// sheared onto different pixels.
    pub fn replace_surface(&mut self, new: cairo::ImageSurface) {
        // Eager rebaking means the old surface already holds base + objects, so
        // dropping the edit model is the flatten. No allocation, no new pixels.
        self.flatten_objects();
        debug_assert!(
            self.objects.is_empty(),
            "replace_surface left objects behind; their geometry would be sheared"
        );
        self.surface = new;
    }

    /// Test-only constructor: an empty layer of the given size.
    #[cfg(test)]
    pub fn for_test(width: i32, height: i32) -> Self {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width.max(1), height.max(1))
            .expect("allocate test surface");
        Self {
            id: 1,
            name: "Test".into(),
            surface,
            visible: true,
            locked: false,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            offset_x: 0,
            offset_y: 0,
            objects: Vec::new(),
            base: None,
            hidden_object: None,
        }
    }

    /// Deep-copy this layer including its Cairo image surface.
    ///
    /// `objects` is cloned by value and `base` by `Rc` refcount bump: the base is
    /// never deep-copied, because this runs for every undo snapshot.
    pub fn clone_layer(&mut self) -> Option<Self> {
        let surface = clone_surface(&mut self.surface)?;
        Some(Self {
            id: self.id,
            name: self.name.clone(),
            surface,
            visible: self.visible,
            locked: self.locked,
            opacity: self.opacity,
            blend_mode: self.blend_mode,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            objects: self.objects.clone(),
            base: self.base.clone(),
            // Deliberately NOT copied: `hidden_object` is transient display state for
            // the live editing session, not part of the document. Carrying it into a
            // snapshot would make an undo restore a layer whose object is still
            // suppressed, so the user's content would stay invisible with no gesture
            // that brings it back.
            hidden_object: None,
        })
    }
}

/// Ordered stack of raster layers (`layers[0]` is bottommost, `layers.last()` is topmost).
pub struct LayerStack {
    pub layers: Vec<Layer>,
    pub active_index: usize,
    pub next_id: u64,
    pub width: i32,
    pub height: i32,
}

impl LayerStack {
    /// Create a single-layer stack wrapping an existing surface as the Background layer.
    pub fn from_surface(surface: cairo::ImageSurface, name: impl Into<String>) -> Self {
        let width = surface.width().max(1);
        let height = surface.height().max(1);
        Self {
            layers: vec![Layer {
                id: 1,
                name: name.into(),
                surface,
                visible: true,
                locked: false,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                offset_x: 0,
                offset_y: 0,
                objects: Vec::new(),
                base: None,
                hidden_object: None,
            }],
            active_index: 0,
            next_id: 2,
            width,
            height,
        }
    }

    /// Deep-copy the entire layer stack for undo/redo snapshots.
    pub fn clone_stack(&mut self) -> Option<Self> {
        let mut cloned = Vec::with_capacity(self.layers.len());
        for layer in &mut self.layers {
            cloned.push(layer.clone_layer()?);
        }
        Some(Self {
            layers: cloned,
            active_index: self.active_index,
            next_id: self.next_id,
            width: self.width,
            height: self.height,
        })
    }

    pub fn active_layer(&self) -> Option<&Layer> {
        self.layers.get(self.active_index)
    }

    pub fn active_layer_mut(&mut self) -> Option<&mut Layer> {
        self.layers.get_mut(self.active_index)
    }

    pub fn active_surface_mut(&mut self) -> Option<&mut cairo::ImageSurface> {
        self.active_layer_mut().map(|layer| &mut layer.surface)
    }

    /// Returns `true` when the active layer exists and is not locked.
    pub fn is_active_editable(&self) -> bool {
        self.active_layer().is_some_and(|layer| !layer.locked)
    }

    /// Total number of re-editable objects across all layers in the stack.
    pub fn total_object_count(&self) -> usize {
        self.layers.iter().map(|layer| layer.objects.len()).sum()
    }

    /// Zero-overhead single-layer fast path: returns `Some(&Layer)` when there is
    /// only 1 visible layer at `(0, 0)` wrapping `(width, height)` with `opacity == 1.0`
    /// and `BlendMode::Normal`.
    pub fn composited_single_layer(&self) -> Option<&Layer> {
        if self.layers.len() == 1 {
            let layer = &self.layers[0];
            if layer.visible
                && (layer.opacity - 1.0).abs() < 1e-6
                && layer.blend_mode == BlendMode::Normal
                && layer.offset_x == 0
                && layer.offset_y == 0
                && layer.surface.width() == self.width
                && layer.surface.height() == self.height
            {
                return Some(layer);
            }
        }
        None
    }

    /// Mutable counterpart to `composited_single_layer` so callers can flush/read
    /// surface bytes without scratch allocations.
    pub fn composited_single_layer_mut(&mut self) -> Option<&mut Layer> {
        if self.layers.len() == 1 {
            let width = self.width;
            let height = self.height;
            let layer = &mut self.layers[0];
            if layer.visible
                && (layer.opacity - 1.0).abs() < 1e-6
                && layer.blend_mode == BlendMode::Normal
                && layer.offset_x == 0
                && layer.offset_y == 0
                && layer.surface.width() == width
                && layer.surface.height() == height
            {
                return Some(layer);
            }
        }
        None
    }

    /// Composite the sub-rectangle `(rx, ry, rw, rh)` in canvas coordinates into
    /// a caller-supplied premultiplied BGRA buffer (`dst_stride` bytes per row).
    pub fn composite_into_bgra(
        &mut self,
        rx: i32,
        ry: i32,
        rw: i32,
        rh: i32,
        dst: &mut [u8],
        dst_stride: usize,
    ) -> bool {
        if rw <= 0 || rh <= 0 {
            return false;
        }
        let Some(row_bytes) = (rw as usize).checked_mul(4) else {
            return false;
        };
        if dst_stride < row_bytes || dst.len() < dst_stride.saturating_mul(rh as usize) {
            return false;
        }

        // Single-layer fast path: copy directly without intermediate blending.
        if let Some(layer) = self.composited_single_layer_mut() {
            return copy_surface_rect_to_bgra(&mut layer.surface, rx, ry, rw, rh, dst, dst_stride);
        }

        // Clear target rectangle to transparent before compositing bottom-to-top.
        for row in 0..rh as usize {
            let off = row * dst_stride;
            dst[off..off + row_bytes].fill(0);
        }

        let r_x1 = rx.saturating_add(rw);
        let r_y1 = ry.saturating_add(rh);

        for layer in &mut self.layers {
            if !layer.visible || layer.opacity <= 0.0 {
                continue;
            }
            let lw = layer.surface.width();
            let lh = layer.surface.height();
            if lw <= 0 || lh <= 0 {
                continue;
            }
            let lx0 = layer.offset_x;
            let ly0 = layer.offset_y;
            let lx1 = lx0.saturating_add(lw);
            let ly1 = ly0.saturating_add(lh);

            let ix0 = rx.max(lx0);
            let iy0 = ry.max(ly0);
            let ix1 = r_x1.min(lx1);
            let iy1 = r_y1.min(ly1);
            if ix1 <= ix0 || iy1 <= iy0 {
                continue;
            }

            layer.surface.flush();
            let src_stride = layer.surface.stride().max(0) as usize;
            let Ok(src_data) = layer.surface.data() else {
                continue;
            };
            let Some(src_req) = src_stride.checked_mul(lh as usize) else {
                continue;
            };
            if src_data.len() < src_req {
                continue;
            }

            let opacity = layer.opacity.clamp(0.0, 1.0);
            let mode = layer.blend_mode;

            for cy in iy0..iy1 {
                let dst_y = (cy - ry) as usize;
                let src_y = (cy - ly0) as usize;
                let dst_row = dst_y * dst_stride;
                let src_row = src_y * src_stride;

                for cx in ix0..ix1 {
                    let dst_x = (cx - rx) as usize;
                    let src_x = (cx - lx0) as usize;
                    let s_off = src_row + src_x * 4;
                    let d_off = dst_row + dst_x * 4;

                    let s_px = [
                        src_data[s_off],
                        src_data[s_off + 1],
                        src_data[s_off + 2],
                        src_data[s_off + 3],
                    ];
                    if s_px[3] == 0 {
                        continue;
                    }
                    let b_px = [
                        dst[d_off],
                        dst[d_off + 1],
                        dst[d_off + 2],
                        dst[d_off + 3],
                    ];
                    let out = blend_pixel_premul(b_px, s_px, opacity, mode);
                    dst[d_off..d_off + 4].copy_from_slice(&out);
                }
            }
        }

        true
    }

    /// Composite a canvas sub-rectangle into a new `cairo::ImageSurface`.
    pub fn composite_rect(
        &mut self,
        rx: i32,
        ry: i32,
        rw: i32,
        rh: i32,
    ) -> Option<cairo::ImageSurface> {
        if rw < 1 || rh < 1 {
            return None;
        }
        let mut out = cairo::ImageSurface::create(cairo::Format::ARgb32, rw, rh).ok()?;
        let stride = out.stride().max(0) as usize;
        {
            let mut data = out.data().ok()?;
            if !self.composite_into_bgra(rx, ry, rw, rh, &mut data, stride) {
                return None;
            }
        }
        out.mark_dirty();
        Some(out)
    }

    /// Composite the full canvas into a new `cairo::ImageSurface`.
    pub fn composite_full(&mut self) -> Option<cairo::ImageSurface> {
        self.composite_rect(0, 0, self.width, self.height)
    }
    /// Raw (adjustment-free) proxy pieces used to render the live colour preview.
    ///
    /// The preview must apply a slider's adjustment exactly ONCE per tick, which
    /// means nothing cached may already carry an adjustment — otherwise the next
    /// tick would LUT an already-LUTed image and render `adj2(adj1(img))` instead
    /// of `adj2(img)`.
    ///
    /// So the cache holds the raw pieces the compositor needs — everything strictly
    /// BELOW the active layer (pre-composited, which is safe and cheap), the ACTIVE
    /// layer alone, and every layer strictly ABOVE it kept as its own raw entry —
    /// each downscaled to proxy resolution. A tick then blits two proxies, LUTs one
    /// at ~1 MP, and blends the above-layers one at a time, so the full-resolution
    /// clone and composite stay out of the drag loop.
    pub fn live_preview_proxies(&mut self, max_dim: i32) -> Option<LivePreviewProxies> {
        let active_index = self.active_index;
        if active_index >= self.layers.len() {
            return None;
        }
        let (dst_w, dst_h) = proxy_dimensions(self.width, self.height, max_dim);
        if dst_w < 1 || dst_h < 1 {
            return None;
        }
        let canvas_w = self.width.max(1);
        let canvas_h = self.height.max(1);

        let mut below = self.composite_range(0, active_index)?;
        let below = scale_surface_to_dims(&mut below, dst_w, dst_h)?;

        // The above-layers are NOT composited here: a blend mode needs the live
        // backdrop, which only exists once the adjusted active layer is in place.
        // Composing them against an empty canvas would skip every non-Normal mode
        // (`blend_pixel_premul`'s `ba == 0` branch) and turn, say, Multiply into a
        // plain paint. Keep them raw, one entry each, in ascending z-order.
        let scale_axis = (
            dst_w as f64 / canvas_w as f64,
            dst_h as f64 / canvas_h as f64,
        );
        let above = {
            let mut entries = Vec::new();
            for layer in self.layers.iter_mut().skip(active_index + 1) {
                if !layer.visible || layer.opacity <= 0.0 {
                    continue;
                }
                let lw = layer.surface.width().max(1);
                let lh = layer.surface.height().max(1);
                let sw = ((lw as f64) * scale_axis.0).round().max(1.0) as i32;
                let sh = ((lh as f64) * scale_axis.1).round().max(1.0) as i32;
                let surface = scale_surface_to_dims(&mut layer.surface, sw, sh)?;
                entries.push(ProxyLayer {
                    surface,
                    offset: (
                        ((layer.offset_x as f64) * scale_axis.0).round() as i32,
                        ((layer.offset_y as f64) * scale_axis.1).round() as i32,
                    ),
                    opacity: layer.opacity.clamp(0.0, 1.0),
                    blend_mode: layer.blend_mode,
                    visible: layer.visible,
                });
            }
            entries
        };

        let (active, layer_meta) = {
            let layer = self.layers.get_mut(active_index)?;
            let lw = layer.surface.width().max(1);
            let lh = layer.surface.height().max(1);
            let active_w = ((lw as f64) * dst_w as f64 / canvas_w as f64).round() as i32;
            let active_h = ((lh as f64) * dst_h as f64 / canvas_h as f64).round() as i32;
            // Scale straight from the layer's own surface: a cairo `clone()`
            // wrapper shares the pixels but cannot be read through `data()`, so it
            // must not be used here.
            let active = scale_surface_to_dims(&mut layer.surface, active_w.max(1), active_h.max(1))?;
            let meta = (
                layer.offset_x,
                layer.offset_y,
                layer.opacity,
                layer.blend_mode,
                layer.visible,
            );
            (active, meta)
        };
        let (ox, oy, active_opacity, active_blend_mode, active_visible) = layer_meta;
        let active_offset = (
            ((ox as f64) * dst_w as f64 / canvas_w as f64).round() as i32,
            ((oy as f64) * dst_h as f64 / canvas_h as f64).round() as i32,
        );

        Some(LivePreviewProxies {
            below,
            active,
            above,
            active_offset,
            active_opacity,
            active_blend_mode,
            active_visible,
            dst_w,
            dst_h,
        })
    }

    /// Composite `layers[start..end]` at full canvas resolution without touching
    /// any layer's pixels. An empty range yields a transparent canvas.
    fn composite_range(&mut self, start: usize, end: usize) -> Option<cairo::ImageSurface> {
        let start = start.min(self.layers.len());
        let end = end.min(self.layers.len());
        if start >= end {
            return cairo::ImageSurface::create(
                cairo::Format::ARgb32,
                self.width.max(1),
                self.height.max(1),
            )
            .ok();
        }
        if start == 0 && end == self.layers.len() {
            return self.composite_full();
        }
        // `composite_rect` always walks the whole stack, so hide the layers outside
        // the range for the duration of the call and restore their visibility
        // afterwards. Visibility is metadata, not pixels, so nothing is modified.
        let mut saved: Vec<(usize, bool)> = Vec::new();
        for (idx, layer) in self.layers.iter_mut().enumerate() {
            if idx < start || idx >= end {
                saved.push((idx, layer.visible));
                layer.visible = false;
            }
        }
        let composited = self.composite_full();
        for (idx, visible) in saved {
            self.layers[idx].visible = visible;
        }
        composited
    }

    /// Composite the full canvas as [`Self::composite_full`] would, but with the
    /// layer at `index` replaced by an adjusted clone of itself.
    ///
    /// Used by the FULL-RESOLUTION paths only (`surface_snapshot` and
    /// `with_export_surface`), which must describe exactly the document that
    /// "Apply" bakes. The 60 FPS preview does not use this: it would recompute a
    /// full-resolution clone and composite on every tick.
    ///
    /// The original surface is put back before returning, so `self` is left
    /// byte-identical and no caller can observe the preview.
    pub fn composite_full_with_layer_preview(
        &mut self,
        index: usize,
        adj: &Adjustments,
    ) -> Option<cairo::ImageSurface> {
        if index >= self.layers.len() {
            return None;
        }
        if adj.is_identity() {
            return self.composite_full();
        }

        // Clone first: a failure here must leave the stack untouched.
        let adjusted = {
            let layer = self.layers.get_mut(index)?;
            let mut copy = clone_surface(&mut layer.surface)?;
            apply_adjustments_inplace(&mut copy, adj);
            copy.flush();
            copy
        };

        let original = {
            let layer = &mut self.layers[index];
            std::mem::replace(&mut layer.surface, adjusted)
        };

        let composited = self.composite_full();

        // Always restore, even when compositing failed: leaving the preview baked
        // into `layers[index]` would let a read-only operation mutate the document.
        self.layers[index].surface = original;

        composited
    }

    /// Add a new empty transparent layer above the active layer and select it.
    pub fn add_empty_layer(&mut self, name: Option<String>) -> Option<usize> {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, self.width, self.height).ok()?;
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let insert_idx = (self.active_index + 1).min(self.layers.len());
        let layer_name = name.unwrap_or_else(|| format!("{} {}", gettext("Layer"), id));
        self.layers.insert(
            insert_idx,
            Layer {
                id,
                name: layer_name,
                surface,
                visible: true,
                locked: false,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                offset_x: 0,
                offset_y: 0,
                objects: Vec::new(),
                base: None,
                hidden_object: None,
            },
        );
        self.active_index = insert_idx;
        Some(insert_idx)
    }

    /// Duplicate the active layer above itself and select the copy.
    pub fn duplicate_active_layer(&mut self) -> Option<usize> {
        let mut copy = self.layers.get_mut(self.active_index)?.clone_layer()?;
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        copy.id = id;
        copy.name = format!("{} ({})", copy.name, gettext("Copy"));
        copy.locked = false;
        let insert_idx = (self.active_index + 1).min(self.layers.len());
        self.layers.insert(insert_idx, copy);
        self.active_index = insert_idx;
        Some(insert_idx)
    }

    /// Remove the active layer if more than one layer exists.
    pub fn remove_active_layer(&mut self) -> bool {
        if self.layers.len() <= 1 || self.active_index >= self.layers.len() {
            return false;
        }
        self.layers.remove(self.active_index);
        if self.active_index >= self.layers.len() {
            self.active_index = self.layers.len() - 1;
        }
        true
    }

    /// Select layer at `index`.
    pub fn select_layer(&mut self, index: usize) -> bool {
        if index >= self.layers.len() {
            return false;
        }
        self.active_index = index;
        true
    }

    /// Move layer at `index` one slot up (toward top of stack).
    pub fn move_layer_up(&mut self, index: usize) -> bool {
        if index + 1 >= self.layers.len() {
            return false;
        }
        self.layers.swap(index, index + 1);
        if self.active_index == index {
            self.active_index = index + 1;
        } else if self.active_index == index + 1 {
            self.active_index = index;
        }
        true
    }

    /// Move layer at `index` one slot down (toward bottom of stack).
    pub fn move_layer_down(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.layers.len() {
            return false;
        }
        self.layers.swap(index, index - 1);
        if self.active_index == index {
            self.active_index = index - 1;
        } else if self.active_index == index - 1 {
            self.active_index = index;
        }
        true
    }

    /// Merge layer at `index` into the layer directly beneath it (`index - 1`).
    pub fn merge_down(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.layers.len() {
            return false;
        }
        if self.layers[index - 1].locked {
            return false;
        }

        // Ensure target lower layer spans full canvas if offsets differ by compositing
        // the two layers over a canvas-sized buffer when offsets are non-zero, or
        // directly when aligned.
        let top_visible = self.layers[index].visible && self.layers[index].opacity > 0.0;
        if top_visible {
            let (below_slice, top_slice) = self.layers.split_at_mut(index);
            let below = &mut below_slice[index - 1];
            let top = &mut top_slice[0];

            let bw = below.surface.width();
            let bh = below.surface.height();
            let tw = top.surface.width();
            let th = top.surface.height();
            if bw > 0 && bh > 0 && tw > 0 && th > 0 {
                below.surface.flush();
                top.surface.flush();
                let bx0 = below.offset_x;
                let by0 = below.offset_y;
                let tx0 = top.offset_x;
                let ty0 = top.offset_y;
                let ix0 = bx0.max(tx0);
                let iy0 = by0.max(ty0);
                let ix1 = bx0.saturating_add(bw).min(tx0.saturating_add(tw));
                let iy1 = by0.saturating_add(bh).min(ty0.saturating_add(th));
                if ix1 > ix0 && iy1 > iy0 {
                    let b_stride = below.surface.stride().max(0) as usize;
                    let t_stride = top.surface.stride().max(0) as usize;
                    let opacity = top.opacity.clamp(0.0, 1.0);
                    let mode = top.blend_mode;
                    if let (Ok(mut b_data), Ok(t_data)) =
                        (below.surface.data(), top.surface.data())
                    {
                        for cy in iy0..iy1 {
                            let by = (cy - by0) as usize;
                            let ty = (cy - ty0) as usize;
                            for cx in ix0..ix1 {
                                let bx = (cx - bx0) as usize;
                                let tx = (cx - tx0) as usize;
                                let b_off = by * b_stride + bx * 4;
                                let t_off = ty * t_stride + tx * 4;
                                if t_off + 4 > t_data.len() || b_off + 4 > b_data.len() {
                                    continue;
                                }
                                let s_px = [
                                    t_data[t_off],
                                    t_data[t_off + 1],
                                    t_data[t_off + 2],
                                    t_data[t_off + 3],
                                ];
                                if s_px[3] == 0 {
                                    continue;
                                }
                                let d_px = [
                                    b_data[b_off],
                                    b_data[b_off + 1],
                                    b_data[b_off + 2],
                                    b_data[b_off + 3],
                                ];
                                let out = blend_pixel_premul(d_px, s_px, opacity, mode);
                                b_data[b_off..b_off + 4].copy_from_slice(&out);
                            }
                        }
                    }
                    below.surface.mark_dirty();
                }
            }
        }

        // Merging composites two SURFACES, and eager rebaking means both surfaces
        // already hold their own objects. Drop the edit model on both sides so the
        // merged layer cannot keep object geometry that describes only one of them.
        self.layers[index - 1].flatten_objects();
        self.layers[index].flatten_objects();

        self.layers.remove(index);
        if self.active_index >= index && self.active_index > 0 {
            self.active_index -= 1;
        }
        true
    }

    /// Flatten all visible layers into a single `"Background"` layer.
    pub fn flatten_layers(&mut self) -> bool {
        if self.layers.len() <= 1
            && self.composited_single_layer().is_some()
        {
            return false;
        }
        let Some(composited) = self.composite_full() else {
            return false;
        };
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.layers = vec![Layer {
            id,
            name: gettext("Background"),
            surface: composited,
            visible: true,
            locked: false,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            offset_x: 0,
            offset_y: 0,
            objects: Vec::new(),
            base: None,
            hidden_object: None,
        }];
        self.active_index = 0;
        true
    }

    pub fn set_layer_visible(&mut self, index: usize, visible: bool) -> bool {
        let Some(layer) = self.layers.get_mut(index) else {
            return false;
        };
        if layer.visible == visible {
            return false;
        }
        layer.visible = visible;
        true
    }

    pub fn set_layer_locked(&mut self, index: usize, locked: bool) -> bool {
        let Some(layer) = self.layers.get_mut(index) else {
            return false;
        };
        if layer.locked == locked {
            return false;
        }
        layer.locked = locked;
        true
    }

    pub fn set_layer_opacity(&mut self, index: usize, opacity: f64) -> bool {
        let Some(layer) = self.layers.get_mut(index) else {
            return false;
        };
        let clamped = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if (layer.opacity - clamped).abs() < 1e-6 {
            return false;
        }
        layer.opacity = clamped;
        true
    }

    pub fn set_layer_blend_mode(&mut self, index: usize, mode: BlendMode) -> bool {
        let Some(layer) = self.layers.get_mut(index) else {
            return false;
        };
        if layer.blend_mode == mode {
            return false;
        }
        layer.blend_mode = mode;
        true
    }

    pub fn rename_layer(&mut self, index: usize, name: String) -> bool {
        let Some(layer) = self.layers.get_mut(index) else {
            return false;
        };
        if layer.name == name {
            return false;
        }
        layer.name = name;
        true
    }

    /// Summary descriptors for all layers from bottom (`0`) to top (`len - 1`).
    pub fn layer_summaries(&self) -> Vec<LayerSummary> {
        self.layers
            .iter()
            .enumerate()
            .map(|(i, layer)| LayerSummary {
                id: layer.id,
                name: layer.name.clone(),
                visible: layer.visible,
                locked: layer.locked,
                opacity: layer.opacity,
                blend_mode: layer.blend_mode,
                active: i == self.active_index,
                width: layer.surface.width(),
                height: layer.surface.height(),
                offset_x: layer.offset_x,
                offset_y: layer.offset_y,
                object_count: layer.objects.len(),
            })
            .collect()
    }

    /// Insert a surface as a new layer above the active layer and select it.
    pub fn paste_surface_as_layer(
        &mut self,
        surface: cairo::ImageSurface,
        name: Option<String>,
        offset_x: i32,
        offset_y: i32,
    ) -> usize {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let insert_idx = (self.active_index + 1).min(self.layers.len());
        let layer_name = name.unwrap_or_else(|| format!("{} {}", gettext("Pasted Layer"), id));
        self.layers.insert(
            insert_idx,
            Layer {
                id,
                name: layer_name,
                surface,
                visible: true,
                locked: false,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                offset_x,
                offset_y,
                objects: Vec::new(),
                base: None,
                hidden_object: None,
            },
        );
        self.active_index = insert_idx;
        insert_idx
    }

    /// Hit-test topmost visible, unlocked layer with non-transparent pixel at `(img_x, img_y)`.
    pub fn hit_test_layer(&mut self, img_x: f64, img_y: f64) -> Option<usize> {
        let ix = img_x.floor() as i32;
        let iy = img_y.floor() as i32;
        for idx in (0..self.layers.len()).rev() {
            let layer = &mut self.layers[idx];
            if !layer.visible || layer.locked || layer.opacity <= 0.0 {
                continue;
            }
            let lx = ix - layer.offset_x;
            let ly = iy - layer.offset_y;
            let w = layer.surface.width();
            let h = layer.surface.height();
            if lx < 0 || ly < 0 || lx >= w || ly >= h {
                continue;
            }
            layer.surface.flush();
            let stride = layer.surface.stride().max(0) as usize;
            let Ok(data) = layer.surface.data() else {
                continue;
            };
            if let Some(off) = (ly as usize)
                .checked_mul(stride)
                .and_then(|r| r.checked_add((lx as usize).saturating_mul(4)))
                .and_then(|o| o.checked_add(3))
                && data.get(off).copied().unwrap_or(0) > 8
            {
                return Some(idx);
            }
        }
        None
    }

    /// Render an aspect-preserving thumbnail of layer `index` fitting inside `max_dim × max_dim`.
    pub fn render_layer_thumbnail(
        &mut self,
        index: usize,
        max_dim: i32,
    ) -> Option<cairo::ImageSurface> {
        let layer = self.layers.get_mut(index)?;
        layer.surface.flush();
        let sw = layer.surface.width();
        let sh = layer.surface.height();
        if sw < 1 || sh < 1 {
            return None;
        }
        let limit = max_dim.max(8);
        let scale = limit as f64 / sw.max(sh) as f64;
        let tw = ((sw as f64 * scale).round() as i32).clamp(1, limit);
        let th = ((sh as f64 * scale).round() as i32).clamp(1, limit);
        let thumb = cairo::ImageSurface::create(cairo::Format::ARgb32, tw, th).ok()?;
        let cr = cairo::Context::new(&thumb).ok()?;
        cr.set_operator(cairo::Operator::Source);
        cr.scale(tw as f64 / sw as f64, th as f64 / sh as f64);
        let _ = cr.set_source_surface(&layer.surface, 0.0, 0.0);
        cr.source().set_filter(cairo::Filter::Bilinear);
        let _ = cr.paint();
        drop(cr);
        thumb.flush();
        Some(thumb)
    }

}

/// Premultiplied BGRA Porter-Duff Over + W3C blend mode math.
#[inline]
pub(super) fn blend_pixel_premul(
    backdrop: [u8; 4],
    source: [u8; 4],
    opacity: f64,
    mode: BlendMode,
) -> [u8; 4] {
    if opacity <= 0.0 || source[3] == 0 {
        return backdrop;
    }
    let sa = (source[3] as f64 / 255.0) * opacity;
    let ba = backdrop[3] as f64 / 255.0;

    // Fast path for opaque Normal source.
    if mode == BlendMode::Normal && sa >= 1.0 - 1e-6 {
        return [
            source[0].min(source[3]),
            source[1].min(source[3]),
            source[2].min(source[3]),
            source[3],
        ];
    }

    let out_a = (sa + ba * (1.0 - sa)).clamp(0.0, 1.0);
    let out_a_u8 = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;

    let mut out = [0u8, 0, 0, out_a_u8];
    for c in 0..3 {
        let sc = ((source[c] as f64 / 255.0) * opacity).min(sa);
        let bc = (backdrop[c] as f64 / 255.0).min(ba);

        let blended = if ba == 0.0 {
            sc
        } else {
            let term = match mode {
                BlendMode::Normal => ba * sc,
                BlendMode::Multiply => bc * sc,
                BlendMode::Screen => sc * ba + bc * sa - bc * sc,
                BlendMode::Overlay => {
                    if 2.0 * bc <= ba {
                        2.0 * bc * sc
                    } else {
                        sa * ba - 2.0 * (ba - bc) * (sa - sc)
                    }
                }
                BlendMode::Darken => (bc * sa).min(sc * ba),
                BlendMode::Lighten => (bc * sa).max(sc * ba),
            };
            (1.0 - ba) * sc + (1.0 - sa) * bc + term
        };

        let ch_u8 = (blended * 255.0).round().clamp(0.0, 255.0) as u8;
        out[c] = ch_u8.min(out_a_u8);
    }
    out
}

/// Deep-copy an `ARgb32` Cairo image surface.
pub(super) fn clone_surface(surface: &mut cairo::ImageSurface) -> Option<cairo::ImageSurface> {
    surface.flush();
    let w = surface.width();
    let h = surface.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let src_stride = surface.stride().max(0) as usize;
    let row_bytes = (w as usize).checked_mul(4)?;
    if src_stride < row_bytes {
        return None;
    }
    let src_data = surface.data().ok()?;
    if src_data.len() < src_stride.checked_mul(h as usize)? {
        return None;
    }
    let mut dst = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    let dst_stride = dst.stride().max(0) as usize;
    if dst_stride < row_bytes {
        return None;
    }
    {
        let mut dst_data = dst.data().ok()?;
        if dst_data.len() < dst_stride.checked_mul(h as usize)? {
            return None;
        }
        for row in 0..h as usize {
            let s_off = row * src_stride;
            let d_off = row * dst_stride;
            dst_data[d_off..d_off + row_bytes]
                .copy_from_slice(&src_data[s_off..s_off + row_bytes]);
        }
    }
    dst.mark_dirty();
    Some(dst)
}

/// Copy a sub-rectangle `(rx, ry, rw, rh)` from `surface` into `dst` (BGRA premultiplied).
pub(super) fn copy_surface_rect_to_bgra(
    surface: &mut cairo::ImageSurface,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    dst: &mut [u8],
    dst_stride: usize,
) -> bool {
    surface.flush();
    let sw = surface.width();
    let sh = surface.height();
    if rw <= 0 || rh <= 0 || rx < 0 || ry < 0 || rx + rw > sw || ry + rh > sh {
        return false;
    }
    let Some(row_bytes) = (rw as usize).checked_mul(4) else {
        return false;
    };
    let src_stride = surface.stride().max(0) as usize;
    if src_stride < (rx as usize).saturating_mul(4).saturating_add(row_bytes)
        || dst_stride < row_bytes
    {
        return false;
    }
    let Ok(src_data) = surface.data() else {
        return false;
    };
    let Some(req_src) = ((ry + rh) as usize).checked_mul(src_stride) else {
        return false;
    };
    let Some(req_dst) = (rh as usize).checked_mul(dst_stride) else {
        return false;
    };
    if src_data.len() < req_src || dst.len() < req_dst {
        return false;
    }
    for row in 0..rh as usize {
        let s_off = (ry as usize + row) * src_stride + (rx as usize) * 4;
        let d_off = row * dst_stride;
        dst[d_off..d_off + row_bytes].copy_from_slice(&src_data[s_off..s_off + row_bytes]);
    }
    true
}
