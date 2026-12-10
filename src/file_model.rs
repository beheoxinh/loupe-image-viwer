// Copyright (c) 2022-2026 Sophie Herold
// Copyright (c) 2022 Christopher Davis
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

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Instant;

use gio::prelude::*;
use gio::subclass::prelude::*;
use glib::GString;
use glib::subclass::Signal;
use indexmap::IndexMap;

use crate::deps::*;
use crate::util;
use crate::util::gettext::*;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    Name,
    Modified,
    Size,
    Type,
}

impl SortOrder {
    pub fn from_key(key: &str) -> Self {
        match key {
            "modified" => Self::Modified,
            "size" => Self::Size,
            "type" => Self::Type,
            _ => Self::Name,
        }
    }

    pub fn as_key(&self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Modified => "modified",
            Self::Size => "size",
            Self::Type => "type",
        }
    }
}

#[derive(Debug, Clone)]
struct Entry {
    /// Determines the sort order of ancestor directories
    parent_sort: Rc<[glib::FilenameCollationKey]>,
    /// Collation key for this entry's display name
    name_key: glib::FilenameCollationKey,
    /// Modification timestamp `(unix_seconds, microseconds)` for Modified sorting
    modified: Option<(i64, i32)>,
    /// File size in bytes for Size sorting
    size: Option<u64>,
    /// Lowercased MIME type or extension for Type sorting
    type_key: String,
    file: gio::File,
}

impl Entry {
    fn cmp_key(&self, other: &Self) -> std::cmp::Ordering {
        if Rc::ptr_eq(&self.parent_sort, &other.parent_sort) {
            self.name_key.cmp(&other.name_key)
        } else {
            self.parent_sort
                .cmp(&other.parent_sort)
                .then_with(|| self.name_key.cmp(&other.name_key))
        }
    }

    fn cmp_with(&self, other: &Self, order: SortOrder, descending: bool) -> std::cmp::Ordering {
        let primary = match order {
            SortOrder::Name => {
                let ord = self.cmp_key(other);
                return if descending { ord.reverse() } else { ord };
            }
            SortOrder::Modified => self.modified.cmp(&other.modified),
            SortOrder::Size => self.size.cmp(&other.size),
            SortOrder::Type => self.type_key.cmp(&other.type_key),
        };
        let primary = if descending {
            primary.reverse()
        } else {
            primary
        };
        primary.then_with(|| self.cmp_key(other))
    }

    fn extract_modified(info: Option<&gio::FileInfo>) -> Option<(i64, i32)> {
        info.and_then(|i| i.modification_date_time())
            .map(|dt| (dt.to_unix(), dt.microsecond()))
    }

    fn extract_size(info: Option<&gio::FileInfo>) -> Option<u64> {
        info.and_then(|i| {
            i.has_attribute(gio::FILE_ATTRIBUTE_STANDARD_SIZE)
                .then(|| u64::try_from(i.size()).ok())
                .flatten()
        })
    }

    fn extract_type_key(file: &gio::File, info: Option<&gio::FileInfo>) -> String {
        if let Some(ct) =
            info.and_then(|i| i.attribute_string(gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE))
            && let Some(mime) = gio::content_type_get_mime_type(&ct)
        {
            return mime.to_ascii_lowercase();
        }
        if let Some(ct) =
            info.and_then(|i| i.attribute_string(gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE))
        {
            return ct.to_ascii_lowercase();
        }
        file.basename()
            .and_then(|p| {
                p.extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
            })
            .unwrap_or_default()
    }

    fn from_info(
        file: gio::File,
        info: Option<&gio::FileInfo>,
        parent_sort: Rc<[glib::FilenameCollationKey]>,
    ) -> Self {
        let name_key = match info {
            Some(info) => glib::FilenameCollationKey::from(info.display_name()),
            None => glib::FilenameCollationKey::from(
                file.basename()
                    .as_deref()
                    .and_then(|p| p.to_str())
                    .unwrap_or(""),
            ),
        };
        Self {
            parent_sort,
            name_key,
            modified: Self::extract_modified(info),
            size: Self::extract_size(info),
            type_key: Self::extract_type_key(&file, info),
            file,
        }
    }

    async fn query_sort_info(file: &gio::File) -> Option<gio::FileInfo> {
        let attrs = format!(
            "{},{},{},{},{}",
            gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME,
            gio::FILE_ATTRIBUTE_STANDARD_SIZE,
            gio::FILE_ATTRIBUTE_TIME_MODIFIED,
            gio::FILE_ATTRIBUTE_TIME_MODIFIED_USEC,
            gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE,
        );
        match file
            .query_info_future(&attrs, gio::FileQueryInfoFlags::NONE, glib::Priority::LOW)
            .await
        {
            Ok(info) => Some(info),
            Err(err) => {
                tracing::error!(
                    "Failed to obtain information for sorting '{}': {err}",
                    file.uri()
                );
                None
            }
        }
    }

