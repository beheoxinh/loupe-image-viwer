// Copyright (c) 2023-2025 Sophie Herold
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

use gufo::common::orientation::Rotation;

use super::*;
use crate::metadata;

impl imp::LpImage {
    pub(super) fn original_dimensions(&self) -> (i32, i32) {
        if let Some((width, height)) = self.frame_buffer.load().original_dimensions() {
            (width as i32, height as i32)
        } else {
            (0, 0)
        }
    }

    pub(super) fn untransformed_dimensions(&self) -> (i32, i32) {
        self.original_dimensions()
    }

    /// Returns `(sin(radians), cos(radians))` snapping near-zero/unit values at right angles.
    pub(super) fn snap_sin_cos(radians: f64) -> (f64, f64) {
        let snap = |v: f64| {
            if v.abs() < 1e-12 {
                0.
            } else if (v - 1.).abs() < 1e-12 {
                1.
            } else if (v + 1.).abs() < 1e-12 {
                -1.
            } else {
                v
            }
        };
        (snap(radians.sin()), snap(radians.cos()))
    }

    pub(super) fn rotation_sin_abs(rotation: f64) -> f64 {
        Self::snap_sin_cos(rotation.to_radians()).0.abs()
    }

    /// Image width with current zoom factor and rotation
    ///
    /// During rotation it is an interpolated size that does not
    /// represent the actual size. The size returned might well be
    /// larger than what can actually be displayed within the widget.
    pub fn image_displayed_width(&self) -> f64 {
        self.image_width(self.applicable_zoom())
    }

    pub fn image_displayed_height(&self) -> f64 {
        self.image_height(self.applicable_zoom())
    }

    pub fn image_width_for_rotation(&self, zoom: f64, rotation: f64) -> f64 {
        let (width, height) = self.untransformed_dimensions();

        let rotated = Self::rotation_sin_abs(rotation);

        ((1. - rotated) * width as f64 + rotated * height as f64) * zoom
    }

    pub fn image_height_for_rotation(&self, zoom: f64, rotation: f64) -> f64 {
        let (width, height) = self.untransformed_dimensions();

        let rotated = Self::rotation_sin_abs(rotation);

        ((1. - rotated) * height as f64 + rotated * width as f64) * zoom
    }

    pub fn image_width(&self, zoom: f64) -> f64 {
        self.image_width_for_rotation(zoom, self.obj().rotation())
    }

    pub fn image_height(&self, zoom: f64) -> f64 {
        self.image_height_for_rotation(zoom, self.obj().rotation())
    }

    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        self.obj()
            .connect_local("metadata-changed", false, move |_| {
                f();
                None
            });
    }

    pub(super) fn emmit_metadata_changed(&self) {
        self.obj().emit_by_name::<()>("metadata-changed", &[]);
    }

    pub(super) async fn reload_file_info(&self) {
        let obj = self.obj();

        if let Some(file) = obj.file() {
            let file_info = metadata::FileInfo::new(&file).await;
            if !obj.file().is_some_and(|f| f.equal(&file)) {
                return;
            }
            match file_info {
                Ok(file_info) => self.metadata.borrow_mut().set_file_info(file_info),
                Err(err) => tracing::warn!("Failed to load file information: {err}"),
            }
            self.emmit_metadata_changed();
        }
    }

    pub(super) fn image_size_available(&self) -> bool {
        let (w, h) = self.obj().image_size();
        w > 0 && h > 0
    }
}

impl LpImage {
    pub async fn reload_file_info(&self) {
        self.imp().reload_file_info().await;
    }

    pub fn file(&self) -> Option<gio::File> {
        self.imp().file.borrow().clone()
    }

    pub fn basename(&self) -> Option<String> {
        self.file()
            .and_then(|x| x.basename())
            .map(|x| x.display().to_string())
    }

    pub fn metadata(&self) -> impl Deref<Target = Metadata> + '_ {
        self.imp().metadata.borrow()
    }

    /// Image size of original image with EXIF rotation applied
    pub fn image_size(&self) -> (i32, i32) {
        let orientation = self.imp().metadata.borrow().orientation();
        let (x, y) = self.imp().original_dimensions();
        if orientation.rotate() == Rotation::_90 || orientation.rotate() == Rotation::_270 {
            (y, x)
        } else {
            (x, y)
        }
    }

    pub async fn can_trash(&self) -> bool {
        let Some(file) = self.file() else {
            return false;
        };

        if file.path().is_none() {
            // The trash portal only supports fds anyway
            return false;
        }

        let file_info = file
            .query_info_future(
                gio::FILE_ATTRIBUTE_ACCESS_CAN_TRASH,
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await;

        match file_info {
            Err(err) => {
                tracing::error!(
                    "Failed to obtain CAN_TRASH attribute for '{}': {err}",
                    file.uri()
                );
                // Assume we can't trash if we don't have any infos
                false
            }
            Ok(file_info) => {
                file_info.has_attribute(gio::FILE_ATTRIBUTE_ACCESS_CAN_TRASH)
                    && file_info.boolean(gio::FILE_ATTRIBUTE_ACCESS_CAN_TRASH)
            }
        }
    }
}
