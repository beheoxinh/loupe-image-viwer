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

//! On-canvas text overlay structs, rich text box rendering, callout bubbles,
//! and Pango layout helpers.

use gtk::pango;

use crate::deps::*;

use super::tools::{
    SelectionHandle, append_rounded_rect_path, hit_test_selection_handle, normalized_selection,
    resize_selection_bounds,
};

/// Horizontal text alignment (consumed by WS-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlign {
    fn to_pango(self) -> pango::Alignment {
        match self {
            TextAlign::Left => pango::Alignment::Left,
            TextAlign::Center => pango::Alignment::Center,
            TextAlign::Right => pango::Alignment::Right,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TextLayoutKey {
    pub(super) text_version: u64,
    pub(super) is_placeholder: bool,
    pub(super) family: String,
    pub(super) font_size_bits: u64,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) wrap: bool,
    pub(super) wrap_width_bits: u64,
}

pub(super) struct CachedTextLayout {
    pub(super) key: TextLayoutKey,
    pub(super) layout: pango::Layout,
    pub(super) rel_bounds: (f64, f64, f64, f64),
}

#[derive(Clone, Debug)]
pub(super) struct ActiveText {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) text: String,
    pub(super) family: String,
    pub(super) font_size: f64,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) wrap: bool,
}

pub(super) fn configure_text_layout(
    layout: &pango::Layout,
    at: &ActiveText,
    display_text: &str,
    image_width: f64,
) -> (f64, f64, f64, f64) {
    let wrap_width = if at.wrap {
        Some(
            (image_width - at.x)
                .max(at.font_size.max(64.).min(image_width))
                .max(1.),
        )
    } else {
        None
    };
    configure_layout_common(
        layout,
        display_text,
        &at.family,
        at.font_size,
        at.bold,
        at.italic,
        false,
        false,
        TextAlign::Left,
        wrap_width,
    )
}

#[allow(clippy::too_many_arguments)]
fn configure_layout_common(
    layout: &pango::Layout,
    display_text: &str,
    family: &str,
    font_size: f64,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    align: TextAlign,
    wrap_width: Option<f64>,
) -> (f64, f64, f64, f64) {
    layout.set_text(display_text);

    let mut font = pango::FontDescription::new();
    font.set_family(family);
    font.set_absolute_size(font_size.max(1.0) * pango::SCALE as f64);
    if bold {
        font.set_weight(pango::Weight::Bold);
    }
    if italic {
        font.set_style(pango::Style::Italic);
    }
    layout.set_font_description(Some(&font));
    layout.set_alignment(align.to_pango());

    if underline || strikethrough {
        let attrs = pango::AttrList::new();
        if underline {
            attrs.insert(pango::AttrInt::new_underline(pango::Underline::Single));
        }
        if strikethrough {
            attrs.insert(pango::AttrInt::new_strikethrough(true));
        }
        layout.set_attributes(Some(&attrs));
    } else {
        layout.set_attributes(None);
    }

    if let Some(w) = wrap_width {
        layout.set_width((w.max(1.0) * pango::SCALE as f64) as i32);
        layout.set_wrap(pango::WrapMode::WordChar);
    } else {
        layout.set_width(-1);
    }

    let (ink, logical) = layout.pixel_extents();
    let rel_min_x = (ink.x().min(logical.x()) as f64) - 2.;
    let rel_min_y = (ink.y().min(logical.y()) as f64) - 2.;
    let mut rel_max_x = ((ink.x() + ink.width()).max(logical.x() + logical.width()) as f64) + 2.;
    let rel_max_y = ((ink.y() + ink.height()).max(logical.y() + logical.height()) as f64) + 2.;
    if let Some(w) = wrap_width {
        rel_max_x = rel_max_x.max(w + 2.0);
    }
    (rel_min_x, rel_min_y, rel_max_x, rel_max_y)
}

// ---------------------------------------------------------------------------
// Rich Text Box
// ---------------------------------------------------------------------------

/// Styling options for rich on-canvas text boxes.
#[derive(Clone, Debug, PartialEq)]
pub struct TextBoxStyle {
    pub align: TextAlign,
    pub outline_color: Option<gdk::RGBA>,
    pub outline_width: f64,
    pub pill_bg_color: Option<gdk::RGBA>,
    pub pill_radius: f64,
    pub underline: bool,
    pub strikethrough: bool,
    pub drop_shadow: bool,
}

