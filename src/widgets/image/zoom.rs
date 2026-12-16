// Copyright (c) 2023-2026 Sophie Herold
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

use super::*;

impl imp::LpImage {
    /// Set zoom level aiming for cursor position or center if not available
    ///
    /// Aiming means that the scrollbars are adjust such that the same point
    /// of the image remains under the cursor after changing the zoom level.
    pub(super) fn set_zoom(&self, zoom: f64) {
        self.set_zoom_aiming(zoom, self.pointer_position.get())
    }

    /// Zoom level that makes the image fit in widget
    ///
    /// During image rotation the image does not actually fit into widget.
    /// Instead the level is interpolated between zoom levels
    pub(super) fn zoom_level_best_fit(&self) -> f64 {
        self.zoom_level_best_fit_for_rotation(self.obj().rotation())
    }

    /// Same, but not for current rotation target
    ///
    /// Used for calculating the required zoom level after rotation
    pub(super) fn zoom_level_best_fit_for_rotation(&self, rotation: f64) -> f64 {
        let (dim_w, dim_h) = self.untransformed_dimensions();
        let scaling = self.scaling();
        if dim_w <= 0 || dim_h <= 0 || !scaling.is_finite() || scaling <= 0. {
            return 1.;
        }

        let widget_width = self.widget_width();
        let widget_height = self.widget_height();
        if widget_width <= 0. || widget_height <= 0. {
            return 1.;
        }

        let rotated = Self::rotation_sin_abs(rotation);
        let (image_width, image_height) = (dim_w as f64 / scaling, dim_h as f64 / scaling);
        let texture_aspect_ratio = image_width / image_height;
        let widget_aspect_ratio = widget_width / widget_height;

        let max_zoom_factor = match self.fit_mode.get() {
            // Do not allow to zoom larger than original size
            FitMode::BestFit | FitMode::ExactVolatile => 1.,
            // Allow arbitrary zoom
            FitMode::LargeFit => self.max_zoom(),
        };

        let default_zoom = if texture_aspect_ratio > widget_aspect_ratio {
            (widget_width / image_width).min(max_zoom_factor)
        } else {
            (widget_height / image_height).min(max_zoom_factor)
        };

        let rotated_zoom = if 1. / texture_aspect_ratio > widget_aspect_ratio {
            (widget_width / image_height).min(max_zoom_factor)
        } else {
            (widget_height / image_width).min(max_zoom_factor)
        };

        rotated * rotated_zoom + (1. - rotated) * default_zoom
    }

    /// Sets respective output values if best-fit is active
    pub(super) fn configure_best_fit(&self) {
        tracing::trace!("Configure best fit");
        // calculate new zoom value for best fit
        if self.obj().is_best_fit() {
            // LpImage can get measured during pinch zoom gesture, when scrollbars appear
            // that are not overlayed (accessibility option.) This causes the best-fit to
            // change. Don't change the zoom level in this case since we are in the gesture
            // that will change the zoom level anyway.
            if self.locked_gestured.get().is_none() {
                let best_fit_level = self.zoom_level_best_fit();
                let obj = self.obj();
                let zoom_changed = (self.zoom.get() - best_fit_level).abs() > f64::EPSILON;
                let target_changed =
                    (self.zoom_target.get() - best_fit_level).abs() > f64::EPSILON;

                self.zoom.set(best_fit_level);
                self.zoom_cursor_target.set(None);
                if let Some(anim) = self.zoom_animation.get()
                    && anim.state() == adw::AnimationState::Playing
                {
                    anim.pause();
                }
                if target_changed {
                    self.zoom_target.set(best_fit_level);
                    obj.notify_zoom_target();
                }
                if zoom_changed {
                    obj.notify_zoom();
                }
            }
            self.configure_adjustments();
        }
    }

    pub(super) fn applicable_zoom(&self) -> f64 {
        self.applicable_zoom_for(self.obj().zoom())
    }

