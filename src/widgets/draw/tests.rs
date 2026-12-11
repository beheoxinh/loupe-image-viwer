// Copyright (c) 2026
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

use super::filters::*;
use super::history::*;
use super::layers::*;
use super::layout::*;
use super::render::*;
use super::text::*;
use super::tools::*;
use super::*;

/// Build a region filled by `pixel`, with `inner` marking the sub rectangle
/// the filter is allowed to modify.
fn region(
    width: usize,
    height: usize,
    inner: (usize, usize, usize, usize),
    pixel: impl Fn(usize, usize) -> [u8; 4],
) -> ImageRegion {
    let mut data = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&pixel(x, y));
        }
    }
    ImageRegion {
        left: 0,
        top: 0,
        width,
        height,
        inner,
        data,
    }
}

fn pixel_at(region: &ImageRegion, x: usize, y: usize) -> [u8; 4] {
    let offset = (y * region.width + x) * 4;
    region.data[offset..offset + 4].try_into().unwrap()
}

fn make_surface(
    width: i32,
    height: i32,
    fill: impl Fn(i32, i32) -> [u8; 4],
) -> cairo::ImageSurface {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).unwrap();
    let stride = surface.stride().max(0) as usize;
    {
        let mut data = surface.data().unwrap();
        for y in 0..height {
            for x in 0..width {
                let off = y as usize * stride + x as usize * 4;
                data[off..off + 4].copy_from_slice(&fill(x, y));
            }
        }
    }
    surface.mark_dirty();
    surface
}

fn read_surface_pixel(surface: &mut cairo::ImageSurface, x: i32, y: i32) -> [u8; 4] {
    surface.flush();
    let stride = surface.stride().max(0) as usize;
    let data = surface.data().unwrap();
    let off = y as usize * stride + x as usize * 4;
    data[off..off + 4].try_into().unwrap()
}

/// Spatially uniform regions must survive the neighbourhood filters
/// unchanged: blur, sharpen and pixelate have nothing to vary.
#[test]
fn uniform_region_is_unchanged() {
    for filter in [
        DrawFilter::Grayscale,
        DrawFilter::Saturation(0.5),
        DrawFilter::Pixelate(4),
        DrawFilter::Blur(2),
        DrawFilter::Sharpen(1.),
    ] {
        let mut area = region(6, 6, (0, 0, 6, 6), |_, _| [120, 120, 120, 255]);
        filter_pixels(filter, &mut area);
        assert_eq!(
            pixel_at(&area, 3, 3),
            [120, 120, 120, 255],
            "{filter:?} changed a uniform region"
        );
        assert_eq!(
            pixel_at(&area, 0, 0),
            [120, 120, 120, 255],
            "{filter:?} changed corner pixel of uniform region"
        );
    }

    let mut area = region(3, 3, (0, 0, 3, 3), |_, _| [120, 120, 120, 255]);
    filter_pixels(DrawFilter::Brightness(0.1), &mut area);
    assert_eq!(pixel_at(&area, 1, 1), [145, 145, 145, 255]);

    let mut area = region(3, 3, (0, 0, 3, 3), |_, _| [120, 120, 120, 255]);
    filter_pixels(DrawFilter::Contrast(0.2), &mut area);
    assert_eq!(pixel_at(&area, 1, 1), [118, 118, 118, 255]);
}

/// Grayscale must use the luma weights, and invert must flip each channel.
#[test]
fn grayscale_and_invert_channels() {
    let mut area = region(2, 2, (0, 0, 2, 2), |_, _| [10, 20, 40, 255]);
    filter_pixels(DrawFilter::Grayscale, &mut area);
    assert_eq!(pixel_at(&area, 0, 0), [24, 24, 24, 255]);

    let mut area = region(2, 2, (0, 0, 2, 2), |_, _| [10, 20, 40, 255]);
    filter_pixels(DrawFilter::Invert, &mut area);
    assert_eq!(pixel_at(&area, 0, 0), [255 - 10, 255 - 20, 255 - 40, 255]);
}

/// Filters must unpremultiply semi-transparent pixels, leave alpha==0
/// untouched, and keep premultiplied channels <= alpha.
#[test]
fn filter_pixels_respects_premultiplied_alpha() {
    let mut area = region(2, 2, (0, 0, 2, 2), |x, _| {
        if x == 0 {
            [0, 0, 128, 128]
        } else {
            [0, 0, 0, 0]
        }
    });
    filter_pixels(DrawFilter::Invert, &mut area);

    let semi = pixel_at(&area, 0, 0);
    assert_eq!(semi[3], 128);
    assert!(semi[0] <= semi[3] && semi[1] <= semi[3] && semi[2] <= semi[3]);
    assert_eq!(semi, [128, 128, 0, 128]);
    assert_eq!(pixel_at(&area, 1, 0), [0, 0, 0, 0]);

    for filter in [
        DrawFilter::Brightness(0.5),
        DrawFilter::Contrast(0.5),
        DrawFilter::Saturation(1.0),
        DrawFilter::Sharpen(1.0),
    ] {
        let mut area = region(3, 3, (0, 0, 3, 3), |x, _| {
            if x == 1 {
                [50, 100, 120, 128]
            } else {
                [0, 0, 0, 0]
            }
        });
        filter_pixels(filter, &mut area);
        for y in 0..3 {
            for x in 0..3 {
                let p = pixel_at(&area, x, y);
                assert!(
                    p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3],
                    "{filter:?} violated premultiplied invariant at ({x},{y}): {p:?}"
                );
            }
        }
    }
}

/// The margin exists so blur can read real neighbours; the pixels outside
/// `inner` must be left exactly as they were.
#[test]
fn filter_leaves_the_margin_untouched() {
    let mut area = region(8, 8, (2, 2, 6, 6), |x, y| {
        let value = if (x + y) % 2 == 0 { 0 } else { 240 };
        [value, value, value, 255]
    });
    let before = area.data.clone();

    filter_pixels(DrawFilter::Blur(1), &mut area);

    for y in 0..8 {
        for x in 0..8 {
            let inside = (2..6).contains(&x) && (2..6).contains(&y);
            let offset = (y * 8 + x) * 4;
            if inside {
                assert_ne!(
                    area.data[offset..offset + 4],
                    before[offset..offset + 4],
                    "blur left the inner pixel at ({x}, {y}) unchanged"
                );
            } else {
                assert_eq!(
                    area.data[offset..offset + 4],
                    before[offset..offset + 4],
                    "blur modified the margin pixel at ({x}, {y})"
                );
            }
        }
    }
}

/// Blur has to sample pixels just outside the inner rectangle.
#[test]
fn blur_samples_beyond_the_inner_rectangle() {
    let mut area = region(6, 6, (1, 3, 5, 5), |_, y| {
        if y == 2 {
            [240, 240, 240, 255]
        } else {
            [0, 0, 0, 255]
        }
    });
    filter_pixels(DrawFilter::Blur(2), &mut area);
    assert!(
        pixel_at(&area, 3, 3)[0] > 0,
        "blur ignored the row outside inner"
    );
}

/// Pixelate averages whole blocks inside the inner rectangle.
#[test]
fn pixelate_averages_blocks() {
    let mut area = region(4, 4, (0, 0, 4, 4), |x, _| {
        if x < 2 {
            [0, 0, 0, 255]
        } else {
            [200, 200, 200, 255]
        }
    });
    filter_pixels(DrawFilter::Pixelate(2), &mut area);

    assert_eq!(pixel_at(&area, 0, 0)[0], 0);
    assert_eq!(pixel_at(&area, 0, 3)[0], 0);
    assert_eq!(pixel_at(&area, 3, 0)[0], 200);
    assert_eq!(pixel_at(&area, 2, 2)[0], 200);
}

#[test]
fn oversized_and_empty_images_are_rejected() {
    assert!(canvas_size_error(0, 480).is_some());
    assert!(canvas_size_error(640, 0).is_some());
    assert!(canvas_size_error(-1, 480).is_some());
    assert!(canvas_size_error(MAX_CANVAS_SIDE + 1, 480).is_some());
    assert!(canvas_size_error(640, MAX_CANVAS_SIDE + 1).is_some());

    assert!(canvas_size_error(1, 1).is_none());
    assert!(canvas_size_error(640, 480).is_none());
    assert!(canvas_size_error(MAX_CANVAS_SIDE, MAX_CANVAS_SIDE).is_none());
}

#[test]
fn cropped_png_overflow_safety() {
    let mut surface = make_surface(8, 8, |_, _| [10, 20, 30, 255]);
    assert!(
        encode_cropped_png(
            Some(&mut surface),
            None,
            (0., 0., (MAX_CANVAS_SIDE + 10) as f64, 100.),
        )
        .is_none()
    );
    assert!(encode_cropped_png(Some(&mut surface), None, (0., 0., f64::INFINITY, 100.)).is_none());

    let png = encode_cropped_png(Some(&mut surface), None, (1., 1., 5., 5.)).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn paste_pixbuf_undo_order_and_rgb_handling() {
    let mut surface = make_surface(8, 8, |_, _| [10, 20, 30, 255]);
    let mut history = UndoHistory::default();
    history.reset();

    let rgb_bytes = glib::Bytes::from_owned([200u8, 100, 50].repeat(4 * 4));
    let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
        &rgb_bytes,
        gdk_pixbuf::Colorspace::Rgb,
        false,
        8,
        4,
        4,
        4 * 3,
    );

    let (tx, ty, scaled) = prepare_paste_pixbuf(&pixbuf, 8., 8., Some((2., 2., 6., 6.)))
        .unwrap()
        .unwrap();
    assert_eq!((tx, ty), (2, 2));

    let snap = UndoSnapshot::capture(
        &mut surface,
        Dirty::Rect(
            tx as f64,
            ty as f64,
            (tx + scaled.width()) as f64,
            (ty + scaled.height()) as f64,
        ),
    );
    history.push(UndoPixels::Snapshot(snap), None);
    assert!(paste_pixbuf_onto_surface(&mut surface, &scaled, tx, ty));

    assert_eq!(read_surface_pixel(&mut surface, 3, 3), [50, 100, 200, 255]);
    assert_eq!(read_surface_pixel(&mut surface, 0, 0), [10, 20, 30, 255]);

    let mut slot = Some(surface);
    assert!(matches!(history.undo(&mut slot), UndoOutcome::Applied { .. }));
    let mut surface = slot.unwrap();
    assert_eq!(read_surface_pixel(&mut surface, 3, 3), [10, 20, 30, 255]);
    assert!(!history.is_changed());
}

#[test]
fn flood_fill_scanline_and_selection_bounds() {
    let width = 8usize;
    let height = 8usize;
    let stride = width * 4;
    let mut data = vec![0u8; width * height * 4];
    for chunk in data.as_chunks_mut::<4>().0 {
        chunk.copy_from_slice(&[255, 255, 255, 255]);
    }
    let changed = flood_fill(
        &mut data,
        width,
        height,
        stride,
        3,
        3,
        [0, 0, 255, 255],
        Some((2, 2, 6, 6)),
    );
    assert!(changed);

    for y in 0..height {
        for x in 0..width {
            let off = y * stride + x * 4;
            let px = &data[off..off + 4];
            if (2..6).contains(&x) && (2..6).contains(&y) {
                assert_eq!(px, &[0, 0, 255, 255]);
            } else {
                assert_eq!(px, &[255, 255, 255, 255]);
            }
        }
    }

    assert!(!flood_fill(
        &mut data,
        width,
        height,
        stride,
        3,
        3,
        [0, 0, 255, 255],
        Some((2, 2, 6, 6)),
    ));
    assert!(!flood_fill(
        &mut data,
        width,
        height,
        stride,
        0,
        0,
        [0, 255, 0, 255],
        Some((2, 2, 6, 6)),
    ));
}

#[test]
fn undo_snapshot_capture_uses_floor_and_ceil_and_skips_transparent_alloc() {
    let mut surface = make_surface(6, 6, |x, y| {
        if x == 3 && y == 3 {
            [10, 20, 30, 255]
        } else {
            [0, 0, 0, 0]
        }
    });

    let snap = UndoSnapshot::capture(&mut surface, Dirty::Rect(1.8, 1.8, 3.2, 3.2));
    assert_eq!(snap.x0, 1);
    assert_eq!(snap.y0, 1);
    assert_eq!(snap.width, 3);
    assert_eq!(snap.height, 3);
    assert!(snap.data.is_some());

    let transparent_snap = UndoSnapshot::capture(&mut surface, Dirty::Rect(0.2, 0.2, 2.8, 2.8));
    assert_eq!(transparent_snap.width, 3);
    assert_eq!(transparent_snap.height, 3);
    assert!(transparent_snap.data.is_none());
}