impl Default for TextBoxStyle {
    fn default() -> Self {
        Self {
            align: TextAlign::Left,
            outline_color: None,
            outline_width: 2.0,
            pill_bg_color: None,
            pill_radius: 8.0,
            underline: false,
            strikethrough: false,
            drop_shadow: false,
        }
    }
}

/// Complete state for an interactive rich text box on the canvas.
#[derive(Clone, Debug)]
pub struct TextBoxState {
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub family: String,
    pub font_size: f64,
    pub bold: bool,
    pub italic: bool,
    pub wrap: bool,
    pub box_width: Option<f64>,
    pub align: TextAlign,
    pub outline_color: Option<gdk::RGBA>,
    pub outline_width: f64,
    pub pill_bg_color: Option<gdk::RGBA>,
    pub pill_radius: f64,
    pub underline: bool,
    pub strikethrough: bool,
    pub drop_shadow: bool,
}

impl TextBoxState {
    pub(super) fn from_active_text(
        at: &ActiveText,
        style: &TextBoxStyle,
        box_width: Option<f64>,
    ) -> Self {
        Self {
            x: at.x,
            y: at.y,
            text: at.text.clone(),
            family: at.family.clone(),
            font_size: at.font_size,
            bold: at.bold,
            italic: at.italic,
            wrap: at.wrap,
            box_width,
            align: style.align,
            outline_color: style.outline_color,
            outline_width: style.outline_width,
            pill_bg_color: style.pill_bg_color,
            pill_radius: style.pill_radius,
            underline: style.underline,
            strikethrough: style.strikethrough,
            drop_shadow: style.drop_shadow,
        }
    }

    pub(super) fn to_active_text(&self) -> ActiveText {
        ActiveText {
            x: self.x,
            y: self.y,
            text: self.text.clone(),
            family: self.family.clone(),
            font_size: self.font_size,
            bold: self.bold,
            italic: self.italic,
            wrap: self.wrap || self.box_width.is_some(),
        }
    }
}

/// Cache key for rich text layouts.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct RichTextLayoutKey {
    pub(super) text_version: u64,
    pub(super) is_placeholder: bool,
    pub(super) family: String,
    pub(super) font_size_bits: u64,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strikethrough: bool,
    pub(super) align: TextAlign,
    pub(super) wrap: bool,
    pub(super) wrap_width_bits: u64,
}

/// Interactive drag handle on a [`TextBoxState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextBoxHandle {
    Move,
    ResizeWidth,
}

/// Configure `layout` for `state` (auto-wrapping at `box_width` if set, otherwise
/// at `image_width - x` when `wrap` is enabled) and return relative bounds `(min_x, min_y, max_x, max_y)`.
pub(super) fn configure_text_box_layout(
    layout: &pango::Layout,
    state: &TextBoxState,
    display_text: &str,
    image_width: f64,
) -> (f64, f64, f64, f64) {
    let wrap_width = if let Some(bw) = state.box_width {
        Some(bw.max(state.font_size.max(32.0)))
    } else if state.wrap {
        Some(
            (image_width - state.x)
                .max(state.font_size.max(64.0).min(image_width))
                .max(1.0),
        )
    } else {
        None
    };

    configure_layout_common(
        layout,
        display_text,
        &state.family,
        state.font_size,
        state.bold,
        state.italic,
        state.underline,
        state.strikethrough,
        state.align,
        wrap_width,
    )
}

fn pill_padding(state: &TextBoxState) -> (f64, f64) {
    let px = (state.font_size * 0.45).clamp(6.0, 24.0);
    let py = (state.font_size * 0.25).clamp(4.0, 16.0);
    (px, py)
}

/// Compute canvas-space dirty bounds `(x0, y0, x1, y1)` covering pill backdrop,
/// outline, and drop shadow for `state`.
pub(super) fn text_box_dirty_bounds(
    state: &TextBoxState,
    rel_bounds: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    let mut x0 = state.x + rel_bounds.0;
    let mut y0 = state.y + rel_bounds.1;
    let mut x1 = state.x + rel_bounds.2;
    let mut y1 = state.y + rel_bounds.3;

    if state.pill_bg_color.is_some() {
        let (px, py) = pill_padding(state);
        x0 -= px;
        y0 -= py;
        x1 += px;
        y1 += py;
    }
    if state.outline_color.is_some() && state.outline_width > 0.0 {
        let pad = state.outline_width + 2.0;
        x0 -= pad;
        y0 -= pad;
        x1 += pad;
        y1 += pad;
    }
    if state.drop_shadow {
        let off = (state.font_size * 0.08).clamp(1.5, 6.0);
        x1 += off + 2.0;
        y1 += off + 2.0;
    }
    (x0, y0, x1.max(x0 + 1.0), y1.max(y0 + 1.0))
}

