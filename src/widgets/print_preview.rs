// Copyright (c) 2023, 2025 Sophie Herold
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

//! Print preview widget that shows a fake page with the image on it

use std::cell::RefCell;

use adw::subclass::prelude::*;
use glib::Properties;
use gtk::prelude::*;

use super::image;
use crate::deps::*;
use crate::widgets::LpPrint;

mod imp_page {
    use super::*;

    #[derive(Debug, Default)]
    pub struct LpPrintPreviewPage {}

    #[glib::object_subclass]
    impl ObjectSubclass for LpPrintPreviewPage {
        const NAME: &'static str = "LpPrintPreviewPage";
        type Type = super::LpPrintPreviewPage;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lpprintpreviewpage")
        }
    }

    impl ObjectImpl for LpPrintPreviewPage {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_overflow(gtk::Overflow::Hidden);
        }

        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for LpPrintPreviewPage {
        fn size_allocate(&self, _width: i32, _height: i32, _baseline: i32) {
            let Some(print) = self.print() else {
                return;
            };
            let display_scale = self.display_scale(&print);
            let margin_left = print.effective_margin_left() * display_scale;
            let margin_top = print.effective_margin_top() * display_scale;
            let width = print.user_width() * display_scale;
            let height = print.user_height() * display_scale;

            let image = print.preview_image();

            image.allocate(
                (width.round() as i32).max(0),
                (height.round() as i32).max(0),
                -1,
                Some(
                    gsk::Transform::new()
                        .translate(&graphene::Point::new(margin_left as f32, margin_top as f32)),
                ),
            );
        }
    }

    impl LpPrintPreviewPage {
        pub(super) fn preview(&self) -> Option<super::LpPrintPreview> {
            self.obj().parent().and_downcast()
        }

        pub(super) fn print(&self) -> Option<LpPrint> {
            self.preview().and_then(|preview| preview.print())
        }

        fn display_scale(&self, print: &LpPrint) -> f64 {
            let page_width = print.page_setup().paper_width(gtk::Unit::Inch) * print.dpi();
            if page_width.is_finite() && page_width > 0.0 {
                self.obj().width() as f64 / page_width
            } else {
                0.0
            }
        }
    }
}

mod imp {

    use super::*;

    #[derive(Debug, Default, Properties)]
    #[properties(wrapper_type = super::LpPrintPreview)]
    pub struct LpPrintPreview {
        #[property(get, set = Self::set_print, nullable)]
        print: glib::WeakRef<LpPrint>,
        image_notify_handler: RefCell<Option<(glib::WeakRef<LpPrint>, glib::SignalHandlerId)>>,
        page: LpPrintPreviewPage,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LpPrintPreview {
        const NAME: &'static str = "LpPrintPreview";
        type Type = super::LpPrintPreview;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lpprintpreview")
        }
    }

    impl ObjectImpl for LpPrintPreview {
        fn constructed(&self) {
            self.parent_constructed();

            self.page.insert_after(&*self.obj(), gtk::Widget::NONE);
        }

        fn dispose(&self) {
            if let Some((print, handler_id)) = self.image_notify_handler.take()
                && let Some(print) = print.upgrade()
            {
                print.disconnect(handler_id);
            }
            self.print.set(None);
            self.page.unparent();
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

    impl WidgetImpl for LpPrintPreview {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let (page_width, page_height) = self.aspect_preserving_size(width, height);

            self.page.size_allocate(
                &gdk::Rectangle::new(
                    (width - page_width) / 2,
                    (height - page_height) / 2,
                    page_width,
                    page_height,
                ),
                baseline,
            );
        }
    }

    impl LpPrintPreview {
        fn set_print(&self, print: Option<LpPrint>) {
            if let Some((old_print, handler_id)) = self.image_notify_handler.take()
                && let Some(old_print) = old_print.upgrade()
            {
                old_print.disconnect(handler_id);
            }

            self.print.set(print.as_ref());

            if let Some(print) = print {
                let handler_id = print.connect_image_notify(glib::clone!(
                    #[weak(rename_to = page)]
                    self.page,
                    move |_| {
                        page.init();
                    }
                ));
                self.image_notify_handler
                    .replace(Some((print.downgrade(), handler_id)));
            }

            self.obj().notify_print();
        }

        fn aspect_preserving_size(&self, for_width: i32, for_height: i32) -> (i32, i32) {
            if for_width <= 0 || for_height <= 0 {
                return (0, 0);
            }

            let Some(print) = self.obj().print() else {
                return (0, 0);
            };

            let paper_width = print.page_setup().paper_width(gtk::Unit::Inch);
            let paper_height = print.page_setup().paper_height(gtk::Unit::Inch);
            if !paper_width.is_finite()
                || !paper_height.is_finite()
                || paper_width <= 0.0
                || paper_height <= 0.0
            {
                return (0, 0);
            }

            let ratio = (paper_width / paper_height) as f32;

            if ratio > for_width as f32 / for_height as f32 {
                (for_width, (for_width as f32 / ratio) as i32)
            } else {
                ((for_height as f32 * ratio) as i32, for_height)
            }
        }
    }
}
glib::wrapper! {
    pub struct LpPrintPreviewPage(ObjectSubclass<imp_page::LpPrintPreviewPage>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for LpPrintPreviewPage {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl LpPrintPreviewPage {
    fn init(&self) {
        let imp = self.imp();
        let Some(print) = imp.print() else {
            return;
        };
        let image = print.preview_image();

        image.set_sensitive(false);
        if image.parent().is_none() {
            image.set_parent(self);
        }
        image.set_fit_mode(image::FitMode::LargeFit);
    }
}

glib::wrapper! {
    pub struct LpPrintPreview(ObjectSubclass<imp::LpPrintPreview>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