#[test]
fn arrow_shape_dirty_covers_full_arrowhead_and_stroke() {
    let Dirty::Rect(x0, y0, x1, y1) = shape_dirty(DrawTool::Arrow, 10., (50., 50.), (100., 50.))
    else {
        panic!("expected Dirty::Rect");
    };
    assert!((x0 - 3.).abs() < 1e-6);
    assert!((y0 - 3.).abs() < 1e-6);
    assert!((x1 - 147.).abs() < 1e-6);
    assert!((y1 - 97.).abs() < 1e-6);
}

#[test]
fn crop_rotate_flip_and_full_undo_redo() {
    let mut surface = make_surface(4, 2, |x, y| [x as u8 * 10, y as u8 * 50, 100, 255]);
    let mut history = UndoHistory::default();
    history.reset();

    let full = UndoPixels::capture_full(&mut surface).unwrap();
    let cropped = crop_surface(&mut surface, (1., 0., 3., 2.)).unwrap();
    assert_eq!((cropped.width(), cropped.height()), (2, 2));
    history.push(full, Some((Some((1., 0., 3., 2.)), None)));
    let mut slot = Some(cropped);
    assert_eq!(
        read_surface_pixel(slot.as_mut().unwrap(), 0, 0),
        [10, 0, 100, 255]
    );

    let full = UndoPixels::capture_full(slot.as_mut().unwrap()).unwrap();
    let rotated = rotate_surface_90(slot.as_mut().unwrap(), true).unwrap();
    assert_eq!((rotated.width(), rotated.height()), (2, 2));
    history.push(full, None);
    slot = Some(rotated);
    assert_eq!(
        read_surface_pixel(slot.as_mut().unwrap(), 1, 0),
        [10, 0, 100, 255]
    );

    let full = UndoPixels::capture_full(slot.as_mut().unwrap()).unwrap();
    assert!(flip_surface_horizontal(slot.as_mut().unwrap()));
    history.push(full, None);
    assert_eq!(
        read_surface_pixel(slot.as_mut().unwrap(), 0, 0),
        [10, 0, 100, 255]
    );

    let full = UndoPixels::capture_full(slot.as_mut().unwrap()).unwrap();
    assert!(flip_surface_vertical(slot.as_mut().unwrap()));
    history.push(full, None);
    assert_eq!(
        read_surface_pixel(slot.as_mut().unwrap(), 0, 1),
        [10, 0, 100, 255]
    );

    for _ in 0..4 {
        assert!(matches!(history.undo(&mut slot), UndoOutcome::Applied { .. }));
    }
    assert!(!history.is_changed());
    let orig = slot.as_mut().unwrap();
    assert_eq!((orig.width(), orig.height()), (4, 2));
    assert_eq!(read_surface_pixel(orig, 3, 1), [30, 50, 100, 255]);

    for _ in 0..4 {
        assert!(matches!(history.redo(&mut slot), UndoOutcome::Applied { .. }));
    }
    assert!(history.is_changed());
    let final_surf = slot.as_mut().unwrap();
    assert_eq!((final_surf.width(), final_surf.height()), (2, 2));
    assert_eq!(read_surface_pixel(final_surf, 0, 1), [10, 0, 100, 255]);
}

fn flush_gtk_events() {
    let ctx = glib::MainContext::default();
    for _ in 0..50 {
        if !ctx.iteration(false) {
            break;
        }
    }
}

#[test]
fn live_draw_canvas_text_apply_and_all_tools_no_crash() {
    if gtk::init().is_err() || adw::init().is_err() {
        return;
    }
    // Widget tests bypass `main`, so the bundled GResource (stylesheets, `.ui`
    // files and the app's own symbolic icons) has to be registered here too.
    // Without the icon resource path every `loupe-*-symbolic` image resolves to
    // the `image-missing` placeholder, which reports `G_MININT` baselines and
    // aborts the process under `G_DEBUG=fatal-warnings`.
    crate::register_resources();
    crate::register_icon_resource_path();
    // The Edit Studio icons live inside the GResource, not in an installed icon
    // theme. If that path is not registered they all degrade to the
    // `image-missing` placeholder.
    assert!(
        gtk::IconTheme::for_display(&gdk::Display::default().expect("display"))
            .has_icon("loupe-histogram-symbolic"),
        "bundled symbolic icons must resolve from the GResource"
    );

    let props_view = glib::Object::new::<crate::widgets::LpPropertiesView>();
    props_view.set_image(None::<&crate::widgets::LpImage>);
    let img_view = glib::Object::new::<crate::widgets::LpImageView>();
    assert!(img_view.current_index_and_total().is_none());

    let window = gtk::Window::new();
    window.set_default_size(400, 300);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(200, 150, |_, _| [255, 255, 255, 255])));
    assert!(canvas.has_original_surface());
    canvas.queue_draw();
    flush_gtk_events();

    // 1. Test live on-canvas WYSIWYG Text Tool.
    let text_events: std::rc::Rc<RefCell<Vec<bool>>> = std::rc::Rc::new(RefCell::new(Vec::new()));
    let events_clone = text_events.clone();
    canvas.connect_local("text-editing-changed", false, move |values| {
        let active = values[1].get::<bool>().expect("bool param");
        events_clone.borrow_mut().push(active);
        None
    });

    canvas.set_tool(DrawTool::Text);
    canvas.begin_text_at(50., 40.);
    flush_gtk_events();
    assert!(canvas.is_text_editing());
    assert!(canvas.has_active_text_popover());
    assert_eq!(canvas.active_text_position(), Some((50., 40.)));
    assert_eq!(*text_events.borrow(), vec![true]);

    canvas.allocate(420, 320, -1, None);
    flush_gtk_events();

    canvas.set_active_text_content("Xin chào Tiếng Việt!");
    canvas.set_active_text_style("Sans", 20.0, true, false, true);
    assert_eq!(
        canvas.active_text_style(),
        ("Sans".to_string(), 20.0, true, false, true)
    );
    canvas.set_color(gdk::RGBA::new(0.1, 0.2, 0.8, 1.0));

    let before_pos = canvas.active_text_position().unwrap();
    canvas.imp().handle_drag_begin(150., 120.);
    canvas.imp().handle_drag_update(20., 15., false);
    canvas.imp().handle_drag_end(20., 15., false);
    assert_ne!(canvas.active_text_position(), Some(before_pos));

    let active_snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&active_snap);
    let _ = active_snap.to_node();
    assert!(canvas.is_text_editing());

    assert!(canvas.commit_active_text());
    flush_gtk_events();
    assert!(!canvas.is_text_editing());
    assert!(!canvas.has_active_text_popover());
    assert!(canvas.has_changes());
    assert!(canvas.can_undo());
    assert!(canvas.first_child().is_none());
    assert_eq!(*text_events.borrow(), vec![true, false]);

    canvas.begin_text_at(20., 20.);
    canvas.set_active_text_content("Auto-commit on switch");
    canvas.set_tool(DrawTool::Brush);
    flush_gtk_events();
    assert!(!canvas.is_text_editing());

    canvas.set_tool(DrawTool::Text);
    canvas.begin_text_at(30., 30.);
    canvas.set_active_text_content("Cancelled text");
    canvas.cancel_active_text();
    flush_gtk_events();
    assert!(!canvas.is_text_editing());

    canvas.undo();
    canvas.undo();
    assert!(!canvas.has_changes());

    // 2. Exercise Select + Paint/Highlight/Shapes/Move/Bucket/Picker + new WS-4 tool variants safely.
    canvas.set_tool(DrawTool::Select);
    canvas.imp().handle_drag_begin(10., 10.);
    canvas.imp().handle_drag_update(120., 100., true);
    canvas.imp().handle_drag_end(120., 100., true);
    assert!(canvas.has_selection());

    for tool in [
        DrawTool::Pencil,
        DrawTool::Brush,
        DrawTool::Eraser,
        DrawTool::Highlight,
    ] {
        canvas.set_tool(tool);
        assert!(canvas.has_selection(), "selection lost switching to {tool:?}");
        canvas.imp().handle_drag_begin(120., 100.);
        canvas.imp().handle_drag_update(40., 30., false);
        canvas.imp().handle_drag_end(40., 30., false);
    }

    canvas.set_fill_shape(true);
    for tool in [
        DrawTool::Line,
        DrawTool::Arrow,
        DrawTool::Rectangle,
        DrawTool::RoundedRectangle,
        DrawTool::Ellipse,
    ] {
        canvas.set_tool(tool);
        canvas.imp().handle_drag_begin(110., 90.);
        canvas.imp().handle_drag_update(60., 40., true);
        canvas.imp().handle_drag_end(60., 40., true);
    }

    // New tool variants must handle clicks/drags safely without panics.
    for tool in [
        DrawTool::Crop,
        DrawTool::Redact,
        DrawTool::Clone,
        DrawTool::Callout,
    ] {
        canvas.set_tool(tool);
        canvas.imp().handle_drag_begin(110., 90.);
        canvas.imp().handle_drag_update(10., 10., false);
        canvas.imp().handle_drag_end(10., 10., false);
        canvas.imp().handle_click(110., 90.);
    }

    let before_move_undo = canvas.can_undo();
    canvas.set_tool(DrawTool::Move);
    canvas.imp().handle_drag_begin(130., 110.);
    canvas.imp().handle_drag_update(20., 15., false);
    canvas.imp().cancel_primary_drag();
    assert_eq!(canvas.can_undo(), before_move_undo);

    canvas.imp().handle_drag_begin(130., 110.);
    canvas.imp().handle_drag_update(20., 15., false);
    canvas.imp().handle_drag_end(20., 15., false);

    canvas.set_tool(DrawTool::Bucket);
    canvas.imp().handle_click(130., 110.);
    canvas.set_tool(DrawTool::Picker);
    canvas.imp().handle_click(130., 110.);

    assert!(canvas.fill_selection(gdk::RGBA::BLUE));
    assert!(canvas.delete_selection());
    assert!(canvas.copy_selection().is_some());
    assert!(canvas.rotate_90(true));
    assert!(canvas.flip_horizontal());
    assert!(canvas.flip_vertical());
    assert!(canvas.crop_to_selection());
    let tex = canvas.cropped_texture().expect("cropped_texture");
    let provider = gdk::ContentProvider::for_value(&tex.to_value());
    let serialized = provider.formats().union_serialize_mime_types();
    assert!(serialized.contain_mime_type("image/png"));
    assert!(serialized.contain_mime_type("image/jpeg"));
    assert!(serialized.contain_mime_type("image/bmp"));
    assert!(canvas.clipboard().set_content(Some(&provider)).is_ok());
    assert!(canvas.clipboard().formats().contain_mime_type("image/png"));
    assert!(canvas.paste_texture(&tex));

    let snapshot = gtk::Snapshot::new();
    canvas.imp().snapshot(&snapshot);
    let _ = snapshot.to_node();

    while canvas.can_undo() {
        canvas.undo();
    }
    assert!(!canvas.has_changes());
    assert_eq!(canvas.canvas_dimensions(), Some((200, 150)));

    // Eraser outside active selection must be a clean no-op (no phantom undo).
    canvas.imp().selection.replace(Some((100., 80., 160., 130.)));
    canvas.set_tool(DrawTool::Eraser);
    assert!(!canvas.has_changes());
    canvas.imp().handle_drag_begin(5., 5.);
    canvas.imp().handle_drag_update(15., 15., false);
    canvas.imp().handle_drag_end(10., 10., false);
    assert!(!canvas.has_changes());
    assert!(!canvas.can_undo());

    // Exercise all 8 filters on live canvas.
    assert!(canvas.apply_filter(DrawFilter::Blur(2)));
    assert!(canvas.apply_filter(DrawFilter::Sharpen(0.5)));
    assert!(canvas.apply_filter(DrawFilter::Pixelate(4)));
    assert!(canvas.apply_filter(DrawFilter::Grayscale));
    assert!(canvas.apply_filter(DrawFilter::Invert));
    assert!(canvas.apply_filter(DrawFilter::Brightness(0.1)));
    assert!(canvas.apply_filter(DrawFilter::Contrast(0.1)));
    assert!(canvas.apply_filter(DrawFilter::Saturation(0.1)));
    while canvas.can_undo() {
        canvas.undo();
    }
    assert!(!canvas.has_changes());

    // 3. Open active text, drag to reposition (must not steal focus), and destroy window cleanly.
    let focus_sentinel = gtk::Entry::new();
    window.set_child(None::<&gtk::Widget>);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.append(&focus_sentinel);
    vbox.append(&canvas);
    window.set_child(Some(&vbox));
    focus_sentinel.grab_focus();
    canvas.set_tool(DrawTool::Text);
    canvas.begin_text_at(50., 50.);
    canvas.set_active_text_content("Cleanup on destroy");
    canvas.imp().handle_drag_begin(55., 55.);
    canvas.imp().handle_drag_update(75., 75., false);
    canvas.imp().handle_drag_end(20., 20., false);
    assert!(
        !canvas.has_focus(),
        "dragging active text must not steal focus from the text editor"
    );
    flush_gtk_events();
    window.close();
    window.destroy();
    flush_gtk_events();
    run_sparse_tile_stroke_overlay_and_eraser_drag_check();
    run_live_canvas_layers_compare_guides_and_large_gpu_snapshot();
    run_live_studio_tools_and_rich_text_callout_redact_clone_select();
    run_live_studio_adjustments_layers_crop_resize_layout_collage();
    run_live_gtk4_widgets_fatal_warnings_clean();
    run_pending_live_adjustments_export_check();
    run_drop_preview_contract_check();
    run_live_move_hand_and_transform_tests();
    crate::widgets::edit_window::tests::run_live_edit_window_tests();
}

