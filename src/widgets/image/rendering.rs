// Copyright (c) 2023-2026 Sophie Herold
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

use tiling::FrameBuffer;

use super::*;

impl WidgetImpl for imp::LpImage {
    // called when the widget size might have changed
    fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
        let obj = self.obj();

        let current_scaling = self.scaling();
        let prev_scaling = self.scaling.get();
        let (scale_changed, scale_change) = if current_scaling != prev_scaling {
            let scale_change = current_scaling / prev_scaling;
            self.scaling.set(current_scaling);
            (true, scale_change)
        } else {
            (false, 1.)
        };

        let mut adjustments_configured = false;
        if obj.is_best_fit() {
            // ensure there is an actual size change
            if self.widget_dimensions.get() != (width, height) || scale_changed {
                self.configure_best_fit();
                adjustments_configured = true;
            }
        } else if scale_changed {
            // Show same area of the image when scale changes
            let new_zoom = (self.zoom_target.get() * scale_change).min(self.max_zoom());

            if let Some(animation) = self.zoom_animation.get() {
                animation.pause();
            }
            self.zoom_cursor_target.set(None);
            self.zoom.set(new_zoom);
            self.zoom_target.set(new_zoom);
            obj.notify_zoom();
            obj.notify_zoom_target();
        }

        self.widget_dimensions.set((width, height));
        if !adjustments_configured {
            self.configure_adjustments();
        }

