// Copyright (c) 2021 Christopher Davis
// Copyright (c) 2022-2026 Sophie Herold
// Copyright (c) 2023 Lubosz Sarnecki
// Copyright (c) 2024 kramo
// Copyright (c) 2024 Maximiliano Sandoval
// Copyright (c) 2025 pieterd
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

//! A widget that shows images and handles control inputs
//!
//! This widget handles showing the right section of the image
//! with a spicfic zoom level and rotation. It also handles control
//! input that change those properties.
//!
//! While this widget logically coposes the image, decoding images
//! and composing the textures happens in [`decoder`].
//!
//! [`decoder`]: crate::decoder

mod background_color;
mod drag;
mod input_handling;
mod loading;
mod metadata;
mod pan;
mod printing;
mod rendering;
mod rotation;
mod scrollable;
mod zoom;

use std::cell::{Cell, OnceCell, RefCell};
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::{Arc, LazyLock};

use adw::prelude::*;
use adw::subclass::prelude::*;
use glib::subclass::Signal;
use glib::{Properties, SignalGroup};

use crate::decoder::tiling::SharedFrameBuffer;
use crate::decoder::{self, Decoder, DecoderUpdate, tiling};
use crate::deps::*;
use crate::metadata::Metadata;
use crate::util::Gesture;

/// Default background color around images and behind transparent images
/// `#222226`
const BACKGROUND_COLOR_DEFAULT: gdk::RGBA = gdk::RGBA::new(34. / 255., 34. / 255., 38. / 255., 1.);
/// Background color if the default does not give enough contrast for
/// transparent images `#e8e8ea`
const BACKGROUND_COLOR_ALTERNATE: gdk::RGBA =
    gdk::RGBA::new(232. / 255., 232. / 255., 234. / 255., 1.);

const BACKGROUND_COLOR_DEFAULT_LIGHT_MODE: gdk::RGBA =
    gdk::RGBA::new(250. / 255., 250. / 255., 251. / 255., 1.);
const BACKGROUND_COLOR_ALTERNATE_LIGHT_MODE: gdk::RGBA =
    gdk::RGBA::new(101. / 255., 101. / 255., 105. / 255., 1.);

/// Consider 3.5:1 contrast and worse to be bad contrast for a pixel
static BACKGROUND_GUESS_LOW_CONTRAST_RATIO: f32 = 3.5;
/// Consider transparent images with more than 90% pixels bad contrast as bad
/// contrast
///
/// Bad contrast image will use the `BACKGROUND_COLOR_ALTERNATE`.
static BACKGROUND_GUESS_LOW_CONTRAST_TRHESHOLD: f64 = 0.90;

/// Milliseconds
const ZOOM_ANIMATION_DURATION: u32 = 200;
/// Milliseconds
const ROTATION_ANIMATION_DURATION: u32 = 200;

/// Relative to current zoom level
const ZOOM_FACTOR_BUTTON: f64 = 1.5;
/// Zoom 30% per scroll wheel detent
const ZOOM_FACTOR_SCROLL_WHEEL: f64 = 1.3;
/// Zoom 0.5% per pixel
///
/// This is for scrolling devices that might not exist
const ZOOM_FACTOR_SCROLL_SURFACE: f64 = 1.005;

/// Relative to best-fit level
const ZOOM_FACTOR_DOUBLE_TAP: f64 = 2.5;

/// Relative to best-fit and `MAX_ZOOM_LEVEL`
const ZOOM_FACTOR_MAX_RUBBERBAND: f64 = 2.;
/// Smaller values make the band feel stiffer
const RUBBERBANDING_EXPONENT: f64 = 0.3;

/// When this scale factor is reached, rotate is deactivated
const ZOOM_GESTURE_LOCK_THRESHOLD: f64 = 1.2;
/// When this rotate angle is reached, zoom is deactivated
const ROTATE_GESTURE_LOCK_THRESHOLD: f64 = 15.;

/// Max zoom level 2000%
const MAX_ZOOM_LEVEL: f64 = 20.0;

/// Thumbnail size in application pixels
///
/// The thumbnail is currently used for drag and drop.
const THUMBNAIL_SIZE: f32 = 128.;