/// Render a rich text box (optional pill background, drop shadow, text outline, and foreground fill).
pub(super) fn render_text_box(
    cr: &cairo::Context,
    layout: &pango::Layout,
    state: &TextBoxState,
    text_color: gdk::RGBA,
    opacity_scale: f64,
) {
    let scale_alpha = opacity_scale.clamp(0.0, 1.0);
    let (ink, logical) = layout.pixel_extents();
    let rel_x0 = ink.x().min(logical.x()) as f64;
    let rel_y0 = ink.y().min(logical.y()) as f64;
    let mut rel_x1 = (ink.x() + ink.width()).max(logical.x() + logical.width()) as f64;
    let rel_y1 = (ink.y() + ink.height()).max(logical.y() + logical.height()) as f64;
    if let Some(bw) = state.box_width {
        rel_x1 = rel_x1.max(bw);
    }

    let _ = cr.save();

    if let Some(bg) = state.pill_bg_color
        && bg.alpha() > 0.0
    {
        let (px, py) = pill_padding(state);
        let left = state.x + rel_x0 - px;
        let top = state.y + rel_y0 - py;
        let width = (rel_x1 - rel_x0).max(state.font_size * 0.5) + px * 2.0;
        let height = (rel_y1 - rel_y0).max(state.font_size) + py * 2.0;
        append_rounded_rect_path(cr, left, top, width, height, state.pill_radius);
        cr.set_source_rgba(
            bg.red() as f64,
            bg.green() as f64,
            bg.blue() as f64,
            bg.alpha() as f64 * scale_alpha,
        );
        let _ = cr.fill();
    }

    if state.drop_shadow {
        let offset = (state.font_size * 0.08).clamp(1.5, 6.0);
        let shadow_alpha = 0.45 * text_color.alpha() as f64 * scale_alpha;
        cr.set_source_rgba(0.0, 0.0, 0.0, shadow_alpha);
        cr.move_to(state.x + offset, state.y + offset);
        pangocairo::functions::show_layout(cr, layout);
    }

    if let Some(outline) = state.outline_color
        && state.outline_width > 0.0
        && outline.alpha() > 0.0
    {
        cr.move_to(state.x, state.y);
        pangocairo::functions::layout_path(cr, layout);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_cap(cairo::LineCap::Round);
        // Twice outline_width because Cairo strokes centered on glyph contours.
        cr.set_line_width(state.outline_width * 2.0);
        cr.set_source_rgba(
            outline.red() as f64,
            outline.green() as f64,
            outline.blue() as f64,
            outline.alpha() as f64 * scale_alpha,
        );
        let _ = cr.stroke();
    }

    cr.move_to(state.x, state.y);
    cr.set_source_rgba(
        text_color.red() as f64,
        text_color.green() as f64,
        text_color.blue() as f64,
        text_color.alpha() as f64 * scale_alpha,
    );
    pangocairo::functions::show_layout(cr, layout);

    let _ = cr.restore();
}

/// Center position `(hx, hy)` of the interactive right-edge width-resize handle.
pub(super) fn text_box_width_handle_pos(
    state: &TextBoxState,
    bounds: (f64, f64, f64, f64),
) -> (f64, f64) {
    let right_x = state.box_width.map_or(bounds.2, |w| state.x + w);
    let mid_y = (bounds.1 + bounds.3) * 0.5;
    (right_x, mid_y)
}

/// Hit-test `point` (image coords) against the text box right-edge width handle or body.
pub(super) fn hit_test_text_box_handle(
    state: &TextBoxState,
    bounds: (f64, f64, f64, f64),
    point: (f64, f64),
    scale: f64,
) -> Option<TextBoxHandle> {
    let inv = 1.0 / scale.max(1e-3);
    let (hx, hy) = text_box_width_handle_pos(state, bounds);
    let handle_r = 9.0 * inv;
    if (point.0 - hx).abs() <= handle_r && (point.1 - hy).abs() <= handle_r {
        return Some(TextBoxHandle::ResizeWidth);
    }
    let pad = 18.0 * inv;
    if point.0 >= bounds.0 - pad
        && point.0 <= bounds.2 + pad
        && point.1 >= bounds.1 - pad
        && point.1 <= bounds.3 + pad
    {
        Some(TextBoxHandle::Move)
    } else {
        None
    }
}

