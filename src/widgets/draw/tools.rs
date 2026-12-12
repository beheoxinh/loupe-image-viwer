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

//! Drawing tools, shapes, stroke overlays, and scanline flood fill.

use std::collections::HashMap;

use crate::deps::*;

use super::history::{Dirty, UndoSnapshot};
use super::layers::{BlendMode, blend_pixel_premul};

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
    Hand,
    Crop,
    Redact,
    Clone,
    Callout,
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

/// Line dash pattern style (consumed by WS-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StrokeStyle {
    #[default]
    Solid,
    Dashed,
    Dotted,
}

/// Shape fill behavior (consumed by WS-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillMode {
    #[default]
    StrokeOnly,
    FillOnly,
    FillAndStroke,
}

/// Privacy redaction mode (consumed by WS-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedactMode {
    #[default]
    Pixelate,
    SolidBlack,
}

pub(super) const STROKE_TILE_SIZE: i32 = 256;

pub(super) struct StrokeTileOverlay {
    pub(super) tiles: HashMap<(i32, i32), cairo::ImageSurface>,
    pub(super) dirty_rect: Option<(i32, i32, i32, i32)>,
}

pub(super) struct FloatingSelection {
    pub(super) surface: cairo::ImageSurface,
    pub(super) start_pos: (f64, f64),
    pub(super) current_pos: (f64, f64),
    pub(super) width: f64,
    pub(super) height: f64,
    pub(super) src_undo: UndoSnapshot,
    pub(super) orig_selection: Option<(f64, f64, f64, f64)>,
}

#[derive(Clone, Copy)]
pub(super) struct Preview {
    pub(super) tool: DrawTool,
    pub(super) start_widget: (f64, f64),
    pub(super) start_image: (f64, f64),
    pub(super) current_image: (f64, f64),
}

#[derive(Clone, Copy)]
pub(super) struct Stroke {
    pub(super) tool: DrawTool,
    pub(super) start_widget: (f64, f64),
    pub(super) last_image: (f64, f64),
    pub(super) moved: bool,
}

pub(super) fn tool_cursor(tool: DrawTool) -> &'static str {
    match tool {
        DrawTool::Text => "text",
        DrawTool::Picker => "cell",
        DrawTool::Move => "default",
        DrawTool::Hand => "grab",
        _ => "crosshair",
    }
}