/// For large enough monitors occupy 40% of the screen area when opening window
/// with image
const DEFAULT_OCCUPY_SCREEN: f64 = 0.4;

/// Screens with this resolution or smaller are handles as small
const SMALL_SCREEN_AREA: f64 = 1280. * 1024.;

/// For small monitors occupy 80% of the screen area
const SMALL_OCCUPY_SCREEN: f64 = 0.8;

/// The smallest edge of the image should not be rendered at a pixel size below
/// this value, unless the image itself is smaller than this.
const SMALLEST_RENDERED_PIXEL_SIZE: f64 = 16.0;

/// Smallest zoom level reachable via entries in the zoom menu
const LOWEST_MENU_ZOOM_LEVEL: f64 = 0.5;

#[derive(Default, Debug, Clone, Copy, glib::Variant, glib::Enum, PartialEq, Eq)]
#[enum_type(name = "LpFitMode")]
pub enum FitMode {
    #[default]
    BestFit,
    LargeFit,
    /// Allow zoom to be set smaller than best fit. Allow arbitrary zoom
    /// operations until zoom is larger than best-fit, which resets to `BestFit`
    /// mode.`
    ExactVolatile,
}

use decoder::DecoderError;

mod imp {
    use super::*;

    #[derive(Debug, Properties)]
    #[properties(wrapper_type = super::LpImage)]
    pub struct LpImage {
        pub(super) file: RefCell<Option<gio::File>>,
        /// Monotonic generation ID for active `load()` calls
        pub(super) load_id: Cell<u64>,
        pub(super) load_cancellable: RefCell<Option<gio::Cancellable>>,
        /// Contains a file from which to reload the image after animation has
        /// finished.
        pub(super) queued_reload: RefCell<Option<gio::File>>,
        #[property(get)]
        pub(super) is_deleted: Cell<bool>,
        /// Set if an error has occurred, shown on error_page
        pub(super) specific_error: RefCell<Option<DecoderError>>,
        #[property(get=Self::is_error)]
        pub(super) is_error: PhantomData<bool>,
        /// Set to true when image is ready for displaying
        #[property(get)]
        pub(super) is_loaded: Cell<bool>,
        pub(super) background_color: RefCell<Option<gdk::RGBA>>,
        pub(super) fixed_background_color: RefCell<Option<gdk::RGBA>>,
        pub(super) bg_guess_in_flight: Cell<bool>,
        pub(super) bg_guess_id: Cell<u64>,
        /// Animations disabled
        pub(super) still: Cell<bool>,
        /// Editor can be used on image
        #[property(get)]
        pub(super) editable: Cell<bool>,

        /// Track changes to this image
        pub(super) file_monitor: RefCell<Option<(gio::File, gio::FileMonitor)>>,
        pub(super) frame_buffer: Arc<SharedFrameBuffer>,
        pub(super) previous_frame_buffer: SharedFrameBuffer,
        pub(super) decoder: RefCell<Option<Arc<Decoder>>>,

        /// Rotation CCW final value (can differ from `rotation` during
        /// animation)
        pub(super) rotation_target: Cell<f64>,
        /// Rotated CCW presentation of original image in degrees clockwise
        #[property(get, set = Self::set_rotation, explicit_notify)]
        pub(super) rotation: Cell<f64>,
        // Animates the `rotation` property
        pub(super) rotation_animation: OnceCell<adw::TimedAnimation>,

        /// Mirrored presentation of original image
        #[property(get, set = Self::set_mirrored, explicit_notify)]
        pub(super) mirrored: Cell<bool>,

        /// Displayed zoom level
        #[property(get, set = Self::set_zoom, explicit_notify)]
        pub(super) zoom: Cell<f64>,
        pub(super) zoom_animation: OnceCell<adw::TimedAnimation>,
        /// Targeted zoom level, might differ from `zoom` when animation is
        /// running
        #[property(get, set = Self::set_zoom_target)]
        pub(super) zoom_target: Cell<f64>,
        /// Cursor widget position and image coordinate that should stay under
        /// the cursor during animation.
        #[allow(clippy::type_complexity)]
        pub(super) zoom_cursor_target: Cell<Option<((f64, f64), (f64, f64))>>,