#[test]
fn overlapping_move_pair_undo_redo() {
    let mut surface = make_surface(8, 4, |x, y| {
        [((x + 1) * 20) as u8, ((y + 1) * 30) as u8, 42, 255]
    });
    let initial: Vec<[u8; 4]> = (0..4)
        .flat_map(|y| (0..8).map(move |x| (x, y)))
        .map(|(x, y)| read_surface_pixel(&mut surface, x, y))
        .collect();

    let mut history = UndoHistory::default();
    history.reset();

    let src_undo = UndoSnapshot::capture(&mut surface, Dirty::Rect(1., 0., 4., 3.));
    let float_surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 3, 3).unwrap();
    {
        let cr_f = cairo::Context::new(&float_surf).unwrap();
        let _ = cr_f.set_source_surface(&surface, -1., 0.);
        let _ = cr_f.paint();
        let cr_m = cairo::Context::new(&surface).unwrap();
        cr_m.rectangle(1., 0., 3., 3.);
        cr_m.set_operator(cairo::Operator::Clear);
        let _ = cr_m.fill();
    }
    let dst_undo = UndoSnapshot::capture(&mut surface, Dirty::Rect(2., 1., 5., 4.));
    {
        let cr_m = cairo::Context::new(&surface).unwrap();
        let _ = cr_m.set_source_surface(&float_surf, 2., 1.);
        let _ = cr_m.paint();
    }
    let moved: Vec<[u8; 4]> = (0..4)
        .flat_map(|y| (0..8).map(move |x| (x, y)))
        .map(|(x, y)| read_surface_pixel(&mut surface, x, y))
        .collect();

    history.push(
        UndoPixels::MovePair {
            src: src_undo,
            dst: dst_undo,
        },
        Some((Some((1., 0., 4., 3.)), Some((2., 1., 5., 4.)))),
    );

    let mut slot = Some(surface);
    assert!(matches!(
        history.undo(&mut slot),
        UndoOutcome::Applied {
            dimensions_changed: false,
            new_selection: Some(Some((1.0, 0.0, 4.0, 3.0))),
        }
    ));
    assert!(!history.is_changed());
    for y in 0..4 {
        for x in 0..8 {
            assert_eq!(
                read_surface_pixel(slot.as_mut().unwrap(), x, y),
                initial[(y * 8 + x) as usize],
                "undo mismatch at ({x}, {y})"
            );
        }
    }

    assert!(matches!(
        history.redo(&mut slot),
        UndoOutcome::Applied {
            dimensions_changed: false,
            new_selection: Some(Some((2.0, 1.0, 5.0, 4.0))),
        }
    ));
    assert!(history.is_changed());
    for y in 0..4 {
        for x in 0..8 {
            assert_eq!(
                read_surface_pixel(slot.as_mut().unwrap(), x, y),
                moved[(y * 8 + x) as usize],
                "redo mismatch at ({x}, {y})"
            );
        }
    }

    assert!(matches!(history.undo(&mut slot), UndoOutcome::Applied { .. }));
    for y in 0..4 {
        for x in 0..8 {
            assert_eq!(
                read_surface_pixel(slot.as_mut().unwrap(), x, y),
                initial[(y * 8 + x) as usize],
                "second undo mismatch at ({x}, {y})"
            );
        }
    }
}

#[test]
fn zero_byte_transform_undo_redo() {
    let mut surface = make_surface(5, 3, |x, y| [(x * 40) as u8, (y * 70) as u8, 123, 255]);
    let initial: Vec<[u8; 4]> = (0..3)
        .flat_map(|y| (0..5).map(move |x| (x, y)))
        .map(|(x, y)| read_surface_pixel(&mut surface, x, y))
        .collect();

    let flip_h = UndoPixels::FlipH;
    let flip_v = UndoPixels::FlipV;
    let rot = UndoPixels::Rotate90 { clockwise: false };
    assert_eq!(flip_h.byte_len(), 0);
    assert_eq!(flip_v.byte_len(), 0);
    assert_eq!(rot.byte_len(), 0);

    let mut history = UndoHistory::default();
    history.reset();

    let rotated = rotate_surface_90(&mut surface, true).unwrap();
    assert_eq!((rotated.width(), rotated.height()), (3, 5));
    history.push(UndoPixels::Rotate90 { clockwise: false }, None);
    let mut slot = Some(rotated);

    assert!(flip_surface_horizontal(slot.as_mut().unwrap()));
    history.push(UndoPixels::FlipH, None);

    assert!(flip_surface_vertical(slot.as_mut().unwrap()));
    history.push(UndoPixels::FlipV, None);

    let final_pixels: Vec<[u8; 4]> = (0..5)
        .flat_map(|y| (0..3).map(move |x| (x, y)))
        .map(|(x, y)| read_surface_pixel(slot.as_mut().unwrap(), x, y))
        .collect();

    assert!(matches!(
        history.undo(&mut slot),
        UndoOutcome::Applied {
            dimensions_changed: false,
            ..
        }
    ));
    assert!(matches!(
        history.undo(&mut slot),
        UndoOutcome::Applied {
            dimensions_changed: false,
            ..
        }
    ));
    assert!(matches!(
        history.undo(&mut slot),
        UndoOutcome::Applied {
            dimensions_changed: true,
            ..
        }
    ));
    assert!(!history.is_changed());
    let surf = slot.as_mut().unwrap();
    assert_eq!((surf.width(), surf.height()), (5, 3));
    for y in 0..3 {
        for x in 0..5 {
            assert_eq!(
                read_surface_pixel(surf, x, y),
                initial[(y * 5 + x) as usize]
            );
        }
    }

    assert!(matches!(
        history.redo(&mut slot),
        UndoOutcome::Applied {
            dimensions_changed: true,
            ..
        }
    ));
    assert!(matches!(history.redo(&mut slot), UndoOutcome::Applied { .. }));
    assert!(matches!(history.redo(&mut slot), UndoOutcome::Applied { .. }));
    let surf = slot.as_mut().unwrap();
    assert_eq!((surf.width(), surf.height()), (3, 5));
    for y in 0..5 {
        for x in 0..3 {
            assert_eq!(
                read_surface_pixel(surf, x, y),
                final_pixels[(y * 3 + x) as usize]
            );
        }
    }
}

#[test]
fn strip_blur_and_rolling_sharpen_correctness() {
    let w = 16usize;
    let h = 540usize;
    let mut area = region(w, h, (2, 10, 14, 530), |x, y| {
        let a = if (x + y) % 5 == 0 { 128 } else { 255 };
        let r = (((x * 37 + y * 13) % 256) as u16 * a as u16 / 255) as u8;
        let g = (((x * 19 + y * 41) % 256) as u16 * a as u16 / 255) as u8;
        let b = (((x * 53 + y * 7) % 256) as u16 * a as u16 / 255) as u8;
        [b, g, r, a]
    });

    let mut blur_area = ImageRegion {
        left: 0,
        top: 0,
        width: w,
        height: h,
        inner: area.inner,
        data: area.data.clone(),
    };
    filter_pixels(DrawFilter::Blur(8), &mut blur_area);

    for y in 0..h {
        for x in 0..w {
            let p = pixel_at(&blur_area, x, y);
            assert!(
                p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3],
                "at ({x},{y}): {p:?}"
            );
        }
    }

    let orig = area.data.clone();
    filter_pixels(DrawFilter::Sharpen(0.75), &mut area);
    let stride = w * 4;
    for y in 10usize..530 {
        for x in 2usize..14 {
            let mut sums = [0u32; 3];
            let mut samples = 0u32;
            for sy in y.saturating_sub(1)..(y + 2).min(h) {
                for sx in x.saturating_sub(1)..(x + 2).min(w) {
                    let off = sy * stride + sx * 4;
                    for c in 0..3 {
                        sums[c] += orig[off + c] as u32;
                    }
                    samples += 1;
                }
            }
            let off = y * stride + x * 4;
            let alpha = orig[off + 3] as f64;
            let samples = samples as f64;
            for c in 0..3 {
                let blurred = sums[c] as f64 / samples;
                let val = orig[off + c] as f64;
                let expected = (val + (val - blurred) * 0.75).clamp(0., alpha) as u8;
                assert_eq!(
                    area.data[off + c], expected,
                    "sharpen mismatch at ({x},{y})[{c}]"
                );
            }
        }
    }
}

fn run_sparse_tile_stroke_overlay_and_eraser_drag_check() {
    let window = gtk::Window::new();
    window.set_default_size(600, 400);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    // 600x400 canvas (> 512x512 display tile) so strokes touch sparse tiles only.
    assert!(canvas.load_surface(make_surface(600, 400, |_, _| [255, 255, 255, 255])));
    canvas.allocate(600, 400, -1, None);
    let snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&snap);
    let _ = snap.to_node();
    assert!(canvas.imp().display_cache.borrow().has_cached_tiles());
    assert!(!canvas.imp().display_cache.borrow().any_dirty());

    // Highlight drag: uses StrokeTileOverlay without dirtying TiledDisplayCache during drag.
    canvas.set_tool(DrawTool::Highlight);
    canvas.set_color(gdk::RGBA::new(1.0, 0.0, 0.0, 1.0));
    canvas.imp().handle_drag_begin(50., 50.);
    assert!(canvas.imp().stroke_tiles.borrow().is_some());
    assert!(!canvas.imp().display_cache.borrow().any_dirty());
    canvas.imp().handle_drag_update(250., 250., false);
    let active_snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&active_snap);
    let _ = active_snap.to_node();
    assert!(
        canvas
            .imp()
            .stroke_tiles
            .borrow()
            .as_ref()
            .unwrap()
            .tiles
            .len()
            <= 4
    );
    canvas.imp().handle_drag_end(250., 250., false);
    assert!(canvas.imp().stroke_tiles.borrow().is_none());
    assert!(canvas.has_changes());
    assert!(canvas.can_undo());

    // Undo highlight cleanly.
    canvas.undo();
    assert!(!canvas.has_changes());

    // Eraser drag: marks only touched display tiles dirty, rebuilds cleanly in snapshot().
    canvas.set_tool(DrawTool::Eraser);
    canvas.imp().handle_drag_begin(100., 100.);
    assert!(canvas.imp().display_cache.borrow().any_dirty());
    let eraser_snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&eraser_snap);
    let _ = eraser_snap.to_node();
    assert!(!canvas.imp().display_cache.borrow().any_dirty());
    canvas.imp().handle_drag_end(40., 40., false);
    let final_snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&final_snap);
    let _ = final_snap.to_node();
    assert!(canvas.imp().display_cache.borrow().has_cached_tiles());
    assert!(!canvas.imp().display_cache.borrow().any_dirty());

    window.close();
    window.destroy();
    flush_gtk_events();
}

// =============================================================================
// WS-4 New Tests: LayerStack, BlendMode, TiledDisplayCache, Tile-deduped Undo,
// CompareMode, GuideOverlay, and Config/Placeholder types.
// =============================================================================

