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

//! Studio side panels for `LpEditWindow`:
//! - Adjustments + 64-bin Histogram + 9 Filter Presets + Auto Enhance
//! - Multi-layer stack management (reorder, blend modes, opacity, lock, visibility, paste, merge)
//! - Layout Studio (Lanczos-3 Resize, Canvas Frame / Social Card, 9-template Photo Collage Builder)

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;

use crate::deps::*;
use crate::util::root::ParentWindow;
use crate::widgets::{
    Adjustments, Anchor9, BlendMode, CanvasLayoutConfig, CellFitMode, CollageConfig, CropAspect,
    FilterPreset, FrameBackdrop, Histogram, LayoutTemplate, LpDrawCanvas,
};

const BLEND_MODES: [BlendMode; 6] = [
    BlendMode::Normal,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Darken,
    BlendMode::Lighten,
];

struct SliderSpec {
    label: &'static str,
    min: f64,
    max: f64,
    step: f64,
    is_ev: bool,
    signed_pct: bool,
    get: fn(&Adjustments) -> f64,
    set: fn(&mut Adjustments, f64),
}

const SLIDER_SPECS: [SliderSpec; 13] = [
    SliderSpec {
        label: "Exposure",
        min: -2.0,
        max: 2.0,
        step: 0.05,
        is_ev: true,
        signed_pct: false,
        get: |a| a.exposure,
        set: |a, v| a.exposure = v,
    },
    SliderSpec {
        label: "Brightness",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.brightness,
        set: |a, v| a.brightness = v,
    },
    SliderSpec {
        label: "Contrast",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.contrast,
        set: |a, v| a.contrast = v,
    },
    SliderSpec {
        label: "Saturation",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.saturation,
        set: |a, v| a.saturation = v,
    },
    SliderSpec {
        label: "Vibrance",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.vibrance,
        set: |a, v| a.vibrance = v,
    },
    SliderSpec {
        label: "Temperature",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.temperature,
        set: |a, v| a.temperature = v,
    },
    SliderSpec {
        label: "Tint",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.tint,
        set: |a, v| a.tint = v,
    },
    SliderSpec {
        label: "Highlights",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.highlights,
        set: |a, v| a.highlights = v,
    },
    SliderSpec {
        label: "Shadows",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.shadows,
        set: |a, v| a.shadows = v,
    },
    SliderSpec {
        label: "Sharpness",
        min: 0.0,
        max: 2.0,
        step: 0.02,
        is_ev: false,
        signed_pct: false,
        get: |a| a.sharpness,
        set: |a, v| a.sharpness = v,
    },
    SliderSpec {
        label: "Vignette",
        min: -1.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: true,
        get: |a| a.vignette,
        set: |a, v| a.vignette = v,
    },
    SliderSpec {
        label: "Grain",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: false,
        get: |a| a.grain,
        set: |a, v| a.grain = v,
    },
    SliderSpec {
        label: "Sepia",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        is_ev: false,
        signed_pct: false,
        get: |a| a.sepia,
        set: |a, v| a.sepia = v,
    },
];

fn format_slider_value(spec: &SliderSpec, value: f64) -> String {
    if spec.is_ev {
        format!("{value:+.2} EV")
    } else if spec.signed_pct {
        format!("{:+.0}%", value * 100.0)
    } else {
        format!("{:.0}%", value * 100.0)
    }
}

fn texture_to_surface(texture: &gdk::Texture) -> Option<cairo::ImageSurface> {
    let w = texture.width();
    let h = texture.height();
    if w < 1 || h < 1 || w > 32_767 || h > 32_767 {
        return None;
    }
    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(gdk::MemoryFormat::B8g8r8a8Premultiplied);
    let (src_bytes, dl_stride) = downloader.download_bytes();
    let row_bytes = (w as usize).checked_mul(4)?;
    let required = dl_stride.checked_mul(h as usize)?;
    if dl_stride < row_bytes || src_bytes.len() < required {
        return None;
    }

    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    let dst_stride = surf.stride().max(0) as usize;
    if dst_stride < row_bytes {
        return None;
    }
    {
        let mut dst_data = surf.data().ok()?;
        for row in 0..h as usize {
            let from = row * dl_stride;
            let to = row * dst_stride;
            dst_data[to..to + row_bytes].copy_from_slice(&src_bytes[from..from + row_bytes]);
        }
    }
    surf.mark_dirty();
    Some(surf)
}

async fn load_file_as_surface(file: gio::File) -> Result<cairo::ImageSurface, String> {
    let mut loader = glycin::Loader::new(file);
    loader.accepted_memory_formats(glycin::MemoryFormatSelection::B8g8r8a8Premultiplied);
    let mut image = loader.load().await.map_err(|e| e.to_string())?;
    let frame = image.next_frame().await.map_err(|e| e.to_string())?;
    if frame.memory_format() != glycin::MemoryFormat::B8g8r8a8Premultiplied {
        return Err("Unsupported pixel format".to_string());
    }
    let w = frame.width() as i32;
    let h = frame.height() as i32;
    if w < 1 || h < 1 || w > 32_767 || h > 32_767 {
        return Err(format!("Unsupported dimensions {w}x{h}"));
    }
    let src_stride = frame.stride() as usize;
    let src = frame.buf_slice();
    let row_bytes = (w as usize)
        .checked_mul(4)
        .ok_or_else(|| "Row size overflow".to_string())?;
    if src_stride < row_bytes || src.len() < src_stride.saturating_mul(h as usize) {
        return Err("Decoded frame buffer shorter than dimensions".to_string());
    }

    let mut surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).map_err(|e| e.to_string())?;
    let dst_stride = surface.stride().max(0) as usize;
    {
        let mut dst = surface.data().map_err(|e| e.to_string())?;
        for row in 0..h as usize {
            let from = row * src_stride;
            let to = row * dst_stride;
            dst[to..to + row_bytes].copy_from_slice(&src[from..from + row_bytes]);
        }
    }
    surface.mark_dirty();
    Ok(surface)
}

fn clone_cairo_surface(src: &cairo::ImageSurface) -> Option<cairo::ImageSurface> {
    src.flush();
    let w = src.width();
    let h = src.height();
    if w < 1 || h < 1 {
        return None;
    }
    let dst = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    let cr = cairo::Context::new(&dst).ok()?;
    cr.set_operator(cairo::Operator::Source);
    let _ = cr.set_source_surface(src, 0.0, 0.0);
    let _ = cr.paint();
    drop(cr);
    dst.flush();
    Some(dst)
}

fn append_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let radius = r.max(0.0).min(w * 0.5).min(h * 0.5);
    if radius <= 0.1 {
        cr.rectangle(x, y, w, h);
        return;
    }
    let deg = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - radius, y + radius, radius, -90.0 * deg, 0.0);
    cr.arc(x + w - radius, y + h - radius, radius, 0.0, 90.0 * deg);
    cr.arc(x + radius, y + h - radius, radius, 90.0 * deg, 180.0 * deg);
    cr.arc(x + radius, y + radius, radius, 180.0 * deg, 270.0 * deg);
    cr.close_path();
}