pub(super) fn paint_stroke_tiles(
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

pub(super) fn draw_selection(
    cr: &cairo::Context,
    start: &(f64, f64),
    end: &(f64, f64),
    scale: f64,
) {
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

pub(super) fn normalized_selection(
    (x0, y0, x1, y1): (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

pub(super) fn constrain_point(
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
pub(super) fn dirty_rect((x0, y0, x1, y1): (f64, f64, f64, f64)) -> Dirty {
    let (x0, y0, x1, y1) = normalized_selection((x0, y0, x1, y1));
    Dirty::Rect(x0, y0, x1, y1)
}

/// Region a drag-created shape can touch, including its stroke width and the
/// arrow head, which sticks out beyond the drag itself.
pub(super) fn shape_dirty(
    tool: DrawTool,
    line_width: f64,
    start: (f64, f64),
    end: (f64, f64),
) -> Dirty {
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
pub(super) fn stroke_line_width(tool: DrawTool, line_width: f64) -> f64 {
    match tool {
        DrawTool::Pencil => 1.5,
        DrawTool::Highlight => line_width * 2.,
        _ => line_width,
    }
}

/// Apply line dash pattern and cap style for the given [`StrokeStyle`].
pub(super) fn apply_stroke_style(cr: &cairo::Context, style: StrokeStyle, line_width: f64) {
    let w = line_width.max(0.5);
    match style {
        StrokeStyle::Solid => {
            cr.set_dash(&[], 0.0);
            cr.set_line_cap(cairo::LineCap::Round);
        }
        StrokeStyle::Dashed => {
            let dash = (w * 3.0).max(6.0);
            let gap = (w * 2.0).max(4.0);
            cr.set_dash(&[dash, gap], 0.0);
            cr.set_line_cap(cairo::LineCap::Butt);
        }
        StrokeStyle::Dotted => {
            // Near-zero dash with Round cap yields crisp circular dots spaced evenly.
            let gap = (w * 2.0).max(3.0);
            cr.set_dash(&[0.01, gap], 0.0);
            cr.set_line_cap(cairo::LineCap::Round);
        }
    }
}

/// Execute fill and/or stroke over the path produced by `build_path`,
/// grouping translucent `FillAndStroke` operations to avoid double-alpha overlap.
#[allow(clippy::too_many_arguments)]
fn render_styled_path(
    cr: &cairo::Context,
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    stroke_style: StrokeStyle,
    fill_mode: FillMode,
    build_path: impl FnOnce(&cairo::Context) -> bool,
) {
    let do_fill = matches!(fill_mode, FillMode::FillOnly | FillMode::FillAndStroke);
    let do_stroke = matches!(fill_mode, FillMode::StrokeOnly | FillMode::FillAndStroke);
    if !do_fill && !do_stroke {
        return;
    }

    let _ = cr.save();
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_width(width);
    apply_stroke_style(cr, stroke_style, width);

    let same_translucent = do_fill
        && do_stroke
        && stroke_color == fill_color
        && stroke_color[3] < 1.0 - f64::EPSILON;

    if same_translucent {
        let [r, g, b, a] = stroke_color;
        cr.push_group();
        cr.set_source_rgba(r, g, b, 1.0);
        if !build_path(cr) {
            let _ = cr.pop_group_to_source();
            let _ = cr.restore();
            return;
        }
        let _ = cr.fill_preserve();
        let _ = cr.stroke();
        if cr.pop_group_to_source().is_ok() {
            let _ = cr.paint_with_alpha(a);
        }
    } else {
        if !build_path(cr) {
            let _ = cr.restore();
            return;
        }
        if do_fill {
            let [fr, fg, fb, fa] = fill_color;
            cr.set_source_rgba(fr, fg, fb, fa);
            if do_stroke {
                let _ = cr.fill_preserve();
            } else {
                let _ = cr.fill();
            }
        }
        if do_stroke {
            let [sr, sg, sb, sa] = stroke_color;
            cr.set_source_rgba(sr, sg, sb, sa);
            let _ = cr.stroke();
        }
    }

    let _ = cr.restore();
}

pub(super) fn paint_shape(
    cr: &cairo::Context,
    tool: DrawTool,
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    color: [f64; 4],
    fill_shape: bool,
) {
    let fill_mode = if (fill_shape
        && matches!(
            tool,
            DrawTool::Rectangle | DrawTool::RoundedRectangle | DrawTool::Ellipse
        ))
        || tool == DrawTool::Arrow
    {
        FillMode::FillAndStroke
    } else {
        FillMode::StrokeOnly
    };
    paint_shape_styled(
        cr,
        tool,
        start,
        end,
        width,
        color,
        color,
        StrokeStyle::Solid,
        fill_mode,
    );
}

/// Paint a shape tool honoring both [`StrokeStyle`] and [`FillMode`].
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_shape_styled(
    cr: &cairo::Context,
    tool: DrawTool,
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    stroke_style: StrokeStyle,
    fill_mode: FillMode,
) {
    match tool {
        DrawTool::Line => draw_line(cr, start, end, width, stroke_color, stroke_style, fill_mode),
        DrawTool::Arrow => draw_arrow(
            cr,
            start,
            end,
            width,
            stroke_color,
            fill_color,
            stroke_style,
            fill_mode,
        ),
        DrawTool::Rectangle => draw_rectangle(
            cr,
            start,
            end,
            width,
            stroke_color,
            fill_color,
            stroke_style,
            fill_mode,
        ),
        DrawTool::RoundedRectangle => draw_rounded_rect(
            cr,
            start,
            end,
            None,
            width,
            stroke_color,
            fill_color,
            stroke_style,
            fill_mode,
        ),
        DrawTool::Ellipse => draw_circle(
            cr,
            start,
            end,
            width,
            stroke_color,
            fill_color,
            stroke_style,
            fill_mode,
        ),
        _ => {}
    }
}

/// Draw a straight line segment honoring [`StrokeStyle`] (and [`FillMode`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_line(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    color: [f64; 4],
    style: StrokeStyle,
    _fill_mode: FillMode,
) {
    // A 1D line has no interior area, so always stroke using the requested style.
    render_styled_path(
        cr,
        width,
        color,
        color,
        style,
        FillMode::StrokeOnly,
        |cr| {
            cr.move_to(start.0, start.1);
            cr.line_to(end.0, end.1);
            true
        },
    );
}

/// Draw an arrow from `start` to `end` honoring [`StrokeStyle`] and [`FillMode`].
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_arrow(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    style: StrokeStyle,
    fill_mode: FillMode,
) {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let length = dx.hypot(dy);
    if length < 0.5 {
        return;
    }

    let head = (width * 4.).clamp(8., 64.).min(length);
    let angle = dy.atan2(dx);
    let spread = std::f64::consts::PI / 7.;
    let shaft_x = end.0 - head * 0.85 * angle.cos();
    let shaft_y = end.1 - head * 0.85 * angle.sin();
    let left = (
        end.0 - head * (angle - spread).cos(),
        end.1 - head * (angle - spread).sin(),
    );
    let right = (
        end.0 - head * (angle + spread).cos(),
        end.1 - head * (angle + spread).sin(),
    );

    let same_translucent = fill_mode == FillMode::FillAndStroke
        && stroke_color == fill_color
        && stroke_color[3] < 1.0 - f64::EPSILON;

    let _ = cr.save();
    if same_translucent {
        cr.push_group();
        let solid = [stroke_color[0], stroke_color[1], stroke_color[2], 1.0];
        draw_arrow_parts(
            cr,
            start,
            end,
            (shaft_x, shaft_y),
            left,
            right,
            width,
            solid,
            solid,
            style,
            fill_mode,
        );
        if cr.pop_group_to_source().is_ok() {
            let _ = cr.paint_with_alpha(stroke_color[3]);
        }
    } else {
        draw_arrow_parts(
            cr,
            start,
            end,
            (shaft_x, shaft_y),
            left,
            right,
            width,
            stroke_color,
            fill_color,
            style,
            fill_mode,
        );
    }
    let _ = cr.restore();
}

#[allow(clippy::too_many_arguments)]
fn draw_arrow_parts(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    shaft_end: (f64, f64),
    left: (f64, f64),
    right: (f64, f64),
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    style: StrokeStyle,
    fill_mode: FillMode,
) {
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_width(width);
    apply_stroke_style(cr, style, width);

    // Shaft is always stroked (using fill_color if FillOnly so arrow remains visible).
    let shaft_col = if fill_mode == FillMode::FillOnly {
        fill_color
    } else {
        stroke_color
    };
    cr.set_source_rgba(shaft_col[0], shaft_col[1], shaft_col[2], shaft_col[3]);
    cr.move_to(start.0, start.1);
    cr.line_to(shaft_end.0, shaft_end.1);
    let _ = cr.stroke();

    // Triangular arrowhead uses solid stroke style for crisp corners.
    cr.set_dash(&[], 0.0);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.move_to(end.0, end.1);
    cr.line_to(left.0, left.1);
    cr.line_to(right.0, right.1);
    cr.close_path();

    match fill_mode {
        FillMode::StrokeOnly => {
            cr.set_source_rgba(
                stroke_color[0],
                stroke_color[1],
                stroke_color[2],
                stroke_color[3],
            );
            let _ = cr.stroke();
        }
        FillMode::FillOnly => {
            cr.set_source_rgba(fill_color[0], fill_color[1], fill_color[2], fill_color[3]);
            let _ = cr.fill();
        }
        FillMode::FillAndStroke => {
            cr.set_source_rgba(fill_color[0], fill_color[1], fill_color[2], fill_color[3]);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(
                stroke_color[0],
                stroke_color[1],
                stroke_color[2],
                stroke_color[3],
            );
            let _ = cr.stroke();
        }
    }
}

/// Draw a rectangle bounded by `start` and `end`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_rectangle(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    style: StrokeStyle,
    fill_mode: FillMode,
) {
    render_styled_path(
        cr,
        width,
        stroke_color,
        fill_color,
        style,
        fill_mode,
        |cr| {
            cr.rectangle(
                start.0.min(end.0),
                start.1.min(end.1),
                (end.0 - start.0).abs(),
                (end.1 - start.1).abs(),
            );
            true
        },
    );
}

/// Draw a rounded rectangle bounded by `start` and `end`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_rounded_rect(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    radius: Option<f64>,
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    style: StrokeStyle,
    fill_mode: FillMode,
) {
    render_styled_path(
        cr,
        width,
        stroke_color,
        fill_color,
        style,
        fill_mode,
        |cr| {
            rounded_rect_path_with_radius(cr, start.0, start.1, end.0, end.1, width, radius);
            true
        },
    );
}

/// Draw an ellipse / circle bounded by `start` and `end`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_circle(
    cr: &cairo::Context,
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    style: StrokeStyle,
    fill_mode: FillMode,
) {
    render_styled_path(
        cr,
        width,
        stroke_color,
        fill_color,
        style,
        fill_mode,
        |cr| {
            ellipse_path(cr, start.0, start.1, end.0, end.1);
            true
        },
    );
}

/// Compute vertices of a regular `sides`-gon centered at `center`.
pub(super) fn regular_polygon_points(
    center: (f64, f64),
    radius: f64,
    sides: usize,
    rotation_rad: f64,
) -> Vec<(f64, f64)> {
    let n = sides.max(3);
    let r = radius.max(0.5);
    (0..n)
        .map(|i| {
            let angle = rotation_rad + (i as f64) * std::f64::consts::TAU / (n as f64);
            (center.0 + r * angle.cos(), center.1 + r * angle.sin())
        })
        .collect()
}

/// Draw an arbitrary polygon or polyline honoring [`StrokeStyle`] and [`FillMode`].
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_polygon(
    cr: &cairo::Context,
    points: &[(f64, f64)],
    closed: bool,
    width: f64,
    stroke_color: [f64; 4],
    fill_color: [f64; 4],
    style: StrokeStyle,
    fill_mode: FillMode,
) {
    if points.len() < 2 {
        return;
    }
    let effective_mode = if closed {
        fill_mode
    } else {
        FillMode::StrokeOnly
    };
    render_styled_path(
        cr,
        width,
        stroke_color,
        fill_color,
        style,
        effective_mode,
        |cr| {
            cr.move_to(points[0].0, points[0].1);
            for &(x, y) in &points[1..] {
                cr.line_to(x, y);
            }
            if closed {
                cr.close_path();
            }
            true
        },
    );
}

fn rounded_rect_path_with_radius(
    cr: &cairo::Context,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    line_width: f64,
    explicit_radius: Option<f64>,
) {
    let left = x0.min(x1);
    let top = y0.min(y1);
    let width = (x1 - x0).abs();
    let height = (y1 - y0).abs();
    let radius = explicit_radius.unwrap_or_else(|| (line_width * 3.).clamp(6., 48.));
    append_rounded_rect_path(cr, left, top, width, height, radius);
}

/// Append a rounded rectangle path `(left, top, width, height)` with corner `radius` to `cr`.
pub(super) fn append_rounded_rect_path(
    cr: &cairo::Context,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    radius: f64,
) {
    let r = radius.max(0.0).min(width / 2.).min(height / 2.);
    if r <= 0.5 {
        cr.rectangle(left, top, width, height);
        return;
    }

    const KAPPA: f64 = 0.552_284_749_8;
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

pub(super) fn draw_preview(
    cr: &cairo::Context,
    preview: &Preview,
    color: &gdk::RGBA,
    width: f64,
    fill_shape: bool,
    selection: Option<(f64, f64, f64, f64)>,
) {
    let fill_mode = if (fill_shape
        && matches!(
            preview.tool,
            DrawTool::Rectangle | DrawTool::RoundedRectangle | DrawTool::Ellipse
        ))
        || preview.tool == DrawTool::Arrow
    {
        FillMode::FillAndStroke
    } else {
        FillMode::StrokeOnly
    };
    draw_preview_styled(
        cr,
        preview,
        color,
        color,
        width,
        StrokeStyle::Solid,
        fill_mode,
        selection,
    );
}

/// Draw a live drag preview honoring [`StrokeStyle`] and [`FillMode`].
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_preview_styled(
    cr: &cairo::Context,
    preview: &Preview,
    stroke_color: &gdk::RGBA,
    fill_color: &gdk::RGBA,
    width: f64,
    stroke_style: StrokeStyle,
    fill_mode: FillMode,
    selection: Option<(f64, f64, f64, f64)>,
) {
    let _ = cr.save();
    if let Some(sel) = selection {
        let (sx0, sy0, sx1, sy1) = normalized_selection(sel);
        cr.rectangle(sx0, sy0, sx1 - sx0, sy1 - sy0);
        cr.clip();
    }

    paint_shape_styled(
        cr,
        preview.tool,
        preview.start_image,
        preview.current_image,
        width,
        [
            stroke_color.red() as f64,
            stroke_color.green() as f64,
            stroke_color.blue() as f64,
            stroke_color.alpha() as f64,
        ],
        [
            fill_color.red() as f64,
            fill_color.green() as f64,
            fill_color.blue() as f64,
            fill_color.alpha() as f64,
        ],
        stroke_style,
        fill_mode,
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

pub(super) fn rgba_to_premultiplied_bgra(color: gdk::RGBA) -> [u8; 4] {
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

pub(super) type FloodFillSpan = (usize, usize, usize);
pub(super) type FloodFillResult = (Vec<FloodFillSpan>, (usize, usize, usize, usize));

/// Convert a `0..=100` percentage tolerance into an `8`-bit channel delta (`0..=255`).
#[inline]
pub(super) fn tolerance_percent_to_u8(tolerance_0_100: u8) -> u8 {
    ((tolerance_0_100.min(100) as u32 * 255 + 50) / 100) as u8
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_flood_fill(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    start_x: usize,
    start_y: usize,
    new_pixel: [u8; 4],
    bounds: Option<(usize, usize, usize, usize)>,
) -> Option<FloodFillResult> {
    collect_flood_fill_with_tolerance_u8(
        data,
        width,
        height,
        stride,
        start_x,
        start_y,
        new_pixel,
        bounds,
        24,
        false,
    )
}

/// Collect flood-fill spans with configurable `0..=100` tolerance and contiguous vs global mode.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_flood_fill_with_options(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    start_x: usize,
    start_y: usize,
    new_pixel: [u8; 4],
    bounds: Option<(usize, usize, usize, usize)>,
    tolerance_0_100: u8,
    global: bool,
) -> Option<FloodFillResult> {
    collect_flood_fill_with_tolerance_u8(
        data,
        width,
        height,
        stride,
        start_x,
        start_y,
        new_pixel,
        bounds,
        tolerance_percent_to_u8(tolerance_0_100),
        global,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_flood_fill_with_tolerance_u8(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    start_x: usize,
    start_y: usize,
    new_pixel: [u8; 4],
    bounds: Option<(usize, usize, usize, usize)>,
    tolerance: u8,
    global: bool,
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
    if index + 4 > data.len() || stride < max_x.checked_mul(4)? || data.len() < max_y.checked_mul(stride)? {
        return None;
    }
    let target = [data[index], data[index + 1], data[index + 2], data[index + 3]];
    if target == new_pixel && tolerance == 0 {
        return None;
    }

    let target_straight = unpremultiply_pixel(target);
    let region_w = max_x - min_x;
    let region_h = max_y - min_y;
    let total_pixels = region_w.checked_mul(region_h)?;

    let is_match = |x: usize, y: usize| -> bool {
        let idx = y * stride + x * 4;
        let pixel = [data[idx], data[idx + 1], data[idx + 2], data[idx + 3]];
        pixel_matches(pixel, target, target_straight, tolerance)
    };

    if target == new_pixel && tolerance > 0 {
        // Still allow filling nearby within tolerance unless every matching pixel already equals new_pixel.
        if !global && tolerance == 24 {
            return None;
        }
    }

    let mut spans = Vec::with_capacity(64);
    let mut bbox = (usize::MAX, usize::MAX, 0usize, 0usize);

    if global {
        let mut any_changed = false;
        for y in min_y..max_y {
            let mut x = min_x;
            while x < max_x {
                if !is_match(x, y) {
                    x += 1;
                    continue;
                }
                let span_left = x;
                while x < max_x && is_match(x, y) {
                    let idx = y * stride + x * 4;
                    if data[idx..idx + 4] != new_pixel {
                        any_changed = true;
                    }
                    x += 1;
                }
                let span_right = x - 1;
                spans.push((y, span_left, span_right));
                bbox.0 = bbox.0.min(span_left);
                bbox.1 = bbox.1.min(y);
                bbox.2 = bbox.2.max(span_right);
                bbox.3 = bbox.3.max(y);
            }
        }
        return (any_changed && !spans.is_empty()).then_some((spans, bbox));
    }

    if target == new_pixel {
        return None;
    }

    let mut visited = BitSet::new(total_pixels);
    let mut stack = Vec::with_capacity(256);
    stack.push((start_x, start_y));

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

pub(super) fn apply_flood_fill_spans(
    data: &mut [u8],
    stride: usize,
    spans: &[FloodFillSpan],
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

/// Write previously collected flood-fill spans into `surface` and mark the affected area dirty.
///
/// Used directly by [`super::LpDrawCanvas`] after a read-only probe so a bucket fill only walks
/// the surface once, and shared by test flood-fill helpers.
pub(super) fn apply_flood_fill_to_surface(
    surface: &mut cairo::ImageSurface,
    spans: &[FloodFillSpan],
    (min_x, min_y, max_x, max_y): (usize, usize, usize, usize),
    new_pixel: [u8; 4],
) -> Option<(i32, i32, i32, i32)> {
    if spans.is_empty() {
        return None;
    }
    surface.flush();
    let stride = surface.stride().max(0) as usize;
    {
        let mut data = surface.data().ok()?;
        apply_flood_fill_spans(&mut data, stride, spans, new_pixel);
    }
    surface.mark_dirty();
    Some((
        min_x as i32,
        min_y as i32,
        (max_x - min_x + 1) as i32,
        (max_y - min_y + 1) as i32,
    ))
}

/// Flood-fill a Cairo `ImageSurface` at `(x, y)` with `fill_rgba`, `0..=100` tolerance,
/// and contiguous (`global == false`) vs global (`global == true`) replacement.
/// Returns the dirty rectangle `(rx, ry, rw, rh)` if any pixel changed.
#[cfg(test)]
pub(super) fn flood_fill_rgba_with_options(
    surface: &mut cairo::ImageSurface,
    x: i32,
    y: i32,
    fill_rgba: gdk::RGBA,
    tolerance_0_100: u8,
    global: bool,
) -> Option<(i32, i32, i32, i32)> {
    flood_fill_rgba_with_bounds(surface, x, y, fill_rgba, None, tolerance_0_100, global)
}

/// Selection-clipped variant of [`flood_fill_rgba_with_options`].
#[cfg(test)]
pub(super) fn flood_fill_rgba_with_bounds(
    surface: &mut cairo::ImageSurface,
    x: i32,
    y: i32,
    fill_rgba: gdk::RGBA,
    bounds: Option<(usize, usize, usize, usize)>,
    tolerance_0_100: u8,
    global: bool,
) -> Option<(i32, i32, i32, i32)> {
    surface.flush();
    let width = surface.width();
    let height = surface.height();
    if width <= 0 || height <= 0 || x < 0 || y < 0 || x >= width || y >= height {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let stride = surface.stride().max(0) as usize;
    let new_pixel = rgba_to_premultiplied_bgra(fill_rgba);

    let (spans, bbox) = {
        let data = surface.data().ok()?;
        collect_flood_fill_with_options(
            &data,
            w,
            h,
            stride,
            x as usize,
            y as usize,
            new_pixel,
            bounds,
            tolerance_0_100,
            global,
        )?
    };

    apply_flood_fill_to_surface(surface, &spans, bbox, new_pixel)
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn flood_fill(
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

// ---------------------------------------------------------------------------
// Quadratic Midpoint Bézier Stroke Smoothing
// ---------------------------------------------------------------------------

#[inline]
fn midpoint(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}

/// Degree-elevate a quadratic Bézier curve `(p0, ctrl, p2)` into cubic control points `(c1, c2, p2)`.
#[inline]
pub(super) fn quad_to_cubic(
    p0: (f64, f64),
    ctrl: (f64, f64),
    p2: (f64, f64),
) -> ((f64, f64), (f64, f64), (f64, f64)) {
    let c1 = (
        p0.0 + (2.0 / 3.0) * (ctrl.0 - p0.0),
        p0.1 + (2.0 / 3.0) * (ctrl.1 - p0.1),
    );
    let c2 = (
        p2.0 + (2.0 / 3.0) * (ctrl.0 - p2.0),
        p2.1 + (2.0 / 3.0) * (ctrl.1 - p2.1),
    );
    (c1, c2, p2)
}

/// Single incremental curve primitive emitted by [`SmoothStroke`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum SmoothStep {
    Dot((f64, f64)),
    Line((f64, f64), (f64, f64)),
    Quad {
        start: (f64, f64),
        control: (f64, f64),
        end: (f64, f64),
    },
}

impl SmoothStep {
    /// Conservative image-space bounding box `(x0, y0, x1, y1)` expanded by `margin`.
    pub(super) fn dirty_bounds(&self, margin: f64) -> (f64, f64, f64, f64) {
        match *self {
            SmoothStep::Dot(p) => (p.0 - margin, p.1 - margin, p.0 + margin, p.1 + margin),
            SmoothStep::Line(a, b) => (
                a.0.min(b.0) - margin,
                a.1.min(b.1) - margin,
                a.0.max(b.0) + margin,
                a.1.max(b.1) + margin,
            ),
            SmoothStep::Quad {
                start,
                control,
                end,
            } => (
                start.0.min(control.0).min(end.0) - margin,
                start.1.min(control.1).min(end.1) - margin,
                start.0.max(control.0).max(end.0) + margin,
                start.1.max(control.1).max(end.1) + margin,
            ),
        }
    }

    /// Append this step to `cr` and stroke it.
    pub(super) fn stroke_to(&self, cr: &cairo::Context) {
        match *self {
            SmoothStep::Dot(p) => {
                cr.move_to(p.0, p.1);
                cr.line_to(p.0, p.1);
            }
            SmoothStep::Line(a, b) => {
                cr.move_to(a.0, a.1);
                cr.line_to(b.0, b.1);
            }
            SmoothStep::Quad {
                start,
                control,
                end,
            } => {
                let (c1, c2, p2) = quad_to_cubic(start, control, end);
                cr.move_to(start.0, start.1);
                cr.curve_to(c1.0, c1.1, c2.0, c2.1, p2.0, p2.1);
            }
        }
        let _ = cr.stroke();
    }

    /// Sample points spaced approximately `spacing` pixels apart along this step.
    pub(super) fn sample_points(&self, spacing: f64) -> Vec<(f64, f64)> {
        let step = spacing.max(0.5);
        match *self {
            SmoothStep::Dot(p) => vec![p],
            SmoothStep::Line(a, b) => {
                let len = (b.0 - a.0).hypot(b.1 - a.1);
                let count = (len / step).ceil().max(1.0) as usize;
                (0..=count)
                    .map(|i| {
                        let t = i as f64 / count as f64;
                        (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
                    })
                    .collect()
            }
            SmoothStep::Quad {
                start,
                control,
                end,
            } => {
                let approx_len = (control.0 - start.0).hypot(control.1 - start.1)
                    + (end.0 - control.0).hypot(end.1 - control.1);
                let count = (approx_len / step).ceil().max(2.0) as usize;
                (0..=count)
                    .map(|i| {
                        let t = i as f64 / count as f64;
                        let u = 1.0 - t;
                        let x = u * u * start.0 + 2.0 * u * t * control.0 + t * t * end.0;
                        let y = u * u * start.1 + 2.0 * u * t * control.1 + t * t * end.1;
                        (x, y)
                    })
                    .collect()
            }
        }
    }
}

/// Incremental quadratic midpoint Bézier stroke point interpolator/builder.
#[derive(Debug, Clone, Default)]
pub(super) struct SmoothStroke {
    points: Vec<(f64, f64)>,
}

impl SmoothStroke {
    pub(super) fn new() -> Self {
        Self { points: Vec::new() }
    }

    pub(super) fn with_start(x: f64, y: f64) -> Self {
        Self {
            points: vec![(x, y)],
        }
    }

    pub(super) fn clear(&mut self) {
        self.points.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.points.len()
    }

    pub(super) fn points(&self) -> &[(f64, f64)] {
        &self.points
    }

    /// Record `(x, y)` and return the newly completed incremental curve segment.
    pub(super) fn push_point(&mut self, x: f64, y: f64) -> Option<SmoothStep> {
        let p = (x, y);
        if let Some(&last) = self.points.last()
            && (p.0 - last.0).hypot(p.1 - last.1) < 0.25
        {
            return None;
        }
        self.points.push(p);
        let n = self.points.len();
        match n {
            1 => Some(SmoothStep::Dot(p)),
            2 => {
                let m0 = midpoint(self.points[0], self.points[1]);
                Some(SmoothStep::Line(self.points[0], m0))
            }
            _ => {
                let p0 = self.points[n - 3];
                let p1 = self.points[n - 2];
                let p2 = self.points[n - 1];
                Some(SmoothStep::Quad {
                    start: midpoint(p0, p1),
                    control: p1,
                    end: midpoint(p1, p2),
                })
            }
        }
    }

    /// Emit the trailing half-segment connecting the final midpoint to the last point.
    pub(super) fn finish(&self) -> Option<SmoothStep> {
        let n = self.points.len();
        if n >= 2 {
            let last = self.points[n - 1];
            let m = midpoint(self.points[n - 2], last);
            Some(SmoothStep::Line(m, last))
        } else {
            None
        }
    }

    /// Build the full continuous smooth path across all recorded points on `cr`.
    pub(super) fn build_path(&self, cr: &cairo::Context) -> bool {
        match self.points.len() {
            0 => false,
            1 => {
                let p = self.points[0];
                cr.move_to(p.0, p.1);
                cr.line_to(p.0, p.1);
                true
            }
            2 => {
                cr.move_to(self.points[0].0, self.points[0].1);
                cr.line_to(self.points[1].0, self.points[1].1);
                true
            }
            n => {
                let m0 = midpoint(self.points[0], self.points[1]);
                cr.move_to(self.points[0].0, self.points[0].1);
                cr.line_to(m0.0, m0.1);
                for i in 1..n - 1 {
                    let m_prev = midpoint(self.points[i - 1], self.points[i]);
                    let ctrl = self.points[i];
                    let m_next = midpoint(ctrl, self.points[i + 1]);
                    let (c1, c2, end) = quad_to_cubic(m_prev, ctrl, m_next);
                    cr.curve_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                }
                let last = self.points[n - 1];
                cr.line_to(last.0, last.1);
                true
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Soft Radial Brush vs Hard Pixel Pencil
// ---------------------------------------------------------------------------

#[inline]
fn radial_falloff(dist: f64, radius: f64, softness: f64) -> f64 {
    let norm = dist / radius.max(0.5);
    if norm >= 1.0 {
        return 0.0;
    }
    let hard_r = 1.0 - softness.clamp(0.0, 1.0);
    if norm <= hard_r {
        1.0
    } else {
        let t = (norm - hard_r) / (1.0 - hard_r).max(1e-6);
        1.0 - t * t * (3.0 - 2.0 * t)
    }
}

/// Build a premultiplied `ARgb32` radial soft-brush dab stamp centered in the surface.
pub(super) fn create_radial_brush_dab(
    radius: f64,
    softness: f64,
    color: [f64; 4],
) -> Option<cairo::ImageSurface> {
    let r = radius.max(0.5);
    let soft = softness.clamp(0.0, 1.0);
    let dim = (r * 2.0).ceil() as i32 + 2;
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, dim, dim).ok()?;
    let stride = surf.stride().max(0) as usize;
    let center = dim as f64 * 0.5;
    let [red, green, blue, alpha] = [
        color[0].clamp(0.0, 1.0),
        color[1].clamp(0.0, 1.0),
        color[2].clamp(0.0, 1.0),
        color[3].clamp(0.0, 1.0),
    ];

    {
        let mut data = surf.data().ok()?;
        for y in 0..dim as usize {
            let dy = (y as f64 + 0.5) - center;
            let row_off = y * stride;
            for x in 0..dim as usize {
                let dx = (x as f64 + 0.5) - center;
                let w = radial_falloff(dx.hypot(dy), r, soft);
                if w <= 0.0 {
                    continue;
                }
                let a = (w * alpha * 255.0).round().clamp(0.0, 255.0) as u8;
                let a_f = a as f64 / 255.0;
                let off = row_off + x * 4;
                data[off] = ((blue * a_f * 255.0).round() as u8).min(a);
                data[off + 1] = ((green * a_f * 255.0).round() as u8).min(a);
                data[off + 2] = ((red * a_f * 255.0).round() as u8).min(a);
                data[off + 3] = a;
            }
        }
    }
    surf.mark_dirty();
    Some(surf)
}

/// Build an `A8` radial alpha mask surface for soft brush stamping via `cr.mask_surface`.
pub(super) fn create_radial_alpha_mask(radius: f64, softness: f64) -> Option<cairo::ImageSurface> {
    let r = radius.max(0.5);
    let soft = softness.clamp(0.0, 1.0);
    let dim = (r * 2.0).ceil() as i32 + 2;
    let mut surf = cairo::ImageSurface::create(cairo::Format::A8, dim, dim).ok()?;
    let stride = surf.stride().max(0) as usize;
    let center = dim as f64 * 0.5;

    {
        let mut data = surf.data().ok()?;
        for y in 0..dim as usize {
            let dy = (y as f64 + 0.5) - center;
            let row_off = y * stride;
            for x in 0..dim as usize {
                let dx = (x as f64 + 0.5) - center;
                let w = radial_falloff(dx.hypot(dy), r, soft);
                data[row_off + x] = (w * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    surf.mark_dirty();
    Some(surf)
}

/// Stamp a pre-rendered radial dab centered at `(x, y)` on `cr`.
pub(super) fn stamp_soft_dab(cr: &cairo::Context, dab: &cairo::ImageSurface, x: f64, y: f64) {
    let ox = x - dab.width() as f64 * 0.5;
    let oy = y - dab.height() as f64 * 0.5;
    let _ = cr.set_source_surface(dab, ox, oy);
    let _ = cr.paint();
}

/// Paint a soft radial brush segment between `from` and `to` using overlapping feathered dabs.
pub(super) fn paint_soft_brush_stroke(
    cr: &cairo::Context,
    from: (f64, f64),
    to: (f64, f64),
    line_width: f64,
    softness: f64,
    color: [f64; 4],
) {
    let step = SmoothStep::Line(from, to);
    paint_soft_brush_step(cr, &step, line_width, softness, color);
}

/// Paint a soft radial brush [`SmoothStep`] using spaced feathered dabs.
pub(super) fn paint_soft_brush_step(
    cr: &cairo::Context,
    step: &SmoothStep,
    line_width: f64,
    softness: f64,
    color: [f64; 4],
) {
    let radius = (line_width * 0.5).max(0.5);
    let Some(dab) = create_radial_brush_dab(radius, softness, color) else {
        return;
    };
    let spacing = (radius * 0.25).clamp(0.75, 4.0);
    let pts = step.sample_points(spacing);
    let _ = cr.save();
    cr.set_operator(cairo::Operator::Over);
    for (px, py) in pts {
        stamp_soft_dab(cr, &dab, px, py);
    }
    let _ = cr.restore();
}

/// Paint a crisp hard-pixel / anti-aliased stroke for `DrawTool::Pencil`.
pub(super) fn paint_pencil_step(
    cr: &cairo::Context,
    step: &SmoothStep,
    line_width: f64,
    color: [f64; 4],
) {
    let _ = cr.save();
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_width(line_width);
    if line_width <= 2.0 {
        cr.set_antialias(cairo::Antialias::None);
    }
    cr.set_source_rgba(color[0], color[1], color[2], color[3]);
    step.stroke_to(cr);
    let _ = cr.restore();
}

// ---------------------------------------------------------------------------
// Retouch Tools (Redact & Clone Stamp)
// ---------------------------------------------------------------------------

/// Redact a rectangular area on `surface` using mosaic pixelation or solid black bar.
/// Returns the clamped dirty rectangle `(rx, ry, rw, rh)` if any pixel was modified.
pub(super) fn apply_redact_rect(
    surface: &mut cairo::ImageSurface,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    mode: RedactMode,
    block_size: i32,
) -> Option<(i32, i32, i32, i32)> {
    surface.flush();
    let sw = surface.width();
    let sh = surface.height();
    if sw <= 0 || sh <= 0 || rw <= 0 || rh <= 0 {
        return None;
    }

    let x0 = rx.max(0).min(sw);
    let y0 = ry.max(0).min(sh);
    let x1 = rx.saturating_add(rw).max(0).min(sw);
    let y1 = ry.saturating_add(rh).max(0).min(sh);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let stride = surface.stride().max(0) as usize;
    let ux0 = x0 as usize;
    let uy0 = y0 as usize;
    let ux1 = x1 as usize;
    let uy1 = y1 as usize;
    if stride < ux1.checked_mul(4)? {
        return None;
    }

    {
        let mut data = surface.data().ok()?;
        if data.len() < uy1.checked_mul(stride)? {
            return None;
        }
        match mode {
            RedactMode::SolidBlack => {
                for y in uy0..uy1 {
                    let row_start = y * stride + ux0 * 4;
                    let row_end = y * stride + ux1 * 4;
                    for px in data[row_start..row_end].as_chunks_mut::<4>().0 {
                        px.copy_from_slice(&[0, 0, 0, 255]);
                    }
                }
            }
            RedactMode::Pixelate => {
                let block = block_size.max(1) as usize;
                let mut by = uy0;
                while by < uy1 {
                    let end_y = (by + block).min(uy1);
                    let mut bx = ux0;
                    while bx < ux1 {
                        let end_x = (bx + block).min(ux1);
                        let mut sums = [0u64; 4];
                        let mut count = 0u64;
                        for sy in by..end_y {
                            let row_off = sy * stride;
                            for sx in bx..end_x {
                                let off = row_off + sx * 4;
                                sums[0] += data[off] as u64;
                                sums[1] += data[off + 1] as u64;
                                sums[2] += data[off + 2] as u64;
                                sums[3] += data[off + 3] as u64;
                                count += 1;
                            }
                        }
                        if count > 0 {
                            let half = count / 2;
                            let avg_a = ((sums[3] + half) / count).min(255) as u8;
                            let avg = [
                                (((sums[0] + half) / count).min(255) as u8).min(avg_a),
                                (((sums[1] + half) / count).min(255) as u8).min(avg_a),
                                (((sums[2] + half) / count).min(255) as u8).min(avg_a),
                                avg_a,
                            ];
                            for sy in by..end_y {
                                let row_start = sy * stride + bx * 4;
                                let row_end = sy * stride + end_x * 4;
                                for px in data[row_start..row_end].as_chunks_mut::<4>().0 {
                                    px.copy_from_slice(&avg);
                                }
                            }
                        }
                        bx = end_x;
                    }
                    by = end_y;
                }
            }
        }
    }

    surface.mark_dirty();
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// Persistent state for the Clone Stamp retouch tool.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CloneStampState {
    pub(super) source_origin: Option<(f64, f64)>,
    pub(super) stroke_offset: Option<(f64, f64)>,
    pub(super) aligned: bool,
}

impl CloneStampState {
    pub(super) fn new(aligned: bool) -> Self {
        Self {
            source_origin: None,
            stroke_offset: None,
            aligned,
        }
    }

    /// Set a new source anchor `(x, y)` (Alt+click) and reset the current stroke offset.
    pub(super) fn set_source(&mut self, x: f64, y: f64) {
        self.source_origin = Some((x, y));
        self.stroke_offset = None;
    }

    /// Compute/lock the `(offset_x, offset_y)` for a stroke starting at `(dst_x, dst_y)`.
    pub(super) fn begin_stroke(&mut self, dst_x: f64, dst_y: f64) -> Option<(f64, f64)> {
        let (sx, sy) = self.source_origin?;
        if self.aligned
            && let Some(off) = self.stroke_offset
        {
            return Some(off);
        }
        let off = (sx - dst_x, sy - dst_y);
        self.stroke_offset = Some(off);
        Some(off)
    }

    /// Resolve `(src_x, src_y)` corresponding to destination `(dst_x, dst_y)`.
    pub(super) fn source_for_dest(&self, dst_x: f64, dst_y: f64) -> Option<(f64, f64)> {
        if let Some((ox, oy)) = self.stroke_offset {
            Some((dst_x + ox, dst_y + oy))
        } else {
            self.source_origin
        }
    }
}

#[inline]
fn sample_bgra_bilinear(
    data: &[u8],
    width: i32,
    height: i32,
    stride: usize,
    sx: f64,
    sy: f64,
) -> Option<[u8; 4]> {
    if sx < -0.5 || sy < -0.5 || sx >= width as f64 - 0.5 || sy >= height as f64 - 0.5 {
        return None;
    }
    let fx = sx.clamp(0.0, (width - 1) as f64);
    let fy = sy.clamp(0.0, (height - 1) as f64);
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let tx = fx - x0 as f64;
    let ty = fy - y0 as f64;

    let read = |x: i32, y: i32| -> [u8; 4] {
        let off = y as usize * stride + x as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    };
    let p00 = read(x0, y0);
    let p10 = read(x1, y0);
    let p01 = read(x0, y1);
    let p11 = read(x1, y1);

    let mut out = [0u8; 4];
    for c in 0..4 {
        let top = p00[c] as f64 * (1.0 - tx) + p10[c] as f64 * tx;
        let bot = p01[c] as f64 * (1.0 - tx) + p11[c] as f64 * tx;
        out[c] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
    }
    for c in 0..3 {
        out[c] = out[c].min(out[3]);
    }
    Some(out)
}

/// Stamp a circular soft-feathered clone patch onto `surface` using `CloneStampState`.
#[allow(clippy::too_many_arguments)]
pub(super) fn dab_clone_stamp(
    surface: &mut cairo::ImageSurface,
    source_surface_snapshot: &mut cairo::ImageSurface,
    state: &CloneStampState,
    dst_x: f64,
    dst_y: f64,
    radius: f64,
    hardness: f64,
) -> Option<(i32, i32, i32, i32)> {
    let (src_x, src_y) = state.source_for_dest(dst_x, dst_y)?;
    dab_clone_stamp_offset(
        surface,
        source_surface_snapshot,
        (src_x - dst_x, src_y - dst_y),
        dst_x,
        dst_y,
        radius,
        hardness,
    )
}

/// Stamp a circular soft-feathered clone patch from `(dst_x + offset.0, dst_y + offset.1)` onto `surface`.
#[allow(clippy::too_many_arguments)]
pub(super) fn dab_clone_stamp_offset(
    surface: &mut cairo::ImageSurface,
    source_surface_snapshot: &mut cairo::ImageSurface,
    offset: (f64, f64),
    dst_x: f64,
    dst_y: f64,
    radius: f64,
    hardness: f64,
) -> Option<(i32, i32, i32, i32)> {
    surface.flush();
    source_surface_snapshot.flush();

    let dst_w = surface.width();
    let dst_h = surface.height();
    let src_w = source_surface_snapshot.width();
    let src_h = source_surface_snapshot.height();
    if dst_w <= 0 || dst_h <= 0 || src_w <= 0 || src_h <= 0 {
        return None;
    }

    let r = radius.max(0.5);
    let softness = 1.0 - hardness.clamp(0.0, 1.0);
    let x0 = (dst_x - r).floor().max(0.0) as i32;
    let y0 = (dst_y - r).floor().max(0.0) as i32;
    let x1 = (dst_x + r).ceil().min(dst_w as f64) as i32;
    let y1 = (dst_y + r).ceil().min(dst_h as f64) as i32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let dst_stride = surface.stride().max(0) as usize;
    let src_stride = source_surface_snapshot.stride().max(0) as usize;
    if dst_stride < (x1 as usize).checked_mul(4)? || src_stride < (src_w as usize).checked_mul(4)? {
        return None;
    }

    let mut modified = false;
    {
        let src_data = source_surface_snapshot.data().ok()?;
        let mut dst_data = surface.data().ok()?;
        if src_data.len() < (src_h as usize).checked_mul(src_stride)?
            || dst_data.len() < (y1 as usize).checked_mul(dst_stride)?
        {
            return None;
        }

        for py in y0..y1 {
            let dy = py as f64 + 0.5 - dst_y;
            let dst_row = py as usize * dst_stride;
            for px in x0..x1 {
                let dx = px as f64 + 0.5 - dst_x;
                let w = radial_falloff(dx.hypot(dy), r, softness);
                if w <= 0.0 {
                    continue;
                }
                let sx = px as f64 + offset.0;
                let sy = py as f64 + offset.1;
                let Some(src_px) = sample_bgra_bilinear(&src_data, src_w, src_h, src_stride, sx, sy)
                else {
                    continue;
                };
                if src_px[3] == 0 {
                    continue;
                }
                let d_off = dst_row + px as usize * 4;
                let dst_px = [
                    dst_data[d_off],
                    dst_data[d_off + 1],
                    dst_data[d_off + 2],
                    dst_data[d_off + 3],
                ];
                let out = blend_pixel_premul(dst_px, src_px, w, BlendMode::Normal);
                dst_data[d_off..d_off + 4].copy_from_slice(&out);
                modified = true;
            }
        }
    }

    if !modified {
        return None;
    }
    surface.mark_dirty();
    Some((x0, y0, x1 - x0, y1 - y0))
}

// ---------------------------------------------------------------------------
// 8-Handle Selection Resize Geometry & Floating Scaling
// ---------------------------------------------------------------------------

/// Interactive handles for resizing or moving a selection / floating region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionHandle {
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
    Move,
}

impl SelectionHandle {
    /// Standard cursor name corresponding to this handle.
    pub fn cursor_name(self) -> &'static str {
        match self {
            SelectionHandle::TopLeft | SelectionHandle::BottomRight => "nwse-resize",
            SelectionHandle::TopRight | SelectionHandle::BottomLeft => "nesw-resize",
            SelectionHandle::Top | SelectionHandle::Bottom => "ns-resize",
            SelectionHandle::Left | SelectionHandle::Right => "ew-resize",
            SelectionHandle::Move => "move",
        }
    }
}

/// Image-space coordinates for the 8 perimeter handles of `rect`.
pub(super) fn selection_handle_positions(
    rect: (f64, f64, f64, f64),
) -> [(SelectionHandle, f64, f64); 8] {
    let (x0, y0, x1, y1) = normalized_selection(rect);
    let mx = (x0 + x1) * 0.5;
    let my = (y0 + y1) * 0.5;
    [
        (SelectionHandle::TopLeft, x0, y0),
        (SelectionHandle::Top, mx, y0),
        (SelectionHandle::TopRight, x1, y0),
        (SelectionHandle::Left, x0, my),
        (SelectionHandle::Right, x1, my),
        (SelectionHandle::BottomLeft, x0, y1),
        (SelectionHandle::Bottom, mx, y1),
        (SelectionHandle::BottomRight, x1, y1),
    ]
}

/// Hit-test `point` (in image coordinates) against the 8 resize handles and interior of `rect`.
pub(super) fn hit_test_selection_handle(
    rect: (f64, f64, f64, f64),
    point: (f64, f64),
    scale: f64,
) -> Option<SelectionHandle> {
    let (x0, y0, x1, y1) = normalized_selection(rect);
    let hit_radius = 8.0 / scale.max(1e-3);
    let handles = selection_handle_positions((x0, y0, x1, y1));

    // Prioritize corner handles first when rectangles are small.
    let order = [0, 2, 5, 7, 1, 6, 3, 4];
    for idx in order {
        let (handle, hx, hy) = handles[idx];
        if (point.0 - hx).abs() <= hit_radius && (point.1 - hy).abs() <= hit_radius {
            return Some(handle);
        }
    }

    if point.0 >= x0 && point.0 <= x1 && point.1 >= y0 && point.1 <= y1 {
        Some(SelectionHandle::Move)
    } else {
        None
    }
}

/// Apply `(dx, dy)` delta to `orig_rect` for the dragged [`SelectionHandle`], returning normalized bounds.
pub(super) fn resize_selection_bounds(
    orig_rect: (f64, f64, f64, f64),
    handle: SelectionHandle,
    dx: f64,
    dy: f64,
) -> (f64, f64, f64, f64) {
    let (mut x0, mut y0, mut x1, mut y1) = normalized_selection(orig_rect);
    match handle {
        SelectionHandle::Move => {
            x0 += dx;
            x1 += dx;
            y0 += dy;
            y1 += dy;
        }
        SelectionHandle::TopLeft => {
            x0 += dx;
            y0 += dy;
        }
        SelectionHandle::Top => {
            y0 += dy;
        }
        SelectionHandle::TopRight => {
            x1 += dx;
            y0 += dy;
        }
        SelectionHandle::Left => {
            x0 += dx;
        }
        SelectionHandle::Right => {
            x1 += dx;
        }
        SelectionHandle::BottomLeft => {
            x0 += dx;
            y1 += dy;
        }
        SelectionHandle::Bottom => {
            y1 += dy;
        }
        SelectionHandle::BottomRight => {
            x1 += dx;
            y1 += dy;
        }
    }
    normalized_selection((x0, y0, x1, y1))
}

/// Draw the 8 resize handles around `rect` at screen-consistent size.
pub(super) fn draw_selection_handles(
    cr: &cairo::Context,
    rect: (f64, f64, f64, f64),
    scale: f64,
) {
    let inv = 1.0 / scale.max(1e-3);
    let half = 3.5 * inv;
    let _ = cr.save();
    for (_, hx, hy) in selection_handle_positions(rect) {
        cr.rectangle(hx - half, hy - half, half * 2.0, half * 2.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        let _ = cr.fill_preserve();
        cr.set_line_width(1.25 * inv);
        cr.set_source_rgba(0.21, 0.52, 0.89, 0.95);
        let _ = cr.stroke();
    }
    let _ = cr.restore();
}

/// Scale `src` cleanly to `(target_w, target_h)` for floating selection resizing.
pub(super) fn scale_surface_to_bounds(
    src: &cairo::ImageSurface,
    target_w: i32,
    target_h: i32,
) -> Option<cairo::ImageSurface> {
    let sw = src.width();
    let sh = src.height();
    let tw = target_w.max(1);
    let th = target_h.max(1);
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let dst = cairo::ImageSurface::create(cairo::Format::ARgb32, tw, th).ok()?;
    let cr = cairo::Context::new(&dst).ok()?;
    cr.set_operator(cairo::Operator::Source);
    cr.scale(tw as f64 / sw as f64, th as f64 / sh as f64);
    let _ = cr.set_source_surface(src, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Good);
    let _ = cr.paint();
    drop(cr);
    dst.flush();
    Some(dst)
}
