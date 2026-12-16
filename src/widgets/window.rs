// Copyright (c) 2024-2026 Sophie Herold
// Copyright (c) 2026 Abhinandan Thakur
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

use std::ops::Deref;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gio::glib::VariantTy;
use gtk::CompositeTemplate;
use strum::IntoEnumIterator;

use super::LpErrorDetails;
use crate::application::LpApplication;
use crate::config;
use crate::deps::*;
use crate::util::gettext::*;
use crate::util::{Direction, ErrorType};
use crate::widgets::{LpEditWindow, LpImageView, LpImageWindow};

/// Show window after X milliseconds even if image dimensions are not known yet
const SHOW_WINDOW_AFTER: u64 = 2000;

/// Window size used on first start, before the user has resized the window.
const DEFAULT_WINDOW_WIDTH: i32 = 1000;
const DEFAULT_WINDOW_HEIGHT: i32 = 700;

/// Smallest window we will restore into. Below this the header bar and the
/// overlay controls stop being usable.
const MIN_WINDOW_WIDTH: i32 = 320;
const MIN_WINDOW_HEIGHT: i32 = 240;

/// Room kept free around the window so its title bar stays grabbable and it
/// never sits flush against a screen edge.
const WINDOW_FIT_MARGIN: i32 = 80;

/// Clamp a restored window size so it can never produce an unreasonable window.
///
/// The saved size comes from gsettings, whose `window-width` / `window-height`
/// keys have a lower bound of -1 and **no upper bound**, and the same dconf key
/// is shared with other builds of this application. So the stored value may be
/// unset (-1), absurdly large (written on a bigger monitor), or tiny.
///
/// # Why there is no image parameter
///
/// The signature deliberately takes only the saved size and the monitor size. It
/// has **no access to the opened image**, which is what structurally guarantees
/// this application can never derive its window size from the image: there is no
/// value for an image-derived size to enter through. Sizing the window to the
/// picture is a decision that cannot be expressed here at all.
///
/// `monitor` is the monitor's **full geometry** in the same (application) pixel
/// space as `saved`. GDK 4 has no work-area and no primary-monitor accessor
/// (both were GDK 3 APIs), so panels and docks are accounted for by the
/// [`WINDOW_FIT_MARGIN`] inset rather than by subtracting them from the monitor
/// rectangle. Clamping is per axis, so a monitor narrower than
/// [`MIN_WINDOW_WIDTH`] still yields a usable, on-screen window instead of an
/// impossible size.
///
/// [`WINDOW_FIT_MARGIN`] also keeps the window from sitting flush against a
/// screen edge, where its resize handles would be hard to grab.
///
/// # An unknown monitor is not a reason to discard the saved size
///
/// `(0, 0)` (or any non-positive area) means "we do not know the monitor". In
/// that case the saved size is returned **unchanged**: it is a persisted user
/// preference, and forgetting it because a monitor could not be determined would
/// be a worse outcome than restoring it unclamped. The clamp is a safety net, not
/// a precondition — it simply cannot be applied without a reference area. This
/// distinction matters because the window is restored from `constructed()`, which
/// runs before the window has a surface (so before it has a monitor).
pub(crate) fn fit_window_size(saved: (i32, i32), monitor: (i32, i32)) -> (i32, i32) {
    let (saved_w, saved_h) = saved;
    let default = (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);

    // Unset: the gsettings default is -1. This is the only case that falls back
    // to the defaults.
    if saved_w <= 1 || saved_h <= 1 {
        return default;
    }

    // Monitor unknown: preserve what the user chose. Deliberately NOT the same
    // branch as "unset" above — conflating the two silently threw away every
    // saved size on launch, because `constructed()` has no surface yet.
    if monitor.0 <= 0 || monitor.1 <= 0 {
        return (saved_w, saved_h);
    }

    // Leave room for the title bar / panel. `max(1)` keeps this sane on a monitor
    // smaller than the margin, where the subtraction would go non-positive.
    let ceiling_w = (monitor.0 - WINDOW_FIT_MARGIN).max(1);
    let ceiling_h = (monitor.1 - WINDOW_FIT_MARGIN).max(1);

    // The floor must never exceed what the monitor can show, otherwise a small
    // screen would get a window larger than itself. Where the two conflict the
    // monitor wins, because an on-screen window beats a theoretical minimum.
    let floor_w = MIN_WINDOW_WIDTH.min(ceiling_w);
    let floor_h = MIN_WINDOW_HEIGHT.min(ceiling_h);

    (
        saved_w.clamp(floor_w, ceiling_w),
        saved_h.clamp(floor_h, ceiling_h),
    )
}