/// Compute a clamped text box width after dragging the right-edge handle by `dx`.
pub(super) fn resize_text_box_width(
    orig_width: f64,
    dx: f64,
    min_width: f64,
    max_width: f64,
) -> f64 {
    let min_w = min_width.max(24.0);
    let max_w = max_width.max(min_w);
    (orig_width + dx).clamp(min_w, max_w)
}

// ---------------------------------------------------------------------------
// Callout Bubble (`DrawTool::Callout`)
// ---------------------------------------------------------------------------

/// Alias matching design terminology for callout annotation shapes.
pub type CalloutShape = CalloutState;

/// Speech / annotation callout bubble with pointer tail and optional caption.
#[derive(Clone, Debug)]
pub struct CalloutState {
    pub bubble_rect: (f64, f64, f64, f64),
    pub tail_tip: (f64, f64),
    pub corner_radius: f64,
    pub fill_color: gdk::RGBA,
    pub stroke_color: gdk::RGBA,
    pub stroke_width: f64,
    pub caption: String,
    pub font_family: String,
    pub font_size: f64,
    pub text_color: gdk::RGBA,
    pub text_align: TextAlign,
}

impl Default for CalloutState {
    fn default() -> Self {
        Self {
            bubble_rect: (0.0, 0.0, 180.0, 90.0),
            tail_tip: (40.0, 140.0),
            corner_radius: 14.0,
            fill_color: gdk::RGBA::new(1.0, 1.0, 1.0, 0.95),
            stroke_color: gdk::RGBA::new(0.15, 0.15, 0.18, 1.0),
            stroke_width: 3.0,
            caption: String::new(),
            font_family: "Sans".to_string(),
            font_size: 20.0,
            text_color: gdk::RGBA::new(0.1, 0.1, 0.12, 1.0),
            text_align: TextAlign::Center,
        }
    }
}