#[test]
fn layer_stack_single_layer_fast_path_and_blend_modes() {
    let base = make_surface(4, 4, |_, _| [100, 150, 200, 255]);
    let mut stack = LayerStack::from_surface(base, "Background");

    // Fast path is active for 1 visible normal opaque layer at (0,0).
    assert!(stack.composited_single_layer().is_some());

    // Opacity < 1.0 disables single-layer fast path.
    assert!(stack.set_layer_opacity(0, 0.5));
    assert!(stack.composited_single_layer().is_none());
    assert!(stack.set_layer_opacity(0, 1.0));
    assert!(stack.composited_single_layer().is_some());

    // Add second layer with Multiply blend mode.
    let top_idx = stack.add_empty_layer(Some("Multiply".into())).unwrap();
    assert_eq!(top_idx, 1);
    assert!(stack.composited_single_layer().is_none());

    // Fill top layer with [128, 255, 128, 255] (BGRA).
    {
        let surf = stack.active_surface_mut().unwrap();
        let stride = surf.stride() as usize;
        let mut data = surf.data().unwrap();
        for y in 0..4usize {
            for x in 0..4usize {
                let off = y * stride + x * 4;
                data[off..off + 4].copy_from_slice(&[128, 255, 128, 255]);
            }
        }
    }

    // Test every BlendMode produces valid premultiplied BGRA output and exact math.
    for (mode, expected_b, expected_g, expected_r) in [
        (BlendMode::Multiply, 50, 150, 100), // 100*128/255≈50, 150*1=150, 200*128/255≈100
        (BlendMode::Darken, 100, 150, 128),
        (BlendMode::Lighten, 128, 255, 200),
        (BlendMode::Normal, 128, 255, 128),
    ] {
        assert!(stack.set_layer_blend_mode(1, mode));
        let mut out = [0u8; 4 * 4 * 4];
        assert!(stack.composite_into_bgra(0, 0, 4, 4, &mut out, 16));
        assert!(
            out[0].abs_diff(expected_b) <= 1
                && out[1].abs_diff(expected_g) <= 1
                && out[2].abs_diff(expected_r) <= 1
                && out[3] == 255,
            "{mode:?} composite mismatch: got {:?}, expected [{expected_b}, {expected_g}, {expected_r}, 255]",
            &out[0..4]
        );
    }

    // Screen and Overlay must also respect premultiplied invariant.
    for mode in [BlendMode::Screen, BlendMode::Overlay] {
        assert!(stack.set_layer_blend_mode(1, mode));
        let mut out = [0u8; 4 * 4 * 4];
        assert!(stack.composite_into_bgra(0, 0, 4, 4, &mut out, 16));
        assert_eq!(out[3], 255);
        assert!(out[0] <= out[3] && out[1] <= out[3] && out[2] <= out[3]);
    }

    // Reorder, duplicate, merge down, flatten.
    assert!(stack.move_layer_down(1));
    assert_eq!(stack.active_index, 0);
    assert!(stack.move_layer_up(0));
    assert_eq!(stack.active_index, 1);
    assert!(stack.rename_layer(1, "Renamed".into()));
    assert_eq!(stack.layer_summaries()[1].name, "Renamed");
    assert!(stack.duplicate_active_layer().is_some());
    assert_eq!(stack.layers.len(), 3);
    assert!(stack.remove_active_layer());
    assert_eq!(stack.layers.len(), 2);
    assert!(stack.merge_down(1));
    assert_eq!(stack.layers.len(), 1);
    assert!(!stack.remove_active_layer());
    assert!(stack.add_empty_layer(None).is_some());
    assert!(stack.flatten_layers());
    assert_eq!(stack.layers.len(), 1);
    assert!(stack.composited_single_layer().is_some());
}

#[test]
fn tiled_display_cache_partial_invalidation_and_culling() {
    let mut cache = TiledDisplayCache::new(1200, 900);
    assert_eq!(cache.tile_size, 512);
    assert_eq!(cache.cols, 3);
    assert_eq!(cache.rows, 2);
    assert_eq!(cache.tiles.len(), 6);
    assert!(cache.any_dirty());

    let mut stack = LayerStack::from_surface(
        make_surface(1200, 900, |_, _| [40, 80, 120, 255]),
        "Bg",
    );

    // Viewport covering only top-left tile (0,0).
    let range = cache.visible_tile_range(10.0, 10.0, 300.0, 300.0).unwrap();
    assert_eq!(range, (0, 0, 0, 0));

    // Build tile (0,0) and (2,1) lazily.
    assert!(cache.get_or_build_tile(0, 0, &mut stack).is_some());
    assert!(!cache.dirty[0]);
    assert!(cache.dirty[1]); // untouched tile stays dirty until visible
    assert!(cache.get_or_build_tile(2, 1, &mut stack).is_some());
    assert!(!cache.dirty[5]);

    // Invalidate rect strictly inside tile (0,0) -> tile (2,1) stays clean!
    cache.invalidate_rect(20, 20, 100, 100);
    assert!(cache.dirty[0]);
    assert!(!cache.dirty[5]);

    // Invalidate rect straddling (510, 510) .. (520, 520) -> dirties (0,0), (1,0), (0,1), (1,1), not col 2.
    cache.dirty.fill(false);
    cache.invalidate_rect(510, 510, 10, 10);
    assert!(cache.dirty[0]);
    assert!(cache.dirty[1]);
    assert!(!cache.dirty[2]);
    assert!(cache.dirty[3]);
    assert!(cache.dirty[4]);
    assert!(!cache.dirty[5]);

    // Edge tile dimensions clamp accurately.
    assert_eq!(cache.tile_rect(2, 1), (1024, 512, 176, 388));
}

