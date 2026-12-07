# GNOME Loupe — Comprehensive Codebase Audit & Engineering Roadmap (`TODO.md`)

> Generated from an exhaustive line-by-line audit of the entire codebase (~20,280 lines across all Rust sources, GTK/Adwaita `.ui` templates, CSS, GSchemas, Meson/Cargo build scripts, icons, and i18n manifests).
>
> **Execution Strategy:** Tasks are partitioned into **9 file-disjoint Workstreams (`WS-1` .. `WS-9`)** plus **Integration & Verification (`WS-10`)** so parallel subagents can implement fixes simultaneously with **zero merge conflicts** and strict impact safety.

---

## Cross-Workstream API Contracts (Do Not Break)

- `util::untrash(path: &Path) -> anyhow::Result<gio::File>` (`WS-2` defines, `WS-6` consumes the actual restored `gio::File`).
- `Decoder::new(file: gio::File, mime_type: Option<String>, tiles: Arc<SharedFrameBuffer>, cancellable: gio::Cancellable)` (`WS-4` defines, `WS-5` calls).
- `LpImage::print_data(&self, scale: f64) -> Option<gdk::Texture>` (`WS-5` keeps signature & fixes rotation sign; `WS-9` replaces `.unwrap()` with `.context(...)`).
- `LpDrawCanvas` new public API (`WS-8A` defines in `src/widgets/draw.rs`, `WS-8B` wires in `src/widgets/edit_window.rs` & `.ui`):
  - `crop_to_selection(&self) -> bool`
  - `rotate_90(&self, clockwise: bool) -> bool`
  - `flip_horizontal(&self) -> bool`
  - `flip_vertical(&self) -> bool`
  - `has_active_text_popover(&self) -> bool`
  - `load_with_cancellable(&self, file: gio::File, cancellable: Option<&gio::Cancellable>) -> impl Future<Output = Result<(), glycin::Error>>`
  - `canvas_dimensions(&self) -> Option<(i32, i32)>`
- Icons in `data/resources/icons/scalable/actions/` (`WS-1` bundles, `WS-8B` uses):
  - All 12 `loupe-tool-*-symbolic.svg`, plus new `loupe-tool-move-symbolic.svg`, plus retained `crop-symbolic.svg`, `edit-mirror-horizontally-symbolic.svg`, `edit-mirror-vertically-symbolic.svg`.

---

## WS-1: Build System, Resources, Icons, CSS, Shortcuts Dialog & i18n

**Owned files:** `po/POTFILES.in`, `data/meson.build`, `data/icons/meson.build`, `data/org.gnome.Loupe.gschema.xml.in`, `data/org.gnome.Loupe.metainfo.xml.in.in`, `data/resources/style.css`, `data/resources/edit.css`, `data/resources/edit_crop.css`, `data/resources/shortcuts-dialog.ui`, `data/resources/icons/scalable/actions/*`, `data/icons/hicolor/scalable/actions/*`, `build.rs`, `src/meson.build`, `install.sh`

- [x] **WS-1.1 [CRITICAL][Build/i18n]** Fix `po/POTFILES.in`: remove the 5 deleted `src/widgets/edit*` / `crop*` entries (`lines 26-30`) and add `src/widgets/draw.rs` in alphabetical order so `xgettext` / `loupe-pot` succeeds and drawing UI strings are translatable.
- [x] **WS-1.2 [HIGH][Build]** Fix `data/meson.build:128`: validate compiled GSchema in `meson.current_build_dir()` instead of `meson.current_source_dir()`.
- [x] **WS-1.3 [HIGH][Build]** Fix `src/meson.build:56-82`: pass `env: cargo_env` to `cargo-doc` and configure `GSETTINGS_SCHEMA_DIR` for `cargo-test` where applicable.
- [x] **WS-1.4 [HIGH][Resources/Icons]** Move all 12 `loupe-tool-*-symbolic.svg` icons from `data/icons/hicolor/scalable/actions/` into `data/resources/icons/scalable/actions/` (removing the hicolor action install block in `data/icons/meson.build`), so drawing tool icons work in `cargo run` and uninstalled builds.
- [x] **WS-1.5 [HIGH][Resources/Icons]** Create `data/resources/icons/scalable/actions/loupe-tool-move-symbolic.svg` (replacing KDE-only `transform-move-symbolic`), retain `crop-symbolic.svg`, `edit-mirror-horizontally-symbolic.svg`, and `edit-mirror-vertically-symbolic.svg` for Edit mode transforms, and delete orphaned `data/resources/edit_crop.css` + unused `apply-crop-symbolic.svg` and `aspect-ratio-*.svg` icons.
- [x] **WS-1.6 [HIGH][CSS]** Fix `data/resources/edit.css`:
  - Remove invalid GTK4 CSS properties `max-width` / `max-height` (`lines 63-64`) that produce runtime parser errors.
  - Fix broken icon selector `.square-buttons button > widget` -> `.square-buttons button image, .square-buttons menubutton image` (`lines 29-32`).
  - Fix `colorbutton` -> `colordialogbutton` (`lines 44-53`) for GTK4 `GtkColorDialogButton`.
  - Make `.draw-sidebar` border RTL-aware (`:dir(ltr)` / `:dir(rtl)`).
- [x] **WS-1.7 [LOW][CSS]** Fix `data/resources/style.css`:
  - Remove duplicate `@import 'edit.css';` (`line 1`, already loaded by `application.rs`).
  - Fix invalid alpha `rgba(0, 0, 0, 200)` -> `rgba(0, 0, 0, 0.78)` (`line 53`).
  - Fix unitless `--dim-opacity` in `color-mix()` (`line 68`) to `calc(var(--dim-opacity) * 100%)`.
- [x] **WS-1.8 [HIGH][UX/Docs]** Update `data/resources/shortcuts-dialog.ui`:
  - Remove/update obsolete crop/mirror shortcuts (`H` is now Highlighter, not Mirror Horizontally).
  - Add missing Viewer/App shortcuts (`Ctrl+O`, `Ctrl+P`, `Ctrl+E`, `Ctrl+,`, `F5`, `Ctrl+3`, `Page_Up`/`Page_Down`).
  - Add complete Editing & Drawing Tools shortcuts (Undo/Redo, Cut/Copy/Paste/Select All/Delete/Clear Selection, Crop/Rotate/Flip, Canvas Zoom, Text Apply/Cancel, all 14 tools).
- [x] **WS-1.9 [LOW][Build/Meta]** Fix `build.rs` dotfile filter (`file_name().starts_with('.')`) and emit `cargo::rerun-if-changed` for subdirectories; add `<range min="-1"/>` to `window-width`/`window-height` in `data/org.gnome.Loupe.gschema.xml.in` and unify External Editor copy; update `install.sh` (`pkill -u "$(id -u)"`, versioned `pkg-config` checks, `glib-compile-schemas` check, dynamic `app_id` service path); update `metainfo.xml.in.in` feature description.

---

## WS-2: Core App, Entrypoint, Settings, Utils & Root Helpers

**Owned files:** `src/lib.rs`, `src/about.rs`, `src/application.rs`, `src/util.rs`, `src/util/gettext.rs`, `src/util/root.rs`

- [x] **WS-2.1 [CRITICAL][Bug/Hang]** Fix `util::untrash()` (`src/util.rs:114-189`):
  - Fix infinite loop & filename corruption on multi-dot filenames (e.g. `photo.v1.png`): append `.` + `ext` directly to `OsString` instead of `new_path.set_extension(ext)`.
  - Change `else { break; }` (`line 140`) to `else { continue; }` when an unrelated trashed entry lacks `TRASH_ORIG_PATH`.
  - Replace synchronous `query_exists` with async `query_info_future` and batch `next_files_future(64, ...)`.
  - Return `anyhow::Result<gio::File>` (the actual restored target file) with a bounded collision retry cap.
- [x] **WS-2.2 [MEDIUM][Stability]** Fix `util::query_attributes()` (`src/util.rs:61-66`) panic on empty `Vec<&str>` using `split_first()`; cache `locale_settings()` via `OnceLock` instead of calling MT-unsafe `libc::localeconv()` repeatedly; remove unused `std::fmt::Debug` import.
- [x] **WS-2.3 [MEDIUM][Bug]** Fix `gettext::apply_unicode_escapes()` & `freplace()` (`src/util/gettext.rs:22-28, 58-87`):
  - Preserve literal backslashes and following chars when not `\u{...}`; return `None` on unclosed `\u{...}` at EOF.
  - Build `freplace()` in a single pass so substituted arguments containing `{}` are not re-substituted.