    pub(super) fn applicable_zoom_for(&self, zoom: f64) -> f64 {
        decoder::tiling::zoom_normalize(zoom) / self.scaling.get()
    }

    /// Minimal zoom allowed for this image
    pub(super) fn min_zoom(&self) -> f64 {
        let (width, height) = self.untransformed_dimensions();

        let zoom_level = if (width as f64) < SMALLEST_RENDERED_PIXEL_SIZE
            || (height as f64) < SMALLEST_RENDERED_PIXEL_SIZE
        {
            // If the image is smaller than the smallest rendered pixel size,
            // block zooming out entirely
            1.0
        } else if width < height {
            // Prevent the rendered size from going below SMALLEST_RENDERED_PIXEL_SIZE
            SMALLEST_RENDERED_PIXEL_SIZE / (width as f64)
        } else {
            SMALLEST_RENDERED_PIXEL_SIZE / (height as f64)
        };

        if matches!(self.obj().fit_mode(), FitMode::ExactVolatile) {
            // Allow zoom menu to allways function. We are allowing this since disabling the
            // zoom menu entries would probably be more complicated.
            f64::min(zoom_level, LOWEST_MENU_ZOOM_LEVEL)
        } else {
            zoom_level
        }
    }

    /// Maximal zoom allowed for this image
    pub(super) fn max_zoom(&self) -> f64 {
        let obj = self.obj();

        if obj.metadata().is_svg() {
            let (width, height) = self.untransformed_dimensions();
            // Avoid division by 0
            let long_side = f64::max(1., i32::max(width, height) as f64);
            // Limit to maz size supported by rsvg
            f64::min(MAX_ZOOM_LEVEL, decoder::RSVG_MAX_SIZE as f64 / long_side)
        } else {
            MAX_ZOOM_LEVEL
        }
    }

    /// Required adjustment to put image coordinate under the cursor at this
    /// zoom level
    fn adj_for_position(
        &self,
        (cur_x, cur_y): (f64, f64),
        (img_x, img_y): (f64, f64),
        zoom: f64,
    ) -> (f64, f64) {
        let zoom = self.applicable_zoom_for(zoom);
        let (dx, dy) = self.untrans_to_disp_coord((img_x, img_y));

        // Transform displayed image coordinates to view coordinates
        let (view_x, view_y) = (dx * zoom, dy * zoom);

        let h_adj = f64::max(0., view_x - cur_x);
        let v_adj = f64::max(0., view_y - cur_y);

        (h_adj, v_adj)
    }

    /// Set zoom level aiming for given position or center if not available
    pub(super) fn set_zoom_aiming(&self, mut zoom: f64, cur: Option<(f64, f64)>) {
        if !zoom.is_finite() || zoom <= 0. {
            return;
        }

        let obj = self.obj();

        let max_zoom = self.max_zoom();

        // allow some deviation from max value for rubberbanding
        if zoom > max_zoom {
            let max_deviation = max_zoom * ZOOM_FACTOR_MAX_RUBBERBAND;
            let deviation = zoom / max_zoom;
            zoom = f64::min(
                max_zoom * deviation.powf(RUBBERBANDING_EXPONENT),
                max_deviation,
            );
        }

        if zoom < self.zoom_level_best_fit() && obj.fit_mode() == FitMode::BestFit {
            let minimum = self.zoom_level_best_fit();
            let max_deviation = minimum / ZOOM_FACTOR_MAX_RUBBERBAND;
            let deviation = zoom / minimum;
            zoom = f64::max(
                minimum * deviation.powf(RUBBERBANDING_EXPONENT),
                max_deviation,
            );
        }

        if zoom == obj.zoom() {
            return;
        }

        // Point in widget & image that should stay aligned
        let (cur_pos, img_pos) =
            if let Some((target_cur, target_img)) = self.zoom_cursor_target.get() {
                // Point is stored for animation; preserve cur_pos even if pointer leaves
                (target_cur, target_img)
            } else if let Some(cur) = cur {
                (cur, obj.widget_to_img_coord(cur))
            } else {
                let center = (self.widget_width() / 2., self.widget_height() / 2.);
                (center, obj.widget_to_img_coord(center))
            };

        let (h_adj, v_adj) = self.adj_for_position(cur_pos, img_pos, zoom);

        {
            let _guard = self.internal_adj_update_guard();
            self.zoom.set(zoom);
            self.configure_adjustments();

            self.set_hadj_value(h_adj);
            self.set_vadj_value(v_adj);
        }

        obj.notify_zoom();
        obj.queue_draw();
    }