/// Whether `current` should be written back to gsettings as the user's preference.
///
/// `applied` is the size this code forced via [`fit_window_size`] (clamp and/or
/// sidebar bump). If the window still has exactly that size, the user never
/// resized it, so the value on screen is OUR compromise for this screen — not
/// their preference — and persisting it would overwrite a perfectly good saved
/// size with a permanently degraded one.
///
/// As soon as the user resizes, `current` differs from `applied`, this returns
/// `true`, and their real choice is stored again. That makes the guard
/// self-clearing: no signal needs to be connected, and nothing has to be reset.
fn should_persist(current: (i32, i32), applied: Option<(i32, i32)>) -> bool {
    applied != Some(current)
}

/// The marker to record for a restore that imposed `imposed` over `saved`.
///
/// Invariant: the result is `Some` **if and only if** the imposed size deviates
/// from what the user saved — i.e. we clamped it or bumped it for the sidebar.
/// `Some` means "we imposed a compromise; do not treat the current size as a user
/// choice".
///
/// The converse matters just as much: a pass-through restore (saved 777x555,
/// imposed 777x555) records `None`. Otherwise the window would carry the marker
/// for a size the user genuinely chose, and if they later resized back to exactly
/// that size their deliberate action would be mistaken for our compromise and
/// silently not persisted.
fn applied_marker(imposed: (i32, i32), saved: (i32, i32)) -> Option<(i32, i32)> {
    (imposed != saved).then_some(imposed)
}

mod imp {
    use std::cell::{Cell, RefCell};

    use super::*;

    // To use composite templates, you need
    // to use derive macro. Derive macros generate
    // code to e.g. implement a trait on something.
    // In this case, code is generated for Debug output
    // and to handle binding the template children.
    //
    // For this derive macro, you need to have
    // `use gtk::CompositeTemplate` in your code.
    //
    // Because all of our member fields implement the
    // `Default` trait, we can use `#[derive(Default)]`.
    // If some member fields did not implement default,
    // we'd need to have a `new()` function in the
    // `impl ObjectSubclass for $TYPE` section.
    #[derive(Default, Debug, CompositeTemplate, glib::Properties)]
    #[template(file = "window.ui")]
    #[properties(wrapper_type=super::LpWindow)]
    pub struct LpWindow {
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) stack: TemplateChild<adw::ViewStack>,

        #[template_child]
        pub(super) image_window: TemplateChild<LpImageWindow>,
        #[template_child]
        pub(super) edit_window_child: TemplateChild<adw::Bin>,

        #[property(get, set)]
        layout_name: RefCell<String>,
        #[property(get, set)]
        not_fullscreened: Cell<bool>,

