// Copyright (c) 2024-2026 Sophie Herold
// Copyright (c) 2025 Abhinandan Thakur
// Copyright (c) 2026 Maximiliano Sandoval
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

mod panels;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gufo::common::orientation::Rotation;
use gufo::common::physical_dimension::PixelDensity;

use super::LpImage;
use super::{
    CompareMode, CropAspect, DrawFilter, DrawTool, FillMode, GuideOverlay, LpDrawCanvas,
    RedactMode, StrokeStyle, TextAlign,
};
use crate::deps::*;
use crate::util::ErrorType;
use crate::util::gettext::*;
use crate::util::root::ParentWindow;

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn has_visible_dialog(window: &super::LpEditWindow) -> bool {
    window
        .root()
        .and_downcast::<adw::ApplicationWindow>()
        .is_some_and(|w| w.visible_dialog().is_some())
}

/// Whether the keyboard focus currently sits inside a text input (editable
/// widget or text view), inside any popover (such as the palette, filter, or
/// save popover), or whether a modal dialog / inline text editor is active.
fn focus_is_text_input(window: &super::LpEditWindow) -> bool {
    let imp = window.imp();
    if imp.draw_canvas.is_text_editing()
        || imp.save.is_active()
        || imp.draw_filters.is_active()
        || imp.palette_menu_btn.is_active()
        || imp.compare_menu_btn.is_active()
        || imp.guides_menu_btn.is_active()
        || has_visible_dialog(window)
    {
        return true;
    }

    // The editor is an `AdwBin` hosted by the image window, so the focus
    // owner has to be looked up on the actual root window.
    let Some(root) = window.root().and_downcast::<gtk::Window>() else {
        return false;
    };
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(&root) else {
        return false;
    };
    if focus.is::<gtk::Popover>() || focus.ancestor(gtk::Popover::static_type()).is_some() {
        return true;
    }

    let mut widget = Some(focus);
    while let Some(current) = widget {
        if current.is::<gtk::Editable>() || current.is::<gtk::TextView>() {
            return true;
        }
        widget = current.parent();
    }
    false
}

fn tool_uses_line_width(tool: DrawTool) -> bool {
    matches!(
        tool,
        DrawTool::Pencil
            | DrawTool::Brush
            | DrawTool::Eraser
            | DrawTool::Highlight
            | DrawTool::Clone
            | DrawTool::Line
            | DrawTool::Arrow
            | DrawTool::Rectangle
            | DrawTool::RoundedRectangle
            | DrawTool::Ellipse
            | DrawTool::Callout
    )
}

fn tool_badge_info(tool: DrawTool) -> (&'static str, String) {
    match tool {
        DrawTool::Move => ("loupe-tool-move-symbolic", gettext("Move")),
        DrawTool::Select => ("edit-select-all-symbolic", gettext("Marquee")),
        DrawTool::Crop => ("loupe-tool-crop-symbolic", gettext("Crop")),
        DrawTool::Hand => ("loupe-tool-hand-symbolic", gettext("Hand")),
        DrawTool::Brush => ("loupe-tool-brush-symbolic", gettext("Brush")),
        DrawTool::Pencil => ("loupe-tool-pencil-symbolic", gettext("Pencil")),
        DrawTool::Eraser => ("loupe-tool-eraser-symbolic", gettext("Eraser")),
        DrawTool::Highlight => ("loupe-tool-highlight-symbolic", gettext("Highlighter")),
        DrawTool::Clone => ("loupe-tool-clone-symbolic", gettext("Clone Stamp")),
        DrawTool::Bucket => ("loupe-tool-paint-symbolic", gettext("Bucket")),
        DrawTool::Line => ("loupe-tool-line-symbolic", gettext("Line")),
        DrawTool::Arrow => ("loupe-tool-arrow-symbolic", gettext("Arrow")),
        DrawTool::Rectangle => ("loupe-tool-rectangle-symbolic", gettext("Rectangle")),
        DrawTool::RoundedRectangle => ("loupe-tool-round-rect-symbolic", gettext("Rounded")),
        DrawTool::Ellipse => ("loupe-tool-oval-symbolic", gettext("Ellipse")),
        DrawTool::Redact => ("loupe-tool-redact-symbolic", gettext("Redact")),
        DrawTool::Text => ("loupe-tool-text-symbolic", gettext("Text")),
        DrawTool::Callout => ("loupe-tool-callout-symbolic", gettext("Callout")),
        DrawTool::Picker => ("color-select-symbolic", gettext("Eyedropper")),
    }
}

const CROP_ASPECTS: [(&str, CropAspect); 8] = [
    ("Free", CropAspect::Free),
    ("Original", CropAspect::Original),
    ("1:1 Square", CropAspect::Square1x1),
    ("4:3 Classic", CropAspect::Ratio4x3),
    ("16:9 Wide", CropAspect::Ratio16x9),
    ("4:5 Portrait", CropAspect::Ratio4x5),
    ("3:2 Photo", CropAspect::Ratio3x2),
    ("A4 Print", CropAspect::A4),
];

const TEXT_FONT_FAMILIES: &[&str] = &[
    "Sans",
    "Serif",
    "Monospace",
    "Cantarell",
    "DejaVu Sans",
    "Ubuntu",
    "Roboto",
];

const STUDIO_PALETTE: &[(&str, f32, f32, f32)] = &[
    ("#000000", 0.0, 0.0, 0.0),
    ("#FFFFFF", 1.0, 1.0, 1.0),
    ("#E01B24", 224.0 / 255.0, 27.0 / 255.0, 36.0 / 255.0),
    ("#FF7800", 1.0, 120.0 / 255.0, 0.0),
    ("#F6D32D", 246.0 / 255.0, 211.0 / 255.0, 45.0 / 255.0),
    ("#33D17A", 51.0 / 255.0, 209.0 / 255.0, 122.0 / 255.0),
    ("#00B4D8", 0.0, 180.0 / 255.0, 216.0 / 255.0),
    ("#3584E4", 53.0 / 255.0, 132.0 / 255.0, 228.0 / 255.0),
    ("#9141AC", 145.0 / 255.0, 65.0 / 255.0, 172.0 / 255.0),
    ("#ED33B9", 237.0 / 255.0, 51.0 / 255.0, 185.0 / 255.0),
    ("#986A44", 152.0 / 255.0, 106.0 / 255.0, 68.0 / 255.0),
    ("#77767B", 119.0 / 255.0, 118.0 / 255.0, 123.0 / 255.0),
];

fn guess_image_mime_type(file: &gio::File) -> Option<String> {
    let basename = file.basename()?;
    let ext = basename.extension()?.to_str()?.to_ascii_lowercase();
    let (content_type, _uncertain) = gio::content_type_guess(Some(&basename), None);
    let mime = gio::content_type_get_mime_type(&content_type)
        .map(|s| s.to_string())
        .unwrap_or_else(|| content_type.to_string());
    if mime.starts_with("image/") {
        return Some(mime);
    }

    match ext.as_str() {
        "png" => Some("image/png".to_string()),
        "jpg" | "jpeg" | "jpe" => Some("image/jpeg".to_string()),
        "webp" => Some("image/webp".to_string()),
        "bmp" => Some("image/bmp".to_string()),
        "gif" => Some("image/gif".to_string()),
        "tif" | "tiff" => Some("image/tiff".to_string()),
        "qoi" => Some("image/qoi".to_string()),
        "tga" => Some("image/x-tga".to_string()),
        _ => None,
    }
}

enum ConvertedPixels {
    Rgb(Vec<u8>),
    Rgba(Vec<u8>),
}

const UNPREMUL_LUT: [u32; 256] = {
    let mut lut = [0u32; 256];
    let mut a = 1usize;
    while a < 255 {
        lut[a] = (255u32 << 16).div_ceil(a as u32);
        a += 1;
    }
    lut
};

#[inline]
fn bgra_to_rgb_white(b: u8, g: u8, r: u8, a: u8) -> [u8; 3] {
    if a == 255 {
        [r, g, b]
    } else if a == 0 {
        [255, 255, 255]
    } else {
        let inv_a = 255 - a as u16;
        [
            (r as u16 + inv_a).min(255) as u8,
            (g as u16 + inv_a).min(255) as u8,
            (b as u16 + inv_a).min(255) as u8,
        ]
    }
}

#[inline]
fn bgra_to_straight_rgba(b: u8, g: u8, r: u8, a: u8) -> [u8; 4] {
    if a == 0 {
        [0, 0, 0, 0]
    } else if a == 255 {
        [r, g, b, 255]
    } else {
        let rec = UNPREMUL_LUT[a as usize];
        [
            (((r as u32 * rec + (1 << 15)) >> 16).min(255)) as u8,
            (((g as u32 * rec + (1 << 15)) >> 16).min(255)) as u8,
            (((b as u32 * rec + (1 << 15)) >> 16).min(255)) as u8,
            a,
        ]
    }
}

/// Convert Cairo `ARgb32` (little-endian premultiplied `B8g8r8a8Premultiplied`)
/// pixels into either opaque `R8g8b8` composited over white or straight
/// `R8g8b8a8`. Converts in-place when `stride == width * 4`.
fn convert_cairo_bgra_pixels(
    mut data: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    opaque_white: bool,
) -> ConvertedPixels {
    let row_bytes = width * 4;
    let total_pixels = width * height;
    if opaque_white {
        if stride == row_bytes && data.len() >= total_pixels * 4 {
            for i in 0..total_pixels {
                let src_i = i * 4;
                let dst_i = i * 3;
                let rgb = bgra_to_rgb_white(
                    data[src_i],
                    data[src_i + 1],
                    data[src_i + 2],
                    data[src_i + 3],
                );
                data[dst_i..dst_i + 3].copy_from_slice(&rgb);
            }
            data.truncate(total_pixels * 3);
            ConvertedPixels::Rgb(data)
        } else {
            let mut out = vec![0u8; total_pixels * 3];
            for y in 0..height {
                let src_row = &data[y * stride..y * stride + row_bytes];
                let dst_row = &mut out[y * width * 3..(y + 1) * width * 3];
                for (src, dst) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<3>().0.iter_mut())
                {
                    *dst = bgra_to_rgb_white(src[0], src[1], src[2], src[3]);
                }
            }
            ConvertedPixels::Rgb(out)
        }
    } else if stride == row_bytes && data.len() >= total_pixels * 4 {
        let (chunks, _) = data[..total_pixels * 4].as_chunks_mut::<4>();
        for px in chunks {
            *px = bgra_to_straight_rgba(px[0], px[1], px[2], px[3]);
        }
        data.truncate(total_pixels * 4);
        ConvertedPixels::Rgba(data)
    } else {
        let mut out = vec![0u8; total_pixels * 4];
        for y in 0..height {
            let src_row = &data[y * stride..y * stride + row_bytes];
            let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
            for (src, dst) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                *dst = bgra_to_straight_rgba(src[0], src[1], src[2], src[3]);
            }
        }
        ConvertedPixels::Rgba(out)
    }
}

struct SavingGuard(glib::WeakRef<super::LpEditWindow>);