    pub(super) fn set_zoom_target(&self, zoom_target: f64) {
        if (self.zoom_target.get() - zoom_target).abs() > f64::EPSILON {
            tracing::trace!("Setting zoom target {zoom_target}");
            self.zoom_target.set(zoom_target);
            self.obj().notify_zoom_target();
        }

        if self.obj().zoom() == self.zoom_target.get() {
            self.request_tiles();
        }
    }

    pub(super) fn zoom_to_full(
        &self,
        mut zoom: f64,
        animated: bool,
        snap_best_fit: bool,
        force_cursor_center: bool,
    ) {
        if !zoom.is_finite() || zoom <= 0. {
            return;
        }

        let obj = self.obj().to_owned();

        tracing::trace!(zoom, animated, snap_best_fit, force_cursor_center, fit_mode=?obj.fit_mode(), "Zoom instruction");

        let min_zoom = self.min_zoom();
        let is_min_zoom = if zoom <= min_zoom {
            tracing::trace!(zoom, min_zoom, "Zoom reached minimum zoom level");
            zoom = min_zoom;
            true
        } else {
            false
        };
        if obj.is_min_zoom() != is_min_zoom {
            obj.set_is_min_zoom(is_min_zoom);
        }

        let max_zoom = self.max_zoom();
        let is_max_zoom = if zoom >= max_zoom {
            tracing::trace!(zoom, max_zoom, "Zoom reached maximum zoom level");
            zoom = max_zoom;
            true
        } else {
            false
        };
        if obj.is_max_zoom() != is_max_zoom {
            obj.set_is_max_zoom(is_max_zoom);
        }

        let extended_best_fit_threshold = if snap_best_fit {
            // If image is only 1/4 of a zoom step away from best-fit, also
            // activate best-fit. This avoids bugs with floating point precision
            // and removes awkward minimal zoom steps.
            self.zoom_level_best_fit() * (1. + (ZOOM_FACTOR_BUTTON - 1.) / 4.)
        } else {
            self.zoom_level_best_fit()
        };

        // Reset fit mode if entering in the usual zoom levels again
        if obj.fit_mode() == FitMode::ExactVolatile
            && zoom >= f64::min(1.0, self.zoom_level_best_fit())
        {
            obj.set_fit_mode(FitMode::BestFit)
        }

        let is_best_fit = if zoom <= extended_best_fit_threshold
            && obj.fit_mode() != FitMode::ExactVolatile
        {
            tracing::trace!(
                zoom,
                extended_best_fit_threshold,
                "Zoom too small for best fit, locking to best-fit"
            );
            zoom = self.zoom_level_best_fit();
            true
        } else {
            tracing::trace!(zoom, extended_best_fit_threshold, "Not locking to best-fit");
            false
        };
        if obj.is_best_fit() != is_best_fit {
            obj.set_best_fit(is_best_fit);
        }

        tracing::trace!("Zoom to {zoom:.3}");

        let was_animating = self
            .zoom_animation
            .get()
            .is_some_and(|a| a.state() == adw::AnimationState::Playing);
        let target_changed = (self.zoom_target.get() - zoom).abs() > f64::EPSILON;

        // abort if already at correct zoom level
        if zoom == obj.zoom() {
            tracing::trace!("Already at correct zoom level");
            if !was_animating && !target_changed && self.zoom_cursor_target.get().is_none() {
                return;
            }
            if let Some(animation) = self.zoom_animation.get()
                && was_animating
            {
                animation.pause();
            }
            self.zoom_cursor_target.set(None);
            self.set_zoom_target(zoom);
            self.configure_adjustments();
            obj.queue_draw();
            return;
        }

        self.set_zoom_target(zoom);

        if animated {
            let animation = self.zoom_animation();

            if force_cursor_center {
                let center = (self.widget_width() / 2., self.widget_height() / 2.);
                let img_pos = obj.widget_to_img_coord(center);
                self.zoom_cursor_target.set(Some((center, img_pos)));
            } else {
                // Set new point in image that should remain under the cursor while zooming if
                // there isn't one already
                if self.zoom_cursor_target.get().is_none()
                    && let Some(cur_pos) = self.pointer_position.get()
                {
                    let img_pos = obj.widget_to_img_coord(cur_pos);
                    self.zoom_cursor_target.set(Some((cur_pos, img_pos)));
                }
            }

            if animation.state() != adw::AnimationState::Playing
                || (animation.value_to() - zoom).abs() > f64::EPSILON
            {
                animation.set_value_from(obj.zoom());
                animation.set_value_to(zoom);
                animation.play();
            }
        } else {
            if let Some(animation) = self.zoom_animation.get()
                && was_animating
            {
                animation.pause();
            }
            self.zoom_cursor_target.set(None);
            self.set_zoom(zoom);
            self.request_tiles();
        }
    }