        /// Always fit image into window, causes `zoom` to change automatically
        #[property(get, set)]
        pub(super) best_fit: Cell<bool>,
        /// Determines what `best-fit` does
        #[property(get, set=Self::set_fit_mode, builder(FitMode::default()))]
        pub(super) fit_mode: Cell<FitMode>,
        /// Min zoom level is reached, stored to only send signals on change
        #[property(get, set)]
        pub(super) is_min_zoom: Cell<bool>,
        /// Analogous to is_min_zoom
        #[property(get, set)]
        pub(super) is_max_zoom: Cell<bool>,

        /// Horizontal scrolling
        #[property(override_interface = gtk::Scrollable, get , set = Self::set_hadjustment)]
        pub(super) hadjustment: RefCell<gtk::Adjustment>,
        /// Vertical scrolling
        #[property(override_interface = gtk::Scrollable, get , set = Self::set_vadjustment)]
        pub(super) vadjustment: RefCell<gtk::Adjustment>,

        #[property(override_interface = gtk::Scrollable, get = Self::scroll_policy, set = Self::set_ignore_scroll_policy)]
        pub(super) _hscroll_policy: PhantomData<gtk::ScrollablePolicy>,
        #[property(override_interface = gtk::Scrollable, get = Self::scroll_policy, set = Self::set_ignore_scroll_policy)]
        pub(super) _vscroll_policy: PhantomData<gtk::ScrollablePolicy>,

        /// Currently EXIF data
        pub(super) metadata: RefCell<Metadata>,

        #[property(get=Self::image_size_available)]
        _image_size_available: bool,

        /// Current pointer position
        pub(super) pointer_position: Cell<Option<(f64, f64)>>,

        /// Position of fingers during zoom gesture
        ///
        /// Required for calculating delta when moving window on touchscreen.
        /// On touchpad this is only the initial value used as the zoom target.
        pub(super) zoom_gesture_center: Cell<Option<(f64, f64)>>,
        /// Required for calculating delta while moving window around
        pub(super) last_drag_value: Cell<Option<(f64, f64)>>,
        /// Whether the current scroll gesture performed zooming
        pub(super) scroll_zoomed: Cell<bool>,

        /// Ticks callback for animated image formats
        pub(super) tick_callback: RefCell<Option<gtk::TickCallbackId>>,
        /// Adjusted frame clock time for when the current frame was shown
        pub(super) last_animated_frame: Cell<Option<i64>>,
        /// Whether the currently loaded image has multiple animation frames
        #[property(get)]
        pub(super) has_animation: Cell<bool>,
        /// Whether animation playback is currently paused
        #[property(get, set = Self::set_animation_paused, explicit_notify)]
        pub(super) animation_paused: Cell<bool>,
        /// Suppresses redundant adjustment `value_changed` work during internal updates
        pub(super) in_internal_adj_update: Cell<bool>,

        /// Gesture, zoom or rotate, used for the duration of the gesture
        pub(super) locked_gestured: Cell<Option<Gesture>>,

        pub(super) widget_dimensions: Cell<(i32, i32)>,
        pub(super) scaling: Cell<f64>,
        pub(super) surface_signals: OnceCell<SignalGroup>,
        pub(super) dark_notify_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) pending_return_view: RefCell<Option<super::PendingReturnView>>,

        /// Number of snapshots created, debug only
        pub(super) nth_snapshot: Cell<u8>,

