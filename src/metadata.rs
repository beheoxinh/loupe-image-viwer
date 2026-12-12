// Copyright (c) 2022-2026 Sophie Herold
// Copyright (c) 2025 Alexandros Kosiaris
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

//! Metadata handling

mod file;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Mutex;

use chrono::prelude::*;
pub use file::FileInfo;
use glib::TimeZone;
use glycin::{Frame, FrameDetails, ImageDetails, MemoryFormat};
use gufo::common::datetime::DateTime;
use gufo::common::orientation::Orientation;
use gufo::common::{cicp, physical_dimension};

use crate::deps::*;
use crate::util;
use crate::util::gettext::*;

pub(crate) static LIBGWEATHER_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default, Debug)]
pub struct Metadata {
    mime_type: Option<String>,
    metadata: gufo::Metadata,
    has_image_metadata: bool,
    file_info: Option<FileInfo>,
    image_info: Option<glycin::ImageDetails>,
    frame_info: Option<FrameDetails>,
    memory_format: Option<MemoryFormat>,
    icc_profile: Option<moxcms::ColorProfile>,
    cicp: Option<cicp::Cicp>,
}

impl Metadata {
    fn set_exif_bytes(&mut self, bytes: Vec<u8>) {
        let result = self.metadata.add_raw_exif(bytes);

        if let Err(err) = &result {
            tracing::warn!("Failed to decode EXIF bytes: {err}");
        } else {
            self.has_image_metadata = true;
        }
    }

    fn set_xmp_bytes(&mut self, bytes: Vec<u8>) {
        let result = self.metadata.add_raw_xmp(bytes);

        if let Err(err) = &result {
            tracing::warn!("Failed to decode XMP bytes: {err}");
        } else {
            self.has_image_metadata = true;
        }
    }

    fn set_key_value(&mut self, key_value: BTreeMap<String, String>) {
        let has_entries = !key_value.is_empty();
        let result = self.metadata.add_key_value(key_value);

        if let Err(err) = &result {
            tracing::warn!("Failed to add key-value data: {err}");
        } else if has_entries {
            self.has_image_metadata = true;
        }
    }

    pub fn set_image_info(&mut self, image_info: ImageDetails) {
        if let Some(exif_raw) = image_info.metadata_exif() {
            self.set_exif_bytes(exif_raw.to_owned());
        }
        if let Some(xmp_raw) = image_info.metadata_xmp() {
            self.set_xmp_bytes(xmp_raw.to_owned());
        }
        if let Some(key_value) = image_info.metadata_key_value() {
            self.set_key_value(key_value.to_owned());
        }
        self.image_info = Some(image_info);
    }

    pub fn set_frame_metadata(&mut self, frame: &Frame) {
        self.frame_info = Some(frame.details().clone());
        self.memory_format = Some(frame.memory_format());
        if let Some(iccp) = frame.details().color_icc_profile() {
            match moxcms::ColorProfile::new_from_slice(iccp) {
                Err(err) => {
                    tracing::warn!("Couldn't parse color profile: {err}");
                }
                Ok(profile) => {
                    self.icc_profile = Some(profile);
                }
            }
        }
        self.cicp = frame.details().color_cicp();
    }

    pub fn set_file_info(&mut self, file_info: FileInfo) {
        self.file_info = Some(file_info);
    }

    pub fn set_mime_type(&mut self, mime_type: String) {
        self.mime_type = Some(mime_type);
    }

    pub fn merge(&mut self, other: Self) {
        let self_has_metadata = self.has_image_metadata
            || !self.metadata.is_empty()
            || self.metadata.pixel_density().is_some();
        let other_has_metadata = other.has_image_metadata
            || !other.metadata.is_empty()
            || other.metadata.pixel_density().is_some();
        if !self_has_metadata && other_has_metadata {
            self.metadata = other.metadata;
            self.has_image_metadata = true;
        }
        if self.file_info.is_none() {
            self.file_info = other.file_info;
        }
        if self.image_info.is_none() {
            self.image_info = other.image_info;
        }
        if self.mime_type.is_none() {
            self.mime_type = other.mime_type;
        }
        if self.frame_info.is_none() {
            self.frame_info = other.frame_info;
        }
        if self.memory_format.is_none() {
            self.memory_format = other.memory_format;
        }
        if self.icc_profile.is_none() {
            self.icc_profile = other.icc_profile;
        }
        if self.cicp.is_none() {
            self.cicp = other.cicp;
        }
    }

    pub fn mime_type(&self) -> Option<String> {
        self.mime_type.clone()
    }

