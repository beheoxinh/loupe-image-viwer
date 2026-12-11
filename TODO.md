# Báo Cáo Rà Soát Toàn Diện, Đánh Giá Nghiệp Vụ & Kế Hoạch Nâng Cấp GNOME Loupe

> **Mục tiêu**: Tối ưu hóa toàn diện hiệu năng xử lý ảnh/UI, khắc phục triệt để các lỗi logic/race condition/UI còn tồn đọng trong toàn bộ dự án, nâng cấp trải nghiệm người dùng (UX) cho trình xem ảnh (Viewer), và biến **Edit Studio** thành một trình chỉnh sửa ảnh hoàn chỉnh với hệ thống Layer, Công cụ Layout (Canvas/Frame, Resize, Crop & Straighten, Photo Collage), Công cụ Vẽ & Retouch chuyên sâu, Bảng Điều Chỉnh Màu Trực Tiếp (Live Adjustments + LUT/Presets + Histogram), Compare Curtain, và Xuất ảnh chất lượng cao — **không thêm crate dependency mới ngoài `Cargo.toml` hiện có**.

---

## Phần I: Phân Tích Chi Tiết Hiệu Năng & Luồng Logic Toàn Dự Án

### 1. Core, Tiện Ích, Metadata & Hệ Thống Ghi File (`src/util/`, `src/editing.rs`, `src/metadata.rs`, `src/application.rs`, GSchema)
- **Race condition & nút Edit không kích hoạt (`src/widgets/image_window.rs`)**:
  - `current_image_signals` chỉ lắng nghe `notify::is-loaded` và `notify::error`, **không** lắng nghe `notify::editable`, `notify::has-animation`, `notify::animation-paused`.
  - Do `LpImage::check_editable()` chạy bất đồng bộ song song với quá trình decode/redraw, nếu `editable` đổi sau khi `is-loaded` phát tín hiệu thì nút **Edit** và phím tắt `Ctrl+E` vẫn bị vô hiệu hóa cho đến khi chuyển trang hoặc reload.
  - Ngoài ra `LpImage::has_animation` trong `src/widgets/image/loading.rs` hiện là `Cell<bool>` thuần không phải GObject `#[property(get)]`, nên UI không thể tự động phản ứng khi ảnh động được nạp xong.
- **Vòng lặp lỗi khi lưu xoay/lật ảnh (`src/editing.rs`)**:
  - `Queue::apply()` trong `src/editing.rs` đang đẩy ngược lại các operation thất bại (`Err`) vào `self.operations`, dẫn đến retry vô tận trên định dạng chỉ đọc hoặc không hỗ trợ ghi metadata EXIF và nuốt lỗi mà không có toast thông báo cho người dùng.
  - Cần phân biệt rõ lỗi transient và lỗi terminal, không push-back lỗi định dạng/quyền ghi, giải phóng lock sạch sẽ và phát tín hiệu/hiển thị error toast trong `LpImageWindow`.
- **Hiệu năng chuỗi & i18n (`src/util/gettext.rs`, `src/util/root.rs`)**:
  - `freplace()` và `apply_unicode_escapes()` cấp phát `String` và quét lại nhiều lần ngay cả khi không có `{}` hoặc `\u`. Cần thêm fast-path zero-alloc / single-pass parsing khi chuỗi không chứa placeholder/escape.
- **Khởi tạo SVG / Pixbuf & Metadata (`src/metadata.rs`, `src/widgets/properties_view.rs`)**:
  - `properties_view.rs:458` gọi `metadata.gps_location_place()` đồng bộ trên **main thread** — hàm này khởi tạo và tra cứu `libgweather::Location::world()`, gây khựng UI khi mở ảnh có GPS lần đầu. Cần đẩy việc tra cứu GPS place sang `gio::spawn_blocking` (có kiểm tra thế hệ file hiện tại để tránh gán nhầm ảnh cũ).
  - `properties_view.ui:215` bị double-escaped thành `Details &amp;amp; EXIF` khiến UI hiển thị nguyên chữ `&amp;`.
  - `properties_view.rs:784` khai báo nhầm `@implements ... gtk::Orientable` trên `AdwBin` (gây cảnh báo GTK critical khi chạy dưới `G_DEBUG=fatal-warnings`).

### 2. Decoder & Tiling Engine (`src/decoder.rs`, `src/decoder/formats/glycin_proxy.rs`, `src/decoder/tiling.rs`)
- **Sao chép thừa & cấp phát bộ nhớ khi cắt tile raster (`src/decoder/formats/glycin_proxy.rs`)**:
  - Hiện tính `slice_len = tile_h * src_stride` cho cả tile ở rìa phải/dưới khiến vùng nhớ cuối buffer bị đọc quá mức cần thiết hoặc ép fallback copy. Chiều dài slice tối thiểu chính xác chỉ là `(tile_h - 1) * src_stride + tile_w * bpp`.
  - Với ảnh raster khổng lồ (`> 4096 px`), việc cắt tile & tạo `Bytes` đang chạy trên main thread; nên tối ưu cắt tile song song trên worker pool (`gio::spawn_blocking`) trả về dữ liệu `glib::Bytes` để tạo `MemoryTexture` nhanh trên main thread mà không vi phạm `!Send`.
- **Render dư thừa SVG nhiều tầng (`src/decoder/tiling.rs`)**:
  - Trong `FrameBuffer::add_to_snapshot()`, khi tầng `zoom_level` chính xác đã phủ kín toàn bộ viewport hiện tại (`exact_layer_covers`), vòng lặp vẫn tiếp tục vẽ các tầng zoom thấp hơn bên dưới, gây overdraw GPU không cần thiết. Cần cắt ngắn vòng lặp khi tầng khớp độ phân giải đã che kín vùng nhìn thấy.

### 3. Hiển Thị Ảnh, Trích Xuất Màu Nền, Zoom & In Ấn (`src/widgets/image/`, `src/widgets/print.rs`)
- **Chuyển đổi màu & hàm mũ chậm trong `background_color.rs`**:
  - `TextureDownloader` ép convert mọi tile sang RGBA trước khi đọc pixel, đồng thời lặp `powf(2.4)` trên từng pixel cho sRGB -> Linear.
  - Giải pháp tối ưu: giữ nguyên format 8-bit native (`R8g8b8a8`, `R8g8b8a8Premultiplied`, `B8g8r8a8`, `B8g8r8a8Premultiplied`) khi tải xuống và tra bảng **`SRGB_LINEAR_LUT: [f32; 256]`** tiền tính toán sẵn.
- **Trì hoãn khung hình & rung giật khi zoom/animate (`src/widgets/image/zoom.rs`, `src/widgets/image/loading.rs`)**:
  - Khi dừng zoom animation hoặc fit-to-window, việc tính toán snapping/bouncing và đồng bộ kích thước cần mượt mà, không gây request decode dư thừa ở các mức zoom trung gian.
- **Block UI khi xuất PDF in (`src/widgets/print.rs`)**:
  - Tạo `cairo::PdfSurface` và nén luồng in hiện chạy đồng bộ trên GTK main thread khiến cửa sổ đơ với ảnh độ phân giải cao. Cần chuyển phần vẽ Cairo vào `gio::spawn_blocking` và chỉ điều phối PrintOperation callback trên main thread.

### 4. Mô Hình Danh Sách File & Điều Hướng (`src/file_model.rs`, `src/widgets/image_window*`, `src/widgets/image_view*`, `src/widgets/window.rs`)
- **Thiếu sắp xếp (Sort) & lọc danh sách ảnh (`src/file_model.rs`)**:
  - `LpFileModel` hiện phụ thuộc thứ tự liệt kê thư mục tự nhiên (thường sắp theo tên hoặc inode). Chưa cho phép người dùng sắp xếp theo Tên, Ngày sửa đổi, Kích thước file, hoặc đảo chiều (Tăng/Giảm), và chưa lưu trạng thái vào GSettings.
- **Cửa sổ & Hành động tiện ích (`src/widgets/image_window*`, `src/widgets/image_view*`)**:
  - Thiếu chế độ đọc màu trực tiếp (Color Picker / Eyedropper) hoặc xem nhanh histogram/thông tin, thanh công cụ play/pause GIF/APNG/WebP động chưa phản ứng tức thì theo property `has-animation` / `animation-paused`, và thiếu nút/phím tắt sao chép đường dẫn file, mở thư mục chứa file mượt mà, hay tuỳ chọn sắp xếp ngay trong menu chính.