- [x] **WS-2.4 [MEDIUM][Bug/UX]** Fix `LpApplication` (`src/application.rs`):
  - Fix self-exclusion check (`line 235`): strip `.desktop` suffix before comparing against `config::APP_ID`, and downcast `DesktopAppInfo` instead of re-parsing desktop files from disk.
  - Prevent stacking duplicate `PreferencesDialog`s when pressing `Ctrl+,` repeatedly (`visible_dialog()` check).
  - Handle stale/uninstalled configured `external-editor` clearly instead of silently showing `"Ask every time"`.
  - Call `win.present()` immediately in `LpApplication::open()` so windows do not stall for 2 seconds on launch.
  - Handle `gdk::Display::default()` gracefully in `startup()` without panicking; unify external editor wording.
- [x] **WS-2.5 [MEDIUM][Stability/Tech Debt]** Fix `src/lib.rs`, `src/about.rs`, and `src/util/root.rs`:
  - Log `bindtextdomain`/`textdomain` errors instead of `.unwrap()` panics (`src/lib.rs:106-107`); remove duplicate `gio` import.
  - Remove dead `ParentWindow::edit_window()` in `src/util/root.rs:73-80`.
  - Make `about::dialog()` / `debug_info()` non-blocking / clean up copyright year and issue URL (`/-/work_items`).

---

## WS-3: FileModel, Metadata, PropertiesView & ErrorDetails

**Owned files:** `src/file_model.rs`, `src/metadata.rs`, `src/metadata/file.rs`, `src/widgets/properties_view.rs`, `src/widgets/properties_view.ui`, `src/widgets/error_details.rs`, `src/widgets/error_details.ui`

- [x] **WS-3.1 [CRITICAL][Data Loss]** Fix `Metadata::merge()` (`src/metadata.rs:113-116`): do not overwrite populated `self.metadata` when `other.metadata` is empty or when `self.metadata` has `key_value`/`pixel_density` (since `gufo::Metadata::is_empty()` ignores `key_value`), fixing wiped PNG text chunks (`Author`, `Copyright`, `Software`, `Comment`).
- [x] **WS-3.2 [HIGH][Bug]** Fix `Metadata::originally_created()` (`src/metadata.rs:237-250`): use `fixed.naive_local()` instead of `fixed.naive_utc()` and pass `fixed.timezone().local_minus_utc()` directly without `* 60` (it is already in seconds).
- [x] **WS-3.3 [HIGH][Bug/FFI Safety]** Guard against division by zero, `NaN`, `inf`, and `<= 0` in `exposure_time()`, `f_number()`, `focal_length()`, `lens()`, and `gps_location*()` (`src/metadata.rs:266-448`), formatting `f_number`/`focal_length` cleanly without float noise and validating lat/lon ranges `[-90, 90]` / `[-180, 180]` before calling `libgweather`.
- [x] **WS-3.4 [HIGH][Bug]** Fix `Metadata::cicp_description()` & `icc_string()` (`src/metadata.rs:459-526`):
  - Map all `TransferCharacteristics` (`Bt709`, `Bt470M`, `Bt470BG`, `Bt601`, `Linear`, `Bt709Bit10`, `Bt709Bit12`, `Hlg`, `Srgb`, `Pq`, `Dci`, `Unspecified`, `Unknown`), `ColorPrimaries`, and `MatrixCoefficients` without trailing commas; label `Srgb` accurately.
  - Fall back to `ascii_string` / `mac_string` for ICC v2 profiles and first non-empty `Localizable` string; fall back to CICP if ICC description is empty.
  - Unify `is_svg()` to `mime == "image/svg" || mime.starts_with("image/svg+")`; trim & case-insensitively deduplicate `maker_model()`.