    pub fn format_name(&self) -> Option<String> {
        self.image_info
            .as_ref()
            .and_then(|x| x.info_format_name().map(|x| x.to_string()))
            .or_else(|| self.mime_type())
    }

    pub fn alpha_channel(&self) -> Option<bool> {
        self.frame_info
            .as_ref()
            .and_then(|x| x.info_alpha_channel())
    }

    pub fn grayscale(&self) -> Option<bool> {
        self.frame_info.as_ref().and_then(|x| x.info_grayscale())
    }

    pub fn bit_depth(&self) -> Option<u8> {
        self.frame_info.as_ref().and_then(|x| x.info_bit_depth())
    }

    pub fn is_svg(&self) -> bool {
        self.mime_type
            .as_deref()
            .is_some_and(|mime_type| mime_type == "image/svg" || mime_type.starts_with("image/svg+"))
    }

    pub fn is_potentially_transparent(&self) -> bool {
        self.memory_format.is_some_and(|x| x.has_alpha())
    }

    pub fn transformations_applied(&self) -> bool {
        self.image_info
            .as_ref()
            .map(|x| x.transformation_ignore_exif())
            .unwrap_or(false)
    }

    pub fn orientation(&self) -> Orientation {
        if self.transformations_applied() {
            // HEIF library already does it's transformations on its own
            Orientation::Id
        } else {
            self.metadata.orientation().unwrap_or(Orientation::Id)
        }
    }

    pub fn file_name(&self) -> Option<String> {
        self.file_info.as_ref().map(|x| x.display_name.to_string())
    }

    /// Original host path inside flatpaks obtained via xattr
    pub fn host_path(&self) -> Option<PathBuf> {
        self.file_info
            .as_ref()
            .and_then(|x| x.host_path.as_ref())
            .and_then(|x| PathBuf::from_str(x.as_str()).ok())
    }

    pub fn file_size(&self) -> Option<String> {
        self.file_info
            .as_ref()
            .and_then(|x| x.file_size)
            .map(|x| glib::format_size(x).to_string())
    }

    pub fn file_created(&self) -> Option<String> {
        self.file_info
            .as_ref()
            .and_then(|x| x.created.as_ref())
            .and_then(util::datetime_fmt)
    }

    pub fn file_modified(&self) -> Option<String> {
        self.file_info
            .as_ref()
            .and_then(|x| x.modified.as_ref())
            .and_then(util::datetime_fmt)
    }

    pub fn originally_created(&self) -> Option<String> {
        if let Some(date_time) = &self.metadata.date_time_original() {
            let glib_date_time = match date_time {
                DateTime::Naive(naive) => glib::DateTime::from_local(
                    naive.year(),
                    naive.month() as i32,
                    naive.day() as i32,
                    naive.hour() as i32,
                    naive.minute() as i32,
                    naive.second() as f64,
                )
                .ok(),
                DateTime::FixedOffset(fixed) => {
                    let naive = fixed.naive_local();
                    glib::DateTime::new(
                        &TimeZone::from_offset(fixed.timezone().local_minus_utc()),
                        naive.year(),
                        naive.month() as i32,
                        naive.day() as i32,
                        naive.hour() as i32,
                        naive.minute() as i32,
                        naive.second() as f64,
                    )
                    .ok()
                }
            };

            if let Some(glib_date_time) = glib_date_time {
                util::datetime_fmt(&glib_date_time)
            } else {
                Some(date_time.to_string())
            }
        } else {
            None
        }
    }

    pub fn user_comment(&self) -> Option<String> {
        self.metadata.user_comment()
    }

    fn format_positive_f64(value: f64) -> Option<String> {
        if !value.is_finite() || value <= 0.0 {
            return None;
        }
        let rounded = (value * 100.0).round() / 100.0;
        if !rounded.is_finite() || rounded <= 0.0 {
            return None;
        }
        Some(rounded.to_string())
    }

    fn rational_positive_str(rational: gufo::common::types::Rational<u32>) -> Option<String> {
        if rational.denominator == 0 || rational.numerator == 0 {
            return None;
        }
        Self::format_positive_f64(rational.as_f64())
    }

    pub fn f_number(&self) -> Option<String> {
        let f_number = self.metadata.f_number()?;
        let formatted = Self::format_positive_f64(f64::from(f_number))?;
        Some(
            // Translators: Display of the f-number <https://en.wikipedia.org/wiki/F-number>. {} will be replaced with the number
            gettext_f(r"\u{192}\u{2215}{}", [formatted]),
        )
    }