    /// Animation that makes larger zoom steps (from buttons etc) look smooth
    pub(super) fn zoom_animation(&self) -> &adw::TimedAnimation {
        self.zoom_animation.get_or_init(|| {
            let obj = self.obj().to_owned();

            let animation = adw::TimedAnimation::builder()
                .duration(ZOOM_ANIMATION_DURATION)
                .widget(&obj)
                // The actual target will be set individually later
                .target(&adw::PropertyAnimationTarget::new(&obj, "zoom"))
                .build();

            animation.connect_done(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    let imp = obj.imp();
                    imp.zoom_cursor_target.set(None);
                    if (obj.zoom() - imp.zoom_target.get()).abs() <= f64::EPSILON {
                        imp.request_tiles();
                    }
                    imp.configure_adjustments();
                    obj.queue_draw();
                }
            ));

            animation
        })
    }

    pub fn set_fit_mode(&self, fit_mode: FitMode) {
        if self.fit_mode.replace(fit_mode) == fit_mode {
            return;
        }
        if fit_mode != FitMode::ExactVolatile {
            self.configure_best_fit();
            self.request_tiles();
        }
    }

    pub(super) fn apply_pending_return_view(&self) -> bool {
        let obj = self.obj();
        if !obj.is_loaded() || self.widget_width() < 1.0 || self.widget_height() < 1.0 {
            return false;
        }
        let Some(pending) = self.pending_return_view.borrow().clone() else {
            return false;
        };
        let file_matches = match (&pending.target_file, obj.file()) {
            (Some(expected), Some(actual)) => expected.equal(&actual),
            (None, None) => true,
            _ => false,
        };
        if !file_matches {
            self.pending_return_view.take();
            return false;
        }
        let (iw, ih) = obj.image_size();
        if iw <= 0 || ih <= 0 {
            // Keep `pending_return_view` so we retry once dimensions arrive.
            return false;
        }
        if let Some(exp) = pending.expected_dims
            && exp != (iw, ih)
        {
            self.pending_return_view.take();
            return false;
        }
        // All guards passed; consume before mutating zoom/adjustments.
        let Some(pending) = self.pending_return_view.take() else {
            return false;
        };
        let snapshot = pending.snapshot;
        let scaling = self.scaling();
        let target_phys = (snapshot.logical_scale * scaling).clamp(self.min_zoom(), self.max_zoom());
        if !target_phys.is_finite() || target_phys <= 0.0 {
            return false;
        }
        let best_fit = self.zoom_level_best_fit();
        let near_fit = (target_phys - best_fit).abs() <= best_fit * 0.015;
        let near_center = snapshot.center_img.is_none_or(|(cx, cy)| {
            (cx - iw as f64 * 0.5).abs() <= 2.0 && (cy - ih as f64 * 0.5).abs() <= 2.0
        });
        if near_fit && near_center {
            obj.set_best_fit(true);
            return true;
        }

        if let Some(animation) = self.zoom_animation.get() {
            animation.pause();
        }
        self.zoom_cursor_target.set(None);
        obj.set_best_fit(false);
        {
            let _guard = self.internal_adj_update_guard();
            self.zoom.set(target_phys);
            self.zoom_target.set(target_phys);
            self.configure_adjustments();
            if let Some((cx, cy)) = snapshot.center_img
                && obj.rotation().abs() < 1e-3
                && !obj.mirrored()
            {
                let center = (self.widget_width() * 0.5, self.widget_height() * 0.5);
                let (h_adj, v_adj) = self.adj_for_position(center, (cx, cy), target_phys);
                self.set_hadj_value(h_adj);
                self.set_vadj_value(v_adj);
            }
        }
        obj.notify_zoom();
        obj.notify_zoom_target();
        self.request_tiles();
        obj.queue_draw();
        true
    }
}

