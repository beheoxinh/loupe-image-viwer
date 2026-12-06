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

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use adw::prelude::*;
use adw::subclass::prelude::*;

use super::LpImage;
use super::{DrawFilter, DrawTool, LpDrawCanvas};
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
/// widget or text view), inside any popover (such as the text tool or filter
/// popover), or whether a modal dialog / canvas text popover is currently open.
fn focus_is_text_input(window: &super::LpEditWindow) -> bool {
    let imp = window.imp();
    if imp.draw_canvas.has_active_text_popover()
        || imp.draw_filters.is_active()
        || imp.save.is_active()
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
    !matches!(
        tool,
        DrawTool::Select | DrawTool::Move | DrawTool::Picker | DrawTool::Bucket | DrawTool::Pencil
    )
}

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

/// Convert Cairo `ARgb32` (little-endian premultiplied `B8g8r8a8Premultiplied`)
/// pixels into either opaque `R8g8b8` composited over white or straight
/// `R8g8b8a8`.
fn convert_cairo_bgra_pixels(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    opaque_white: bool,
) -> ConvertedPixels {
    if opaque_white {
        let mut out = vec![0u8; width * height * 3];
        for y in 0..height {
            let src_row = &data[y * stride..y * stride + width * 4];
            let dst_row = &mut out[y * width * 3..(y + 1) * width * 3];
            for (src, dst) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<3>().0.iter_mut())
            {
                let b = src[0];
                let g = src[1];
                let r = src[2];
                let a = src[3];
                if a == 255 {
                    dst[0] = r;
                    dst[1] = g;
                    dst[2] = b;
                } else if a == 0 {
                    dst[0] = 255;
                    dst[1] = 255;
                    dst[2] = 255;
                } else {
                    let inv_a = 255 - a as u16;
                    dst[0] = (r as u16 + inv_a).min(255) as u8;
                    dst[1] = (g as u16 + inv_a).min(255) as u8;
                    dst[2] = (b as u16 + inv_a).min(255) as u8;
                }
            }
        }
        ConvertedPixels::Rgb(out)
    } else {
        let mut out = vec![0u8; width * height * 4];
        for y in 0..height {
            let src_row = &data[y * stride..y * stride + width * 4];
            let dst_row = &mut out[y * width * 4..(y + 1) * width * 4];
            for (src, dst) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                let b = src[0];
                let g = src[1];
                let r = src[2];
                let a = src[3];
                if a == 0 {
                    dst[0] = 0;
                    dst[1] = 0;
                    dst[2] = 0;
                    dst[3] = 0;
                } else if a == 255 {
                    dst[0] = r;
                    dst[1] = g;
                    dst[2] = b;
                    dst[3] = 255;
                } else {
                    let a32 = a as u32;
                    let half = a32 / 2;
                    dst[0] = ((r as u32 * 255 + half) / a32).min(255) as u8;
                    dst[1] = ((g as u32 * 255 + half) / a32).min(255) as u8;
                    dst[2] = ((b as u32 * 255 + half) / a32).min(255) as u8;
                    dst[3] = a;
                }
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
        mode_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        draw_toolbar: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        draw_statusbar: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) draw_canvas: TemplateChild<LpDrawCanvas>,
        #[template_child]
        draw_color: TemplateChild<gtk::ColorDialogButton>,
        #[template_child]
        draw_width: TemplateChild<gtk::SpinButton>,
        #[template_child]
        draw_fill: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        draw_undo: TemplateChild<gtk::Button>,
        #[template_child]
        draw_redo: TemplateChild<gtk::Button>,
        #[template_child]
        draw_copy: TemplateChild<gtk::Button>,
        #[template_child]
        draw_cut: TemplateChild<gtk::Button>,
        #[template_child]
        draw_paste: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) draw_filters: TemplateChild<gtk::MenuButton>,
        #[template_child]
        filter_scope_label: TemplateChild<gtk::Label>,
        #[template_child]
        filter_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        tool_select: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_move: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        draw_clear: TemplateChild<gtk::Button>,
        #[template_child]
        draw_crop: TemplateChild<gtk::Button>,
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
        zoom_fit_btn: TemplateChild<gtk::Button>,
        #[template_child]
        zoom_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        tool_pencil: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_brush: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_eraser: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_highlight: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_line: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_arrow: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_rectangle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_round_rect: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_ellipse: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_text: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_bucket: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        tool_picker: TemplateChild<gtk::ToggleButton>,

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

        pub(super) recent_colors: RefCell<Vec<gdk::RGBA>>,
        pub(super) updating_color: Cell<bool>,
        syncing_tool: Cell<bool>,
        pub(super) saved_file: RefCell<Option<gio::File>>,
        pub(super) save_cancellable: RefCell<Option<gio::Cancellable>>,
        load_cancellable: RefCell<Option<gio::Cancellable>>,
        saving_info_timeout: RefCell<Option<glib::SourceId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LpEditWindow {
        const NAME: &'static str = "LpEditWindow";
        type Type = super::LpEditWindow;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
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
            self.draw_filters.popdown();
            self.save.popdown();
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

            self.update_save_state(false);
            self.start_drawing();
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
                    if has_visible_dialog(window) || imp.draw_canvas.has_active_text_popover() {
                        return glib::Propagation::Proceed;
                    }
                    if imp.draw_filters.is_active()
                        || imp.save.is_active()
                        || imp.is_saving.get()
                        || imp.filter_busy.get()
                    {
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
                    if has_visible_dialog(window) || imp.draw_canvas.has_active_text_popover() {
                        return glib::Propagation::Proceed;
                    }
                    if imp.draw_filters.is_active()
                        || imp.save.is_active()
                        || imp.is_saving.get()
                        || imp.filter_busy.get()
                    {
                        return glib::Propagation::Stop;
                    }
                    if imp.is_save_sensitive() {
                        let _ = window.activate_action("edit.save-copy", None);
                    }
                    glib::Propagation::Stop
                })),
            ));

            // Unified Escape handling:
            // 1. Close open MenuButton popovers (`draw_filters`, `save`) first.
            // 2. Let text input / canvas text popover / modal dialogs handle Escape.
            // 3. Otherwise clear active canvas selection if one exists.
            // 4. Otherwise trigger `cancel()` (with re-entrancy guard).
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
                    if imp.draw_filters.is_active() {
                        imp.draw_filters.popdown();
                        return glib::Propagation::Stop;
                    }
                    if imp.save.is_active() {
                        imp.save.popdown();
                        return glib::Propagation::Stop;
                    }
                    if focus_is_text_input(window) || has_visible_dialog(window) {
                        return glib::Propagation::Proceed;
                    }
                    if !imp.filter_busy.get()
                        && !imp.is_saving.get()
                        && imp.draw_canvas.has_selection()
                    {
                        imp.draw_canvas.clear_selection();
                        imp.update_draw_buttons();
                        return glib::Propagation::Stop;
                    }
                    if !imp.cancel_in_flight.get() {
                        imp.cancel();
                    }
                    glib::Propagation::Stop
                })),
            ));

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

            for (key, mods) in [
                (gdk::Key::Return, gdk::ModifierType::CONTROL_MASK),
                (
                    gdk::Key::x,
                    gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                ),
            ] {
                bind(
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
                (gdk::Key::p, DrawTool::Pencil),
                (gdk::Key::b, DrawTool::Brush),
                (gdk::Key::e, DrawTool::Eraser),
                (gdk::Key::h, DrawTool::Highlight),
                (gdk::Key::l, DrawTool::Line),
                (gdk::Key::a, DrawTool::Arrow),
                (gdk::Key::r, DrawTool::Rectangle),
                (gdk::Key::d, DrawTool::RoundedRectangle),
                (gdk::Key::o, DrawTool::Ellipse),
                (gdk::Key::t, DrawTool::Text),
                (gdk::Key::f, DrawTool::Bucket),
                (gdk::Key::i, DrawTool::Picker),
                (gdk::Key::s, DrawTool::Select),
                (gdk::Key::m, DrawTool::Move),
            ] {
                let canvas = canvas.clone();
                bind(
                    key,
                    gdk::ModifierType::NO_MODIFIER_MASK,
                    Box::new(move |window, _| {
                        canvas.set_tool(tool);
                        window.imp().sync_tool_buttons(tool);
                        glib::Propagation::Stop
                    }),
                );
            }

            for key in [gdk::Key::plus, gdk::Key::equal, gdk::Key::KP_Add] {
                let canvas = canvas.clone();
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(move |_, _| {
                        canvas.zoom_in();
                        glib::Propagation::Stop
                    }),
                );
            }

            for key in [gdk::Key::minus, gdk::Key::KP_Subtract] {
                let canvas = canvas.clone();
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(move |_, _| {
                        canvas.zoom_out();
                        glib::Propagation::Stop
                    }),
                );
            }

            for key in [gdk::Key::_0, gdk::Key::KP_0] {
                let canvas = canvas.clone();
                bind(
                    key,
                    gdk::ModifierType::CONTROL_MASK,
                    Box::new(move |_, _| {
                        canvas.zoom_reset();
                        glib::Propagation::Stop
                    }),
                );
            }

            drop(canvas);
        }

        fn select_recent_color(&self, index: usize) {
            let color = self.recent_colors.borrow().get(index).copied();
            let Some(color) = color else {
                return;
            };

            self.updating_color.set(true);
            self.draw_color.set_rgba(&color);
            self.draw_canvas.set_color(color);
            self.updating_color.set(false);
        }

        fn update_recent_swatches(&self) {
            let colors = self.recent_colors.borrow().clone();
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
        fn sync_tool_buttons(&self, tool: DrawTool) {
            for (button, candidate) in [
                (&self.tool_select, DrawTool::Select),
                (&self.tool_move, DrawTool::Move),
                (&self.tool_pencil, DrawTool::Pencil),
                (&self.tool_brush, DrawTool::Brush),
                (&self.tool_eraser, DrawTool::Eraser),
                (&self.tool_highlight, DrawTool::Highlight),
                (&self.tool_line, DrawTool::Line),
                (&self.tool_arrow, DrawTool::Arrow),
                (&self.tool_rectangle, DrawTool::Rectangle),
                (&self.tool_round_rect, DrawTool::RoundedRectangle),
                (&self.tool_ellipse, DrawTool::Ellipse),
                (&self.tool_text, DrawTool::Text),
                (&self.tool_bucket, DrawTool::Bucket),
                (&self.tool_picker, DrawTool::Picker),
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

        fn setup_draw(&self) {
            self.mode_stack.set_visible_child_name("draw");

            let tools = [
                (self.tool_select.clone(), DrawTool::Select),
                (self.tool_move.clone(), DrawTool::Move),
                (self.tool_pencil.clone(), DrawTool::Pencil),
                (self.tool_brush.clone(), DrawTool::Brush),
                (self.tool_eraser.clone(), DrawTool::Eraser),
                (self.tool_highlight.clone(), DrawTool::Highlight),
                (self.tool_line.clone(), DrawTool::Line),
                (self.tool_arrow.clone(), DrawTool::Arrow),
                (self.tool_rectangle.clone(), DrawTool::Rectangle),
                (self.tool_round_rect.clone(), DrawTool::RoundedRectangle),
                (self.tool_ellipse.clone(), DrawTool::Ellipse),
                (self.tool_text.clone(), DrawTool::Text),
                (self.tool_bucket.clone(), DrawTool::Bucket),
                (self.tool_picker.clone(), DrawTool::Picker),
            ];

            for (button, tool) in tools {
                if button.as_ptr() != self.tool_pencil.as_ptr() {
                    button.set_group(Some(&*self.tool_pencil));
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
                        }
                    }
                ));
            }

            let canvas = &self.draw_canvas;
            canvas.set_tool(DrawTool::Pencil);
            canvas.set_color(self.draw_color.rgba());
            canvas.set_line_width(self.draw_width.value());
            canvas.set_fill_shape(self.draw_fill.is_active());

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
                    .content_width(18)
                    .content_height(18)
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

                    let r = 3.0;
                    let w = width as f64;
                    let h = height as f64;
                    let rounded_rect = |cr: &cairo::Context| {
                        cr.new_sub_path();
                        cr.arc(w - r, r, r, -std::f64::consts::FRAC_PI_2, 0.0);
                        cr.arc(w - r, h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
                        cr.arc(r, h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
                        cr.arc(
                            r,
                            r,
                            r,
                            std::f64::consts::PI,
                            3.0 * std::f64::consts::FRAC_PI_2,
                        );
                        cr.close_path();
                    };

                    let _ = cr.save();
                    rounded_rect(cr);
                    cr.clip();

                    if color.alpha() < 0.999 {
                        let cell = 4.5;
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

                    rounded_rect(cr);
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
                    imp.draw_canvas.set_color(color);
                    imp.add_recent_color(color);
                }
            ));
            self.draw_width.connect_value_changed(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |spin| obj.imp().draw_canvas.set_line_width(spin.value())
            ));
            self.draw_fill.connect_toggled(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |button| obj.imp().draw_canvas.set_fill_shape(button.is_active())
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
            self.draw_rotate_ccw.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| {
                    let imp = obj.imp();
                    if imp.draw_canvas.rotate_90(false) {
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
                move |_| obj.imp().draw_canvas.zoom_out()
            ));
            self.zoom_fit_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().draw_canvas.zoom_reset()
            ));
            self.zoom_in_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = obj)]
                self.obj(),
                move |_| obj.imp().draw_canvas.zoom_in()
            ));

            let weak_obj = self.obj().downgrade();
            canvas.connect_local("zoom-changed", false, move |values| {
                if let Some(obj) = weak_obj.upgrade()
                    && let Some(level) = values.get(1).and_then(|v| v.get::<f64>().ok())
                {
                    let pct = (level * 100.0).round() as i32;
                    obj.imp().zoom_fit_btn.set_label(&format!("{pct}%"));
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
                    obj.imp().update_draw_buttons();
                    obj.imp().update_save_state(false);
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
                    let imp = obj.imp();
                    imp.updating_color.set(true);
                    imp.draw_color.set_rgba(&color);
                    imp.updating_color.set(false);
                    imp.add_recent_color(color);
                }
                None
            });

            self.draw_toolbar.set_visible(false);
            self.draw_statusbar.set_visible(false);
            self.update_draw_buttons();
        }

        /// Put the current drawing (or the selection when one exists) on the
        /// system clipboard as a PNG image.
        pub fn copy_to_clipboard(&self) {
            let Some(png) = self.draw_canvas.copy_selection() else {
                return;
            };

            let bytes = glib::Bytes::from_owned(png);
            if let Ok(texture) = gdk::Texture::from_bytes(&bytes) {
                let provider_texture = gdk::ContentProvider::for_value(&texture.to_value());
                let provider_bytes = gdk::ContentProvider::for_bytes("image/png", &bytes);
                let provider = gdk::ContentProvider::new_union(&[provider_texture, provider_bytes]);
                let _ = self.obj().clipboard().set_content(Some(&provider));
                self.obj().window_show_toast(
                    &gettext("Image copied to clipboard"),
                    adw::ToastPriority::Normal,
                );
            }
        }

        /// Cut the selection to the clipboard, clearing it from the canvas.
        fn cut_to_clipboard(&self) {
            let Some(png) = self.draw_canvas.cut_selection() else {
                return;
            };

            let bytes = glib::Bytes::from_owned(png);
            if let Ok(texture) = gdk::Texture::from_bytes(&bytes) {
                let provider_texture = gdk::ContentProvider::for_value(&texture.to_value());
                let provider_bytes = gdk::ContentProvider::for_bytes("image/png", &bytes);
                let provider = gdk::ContentProvider::new_union(&[provider_texture, provider_bytes]);
                let _ = self.obj().clipboard().set_content(Some(&provider));
                self.obj().window_show_toast(
                    &gettext("Image cut to clipboard"),
                    adw::ToastPriority::Normal,
                );
            }
            self.update_draw_buttons();
        }

        /// Paste the clipboard texture into the canvas, scaled down to fit when
        /// it is larger than the image.
        fn paste_from_clipboard(&self) {
            let clipboard = self.obj().clipboard();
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

                let bytes = texture.save_to_png_bytes();
                if !obj.imp().filter_busy.get()
                    && !obj.imp().is_saving.get()
                    && obj.imp().draw_canvas.paste_png(&bytes).is_ok()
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

            self.update_draw_buttons();
            self.update_save_state(true);
            let weak_obj = self.obj().downgrade();
            self.draw_canvas.apply_filter_async(filter, move |_applied| {
                if let Some(obj) = weak_obj.upgrade() {
                    let imp = obj.imp();
                    imp.filter_busy.set(false);
                    imp.update_draw_buttons();
                    imp.update_save_state(false);
                }
            });
        }

        fn setup_filters(&self) {
            let canvas = &self.draw_canvas;

            for filter in canvas.available_filters() {
                let label = gtk::Label::builder()
                    .label(filter.label())
                    .xalign(0.)
                    .build();
                let button = gtk::Button::builder()
                    .child(&label)
                    .has_frame(false)
                    .build();
                let row = gtk::ListBoxRow::new();
                row.set_child(Some(&button));
                row.set_activatable(false);
                self.filter_list.append(&row);

                let weak_obj = self.obj().downgrade();
                button.connect_clicked(move |_| {
                    if let Some(obj) = weak_obj.upgrade() {
                        obj.imp().apply_filter(filter);
                        obj.imp().draw_filters.popdown();
                    }
                });
            }
        }

        /// The editor now always opens in drawing mode. Cropping is folded into
        /// the drawing canvas, so there is no mode switch left to drive.
        fn start_drawing(&self) {
            self.mode_stack.set_visible_child_name("draw");
            self.draw_toolbar.set_visible(true);
            self.draw_statusbar.set_visible(true);
            self.ensure_draw_loaded();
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
                        && !err.is_cancelled()
                        && !cancellable.is_cancelled()
                    {
                        tracing::warn!("Failed to load image for drawing: {err}");
                        obj.window_show_error(
                            &gettext("Failed to open the image for drawing."),
                            &format!("Failed to load the image for drawing:\n\n{err}"),
                            ErrorType::Loader,
                        );
                    }
                    if imp.load_cancellable.borrow().as_ref() == Some(&cancellable) {
                        let _ = imp.load_cancellable.take();
                        imp.draw_loading.set(false);
                        imp.update_draw_buttons();
                    }
                }
            ));
        }

        pub(super) fn update_draw_buttons(&self) {
            let has_image = self.draw_canvas.has_image();
            let has_selection = self.draw_canvas.has_selection();
            let busy = self.filter_busy.get() || self.is_saving.get();
            let tool = self.draw_canvas.tool();

            for button in [
                &self.tool_select,
                &self.tool_move,
                &self.tool_pencil,
                &self.tool_brush,
                &self.tool_eraser,
                &self.tool_highlight,
                &self.tool_line,
                &self.tool_arrow,
                &self.tool_rectangle,
                &self.tool_round_rect,
                &self.tool_ellipse,
                &self.tool_text,
                &self.tool_bucket,
                &self.tool_picker,
            ] {
                button.set_sensitive(has_image && !busy);
            }

            self.draw_undo.set_sensitive(!busy && self.draw_canvas.can_undo());
            self.draw_redo.set_sensitive(!busy && self.draw_canvas.can_redo());
            self.draw_copy.set_sensitive(has_image && !busy);
            self.draw_cut
                .set_sensitive(has_image && !busy && has_selection);
            self.draw_paste.set_sensitive(has_image && !busy);
            self.draw_filters.set_sensitive(has_image && !busy);
            self.draw_clear.set_sensitive(has_image && !busy);
            self.draw_crop
                .set_sensitive(has_image && !busy && has_selection);
            self.draw_rotate_ccw.set_sensitive(has_image && !busy);
            self.draw_rotate_cw.set_sensitive(has_image && !busy);
            self.draw_flip_h.set_sensitive(has_image && !busy);
            self.draw_flip_v.set_sensitive(has_image && !busy);
            self.draw_color.set_sensitive(has_image && !busy);
            self.recent_color_1.set_sensitive(has_image && !busy);
            self.recent_color_2.set_sensitive(has_image && !busy);
            self.recent_color_3.set_sensitive(has_image && !busy);
            self.draw_width
                .set_sensitive(!busy && has_image && tool_uses_line_width(tool));
            self.draw_fill.set_sensitive(
                !busy
                    && has_image
                    && matches!(
                        tool,
                        DrawTool::Rectangle | DrawTool::RoundedRectangle | DrawTool::Ellipse
                    ),
            );
            self.zoom_out_btn.set_sensitive(has_image && !busy);
            self.zoom_fit_btn.set_sensitive(has_image && !busy);
            self.zoom_in_btn.set_sensitive(has_image && !busy);
            self.draw_canvas.set_sensitive(!busy);

            self.filter_scope_label.set_label(&if has_selection {
                gettext("Apply to Selection")
            } else {
                gettext("Apply to Entire Image")
            });
        }

        async fn save_draw(&self, new_file: &gio::File, cancellable: gio::Cancellable) -> bool {
            let obj = self.obj();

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
                convert_cairo_bgra_pixels(&data, w, h, s, opaque_white)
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

            let (pixel_density, key_value) = {
                let orig_img = obj.original_image();
                let metadata = orig_img.metadata();
                let pixel_density = metadata.pixel_density();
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
            self.draw_filters.popdown();
            self.save.popdown();

            if let Some(cancellable) = self.save_cancellable.replace(None) {
                cancellable.cancel();
            }

            if self.is_saving.get() {
                return;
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
                        obj.window_inspect(|w| w.show_specific_image(saved_file));
                    } else {
                        obj.window_inspect(|w| w.show_image());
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
                            obj.window_inspect(|w| w.show_specific_image(new_file.clone()));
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
                obj.window_inspect(|w| w.show_specific_image(original_file.clone()));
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
        glib::Object::builder()
            .property("original_image", image)
            .build()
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