impl Drop for SavingGuard {
    fn drop(&mut self) {
        if let Some(obj) = self.0.upgrade() {
            let imp = obj.imp();
            imp.is_saving.set(false);
            let _ = imp.save_cancellable.take();
            imp.update_save_state(imp.filter_busy.get());
            imp.update_draw_buttons();
        }
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate, glib::Properties)]
    #[properties(wrapper_type = super::LpEditWindow)]
    #[template(file = "edit_window.ui")]
    pub struct LpEditWindow {
        #[template_child]
        toolbar_view: TemplateChild<adw::ToolbarView>,
        #[template_child]
        edit_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        cancel: TemplateChild<gtk::Button>,
        #[template_child]
        pub(crate) save: TemplateChild<gtk::MenuButton>,
        #[template_child]
        saving_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        saving_status: TemplateChild<gtk::Label>,
        #[template_child]
        saving_info: TemplateChild<gtk::Revealer>,
        #[template_child]
        shortcut_controller: TemplateChild<gtk::ShortcutController>,

        #[template_child]
        draw_toolbar: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) draw_canvas: TemplateChild<LpDrawCanvas>,
        #[template_child]
        active_tool_icon: TemplateChild<gtk::Image>,
        #[template_child]
        active_tool_label: TemplateChild<gtk::Label>,
        #[template_child]
        options_stroke_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) tool_hand: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) move_auto_select_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) move_transform_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) align_left_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) align_hcenter_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) align_right_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) align_top_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) align_vcenter_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) align_bottom_btn: TemplateChild<gtk::Button>,
        #[template_child]
        move_layer_pos_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) hand_fit_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) hand_100_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) hand_200_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) select_all_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) select_none_btn: TemplateChild<gtk::Button>,
        #[template_child]
        picker_hex_label: TemplateChild<gtk::Label>,
        #[template_child]
        cursor_pos_label: TemplateChild<gtk::Label>,
        #[template_child]
        active_layer_label: TemplateChild<gtk::Label>,
        #[template_child]
        text_editor_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        text_font_dropdown: TemplateChild<gtk::DropDown>,
        #[template_child]
        text_size_spin: TemplateChild<gtk::SpinButton>,
        #[template_child]
        text_bold_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_italic_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_wrap_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_cancel_btn: TemplateChild<gtk::Button>,
        #[template_child]
        text_apply_btn: TemplateChild<gtk::Button>,
        #[template_child]
        text_editor_view: TemplateChild<gtk::TextView>,
        #[template_child]
        canvas_info_label: TemplateChild<gtk::Label>,
        #[template_child]
        draw_color: TemplateChild<gtk::ColorDialogButton>,
        #[template_child]
        pub(super) palette_menu_btn: TemplateChild<gtk::MenuButton>,
        #[template_child]
        color_hex_label: TemplateChild<gtk::Label>,
        #[template_child]
        palette_box: TemplateChild<gtk::Box>,
        #[template_child]
        draw_opacity: TemplateChild<gtk::Scale>,
        #[template_child]
        opacity_value_label: TemplateChild<gtk::Label>,
        #[template_child]
        draw_width: TemplateChild<gtk::SpinButton>,
        #[template_child]
        draw_width_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        draw_fill: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) draw_undo: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) draw_redo: TemplateChild<gtk::Button>,
        #[template_child]
        draw_copy: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) draw_cut: TemplateChild<gtk::Button>,
        #[template_child]
        draw_paste: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) draw_filters: TemplateChild<gtk::MenuButton>,
        #[template_child]
        filter_scope_label: TemplateChild<gtk::Label>,
        #[template_child]
        filter_grid: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub(super) tool_select: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_move: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        draw_clear: TemplateChild<gtk::Button>,
        #[template_child]
        draw_crop: TemplateChild<gtk::Button>,
        #[template_child]
        object_actions_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) object_front_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) object_raise_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) object_lower_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) object_back_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) object_duplicate_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) object_delete_btn: TemplateChild<gtk::Button>,
        #[template_child]
        draw_rotate_ccw: TemplateChild<gtk::Button>,
        #[template_child]
        draw_rotate_cw: TemplateChild<gtk::Button>,
        #[template_child]
        draw_flip_h: TemplateChild<gtk::Button>,
        #[template_child]
        draw_flip_v: TemplateChild<gtk::Button>,
        #[template_child]
        recent_color_1: TemplateChild<gtk::Button>,
        #[template_child]
        recent_color_2: TemplateChild<gtk::Button>,
        #[template_child]
        recent_color_3: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_out_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_fit_btn: TemplateChild<gtk::MenuButton>,
        #[template_child]
        zoom_menu_popover: TemplateChild<gtk::Popover>,
        #[template_child]
        zoom_preset_fit_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_preset_50_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_preset_100_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_preset_200_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_preset_400_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_preset_800_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_preset_selection_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) tool_pencil: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_brush: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_eraser: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_highlight: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_line: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_arrow: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_rectangle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_round_rect: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_ellipse: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_text: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_bucket: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_picker: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_crop: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_redact: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_clone: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) tool_callout: TemplateChild<gtk::ToggleButton>,

        #[template_child]
        pub(super) compare_menu_btn: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub(super) compare_none_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) compare_vsplit_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) compare_hsplit_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) compare_hold_btn: TemplateChild<gtk::CheckButton>,

        #[template_child]
        pub(super) guides_menu_btn: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub(super) guide_none_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) guide_thirds_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) guide_golden_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) guide_grid_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) guide_cross_btn: TemplateChild<gtk::CheckButton>,
        #[template_child]
        guide_grid_spacing_spin: TemplateChild<gtk::SpinButton>,

        #[template_child]
        pub(super) export_jpeg_quality_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        export_jpeg_quality_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) export_png_compression_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        export_png_compression_label: TemplateChild<gtk::Label>,

        #[template_child]
        pub(super) studio_adjust_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) studio_layers_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) studio_layout_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) studio_sidebar_toggle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) studio_split_view: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        studio_sidebar_close_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) studio_stack: TemplateChild<gtk::Stack>,

        #[template_child]
        pub(super) context_bar_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        brush_softness_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        brush_softness_label: TemplateChild<gtk::Label>,
        #[template_child]
        shape_stroke_style_dropdown: TemplateChild<gtk::DropDown>,
        #[template_child]
        shape_fill_options_box: TemplateChild<gtk::Box>,
        #[template_child]
        shape_fill_mode_dropdown: TemplateChild<gtk::DropDown>,
        #[template_child]
        shape_fill_color: TemplateChild<gtk::ColorDialogButton>,
        #[template_child]
        shape_polygon_sides_spin: TemplateChild<gtk::SpinButton>,
        #[template_child]
        shape_insert_polygon_btn: TemplateChild<gtk::Button>,
        #[template_child]
        bucket_tolerance_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        bucket_tolerance_label: TemplateChild<gtk::Label>,
        #[template_child]
        bucket_global_switch: TemplateChild<gtk::CheckButton>,
        #[template_child]
        redact_mode_dropdown: TemplateChild<gtk::DropDown>,
        #[template_child]
        callout_caption_entry: TemplateChild<gtk::Entry>,
        #[template_child]
        callout_apply_btn: TemplateChild<gtk::Button>,
        #[template_child]
        callout_cancel_btn: TemplateChild<gtk::Button>,
        #[template_child]
        crop_aspect_dropdown: TemplateChild<gtk::DropDown>,
        #[template_child]
        crop_straighten_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        crop_straighten_label: TemplateChild<gtk::Label>,
        #[template_child]
        crop_auto_inscribe_switch: TemplateChild<gtk::CheckButton>,
        #[template_child]
        crop_cancel_btn: TemplateChild<gtk::Button>,
        #[template_child]
        crop_apply_btn: TemplateChild<gtk::Button>,

        #[template_child]
        text_align_left_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_align_center_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_align_right_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_underline_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_strikethrough_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_shadow_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_outline_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_outline_color: TemplateChild<gtk::ColorDialogButton>,
        #[template_child]
        text_pill_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        text_pill_color: TemplateChild<gtk::ColorDialogButton>,

        #[property(get, construct_only)]
        original_image: OnceCell<LpImage>,
        #[property(get, construct_only)]
        pub has_unsaved_changes: Cell<bool>,

        /// Whether the original file can be trashed
        pub(super) can_trash: Cell<bool>,
        /// Whether the original image's format has a glycin::Creator encoder
        pub(super) can_overwrite_format: Cell<bool>,
        /// Whether the drawing canvas is currently loading the original image
        pub(super) draw_loading: Cell<bool>,
        /// Whether a filter is running on a worker thread
        pub(super) filter_busy: Cell<bool>,
        /// Whether a save operation (dialog, encode, or file move) is in flight
        pub(super) is_saving: Cell<bool>,
        /// Whether a cancel confirmation dialog is currently open
        pub(super) cancel_in_flight: Cell<bool>,

        pub(super) studio_panels: RefCell<Option<panels::StudioPanels>>,
        pub(super) recent_colors: RefCell<Vec<gdk::RGBA>>,
        pub(super) updating_color: Cell<bool>,
        last_alpha_pct: Cell<i32>,
        updating_width: Cell<bool>,
        last_width_val: Cell<i32>,
        filter_seq: Cell<u64>,
        syncing_tool: Cell<bool>,
        syncing_text_controls: Cell<bool>,
        syncing_studio_tabs: Cell<bool>,
        syncing_context_controls: Cell<bool>,
        syncing_export_controls: Cell<bool>,
        export_jpeg_quality: Cell<i32>,
        export_png_compression: Cell<i32>,
        pub(super) loaded_dimensions: Cell<Option<(i32, i32)>>,
        quarter_turns: Cell<u8>,
        cached_icc_profile: RefCell<Option<Vec<u8>>>,
        icc_profile_probed: Cell<bool>,
        pub(super) own_object_clipboard_provider: RefCell<Option<gdk::ContentProvider>>,
        pub(super) saved_file: RefCell<Option<gio::File>>,
        pub(super) save_cancellable: RefCell<Option<gio::Cancellable>>,
        load_cancellable: RefCell<Option<gio::Cancellable>>,
        saving_info_timeout: RefCell<Option<glib::SourceId>>,
        root_active_handler: RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LpEditWindow {
        const NAME: &'static str = "LpEditWindow";
        type Type = super::LpEditWindow;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            crate::widgets::LpWindow::ensure_type();
            Self::bind_template(klass);

            klass.install_action("edit.save-copy", None, |obj, _, _| {
                if obj.imp().is_saving.get() || obj.imp().filter_busy.get() {
                    return;
                }
                glib::spawn_future_local(glib::clone!(
                    #[weak]
                    obj,
                    async move {
                        let _ = obj.imp().save_copy_inner(true).await;
                    }
                ));
            });

            klass.install_action("edit.save-overwrite", None, |obj, _, _| {
                if obj.imp().is_saving.get() || obj.imp().filter_busy.get() {
                    return;
                }
                glib::spawn_future_local(glib::clone!(
                    #[weak]
                    obj,
                    async move {
                        let _ = obj.imp().save_overwrite_inner(true).await;
                    }
                ));
            });

            klass.install_action("edit.cancel", None, move |obj, _, _| {
                obj.imp().cancel();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for LpEditWindow {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            glib::spawn_future_local(glib::clone!(
                #[weak]
                obj,
                async move {
                    let image = obj.original_image();
                    let can_trash = image.can_trash().await;
                    let mime_type = image
                        .metadata()
                        .mime_type()
                        .or_else(|| image.file().as_ref().and_then(guess_image_mime_type));
                    let can_overwrite_format = if let Some(mime) = mime_type {
                        let config = glycin::config::Config::cached().await;
                        config
                            .editor(&glycin::MimeType::new(mime))
                            .is_ok_and(|e| e.is_creator())
                    } else {
                        false
                    };

                    let imp = obj.imp();
                    imp.can_trash.set(can_trash);
                    imp.can_overwrite_format.set(can_overwrite_format);
                    imp.update_save_state(imp.is_saving.get() || imp.filter_busy.get());
                }
            ));

            self.setup_shortcuts();
            self.setup_draw();
        }

        fn dispose(&self) {
            self.disconnect_root_active_handler();
            self.draw_canvas.set_space_pan(false);
            self.save.popdown();
            self.draw_filters.popdown();
            self.palette_menu_btn.popdown();
            self.compare_menu_btn.popdown();
            self.guides_menu_btn.popdown();
            self.zoom_menu_popover.popdown();
            let panels = self.studio_panels.borrow_mut().take();
            drop(panels);
            if let Some(cancellable) = self.load_cancellable.take() {
                cancellable.cancel();
            }
            if let Some(cancellable) = self.save_cancellable.take() {
                cancellable.cancel();
            }
            if let Some(source) = self.saving_info_timeout.take() {
                source.remove();
            }
        }
    }

    impl WidgetImpl for LpEditWindow {
        fn root(&self) {
            self.parent_root();
            self.disconnect_root_active_handler();
            if let Some(root) = self.obj().root().and_downcast::<gtk::Window>() {
                let obj = self.obj();
                let handler_id = root.connect_is_active_notify(glib::clone!(
                    #[weak]
                    obj,
                    move |win| {
                        if !win.is_active() {
                            obj.imp().draw_canvas.set_space_pan(false);
                        }
                    }
                ));
                self.root_active_handler
                    .replace(Some((root.downgrade(), handler_id)));
            }

            self.update_save_state(false);
            self.start_drawing();
        }

        fn unroot(&self) {
            self.disconnect_root_active_handler();
            self.draw_canvas.set_space_pan(false);
            self.parent_unroot();
        }
    }
    impl BinImpl for LpEditWindow {}

    impl LpEditWindow {
        /// Editing shortcuts: save, escape, undo/redo, clipboard, transforms and
        /// drawing tools.
        fn setup_shortcuts(&self) {
            // Save / Save As gated on dialogs, popovers, and busy flags.
            self.shortcut_controller.add_shortcut(gtk::Shortcut::new(
                Some(gtk::KeyvalTrigger::new(
                    gdk::Key::s,
                    gdk::ModifierType::CONTROL_MASK,
                )),
                Some(gtk::CallbackAction::new(|widget, _| {
                    let Some(window) = widget.downcast_ref::<super::LpEditWindow>() else {
                        return glib::Propagation::Proceed;
                    };
                    let imp = window.imp();
                    if has_visible_dialog(window) || imp.draw_canvas.is_text_editing() {
                        return glib::Propagation::Proceed;
                    }
                    if imp.save.is_active() || imp.is_saving.get() || imp.filter_busy.get() {
                        return glib::Propagation::Stop;
                    }
                    if imp.is_save_sensitive() {
                        let action = if imp.can_overwrite() {
                            "edit.save-overwrite"
                        } else {
                            "edit.save-copy"
                        };
                        let _ = window.activate_action(action, None);
                    }
                    glib::Propagation::Stop
                })),
            ));

            self.shortcut_controller.add_shortcut(gtk::Shortcut::new(
                Some(gtk::KeyvalTrigger::new(
                    gdk::Key::s,
                    gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                )),
                Some(gtk::CallbackAction::new(|widget, _| {
                    let Some(window) = widget.downcast_ref::<super::LpEditWindow>() else {
                        return glib::Propagation::Proceed;
                    };
                    let imp = window.imp();
                    if has_visible_dialog(window) || imp.draw_canvas.is_text_editing() {
                        return glib::Propagation::Proceed;
                    }
                    if imp.save.is_active() || imp.is_saving.get() || imp.filter_busy.get() {
                        return glib::Propagation::Stop;
                    }
                    if imp.is_save_sensitive() {
                        let _ = window.activate_action("edit.save-copy", None);
                    }
                    glib::Propagation::Stop
                })),
            ));

            // Unified Escape handling:
            // 1. Close open `save`, `draw_filters`, or `palette_menu_btn` popovers first.
            // 2. Let modal dialogs or dropdown popovers handle Escape.
            // 3. Cancel active inline text editing if open.
            // 4. Let any other text input handle Escape.
            // 5. Otherwise clear active canvas selection if one exists.
            // 6. Otherwise trigger `cancel()` (with re-entrancy guard).
            self.shortcut_controller.add_shortcut(gtk::Shortcut::new(
                Some(gtk::KeyvalTrigger::new(
                    gdk::Key::Escape,
                    gdk::ModifierType::NO_MODIFIER_MASK,
                )),
                Some(gtk::CallbackAction::new(|widget, _| {
                    let Some(window) = widget.downcast_ref::<super::LpEditWindow>() else {
                        return glib::Propagation::Proceed;
                    };
                    let imp = window.imp();
                    if imp.save.is_active() {
                        imp.save.popdown();
                        return glib::Propagation::Stop;
                    }
                    if imp.draw_filters.is_active() {
                        imp.draw_filters.popdown();
                        return glib::Propagation::Stop;
                    }
                    if imp.palette_menu_btn.is_active() {
                        imp.palette_menu_btn.popdown();
                        return glib::Propagation::Stop;
                    }
                    if imp.compare_menu_btn.is_active() {
                        imp.compare_menu_btn.popdown();
                        return glib::Propagation::Stop;
                    }
                    if imp.guides_menu_btn.is_active() {
                        imp.guides_menu_btn.popdown();
                        return glib::Propagation::Stop;
                    }
                    if has_visible_dialog(window) {
                        return glib::Propagation::Proceed;
                    }
                    if window
                        .root()
                        .and_downcast::<gtk::Window>()
                        .and_then(|root| gtk::prelude::GtkWindowExt::focus(&root))
                        .is_some_and(|focus| {
                            focus.is::<gtk::Popover>()
                                || focus.ancestor(gtk::Popover::static_type()).is_some()
                        })
                    {
                        return glib::Propagation::Proceed;
                    }
                    if imp.draw_canvas.is_text_editing() {
                        imp.draw_canvas.cancel_active_text();
                        imp.update_draw_buttons();
                        return glib::Propagation::Stop;
                    }
                    if imp.draw_canvas.has_active_callout() {
                        imp.draw_canvas.cancel_active_callout();
                        imp.update_draw_buttons();
                        return glib::Propagation::Stop;
                    }
                    if imp.draw_canvas.tool() == DrawTool::Crop
                        && imp.draw_canvas.crop_rect().is_some()
                    {
                        imp.cancel_crop_mode();
                        return glib::Propagation::Stop;
                    }
                    if focus_is_text_input(window) {
                        return glib::Propagation::Proceed;
                    }
                    if !imp.filter_busy.get() && !imp.is_saving.get() {
                        if imp.draw_canvas.has_active_object() {
                            imp.draw_canvas.clear_active_object();
                            imp.update_draw_buttons();
                            return glib::Propagation::Stop;
                        }
                        if imp.draw_canvas.has_selection() {
                            imp.draw_canvas.clear_selection();
                            imp.update_draw_buttons();
                            return glib::Propagation::Stop;
                        }
                    }
                    if !imp.cancel_in_flight.get() {
                        imp.cancel();
                    }
                    glib::Propagation::Stop
                })),
            ));

            // Ctrl+Enter applies live WYSIWYG text even if focus moved to a
            // text-bar style button or the canvas while dragging text.
            for key in [gdk::Key::Return, gdk::Key::KP_Enter] {
                self.shortcut_controller.add_shortcut(gtk::Shortcut::new(
                    Some(gtk::KeyvalTrigger::new(key, gdk::ModifierType::CONTROL_MASK)),
                    Some(gtk::CallbackAction::new(|widget, _| {
                        let Some(window) = widget.downcast_ref::<super::LpEditWindow>() else {
                            return glib::Propagation::Proceed;
                        };
                        if window
                            .root()
                            .and_then(|r| RootExt::focus(&r))
                            .is_some_and(|f| f.ancestor(gtk::Popover::static_type()).is_some())
                            || window
                                .try_window()
                                .is_some_and(|w| w.visible_dialog().is_some())
                        {
                            return glib::Propagation::Proceed;
                        }
                        let imp = window.imp();
                        if !imp.filter_busy.get() && !imp.is_saving.get() {
                            if imp.draw_canvas.is_text_editing() {
                                imp.commit_text_editor();
                                return glib::Propagation::Stop;
                            }
                            if imp.draw_canvas.has_active_callout() {
                                imp.draw_canvas.commit_active_callout();
                                imp.update_draw_buttons();
                                return glib::Propagation::Stop;
                            }
                            if imp.draw_canvas.tool() == DrawTool::Crop
                                && imp.draw_canvas.crop_rect().is_some()
                            {
                                imp.apply_crop_mode();
                                return glib::Propagation::Stop;
                            }
                        }
                        glib::Propagation::Proceed
                    })),
                ));
            }

            type ShortcutCallback = Box<
                dyn Fn(&super::LpEditWindow, Option<&glib::Variant>) -> glib::Propagation + 'static,
            >;
            let bind = |key: gdk::Key,
                        modifiers: gdk::ModifierType,
                        callback: ShortcutCallback| {
                let action = gtk::CallbackAction::new(move |widget, args| {
                    let Some(window) = widget.downcast_ref::<super::LpEditWindow>() else {
                        return glib::Propagation::Proceed;
                    };
                    // These are global shortcuts: while a text field, popover,
                    // or dialog has focus, bare letters must be typed and
                    // Ctrl+C/X/V/A must act on the text, not on the image.
                    if focus_is_text_input(window) {
                        return glib::Propagation::Proceed;
                    }
                    let imp = window.imp();
                    if imp.filter_busy.get() || imp.is_saving.get() {
                        return glib::Propagation::Stop;
                    }
                    callback(window, args)
                });

                self.shortcut_controller.add_shortcut(gtk::Shortcut::new(
                    Some(gtk::KeyvalTrigger::new(key, modifiers)),
                    Some(action),
                ));
            };

            let canvas = self.draw_canvas.clone();

            bind(
                gdk::Key::z,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    window.imp().draw_canvas.undo();
                    window.imp().update_draw_buttons();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::y,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    window.imp().draw_canvas.redo();
                    window.imp().update_draw_buttons();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::z,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                Box::new(move |window, _| {
                    window.imp().draw_canvas.redo();
                    window.imp().update_draw_buttons();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::c,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    window.imp().copy_to_clipboard();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::x,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    window.imp().cut_to_clipboard();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::v,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    window.imp().paste_from_clipboard();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::a,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    window.imp().draw_canvas.select_all();
                    window.imp().update_draw_buttons();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::d,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    window.imp().draw_canvas.clear_selection();
                    window.imp().update_draw_buttons();
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::d,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                Box::new(move |window, _| {
                    let imp = window.imp();
                    if imp.draw_canvas.duplicate_active_object() {
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                    glib::Propagation::Stop
                }),
            );

            for key in [gdk::Key::Delete, gdk::Key::KP_Delete, gdk::Key::BackSpace] {
                bind(
                    key,
                    gdk::ModifierType::NO_MODIFIER_MASK,
                    Box::new(move |window, _| {
                        if window.imp().draw_canvas.delete_selection() {
                            window.imp().update_draw_buttons();
                        }
                        // Never leak Delete/BackSpace in Edit mode to LpImageWindow's win.trash.
                        glib::Propagation::Stop
                    }),
                );
            }

            // Object z-order. `bracketleft`/`bracketright` are the real gdk4 names for
            // `[` and `]` (verified against gdk4-0.11.4/src/keys.rs: `GDK_KEY_bracketleft`
            // and `GDK_KEY_bracketright`; there is no `bracket_left` spelling).
            //
            // Paint order is object-list order, so these are pure list moves followed by
            // a rebake. They are bound next to Delete because that is the other
            // object-structural command, and like Delete they call
            // `update_draw_buttons()` so the toolbar reflects the new state at once.
            //
            // Written as four explicit binds rather than a loop over a lookup table:
            // each one calls a differently-named method, so a table would need a small
            // enum purely to dispatch four arms back into those same methods.
            for (key, mods, raise) in [
                (
                    gdk::Key::bracketright,
                    gdk::ModifierType::CONTROL_MASK,
                    true,
                ),
                (
                    gdk::Key::bracketleft,
                    gdk::ModifierType::CONTROL_MASK,
                    false,
                ),
            ] {
                bind(
                    key,
                    mods,
                    Box::new(move |window, _| {
                        let canvas = &*window.imp().draw_canvas;
                        let moved = if raise {
                            canvas.raise_active_object()
                        } else {
                            canvas.lower_active_object()
                        };
                        if moved {
                            window.imp().update_draw_buttons();
                        }
                        // Stop regardless: `Ctrl+]` must not fall through to a
                        // window-level shortcut even when no object is selected.
                        glib::Propagation::Stop
                    }),
                );
            }

            let front_back = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
            for (key, mods, to_front) in [
                (gdk::Key::bracketright, front_back, true),
                (gdk::Key::bracketleft, front_back, false),
            ] {
                bind(
                    key,
                    mods,
                    Box::new(move |window, _| {
                        let canvas = &*window.imp().draw_canvas;
                        let moved = if to_front {
                            canvas.bring_active_object_to_front()
                        } else {
                            canvas.send_active_object_to_back()
                        };
                        if moved {
                            window.imp().update_draw_buttons();
                        }
                        glib::Propagation::Stop
                    }),
                );
            }

            for (key, mods) in [
                (gdk::Key::Return, gdk::ModifierType::CONTROL_MASK),
                (
                    gdk::Key::x,
                    gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                ),
            ] {                bind(
                    key,
                    mods,
                    Box::new(move |window, _| {
                        let imp = window.imp();
                        if imp.draw_canvas.crop_to_selection() {
                            imp.update_draw_buttons();
                            imp.update_save_state(false);
                        }
                        glib::Propagation::Stop
                    }),
                );
            }

            bind(
                gdk::Key::r,
                gdk::ModifierType::CONTROL_MASK,
                Box::new(move |window, _| {
                    let imp = window.imp();
                    if imp.draw_canvas.rotate_90(true) {
                        imp.record_quarter_turn(true);
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::r,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                Box::new(move |window, _| {
                    let imp = window.imp();
                    if imp.draw_canvas.rotate_90(false) {
                        imp.record_quarter_turn(false);
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::h,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                Box::new(move |window, _| {
                    let imp = window.imp();
                    if imp.draw_canvas.flip_horizontal() {
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                    glib::Propagation::Stop
                }),
            );

            bind(
                gdk::Key::v,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                Box::new(move |window, _| {
                    let imp = window.imp();
                    if imp.draw_canvas.flip_vertical() {
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                    glib::Propagation::Stop
                }),
            );

            for (key, tool) in [
                (gdk::Key::v, DrawTool::Move),
                (gdk::Key::m, DrawTool::Select),
                (gdk::Key::s, DrawTool::Select),
                (gdk::Key::h, DrawTool::Hand),
                (gdk::Key::p, DrawTool::Pencil),
                (gdk::Key::b, DrawTool::Brush),
                (gdk::Key::e, DrawTool::Eraser),
                (gdk::Key::u, DrawTool::Highlight),
                (gdk::Key::k, DrawTool::Clone),
                (gdk::Key::l, DrawTool::Line),
                (gdk::Key::a, DrawTool::Arrow),
                (gdk::Key::r, DrawTool::Rectangle),
                (gdk::Key::d, DrawTool::RoundedRectangle),
                (gdk::Key::o, DrawTool::Ellipse),
                (gdk::Key::t, DrawTool::Text),
                (gdk::Key::q, DrawTool::Callout),
                (gdk::Key::g, DrawTool::Bucket),
                (gdk::Key::f, DrawTool::Bucket),
                (gdk::Key::x, DrawTool::Redact),
                (gdk::Key::i, DrawTool::Picker),
                (gdk::Key::c, DrawTool::Crop),
            ] {
                bind(
                    key,
                    gdk::ModifierType::NO_MODIFIER_MASK,
                    Box::new(glib::clone!(
                        #[weak]
                        canvas,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |window, _| {
                            canvas.set_tool(tool);
                            window.imp().sync_tool_buttons(tool);
                            glib::Propagation::Stop
                        }
                    )),
                );
            }

            // Hold Spacebar for temporary Hand pan from any tool (Photoshop convention)
            let space_ctrl = gtk::EventControllerKey::new();
            space_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
            space_ctrl.connect_key_pressed(glib::clone!(
                #[weak(rename_to = window)]
                self.obj(),
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, key, _, _| {
                    if key == gdk::Key::space && !focus_is_text_input(&window) {
                        let imp = window.imp();
                        if !imp.filter_busy.get() && !imp.is_saving.get() {
                            imp.draw_canvas.set_space_pan(true);
                            return glib::Propagation::Stop;
                        }
                    }
                    glib::Propagation::Proceed
                }
            ));
            space_ctrl.connect_key_released(glib::clone!(
                #[weak(rename_to = window)]
                self.obj(),
                move |_, key, _, _| {
                    if key == gdk::Key::space {
                        window.imp().draw_canvas.set_space_pan(false);
                    }
                }
            ));
            self.obj().add_controller(space_ctrl);

            for key in [gdk::Key::plus, gdk::Key::equal, gdk::Key::KP_Add] {
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(glib::clone!(
                        #[weak]
                        canvas,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |_, _| {
                            canvas.zoom_in_animated();
                            glib::Propagation::Stop
                        }
                    )),
                );
            }

            for key in [gdk::Key::minus, gdk::Key::KP_Subtract] {
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(glib::clone!(
                        #[weak]
                        canvas,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |_, _| {
                            canvas.zoom_out_animated();
                            glib::Propagation::Stop
                        }
                    )),
                );
            }

            for key in [gdk::Key::_0, gdk::Key::KP_0] {
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(glib::clone!(
                        #[weak]
                        canvas,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |_, _| {
                            canvas.zoom_reset_animated();
                            glib::Propagation::Stop
                        }
                    )),
                );
            }

            for key in [gdk::Key::_1, gdk::Key::KP_1] {
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(glib::clone!(
                        #[weak]
                        canvas,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |_, _| {
                            canvas.zoom_actual_pixels_factor_animated(1.0);
                            glib::Propagation::Stop
                        }
                    )),
                );
            }

            for key in [gdk::Key::_2, gdk::Key::KP_2] {
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(glib::clone!(
                        #[weak]
                        canvas,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |_, _| {
                            canvas.zoom_actual_pixels_factor_animated(2.0);
                            glib::Propagation::Stop
                        }
                    )),
                );
            }

            for key in [gdk::Key::_3, gdk::Key::KP_3] {
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(glib::clone!(
                        #[weak]
                        canvas,
                        #[upgrade_or]
                        glib::Propagation::Proceed,
                        move |_, _| {
                            let _ = canvas.zoom_to_selection_or_object_animated();
                            glib::Propagation::Stop
                        }
                    )),
                );
            }

            drop(canvas);
        }

        fn update_color_labels(&self, color: gdk::RGBA) {
            let r = (color.red() * 255.0).round().clamp(0.0, 255.0) as u8;
            let g = (color.green() * 255.0).round().clamp(0.0, 255.0) as u8;
            let b = (color.blue() * 255.0).round().clamp(0.0, 255.0) as u8;
            let hex = format!("#{r:02X}{g:02X}{b:02X}");
            self.color_hex_label.set_label(&hex);
            self.picker_hex_label.set_label(&hex);

            let alpha_pct = (color.alpha() * 100.0).round().clamp(0.0, 100.0) as i32;
            self.last_alpha_pct.set(alpha_pct);
            self.opacity_value_label.set_label(&format!("{alpha_pct}%"));
        }

        fn apply_color_selection(&self, color: gdk::RGBA, record_recent: bool) {
            self.updating_color.set(true);
            self.draw_color.set_rgba(&color);
            self.draw_opacity
                .set_value((color.alpha() * 100.0).round().clamp(0.0, 100.0) as f64);
            self.update_color_labels(color);
            self.draw_canvas.set_color(color);
            self.updating_color.set(false);
            if record_recent {
                self.add_recent_color(color);
            }
        }

        fn select_recent_color(&self, index: usize) {
            let color = self.recent_colors.borrow().get(index).copied();
            let Some(color) = color else {
                return;
            };

            self.apply_color_selection(color, false);
        }

        fn update_recent_swatches(&self) {
            let colors = self.recent_colors.borrow();
            let buttons = [
                &self.recent_color_1,
                &self.recent_color_2,
                &self.recent_color_3,
            ];
            for (i, btn) in buttons.iter().enumerate() {
                if let Some(color) = colors.get(i) {
                    btn.set_visible(true);
                    let r = (color.red() * 255.0).round() as u8;
                    let g = (color.green() * 255.0).round() as u8;
                    let b = (color.blue() * 255.0).round() as u8;
                    let tooltip = if color.alpha() < 0.999 {
                        let alpha_pct = (color.alpha() * 100.0).round() as u8;
                        format!("RGBA({r}, {g}, {b}, {alpha_pct}%)")
                    } else {
                        format!("RGB({r}, {g}, {b})")
                    };
                    btn.set_tooltip_text(Some(&tooltip));
                    if let Some(child) = btn.child() {
                        child.queue_draw();
                    }
                } else {
                    btn.set_visible(false);
                }
            }
        }

        fn add_recent_color(&self, color: gdk::RGBA) {
            if self.updating_color.get() {
                return;
            }

            let changed = {
                let mut recent = self.recent_colors.borrow_mut();
                if let Some(first) = recent.first() {
                    let diff = (first.red() - color.red()).abs()
                        + (first.green() - color.green()).abs()
                        + (first.blue() - color.blue()).abs()
                        + (first.alpha() - color.alpha()).abs();
                    if diff < 0.01 {
                        return;
                    }
                }
                recent.retain(|c| {
                    let diff = (c.red() - color.red()).abs()
                        + (c.green() - color.green()).abs()
                        + (c.blue() - color.blue()).abs()
                        + (c.alpha() - color.alpha()).abs();
                    diff >= 0.01
                });
                recent.insert(0, color);
                recent.truncate(3);
                true
            };

            if changed {
                self.update_recent_swatches();
            }
        }

        /// Reflect a tool change made from the keyboard in the sidebar.
        pub(super) fn sync_tool_buttons(&self, tool: DrawTool) {
            for (button, candidate) in [
                (&self.tool_select, DrawTool::Select),
                (&self.tool_move, DrawTool::Move),
                (&self.tool_hand, DrawTool::Hand),
                (&self.tool_pencil, DrawTool::Pencil),
                (&self.tool_brush, DrawTool::Brush),
                (&self.tool_eraser, DrawTool::Eraser),
                (&self.tool_highlight, DrawTool::Highlight),
                (&self.tool_clone, DrawTool::Clone),
                (&self.tool_line, DrawTool::Line),
                (&self.tool_arrow, DrawTool::Arrow),
                (&self.tool_rectangle, DrawTool::Rectangle),
                (&self.tool_round_rect, DrawTool::RoundedRectangle),
                (&self.tool_ellipse, DrawTool::Ellipse),
                (&self.tool_text, DrawTool::Text),
                (&self.tool_callout, DrawTool::Callout),
                (&self.tool_bucket, DrawTool::Bucket),
                (&self.tool_redact, DrawTool::Redact),
                (&self.tool_picker, DrawTool::Picker),
                (&self.tool_crop, DrawTool::Crop),
            ] {
                if candidate == tool {
                    if !button.is_active() {
                        self.syncing_tool.set(true);
                        button.set_active(true);
                        self.syncing_tool.set(false);
                    }
                    self.update_draw_buttons();
                    return;
                }
            }
        }

        fn setup_palette(&self) {
            for chunk in STUDIO_PALETTE.chunks(6) {
                let row = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(6)
                    .homogeneous(true)
                    .build();

                for &(hex, r, g, b) in chunk {
                    let da = gtk::DrawingArea::builder()
                        .content_width(20)
                        .content_height(20)
                        .build();
                    da.set_draw_func(move |_, cr, width, height| {
                        let w = width as f64;
                        let h = height as f64;
                        let cx = w / 2.0;
                        let cy = h / 2.0;
                        let radius = (w.min(h) / 2.0) - 1.0;

                        cr.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
                        cr.set_source_rgb(r as f64, g as f64, b as f64);
                        let _ = cr.fill_preserve();

                        cr.set_source_rgba(0.5, 0.5, 0.5, 0.35);
                        cr.set_line_width(1.0);
                        let _ = cr.stroke();
                    });

                    let button = gtk::Button::builder()
                        .child(&da)
                        .tooltip_text(hex)
                        .build();
                    button.add_css_class("palette-swatch");
                    button.add_css_class("circular");

                    button.connect_clicked(glib::clone!(
                        #[weak(rename_to = obj)]
                        self.obj(),
                        move |_| {
                            let imp = obj.imp();
                            let alpha = (imp.draw_opacity.value() / 100.0).clamp(0.0, 1.0) as f32;
                            let color = gdk::RGBA::builder()
                                .red(r)
                                .green(g)
                                .blue(b)
                                .alpha(alpha)
                                .build();
                            imp.apply_color_selection(color, true);
                        }
                    ));

                    row.append(&button);
                }

                self.palette_box.append(&row);
            }
        }

        fn selected_text_font(&self) -> &'static str {
            let idx = self.text_font_dropdown.selected() as usize;
            TEXT_FONT_FAMILIES.get(idx).copied().unwrap_or("Sans")
        }

        fn sync_text_editor_controls(&self) {
            let (family, font_size, bold, italic, wrap) = self.draw_canvas.active_text_style();
            let font_idx = TEXT_FONT_FAMILIES
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(&family))
                .unwrap_or(0) as u32;
            let align = self.draw_canvas.text_align();
            let (underline, strikethrough, drop_shadow) = self.draw_canvas.text_decorations();
            let (outline_col, _) = self.draw_canvas.text_outline();
            let (pill_col, _) = self.draw_canvas.text_pill_bg();

            self.syncing_text_controls.set(true);
            self.text_font_dropdown.set_selected(font_idx);
            self.text_size_spin.set_value(font_size);
            self.text_bold_btn.set_active(bold);
            self.text_italic_btn.set_active(italic);
            self.text_wrap_btn.set_active(wrap);
            match align {
                TextAlign::Left => self.text_align_left_btn.set_active(true),
                TextAlign::Center => self.text_align_center_btn.set_active(true),
                TextAlign::Right => self.text_align_right_btn.set_active(true),
            }
            self.text_underline_btn.set_active(underline);
            self.text_strikethrough_btn.set_active(strikethrough);
            self.text_shadow_btn.set_active(drop_shadow);
            self.text_outline_btn.set_active(outline_col.is_some());
            if let Some(c) = outline_col {
                self.text_outline_color.set_rgba(&c);
            }
            self.text_pill_btn.set_active(pill_col.is_some());
            if let Some(c) = pill_col {
                self.text_pill_color.set_rgba(&c);
            }
            self.text_editor_view.set_wrap_mode(if wrap {
                gtk::WrapMode::WordChar
            } else {
                gtk::WrapMode::None
            });
            self.syncing_text_controls.set(false);
        }

        fn push_text_style(&self) {
            if self.syncing_text_controls.get() {
                return;
            }
            let family = self.selected_text_font();
            let font_size = self.text_size_spin.value();
            let bold = self.text_bold_btn.is_active();
            let italic = self.text_italic_btn.is_active();
            let wrap = self.text_wrap_btn.is_active();
            self.draw_canvas
                .set_active_text_style(family, font_size, bold, italic, wrap);

            let align = if self.text_align_center_btn.is_active() {
                TextAlign::Center
            } else if self.text_align_right_btn.is_active() {
                TextAlign::Right
            } else {
                TextAlign::Left
            };
            self.draw_canvas.set_text_align(align);
            self.draw_canvas.set_text_decorations(
                self.text_underline_btn.is_active(),
                self.text_strikethrough_btn.is_active(),
                self.text_shadow_btn.is_active(),
            );
            let outline = self
                .text_outline_btn
                .is_active()
                .then(|| self.text_outline_color.rgba());
            self.draw_canvas.set_text_outline(outline, 2.0);
            let pill = self
                .text_pill_btn
                .is_active()
                .then(|| self.text_pill_color.rgba());
            self.draw_canvas.set_text_pill_bg(pill, 8.0);
        }

        fn commit_text_editor(&self) {
            self.text_editor_view.reset_im_context();
            self.text_size_spin.update();
            self.push_text_style();
            let buffer = self.text_editor_view.buffer();
            let (start, end) = buffer.bounds();
            let text = buffer.text(&start, &end, false);
            self.draw_canvas.set_active_text_content(&text);
            let _ = self.draw_canvas.commit_active_text();
            self.update_draw_buttons();
        }

        fn handle_text_editing_changed(&self, editing: bool) {
            if editing {
                self.syncing_text_controls.set(true);
                self.text_editor_view.buffer().set_text("");
                self.syncing_text_controls.set(false);
                self.sync_text_editor_controls();
                self.text_editor_revealer.set_reveal_child(true);
                self.text_editor_view.grab_focus();
            } else {
                self.text_editor_revealer.set_reveal_child(false);
                self.syncing_text_controls.set(true);
                self.text_editor_view.buffer().set_text("");
                self.syncing_text_controls.set(false);
                self.draw_canvas.grab_focus();
            }
            self.update_draw_buttons();
        }

        fn setup_text_editor(&self) {
            let font_model = gtk::StringList::new(TEXT_FONT_FAMILIES);
            self.text_font_dropdown.set_model(Some(&font_model));
            self.text_font_dropdown.set_selected(0);

            self.text_editor_view.buffer().connect_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |buffer| {
                    let imp = obj.imp();
                    if imp.syncing_text_controls.get() {
                        return;
                    }
                    let (start, end) = buffer.bounds();
                    let text = buffer.text(&start, &end, false);
                    imp.draw_canvas.set_active_text_content(&text);
                }
            ));

            self.text_font_dropdown.connect_selected_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().push_text_style()
            ));

            self.text_size_spin.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().push_text_style()
            ));

            self.text_bold_btn.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().push_text_style()
            ));

            self.text_italic_btn.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().push_text_style()
            ));

            self.text_wrap_btn.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |btn| {
                    let imp = obj.imp();
                    imp.text_editor_view.set_wrap_mode(if btn.is_active() {
                        gtk::WrapMode::WordChar
                    } else {
                        gtk::WrapMode::None
                    });
                    imp.push_text_style();
                }
            ));

            let text_color_dialog = gtk::ColorDialog::builder()
                .with_alpha(true)
                .title(gettext("Select Color"))
                .build();
            self.text_outline_color.set_dialog(&text_color_dialog);
            self.text_outline_color
                .set_rgba(&gdk::RGBA::new(0.0, 0.0, 0.0, 0.9));
            self.text_pill_color.set_dialog(&text_color_dialog);
            self.text_pill_color
                .set_rgba(&gdk::RGBA::new(0.1, 0.1, 0.14, 0.82));

            for btn in [
                &self.text_align_left_btn,
                &self.text_align_center_btn,
                &self.text_align_right_btn,
                &self.text_underline_btn,
                &self.text_strikethrough_btn,
                &self.text_shadow_btn,
                &self.text_outline_btn,
                &self.text_pill_btn,
            ] {
                btn.connect_toggled(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |_| obj.imp().push_text_style()
                ));
            }
            self.text_outline_color.connect_rgba_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().push_text_style()
            ));
            self.text_pill_color.connect_rgba_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().push_text_style()
            ));

            self.text_apply_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().commit_text_editor()
            ));

            self.text_cancel_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    imp.draw_canvas.cancel_active_text();
                    imp.update_draw_buttons();
                }
            ));

            let key_ctrl = gtk::EventControllerKey::new();
            key_ctrl.connect_key_pressed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, key, _, state| {
                    let mods = state & gtk::accelerator_get_default_mod_mask();
                    if mods == gdk::ModifierType::CONTROL_MASK
                        && matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                    {
                        obj.imp().commit_text_editor();
                        return glib::Propagation::Stop;
                    }
                    if mods.is_empty() && key == gdk::Key::Escape {
                        let imp = obj.imp();
                        imp.draw_canvas.cancel_active_text();
                        imp.update_draw_buttons();
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                }
            ));
            self.text_editor_view.add_controller(key_ctrl);
        }

        fn update_header_title(&self) {
            let image = self.obj().original_image();
            let title = image
                .metadata()
                .file_name()
                .or_else(|| image.basename())
                .unwrap_or_else(|| gettext("Edit Image"));
            self.edit_title.set_title(&title);

            let subtitle = if let Some((w, h)) = self.draw_canvas.canvas_dimensions() {
                if self.draw_canvas.has_changes() {
                    format!("{w} × {h} px • {}", gettext("Modified"))
                } else {
                    format!("{w} × {h} px")
                }
            } else {
                String::new()
            };
            self.edit_title.set_subtitle(&subtitle);
        }

        fn setup_draw(&self) {
            let tools = [
                (self.tool_move.clone(), DrawTool::Move),
                (self.tool_select.clone(), DrawTool::Select),
                (self.tool_crop.clone(), DrawTool::Crop),
                (self.tool_hand.clone(), DrawTool::Hand),
                (self.tool_pencil.clone(), DrawTool::Pencil),
                (self.tool_brush.clone(), DrawTool::Brush),
                (self.tool_eraser.clone(), DrawTool::Eraser),
                (self.tool_highlight.clone(), DrawTool::Highlight),
                (self.tool_clone.clone(), DrawTool::Clone),
                (self.tool_line.clone(), DrawTool::Line),
                (self.tool_arrow.clone(), DrawTool::Arrow),
                (self.tool_rectangle.clone(), DrawTool::Rectangle),
                (self.tool_round_rect.clone(), DrawTool::RoundedRectangle),
                (self.tool_ellipse.clone(), DrawTool::Ellipse),
                (self.tool_text.clone(), DrawTool::Text),
                (self.tool_callout.clone(), DrawTool::Callout),
                (self.tool_bucket.clone(), DrawTool::Bucket),
                (self.tool_redact.clone(), DrawTool::Redact),
                (self.tool_picker.clone(), DrawTool::Picker),
            ];

            for (button, tool) in tools {
                if button.as_ptr() != self.tool_move.as_ptr() {
                    button.set_group(Some(&*self.tool_move));
                }
                button.connect_toggled(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |button| {
                        let imp = obj.imp();
                        if imp.syncing_tool.get() {
                            return;
                        }
                        if button.is_active() {
                            imp.draw_canvas.set_tool(tool);
                            imp.update_draw_buttons();
                            if !focus_is_text_input(&obj) {
                                imp.draw_canvas.grab_focus();
                            }
                        }
                    }
                ));
            }

            self.last_alpha_pct.set(-1);
            self.last_width_val.set(self.draw_width.value().round().clamp(1.0, 200.0) as i32);

            let canvas = &self.draw_canvas;
            let initial_color = self.draw_color.rgba();
            canvas.set_tool(DrawTool::Move);
            canvas.set_color(initial_color);
            canvas.set_line_width(self.draw_width.value());
            canvas.set_fill_shape(self.draw_fill.is_active());

            self.setup_palette();
            self.setup_text_editor();
            self.setup_context_bar();
            self.setup_studio_controls();
            self.apply_color_selection(initial_color, false);

            let color_dialog = gtk::ColorDialog::builder()
                .with_alpha(true)
                .title(gettext("Select Color"))
                .build();
            self.draw_color.set_dialog(&color_dialog);

            if self.recent_colors.borrow().is_empty() {
                *self.recent_colors.borrow_mut() = vec![
                    gdk::RGBA::BLACK,
                    gdk::RGBA::builder().red(0.86).green(0.15).blue(0.15).alpha(1.0).build(),
                    gdk::RGBA::builder().red(0.15).green(0.45).blue(0.86).alpha(1.0).build(),
                ];
            }

            for (i, btn) in [
                &self.recent_color_1,
                &self.recent_color_2,
                &self.recent_color_3,
            ]
            .iter()
            .enumerate()
            {
                let da = gtk::DrawingArea::builder()
                    .content_width(16)
                    .content_height(16)
                    .build();

                let weak_obj = self.obj().downgrade();
                da.set_draw_func(move |_, cr, width, height| {
                    let Some(obj) = weak_obj.upgrade() else {
                        return;
                    };
                    let color = obj.imp().recent_colors.borrow().get(i).copied();
                    let Some(color) = color else {
                        return;
                    };

                    let w = width as f64;
                    let h = height as f64;
                    let cx = w / 2.0;
                    let cy = h / 2.0;
                    let radius = (w.min(h) / 2.0) - 0.5;

                    let _ = cr.save();
                    cr.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
                    cr.clip();

                    if color.alpha() < 0.999 {
                        let cell = 4.0;
                        let cols = (w / cell).ceil() as i32;
                        let rows = (h / cell).ceil() as i32;
                        for row in 0..rows {
                            for col in 0..cols {
                                let v = if (row + col) % 2 == 0 { 0.86 } else { 0.62 };
                                cr.set_source_rgb(v, v, v);
                                cr.rectangle(col as f64 * cell, row as f64 * cell, cell, cell);
                                let _ = cr.fill();
                            }
                        }
                    }

                    cr.set_source_rgba(
                        color.red() as f64,
                        color.green() as f64,
                        color.blue() as f64,
                        color.alpha() as f64,
                    );
                    let _ = cr.paint();
                    let _ = cr.restore();

                    cr.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
                    cr.set_line_width(1.0);
                    let _ = cr.stroke();
                });
                btn.set_child(Some(&da));

                btn.connect_clicked(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |_| obj.imp().select_recent_color(i)
                ));
            }
            self.update_recent_swatches();

            self.draw_color.connect_rgba_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |button| {
                    let imp = obj.imp();
                    if imp.updating_color.get() {
                        return;
                    }
                    let color = button.rgba();
                    imp.updating_color.set(true);
                    imp.draw_opacity
                        .set_value((color.alpha() * 100.0).round().clamp(0.0, 100.0) as f64);
                    imp.update_color_labels(color);
                    imp.draw_canvas.set_color(color);
                    imp.updating_color.set(false);
                    imp.add_recent_color(color);
                }
            ));
            self.draw_opacity.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |scale| {
                    let imp = obj.imp();
                    let alpha_pct = scale.value().round().clamp(0.0, 100.0) as i32;
                    if imp.last_alpha_pct.get() == alpha_pct {
                        return;
                    }
                    imp.last_alpha_pct.set(alpha_pct);
                    imp.opacity_value_label.set_label(&format!("{alpha_pct}%"));
                    if imp.updating_color.get() {
                        return;
                    }
                    let mut color = imp.draw_color.rgba();
                    color.set_alpha(alpha_pct as f32 / 100.0);
                    imp.updating_color.set(true);
                    imp.draw_color.set_rgba(&color);
                    imp.draw_canvas.set_color(color);
                    imp.updating_color.set(false);
                }
            ));
            self.draw_width.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |spin| {
                    let imp = obj.imp();
                    let val = spin.value();
                    imp.last_width_val
                        .set(val.round().clamp(1.0, 200.0) as i32);
                    imp.draw_canvas.set_line_width(val);
                    if !imp.updating_width.get() {
                        imp.updating_width.set(true);
                        imp.draw_width_scale.set_value(val.clamp(1.0, 100.0));
                        imp.updating_width.set(false);
                    }
                }
            ));
            self.draw_width_scale.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |scale| {
                    let imp = obj.imp();
                    if imp.updating_width.get() {
                        return;
                    }
                    let val = scale.value().round().clamp(1.0, 100.0) as i32;
                    if imp.last_width_val.get() == val {
                        return;
                    }
                    imp.last_width_val.set(val);
                    imp.updating_width.set(true);
                    imp.draw_width.set_value(val as f64);
                    imp.updating_width.set(false);
                }
            ));
            self.draw_fill.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |button| {
                    let imp = obj.imp();
                    imp.draw_canvas.set_fill_shape(button.is_active());
                    if !imp.syncing_context_controls.get() {
                        imp.syncing_context_controls.set(true);
                        let sel = match imp.draw_canvas.fill_mode() {
                            FillMode::StrokeOnly => 0,
                            FillMode::FillOnly => 1,
                            FillMode::FillAndStroke => 2,
                        };
                        imp.shape_fill_mode_dropdown.set_selected(sel);
                        imp.syncing_context_controls.set(false);
                    }
                }
            ));
            self.draw_undo.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    obj.imp().draw_canvas.undo();
                    obj.imp().update_draw_buttons();
                }
            ));
            self.draw_redo.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    obj.imp().draw_canvas.redo();
                    obj.imp().update_draw_buttons();
                }
            ));
            self.draw_clear.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    obj.imp().draw_canvas.clear();
                    obj.imp().update_draw_buttons();
                }
            ));
            self.draw_copy.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().copy_to_clipboard()
            ));
            self.draw_cut.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().cut_to_clipboard()
            ));
            self.draw_paste.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().paste_from_clipboard()
            ));
            self.draw_crop.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    if imp.draw_canvas.crop_to_selection() {
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            ));
            for (btn, op) in [
                (
                    &self.object_front_btn,
                    LpDrawCanvas::bring_active_object_to_front as fn(&LpDrawCanvas) -> bool,
                ),
                (
                    &self.object_raise_btn,
                    LpDrawCanvas::raise_active_object as fn(&LpDrawCanvas) -> bool,
                ),
                (
                    &self.object_lower_btn,
                    LpDrawCanvas::lower_active_object as fn(&LpDrawCanvas) -> bool,
                ),
                (
                    &self.object_back_btn,
                    LpDrawCanvas::send_active_object_to_back as fn(&LpDrawCanvas) -> bool,
                ),
                (
                    &self.object_duplicate_btn,
                    LpDrawCanvas::duplicate_active_object as fn(&LpDrawCanvas) -> bool,
                ),
                (
                    &self.object_delete_btn,
                    LpDrawCanvas::delete_selected_object as fn(&LpDrawCanvas) -> bool,
                ),
            ] {
                btn.connect_clicked(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |_| {
                        let imp = obj.imp();
                        if op(&imp.draw_canvas) {
                            imp.update_draw_buttons();
                            imp.update_save_state(false);
                        }
                    }
                ));
            }
            self.draw_rotate_ccw.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    if imp.draw_canvas.rotate_90(false) {
                        imp.record_quarter_turn(false);
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            ));
            self.draw_rotate_cw.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    if imp.draw_canvas.rotate_90(true) {
                        imp.record_quarter_turn(true);
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            ));
            self.draw_flip_h.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    if imp.draw_canvas.flip_horizontal() {
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            ));
            self.draw_flip_v.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    if imp.draw_canvas.flip_vertical() {
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            ));

            self.zoom_out_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().draw_canvas.zoom_out_animated()
            ));
            self.zoom_in_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().draw_canvas.zoom_in_animated()
            ));
            self.zoom_preset_fit_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    imp.draw_canvas.zoom_reset_animated();
                    imp.zoom_menu_popover.popdown();
                }
            ));
            for (btn, factor) in [
                (&self.zoom_preset_50_btn, 0.5),
                (&self.zoom_preset_100_btn, 1.0),
                (&self.zoom_preset_200_btn, 2.0),
                (&self.zoom_preset_400_btn, 4.0),
                (&self.zoom_preset_800_btn, 8.0),
            ] {
                btn.connect_clicked(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |_| {
                        let imp = obj.imp();
                        imp.draw_canvas.zoom_actual_pixels_factor_animated(factor);
                        imp.zoom_menu_popover.popdown();
                    }
                ));
            }
            self.zoom_preset_selection_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    let _ = imp.draw_canvas.zoom_to_selection_or_object_animated();
                    imp.zoom_menu_popover.popdown();
                }
            ));

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("zoom-changed", false, move |values| {
                if let Some(obj) = weak_obj.upgrade()
                    && let Some(level) = values.get(1).and_then(|v| v.get::<f64>().ok())
                {
                    obj.imp().update_zoom_label(level);
                }
                None
            });

            self.setup_filters();

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("selection-changed", false, move |_| {
                if let Some(obj) = weak_obj.upgrade() {
                    obj.imp().update_draw_buttons();
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("changed", false, move |_| {
                if let Some(obj) = weak_obj.upgrade() {
                    let imp = obj.imp();
                    imp.update_draw_buttons();
                    imp.update_save_state(false);
                    if imp.studio_split_view.shows_sidebar()
                        && let Some(panels) = imp.studio_panels.borrow().as_ref()
                    {
                        match imp.studio_stack.visible_child_name().as_deref() {
                            Some("adjust") => panels.refresh_histogram(&imp.draw_canvas),
                            Some("layers") => panels.schedule_refresh_layers(&obj, &imp.draw_canvas),
                            _ => {}
                        }
                    }
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("layers-changed", false, move |_| {
                if let Some(obj) = weak_obj.upgrade() {
                    let imp = obj.imp();
                    // Must run before the visibility checks below: locking the
                    // active layer has to disable the color controls even when
                    // the sidebar is hidden or showing another page.
                    imp.refresh_adjust_locked_state();
                    if let Some(panels) = imp.studio_panels.borrow().as_ref() {
                        panels.schedule_refresh_layers(&obj, &imp.draw_canvas);
                        panels.refresh_dimensions(&imp.draw_canvas);
                        if imp.studio_split_view.shows_sidebar()
                            && imp.studio_stack.visible_child_name().as_deref() == Some("adjust")
                        {
                            panels.refresh_histogram(&imp.draw_canvas);
                        }
                    }
                    imp.update_draw_buttons();
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("undo-redo-changed", false, move |_| {
                if let Some(obj) = weak_obj.upgrade() {
                    let imp = obj.imp();
                    if let Some(panels) = imp.studio_panels.borrow().as_ref() {
                        panels.sync_adjustments_from_canvas(&imp.draw_canvas);
                        panels.refresh_dimensions(&imp.draw_canvas);
                    }
                    imp.update_draw_buttons();
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("color-picked", false, move |values| {
                if let Some(obj) = weak_obj.upgrade()
                    && let Some(color) = values
                        .get(1)
                        .and_then(|value| value.get::<gdk::RGBA>().ok())
                {
                    obj.imp().apply_color_selection(color, true);
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("text-editing-changed", false, move |values| {
                if let Some(obj) = weak_obj.upgrade() {
                    let editing = values
                        .get(1)
                        .and_then(|value| value.get::<bool>().ok())
                        .unwrap_or_else(|| obj.imp().draw_canvas.is_text_editing());
                    obj.imp().handle_text_editing_changed(editing);
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("pointer-moved", false, move |values| {
                if let Some(obj) = weak_obj.upgrade() {
                    let x = values.get(1).and_then(|v| v.get::<i32>().ok()).unwrap_or(-1);
                    let y = values.get(2).and_then(|v| v.get::<i32>().ok()).unwrap_or(-1);
                    let label = if x >= 0 && y >= 0 {
                        format!("X {x}  Y {y}")
                    } else {
                        "X —  Y —".to_string()
                    };
                    obj.imp().cursor_pos_label.set_label(&label);
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("layer-locked-blocked", false, move |_| {
                if let Some(obj) = weak_obj.upgrade() {
                    obj.window_show_toast(
                        &gettext("Active layer is locked"),
                        adw::ToastPriority::Normal,
                    );
                }
                None
            });

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("objects-flattened", false, move |values| {
                if let Some(obj) = weak_obj.upgrade()
                    && let Some(count) = values.get(1).and_then(|v| v.get::<u32>().ok())
                    && count > 0
                {
                    let msg = ngettext(
                        "1 object baked into pixels",
                        "{} objects baked into pixels",
                        count,
                    );
                    obj.window_show_toast(&msg, adw::ToastPriority::Normal);
                }
                None
            });

            self.update_draw_buttons();
        }

        fn set_clipboard_texture(&self, texture: &gdk::Texture) -> bool {
            let provider = gdk::ContentProvider::for_value(&texture.to_value());
            if let Err(err) = self.obj().clipboard().set_content(Some(&provider)) {
                tracing::error!("Failed to copy image to clipboard: {err}");
                false
            } else {
                true
            }
        }

        /// Put the selected object (when no marquee is active), selection, or
        /// whole image on the system clipboard.
        pub fn copy_to_clipboard(&self) {
            if !self.draw_canvas.has_selection() && self.draw_canvas.has_active_object() {
                let Some(texture) = self.draw_canvas.copy_active_object() else {
                    return;
                };
                let provider = gdk::ContentProvider::for_value(&texture.to_value());
                if let Err(err) = self.obj().clipboard().set_content(Some(&provider)) {
                    tracing::error!("Failed to copy object to clipboard: {err}");
                    *self.own_object_clipboard_provider.borrow_mut() = None;
                    self.draw_canvas.clear_copied_object();
                    return;
                }
                *self.own_object_clipboard_provider.borrow_mut() = Some(provider);
                self.obj().window_show_toast(
                    &gettext("Object copied to clipboard"),
                    adw::ToastPriority::Normal,
                );
                return;
            }

            *self.own_object_clipboard_provider.borrow_mut() = None;
            self.draw_canvas.clear_copied_object();
            let Some(texture) = self.draw_canvas.cropped_texture() else {
                return;
            };

            if self.set_clipboard_texture(&texture) {
                self.obj().window_show_toast(
                    &gettext("Image copied to clipboard"),
                    adw::ToastPriority::Normal,
                );
            }
        }

        /// Cut the selection or selected object to the clipboard, clearing it from the canvas.
        fn cut_to_clipboard(&self) {
            if !self.draw_canvas.has_selection() && self.draw_canvas.has_active_object() {
                if self.draw_canvas.refuses_while_preview_armed() {
                    return;
                }
                if !self.draw_canvas.is_active_layer_editable() {
                    self.draw_canvas.emit_layer_locked_blocked();
                    return;
                }
                let Some(texture) = self.draw_canvas.copy_active_object() else {
                    return;
                };
                if !self.draw_canvas.delete_selected_object() {
                    self.draw_canvas.clear_copied_object();
                    return;
                }
                let provider = gdk::ContentProvider::for_value(&texture.to_value());
                if let Err(err) = self.obj().clipboard().set_content(Some(&provider)) {
                    tracing::error!("Failed to cut object to clipboard: {err}");
                    *self.own_object_clipboard_provider.borrow_mut() = None;
                    self.draw_canvas.clear_copied_object();
                } else {
                    *self.own_object_clipboard_provider.borrow_mut() = Some(provider);
                    self.obj().window_show_toast(
                        &gettext("Object cut to clipboard"),
                        adw::ToastPriority::Normal,
                    );
                }
                self.update_draw_buttons();
                return;
            }

            *self.own_object_clipboard_provider.borrow_mut() = None;
            self.draw_canvas.clear_copied_object();
            if !self.draw_canvas.has_selection() {
                return;
            }
            if !self.draw_canvas.is_active_layer_editable() {
                self.draw_canvas.emit_layer_locked_blocked();
                return;
            }
            let Some(texture) = self.draw_canvas.cropped_texture() else {
                return;
            };

            if self.draw_canvas.delete_selection() {
                if self.set_clipboard_texture(&texture) {
                    self.obj().window_show_toast(
                        &gettext("Image cut to clipboard"),
                        adw::ToastPriority::Normal,
                    );
                }
                self.update_draw_buttons();
            }
        }

        /// Paste the copied object (when our own provider still owns the clipboard) or
        /// the clipboard texture into the canvas.
        pub(super) fn paste_from_clipboard(&self) {
            if self.filter_busy.get() || self.is_saving.get() {
                return;
            }
            let clipboard = self.obj().clipboard();
            let same_object_provider = {
                let own = self.own_object_clipboard_provider.borrow();
                own.as_ref()
                    .is_some_and(|p| clipboard.content().as_ref() == Some(p))
            };
            if same_object_provider {
                if self.draw_canvas.paste_copied_object() {
                    self.update_draw_buttons();
                }
                return;
            }
            *self.own_object_clipboard_provider.borrow_mut() = None;
            self.draw_canvas.clear_copied_object();

            let weak_obj = self.obj().downgrade();

            glib::spawn_future_local(async move {
                let Ok(texture) = clipboard.read_texture_future().await else {
                    return;
                };
                let Some(texture) = texture else {
                    return;
                };
                let Some(obj) = weak_obj.upgrade() else {
                    return;
                };

                if !obj.imp().filter_busy.get()
                    && !obj.imp().is_saving.get()
                    && obj.imp().draw_canvas.paste_texture(&texture)
                {
                    obj.imp().update_draw_buttons();
                }
            });
        }

        /// Run a filter off the main thread so the window stays responsive on
        /// large images, with the editor controls disabled meanwhile.
        fn apply_filter(&self, filter: DrawFilter) {
            if self.is_saving.get() || self.filter_busy.replace(true) {
                return;
            }

            let seq = self.filter_seq.get().wrapping_add(1);
            self.filter_seq.set(seq);
            self.update_draw_buttons();
            self.update_save_state(true);
            let weak_obj = self.obj().downgrade();
            self.draw_canvas.apply_filter_async(filter, move |_applied| {
                if let Some(obj) = weak_obj.upgrade() {
                    let imp = obj.imp();
                    if imp.filter_seq.get() == seq {
                        imp.filter_busy.set(false);
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            });
        }

        fn setup_filters(&self) {
            self.last_alpha_pct.set(-1);
            self.last_width_val.set(self.draw_width.value().round().clamp(1.0, 200.0) as i32);

            let canvas = &self.draw_canvas;

            for filter in canvas.available_filters() {
                let label = gtk::Label::builder()
                    .label(filter.label())
                    .xalign(0.)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                let button = gtk::Button::builder()
                    .child(&label)
                    .tooltip_text(filter.label())
                    .build();
                button.add_css_class("filter-popover-btn");
                let child = gtk::FlowBoxChild::builder()
                    .child(&button)
                    .focusable(false)
                    .build();
                self.filter_grid.insert(&child, -1);

                let weak_obj = self.obj().downgrade();
                button.connect_clicked(move |_| {
                    if let Some(obj) = weak_obj.upgrade() {
                        let imp = obj.imp();
                        imp.draw_filters.popdown();
                        imp.apply_filter(filter);
                    }
                });
            }
        }

        pub(super) fn record_quarter_turn(&self, clockwise: bool) {
            let cur = self.quarter_turns.get();
            let next = if clockwise { (cur + 1) % 4 } else { (cur + 3) % 4 };
            self.quarter_turns.set(next);
        }

        pub(super) fn is_canvas_rotated_90_270(&self, cur_w: i32, cur_h: i32) -> bool {
            if let Some((orig_w, orig_h)) = self.loaded_dimensions.get()
                && orig_w != orig_h
            {
                if cur_w == orig_w && cur_h == orig_h {
                    return false;
                }
                if cur_w == orig_h && cur_h == orig_w {
                    return true;
                }
            }
            self.quarter_turns.get() % 2 == 1
        }

        fn apply_crop_mode(&self) {
            if let Err(err) = self.draw_canvas.apply_interactive_crop() {
                self.obj().window_show_toast(
                    &format!("{}: {err}", gettext("Crop failed")),
                    adw::ToastPriority::Normal,
                );
            } else {
                self.syncing_context_controls.set(true);
                self.crop_straighten_scale.set_value(0.0);
                self.crop_straighten_label.set_label("0.0°");
                self.syncing_context_controls.set(false);
                self.update_draw_buttons();
                self.update_save_state(false);
            }
        }

        fn cancel_crop_mode(&self) {
            self.draw_canvas.cancel_interactive_crop();
            self.syncing_context_controls.set(true);
            self.crop_straighten_scale.set_value(0.0);
            self.crop_straighten_label.set_label("0.0°");
            self.syncing_context_controls.set(false);
            self.update_draw_buttons();
        }

        fn setup_context_bar(&self) {
            // Move options & layer alignment
            self.move_auto_select_btn
                .set_active(self.draw_canvas.auto_select_layer());
            self.move_auto_select_btn.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |btn| {
                    obj.imp()
                        .draw_canvas
                        .set_auto_select_layer(btn.is_active());
                }
            ));

            self.move_transform_btn
                .set_active(self.draw_canvas.show_transform_controls());
            self.move_transform_btn.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |btn| {
                    obj.imp()
                        .draw_canvas
                        .set_show_transform_controls(btn.is_active());
                }
            ));

            for (btn, hx, vy) in [
                (&self.align_left_btn, Some(-1), None),
                (&self.align_hcenter_btn, Some(0), None),
                (&self.align_right_btn, Some(1), None),
                (&self.align_top_btn, None, Some(-1)),
                (&self.align_vcenter_btn, None, Some(0)),
                (&self.align_bottom_btn, None, Some(1)),
            ] {
                btn.connect_clicked(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |_| {
                        let imp = obj.imp();
                        if imp.draw_canvas.align_active_layer(hx, vy) {
                            imp.update_draw_buttons();
                            imp.update_save_state(false);
                        }
                    }
                ));
            }

            // Hand zoom presets
            self.hand_fit_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().draw_canvas.zoom_reset_animated()
            ));
            self.hand_100_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().draw_canvas.zoom_actual_pixels_factor_animated(1.0)
            ));
            self.hand_200_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().draw_canvas.zoom_actual_pixels_factor_animated(2.0)
            ));

            // Select options
            self.select_all_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    imp.draw_canvas.select_all();
                    imp.update_draw_buttons();
                }
            ));
            self.select_none_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    imp.draw_canvas.clear_selection();
                    imp.draw_canvas.clear_active_object();
                    imp.update_draw_buttons();
                }
            ));

            // Brush softness
            self.brush_softness_scale
                .set_value(self.draw_canvas.brush_softness() * 100.0);
            self.brush_softness_label
                .set_label(&format!("{:.0}%", self.draw_canvas.brush_softness() * 100.0));
            self.brush_softness_scale.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sc| {
                    let imp = obj.imp();
                    let val = sc.value().round().clamp(0.0, 100.0);
                    imp.brush_softness_label.set_label(&format!("{val:.0}%"));
                    if !imp.syncing_context_controls.get() {
                        imp.draw_canvas.set_brush_softness(val / 100.0);
                    }
                }
            ));

            // Shapes: StrokeStyle, FillMode, Fill Color, Polygon sides
            let stroke_model =
                gtk::StringList::new(&[&gettext("Solid"), &gettext("Dashed"), &gettext("Dotted")]);
            self.shape_stroke_style_dropdown.set_model(Some(&stroke_model));
            self.shape_stroke_style_dropdown.connect_selected_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |dd| {
                    let style = match dd.selected() {
                        1 => StrokeStyle::Dashed,
                        2 => StrokeStyle::Dotted,
                        _ => StrokeStyle::Solid,
                    };
                    obj.imp().draw_canvas.set_stroke_style(style);
                }
            ));

            let fill_model = gtk::StringList::new(&[
                &gettext("Stroke"),
                &gettext("Fill"),
                &gettext("Both"),
            ]);
            self.shape_fill_mode_dropdown.set_model(Some(&fill_model));
            self.shape_fill_mode_dropdown.connect_selected_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |dd| {
                    let imp = obj.imp();
                    if imp.syncing_context_controls.get() {
                        return;
                    }
                    let mode = match dd.selected() {
                        1 => FillMode::FillOnly,
                        2 => FillMode::FillAndStroke,
                        _ => FillMode::StrokeOnly,
                    };
                    imp.draw_canvas.set_fill_mode(mode);
                    imp.syncing_context_controls.set(true);
                    imp.draw_fill.set_active(mode != FillMode::StrokeOnly);
                    imp.syncing_context_controls.set(false);
                }
            ));

            let fill_dialog = gtk::ColorDialog::builder()
                .with_alpha(true)
                .title(gettext("Shape Fill Color"))
                .build();
            self.shape_fill_color.set_dialog(&fill_dialog);
            self.shape_fill_color.set_rgba(&self.draw_canvas.fill_color());
            self.shape_fill_color.connect_rgba_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |btn| {
                    obj.imp().draw_canvas.set_fill_color(btn.rgba());
                }
            ));

            self.shape_polygon_sides_spin.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sp| {
                    obj.imp()
                        .draw_canvas
                        .set_polygon_sides(sp.value().round().clamp(3.0, 12.0) as u8);
                }
            ));

            self.shape_insert_polygon_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    let Some((w, h)) = imp.draw_canvas.canvas_dimensions() else {
                        return;
                    };
                    let center = (w as f64 * 0.5, h as f64 * 0.5);
                    let radius = (w.min(h) as f64 * 0.22).max(16.0);
                    if imp.draw_canvas.paint_regular_polygon(center, radius, 0.0) {
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            ));

            // Bucket tolerance & global
            self.bucket_tolerance_scale
                .set_value(self.draw_canvas.bucket_tolerance() as f64);
            self.bucket_tolerance_label
                .set_label(&self.draw_canvas.bucket_tolerance().to_string());
            self.bucket_tolerance_scale.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sc| {
                    let imp = obj.imp();
                    let val = sc.value().round().clamp(0.0, 100.0) as u8;
                    imp.bucket_tolerance_label.set_label(&val.to_string());
                    imp.draw_canvas.set_bucket_tolerance(val);
                }
            ));
            self.bucket_global_switch.connect_active_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sw| {
                    obj.imp().draw_canvas.set_bucket_global(sw.is_active());
                }
            ));

            // Redact mode
            let redact_model =
                gtk::StringList::new(&[&gettext("Pixelate"), &gettext("Solid Black")]);
            self.redact_mode_dropdown.set_model(Some(&redact_model));
            self.redact_mode_dropdown.connect_selected_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |dd| {
                    let mode = if dd.selected() == 1 {
                        RedactMode::SolidBlack
                    } else {
                        RedactMode::Pixelate
                    };
                    obj.imp().draw_canvas.set_redact_mode(mode);
                }
            ));

            // Callout caption & apply/cancel
            self.callout_caption_entry.connect_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |entry| {
                    obj.imp()
                        .draw_canvas
                        .set_active_callout_caption(&entry.text());
                }
            ));
            self.callout_apply_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    if imp.draw_canvas.commit_active_callout() {
                        imp.callout_caption_entry.set_text("");
                        imp.update_draw_buttons();
                        imp.update_save_state(false);
                    }
                }
            ));
            self.callout_cancel_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    imp.draw_canvas.cancel_active_callout();
                    imp.callout_caption_entry.set_text("");
                    imp.update_draw_buttons();
                }
            ));

            // Interactive Crop bar
            let aspect_names: Vec<String> = CROP_ASPECTS.iter().map(|(s, _)| gettext(*s)).collect();
            let aspect_refs: Vec<&str> = aspect_names.iter().map(String::as_str).collect();
            self.crop_aspect_dropdown
                .set_model(Some(&gtk::StringList::new(&aspect_refs)));
            self.crop_aspect_dropdown.connect_selected_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |dd| {
                    if let Some(&(_, aspect)) = CROP_ASPECTS.get(dd.selected() as usize) {
                        obj.imp().draw_canvas.set_crop_aspect(aspect);
                    }
                }
            ));
            self.crop_straighten_scale.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sc| {
                    let imp = obj.imp();
                    let deg = sc.value().clamp(-45.0, 45.0);
                    imp.crop_straighten_label.set_label(&format!("{deg:+.1}°"));
                    if !imp.syncing_context_controls.get() {
                        imp.draw_canvas.set_straighten_deg(deg);
                    }
                }
            ));
            self.crop_auto_inscribe_switch.connect_active_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sw| {
                    obj.imp().draw_canvas.set_crop_auto_inscribe(sw.is_active());
                }
            ));
            self.crop_apply_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().apply_crop_mode()
            ));
            self.crop_cancel_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().cancel_crop_mode()
            ));
        }

        fn setup_studio_controls(&self) {
            // Build Studio Side Panels inside studio_stack
            let panels = panels::StudioPanels::build(&self.obj(), &self.studio_stack, &self.draw_canvas);
            *self.studio_panels.borrow_mut() = Some(panels);
            // Seed the lock state once the panels exist; `layers-changed` keeps it
            // in sync from here on.
            self.refresh_adjust_locked_state();

            let select_tab = |btn: &gtk::ToggleButton, page: &'static str| {
                btn.connect_toggled(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |button| {
                        let imp = obj.imp();
                        if imp.syncing_studio_tabs.get() {
                            return;
                        }
                        if button.is_active() {
                            imp.studio_stack.set_visible_child_name(page);
                            imp.studio_split_view.set_show_sidebar(true);
                            imp.refresh_visible_studio_panel();
                            imp.sync_studio_tab_buttons();
                        }
                    }
                ));
            };

            select_tab(&self.studio_layers_btn, "layers");
            select_tab(&self.studio_adjust_btn, "adjust");
            select_tab(&self.studio_layout_btn, "layout");

            self.studio_sidebar_toggle.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |btn| {
                    let imp = obj.imp();
                    if imp.syncing_studio_tabs.get() {
                        return;
                    }
                    let show = btn.is_active();
                    imp.studio_split_view.set_show_sidebar(show);
                    if show {
                        imp.refresh_visible_studio_panel();
                    }
                    imp.sync_studio_tab_buttons();
                }
            ));

            self.studio_sidebar_close_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    imp.studio_split_view.set_show_sidebar(false);
                    imp.sync_studio_tab_buttons();
                }
            ));

            self.studio_split_view.connect_show_sidebar_notify(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().sync_studio_tab_buttons()
            ));

            // Compare mode menu
            for (btn, mode) in [
                (&self.compare_none_btn, CompareMode::None),
                (&self.compare_vsplit_btn, CompareMode::VerticalSplit),
                (&self.compare_hsplit_btn, CompareMode::HorizontalSplit),
                (&self.compare_hold_btn, CompareMode::HoldOriginal),
            ] {
                btn.connect_toggled(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |b| {
                        if !b.is_active() {
                            return;
                        }
                        let imp = obj.imp();
                        imp.draw_canvas.set_compare_mode(mode);
                        if mode == CompareMode::None {
                            imp.compare_menu_btn.remove_css_class("accent");
                        } else {
                            imp.compare_menu_btn.add_css_class("accent");
                        }
                    }
                ));
            }

            // Guides menu synced with `edit-grid-enabled` GSetting (when LpApplication exists)
            let initial_grid = gio::Application::default()
                .and_downcast::<crate::LpApplication>()
                .is_some_and(|app| app.edit_grid_enabled());
            if initial_grid {
                self.guide_thirds_btn.set_active(true);
                self.draw_canvas.set_guide_overlay(GuideOverlay::RuleOfThirds);
                self.guides_menu_btn.add_css_class("accent");
            }

            for (btn, guide) in [
                (&self.guide_none_btn, GuideOverlay::None),
                (&self.guide_thirds_btn, GuideOverlay::RuleOfThirds),
                (&self.guide_golden_btn, GuideOverlay::GoldenRatio),
                (&self.guide_grid_btn, GuideOverlay::Grid),
                (&self.guide_cross_btn, GuideOverlay::CenterCross),
            ] {
                btn.connect_toggled(glib::clone!(
                    #[weak(rename_to = obj)]
                    self.obj(),
                    move |b| {
                        if !b.is_active() {
                            return;
                        }
                        let imp = obj.imp();
                        imp.draw_canvas.set_guide_overlay(guide);
                        let enabled = guide != GuideOverlay::None;
                        if enabled {
                            imp.guides_menu_btn.add_css_class("accent");
                        } else {
                            imp.guides_menu_btn.remove_css_class("accent");
                        }
                        if let Some(app) =
                            gio::Application::default().and_downcast::<crate::LpApplication>()
                        {
                            app.set_edit_grid_enabled(enabled);
                        }
                    }
                ));
            }

            self.guide_grid_spacing_spin.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sp| {
                    obj.imp()
                        .draw_canvas
                        .set_grid_spacing(sp.value().round() as i32);
                }
            ));

            // Export Quality controls synced with GSettings (safe fallback when no app)
            let (init_jpeg, init_png) = gio::Application::default()
                .and_downcast::<crate::LpApplication>()
                .map_or((92, 6), |app| {
                    (
                        app.export_jpeg_quality().clamp(10, 100),
                        app.export_png_compression().clamp(0, 9),
                    )
                });
            self.export_jpeg_quality.set(init_jpeg);
            self.export_png_compression.set(init_png);
            self.syncing_export_controls.set(true);
            self.export_jpeg_quality_scale.set_value(init_jpeg as f64);
            self.export_jpeg_quality_label
                .set_label(&format!("{init_jpeg}%"));
            self.export_png_compression_scale.set_value(init_png as f64);
            self.export_png_compression_label
                .set_label(&init_png.to_string());
            self.syncing_export_controls.set(false);

            self.export_jpeg_quality_scale.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sc| {
                    let imp = obj.imp();
                    let val = sc.value().round().clamp(10.0, 100.0) as i32;
                    imp.export_jpeg_quality.set(val);
                    imp.export_jpeg_quality_label.set_label(&format!("{val}%"));
                    if !imp.syncing_export_controls.get()
                        && let Some(app) =
                            gio::Application::default().and_downcast::<crate::LpApplication>()
                    {
                        app.set_export_jpeg_quality(val);
                    }
                }
            ));

            self.export_png_compression_scale.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |sc| {
                    let imp = obj.imp();
                    let val = sc.value().round().clamp(0.0, 9.0) as i32;
                    imp.export_png_compression.set(val);
                    imp.export_png_compression_label.set_label(&val.to_string());
                    if !imp.syncing_export_controls.get()
                        && let Some(app) =
                            gio::Application::default().and_downcast::<crate::LpApplication>()
                    {
                        app.set_export_png_compression(val);
                    }
                }
            ));
        }

        fn sync_studio_tab_buttons(&self) {
            self.syncing_studio_tabs.set(true);
            let shown = self.studio_split_view.shows_sidebar();
            let page = self.studio_stack.visible_child_name();
            self.studio_sidebar_toggle.set_active(shown);
            self.studio_layers_btn
                .set_active(page.as_deref().is_none_or(|p| p == "layers"));
            self.studio_adjust_btn
                .set_active(page.as_deref() == Some("adjust"));
            self.studio_layout_btn
                .set_active(page.as_deref() == Some("layout"));
            self.syncing_studio_tabs.set(false);
        }

        fn refresh_visible_studio_panel(&self) {
            self.refresh_adjust_locked_state();
            if let Some(panels) = self.studio_panels.borrow().as_ref() {
                match self.studio_stack.visible_child_name().as_deref() {
                    Some("layers") => panels.refresh_layers(&self.draw_canvas),
                    Some("layout") => panels.refresh_dimensions(&self.draw_canvas),
                    _ => panels.refresh_histogram(&self.draw_canvas),
                }
            }
        }

        /// Push the active layer's lock state into the color controls.
        ///
        /// Called from `layers-changed` and whenever a studio page becomes
        /// visible, so the state is correct even when the Adjust tab was never
        /// built/visible: the controls hold the flag themselves rather than
        /// querying the canvas when they render.
        fn refresh_adjust_locked_state(&self) {
            // Only a *present* active layer can be locked. With no layer at all
            // `is_active_layer_editable()` is also false, but this hint would then
            // blame a lock that does not exist.
            //
            // Kept deliberately after review: `set_locked()` is the only place
            // that disables the colour controls, so dropping this clause would
            // not "explain dead sliders" — it would disable live ones and label
            // them as locked. The no-layer path is unreachable anyway every
            // constructor yields at least one layer and the panel refuses to
            // delete the last one.
            let locked = self.draw_canvas.active_layer_index().is_some()
                && !self.draw_canvas.is_active_layer_editable();
            if let Some(panels) = self.studio_panels.borrow().as_ref() {
                panels.set_locked(&self.draw_canvas, locked);
            }
        }

        async fn resolve_icc_profile_bytes(&self, cancellable: &gio::Cancellable) -> Option<Vec<u8>> {
            if self.icc_profile_probed.get() {
                return self.cached_icc_profile.borrow().clone();
            }

            let Some(orig_file) = self.obj().original_image().file() else {
                self.icc_profile_probed.set(true);
                return None;
            };
            let mut loader = glycin::Loader::new(orig_file);
            loader.accepted_memory_formats(glycin::MemoryFormatSelection::B8g8r8a8Premultiplied);
            loader.cancellable(cancellable.clone());
            let Ok(mut image) = loader.load().await else {
                return None;
            };
            let Ok(frame) = image.next_frame().await else {
                return None;
            };
            let bytes = frame.details().color_icc_profile().map(|b| b.to_vec());
            *self.cached_icc_profile.borrow_mut() = bytes.clone();
            self.icc_profile_probed.set(true);
            bytes
        }

        fn disconnect_root_active_handler(&self) {
            if let Some((weak, handler_id)) = self.root_active_handler.take()
                && let Some(win) = weak.upgrade()
            {
                win.disconnect(handler_id);
            }
        }

        fn focus_draw_canvas_if_idle(&self) {
            let obj = self.obj();
            if self.draw_canvas.has_image()
                && obj.is_mapped()
                && !has_visible_dialog(&obj)
                && !focus_is_text_input(&obj)
            {
                self.draw_canvas.grab_focus();
            }
        }

        /// The editor now always opens in drawing mode. Cropping is folded into
        /// the drawing canvas, so there is no mode switch left to drive.
        fn start_drawing(&self) {
            self.draw_toolbar.set_visible(true);
            if self.draw_canvas.has_image() {
                self.focus_draw_canvas_if_idle();
            } else {
                self.ensure_draw_loaded();
            }
        }

        fn ensure_draw_loaded(&self) {
            if self.draw_canvas.has_image() || self.draw_loading.get() {
                return;
            }

            let obj = self.obj();
            let Some(file) = obj.original_image().file() else {
                return;
            };

            let cancellable = gio::Cancellable::new();
            if let Some(old) = self.load_cancellable.replace(Some(cancellable.clone())) {
                old.cancel();
            }

            self.draw_loading.set(true);

            glib::spawn_future_local(glib::clone!(
                #[weak]
                obj,
                async move {
                    let imp = obj.imp();
                    if let Err(err) = imp
                        .draw_canvas
                        .load_with_cancellable(file, Some(&cancellable))
                        .await
                    {
                        if imp.load_cancellable.borrow().as_ref() == Some(&cancellable) {
                            imp.draw_canvas.clear_preview_handoff();
                        }
                        if !err.is_cancelled() && !cancellable.is_cancelled() {
                            tracing::warn!("Failed to load image for drawing: {err}");
                            obj.window_show_error(
                                &gettext("Failed to open the image for drawing."),
                                &format!("Failed to load the image for drawing:\n\n{err}"),
                                ErrorType::Loader,
                            );
                        }
                    }
                    if imp.load_cancellable.borrow().as_ref() == Some(&cancellable) {
                        let _ = imp.load_cancellable.take();
                        imp.draw_loading.set(false);
                        if !imp.draw_canvas.has_image() {
                            imp.draw_canvas.clear_preview_handoff();
                        }
                        imp.loaded_dimensions.set(imp.draw_canvas.canvas_dimensions());
                        imp.quarter_turns.set(0);
                        if let Some(panels) = imp.studio_panels.borrow().as_ref() {
                            panels.refresh_layers(&imp.draw_canvas);
                            panels.refresh_dimensions(&imp.draw_canvas);
                            if imp.studio_split_view.shows_sidebar()
                                && imp.studio_stack.visible_child_name().as_deref() == Some("adjust")
                            {
                                panels.refresh_histogram(&imp.draw_canvas);
                            }
                        }
                        imp.update_draw_buttons();
                        imp.focus_draw_canvas_if_idle();
                    }
                }
            ));
        }

        fn update_zoom_label(&self, fallback_level: f64) {
            let pct = self
                .draw_canvas
                .display_zoom_percent()
                .unwrap_or(fallback_level * 100.0)
                .round()
                .max(1.0) as i32;
            self.zoom_fit_btn.set_label(&format!("{pct}%"));
        }

        pub(super) fn update_draw_buttons(&self) {
            let has_image = self.draw_canvas.has_image();
            let has_selection = self.draw_canvas.has_selection();
            let has_active_object = self.draw_canvas.has_active_object();
            let busy = self.filter_busy.get() || self.is_saving.get();
            let tool = self.draw_canvas.tool();

            for button in [
                &self.tool_select,
                &self.tool_move,
                &self.tool_hand,
                &self.tool_pencil,
                &self.tool_brush,
                &self.tool_eraser,
                &self.tool_highlight,
                &self.tool_clone,
                &self.tool_line,
                &self.tool_arrow,
                &self.tool_rectangle,
                &self.tool_round_rect,
                &self.tool_ellipse,
                &self.tool_text,
                &self.tool_callout,
                &self.tool_bucket,
                &self.tool_redact,
                &self.tool_picker,
                &self.tool_crop,
            ] {
                button.set_sensitive(has_image && !busy);
            }

            let (badge_icon, badge_name) = tool_badge_info(tool);
            self.active_tool_icon.set_icon_name(Some(badge_icon));
            self.active_tool_label.set_label(&badge_name);

            let context_page = match tool {
                DrawTool::Move => "move",
                DrawTool::Hand => "hand",
                DrawTool::Select => "select",
                DrawTool::Brush => "brush",
                DrawTool::Line
                | DrawTool::Arrow
                | DrawTool::Rectangle
                | DrawTool::RoundedRectangle
                | DrawTool::Ellipse => "shape",
                DrawTool::Bucket => "bucket",
                DrawTool::Redact => "redact",
                DrawTool::Clone => "clone",
                DrawTool::Callout => "callout",
                DrawTool::Crop => "crop",
                DrawTool::Text => "text",
                DrawTool::Picker => "picker",
                _ => "empty",
            };
            self.context_bar_stack.set_visible_child_name(context_page);
            if context_page == "shape" {
                self.shape_fill_options_box.set_visible(matches!(
                    tool,
                    DrawTool::Rectangle | DrawTool::RoundedRectangle | DrawTool::Ellipse
                ));
            }
            if let Some((ox, oy, ow, oh)) = self.draw_canvas.active_object_bounds_i32() {
                self.move_layer_pos_label
                    .set_label(&format!("{}  X {ox}  Y {oy}  {ow}×{oh}", gettext("Obj")));
            } else if let Some((lx, ly, lw, lh)) = self.draw_canvas.active_layer_bounds() {
                self.move_layer_pos_label
                    .set_label(&format!("X {lx}  Y {ly}  {lw}×{lh}"));
            } else {
                self.move_layer_pos_label.set_label("—");
            }
            self.move_auto_select_btn.set_sensitive(has_image && !busy);
            self.move_transform_btn.set_sensitive(has_image && !busy);
            for btn in [
                &self.align_left_btn,
                &self.align_hcenter_btn,
                &self.align_right_btn,
                &self.align_top_btn,
                &self.align_vcenter_btn,
                &self.align_bottom_btn,
                &self.hand_fit_btn,
                &self.hand_100_btn,
                &self.hand_200_btn,
                &self.select_all_btn,
            ] {
                btn.set_sensitive(has_image && !busy);
            }
            self.select_none_btn
                .set_sensitive(has_image && !busy && (has_selection || has_active_object));
            if let Some(panels) = self.studio_panels.borrow().as_ref() {
                panels.set_sensitive_busy(has_image, busy);
            }
            self.compare_menu_btn
                .set_sensitive(has_image && !busy && self.draw_canvas.has_original_surface());

            self.draw_undo.set_sensitive(!busy && self.draw_canvas.can_undo());
            self.draw_redo.set_sensitive(!busy && self.draw_canvas.can_redo());
            self.draw_copy.set_sensitive(has_image && !busy);
            self.draw_cut
                .set_sensitive(has_image && !busy && (has_selection || has_active_object));
            self.draw_paste.set_sensitive(has_image && !busy);
            self.draw_filters.set_sensitive(has_image && !busy);
            self.filter_grid.set_sensitive(has_image && !busy);
            self.draw_clear.set_sensitive(has_image && !busy);
            self.draw_crop
                .set_sensitive(has_image && !busy && has_selection);
            self.object_actions_box
                .set_visible(has_active_object || tool == DrawTool::Select);
            let can_act_on_object = has_image && !busy && has_active_object;
            for btn in [
                &self.object_front_btn,
                &self.object_raise_btn,
                &self.object_lower_btn,
                &self.object_back_btn,
                &self.object_duplicate_btn,
                &self.object_delete_btn,
            ] {
                btn.set_sensitive(can_act_on_object);
            }
            if has_selection {
                self.draw_crop.add_css_class("suggested-action");
            } else {
                self.draw_crop.remove_css_class("suggested-action");
            }
            self.draw_rotate_ccw.set_sensitive(has_image && !busy);
            self.draw_rotate_cw.set_sensitive(has_image && !busy);
            self.draw_flip_h.set_sensitive(has_image && !busy);
            self.draw_flip_v.set_sensitive(has_image && !busy);
            self.draw_color.set_sensitive(has_image && !busy);
            self.palette_menu_btn.set_sensitive(has_image && !busy);
            self.draw_opacity.set_sensitive(has_image && !busy);
            self.palette_box.set_sensitive(has_image && !busy);
            self.recent_color_1.set_sensitive(has_image && !busy);
            self.recent_color_2.set_sensitive(has_image && !busy);
            self.recent_color_3.set_sensitive(has_image && !busy);
            let uses_width =
                !busy && has_image && (tool_uses_line_width(tool) || has_active_object);
            self.draw_width.set_sensitive(uses_width);
            self.draw_width_scale.set_sensitive(uses_width);
            let fillable = matches!(
                tool,
                DrawTool::Rectangle | DrawTool::RoundedRectangle | DrawTool::Ellipse
            ) || self.draw_canvas.active_object_is_fillable();
            self.options_stroke_box.set_visible(
                uses_width || fillable || matches!(tool, DrawTool::Bucket | DrawTool::Text),
            );
            self.draw_fill.set_visible(fillable);
            self.draw_fill.set_sensitive(!busy && has_image && fillable);
            self.zoom_out_btn.set_sensitive(has_image && !busy);
            self.zoom_fit_btn.set_sensitive(has_image && !busy);
            self.zoom_in_btn.set_sensitive(has_image && !busy);
            self.zoom_preset_selection_btn
                .set_sensitive(has_image && !busy && (has_selection || has_active_object));
            if has_image {
                self.update_zoom_label(self.draw_canvas.zoom_level());
            }
            self.draw_canvas.set_sensitive(!busy);

            let canvas_info = if let Some((sw, sh)) = self.draw_canvas.selection_dimensions() {
                format!("{}: {sw} × {sh}", gettext("Sel"))
            } else if let Some((w, h)) = self.draw_canvas.canvas_dimensions() {
                format!("{w} × {h}")
            } else {
                "—".to_string()
            };
            self.canvas_info_label.set_label(&canvas_info);

            let layer_name = self
                .draw_canvas
                .active_layer_index()
                .and_then(|idx| self.draw_canvas.layer_summaries().into_iter().nth(idx))
                .map(|summary| summary.name)
                .unwrap_or_else(|| "—".to_string());
            self.active_layer_label.set_label(&layer_name);

            self.filter_scope_label.set_label(&if has_selection {
                gettext("Selection")
            } else {
                gettext("Entire Image")
            });

            self.update_header_title();
        }

        pub(super) async fn save_draw(&self, new_file: &gio::File, cancellable: gio::Cancellable) -> bool {
            let obj = self.obj();

            // A slider preview that was never confirmed with "Apply" is still what
            // the user sees and expects to save. Bake it into the layer first so it
            // becomes a regular undoable edit instead of being silently dropped.
            //
            // `had_preview` is what separates "nothing to commit" (which also
            // returns false) from "the active layer refused the edit". A rejected
            // commit keeps the preview armed, so the document stays marked as
            // modified and the panel keeps showing the values on screen.
            let refuse_save = |detail: String| -> bool {
                obj.window_show_error(&gettext("Failed to save image."), &detail, ErrorType::General);
                self.set_saving_status(None);
                false
            };

            let had_preview = self.draw_canvas.has_pending_live_adjustments();
            if had_preview && !self.draw_canvas.commit_pending_live_adjustments() {
                // The preview could not be baked in because the active layer is
                // locked. Writing the file anyway would silently persist pixels
                // that differ from what is on screen, so stop and say why.
                return refuse_save(gettext(
                    "The selected layer is locked, so the color adjustments on screen could not be applied. Unlock the layer or press Reset, then save again.",
                ));
            }
            if self.draw_canvas.is_text_editing()
                && !self.draw_canvas.commit_active_text()
                && self.draw_canvas.is_text_editing()
            {
                return refuse_save(gettext(
                    "The selected layer is locked, so the pending text box could not be applied. Unlock the layer or cancel the text edit, then save again.",
                ));
            }
            if self.draw_canvas.has_active_callout() {
                if !self.draw_canvas.commit_active_callout()
                    && self.draw_canvas.has_active_callout()
                {
                    return refuse_save(gettext(
                        "The selected layer is locked, so the pending callout could not be applied. Unlock the layer or cancel the callout, then save again.",
                    ));
                }
                self.callout_caption_entry.set_text("");
            }
            if self.draw_canvas.has_floating_selection()
                && !self.draw_canvas.commit_floating_selection()
                && self.draw_canvas.has_floating_selection()
            {
                return refuse_save(gettext(
                    "The selected layer is locked, so the floating selection could not be applied. Unlock the layer before saving.",
                ));
            }

            let Some((data, width, height, stride)) = self.draw_canvas.surface_snapshot() else {
                return false;
            };

            let (Ok(w), Ok(h), Ok(s)) = (
                usize::try_from(width),
                usize::try_from(height),
                usize::try_from(stride),
            ) else {
                return false;
            };
            let Some(row_bytes) = w.checked_mul(4) else {
                return false;
            };
            if w == 0 || h == 0 || s < row_bytes || data.len() < (h - 1) * s + row_bytes {
                return false;
            }

            let candidate_mime = guess_image_mime_type(new_file)
                .or_else(|| obj.original_image().metadata().mime_type())
                .or_else(|| {
                    obj.original_image()
                        .file()
                        .as_ref()
                        .and_then(guess_image_mime_type)
                })
                .unwrap_or_else(|| "image/png".to_string());

            let config = glycin::config::Config::cached().await;
            let mime_type = if config
                .editor(&glycin::MimeType::new(candidate_mime.clone()))
                .is_ok_and(|e| e.is_creator())
            {
                candidate_mime
            } else {
                tracing::debug!(
                    "Format '{candidate_mime}' is not supported by glycin::Creator, falling back to image/png"
                );
                "image/png".to_string()
            };

            let opaque_white = matches!(
                mime_type.as_str(),
                "image/jpeg"
                    | "image/bmp"
                    | "image/x-portable-bitmap"
                    | "image/x-portable-graymap"
                    | "image/x-portable-pixmap"
                    | "image/x-portable-anymap"
            ) || config
                .editor(&glycin::MimeType::new(mime_type.clone()))
                .is_ok_and(|e| !e.creator_memory_formats().iter().any(|f| f.has_alpha()));

            self.set_saving_status(Some(gettext("Saving Image")));

            let Ok(converted) = gio::spawn_blocking(move || {
                convert_cairo_bgra_pixels(data, w, h, s, opaque_white)
            })
            .await
            else {
                self.set_saving_status(None);
                return false;
            };

            if cancellable.is_cancelled() {
                tracing::debug!("Saving image canceled");
                self.set_saving_status(None);
                return false;
            }

            let mut creator = match glycin::Creator::new(glycin::MimeType::new(mime_type)).await {
                Ok(creator) => creator,
                Err(err) => {
                    tracing::warn!("Failed to create image encoder: {err}");
                    obj.window_show_error(
                        &gettext("Failed to save image."),
                        &format!("Failed to create image encoder:\n\n{err}"),
                        ErrorType::General,
                    );
                    self.set_saving_status(None);
                    return false;
                }
            };
            creator.cancellable(cancellable.clone());

            let jpeg_quality = self.export_jpeg_quality.get().clamp(10, 100) as u8;
            let png_comp_level = self.export_png_compression.get().clamp(0, 9);
            let glycin_compression = ((png_comp_level * 100) / 9).clamp(0, 100) as u8;
            let _ = creator.set_encoding_quality(jpeg_quality);
            let _ = creator.set_encoding_compression(glycin_compression);

            let icc_profile_bytes = self.resolve_icc_profile_bytes(&cancellable).await;
            if cancellable.is_cancelled() {
                tracing::debug!("Saving image canceled");
                self.set_saving_status(None);
                return false;
            }

            let (pixel_density, key_value) = {
                let orig_img = obj.original_image();
                let metadata = orig_img.metadata();
                let pixel_density = metadata.pixel_density().and_then(|pd| {
                    let dpi = pd.dpi();
                    let x = dpi.x().value();
                    let y = dpi.y().value();
                    if !x.is_finite() || !y.is_finite() || x <= 0.0 || y <= 0.0 {
                        return None;
                    }
                    let oriented = if matches!(
                        metadata.orientation().rotate(),
                        Rotation::_90 | Rotation::_270
                    ) {
                        PixelDensity::new(pd.y(), pd.x())
                    } else {
                        pd
                    };
                    if self.is_canvas_rotated_90_270(width, height) {
                        Some(PixelDensity::new(oriented.y(), oriented.x()))
                    } else {
                        Some(oriented)
                    }
                });
                let mut kv = BTreeMap::new();
                if let Some(v) = metadata.creator() {
                    kv.insert("Author".to_string(), v);
                }
                if let Some(v) = metadata.rights() {
                    kv.insert("Copyright".to_string(), v);
                }
                if let Some(v) = metadata.software() {
                    kv.insert("Software".to_string(), v);
                }
                if let Some(v) = metadata.user_comment() {
                    kv.insert("Comment".to_string(), v);
                }
                (pixel_density, kv)
            };

            if !key_value.is_empty() {
                let _ = creator.set_metadata_key_value(key_value);
            }

            let frame_result = match converted {
                ConvertedPixels::Rgb(bytes) => {
                    creator.add_frame(width as u32, height as u32, glycin::MemoryFormat::R8g8b8, bytes)
                }
                ConvertedPixels::Rgba(bytes) => creator.add_frame(
                    width as u32,
                    height as u32,
                    glycin::MemoryFormat::R8g8b8a8,
                    bytes,
                ),
            };

            let new_frame = match frame_result {
                Ok(frame) => frame,
                Err(err) => {
                    tracing::warn!("Failed to add frame: {err}");
                    obj.window_show_error(
                        &gettext("Failed to save image."),
                        &format!("Failed to add image frame:\n\n{err}"),
                        ErrorType::General,
                    );
                    self.set_saving_status(None);
                    return false;
                }
            };

            if let Some(density) = pixel_density {
                let _ = new_frame.set_pixel_density(Some(density));
            }
            if let Some(icc_bytes) = icc_profile_bytes {
                let _ = new_frame.set_color_icc_profile(Some(icc_bytes));
            }

            let encoded = match creator.create().await {
                Ok(encoded) => encoded,
                Err(err) if err.is_cancelled() => {
                    tracing::debug!("Saving image canceled");
                    self.set_saving_status(None);
                    return false;
                }
                Err(err) => {
                    tracing::warn!("Failed to encode image: {err}");
                    obj.window_show_error(
                        &gettext("Failed to save image."),
                        &format!("Failed to encode image:\n\n{err}"),
                        ErrorType::General,
                    );
                    self.set_saving_status(None);
                    return false;
                }
            };

            let save_result = gio::CancellableFuture::new(
                new_file.replace_contents_future(
                    encoded.data_full(),
                    None,
                    false,
                    gio::FileCreateFlags::NONE,
                ),
                cancellable,
            )
            .await;

            match save_result {
                Err(_) => {
                    tracing::debug!("Saving image canceled");
                    self.set_saving_status(None);
                    return false;
                }
                Ok(Err((_, err))) => {
                    if err.matches(gio::IOErrorEnum::Cancelled) {
                        tracing::debug!("Saving image canceled");
                    } else {
                        obj.window_show_error(
                            &gettext("Failed to Save Image"),
                            &format!("Failed to write file:\n\n{err:?}"),
                            ErrorType::General,
                        );
                    }
                    self.set_saving_status(None);
                    return false;
                }
                Ok(Ok(_)) => {}
            }

            true
        }

        /// Close editing view
        fn cancel(&self) {
            self.save.popdown();
            self.draw_filters.popdown();
            self.palette_menu_btn.popdown();
            self.compare_menu_btn.popdown();
            self.guides_menu_btn.popdown();
            self.zoom_menu_popover.popdown();

            if let Some(cancellable) = self.save_cancellable.replace(None) {
                cancellable.cancel();
            }

            if self.is_saving.get() {
                return;
            }

            if self.filter_busy.replace(false) {
                self.filter_seq.set(self.filter_seq.get().wrapping_add(1));
                self.draw_canvas.cancel_pending_filter();
                self.update_draw_buttons();
                self.update_save_state(false);
            }

            if self.cancel_in_flight.replace(true) {
                return;
            }

            if let Some(cancellable) = self.load_cancellable.replace(None) {
                cancellable.cancel();
            }

            let obj = self.obj().to_owned();
            glib::spawn_future_local(async move {
                let res = obj.ensure_saved().await;
                let imp = obj.imp();
                imp.cancel_in_flight.set(false);
                if res == glib::Propagation::Proceed {
                    if let Some(saved_file) = imp.saved_file.take() {
                        let return_view = imp.draw_canvas.export_view_transform();
                        let canvas_dims = imp.draw_canvas.canvas_dimensions();
                        obj.window_inspect(|w| {
                            w.show_specific_image_with_view(saved_file, return_view, canvas_dims)
                        });
                    } else {
                        let return_view = imp.draw_canvas.export_view_transform();
                        let canvas_dims = imp.draw_canvas.canvas_dimensions();
                        obj.window_inspect(|w| {
                            w.show_image();
                            if let Some(view) = return_view
                                && let Some(image) = w.image_view().current_image()
                            {
                                image.apply_edit_view_transform_with_dims(view, canvas_dims);
                            }
                        });
                    }
                }
            });
        }

        pub(super) async fn save_copy_inner(
            &self,
            navigate_on_success: bool,
        ) -> Option<gio::File> {
            let obj = self.obj();
            self.save.popdown();

            if self.is_saving.get() || self.filter_busy.get() {
                return None;
            }

            let current_file = obj.original_image().file()?;

            self.is_saving.set(true);
            let _guard = SavingGuard(obj.downgrade());
            self.update_save_state(true);
            self.update_draw_buttons();

            let file_dialog = gtk::FileDialog::new();

            let filters = gio::ListStore::new::<gtk::FileFilter>();

            let all_images = gtk::FileFilter::new();
            all_images.set_name(Some(&gettext("All Images")));
            all_images.add_mime_type("image/png");
            all_images.add_mime_type("image/jpeg");
            all_images.add_mime_type("image/webp");
            let config = glycin::config::Config::cached().await;
            for (mime, editor) in config.editors() {
                if editor.is_creator() {
                    all_images.add_mime_type(mime.as_str());
                }
            }
            filters.append(&all_images);

            let png_filter = gtk::FileFilter::new();
            png_filter.set_name(Some(&gettext("PNG Image")));
            png_filter.add_mime_type("image/png");
            filters.append(&png_filter);

            let jpeg_filter = gtk::FileFilter::new();
            jpeg_filter.set_name(Some(&gettext("JPEG Image")));
            jpeg_filter.add_mime_type("image/jpeg");
            filters.append(&jpeg_filter);

            let webp_filter = gtk::FileFilter::new();
            webp_filter.set_name(Some(&gettext("WebP Image")));
            webp_filter.add_mime_type("image/webp");
            filters.append(&webp_filter);

            file_dialog.set_filters(Some(&filters));
            file_dialog.set_default_filter(Some(&all_images));

            let suggested_file = if let Some(path) = current_file.path() {
                if let Some(basename) = path.file_stem() {
                    let orig_ext_creatable = path.extension().is_some()
                        && guess_image_mime_type(&current_file).is_some_and(|mime| {
                            config
                                .editor(&glycin::MimeType::new(mime))
                                .is_ok_and(|e| e.is_creator())
                        });
                    let suggested_ext = if orig_ext_creatable {
                        path.extension().map(|e| e.to_os_string())
                    } else {
                        Some(std::ffi::OsString::from("png"))
                    };

                    let mut first_candidate = None;
                    let mut suggested_file = None;
                    for i in 1..20 {
                        let mut new_path = path.clone();
                        let mut new_filename = basename.to_os_string();

                        // Translators: Filename suffix, {} is replaced by a number
                        new_filename.push(
                            ngettext(" (Edited)", " (Edited {})", i).replace("{}", &i.to_string()),
                        );

                        if let Some(ext) = &suggested_ext {
                            new_filename.push(".");
                            new_filename.push(ext);
                        }

                        new_path.set_file_name(new_filename);

                        let file = gio::File::for_path(&new_path);
                        if first_candidate.is_none() {
                            first_candidate = Some(file.clone());
                        }
                        let file_exists = file
                            .query_info_future(
                                gio::FILE_ATTRIBUTE_STANDARD_NAME,
                                gio::FileQueryInfoFlags::NONE,
                                glib::Priority::DEFAULT,
                            )
                            .await
                            .is_ok();

                        if !file_exists {
                            suggested_file = Some(file);
                            break;
                        }
                    }

                    suggested_file
                        .or_else(|| (!orig_ext_creatable).then_some(first_candidate).flatten())
                        .unwrap_or_else(|| current_file.clone())
                } else {
                    current_file.clone()
                }
            } else {
                current_file.clone()
            };

            file_dialog.set_initial_file(Some(&suggested_file));

            match file_dialog.save_future(obj.try_window().as_ref()).await {
                Err(err) if err.matches(gtk::DialogError::Dismissed) => {
                    tracing::debug!("Save copy dialog dismissed");
                    None
                }
                Err(err) => {
                    tracing::error!("Failed to open save dialog: {err}");
                    None
                }
                Ok(new_file) => {
                    let cancellable = gio::Cancellable::new();
                    if let Some(old_cancellable) =
                        self.save_cancellable.replace(Some(cancellable.clone()))
                    {
                        old_cancellable.cancel();
                    }

                    if self.save_draw(&new_file, cancellable).await {
                        self.draw_canvas.mark_saved();
                        self.has_unsaved_changes.replace(false);
                        self.set_saving_status(None);
                        if navigate_on_success {
                            let return_view = self.draw_canvas.export_view_transform();
                            let canvas_dims = self.draw_canvas.canvas_dimensions();
                            obj.window_inspect(|w| {
                                w.show_specific_image_with_view(
                                    new_file.clone(),
                                    return_view,
                                    canvas_dims,
                                )
                            });
                        }
                        Some(new_file)
                    } else {
                        None
                    }
                }
            }
        }

        pub(super) async fn save_overwrite_inner(
            &self,
            navigate_on_success: bool,
        ) -> Result<gio::File, ()> {
            let obj = self.obj();
            self.save.popdown();

            if self.is_saving.get() || self.filter_busy.get() {
                return Err(());
            }

            if !self.can_overwrite() {
                return Err(());
            }

            let Some(original_file) = obj.original_image().file() else {
                return Err(());
            };
            let Some(current_path) = original_file.path() else {
                return Err(());
            };
            let Some(parent_dir) = current_path.parent() else {
                return Err(());
            };

            self.is_saving.set(true);
            let _guard = SavingGuard(obj.downgrade());
            self.update_save_state(true);
            self.update_draw_buttons();

            let pid = std::process::id();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
            // Hidden temp filename without an image extension so FileMonitor
            // ignores it and existing files are never clobbered.
            let tmp_path = parent_dir.join(format!(".loupe-tmp-{pid}-{nanos}-{seq}"));
            let tmp_file = gio::File::for_path(&tmp_path);

            let cancellable = gio::Cancellable::new();
            if let Some(old_cancellable) =
                self.save_cancellable.replace(Some(cancellable.clone()))
            {
                old_cancellable.cancel();
            }

            tracing::debug!("Saving changes …");
            let written = self.save_draw(&tmp_file, cancellable.clone()).await;
            tracing::debug!("Image written: {written}");

            if !written {
                let _ = tmp_file.delete_future(glib::Priority::DEFAULT).await;
                return Err(());
            }

            tracing::debug!("Moving image to trash '{}'", original_file.uri());
            self.set_saving_status(Some(gettext("Moving Original to Trash")));
            let trash_result = gio::CancellableFuture::new(
                original_file.trash_future(glib::Priority::DEFAULT),
                cancellable,
            )
            .await;

            match trash_result {
                Err(_) => {
                    tracing::debug!("Trashing image canceled");
                    let _ = tmp_file.delete_future(glib::Priority::DEFAULT).await;
                    self.set_saving_status(None);
                    return Err(());
                }
                Ok(Err(err)) => {
                    let _ = tmp_file.delete_future(glib::Priority::DEFAULT).await;
                    obj.window_show_error(
                        &gettext("Failed to save image."),
                        &format!("Failed to move image {current_path:?} to trash and therefore couldn't save image: {err}"),
                        ErrorType::General,
                    );
                    self.set_saving_status(None);
                    return Err(());
                }
                Ok(Ok(())) => {}
            }

            // Original is now in the trash; clear save_cancellable so Cancel
            // cannot abort the atomic rename and strand the temp file.
            let _ = self.save_cancellable.take();
            tracing::debug!("Moving '{}' to '{}'", tmp_file.uri(), original_file.uri());
            self.set_saving_status(Some(gettext("Finalizing Save Operation")));
            let move_result = tmp_file
                .move_future(
                    &original_file,
                    gio::FileCopyFlags::NONE,
                    glib::Priority::DEFAULT,
                )
                .0
                .await;

            if let Err(err) = move_result {
                // Preserve tmp_file since the original was already moved to the trash.
                obj.window_show_error(
                    &gettext("Failed to save image."),
                    &format!(
                        "The original file was moved to the trash, and moving the saved image from {:?} to {:?} failed: {err}",
                        tmp_file.path().unwrap_or_default(),
                        original_file.path().unwrap_or_default(),
                    ),
                    ErrorType::General,
                );
                self.set_saving_status(None);
                return Err(());
            }

            self.draw_canvas.mark_saved();
            self.has_unsaved_changes.replace(false);
            self.set_saving_status(None);
            if navigate_on_success {
                let return_view = self.draw_canvas.export_view_transform();
                let canvas_dims = self.draw_canvas.canvas_dimensions();
                obj.window_inspect(|w| {
                    w.show_specific_image_with_view(
                        original_file.clone(),
                        return_view,
                        canvas_dims,
                    )
                });
            }

            Ok(original_file)
        }

        fn set_saving_status(&self, message: Option<String>) {
            let is_saving = message.is_some();
            self.saving_status.set_label(&message.unwrap_or_default());
            self.saving_revealer.set_reveal_child(is_saving);
            self.update_save_state(is_saving);

            if is_saving {
                if self.saving_info_timeout.borrow().is_none()
                    && !self.saving_info.reveals_child()
                {
                    // Show text and spinner delayed
                    let source_id = glib::timeout_add_local_once(
                        std::time::Duration::from_millis(
                            self.saving_revealer.transition_duration().into(),
                        ),
                        glib::clone!(
                            #[weak(rename_to=imp)]
                            self,
                            move || {
                                let _ = imp.saving_info_timeout.take();
                                imp.saving_info.set_reveal_child(true);
                            }
                        ),
                    );
                    self.saving_info_timeout.replace(Some(source_id));
                }
            } else {
                if let Some(source_id) = self.saving_info_timeout.take() {
                    source_id.remove();
                }
                self.saving_info.set_reveal_child(false);
            }
        }

        pub(super) fn can_overwrite(&self) -> bool {
            self.can_trash.get() && self.can_overwrite_format.get()
        }

        pub(super) fn is_save_sensitive(&self) -> bool {
            self.draw_canvas.has_changes()
        }

        pub fn update_save_state(&self, force_disabled: bool) {
            let obj = self.obj();
            let blocked = force_disabled || self.is_saving.get() || self.filter_busy.get();

            if !blocked {
                self.has_unsaved_changes.replace(self.is_save_sensitive());
            }

            let enabled = self.is_save_sensitive() && !blocked;

            self.save.set_sensitive(enabled);
            obj.action_set_enabled("edit.save-overwrite", enabled && self.can_overwrite());
            obj.action_set_enabled("edit.save-copy", enabled);
            self.update_header_title();
        }
    }
}