        /// Editing queue
        pub(super) editing_queue: crate::editing::Queue,
    }

    impl Default for LpImage {
        fn default() -> Self {
            Self {
                file: Default::default(),
                load_id: Default::default(),
                load_cancellable: Default::default(),
                queued_reload: Default::default(),
                is_deleted: Default::default(),
                specific_error: Default::default(),
                is_error: Default::default(),
                is_loaded: Default::default(),
                background_color: Default::default(),
                fixed_background_color: Default::default(),
                bg_guess_in_flight: Default::default(),
                bg_guess_id: Default::default(),
                still: Default::default(),
                editable: Default::default(),
                file_monitor: Default::default(),
                frame_buffer: Default::default(),
                previous_frame_buffer: Default::default(),
                decoder: Default::default(),
                rotation_target: Default::default(),
                rotation: Default::default(),
                rotation_animation: Default::default(),
                mirrored: Default::default(),
                zoom: Cell::new(1.0),
                zoom_animation: Default::default(),
                zoom_target: Cell::new(1.0),
                zoom_cursor_target: Default::default(),
                best_fit: Cell::new(true),
                fit_mode: Default::default(),
                is_min_zoom: Default::default(),
                is_max_zoom: Default::default(),
                hadjustment: Default::default(),
                vadjustment: Default::default(),
                _hscroll_policy: Default::default(),
                _vscroll_policy: Default::default(),
                metadata: Default::default(),
                _image_size_available: Default::default(),
                pointer_position: Default::default(),
                zoom_gesture_center: Default::default(),
                last_drag_value: Default::default(),
                scroll_zoomed: Default::default(),
                tick_callback: Default::default(),
                last_animated_frame: Default::default(),
                has_animation: Default::default(),
                animation_paused: Default::default(),
                in_internal_adj_update: Default::default(),
                locked_gestured: Default::default(),
                widget_dimensions: Default::default(),
                scaling: Cell::new(1.0),
                surface_signals: Default::default(),
                dark_notify_handler: Default::default(),
                pending_return_view: Default::default(),
                nth_snapshot: Default::default(),
                editing_queue: Default::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LpImage {
        const NAME: &'static str = "LpImage";
        type ParentType = gtk::Widget;
        type Type = super::LpImage;
        type Interfaces = (gtk::Scrollable,);

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lpimage")
        }
    }

    impl ObjectImpl for LpImage {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }

        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }

        fn signals() -> &'static [Signal] {
            static SIGNALS: LazyLock<Vec<Signal>> =
                LazyLock::new(|| vec![Signal::builder("metadata-changed").build()]);
            SIGNALS.as_ref()
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);

            self.zoom.set(1.);
            self.zoom_target.set(1.);
            self.best_fit.set(true);
            let initial_scaling = self.scaling();
            self.scaling.set(if initial_scaling.is_finite() && initial_scaling > 0. {
                initial_scaling
            } else {
                1.0
            });

            self.connect_input_handling();

            let surface_signals = self
                .surface_signals
                .get_or_init(SignalGroup::new::<gdk::Surface>);

            surface_signals.connect_notify_local(
                Some("scale"),
                glib::clone!(
                    #[weak]
                    obj,
                    move |_, _| {
                        tracing::debug!("Scale changed signal");
                        let imp = obj.imp();
                        let s = imp.scaling();
                        imp.scaling.set(if s.is_finite() && s > 0. { s } else { 1.0 });
                        obj.queue_resize();
                    }
                ),
            );

            surface_signals.connect_notify_local(
                Some("state"),
                glib::clone!(
                    #[weak]
                    obj,
                    move |surface, _| {
                        let Some(toplevel) = surface.downcast_ref::<gdk::Toplevel>() else {
                            return;
                        };
                        let imp = obj.imp();
                        let paused = toplevel.state().intersects(
                            gdk::ToplevelState::MINIMIZED | gdk::ToplevelState::SUSPENDED,
                        );
                        if paused || imp.animation_paused.get() {
                            imp.stop_animation();
                        } else if imp.has_animation.get()
                            && !imp.still.get()
                            && obj.is_mapped()
                            && imp.tick_callback.borrow().is_none()
                        {
                            imp.start_animation();
                            if let Some(decoder) = imp.decoder.borrow().as_ref() {
                                decoder.fill_frame_buffer();
                            }
                        }
                    }
                ),
            );

            obj.connect_realize(glib::clone!(
                #[weak]
                surface_signals,
                move |obj| {
                    surface_signals.set_target(obj.native().and_then(|x| x.surface()).as_ref());
                    let imp = obj.imp();
                    let s = imp.scaling();
                    imp.scaling.set(if s.is_finite() && s > 0. { s } else { 1.0 });
                    if obj.is_loaded()
                        && imp.background_color.borrow().is_none()
                        && imp.fixed_background_color.borrow().is_none()
                    {
                        imp.spawn_background_color_guess(imp.load_id.get());
                    }
                }
            ));

            obj.connect_map(|obj| {
                let imp = obj.imp();
                if obj.is_loaded()
                    && imp.background_color.borrow().is_none()
                    && imp.fixed_background_color.borrow().is_none()
                {
                    imp.spawn_background_color_guess(imp.load_id.get());
                }
                if imp.has_animation.get()
                    && !imp.still.get()
                    && !imp.animation_paused.get()
                    && !imp.is_toplevel_minimized_or_suspended()
                {
                    imp.start_animation();
                    if let Some(decoder) = imp.decoder.borrow().as_ref() {
                        decoder.fill_frame_buffer();
                    }
                }
            });

            obj.connect_unmap(|obj| {
                obj.imp().stop_animation();
            });

            obj.connect_unrealize(glib::clone!(
                #[weak]
                surface_signals,
                move |_| {
                    surface_signals.set_target(gdk::Surface::NONE);
                }
            ));

            let dark_handler = adw::StyleManager::default().connect_dark_notify(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    let imp = obj.imp();
                    imp.set_background_color(None);
                    imp.bg_guess_in_flight.set(false);
                    if obj.is_loaded() {
                        imp.spawn_background_color_guess(imp.load_id.get());
                    }
                    if obj.is_mapped() {
                        obj.queue_draw();
                    }
                }
            ));
            self.dark_notify_handler.replace(Some(dark_handler));
            obj.connect_is_loaded_notify(|obj| {
                if obj.is_loaded() {
                    obj.imp().apply_pending_return_view();
                }
            });
        }

        fn dispose(&self) {
            tracing::debug!("Disposing LpImage");

            self.load_id.set(self.load_id.get().wrapping_add(1));
            self.stop_animation();
            self.queued_reload.take();
            self.specific_error.take();

            if let Some(handler) = self.dark_notify_handler.take() {
                adw::StyleManager::default().disconnect(handler);
            }

            if let Some(surface_signals) = self.surface_signals.get() {
                surface_signals.set_target(gdk::Surface::NONE);
            }

            if let Some(cancellable) = self.load_cancellable.take() {
                cancellable.cancel();
            }

            if let Some((_, monitor)) = self.file_monitor.take() {
                monitor.cancel();
            }

            self.decoder.take();
            self.frame_buffer.reset();
            self.previous_frame_buffer.reset();

            // Remove target from animations because it's a property of this object
            if let Some(animation) = self.rotation_animation.get() {
                animation.pause();
                animation.set_target(&adw::CallbackAnimationTarget::new(|_| {}));
            }
            if let Some(animation) = self.zoom_animation.get() {
                animation.pause();
                animation.set_target(&adw::CallbackAnimationTarget::new(|_| {}));
            }
        }
    }
}

