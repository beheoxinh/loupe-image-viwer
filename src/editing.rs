// Copyright (c) 2024-2025 Sophie Herold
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

use std::sync::Arc;

use anyhow::Context;
use arc_swap::ArcSwap;
use glycin::{EditOutcome, Operations};
use gtk::gio::prelude::FileExt;
use gtk::prelude::{CastNone, WidgetExt};

use crate::deps::*;
use crate::util::gettext::gettext_f;
use crate::widgets::{LpImage, LpWindow};

/// Queue for image edit operations that still have to be applied.
///
/// A queue is needed since further operations might be triggered while an
/// editing operation is in progress.
#[derive(Clone, Default, Debug)]
pub struct Queue {
    operations: Arc<ArcSwap<Vec<glycin::Operation>>>,
    /// Lock for in progress image operation
    lock: Arc<async_lock::Mutex<()>>,
}

impl Queue {
    pub fn push(&self, operation: glycin::Operation) {
        self.operations.rcu(move |current_operations| {
            let mut new = (**current_operations).clone();
            new.push(operation.clone());
            new
        });
    }

    pub fn write_to_image(&self, image: &LpImage) {
        let queue = self.clone();
        let image = image.clone();
        glib::spawn_future_local(async move {
            let lock: async_lock::MutexGuard<()> = queue.lock.lock().await;
            match queue.apply(&image).await {
                Ok(true) => {
                    image.reload_file_info().await;
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::error!("Failed to write image edit operations: {err:#}");
                    if let Some(window) = image.root().and_downcast::<LpWindow>() {
                        let toast = adw::Toast::new(&gettext_f(
                            "Failed to save image edits: {}",
                            [err.to_string()],
                        ));
                        toast.set_priority(adw::ToastPriority::High);
                        window.add_toast(toast);
                    }
                }
            }
            drop(lock);
        });
    }

    async fn apply(&self, image: &LpImage) -> anyhow::Result<bool> {
        let mut list = Vec::new();
        self.operations.rcu(|current_operations| {
            list.clone_from(&(**current_operations));
            Vec::new()
        });

        if list.is_empty() {
            return Ok(false);
        }

        let Some(file) = image.file() else {
            anyhow::bail!("No image file available for editing");
        };

        let file_label = file.parse_name();
        let editor = glycin::Editor::new(file.clone())
            .edit()
            .await
            .with_context(|| format!("Failed to open editor for '{file_label}'"))?;
        let operations = Operations::new(list);
        let edit_instruction = editor
            .apply_sparse(&operations)
            .await
            .with_context(|| format!("Failed to apply edit operations to '{file_label}'"))?;
        let outcome = edit_instruction
            .apply_to(file)
            .await
            .with_context(|| format!("Failed to write edited image to '{file_label}'"))?;

        if outcome == EditOutcome::Unchanged {
            tracing::warn!("Writing new files is not supported yet");
        }

        Ok(outcome == EditOutcome::Changed)
    }
}