- [x] **WS-3.5 [MEDIUM][Bug]** Fix `FileInfo::new()` (`src/metadata/file.rs:38, 46-47`): check `has_attribute(STANDARD_SIZE)` so 0-byte files report `0 B` instead of hidden, and drop unused `STANDARD_CONTENT_TYPE` query.
- [x] **WS-3.6 [HIGH][Panic/Perf/Race]** Harden & optimize `LpFileModel` (`src/file_model.rs`):
  - Replace `OnceCell::set(...).unwrap()` panics (`lines 176, 189`) with safe `RefCell<Option<...>>` (cancelling any prior monitor if reloaded).
  - Batch `enumerator.next_files_future(128, ...)` instead of `1` (`line 216`); skip redundant ancestor queries for children in `load_directory` and cache ancestor query failures.
  - Replace synchronous main-thread `Self::is_image_file()` (`lines 381-390`) with an async check using `STANDARD_FAST_CONTENT_TYPE` + `STANDARD_IS_HIDDEN` (matching `load_directory` so SMB PNGs work and hidden files don't leak).
  - Emit `FileEvent::Removed(uri_a)` when `Renamed` turns an image into a non-image or hidden file (`lines 472-500`).
  - Fix async/sync races: track removed URIs during `load_directory` so deleted/unsupported files aren't resurrected at merge; verify file wasn't deleted while `insert().await` was in flight; skip redundant `Entry::new` on `ChangesDoneHint` if already in model; use binary-search insertion (`partition_point` + `shift_insert`) instead of full `O(N log N)` re-sort on single insert; use saturating arithmetic in `files_around()`.
- [x] **WS-3.7 [HIGH][Perf/Bug]** Fix `LpPropertiesView` (`src/widgets/properties_view.rs` & `.ui`):
  - Remove synchronous main-thread `get_file_display_name` in `update()`: extract folder name safely from `host_path` (fixing Flatpak sandbox failure) and query `STANDARD_DISPLAY_NAME` asynchronously for `gio::File` parents with stale-image guard.
  - Fix `physical_size()` & `pixel_density()`: return `None` when `width <= 0 || height <= 0` or `dpi <= 0 || !is_finite()`, and swap X/Y DPI for 90°/270° orientations.
  - Reset all rows/visibility/actions when `image` or `file` is `None`; avoid flashing `"Unknown"` before format metadata arrives; fix duplicate `<style>` block in `properties_view.ui:137-164`; fix copy-pasted translator comment on `Point`.
- [x] **WS-3.8 [HIGH][Bug/GObject]** Fix `LpErrorDetails` (`src/widgets/error_details.rs` & `.ui`):
  - Call `self.parent_constructed()` in `ObjectImpl::constructed()` and remove `"Some test text"`.
  - Log `UriLauncher::launch` errors, show feedback on copy, set `min-content-height` & `cursor-visible="false"` in `error_details.ui`.

---

## WS-4: Decoder Pipeline, Glycin/SVG Formats & Tiling Engine

**Owned files:** `src/decoder.rs`, `src/decoder/formats.rs`, `src/decoder/formats/glycin_proxy.rs`, `src/decoder/formats/svg.rs`, `src/decoder/tiling.rs`

- [x] **WS-4.1 [CRITICAL][OOM/GPU Limit]** Add automatic raster tiling for huge images in `src/decoder/formats/glycin_proxy.rs`: when a decoded `glycin::Frame` exceeds `MAX_SINGLE_TEXTURE_SIDE` (e.g. `4096` px), slice the frame buffer into `2048×2048` `gdk::MemoryTexture` tiles using the existing `Tile` / `TiledImage` structure so 20000×20000 images never exceed `GL_MAX_TEXTURE_SIZE` / Vulkan limits.
- [x] **WS-4.2 [HIGH][Bug]** Fix `FrameBuffer::is_empty()` (`src/decoder/tiling.rs:187-191`): change `.is_some_and(...)` to `.is_none_or(|x| x.tile_layers.is_empty())` so empty buffers properly fall back to `previous_frame_buffer` during reload.
- [x] **WS-4.3 [HIGH][Bug/Animation]** Fix ghost empty `TiledImage` at `images[0]` (`src/decoder/tiling.rs:655-696`, `src/decoder/formats/glycin_proxy.rs:70-92`): replace an empty front `TiledImage` in `push_frame` (instead of pushing Frame 0 at `images[1]`), pass actual `(frame.width(), frame.height())` to `push_frame`, and emit `DecoderUpdate::Animated` *after* `push_frame` + `Redraw`.
- [x] **WS-4.4 [HIGH][Race/Cancellation]** Thread `gio::Cancellable` into `Decoder::new(...)` and attach `loader.cancellable(&cancellable)` before `loader.load().await` (`src/decoder.rs:149-182`). Suppress `DecoderUpdate::Error` in `UpdateSender::spawn_error_handled` (`decoder.rs:101`) and `Svg::new` (`svg.rs:155`) when `err.is_cancelled()` or `cancellable.is_cancelled()`.
- [x] **WS-4.5 [HIGH][Hang/NaN/Seams]** Harden `src/decoder/tiling.rs`:
  - Fix `round()` (`lines 60-67`) to round rect edges `(x1, y1, x2, y2)` instead of `(x, y, w, h)` independently, eliminating 1px grid seams and overlaps at fractional zoom/HiDPI.
  - Guard `relevant_tiles()` (`lines 475-485`) against `tile_width == 0 || tile_height == 0` and non-finite `preload_area`, clamp bounds to `[0, scaled_dimensions]`, and fix the off-by-one inclusive loop rendering an extra out-of-bounds row/column.
  - Guard `Tile::add_to_snapshot` and `TiledImage::cleanup` against `zoom <= 0. || !zoom.is_finite()` and non-finite `width`/`height`.
  - Round (instead of truncate) in `zoom_to_level()` (`line 524`) and remove dead `new_store.original_dimensions();` (`line 689`).
  - Cache `LOUPE_TILING_DEBUG` env var in a `LazyLock<bool>` instead of querying `std::env::var_os` per tile per frame (`line 120`).
  - Bound SVG tile dimensions to a fixed reasonable maximum (e.g. `1024×1024`) in `get_layer_tiling_or_default` to avoid 300MB+ single-layer VRAM spikes on 4K/5K HiDPI displays, and deduplicate `top_layer` in `cleanup()`.
- [x] **WS-4.6 [MEDIUM][Stability/Perf]** Harden `src/decoder/formats/svg.rs` and `glycin_proxy.rs`:
  - Replace `.unwrap()` on `RwLock` (`svg.rs:87, 113`) with poison-safe recovery.
  - Clamp SVG `FrameRequest::clip` area (`svg.rs:128-135`) to `[0, total]` with `width >= 1 && height >= 1`; validate `width > 0 && height > 0` and clamp proportionally to `RSVG_MAX_SIZE` in `render_print()` (`svg.rs:195`).
  - Replace unbounded `wakeup` channel in `svg.rs` with `async_channel::bounded(1)` (ignoring `Full`).
  - In `glycin_proxy.rs`: use `bounded(1)` for `next_frame_send`, check `while tiles.n_frames() < FRAME_BUFFER` at the top of the loop, and cap frame buffer count by decoded byte budget (e.g. max 128 MB, min 2 frames) so 4K/8K animations don't OOM.
  - Unify SVG MIME check in `decoder.rs:194` to `mime_type == "image/svg" || mime_type.starts_with("image/svg+")`.

---

## WS-5: Image Widget Core, Rendering, Interactions (`LpImage`) & `src/editing.rs`

**Owned files:** `src/editing.rs`, `src/editing/preview.rs` (remove), `src/widgets/image.rs`, `src/widgets/image/{loading,rendering,background_color,metadata,zoom,pan,rotation,scrollable,input_handling,drag,editing,printing}.rs`

- [x] **WS-5.1 [CRITICAL][Race/Animation Leak]** Fix `LpImage::load()` & animation lifecycle (`src/widgets/image.rs`, `src/widgets/image/loading.rs`):
  - Add `load_id: Cell<u64>` and `load_cancellable: RefCell<Option<gio::Cancellable>>`; increment `load_id`, cancel prior `load_cancellable`, and pass fresh `Cancellable` into `Decoder::new`. Discard `decoder_update`, `check_editable`, and `background_color_guess` results if `self.load_id.get() != my_load_id`.
  - Add `stop_animation()` calling `id.remove()` on `self.tick_callback.take()` and resetting `last_animated_frame`; call it at start of `load()`, before setting a new tick callback, on error, and in `dispose()`. Guard negative clock delta with `u64::try_from(elapsed).unwrap_or(0)`.
  - Reset `is_loaded` (tracking `is_reload` separately if needed for error handling), `specific_error` (allow updating error even if already in error state), `editable` (with notify), `is_deleted`, and `background_color` cleanly at start of `load()`; reset `previous_frame_buffer` on error and don't clobber non-empty `previous_frame_buffer` with an empty `frame_buffer` on rapid double-reload.
  - Fix `RefCell` borrow across `.await` in `check_editable()` (`loading.rs:299-302`) by binding `let mime_type = obj.metadata().mime_type();` before `.await`, and check `glycin::config::Config::cached().loader(&mime_type)` (supporting all decodable non-animated formats in Draw mode rather than only `REQUIRED_OPERATIONS`).
  - Fix `ObjectImpl::dispose()` (`image.rs:369-377`): use `.get()` instead of `.rotation_animation()` / `.zoom_animation()` (`get_or_init`), cancel `file_monitor`, drop `decoder`, stop animation, and reset frame buffers.
  - Trigger `reload_file_info()` on `FileMonitorEvent::AttributeChanged` and after `editing::Queue::write_to_image()`.
- [x] **WS-5.2 [CRITICAL][Bug]** Fix EXIF double-negated rotation in `src/widgets/image/printing.rs:34` and `src/widgets/image/drag.rs:47` (pass `+orientation.rotate().degrees() as f32` instead of `-`, use `active_frame_buffer()`, guard `long_side > 0`, and compute bounds from the explicit orientation/rotation).
- [x] **WS-5.3 [CRITICAL][Bug]** Fix pinch-to-zoom & non-animated scroll zoom ignoring cursor/pinch center (`src/widgets/image/zoom.rs:189-208, 301-324`): when `zoom_cursor_target` is `None` and `cur` is `Some(cur)`, use `obj.widget_to_img_coord(cur)` and `cur`; store `(cur_pos, img_pos)` together in `zoom_cursor_target` so pointer leave mid-animation doesn't jump.
- [x] **WS-5.4 [CRITICAL][Bug]** Fix `rotate_by()` desynchronizing `zoom` and `zoom_target` in Best-Fit mode (`src/widgets/image/rotation.rs:99-105`): update `imp.set_zoom_target(target_zoom)`, clear `zoom_cursor_target`, and skip `zoom_animation` when `target_zoom == self.zoom()`. Pause `rotation_animation` in `reset_rotation()`, and normalize angle before `Rotation::try_from`.
- [x] **WS-5.5 [HIGH][Math/Stability]** Fix `zoom.rs`, `scrollable.rs`, `rendering.rs`, `metadata.rs`:
  - Fix `image_size_available()` (`metadata.rs:95`): `let (w, h) = self.obj().image_size(); w > 0 && h > 0` instead of lexicographic tuple `>`.
  - Guard `zoom_level_best_fit_for_rotation()` (`zoom.rs:41-70`) against `image_width <= 0 || image_height <= 0 || widget_width <= 0 || widget_height <= 0` and non-finite `max_zoom_factor`.
  - Guard `zoom_to_full()`, `set_zoom_aiming()`, and `set_rotation()` against `NaN`/`Inf`/`<= 0.0`.
  - Pause running `zoom_animation` in `zoom_to_full()` early-return, non-animated branch, and `zoom_gesture.connect_begin` (syncing `zoom_target` to current `zoom`). Call `configure_adjustments()` + `queue_draw()` in `zoom_animation.connect_done`.
  - Fix `set_hadj_value` / `set_vadj_value` (`scrollable.rs:114-124`) `f64::clamp` panic hazard when `upper - page_size < 0` or `NaN`.
  - Fix `is_hscrollable` / `is_vscrollable` rounding & 180°/360° float precision drift (`scrollable.rs:134-150`, `metadata.rs:56-64`).
  - Fix `snapshot_rotate_mirror` (`rendering.rs:253-270`) 1px odd-dimension shift; transform `viewport()` and `widget_to_img_coord()` by inverse rotation/mirroring for rotated SVGs; fix HiDPI `ScalingFilter` check (`obj.zoom() < 1.`); bypass `round_f64`/`round_f32` during `rotation_animation` & active gestures without calling `get_or_init`; clamp `measure()` `max_width`/`max_height` >= 1.0; clamp `new_zoom` to `max_zoom()` and emit `notify_zoom`/`notify_zoom_target` on scale change (`rendering.rs:40-47`).
- [x] **WS-5.6 [HIGH][Input/Perf]** Fix `input_handling.rs`, `pan.rs`, and `background_color.rs`:
  - Connect `connect_cancel` on `drag_gesture`, `rotation_gesture`, and `zoom_gesture` to reset `"grabbing"` cursor and `locked_gestured`.
  - Pause `rotation_animation` in `rotation_gesture.connect_begin`; use `obj.set_rotation()` instead of direct field set; prevent `zoom_gesture.connect_end` from clobbering `rotation_gesture` or snapping back slightly above best-fit; return `Proceed` on horizontal-only scroll (`y == 0.0`); replace `activate_action(...).unwrap()` (`input_handling.rs:165`) with error logging; cancel kinetic deceleration on `pan()` and track scroll-zoomed state for `scroll_end`.
  - Fix `background_color_guess()`: retry on `map`/`realize` if unrooted during preload (or use `CairoRenderer` fallback), gate with `load_id` & in-flight flag, composite `fg` alpha over `default_color` before `contrast_ratio()`, precompute `relative_luminance(&default_color)` outside the pixel loop, use `stride.saturating_sub(...)`, and call `queue_draw()` in `set_fixed_background_color()`.
- [x] **WS-5.7 [HIGH][Panic/Cleanup]** Fix `src/editing.rs` (`line 61` `.unwrap()` panic on `image.file()`, preserve/report errors on failed rotation write instead of silently dropping) and delete orphaned `src/editing/preview.rs`, `src/widgets/image/editing.rs`, and unused `overwrite_dimensions` / `original_orientation` / `operations` / `duplicate_from` fields & methods.

---

## WS-6: Main Window, ImageWindow, Actions & Controls

**Owned files:** `src/widgets/window.rs`, `src/widgets/window.ui`, `src/widgets/image_window.rs`, `src/widgets/image_window.ui`, `src/widgets/image_window/actions.rs`, `src/widgets/image_window/controls.rs`

- [x] **WS-6.1 [CRITICAL][Shortcuts/Leak]** Eliminate cross-mode shortcut leaks & 512 MB `LpEditWindow` memory leak:
  - In `LpWindow::show_image()` (`window.rs:365-369`), clear `self.imp().edit_window_child.set_child(gtk::Widget::NONE)` when returning to the viewer so `LpEditWindow` + `LpDrawCanvas` + undo history are immediately freed and `edit_window()` returns `None`.
  - In `LpImageWindow::update_accel_status()` (`image_window.rs:1019-1040`), set `shortcut_controller.set_propagation_phase(PropagationPhase::None)` when `!self.is_mapped()` or `visible_dialog().is_some()` (restoring `Bubble` otherwise), and disable `win.trash`, `win.delete`, `win.edit`, `win.edit-external`, `win.rotate-cw`, `win.rotate-ccw`, etc. when unmapped (entering Edit mode).
  - Move `Page_Up`/`Page_Down` into `ActionPartGlobal::add_accels`/`remove_accels` (or gate them on `image_window.is_mapped() && visible_dialog().is_none()`) so they don't switch images while editing.
  - Fix `LpWindow` `Ctrl+C` binding (`window.rs:105-123`): remove the redundant `edit_window` branch (let `LpEditWindow` own `Ctrl+C` with its text-input guard) and check `visible_dialog().is_none() && image_window.is_showing_image()` + `GtkEditable`/`GtkTextView` focus check before copying image.
- [x] **WS-6.2 [HIGH][Bug/Stability]** Fix `LpWindow` lifecycle & size persistence (`src/widgets/window.rs`, `window.ui`):
  - Add a `close_in_flight: Cell<bool>` re-entrancy guard in `close_request()` so rapid `Ctrl+W` / close clicks cannot spawn duplicate `"Save Changes?"` dialogs, and cancel `size_save_timeout` on close.
  - Fix CSD shadow size drift and excessive dconf writes: read `self.default_size()` (or `self.width()`/`self.height()`, NEVER `GdkSurface` size which includes CSD shadows), trigger debounced save from `notify::default-width`, `notify::default-height`, and `notify::maximized` instead of `WidgetImpl::size_allocate`, and replace `Rc<Cell<bool>>` with `.take()` inside the timeout closure.
  - Fix `resize_default()` (`window.rs:272-287`): check `width <= min_width_for_overlay` (not `&& height`), pass `Some(&self.settings())` to `LengthUnit::Sp.to_px()`, and use `> 1` consistently. Remove dead `narrow_layout`/`wide_layout` properties and overlapping `min-width: 590sp` breakpoint in `window.ui`.
- [x] **WS-6.3 [HIGH][Bug]** Fix `LpImageWindow::image_size_available()` & `image_error()` (`image_window.rs:955-986`): check `self.try_window().is_some_and(|w| w.is_visible())` instead of `self.is_visible()` (always `true` on child widget), and replace remaining `.window()` panicking calls with `try_window()`/`window_inspect()`.
- [x] **WS-6.4 [HIGH][Bug/Actions]** Fix action state management in `image_window.rs` & `actions.rs`:
  - Enable/disable `Action::Delete` (`Shift+Delete`) alongside `Action::Trash`.
  - Update `Action::First`, `Action::Last`, `Action::ImageLeft`, `Action::ImageRight` alongside `Previous`/`Next`; disable `Action::LeaveFullscreen` when `!is_fullscreen`.
  - Move `Action::EditExternal` and `Action::CopyImage` out of error-enabled states (require `is_showing_image()` / `!is_error()`).
  - Fix `Action::Edit` (`actions.rs:293`) to synchronous `install_action`.
- [x] **WS-6.5 [HIGH][Bug/UX]** Fix `open_in_editor()` (`image_window.rs:570-638`) & `trash` undo (`image_window.rs:709-727`):
  - When `app_id.is_empty()` ("Ask every time"), launch via `gtk::FileLauncher` with `set_always_ask(true)` (matching GSchema/Preferences label and working inside Flatpak!).
  - When `app_id` is configured, support URI-only apps (`launch_uris` fallback when `!supports_files()`), guard against concurrent calls and current-file changes across the confirmation dialog `.await`, and show a toast on error.
  - In `trash` undo: use `Ok(restored_file)` returned by `util::untrash(&path).await` to set `trash_restore`, and clear `trash_restore` on `Err`.
- [x] **WS-6.6 [MEDIUM][Bug/UI]** Fix `update_header_opacity()` & `controls.rs`:
  - Fix self-assignment `imp.headerbar.set_opacity(self.headerbar_opacity())` -> `self.controls_opacity()` (`image_window.rs:1051`), and force `headerbar.set_opacity(1.)` when `!self.is_showing_image()`.
  - Check `self.is_showing_image()` and `self.can_hide_controls()` inside `hide_controls()` (`controls.rs:133-199`) so controls/cursor never hide on error pages or while menus are open.
  - Set `can_target(opacity > 0.0)` on `controls_box_start`/`controls_box_end` when hidden.
  - Move template-child signal/controller/shortcut setup from `WidgetImpl::root()` into `ObjectImpl::constructed()` to prevent duplicate bindings if re-rooted, and clear animations in `dispose()`.
  - Surface errors from `open_with()`, `set_background()`, and `print()` via toast notifications; guard `pick_file()` against re-entrancy; unify `"Edit in External App"` label in `image_window.ui`.

---

## WS-7: ImageView, ImagePage, SlidingView, DragOverlay & ShyBin

**Owned files:** `src/widgets/image_view.rs`, `src/widgets/image_view.ui`, `src/widgets/image_page.rs`, `src/widgets/image_page.ui`, `src/widgets/sliding_view.rs`, `src/widgets/drag_overlay.rs`, `src/widgets/drag_overlay.ui`, `src/widgets/shy_bin.rs`

- [x] **WS-7.1 [CRITICAL][Crash/Panic]** Fix UTF-8 byte-index panic in `LpImageView` `zoom_value` `insert-text` handler (`src/widgets/image_view.rs:202-230`): convert character offset `*pos` via `char_indices().nth(*pos as usize)` before `String::insert_str`; also validate `is_finite() && value > 0.0` in `zoom_value_f64()` (`lines 921-937`).
- [x] **WS-7.2 [HIGH][Bug/Race]** Fix Edit-return reload & `delayed_current_file` in `LpImageView` (`src/widgets/image_view.rs:485-598, 722-770`):
  - Check `delayed_current_file` in `model_content_changed_cb` *before* `let Some(current_file) = self.current_file() else { return; };` so single-image folders aren't stranded on empty `status_page` after overwrite.
  - When `navigate_to_file` / `load_file` is called for the already-current file (e.g. after `save_overwrite` or `save_copy` overwrite), explicitly trigger `current_page.image().reload()` instead of silently returning early.
  - Guard overlapping async `load_file` directory loads with a monotonic `load_generation: Cell<u64>` so stale tasks don't clobber a newer model.
  - Fix multi-file mode (`from_files`) deletion: connect `LpImage::connect_is_deleted_notify` when `model.directory().is_none()` to remove deleted files from the model and scroll to neighbor.
  - Fix stale `current_page` when switching from multi-file mode to a single file already in `sliding_view`; prevent `copy()` from claiming success when `content_provider()` is `None`; prevent `drag_source` from starting drags on error/unloaded pages; fix `sliding_view().pages().swap_remove` unnecessary clone (`line 638`); replace deprecated `.dim-label` with `.dimmed` in `image_view.ui`; remove bogus `gtk::Orientable` declarations from `image_view.rs:440` and `image_page.rs:169`.
- [x] **WS-7.3 [HIGH][Bug/Perf/RefCell]** Fix `LpSlidingView` (`src/widgets/sliding_view.rs`):
  - Eliminate per-frame `new_page.unparent(); new_page.insert_after(...)` inside `size_allocate_stacked_cards()` (`lines 402-405`): override `WidgetImpl::snapshot()` (or draw `prev_page` before `new_page` during `StackedCards`) so zero widget unparenting/re-realization occurs during delete animations.
  - Pause `scroll_animation` in `step_to()` and pause `step_animation` in `scroll_to()`; reset `step_animation` before `play()`; remove duplicate `self.set_current_page(Some(page))` (`line 627`).
  - Release `RefCell` borrows on `pages` and `position_tracking` before calling `allocate`/`unparent`.
  - Fix `page_at()` (`line 673`) to `.round().max(0.) as usize`; bounds-check `move_to()` and call `queue_allocate()`; ensure `clear()` also unparents `remove_lazy`'d children; handle `position()` gracefully during `StackedCards` animation without jumping to `0.0`.
- [x] **WS-7.4 [HIGH][Bug/Leak/Panic]** Fix `LpImagePage` (`src/widgets/image_page.rs`):
  - Fix `show_popover_at(x, y)` (`lines 204-211`) by translating `(x, y)` from `imp.image` to `imp.image_stack_page` via `compute_point()`.
  - Connect `error_more_info.connect_clicked` **once** in `ObjectImpl::constructed()` (storing latest details in a `RefCell<String>`), eliminating duplicate stacked dialogs and `.root().unwrap()` panic (`lines 278-284`).
  - Switch `stack` back to `spinner_page` when reloading from an error state; make `show_error()` synchronous; avoid `.unwrap()` in `file()`.
- [x] **WS-7.5 [MEDIUM][Panic/DnD]** Fix `LpShyBin` (`src/widgets/shy_bin.rs:53-70`): handle missing child safely without `.unwrap()` and respect `child.should_layout()`. Fix `LpDragOverlay` (`src/widgets/drag_overlay.rs:49`): guard `OnceCell` property read safely.

---

## WS-8A: Drawing Canvas Core, Performance, Filters, Tools & Transforms (`src/widgets/draw.rs`)

**Owned files:** `src/widgets/draw.rs`

- [x] **WS-8A.1 [CRITICAL][Performance]** Cache a `gdk::MemoryTexture` on `LpDrawCanvas` with a `texture_dirty: Cell<bool>` flag (invalidated on every surface mutation) so `WidgetImpl::snapshot()` renders via GPU-accelerated `snapshot.append_texture()` for canvases `<= 8192×8192` (with safe Cairo fallback above that), drawing lightweight selection/floating/preview overlays on top — eliminating full-image CPU bilinear resampling on every pointer move, pan, zoom, and shape preview.
- [x] **WS-8A.2 [CRITICAL][Crash/Undo/Pixel]** Fix `cropped_png()` & `paste_png()`:
  - Fix `i32` overflow in `cropped_png()` (`line 1216`) with `usize::checked_mul` + `MAX_CANVAS_SIDE` check; propagate errors instead of encoding blank PNGs.
  - Fix `paste_png()` (`lines 1009-1065`): commit floating selection and call `push_undo()` **BEFORE** mutating `surface`; handle 3-channel RGB and 4-channel RGBA via `pixbuf.add_alpha(false, 0, 0, 0)` + Cairo `Operator::Over` compositing (preventing RGB byte-shift corruption and transparent hole-punching); validate bounds so out-of-bounds paste doesn't push no-op undo.
- [x] **WS-8A.3 [CRITICAL][Perf/Memory/Alpha]** Rewrite `flood_fill()` (`Bucket`) to a scanline span-fill algorithm (bounded memory, no 4x duplicate stack push), constrain to active selection rect, clamp RGBA channels to `[0.0, 1.0]` with `c <= alpha`, handle premultiplied alpha comparison properly, and return `bool` so no-op/out-of-bounds clicks don't push spurious undo or `mark_changed`.
- [x] **WS-8A.4 [CRITICAL][Alpha/Perf]** Fix `filter_pixels()` & `apply_filter_async()` (`lines 1096-1164, 1261-1360, 2314-2475`):
  - Unpremultiply BGRA -> straight RGB before `Invert`, `Brightness`, `Contrast`, `Saturation` (leaving `alpha == 0` untouched `[0,0,0,0]`) and re-premultiply clamping `c <= alpha`.
  - Fix `Sharpen` to operate only on RGB `0..3` (clamped `<= alpha`) and divide by actual neighbor `samples` count instead of hardcoded `9.`.
  - Replace naive `O(W * H * r^2)` `Blur` with a 2-pass separable sliding-window box blur (`O(W * H)`).
  - Add `surface_generation: Cell<u64>` check in `apply_filter_async()` and full row/height/stride validation in `write_region()`; commit floating selection before filtering; propagate `bool` from `filter_region()`.
- [x] **WS-8A.5 [HIGH][Undo/State]** Fix undo/redo & state integrity:
  - Fix `UndoSnapshot::capture` (`lines 204-214`) to use `.floor()` for `x0, y0` and `.ceil()` for `x1, y1` (eliminating 1px undo artifacts); scan before allocating for all-transparent regions.
  - Ensure at least 1 undo step is retained (`while undo.len() > 1 && ...`) so large images don't evict their own single undo step; support full canvas-resize undo snapshots (`UndoPixels::Full { width, height, data }`) for Crop & Rotate 90°.
  - Track `saved_undo_revision` so undoing all the way back to the saved state clears `changed` (`has_changes() == false`); emit `"changed"` even if `restore_into` fails and whenever `!segments.is_empty()` in `handle_drag_end`.
  - Fix `shape_dirty()` for `Arrow` (`margin = head + line_width / 2. + 2.`) so thick arrowheads undo cleanly.
  - Commit/clear `floating_selection`, `stroke`, `stroke_undo`, `preview` in `undo()`, `redo()`, `clear()`, `fill_selection()`, `delete_selection()`, `load()`.
  - Fix `load()` (`lines 639-685`): validate `source_stride >= row_bytes` with `checked_mul`, return `Err` if `surface.data()` fails, reset all interactive/zoom/pan state, and add `load_with_cancellable()`.
- [x] **WS-8A.6 [HIGH][Tools/Input/Text]** Fix drawing tools, gestures, text popover & missing features:
  - Fix `GestureClick` vs `GestureDrag` conflict (check `suppress_click.take()` at top of `handle_click`, avoid double dot-drawing, add `connect_cancel` on `drag` & `middle_drag`).
  - Fix `Highlight` (and semi-transparent strokes) double-darkening at segment joints by compositing via an offscreen stroke scratch surface during drag and committing once at `drag_end`.
  - Fix `Move` tool: snap lifted/dropped selection to integer pixels (no progressive bilinear blur), defer lift/`push_undo` until actual movement, clamp selection to canvas bounds after drop, and clear/sync selection on undo.
  - Clip freehand strokes & shapes to active `selection` during drag (`cr.clip()`).
  - Fix `Text` tool popover: store active popover weak ref on `LpDrawCanvas`, implement `ObjectImpl::dispose()` (unparent popover) and `WidgetImpl::size_allocate()` (re-present popover), implement `WidgetImpl::measure()`, attach key controller to popover, flush IME via `text_view.reset_im_context()` before reading text (fixing Vietnamese/CJK preedit loss), guard double-commit with a `Cell<bool>`, clamp wrap width to `(image_width - x).max(1.)`, use `pixel_extents()` dirty rect for undo, and expose `has_active_text_popover()`.
  - Match `draw_preview()` to `commit_shape()` (respect `fill_shape`, filled arrowhead, `color.alpha()`); avoid double-alpha stroke on filled translucent shapes via `push_group`/`pop_group_with_alpha`.
  - Add **Shift-constrain** (square/circle aspect lock, 45° line/arrow snapping).
  - Fix `Ctrl+Scroll` zoom: add `EventControllerMotion` to zoom anchored at cursor, use smooth `1.15_f64.powf(-dy)`, avoid redundant redraws/signals at clamp limits, clamp pan so image stays visible, separate `middle_drag` vs `Move` pan state, and scale selection border line-width/dash by `1.0 / scale`.
  - **Implement missing canvas transforms** (all undoable with `UndoPixels::Full`): `crop_to_selection(&self) -> bool`, `rotate_90(&self, clockwise: bool) -> bool`, `flip_horizontal(&self) -> bool`, `flip_vertical(&self) -> bool`, and `canvas_dimensions(&self) -> Option<(i32, i32)>`.

---

## WS-8B: Edit Window, Save/Export Pipeline, Metadata Preservation & UI Wiring

**Owned files:** `src/widgets/edit_window.rs`, `src/widgets/edit_window.ui`

- [x] **WS-8B.1 [CRITICAL][Data Corruption/Save]** Fix `save_draw()` (`src/widgets/edit_window.rs:951-1035`):
  - Derive target `mime_type` from `new_file` (falling back to original image's MIME type, supporting PNG, JPEG, WebP, etc. as supported by `glycin::Creator` — not always forcing original extension or PNG).
  - Convert Cairo `B8g8r8a8Premultiplied` pixels to straight `R8g8b8a8` (for alpha formats like PNG/WebP) or composite onto white `R8g8b8` (for opaque formats like JPEG/BMP), fixing `glycin-image-rs` unsupported memory format errors and black-transparent JPEG artifacts.
  - Pass `cancellable.clone()` to `creator.cancellable(...)` so Cancel aborts encoding.
  - Preserve original metadata where supported: propagate `pixel_density`, `color_icc_profile`, and `metadata_key_value` via `glycin::Creator` / `NewFrame` (and inject EXIF/XMP if supported, resetting EXIF Orientation to `Id` since pixels are already oriented).
  - Move `draw_canvas.mark_saved()` and `has_unsaved_changes = false` OUT of `save_draw()` so `save_overwrite()` only marks saved *after* the file move succeeds.
- [x] **WS-8B.2 [CRITICAL][Data Loss/Atomic Save]** Fix `save_overwrite()`, `save_copy()`, and `ensure_saved()` (`edit_window.rs:1039-1220, 1400-1439`):
  - Make `save_overwrite()` return `Err(())` (not silent `Ok(())`!) when `file.path().is_none()` or `!can_trash`, and in `ensure_saved()` route "Save" to `save_copy()` when `!can_trash` (e.g. GVFS/remote files or untrashable mounts) so edits are never silently discarded!
  - Use a hidden unique temp filename (`.loupe-save-<pid>-<rand>.tmp`) in the same directory so `FileMonitor` does not treat it as a new image and existing files are never clobbered; clean up temp file on any error/cancellation; warn/recover clearly if `move_future` fails after `trash_future`.
  - Fix `save_copy()` suggested filename bug (`line 1075`): substitute `{}` with `i` (`.replace("{}", &i.to_string())`), add `FileFilter`s for supported formats, don't log `gtk::DialogError::Dismissed` as `tracing::error!`, and use `make_backup: false`.
  - Add an `is_saving: Cell<bool>` guard preventing concurrent saves or `cancel()` racing mid-save; cancel `saving_info` 500ms delay timer when `set_saving_status(None)` runs.
  - Fix `can_trash` async race (`lines 208-216`): call `update_save_state(false)` instead of unconditionally enabling `edit.save-overwrite` when there are no edits.
  - Cancel load `gio::Cancellable` on exit/dispose; remove dead `operations` / `glycin::Editor` dead code branch.
- [x] **WS-8B.3 [HIGH][Shortcuts/Focus]** Fix keyboard shortcuts & focus stealing in `edit_window.rs` & `edit_window.ui`:
  - Fix `focus_is_text_input()` to also return `true` when focus is inside a `GtkPopover` or when `draw_canvas.has_active_text_popover()` is true or `window.visible_dialog().is_some()`.
  - Fix `Escape` conflict: unify `Escape` handling so it (1) lets Text popover / other popovers / `AdwAlertDialog` handle Escape first, (2) clears active selection if one exists, (3) only triggers `edit.cancel` otherwise — with a re-entrancy guard preventing stacked `"Save Changes?"` dialogs!
  - Guard all shortcuts (`Ctrl+Z`, `Ctrl+Y`, `Ctrl+X`, `Ctrl+C`, `Ctrl+V`, `Ctrl+A`, `Delete`, tools) against `filter_busy.get()` and `is_saving.get()`, and return `Propagation::Stop` for `Delete` in Edit mode so it never leaks to `LpImageWindow`'s `win.trash`.
- [x] **WS-8B.4 [HIGH][Missing Features/UI]** Complete Edit Window UI & wire new canvas transforms (`edit_window.ui` & `edit_window.rs`):
  - Wire **Crop to Selection** (sensitive when `has_selection()`), **Rotate 90° CW**, **Rotate 90° CCW**, **Flip Horizontal**, and **Flip Vertical** buttons in `edit_window.ui` + keyboard shortcuts.
  - Fix `tool_move` icon name (`transform-move-symbolic` -> `loupe-tool-move-symbolic`).
  - Fix `draw_fill` broken icon+label conflict (`edit_window.ui:435-436`), remove duplicate `<GtkSeparator>` (`lines 166-179`), add `translatable="yes"` to `"Preparing to Save Image"` (`line 323`).
  - Update `draw_filters` popover label dynamically (`"Apply to Selection"` vs `"Apply to Entire Image"`) and call `update_save_state(true)` while filter is running.
  - Render checkerboard behind translucent recent color swatches and include alpha in tooltips; update `draw_width` sensitivity for tools that use line width.

---

## WS-9: Print Subsystem (`LpPrint` & `LpPrintPreview`)

**Owned files:** `src/widgets/print.rs`, `src/widgets/print.ui`, `src/widgets/print_preview.rs`

- [x] **WS-9.1 [CRITICAL][Bug]** Fix `cairo::PdfSurface` page dimensions (`src/widgets/print.rs:956-970`): create `PdfSurface` using `paper_width(gtk::Unit::Points)` and `paper_height(gtk::Unit::Points)`, apply `cairo_context.scale(72.0 / dpi, 72.0 / dpi)` before painting `image_surface`, and drop `cairo_context` before calling `cairo_surface.finish_output_stream()`.
- [x] **WS-9.2 [CRITICAL][Bug]** Fix raster print scaling (`src/widgets/print.rs:920-934`): pass `self.user_scale_original()` (using raw pixel `image_size()`) to `image.print_data(...)` instead of `self.user_width() / orig_width` (which used DPI-adjusted `original_size()`).
- [x] **WS-9.3 [HIGH][Bug]** Fix physical unit conversion in `LpPrint::original_size()` (`src/widgets/print.rs:526-536`): call `.dpi()` on `pixel_density` (`x.dpi().physical_size(...)`) so PNG meters / EXIF centimeters convert to inches before multiplying by printer DPI, and guard `x_pixels > 0 && y_pixels > 0`.
- [x] **WS-9.4 [HIGH][Memory Leak]** Break the `LpPrint <-> LpPrintPreview` GObject reference cycle (`src/widgets/print_preview.rs:103-105, 126-128, 160-168`): hold `glib::WeakRef<LpPrint>` (or clear `self.print.replace(None)` in `dispose()`), capture `#[weak] page` in `connect_image_notify` (disconnecting handler on `dispose`/`set_print`).
- [x] **WS-9.5 [HIGH][Crash/Panic]** Eliminate all `.unwrap()` panics and divide-by-zero traps in `print.rs` & `print_preview.rs`:
  - Replace `.unwrap()` in `draw_page()` (`lines 927, 933, 953`) and `file()` (`line 549`) with `.context(...)` / `anyhow::bail!`; validate raster surface dimensions `(1..=32767)`.
  - Guard `LpPrintPreviewPage::dispose()` (`line 54`: `if let Some(child) = self.obj().first_child()`) and `parent()` (`line 81`).
  - Guard `dpi() >= 1.0`, `orig_width`/`orig_height >= 1.0`, `for_width > 0 && for_height > 0 && paper_height > 0.0` across `print.rs` and `print_preview.rs`.
- [x] **WS-9.6 [MEDIUM][Bug/UX]** Fix Print dialog UI & error handling:
  - Fix copy-paste bug in `set_ranges()` (`print.rs:751`: `self.height_unit_factor()` instead of `self.width_unit_factor()`, clamping `upper >= lower`).
  - Call `obj.update_height()` in `constructed()` (`print.rs:389`) so initial Height spinrow displays actual height instead of `0.01`.
  - Map `ReversePortrait` -> `"portrait"` and `ReverseLandscape` -> `"landscape"` (`print.rs:397-402`).
  - Only set default `PRINT_SETTINGS_OUTPUT_URI` when `print_setup.is_none()` and `file.path().is_some()`; surface real print errors via toast (ignoring `gtk::DialogError::Dismissed`); remove duplicate `disable_ui_updates()` (`line 822`).
  - Remove `self.page.queue_resize()` from `LpPrintPreview::size_allocate()` (`print_preview.rs:155`) and round `width`/`height` in `LpPrintPreviewPage::size_allocate()`.

---

## WS-10: Integration, Unit Tests, Full Build & Final Verification

- [x] **WS-10.1** Run `cargo check --tests` and `cargo test` — resolve any cross-workstream integration mismatches or warnings.
- [x] **WS-10.2** Run `cargo clippy --all-targets` and verify zero new warnings / panics.
- [x] **WS-10.3** Add unit tests covering critical fixed logic (e.g. `draw.rs` undo/paste/flood_fill/filters/crop/rotate/flip/overflow, `gettext` escapes, `tiling` edge rounding & `is_empty`, `metadata` `merge`/timezone/EXIF/CICP).
- [x] **WS-10.4** Run full Meson build & test suite (`meson compile -C build`, `meson test -C build`, GSchema validation, `xgettext` / `POTFILES.in` validation, GTK4 CSS validation).
- [x] **WS-10.5** Mark all completed items `[x]` in `TODO.md` and produce final impact & verification report.

---

## WS-11: Edit Mode Crash & Tool Hardening

- [x] **WS-11.1 [CRITICAL][Crash]** Fix Text tool crash on Apply / Cancel / `Ctrl+Enter` / `Esc` / click-outside (`src/widgets/draw.rs`): defer `p.unparent()` in `popover.connect_closed` via `glib::idle_add_local_once` instead of synchronously unparenting inside active button/gesture/popup signal unwind; synchronously unparent remaining children in `ObjectImpl::dispose()`.
- [x] **WS-11.2 [CRITICAL][Panic]** Fix `RefCell` `BorrowMutError` / `BorrowError` traps from `if let` scrutinee temporary lifetimes in `close_active_popover()`, `WidgetImpl::size_allocate()`, `finalize_floating_selection()`, `cancel_primary_drag()`, `handle_drag_end()` (floating selection & preview).
- [x] **WS-11.3 [HIGH][Cairo]** Call `surface.mark_dirty()` after every direct pixel mutation via `surface.data()` across `UndoPixels`, `restore_snapshot`, `abort_active_drawing`, `load_with_cancellable`, `write_region`, `bucket_fill`, `crop_surface`, `rotate_surface_90`, `flip_surface_horizontal`, `flip_surface_vertical`.
- [x] **WS-11.4 [HIGH][Focus/Selection]** Make `LpDrawCanvas` focusable (`set_focusable(true)`) and `grab_focus()` on click/drag so `draw_width` SpinButton no longer traps shortcuts; preserve active selection across tool switches (`set_tool`); fix freehand/text selection clipping and outside-image drag clamping.
- [x] **WS-11.5 [HIGH][Tools/Undo]** Fix `draw_overlay_segment()` (`Operator::Over`) and single-snapshot `stroke_overlay_bounds` for Highlighter/translucent strokes; call `size_spin.update()` and fix `Escape` dropdown handling in Text popover; close active text popover before canvas transforms/undo/filters; add `UndoHistory::discard_last()` for cancelled `Move`/`Bucket`/`Paste`; push failed `undo`/`redo` entries back; rotate selection in `rotate_90()`; guard `dx`/`dy` `is_finite()` in scroll pan.
- [x] **WS-11.6 [HIGH][EditWindow]** Fix `draw_filters`/`save` popover `Escape`/`Ctrl+S` handling, `draw_fill` sensitivity & sync, `save_overwrite`/`save_copy` `navigate_on_success` unparenting in `ensure_saved()`/`cancel()`, non-creatable format overwrite protection (`SVG`/`GIF`), `save_cancellable` timing, `ensure_draw_loaded` race, and `syncing_tool` double-update.
- [x] **WS-11.7 [Verification]** Add and pass live GTK4 widget test `live_draw_canvas_text_apply_and_all_tools_no_crash` under `xvfb-run` + `G_DEBUG=fatal-criticals`, `meson test -C build`, and `./install.sh` redeploy.

---

## WS-12: Comprehensive UI/UX Modernization

- [x] **WS-12.1 [CSS Design System]** Modernize `data/resources/style.css` & `data/resources/edit.css` with adaptive light/dark/high-contrast CSS tokens, floating glass HUD capsules (`.osd-box`, `.canvas-hud`), modern inspector cards (`.inspector-card`, `.inspector-hero-card`, `.stat-pill`, `.camera-pill-bar`), 2-column tool dock buttons (`.tool-grid`), circular swatches (`.palette-swatch`, `.recent-color-btn`), welcome badges (`.kbd-chip`, `.format-badge`), and print stage styling — 0 GTK4 CSS parser errors.
- [x] **WS-12.2 [Studio Canvas]** Upgrade `LpDrawCanvas::snapshot()` (`src/widgets/draw.rs`) with adaptive light/dark studio matte backdrop, soft drop shadow + 1px frame border around the image, checkerboard clipped strictly inside the image rect, `selection_dimensions()`, and `.text-tool-popover` polish.
- [x] **WS-12.3 [Studio Edit Window]** Redesign `src/widgets/edit_window.ui` & `edit_window.rs` with `AdwHeaderBar` (`Cancel`, linked `Undo`/`Redo`, `AdwWindowTitle` filename + live dimensions/modified subtitle, Inspector toggle, `Save` pill), `AdwOverlaySplitView` contextual right inspector (Active Tool header + shortcut badge, 12-color Quick Palette + Hex readout + Recent swatches, live Opacity slider, Size slider + preset pills, Fill Shape toggle, Transform 4-tile bar + Crop to Selection + Clipboard strip, 2-column inline Filter chips), 2-column left tool dock, and floating bottom-center Canvas HUD.
- [x] **WS-12.4 [Modern Viewer & HUD]** Upgrade `src/widgets/image_window.ui`, `image_window.rs`, `image_view.ui`, `image_view.rs`, `image_page.ui`, & `drag_overlay.ui` with `AdwWindowTitle` live metadata subtitle, quick `Open` header button, modern Welcome screen with shortcut keycaps & format pills, floating bottom-left navigation/counter/rotate glass capsule, floating bottom-right zoom pill (`Fit` / `%`), and Edit actions in the image context menu.
- [x] **WS-12.5 [Properties, Print & Preferences]** Upgrade `LpPropertiesView` (`properties_view.ui` & `.rs`) with full-height sidebar scrolling, visual Hero Card (filename, stat pills, EXIF camera bar), and titled sections; widen `LpPrint` sidebar (`320px`) with `pill` Print button; polish `PreferencesDialog` (`application.rs`) with Viewer & Shortcuts section.
- [x] **WS-12.6 [Verification & Redeploy]** Verify 0 GTK4 CSS/XML/markup warnings, 24/24 Cargo tests + live GTK4 widget tests under `xvfb-run` + `G_DEBUG=fatal-criticals`, `meson test -C build` (4/4), `loupe-pot` (`xgettext`), and `./install.sh` release redeploy.

---

## WS-13: Photoshop 1-Column Tool Rail, Single-Row Bottom Bar & Live WYSIWYG Text Tool

- [x] **WS-13.1 [Photoshop 1-Col Tool Rail]** Replace the 2-column tool grid with a slim `48px` 1-column Photoshop-style left tool rail (`edit_window.ui` & `edit.css`), grouping all 14 tools cleanly without text headings.
- [x] **WS-13.2 [Single-Row Bottom Studio Bar]** Remove the right `AdwOverlaySplitView` sidebar completely to give the canvas 100% horizontal space; place Color/Hex/Palette popover, Opacity slider, Stroke Width slider+spin, Fill toggle, Transform buttons, wide 340px non-truncating Filters popover, Clipboard/Clear, Canvas Info, and Zoom controls on a single collapsible bottom row (`bottom_bar_revealer`).
- [x] **WS-13.3 [Live On-Canvas WYSIWYG Text Tool]** Replace the blind text popover with a live on-canvas `ActiveText` renderer (`draw.rs` & `edit_window.rs`): clicking the image shows live text directly on the photo with a draggable dashed bounding box & 4 corner handles, updates live on typing/font/size/bold/italic/wrap/color/opacity changes, supports direct drag-to-reposition and click-to-move, and hosts a floating top-center Text Bar (`Apply` / `Cancel` / `Ctrl+Enter` / `Esc`).
- [x] **WS-13.4 [Verification & Redeploy]** Verify 0 GTK4 CSS/XML errors, 24/24 Cargo tests + live GTK4 WYSIWYG text & tool tests under `xvfb-run` + `G_DEBUG=fatal-warnings`, `meson test -C build` (4/4), `loupe-pot`, and `./install.sh` release redeploy.

---

## WS-14: Comprehensive Performance, Memory, CPU & Stability Optimization

- [x] **WS-14.1 [CRITICAL][Crash/Shutdown]** Fix 100%-reproducible `SIGABRT` on window close (`GLib-GObject:ERROR:g_signal_group__target_weak_notify` in `coredumpctl`) and eliminate 3 startup `ERROR Couldn't find LpWindow` logs (`src/widgets/image_window.rs`, `src/widgets/window.rs`): replace `SignalGroup` targeting ancestor `LpWindow` with explicit `WeakRef<LpWindow>` + `SignalHandlerId` cleanup in `unroot()`/`dispose()`, move initial `on_current_page_changed()` to `root()`, and track `SHOW_WINDOW_AFTER` `SourceId` in `LpWindow::dispose()`.
- [x] **WS-14.2 [CRITICAL][Decoder/Tiling]** Optimize `src/decoder.rs`, `src/decoder/tiling.rs`, `src/decoder/formats/{glycin_proxy,svg}.rs`:
  - Structural sharing (`Arc<TiledImage>` + `Arc<TileLayer>`) + `Arc::make_mut` + lock-free fast-path in `get_layer_tiling_or_default()` (eliminating `ArcSwap::rcu` full `FrameBuffer` deep-clones).
  - Zero-allocation reverse tile iteration, viewport culling (`visible_area_100`), skip `push_clip` when `bleed == 0`, `needs_cleanup()` guard, `truncate_to_first_frame()`, and single-intersection + bounded `cleanup()`.
  - Lazy offscreen animation buffering (`still` early-exit dropping `glycin::Image` immediately; wait for `fill_frame_buffer` before frames `1..max_frames`), zero-copy `glib::Bytes::from_bytes` sub-slices in `frame_to_tiles()`, and `cancellable` loop checks.
  - Abort obsolete `specific_frame` awaits via `select` + `request_gen` in `svg.rs` (without cancelling `image.cancellable()`), `cancellable` idle wait, and break on error.
- [x] **WS-14.3 [HIGH][FileModel]** Optimize `src/file_model.rs`: fix unbounded `uri_generations` leak with ABA-safe `in_flight_generations` + RAII `InFlightGenGuard`; share `Rc<[FilenameCollationKey]>` parent collation keys (`Rc::ptr_eq` fast path) and single-pass `Vec` sort + `IndexMap::with_capacity` in `load_directory()`; cache `dir_parent_sort` for `insert()`; add cancellable `load_directory` + `LpFileModel::cancel()` + weak async monitor callbacks.
- [x] **WS-14.4 [CRITICAL][Edit Mode]** Optimize `src/widgets/draw.rs` & `src/widgets/edit_window.rs`:
  - Sparse `256×256` `StrokeTileOverlay` for `Pencil`/`Brush`/`Highlight` + viewport-clipped Cairo fallback during `Eraser` drag (eliminating 8–16 GB/s full-texture GPU re-uploads & 132.7 MB `stroke_overlay`).
  - Strip-wise integer `Blur` (eliminating 17.2 GB 32K OOM trap), 3-row rolling `Sharpen`, `alpha == 255` point-filter fast paths, tight `filter_margin`, and opaque `pixel_matches` + tight-bbox `bucket_fill` undo.
  - Zero-byte `FlipH`/`FlipV`/`Rotate90` undo, 2-rect `MovePair` undo, `LpDrawCanvas::dispose()` buffer cleanup, GPU `push_repeat` checkerboard, cached `PangoLayout`, tight overlay `append_cairo` bounds, cache-blocked 32×32 `rotate_surface_90`, and `[u8; 4]` `flip_surface_horizontal`.
  - Zero-roundtrip `MemoryTexture` clipboard (`cropped_texture`/`paste_texture`), in-place `convert_cairo_bgra_pixels` with `UNPREMUL_LUT`, slider deduplication, and `cancel()`/`filter_busy` safety.
- [x] **WS-14.5 [CRITICAL][Image/Print]** Optimize `src/widgets/image.rs`, `src/widgets/image/*.rs`, `src/widgets/print.rs`:
  - Disconnect `adw::StyleManager::default()` `dark_notify_handler` in `dispose()`; pause animations on `unmap` and `GdkToplevelState::MINIMIZED | SUSPENDED`; resume & prefill on `map`.
  - CPU `MemoryTexture` sampling in `gio::spawn_blocking` for `background_color_guess()` + skip unmapped/opaque images (eliminating main-thread GPU upload/readback stalls).
  - Gate `request_tiles()` on `decoder.needs_tiles()` (SVG only), cache `self.scaling`, run `reload_file_info()` + `setup_file_monitor()` concurrently with `Decoder::new()`, guard `in_internal_adj_update`, and add `reset_zoom_best_fit()`.
  - Drop `texture` immediately after `download_bytes()` in `LpPrint::draw_page()`, cap print scale to 600 DPI / 8192 px / 64 MP, and defer `preview_image.load()` until `setup_future` succeeds.
- [x] **WS-14.6 [HIGH][Window/Views/App]** Optimize `src/widgets/{image_window,image_window/controls,image_view,image_page,sliding_view,properties_view}.rs`, `src/application.rs`, `src/util.rs`:
  - `O(1)` `on_motion` timestamp throttling (eliminating 500–1000/s `GSource` churn) + `cursor_hidden` state-transition guard + `O(1)` `DesktopAppInfo::new` in `open_in_editor()`.
  - `LpImageView`: `BUFFER = 1` (-40% RAM/subprocesses), `dispose()` cleanup, `model.cancel()` on switch, idle-coalesced `model_content_changed_cb`, `O(1)` `current_file()`, capped `recent_manager.add_item`, non-animated offscreen `reset_zoom_best_fit()`.
  - `LpSlidingView`: `has_pending_unparents`, reusable `pages_scratch`, `O(1)` `min_snap`/`max_snap`, `dispose()` cleanup; `LpImagePage` cancellable `spinner_timeout`; `LpPropertiesView` `is_mapped()` gating + idle coalescing + parent-folder cache + `dispose()`; `once_lock` `locale_uses_inch()`; async `gio::spawn_blocking` `AppInfo::all()` in `show_preferences()`.
- [x] **WS-14.7 [Verification & Redeploy]** Verify 36/36 Cargo unit tests + 2/2 doc-tests under `xvfb-run` + `G_DEBUG=fatal-warnings`, `cargo clippy --all-targets -- -D warnings` (0 warnings), `meson test -C build` (4/4), `loupe-pot`, GTK4 CSS & XML validation, live `dbus-run-session` close-window exit 0 (0 `SIGABRT`, 0 startup `LpWindow` errors), and `./install.sh` release redeploy.