fn rgba_to_u8(c: gdk::RGBA) -> [u8; 4] {
    [
        (c.red() * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.green() * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.blue() * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.alpha() * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn make_section_card(title: &str) -> gtk::Box {
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .build();
    card.add_css_class("studio-section-card");

    let heading = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .build();
    heading.add_css_class("heading");
    card.append(&heading);
    card
}

pub(super) struct AdjustmentsPanel {
    root: gtk::ScrolledWindow,
    histogram: Rc<RefCell<Histogram>>,
    hist_da: gtk::DrawingArea,
    /// Pending coalesced histogram refresh, so a slider drag recomputes the
    /// histogram at most once per frame instead of once per value change.
    hist_refresh_source: Rc<RefCell<Option<glib::SourceId>>>,
    sliders: Vec<(gtk::Scale, gtk::Label)>,
    preset_buttons: Vec<(FilterPreset, gtk::ToggleButton)>,
    auto_btn: gtk::Button,
    reset_btn: gtk::Button,
    apply_btn: gtk::Button,
    syncing: Rc<Cell<bool>>,
    /// Hint row shown only while the active layer is locked.
    locked_hint: gtk::Label,
    /// Whether the active layer is currently locked.
    ///
    /// Kept on the panel because `sync_from_canvas` recomputes Apply sensitivity
    /// from the adjustment alone; without this an idle `undo-redo-changed` would
    /// re-enable Apply on a locked layer straight after `set_locked` disabled it.
    locked: Rc<Cell<bool>>,
}

impl Drop for AdjustmentsPanel {
    fn drop(&mut self) {
        if let Some(id) = self.hist_refresh_source.borrow_mut().take() {
            id.remove();
        }
    }
}

impl AdjustmentsPanel {
    fn build(window: &super::LpEditWindow, canvas: &LpDrawCanvas) -> Self {
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(10)
            .margin_bottom(12)
            .margin_start(10)
            .margin_end(10)
            .build();

        // Histogram card
        let hist_card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        hist_card.add_css_class("studio-section-card");

        let hist_header = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let hist_icon = gtk::Image::from_icon_name("loupe-histogram-symbolic");
        let hist_title = gtk::Label::builder()
            .label(gettext("Histogram"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        hist_title.add_css_class("heading");
        hist_header.append(&hist_icon);
        hist_header.append(&hist_title);
        hist_card.append(&hist_header);

        let histogram = Rc::new(RefCell::new(Histogram::default()));
        let hist_da = gtk::DrawingArea::builder()
            .content_height(106)
            .hexpand(true)
            .build();
        hist_da.add_css_class("studio-histogram-box");
        let hist_ref = Rc::clone(&histogram);
        hist_da.set_draw_func(move |_, cr, w, h| {
            cr.set_source_rgba(0.06, 0.06, 0.08, 0.92);
            let _ = cr.paint();
            hist_ref.borrow().draw_cairo(cr, w as f64, h as f64);
        });
        hist_card.append(&hist_da);
        content.append(&hist_card);

        // Presets + Auto Enhance card
        let presets_card = make_section_card(&gettext("Presets"));
        let flow = gtk::FlowBox::builder()
            .max_children_per_line(3)
            .min_children_per_line(3)
            .homogeneous(true)
            .selection_mode(gtk::SelectionMode::None)
            .row_spacing(5)
            .column_spacing(5)
            .build();

        let syncing = Rc::new(Cell::new(false));
        let locked = Rc::new(Cell::new(false));
        let mut preset_buttons = Vec::with_capacity(FilterPreset::ALL.len());
        let mut first_btn: Option<gtk::ToggleButton> = None;

        for preset in FilterPreset::ALL {
            let lbl = gtk::Label::builder()
                .label(preset.label())
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let btn = gtk::ToggleButton::builder()
                .child(&lbl)
                .active(preset == FilterPreset::Original)
                .tooltip_text(preset.label())
                .build();
            btn.add_css_class("studio-preset-btn");
            if let Some(ref group_head) = first_btn {
                btn.set_group(Some(group_head));
            } else {
                first_btn = Some(btn.clone());
            }
            flow.insert(&btn, -1);
            preset_buttons.push((preset, btn));
        }
        presets_card.append(&flow);

        let action_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .homogeneous(true)
            .build();
        let auto_btn = gtk::Button::builder()
            .label(gettext("Auto"))
            .tooltip_text(gettext("Auto Enhance (1%–99% tone balance)"))
            .build();
        let reset_btn = gtk::Button::builder()
            .label(gettext("Reset"))
            .sensitive(false)
            .build();
        let apply_btn = gtk::Button::builder()
            .label(gettext("Apply"))
            .sensitive(false)
            .build();
        apply_btn.add_css_class("suggested-action");
        action_row.append(&auto_btn);
        action_row.append(&reset_btn);
        action_row.append(&apply_btn);
        presets_card.append(&action_row);

        // Shown only while the active layer is locked: the color controls are
        // insensitive then, so the reason has to be visible rather than inferred
        // from a dead button. `set_locked` owns the visibility on transitions.
        let locked_hint = gtk::Label::builder()
            .label(gettext("Layer is locked"))
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .build();
        locked_hint.add_css_class("caption");
        locked_hint.add_css_class("dimmed");
        presets_card.append(&locked_hint);

        content.append(&presets_card);

        // 13 Tone & Color Sliders
        let sliders_card = make_section_card(&gettext("Tone & Color"));
        let mut sliders = Vec::with_capacity(SLIDER_SPECS.len());

        for spec in &SLIDER_SPECS {
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .build();

            let top = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .build();
            let name_lbl = gtk::Label::builder()
                .label(gettext(spec.label))
                .xalign(0.0)
                .hexpand(true)
                .build();
            name_lbl.add_css_class("caption");
            let val_lbl = gtk::Label::builder()
                .label(format_slider_value(spec, 0.0))
                .xalign(1.0)
                .width_chars(7)
                .build();
            val_lbl.add_css_class("caption");
            val_lbl.add_css_class("numeric");
            val_lbl.add_css_class("dimmed");
            top.append(&name_lbl);
            top.append(&val_lbl);

            let adj = gtk::Adjustment::new(0.0, spec.min, spec.max, spec.step, spec.step * 5.0, 0.0);
            let scale = gtk::Scale::builder()
                .orientation(gtk::Orientation::Horizontal)
                .adjustment(&adj)
                .draw_value(false)
                .hexpand(true)
                .build();

            row_box.append(&top);
            row_box.append(&scale);
            sliders_card.append(&row_box);
            sliders.push((scale, val_lbl));
        }
        content.append(&sliders_card);

        let root = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .child(&content)
            .build();

        let panel = Self {
            root,
            histogram,
            hist_da,
            hist_refresh_source: Rc::new(RefCell::new(None)),
            sliders,
            preset_buttons,
            auto_btn,
            reset_btn,
            apply_btn,
            syncing,
            locked_hint,
            locked,
        };

        panel.connect_signals(window, canvas);
        panel
    }

    /// Enable or disable the color controls for a locked active layer.
    ///
    /// `Reset` deliberately stays usable: it is how the user discards a pending
    /// preview, and the save-failure dialog tells them to press it.
    ///
    /// This must not touch the pending preview — it only flips sensitivity and
    /// visibility — so arming a preview and then locking the layer leaves
    /// `has_pending_live_adjustments()` unchanged.
    pub(super) fn set_locked(&self, canvas: &LpDrawCanvas, locked: bool) {
        self.locked.set(locked);
        for (scale, _) in &self.sliders {
            scale.set_sensitive(!locked);
        }
        self.auto_btn.set_sensitive(!locked);
        // Apply mirrors the sliders: only meaningful with a non-identity adjustment.
        // Deriving it from the canvas keeps a freshly-opened panel unchanged
        // (Apply starts insensitive) instead of enabling a button that would no-op.
        self.apply_btn
            .set_sensitive(!locked && !canvas.live_adjustments().is_identity());
        self.locked_hint.set_visible(locked);
    }

    fn refresh_histogram(&self, canvas: &LpDrawCanvas) {
        if let Some(id) = self.hist_refresh_source.borrow_mut().take() {
            id.remove();
        }
        let hist = if canvas.has_image() {
            canvas.compute_histogram()
        } else {
            Histogram::default()
        };
        *self.histogram.borrow_mut() = hist;
        self.hist_da.queue_draw();
    }

    /// Coalesce histogram recomputation to one per main-loop turn.
    ///
    /// `compute_histogram` walks the whole preview proxy, so calling it from every
    /// `value-changed` notification during a slider drag burns the frame budget.
    fn schedule_histogram_refresh(
        histogram: &Rc<RefCell<Histogram>>,
        hist_da: &gtk::DrawingArea,
        slot: &Rc<RefCell<Option<glib::SourceId>>>,
        canvas: &LpDrawCanvas,
    ) {
        if slot.borrow().is_some() {
            return;
        }
        let slot_c = Rc::clone(slot);
        let hist_c = Rc::clone(histogram);
        let da_c = hist_da.clone();
        let canvas_c = canvas.clone();
        let source_id = glib::idle_add_local_once(move || {
            *slot_c.borrow_mut() = None;
            if !canvas_c.has_image() {
                return;
            }
            *hist_c.borrow_mut() = canvas_c.compute_histogram();
            da_c.queue_draw();
        });
        *slot.borrow_mut() = Some(source_id);
    }

    fn sync_from_canvas(&self, canvas: &LpDrawCanvas) {
        let adj = canvas.live_adjustments();
        let preset = canvas.filter_preset();
        self.syncing.set(true);
        for (spec, (scale, lbl)) in SLIDER_SPECS.iter().zip(self.sliders.iter()) {
            let val = (spec.get)(&adj);
            scale.set_value(val);
            lbl.set_label(&format_slider_value(spec, val));
        }
        let non_id = !adj.is_identity();
        self.reset_btn.set_sensitive(non_id);
        // Apply must stay dead on a locked layer: this path runs on every
        // undo/redo, which can land while the active layer is locked.
        self.apply_btn.set_sensitive(non_id && !self.locked.get());
        self.locked_hint.set_visible(self.locked.get());
        for (p, btn) in &self.preset_buttons {
            if *p == preset && !btn.is_active() {
                btn.set_active(true);
            }
        }
        self.syncing.set(false);
    }

    fn connect_signals(&self, window: &super::LpEditWindow, canvas: &LpDrawCanvas) {
        let sliders_clone: Vec<(gtk::Scale, gtk::Label)> = self.sliders.clone();
        let reset_btn = self.reset_btn.clone();
        let apply_btn = self.apply_btn.clone();
        let hist_rc = Rc::clone(&self.histogram);
        let hist_da = self.hist_da.clone();
        let syncing = Rc::clone(&self.syncing);
        let preset_btns = self.preset_buttons.clone();
        let hist_slot = Rc::clone(&self.hist_refresh_source);

        for (idx, (scale, lbl)) in self.sliders.iter().enumerate() {
            let spec = &SLIDER_SPECS[idx];
            let lbl = lbl.clone();
            let sliders_c = sliders_clone.clone();
            let reset_c = reset_btn.clone();
            let apply_c = apply_btn.clone();
            let hist_slot_c = Rc::clone(&hist_slot);
            let hist_rc_c = Rc::clone(&hist_rc);
            let hist_da_c = hist_da.clone();
            let syncing_c = Rc::clone(&syncing);
            let preset_btns_c = preset_btns.clone();
            let locked_c = Rc::clone(&self.locked);
            let canvas_c = canvas.clone();

            scale.connect_value_changed(move |sc| {
                let val = sc.value();
                lbl.set_label(&format_slider_value(spec, val));
                if syncing_c.get() {
                    return;
                }
                let mut adj = Adjustments::default();
                for (s, (sl, _)) in SLIDER_SPECS.iter().zip(sliders_c.iter()) {
                    (s.set)(&mut adj, sl.value());
                }
                let non_id = !adj.is_identity();
                reset_c.set_sensitive(non_id);
                apply_c.set_sensitive(non_id && !locked_c.get());

                if !non_id {
                    syncing_c.set(true);
                    if let Some((_, orig_btn)) = preset_btns_c.first() {
                        orig_btn.set_active(true);
                    }
                    syncing_c.set(false);
                }

                canvas_c.set_live_adjustments(adj, true);
                Self::schedule_histogram_refresh(&hist_rc_c, &hist_da_c, &hist_slot_c, &canvas_c);
            });
        }

        for &(preset, ref btn) in &self.preset_buttons {
            let sliders_c = sliders_clone.clone();
            let reset_c = reset_btn.clone();
            let apply_c = apply_btn.clone();
            let hist_c = Rc::clone(&hist_rc);
            let hist_da_c = hist_da.clone();
            let syncing_c = Rc::clone(&syncing);
            let locked_c = Rc::clone(&self.locked);
            let canvas_c = canvas.clone();

            btn.connect_toggled(move |b| {
                if syncing_c.get() || !b.is_active() {
                    return;
                }
                let adj = preset.adjustments();
                syncing_c.set(true);
                for (spec, (sc, lbl)) in SLIDER_SPECS.iter().zip(sliders_c.iter()) {
                    let v = (spec.get)(&adj);
                    sc.set_value(v);
                    lbl.set_label(&format_slider_value(spec, v));
                }
                let non_id = !adj.is_identity();
                reset_c.set_sensitive(non_id);
                // Presets stay clickable on a locked layer, but they must not
                // re-enable Apply there — that would offer a commit the canvas
                // is going to refuse.
                apply_c.set_sensitive(non_id && !locked_c.get());
                syncing_c.set(false);

                if preset == FilterPreset::Original {
                    canvas_c.reset_live_adjustments();
                } else {
                    canvas_c.set_filter_preset(preset, true);
                }
                if canvas_c.has_image() {
                    *hist_c.borrow_mut() = canvas_c.compute_histogram();
                    hist_da_c.queue_draw();
                }
            });
        }

        // Auto Enhance
        {
            let sliders_c = sliders_clone.clone();
            let reset_c = reset_btn.clone();
            let apply_c = apply_btn.clone();
            let hist_c = Rc::clone(&hist_rc);
            let hist_da_c = hist_da.clone();
            let syncing_c = Rc::clone(&syncing);
            let locked_c = Rc::clone(&self.locked);
            let canvas_c = canvas.clone();
            self.auto_btn.connect_clicked(move |_| {
                if !canvas_c.has_image() {
                    return;
                }
                let adj = canvas_c.compute_auto_enhance();
                syncing_c.set(true);
                for (spec, (sc, lbl)) in SLIDER_SPECS.iter().zip(sliders_c.iter()) {
                    let v = (spec.get)(&adj);
                    sc.set_value(v);
                    lbl.set_label(&format_slider_value(spec, v));
                }
                let non_id = !adj.is_identity();
                reset_c.set_sensitive(non_id);
                apply_c.set_sensitive(non_id && !locked_c.get());
                syncing_c.set(false);
                canvas_c.set_live_adjustments(adj, true);
                *hist_c.borrow_mut() = canvas_c.compute_histogram();
                hist_da_c.queue_draw();
            });
        }

        // Reset
        {
            let sliders_c = sliders_clone.clone();
            let reset_c = reset_btn.clone();
            let apply_c = apply_btn.clone();
            let hist_c = Rc::clone(&hist_rc);
            let hist_da_c = hist_da.clone();
            let syncing_c = Rc::clone(&syncing);
            let preset_btns_c = preset_btns.clone();
            let canvas_c = canvas.clone();
            self.reset_btn.connect_clicked(move |_| {
                let adj = Adjustments::default();
                syncing_c.set(true);
                for (spec, (sc, lbl)) in SLIDER_SPECS.iter().zip(sliders_c.iter()) {
                    sc.set_value(0.0);
                    lbl.set_label(&format_slider_value(spec, 0.0));
                }
                if let Some((_, orig_btn)) = preset_btns_c.first() {
                    orig_btn.set_active(true);
                }
                reset_c.set_sensitive(false);
                apply_c.set_sensitive(false);
                syncing_c.set(false);

                let _ = adj;
                canvas_c.reset_live_adjustments();
                if canvas_c.has_image() {
                    *hist_c.borrow_mut() = canvas_c.compute_histogram();
                    hist_da_c.queue_draw();
                }
            });
        }

        // Apply
        {
            let sliders_c = sliders_clone;
            let reset_c = reset_btn;
            let apply_c = apply_btn;
            let hist_c = hist_rc;
            let hist_da_c = hist_da;
            let syncing_c = syncing;
            let preset_btns_c = preset_btns;
            let canvas_c = canvas.clone();
            // Hoisted out of the `glib::clone!` body on purpose: `xgettext --language=Rust`
            // does not descend into macro bodies, so a `gettext()` call written inline
            // there is never extracted and the string ships untranslated.
            let locked_layer_msg =
                gettext("The selected layer is locked. Unlock it to apply the adjustment.");
            self.apply_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    let mut adj = Adjustments::default();
                    for (spec, (sc, _)) in SLIDER_SPECS.iter().zip(sliders_c.iter()) {
                        (spec.set)(&mut adj, sc.value());
                    }
                    if adj.is_identity() {
                        return;
                    }
                    canvas_c.set_live_adjustments(adj, false);

                    // The canvas keeps a preview armed only when the active layer
                    // refused the edit (it is locked). Zeroing the sliders there
                    // would leave the panel claiming "no adjustment" while the
                    // canvas still shows one, with Reset already insensitive — so
                    // report it and keep both the sliders and the preview intact.
                    if canvas_c.has_pending_live_adjustments() {
                        window.window_show_toast(
                            &locked_layer_msg,
                            adw::ToastPriority::Normal,
                        );
                        // `set_live_adjustments(.., false)` may already have merged an
                        // active text box or floating selection into the layer before
                        // it reached the locked check, so the document can be dirty
                        // even though the colour adjustment was refused. Refresh the
                        // Save state instead of leaving it stale.
                        window.imp().update_draw_buttons();
                        window.imp().update_save_state(false);
                        return;
                    }

                    syncing_c.set(true);
                    for (spec, (sc, lbl)) in SLIDER_SPECS.iter().zip(sliders_c.iter()) {
                        sc.set_value(0.0);
                        lbl.set_label(&format_slider_value(spec, 0.0));
                    }
                    if let Some((_, orig_btn)) = preset_btns_c.first() {
                        orig_btn.set_active(true);
                    }
                    reset_c.set_sensitive(false);
                    apply_c.set_sensitive(false);
                    syncing_c.set(false);

                    if canvas_c.has_image() {
                        *hist_c.borrow_mut() = canvas_c.compute_histogram();
                        hist_da_c.queue_draw();
                    }
                    window.imp().update_draw_buttons();
                    window.imp().update_save_state(false);
                }
            ));
        }
    }
}

pub(super) struct LayersPanel {
    root: gtk::Box,
    list_box: gtk::ListBox,
    row_layer_indices: Rc<RefCell<Vec<usize>>>,
    blend_dropdown: gtk::DropDown,
    opacity_scale: gtk::Scale,
    opacity_label: gtk::Label,
    opacity_timeout: Rc<RefCell<Option<glib::SourceId>>>,
    refresh_source: Rc<RefCell<Option<glib::SourceId>>>,
    add_btn: gtk::Button,
    dup_btn: gtk::Button,
    import_btn: gtk::Button,
    paste_btn: gtk::Button,
    rename_btn: gtk::MenuButton,
    rename_entry: gtk::Entry,
    delete_btn: gtk::Button,
    up_btn: gtk::Button,
    down_btn: gtk::Button,
    merge_btn: gtk::Button,
    flatten_btn: gtk::Button,
    syncing: Rc<Cell<bool>>,
}

impl Drop for LayersPanel {
    fn drop(&mut self) {
        if let Some(id) = self.opacity_timeout.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = self.refresh_source.borrow_mut().take() {
            id.remove();
        }
    }
}

impl LayersPanel {
    fn build(window: &super::LpEditWindow, canvas: &LpDrawCanvas) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(10)
            .margin_end(10)
            .hexpand(true)
            .vexpand(true)
            .build();

        // Active layer properties card
        let props_card = make_section_card(&gettext("Active Layer"));

        let blend_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let blend_lbl = gtk::Label::builder()
            .label(gettext("Blend Mode"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        blend_lbl.add_css_class("caption");
        let blend_names: Vec<String> = BLEND_MODES.iter().map(|m| m.label()).collect();
        let blend_refs: Vec<&str> = blend_names.iter().map(String::as_str).collect();
        let blend_model = gtk::StringList::new(&blend_refs);
        let blend_dropdown = gtk::DropDown::builder().model(&blend_model).build();
        blend_row.append(&blend_lbl);
        blend_row.append(&blend_dropdown);
        props_card.append(&blend_row);

        let op_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let op_lbl = gtk::Label::builder()
            .label(gettext("Opacity"))
            .xalign(0.0)
            .build();
        op_lbl.add_css_class("caption");
        let op_adj = gtk::Adjustment::new(100.0, 0.0, 100.0, 1.0, 10.0, 0.0);
        let opacity_scale = gtk::Scale::builder()
            .orientation(gtk::Orientation::Horizontal)
            .adjustment(&op_adj)
            .draw_value(false)
            .hexpand(true)
            .build();
        let opacity_label = gtk::Label::builder()
            .label("100%")
            .width_chars(4)
            .xalign(1.0)
            .build();
        opacity_label.add_css_class("caption");
        opacity_label.add_css_class("numeric");
        op_row.append(&op_lbl);
        op_row.append(&opacity_scale);
        op_row.append(&opacity_label);
        props_card.append(&op_row);

        root.append(&props_card);

        // Layer stack list
        let list_box = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .build();
        list_box.add_css_class("boxed-list");
        list_box.add_css_class("studio-layer-list");

        let list_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&list_box)
            .build();
        root.append(&list_scroll);

        // Layer action buttons
        let row1 = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .homogeneous(true)
            .build();
        let add_btn = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("Add Empty Layer"))
            .build();
        let dup_btn = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text(gettext("Duplicate Layer"))
            .build();
        let import_btn = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text(gettext("Import Image as Layer…"))
            .build();
        let paste_btn = gtk::Button::builder()
            .icon_name("edit-paste-symbolic")
            .tooltip_text(gettext("Paste Clipboard as Layer"))
            .build();

        let rename_entry = gtk::Entry::builder()
            .placeholder_text(gettext("Layer name"))
            .width_chars(18)
            .build();
        let rename_ok_btn = gtk::Button::builder()
            .label(gettext("Rename"))
            .build();
        rename_ok_btn.add_css_class("suggested-action");
        let rename_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .build();
        rename_box.append(&rename_entry);
        rename_box.append(&rename_ok_btn);
        let rename_popover = gtk::Popover::builder().child(&rename_box).build();
        let rename_btn = gtk::MenuButton::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text(gettext("Rename Layer"))
            .direction(gtk::ArrowType::Up)
            .popover(&rename_popover)
            .build();

        let delete_btn = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(gettext("Delete Active Layer"))
            .build();

        row1.append(&add_btn);
        row1.append(&dup_btn);
        row1.append(&import_btn);
        row1.append(&paste_btn);
        row1.append(&rename_btn);
        row1.append(&delete_btn);
        root.append(&row1);

        let row2 = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .build();
        let up_btn = gtk::Button::builder()
            .icon_name("go-up-symbolic")
            .tooltip_text(gettext("Move Layer Up"))
            .build();
        let down_btn = gtk::Button::builder()
            .icon_name("go-down-symbolic")
            .tooltip_text(gettext("Move Layer Down"))
            .build();
        let merge_btn = gtk::Button::builder()
            .label(gettext("Merge Down"))
            .hexpand(true)
            .build();
        let flatten_btn = gtk::Button::builder()
            .label(gettext("Flatten"))
            .hexpand(true)
            .build();
        row2.append(&up_btn);
        row2.append(&down_btn);
        row2.append(&merge_btn);
        row2.append(&flatten_btn);
        root.append(&row2);

        let syncing = Rc::new(Cell::new(false));
        let row_layer_indices = Rc::new(RefCell::new(Vec::new()));
        let opacity_timeout = Rc::new(RefCell::new(None));
        let refresh_source = Rc::new(RefCell::new(None));

        let panel = Self {
            root,
            list_box,
            row_layer_indices,
            blend_dropdown,
            opacity_scale,
            opacity_label,
            opacity_timeout,
            refresh_source,
            add_btn,
            dup_btn,
            import_btn,
            paste_btn,
            rename_btn,
            rename_entry,
            delete_btn,
            up_btn,
            down_btn,
            merge_btn,
            flatten_btn,
            syncing,
        };

        panel.connect_signals(window, canvas, rename_ok_btn, rename_popover);
        panel
    }

    fn connect_signals(
        &self,
        window: &super::LpEditWindow,
        canvas: &LpDrawCanvas,
        rename_ok_btn: gtk::Button,
        rename_popover: gtk::Popover,
    ) {
        // Hoisted out of the closure on purpose: `xgettext --language=Rust` does
        // not descend into macro bodies (`connect_local` is a macro), so a
        // `gettext()` written inline here would never be extracted and the string
        // would ship untranslated.
        let preview_blocked_msg =
            gettext("Apply or Reset the colour adjustment before changing layers.");

        // A structural layer operation was refused because a live colour preview
        // is armed. The row/button deliberately stays clickable so this toast can
        // explain the refusal instead of the click looking dead.
        //
        // Connected once here: `StudioPanels` is built a single time
        // (`edit_window.rs` setup_studio_controls) and dropped on dispose, so
        // there is no re-connect to leak a second handler.
        {
            let weak_window = window.downgrade();
            canvas.connect_local("preview-blocked", false, move |_| {
                if let Some(window) = weak_window.upgrade() {
                    window.window_show_toast(&preview_blocked_msg, adw::ToastPriority::Normal);
                }
                None
            });
        }

        // Select row
        {
            let syncing = Rc::clone(&self.syncing);
            let indices = Rc::clone(&self.row_layer_indices);
            let canvas_c = canvas.clone();
            self.list_box.connect_row_selected(move |_, row| {
                if syncing.get() {
                    return;
                }
                let Some(row) = row else {
                    return;
                };
                let row_idx = row.index();
                // Copy layer index and drop the Ref before select_layer emits "layers-changed".
                let layer_idx = (row_idx >= 0)
                    .then(|| indices.borrow().get(row_idx as usize).copied())
                    .flatten();
                if let Some(layer_idx) = layer_idx {
                    canvas_c.select_layer(layer_idx);
                }
            });
        }

        // Blend mode
        {
            let syncing = Rc::clone(&self.syncing);
            let canvas_c = canvas.clone();
            self.blend_dropdown.connect_selected_notify(move |dd| {
                if syncing.get() {
                    return;
                }
                if let Some(idx) = canvas_c.active_layer_index()
                    && let Some(&mode) = BLEND_MODES.get(dd.selected() as usize)
                {
                    canvas_c.set_layer_blend_mode(idx, mode);
                }
            });
        }

        // Opacity with short debounce so drag produces 1 clean undo step
        {
            let syncing = Rc::clone(&self.syncing);
            let opacity_label = self.opacity_label.clone();
            let timeout_slot = Rc::clone(&self.opacity_timeout);
            let canvas_c = canvas.clone();
            self.opacity_scale.connect_value_changed(move |sc| {
                let pct = sc.value().round().clamp(0.0, 100.0);
                opacity_label.set_label(&format!("{pct:.0}%"));
                if syncing.get() {
                    return;
                }
                if let Some(id) = timeout_slot.borrow_mut().take() {
                    id.remove();
                }
                let slot_c = Rc::clone(&timeout_slot);
                let weak_canvas = canvas_c.downgrade();
                let source_id = glib::timeout_add_local_once(
                    std::time::Duration::from_millis(120),
                    move || {
                        *slot_c.borrow_mut() = None;
                        if let Some(canvas_inner) = weak_canvas.upgrade()
                            && let Some(idx) = canvas_inner.active_layer_index()
                        {
                            canvas_inner.set_layer_opacity(idx, pct / 100.0);
                        }
                    },
                );
                *timeout_slot.borrow_mut() = Some(source_id);
            });
        }

        // Add
        {
            let canvas_c = canvas.clone();
            self.add_btn.connect_clicked(move |_| {
                canvas_c.add_empty_layer(None);
            });
        }

        // Duplicate
        {
            let canvas_c = canvas.clone();
            self.dup_btn.connect_clicked(move |_| {
                canvas_c.duplicate_active_layer();
            });
        }

        // Import image file as centered layer
        {
            let canvas_c = canvas.clone();
            self.import_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    let dialog = gtk::FileDialog::new();
                    let filter = gtk::FileFilter::new();
                    filter.set_name(Some(&gettext("Images")));
                    filter.add_pixbuf_formats();
                    let filters = gio::ListStore::new::<gtk::FileFilter>();
                    filters.append(&filter);
                    dialog.set_filters(Some(&filters));
                    dialog.set_default_filter(Some(&filter));

                    let canvas_inner = canvas_c.clone();
                    glib::spawn_future_local(glib::clone!(
                        #[weak]
                        window,
                        async move {
                            let Ok(file) =
                                dialog.open_future(window.try_window().as_ref()).await
                            else {
                                return;
                            };
                            let layer_name = file
                                .basename()
                                .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
                            match load_file_as_surface(file).await {
                                Ok(surf) => {
                                    let (ox, oy) = canvas_inner
                                        .canvas_dimensions()
                                        .map(|(cw, ch)| {
                                            ((cw - surf.width()) / 2, (ch - surf.height()) / 2)
                                        })
                                        .unwrap_or((0, 0));
                                    if !canvas_inner.paste_surface_as_layer(surf, layer_name, ox, oy)
                                    {
                                        window.window_show_toast(
                                            &gettext("Failed to import image as layer"),
                                            adw::ToastPriority::Normal,
                                        );
                                    }
                                }
                                Err(err) => {
                                    window.window_show_toast(
                                        &format!("{}: {err}", gettext("Failed to load image")),
                                        adw::ToastPriority::Normal,
                                    );
                                }
                            }
                        }
                    ));
                }
            ));
        }

        // Paste clipboard as layer
        {
            let canvas_c = canvas.clone();
            self.paste_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    let clipboard = window.clipboard();
                    let canvas_inner = canvas_c.clone();
                    glib::spawn_future_local(glib::clone!(
                        #[weak]
                        window,
                        async move {
                            let Ok(Some(texture)) = clipboard.read_texture_future().await else {
                                window.window_show_toast(
                                    &gettext("No image on clipboard"),
                                    adw::ToastPriority::Normal,
                                );
                                return;
                            };
                            let Some(surf) = texture_to_surface(&texture) else {
                                return;
                            };
                            if !canvas_inner.paste_surface_as_layer(
                                surf,
                                Some(gettext("Pasted Layer")),
                                0,
                                0,
                            ) {
                                window.window_show_toast(
                                    &gettext("Failed to paste image as layer"),
                                    adw::ToastPriority::Normal,
                                );
                            }
                        }
                    ));
                }
            ));
        }

        // Rename prefill & submit
        {
            let entry = self.rename_entry.clone();
            let canvas_c = canvas.clone();
            rename_popover.connect_show(move |_| {
                let summaries = canvas_c.layer_summaries();
                if let Some(active) = summaries.iter().find(|s| s.active) {
                    entry.set_text(&active.name);
                    entry.select_region(0, -1);
                }
            });

            let do_rename = {
                let entry = self.rename_entry.clone();
                let pop = rename_popover.clone();
                let canvas_c = canvas.clone();
                Rc::new(move || {
                    let name = entry.text().trim().to_string();
                    if !name.is_empty()
                        && let Some(idx) = canvas_c.active_layer_index()
                    {
                        canvas_c.rename_layer(idx, name);
                    }
                    pop.popdown();
                })
            };

            let do_rename_c = Rc::clone(&do_rename);
            rename_ok_btn.connect_clicked(move |_| do_rename_c());
            self.rename_entry.connect_activate(move |_| do_rename());
        }

        // Delete
        {
            let canvas_c = canvas.clone();
            self.delete_btn.connect_clicked(move |_| {
                canvas_c.remove_active_layer();
            });
        }

        // Move Up / Down / Merge Down / Flatten
        {
            let canvas_c = canvas.clone();
            self.up_btn.connect_clicked(move |_| {
                if let Some(idx) = canvas_c.active_layer_index() {
                    canvas_c.move_layer_up(idx);
                }
            });
        }
        {
            let canvas_c = canvas.clone();
            self.down_btn.connect_clicked(move |_| {
                if let Some(idx) = canvas_c.active_layer_index() {
                    canvas_c.move_layer_down(idx);
                }
            });
        }
        {
            let canvas_c = canvas.clone();
            self.merge_btn.connect_clicked(move |_| {
                if let Some(idx) = canvas_c.active_layer_index() {
                    canvas_c.merge_down(idx);
                }
            });
        }
        {
            let canvas_c = canvas.clone();
            self.flatten_btn.connect_clicked(move |_| {
                canvas_c.flatten_layers();
            });
        }
    }

    fn schedule_refresh(&self, window: &super::LpEditWindow, canvas: &LpDrawCanvas) {
        if self.refresh_source.borrow().is_some() {
            return;
        }
        let slot = Rc::clone(&self.refresh_source);
        let source_id = glib::idle_add_local_once(glib::clone!(
            #[weak]
            window,
            #[weak]
            canvas,
            move || {
                *slot.borrow_mut() = None;
                if let Some(panels) = window.imp().studio_panels.borrow().as_ref() {
                    panels.refresh_layers(&canvas);
                }
            }
        ));
        *self.refresh_source.borrow_mut() = Some(source_id);
    }

    fn refresh(&self, canvas: &LpDrawCanvas) {
        if let Some(id) = self.refresh_source.borrow_mut().take() {
            id.remove();
        }
        self.syncing.set(true);
        while let Some(child) = self.list_box.first_child() {
            self.list_box.remove(&child);
        }
        self.row_layer_indices.borrow_mut().clear();

        let summaries = canvas.layer_summaries();
        let count = summaries.len();
        let mut active_summary = None;
        let mut active_idx = None;
        let mut selected_row = None;

        for (idx, summary) in summaries.iter().enumerate().rev() {
            if summary.active {
                active_summary = Some(summary.clone());
                active_idx = Some(idx);
            }
            self.row_layer_indices.borrow_mut().push(idx);

            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .build();
            row_box.add_css_class("studio-layer-row");

            // Eye toggle on the left (Photoshop convention)
            let vis_btn = gtk::ToggleButton::builder()
                .icon_name(if summary.visible {
                    "view-reveal-symbolic"
                } else {
                    "view-conceal-symbolic"
                })
                .active(summary.visible)
                .tooltip_text(gettext("Toggle Visibility"))
                .valign(gtk::Align::Center)
                .build();
            vis_btn.add_css_class("flat");
            let canvas_v = canvas.clone();
            let syncing_v = Rc::clone(&self.syncing);
            vis_btn.connect_toggled(move |b| {
                if syncing_v.get() {
                    return;
                }
                canvas_v.set_layer_visible(idx, b.is_active());
            });
            row_box.append(&vis_btn);

            // Live 36×36 checkerboard + layer thumbnail preview
            let thumb_surf = canvas.layer_thumbnail(idx, 36);
            let thumb_da = gtk::DrawingArea::builder()
                .content_width(36)
                .content_height(36)
                .valign(gtk::Align::Center)
                .build();
            thumb_da.add_css_class("studio-layer-thumb");
            let is_active = summary.active;
            let visible = summary.visible;
            thumb_da.set_draw_func(move |_, cr, w, h| {
                let wf = w as f64;
                let hf = h as f64;
                append_rounded_rect(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, 4.0);
                cr.clip();

                let cell = 6.0;
                let cols = (wf / cell).ceil() as i32;
                let rows = (hf / cell).ceil() as i32;
                for r in 0..rows {
                    for c in 0..cols {
                        let v = if (r + c) % 2 == 0 { 0.80 } else { 0.62 };
                        cr.set_source_rgb(v, v, v);
                        cr.rectangle(c as f64 * cell, r as f64 * cell, cell, cell);
                        let _ = cr.fill();
                    }
                }

                if let Some(ref thumb) = thumb_surf
                    && thumb.width() > 0
                    && thumb.height() > 0
                {
                    let tw = thumb.width() as f64;
                    let th = thumb.height() as f64;
                    let s = ((wf - 2.0) / tw).min((hf - 2.0) / th).min(1.0);
                    let dw = tw * s;
                    let dh = th * s;
                    let ox = (wf - dw) * 0.5;
                    let oy = (hf - dh) * 0.5;
                    let _ = cr.save();
                    cr.translate(ox, oy);
                    cr.scale(s, s);
                    let _ = cr.set_source_surface(thumb, 0.0, 0.0);
                    let _ = cr.paint_with_alpha(if visible { 1.0 } else { 0.35 });
                    let _ = cr.restore();
                }

                if is_active {
                    cr.reset_clip();
                    append_rounded_rect(cr, 1.0, 1.0, wf - 2.0, hf - 2.0, 4.0);
                    cr.set_source_rgba(0.28, 0.62, 0.98, 0.95);
                    cr.set_line_width(1.8);
                    let _ = cr.stroke();
                }
            });
            row_box.append(&thumb_da);

            let text_col = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(1)
                .hexpand(true)
                .valign(gtk::Align::Center)
                .build();
            let title_lbl = gtk::Label::builder()
                .label(&summary.name)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            if summary.active {
                title_lbl.add_css_class("studio-active-indicator");
            }
            let pos_suffix = if summary.offset_x != 0 || summary.offset_y != 0 {
                format!(" • ({}, {})", summary.offset_x, summary.offset_y)
            } else {
                String::new()
            };
            // Objects live on the layer and are individually re-editable, so the row
            // must show that they are there — otherwise a layer made only of shapes
            // looks like an empty one and the user has no way to know it holds
            // something they can still select.
            let object_suffix = if summary.object_count > 0 {
                format!(" · {}", summary.object_count)
            } else {
                String::new()
            };
            let meta_lbl = gtk::Label::builder()
                .label(format!(
                    "{}×{} • {} • {:.0}%{}{}",
                    summary.width,
                    summary.height,
                    summary.blend_mode.label(),
                    summary.opacity * 100.0,
                    pos_suffix,
                    object_suffix
                ))
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            meta_lbl.add_css_class("caption");
            meta_lbl.add_css_class("dimmed");
            text_col.append(&title_lbl);
            text_col.append(&meta_lbl);
            row_box.append(&text_col);

            let lock_btn = gtk::ToggleButton::builder()
                .icon_name(if summary.locked {
                    "changes-prevent-symbolic"
                } else {
                    "changes-allow-symbolic"
                })
                .active(summary.locked)
                .tooltip_text(gettext("Lock Layer"))
                .valign(gtk::Align::Center)
                .build();
            lock_btn.add_css_class("flat");
            let canvas_l = canvas.clone();
            let syncing_l = Rc::clone(&self.syncing);
            lock_btn.connect_toggled(move |b| {
                if syncing_l.get() {
                    return;
                }
                canvas_l.set_layer_locked(idx, b.is_active());
            });
            row_box.append(&lock_btn);

            let row = gtk::ListBoxRow::builder().child(&row_box).build();
            self.list_box.append(&row);
            if summary.active {
                selected_row = Some(row);
            }
        }

        if let Some(ref row) = selected_row {
            self.list_box.select_row(Some(row));
        }

        if let Some(active) = active_summary {
            let blend_pos = BLEND_MODES
                .iter()
                .position(|&m| m == active.blend_mode)
                .unwrap_or(0) as u32;
            self.blend_dropdown.set_selected(blend_pos);
            let op_pct = (active.opacity * 100.0).round().clamp(0.0, 100.0);
            if (self.opacity_scale.value() - op_pct).abs() > 0.5 {
                self.opacity_scale.set_value(op_pct);
            }
            self.opacity_label.set_label(&format!("{op_pct:.0}%"));
            self.blend_dropdown.set_sensitive(true);
            self.opacity_scale.set_sensitive(true);
        } else {
            self.blend_dropdown.set_sensitive(false);
            self.opacity_scale.set_sensitive(false);
        }

        let has_img = canvas.has_image();
        self.add_btn.set_sensitive(has_img);
        self.dup_btn.set_sensitive(has_img && active_idx.is_some());
        self.import_btn.set_sensitive(has_img);
        self.paste_btn.set_sensitive(has_img);
        self.rename_btn.set_sensitive(has_img && active_idx.is_some());
        self.delete_btn.set_sensitive(has_img && count > 1);
        self.up_btn
            .set_sensitive(has_img && active_idx.is_some_and(|i| i + 1 < count));
        self.down_btn
            .set_sensitive(has_img && active_idx.is_some_and(|i| i > 0));
        self.merge_btn
            .set_sensitive(has_img && active_idx.is_some_and(|i| i > 0));
        self.flatten_btn.set_sensitive(has_img && count > 1);

        self.syncing.set(false);
    }

    fn set_sensitive_busy(&self, has_image: bool, busy: bool) {
        self.root.set_sensitive(has_image && !busy);
    }
}