glib::wrapper! {
    pub struct LpEditWindow(ObjectSubclass<imp::LpEditWindow>)
    @extends gtk::Widget, adw::Bin,
    @implements gtk::Buildable, gtk::Accessible, gtk::ConstraintTarget;
}

impl LpEditWindow {
    pub fn new(image: LpImage) -> Self {
        let handoff_with_preview = image.edit_handoff_with_preview_orientation();
        let view_snap = if handoff_with_preview.is_none() {
            image.view_transform_snapshot()
        } else {
            None
        };
        let edit_window: Self = glib::Object::builder()
            .property("original_image", image)
            .build();
        if let Some((handoff, preview_orientation)) = handoff_with_preview {
            edit_window
                .imp()
                .draw_canvas
                .set_edit_handoff_with_preview_orientation(handoff, preview_orientation);
        } else if let Some(view_snap) = view_snap {
            edit_window
                .imp()
                .draw_canvas
                .set_initial_view_transform(view_snap);
        }
        edit_window
    }

    pub fn copy_to_clipboard(&self) {
        self.imp().copy_to_clipboard();
    }

    /// Returns if the window should proceed with closing
    pub async fn ensure_saved(&self) -> glib::Propagation {
        let _ = self.imp().saved_file.take();
        if self.has_unsaved_changes() {
            let can_overwrite = self.imp().can_overwrite();
            let dialog = adw::AlertDialog::new(
                Some(&gettext("Save Changes?")),
                Some(&gettext(
                    "There are unsaved image editing changes. Closing without saving will permanently lose these modifications.",
                )),
            );

            dialog.add_response("cancel", &gettext("Cancel"));
            dialog.add_response("discard", &gettext("Discard"));
            let save_label = if can_overwrite {
                gettext("Save")
            } else {
                gettext("Save As…")
            };
            dialog.add_response("save", &save_label);

            dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);

            let res = dialog.choose_future(Some(self)).await;

            match res.as_str() {
                "cancel" => glib::Propagation::Stop,
                "close" => glib::Propagation::Stop,
                "discard" => {
                    self.imp().has_unsaved_changes.replace(false);
                    glib::Propagation::Proceed
                }
                "save" => {
                    let saved_file = if can_overwrite {
                        self.imp().save_overwrite_inner(false).await.ok()
                    } else {
                        self.imp().save_copy_inner(false).await
                    };
                    if let Some(file) = saved_file {
                        *self.imp().saved_file.borrow_mut() = Some(file);
                        glib::Propagation::Proceed
                    } else {
                        glib::Propagation::Stop
                    }
                }
                res => {
                    tracing::error!("Invalid dialog result: {res}");
                    glib::Propagation::Stop
                }
            }
        } else {
            glib::Propagation::Proceed
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::widgets::draw::CalloutState;

    #[test]
    fn convert_bgra_inplace_and_lut_exactness() {
        // Verify LUT matches exact division across all 1..255 alphas and 0..=a channels.
        for a in 1u32..255 {
            let rec = UNPREMUL_LUT[a as usize];
            for c in 0..=a {
                let exact = ((c * 255 + a / 2) / a).min(255) as u8;
                let approx = (((c * rec + (1 << 15)) >> 16).min(255)) as u8;
                assert_eq!(approx, exact, "LUT mismatch for c={c}, a={a}");
            }
        }

        // In-place RGBA conversion (stride == width * 4)
        let input = vec![
            10, 20, 40, 255, // opaque BGRA -> RGBA [40, 20, 10, 255]
            0, 0, 0, 0, // transparent
            64, 32, 128, 128, // semi-transparent BGRA
        ];
        let ConvertedPixels::Rgba(rgba) = convert_cairo_bgra_pixels(input.clone(), 3, 1, 12, false)
        else {
            panic!("expected Rgba");
        };
        assert_eq!(&rgba[0..4], &[40, 20, 10, 255]);
        assert_eq!(&rgba[4..8], &[0, 0, 0, 0]);
        assert_eq!(&rgba[8..12], &[255, 64, 128, 128]);

        // In-place opaque white RGB conversion (stride == width * 4)
        let ConvertedPixels::Rgb(rgb) = convert_cairo_bgra_pixels(input, 3, 1, 12, true) else {
            panic!("expected Rgb");
        };
        assert_eq!(&rgb[0..3], &[40, 20, 10]);
        assert_eq!(&rgb[3..6], &[255, 255, 255]);
        assert_eq!(&rgb[6..9], &[255, 159, 191]);
    }

    #[test]
    fn edit_css_has_no_forbidden_properties() {
        let css = include_str!("../../data/resources/edit.css");
        assert!(!css.contains("max-width"), "edit.css must not use max-width");
        assert!(!css.contains("max-height"), "edit.css must not use max-height");
    }

    /// Runs live GTK4 CSS parsing and `LpEditWindow` widget/panel tests on the
    /// single GTK main test thread (required because GTK4 aborts if initialized
    /// on multiple worker threads under `cargo test`).
    pub(crate) fn run_live_edit_window_tests() {
        let css = include_str!("../../data/resources/edit.css");
        let errors: std::rc::Rc<RefCell<Vec<String>>> = std::rc::Rc::new(RefCell::new(Vec::new()));
        let errors_c = errors.clone();
        let provider = gtk::CssProvider::new();
        provider.connect_parsing_error(move |_, section, error| {
            errors_c
                .borrow_mut()
                .push(format!("{:?}: {error}", section.start_location()));
        });
        provider.load_from_string(css);
        assert!(errors.borrow().is_empty(), "CSS errors: {:?}", *errors.borrow());

        let registered_display = gdk::Display::default();
        if let Some(ref display) = registered_display {
            gtk::style_context_add_provider_for_display(
                display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
            );
        }

        crate::widgets::LpWindow::ensure_type();
        let image = LpImage::new_still();
        let edit_win = LpEditWindow::new(image);
        let gtk_win = gtk::Window::new();
        gtk_win.set_default_size(1100, 720);
        gtk_win.set_child(Some(&edit_win));
        gtk_win.present();

        let imp = edit_win.imp();

        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 120, 80).unwrap();
        {
            let cr = cairo::Context::new(&surf).unwrap();
            cr.set_source_rgba(0.25, 0.55, 0.85, 1.0);
            let _ = cr.paint();
            cr.set_source_rgba(0.9, 0.35, 0.2, 1.0);
            cr.rectangle(10.0, 10.0, 60.0, 40.0);
            let _ = cr.fill();
        }
        assert!(imp.draw_canvas.load_surface(surf));
        imp.loaded_dimensions.set(imp.draw_canvas.canvas_dimensions());
        imp.update_draw_buttons();

        let pump = || {
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
        };
        pump();

        assert!(imp.tool_move.is_active());
        assert!(!imp.studio_split_view.shows_sidebar());
        assert!(!imp.studio_sidebar_toggle.is_active());
        assert!(!imp.move_auto_select_btn.is_active());
        assert_eq!(
            imp.studio_stack.visible_child_name().as_deref(),
            Some("layers")
        );

        let topbar = imp
            .context_bar_stack
            .ancestor(gtk::ScrolledWindow::static_type())
            .expect("topbar ScrolledWindow ancestor should exist");
        let baseline_topbar_h = topbar.height();
        assert!(baseline_topbar_h >= 40, "unexpected topbar height {baseline_topbar_h}");

        // Check all 19 tool toggles directly via widget buttons and ensure zero topbar height jump
        for tool_btn in [
            &*imp.tool_move,
            &*imp.tool_select,
            &*imp.tool_hand,
            &*imp.tool_pencil,
            &*imp.tool_brush,
            &*imp.tool_eraser,
            &*imp.tool_highlight,
            &*imp.tool_clone,
            &*imp.tool_line,
            &*imp.tool_arrow,
            &*imp.tool_rectangle,
            &*imp.tool_round_rect,
            &*imp.tool_ellipse,
            &*imp.tool_text,
            &*imp.tool_callout,
            &*imp.tool_bucket,
            &*imp.tool_redact,
            &*imp.tool_picker,
            &*imp.tool_crop,
        ] {
            tool_btn.set_active(true);
            pump();
            assert_eq!(
                topbar.height(),
                baseline_topbar_h,
                "topbar height jumped on tool {:?}",
                imp.draw_canvas.tool()
            );
        }

        // Photoshop Move options + 6 Align buttons with smaller layer
        let overlay_surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 40, 30).unwrap();
        assert!(imp.draw_canvas.paste_surface_as_layer(
            overlay_surf,
            Some("Move Target".into()),
            10,
            10,
        ));
        pump();
        imp.tool_move.set_active(true);
        pump();
        imp.move_auto_select_btn.set_active(false);
        pump();
        imp.move_auto_select_btn.set_active(true);
        pump();
        imp.move_transform_btn.set_active(false);
        pump();
        imp.move_transform_btn.set_active(true);
        pump();
        for align_btn in [
            &*imp.align_left_btn,
            &*imp.align_hcenter_btn,
            &*imp.align_right_btn,
            &*imp.align_top_btn,
            &*imp.align_vcenter_btn,
            &*imp.align_bottom_btn,
        ] {
            align_btn.emit_clicked();
            pump();
        }
        assert_eq!(
            imp.draw_canvas.active_layer_bounds(),
            Some((120 - 40, 80 - 30, 40, 30))
        );
        assert!(imp.draw_canvas.remove_active_layer());
        pump();