        // Avoid updates for first size_allocate with zoom not set yet
        if obj.is_loaded() {
            let _ = self.apply_pending_return_view();
            // Get potentially missing tiles for enlarged viewing area
            self.request_tiles();
        }
    }

    // called when the widget content should be re-rendered
    fn snapshot(&self, snapshot: &gtk::Snapshot) {
        let obj = self.obj();
        let widget_width = self.widget_width();
        let widget_height = self.widget_height();
        let display_width = self.image_displayed_width();
        let display_height = self.image_displayed_height();

        let applicable_zoom = self.applicable_zoom();

        let nth_snapshot = self.nth_snapshot.get() + 1;
        if nth_snapshot < 3 {
            self.nth_snapshot.set(nth_snapshot);
            tracing::trace!("Creating snapshot #{nth_snapshot}");
        }

        let scaling_filter = if obj.metadata().is_svg() {
            // Looks better in SVG animations and avoids rendering issues
            gsk::ScalingFilter::Linear
        } else if obj.zoom() < 1. {
            // Uses mipmaps to avoid moiré patterns
            gsk::ScalingFilter::Trilinear
        } else {
            // Show pixels when zooming in because making images blurry looks worse
            gsk::ScalingFilter::Nearest
        };

        // Don't use current frame buffer if it empty during an image reload
        let is_current_buffer = !self.frame_buffer.load().is_empty();
        let frame_buffer = self.active_frame_buffer();

        let (multiple_layers, multiple_tiles) = frame_buffer
            .images
            .front()
            .map(|img| {
                let multi_layer = img.tile_layers.len() > 1;
                let multi_tile = multi_layer
                    || img
                        .iter_tiles_rendering_priority(applicable_zoom)
                        .next()
                        .is_some_and(|(_, tiles)| tiles.len() > 1);
                (multi_layer, multi_tile)
            })
            .unwrap_or((false, false));

        let scaling = self.scaling.get();
        let render_options = tiling::RenderOptions {
            scaling_filter,
            scaling,
            background_color: multiple_layers.then(|| self.background_color()),
        };

        // Operations on snapshots are coordinate transformations
        // It might help to read the following code from bottom to top
        snapshot.save();

        // Add background
        snapshot.append_color(
            &self.background_color(),
            &graphene::Rect::new(0., 0., widget_width as f32, widget_height as f32),
        );

        // Apply the scrolling position and centering in widget (black bars around image)
        let hadj = obj.hadj();
        let scroll_x = self.round_f64(-(hadj.value() - (hadj.upper() - display_width) / 2.));
        let vadj = obj.vadj();
        let scroll_y = self.round_f64(-(vadj.value() - (vadj.upper() - display_height) / 2.));
        let tx = (scroll_x + obj.image_rendering_x()) as f32;
        let ty = (scroll_y + obj.image_rendering_y()) as f32;
        if tx != 0. || ty != 0. {
            snapshot.translate(&graphene::Point::new(tx, ty));
        }

        // Apply rotation and mirroring
        self.snapshot_rotate_mirror(snapshot, obj.rotation(), obj.mirrored(), applicable_zoom);

        let is_axis_aligned = (obj.rotation() % 90.0).abs() < 1e-3;
        let visible_100 = if multiple_tiles && is_current_buffer && is_axis_aligned {
            let zoom_phys = applicable_zoom * scaling;
            if zoom_phys.is_finite() && zoom_phys > 0. {
                let inv_zoom = (1. / zoom_phys) as f32;
                Some(self.viewport().scale(inv_zoom, inv_zoom))
            } else {
                None
            }
        } else {
            None
        };

        frame_buffer.add_to_snapshot(
            snapshot,
            applicable_zoom,
            &render_options,
            visible_100.as_ref(),
        );

        snapshot.restore();

        if nth_snapshot < 3 {
            tracing::trace!("Snapshot #{nth_snapshot} created");
        }
    }

    fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
        let obj = self.obj();

        let span = tracing::debug_span!("measure", image = obj.basename());
        let _guard = span.enter();

        let (image_width_i32, image_height_i32) = obj.image_size();
        let image_width = image_width_i32 as f64;
        let image_height = image_height_i32 as f64;

        if image_width_i32 > 0
            && image_height_i32 > 0
            && let Some((monitor_width, monitor_height)) = self.monitor_size()
        {
            let hidpi_scale = f64::max(1., self.scaling());
            tracing::trace!("Physical monitor dimensions: {monitor_width} x {monitor_height}");

            // areas
            let monitor_area = monitor_width * monitor_height;
            let logical_monitor_area = monitor_area * hidpi_scale.powi(2);
            let image_area = image_width * image_height;

            let occupy_area_factor = if logical_monitor_area <= SMALL_SCREEN_AREA {
                tracing::trace!("Small monitor detected: Using {SMALL_OCCUPY_SCREEN} screen area");
                SMALL_OCCUPY_SCREEN
            } else {
                tracing::trace!(
                    "Sufficiently large monitor detected: Using {DEFAULT_OCCUPY_SCREEN} screen area"
                );
                DEFAULT_OCCUPY_SCREEN
            };

            // factor for width and height that will achieve the desired area
            // occupation derived from:
            // monitor_area * occupy_area_factor ==
            //   (image_width * size_scale) * (image_height * size_scale)
            let size_scale = f64::sqrt(monitor_area / image_area * occupy_area_factor);
            // ensure that we never increase image size
            let target_scale = f64::min(1.0, size_scale);
            let mut nat_width = image_width * target_scale;
            let mut nat_height = image_height * target_scale;

            // Scale down if targeted occupation does not fit horizontally
            // Add some margin to not touch corners
            let max_width = f64::max(1., monitor_width - 20.);
            if nat_width > max_width {
                nat_width = max_width;
                nat_height = image_height * nat_width / image_width;
            }

            // Same for vertical size
            // Additionally substract some space for HeaderBar and Shell bar
            let max_height = f64::max(1., monitor_height - (50. + 35. + 20.) * hidpi_scale);
            if nat_height > max_height {
                nat_height = max_height;
                nat_width = image_width * nat_height / image_height;
            }

            let size = match orientation {
                gtk::Orientation::Horizontal => (nat_width / hidpi_scale).round(),
                gtk::Orientation::Vertical => (nat_height / hidpi_scale).round(),
                _ => unreachable!(),
            };

            return (0, i32::max(0, size as i32), -1, -1);
        }

        // fallback if monitor size or image size is not known:
        // use original image size and hope for the best
        let size = match orientation {
            gtk::Orientation::Horizontal => i32::max(0, image_width_i32),
            gtk::Orientation::Vertical => i32::max(0, image_height_i32),
            _ => unreachable!(),
        };

        tracing::warn!("Not enough information available to calculate fitting window size");

        (0, size, -1, -1)
    }
}

impl imp::LpImage {
    /// Mirrors and rotates snapshot according to arguments
    ///
    /// After the operation the image is positioned such that it's origin
    /// is a `(0, 0)` again.
    pub(super) fn snapshot_rotate_mirror(
        &self,
        snapshot: &gtk::Snapshot,
        rotation: f64,
        mirrored: bool,
        zoom: f64,
    ) {
        if rotation == 0. && !mirrored {
            return;
        }

        let (untransformed_width, untransformed_height) = self.untransformed_dimensions();
        let width = self.image_width_for_rotation(zoom, rotation) as f32;
        let height = self.image_height_for_rotation(zoom, rotation) as f32;

        // Put image origin at (0, 0) again with rotation (avoid asymmetric half-pixel rounding)
        snapshot.translate(&graphene::Point::new(width / 2., height / 2.));

        // Apply the transformations from properties
        snapshot.rotate(-(rotation as f32));
        if mirrored {
            snapshot.scale(-1., 1.);
        }

        // Center image in coordinates.
        // Needed for rotating around the center of the image, and
        // mirroring the image does not put it to a completely different position.
        snapshot.translate(&graphene::Point::new(
            -(untransformed_width as f32 * zoom as f32 / 2.),
            -(untransformed_height as f32 * zoom as f32 / 2.),
        ));
    }