const ANCHOR_ORDER: [Anchor9; 9] = [
    Anchor9::TopLeft,
    Anchor9::TopCenter,
    Anchor9::TopRight,
    Anchor9::MiddleLeft,
    Anchor9::Center,
    Anchor9::MiddleRight,
    Anchor9::BottomLeft,
    Anchor9::BottomCenter,
    Anchor9::BottomRight,
];

const FRAME_ASPECTS: [(&str, Option<CropAspect>); 6] = [
    ("Original", None),
    ("1:1 Square", Some(CropAspect::Square1x1)),
    ("4:5 Portrait", Some(CropAspect::Ratio4x5)),
    ("16:9 Wide", Some(CropAspect::Ratio16x9)),
    ("4:3 Classic", Some(CropAspect::Ratio4x3)),
    ("3:2 Photo", Some(CropAspect::Ratio3x2)),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackdropChoice {
    Transparent,
    White,
    Black,
    Solid,
    BlurredPhoto,
}

const FRAME_BACKDROPS: [(&str, BackdropChoice); 5] = [
    ("Transparent", BackdropChoice::Transparent),
    ("White", BackdropChoice::White),
    ("Black", BackdropChoice::Black),
    ("Solid Color", BackdropChoice::Solid),
    ("Blurred Photo", BackdropChoice::BlurredPhoto),
];

const COLLAGE_BACKDROPS: [(&str, BackdropChoice); 5] = [
    ("White", BackdropChoice::White),
    ("Black", BackdropChoice::Black),
    ("Transparent", BackdropChoice::Transparent),
    ("Solid Color", BackdropChoice::Solid),
    ("Blurred Photo", BackdropChoice::BlurredPhoto),
];

pub(super) struct LayoutPanel {
    root: gtk::Box,
    #[cfg(test)]
    tab_resize: gtk::ToggleButton,
    #[cfg(test)]
    tab_frame: gtk::ToggleButton,
    #[cfg(test)]
    tab_collage: gtk::ToggleButton,
    // Resize
    resize_w_spin: gtk::SpinButton,
    resize_h_spin: gtk::SpinButton,
    resize_lock_btn: gtk::ToggleButton,
    #[cfg(test)]
    resize_pct_buttons: Vec<gtk::Button>,
    resize_apply_btn: gtk::Button,
    resize_syncing: Rc<Cell<bool>>,
    // Frame
    frame_anchor: Rc<Cell<Anchor9>>,
    #[cfg(test)]
    frame_anchor_buttons: Vec<gtk::ToggleButton>,
    frame_aspect_dd: gtk::DropDown,
    frame_pad_scale: gtk::Scale,
    frame_radius_scale: gtk::Scale,
    frame_shadow_scale: gtk::Scale,
    frame_backdrop_dd: gtk::DropDown,
    frame_solid_color: gtk::ColorDialogButton,
    frame_apply_btn: gtk::Button,
    // Collage
    collage_template: Rc<Cell<LayoutTemplate>>,
    #[cfg(test)]
    collage_tmpl_buttons: Vec<(LayoutTemplate, gtk::ToggleButton)>,
    collage_w_spin: gtk::SpinButton,
    collage_h_spin: gtk::SpinButton,
    collage_gap_scale: gtk::Scale,
    collage_margin_scale: gtk::Scale,
    collage_radius_scale: gtk::Scale,
    collage_fit_dd: gtk::DropDown,
    collage_backdrop_dd: gtk::DropDown,
    collage_solid_color: gtk::ColorDialogButton,
    collage_preview_da: gtk::DrawingArea,
    collage_slots: Rc<RefCell<Vec<Option<cairo::ImageSurface>>>>,
    collage_slots_gen: Rc<Cell<u64>>,
    collage_slots_box: gtk::Box,
    collage_apply_btn: gtk::Button,
}

impl LayoutPanel {
    fn build(window: &super::LpEditWindow, canvas: &LpDrawCanvas) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(10)
            .margin_end(10)
            .hexpand(true)
            .vexpand(true)
            .build();

        // Compact sub-tab switcher
        let switcher = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .homogeneous(true)
            .build();
        switcher.add_css_class("linked");

        let tab_resize = gtk::ToggleButton::builder()
            .label(gettext("Resize"))
            .active(true)
            .build();
        let tab_frame = gtk::ToggleButton::builder()
            .label(gettext("Frame"))
            .group(&tab_resize)
            .build();
        let tab_collage = gtk::ToggleButton::builder()
            .label(gettext("Collage"))
            .group(&tab_resize)
            .build();
        switcher.append(&tab_resize);
        switcher.append(&tab_frame);
        switcher.append(&tab_collage);
        root.append(&switcher);

        let sub_stack = gtk::Stack::builder()
            .vexpand(true)
            .hexpand(true)
            .vhomogeneous(false)
            .hhomogeneous(false)
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();

        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&sub_stack)
            .build();
        root.append(&scroll);

        // ---------------------------------------------------------------------
        // Sub-tab 1: Resize (Lanczos-3)
        // ---------------------------------------------------------------------
        let resize_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .build();
        let resize_card = make_section_card(&gettext("Lanczos-3 Resize"));

        let dims_grid = gtk::Grid::builder()
            .row_spacing(8)
            .column_spacing(8)
            .build();
        let w_lbl = gtk::Label::builder()
            .label(gettext("Width (px)"))
            .xalign(0.0)
            .build();
        w_lbl.add_css_class("caption");
        let resize_w_spin = gtk::SpinButton::with_range(1.0, 32_767.0, 1.0);
        resize_w_spin.set_value(1920.0);
        resize_w_spin.set_numeric(true);
        resize_w_spin.set_hexpand(true);

        let h_lbl = gtk::Label::builder()
            .label(gettext("Height (px)"))
            .xalign(0.0)
            .build();
        h_lbl.add_css_class("caption");
        let resize_h_spin = gtk::SpinButton::with_range(1.0, 32_767.0, 1.0);
        resize_h_spin.set_value(1080.0);
        resize_h_spin.set_numeric(true);
        resize_h_spin.set_hexpand(true);

        let resize_lock_btn = gtk::ToggleButton::builder()
            .icon_name("changes-prevent-symbolic")
            .active(true)
            .tooltip_text(gettext("Lock Aspect Ratio"))
            .valign(gtk::Align::Center)
            .build();

        dims_grid.attach(&w_lbl, 0, 0, 1, 1);
        dims_grid.attach(&resize_w_spin, 1, 0, 1, 1);
        dims_grid.attach(&h_lbl, 0, 1, 1, 1);
        dims_grid.attach(&resize_h_spin, 1, 1, 1, 1);
        dims_grid.attach(&resize_lock_btn, 2, 0, 1, 2);
        resize_card.append(&dims_grid);

        let pct_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .homogeneous(true)
            .build();
        let resize_syncing = Rc::new(Cell::new(false));
        #[cfg(test)]
        let mut resize_pct_buttons = Vec::with_capacity(4);
        for pct in [50, 75, 150, 200] {
            let btn = gtk::Button::builder().label(format!("{pct}%")).build();
            let canvas_c = canvas.clone();
            let w_spin = resize_w_spin.clone();
            let h_spin = resize_h_spin.clone();
            let sync_c = Rc::clone(&resize_syncing);
            btn.connect_clicked(move |_| {
                let Some((cw, ch)) = canvas_c.canvas_dimensions() else {
                    return;
                };
                sync_c.set(true);
                w_spin.set_value(((cw as f64 * pct as f64) / 100.0).round().clamp(1.0, 32_767.0));
                h_spin.set_value(((ch as f64 * pct as f64) / 100.0).round().clamp(1.0, 32_767.0));
                sync_c.set(false);
            });
            #[cfg(test)]
            resize_pct_buttons.push(btn.clone());
            pct_row.append(&btn);
        }
        resize_card.append(&pct_row);

        let resize_apply_btn = gtk::Button::builder()
            .label(gettext("Apply Lanczos-3 Resize"))
            .build();
        resize_apply_btn.add_css_class("suggested-action");
        resize_card.append(&resize_apply_btn);
        resize_box.append(&resize_card);

        sub_stack.add_named(&resize_box, Some("resize"));

        // ---------------------------------------------------------------------
        // Sub-tab 2: Frame / Social Card
        // ---------------------------------------------------------------------
        let frame_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .build();
        let frame_card = make_section_card(&gettext("Canvas Frame & Card"));

        let anchor_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .build();
        let anchor_lbl = gtk::Label::builder()
            .label(gettext("Anchor"))
            .xalign(0.0)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        anchor_lbl.add_css_class("caption");

        let anchor_grid = gtk::Grid::builder()
            .row_spacing(3)
            .column_spacing(3)
            .build();
        let frame_anchor = Rc::new(Cell::new(Anchor9::Center));
        let mut anchor_head: Option<gtk::ToggleButton> = None;
        #[cfg(test)]
        let mut frame_anchor_buttons = Vec::with_capacity(ANCHOR_ORDER.len());
        for (i, &anchor) in ANCHOR_ORDER.iter().enumerate() {
            let btn = gtk::ToggleButton::builder()
                .label(if anchor == Anchor9::Center { "●" } else { "·" })
                .active(anchor == Anchor9::Center)
                .build();
            btn.add_css_class("studio-anchor-btn");
            if let Some(ref head) = anchor_head {
                btn.set_group(Some(head));
            } else {
                anchor_head = Some(btn.clone());
            }
            let anchor_cell = Rc::clone(&frame_anchor);
            btn.connect_toggled(move |b| {
                b.set_label(if b.is_active() { "●" } else { "·" });
                if b.is_active() {
                    anchor_cell.set(anchor);
                }
            });
            #[cfg(test)]
            frame_anchor_buttons.push(btn.clone());
            anchor_grid.attach(&btn, (i % 3) as i32, (i / 3) as i32, 1, 1);
        }
        anchor_row.append(&anchor_lbl);
        anchor_row.append(&anchor_grid);
        frame_card.append(&anchor_row);

        let aspect_names: Vec<String> = FRAME_ASPECTS.iter().map(|(s, _)| gettext(*s)).collect();
        let aspect_refs: Vec<&str> = aspect_names.iter().map(String::as_str).collect();
        let frame_aspect_dd =
            gtk::DropDown::builder().model(&gtk::StringList::new(&aspect_refs)).build();
        let aspect_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let aspect_lbl = gtk::Label::builder()
            .label(gettext("Social Aspect"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        aspect_lbl.add_css_class("caption");
        aspect_row.append(&aspect_lbl);
        aspect_row.append(&frame_aspect_dd);
        frame_card.append(&aspect_row);

        let (pad_row, frame_pad_scale) = make_labeled_scale(&gettext("Padding"), 0.0, 300.0, 4.0, 48.0, "px");
        let (rad_row, frame_radius_scale) = make_labeled_scale(&gettext("Corner Radius"), 0.0, 120.0, 2.0, 24.0, "px");
        let (shd_row, frame_shadow_scale) = make_labeled_scale(&gettext("Shadow Radius"), 0.0, 64.0, 2.0, 24.0, "px");
        frame_card.append(&pad_row);
        frame_card.append(&rad_row);
        frame_card.append(&shd_row);

        let fb_names: Vec<String> = FRAME_BACKDROPS.iter().map(|(s, _)| gettext(*s)).collect();
        let fb_refs: Vec<&str> = fb_names.iter().map(String::as_str).collect();
        let frame_backdrop_dd =
            gtk::DropDown::builder().model(&gtk::StringList::new(&fb_refs)).build();
        frame_backdrop_dd.set_selected(4); // Blurred Photo default
        let frame_solid_color = gtk::ColorDialogButton::builder()
            .dialog(&gtk::ColorDialog::builder().with_alpha(true).build())
            .rgba(&gdk::RGBA::new(0.16, 0.18, 0.22, 1.0))
            .visible(false)
            .build();
        let fb_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let fb_lbl = gtk::Label::builder()
            .label(gettext("Backdrop"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        fb_lbl.add_css_class("caption");
        fb_row.append(&fb_lbl);
        fb_row.append(&frame_backdrop_dd);
        fb_row.append(&frame_solid_color);
        frame_card.append(&fb_row);

        let frame_apply_btn = gtk::Button::builder()
            .label(gettext("Apply Frame"))
            .build();
        frame_apply_btn.add_css_class("suggested-action");
        frame_card.append(&frame_apply_btn);
        frame_box.append(&frame_card);

        sub_stack.add_named(&frame_box, Some("frame"));

        // ---------------------------------------------------------------------
        // Sub-tab 3: Photo Collage Builder
        // ---------------------------------------------------------------------
        let collage_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .build();

        let tmpl_card = make_section_card(&gettext("Collage Layout"));
        let tmpl_grid = gtk::Grid::builder()
            .row_spacing(4)
            .column_spacing(4)
            .column_homogeneous(true)
            .build();
        let collage_template = Rc::new(Cell::new(LayoutTemplate::Grid2x2));
        let mut tmpl_buttons = Vec::new();
        let mut tmpl_head: Option<gtk::ToggleButton> = None;

        for (i, &tmpl) in LayoutTemplate::ALL.iter().enumerate() {
            let icon_da = gtk::DrawingArea::builder()
                .content_width(42)
                .content_height(30)
                .build();
            icon_da.set_draw_func(move |_, cr, w, h| {
                let rects = tmpl.slot_rects();
                let wf = w as f64;
                let hf = h as f64;
                for (rx, ry, rw, rh) in rects {
                    let x = rx * wf + 1.5;
                    let y = ry * hf + 1.5;
                    let cw = (rw * wf - 3.0).max(2.0);
                    let ch = (rh * hf - 3.0).max(2.0);
                    append_rounded_rect(cr, x, y, cw, ch, 2.5);
                    cr.set_source_rgba(0.55, 0.65, 0.85, 0.45);
                    let _ = cr.fill_preserve();
                    cr.set_source_rgba(0.75, 0.80, 0.90, 0.75);
                    cr.set_line_width(1.0);
                    let _ = cr.stroke();
                }
            });
            let btn = gtk::ToggleButton::builder()
                .child(&icon_da)
                .active(tmpl == LayoutTemplate::Grid2x2)
                .tooltip_text(tmpl.display_name())
                .build();
            btn.add_css_class("studio-template-btn");
            if let Some(ref head) = tmpl_head {
                btn.set_group(Some(head));
            } else {
                tmpl_head = Some(btn.clone());
            }
            tmpl_grid.attach(&btn, (i % 3) as i32, (i / 3) as i32, 1, 1);
            tmpl_buttons.push((tmpl, btn));
        }
        tmpl_card.append(&tmpl_grid);

        let collage_preview_da = gtk::DrawingArea::builder()
            .content_height(144)
            .hexpand(true)
            .build();
        collage_preview_da.add_css_class("studio-preview-box");
        tmpl_card.append(&collage_preview_da);
        collage_box.append(&tmpl_card);

        let opts_card = make_section_card(&gettext("Collage Settings"));
        let out_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let out_lbl = gtk::Label::builder()
            .label(gettext("Output"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        out_lbl.add_css_class("caption");
        let collage_w_spin = gtk::SpinButton::with_range(64.0, 8192.0, 32.0);
        collage_w_spin.set_value(1920.0);
        collage_w_spin.set_numeric(true);
        collage_w_spin.set_width_chars(5);
        let x_lbl = gtk::Label::new(Some("×"));
        let collage_h_spin = gtk::SpinButton::with_range(64.0, 8192.0, 32.0);
        collage_h_spin.set_value(1920.0);
        collage_h_spin.set_numeric(true);
        collage_h_spin.set_width_chars(5);
        out_row.append(&out_lbl);
        out_row.append(&collage_w_spin);
        out_row.append(&x_lbl);
        out_row.append(&collage_h_spin);
        opts_card.append(&out_row);

        let (gap_row, collage_gap_scale) = make_labeled_scale(&gettext("Gap"), 0.0, 120.0, 2.0, 16.0, "px");
        let (mgn_row, collage_margin_scale) = make_labeled_scale(&gettext("Margin"), 0.0, 120.0, 2.0, 24.0, "px");
        let (cr_row, collage_radius_scale) = make_labeled_scale(&gettext("Corner Radius"), 0.0, 80.0, 2.0, 12.0, "px");
        opts_card.append(&gap_row);
        opts_card.append(&mgn_row);
        opts_card.append(&cr_row);

        let fit_names = [gettext("Cover"), gettext("Contain")];
        let fit_refs: Vec<&str> = fit_names.iter().map(String::as_str).collect();
        let collage_fit_dd = gtk::DropDown::builder().model(&gtk::StringList::new(&fit_refs)).build();
        let fit_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let fit_lbl = gtk::Label::builder()
            .label(gettext("Cell Fit"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        fit_lbl.add_css_class("caption");
        fit_row.append(&fit_lbl);
        fit_row.append(&collage_fit_dd);
        opts_card.append(&fit_row);

        let cb_names: Vec<String> = COLLAGE_BACKDROPS.iter().map(|(s, _)| gettext(*s)).collect();
        let cb_refs: Vec<&str> = cb_names.iter().map(String::as_str).collect();
        let collage_backdrop_dd =
            gtk::DropDown::builder().model(&gtk::StringList::new(&cb_refs)).build();
        let collage_solid_color = gtk::ColorDialogButton::builder()
            .dialog(&gtk::ColorDialog::builder().with_alpha(true).build())
            .rgba(&gdk::RGBA::new(0.95, 0.95, 0.96, 1.0))
            .visible(false)
            .build();
        let cb_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let cb_lbl = gtk::Label::builder()
            .label(gettext("Backdrop"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        cb_lbl.add_css_class("caption");
        cb_row.append(&cb_lbl);
        cb_row.append(&collage_backdrop_dd);
        cb_row.append(&collage_solid_color);
        opts_card.append(&cb_row);
        collage_box.append(&opts_card);

        let slots_card = make_section_card(&gettext("Photo Slots"));
        let collage_slots_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        slots_card.append(&collage_slots_box);
        let collage_apply_btn = gtk::Button::builder()
            .label(gettext("Apply Collage to Canvas"))
            .build();
        collage_apply_btn.add_css_class("suggested-action");
        slots_card.append(&collage_apply_btn);
        collage_box.append(&slots_card);

        sub_stack.add_named(&collage_box, Some("collage"));

        // Wire sub-tab buttons
        for (btn, name) in [
            (&tab_resize, "resize"),
            (&tab_frame, "frame"),
            (&tab_collage, "collage"),
        ] {
            let stack_c = sub_stack.clone();
            btn.connect_toggled(move |b| {
                if b.is_active() {
                    stack_c.set_visible_child_name(name);
                }
            });
        }

        let collage_slots = Rc::new(RefCell::new(vec![None; 9]));
        let collage_slots_gen = Rc::new(Cell::new(0));
        #[cfg(test)]
        let collage_tmpl_buttons = tmpl_buttons.clone();

        let panel = Self {
            root,
            #[cfg(test)]
            tab_resize,
            #[cfg(test)]
            tab_frame,
            #[cfg(test)]
            tab_collage,
            resize_w_spin,
            resize_h_spin,
            resize_lock_btn,
            #[cfg(test)]
            resize_pct_buttons,
            resize_apply_btn,
            resize_syncing,
            frame_anchor,
            #[cfg(test)]
            frame_anchor_buttons,
            frame_aspect_dd,
            frame_pad_scale,
            frame_radius_scale,
            frame_shadow_scale,
            frame_backdrop_dd,
            frame_solid_color,
            frame_apply_btn,
            collage_template,
            #[cfg(test)]
            collage_tmpl_buttons,
            collage_w_spin,
            collage_h_spin,
            collage_gap_scale,
            collage_margin_scale,
            collage_radius_scale,
            collage_fit_dd,
            collage_backdrop_dd,
            collage_solid_color,
            collage_preview_da,
            collage_slots,
            collage_slots_gen,
            collage_slots_box,
            collage_apply_btn,
        };

        panel.connect_signals(window, canvas, tmpl_buttons);
        panel.rebuild_collage_slots(window, canvas);
        panel
    }

    fn rebuild_collage_slots(&self, window: &super::LpEditWindow, canvas: &LpDrawCanvas) {
        rebuild_collage_slots_into(
            &self.collage_slots_box,
            &self.collage_slots,
            &self.collage_preview_da,
            self.collage_template.get(),
            window,
            canvas,
            &self.collage_slots_gen,
        );
    }

    fn connect_signals(
        &self,
        window: &super::LpEditWindow,
        canvas: &LpDrawCanvas,
        tmpl_buttons: Vec<(LayoutTemplate, gtk::ToggleButton)>,
    ) {
        // Resize aspect-locked spinbuttons
        {
            let lock = self.resize_lock_btn.clone();
            let h_spin = self.resize_h_spin.clone();
            let sync = Rc::clone(&self.resize_syncing);
            let canvas_c = canvas.clone();
            self.resize_w_spin.connect_value_changed(move |w_sp| {
                if sync.get() || !lock.is_active() {
                    return;
                }
                let Some((cw, ch)) = canvas_c.canvas_dimensions() else {
                    return;
                };
                if cw <= 0 || ch <= 0 {
                    return;
                }
                sync.set(true);
                let new_h = ((w_sp.value() * ch as f64) / cw as f64)
                    .round()
                    .clamp(1.0, 32_767.0);
                h_spin.set_value(new_h);
                sync.set(false);
            });
        }
        {
            let lock = self.resize_lock_btn.clone();
            let w_spin = self.resize_w_spin.clone();
            let sync = Rc::clone(&self.resize_syncing);
            let canvas_c = canvas.clone();
            self.resize_h_spin.connect_value_changed(move |h_sp| {
                if sync.get() || !lock.is_active() {
                    return;
                }
                let Some((cw, ch)) = canvas_c.canvas_dimensions() else {
                    return;
                };
                if cw <= 0 || ch <= 0 {
                    return;
                }
                sync.set(true);
                let new_w = ((h_sp.value() * cw as f64) / ch as f64)
                    .round()
                    .clamp(1.0, 32_767.0);
                w_spin.set_value(new_w);
                sync.set(false);
            });
        }
        {
            let w_spin = self.resize_w_spin.clone();
            let h_spin = self.resize_h_spin.clone();
            let canvas_c = canvas.clone();
            // `xgettext --language=Rust` does not descend into macro bodies, so a
            // `gettext()` call written inline there is never extracted and the
            // string ships untranslated. Hoist it out of `glib::clone!` first.
            let resize_failed_msg = gettext("Resize failed");
            self.resize_apply_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    w_spin.update();
                    h_spin.update();
                    let w = w_spin.value().round() as i32;
                    let h = h_spin.value().round() as i32;
                    if let Err(err) = canvas_c.resize_image(w, h) {
                        window.window_show_toast(
                            &format!("{}: {err}", resize_failed_msg),
                            adw::ToastPriority::Normal,
                        );
                    } else {
                        window.imp().update_draw_buttons();
                        window.imp().update_save_state(false);
                    }
                }
            ));
        }

        // Frame backdrop solid color visibility & Apply
        {
            let solid_btn = self.frame_solid_color.clone();
            self.frame_backdrop_dd.connect_selected_notify(move |dd| {
                let is_solid = FRAME_BACKDROPS
                    .get(dd.selected() as usize)
                    .is_some_and(|(_, c)| *c == BackdropChoice::Solid);
                solid_btn.set_visible(is_solid);
            });
        }
        {
            let anchor_c = Rc::clone(&self.frame_anchor);
            let aspect_dd = self.frame_aspect_dd.clone();
            let pad_sc = self.frame_pad_scale.clone();
            let rad_sc = self.frame_radius_scale.clone();
            let shd_sc = self.frame_shadow_scale.clone();
            let fb_dd = self.frame_backdrop_dd.clone();
            let solid_btn = self.frame_solid_color.clone();
            let canvas_c = canvas.clone();
            self.frame_apply_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    let Some((cw, ch)) = canvas_c.canvas_dimensions() else {
                        return;
                    };
                    let aspect = FRAME_ASPECTS
                        .get(aspect_dd.selected() as usize)
                        .and_then(|x| x.1);
                    let pad = pad_sc.value().round() as i32;
                    let mut cfg = CanvasLayoutConfig::for_aspect(cw, ch, aspect, pad);
                    cfg.anchor = anchor_c.get();
                    cfg.corner_radius = rad_sc.value();
                    cfg.shadow_radius = shd_sc.value();
                    cfg.backdrop = match FRAME_BACKDROPS
                        .get(fb_dd.selected() as usize)
                        .map(|x| x.1)
                        .unwrap_or(BackdropChoice::Transparent)
                    {
                        BackdropChoice::Transparent => FrameBackdrop::Transparent,
                        BackdropChoice::White => FrameBackdrop::White,
                        BackdropChoice::Black => FrameBackdrop::Black,
                        BackdropChoice::Solid => FrameBackdrop::Solid(rgba_to_u8(solid_btn.rgba())),
                        BackdropChoice::BlurredPhoto => FrameBackdrop::BlurredPhoto,
                    };
                    if let Err(err) = canvas_c.apply_canvas_layout(&cfg) {
                        window.window_show_toast(
                            &format!("{}: {err}", gettext("Frame failed")),
                            adw::ToastPriority::Normal,
                        );
                    } else {
                        window.imp().update_draw_buttons();
                        window.imp().update_save_state(false);
                    }
                }
            ));
        }

        // Collage solid color visibility & live mini preview redraw triggers
        {
            let solid_btn = self.collage_solid_color.clone();
            let preview = self.collage_preview_da.clone();
            self.collage_backdrop_dd.connect_selected_notify(move |dd| {
                let is_solid = COLLAGE_BACKDROPS
                    .get(dd.selected() as usize)
                    .is_some_and(|(_, c)| *c == BackdropChoice::Solid);
                solid_btn.set_visible(is_solid);
                preview.queue_draw();
            });
        }
        {
            let preview = self.collage_preview_da.clone();
            self.collage_solid_color.connect_rgba_notify(move |_| preview.queue_draw());
        }
        for sc in [
            &self.collage_gap_scale,
            &self.collage_margin_scale,
            &self.collage_radius_scale,
        ] {
            let preview = self.collage_preview_da.clone();
            sc.connect_value_changed(move |_| preview.queue_draw());
        }
        {
            let preview = self.collage_preview_da.clone();
            self.collage_w_spin.connect_value_changed(move |_| preview.queue_draw());
        }
        {
            let preview = self.collage_preview_da.clone();
            self.collage_h_spin.connect_value_changed(move |_| preview.queue_draw());
        }
        {
            let preview = self.collage_preview_da.clone();
            self.collage_fit_dd.connect_selected_notify(move |_| preview.queue_draw());
        }

        // Collage template selector buttons
        for (tmpl, btn) in tmpl_buttons {
            let tmpl_cell = Rc::clone(&self.collage_template);
            let preview = self.collage_preview_da.clone();
            let slots_box = self.collage_slots_box.clone();
            let slots_rc = Rc::clone(&self.collage_slots);
            let slots_gen = Rc::clone(&self.collage_slots_gen);
            let canvas_c = canvas.clone();
            btn.connect_toggled(glib::clone!(
                #[weak]
                window,
                move |b| {
                    if !b.is_active() {
                        return;
                    }
                    tmpl_cell.set(tmpl);
                    rebuild_collage_slots_into(
                        &slots_box,
                        &slots_rc,
                        &preview,
                        tmpl,
                        &window,
                        &canvas_c,
                        &slots_gen,
                    );
                    preview.queue_draw();
                }
            ));
        }

        // Live Mini Collage Preview draw func
        {
            let tmpl_cell = Rc::clone(&self.collage_template);
            let w_spin = self.collage_w_spin.clone();
            let h_spin = self.collage_h_spin.clone();
            let gap_sc = self.collage_gap_scale.clone();
            let mgn_sc = self.collage_margin_scale.clone();
            let rad_sc = self.collage_radius_scale.clone();
            let fit_dd = self.collage_fit_dd.clone();
            let bd_dd = self.collage_backdrop_dd.clone();
            let solid_btn = self.collage_solid_color.clone();
            let slots_rc = Rc::clone(&self.collage_slots);

            self.collage_preview_da.set_draw_func(move |_, cr, pw, ph| {
                let pw_f = pw as f64;
                let ph_f = ph as f64;
                if pw_f < 2.0 || ph_f < 2.0 {
                    return;
                }
                let out_w = w_spin.value().max(64.0);
                let out_h = h_spin.value().max(64.0);
                let fit_scale = ((pw_f - 8.0) / out_w).min((ph_f - 8.0) / out_h).max(0.01);
                let cw = out_w * fit_scale;
                let ch = out_h * fit_scale;
                let cx = (pw_f - cw) * 0.5;
                let cy = (ph_f - ch) * 0.5;

                let bd_choice = COLLAGE_BACKDROPS
                    .get(bd_dd.selected() as usize)
                    .map(|x| x.1)
                    .unwrap_or(BackdropChoice::White);
                match bd_choice {
                    BackdropChoice::Transparent => {
                        cr.set_source_rgba(0.5, 0.5, 0.55, 0.16);
                    }
                    BackdropChoice::White => cr.set_source_rgb(1.0, 1.0, 1.0),
                    BackdropChoice::Black | BackdropChoice::BlurredPhoto => {
                        cr.set_source_rgb(0.08, 0.09, 0.11)
                    }
                    BackdropChoice::Solid => {
                        let c = solid_btn.rgba();
                        cr.set_source_rgba(
                            c.red() as f64,
                            c.green() as f64,
                            c.blue() as f64,
                            c.alpha() as f64,
                        );
                    }
                }
                cr.rectangle(cx, cy, cw, ch);
                let _ = cr.fill();

                let margin = mgn_sc.value() * fit_scale;
                let gap = gap_sc.value() * fit_scale;
                let radius = rad_sc.value() * fit_scale;
                let inner_w = (cw - 2.0 * margin).max(2.0);
                let inner_h = (ch - 2.0 * margin).max(2.0);
                let cover = fit_dd.selected() == 0;

                let slots = slots_rc.borrow();
                for (idx, (rx, ry, rw, rh)) in tmpl_cell.get().slot_rects().into_iter().enumerate() {
                    let sx = cx + margin + rx * inner_w + gap * 0.5;
                    let sy = cy + margin + ry * inner_h + gap * 0.5;
                    let sw = (rw * inner_w - gap).max(2.0);
                    let sh = (rh * inner_h - gap).max(2.0);

                    let _ = cr.save();
                    append_rounded_rect(cr, sx, sy, sw, sh, radius);
                    cr.clip();

                    if let Some(Some(surf)) = slots.get(idx)
                        && surf.width() > 0
                        && surf.height() > 0
                    {
                        let img_w = surf.width() as f64;
                        let img_h = surf.height() as f64;
                        let s = if cover {
                            (sw / img_w).max(sh / img_h)
                        } else {
                            (sw / img_w).min(sh / img_h)
                        };
                        let dw = img_w * s;
                        let dh = img_h * s;
                        let ox = sx + (sw - dw) * 0.5;
                        let oy = sy + (sh - dh) * 0.5;
                        let _ = cr.save();
                        cr.translate(ox, oy);
                        cr.scale(s, s);
                        let _ = cr.set_source_surface(surf, 0.0, 0.0);
                        let _ = cr.paint();
                        let _ = cr.restore();
                    } else {
                        cr.set_source_rgba(0.45, 0.50, 0.58, 0.28);
                        let _ = cr.paint();
                    }
                    let _ = cr.restore();
                }
            });
        }

        // Apply Collage
        {
            let tmpl_cell = Rc::clone(&self.collage_template);
            let w_spin = self.collage_w_spin.clone();
            let h_spin = self.collage_h_spin.clone();
            let gap_sc = self.collage_gap_scale.clone();
            let mgn_sc = self.collage_margin_scale.clone();
            let rad_sc = self.collage_radius_scale.clone();
            let fit_dd = self.collage_fit_dd.clone();
            let bd_dd = self.collage_backdrop_dd.clone();
            let solid_btn = self.collage_solid_color.clone();
            let slots_rc = Rc::clone(&self.collage_slots);
            let canvas_c = canvas.clone();
            // Same reason as `resize_failed_msg`: keep the msgid outside the macro
            // body so xgettext can see it.
            let collage_failed_msg = gettext("Collage failed");

            self.collage_apply_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    w_spin.update();
                    h_spin.update();
                    let out_w = w_spin.value().round() as i32;
                    let out_h = h_spin.value().round() as i32;
                    let tmpl = tmpl_cell.get();
                    let fit_mode = if fit_dd.selected() == 1 {
                        CellFitMode::Contain
                    } else {
                        CellFitMode::Cover
                    };
                    let backdrop = match COLLAGE_BACKDROPS
                        .get(bd_dd.selected() as usize)
                        .map(|x| x.1)
                        .unwrap_or(BackdropChoice::White)
                    {
                        BackdropChoice::Transparent => FrameBackdrop::Transparent,
                        BackdropChoice::White => FrameBackdrop::White,
                        BackdropChoice::Black => FrameBackdrop::Black,
                        BackdropChoice::Solid => FrameBackdrop::Solid(rgba_to_u8(solid_btn.rgba())),
                        BackdropChoice::BlurredPhoto => FrameBackdrop::BlurredPhoto,
                    };
                    let cfg = CollageConfig {
                        template: tmpl,
                        width: out_w,
                        height: out_h,
                        spacing: gap_sc.value().round() as i32,
                        margin: mgn_sc.value().round() as i32,
                        corner_radius: rad_sc.value(),
                        fit_mode,
                        backdrop,
                    };
                    let count = tmpl.slot_count();
                    let cloned_slots: Vec<Option<cairo::ImageSurface>> = slots_rc
                        .borrow()
                        .iter()
                        .take(count)
                        .map(|opt| opt.as_ref().and_then(clone_cairo_surface))
                        .collect();

                    if let Err(err) = canvas_c.apply_collage(&cloned_slots, &cfg, out_w, out_h) {
                        window.window_show_toast(
                            &format!("{}: {err}", collage_failed_msg),
                            adw::ToastPriority::Normal,
                        );
                    } else {
                        window.imp().update_draw_buttons();
                        window.imp().update_save_state(false);
                    }
                }
            ));
        }
    }

    fn refresh_dimensions(&self, canvas: &LpDrawCanvas) {
        if let Some((w, h)) = canvas.canvas_dimensions() {
            self.resize_syncing.set(true);
            self.resize_w_spin.set_value(w as f64);
            self.resize_h_spin.set_value(h as f64);
            self.resize_syncing.set(false);
        }
    }

    fn set_sensitive_busy(&self, has_image: bool, busy: bool) {
        self.root.set_sensitive(!busy);
        self.resize_apply_btn.set_sensitive(has_image && !busy);
        self.frame_apply_btn.set_sensitive(has_image && !busy);
        self.collage_apply_btn.set_sensitive(!busy);
    }
}