        // Hand zoom presets
        imp.tool_hand.set_active(true);
        pump();
        imp.hand_200_btn.emit_clicked();
        pump();
        imp.hand_100_btn.emit_clicked();
        pump();
        imp.hand_fit_btn.emit_clicked();
        pump();

        // Marquee Select All / Deselect
        imp.tool_select.set_active(true);
        pump();
        imp.select_all_btn.emit_clicked();
        pump();
        assert!(imp.draw_canvas.has_selection());
        imp.select_none_btn.emit_clicked();
        pump();
        assert!(!imp.draw_canvas.has_selection());

        imp.tool_brush.set_active(true);
        pump();

        // ---------------------------------------------------------------------
        // 1. Live Layers Panel Stress Test (rows, vis/lock, blend, opacity, ops)
        // ---------------------------------------------------------------------
        imp.studio_sidebar_toggle.set_active(true);
        pump();
        imp.studio_layers_btn.set_active(true);
        assert!(imp.studio_split_view.shows_sidebar());
        assert_eq!(
            imp.studio_stack.visible_child_name().as_deref(),
            Some("layers")
        );
        pump();

        let (
            layers_list,
            layers_blend_dd,
            layers_opacity,
            layers_add,
            layers_dup,
            layers_del,
            layers_up,
            layers_down,
            layers_merge,
            layers_flatten,
        ) = {
            let panels_ref = imp.studio_panels.borrow();
            let lp = panels_ref.as_ref().unwrap().layers_panel();
            (
                lp.list_box().clone(),
                lp.blend_dropdown().clone(),
                lp.opacity_scale().clone(),
                lp.add_btn().clone(),
                lp.dup_btn().clone(),
                lp.delete_btn().clone(),
                lp.up_btn().clone(),
                lp.down_btn().clone(),
                lp.merge_btn().clone(),
                lp.flatten_btn().clone(),
            )
        };