#[test]
fn tile_deduped_undo_coalesces_identical_and_repeated_tiles() {
    let mut surface = make_surface(600, 300, |_, _| [50, 100, 150, 255]);

    // Capture a full-surface TiledUndoSnapshot: uniform color across 6 tiles should dedup Arc buffers.
    let tiled = TiledUndoSnapshot::capture(&mut surface, Dirty::All);
    // 600x300 = 3 cols x 2 rows = 6 tiles, all 256x256 interior tiles share 1 Arc!
    assert_eq!(tiled.tiles.len(), 6);
    assert!(
        tiled.byte_len() < 600 * 300 * 4,
        "identical 256x256 tiles should deduplicate memory: {}",
        tiled.byte_len()
    );

    // TiledStrokeCapture coalesces repeated segments in the same tile (0,0) into 1 tile entry.
    let mut stroke_cap = TiledStrokeCapture::default();
    for i in 0..20 {
        let p = 10.0 + i as f64 * 2.0;
        stroke_cap.capture_dirty(&mut surface, Dirty::Rect(p, p, p + 4.0, p + 4.0));
    }
    assert_eq!(stroke_cap.tiles.len(), 1);
    let snap = stroke_cap.finish();
    assert_eq!(snap.tiles.len(), 1);
    assert_eq!(snap.tiles[0].tx, 0);
    assert_eq!(snap.tiles[0].ty, 0);

    // Mutate pixel inside tile (0,0) and restore via TiledUndoSnapshot.
    {
        let stride = surface.stride() as usize;
        let mut data = surface.data().unwrap();
        data[10 * stride + 10 * 4..10 * stride + 10 * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
    }
    assert_eq!(read_surface_pixel(&mut surface, 10, 10), [0, 0, 0, 255]);
    assert!(snap.restore_into(&mut surface));
    assert_eq!(
        read_surface_pixel(&mut surface, 10, 10),
        [50, 100, 150, 255]
    );
}

fn run_live_canvas_layers_compare_guides_and_large_gpu_snapshot() {
    let window = gtk::Window::new();
    window.set_default_size(400, 300);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    let layer_events = std::rc::Rc::new(Cell::new(0usize));
    let le_clone = layer_events.clone();
    canvas.connect_local("layers-changed", false, move |_| {
        le_clone.set(le_clone.get() + 1);
        None
    });

    assert!(canvas.load_surface(make_surface(64, 64, |_, _| [200, 200, 200, 255])));
    assert_eq!(canvas.layer_count(), 1);
    assert_eq!(canvas.active_layer_index(), Some(0));

    // Add layer, lock it, verify drawing is blocked while locked, unlock and draw, then undo.
    assert!(canvas.add_empty_layer(Some("Ink".into())));
    assert_eq!(canvas.layer_count(), 2);
    assert_eq!(canvas.active_layer_index(), Some(1));
    assert!(layer_events.get() >= 2);

    assert!(canvas.set_layer_locked(1, true));
    canvas.set_tool(DrawTool::Brush);
    canvas.imp().handle_click(200., 150.);
    let before_unlock = canvas.imp().history.borrow().undo_stack.len();
    assert!(canvas.set_layer_locked(1, false));
    assert_eq!(
        canvas.imp().history.borrow().undo_stack.len(),
        before_unlock + 1
    );

    // Compare modes & split.
    for mode in [
        CompareMode::None,
        CompareMode::VerticalSplit,
        CompareMode::HorizontalSplit,
        CompareMode::HoldOriginal,
    ] {
        canvas.set_compare_mode(mode);
        canvas.set_compare_split(0.35);
        assert_eq!(canvas.compare_mode(), mode);
        assert!((canvas.compare_split() - 0.35).abs() < 1e-6);

        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
    }
    canvas.set_compare_mode(CompareMode::None);

    // Guide overlays.
    canvas.set_grid_spacing(16);
    assert_eq!(canvas.grid_spacing(), 16);
    for guide in [
        GuideOverlay::None,
        GuideOverlay::RuleOfThirds,
        GuideOverlay::GoldenRatio,
        GuideOverlay::Grid,
        GuideOverlay::CenterCross,
    ] {
        canvas.set_guide_overlay(guide);
        assert_eq!(canvas.guide_overlay(), guide);
        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
    }

    // Undo back to clean single-layer state.
    while canvas.can_undo() {
        canvas.undo();
    }
    assert_eq!(canvas.layer_count(), 1);
    assert!(!canvas.has_changes());

    // Large canvas (> 8192px) must render via TiledDisplayCache GPU tiles without CPU fallback.
    let large = cairo::ImageSurface::create(cairo::Format::ARgb32, 9000, 9000).unwrap();
    assert!(canvas.load_surface(large));
    let large_snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&large_snap);
    let _ = large_snap.to_node();
    assert!(canvas.imp().display_cache.borrow().has_cached_tiles());
    assert!(canvas.imp().display_cache.borrow().cols == 18);

    // Verify new placeholder/config types & defaults.
    assert!(Adjustments::default().is_identity());
    assert_eq!(Histogram::default().max_bin, 0);
    assert_eq!(CanvasLayoutConfig::default().anchor, Anchor9::Center);
    assert_eq!(
        CollageConfig::default().template,
        LayoutTemplate::Grid2x2
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

// =============================================================================
// WS-10.1 Comprehensive Tests: Multi-Layer, Cache, Undo, All 18 Tools,
// 13 Adjustments + Proxy, 9 Presets, AutoEnhance, Histogram, Layout Studio,
// 9 Collages, and Live Headless GTK4 Widget Construction under fatal-warnings.
// =============================================================================

#[test]
fn layer_stack_visibility_lock_opacity_and_all_blend_modes() {
    // Base: [80, 120, 200, 255] (BGRA), Top: [160, 200, 100, 255] (BGRA)
    let base = make_surface(4, 4, |_, _| [80, 120, 200, 255]);
    let mut stack = LayerStack::from_surface(base, "Background");
    assert!(stack.composited_single_layer().is_some());
    assert!(stack.is_active_editable());

    // Locking the active layer blocks edits cleanly.
    assert!(stack.set_layer_locked(0, true));
    assert!(!stack.is_active_editable());
    assert!(stack.set_layer_locked(0, false));
    assert!(stack.is_active_editable());

    // Hiding the only layer disables single-layer fast path and composites transparent.
    assert!(stack.set_layer_visible(0, false));
    assert!(stack.composited_single_layer().is_none());
    let mut out = [0u8; 4 * 4 * 4];
    assert!(stack.composite_into_bgra(0, 0, 4, 4, &mut out, 16));
    assert_eq!(&out[0..4], &[0, 0, 0, 0]);
    assert!(stack.set_layer_visible(0, true));
    assert!(stack.composited_single_layer().is_some());

    // Add second layer with offset and test blend modes.
    let top_surf = make_surface(4, 4, |_, _| [160, 200, 100, 255]);
    top_surf.flush();
    stack.paste_surface_as_layer(top_surf, Some("BlendLayer".into()), 0, 0);
    assert_eq!(stack.layers.len(), 2);
    assert_eq!(stack.active_index, 1);

    // Exact Screen & Overlay math alongside Multiply, Darken, Lighten, Normal.
    for mode in [
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::Normal,
    ] {
        assert!(!mode.label().is_empty());
        assert!(stack.set_layer_blend_mode(1, mode));
        assert!(stack.composite_into_bgra(0, 0, 4, 4, &mut out, 16));
        let [b, g, r, a] = [out[0], out[1], out[2], out[3]];
        assert_eq!(a, 255);
        assert!(b <= a && g <= a && r <= a);
        match mode {
            BlendMode::Screen => {
                // Screen(80, 160) = 80+160 - 80*160/255 ≈ 190
                assert!(b.abs_diff(190) <= 2, "Screen B={b}");
                assert!(g.abs_diff(226) <= 2, "Screen G={g}");
                assert!(r.abs_diff(222) <= 2, "Screen R={r}");
            }
            BlendMode::Overlay => {
                // Base B=80 (<128) => 2*80*160/255 ≈ 100; R=200 (>=128) => 255 - 2*55*155/255 ≈ 188
                assert!(b.abs_diff(100) <= 2, "Overlay B={b}");
                assert!(r.abs_diff(188) <= 2, "Overlay R={r}");
            }
            BlendMode::Darken => assert_eq!([b, g, r], [80, 120, 100]),
            BlendMode::Lighten => assert_eq!([b, g, r], [160, 200, 200]),
            _ => {}
        }
    }

    // Opacity 0.5 in Normal mode blends halfway between [80,120,200] and [160,200,100].
    assert!(!stack.set_layer_blend_mode(1, BlendMode::Normal));
    assert!(stack.set_layer_opacity(1, 0.5));
    assert!(stack.composite_into_bgra(0, 0, 4, 4, &mut out, 16));
    assert!(out[0].abs_diff(120) <= 2);
    assert!(out[1].abs_diff(160) <= 2);
    assert!(out[2].abs_diff(150) <= 2);

    // Hidden top layer leaves base untouched.
    assert!(stack.set_layer_visible(1, false));
    assert!(stack.composite_into_bgra(0, 0, 4, 4, &mut out, 16));
    assert_eq!(&out[0..4], &[80, 120, 200, 255]);
    assert!(stack.set_layer_visible(1, true));

    // Reorder, duplicate, merge_down, flatten.
    assert!(stack.duplicate_active_layer().is_some());
    assert_eq!(stack.layers.len(), 3);
    assert!(stack.move_layer_down(2));
    assert_eq!(stack.active_index, 1);
    assert!(stack.move_layer_up(1));
    assert_eq!(stack.active_index, 2);
    assert!(stack.merge_down(2));
    assert_eq!(stack.layers.len(), 2);
    assert!(stack.flatten_layers());
    assert_eq!(stack.layers.len(), 1);
    assert!(stack.composited_single_layer().is_some());
}

#[test]
fn tiled_display_cache_viewport_culling_and_resize() {
    let mut cache = TiledDisplayCache::new(1400, 1100);
    assert_eq!(cache.tile_size, 512);
    assert_eq!((cache.cols, cache.rows), (3, 3));
    assert_eq!(cache.tiles.len(), 9);

    // Out-of-bounds viewports cull to None.
    assert!(cache.visible_tile_range(-500.0, -500.0, -100.0, -100.0).is_none());
    assert!(cache.visible_tile_range(1500.0, 1200.0, 1800.0, 1500.0).is_none());
    assert!(cache.visible_tile_range(0.0, 0.0, 0.0, 100.0).is_none());

    // Viewport spanning col 1..=2 and row 1..=2.
    assert_eq!(
        cache.visible_tile_range(600.0, 600.0, 1300.0, 1050.0),
        Some((1, 1, 2, 2))
    );

    // Partial invalidation + clipped negative coordinates only dirty overlapping tiles.
    cache.dirty.fill(false);
    cache.invalidate_rect(-10, -10, 30, 30);
    assert!(cache.dirty[0]);
    assert!(!cache.dirty[1]);
    assert!(!cache.dirty[4]);

    // ensure_dimensions with new size reallocates grid cleanly.
    cache.ensure_dimensions(1024, 512);
    assert_eq!((cache.cols, cache.rows), (2, 1));
    assert_eq!(cache.tiles.len(), 2);
    assert!(cache.any_dirty());
}

#[test]
fn tile_deduped_undo_adjustments_and_layer_stack_roundtrip() {
    let mut stack = LayerStack::from_surface(
        make_surface(300, 300, |_, _| [40, 80, 120, 255]),
        "Base",
    );
    let mut history = UndoHistory::default();
    history.reset();
    let mut adj = Adjustments::default();
    let mut preset = FilterPreset::Original;

    // 1. Push tiled adjustment undo snapshot.
    let tiled = TiledUndoSnapshot::capture(&mut stack.layers[0].surface, Dirty::All);
    assert_eq!(tiled.tiles.len(), 4); // 300x300 -> 2x2 of 256x256
    let new_adj = FilterPreset::Vivid.adjustments();
    apply_adjustments_inplace(&mut stack.layers[0].surface, &new_adj);
    let adjusted_px = read_surface_pixel(&mut stack.layers[0].surface, 10, 10);
    assert_ne!(adjusted_px, [40, 80, 120, 255]);

    history.push_action(
        UndoAction::UndoAdjustments {
            adjustments: adj,
            preset,
            layer_index: Some(0),
            pixels: Some(tiled),
        },
        None,
    );
    adj = new_adj;
    preset = FilterPreset::Vivid;

    // 2. Push layer stack mutation.
    let snap = stack.clone_stack().unwrap();
    stack.add_empty_layer(Some("Top".into()));
    history.push_action(UndoAction::UndoLayerStack(snap), None);
    assert_eq!(stack.layers.len(), 2);

    let mut stack_slot = Some(stack);
    assert!(matches!(
        history.undo_layers(&mut stack_slot, &mut adj, &mut preset),
        LayerUndoOutcome::Applied {
            layers_changed: true,
            ..
        }
    ));
    assert_eq!(stack_slot.as_ref().unwrap().layers.len(), 1);

    assert!(matches!(
        history.undo_layers(&mut stack_slot, &mut adj, &mut preset),
        LayerUndoOutcome::Applied { .. }
    ));
    assert!(adj.is_identity());
    assert_eq!(preset, FilterPreset::Original);
    assert_eq!(
        read_surface_pixel(&mut stack_slot.as_mut().unwrap().layers[0].surface, 10, 10),
        [40, 80, 120, 255]
    );

    // Redo both actions cleanly.
    assert!(matches!(
        history.redo_layers(&mut stack_slot, &mut adj, &mut preset),
        LayerUndoOutcome::Applied { .. }
    ));
    assert_eq!(preset, FilterPreset::Vivid);
    assert_eq!(
        read_surface_pixel(&mut stack_slot.as_mut().unwrap().layers[0].surface, 10, 10),
        adjusted_px
    );
    assert!(matches!(
        history.redo_layers(&mut stack_slot, &mut adj, &mut preset),
        LayerUndoOutcome::Applied {
            layers_changed: true,
            ..
        }
    ));
    assert_eq!(stack_slot.as_ref().unwrap().layers.len(), 2);
}

#[test]
fn adjustments_all_13_sliders_proxy_and_9_presets() {
    let base = make_surface(32, 32, |x, y| {
        if x == 0 && y == 0 {
            [0, 0, 0, 0] // transparent
        } else if x == 1 && y == 0 {
            [40, 80, 100, 128] // semi-transparent premul
        } else {
            // Varied textured region so sharpness, vignette, grain, saturation all have signal
            let b = (60 + (x * 5) % 90) as u8;
            let g = (100 + (y * 4) % 80) as u8;
            let r = (140 + ((x + y) * 3) % 70) as u8;
            [b, g, r, 255]
        }
    });

    // Verify every single one of the 13 slider parameters alters pixels and preserves invariants.
    let single_sliders: [(&str, Adjustments); 13] = [
        ("exposure", Adjustments { exposure: 0.6, ..Default::default() }),
        ("brightness", Adjustments { brightness: 0.25, ..Default::default() }),
        ("contrast", Adjustments { contrast: 0.4, ..Default::default() }),
        ("saturation", Adjustments { saturation: -1.0, ..Default::default() }),
        ("vibrance", Adjustments { vibrance: 0.8, ..Default::default() }),
        ("temperature", Adjustments { temperature: 0.6, ..Default::default() }),
        ("tint", Adjustments { tint: 0.6, ..Default::default() }),
        ("highlights", Adjustments { highlights: -0.6, ..Default::default() }),
        ("shadows", Adjustments { shadows: 0.6, ..Default::default() }),
        ("sharpness", Adjustments { sharpness: 0.8, ..Default::default() }),
        ("vignette", Adjustments { vignette: 0.9, ..Default::default() }),
        ("grain", Adjustments { grain: 0.7, ..Default::default() }),
        ("sepia", Adjustments { sepia: 0.9, ..Default::default() }),
    ];

    for (name, adj) in single_sliders {
        assert!(!adj.is_identity(), "{name} should not be identity");
        let mut dst = cairo::ImageSurface::create(cairo::Format::ARgb32, 32, 32).unwrap();
        apply_adjustments_to_surface(&base, &mut dst, &adj);
        assert_eq!(
            read_surface_pixel(&mut dst, 0, 0),
            [0, 0, 0, 0],
            "{name} modified alpha==0"
        );
        let semi = read_surface_pixel(&mut dst, 1, 0);
        assert_eq!(semi[3], 128, "{name} changed alpha");
        assert!(
            semi[0] <= semi[3] && semi[1] <= semi[3] && semi[2] <= semi[3],
            "{name} broke premultiplied alpha: {semi:?}"
        );

        let mut any_diff = false;
        for y in 1..32 {
            for x in 1..32 {
                let p = read_surface_pixel(&mut dst, x, y);
                let orig = {
                    let mut b_copy = make_surface(1, 1, |_, _| [0, 0, 0, 0]);
                    let _ = &mut b_copy;
                    let b_val = (60 + (x * 5) % 90) as u8;
                    let g_val = (100 + (y * 4) % 80) as u8;
                    let r_val = (140 + ((x + y) * 3) % 70) as u8;
                    [b_val, g_val, r_val, 255]
                };
                if p != orig {
                    any_diff = true;
                }
            }
        }
        assert!(any_diff, "{name} produced no pixel difference");

        if name == "saturation" {
            let gray = read_surface_pixel(&mut dst, 16, 16);
            assert!(
                gray[0].abs_diff(gray[1]) <= 1 && gray[1].abs_diff(gray[2]) <= 1,
                "saturation -1.0 should desaturate: {gray:?}"
            );
        }
    }

    // Proxy surface downscales >1280px cleanly while preserving <=1280px.
    let large = make_surface(2560, 1600, |_, _| [90, 120, 150, 255]);
    let proxy = create_proxy_surface(&large, 1280).unwrap();
    assert_eq!((proxy.width(), proxy.height()), (1280, 800));
    let small = make_surface(640, 480, |_, _| [90, 120, 150, 255]);
    let proxy_small = create_proxy_surface(&small, 1280).unwrap();
    assert_eq!((proxy_small.width(), proxy_small.height()), (640, 480));

    // All 9 FilterPresets.
    assert_eq!(FilterPreset::ALL.len(), 9);
    for &preset in &FilterPreset::ALL {
        assert!(!preset.label().is_empty());
        let padj = preset.adjustments();
        if preset == FilterPreset::Original {
            assert!(padj.is_identity());
        } else {
            assert!(!padj.is_identity(), "{preset:?} should be non-identity");
        }
        let mut out = cairo::ImageSurface::create(cairo::Format::ARgb32, 32, 32).unwrap();
        apply_adjustments_to_surface(&base, &mut out, &padj);
        let semi = read_surface_pixel(&mut out, 1, 0);
        assert!(semi[0] <= semi[3] && semi[1] <= semi[3] && semi[2] <= semi[3]);
    }
}

#[test]
fn auto_enhance_and_histogram_64_bins_and_cairo_draw() {
    // Dark, low-contrast warm-ish surface -> AutoEnhance should lift exposure/contrast/vibrance.
    let dark_low_contrast = make_surface(32, 32, |x, y| {
        let b = (20 + (x + y) % 15) as u8;
        let g = (35 + (x * 2) % 15) as u8;
        let r = (55 + (y * 2) % 15) as u8;
        [b, g, r, 255]
    });
    let enhanced = auto_enhance_adjustments(&dark_low_contrast);
    assert!(enhanced.exposure > 0.0, "expected exposure > 0, got {}", enhanced.exposure);
    assert!(enhanced.contrast > 0.0, "expected contrast > 0, got {}", enhanced.contrast);
    assert!(enhanced.vibrance > 0.0, "expected vibrance > 0, got {}", enhanced.vibrance);

    let transparent = make_surface(8, 8, |_, _| [0, 0, 0, 0]);
    assert!(auto_enhance_adjustments(&transparent).is_identity());
    assert_eq!(Histogram::from_surface(&transparent).max_bin, 0);

    // Histogram skips alpha==0, unpremultiplies semi-transparent [0, 0, 128, 128] -> R=255 (bin 63).
    let surf = make_surface(4, 4, |x, y| {
        if x == 0 && y == 0 {
            [0, 0, 0, 0]
        } else if x == 1 && y == 0 {
            [0, 0, 128, 128]
        } else {
            [64, 128, 192, 255]
        }
    });
    let hist = Histogram::from_surface(&surf);
    assert_eq!(hist.red.iter().sum::<u32>(), 15);
    assert_eq!(hist.red[63], 1);
    assert_eq!(hist.red[192 >> 2], 14);
    assert_eq!(hist.green[128 >> 2], 14);
    assert_eq!(hist.blue[64 >> 2], 14);
    assert!(hist.max_bin >= 14);

    // Draw histogram via Cairo onto a target surface and verify non-empty drawing.
    let mut plot = make_surface(160, 80, |_, _| [0, 0, 0, 255]);
    {
        let cr = cairo::Context::new(&plot).unwrap();
        hist.draw_cairo(&cr, 160.0, 80.0);
    }
    let mut non_black = 0usize;
    for y in 0..80 {
        for x in 0..160 {
            let px = read_surface_pixel(&mut plot, x, y);
            if px[0] > 0 || px[1] > 0 || px[2] > 0 {
                non_black += 1;
            }
        }
    }
    assert!(non_black > 50, "histogram draw_cairo painted too few pixels: {non_black}");
}

#[test]
fn layout_studio_crop_straighten_resize_frame_and_all_9_collages() {
    // 1. All 8 CropAspect variants.
    assert_eq!(CropAspect::Free.ratio(200, 100), None);
    assert!((CropAspect::Original.ratio(200, 100).unwrap() - 2.0).abs() < 1e-9);
    assert!((CropAspect::Square1x1.ratio(200, 100).unwrap() - 1.0).abs() < 1e-9);
    assert!((CropAspect::Ratio4x3.ratio(200, 100).unwrap() - 4.0 / 3.0).abs() < 1e-9);
    assert!((CropAspect::Ratio16x9.ratio(200, 100).unwrap() - 16.0 / 9.0).abs() < 1e-9);
    assert!((CropAspect::Ratio4x5.ratio(200, 100).unwrap() - 0.8).abs() < 1e-9);
    assert!((CropAspect::Ratio3x2.ratio(200, 100).unwrap() - 1.5).abs() < 1e-9);
    assert!((CropAspect::A4.ratio(200, 100).unwrap() - 210.0 / 297.0).abs() < 1e-9);

    // 2. Straighten -45..+45 inscribed auto-fit produces zero empty corner pixels.
    let src = make_surface(160, 100, |_, _| [180, 120, 60, 255]);
    for &deg in &[-45.0, -18.5, 0.0, 18.5, 45.0] {
        let (rx, ry, rw, rh) = inscribed_straighten_rect(160, 100, deg);
        assert!(rw >= 1 && rh >= 1 && rx >= 0 && ry >= 0);
        let mut out = apply_straighten_and_crop(&src, deg, None, true).unwrap();
        assert_eq!((out.width(), out.height()), (rw, rh));
        assert_eq!(read_surface_pixel(&mut out, 0, 0)[3], 255);
        assert_eq!(read_surface_pixel(&mut out, rw - 1, rh - 1)[3], 255);
    }

    // 3. Lanczos3 resize upscale + downscale.
    let mut up = resize_image_lanczos3(&src, 320, 200).unwrap();
    assert_eq!((up.width(), up.height()), (320, 200));
    assert_eq!(read_surface_pixel(&mut up, 160, 100), [180, 120, 60, 255]);
    let mut down = resize_image_lanczos3(&src, 40, 25).unwrap();
    assert_eq!((down.width(), down.height()), (40, 25));
    assert_eq!(read_surface_pixel(&mut down, 20, 12), [180, 120, 60, 255]);

    // 4. CanvasLayoutConfig across all 9 Anchor9 positions, padding, corner radius, shadow, BlurredPhoto.
    for anchor in [
        Anchor9::TopLeft,
        Anchor9::TopCenter,
        Anchor9::TopRight,
        Anchor9::MiddleLeft,
        Anchor9::Center,
        Anchor9::MiddleRight,
        Anchor9::BottomLeft,
        Anchor9::BottomCenter,
        Anchor9::BottomRight,
    ] {
        let cfg = CanvasLayoutConfig {
            target_width: 240,
            target_height: 180,
            anchor,
            backdrop: FrameBackdrop::BlurredPhoto,
            padding: 16,
            corner_radius: 10.0,
            shadow_radius: 8.0,
        };
        let mut framed = apply_canvas_layout(&src, &cfg).unwrap();
        assert_eq!((framed.width(), framed.height()), (240, 180));
        assert_eq!(read_surface_pixel(&mut framed, 0, 0)[3], 255);
    }

    // 5. All 9 Collage templates via render_collage.
    assert_eq!(LayoutTemplate::ALL.len(), 9);
    let photos: Vec<Option<cairo::ImageSurface>> = (0..9)
        .map(|i| {
            Some(make_surface(60, 40, |_, _| {
                [((i * 25) % 255) as u8, 120, (255 - (i * 20) % 255) as u8, 255]
            }))
        })
        .collect();
    for &tmpl in &LayoutTemplate::ALL {
        let count = tmpl.slot_count();
        let cfg = CollageConfig {
            template: tmpl,
            width: 300,
            height: 240,
            spacing: 8,
            margin: 12,
            corner_radius: 6.0,
            fit_mode: CellFitMode::Cover,
            backdrop: FrameBackdrop::White,
        };
        let mut collage = render_collage(&photos[..count], &cfg, 300, 240).unwrap();
        assert_eq!((collage.width(), collage.height()), (300, 240));
        assert_eq!(read_surface_pixel(&mut collage, 0, 0), [255, 255, 255, 255]);
    }
}

#[test]
fn bucket_tolerance_global_and_selection_8_handles_and_polygon() {
    // 1. Bucket tolerance & global vs contiguous across a black barrier.
    let mut surf = make_surface(20, 10, |x, _| {
        if x == 10 {
            [0, 0, 0, 255] // vertical barrier
        } else if x < 10 {
            [100, 100, 100, 255]
        } else {
            [108, 100, 100, 255] // within tolerance of [100, 100, 100]
        }
    });

    // Contiguous fill at (2, 2) stops at barrier x == 10.
    let dirty = flood_fill_rgba_with_options(&mut surf, 2, 2, gdk::RGBA::RED, 15, false).unwrap();
    assert_eq!(dirty, (0, 0, 10, 10));
    assert_eq!(read_surface_pixel(&mut surf, 15, 5), [108, 100, 100, 255]);

    // Global fill with tolerance=15 at (15, 5) jumps across barrier to any remaining matching pixels.
    let mut surf_global = make_surface(20, 10, |x, _| {
        if x == 10 {
            [0, 0, 0, 255]
        } else if x < 10 {
            [100, 100, 100, 255]
        } else {
            [108, 100, 100, 255]
        }
    });
    assert!(
        flood_fill_rgba_with_options(&mut surf_global, 2, 2, gdk::RGBA::GREEN, 15, true).is_some()
    );
    assert_eq!(read_surface_pixel(&mut surf_global, 15, 5), [0, 255, 0, 255]);
    assert_eq!(read_surface_pixel(&mut surf_global, 10, 5), [0, 0, 0, 255]);

    // 2. 8-handle selection hit-test & resize geometry.
    let rect = (20.0, 20.0, 100.0, 80.0);
    assert_eq!(
        hit_test_selection_handle(rect, (20.0, 20.0), 1.0),
        Some(SelectionHandle::TopLeft)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (60.0, 20.0), 1.0),
        Some(SelectionHandle::Top)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (100.0, 20.0), 1.0),
        Some(SelectionHandle::TopRight)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (20.0, 50.0), 1.0),
        Some(SelectionHandle::Left)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (100.0, 50.0), 1.0),
        Some(SelectionHandle::Right)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (20.0, 80.0), 1.0),
        Some(SelectionHandle::BottomLeft)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (60.0, 80.0), 1.0),
        Some(SelectionHandle::Bottom)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (100.0, 80.0), 1.0),
        Some(SelectionHandle::BottomRight)
    );
    assert_eq!(
        hit_test_selection_handle(rect, (60.0, 50.0), 1.0),
        Some(SelectionHandle::Move)
    );

    let resized = resize_selection_bounds(rect, SelectionHandle::BottomRight, 15.0, -10.0);
    assert_eq!(resized, (20.0, 20.0, 115.0, 70.0));

    // 3. Regular polygon points & styled drawing.
    let pts = regular_polygon_points((50.0, 50.0), 20.0, 6, 0.0);
    assert_eq!(pts.len(), 6);
    let mut poly_surf = make_surface(100, 100, |_, _| [255, 255, 255, 255]);
    {
        let cr = cairo::Context::new(&poly_surf).unwrap();
        draw_polygon(
            &cr,
            &pts,
            true,
            3.0,
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
            StrokeStyle::Dashed,
            FillMode::FillAndStroke,
        );
    }
    assert_eq!(read_surface_pixel(&mut poly_surf, 50, 50), [255, 0, 0, 255]);
}