fn rebuild_collage_slots_into(
    slots_box: &gtk::Box,
    collage_slots: &Rc<RefCell<Vec<Option<cairo::ImageSurface>>>>,
    collage_preview_da: &gtk::DrawingArea,
    template: LayoutTemplate,
    window: &super::LpEditWindow,
    canvas: &LpDrawCanvas,
    slots_gen: &Rc<Cell<u64>>,
) {
    let my_gen = slots_gen.get().wrapping_add(1);
    slots_gen.set(my_gen);

    while let Some(child) = slots_box.first_child() {
        slots_box.remove(&child);
    }

    let count = template.slot_count();
    let slots_len = collage_slots.borrow().len();
    if slots_len < count {
        collage_slots.borrow_mut().resize_with(count, || None);
    }

    for i in 0..count {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .build();
        let dim_text = collage_slots
            .borrow()
            .get(i)
            .and_then(|s| s.as_ref())
            .map(|s| format!("{}×{}", s.width(), s.height()))
            .unwrap_or_else(|| gettext("Empty"));
        let lbl = gtk::Label::builder()
            .label(format!("{}: {}", i + 1, dim_text))
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        lbl.add_css_class("caption");
        row.append(&lbl);

        let use_canvas_btn = gtk::Button::builder()
            .label(gettext("Canvas"))
            .tooltip_text(gettext("Use Current Canvas"))
            .build();
        use_canvas_btn.add_css_class("flat");

        let file_btn = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text(gettext("Choose File…"))
            .build();
        file_btn.add_css_class("flat");

        let paste_btn = gtk::Button::builder()
            .icon_name("edit-paste-symbolic")
            .tooltip_text(gettext("Paste Clipboard"))
            .build();
        paste_btn.add_css_class("flat");

        let swap_btn = gtk::Button::builder()
            .icon_name("go-down-symbolic")
            .tooltip_text(gettext("Swap with Next Slot"))
            .build();
        swap_btn.add_css_class("flat");

        let clear_btn = gtk::Button::builder()
            .icon_name("edit-clear-symbolic")
            .tooltip_text(gettext("Clear Slot"))
            .build();
        clear_btn.add_css_class("flat");

        // Use Current Canvas
        {
            let slots_c = Rc::clone(collage_slots);
            let preview_c = collage_preview_da.clone();
            let lbl_c = lbl.clone();
            let canvas_c = canvas.clone();
            use_canvas_btn.connect_clicked(move |_| {
                // Capture the pixels the user is actually looking at. With a
                // colour preview armed, `snapshot_active_or_composited_surface()`
                // hands back the RAW layer and the captured slot would not match
                // the screen; the pending-aware accessor bakes the preview in.
                if let Some(surf) = canvas_c.snapshot_with_pending_preview() {
                    let txt = format!("{}: {}×{}", i + 1, surf.width(), surf.height());
                    lbl_c.set_label(&txt);
                    if let Some(slot) = slots_c.borrow_mut().get_mut(i) {
                        *slot = Some(surf);
                    }
                    preview_c.queue_draw();
                }
            });
        }

        // Choose File
        {
            let slots_c = Rc::clone(collage_slots);
            let preview_c = collage_preview_da.clone();
            let lbl_c = lbl.clone();
            let gen_c = Rc::clone(slots_gen);
            file_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    let dialog = gtk::FileDialog::new();
                    let filter = gtk::FileFilter::new();
                    filter.set_name(Some(&gettext("Images")));
                    filter.add_pixbuf_formats();
                    let filters = gio::ListStore::new::<gtk::FileFilter>();
                    filters.append(&filter);
                    dialog.set_filters(Some(&filters));
                    dialog.set_default_filter(Some(&filter));

                    let slots_inner = Rc::clone(&slots_c);
                    let preview_inner = preview_c.clone();
                    let lbl_inner = lbl_c.clone();
                    let gen_inner = Rc::clone(&gen_c);
                    glib::spawn_future_local(glib::clone!(
                        #[weak]
                        window,
                        async move {
                            let Ok(file) =
                                dialog.open_future(window.try_window().as_ref()).await
                            else {
                                return;
                            };
                            match load_file_as_surface(file).await {
                                Ok(surf) => {
                                    if gen_inner.get() != my_gen {
                                        return;
                                    }
                                    let txt =
                                        format!("{}: {}×{}", i + 1, surf.width(), surf.height());
                                    lbl_inner.set_label(&txt);
                                    if let Some(slot) = slots_inner.borrow_mut().get_mut(i) {
                                        *slot = Some(surf);
                                    }
                                    preview_inner.queue_draw();
                                }
                                Err(err) => {
                                    window.window_show_toast(
                                        &format!("{}: {err}", gettext("Failed to load image")),
                                        adw::ToastPriority::Normal,
                                    );
                                }
                            }
                        }
                    ));
                }
            ));
        }

        // Paste Clipboard
        {
            let slots_c = Rc::clone(collage_slots);
            let preview_c = collage_preview_da.clone();
            let lbl_c = lbl.clone();
            let gen_c = Rc::clone(slots_gen);
            paste_btn.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| {
                    let clipboard = window.clipboard();
                    let slots_inner = Rc::clone(&slots_c);
                    let preview_inner = preview_c.clone();
                    let lbl_inner = lbl_c.clone();
                    let gen_inner = Rc::clone(&gen_c);
                    glib::spawn_future_local(glib::clone!(
                        #[weak]
                        window,
                        async move {
                            let Ok(Some(tex)) = clipboard.read_texture_future().await else {
                                window.window_show_toast(
                                    &gettext("No image on clipboard"),
                                    adw::ToastPriority::Normal,
                                );
                                return;
                            };
                            if gen_inner.get() != my_gen {
                                return;
                            }
                            if let Some(surf) = texture_to_surface(&tex) {
                                let txt =
                                    format!("{}: {}×{}", i + 1, surf.width(), surf.height());
                                lbl_inner.set_label(&txt);
                                if let Some(slot) = slots_inner.borrow_mut().get_mut(i) {
                                    *slot = Some(surf);
                                }
                                preview_inner.queue_draw();
                            }
                        }
                    ));
                }
            ));
        }

        // Swap Next
        {
            let slots_c = Rc::clone(collage_slots);
            let preview_c = collage_preview_da.clone();
            let boxes_c = slots_box.clone();
            swap_btn.connect_clicked(move |_| {
                if count == 0 {
                    return;
                }
                let next = (i + 1) % count;
                {
                    let mut s = slots_c.borrow_mut();
                    if i < s.len() && next < s.len() {
                        s.swap(i, next);
                    }
                }
                // Update labels across all rows cleanly
                let mut child = boxes_c.first_child();
                let mut r_idx = 0usize;
                let s = slots_c.borrow();
                while let Some(w) = child {
                    if let Some(hbox) = w.downcast_ref::<gtk::Box>()
                        && let Some(lbl_w) = hbox.first_child().and_downcast::<gtk::Label>()
                    {
                        let txt = s
                            .get(r_idx)
                            .and_then(|opt| opt.as_ref())
                            .map(|sf| format!("{}: {}×{}", r_idx + 1, sf.width(), sf.height()))
                            .unwrap_or_else(|| format!("{}: {}", r_idx + 1, gettext("Empty")));
                        lbl_w.set_label(&txt);
                    }
                    child = w.next_sibling();
                    r_idx += 1;
                }
                preview_c.queue_draw();
            });
        }

        // Clear
        {
            let slots_c = Rc::clone(collage_slots);
            let preview_c = collage_preview_da.clone();
            let lbl_c = lbl.clone();
            clear_btn.connect_clicked(move |_| {
                if let Some(slot) = slots_c.borrow_mut().get_mut(i) {
                    *slot = None;
                }
                lbl_c.set_label(&format!("{}: {}", i + 1, gettext("Empty")));
                preview_c.queue_draw();
            });
        }

        row.append(&use_canvas_btn);
        row.append(&file_btn);
        row.append(&paste_btn);
        row.append(&swap_btn);
        row.append(&clear_btn);
        slots_box.append(&row);
    }
}