impl CalloutState {
    pub fn new(
        bubble_rect: (f64, f64, f64, f64),
        tail_tip: (f64, f64),
        fill_color: gdk::RGBA,
        stroke_color: gdk::RGBA,
        stroke_width: f64,
    ) -> Self {
        Self {
            bubble_rect,
            tail_tip,
            fill_color,
            stroke_color,
            stroke_width,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TailEdge {
    Top,
    Right,
    Bottom,
    Left,
}

/// Build a single continuous closed Cairo path joining a rounded rectangle
/// smoothly with a triangular pointer tail toward `callout.tail_tip`.
pub(super) fn callout_bubble_path(cr: &cairo::Context, callout: &CalloutState) -> bool {
    let (left, top, right, bottom) = normalized_selection(callout.bubble_rect);
    let w = right - left;
    let h = bottom - top;
    if w < 1.0 || h < 1.0 {
        return false;
    }

    let r = callout.corner_radius.max(0.0).min(w / 2.0).min(h / 2.0);
    let (tx, ty) = callout.tail_tip;

    let tip_inside = tx >= left && tx <= right && ty >= top && ty <= bottom;
    if tip_inside {
        append_rounded_rect_path(cr, left, top, w, h, r);
        return true;
    }

    let cx = (left + right) * 0.5;
    let cy = (top + bottom) * 0.5;
    let dx = tx - cx;
    let dy = ty - cy;
    let nx = dx.abs() / (w * 0.5).max(1.0);
    let ny = dy.abs() / (h * 0.5).max(1.0);

    let edge = if ny >= nx {
        if dy < 0.0 {
            TailEdge::Top
        } else {
            TailEdge::Bottom
        }
    } else if dx > 0.0 {
        TailEdge::Right
    } else {
        TailEdge::Left
    };

    let horiz_span = (w - 2.0 * r).max(0.0);
    let vert_span = (h - 2.0 * r).max(0.0);

    let tail_horiz = if matches!(edge, TailEdge::Top | TailEdge::Bottom) && horiz_span >= 4.0 {
        let base_w = (horiz_span * 0.32).clamp(10.0, 36.0).min(horiz_span);
        let half = base_w * 0.5;
        let center_x = tx.clamp(left + r + half, right - r - half);
        Some((center_x - half, center_x + half))
    } else {
        None
    };

    let tail_vert = if matches!(edge, TailEdge::Left | TailEdge::Right) && vert_span >= 4.0 {
        let base_h = (vert_span * 0.32).clamp(10.0, 36.0).min(vert_span);
        let half = base_h * 0.5;
        let center_y = ty.clamp(top + r + half, bottom - r - half);
        Some((center_y - half, center_y + half))
    } else {
        None
    };

    const KAPPA: f64 = 0.552_284_749_8;
    cr.new_sub_path();
    cr.move_to(left + r, top);

    // Top edge: left+r -> right-r
    if edge == TailEdge::Top
        && let Some((a, b)) = tail_horiz
    {
        cr.line_to(a, top);
        cr.line_to(tx, ty);
        cr.line_to(b, top);
    }
    cr.line_to(right - r, top);

    // Top-right corner
    if r > 0.5 {
        cr.curve_to(
            right - r + KAPPA * r,
            top,
            right,
            top + r - KAPPA * r,
            right,
            top + r,
        );
    }

    // Right edge: top+r -> bottom-r
    if edge == TailEdge::Right
        && let Some((a, b)) = tail_vert
    {
        cr.line_to(right, a);
        cr.line_to(tx, ty);
        cr.line_to(right, b);
    }
    cr.line_to(right, bottom - r);

    // Bottom-right corner
    if r > 0.5 {
        cr.curve_to(
            right,
            bottom - r + KAPPA * r,
            right - r + KAPPA * r,
            bottom,
            right - r,
            bottom,
        );
    }

    // Bottom edge: right-r -> left+r (drawn right-to-left)
    if edge == TailEdge::Bottom
        && let Some((a, b)) = tail_horiz
    {
        cr.line_to(b, bottom);
        cr.line_to(tx, ty);
        cr.line_to(a, bottom);
    }
    cr.line_to(left + r, bottom);

    // Bottom-left corner
    if r > 0.5 {
        cr.curve_to(
            left + r - KAPPA * r,
            bottom,
            left,
            bottom - r + KAPPA * r,
            left,
            bottom - r,
        );
    }

    // Left edge: bottom-r -> top+r (drawn bottom-to-top)
    if edge == TailEdge::Left
        && let Some((a, b)) = tail_vert
    {
        cr.line_to(left, b);
        cr.line_to(tx, ty);
        cr.line_to(left, a);
    }
    cr.line_to(left, top + r);

    // Top-left corner
    if r > 0.5 {
        cr.curve_to(
            left,
            top + r - KAPPA * r,
            left + r - KAPPA * r,
            top,
            left + r,
            top,
        );
    }

    cr.close_path();
    true
}

/// Render `callout` (filled/stroked bubble + tail, plus optional centered/wrapped caption text).
pub(super) fn draw_callout_bubble(cr: &cairo::Context, callout: &CalloutState) {
    let _ = cr.save();
    if !callout_bubble_path(cr, callout) {
        let _ = cr.restore();
        return;
    }

    let has_fill = callout.fill_color.alpha() > 0.0;
    let has_stroke = callout.stroke_width > 0.0 && callout.stroke_color.alpha() > 0.0;

    if has_fill {
        cr.set_source_rgba(
            callout.fill_color.red() as f64,
            callout.fill_color.green() as f64,
            callout.fill_color.blue() as f64,
            callout.fill_color.alpha() as f64,
        );
        if has_stroke {
            let _ = cr.fill_preserve();
        } else {
            let _ = cr.fill();
        }
    }

    if has_stroke {
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_width(callout.stroke_width);
        cr.set_source_rgba(
            callout.stroke_color.red() as f64,
            callout.stroke_color.green() as f64,
            callout.stroke_color.blue() as f64,
            callout.stroke_color.alpha() as f64,
        );
        let _ = cr.stroke();
    }

    if !callout.caption.trim().is_empty() {
        let (left, top, right, bottom) = normalized_selection(callout.bubble_rect);
        let pad = (callout.corner_radius * 0.35).max(8.0) + callout.stroke_width * 0.5;
        let inner_x = left + pad;
        let inner_y = top + pad;
        let inner_w = (right - left - pad * 2.0).max(1.0);
        let inner_h = (bottom - top - pad * 2.0).max(1.0);

        cr.rectangle(inner_x, inner_y, inner_w, inner_h);
        cr.clip();

        let layout = pangocairo::functions::create_layout(cr);
        let rel = configure_layout_common(
            &layout,
            &callout.caption,
            &callout.font_family,
            callout.font_size,
            false,
            false,
            false,
            false,
            callout.text_align,
            Some(inner_w),
        );
        let text_h = (rel.3 - rel.1).max(0.0);
        let text_y = inner_y + ((inner_h - text_h) * 0.5).max(0.0);

        cr.set_source_rgba(
            callout.text_color.red() as f64,
            callout.text_color.green() as f64,
            callout.text_color.blue() as f64,
            callout.text_color.alpha() as f64,
        );
        cr.move_to(inner_x, text_y);
        pangocairo::functions::show_layout(cr, &layout);
    }

    let _ = cr.restore();
}

/// Canvas-space bounding box `(x0, y0, x1, y1)` covering the callout body, tail, and stroke.
pub(super) fn callout_dirty_bounds(callout: &CalloutState) -> (f64, f64, f64, f64) {
    let (left, top, right, bottom) = normalized_selection(callout.bubble_rect);
    let pad = callout.stroke_width.max(0.0) + 4.0;
    (
        left.min(callout.tail_tip.0) - pad,
        top.min(callout.tail_tip.1) - pad,
        right.max(callout.tail_tip.0) + pad,
        bottom.max(callout.tail_tip.1) + pad,
    )
}

/// Interactive handle targets for editing a [`CalloutState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalloutHandle {
    TailTip,
    Move,
    Resize(SelectionHandle),
}

/// Hit-test `point` (image coords) against `callout`'s tail tip first, then bubble resize handles.
pub(super) fn hit_test_callout(
    callout: &CalloutState,
    point: (f64, f64),
    scale: f64,
) -> Option<CalloutHandle> {
    let inv = 1.0 / scale.max(1e-3);
    let tip_r = 10.0 * inv;
    if (point.0 - callout.tail_tip.0).hypot(point.1 - callout.tail_tip.1) <= tip_r {
        return Some(CalloutHandle::TailTip);
    }
    match hit_test_selection_handle(callout.bubble_rect, point, scale)? {
        SelectionHandle::Move => Some(CalloutHandle::Move),
        other => Some(CalloutHandle::Resize(other)),
    }
}

/// Return an updated [`CalloutState`] after dragging `handle` by `(dx, dy)` from `orig`.
pub(super) fn drag_callout_handle(
    orig: &CalloutState,
    handle: CalloutHandle,
    dx: f64,
    dy: f64,
) -> CalloutState {
    let mut next = orig.clone();
    match handle {
        CalloutHandle::TailTip => {
            next.tail_tip = (orig.tail_tip.0 + dx, orig.tail_tip.1 + dy);
        }
        CalloutHandle::Move => {
            next.bubble_rect = resize_selection_bounds(orig.bubble_rect, SelectionHandle::Move, dx, dy);
            next.tail_tip = (orig.tail_tip.0 + dx, orig.tail_tip.1 + dy);
        }
        CalloutHandle::Resize(sel_handle) => {
            next.bubble_rect = resize_selection_bounds(orig.bubble_rect, sel_handle, dx, dy);
        }
    }
    next
}

/// Draw interactive resize handles and tail-tip handle for an active callout overlay.
pub(super) fn draw_callout_handles(
    cr: &cairo::Context,
    callout: &CalloutState,
    scale: f64,
) {
    super::tools::draw_selection_handles(cr, callout.bubble_rect, scale);

    let inv = 1.0 / scale.max(1e-3);
    let _ = cr.save();
    cr.new_sub_path();
    cr.arc(
        callout.tail_tip.0,
        callout.tail_tip.1,
        4.5 * inv,
        0.0,
        std::f64::consts::TAU,
    );
    cr.set_source_rgba(1.0, 0.78, 0.18, 1.0);
    let _ = cr.fill_preserve();
    cr.set_line_width(1.5 * inv);
    cr.set_source_rgba(0.15, 0.15, 0.18, 0.95);
    let _ = cr.stroke();
    let _ = cr.restore();
}