fn run_live_studio_tools_and_rich_text_callout_redact_clone_select() {
    let window = gtk::Window::new();
    window.set_default_size(240, 180);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    // Striped image so Pixelate/Clone/Picker have non-uniform pattern.
    assert!(canvas.load_surface(make_surface(240, 180, |x, y| {
        if x < 60 && y < 60 {
            [0, 0, 255, 255] // red patch for clone/picker
        } else if (x + y) % 2 == 0 {
            [240, 240, 240, 255]
        } else {
            [60, 60, 60, 255]
        }
    })));
    canvas.allocate(240, 180, -1, None);

    // 1. Redact (SolidBlack + Pixelate) + Undo/Redo.
    canvas.set_tool(DrawTool::Redact);
    canvas.set_redact_mode(RedactMode::SolidBlack);
    canvas.imp().handle_drag_begin(100.0, 20.0);
    canvas.imp().handle_drag_update(40.0, 40.0, false);
    canvas.imp().handle_drag_end(40.0, 40.0, false);
    assert_eq!(
        read_surface_pixel(
            canvas.imp().layers.borrow_mut().as_mut().unwrap().active_surface_mut().unwrap(),
            120,
            40
        ),
        [0, 0, 0, 255]
    );
    canvas.undo();
    assert_ne!(
        read_surface_pixel(
            canvas.imp().layers.borrow_mut().as_mut().unwrap().active_surface_mut().unwrap(),
            120,
            40
        ),
        [0, 0, 0, 255]
    );

    canvas.set_redact_mode(RedactMode::Pixelate);
    canvas.imp().handle_drag_begin(100.0, 20.0);
    canvas.imp().handle_drag_update(40.0, 40.0, false);
    canvas.imp().handle_drag_end(40.0, 40.0, false);
    assert!(canvas.has_changes());
    canvas.undo();

    // 2. Clone stamp: set source on red patch (20, 20) and stroke at (120, 100).
    canvas.set_tool(DrawTool::Clone);
    canvas.set_line_width(12.0);
    canvas.set_clone_source(20.0, 20.0);
    assert_eq!(canvas.clone_source(), Some((20.0, 20.0)));
    canvas.imp().handle_drag_begin(120.0, 100.0);
    canvas.imp().handle_drag_update(10.0, 0.0, false);
    canvas.imp().handle_drag_end(10.0, 0.0, false);
    assert_eq!(
        read_surface_pixel(
            canvas.imp().layers.borrow_mut().as_mut().unwrap().active_surface_mut().unwrap(),
            120,
            100
        ),
        [0, 0, 255, 255]
    );
    canvas.undo();

    // 3. Callout bubble + tail + caption commit + undo.
    canvas.set_tool(DrawTool::Callout);
    let callout = CalloutState::new(
        (70.0, 20.0, 190.0, 80.0),
        (40.0, 110.0),
        gdk::RGBA::BLUE,
        gdk::RGBA::WHITE,
        3.0,
    );
    canvas.set_active_callout(Some(callout));
    assert!(canvas.has_active_callout());
    canvas.set_active_callout_caption("Callout!");
    assert!(canvas.commit_active_callout());
    assert!(!canvas.has_active_callout());
    assert_eq!(
        read_surface_pixel(
            canvas.imp().layers.borrow_mut().as_mut().unwrap().active_surface_mut().unwrap(),
            85,
            30
        ),
        [255, 0, 0, 255]
    );
    canvas.undo();

    // 4. Select 8-handle resize (non-floating & floating) + paste_surface_as_layer.
    canvas.set_tool(DrawTool::Select);
    canvas.imp().handle_drag_begin(20.0, 20.0);
    canvas.imp().handle_drag_update(60.0, 50.0, false);
    canvas.imp().handle_drag_end(60.0, 50.0, false);
    assert_eq!(*canvas.imp().selection.borrow(), Some((20.0, 20.0, 80.0, 70.0)));

    // Drag BottomRight handle (+20, +10) -> (20, 20, 100, 80).
    canvas.imp().handle_drag_begin(80.0, 70.0);
    canvas.imp().handle_drag_update(20.0, 10.0, false);
    canvas.imp().handle_drag_end(20.0, 10.0, false);
    assert_eq!(*canvas.imp().selection.borrow(), Some((20.0, 20.0, 100.0, 80.0)));

    assert!(canvas.lift_selection_as_floating());
    canvas.imp().handle_drag_begin(100.0, 80.0);
    canvas.imp().handle_drag_update(10.0, 10.0, false);
    canvas.imp().handle_drag_end(10.0, 10.0, false);
    canvas.commit_floating_selection();
    assert!(canvas.paste_surface_as_layer(
        make_surface(20, 20, |_, _| [0, 255, 0, 255]),
        Some("Pasted".into()),
        10,
        10
    ));
    while canvas.can_undo() {
        canvas.undo();
    }

    // 5. Soft radial Brush, Pencil, StrokeStyle, FillMode, Polygon, Bucket, Picker, and Rich Text.
    canvas.set_tool(DrawTool::Brush);
    canvas.set_brush_softness(0.75);
    assert!((canvas.brush_softness() - 0.75).abs() < 1e-6);
    canvas.set_color(gdk::RGBA::new(0.0, 1.0, 0.0, 1.0));
    canvas.imp().handle_drag_begin(140.0, 120.0);
    canvas.imp().handle_drag_update(20.0, 10.0, false);
    canvas.imp().handle_drag_end(20.0, 10.0, false);

    canvas.set_tool(DrawTool::Pencil);
    canvas.set_stroke_style(StrokeStyle::Dotted);
    canvas.set_fill_mode(FillMode::FillAndStroke);
    canvas.set_fill_color(gdk::RGBA::BLUE);
    canvas.set_polygon_sides(5);
    assert!(canvas.paint_regular_polygon((180.0, 90.0), 20.0, 0.0));

    canvas.set_tool(DrawTool::Bucket);
    canvas.set_bucket_tolerance(25);
    canvas.set_bucket_global(true);
    canvas.imp().handle_click(10.0, 10.0);

    canvas.set_tool(DrawTool::Picker);
    canvas.imp().handle_click(10.0, 10.0);

    // Rich Text options.
    canvas.set_tool(DrawTool::Text);
    canvas.begin_text_at(30.0, 30.0);
    canvas.set_active_text_content("Rich Studio Text");
    canvas.set_text_align(TextAlign::Center);
    canvas.set_text_outline(Some(gdk::RGBA::BLACK), 2.5);
    canvas.set_text_pill_bg(Some(gdk::RGBA::new(1.0, 1.0, 0.0, 0.85)), 10.0);
    canvas.set_text_decorations(true, true, true);
    assert_eq!(canvas.text_align(), TextAlign::Center);
    assert_eq!(canvas.text_decorations(), (true, true, true));
    assert!(canvas.commit_active_text());

    while canvas.can_undo() {
        canvas.undo();
    }
    assert!(!canvas.has_changes());

    window.close();
    window.destroy();
    flush_gtk_events();
}