fn make_labeled_scale(
    label: &str,
    min: f64,
    max: f64,
    step: f64,
    initial: f64,
    unit: &str,
) -> (gtk::Box, gtk::Scale) {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    let top = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();
    let name_lbl = gtk::Label::builder()
        .label(label)
        .xalign(0.0)
        .hexpand(true)
        .build();
    name_lbl.add_css_class("caption");
    let val_lbl = gtk::Label::builder()
        .label(format!("{initial:.0}{unit}"))
        .xalign(1.0)
        .width_chars(6)
        .build();
    val_lbl.add_css_class("caption");
    val_lbl.add_css_class("numeric");
    val_lbl.add_css_class("dimmed");
    top.append(&name_lbl);
    top.append(&val_lbl);

    let adj = gtk::Adjustment::new(initial, min, max, step, step * 4.0, 0.0);
    let scale = gtk::Scale::builder()
        .orientation(gtk::Orientation::Horizontal)
        .adjustment(&adj)
        .draw_value(false)
        .hexpand(true)
        .build();
    let unit_owned = unit.to_string();
    scale.connect_value_changed(move |sc| {
        val_lbl.set_label(&format!("{:.0}{}", sc.value(), unit_owned));
    });

    row.append(&top);
    row.append(&scale);
    (row, scale)
}

