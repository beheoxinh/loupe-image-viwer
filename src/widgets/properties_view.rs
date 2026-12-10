// Copyright (c) 2022-2026 Sophie Herold
// Copyright (c) 2022 Christopher Davis
// Copyright (c) 2024 Lukáš Tyrychtr
// Copyright (c) 2024 Fina Wilke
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
use std::sync::Mutex;

use adw::prelude::*;
use adw::subclass::prelude::*;
use glib::Properties;
use gtk::CompositeTemplate;
use gufo::common::orientation::Rotation;
use gufo::common::physical_dimension::{self, PhysicalDimensionUnit};

use crate::deps::*;
use crate::metadata::Metadata;
use crate::util::gettext::*;
use crate::util::root::ParentWindow;
use crate::util::{self};
use crate::widgets::image::LpImage;

const FALLBACK: &str = "–";
static LIBGWEATHER_LOCK: Mutex<()> = Mutex::new(());

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate, Properties)]
    #[properties(wrapper_type = super::LpPropertiesView)]
    #[template(file = "properties_view.ui")]
    pub struct LpPropertiesView {
        #[property(nullable, set = Self::set_image, get)]
        image: RefCell<Option<LpImage>>,
        image_signals: OnceCell<glib::SignalGroup>,
        folder_query_id: Cell<u64>,
        needs_update: Cell<bool>,
        update_source: RefCell<Option<glib::SourceId>>,
        parent_folder_cache: RefCell<Option<(glib::GString, String)>>,

        #[template_child]
        hero_card: TemplateChild<gtk::Box>,
        #[template_child]
        hero_filename: TemplateChild<gtk::Label>,
        #[template_child]
        stat_dimensions: TemplateChild<gtk::Label>,
        #[template_child]
        stat_format: TemplateChild<gtk::Label>,
        #[template_child]
        stat_file_size: TemplateChild<gtk::Label>,
        #[template_child]
        stat_color: TemplateChild<gtk::Label>,
        #[template_child]
        camera_summary_box: TemplateChild<gtk::Box>,
        #[template_child]
        camera_summary_label: TemplateChild<gtk::Label>,

        #[template_child]
        folder: TemplateChild<adw::ActionRow>,
        #[template_child]
        folder_button: TemplateChild<gtk::Button>,
        #[template_child]
        uri: TemplateChild<adw::ActionRow>,

        #[template_child]
        image_size: TemplateChild<adw::ActionRow>,
        #[template_child]
        physical_size: TemplateChild<adw::ActionRow>,
        #[template_child]
        pixel_density: TemplateChild<adw::ActionRow>,
        #[template_child]
        image_format: TemplateChild<adw::ActionRow>,
        #[template_child]
        file_size: TemplateChild<adw::ActionRow>,

        #[template_child]
        dates: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        file_created: TemplateChild<adw::ActionRow>,
        #[template_child]
        file_modified: TemplateChild<adw::ActionRow>,

        #[template_child]
        details: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        location: TemplateChild<adw::ActionRow>,
        #[template_child]
        originally_created: TemplateChild<adw::ActionRow>,
        #[template_child]
        creator: TemplateChild<adw::ActionRow>,
        #[template_child]
        rights: TemplateChild<adw::ActionRow>,
        #[template_child]
        user_comment: TemplateChild<adw::ActionRow>,
        #[template_child]
        aperture: TemplateChild<adw::ActionRow>,
        #[template_child]
        exposure: TemplateChild<adw::ActionRow>,
        #[template_child]
        iso: TemplateChild<adw::ActionRow>,
        #[template_child]
        focal_length: TemplateChild<adw::ActionRow>,
        #[template_child]
        maker_model: TemplateChild<adw::ActionRow>,
        #[template_child]
        lens: TemplateChild<adw::ActionRow>,
        #[template_child]
        software: TemplateChild<adw::ActionRow>,
        #[template_child]
        icc_profile: TemplateChild<adw::ActionRow>,
        #[template_child]
        cicp: TemplateChild<adw::ActionRow>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LpPropertiesView {
        const NAME: &'static str = "LpPropertiesView";
        type Type = super::LpPropertiesView;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);

            klass.install_action_async("properties.open-folder", None, |obj, _, _| async move {
                obj.imp().open_directory().await;
            });

            klass.install_action("properties.copy-location", None, move |obj, _, _| {
                obj.imp().copy_location();
            });

            klass.install_action("properties.open-location", None, move |obj, _, _| {
                obj.imp().open_location();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for LpPropertiesView {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            let image_signals = self.image_signals();

            image_signals.connect_notify_local(
                Some("image-size-available"),
                glib::clone!(
                    #[weak]
                    obj,
                    move |_, _| obj.imp().schedule_update()
                ),
            );

            image_signals.connect_local(
                "metadata-changed",
                false,
                glib::clone!(
                    #[weak]
                    obj,
                    #[upgrade_or_default]
                    move |_| {
                        obj.imp().schedule_update();
                        None
                    }
                ),
            );

            obj.connect_map(|obj| obj.imp().flush_pending_update());

            self.folder_button
                .reset_relation(gtk::AccessibleRelation::LabelledBy);
            self.folder_button
                .reset_relation(gtk::AccessibleRelation::DescribedBy);

            self.schedule_update();
        }

        fn dispose(&self) {
            if let Some(source) = self.update_source.take() {
                source.remove();
            }
            if let Some(signals) = self.image_signals.get() {
                signals.set_target(None::<&LpImage>);
            }
            self.image.take();
        }

        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }

        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }
    }

    impl WidgetImpl for LpPropertiesView {}
    impl BinImpl for LpPropertiesView {}

    impl LpPropertiesView {
        fn set_image(&self, image: Option<LpImage>) {
            self.image.replace(image.clone());
            self.image_signals().set_target(image.as_ref());
            self.schedule_update();
        }

        fn schedule_update(&self) {
            let obj = self.obj();
            self.needs_update.set(true);

            if !obj.is_mapped() || self.update_source.borrow().is_some() {
                return;
            }

            let source = glib::idle_add_local_once(glib::clone!(
                #[weak]
                obj,
                move || {
                    let imp = obj.imp();
                    imp.update_source.take();
                    if obj.is_mapped() && imp.needs_update.replace(false) {
                        imp.update();
                    }
                }
            ));
            self.update_source.replace(Some(source));
        }

        fn flush_pending_update(&self) {
            if self.needs_update.replace(false) {
                if let Some(source) = self.update_source.take() {
                    source.remove();
                }
                self.update();
            }
        }

        fn image_signals(&self) -> &glib::SignalGroup {
            self.image_signals
                .get_or_init(glib::SignalGroup::new::<LpImage>)
        }

        fn path_parent_name(path: &std::path::Path) -> Option<String> {
            let parent = path.parent()?;
            if parent.as_os_str().is_empty() {
                return None;
            }
            Some(
                parent
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| parent.to_string_lossy().into_owned()),
            )
        }

        fn reset(&self) {
            let obj = self.obj();
            self.folder_query_id
                .set(self.folder_query_id.get().wrapping_add(1));

            obj.action_set_enabled("properties.open-folder", false);
            obj.action_set_enabled("properties.copy-location", false);
            obj.action_set_enabled("properties.open-location", false);

            for row in [
                &self.folder,
                &self.uri,
                &self.image_size,
                &self.physical_size,
                &self.pixel_density,
                &self.image_format,
                &self.file_size,
                &self.file_created,
                &self.file_modified,
                &self.location,
                &self.originally_created,
                &self.creator,
                &self.rights,
                &self.user_comment,
                &self.aperture,
                &self.exposure,
                &self.iso,
                &self.focal_length,
                &self.maker_model,
                &self.lens,
                &self.software,
                &self.icc_profile,
                &self.cicp,
            ] {
                Self::update_row(row, None::<&str>);
            }

            self.dates.set_visible(false);
            self.details.set_visible(false);

            for label in [
                &self.hero_filename,
                &self.stat_dimensions,
                &self.stat_format,
                &self.stat_file_size,
                &self.stat_color,
            ] {
                Self::update_label(label, None::<&str>);
            }
            if let Some(stats_box) = self.stat_dimensions.parent() {
                stats_box.set_visible(false);
            }
            self.camera_summary_label.set_label("");
            self.camera_summary_box.set_visible(false);
            self.hero_card.set_visible(false);
        }

        fn update(&self) {
            let obj = self.obj();

            let Some(image) = obj.image() else {
                self.reset();
                return;
            };
            let Some(file) = image.file() else {
                self.reset();
                return;
            };

            let metadata = image.metadata();
            let query_id = self.folder_query_id.get().wrapping_add(1);
            self.folder_query_id.set(query_id);

            // Folder & URI
            // The portal only supports opening folders of files that have a path
            obj.action_set_enabled("properties.open-folder", file.path().is_some());
            if let Some(host_path) = metadata.host_path() {
                let parent = Self::path_parent_name(&host_path);
                let has_folder = Self::update_row(&self.folder, parent);
                let uri = (!has_folder).then(|| file.uri());
                Self::update_row(&self.uri, uri);
            } else if let Some(parent_file) = file.parent() {
                let parent_uri = parent_file.uri();
                let cached_folder = self
                    .parent_folder_cache
                    .borrow()
                    .as_ref()
                    .filter(|(uri, _)| *uri == parent_uri)
                    .map(|(_, name)| name.clone());

                if let Some(display_name) = cached_folder {
                    let has_folder = Self::update_row(&self.folder, Some(display_name));
                    let uri = (!has_folder).then(|| file.uri());
                    Self::update_row(&self.uri, uri);
                } else {
                    let immediate_folder = file.path().as_deref().and_then(Self::path_parent_name);
                    Self::update_row(&self.folder, immediate_folder);
                    Self::update_row(&self.uri, None::<&str>);

                    let image_weak = image.downgrade();
                    let file_clone = file.clone();
                    let parent_uri_clone = parent_uri.clone();
                    glib::spawn_future_local(glib::clone!(
                        #[weak]
                        obj,
                        async move {
                            let display_name = parent_file
                                .query_info_future(
                                    gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME,
                                    gio::FileQueryInfoFlags::NONE,
                                    glib::Priority::DEFAULT,
                                )
                                .await
                                .ok()
                                .map(|info| info.display_name());

                            let imp = obj.imp();
                            if let Some(ref name) = display_name {
                                *imp.parent_folder_cache.borrow_mut() =
                                    Some((parent_uri_clone, name.to_string()));
                            }

                            if imp.folder_query_id.get() != query_id {
                                return;
                            }
                            let Some(expected_image) = image_weak.upgrade() else {
                                return;
                            };
                            let Some(current_image) = obj.image() else {
                                return;
                            };
                            if current_image != expected_image
                                || current_image.file().as_ref() != Some(&file_clone)
                            {
                                return;
                            }

                            let has_folder = Self::update_row(&imp.folder, display_name);
                            let uri = (!has_folder).then(|| file_clone.uri());
                            Self::update_row(&imp.uri, uri);
                        }
                    ));
                }
            } else {
                Self::update_row(&self.folder, None::<&str>);
                Self::update_row(&self.uri, Some(file.uri()));
            }

            let gps_location = metadata.gps_location();
            let gps_display = metadata.gps_location_display();
            let has_gps = gps_location.is_some();
            obj.action_set_enabled("properties.copy-location", has_gps);
            obj.action_set_enabled("properties.open-location", has_gps);

            // Image info
            let image_size = self.image_size();
            let physical_size = self.physical_size();
            let file_size = metadata.file_size();
            Self::update_row(&self.image_size, image_size.as_deref());
            Self::update_row(&self.physical_size, physical_size.as_deref());
            Self::update_row(&self.pixel_density, self.pixel_density());
            Self::update_row(&self.image_format, self.format_name());
            Self::update_row(&self.file_size, file_size.as_deref());

            // Dates
            let has_dates = [
                Self::update_row(&self.file_created, metadata.file_created()),
                Self::update_row(&self.file_modified, metadata.file_modified()),
            ]
            .into_iter()
            .any(|x| x);
            self.dates.set_visible(has_dates);

            // Details (EXIF)
            let aperture = metadata.f_number();
            let exposure = metadata.exposure_time();
            let iso = metadata.iso();
            let focal_length = metadata.focal_length();
            let icc_profile = metadata.icc_profile_description();
            let cicp = metadata.cicp_description();

            let has_details = [
                Self::update_row(&self.location, gps_display.as_deref()),
                Self::update_row(&self.originally_created, metadata.originally_created()),
                Self::update_row(&self.creator, metadata.creator()),
                Self::update_row(&self.rights, metadata.rights()),
                Self::update_row(&self.user_comment, metadata.user_comment()),
                Self::update_row(&self.aperture, aperture.as_deref()),
                Self::update_row(&self.exposure, exposure.as_deref()),
                Self::update_row(&self.iso, iso.as_deref()),
                Self::update_row(&self.focal_length, focal_length.as_deref()),
                Self::update_row(&self.maker_model, metadata.maker_model()),
                Self::update_row(&self.lens, metadata.lens()),
                Self::update_row(&self.software, metadata.software()),
                Self::update_row(&self.icc_profile, icc_profile.as_deref()),
                Self::update_row(&self.cicp, cicp.as_deref()),
            ]
            .iter()
            .any(|x| *x);
            self.details.set_visible(has_details);

            if let Some(loc) = gps_location {
                let lat = loc.lat.0;
                let lon = loc.lon.0;
                if lat.is_finite()
                    && lon.is_finite()
                    && (-90.0..=90.0).contains(&lat)
                    && (-180.0..=180.0).contains(&lon)
                {
                    let image_weak = image.downgrade();
                    let file_clone = file.clone();
                    glib::spawn_future_local(glib::clone!(
                        #[weak]
                        obj,
                        async move {
                            let place = gio::spawn_blocking(move || {
                                let _guard = LIBGWEATHER_LOCK
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                let world = libgweather::Location::world()?;
                                let nearest_city = world.find_nearest_city(lat, lon);
                                let location_exact =
                                    libgweather::Location::new_detached("", None, lat, lon);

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
                            .await
                            .ok()
                            .flatten();

                            let imp = obj.imp();
                            if imp.folder_query_id.get() != query_id {
                                return;
                            }
                            let Some(expected_image) = image_weak.upgrade() else {
                                return;
                            };
                            let Some(current_image) = obj.image() else {
                                return;
                            };
                            if current_image != expected_image
                                || current_image.file().as_ref() != Some(&file_clone)
                            {
                                return;
                            }

                            if let Some(place) = place {
                                Self::update_row(&imp.location, Some(place));
                                imp.details.set_visible(true);
                            }
                        }
                    ));
                }
            }

            // Hero card
            let filename = metadata
                .file_name()
                .or_else(|| file.basename().map(|p| p.to_string_lossy().into_owned()));
            let has_filename = Self::update_label(&self.hero_filename, filename.as_deref());

            let dimensions = image_size.or(physical_size);
            let format = metadata.format_name();
            let color = icc_profile.as_deref().or(cicp.as_deref());

            let has_stats = [
                Self::update_label(&self.stat_dimensions, dimensions.as_deref()),
                Self::update_label(&self.stat_format, format.as_deref()),
                Self::update_label(&self.stat_file_size, file_size.as_deref()),
                Self::update_label(&self.stat_color, color),
            ]
            .into_iter()
            .any(|x| x);
            if let Some(stats_box) = self.stat_dimensions.parent() {
                stats_box.set_visible(has_stats);
            }

            let iso_str = iso.map(|iso| gettext_f("ISO {}", [iso]));
            let camera_parts: Vec<String> = [aperture, exposure, iso_str, focal_length]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect();
            let camera_summary = (!camera_parts.is_empty()).then(|| camera_parts.join(" • "));
            let has_camera =
                Self::update_label(&self.camera_summary_label, camera_summary.as_deref());
            self.camera_summary_box.set_visible(has_camera);

            self.hero_card
                .set_visible(has_filename || has_stats || has_camera);
        }

        fn update_label(label: &gtk::Label, value: Option<impl AsRef<str>>) -> bool {
            if let Some(value) = value
                .as_ref()
                .map(AsRef::as_ref)
                .filter(|v| !v.is_empty())
            {
                label.set_label(value);
                label.set_visible(true);
                true
            } else {
                label.set_label("");
                label.set_visible(false);
                false
            }
        }

        fn update_row(row: &adw::ActionRow, value: Option<impl AsRef<str>>) -> bool {
            if let Some(value) = value {
                row.set_subtitle(value.as_ref());
                row.set_visible(true);
                true
            } else {
                row.set_subtitle(FALLBACK);
                row.set_visible(false);
                false
            }
        }

        fn format_name(&self) -> Option<String> {
            let image = self.image.borrow();
            let image = image.as_ref()?;
            let metadata = image.metadata();

            let mut format = match metadata.format_name() {
                Some(name) => name,
                None if image.is_loaded() || image.is_error() => gettext("Unknown"),
                None => return None,
            };

            if metadata.alpha_channel().unwrap_or(false) {
                // Translators: Addition of image being transparent to format name
                format.push_str(&gettext(", transparent"));
            }

            if metadata.grayscale().unwrap_or(false) {
                // Translators: Addition of image being grayscale to format name
                format.push_str(&gettext(", grayscale"));
            }

            if let Some(bit_depth) = metadata.bit_depth() {
                // Translators: Addition of bit size to format name
                format.push_str(&gettext_f(r", {}\u{202F}bit", [bit_depth.to_string()]));
            }

            Some(format)
        }

        fn oriented_pixel_density(metadata: &Metadata) -> Option<physical_dimension::PixelDensity> {
            let pixel_density = metadata.pixel_density()?;
            let dpi = pixel_density.dpi();
            let x = dpi.x().value();
            let y = dpi.y().value();
            if !x.is_finite() || !y.is_finite() || x <= 0.0 || y <= 0.0 {
                return None;
            }
            if matches!(
                metadata.orientation().rotate(),
                Rotation::_90 | Rotation::_270
            ) {
                Some(physical_dimension::PixelDensity::new(
                    pixel_density.y(),
                    pixel_density.x(),
                ))
            } else {
                Some(pixel_density)
            }
        }

        fn image_size(&self) -> Option<String> {
            let obj = self.obj();
            let image = obj.image()?;
            let has_valid_physical_size = image.metadata().physical_size().is_some_and(|ps| {
                ps.x.value().is_finite()
                    && ps.y.value().is_finite()
                    && ps.x.value() > 0.0
                    && ps.y.value() > 0.0
            });

            if !has_valid_physical_size {
                let (width, height) = image.image_size();
                if width > 0 && height > 0 {
                    Some(
                        // Translators: Image "<width> x <height>"
                        gettext_f(
                            r"{}\u{202F}\u{D7}\u{202F}{}",
                            [width.to_string(), height.to_string()],
                        ),
                    )
                } else {
                    None
                }
            } else {
                None
            }
        }

        fn physical_size(&self) -> Option<String> {
            let obj = self.obj();
            let image = obj.image()?;
            let (width, height) = image.image_size();
            if width <= 0 || height <= 0 {
                return None;
            }
            let metadata = image.metadata();

            let default_unit = if util::locale_uses_inch() {
                PhysicalDimensionUnit::Inch
            } else {
                PhysicalDimensionUnit::Centimeter
            };

            let physical_size = metadata
                .physical_size()
                .map(|ps| {
                    if matches!(
                        metadata.orientation().rotate(),
                        Rotation::_90 | Rotation::_270
                    ) {
                        physical_dimension::PhysicalSize::new(ps.y, ps.x)
                    } else {
                        ps
                    }
                })
                .or_else(|| {
                    Self::oriented_pixel_density(&metadata).map(|x| {
                        x.physical_size(width as u32, height as u32)
                            .convert(default_unit)
                    })
                })?;

            if !physical_size.x.value().is_finite()
                || !physical_size.y.value().is_finite()
                || physical_size.x.value() <= 0.0
                || physical_size.y.value() <= 0.0
            {
                return None;
            }

            const ROUND: f64 = 100.;
            let x = (physical_size.x.value() * ROUND).round() / ROUND;
            let y = (physical_size.y.value() * ROUND).round() / ROUND;

            let unit = |x| {
                match x {
                    PhysicalDimensionUnit::Centimeter => {
                        // Translators: Shorthand for centimeter
                        gettext("\u{202F}cm")
                    }
                    PhysicalDimensionUnit::Inch => {
                        // Translators: Shorthand for inch
                        gettext("\u{2033}")
                    }
                    PhysicalDimensionUnit::Meter => {
                        // Translators: Shorthand for meter
                        gettext("\u{202F}m")
                    }
                    PhysicalDimensionUnit::Millimeter => {
                        // Translators: Shorthand for millimeter
                        gettext("\u{202F}mm")
                    }
                    PhysicalDimensionUnit::Pica => {
                        // Translators: Shorthand for pica (unit)
                        gettext("\u{202F}pc")
                    }
                    PhysicalDimensionUnit::Point => {
                        // Translators: Shorthand for point (unit)
                        gettext("\u{202F}pt")
                    }
                    x => x.shorthand().to_string(),
                }
            };

            let x_unit = unit(physical_size.x.unit());
            let y_unit = unit(physical_size.y.unit());

            Some(
                // Translators: Image "<width> x <height>"
                gettext_f(
                    r"{}{}\u{202F}\u{D7}\u{202F}{}{}",
                    [x.to_string(), x_unit, y.to_string(), y_unit],
                ),
            )
        }

        fn pixel_density(&self) -> Option<String> {
            let obj = self.obj();
            let image = obj.image()?;
            let metadata = image.metadata();
            let pixel_density = Self::oriented_pixel_density(&metadata)?.dpi();

            const ROUND: f64 = 10.;
            let x = (pixel_density.x().value() * ROUND).round() / ROUND;
            let y = (pixel_density.y().value() * ROUND).round() / ROUND;

            Some(if x == y {
                gettext_f(r"{}\u{202F}DPI", [x.to_string()])
            } else {
                // Translators: Image "<x-resolution> x <y-resolution>"
                gettext_f(
                    r"{}\u{202F}DPI\u{202F}\u{D7}\u{202F}{}\u{202F}DPI",
                    [x.to_string(), y.to_string()],
                )
            })
        }

        fn file(&self) -> Option<gio::File> {
            self.image.borrow().as_ref().and_then(|x| x.file())
        }

        async fn open_directory(&self) {
            let obj = self.obj();

            let launcher = gtk::FileLauncher::new(self.file().as_ref());
            let win = obj.native().and_downcast::<gtk::Window>();
            if let Err(e) = launcher.open_containing_folder_future(win.as_ref()).await {
                tracing::error!("Could not open parent directory: {e}");
            };
        }

        /// Copy GPS location
        fn copy_location(&self) {
            let obj = self.obj();

            if let Some(location) = obj.image().and_then(|x| x.metadata().gps_location()) {
                let clipboard = obj.display().clipboard();
                clipboard.set_text(&location.iso_6709());
                obj.window_show_toast(
                    &gettext("Image Coordinates Copied"),
                    adw::ToastPriority::Normal,
                );
            }
        }

        /// Open GPS location in apps like Maps via `geo:` URI
        fn open_location(&self) {
            let obj = self.obj();

            if let Some(uri) = obj
                .image()
                .and_then(|x| x.metadata().gps_location())
                .map(|x| x.geo_uri())
            {
                gio::AppInfo::launch_default_for_uri_async(
                    &uri,
                    gio::AppLaunchContext::NONE,
                    gio::Cancellable::NONE,
                    |result| {
                        if let Err(err) = result {
                            tracing::error!("Failed to show geo URI: {err}")
                        }
                    },
                );
            }
        }
    }
}

glib::wrapper! {
    pub struct LpPropertiesView(ObjectSubclass<imp::LpPropertiesView>)
        @extends gtk::Widget, adw::Bin,
        @implements gtk::Buildable, gtk::ConstraintTarget, gtk::Accessible;
}