    async fn compute_parent_sort(
        dir: &gio::File,
        collation_key_cache: &mut HashMap<glib::GString, Option<glib::FilenameCollationKey>>,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<Rc<[glib::FilenameCollationKey]>, gio::Cancelled> {
        let mut keys = Vec::new();
        let mut frac_file = dir.clone();

        // Determine sort order for all path/uri segments one by one
        loop {
            if cancellable.is_some_and(|c| c.is_cancelled()) {
                return Err(gio::Cancelled);
            }

            let uri = frac_file.uri();

            let key = if let Some(cached_key) = collation_key_cache.get(&uri) {
                match cached_key {
                    Some(key) => key.clone(),
                    None => break,
                }
            } else {
                let query = frac_file.query_info_future(
                    gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME,
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::LOW,
                );
                let file_info = if let Some(c) = cancellable {
                    gio::CancellableFuture::new(query, c.clone()).await?
                } else {
                    query.await
                };

                match file_info {
                    Ok(parent) => {
                        let key = glib::FilenameCollationKey::from(parent.display_name());
                        // Using this cache since each file info query can take noticable time (1 ms
                        // on local SMB). Only cache keys resulting from queries in this function
                        // since these will be path segments that can be (and are likely to) be
                        // repeated.
                        collation_key_cache.insert(uri, Some(key.clone()));
                        key
                    }
                    Err(err) if err.matches(gio::IOErrorEnum::Cancelled) => {
                        return Err(gio::Cancelled);
                    }
                    Err(err) => {
                        tracing::error!("Failed to obtain information for sorting '{uri}': {err}");
                        collation_key_cache.insert(uri, None);
                        break;
                    }
                }
            };

            keys.push(key);

            if let Some(parent) = frac_file.parent() {
                frac_file = parent;
            } else {
                break;
            }
        }

        keys.reverse();
        Ok(Rc::from(keys))
    }

    async fn new(
        file: gio::File,
        info: Option<gio::FileInfo>,
        collation_key_cache: &mut HashMap<glib::GString, Option<glib::FilenameCollationKey>>,
        parent_sort_cache: &mut HashMap<glib::GString, Rc<[glib::FilenameCollationKey]>>,
    ) -> Self {
        let fetched_info = if info.is_some() {
            info
        } else {
            Self::query_sort_info(&file).await
        };

        let parent_sort = if let Some(parent) = file.parent() {
            let parent_uri = parent.uri();
            if let Some(cached) = parent_sort_cache.get(&parent_uri) {
                Rc::clone(cached)
            } else {
                let computed = Self::compute_parent_sort(&parent, collation_key_cache, None)
                    .await
                    .expect("uncancellable parent sort");
                parent_sort_cache.insert(parent_uri, Rc::clone(&computed));
                computed
            }
        } else {
            Rc::from([])
        };

        Self::from_info(file, fetched_info.as_ref(), parent_sort)
    }
}

struct LoadingGuard<'a> {
    imp: &'a imp::LpFileModel,
    cancellable: gio::Cancellable,
}

impl Drop for LoadingGuard<'_> {
    fn drop(&mut self) {
        let mut current = self.imp.load_cancellable.borrow_mut();
        if current.as_ref() == Some(&self.cancellable) {
            current.take();
        }
        drop(current);

        let count = self.imp.loading_directory.get().saturating_sub(1);
        self.imp.loading_directory.set(count);
        if count == 0 {
            self.imp.removed_uris.borrow_mut().clear();
        }
    }
}

/// Removes an entry from `in_flight_generations` when an async monitor callback
/// finishes or exits early, only if the stored generation still matches.
struct InFlightGenGuard {
    model: glib::WeakRef<LpFileModel>,
    uri: GString,
    generation: u64,
}

impl InFlightGenGuard {
    fn new(model: &LpFileModel, uri: GString, generation: u64) -> Self {
        Self {
            model: model.downgrade(),
            uri,
            generation,
        }
    }
}