pub(super) struct StudioPanels {
    adjust: AdjustmentsPanel,
    layers: LayersPanel,
    layout: LayoutPanel,
}

impl std::fmt::Debug for StudioPanels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioPanels").finish()
    }
}

impl StudioPanels {
    pub(super) fn build(
        window: &super::LpEditWindow,
        stack: &gtk::Stack,
        canvas: &LpDrawCanvas,
    ) -> Self {
        let adjust = AdjustmentsPanel::build(window, canvas);
        let layers = LayersPanel::build(window, canvas);
        let layout = LayoutPanel::build(window, canvas);

        stack.add_named(&layers.root, Some("layers"));
        stack.add_named(&adjust.root, Some("adjust"));
        stack.add_named(&layout.root, Some("layout"));
        stack.set_visible_child_name("layers");

        Self {
            adjust,
            layers,
            layout,
        }
    }

    pub(super) fn refresh_histogram(&self, canvas: &LpDrawCanvas) {
        self.adjust.refresh_histogram(canvas);
    }

    pub(super) fn sync_adjustments_from_canvas(&self, canvas: &LpDrawCanvas) {
        self.adjust.sync_from_canvas(canvas);
    }

    pub(super) fn set_locked(&self, canvas: &LpDrawCanvas, locked: bool) {
        self.adjust.set_locked(canvas, locked);
    }