        /// Pending timeout that saves the window size after the user stops resizing.
        size_save_timeout: RefCell<Option<glib::SourceId>>,
        /// Pending timeout that presents the window if image dimensions arrive slowly.
        show_window_timeout: RefCell<Option<glib::SourceId>>,
        /// Guards `close_request()` against re-entrant invocations while a save
        /// confirmation dialog is open.
        close_in_flight: Cell<bool>,
        /// The default size *this code* applied from the saved values, clamp and
        /// sidebar bump included.
        ///
        /// `save_window_size()` must never write a clamp result back into
        /// gsettings: doing so would silently replace the user's real preference
        /// (say 4000x3000 saved on a 4K monitor) with a down-clamped value the
        /// moment they close the window on a smaller screen, and they could never
        /// get the original back. Recording what we applied makes the guard
        /// self-clearing: the very next user resize changes the current size, the
        /// comparison stops matching, and the real preference is saved again.
        pub(super) applied_default_size: Cell<Option<(i32, i32)>>,
        /// One-shot `current-page` listener waiting for Save navigation to apply Edit's view.
        pub(super) pending_return_page_handler: RefCell<Option<glib::SignalHandlerId>>,
    }

    impl LpWindow {
        /// The monitor size to fit a restored window against, in application pixels.
        ///
        /// Detection is a fallback chain because `resize_default()` runs from
        /// `constructed()`, which executes BEFORE the window is realised.
        ///
        /// Note on the GDK4 API: `gdk_monitor_get_workarea()` and
        /// `gdk_monitor_is_primary()` do not exist in GDK 4 (both were GDK 3). So
        /// `geometry()` is the only rectangle available — the margin in
        /// [`fit_window_size`] is what keeps us clear of panels and edges — and
        /// "primary" has to be approximated. Picking the LARGEST monitor is that
        /// approximation: on a multi-monitor setup the small secondary is exactly
        /// the case that used to squash a legitimate saved size onto the wrong
        /// screen, so size is a better proxy for "the main screen" than list order.
        pub(super) fn monitor_fit_area(&self) -> (i32, i32) {
            let Some(display) = gdk::Display::default() else {
                return (0, 0);
            };

            // Preferred: the monitor the window is actually on.
            let own = self
                .obj()
                .native()
                .and_then(|native| native.surface())
                .and_then(|surface| display.monitor_at_surface(&surface));

            let chosen = own.or_else(|| {
                // Measured: inside `constructed()` `native()` exists but
                // `native().surface()` is None, so this branch is the one that
                // actually runs at launch.
                display
                    .monitors()
                    .iter::<glib::Object>()
                    .flatten()
                    .filter_map(|item| item.downcast::<gdk::Monitor>().ok())
                    .max_by_key(|monitor| {
                        let geo = monitor.geometry();
                        i64::from(geo.width()) * i64::from(geo.height())
                    })
            });

            chosen
                .map(|monitor| {
                    let geo = monitor.geometry();
                    (geo.width(), geo.height())
                })
                // Nothing at all: `(0, 0)` tells `fit_window_size` the monitor is
                // unknown, and it then preserves the saved size unclamped.
                .unwrap_or((0, 0))
        }
    }
    #[glib::object_subclass]
    impl ObjectSubclass for LpWindow {
        const NAME: &'static str = "LpWindow";
        type Type = super::LpWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);

            WindowAction::init_actions_and_bindings(klass);

            ActionPartGlobal::init_actions_and_bindings(klass);

            // Don't use an action since we want to control propagation
            klass.add_binding(gdk::Key::c, gdk::ModifierType::CONTROL_MASK, |window| {
                let image_window = window.image_window();
                if window.visible_dialog().is_some()
                    || !image_window.is_mapped()
                    || !image_window.is_showing_image()
                {
                    return glib::Propagation::Proceed;
                }

                let mut widget = GtkWindowExt::focus(window);
                while let Some(current) = widget {
                    if current.is::<gtk::Editable>()
                        || current.is::<gtk::TextView>()
                        || current
                            .downcast_ref::<gtk::Label>()
                            .is_some_and(|label| label.selection_bounds().is_some())
                    {
                        // Pass on to normal copy handler to copy selected text/metadata
                        return glib::Propagation::Proceed;
                    }
                    widget = current.parent();
                }

                image_window.copy_image();
                glib::Propagation::Stop
            });

            // Only add shortcut since action is created by libadwaita
            klass.add_binding_action(
                gdk::Key::question,
                gdk::ModifierType::CONTROL_MASK,
                "app.shortcuts",
            );
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for LpWindow {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            if config::APP_ID.ends_with(".Devel") {
                obj.add_css_class("devel");
            }

            // Limit effect of modal dialogs to this window
            // and keeps the others usable
            gtk::WindowGroup::new().add_window(&*obj);

            obj.connect_close_request(|win| {
                win.imp().close_request();
                glib::Propagation::Stop
            });

            let show_timeout = glib::timeout_add_local_once(
                std::time::Duration::from_millis(SHOW_WINDOW_AFTER),
                glib::clone!(
                    #[weak]
                    obj,
                    move || {
                        obj.imp().show_window_timeout.take();
                        if !obj.is_visible() {
                            tracing::debug!("Showing window after timeout");
                            obj.present()
                        }
                    }
                ),
            );
            self.show_window_timeout.replace(Some(show_timeout));

            obj.resize_default();

            if LpApplication::default()
                .settings()
                .boolean("window-maximized")
            {
                obj.maximize();
            }

            obj.connect_default_width_notify(|win| win.imp().schedule_save_window_size());
            obj.connect_default_height_notify(|win| win.imp().schedule_save_window_size());
            obj.connect_maximized_notify(|win| win.imp().schedule_save_window_size());
        }

        fn dispose(&self) {
            self.obj().clear_pending_return_watcher();
            if let Some(source) = self.show_window_timeout.take() {
                source.remove();
            }
            if let Some(source) = self.size_save_timeout.take() {
                source.remove();
            }
        }
    }

    impl WidgetImpl for LpWindow {}
    impl WindowImpl for LpWindow {}
    impl ApplicationWindowImpl for LpWindow {}
    impl AdwApplicationWindowImpl for LpWindow {}

    impl LpWindow {
        pub fn schedule_save_window_size(&self) {
            if self.close_in_flight.get() {
                return;
            }

            if let Some(source) = self.size_save_timeout.take() {
                source.remove();
            }

            let obj = self.obj().downgrade();
            let source = glib::timeout_add_local_once(
                std::time::Duration::from_millis(500),
                move || {
                    if let Some(window) = obj.upgrade() {
                        window.imp().size_save_timeout.take();
                        window.save_window_size();
                    }
                },
            );
            self.size_save_timeout.replace(Some(source));
        }

        pub fn close_request(&self) {
            if self.close_in_flight.replace(true) {
                return;
            }

            if let Some(source) = self.size_save_timeout.take() {
                source.remove();
            }

            let obj = self.obj().to_owned();
            obj.save_window_size();
            glib::MainContext::default().spawn_local(async move {
                if let Some(edit_window) = obj.edit_window() {
                    if matches!(edit_window.ensure_saved().await, glib::Propagation::Proceed) {
                        obj.destroy();
                    } else {
                        obj.imp().close_in_flight.set(false);
                    }
                } else {
                    // Without editing window, we can always close
                    obj.destroy();
                }
            });
        }
    }
}