    pub fn exposure_time(&self) -> Option<String> {
        let exposure_time = self.metadata.exposure_time()?;
        if exposure_time.denominator == 0 || exposure_time.numerator == 0 {
            return None;
        }
        let speed = exposure_time.as_f64();
        if !speed.is_finite() || speed <= 0.0 {
            return None;
        }
        if speed <= 0.5 {
            let inv = 1.0 / speed;
            if !inv.is_finite() {
                return None;
            }
            let exposure = format!("{inv:.0}");
            // Translators: Fractional exposure time (photography) in seconds
            Some(gettext_f(r"1\u{2215}{}\u{202F}s", [exposure]))
        } else {
            let exposure = if speed < 5. {
                format!("{speed:.1}")
            } else {
                format!("{speed:.0}")
            };
            // Translators: Exposure time (photography) in seconds
            Some(gettext_f(r"{}\u{202F}s", [exposure]))
        }
    }

    pub fn iso(&self) -> Option<String> {
        self.metadata.iso_speed_rating().map(|iso| iso.to_string())
    }

    pub fn focal_length(&self) -> Option<String> {
        let focal_length = self.metadata.focal_length()?;
        let formatted = Self::rational_positive_str(focal_length)?;
        Some(gettext_f(r"{}\u{202F}mm", [formatted]))
    }

    /// Combined maker and model info
    pub fn maker_model(&self) -> Option<String> {
        let model = self
            .model()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let maker = self
            .maker()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        match (maker, model) {
            (Some(maker), Some(model)) => {
                // This is to avoid doubling the maker name
                // Canon for example also puts "Canon" in the model as well
                // NIKON sometimes puts "NIKON" in model and "NIKON CORPORATION" in maker
                let same_first_word = model
                    .split_whitespace()
                    .next()
                    .zip(maker.split_whitespace().next())
                    .is_some_and(|(m, k)| m.eq_ignore_ascii_case(k));
                if same_first_word {
                    Some(model)
                } else {
                    Some(format!("{maker} {model}"))
                }
            }
            (None, Some(model)) => Some(model),
            (Some(maker), None) => Some(maker),
            (None, None) => None,
        }
    }

    pub fn model(&self) -> Option<String> {
        self.metadata.model()
    }

    pub fn maker(&self) -> Option<String> {
        self.metadata.make()
    }

    pub fn camera_owner_name(&self) -> Option<String> {
        self.metadata.camera_owner_name()
    }

    pub fn creator(&self) -> Option<String> {
        self.metadata.creator()
    }

    pub fn lens(&self) -> Option<String> {
        if let Some(lens) = self.metadata.lens_specification()
            && let Some(min_focal) = Self::rational_positive_str(lens.min_focal_length)
            && let Some(max_focal) = Self::rational_positive_str(lens.max_focal_length)
            && let Some(min_f_min) =
                Self::rational_positive_str(lens.min_f_number_min_focal_length)
            && let Some(min_f_max) =
                Self::rational_positive_str(lens.min_f_number_max_focal_length)
        {
            let mut s = if min_focal == max_focal {
                format!("{min_focal}\u{202F}mm")
            } else {
                format!("{min_focal}–{max_focal}\u{202F}mm")
            };

            if min_f_min == min_f_max {
                s.push_str(&format!(" \u{192}\u{2215}{min_f_min}"));
            } else {
                s.push_str(&format!(" \u{192}\u{2215}{min_f_min}–{min_f_max}"));
            }

            Some(s)
        } else {
            self.metadata.lens_model()
        }
    }

    pub fn rights(&self) -> Option<String> {
        self.metadata.rights()
    }

    pub fn software(&self) -> Option<String> {
        self.metadata.software()
    }

    fn valid_gps_coords(lat: f64, lon: f64) -> bool {
        lat.is_finite()
            && lon.is_finite()
            && (-90.0..=90.0).contains(&lat)
            && (-180.0..=180.0).contains(&lon)
    }

    pub fn gps_location(&self) -> Option<gufo::common::geography::Location> {
        self.metadata
            .gps_location()
            .filter(|location| Self::valid_gps_coords(location.lat.0, location.lon.0))
    }

    /// Returns validated `(latitude, longitude)` coordinates as a `Send`-safe tuple.
    pub fn gps_location_coords(&self) -> Option<(f64, f64)> {
        self.gps_location()
            .map(|location| (location.lat.0, location.lon.0))
    }