    pub(super) fn refresh_layers(&self, canvas: &LpDrawCanvas) {
        self.layers.refresh(canvas);
    }

    pub(super) fn schedule_refresh_layers(
        &self,
        window: &super::LpEditWindow,
        canvas: &LpDrawCanvas,
    ) {
        self.layers.schedule_refresh(window, canvas);
    }

    pub(super) fn refresh_dimensions(&self, canvas: &LpDrawCanvas) {
        self.layout.refresh_dimensions(canvas);
    }

    pub(super) fn set_sensitive_busy(&self, has_image: bool, busy: bool) {
        self.adjust.root.set_sensitive(has_image && !busy);
        self.layers.set_sensitive_busy(has_image, busy);
        self.layout.set_sensitive_busy(has_image, busy);
    }

    #[cfg(test)]
    pub(super) fn adjust_panel(&self) -> &AdjustmentsPanel {
        &self.adjust
    }

    #[cfg(test)]
    pub(super) fn layers_panel(&self) -> &LayersPanel {
        &self.layers
    }

    #[cfg(test)]
    pub(super) fn layout_panel(&self) -> &LayoutPanel {
        &self.layout
    }
}

#[cfg(test)]
impl AdjustmentsPanel {
    pub(super) fn preset_buttons(&self) -> &[(FilterPreset, gtk::ToggleButton)] {
        &self.preset_buttons
    }

