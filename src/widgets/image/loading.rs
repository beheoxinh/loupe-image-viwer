// Copyright (c) 2023-2026 Sophie Herold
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

use decoder::DecoderError;

use super::*;

impl imp::LpImage {
    async fn setup_file_monitor(&self) {
        let obj = self.obj();

        let Some(file) = obj.file() else {
            if let Some((_, old_monitor)) = self.file_monitor.take() {
                old_monitor.cancel();
            }
            return;
        };

        if self.file_monitor.borrow().as_ref().is_some_and(
            |(monitored_file, monitor)| !monitor.is_cancelled() && monitored_file.equal(&file),
        ) {
            return;
        }

        let monitor =
            file.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE);
        if let Ok(m) = &monitor {
            m.connect_changed(glib::clone!(
                #[weak]
                obj,
                move |_, file_a, file_b, event| {
                    obj.imp().file_changed(event, file_a, file_b);
                }
            ));
        }

        let new_entry = monitor.ok().map(|m| (file, m));
        if let Some((_, old_monitor)) = self.file_monitor.replace(new_entry) {
            old_monitor.cancel();
        }
    }

    /// Set filename after filename changed
    async fn set_file_changed(&self, old_file: &gio::File, new_file: &gio::File) {
        let obj = self.obj();
        let old_filename_ext = old_file
            .basename()
            .map(|x| x.extension().map(|x| x.to_owned()));
        let new_filename_ext = new_file
            .basename()
            .map(|x| x.extension().map(|x| x.to_owned()));

        self.file.replace(Some(new_file.clone()));
        self.reload_file_info().await;

        // Reload if file extension changed since other decoding path might be
        // responsible now
        if old_filename_ext != new_filename_ext {
            obj.load(new_file).await;
            return;
        }

        self.setup_file_monitor().await;
    }

    /// Called when decoder sends update
    pub fn update(&self, update: DecoderUpdate, expected_load_id: u64) {
        if self.load_id.get() != expected_load_id {
            return;
        }

        let obj = self.obj();

        let span = tracing::debug_span!("update", image = obj.basename());
        let _guard = span.enter();

        match update {
            DecoderUpdate::Metadata(metadata) => {
                tracing::debug!("Received metadata");
                let prev_mime = self.metadata.borrow().mime_type();
                self.metadata.borrow_mut().merge(*metadata);
                let new_mime = self.metadata.borrow().mime_type();
                self.emmit_metadata_changed();

                obj.reset_rotation();
                if new_mime.is_some() && new_mime != prev_mime {
                    glib::spawn_future_local(glib::clone!(
                        #[weak(rename_to=obj)]
                        self,
                        async move { obj.check_editable(expected_load_id).await },
                    ));
                }
            }
            DecoderUpdate::Dimensions => {
                tracing::debug!("Received dimensions: {:?}", self.untransformed_dimensions());
                obj.notify_image_size_available();
                self.configure_best_fit();
                self.request_tiles();
                self.configure_adjustments();
            }
            DecoderUpdate::Redraw => {
                self.set_loaded(true);
                self.previous_frame_buffer.reset();

                obj.queue_draw();
                if self.frame_buffer.load().needs_cleanup() {
                    let zoom_target = self.zoom_target.get();
                    let preload_area = self.preload_area();
                    self.frame_buffer.rcu(|tiles| {
                        let mut new_tiles = (**tiles).clone();
                        new_tiles.cleanup(zoom_target, preload_area);
                        new_tiles
                    });
                }
                if obj.is_mapped()
                    && self.background_color.borrow().is_none()
                    && self.fixed_background_color.borrow().is_none()
                {
                    self.spawn_background_color_guess(expected_load_id);
                }
            }
            DecoderUpdate::Animated => {
                if !self.has_animation.replace(true) {
                    obj.notify_has_animation();
                }
                if self.still.get() {
                    // Only advance past an empty front frame if present
                    if self.frame_buffer.load().is_empty() {
                        self.frame_buffer.next_frame();
                    }
                } else if !self.animation_paused.get()
                    && obj.is_mapped()
                    && !self.is_toplevel_minimized_or_suspended()
                {
                    self.stop_animation();
                    self.start_animation();
                    if let Some(decoder) = self.decoder.borrow().as_ref() {
                        decoder.fill_frame_buffer();
                    }
                }
            }
            DecoderUpdate::Error(err) => {
                if obj.is_loaded() {
                    tracing::warn!("Error occured while loading additional data: {err:?}");
                } else {
                    obj.set_specific_error(err);
                }
            }
        }
    }

    pub(super) fn is_toplevel_minimized_or_suspended(&self) -> bool {
        self.obj()
            .native()
            .and_then(|n| n.surface())
            .and_then(|s| s.downcast::<gdk::Toplevel>().ok())
            .is_some_and(|toplevel| {
                toplevel
                    .state()
                    .intersects(gdk::ToplevelState::MINIMIZED | gdk::ToplevelState::SUSPENDED)
            })
    }

    pub(super) fn set_animation_paused(&self, paused: bool) {
        if self.animation_paused.replace(paused) == paused {
            return;
        }

        let obj = self.obj();
        if paused {
            self.stop_animation();
        } else if self.has_animation.get()
            && !self.still.get()
            && obj.is_mapped()
            && !self.is_toplevel_minimized_or_suspended()
        {
            self.start_animation();
            if let Some(decoder) = self.decoder.borrow().as_ref() {
                decoder.fill_frame_buffer();
            }
        }

        obj.notify_animation_paused();
    }

    pub(super) fn start_animation(&self) {
        if self.tick_callback.borrow().is_some() {
            return;
        }
        let callback_id = self.obj().add_tick_callback(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move |_, clock| obj.tick_callback(clock)
        ));
        self.tick_callback.replace(Some(callback_id));
    }

    pub(super) fn stop_animation(&self) {
        if let Some(id) = self.tick_callback.take() {
            id.remove();
        }
        self.last_animated_frame.set(None);
    }

    /// Roughly called for every frame if image is visible
    ///
    /// We handle advancing to the next frame for animated GIFs etc here.
    fn tick_callback(&self, clock: &gdk::FrameClock) -> glib::ControlFlow {
        let obj = self.obj();

        // Do not animate if not visible or paused
        if !obj.is_mapped() || self.animation_paused.get() {
            self.last_animated_frame.set(None);
            return glib::ControlFlow::Continue;
        }

        let duration = if let Some(last_animated_frame) = self.last_animated_frame.get() {
            let elapsed = clock.frame_time() - last_animated_frame;
            std::time::Duration::from_micros(u64::try_from(elapsed).unwrap_or(0))
        } else {
            self.last_animated_frame.set(Some(clock.frame_time()));
            std::time::Duration::ZERO
        };

        // Check if it's time to show the next frame
        if let Some(delay) = self.frame_buffer.frame_timeout(duration) {
            // Just draw since frame_timeout updated to new frame
            obj.queue_draw();
            // Adjust the time when the frame was shown by how much unwanted delay we
            // accumulated
            let delay_micros = i64::try_from(delay.as_micros()).unwrap_or(i64::MAX);
            self.last_animated_frame
                .set(Some(clock.frame_time().saturating_sub(delay_micros)));
            if let Some(decoder) = self.decoder.borrow().as_ref() {
                // Decode new frame and load it into buffer
                decoder.fill_frame_buffer();
            }
        }

        glib::ControlFlow::Continue
    }

    fn preload_area(&self) -> graphene::Rect {
        let viewport = self.viewport();
        Self::preload_area_for(&viewport)
    }

    fn preload_area_for(viewport: &graphene::Rect) -> graphene::Rect {
        viewport.inset_r(-viewport.width() / 3., -viewport.height() / 3.)
    }

    pub(super) fn request_tiles(&self) {
        if self.locked_gestured.get().is_some()
            || self
                .zoom_animation
                .get()
                .is_some_and(|anim| anim.state() == adw::AnimationState::Playing)
            || self
                .rotation_animation
                .get()
                .is_some_and(|anim| anim.state() == adw::AnimationState::Playing)
        {
            return;
        }

        if let Some(decoder) = self.decoder.borrow().as_ref()
            && decoder.needs_tiles()
        {
            let viewport = self.viewport();
            // Force minimum tile size of 1000x1000 since with smaller
            // tiles the tiled rendering advantage disappears
            let x_inset = f32::min(-3., (viewport.width() - 1000.) / 2.);
            let y_inset = f32::min(-3., (viewport.height() - 1000.) / 2.);

            decoder.request(crate::decoder::TileRequest {
                viewport: viewport.inset_r(x_inset, y_inset),
                area: Self::preload_area_for(&viewport),
                zoom: self.zoom_target.get(),
            });
        }
    }

    /// File changed on drive
    fn file_changed(
        &self,
        event: gio::FileMonitorEvent,
        file_a: &gio::File,
        file_b: Option<&gio::File>,
    ) {
        let obj = self.obj();

        match event {
            gio::FileMonitorEvent::Renamed => {
                if let Some(file) = file_b.cloned() {
                    tracing::debug!("Moved to {}", file.uri());

                    // current file got replaced with a new one
                    let file_replace = obj.file().is_some_and(|x| x.equal(&file));
                    if file_replace {
                        tracing::debug!("Image got replaced {}", file.uri());
                        glib::spawn_future_local(glib::clone!(
                            #[weak]
                            obj,
                            async move {
                                obj.load(&file).await;
                            }
                        ));
                    } else {
                        let old_file = file_a.clone();
                        glib::spawn_future_local(glib::clone!(
                            #[weak]
                            obj,
                            async move {
                                if obj.is_error() {
                                    // Tmp files might be renamed quickly after creation. In this case
                                    // the original load fails, because the filename is already invalid.
                                    // Therefore reload on name change loading caused an error.
                                    obj.load(&file).await;
                                } else {
                                    obj.imp().set_file_changed(&old_file, &file).await;
                                }
                            }
                        ));
                    }
                }
            }
            gio::FileMonitorEvent::MovedIn => {
                tracing::debug!("Image got replaced by moving into dir {}", file_a.uri());
                glib::spawn_future_local(glib::clone!(
                    #[weak]
                    obj,
                    #[strong]
                    file_a,
                    async move {
                        obj.load(&file_a).await;
                    }
                ));
            }
            gio::FileMonitorEvent::ChangesDoneHint => {
                let file = file_a.clone();
                tracing::debug!("Image was edited {}", file.uri());
                glib::spawn_future_local(glib::clone!(
                    #[weak]
                    obj,
                    async move {
                        obj.load(&file).await;
                    }
                ));
            }
            gio::FileMonitorEvent::AttributeChanged => {
                tracing::debug!("Image attributes changed {}", file_a.uri());
                glib::spawn_future_local(glib::clone!(
                    #[weak]
                    obj,
                    async move {
                        obj.imp().reload_file_info().await;
                    }
                ));
            }
            gio::FileMonitorEvent::Deleted
            | gio::FileMonitorEvent::MovedOut
            | gio::FileMonitorEvent::Unmounted => {
                tracing::debug!("File no longer available: {event:?} {}", file_a.uri());
                if !self.is_deleted.replace(true) {
                    self.obj().notify_is_deleted();
                }
            }
            _ => {}
        }
    }

    pub(super) fn is_error(&self) -> bool {
        self.specific_error.borrow().is_some()
    }

    fn set_loaded(&self, is_loaded: bool) {
        let obj = self.obj();

        if obj.is_loaded() != is_loaded {
            self.is_loaded.set(is_loaded);
            obj.notify_is_loaded();

            if is_loaded {
                obj.set_specific_error(None);
            }
        }
    }

    async fn check_editable(&self, expected_load_id: u64) {
        if self.load_id.get() != expected_load_id {
            return;
        }

        let obj = self.obj();
        let mime_type = obj.metadata().mime_type();

        if let Some(mime_type) = mime_type {
            let mime = glycin::MimeType::new(mime_type);
            let is_editable = glycin::config::Config::cached()
                .await
                .loader(&mime)
                .is_ok();

            if self.load_id.get() != expected_load_id {
                return;
            }

            if is_editable && !self.editable.get() {
                self.editable.set(true);
                obj.notify_editable();
            }
        }
    }
}