### 5. Trình Chỉnh Sửa Ảnh (`src/widgets/draw.rs` — 6.389 dòng & `src/widgets/edit_window.rs` — 2.679 dòng)
- **Điểm nghẽn hiệu năng #1 — `LpDrawCanvas` tái tạo toàn bộ texture 48MB+ trên từng điểm vẽ**:
  - Mỗi lần `commit()`, chấm bút, kéo shape, undo hay áp filter, `LpDrawCanvas` đọc toàn bộ `ImageSurface` (ví dụ 4000×3000 = 48MB), tạo `glib::Bytes::from(&*data)` và upload lại nguyên một `gdk::MemoryTexture` khổng lồ lên GPU.
  - Nếu ảnh có cạnh > `8192px`, code rơi xuống fallback vẽ Cairo CPU trên toàn bộ widget trong `snapshot()`, khiến FPS tụt nghiêm trọng.
  - **Giải pháp**:
    1. Xây dựng **`TiledDisplayCache` (`512×512` tile)** với dirty-region tracking: khi vẽ nét cọ tại `(x, y, r)`, chỉ những tile giao với bounding box mới bị đánh dấu bẩn và re-upload, kết hợp viewport culling để hỗ trợ render GPU tới `32,767×32,767`.
    2. **Tile-based Undo (`256×256`)** cho các công cụ vẽ cục bộ (Brush, Eraser, Redact, Clone/Heal) thay vì nhân bản nguyên surface ARGB32 mỗi nét vẽ.
    3. **Quadratic Midpoint Bézier Smoothing**: Nội suy mượt đường cọ ở tốc độ chuột cao thay vì đoạn thẳng gãy khúc.
    4. **Live Proxy Preview (`<= 1280px`)**: Áp 13 thanh trượt chỉnh màu ở tốc độ 60 FPS trên ảnh proxy nhỏ trong lúc kéo, chỉ render full-resolution khi nhả chuột hoặc Commit/Save.
- **Điểm nghẽn hiệu năng #2 — Bộ lọc CPU đơn luồng & Blur chậm**:
  - Các filter cũ chạy đơn luồng `f64`, match enum bên trong vòng lặp từng pixel.
  - **Giải pháp**: Đưa `match` ra ngoài vòng lặp, dùng 256-entry LUT cho tone/gamma/exposure, song song hóa theo dải dòng bằng `std::thread::scope` khi `pixel_count >= 262_144`, và thay Gaussian blur chậm bằng **3-pass separable box blur** (`O(1)` theo bán kính).
- **Lỗi & thiếu sót khi Save (`src/widgets/edit_window.rs`)**:
  - `save_draw()` chưa giữ lại `icc_profile_bytes()` của ảnh gốc, hoán đổi pixel density/DPI sai khi ảnh đã xoay 90°/270°, và thiếu cấu hình chất lượng nén (JPEG/WebP quality, PNG compression level) trong hộp thoại Export / Save As.
- **Cấu trúc mã nguồn đơn khối (`draw.rs` 6.389 dòng)**:
  - Khó bảo trì và dễ xung đột. Cần module hóa thành `src/widgets/draw.rs` + `src/widgets/draw/{layers,history,render,tools,filters,layout,text,tests}.rs`, đồng thời chia UI panel mới của `edit_window.rs` vào `src/widgets/edit_window/panels.rs`.

---

## Phần II: Đánh Giá Nghiệp Vụ & Đề Xuất Tính Năng (Viewer + Deep Edit Studio)

### A. Đánh Giá Nghiệp Vụ Trình Xem Ảnh (Viewer UX)
1. **Quản lý danh sách & sắp xếp**: Người dùng hay mở 1 ảnh trong thư mục hàng trăm ảnh nhưng không sắp xếp được theo *Mới nhất trước* hoặc *Kích thước*. Cần thêm `SortOrder` (`Name`, `Modified`, `Size`, `Type`) + `Descending` lưu trong GSchema (`sort-order`, `sort-descending`) và trình bày trực quan trong menu `LpImageWindow`.
2. **Điều khiển ảnh động (GIF / WebP / APNG / SVG động)**: `LpImage` cần expose `#[property(get)] has_animation` & `animation_paused` chuẩn GObject để nút Pause/Play & trạng thái tự động đồng bộ tức thì.
3. **Thông tin & Thao tác nhanh**: Hỗ trợ hiển thị thanh Properties mượt (GPS không block main thread, sửa chữ `Details & EXIF`), thông báo toast rõ ràng khi Edit/Rotate/Delete thành công hoặc thất bại.
4. **Cài đặt chất lượng mặc định khi lưu**: Bổ sung GSchema `export-jpeg-quality` (mặc định 92), `export-png-compression` (mặc định 6), `edit-grid-enabled`.

### B. Đánh Giá Chuyên Sâu Edit Studio (Thiết Kế Hoàn Chỉnh & Đa Dạng Công Cụ)
1. **Hệ thống Đa Tầng (Multi-Layer Engine)**:
   - Hỗ trợ tối đa 16+ layer độc lập: `PixelLayer` (ảnh nền, vùng dán, mảng ảnh ghép) & nền tảng render đồng nhất với `BlendMode` (`Normal`, `Multiply`, `Screen`, `Overlay`, `Darken`, `Lighten`), `opacity` (`0.0..=1.0`), `visible`, `locked`, `offset (x, y)`.
   - **Zero-overhead fast path**: Khi chỉ có 1 layer hiển thị (`opacity == 1.0`, `Normal`, `offset == (0,0)`), bỏ qua bước cấp phát scratch compositor và đọc thẳng bề mặt layer gốc.
   - Các thao tác: Thêm layer trống, Nhân bản layer, Dán từ clipboard thành layer mới, Lên/Xuống thứ tự, Gộp xuống (`Merge Down`), Gộp tất cả (`Flatten`), Đổi tên, Ẩn/Hiện, Khóa, Xóa.
2. **Bộ Công Cụ Layout Toàn Diện (Layout Studio)**:
   - **Crop & Straighten Tương Tác**: Khung cắt trực quan có 8 điểm nắm + kéo vùng cắt, khóa tỷ lệ (`Free`, `Original`, `1:1`, `4:3`, `16:9`, `4:5`, `3:2`, `A4`), lưới chia 3 (`Rule of Thirds`) / Golden Ratio, và thanh **Straighten `-45°..+45°`** tự động tính hình chữ nhật nội tiếp lớn nhất (inscribed auto-fit) để không bị viền đen thừa khi xoay nghiêng.
   - **Canvas Frame / Pad / Social Card Layout**: Thêm viền/khung theo 9 neo (`Anchor9`), padding đều hoặc tuỳ chỉnh, bo góc (`corner_radius`), đổ bóng (`shadow_radius`, `shadow_opacity`), chọn nền (`Transparent`, `SolidColor`, `White`, `Black`, hoặc **`BlurredPhoto` — nền ảnh gốc làm mờ tự động rất được ưa chuộng**), và khớp khung tỷ lệ mạng xã hội (`1:1`, `4:5`, `16:9`, `4:3`).
   - **Image Resize (Đổi kích thước ảnh)**: Thay đổi Width/Height theo px hoặc %, khóa tỷ lệ gốc, thuật toán nội suy **Lanczos-3** chất lượng cao (không bị răng cưa).
   - **Photo Collage / Grid Layout Builder (Ghép ảnh bố cục)**: Hỗ trợ **9 mẫu bố cục** (`2-Col`, `2-Row`, `1+2 Left`, `1+2 Top`, `2x2 Grid`, `3-Col`, `1+3 Hero`, `3x2 Grid`, `3x3 Grid`), tuỳ chỉnh khoảng cách ô (`gap`), lề ngoài (`outer_padding`), bo góc ô, màu nền, chế độ lấp đầy (`Cover` / `Contain`), chọn/dán ảnh từ clipboard/từ thư mục vào từng ô, hoán đổi ô (`Swap`), xem trước mini trực tiếp trước khi áp dụng thành bản vẽ hoàn chỉnh.