glib::wrapper! {
    pub struct LpImage(ObjectSubclass<imp::LpImage>)
        @extends gtk::Widget,
        @implements gtk::Scrollable, gtk::Buildable, gtk::Accessible, gtk::ConstraintTarget;
}

#[derive(Clone, Debug)]
struct PendingReturnView {
    target_file: Option<gio::File>,
    snapshot: ViewTransformSnapshot,
    expected_dims: Option<(i32, i32)>,
}

/// Snapshot of View-mode rendered scale and viewport center for Edit-mode handoff.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewTransformSnapshot {
    /// Displayed scale in logical GTK widget pixels per image pixel (HiDPI-normalized).
    pub logical_scale: f64,
    /// Image-space coordinate currently centered in the View viewport, if View is scrolled/zoomed
    /// and unrotated/unmirrored; `None` keeps the image centered in Edit.
    pub center_img: Option<(f64, f64)>,
}

/// Full handoff snapshot captured from View mode when opening Edit mode.
#[derive(Clone, Debug)]
pub struct EditHandoff {
    pub view: ViewTransformSnapshot,
    /// Root GtkWindow coordinates where the anchor point (`center_img` if `Some`,
    /// else the image's own center) currently appears in View mode.
    pub anchor_in_window: Option<(f64, f64)>,
    /// Lossless 90-degree CW rotation quadrants (0..=3) from View mode.
    pub rotation_quadrants: u8,
    /// Horizontal mirror state from View mode.
    pub mirrored: bool,
    /// Instant preview texture from View's frame buffer with untransformed `(w, h)`.
    pub preview_texture: Option<(gdk::Texture, i32, i32)>,
}