    /// Transform unzoomed displayed coordinates to untransformed image coordinates
    pub(super) fn disp_to_untrans_coord(&self, (dx, dy): (f64, f64)) -> (f64, f64) {
        let rotation = self.obj().rotation();
        let mirrored = self.obj().mirrored();
        if rotation == 0. && !mirrored {
            return (dx, dy);
        }

        let (untrans_w, untrans_h) = self.untransformed_dimensions();
        let disp_w = self.image_width_for_rotation(1., rotation);
        let disp_h = self.image_height_for_rotation(1., rotation);

        let cx = dx - disp_w / 2.;
        let cy = dy - disp_h / 2.;

        let (sin_phi, cos_phi) = Self::snap_sin_cos(rotation.to_radians());
        let mut ux = cx * cos_phi - cy * sin_phi;
        let uy = cx * sin_phi + cy * cos_phi;

        if mirrored {
            ux = -ux;
        }

        (ux + untrans_w as f64 / 2., uy + untrans_h as f64 / 2.)
    }

    /// Transform untransformed image coordinates to unzoomed displayed coordinates
    pub(super) fn untrans_to_disp_coord(&self, (ux, uy): (f64, f64)) -> (f64, f64) {
        let rotation = self.obj().rotation();
        let mirrored = self.obj().mirrored();
        if rotation == 0. && !mirrored {
            return (ux, uy);
        }

        let (untrans_w, untrans_h) = self.untransformed_dimensions();
        let disp_w = self.image_width_for_rotation(1., rotation);
        let disp_h = self.image_height_for_rotation(1., rotation);

        let mut cx = ux - untrans_w as f64 / 2.;
        let cy = uy - untrans_h as f64 / 2.;

        if mirrored {
            cx = -cx;
        }

        let (sin_theta, cos_theta) = Self::snap_sin_cos((-rotation).to_radians());
        let dx = cx * cos_theta - cy * sin_theta;
        let dy = cx * sin_theta + cy * cos_theta;

        (dx + disp_w / 2., dy + disp_h / 2.)
    }