    /// Formats GPS coordinates as localized degrees/minutes/seconds text.
    pub fn format_gps_location(location: &gufo::common::geography::Location) -> String {
        let (lat_ref, (lat_deg, lat_min, lat_sec)) = location.lat_ref_deg_min_sec();

        let lat_ref = match lat_ref {
            gufo::common::geography::LatRef::North => {
                // Translators: short for "north" in GPS coordinate
                gettext("N")
            }
            gufo::common::geography::LatRef::South => {
                // Translators: short for "south" in GPS coordinate
                gettext("S")
            }
        };

        let (lon_ref, (lon_deg, lon_min, lon_sec)) = location.lon_ref_deg_min_sec();

        let lon_ref = match lon_ref {
            gufo::common::geography::LonRef::East => {
                // Translators: short for "east" in GPS coordinate
                gettext("E")
            }
            gufo::common::geography::LonRef::West => {
                // Translators: short for "west" in GPS coordinate
                gettext("W")
            }
        };

        let lat = format!("{lat_deg}° {lat_min}′ {lat_sec:05.2}″ {lat_ref}");
        let lon = format!("{lon_deg}° {lon_min}′ {lon_sec:05.2}″ {lon_ref}");
        format!("{lat}\n{lon}")
    }

    pub fn gps_location_display(&self) -> Option<String> {
        self.gps_location()
            .as_ref()
            .map(Self::format_gps_location)
    }

    /// Resolves `"City, Country"` for validated `(lat, lon)` coordinates, falling
    /// back to formatted DMS coordinates.
    ///
    /// Thread safety: operates solely on `Send`-safe `f64` inputs without
    /// accessing or mutating UI state, so callers can safely invoke it inside
    /// `gio::spawn_blocking`.
    pub fn gps_location_place_from_coords(lat: f64, lon: f64) -> Option<String> {
        if !Self::valid_gps_coords(lat, lon) {
            return None;
        }

        let city_country = {
            let _guard = LIBGWEATHER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            libgweather::Location::world().and_then(|world| {
                let nearest_city = world.find_nearest_city(lat, lon);
                let location_exact = libgweather::Location::new_detached("", None, lat, lon);

                // do not use city if more than 15 km away
                if nearest_city.distance(&location_exact) < 15.
                    && let (Some(city), Some(country)) =
                        (nearest_city.city_name(), nearest_city.country_name())
                {
                    Some(format!("{city}, {country}"))
                } else {
                    None
                }
            })
        };
        if let Some(place) = city_country {
            return Some(place);
        }

        let location = gufo::common::geography::Location::new_from_coord(
            gufo::common::geography::Coord(lat),
            gufo::common::geography::Coord(lon),
        );
        Some(Self::format_gps_location(&location))
    }

    /// Outputs location as "City, County" if possible
    ///
    /// Falls back to coordinates
    pub fn gps_location_place(&self) -> Option<String> {
        let (lat, lon) = self.gps_location_coords()?;
        Self::gps_location_place_from_coords(lat, lon)
    }

    pub fn pixel_density(&self) -> Option<physical_dimension::PixelDensity> {
        self.frame_info.as_ref().and_then(|x| x.pixel_density())
    }

    pub fn physical_size(&self) -> Option<physical_dimension::PhysicalSize> {
        self.frame_info.as_ref().and_then(|x| x.physical_size())
    }

    pub fn icc_profile_description(&self) -> Option<String> {
        if self.prefer_cicp() && self.cicp.is_some() {
            return None;
        }

        if let Some(icc_profile) = &self.icc_profile {
            icc_profile.description.as_ref().and_then(Self::icc_string)
        } else {
            None
        }
    }

    fn clean_icc_str(s: &str) -> Option<String> {
        let s = s.replace('\0', "");
        let s = s.trim();
        if s.is_empty() {
            None
        } else {
            Some(s.to_owned())
        }
    }

    fn icc_string(text: &moxcms::ProfileText) -> Option<String> {
        match text {
            moxcms::ProfileText::Description(desc) => Self::clean_icc_str(&desc.unicode_string)
                .or_else(|| Self::clean_icc_str(&desc.ascii_string))
                .or_else(|| Self::clean_icc_str(&desc.mac_string)),
            moxcms::ProfileText::Localizable(local) => {
                local.iter().find_map(|x| Self::clean_icc_str(&x.value))
            }
            moxcms::ProfileText::PlainString(s) => Self::clean_icc_str(s),
        }
    }