fn run_live_studio_adjustments_layers_crop_resize_layout_collage() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(200, 150, |x, y| {
        [
            ((x * 3) % 200) as u8,
            ((y * 4) % 200) as u8,
            140,
            255,
        ]
    })));
    canvas.allocate(320, 240, -1, None);

    // 1. Live adjustments proxy preview -> histogram -> commit -> undo/redo.
    let adj = Adjustments {
        exposure: 0.35,
        contrast: 0.25,
        saturation: 0.20,
        vignette: 0.30,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    // A pending preview is an unsaved edit even though the layer bytes are
    // untouched: Save and the close-confirmation must not silently drop it.
    assert!(canvas.has_changes());
    assert!(canvas.imp().adjustment_proxy_texture.borrow().is_some());
    let snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&snap);
    let _ = snap.to_node();
    assert!(canvas.compute_histogram().max_bin >= 1);

    canvas.set_live_adjustments(adj, false);
    assert!(canvas.has_changes());
    assert!(canvas.imp().adjustment_proxy_texture.borrow().is_none());
    canvas.undo();
    assert!(!canvas.has_changes());
    canvas.redo();
    assert!(canvas.has_changes());
    canvas.undo();

    // Presets & auto-enhance.
    canvas.set_filter_preset(FilterPreset::CoolCine, true);
    assert_eq!(canvas.filter_preset(), FilterPreset::CoolCine);
    canvas.set_filter_preset(FilterPreset::CoolCine, false);
    assert!(canvas.has_changes());
    let _auto = canvas.compute_auto_enhance();
    canvas.undo();

    // 2. Crop + Straighten (-45..+45) + Undo/Redo.
    canvas.set_tool(DrawTool::Crop);
    canvas.set_crop_aspect(CropAspect::Ratio4x3);
    canvas.set_crop_auto_inscribe(true);
    canvas.set_straighten_deg(15.0);
    assert!((canvas.straighten_deg() - 15.0).abs() < 1e-6);
    assert!(canvas.crop_rect().is_some());
    assert!(canvas.apply_interactive_crop().is_ok());
    let cropped_dims = canvas.canvas_dimensions().unwrap();
    assert!(cropped_dims.0 < 200 && cropped_dims.1 < 150);
    canvas.undo();
    assert_eq!(canvas.canvas_dimensions(), Some((200, 150)));
    canvas.redo();
    assert_eq!(canvas.canvas_dimensions(), Some(cropped_dims));
    canvas.undo();

    // 3. Resize Lanczos-3 + Undo/Redo.
    assert!(canvas.resize_image(120, 90).is_ok());
    assert_eq!(canvas.canvas_dimensions(), Some((120, 90)));
    canvas.undo();
    assert_eq!(canvas.canvas_dimensions(), Some((200, 150)));

    // 4. Canvas Layout + Undo/Redo.
    let layout_cfg = CanvasLayoutConfig {
        target_width: 260,
        target_height: 200,
        anchor: Anchor9::TopLeft,
        backdrop: FrameBackdrop::BlurredPhoto,
        padding: 16,
        corner_radius: 10.0,
        shadow_radius: 8.0,
    };
    assert!(canvas.apply_canvas_layout(&layout_cfg).is_ok());
    assert_eq!(canvas.canvas_dimensions(), Some((260, 200)));
    canvas.undo();
    assert_eq!(canvas.canvas_dimensions(), Some((200, 150)));

    // 5. Collage + Undo/Redo.
    let c_slots = [
        Some(make_surface(60, 60, |_, _| [255, 0, 0, 255])),
        Some(make_surface(60, 60, |_, _| [0, 255, 0, 255])),
        Some(make_surface(60, 60, |_, _| [0, 0, 255, 255])),
        None,
    ];
    let c_cfg = CollageConfig {
        template: LayoutTemplate::Grid2x2,
        ..CollageConfig::default()
    };
    assert!(canvas.apply_collage(&c_slots, &c_cfg, 240, 240).is_ok());
    assert_eq!(canvas.canvas_dimensions(), Some((240, 240)));
    canvas.undo();
    assert_eq!(canvas.canvas_dimensions(), Some((200, 150)));
    assert!(!canvas.has_changes());

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// A pending (preview-only) live adjustment must be visible to the save path.
///
/// The Adjust panel only ever calls `set_live_adjustments(adj, true)` while the
/// user drags a slider and relies on an explicit "Apply" to bake it in. If the
/// user saves, exports, or closes without pressing Apply, the preview must still
/// be persisted: `has_changes()` has to report the pending edit so Save and the
/// close-confirmation are enabled, and `surface_snapshot()` must return the
/// adjusted pixels rather than the untouched layer.
fn run_pending_live_adjustments_export_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(40, 30, |_, _| [128, 128, 128, 255])));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert!(!canvas.has_changes());
    assert!(!canvas.has_pending_live_adjustments());

    // Preview-only, exactly what the Adjust panel does on every slider move.
    let adj = Adjustments {
        exposure: 0.9,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    canvas.queue_draw();
    flush_gtk_events();

    assert!(
        canvas.has_pending_live_adjustments(),
        "preview-only adjustments must be tracked as a pending edit"
    );
    assert!(
        canvas.has_changes(),
        "a pending preview must enable Save / close confirmation"
    );

    // The exported pixels must already contain the adjustment, without the
    // snapshot mutating the canvas itself.
    let (data, _width, _height, stride) = canvas.surface_snapshot().expect("snapshot");
    assert_eq!((_width, _height), (40, 30));
    let off = 10 * stride as usize + 10 * 4;
    let [b, g, r, a] = [data[off], data[off + 1], data[off + 2], data[off + 3]];
    assert_eq!(a, 255);
    assert!(
        r > 150 && g > 150 && b > 150,
        "exposure preview must brighten exported pixels, got {:?}",
        [r, g, b, a]
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "exporting must not silently consume the pending preview"
    );

    // The clipboard paths (Copy/Cut) go through `cropped_texture`, which has to
    // fold the same pending preview in. Otherwise Copy would put unadjusted
    // pixels on the clipboard while the canvas and the saved file show the
    // adjustment — a silent divergence between two exports of the same document.
    let texture = canvas.cropped_texture().expect("cropped_texture");
    assert_eq!((texture.width(), texture.height()), (40, 30));
    let mut downloader = gdk::TextureDownloader::new(&texture);
    downloader.set_format(gdk::MemoryFormat::B8g8r8a8Premultiplied);
    let (clip_bytes, clip_stride) = downloader.download_bytes();
    let off = 10 * clip_stride + 10 * 4;
    assert!(
        clip_bytes[off] > 150 && clip_bytes[off + 1] > 150 && clip_bytes[off + 2] > 150,
        "copying must include the pending preview, got {:?}",
        [
            clip_bytes[off],
            clip_bytes[off + 1],
            clip_bytes[off + 2],
            clip_bytes[off + 3]
        ]
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "copying must not consume the pending preview"
    );

    // Saving bakes the preview into the layer as one undoable step.
    assert!(canvas.commit_pending_live_adjustments());
    assert!(!canvas.has_pending_live_adjustments());
    assert!(canvas.has_changes());
    let (data, _dims_w, _dims_h, stride) = canvas.surface_snapshot().expect("snapshot");
    let off = 10 * stride as usize + 10 * 4;
    assert!(
        data[off + 2] > 150,
        "committing must write the adjusted pixels into the layer"
    );
    canvas.undo();
    assert!(canvas.has_pending_live_adjustments() || !canvas.has_changes());

    // Discarding a preview clears the pending state without touching pixels.
    canvas.reset_live_adjustments();
    assert!(!canvas.has_pending_live_adjustments());
    let (data, _width, _height, stride) = canvas.surface_snapshot().expect("snapshot");
    assert_eq!((_width, _height), (40, 30));
    let off = 10 * stride as usize + 10 * 4;
    assert_eq!(
        [data[off], data[off + 1], data[off + 2]],
        [128, 128, 128],
        "canvas pixels must stay untouched while only previewing"
    );

    // A locked layer cannot take the edit. The commit must report failure so the
    // save path can stop instead of writing pixels that differ from the preview.
    assert!(canvas.set_layer_locked(0, true));
    canvas.set_live_adjustments(
        Adjustments {
            exposure: 0.9,
            ..Adjustments::default()
        },
        true,
    );
    flush_gtk_events();
    assert!(
        canvas.has_pending_live_adjustments(),
        "a locked layer still previews what the slider does"
    );

    // This is the contract the Adjust panel's Apply handler relies on to notice
    // that the layer refused the edit: a commit attempt via
    // `set_live_adjustments(.., false)` must leave the preview ARMED, and so must
    // a failed `commit_pending_live_adjustments()`. If either path cleared
    // `adjustments`, the panel could not tell success from a silently rejected
    // commit and would zero the sliders over pixels that were never adjusted.
    canvas.set_live_adjustments(
        Adjustments {
            exposure: 0.9,
            ..Adjustments::default()
        },
        false,
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "a rejected Apply must leave the preview armed so the panel can report it"
    );

    assert!(
        !canvas.commit_pending_live_adjustments(),
        "committing onto a locked layer must report failure"
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "a rejected commit must keep the preview: it is what the user is looking at, \
         and the Adjust panel's sliders still show those values"
    );
    // `has_changes()` would be a tautology here: locking the layer and the commit
    // attempt both set `changed`, so it stays true even if the preview were dropped.
    // Assert the preview itself, which is what actually has to survive.
    assert!(
        !canvas.live_adjustments().is_identity(),
        "a rejected commit must leave the pending preview armed, not just the dirty flag"
    );
    canvas.reset_live_adjustments();
    assert!(!canvas.has_pending_live_adjustments());
    assert!(canvas.set_layer_locked(0, false));

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// A preview that cannot be rendered must not leave an invisible pending edit.
///
/// `set_live_adjustments(adj, true)` arms `imp.adjustments` *before* it tries to
/// build the proxy surface/texture. When the canvas has no layers, that build
/// bails out via `snapshot_active_or_composited_surface() -> None`, so the
/// `drop_preview` path runs and has to un-arm the adjustment. Without that reset
/// the canvas would report `has_changes() == true` forever on an empty document
/// (enabling Save and the close-confirmation) and the save path would later bake
/// an edit the user never saw.
fn run_drop_preview_contract_check() {
    let canvas = glib::Object::new::<LpDrawCanvas>();
    assert!(!canvas.has_image());
    assert!(!canvas.has_changes());

    canvas.set_live_adjustments(
        Adjustments {
            exposure: 0.9,
            ..Adjustments::default()
        },
        true,
    );

    assert!(
        !canvas.has_pending_live_adjustments(),
        "a preview that could not be rendered must not stay armed"
    );
    assert!(
        !canvas.has_changes(),
        "an unrenderable preview must not mark an empty document as modified"
    );
    assert!(
        canvas.imp().adjustment_proxy_texture.borrow().is_none(),
        "no proxy texture should survive a dropped preview"
    );
}

fn run_live_gtk4_widgets_fatal_warnings_clean() {
    crate::widgets::LpWindow::ensure_type();
    crate::widgets::LpShyBin::ensure_type();

    // 1. LpImage::new_still() inside GtkScrolledWindow must never emit NaN gtk_adjustment_configure.
    let image = crate::widgets::LpImage::new_still();
    assert!(image.hadj().upper().is_finite());
    assert!(image.hadj().page_size().is_finite());
    assert!(image.vadj().upper().is_finite());
    assert!(image.vadj().page_size().is_finite());

    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_child(Some(&image));
    let img_win = gtk::Window::new();
    img_win.set_default_size(320, 240);
    img_win.set_child(Some(&scrolled));
    img_win.present();
    flush_gtk_events();
    assert!(image.hadj().upper().is_finite());
    assert!(image.vadj().upper().is_finite());
    img_win.close();
    img_win.destroy();
    flush_gtk_events();

    // 2. LpPropertiesView bound to LpImage::new_still().
    let props = glib::Object::new::<crate::widgets::LpPropertiesView>();
    let props_img = crate::widgets::LpImage::new_still();
    props.set_image(Some(&props_img));
    let props_win = gtk::Window::new();
    props_win.set_default_size(320, 480);
    props_win.set_child(Some(&props));
    props_win.present();
    flush_gtk_events();
    props_win.close();
    props_win.destroy();
    flush_gtk_events();

    // 3. LpEditWindow::new(LpImage::new_still()).
    let edit_win = crate::widgets::LpEditWindow::new(crate::widgets::LpImage::new_still());
    let edit_host = gtk::Window::new();
    edit_host.set_default_size(960, 640);
    edit_host.set_child(Some(&edit_win));
    edit_host.present();
    flush_gtk_events();
    edit_host.close();
    edit_host.destroy();
    flush_gtk_events();

    // 4. PreferencesGroup markup safety + LpImageWindow sort actions.
    let prefs_group = adw::PreferencesGroup::new();
    prefs_group.set_title(&glib::markup_escape_text(&gettextrs::gettext(
        "Viewer & Shortcuts",
    )));
    assert!(!prefs_group.title().is_empty());

    let img_window = glib::Object::new::<crate::widgets::LpImageWindow>();
    let host = gtk::Window::new();
    host.set_default_size(800, 600);
    host.set_child(Some(&img_window));
    host.present();
    flush_gtk_events();
    for mode in ["name", "modified", "size", "type"] {
        assert!(
            gtk::prelude::WidgetExt::activate_action(
                &img_window,
                "win.sort-order",
                Some(&mode.to_variant()),
            )
            .is_ok()
        );
        flush_gtk_events();
    }
    assert!(
        gtk::prelude::WidgetExt::activate_action(&img_window, "win.sort-descending", None).is_ok()
    );
    flush_gtk_events();
    host.close();
    host.destroy();
    flush_gtk_events();
}

#[test]
fn layer_stack_hit_test_and_thumbnail_and_move_undo() {
    let base = make_surface(100, 80, |_, _| [40, 80, 120, 255]);
    let mut stack = LayerStack::from_surface(base, "Background");
    let top_surf = make_surface(40, 30, |x, y| {
        if (4..20).contains(&x) && (4..20).contains(&y) {
            [255, 0, 0, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    assert!(stack.add_empty_layer(Some("Patch".into())).is_some());
    stack.layers[1].surface = top_surf;
    stack.layers[1].offset_x = 20;
    stack.layers[1].offset_y = 15;

    // Opaque pixel in top layer (canvas 28,22 -> layer-local 8,7)
    assert_eq!(stack.hit_test_layer(28.0, 22.0), Some(1));
    // Transparent corner in top layer falls through to background layer
    assert_eq!(stack.hit_test_layer(21.0, 16.0), Some(0));
    // Outside top layer falls through to background layer
    assert_eq!(stack.hit_test_layer(5.0, 5.0), Some(0));

    stack.layers[1].visible = false;
    assert_eq!(stack.hit_test_layer(28.0, 22.0), Some(0));
    stack.layers[1].visible = true;
    stack.layers[1].locked = true;
    assert_eq!(stack.hit_test_layer(28.0, 22.0), Some(0));
    stack.layers[1].locked = false;

    let thumb = stack
        .render_layer_thumbnail(1, 36)
        .expect("thumbnail should render");
    assert!(thumb.width() > 0 && thumb.width() <= 36);
    assert!(thumb.height() > 0 && thumb.height() <= 36);

    let act = UndoAction::MoveLayer {
        layer_index: 1,
        offset: (20, 15),
    };
    assert_eq!(act.byte_len(), 0);

    stack.layers[1].offset_x = 45;
    stack.layers[1].offset_y = 32;
    let mut history = UndoHistory::default();
    history.reset();
    history.push_action(act, None);

    let mut slot = Some(stack);
    let mut adj = Adjustments::default();
    let mut preset = FilterPreset::Original;
    assert!(matches!(
        history.undo_layers(&mut slot, &mut adj, &mut preset),
        LayerUndoOutcome::Applied {
            layers_changed: true,
            ..
        }
    ));
    let s = slot.as_ref().unwrap();
    assert_eq!((s.layers[1].offset_x, s.layers[1].offset_y), (20, 15));

    assert!(matches!(
        history.redo_layers(&mut slot, &mut adj, &mut preset),
        LayerUndoOutcome::Applied {
            layers_changed: true,
            ..
        }
    ));
    let s = slot.as_ref().unwrap();
    assert_eq!((s.layers[1].offset_x, s.layers[1].offset_y), (45, 32));
}

fn run_live_move_hand_and_transform_tests() {
    let window = gtk::Window::new();
    window.set_default_size(640, 480);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));

    let base = make_surface(120, 80, |_, _| [60, 100, 140, 255]);
    assert!(canvas.load_surface(base));
    window.present();
    flush_gtk_events();

    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    assert!(!canvas.auto_select_layer());

    // 1. Hand pan stays centered at (0, 0) when image fits viewport
    canvas.set_tool(DrawTool::Hand);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(120.0, 80.0, false);
    canvas.imp().handle_drag_end(120.0, 80.0, false);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    assert!(!canvas.auto_select_layer());

    // 2. Hand pan works when zoomed in without moving layer offsets
    canvas.set_zoom(2.5);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(80.0, 40.0, false);
    canvas.imp().handle_drag_end(80.0, 40.0, false);
    assert_ne!(canvas.imp().pan.get(), (0.0, 0.0));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 120, 80)));

    canvas.zoom_actual_pixels();
    canvas.zoom_reset();
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    assert!(!canvas.auto_select_layer());

    // 3. Space+Drag pans from non-Hand tools without modifying layer offsets
    canvas.set_zoom(2.5);
    canvas.set_tool(DrawTool::Brush);
    canvas.set_space_pan(true);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(-60.0, -30.0, false);
    canvas.imp().handle_drag_end(-60.0, -30.0, false);
    assert_ne!(canvas.imp().pan.get(), (0.0, 0.0));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 120, 80)));
    canvas.set_space_pan(false);
    canvas.zoom_reset();
    flush_gtk_events();

    // 4. Move tool moves active layer (never viewport pan) + Undo/Redo
    let patch = make_surface(40, 30, |_, _| [240, 60, 40, 255]);
    assert!(canvas.paste_surface_as_layer(patch, Some("Float".into()), 10, 10));
    canvas.set_tool(DrawTool::Move);
    let (scale, ox, oy) = canvas.imp().fit().unwrap();
    let start_x = ox + 30.0 * scale;
    let start_y = oy + 25.0 * scale;
    canvas.imp().handle_drag_begin(start_x, start_y);
    canvas
        .imp()
        .handle_drag_update(20.0 * scale, 15.0 * scale, false);
    canvas
        .imp()
        .handle_drag_end(20.0 * scale, 15.0 * scale, false);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    assert!(!canvas.auto_select_layer());
    assert_eq!(canvas.active_layer_bounds(), Some((30, 25, 40, 30)));

    canvas.undo();
    assert_eq!(canvas.active_layer_bounds(), Some((10, 10, 40, 30)));
    canvas.redo();
    assert_eq!(canvas.active_layer_bounds(), Some((30, 25, 40, 30)));

    // 5. Cancel drag rollback leaves no phantom undo entry
    let can_redo_before = canvas.can_redo();
    canvas.imp().handle_drag_begin(ox + 50.0 * scale, oy + 40.0 * scale);
    canvas
        .imp()
        .handle_drag_update(15.0 * scale, 10.0 * scale, false);
    assert_ne!(canvas.active_layer_bounds(), Some((30, 25, 40, 30)));
    canvas.imp().cancel_primary_drag();
    assert_eq!(canvas.active_layer_bounds(), Some((30, 25, 40, 30)));
    assert_eq!(canvas.can_redo(), can_redo_before);

    // 6. Locked layer refusal emits layer-locked-blocked and preserves offset
    let blocked_count = std::rc::Rc::new(std::cell::Cell::new(0u32));
    canvas.connect_local("layer-locked-blocked", false, {
        let blocked_count = std::rc::Rc::clone(&blocked_count);
        move |_| {
            blocked_count.set(blocked_count.get() + 1);
            None
        }
    });
    canvas.set_auto_select_layer(false);
    assert!(canvas.set_layer_locked(1, true));
    canvas.imp().handle_drag_begin(ox + 50.0 * scale, oy + 40.0 * scale);
    canvas
        .imp()
        .handle_drag_update(10.0 * scale, 10.0 * scale, false);
    canvas
        .imp()
        .handle_drag_end(10.0 * scale, 10.0 * scale, false);
    assert!(!canvas.nudge_active_layer(5, 0));
    assert!(!canvas.align_active_layer(Some(-1), None));
    assert_eq!(blocked_count.get(), 3);
    assert_eq!(canvas.active_layer_bounds(), Some((30, 25, 40, 30)));
    assert!(canvas.set_layer_locked(1, false));
    canvas.set_auto_select_layer(true);

    // 7. Nudge & 6 align helpers
    assert!(canvas.nudge_active_layer(5, -3));
    assert_eq!(canvas.active_layer_bounds(), Some((35, 22, 40, 30)));
    canvas.undo();
    assert_eq!(canvas.active_layer_bounds(), Some((30, 25, 40, 30)));

    assert!(canvas.align_active_layer(Some(-1), None));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 25, 40, 30)));
    assert!(canvas.align_active_layer(Some(0), None));
    assert_eq!(canvas.active_layer_bounds(), Some((40, 25, 40, 30)));
    assert!(canvas.align_active_layer(Some(1), None));
    assert_eq!(canvas.active_layer_bounds(), Some((80, 25, 40, 30)));
    assert!(canvas.align_active_layer(None, Some(-1)));
    assert_eq!(canvas.active_layer_bounds(), Some((80, 0, 40, 30)));
    assert!(canvas.align_active_layer(None, Some(0)));
    assert_eq!(canvas.active_layer_bounds(), Some((80, 25, 40, 30)));
    assert!(canvas.align_active_layer(None, Some(1)));
    assert_eq!(canvas.active_layer_bounds(), Some((80, 50, 40, 30)));

    // 8. 8-handle free transform resize + Undo/Redo
    assert!(canvas.align_active_layer(Some(-1), Some(-1)));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 40, 30)));
    canvas.set_show_transform_controls(true);
    let handle_x = ox + 40.0 * scale;
    let handle_y = oy + 30.0 * scale;
    canvas.imp().handle_drag_begin(handle_x, handle_y);
    canvas
        .imp()
        .handle_drag_update(20.0 * scale, 15.0 * scale, false);
    canvas
        .imp()
        .handle_drag_end(20.0 * scale, 15.0 * scale, false);
    let resized = canvas.active_layer_bounds().unwrap();
    assert!(resized.2 > 40 && resized.3 > 30);
    canvas.undo();
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 40, 30)));
    canvas.redo();
    assert_eq!(canvas.active_layer_bounds(), Some(resized));

    // 9. Direct selection corner-handle resize from Move tool
    canvas.set_tool(DrawTool::Move);
    canvas.imp().selection.replace(Some((20.0, 20.0, 60.0, 50.0)));
    assert!(canvas.imp().floating_selection.borrow().is_none());
    let sel_hx = ox + 60.0 * scale;
    let sel_hy = oy + 50.0 * scale;
    canvas.imp().handle_drag_begin(sel_hx, sel_hy);
    canvas
        .imp()
        .handle_drag_update(12.0 * scale, 10.0 * scale, false);
    canvas
        .imp()
        .handle_drag_end(12.0 * scale, 10.0 * scale, false);
    let sel_after = *canvas.imp().selection.borrow();
    assert!(sel_after.is_some());
    let sa = sel_after.unwrap();
    assert!(sa.2 > 65.0 && sa.3 > 55.0);
    canvas.undo();
    assert_eq!(*canvas.imp().selection.borrow(), Some((20.0, 20.0, 60.0, 50.0)));
    canvas.clear_selection();

    // 10. Thumbnail rendering
    let t0 = canvas.layer_thumbnail(0, 36).unwrap();
    let t1 = canvas.layer_thumbnail(1, 36).unwrap();
    assert!(t0.width() <= 36 && t0.height() <= 36);
    assert!(t1.width() <= 36 && t1.height() <= 36);

    window.close();
    window.destroy();
    flush_gtk_events();
}
