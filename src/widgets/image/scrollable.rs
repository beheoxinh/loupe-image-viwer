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

use super::*;

impl ScrollableImpl for imp::LpImage {}

pub(super) struct InternalAdjUpdateGuard<'a>(&'a Cell<bool>, bool);

impl Drop for InternalAdjUpdateGuard<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

#[inline]
fn finite_non_neg(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

impl imp::LpImage {
    pub(super) fn internal_adj_update_guard(&self) -> InternalAdjUpdateGuard<'_> {
        let prev = self.in_internal_adj_update.replace(true);
        InternalAdjUpdateGuard(&self.in_internal_adj_update, prev)
    }

    /// Adjustment setter needed for Scrollable implementation
    ///
    /// The adjustment get's set by the `GtkScrolledWindow`
    pub fn set_hadjustment(&self, hadjustment: Option<gtk::Adjustment>) {
        let obj = self.obj();

        let adjustment = hadjustment.unwrap_or_default();

        adjustment.connect_value_changed(glib::clone!(
            #[weak]
            obj,
            move |_| {
                let imp = obj.imp();
                if imp.in_internal_adj_update.get() {
                    return;
                }
                imp.request_tiles();
                obj.queue_draw();
            }
        ));

        self.hadjustment.replace(adjustment);
        self.configure_adjustments();
    }

    pub fn set_vadjustment(&self, vadjustment: Option<gtk::Adjustment>) {
        let obj = self.obj();

        let adjustment = vadjustment.unwrap_or_default();

        adjustment.connect_value_changed(glib::clone!(
            #[weak]
            obj,
            move |_| {
                let imp = obj.imp();
                if imp.in_internal_adj_update.get() {
                    return;
                }
                imp.request_tiles();
                obj.queue_draw();
            }
        ));

        self.vadjustment.replace(adjustment);
        self.configure_adjustments();
    }

    pub fn set_ignore_scroll_policy(&self, scroll_policy: gtk::ScrollablePolicy) {
        tracing::error!("Ignored setting new scroll policy {scroll_policy:?}");
    }

    pub fn scroll_policy(&self) -> gtk::ScrollablePolicy {
        gtk::ScrollablePolicy::Minimum
    }

    /// Configure scrollbars for current situation
    pub(super) fn configure_adjustments(&self) {
        let _guard = self.internal_adj_update_guard();
        let obj = self.obj();

        let hadjustment = obj.hadj();
        // round to application pixels to avoid tiny rounding errors from zoom
        let content_width = finite_non_neg(self.round_f64(self.image_displayed_width()));
        let widget_width = finite_non_neg(self.widget_width());
        let max_h = finite_non_neg(content_width - widget_width);

        hadjustment.configure(
            // value
            finite_non_neg(hadjustment.value()).min(max_h),
            // lower
            0.,
            // upper
            content_width,
            // arrow button and shortcut step
            widget_width * 0.1,
            // page up/down step
            widget_width * 0.9,
            // page size
            f64::min(widget_width, content_width),
        );

        let vadjustment = obj.vadj();
        // round to application pixels to avoid tiny rounding errors from zoom
        let content_height = finite_non_neg(self.round_f64(self.image_displayed_height()));
        let widget_height = finite_non_neg(self.widget_height());
        let max_v = finite_non_neg(content_height - widget_height);

        vadjustment.configure(
            finite_non_neg(vadjustment.value()).min(max_v),
            // lower
            0.,
            // upper
            content_height,
            // arrow button and shortcut step
            widget_height * 0.1,
            // page up/down step
            widget_height * 0.9,
            // page_size
            f64::min(widget_height, content_height),
        );
    }

    pub fn set_hadj_value(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let hadjustment = self.obj().hadj();
        let max = f64::max(0., hadjustment.upper() - hadjustment.page_size());
        hadjustment.set_value(value.clamp(0., max));
    }

    pub fn set_vadj_value(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let vadjustment = self.obj().vadj();
        let max = f64::max(0., vadjustment.upper() - vadjustment.page_size());
        vadjustment.set_value(value.clamp(0., max));
    }

    pub fn hadj_value(&self) -> f64 {
        self.obj().hadj().value()
    }

    pub fn vadj_value(&self) -> f64 {
        self.obj().vadj().value()
    }

    pub fn max_hadjustment_value(&self) -> f64 {
        finite_non_neg(
            finite_non_neg(self.round_f64(self.image_displayed_width()))
                - finite_non_neg(self.widget_width()),
        )
    }

    pub fn max_vadjustment_value(&self) -> f64 {
        finite_non_neg(
            finite_non_neg(self.round_f64(self.image_displayed_height()))
                - finite_non_neg(self.widget_height()),
        )
    }
}

impl LpImage {
    pub fn is_hscrollable(&self) -> bool {
        self.imp().max_hadjustment_value() > 0.
    }

    pub fn is_vscrollable(&self) -> bool {
        self.imp().max_vadjustment_value() > 0.
    }

    pub fn hadj(&self) -> gtk::Adjustment {
        self.imp().hadjustment.borrow().clone()
    }

    pub fn vadj(&self) -> gtk::Adjustment {
        self.imp().vadjustment.borrow().clone()
    }
}