3. **Bộ Công Cụ Vẽ, Retouch & Chú Thích (18 Tools)**:
   - Hoàn thiện đủ 18 công cụ trong `DrawTool`:
     `Select`, `Brush` (đầu cọ mềm Gaussian/Radial alpha), `Pencil` (cọ nét cứng 1px/pixel-art), `Highlighter`, `Spray`, `Calligraphy`, `Eraser`, `Line`, `Arrow`, `Rectangle`, `RoundedRect`, `Circle`, `Polygon`, `Text`, `Callout` (bong bóng thoại có đuôi trỏ chỉnh được), `Bucket` (với `tolerance` 0..100 & chế độ `contiguous` vs `global`), `Eyedropper`, `Crop`, `Redact` (che thông tin nhạy cảm bằng **Pixelate** hoặc **Solid Black Bar**), `Clone` (Clone Stamp lấy mẫu nguồn `Alt+Click` để xóa vật thể/retouch).
   - Nâng cấp Stroke & Shape: `StrokeStyle` (`Solid`, `Dashed`, `Dotted`), `FillMode` (`StrokeOnly`, `FillOnly`, `FillAndStroke`), kéo thả 8 handle thay đổi kích thước vùng chọn `Select`, `Callout` có tail tip kéo thả.
   - Nâng cấp `Text`: Viền chữ (`outline_color`, `outline_width`), nền pill bo góc, căn lề (`Left`, `Center`, `Right`), `Underline`, `Strikethrough`, `Drop Shadow`, và kéo giãn chiều rộng hộp chữ tự ngắt dòng.
4. **Điều Chỉnh Màu Trực Tiếp (Live Adjustments), Presets & Histogram**:
   - **13 thanh trượt Live Adjustments** áp dụng non-destructive khi xem trước (`<= 1280px` proxy 60 FPS): `Exposure`, `Brightness`, `Contrast`, `Saturation`, `Vibrance`, `Temperature`, `Tint`, `Highlights`, `Shadows`, `Sharpness`, `Vignette`, `Grain`, `Sepia`.
   - **9 Bộ lọc nhanh (`FilterPreset`)** + nút **`AutoEnhance`** (tự cân bằng histogram 1%–99% percentile).
   - **Biểu đồ `Histogram`** 64-bin trực tiếp (kênh Red, Green, Blue, Luminance) vẽ mượt bằng Cairo ngay trong panel Adjustments.
5. **Đối Chiếu, Hỗ Trợ Quan Sát & Xuất Ảnh**:
   - **Compare Mode**: Rèm chia dọc/ngang (`VerticalSplit`, `HorizontalSplit`, `HoldOriginal`) kéo thả mượt giữa ảnh gốc trước sửa và ảnh đang sửa.
   - **Guide Overlay**: Tùy chọn lưới `RuleOfThirds`, `GoldenRatio`, `Grid`, `CenterCross`.
   - **Export & Metadata**: Bảo toàn ICC Color Profile, tính đúng pixel density khi xoay 90°/270°, cho phép chỉnh JPEG/WebP quality & PNG compression trước khi lưu.

---

## Phần III: Danh Sách Công Việc Chi Tiết (TODO Checklist)

> Quy ước: Các workstream chia độc lập theo file để triển khai song song an toàn, sau đó tích hợp và kiểm thử nghiêm ngặt dưới `G_DEBUG=fatal-warnings` và `xvfb-run -a`.