impl LpImage {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Rerturns new not animated image
    pub fn new_still() -> Self {
        let image = Self::new();
        image.imp().still.replace(true);
        image
    }

    pub fn toggle_animation_paused(&self) {
        self.set_animation_paused(!self.animation_paused());
    }

    /// Capture the current rendered logical scale and viewport center (if scrolled
    /// and unrotated/unmirrored) so Edit mode opens seamlessly at the same scale.
    pub fn view_transform_snapshot(&self) -> Option<ViewTransformSnapshot> {
        let imp = self.imp();
        let vw = imp.widget_width();
        let vh = imp.widget_height();
        if !self.is_loaded() || vw < 1.0 || vh < 1.0 {
            return None;
        }
        let zoom_anim_playing = imp
            .zoom_animation
            .get()
            .is_some_and(|a| a.state() == adw::AnimationState::Playing);
        let active_zoom = if zoom_anim_playing {
            self.zoom_target()
        } else {
            self.zoom()
        };
        let logical_scale = imp.applicable_zoom_for(active_zoom);
        if !logical_scale.is_finite() || logical_scale <= 0.0 {
            return None;
        }
        let center_img = if !zoom_anim_playing
            && (self.is_hscrollable() || self.is_vscrollable())
            && self.rotation().abs() < 1e-3
            && !self.mirrored()
        {
            let (cx, cy) = self.widget_to_img_coord((vw * 0.5, vh * 0.5));
            if cx.is_finite() && cy.is_finite() {
                Some((cx, cy))
            } else {
                None
            }
        } else {
            None
        };
        Some(ViewTransformSnapshot {
            logical_scale,
            center_img,
        })
    }

    /// Capture scale, viewport center, window anchor, orientation, and an instant
    /// preview texture for zero-jump, zero-flash handoff into Edit mode.
    ///
    /// Returns `None` for non-90-degree interactive rotations so callers fall back
    /// cleanly to [`Self::view_transform_snapshot`].
    pub fn edit_handoff(&self) -> Option<EditHandoff> {
        self.edit_handoff_with_preview_orientation()
            .map(|(handoff, _)| handoff)
    }