impl LpImage {
    pub fn init(&self, file: &gio::File) {
        self.imp().file.replace(Some(file.clone()));
    }

    pub async fn reload(&self) {
        if let Some(file) = self.file() {
            self.load(&file).await;
        } else {
            tracing::error!("Trying to reload image without file");
        }
    }

    pub async fn load(&self, file: &gio::File) {
        let imp = self.imp();
        tracing::debug!("Loading file {}", file.uri());

        if imp
            .rotation_animation
            .get()
            .is_some_and(|a| a.state() == adw::AnimationState::Playing)
        {
            tracing::debug!("Queueing image reload due to playing rotate animation.");
            imp.queued_reload.replace(Some(file.clone()));
            return;
        }

        let my_load_id = imp.load_id.get().wrapping_add(1);
        imp.load_id.set(my_load_id);

        if let Some(prev_cancellable) = imp.load_cancellable.take() {
            prev_cancellable.cancel();
        }
        let cancellable = gio::Cancellable::new();
        imp.load_cancellable.replace(Some(cancellable.clone()));

        imp.stop_animation();
        if imp.has_animation.replace(false) {
            self.notify_has_animation();
        }
        if imp.animation_paused.replace(false) {
            self.notify_animation_paused();
        }
        imp.decoder.take();
        imp.bg_guess_in_flight.set(false);
        imp.bg_guess_id.set(imp.bg_guess_id.get().wrapping_add(1));

        imp.set_loaded(false);
        let clear_return = imp
            .pending_return_view
            .borrow()
            .as_ref()
            .is_some_and(|pending| {
                pending
                    .target_file
                    .as_ref()
                    .is_none_or(|expected| !expected.equal(file))
            });
        if clear_return {
            imp.pending_return_view.take();
        }
        self.set_specific_error(None);
        if imp.editable.replace(false) {
            self.notify_editable();
        }
        if imp.is_deleted.replace(false) {
            self.notify_is_deleted();
        }

        imp.metadata.replace(Metadata::default());
        imp.emmit_metadata_changed();
        imp.file.replace(Some(file.clone()));

        let weak_obj = self.downgrade();
        glib::spawn_future_local(async move {
            if let Some(obj) = weak_obj.upgrade() {
                let imp = obj.imp();
                imp.setup_file_monitor().await;
                imp.reload_file_info().await;
            }
        });

        let tiles = &imp.frame_buffer;

        // Delete all stored textures for reloads
        let previous_frame_buffer = tiles.reset();
        // Store previous frames to show until new texture is loaded
        if !previous_frame_buffer.load().is_empty() {
            previous_frame_buffer.truncate_to_first_frame();
            imp.previous_frame_buffer
                .swap(previous_frame_buffer.load_full());
        }
        // Reset background color for reloads
        imp.set_background_color(None);

        let mime_type = self.metadata().mime_type();
        let (decoder, decoder_update) = Decoder::new(
            file.clone(),
            mime_type,
            tiles.clone(),
            cancellable,
            imp.still.get(),
        )
        .await;

        if imp.load_id.get() != my_load_id {
            tracing::debug!("Load {my_load_id} superseded during decoder creation");
            return;
        }

        let weak_obj = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(update) = decoder_update.recv().await {
                if let Some(obj) = weak_obj.upgrade() {
                    let imp = obj.imp();
                    if imp.load_id.get() != my_load_id {
                        tracing::debug!("Ignoring stale decoder update for load {my_load_id}");
                        break;
                    }
                    imp.update(update, my_load_id);
                } else {
                    break;
                }
            }
            if let Some(obj) = weak_obj.upgrade() {
                let imp = obj.imp();
                if imp.load_id.get() == my_load_id && !obj.is_loaded() {
                    imp.previous_frame_buffer.reset();
                    obj.queue_draw();
                }
            }
            tracing::debug!("Stopped listening to decoder since sender is gone");
        });

        imp.decoder.replace(Some(Arc::new(decoder)));
    }

    pub fn specific_error(&self) -> Option<DecoderError> {
        self.imp().specific_error.borrow().clone()
    }

    pub fn set_specific_error(&self, error: Option<DecoderError>) {
        let imp = self.imp();

        if error.is_none() && !self.is_error() {
            return;
        }

        let is_err = error.is_some();
        imp.specific_error.replace(error);
        self.notify_is_error();

        if is_err {
            imp.stop_animation();
            imp.set_loaded(false);
            imp.previous_frame_buffer.reset();
        }
    }
}