glib::wrapper! {
    pub struct LpWindow(ObjectSubclass<imp::LpWindow>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow,
        @implements gio::ActionMap, gio::ActionGroup, gtk::Native, gtk::Root, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

impl LpWindow {
    pub fn new<A: IsA<gtk::Application>>(app: &A) -> Self {
        glib::Object::builder().property("application", app).build()
    }

    pub fn toggle_fullscreen(&self, fullscreen: bool) {
        self.set_fullscreened(fullscreen);
    }

    pub fn edit_window(&self) -> Option<LpEditWindow> {
        self.imp()
            .edit_window_child
            .child()
            .and_then(|w| w.downcast::<LpEditWindow>().ok())
    }

    /// Apply the last saved window size.
    ///
    /// Unlike the previous behavior, the window is not sized to the image's
    /// natural size. It opens with the size the user last chose, so resizing
    /// behaves like a regular desktop image viewer. The saved value is passed
    /// through [`fit_window_size`] first, so a poisoned or out-of-range value
    /// (another build of this app shares the same dconf key and may have stored
    /// an image-derived size) can never produce an unreasonable window.
    pub fn resize_default(&self) {
        let settings = LpApplication::default().settings();
        let saved_width = settings.int("window-width");
        let saved_height = settings.int("window-height");
        let has_saved_size = saved_width > 1 && saved_height > 1;

        let monitor_size = self.imp().monitor_fit_area();

        let (mut width, height) = fit_window_size((saved_width, saved_height), monitor_size);

        // Same ceiling `fit_window_size` used, needed again for the bump below.
        let ceiling_w = if monitor_size.0 > 0 {
            (monitor_size.0 - WINDOW_FIT_MARGIN).max(1)
        } else {
            i32::MAX
        };

        // Keep the properties sidebar out of the overlay/bottom-sheet mode on
        // first run, when no window size has been saved yet.
        //
        // This bump runs AFTER the clamp on purpose: widening to fit the sidebar
        // is the one intentional exception to the restored width. It is re-clamped
        // to the same ceiling, though — a bump that does not fit the screen is
        // worse than showing the sidebar as a bottom sheet, which is the mode the
        // window falls into when it is narrower than the breakpoint. So the bump
        // yields to the monitor.
        if !has_saved_size {
            let shows_properties = settings.boolean("show-properties")
                || self.image_window().properties_button().is_active();

            // Has to stay in sync with the narrow breakpoint condition in `window.ui`
            let min_width_for_overlay =
                adw::LengthUnit::Sp.to_px(590., Some(&self.settings())).ceil() as i32;

            if shows_properties && width <= min_width_for_overlay {
                // Avoid overlaying bottom sheet being triggered for the image properties by
                // using a window wide enough to allow for a sidebar
                width = min_width_for_overlay.saturating_add(1).min(ceiling_w);
            }
        }

        // Remember what we imposed so `save_window_size()` can tell our own
        // compromise apart from a size the user actually chose. Without this the
        // clamp result would be persisted on the next normal close and the saved
        // preference would be destroyed permanently.
        //
        // Recorded only when we deviated from the saved values. On a pass-through
        // restore there is nothing to protect: leaving the marker clear means a
        // later deliberate resize back to this exact size is still persisted.
        self.imp()
            .applied_default_size
            .set(applied_marker((width, height), (saved_width, saved_height)));

        self.set_default_size(width, height);
    }

    /// Persist the current window size so the next window opens with it.
    pub fn save_window_size(&self) {
        let settings = LpApplication::default().settings();
        let maximized = self.is_maximized();

        if settings.boolean("window-maximized") != maximized
            && let Err(err) = settings.set_boolean("window-maximized", maximized)
        {
            tracing::warn!("Failed to save window maximized state: {}", err);
        }

        if maximized || self.is_fullscreen() {
            return;
        }

        let (mut width, mut height) = self.default_size();
        if width <= 0 || height <= 0 {
            width = self.width();
            height = self.height();
        }

        // Never persist our own clamp/sidebar compromise as if it were the user's
        // preference. If the window still has exactly the size `resize_default`
        // imposed, nothing was resized, so the saved value is left untouched and
        // survives for a bigger screen. A real resize changes this size, the guard
        // stops matching, and the new size is saved from then on.
        let applied = self.imp().applied_default_size.get();
        if !should_persist((width, height), applied) {
            return;
        }

        if width > 1 && height > 1 {
            if settings.int("window-width") != width
                && let Err(err) = settings.set_int("window-width", width)
            {
                tracing::warn!("Failed to save window width: {}", err);
            }
            if settings.int("window-height") != height
                && let Err(err) = settings.set_int("window-height", height)
            {
                tracing::warn!("Failed to save window height: {}", err);
            }
        }
    }

    pub fn add_toast(&self, toast: adw::Toast) {
        self.imp().toast_overlay.add_toast(toast);
    }

    pub fn show_toast(&self, text: &str, priority: adw::ToastPriority) {
        let toast = adw::Toast::new(text);
        toast.set_priority(priority);

        self.add_toast(toast);
    }

    pub fn show_error(&self, stub: &str, details: &str, type_: ErrorType) {
        let action = match type_ {
            ErrorType::General => WindowAction::ShowError,
            ErrorType::Loader => WindowAction::ShowLoaderError,
        };

        let toast = adw::Toast::builder()
            .title(stub)
            .priority(adw::ToastPriority::High)
            .button_label(gettext("Show Details"))
            .action_name(action.to_string())
            .action_target(&details.to_variant())
            .build();

        self.add_toast(toast);
    }

    pub fn show_error_details(&self, details: &str) {
        LpErrorDetails::new(self, details, ErrorType::General);
    }

    pub fn show_loader_error_details(&self, details: &str) {
        LpErrorDetails::new(self, details, ErrorType::Loader);
    }

    pub async fn show_about(&self) {
        let about = crate::about::dialog().await;
        tracing::debug!("Showing about dialog");
        about.present(Some(self));
    }

    fn clear_pending_return_watcher(&self) {
        if let Some(handler_id) = self.imp().pending_return_page_handler.take() {
            self.image_view().disconnect(handler_id);
        }
    }

    pub fn show_image(&self) {
        self.clear_pending_return_watcher();
        self.imp()
            .stack
            .set_visible_child(&*self.imp().image_window);
        self.imp().edit_window_child.set_child(gtk::Widget::NONE);
    }

    pub fn show_specific_image(&self, file: gio::File) {
        self.show_specific_image_with_view(file, None, None);
    }

    pub fn show_specific_image_with_view(
        &self,
        file: gio::File,
        return_view: Option<crate::widgets::image::ViewTransformSnapshot>,
        expected_dims: Option<(i32, i32)>,
    ) {
        tracing::debug!("Showing specific image: {}", file.uri());
        self.image_view().set_images_from_files(vec![file.clone()]);
        self.show_image();
        let Some(view) = return_view else {
            return;
        };
        let image_view = self.image_view();
        if let Some(image) = image_view.current_image()
            && image.file().is_some_and(|f| f.equal(&file))
        {
            image.apply_edit_view_transform_with_dims(view, expected_dims);
            return;
        }
        let window_weak = self.downgrade();
        let target_file = file;
        let handler_id = image_view.connect_current_page_notify(move |iv| {
            if let Some(image) = iv.current_image()
                && image.file().is_some_and(|f| f.equal(&target_file))
            {
                image.apply_edit_view_transform_with_dims(view, expected_dims);
                if let Some(win) = window_weak.upgrade() {
                    win.clear_pending_return_watcher();
                }
            }
        });
        self.imp()
            .pending_return_page_handler
            .replace(Some(handler_id));
    }

    pub fn show_edit(&self) {
        if let Some(image) = self.image_view().current_image() {
            if !image.editable() {
                tracing::warn!("Attempted to open editor for non-editable image");
                self.show_toast(
                    &gettext("This image format cannot be edited"),
                    adw::ToastPriority::High,
                );
                return;
            }
            let edit_child = &*self.imp().edit_window_child;

            edit_child.set_child(Some(&LpEditWindow::new(image)));
            self.imp().stack.set_visible_child(edit_child);
            self.set_fullscreened(false);
        } else {
            tracing::error!("Can't open image editor since no current image exists");
            self.show_toast(&gettext("No image to edit"), adw::ToastPriority::High);
        }
    }

    pub fn image_view(&self) -> LpImageView {
        self.imp().image_window.image_view()
    }

    pub fn image_window(&self) -> LpImageWindow {
        self.imp().image_window.clone()
    }
}

/// Actions that need some global accels
///
/// The app level accels are needed for arrow key bindings. Because the arrow
/// keys are usually used for widget navigation, it's not possible to overwrite
/// them on key-binding level.
///
/// These have to be registered at window level to be callable from
/// GtkApplication.
#[derive(strum::Display, strum::AsRefStr, strum::EnumIter)]
pub enum ActionPartGlobal {
    #[strum(to_string = "win.image-left-instant")]
    ImageLeftInstant,
    #[strum(to_string = "win.image-right-instant")]
    ImageRightInstant,
    // Pan
    #[strum(to_string = "win.pan-up")]
    PanUp,
    #[strum(to_string = "win.pan-right")]
    PanRight,
    #[strum(to_string = "win.pan-down")]
    PanDown,
    #[strum(to_string = "win.pan-left")]
    PanLeft,
}

impl Deref for ActionPartGlobal {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

impl ActionPartGlobal {
    pub fn add_accels(application: &gtk::Application) {
        for action in Self::iter() {
            match action {
                Self::ImageRightInstant => {
                    application.set_accels_for_action(&action, &["Right", "Page_Up"])
                }
                Self::ImageLeftInstant => {
                    application.set_accels_for_action(&action, &["Left", "Page_Down"])
                }
                Self::PanUp => application.set_accels_for_action(&action, &["<Ctrl>Up"]),
                Self::PanRight => application.set_accels_for_action(&action, &["<Ctrl>Right"]),
                Self::PanDown => application.set_accels_for_action(&action, &["<Ctrl>Down"]),
                Self::PanLeft => application.set_accels_for_action(&action, &["<Ctrl>Left"]),
            }
        }
    }

    pub fn remove_accels(application: &gtk::Application) {
        for action in Self::iter() {
            application.set_accels_for_action(&action, &[]);
        }
    }

    pub fn init_actions_and_bindings(klass: &mut <imp::LpWindow as ObjectSubclass>::Class) {
        for action in Self::iter() {
            match action {
                ActionPartGlobal::ImageLeftInstant => {
                    klass.install_action(&action, None, move |win, _, _| {
                        if !win.image_window().is_mapped() || win.visible_dialog().is_some() {
                            return;
                        }
                        if win.direction() == gtk::TextDirection::Rtl {
                            win.image_view().navigate(Direction::Forward, false);
                        } else {
                            win.image_view().navigate(Direction::Back, false);
                        }
                    });
                }

                ActionPartGlobal::ImageRightInstant => {
                    klass.install_action(&action, None, move |win, _, _| {
                        if !win.image_window().is_mapped() || win.visible_dialog().is_some() {
                            return;
                        }
                        if win.direction() == gtk::TextDirection::Rtl {
                            win.image_view().navigate(Direction::Back, false);
                        } else {
                            win.image_view().navigate(Direction::Forward, false);
                        }
                    });
                }

                // Pan
                ActionPartGlobal::PanUp => {
                    klass.install_action(&action, None, move |win, _, _| {
                        if !win.image_window().is_mapped() || win.visible_dialog().is_some() {
                            return;
                        }
                        win.image_window().pan(&gtk::PanDirection::Up);
                    });
                }
                ActionPartGlobal::PanRight => {
                    klass.install_action(&action, None, move |win, _, _| {
                        if !win.image_window().is_mapped() || win.visible_dialog().is_some() {
                            return;
                        }
                        win.image_window().pan(&gtk::PanDirection::Right);
                    });
                }
                ActionPartGlobal::PanDown => {
                    klass.install_action(&action, None, move |win, _, _| {
                        if !win.image_window().is_mapped() || win.visible_dialog().is_some() {
                            return;
                        }
                        win.image_window().pan(&gtk::PanDirection::Down);
                    });
                }
                ActionPartGlobal::PanLeft => {
                    klass.install_action(&action, None, move |win, _, _| {
                        if !win.image_window().is_mapped() || win.visible_dialog().is_some() {
                            return;
                        }
                        win.image_window().pan(&gtk::PanDirection::Left);
                    });
                }
            }
        }
    }
}

#[derive(strum::Display, strum::AsRefStr, strum::EnumIter)]
enum WindowAction {
    #[strum(to_string = "win.show-error")]
    ShowError,
    #[strum(to_string = "win.show-loader-error")]
    ShowLoaderError,
}

impl Deref for WindowAction {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

impl WindowAction {
    pub fn init_actions_and_bindings(klass: &mut <imp::LpWindow as ObjectSubclass>::Class) {
        for action in Self::iter() {
            match action {
                Self::ShowError => {
                    klass.install_action(
                        &action,
                        Some(VariantTy::STRING),
                        move |win, _, variant| {
                            if let Some(message) = variant.and_then(String::from_variant) {
                                win.show_error_details(&message);
                            }
                        },
                    );
                }
                Self::ShowLoaderError => {
                    klass.install_action(
                        &action,
                        Some(VariantTy::STRING),
                        move |win, _, variant| {
                            if let Some(message) = variant.and_then(String::from_variant) {
                                win.show_loader_error_details(&message);
                            }
                        },
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A typical desktop monitor.
    const MONITOR: (i32, i32) = (1920, 1080);

    #[test]
    fn unset_saved_size_gives_defaults() {
        assert_eq!(fit_window_size((-1, -1), MONITOR), (1000, 700));
        // A zero or one-pixel axis counts as unset too, not as a 1px window.
        assert_eq!(fit_window_size((0, 1), MONITOR), (1000, 700));
    }

    #[test]
    fn absurd_size_is_clamped_within_monitor() {
        let (w, h) = fit_window_size((4000, 3000), MONITOR);
        assert!(w < 1920, "width {w} must fit inside the monitor");
        assert!(h < 1080, "height {h} must fit inside the monitor");
        assert_eq!(
            (w, h),
            (1920 - WINDOW_FIT_MARGIN, 1080 - WINDOW_FIT_MARGIN),
            "an oversized value clamps to the monitor ceiling"
        );
    }

    #[test]
    fn tiny_size_gets_the_floor() {
        assert_eq!(
            fit_window_size((10, 10), MONITOR),
            (MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
        );
    }

    #[test]
    fn in_range_size_passes_through_unchanged() {
        assert_eq!(fit_window_size((777, 555), MONITOR), (777, 555));
    }

    #[test]
    fn monitor_smaller_than_floor_still_yields_an_on_screen_window() {
        // The floor must not exceed what a small screen can show.
        let (w, h) = fit_window_size((777, 555), (300, 200));
        assert_eq!(w, 300 - WINDOW_FIT_MARGIN);
        assert_eq!(h, 200 - WINDOW_FIT_MARGIN);
        assert!(w > 0 && h > 0, "never a zero or negative window");
    }

    #[test]
    fn applied_marker_is_some_only_when_we_deviated_from_the_saved_value() {
        // Pass-through restore: nothing was imposed, so no marker. Otherwise a
        // later resize back to this exact size would be ignored.
        assert_eq!(applied_marker((777, 555), (777, 555)), None);
        // Clamped: the marker protects the saved preference from being overwritten.
        assert_eq!(
            applied_marker((1840, 1000), (4000, 3000)),
            Some((1840, 1000))
        );
        // Sidebar bump alone also counts as a deviation.
        assert_eq!(applied_marker((591, 700), (500, 700)), Some((591, 700)));
    }

    #[test]
    fn clamped_size_is_never_persisted_over_the_saved_preference() {
        // The window still has the size we imposed: the user never resized, so
        // writing it back would destroy a saved 4000x3000 permanently.
        assert!(!should_persist((1840, 1000), Some((1840, 1000))));
    }

    #[test]
    fn a_user_resize_is_persisted() {
        // Any size that differs from what we imposed came from the user.
        assert!(should_persist((1400, 950), Some((1840, 1000))));
        // And when we never imposed anything, always persist.
        assert!(should_persist((1400, 950), None));
    }

    #[test]
    fn unknown_monitor_preserves_a_valid_saved_size() {
        // REGRESSION GUARD. `resize_default` runs from `constructed()`, which has no
        // surface and therefore no monitor. If an unknown monitor fell back to the
        // defaults, every launch would silently throw away the user's saved size.
        assert_eq!(fit_window_size((777, 555), (0, 0)), (777, 555));
    }

    #[test]
    fn unknown_monitor_passes_an_oversized_value_through_unclamped() {
        // An unknown monitor means no clamp is possible: there is no reference area
        // to clamp against. The value is passed through deliberately rather than
        // replaced by the defaults, and it gets clamped on the next launch, once a
        // monitor IS known (the fallback chain in `resize_default` normally finds
        // one, so this is the last resort).
        assert_eq!(fit_window_size((4000, 3000), (0, 0)), (4000, 3000));
    }
}