    pub fn cicp_description(&self) -> Option<String> {
        if !self.prefer_cicp() && self.icc_profile_description().is_some() {
            return None;
        }

        let cicp = self.cicp?;

        let primaries = match cicp.color_primaries {
            cicp::ColorPrimaries::DciP3 => gettext("DCI P3"),
            cicp::ColorPrimaries::DisplayP3 => gettext("Display P3"),
            cicp::ColorPrimaries::Rec2020 => gettext("Rec.2020"),
            cicp::ColorPrimaries::Srgb => gettext("sRGB"),
            cicp::ColorPrimaries::Unspecified => gettext("Unspecified"),
            cicp::ColorPrimaries::Unknown(n) => gettext_f("Unknown ({})", [n.to_string()]),
            _ => String::new(),
        };

        let transfer = match cicp.transfer_characteristics {
            cicp::TransferCharacteristics::Bt709 => gettext("BT.709"),
            cicp::TransferCharacteristics::Unspecified => gettext("Unspecified"),
            cicp::TransferCharacteristics::Bt470M => gettext("BT.470 M"),
            cicp::TransferCharacteristics::Bt470BG => gettext("BT.470 B/G"),
            cicp::TransferCharacteristics::Bt601 => gettext("BT.601"),
            cicp::TransferCharacteristics::Linear => gettext("Linear"),
            cicp::TransferCharacteristics::Srgb => gettext("sRGB"),
            cicp::TransferCharacteristics::Bt709Bit10 => gettext("BT.2020 (10-bit)"),
            cicp::TransferCharacteristics::Bt709Bit12 => gettext("BT.2020 (12-bit)"),
            cicp::TransferCharacteristics::Pq => gettext("PQ"),
            cicp::TransferCharacteristics::Dci => gettext("DCI"),
            cicp::TransferCharacteristics::Hlg => gettext("HLG"),
            cicp::TransferCharacteristics::Unknown(n) => gettext_f("Unknown ({})", [n.to_string()]),
            _ => String::new(),
        };

        let coefficients = match cicp.matrix_coefficients {
            cicp::MatrixCoefficients::Identity => String::new(),
            cicp::MatrixCoefficients::ICtCp => gettext("ICtCp"),
            cicp::MatrixCoefficients::Unspecified => gettext("Unspecified"),
            cicp::MatrixCoefficients::Unknown(n) => gettext_f("Unknown ({})", [n.to_string()]),
            _ => String::new(),
        };

        let parts: Vec<String> = [primaries, transfer, coefficients]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();

        if parts.is_empty() {
            None
        } else {
            Some(parts.join(", "))
        }
    }

    pub fn prefer_cicp(&self) -> bool {
        !matches!(
            self.frame_info
                .as_ref()
                .map(|x| x.color_profile_preference()),
            Some(glycin::ColorProfilePreference::IccProfile)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_preserves_key_value_when_second_metadata_is_empty() {
        let mut base = Metadata::default();
        let mut kv = std::collections::BTreeMap::new();
        kv.insert("Author".to_string(), "Alice".to_string());
        kv.insert("Comment".to_string(), "Hello".to_string());
        base.set_key_value(kv);

        let empty_frame_meta = Metadata::default();
        base.merge(empty_frame_meta);

        assert_eq!(base.user_comment().as_deref(), Some("Hello"));
    }

    #[test]
    fn format_positive_helpers_reject_zero_and_non_finite() {
        assert_eq!(Metadata::format_positive_f64(0.0), None);
        assert_eq!(Metadata::format_positive_f64(-2.8), None);
        assert_eq!(Metadata::format_positive_f64(f64::NAN), None);
        assert_eq!(Metadata::format_positive_f64(f64::INFINITY), None);
        assert_eq!(
            Metadata::format_positive_f64(2.8000002),
            Some("2.8".to_string())
        );
        assert_eq!(Metadata::format_positive_f64(50.0), Some("50".to_string()));
    }

    #[test]
    fn cicp_description_formats_hlg_and_linear_without_trailing_comma() {
        let meta = Metadata {
            cicp: Some(cicp::Cicp {
                color_primaries: cicp::ColorPrimaries::Rec2020,
                transfer_characteristics: cicp::TransferCharacteristics::Hlg,
                matrix_coefficients: cicp::MatrixCoefficients::Identity,
                video_full_range_flag: cicp::VideoRangeFlag::Full,
            }),
            ..Default::default()
        };
        let desc = meta.cicp_description().expect("HLG CICP description");
        assert!(desc.contains("HLG"), "got: {desc}");
        assert!(!desc.ends_with(", "), "trailing comma in: {desc}");
    }

    #[test]
    fn gps_location_place_from_coords_rejects_invalid_coordinates() {
        assert_eq!(Metadata::gps_location_place_from_coords(f64::NAN, 0.0), None);
        assert_eq!(Metadata::gps_location_place_from_coords(91.0, 0.0), None);
        assert_eq!(Metadata::gps_location_place_from_coords(0.0, -181.0), None);
    }
}