    /// Same as [`Self::edit_handoff`], also returning the total View orientation
    /// `(view_cw_q, view_mirrored)` for rendering the raw `preview_texture` while
    /// `handoff.rotation_quadrants`/`handoff.mirrored` hold the EXIF-relative delta
    /// `T_view ∘ T_exif⁻¹` for `glycin`'s EXIF-oriented Edit surface.
    pub fn edit_handoff_with_preview_orientation(&self) -> Option<(EditHandoff, (u8, bool))> {
        let imp = self.imp();
        let vw = imp.widget_width();
        let vh = imp.widget_height();
        if !self.is_loaded() || vw < 1.0 || vh < 1.0 {
            return None;
        }
        let zoom_anim_playing = imp
            .zoom_animation
            .get()
            .is_some_and(|a| a.state() == adw::AnimationState::Playing);
        let active_zoom = if zoom_anim_playing {
            self.zoom_target()
        } else {
            self.zoom()
        };
        let logical_scale = imp.applicable_zoom_for(active_zoom);
        if !logical_scale.is_finite() || logical_scale <= 0.0 {
            return None;
        }

        // In `LpImage`, positive `rotation` rotates CCW (`rendering.rs:279,338`),
        // so reject arbitrary non-quadrant angles and convert to CW quadrants.
        let norm_ccw = self.rotation().rem_euclid(360.0);
        let snapped_ccw = (norm_ccw / 90.0).round() * 90.0;
        let rot_diff = (norm_ccw - snapped_ccw).abs();
        if rot_diff >= 1e-3 && (rot_diff - 360.0).abs() >= 1e-3 {
            return None;
        }
        let view_ccw_q = ((snapped_ccw.round() as i32).rem_euclid(360) / 90) as u8;
        let view_cw_q = (4 - view_ccw_q) % 4;
        let view_m = self.mirrored();

        // Compute `T_delta = T_view ∘ T_exif⁻¹` in dihedral group D4 (`R_cw(q) ∘ M(m)`),
        // because `glycin` already applies EXIF orientation when loading into Edit.
        let exif = self.metadata().orientation();
        let exif_ccw_q = ((exif.rotate().degrees() as i32).rem_euclid(360) / 90) as u8;
        let exif_cw_q = (4 - exif_ccw_q) % 4;
        let exif_m = exif.mirror();
        let delta_m = view_m ^ exif_m;
        let delta_cw_q = if delta_m {
            (view_cw_q + exif_cw_q) % 4
        } else {
            (4 + view_cw_q - exif_cw_q) % 4
        };

        // `frame_buffer` and `widget_to_img_coord` use RAW (pre-EXIF) coordinates.
        let (rw, rh) = imp.untransformed_dimensions();

        let center_img = if !zoom_anim_playing
            && (self.is_hscrollable() || self.is_vscrollable())
            && rw > 0
            && rh > 0
        {
            let (ux, uy) = self.widget_to_img_coord((vw * 0.5, vh * 0.5));
            let rwf = rw as f64;
            let rhf = rh as f64;
            // Match `LpImage`'s transform order: mirror horizontally first, then rotate CW.
            let (mx, my) = if view_m { (rwf - ux, uy) } else { (ux, uy) };
            let (ox, oy) = match view_cw_q {
                1 => (rhf - my, mx),
                2 => (rwf - mx, rhf - my),
                3 => (my, rwf - mx),
                _ => (mx, my),
            };
            if ox.is_finite() && oy.is_finite() {
                Some((ox, oy))
            } else {
                None
            }
        } else {
            None
        };

        let (anchor_wx, anchor_wy) = if center_img.is_some() {
            (vw * 0.5, vh * 0.5)
        } else {
            (
                self.image_rendering_x() + self.image_rendering_width() * 0.5,
                self.image_rendering_y() + self.image_rendering_height() * 0.5,
            )
        };
        let anchor_in_window = self
            .root()
            .and_then(|r| r.downcast::<gtk::Window>().ok())
            .and_then(|root_widget| {
                self.compute_point(
                    &root_widget,
                    &graphene::Point::new(anchor_wx as f32, anchor_wy as f32),
                )
                .map(|pt| (pt.x() as f64, pt.y() as f64))
            });

        let preview_texture = if rw > 0 && rh > 0 {
            imp.frame_buffer
                .load()
                .preview_texture()
                .map(|tex| (tex, rw, rh))
        } else {
            None
        };

        Some((
            EditHandoff {
                view: ViewTransformSnapshot {
                    logical_scale,
                    center_img,
                },
                anchor_in_window,
                rotation_quadrants: delta_cw_q,
                mirrored: delta_m,
                preview_texture,
            },
            (view_cw_q, view_m),
        ))
    }

    /// Restore Edit mode's rendered scale and center back onto this View image.
    pub fn apply_edit_view_transform(&self, snapshot: ViewTransformSnapshot) {
        self.apply_edit_view_transform_with_dims(snapshot, None);
    }

    /// Same as [`Self::apply_edit_view_transform`], but only applies if the loaded
    /// image matches this file and dimensions match `expected_dims` (so cropped/resized
    /// saves reset to Fit and stale return views never apply to a different photo).
    pub fn apply_edit_view_transform_with_dims(
        &self,
        snapshot: ViewTransformSnapshot,
        expected_dims: Option<(i32, i32)>,
    ) {
        if !snapshot.logical_scale.is_finite() || snapshot.logical_scale <= 0.0 {
            return;
        }
        let imp = self.imp();
        imp.pending_return_view.replace(Some(PendingReturnView {
            target_file: self.file(),
            snapshot,
            expected_dims,
        }));
        let _ = imp.apply_pending_return_view();
    }
}