    /// Returns the area of the image that is visible in physical untransformed pixels
    pub(super) fn viewport(&self) -> graphene::Rect {
        let obj = self.obj();

        let scaling = self.scaling.get();
        let hadj_phys = obj.hadj().value() * scaling;
        let vadj_phys = obj.vadj().value() * scaling;
        let widget_w_phys = self.widget_width() * scaling;
        let widget_h_phys = self.widget_height() * scaling;

        if obj.rotation() == 0. && !obj.mirrored() {
            return graphene::Rect::new(
                hadj_phys as f32,
                vadj_phys as f32,
                widget_w_phys as f32,
                widget_h_phys as f32,
            );
        }

        let zoom_phys = self.applicable_zoom() * scaling;
        let (untrans_w, untrans_h) = self.untransformed_dimensions();
        if !zoom_phys.is_finite() || zoom_phys <= 0. || untrans_w <= 0 || untrans_h <= 0 {
            return graphene::Rect::new(
                hadj_phys as f32,
                vadj_phys as f32,
                widget_w_phys as f32,
                widget_h_phys as f32,
            );
        }

        let disp_w_phys = self.image_displayed_width() * scaling;
        let disp_h_phys = self.image_displayed_height() * scaling;

        let vx0 = hadj_phys.clamp(0., disp_w_phys) / zoom_phys;
        let vy0 = vadj_phys.clamp(0., disp_h_phys) / zoom_phys;
        let vx1 = (hadj_phys + widget_w_phys).clamp(0., disp_w_phys) / zoom_phys;
        let vy1 = (vadj_phys + widget_h_phys).clamp(0., disp_h_phys) / zoom_phys;

        let corners = [
            self.disp_to_untrans_coord((vx0, vy0)),
            self.disp_to_untrans_coord((vx1, vy0)),
            self.disp_to_untrans_coord((vx0, vy1)),
            self.disp_to_untrans_coord((vx1, vy1)),
        ];

        let max_ux = untrans_w as f64;
        let max_uy = untrans_h as f64;

        let min_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f64::INFINITY, f64::min)
            .clamp(0., max_ux)
            * zoom_phys;
        let max_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f64::NEG_INFINITY, f64::max)
            .clamp(0., max_ux)
            * zoom_phys;
        let min_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f64::INFINITY, f64::min)
            .clamp(0., max_uy)
            * zoom_phys;
        let max_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f64::NEG_INFINITY, f64::max)
            .clamp(0., max_uy)
            * zoom_phys;

        graphene::Rect::new(
            min_x as f32,
            min_y as f32,
            f64::max(0., max_x - min_x) as f32,
            f64::max(0., max_y - min_y) as f32,
        )
    }

    pub(super) fn active_frame_buffer(&self) -> Arc<FrameBuffer> {
        let frame_buffer = self.frame_buffer.load_full();

        if frame_buffer.is_empty() {
            // Fallback to previous buffer to show previous image until new one is available
            self.previous_frame_buffer.load_full()
        } else {
            frame_buffer
        }
    }

    pub fn widget_width(&self) -> f64 {
        self.obj().width() as f64
    }

    pub fn widget_height(&self) -> f64 {
        self.obj().height() as f64
    }

    fn is_animating_or_gesturing(&self) -> bool {
        self.zoom_animation
            .get()
            .is_some_and(|a| a.state() == adw::AnimationState::Playing)
            || self
                .rotation_animation
                .get()
                .is_some_and(|a| a.state() == adw::AnimationState::Playing)
            || self.locked_gestured.get().is_some()
            || self.last_drag_value.get().is_some()
    }

    /// Returns scaling aware rounded application pixel
    ///
    /// One physical pixel is 0.5 application pixels
    pub fn round_f64(&self, number: f64) -> f64 {
        // Do not round during animation or active gestures to avoid wiggling around
        if self.is_animating_or_gesturing() {
            return number;
        }

        let scale = self.scaling.get();
        (number * scale).round() / scale
    }

    pub fn round_f32(&self, number: f32) -> f32 {
        if self.is_animating_or_gesturing() {
            return number;
        }

        let scale = self.scaling.get() as f32;
        (number * scale).round() / scale
    }

    pub fn scaling(&self) -> f64 {
        let obj = self.obj();

        obj.native()
            .and_then(|x| x.surface())
            .map(|x| x.scale())
            .unwrap_or_else(|| obj.scale_factor() as f64)
    }

    /// Monitor size in physical pixels
    pub fn monitor_size(&self) -> Option<(f64, f64)> {
        let obj = self.obj();

        if let Some(display) = gdk::Display::default()
            && let Some(surface) = obj.native().and_then(|x| x.surface())
            && let Some(monitor) = display.monitor_at_surface(&surface)
        {
            let hidpi_scale = self.scaling();
            let monitor_geometry = monitor.geometry();

            return Some((
                monitor_geometry.width() as f64 * hidpi_scale,
                monitor_geometry.height() as f64 * hidpi_scale,
            ));
        }

        None
    }
}

impl LpImage {
    pub fn image_rendering_x(&self) -> f64 {
        let imp = self.imp();
        let widget_width = imp.widget_width();
        let display_width = imp.image_displayed_width();

        // Centering in widget when no scrolling (black bars around image)
        //
        // Round to pixel values to not have a half pixel offset to physical pixels
        // The offset would leading to a blurry output
        imp.round_f64(f64::max((widget_width - display_width) / 2.0, 0.))
    }

    pub fn image_rendering_y(&self) -> f64 {
        let imp = self.imp();
        let widget_height = imp.widget_height();
        let display_height = imp.image_displayed_height();
        imp.round_f64(f64::max((widget_height - display_height) / 2.0, 0.))
    }

    pub fn image_rendering_width(&self) -> f64 {
        let imp = self.imp();
        imp.round_f64(imp.image_displayed_width())
    }

    pub fn image_rendering_height(&self) -> f64 {
        let imp = self.imp();
        imp.round_f64(imp.image_displayed_height())
    }

    /// Convert widget coordinates to untransformed image coordinates
    pub fn widget_to_img_coord(&self, (cur_x, cur_y): (f64, f64)) -> (f64, f64) {
        let imp = self.imp();
        let zoom = imp.applicable_zoom();
        if !zoom.is_finite() || zoom <= 0. {
            return (0., 0.);
        }
        let dx = (cur_x - self.image_rendering_x() + imp.hadj_value()) / zoom;
        let dy = (cur_y - self.image_rendering_y() + imp.vadj_value()) / zoom;

        imp.disp_to_untrans_coord((dx, dy))
    }

    /// Convert untransformed image coordinates to drawn image coordinates
    pub fn img_to_draw_coord(&self, (img_x, img_y): (f64, f64)) -> (f64, f64) {
        let imp = self.imp();
        let zoom = imp.applicable_zoom();
        let (dx, dy) = imp.untrans_to_disp_coord((img_x, img_y));

        (dx * zoom, dy * zoom)
    }
}