impl Drop for InFlightGenGuard {
    fn drop(&mut self) {
        if let Some(model) = self.model.upgrade() {
            let mut gens = model.imp().in_flight_generations.borrow_mut();
            if gens.get(&self.uri) == Some(&self.generation) {
                gens.remove(&self.uri);
            }
        }
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub struct LpFileModel {
        /// Use and IndexMap such that we can put the elements into an arbitrary
        /// order while still having fast hash access via file URI.
        pub(super) files: RefCell<IndexMap<GString, Entry>>,
        pub(super) directory: RefCell<Option<gio::File>>,
        /// Cached `(directory_uri, parent_sort)` shared across all children in the directory.
        pub(super) dir_parent_sort: RefCell<Option<(GString, Rc<[glib::FilenameCollationKey]>)>>,
        /// Track file changes.
        pub(super) monitor: RefCell<Option<gio::FileMonitor>>,
        pub(super) load_cancellable: RefCell<Option<gio::Cancellable>>,
        pub(super) loading_directory: Cell<usize>,
        pub(super) removed_uris: RefCell<HashSet<GString>>,
        pub(super) next_generation: Cell<u64>,
        pub(super) in_flight_generations: RefCell<HashMap<GString, u64>>,
        pub(super) sort_order: Cell<SortOrder>,
        pub(super) sort_descending: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LpFileModel {
        const NAME: &'static str = "LpFileModel";
        type Type = super::LpFileModel;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for LpFileModel {
        fn constructed(&self) {
            self.parent_constructed();

            if let Some(app) = gio::Application::default().and_downcast::<crate::LpApplication>() {
                let settings = app.settings();
                if settings
                    .settings_schema()
                    .is_some_and(|s| s.has_key("sort-order") && s.has_key("sort-descending"))
                {
                    let order = SortOrder::from_key(&settings.string("sort-order"));
                    let descending = settings.boolean("sort-descending");
                    self.sort_order.set(order);
                    self.sort_descending.set(descending);
                }
            }
        }

        fn dispose(&self) {
            self.obj().cancel();
        }

        fn signals() -> &'static [Signal] {
            static SIGNALS: LazyLock<Vec<Signal>> = LazyLock::new(|| {
                vec![
                    Signal::builder("changed")
                        .param_types([glib::Type::VARIANT])
                        .build(),
                ]
            });
            SIGNALS.as_ref()
        }
    }

    impl ListModelImpl for LpFileModel {
        fn item_type(&self) -> glib::Type {
            gio::File::static_type()
        }

        fn n_items(&self) -> u32 {
            self.files.borrow().len() as u32
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            self.files
                .borrow()
                .get_index(position as usize)
                .map(|(_, entry)| entry.file.clone().upcast())
        }
    }
}

glib::wrapper! {
    pub struct LpFileModel(ObjectSubclass<imp::LpFileModel>)
        @implements gio::ListModel;
}

impl Default for LpFileModel {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl LpFileModel {
    /// Create with a single element
    pub async fn from_file(file: gio::File) -> Self {
        Self::from_files(vec![file]).await
    }

    pub async fn from_files(files: Vec<gio::File>) -> Self {
        let model = Self::default();
        let mut collation_key_cache = Default::default();
        let mut parent_sort_cache = Default::default();

        let mut stored_files: IndexMap<GString, Entry> = IndexMap::with_capacity(files.len());
        for file in files {
            stored_files.insert(
                file.uri(),
                Entry::new(file, None, &mut collation_key_cache, &mut parent_sort_cache).await,
            );
        }

        *model.imp().files.borrow_mut() = stored_files;

        model
    }

    pub fn cancel(&self) {
        let imp = self.imp();
        if let Some(cancellable) = imp.load_cancellable.borrow_mut().take() {
            cancellable.cancel();
        }
        if let Some(monitor) = imp.monitor.borrow_mut().take() {
            monitor.cancel();
        }
    }

    /// Load all file from the given directory
    ///
    /// This can be used if there are already files present
    pub async fn load_directory(&self, directory: gio::File) -> anyhow::Result<()> {
        let instant = Instant::now();
        let imp = self.imp();

        if let Some(prev_monitor) = imp.monitor.borrow_mut().take() {
            prev_monitor.cancel();
        }
        if let Some(prev_cancellable) = imp.load_cancellable.borrow_mut().take() {
            prev_cancellable.cancel();
        }
        let cancellable = gio::Cancellable::new();
        imp.load_cancellable.replace(Some(cancellable.clone()));
        imp.directory.replace(Some(directory.clone()));
        imp.dir_parent_sort.take();
        imp.loading_directory.set(imp.loading_directory.get() + 1);
        let _loading_guard = LoadingGuard {
            imp,
            cancellable: cancellable.clone(),
        };

        let monitor =
            directory.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE);
        match monitor {
            Ok(monitor) => {
                monitor.connect_changed(glib::clone!(
                    #[weak(rename_to = obj)]
                    self,
                    move |_monitor, file_a, file_b, event| {
                        obj.file_monitor_cb(event, file_a, file_b);
                    }
                ));
                imp.monitor.replace(Some(monitor));
            }
            Err(err) => {
                tracing::info!("Cannot monitor directory: {err}");
            }
        }

        let enumerator = match gio::CancellableFuture::new(
            directory.enumerate_children_future(
                &format!(
                    "{},{},{},{},{},{},{}",
                    gio::FILE_ATTRIBUTE_STANDARD_NAME,
                    gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE,
                    gio::FILE_ATTRIBUTE_STANDARD_IS_HIDDEN,
                    gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME,
                    gio::FILE_ATTRIBUTE_STANDARD_SIZE,
                    gio::FILE_ATTRIBUTE_TIME_MODIFIED,
                    gio::FILE_ATTRIBUTE_TIME_MODIFIED_USEC,
                ),
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::LOW,
            ),
            cancellable.clone(),
        )
        .await
        {
            Ok(Ok(enumerator)) => enumerator,
            Ok(Err(err)) if err.matches(gio::IOErrorEnum::Cancelled) => {
                tracing::debug!("Directory enumeration cancelled for '{}'", directory.uri());
                return Ok(());
            }
            Err(_) => {
                tracing::debug!("Directory enumeration cancelled for '{}'", directory.uri());
                return Ok(());
            }
            Ok(Err(err)) => {
                return Err(anyhow::Error::from(err)
                    .context(gettext("Could not list other files in directory.")));
            }
        };

        let mut collation_key_cache = Default::default();
        // Precompute ancestor collation keys once for all children in this directory
        let Ok(dir_parent_sort) =
            Entry::compute_parent_sort(&directory, &mut collation_key_cache, Some(&cancellable))
                .await
        else {
            tracing::debug!("Directory loading cancelled for '{}'", directory.uri());
            return Ok(());
        };
        imp.dir_parent_sort
            .replace(Some((directory.uri(), Rc::clone(&dir_parent_sort))));

        let mut entries: Vec<(GString, Entry)> = Vec::new();

        loop {
            match gio::CancellableFuture::new(
                enumerator.next_files_future(128, glib::Priority::LOW),
                cancellable.clone(),
            )
            .await
            {
                Err(_) => {
                    tracing::debug!("Directory loading cancelled for '{}'", directory.uri());
                    return Ok(());
                }
                Ok(Err(err)) if err.matches(gio::IOErrorEnum::Cancelled) => {
                    tracing::debug!("Directory loading cancelled for '{}'", directory.uri());
                    return Ok(());
                }
                Ok(Err(err)) => {
                    tracing::warn!("Unreadable entry in directory: {err}");
                    break;
                }
                Ok(Ok(infos)) if infos.is_empty() => break,
                Ok(Ok(infos)) => {
                    for info in infos {
                        // Filter out non-images types and hidden files. The final decision if
                        // images are supported/kept will later be done by glycin when starting to
                        // load the images. Usually by inspecting the magic bytes.
                        if Self::is_visible_image(&info) {
                            let file = directory.child(info.name());
                            let entry =
                                Entry::from_info(file, Some(&info), Rc::clone(&dir_parent_sort));
                            entries.push((entry.file.uri(), entry));
                        }
                    }
                }
            }
        }

        if cancellable.is_cancelled() {
            tracing::debug!("Directory loading cancelled for '{}'", directory.uri());
            return Ok(());
        }

        let (old_len, new_len) = {
            // Here we use a nested scope so that the mutable borrow only lasts as long as
            // we need it
            let removed = imp.removed_uris.borrow();
            if !removed.is_empty() {
                entries.retain(|(uri, _)| !removed.contains(uri));
            }
            drop(removed);

            let mut files = imp.files.borrow_mut();
            let old_len = files.len() as u32;
            let mut existing = std::mem::take(&mut *files);
            if !existing.is_empty() {
                for (uri, _) in &entries {
                    existing.swap_remove(uri);
                    if existing.is_empty() {
                        break;
                    }
                }
                entries.extend(existing);
            }

            let order = imp.sort_order.get();
            let descending = imp.sort_descending.get();
            entries.sort_by(|(_, x), (_, y)| x.cmp_with(y, order, descending));

            let mut new_files = IndexMap::with_capacity(entries.len());
            new_files.extend(entries);
            let new_len = new_files.len() as u32;
            *files = new_files;
            (old_len, new_len)
        };

        if old_len > 0 || new_len > 0 {
            self.items_changed(0, old_len, new_len);
        }

        tracing::debug!(
            "Completed loading list of files of '{}' after {:#?}",
            directory.uri(),
            instant.elapsed(),
        );

        Ok(())
    }

    pub fn directory(&self) -> Option<gio::File> {
        self.imp().directory.borrow().clone()
    }

    pub fn index_of(&self, file: &gio::File) -> Option<usize> {
        self.imp().files.borrow().get_index_of(&file.uri())
    }

    pub fn n_files(&self) -> usize {
        self.imp().files.borrow().len()
    }

    pub fn contains_file(&self, file: &gio::File) -> bool {
        self.imp().files.borrow().contains_key(&file.uri())
    }

    pub fn before(&self, file: &gio::File) -> Option<gio::File> {
        let index = self.index_of(file)?;

        self.imp()
            .files
            .borrow()
            .get_index(index.checked_sub(1)?)
            .map(|x| &x.1.file)
            .cloned()
    }

    pub fn after(&self, file: &gio::File) -> Option<gio::File> {
        let index = self.index_of(file)?;

        self.imp()
            .files
            .borrow()
            .get_index(index.checked_add(1)?)
            .map(|x| &x.1.file)
            .cloned()
    }

    /// Returns `n` elements before and after given file
    #[allow(clippy::result_unit_err)]
    pub fn files_around(
        &self,
        file: &gio::File,
        n: usize,
    ) -> Result<IndexMap<GString, gio::File>, ()> {
        let Some(index) = self.index_of(file) else {
            // This can happen when the file is deleted the moment the view moves to it.
            // This frequently happens when the "Replace original" function is used in
            // editing.
            tracing::info!("URI not in model: {}", file.uri());
            return Err(());
        };

        let reduce = n.saturating_sub(index);

        Ok(self
            .imp()
            .files
            .borrow()
            .iter()
            .skip(index.saturating_sub(n))
            .take(n.saturating_mul(2).saturating_add(1).saturating_sub(reduce))
            .map(|(k, v)| (k.clone(), v.file.clone()))
            .collect())
    }

    /// Return first file
    pub fn first(&self) -> Option<gio::File> {
        self.imp()
            .files
            .borrow()
            .first()
            .map(|x| &x.1.file)
            .cloned()
    }

    /// Returns last file
    pub fn last(&self) -> Option<gio::File> {
        self.imp().files.borrow().last().map(|x| &x.1.file).cloned()
    }

    pub fn sort_order(&self) -> (SortOrder, bool) {
        let imp = self.imp();
        (imp.sort_order.get(), imp.sort_descending.get())
    }

    pub fn set_sort_order(&self, order: SortOrder, descending: bool) {
        let imp = self.imp();
        imp.sort_order.set(order);
        imp.sort_descending.set(descending);

        let n_items = {
            let mut files = imp.files.borrow_mut();
            let len = files.len();
            if len > 1 {
                let mut entries: Vec<(GString, Entry)> = files.drain(..).collect();
                entries.sort_by(|(_, a), (_, b)| a.cmp_with(b, order, descending));
                files.extend(entries);
            }
            len as u32
        };

        if n_items > 0 {
            self.items_changed(0, n_items, n_items);
            self.emmit_changed(&FileEvent::Sorted);
        }
    }

    pub fn remove(&self, file: &gio::File) -> Option<gio::File> {
        let uri = file.uri();
        self.mark_removed(&uri);
        let removed = self.imp().files.borrow_mut().shift_remove_full(&uri);
        if let Some((idx, _, entry)) = removed {
            self.items_changed(idx as u32, 1, 0);
            Some(entry.file)
        } else {
            None
        }
    }

    /// Insert a single entry into an already-sorted `IndexMap`
    fn insert_sorted(
        files: &mut IndexMap<GString, Entry>,
        uri: GString,
        entry: Entry,
        order: SortOrder,
        descending: bool,
    ) -> (bool, Option<u32>, u32) {
        if let Some((old_idx, _, existing)) = files.get_full_mut(&uri) {
            if existing.cmp_with(&entry, order, descending) == std::cmp::Ordering::Equal {
                *existing = entry;
                (false, Some(old_idx as u32), old_idx as u32)
            } else {
                files.shift_remove(&uri);
                let idx = files.partition_point(|_, x| x.cmp_with(&entry, order, descending).is_lt());
                files.shift_insert(idx, uri, entry);
                (false, Some(old_idx as u32), idx as u32)
            }
        } else {
            let idx = files.partition_point(|_, x| x.cmp_with(&entry, order, descending).is_lt());
            files.shift_insert(idx, uri, entry);
            (true, None, idx as u32)
        }
    }

    /// Determines if a `FileInfo` represents a visible image file
    fn is_visible_image(info: &gio::FileInfo) -> bool {
        // GVfs smb does not provide a CONTENT_TYPE if the content type is
        // ambiguous. This happens for png/apng. Since we
        // only need to know if something is probably an
        // image, we can use the FAST_CONTENT_TYPE in these cases.
        let content_type = info.attribute_string(gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE);
        let Some(mime_type) = content_type.and_then(|x| gio::content_type_get_mime_type(&x)) else {
            return false;
        };
        let hidden = if info.has_attribute(gio::FILE_ATTRIBUTE_STANDARD_IS_HIDDEN) {
            info.is_hidden()
        } else {
            false
        };

        mime_type.starts_with("image/") && !hidden
    }

    async fn query_visible_image_info(file: &gio::File) -> Option<gio::FileInfo> {
        let info = util::query_attributes_future(
            file,
            vec![
                gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE,
                gio::FILE_ATTRIBUTE_STANDARD_IS_HIDDEN,
                gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME,
                gio::FILE_ATTRIBUTE_STANDARD_SIZE,
                gio::FILE_ATTRIBUTE_TIME_MODIFIED,
                gio::FILE_ATTRIBUTE_TIME_MODIFIED_USEC,
            ],
        )
        .await
        .inspect_err(|err| tracing::warn!("Could not query file info '{}': {err}", file.uri()))
        .ok()?;

        Self::is_visible_image(&info).then_some(info)
    }

    fn mark_removed(&self, uri: &GString) {
        let imp = self.imp();
        imp.in_flight_generations.borrow_mut().remove(uri);

        if imp.loading_directory.get() > 0 {
            imp.removed_uris.borrow_mut().insert(uri.clone());
        }
    }

    fn mark_added(&self, uri: &GString) -> u64 {
        let imp = self.imp();
        if imp.loading_directory.get() > 0 {
            imp.removed_uris.borrow_mut().remove(uri);
        }
        let mut next_gen = imp.next_generation.get().wrapping_add(1);
        if next_gen == 0 {
            next_gen = 1;
        }
        imp.next_generation.set(next_gen);
        imp.in_flight_generations
            .borrow_mut()
            .insert(uri.clone(), next_gen);
        next_gen
    }

    fn is_current_generation(&self, uri: &GString, generation: u64) -> bool {
        self.imp().in_flight_generations.borrow().get(uri).copied() == Some(generation)
    }

    /// Signal that notifies about added/removed files
    pub fn connect_changed(&self, f: impl Fn(&FileEvent) + 'static) {
        self.connect_local("changed", false, move |args| {
            if let Some(file_event) = args
                .get(1)
                .and_then(|x| x.get().ok())
                .and_then(|x| FileEvent::from_variant(&x))
            {
                f(&file_event);
            } else {
                tracing::error!("Failed to read arguments from 'changed' signal.");
            }

            None
        });
    }

    pub fn emmit_changed(&self, file_event: &FileEvent) {
        self.emit_by_name::<()>("changed", &[&file_event.to_variant()]);
    }

    /// Insert a file into the sorted map using binary search
    async fn insert(&self, file: gio::File, info: Option<gio::FileInfo>, generation: u64) -> bool {
        let uri = file.uri();
        let cached_parent_sort = file.parent().and_then(|parent| {
            let parent_uri = parent.uri();
            self.imp()
                .dir_parent_sort
                .borrow()
                .as_ref()
                .filter(|(dir_uri, _)| *dir_uri == parent_uri)
                .map(|(_, sort)| Rc::clone(sort))
        });

        let entry = if let Some(parent_sort) = cached_parent_sort {
            let fetched_info = if info.is_some() {
                info
            } else {
                Entry::query_sort_info(&file).await
            };
            Entry::from_info(file, fetched_info.as_ref(), parent_sort)
        } else {
            Entry::new(file, info, &mut Default::default(), &mut Default::default()).await
        };

        if !self.is_current_generation(&uri, generation) {
            return false;
        }
        let imp = self.imp();
        let order = imp.sort_order.get();
        let descending = imp.sort_descending.get();
        let (inserted, old_idx, new_idx) = {
            let mut files = imp.files.borrow_mut();
            Self::insert_sorted(&mut files, uri, entry, order, descending)
        };
        match old_idx {
            None => self.items_changed(new_idx, 0, 1),
            Some(old) if old != new_idx => {
                self.items_changed(old, 1, 0);
                self.items_changed(new_idx, 0, 1);
            }
            Some(_) => {}
        }
        inserted
    }

    fn file_monitor_cb(
        &self,
        event: gio::FileMonitorEvent,
        file_a: &gio::File,
        file_b: Option<&gio::File>,
    ) {
        let uri_a = file_a.uri();
        match event {
            gio::FileMonitorEvent::Created
            | gio::FileMonitorEvent::MovedIn
            | gio::FileMonitorEvent::ChangesDoneHint => {
                // Changing file content could theoretically make it an image
                // by adding a magic byte
                let is_changes_done_hint = matches!(event, gio::FileMonitorEvent::ChangesDoneHint);
                if is_changes_done_hint && self.contains_file(file_a) {
                    return;
                }

                let generation = self.mark_added(&uri_a);
                let _gen_guard = InFlightGenGuard::new(self, uri_a.clone(), generation);

                glib::spawn_future_local(glib::clone!(
                    #[weak(rename_to = obj)]
                    self,
                    #[strong]
                    file_a,
                    async move {
                        let _gen_guard = _gen_guard;
                        let weak_obj = obj.downgrade();
                        drop(obj);

                        let Some(info) = Self::query_visible_image_info(&file_a).await else {
                            return;
                        };
                        let Some(obj) = weak_obj.upgrade() else {
                            return;
                        };
                        if !obj.is_current_generation(&uri_a, generation) {
                            return;
                        }
                        if is_changes_done_hint && obj.contains_file(&file_a) {
                            return;
                        }

                        let changed = obj.insert(file_a, Some(info), generation).await;
                        if changed {
                            tracing::debug!("File added: {uri_a}");
                            obj.emmit_changed(&FileEvent::New(uri_a.to_string()));
                        }
                    }
                ));
            }
            gio::FileMonitorEvent::Deleted
            | gio::FileMonitorEvent::MovedOut
            | gio::FileMonitorEvent::Unmounted => {
                tracing::debug!("File removed: {uri_a}");
                self.mark_removed(&uri_a);
                let removed = self.imp().files.borrow_mut().shift_remove_full(&uri_a);
                if let Some((idx, _, _)) = removed {
                    self.items_changed(idx as u32, 1, 0);
                    self.emmit_changed(&FileEvent::Removed(uri_a.to_string()));
                }
            }
            gio::FileMonitorEvent::Renamed => {
                if let Some(file_b) = file_b {
                    let uri_b = file_b.uri();
                    tracing::debug!("File moved from '{uri_a}' to '{uri_b}'");
                    self.mark_removed(&uri_a);
                    let removed_a = self.imp().files.borrow_mut().shift_remove_full(&uri_a);
                    if let Some((idx, _, _)) = &removed_a {
                        self.items_changed(*idx as u32, 1, 0);
                    }
                    let removed_a = removed_a.is_some();
                    let gen_b = self.mark_added(&uri_b);
                    let _gen_guard = InFlightGenGuard::new(self, uri_b.clone(), gen_b);

                    glib::spawn_future_local(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        #[strong]
                        file_b,
                        async move {
                            let _gen_guard = _gen_guard;
                            let weak_obj = obj.downgrade();
                            drop(obj);

                            let info_b = Self::query_visible_image_info(&file_b).await;
                            let Some(obj) = weak_obj.upgrade() else {
                                return;
                            };
                            if !obj.is_current_generation(&uri_b, gen_b) {
                                if removed_a {
                                    obj.emmit_changed(&FileEvent::Removed(uri_a.to_string()));
                                }
                                return;
                            }

                            if let Some(info_b) = info_b {
                                let inserted_b = obj.insert(file_b, Some(info_b), gen_b).await;
                                if obj.is_current_generation(&uri_b, gen_b) {
                                    if removed_a || inserted_b {
                                        obj.emmit_changed(&FileEvent::Moved(
                                            uri_a.to_string(),
                                            uri_b.to_string(),
                                        ));
                                    }
                                } else if removed_a {
                                    obj.emmit_changed(&FileEvent::Removed(uri_a.to_string()));
                                }
                            } else if removed_a {
                                obj.emmit_changed(&FileEvent::Removed(uri_a.to_string()));
                            }
                        }
                    ));
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, glib::Variant)]
pub enum FileEvent {
    New(String),
    Removed(String),
    Moved(String, String),
    Sorted,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(parent_sort: Rc<[glib::FilenameCollationKey]>, name: &str) -> Entry {
        Entry {
            parent_sort,
            name_key: glib::FilenameCollationKey::from(name),
            modified: None,
            size: None,
            type_key: String::new(),
            file: gio::File::for_path(format!("/tmp/{name}")),
        }
    }

    fn make_rich_entry(
        parent_sort: Rc<[glib::FilenameCollationKey]>,
        name: &str,
        modified: Option<(i64, i32)>,
        size: Option<u64>,
        type_key: &str,
    ) -> Entry {
        Entry {
            parent_sort,
            name_key: glib::FilenameCollationKey::from(name),
            modified,
            size,
            type_key: type_key.to_string(),
            file: gio::File::for_path(format!("/tmp/{name}")),
        }
    }

    #[test]
    fn entry_cmp_key_same_parent_and_mixed_parents() {
        let parent_a: Rc<[glib::FilenameCollationKey]> = Rc::from([
            glib::FilenameCollationKey::from("/"),
            glib::FilenameCollationKey::from("a"),
        ]);
        let parent_a_clone: Rc<[glib::FilenameCollationKey]> = Rc::from([
            glib::FilenameCollationKey::from("/"),
            glib::FilenameCollationKey::from("a"),
        ]);
        let parent_b: Rc<[glib::FilenameCollationKey]> = Rc::from([
            glib::FilenameCollationKey::from("/"),
            glib::FilenameCollationKey::from("b"),
        ]);
        let parent_a_sub: Rc<[glib::FilenameCollationKey]> = Rc::from([
            glib::FilenameCollationKey::from("/"),
            glib::FilenameCollationKey::from("a"),
            glib::FilenameCollationKey::from("sub"),
        ]);

        let e_a10 = make_entry(Rc::clone(&parent_a), "img10.png");
        let e_a2 = make_entry(Rc::clone(&parent_a), "img2.png");
        let e_a1_separate_rc = make_entry(parent_a_clone, "img1.png");
        let e_b1 = make_entry(Rc::clone(&parent_b), "img1.png");
        let e_sub0 = make_entry(Rc::clone(&parent_a_sub), "img0.png");

        // Same Rc pointer fast path
        assert_eq!(e_a2.cmp_key(&e_a10), std::cmp::Ordering::Less);
        assert_eq!(e_a10.cmp_key(&e_a2), std::cmp::Ordering::Greater);
        assert_eq!(e_a2.cmp_key(&e_a2), std::cmp::Ordering::Equal);

        // Equal parent keys across distinct Rc allocations
        assert_eq!(e_a1_separate_rc.cmp_key(&e_a2), std::cmp::Ordering::Less);

        // Mixed parents compare parent path before filename
        assert_eq!(e_a10.cmp_key(&e_b1), std::cmp::Ordering::Less);
        assert_eq!(e_a10.cmp_key(&e_sub0), std::cmp::Ordering::Less);
        assert_eq!(e_sub0.cmp_key(&e_b1), std::cmp::Ordering::Less);

        let mut entries = [
            ("b/img1.png", e_b1),
            ("a/img10.png", e_a10),
            ("a/sub/img0.png", e_sub0),
            ("a/img2.png", e_a2),
            ("a/img1.png", e_a1_separate_rc),
        ];
        entries.sort_by(|(_, x), (_, y)| x.cmp_key(y));
        let ordered: Vec<&str> = entries.iter().map(|(label, _)| *label).collect();
        assert_eq!(
            ordered,
            vec![
                "a/img1.png",
                "a/img2.png",
                "a/img10.png",
                "a/sub/img0.png",
                "b/img1.png",
            ]
        );
    }

    #[test]
    fn in_flight_generations_cleanup_and_aba_safety() {
        let model = LpFileModel::default();
        let uri = GString::from("file:///tmp/test.png");

        // Guard drop cleans up in_flight_generations when async callback finishes/early-returns
        let gen1 = model.mark_added(&uri);
        assert_eq!(gen1, 1);
        assert!(model.is_current_generation(&uri, gen1));
        assert_eq!(model.imp().in_flight_generations.borrow().len(), 1);
        {
            let _guard = InFlightGenGuard::new(&model, uri.clone(), gen1);
        }
        assert!(!model.is_current_generation(&uri, gen1));
        assert_eq!(model.imp().in_flight_generations.borrow().len(), 0);

        // ABA scenario: add (gen2) -> remove -> re-add (gen3) -> stale guard2 drops
        let gen2 = model.mark_added(&uri);
        let guard2 = InFlightGenGuard::new(&model, uri.clone(), gen2);
        assert!(model.is_current_generation(&uri, gen2));

        model.mark_removed(&uri);
        assert!(!model.is_current_generation(&uri, gen2));
        assert_eq!(model.imp().in_flight_generations.borrow().len(), 0);

        let gen3 = model.mark_added(&uri);
        assert_ne!(gen3, gen2);
        let guard3 = InFlightGenGuard::new(&model, uri.clone(), gen3);
        assert!(model.is_current_generation(&uri, gen3));
        assert!(!model.is_current_generation(&uri, gen2));

        // Dropping stale guard2 must NOT remove gen3
        drop(guard2);
        assert!(model.is_current_generation(&uri, gen3));
        assert_eq!(
            model
                .imp()
                .in_flight_generations
                .borrow()
                .get(&uri)
                .copied(),
            Some(gen3)
        );

        // Dropping active guard3 cleans up map to 0 entries
        drop(guard3);
        assert!(!model.is_current_generation(&uri, gen3));
        assert_eq!(model.imp().in_flight_generations.borrow().len(), 0);

        // Wrap-around skips 0
        model.imp().next_generation.set(u64::MAX);
        let gen_wrapped = model.mark_added(&uri);
        assert_eq!(gen_wrapped, 1);
        let guard_wrapped = InFlightGenGuard::new(&model, uri.clone(), gen_wrapped);
        drop(guard_wrapped);
        assert_eq!(model.imp().in_flight_generations.borrow().len(), 0);
    }

    #[test]
    fn cancel_cancels_cancellable_and_guard_handles_dropped_model() {
        let model = LpFileModel::default();
        let cancellable = gio::Cancellable::new();
        model
            .imp()
            .load_cancellable
            .replace(Some(cancellable.clone()));
        assert!(!cancellable.is_cancelled());

        model.cancel();
        assert!(cancellable.is_cancelled());
        assert!(model.imp().load_cancellable.borrow().is_none());

        let uri = GString::from("file:///tmp/dropped.png");
        let generation = model.mark_added(&uri);
        let guard = InFlightGenGuard::new(&model, uri, generation);
        drop(model);
        drop(guard);
    }

    #[test]
    fn load_directory_shares_parent_sort_and_insert_reuses_cache() {
        let dir_path =
            std::env::temp_dir().join(format!("loupe_file_model_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_path);
        std::fs::create_dir_all(&dir_path).unwrap();
        std::fs::write(dir_path.join("img10.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(dir_path.join("img2.png"), b"\x89PNG\r\n\x1a\n").unwrap();

        let ctx = glib::MainContext::new();
        ctx.block_on(async {
            let dir = gio::File::for_path(&dir_path);
            let initial_file = gio::File::for_path(dir_path.join("img10.png"));
            let model = LpFileModel::from_file(initial_file.clone()).await;

            model.load_directory(dir.clone()).await.unwrap();
            assert_eq!(model.n_files(), 2);
            assert_eq!(
                model.first().map(|f| f.basename().unwrap()),
                Some(std::path::PathBuf::from("img2.png"))
            );
            assert_eq!(
                model.last().map(|f| f.basename().unwrap()),
                Some(std::path::PathBuf::from("img10.png"))
            );

            let cached_sort = model
                .imp()
                .dir_parent_sort
                .borrow()
                .as_ref()
                .map(|(_, sort)| Rc::clone(sort))
                .expect("dir_parent_sort should be cached");

            {
                let files = model.imp().files.borrow();
                for entry in files.values() {
                    assert!(Rc::ptr_eq(&entry.parent_sort, &cached_sort));
                }
            }

            // Simulate live monitor insert using cached dir_parent_sort
            let new_file = gio::File::for_path(dir_path.join("img3.png"));
            std::fs::write(dir_path.join("img3.png"), b"").unwrap();
            let info = new_file
                .query_info_future(
                    gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME,
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::LOW,
                )
                .await
                .unwrap();
            let generation = model.mark_added(&new_file.uri());
            let _guard = InFlightGenGuard::new(&model, new_file.uri(), generation);
            assert!(model.insert(new_file.clone(), Some(info), generation).await);
            drop(_guard);

            assert_eq!(model.n_files(), 3);
            assert_eq!(model.index_of(&new_file), Some(1));
            {
                let files = model.imp().files.borrow();
                let inserted_entry = files.get(&new_file.uri()).unwrap();
                assert!(Rc::ptr_eq(&inserted_entry.parent_sort, &cached_sort));
            }
            assert_eq!(model.imp().in_flight_generations.borrow().len(), 0);
        });

        let _ = std::fs::remove_dir_all(&dir_path);
    }

    fn ordered_names(model: &LpFileModel) -> Vec<String> {
        model
            .imp()
            .files
            .borrow()
            .values()
            .map(|e| {
                e.file
                    .basename()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn sort_order_keys_and_defaults() {
        assert_eq!(SortOrder::default(), SortOrder::Name);
        assert_eq!(SortOrder::Name.as_key(), "name");
        assert_eq!(SortOrder::Modified.as_key(), "modified");
        assert_eq!(SortOrder::Size.as_key(), "size");
        assert_eq!(SortOrder::Type.as_key(), "type");

        assert_eq!(SortOrder::from_key("name"), SortOrder::Name);
        assert_eq!(SortOrder::from_key("modified"), SortOrder::Modified);
        assert_eq!(SortOrder::from_key("size"), SortOrder::Size);
        assert_eq!(SortOrder::from_key("type"), SortOrder::Type);
        assert_eq!(SortOrder::from_key("unknown"), SortOrder::Name);

        let model = LpFileModel::default();
        assert_eq!(model.sort_order(), (SortOrder::Name, false));
    }

    #[test]
    fn sort_order_name_modified_size_type_and_descending() {
        let parent: Rc<[glib::FilenameCollationKey]> =
            Rc::from([glib::FilenameCollationKey::from("/tmp")]);

        let model = LpFileModel::default();
        {
            let mut files = model.imp().files.borrow_mut();
            for entry in [
                make_rich_entry(
                    Rc::clone(&parent),
                    "b_medium.png",
                    Some((200, 0)),
                    Some(500),
                    "image/png",
                ),
                make_rich_entry(
                    Rc::clone(&parent),
                    "a_large.jpg",
                    Some((100, 0)),
                    Some(1000),
                    "image/jpeg",
                ),
                make_rich_entry(
                    Rc::clone(&parent),
                    "c_small.png",
                    Some((200, 0)),
                    Some(100),
                    "image/png",
                ),
                make_rich_entry(
                    Rc::clone(&parent),
                    "d_tiny.webp",
                    Some((300, 0)),
                    Some(50),
                    "image/webp",
                ),
            ] {
                files.insert(entry.file.uri(), entry);
            }
        }

        let items_changed_calls = Rc::new(Cell::new(0u32));
        let sorted_events = Rc::new(Cell::new(0u32));
        model.connect_items_changed({
            let calls = Rc::clone(&items_changed_calls);
            move |_, pos, removed, added| {
                assert_eq!(pos, 0);
                assert_eq!(removed, 4);
                assert_eq!(added, 4);
                calls.set(calls.get() + 1);
            }
        });
        model.connect_changed({
            let events = Rc::clone(&sorted_events);
            move |ev| {
                if matches!(ev, FileEvent::Sorted) {
                    events.set(events.get() + 1);
                }
            }
        });

        let tracked = gio::File::for_path("/tmp/b_medium.png");

        // Name ascending
        model.set_sort_order(SortOrder::Name, false);
        assert_eq!(model.sort_order(), (SortOrder::Name, false));
        assert_eq!(
            ordered_names(&model),
            vec!["a_large.jpg", "b_medium.png", "c_small.png", "d_tiny.webp"]
        );
        assert_eq!(model.index_of(&tracked), Some(1));

        // Name descending
        model.set_sort_order(SortOrder::Name, true);
        assert_eq!(
            ordered_names(&model),
            vec!["d_tiny.webp", "c_small.png", "b_medium.png", "a_large.jpg"]
        );
        assert_eq!(model.index_of(&tracked), Some(2));

        // Modified ascending (tie at 200 breaks naturally by Name ascending)
        model.set_sort_order(SortOrder::Modified, false);
        assert_eq!(
            ordered_names(&model),
            vec!["a_large.jpg", "b_medium.png", "c_small.png", "d_tiny.webp"]
        );

        // Modified descending (newest first, tie at 200 still breaks by Name ascending)
        model.set_sort_order(SortOrder::Modified, true);
        assert_eq!(
            ordered_names(&model),
            vec!["d_tiny.webp", "b_medium.png", "c_small.png", "a_large.jpg"]
        );
        assert_eq!(model.index_of(&tracked), Some(1));

        // Size ascending
        model.set_sort_order(SortOrder::Size, false);
        assert_eq!(
            ordered_names(&model),
            vec!["d_tiny.webp", "c_small.png", "b_medium.png", "a_large.jpg"]
        );
        assert_eq!(model.index_of(&tracked), Some(2));

        // Size descending
        model.set_sort_order(SortOrder::Size, true);
        assert_eq!(
            ordered_names(&model),
            vec!["a_large.jpg", "b_medium.png", "c_small.png", "d_tiny.webp"]
        );

        // Type ascending (image/jpeg, image/png [b before c], image/webp)
        model.set_sort_order(SortOrder::Type, false);
        assert_eq!(
            ordered_names(&model),
            vec!["a_large.jpg", "b_medium.png", "c_small.png", "d_tiny.webp"]
        );

        // Type descending (image/webp, image/png [b before c], image/jpeg)
        model.set_sort_order(SortOrder::Type, true);
        assert_eq!(
            ordered_names(&model),
            vec!["d_tiny.webp", "b_medium.png", "c_small.png", "a_large.jpg"]
        );

        // Verify ListModel interface & signal emission counts
        assert_eq!(model.n_items(), 4);
        assert_eq!(model.item_type(), gio::File::static_type());
        assert_eq!(items_changed_calls.get(), 8);
        assert_eq!(sorted_events.get(), 8);
    }

    #[test]
    fn load_directory_respects_active_sort_order_and_real_metadata() {
        let dir_path = std::env::temp_dir().join(format!(
            "loupe_file_model_sort_real_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir_path);
        std::fs::create_dir_all(&dir_path).unwrap();

        std::fs::write(dir_path.join("alpha.png"), vec![0u8; 300]).unwrap();
        std::fs::write(dir_path.join("beta.jpg"), vec![0u8; 50]).unwrap();
        std::fs::write(dir_path.join("gamma.webp"), vec![0u8; 150]).unwrap();

        let ctx = glib::MainContext::new();
        ctx.block_on(async {
            let dir = gio::File::for_path(&dir_path);
            let model = LpFileModel::default();
            model.set_sort_order(SortOrder::Size, true);
            model.load_directory(dir).await.unwrap();

            assert_eq!(
                ordered_names(&model),
                vec!["alpha.png", "gamma.webp", "beta.jpg"]
            );

            model.set_sort_order(SortOrder::Size, false);
            assert_eq!(
                ordered_names(&model),
                vec!["beta.jpg", "gamma.webp", "alpha.png"]
            );

            model.set_sort_order(SortOrder::Type, false);
            assert_eq!(
                ordered_names(&model),
                vec!["beta.jpg", "alpha.png", "gamma.webp"]
            );
        });

        let _ = std::fs::remove_dir_all(&dir_path);
    }
}