        layers_add.emit_clicked();
        pump();
        layers_add.emit_clicked();
        pump();
        layers_dup.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.layer_count(), 4);

        // Click/select every single row in layers_list (verifies Crash #1 fix)
        for row_idx in 0..4 {
            let row = layers_list
                .row_at_index(row_idx)
                .expect("layer row should exist");
            layers_list.select_row(Some(&row));
            row.activate();
            pump();
            assert_eq!(imp.draw_canvas.active_layer_index(), Some(3 - row_idx as usize));
        }

        // Toggle visibility and lock buttons inside row 0
        let find_row_toggles = |row: &gtk::ListBoxRow| -> (gtk::ToggleButton, gtk::ToggleButton) {
            let hbox = row.child().unwrap().downcast::<gtk::Box>().unwrap();
            let mut toggles = Vec::new();
            let mut child = hbox.first_child();
            while let Some(w) = child {
                if let Ok(tb) = w.clone().downcast::<gtk::ToggleButton>() {
                    toggles.push(tb);
                }
                child = w.next_sibling();
            }
            assert_eq!(toggles.len(), 2);
            (toggles[0].clone(), toggles[1].clone())
        };

        let first_row = layers_list.row_at_index(0).unwrap();
        layers_list.select_row(Some(&first_row));
        pump();
        let first_row = layers_list.row_at_index(0).unwrap();
        let (vis_btn, lock_btn) = find_row_toggles(&first_row);
        vis_btn.emit_clicked();
        pump();
        vis_btn.emit_clicked();
        pump();

        // Lock active layer & exercise commit_active_text fail branch (verifies Crash #2 fix)
        lock_btn.set_active(true);
        pump();
        imp.draw_canvas.begin_text_at(16.0, 16.0);
        imp.draw_canvas.set_active_text_content("Locked fail branch");
        assert!(!imp.draw_canvas.commit_active_text());
        pump();

        let first_row = layers_list.row_at_index(0).unwrap();
        let (_, lock_btn2) = find_row_toggles(&first_row);
        lock_btn2.set_active(false);
        pump();
        imp.draw_canvas.begin_text_at(16.0, 16.0);
        imp.draw_canvas.set_active_text_content("Unlocked ok");
        assert!(imp.draw_canvas.commit_active_text());
        pump();

        // Blend modes + debounced opacity slider
        for blend_idx in 0..6u32 {
            layers_blend_dd.set_selected(blend_idx);
            pump();
        }
        layers_opacity.set_value(55.0);
        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            pump();
        }

        layers_down.emit_clicked();
        pump();
        layers_up.emit_clicked();
        pump();
        layers_merge.emit_clicked();
        pump();
        layers_del.emit_clicked();
        pump();
        layers_flatten.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.layer_count(), 1);

        // ---------------------------------------------------------------------
        // 2. Live Layout Studio Stress Test (Resize, Frame, All 9 Collage templates)
        // ---------------------------------------------------------------------
        imp.studio_layout_btn.set_active(true);
        assert_eq!(
            imp.studio_stack.visible_child_name().as_deref(),
            Some("layout")
        );
        pump();

        let (
            tab_resize,
            tab_frame,
            tab_collage,
            resize_pct_buttons,
            resize_lock_btn,
            resize_apply_btn,
            frame_anchor_buttons,
            frame_aspect_dd,
            frame_pad_scale,
            frame_radius_scale,
            frame_shadow_scale,
            frame_backdrop_dd,
            frame_solid_color,
            frame_apply_btn,
            collage_tmpl_buttons,
            collage_w_spin,
            collage_h_spin,
            collage_gap_scale,
            collage_margin_scale,
            collage_radius_scale,
            collage_fit_dd,
            collage_backdrop_dd,
            collage_slots_box,
            collage_preview_da,
            collage_apply_btn,
        ) = {
            let panels_ref = imp.studio_panels.borrow();
            let lo = panels_ref.as_ref().unwrap().layout_panel();
            (
                lo.tab_resize().clone(),
                lo.tab_frame().clone(),
                lo.tab_collage().clone(),
                lo.resize_pct_buttons().to_vec(),
                lo.resize_lock_btn().clone(),
                lo.resize_apply_btn().clone(),
                lo.frame_anchor_buttons().to_vec(),
                lo.frame_aspect_dd().clone(),
                lo.frame_pad_scale().clone(),
                lo.frame_radius_scale().clone(),
                lo.frame_shadow_scale().clone(),
                lo.frame_backdrop_dd().clone(),
                lo.frame_solid_color().clone(),
                lo.frame_apply_btn().clone(),
                lo.collage_tmpl_buttons().to_vec(),
                lo.collage_w_spin().clone(),
                lo.collage_h_spin().clone(),
                lo.collage_gap_scale().clone(),
                lo.collage_margin_scale().clone(),
                lo.collage_radius_scale().clone(),
                lo.collage_fit_dd().clone(),
                lo.collage_backdrop_dd().clone(),
                lo.collage_slots_box().clone(),
                lo.collage_preview_da().clone(),
                lo.collage_apply_btn().clone(),
            )
        };

        // Resize controls
        tab_resize.set_active(true);
        pump();
        for pct_btn in &resize_pct_buttons {
            pct_btn.emit_clicked();
            pump();
        }
        resize_lock_btn.emit_clicked();
        pump();
        resize_lock_btn.emit_clicked();
        pump();
        resize_pct_buttons[0].emit_clicked(); // 50% -> 60x40
        pump();
        resize_apply_btn.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.canvas_dimensions(), Some((60, 40)));
        imp.draw_undo.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.canvas_dimensions(), Some((120, 80)));

        // Frame controls: all 9 anchors, all aspects, all backdrops
        tab_frame.set_active(true);
        pump();
        for anchor_btn in &frame_anchor_buttons {
            anchor_btn.set_active(true);
            pump();
            assert_eq!(anchor_btn.label().as_deref(), Some("●"));
        }
        for aspect_idx in 0..6u32 {
            frame_aspect_dd.set_selected(aspect_idx);
            pump();
        }
        for bd_idx in 0..5u32 {
            frame_backdrop_dd.set_selected(bd_idx);
            pump();
        }
        frame_backdrop_dd.set_selected(3);
        pump();
        assert!(frame_solid_color.is_visible());
        frame_backdrop_dd.set_selected(4); // BlurredPhoto
        pump();
        frame_pad_scale.set_value(20.0);
        frame_radius_scale.set_value(12.0);
        frame_shadow_scale.set_value(8.0);
        pump();
        frame_apply_btn.emit_clicked();
        pump();
        imp.draw_undo.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.canvas_dimensions(), Some((120, 80)));

        // Collage controls: toggle ALL 9 templates forward & backward
        tab_collage.set_active(true);
        pump();
        collage_w_spin.set_value(256.0);
        collage_h_spin.set_value(256.0);
        pump();
        for (_, tmpl_btn) in &collage_tmpl_buttons {
            tmpl_btn.set_active(true);
            collage_preview_da.queue_draw();
            pump();
        }
        for (_, tmpl_btn) in collage_tmpl_buttons.iter().rev() {
            tmpl_btn.set_active(true);
            collage_preview_da.queue_draw();
            pump();
        }
        // Grid2x2 (index 3) + populate slots via buttons
        collage_tmpl_buttons[3].1.set_active(true);
        pump();
        let slot_buttons_at = |slot_idx: usize| -> Vec<gtk::Button> {
            let mut row = collage_slots_box.first_child();
            for _ in 0..slot_idx {
                row = row.and_then(|w| w.next_sibling());
            }
            let hbox = row.unwrap().downcast::<gtk::Box>().unwrap();
            let mut btns = Vec::new();
            let mut c = hbox.first_child();
            while let Some(w) = c {
                if let Ok(b) = w.clone().downcast::<gtk::Button>() {
                    btns.push(b);
                }
                c = w.next_sibling();
            }
            btns
        };
        let s0_btns = slot_buttons_at(0);
        let s1_btns = slot_buttons_at(1);
        s0_btns[0].emit_clicked(); // Canvas -> slot 0
        pump();
        s1_btns[0].emit_clicked(); // Canvas -> slot 1
        pump();
        s0_btns[3].emit_clicked(); // Swap 0<->1
        pump();
        s0_btns[4].emit_clicked(); // Clear 0
        pump();
        s0_btns[0].emit_clicked(); // Canvas -> slot 0 again
        pump();

        for fit_idx in 0..2u32 {
            collage_fit_dd.set_selected(fit_idx);
            pump();
        }
        for bd_idx in 0..5u32 {
            collage_backdrop_dd.set_selected(bd_idx);
            pump();
        }
        collage_gap_scale.set_value(12.0);
        collage_margin_scale.set_value(16.0);
        collage_radius_scale.set_value(10.0);
        pump();
        collage_apply_btn.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.canvas_dimensions(), Some((256, 256)));
        imp.draw_undo.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.canvas_dimensions(), Some((120, 80)));

        // ---------------------------------------------------------------------
        // 3. Live Adjustments Panel Stress Test
        // ---------------------------------------------------------------------
        imp.studio_adjust_btn.set_active(true);
        assert_eq!(
            imp.studio_stack.visible_child_name().as_deref(),
            Some("adjust")
        );
        pump();

        let (adj_presets, adj_sliders, adj_auto, adj_reset, adj_apply) = {
            let panels_ref = imp.studio_panels.borrow();
            let ap = panels_ref.as_ref().unwrap().adjust_panel();
            (
                ap.preset_buttons().to_vec(),
                ap.sliders().to_vec(),
                ap.auto_btn().clone(),
                ap.reset_btn().clone(),
                ap.apply_btn().clone(),
            )
        };

        for (_, p_btn) in &adj_presets {
            p_btn.set_active(true);
            pump();
        }
        for (sc, _) in &adj_sliders {
            sc.set_value(0.15);
            pump();
        }
        adj_auto.emit_clicked();
        pump();
        adj_reset.emit_clicked();
        pump();
        adj_presets[2].1.set_active(true);
        pump();
        adj_apply.emit_clicked();
        pump();
        imp.draw_undo.emit_clicked();
        pump();
        imp.draw_redo.emit_clicked();
        pump();

        // ---------------------------------------------------------------------
        // 3b. Locked layer disables the colour controls but keeps Reset usable
        // ---------------------------------------------------------------------
        {
            let active_idx = imp.draw_canvas.active_layer_index().expect("active layer");
            // Start from a clean slate so arming the preview below is unambiguous.
            adj_reset.emit_clicked();
            pump();
            // Arm a preview first: the lock transition must not consume it.
            adj_sliders[0].0.set_value(0.4);
            pump();
            assert!(
                imp.draw_canvas.has_pending_live_adjustments(),
                "preview should be armed before locking"
            );
            let pending_before = imp.draw_canvas.has_pending_live_adjustments();

            assert!(imp.draw_canvas.set_layer_locked(active_idx, true));
            pump();

            let (hint_visible, sliders_live, auto_live, apply_live, reset_live) = {
                let panels_ref = imp.studio_panels.borrow();
                let ap = panels_ref.as_ref().unwrap().adjust_panel();
                (
                    ap.locked_hint().is_visible(),
                    ap.sliders().iter().all(|(sc, _)| sc.is_sensitive()),
                    ap.auto_btn().is_sensitive(),
                    ap.apply_btn().is_sensitive(),
                    ap.reset_btn().is_sensitive(),
                )
            };
            assert!(hint_visible, "locked hint must be shown");
            assert!(!sliders_live, "sliders must be insensitive while locked");
            assert!(!auto_live, "Auto must be insensitive while locked");
            assert!(!apply_live, "Apply must be insensitive while locked");
            assert!(
                reset_live,
                "Reset must stay usable: it discards the pending preview"
            );
            assert_eq!(
                imp.draw_canvas.has_pending_live_adjustments(),
                pending_before,
                "locking the layer must not consume the armed preview"
            );

            // An idle undo/redo refresh recomputes Apply from the adjustment
            // alone; it must not resurrect the button on a locked layer.
            {
                let panels_ref = imp.studio_panels.borrow();
                if let Some(panels) = panels_ref.as_ref() {
                    panels.sync_adjustments_from_canvas(&imp.draw_canvas);
                }
            }
            pump();
            {
                let panels_ref = imp.studio_panels.borrow();
                let ap = panels_ref.as_ref().unwrap().adjust_panel();
                assert!(
                    !ap.apply_btn().is_sensitive(),
                    "Apply must stay disabled after a panel resync while locked"
                );
            }

            // Reset discards the preview without touching the layer.
            adj_reset.emit_clicked();
            pump();
            assert!(!imp.draw_canvas.has_pending_live_adjustments());

            assert!(imp.draw_canvas.set_layer_locked(active_idx, false));
            pump();
            let (hint_hidden, sliders_live, auto_live) = {
                let panels_ref = imp.studio_panels.borrow();
                let ap = panels_ref.as_ref().unwrap().adjust_panel();
                (
                    !ap.locked_hint().is_visible(),
                    ap.sliders().iter().all(|(sc, _)| sc.is_sensitive()),
                    ap.auto_btn().is_sensitive(),
                )
            };
            assert!(hint_hidden, "hint must hide once the layer is unlocked");
            assert!(sliders_live, "sliders must come back on unlock");
            assert!(auto_live, "Auto must come back on unlock");
        }

        imp.studio_sidebar_toggle.set_active(false);
        assert!(!imp.studio_split_view.shows_sidebar());
        pump();

        // ---------------------------------------------------------------------
        // 4. Compare (with mismatched dimensions), Guides, Popovers, Export, Dispose
        // ---------------------------------------------------------------------
        assert!(imp.draw_canvas.resize_image(90, 60).is_ok());
        pump();
        for cmp_btn in [
            &*imp.compare_vsplit_btn,
            &*imp.compare_hsplit_btn,
            &*imp.compare_hold_btn,
            &*imp.compare_none_btn,
        ] {
            cmp_btn.set_active(true);
            pump();
        }
        for guide_btn in [
            &*imp.guide_thirds_btn,
            &*imp.guide_golden_btn,
            &*imp.guide_grid_btn,
            &*imp.guide_cross_btn,
            &*imp.guide_none_btn,
        ] {
            guide_btn.set_active(true);
            pump();
        }

        for menu_btn in [
            &*imp.draw_filters,
            &*imp.palette_menu_btn,
            &*imp.compare_menu_btn,
            &*imp.guides_menu_btn,
            &*imp.save,
        ] {
            menu_btn.popup();
            pump();
            menu_btn.popdown();
            pump();
        }

        imp.export_jpeg_quality_scale.set_value(82.0);
        imp.export_png_compression_scale.set_value(4.0);
        pump();

        // Check DPI swap helper on 90°/270° rotation
        assert!(!imp.is_canvas_rotated_90_270(90, 60));
        imp.record_quarter_turn(true);
        assert!(imp.is_canvas_rotated_90_270(60, 90));
        imp.record_quarter_turn(true);
        assert!(!imp.is_canvas_rotated_90_270(90, 60));

        // ---------------------------------------------------------------------
        // 5. Wave 1B: Shortcuts XML, Z-order/Duplicate UI, Object UX, Save guard
        // ---------------------------------------------------------------------
        let shortcuts_builder = gtk::Builder::from_string(include_str!(
            "../../data/resources/shortcuts-dialog.ui"
        ));
        assert!(
            shortcuts_builder
                .object::<adw::ShortcutsDialog>("shortcuts_dialog")
                .is_some(),
            "shortcuts-dialog.ui must instantiate AdwShortcutsDialog without warnings"
        );

        imp.tool_select.set_active(true);
        pump();
        assert!(!imp.draw_canvas.has_active_object());
        for btn in [
            &*imp.object_front_btn,
            &*imp.object_raise_btn,
            &*imp.object_lower_btn,
            &*imp.object_back_btn,
            &*imp.object_duplicate_btn,
            &*imp.draw_cut,
        ] {
            assert!(!btn.is_sensitive());
        }

        // Add a Brush stroke and a Callout object, then verify Select UI + Duplicate + Z-order.
        imp.tool_brush.set_active(true);
        pump();
        imp.draw_canvas.set_color(gdk::RGBA::new(0.2, 0.7, 0.3, 0.8));
        imp.draw_canvas.test_drag_image(8.0, 8.0, 26.0, 22.0);
        pump();

        let callout = CalloutState::new(
            (30.0, 12.0, 76.0, 44.0),
            (40.0, 54.0),
            gdk::RGBA::new(1.0, 1.0, 0.9, 1.0),
            gdk::RGBA::new(0.1, 0.1, 0.1, 1.0),
            2.0,
        );
        imp.draw_canvas.set_active_callout(Some(callout));
        assert!(imp.draw_canvas.commit_active_callout());
        pump();
        assert_eq!(imp.draw_canvas.test_active_layer_object_count(), 2);

        // Select Brush stroke and live-restyle it.
        imp.tool_select.set_active(true);
        pump();
        assert!(imp.draw_canvas.test_select_object_at(16.0, 14.0));
        pump();
        assert_eq!(imp.draw_canvas.test_active_object_index(), Some(0));
        for btn in [
            &*imp.object_front_btn,
            &*imp.object_raise_btn,
            &*imp.object_lower_btn,
            &*imp.object_back_btn,
            &*imp.object_duplicate_btn,
            &*imp.draw_cut,
        ] {
            assert!(
                btn.is_sensitive(),
                "selection-changed must enable Select object toolbar controls"
            );
        }
        imp.draw_canvas
            .set_color(gdk::RGBA::new(0.9, 0.2, 0.1, 0.6));
        imp.draw_canvas.set_line_width(6.0);
        imp.draw_canvas.set_brush_softness(0.25);
        pump();

        // Duplicate + Z-order buttons + Nudge.
        imp.object_duplicate_btn.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.test_active_layer_object_count(), 3);
        assert_eq!(imp.draw_canvas.test_active_object_index(), Some(1));
        imp.object_front_btn.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.test_active_object_index(), Some(2));
        imp.object_lower_btn.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.test_active_object_index(), Some(1));
        imp.object_raise_btn.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.test_active_object_index(), Some(2));
        imp.object_back_btn.emit_clicked();
        pump();
        assert_eq!(imp.draw_canvas.test_active_object_index(), Some(0));

        let pre_nudge = imp.draw_canvas.test_active_object_bounds().unwrap();
        assert!(imp.draw_canvas.nudge_active_object(4.0, -2.0));
        let post_nudge = imp.draw_canvas.test_active_object_bounds().unwrap();
        assert!((post_nudge.0 - (pre_nudge.0 + 4.0)).abs() < 0.01);
        assert!((post_nudge.1 - (pre_nudge.1 - 2.0)).abs() < 0.01);

        // Callout double-click re-edit: cancel restores hidden_object, commit replaces slot.
        let count_before_reedit = imp.draw_canvas.test_active_layer_object_count();
        assert!(imp.draw_canvas.test_double_click_at(50.0, 26.0));
        assert!(imp.draw_canvas.has_active_callout());
        assert!(imp.draw_canvas.test_hidden_object_index().is_some());
        imp.draw_canvas.cancel_active_callout();
        assert!(!imp.draw_canvas.has_active_callout());
        assert_eq!(imp.draw_canvas.test_hidden_object_index(), None);

        assert!(imp.draw_canvas.test_double_click_at(50.0, 26.0));
        imp.draw_canvas.set_active_callout_caption("Edited");
        assert!(imp.draw_canvas.commit_active_callout());
        assert_eq!(
            imp.draw_canvas.test_active_layer_object_count(),
            count_before_reedit,
            "callout re-edit commit must replace in place"
        );
        // Live restyle the Callout too.
        imp.draw_canvas.set_color(gdk::RGBA::new(0.1, 0.3, 0.8, 1.0));
        imp.draw_canvas.set_fill_color(gdk::RGBA::new(0.95, 0.9, 0.7, 1.0));
        imp.draw_canvas.set_line_width(4.0);

        // Object Copy -> Paste keeps objects re-editable (plus clipboard provider check).
        assert!(imp.draw_canvas.has_active_object());
        imp.copy_to_clipboard();
        pump();
        let before_paste_objs = imp.draw_canvas.test_active_layer_object_count();
        if imp.own_object_clipboard_provider.borrow().as_ref()
            == edit_win.clipboard().content().as_ref()
        {
            imp.paste_from_clipboard();
            pump();
            assert_eq!(
                imp.draw_canvas.test_active_layer_object_count(),
                before_paste_objs + 1
            );
        } else {
            assert!(imp.draw_canvas.paste_copied_object());
            assert_eq!(
                imp.draw_canvas.test_active_layer_object_count(),
                before_paste_objs + 1
            );
        }

        // Save guard: pending callout on a locked layer must refuse save and keep draft intact.
        let lock_idx = imp.draw_canvas.active_layer_index().unwrap();
        let draft = CalloutState::default();
        imp.draw_canvas.set_active_callout(Some(draft));
        assert!(imp.draw_canvas.set_layer_locked(lock_idx, true));
        assert!(imp.draw_canvas.has_active_callout());
        let save_res: std::rc::Rc<std::cell::Cell<Option<bool>>> =
            std::rc::Rc::new(std::cell::Cell::new(None));
        let save_res_c = save_res.clone();
        glib::spawn_future_local(glib::clone!(
            #[weak]
            edit_win,
            async move {
                let f = gio::File::for_path("/nonexistent-dir/should-not-write.png");
                let ok = edit_win
                    .imp()
                    .save_draw(&f, gio::Cancellable::new())
                    .await;
                save_res_c.set(Some(ok));
            }
        ));
        while save_res.get().is_none() {
            pump();
        }
        assert_eq!(save_res.get(), Some(false));
        assert!(
            imp.draw_canvas.has_active_callout(),
            "refused save must keep pending callout intact"
        );
        imp.draw_canvas.cancel_active_callout();
        assert!(imp.draw_canvas.set_layer_locked(lock_idx, false));

        gtk_win.close();
        gtk_win.destroy();
        pump();
        if let Some(ref display) = registered_display {
            gtk::style_context_remove_provider_for_display(display, &provider);
        }
    }
}