    pub(super) fn sliders(&self) -> &[(gtk::Scale, gtk::Label)] {
        &self.sliders
    }

    pub(super) fn auto_btn(&self) -> &gtk::Button {
        &self.auto_btn
    }

    pub(super) fn reset_btn(&self) -> &gtk::Button {
        &self.reset_btn
    }

    pub(super) fn apply_btn(&self) -> &gtk::Button {
        &self.apply_btn
    }

    pub(super) fn locked_hint(&self) -> &gtk::Label {
        &self.locked_hint
    }
}

#[cfg(test)]
impl LayersPanel {
    pub(super) fn list_box(&self) -> &gtk::ListBox {
        &self.list_box
    }

    pub(super) fn blend_dropdown(&self) -> &gtk::DropDown {
        &self.blend_dropdown
    }

    pub(super) fn opacity_scale(&self) -> &gtk::Scale {
        &self.opacity_scale
    }

    pub(super) fn add_btn(&self) -> &gtk::Button {
        &self.add_btn
    }

    pub(super) fn dup_btn(&self) -> &gtk::Button {
        &self.dup_btn
    }

    pub(super) fn delete_btn(&self) -> &gtk::Button {
        &self.delete_btn
    }

    pub(super) fn up_btn(&self) -> &gtk::Button {
        &self.up_btn
    }

    pub(super) fn down_btn(&self) -> &gtk::Button {
        &self.down_btn
    }

    pub(super) fn merge_btn(&self) -> &gtk::Button {
        &self.merge_btn
    }

    pub(super) fn flatten_btn(&self) -> &gtk::Button {
        &self.flatten_btn
    }
}

#[cfg(test)]
impl LayoutPanel {
    pub(super) fn tab_resize(&self) -> &gtk::ToggleButton {
        &self.tab_resize
    }

    pub(super) fn tab_frame(&self) -> &gtk::ToggleButton {
        &self.tab_frame
    }

    pub(super) fn tab_collage(&self) -> &gtk::ToggleButton {
        &self.tab_collage
    }

    pub(super) fn resize_pct_buttons(&self) -> &[gtk::Button] {
        &self.resize_pct_buttons
    }

    pub(super) fn resize_lock_btn(&self) -> &gtk::ToggleButton {
        &self.resize_lock_btn
    }

    pub(super) fn resize_apply_btn(&self) -> &gtk::Button {
        &self.resize_apply_btn
    }

    pub(super) fn frame_anchor_buttons(&self) -> &[gtk::ToggleButton] {
        &self.frame_anchor_buttons
    }

    pub(super) fn frame_aspect_dd(&self) -> &gtk::DropDown {
        &self.frame_aspect_dd
    }

    pub(super) fn frame_pad_scale(&self) -> &gtk::Scale {
        &self.frame_pad_scale
    }

    pub(super) fn frame_radius_scale(&self) -> &gtk::Scale {
        &self.frame_radius_scale
    }

    pub(super) fn frame_shadow_scale(&self) -> &gtk::Scale {
        &self.frame_shadow_scale
    }

    pub(super) fn frame_backdrop_dd(&self) -> &gtk::DropDown {
        &self.frame_backdrop_dd
    }

    pub(super) fn frame_solid_color(&self) -> &gtk::ColorDialogButton {
        &self.frame_solid_color
    }

    pub(super) fn frame_apply_btn(&self) -> &gtk::Button {
        &self.frame_apply_btn
    }

    pub(super) fn collage_tmpl_buttons(&self) -> &[(LayoutTemplate, gtk::ToggleButton)] {
        &self.collage_tmpl_buttons
    }

    pub(super) fn collage_w_spin(&self) -> &gtk::SpinButton {
        &self.collage_w_spin
    }

    pub(super) fn collage_h_spin(&self) -> &gtk::SpinButton {
        &self.collage_h_spin
    }

    pub(super) fn collage_gap_scale(&self) -> &gtk::Scale {
        &self.collage_gap_scale
    }

    pub(super) fn collage_margin_scale(&self) -> &gtk::Scale {
        &self.collage_margin_scale
    }

    pub(super) fn collage_radius_scale(&self) -> &gtk::Scale {
        &self.collage_radius_scale
    }

    pub(super) fn collage_fit_dd(&self) -> &gtk::DropDown {
        &self.collage_fit_dd
    }

    pub(super) fn collage_backdrop_dd(&self) -> &gtk::DropDown {
        &self.collage_backdrop_dd
    }

    pub(super) fn collage_slots_box(&self) -> &gtk::Box {
        &self.collage_slots_box
    }

    pub(super) fn collage_preview_da(&self) -> &gtk::DrawingArea {
        &self.collage_preview_da
    }

    pub(super) fn collage_apply_btn(&self) -> &gtk::Button {
        &self.collage_apply_btn
    }
}