impl LpImage {
    /// Zoom in a step with animation
    ///
    /// Used by keyboard shortcuts
    pub fn zoom_in_cursor(&self) {
        let zoom = self.imp().zoom_target.get() * ZOOM_FACTOR_BUTTON;

        self.zoom_to(zoom);
    }

    /// Zoom in a step with animation
    ///
    /// Used by buttons
    pub fn zoom_in_center(&self) {
        let zoom = self.imp().zoom_target.get() * ZOOM_FACTOR_BUTTON;

        self.imp().zoom_to_full(zoom, true, true, true);
    }

    /// Zoom out a step with animation
    ///
    /// Used by keyboard shortcuts
    pub fn zoom_out_cursor(&self) {
        let zoom = self.imp().zoom_target.get() / ZOOM_FACTOR_BUTTON;

        self.zoom_to(zoom);
    }

    /// Zoom out a step with animation
    ///
    /// Used by buttons
    pub fn zoom_out_center(&self) {
        let zoom = self.imp().zoom_target.get() / ZOOM_FACTOR_BUTTON;

        self.imp().zoom_to_full(zoom, true, true, true);
    }

    /// Zoom to best fit
    ///
    /// Used by shortcut
    pub fn zoom_best_fit(&self) {
        self.zoom_to(self.imp().zoom_level_best_fit());
    }

    /// Reset zoom to best fit without animation
    ///
    /// Used when resetting offscreen pages.
    pub fn reset_zoom_best_fit(&self) {
        let imp = self.imp();
        imp.zoom_to_full(imp.zoom_level_best_fit(), false, true, false);
    }

    /// Zoom to specific level with animation
    pub fn zoom_to(&self, zoom: f64) {
        self.imp().zoom_to_full(zoom, true, true, false);
    }

    /// Zoom to specific level with animation not snapping to best-fit
    ///
    /// Used for zooming to 100% or 200% etc
    pub fn zoom_to_exact(&self, zoom: f64) {
        self.imp().zoom_to_full(zoom, true, false, false);
    }

    pub fn zoom_to_no_best_fit(&self, zoom: f64) {
        self.set_fit_mode(FitMode::ExactVolatile);
        self.set_best_fit(false);
        self.imp().zoom_to_full(zoom, true, false, false);
    }

    pub fn zoom_to_center_no_best_fit(&self, zoom: f64) {
        self.set_fit_mode(FitMode::ExactVolatile);
        self.set_best_fit(false);
        self.imp().zoom_to_full(zoom, true, false, true);
    }

    pub fn is_best_fit(&self) -> bool {
        self.imp().best_fit.get()
    }
}