### Workstream 1: GSchema, Icons, Core Utils, Metadata & Editing Queue
- [x] **WS-1.1 Mở rộng GSchema (`data/org.gnome.Loupe.gschema.xml.in`)**: Thêm 5 key mới: `sort-order` (`'name'`), `sort-descending` (`false`), `export-jpeg-quality` (`92`, range `10..100`), `export-png-compression` (`6`, range `0..9`), `edit-grid-enabled` (`false`).
- [x] **WS-1.2 Tạo 9 Symbolic SVG Icons chuẩn GNOME (`data/resources/icons/scalable/actions/`)**: Kiểm tra mẫu SVG hiện có (`loupe-tool-pencil-symbolic.svg`), tạo đúng `viewBox="0 0 16 16"` + class symbolic cho 9 icon mới: `loupe-tool-crop-symbolic.svg`, `loupe-tool-redact-symbolic.svg`, `loupe-tool-clone-symbolic.svg`, `loupe-tool-callout-symbolic.svg`, `loupe-layers-symbolic.svg`, `loupe-adjust-symbolic.svg`, `loupe-layout-symbolic.svg`, `loupe-compare-symbolic.svg`, `loupe-histogram-symbolic.svg`.
- [x] **WS-1.3 Tối ưu `src/util/gettext.rs` & `src/util/root.rs`**: Bổ sung fast-path bỏ qua quét `apply_unicode_escapes` và `freplace` khi chuỗi không chứa `\` hoặc `{`; đảm bảo toàn bộ helper trong `util/` gọn, zero regression, thêm unit test nếu cần.
- [x] **WS-1.4 Sửa lỗi vòng lặp retry vô hạn & giữ lỗi trong `src/editing.rs`**: Sửa `Queue::apply()` không push ngược operations vào hàng đợi khi gặp lỗi định dạng/quyền ghi (`Err`), trả về chi tiết lỗi để UI hiển thị toast rõ ràng và dừng queue an toàn.
- [x] **WS-1.5 Bổ sung cấu hình sort & tối ưu helper trong `src/application.rs` và `src/metadata.rs`**: Expose tiện ích đọc/ghi GSettings (`sort-order`, `sort-descending`, `export-jpeg-quality`, `export-png-compression`, `edit-grid-enabled`), đảm bảo lookup metadata an toàn và cung cấp helper cho async GPS lookup.

### Workstream 2: Decoder, Tiling, Background Color, Zoom, Image Loading & Print
- [x] **WS-2.1 Tối ưu slice cắt tile & offload raster lớn (`src/decoder/formats/glycin_proxy.rs`)**: Sửa `slice_len` chính xác thành `(tile_h - 1) * src_stride + tile_w * bpp`; dùng `gio::spawn_blocking` xử lý chuẩn bị `glib::Bytes` tile cho ảnh raster kích thước lớn (`> 4096 px`) rồi tạo `MemoryTexture` lại trên main thread.
- [x] **WS-2.2 Ngừng vẽ tầng fallback dư thừa (`src/decoder/tiling.rs`)**: Cài đặt `exact_layer_covers()` trong `FrameBuffer::add_to_snapshot()` để bỏ qua việc vẽ các layer độ phân giải thấp bên dưới khi layer khớp zoom hiện tại đã phủ kín viewport; viết unit test kiểm chứng.
- [x] **WS-2.3 Native texture download + `SRGB_LINEAR_LUT` (`src/widgets/image/background_color.rs`)**: Loại bỏ forced RGBA conversion trong `TextureDownloader` (hỗ trợ đọc trực tiếp `R8g8b8a8`, `R8g8b8a8Premultiplied`, `B8g8r8a8`, `B8g8r8a8Premultiplied`), thay `powf(2.4)` bằng bảng tra `SRGB_LINEAR_LUT: [f32; 256]`.
- [x] **WS-2.4 Expose property animation & tối ưu zoom (`src/widgets/image.rs`, `src/widgets/image/loading.rs`, `src/widgets/image/zoom.rs`)**: Chuyển `has_animation` thành `#[property(get)]` chuẩn GObject trên `LpImage` (phát `notify_has_animation()` khi load xong ảnh động), expose thêm helper trạng thái animation & tối ưu logic zoom/fit tránh jitter.
- [x] **WS-2.5 Offload PDF surface rendering (`src/widgets/print.rs`)**: Chuyển tác vụ vẽ `cairo::PdfSurface` cho từng trang sang `gio::spawn_blocking` để không khóa main thread khi in ảnh độ phân giải cao.

### Workstream 3: FileModel Sort, Properties View Fix, Viewer UX & Styling
- [x] **WS-3.1 Sắp xếp danh sách ảnh & test (`src/file_model.rs`)**: Thêm `SortOrder` (`Name`, `Modified`, `Size`, `Type`), hàm `set_sort_order(SortOrder, descending: bool)` tự động sắp xếp lại danh sách và giữ nguyên ảnh hiện tại, đồng bộ với `sort-order`/`sort-descending` trong GSettings; viết unit tests đầy đủ cho tất cả kiểu sort.
- [x] **WS-3.2 Sửa UI & async GPS lookup (`src/widgets/properties_view.ui`, `src/widgets/properties_view.rs`)**: Giữ nguyên `Details &amp;amp; EXIF` trên `AdwPreferencesGroup` (vì GTK/Adw parse Pango markup nên XML `&amp;amp;` -> `&amp;` -> `&` hợp lệ không gây Pango warning); xóa trait sai `gtk::Orientable` khỏi `glib::wrapper!`; chạy `metadata.gps_location_place()` bất đồng bộ qua `gio::spawn_blocking` có kiểm tra thế hệ file để tránh block main thread.
- [x] **WS-3.3 Đồng bộ trạng thái Edit/Animation, Sort UI & Toast lỗi (`src/widgets/image_window.rs`, `image_window.ui`, `actions.rs`, `controls.rs`, `image_view.rs`, `image_view.ui`, `image_page.ui`, `window.rs`, `data/resources/style.css`)**:
  - Kết nối `notify::editable`, `notify::has-animation`, `notify::animation-paused` trong `current_image_signals` (`image_window.rs`) để nút Edit & Animation Play/Pause cập nhật tức thì.
  - Hiển thị error toast khi xoay/lật hoặc xóa thất bại.
  - Bổ sung menu/actions Sort (`sort-order`, `sort-descending`) + thao tác tiện ích trong Viewer.

### Workstream 4: Kiến Trúc Module Hóa `draw.rs`, Multi-Layer Engine, History & Tiled GPU Cache
- [x] **WS-4.1 Chia module `src/widgets/draw.rs` & re-export (`src/widgets.rs`)**: Tổ chức thành `src/widgets/draw.rs` và `src/widgets/draw/{layers,history,render,tools,filters,layout,text,tests}.rs` sạch sẽ, không trùng lặp logic; re-export toàn bộ public enum/struct mới (`BlendMode`, `CropAspect`, `GuideOverlay`, `StrokeStyle`, `FillMode`, `RedactMode`, `TextAlign`, `Adjustments`, `FilterPreset`, `LayoutTemplate`, `CellFitMode`, `FrameBackdrop`, `Anchor9`, `CompareMode`, `LayerSummary`) tại `src/widgets.rs`.
- [x] **WS-4.2 Multi-Layer Engine (`src/widgets/draw/layers.rs`)**: Cài đặt `BlendMode`, `Layer`, `LayerStack` với fast-path không overhead khi chỉ có 1 layer (`Normal`, `1.0`, `offset=(0,0)`), đầy đủ thao tác: add/duplicate/remove/reorder/merge_down/flatten/visibility/opacity/blend_mode/lock/rename/paste_as_layer.
- [x] **WS-4.3 Unified History (`src/widgets/draw/history.rs`)**: Thiết kế `UndoAction` (`UndoPixels` nâng cấp với **tile-deduped `256×256` snapshots** cho nét cọ cục bộ, UndoResize/Crop, UndoLayerStack, UndoAdjustments) giữ lịch sử 50 bước, hỗ trợ Undo/Redo hoàn hảo cho cả Layer, Crop, Resize, Text và Adjustment.
- [x] **WS-4.4 `512×512` `TiledDisplayCache` + Compare Curtain + Guide Overlays (`src/widgets/draw/render.rs`)**: Thay thế full-canvas `MemoryTexture` upload bằng `512×512` dirty-tile rebuild + viewport culling (hỗ trợ GPU scale mượt tới `32,767×32,767`); render `CompareMode` (`None`, `VerticalSplit`, `HorizontalSplit`, `HoldOriginal`) và `GuideOverlay` (`None`, `RuleOfThirds`, `GoldenRatio`, `Grid`, `CenterCross`).

### Workstream 5: Mở Rộng 18 Công Cụ Vẽ, Retouch & Rich Text (`draw/tools.rs`, `draw/text.rs`)
- [x] **WS-5.1 Hoàn thiện 18 công cụ trong `src/widgets/draw/tools.rs`**: Bổ sung `Crop`, `Redact` (`Pixelate` / `SolidBlack`), `Clone` (Clone Stamp với `Alt+Click` set source point + offset cursor), `Callout` (hộp thoại kèm đuôi nhọn kéo thả).
- [x] **WS-5.2 Cọ vẽ mượt & nâng cấp Shape/Bucket/Selection (`src/widgets/draw/tools.rs`)**: Cài đặt **Quadratic Midpoint Bézier Smoothing** cho stroke tốc độ cao; **Soft Radial Brush** (`Brush` mềm vs `Pencil` cứng); `StrokeStyle` (`Solid`, `Dashed`, `Dotted`); `FillMode` (`StrokeOnly`, `FillOnly`, `FillAndStroke`); `Bucket` với `tolerance (0..100)` + `global` flood-fill; `Select` với **8 handle kéo co giãn** + cắt/dán thành layer mới.
- [x] **WS-5.3 Rich Text & Callout (`src/widgets/draw/text.rs`)**: Nâng cấp Text object hỗ trợ `TextAlign`, `outline_color` & `outline_width`, nền pill bo góc, `underline`, `strikethrough`, `drop_shadow`, auto-wrap theo chiều rộng hộp chữ có thể kéo chỉnh, và tính toán đuôi trỏ `Callout`.

### Workstream 6: Bộ Lọc Nhanh, Live Adjustments 60 FPS, Presets & Histogram (`draw/filters.rs`)
- [x] **WS-6.1 Tối ưu toàn bộ Filter Engine (`src/widgets/draw/filters.rs`)**: Hoist enum match ra ngoài loop, sử dụng 256-entry LUT cho tone/gamma/curve, song song hóa bằng `std::thread::scope` khi `pixels >= 262_144`, và triển khai **3-pass separable box blur**.
- [x] **WS-6.2 Live Adjustments 13 thanh trượt & 60 FPS Proxy (`src/widgets/draw/filters.rs`)**: Cài đặt `Adjustments` (`exposure`, `brightness`, `contrast`, `saturation`, `vibrance`, `temperature`, `tint`, `highlights`, `shadows`, `sharpness`, `vignette`, `grain`, `sepia`) áp dụng trên ảnh proxy `<= 1280px` khi kéo chuột và commit full-res sau cùng.
- [x] **WS-6.3 Presets, AutoEnhance & 64-bin Histogram (`src/widgets/draw/filters.rs`)**: Cài đặt 9 `FilterPreset` (`Original`, `Vivid`, `WarmGolden`, `CoolCine`, `NoirBW`, `VintageFilm`, `MatteFade`, `CrispHDR`, `SepiaClassic`), `AutoEnhance` (1%–99% percentile stretch), và `Histogram` 64-bin (R/G/B/Luma) sẵn sàng vẽ qua Cairo.

### Workstream 7: Bộ Công Cụ Layout Studio Toàn Diện (`draw/layout.rs`)
- [x] **WS-7.1 Crop Tương Tác & Straighten `-45°..+45°` (`src/widgets/draw/layout.rs`)**: Khung crop tương tác 8 handle, khóa tỷ lệ `CropAspect`, thanh chỉnh góc `straighten_deg (-45.0..+45.0)` kèm thuật toán **inscribed auto-fit** tự cắt vừa khung ảnh không để hở góc rỗng.
- [x] **WS-7.2 Lanczos-3 Image Resize (`src/widgets/draw/layout.rs`)**: Cài đặt `resize_image()` hai pha (ngang/dọc) dùng nhân Lanczos-3 (`std::thread::scope` cho ảnh lớn) giữ sắc nét tối đa.
- [x] **WS-7.3 Canvas Frame / Social Card Layout (`src/widgets/draw/layout.rs`)**: Cài đặt `CanvasLayoutConfig` (9 điểm neo `Anchor9`, padding trên/dưới/trái/phải, tỷ lệ khung xã hội `1:1`/`4:5`/`16:9`/`4:3`, `corner_radius`, đổ bóng mềm `shadow_radius`/`shadow_opacity`, `FrameBackdrop` gồm trong suốt, màu đơn sắc hoặc **nền ảnh gốc làm mờ tự động BlurredPhoto**).
- [x] **WS-7.4 Photo Collage / Grid Layout Builder (`src/widgets/draw/layout.rs`)**: Cài đặt `LayoutTemplate` (9 mẫu: `TwoColumns`, `TwoRows`, `OneLeftTwoRight`, `OneTopTwoBottom`, `Grid2x2`, `ThreeColumns`, `HeroLeftThreeRight`, `Grid3x2`, `Grid3x3`), `CollageConfig` (`gap`, `outer_padding`, `corner_radius`, `bg_color`, `CellFitMode::Cover/Contain`), gán/hoán đổi ảnh các ô (`render_collage`, `apply_collage_surface`) và xuất bản vẽ preview.

### Workstream 8: Giao Diện Edit Studio Mới, Side Panels & Export Pipeline
- [x] **WS-8.1 Giao diện Edit Studio & CSS (`src/widgets/edit_window.ui`, `data/resources/edit.css`)**:
  - Thêm các nút công cụ mới (`Crop`, `Redact`, `Clone`, `Callout`) vào toolbar, tách thanh tuỳ chọn ngữ cảnh theo tool.
  - Thêm nút bật/tắt Panel bên (`Adjustments + Histogram + Presets`, `Layers`, `Layout / Frame / Resize / Collage`), nút `Compare` curtain & `Guides` overlay, và tuỳ chọn nén khi Save As / Export.
  - Tuân thủ nghiêm CSS GTK4 (không dùng `max-width`/`max-height` gây warning).
- [x] **WS-8.2 Controller & Panel Logic (`src/widgets/edit_window.rs`, `src/widgets/edit_window/panels.rs`)**:
  - Tách logic UI cho 3 panel mới (`Adjustments & Histogram & Presets`, `Layers Stack`, `Layout Studio + Collage Grid + Resize + Frame`) vào `src/widgets/edit_window/panels.rs`.
  - Kết nối tương tác kéo biểu đồ Histogram, slider Live Adjustments, preset thumbnails, quản lý Layers, chọn mẫu Collage (file picker + paste clipboard + hoán đổi ô), và nút Apply/Reset rõ ràng.
- [x] **WS-8.3 Bảo toàn ICC Profile, DPI & Encoding Quality trong `save_draw()` (`src/widgets/edit_window.rs`)**: Dùng `glycin::Creator` thiết lập `set_encoding_quality()` / `set_encoding_compression()`, truyền lại `icc_profile_bytes()` của ảnh gốc, và tính đúng DPI hoán đổi khi canvas xoay 90°/270°.

### Workstream 9: Cập Nhật `POTFILES.in`, Shortcuts & Metainfo
- [x] **WS-9.1 Cập nhật danh sách dịch (`po/POTFILES.in`)**: Thêm mọi file `.rs` / `.ui` mới có chuỗi dịch theo **đúng thứ tự bảng chữ cái**.
- [x] **WS-9.2 Cập nhật phím tắt (`data/resources/shortcuts-dialog.ui`)**: Bổ sung các phím tắt Edit Studio mới (Layer, Compare, Guides, Crop, Redact, Clone, Callout, Live Adjust, Layout, Sort).
- [x] **WS-9.3 Cập nhật mô tả tính năng (`data/org.gnome.Loupe.metainfo.xml.in.in`)**: Kiểm tra tính hợp lệ XML/AppStream và cập nhật phần mô tả Edit Studio nếu cần.

### Workstream 10: Kiểm Thử Toàn Diện, Clippy, Meson, Smoke Run & Triển Khai
- [x] **WS-10.1 Bộ kiểm thử đơn vị & widget thực tế (`src/widgets/draw/tests.rs` & các test module khác)**:
  - Unit tests: Multi-Layer & BlendModes, `TiledDisplayCache` 512×512 dirty tiles, `UndoPixels` tile-dedup, toàn bộ 18 Tools (bao gồm `Crop`, `Redact`, `Clone`, `Callout`, `Bucket` tolerance), `Adjustments` & `FilterPreset` & `AutoEnhance` & `Histogram`, `Layout` (`Straighten`, `Lanczos3 resize`, `CanvasLayoutConfig`, 9-template `Collage`), `FileModel` Sorting.
  - Headless GTK4 live widget tests dưới `xvfb-run`: Khởi tạo `LpEditWindow`, `LpImageWindow`, `LpPropertiesView`, mô phỏng thao tác UI và kiểm tra **0 GTK critical/warning**.
- [x] **WS-10.2 Chạy kiểm thử toàn dự án (`cargo test` dưới `G_DEBUG=fatal-warnings`)**: Lệnh chuẩn (đã sửa) là:
  ```bash
  glib-compile-schemas build/data
  env -u WAYLAND_DISPLAY GDK_BACKEND=x11 \
      GSETTINGS_SCHEMA_DIR=$PWD/build/data G_DEBUG=fatal-warnings GTK_A11Y=none \
      xvfb-run -a cargo test --lib -- --test-threads=1
  ```
  > [!IMPORTANT]
  > **`-u WAYLAND_DISPLAY` là bắt buộc.** Nếu biến này còn tồn tại (kể cả bên trong `xvfb-run`), GTK4 sẽ chọn backend Wayland và abort với
  > `Gtk-CRITICAL: gtk_widget_get_display: assertion 'GTK_IS_WIDGET (widget)' failed` → `SIGABRT`.
  > Lệnh cũ ghi trong tài liệu thiếu phần này nên **không thể pass** — con số "100% pass" trước đây là sai.
  >
  > Kết quả thực tế đo được: **60 passed, 0 failed, 0 ignored**. `cargo clippy --all-targets -- -D warnings` sạch 0 warning.
- [x] **WS-10.3 Kiểm tra tĩnh & Build Meson**: Chạy `cargo clippy --all-targets -- -D warnings` (0 warnings), `meson compile -C build`, `meson test -C build`, và `ninja -C build loupe-pot`.
- [x] **WS-10.4 Smoke Run ứng dụng thực tế**: Khởi chạy app thật dưới `dbus-run-session xvfb-run -a` với ảnh mẫu và kiểm tra exit sạch, log không chứa bất kỳ warning hay CSS error nào.
- [x] **WS-10.5 Đánh dấu `[x]`, Commit trên `master`, Push & Redeploy**: Đánh dấu hoàn thành các mục trong `TODO.md`, stage đúng file thay đổi, commit sạch trên `master`, `git push origin master`, và chạy `./install.sh`.

---

## Phần IV: Hạn Chế Đã Biết (Đã Xác Minh)

Các mục dưới đây đã được xác minh trực tiếp trong mã nguồn. **L1, L2 và L4 đã được sửa** (ghi rõ ngay trong mục); **L3 là quyết định thiết kế có chủ ý** nên không sửa.

### L1. Preview lấy từ ảnh composite nhưng Apply/lưu chỉ nướng vào layer đang chọn — **đã sửa**
- **Preview**: [`snapshot_active_or_composited_surface`](src/widgets/draw.rs) (draw.rs:2705-2711) chỉ trả về surface của một layer duy nhất khi rơi vào fast-path `composited_single_layer_mut()` (layers.rs:184-200) — tức đúng **1 layer** visible, `opacity == 1.0`, `BlendMode::Normal`, offset `(0,0)`, kích thước bằng canvas. Mọi trường hợp khác trả về `composite_full()` (layers.rs:335-337), tức **toàn bộ chồng layer**.
- **Commit**: nhánh commit full-res (draw.rs:2616-2624) **luôn** chỉ áp `apply_adjustments_inplace` lên `stack.layers[active_index]`.
- **Hệ quả trên Apply**: trên tài liệu ≥2 layer, preview cho thấy màu đã chỉnh trên **toàn ảnh ghép**, nhưng Apply chỉ đổi **một layer**. Ảnh sau khi Apply không khớp với những gì người dùng vừa thấy.
- **Hệ quả trên xuất ảnh (khác nhau giữa hai đường)**: `save_draw()` (edit_window.rs:3169-3185) **commit trước** rồi mới gọi `surface_snapshot()`; lúc đó preview đã bị nướng vào layer đang chọn và bị xoá, nên `surface_snapshot()` chỉ composite lại các layer → **file đã lưu không khớp màn hình** trên ≥2 layer. Ngược lại `cropped_texture()`/`cropped_png()` (sau `with_export_surface`, draw.rs:3854-3875) composite rồi mới áp preview → **clipboard khớp màn hình**. Vì vậy Copy và Save cho ra hai ảnh khác nhau trên cùng một tài liệu ≥2 layer.
- **Quyết định sản phẩm (đã chốt)**: chọn hướng (a) — **preview chỉ áp lên layer đang chọn**, đúng kiểu Photoshop, để `preview == Apply == Copy == file đã lưu`. Hai hướng còn lại bị loại: (b) nướng vào mọi layer thì Apply của một layer sẽ sửa cả ảnh, và (c) lưu "ảnh ghép đã áp preview" thì preview không còn là một bước undo độc lập.
- **Đã sửa**: thêm [`LayerStack::composite_full_with_layer_preview(index, adj)`](src/widgets/draw/layers.rs) (layers.rs:356-389) — clone layer đang chọn, áp `apply_adjustments_inplace` lên bản clone, `mem::replace` bản đã chỉnh vào chỗ, composite, rồi **luôn** khôi phục bản gốc ở layers.rs:386 (việc khôi phục không nằm sau `?` nên chạy cả trên nhánh `composited == None`). Trả `None` khi index ngoài phạm vi hoặc clone lỗi, và **không** đụng vào stack.
- **Đã sửa (preview trên màn hình)**: việc cache proxy **không** được chứa gì đã bị chỉnh. `LayerStack::live_preview_proxies` (layers.rs:576-629) dựng **ba nhóm RAW** — `composite_range(0..active)` gọi là `below`, riêng layer active, và `composite_range(active+1..len)` gọi là `above`. `LivePreviewProxies::render_into` (layers.rs:71) copy `active` RAW vào scratch tái dùng → `apply_adjustments_inplace` **đúng một lần** → blit `below` → blend active đã chỉnh theo offset/opacity/blend mode của layer → blend `above`. Offset **được scale** về độ phân giải proxy (layers.rs:613-616) và kích thước layer active cũng scale (:597-598), nên hình học preview khớp với bản full-res.
- **Đã sửa (cache)**: `ProxyCacheKey` (draw.rs:120-150) gồm `surface_generation`, `active_index`, `layer_count` và hash per-layer visible/opacity/blend/offset/kích thước — **không** chứa gì từ `Adjustments`. Nhờ vậy cả cú kéo dùng lại cache; mỗi tick chỉ 1 memcpy ~1MP + 1 LUT ~1MP + 2 blit. Việc clone + composite full-res chỉ chạy khi key đổi. (Cách khoá cache theo `adj` đã bị loại: nó recomposite 24MP mỗi tick, phá 60 FPS.)
- **Đã sửa (đường full-res)**: `LayerStack::composite_full_with_layer_preview(index, adj)` (layers.rs:675) vẫn là đường của Save/Copy: clone layer đang chọn, áp adjustment lên bản clone, `mem::replace` vào chỗ, composite, rồi **luôn** khôi phục bản gốc — không có `?` giữa `mem::replace` và chỗ khôi phục nên nó chạy cả trên nhánh `composited == None`. Trả `None` khi index ngoài phạm vi hoặc clone lỗi, và **không** đụng vào stack.
- **Bốn đường giờ khớp nhau**: commit (`set_live_adjustments` nhánh full-res), `surface_snapshot` (Save), `with_export_surface` (Copy/PNG), và preview trên màn hình — tất cả đều "chỉnh riêng layer active rồi composite". Riêng preview chạy ở độ phân giải proxy (~1280) nên **gần đúng** chứ không bit-identical với bản full-res: sai lệch duy nhất đến từ phép downscale/upscale của proxy, không phải từ khác biệt về ngữ nghĩa.
- **Test**: `run_preview_applies_to_active_layer_only_check` — nền 40×30 `BG=[60,60,60,255]`, layer active là hộp 16×12 tại offset (8,6) `FG=[100,100,100,255]`, `exposure: 1.0`. Khẳng định pixel **trong** hộp sáng lên còn pixel **ngoài** hộp vẫn đúng `BG` (dưới preview-toàn-ảnh cũ, pixel ngoài hộp cũng sáng → test fail), `cropped_texture` khớp snapshot ở cả hai điểm, `reset_live_adjustments()` trả lại `FG`, commit nướng đúng `preview_px`, các layer giữ nguyên (nền bit-identical), và `undo()` trả lại `FG`. Kèm `run_preview_proxy_applies_exactly_once_check` đọc thẳng pixel `adjustment_proxy_dst`.
- **Hạn chế còn lại (đã chấp nhận)**: với layer có offset và nhỏ hơn canvas, vignette/grain được tính trên **hộp của layer** chứ không phải toàn canvas. Đây **không** phải chênh lệch xem-vs-nhận: preview và Apply gọi cùng một hàm trên cùng một surface, nên cùng một công thức trên cùng một vùng pixel — khác biệt chỉ còn là sai số resample của proxy.

### L2. Apply trên layer khoá — **đã sửa**
- **Preview**: nhánh preview trong [`set_live_adjustments`](src/widgets/draw.rs) (draw.rs:2509-2600) **không** kiểm tra `active_layer_editable()`.
- **Commit**: nhánh commit thoát sớm khi `!imp.active_layer_editable()` (draw.rs:2612-2614); `is_active_editable()` là layers.rs:158-160 (`active_layer` tồn tại và `!locked`).
- **Hệ quả cũ**: người dùng kéo slider trên layer đã khoá, thấy ảnh đổi màu, bấm Apply và không có gì xảy ra — không thông báo, không undo step. Nếu lưu ở trạng thái đó thì `save_draw()` nướng preview (thất bại), rồi vẫn ghi file **không có** chỉnh màu nhưng vẫn báo thành công.
- **Đã sửa (lưu)**: `save_draw()` (edit_window.rs:3169-3185) kiểm tra `has_pending_live_adjustments()` **trước** khi commit; nếu `commit_pending_live_adjustments()` trả `false` (layer khoá) thì dừng, hiện `window_show_error` giải thích phải mở khoá hoặc Reset, và trả `false` — không ghi file sai lệch với màn hình.
- **Đã sửa (Apply)**: handler Apply (panels.rs) kiểm tra `has_pending_live_adjustments()` **sau** khi commit; nếu preview vẫn còn treo thì layer đã từ chối chỉnh sửa, nên nó hiện toast "layer đang khoá" và **giữ nguyên** cả slider lẫn preview, thay vì zero slider (khi đó panel sẽ nói "không có chỉnh màu" trong khi màn hình vẫn đang hiện chỉnh màu, và Reset đã bị làm mờ).
- **Đã sửa (gốc)**: `commit_pending_live_adjustments()` **không còn** gọi `reset_live_adjustments()` khi bị từ chối — trước đây nó xoá preview một cách âm thầm, khiến slider trong panel vẫn hiện giá trị cũ trong khi canvas đã reset (handler `changed` không gọi `sync_adjustments_from_canvas`, chỉ `undo-redo-changed` mới gọi), và nút Reset — vốn chỉ được bật/tắt trong callback `value-changed` của slider — có thể vẫn ở trạng thái mờ, tức lời khuyên "bấm Reset" trong hộp thoại có thể không bấm được. Giờ preview được giữ nguyên (nó chính là thứ người dùng đang nhìn), tài liệu vẫn ở trạng thái "Modified", và người dùng có thể mở khoá rồi Apply/lưu lại hoặc bấm Reset để bỏ.

### L3. Thả slider không tự commit (Apply là cố ý — **không phải bug**)
- Không tồn tại plumbing drag-end nào trong `panels.rs` (không có `connect_change_value`, `GestureDrag`, `EventController`, `DragEnd`); chỉ có `connect_value_changed`.
- Chi phí một lần commit full-res trên ảnh 24MP: `TiledUndoSnapshot::capture(Dirty::All)` ~98 MB (384 tile × 256 KB) + một lượt LUT song song 16 thread, ước tính **150–350 ms**; `push_action` (history.rs:990-1027) **không coalesce**, và ngân sách `MAX_UNDO_BYTES = 512 MB` (history.rs:37) sẽ đẩy mất lịch sử thật sau ~5 lần thả.
- **Quyết định**: giữ nguyên Apply. Việc zero hoá 13 slider trong handler Apply (panels.rs:754-758) là **load-bearing**: proxy được dựng lại từ surface **đã nướng** (draw.rs:2546), nên nếu commit mà không reset slider thì tick kế tiếp sẽ áp lại lần nữa → **double-apply**.
- Sau commit `c8585dd` **không còn bug mất dữ liệu**: `has_changes()` tính cả preview đang treo, `save_draw()` nướng preview trước khi lưu, `surface_snapshot()` áp preview lên **bản copy**, và hộp thoại đóng cửa sổ có nhánh Discard.
- Nếu sau này bắt buộc phải commit khi thả slider, đó là thay đổi nhiều phần: debounce ~150–250 ms (theo tiền lệ opacity ở panels.rs:1057-1087), một biến thể commit **không** zero slider và rebase proxy, cùng việc **thay tại chỗ** một entry `UndoAdjustments` thay vì push thêm.

### L4. Copy/Cut bỏ qua preview đang treo — **đã sửa**
- **Trước**: [`cropped_texture`](src/widgets/draw.rs) (draw.rs:3484) và [`cropped_png`](src/widgets/draw.rs) (draw.rs:3838) dựng ảnh export trực tiếp từ layer stack, **không** đọc `imp.adjustments`. Copy/Cut trong lúc preview đang treo vì thế đưa lên clipboard pixel **chưa chỉnh**, trong khi `save_draw()` lại nướng preview — hai đường export của cùng một tài liệu cho hai kết quả khác nhau.
- **Đã sửa**: cả hai đường dùng chung helper `with_export_surface()` (draw.rs:3854-3875): không có preview thì trả về fast-path layer đang mượn (không clone), có preview thì clone + `apply_adjustments_inplace()` trước khi cắt. Test trong `run_pending_live_adjustments_export_check()` đọc lại pixel từ texture clipboard, khẳng định preview đã được áp và vẫn không bị "tiêu thụ".

### L5. Layer khoá vẫn cho kéo slider và Apply chỉ hiện toast — **đã sửa**
- **Trước**: trên layer đã khoá, 13 slider màu, nút Apply và Auto vẫn bấm được; người dùng kéo slider thấy ảnh đổi màu (nhánh preview không kiểm tra khoá), bấm Apply thì không có gì xảy ra ngoài một toast → trạng thái "thấy một đằng, làm được một nẻo".
- **Đã sửa**: thêm `AdjustmentsPanel::set_locked()` (panels.rs) — tắt sensitivity của **toàn bộ** slider, nút Auto và nút Apply, đồng thời hiện nhãn gợi ý "Layer đang khoá". **Nút Reset cố ý vẫn bật**: đó là đường để người dùng bỏ preview đang treo, và hộp thoại báo lỗi khi lưu cũng chỉ người dùng bấm Reset.
- **Đã sửa**: `imp.refresh_adjust_locked_state()` (edit_window.rs:2925-2936) đẩy trạng thái khoá vào panel từ ba điểm — `layers-changed`, lúc build panel, và mỗi khi một trang studio trở nên hiển thị — nên trạng thái đúng kể cả khi tab Adjust chưa từng được dựng.
- **Không được làm mất preview**: `set_locked()` chỉ đổi sensitivity và visibility, **không** đụng tới preview đang treo. Khoá layer sau khi đã arm preview thì `has_pending_live_adjustments()` không đổi (có assert trong test).
- **Vì sao panel phải tự giữ cờ `locked`**: `sync_from_canvas()` tính lại sensitivity của Apply chỉ từ adjustment; nếu không có cờ này thì một `undo-redo-changed` lúc panel đang rảnh sẽ **bật lại** Apply trên layer khoá ngay sau khi `set_locked` vừa tắt nó. Cả ba đường ghi sensitivity của Apply (`set_locked`, `sync_from_canvas`, callback `value-changed`) đều đã tính `&& !locked`.
- **Vì sao giữ `active_layer_index().is_some() &&` (đã bị chất vấn, giữ nguyên)**: `set_locked()` là **nơi duy nhất** tắt slider/Auto/Apply. Nên nếu tài liệu không có layer nào mà vẫn tính `locked = true`, ta sẽ tắt các điều khiển đang hoạt động và dán nhãn "đang khoá" lên chúng — đúng kiểu nói dối mà cả thay đổi này sinh ra để dẹp. Nhánh 0-layer hiện không tới được (mọi constructor tạo ≥1 layer, panel không cho xoá layer cuối), nên đây thuần là phòng vệ.

### L6. Hai chuỗi "Resize failed" / "Collage failed" không thể dịch — **đã sửa**
- **Trước**: cả hai nằm **bên trong** thân `glib::clone!(...)` ở `panels.rs`, mà `xgettext --language=Rust` **không đi vào thân macro** → msgid không bao giờ được trích, chuỗi xuất xưởng luôn là tiếng Anh. Đây đúng cùng một lỗi như toast "Layer đang khoá" đã sửa ở commit trước.
- **Đã sửa**: hoist ra ngoài macro thành `let resize_failed_msg = gettext("Resize failed");` và `let collage_failed_msg = gettext("Collage failed");`, rồi dùng biến đó trong closure.
- **Kiểm chứng**: `xgettext --language=Rust -o - src/widgets/edit_window/panels.rs | grep -c msgid` → **62** (trước batch này là 59), và cả ba chuỗi `Layer đang khoá`, `Resize failed`, `Collage failed` đều có mặt trong output.

### L7. Preview trên màn hình áp adjustment HAI lần — **đã sửa** (reviewer bắt được, test đỏ chứng minh)
- **Trước**: nhánh preview cache `snapshot_for_live_preview(&adj)` làm nguồn proxy — mà hàm đó **đã nướng `adj`** vào bản clone của layer active. Rồi `apply_adjustments_to_surface(src, dst, &adj)` áp `adj` **lần thứ hai**. Tệ hơn: `need_src` chỉ khoá theo `surface_generation` + `active_index`, **không** theo `adj`, nên suốt cú kéo nguồn bị đóng băng ở `adj` của tick đầu và mỗi tick sau vẽ `adj_N(adj_1(img))` thay vì `adj_N(img)`. Hệ quả: màn hình lệch với Apply/Save/Copy trên **mọi** tài liệu — đúng cái invariant mà batch này sinh ra để tạo.
- **Vì sao 60/60 test xanh mà vẫn lọt**: không có assertion nào trong cây từng đọc pixel của `adjustment_proxy_dst`. Test cũ chỉ kiểm `is_some()`/`is_none()`.
- **Bằng chứng đo được** (không phải suy luận): nền raw `[100,100,100,255]`, exposure +1.0 → đúng phải là `[138,138,138,255]`, proxy thực tế `[189,189,189,255]`. Sai 51 byte, đúng bằng một lần áp thừa. Tester tự tính trước bằng tay từ công thức sRGB→linear→sRGB rồi so với lần chạy: khớp chính xác cả hai giá trị.
- **Đã sửa**: không cache gì đã bị chỉnh. `LayerStack::live_preview_proxies` (layers.rs) dựng **ba nhóm RAW** — `below` (mọi layer dưới active, đã composite), `active` (riêng layer active), `above` (mọi layer trên). `LivePreviewProxies::render_into` là renderer mỗi tick: copy `active` RAW vào scratch tái sử dụng → `apply_adjustments_inplace` **đúng một lần** → blit `below` → blend active đã chỉnh lên theo offset/opacity/blend mode của layer (dùng lại `blend_pixel_premul` nên blend ở proxy và ở full-res khớp nhau) → blend `above`. Vì `render_into` luôn bắt đầu từ bản RAW đã cache, tick 2 cho `adj2(raw)`, không bao giờ `adj2(adj1(raw))`.
- **Cache key độc lập với `adj`**: `ProxyCacheKey` chỉ gồm `surface_generation`, `active_index`, số layer, và per-layer visible/opacity/blend/offset/size. Nhờ vậy cả cú kéo dùng lại cache; mỗi tick chỉ tốn 1 memcpy ~1MP + 1 LUT ~1MP + 2 blit. Clone 24MP + composite toàn ảnh chỉ chạy khi key đổi.
- **Test chặn regression**: `run_preview_proxy_applies_exactly_once_check` (tests.rs) đọc thẳng pixel của `adjustment_proxy_dst`, khẳng định proxy == giá trị áp-một-lần, và tick thứ hai với `adj` khác cho `adj2(raw)`. Test này **đỏ** trên code cũ và xanh chỉ sau khi sửa thật.

### L8. Preview toàn cục bị "đi theo" layer khác → mất chỉnh sửa âm thầm — **đã sửa**
- **Trước**: `imp.adjustments` là **một cell duy nhất cho cả canvas**, không gắn với layer nào. Chuỗi: kéo slider → `set_live_adjustments(adj, true)` lưu global; người dùng bấm sang layer khác → `select_layer` chỉ đổi `active_index` và phát `layers-changed` (handler **không** reset preview); bấm Apply → commit vào `stack.active_index` = layer **mới**.
- **Đường mất dữ liệu tệ nhất**: arm preview → thêm layer rỗng → bấm Save. `save_draw` gọi `commit_pending_live_adjustments`, grade bị ghi vào **layer rỗng**, preview biến mất vào vùng trong suốt, undo trả lại vùng trong suốt. **Không có lỗi nào được báo.**
- **Quyết định sản phẩm (đã chốt với người dùng)**: **từ chối** thao tác cấu trúc layer khi đang có preview — đổi layer, thêm, nhân bản, xoá, gộp, flatten, di chuyển. Preview được **giữ nguyên**, `active_index` không đổi. Không đánh rơi preview (trái nguyên tắc "không bao giờ vứt thứ người dùng đang nhìn") và không để nó nhảy sang layer khác.
- **Đã sửa**: `refuses_while_preview_armed()` (draw.rs:1284) là **câu lệnh đầu tiên** của đúng **9** hàm cấu trúc — `add_empty_layer` (:1294), `duplicate_active_layer` (:1301), `remove_active_layer` (:1308), `select_layer` (:1315), `move_layer_up` (:1340), `move_layer_down` (:1347), `merge_down` (:1354), `flatten_layers` (:1361), `paste_surface_as_layer` (:1394) — nên mọi đường vào đều bị chặn, không chỉ đường UI.
- **`mutate_layers` cố ý không bị chặn**: nó dùng chung cho `rename_layer` / `set_layer_visible` / `set_layer_locked` / `set_layer_opacity` / `set_layer_blend_mode`, những thứ **phải** tiếp tục chạy khi đang preview (đổi opacity của layer khác là đổi backdrop, preview phải cập nhật theo).
- **Lỗ hổng 1 — auto-select đi vòng**: khối `auto_select_layer` gọi thẳng `stack.select_layer(hit_idx)` trên `LayerStack` **bên trong** borrow, bỏ qua wrapper có guard. Nay nó hit-test trong borrow, lưu `hit_layer`, thả guard rồi mới gọi `self.obj().select_layer(hit_idx)`; `git grep 'stack.select_layer'` còn **đúng 1** chỗ (:1330, bên trong wrapper).
- **Lỗ hổng 2 — undo/redo thay cả stack**: `UndoLayerStack` / `StackSnapshot` làm `mem::swap` thay **toàn bộ** `LayerStack` kể cả `active_index`, mà `apply_layer_undo_outcome` chỉ xoá proxy → preview vẫn armed nhưng màn hình hiện pixel RAW, và Save nướng vào layer mà index **mới** trỏ tới. Nay `undo()` (:3176) và `redo()` (:3208) gọi guard **trước** mọi commit. `apply_layer_undo_outcome` **không** bị đụng vì nó cũng chạy cho bước `UndoAdjustments` thuần, nơi xoá preview là sai.
- **Hai nhóm transform, không phải một**: nhóm **đổi khung tài liệu** — `apply_interactive_crop`, `resize_image`, `apply_canvas_layout`, `apply_collage` — gọi `reset_live_adjustments()` vì kích thước canvas đổi và layer active bị resample, nên một preview cũ sẽ mô tả một tài liệu không còn tồn tại. Nhóm **giữ nguyên layer active** — `crop_to_selection`, `rotate_90`, `flip_horizontal`, `flip_vertical` — **giữ** preview: `active_index` không đổi nên adjustment vẫn armed đúng chỗ. Nhưng giữ thôi **không đủ**: `mark_changed()` chỉ bump `surface_generation`, mà generation chỉ vô hiệu hoá **cache key** — key đó chỉ được đọc trong `set_live_adjustments` (draw.rs:2665-2699), và không transform nào gọi lại nó. `adjustment_proxy_texture` thì **không** bị xoá, nên texture cũ vẫn được blit vào `image_rect` **mới** mà không kiểm tra kích thước hay key (draw.rs:915-916): xoay 90° xong màn hình vẫn vẽ proxy **chưa xoay** bị kéo giãn vào khung đã xoay, còn flip thì trông như không có tác dụng. Đó là lỗi **M3**.

### L9. Đọc pixel RAW ở những chỗ màn hình đang hiện preview — **đã sửa một phần**
- **Đã sửa**: thêm `snapshot_with_pending_preview()` (draw.rs:2798) — không có preview thì trả snapshot raw, có preview thì **delegate về `with_export_surface`**, tức dùng đúng một định nghĩa "cái mà Apply tạo ra" thay vì bản sao thứ hai. `apply_canvas_layout` (khung/resize) và nút collage "Use Current Canvas" nay đọc qua đó.
- **Cố ý giữ raw**: `compute_auto_enhance` (nó tự sửa vì kết quả của nó **thay thế** preview) và `compute_histogram` (đã được chặn bằng `adjustment_proxy_texture.is_some()` và đọc proxy đã chỉnh).
- **Bốn chỗ còn lại giữ preview nhưng phải dựng lại proxy**: `crop_to_selection`, `rotate_90`, `flip_horizontal`, `flip_vertical` giữ nguyên `active_index` nên adjustment vẫn hợp lệ — **không** gọi `reset_live_adjustments()` (sẽ vứt một chỉnh sửa còn hiệu lực). Nhưng chúng gọi `rebuild_live_preview()` sau `mark_changed()` — xem mục M3 ở L8.

### L10. Layer phía trên dùng blend mode bị biến thành Normal trong preview — **đã sửa**
- **Bản chất**: `composite_range` ẩn các layer ngoài phạm vi rồi composite nhóm "above" trên **backdrop trong suốt**. Ở `blend_pixel_premul` (layers.rs), nhánh `ba == 0.0` trả `blended = sc` — **blend mode bị bỏ qua hoàn toàn**. Sau đó nhóm đó được blit Normal đè lên kết quả.
- **Hệ quả**: bất kỳ layer nào **trên** layer đang chỉnh mà dùng Multiply/Screen/Overlay/Darken/Lighten đều mất blend mode trong preview → màn hình khác hẳn Save.
- **Chứng minh bằng số**: nền `64`, layer trên Multiply `128` (opacity 1.0). Đúng phải là `64×128/255 = 32.1 → 32`; code cũ cho `128` (blit Normal thuần). Sai **96/255** — nhìn thấy rõ.
- **Đã sửa**: `LivePreviewProxies::above` từ *một surface đã composite* đổi thành `Vec<ProxyLayer>` — mỗi layer giữ **surface RAW** + offset đã scale + opacity + blend mode + visible, theo thứ tự z. `render_into` blit `below` → blend active đã chỉnh → rồi blend **từng** layer above tại chỗ, **tuần tự trên backdrop tích luỹ thật**. Helper `blend_above_over` (thứ ép về Normal) đã bị xoá.
- **Vì sao không thể làm khác**: blend mode là hàm của **backdrop**, mà backdrop đổi mỗi tick vì chính layer active đang được chỉnh. Nên nhóm above **không bao giờ** pre-composite đúng được — blend tuần tự là đáp án duy nhất. Nhóm `below` thì vẫn pre-composite được vì full-res cũng đi từ canvas rỗng lên.
- **Chi phí**: `above` rỗng khi không có layer nào phía trên (`Vec::new()`, không cấp phát), và rẻ hơn code cũ vốn luôn cấp phát một surface trong suốt bằng canvas + một proxy đã scale rồi blit toàn canvas. Mỗi tick vẫn zero allocation (`dst` và `scratch` là buffer tái sử dụng).
- **Không viết lại toán blend**: cả preview và full-res đều đi qua `blend_pixel_premul`, nên hai đường khớp nhau **do cấu trúc**.
