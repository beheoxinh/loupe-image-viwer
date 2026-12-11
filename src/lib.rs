// Copyright (c) 2024-2026 Sophie Herold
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

#![allow(clippy::new_without_default)]

/*!
# Loupe Image Viewer

Code documentation

# Widget Structure

Simplified widget arrangement including the most important widgets.

-   [`LpWindow`]
    -   [`LpImageWindow`]
        -   [`LpPropertiesView`]
        -   [`LpImageView`]
            -   [`LpSlidingView`]
                -   [`LpImagePage`]
                    -   [`GtkScrolledWindow`]
                        -   [`LpImage`]
                -   …
    -   [`LpEditWindow`]


[`GtkScrolledWindow`]: gtk::ScrolledWindow
[`LpEditWindow`]: widgets::LpEditWindow
[`LpImagePage`]: widgets::LpImagePage
[`LpImageView`]: widgets::LpImageView
[`LpImageWindow`]: widgets::LpImageWindow
[`LpImage`]: widgets::LpImage
[`LpPropertiesView`]: widgets::LpPropertiesView
[`LpSlidingView`]: widgets::LpSlidingView
[`LpWindow`]: widgets::LpWindow
*/

use gettextrs::*;
use gtk::gio::prelude::*;

pub mod about;
pub mod application;
pub mod config;
pub mod decoder;
pub mod editing;
pub mod file_model;
pub mod metadata;
pub mod util;
pub mod widgets;

mod deps {
    pub use gtk::{cairo, gdk, gdk_pixbuf, gio, glib, graphene, gsk};
}

use application::LpApplication;
use deps::*;
use tracing_subscriber::layer::*;
use tracing_subscriber::util::*;

static GRESOURCE_BYTES: &[u8] =
    gvdb_macros::include_gresource_from_dir!("/org/gnome/Loupe", "data/resources");

/// Register the bundled GResource (stylesheets, `.ui` files, symbolic icons).
///
/// `main` used to do this inline, which meant every other entry point — notably
/// the GTK widget tests — had no resources at all and silently fell back to
/// `image-missing` for the app's own icons. Registration is idempotent, so both
/// `main` and the test harness can call it.
pub fn register_resources() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| match gio::Resource::from_data(&glib::Bytes::from_static(GRESOURCE_BYTES)) {
        Ok(resource) => gio::resources_register(&resource),
        Err(err) => tracing::error!("Failed to load bundled GResource: {err}"),
    });
}

/// Make the symbolic icons bundled in `data/resources/icons` resolvable by
/// `GtkIconTheme`.
///
/// The icons are compiled into the GResource instead of being installed into an
/// icon theme directory, so without this every `loupe-*-symbolic` image falls
/// back to the "image-missing" placeholder. That placeholder reports
/// `G_MININT` baselines for its min/natural size, which GTK warns about and
/// which aborts the process under `G_DEBUG=fatal-warnings`.
///
/// Must be called after GTK (and therefore a `gdk::Display`) is initialized.
pub fn register_icon_resource_path() {
    let Some(display) = gdk::Display::default() else {
        tracing::warn!("No default GDK display; bundled icons will not resolve");
        return;
    };
    gtk::IconTheme::for_display(&display).add_resource_path("/org/gnome/Loupe/icons");
}

pub fn main() -> glib::ExitCode {
    // Follow G_MESSAGES_DEBUG env variable
    let default_level =
        if !glib::log_writer_default_would_drop(glib::LogLevel::Debug, Some("loupe")) {
            tracing_subscriber::filter::LevelFilter::DEBUG
        } else {
            tracing_subscriber::filter::LevelFilter::ERROR
        };

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(default_level.into())
                .from_env_lossy(),
        )
        .with(
            tracing_subscriber::fmt::Layer::default()
                .compact()
                .with_line_number(true)
                .with_writer(std::io::stderr),
        )
        .init();

    tracing::debug!("Logger initialized");

    unsafe {
        setlocale(LocaleCategory::LcAll, "");
    }
    if let Err(err) = bindtextdomain("loupe", config::LOCALEDIR) {
        tracing::error!("Failed to bind textdomain: {err}");
    }
    if let Err(err) = textdomain("loupe") {
        tracing::error!("Failed to set textdomain: {err}");
    }

    tracing::trace!("gettext initialized");

    register_resources();

    tracing::trace!("Gio resources registered");

    LpApplication::new().run()
}
