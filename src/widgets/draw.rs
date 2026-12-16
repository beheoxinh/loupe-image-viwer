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

//! Drawing canvas widget (`LpDrawCanvas`) backed by a multi-layer Cairo stack,
//! 256×256 tile-deduped undo history, and 512×512 GPU tiled display cache.

mod filters;
mod history;
mod layers;
mod layout;
mod objects;
mod render;
mod text;
mod tools;

#[derive(Clone, Copy, Debug)]
struct ZoomAnimState {
    start_zoom: f64,
    target_zoom: f64,
    start_pan: (f64, f64),
    target_pan: (f64, f64),
    start_us: Option<i64>,
    duration_us: i64,
}

#[derive(Clone, Copy, Debug)]
struct MinimapLayout {
    card: (f64, f64, f64, f64),
    thumb: (f64, f64, f64, f64),
    image_size: (f64, f64),
}

fn point_in_minimap_card((x, y): (f64, f64), (cx, cy, cw, ch): (f64, f64, f64, f64)) -> bool {
    x >= cx && x <= cx + cw && y >= cy && y <= cy + ch
}

fn scaling_filter_for_physical_scale(physical_scale: f64) -> gsk::ScalingFilter {
    if physical_scale >= 3.0 {
        gsk::ScalingFilter::Nearest
    } else if physical_scale < 1.0 {
        gsk::ScalingFilter::Trilinear
    } else {
        gsk::ScalingFilter::Linear
    }
}

fn tool_supports_object_overlay(tool: DrawTool) -> bool {
    matches!(
        tool,
        DrawTool::Move
            | DrawTool::Select
            | DrawTool::Line
            | DrawTool::Arrow
            | DrawTool::Rectangle
            | DrawTool::RoundedRectangle
            | DrawTool::Ellipse
    )
}

fn draw_endpoint_handles(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    scale: f64,
    is_arrow: bool,
) {
    let s = scale.max(1e-3);
    let _ = cr.save();
    cr.move_to(start.0, start.1);
    cr.line_to(end.0, end.1);
    cr.set_line_width(2.0 / s);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.75);
    let _ = cr.stroke();

    cr.move_to(start.0, start.1);
    cr.line_to(end.0, end.1);
    cr.set_line_width(1.5 / s);
    cr.set_dash(&[6.0 / s, 4.0 / s], 0.0);
    cr.set_source_rgba(0.21, 0.52, 0.89, 0.95);
    let _ = cr.stroke();
    cr.set_dash(&[], 0.0);

    let radius = 5.0 / s;
    for (hx, hy) in [start, end] {
        cr.new_sub_path();
        cr.arc(hx, hy, radius, 0.0, std::f64::consts::TAU);
        cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        let _ = cr.fill_preserve();
        cr.set_line_width(1.5 / s);
        cr.set_source_rgba(0.21, 0.52, 0.89, 0.95);
        let _ = cr.stroke();
    }
    if is_arrow {
        cr.new_sub_path();
        cr.arc(end.0, end.1, 2.0 / s, 0.0, std::f64::consts::TAU);
        cr.set_source_rgba(0.21, 0.52, 0.89, 1.0);
        let _ = cr.fill();
    }
    let _ = cr.restore();
}

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::LazyLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::pango;

use crate::deps::*;

pub use filters::{Adjustments, DrawFilter, FilterPreset, Histogram};
pub use layers::{BlendMode, LayerSummary};
pub use layout::{
    Anchor9, CanvasLayoutConfig, CellFitMode, CollageConfig, CropAspect, CropHandle,
    FrameBackdrop, InteractiveCropState, LayoutTemplate,
};
pub use render::{CompareMode, GuideOverlay};
pub use text::{
    CalloutHandle, CalloutShape, CalloutState, TextAlign, TextBoxHandle, TextBoxState,
    TextBoxStyle,
};
pub use tools::{DrawTool, FillMode, RedactMode, SelectionHandle, StrokeStyle};

use filters::{
    ImageRegion, apply_adjustments_inplace, auto_enhance_adjustments,
    filter_margin, filter_pixels,
};
use history::{
    BaseChange, Dirty, LayerUndoOutcome, TiledStrokeCapture, TiledUndoSnapshot, UndoAction,
    UndoHistory, UndoPixels, UndoSnapshot, UndoTransform, restore_snapshot,
};
use layers::{Layer, LayerStack, clone_surface};
use objects::{
    CalloutStateExt, DrawObject, ObjectEndpointHandle, Rect, hit_test_topmost, place_text_object,
    union_rect,
};
use layout::{
    apply_canvas_layout, apply_straighten_and_crop, compute_paste_placement, crop_layer_stack,
    encode_cropped_png, flip_layer_stack_horizontal, flip_layer_stack_vertical,
    inscribed_straighten_rect, paste_pixbuf_onto_surface, prepare_paste_pixbuf, render_collage,
    render_cropped_surface, resize_image_lanczos3, rotate_layer_stack_90,
};
use render::{
    TiledDisplayCache, build_memory_texture_from_surface, checkerboard_tile_texture,
    draw_callout_overlay, draw_clone_reticle, draw_compare_curtain, draw_crop_overlay,
    draw_guide_overlay, draw_styled_preview, render_adjustment_proxy, render_tiled_layer_stack,
    render_tiled_surface,
};
use text::{
    ActiveText, CachedTextLayout, RichTextLayoutKey, TextLayoutKey, callout_dirty_bounds,
    configure_text_box_layout, configure_text_layout, drag_callout_handle, hit_test_callout,
    hit_test_text_box_handle, render_text_box, resize_text_box_width, text_box_dirty_bounds,
    text_box_width_handle_pos,
};
use tools::{
    CloneStampState, FloatingSelection, Preview, STROKE_TILE_SIZE, SmoothStep, SmoothStroke,
    Stroke, StrokeTileOverlay, apply_flood_fill_to_surface, apply_redact_rect,
    collect_flood_fill_with_options, constrain_point, create_radial_alpha_mask, dab_clone_stamp,
    dirty_rect, draw_polygon, draw_selection, draw_selection_handles, hit_test_selection_handle,
    normalized_selection, paint_pencil_step, paint_soft_brush_step, paint_soft_brush_stroke,
    paint_stroke_tiles, regular_polygon_points, resize_selection_bounds,
    rgba_to_premultiplied_bgra, scale_surface_to_bounds, shape_dirty, stroke_line_width,
    tool_cursor,
};

/// Largest side cairo can back with an image surface. Anything bigger has to be
/// rejected before allocating, not after.
pub(super) const MAX_CANVAS_SIDE: i32 = 32_767;
const MIN_ZOOM: f64 = 0.01;
const MAX_ZOOM: f64 = 50.0;

/// Why these dimensions cannot back a drawing canvas, if they cannot.
pub(super) fn canvas_size_error(width: i32, height: i32) -> Option<String> {
    (width <= 0 || height <= 0 || width > MAX_CANVAS_SIDE || height > MAX_CANVAS_SIDE).then(|| {
        format!(
            "Image dimensions {width}x{height} are outside the {MAX_CANVAS_SIDE} px \
             per-side limit of the drawing canvas."
        )
    })
}

struct CalloutDragOrig {
    orig: CalloutState,
    handle: CalloutHandle,
}

/// Identity of a cached set of raw preview proxies.
///
/// The proxies are raw pixels grouped around the active layer, so they go stale
/// when any of these change — and several of them do NOT bump
/// `surface_generation` (selecting a layer, toggling visibility, changing opacity
/// or a blend mode all leave pixel data untouched but change the composite).
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProxyCacheKey {
    generation: u64,
    active_index: usize,
    layer_count: usize,
    /// Per-layer composer inputs, folded into one hash so the key stays small.
    layer_state: u64,
}

impl ProxyCacheKey {
    fn capture(stack: &LayerStack, generation: u64) -> Self {
        // FNV-1a over the metadata that changes composited output without
        // changing any surface's bytes.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |v: u64| {
            hash ^= v;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        for layer in &stack.layers {
            mix(layer.visible as u64);
            mix((layer.opacity * 1000.0) as i64 as u64);
            mix(layer.blend_mode as u64);
            mix(layer.offset_x as i64 as u64);
            mix(layer.offset_y as i64 as u64);
            mix(layer.surface.width() as i64 as u64);
            mix(layer.surface.height() as i64 as u64);
        }
        Self {
            generation,
            active_index: stack.active_index,
            layer_count: stack.layers.len(),
            layer_state: hash,
        }
    }
}

mod imp {
    use super::*;

    pub struct LpDrawCanvas {
        pub(super) layers: RefCell<Option<LayerStack>>,
        pub(super) original_surface: RefCell<Option<cairo::ImageSurface>>,
        pub(super) display_cache: RefCell<TiledDisplayCache>,
        pub(super) original_cache: RefCell<TiledDisplayCache>,
        pub(super) compare_mode: Cell<CompareMode>,
        pub(super) compare_split: Cell<f64>,
        pub(super) compare_dragging: Cell<bool>,
        pub(super) guide_overlay: Cell<GuideOverlay>,
        pub(super) grid_spacing: Cell<i32>,
        pub(super) adjustments: Cell<Adjustments>,
        /// Raw, ADJUSTMENT-FREE proxy groups (below/active/above the active
        /// layer). Nothing here ever carries an adjustment, so a slider tick can
        /// LUT the active group once without compounding with the previous tick.
        pub(super) adjustment_proxy_parts: RefCell<Option<layers::LivePreviewProxies>>,
        /// Scratch the size of the active proxy, reused every tick.
        pub(super) adjustment_proxy_active_scratch: RefCell<Option<cairo::ImageSurface>>,
        pub(super) adjustment_proxy_dst: RefCell<Option<cairo::ImageSurface>>,
        pub(super) adjustment_proxy_texture: RefCell<Option<gdk::Texture>>,
        /// `active_index` the cached proxy parts were built for, plus the layer
        /// metadata that changes composited pixels without bumping the generation.
        pub(super) adjustment_proxy_key: Cell<Option<ProxyCacheKey>>,
        pub(super) filter_preset: Cell<FilterPreset>,
        pub(super) surface_generation: Cell<u64>,
        pub(super) history: RefCell<UndoHistory>,
        pub(super) preview: RefCell<Option<Preview>>,
        pub(super) stroke: RefCell<Option<Stroke>>,
        pub(super) smooth_stroke: RefCell<SmoothStroke>,
        pub(super) stroke_tiles: RefCell<Option<StrokeTileOverlay>>,
        pub(super) stroke_overlay_alpha: Cell<f64>,
        pub(super) stroke_overlay_grouped: Cell<bool>,
        pub(super) tool: Cell<DrawTool>,
        pub(super) color: RefCell<gdk::RGBA>,
        pub(super) line_width: Cell<f64>,
        pub(super) fill_shape: Cell<bool>,
        pub(super) stroke_style: Cell<StrokeStyle>,
        pub(super) fill_mode: Cell<FillMode>,
        pub(super) fill_color: RefCell<gdk::RGBA>,
        pub(super) fill_color_explicit: Cell<bool>,
        pub(super) brush_softness: Cell<f64>,
        pub(super) bucket_tolerance: Cell<u8>,
        pub(super) bucket_global: Cell<bool>,
        pub(super) redact_mode: Cell<RedactMode>,
        pub(super) polygon_sides: Cell<u8>,
        pub(super) changed: Cell<bool>,
        /// Active selection in image coordinates: `(x0, y0, x1, y1)`.
        pub(super) selection: RefCell<Option<(f64, f64, f64, f64)>>,
        /// Set when a drag committed an edit, so the click that GTK delivers
        /// right after the drag ends does not repeat it.
        pub(super) suppress_click: Cell<bool>,
        /// Tiles touched by the direct stroke in progress, deduplicated at 256×256.
        pub(super) stroke_undo: RefCell<TiledStrokeCapture>,
        /// Deferred Move lift `(x0, y0, w, h)` waiting for actual pointer motion.
        pub(super) pending_move: Cell<Option<(f64, f64, i32, i32)>>,
        /// Layer Move tool active drag state: `(layer_idx, orig_ox, orig_oy, start_ix, start_iy)`.
        #[allow(clippy::type_complexity)]
        pub(super) layer_move_orig: Cell<Option<(usize, i32, i32, f64, f64)>>,
        /// Layer Free-Transform resize drag state.
        #[allow(clippy::type_complexity)]
        pub(super) layer_resize_orig: RefCell<
            Option<(usize, LayerStack, (f64, f64, f64, f64), SelectionHandle, cairo::ImageSurface)>,
        >,
        /// Active smart snap guide lines in canvas coordinates `(vertical_x, horizontal_y)`.
        pub(super) smart_guides: Cell<(Option<f64>, Option<f64>)>,
        /// Photoshop Move tool options.
        pub(super) auto_select_layer: Cell<bool>,
        pub(super) show_transform_controls: Cell<bool>,
        /// Temporary Spacebar hand-pan override.
        pub(super) space_pan_active: Cell<bool>,
        /// Last integer canvas coordinate emitted by `"pointer-moved"`.
        pub(super) last_pointer_img: Cell<(i32, i32)>,
        /// Floating selection lifted from the active layer for moving.
        pub(super) floating_selection: RefCell<Option<FloatingSelection>>,
        /// Original surface/bounds during floating selection 8-handle resize.
        #[allow(clippy::type_complexity)]
        pub(super) floating_resize_orig:
            RefCell<Option<(cairo::ImageSurface, (f64, f64, f64, f64), SelectionHandle, (f64, f64))>>,
        /// Original bounds during non-floating selection 8-handle resize.
        #[allow(clippy::type_complexity)]
        pub(super) selection_resize_orig:
            Cell<Option<((f64, f64, f64, f64), SelectionHandle, (f64, f64))>>,
        /// Clone stamp state and stroke source snapshot.
        pub(super) clone_state: RefCell<CloneStampState>,
        pub(super) clone_source_snapshot: RefCell<Option<cairo::ImageSurface>>,
        pub(super) drag_alt_pressed: Cell<bool>,
        pub(super) click_alt_pressed: Cell<bool>,
        /// Live on-canvas active callout state and drag state.
        pub(super) active_callout: RefCell<Option<CalloutState>>,
        pub(super) callout_drag_orig: RefCell<Option<super::CalloutDragOrig>>,
        pub(super) callout_creating_start: Cell<Option<(f64, f64)>>,
        /// Interactive crop & straighten state.
        pub(super) crop_state: RefCell<Option<InteractiveCropState>>,
        pub(super) crop_aspect: Cell<CropAspect>,
        pub(super) crop_auto_inscribe: Cell<bool>,
        pub(super) crop_straighten_deg: Cell<f64>,
        pub(super) crop_drag_start: Cell<Option<(f64, f64)>>,
        pub(super) crop_drag_orig_rect: Cell<Option<(f64, f64, f64, f64)>>,
        /// Live on-canvas active text edit state.
        pub(super) active_text: RefCell<Option<ActiveText>>,
        pub(super) text_version: Cell<u64>,
        pub(super) cached_text_layout: RefCell<Option<CachedTextLayout>>,
        #[allow(clippy::type_complexity)]
        pub(super) cached_rich_text_layout:
            RefCell<Option<(RichTextLayoutKey, pango::Layout, (f64, f64, f64, f64))>>,
        /// Starting `(x, y)` in image coords while dragging the active text box.
        pub(super) text_drag_start: Cell<Option<(f64, f64)>>,
        pub(super) text_box_drag_handle: Cell<Option<TextBoxHandle>>,
        pub(super) text_box_drag_orig_width: Cell<f64>,
        pub(super) active_text_box_width: Cell<Option<f64>>,
        pub(super) text_box_style: RefCell<TextBoxStyle>,
        /// Default text styling `(family, font_size, bold, italic, wrap)`.
        pub(super) text_style_defaults: RefCell<(String, f64, bool, bool, bool)>,
        /// Zoom multiplier (1.0 = best fit, clamped to MIN_ZOOM..=MAX_ZOOM).
        pub(super) zoom: Cell<f64>,
        /// Pan offset in display pixels.
        pub(super) pan: Cell<(f64, f64)>,
        /// Pending View-mode transform snapshot awaiting image load and allocation.
        pub(super) pending_initial_view:
            Cell<Option<crate::widgets::image::ViewTransformSnapshot>>,
        /// Root GtkWindow coordinates of View's anchor point during Edit handoff.
        pub(super) pending_anchor_in_window: Cell<Option<(f64, f64)>>,
        /// Lossless `(rotation_quadrants_cw, mirrored)` from View awaiting `install_loaded_surface`.
        pub(super) pending_initial_orientation: Cell<(u8, bool)>,
        /// Instant preview texture shown while the full-res Edit surface decodes asynchronously.
        #[allow(clippy::type_complexity)]
        pub(super) preview_handoff: RefCell<Option<(gdk::Texture, i32, i32, u8, bool)>>,
        /// Target logical scale preserved across layout resizes until user/geometry resets zoom.
        pub(super) preserve_scale_until_user_zoom: Cell<Option<f64>>,
        /// Active pinch-to-zoom `(start_zoom, anchor_img)` captured at gesture begin.
        pub(super) pinch_orig: Cell<Option<(f64, (f64, f64))>>,
        /// Active frame-clock zoom animation state.
        pub(super) zoom_anim: Cell<Option<super::ZoomAnimState>>,
        /// Active frame-clock tick callback ID for zoom animation.
        pub(super) zoom_anim_tick: RefCell<Option<gtk::TickCallbackId>>,
        /// Whether the user is currently dragging inside the corner mini-map navigator.
        pub(super) minimap_dragging: Cell<bool>,
        /// Widget-space press position when dragging inside the mini-map.
        pub(super) minimap_drag_start: Cell<(f64, f64)>,
        /// Monotonic revision bumped when canvas pixels/layers change (never on pan/zoom).
        pub(super) minimap_revision: Cell<u64>,
        /// Cached downscaled mini-map texture keyed by `minimap_revision`.
        pub(super) minimap_thumb: RefCell<Option<(u64, gdk::Texture)>>,
        /// Pan drag initial offset for `Move` tool pan.
        pub(super) pan_drag_start: Cell<(f64, f64)>,
        pub(super) is_panning: Cell<bool>,
        /// Pan drag initial offset for middle mouse button pan.
        pub(super) middle_pan_drag_start: Cell<(f64, f64)>,
        pub(super) is_middle_panning: Cell<bool>,
        /// Last known cursor position in widget coordinates.
        pub(super) pointer_pos: Cell<Option<(f64, f64)>>,
        /// Index into the ACTIVE layer's `objects` of the object the user picked
        /// with the Select tool.
        ///
        /// This indexes a `Vec` that belongs to one specific layer, so it MUST be
        /// cleared whenever the active layer changes: left stale it would point at
        /// an unrelated object on the new layer.
        pub(super) active_object: Cell<Option<usize>>,
        /// Object drag in progress: `(object index, (dx, dy) applied so far)`.
        pub(super) object_drag_orig: Cell<Option<(usize, (f64, f64))>>,
        /// Object RESIZE in progress: the object's index, a clone of the object as it
        /// was when the handle was pressed, which handle is being dragged, and the
        /// press point in image coordinates.
        ///
        /// Only the ONE object is cloned, never the whole object list: a resize drag
        /// fires on every pointer move, and cloning a layer's full object vec per tick
        /// would be needless work on the hot path. The drag-end handler rebuilds the
        /// "before" list from this single original.
        #[allow(clippy::type_complexity)]
        pub(super) object_resize_orig:
            RefCell<Option<(usize, DrawObject, SelectionHandle, (f64, f64))>>,
        /// Press-time snapshot while dragging one endpoint of a selected Arrow/Line.
        #[allow(clippy::type_complexity)]
        pub(super) object_endpoint_orig:
            RefCell<Option<(usize, DrawObject, ObjectEndpointHandle, (f64, f64))>>,
        /// When set, the active text editor is EDITING an existing
        /// [`DrawObject::Text`] at this index instead of creating a new one.
        ///
        /// `commit_active_text` replaces `objects[idx]` rather than pushing, and
        /// `cancel_active_text` clears this WITHOUT touching the object. It is an
        /// index into ONE layer's vec, so it must be cleared wherever
        /// `active_object` is cleared.
        pub(super) editing_text_object: Cell<Option<usize>>,
        /// When set, the active callout editor is EDITING an existing
        /// [`DrawObject::Callout`] at `(layer_index, object_index)` instead of
        /// creating a new one.
        pub(super) editing_callout_object: Cell<Option<(usize, usize)>>,
        /// Cloned `DrawObject` for intra-app copy/cut/paste so copied objects
        /// return re-editably instead of flattening to pixels.
        pub(super) copied_object: RefCell<Option<DrawObject>>,
    }

    impl Default for LpDrawCanvas {
        fn default() -> Self {
            Self {
                layers: RefCell::new(None),
                original_surface: RefCell::new(None),
                display_cache: RefCell::new(TiledDisplayCache::default()),
                original_cache: RefCell::new(TiledDisplayCache::default()),
                compare_mode: Cell::new(CompareMode::None),
                compare_split: Cell::new(0.5),
                compare_dragging: Cell::new(false),
                guide_overlay: Cell::new(GuideOverlay::None),
                grid_spacing: Cell::new(32),
                adjustments: Cell::new(Adjustments::default()),
                adjustment_proxy_parts: RefCell::new(None),
                adjustment_proxy_active_scratch: RefCell::new(None),
                adjustment_proxy_dst: RefCell::new(None),
                adjustment_proxy_texture: RefCell::new(None),
                adjustment_proxy_key: Cell::new(None),
                filter_preset: Cell::new(FilterPreset::Original),
                surface_generation: Cell::new(0),
                history: RefCell::new(UndoHistory::default()),
                preview: RefCell::new(None),
                stroke: RefCell::new(None),
                smooth_stroke: RefCell::new(SmoothStroke::new()),
                stroke_tiles: RefCell::new(None),
                stroke_overlay_alpha: Cell::new(1.0),
                stroke_overlay_grouped: Cell::new(false),
                tool: Cell::new(DrawTool::default()),
                color: RefCell::new(gdk::RGBA::new(1., 0., 0., 1.)),
                line_width: Cell::new(4.),
                fill_shape: Cell::new(false),
                stroke_style: Cell::new(StrokeStyle::Solid),
                fill_mode: Cell::new(FillMode::StrokeOnly),
                fill_color: RefCell::new(gdk::RGBA::new(1., 0., 0., 1.)),
                fill_color_explicit: Cell::new(false),
                brush_softness: Cell::new(0.45),
                bucket_tolerance: Cell::new(20),
                bucket_global: Cell::new(false),
                redact_mode: Cell::new(RedactMode::Pixelate),
                polygon_sides: Cell::new(6),
                changed: Cell::new(false),
                selection: RefCell::new(None),
                suppress_click: Cell::new(false),
                stroke_undo: RefCell::new(TiledStrokeCapture::default()),
                pending_move: Cell::new(None),
                layer_move_orig: Cell::new(None),
                layer_resize_orig: RefCell::new(None),
                smart_guides: Cell::new((None, None)),
                auto_select_layer: Cell::new(false),
                show_transform_controls: Cell::new(true),
                space_pan_active: Cell::new(false),
                last_pointer_img: Cell::new((-1, -1)),
                floating_selection: RefCell::new(None),
                floating_resize_orig: RefCell::new(None),
                selection_resize_orig: Cell::new(None),
                clone_state: RefCell::new(CloneStampState::new(true)),
                clone_source_snapshot: RefCell::new(None),
                drag_alt_pressed: Cell::new(false),
                click_alt_pressed: Cell::new(false),
                active_callout: RefCell::new(None),
                callout_drag_orig: RefCell::new(None),
                callout_creating_start: Cell::new(None),
                crop_state: RefCell::new(None),
                crop_aspect: Cell::new(CropAspect::Free),
                crop_auto_inscribe: Cell::new(true),
                crop_straighten_deg: Cell::new(0.0),
                crop_drag_start: Cell::new(None),
                crop_drag_orig_rect: Cell::new(None),
                active_text: RefCell::new(None),
                text_version: Cell::new(0),
                cached_text_layout: RefCell::new(None),
                cached_rich_text_layout: RefCell::new(None),
                text_drag_start: Cell::new(None),
                text_box_drag_handle: Cell::new(None),
                text_box_drag_orig_width: Cell::new(0.0),
                active_text_box_width: Cell::new(None),
                text_box_style: RefCell::new(TextBoxStyle::default()),
                text_style_defaults: RefCell::new(("Sans".to_string(), 24.0, false, false, true)),
                zoom: Cell::new(1.0),
                pan: Cell::new((0.0, 0.0)),
                pending_initial_view: Cell::new(None),
                pending_anchor_in_window: Cell::new(None),
                pending_initial_orientation: Cell::new((0, false)),
                preview_handoff: RefCell::new(None),
                preserve_scale_until_user_zoom: Cell::new(None),
                pinch_orig: Cell::new(None),
                zoom_anim: Cell::new(None),
                zoom_anim_tick: RefCell::new(None),
                minimap_dragging: Cell::new(false),
                minimap_drag_start: Cell::new((0.0, 0.0)),
                minimap_revision: Cell::new(0),
                minimap_thumb: RefCell::new(None),
                pan_drag_start: Cell::new((0.0, 0.0)),
                is_panning: Cell::new(false),
                middle_pan_drag_start: Cell::new((0.0, 0.0)),
                is_middle_panning: Cell::new(false),
                pointer_pos: Cell::new(None),
                active_object: Cell::new(None),
                object_drag_orig: Cell::new(None),
                object_resize_orig: RefCell::new(None),
                object_endpoint_orig: RefCell::new(None),
                editing_text_object: Cell::new(None),
                editing_callout_object: Cell::new(None),
                copied_object: RefCell::new(None),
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
            click.connect_pressed(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _, _, _| canvas.imp().suppress_click.set(false)
            ));
            click.connect_released(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |gesture, n_press, x, y| {
                    let alt = gesture
                        .current_event_state()
                        .contains(gdk::ModifierType::ALT_MASK);
                    canvas.imp().click_alt_pressed.set(alt);
                    if let Some(layout) = canvas
                        .imp()
                        .minimap_layout(canvas.width() as f64, canvas.height() as f64)
                        && point_in_minimap_card((x, y), layout.card)
                    {
                        return;
                    }
                    // A double-click on an existing Text object re-opens it for
                    // editing. Handled BEFORE `handle_click` so the second press does
                    // not first commit or re-pick something and lose the target.
                    //
                    // `n_press` is `i32` in gtk4-rs 0.11 (`GestureClick::connect_released`
                    // passes `i32`), so the comparison is against 2 directly.
                    if n_press >= 2 && canvas.imp().handle_hand_double_click(x, y) {
                        return;
                    }
                    if n_press >= 2
                        && matches!(canvas.imp().tool.get(), DrawTool::Select | DrawTool::Move)
                        && canvas.imp().begin_text_object_edit(x, y)
                    {
                        return;
                    }
                    canvas.imp().handle_click(x, y);
                }
            ));
            obj.add_controller(click);

            let drag = gtk::GestureDrag::new();
            drag.set_button(gdk::BUTTON_PRIMARY);
            drag.connect_drag_begin(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |gesture, x, y| {
                    let alt = gesture
                        .current_event_state()
                        .contains(gdk::ModifierType::ALT_MASK);
                    canvas.imp().drag_alt_pressed.set(alt);
                    canvas.imp().handle_drag_begin(x, y);
                    if canvas.imp().is_panning.get() || canvas.imp().minimap_dragging.get() {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                    }
                }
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
                move |gesture, _, _| {
                    let imp = canvas.imp();
                    if imp.image_size().is_none() {
                        return;
                    }
                    imp.cancel_zoom_animation();
                    imp.middle_pan_drag_start.set(imp.pan.get());
                    imp.is_middle_panning.set(true);
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    canvas.set_cursor_from_name(Some("grabbing"));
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
                move |_, _, _| {
                    let imp = canvas.imp();
                    if imp.is_middle_panning.take() {
                        imp.restore_cursor();
                    }
                }
            ));
            middle_drag.connect_cancel(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _| {
                    let imp = canvas.imp();
                    if imp.is_middle_panning.take() {
                        imp.restore_cursor();
                    }
                }
            ));
            obj.add_controller(middle_drag);

            let motion = gtk::EventControllerMotion::new();
            motion.connect_enter(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, x, y| {
                    let imp = canvas.imp();
                    imp.pointer_pos.set(Some((x, y)));
                    imp.update_pointer_motion(x, y);
                }
            ));
            motion.connect_motion(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, x, y| {
                    let imp = canvas.imp();
                    imp.pointer_pos.set(Some((x, y)));
                    imp.update_pointer_motion(x, y);
                }
            ));
            motion.connect_leave(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_| {
                    let imp = canvas.imp();
                    imp.pointer_pos.set(None);
                    imp.clear_pointer_coords();
                }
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
                    let ctrl = controller
                        .current_event_state()
                        .contains(gdk::ModifierType::CONTROL_MASK);
                    canvas
                        .imp()
                        .handle_scroll_input(controller.unit(), ctrl, dx, dy)
                }
            ));
            obj.add_controller(scroll);

            let pinch = gtk::GestureZoom::new();
            pinch.connect_begin(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |gesture, _| {
                    let imp = canvas.imp();
                    imp.cancel_zoom_animation();
                    if let Some((scale, ox, oy)) = imp.fit()
                        && let Some((cx, cy)) = gesture.bounding_box_center()
                    {
                        let anchor_img = ((cx - ox) / scale, (cy - oy) / scale);
                        imp.pinch_orig.set(Some((imp.zoom.get(), anchor_img)));
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                    }
                }
            ));
            pinch.connect_scale_changed(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |gesture, scale_delta| {
                    let imp = canvas.imp();
                    if let Some((start_zoom, anchor_img)) = imp.pinch_orig.get()
                        && let Some(center) = gesture.bounding_box_center()
                    {
                        imp.apply_pinch_scale(start_zoom, anchor_img, center, scale_delta);
                    }
                }
            ));
            pinch.connect_end(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _| canvas.imp().pinch_orig.set(None)
            ));
            pinch.connect_cancel(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                move |_, _| canvas.imp().pinch_orig.set(None)
            ));
            obj.add_controller(pinch);

            let key = gtk::EventControllerKey::new();
            key.connect_key_pressed(glib::clone!(
                #[weak(rename_to = canvas)]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, keyval, _, state| {
                    let imp = canvas.imp();
                    match keyval {
                        gdk::Key::Return | gdk::Key::KP_Enter => {
                            if imp.active_callout.borrow().is_some() {
                                canvas.commit_active_callout();
                                return glib::Propagation::Stop;
                            }
                            if imp.tool.get() == DrawTool::Crop
                                && imp.crop_state.borrow().is_some()
                            {
                                let _ = canvas.apply_interactive_crop();
                                return glib::Propagation::Stop;
                            }
                        }
                        gdk::Key::Escape => {
                            if imp.active_callout.borrow().is_some() {
                                canvas.cancel_active_callout();
                                return glib::Propagation::Stop;
                            }
                            if imp.tool.get() == DrawTool::Crop
                                && imp.crop_state.borrow().is_some()
                            {
                                canvas.cancel_interactive_crop();
                                return glib::Propagation::Stop;
                            }
                        }
                        gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
                            if imp.active_text.borrow().is_none()
                                && imp.active_callout.borrow().is_none() =>
                        {
                            if imp.tool.get() == DrawTool::Hand {
                                let step = if state.contains(gdk::ModifierType::SHIFT_MASK) {
                                    128.0
                                } else {
                                    32.0
                                };
                                // Match scroll-pan direction: Right/Down pans viewport right/down
                                // by shifting canvas offset left/up.
                                let (dx, dy) = match keyval {
                                    gdk::Key::Left => (step, 0.0),
                                    gdk::Key::Right => (-step, 0.0),
                                    gdk::Key::Up => (0.0, step),
                                    gdk::Key::Down => (0.0, -step),
                                    _ => (0.0, 0.0),
                                };
                                let cur = imp.pan.get();
                                let new_pan =
                                    imp.clamp_pan((cur.0 + dx, cur.1 + dy), imp.zoom.get());
                                if new_pan != cur {
                                    imp.pan.set(new_pan);
                                    canvas.queue_draw();
                                }
                                return glib::Propagation::Stop;
                            }
                            let step = if state.contains(gdk::ModifierType::SHIFT_MASK) {
                                10
                            } else {
                                1
                            };
                            let (dx, dy) = match keyval {
                                gdk::Key::Left => (-step, 0),
                                gdk::Key::Right => (step, 0),
                                gdk::Key::Up => (0, -step),
                                gdk::Key::Down => (0, step),
                                _ => (0, 0),
                            };
                            if tool_supports_object_overlay(imp.tool.get())
                                && canvas.has_active_object()
                            {
                                let _ = canvas.nudge_active_object(dx as f64, dy as f64);
                                return glib::Propagation::Stop;
                            }
                            if imp.tool.get() == DrawTool::Move
                                && canvas.nudge_active_layer(dx, dy)
                            {
                                return glib::Propagation::Stop;
                            }
                        }
                        _ => {}
                    }
                    glib::Propagation::Proceed
                }
            ));
            obj.add_controller(key);
        }

        fn dispose(&self) {
            self.obj().cancel_active_text();
            self.obj().cancel_active_callout();
            self.obj().cancel_interactive_crop();
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
            *self.layers.borrow_mut() = None;
            *self.original_surface.borrow_mut() = None;
            self.display_cache.borrow_mut().clear();
            self.original_cache.borrow_mut().clear();
            *self.history.borrow_mut() = UndoHistory::default();
            *self.floating_selection.borrow_mut() = None;
            *self.floating_resize_orig.borrow_mut() = None;
            *self.clone_source_snapshot.borrow_mut() = None;
            *self.stroke_tiles.borrow_mut() = None;
            self.stroke_undo.borrow_mut().clear();
            self.smooth_stroke.borrow_mut().clear();
            *self.cached_text_layout.borrow_mut() = None;
            *self.cached_rich_text_layout.borrow_mut() = None;
            *self.copied_object.borrow_mut() = None;
            self.editing_callout_object.set(None);
            *self.adjustment_proxy_parts.borrow_mut() = None;
            *self.adjustment_proxy_active_scratch.borrow_mut() = None;
            *self.adjustment_proxy_dst.borrow_mut() = None;
            *self.adjustment_proxy_texture.borrow_mut() = None;
            *self.preview_handoff.borrow_mut() = None;
            self.cancel_zoom_animation();
            *self.minimap_thumb.borrow_mut() = None;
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
                    glib::subclass::Signal::builder("layers-changed").build(),
                    glib::subclass::Signal::builder("undo-redo-changed").build(),
                    glib::subclass::Signal::builder("pointer-moved")
                        .param_types([i32::static_type(), i32::static_type()])
                        .build(),
                    glib::subclass::Signal::builder("layer-locked-blocked").build(),
                    // A structural layer change (switch / add / duplicate / remove
                    // / reorder / merge / flatten / paste) was refused because a
                    // live colour preview is armed. The UI raises a toast on it so
                    // the refusal does not look like a dead click. Emitted from
                    // `LpDrawCanvas::refuses_while_preview_armed`.
                    glib::subclass::Signal::builder("preview-blocked").build(),
                    // Raster edits and transforms that had to bake live objects into
                    // pixels first. Carries the number baked, so the UI can tell the
                    // user their shapes are no longer re-editable.
                    glib::subclass::Signal::builder("objects-flattened")
                        .param_types([u32::static_type()])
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
            let vw = width as f64;
            let vh = height as f64;
            if self.apply_pending_initial_view_for_size(vw, vh) {
                return;
            }
            if let Some(target_scale) = self.preserve_scale_until_user_zoom.get()
                && vw >= 1.0
                && vh >= 1.0
                && let Some((iw, ih)) = self.image_size()
                && iw >= 1.0
                && ih >= 1.0
            {
                let base_scale = (vw / iw).min(vh / ih);
                if base_scale.is_finite() && base_scale > 0.0 {
                    let prev_zoom = self.zoom.get();
                    let prev_pan = self.pan.get();
                    let new_zoom = (target_scale / base_scale).clamp(MIN_ZOOM, MAX_ZOOM);
                    self.zoom.set(new_zoom);
                    let clamped = self.clamp_pan_for_size(prev_pan, new_zoom, vw, vh);
                    self.pan.set(clamped);
                    let zoom_changed = (new_zoom - prev_zoom).abs() > 1e-9;
                    let pan_changed = (clamped.0 - prev_pan.0).abs() > 1e-9
                        || (clamped.1 - prev_pan.1).abs() > 1e-9;
                    if zoom_changed {
                        self.obj().emit_by_name::<()>("zoom-changed", &[&new_zoom]);
                    }
                    if zoom_changed || pan_changed {
                        self.obj().queue_draw();
                    }
                    return;
                }
            }
            let clamped = self.clamp_pan_for_size(self.pan.get(), self.zoom.get(), vw, vh);
            self.pan.set(clamped);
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
                self.snapshot_preview_handoff(snapshot, widget_width, widget_height, &bounds, is_dark);
                return;
            };

            let (width, height) = {
                let stack_slot = self.layers.borrow();
                let Some(stack) = stack_slot.as_ref() else {
                    return;
                };
                if stack.width < 1 || stack.height < 1 {
                    return;
                }
                (stack.width, stack.height)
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

            if let Some(visible_widget) = image_rect.intersection(&bounds) {
                let vis_img = (
                    (visible_widget.x() as f64 - offset_x) / scale,
                    (visible_widget.y() as f64 - offset_y) / scale,
                    ((visible_widget.x() + visible_widget.width()) as f64 - offset_x) / scale,
                    ((visible_widget.y() + visible_widget.height()) as f64 - offset_y) / scale,
                );
                let display_scale = self.display_scale_factor();
                let filter = scaling_filter_for_physical_scale(scale * display_scale);

                let mode = self.compare_mode.get();
                let split = self.compare_split.get().clamp(0.0, 1.0);
                let has_original = self.original_surface.borrow().is_some();
                let proxy_tex = self.adjustment_proxy_texture.borrow().clone();

                match mode {
                    CompareMode::HoldOriginal if has_original => {
                        let mut orig_slot = self.original_surface.borrow_mut();
                        let mut orig_cache = self.original_cache.borrow_mut();
                        if let Some(orig) = orig_slot.as_mut() {
                            render_original_surface_for_compare(
                                snapshot,
                                &mut orig_cache,
                                orig,
                                (width, height),
                                (disp_width, disp_height),
                                (scale, offset_x, offset_y),
                                &image_rect,
                                &visible_widget,
                                filter,
                                display_scale,
                            );
                        }
                    }
                    CompareMode::VerticalSplit if has_original => {
                        let split_wx = offset_x + disp_width * split;
                        let left_clip = graphene::Rect::new(
                            offset_x as f32,
                            offset_y as f32,
                            (split_wx - offset_x).max(0.0) as f32,
                            disp_height as f32,
                        );
                        if let Some(clip) = left_clip.intersection(&visible_widget) {
                            snapshot.push_clip(&clip);
                            let mut orig_slot = self.original_surface.borrow_mut();
                            let mut orig_cache = self.original_cache.borrow_mut();
                            if let Some(orig) = orig_slot.as_mut() {
                                render_original_surface_for_compare(
                                    snapshot,
                                    &mut orig_cache,
                                    orig,
                                    (width, height),
                                    (disp_width, disp_height),
                                    (scale, offset_x, offset_y),
                                    &image_rect,
                                    &clip,
                                    filter,
                                    display_scale,
                                );
                            }
                            snapshot.pop();
                        }

                        let right_clip = graphene::Rect::new(
                            split_wx as f32,
                            offset_y as f32,
                            (offset_x + disp_width - split_wx).max(0.0) as f32,
                            disp_height as f32,
                        );
                        if let Some(clip) = right_clip.intersection(&visible_widget) {
                            snapshot.push_clip(&clip);
                            if let Some(ref tex) = proxy_tex {
                                render_adjustment_proxy(snapshot, tex, &image_rect, filter);
                            } else {
                                let mut stack_slot = self.layers.borrow_mut();
                                let mut cache = self.display_cache.borrow_mut();
                                if let Some(stack) = stack_slot.as_mut() {
                                    render_tiled_layer_stack(
                                        snapshot,
                                        &mut cache,
                                        stack,
                                        scale,
                                        offset_x,
                                        offset_y,
                                        vis_img,
                                        filter,
                                    );
                                }
                            }
                            snapshot.pop();
                        }

                        draw_compare_curtain(snapshot, &image_rect, &bounds, mode, split);
                    }
                    CompareMode::HorizontalSplit if has_original => {
                        let split_wy = offset_y + disp_height * split;
                        let top_clip = graphene::Rect::new(
                            offset_x as f32,
                            offset_y as f32,
                            disp_width as f32,
                            (split_wy - offset_y).max(0.0) as f32,
                        );
                        if let Some(clip) = top_clip.intersection(&visible_widget) {
                            snapshot.push_clip(&clip);
                            let mut orig_slot = self.original_surface.borrow_mut();
                            let mut orig_cache = self.original_cache.borrow_mut();
                            if let Some(orig) = orig_slot.as_mut() {
                                render_original_surface_for_compare(
                                    snapshot,
                                    &mut orig_cache,
                                    orig,
                                    (width, height),
                                    (disp_width, disp_height),
                                    (scale, offset_x, offset_y),
                                    &image_rect,
                                    &clip,
                                    filter,
                                    display_scale,
                                );
                            }
                            snapshot.pop();
                        }

                        let bottom_clip = graphene::Rect::new(
                            offset_x as f32,
                            split_wy as f32,
                            disp_width as f32,
                            (offset_y + disp_height - split_wy).max(0.0) as f32,
                        );
                        if let Some(clip) = bottom_clip.intersection(&visible_widget) {
                            snapshot.push_clip(&clip);
                            if let Some(ref tex) = proxy_tex {
                                render_adjustment_proxy(snapshot, tex, &image_rect, filter);
                            } else {
                                let mut stack_slot = self.layers.borrow_mut();
                                let mut cache = self.display_cache.borrow_mut();
                                if let Some(stack) = stack_slot.as_mut() {
                                    render_tiled_layer_stack(
                                        snapshot,
                                        &mut cache,
                                        stack,
                                        scale,
                                        offset_x,
                                        offset_y,
                                        vis_img,
                                        filter,
                                    );
                                }
                            }
                            snapshot.pop();
                        }

                        draw_compare_curtain(snapshot, &image_rect, &bounds, mode, split);
                    }
                    _ => {
                        if let Some(ref tex) = proxy_tex {
                            render_adjustment_proxy(snapshot, tex, &image_rect, filter);
                        } else {
                            let mut stack_slot = self.layers.borrow_mut();
                            let mut cache = self.display_cache.borrow_mut();
                            if let Some(stack) = stack_slot.as_mut() {
                                render_tiled_layer_stack(
                                    snapshot,
                                    &mut cache,
                                    stack,
                                    scale,
                                    offset_x,
                                    offset_y,
                                    vis_img,
                                    filter,
                                );
                            }
                        }
                    }
                }
            }

            let guide = self.guide_overlay.get();
            if guide != GuideOverlay::None {
                draw_guide_overlay(
                    snapshot,
                    &image_rect,
                    &bounds,
                    guide,
                    scale,
                    self.grid_spacing.get(),
                );
            }

            if let Some(overlay_bounds) = self.compute_overlay_widget_bounds(
                &bounds,
                scale,
                offset_x,
                offset_y,
                image_width,
                image_height,
            ) {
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

            let physical_scale = scale * self.display_scale_factor();
            if physical_scale >= 8.0
                && let Some(visible_widget) = image_rect.intersection(&bounds)
            {
                let grid_color = gdk::RGBA::new(0.5, 0.5, 0.5, 0.28);
                let line_t = (1.0 / self.display_scale_factor()).max(0.5) as f32;
                let ix0 = (((visible_widget.x() as f64 - offset_x) / scale).floor() as i32).max(1);
                let ix1 = (((visible_widget.x() + visible_widget.width()) as f64 - offset_x)
                    / scale)
                    .ceil() as i32;
                let iy0 = (((visible_widget.y() as f64 - offset_y) / scale).floor() as i32).max(1);
                let iy1 = (((visible_widget.y() + visible_widget.height()) as f64 - offset_y)
                    / scale)
                    .ceil() as i32;
                let max_x = (width - 1).min(ix1);
                let max_y = (height - 1).min(iy1);
                let vy0 = visible_widget.y();
                let vh_vis = visible_widget.height();
                let vx0 = visible_widget.x();
                let vw_vis = visible_widget.width();
                for ix in ix0..=max_x {
                    let sx = (offset_x + ix as f64 * scale) as f32;
                    snapshot.append_color(
                        &grid_color,
                        &graphene::Rect::new(sx, vy0, line_t, vh_vis),
                    );
                }
                for iy in iy0..=max_y {
                    let sy = (offset_y + iy as f64 * scale) as f32;
                    snapshot.append_color(
                        &grid_color,
                        &graphene::Rect::new(vx0, sy, vw_vis, line_t),
                    );
                }
            }

            self.snapshot_minimap(snapshot, widget_width, widget_height, (scale, offset_x, offset_y));

            snapshot.pop();
        }

        fn realize(&self) {
            self.parent_realize();
            self.restore_cursor();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_original_surface_for_compare(
        snapshot: &gtk::Snapshot,
        cache: &mut TiledDisplayCache,
        orig: &mut cairo::ImageSurface,
        (cur_w, cur_h): (i32, i32),
        (disp_width, disp_height): (f64, f64),
        (scale, offset_x, offset_y): (f64, f64, f64),
        image_rect: &graphene::Rect,
        clip_widget: &graphene::Rect,
        filter: gsk::ScalingFilter,
        display_scale: f64,
    ) {
        let orig_w = orig.width();
        let orig_h = orig.height();
        if orig_w < 1 || orig_h < 1 {
            return;
        }
        if orig_w == cur_w && orig_h == cur_h {
            let vis_img = (
                (clip_widget.x() as f64 - offset_x) / scale,
                (clip_widget.y() as f64 - offset_y) / scale,
                ((clip_widget.x() + clip_widget.width()) as f64 - offset_x) / scale,
                ((clip_widget.y() + clip_widget.height()) as f64 - offset_y) / scale,
            );
            render_tiled_surface(
                snapshot,
                cache,
                orig,
                scale,
                offset_x,
                offset_y,
                vis_img,
                filter,
            );
            return;
        }

        let orig_wf = orig_w as f64;
        let orig_hf = orig_h as f64;
        let orig_scale = (disp_width / orig_wf)
            .min(disp_height / orig_hf)
            .max(1e-6);
        let orig_ox = offset_x + (disp_width - orig_wf * orig_scale) * 0.5;
        let orig_oy = offset_y + (disp_height - orig_hf * orig_scale) * 0.5;
        let orig_vis_img = (
            ((clip_widget.x() as f64 - orig_ox) / orig_scale).clamp(0.0, orig_wf),
            ((clip_widget.y() as f64 - orig_oy) / orig_scale).clamp(0.0, orig_hf),
            (((clip_widget.x() + clip_widget.width()) as f64 - orig_ox) / orig_scale)
                .clamp(0.0, orig_wf),
            (((clip_widget.y() + clip_widget.height()) as f64 - orig_oy) / orig_scale)
                .clamp(0.0, orig_hf),
        );
        let orig_filter = scaling_filter_for_physical_scale(orig_scale * display_scale);
        snapshot.push_clip(image_rect);
        render_tiled_surface(
            snapshot,
            cache,
            orig,
            orig_scale,
            orig_ox,
            orig_oy,
            orig_vis_img,
            orig_filter,
        );
        snapshot.pop();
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

        self.install_loaded_surface(surface);
        Ok(())
    }

    /// Install an existing Cairo `ImageSurface` directly into the canvas.
    pub fn load_surface(&self, surface: cairo::ImageSurface) -> bool {
        let w = surface.width();
        let h = surface.height();
        if canvas_size_error(w, h).is_some() {
            return false;
        }
        self.install_loaded_surface(surface);
        true
    }

    /// Install a `gdk_pixbuf::Pixbuf` directly into the canvas.
    pub fn load_pixbuf(&self, pixbuf: &gdk_pixbuf::Pixbuf) -> bool {
        let w = pixbuf.width();
        let h = pixbuf.height();
        if canvas_size_error(w, h).is_some() {
            return false;
        }
        let Ok(surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h) else {
            return false;
        };
        let Ok(cr) = cairo::Context::new(&surface) else {
            return false;
        };
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_pixbuf(pixbuf, 0.0, 0.0);
        let _ = cr.paint();
        drop(cr);
        surface.flush();
        self.install_loaded_surface(surface);
        true
    }

    fn install_loaded_surface(&self, surface: cairo::ImageSurface) {
        self.cancel_active_text();
        self.cancel_active_callout();
        self.cancel_interactive_crop();
        let imp = self.imp();
        *imp.preview_handoff.borrow_mut() = None;
        let (rot_q, mirrored) = imp.pending_initial_orientation.replace((0, false));
        let mut stack = LayerStack::from_surface(surface, gettext("Background"));
        // Match `LpImage` transform order: mirror horizontally first, then rotate CW.
        if mirrored {
            let _ = flip_layer_stack_horizontal(&mut stack);
        }
        for _ in 0..(rot_q % 4) {
            let _ = rotate_layer_stack_90(&mut stack, true);
        }
        let original = stack
            .layers
            .first_mut()
            .and_then(|l| clone_surface(&mut l.surface));
        let w = stack.width;
        let h = stack.height;

        *imp.layers.borrow_mut() = Some(stack);
        *imp.original_surface.borrow_mut() = original;
        *imp.display_cache.borrow_mut() = TiledDisplayCache::new(w, h);
        *imp.original_cache.borrow_mut() = TiledDisplayCache::new(w, h);
        imp.adjustments.set(Adjustments::default());
        *imp.adjustment_proxy_parts.borrow_mut() = None;
        *imp.adjustment_proxy_active_scratch.borrow_mut() = None;
        *imp.adjustment_proxy_dst.borrow_mut() = None;
        *imp.adjustment_proxy_texture.borrow_mut() = None;
        imp.filter_preset.set(FilterPreset::Original);
        imp.bump_generation();
        imp.history.borrow_mut().reset();
        imp.selection.borrow_mut().take();
        imp.pending_move.set(None);
        imp.layer_move_orig.set(None);
        *imp.layer_resize_orig.borrow_mut() = None;
        imp.smart_guides.set((None, None));
        imp.floating_selection.borrow_mut().take();
        *imp.floating_resize_orig.borrow_mut() = None;
        imp.selection_resize_orig.set(None);
        *imp.object_resize_orig.borrow_mut() = None;
        *imp.object_endpoint_orig.borrow_mut() = None;
        *imp.clone_state.borrow_mut() = CloneStampState::new(true);
        *imp.clone_source_snapshot.borrow_mut() = None;
        imp.preview.borrow_mut().take();
        imp.stroke.borrow_mut().take();
        imp.smooth_stroke.borrow_mut().clear();
        imp.stroke_undo.borrow_mut().clear();
        imp.stroke_tiles.borrow_mut().take();
        imp.cached_text_layout.borrow_mut().take();
        imp.cached_rich_text_layout.borrow_mut().take();
        imp.active_text_box_width.set(None);
        imp.text_box_drag_handle.set(None);
        imp.preserve_scale_until_user_zoom.set(None);
        imp.cancel_zoom_animation();
        imp.minimap_dragging.set(false);
        imp.minimap_revision
            .set(imp.minimap_revision.get().wrapping_add(1));
        *imp.minimap_thumb.borrow_mut() = None;
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        imp.is_panning.set(false);
        imp.is_middle_panning.set(false);
        imp.compare_dragging.set(false);
        imp.suppress_click.set(false);
        imp.changed.set(false);
        self.queue_draw();
        self.emit_by_name::<()>("changed", &[]);
        self.emit_by_name::<()>("layers-changed", &[]);
        self.emit_by_name::<()>("selection-changed", &[]);
        if !imp.apply_pending_initial_view_for_size(self.width() as f64, self.height() as f64) {
            self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        }
        self.emit_by_name::<()>("undo-redo-changed", &[]);
    }

    pub fn has_image(&self) -> bool {
        self.imp().layers.borrow().is_some()
    }

    pub fn canvas_dimensions(&self) -> Option<(i32, i32)> {
        self.imp()
            .layers
            .borrow()
            .as_ref()
            .map(|stack| (stack.width, stack.height))
    }

    pub fn has_original_surface(&self) -> bool {
        self.imp().original_surface.borrow().is_some()
    }

    // -------------------------------------------------------------------------
    // Multi-layer public API (WS-4.2)
    // -------------------------------------------------------------------------

    pub fn layer_summaries(&self) -> Vec<LayerSummary> {
        self.imp()
            .layers
            .borrow()
            .as_ref()
            .map(LayerStack::layer_summaries)
            .unwrap_or_default()
    }

    pub fn active_layer_index(&self) -> Option<usize> {
        self.imp().layers.borrow().as_ref().map(|s| s.active_index)
    }

    pub fn layer_count(&self) -> usize {
        self.imp()
            .layers
            .borrow()
            .as_ref()
            .map_or(0, |s| s.layers.len())
    }

    /// Refuse a STRUCTURAL layer change while a live colour preview is armed.
    ///
    /// A preview is pixel data attached to the document, not to a layer: moving
    /// `active_index` would visibly re-target the user's grade onto another layer,
    /// and growing/shrinking the list would silently change what Save writes. The
    /// user decided the operation is refused rather than the preview being dropped,
    /// so callers bail out with their own "did nothing" value and the preview stays
    /// armed. Only the nine entry points that can move `active_index` or change the
    /// layer Vec use this; visibility / lock / opacity / blend-mode / rename go
    /// through `mutate_layers` and must keep working with a preview armed.
    ///
    /// Emits `preview-blocked` so the UI can raise a toast instead of leaving the
    /// click looking dead. Returns `true` when the caller must bail out.
    pub(super) fn refuses_while_preview_armed(&self) -> bool {
        if self.has_pending_live_adjustments() {
            self.emit_by_name::<()>("preview-blocked", &[]);
            true
        } else {
            false
        }
    }

    pub fn add_empty_layer(&self, name: Option<String>) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        self.mutate_layers(|stack| stack.add_empty_layer(name).is_some())
    }

    pub fn duplicate_active_layer(&self) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        self.mutate_layers(|stack| stack.duplicate_active_layer().is_some())
    }

    pub fn remove_active_layer(&self) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        // The object index refers to the layer being removed, so it can never be
        // carried over to whichever layer becomes active next.
        self.imp().set_active_object(None);
        self.mutate_layers(|stack| stack.remove_active_layer())
    }

    pub fn select_layer(&self, index: usize) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let changed = self
            .imp()
            .layers
            .borrow_mut()
            .as_mut()
            .is_some_and(|stack| {
                if stack.active_index == index {
                    false
                } else {
                    stack.select_layer(index)
                }
            });
        if changed {
            // `active_object` indexes the OLD layer's object vec, so it must be
            // dropped: left stale it would point at an unrelated object on the new
            // layer, and Delete would then remove something the user never picked.
            self.imp().set_active_object(None);
            self.imp().object_drag_orig.set(None);
            // Same for a resize in flight: its object index and saved original both
            // belong to the layer being left behind.
            *self.imp().object_resize_orig.borrow_mut() = None;
            *self.imp().object_endpoint_orig.borrow_mut() = None;
            // U5: an in-flight async filter captured `surface_generation` when it read
            // its region and cancels itself if that value moved. Without a bump here,
            // switching layers left the pending filter valid, and its `write_region`
            // guard only fires for the ACTIVE layer — so it could land unguarded on a
            // now-inactive layer that still holds objects. Bumping invalidates any
            // pending read, which is the conservative direction: a filter the user
            // started before switching layers is dropped rather than written to the
            // wrong layer.
            self.imp().bump_generation();
            self.emit_by_name::<()>("layers-changed", &[]);
        }
        changed
    }

    pub fn move_layer_up(&self, index: usize) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        self.mutate_layers(|stack| stack.move_layer_up(index))
    }

    pub fn move_layer_down(&self, index: usize) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        self.mutate_layers(|stack| stack.move_layer_down(index))
    }

    pub fn merge_down(&self, index: usize) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        let mut flattened_count = 0usize;
        let changed = self.mutate_layers(|stack| {
            if index > 0 && index < stack.layers.len() && !stack.layers[index - 1].locked {
                flattened_count =
                    stack.layers[index - 1].objects.len() + stack.layers[index].objects.len();
            }
            stack.merge_down(index)
        });
        if changed && flattened_count > 0 {
            self.imp().reset_transient_object_state(flattened_count);
        }
        changed
    }

    pub fn flatten_layers(&self) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        let mut flattened_count = 0usize;
        let changed = self.mutate_layers(|stack| {
            flattened_count = stack.total_object_count();
            stack.flatten_layers()
        });
        if changed && flattened_count > 0 {
            self.imp().reset_transient_object_state(flattened_count);
        }
        changed
    }

    pub fn set_layer_visible(&self, index: usize, visible: bool) -> bool {
        self.mutate_layer_props(index, |stack| stack.set_layer_visible(index, visible))
    }

    pub fn set_layer_locked(&self, index: usize, locked: bool) -> bool {
        self.mutate_layer_props(index, |stack| stack.set_layer_locked(index, locked))
    }

    pub fn set_layer_opacity(&self, index: usize, opacity: f64) -> bool {
        self.mutate_layer_props(index, |stack| stack.set_layer_opacity(index, opacity))
    }

    pub fn set_layer_blend_mode(&self, index: usize, mode: BlendMode) -> bool {
        self.mutate_layer_props(index, |stack| stack.set_layer_blend_mode(index, mode))
    }

    pub fn rename_layer(&self, index: usize, name: String) -> bool {
        self.mutate_layer_props(index, |stack| stack.rename_layer(index, name))
    }

    pub fn paste_surface_as_layer(
        &self,
        surface: cairo::ImageSurface,
        name: Option<String>,
        offset_x: i32,
        offset_y: i32,
    ) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        if canvas_size_error(surface.width(), surface.height()).is_some() {
            return false;
        }
        self.mutate_layers(|stack| {
            stack.paste_surface_as_layer(surface, name, offset_x, offset_y);
            true
        })
    }

    fn mutate_layers<F>(&self, f: F) -> bool
    where
        F: FnOnce(&mut LayerStack) -> bool,
    {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let prev_snapshot = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let Some(snap) = stack.clone_stack() else {
                return false;
            };
            if !f(stack) {
                return false;
            }
            snap
        };

        // Any layer-stack mutation can reorder, replace or remove the active layer, so
        // the cached object index — which indexes ONE layer's vec — is dropped. Every
        // consumer bounds-checks today, so this is not a live crash, but a stale index
        // would let Delete remove an object the user never picked on the new layer.
        imp.reset_transient_object_state(0);

        imp.history
            .borrow_mut()
            .push_action(UndoAction::UndoLayerStack(prev_snapshot), None);
        imp.invalidate_display_all();
        imp.mark_changed();
        // A metadata edit (visibility / opacity / blend mode / lock / rename) changes
        // the composited result under an armed preview. Rebuild the proxy so the
        // screen keeps describing what Apply would bake, instead of blitting a
        // texture built from the previous layer state.
        self.rebuild_live_preview();
        self.emit_by_name::<()>("layers-changed", &[]);
        true
    }

    /// Lightweight metadata mutation (`name`, `visible`, `locked`, `opacity`,
    /// `blend_mode`) that pushes [`UndoAction::UndoLayerProps`] with zero surface clones.
    fn mutate_layer_props<F>(&self, index: usize, f: F) -> bool
    where
        F: FnOnce(&mut LayerStack) -> bool,
    {
        let imp = self.imp();
        let transition = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let Some(before) = stack.layers.get(index).map(Layer::meta) else {
                return false;
            };
            if !f(stack) {
                return false;
            }
            let Some(layer) = stack.layers.get(index) else {
                return false;
            };
            let after = layer.meta();
            if before == after {
                return false;
            }
            let clear_active_selection =
                index == stack.active_index && (!layer.visible || layer.locked);
            (before, after, clear_active_selection)
        };
        let (before, after, clear_active_selection) = transition;
        if clear_active_selection {
            imp.reset_transient_object_state(0);
        }
        imp.history.borrow_mut().push_action(
            UndoAction::UndoLayerProps {
                layer_index: index,
                before,
                after,
            },
            None,
        );
        imp.invalidate_display_all();
        imp.mark_changed();
        // A metadata edit (visibility / opacity / blend mode) changes the composited
        // result under an armed preview; rebuild the proxy so the screen matches Save.
        self.rebuild_live_preview();
        self.emit_by_name::<()>("layers-changed", &[]);
        true
    }

    // -------------------------------------------------------------------------
    // Compare & Guide overlay API (WS-4.4)
    // -------------------------------------------------------------------------

    pub fn set_compare_mode(&self, mode: CompareMode) {
        let imp = self.imp();
        if imp.compare_mode.get() != mode {
            imp.compare_mode.set(mode);
            self.queue_draw();
        }
    }

    pub fn compare_mode(&self) -> CompareMode {
        self.imp().compare_mode.get()
    }

    pub fn set_compare_split(&self, split: f64) {
        let clamped = if split.is_finite() {
            split.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let imp = self.imp();
        if (imp.compare_split.get() - clamped).abs() > 1e-6 {
            imp.compare_split.set(clamped);
            self.queue_draw();
        }
    }

    pub fn compare_split(&self) -> f64 {
        self.imp().compare_split.get()
    }

    pub fn set_guide_overlay(&self, guide: GuideOverlay) {
        let imp = self.imp();
        if imp.guide_overlay.get() != guide {
            imp.guide_overlay.set(guide);
            self.queue_draw();
        }
    }

    pub fn guide_overlay(&self) -> GuideOverlay {
        self.imp().guide_overlay.get()
    }

    pub fn set_grid_spacing(&self, spacing: i32) {
        let clamped = spacing.clamp(4, 512);
        let imp = self.imp();
        if imp.grid_spacing.get() != clamped {
            imp.grid_spacing.set(clamped);
            if imp.guide_overlay.get() == GuideOverlay::Grid {
                self.queue_draw();
            }
        }
    }

    pub fn grid_spacing(&self) -> i32 {
        self.imp().grid_spacing.get()
    }

    // -------------------------------------------------------------------------
    // Text API
    // -------------------------------------------------------------------------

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
        imp.cached_rich_text_layout.borrow_mut().take();
        imp.active_text_box_width.set(None);
        imp.text_box_drag_handle.set(None);
        imp.text_drag_start.set(None);
        self.queue_draw();
        self.emit_by_name::<()>("text-editing-changed", &[&true]);
        self.emit_by_name::<()>("changed", &[]);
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
            self.emit_by_name::<()>("changed", &[]);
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
        // Draft first, ALWAYS — the next text box must inherit the newest choice even
        // when a selected object is also being restyled below.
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
        let restyled = self.imp().with_active_object(|obj| match obj {
            DrawObject::Text { state, .. } => {
                state.family = family.to_string();
                state.font_size = clamped_size;
                state.bold = bold;
                state.italic = italic;
                state.wrap = wrap;
                true
            }
            DrawObject::Shape { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if updated || restyled {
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

    pub fn set_text_align(&self, align: TextAlign) {
        let imp = self.imp();
        // The global draft is written BEFORE any object branch and is never skipped:
        // `commit_active_text` reads `text_box_style`, so an early return here would
        // leak the selected object's alignment into the next text the user creates.
        {
            let mut style = imp.text_box_style.borrow_mut();
            style.align = align;
        }
        imp.text_version.set(imp.text_version.get().wrapping_add(1));
        let restyled = imp.with_active_object(|obj| match obj {
            DrawObject::Text { state, .. } => {
                state.align = align;
                true
            }
            DrawObject::Shape { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if restyled || imp.active_text.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn text_align(&self) -> TextAlign {
        self.imp().text_box_style.borrow().align
    }

    pub fn set_text_outline(&self, color: Option<gdk::RGBA>, width: f64) {
        let clamped_w = if width.is_finite() {
            width.clamp(0.0, 48.0)
        } else {
            2.0
        };
        let imp = self.imp();
        // Draft first and unconditionally; see `set_text_align` for the leak this avoids.
        {
            let mut style = imp.text_box_style.borrow_mut();
            style.outline_color = color;
            style.outline_width = clamped_w;
        }
        let restyled = imp.with_active_object(|obj| match obj {
            DrawObject::Text { state, .. } => {
                state.outline_color = color;
                state.outline_width = clamped_w;
                true
            }
            DrawObject::Shape { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if restyled || imp.active_text.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn text_outline(&self) -> (Option<gdk::RGBA>, f64) {
        let style = self.imp().text_box_style.borrow();
        (style.outline_color, style.outline_width)
    }

    pub fn set_text_pill_bg(&self, color: Option<gdk::RGBA>, radius: f64) {
        let clamped_r = if radius.is_finite() {
            radius.clamp(0.0, 64.0)
        } else {
            8.0
        };
        let imp = self.imp();
        // Draft first and unconditionally; see `set_text_align` for the leak this avoids.
        {
            let mut style = imp.text_box_style.borrow_mut();
            style.pill_bg_color = color;
            style.pill_radius = clamped_r;
        }
        let restyled = imp.with_active_object(|obj| match obj {
            DrawObject::Text { state, .. } => {
                state.pill_bg_color = color;
                state.pill_radius = clamped_r;
                true
            }
            DrawObject::Shape { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if restyled || imp.active_text.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn text_pill_bg(&self) -> (Option<gdk::RGBA>, f64) {
        let style = self.imp().text_box_style.borrow();
        (style.pill_bg_color, style.pill_radius)
    }

    pub fn set_text_decorations(&self, underline: bool, strikethrough: bool, drop_shadow: bool) {
        let imp = self.imp();
        // Draft first and unconditionally; see `set_text_align` for the leak this avoids.
        let layout_changed = {
            let mut style = imp.text_box_style.borrow_mut();
            let changed = style.underline != underline || style.strikethrough != strikethrough;
            style.underline = underline;
            style.strikethrough = strikethrough;
            style.drop_shadow = drop_shadow;
            changed
        };
        if layout_changed {
            imp.text_version.set(imp.text_version.get().wrapping_add(1));
        }
        let restyled = imp.with_active_object(|obj| match obj {
            DrawObject::Text { state, .. } => {
                state.underline = underline;
                state.strikethrough = strikethrough;
                state.drop_shadow = drop_shadow;
                true
            }
            DrawObject::Shape { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if restyled || imp.active_text.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn text_decorations(&self) -> (bool, bool, bool) {
        let style = self.imp().text_box_style.borrow();
        (style.underline, style.strikethrough, style.drop_shadow)
    }

    pub fn set_text_box_style(&self, style: TextBoxStyle) {
        let imp = self.imp();
        // Draft first and unconditionally; see `set_text_align` for the leak this avoids.
        *imp.text_box_style.borrow_mut() = style.clone();
        imp.text_version.set(imp.text_version.get().wrapping_add(1));
        let restyled = imp.with_active_object(|obj| match obj {
            DrawObject::Text { state, .. } => {
                state.align = style.align;
                state.outline_color = style.outline_color;
                state.outline_width = style.outline_width;
                state.pill_bg_color = style.pill_bg_color;
                state.pill_radius = style.pill_radius;
                state.underline = style.underline;
                state.strikethrough = style.strikethrough;
                state.drop_shadow = style.drop_shadow;
                true
            }
            DrawObject::Shape { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if restyled || imp.active_text.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn text_box_style(&self) -> TextBoxStyle {
        self.imp().text_box_style.borrow().clone()
    }

    pub fn active_text_state(&self) -> Option<TextBoxState> {
        let imp = self.imp();
        let at = imp.active_text.borrow();
        let at = at.as_ref()?;
        let style = imp.text_box_style.borrow();
        Some(TextBoxState::from_active_text(
            at,
            &style,
            imp.active_text_box_width.get(),
        ))
    }

    pub fn set_active_text_state(&self, state: TextBoxState) {
        let imp = self.imp();
        let was_editing = imp.active_text.borrow().is_some();
        let active = state.to_active_text();
        *imp.text_style_defaults.borrow_mut() = (
            active.family.clone(),
            active.font_size,
            active.bold,
            active.italic,
            active.wrap,
        );
        *imp.text_box_style.borrow_mut() = TextBoxStyle {
            align: state.align,
            outline_color: state.outline_color,
            outline_width: state.outline_width,
            pill_bg_color: state.pill_bg_color,
            pill_radius: state.pill_radius,
            underline: state.underline,
            strikethrough: state.strikethrough,
            drop_shadow: state.drop_shadow,
        };
        imp.active_text_box_width.set(state.box_width);
        *imp.active_text.borrow_mut() = Some(active);
        imp.text_version.set(imp.text_version.get().wrapping_add(1));
        imp.cached_text_layout.borrow_mut().take();
        imp.cached_rich_text_layout.borrow_mut().take();
        self.queue_draw();
        if !was_editing {
            self.emit_by_name::<()>("text-editing-changed", &[&true]);
        }
        self.emit_by_name::<()>("changed", &[]);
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
        let (has_active, is_empty) = {
            let slot = imp.active_text.borrow();
            match slot.as_ref() {
                Some(at) => (true, at.text.trim().is_empty()),
                None => (false, false),
            }
        };
        if !has_active {
            return false;
        }

        if is_empty {
            let _ = imp.active_text.borrow_mut().take();
            let _ = imp.active_text_box_width.take();
            imp.cached_text_layout.borrow_mut().take();
            imp.cached_rich_text_layout.borrow_mut().take();
            imp.text_drag_start.set(None);
            imp.text_box_drag_handle.set(None);
            let _ = imp.editing_text_object.take();
            imp.clear_hidden_objects();
            self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));
            self.queue_draw();
            self.emit_by_name::<()>("text-editing-changed", &[&false]);
            self.emit_by_name::<()>("changed", &[]);
            return false;
        }

        // Check preconditions BEFORE consuming `active_text` so a locked layer or
        // missing image keeps the user's draft intact for unlock/retry.
        if imp.image_size().is_none() {
            return false;
        }
        if !imp.active_layer_editable() {
            self.emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }

        let Some(at) = imp.active_text.borrow_mut().take() else {
            return false;
        };
        let box_width = imp.active_text_box_width.take();
        imp.cached_text_layout.borrow_mut().take();
        imp.cached_rich_text_layout.borrow_mut().take();
        imp.text_drag_start.set(None);
        imp.text_box_drag_handle.set(None);
        // Consumed here so no failure path below can leave the edit index armed.
        let editing = imp.editing_text_object.take();
        // Drop the transient paint suppression BEFORE anything else, and before the
        // commit's own rebake in particular.
        //
        // THE TRAP: `hidden_object` still naming the slot we are about to REPLACE would
        // make that rebake skip the newly committed text, so the user's edit would
        // never appear and the commit would look lost. Clearing it before the rebake
        // makes that impossible by construction.
        imp.clear_hidden_objects();
        self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));

        let style = imp.text_box_style.borrow().clone();
        let state = TextBoxState::from_active_text(&at, &style, box_width);
        let text_color = *imp.color.borrow();

        let (index, layer_width, before_state) = {
            let slot = imp.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                drop(slot);
                self.queue_draw();
                self.emit_by_name::<()>("text-editing-changed", &[&false]);
                self.emit_by_name::<()>("changed", &[]);
                return false;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                drop(slot);
                self.queue_draw();
                self.emit_by_name::<()>("text-editing-changed", &[&false]);
                self.emit_by_name::<()>("changed", &[]);
                return false;
            };
            let local_state = TextBoxState {
                x: state.x - layer.offset_x as f64,
                y: state.y - layer.offset_y as f64,
                ..state.clone()
            };
            (stack.active_index, layer.surface.width() as f64, local_state)
        };

        // Text is a first-class OBJECT in v1, exactly like a shape: the colour is
        // captured onto the object so restyling a different object cannot recolour
        // this one, and geometry is stored layer-local.
        //
        // The clip is read HERE, while no borrow is held. `local_selection_clip`
        // itself takes `self.layers.borrow()`, so calling it inside the
        // `borrow_mut()` below would be a shared borrow under a unique one — a
        // real panic, on the path every text commit takes.
        // `Some(idx)` only when that slot really still holds a Text object on an
        // editable layer. A stale index (the object was deleted or the list reordered
        // under us) must not panic: it downgrades to the append behaviour below.
        let replace_idx = editing.filter(|idx| imp.layer_object_is_text(*idx, index));
        // Read `local_selection_clip` only for brand-new commits (and BEFORE taking
        // `layers.borrow_mut()`, since `local_selection_clip` borrows `self.layers`);
        // re-editing an existing object preserves its commit-time clip.
        let new_clip = if replace_idx.is_none() {
            imp.local_selection_clip(index)
        } else {
            None
        };

        let before_list = {
            let mut slot = imp.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(index)) else {
                drop(slot);
                self.queue_draw();
                self.emit_by_name::<()>("text-editing-changed", &[&false]);
                self.emit_by_name::<()>("changed", &[]);
                return false;
            };
            if !layer.ensure_base() {
                drop(slot);
                self.queue_draw();
                self.emit_by_name::<()>("text-editing-changed", &[&false]);
                self.emit_by_name::<()>("changed", &[]);
                return false;
            }
            let before = layer.objects.clone();
            let clip = replace_idx
                .and_then(|idx| layer.objects.get(idx))
                .map(DrawObject::clip)
                .unwrap_or(new_clip);
            let new_object =
                DrawObject::new_text(before_state, text_color, clip, Some(layer_width));
            // REPLACE in place when re-editing: the object count is unchanged across an
            // edit->commit, so the user never accumulates duplicates of a text box they
            // were only trying to fix. `before` already holds the old object, so undo
            // restores the previous content. See `objects::place_text_object`.
            crate::widgets::draw::objects::place_text_object(
                &mut layer.objects,
                replace_idx,
                new_object,
            );
            before
        };

        if !imp.rebake_layer(index) {
            let mut slot = imp.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(index)) {
                layer.objects = before_list.clone();
                let _ = layer.rebake();
            }
            drop(slot);
            self.queue_draw();
            self.emit_by_name::<()>("text-editing-changed", &[&false]);
            self.emit_by_name::<()>("changed", &[]);
            return false;
        }

        // The object list AND the base this entry must be baked against, read in the
        // same borrow. Capturing the base at push time is what makes the entry
        // independent of whatever a previous undo/redo left in `layer.base`.
        let (after_list, base_after) = {
            let slot = imp.layers.borrow();
            slot.as_ref()
                .and_then(|s| s.layers.get(index))
                .map(|l| (l.objects.clone(), l.base.clone()))
                .unwrap_or_default()
        };
        imp.history.borrow_mut().push_action(
            UndoAction::UndoObjects {
                layer_index: index,
                before: before_list,
                after: after_list,
                base_change: BaseChange(base_after),
            },
            None,
        );

        let dirty = Dirty::All;
        imp.invalidate_display_dirty(dirty);
        imp.mark_changed();
        self.emit_by_name::<()>("text-editing-changed", &[&false]);
        true
    }

    pub fn cancel_active_text(&self) {
        let imp = self.imp();
        let had = imp.active_text.borrow_mut().take().is_some();
        // Clearing the cell WITHOUT touching the object is the whole point of cancel:
        // the object being re-edited is still in `objects` and unchanged, so dropping
        // the marker is all that is needed to abandon the edit.
        imp.editing_text_object.set(None);
        // Un-hide before the repaint. The object was never removed, so clearing the
        // suppression is all that is needed — but if we skipped it, a CANCELLED edit
        // would leave the text permanently invisible, which is the one outcome worse
        // than the double-paint this suppression exists to fix.
        imp.clear_hidden_objects();
        imp.cached_text_layout.borrow_mut().take();
        imp.cached_rich_text_layout.borrow_mut().take();
        imp.active_text_box_width.set(None);
        imp.text_box_drag_handle.set(None);
        imp.text_drag_start.set(None);
        if had {
            self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));
            self.queue_draw();
            self.emit_by_name::<()>("text-editing-changed", &[&false]);
            self.emit_by_name::<()>("changed", &[]);
        }
    }

    // -------------------------------------------------------------------------
    // Callout API (`DrawTool::Callout`)
    // -------------------------------------------------------------------------

    pub fn has_active_callout(&self) -> bool {
        self.imp().active_callout.borrow().is_some()
    }

    pub fn active_callout(&self) -> Option<CalloutShape> {
        self.imp().active_callout.borrow().clone()
    }

    pub fn set_active_callout(&self, callout: Option<CalloutState>) {
        let imp = self.imp();
        let changed = imp.active_callout.borrow().is_some() || callout.is_some();
        *imp.active_callout.borrow_mut() = callout;
        *imp.callout_drag_orig.borrow_mut() = None;
        imp.callout_creating_start.set(None);
        self.queue_draw();
        if changed {
            self.emit_by_name::<()>("changed", &[]);
        }
    }

    pub fn set_active_callout_caption(&self, caption: &str) {
        let updated = {
            let mut slot = self.imp().active_callout.borrow_mut();
            if let Some(c) = slot.as_mut() {
                if c.caption == caption {
                    false
                } else {
                    c.caption = caption.to_string();
                    true
                }
            } else {
                false
            }
        };
        if updated {
            self.queue_draw();
            self.emit_by_name::<()>("changed", &[]);
        }
    }

    pub fn commit_active_callout(&self) -> bool {
        let imp = self.imp();
        if imp.active_callout.borrow().is_none() {
            return false;
        }
        // Check preconditions BEFORE consuming `active_callout` so a locked layer or
        // missing image keeps the callout draft intact for unlock/retry.
        if imp.image_size().is_none() {
            return false;
        }
        if !imp.active_layer_editable() {
            self.emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }

        *imp.callout_drag_orig.borrow_mut() = None;
        imp.callout_creating_start.set(None);
        let Some(callout) = imp.active_callout.borrow_mut().take() else {
            return false;
        };
        let editing = imp.editing_callout_object.take();
        imp.clear_hidden_objects();
        self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));

        let (index, local) = {
            let slot = imp.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                self.queue_draw();
                return false;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                self.queue_draw();
                return false;
            };
            let ox = layer.offset_x as f64;
            let oy = layer.offset_y as f64;
            let mut local = callout.clone();
            local.bubble_rect = (
                callout.bubble_rect.0 - ox,
                callout.bubble_rect.1 - oy,
                callout.bubble_rect.2 - ox,
                callout.bubble_rect.3 - oy,
            );
            local.tail_tip = (callout.tail_tip.0 - ox, callout.tail_tip.1 - oy);
            (stack.active_index, local)
        };

        let replace_idx = editing
            .filter(|&(edit_layer, edit_idx)| {
                edit_layer == index && imp.layer_object_is_callout(edit_idx, index)
            })
            .map(|(_, edit_idx)| edit_idx);
        let new_clip = if replace_idx.is_none() {
            imp.local_selection_clip(index)
        } else {
            None
        };

        let (before_list, dirty) = {
            let mut slot = imp.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(index)) else {
                self.queue_draw();
                return false;
            };
            if !layer.ensure_base() {
                self.queue_draw();
                return false;
            }
            let before = layer.objects.clone();
            let existing = replace_idx.and_then(|idx| layer.objects.get(idx));
            let old_bounds = existing.map(DrawObject::bounds);
            let clip = existing.map(DrawObject::clip).unwrap_or(new_clip);
            let new_object = DrawObject::Callout { state: local, clip };
            let new_bounds = new_object.bounds();
            place_text_object(&mut layer.objects, replace_idx, new_object);
            let dirty = old_bounds
                .map(|ob| union_rect(ob, new_bounds))
                .unwrap_or(new_bounds);
            (before, dirty)
        };

        if !imp.rebake_layer_dirty(index, Some(dirty)) {
            let mut slot = imp.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(index)) {
                layer.objects = before_list;
                if layer.objects.is_empty() {
                    layer.base = None;
                }
                let _ = layer.rebake_rect(Some(dirty));
            }
            self.queue_draw();
            return false;
        }

        imp.push_undo_objects(index, before_list);
        true
    }

    pub fn cancel_active_callout(&self) {
        let imp = self.imp();
        let had = imp.active_callout.borrow_mut().take().is_some();
        *imp.callout_drag_orig.borrow_mut() = None;
        imp.callout_creating_start.set(None);
        imp.editing_callout_object.set(None);
        imp.clear_hidden_objects();
        if had {
            self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));
            self.queue_draw();
            self.emit_by_name::<()>("changed", &[]);
        }
    }

    // -------------------------------------------------------------------------
    // Tool & Canvas State API
    // -------------------------------------------------------------------------

    pub fn set_tool(&self, tool: DrawTool) {
        let prev_tool = self.imp().tool.get();
        if !matches!(tool, DrawTool::Move | DrawTool::Select) {
            self.commit_floating_selection();
        }
        if tool != DrawTool::Text {
            self.commit_active_text();
        }
        if tool != DrawTool::Callout {
            self.commit_active_callout();
        }
        if tool != DrawTool::Crop {
            self.cancel_interactive_crop();
        }
        self.imp().abort_active_drawing();
        self.imp().tool.set(tool);
        if tool != prev_tool && !matches!(tool, DrawTool::Move | DrawTool::Select) {
            self.imp().set_active_object(None);
        }
        if tool == DrawTool::Crop {
            self.imp().ensure_crop_state();
        }
        let cursor = if self.imp().space_pan_active.get() {
            "grab"
        } else {
            tool_cursor(tool)
        };
        self.set_cursor_from_name(Some(cursor));
        self.queue_draw();
    }

    pub fn set_space_pan(&self, active: bool) {
        let imp = self.imp();
        if imp.space_pan_active.get() == active {
            return;
        }
        imp.space_pan_active.set(active);
        // Never abort an in-progress pan drag here (handles X11 Space autorepeat
        // and releasing Space slightly before the pointer button).
        imp.restore_cursor();
    }

    pub fn set_auto_select_layer(&self, enabled: bool) {
        self.imp().auto_select_layer.set(enabled);
    }

    pub fn auto_select_layer(&self) -> bool {
        self.imp().auto_select_layer.get()
    }

    pub fn set_show_transform_controls(&self, show: bool) {
        self.imp().show_transform_controls.set(show);
        self.queue_draw();
    }

    pub fn show_transform_controls(&self) -> bool {
        self.imp().show_transform_controls.get()
    }

    pub fn active_layer_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        self.imp().layers.borrow().as_ref().and_then(|s| {
            s.active_layer().map(|l| {
                (
                    l.offset_x,
                    l.offset_y,
                    l.surface.width(),
                    l.surface.height(),
                )
            })
        })
    }

    pub fn layer_thumbnail(&self, index: usize, max_dim: i32) -> Option<cairo::ImageSurface> {
        self.imp()
            .layers
            .borrow_mut()
            .as_mut()
            .and_then(|stack| stack.render_layer_thumbnail(index, max_dim))
    }

    pub fn nudge_active_layer(&self, dx: i32, dy: i32) -> bool {
        if dx == 0 && dy == 0 {
            return false;
        }
        let imp = self.imp();
        let move_info = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let idx = stack.active_index;
            let Some(layer) = stack.layers.get_mut(idx) else {
                return false;
            };
            if layer.locked {
                drop(slot);
                self.emit_by_name::<()>("layer-locked-blocked", &[]);
                return false;
            }
            let prev = (layer.offset_x, layer.offset_y);
            layer.offset_x = layer.offset_x.saturating_add(dx);
            layer.offset_y = layer.offset_y.saturating_add(dy);
            Some((idx, prev))
        };
        if let Some((layer_index, prev_offset)) = move_info {
            imp.history.borrow_mut().push_action(
                UndoAction::MoveLayer {
                    layer_index,
                    offset: prev_offset,
                },
                None,
            );
            imp.invalidate_display_all();
            imp.mark_changed();
            self.emit_by_name::<()>("layers-changed", &[]);
            true
        } else {
            false
        }
    }

    /// Align active layer to canvas edges/center: `-1` = start, `0` = center, `1` = end.
    pub fn align_active_layer(&self, horiz: Option<i8>, vert: Option<i8>) -> bool {
        let imp = self.imp();
        let move_info = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let cw = stack.width;
            let ch = stack.height;
            let idx = stack.active_index;
            let Some(layer) = stack.layers.get_mut(idx) else {
                return false;
            };
            if layer.locked {
                drop(slot);
                self.emit_by_name::<()>("layer-locked-blocked", &[]);
                return false;
            }
            let lw = layer.surface.width();
            let lh = layer.surface.height();
            let prev = (layer.offset_x, layer.offset_y);
            let next_x = match horiz {
                Some(h) if h < 0 => 0,
                Some(0) => (cw - lw) / 2,
                Some(_) => cw - lw,
                None => prev.0,
            };
            let next_y = match vert {
                Some(v) if v < 0 => 0,
                Some(0) => (ch - lh) / 2,
                Some(_) => ch - lh,
                None => prev.1,
            };
            if (next_x, next_y) == prev {
                return false;
            }
            layer.offset_x = next_x;
            layer.offset_y = next_y;
            Some((idx, prev))
        };
        if let Some((layer_index, prev_offset)) = move_info {
            imp.history.borrow_mut().push_action(
                UndoAction::MoveLayer {
                    layer_index,
                    offset: prev_offset,
                },
                None,
            );
            imp.invalidate_display_all();
            imp.mark_changed();
            self.emit_by_name::<()>("layers-changed", &[]);
            true
        } else {
            false
        }
    }

    /// Whether a floating selection is currently lifted above the canvas.
    pub fn has_floating_selection(&self) -> bool {
        self.imp().floating_selection.borrow().is_some()
    }

    /// Bake any floating selection into the active layer surface.
    pub fn commit_floating_selection(&self) -> bool {
        self.imp().finalize_floating_selection(false)
    }

    /// Lift the current selection from the active layer into a floating selection
    /// so it can be moved or resized via the 8 selection handles.
    pub fn lift_selection_as_floating(&self) -> bool {
        let imp = self.imp();
        if imp.floating_selection.borrow().is_some() {
            return true;
        }
        let Some((sx0, sy0, sx1, sy1)) = *imp.selection.borrow() else {
            return false;
        };
        if !imp.active_layer_editable() {
            return false;
        }
        imp.lift_selection_rect((sx0, sy0, sx1, sy1))
    }

    pub fn tool(&self) -> DrawTool {
        self.imp().tool.get()
    }

    pub fn set_color(&self, color: gdk::RGBA) {
        let imp = self.imp();
        imp.color.replace(color);
        if !imp.fill_color_explicit.get() {
            imp.fill_color.replace(color);
        }
        // Restyle the selected object, but keep the draft updated above so the NEXT
        // shape inherits the newest toolbar colour. Skipping the draft is how a
        // "restyle only the selection" branch leaks the object's old style into new
        // content.
        let c = [
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
            color.alpha() as f64,
        ];
        let fill_explicit = imp.fill_color_explicit.get();
        let restyled = imp.with_active_object(|obj| match obj {
            DrawObject::Shape {
                stroke_color,
                fill_color,
                ..
            } => {
                *stroke_color = c;
                if !fill_explicit {
                    *fill_color = c;
                }
                true
            }
            DrawObject::Text { color: tc, .. } => {
                *tc = color;
                true
            }
            DrawObject::Callout { state, .. } => {
                state.stroke_color = color;
                state.text_color = color;
                true
            }
            DrawObject::Stroke {
                tool,
                stroke_color,
                alpha,
                grouped,
                ..
            } => {
                if *tool == DrawTool::Highlight {
                    stroke_color[0] = c[0];
                    stroke_color[1] = c[1];
                    stroke_color[2] = c[2];
                    *alpha = 0.35;
                    *grouped = true;
                } else {
                    *stroke_color = c;
                    *alpha = c[3];
                    *grouped = *alpha < 1.0 - f64::EPSILON;
                }
                true
            }
        });
        if !restyled && (imp.active_text.borrow().is_some() || imp.preview.borrow().is_some()) {
            self.queue_draw();
        }
    }

    pub fn color(&self) -> gdk::RGBA {
        *self.imp().color.borrow()
    }

    pub fn set_line_width(&self, width: f64) {
        let clamped = width.clamp(1., 200.);
        self.imp().line_width.set(clamped);
        // Draft first (so the next shape inherits it), then the selection.
        self.imp().with_active_object(|obj| match obj {
            DrawObject::Shape { width: w, .. } => {
                *w = clamped;
                true
            }
            DrawObject::Text { .. } => false,
            DrawObject::Callout { state, .. } => {
                state.stroke_width = clamped;
                true
            }
            DrawObject::Stroke { tool, width: w, .. } => {
                let target = stroke_line_width(*tool, clamped);
                if (*w - target).abs() < f64::EPSILON {
                    false
                } else {
                    *w = target;
                    true
                }
            }
        });
    }

    pub fn line_width(&self) -> f64 {
        self.imp().line_width.get()
    }

    pub fn set_fill_shape(&self, fill: bool) {
        let imp = self.imp();
        imp.fill_shape.set(fill);
        if fill {
            if imp.fill_mode.get() == FillMode::StrokeOnly {
                imp.fill_mode.set(FillMode::FillAndStroke);
            }
        } else {
            imp.fill_mode.set(FillMode::StrokeOnly);
        }
    }

    pub fn fill_shape(&self) -> bool {
        self.imp().fill_shape.get()
    }

    pub fn set_stroke_style(&self, style: StrokeStyle) {
        self.imp().stroke_style.set(style);
        self.imp().with_active_object(|obj| match obj {
            DrawObject::Shape { stroke_style, .. } => {
                *stroke_style = style;
                true
            }
            DrawObject::Text { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if self.imp().preview.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn stroke_style(&self) -> StrokeStyle {
        self.imp().stroke_style.get()
    }

    pub fn set_fill_mode(&self, mode: FillMode) {
        let imp = self.imp();
        imp.fill_mode.set(mode);
        imp.fill_shape.set(mode != FillMode::StrokeOnly);
        imp.with_active_object(|obj| match obj {
            DrawObject::Shape { fill_mode, .. } => {
                *fill_mode = mode;
                true
            }
            DrawObject::Text { .. } => false,
            DrawObject::Callout { .. } => false,
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if imp.preview.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn fill_mode(&self) -> FillMode {
        self.imp().fill_mode.get()
    }

    pub fn set_fill_color(&self, color: gdk::RGBA) {
        let imp = self.imp();
        imp.fill_color.replace(color);
        imp.fill_color_explicit.set(true);
        let c = [
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
            color.alpha() as f64,
        ];
        imp.with_active_object(|obj| match obj {
            DrawObject::Shape { fill_color, .. } => {
                *fill_color = c;
                true
            }
            DrawObject::Text { .. } => false,
            DrawObject::Callout { state, .. } => {
                state.fill_color = color;
                true
            }
            // A stroke captures its own width, colour, softness and alpha at commit.
            DrawObject::Stroke { .. } => false,
        });
        if imp.preview.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn fill_color(&self) -> gdk::RGBA {
        *self.imp().fill_color.borrow()
    }

    pub fn set_brush_softness(&self, softness: f64) {
        let clamped = if softness.is_finite() {
            softness.clamp(0.0, 1.0)
        } else {
            0.45
        };
        self.imp().brush_softness.set(clamped);
        self.imp().with_active_object(|obj| match obj {
            DrawObject::Stroke {
                tool: DrawTool::Brush,
                softness: s,
                ..
            } => {
                *s = clamped;
                true
            }
            _ => false,
        });
    }

    pub fn brush_softness(&self) -> f64 {
        self.imp().brush_softness.get()
    }

    pub fn set_bucket_tolerance(&self, tolerance: u8) {
        self.imp().bucket_tolerance.set(tolerance.min(100));
    }

    pub fn bucket_tolerance(&self) -> u8 {
        self.imp().bucket_tolerance.get()
    }

    pub fn set_bucket_global(&self, global: bool) {
        self.imp().bucket_global.set(global);
    }

    pub fn bucket_global(&self) -> bool {
        self.imp().bucket_global.get()
    }

    pub fn set_redact_mode(&self, mode: RedactMode) {
        self.imp().redact_mode.set(mode);
        if self.imp().preview.borrow().is_some() {
            self.queue_draw();
        }
    }

    pub fn redact_mode(&self) -> RedactMode {
        self.imp().redact_mode.get()
    }

    pub fn set_polygon_sides(&self, sides: u8) {
        self.imp().polygon_sides.set(sides.clamp(3, 12));
    }

    pub fn polygon_sides(&self) -> u8 {
        self.imp().polygon_sides.get()
    }

    /// Paint a regular polygon with `self.polygon_sides()` vertices onto the active layer.
    pub fn paint_regular_polygon(&self, center: (f64, f64), radius: f64, rotation_rad: f64) -> bool {
        let sides = self.polygon_sides() as usize;
        let pts = regular_polygon_points(center, radius, sides, rotation_rad);
        self.paint_polygon(&pts, true)
    }

    /// Paint an arbitrary polygon or polyline onto the active layer honoring current stroke/fill options.
    pub fn paint_polygon(&self, points: &[(f64, f64)], closed: bool) -> bool {
        if points.len() < 2 || !self.imp().active_layer_editable() {
            return false;
        }
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();

        let imp = self.imp();
        let width = imp.line_width.get();
        let pad = width * 0.5 + 4.0;
        let (mut min_x, mut min_y, mut max_x, mut max_y) =
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for &(px, py) in points {
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
        let dirty = Dirty::Rect(min_x - pad, min_y - pad, max_x + pad, max_y + pad);
        // Flatten BEFORE `push_undo`, for the same reason as `apply_selection`: paints
        // into `layer.surface` are erased by the next rebake otherwise, and the undo
        // ordering must be [flatten, pixels] so one undo peels only the paint.
        imp.flatten_for_raster_edit();
        if !imp.push_undo(dirty) {
            return false;
        }

        let painted = {
            let mut slot = imp.layers.borrow_mut();
            if let Some(stack) = slot.as_mut()
                && let Some(layer) = stack.active_layer_mut()
                && let Ok(cr) = cairo::Context::new(&layer.surface)
            {
                let ox = layer.offset_x as f64;
                let oy = layer.offset_y as f64;
                cr.translate(-ox, -oy);
                if let Some(sel) = *imp.selection.borrow() {
                    let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                    cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                    cr.clip();
                }
                let stroke_col = imp.surface_color();
                let fill_col = imp.surface_fill_color();
                draw_polygon(
                    &cr,
                    points,
                    closed,
                    width,
                    stroke_col,
                    fill_col,
                    imp.stroke_style.get(),
                    imp.fill_mode.get(),
                );
                drop(cr);
                layer.surface.flush();
                true
            } else {
                false
            }
        };

        if !painted {
            imp.history.borrow_mut().discard_last();
            return false;
        }

        imp.invalidate_display_dirty(dirty);
        imp.mark_changed();
        true
    }

    pub fn set_clone_source(&self, x: f64, y: f64) {
        self.imp().clone_state.borrow_mut().set_source(x, y);
        self.queue_draw();
    }

    pub fn clone_source(&self) -> Option<(f64, f64)> {
        self.imp().clone_state.borrow().source_origin
    }

    // -------------------------------------------------------------------------
    // Interactive Crop & Straighten API (`DrawTool::Crop` / WS-7.1)
    // -------------------------------------------------------------------------

    pub fn set_crop_aspect(&self, aspect: CropAspect) {
        let imp = self.imp();
        imp.crop_aspect.set(aspect);
        if let Some((w, h)) = self.canvas_dimensions() {
            if imp.crop_state.borrow().is_none() && imp.tool.get() == DrawTool::Crop {
                imp.ensure_crop_state();
            }
            if let Some(ref mut st) = *imp.crop_state.borrow_mut() {
                st.aspect = aspect;
                st.clamp_to_aspect(w, h);
            }
        }
        self.queue_draw();
    }

    pub fn crop_aspect(&self) -> CropAspect {
        self.imp().crop_aspect.get()
    }

    pub fn set_straighten_deg(&self, deg: f64) {
        let clamped = if deg.is_finite() {
            deg.clamp(-45.0, 45.0)
        } else {
            0.0
        };
        let imp = self.imp();
        imp.crop_straighten_deg.set(clamped);
        if let Some((w, h)) = self.canvas_dimensions() {
            imp.ensure_crop_state();
            if let Some(ref mut st) = *imp.crop_state.borrow_mut() {
                st.straighten_deg = clamped;
                if st.auto_inscribe {
                    let (ix, iy, iw, ih) = inscribed_straighten_rect(w, h, clamped);
                    st.rect = (ix as f64, iy as f64, iw as f64, ih as f64);
                    st.clamp_to_aspect(w, h);
                }
            }
        }
        self.queue_draw();
    }

    pub fn straighten_deg(&self) -> f64 {
        self.imp().crop_straighten_deg.get()
    }

    pub fn set_crop_auto_inscribe(&self, auto_inscribe: bool) {
        let imp = self.imp();
        imp.crop_auto_inscribe.set(auto_inscribe);
        if let Some((w, h)) = self.canvas_dimensions()
            && let Some(ref mut st) = *imp.crop_state.borrow_mut()
        {
            st.auto_inscribe = auto_inscribe;
            if auto_inscribe {
                let (ix, iy, iw, ih) = inscribed_straighten_rect(w, h, st.straighten_deg);
                st.rect = (ix as f64, iy as f64, iw as f64, ih as f64);
                st.clamp_to_aspect(w, h);
            }
        }
        self.queue_draw();
    }

    pub fn crop_auto_inscribe(&self) -> bool {
        self.imp().crop_auto_inscribe.get()
    }

    pub fn crop_rect(&self) -> Option<(i32, i32, i32, i32)> {
        self.imp().crop_state.borrow().as_ref().map(|st| {
            (
                st.rect.0.round() as i32,
                st.rect.1.round() as i32,
                st.rect.2.round().max(1.0) as i32,
                st.rect.3.round().max(1.0) as i32,
            )
        })
    }

    pub fn set_crop_rect(&self, rect: Option<(i32, i32, i32, i32)>) {
        let imp = self.imp();
        let Some(r) = rect else {
            *imp.crop_state.borrow_mut() = None;
            imp.crop_drag_start.set(None);
            imp.crop_drag_orig_rect.set(None);
            self.queue_draw();
            return;
        };
        let Some((w, h)) = self.canvas_dimensions() else {
            return;
        };
        let mut st = imp
            .crop_state
            .borrow()
            .unwrap_or_else(|| InteractiveCropState::new(w, h));
        st.rect = (r.0 as f64, r.1 as f64, r.2.max(1) as f64, r.3.max(1) as f64);
        st.aspect = imp.crop_aspect.get();
        st.straighten_deg = imp.crop_straighten_deg.get();
        st.auto_inscribe = imp.crop_auto_inscribe.get();
        st.clamp_to_bounds(w as f64, h as f64);
        if st.aspect != CropAspect::Free {
            st.clamp_to_aspect(w, h);
        }
        *imp.crop_state.borrow_mut() = Some(st);
        self.queue_draw();
    }

    pub fn cancel_interactive_crop(&self) {
        let imp = self.imp();
        let had = imp.crop_state.borrow_mut().take().is_some();
        imp.crop_drag_start.set(None);
        imp.crop_drag_orig_rect.set(None);
        imp.crop_straighten_deg.set(0.0);
        if had {
            self.set_cursor_from_name(Some(tool_cursor(imp.tool.get())));
            self.queue_draw();
            self.emit_by_name::<()>("changed", &[]);
        }
    }

    pub fn apply_interactive_crop(&self) -> anyhow::Result<()> {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let (angle_deg, crop_rect, auto_inscribe) = {
            let st_slot = imp.crop_state.borrow();
            if let Some(st) = *st_slot {
                let r = (
                    st.rect.0.round() as i32,
                    st.rect.1.round() as i32,
                    st.rect.2.round().max(1.0) as i32,
                    st.rect.3.round().max(1.0) as i32,
                );
                (st.straighten_deg, Some(r), st.auto_inscribe)
            } else {
                (imp.crop_straighten_deg.get(), None, imp.crop_auto_inscribe.get())
            }
        };

        let old_selection = *imp.selection.borrow();
        let (prev_stack, flattened_count) = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                anyhow::bail!("No image loaded on canvas");
            };
            let Some(undo_stack) = stack.clone_stack() else {
                anyhow::bail!("Failed to snapshot layer stack for undo");
            };

            let cw = stack.width;
            let ch = stack.height;
            let mut new_layers = Vec::with_capacity(stack.layers.len());
            let mut out_w = cw;
            let mut out_h = ch;

            for layer in &stack.layers {
                let full_src = if layer.offset_x == 0
                    && layer.offset_y == 0
                    && layer.surface.width() == cw
                    && layer.surface.height() == ch
                {
                    None
                } else {
                    let canvas_surf = cairo::ImageSurface::create(cairo::Format::ARgb32, cw, ch)
                        .map_err(|e| anyhow::anyhow!("Failed to allocate layer surface: {e}"))?;
                    let cr = cairo::Context::new(&canvas_surf)
                        .map_err(|e| anyhow::anyhow!("Failed to create layer context: {e}"))?;
                    cr.set_operator(cairo::Operator::Source);
                    let _ = cr.set_source_surface(
                        &layer.surface,
                        layer.offset_x as f64,
                        layer.offset_y as f64,
                    );
                    let _ = cr.paint();
                    drop(cr);
                    canvas_surf.flush();
                    Some(canvas_surf)
                };
                let src_ref = full_src.as_ref().unwrap_or(&layer.surface);
                let cropped =
                    apply_straighten_and_crop(src_ref, angle_deg, crop_rect, auto_inscribe)?;
                out_w = cropped.width();
                out_h = cropped.height();
                new_layers.push(cropped);
            }

            let count = stack.total_object_count();
            for (idx, surf) in new_layers.into_iter().enumerate() {
                // Route through the choke point so live objects are baked into the
                // pre-transform surface before it is swapped, and the debug_assert
                // catches any geometry that would otherwise be sheared.
                stack.layers[idx].replace_surface(surf);
                stack.layers[idx].offset_x = 0;
                stack.layers[idx].offset_y = 0;
            }
            stack.width = out_w;
            stack.height = out_h;
            (undo_stack, count)
        };
        imp.reset_transient_object_state(flattened_count);

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::StackSnapshot(prev_stack)),
            Some((old_selection, None)),
        );

        *imp.crop_state.borrow_mut() = None;
        imp.crop_drag_start.set(None);
        imp.crop_drag_orig_rect.set(None);
        imp.crop_straighten_deg.set(0.0);
        // A crop rebases the pixels, so a pending preview's coordinates no longer
        // describe the document. Discard it together with the proxy: leaving it
        // armed would keep `has_changes()` true and let Save bake an adjustment the
        // user stopped seeing on screen.
        self.reset_live_adjustments();

        if let Some((w, h)) = self.canvas_dimensions() {
            imp.display_cache.borrow_mut().ensure_dimensions(w, h);
        }
        imp.invalidate_display_all();

        let had_sel = imp.selection.borrow_mut().take().is_some();
        imp.clear_preserved_view();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        if had_sel {
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        self.emit_by_name::<()>("layers-changed", &[]);
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Live Adjustments (60 FPS Proxy), Presets, AutoEnhance & Histogram (WS-6)
    // -------------------------------------------------------------------------

    pub fn set_live_adjustments(&self, adj: Adjustments, preview_only: bool) {
        let imp = self.imp();
        if preview_only {
            let was_pending = !imp.adjustments.get().is_identity();
            imp.adjustments.set(adj);
            let is_pending = !adj.is_identity();
            // The canvas pixels are not modified while previewing, but Save and the
            // close-confirmation must react to a pending preview appearing or being
            // dropped. Emit only on that transition: emitting for every slider tick
            // would recompute the histogram far more often than needed.
            let notify_transition = |canvas: &Self, now_pending: bool| {
                if was_pending != now_pending {
                    canvas.emit_by_name::<()>("changed", &[]);
                }
            };
            // If the preview cannot be rendered we must not keep `adjustments` set:
            // a pending-but-invisible adjustment would later be baked into the layer
            // by the save path, applying an edit the user never saw.
            let drop_preview = |canvas: &Self| {
                imp.adjustments.set(Adjustments::default());
                // Invalidate the cached parts too: they are raw, but a failed
                // preview must not leave a half-built cache behind for the next
                // attempt to blit from.
                *imp.adjustment_proxy_parts.borrow_mut() = None;
                *imp.adjustment_proxy_active_scratch.borrow_mut() = None;
                *imp.adjustment_proxy_dst.borrow_mut() = None;
                *imp.adjustment_proxy_texture.borrow_mut() = None;
                imp.adjustment_proxy_key.set(None);
                canvas.queue_draw();
                notify_transition(canvas, false);
            };
            if !is_pending {
                *imp.adjustment_proxy_dst.borrow_mut() = None;
                *imp.adjustment_proxy_texture.borrow_mut() = None;
                self.queue_draw();
                notify_transition(self, false);
                return;
            }

            // The cached parts are RAW pixels split around the active layer, so
            // they depend on the image, the active layer, and the layer metadata
            // that changes composited output. None of those is `adj`: the
            // adjustment is applied exactly once per tick, below.
            let key = imp
                .layers
                .borrow()
                .as_ref()
                .map(|stack| ProxyCacheKey::capture(stack, imp.surface_generation.get()));
            let need_parts = key.is_none()
                || imp.adjustment_proxy_parts.borrow().is_none()
                || imp.adjustment_proxy_key.get() != key;
            if need_parts {
                let parts = {
                    let mut slot = imp.layers.borrow_mut();
                    slot.as_mut().and_then(|stack| stack.live_preview_proxies(1280))
                };
                let Some(parts) = parts else {
                    // No layers, or the proxies could not be allocated: drop the
                    // preview rather than leave an invisible edit armed for save.
                    drop_preview(self);
                    return;
                };
                let Ok(dst) =
                    cairo::ImageSurface::create(cairo::Format::ARgb32, parts.dst_w, parts.dst_h)
                else {
                    drop_preview(self);
                    return;
                };
                let Ok(scratch) = cairo::ImageSurface::create(
                    cairo::Format::ARgb32,
                    parts.active.width(),
                    parts.active.height(),
                ) else {
                    drop_preview(self);
                    return;
                };
                *imp.adjustment_proxy_dst.borrow_mut() = Some(dst);
                *imp.adjustment_proxy_active_scratch.borrow_mut() = Some(scratch);
                *imp.adjustment_proxy_parts.borrow_mut() = Some(parts);
                imp.adjustment_proxy_key.set(key);
            }

            // One LUT over ~1 MP plus two blits per tick; the 24 MP layer clone
            // and full composite only happen when `need_parts` is true.
            let mut texture_ready = None;
            {
                let mut parts_slot = imp.adjustment_proxy_parts.borrow_mut();
                let mut dst_slot = imp.adjustment_proxy_dst.borrow_mut();
                let mut scratch_slot = imp.adjustment_proxy_active_scratch.borrow_mut();
                if let (Some(parts), Some(dst), Some(scratch)) = (
                    parts_slot.as_mut(),
                    dst_slot.as_mut(),
                    scratch_slot.as_mut(),
                ) && parts.render_into(&adj, dst, scratch)
                {
                    texture_ready = build_memory_texture_from_surface(dst).map(Cast::upcast);
                }
            };
            match texture_ready {
                Some(tex) => {
                    *imp.adjustment_proxy_texture.borrow_mut() = Some(tex);
                    self.queue_draw();
                    notify_transition(self, true);
                }
                // The proxy could not be allocated or uploaded: drop the pending
                // adjustment instead of leaving an invisible edit armed for save.
                None => drop_preview(self),
            }
            return;
        }

        // Commit adjustments to full-resolution active layer.
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        imp.abort_active_drawing();

        if adj.is_identity() {
            self.reset_live_adjustments();
            return;
        }
        if !imp.active_layer_editable() {
            return;
        }
        // Apply bakes the adjustment directly into `layer.surface`. Without a flatten,
        // the objects stay live and the next rebake replays the base, silently dropping
        // the adjustment the user just applied. Flatten BEFORE the tiled snapshot below
        // so that snapshot records the surface the adjustment actually ran on.
        //
        // No extra `push_undo` here: the `UndoAdjustments` entry pushed below already
        // carries its own tiled pixels, and stacking another entry would make one
        // Apply take two Ctrl+Z presses.
        imp.flatten_for_raster_edit();

        let committed = {
            let mut slot = imp.layers.borrow_mut();
            if let Some(stack) = slot.as_mut() {
                let layer_idx = stack.active_index;
                if let Some(layer) = stack.layers.get_mut(layer_idx) {
                    let tiled = TiledUndoSnapshot::capture(&mut layer.surface, Dirty::All);
                    apply_adjustments_inplace(&mut layer.surface, &adj);
                    layer.surface.flush();
                    Some((layer_idx, tiled))
                } else {
                    None
                }
            } else {
                None
            }
        };

        let Some((layer_idx, tiled)) = committed else {
            return;
        };

        imp.history.borrow_mut().push_action(
            UndoAction::UndoAdjustments {
                adjustments: Adjustments::default(),
                preset: FilterPreset::Original,
                layer_index: Some(layer_idx),
                pixels: Some(tiled),
            },
            None,
        );
        imp.adjustments.set(Adjustments::default());
        imp.filter_preset.set(FilterPreset::Original);
        imp.clear_adjustment_proxy();
        imp.invalidate_display_all();
        imp.mark_changed();
    }

    pub fn live_adjustments(&self) -> Adjustments {
        self.imp().adjustments.get()
    }

    pub fn reset_live_adjustments(&self) {
        let imp = self.imp();
        let had_pending = !imp.adjustments.get().is_identity();
        imp.adjustments.set(Adjustments::default());
        imp.filter_preset.set(FilterPreset::Original);
        imp.clear_adjustment_proxy();
        self.queue_draw();
        if had_pending {
            // Dropping a preview changes whether Save is meaningful.
            self.emit_by_name::<()>("changed", &[]);
        }
    }

    /// Re-render an armed preview after the document's pixels changed shape.
    ///
    /// `mark_changed` only bumps `surface_generation`, which invalidates the
    /// cached proxy KEY; the proxy itself is rebuilt only inside
    /// `set_live_adjustments`. After a transform or a layer-metadata edit that
    /// changes the composited result, the stale texture would keep being blitted
    /// into a new image rect (a rotated proxy stretched into an un-rotated frame,
    /// or a flip that appears to do nothing), so the screen would stop describing
    /// what Apply bakes. Re-running the preview path rebuilds the parts — the
    /// cache key now differs — and re-applies the adjustment to the NEW pixels.
    ///
    /// Deliberately does NOT clear the adjustment: the preview stays armed, which
    /// is the whole point. Clearing without rebuilding would leave an armed but
    /// invisible edit for Save to bake.
    ///
    /// Call this AFTER `mark_changed`: the generation bump must land first so the
    /// cache key differs and the parts are actually rebuilt. The preview branch of
    /// [`Self::set_live_adjustments`] never calls `mutate_layers`, so this cannot
    /// recurse.
    pub fn rebuild_live_preview(&self) {
        let adj = self.imp().adjustments.get();
        if adj.is_identity() {
            return;
        }
        self.set_live_adjustments(adj, true);
    }

    pub fn set_filter_preset(&self, preset: FilterPreset, preview_only: bool) {
        self.imp().filter_preset.set(preset);
        self.set_live_adjustments(preset.adjustments(), preview_only);
    }

    pub fn filter_preset(&self) -> FilterPreset {
        self.imp().filter_preset.get()
    }

    pub fn compute_auto_enhance(&self) -> Adjustments {
        let Some(surf) = self.snapshot_active_or_composited_surface() else {
            return Adjustments::default();
        };
        auto_enhance_adjustments(&surf)
    }

    pub fn compute_histogram(&self) -> Histogram {
        let imp = self.imp();
        if imp.adjustment_proxy_texture.borrow().is_some()
            && let Some(ref proxy_dst) = *imp.adjustment_proxy_dst.borrow()
        {
            return Histogram::from_surface(proxy_dst);
        }
        let mut slot = imp.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return Histogram::default();
        };
        if let Some(layer) = stack.composited_single_layer() {
            return Histogram::from_surface(&layer.surface);
        }
        if let Some(surf) = stack.composite_full() {
            Histogram::from_surface(&surf)
        } else {
            Histogram::default()
        }
    }

    // -------------------------------------------------------------------------
    // Layout Studio Operations (WS-7.2 / WS-7.3 / WS-7.4)
    // -------------------------------------------------------------------------

    /// Return an owned copy of the current composited canvas (or single layer surface).
    pub fn snapshot_active_or_composited_surface(&self) -> Option<cairo::ImageSurface> {
        let mut slot = self.imp().layers.borrow_mut();
        let stack = slot.as_mut()?;
        if let Some(layer) = stack.composited_single_layer_mut() {
            return clone_surface(&mut layer.surface);
        }
        stack.composite_full()
    }

    /// Pixels the user is actually looking at, for callers that re-read the canvas
    /// while a preview-only adjustment is armed.
    ///
    /// With nothing pending this is exactly [`Self::snapshot_active_or_composited_surface`].
    /// With a preview pending it returns what the export path returns, by delegating
    /// to the same [`with_export_surface`] helper that Save / Copy / PNG export go
    /// through — so there stays a single definition of "what Apply produces" instead
    /// of a second, drifting one.
    pub(crate) fn snapshot_with_pending_preview(&self) -> Option<cairo::ImageSurface> {
        let pending = self.imp().adjustments.get();
        if pending.is_identity() {
            return self.snapshot_active_or_composited_surface();
        }
        let mut slot = self.imp().layers.borrow_mut();
        let stack = slot.as_mut()?;
        with_export_surface(stack, &pending, |surf_ref| {
            surf_ref.and_then(clone_surface)
        })
    }

    /// Whether the active layer exists and accepts edits (it is not locked).
    ///
    /// The Adjust panel needs this to explain a refused Apply instead of zeroing
    /// its sliders over pixels that were never changed.
    pub fn is_active_layer_editable(&self) -> bool {
        self.imp().active_layer_editable()
    }

    pub fn resize_image(&self, target_w: i32, target_h: i32) -> anyhow::Result<()> {
        if let Some(err) = canvas_size_error(target_w, target_h) {
            anyhow::bail!("{err}");
        }
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let old_selection = *imp.selection.borrow();
        let (prev_stack, flattened_count) = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                anyhow::bail!("No image loaded on canvas");
            };
            if stack.width == target_w && stack.height == target_h {
                return Ok(());
            }
            let Some(undo_stack) = stack.clone_stack() else {
                anyhow::bail!("Failed to snapshot layer stack for undo");
            };
            let old_w = stack.width.max(1);
            let old_h = stack.height.max(1);
            let sx = target_w as f64 / old_w as f64;
            let sy = target_h as f64 / old_h as f64;

            let mut resized_layers = Vec::with_capacity(stack.layers.len());
            for layer in &stack.layers {
                let (nw, nh, nox, noy) = if layer.offset_x == 0
                    && layer.offset_y == 0
                    && layer.surface.width() == old_w
                    && layer.surface.height() == old_h
                {
                    (target_w, target_h, 0, 0)
                } else {
                    (
                        ((layer.surface.width() as f64 * sx).round() as i32)
                            .clamp(1, MAX_CANVAS_SIDE),
                        ((layer.surface.height() as f64 * sy).round() as i32)
                            .clamp(1, MAX_CANVAS_SIDE),
                        (layer.offset_x as f64 * sx).round() as i32,
                        (layer.offset_y as f64 * sy).round() as i32,
                    )
                };
                let surf = resize_image_lanczos3(&layer.surface, nw, nh)?;
                resized_layers.push((surf, nox, noy));
            }
            let flattened_count = stack.total_object_count();
            for (idx, (surf, ox, oy)) in resized_layers.into_iter().enumerate() {
                stack.layers[idx].replace_surface(surf);
                stack.layers[idx].offset_x = ox;
                stack.layers[idx].offset_y = oy;
            }
            stack.width = target_w;
            stack.height = target_h;
            (undo_stack, flattened_count)
        };
        imp.reset_transient_object_state(flattened_count);

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::StackSnapshot(prev_stack)),
            Some((old_selection, None)),
        );
        *imp.crop_state.borrow_mut() = None;
        // A resize rebases the pixels, so a pending preview's coordinates no longer
        // describe the document. Discard it together with the proxy: leaving it
        // armed would keep `has_changes()` true and let Save bake an adjustment the
        // user stopped seeing on screen.
        self.reset_live_adjustments();
        imp.display_cache
            .borrow_mut()
            .ensure_dimensions(target_w, target_h);
        imp.invalidate_display_all();

        let had_sel = imp.selection.borrow_mut().take().is_some();
        imp.clear_preserved_view();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        if had_sel {
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        self.emit_by_name::<()>("layers-changed", &[]);
        Ok(())
    }

    pub fn apply_canvas_layout(&self, config: &CanvasLayoutConfig) -> anyhow::Result<()> {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        // Frame the picture the user is looking at: with a preview armed the raw
        // stack no longer describes it, so go through the same surface the export
        // path produces instead of the unadjusted composite.
        let composited = self
            .snapshot_with_pending_preview()
            .ok_or_else(|| anyhow::anyhow!("No image loaded on canvas"))?;
        let framed = apply_canvas_layout(&composited, config)?;
        let out_w = framed.width();
        let out_h = framed.height();

        let old_selection = *imp.selection.borrow();
        // `from_surface` below builds a fresh layer with an empty object list, so any
        // live objects stop being re-editable. For THIS operation that is not a pixel
        // loss: the new canvas is built from `composited`, and eager rebaking means the
        // objects were already baked into it, so the framed pixels contain them. What is
        // lost is editability — hence the count, emitted so the UI can tell the user.
        //
        // No per-layer `flatten_objects()` call: those layer surfaces are discarded
        // wholesale by the stack replacement, so baking into them would be dead work.
        // The count is what makes the loss visible rather than silent.
        let flattened_count = {
            let slot = imp.layers.borrow();
            slot.as_ref().map_or(0, LayerStack::total_object_count)
        };
        let prev_stack = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                anyhow::bail!("No image loaded on canvas");
            };
            let Some(undo_stack) = stack.clone_stack() else {
                anyhow::bail!("Failed to snapshot layer stack for undo");
            };
            *stack = LayerStack::from_surface(framed, gettext("Background"));
            undo_stack
        };
        imp.reset_transient_object_state(flattened_count);

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::StackSnapshot(prev_stack)),
            Some((old_selection, None)),
        );
        *imp.crop_state.borrow_mut() = None;
        // Laying the image out on a new canvas rebases the pixels, so a pending
        // preview's coordinates no longer describe the document. Discard it together
        // with the proxy: leaving it armed would keep `has_changes()` true and let
        // Save bake an adjustment the user stopped seeing on screen.
        self.reset_live_adjustments();
        imp.display_cache
            .borrow_mut()
            .ensure_dimensions(out_w, out_h);
        imp.invalidate_display_all();

        let had_sel = imp.selection.borrow_mut().take().is_some();
        imp.clear_preserved_view();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        if had_sel {
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        self.emit_by_name::<()>("layers-changed", &[]);
        Ok(())
    }

    pub fn apply_collage(
        &self,
        slots: &[Option<cairo::ImageSurface>],
        config: &CollageConfig,
        out_w: i32,
        out_h: i32,
    ) -> anyhow::Result<()> {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let collage = render_collage(slots, config, out_w, out_h)?;
        let actual_w = collage.width();
        let actual_h = collage.height();

        let has_existing = imp.layers.borrow().is_some();
        if !has_existing {
            imp.clear_preserved_view();
            self.install_loaded_surface(collage);
            return Ok(());
        }

        let old_selection = *imp.selection.borrow();
        // The collage is rendered from the CALLER's `slots`, not from the existing
        // stack, so the previous document — including every live object in it — is
        // replaced rather than baked into the output. That makes this a real loss of
        // object content on ANY layer that is not one of the slots. It stays undoable
        // via `StackSnapshot` below, but the user still has to be told, so the count is
        // emitted. Counted before the replacement because afterwards there is nothing
        // left to count.
        let flattened_count = {
            let slot = imp.layers.borrow();
            slot.as_ref().map_or(0, LayerStack::total_object_count)
        };
        let prev_stack = {
            let mut slot = imp.layers.borrow_mut();
            let stack = slot
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("No image loaded on canvas"))?;
            let undo_stack = stack
                .clone_stack()
                .ok_or_else(|| anyhow::anyhow!("Failed to snapshot layer stack for undo"))?;
            *stack = LayerStack::from_surface(collage, gettext("Collage"));
            undo_stack
        };
        imp.reset_transient_object_state(flattened_count);

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::StackSnapshot(prev_stack)),
            Some((old_selection, None)),
        );
        *imp.crop_state.borrow_mut() = None;
        // A collage replaces the stack, so a pending preview's coordinates no longer
        // describe the document. Discard it together with the proxy: leaving it
        // armed would keep `has_changes()` true and let Save bake an adjustment the
        // user stopped seeing on screen.
        self.reset_live_adjustments();
        imp.display_cache
            .borrow_mut()
            .ensure_dimensions(actual_w, actual_h);
        imp.invalidate_display_all();

        let had_sel = imp.selection.borrow_mut().take().is_some();
        imp.clear_preserved_view();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        if had_sel {
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        self.emit_by_name::<()>("layers-changed", &[]);
        Ok(())
    }

    /// Whether an in-progress text box, callout, or lifted floating selection
    /// has not yet been committed to a layer.
    pub fn has_uncommitted_object_state(&self) -> bool {
        let imp = self.imp();
        imp.active_text.borrow().is_some()
            || imp.active_callout.borrow().is_some()
            || imp.floating_selection.borrow().is_some()
    }

    pub fn has_changes(&self) -> bool {
        self.imp().changed.get()
            || self.has_pending_live_adjustments()
            || self.has_uncommitted_object_state()
    }

    /// Whether a preview-only live adjustment is currently applied but not yet
    /// baked into a layer.
    ///
    /// The Adjust panel previews on every slider move and normally relies on the
    /// explicit "Apply" button. Saving or closing while a preview is pending must
    /// not silently drop it, so the save path calls
    /// [`Self::commit_pending_live_adjustments`] first.
    pub fn has_pending_live_adjustments(&self) -> bool {
        !self.imp().adjustments.get().is_identity()
    }

    /// Bake a pending preview-only adjustment into the active layer.
    ///
    /// Returns `true` when the adjustment was committed. This produces a normal
    /// undo step, so the user can still revert an adjustment that a save applied.
    ///
    /// Returns `false` when the active layer refused the edit (it is locked). The
    /// preview is left armed in that case: it is what the user is looking at, and
    /// dropping it here would leave the Adjust panel's sliders showing values the
    /// canvas had already discarded while its own error dialog suggests pressing
    /// Reset (which would then be insensitive). Callers are expected to tell the
    /// user why the edit could not be stored.
    pub fn commit_pending_live_adjustments(&self) -> bool {
        let adj = self.imp().adjustments.get();
        if adj.is_identity() {
            return false;
        }
        self.set_live_adjustments(adj, false);
        if self.imp().adjustments.get().is_identity() {
            return true;
        }
        tracing::warn!("Could not commit pending adjustments: active layer is not editable");
        false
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

    pub fn zoom_in_animated(&self) {
        let imp = self.imp();
        let target = imp.zoom_anim.get().map_or(imp.zoom.get(), |a| a.target_zoom) * 1.25;
        let w = self.width() as f64 / 2.;
        let h = self.height() as f64 / 2.;
        if let Some((z, pan)) = imp.zoom_target_at(target, w, h) {
            imp.animate_zoom_to(z, pan);
        }
    }

    pub fn zoom_out_animated(&self) {
        let imp = self.imp();
        let target = imp.zoom_anim.get().map_or(imp.zoom.get(), |a| a.target_zoom) / 1.25;
        let w = self.width() as f64 / 2.;
        let h = self.height() as f64 / 2.;
        if let Some((z, pan)) = imp.zoom_target_at(target, w, h) {
            imp.animate_zoom_to(z, pan);
        }
    }

    pub fn zoom_reset(&self) {
        self.imp().zoom_reset();
    }

    pub fn zoom_reset_animated(&self) {
        self.imp().animate_zoom_to(1.0, (0.0, 0.0));
    }

    pub fn display_zoom_percent(&self) -> Option<f64> {
        self.imp()
            .fit()
            .map(|(scale, _, _)| scale * self.imp().display_scale_factor() * 100.0)
    }

    pub fn zoom_to_selection_or_object(&self) -> bool {
        let imp = self.imp();
        let Some((z, pan)) = imp.zoom_selection_or_object_target() else {
            return false;
        };
        imp.clear_preserved_view();
        imp.zoom.set(z);
        imp.pan.set(pan);
        self.queue_draw();
        self.emit_by_name::<()>("zoom-changed", &[&z]);
        true
    }

    pub fn zoom_to_selection_or_object_animated(&self) -> bool {
        let imp = self.imp();
        let Some((z, pan)) = imp.zoom_selection_or_object_target() else {
            return false;
        };
        imp.animate_zoom_to(z, pan);
        true
    }

    /// Hand off the View-mode rendered scale and center so Edit mode opens seamlessly.
    ///
    /// Safe regardless of whether `load_surface` or `size_allocate` finishes first.
    pub fn set_initial_view_transform(
        &self,
        snapshot: crate::widgets::image::ViewTransformSnapshot,
    ) {
        if !snapshot.logical_scale.is_finite() || snapshot.logical_scale <= 0.0 {
            return;
        }
        let imp = self.imp();
        imp.pending_anchor_in_window.set(None);
        imp.pending_initial_orientation.set((0, false));
        imp.pending_initial_view.set(Some(snapshot));
        let _ = imp.apply_pending_initial_view_for_size(self.width() as f64, self.height() as f64);
    }

    /// Hand off scale, anchor, orientation, and an instant preview texture from View mode.
    ///
    /// Uses `handoff.rotation_quadrants`/`handoff.mirrored` as the preview orientation too.
    pub fn set_edit_handoff(&self, handoff: crate::widgets::image::EditHandoff) {
        let preview_orientation = (handoff.rotation_quadrants % 4, handoff.mirrored);
        self.set_edit_handoff_with_preview_orientation(handoff, preview_orientation);
    }

    /// Hand off View mode state where `handoff` carries the EXIF-relative delta orientation
    /// for `install_loaded_surface()` and `preview_orientation` carries the total View
    /// `(rotation_quadrants_cw, mirrored)` for rendering the raw `preview_texture`.
    pub fn set_edit_handoff_with_preview_orientation(
        &self,
        handoff: crate::widgets::image::EditHandoff,
        preview_orientation: (u8, bool),
    ) {
        if !handoff.view.logical_scale.is_finite() || handoff.view.logical_scale <= 0.0 {
            return;
        }
        let imp = self.imp();
        let rot_q = handoff.rotation_quadrants % 4;
        let prev_q = preview_orientation.0 % 4;
        imp.pending_initial_view.set(Some(handoff.view));
        imp.pending_anchor_in_window.set(handoff.anchor_in_window);
        imp.pending_initial_orientation
            .set((rot_q, handoff.mirrored));
        *imp.preview_handoff.borrow_mut() = handoff
            .preview_texture
            .map(|(tex, uw, uh)| (tex, uw, uh, prev_q, preview_orientation.1));
        let _ = imp.apply_pending_initial_view_for_size(self.width() as f64, self.height() as f64);
        self.queue_draw();
    }

    /// Clear any pending instant preview handoff texture and redraw if one was shown.
    pub fn clear_preview_handoff(&self) {
        if self.imp().preview_handoff.borrow_mut().take().is_some() {
            self.queue_draw();
        }
    }

    /// Export the current rendered logical scale and viewport center back to View mode.
    pub fn export_view_transform(&self) -> Option<crate::widgets::image::ViewTransformSnapshot> {
        let (scale, ox, oy) = self.imp().fit()?;
        let vw = self.width() as f64;
        let vh = self.height() as f64;
        if !scale.is_finite() || scale <= 0.0 || vw < 1.0 || vh < 1.0 {
            return None;
        }
        let cx = (vw * 0.5 - ox) / scale;
        let cy = (vh * 0.5 - oy) / scale;
        let center_img = if cx.is_finite() && cy.is_finite() {
            Some((cx, cy))
        } else {
            None
        };
        Some(crate::widgets::image::ViewTransformSnapshot {
            logical_scale: scale,
            center_img,
        })
    }

    pub fn set_zoom(&self, zoom: f64) {
        let w = self.width() as f64 / 2.;
        let h = self.height() as f64 / 2.;
        self.imp().set_zoom_at(zoom, w, h);
    }

    pub fn zoom_actual_pixels(&self) {
        self.zoom_actual_pixels_factor(1.0);
    }

    pub fn zoom_actual_pixels_factor(&self, factor: f64) {
        let imp = self.imp();
        let Some(target_zoom) = imp.actual_pixels_zoom_for_factor(factor) else {
            return;
        };
        imp.clear_preserved_view();
        self.set_zoom(target_zoom);
    }

    pub fn zoom_actual_pixels_factor_animated(&self, factor: f64) {
        let imp = self.imp();
        let Some(target_zoom) = imp.actual_pixels_zoom_for_factor(factor) else {
            return;
        };
        let w = self.width() as f64 / 2.;
        let h = self.height() as f64 / 2.;
        if let Some((z, pan)) = imp.zoom_target_at(target_zoom, w, h) {
            imp.animate_zoom_to(z, pan);
        }
    }

    pub fn undo(&self) {
        // A layer-stack undo swaps in a whole different stack (including a
        // different `active_index`), so an armed preview would keep its grade but
        // have it applied to whatever layer that index points at in the RESTORED
        // stack -- an invisible colour change written over the wrong pixels. The
        // proxy is dropped by the undo, so the user would not even see it. Refuse,
        // and leave both the document and the preview untouched.
        if self.refuses_while_preview_armed() {
            return;
        }
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let outcome = {
            let mut stack_slot = imp.layers.borrow_mut();
            if stack_slot.is_none() {
                return;
            }
            let mut adj = imp.adjustments.get();
            let mut preset = imp.filter_preset.get();
            let outcome = imp
                .history
                .borrow_mut()
                .undo_layers(&mut stack_slot, &mut adj, &mut preset);
            imp.adjustments.set(adj);
            imp.filter_preset.set(preset);
            outcome
        };

        self.apply_layer_undo_outcome(outcome);
    }

    pub fn redo(&self) {
        // Same contract as `undo`: a redo restores a whole stack, so an armed
        // preview cannot survive it and re-targeting it silently is worse than
        // refusing.
        if self.refuses_while_preview_armed() {
            return;
        }
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let outcome = {
            let mut stack_slot = imp.layers.borrow_mut();
            if stack_slot.is_none() {
                return;
            }
            let mut adj = imp.adjustments.get();
            let mut preset = imp.filter_preset.get();
            let outcome = imp
                .history
                .borrow_mut()
                .redo_layers(&mut stack_slot, &mut adj, &mut preset);
            imp.adjustments.set(adj);
            imp.filter_preset.set(preset);
            outcome
        };

        self.apply_layer_undo_outcome(outcome);
    }

    fn apply_layer_undo_outcome(&self, outcome: LayerUndoOutcome) {
        let imp = self.imp();
        match outcome {
            LayerUndoOutcome::Empty => (),
            LayerUndoOutcome::Failed => {
                imp.changed.set(true);
                self.queue_draw();
                self.emit_by_name::<()>("changed", &[]);
                self.emit_by_name::<()>("undo-redo-changed", &[]);
            }
            LayerUndoOutcome::Applied {
                dimensions_changed,
                layers_changed,
                dirty_rect,
                new_selection,
            } => {
                imp.reset_transient_object_state(0);
                if dimensions_changed {
                    if let Some((w, h)) = self.canvas_dimensions() {
                        imp.display_cache.borrow_mut().ensure_dimensions(w, h);
                    }
                    imp.invalidate_display_all();
                    *imp.crop_state.borrow_mut() = None;
                } else if let Some((x, y, w, h)) = dirty_rect {
                    imp.invalidate_display_rect(x, y, w, h);
                } else {
                    imp.invalidate_display_all();
                }
                imp.clear_adjustment_proxy();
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
                    if new_selection.is_none() && imp.selection.borrow_mut().take().is_some() {
                        selection_changed = true;
                    }
                    imp.clear_preserved_view();
                    imp.zoom.set(1.0);
                    imp.pan.set((0.0, 0.0));
                    self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
                }

                imp.changed.set(imp.history.borrow().is_changed());
                self.queue_draw();
                if selection_changed {
                    self.emit_by_name::<()>("selection-changed", &[]);
                }
                if layers_changed {
                    self.emit_by_name::<()>("layers-changed", &[]);
                }
                self.emit_by_name::<()>("changed", &[]);
                self.emit_by_name::<()>("undo-redo-changed", &[]);
            }
        }
    }

    /// Remove everything from the active layer.
    pub fn clear(&self) {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        if !imp.active_layer_editable() {
            return;
        }
        // `Clear` whited out the layer. If objects were live, the next rebake would
        // replay the base and bring the photo AND the objects back, so the clear
        // would look like it silently failed. Flatten first (dropping the base) so
        // the cleared surface is what every later read sees.
        imp.flatten_for_raster_edit();
        if !imp.push_undo_all() {
            return;
        }

        let mut slot = imp.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return;
        };
        let Some(surface) = stack.active_surface_mut() else {
            return;
        };
        if let Ok(cr) = cairo::Context::new(&*surface) {
            cr.set_operator(cairo::Operator::Clear);
            let _ = cr.paint();
        }
        surface.flush();
        drop(slot);

        imp.invalidate_display_all();
        imp.mark_changed();
    }

    /// Crop the canvas to the current selection.
    pub fn crop_to_selection(&self) -> bool {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let Some(sel) = self.selection() else {
            return false;
        };

        let (prev_stack, flattened_count) = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let Some(undo_stack) = stack.clone_stack() else {
                return false;
            };
            let count = stack.total_object_count();
            if !crop_layer_stack(stack, sel) {
                return false;
            }
            (undo_stack, count)
        };
        imp.reset_transient_object_state(flattened_count);

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::StackSnapshot(prev_stack)),
            Some((Some(sel), None)),
        );
        if let Some((w, h)) = self.canvas_dimensions() {
            imp.display_cache.borrow_mut().ensure_dimensions(w, h);
        }
        imp.invalidate_display_all();

        let had_sel = imp.selection.borrow_mut().take().is_some();
        imp.clear_preserved_view();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        if had_sel {
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        // Cropping changed the canvas dimensions: the cached proxy still describes
        // the old rect, so rebuild it rather than stretch it into the new one.
        self.rebuild_live_preview();
        self.emit_by_name::<()>("layers-changed", &[]);
        true
    }

    /// Rotate the entire canvas 90 degrees clockwise (`clockwise == true`) or
    /// counter-clockwise (`clockwise == false`).
    pub fn rotate_90(&self, clockwise: bool) -> bool {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let old_selection = *imp.selection.borrow();
        let (orig_w, orig_h, flattened_count) = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let w = stack.width as f64;
            let h = stack.height as f64;
            let count = stack.total_object_count();
            if !rotate_layer_stack_90(stack, clockwise) {
                return false;
            }
            (w, h, count)
        };
        imp.reset_transient_object_state(flattened_count);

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

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::Rotate90 {
                clockwise: !clockwise,
            }),
            Some((old_selection, new_selection)),
        );
        if let Some((w, h)) = self.canvas_dimensions() {
            imp.display_cache.borrow_mut().ensure_dimensions(w, h);
        }
        imp.invalidate_display_all();

        if new_selection != old_selection {
            *imp.selection.borrow_mut() = new_selection;
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        imp.clear_preserved_view();
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        self.emit_by_name::<()>("zoom-changed", &[&1.0f64]);
        imp.mark_changed();
        // Rotating swaps width and height: the cached proxy is the OLD orientation
        // and would be stretched into the new image rect. Rebuild it.
        self.rebuild_live_preview();
        self.emit_by_name::<()>("layers-changed", &[]);
        true
    }

    /// Mirror the canvas horizontally (left-to-right).
    pub fn flip_horizontal(&self) -> bool {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let old_selection = *imp.selection.borrow();
        let (width, flattened_count) = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let w = stack.width as f64;
            let count = stack.total_object_count();
            if !flip_layer_stack_horizontal(stack) {
                return false;
            }
            (w, count)
        };
        imp.reset_transient_object_state(flattened_count);

        let new_selection = old_selection.map(|sel| {
            let (x0, y0, x1, y1) = normalized_selection(sel);
            (width - x1, y0, width - x0, y1)
        });

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::FlipH),
            Some((old_selection, new_selection)),
        );
        if new_selection != old_selection {
            *imp.selection.borrow_mut() = new_selection;
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        imp.invalidate_display_all();
        imp.mark_changed();
        // The dimensions are unchanged, so a stale proxy would show the un-flipped
        // image and the flip would look like a no-op. Rebuild it.
        self.rebuild_live_preview();
        self.emit_by_name::<()>("layers-changed", &[]);
        true
    }

    /// Mirror the canvas vertically (top-to-bottom).
    pub fn flip_vertical(&self) -> bool {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let imp = self.imp();
        imp.abort_active_drawing();

        let old_selection = *imp.selection.borrow();
        let (height, flattened_count) = {
            let mut slot = imp.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let h = stack.height as f64;
            let count = stack.total_object_count();
            if !flip_layer_stack_vertical(stack) {
                return false;
            }
            (h, count)
        };
        imp.reset_transient_object_state(flattened_count);

        let new_selection = old_selection.map(|sel| {
            let (x0, y0, x1, y1) = normalized_selection(sel);
            (x0, height - y1, x1, height - y0)
        });

        imp.history.borrow_mut().push_action(
            UndoAction::Transform(UndoTransform::FlipV),
            Some((old_selection, new_selection)),
        );
        if new_selection != old_selection {
            *imp.selection.borrow_mut() = new_selection;
            self.emit_by_name::<()>("selection-changed", &[]);
        }
        imp.invalidate_display_all();
        imp.mark_changed();
        // The dimensions are unchanged, so a stale proxy would show the un-flipped
        // image and the flip would look like a no-op. Rebuild it.
        self.rebuild_live_preview();
        self.emit_by_name::<()>("layers-changed", &[]);
        true
    }

    /// Return a copy of the current composited pixels, its dimensions and stride.
    ///
    /// Any pending preview-only live adjustment is applied to the returned copy
    /// without mutating the canvas, so what the user sees is what gets exported.
    pub fn surface_snapshot(&self) -> Option<(Vec<u8>, i32, i32, i32)> {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let pending_adj = self.imp().adjustments.get();
        let has_pending = !pending_adj.is_identity();
        let mut slot = self.imp().layers.borrow_mut();
        let stack = slot.as_mut()?;
        if let Some(layer) = stack.composited_single_layer_mut() {
            if has_pending {
                let mut copy = clone_surface(&mut layer.surface)?;
                apply_adjustments_inplace(&mut copy, &pending_adj);
                copy.flush();
                let width = copy.width();
                let height = copy.height();
                let stride = copy.stride();
                return Some((copy.data().ok()?.to_vec(), width, height, stride));
            }
            layer.surface.flush();
            let width = layer.surface.width();
            let height = layer.surface.height();
            let stride = layer.surface.stride();
            let data = layer.surface.data().ok()?.to_vec();
            return Some((data, width, height, stride));
        }
        // >=2 layers: fold the pending preview into the ACTIVE LAYER and composite
        // afterwards, which is exactly what the commit does (it adjusts
        // `layers[active_index]` only). Adjusting the finished composite here would
        // export a document that Save never produces.
        if has_pending {
            let active_index = stack.active_index;
            let mut composited =
                stack.composite_full_with_layer_preview(active_index, &pending_adj)?;
            composited.flush();
            let width = composited.width();
            let height = composited.height();
            let stride = composited.stride();
            return Some((composited.data().ok()?.to_vec(), width, height, stride));
        }
        let mut composited = stack.composite_full()?;
        composited.flush();
        let width = composited.width();
        let height = composited.height();
        let stride = composited.stride();
        let data = composited.data().ok()?.to_vec();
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
        if !self.imp().selection_intersects_canvas(selection)
            || !self.imp().active_layer_editable()
        {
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

    pub fn has_active_object(&self) -> bool {
        self.imp().active_object.get().is_some()
    }

    pub fn clear_active_object(&self) {
        self.imp().set_active_object(None);
        self.queue_draw();
    }

    pub fn active_object_bounds_i32(&self) -> Option<(i32, i32, i32, i32)> {
        let (x0, y0, x1, y1) = self.imp().active_object_bounds()?;
        Some((
            x0.round() as i32,
            y0.round() as i32,
            (x1 - x0).round().max(1.0) as i32,
            (y1 - y0).round().max(1.0) as i32,
        ))
    }

    pub fn active_object_is_fillable(&self) -> bool {
        let imp = self.imp();
        let Some(idx) = imp.active_object.get() else {
            return false;
        };
        let slot = imp.layers.borrow();
        let Some(obj) = slot
            .as_ref()
            .and_then(|s| s.layers.get(s.active_index))
            .and_then(|l| l.objects.get(idx))
        else {
            return false;
        };
        matches!(
            obj,
            DrawObject::Shape {
                tool: DrawTool::Rectangle
                    | DrawTool::RoundedRectangle
                    | DrawTool::Ellipse
                    | DrawTool::Arrow,
                ..
            } | DrawObject::Callout { .. }
        )
    }

    pub(super) fn emit_layer_locked_blocked(&self) {
        self.emit_by_name::<()>("layer-locked-blocked", &[]);
    }

    /// Delete the selected object, or fall back to the selected PIXELS.
    ///
    /// The object wins because it is the more specific selection: if the user
    /// clicked a shape, Delete must remove that shape, not punch a hole in the photo
    /// underneath it.
    pub fn delete_selected_object(&self) -> bool {
        self.imp().delete_active_object()
    }

    /// Clone the selected object, offset by `(+16, +16)`, insert above it, and select it.
    pub fn duplicate_active_object(&self) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        if self.is_text_editing() {
            let _ = self.commit_active_text();
        }
        if self.has_active_callout() {
            let _ = self.commit_active_callout();
        }
        self.imp().duplicate_active_object()
    }

    /// Nudge the selected object by `(dx, dy)` in layer-local pixels as one undo step.
    pub fn nudge_active_object(&self, dx: f64, dy: f64) -> bool {
        if (dx == 0.0 && dy == 0.0) || !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        self.imp().with_active_object(|obj| {
            obj.translate(dx, dy);
            true
        })
    }

    /// Clone the selected object into intra-app storage and render its tight bounds
    /// onto a transparent texture for external clipboard compatibility.
    pub fn copy_active_object(&self) -> Option<gdk::Texture> {
        let imp = self.imp();
        let idx = imp.active_object.get()?;
        let (obj, layer_width) = {
            let slot = imp.layers.borrow();
            let stack = slot.as_ref()?;
            let layer = stack.layers.get(stack.active_index)?;
            let obj = layer.objects.get(idx)?.clone();
            (obj, layer.surface.width().max(1) as f64)
        };

        let (bx0, by0, bx1, by1) = obj.bounds();
        let x0 = bx0.floor();
        let y0 = by0.floor();
        let x1 = bx1.ceil();
        let y1 = by1.ceil();
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return None;
        }
        let w = (x1 - x0).ceil().max(1.0) as i32;
        let h = (y1 - y0).ceil().max(1.0) as i32;
        if canvas_size_error(w, h).is_some() {
            return None;
        }

        let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
        {
            let cr = cairo::Context::new(&surf).ok()?;
            cr.translate(-x0, -y0);
            obj.paint(&cr, layer_width);
        }
        surf.flush();
        let texture: gdk::Texture = build_memory_texture_from_surface(&mut surf)?.upcast();
        *imp.copied_object.borrow_mut() = Some(obj);
        Some(texture)
    }

    pub fn clear_copied_object(&self) {
        *self.imp().copied_object.borrow_mut() = None;
    }

    /// Paste the stored `copied_object` onto the active layer translated by `(+16, +16)`.
    pub fn paste_copied_object(&self) -> bool {
        if self.refuses_while_preview_armed() {
            return false;
        }
        let imp = self.imp();
        let Some(mut pasted) = imp.copied_object.borrow().clone() else {
            return false;
        };
        if imp.image_size().is_none() {
            return false;
        }
        if !imp.active_layer_editable() {
            self.emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }
        if self.is_text_editing() {
            let _ = self.commit_active_text();
        }
        if self.has_active_callout() {
            let _ = self.commit_active_callout();
        }
        let _ = self.commit_floating_selection();

        pasted.translate(16.0, 16.0);
        let Some((layer_index, before, new_idx, dirty)) = ({
            let mut slot = imp.layers.borrow_mut();
            slot.as_mut().and_then(|stack| {
                let layer_index = stack.active_index;
                let layer = stack.layers.get_mut(layer_index)?;
                if layer.locked || !layer.ensure_base() {
                    return None;
                }
                let layer_width = layer.surface.width() as f64;
                pasted.refresh_bounds_for_width(Some(layer_width));
                let dirty = pasted.bounds();
                let before = layer.objects.clone();
                let new_idx = layer.objects.len();
                layer.objects.push(pasted.clone());
                Some((layer_index, before, new_idx, dirty))
            })
        }) else {
            return false;
        };

        if !imp.rebake_layer_dirty(layer_index, Some(dirty)) {
            let mut slot = imp.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) {
                layer.objects = before;
                if layer.objects.is_empty() {
                    layer.base = None;
                }
                let _ = layer.rebake_rect(Some(dirty));
            }
            return false;
        }

        *imp.copied_object.borrow_mut() = Some(pasted);
        imp.set_active_object(Some(new_idx));
        imp.push_undo_objects(layer_index, before);
        true
    }

    /// Move the selected object one step towards the top of its layer.
    ///
    /// Returns `false` when nothing is selected or the object is already topmost, so
    /// a caller can tell a real move from a no-op.
    pub fn raise_active_object(&self) -> bool {
        self.imp().raise_active_object()
    }

    /// Move the selected object one step towards the bottom of its layer.
    pub fn lower_active_object(&self) -> bool {
        self.imp().lower_active_object()
    }

    /// Put the selected object on top of every other object in its layer.
    pub fn bring_active_object_to_front(&self) -> bool {
        self.imp().bring_active_object_to_front()
    }

    /// Put the selected object underneath every other object in its layer.
    pub fn send_active_object_to_back(&self) -> bool {
        self.imp().send_active_object_to_back()
    }

    /// Delete the selected pixels. Returns `false` when there is no selection,
    /// so the Delete key stays a no-op instead of wiping the whole image.
    pub fn delete_selection(&self) -> bool {
        if self.imp().delete_active_object() {
            return true;
        }
        self.commit_floating_selection();
        self.imp().abort_active_drawing();

        let Some(selection) = self.selection() else {
            return false;
        };
        if !self.imp().selection_intersects_canvas(selection) {
            return false;
        }
        if !self.imp().active_layer_editable() {
            self.emit_by_name::<()>("layer-locked-blocked", &[]);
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
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let selection = self.selection()?;
        if !self.imp().selection_intersects_canvas(selection) {
            return None;
        }
        if !self.imp().active_layer_editable() {
            self.emit_by_name::<()>("layer-locked-blocked", &[]);
            return None;
        }
        let cropped = self.cropped_png(selection)?;
        self.delete_selection();
        Some(cropped)
    }

    /// Copy the selection, or the whole image when nothing is selected.
    pub fn copy_selection(&self) -> Option<Vec<u8>> {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let selection = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        })?;

        self.cropped_png(selection)
    }

    /// Copy the selection (or whole image) directly as a `gdk::Texture`.
    pub fn cropped_texture(&self) -> Option<gdk::Texture> {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        let selection = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        })?;
        let pending = self.imp().adjustments.get();
        let mut stack_slot = self.imp().layers.borrow_mut();
        let stack = stack_slot.as_mut()?;
        let mut float_slot = self.imp().floating_selection.borrow_mut();
        let float = float_slot
            .as_mut()
            .map(|f| (&mut f.surface, f.current_pos));

        with_export_surface(stack, &pending, |surf_ref| {
            let mut cropped = render_cropped_surface(surf_ref, float, selection)?;
            build_memory_texture_from_surface(&mut cropped).map(Cast::upcast)
        })
    }

    /// Paste a `gdk::Texture` directly into the active layer without PNG round-trip.
    pub fn paste_texture(&self, texture: &gdk::Texture) -> bool {
        let tex_w = texture.width();
        let tex_h = texture.height();
        if tex_w < 1 || tex_h < 1 || canvas_size_error(tex_w, tex_h).is_some() {
            return false;
        }

        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        self.imp().abort_active_drawing();

        let Some((canvas_width, canvas_height)) = self.imp().image_size() else {
            return false;
        };
        if !self.imp().active_layer_editable() {
            self.emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }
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

        let dirty = Dirty::Rect(
            target_x as f64,
            target_y as f64,
            (target_x + width) as f64,
            (target_y + height) as f64,
        );
        // Flatten BEFORE `push_undo`: the texture is painted into `layer.surface`, so
        // live objects must be baked first or the next rebake erases the paste.
        self.imp().flatten_for_raster_edit();
        if !self.imp().push_undo(dirty) {
            return false;
        }

        let painted = {
            let mut slot = self.imp().layers.borrow_mut();
            if let Some(stack) = slot.as_mut()
                && let Some(layer) = stack.active_layer_mut()
                && let Ok(cr) = cairo::Context::new(&layer.surface)
            {
                let ox = layer.offset_x as f64;
                let oy = layer.offset_y as f64;
                cr.translate(-ox, -oy);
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
                layer.surface.flush();
                true
            } else {
                false
            }
        };

        if !painted {
            self.imp().history.borrow_mut().discard_last();
            return false;
        }

        self.imp().invalidate_display_dirty(dirty);
        self.clear_selection();
        self.imp().mark_changed();
        true
    }

    /// Paste PNG data into the selection, or at the top left corner.
    pub fn paste_png(&self, data: &[u8]) -> Result<(), glib::Error> {
        let pixbuf = gdk_pixbuf::Pixbuf::from_stream(
            &gio::MemoryInputStream::from_bytes(&glib::Bytes::from(data)),
            gio::Cancellable::NONE,
        )?;

        if pixbuf.width() < 1 || pixbuf.height() < 1 {
            return Ok(());
        }

        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        self.imp().abort_active_drawing();

        let Some((canvas_width, canvas_height)) = self.imp().image_size() else {
            return Ok(());
        };
        if !self.imp().active_layer_editable() {
            return Ok(());
        }

        let Some((target_x, target_y, scaled)) =
            prepare_paste_pixbuf(&pixbuf, canvas_width, canvas_height, self.selection())?
        else {
            return Ok(());
        };

        let width = scaled.width();
        let height = scaled.height();
        let dirty = Dirty::Rect(
            target_x as f64,
            target_y as f64,
            (target_x + width) as f64,
            (target_y + height) as f64,
        );

        // Flatten BEFORE `push_undo`, and note the interaction with the
        // `discard_last()` calls below: `discard_last` pops the MOST RECENT entry, which
        // is the pixels entry pushed on the next line — not the flatten. So a failed
        // paste leaves the flatten entry intact and undoable rather than silently
        // discarding it, and it can never leave the object list flattened with no undo
        // entry at all. Pushing the flatten AFTER `push_undo` would invert both of those.
        self.imp().flatten_for_raster_edit();
        if !self.imp().push_undo(dirty) {
            return Ok(());
        }

        {
            let mut slot = self.imp().layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                self.imp().history.borrow_mut().discard_last();
                return Ok(());
            };
            let Some(layer) = stack.active_layer_mut() else {
                self.imp().history.borrow_mut().discard_last();
                return Ok(());
            };
            let local_x = target_x - layer.offset_x;
            let local_y = target_y - layer.offset_y;
            if !paste_pixbuf_onto_surface(&mut layer.surface, &scaled, local_x, local_y) {
                self.imp().history.borrow_mut().discard_last();
                return Ok(());
            }
        }

        self.imp().invalidate_display_dirty(dirty);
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

    /// Apply a filter to the selection, or to the whole active layer when nothing is
    /// selected.
    pub fn apply_filter(&self, filter: DrawFilter) -> bool {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        if !self.imp().active_layer_editable() {
            self.emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }
        // A filter rewrites layer pixels in place, so live objects must be baked first
        // or the next rebake would replay the base and undo the filter.
        self.imp().flatten_for_raster_edit();
        let Some(selection) = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        }) else {
            return false;
        };

        self.imp().filter_region(filter, selection)
    }

    /// Invalidate any in-flight asynchronous filter so its result is discarded.
    pub fn cancel_pending_filter(&self) {
        self.imp().bump_generation();
    }

    /// Apply a filter without blocking the main thread.
    pub fn apply_filter_async<F>(&self, filter: DrawFilter, on_done: F)
    where
        F: Fn(bool) + 'static,
    {
        self.commit_active_text();
        self.commit_active_callout();
        self.commit_floating_selection();
        if !self.imp().active_layer_editable() {
            on_done(false);
            return;
        }
        // ORDERING IS THE WHOLE BUG HERE. `read_region` below copies
        // `layer.surface` into the region that the filter thread will transform. If
        // live objects have not been baked yet, that copy is missing them, and the
        // filtered result then overwrites the region — so every live object inside
        // it is silently destroyed and never appears in the output. Flattening here,
        // before the read, is what makes the read see what the user sees.
        //
        // The guard inside `write_region` is NOT a substitute: it fires after the
        // read, so it bakes the objects in only to immediately overwrite them with
        // stale pixels. It becomes a no-op for this path once the order is right.
        self.imp().flatten_for_raster_edit();
        let Some(selection) = self.selection().or_else(|| {
            let (width, height) = self.imp().image_size()?;
            Some((0., 0., width, height))
        }) else {
            on_done(false);
            return;
        };

        let Some((layer_idx, region)) = self.imp().read_region(selection, filter_margin(filter))
        else {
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
                let applied = canvas.imp().write_region(layer_idx, region);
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
        // Live objects must be baked before the fill/delete writes pixels, or the
        // next rebake replays the base and erases this edit. Flatten FIRST, then
        // `push_undo`: that order leaves the stack as [flatten, pixels], so one undo
        // peels the fill back to the baked pixels and a second restores the objects.
        // Reversing it would make the first undo rebake from a base captured before
        // the fill, silently discarding the edit.
        self.imp().flatten_for_raster_edit();

        let (x0, y0, x1, y1) = normalized_selection(selection);
        let dirty = dirty_rect(selection);
        if !self.imp().push_undo(dirty) {
            return;
        }

        let mut slot = self.imp().layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return;
        };
        let Some(layer) = stack.active_layer_mut() else {
            return;
        };
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        let Ok(cr) = cairo::Context::new(&layer.surface) else {
            return;
        };

        cr.translate(-ox, -oy);
        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        cr.clip();
        paint(&cr);
        drop(cr);
        layer.surface.flush();

        drop(slot);
        self.imp().invalidate_display_dirty(dirty);
        self.imp().mark_changed();
    }

    /// Encode `selection` as PNG data, cropping it out of the composited canvas.
    fn cropped_png(&self, selection: (f64, f64, f64, f64)) -> Option<Vec<u8>> {
        let mut stack_slot = self.imp().layers.borrow_mut();
        let stack = stack_slot.as_mut()?;
        let mut float_slot = self.imp().floating_selection.borrow_mut();
        let float = float_slot
            .as_mut()
            .map(|f| (&mut f.surface, f.current_pos));

        let pending = self.imp().adjustments.get();
        with_export_surface(stack, &pending, |surf_ref| {
            encode_cropped_png(surf_ref, float, selection)
        })
    }

    #[cfg(test)]
    pub(crate) fn test_drag_image(&self, x0: f64, y0: f64, x1: f64, y1: f64) {
        let Some((scale, ox, oy)) = self.imp().fit() else {
            return;
        };
        let wx0 = ox + x0 * scale;
        let wy0 = oy + y0 * scale;
        let wx1 = ox + x1 * scale;
        let wy1 = oy + y1 * scale;
        self.imp().handle_drag_begin(wx0, wy0);
        self.imp().handle_drag_update(wx1 - wx0, wy1 - wy0, false);
        self.imp().handle_drag_end(wx1 - wx0, wy1 - wy0, false);
    }

    #[cfg(test)]
    pub(crate) fn test_select_object_at(&self, image_x: f64, image_y: f64) -> bool {
        let Some((idx, _)) = self.imp().hit_test_active_object((image_x, image_y)) else {
            self.imp().set_active_object(None);
            return false;
        };
        self.imp().set_active_object(Some(idx));
        true
    }

    #[cfg(test)]
    pub(crate) fn test_double_click_at(&self, image_x: f64, image_y: f64) -> bool {
        let Some((scale, ox, oy)) = self.imp().fit() else {
            return false;
        };
        let wx = ox + image_x * scale;
        let wy = oy + image_y * scale;
        if self.imp().handle_hand_double_click(wx, wy) {
            return true;
        }
        self.imp().begin_text_object_edit(wx, wy)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn test_scroll_input(
        &self,
        unit: gdk::ScrollUnit,
        ctrl: bool,
        dx: f64,
        dy: f64,
    ) {
        let _ = self.imp().handle_scroll_input(unit, ctrl, dx, dy);
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn test_apply_pinch(
        &self,
        start_widget: (f64, f64),
        live_widget: (f64, f64),
        scale_delta: f64,
    ) {
        let imp = self.imp();
        if let Some((scale, ox, oy)) = imp.fit() {
            let anchor_img = ((start_widget.0 - ox) / scale, (start_widget.1 - oy) / scale);
            imp.apply_pinch_scale(imp.zoom.get(), anchor_img, live_widget, scale_delta);
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn test_minimap_rect(&self) -> Option<(f64, f64, f64, f64)> {
        self.imp()
            .minimap_layout(self.width() as f64, self.height() as f64)
            .map(|l| l.card)
    }

    #[cfg(test)]
    pub(crate) fn test_active_layer_object_count(&self) -> usize {
        self.imp()
            .layers
            .borrow()
            .as_ref()
            .and_then(|s| s.active_layer())
            .map_or(0, |l| l.objects.len())
    }

    #[cfg(test)]
    pub(crate) fn test_active_object_index(&self) -> Option<usize> {
        self.imp().active_object.get()
    }

    #[cfg(test)]
    pub(crate) fn test_active_object_bounds(&self) -> Option<(f64, f64, f64, f64)> {
        self.imp().active_object_bounds()
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn test_display_scale(&self) -> Option<f64> {
        self.imp().fit().map(|(s, _, _)| s)
    }

    #[cfg(test)]
    pub(crate) fn test_hidden_object_index(&self) -> Option<usize> {
        self.imp()
            .layers
            .borrow()
            .as_ref()
            .and_then(|s| s.active_layer())
            .and_then(|l| l.hidden_object)
    }
}

/// Run `consume` with a pixel source for the clipboard / PNG export paths that
/// already contains a pending preview-only adjustment.
///
/// A preview is never baked into a layer, but Copy/Cut and the PNG exporters must
/// not diverge from the save path ([`LpDrawCanvas::surface_snapshot`], which also
/// folds the preview in) — otherwise the clipboard would receive the unadjusted
/// pixels while the canvas and the saved file show the adjustment. When nothing is
/// pending the borrowed single-layer fast path avoids a full-surface clone.
///
/// On a multi-layer canvas the preview is folded into the ACTIVE LAYER and the
/// stack is composited afterwards, mirroring the commit
/// ([`LpDrawCanvas::set_live_adjustments`]), which adjusts
/// `layers[active_index]` only. Adjusting the finished composite instead would
/// export a different document than the one Save writes out.
fn with_export_surface<R>(
    stack: &mut LayerStack,
    pending: &Adjustments,
    consume: impl FnOnce(Option<&mut cairo::ImageSurface>) -> Option<R>,
) -> Option<R> {
    if let Some(layer) = stack.composited_single_layer_mut() {
        if pending.is_identity() {
            return consume(Some(&mut layer.surface));
        }
        let mut copy = clone_surface(&mut layer.surface)?;
        apply_adjustments_inplace(&mut copy, pending);
        copy.flush();
        return consume(Some(&mut copy));
    }
    let active_index = stack.active_index;
    let mut composited = stack.composite_full_with_layer_preview(active_index, pending)?;
    composited.flush();
    consume(Some(&mut composited))
}

impl imp::LpDrawCanvas {
    pub(super) fn invalidate_display_all(&self) {
        self.display_cache.borrow_mut().invalidate_all();
        self.minimap_revision
            .set(self.minimap_revision.get().wrapping_add(1));
    }

    pub(super) fn invalidate_display_rect(&self, x: i32, y: i32, w: i32, h: i32) {
        self.display_cache.borrow_mut().invalidate_rect(x, y, w, h);
        self.minimap_revision
            .set(self.minimap_revision.get().wrapping_add(1));
    }

    pub(in crate::widgets::draw) fn invalidate_display_dirty(&self, dirty: Dirty) {
        let Some((cw, ch)) = self.image_size() else {
            return;
        };
        let (x0, y0, x1, y1) = dirty.resolve_bounds(cw as usize, ch as usize);
        if x1 > x0 && y1 > y0 {
            self.invalidate_display_rect(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
        }
    }

    fn update_pointer_motion(&self, x: f64, y: f64) {
        let img_coords = if let Some((scale, ox, oy)) = self.fit()
            && let Some((iw, ih)) = self.image_size()
        {
            let ix = ((x - ox) / scale).floor() as i32;
            let iy = ((y - oy) / scale).floor() as i32;
            if ix >= 0 && iy >= 0 && (ix as f64) < iw && (iy as f64) < ih {
                (ix, iy)
            } else {
                (-1, -1)
            }
        } else {
            (-1, -1)
        };
        if self.last_pointer_img.get() != img_coords {
            self.last_pointer_img.set(img_coords);
            self.obj()
                .emit_by_name::<()>("pointer-moved", &[&img_coords.0, &img_coords.1]);
        }

        let is_mid_drag = self.layer_move_orig.get().is_some()
            || self.layer_resize_orig.borrow().is_some()
            || self.floating_resize_orig.borrow().is_some()
            || self.object_drag_orig.get().is_some()
            || self.object_resize_orig.borrow().is_some()
            || self.object_endpoint_orig.borrow().is_some()
            || self.minimap_dragging.get()
            || self.is_panning.get()
            || self.is_middle_panning.get();
        if !is_mid_drag
            && let Some(layout) =
                self.minimap_layout(self.obj().width() as f64, self.obj().height() as f64)
            && point_in_minimap_card((x, y), layout.card)
        {
            self.obj().set_cursor_from_name(Some("pointer"));
            return;
        }

        let tool = self.tool.get();
        if tool_supports_object_overlay(tool)
            && !self.space_pan_active.get()
            && self.layer_move_orig.get().is_none()
            && self.layer_resize_orig.borrow().is_none()
            && self.floating_resize_orig.borrow().is_none()
            && self.floating_selection.borrow().is_none()
            && self.object_drag_orig.get().is_none()
            && self.object_resize_orig.borrow().is_none()
            && self.object_endpoint_orig.borrow().is_none()
            && let Some((scale, ox, oy)) = self.fit()
        {
            let raw_ix = (x - ox) / scale;
            let raw_iy = (y - oy) / scale;
            let cursor = if self
                .hit_test_active_object_endpoint((raw_ix, raw_iy), scale)
                .is_some()
            {
                "pointer"
            } else if self.active_object_endpoints().is_none()
                && let Some(bounds) = self.active_object_bounds()
                && let Some(h) = hit_test_selection_handle(bounds, (raw_ix, raw_iy), scale)
                && h != SelectionHandle::Move
            {
                h.cursor_name()
            } else if self.active_object_contains((raw_ix, raw_iy))
                || (matches!(tool, DrawTool::Move | DrawTool::Select)
                    && self.hit_test_object_for_move((raw_ix, raw_iy)).is_some())
            {
                "grab"
            } else if tool == DrawTool::Move
                && let Some(rect) = self.active_layer_transform_box_rect()
            {
                match hit_test_selection_handle(rect, (raw_ix, raw_iy), scale) {
                    Some(h) if h != SelectionHandle::Move => h.cursor_name(),
                    Some(_) => "grab",
                    None => tool_cursor(DrawTool::Move),
                }
            } else {
                tool_cursor(tool)
            };
            self.obj().set_cursor_from_name(Some(cursor));
        }
    }

    fn clear_pointer_coords(&self) {
        if self.last_pointer_img.get() != (-1, -1) {
            self.last_pointer_img.set((-1, -1));
            self.obj().emit_by_name::<()>("pointer-moved", &[&-1i32, &-1i32]);
        }
    }

    fn active_layer_transform_box_rect(&self) -> Option<(f64, f64, f64, f64)> {
        if self.tool.get() != DrawTool::Move
            || self.selection.borrow().is_some()
            || !self.show_transform_controls.get()
            || self.floating_selection.borrow().is_some()
            || self.active_object.get().is_some()
        {
            return None;
        }
        let slot = self.layers.borrow();
        let stack = slot.as_ref()?;
        let active = stack.active_layer()?;
        if !active.visible || active.locked {
            return None;
        }
        let lw = active.surface.width();
        let lh = active.surface.height();
        let show = self.layer_move_orig.get().is_some()
            || self.layer_resize_orig.borrow().is_some()
            || stack.layers.len() > 1
            || active.offset_x != 0
            || active.offset_y != 0
            || lw != stack.width
            || lh != stack.height;
        if !show {
            return None;
        }
        Some((
            active.offset_x as f64,
            active.offset_y as f64,
            (active.offset_x + lw) as f64,
            (active.offset_y + lh) as f64,
        ))
    }

    pub(super) fn bump_generation(&self) {
        self.surface_generation
            .set(self.surface_generation.get().wrapping_add(1));
    }

    pub(super) fn clear_adjustment_proxy(&self) {
        *self.adjustment_proxy_parts.borrow_mut() = None;
        *self.adjustment_proxy_active_scratch.borrow_mut() = None;
        *self.adjustment_proxy_dst.borrow_mut() = None;
        *self.adjustment_proxy_texture.borrow_mut() = None;
        self.adjustment_proxy_key.set(None);
    }

    pub(super) fn ensure_crop_state(&self) {
        if self.crop_state.borrow().is_some() {
            return;
        }
        let Some((w, h)) = self.obj().canvas_dimensions() else {
            return;
        };
        let mut st = InteractiveCropState::new(w, h);
        st.aspect = self.crop_aspect.get();
        st.straighten_deg = self.crop_straighten_deg.get();
        st.auto_inscribe = self.crop_auto_inscribe.get();
        if st.auto_inscribe && st.straighten_deg.abs() > 1e-6 {
            let (ix, iy, iw, ih) = inscribed_straighten_rect(w, h, st.straighten_deg);
            st.rect = (ix as f64, iy as f64, iw as f64, ih as f64);
        }
        st.clamp_to_aspect(w, h);
        *self.crop_state.borrow_mut() = Some(st);
    }

    fn active_layer_editable(&self) -> bool {
        self.layers
            .borrow()
            .as_ref()
            .is_some_and(LayerStack::is_active_editable)
    }

    /// Non-capturing counterpart to [`Self::push_undo`]: reproduces the same three
    /// guards (stack present, active layer present, not locked) so a caller can tell
    /// whether an edit will be possible BEFORE doing it.
    ///
    /// Object commits need this because their undo entry must be pushed AFTER the
    /// bake succeeds, so `push_undo`'s success can no longer be the flow-control
    /// signal.
    fn can_edit_active_layer(&self) -> bool {
        let slot = self.layers.borrow();
        let Some(stack) = slot.as_ref() else {
            return false;
        };
        let Some(layer) = stack.layers.get(stack.active_index) else {
            return false;
        };
        !layer.locked
    }

    /// The marquee selection in LAYER-LOCAL coordinates, for clipping a NEWLY
    /// COMMITTED object.
    ///
    /// Called only at commit time; the result is stored on the object itself and
    /// never re-read. Rebakes go through the object's own `clip`, so a later marquee
    /// change or an undo cannot re-clip content that was already committed.
    fn local_selection_clip(&self, layer_index: usize) -> Option<(f64, f64, f64, f64)> {
        let sel = (*self.selection.borrow())?;
        let slot = self.layers.borrow();
        let layer = slot.as_ref()?.layers.get(layer_index)?;
        let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        Some((sx0 - ox, sy0 - oy, sx1 - ox, sy1 - oy))
    }

    /// Does `layer_index`'s object list still hold a [`DrawObject::Text`] at `obj_index`,
    /// on a layer that can be edited?
    ///
    /// Used to validate a pending `editing_text_object` index before a commit replaces
    /// it. The index is captured on double-click and consumed on commit, and in between
    /// the object can be deleted, the list reordered, or the layer locked. A stale index
    /// must degrade to "append a new object", never to a panic or to silently
    /// overwriting whatever object happened to slide into that slot.
    fn layer_object_is_text(&self, obj_index: usize, layer_index: usize) -> bool {
        let slot = self.layers.borrow();
        let Some(layer) = slot.as_ref().and_then(|s| s.layers.get(layer_index)) else {
            return false;
        };
        if layer.locked {
            return false;
        }
        matches!(
            layer.objects.get(obj_index),
            Some(DrawObject::Text { .. })
        )
    }

    fn layer_object_is_callout(&self, obj_index: usize, layer_index: usize) -> bool {
        let slot = self.layers.borrow();
        let Some(layer) = slot.as_ref().and_then(|s| s.layers.get(layer_index)) else {
            return false;
        };
        if layer.locked {
            return false;
        }
        matches!(
            layer.objects.get(obj_index),
            Some(DrawObject::Callout { .. })
        )
    }

    /// Update `active_object` and emit `"selection-changed"` when the selection changes.
    ///
    /// Callers MUST NOT hold any `RefCell` borrow on `self.layers` here because signal
    /// handlers read layer/selection state from the canvas.
    fn set_active_object(&self, next: Option<usize>) {
        if self.active_object.replace(next) != next {
            self.obj().emit_by_name::<()>("selection-changed", &[]);
        }
    }

    /// Capture the post-edit object list and base on `layer_index`, push one
    /// `UndoAction::UndoObjects` entry, and mark the canvas changed.
    fn push_undo_objects(&self, layer_index: usize, before: Vec<DrawObject>) {
        let (after, base_after) = {
            let slot = self.layers.borrow();
            slot.as_ref()
                .and_then(|s| s.layers.get(layer_index))
                .map(|l| (l.objects.clone(), l.base.clone()))
                .unwrap_or_default()
        };
        self.history.borrow_mut().push_action(
            UndoAction::UndoObjects {
                layer_index,
                before,
                after,
                base_change: BaseChange(base_after),
            },
            None,
        );
        self.mark_changed();
    }

    /// Rebake layer `index` from its object list.
    ///
    /// Takes NO clip: each object carries the marquee that was active when it was
    /// committed. Reading the live selection here is exactly the bug this replaced —
    /// an object committed under marquee A got silently re-clipped to whatever
    /// marquee was active later, and the undo path (which rebakes with no clip at
    /// all) repainted unclipped, permanently rewriting pixels.
    fn rebake_layer(&self, index: usize) -> bool {
        let mut slot = self.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return false;
        };
        let Some(layer) = stack.layers.get_mut(index) else {
            return false;
        };
        layer.rebake()
    }

    /// Rebake layer `index` within `dirty` (or full layer if `None`) and invalidate
    /// the affected canvas-space tiles in `display_cache`.
    fn rebake_layer_dirty(&self, index: usize, dirty: Option<Rect>) -> bool {
        let rebake_info = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let cw = stack.width;
            let ch = stack.height;
            let Some(layer) = stack.layers.get_mut(index) else {
                return false;
            };
            if !layer.rebake_rect(dirty) {
                return false;
            }
            (layer.offset_x, layer.offset_y, cw, ch)
        };
        let (ox, oy, cw, ch) = rebake_info;
        if let Some((x0, y0, x1, y1)) = dirty {
            if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                self.invalidate_display_all();
            } else {
                let nx0 = x0.min(x1);
                let ny0 = y0.min(y1);
                let nx1 = x0.max(x1);
                let ny1 = y0.max(y1);
                let cx0 = ((nx0 - 2.0).floor() as i32).saturating_add(ox).clamp(0, cw);
                let cy0 = ((ny0 - 2.0).floor() as i32).saturating_add(oy).clamp(0, ch);
                let cx1 = ((nx1 + 2.0).ceil() as i32).saturating_add(ox).clamp(0, cw);
                let cy1 = ((ny1 + 2.0).ceil() as i32).saturating_add(oy).clamp(0, ch);
                if cx1 > cx0 && cy1 > cy0 {
                    self.invalidate_display_rect(cx0, cy0, cx1 - cx0, cy1 - cy0);
                }
            }
        } else {
            self.invalidate_display_all();
        }
        true
    }

    /// Clear transient object interaction/edit state after a flatten, transform, or
    /// undo/redo step, and emit `objects-flattened` when `flattened_count > 0`.
    fn reset_transient_object_state(&self, flattened_count: usize) {
        let had_active = self.active_object.replace(None).is_some();
        self.object_drag_orig.set(None);
        *self.object_resize_orig.borrow_mut() = None;
        *self.object_endpoint_orig.borrow_mut() = None;
        self.editing_text_object.set(None);
        self.editing_callout_object.set(None);
        self.clear_hidden_objects();
        if had_active {
            self.obj().emit_by_name::<()>("selection-changed", &[]);
        }
        if flattened_count > 0 {
            self.obj()
                .emit_by_name::<()>("objects-flattened", &[&(flattened_count as u32)]);
        }
    }

    /// Set or clear the layer's transient `hidden_object` and rebake if it changed.
    ///
    /// The suppression itself lives on `Layer` because `Layer::rebake` is what paints,
    /// but the DECISION is the canvas's: only a live text re-edit should hide an
    /// object. Keeping the two together here means every caller gets the rebake right,
    /// which matters because forgetting it leaves the display a frame behind — or, in
    /// the commit path, suppresses the text the user just finished typing.
    ///
    /// No-ops when nothing changes, so it is safe to call unconditionally.
    ///
    /// The borrow is scoped so the rebake below never runs inside it: `rebake_layer_dirty`
    /// takes `borrow_mut()` itself, and nesting the two would panic.
    fn set_hidden_object(&self, index: usize, hidden: Option<usize>) {
        let changed = {
            let mut slot = self.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(index)) else {
                return;
            };
            if layer.hidden_object == hidden {
                None
            } else {
                let prev = layer.hidden_object;
                layer.hidden_object = hidden;
                let dirty = match (
                    prev.and_then(|i| layer.objects.get(i)).map(DrawObject::bounds),
                    hidden.and_then(|i| layer.objects.get(i)).map(DrawObject::bounds),
                ) {
                    (Some(a), Some(b)) => Some(union_rect(a, b)),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                };
                Some(dirty)
            }
        };
        if let Some(dirty) = changed {
            // A failed bake is not worth propagating: the only consequence is a stale
            // paint for one frame, and the next rebake corrects it.
            let _ = self.rebake_layer_dirty(index, dirty);
            self.obj().queue_draw();
        }
    }

    /// Drop any `hidden_object` suppression on EVERY layer, then rebake the ones that
    /// had one.
    ///
    /// Used by the paths that must never leave an object suppressed: commit, cancel,
    /// and a tool change. A stale suppression lasts forever otherwise, which is a much
    /// worse failure than a temporarily bold glyph — the content would be invisible
    /// with no way to bring it back.
    fn clear_hidden_objects(&self) {
        let changed: Vec<(usize, Option<Rect>)> = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return;
            };
            let mut changed = Vec::new();
            for (idx, layer) in stack.layers.iter_mut().enumerate() {
                if let Some(prev) = layer.hidden_object.take() {
                    let dirty = layer.objects.get(prev).map(DrawObject::bounds);
                    changed.push((idx, dirty));
                }
            }
            changed
        };
        let empty = changed.is_empty();
        for (index, dirty) in changed {
            let _ = self.rebake_layer_dirty(index, dirty);
        }
        if !empty {
            self.obj().queue_draw();
        }
    }

    /// Bake live objects into pixels so a raster tool or a transform can run
    /// unchanged, returning how many were flattened.
    ///
    /// This is the safety net for everything that cannot be expressed on top of an
    /// object list: freehand strokes, fills, redaction, and the geometric
    /// transforms. Flattening keeps those code paths exactly as they were.
    ///
    /// The base is DROPPED, along with the object list. That matters: `ensure_base`
    /// early-returns while a base exists, so keeping the pre-edit base around would
    /// make the next object add capture nothing and the next rebake replay stale
    /// pixels — erasing whatever raster edit this flatten was protecting. Callers
    /// that need to undo this must save the `Rc` first; see `flatten_for_raster_edit`.
    fn flatten_active_objects(&self) -> usize {
        let (count, had_active) = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return 0;
            };
            let Some(layer) = stack.active_layer_mut() else {
                return 0;
            };
            let count = layer.flatten_objects();
            let had_active = if count > 0 {
                self.object_drag_orig.set(None);
                *self.object_resize_orig.borrow_mut() = None;
                *self.object_endpoint_orig.borrow_mut() = None;
                self.editing_text_object.set(None);
                self.editing_callout_object.set(None);
                self.active_object.replace(None).is_some()
            } else {
                false
            };
            (count, had_active)
        };
        if had_active {
            self.obj().emit_by_name::<()>("selection-changed", &[]);
        }
        count
    }

    /// Flatten-first guard for a raster edit, as ONE undo step.
    ///
    /// Returns `true` when a flatten happened, so the caller knows the edit is now
    /// running against flattened pixels and that `Ctrl+Z` will restore the objects.
    #[allow(clippy::type_complexity)]
    fn flatten_for_raster_edit(&self) -> bool {
        let (index, before, base_before) = {
            // MUTABLE, because `ensure_base` below needs it. `ensure_base` takes
            // `&mut self` on the layer, so a shared `borrow()` here would panic — the
            // same B1-class crash — which is why the capture moved into this block
            // rather than staying in the read phase.
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let Some(layer) = stack.layers.get_mut(stack.active_index) else {
                return false;
            };
            if layer.objects.is_empty() {
                return false;
            }
            // Make the captured base non-`None` BY CONSTRUCTION.
            //
            // Undoing this entry restores a NON-EMPTY object list, so if the entry
            // carried `Base(None)` it would put the layer into the one state `rebake`
            // cannot represent — objects with no base to rebuild from — and the
            // restored objects would have nothing to paint onto.
            //
            // `ensure_base` is cheap re-entry: it returns immediately when a base
            // already exists, and only captures when the pixels are still the ones the
            // objects were baked against (it early-returns while a base is live, so it
            // can never capture post-edit pixels).
            //
            // Refusing the flatten when it fails is deliberate: proceeding without a
            // base would destroy the objects with no undo entry capable of restoring
            // them, which is a worse outcome than declining the raster edit.
            if !layer.ensure_base() {
                return false;
            }
            // The exact `Rc` that was live, so undo restores the pre-flatten pixels
            // rather than re-capturing whatever the raster edit left behind.
            (stack.active_index, layer.objects.clone(), layer.base.clone())
        };

        let count = self.flatten_active_objects();
        if count == 0 {
            return false;
        }

        // ONE entry for the whole flatten, carrying BOTH the object list and the base
        // it was baked against, so undo can put the re-editable state back.
        //
        // `base_before` is `Some` by the `ensure_base` above, so the entry can never
        // carry a `None` base alongside a non-empty restored list.
        debug_assert!(
            base_before.is_some(),
            "a flatten entry must capture a base, or undoing it restores objects with \
             nothing to bake them onto"
        );
        let base_change = BaseChange(base_before);
        self.history.borrow_mut().push_action(
            UndoAction::UndoObjects {
                layer_index: index,
                before,
                after: Vec::new(),
                base_change,
            },
            None,
        );

        self.obj()
            .emit_by_name::<()>("objects-flattened", &[&(count as u32)]);
        self.obj().queue_draw();
        true
    }

    /// Hit-test the ACTIVE layer's objects, topmost-first, at a canvas point.
    ///
    /// The click is translated into layer-local space exactly the way
    /// `hit_test_layer` does it, because object geometry is layer-local. Only the
    /// active layer is searched: an object on another layer is not part of what the
    /// user is editing, and selecting it would move content they are not looking at.
    ///
    /// `slack` converts a few screen pixels into image units so a hairline shape
    /// stays clickable when zoomed out.
    /// Open the [`DrawObject::Text`] under a double-click for EDITING, replacing it on
    /// commit instead of appending a second object.
    ///
    /// Returns `true` when an editor was opened, so the caller can skip the ordinary
    /// click handling — otherwise the same press would also re-pick or clear the
    /// selection and the edit would be lost immediately.
    ///
    /// The object stays in `objects` while it is being edited (that is what keeps its
    /// index stable), and `draw_overlays` skips it so it is not painted twice: once by
    /// the rebake and once by the live editor.
    fn begin_text_object_edit(&self, x: f64, y: f64) -> bool {
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let Some((image_x, image_y)) = self.widget_to_image(x, y) else {
            return false;
        };
        let Some((idx, _local)) = self.hit_test_active_object((image_x, image_y)) else {
            return false;
        };

        enum ReeditTarget {
            Text(TextBoxState),
            Callout(CalloutState),
        }

        // Read the object's state with NO borrow held for the writes below: the
        // `text_box_style` / `active_text` / `active_callout` cells are separate, but
        // `local_selection_clip` and `image_size` both take `self.layers`, so nothing
        // else may be borrowed here.
        let (target, layer_index, ox, oy) = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                return false;
            };
            let target = match layer.objects.get(idx) {
                Some(DrawObject::Text { state, .. }) => ReeditTarget::Text(state.clone()),
                Some(DrawObject::Callout { state, .. }) => {
                    ReeditTarget::Callout(state.to_active_callout())
                }
                _ => return false,
            };
            (
                target,
                stack.active_index,
                layer.offset_x as f64,
                layer.offset_y as f64,
            )
        };

        // Committing an in-progress edit first would stack two undo entries for one
        // user gesture, and committing a NEW (empty) active text would append an object
        // the user never asked for. Cancel instead: an empty draft has nothing to keep.
        self.obj().cancel_active_text();
        self.obj().cancel_active_callout();

        match target {
            ReeditTarget::Text(state) => {
                // Object geometry is layer-local; the editor works in canvas coordinates.
                let mut at = state.to_active_text();
                at.x += ox;
                at.y += oy;

                *self.active_text.borrow_mut() = Some(at);
                *self.text_box_style.borrow_mut() = TextBoxStyle {
                    align: state.align,
                    outline_color: state.outline_color,
                    outline_width: state.outline_width,
                    pill_bg_color: state.pill_bg_color,
                    pill_radius: state.pill_radius,
                    underline: state.underline,
                    strikethrough: state.strikethrough,
                    drop_shadow: state.drop_shadow,
                };
                self.active_text_box_width.set(state.box_width);
                self.editing_text_object.set(Some(idx));
                self.set_hidden_object(layer_index, Some(idx));
                self.set_active_object(Some(idx));
                self.text_version.set(self.text_version.get().wrapping_add(1));
                self.cached_text_layout.borrow_mut().take();
                self.cached_rich_text_layout.borrow_mut().take();
                self.obj().set_cursor_from_name(Some("text"));
                self.obj().queue_draw();
                self.obj().emit_by_name::<()>("changed", &[]);
                true
            }
            ReeditTarget::Callout(mut callout) => {
                callout.bubble_rect = (
                    callout.bubble_rect.0 + ox,
                    callout.bubble_rect.1 + oy,
                    callout.bubble_rect.2 + ox,
                    callout.bubble_rect.3 + oy,
                );
                callout.tail_tip = (callout.tail_tip.0 + ox, callout.tail_tip.1 + oy);
                *self.active_callout.borrow_mut() = Some(callout);
                *self.callout_drag_orig.borrow_mut() = None;
                self.callout_creating_start.set(None);
                self.editing_callout_object.set(Some((layer_index, idx)));
                self.set_hidden_object(layer_index, Some(idx));
                self.set_active_object(Some(idx));
                self.obj().queue_draw();
                self.obj().emit_by_name::<()>("changed", &[]);
                true
            }
        }
    }

    fn hit_test_active_object(&self, image_pt: (f64, f64)) -> Option<(usize, (f64, f64))> {
        let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
        let slack = (6.0 / scale.max(1e-3)).clamp(4.0, 24.0);
        let slot = self.layers.borrow();
        let stack = slot.as_ref()?;
        let layer = stack.layers.get(stack.active_index)?;
        if layer.locked || !layer.visible {
            return None;
        }
        let local = (
            image_pt.0 - layer.offset_x as f64,
            image_pt.1 - layer.offset_y as f64,
        );
        let idx = hit_test_topmost(&layer.objects, local, slack)?;
        Some((idx, local))
    }

    /// Hit-test objects for the Move tool. When `auto_select_layer` is enabled,
    /// scans visible unlocked layers in topmost-first visual order so an object on
    /// an upper layer is never shadowed by a lower active layer; otherwise tests
    /// only the active layer.
    fn hit_test_object_for_move(&self, canvas_p: (f64, f64)) -> Option<(usize, usize)> {
        let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
        let slack = (6.0 / scale.max(1e-3)).clamp(4.0, 24.0);
        let slot = self.layers.borrow();
        let stack = slot.as_ref()?;
        if self.auto_select_layer.get() {
            for (layer_idx, layer) in stack.layers.iter().enumerate().rev() {
                if !layer.visible || layer.locked {
                    continue;
                }
                let local = (
                    canvas_p.0 - layer.offset_x as f64,
                    canvas_p.1 - layer.offset_y as f64,
                );
                if let Some(obj_idx) = hit_test_topmost(&layer.objects, local, slack) {
                    return Some((layer_idx, obj_idx));
                }
            }
            return None;
        }
        let active_idx = stack.active_index;
        let layer = stack.layers.get(active_idx)?;
        if !layer.visible || layer.locked {
            return None;
        }
        let local = (
            canvas_p.0 - layer.offset_x as f64,
            canvas_p.1 - layer.offset_y as f64,
        );
        let obj_idx = hit_test_topmost(&layer.objects, local, slack)?;
        Some((active_idx, obj_idx))
    }

    fn active_object_contains(&self, canvas_pt: (f64, f64)) -> bool {
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
        let slack = (6.0 / scale.max(1e-3)).clamp(4.0, 24.0);
        let slot = self.layers.borrow();
        let Some(layer) = slot
            .as_ref()
            .and_then(|s| s.layers.get(s.active_index))
        else {
            return false;
        };
        if layer.locked || !layer.visible {
            return false;
        }
        let local = (
            canvas_pt.0 - layer.offset_x as f64,
            canvas_pt.1 - layer.offset_y as f64,
        );
        layer
            .objects
            .get(idx)
            .is_some_and(|obj| obj.hit_test(local, slack))
    }

    fn active_object_endpoints(&self) -> Option<((f64, f64), (f64, f64))> {
        let idx = self.active_object.get()?;
        let slot = self.layers.borrow();
        let stack = slot.as_ref()?;
        let layer = stack.layers.get(stack.active_index)?;
        if !layer.visible || layer.locked {
            return None;
        }
        let obj = layer.objects.get(idx)?;
        let (s, e) = obj.line_endpoints()?;
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        Some(((s.0 + ox, s.1 + oy), (e.0 + ox, e.1 + oy)))
    }

    fn active_object_is_arrow(&self) -> bool {
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        let slot = self.layers.borrow();
        slot.as_ref()
            .and_then(|s| s.layers.get(s.active_index))
            .and_then(|l| l.objects.get(idx))
            .is_some_and(|o| matches!(o, DrawObject::Shape { tool: DrawTool::Arrow, .. }))
    }

    fn hit_test_active_object_endpoint(
        &self,
        p: (f64, f64),
        scale: f64,
    ) -> Option<ObjectEndpointHandle> {
        let (start, end) = self.active_object_endpoints()?;
        let radius = 10.0 / scale.max(1e-3);
        if (p.0 - end.0).hypot(p.1 - end.1) <= radius {
            Some(ObjectEndpointHandle::End)
        } else if (p.0 - start.0).hypot(p.1 - start.1) <= radius {
            Some(ObjectEndpointHandle::Start)
        } else {
            None
        }
    }

    fn try_begin_active_object_endpoint(&self, image_x: f64, image_y: f64, scale: f64) -> bool {
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        let Some(which) = self.hit_test_active_object_endpoint((image_x, image_y), scale) else {
            return false;
        };
        let original = {
            let slot = self.layers.borrow();
            slot.as_ref()
                .and_then(|s| s.layers.get(s.active_index))
                .and_then(|l| l.objects.get(idx))
                .cloned()
        };
        if let Some(original) = original {
            *self.object_endpoint_orig.borrow_mut() =
                Some((idx, original, which, (image_x, image_y)));
            self.obj().set_cursor_from_name(Some("grabbing"));
            return true;
        }
        false
    }

    fn try_begin_active_object_resize(&self, image_x: f64, image_y: f64, scale: f64) -> bool {
        if !self.active_layer_editable() || self.active_object_endpoints().is_some() {
            return false;
        }
        if let Some(bounds) = self.active_object_bounds()
            && let Some(idx) = self.active_object.get()
            && let Some(handle) = hit_test_selection_handle(bounds, (image_x, image_y), scale)
            && handle != SelectionHandle::Move
        {
            let original = {
                let slot = self.layers.borrow();
                slot.as_ref()
                    .and_then(|s| s.layers.get(s.active_index))
                    .and_then(|l| l.objects.get(idx))
                    .cloned()
            };
            if let Some(original) = original {
                *self.object_resize_orig.borrow_mut() =
                    Some((idx, original, handle, (image_x, image_y)));
                self.obj().set_cursor_from_name(Some(handle.cursor_name()));
                return true;
            }
        }
        false
    }

    fn try_begin_active_object_interaction(&self, image_x: f64, image_y: f64) -> bool {
        if self.active_object.get().is_none() || !self.active_layer_editable() {
            return false;
        }
        let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
        if self.try_begin_active_object_endpoint(image_x, image_y, scale)
            || self.try_begin_active_object_resize(image_x, image_y, scale)
        {
            return true;
        }
        if let Some(idx) = self.active_object.get()
            && self.active_object_contains((image_x, image_y))
        {
            self.object_drag_orig.set(Some((idx, (0.0, 0.0))));
            self.obj().set_cursor_from_name(Some("grabbing"));
            self.obj().queue_draw();
            return true;
        }
        self.set_active_object(None);
        false
    }

    fn set_active_object_endpoint(
        &self,
        idx: usize,
        original: &DrawObject,
        which: ObjectEndpointHandle,
        canvas_pos: (f64, f64),
        shift: bool,
    ) -> bool {
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let (layer_index, dirty) = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let layer_index = stack.active_index;
            let Some(layer) = stack.layers.get_mut(layer_index) else {
                return false;
            };
            if layer.locked {
                return false;
            }
            let Some(current) = layer.objects.get_mut(idx) else {
                return false;
            };
            let mut target = (
                canvas_pos.0 - layer.offset_x as f64,
                canvas_pos.1 - layer.offset_y as f64,
            );
            if shift
                && let Some((orig_start, orig_end)) = original.line_endpoints()
            {
                let anchor = match which {
                    ObjectEndpointHandle::Start => orig_end,
                    ObjectEndpointHandle::End => orig_start,
                };
                target = DrawObject::snap_endpoint_angle(anchor, target);
            }
            let mut updated = original.clone();
            if !updated.set_line_endpoint(which, target) {
                return false;
            }
            let dirty = union_rect(current.bounds(), updated.bounds());
            *current = updated;
            (layer_index, dirty)
        };
        self.rebake_layer_dirty(layer_index, Some(dirty))
    }

    /// The selected object's bounds in CANVAS coordinates, for the affordance.
    fn active_object_bounds(&self) -> Option<(f64, f64, f64, f64)> {
        let idx = self.active_object.get()?;
        let slot = self.layers.borrow();
        let stack = slot.as_ref()?;
        let layer = stack.layers.get(stack.active_index)?;
        let obj = layer.objects.get(idx)?;
        let (x0, y0, x1, y1) = obj.bounds();
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        Some((x0 + ox, y0 + oy, x1 + ox, y1 + oy))
    }

    /// Apply `mutate` to the selected object, rebake, and record ONE undo entry.
    ///
    /// Every restyle path funnels through here so the "bake first, then push" rule
    /// lives in one place. Returns `true` when something actually changed.
    fn with_active_object<F>(&self, mutate: F) -> bool
    where
        F: FnOnce(&mut DrawObject) -> bool,
    {
        // An object mutation IS structural for preview purposes: the armed proxy was
        // built from the pixels that include this object, so restyling it would make
        // the screen stop describing what Apply is about to bake.
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        let (layer_index, before) = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                return false;
            };
            if layer.locked || idx >= layer.objects.len() {
                return false;
            }
            (stack.active_index, layer.objects.clone())
        };

        let dirty = {
            let mut slot = self.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) else {
                return false;
            };
            let layer_width = layer.surface.width() as f64;
            let Some(obj) = layer.objects.get_mut(idx) else {
                return false;
            };
            let old_bounds = obj.bounds();
            if !mutate(obj) {
                return false;
            }
            obj.refresh_bounds_for_width(Some(layer_width));
            let new_bounds = obj.bounds();
            union_rect(old_bounds, new_bounds)
        };

        // Undo is pushed only now: if the bake fails, an entry claiming an edit that
        // never reached the surface would desynchronise the two.
        if !self.rebake_layer_dirty(layer_index, Some(dirty)) {
            let mut slot = self.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) {
                layer.objects = before;
                let _ = layer.rebake_rect(Some(dirty));
            }
            return false;
        }

        self.push_undo_objects(layer_index, before);
        true
    }

    /// Remove the selected object from the active layer, as ONE undo step.
    ///
    /// Returns `false` when nothing is selected, which is what lets `delete_selection`
    /// fall through to the old pixel-delete behaviour.
    fn delete_active_object(&self) -> bool {
        // Structural for the same reason as `with_active_object`: removing an object
        // changes the pixels an armed preview was built from.
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        // Captured BEFORE the mutation so the failure rollback can put the edit session
        // back exactly as it was: re-arming these unconditionally would open a phantom
        // text-editing session on a layer the user was not editing.
        let (layer_index, before, locked, was_hidden) = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                return false;
            };
            if idx >= layer.objects.len() {
                return false;
            }
            (
                stack.active_index,
                layer.objects.clone(),
                layer.locked,
                layer.hidden_object,
            )
        };
        if locked {
            self.obj().emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }
        let was_editing = self.editing_text_object.get() == Some(idx);
        let was_editing_callout = self.editing_callout_object.get() == Some((layer_index, idx));

        let old_bounds = {
            let mut slot = self.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) else {
                return false;
            };
            let removed = layer.objects.remove(idx);
            layer.hidden_object = None;
            removed.bounds()
        };
        let prev_active = self.active_object.replace(None);
        if was_editing {
            self.editing_text_object.set(None);
        }
        if was_editing_callout {
            self.editing_callout_object.set(None);
        }

        if !self.rebake_layer_dirty(layer_index, Some(old_bounds)) {
            let mut slot = self.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) {
                layer.objects = before;
                layer.hidden_object = was_hidden;
                let _ = layer.rebake_rect(Some(old_bounds));
            }
            self.active_object.set(prev_active);
            if was_editing {
                self.editing_text_object.set(Some(idx));
            }
            if was_editing_callout {
                self.editing_callout_object.set(Some((layer_index, idx)));
            }
            return false;
        }

        self.push_undo_objects(layer_index, before);
        if prev_active.is_some() {
            self.obj().emit_by_name::<()>("selection-changed", &[]);
        }
        true
    }

    fn duplicate_active_object(&self) -> bool {
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        let (layer_index, before, locked) = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                return false;
            };
            if idx >= layer.objects.len() {
                return false;
            }
            (stack.active_index, layer.objects.clone(), layer.locked)
        };
        if locked {
            self.obj().emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }

        let Some((insert_idx, dirty)) = ({
            let mut slot = self.layers.borrow_mut();
            slot.as_mut().and_then(|stack| {
                let layer = stack.layers.get_mut(layer_index)?;
                if !layer.ensure_base() {
                    return None;
                }
                let layer_width = layer.surface.width() as f64;
                let mut dup = layer.objects.get(idx)?.clone();
                dup.translate(16.0, 16.0);
                dup.refresh_bounds_for_width(Some(layer_width));
                let dirty = dup.bounds();
                let insert_idx = idx + 1;
                layer.objects.insert(insert_idx, dup);
                Some((insert_idx, dirty))
            })
        }) else {
            return false;
        };

        if !self.rebake_layer_dirty(layer_index, Some(dirty)) {
            let mut slot = self.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) {
                layer.objects = before;
                if layer.objects.is_empty() {
                    layer.base = None;
                }
                let _ = layer.rebake_rect(Some(dirty));
            }
            return false;
        }

        self.push_undo_objects(layer_index, before);
        self.set_active_object(Some(insert_idx));
        true
    }

    /// Move the selected object to `target` in its layer's list, as ONE undo step.
    ///
    /// Paint order is list order, so this is the whole of z-order. It follows
    /// `delete_active_object` exactly — guard preview, snapshot the list, mutate,
    /// rebake, roll back on failure, push one `UndoObjects` — because that is the
    /// proven shape for a structural object edit here.
    ///
    /// A REMOVE + INSERT, never a swap: swapping `i` and `j` is only the same thing
    /// for adjacent indices. For "bring to front" from index 0 of 5 a swap would put
    /// the object at rank 1, not rank 4.
    fn move_active_object_z(&self, target: usize) -> bool {
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        let (layer_index, before, len) = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                return false;
            };
            if layer.locked || idx >= layer.objects.len() {
                return false;
            }
            (stack.active_index, layer.objects.clone(), layer.objects.len())
        };
        let target = target.min(len.saturating_sub(1));
        if target == idx {
            return false;
        }

        let obj_bounds = {
            let mut slot = self.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) else {
                return false;
            };
            if idx >= layer.objects.len() {
                return false;
            }
            let obj = layer.objects.remove(idx);
            let bounds = obj.bounds();
            layer.objects.insert(target.min(layer.objects.len()), obj);
            bounds
        };
        let is_callout = self.editing_callout_object.get() == Some((layer_index, idx));
        self.active_object.set(Some(target));
        if self.editing_text_object.get() == Some(idx) {
            self.editing_text_object.set(Some(target));
        }
        if is_callout {
            self.editing_callout_object.set(Some((layer_index, target)));
        }
        let hidden = self.editing_text_object.get().or_else(|| {
            self.editing_callout_object
                .get()
                .filter(|&(l, _)| l == layer_index)
                .map(|(_, i)| i)
        });
        self.set_hidden_object(layer_index, hidden);

        if !self.rebake_layer_dirty(layer_index, Some(obj_bounds)) {
            let mut slot = self.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) {
                layer.objects = before;
                let _ = layer.rebake_rect(Some(obj_bounds));
            }
            self.active_object.set(Some(idx));
            if self.editing_text_object.get() == Some(target) {
                self.editing_text_object.set(Some(idx));
            }
            if is_callout {
                self.editing_callout_object.set(Some((layer_index, idx)));
            }
            let hidden = self.editing_text_object.get().or_else(|| {
                self.editing_callout_object
                    .get()
                    .filter(|&(l, _)| l == layer_index)
                    .map(|(_, i)| i)
            });
            self.set_hidden_object(layer_index, hidden);
            return false;
        }

        self.push_undo_objects(layer_index, before);
        self.obj().emit_by_name::<()>("selection-changed", &[]);
        true
    }

    /// Move the selected object one step towards the top of its layer.
    pub(super) fn raise_active_object(&self) -> bool {
        match self.active_object.get() {
            Some(idx) => self.move_active_object_z(idx.saturating_add(1)),
            None => false,
        }
    }

    /// Move the selected object one step towards the bottom of its layer.
    pub(super) fn lower_active_object(&self) -> bool {
        match self.active_object.get() {
            Some(idx) => self.move_active_object_z(idx.saturating_sub(1)),
            None => false,
        }
    }

    /// Put the selected object on top of every other object in its layer.
    pub(super) fn bring_active_object_to_front(&self) -> bool {
        // `usize::MAX` is clamped to the last index inside the helper, so this needs
        // no second read of the list length here.
        match self.active_object.get() {
            Some(_) => self.move_active_object_z(usize::MAX),
            None => false,
        }
    }

    /// Put the selected object underneath every other object in its layer.
    pub(super) fn send_active_object_to_back(&self) -> bool {
        match self.active_object.get() {
            Some(_) => self.move_active_object_z(0),
            None => false,
        }
    }

    /// Translate the selected object by a layer-local delta and rebake, WITHOUT
    /// pushing undo. The drag pushes exactly one entry on `drag_end`, so dragging
    /// cannot flood the 50-step history with intermediate positions.
    fn drag_active_object(&self, dx: f64, dy: f64) -> bool {
        // Structural for the same reason as `with_active_object`: moving an object
        // changes the pixels an armed preview was built from.
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let Some(idx) = self.active_object.get() else {
            return false;
        };
        let layer_index = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            stack.active_index
        };
        let dirty = {
            let mut slot = self.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) else {
                return false;
            };
            if layer.locked {
                return false;
            }
            let layer_width = layer.surface.width() as f64;
            let Some(obj) = layer.objects.get_mut(idx) else {
                return false;
            };
            let old_bounds = obj.bounds();
            obj.translate(dx, dy);
            obj.refresh_bounds_for_width(Some(layer_width));
            let new_bounds = obj.bounds();
            union_rect(old_bounds, new_bounds)
        };
        self.rebake_layer_dirty(layer_index, Some(dirty))
    }

    /// Remap one object from box `from` to box `to` (both layer-local, both RAW) and
    /// rebake, WITHOUT pushing undo. Mirrors `drag_active_object`: a resize drag calls
    /// this on every pointer move, and `handle_drag_end` pushes the single undo entry.
    ///
    /// Resizing is a PURE object-list mutation followed by a rebake. It never writes
    /// to `layer.surface`, which is what keeps the `base.is_some()` invariant intact —
    /// if this ever needs to touch pixels, the design is wrong, not the invariant.
    ///
    /// **`original` is the press-time clone, and it is the remap SOURCE every tick.**
    /// The object is reset to it before `remap_bounds` runs. Without that reset the
    /// remap scales geometry that the previous tick already scaled, while `from` stays
    /// the press-time box, so the error compounds: a 27px object dragged to +10/+20/+30
    /// measured 22.88 / 41.57 / 102.57 instead of 27 / 37 / 47. A resize is a remap and
    /// cannot be corrected by a per-tick inverse delta, so resetting is the fix.
    ///
    /// **`from` and `to` are RAW boxes, not `bounds()`.** The caller builds them with
    /// [`objects::raw_resize_boxes`], which strips the display-only `shape_margin` from
    /// both frames. Remapping padded boxes scales that margin and leaves a residual of
    /// `margin * (ratio - 1)` — measured 0.370 / 0.741 / 1.111 px too wide at dx
    /// 10/20/30, so the drawn stroke outgrew the handle. With raw boxes the padded box
    /// lands exactly where the pointer went and the stroke width stays constant.
    fn resize_active_object(
        &self,
        index: usize,
        original: &DrawObject,
        from: (f64, f64, f64, f64),
        to: (f64, f64, f64, f64),
    ) -> bool {
        // Structural for the same reason as `drag_active_object`: changing an
        // object's bounds changes the pixels an armed preview was built from.
        if self.obj().refuses_while_preview_armed() {
            return false;
        }
        let layer_index = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            stack.active_index
        };
        let dirty = {
            let mut slot = self.layers.borrow_mut();
            let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(layer_index)) else {
                return false;
            };
            if layer.locked {
                return false;
            }
            let layer_width = layer.surface.width() as f64;
            let Some(obj) = layer.objects.get_mut(index) else {
                return false;
            };
            let old_bounds = obj.bounds();
            // Reset to press-time geometry FIRST: this is what makes the drag linear
            // instead of compounding. See the doc comment above.
            *obj = original.clone();
            obj.remap_bounds(from, to);
            obj.refresh_bounds_for_width(Some(layer_width));
            let new_bounds = obj.bounds();
            union_rect(old_bounds, new_bounds)
        };
        self.rebake_layer_dirty(layer_index, Some(dirty))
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
    ) -> (pango::Layout, (f64, f64, f64, f64), TextBoxState) {
        let is_placeholder = at.text.is_empty();
        let style = self.text_box_style.borrow().clone();
        let box_width = self.active_text_box_width.get();
        let state = TextBoxState::from_active_text(at, &style, box_width);
        let placeholder = gettext("Type text…");
        let display_text = if is_placeholder {
            placeholder.as_str()
        } else {
            at.text.as_str()
        };

        if style == TextBoxStyle::default() && box_width.is_none() {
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
                let bounds = text_box_dirty_bounds(&state, cached.rel_bounds);
                return (cached.layout.clone(), bounds, state);
            }

            let layout = self.obj().create_pango_layout(None);
            let rel_bounds = configure_text_layout(&layout, at, display_text, image_width);
            let bounds = text_box_dirty_bounds(&state, rel_bounds);
            *self.cached_text_layout.borrow_mut() = Some(CachedTextLayout {
                key,
                layout: layout.clone(),
                rel_bounds,
            });
            (layout, bounds, state)
        } else {
            let wrap_width = if let Some(bw) = state.box_width {
                bw.max(state.font_size.max(32.0))
            } else if state.wrap {
                (image_width - state.x)
                    .max(state.font_size.max(64.0).min(image_width))
                    .max(1.0)
            } else {
                0.0
            };
            let key = RichTextLayoutKey {
                text_version: self.text_version.get(),
                is_placeholder,
                family: state.family.clone(),
                font_size_bits: state.font_size.to_bits(),
                bold: state.bold,
                italic: state.italic,
                underline: state.underline,
                strikethrough: state.strikethrough,
                align: state.align,
                wrap: state.wrap,
                wrap_width_bits: wrap_width.to_bits(),
            };

            if let Some((ref cached_key, ref cached_layout, cached_rel)) =
                *self.cached_rich_text_layout.borrow()
                && *cached_key == key
            {
                let bounds = text_box_dirty_bounds(&state, cached_rel);
                return (cached_layout.clone(), bounds, state);
            }

            let layout = self.obj().create_pango_layout(None);
            let rel_bounds = configure_text_box_layout(&layout, &state, display_text, image_width);
            let bounds = text_box_dirty_bounds(&state, rel_bounds);
            *self.cached_rich_text_layout.borrow_mut() =
                Some((key, layout.clone(), rel_bounds));
            (layout, bounds, state)
        }
    }

    fn active_clone_reticle_pos(&self) -> Option<(f64, f64)> {
        if self.tool.get() != DrawTool::Clone {
            return None;
        }
        let state = self.clone_state.borrow();
        if let Some(stroke) = *self.stroke.borrow()
            && stroke.tool == DrawTool::Clone
        {
            state.source_for_dest(stroke.last_image.0, stroke.last_image.1)
        } else {
            state.source_origin
        }
    }

    fn compute_overlay_widget_bounds(
        &self,
        bounds: &graphene::Rect,
        scale: f64,
        offset_x: f64,
        offset_y: f64,
        image_width: f64,
        image_height: f64,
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

        let handle_pad = 8.0 / scale.max(1e-3);
        if let Some(ref float) = *self.floating_selection.borrow() {
            union_rect((
                float.current_pos.0 - handle_pad,
                float.current_pos.1 - handle_pad,
                float.current_pos.0 + float.width + handle_pad,
                float.current_pos.1 + float.height + handle_pad,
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
            if matches!(preview.tool, DrawTool::Select | DrawTool::Redact) {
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
            union_rect((
                x0 - handle_pad,
                y0 - handle_pad,
                x1 + handle_pad,
                y1 + handle_pad,
            ));
        }
        if let Some(at) = self.active_text.borrow().as_ref() {
            let (_, (min_x, min_y, max_x, max_y), _) =
                self.get_or_build_text_layout(at, image_width);
            let text_pad = 12.0 / scale.max(1e-3);
            union_rect((
                min_x - text_pad,
                min_y - text_pad,
                max_x + text_pad,
                max_y + text_pad,
            ));
        }
        if let Some(ref callout) = *self.active_callout.borrow() {
            let (cx0, cy0, cx1, cy1) = callout_dirty_bounds(callout);
            let callout_pad = 10.0 / scale.max(1e-3);
            union_rect((
                cx0 - callout_pad,
                cy0 - callout_pad,
                cx1 + callout_pad,
                cy1 + callout_pad,
            ));
        }
        if self.tool.get() == DrawTool::Crop && self.crop_state.borrow().is_some() {
            let crop_pad = 10.0 / scale.max(1e-3);
            union_rect((
                -crop_pad,
                -crop_pad,
                image_width + crop_pad,
                image_height + crop_pad,
            ));
        }
        if let Some((sx, sy)) = self.active_clone_reticle_pos() {
            let r = (self.line_width.get() * 0.5).max(8.0) + 12.0 / scale.max(1e-3);
            union_rect((sx - r, sy - r, sx + r, sy + r));
        }
        if let Some(rect) = self.active_layer_transform_box_rect() {
            union_rect((
                rect.0 - handle_pad,
                rect.1 - handle_pad,
                rect.2 + handle_pad,
                rect.3 + handle_pad,
            ));
        }
        if tool_supports_object_overlay(self.tool.get()) {
            if let Some(((x0, y0), (x1, y1))) = self.active_object_endpoints() {
                let pad = 12.0 / scale.max(1e-3);
                union_rect((
                    x0.min(x1) - pad,
                    y0.min(y1) - pad,
                    x0.max(x1) + pad,
                    y0.max(y1) + pad,
                ));
            } else if let Some((x0, y0, x1, y1)) = self.active_object_bounds() {
                let obj_pad = 10.0 / scale.max(1e-3);
                union_rect((x0 - obj_pad, y0 - obj_pad, x1 + obj_pad, y1 + obj_pad));
            }
        }
        let vis_x0 = ((bounds.x() as f64 - offset_x) / scale).max(0.0);
        let vis_y0 = ((bounds.y() as f64 - offset_y) / scale).max(0.0);
        let vis_x1 = (((bounds.x() + bounds.width()) as f64 - offset_x) / scale).min(image_width);
        let vis_y1 = (((bounds.y() + bounds.height()) as f64 - offset_y) / scale).min(image_height);
        let guide_pad = 2.0 / scale.max(1e-3);
        let (gx, gy) = self.smart_guides.get();
        if let Some(x) = gx
            && vis_y1 >= vis_y0
        {
            union_rect((x - guide_pad, vis_y0, x + guide_pad, vis_y1));
        }
        if let Some(y) = gy
            && vis_x1 >= vis_x0
        {
            union_rect((vis_x0, y - guide_pad, vis_x1, y + guide_pad));
        }

        let (ix0, iy0, ix1, iy1) = overlay_img_rect?;
        let wx0 = (ix0 * scale + offset_x).floor() as f32;
        let wy0 = (iy0 * scale + offset_y).floor() as f32;
        let wx1 = (ix1 * scale + offset_x).ceil() as f32;
        let wy1 = (iy1 * scale + offset_y).ceil() as f32;
        let raw_overlay = graphene::Rect::new(wx0, wy0, (wx1 - wx0).max(0.), (wy1 - wy0).max(0.));
        let clipped = raw_overlay.intersection(bounds)?;
        if clipped.width() <= 0.0 || clipped.height() <= 0.0 {
            return None;
        }
        Some(clipped)
    }

    fn lift_selection_rect(&self, sel: (f64, f64, f64, f64)) -> bool {
        // Flatten BEFORE capturing `src_undo`: the lifted pixels must be the ones the
        // user sees (base + objects baked). Capturing first and flattening later would
        // leave the snapshot describing a surface the next rebake is about to replace,
        // and the hole punched below would be erased along with it.
        self.flatten_for_raster_edit();
        let (x0, y0, x1, y1) = normalized_selection(sel);
        let (img_w, img_h) = self.image_size().unwrap_or((0., 0.));
        let x0 = x0.floor().clamp(0., img_w);
        let y0 = y0.floor().clamp(0., img_h);
        let x1 = x1.ceil().clamp(0., img_w);
        let y1 = y1.ceil().clamp(0., img_h);
        let w = (x1 - x0) as i32;
        let h = (y1 - y0) as i32;
        if w <= 0 || h <= 0 {
            return false;
        }
        let mut slot = self.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return false;
        };
        let Some(layer) = stack.active_layer_mut() else {
            return false;
        };
        let Ok(float_surf) = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h) else {
            return false;
        };
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        let src_undo = UndoSnapshot::capture(
            &mut layer.surface,
            Dirty::Rect(x0 - ox, y0 - oy, x0 - ox + w as f64, y0 - oy + h as f64),
        );
        if let Ok(cr_float) = cairo::Context::new(&float_surf) {
            let _ = cr_float.set_source_surface(&layer.surface, -(x0 - ox), -(y0 - oy));
            let _ = cr_float.paint();
        }
        if let Ok(cr_main) = cairo::Context::new(&layer.surface) {
            cr_main.rectangle(x0 - ox, y0 - oy, w as f64, h as f64);
            cr_main.set_operator(cairo::Operator::Clear);
            let _ = cr_main.fill();
        }
        layer.surface.flush();
        drop(slot);
        self.invalidate_display_rect(x0 as i32, y0 as i32, w, h);
        self.bump_generation();
        self.floating_selection.replace(Some(FloatingSelection {
            surface: float_surf,
            start_pos: (x0, y0),
            current_pos: (x0, y0),
            width: w as f64,
            height: h as f64,
            src_undo,
            orig_selection: Some(sel),
        }));
        self.obj().emit_by_name::<()>("changed", &[]);
        true
    }

    fn finalize_floating_selection(&self, from_drag_end: bool) -> bool {
        if self.floating_selection.borrow().is_none() {
            *self.floating_resize_orig.borrow_mut() = None;
            return false;
        }
        // Check preconditions BEFORE consuming `floating_selection` so a locked layer
        // or missing canvas keeps the lifted selection intact instead of discarding it.
        if self.image_size().is_none() {
            return false;
        }
        if !self.active_layer_editable() {
            self.obj().emit_by_name::<()>("layer-locked-blocked", &[]);
            return false;
        }
        *self.floating_resize_orig.borrow_mut() = None;
        let Some(float) = self.floating_selection.borrow_mut().take() else {
            return false;
        };

        // The float is about to be painted into `layer.surface`, so live objects must
        // already be baked in — otherwise the next rebake replays the base and the
        // dropped float disappears. Flatten before `dst_undo` is captured so the undo
        // snapshot records the pixels the float actually landed on.
        self.flatten_for_raster_edit();

        let drop_x = float.current_pos.0.round();
        let drop_y = float.current_pos.1.round();
        let (layer_idx, dst_undo) = {
            let mut slot = self.layers.borrow_mut();
            if let Some(stack) = slot.as_mut()
                && let idx = stack.active_index
                && let Some(layer) = stack.layers.get_mut(idx)
            {
                let ox = layer.offset_x as f64;
                let oy = layer.offset_y as f64;
                let dst = UndoSnapshot::capture(
                    &mut layer.surface,
                    Dirty::Rect(
                        drop_x - ox,
                        drop_y - oy,
                        drop_x - ox + float.width,
                        drop_y - oy + float.height,
                    ),
                );
                if let Ok(cr) = cairo::Context::new(&layer.surface) {
                    let _ = cr.set_source_surface(&float.surface, drop_x - ox, drop_y - oy);
                    let _ = cr.paint();
                }
                layer.surface.flush();
                (idx, Some(dst))
            } else {
                (0, None)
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
            self.history.borrow_mut().push_action(
                UndoAction::Pixels {
                    layer_index: layer_idx,
                    pixels: UndoPixels::MovePair {
                        src: float.src_undo,
                        dst,
                    },
                },
                Some((float.orig_selection, final_sel)),
            );
        }

        self.invalidate_display_rect(
            drop_x as i32 - 1,
            drop_y as i32 - 1,
            float.width.ceil() as i32 + 2,
            float.height.ceil() as i32 + 2,
        );
        self.mark_changed();
        if from_drag_end || prev_sel != final_sel {
            self.obj().emit_by_name::<()>("selection-changed", &[]);
        }
        true
    }

    fn draw_overlays(
        &self,
        cr: &cairo::Context,
        scale: f64,
        visible_image_rect: (f64, f64, f64, f64),
    ) {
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
            draw_styled_preview(
                cr,
                &preview,
                &self.color.borrow(),
                &self.fill_color.borrow(),
                self.line_width.get(),
                self.stroke_style.get(),
                self.fill_mode.get(),
                self.redact_mode.get(),
                *self.selection.borrow(),
                scale,
            );
        }

        if let Some((x0, y0, x1, y1)) = *self.selection.borrow() {
            draw_selection(cr, &(x0, y0), &(x1, y1), scale);
            if matches!(self.tool.get(), DrawTool::Select | DrawTool::Move)
                || self.floating_selection.borrow().is_some()
            {
                draw_selection_handles(cr, (x0, y0, x1, y1), scale);
            }
        }

        // Affordance for a picked object. Reuses the existing selection chrome
        // rather than inventing a new visual language: an object is selected, not a
        // pixel rectangle, so it gets the outline AND the same 8 resize handles.
        //
        // The handles are drawn because the gesture behind them now exists: a press
        // on one of these 8 positions starts an object resize (see the Select branch
        // of `handle_drag_begin`). Drawing a handle that no gesture answered was the
        // old behaviour, and it was worse than drawing nothing at all.
        if tool_supports_object_overlay(self.tool.get()) {
            if let Some(((x0, y0), (x1, y1))) = self.active_object_endpoints() {
                draw_endpoint_handles(
                    cr,
                    (x0, y0),
                    (x1, y1),
                    scale,
                    self.active_object_is_arrow(),
                );
            } else if let Some((x0, y0, x1, y1)) = self.active_object_bounds() {
                draw_selection(cr, &(x0, y0), &(x1, y1), scale);
                draw_selection_handles(cr, (x0, y0, x1, y1), scale);
            }
        }

        if let Some(at) = self.active_text.borrow().as_ref() {
            let is_placeholder = at.text.is_empty();
            let image_width = self.image_size().map(|(w, _)| w).unwrap_or(1000.);
            let (layout, (min_x, min_y, max_x, max_y), state) =
                self.get_or_build_text_layout(at, image_width);

            let _ = cr.save();
            if let Some(sel) = *self.selection.borrow() {
                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                cr.clip();
            }
            let text_color = *self.color.borrow();
            let opacity_scale = if is_placeholder { 0.45 } else { 1.0 };
            render_text_box(cr, &layout, &state, text_color, opacity_scale);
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

            // Right-edge width resize handle.
            let (wx, wy) = text_box_width_handle_pos(&state, (min_x, min_y, max_x, max_y));
            let wh_half = 4.0 / scale;
            cr.rectangle(wx - wh_half * 0.7, wy - wh_half * 1.4, wh_half * 1.4, wh_half * 2.8);
            cr.set_source_rgba(1., 1., 1., 1.);
            let _ = cr.fill_preserve();
            cr.set_line_width(1.25 / scale);
            cr.set_source_rgba(0.21, 0.52, 0.89, 0.95);
            let _ = cr.stroke();
            let _ = cr.restore();
        }

        if let Some(ref callout) = *self.active_callout.borrow() {
            draw_callout_overlay(cr, callout, scale, *self.selection.borrow());
        }

        if self.tool.get() == DrawTool::Crop
            && let Some(ref crop) = *self.crop_state.borrow()
            && let Some((iw, ih)) = self.image_size()
        {
            draw_crop_overlay(cr, crop, iw, ih, scale);
        }

        if let Some((sx, sy)) = self.active_clone_reticle_pos() {
            draw_clone_reticle(cr, (sx, sy), self.line_width.get() * 0.5, scale);
        }

        if let Some((lx0, ly0, lx1, ly1)) = self.active_layer_transform_box_rect() {
            let _ = cr.save();
            cr.rectangle(lx0, ly0, lx1 - lx0, ly1 - ly0);
            cr.set_source_rgba(0.15, 0.50, 0.92, 0.95);
            cr.set_line_width(1.5 / scale.max(1e-3));
            let _ = cr.stroke();
            let hs = 3.5 / scale.max(1e-3);
            let mx = (lx0 + lx1) * 0.5;
            let my = (ly0 + ly1) * 0.5;
            for (hx, hy) in [
                (lx0, ly0),
                (mx, ly0),
                (lx1, ly0),
                (lx1, my),
                (lx1, ly1),
                (mx, ly1),
                (lx0, ly1),
                (lx0, my),
            ] {
                cr.rectangle(hx - hs, hy - hs, hs * 2.0, hs * 2.0);
                cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                let _ = cr.fill_preserve();
                cr.set_source_rgba(0.15, 0.50, 0.92, 0.95);
                cr.set_line_width(1.2 / scale.max(1e-3));
                let _ = cr.stroke();
            }
            let _ = cr.restore();
        }

        let (gx, gy) = self.smart_guides.get();
        if (gx.is_some() || gy.is_some())
            && let Some((iw, ih)) = self.image_size()
        {
            let _ = cr.save();
            cr.set_source_rgba(1.0, 0.18, 0.67, 0.95);
            cr.set_line_width(1.0 / scale.max(1e-3));
            if let Some(x) = gx {
                cr.move_to(x, 0.0);
                cr.line_to(x, ih);
                let _ = cr.stroke();
            }
            if let Some(y) = gy {
                cr.move_to(0.0, y);
                cr.line_to(iw, y);
                let _ = cr.stroke();
            }
            let _ = cr.restore();
        }
    }

    /// Abort any in-progress drag or preview without leaving partial state.
    pub(super) fn abort_active_drawing(&self) {
        let had_preview = self.preview.borrow_mut().take().is_some();
        self.pending_move.set(None);
        self.layer_move_orig.set(None);
        *self.layer_resize_orig.borrow_mut() = None;
        *self.object_endpoint_orig.borrow_mut() = None;
        self.smart_guides.set((None, None));
        self.is_panning.set(false);
        self.minimap_dragging.set(false);
        self.compare_dragging.set(false);
        self.selection_resize_orig.set(None);
        *self.floating_resize_orig.borrow_mut() = None;
        *self.clone_source_snapshot.borrow_mut() = None;
        *self.callout_drag_orig.borrow_mut() = None;
        self.callout_creating_start.set(None);
        self.crop_drag_start.set(None);
        self.crop_drag_orig_rect.set(None);
        self.smooth_stroke.borrow_mut().clear();
        let had_overlay = self.stroke_tiles.borrow_mut().take().is_some();

        let had_stroke = self.stroke.borrow_mut().take().is_some();
        let captured = self.stroke_undo.borrow_mut().finish();
        let mut restored = false;
        if !had_overlay && !captured.tiles.is_empty() {
            let mut slot = self.layers.borrow_mut();
            if let Some(stack) = slot.as_mut()
                && let Some(layer) = stack.active_layer_mut()
            {
                let ox = layer.offset_x;
                let oy = layer.offset_y;
                if captured.restore_into(&mut layer.surface) {
                    layer.surface.mark_dirty();
                    if let Some((bx, by, bw, bh)) = captured.dirty_bounds() {
                        self.invalidate_display_rect(bx + ox, by + oy, bw, bh);
                    } else {
                        self.invalidate_display_all();
                    }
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

    pub(super) fn cancel_primary_drag(&self) {
        if self.compare_dragging.take() {
            self.suppress_click.set(false);
            return;
        }
        if self.minimap_dragging.take() {
            self.restore_cursor();
            self.suppress_click.set(false);
            return;
        }
        if self.text_drag_start.take().is_some() {
            self.text_box_drag_handle.set(None);
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }
        if let Some(drag) = self.callout_drag_orig.borrow_mut().take() {
            *self.active_callout.borrow_mut() = Some(drag.orig);
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }
        if self.callout_creating_start.take().is_some() {
            *self.active_callout.borrow_mut() = None;
            self.suppress_click.set(false);
            self.obj().queue_draw();
            self.obj().emit_by_name::<()>("changed", &[]);
            return;
        }
        if self.crop_drag_start.take().is_some() {
            if let Some(orig_rect) = self.crop_drag_orig_rect.take()
                && let Some(ref mut crop) = *self.crop_state.borrow_mut()
            {
                crop.rect = orig_rect;
                crop.active_handle = None;
            }
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }
        if let Some((orig_rect, _, _)) = self.selection_resize_orig.take() {
            *self.selection.borrow_mut() = Some(orig_rect);
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }
        if let Some((orig_surf, orig_rect, _, _)) = self.floating_resize_orig.borrow_mut().take() {
            if let Some(ref mut float) = *self.floating_selection.borrow_mut() {
                float.width = orig_surf.width() as f64;
                float.height = orig_surf.height() as f64;
                float.current_pos = (orig_rect.0, orig_rect.1);
                float.surface = orig_surf;
            }
            *self.selection.borrow_mut() = Some(orig_rect);
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }

        if let Some((layer_idx, orig_ox, orig_oy, _, _)) = self.layer_move_orig.take() {
            if let Some(stack) = self.layers.borrow_mut().as_mut()
                && let Some(layer) = stack.layers.get_mut(layer_idx)
            {
                layer.offset_x = orig_ox;
                layer.offset_y = orig_oy;
            }
            self.smart_guides.set((None, None));
            self.invalidate_display_all();
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }
        if let Some((idx, original, _which, _start_img)) =
            self.object_endpoint_orig.borrow_mut().take()
        {
            let dirty = {
                let mut slot = self.layers.borrow_mut();
                slot.as_mut().and_then(|s| {
                    let layer_index = s.active_index;
                    let layer = s.layers.get_mut(layer_index)?;
                    let current = layer.objects.get_mut(idx)?;
                    let dirty = union_rect(current.bounds(), original.bounds());
                    *current = original;
                    Some((layer_index, dirty))
                })
            };
            if let Some((layer_index, dirty)) = dirty {
                let _ = self.rebake_layer_dirty(layer_index, Some(dirty));
            }
            self.restore_cursor();
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }
        if let Some((_, pre_stack, _, _, _)) = self.layer_resize_orig.borrow_mut().take() {
            *self.layers.borrow_mut() = Some(pre_stack);
            self.smart_guides.set((None, None));
            self.invalidate_display_all();
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(false);
            self.obj().queue_draw();
            return;
        }

        self.pending_move.set(None);
        if self.is_panning.take() {
            self.restore_cursor();
            self.suppress_click.set(false);
            return;
        }
        self.suppress_click.set(false);

        let float = self.floating_selection.borrow_mut().take();
        if let Some(float) = float {
            let mut slot = self.layers.borrow_mut();
            if let Some(stack) = slot.as_mut()
                && let Some(layer) = stack.active_layer_mut()
            {
                let _ = restore_snapshot(&mut layer.surface, &float.src_undo);
                layer.surface.flush();
            }
            drop(slot);
            self.changed.set(self.history.borrow().is_changed());
            self.selection.replace(float.orig_selection);
            self.invalidate_display_all();
            self.bump_generation();
            self.obj().emit_by_name::<()>("selection-changed", &[]);
            self.obj().emit_by_name::<()>("changed", &[]);
        }

        self.abort_active_drawing();
        self.obj().queue_draw();
    }

    /// Apply a per pixel filter to a rectangle of the active layer, in place.
    fn filter_region(&self, filter: DrawFilter, selection: (f64, f64, f64, f64)) -> bool {
        let Some((layer_idx, mut region)) = self.read_region(selection, filter_margin(filter))
        else {
            return false;
        };
        filter_pixels(filter, &mut region);
        self.write_region(layer_idx, region)
    }

    /// Copy the pixels a filter is about to touch into an owned rectangle.
    fn read_region(
        &self,
        selection: (f64, f64, f64, f64),
        margin: i64,
    ) -> Option<(usize, ImageRegion)> {
        let mut slot = self.layers.borrow_mut();
        let stack = slot.as_mut()?;
        let layer_idx = stack.active_index;
        let layer = stack.layers.get_mut(layer_idx)?;
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        layer.surface.flush();
        let stride = layer.surface.stride().max(0) as usize;
        let (surface_width, surface_height) = (layer.surface.width(), layer.surface.height());
        let (x0, y0, x1, y1) = normalized_selection(selection);
        let lx0 = x0 - ox;
        let ly0 = y0 - oy;
        let lx1 = x1 - ox;
        let ly1 = y1 - oy;
        let left = (lx0.floor() as i64 - margin).clamp(0, surface_width as i64) as usize;
        let top = (ly0.floor() as i64 - margin).clamp(0, surface_height as i64) as usize;
        let right = (lx1.ceil() as i64 + margin).clamp(0, surface_width as i64) as usize;
        let bottom = (ly1.ceil() as i64 + margin).clamp(0, surface_height as i64) as usize;

        if right <= left || bottom <= top {
            return None;
        }

        let source = layer.surface.data().ok()?;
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

        let inner_left = (lx0.floor().max(0.) as usize).saturating_sub(left).min(width);
        let inner_top = (ly0.floor().max(0.) as usize).saturating_sub(top).min(height);
        let inner_right = (lx1.ceil().max(0.) as usize).saturating_sub(left).min(width);
        let inner_bottom = (ly1.ceil().max(0.) as usize).saturating_sub(top).min(height);

        Some((
            layer_idx,
            ImageRegion {
                left,
                top,
                width,
                height,
                inner: (inner_left, inner_top, inner_right, inner_bottom),
                data,
            },
        ))
    }

    /// Write a processed rectangle back into `layer_idx` as one undo step.
    fn write_region(&self, layer_idx: usize, region: ImageRegion) -> bool {
        // Same reason as `apply_filter`: the region is written straight into
        // `layer.surface`, so any live objects on that layer must be baked first.
        // Guarded on the layer being the ACTIVE one, since the flatten helper only
        // ever operates on the active layer.
        {
            let slot = self.layers.borrow();
            if slot.as_ref().is_some_and(|s| s.active_index == layer_idx) {
                drop(slot);
                self.flatten_for_raster_edit();
            }
        }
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

        let (ox, oy) = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return false;
            };
            let Some(layer) = stack.layers.get(layer_idx) else {
                return false;
            };
            if layer.locked {
                return false;
            }
            let surf_w = layer.surface.width().max(0) as usize;
            let surf_h = layer.surface.height().max(0) as usize;
            let stride = layer.surface.stride().max(0) as usize;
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
            (layer.offset_x, layer.offset_y)
        };

        let local_dirty = Dirty::Rect(
            (left + inner_left) as f64,
            (top + inner_top) as f64,
            (left + inner_right) as f64,
            (top + inner_bottom) as f64,
        );
        if !self.push_undo_for_layer(layer_idx, local_dirty) {
            return false;
        }

        {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                self.history.borrow_mut().discard_last();
                return false;
            };
            let Some(layer) = stack.layers.get_mut(layer_idx) else {
                self.history.borrow_mut().discard_last();
                return false;
            };
            layer.surface.flush();
            let stride = layer.surface.stride().max(0) as usize;
            let len = (inner_right - inner_left) * 4;
            if stride < len {
                self.history.borrow_mut().discard_last();
                return false;
            }
            let Ok(mut target) = layer.surface.data() else {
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
            layer.surface.mark_dirty();
        }

        self.invalidate_display_rect(
            ox + (left + inner_left) as i32,
            oy + (top + inner_top) as i32,
            (inner_right - inner_left) as i32,
            (inner_bottom - inner_top) as i32,
        );
        self.mark_changed();
        true
    }

    pub(super) fn image_size(&self) -> Option<(f64, f64)> {
        self.layers
            .borrow()
            .as_ref()
            .map(|stack| (stack.width as f64, stack.height as f64))
    }

    pub(super) fn fit(&self) -> Option<(f64, f64, f64)> {
        let (image_width, image_height) = self.image_size()?;
        let widget_width = self.obj().width() as f64;
        let widget_height = self.obj().height() as f64;

        if image_width < 1. || image_height < 1. || widget_width < 1. || widget_height < 1. {
            return None;
        }

        let base_scale = (widget_width / image_width).min(widget_height / image_height);
        let zoom = self.zoom.get().clamp(MIN_ZOOM, MAX_ZOOM);
        let scale = base_scale * zoom;
        let pan = self.pan.get();
        let offset_x = (widget_width - image_width * scale) / 2. + pan.0;
        let offset_y = (widget_height - image_height * scale) / 2. + pan.1;

        Some((scale, offset_x, offset_y))
    }

    pub(super) fn display_scale_factor(&self) -> f64 {
        self.obj()
            .native()
            .and_then(|n| n.surface())
            .map(|s| s.scale())
            .unwrap_or_else(|| self.obj().scale_factor().max(1) as f64)
            .max(1.0)
    }

    fn compute_anchored_pan(
        &self,
        view: crate::widgets::image::ViewTransformSnapshot,
        anchor_win: Option<(f64, f64)>,
        (iw, ih): (f64, f64),
        (vw, vh): (f64, f64),
        actual_scale: f64,
    ) -> (f64, f64) {
        let anchor_img = view.center_img.unwrap_or((iw * 0.5, ih * 0.5));
        let mut raw_pan = if let Some((win_x, win_y)) = anchor_win
            && let Some(root) = self.obj().root().and_then(|r| r.downcast::<gtk::Window>().ok())
            && let Some(local) = root.compute_point(
                &*self.obj(),
                &graphene::Point::new(win_x as f32, win_y as f32),
            )
        {
            (
                (local.x() as f64 - vw * 0.5) + (iw * 0.5 - anchor_img.0) * actual_scale,
                (local.y() as f64 - vh * 0.5) + (ih * 0.5 - anchor_img.1) * actual_scale,
            )
        } else {
            match view.center_img {
                Some((cx, cy)) => ((iw * 0.5 - cx) * actual_scale, (ih * 0.5 - cy) * actual_scale),
                None => (0.0, 0.0),
            }
        };
        let disp_w = iw * actual_scale;
        let disp_h = ih * actual_scale;
        if disp_w <= vw {
            let limit_x = (vw - disp_w) * 0.5;
            raw_pan.0 = raw_pan.0.clamp(-limit_x, limit_x);
        }
        if disp_h <= vh {
            let limit_y = (vh - disp_h) * 0.5;
            raw_pan.1 = raw_pan.1.clamp(-limit_y, limit_y);
        }
        raw_pan
    }

    fn snapshot_preview_handoff(
        &self,
        snapshot: &gtk::Snapshot,
        vw: f64,
        vh: f64,
        bounds: &graphene::Rect,
        is_dark: bool,
    ) {
        let preview_slot = self.preview_handoff.borrow();
        let Some((tex, uw, uh, rot_q, mirrored)) = preview_slot.as_ref() else {
            return;
        };
        if *uw < 1 || *uh < 1 {
            return;
        }
        let (ow, oh) = if rot_q % 2 == 1 {
            (*uh as f64, *uw as f64)
        } else {
            (*uw as f64, *uh as f64)
        };
        let base_scale = (vw / ow).min(vh / oh);
        if !base_scale.is_finite() || base_scale <= 0.0 {
            return;
        }
        let (actual_scale, pan) = if let Some(view) = self.pending_initial_view.get() {
            let zoom = (view.logical_scale / base_scale).clamp(MIN_ZOOM, MAX_ZOOM);
            let scale = base_scale * zoom;
            let raw_pan = self.compute_anchored_pan(
                view,
                self.pending_anchor_in_window.get(),
                (ow, oh),
                (vw, vh),
                scale,
            );
            let keep_x = (ow * scale * 0.25).clamp(1.0, 96.0).min(vw * 0.25);
            let keep_y = (oh * scale * 0.25).clamp(1.0, 96.0).min(vh * 0.25);
            let max_pan_x = ((vw + ow * scale) * 0.5 - keep_x).max(0.0);
            let max_pan_y = ((vh + oh * scale) * 0.5 - keep_y).max(0.0);
            (
                scale,
                (
                    raw_pan.0.clamp(-max_pan_x, max_pan_x),
                    raw_pan.1.clamp(-max_pan_y, max_pan_y),
                ),
            )
        } else {
            (base_scale, (0.0, 0.0))
        };

        let disp_w = ow * actual_scale;
        let disp_h = oh * actual_scale;
        let offset_x = (vw - disp_w) * 0.5 + pan.0;
        let offset_y = (vh - disp_h) * 0.5 + pan.1;
        let image_rect = graphene::Rect::new(
            offset_x as f32,
            offset_y as f32,
            disp_w as f32,
            disp_h as f32,
        );
        let filter = scaling_filter_for_physical_scale(actual_scale * self.display_scale_factor());

        snapshot.push_clip(bounds);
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

        let tex_w = *uw as f64 * actual_scale;
        let tex_h = *uh as f64 * actual_scale;
        snapshot.save();
        snapshot.translate(&graphene::Point::new(
            (offset_x + disp_w * 0.5) as f32,
            (offset_y + disp_h * 0.5) as f32,
        ));
        if *rot_q != 0 {
            snapshot.rotate(*rot_q as f32 * 90.0);
        }
        if *mirrored {
            snapshot.scale(-1.0, 1.0);
        }
        snapshot.translate(&graphene::Point::new(-(tex_w * 0.5) as f32, -(tex_h * 0.5) as f32));
        snapshot.append_scaled_texture(
            tex,
            filter,
            &graphene::Rect::new(0.0, 0.0, tex_w as f32, tex_h as f32),
        );
        snapshot.restore();
        snapshot.pop();
    }

    fn clear_preserved_view(&self) {
        self.cancel_zoom_animation();
        self.pending_initial_view.set(None);
        self.pending_anchor_in_window.set(None);
        self.pending_initial_orientation.set((0, false));
        self.preserve_scale_until_user_zoom.set(None);
    }

    pub(super) fn cancel_zoom_animation(&self) {
        self.zoom_anim.set(None);
        if let Some(id) = self.zoom_anim_tick.borrow_mut().take() {
            id.remove();
        }
    }

    fn actual_pixels_zoom_for_factor(&self, factor: f64) -> Option<f64> {
        if !factor.is_finite() || factor <= 0.0 {
            return None;
        }
        let (image_width, image_height) = self.image_size()?;
        let widget_width = self.obj().width() as f64;
        let widget_height = self.obj().height() as f64;
        if image_width < 1. || image_height < 1. || widget_width < 1. || widget_height < 1. {
            return None;
        }
        let base_scale = (widget_width / image_width).min(widget_height / image_height);
        if !base_scale.is_finite() || base_scale <= 0.0 {
            return None;
        }
        let logical_scale = factor / self.display_scale_factor();
        Some((logical_scale / base_scale).clamp(MIN_ZOOM, MAX_ZOOM))
    }

    fn zoom_target_at(
        &self,
        new_zoom: f64,
        anchor_x: f64,
        anchor_y: f64,
    ) -> Option<(f64, (f64, f64))> {
        if !new_zoom.is_finite() {
            return None;
        }
        let (image_width, image_height) = self.image_size()?;
        let widget_width = self.obj().width() as f64;
        let widget_height = self.obj().height() as f64;
        if image_width < 1. || image_height < 1. || widget_width < 1. || widget_height < 1. {
            return None;
        }
        let old_zoom = self.zoom.get();
        let clamped = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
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
        let clamped_pan = self.clamp_pan_for_size((new_pan_x, new_pan_y), clamped, widget_width, widget_height);
        Some((clamped, clamped_pan))
    }

    fn zoom_selection_or_object_target(&self) -> Option<(f64, (f64, f64))> {
        let (iw, ih) = self.image_size()?;
        let vw = self.obj().width() as f64;
        let vh = self.obj().height() as f64;
        if iw < 1.0 || ih < 1.0 || vw < 1.0 || vh < 1.0 {
            return None;
        }
        let (x0, y0, x1, y1) = self
            .active_object_bounds()
            .or_else(|| self.selection.borrow().map(normalized_selection))?;
        let rw = (x1 - x0).max(1.0);
        let rh = (y1 - y0).max(1.0);
        let base_scale = (vw / iw).min(vh / ih);
        if !base_scale.is_finite() || base_scale <= 0.0 {
            return None;
        }
        let desired_scale = (vw * 0.82 / rw).min(vh * 0.82 / rh);
        let target_zoom = (desired_scale / base_scale).clamp(MIN_ZOOM, MAX_ZOOM);
        let actual_scale = base_scale * target_zoom;
        let mid = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
        let raw_pan = ((iw * 0.5 - mid.0) * actual_scale, (ih * 0.5 - mid.1) * actual_scale);
        let clamped_pan = self.clamp_pan_for_size(raw_pan, target_zoom, vw, vh);
        Some((target_zoom, clamped_pan))
    }

    fn animate_zoom_to(&self, target_zoom: f64, target_pan: (f64, f64)) {
        if !target_zoom.is_finite() {
            return;
        }
        self.clear_preserved_view();
        let target_zoom = target_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let target_pan = self.clamp_pan(target_pan, target_zoom);
        let start_zoom = self.zoom.get();
        let start_pan = self.pan.get();
        let animations_disabled = gtk::Settings::default().is_some_and(|s| !s.is_gtk_enable_animations());
        let tiny_delta = (target_zoom - start_zoom).abs() < 1e-4
            && (target_pan.0 - start_pan.0).abs() < 0.25
            && (target_pan.1 - start_pan.1).abs() < 0.25;
        if !self.obj().is_mapped()
            || self.obj().frame_clock().is_none()
            || animations_disabled
            || tiny_delta
        {
            self.zoom.set(target_zoom);
            self.pan.set(target_pan);
            self.obj().queue_draw();
            self.obj()
                .emit_by_name::<()>("zoom-changed", &[&target_zoom]);
            return;
        }
        self.zoom_anim.set(Some(ZoomAnimState {
            start_zoom,
            target_zoom,
            start_pan,
            target_pan,
            start_us: None,
            duration_us: 150_000,
        }));
        let id = self.obj().add_tick_callback(|widget, clock| {
            let Some(canvas) = widget.downcast_ref::<LpDrawCanvas>() else {
                return glib::ControlFlow::Break;
            };
            let imp = canvas.imp();
            let Some(mut state) = imp.zoom_anim.get() else {
                let _ = imp.zoom_anim_tick.borrow_mut().take();
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let start_us = *state.start_us.get_or_insert(now);
            let t = ((now - start_us).max(0) as f64 / state.duration_us as f64).clamp(0.0, 1.0);
            if t >= 1.0 {
                imp.zoom_anim.set(None);
                let _ = imp.zoom_anim_tick.borrow_mut().take();
                imp.zoom.set(state.target_zoom);
                imp.pan.set(state.target_pan);
                canvas.queue_draw();
                canvas.emit_by_name::<()>("zoom-changed", &[&state.target_zoom]);
                return glib::ControlFlow::Break;
            }
            let eased = 1.0 - (1.0 - t).powi(3);
            let z = (state.start_zoom * (state.target_zoom / state.start_zoom).powf(eased))
                .clamp(MIN_ZOOM, MAX_ZOOM);
            let raw_pan = (
                state.start_pan.0 + (state.target_pan.0 - state.start_pan.0) * eased,
                state.start_pan.1 + (state.target_pan.1 - state.start_pan.1) * eased,
            );
            let p = imp.clamp_pan(raw_pan, z);
            imp.zoom_anim.set(Some(state));
            imp.zoom.set(z);
            imp.pan.set(p);
            canvas.queue_draw();
            canvas.emit_by_name::<()>("zoom-changed", &[&z]);
            glib::ControlFlow::Continue
        });
        self.zoom_anim_tick.replace(Some(id));
    }

    pub(super) fn handle_scroll_input(
        &self,
        unit: gdk::ScrollUnit,
        ctrl: bool,
        dx: f64,
        dy: f64,
    ) -> glib::Propagation {
        self.cancel_zoom_animation();
        if ctrl {
            if dy != 0.0 && dy.is_finite() {
                let (anchor_x, anchor_y) = self
                    .pointer_pos
                    .get()
                    .unwrap_or((self.obj().width() as f64 / 2., self.obj().height() as f64 / 2.));
                let factor = match unit {
                    gdk::ScrollUnit::Surface => 1.005_f64.powf(-dy.clamp(-200.0, 200.0)),
                    _ => 1.20_f64.powf(-dy.clamp(-10.0, 10.0)),
                };
                let current = self.zoom.get();
                self.set_zoom_at(current * factor, anchor_x, anchor_y);
            }
        } else if dx.is_finite() && dy.is_finite() {
            let (step_x, step_y) = match unit {
                gdk::ScrollUnit::Surface => (-dx, -dy),
                _ => (-dx * 48.0, -dy * 48.0),
            };
            let cur_pan = self.pan.get();
            let new_pan =
                self.clamp_pan((cur_pan.0 + step_x, cur_pan.1 + step_y), self.zoom.get());
            if new_pan != cur_pan {
                self.pan.set(new_pan);
                self.obj().queue_draw();
            }
        }
        glib::Propagation::Stop
    }

    fn apply_pinch_scale(
        &self,
        start_zoom: f64,
        anchor_img: (f64, f64),
        live_center_widget: (f64, f64),
        scale_delta: f64,
    ) {
        if !scale_delta.is_finite() || scale_delta <= 0.0 || !start_zoom.is_finite() {
            return;
        }
        let Some((iw, ih)) = self.image_size() else {
            return;
        };
        let vw = self.obj().width() as f64;
        let vh = self.obj().height() as f64;
        if iw < 1.0 || ih < 1.0 || vw < 1.0 || vh < 1.0 {
            return;
        }
        self.cancel_zoom_animation();
        self.clear_preserved_view();
        let base_scale = (vw / iw).min(vh / ih);
        let new_zoom = (start_zoom * scale_delta).clamp(MIN_ZOOM, MAX_ZOOM);
        let new_scale = base_scale * new_zoom;
        let raw_pan = (
            live_center_widget.0 - (vw - iw * new_scale) * 0.5 - anchor_img.0 * new_scale,
            live_center_widget.1 - (vh - ih * new_scale) * 0.5 - anchor_img.1 * new_scale,
        );
        let clamped_pan = self.clamp_pan_for_size(raw_pan, new_zoom, vw, vh);
        self.zoom.set(new_zoom);
        self.pan.set(clamped_pan);
        self.obj().queue_draw();
        self.obj().emit_by_name::<()>("zoom-changed", &[&new_zoom]);
    }

    pub(super) fn handle_hand_double_click(&self, x: f64, y: f64) -> bool {
        if self.tool.get() != DrawTool::Hand || self.image_size().is_none() {
            return false;
        }
        if (self.zoom.get() - 1.0).abs() < 0.05
            && let Some(target_zoom) = self.actual_pixels_zoom_for_factor(1.0)
            && let Some((z, pan)) = self.zoom_target_at(target_zoom, x, y)
        {
            self.animate_zoom_to(z, pan);
            return true;
        }
        self.obj().zoom_reset_animated();
        true
    }

    fn minimap_layout(&self, vw: f64, vh: f64) -> Option<MinimapLayout> {
        if vw < 320.0 || vh < 240.0 || self.crop_state.borrow().is_some() {
            return None;
        }
        if !self.minimap_dragging.get()
            && (self.stroke.borrow().is_some() || self.preview.borrow().is_some())
        {
            return None;
        }
        let (scale, _, _) = self.fit()?;
        let (iw, ih) = self.image_size()?;
        if iw < 1.0 || ih < 1.0 {
            return None;
        }
        if iw * scale <= vw + 2.0 && ih * scale <= vh + 2.0 {
            return None;
        }
        let s = (136.0 / iw).min(96.0 / ih);
        let tw = (iw * s).clamp(28.0, 136.0).round();
        let th = (ih * s).clamp(28.0, 96.0).round();
        let pad = 6.0;
        let margin = 12.0;
        let cw = tw + pad * 2.0;
        let ch = th + pad * 2.0;
        let cx = vw - margin - cw;
        let cy = vh - margin - ch;
        Some(MinimapLayout {
            card: (cx, cy, cw, ch),
            thumb: (cx + pad, cy + pad, tw, th),
            image_size: (iw, ih),
        })
    }

    fn ensure_minimap_thumb(&self) -> Option<gdk::Texture> {
        let rev = self.minimap_revision.get();
        let defer_rebuild = self.object_drag_orig.get().is_some()
            || self.object_resize_orig.borrow().is_some()
            || self.object_endpoint_orig.borrow().is_some()
            || self.layer_move_orig.get().is_some()
            || self.layer_resize_orig.borrow().is_some()
            || self.floating_resize_orig.borrow().is_some();
        if let Some((cached_rev, ref tex)) = *self.minimap_thumb.borrow()
            && (cached_rev == rev || defer_rebuild)
        {
            return Some(tex.clone());
        }
        let full = self.layers.borrow_mut().as_mut()?.composite_full()?;
        full.flush();
        let fw = full.width();
        let fh = full.height();
        if fw < 1 || fh < 1 {
            return None;
        }
        let s = (272.0 / fw as f64).min(192.0 / fh as f64).min(1.0);
        let tw = ((fw as f64 * s).round() as i32).max(1);
        let th = ((fh as f64 * s).round() as i32).max(1);
        let mut dst = cairo::ImageSurface::create(cairo::Format::ARgb32, tw, th).ok()?;
        {
            let cr = cairo::Context::new(&dst).ok()?;
            cr.scale(tw as f64 / fw as f64, th as f64 / fh as f64);
            cr.set_source_surface(&full, 0.0, 0.0).ok()?;
            cr.source().set_filter(cairo::Filter::Bilinear);
            let _ = cr.paint();
        }
        dst.flush();
        let tex: gdk::Texture = build_memory_texture_from_surface(&mut dst)?.upcast();
        *self.minimap_thumb.borrow_mut() = Some((rev, tex.clone()));
        Some(tex)
    }

    fn snapshot_minimap(
        &self,
        snapshot: &gtk::Snapshot,
        vw: f64,
        vh: f64,
        (scale, ox, oy): (f64, f64, f64),
    ) {
        let Some(layout) = self.minimap_layout(vw, vh) else {
            return;
        };
        let Some(tex) = self.ensure_minimap_thumb() else {
            return;
        };
        let card_rect = graphene::Rect::new(
            layout.card.0 as f32,
            layout.card.1 as f32,
            layout.card.2 as f32,
            layout.card.3 as f32,
        );
        let card_rounded = gsk::RoundedRect::from_rect(card_rect, 8.0);
        snapshot.append_outset_shadow(
            &card_rounded,
            &gdk::RGBA::new(0.0, 0.0, 0.0, 0.35),
            0.0,
            2.0,
            0.0,
            8.0,
        );
        snapshot.push_rounded_clip(&card_rounded);
        snapshot.append_color(&gdk::RGBA::new(0.078, 0.078, 0.094, 0.78), &card_rect);
        let thumb_rect = graphene::Rect::new(
            layout.thumb.0 as f32,
            layout.thumb.1 as f32,
            layout.thumb.2 as f32,
            layout.thumb.3 as f32,
        );
        snapshot.append_scaled_texture(&tex, gsk::ScalingFilter::Linear, &thumb_rect);
        let (iw, ih) = layout.image_size;
        let vx0 = ((-ox) / scale).clamp(0.0, iw);
        let vy0 = ((-oy) / scale).clamp(0.0, ih);
        let vx1 = ((vw - ox) / scale).clamp(0.0, iw);
        let vy1 = ((vh - oy) / scale).clamp(0.0, ih);
        if vx1 > vx0 && vy1 > vy0 {
            let sx = layout.thumb.2 / iw;
            let sy = layout.thumb.3 / ih;
            let ind_rect = graphene::Rect::new(
                (layout.thumb.0 + vx0 * sx) as f32,
                (layout.thumb.1 + vy0 * sy) as f32,
                ((vx1 - vx0) * sx).max(2.0) as f32,
                ((vy1 - vy0) * sy).max(2.0) as f32,
            );
            snapshot.append_color(&gdk::RGBA::new(0.208, 0.518, 0.894, 0.20), &ind_rect);
            snapshot.append_border(
                &gsk::RoundedRect::from_rect(ind_rect, 0.0),
                &[1.5; 4],
                &[gdk::RGBA::new(0.208, 0.518, 0.894, 0.95); 4],
            );
        }
        snapshot.pop();
        snapshot.append_border(
            &card_rounded,
            &[1.0; 4],
            &[gdk::RGBA::new(1.0, 1.0, 1.0, 0.22); 4],
        );
    }

    fn pan_to_minimap_point(&self, wx: f64, wy: f64, layout: MinimapLayout) {
        let tx = ((wx - layout.thumb.0) / layout.thumb.2).clamp(0.0, 1.0);
        let ty = ((wy - layout.thumb.1) / layout.thumb.3).clamp(0.0, 1.0);
        let img_x = tx * layout.image_size.0;
        let img_y = ty * layout.image_size.1;
        let Some((scale, _, _)) = self.fit() else {
            return;
        };
        let raw_pan = (
            (layout.image_size.0 * 0.5 - img_x) * scale,
            (layout.image_size.1 * 0.5 - img_y) * scale,
        );
        let new_pan = self.clamp_pan(raw_pan, self.zoom.get());
        self.pan.set(new_pan);
        self.obj().queue_draw();
    }

    fn apply_pending_initial_view_for_size(&self, vw: f64, vh: f64) -> bool {
        if vw < 1.0 || vh < 1.0 {
            return false;
        }
        let Some((iw, ih)) = self.image_size() else {
            return false;
        };
        if iw < 1.0 || ih < 1.0 {
            return false;
        }
        let base_scale = (vw / iw).min(vh / ih);
        if !base_scale.is_finite() || base_scale <= 0.0 {
            return false;
        }
        let Some(view) = self.pending_initial_view.take() else {
            return false;
        };
        let anchor_win = self.pending_anchor_in_window.take();
        let target_zoom = (view.logical_scale / base_scale).clamp(MIN_ZOOM, MAX_ZOOM);
        let actual_scale = base_scale * target_zoom;
        let raw_pan =
            self.compute_anchored_pan(view, anchor_win, (iw, ih), (vw, vh), actual_scale);
        let clamped_pan = self.clamp_pan_for_size(raw_pan, target_zoom, vw, vh);
        self.zoom.set(target_zoom);
        self.pan.set(clamped_pan);
        self.preserve_scale_until_user_zoom
            .set(Some(view.logical_scale));
        self.obj()
            .emit_by_name::<()>("zoom-changed", &[&target_zoom]);
        self.obj().queue_draw();
        true
    }

    fn clamp_pan(&self, pan: (f64, f64), zoom: f64) -> (f64, f64) {
        self.clamp_pan_for_size(pan, zoom, self.obj().width() as f64, self.obj().height() as f64)
    }

    fn clamp_pan_for_size(&self, pan: (f64, f64), zoom: f64, widget_width: f64, widget_height: f64) -> (f64, f64) {
        let Some((image_width, image_height)) = self.image_size() else {
            return (0.0, 0.0);
        };
        if image_width < 1. || image_height < 1. || widget_width < 1. || widget_height < 1. {
            return (0.0, 0.0);
        }

        let base_scale = (widget_width / image_width).min(widget_height / image_height);
        let scale = base_scale * zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let disp_w = image_width * scale;
        let disp_h = image_height * scale;

        let keep_x = (disp_w * 0.25).clamp(1.0, 96.0).min(widget_width * 0.25);
        let keep_y = (disp_h * 0.25).clamp(1.0, 96.0).min(widget_height * 0.25);
        let max_pan_x = ((widget_width + disp_w) * 0.5 - keep_x).max(0.0);
        let max_pan_y = ((widget_height + disp_h) * 0.5 - keep_y).max(0.0);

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

        self.clear_preserved_view();
        let old_zoom = self.zoom.get();
        let clamped = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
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
        self.clear_preserved_view();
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

    /// Remember the pixels the next edit on the active layer is about to touch.
    /// `dirty` is in canvas coordinates.
    fn push_undo(&self, dirty: Dirty) -> bool {
        let mut slot = self.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return false;
        };
        let layer_idx = stack.active_index;
        let Some(layer) = stack.layers.get_mut(layer_idx) else {
            return false;
        };
        let local_dirty = match dirty {
            Dirty::All => Dirty::All,
            Dirty::Rect(x0, y0, x1, y1) => {
                let ox = layer.offset_x as f64;
                let oy = layer.offset_y as f64;
                Dirty::Rect(x0 - ox, y0 - oy, x1 - ox, y1 - oy)
            }
        };
        let tiled = TiledUndoSnapshot::capture(&mut layer.surface, local_dirty);
        drop(slot);

        self.push_undo_pixels(layer_idx, UndoPixels::Tiles(tiled));
        true
    }

    fn push_undo_for_layer(&self, layer_idx: usize, local_dirty: Dirty) -> bool {
        let mut slot = self.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return false;
        };
        let Some(layer) = stack.layers.get_mut(layer_idx) else {
            return false;
        };
        let tiled = TiledUndoSnapshot::capture(&mut layer.surface, local_dirty);
        drop(slot);
        self.push_undo_pixels(layer_idx, UndoPixels::Tiles(tiled));
        true
    }

    fn push_undo_all(&self) -> bool {
        self.push_undo(Dirty::All)
    }

    fn push_undo_pixels(&self, layer_index: usize, pixels: UndoPixels) {
        self.history
            .borrow_mut()
            .push_action(UndoAction::Pixels { layer_index, pixels }, None);
    }

    pub(super) fn mark_changed(&self) {
        self.changed.set(true);
        self.bump_generation();
        self.obj().queue_draw();
        self.obj().emit_by_name::<()>("changed", &[]);
        self.obj().emit_by_name::<()>("undo-redo-changed", &[]);
    }

    fn hit_compare_handle(&self, x: f64, y: f64) -> bool {
        let mode = self.compare_mode.get();
        if !matches!(mode, CompareMode::VerticalSplit | CompareMode::HorizontalSplit)
            || self.original_surface.borrow().is_none()
        {
            return false;
        }
        let Some((scale, offset_x, offset_y)) = self.fit() else {
            return false;
        };
        let Some((iw, ih)) = self.image_size() else {
            return false;
        };
        let disp_w = iw * scale;
        let disp_h = ih * scale;
        let split = self.compare_split.get().clamp(0.0, 1.0);
        match mode {
            CompareMode::VerticalSplit => {
                let sx = offset_x + disp_w * split;
                (x - sx).abs() <= 12.0 && y >= offset_y && y <= offset_y + disp_h
            }
            CompareMode::HorizontalSplit => {
                let sy = offset_y + disp_h * split;
                (y - sy).abs() <= 12.0 && x >= offset_x && x <= offset_x + disp_w
            }
            _ => false,
        }
    }

    pub(super) fn handle_click(&self, x: f64, y: f64) {
        if self.active_text.borrow().is_none() {
            self.obj().grab_focus();
        }
        if self.suppress_click.take() {
            return;
        }
        if self.space_pan_active.get() {
            return;
        }
        if let Some(layout) =
            self.minimap_layout(self.obj().width() as f64, self.obj().height() as f64)
            && point_in_minimap_card((x, y), layout.card)
        {
            return;
        }

        let tool = self.tool.get();
        let Some((image_x, image_y)) = self.widget_to_image(x, y) else {
            return;
        };

        match tool {
            DrawTool::Pencil | DrawTool::Brush | DrawTool::Highlight => {
                if !self.point_in_selection(image_x, image_y) || !self.active_layer_editable() {
                    return;
                }
                // A single dab is a one-point Stroke, not a raster write. No flatten:
                // this tool no longer touches `layer.surface` directly, so the layer's
                // existing objects must survive a click.
                let points = [(image_x, image_y)];
                self.commit_stroke_points(tool, &points);
            }
            DrawTool::Eraser => {
                if !self.point_in_selection(image_x, image_y) || !self.active_layer_editable() {
                    return;
                }
                // Eraser stays raster: it composites with `Operator::Clear`, so its
                // result depends on what was underneath and cannot be replayed from a
                // point list. Flatten first for the same reason as before.
                self.flatten_for_raster_edit();
                let dirty = Dirty::for_stroke(
                    tool,
                    self.line_width.get(),
                    (image_x, image_y),
                    (image_x, image_y),
                );
                if self.push_undo(dirty) {
                    self.draw_dot_direct(tool, image_x, image_y);
                    self.invalidate_display_dirty(dirty);
                    self.mark_changed();
                }
            }
            DrawTool::Bucket => {
                if !self.point_in_selection(image_x, image_y) || !self.active_layer_editable() {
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
                if self.selection.borrow_mut().take().is_some() {
                    self.obj().queue_draw();
                    self.obj().emit_by_name::<()>("selection-changed", &[]);
                }
            }
            DrawTool::Clone => {
                if self.click_alt_pressed.get() || self.clone_state.borrow().source_origin.is_none()
                {
                    self.clone_state.borrow_mut().set_source(image_x, image_y);
                    self.obj().queue_draw();
                    return;
                }
                if !self.point_in_selection(image_x, image_y) || !self.active_layer_editable() {
                    return;
                }
                self.dab_clone_single_click(image_x, image_y);
            }
            DrawTool::Callout => {
                if !self.active_layer_editable() {
                    return;
                }
                let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
                let hit_existing = self
                    .active_callout
                    .borrow()
                    .as_ref()
                    .is_some_and(|c| hit_test_callout(c, (image_x, image_y), scale).is_some());
                if hit_existing {
                    return;
                }
                if self.active_callout.borrow().is_some() {
                    self.obj().commit_active_callout();
                } else {
                    let callout = self.default_callout_at(image_x, image_y, (180.0, 90.0));
                    *self.active_callout.borrow_mut() = Some(callout);
                    self.obj().queue_draw();
                    self.obj().emit_by_name::<()>("changed", &[]);
                }
            }
            DrawTool::Move
            | DrawTool::Hand
            | DrawTool::Line
            | DrawTool::Arrow
            | DrawTool::Rectangle
            | DrawTool::RoundedRectangle
            | DrawTool::Ellipse
            | DrawTool::Crop
            | DrawTool::Redact => {}
        }
    }

    fn default_callout_at(&self, x: f64, y: f64, size: (f64, f64)) -> CalloutState {
        let (img_w, img_h) = self.image_size().unwrap_or((1000.0, 1000.0));
        let w = size.0.min(img_w.max(24.0));
        let h = size.1.min(img_h.max(24.0));
        let bx0 = x.clamp(0.0, (img_w - w).max(0.0));
        let by0 = y.clamp(0.0, (img_h - h).max(0.0));
        let bx1 = bx0 + w;
        let by1 = by0 + h;
        let tip_x = (bx0 + w * 0.25).clamp(0.0, img_w);
        let tip_y = (by1 + 40.0).clamp(0.0, img_h);

        let mut callout = CalloutState::new(
            (bx0, by0, bx1, by1),
            (tip_x, tip_y),
            *self.fill_color.borrow(),
            *self.color.borrow(),
            self.line_width.get(),
        );
        let (family, font_size, _, _, _) = self.text_style_defaults.borrow().clone();
        callout.font_family = family;
        callout.font_size = font_size;
        callout.text_align = self.text_box_style.borrow().align;
        callout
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
        let (_, (min_x, min_y, max_x, max_y), _) = self.get_or_build_text_layout(at, image_width);
        let pad = 18.0 / scale.max(1e-3);
        image_x >= min_x - pad
            && image_x <= max_x + pad
            && image_y >= min_y - pad
            && image_y <= max_y + pad
    }

    pub(super) fn restore_cursor(&self) {
        let cursor = if self.is_panning.get() || self.is_middle_panning.get() {
            "grabbing"
        } else if self.space_pan_active.get() {
            "grab"
        } else {
            tool_cursor(self.tool.get())
        };
        self.obj().set_cursor_from_name(Some(cursor));
    }

    pub(super) fn handle_drag_begin(&self, x: f64, y: f64) {
        if self.hit_compare_handle(x, y) {
            self.compare_dragging.set(true);
            return;
        }
        if self.active_text.borrow().is_none() {
            self.obj().grab_focus();
        }
        if let Some(layout) =
            self.minimap_layout(self.obj().width() as f64, self.obj().height() as f64)
            && point_in_minimap_card((x, y), layout.card)
        {
            self.cancel_zoom_animation();
            self.minimap_dragging.set(true);
            self.minimap_drag_start.set((x, y));
            self.pan_to_minimap_point(x, y, layout);
            self.obj().set_cursor_from_name(Some("grabbing"));
            return;
        }
        if self.space_pan_active.get() || self.tool.get() == DrawTool::Hand {
            if self.image_size().is_some() {
                self.cancel_zoom_animation();
                self.pan_drag_start.set(self.pan.get());
                self.is_panning.set(true);
                self.obj().set_cursor_from_name(Some("grabbing"));
            }
            return;
        }

        let tool = self.tool.get();
        let active_text = self.active_text.borrow().clone();
        if let Some(at) = active_text
            && let Some((scale, ox, oy)) = self.fit()
        {
            let raw_ix = (x - ox) / scale;
            let raw_iy = (y - oy) / scale;
            let image_width = self.image_size().map(|(w, _)| w).unwrap_or(1000.);
            let (_, bounds, state) = self.get_or_build_text_layout(&at, image_width);
            if matches!(
                hit_test_text_box_handle(&state, bounds, (raw_ix, raw_iy), scale),
                Some(TextBoxHandle::ResizeWidth)
            ) {
                let orig_w = state.box_width.unwrap_or((bounds.2 - at.x).max(64.0));
                self.text_box_drag_handle
                    .set(Some(TextBoxHandle::ResizeWidth));
                self.text_box_drag_orig_width.set(orig_w);
                self.text_drag_start.set(Some((at.x, at.y)));
                self.obj().set_cursor_from_name(Some("ew-resize"));
                return;
            }
            if (tool == DrawTool::Text && self.widget_to_image(x, y).is_some())
                || self.active_text_hit(raw_ix, raw_iy, scale)
            {
                self.text_box_drag_handle.set(Some(TextBoxHandle::Move));
                self.text_drag_start.set(Some((at.x, at.y)));
                self.obj().set_cursor_from_name(Some("grabbing"));
                return;
            }
        }
        let image_pt = if tool == DrawTool::Move {
            self.fit().and_then(|(s, ox, oy)| {
                self.image_size().map(|_| ((x - ox) / s, (y - oy) / s))
            })
        } else {
            self.widget_to_image(x, y).or_else(|| {
                if (tool.is_shape()
                    || matches!(tool, DrawTool::Redact | DrawTool::Crop | DrawTool::Callout))
                    && self.fit().is_some()
                {
                    self.clamped_image_point(x, y)
                } else {
                    None
                }
            })
        };
        let Some((image_x, image_y)) = image_pt else {
            return;
        };

        if tool == DrawTool::Crop {
            self.ensure_crop_state();
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let handle_r = 10.0 / scale.max(1e-3);
            let mut crop_slot = self.crop_state.borrow_mut();
            if let Some(crop) = crop_slot.as_mut() {
                if let Some(handle) = crop.hit_test(image_x, image_y, handle_r) {
                    crop.active_handle = Some(handle);
                    self.crop_drag_start.set(Some((image_x, image_y)));
                    self.crop_drag_orig_rect.set(Some(crop.rect));
                    let cursor = match handle {
                        CropHandle::TopLeft | CropHandle::BottomRight => "nwse-resize",
                        CropHandle::TopRight | CropHandle::BottomLeft => "nesw-resize",
                        CropHandle::Top | CropHandle::Bottom => "ns-resize",
                        CropHandle::Left | CropHandle::Right => "ew-resize",
                        CropHandle::Move => "move",
                    };
                    self.obj().set_cursor_from_name(Some(cursor));
                } else {
                    crop.rect = (image_x, image_y, 8.0, 8.0);
                    crop.active_handle = Some(CropHandle::BottomRight);
                    self.crop_drag_start.set(Some((image_x, image_y)));
                    self.crop_drag_orig_rect.set(Some(crop.rect));
                    self.obj().set_cursor_from_name(Some("nwse-resize"));
                }
            }
            self.obj().queue_draw();
            return;
        }

        if tool == DrawTool::Callout {
            if !self.active_layer_editable() {
                return;
            }
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let existing_hit = self
                .active_callout
                .borrow()
                .as_ref()
                .and_then(|c| hit_test_callout(c, (image_x, image_y), scale).map(|h| (c.clone(), h)));
            if let Some((orig, handle)) = existing_hit {
                let cursor = match handle {
                    CalloutHandle::TailTip => "crosshair",
                    CalloutHandle::Move => "grabbing",
                    CalloutHandle::Resize(sel_h) => sel_h.cursor_name(),
                };
                *self.callout_drag_orig.borrow_mut() = Some(CalloutDragOrig { orig, handle });
                self.obj().set_cursor_from_name(Some(cursor));
                return;
            }
            if self.active_callout.borrow().is_some() {
                self.obj().commit_active_callout();
            }
            self.callout_creating_start.set(Some((image_x, image_y)));
            let callout = self.default_callout_at(image_x, image_y, (4.0, 4.0));
            *self.active_callout.borrow_mut() = Some(callout);
            self.obj().queue_draw();
            self.obj().emit_by_name::<()>("changed", &[]);
            return;
        }

        if tool == DrawTool::Select {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            if self.active_callout.borrow().is_some() {
                let existing_hit = self
                    .active_callout
                    .borrow()
                    .as_ref()
                    .and_then(|c| hit_test_callout(c, (image_x, image_y), scale).map(|h| (c.clone(), h)));
                if let Some((orig, handle)) = existing_hit {
                    let cursor = match handle {
                        CalloutHandle::TailTip => "crosshair",
                        CalloutHandle::Move => "grabbing",
                        CalloutHandle::Resize(sel_h) => sel_h.cursor_name(),
                    };
                    *self.callout_drag_orig.borrow_mut() = Some(CalloutDragOrig { orig, handle });
                    self.obj().set_cursor_from_name(Some(cursor));
                    return;
                }
                let _ = self.obj().commit_active_callout();
            }
            let float_rect = self.floating_selection.borrow().as_ref().map(|f| {
                (
                    f.current_pos.0,
                    f.current_pos.1,
                    f.current_pos.0 + f.width,
                    f.current_pos.1 + f.height,
                )
            });
            if let Some(rect) = float_rect
                && let Some(handle) = hit_test_selection_handle(rect, (image_x, image_y), scale)
            {
                let orig_surf = self
                    .floating_selection
                    .borrow_mut()
                    .as_mut()
                    .and_then(|f| clone_surface(&mut f.surface));
                if let Some(orig_surf) = orig_surf {
                    *self.floating_resize_orig.borrow_mut() =
                        Some((orig_surf, rect, handle, (image_x, image_y)));
                    self.obj().set_cursor_from_name(Some(handle.cursor_name()));
                    return;
                }
            }
            if float_rect.is_none()
                && let Some(sel) = *self.selection.borrow()
                && let Some(handle) = hit_test_selection_handle(sel, (image_x, image_y), scale)
                && handle != SelectionHandle::Move
            {
                self.selection_resize_orig
                    .set(Some((sel, handle, (image_x, image_y))));
                self.obj().set_cursor_from_name(Some(handle.cursor_name()));
                return;
            }

            // Object RESIZE handles come after both marquee handle blocks, so a
            // marquee handle that shares a position still wins, but before the object
            // body hit-test, so a handle on the object's own edge is not swallowed by
            // the "pick the object" region underneath it.
            //
            // `active_object_bounds` is already in canvas coordinates (layer-local plus
            // the layer offset), which is the same space the pointer is in, so no
            // conversion is needed here. The already-picked object is reused: the user
            // must not have to click the body again before a handle becomes live.
            if self.try_begin_active_object_endpoint(image_x, image_y, scale)
                || self.try_begin_active_object_resize(image_x, image_y, scale)
            {
                return;
            }

            // Objects come AFTER both handle blocks on purpose: a visible affordance
            // (the 8 marquee handles) must keep beating an invisible region (the
            // interior of an object under it). A miss here falls through so the drag
            // still starts a marquee, exactly as before.
            if let Some((idx, local)) = self.hit_test_active_object((image_x, image_y)) {
                self.set_active_object(Some(idx));
                self.object_drag_orig.set(Some((idx, (0.0, 0.0))));
                let _ = local;
                self.obj().set_cursor_from_name(Some("grabbing"));
                self.obj().queue_draw();
                return;
            }

            // A miss on an object clears the object selection, so Delete cannot act
            // on an object the user is no longer pointing at.
            self.set_active_object(None);
        }

        if tool == DrawTool::Move {
            if self.floating_selection.borrow().is_some() {
                let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
                let float_rect = self.floating_selection.borrow().as_ref().map(|f| {
                    (
                        f.current_pos.0,
                        f.current_pos.1,
                        f.current_pos.0 + f.width,
                        f.current_pos.1 + f.height,
                    )
                });
                if let Some(rect) = float_rect
                    && let Some(handle) = hit_test_selection_handle(rect, (image_x, image_y), scale)
                {
                    let orig_surf = self
                        .floating_selection
                        .borrow_mut()
                        .as_mut()
                        .and_then(|f| clone_surface(&mut f.surface));
                    if let Some(orig_surf) = orig_surf {
                        *self.floating_resize_orig.borrow_mut() =
                            Some((orig_surf, rect, handle, (image_x, image_y)));
                        self.obj().set_cursor_from_name(Some(handle.cursor_name()));
                        return;
                    }
                }
            }
            if let Some((sx0, sy0, sx1, sy1)) = *self.selection.borrow()
                && self.active_layer_editable()
            {
                let norm = normalized_selection((sx0, sy0, sx1, sy1));
                if let Some((scale, _, _)) = self.fit()
                    && let Some(handle) =
                        hit_test_selection_handle(norm, (image_x, image_y), scale)
                    && handle != SelectionHandle::Move
                    && self.lift_selection_rect((sx0, sy0, sx1, sy1))
                {
                    let orig_data = self
                        .floating_selection
                        .borrow_mut()
                        .as_mut()
                        .and_then(|f| {
                            let rect = (
                                f.current_pos.0,
                                f.current_pos.1,
                                f.current_pos.0 + f.width,
                                f.current_pos.1 + f.height,
                            );
                            clone_surface(&mut f.surface).map(|s| (s, rect))
                        });
                    if let Some((orig_surf, rect)) = orig_data {
                        *self.floating_resize_orig.borrow_mut() =
                            Some((orig_surf, rect, handle, (image_x, image_y)));
                        self.obj().set_cursor_from_name(Some(handle.cursor_name()));
                        return;
                    }
                }

                let (x0, y0, x1, y1) = norm;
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
                    self.pending_move.set(Some((x0, y0, w, h)));
                    return;
                }
            }

            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            if self.try_begin_active_object_endpoint(image_x, image_y, scale)
                || self.try_begin_active_object_resize(image_x, image_y, scale)
            {
                return;
            }
            if let Some((hit_layer, obj_idx)) = self.hit_test_object_for_move((image_x, image_y)) {
                let current_active = self.layers.borrow().as_ref().map(|s| s.active_index);
                if current_active != Some(hit_layer) {
                    self.obj().select_layer(hit_layer);
                }
                if self.layers.borrow().as_ref().map(|s| s.active_index) == Some(hit_layer) {
                    self.set_active_object(Some(obj_idx));
                    self.object_drag_orig.set(Some((obj_idx, (0.0, 0.0))));
                    self.obj().set_cursor_from_name(Some("grabbing"));
                    self.obj().queue_draw();
                    return;
                }
            }
            self.set_active_object(None);

            // Free-transform 8-handle resize if transform box is shown
            if let Some(rect) = self.active_layer_transform_box_rect()
                && let Some((scale, _, _)) = self.fit()
                && let Some(handle) = hit_test_selection_handle(rect, (image_x, image_y), scale)
                && handle != SelectionHandle::Move
            {
                let captured = {
                    let mut slot = self.layers.borrow_mut();
                    slot.as_mut().and_then(|stack| {
                        let idx = stack.active_index;
                        let pre_stack = stack.clone_stack()?;
                        let layer = stack.layers.get_mut(idx)?;
                        if layer.locked {
                            return None;
                        }
                        let orig_surf = clone_surface(&mut layer.surface)?;
                        Some((idx, pre_stack, orig_surf))
                    })
                };
                if let Some((idx, pre_stack, orig_surf)) = captured {
                    *self.layer_resize_orig.borrow_mut() =
                        Some((idx, pre_stack, rect, handle, orig_surf));
                    self.obj().set_cursor_from_name(Some(handle.cursor_name()));
                    return;
                }
            }

            // Photoshop Auto-Select layer under cursor (only when visible & unlocked)
            //
            // Route through the guarded `select_layer` wrapper instead of touching
            // the stack directly: this is the one path that bypasses
            // `mutate_layers`, so switching layers here under an armed preview
            // would move `active_index` and silently re-target the user's grade
            // onto a layer they never previewed. The wrapper emits
            // `layers-changed` itself, so there is no emit here.
            let hit_layer = if self.auto_select_layer.get()
                && let Some((iw, ih)) = self.image_size()
                && image_x >= 0.0
                && image_y >= 0.0
                && image_x < iw
                && image_y < ih
            {
                let mut slot = self.layers.borrow_mut();
                slot.as_mut()
                    .and_then(|stack| stack.hit_test_layer(image_x, image_y))
            } else {
                None
            };
            if let Some(hit_idx) = hit_layer {
                self.obj().select_layer(hit_idx);
            }

            let layer_drag = {
                let slot = self.layers.borrow();
                slot.as_ref().and_then(|stack| {
                    let idx = stack.active_index;
                    stack
                        .layers
                        .get(idx)
                        .map(|l| (idx, l.offset_x, l.offset_y, l.locked))
                })
            };
            if let Some((idx, ox, oy, locked)) = layer_drag {
                if locked {
                    self.obj().emit_by_name::<()>("layer-locked-blocked", &[]);
                } else {
                    self.layer_move_orig
                        .set(Some((idx, ox, oy, image_x, image_y)));
                    self.obj().set_cursor_from_name(Some("grabbing"));
                }
            }
            return;
        }

        match tool {
            DrawTool::Pencil | DrawTool::Brush | DrawTool::Highlight => {
                if !self.active_layer_editable() {
                    return;
                }
                // NO FLATTEN. These three are now committed as a `DrawObject::Stroke`
                // that replays this point list, so the drag writes only into
                // `stroke_tiles` and the layer's objects survive the gesture. Eraser,
                // Bucket and Clone DO still flatten, and must: they mutate
                // `layer.surface` in a way no point list can describe (Clear
                // compositing, a seed-pixel flood region, a sampled snapshot).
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

                *self.smooth_stroke.borrow_mut() = SmoothStroke::with_start(image_x, image_y);
                self.draw_tile_smooth_step(tool, &SmoothStep::Dot((image_x, image_y)));
                self.obj().queue_draw();

                self.stroke.replace(Some(Stroke {
                    tool,
                    start_widget: (x, y),
                    last_image: (image_x, image_y),
                    moved: false,
                }));
            }
            DrawTool::Eraser => {
                if !self.active_layer_editable() {
                    return;
                }
                // Flatten before the first erase step, for the same reason as the
                // Pencil arm: the step mutates `layer.surface` in place and a later
                // rebake would discard it.
                self.flatten_for_raster_edit();
                self.stroke_undo.borrow_mut().clear();
                self.stroke_tiles.borrow_mut().take();

                *self.smooth_stroke.borrow_mut() = SmoothStroke::with_start(image_x, image_y);
                self.apply_eraser_smooth_step(&SmoothStep::Dot((image_x, image_y)));

                self.stroke.replace(Some(Stroke {
                    tool,
                    start_widget: (x, y),
                    last_image: (image_x, image_y),
                    moved: false,
                }));
            }
            DrawTool::Clone => {
                if self.drag_alt_pressed.get() || self.clone_state.borrow().source_origin.is_none()
                {
                    self.clone_state.borrow_mut().set_source(image_x, image_y);
                    self.suppress_click.set(true);
                    self.obj().queue_draw();
                    return;
                }
                if !self.active_layer_editable() {
                    return;
                }
                // ORDERING MATTERS: flatten BEFORE sampling the clone source.
                // The snapshot below copies the pixels the user is about to clone
                // FROM. Sampling first and flattening after would capture the
                // pre-flatten surface, which no longer exists a moment later - the
                // cloned content would not match what is on screen, and the paste
                // target would be a surface that a rebake is about to overwrite.
                self.flatten_for_raster_edit();
                let src_snap = {
                    let mut slot = self.layers.borrow_mut();
                    slot.as_mut()
                        .and_then(LayerStack::active_layer_mut)
                        .and_then(|l| clone_surface(&mut l.surface))
                };
                let Some(src_snap) = src_snap else {
                    return;
                };
                *self.clone_source_snapshot.borrow_mut() = Some(src_snap);
                self.stroke_undo.borrow_mut().clear();
                self.stroke_tiles.borrow_mut().take();
                self.clone_state.borrow_mut().begin_stroke(image_x, image_y);

                if self.point_in_selection(image_x, image_y) {
                    self.dab_clone_step((image_x, image_y));
                }

                self.stroke.replace(Some(Stroke {
                    tool,
                    start_widget: (x, y),
                    last_image: (image_x, image_y),
                    moved: false,
                }));
                self.obj().queue_draw();
            }
            DrawTool::Line
            | DrawTool::Arrow
            | DrawTool::Rectangle
            | DrawTool::RoundedRectangle
            | DrawTool::Ellipse
            | DrawTool::Select
            | DrawTool::Redact => {
                if tool != DrawTool::Select && !self.active_layer_editable() {
                    return;
                }
                if matches!(
                    tool,
                    DrawTool::Line
                        | DrawTool::Arrow
                        | DrawTool::Rectangle
                        | DrawTool::RoundedRectangle
                        | DrawTool::Ellipse
                ) && self.try_begin_active_object_interaction(image_x, image_y)
                {
                    return;
                }
                self.preview.replace(Some(Preview {
                    tool,
                    start_widget: (x, y),
                    start_image: (image_x, image_y),
                    current_image: (image_x, image_y),
                }));
                self.obj().queue_draw();
            }
            DrawTool::Bucket
            | DrawTool::Picker
            | DrawTool::Text
            | DrawTool::Move
            | DrawTool::Hand
            | DrawTool::Crop
            | DrawTool::Callout => {}
        }
    }

    pub(super) fn handle_drag_update(&self, offset_x: f64, offset_y: f64, shift: bool) {
        if self.compare_dragging.get() {
            if let Some((scale, ox, oy)) = self.fit()
                && let Some((iw, ih)) = self.image_size()
                && let Some((px, py)) = self.pointer_pos.get()
            {
                let split = match self.compare_mode.get() {
                    CompareMode::VerticalSplit => ((px - ox) / (iw * scale)).clamp(0.0, 1.0),
                    CompareMode::HorizontalSplit => ((py - oy) / (ih * scale)).clamp(0.0, 1.0),
                    _ => return,
                };
                self.compare_split.set(split);
                self.obj().queue_draw();
            }
            return;
        }
        if self.is_panning.get() {
            let start = self.pan_drag_start.get();
            let new_pan =
                self.clamp_pan((start.0 + offset_x, start.1 + offset_y), self.zoom.get());
            self.pan.set(new_pan);
            self.obj().queue_draw();
            return;
        }
        if self.minimap_dragging.get() {
            if let Some(layout) =
                self.minimap_layout(self.obj().width() as f64, self.obj().height() as f64)
            {
                let start = self.minimap_drag_start.get();
                self.pan_to_minimap_point(start.0 + offset_x, start.1 + offset_y, layout);
            }
            return;
        }
        if let Some((idx, original, which, start_img)) =
            self.object_endpoint_orig.borrow().clone()
        {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0).max(1e-6);
            let target = (
                start_img.0 + offset_x / scale,
                start_img.1 + offset_y / scale,
            );
            self.active_object.set(Some(idx));
            if !self.set_active_object_endpoint(idx, &original, which, target, shift) {
                *self.object_endpoint_orig.borrow_mut() = None;
                return;
            }
            self.obj().queue_draw();
            return;
        }
        // Object RESIZE tick. Checked before the translate branch because only one of
        // the two cells is ever live.
        if let Some((idx, original, handle, start_img)) = self.object_resize_orig.borrow().clone() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0).max(1e-6);
            let dx = offset_x / scale;
            let dy = offset_y / scale;
            // `raw_resize_boxes` converts the padded handle delta into a per-edge delta
            // on the object's RAW geometry, so the stroke margin is never scaled. Both
            // boxes are press-time-derived, so this tick cannot compound either; see
            // its doc comment for the measured 0.37/0.74/1.11 px residual it removes.
            let (from, to) = objects::raw_resize_boxes(&original, handle, dx, dy);
            // `from` and `to` are both RAW. The object is reset to the press-time clone
            // before remapping, which is what makes this linear per tick instead of
            // compounding -- see the doc comment on `resize_active_object`.
            let _ = start_img;
            self.active_object.set(Some(idx));
            if !self.resize_active_object(idx, &original, from, to) {
                // The layer went locked or the rebake failed; stop the drag rather than
                // keep issuing mutations that cannot land.
                *self.object_resize_orig.borrow_mut() = None;
                return;
            }
            self.obj().queue_draw();
            return;
        }
        if let Some((obj_idx, applied)) = self.object_drag_orig.get() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0).max(1e-6);
            let target = (offset_x / scale, offset_y / scale);
            let dx = target.0 - applied.0;
            let dy = target.1 - applied.1;
            if dx != 0.0 || dy != 0.0 {
                self.active_object.set(Some(obj_idx));
                if self.drag_active_object(dx, dy) {
                    self.object_drag_orig.set(Some((obj_idx, target)));
                    self.obj().queue_draw();
                }
            }
            return;
        }
        if let Some((start_x, start_y)) = self.text_drag_start.get() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let (img_w, img_h) = self.image_size().unwrap_or((1000., 1000.));
            if self.text_box_drag_handle.get() == Some(TextBoxHandle::ResizeWidth) {
                let orig_w = self.text_box_drag_orig_width.get();
                let font_min = self
                    .active_text
                    .borrow()
                    .as_ref()
                    .map_or(32.0, |at| at.font_size.max(32.0));
                let max_w = (img_w - start_x).max(64.0);
                let new_w = resize_text_box_width(orig_w, offset_x / scale, font_min, max_w);
                self.active_text_box_width.set(Some(new_w));
                if let Some(ref mut at) = *self.active_text.borrow_mut() {
                    at.wrap = true;
                }
                self.text_version.set(self.text_version.get().wrapping_add(1));
                self.obj().queue_draw();
                return;
            }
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
        if let Some(ref drag) = *self.callout_drag_orig.borrow() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let updated =
                drag_callout_handle(&drag.orig, drag.handle, offset_x / scale, offset_y / scale);
            *self.active_callout.borrow_mut() = Some(updated);
            self.obj().queue_draw();
            return;
        }
        if let Some(start_img) = self.callout_creating_start.get() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let (img_w, img_h) = self.image_size().unwrap_or((1000.0, 1000.0));
            let ex = (start_img.0 + offset_x / scale).clamp(0.0, img_w);
            let ey = (start_img.1 + offset_y / scale).clamp(0.0, img_h);
            let rect = normalized_selection((start_img.0, start_img.1, ex, ey));
            let w = (rect.2 - rect.0).max(4.0);
            if let Some(ref mut callout) = *self.active_callout.borrow_mut() {
                callout.bubble_rect = rect;
                callout.tail_tip = (
                    (rect.0 + w * 0.25).clamp(0.0, img_w),
                    (rect.3 + 40.0).clamp(0.0, img_h),
                );
            }
            self.obj().queue_draw();
            return;
        }
        if let Some((sx, sy)) = self.crop_drag_start.get() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let (img_w, img_h) = self.image_size().unwrap_or((1000.0, 1000.0));
            let px = sx + offset_x / scale;
            let py = sy + offset_y / scale;
            if let Some(ref mut crop) = *self.crop_state.borrow_mut() {
                if crop.active_handle == Some(CropHandle::Move)
                    && let Some((ox, oy, ow, oh)) = self.crop_drag_orig_rect.get()
                {
                    let target_cx = ox + ow * 0.5 + (px - sx);
                    let target_cy = oy + oh * 0.5 + (py - sy);
                    crop.drag_to(target_cx, target_cy, img_w, img_h);
                } else {
                    crop.drag_to(px, py, img_w, img_h);
                }
            }
            self.obj().queue_draw();
            return;
        }
        if let Some((orig_surf, orig_rect, handle, _start_img)) =
            self.floating_resize_orig.borrow().as_ref()
        {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let new_rect = resize_selection_bounds(
                *orig_rect,
                *handle,
                offset_x / scale,
                offset_y / scale,
            );
            let nx = new_rect.0.round();
            let ny = new_rect.1.round();
            let tw = (new_rect.2 - new_rect.0).round().max(1.0) as i32;
            let th = (new_rect.3 - new_rect.1).round().max(1.0) as i32;
            let scaled = if *handle == SelectionHandle::Move {
                None
            } else {
                scale_surface_to_bounds(orig_surf, tw, th)
            };
            if let Some(ref mut float) = *self.floating_selection.borrow_mut() {
                float.current_pos = (nx, ny);
                if let Some(s) = scaled {
                    float.surface = s;
                    float.width = tw as f64;
                    float.height = th as f64;
                }
                let final_rect = (nx, ny, nx + float.width, ny + float.height);
                *self.selection.borrow_mut() = Some(final_rect);
            }
            self.obj().queue_draw();
            return;
        }
        if let Some((orig_rect, handle, _start_img)) = self.selection_resize_orig.get() {
            let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
            let (img_w, img_h) = self.image_size().unwrap_or((1000.0, 1000.0));
            let r = resize_selection_bounds(orig_rect, handle, offset_x / scale, offset_y / scale);
            let clamped = (
                r.0.clamp(0.0, img_w),
                r.1.clamp(0.0, img_h),
                r.2.clamp(0.0, img_w),
                r.3.clamp(0.0, img_h),
            );
            *self.selection.borrow_mut() = Some(clamped);
            self.obj().queue_draw();
            return;
        }
        if self.tool.get() == DrawTool::Move {
            if let Some((x0, y0, _w, _h)) = self.pending_move.get()
                && offset_x.hypot(offset_y) > 0.0
            {
                self.pending_move.set(None);
                let sel = self
                    .selection
                    .borrow()
                    .unwrap_or((x0, y0, x0 + _w as f64, y0 + _h as f64));
                let _ = self.lift_selection_rect(sel);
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
            }
            drop(float_slot);

            if let Some((layer_idx, _, orig_rect, handle, ref orig_surf)) =
                *self.layer_resize_orig.borrow()
            {
                let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
                let mut new_rect = resize_selection_bounds(
                    orig_rect,
                    handle,
                    offset_x / scale,
                    offset_y / scale,
                );
                if shift
                    && matches!(
                        handle,
                        SelectionHandle::TopLeft
                            | SelectionHandle::TopRight
                            | SelectionHandle::BottomLeft
                            | SelectionHandle::BottomRight
                    )
                {
                    let orig_w = (orig_rect.2 - orig_rect.0).max(1.0);
                    let orig_h = (orig_rect.3 - orig_rect.1).max(1.0);
                    let aspect = orig_w / orig_h;
                    let cur_w = (new_rect.2 - new_rect.0).max(1.0);
                    let cur_h = (new_rect.3 - new_rect.1).max(1.0);
                    let (adj_w, adj_h) = if cur_w / cur_h > aspect {
                        (cur_w, (cur_w / aspect).max(1.0))
                    } else {
                        ((cur_h * aspect).max(1.0), cur_h)
                    };
                    match handle {
                        SelectionHandle::TopLeft => {
                            new_rect.0 = orig_rect.2 - adj_w;
                            new_rect.1 = orig_rect.3 - adj_h;
                        }
                        SelectionHandle::TopRight => {
                            new_rect.2 = orig_rect.0 + adj_w;
                            new_rect.1 = orig_rect.3 - adj_h;
                        }
                        SelectionHandle::BottomLeft => {
                            new_rect.0 = orig_rect.2 - adj_w;
                            new_rect.3 = orig_rect.1 + adj_h;
                        }
                        SelectionHandle::BottomRight => {
                            new_rect.2 = orig_rect.0 + adj_w;
                            new_rect.3 = orig_rect.1 + adj_h;
                        }
                        _ => {}
                    }
                }
                let nx = new_rect.0.round() as i32;
                let ny = new_rect.1.round() as i32;
                let tw = (new_rect.2 - new_rect.0)
                    .round()
                    .clamp(1.0, MAX_CANVAS_SIDE as f64) as i32;
                let th = (new_rect.3 - new_rect.1)
                    .round()
                    .clamp(1.0, MAX_CANVAS_SIDE as f64) as i32;
                if let Some(scaled) = scale_surface_to_bounds(orig_surf, tw, th)
                    && let Some(stack) = self.layers.borrow_mut().as_mut()
                    && let Some(layer) = stack.layers.get_mut(layer_idx)
                {
                    // Choke point: flattens live objects into the outgoing surface
                    // before swapping, so object geometry cannot be sheared onto
                    // different pixels.
                    layer.replace_surface(scaled);
                    layer.offset_x = nx;
                    layer.offset_y = ny;
                }
                self.invalidate_display_all();
                self.obj().queue_draw();
                return;
            }

            if let Some((layer_idx, orig_ox, orig_oy, _, _)) = self.layer_move_orig.get() {
                let scale = self.fit().map(|(s, _, _)| s).unwrap_or(1.0);
                let mut dx = offset_x / scale;
                let mut dy = offset_y / scale;
                if shift {
                    if dx.abs() >= dy.abs() {
                        dy = 0.0;
                    } else {
                        dx = 0.0;
                    }
                }
                let mut nx = orig_ox + dx.round() as i32;
                let mut ny = orig_oy + dy.round() as i32;
                let mut guide_x = None;
                let mut guide_y = None;

                if let Some(stack) = self.layers.borrow_mut().as_mut()
                    && stack.layers.get(layer_idx).is_some()
                {
                    let cw = stack.width;
                    let ch = stack.height;
                    let lw = stack.layers[layer_idx].surface.width();
                    let lh = stack.layers[layer_idx].surface.height();
                    let snap = (6.0 / scale.max(1e-3)).round().clamp(2.0, 12.0) as i32;

                    let cx_layer = nx + lw / 2;
                    let cy_layer = ny + lh / 2;
                    if (cx_layer - cw / 2).abs() <= snap {
                        nx = (cw - lw) / 2;
                        guide_x = Some(cw as f64 * 0.5);
                    } else if nx.abs() <= snap {
                        nx = 0;
                        guide_x = Some(0.0);
                    } else if ((nx + lw) - cw).abs() <= snap {
                        nx = cw - lw;
                        guide_x = Some(cw as f64);
                    }

                    if (cy_layer - ch / 2).abs() <= snap {
                        ny = (ch - lh) / 2;
                        guide_y = Some(ch as f64 * 0.5);
                    } else if ny.abs() <= snap {
                        ny = 0;
                        guide_y = Some(0.0);
                    } else if ((ny + lh) - ch).abs() <= snap {
                        ny = ch - lh;
                        guide_y = Some(ch as f64);
                    }

                    stack.layers[layer_idx].offset_x = nx;
                    stack.layers[layer_idx].offset_y = ny;
                }
                self.smart_guides.set((guide_x, guide_y));
                self.invalidate_display_all();
                self.obj().queue_draw();
                return;
            }
            return;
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
            if stroke.tool == DrawTool::Clone {
                let radius = (self.line_width.get() * 0.5).max(2.0);
                let spacing = (radius * 0.35).clamp(1.0, 6.0);
                let pts = SmoothStep::Line(stroke.last_image, point).sample_points(spacing);
                for (px, py) in pts {
                    if self.point_in_selection(px, py) {
                        self.dab_clone_step((px, py));
                    }
                }
            } else if self.stroke_tiles.borrow().is_some() {
                let step = self.smooth_stroke.borrow_mut().push_point(point.0, point.1);
                if let Some(step) = step {
                    self.draw_tile_smooth_step(stroke.tool, &step);
                }
            } else {
                let step = self.smooth_stroke.borrow_mut().push_point(point.0, point.1);
                if let Some(step) = step {
                    self.apply_eraser_smooth_step(&step);
                }
            }
            stroke.last_image = point;
            stroke.moved = true;
            self.stroke.replace(Some(stroke));
            self.obj().queue_draw();
        }
    }

    pub(super) fn handle_drag_end(&self, offset_x: f64, offset_y: f64, shift: bool) {
        if self.compare_dragging.take() {
            self.suppress_click.set(true);
            return;
        }
        if self.is_panning.take() {
            self.restore_cursor();
            self.suppress_click.set(true);
            return;
        }
        if self.minimap_dragging.take() {
            self.restore_cursor();
            self.suppress_click.set(true);
            return;
        }
        if self.text_drag_start.take().is_some() {
            self.text_box_drag_handle.set(None);
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            if offset_x.hypot(offset_y) > 1.0 {
                self.suppress_click.set(true);
            }
            return;
        }
        if self.callout_drag_orig.borrow_mut().take().is_some() {
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            if offset_x.hypot(offset_y) > 1.0 {
                self.suppress_click.set(true);
            }
            return;
        }
        if let Some(start_img) = self.callout_creating_start.take() {
            if let Some(ref mut callout) = *self.active_callout.borrow_mut() {
                let (x0, y0, x1, y1) = normalized_selection(callout.bubble_rect);
                if x1 - x0 < 12.0 || y1 - y0 < 12.0 {
                    *callout = self.default_callout_at(start_img.0, start_img.1, (180.0, 90.0));
                }
            }
            self.suppress_click.set(true);
            self.obj().queue_draw();
            return;
        }
        if let Some((idx, original, _which, _start_img)) =
            self.object_endpoint_orig.borrow_mut().take()
        {
            self.restore_cursor();
            self.suppress_click.set(true);
            let entry = {
                let slot = self.layers.borrow();
                let Some(stack) = slot.as_ref() else {
                    return;
                };
                let Some(layer) = stack.layers.get(stack.active_index) else {
                    return;
                };
                let Some(current) = layer.objects.get(idx) else {
                    return;
                };
                if current.line_endpoints() == original.line_endpoints() {
                    None
                } else {
                    let mut before = layer.objects.clone();
                    if let Some(slot_obj) = before.get_mut(idx) {
                        *slot_obj = original;
                    }
                    Some((
                        stack.active_index,
                        before,
                        layer.objects.clone(),
                        layer.base.clone(),
                    ))
                }
            };
            if let Some((layer_index, before, after, base_after)) = entry {
                self.history.borrow_mut().push_action(
                    UndoAction::UndoObjects {
                        layer_index,
                        before,
                        after,
                        base_change: BaseChange(base_after),
                    },
                    None,
                );
                self.mark_changed();
            }
            self.obj().queue_draw();
            return;
        }
        // Object RESIZE end. Checked before the translate branch: the two cells are
        // mutually exclusive, and a resize must not fall into the translate handler.
        if let Some((idx, original, _handle, _start_img)) = self.object_resize_orig.borrow_mut().take()
        {
            self.restore_cursor();
            self.suppress_click.set(true);
            // ONE undo entry for the whole drag. The "before" list is the current list
            // with the ONE resized object restored to its press-time clone — the same
            // shape as the translate handler's inverse-translate, but exact, because a
            // resize is a remap and cannot be inverted by a delta.
            let entry = {
                let slot = self.layers.borrow();
                let Some(stack) = slot.as_ref() else {
                    return;
                };
                let Some(layer) = stack.layers.get(stack.active_index) else {
                    return;
                };
                let Some(current) = layer.objects.get(idx) else {
                    return;
                };
                // No entry at all when the gesture did not actually change anything,
                // e.g. a press on a handle that never moved.
                if current.bounds() == original.bounds() {
                    None
                } else {
                    let mut before = layer.objects.clone();
                    if let Some(slot_obj) = before.get_mut(idx) {
                        *slot_obj = original;
                    }
                    // The base is captured in the SAME borrow that reads the object
                    // list, so no second borrow is added on this hot path.
                    Some((
                        stack.active_index,
                        before,
                        layer.objects.clone(),
                        layer.base.clone(),
                    ))
                }
            };
            if let Some((layer_index, before, after, base_after)) = entry {
                self.history.borrow_mut().push_action(
                    UndoAction::UndoObjects {
                        layer_index,
                        before,
                        after,
                        base_change: BaseChange(base_after),
                    },
                    None,
                );
                self.mark_changed();
            }
            self.obj().queue_draw();
            return;
        }
        if let Some((obj_idx, applied)) = self.object_drag_orig.take() {
            self.restore_cursor();
            self.suppress_click.set(true);
            // ONE undo entry for the whole drag, computed against the position the
            // object started at. Pushing per tick would evict real history.
            if applied.0 != 0.0 || applied.1 != 0.0 {
                let (layer_index, before, after, base_after) = {
                    let slot = self.layers.borrow();
                    let Some(stack) = slot.as_ref() else {
                        return;
                    };
                    let Some(layer) = stack.layers.get(stack.active_index) else {
                        return;
                    };
                    let layer_width = layer.surface.width() as f64;
                    let mut before = layer.objects.clone();
                    if let Some(obj) = before.get_mut(obj_idx) {
                        obj.translate(-applied.0, -applied.1);
                        obj.refresh_bounds_for_width(Some(layer_width));
                    }
                    // Base captured in the same borrow, as on the resize path.
                    (
                        stack.active_index,
                        before,
                        layer.objects.clone(),
                        layer.base.clone(),
                    )
                };
                self.history.borrow_mut().push_action(
                    UndoAction::UndoObjects {
                        layer_index,
                        before,
                        after,
                        base_change: BaseChange(base_after),
                    },
                    None,
                );
                self.mark_changed();
            }
            self.obj().queue_draw();
            return;
        }
        if self.crop_drag_start.take().is_some() {
            self.crop_drag_orig_rect.take();
            if let Some(ref mut crop) = *self.crop_state.borrow_mut() {
                crop.active_handle = None;
            }
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(true);
            self.obj().queue_draw();
            return;
        }
        if self.floating_resize_orig.borrow_mut().take().is_some() {
            if let Some(ref mut float) = *self.floating_selection.borrow_mut() {
                float.start_pos = float.current_pos;
            }
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(true);
            self.obj().emit_by_name::<()>("selection-changed", &[]);
            self.obj().queue_draw();
            return;
        }
        if self.selection_resize_orig.take().is_some() {
            self.obj().set_cursor_from_name(Some(tool_cursor(self.tool.get())));
            self.suppress_click.set(true);
            self.obj().emit_by_name::<()>("selection-changed", &[]);
            self.obj().queue_draw();
            return;
        }
        if self.tool.get() == DrawTool::Move {
            self.pending_move.set(None);
            if self.finalize_floating_selection(true) {
                self.suppress_click.set(true);
                return;
            }
            if let Some((layer_idx, pre_stack, orig_rect, _, orig_surf)) =
                self.layer_resize_orig.borrow_mut().take()
            {
                let flattened_count = pre_stack
                    .layers
                    .get(layer_idx)
                    .map_or(0, |l| l.objects.len());
                let mut resized_final = false;
                let mut tw = orig_surf.width();
                let mut th = orig_surf.height();
                if let Some(stack) = self.layers.borrow().as_ref()
                    && let Some(layer) = stack.layers.get(layer_idx)
                {
                    tw = layer.surface.width();
                    th = layer.surface.height();
                }
                if tw != orig_surf.width() || th != orig_surf.height() {
                    if let Ok(hq) = resize_image_lanczos3(&orig_surf, tw, th)
                        && let Some(stack) = self.layers.borrow_mut().as_mut()
                        && let Some(layer) = stack.layers.get_mut(layer_idx)
                    {
                        layer.replace_surface(hq);
                    }
                    resized_final = true;
                } else if (orig_rect.2 - orig_rect.0).round() as i32 == tw
                    && (orig_rect.3 - orig_rect.1).round() as i32 == th
                {
                    resized_final = false;
                }
                if resized_final {
                    self.history
                        .borrow_mut()
                        .push_action(UndoAction::UndoLayerStack(pre_stack), None);
                    if flattened_count > 0 {
                        self.reset_transient_object_state(flattened_count);
                    }
                    self.invalidate_display_all();
                    self.mark_changed();
                    self.obj().emit_by_name::<()>("layers-changed", &[]);
                } else {
                    *self.layers.borrow_mut() = Some(pre_stack);
                    self.invalidate_display_all();
                    self.obj().queue_draw();
                }
                self.obj().set_cursor_from_name(Some(tool_cursor(DrawTool::Move)));
                self.suppress_click.set(true);
                return;
            }
            if let Some((layer_idx, orig_ox, orig_oy, _, _)) = self.layer_move_orig.take() {
                self.smart_guides.set((None, None));
                self.obj().set_cursor_from_name(Some(tool_cursor(DrawTool::Move)));
                self.suppress_click.set(true);
                let moved = self
                    .layers
                    .borrow()
                    .as_ref()
                    .and_then(|s| s.layers.get(layer_idx))
                    .is_some_and(|l| (l.offset_x, l.offset_y) != (orig_ox, orig_oy));
                if moved {
                    self.history.borrow_mut().push_action(
                        UndoAction::MoveLayer {
                            layer_index: layer_idx,
                            offset: (orig_ox, orig_oy),
                        },
                        None,
                    );
                    self.mark_changed();
                    self.obj().emit_by_name::<()>("layers-changed", &[]);
                } else {
                    self.obj().queue_draw();
                }
            }
            return;
        }

        let stroke = self.stroke.borrow_mut().take();
        *self.clone_source_snapshot.borrow_mut() = None;
        let trailing_step = if !self.smooth_stroke.borrow().is_empty() {
            self.smooth_stroke.borrow().finish()
        } else {
            None
        };
        if let Some(ref step) = trailing_step
            && let Some(st) = stroke
        {
            if self.stroke_tiles.borrow().is_some() {
                self.draw_tile_smooth_step(st.tool, step);
            } else if st.tool == DrawTool::Eraser {
                self.apply_eraser_smooth_step(step);
            }
        }
        let tiles_overlay = self.stroke_tiles.borrow_mut().take();

        // Pencil / Brush / Highlight commit as a re-editable `DrawObject::Stroke`
        // instead of baked pixels. Their commit is a pure function of the point list —
        // the drag wrote only into `stroke_tiles` — so the object reproduces the drag
        // exactly, and the surface stays authoritative because the object is rebaked
        // immediately. See `DrawObject::Stroke` for why the other three raster tools
        // cannot be stored this way.
        if let Some(st) = stroke
            && matches!(
                st.tool,
                DrawTool::Pencil | DrawTool::Brush | DrawTool::Highlight
            )
        {
            self.commit_stroke_object(st.tool);
            self.smooth_stroke.borrow_mut().clear();
            self.obj().queue_draw();
            return;
        }

        if let Some(overlay) = tiles_overlay {
            if let Some((dx, dy, dw, dh)) = overlay.dirty_rect {
                let dirty = Dirty::Rect(dx as f64, dy as f64, (dx + dw) as f64, (dy + dh) as f64);
                if self.push_undo(dirty) {
                    let grouped = self.stroke_overlay_grouped.get();
                    let alpha = self.stroke_overlay_alpha.get();
                    let is_highlight = stroke.is_some_and(|s| s.tool == DrawTool::Highlight);
                    let mut slot = self.layers.borrow_mut();
                    if let Some(stack) = slot.as_mut()
                        && let Some(layer) = stack.active_layer_mut()
                    {
                        let ox = layer.offset_x as f64;
                        let oy = layer.offset_y as f64;
                        if let Ok(cr) = cairo::Context::new(&layer.surface) {
                            cr.translate(-ox, -oy);
                            if let Some(sel) = *self.selection.borrow() {
                                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                                cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                                cr.clip();
                            }
                            let smooth = self.smooth_stroke.borrow();
                            if is_highlight && smooth.len() >= 2 && !smooth.points().is_empty() {
                                let [r, g, b, _] = self.surface_color();
                                cr.push_group();
                                cr.set_line_cap(cairo::LineCap::Round);
                                cr.set_line_join(cairo::LineJoin::Round);
                                cr.set_line_width(stroke_line_width(
                                    DrawTool::Highlight,
                                    self.line_width.get(),
                                ));
                                cr.set_source_rgba(r, g, b, 1.0);
                                if smooth.build_path(&cr) {
                                    let _ = cr.stroke();
                                }
                                if cr.pop_group_to_source().is_ok() {
                                    cr.set_operator(cairo::Operator::Over);
                                    let _ = cr.paint_with_alpha(alpha);
                                }
                            } else {
                                paint_stroke_tiles(&cr, &overlay, grouped, alpha, None);
                            }
                        }
                        layer.surface.flush();
                    } else {
                        self.history.borrow_mut().discard_last();
                    }
                    drop(slot);
                    self.invalidate_display_dirty(dirty);
                    self.suppress_click.set(true);
                    self.mark_changed();
                }
            }
        } else {
            let captured = self.stroke_undo.borrow_mut().finish();
            if !captured.tiles.is_empty() {
                let layer_idx = self
                    .layers
                    .borrow()
                    .as_ref()
                    .map_or(0, |s| s.active_index);
                self.push_undo_pixels(layer_idx, UndoPixels::Tiles(captured));
                self.suppress_click.set(true);
                self.mark_changed();
            }
        }
        self.smooth_stroke.borrow_mut().clear();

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

            if preview.tool == DrawTool::Redact {
                self.commit_redact_rect(preview.start_image, end);
                self.suppress_click.set(true);
                self.obj().queue_draw();
                return;
            }

            let is_shape_tool = matches!(
                preview.tool,
                DrawTool::Line
                    | DrawTool::Arrow
                    | DrawTool::Rectangle
                    | DrawTool::RoundedRectangle
                    | DrawTool::Ellipse
            );
            if (end.0 - preview.start_image.0).hypot(end.1 - preview.start_image.1) >= 2.0 {
                let dirty = shape_dirty(
                    preview.tool,
                    self.line_width.get(),
                    preview.start_image,
                    end,
                );
                // Objects push their undo entry AFTER a successful bake, so there is
                // no pixel snapshot to discard here: `commit_shape` either recorded
                // the object or it changed nothing at all.
                if let Some((index, before)) =
                    self.commit_shape(preview.tool, preview.start_image, end)
                {
                    let new_idx = before.len();
                    let (after, base_after) = {
                        let slot = self.layers.borrow();
                        slot.as_ref()
                            .and_then(|s| s.layers.get(index))
                            .map(|l| (l.objects.clone(), l.base.clone()))
                            .unwrap_or_default()
                    };
                    self.history.borrow_mut().push_action(
                        UndoAction::UndoObjects {
                            layer_index: index,
                            before,
                            after,
                            base_change: BaseChange(base_after),
                        },
                        None,
                    );
                    self.set_active_object(Some(new_idx));
                    self.invalidate_display_dirty(dirty);
                    self.suppress_click.set(true);
                    self.mark_changed();
                }
            } else if is_shape_tool {
                let next = self
                    .hit_test_active_object(preview.start_image)
                    .map(|(idx, _)| idx);
                self.set_active_object(next);
                self.suppress_click.set(true);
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

    fn step_intersects_selection(&self, step: &SmoothStep, width: f64) -> bool {
        let Some(sel) = *self.selection.borrow() else {
            return true;
        };
        let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
        let pad = (width / 2.0).ceil() + 2.0;
        let (bx0, by0, bx1, by1) = step.dirty_bounds(pad);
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

    fn surface_fill_color(&self) -> [f64; 4] {
        let color = self.fill_color.borrow();
        [
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
            color.alpha() as f64,
        ]
    }

    fn draw_dot_direct(&self, tool: DrawTool, x: f64, y: f64) {
        let mut slot = self.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return;
        };
        let Some(layer) = stack.active_layer_mut() else {
            return;
        };
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        let Ok(cr) = cairo::Context::new(&layer.surface) else {
            return;
        };

        cr.translate(-ox, -oy);
        if let Some(sel) = *self.selection.borrow() {
            let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
            cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
            cr.clip();
        }

        let rgba = self.surface_color();
        let width = stroke_line_width(tool, self.line_width.get());
        let step = SmoothStep::Dot((x, y));

        match tool {
            DrawTool::Pencil => {
                paint_pencil_step(&cr, &step, width, rgba);
            }
            DrawTool::Brush => {
                let radius = (width * 0.5).max(0.5);
                let softness = self.brush_softness.get();
                if let Some(mask) = create_radial_alpha_mask(radius, softness) {
                    cr.set_operator(cairo::Operator::Over);
                    cr.set_source_rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
                    let _ = cr.mask_surface(
                        &mask,
                        x - mask.width() as f64 * 0.5,
                        y - mask.height() as f64 * 0.5,
                    );
                } else {
                    paint_soft_brush_stroke(&cr, (x, y), (x, y), width, softness, rgba);
                }
            }
            DrawTool::Eraser => {
                cr.set_operator(cairo::Operator::Clear);
                cr.set_line_cap(cairo::LineCap::Round);
                cr.set_line_join(cairo::LineJoin::Round);
                cr.set_line_width(width);
                step.stroke_to(&cr);
            }
            DrawTool::Highlight => {
                cr.set_line_cap(cairo::LineCap::Round);
                cr.set_line_join(cairo::LineJoin::Round);
                cr.set_line_width(width);
                cr.set_source_rgba(rgba[0], rgba[1], rgba[2], 0.35);
                step.stroke_to(&cr);
            }
            _ => {}
        }

        drop(cr);
        layer.surface.flush();
    }

    fn apply_eraser_smooth_step(&self, step: &SmoothStep) {
        let width = stroke_line_width(DrawTool::Eraser, self.line_width.get());
        if !self.step_intersects_selection(step, width) {
            return;
        }
        let pad = (width / 2.0).ceil() + 2.0;
        let (x0, y0, x1, y1) = step.dirty_bounds(pad);
        let dirty = Dirty::Rect(x0, y0, x1, y1);

        let mut slot = self.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return;
        };
        let Some(layer) = stack.active_layer_mut() else {
            return;
        };
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        let local_dirty = Dirty::Rect(x0 - ox, y0 - oy, x1 - ox, y1 - oy);
        self.stroke_undo
            .borrow_mut()
            .capture_dirty(&mut layer.surface, local_dirty);

        if let Ok(cr) = cairo::Context::new(&layer.surface) {
            cr.translate(-ox, -oy);
            if let Some(sel) = *self.selection.borrow() {
                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
                cr.clip();
            }
            cr.set_operator(cairo::Operator::Clear);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_line_width(width);
            step.stroke_to(&cr);
        }
        layer.surface.flush();
        drop(slot);

        self.invalidate_display_dirty(dirty);
        self.changed.set(true);
        self.bump_generation();
    }

    fn draw_tile_smooth_step(&self, tool: DrawTool, step: &SmoothStep) {
        let Some((cw, ch)) = self
            .layers
            .borrow()
            .as_ref()
            .map(|s| (s.width, s.height))
        else {
            return;
        };
        if cw < 1 || ch < 1 {
            return;
        }

        let width = stroke_line_width(tool, self.line_width.get());
        let pad = (width / 2.0).ceil() + 3.0;
        let (sx0, sy0, sx1, sy1) = step.dirty_bounds(pad);
        let mut bx0 = (sx0.floor() as i32).max(0);
        let mut by0 = (sy0.floor() as i32).max(0);
        let mut bx1 = (sx1.ceil() as i32).min(cw);
        let mut by1 = (sy1.ceil() as i32).min(ch);

        let selection = *self.selection.borrow();
        if let Some(sel) = selection {
            let (sel_x0, sel_y0, sel_x1, sel_y1) = normalized_selection(sel);
            bx0 = bx0.max(sel_x0.floor() as i32);
            by0 = by0.max(sel_y0.floor() as i32);
            bx1 = bx1.min(sel_x1.ceil() as i32);
            by1 = by1.min(sel_y1.ceil() as i32);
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
        let softness = self.brush_softness.get();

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
                    let (sel_x0, sel_y0, sel_x1, sel_y1) = normalized_selection(sel);
                    cr.rectangle(sel_x0, sel_y0, sel_x1 - sel_x0, sel_y1 - sel_y0);
                    cr.clip();
                }

                let color = [red, green, blue, draw_alpha];
                match tool {
                    DrawTool::Brush => {
                        if let SmoothStep::Dot(p) = *step {
                            paint_soft_brush_stroke(&cr, p, p, width, softness, color);
                        } else {
                            paint_soft_brush_step(&cr, step, width, softness, color);
                        }
                    }
                    DrawTool::Pencil => {
                        paint_pencil_step(&cr, step, width, color);
                    }
                    _ => {
                        cr.set_line_cap(cairo::LineCap::Round);
                        cr.set_line_join(cairo::LineJoin::Round);
                        cr.set_line_width(width);
                        cr.set_operator(cairo::Operator::Over);
                        cr.set_source_rgba(red, green, blue, draw_alpha);
                        step.stroke_to(&cr);
                    }
                }
                drop(cr);
                tile.flush();
            }
        }
    }

    fn dab_clone_step(&self, dst: (f64, f64)) {
        let radius = (self.line_width.get() * 0.5).max(2.0);
        let hardness = 1.0 - self.brush_softness.get();
        let state = *self.clone_state.borrow();

        let mut src_slot = self.clone_source_snapshot.borrow_mut();
        let Some(src_snap) = src_slot.as_mut() else {
            return;
        };
        let mut slot = self.layers.borrow_mut();
        let Some(stack) = slot.as_mut() else {
            return;
        };
        let Some(layer) = stack.active_layer_mut() else {
            return;
        };
        let ox = layer.offset_x as f64;
        let oy = layer.offset_y as f64;
        let lx = dst.0 - ox;
        let ly = dst.1 - oy;
        let pad = radius.ceil() + 2.0;
        let local_dirty = Dirty::Rect(lx - pad, ly - pad, lx + pad, ly + pad);
        self.stroke_undo
            .borrow_mut()
            .capture_dirty(&mut layer.surface, local_dirty);

        if let Some((rx, ry, rw, rh)) =
            dab_clone_stamp(&mut layer.surface, src_snap, &state, lx, ly, radius, hardness)
        {
            let gx = layer.offset_x + rx;
            let gy = layer.offset_y + ry;
            drop(slot);
            drop(src_slot);
            self.invalidate_display_rect(gx, gy, rw, rh);
            self.changed.set(true);
            self.bump_generation();
        }
    }

    fn dab_clone_single_click(&self, x: f64, y: f64) {
        // The Clone DRAG path flattens first (see `handle_drag_begin`), and this click
        // path must do the same for the same two reasons: the stamp below writes into
        // `layer.surface`, so the next rebake would erase it; and `src_snap` copies the
        // pixels being cloned FROM, so it must read the post-flatten surface or the two
        // halves of the same tool sample different content.
        self.flatten_for_raster_edit();
        let mut src_snap = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return;
            };
            let Some(layer) = stack.active_layer_mut() else {
                return;
            };
            let Some(snap) = clone_surface(&mut layer.surface) else {
                return;
            };
            snap
        };
        self.clone_state.borrow_mut().begin_stroke(x, y);
        let state = *self.clone_state.borrow();
        let radius = (self.line_width.get() * 0.5).max(2.0);
        let hardness = 1.0 - self.brush_softness.get();
        let dirty = Dirty::Rect(x - radius - 2.0, y - radius - 2.0, x + radius + 2.0, y + radius + 2.0);
        if !self.push_undo(dirty) {
            return;
        }
        let modified = {
            let mut slot = self.layers.borrow_mut();
            if let Some(stack) = slot.as_mut()
                && let Some(layer) = stack.active_layer_mut()
            {
                let ox = layer.offset_x as f64;
                let oy = layer.offset_y as f64;
                dab_clone_stamp(
                    &mut layer.surface,
                    &mut src_snap,
                    &state,
                    x - ox,
                    y - oy,
                    radius,
                    hardness,
                )
                .map(|(rx, ry, rw, rh)| (layer.offset_x + rx, layer.offset_y + ry, rw, rh))
            } else {
                None
            }
        };
        if let Some((rx, ry, rw, rh)) = modified {
            self.invalidate_display_rect(rx, ry, rw, rh);
            self.mark_changed();
        } else {
            self.history.borrow_mut().discard_last();
        }
    }

    fn commit_redact_rect(&self, start: (f64, f64), end: (f64, f64)) {
        if !self.active_layer_editable() {
            return;
        }
        let (mut x0, mut y0, mut x1, mut y1) =
            normalized_selection((start.0, start.1, end.0, end.1));
        if let Some(sel) = *self.selection.borrow() {
            let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
            x0 = x0.max(sx0);
            y0 = y0.max(sy0);
            x1 = x1.min(sx1);
            y1 = y1.min(sy1);
        }
        let rx = x0.floor() as i32;
        let ry = y0.floor() as i32;
        let rw = (x1.ceil() - rx as f64).round() as i32;
        let rh = (y1.ceil() - ry as f64).round() as i32;
        if rw < 1 || rh < 1 {
            return;
        }
        let dirty = Dirty::Rect(rx as f64, ry as f64, (rx + rw) as f64, (ry + rh) as f64);
        // Flatten BEFORE `push_undo`, same reasoning as `paste_png`: the redaction is
        // written straight into `layer.surface`, and `discard_last` on the failure path
        // pops the pixels entry (the most recent one), not this flatten.
        self.flatten_for_raster_edit();
        if !self.push_undo(dirty) {
            return;
        }
        let mode = self.redact_mode.get();
        let applied = {
            let mut slot = self.layers.borrow_mut();
            if let Some(stack) = slot.as_mut()
                && let Some(layer) = stack.active_layer_mut()
            {
                let lx = rx - layer.offset_x;
                let ly = ry - layer.offset_y;
                apply_redact_rect(&mut layer.surface, lx, ly, rw, rh, mode, 12)
                    .map(|(mx, my, mw, mh)| (layer.offset_x + mx, layer.offset_y + my, mw, mh))
            } else {
                None
            }
        };
        if let Some((mx, my, mw, mh)) = applied {
            self.invalidate_display_rect(mx, my, mw, mh);
            self.mark_changed();
        } else {
            self.history.borrow_mut().discard_last();
        }
    }

    /// Commit a drag-created shape as a re-editable OBJECT.
    ///
    /// Returns `false` when the shape could not be recorded (no stack, no layer, no
    /// Cairo context, or the rebake failed), so the caller can skip its undo push
    /// and its invalidation instead of claiming an edit that never landed.
    ///
    /// The drag rectangle arrives in CANVAS coordinates; objects store LAYER-LOCAL
    /// geometry, so it is translated on the way in. That is what lets a layer move
    /// later change only `offset_x`/`offset_y` with no rebake at all.
    fn commit_shape(
        &self,
        tool: DrawTool,
        start: (f64, f64),
        end: (f64, f64),
    ) -> Option<(usize, Vec<DrawObject>)> {
        if !self.can_edit_active_layer() {
            return None;
        }
        let stroke_color = self.surface_color();
        let fill_color = self.surface_fill_color();
        let width = self.line_width.get();
        let stroke_style = self.stroke_style.get();
        let fill_mode = self.fill_mode.get();

        let (index, ox, oy) = {
            let slot = self.layers.borrow();
            let stack = slot.as_ref()?;
            let layer = stack.layers.get(stack.active_index)?;
            (stack.active_index, layer.offset_x as f64, layer.offset_y as f64)
        };

        let object = DrawObject::Shape {
            tool,
            start: (start.0 - ox, start.1 - oy),
            end: (end.0 - ox, end.1 - oy),
            width,
            stroke_color,
            fill_color,
            stroke_style,
            fill_mode,
            // Captured NOW, from the marquee that is active as the shape commits —
            // the same rectangle the pre-objects code clipped its paint to. Storing
            // it on the object is what stops a later marquee change or an undo from
            // re-clipping already-committed content.
            clip: self.local_selection_clip(index),
        };

        // Capture the base from the CURRENT pixels before the first object lands on
        // this layer, so the rebake has a clean plate to restore.
        let before = {
            let mut slot = self.layers.borrow_mut();
            let stack = slot.as_mut()?;
            let layer = stack.layers.get_mut(index)?;
            if !layer.ensure_base() {
                return None;
            }
            let before = layer.objects.clone();
            layer.objects.push(object);
            before
        };

        if !self.rebake_layer(index) {
            // Roll the object back out so a failed bake cannot leave an object that
            // is not in the pixels — the two must never disagree.
            let mut slot = self.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(index)) {
                layer.objects = before;
                if layer.objects.is_empty() {
                    layer.base = None;
                }
            }
            return None;
        }
        Some((index, before))
    }

    /// Commit the just-finished freehand drag as a re-editable [`DrawObject::Stroke`].
    ///
    /// This replaces what used to be a pixel bake for Pencil, Brush and Highlight.
    /// Those three never wrote `layer.surface` during the drag — the preview lives in
    /// `stroke_tiles` — so the commit is the ONLY raster step, which is exactly what
    /// makes an object a faithful substitute: append it, rebake, and the surface holds
    /// the same pixels while the stroke becomes editable again.
    ///
    /// The points are converted from IMAGE coordinates (what `clamped_image_point`
    /// produces) into LAYER-LOCAL ones, because object geometry is layer-local and the
    /// Move tool must be able to shift a layer without touching its objects.
    ///
    /// Alpha and grouping are DERIVED from the tool and the colour, not read from the
    /// drag-only cells, so a click and a drag produce the same composite. `grouped` is
    /// what keeps a translucent self-overlap from darkening: the replay paints the
    /// whole path once as a group rather than compositing segment over segment.
    ///
    /// One known asymmetry, pre-existing and deliberately not "fixed" here: a one-point
    /// BRUSH click does not byte-match the drag dab, because the click path
    /// (`draw_dot_direct`) builds a radial alpha MASK while the replay stamps a
    /// premultiplied radial dab. Changing either would change the look of a dab the
    /// user already knows.
    fn commit_stroke_object(&self, tool: DrawTool) {
        let points: Vec<(f64, f64)> = self.smooth_stroke.borrow().points().to_vec();
        self.commit_stroke_points(tool, &points);
    }

    /// Append ONE [`DrawObject::Stroke`] built from `points` (IMAGE coordinates).
    ///
    /// Split out from `commit_stroke_object` so a single click, which is a one-point
    /// stroke rather than a drag, goes through exactly the same commit. `points` empty
    /// is a no-op.
    fn commit_stroke_points(&self, tool: DrawTool, points: &[(f64, f64)]) {
        if points.is_empty() {
            return;
        }
        if !self.can_edit_active_layer() {
            return;
        }

        let (index, ox, oy) = {
            let slot = self.layers.borrow();
            let Some(stack) = slot.as_ref() else {
                return;
            };
            let Some(layer) = stack.layers.get(stack.active_index) else {
                return;
            };
            if layer.locked {
                return;
            }
            (stack.active_index, layer.offset_x as f64, layer.offset_y as f64)
        };

        let [red, green, blue, colour_alpha] = self.surface_color();
        // DERIVED here, never read from the drag cells. `stroke_overlay_alpha` and
        // `stroke_overlay_grouped` are initialised to 1.0/false and only ever WRITTEN
        // inside `handle_drag_begin`, so reading them made a single CLICK commit an
        // opaque stroke: a Highlight click painted at 1.0 instead of 0.35, and a
        // translucent Pencil click painted opaque. Deriving both from the tool and the
        // colour makes the click and the drag agree by construction — and this is the
        // same rule `uses_stroke_overlay` already encodes.
        let alpha = if tool == DrawTool::Highlight {
            0.35
        } else {
            self.color.borrow().alpha() as f64
        };
        let grouped = alpha < 1.0 - f64::EPSILON;
        // Read the clip with NO borrow held: `local_selection_clip` takes
        // `self.layers`, and `self` is being borrowed mutably nowhere here but the
        // borrow would still overlap a live `borrow_mut()` above.
        let clip = self.local_selection_clip(index);

        let object = DrawObject::Stroke {
            tool,
            points: points.iter().map(|&(x, y)| (x - ox, y - oy)).collect(),
            width: stroke_line_width(tool, self.line_width.get()),
            softness: self.brush_softness.get(),
            // The colour's OWN alpha is kept, but the stroke composites with
            // `alpha`; keep both so a replay of a Highlight (which discards the colour
            // alpha and uses 0.35) and of a translucent Pencil both reproduce.
            stroke_color: [red, green, blue, colour_alpha],
            alpha,
            grouped,
            clip,
        };

        let before = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return;
            };
            let Some(layer) = stack.layers.get_mut(index) else {
                return;
            };
            // Capture the base from the CURRENT pixels before this layer's first
            // object lands, so the rebake has a clean plate.
            if !layer.ensure_base() {
                return;
            }
            let before = layer.objects.clone();
            layer.objects.push(object);
            before
        };

        if !self.rebake_layer(index) {
            // Roll the object back out: an object that is not in the pixels must not
            // stay in the list. Mirrors `commit_shape`: the base is dropped only when
            // THIS commit captured it, which is exactly the case where the layer had
            // no objects before.
            let mut slot = self.layers.borrow_mut();
            if let Some(layer) = slot.as_mut().and_then(|s| s.layers.get_mut(index)) {
                layer.objects = before;
                if layer.objects.is_empty() {
                    layer.base = None;
                }
                let _ = layer.rebake();
            }
            return;
        }

        let (after, base_after) = {
            let slot = self.layers.borrow();
            slot.as_ref()
                .and_then(|s| s.layers.get(index))
                .map(|l| (l.objects.clone(), l.base.clone()))
                .unwrap_or_default()
        };
        self.history.borrow_mut().push_action(
            UndoAction::UndoObjects {
                layer_index: index,
                before,
                after,
                base_change: BaseChange(base_after),
            },
            None,
        );
        self.suppress_click.set(true);
        self.invalidate_display_all();
        self.mark_changed();
    }

    fn bucket_fill(&self, x: f64, y: f64, color: gdk::RGBA) -> bool {
        let selection = *self.selection.borrow();
        let tolerance = self.bucket_tolerance.get();
        let global = self.bucket_global.get();
        let new_pixel = rgba_to_premultiplied_bgra(color);

        // PHASE 1 — validate AND probe flood-fill spans read-only BEFORE flattening
        // objects, so a no-op bucket click (target already matches `new_pixel`, outside
        // selection/layer, etc.) never flattens live objects, pushes undo, or emits
        // `objects-flattened`.
        let (layer_idx, ox, oy, bounds, spans, bbox) = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let layer_idx = stack.active_index;
            let Some(layer) = stack.layers.get_mut(layer_idx) else {
                return false;
            };
            if layer.locked {
                return false;
            }
            let ox = layer.offset_x;
            let oy = layer.offset_y;
            let width = layer.surface.width().max(0) as usize;
            let height = layer.surface.height().max(0) as usize;
            if width == 0 || height == 0 {
                return false;
            }

            let lx = x - ox as f64;
            let ly = y - oy as f64;
            if lx < 0. || ly < 0. || lx >= width as f64 || ly >= height as f64 {
                return false;
            }
            let px = (lx.floor() as usize).min(width - 1);
            let py = (ly.floor() as usize).min(height - 1);

            let bounds = selection.map(|sel| {
                let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
                let min_x = ((sx0 - ox as f64).floor().max(0.) as usize).min(width);
                let min_y = ((sy0 - oy as f64).floor().max(0.) as usize).min(height);
                let max_x = ((sx1 - ox as f64).ceil().max(0.) as usize).min(width);
                let max_y = ((sy1 - oy as f64).ceil().max(0.) as usize).min(height);
                (min_x, min_y, max_x, max_y)
            });

            if let Some((min_x, min_y, max_x, max_y)) = bounds
                && (px < min_x || px >= max_x || py < min_y || py >= max_y)
            {
                return false;
            }

            layer.surface.flush();
            let stride = layer.surface.stride().max(0) as usize;
            let probe = {
                let Ok(data) = layer.surface.data() else {
                    return false;
                };
                collect_flood_fill_with_options(
                    &data,
                    width,
                    height,
                    stride,
                    px,
                    py,
                    new_pixel,
                    bounds,
                    tolerance,
                    global,
                )
            };
            let Some((spans, bbox)) = probe else {
                return false;
            };
            if spans.is_empty() {
                return false;
            }

            (layer_idx, ox, oy, bounds, spans, bbox)
        };

        // PHASE 2 — flatten live objects only after confirming spans are non-empty.
        // Flattening drops the object list and base `Rc` without changing `layer.surface`
        // bytes, so the spans probed in PHASE 1 remain valid for PHASE 3.
        self.flatten_for_raster_edit();

        // PHASE 3 — capture undo snapshot, write the probed spans directly, push undo, and invalidate.
        let (tiled, (rx, ry, rw, rh)) = {
            let mut slot = self.layers.borrow_mut();
            let Some(stack) = slot.as_mut() else {
                return false;
            };
            let Some(layer) = stack.layers.get_mut(layer_idx) else {
                return false;
            };
            let surface = &mut layer.surface;
            surface.flush();

            let pre_dirty = match bounds {
                Some((min_x, min_y, max_x, max_y)) => {
                    Dirty::Rect(min_x as f64, min_y as f64, max_x as f64, max_y as f64)
                }
                None => Dirty::All,
            };
            let tiled = TiledUndoSnapshot::capture(surface, pre_dirty);
            let Some(rect) = apply_flood_fill_to_surface(surface, &spans, bbox, new_pixel) else {
                return false;
            };
            (tiled, rect)
        };

        self.push_undo_pixels(layer_idx, UndoPixels::Tiles(tiled));
        self.invalidate_display_rect(ox + rx, oy + ry, rw, rh);
        true
    }

    fn pick_color(&self, x: f64, y: f64) -> Option<gdk::RGBA> {
        let mut slot = self.layers.borrow_mut();
        let stack = slot.as_mut()?;
        if stack.width <= 0 || stack.height <= 0 {
            return None;
        }
        let px = (x.floor().max(0.) as i32).min(stack.width - 1);
        let py = (y.floor().max(0.) as i32).min(stack.height - 1);
        let mut pixel = [0u8; 4];
        if !stack.composite_into_bgra(px, py, 1, 1, &mut pixel, 4) {
            return None;
        }
        let blue = pixel[0] as f64 / 255.;
        let green = pixel[1] as f64 / 255.;
        let red = pixel[2] as f64 / 255.;
        let alpha = pixel[3] as f64 / 255.;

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

