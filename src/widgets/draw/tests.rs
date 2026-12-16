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
    run_preview_applies_to_active_layer_only_check();
    run_preview_proxy_applies_exactly_once_check();
    run_preview_honours_blend_mode_above_active_layer_check();
    run_preview_blocks_layer_switch_check();
    run_preview_blocks_add_layer_check();
    run_preview_blocks_undo_check();
    run_preview_blocks_redo_check();
    run_preview_proxy_downscale_geometry_check();
    run_preview_blocks_auto_select_check();
    run_preview_rebuilds_after_transform_check();
    run_drop_preview_contract_check();
    run_live_move_hand_and_transform_tests();
    crate::widgets::edit_window::tests::run_live_edit_window_tests();
    run_raster_edit_survives_rebake_check();
    run_object_resize_linearity_check();
    run_object_resize_single_undo_check();
    run_object_resize_no_move_no_undo_check();
    run_object_z_order_to_front_check();
    run_object_z_order_undo_check();
    run_marquee_handle_beats_object_handle_check();
    // Wave B ordering note: these four share one GTK init and one test function, so a
    // panic in any of them aborts the rest. They are therefore ordered so that each
    // one's state is actually observed rather than silently skipped behind another's
    // failure. All four are expected GREEN against the current history.rs base-handling
    // fix (`BaseChange::Keep` / `Restore` / `Drop` at history.rs:907).
    run_undo_flatten_restores_objects_and_base_check();
    run_redo_ordinary_object_keeps_photo_check();
    run_undo_single_object_removes_the_shape_check();
    run_undo_ordinary_object_keeps_photo_check();
    // Wave 4: `DrawObject::Stroke` survival. Ordered LAST and each on its own fixture,
    // because these are the newest and a panic here must not hide the accepted Wave A/B
    // results above (this whole file shares one `gtk::init` and one test function).
    run_stroke_object_survives_rebake_check();
    run_stroke_object_undo_check();
    run_stroke_object_is_layer_local_check();
    run_highlight_click_alpha_check();
    run_stroke_object_resize_check();
    run_stroke_self_overlap_does_not_darken_check();
    run_undo_redo_around_raster_edit_keeps_photo_check();

    // Wave 2: comprehensive regression & live GTK4 widget suites for Waves 1A-1C.
    run_live_object_drag_resize_dirty_tile_check();
    run_wrapped_multiline_text_pango_hittest_check();
    run_bucket_noop_preserves_objects_and_undo_check();
    run_locked_layer_transient_commits_and_has_changes_check();
    run_transforms_merge_flatten_undo_hygiene_and_delete_layer_check();
    run_callout_reedit_and_stroke_callout_restyle_check();
    run_object_duplicate_nudge_clipboard_and_edit_window_controls_check();
    run_hand_pan_regression_tests();
    run_arrow_object_select_move_regression_tests();
    run_arrow_object_edit_window_tests();
    run_view_to_edit_zoom_preserve_regression_tests();
    run_wave1_view_edit_continuity_and_perf_tests();
    run_wave2_zoom_nav_and_minimap_regression_tests();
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

/// L1: on a MULTI-LAYER document the preview must describe exactly what Apply
/// bakes, so preview == Apply == Copy == saved file.
///
/// The commit adjusts `layers[active_index]` and nothing else, so the preview
/// source has to be "composite with that one layer adjusted", not "adjust the
/// finished composite". This test pins all three consumers of the pending
/// preview — `surface_snapshot()` (save), `cropped_texture()` (copy) and the
/// baked commit — against the same 2-layer document, and checks that the
/// non-active layer is never touched by any of them.
fn run_preview_applies_to_active_layer_only_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    // The background covers the whole canvas; the active layer is a SMALLER box
    // offset into it, so part of the background stays visible. That is what makes
    // this test able to tell the two behaviours apart: "adjust the whole
    // composite" also brightens the background, "adjust the active layer only"
    // leaves it exactly as it was.
    const W: i32 = 40;
    const H: i32 = 30;
    const BOX_W: i32 = 16;
    const BOX_H: i32 = 12;
    const BOX_X: i32 = 8;
    const BOX_Y: i32 = 6;
    const BG: [u8; 4] = [60, 60, 60, 255];
    const FG: [u8; 4] = [100, 100, 100, 255];
    const IN_BOX: (i32, i32) = (BOX_X + BOX_W / 2, BOX_Y + BOX_H / 2);
    const OUTSIDE_BOX: (i32, i32) = (W - 3, H - 3);

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BG)));
    assert!(canvas.paste_surface_as_layer(
        make_surface(BOX_W, BOX_H, |_, _| FG),
        Some("Top".to_string()),
        BOX_X,
        BOX_Y
    ));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();

    assert_eq!(canvas.layer_count(), 2, "test needs a multi-layer document");
    assert_eq!(canvas.active_layer_index(), Some(1), "top layer must be active");
    let px = |data: &[u8], stride: usize, (x, y): (i32, i32)| -> [u8; 4] {
        let off = y as usize * stride + x as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    };

    // A strong, non-identity preview.
    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(
        canvas.has_pending_live_adjustments(),
        "the preview must be armed"
    );

    // Save path: only the active layer's box may change; the background must stay
    // pristine, which is precisely what the old whole-composite preview broke.
    let (data, w, h, stride) = canvas.surface_snapshot().expect("snapshot");
    assert_eq!((w, h), (W, H));
    let stride = stride.max(0) as usize;
    let snapped_in = px(&data, stride, IN_BOX);
    assert!(
        snapped_in[0] > FG[0] + 10,
        "the previewed active layer must brighten in the saved pixels, got {snapped_in:?}"
    );
    assert_eq!(
        px(&data, stride, OUTSIDE_BOX),
        BG,
        "the preview must not brighten pixels the active layer does not cover"
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "exporting must not consume the pending preview"
    );

    // Copy must describe the same document as Save: compare both sample points.
    let texture = canvas.cropped_texture().expect("cropped_texture");
    assert_eq!((texture.width(), texture.height()), (W, H));
    let mut downloader = gdk::TextureDownloader::new(&texture);
    downloader.set_format(gdk::MemoryFormat::B8g8r8a8Premultiplied);
    let (clip, clip_stride) = downloader.download_bytes();
    assert_eq!(
        px(&clip, clip_stride, IN_BOX),
        snapped_in,
        "copy must brighten the same pixels the saved file does"
    );
    assert_eq!(
        px(&clip, clip_stride, OUTSIDE_BOX),
        BG,
        "copy must leave the non-active layer alone, like the saved file"
    );

    // Dropping the preview has to restore the pristine composite.
    canvas.reset_live_adjustments();
    assert!(!canvas.has_pending_live_adjustments());
    let (data, _w, _h, stride) = canvas.surface_snapshot().expect("snapshot");
    let stride = stride.max(0) as usize;
    assert_eq!(
        px(&data, stride, IN_BOX),
        FG,
        "an armed-then-dropped preview must not leave pixels behind"
    );

    // Now bake it: Apply must produce exactly the pixels the preview promised.
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    let (preview_data, _w, _h, preview_stride) = canvas.surface_snapshot().expect("snapshot");
    let preview_px = px(&preview_data, preview_stride.max(0) as usize, IN_BOX);

    assert!(
        canvas.commit_pending_live_adjustments(),
        "committing onto an editable layer must succeed"
    );
    assert!(!canvas.has_pending_live_adjustments());
    let (committed, _w, _h, committed_stride) = canvas.surface_snapshot().expect("snapshot");
    let committed_stride = committed_stride.max(0) as usize;
    assert_eq!(
        px(&committed, committed_stride, IN_BOX),
        preview_px,
        "Apply must bake exactly the pixels the preview showed"
    );
    assert_eq!(
        px(&committed, committed_stride, OUTSIDE_BOX),
        BG,
        "Apply must not touch the non-active layer"
    );

    // And check the layers themselves, not just the composite: the background is
    // bit-for-bit unchanged, the top layer holds the committed pixels.
    {
        let mut slot = canvas.imp().layers.borrow_mut();
        let stack = slot.as_mut().expect("stack");
        let mut bg = stack.layers[0].clone_layer().expect("clone bg layer");
        assert_eq!(
            read_surface_pixel(&mut bg.surface, OUTSIDE_BOX.0, OUTSIDE_BOX.1),
            BG,
            "the non-active layer must never be adjusted"
        );
        let mut top = stack.layers[1].clone_layer().expect("clone top layer");
        assert_eq!(
            read_surface_pixel(&mut top.surface, BOX_W / 2, BOX_H / 2),
            preview_px,
            "the active layer must hold the committed preview pixels"
        );
    }

    // Undo restores the pre-commit document, proving the commit was one step.
    canvas.undo();
    let (data, _w, _h, stride) = canvas.surface_snapshot().expect("snapshot");
    let stride = stride.max(0) as usize;
    assert_eq!(
        px(&data, stride, IN_BOX),
        FG,
        "undo must take the baked adjustment back out"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// While a live preview is armed, a layer switch must be REFUSED.
///
/// FINAL CONTRACT (user's decision — encoded here deliberately, NOT inferred
/// from whatever the code currently happens to do): the preview is never
/// silently discarded and never re-targeted. Switching layers underneath an
/// armed preview would do both, so the operation is refused outright:
/// `select_layer` returns false, `active_index` does not move, and the preview
/// stays armed. Only after Reset/Apply does the switch become possible again.
///
/// A test must encode the decision, not the current behaviour: this test is
/// expected to be RED until the guard lands in `select_layer`, and it must fail
/// again if anyone removes that guard.
fn run_preview_blocks_layer_switch_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    const W: i32 = 24;
    const H: i32 = 18;
    const BASE: [u8; 4] = [100, 100, 100, 255];
    const TOP: [u8; 4] = [200, 40, 40, 255];

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BASE)));
    assert!(canvas.paste_surface_as_layer(
        make_surface(8, 6, |_, _| TOP),
        Some("Top".to_string()),
        2,
        2
    ));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 2);
    assert_eq!(canvas.active_layer_index(), Some(1), "top layer starts active");

    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };

    // The refusal must be OBSERVABLE to the UI, otherwise the click looks dead.
    // The Layers panel connects to exactly this signal to raise its toast, so a
    // refused op that stays silent is a UI regression even when the guard itself
    // is correct.
    let blocked = std::rc::Rc::new(std::cell::Cell::new(0u32));
    canvas.connect_local("preview-blocked", false, {
        let blocked = std::rc::Rc::clone(&blocked);
        move |_| {
            blocked.set(blocked.get() + 1);
            None
        }
    });

    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(canvas.has_pending_live_adjustments(), "preview must be armed");

    // THE CONTRACT: switching layers underneath an armed preview is refused.
    let switched = canvas.select_layer(0);
    flush_gtk_events();
    assert!(
        !switched,
        "select_layer must refuse while a live preview is armed; otherwise the \
         pending grade is silently re-targeted onto a layer the user never \
         previewed (and would be baked there on the next Save)"
    );
    assert_eq!(
        blocked.get(),
        1,
        "a refused layer switch must emit `preview-blocked` exactly once so the \
         UI can toast; a silent refusal is an unexplained dead click"
    );
    assert_eq!(
        canvas.active_layer_index(),
        Some(1),
        "the active layer must not move out from under an armed preview"
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "a refused switch must leave the preview armed -- never silently \
         discarded, never re-targeted"
    );

    // The refusal is scoped to the armed state, not permanent.
    canvas.reset_live_adjustments();
    flush_gtk_events();
    assert!(
        canvas.select_layer(0),
        "selection must work again once the preview has been Reset"
    );
    assert_eq!(canvas.active_layer_index(), Some(0));

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// While a live preview is armed, adding a layer must be REFUSED.
///
/// FINAL CONTRACT (user's decision): the structural layer list is frozen while a
/// colour preview is armed. `add_empty_layer` returns false, `layer_count` does
/// not change, and the preview stays armed — nothing is redirected into a new
/// layer and nothing is silently discarded.
///
/// Why this matters: `LayerStack::add_empty_layer` sets `active_index` to the
/// freshly inserted layer. If the add were allowed, the still-armed grade would
/// follow `active_index` into the blank layer and be baked there on the next
/// Save: the user would watch the grade move off the photo and the layer they
/// were actually adjusting would keep its original pixels.
///
/// The data-loss regression is checked through the reset tail rather than the
/// allow-path: after the preview is dropped the add succeeds, the new layer is
/// empty, and the original photo still holds its RAW pixels — proving the grade
/// was never baked anywhere, let alone redirected into the new layer.
///
/// (Binding a preview to the layer it was armed on was considered and CANCELLED;
/// refusal is the mechanism. Do not "fix" a failure here by adding binding.)
fn run_preview_blocks_add_layer_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    const W: i32 = 24;
    const H: i32 = 18;
    const BASE: [u8; 4] = [100, 100, 100, 255];
    const CENTRE: (i32, i32) = (W / 2, H / 2);

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BASE)));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 1);
    let photo_index = canvas.active_layer_index().expect("active layer");

    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(canvas.has_pending_live_adjustments(), "preview must be armed");

    // The user adds a layer while the grade is still armed. This must be refused:
    // the structural layer list is frozen so the grade cannot be redirected.
    let added = canvas.add_empty_layer(Some("New".to_string()));
    flush_gtk_events();
    assert!(
        !added,
        "add_empty_layer must refuse while a live preview is armed; otherwise it \
         steals active_index and the pending grade is baked into the new empty \
         layer on save (silent data loss)"
    );
    assert_eq!(
        canvas.layer_count(),
        1,
        "a refused add must not change the layer count"
    );
    assert_eq!(
        canvas.active_layer_index(),
        Some(photo_index),
        "a refused add must not move the active layer"
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "a refused add must leave the preview armed -- nothing is discarded"
    );

    // Drop the preview: the refusal must be scoped to the ARMED state, not a
    // permanently broken add.
    canvas.reset_live_adjustments();
    flush_gtk_events();
    assert!(!canvas.has_pending_live_adjustments());
    let added_after = canvas.add_empty_layer(Some("New".to_string()));
    flush_gtk_events();
    assert!(
        added_after,
        "add_empty_layer must work again once the preview has been Reset; \
         otherwise the guard is not scoped to the armed state and the layer \
         panel is dead for the rest of the session"
    );
    assert_eq!(
        canvas.layer_count(),
        2,
        "the post-reset add must actually insert a layer"
    );
    let new_index = canvas
        .active_layer_index()
        .expect("the new layer becomes active");
    assert_ne!(new_index, photo_index, "the new layer takes active_index");

    // The data-loss regression, kept without resurrecting the allow-contract:
    // the new layer is EMPTY and the original photo still holds its RAW pixels.
    // Dropping a preview discards it -- it must never have been baked anywhere,
    // and in particular not into the layer the new one was inserted above.
    {
        let mut slot = canvas.imp().layers.borrow_mut();
        let stack = slot.as_mut().expect("stack");
        let mut fresh = stack.layers[new_index].clone_layer().expect("clone new");
        assert_eq!(
            read_surface_pixel(&mut fresh.surface, CENTRE.0, CENTRE.1),
            [0, 0, 0, 0],
            "a freshly added layer must be fully transparent"
        );
        let mut photo = stack.layers[photo_index].clone_layer().expect("clone photo");
        assert_eq!(
            read_surface_pixel(&mut photo.surface, CENTRE.0, CENTRE.1),
            BASE,
            "the photo must still hold its raw pixels: the dropped preview was \
             never baked, so nothing was re-targeted and nothing was lost"
        );
    }

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// The interactive preview must show the adjustment applied EXACTLY ONCE.
///
/// `set_live_adjustments(adj, true)` builds its proxy source through
/// `snapshot_for_live_preview(&adj)`, which already bakes `adj` into the pixels,
/// and then runs `apply_adjustments_to_surface(src, dst, &adj)` on top of that —
/// a second application of the same curve. Nothing in the suite ever sampled
/// `adjustment_proxy_dst`, so 60/60 green tests were blind to it.
///
/// This test reads the proxy destination and compares it against
/// `surface_snapshot()`, which is the verified-correct single application, and
/// then re-previews with a DIFFERENT adjustment at the same generation to prove
/// the source is not a stale already-adjusted buffer.
fn run_preview_proxy_applies_exactly_once_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    // 40x30 single-layer document: `composited_single_layer_mut()` takes the
    // fast path, so the proxy is a 1:1 copy with no downscale to muddle bytes.
    const W: i32 = 40;
    const H: i32 = 30;
    // A midtone on purpose: a dark or clipped value would hide a doubled curve
    // behind saturation, which is exactly how this bug could survive a sloppy test.
    const BASE: [u8; 4] = [100, 100, 100, 255];
    const SAMPLE: (i32, i32) = (W / 2, H / 2);

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BASE)));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 1, "test needs the single-layer fast path");

    // Read one pixel out of the proxy destination. `None` means no proxy has been
    // built yet, which is itself a failure worth naming rather than skipping.
    let proxy_px = |canvas: &LpDrawCanvas, at: (i32, i32)| -> Option<[u8; 4]> {
        let imp = canvas.imp();
        let mut slot = imp.adjustment_proxy_dst.borrow_mut();
        let dst = slot.as_mut()?;
        Some(read_surface_pixel(dst, at.0, at.1))
    };
    let snapshot_px = |canvas: &LpDrawCanvas, at: (i32, i32)| -> [u8; 4] {
        let (data, w, h, stride) = canvas.surface_snapshot().expect("snapshot");
        assert_eq!((w, h), (W, H));
        let stride = stride.max(0) as usize;
        let off = at.1 as usize * stride + at.0 as usize * 4;
        [
            data[off],
            data[off + 1],
            data[off + 2],
            data[off + 3],
        ]
    };

    // ---- Case 1: a single preview must equal ONE application of `adj`. ----
    let adj1 = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj1, true);
    flush_gtk_events();
    assert!(
        canvas.has_pending_live_adjustments(),
        "the preview must be armed"
    );

    let expected1 = snapshot_px(&canvas, SAMPLE);
    let actual1 = proxy_px(&canvas, SAMPLE).expect("a proxy must exist after a preview");
    assert_ne!(
        expected1, BASE,
        "fixture is wrong: exposure 1.0 must move a midtone"
    );
    assert_eq!(
        actual1, expected1,
        "the on-screen proxy must match the document the save path produces; \
         the proxy applies the adjustment twice (src already adjusted, then \
         apply_adjustments_to_surface runs again). proxy={actual1:?} \
         single-application={expected1:?} raw={BASE:?}"
    );

    // ---- Case 2: a second tick at the SAME generation must not stack. ----
    // The proxy cache is keyed by `ProxyCacheKey` (surface generation + active
    // index + layer metadata) and nothing in that key depends on `Adjustments`,
    // so the cached raw proxy groups are reused across ticks. If those groups
    // held already-adjusted pixels, this would produce adj2(adj1(raw)) instead of
    // adj2(raw) and the brighter-then-brighter drift would show up as a mismatch.
    let adj2 = Adjustments {
        exposure: 0.5,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj2, true);
    flush_gtk_events();

    let expected2 = snapshot_px(&canvas, SAMPLE);
    let actual2 = proxy_px(&canvas, SAMPLE).expect("a proxy must exist after a re-preview");
    assert!(
        expected2[0] < expected1[0],
        "fixture is wrong: a weaker exposure must be darker than a stronger one \
         (adj1={expected1:?}, adj2={expected2:?})"
    );
    assert_eq!(
        actual2, expected2,
        "a drag tick at an unchanged generation must render adj2(raw), not \
         adj2(adj1(raw)). proxy={actual2:?} expected adj2(raw)={expected2:?} \
         wrongly-stacked adj2(adj1(raw)) would be brighter than {expected2:?}"
    );

    // ---- Case 3: dropping the preview must invalidate the cached source. ----
    // A later preview must not resurrect adjusted pixels from before the drop.
    canvas.reset_live_adjustments();
    flush_gtk_events();
    assert!(!canvas.has_pending_live_adjustments());
    canvas.set_live_adjustments(adj1, true);
    flush_gtk_events();
    let actual3 = proxy_px(&canvas, SAMPLE).expect("a proxy must exist after re-arming");
    let expected3 = snapshot_px(&canvas, SAMPLE);
    assert_eq!(
        actual3, expected3,
        "re-arming after a drop must rebuild from the raw pixels, not reuse the \
         buffer left over from the previous preview. proxy={actual3:?} \
         expected={expected3:?}"
    );

    canvas.reset_live_adjustments();
    window.close();
    window.destroy();
    flush_gtk_events();
}

/// A blend mode on a layer ABOVE the active one must be honoured by the 60 FPS
/// preview, not only by the full-resolution export.
///
/// THE BUG: the preview pre-composited the layers above the active layer against
/// a TRANSPARENT backdrop. `blend_pixel_premul` skips the blend mode entirely
/// when the backdrop alpha is 0 (the `if ba == 0.0 { sc }` branch), so an
/// above-layer using Multiply/Screen/Overlay blended as if it were Normal. On
/// screen the user saw the un-multiplied colour while Save/Copy produced the
/// multiplied one — the preview stopped describing the document.
///
/// Geometry: a 40x30 canvas, so `proxy_dimensions` keeps the proxy at 1:1 and
/// nothing is resampled. The two paths must therefore agree BIT FOR BIT, which
/// is why this compares with `==` and not with a tolerance.
///   layer 0 (bottom): flat [64,64,64,255] everywhere, Normal
///   layer 1 (ACTIVE): flat [64,64,64,255] everywhere, Normal  <- the adjusted one
///   layer 2 (top):    flat [128,128,128,255] everywhere, Multiply (opacity 1.0)
///
/// Both lower layers are opaque and full-canvas, so the backdrop the top layer
/// sees at every sample point is exactly the ADJUSTED active layer.
///
/// With exposure +1.0 the active layer goes 64 -> ~90. The top layer then
/// MULTIPLIES that backdrop: `90 * 128 / 255 ~= 45`. The buggy preview skipped
/// Multiply and painted the layer as Normal, i.e. it produced ~128 — nearly three
/// times too bright. The expected value is computed from the measured adjusted
/// backdrop at run time, never hardcoded, so a change to the exposure curve
/// cannot silently invalidate the test.
///
/// The cases, all on the same document, so a fix cannot buy one by breaking
/// another:
///
/// 1. top layer hidden — nothing above the active layer. This passed BEFORE the
///    fix and must keep matching.
/// 2. top layer Multiply — THE DISCRIMINATOR: RED before the fix, GREEN after.
/// 3. top layer Normal — the CONTROL: the bright value (~128). Without it the
///    test could pass by simply ignoring the top layer in both directions.
fn run_preview_honours_blend_mode_above_active_layer_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    const W: i32 = 40;
    const H: i32 = 30;
    // Midtone: exposure +1.0 brightens 64 to ~90 without clipping, which leaves
    // the Multiply headroom and makes `90 * 128 / 255 ~= 45` unambiguous.
    const BG: [u8; 4] = [64, 64, 64, 255];
    const ACTIVE: [u8; 4] = [64, 64, 64, 255];
    const TOP: [u8; 4] = [128, 128, 128, 255];
    const SAMPLE: (i32, i32) = (W / 2, H / 2);

    let proxy_px = |canvas: &LpDrawCanvas, at: (i32, i32)| -> Option<[u8; 4]> {
        let imp = canvas.imp();
        let mut slot = imp.adjustment_proxy_dst.borrow_mut();
        let dst = slot.as_mut()?;
        Some(read_surface_pixel(dst, at.0, at.1))
    };
    let snapshot_px = |canvas: &LpDrawCanvas, at: (i32, i32)| -> [u8; 4] {
        let (data, w, h, stride) = canvas.surface_snapshot().expect("snapshot");
        assert_eq!((w, h), (W, H));
        let stride = stride.max(0) as usize;
        let off = at.1 as usize * stride + at.0 as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    };

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BG)));
    // Full-canvas layers, so every sample point is inside all three and the only
    // thing that can differ between proxy and export is the blend maths.
    assert!(canvas.paste_surface_as_layer(
        make_surface(W, H, |_, _| ACTIVE),
        Some("Active".to_string()),
        0,
        0
    ));
    assert!(canvas.paste_surface_as_layer(
        make_surface(W, H, |_, _| TOP),
        Some("Top".to_string()),
        0,
        0
    ));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();

    assert_eq!(canvas.layer_count(), 3, "test needs a 3-layer document");
    assert_eq!(
        canvas.active_layer_index(),
        Some(2),
        "the pasted top layer becomes active"
    );
    // Make the MIDDLE layer the one being adjusted, so the top layer really does
    // sit ABOVE the active layer. No preview is armed yet, so this is legal.
    assert!(canvas.select_layer(1), "selecting the active layer");
    assert_eq!(canvas.active_layer_index(), Some(1));

    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    let arm = || {
        canvas.set_live_adjustments(adj, true);
        flush_gtk_events();
        assert!(
            canvas.has_pending_live_adjustments(),
            "the preview must be armed"
        );
    };
    // The proxy must be 1:1, otherwise `==` would need a resampling tolerance.
    let assert_proxy_is_1_to_1 = || {
        let imp = canvas.imp();
        let slot = imp.adjustment_proxy_dst.borrow();
        let dst = slot.as_ref().expect("a proxy must exist after a preview");
        assert_eq!(
            (dst.width(), dst.height()),
            (W, H),
            "a 40x30 canvas must keep the proxy at 1:1, otherwise the exact \
             comparison below would need a resampling tolerance"
        );
    };

    // ---- Case 1: zero layers above the active layer. The path that already
    // passed; the fix must not regress it. ----
    assert!(
        canvas.set_layer_visible(2, false),
        "hiding the top layer for the no-above-layer baseline"
    );
    arm();
    assert_proxy_is_1_to_1();
    let snap_plain = snapshot_px(&canvas, SAMPLE);
    let proxy_plain = proxy_px(&canvas, SAMPLE).expect("a proxy must exist after a preview");
    assert!(
        snap_plain[0] > ACTIVE[0],
        "fixture is wrong: the previewed active layer must brighten, got {snap_plain:?}"
    );
    assert_eq!(
        proxy_plain, snap_plain,
        "with no layers above the active layer the proxy must match the export \
         exactly. proxy={proxy_plain:?} snapshot={snap_plain:?}"
    );

    // ---- Case 2: the top layer MULTIPLIES the adjusted backdrop. THE
    // DISCRIMINATOR LIVES HERE. Pre-fix the proxy pre-composited the above-group
    // against a TRANSPARENT backdrop, where `blend_pixel_premul`'s `ba == 0`
    // branch skips the mode entirely, so the layer degraded to a Normal paint.
    assert!(
        canvas.set_layer_visible(2, true),
        "showing the top layer again"
    );
    assert!(
        canvas.set_layer_blend_mode(2, BlendMode::Multiply),
        "arming the Multiply layer"
    );
    arm();
    let snap_mult = snapshot_px(&canvas, SAMPLE);
    let proxy_mult = proxy_px(&canvas, SAMPLE).expect("a proxy must exist after a re-preview");

    // Expected value derived from the MEASURED adjusted backdrop, not hardcoded,
    // so a change to the exposure curve cannot silently invalidate the fixture.
    let expected_mult = ((snap_plain[0] as f64) * (TOP[0] as f64) / 255.0).round() as i32;

    // Pin the ROOT CAUSE through the very blender both paths use: over a
    // TRANSPARENT backdrop the mode is dropped and the source comes back
    // unchanged. That is exactly the byte triple the pre-fix preview produced.
    let over_transparent = blend_pixel_premul([0, 0, 0, 0], TOP, 1.0, BlendMode::Multiply);
    let over_real_backdrop = blend_pixel_premul(snap_plain, TOP, 1.0, BlendMode::Multiply);
    assert_eq!(
        over_transparent, TOP,
        "the buggy pre-composite is a transparent backdrop, where the blender \
         drops the mode and returns the source unchanged"
    );
    assert_eq!(
        over_real_backdrop, proxy_mult,
        "the proxy must equal what the blender produces over the REAL backdrop \
         ({snap_plain:?}); got proxy={proxy_mult:?} blender={over_real_backdrop:?} \
         buggy-transparent-backdrop={over_transparent:?}"
    );
    // Reproduce the OLD preview end to end, with the same blender the old code
    // used: pre-composite `above` against a transparent canvas, then blit that
    // group Normal over the result. This is the value the test would have read
    // before the fix, and it must NOT satisfy the assertion below.
    let buggy_composite = blend_pixel_premul(snap_plain, over_transparent, 1.0, BlendMode::Normal);
    assert_eq!(
        buggy_composite, TOP,
        "the pre-fix preview produced the plain paint of the top layer here"
    );
    assert_ne!(
        proxy_mult, buggy_composite,
        "the proxy must not reproduce the pre-fix value ({buggy_composite:?}): that \
         is `above` pre-composited against a transparent backdrop and blitted \
         Normal, which drops the Multiply entirely"
    );

    // THE SINGLE DISCRIMINATOR: the proxy must carry the MULTIPLIED value, not
    // the plain paint of the top layer.
    assert!(
        (proxy_mult[0] as i32 - expected_mult).abs() <= 1,
        "the preview must show the MULTIPLIED result (~{expected_mult} = \
         backdrop {} * top {} / 255), NOT the plain paint of the top layer \
         (~{}). proxy={proxy_mult:?} backdrop={snap_plain:?} top={TOP:?}. If the \
         proxy reads ~{} instead, the above-layer's blend mode was skipped.",
        snap_plain[0],
        TOP[0],
        TOP[0],
        TOP[0]
    );
    // Both paths must agree — the contract this whole batch exists to guarantee.
    assert_eq!(
        proxy_mult, snap_mult,
        "the on-screen proxy must show the same pixels the export produces. \
         proxy={proxy_mult:?} snapshot={snap_mult:?} (a Normal paint of the top \
         layer would be ~{TOP:?})"
    );
    // Direction, so the two sides cannot be wrong in the same direction.
    assert!(
        snap_mult[0] + 20 < snap_plain[0],
        "Multiply must DARKEN: with the top layer {snap_mult:?} vs without it \
         {snap_plain:?}"
    );

    // ---- Case 3: the NORMAL control. Same three layers, same blend position,
    // only the mode differs. This is what stops the test passing by both
    // branches being wrong: if the top layer were ignored entirely, case 2's
    // dark value would be wrong here too.
    assert!(
        canvas.set_layer_blend_mode(2, BlendMode::Normal),
        "switching the top layer to Normal"
    );
    arm();
    let snap_normal = snapshot_px(&canvas, SAMPLE);
    let proxy_normal = proxy_px(&canvas, SAMPLE).expect("a proxy must exist after a re-preview");
    assert_eq!(
        proxy_normal, snap_normal,
        "the proxy must follow a blend-mode change on an above-layer, not just a \
         visibility change. proxy={proxy_normal:?} snapshot={snap_normal:?}"
    );
    assert_eq!(
        proxy_normal, TOP,
        "with Normal on top the opaque top layer must REPLACE the backdrop, so the \
         pixel is the bright {} -- the control that proves case 2's dark value \
         comes from the Multiply and not from the top layer being ignored. \
         proxy={proxy_normal:?} multiply-case={proxy_mult:?}",
        TOP[0]
    );
    assert!(
        proxy_normal[0] > proxy_mult[0] + 20,
        "Normal ({proxy_normal:?}) must be far brighter than Multiply \
         ({proxy_mult:?}); if they are close, the mode is not reaching the proxy"
    );

    // Leave the canvas clean.
    canvas.set_layer_blend_mode(2, BlendMode::Multiply);
    canvas.reset_live_adjustments();
    flush_gtk_events();
    assert!(!canvas.has_pending_live_adjustments());

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// Counts `preview-blocked` emissions for the lifetime of the returned closure.
///
/// The Layers/Adjustments panels connect to exactly this signal to raise their
/// toast, so a refusal that stays silent is a UI regression even when the guard
/// itself is correct. Returning the counter lets each test assert the EXACT
/// number of refusals it caused, rather than "at least one".
fn count_preview_blocked(canvas: &LpDrawCanvas) -> std::rc::Rc<std::cell::Cell<u32>> {
    let blocked = std::rc::Rc::new(std::cell::Cell::new(0u32));
    canvas.connect_local("preview-blocked", false, {
        let blocked = std::rc::Rc::clone(&blocked);
        move |_| {
            blocked.set(blocked.get() + 1);
            None
        }
    });
    blocked
}

/// A stack-mutating undo entry has to exist before undo/redo can be refused:
/// without one, `undo()` would be a no-op for reasons that have nothing to do
/// with the preview. `paste_surface_as_layer` pushes an `UndoLayerStack`.
///
/// Reading the stack length (rather than "did a pixel change") is what proves no
/// undo step was CONSUMED — the refusal must leave the history exactly as it was.
fn undo_depth(canvas: &LpDrawCanvas) -> usize {
    canvas.imp().history.borrow().undo_stack.len()
}

fn redo_depth(canvas: &LpDrawCanvas) -> usize {
    canvas.imp().history.borrow().redo_stack.len()
}

/// While a live preview is armed, `undo()` must be REFUSED.
///
/// FINAL CONTRACT (user's decision): a preview edit and an undo are mutually
/// exclusive. `UndoLayerStack` swaps in a WHOLE different stack, including a
/// different `active_index`. If undo were allowed to run, the armed grade would
/// still be pending but `active_index` would now point at some other layer, so
/// the next Save would bake the user's grade onto pixels they never previewed —
/// silent data loss. Worse, `apply_layer_undo_outcome` clears the proxy, leaving
/// an ARMED BUT INVISIBLE preview: the panel says "you have unapplied changes"
/// while the canvas shows nothing of it.
///
/// So the refusal has to satisfy four things at once, all asserted below:
///   1. no undo step is consumed;
///   2. `active_index` does not move;
///   3. the preview is still armed AND still visible (the proxy texture survives —
///      this is the "armed but invisible" assertion);
///   4. the document's pixels are untouched.
///
/// Then the honesty gate: after Reset, the same undo() call must work, proving
/// the refusal is scoped to the armed state and undo is not permanently broken.
///
/// The test is expected to be RED until `undo()` starts with
/// `refuses_while_preview_armed()`, and to fail again if that guard is removed.
fn run_preview_blocks_undo_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    const W: i32 = 24;
    const H: i32 = 18;
    const BASE: [u8; 4] = [100, 100, 100, 255];
    const TOP: [u8; 4] = [200, 40, 40, 255];
    const CENTRE: (i32, i32) = (W / 2, H / 2);

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BASE)));
    // A real stack-mutating undo entry, so undo() has something to swap.
    assert!(canvas.paste_surface_as_layer(
        make_surface(W, H, |_, _| TOP),
        Some("Top".to_string()),
        0,
        0
    ));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 2);
    let active_before = canvas.active_layer_index().expect("active layer");
    assert_eq!(active_before, 1, "the pasted layer is active");
    let depth_before = undo_depth(&canvas);
    assert!(
        depth_before > 0,
        "fixture is wrong: undo needs a stack-mutating entry to swap"
    );

    let blocked = count_preview_blocked(&canvas);
    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(canvas.has_pending_live_adjustments(), "preview must be armed");
    // Pixels the user is looking at with the grade applied; must survive the
    // refusal untouched.
    let graded_before = canvas
        .surface_snapshot()
        .map(|(d, _w, _h, s)| {
            let off = CENTRE.1 as usize * s.max(0) as usize + CENTRE.0 as usize * 4;
            [d[off], d[off + 1], d[off + 2], d[off + 3]]
        })
        .expect("snapshot");

    canvas.undo();
    flush_gtk_events();

    // 1. no undo step consumed.
    assert_eq!(
        undo_depth(&canvas),
        depth_before,
        "a refused undo must not consume an undo entry; otherwise Ctrl+Z silently \
         eats a step the user never got back"
    );
    // 2. the active layer did not move.
    assert_eq!(
        canvas.active_layer_index(),
        Some(active_before),
        "a refused undo must not change active_index; a stack swap under an armed \
         preview re-targets the grade onto a layer the user never previewed"
    );
    // 3. the preview is still armed.
    assert!(
        canvas.has_pending_live_adjustments(),
        "a refused undo must leave the preview armed -- never silently discarded"
    );
    // 3b. ...and still VISIBLE. This is the "armed but invisible" bug: the undo
    // path runs `apply_layer_undo_outcome`, which clears the proxy. Dropping the
    // proxy while `adjustments` stays armed leaves a pending edit the canvas does
    // not show and Save would still bake. Asserting the texture directly is the
    // real invariant: it is what the draw path blits.
    assert!(
        canvas.imp().adjustment_proxy_texture.borrow().is_some(),
        "a refused undo must not leave the preview ARMED BUT INVISIBLE: the proxy \
         texture is gone, so the panel reports unapplied changes the canvas no \
         longer shows, and Save would bake a grade the user could not see"
    );
    // 4. the document's pixels are untouched.
    let graded_after = canvas
        .surface_snapshot()
        .map(|(d, _w, _h, s)| {
            let off = CENTRE.1 as usize * s.max(0) as usize + CENTRE.0 as usize * 4;
            [d[off], d[off + 1], d[off + 2], d[off + 3]]
        })
        .expect("snapshot");
    assert_eq!(
        graded_after, graded_before,
        "a refused undo must not change a single pixel: before={graded_before:?} \
         after={graded_after:?}"
    );
    assert_eq!(
        blocked.get(),
        1,
        "a refused undo must emit `preview-blocked` exactly once so the UI can \
         toast; a silent refusal is an unexplained dead Ctrl+Z"
    );

    // The refusal is scoped to the armed state, not permanent.
    canvas.reset_live_adjustments();
    flush_gtk_events();
    assert!(!canvas.has_pending_live_adjustments());
    canvas.undo();
    flush_gtk_events();
    assert!(
        undo_depth(&canvas) < depth_before,
        "undo must work again once the preview has been Reset; otherwise the \
         refusal is not scoped to the armed state and Ctrl+Z is dead for good"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// While a live preview is armed, `redo()` must be REFUSED — same contract, same
/// reasons as [`run_preview_blocks_undo_check`].
///
/// `redo_layers` restores a whole stack, so it moves `active_index` and clears
/// the proxy exactly as undo does. The one extra setup redo needs is a redo
/// entry, which an undo provides; the undo is performed BEFORE the preview is
/// armed so it is not itself refused.
fn run_preview_blocks_redo_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    const W: i32 = 24;
    const H: i32 = 18;
    const BASE: [u8; 4] = [100, 100, 100, 255];
    const TOP: [u8; 4] = [200, 40, 40, 255];
    const CENTRE: (i32, i32) = (W / 2, H / 2);

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BASE)));
    assert!(canvas.paste_surface_as_layer(
        make_surface(W, H, |_, _| TOP),
        Some("Top".to_string()),
        0,
        0
    ));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();

    // Populate the redo stack while nothing is armed, so the undo below is a
    // normal, allowed undo.
    assert_eq!(canvas.layer_count(), 2);
    canvas.undo();
    flush_gtk_events();
    assert_eq!(
        canvas.layer_count(),
        1,
        "the undo must really have run: redo needs an entry to restore"
    );
    let active_before = canvas.active_layer_index().expect("active layer");
    let redo_before = redo_depth(&canvas);
    assert_eq!(
        redo_before, 1,
        "fixture is wrong: the allowed undo must have produced exactly one \
         redo entry for the refusal to protect"
    );

    let blocked = count_preview_blocked(&canvas);
    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(canvas.has_pending_live_adjustments(), "preview must be armed");
    let graded_before = canvas
        .surface_snapshot()
        .map(|(d, _w, _h, s)| {
            let off = CENTRE.1 as usize * s.max(0) as usize + CENTRE.0 as usize * 4;
            [d[off], d[off + 1], d[off + 2], d[off + 3]]
        })
        .expect("snapshot");

    canvas.redo();
    flush_gtk_events();

    assert_eq!(
        canvas.layer_count(),
        1,
        "a refused redo must not restore the stack -- the layer count must not move"
    );
    assert_eq!(
        redo_depth(&canvas),
        redo_before,
        "a refused redo must not consume the redo entry; otherwise Shift+Ctrl+Z \
         silently eats the step it refused to perform"
    );
    assert_eq!(
        canvas.active_layer_index(),
        Some(active_before),
        "a refused redo must not change active_index"
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "a refused redo must leave the preview armed"
    );
    assert!(
        canvas.imp().adjustment_proxy_texture.borrow().is_some(),
        "a refused redo must not leave the preview ARMED BUT INVISIBLE (proxy \
         texture cleared while the adjustment stays pending)"
    );
    let graded_after = canvas
        .surface_snapshot()
        .map(|(d, _w, _h, s)| {
            let off = CENTRE.1 as usize * s.max(0) as usize + CENTRE.0 as usize * 4;
            [d[off], d[off + 1], d[off + 2], d[off + 3]]
        })
        .expect("snapshot");
    assert_eq!(
        graded_after, graded_before,
        "a refused redo must not change a single pixel"
    );
    assert_eq!(
        blocked.get(),
        1,
        "a refused redo must emit `preview-blocked` exactly once"
    );

    // Scoped, not permanent.
    canvas.reset_live_adjustments();
    flush_gtk_events();
    canvas.redo();
    flush_gtk_events();
    assert_eq!(
        canvas.layer_count(),
        2,
        "redo must work again once the preview has been Reset"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// Reviewer M1: every other pixel test in this file uses a 40x30 document, where
/// `proxy_dimensions` never downscales and therefore every scale factor is
/// exactly 1.0. Both the offset scaling and `scale_surface_to_dims`' real
/// resampling branch are untested — a bug that only shows up when `s != 1` would
/// pass the entire suite.
///
/// Geometry: 4000x3000 canvas, proxy capped at 1280 on the longest side, so
/// `s = 1280/4000 = 0.32` (and 3000 * 0.32 = 960 exactly). The active layer is
/// 400x300 at (800, 600), which in proxy space must be 128x96 at (256, 192).
///
/// Assertions, in increasing strength:
/// 1. the proxy is 1280x960 — NOT the canvas size. This is what catches a proxy
///    that silently skipped downscaling.
/// 2. a pixel at the CENTRE of the scaled box is the adjusted FG value. The
///    centre is chosen deliberately: a bilinear downscale of a flat region is
///    exact there, while edge pixels legitimately blend with the backdrop.
/// 3. a pixel just OUTSIDE the box is the BG value — and, because the adjustment
///    applies to the active layer ONLY, it is the UNADJUSTED BG. If the preview
///    adjusted the whole composite instead of the active layer, this pixel would
///    be brightened and the test fails.
/// 4. the offset scaling itself: a pixel inside the box but just below its top
///    edge is adjusted, while a pixel just above it is not. A wrong offset scale
///    (e.g. the unscaled 800,600) would put the box somewhere else entirely.
fn run_preview_proxy_downscale_geometry_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    const W: i32 = 4000;
    const H: i32 = 3000;
    const BOX_W: i32 = 400;
    const BOX_H: i32 = 300;
    const BOX_X: i32 = 800;
    const BOX_Y: i32 = 600;
    const BG: [u8; 4] = [60, 60, 60, 255];
    const FG: [u8; 4] = [100, 100, 100, 255];

    // Proxy space, derived from the real rule: cap 1280 on the longest side.
    const PROXY_W: i32 = 1280;
    const PROXY_H: i32 = 960;
    // 800 * 0.32 = 256, 600 * 0.32 = 192, 400 * 0.32 = 128, 300 * 0.32 = 96.
    const PX0: i32 = 256;
    const PY0: i32 = 192;
    const PW: i32 = 128;
    const PH: i32 = 96;

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BG)));
    assert!(canvas.paste_surface_as_layer(
        make_surface(BOX_W, BOX_H, |_, _| FG),
        Some("Box".to_string()),
        BOX_X,
        BOX_Y
    ));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 2, "BG + the box layer");
    assert_eq!(
        canvas.active_layer_index(),
        Some(1),
        "the pasted box must be the active layer -- adjustments apply to it only"
    );

    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(canvas.has_pending_live_adjustments(), "preview must be armed");

    let (proxy_dims, px) = {
        let imp = canvas.imp();
        let mut slot = imp.adjustment_proxy_dst.borrow_mut();
        let dst = slot.as_mut().expect("a proxy must exist after a preview");
        let dims = (dst.width(), dst.height());
        let mut px = |at: (i32, i32)| read_surface_pixel(dst, at.0, at.1);
        (
            dims,
            [
                // centre of the scaled box
                px((PX0 + PW / 2, PY0 + PH / 2)),
                // just outside the box, left of it, vertically centred
                px((PX0 - 8, PY0 + PH / 2)),
                // just above the box, horizontally centred
                px((PX0 + PW / 2, PY0 - 8)),
                // just inside the box, near its top-left, past the bilinear edge
                px((PX0 + 4, PY0 + 4)),
            ],
        )
    };

    // 1. The proxy really did downscale.
    assert_eq!(
        proxy_dims,
        (PROXY_W, PROXY_H),
        "a 4000x3000 canvas must preview at 1280x960 (scale 0.32), not at canvas \
         size and not at the layer's size; got {proxy_dims:?}"
    );

    let [inside, outside, above, inside_corner] = px;

    // 2. Inside the box: the adjusted FG. Exposure +1.0 moves 100 -> ~138, so
    // asserting "brighter than raw FG" is enough to prove the adjustment landed
    // in the RIGHT place; the exact curve is covered elsewhere.
    assert!(
        inside[0] > FG[0] + 10,
        "the adjusted active layer must brighten inside the scaled box at \
         ({},{}) (box at {PX0},{PY0} size {PW}x{PH}); got {inside:?} vs raw FG \
         {FG:?}",
        PX0 + PW / 2,
        PY0 + PH / 2
    );
    assert!(
        inside_corner[0] > FG[0] + 10,
        "the scaled box must extend to its top-left corner, not just its centre: \
         got {inside_corner:?} at ({},{})",
        PX0 + 4,
        PY0 + 4
    );

    // 3. Outside the box: the UNADJUSTED background. The adjustment applies to
    // the active layer only, so a preview that graded the whole composite shows
    // up here as a brightened pixel.
    assert_eq!(
        outside, BG,
        "a pixel left of the scaled box at ({},{}) must stay the UNADJUSTED \
         background {BG:?}: the preview grades the active layer only. got \
         {outside:?}",
        PX0 - 8,
        PY0 + PH / 2
    );
    assert_eq!(
        above, BG,
        "a pixel above the scaled box at ({},{}) must stay the UNADJUSTED \
         background {BG:?}; got {above:?}",
        PX0 + PW / 2,
        PY0 - 8
    );

    // 4. The offset scaling: the boundary sits at the scaled position. If the
    // offset were used unscaled (800,600) the box would start far to the right
    // and this near-left-edge sample would be background instead.
    assert_ne!(
        inside_corner, BG,
        "the box must START at x={PX0} in proxy space (800 * 0.32); a pixel at \
         x={} being background would mean the offset was not scaled",
        PX0 + 4
    );

    canvas.reset_live_adjustments();
    window.close();
    window.destroy();
    flush_gtk_events();
}

/// Reviewer H1: "Auto-Select layer under cursor" must not bypass the preview guard.
///
/// THE BUG: this is the one path that does not go through `mutate_layers`, so it
/// used to call `LayerStack::select_layer` DIRECTLY on the stack. With Auto-Select
/// on, a plain click on the canvas therefore moved `active_index` even while a
/// preview was armed — the grade silently re-targeted onto a layer the user never
/// previewed, and Apply/Save then baked it into those pixels. Every other
/// structural op was already guarded; this one was reachable from a single click.
///
/// The fix routes the call through the guarded `select_layer` wrapper, which
/// refuses and emits `preview-blocked`. The test drives the REAL entry point the
/// UI uses (`handle_drag_begin`, the same call the pointer gesture makes) at a
/// widget point that hit-tests to layer 0, so it exercises the whole chain:
/// fit() -> hit_test_layer -> guarded select_layer.
///
/// Both halves matter:
///  1. with a preview armed the click is REFUSED (active_index stays 1);
///  2. after Reset the SAME click DOES select layer 0.
///
/// Half 2 is what stops someone "fixing" this by disabling auto-select: that
/// would pass half 1 and fail here.
fn run_preview_blocks_auto_select_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    const W: i32 = 24;
    const H: i32 = 18;
    const BG: [u8; 4] = [60, 60, 60, 255];
    const FG: [u8; 4] = [100, 100, 100, 255];
    const BOX_W: i32 = 8;
    const BOX_H: i32 = 6;
    const BOX_X: i32 = 8;
    const BOX_Y: i32 = 6;
    // A point OUTSIDE the box, so the only layer with an opaque pixel there is
    // layer 0 (the full-canvas background).
    const ON_BACKGROUND: (i32, i32) = (2, 2);
    const IN_BOX_CENTRE: (i32, i32) = (BOX_X + BOX_W / 2, BOX_Y + BOX_H / 2);

    assert!(canvas.load_surface(make_surface(W, H, |_, _| BG)));
    assert!(canvas.paste_surface_as_layer(
        make_surface(BOX_W, BOX_H, |_, _| FG),
        Some("Box".to_string()),
        BOX_X,
        BOX_Y
    ));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 2, "BG + box");
    assert_eq!(
        canvas.active_layer_index(),
        Some(1),
        "the pasted box must start active -- it is the layer the grade targets"
    );

    // Image -> widget coordinates through the canvas's OWN transform, so the
    // gesture lands where the user's pointer would and no magic scale is baked
    // into the test.
    let widget_point = |canvas: &LpDrawCanvas, (ix, iy): (i32, i32)| -> (f64, f64) {
        let (scale, ox, oy) = canvas.imp().fit().expect("the canvas must be laid out");
        (ox + ix as f64 * scale, oy + iy as f64 * scale)
    };

    // Fixture guard: the point really does hit layer 0. Without this the test
    // could pass for the wrong reason -- a point that hit nothing would leave
    // active_index alone and look like a successful refusal.
    let hit = {
        let mut slot = canvas.imp().layers.borrow_mut();
        slot.as_mut()
            .and_then(|stack| stack.hit_test_layer(ON_BACKGROUND.0 as f64, ON_BACKGROUND.1 as f64))
    };
    assert_eq!(
        hit,
        Some(0),
        "fixture is wrong: the drag point {ON_BACKGROUND:?} must hit-test to layer 0 \
         (the background), otherwise nothing would auto-select and the refusal \
         assertions below would pass vacuously"
    );

    canvas.set_auto_select_layer(true);
    assert!(canvas.auto_select_layer(), "auto-select must be ON");
    canvas.set_tool(DrawTool::Move);

    let blocked = count_preview_blocked(&canvas);
    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(canvas.has_pending_live_adjustments(), "preview must be armed");

    let graded_before = canvas.imp().adjustment_proxy_texture.borrow().is_some();
    assert!(graded_before, "the preview must be visible before the click");
    let centre_before = {
        let (data, _w, _h, stride) = canvas.surface_snapshot().expect("snapshot");
        let stride = stride.max(0) as usize;
        let off = IN_BOX_CENTRE.1 as usize * stride + IN_BOX_CENTRE.0 as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    };
    assert!(
        centre_before[0] > FG[0] + 10,
        "fixture is wrong: the previewed box must brighten, got {centre_before:?}"
    );

    // ---- Half 1: the auto-select click must be REFUSED. ----
    let (wx, wy) = widget_point(&canvas, ON_BACKGROUND);
    canvas.imp().handle_drag_begin(wx, wy);
    flush_gtk_events();
    canvas.imp().handle_drag_end(0., 0., false);
    flush_gtk_events();

    assert_eq!(
        canvas.active_layer_index(),
        Some(1),
        "auto-select must NOT move active_index while a live preview is armed; \
         this path skipped the guarded wrapper, so the armed grade silently \
         re-targeted onto layer 0 -- a layer the user never previewed -- and \
         Save would bake it there. THE assertion that fires on the pre-fix code."
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "a refused auto-select must leave the preview armed, never discarded"
    );
    assert!(
        canvas.imp().adjustment_proxy_texture.borrow().is_some(),
        "a refused auto-select must not leave the preview ARMED BUT INVISIBLE: \
         the grade must still be on screen"
    );
    let centre_after = {
        let (data, _w, _h, stride) = canvas.surface_snapshot().expect("snapshot");
        let stride = stride.max(0) as usize;
        let off = IN_BOX_CENTRE.1 as usize * stride + IN_BOX_CENTRE.0 as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    };
    assert_eq!(
        centre_after, centre_before,
        "a refused auto-select must not change a pixel: the preview must still \
         render over the ORIGINAL layer. before={centre_before:?} \
         after={centre_after:?}"
    );
    assert_eq!(
        blocked.get(),
        1,
        "a refused auto-select must emit `preview-blocked` exactly once so the UI \
         can toast; a silent refusal is an unexplained dead click"
    );

    // ---- Half 2: the guard lifts with the preview. ----
    canvas.reset_live_adjustments();
    flush_gtk_events();
    assert!(!canvas.has_pending_live_adjustments());

    let (wx, wy) = widget_point(&canvas, ON_BACKGROUND);
    canvas.imp().handle_drag_begin(wx, wy);
    flush_gtk_events();
    canvas.imp().handle_drag_end(0., 0., false);
    flush_gtk_events();
    assert_eq!(
        canvas.active_layer_index(),
        Some(0),
        "the SAME click must select layer 0 once the preview has been Reset: the \
         guard is scoped to the armed state. If this fails, someone 'fixed' the \
         bypass by disabling auto-select instead of guarding it"
    );
    assert_eq!(
        blocked.get(),
        1,
        "the allowed auto-select must not emit `preview-blocked`"
    );
    canvas.set_auto_select_layer(false);
    window.close();
    window.destroy();
    flush_gtk_events();
}

/// Reviewer M3: an armed preview must be REBUILT after a transform, not left stale.
///
/// THE BUG: `mark_changed()` only bumps `surface_generation`, which invalidates
/// the cached proxy KEY. The proxy itself is rebuilt only inside
/// `set_live_adjustments`, so after a rotate/flip the OLD-orientation texture kept
/// being blitted into the NEW image rect — the draw path blits it with no
/// dimension check. The user rotated and the screen still showed the un-rotated
/// image, while Apply and Save were correct. The preview stopped describing the
/// document, which is the one contract this whole batch exists to guarantee.
///
/// The fixture is deliberately ASYMMETRIC on a non-square canvas, because a flat
/// fill cannot show that a rotation happened at all:
///   - the left half is FG, the right half is BG (so a rotate moves the halves);
///   - a small MARKER block distinguishes top from bottom, so a 90 degree turn is
///     detectable from a single pixel.
///
/// Three cases:
///
/// A. Rotate 90 while armed — the proxy must be rebuilt to the ROTATED dimensions.
///    This is the assertion that fires on the pre-fix code: the stale texture
///    still reports the old dims.
/// B. Flip H while armed — dims do not change, so the assertion is that the MARKER
///    MOVED and is still adjusted. This catches a "fix" that rebuilds the shape
///    but not the pixels.
/// C. No preview armed — a transform must not conjure a proxy out of nothing, so
///    `rebuild_live_preview` has to early-return.
fn run_preview_rebuilds_after_transform_check() {
    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    // Non-square, so swapping the axes is unambiguous.
    const W: i32 = 24;
    const H: i32 = 18;
    const BG: [u8; 4] = [40, 40, 40, 255];
    const FG: [u8; 4] = [100, 100, 100, 255];
    // A marker block in the TOP-RIGHT corner of the left-half field. Under a
    // clockwise 90 degree turn it moves to the BOTTOM-RIGHT.
    const MARK_V: [u8; 4] = [200, 200, 200, 255];
    const MARK_X: i32 = W / 4 - 2;
    const MARK_Y: i32 = 2;
    // Marker pixel before the rotate: top-right of the left half.
    const MARK_BEFORE: (i32, i32) = (MARK_X, MARK_Y);
    // After rotate_90(true), (x, y) -> (H - 1 - y, x).
    const MARK_AFTER_CW: (i32, i32) = (H - 1 - MARK_Y, MARK_X);

    // left half FG (with the marker inside it), right half BG.
    assert!(canvas.load_surface(make_surface(W, H, |x, _y| {
        if x == MARK_X && _y == MARK_Y {
            MARK_V
        } else if x < W / 2 {
            FG
        } else {
            BG
        }
    })));
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 1);

    let proxy_dims = |canvas: &LpDrawCanvas| -> Option<(i32, i32)> {
        let imp = canvas.imp();
        let slot = imp.adjustment_proxy_dst.borrow();
        slot.as_ref().map(|d| (d.width(), d.height()))
    };
    let proxy_has_texture = |canvas: &LpDrawCanvas| -> bool {
        canvas.imp().adjustment_proxy_texture.borrow().is_some()
    };
    let snapshot_px = |canvas: &LpDrawCanvas, at: (i32, i32)| -> [u8; 4] {
        let (data, w, h, stride) = canvas.surface_snapshot().expect("snapshot");
        assert!(
            at.0 < w && at.1 < h,
            "sample point {at:?} is outside the {w}x{h} document"
        );
        let stride = stride.max(0) as usize;
        let off = at.1 as usize * stride + at.0 as usize * 4;
        [data[off], data[off + 1], data[off + 2], data[off + 3]]
    };

    // Fixture guard: the marker really is distinguishable at both positions, so
    // the flip/rotate assertions cannot pass vacuously.
    assert_eq!(
        snapshot_px(&canvas, MARK_BEFORE),
        MARK_V,
        "fixture is wrong: the marker must be at {MARK_BEFORE:?} before any transform"
    );

    let adj = Adjustments {
        exposure: 1.0,
        ..Adjustments::default()
    };

    // ---- A. Rotate 90 while armed. ----
    canvas.set_live_adjustments(adj, true);
    flush_gtk_events();
    assert!(canvas.has_pending_live_adjustments(), "preview must be armed");
    assert!(proxy_has_texture(&canvas), "the preview must be visible");
    let dims_before = proxy_dims(&canvas).expect("a proxy must exist");
    assert_eq!(
        dims_before,
        (W, H),
        "fixture: a {W}x{H} canvas must preview 1:1 before the rotation"
    );

    assert!(canvas.rotate_90(true), "the rotation must succeed");
    flush_gtk_events();
    assert_eq!(
        canvas.canvas_dimensions(),
        Some((H, W)),
        "the document must really have rotated: its dims swap to {H}x{W}"
    );

    // THE ASSERTION THAT FIRES ON THE PRE-FIX CODE. The proxy is a cached
    // texture; if it is not rebuilt it still carries the OLD shape and gets
    // stretched into the new image rect, so the screen shows the un-rotated image.
    let dims_after = proxy_dims(&canvas);
    assert_eq!(
        dims_after,
        Some((H, W)),
        "after a 90 degree rotation the proxy must be rebuilt to the ROTATED dims \
         ({H}x{W}); got {dims_after:?} (pre-fix it stays {dims_before:?}, the old \
         orientation, and is blitted into the new image rect)"
    );
    // The fix must REBUILD, not drop. Dropping the proxy while `adjustments` stays
    // armed would leave an armed-but-invisible edit for Save to bake.
    assert!(
        canvas.has_pending_live_adjustments(),
        "a transform must keep the preview ARMED -- the fix rebuilds, it does not \
         discard the user's grade"
    );
    assert!(
        proxy_has_texture(&canvas),
        "a transform must leave the preview VISIBLE: an armed-but-invisible preview \
         is an edit the user cannot see that Save would still bake"
    );

    // The rebuild must re-apply the grade to the ROTATED pixels, not leave them
    // raw. Same sample in rotated coordinates: the marker's new home must be the
    // adjusted marker, and the left-half field must be adjusted FG.
    let marker_after = snapshot_px(&canvas, MARK_AFTER_CW);
    assert!(
        marker_after[0] > MARK_V[0] - 4,
        "the marker must have MOVED to {MARK_AFTER_CW:?} and still be the (adjusted) \
         marker, got {marker_after:?} vs raw {MARK_V:?}"
    );
    let field_after = snapshot_px(&canvas, (W / 2 - 1, H / 2));
    assert!(
        field_after[0] > FG[0] + 10,
        "the rotated FG field must be the ADJUSTED value, not raw {FG:?}: the \
         rebuild has to re-apply the grade to the new pixels. got {field_after:?}"
    );

    // ---- B. Flip H while armed. Dims do not change, so assert the MARKER MOVED. ----
    // Rebuild the pre-flip geometry by rotating back, so the marker sits where the
    // flip assertion expects it.
    assert!(canvas.rotate_90(false), "rotate back to the start");
    flush_gtk_events();
    assert_eq!(canvas.canvas_dimensions(), Some((W, H)));
    let dims_before_flip = proxy_dims(&canvas).expect("a proxy must exist");
    assert_eq!(dims_before_flip, (W, H), "a {W}x{H} canvas previews 1:1");

    // The preview is armed, so `surface_snapshot()` returns ADJUSTED pixels -- the
    // marker is brighter than its raw MARK_V, not equal to it. So "is the marker
    // here?" is asked as a brightness question, not an equality one.
    let marker_present = |canvas: &LpDrawCanvas, at: (i32, i32)| -> bool {
        snapshot_px(canvas, at)[0] >= MARK_V[0]
    };
    assert!(
        marker_present(&canvas, MARK_BEFORE),
        "fixture: the marker must be back at {MARK_BEFORE:?} after rotating back, \
         got {:?}",
        snapshot_px(&canvas, MARK_BEFORE)
    );
    // Where the marker lands under a horizontal mirror.
    const MARK_AFTER_FLIP: (i32, i32) = (W - 1 - MARK_X, MARK_Y);
    assert!(
        !marker_present(&canvas, MARK_AFTER_FLIP),
        "fixture is wrong: the marker's post-flip home must not already hold the \
         marker, got {:?}",
        snapshot_px(&canvas, MARK_AFTER_FLIP)
    );

    assert!(canvas.flip_horizontal(), "the flip must succeed");
    flush_gtk_events();

    let flipped_marker = snapshot_px(&canvas, MARK_AFTER_FLIP);
    assert!(
        flipped_marker[0] > MARK_V[0] - 4,
        "the marker must MOVE to {MARK_AFTER_FLIP:?} after flip_horizontal; got \
         {flipped_marker:?}. A flip that does not rebuild the proxy leaves the \
         screen unchanged, which looks like the flip did nothing"
    );
    let vacated = snapshot_px(&canvas, MARK_BEFORE);
    assert!(
        vacated[0] < MARK_V[0] - 20,
        "the marker's old home {MARK_BEFORE:?} must be vacated by the flip; got \
         {vacated:?}"
    );
    assert!(
        canvas.has_pending_live_adjustments(),
        "a flip must keep the preview armed"
    );
    assert!(
        proxy_has_texture(&canvas),
        "a flip must leave the preview visible"
    );
    assert_eq!(
        proxy_dims(&canvas),
        Some((W, H)),
        "a flip must not change the proxy dimensions"
    );

    // ---- C. No preview armed: a transform must not create a proxy. ----
    canvas.reset_live_adjustments();
    flush_gtk_events();
    assert!(!canvas.has_pending_live_adjustments());
    assert!(
        !proxy_has_texture(&canvas),
        "fixture: dropping the preview must clear the proxy texture"
    );

    assert!(canvas.rotate_90(true), "rotating with no preview armed");
    flush_gtk_events();
    assert_eq!(canvas.canvas_dimensions(), Some((H, W)));
    assert!(
        !proxy_has_texture(&canvas),
        "a transform with NO preview armed must not create a proxy texture: \
         `rebuild_live_preview` must early-return on an identity adjustment, \
         otherwise a transform would arm an edit the user never made"
    );
    assert!(
        !canvas.has_pending_live_adjustments(),
        "a transform must not arm a preview out of nothing"
    );
    assert_eq!(
        proxy_dims(&canvas),
        None,
        "no proxy surface may be allocated when nothing is pending"
    );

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

    // 1. Hand pan moves freely at Fit zoom (zoom == 1.0) without moving layer offsets,
    //    clamps extreme drags so a safety strip remains visible, and zoom_reset() re-centers.
    canvas.set_tool(DrawTool::Hand);
    assert_eq!(canvas.zoom_level(), 1.0);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(120.0, 80.0, false);
    canvas.imp().handle_drag_end(120.0, 80.0, false);
    assert_eq!(canvas.imp().pan.get(), (120.0, 80.0));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 120, 80)));
    assert!(!canvas.auto_select_layer());
    release_gesture(&canvas);

    let assert_safety_strip_visible = |canvas: &LpDrawCanvas, label: &str| {
        let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let (vw, vh) = (canvas.width() as f64, canvas.height() as f64);
        let disp_w = 120.0 * scale;
        let disp_h = 80.0 * scale;
        let keep_x = (disp_w * 0.25).clamp(1.0, 96.0).min(vw * 0.25);
        let keep_y = (disp_h * 0.25).clamp(1.0, 96.0).min(vh * 0.25);
        let vis_w = (ox + disp_w).min(vw) - ox.max(0.0);
        let vis_h = (oy + disp_h).min(vh) - oy.max(0.0);
        assert!(
            vis_w >= keep_x - 0.5 && vis_h >= keep_y - 0.5 && vis_w >= 1.0 && vis_h >= 1.0,
            "{label}: image must keep safety strip in viewport (vis=({vis_w}, {vis_h}), keep=({keep_x}, {keep_y}))"
        );
    };

    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(10_000.0, 10_000.0, false);
    canvas.imp().handle_drag_end(10_000.0, 10_000.0, false);
    let clamped_pos = canvas.imp().pan.get();
    assert!(
        clamped_pos.0 < 10_000.0 && clamped_pos.1 < 10_000.0,
        "extreme positive drag must be clamped, got {clamped_pos:?}"
    );
    assert_safety_strip_visible(&canvas, "extreme positive Fit pan");
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 120, 80)));
    release_gesture(&canvas);

    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(-10_000.0, -10_000.0, false);
    canvas.imp().handle_drag_end(-10_000.0, -10_000.0, false);
    let clamped_neg = canvas.imp().pan.get();
    assert!(
        clamped_neg.0 > -10_000.0 && clamped_neg.1 > -10_000.0,
        "extreme negative drag must be clamped, got {clamped_neg:?}"
    );
    assert_safety_strip_visible(&canvas, "extreme negative Fit pan");
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 120, 80)));
    release_gesture(&canvas);

    canvas.zoom_reset();
    assert_eq!(canvas.zoom_level(), 1.0);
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

/// **Widget-level: a raster edit committed through a canvas command survives a
/// later rebake.**
///
/// WHY THIS EXISTS. The object-layer design keeps every shape/text as a
/// `DrawObject` on top of a cached `base` surface, and `Layer::rebake()` replays
/// that base. So any command that writes pixels straight into `layer.surface`
/// MUST flatten first — otherwise the base is stale and the next rebake silently
/// replays pre-edit pixels, erasing the edit with no error at all. Eleven commands
/// carry that guard; four of them (`commit_active_callout`, `paste_texture`,
/// `paste_png`, `commit_redact_rect`) were previously verified by READING only.
/// All four are driven here.
///
/// The gap this closes is the WIDGET side. The model-level invariants are pinned
/// in `objects.rs` (`unit_t1_*`, `unit_t2_*`), and the one-undo-step wiring is
/// pinned there too. What was never exercised is the same thing driven through a
/// real `LpDrawCanvas` — i.e. whether the command wrapper actually calls the guard
/// at the right moment, in the right ORDER relative to `push_undo`.
///
/// WHAT IS DRIVEN HERE. Four independent raster commands, each with a live object
/// present so the flatten guard has something to protect:
///
/// 1. `paste_texture` — blits a texture straight into the active layer surface.
///    Its pixels are recognisably its own (pure red), so "did the paste survive?"
///    is a question about specific colours, not a loose brightness threshold.
/// 2. `commit_redact_rect` — reached the same way a user reaches it, via
///    `handle_drag_begin`/`handle_drag_end` with `DrawTool::Redact`. It sets
///    entire pixels to opaque black, which is unambiguous.
/// 3. `paste_png` — decodes an embedded PNG fixture and writes it into the layer.
///    Only ENCODING needs a feature this crate lacks; DECODING is gdk-pixbuf's
///    PNG loader, which is present, so an embedded byte fixture covers this.
/// 4. `commit_active_callout` — a live callout bubble painted into the surface.
///
/// After each command, a rebake is forced on the canvas (`rebake_layer`, the exact
/// path the canvas uses internally, reached through `commit_shape`'s own call), so
/// a stale base has every opportunity to erase the edit.
///
/// WHAT THIS DOES NOT CLAIM. Nothing. All four guards are driven here with a live
/// object present, so removing `flatten_for_raster_edit()` from any of them turns
/// this test red. Verified by actually deleting each call and re-running — see the
/// guard-removal evidence in the review report, not asserted from reading.
/// A minimal, valid 4x4 truecolour PNG of solid green `(0,255,0)`.
///
/// `paste_png` takes ENCODED PNG bytes. This crate cannot ENCODE (cairo's
/// `write_to_png` is behind a feature `Cargo.toml` does not enable, and
/// `gdk_pixbuf::Pixbuf::save_to_buffer` is unimplemented in the 0.22 binding), but
/// DECODING is done by gdk-pixbuf's PNG loader, which is present — so a fixed
/// byte fixture is all that is needed, no encoder and no external file.
const PNG_FIXTURE_4X4_GREEN: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 4, 8, 2, 0, 0,
    0, 38, 147, 9, 41, 0, 0, 0, 15, 73, 68, 65, 84, 120, 218, 99, 96, 248, 207, 128, 64, 196, 113, 0,
    158, 163, 15, 241, 220, 204, 216, 79, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

fn run_raster_edit_survives_rebake_check() {
    use crate::widgets::draw::DrawTool;

    // This gets its OWN window. The caller closes and destroys the shared one
    // before reaching here, and re-presenting a destroyed window is a
    // `Gtk-WARNING` that `G_DEBUG=fatal-warnings` turns into a SIGABRT — so the
    // suite would abort before a single assertion of this test ran.
    let window = gtk::Window::new();
    window.set_default_size(320, 240);

    // A canvas with a plain white surface, so any non-white pixel is an edit.
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();

    // Helper: read a pixel out of the active layer surface.
    let read_active = |canvas: &LpDrawCanvas, x: i32, y: i32| -> Option<[u8; 4]> {
        let mut slot = canvas.imp().layers.borrow_mut();
        let stack = slot.as_mut()?;
        let layer = stack.active_layer_mut()?;
        Some(read_surface_pixel(&mut layer.surface, x, y))
    };

    // Helper: how many objects the active layer holds.
    let object_count = |canvas: &LpDrawCanvas| -> usize {
        let slot = canvas.imp().layers.borrow();
        slot.as_ref()
            .and_then(|s| s.layers.get(s.active_index))
            .map(|l| l.objects.len())
            .unwrap_or(0)
    };

    // Helper: does the active layer still hold a base?
    let has_base = |canvas: &LpDrawCanvas| -> bool {
        let slot = canvas.imp().layers.borrow();
        slot.as_ref()
            .and_then(|s| s.layers.get(s.active_index))
            .map(|l| l.base.is_some())
            .unwrap_or(false)
    };

    // ---- 1. paste_texture: a texture blitted straight into the layer surface. ----
    // A gdk::MemoryTexture is a real GPU-agnostic texture backed by a byte buffer,
    // so this drives the exact production code path without needing an encoder.
    // (paste_png cannot be used here: it takes encoded PNG bytes, and neither cairo's
    // PNG writer nor gdk-pixbuf's `save_to_buffer` is available in this crate's
    // feature set — cairo-rs needs the `png` feature and gdk-pixbuf leaves
    // `save_to_buffer` unimplemented. The texture path tests the same guard.)
    let tex_w = 8i32;
    let tex_h = 8i32;
    // gdk::MemoryFormat::B8g8r8a8Premultiplied: bytes are B, G, R, A in memory.
    let mut tex_bytes = vec![0u8; (tex_w * tex_h * 4) as usize];
    for px in tex_bytes.as_chunks_mut::<4>().0 {
        *px = [0, 0, 255, 255];
    }
    let texture = gdk::MemoryTexture::new(
        tex_w,
        tex_h,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &glib::Bytes::from(&tex_bytes),
        (tex_w * 4) as usize,
    );
    let texture: gdk::Texture = texture.upcast();

    // Put a live OBJECT on the layer first. Without one, `flatten_for_raster_edit`
    // is a no-op and the guard under test would never run.
    canvas.set_tool(DrawTool::Rectangle);
    canvas.imp().handle_drag_begin(10., 10.);
    canvas.imp().handle_drag_update(70., 70., false);
    canvas.imp().handle_drag_end(70., 70., false);
    flush_gtk_events();
    assert!(
        object_count(&canvas) > 0,
        "a rectangle drag must commit a re-editable object; without one this test \
         cannot exercise the flatten guard"
    );
    assert!(
        has_base(&canvas),
        "the first object must have captured a base surface"
    );

    // The raster command under test.
    let pasted = canvas.paste_texture(&texture);
    assert!(
        pasted,
        "paste_texture must accept a valid 8x8 texture placed on a 160x120 canvas"
    );

    // The paste must be visible: a pure-red pixel somewhere near the paste origin.
    let pasted_pixels: Vec<(i32, i32, [u8; 4])> = {
        let mut found = Vec::new();
        for y in 0..20 {
            for x in 0..20 {
                if let Some(px) = read_active(&canvas, x, y)
                    && px[2] > 200
                    && px[1] < 60
                    && px[0] < 60
                    && px[3] > 200
                {
                    found.push((x, y, px));
                }
            }
        }
        found
    };
    assert!(
        !pasted_pixels.is_empty(),
        "paste_texture wrote nothing: no opaque red pixel found in the top-left 20x20. \
         The raster command did not land."
    );

    // The guard under test: the flatten must have erased the object list and
    // dropped the now-stale base. If either survived, a rebake would replay
    // pre-paste pixels.
    assert_eq!(
        object_count(&canvas),
        0,
        "paste_texture must flatten live objects into pixels first; an object still on \
         the layer means the guard did not run and a rebake would erase the paste"
    );
    assert!(
        !has_base(&canvas),
        "paste_texture must DROP the base, not just the object list: a retained base \
         still describes pre-paste pixels, so the next rebake would erase the paste"
    );

    // Now force the rebake that would expose a stale base, and re-check the paste.
    let rebaked = canvas.imp().rebake_layer(0);
    assert!(rebaked, "the active layer must rebake");
    let (px, py, before) = pasted_pixels[0];
    let after = read_active(&canvas, px, py).expect("active layer pixel");
    assert_eq!(
        after, before,
        "the rebake ERASED the paste at ({px},{py}): before {before:?}, after {after:?}. \
         That is the stale-base defect the flatten guard exists to prevent."
    );
    // And confirm it is still red, not merely unchanged-but-white.
    assert!(
        after[2] > 200 && after[1] < 60 && after[0] < 60,
        "the pasted pixel must still be red after the rebake, got {after:?}"
    );

    // ---- 2. commit_redact_rect: reached through the real drag path. ----
    // Start from a clean white surface with a fresh object on top.
    assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();

    canvas.set_tool(DrawTool::Rectangle);
    canvas.imp().handle_drag_begin(10., 10.);
    canvas.imp().handle_drag_update(50., 50., false);
    canvas.imp().handle_drag_end(50., 50., false);
    flush_gtk_events();
    assert!(
        object_count(&canvas) > 0,
        "second object commit failed; the redact guard cannot be exercised"
    );

    // Drag coordinates are WIDGET space; the layer surface is IMAGE space, and the
    // canvas letterboxes/fits the image inside the widget. Use the canvas's own
    // transform (`fit()`, the same one the sibling live-canvas tests use) so the
    // redaction lands on the pixels this test then reads back.
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let img_to_widget = |x: f64, y: f64| (ox + x * scale, oy + y * scale);
    let (rx0, ry0) = img_to_widget(90.0, 80.0);
    let (rx1, ry1) = img_to_widget(130.0, 110.0);

    // Snapshot the whole layer BEFORE the redaction. The difference is the
    // redaction's footprint, which is exact and needs no coordinate guessing:
    // `commit_redact_rect` floors/ceils, and the object stroke is already baked into
    // the surface (so flattening is pixel-stable) — only the redaction can change a
    // pixel here.
    let before_redact: Vec<[u8; 4]> = (0..120)
        .flat_map(|y| (0..160).map(move |x| (x, y)))
        .map(|(x, y)| read_active(&canvas, x, y).expect("active layer pixel"))
        .collect();

    canvas.set_tool(DrawTool::Redact);
    // The canvas defaults to `RedactMode::Pixelate`, which turns flat white into flat
    // white — a test would prove nothing. Solid black is the unambiguous mode.
    canvas.set_redact_mode(RedactMode::SolidBlack);
    canvas.imp().handle_drag_begin(rx0, ry0);
    // `handle_drag_update` / `handle_drag_end` take an OFFSET from the drag origin, NOT
    // an absolute position (`GestureDrag`'s `dx,dy` are press-relative and are passed
    // straight through). Passing `rx1, ry1` here made the effective end
    // `(rx0 + rx1, ry0 + ry1)`, so the redaction landed well past the intended
    // (90,80)-(130,110) box. On THIS canvas the clamp then swallowed the extra, the
    // moved-pixel set was still non-empty, and every assertion below passed — a silently
    // wrong rectangle in a test that claims to check where the redaction landed.
    canvas.imp().handle_drag_update(rx1 - rx0, ry1 - ry0, false);
    canvas.imp().handle_drag_end(rx1 - rx0, ry1 - ry0, false);
    flush_gtk_events();

    let mut redacted_pixels: Vec<(i32, i32, [u8; 4])> = Vec::new();
    for y in 0..120 {
        for x in 0..160 {
            let idx = (y * 160 + x) as usize;
            let px = read_active(&canvas, x, y).expect("active layer pixel");
            if px != before_redact[idx] {
                redacted_pixels.push((x, y, px));
            }
        }
    }
    assert!(
        !redacted_pixels.is_empty(),
        "the redaction did not land: not one pixel changed on the layer"
    );

    assert_eq!(
        object_count(&canvas),
        0,
        "commit_redact_rect must flatten live objects before writing pixels; an \
         object still present means a rebake would erase the redaction"
    );

    assert!(
        canvas.imp().rebake_layer(0),
        "the layer must rebake"
    );
    // Every redacted pixel must be unchanged by the rebake, and still black.
    for (bx, by, before) in &redacted_pixels {
        assert_eq!(
            *before,
            [0, 0, 0, 255],
            "a pixel at ({bx},{by}) changed but is not the solid-black redaction: \
             {before:?}"
        );
        let after = read_active(&canvas, *bx, *by).expect("active layer pixel");
        assert_eq!(
            after, *before,
            "the rebake ERASED the redaction at ({bx},{by}): before {before:?}, after \
             {after:?}. That is the stale-base defect the guard prevents."
        );
    }

    // The rebake must not disturb anything outside the redaction either. Compare
    // against the pre-redaction snapshot rather than assuming a background colour
    // (this canvas is not plain white at the corners — the committed rectangle's
    // stroke/paint reaches them).
    let mut outside = 0usize;
    for y in 0..120 {
        for x in 0..160 {
            let idx = (y * 160 + x) as usize;
            let px = read_active(&canvas, x, y).expect("active layer pixel");
            if px == before_redact[idx] {
                continue;
            }
            outside += 1;
            assert_eq!(
                px, [0, 0, 0, 255],
                "the rebake changed ({x},{y}) to {px:?}, which is not the redaction \
                 black: the rebake disturbed pixels outside the edit"
            );
        }
    }
    assert_eq!(
        outside,
        redacted_pixels.len(),
        "the rebake changed pixels that the redaction did not touch"
    );

    // ---- 3. paste_png: a DECODED PNG written straight into the layer. ----
    // Only ENCODING is unavailable from this crate (cairo's `write_to_png` sits behind
    // a feature `Cargo.toml` does not enable). DECODING is done by gdk-pixbuf's PNG
    // loader, which is present, so a tiny embedded fixture covers this guard too.
    assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();

    canvas.set_tool(DrawTool::Rectangle);
    canvas.imp().handle_drag_begin(10., 10.);
    canvas.imp().handle_drag_update(40., 40., false);
    canvas.imp().handle_drag_end(40., 40., false);
    flush_gtk_events();
    assert!(
        object_count(&canvas) > 0,
        "rectangle commit failed; the paste_png guard cannot be exercised"
    );

    assert!(
        canvas.paste_png(PNG_FIXTURE_4X4_GREEN).is_ok(),
        "paste_png must decode the embedded 4x4 PNG fixture"
    );
    flush_gtk_events();

    assert_eq!(
        object_count(&canvas),
        0,
        "paste_png must flatten live objects before writing pixels; an object still \
         present means the guard did not run and a rebake would erase the paste"
    );
    assert!(
        !has_base(&canvas),
        "paste_png must DROP the base, not just the object list: a retained base still \
         describes pre-paste pixels, so the next rebake would erase the paste"
    );

    // Locate the pasted green block before the rebake, so the check is about the
    // paste's own pixels rather than a guessed origin.
    let mut green: Vec<(i32, i32, [u8; 4])> = Vec::new();
    for y in 0..120 {
        for x in 0..160 {
            if let Some(px) = read_active(&canvas, x, y)
                && px[1] > 200
                && px[0] < 60
                && px[2] < 60
            {
                green.push((x, y, px));
            }
        }
    }
    assert!(
        !green.is_empty(),
        "paste_png wrote nothing: no green pixel found; the paste did not land"
    );

    assert!(
        canvas.imp().rebake_layer(0),
        "the layer must rebake after the paste"
    );
    for (gx, gy, before) in &green {
        let after = read_active(&canvas, *gx, *gy).expect("active layer pixel");
        assert_eq!(
            after, *before,
            "the rebake ERASED the paste_png pixel at ({gx},{gy}): before {before:?}, \
             after {after:?}. That is the stale-base defect the guard prevents."
        );
    }

    // ---- 4. commit_active_callout: a bubble painted straight into the surface. ----
    // The pre-existing callout test calls this too, but on a layer with NO live
    // object, so `flatten_for_raster_edit` early-returns on `objects.is_empty()` and
    // the guard never runs. A live object first is what makes this cover the guard.
    assert!(canvas.load_surface(make_surface(240, 180, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(240, 180, -1, None);

    canvas.set_tool(DrawTool::Rectangle);
    canvas.imp().handle_drag_begin(10., 10.);
    canvas.imp().handle_drag_update(40., 40., false);
    canvas.imp().handle_drag_end(40., 40., false);
    flush_gtk_events();
    assert!(
        object_count(&canvas) > 0,
        "rectangle commit failed; the callout guard cannot be exercised"
    );

    canvas.set_tool(DrawTool::Callout);
    let objects_before_callout = object_count(&canvas);
    let callout = CalloutState::new(
        (70.0, 20.0, 190.0, 80.0),
        (40.0, 110.0),
        gdk::RGBA::BLUE,
        gdk::RGBA::WHITE,
        3.0,
    );
    canvas.set_active_callout(Some(callout));
    canvas.set_active_callout_caption("Callout!");
    assert!(
        canvas.commit_active_callout(),
        "commit_active_callout must accept a live callout on an editable layer"
    );
    flush_gtk_events();

    // WAVE 2 CHANGED THIS ASSERTION. It used to assert `object_count == 0` with a
    // message saying the callout must flatten live objects — which pinned the v1
    // LIMITATION itself (callout baked into pixels, not re-editable). Wave 2 makes
    // the callout a DrawObject, so the guard is no longer what protects the bubble:
    // the bubble is an OBJECT now. This assertion now pins the OPPOSITE, stronger
    // property: committing a callout ADDS a re-editable object and leaves the layer
    // in the object model, so a rebake re-paints the callout AS AN OBJECT rather
    // than replaying flattened pixels.
    assert_eq!(
        object_count(&canvas),
        objects_before_callout + 1,
        "commit_active_callout must ADD one re-editable Callout object (it is no \
         longer baked flat into the surface); an unchanged count means the callout \
         was silently discarded"
    );
    let last_is_callout = {
        let slot = canvas.imp().layers.borrow();
        slot.as_ref()
            .and_then(|s| s.layers.get(s.active_index))
            .and_then(|l| l.objects.last())
            .map(|o| matches!(o, crate::widgets::draw::objects::DrawObject::Callout { .. }))
            .unwrap_or(false)
    };
    assert!(
        last_is_callout,
        "the newly added object must be the Callout, and it must be on TOP so it \
         paints over the shapes it annotates"
    );
    assert!(
        has_base(&canvas),
        "objects sit on top of a captured base; a live object list with no base means \
         the rebake has nothing to replay objects onto"
    );

    assert!(
        canvas.imp().rebake_layer(0),
        "the layer must rebake after the callout"
    );
    // The bubble body was blue; after the rebake it must still be there. The exact
    // pixel is not assumed — a surviving non-white pixel in the bubble's box is the
    // claim, and the pre-existing callout test already pins the exact colour.
    let mut bubble = 0usize;
    for y in 20..80 {
        for x in 70..190 {
            if let Some(px) = read_active(&canvas, x, y)
                && px[3] > 200
                && px != [255, 255, 255, 255]
            {
                bubble += 1;
            }
        }
    }
    assert!(
        bubble > 0,
        "the rebake ERASED the callout bubble: every pixel in its box is blank white. \
         That is the stale-base defect the guard prevents."
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

// ---------------------------------------------------------------------------
// Wave A: object RESIZE linearity and object Z-ORDER.
// ---------------------------------------------------------------------------

/// Bounds of object `idx` on the active layer, in layer-local coordinates.
fn object_bounds(canvas: &LpDrawCanvas, idx: usize) -> (f64, f64, f64, f64) {
    let slot = canvas.imp().layers.borrow();
    slot.as_ref()
        .and_then(|s| s.layers.get(s.active_index))
        .and_then(|l| l.objects.get(idx))
        .map(|o| o.bounds())
        .expect("object must exist at this index")
}

fn layer_object_count(canvas: &LpDrawCanvas) -> usize {
    let slot = canvas.imp().layers.borrow();
    slot.as_ref()
        .and_then(|s| s.layers.get(s.active_index))
        .map(|l| l.objects.len())
        .unwrap_or(0)
}

fn object_width(canvas: &LpDrawCanvas, idx: usize) -> f64 {
    let (x0, _, x1, _) = object_bounds(canvas, idx);
    x1 - x0
}

/// PROVE the fixture did what its caller asked: the committed object's RAW box must equal
/// the requested `rect`.
///
/// WHY THIS EXISTS. `commit_rect_object` and `canvas_with_rectangle_object` both used to
/// pass ABSOLUTE widget coordinates to `handle_drag_update`/`_end`, which take a
/// PRESS-RELATIVE OFFSET. A caller asking for `(60,60,160,140)` therefore got a 200x160
/// box starting at 60 — TWICE the requested size — and not one test failed, because no
/// assertion in the file pinned the committed rectangle's size. Three rounds of review
/// went by with every z-order, resize and undo test silently operating on the wrong
/// geometry. Fixing the call sites does not stop a fifth bug of this class; making the
/// helper PROVE it delivered what was asked does, for every present and future caller.
///
/// RAW, NOT PADDED. `bounds()` adds `shape_margin` (= width/2 + 2) on every side as a
/// display affordance, so it can never equal the requested rect. `raw_bounds()` is the
/// unpadded `min`/`max` of the drag endpoints, which is exactly what the caller
/// requested. This is the same padded-vs-raw trap that produced a spurious 0.24px
/// "left edge moved" failure earlier in this task.
///
/// TOLERANCE. Not a blanket 0.5px: that is 2x the size error this guard exists to catch.
/// The endpoints travel widget -> image through `clamped_image_point`, which divides by
/// `fit()`'s scale and adds the offset, then `commit_shape` subtracts the layer offset.
/// Round-tripping `x` through that is a few ulps of `f64`, so 1e-9 is generous for
/// arithmetic and still ~5e8 times smaller than a 1px geometry error. Nothing on this
/// path rounds or clamps for a rect that lies inside the image, which every caller of
/// these helpers does.
fn assert_committed_rect_matches(canvas: &LpDrawCanvas, rect: (f64, f64, f64, f64)) {
    let object = last_object(canvas);
    let (rx0, ry0, rx1, ry1) = object.raw_bounds();
    // Normalise the request the same way the drag does, so a caller may pass the corners
    // in either order without this guard inventing a failure.
    let (ex0, ex1) = (rect.0.min(rect.2), rect.0.max(rect.2));
    let (ey0, ey1) = (rect.1.min(rect.3), rect.1.max(rect.3));
    const TOL: f64 = 1e-9;
    for (label, got, want) in [
        ("x0", rx0, ex0),
        ("y0", ry0, ey0),
        ("x1", rx1, ex1),
        ("y1", ry1, ey1),
    ] {
        assert!(
            (got - want).abs() < TOL,
            "THE FIXTURE DID NOT COMMIT THE RECT ITS CALLER ASKED FOR: raw {label} is \
             {got}, expected {want} (off by {:.3}px, tolerance {TOL}). Requested {rect:?}, \
             committed raw box ({rx0}, {ry0}, {rx1}, {ry1}). This is almost always \
             `handle_drag_update`/`_end` being handed an ABSOLUTE position instead of a \
             press-relative OFFSET — they compute `start_widget + offset`, so absolute \
             input roughly DOUBLES the rectangle. Every assertion downstream would then \
             be testing the wrong geometry.",
            (got - want).abs()
        );
    }
}

/// A canvas on `window` whose active layer holds ONE rectangle object covering
/// `rect` in image coordinates.
fn canvas_with_rectangle_object(
    window: &gtk::Window,
    size: (i32, i32),
    rect: (f64, f64, f64, f64),
) -> LpDrawCanvas {
    let (w, h) = size;
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.set_default_size(480, 360);
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(w, h, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(480, 360, -1, None);
    flush_gtk_events();

    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let to_widget = |x: f64, y: f64| (ox + x * scale, oy + y * scale);

    canvas.set_tool(DrawTool::Rectangle);
    let (x0, y0, x1, y1) = rect;
    let (sx, sy) = to_widget(x0, y0);
    let (ex, ey) = to_widget(x1, y1);
    canvas.imp().handle_drag_begin(sx, sy);
    // OFFSET, not absolute. `handle_drag_update`/`_end` compute the endpoint as
    // `preview.start_widget + offset` (draw.rs:7720-7733), so passing `ex, ey` made the
    // committed rectangle run from `rect.0` to `rect.2 + (rect.2 - rect.0)` — for the
    // (100,100,200,180) fixture, a rect 200 wide where the caller asked for 100, drawn
    // off the intended geometry. Nothing asserted the committed size, so it passed.
    canvas.imp().handle_drag_update(ex - sx, ey - sy, false);
    canvas.imp().handle_drag_end(ex - sx, ey - sy, false);
    flush_gtk_events();
    // Same synthetic-gesture gap: the shape commit branch arms `suppress_click`.
    release_gesture(&canvas);

    assert_eq!(
        layer_object_count(&canvas),
        1,
        "the drag must commit exactly one re-editable object for this test to operate on"
    );
    // SELF-CHECK: the object must actually cover `rect`. See
    // `assert_committed_rect_matches` for why this is not optional.
    assert_committed_rect_matches(&canvas, rect);
    canvas
}

/// Pick the object by clicking its interior with the Select tool.
fn select_object_at(canvas: &LpDrawCanvas, image_pt: (f64, f64)) {
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let wx = ox + image_pt.0 * scale;
    let wy = oy + image_pt.1 * scale;
    canvas.set_tool(DrawTool::Select);
    canvas.imp().handle_drag_begin(wx, wy);
    // A CLICK has no movement, so its release offset is genuinely zero. Passing `wx, wy`
    // here "worked" only because this branch never reads the offset — it is the same
    // absolute-vs-offset confusion that produced four real fixture bugs, so every call
    // site is made uniformly press-relative rather than relying on that coincidence.
    canvas.imp().handle_drag_end(0.0, 0.0, false);
    flush_gtk_events();
    // Same synthetic-gesture gap as `drag_stroke`: the Select drag-arm can leave
    // `suppress_click` armed, and any click made by the caller afterwards would be
    // swallowed. See `release_gesture`.
    release_gesture(canvas);
    assert!(
        canvas.imp().active_object.get().is_some(),
        "clicking the object's interior with Select must select it; without a \
         selected object the resize and z-order paths are unreachable"
    );
}

/// **T1: a multi-tick object resize must be LINEAR in the cumulative pointer delta.**
///
/// THE DEFECT THIS PINS. The resize tick maps the object from the PRESS-TIME bounds
/// to the proposed bounds via `remap_bounds(from, to)`. `remap_bounds` is an AFFINE
/// map — `p' = to0 + (p - from0) * (to_size / from_size)` — so it rescales the \
/// object's ACTUAL geometry. On tick N that geometry is already the result of tick
/// N-1, while `from` is still the press-time box. The per-tick scale factor is
/// therefore applied to already-scaled coordinates and the extents MULTIPLY instead
/// of adding. A single big `handle_drag_update` hides this completely, which is why
/// this needs >=3 ticks of a fixed cumulative offset.
///
/// Assertions are on EXACT numbers, not "bigger than before": a monotonic-growth
/// check would pass against the compounding implementation and prove nothing.
fn run_object_resize_linearity_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    // ~100 wide, so each 10px tick is 10% of the original width and the compounding
    // error is immediately visible rather than lost in rounding.
    let canvas = canvas_with_rectangle_object(&window, (480, 360), (100.0, 100.0, 200.0, 180.0));

    select_object_at(&canvas, (150.0, 140.0));
    let (bx0, by0, bx1, by1) = object_bounds(&canvas, 0);
    let original_width = bx1 - bx0;
    let original_height = by1 - by0;
    // The absolute fixture width is not what this test is about: linearity is asserted
    // RELATIVE to whatever the committed bounds actually are, so the drag geometry can
    // be measured from the real object rather than from the requested image rect.
    // Only require that it is big enough for a 10px tick to be a small fraction of it,
    // which is what keeps the compounding error visible rather than clipped by the
    // 1px minimum extent.
    assert!(
        (40.0..=470.0).contains(&original_width),
        "the fixture rectangle must be a usable width for a resize test, got \
         {original_width}"
    );

    // Force the zoom to 1 and verify it: the tick divides the widget-space offset by
    // `fit()`'s scale, so if that scale is not exactly 1 the requested 10px image
    // delta is not the one delivered and the "exact numbers" assertion would be
    // measuring the scale, not the resize. With scale == 1 a raw offset IS an image
    // delta, which is what makes this test exact rather than approximate.
    canvas.set_zoom(1.0);
    flush_gtk_events();
    {
        let (scale, _, _) = canvas.imp().fit().expect("canvas must be fitted");
        assert!(
            (scale - 1.0).abs() < 1e-6,
            "this test requires fit() scale == 1.0 so widget offsets are image deltas; \
             got scale {scale}"
        );
    }

    // Grab the RIGHT edge handle: only the dragged edge moves, so the width is the
    // axis under test and the height must stay put.
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let right_mid_y = by0 + original_height * 0.5;
    let grab_wx = ox + bx1 * scale;
    let grab_wy = oy + right_mid_y * scale;

    canvas.set_tool(DrawTool::Select);
    canvas.imp().handle_drag_begin(grab_wx, grab_wy);
    let armed = canvas.imp().object_resize_orig.borrow().clone();
    assert!(
        armed.is_some(),
        "pressing on the selected object's edge handle must arm an OBJECT resize; \
         if this is None the handle was missed and the linearity path is not driven"
    );
    let (_, _, armed_handle, _) = armed.expect("armed");
    assert!(
        armed_handle == SelectionHandle::Right,
        "the armed handle must be the Right edge handle, got {armed_handle:?}"
    );

    // EXACT EQUALITY RATIONALE — this is the important part of the test.
    //
    // This used to run with a 2px tolerance, because `bounds()` includes a fixed stroke
    // `margin` (objects.rs: `shape_margin` = width/2 + 2 = 4 for the default width 4),
    // and the resize remapped through those PADDED bounds. That rescaled the margin
    // itself by `to_w / from_w`, leaving a residual of `margin * (to_w/from_w - 1)` on
    // an otherwise CORRECT implementation — the ~0.4px at dx=10 / ~1.2px at dx=30 that
    // the old comment here had to accommodate.
    //
    // That artifact is GONE: `objects::raw_resize_boxes` (objects.rs:500) now computes
    // the from/to boxes from the object's RAW geometry, so the margin is never inside
    // the remap and cannot be rescaled. A correct implementation is therefore exactly
    // `original + cumulative`.
    //
    // Stated as a PROPERTY rather than as fixtures and numbers, deliberately. The widths
    // below are read from `object_bounds()`, which is the PADDED box, and padding is
    // `2 * shape_margin` — a CONSTANT for a shape whose width does not change during the
    // drag. So `padded = raw + 2 * margin`, and since the raw width grows by exactly the
    // cumulative delta, so does the padded width. That is why the assertion can subtract
    // the ORIGINAL padded width and compare to `cumulative` without knowing either the
    // margin or the fixture size. An earlier version of this comment quoted
    // "208 -> 218/228/238" as MEASURED; those were the DOUBLED-geometry numbers from
    // before the fixture was fixed to request a 100px rect, and they are gone rather than
    // replaced with re-derived digits — quoting an unmeasured value as measured is the
    // defect this task exists to remove.
    //
    // The tolerance below is a floating-point epsilon, not a fudge factor. For scale, the
    // defect this pins was measured at 4.1px off at dx=10 and 55.6px off at dx=30, so
    // exact equality is nowhere near the noise floor of the failure mode.
    const LINEARITY_TOLERANCE: f64 = 1e-9;

    // Three ticks of a FIXED CUMULATIVE offset, which is what a real drag reports.
    // With scale == 1 (asserted above) the raw offset is exactly the image-space delta.
    let mut widths = Vec::new();
    for cumulative in [10.0_f64, 20.0, 30.0] {
        canvas.imp().handle_drag_update(cumulative, 0.0, false);
        let width = object_width(&canvas, 0);
        widths.push(width);
        let expected = original_width + cumulative;

        assert!(
            (width - expected).abs() < LINEARITY_TOLERANCE,
            "object resize is NOT linear at cumulative dx={cumulative}: expected \
             width {expected} (original {original_width} + {cumulative}), got \
             {width} (off by {:.2}px, tolerance {LINEARITY_TOLERANCE}). Compounding \
             multiplies the extents instead of adding them, because each tick remaps \
             the already-scaled geometry from the press-time bounds.",
            (width - expected).abs()
        );
    }
    // Independent, scale-free form of the same claim: tick deltas must grow in 1:2:3
    // ratio. Compounding produces GEOMETRIC growth, which no arithmetic ratio fits, so
    // this catches the defect even if the absolute widths were somehow right.
    let d1 = widths[0] - original_width;
    assert!(d1 > 0.0, "the first tick must actually widen the object");
    assert!(
        ((widths[1] - original_width) - 2.0 * d1).abs() < LINEARITY_TOLERANCE
            && ((widths[2] - original_width) - 3.0 * d1).abs() < LINEARITY_TOLERANCE,
        "resize deltas must grow arithmetically (1:2:3 of the first tick = {d1}); got \
         widths {widths:?} from original {original_width}. Geometric growth here is \
         the compounding defect."
    );

    // A Right-handle drag must not change the height.
    let (_, ay0, _, ay1) = object_bounds(&canvas, 0);
    assert!(
        ((ay1 - ay0) - original_height).abs() < LINEARITY_TOLERANCE,
        "a Right-handle drag must not change the height: expected \
         {original_height}, got {}",
        ay1 - ay0
    );

    canvas.imp().handle_drag_end(30.0, 0.0, false);
    flush_gtk_events();

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// Reusable canvas for the undo / z-order cases: `count` non-overlapping
/// rectangles committed as separate objects, left-to-right.
fn canvas_with_objects(window: &gtk::Window, count: usize) -> LpDrawCanvas {
    let canvas = canvas_with_rectangle_object(window, (480, 360), (40.0, 40.0, 120.0, 120.0));
    for i in 1..count {
        let dx = 160.0 * i as f64;
        let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let to_widget = |x: f64, y: f64| (ox + x * scale, oy + y * scale);
        let (sx, sy) = to_widget(40.0 + dx, 40.0);
        let (ex, ey) = to_widget(120.0 + dx, 120.0);
        canvas.set_tool(DrawTool::Rectangle);
        canvas.imp().handle_drag_begin(sx, sy);
        // OFFSET, not absolute — see `canvas_with_rectangle_object`. As absolute coords
        // these "non-overlapping" fixtures committed rects ~280px wide starting at
        // 40+dx, so they OVERLAPPED each other and the z-order test was picking through
        // a pile rather than three separate objects.
        canvas.imp().handle_drag_update(ex - sx, ey - sy, false);
        canvas.imp().handle_drag_end(ex - sx, ey - sy, false);
        flush_gtk_events();
    }
    assert_eq!(
        layer_object_count(&canvas),
        count,
        "the fixture must commit exactly {count} objects to make z-order assertions \
         meaningful"
    );

    // DISJOINTNESS GUARD — this is what makes the objects separate rather than a pile,
    // and it is the assertion that FAILS against the doubled geometry.
    //
    // The gap between object 1's right edge (raw 280) and object 2's left edge (raw 360)
    // is only empty BECAUSE the rects are the size they were asked for. With the old
    // absolute-coordinate bug the first rect spanned [200, 480] and swallowed (300, 80),
    // so a click there selected an object instead of hitting nothing.
    //
    // The numbers are checked against the product source, not asserted from arithmetic:
    // `hit_test` (objects.rs:389) uses the PADDED `bounds()`, padded by
    // `shape_margin` = width/2 + 2 = 4 for the default width 4, plus `slack` = 4.0/scale
    // = 4 at scale 1 (draw.rs:5098). So rect 2 reaches 280 + 4 + 4 = 288 at most, and
    // rect 3 starts at 360 - 4 - 4 = 352. The probe at 300 sits 12px clear of both —
    // inside the gap, not on its boundary.
    //
    // A (400, 80) probe was proposed instead and REJECTED: it lands inside rect 3 both
    // before and after the fix (pre-fix [360,480], post-fix [360,440]), so it reports the
    // same index either way and discriminates nothing. Only the gaps discriminate.
    let gap_probe = (300.0, 80.0);
    {
        let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let wx = ox + gap_probe.0 * scale;
        let wy = oy + gap_probe.1 * scale;
        canvas.set_tool(DrawTool::Select);
        canvas.imp().handle_drag_begin(wx, wy);
        canvas
            .imp()
            .handle_drag_end(0.0, 0.0, false);
        flush_gtk_events();
        release_gesture(&canvas);
    }
    assert_eq!(
        canvas.imp().active_object.get(),
        None,
        "a click in the GAP between objects at {gap_probe:?} must select NOTHING. If an \
         object was selected, the rectangles are wider than their callers requested and \
         the 'non-overlapping' fixtures have merged into one pile — every z-order \
         assertion built on them would be meaningless. (The four fixture bugs fixed in \
         ebc37ea all had this shape.)"
    );
    canvas
}

/// **T2: ONE undo entry for a whole multi-tick resize drag.**
///
/// The resize tick deliberately does not push undo (pushing per tick would bury the
/// user's history); `handle_drag_end` pushes the single entry. A drag of N ticks must
/// therefore add exactly ONE entry and one `undo()` must restore the press-time
/// geometry exactly.
fn run_object_resize_single_undo_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_rectangle_object(&window, (480, 360), (100.0, 100.0, 200.0, 180.0));
    select_object_at(&canvas, (150.0, 140.0));

    let (bx0, by0, bx1, by1) = object_bounds(&canvas, 0);
    let press_bounds = (bx0, by0, bx1, by1);
    let depth_before = undo_depth(&canvas);

    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let grab_wx = ox + bx1 * scale;
    let grab_wy = oy + (by0 + (by1 - by0) * 0.5) * scale;

    canvas.set_tool(DrawTool::Select);
    canvas.imp().handle_drag_begin(grab_wx, grab_wy);
    assert!(
        canvas.imp().object_resize_orig.borrow().is_some(),
        "the drag must have armed an object resize before ticks are issued"
    );

    for cumulative in [10.0_f64, 20.0, 30.0] {
        canvas
            .imp()
            .handle_drag_update(cumulative * scale, 0.0, false);
    }
    canvas.imp().handle_drag_end(30.0 * scale, 0.0, false);
    flush_gtk_events();

    assert_eq!(
        undo_depth(&canvas),
        depth_before + 1,
        "a 3-tick resize drag must add exactly ONE undo entry, not one per tick"
    );
    assert!(
        object_width(&canvas, 0) > (press_bounds.2 - press_bounds.0),
        "the resize must actually have changed the geometry, otherwise the undo \
         assertion below is vacuous"
    );

    canvas.undo();
    flush_gtk_events();
    let restored = object_bounds(&canvas, 0);
    assert!(
        (restored.0 - press_bounds.0).abs() < 0.01
            && (restored.1 - press_bounds.1).abs() < 0.01
            && (restored.2 - press_bounds.2).abs() < 0.01
            && (restored.3 - press_bounds.3).abs() < 0.01,
        "one undo must restore the PRESS-TIME geometry exactly: expected \
         {press_bounds:?}, got {restored:?}"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **T3: a resize that never moves must push NO undo entry.**
///
/// Pressing a handle and releasing without moving is a common accident. If it pushed
/// an entry, Ctrl+Z would appear to do nothing while silently consuming history.
fn run_object_resize_no_move_no_undo_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_rectangle_object(&window, (480, 360), (100.0, 100.0, 200.0, 180.0));
    select_object_at(&canvas, (150.0, 140.0));

    let (_, by0, bx1, by1) = object_bounds(&canvas, 0);
    let depth_before = undo_depth(&canvas);

    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let grab_wx = ox + bx1 * scale;
    let grab_wy = oy + (by0 + (by1 - by0) * 0.5) * scale;

    canvas.set_tool(DrawTool::Select);
    canvas.imp().handle_drag_begin(grab_wx, grab_wy);
    assert!(
        canvas.imp().object_resize_orig.borrow().is_some(),
        "the press must arm a resize; otherwise this test proves nothing about the \
         no-move path"
    );

    // Release with a ZERO offset: nothing moved. (This branch does not read the offset,
    // but every synthetic gesture in this file is now uniformly press-relative so the
    // convention cannot be misread again.)
    canvas.imp().handle_drag_end(0.0, 0.0, false);
    flush_gtk_events();

    assert_eq!(
        undo_depth(&canvas),
        depth_before,
        "a resize press-and-release with no movement must not push an undo entry"
    );
    let after = object_bounds(&canvas, 0);
    assert!(
        (after.2 - bx1).abs() < 0.01,
        "no-move release must leave the geometry untouched: right edge was {bx1}, \
         now {}",
        after.2
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **T4: bring-to-front on the BOTTOM object of three must land at the LAST index.**
///
/// The specific bug this catches: a "swap with the top" implementation would put an
/// object from index 0 into index 1 (the middle), not index 2. Only remove+insert
/// lands at 2. Selection must follow the object, and a rebake must then paint in the
/// new order.
fn run_object_z_order_to_front_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_objects(&window, 3);
    assert_eq!(layer_object_count(&canvas), 3);

    // Select the BOTTOM object (index 0) by clicking its interior.
    select_object_at(&canvas, (80.0, 80.0));
    assert_eq!(
        canvas.imp().active_object.get(),
        Some(0),
        "clicking the first rectangle must select index 0; the to-front swap bug can \
         only be caught from the bottom slot"
    );
    let moved_bounds = object_bounds(&canvas, 0);

    assert!(
        canvas.bring_active_object_to_front(),
        "bring_active_object_to_front must report a real move from index 0 of 3"
    );
    flush_gtk_events();

    assert_eq!(
        canvas.imp().active_object.get(),
        Some(2),
        "bring-to-front must land at the LAST index (2), and selection must follow \
         it. Landing at 1 is the swap-with-top bug."
    );
    let after = object_bounds(&canvas, 2);
    assert!(
        (after.0 - moved_bounds.0).abs() < 0.01 && (after.1 - moved_bounds.1).abs() < 0.01,
        "the SAME object must have moved to index 2: expected left/top {:?}, got \
         {:?}",
        (moved_bounds.0, moved_bounds.1),
        (after.0, after.1)
    );

    // A rebake must now paint it last (on top). Sample its centre: it must still be
    // the object's own pixels, and the object must be present at the top index.
    assert!(
        canvas.imp().rebake_layer(0),
        "the layer must rebake after a reorder"
    );
    assert_eq!(
        object_bounds(&canvas, 2).0.round(),
        after.0.round(),
        "the rebake must not move the object; paint order changed, not geometry"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **T5: one undo restores the previous z-order.**
fn run_object_z_order_undo_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_objects(&window, 3);
    select_object_at(&canvas, (80.0, 80.0));
    assert_eq!(canvas.imp().active_object.get(), Some(0));
    let first_bounds = object_bounds(&canvas, 0);
    let depth_before = undo_depth(&canvas);

    assert!(canvas.bring_active_object_to_front());
    flush_gtk_events();
    assert_eq!(
        undo_depth(&canvas),
        depth_before + 1,
        "a reorder must add exactly one undo entry"
    );
    assert_eq!(canvas.imp().active_object.get(), Some(2));

    canvas.undo();
    flush_gtk_events();

    let restored = object_bounds(&canvas, 0);
    assert!(
        (restored.0 - first_bounds.0).abs() < 0.01
            && (restored.1 - first_bounds.1).abs() < 0.01,
        "one undo must put the object back at index 0: expected left/top {:?}, got \
         {:?}",
        (first_bounds.0, first_bounds.1),
        (restored.0, restored.1)
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **T6: an armed marquee handle outranks the selected object's handle.**
///
/// Both affordances can share a position. A visible marquee handle must win, or the
/// user can no longer resize their selection once an object happens to sit under it.
fn run_marquee_handle_beats_object_handle_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_rectangle_object(&window, (480, 360), (100.0, 100.0, 200.0, 180.0));
    select_object_at(&canvas, (150.0, 140.0));
    let (_, _, bx1, _) = object_bounds(&canvas, 0);

    // Arm a marquee whose RIGHT-EDGE handle sits exactly on the object's right edge.
    let (_, by0, _, by1) = object_bounds(&canvas, 0);
    canvas
        .imp()
        .selection
        .replace(Some((100.0, 100.0, bx1, by0 + (by1 - by0) * 0.5)));

    // Click exactly on the shared position.
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let wx = ox + bx1 * scale;
    let wy = oy + (by0 + (by1 - by0) * 0.5) * scale;

    canvas.set_tool(DrawTool::Select);
    canvas.imp().handle_drag_begin(wx, wy);

    assert!(
        canvas.imp().object_resize_orig.borrow().is_none(),
        "a click on a position shared by an armed marquee handle and the selected \
         object's handle must NOT start an object resize"
    );
    assert!(
        canvas.imp().selection_resize_orig.get().is_some(),
        "the same click must start a MARQUEE resize instead; if both are None the \
         click missed every handle and this test proves nothing"
    );

    canvas.imp().handle_drag_end(0.0, 0.0, false);
    flush_gtk_events();

    window.close();
    window.destroy();
    flush_gtk_events();
}

// ---------------------------------------------------------------------------
// Wave B: the DESTRUCTIVE undo bug -- an ordinary object undo erased the photo.
// ---------------------------------------------------------------------------

/// Read a pixel from the active layer surface (the same helper the rest of the
/// suite uses; no new reading mechanism).
fn read_layer_px(canvas: &LpDrawCanvas, x: i32, y: i32) -> [u8; 4] {
    let mut slot = canvas.imp().layers.borrow_mut();
    let stack = slot.as_mut().expect("a layer stack must be loaded");
    let layer = stack.active_layer_mut().expect("an active layer must exist");
    read_surface_pixel(&mut layer.surface, x, y)
}

fn layer_has_base(canvas: &LpDrawCanvas) -> bool {
    let slot = canvas.imp().layers.borrow();
    slot.as_ref()
        .and_then(|s| s.layers.get(s.active_index))
        .map(|l| l.base.is_some())
        .unwrap_or(false)
}

/// A canvas with a deliberately NON-UNIFORM "photo": a vertical colour ramp, so a
/// dropped base is unmistakable and no blank/garbage fill can coincidentally match.
fn canvas_with_ramp_photo(window: &gtk::Window, size: (i32, i32)) -> LpDrawCanvas {
    let (w, h) = size;
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.set_default_size(480, 360);
    window.present();
    flush_gtk_events();
    assert!(canvas.load_surface(make_surface(w, h, |x, y| {
        [
            (20 + (x * 2) % 200) as u8,
            (40 + (y * 3) % 200) as u8,
            (90 + (x + y) % 120) as u8,
            255,
        ]
    })));
    flush_gtk_events();
    canvas.allocate(480, 360, -1, None);
    flush_gtk_events();
    canvas
}

/// Commit a rectangle object by dragging in image coordinates.
fn commit_rect_object(canvas: &LpDrawCanvas, rect: (f64, f64, f64, f64)) {
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let to_widget = |x: f64, y: f64| (ox + x * scale, oy + y * scale);
    canvas.set_tool(DrawTool::Rectangle);
    let (x0, y0, x1, y1) = rect;
    let (sx, sy) = to_widget(x0, y0);
    let (ex, ey) = to_widget(x1, y1);
    canvas.imp().handle_drag_begin(sx, sy);
    // OFFSET, not absolute. `handle_drag_update`/`_end` take a press-relative delta and
    // compute the endpoint as `preview.start_widget + offset` (draw.rs:7720-7733), so
    // passing `ex, ey` committed a rect running from `x0` to `x1 + (x1 - x0)` — for
    // (60,60,160,140) a 200x160 box where 100x80 was asked for. Nothing asserted the
    // committed size, so every caller silently operated on the wrong geometry.
    canvas.imp().handle_drag_update(ex - sx, ey - sy, false);
    canvas.imp().handle_drag_end(ex - sx, ey - sy, false);
    flush_gtk_events();
    // SELF-CHECK: the object must actually cover `rect`. See
    // `assert_committed_rect_matches` for why this is not optional.
    assert_committed_rect_matches(canvas, rect);
    // `handle_drag_end` arms `suppress_click` on its commit branch (draw.rs:8180), not
    // inside `commit_shape` — so this helper leaves the flag set even though the shape
    // commit itself never touches it. Without the clear, any click a caller makes after
    // this is silently swallowed. See `release_gesture`.
    release_gesture(canvas);
}

/// **H1-a (THE DESTRUCTIVE DIRECTION): undoing an ORDINARY object edit must not
/// erase the photo.**
///
/// THE BUG. `UndoObjects` (history.rs:1531-1532) installs the wanted list and then
/// does `layer.base = base_before` UNCONDITIONALLY. Every ordinary object push site
/// passes `base_before: None`, so undoing a shape commit nulls the base; `rebake`
/// then clears the surface and — finding no base — repaints ONLY the objects. The
/// photo underneath is gone.
///
/// WHY THIS NEEDS **TWO** OBJECTS, which is not obvious and is the difference
/// between catching this bug and missing it. `Layer::rebake` early-returns when
/// `base.is_none() && objects.is_empty()`. With a SINGLE shape, undoing drops the
/// base, leaves zero objects, so rebake does nothing, the surface stays as it was,
/// and the photo SURVIVES — while the shape also fails to disappear. With two
/// objects, undoing one still leaves one object, rebake proceeds, finds no base, and
/// wipes the photo. That two-object case is exactly the user sequence the lead
/// measured: draw two rectangles, press Ctrl+Z.
fn run_undo_ordinary_object_keeps_photo_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));

    // A point far OUTSIDE both shapes, so it can only hold photo pixels.
    let probe = (450i32, 330i32);
    let photo_pixel = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        photo_pixel[3], 255,
        "the ramp photo must be opaque at the probe point before any edit"
    );

    commit_rect_object(&canvas, (60.0, 60.0, 160.0, 140.0));
    commit_rect_object(&canvas, (200.0, 60.0, 300.0, 140.0));
    assert_eq!(
        layer_object_count(&canvas),
        2,
        "two rectangle objects must be committed; with only one, undo leaves zero \
         objects and `rebake` early-returns, which HIDES this bug instead of \
         exposing it"
    );
    assert!(
        layer_has_base(&canvas),
        "committing the first object must capture a base surface"
    );

    canvas.undo();
    flush_gtk_events();

    assert_eq!(
        layer_object_count(&canvas),
        1,
        "one undo must remove exactly one of the two objects"
    );

    let after = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        after, photo_pixel,
        "ORDINARY OBJECT UNDO ERASED THE PHOTO at {probe:?}: before {photo_pixel:?}, \
         after {after:?}. UndoObjects replaces `layer.base` with `base_before` \
         unconditionally, and an ordinary object edit passes `base_before: None`, so \
         the base is dropped and the rebake repaints only the objects. The photo must \
         survive an ordinary object undo."
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **H1-a2: the SAME bug on the minimal one-object path, where it shows up as a
/// shape that refuses to disappear.**
///
/// This is the mirror image of H1-a and pins the other half of the same defect.
/// With one object, undoing drops the base and empties the object list, so
/// `rebake` early-returns and the surface is left UNCHANGED — the photo survives,
/// but the shape the user just undid is still painted. So "the photo is fine" and
/// "the undo actually happened" cannot both be true for a single object today.
///
/// A naive fix that only stops replacing the base makes H1-a pass; this test then
/// still fails unless the base is handled correctly in BOTH directions. That is the
/// point of having both.
///
/// WHAT THIS PROBES, AND WHY IT IS A FILLED SHAPE. The obvious probe for "the shape is
/// gone" is a point inside the shape's box — but the default `FillMode` is
/// `StrokeOnly` (draw.rs:346), so a rectangle paints a ~2px outline and nothing else.
/// An interior probe then reads pure photo both before and after the commit, and an
/// assertion like `after_undo != after_commit` would be comparing photo to photo and
/// could never fail, however broken the undo is. Rather than weaken the assertion,
/// this test sets `FillMode::FillAndStroke` with an explicit black fill so the whole
/// interior is genuinely painted, then asserts THREE things in sequence:
///
/// 1. the probe reads the photo value before the commit (and is opaque),
/// 2. it reads exactly the fill colour after the commit — proof the probe really is
///    observing the shape, not a stroke-free hole,
/// 3. it reads the photo value AGAIN after the undo.
///
/// Step 3 is exact equality with the pre-commit photo, not "differs from committed": a
/// rebake that clears to transparent, or paints garbage, would satisfy a mere
/// inequality while still having destroyed the photo.
fn run_undo_single_object_removes_the_shape_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));

    // A point INSIDE the shape's box. Read the photo BEFORE any shape exists, so the
    // post-undo assertion can demand the photo back BY VALUE instead of settling for
    // "different from the committed frame".
    let inside = (130i32, 120i32);
    let photo_pixel = read_layer_px(&canvas, inside.0, inside.1);
    assert_eq!(
        photo_pixel[3], 255,
        "the ramp photo must be opaque at the probe point before any edit"
    );

    // The shape is FILLED on purpose. The default `FillMode` is `StrokeOnly`, so a
    // rectangle paints only its outline and this interior probe would read pure photo
    // both before AND after the commit — a comparison that cannot fail however broken
    // the undo is. An explicit black fill makes the interior an observation.
    canvas.set_fill_mode(FillMode::FillAndStroke);
    canvas.set_fill_color(gdk::RGBA::new(0.0, 0.0, 0.0, 1.0));
    commit_rect_object(&canvas, (60.0, 60.0, 200.0, 180.0));
    assert_eq!(layer_object_count(&canvas), 1);

    let after_commit = read_layer_px(&canvas, inside.0, inside.1);
    assert_eq!(
        after_commit, [0, 0, 0, 255],
        "the probe at {inside:?} must sit inside the FILLED part of the shape and so \
         read exactly the fill colour [0, 0, 0, 255]; got {after_commit:?} where the \
         photo had {photo_pixel:?}. If this fails the probe is not observing the shape \
         at all, and the post-undo assertion below would prove nothing."
    );
    assert_ne!(
        photo_pixel, after_commit,
        "the fill colour must differ from the photo underneath it, otherwise 'the \
         photo is back' and 'nothing ever happened' are indistinguishable"
    );

    canvas.undo();
    flush_gtk_events();

    assert_eq!(
        layer_object_count(&canvas),
        0,
        "one undo must clear the single object"
    );
    let after_undo = read_layer_px(&canvas, inside.0, inside.1);
    assert_eq!(
        after_undo, photo_pixel,
        "UNDO DID NOT ACTUALLY UNDO THE SHAPE: the pixel at {inside:?} is \
         {after_undo:?}, but it must be the PHOTO value {photo_pixel:?} that was there \
         before the shape was committed (the committed shape painted \
         {after_commit:?}). With the base dropped or mishandled by the undo, `rebake` \
         either early-returns on the empty object list and leaves the shape on screen, \
         or repaints the objects without the photo. Either way the shape the user just \
         undid is still visible."
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **H1-b (THE COUNTER-CASE): undoing a FLATTEN must still restore objects AND base.**
///
/// This is the direction a naive "never replace the base" fix would break. A flatten
/// pushes `UndoObjects { after: vec![], base_before: Some(rc) }`, and that entry MUST
/// put back both the re-editable object list and the base it was baked against.
///
/// WHY THIS NEEDS MORE THAN ONE UNDO — measured, not assumed. `commit_redact_rect`
/// pushes TWO entries: the flatten (from `flatten_for_raster_edit`) and then the
/// pixel snapshot (from `push_undo`), so the stack goes [.., flatten, pixels]. A
/// single undo pops the PIXELS entry only. Instrumented on the current code:
/// depth_after_commit=3 -> depth_after_one_undo=2, objects=0, base=false. So undoing
/// "the redact" twice is what returns to the re-editable state, and this test undoes
/// until the objects come back rather than assuming a fixed count.
///
/// It is DISJOINT from H1-a: H1-a fails if the base is DROPPED by an ordinary object
/// undo; H1-b fails if the base and objects are NOT RESTORED by a flatten undo. No
/// single wrong change satisfies both.
fn run_undo_flatten_restores_objects_and_base_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));
    commit_rect_object(&canvas, (60.0, 60.0, 200.0, 180.0));
    assert_eq!(layer_object_count(&canvas), 1);
    assert!(layer_has_base(&canvas), "the object commit must capture a base");

    // A point outside BOTH the shape and the redaction rect: pure photo.
    let probe = (450i32, 330i32);
    let photo_pixel = read_layer_px(&canvas, probe.0, probe.1);

    // A raster edit that flattens: redact writes straight into the surface through
    // the flatten-first guard, which pushes UndoObjects{after: [], base_before: Some}.
    canvas.set_tool(DrawTool::Redact);
    canvas.set_redact_mode(RedactMode::SolidBlack);
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let to_widget = |x: f64, y: f64| (ox + x * scale, oy + y * scale);
    let (rx0, ry0) = to_widget(300.0, 220.0);
    let (rx1, ry1) = to_widget(360.0, 280.0);
    canvas.imp().handle_drag_begin(rx0, ry0);
    // OFFSET, not absolute: the end lands at `(rx0 + offset)`. Passing `rx1, ry1` made
    // the redaction cover (300,220)->(660,500), clamped over the probe at (450,330), so
    // the probe read `SolidBlack` ink. It still passed because this test then undoes the
    // redaction, but it was exercising a redaction that had nothing to do with the rect
    // it documents.
    canvas.imp().handle_drag_update(rx1 - rx0, ry1 - ry0, false);
    canvas.imp().handle_drag_end(rx1 - rx0, ry1 - ry0, false);
    flush_gtk_events();

    assert_eq!(
        layer_object_count(&canvas),
        0,
        "the redact must have flattened the object list away, otherwise there is no \
         flatten entry to undo"
    );
    assert!(
        !layer_has_base(&canvas),
        "the flatten must have dropped the base, otherwise there is nothing for the \
         flatten undo to restore and this test proves nothing"
    );
    // GUARD: the redaction rect is image (300,220)-(360,280), far from the probe at
    // (450,330). Pin that, so a later fixture drift that moves the redaction over the
    // probe fails HERE with a clear message instead of corrupting the photo assertion
    // further down (which is exactly how an absolute-vs-offset coordinate bug once
    // presented as a phantom "the product erased the photo" finding).
    let after_redact = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        after_redact, photo_pixel,
        "THE REDACT ERASED THE PHOTO at {probe:?}: expected {photo_pixel:?}, got \
         {after_redact:?}. The probe is outside the redaction rect, so only the photo \
         can be there."
    );

    // Undo until the re-editable object list comes back. The first undo pops the
    // pixel snapshot; the flatten entry sits beneath it.
    let depth_before = undo_depth(&canvas);
    let mut undos = 0usize;
    while layer_object_count(&canvas) == 0 && undo_depth(&canvas) > 0 && undos < 4 {
        canvas.undo();
        flush_gtk_events();
        undos += 1;
    }

    assert_eq!(
        layer_object_count(&canvas),
        1,
        "undoing a flatten must RESTORE the re-editable object list; a fix that simply \
         stops replacing the base would LOSE the objects here. (Undid {undos} of \
         {depth_before} entries and no object ever came back.)"
    );
    assert!(
        layer_has_base(&canvas),
        "undoing a flatten must RESTORE the base it was baked against; without it the \
         objects have no captured photo to rebake onto and the image is wiped"
    );

    // The photo must be back, and the redaction gone, at the probe point.
    let restored = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        restored, photo_pixel,
        "after undoing the flatten the photo must be restored at {probe:?}: expected \
         {photo_pixel:?}, got {restored:?}"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **H1-c: undo then REDO must not erase the photo either.**
///
/// Cheap because it reuses the H1-a fixture, and it pins the redo half of the same
/// `base` handling: a fix that only repairs the undo direction can still leave redo
/// dropping the base and wiping the image.
fn run_redo_ordinary_object_keeps_photo_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));
    let probe = (450i32, 330i32);
    let photo_pixel = read_layer_px(&canvas, probe.0, probe.1);

    commit_rect_object(&canvas, (60.0, 60.0, 160.0, 140.0));
    commit_rect_object(&canvas, (200.0, 60.0, 300.0, 140.0));

    canvas.undo();
    flush_gtk_events();
    canvas.redo();
    flush_gtk_events();

    assert_eq!(
        layer_object_count(&canvas),
        2,
        "redo must put the second object back"
    );
    let after = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        after, photo_pixel,
        "UNDO/REDO ROUND TRIP ERASED THE PHOTO at {probe:?}: before {photo_pixel:?}, \
         after {after:?}. The base must survive both directions of an ordinary object \
         edit."
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

// ---------------------------------------------------------------------------
// Wave 4: `DrawObject::Stroke` SURVIVAL.
//
// Everything below exists because a committed freehand stroke is only as real as the
// pixels a later rebake reproduces from it. The feature ships NO pixel test at all
// otherwise: `stroke_tiles` is a drag-time overlay that any object edit discards, so a
// stroke that failed to become a replaysable object would look correct for exactly one
// frame and then vanish. These tests sample pixels out of the LAYER SURFACE, not the
// live display cache, so they observe what a save or an export would see.
// ---------------------------------------------------------------------------

/// Model the REAL gesture boundary after a synthetic `handle_drag_end`.
///
/// WHY THIS EXISTS. `handle_drag_end` arms `suppress_click` on every commit branch, and
/// `commit_stroke_points` arms it again at its end (draw.rs:8814). That is CORRECT product
/// behaviour: in the running app the release handler fires right after a drag, and
/// without the flag the same gesture would be committed twice.
///
/// In production the flag is cleared by `GestureClick::connect_pressed` (draw.rs:430) as
/// the NEXT press arrives. A test harness calls `handle_drag_begin`/`_update`/`_end`
/// directly, so no press ever arrives and the flag stays armed forever. `handle_click`
/// begins with `if self.suppress_click.take() { return; }`, so the next synthetic click is
/// SILENTLY SWALLOWED — the tool is never reached and the assertion then reads whatever
/// the previous gesture left behind. That produces a failure that has nothing to do with
/// the behaviour under test.
///
/// So every helper here that ends a drag calls this, and a click after a drag always
/// lands. Call it only AFTER `handle_drag_end`: clearing it earlier would let the drag's
/// own trailing events be re-processed.
fn release_gesture(canvas: &LpDrawCanvas) {
    canvas.imp().suppress_click.set(false);
}

/// Drag a freehand stroke through the REAL canvas drag path, in IMAGE coordinates.
///
/// `image_pts` is the path in image space and is converted through `fit()`, because
/// `handle_drag_begin`/`_update`/`_end` all take WIDGET coordinates. The caller must
/// have set the tool and colour first — this helper deliberately does not, so each test
/// states the tool it is exercising.
fn drag_stroke(canvas: &LpDrawCanvas, image_pts: &[(f64, f64)]) {
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let to_widget = |p: (f64, f64)| (ox + p.0 * scale, oy + p.1 * scale);
    let &first = image_pts.first().expect("a stroke needs at least one point");
    let &last = image_pts.last().expect("a stroke needs at least one point");
    let (sx, sy) = to_widget(first);
    canvas.imp().handle_drag_begin(sx, sy);
    // Feed every point after the first. `SmoothStroke::push_point` de-dupes anything
    // closer than 0.25px to the last ACCEPTED point, so a coarse straight line is fine
    // and this does not need to interpolate.
    for &p in &image_pts[1..] {
        let (wx, wy) = to_widget(p);
        canvas.imp().handle_drag_update(wx - sx, wy - sy, false);
    }
    let (ex, ey) = to_widget(last);
    canvas.imp().handle_drag_end(ex - sx, ey - sy, false);
    flush_gtk_events();
    // The stroke commit armed `suppress_click`; without this a following click is dropped.
    release_gesture(canvas);
}

/// A rectangular patch of LAYER-SURFACE pixels, row-major.
///
/// A single probe pixel is the wrong instrument for a 1.5px pencil line: whether the ink
/// falls on row N or N-1 depends on Cairo's antialias-off coverage rule and on the line
/// width, so a one-pixel assertion is fragile for a reason that has nothing to do with the
/// property under test. A patch sidesteps that while staying STRICT: "no pixel in this
/// patch changed" and "every pixel in this patch is byte-identical after the rebake" are
/// both exact statements about real pixels.
fn sample_layer_patch(canvas: &LpDrawCanvas, x0: i32, y0: i32, w: i32, h: i32) -> Vec<[u8; 4]> {
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            out.push(read_layer_px(canvas, x, y));
        }
    }
    out
}

/// The patch that brackets a stroke drawn through `y` between `x0` and `x1`.
///
/// Deliberately generous vertically (Pencil paints 1.5px, so the ink lands within a pixel
/// or two of the path) and exact horizontally, so it covers the ink without covering
/// anything else the test asserts about.
fn stroke_path_patch(canvas: &LpDrawCanvas, x0: i32, x1: i32, y: i32) -> Vec<[u8; 4]> {
    sample_layer_patch(canvas, x0, y - 8, x1 - x0 + 1, 17)
}

/// The active layer's last object, or a panic naming what was expected.
fn last_object(canvas: &LpDrawCanvas) -> crate::widgets::draw::objects::DrawObject {
    let slot = canvas.imp().layers.borrow();
    slot.as_ref()
        .and_then(|s| s.layers.get(s.active_index))
        .and_then(|l| l.objects.last())
        .cloned()
        .expect("the active layer must hold at least one object")
}

/// **W4-1 (THE ESSENTIAL ONE): a committed stroke must survive a FORCED full rebake.**
///
/// THE DEFECT THIS PINS. Eager rebaking means the layer surface already holds the
/// stroke the moment it is committed, so "the pixels look right" proves nothing on its
/// own — that could equally be the drag's `stroke_tiles` overlay, or a one-shot raster
/// bake. The property that actually matters is that the stroke is REBUILDABLE: the
/// object is in `layer.objects`, and replaying the list reproduces the ink.
///
/// So this forces a full `rebake_layer` and samples a PATCH covering the stroke's path.
/// `rebake` CLEARS the surface and repaints base + objects, so anything that only lived
/// in the tile overlay or in a one-off bake is gone by the time the assertion runs. A
/// stroke that reached the pixels but not the object list fails here and nowhere else.
///
/// SEAM USED: `canvas.imp().rebake_layer(active_index)` — the same private method the
/// production commit path calls, reachable from here because `tests` is a child module
/// of `draw`. It is the only seam that forces a rebuild WITHOUT also appending an object,
/// so the pixel assertion cannot be satisfied by the second commit's own paint.
fn run_stroke_object_survives_rebake_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));
    // A patch bracketing the path the stroke will take, so the assertion observes the
    // ink without depending on which exact row a 1.5px pencil line lands in.
    let patch = stroke_path_patch(&canvas, 108, 152, 120);
    let objects_before = layer_object_count(&canvas);

    canvas.set_tool(DrawTool::Pencil);
    canvas.set_color(gdk::RGBA::new(0.0, 0.0, 0.0, 1.0));
    // A straight horizontal run THROUGH the probe at y=120, from x=110 to x=150.
    drag_stroke(
        &canvas,
        &[(110.0, 120.0), (130.0, 120.0), (150.0, 120.0)],
    );

    assert_eq!(
        layer_object_count(&canvas),
        objects_before + 1,
        "committing a freehand stroke must ADD one re-editable object; an unchanged \
         count means the stroke was baked into pixels only and can never be replayed"
    );
    let last = last_object(&canvas);
    let crate::widgets::draw::objects::DrawObject::Stroke { tool, points, width, .. } = &last
    else {
        panic!("the newest object must be a DrawObject::Stroke, got {last:?}");
    };
    assert!(
        *tool == DrawTool::Pencil,
        "the stroke object must remember the tool it was committed with, got {tool:?}"
    );
    assert!(
        !points.is_empty(),
        "the stroke object must carry the drag's points; an empty list paints nothing"
    );
    assert!(
        *width > 0.0,
        "the stroke object must carry a positive width, got {width}"
    );

    // The ink is on the surface BEFORE the rebake. Record it so the post-rebake
    // assertion can demand the SAME pixels rather than merely "something changed".
    let before_rebake = stroke_path_patch(&canvas, 108, 152, 120);
    assert_ne!(
        before_rebake, patch,
        "the committed stroke changed NOTHING in the patch covering its own path. The 
         commit itself is broken, so the rebake assertion below would prove nothing."
    );

    // ---- THE FORCED REBAKE: clear + repaint base and objects. ----
    assert!(
        canvas.imp().rebake_layer(0),
        "the layer must be able to rebake; a false here means the rebuild failed and \
         the surface is left in an undefined state"
    );
    flush_gtk_events();

    let after_rebake = stroke_path_patch(&canvas, 108, 152, 120);
    assert_eq!(
        after_rebake, before_rebake,
        "THE STROKE DID NOT SURVIVE THE REBAKE: the {} sampled pixels along its own path 
         are not byte-identical after the rebuild. `rebake` clears the surface and 
         repaints the base plus every object, so a stroke missing here was never in 
         `layer.objects` — it existed only as drag-time tiles or a one-shot bake.",
        before_rebake.len()
    );
    assert_eq!(
        layer_object_count(&canvas),
        objects_before + 1,
        "the rebake must not drop the stroke object either"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **W4-2: ONE undo removes a committed stroke — the ink AND the object.**
///
/// Both halves matter and they fail independently. Dropping the object while leaving the
/// ink means the surface is stale; removing the ink while keeping the object means the
/// next rebake paints it back. `UndoObjects` does both from one entry, so this asserts on
/// both and uses exactly ONE `undo()`: a loop would hide a commit that pushed several
/// entries and leave the user needing three presses to undo one stroke.
fn run_stroke_object_undo_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));
    let patch = stroke_path_patch(&canvas, 108, 152, 120);
    let objects_before = layer_object_count(&canvas);
    let depth_before = undo_depth(&canvas);

    canvas.set_tool(DrawTool::Pencil);
    canvas.set_color(gdk::RGBA::new(0.0, 0.0, 0.0, 1.0));
    drag_stroke(
        &canvas,
        &[(110.0, 120.0), (130.0, 120.0), (150.0, 120.0)],
    );

    let committed = stroke_path_patch(&canvas, 108, 152, 120);
    assert_ne!(
        committed, patch,
        "the stroke must be on the surface before the undo; otherwise this test cannot 
         distinguish 'the undo worked' from 'nothing ever happened'"
    );
    assert_eq!(
        undo_depth(&canvas),
        depth_before + 1,
        "one stroke commit must push exactly ONE undo entry, so one press undoes it"
    );

    canvas.undo();
    flush_gtk_events();

    assert_eq!(
        layer_object_count(&canvas),
        objects_before,
        "one undo must remove the stroke object"
    );
    let after_undo = stroke_path_patch(&canvas, 108, 152, 120);
    assert_eq!(
        after_undo, patch,
        "ONE UNDO DID NOT REMOVE THE INK: every pixel in the patch covering the stroke's 
         path must be byte-identical to the pre-commit state again. Either the undo left 
         the surface stale, or it repainted the object list without the base."
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **W4-3: a stroke committed on a layer with a NON-ZERO offset must land where it was
/// drawn, and stay there across a rebake.**
///
/// THE DEFECT THIS PINS — and it is invisible on an untranslated layer, which is why it
/// needs its own test. Object geometry is LAYER-LOCAL, and a layer's surface is a
/// separate surface that `composite_into_bgra` blits at `(offset_x, offset_y)`
/// (layers.rs:604-607). The drag, however, supplies IMAGE coordinates. So
/// `commit_stroke_points` converts with
/// `points.iter().map(|&(x, y)| (x - ox, y - oy))` (draw.rs:8711 in the current tree) —
/// the same conversion `commit_shape` performs for its own geometry.
///
/// THE PRECISE FAILURE MODE. Drop that subtraction and the stored points stay in IMAGE
/// space but get painted as if they were LAYER-LOCAL, so the ink appears on the layer
/// surface displaced by exactly `(offset_x, offset_y)` — and then displaced AGAIN when
/// the surface is composited at the offset. On a zero-offset layer both bugs cancel and
/// nothing looks wrong, which is exactly why this test gives the layer a real offset.
///
/// TWO ASSERTIONS, both on the LAYER SURFACE (`read_layer_px`, not the display output):
/// the ink must be at the drawn point MINUS the offset, and the pixel at the drawn point
/// itself must still be untouched photo. The second is what catches the missing
/// subtraction — that bug puts the ink at the wrong one of the two pixels.
fn run_stroke_object_is_layer_local_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));

    // A deliberately non-zero offset, set BEFORE the commit. Both axes, so a sign error
    // in either component shows up.
    const OFF_X: i32 = 12;
    const OFF_Y: i32 = 8;
    {
        let mut slot = canvas.imp().layers.borrow_mut();
        let layer = slot
            .as_mut()
            .and_then(|s| s.layers.get_mut(s.active_index))
            .expect("an active layer must exist");
        layer.offset_x = OFF_X;
        layer.offset_y = OFF_Y;
    }
    flush_gtk_events();

    // The point the user draws through, in IMAGE coordinates.
    let drawn = (130i32, 120i32);
    // Where that must land on the LAYER SURFACE, and the pixel that must stay clean.
    let expected_local = (drawn.0 - OFF_X, drawn.1 - OFF_Y);
    let photo_at_local = read_layer_px(&canvas, expected_local.0, expected_local.1);
    let photo_at_drawn = read_layer_px(&canvas, drawn.0, drawn.1);
    assert_eq!(
        photo_at_local[3], 255,
        "the ramp photo must be opaque at the expected local point before any edit"
    );

    canvas.set_tool(DrawTool::Pencil);
    canvas.set_color(gdk::RGBA::new(0.0, 0.0, 0.0, 1.0));
    // Draw horizontally through the IMAGE point. `drag_stroke` converts through `fit()`,
    // so these ARE image coordinates whatever the layer offset is.
    drag_stroke(
        &canvas,
        &[
            (drawn.0 as f64 - 20.0, drawn.1 as f64),
            (drawn.0 as f64, drawn.1 as f64),
            (drawn.0 as f64 + 20.0, drawn.1 as f64),
        ],
    );

    assert_eq!(
        layer_object_count(&canvas),
        1,
        "the drag must commit exactly one stroke object"
    );
    let last = last_object(&canvas);
    let crate::widgets::draw::objects::DrawObject::Stroke { points, .. } = &last else {
        panic!("the newest object must be a DrawObject::Stroke, got {last:?}");
    };
    // The stored coordinates must be the IMAGE path MINUS the layer offset. This is the
    // assertion that reads the subtraction directly, before any painting is involved.
    let min_x = points.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    let max_x = points.iter().map(|p| p.0).fold(f64::MIN, f64::max);
    assert!(
        (min_x - (drawn.0 as f64 - 20.0 - OFF_X as f64)).abs() < 1e-6,
        "the stored points must be LAYER-LOCAL, i.e. image x {} minus offset {OFF_X} = \
         {}, got a minimum x of {min_x}",
        drawn.0 as f64 - 20.0,
        drawn.0 as f64 - 20.0 - OFF_X as f64
    );
    assert!(
        (max_x - (drawn.0 as f64 + 20.0 - OFF_X as f64)).abs() < 1e-6,
        "the stored points must be LAYER-LOCAL, i.e. image x {} minus offset {OFF_X} = \
         {}, got a maximum x of {max_x}",
        drawn.0 as f64 + 20.0,
        drawn.0 as f64 + 20.0 - OFF_X as f64
    );

    let at_local = read_layer_px(&canvas, expected_local.0, expected_local.1);
    assert_ne!(
        at_local, photo_at_local,
        "the ink must be on the LAYER SURFACE at {expected_local:?} (the drawn image \
         point {drawn:?} minus the layer offset ({OFF_X},{OFF_Y})); it is still the photo \
         value {photo_at_local:?}"
    );
    let still_clean = read_layer_px(&canvas, drawn.0, drawn.1);
    assert_eq!(
        still_clean, photo_at_drawn,
        "WITH A NON-ZERO LAYER OFFSET THE INK MUST NOT SIT AT THE RAW IMAGE POINT \
         {drawn:?}: expected the untouched photo {photo_at_drawn:?}, got {still_clean:?}. \
         Ink here means `commit_stroke_points` skipped the `(x - ox, y - oy)` conversion, \
         so the stroke is stored in image space and painted as layer space — it would \
         then be displaced a second time when the layer is composited at its offset."
    );

    // ---- The same pixel must survive a forced rebake: the object replays to the same
    // place, so this also proves the conversion is stable and not just right once. ----
    assert!(
        canvas.imp().rebake_layer(0),
        "the layer must rebake"
    );
    flush_gtk_events();
    let after_rebake = read_layer_px(&canvas, expected_local.0, expected_local.1);
    assert_eq!(
        after_rebake, at_local,
        "the rebaked stroke must land on the SAME layer-local pixel {expected_local:?}: \
         at commit {at_local:?}, after rebake {after_rebake:?}. `rebake` paints objects \
         with no offset applied, so a shift here means the stored points are not \
         layer-local."
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **W4-4: a single Highlight CLICK must commit `alpha == 0.35` and `grouped == true`.**
///
/// THE DEFECT THIS PINS (found in this workstream's read-only analysis). The commit used
/// to read `stroke_overlay_alpha` / `stroke_overlay_grouped`, and those cells are written
/// only inside `handle_drag_begin`. A click never goes through the drag path, so it
/// committed whatever the PREVIOUS drag left behind — at startup, 1.0/false. A Highlight
/// click therefore painted fully opaque instead of 0.35, and a translucent Pencil click
/// painted opaque. The commit now DERIVES both from the tool and the colour
/// (draw.rs:8698-8703 in the current tree).
///
/// Asserting on the OBJECT FIELDS rather than on pixels is deliberate: `alpha` and
/// `grouped` are exactly what `paint_stroke` reads on every replay, so the field IS the
/// contract. A pixel comparison would additionally fold in Cairo's compositing rounding
/// and make a 0.35-vs-1.0 failure harder to read than the value itself.
///
/// The test is ordered to be honest about the bug it pins: it first commits a DRAG (which
/// sets the drag cells to 0.35/true), then a click. A regression that reads the drag
/// cells again would be MASKED by that ordering unless the click is checked in the other
/// direction too — so the click is also checked on a FRESH canvas whose cells are still
/// at their 1.0/false defaults. That second canvas is what actually catches the defect;
/// the first proves the click agrees with a drag.
fn run_highlight_click_alpha_check() {
    // ---- Case A: a fresh canvas, cells still at their defaults. ----
    let window = gtk::Window::new();
    window.set_default_size(480, 360);
    let canvas = canvas_with_ramp_photo(&window, (480, 360));

    canvas.set_tool(DrawTool::Highlight);
    canvas.set_color(gdk::RGBA::new(1.0, 0.0, 0.0, 1.0));
    let objects_before = layer_object_count(&canvas);

    {
        let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let click = (ox + 130.0 * scale, oy + 120.0 * scale);
        canvas.imp().handle_click(click.0, click.1);
    }
    flush_gtk_events();

    assert_eq!(
        layer_object_count(&canvas),
        objects_before + 1,
        "a single Highlight click must commit ONE stroke object; an unchanged count \
         means the click produced no durable object at all"
    );
    let last = last_object(&canvas);
    let crate::widgets::draw::objects::DrawObject::Stroke {
        tool,
        alpha,
        grouped,
        points,
        ..
    } = &last
    else {
        panic!("a Highlight click must commit a DrawObject::Stroke, got {last:?}");
    };
    assert!(
        *tool == DrawTool::Highlight,
        "the click must commit the Highlight tool, got {tool:?}"
    );
    assert_eq!(
        points.len(),
        1,
        "a click is a ONE-point stroke (a dab), got {} points",
        points.len()
    );
    assert!(
        (alpha - 0.35).abs() < 1e-9,
        "A HIGHLIGHT CLICK MUST COMMIT alpha 0.35, got {alpha}. A click never runs \
         `handle_drag_begin`, which is the ONLY writer of `stroke_overlay_alpha`, so a \
         commit that reads that cell gets its 1.0 default and paints the highlight \
         fully opaque."
    );
    assert!(
        *grouped,
        "a Highlight's alpha is below 1.0, so the stroke must be GROUPED: without it a \
         self-overlapping highlight composites segment by segment and darkens at every \
         crossing"
    );

    // ---- Case B: after a real drag, the click must still agree. ----
    // This is the same assertion with the drag cells primed to something the click would
    // have to match anyway, so it also catches a fix that hard-codes 0.35/true for every
    // tool rather than deriving it — a Pencil click is checked below for that.
    canvas.set_tool(DrawTool::Highlight);
    drag_stroke(&canvas, &[(200.0, 200.0), (260.0, 200.0)]);
    let dragged = last_object(&canvas);
    let crate::widgets::draw::objects::DrawObject::Stroke {
        alpha: drag_alpha,
        grouped: drag_grouped,
        ..
    } = &dragged
    else {
        panic!("the highlight drag must commit a DrawObject::Stroke");
    };
    assert!(
        (drag_alpha - 0.35).abs() < 1e-9 && *drag_grouped,
        "a Highlight DRAG must also commit alpha 0.35 / grouped, got {drag_alpha} / \
         {drag_grouped}"
    );

    // ---- Case C: the rule is DERIVED, not a hard-coded highlight special case. ----
    // An opaque Pencil click must be ungrouped at alpha 1.0; a translucent one must be
    // grouped at its colour alpha. If `commit_stroke_points` had simply been patched to
    // "always 0.35/true", this fails.
    canvas.set_tool(DrawTool::Pencil);
    canvas.set_color(gdk::RGBA::new(0.0, 0.0, 0.0, 1.0));
    {
        let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let click = (ox + 300.0 * scale, oy + 120.0 * scale);
        canvas.imp().handle_click(click.0, click.1);
    }
    flush_gtk_events();
    let opaque = last_object(&canvas);
    let crate::widgets::draw::objects::DrawObject::Stroke { alpha, grouped, .. } = &opaque else {
        panic!("an opaque Pencil click must commit a DrawObject::Stroke");
    };
    assert!(
        (alpha - 1.0).abs() < 1e-9 && !*grouped,
        "an OPAQUE Pencil click must commit alpha 1.0 / ungrouped, got {alpha} / \
         {grouped}. A stroke that is opaque has nothing to composite, so grouping it is \
         wasted work, and an alpha below 1.0 would make a pencil line translucent."
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **W4-5: resizing a Stroke through the canvas's 8-handle path moves its points, scales
/// its width, and costs exactly ONE undo entry.**
///
/// The naive remap arithmetic is unit-tested against SHAPES in objects.rs
/// (`unit_resize_linearity`, `unit_resize_raw_clamp_prevents_inversion`), and
/// `unit_resize_raw_clamp_prevents_inversion` does assert that a `SelectionHandle::Right`
/// drag leaves the undragged left edge fixed — but on a Shape's raw box. None of them
/// covers a STROKE, and none covers this at all:
/// the CANVAS path — `handle_drag_begin` arming `object_resize_orig`, the tick calling
/// `raw_resize_boxes` + `resize_active_object`, and `handle_drag_end` pushing one
/// `UndoObjects` entry built from the press-time clone. That path is where a stroke could
/// be dropped (no `Stroke` arm in the remap) or where a drag could push one entry per
/// tick, and neither would fail an objects.rs unit test.
///
/// The assertions are ordered so a no-op resize cannot pass: the width must GROW, the
/// point span must GROW, and the undo entry must be exactly one — a drag that silently
/// did nothing would leave the width and the entry count both unchanged.
fn run_stroke_object_resize_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));

    canvas.set_tool(DrawTool::Pencil);
    canvas.set_color(gdk::RGBA::new(0.0, 0.0, 0.0, 1.0));
    drag_stroke(
        &canvas,
        &[(110.0, 120.0), (130.0, 120.0), (150.0, 120.0)],
    );

    let (bx0, by0, bx1, by1) = object_bounds(&canvas, 0);
    let original_width = object_width(&canvas, 0);
    let original_height = by1 - by0;
    let crate::widgets::draw::objects::DrawObject::Stroke {
        points: before_points,
        width: before_width,
        ..
    } = last_object(&canvas)
    else {
        panic!("the fixture must hold a DrawObject::Stroke");
    };
    let before_span = before_points
        .iter()
        .map(|p| p.0)
        .fold(f64::MIN, f64::max)
        - before_points.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    // Captured from the OBJECT'S OWN POINTS, before the drag. This is the unpadded
    // geometry, and the after-drag comparison below reads the same field, so the two
    // sides can never be padded-vs-raw.
    let before_min_x = before_points.iter().map(|p| p.0).fold(f64::MAX, f64::min);

    // Force scale 1 so a widget-space delta IS an image-space delta, and verify it rather
    // than assume it — the same discipline the T1 linearity test uses.
    canvas.set_zoom(1.0);
    flush_gtk_events();
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    assert!(
        (scale - 1.0).abs() < 1e-6,
        "this test requires fit() scale == 1.0 so widget offsets are image deltas; got \
         {scale}"
    );

    // Select the stroke, then grab its RIGHT edge handle.
    select_object_at(&canvas, (130.0, 120.0));
    let grab_wx = ox + bx1 * scale;
    let grab_wy = oy + (by0 + original_height * 0.5) * scale;
    canvas.imp().handle_drag_begin(grab_wx, grab_wy);
    let armed = canvas.imp().object_resize_orig.borrow().clone();
    assert!(
        armed.is_some(),
        "pressing on the stroke's selected edge handle must arm an OBJECT resize; if \
         this is None the handle was missed and the resize path is not driven at all"
    );

    let depth_before = undo_depth(&canvas);
    // Two ticks, then end: a drag reports a cumulative offset, and ending at 30 must
    // produce ONE entry for the whole gesture.
    canvas.imp().handle_drag_update(10.0, 0.0, false);
    canvas.imp().handle_drag_update(30.0, 0.0, false);
    canvas.imp().handle_drag_end(30.0, 0.0, false);
    flush_gtk_events();

    let (nx0, _, nx1, _) = object_bounds(&canvas, 0);
    let new_width = nx1 - nx0;
    assert!(
        new_width > original_width,
        "resizing the RIGHT handle by +30 must WIDEN the stroke: {original_width} -> \
         {new_width}. A width that did not grow means the drag did nothing, and the \
         remaining assertions would be vacuous."
    );
    // THE "LEFT EDGE DID NOT MOVE" CLAIM IS MADE BELOW IN TWO EXACT FORMS.
    //
    // It is deliberately NOT made as `object_bounds()` vs itself within a loose bound.
    // That returns `DrawObject::bounds()` — the box PADDED by `shape_margin` =
    // `width/2 + 2` — and a right-handle resize SCALES the stroke width (`remap_bounds`
    // applies the geometric mean of the axis scales, which is correct: a stretched stroke
    // must not keep hairline ink). A wider stroke has a LARGER margin, so the PADDED left
    // edge necessarily creeps outward by exactly `new_margin - old_margin` even though no
    // point moved.
    //
    // MEASURED on this fixture: padded x0 goes 107.25 -> 107.00784325835077, a delta of
    // -0.2421567 px, which is exactly `(1.9843135/2 + 2) - (1.5/2 + 2)` for the width
    // 1.5 -> 1.9843135 that the 1.75x horizontal scale produces.
    //
    // So that creep is asserted against its CLOSED FORM, not a threshold: a loose bound
    // here would be pointless, because a real horizontal shift of a fraction of a pixel is
    // exactly the bug class this task produced twice. The unpadded claim is asserted
    // separately against the object's own points.


    let crate::widgets::draw::objects::DrawObject::Stroke {
        points: after_points,
        width: after_width,
        ..
    } = last_object(&canvas)
    else {
        panic!("the resize must not change the object's variant");
    };
    let after_span = after_points
        .iter()
        .map(|p| p.0)
        .fold(f64::MIN, f64::max)
        - after_points.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    // ---- FORM 1 (padded box): the creep equals the margin change EXACTLY. ----
    //
    // This is a 1e-6 assertion, not a threshold, and it still exercises the canvas path:
    // it fails on any left-edge movement the margin change does not fully explain. The
    // sign is negative because a larger margin extends further LEFT.
    let expected_creep = (after_width / 2.0 + 2.0) - (before_width / 2.0 + 2.0);
    assert!(
        (nx0 - bx0 + expected_creep).abs() < 1e-6,
        "the PADDED left edge must creep by exactly the stroke-margin change: observed 
         {bx0} -> {nx0} (delta {}), expected -{expected_creep} (width {before_width} 
         -> {after_width}). Any residual is a real shift of the undragged edge, not 
         padding.",
        nx0 - bx0
    );

    // ---- FORM 2 (unpadded geometry): the leftmost POINT did not move at all. ----
    // Both sides read `points[].0` off the object itself, so this can never become a
    // padded-vs-raw comparison. A RIGHT handle drags only the right edge.
    let after_min_x = after_points.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    assert!(
        (after_min_x - before_min_x).abs() < 1e-6,
        "a RIGHT-handle resize must not move the stroke's LEFT POINT: {before_min_x} -> 
         {after_min_x}"
    );
    assert!(
        after_span > before_span + 1.0,
        "the stroke's POINTS must spread out, not just its bounds: horizontal span \
         {before_span} -> {after_span}"
    );
    assert!(
        after_width > before_width,
        "the stroke WIDTH must scale with the resize, or a stretched stroke keeps \
         hairline ink: {before_width} -> {after_width}"
    );

    assert_eq!(
        undo_depth(&canvas),
        depth_before + 1,
        "a multi-tick resize drag must push exactly ONE undo entry, not one per tick"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **W4-6 (HIGH severity): the photo must survive flatten + ordinary edit + undo ALL +
/// redo ALL.**
///
/// THE BUG THIS PINS. `commit_redact_rect` FLATTENS the layer: it bakes the objects into
/// pixels and clears `layer.objects` and `layer.base`. The undo entry for it therefore
/// records `base_before`, so undoing RESTORES a base. An ordinary object commit, by
/// contrast, records `BaseChange::Keep`. The redo direction of an entry that was created
/// in the flattened state can therefore run with `base == None`; `Layer::rebake` then
/// hits its `base.is_none() && objects.is_empty()` early return — or clears the surface
/// and blits no base — and the photo is erased even though the object list is "correct".
///
/// HOW MANY ENTRIES THE SEQUENCE REALLY HAS — measured, not assumed. A redact pushes TWO:
/// the flatten, then the pixels. So rect1 + redact(flatten, pixels) + rect2 is FOUR
/// entries, and the test asserts that count before relying on it. Undoing to the bottom and
/// redoing back to the top is what crosses every base-handling transition in both
/// directions; a partial rewind would leave rect2 unapplied and mis-state the final count.
///
/// WHY THIS SEQUENCE AND NOT A SIMPLER ONE. Every existing pixel test here covers ONE
/// flatten round trip (rect, redact, rebake). None combines a flatten with an ORDINARY
/// object edit and then crosses the history in BOTH directions, which is exactly where
/// the `Keep`/`Restore` bookkeeping for two different entries has to agree. Erasing shows
/// up as a probe pixel that stopped matching the photo.
///
/// THE PROBE CANNOT BE SATISFIED BY INK. It sits far outside every object and outside the
/// redaction rect, so its only correct value is the photo's. The assertion compares
/// against the value read BEFORE any edit, so a rebake that clears to transparent fails
/// just as loudly as one that blits a stale base.
fn run_undo_redo_around_raster_edit_keeps_photo_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    let canvas = canvas_with_ramp_photo(&window, (480, 360));
    // Bottom-right corner: outside both rectangles and outside the redaction rect.
    let probe = (450i32, 330i32);
    let photo_pixel = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        photo_pixel[3], 255,
        "the ramp photo must be opaque at the probe before any edit"
    );

    // 1. A first rectangle OBJECT.
    commit_rect_object(&canvas, (60.0, 60.0, 160.0, 140.0));
    assert_eq!(
        layer_object_count(&canvas),
        1,
        "the first rectangle must commit as one object"
    );

    // 2. A REDACT — this is the flatten. Reached through the real drag path, in image
    //    coordinates converted through `fit()`, exactly as `run_raster_edit_survives_
    //    rebake_check` does.
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let img_to_widget = |x: f64, y: f64| (ox + x * scale, oy + y * scale);
    let (rx0, ry0) = img_to_widget(300.0, 250.0);
    let (rx1, ry1) = img_to_widget(360.0, 300.0);
    canvas.set_tool(DrawTool::Redact);
    // Flat white/ramp pixels pixelate to themselves, so an unambiguous mode is required
    // for the redaction to be observable at all.
    canvas.set_redact_mode(RedactMode::SolidBlack);
    canvas.imp().handle_drag_begin(rx0, ry0);
    // `handle_drag_update` / `handle_drag_end` take an OFFSET from the drag origin, NOT
    // an absolute position (`GestureDrag`'s `dx,dy` are press-relative and are passed
    // straight through). Passing `rx1, ry1` made the effective end
    // `(rx0 + rx1, ry0 + ry1)` — on this 480x360 canvas that is (660,550), clamped, so
    // the redaction covered the whole bottom-right quadrant INCLUDING the probe at
    // (450,330). The probe then read `RedactMode::SolidBlack` ink instead of the photo,
    // and the redo assertion failed for a reason that had nothing to do with undo.
    // The guard below pins this: the probe must be untouched by the redaction.
    canvas.imp().handle_drag_update(rx1 - rx0, ry1 - ry0, false);
    canvas.imp().handle_drag_end(rx1 - rx0, ry1 - ry0, false);
    flush_gtk_events();
    assert_eq!(
        layer_object_count(&canvas),
        0,
        "the redact must have flattened the live objects; an object still present means \
         the flatten did not run and this test is not covering the bug it exists for"
    );
    // The redact must leave the photo intact: its rect is image x 300..360, y 250..300,
    // far from the probe at (450,330).
    let after_redact = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        after_redact, photo_pixel,
        "THE REDACT ERASED THE PHOTO at {probe:?}: expected {photo_pixel:?}, got \
         {after_redact:?}. The probe is outside the redaction rect, so only the photo \
         can be there."
    );

    // 3. A second rectangle OBJECT, committed on top of the flattened layer.
    commit_rect_object(&canvas, (200.0, 60.0, 280.0, 140.0));
    assert_eq!(
        layer_object_count(&canvas),
        1,
        "the second rectangle must commit as one object on the flattened layer"
    );
    // LOCALISATION PROBE: is the photo still intact HERE, after committing an ordinary
    // object on top of a flattened layer? This is not part of the property under test —
    // it exists so a failure points at the exact transition instead of a range.
    let after_rect2 = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        after_rect2, photo_pixel,
        "THE PHOTO WAS ALREADY GONE AFTER COMMITTING RECT2 ON TOP OF A FLATTEN, before \
         any undo or redo: expected {photo_pixel:?} at {probe:?}, got {after_rect2:?}. \
         That localises the defect to the ordinary-object commit that follows a flatten."
    );

    // 4. Undo ALL THE WAY DOWN (depth_all times), not a hard-coded 3.
    //
    // MEASURED, not assumed: `commit_redact_rect` pushes TWO undo entries — a flatten
    // (`UndoObjects`) and then the pixels — so the depth goes 1 (rect1) -> 3 (redact) ->
    // 4 (rect2). Pinning the count IS part of the finding, so it is asserted below rather
    // than looped past: "undo until empty" alone would also pass on a history that had
    // silently gained or lost an entry. (An earlier draft of this test assumed a redact
    // cost ONE entry and asserted 3 undos left 0 objects; it left 1, which is what
    // exposed the miscount.)
    let depth_all = undo_depth(&canvas);
    assert_eq!(
        depth_all, 4,
        "the sequence must hold exactly 4 entries: rect1, the redact's flatten, the \
         redact's pixels, and rect2. Got {depth_all}."
    );
    for i in 1..=depth_all {
        assert!(
            canvas.can_undo(),
            "the history must still hold an entry for undo #{i} of {depth_all}"
        );
        canvas.undo();
        flush_gtk_events();
    }
    assert!(
        !canvas.can_undo(),
        "undoing all {depth_all} entries must exhaust the history"
    );
    assert_eq!(
        undo_depth(&canvas),
        0,
        "the undo stack must be empty after undoing all {depth_all} entries"
    );
    assert_eq!(
        layer_object_count(&canvas),
        0,
        "undoing every entry must return the layer to its original objectless state"
    );
    let after_undos = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        after_undos, photo_pixel,
        "UNDOING EVERYTHING ERASED THE PHOTO at {probe:?}: expected {photo_pixel:?}, got \
         {after_undos:?}. The probe is outside every object and every redaction, so only \
         the photo can be there."
    );

    // 5. Redo exactly as many times as we undid. This is the direction the HIGH bug is
    //    in: an entry replayed after a flatten can run with `base == None`, and
    //    `Layer::rebake` then clears the surface without blitting a base.
    for i in 1..=depth_all {
        assert!(
            canvas.can_redo(),
            "the history must still hold an entry for redo #{i} of {depth_all}"
        );
        canvas.redo();
        flush_gtk_events();
    }
    assert_eq!(
        undo_depth(&canvas),
        depth_all,
        "redoing every entry must return the history to its original depth {depth_all}"
    );
    let after_redos = read_layer_px(&canvas, probe.0, probe.1);
    assert_eq!(
        after_redos, photo_pixel,
        "REDO AFTER A FLATTEN ERASED THE PHOTO at {probe:?}: expected the pre-undo photo \
         {photo_pixel:?}, got {after_redos:?}. An entry replayed after the flatten can \
         run with `base == None`; `Layer::rebake` then clears the surface without \
         blitting a base, so everything outside the objects — including the photo — is \
         wiped. This is the data-loss bug, not a cosmetic difference."
    );
    assert_eq!(
        layer_object_count(&canvas),
        1,
        "redoing everything must restore rect2 on the flattened layer: exactly one object"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// A canvas on `window` whose active layer is a FLAT fill of `color`.
///
/// The flat fill matters for the translucent-stroke test: a composite at effective alpha
/// `a` over base `c` is `(1-a)*c`, so with a NON-uniform base a once-covered pixel at one
/// coordinate legitimately differs from a once-covered pixel at another. That would make
/// a crossing-vs-single-cover equality fail against a CORRECT implementation. See
/// `run_stroke_self_overlap_does_not_darken_check`.
fn canvas_with_flat_fill(
    window: &gtk::Window,
    size: (i32, i32),
    color: [u8; 4],
) -> LpDrawCanvas {
    let (w, h) = size;
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.set_default_size(480, 360);
    window.present();
    flush_gtk_events();
    assert!(canvas.load_surface(make_surface(w, h, move |_, _| color)));
    flush_gtk_events();
    canvas.allocate(480, 360, -1, None);
    flush_gtk_events();
    canvas
}

/// **W7-1: a grouped translucent stroke must NOT darken where it crosses itself.**
///
/// THE DEFECT THIS PINS, and why it needs a pixel test rather than an objects.rs unit
/// test. `paint_stroke` (objects.rs:707-763) paints every segment at alpha 1.0 into a
/// Cairo GROUP when `grouped` is set, then composites that group ONCE at the stroke's
/// alpha. Drop the grouping and each segment composites separately, so a pixel covered
/// twice becomes `1 - (1-a)^2` instead of `a`: at a = 0.5 that is 0.75 vs 0.5. On a white
/// base that is ~64/255 versus ~127/255 — a 63-level error the user sees as a dark blob
/// at every place the stroke crosses itself, and it reappears after any rebake.
///
/// THE ORACLE IS INTERNAL — no reference render is needed, and NONE of this is a
/// tolerance. Grouping means "flatten the path to full opacity, then scale by alpha once",
/// so the coverage COUNT cannot affect the result: a twice-covered pixel must be
/// byte-identical to a once-covered pixel of the same stroke. The equality is exact and
/// self-calibrating — it does not depend on what alpha the product chose, what colour it
/// used, or on Cairo's rounding.
///
/// WHY THE BASE MUST BE UNIFORM. `read` the composite: ink at effective alpha `a` over
/// base `c` yields `(1-a)*c` plus ink. With a non-uniform base, a once-covered pixel at
/// one coordinate legitimately differs from a once-covered pixel at another — so the
/// comparison would fail even against a CORRECT implementation, and a test that fails for
/// the wrong reason is worse than no test. A flat white base makes "once-covered" a single
/// number, so any difference is attributable to coverage count alone. (This is exactly the
/// mistake an earlier draft of this test made: it used the colour ramp and would have
/// compared two different bases.)
///
/// WHY PENCIL. `stroke_line_width` returns a constant 1.5 px for Pencil and
/// `paint_pencil_step` turns ANTIALIASING OFF below 2 px, so coverage is all-or-nothing:
/// a pixel is either fully covered or untouched, with no partial-coverage fringe. A soft
/// Brush dab's coverage varies with distance from the centreline, so "crossing vs single
/// cover" there would compare two different coverages and mean nothing. That is why
/// softness is deliberately NOT exercised here rather than papered over with a tolerance.
///
/// WHY ONE STROKE, NOT TWO. Grouping is per OBJECT: two separate drags produce two
/// `DrawObject::Stroke` values and therefore two groups, so their intersection composites
/// twice by design and must be darker. The self-overlap under test is a single stroke
/// crossing its own path, so the whole X is one continuous drag.
///
/// THE PROBES ARE READ FROM THE ACTUAL INK, not guessed from the geometry. Each probe is
/// the darkest (most-covered) pixel in a small window, so it lands on a fully-covered
/// pixel whichever row the rasteriser chose. Comparing most-covered to most-covered is
/// what makes the assertion about GROUPING rather than sub-pixel placement.
fn run_stroke_self_overlap_does_not_darken_check() {
    let window = gtk::Window::new();
    window.set_default_size(480, 360);

    // Flat white, for the reason argued above.
    let canvas = canvas_with_flat_fill(&window, (480, 360), [255, 255, 255, 255]);

    let crossing = (150.0, 150.0);
    let single_cover = (125.0, 125.0);

    // Sanity BEFORE any ink: the two probe sites must hold the SAME base value, or the
    // equality below could be measuring the base rather than the composite.
    let base_cross = read_layer_px(&canvas, crossing.0 as i32, crossing.1 as i32);
    let base_single = read_layer_px(&canvas, single_cover.0 as i32, single_cover.1 as i32);
    assert_eq!(
        base_cross, base_single,
        "this test needs a UNIFORM base at both probe sites: {crossing:?} reads \
         {base_cross:?} but {single_cover:?} reads {base_single:?}"
    );

    canvas.set_tool(DrawTool::Pencil);
    // alpha 0.5 makes `commit_stroke_points` derive `grouped = true` AND makes a broken
    // group composite twice (0.75) — a large, unambiguous signal rather than a subtle one.
    canvas.set_color(gdk::RGBA::new(0.0, 0.0, 0.0, 0.5));

    // ONE continuous path that crosses ITSELF. Three legs:
    //   leg 1  (100,100) -> (200,200)   the "\" arm
    //   leg 2  (200,200) -> (200,100)   a vertical return, well clear of the crossing
    //   leg 3  (200,100) -> (100,200)   the "/" arm
    // Legs 1 and 3 cross transversally at (150,150). Legs are sampled DENSELY and
    // COLLINEARLY: `SmoothStroke` emits quadratic midpoints, but for collinear control
    // points that quad is the straight line, so each arm stays straight and the crossing
    // really is at (150,150) rather than wherever smoothing put it.
    let mut path: Vec<(f64, f64)> = Vec::new();
    let push_segment = |from: (f64, f64), to: (f64, f64), path: &mut Vec<(f64, f64)>| {
        let len = (to.0 - from.0).hypot(to.1 - from.1);
        let steps = (len / 5.0).ceil().max(1.0) as usize;
        for i in 0..=steps {
            let t = i as f64 / steps as f64;
            let p = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            // Skip a point identical to the previous one: the legs share endpoints, and a
            // duplicated point would make `push_point` emit a zero-length step.
            if path.last().is_none_or(|&last| (last.0 - p.0).hypot(last.1 - p.1) > 0.3) {
                path.push(p);
            }
        }
    };
    push_segment((100.0, 100.0), (200.0, 200.0), &mut path);
    push_segment((200.0, 200.0), (200.0, 100.0), &mut path);
    push_segment((200.0, 100.0), (100.0, 200.0), &mut path);
    drag_stroke(&canvas, &path);

    // THE FIXTURE PREMISE: exactly ONE translucent grouped stroke object. If a future
    // change split this into two objects the test would start measuring inter-object
    // compositing (which is SUPPOSED to darken), so pin it.
    assert_eq!(
        layer_object_count(&canvas),
        1,
        "the whole X must be ONE stroke object; two objects would each get their own group \
         and their intersection is supposed to darken"
    );
    let crate::widgets::draw::objects::DrawObject::Stroke {
        alpha,
        grouped,
        points,
        ..
    } = last_object(&canvas)
    else {
        panic!("the fixture must hold a DrawObject::Stroke");
    };
    assert!(
        (alpha - 0.5).abs() < 1e-9,
        "the stroke must record alpha 0.5, got {alpha}"
    );
    assert!(
        grouped,
        "a 0.5-alpha stroke MUST be recorded as grouped, or its self-overlap composites \
         twice. This is the product property under test."
    );
    assert!(
        points.len() > 40,
        "the fixture must be densely sampled for the arms to stay straight; got {} points",
        points.len()
    );

    /// The darkest (most-covered) pixel in a square window, with its coordinates.
    fn darkest_in(canvas: &LpDrawCanvas, cx: i32, cy: i32, r: i32) -> ((i32, i32), [u8; 4]) {
        let mut best: Option<((i32, i32), [u8; 4], u32)> = None;
        for y in cy - r..=cy + r {
            for x in cx - r..=cx + r {
                let px = read_layer_px(canvas, x, y);
                let luma = px[0] as u32 + px[1] as u32 + px[2] as u32;
                if best.is_none_or(|(_, _, b)| luma < b) {
                    best = Some(((x, y), px, luma));
                }
            }
        }
        let ((x, y), px, _) = best.expect("the window must contain at least one pixel");
        ((x, y), px)
    }

    let (cross_pt, cross_px) = darkest_in(&canvas, crossing.0 as i32, crossing.1 as i32, 3);
    let (single_pt, single_px) = darkest_in(&canvas, single_cover.0 as i32, single_cover.1 as i32, 2);

    // Both probes must genuinely be INK. Without this, a mis-placed probe would compare
    // two untouched white pixels and the equality below would pass while proving nothing.
    for (label, pt, px) in [
        ("crossing", cross_pt, cross_px),
        ("single-cover", single_pt, single_px),
    ] {
        assert!(
            px[0] < 240 && px[1] < 240 && px[2] < 240,
            "the {label} probe {pt:?} = {px:?} is not covered by the stroke at all; the \
             probe missed the ink and this test would compare base pixels"
        );
    }
    // The SINGLE-COVER probe must additionally be TRANSLUCENT, not near-black. This is
    // the check that "the translucent path is exercised at all": one cover at alpha 0.5
    // over white lands around 127, so a value near 0 would mean the stroke was composited
    // at alpha 1.0 and the grouping question is moot.
    //
    // It is deliberately NOT applied to the CROSSING probe. A crossing under a broken
    // group is composited 2..N times and legitimately goes almost black, so demanding
    // "not near-black" there would fire on the very defect this test exists to find and
    // would report it as a fixture problem. That is exactly what an earlier draft did:
    // forcing `grouped=false` in `paint_stroke` tripped this premise check instead of the
    // equality below, which is a worse failure message for the same bug.
    assert!(
        single_px[0] > 40 && single_px[1] > 40 && single_px[2] > 40,
        "the single-cover probe {single_pt:?} = {single_px:?} is nearly opaque black, so \
         this stroke was composited at alpha 1.0 and the translucent path is not \
         exercised; the grouping comparison would be vacuous"
    );

    // THE ASSERTION. Grouped painting composites once, so coverage count is irrelevant:
    // a twice-covered pixel is byte-identical to a once-covered one.
    assert_eq!(
        cross_px, single_px,
        "A GROUPED TRANSLUCENT STROKE DARKENED WHERE IT CROSSED ITSELF: the crossing at \
         {cross_pt:?} reads {cross_px:?}, but the single-cover stretch at {single_pt:?} \
         reads {single_px:?}. The crossing is darker by {}/255. With `grouped` the path is \
         painted at 1.0 into a group and composited ONCE at alpha 0.5, so both pixels must \
         be identical. A darker crossing means the segments were composited separately \
         (0.5 twice -> 0.75 effective), i.e. `paint_stroke` lost its push_group / \
         pop_group_to_source / paint_with_alpha sequence.",
        (single_px[0] as i32 - cross_px[0] as i32).abs()
    );

    // The property must survive the REPLAY, not just the commit: this is the path a save
    // or an export takes, and it is where a grouping bug in `paint_stroke` lands.
    assert!(canvas.imp().rebake_layer(0), "the layer must rebake");
    flush_gtk_events();
    let cross_after = read_layer_px(&canvas, cross_pt.0, cross_pt.1);
    let single_after = read_layer_px(&canvas, single_pt.0, single_pt.1);
    assert_eq!(
        cross_after, single_after,
        "AFTER A REBAKE the self-crossing darkened: crossing {cross_pt:?} = {cross_after:?} \
         vs single cover {single_pt:?} = {single_after:?}. The replay in `paint_stroke` \
         must composite the group once on the rebake path too."
    );
    assert_eq!(
        cross_after, cross_px,
        "the rebake must reproduce the committed pixels exactly at the crossing: \
         {cross_px:?} -> {cross_after:?}"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

// ---------------------------------------------------------------------------
// Wave 2: comprehensive regression & live widget suites for Waves 1A-1C
// ---------------------------------------------------------------------------

/// **Wave 2-1: Live object drag and resize dirty-tile invalidation.**
///
/// Populate `TiledDisplayCache` tiles on a `1024x1024` canvas (`2x2` 512px tiles) so
/// every tile starts clean (`!cache.any_dirty()`). Select a committed shape in tile
/// `(0, 0)` and perform one live drag-update tick (without releasing) and one live
/// resize-update tick (without releasing): tile `(0, 0)` must become dirty while far
/// tile `(1, 1)` stays clean.
fn run_live_object_drag_resize_dirty_tile_check() {
    use crate::widgets::draw::DrawTool;

    let window = gtk::Window::new();
    window.set_default_size(540, 540);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(1024, 1024, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(540, 540, -1, None);
    flush_gtk_events();

    commit_rect_object(&canvas, (20.0, 20.0, 120.0, 120.0));

    let populate_clean_tiles = || {
        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
        flush_gtk_events();
        let cache = canvas.imp().display_cache.borrow();
        assert_eq!((cache.cols, cache.rows), (2, 2));
        assert!(cache.has_cached_tiles(), "snapshot must populate tiled GPU cache");
        assert!(!cache.any_dirty(), "all visible tiles must start clean");
    };
    populate_clean_tiles();

    canvas.set_tool(DrawTool::Select);
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let to_widget = |x: f64, y: f64| (ox + x * scale, oy + y * scale);

    // One drag-update tick without releasing.
    let (sx, sy) = to_widget(70.0, 70.0);
    canvas.imp().handle_drag_begin(sx, sy);
    assert_eq!(canvas.test_active_object_index(), Some(0));
    assert!(canvas.imp().object_drag_orig.get().is_some());
    canvas.imp().handle_drag_update(24.0 * scale, 18.0 * scale, false);
    {
        let cache = canvas.imp().display_cache.borrow();
        assert!(
            cache.dirty[0],
            "live object drag tick in tile (0,0) must dirty tile (0,0)"
        );
        assert!(
            !cache.dirty[3],
            "far tile (1,1) must stay clean during live object drag in tile (0,0)"
        );
    }
    canvas.imp().handle_drag_end(24.0 * scale, 18.0 * scale, false);
    release_gesture(&canvas);
    flush_gtk_events();

    populate_clean_tiles();

    // One resize-update tick without releasing.
    let bounds = canvas
        .test_active_object_bounds()
        .expect("dragged object must stay selected");
    let (rx, ry) = to_widget(bounds.2, bounds.3);
    canvas.imp().handle_drag_begin(rx, ry);
    assert!(
        canvas.imp().object_resize_orig.borrow().is_some(),
        "pressing BottomRight bounds corner must initiate object resize"
    );
    canvas.imp().handle_drag_update(30.0 * scale, 24.0 * scale, false);
    {
        let cache = canvas.imp().display_cache.borrow();
        assert!(
            cache.dirty[0],
            "live object resize tick in tile (0,0) must dirty tile (0,0)"
        );
        assert!(
            !cache.dirty[3],
            "far tile (1,1) must stay clean during live object resize in tile (0,0)"
        );
    }
    canvas.imp().handle_drag_end(30.0 * scale, 24.0 * scale, false);
    release_gesture(&canvas);
    flush_gtk_events();

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **Wave 2-2: Wrapped multiline Text Pango bounds hit-test.**
///
/// Commit a narrow wrapped Text object spanning multiple lines and verify clicking
/// on the lower wrapped line hits and selects the Text object.
fn run_wrapped_multiline_text_pango_hittest_check() {
    use crate::widgets::draw::DrawTool;

    let window = gtk::Window::new();
    window.set_default_size(400, 320);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(240, 320, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(400, 320, -1, None);
    flush_gtk_events();

    canvas.set_tool(DrawTool::Text);
    canvas.begin_text_at(20.0, 20.0);
    canvas.set_active_text_style("Sans", 22.0, false, false, true);
    canvas.imp().active_text_box_width.set(Some(90.0));
    canvas.set_active_text_content("Wrapped multiline text reaches lower lines cleanly");
    assert!(canvas.commit_active_text());
    flush_gtk_events();
    assert_eq!(layer_object_count(&canvas), 1);

    let (bx0, by0, bx1, by1) = object_bounds(&canvas, 0);
    assert!(
        by1 - by0 > 45.0,
        "narrow wrapped text must span multiple lines vertically, got bounds ({bx0}, {by0}, {bx1}, {by1})"
    );
    assert!(
        bx1 - bx0 <= 125.0,
        "explicit box width must constrain wrapped text width, got bounds ({bx0}, {by0}, {bx1}, {by1})"
    );

    canvas.set_tool(DrawTool::Select);
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");

    // Click empty area first so selection is cleared.
    canvas
        .imp()
        .handle_drag_begin(ox + 220.0 * scale, oy + 300.0 * scale);
    canvas.imp().handle_drag_end(0.0, 0.0, false);
    release_gesture(&canvas);
    assert_eq!(canvas.test_active_object_index(), None);

    // Click lower wrapped line well below the first line.
    let hit_x = (bx0 + bx1) * 0.5;
    let hit_y = (by1 - 8.0).max(by0 + 30.0);
    canvas
        .imp()
        .handle_drag_begin(ox + hit_x * scale, oy + hit_y * scale);
    canvas.imp().handle_drag_end(0.0, 0.0, false);
    release_gesture(&canvas);
    assert_eq!(
        canvas.test_active_object_index(),
        Some(0),
        "clicking lower wrapped line ({hit_x}, {hit_y}) inside ({bx0}..{bx1}, {by0}..{by1}) must hit Text object"
    );

    canvas.imp().set_active_object(None);
    assert!(
        canvas.test_select_object_at(hit_x, hit_y),
        "test_select_object_at on lower wrapped line must hit Text object"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **Wave 2-3: Bucket no-op preserves live objects and undo; different-color fill
/// flattens cleanly and restores both pixels and objects on Undo.**
fn run_bucket_noop_preserves_objects_and_undo_check() {
    use crate::widgets::draw::DrawTool;

    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    // Cairo ARgb32 little-endian `[B, G, R, A]` = `[255, 0, 0, 255]` is opaque blue.
    assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 0, 0, 255])));
    flush_gtk_events();
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();

    canvas.set_color(gdk::RGBA::new(1.0, 0.0, 0.0, 1.0));
    commit_rect_object(&canvas, (90.0, 60.0, 145.0, 110.0));
    assert_eq!(layer_object_count(&canvas), 1);
    assert!(layer_has_base(&canvas));

    let flattened: std::rc::Rc<RefCell<Vec<u32>>> = std::rc::Rc::new(RefCell::new(Vec::new()));
    let flattened_c = flattened.clone();
    canvas.connect_local("objects-flattened", false, move |values| {
        if let Some(count) = values.get(1).and_then(|v| v.get::<u32>().ok()) {
            flattened_c.borrow_mut().push(count);
        }
        None
    });

    let undo_before = undo_depth(&canvas);
    let same_blue = gdk::RGBA::new(0.0, 0.0, 1.0, 1.0);
    assert!(
        !canvas.imp().bucket_fill(20.0, 20.0, same_blue),
        "same-color bucket_fill must return false"
    );

    canvas.set_tool(DrawTool::Bucket);
    canvas.set_color(same_blue);
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    canvas.imp().handle_click(ox + 20.0 * scale, oy + 20.0 * scale);
    flush_gtk_events();

    assert_eq!(layer_object_count(&canvas), 1, "no-op bucket must keep objects");
    assert!(layer_has_base(&canvas), "no-op bucket must keep layer.base");
    assert_eq!(undo_depth(&canvas), undo_before, "no-op bucket must not push undo");
    assert!(
        flattened.borrow().is_empty(),
        "no-op bucket must not emit objects-flattened"
    );
    assert_eq!(read_layer_px(&canvas, 20, 20), [255, 0, 0, 255]);

    // Now click Bucket with a different color (opaque green).
    let diff_green = gdk::RGBA::new(0.0, 1.0, 0.0, 1.0);
    canvas.set_color(diff_green);
    canvas.imp().handle_click(ox + 20.0 * scale, oy + 20.0 * scale);
    flush_gtk_events();

    assert_eq!(
        flattened.borrow().as_slice(),
        &[1],
        "effective bucket fill must emit objects-flattened(1)"
    );
    assert_eq!(layer_object_count(&canvas), 0);
    assert!(!layer_has_base(&canvas));
    assert_eq!(read_layer_px(&canvas, 20, 20), [0, 255, 0, 255]);

    // Undo restores both pre-fill pixels and the re-editable object.
    canvas.undo();
    flush_gtk_events();
    assert_eq!(
        read_layer_px(&canvas, 20, 20),
        [255, 0, 0, 255],
        "first undo must restore un-filled background pixel"
    );
    if layer_object_count(&canvas) == 0 && undo_depth(&canvas) > undo_before {
        canvas.undo();
        flush_gtk_events();
    }
    assert_eq!(layer_object_count(&canvas), 1, "undo must restore editable object");
    assert!(layer_has_base(&canvas), "undo must restore layer base");
    assert_eq!(undo_depth(&canvas), undo_before);
    assert_eq!(read_layer_px(&canvas, 20, 20), [255, 0, 0, 255]);
    assert!(
        read_layer_px(&canvas, 90, 60)[2] > 200,
        "restored rectangle border must still render red"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **Wave 2-4: Locked-layer transient commit guards & `has_changes()` fidelity.**
///
/// Verify `has_changes()` returns `true` as soon as `active_text`, `active_callout`, or
/// `floating_selection` is active (before committing). When the active layer is locked,
/// each commit returns `false`, emits `layer-locked-blocked`, and preserves the draft
/// intact; unlocking lets each commit succeed and preserve its content.
fn run_locked_layer_transient_commits_and_has_changes_check() {
    use crate::widgets::draw::DrawTool;
    use crate::widgets::draw::objects::DrawObject;
    use crate::widgets::draw::text::CalloutState;

    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();

    assert!(!canvas.has_changes(), "fresh canvas must start clean");

    let locked_hits = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let locked_hits_c = locked_hits.clone();
    canvas.connect_local("layer-locked-blocked", false, move |_| {
        locked_hits_c.set(locked_hits_c.get() + 1);
        None
    });

    // A. active_text
    canvas.set_tool(DrawTool::Text);
    canvas.begin_text_at(20.0, 20.0);
    canvas.set_active_text_content("Locked draft text");
    assert!(canvas.is_text_editing());
    assert!(
        canvas.has_changes(),
        "uncommitted active_text must mark canvas dirty via has_changes()"
    );
    assert!(canvas.set_layer_locked(0, true));
    assert!(
        !canvas.commit_active_text(),
        "commit_active_text on locked layer must return false"
    );
    assert_eq!(locked_hits.get(), 1);
    assert!(
        canvas.is_text_editing(),
        "failed locked commit must keep active_text draft intact"
    );
    assert!(canvas.has_changes());
    assert!(canvas.set_layer_locked(0, false));
    assert!(canvas.commit_active_text());
    assert!(!canvas.is_text_editing());
    assert_eq!(layer_object_count(&canvas), 1);
    match last_object(&canvas) {
        DrawObject::Text { state, .. } => assert_eq!(state.text, "Locked draft text"),
        other => panic!("expected committed Text object, got {other:?}"),
    }

    // B. active_callout
    canvas.mark_saved();
    assert!(!canvas.has_changes());
    let mut callout = CalloutState::new(
        (20.0, 50.0, 130.0, 95.0),
        (40.0, 112.0),
        gdk::RGBA::new(1.0, 1.0, 0.85, 1.0),
        gdk::RGBA::new(0.1, 0.1, 0.1, 1.0),
        2.0,
    );
    callout.caption = "Locked callout draft".to_string();
    canvas.set_active_callout(Some(callout));
    assert!(canvas.has_active_callout());
    assert!(
        canvas.has_changes(),
        "uncommitted active_callout must mark canvas dirty via has_changes()"
    );
    assert!(canvas.set_layer_locked(0, true));
    assert!(
        !canvas.commit_active_callout(),
        "commit_active_callout on locked layer must return false"
    );
    assert_eq!(locked_hits.get(), 2);
    assert!(
        canvas.has_active_callout(),
        "failed locked commit must keep active_callout draft intact"
    );
    assert!(canvas.has_changes());
    assert!(canvas.set_layer_locked(0, false));
    assert!(canvas.commit_active_callout());
    assert!(!canvas.has_active_callout());
    assert_eq!(layer_object_count(&canvas), 2);
    match last_object(&canvas) {
        DrawObject::Callout { state, .. } => assert_eq!(state.caption, "Locked callout draft"),
        other => panic!("expected committed Callout object, got {other:?}"),
    }

    // C. floating_selection: paste distinctive red patch first, select it, mark saved, then lift.
    let mut red_bytes = vec![0u8; 8 * 8 * 4];
    for px in red_bytes.as_chunks_mut::<4>().0 {
        *px = [0, 0, 255, 255];
    }
    let red_tex: gdk::Texture = gdk::MemoryTexture::new(
        8,
        8,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &glib::Bytes::from(&red_bytes),
        32,
    )
    .upcast();
    assert!(canvas.paste_texture(&red_tex));
    flush_gtk_events();
    assert_eq!(read_layer_px(&canvas, 4, 4), [0, 0, 255, 255]);

    canvas.set_tool(DrawTool::Select);
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let sx = ox;
    let sy = oy;
    let ex = ox + 16.0 * scale;
    let ey = oy + 16.0 * scale;
    canvas.imp().handle_drag_begin(sx, sy);
    canvas.imp().handle_drag_update(ex - sx, ey - sy, false);
    canvas.imp().handle_drag_end(ex - sx, ey - sy, false);
    release_gesture(&canvas);
    flush_gtk_events();
    assert!(canvas.has_selection());

    canvas.mark_saved();
    assert!(!canvas.has_changes());
    assert!(canvas.lift_selection_as_floating());
    assert!(canvas.has_floating_selection());
    assert!(
        canvas.has_changes(),
        "uncommitted floating_selection must mark canvas dirty via has_changes()"
    );
    assert!(canvas.set_layer_locked(0, true));
    assert!(
        !canvas.commit_floating_selection(),
        "commit_floating_selection on locked layer must return false"
    );
    assert_eq!(locked_hits.get(), 3);
    assert!(
        canvas.has_floating_selection(),
        "failed locked commit must keep floating_selection intact"
    );
    assert!(canvas.has_changes());
    assert!(canvas.set_layer_locked(0, false));
    assert!(canvas.commit_floating_selection());
    assert!(!canvas.has_floating_selection());
    assert_eq!(
        read_layer_px(&canvas, 4, 4),
        [0, 0, 255, 255],
        "unlocked floating_selection commit must preserve lifted red pixels"
    );

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **Wave 2-5: Transforms, merge/flatten `objects-flattened` + `active_object` clearing,
/// Undo/Redo transient hygiene, and Delete-Layer Undo restoration of pixels + objects.**
fn run_transforms_merge_flatten_undo_hygiene_and_delete_layer_check() {
    use crate::widgets::draw::DrawTool;
    use crate::widgets::draw::text::CalloutState;

    let window = gtk::Window::new();
    window.set_default_size(320, 240);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    let flattened: std::rc::Rc<RefCell<Vec<u32>>> = std::rc::Rc::new(RefCell::new(Vec::new()));
    let flattened_c = flattened.clone();
    canvas.connect_local("objects-flattened", false, move |values| {
        if let Some(count) = values.get(1).and_then(|v| v.get::<u32>().ok()) {
            flattened_c.borrow_mut().push(count);
        }
        None
    });

    let prepare_single_selected = |canvas: &LpDrawCanvas| {
        assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
        flush_gtk_events();
        canvas.allocate(320, 240, -1, None);
        flush_gtk_events();
        commit_rect_object(canvas, (20.0, 20.0, 80.0, 70.0));
        canvas.set_tool(DrawTool::Select);
        assert!(canvas.test_select_object_at(50.0, 45.0));
        assert_eq!(canvas.test_active_object_index(), Some(0));
    };

    // 1. flip_horizontal
    prepare_single_selected(&canvas);
    flattened.borrow_mut().clear();
    assert!(canvas.flip_horizontal());
    assert_eq!(flattened.borrow().as_slice(), &[1]);
    assert_eq!(canvas.test_active_object_index(), None);

    // 2. flip_vertical
    prepare_single_selected(&canvas);
    flattened.borrow_mut().clear();
    assert!(canvas.flip_vertical());
    assert_eq!(flattened.borrow().as_slice(), &[1]);
    assert_eq!(canvas.test_active_object_index(), None);

    // 3. rotate_90
    prepare_single_selected(&canvas);
    flattened.borrow_mut().clear();
    assert!(canvas.rotate_90(true));
    assert_eq!(flattened.borrow().as_slice(), &[1]);
    assert_eq!(canvas.test_active_object_index(), None);

    // 4. resize_image
    prepare_single_selected(&canvas);
    flattened.borrow_mut().clear();
    assert!(canvas.resize_image(120, 90).is_ok());
    assert_eq!(flattened.borrow().as_slice(), &[1]);
    assert_eq!(canvas.test_active_object_index(), None);

    // 5. apply_interactive_crop
    prepare_single_selected(&canvas);
    canvas.set_tool(DrawTool::Crop);
    {
        let mut slot = canvas.imp().crop_state.borrow_mut();
        let st = slot.as_mut().expect("Crop tool must initialize crop_state");
        st.rect = (10.0, 10.0, 120.0, 90.0);
    }
    assert_eq!(
        canvas.test_active_object_index(),
        None,
        "switching to Crop tool must clear active_object"
    );
    flattened.borrow_mut().clear();
    assert!(canvas.apply_interactive_crop().is_ok());
    assert_eq!(flattened.borrow().as_slice(), &[1]);
    assert_eq!(canvas.test_active_object_index(), None);

    // 6. merge_down (objects on both lower & upper layers -> count 2)
    prepare_single_selected(&canvas);
    assert!(canvas.add_empty_layer(Some("Upper".to_string())));
    commit_rect_object(&canvas, (40.0, 30.0, 110.0, 90.0));
    canvas.set_tool(DrawTool::Select);
    assert!(canvas.test_select_object_at(75.0, 60.0));
    assert_eq!(canvas.test_active_object_index(), Some(0));
    flattened.borrow_mut().clear();
    assert!(canvas.merge_down(1));
    assert_eq!(flattened.borrow().as_slice(), &[2]);
    assert_eq!(canvas.test_active_object_index(), None);

    // 7. flatten_layers (objects across 2 layers -> count 2)
    prepare_single_selected(&canvas);
    assert!(canvas.add_empty_layer(Some("Top".to_string())));
    commit_rect_object(&canvas, (40.0, 30.0, 110.0, 90.0));
    canvas.set_tool(DrawTool::Select);
    assert!(canvas.test_select_object_at(75.0, 60.0));
    assert_eq!(canvas.test_active_object_index(), Some(0));
    flattened.borrow_mut().clear();
    assert!(canvas.flatten_layers());
    assert_eq!(flattened.borrow().as_slice(), &[2]);
    assert_eq!(canvas.test_active_object_index(), None);

    // Undo / Redo clears active_object and hidden_object.
    assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    commit_rect_object(&canvas, (10.0, 10.0, 45.0, 45.0));
    let callout = CalloutState::new(
        (60.0, 20.0, 145.0, 70.0),
        (80.0, 95.0),
        gdk::RGBA::new(1.0, 1.0, 0.9, 1.0),
        gdk::RGBA::new(0.1, 0.1, 0.1, 1.0),
        2.0,
    );
    canvas.set_active_callout(Some(callout));
    assert!(canvas.commit_active_callout());
    assert_eq!(layer_object_count(&canvas), 2);

    // Active object selected before undo -> cleared; selected before redo -> cleared.
    canvas.set_tool(DrawTool::Select);
    assert!(canvas.test_select_object_at(10.0, 10.0));
    assert_eq!(canvas.test_active_object_index(), Some(0));
    canvas.undo();
    flush_gtk_events();
    assert_eq!(canvas.test_active_object_index(), None);
    assert!(canvas.test_select_object_at(10.0, 10.0));
    assert_eq!(canvas.test_active_object_index(), Some(0));
    canvas.redo();
    flush_gtk_events();
    assert_eq!(canvas.test_active_object_index(), None);
    assert_eq!(canvas.test_hidden_object_index(), None);

    // Double-click Callout sets hidden_object; undo clears hidden_object cleanly.
    assert!(canvas.test_double_click_at(100.0, 45.0));
    assert_eq!(canvas.test_hidden_object_index(), Some(1));
    canvas.undo();
    flush_gtk_events();
    assert_eq!(canvas.test_hidden_object_index(), None);
    assert_eq!(canvas.test_active_object_index(), None);
    canvas.imp().set_hidden_object(0, Some(0));
    assert_eq!(canvas.test_hidden_object_index(), Some(0));
    canvas.redo();
    flush_gtk_events();
    assert_eq!(canvas.test_hidden_object_index(), None);

    // Deleting a layer with BOTH raster pixels and an editable object, then Undo, restores BOTH.
    assert!(canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(320, 240, -1, None);
    flush_gtk_events();
    assert!(canvas.add_empty_layer(Some("Overlay".to_string())));
    assert_eq!(canvas.layer_count(), 2);
    assert_eq!(canvas.active_layer_index(), Some(1));

    let mut red_bytes = vec![0u8; 12 * 12 * 4];
    for px in red_bytes.as_chunks_mut::<4>().0 {
        *px = [0, 0, 255, 255];
    }
    let red_tex: gdk::Texture = gdk::MemoryTexture::new(
        12,
        12,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &glib::Bytes::from(&red_bytes),
        48,
    )
    .upcast();
    assert!(canvas.paste_texture(&red_tex));
    flush_gtk_events();
    canvas.set_color(gdk::RGBA::new(0.0, 1.0, 0.0, 1.0));
    commit_rect_object(&canvas, (50.0, 45.0, 120.0, 100.0));
    assert_eq!(layer_object_count(&canvas), 1);
    assert!(layer_has_base(&canvas));
    assert_eq!(read_layer_px(&canvas, 4, 4), [0, 0, 255, 255]);

    assert!(canvas.remove_active_layer());
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 1);
    assert_eq!(canvas.active_layer_index(), Some(0));

    canvas.undo();
    flush_gtk_events();
    assert_eq!(canvas.layer_count(), 2);
    assert_eq!(canvas.active_layer_index(), Some(1));
    assert_eq!(
        layer_object_count(&canvas),
        1,
        "undoing deleted layer must restore its editable objects"
    );
    assert!(layer_has_base(&canvas));
    assert_eq!(
        read_layer_px(&canvas, 4, 4),
        [0, 0, 255, 255],
        "undoing deleted layer must restore its raster pixels"
    );
    assert!(canvas.imp().rebake_layer(1));
    assert_eq!(read_layer_px(&canvas, 4, 4), [0, 0, 255, 255]);
    assert!(read_layer_px(&canvas, 50, 45)[1] > 200);

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **Wave 2-6: Callout double-click re-edit and live restyling of Highlight, Brush,
/// and Callout objects.**
fn run_callout_reedit_and_stroke_callout_restyle_check() {
    use crate::widgets::draw::DrawTool;
    use crate::widgets::draw::objects::DrawObject;
    use crate::widgets::draw::text::CalloutState;

    let window = gtk::Window::new();
    window.set_default_size(360, 280);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(240, 180, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(360, 280, -1, None);
    flush_gtk_events();

    // 1. Callout double-click re-edit: cancel restores visibility, commit replaces slot in-place.
    let mut callout = CalloutState::new(
        (25.0, 20.0, 145.0, 80.0),
        (45.0, 120.0),
        gdk::RGBA::new(1.0, 1.0, 0.9, 1.0),
        gdk::RGBA::new(0.1, 0.1, 0.1, 1.0),
        2.0,
    );
    callout.caption = "Initial".to_string();
    canvas.set_active_callout(Some(callout));
    assert!(canvas.commit_active_callout());
    flush_gtk_events();
    assert_eq!(layer_object_count(&canvas), 1);

    let before_bubble_patch = sample_layer_patch(&canvas, 35, 30, 100, 40);

    assert!(canvas.test_double_click_at(85.0, 50.0));
    assert!(canvas.has_active_callout());
    assert_eq!(canvas.test_hidden_object_index(), Some(0));

    canvas.cancel_active_callout();
    flush_gtk_events();
    assert!(!canvas.has_active_callout());
    assert_eq!(canvas.test_hidden_object_index(), None);
    assert_eq!(layer_object_count(&canvas), 1);

    assert!(canvas.test_double_click_at(85.0, 50.0));
    assert!(canvas.has_active_callout());
    assert_eq!(canvas.test_hidden_object_index(), Some(0));
    let mut edited = canvas
        .active_callout()
        .expect("double-click must populate active_callout");
    edited.caption = "Edited XYZ".to_string();
    edited.tail_tip = (120.0, 128.0);
    canvas.set_active_callout(Some(edited));
    assert!(canvas.commit_active_callout());
    flush_gtk_events();
    assert!(!canvas.has_active_callout());
    assert_eq!(canvas.test_hidden_object_index(), None);
    assert_eq!(
        layer_object_count(&canvas),
        1,
        "callout re-edit commit must replace slot 0 in-place"
    );
    match last_object(&canvas) {
        DrawObject::Callout { state, .. } => {
            assert_eq!(state.caption, "Edited XYZ");
            assert_eq!(state.tail_tip, (120.0, 128.0));
        }
        other => panic!("expected Callout object at slot 0, got {other:?}"),
    }
    let after_bubble_patch = sample_layer_patch(&canvas, 35, 30, 100, 40);
    assert_ne!(
        after_bubble_patch, before_bubble_patch,
        "re-edited callout caption must re-render on the layer surface"
    );

    // 2. Highlight stroke live restyle keeps alpha == 0.35 and grouped == true while updating RGB.
    canvas.set_tool(DrawTool::Highlight);
    canvas.set_line_width(12.0);
    canvas.set_color(gdk::RGBA::new(1.0, 1.0, 0.0, 1.0));
    drag_stroke(&canvas, &[(20.0, 150.0), (140.0, 150.0)]);
    assert_eq!(layer_object_count(&canvas), 2);

    canvas.set_tool(DrawTool::Select);
    assert!(canvas.test_select_object_at(80.0, 150.0));
    assert_eq!(canvas.test_active_object_index(), Some(1));
    canvas.set_color(gdk::RGBA::new(0.15, 0.85, 0.35, 0.95));
    flush_gtk_events();
    match last_object(&canvas) {
        DrawObject::Stroke {
            tool,
            stroke_color,
            alpha,
            grouped,
            ..
        } => {
            assert_eq!(tool, DrawTool::Highlight);
            assert!(
                (alpha - 0.35).abs() < 1e-6,
                "Highlight restyle must keep alpha 0.35, got {alpha}"
            );
            assert!(grouped, "Highlight restyle must keep grouped == true");
            assert!((stroke_color[0] - 0.15).abs() < 0.01);
            assert!((stroke_color[1] - 0.85).abs() < 0.01);
            assert!((stroke_color[2] - 0.35).abs() < 0.01);
        }
        other => panic!("expected Highlight Stroke object, got {other:?}"),
    }

    // 3. Brush stroke live restyle (`set_line_width` & `set_brush_softness`) updates pixels and undoes cleanly.
    canvas.set_tool(DrawTool::Brush);
    canvas.set_color(gdk::RGBA::new(0.9, 0.1, 0.1, 1.0));
    canvas.set_line_width(4.0);
    canvas.set_brush_softness(0.8);
    drag_stroke(&canvas, &[(165.0, 40.0), (225.0, 40.0)]);
    assert_eq!(layer_object_count(&canvas), 3);

    let edge_before = read_layer_px(&canvas, 195, 32);
    canvas.set_tool(DrawTool::Select);
    assert!(canvas.test_select_object_at(195.0, 40.0));
    assert_eq!(canvas.test_active_object_index(), Some(2));
    canvas.set_line_width(22.0);
    canvas.set_brush_softness(0.0);
    flush_gtk_events();
    match last_object(&canvas) {
        DrawObject::Stroke {
            tool,
            width,
            softness,
            ..
        } => {
            assert_eq!(tool, DrawTool::Brush);
            assert!(width >= 20.0, "expected updated brush width >= 20, got {width}");
            assert!((softness - 0.0).abs() < 1e-6);
        }
        other => panic!("expected Brush Stroke object, got {other:?}"),
    }
    let edge_after = read_layer_px(&canvas, 195, 32);
    assert_ne!(
        edge_after, edge_before,
        "widening selected Brush stroke must update pixels outside original narrow width"
    );

    // Undo both restyle steps (softness then width).
    canvas.undo();
    canvas.undo();
    flush_gtk_events();
    assert_eq!(
        read_layer_px(&canvas, 195, 32),
        edge_before,
        "undoing Brush restyles must restore original pixel coverage"
    );
    match last_object(&canvas) {
        DrawObject::Stroke {
            width, softness, ..
        } => {
            assert!((width - 4.0).abs() < 0.1, "expected reverted width ~4.0, got {width}");
            assert!((softness - 0.8).abs() < 1e-6);
        }
        other => panic!("expected Brush Stroke after undo, got {other:?}"),
    }

    // 4. Callout live restyle (`set_color`, `set_fill_color`, `set_line_width`).
    canvas.set_tool(DrawTool::Select);
    assert!(canvas.test_select_object_at(85.0, 50.0));
    assert_eq!(canvas.test_active_object_index(), Some(0));
    let new_stroke = gdk::RGBA::new(0.1, 0.2, 0.9, 1.0);
    let new_fill = gdk::RGBA::new(0.85, 0.95, 0.75, 1.0);
    canvas.set_color(new_stroke);
    canvas.set_fill_color(new_fill);
    canvas.set_line_width(8.0);
    flush_gtk_events();
    {
        let slot = canvas.imp().layers.borrow();
        let stack = slot.as_ref().expect("layer stack must exist");
        let obj = &stack.layers[stack.active_index].objects[0];
        match obj {
            DrawObject::Callout { state, .. } => {
                assert_eq!(state.stroke_color, new_stroke);
                assert_eq!(state.text_color, new_stroke);
                assert_eq!(state.fill_color, new_fill);
                assert!((state.stroke_width - 8.0).abs() < 1e-6);
            }
            other => panic!("expected Callout object at index 0, got {other:?}"),
        }
    }

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **Wave 2-7: Duplicate, Arrow Nudge, Object Copy/Cut/Paste (including locked refusals),
/// live `LpEditWindow` Select context-bar sensitivity, `objects-flattened` wiring, and
/// `shortcuts-dialog.ui` warning-free instantiation.**
fn run_object_duplicate_nudge_clipboard_and_edit_window_controls_check() {
    use crate::widgets::draw::DrawTool;

    let window = gtk::Window::new();
    window.set_default_size(360, 280);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    assert!(canvas.load_surface(make_surface(240, 180, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    canvas.allocate(360, 280, -1, None);
    flush_gtk_events();

    let locked_hits = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let locked_hits_c = locked_hits.clone();
    canvas.connect_local("layer-locked-blocked", false, move |_| {
        locked_hits_c.set(locked_hits_c.get() + 1);
        None
    });

    commit_rect_object(&canvas, (20.0, 20.0, 80.0, 60.0));
    canvas.set_tool(DrawTool::Select);
    assert!(canvas.test_select_object_at(50.0, 40.0));
    assert_eq!(canvas.test_active_object_index(), Some(0));

    // 1. duplicate_active_object: +16/+16 offset, count 1 -> 2, and clean undo.
    let orig_b = canvas.test_active_object_bounds().unwrap();
    assert!(canvas.duplicate_active_object());
    flush_gtk_events();
    assert_eq!(layer_object_count(&canvas), 2);
    assert_eq!(canvas.test_active_object_index(), Some(1));
    let dup_b = canvas.test_active_object_bounds().unwrap();
    assert!((dup_b.0 - (orig_b.0 + 16.0)).abs() < 0.01);
    assert!((dup_b.1 - (orig_b.1 + 16.0)).abs() < 0.01);

    canvas.undo();
    flush_gtk_events();
    assert_eq!(layer_object_count(&canvas), 1);

    // 2. nudge_active_object(10.0, -5.0): shifts bounds and undoes cleanly.
    assert!(canvas.test_select_object_at(50.0, 40.0));
    let before_nudge = canvas.test_active_object_bounds().unwrap();
    assert!(canvas.nudge_active_object(10.0, -5.0));
    flush_gtk_events();
    let after_nudge = canvas.test_active_object_bounds().unwrap();
    assert!((after_nudge.0 - (before_nudge.0 + 10.0)).abs() < 0.01);
    assert!((after_nudge.1 - (before_nudge.1 - 5.0)).abs() < 0.01);

    canvas.undo();
    flush_gtk_events();
    assert!(canvas.test_select_object_at(50.0, 40.0));
    let reverted = canvas.test_active_object_bounds().unwrap();
    assert!((reverted.0 - before_nudge.0).abs() < 0.01);
    assert!((reverted.1 - before_nudge.1).abs() < 0.01);

    // 3. copy_active_object / paste_copied_object + locked paste/cut refusals.
    assert!(canvas.copy_active_object().is_some());
    assert!(canvas.paste_copied_object());
    flush_gtk_events();
    assert_eq!(layer_object_count(&canvas), 2);
    assert_eq!(canvas.test_active_object_index(), Some(1));

    assert!(canvas.set_layer_locked(0, true));
    assert!(
        !canvas.paste_copied_object(),
        "locked layer must refuse paste_copied_object"
    );
    assert_eq!(locked_hits.get(), 1);
    assert_eq!(layer_object_count(&canvas), 2);

    // Drag a marquee selection on empty bottom-right canvas and verify locked cut_selection refuses.
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let sx = ox + 150.0 * scale;
    let sy = oy + 120.0 * scale;
    let ex = ox + 200.0 * scale;
    let ey = oy + 160.0 * scale;
    canvas.imp().handle_drag_begin(sx, sy);
    canvas.imp().handle_drag_update(ex - sx, ey - sy, false);
    canvas.imp().handle_drag_end(ex - sx, ey - sy, false);
    release_gesture(&canvas);
    flush_gtk_events();
    assert!(canvas.has_selection());
    assert!(
        canvas.cut_selection().is_none(),
        "locked layer must refuse cut_selection"
    );
    assert_eq!(
        locked_hits.get(),
        2,
        "locked cut_selection must emit layer-locked-blocked"
    );
    assert!(canvas.set_layer_locked(0, false));

    window.close();
    window.destroy();
    flush_gtk_events();

    // 4. Live LpEditWindow widget tree: Select Z-order + Duplicate buttons, `objects-flattened`,
    // and `shortcuts-dialog.ui` warning-free instantiation under `G_DEBUG=fatal-warnings`.
    let shortcuts_builder = gtk::Builder::from_string(include_str!(
        "../../../data/resources/shortcuts-dialog.ui"
    ));
    assert!(
        shortcuts_builder
            .object::<adw::ShortcutsDialog>("shortcuts_dialog")
            .is_some(),
        "shortcuts-dialog.ui must instantiate AdwShortcutsDialog cleanly"
    );

    let css = include_str!("../../../data/resources/edit.css");
    let provider = gtk::CssProvider::new();
    provider.load_from_string(css);
    let registered_display = gdk::Display::default();
    if let Some(ref display) = registered_display {
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }

    crate::widgets::LpWindow::ensure_type();
    let edit_win = crate::widgets::LpEditWindow::new(crate::widgets::LpImage::new_still());
    let gtk_win = gtk::Window::new();
    gtk_win.set_default_size(1100, 720);
    gtk_win.set_child(Some(&edit_win));
    gtk_win.present();
    flush_gtk_events();

    fn find_descendants(
        root: &gtk::Widget,
        found_canvas: &mut Option<LpDrawCanvas>,
        select_toggle: &mut Option<gtk::ToggleButton>,
        z_order_btns: &mut Vec<gtk::Button>,
    ) {
        if let Some(c) = root.downcast_ref::<LpDrawCanvas>() {
            *found_canvas = Some(c.clone());
        }
        if let Some(tb) = root.downcast_ref::<gtk::ToggleButton>()
            && tb.icon_name().as_deref() == Some("edit-select-all-symbolic")
        {
            *select_toggle = Some(tb.clone());
        }
        if let Some(btn) = root.downcast_ref::<gtk::Button>()
            && let Some(tip) = btn.tooltip_text()
        {
            let tip_s = tip.as_str();
            if tip_s.contains("Bring to Front")
                || tip_s.contains("Raise Object")
                || tip_s.contains("Lower Object")
                || tip_s.contains("Send to Back")
                || tip_s.contains("Duplicate Object")
            {
                z_order_btns.push(btn.clone());
            }
        }
        let mut child = root.first_child();
        while let Some(c) = child {
            let next = c.next_sibling();
            find_descendants(&c, found_canvas, select_toggle, z_order_btns);
            child = next;
        }
    }

    let mut live_canvas: Option<LpDrawCanvas> = None;
    let mut select_toggle: Option<gtk::ToggleButton> = None;
    let mut z_order_btns: Vec<gtk::Button> = Vec::new();
    find_descendants(
        edit_win.upcast_ref::<gtk::Widget>(),
        &mut live_canvas,
        &mut select_toggle,
        &mut z_order_btns,
    );

    let live_canvas = live_canvas.expect("LpEditWindow must contain LpDrawCanvas");
    let select_toggle = select_toggle.expect("LpEditWindow must contain Select ToggleButton");
    assert_eq!(
        z_order_btns.len(),
        5,
        "LpEditWindow Select context bar must contain the 4 Z-order buttons + Duplicate button"
    );

    assert!(live_canvas.load_surface(make_surface(160, 120, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    select_toggle.set_active(true);
    flush_gtk_events();
    assert!(!live_canvas.has_active_object());
    for btn in &z_order_btns {
        assert!(
            !btn.is_sensitive(),
            "Select context-bar Z-order/Duplicate buttons must start insensitive with no selection"
        );
    }

    commit_rect_object(&live_canvas, (15.0, 15.0, 75.0, 55.0));
    commit_rect_object(&live_canvas, (85.0, 20.0, 140.0, 80.0));
    select_toggle.set_active(true);
    flush_gtk_events();
    assert!(live_canvas.test_select_object_at(45.0, 35.0));
    flush_gtk_events();
    for btn in &z_order_btns {
        assert!(
            btn.is_sensitive(),
            "Select context-bar Z-order/Duplicate buttons must become sensitive when an object is selected"
        );
    }

    let flattened_counts: std::rc::Rc<RefCell<Vec<u32>>> =
        std::rc::Rc::new(RefCell::new(Vec::new()));
    let flattened_counts_c = flattened_counts.clone();
    live_canvas.connect_local("objects-flattened", false, move |values| {
        if let Some(count) = values.get(1).and_then(|v| v.get::<u32>().ok()) {
            flattened_counts_c.borrow_mut().push(count);
        }
        None
    });
    assert!(live_canvas.flip_horizontal());
    flush_gtk_events();
    assert_eq!(flattened_counts.borrow().as_slice(), &[2]);

    gtk_win.close();
    gtk_win.destroy();
    flush_gtk_events();
    if let Some(ref display) = registered_display {
        gtk::style_context_remove_provider_for_display(display, &provider);
    }
}

/// **Hand Pan regression suite:**
/// - Space+Drag survives mid-drag Space release / X11 autorepeat at Fit zoom and zoomed-in
///   without triggering the underlying Brush/Rectangle tool or moving layer offsets.
/// - Hand pan at Fit and zoomed-in preserves layer offsets and pushes no undo entries,
///   while Move tool moves the active layer without panning.
/// - `zoom_actual_pixels_factor(2.0)` produces strictly 2x the zoom/scale of
///   `zoom_actual_pixels()` on an unclamped hi-res surface, and `zoom_reset()` returns
///   `zoom == 1.0` and `pan == (0.0, 0.0)`.
fn run_hand_pan_regression_tests() {
    let window = gtk::Window::new();
    window.set_default_size(640, 480);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));

    assert!(canvas.load_surface(make_surface(120, 80, |_, _| [60, 100, 140, 255])));
    window.present();
    flush_gtk_events();
    canvas.allocate(640, 480, -1, None);
    flush_gtk_events();

    // 1. Space+Drag survives mid-drag Space release at Fit zoom (Brush).
    canvas.set_tool(DrawTool::Brush);
    assert_eq!(canvas.zoom_level(), 1.0);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    canvas.set_space_pan(true);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    assert!(canvas.imp().is_panning.get());
    canvas.set_space_pan(false);
    assert!(
        canvas.imp().is_panning.get(),
        "mid-drag Space release at Fit zoom must not abort active pan"
    );
    canvas.imp().handle_drag_update(80.0, 50.0, false);
    canvas.imp().handle_drag_end(80.0, 50.0, false);
    assert_eq!(canvas.imp().pan.get(), (80.0, 50.0));
    assert!(!canvas.imp().is_panning.get());
    assert_eq!(
        layer_object_count(&canvas),
        0,
        "Space+Drag with Brush must not commit a stroke object"
    );
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 120, 80)));
    assert_eq!(undo_depth(&canvas), 0);
    release_gesture(&canvas);

    canvas.zoom_reset();
    assert_eq!(canvas.zoom_level(), 1.0);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));

    // 2. Space+Drag survives X11 Space autorepeat bounce when zoomed in (Rectangle).
    canvas.set_zoom(2.5);
    canvas.set_tool(DrawTool::Rectangle);
    canvas.set_space_pan(true);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    assert!(canvas.imp().is_panning.get());
    canvas.set_space_pan(false);
    canvas.set_space_pan(true);
    canvas.set_space_pan(false);
    assert!(
        canvas.imp().is_panning.get(),
        "X11 Space autorepeat bounce mid-drag must not abort active pan"
    );
    canvas.imp().handle_drag_update(80.0, 50.0, false);
    canvas.imp().handle_drag_end(80.0, 50.0, false);
    assert_eq!(canvas.imp().pan.get(), (80.0, 50.0));
    assert!(!canvas.imp().is_panning.get());
    assert_eq!(
        layer_object_count(&canvas),
        0,
        "Space+Drag with Rectangle must not commit a shape object"
    );
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 120, 80)));
    assert_eq!(undo_depth(&canvas), 0);
    release_gesture(&canvas);

    canvas.zoom_reset();
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));

    // 3. Hand pan at Fit and zoomed-in preserves layer offsets and pushes no undo entries,
    //    while Move tool still moves the active layer without panning.
    let patch = make_surface(40, 30, |_, _| [240, 60, 40, 255]);
    assert!(canvas.paste_surface_as_layer(patch, Some("Float".into()), 10, 10));
    let bounds_before = canvas.active_layer_bounds();
    assert_eq!(bounds_before, Some((10, 10, 40, 30)));
    let undo_before = undo_depth(&canvas);

    canvas.set_tool(DrawTool::Hand);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(90.0, 60.0, false);
    canvas.imp().handle_drag_end(90.0, 60.0, false);
    assert_eq!(canvas.imp().pan.get(), (90.0, 60.0));
    assert_eq!(canvas.active_layer_bounds(), bounds_before);
    assert_eq!(undo_depth(&canvas), undo_before);
    release_gesture(&canvas);

    canvas.set_zoom(2.5);
    let pan_before_zoomed_drag = canvas.imp().pan.get();
    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(-70.0, -40.0, false);
    canvas.imp().handle_drag_end(-70.0, -40.0, false);
    assert_ne!(canvas.imp().pan.get(), pan_before_zoomed_drag);
    assert_eq!(canvas.active_layer_bounds(), bounds_before);
    assert_eq!(undo_depth(&canvas), undo_before);
    release_gesture(&canvas);

    canvas.zoom_reset();
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    canvas.set_tool(DrawTool::Move);
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let sx = ox + 30.0 * scale;
    let sy = oy + 25.0 * scale;
    canvas.imp().handle_drag_begin(sx, sy);
    canvas
        .imp()
        .handle_drag_update(20.0 * scale, 15.0 * scale, false);
    canvas
        .imp()
        .handle_drag_end(20.0 * scale, 15.0 * scale, false);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    assert_eq!(canvas.active_layer_bounds(), Some((30, 25, 40, 30)));
    assert_eq!(undo_depth(&canvas), undo_before + 1);
    release_gesture(&canvas);

    // 4. 100% vs 200% actual-pixels preset ratio on a hi-res surface (neither clamped).
    assert!(canvas.load_surface(make_surface(1920, 1280, |_, _| [80, 120, 160, 255])));
    flush_gtk_events();
    canvas.allocate(640, 480, -1, None);
    flush_gtk_events();

    canvas.zoom_actual_pixels();
    let z100 = canvas.zoom_level();
    let s100 = canvas.imp().fit().expect("canvas must be fitted").0;
    assert!((s100 - 1.0).abs() < 1e-6, "100% preset scale must be 1.0, got {s100}");

    canvas.zoom_actual_pixels_factor(2.0);
    let z200 = canvas.zoom_level();
    let s200 = canvas.imp().fit().expect("canvas must be fitted").0;
    assert!((s200 - 2.0).abs() < 1e-6, "200% preset scale must be 2.0, got {s200}");
    assert!(
        (z200 / z100 - 2.0).abs() < 1e-6,
        "200% preset zoom must be strictly 2x 100% zoom (z100={z100}, z200={z200})"
    );

    canvas.set_tool(DrawTool::Hand);
    canvas.imp().handle_drag_begin(200.0, 200.0);
    canvas.imp().handle_drag_update(100.0, 50.0, false);
    canvas.imp().handle_drag_end(100.0, 50.0, false);
    assert_ne!(canvas.imp().pan.get(), (0.0, 0.0));
    release_gesture(&canvas);

    canvas.zoom_reset();
    assert!((canvas.zoom_level() - 1.0).abs() < 1e-9);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// Helper: drag between canvas image coordinates, finish gesture, and clear `suppress_click`.
fn drag_canvas_img(
    canvas: &LpDrawCanvas,
    from: (f64, f64),
    to: (f64, f64),
    shift: bool,
) {
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let (sx, sy) = (ox + from.0 * scale, oy + from.1 * scale);
    let (ex, ey) = (ox + to.0 * scale, oy + to.1 * scale);
    canvas.imp().handle_drag_begin(sx, sy);
    canvas.imp().handle_drag_update(ex - sx, ey - sy, shift);
    canvas.imp().handle_drag_end(ex - sx, ey - sy, shift);
    release_gesture(canvas);
    flush_gtk_events();
}

/// Helper: single click (`< 2px` drag) at a canvas image coordinate.
fn click_canvas_img(canvas: &LpDrawCanvas, pt: (f64, f64)) {
    drag_canvas_img(canvas, pt, pt, false);
}

fn assert_pt_near(actual: (f64, f64), expected: (f64, f64), tol: f64, label: &str) {
    assert!(
        (actual.0 - expected.0).abs() <= tol && (actual.1 - expected.1).abs() <= tol,
        "{label}: expected {expected:?} (±{tol}), got {actual:?}"
    );
}

fn emit_canvas_key_press(
    canvas: &LpDrawCanvas,
    key: gdk::Key,
    state: gdk::ModifierType,
) -> bool {
    use gtk::glib::translate::IntoGlib;
    let controllers = canvas.observe_controllers();
    for i in 0..controllers.n_items() {
        if let Some(key_ctrl) = controllers
            .item(i)
            .and_downcast::<gtk::EventControllerKey>()
        {
            return key_ctrl.emit_by_name::<bool>(
                "key-pressed",
                &[&key.into_glib(), &0u32, &state],
            );
        }
    }
    panic!("LpDrawCanvas must have a gtk::EventControllerKey");
}

fn emit_canvas_double_click_img(canvas: &LpDrawCanvas, pt: (f64, f64)) {
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    let (wx, wy) = (ox + pt.0 * scale, oy + pt.1 * scale);
    let controllers = canvas.observe_controllers();
    for i in 0..controllers.n_items() {
        if let Some(click) = controllers.item(i).and_downcast::<gtk::GestureClick>() {
            click.emit_by_name::<()>("released", &[&2i32, &wx, &wy]);
            flush_gtk_events();
            return;
        }
    }
    panic!("LpDrawCanvas must have a gtk::GestureClick");
}

/// **Comprehensive Arrow & Object select/move regression suite (cases a–h, j).**
fn run_arrow_object_select_move_regression_tests() {
    use crate::widgets::draw::text::CalloutState;

    let window = gtk::Window::new();
    window.set_default_size(520, 400);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    let reset_canvas = |canvas: &LpDrawCanvas, w: i32, h: i32| {
        assert!(canvas.load_surface(make_surface(w, h, |_, _| [255, 255, 255, 255])));
        flush_gtk_events();
        canvas.allocate(520, 400, -1, None);
        flush_gtk_events();
        canvas.set_auto_select_layer(false);
        canvas.set_show_transform_controls(false);
        canvas.zoom_reset();
    };

    // (a) Draw Arrow -> auto-selected -> immediately drag body without switching tools -> undo/redo.
    reset_canvas(&canvas, 260, 200);
    canvas.set_tool(DrawTool::Arrow);
    canvas.set_line_width(4.0);
    drag_canvas_img(&canvas, (30.0, 40.0), (150.0, 100.0), false);
    assert!(canvas.has_active_object());
    assert_eq!(canvas.test_active_object_index(), Some(0));
    let (s0, e0) = canvas
        .imp()
        .active_object_endpoints()
        .expect("drawn arrow must expose endpoints");
    assert_pt_near(s0, (30.0, 40.0), 0.5, "arrow initial start");
    assert_pt_near(e0, (150.0, 100.0), 0.5, "arrow initial end");

    drag_canvas_img(&canvas, (90.0, 70.0), (115.0, 85.0), false);
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 260, 200)));
    let (s1, e1) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(s1, (55.0, 55.0), 0.5, "arrow moved start");
    assert_pt_near(e1, (175.0, 115.0), 0.5, "arrow moved end");

    canvas.undo();
    flush_gtk_events();
    assert_eq!(layer_object_count(&canvas), 1);
    let (su, eu) = match last_object(&canvas) {
        crate::widgets::draw::objects::DrawObject::Shape { start, end, .. } => (start, end),
        other => panic!("expected Arrow shape after undo, got {other:?}"),
    };
    assert_pt_near(su, (30.0, 40.0), 0.5, "arrow undo start");
    assert_pt_near(eu, (150.0, 100.0), 0.5, "arrow undo end");

    canvas.redo();
    flush_gtk_events();
    let (sr, er) = match last_object(&canvas) {
        crate::widgets::draw::objects::DrawObject::Shape { start, end, .. } => (start, end),
        other => panic!("expected Arrow shape after redo, got {other:?}"),
    };
    assert_pt_near(sr, (55.0, 55.0), 0.5, "arrow redo start");
    assert_pt_near(er, (175.0, 115.0), 0.5, "arrow redo end");

    // (b) Drag Arrow Tip (End) past Tail (Start) (inverting direction) + undo/redo,
    //     Shift 15-degree angle snap on Start handle, and cancel_primary_drag rollback.
    assert!(canvas.test_select_object_at(115.0, 85.0));
    drag_canvas_img(&canvas, (175.0, 115.0), (15.0, 35.0), false);
    let (si, ei) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(si, (55.0, 55.0), 0.5, "inverted arrow start stays pinned");
    assert_pt_near(ei, (15.0, 35.0), 0.5, "inverted arrow end");
    assert!(ei.0 < si.0 && ei.1 < si.1, "arrow direction must invert past start");

    canvas.undo();
    flush_gtk_events();
    assert!(canvas.test_select_object_at(115.0, 85.0));
    let (su2, eu2) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(su2, (55.0, 55.0), 0.5, "endpoint undo start");
    assert_pt_near(eu2, (175.0, 115.0), 0.5, "endpoint undo end");

    canvas.redo();
    flush_gtk_events();
    assert!(canvas.test_select_object_at(35.0, 45.0));
    let (sr2, er2) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(sr2, (55.0, 55.0), 0.5, "endpoint redo start");
    assert_pt_near(er2, (15.0, 35.0), 0.5, "endpoint redo end");

    // Shift 15-degree angle snap when dragging Start handle relative to End=(15, 35).
    let anchor = (15.0, 35.0);
    let snap_len = 100.0;
    let raw_deg = 42.0_f64;
    let target = (
        anchor.0 + snap_len * raw_deg.to_radians().cos(),
        anchor.1 + snap_len * raw_deg.to_radians().sin(),
    );
    drag_canvas_img(&canvas, sr2, target, true);
    let (ss, es) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(es, anchor, 0.5, "shift-snap anchor end stays pinned");
    let snapped_angle = (ss.1 - es.1).atan2(ss.0 - es.0).to_degrees();
    let snapped_len = (ss.0 - es.0).hypot(ss.1 - es.1);
    assert!(
        (snapped_angle - 45.0).abs() < 1e-2,
        "Shift endpoint drag must snap 42° to 45°, got {snapped_angle}"
    );
    assert!(
        (snapped_len - snap_len).abs() < 0.5,
        "Shift endpoint drag must preserve length {snap_len}, got {snapped_len}"
    );

    // cancel_primary_drag rollback leaves endpoints intact with zero phantom undo.
    let undo_before_cancel = undo_depth(&canvas);
    let redo_before_cancel = canvas.can_redo();
    let (scale, ox, oy) = canvas.imp().fit().unwrap();
    let (ex_w, ey_w) = (ox + es.0 * scale, oy + es.1 * scale);
    canvas.imp().handle_drag_begin(ex_w, ey_w);
    canvas.imp().handle_drag_update(50.0 * scale, 25.0 * scale, false);
    assert_ne!(canvas.imp().active_object_endpoints().unwrap().1, es);
    canvas.imp().cancel_primary_drag();
    flush_gtk_events();
    let (sc, ec) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(sc, ss, 0.5, "cancel endpoint rollback start");
    assert_pt_near(ec, es, 0.5, "cancel endpoint rollback end");
    assert_eq!(undo_depth(&canvas), undo_before_cancel);
    assert_eq!(canvas.can_redo(), redo_before_cancel);

    // (c) On Arrow tool: click empty deselects, drag empty draws Arrow 2 (auto-selected),
    //     single-click (<2px) on Arrow 1 selects Arrow 1.
    reset_canvas(&canvas, 260, 200);
    canvas.set_tool(DrawTool::Arrow);
    drag_canvas_img(&canvas, (20.0, 30.0), (120.0, 30.0), false);
    assert_eq!(canvas.test_active_object_index(), Some(0));

    click_canvas_img(&canvas, (220.0, 170.0));
    assert!(!canvas.has_active_object(), "clicking empty canvas on Arrow tool must deselect");

    drag_canvas_img(&canvas, (20.0, 140.0), (120.0, 140.0), false);
    assert_eq!(layer_object_count(&canvas), 2);
    assert_eq!(canvas.test_active_object_index(), Some(1));

    // Tiny <2px widget drag on Arrow 1 while still on Arrow tool selects Arrow 1.
    let (scale, ox, oy) = canvas.imp().fit().unwrap();
    canvas.imp().handle_drag_begin(ox + 70.0 * scale, oy + 30.0 * scale);
    canvas.imp().handle_drag_update(0.5, 0.5, false);
    canvas.imp().handle_drag_end(0.5, 0.5, false);
    release_gesture(&canvas);
    flush_gtk_events();
    assert_eq!(
        canvas.test_active_object_index(),
        Some(0),
        "single-click (<2px drag) on Arrow 1 while on Arrow tool must select Arrow 1"
    );

    // (d) Move (V) preserves selection from Arrow; dragging unselected Arrow/Line/Ellipse/Brush
    //     moves ONLY that object (not background layer); empty click deselects & floating layer
    //     still moves; auto_select_layer picks & moves object on another layer.
    canvas.set_tool(DrawTool::Move);
    assert_eq!(
        canvas.test_active_object_index(),
        Some(0),
        "switching from Arrow to Move must preserve selection"
    );

    reset_canvas(&canvas, 260, 200);
    canvas.set_line_width(4.0);
    // Commit Arrow (0), Line (1), Ellipse (2), and Brush stroke (3).
    canvas.set_tool(DrawTool::Arrow);
    drag_canvas_img(&canvas, (20.0, 25.0), (100.0, 25.0), false);
    canvas.set_tool(DrawTool::Line);
    drag_canvas_img(&canvas, (20.0, 75.0), (100.0, 75.0), false);
    canvas.set_tool(DrawTool::Ellipse);
    drag_canvas_img(&canvas, (140.0, 20.0), (220.0, 70.0), false);
    canvas.set_tool(DrawTool::Brush);
    canvas.set_line_width(8.0);
    drag_stroke(&canvas, &[(140.0, 130.0), (220.0, 130.0)]);
    assert_eq!(layer_object_count(&canvas), 4);

    canvas.clear_active_object();
    canvas.set_tool(DrawTool::Move);

    // Unselected Arrow drag.
    drag_canvas_img(&canvas, (60.0, 25.0), (70.0, 35.0), false);
    assert_eq!(canvas.test_active_object_index(), Some(0));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 260, 200)));
    assert_pt_near(
        canvas.imp().active_object_endpoints().unwrap().0,
        (30.0, 35.0),
        0.5,
        "Move drag unselected Arrow start",
    );

    // Unselected Line drag.
    canvas.clear_active_object();
    drag_canvas_img(&canvas, (60.0, 75.0), (72.0, 90.0), false);
    assert_eq!(canvas.test_active_object_index(), Some(1));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 260, 200)));
    assert_pt_near(
        canvas.imp().active_object_endpoints().unwrap().0,
        (32.0, 90.0),
        0.5,
        "Move drag unselected Line start",
    );

    // Unselected Ellipse drag.
    canvas.clear_active_object();
    let ellipse_before = object_bounds(&canvas, 2);
    drag_canvas_img(&canvas, (180.0, 45.0), (165.0, 60.0), false);
    assert_eq!(canvas.test_active_object_index(), Some(2));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 260, 200)));
    let ellipse_after = object_bounds(&canvas, 2);
    assert_pt_near(
        (ellipse_after.0 - ellipse_before.0, ellipse_after.1 - ellipse_before.1),
        (-15.0, 15.0),
        0.5,
        "Move drag unselected Ellipse delta",
    );

    // Unselected Brush stroke drag.
    canvas.clear_active_object();
    let brush_before = object_bounds(&canvas, 3);
    drag_canvas_img(&canvas, (180.0, 130.0), (170.0, 118.0), false);
    assert_eq!(canvas.test_active_object_index(), Some(3));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 260, 200)));
    let brush_after = object_bounds(&canvas, 3);
    assert_pt_near(
        (brush_after.0 - brush_before.0, brush_after.1 - brush_before.1),
        (-10.0, -12.0),
        0.5,
        "Move drag unselected Brush delta",
    );

    // Empty click deselects, and a floating layer can still be moved without panning.
    click_canvas_img(&canvas, (20.0, 180.0));
    assert!(!canvas.has_active_object());
    let float_surf = make_surface(40, 30, |_, _| [240, 60, 40, 255]);
    assert!(canvas.paste_surface_as_layer(float_surf, Some("Float".into()), 10, 150));
    drag_canvas_img(&canvas, (30.0, 165.0), (50.0, 145.0), false);
    assert_eq!(canvas.active_layer_bounds(), Some((30, 130, 40, 30)));
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));

    // Cross-layer object picking when auto_select_layer == true.
    reset_canvas(&canvas, 260, 200);
    canvas.set_tool(DrawTool::Arrow);
    drag_canvas_img(&canvas, (20.0, 30.0), (110.0, 70.0), false);
    assert_eq!(canvas.active_layer_index(), Some(0));
    assert!(canvas.add_empty_layer(Some("Top".into())));
    assert_eq!(canvas.active_layer_index(), Some(1));
    canvas.clear_active_object();
    canvas.set_tool(DrawTool::Move);
    canvas.set_auto_select_layer(true);
    drag_canvas_img(&canvas, (65.0, 50.0), (80.0, 70.0), false);
    assert_eq!(
        canvas.active_layer_index(),
        Some(0),
        "auto_select_layer Move drag must switch to the object's layer"
    );
    assert_eq!(canvas.test_active_object_index(), Some(0));
    assert_eq!(canvas.active_layer_bounds(), Some((0, 0, 260, 200)));
    let (cs, ce) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(cs, (35.0, 50.0), 0.5, "cross-layer moved arrow start");
    assert_pt_near(ce, (125.0, 90.0), 0.5, "cross-layer moved arrow end");

    // (e) Offset layer: endpoints, hit-test, body drag, and endpoint drag in canvas coords.
    reset_canvas(&canvas, 260, 200);
    let offset_surf = make_surface(160, 120, |_, _| [235, 240, 245, 255]);
    assert!(canvas.paste_surface_as_layer(offset_surf, Some("Offset".into()), 40, 25));
    assert_eq!(canvas.active_layer_bounds(), Some((40, 25, 160, 120)));
    canvas.set_tool(DrawTool::Arrow);
    drag_canvas_img(&canvas, (70.0, 60.0), (160.0, 110.0), false);
    assert!(canvas.has_active_object());
    let (os0, oe0) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(os0, (70.0, 60.0), 0.5, "offset layer arrow start");
    assert_pt_near(oe0, (160.0, 110.0), 0.5, "offset layer arrow end");

    drag_canvas_img(&canvas, (115.0, 85.0), (130.0, 75.0), false);
    assert_eq!(canvas.active_layer_bounds(), Some((40, 25, 160, 120)));
    let (os1, oe1) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(os1, (85.0, 50.0), 0.5, "offset layer body-dragged start");
    assert_pt_near(oe1, (175.0, 100.0), 0.5, "offset layer body-dragged end");

    drag_canvas_img(&canvas, (175.0, 100.0), (185.0, 130.0), false);
    assert_eq!(canvas.active_layer_bounds(), Some((40, 25, 160, 120)));
    let (os2, oe2) = canvas.imp().active_object_endpoints().unwrap();
    assert_pt_near(os2, (85.0, 50.0), 0.5, "offset layer endpoint-drag pinned start");
    assert_pt_near(oe2, (185.0, 130.0), 0.5, "offset layer endpoint-dragged end");

    click_canvas_img(&canvas, (55.0, 130.0));
    assert!(!canvas.has_active_object());
    click_canvas_img(&canvas, (135.0, 90.0));
    assert_eq!(canvas.test_active_object_index(), Some(0));

    // (f) Diagonal Arrow hit-test: empty AABB corners miss; shaft and arrowhead hit.
    reset_canvas(&canvas, 260, 200);
    canvas.set_tool(DrawTool::Arrow);
    canvas.set_line_width(4.0);
    drag_canvas_img(&canvas, (30.0, 30.0), (150.0, 150.0), false);
    canvas.set_tool(DrawTool::Select);
    canvas.clear_active_object();
    assert!(
        !canvas.test_select_object_at(30.0, 150.0),
        "empty bottom-left corner of diagonal Arrow AABB must miss"
    );
    assert!(
        !canvas.test_select_object_at(150.0, 30.0),
        "empty top-right corner of diagonal Arrow AABB must miss"
    );
    assert!(
        canvas.test_select_object_at(90.0, 90.0),
        "diagonal Arrow shaft must hit"
    );
    canvas.clear_active_object();
    assert!(
        canvas.test_select_object_at(142.0, 139.0),
        "diagonal Arrow head wing must hit"
    );

    // (g) Arrow-key nudging under Move (V) and Arrow with object selected nudges object;
    //     under Move (V) with no object selected nudges the active layer.
    reset_canvas(&canvas, 260, 200);
    let movable = make_surface(120, 90, |_, _| [220, 230, 240, 255]);
    assert!(canvas.paste_surface_as_layer(movable, Some("Movable".into()), 20, 20));
    canvas.set_tool(DrawTool::Arrow);
    drag_canvas_img(&canvas, (40.0, 50.0), (100.0, 80.0), false);
    assert!(canvas.has_active_object());

    assert!(emit_canvas_key_press(&canvas, gdk::Key::Right, gdk::ModifierType::NO_MODIFIER_MASK));
    assert_eq!(canvas.active_layer_bounds(), Some((20, 20, 120, 90)));
    assert_pt_near(
        canvas.imp().active_object_endpoints().unwrap().0,
        (41.0, 50.0),
        0.5,
        "Arrow-tool Right key nudges selected object",
    );

    canvas.set_tool(DrawTool::Move);
    assert!(emit_canvas_key_press(&canvas, gdk::Key::Down, gdk::ModifierType::SHIFT_MASK));
    assert_eq!(canvas.active_layer_bounds(), Some((20, 20, 120, 90)));
    assert_pt_near(
        canvas.imp().active_object_endpoints().unwrap().0,
        (41.0, 60.0),
        0.5,
        "Move-tool Shift+Down nudges selected object by 10px",
    );

    canvas.clear_active_object();
    assert!(emit_canvas_key_press(&canvas, gdk::Key::Right, gdk::ModifierType::SHIFT_MASK));
    assert_eq!(
        canvas.active_layer_bounds(),
        Some((30, 20, 120, 90)),
        "Move-tool Shift+Right with no selected object must nudge the layer"
    );
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));

    // (h) Double-click Text and Callout under Move (V) enters live re-edit mode.
    reset_canvas(&canvas, 260, 200);
    canvas.set_tool(DrawTool::Text);
    canvas.begin_text_at(30.0, 30.0);
    canvas.set_active_text_style("Sans", 20.0, false, false, false);
    canvas.set_active_text_content("Move Edit Text");
    assert!(canvas.commit_active_text());
    let text_b = object_bounds(&canvas, 0);

    let mut callout = CalloutState::new(
        (40.0, 100.0, 180.0, 155.0),
        (70.0, 180.0),
        gdk::RGBA::new(1.0, 1.0, 0.9, 1.0),
        gdk::RGBA::new(0.1, 0.1, 0.1, 1.0),
        2.0,
    );
    callout.caption = "Move Callout".to_string();
    canvas.set_active_callout(Some(callout));
    assert!(canvas.commit_active_callout());

    canvas.set_tool(DrawTool::Move);
    canvas.clear_active_object();
    emit_canvas_double_click_img(
        &canvas,
        ((text_b.0 + text_b.2) * 0.5, (text_b.1 + text_b.3) * 0.5),
    );
    assert!(
        canvas.is_text_editing(),
        "double-clicking Text under Move (V) must enter live text re-edit mode"
    );
    assert_eq!(canvas.test_hidden_object_index(), Some(0));
    canvas.cancel_active_text();
    assert!(!canvas.is_text_editing());

    emit_canvas_double_click_img(&canvas, (110.0, 127.0));
    assert!(
        canvas.has_active_callout(),
        "double-clicking Callout under Move (V) must enter live callout re-edit mode"
    );
    assert_eq!(canvas.test_hidden_object_index(), Some(1));
    canvas.cancel_active_callout();
    assert!(!canvas.has_active_callout());

    // (j) Move layer-resize emits objects-flattened with flattened count on commit.
    reset_canvas(&canvas, 200, 160);
    let flattened: std::rc::Rc<RefCell<Vec<u32>>> = std::rc::Rc::new(RefCell::new(Vec::new()));
    let flattened_c = flattened.clone();
    canvas.connect_local("objects-flattened", false, move |values| {
        if let Some(count) = values.get(1).and_then(|v| v.get::<u32>().ok()) {
            flattened_c.borrow_mut().push(count);
        }
        None
    });
    let layer_surf = make_surface(80, 60, |_, _| [180, 200, 220, 255]);
    assert!(canvas.paste_surface_as_layer(layer_surf, Some("ResizeMe".into()), 20, 20));
    // `commit_rect_object` checks layer-local `raw_bounds` assuming offset (0, 0);
    // draw directly in canvas coordinates on this (20, 20)-offset layer.
    canvas.set_tool(DrawTool::Rectangle);
    drag_canvas_img(&canvas, (30.0, 30.0), (70.0, 60.0), false);
    assert_eq!(layer_object_count(&canvas), 1);

    canvas.clear_active_object();
    canvas.set_show_transform_controls(true);
    canvas.set_tool(DrawTool::Move);
    flattened.borrow_mut().clear();
    drag_canvas_img(&canvas, (100.0, 80.0), (120.0, 95.0), false);
    assert_eq!(
        flattened.borrow().as_slice(),
        &[1],
        "resizing a movable layer containing a DrawObject must emit objects-flattened(1)"
    );
    assert_eq!(layer_object_count(&canvas), 0);

    window.close();
    window.destroy();
    flush_gtk_events();
}

/// **Live `LpEditWindow` Arrow/Object integration tests (case i).**
fn run_arrow_object_edit_window_tests() {
    let css = include_str!("../../../data/resources/edit.css");
    let provider = gtk::CssProvider::new();
    provider.load_from_string(css);
    let registered_display = gdk::Display::default();
    if let Some(ref display) = registered_display {
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }

    crate::widgets::LpWindow::ensure_type();
    let edit_win = crate::widgets::LpEditWindow::new(crate::widgets::LpImage::new_still());
    let gtk_win = gtk::Window::new();
    gtk_win.set_default_size(1100, 720);
    gtk_win.set_child(Some(&edit_win));
    gtk_win.present();
    flush_gtk_events();

    struct Controls {
        canvas: Option<LpDrawCanvas>,
        tool_arrow: Option<gtk::ToggleButton>,
        tool_move: Option<gtk::ToggleButton>,
        delete_btn: Option<gtk::Button>,
        draw_width: Option<gtk::SpinButton>,
        pos_label: Option<gtk::Label>,
    }
    fn collect(root: &gtk::Widget, out: &mut Controls) {
        if let Some(c) = root.downcast_ref::<LpDrawCanvas>() {
            out.canvas = Some(c.clone());
        }
        if let Some(tb) = root.downcast_ref::<gtk::ToggleButton>() {
            if tb.icon_name().as_deref() == Some("loupe-tool-arrow-symbolic") {
                out.tool_arrow = Some(tb.clone());
            } else if tb.icon_name().as_deref() == Some("loupe-tool-move-symbolic")
                && tb
                    .tooltip_text()
                    .as_deref()
                    .is_some_and(|t| t.contains("Move / Select"))
            {
                out.tool_move = Some(tb.clone());
            }
        }
        if let Some(btn) = root.downcast_ref::<gtk::Button>()
            && btn
                .tooltip_text()
                .as_deref()
                .is_some_and(|t| t.contains("Delete Object"))
        {
            out.delete_btn = Some(btn.clone());
        }
        if let Some(spin) = root.downcast_ref::<gtk::SpinButton>()
            && spin.tooltip_text().as_deref() == Some("Line Width")
        {
            out.draw_width = Some(spin.clone());
        }
        if let Some(lbl) = root.downcast_ref::<gtk::Label>() {
            let text = lbl.label();
            if text.as_str().starts_with("X: 0")
                || (text.as_str().starts_with("X ") && text.as_str().contains('×'))
                || text.as_str().starts_with("Obj ")
            {
                out.pos_label = Some(lbl.clone());
            }
        }
        let mut child = root.first_child();
        while let Some(c) = child {
            let next = c.next_sibling();
            collect(&c, out);
            child = next;
        }
    }

    let mut found = Controls {
        canvas: None,
        tool_arrow: None,
        tool_move: None,
        delete_btn: None,
        draw_width: None,
        pos_label: None,
    };
    collect(edit_win.upcast_ref::<gtk::Widget>(), &mut found);

    let live_canvas = found.canvas.expect("LpEditWindow must contain LpDrawCanvas");
    let tool_arrow = found.tool_arrow.expect("LpEditWindow must contain Arrow toggle");
    let tool_move = found.tool_move.expect("LpEditWindow must contain Move toggle");
    let delete_btn = found.delete_btn.expect("LpEditWindow must contain object_delete_btn");
    let draw_width = found.draw_width.expect("LpEditWindow must contain draw_width spin");
    let object_actions_box = delete_btn
        .parent()
        .and_downcast::<gtk::Box>()
        .expect("object_delete_btn must live inside object_actions_box");
    let options_stroke_box = draw_width
        .parent()
        .and_downcast::<gtk::Box>()
        .expect("draw_width must live inside options_stroke_box");

    assert!(live_canvas.load_surface(make_surface(200, 160, |_, _| [255, 255, 255, 255])));
    flush_gtk_events();
    let mut after_load = Controls {
        canvas: None,
        tool_arrow: None,
        tool_move: None,
        delete_btn: None,
        draw_width: None,
        pos_label: None,
    };
    collect(edit_win.upcast_ref::<gtk::Widget>(), &mut after_load);
    let pos_label = after_load
        .pos_label
        .or(found.pos_label)
        .expect("LpEditWindow must contain move_layer_pos_label");

    // Draw an Arrow on Arrow tool -> auto-selected; stroke + object action bars stay visible/sensitive.
    tool_arrow.set_active(true);
    flush_gtk_events();
    drag_canvas_img(&live_canvas, (30.0, 30.0), (150.0, 100.0), false);
    assert!(live_canvas.has_active_object());
    assert!(options_stroke_box.is_visible());
    assert!(draw_width.is_sensitive());
    assert!(object_actions_box.is_visible());
    assert!(delete_btn.is_sensitive());

    // Switch to Move (V) -> Arrow stays selected, bars stay visible/sensitive, label shows "Obj ...".
    tool_move.set_active(true);
    flush_gtk_events();
    assert!(live_canvas.has_active_object());
    assert!(options_stroke_box.is_visible());
    assert!(draw_width.is_sensitive());
    assert!(object_actions_box.is_visible());
    assert!(delete_btn.is_sensitive());
    assert!(
        pos_label.label().starts_with("Obj "),
        "move_layer_pos_label must start with \"Obj \" when object selected under Move, got {:?}",
        pos_label.label()
    );

    // Escape shortcut clears active_object without closing/cancelling LpEditWindow.
    let mut esc_handled = None;
    let controllers = edit_win.observe_controllers();
    for i in 0..controllers.n_items() {
        if let Some(sc) = controllers.item(i).and_downcast::<gtk::ShortcutController>() {
            for j in 0..sc.n_items() {
                if let Some(shortcut) = sc.item(j).and_downcast::<gtk::Shortcut>()
                    && let Some(trigger) = shortcut.trigger().and_downcast::<gtk::KeyvalTrigger>()
                    && trigger.keyval() == gdk::Key::Escape
                    && trigger.modifiers() == gdk::ModifierType::NO_MODIFIER_MASK
                    && let Some(action) = shortcut.action()
                {
                    esc_handled = Some(action.activate(
                        gtk::ShortcutActionFlags::empty(),
                        edit_win.upcast_ref::<gtk::Widget>(),
                        None,
                    ));
                }
            }
        }
    }
    assert_eq!(
        esc_handled,
        Some(true),
        "Escape shortcut must handle clearing active_object and return Stop"
    );
    flush_gtk_events();
    assert!(!live_canvas.has_active_object());
    assert!(edit_win.is_visible());
    assert!(gtk_win.is_visible());
    assert!(!delete_btn.is_sensitive());
    assert!(!pos_label.label().starts_with("Obj "));

    // Re-select Arrow, click object_delete_btn -> deletes Arrow, Undo restores it.
    assert!(live_canvas.test_select_object_at(90.0, 65.0));
    flush_gtk_events();
    assert!(delete_btn.is_sensitive());
    delete_btn.emit_clicked();
    flush_gtk_events();
    assert_eq!(layer_object_count(&live_canvas), 0);
    assert!(!live_canvas.has_active_object());

    live_canvas.undo();
    flush_gtk_events();
    assert_eq!(layer_object_count(&live_canvas), 1);

    gtk_win.close();
    gtk_win.destroy();
    flush_gtk_events();
    if let Some(ref display) = registered_display {
        gtk::style_context_remove_provider_for_display(display, &provider);
    }
}

/// **View-to-Edit zoom & viewport-center preservation regression suite.**
fn run_view_to_edit_zoom_preserve_regression_tests() {
    use crate::widgets::image::ViewTransformSnapshot;

    let window = gtk::Window::new();
    window.set_default_size(1200, 800);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    let zoom_events: std::rc::Rc<RefCell<Vec<f64>>> = std::rc::Rc::new(RefCell::new(Vec::new()));
    let zoom_events_c = zoom_events.clone();
    canvas.connect_local("zoom-changed", false, move |values| {
        if let Some(z) = values.get(1).and_then(|v| v.get::<f64>().ok()) {
            zoom_events_c.borrow_mut().push(z);
        }
        None
    });

    // 1. Small image scale preservation (1x display and 2x HiDPI):
    //    300x200 image on 1200x800 canvas has Fit base_scale = 4.0.
    //    Edit must preserve logical_scale (1.0 / 0.5), pan = (0, 0), and emit zoom-changed.
    for (logical_scale, expected_zoom) in [(1.0_f64, 0.25_f64), (0.5_f64, 0.125_f64)] {
        let fresh_win = gtk::Window::new();
        fresh_win.set_default_size(1200, 800);
        let c = glib::Object::new::<LpDrawCanvas>();
        fresh_win.set_child(Some(&c));
        fresh_win.present();
        flush_gtk_events();

        let emitted: std::rc::Rc<RefCell<Vec<f64>>> = std::rc::Rc::new(RefCell::new(Vec::new()));
        let emitted_c = emitted.clone();
        c.connect_local("zoom-changed", false, move |values| {
            if let Some(z) = values.get(1).and_then(|v| v.get::<f64>().ok()) {
                emitted_c.borrow_mut().push(z);
            }
            None
        });

        c.set_initial_view_transform(ViewTransformSnapshot {
            logical_scale,
            center_img: None,
        });
        c.allocate(1200, 800, -1, None);
        assert!(c.load_surface(make_surface(300, 200, |_, _| [100, 140, 180, 255])));

        let scale = c.test_display_scale().expect("display scale must be present");
        assert!(
            (scale - logical_scale).abs() < 1e-6,
            "expected preserved logical_scale {logical_scale} (not Fit 4.0), got {scale}"
        );
        assert!(
            (c.zoom_level() - expected_zoom).abs() < 1e-6,
            "expected zoom_level {expected_zoom}, got {}",
            c.zoom_level()
        );
        assert_eq!(c.imp().pan.get(), (0.0, 0.0));
        let last_zoom = *emitted.borrow().last().expect("zoom-changed must fire");
        assert!(
            (last_zoom - expected_zoom).abs() < 1e-6,
            "zoom-changed must receive {expected_zoom}, got {last_zoom}"
        );

        fresh_win.close();
        fresh_win.destroy();
        flush_gtk_events();
    }

    // 2. Tiny icon on 2x HiDPI (MIN_ZOOM = 0.01):
    //    32x32 surface on 1200x800 canvas (base_scale = 25.0) with logical_scale = 0.5
    //    gives target_zoom = 0.02 (must NOT be clamped up to 0.05).
    zoom_events.borrow_mut().clear();
    canvas.set_initial_view_transform(ViewTransformSnapshot {
        logical_scale: 0.5,
        center_img: None,
    });
    canvas.allocate(1200, 800, -1, None);
    assert!(canvas.load_surface(make_surface(32, 32, |_, _| [200, 80, 40, 255])));
    let tiny_scale = canvas
        .test_display_scale()
        .expect("tiny icon scale must be present");
    assert!(
        (tiny_scale - 0.5).abs() < 1e-6,
        "tiny icon on 2x HiDPI must preserve 0.5 scale (not clamp zoom to 0.05), got {tiny_scale}"
    );
    assert!(
        (canvas.zoom_level() - 0.02).abs() < 1e-6,
        "expected zoom_level 0.02, got {}",
        canvas.zoom_level()
    );
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    let tiny_emitted = *zoom_events.borrow().last().expect("zoom-changed must fire");
    assert!((tiny_emitted - 0.02).abs() < 1e-6);

    // 3. Order independence:
    //    (a) set_initial_view_transform -> allocate -> load_surface
    //    (b) set_initial_view_transform -> load_surface -> allocate
    {
        let w1 = gtk::Window::new();
        w1.set_default_size(1200, 800);
        let c1 = glib::Object::new::<LpDrawCanvas>();
        w1.set_child(Some(&c1));
        w1.present();
        flush_gtk_events();
        c1.set_initial_view_transform(ViewTransformSnapshot {
            logical_scale: 0.5,
            center_img: None,
        });
        c1.allocate(1200, 800, -1, None);
        assert!(c1.load_surface(make_surface(300, 200, |_, _| [50, 100, 150, 255])));
        assert!((c1.test_display_scale().unwrap() - 0.5).abs() < 1e-6);
        w1.close();
        w1.destroy();
        flush_gtk_events();

        let w2 = gtk::Window::new();
        let c2 = glib::Object::new::<LpDrawCanvas>();
        w2.set_child(Some(&c2));
        // Load BEFORE presenting/allocating so size is 0x0 at load_surface time.
        c2.set_initial_view_transform(ViewTransformSnapshot {
            logical_scale: 0.5,
            center_img: None,
        });
        assert!(c2.load_surface(make_surface(300, 200, |_, _| [50, 100, 150, 255])));
        w2.set_default_size(1200, 800);
        w2.present();
        flush_gtk_events();
        c2.allocate(1200, 800, -1, None);
        assert!((c2.test_display_scale().unwrap() - 0.5).abs() < 1e-6);
        w2.close();
        w2.destroy();
        flush_gtk_events();
    }

    // 4. Zoomed & panned View viewport center (`center_img: Some((200.0, 150.0))`)
    //    on a fresh canvas (matching real View-to-Edit handoff before load_surface).
    window.close();
    window.destroy();
    flush_gtk_events();

    let window = gtk::Window::new();
    window.set_default_size(1200, 800);
    let canvas = glib::Object::new::<LpDrawCanvas>();
    window.set_child(Some(&canvas));
    window.present();
    flush_gtk_events();

    let cx = 200.0_f64;
    let cy = 150.0_f64;
    canvas.set_initial_view_transform(ViewTransformSnapshot {
        logical_scale: 2.0,
        center_img: Some((cx, cy)),
    });
    canvas.allocate(1200, 800, -1, None);
    assert!(canvas.load_surface(make_surface(1000, 800, |_, _| [120, 160, 200, 255])));
    let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
    assert!((scale - 2.0).abs() < 1e-6, "expected scale 2.0, got {scale}");
    assert!(
        ((ox + cx * scale) - 1200.0 * 0.5).abs() < 0.5,
        "viewport center X mismatch: mapped={}, expected=600.0",
        ox + cx * scale
    );
    assert!(
        ((oy + cy * scale) - 800.0 * 0.5).abs() < 0.5,
        "viewport center Y mismatch: mapped={}, expected=400.0",
        oy + cy * scale
    );

    // 5. Resize / fullscreen-exit / sidebar-toggle preservation (1200x800 -> 900x640).
    canvas.allocate(900, 640, -1, None);
    let (r_scale, r_ox, r_oy) = canvas.imp().fit().expect("resized canvas must be fitted");
    assert!(
        (canvas.test_display_scale().unwrap() - 2.0).abs() < 1e-6,
        "resize must preserve logical_scale 2.0, got {:?}",
        canvas.test_display_scale()
    );
    assert!(
        ((r_ox + cx * r_scale) - 900.0 * 0.5).abs() < 0.5,
        "resized viewport center X mismatch: mapped={}, expected=450.0",
        r_ox + cx * r_scale
    );
    assert!(
        ((r_oy + cy * r_scale) - 640.0 * 0.5).abs() < 0.5,
        "resized viewport center Y mismatch: mapped={}, expected=320.0",
        r_oy + cy * r_scale
    );

    // 6. User zoom override & fresh load release.
    // (a) zoom_reset() clears preserve_scale_until_user_zoom; subsequent allocate keeps zoom 1.0.
    canvas.zoom_reset();
    assert!((canvas.zoom_level() - 1.0).abs() < 1e-9);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    assert!(canvas.imp().preserve_scale_until_user_zoom.get().is_none());
    canvas.allocate(700, 500, -1, None);
    assert!(
        (canvas.zoom_level() - 1.0).abs() < 1e-9,
        "allocate after zoom_reset must keep zoom 1.0, got {}",
        canvas.zoom_level()
    );

    // (b) set_zoom(...) clears preserve_scale_until_user_zoom.
    canvas.set_initial_view_transform(ViewTransformSnapshot {
        logical_scale: 2.0,
        center_img: Some((200.0, 150.0)),
    });
    canvas.allocate(1200, 800, -1, None);
    assert!(canvas.imp().preserve_scale_until_user_zoom.get().is_some());
    canvas.set_zoom(1.5);
    assert!(
        canvas.imp().preserve_scale_until_user_zoom.get().is_none(),
        "set_zoom must clear preserve_scale_until_user_zoom"
    );
    canvas.allocate(700, 500, -1, None);
    assert!(
        (canvas.zoom_level() - 1.5).abs() < 1e-9,
        "allocate after set_zoom must keep user zoom 1.5, got {}",
        canvas.zoom_level()
    );

    // (c) zoom_actual_pixels() clears preserve_scale_until_user_zoom.
    canvas.set_initial_view_transform(ViewTransformSnapshot {
        logical_scale: 2.0,
        center_img: None,
    });
    canvas.allocate(1200, 800, -1, None);
    assert!(canvas.imp().preserve_scale_until_user_zoom.get().is_some());
    canvas.zoom_actual_pixels();
    let actual_zoom = canvas.zoom_level();
    assert!(
        canvas.imp().preserve_scale_until_user_zoom.get().is_none(),
        "zoom_actual_pixels must clear preserve_scale_until_user_zoom"
    );
    canvas.allocate(700, 500, -1, None);
    assert!(
        (canvas.zoom_level() - actual_zoom).abs() < 1e-9,
        "allocate after zoom_actual_pixels must keep zoom {actual_zoom}, got {}",
        canvas.zoom_level()
    );

    // (d) Fresh load_surface without set_initial_view_transform resets to zoom 1.0, pan (0, 0).
    canvas.set_initial_view_transform(ViewTransformSnapshot {
        logical_scale: 2.0,
        center_img: Some((200.0, 150.0)),
    });
    canvas.allocate(1200, 800, -1, None);
    assert!((canvas.test_display_scale().unwrap() - 2.0).abs() < 1e-6);
    assert!(canvas.load_surface(make_surface(300, 200, |_, _| [90, 90, 90, 255])));
    assert!((canvas.zoom_level() - 1.0).abs() < 1e-9);
    assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    assert!(canvas.imp().preserve_scale_until_user_zoom.get().is_none());

    // 7. Guards & live LpEditWindow zoom_fit_btn label ("2%" for 0.02 zoom, "100%" after reset).
    assert!(crate::widgets::LpImage::new_still().view_transform_snapshot().is_none());

    for invalid_scale in [0.0_f64, -1.5, f64::NAN, f64::INFINITY] {
        canvas.set_initial_view_transform(ViewTransformSnapshot {
            logical_scale: invalid_scale,
            center_img: Some((10.0, 10.0)),
        });
        assert!(canvas.imp().pending_initial_view.get().is_none());
        assert!(canvas.imp().preserve_scale_until_user_zoom.get().is_none());
        assert!((canvas.zoom_level() - 1.0).abs() < 1e-9);
        assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
    }

    window.close();
    window.destroy();
    flush_gtk_events();

    let css = include_str!("../../../data/resources/edit.css");
    let provider = gtk::CssProvider::new();
    provider.load_from_string(css);
    let registered_display = gdk::Display::default();
    if let Some(ref display) = registered_display {
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }

    crate::widgets::LpWindow::ensure_type();
    let edit_win = crate::widgets::LpEditWindow::new(crate::widgets::LpImage::new_still());
    let gtk_win = gtk::Window::new();
    gtk_win.set_default_size(1280, 900);
    gtk_win.set_child(Some(&edit_win));
    gtk_win.present();
    flush_gtk_events();

    fn find_zoom_controls(
        root: &gtk::Widget,
        canvas: &mut Option<LpDrawCanvas>,
        zoom_fit_btn: &mut Option<gtk::MenuButton>,
    ) {
        if let Some(c) = root.downcast_ref::<LpDrawCanvas>() {
            *canvas = Some(c.clone());
        }
        if let Some(btn) = root.downcast_ref::<gtk::MenuButton>()
            && btn
                .tooltip_text()
                .as_deref()
                .is_some_and(|t| t.contains("Zoom Level & Presets"))
        {
            *zoom_fit_btn = Some(btn.clone());
        }
        let mut child = root.first_child();
        while let Some(c) = child {
            let next = c.next_sibling();
            find_zoom_controls(&c, canvas, zoom_fit_btn);
            child = next;
        }
    }

    let mut live_canvas = None;
    let mut zoom_fit_btn = None;
    find_zoom_controls(
        edit_win.upcast_ref::<gtk::Widget>(),
        &mut live_canvas,
        &mut zoom_fit_btn,
    );
    let live_canvas = live_canvas.expect("LpEditWindow must contain LpDrawCanvas");
    let zoom_fit_btn = zoom_fit_btn.expect("LpEditWindow must contain zoom_fit_btn MenuButton");

    live_canvas.set_initial_view_transform(ViewTransformSnapshot {
        logical_scale: 0.5,
        center_img: None,
    });
    live_canvas.allocate(1200, 800, -1, None);
    assert!(live_canvas.load_surface(make_surface(32, 32, |_, _| [180, 90, 60, 255])));
    assert!((live_canvas.zoom_level() - 0.02).abs() < 1e-6);
    let pct_initial = live_canvas
        .display_zoom_percent()
        .expect("display_zoom_percent must be present")
        .round()
        .max(1.0) as i32;
    assert_eq!(
        zoom_fit_btn.label().as_deref(),
        Some(format!("{pct_initial}%").as_str()),
        "zoom_fit_btn MenuButton must display actual-pixel-% (e.g. \"50%\" on 1x Xvfb)"
    );
    if (live_canvas.imp().display_scale_factor() - 1.0).abs() < 1e-6 {
        assert_eq!(zoom_fit_btn.label().as_deref(), Some("50%"));
    }

    live_canvas.zoom_reset();
    assert!((live_canvas.zoom_level() - 1.0).abs() < 1e-9);
    let pct_reset = live_canvas
        .display_zoom_percent()
        .expect("display_zoom_percent must be present after zoom_reset")
        .round()
        .max(1.0) as i32;
    assert_eq!(
        zoom_fit_btn.label().as_deref(),
        Some(format!("{pct_reset}%").as_str()),
        "zoom_fit_btn MenuButton must display actual-pixel-% after zoom_reset()"
    );

    gtk_win.close();
    gtk_win.destroy();
    flush_gtk_events();
    if let Some(ref display) = registered_display {
        gtk::style_context_remove_provider_for_display(display, &provider);
    }
}

/// **Wave 1 regression suite: View<->Edit anchor, orientation, instant preview,
/// bidirectional `export_view_transform()`, `ScalingFilter`, and overlay bounds.**
fn run_wave1_view_edit_continuity_and_perf_tests() {
    use crate::widgets::image::{EditHandoff, ViewTransformSnapshot};

    // 1. Screen-space anchor (`EditHandoff.anchor_in_window`) inside an inset container.
    {
        let win = gtk::Window::new();
        win.set_default_size(1000, 700);
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        canvas.set_margin_start(48);
        canvas.set_margin_top(46);
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        container.append(&canvas);
        win.set_child(Some(&container));
        win.present();
        flush_gtk_events();

        let win_w = win.width() as f64;
        let win_h = win.height() as f64;
        let inset = canvas
            .compute_point(&win, &graphene::Point::new(0.0, 0.0))
            .expect("canvas origin must map into host window");
        assert!(
            inset.x() >= 47.0 && inset.y() >= 45.0,
            "canvas must be inset in window, got inset=({}, {})",
            inset.x(),
            inset.y()
        );

        let anchor = (win_w * 0.5, win_h * 0.5);
        canvas.set_edit_handoff(EditHandoff {
            view: ViewTransformSnapshot {
                logical_scale: 2.0,
                center_img: Some((500.0, 400.0)),
            },
            anchor_in_window: Some(anchor),
            rotation_quadrants: 0,
            mirrored: false,
            preview_texture: None,
        });
        assert!(canvas.load_surface(make_surface(1000, 800, |_, _| [100, 120, 140, 255])));
        flush_gtk_events();

        let pan = canvas.imp().pan.get();
        assert!(
            pan.0.abs() > 1.0 && pan.1.abs() > 1.0,
            "anchor_in_window with inset canvas must shift pan to keep screen alignment, got {pan:?}"
        );
        let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let mapped_in_win = canvas
            .compute_point(
                &win,
                &graphene::Point::new((ox + 500.0 * scale) as f32, (oy + 400.0 * scale) as f32),
            )
            .expect("image anchor must map into host window");
        assert!(
            (mapped_in_win.x() as f64 - anchor.0).abs() < 1.0
                && (mapped_in_win.y() as f64 - anchor.1).abs() < 1.0,
            "anchor must stay aligned to window center {anchor:?}, got ({}, {})",
            mapped_in_win.x(),
            mapped_in_win.y()
        );

        win.close();
        win.destroy();
        flush_gtk_events();

        // Snug-fit clamping: image fitting inside canvas must stay within [0, vw] x [0, vh].
        for anchor_opt in [Some(anchor), Some((0.0, 0.0))] {
            let win = gtk::Window::new();
            win.set_default_size(1000, 700);
            let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let canvas = glib::Object::new::<LpDrawCanvas>();
            canvas.set_margin_start(48);
            canvas.set_margin_top(46);
            canvas.set_hexpand(true);
            canvas.set_vexpand(true);
            container.append(&canvas);
            win.set_child(Some(&container));
            win.present();
            flush_gtk_events();

            canvas.set_edit_handoff(EditHandoff {
                view: ViewTransformSnapshot {
                    logical_scale: 0.5,
                    center_img: None,
                },
                anchor_in_window: anchor_opt,
                rotation_quadrants: 0,
                mirrored: false,
                preview_texture: None,
            });
            assert!(canvas.load_surface(make_surface(300, 200, |_, _| [100, 120, 140, 255])));
            flush_gtk_events();

            let (scale, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
            let disp_w = 300.0 * scale;
            let disp_h = 200.0 * scale;
            let vw = canvas.width() as f64;
            let vh = canvas.height() as f64;
            assert!(
                ox >= -1e-6 && ox + disp_w <= vw + 1e-6,
                "snug image must stay horizontally inside canvas for anchor {anchor_opt:?}: ox={ox}, disp_w={disp_w}, vw={vw}"
            );
            assert!(
                oy >= -1e-6 && oy + disp_h <= vh + 1e-6,
                "snug image must stay vertically inside canvas for anchor {anchor_opt:?}: oy={oy}, disp_h={disp_h}, vh={vh}"
            );

            win.close();
            win.destroy();
            flush_gtk_events();
        }
    }

    // 2. Orientation handoff (`rotation_quadrants` 0..=3 x `mirrored` false/true).
    // Cairo ARgb32 LE bytes are `[B, G, R, A]`.
    let red = [0u8, 0, 255, 255];
    let green = [0u8, 255, 0, 255];
    let blue = [255u8, 0, 0, 255];
    let yellow = [0u8, 255, 255, 255];
    let make_quadrant_surface = || {
        make_surface(40, 20, |x, y| match (x < 20, y < 10) {
            (true, true) => red,
            (false, true) => green,
            (true, false) => blue,
            (false, false) => yellow,
        })
    };

    for (rot_q, mirrored, (exp_w, exp_h), (exp_tl, exp_tr, exp_bl, exp_br)) in [
        (0u8, false, (40, 20), (red, green, blue, yellow)),
        (1, false, (20, 40), (blue, red, yellow, green)),
        (2, false, (40, 20), (yellow, blue, green, red)),
        (3, false, (20, 40), (green, yellow, red, blue)),
        (0, true, (40, 20), (green, red, yellow, blue)),
        (1, true, (20, 40), (yellow, green, blue, red)),
    ] {
        let win = gtk::Window::new();
        win.set_default_size(400, 300);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();

        canvas.set_edit_handoff(EditHandoff {
            view: ViewTransformSnapshot {
                logical_scale: 1.0,
                center_img: None,
            },
            anchor_in_window: None,
            rotation_quadrants: rot_q,
            mirrored,
            preview_texture: None,
        });
        assert!(canvas.load_surface(make_quadrant_surface()));
        flush_gtk_events();

        assert_eq!(
            canvas.canvas_dimensions(),
            Some((exp_w, exp_h)),
            "rot_q={rot_q}, mirrored={mirrored}: unexpected output dimensions"
        );
        assert_eq!(
            read_layer_px(&canvas, 0, 0),
            exp_tl,
            "rot_q={rot_q}, mirrored={mirrored}: TL mismatch"
        );
        assert_eq!(
            read_layer_px(&canvas, exp_w - 1, 0),
            exp_tr,
            "rot_q={rot_q}, mirrored={mirrored}: TR mismatch"
        );
        assert_eq!(
            read_layer_px(&canvas, 0, exp_h - 1),
            exp_bl,
            "rot_q={rot_q}, mirrored={mirrored}: BL mismatch"
        );
        assert_eq!(
            read_layer_px(&canvas, exp_w - 1, exp_h - 1),
            exp_br,
            "rot_q={rot_q}, mirrored={mirrored}: BR mismatch"
        );
        assert!(
            !canvas.has_changes(),
            "rot_q={rot_q}, mirrored={mirrored}: handoff orientation must not mark canvas changed"
        );
        assert!(
            !canvas.can_undo(),
            "rot_q={rot_q}, mirrored={mirrored}: handoff orientation must not push undo"
        );

        win.close();
        win.destroy();
        flush_gtk_events();
    }

    // 3. Instant preview handoff (`preview_texture`) before `load_surface`.
    {
        let win = gtk::Window::new();
        win.set_default_size(400, 300);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();

        let (pw, ph) = (32i32, 24i32);
        let mut bytes = vec![0u8; (pw * ph * 4) as usize];
        for px in bytes.as_chunks_mut::<4>().0 {
            *px = [80, 140, 220, 255];
        }
        let tex: gdk::Texture = gdk::MemoryTexture::new(
            pw,
            ph,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &glib::Bytes::from(&bytes),
            (pw * 4) as usize,
        )
        .upcast();

        canvas.set_edit_handoff(EditHandoff {
            view: ViewTransformSnapshot {
                logical_scale: 2.0,
                center_img: None,
            },
            anchor_in_window: None,
            rotation_quadrants: 1,
            mirrored: true,
            preview_texture: Some((tex, pw, ph)),
        });
        assert!(!canvas.has_image());
        assert!(canvas.imp().preview_handoff.borrow().is_some());

        // Tool drags while previewing must be safely ignored.
        canvas.set_tool(DrawTool::Brush);
        canvas.imp().handle_drag_begin(100.0, 100.0);
        canvas.imp().handle_drag_update(50.0, 40.0, false);
        canvas.imp().handle_drag_end(50.0, 40.0, false);
        release_gesture(&canvas);
        canvas.set_tool(DrawTool::Rectangle);
        canvas.imp().handle_drag_begin(120.0, 120.0);
        canvas.imp().handle_drag_update(60.0, 50.0, false);
        canvas.imp().handle_drag_end(60.0, 50.0, false);
        release_gesture(&canvas);
        assert!(!canvas.has_changes());
        assert!(!canvas.can_undo());
        assert_eq!(layer_object_count(&canvas), 0);

        // Live widget snapshot must render preview handoff with zero GTK warnings.
        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
        flush_gtk_events();

        // After load_surface completes, has_image is true and preview_handoff is cleared.
        assert!(canvas.load_surface(make_surface(pw, ph, |_, _| [80, 140, 220, 255])));
        flush_gtk_events();
        assert!(canvas.has_image());
        assert!(canvas.imp().preview_handoff.borrow().is_none());
        assert_eq!(canvas.canvas_dimensions(), Some((ph, pw)));

        win.close();
        win.destroy();
        flush_gtk_events();
    }

    // 4. Bidirectional `export_view_transform()` round-trip into a fresh canvas.
    {
        let w1 = gtk::Window::new();
        w1.set_default_size(1200, 800);
        let c1 = glib::Object::new::<LpDrawCanvas>();
        w1.set_child(Some(&c1));
        w1.present();
        flush_gtk_events();
        c1.allocate(1200, 800, -1, None);
        assert!(c1.load_surface(make_surface(1000, 800, |_, _| [120, 140, 160, 255])));
        c1.allocate(1200, 800, -1, None);

        c1.set_zoom(2.5);
        c1.set_tool(DrawTool::Hand);
        c1.imp().handle_drag_begin(400.0, 300.0);
        c1.imp().handle_drag_update(180.0, -120.0, false);
        c1.imp().handle_drag_end(180.0, -120.0, false);
        release_gesture(&c1);

        let (scale, ox, oy) = c1.imp().fit().expect("canvas must be fitted");
        let vw = c1.width() as f64;
        let vh = c1.height() as f64;
        let exported = c1
            .export_view_transform()
            .expect("fitted canvas must export view transform");
        assert!((exported.logical_scale - scale).abs() < 1e-9);
        let (ecx, ecy) = exported
            .center_img
            .expect("exported view transform must include center_img");
        assert!((ecx - (vw * 0.5 - ox) / scale).abs() < 1e-6);
        assert!((ecy - (vh * 0.5 - oy) / scale).abs() < 1e-6);

        let w2 = gtk::Window::new();
        w2.set_default_size(1200, 800);
        let c2 = glib::Object::new::<LpDrawCanvas>();
        w2.set_child(Some(&c2));
        w2.present();
        flush_gtk_events();
        c2.allocate(1200, 800, -1, None);
        c2.set_initial_view_transform(exported);
        assert!(c2.load_surface(make_surface(1000, 800, |_, _| [120, 140, 160, 255])));

        let (rt_scale, rt_ox, rt_oy) = c2.imp().fit().expect("round-trip canvas must be fitted");
        assert!(
            (rt_scale - exported.logical_scale).abs() < 1e-6,
            "round-trip scale mismatch: expected {}, got {rt_scale}",
            exported.logical_scale
        );
        assert!(
            ((rt_ox + ecx * rt_scale) - vw * 0.5).abs() < 0.5,
            "round-trip center X mismatch: got {}, expected {}",
            rt_ox + ecx * rt_scale,
            vw * 0.5
        );
        assert!(
            ((rt_oy + ecy * rt_scale) - vh * 0.5).abs() < 0.5,
            "round-trip center Y mismatch: got {}, expected {}",
            rt_oy + ecy * rt_scale,
            vh * 0.5
        );

        w1.close();
        w1.destroy();
        w2.close();
        w2.destroy();
        flush_gtk_events();
    }

    // 5. Render perf invariants: `scaling_filter_for_physical_scale` & `compute_overlay_widget_bounds`.
    assert_eq!(
        super::scaling_filter_for_physical_scale(0.5),
        gsk::ScalingFilter::Trilinear
    );
    assert_eq!(
        super::scaling_filter_for_physical_scale(1.0),
        gsk::ScalingFilter::Linear
    );
    assert_eq!(
        super::scaling_filter_for_physical_scale(2.5),
        gsk::ScalingFilter::Linear
    );
    assert_eq!(
        super::scaling_filter_for_physical_scale(3.0),
        gsk::ScalingFilter::Nearest
    );
    assert_eq!(
        super::scaling_filter_for_physical_scale(6.0),
        gsk::ScalingFilter::Nearest
    );

    {
        let win = gtk::Window::new();
        win.set_default_size(600, 400);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();
        canvas.allocate(600, 400, -1, None);
        assert!(canvas.load_surface(make_surface(1000, 800, |_, _| [255, 255, 255, 255])));
        canvas.allocate(600, 400, -1, None);

        let vw = 600.0_f64;
        let vh = 400.0_f64;
        let bounds = graphene::Rect::new(0.0, 0.0, vw as f32, vh as f32);

        // Smart guides bounds stay tight around the guide instead of spanning full image.
        canvas.clear_active_object();
        canvas.set_tool(DrawTool::Move);
        canvas.imp().smart_guides.set((Some(500.0), None));
        let (s, ox, oy) = canvas.imp().fit().unwrap();
        let gx_bounds = canvas
            .imp()
            .compute_overlay_widget_bounds(&bounds, s, ox, oy, 1000.0, 800.0)
            .expect("vertical smart guide must yield tight overlay bounds");
        assert!(
            gx_bounds.width() <= 16.0,
            "vertical smart guide overlay width must stay tight, got {}",
            gx_bounds.width()
        );

        canvas.imp().smart_guides.set((None, Some(400.0)));
        let gy_bounds = canvas
            .imp()
            .compute_overlay_widget_bounds(&bounds, s, ox, oy, 1000.0, 800.0)
            .expect("horizontal smart guide must yield tight overlay bounds");
        assert!(
            gy_bounds.height() <= 16.0,
            "horizontal smart guide overlay height must stay tight, got {}",
            gy_bounds.height()
        );
        canvas.imp().smart_guides.set((None, None));

        // Selection extending past the right/bottom edge must clamp inside (0, 0, vw, vh),
        // and off-screen selection must return None.
        canvas.set_zoom(2.0);
        *canvas.imp().selection.borrow_mut() = Some((400.0, 300.0, 1200.0, 900.0));
        let (scale, ox, oy) = canvas.imp().fit().unwrap();
        let sel_clipped = canvas
            .imp()
            .compute_overlay_widget_bounds(&bounds, scale, ox, oy, 1000.0, 800.0)
            .expect("partially visible selection must yield overlay bounds");
        assert!(sel_clipped.x() >= 0.0 && sel_clipped.y() >= 0.0);
        assert!(
            sel_clipped.x() + sel_clipped.width() <= vw as f32 + 1e-4
                && sel_clipped.y() + sel_clipped.height() <= vh as f32 + 1e-4,
            "selection overlay bounds must clamp to viewport (0,0,{vw},{vh}), got {sel_clipped:?}"
        );
        let sel_off_screen = canvas
            .imp()
            .compute_overlay_widget_bounds(&bounds, scale, ox - 5000.0, oy - 5000.0, 1000.0, 800.0);
        assert!(
            sel_off_screen.is_none(),
            "off-screen selection must return None overlay bounds, got {sel_off_screen:?}"
        );
        *canvas.imp().selection.borrow_mut() = None;

        // Selected object extending past the right/bottom edge must clamp inside (0, 0, vw, vh).
        canvas.set_tool(DrawTool::Rectangle);
        drag_canvas_img(&canvas, (200.0, 200.0), (500.0, 400.0), false);
        assert!(canvas.has_active_object());
        let (scale, ox, oy) = canvas.imp().fit().unwrap();
        let rect_clipped = canvas
            .imp()
            .compute_overlay_widget_bounds(&bounds, scale, ox, oy, 1000.0, 800.0)
            .expect("partially visible selected object must yield overlay bounds");
        assert!(rect_clipped.x() >= 0.0 && rect_clipped.y() >= 0.0);
        assert!(
            rect_clipped.x() + rect_clipped.width() <= vw as f32 + 1e-4
                && rect_clipped.y() + rect_clipped.height() <= vh as f32 + 1e-4,
            "overlay bounds must clamp to viewport (0,0,{vw},{vh}), got {rect_clipped:?}"
        );

        // Panned completely off-screen must return None.
        let off_screen = canvas
            .imp()
            .compute_overlay_widget_bounds(&bounds, scale, ox - 5000.0, oy - 5000.0, 1000.0, 800.0);
        assert!(
            off_screen.is_none(),
            "off-screen selected object must return None overlay bounds, got {off_screen:?}"
        );

        win.close();
        win.destroy();
        flush_gtk_events();
    }
}

/// **Wave 2 regression suite: Scroll/Wheel vs Touchpad, Pinch-to-Zoom, Hand double-click,
/// `zoom_to_selection_or_object`, pixel grid snapshot, interactive mini-map navigator, and
/// live `LpEditWindow` zoom menu popover + shortcuts dialog.**
fn run_wave2_zoom_nav_and_minimap_regression_tests() {
    struct AnimGuard(Option<(gtk::Settings, bool)>);
    impl Drop for AnimGuard {
        fn drop(&mut self) {
            if let Some((settings, prev)) = self.0.take() {
                settings.set_gtk_enable_animations(prev);
            }
        }
    }
    // Disable animations temporarily so `animate_zoom_to` snaps deterministically on Xvfb.
    let _anim_guard = AnimGuard(gtk::Settings::default().map(|s| {
        let prev = s.is_gtk_enable_animations();
        s.set_gtk_enable_animations(false);
        (s, prev)
    }));

    // (a) Touchpad (`Surface`) vs Mouse Wheel (`Wheel`) scroll zoom & pan.
    {
        let win = gtk::Window::new();
        win.set_default_size(640, 480);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();
        canvas.allocate(640, 480, -1, None);
        assert!(canvas.load_surface(make_surface(1000, 800, |_, _| [100, 120, 140, 255])));
        canvas.allocate(640, 480, -1, None);

        let z0 = canvas.zoom_level();
        canvas.test_scroll_input(gdk::ScrollUnit::Surface, true, 0.0, -10.0);
        let expected_surface_factor = 1.005_f64.powf(10.0);
        assert!(
            (canvas.zoom_level() / z0 - expected_surface_factor).abs() < 1e-6,
            "touchpad Ctrl+scroll must zoom smoothly by 1.005^10 (~{expected_surface_factor}), got {}",
            canvas.zoom_level() / z0
        );

        canvas.zoom_reset();
        let z0 = canvas.zoom_level();
        canvas.test_scroll_input(gdk::ScrollUnit::Wheel, true, 0.0, -1.0);
        assert!(
            (canvas.zoom_level() / z0 - 1.20).abs() < 1e-6,
            "wheel Ctrl+scroll must zoom by 1.20x, got {}",
            canvas.zoom_level() / z0
        );

        canvas.set_zoom(3.0);
        assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));
        canvas.test_scroll_input(gdk::ScrollUnit::Surface, false, 12.0, 8.0);
        assert_eq!(
            canvas.imp().pan.get(),
            (-12.0, -8.0),
            "touchpad scroll must pan by (-dx, -dy)"
        );
        canvas.test_scroll_input(gdk::ScrollUnit::Wheel, false, 1.0, 1.0);
        assert_eq!(
            canvas.imp().pan.get(),
            (-60.0, -56.0),
            "wheel scroll must pan by (-48*dx, -48*dy)"
        );

        win.close();
        win.destroy();
        flush_gtk_events();
    }

    // (b) Pinch-to-Zoom doubles zoom and keeps anchored pixel under `live_widget`.
    {
        let win = gtk::Window::new();
        win.set_default_size(640, 480);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();
        canvas.allocate(640, 480, -1, None);
        assert!(canvas.load_surface(make_surface(1000, 800, |_, _| [100, 120, 140, 255])));
        canvas.allocate(640, 480, -1, None);
        canvas.set_zoom(1.5);

        let (s0, ox0, oy0) = canvas.imp().fit().expect("canvas must be fitted");
        let z0 = canvas.zoom_level();
        let start_widget = (220.0, 180.0);
        let live_widget = (360.0, 270.0);
        let anchor_img = ((start_widget.0 - ox0) / s0, (start_widget.1 - oy0) / s0);

        canvas.test_apply_pinch(start_widget, live_widget, 2.0);
        assert!(
            (canvas.zoom_level() - z0 * 2.0).abs() < 1e-6,
            "pinch scale_delta=2.0 must double zoom"
        );
        let (s1, ox1, oy1) = canvas.imp().fit().expect("canvas must remain fitted");
        let mapped = (ox1 + anchor_img.0 * s1, oy1 + anchor_img.1 * s1);
        assert!(
            (mapped.0 - live_widget.0).abs() < 0.5 && (mapped.1 - live_widget.1).abs() < 0.5,
            "pinch anchor must stay under live_widget {live_widget:?}, got {mapped:?}"
        );

        win.close();
        win.destroy();
        flush_gtk_events();
    }

    // (c) Hand Tool smart double-click: Fit -> 100% anchored -> Fit.
    {
        let win = gtk::Window::new();
        win.set_default_size(640, 480);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();
        canvas.allocate(640, 480, -1, None);
        assert!(canvas.load_surface(make_surface(1920, 1280, |_, _| [100, 120, 140, 255])));
        canvas.allocate(640, 480, -1, None);
        canvas.set_tool(DrawTool::Hand);
        canvas.zoom_reset();
        assert!((canvas.zoom_level() - 1.0).abs() < 1e-6);

        let img_pt = (500.0, 400.0);
        let (s0, ox0, oy0) = canvas.imp().fit().expect("canvas must be fitted");
        let click_w = (ox0 + img_pt.0 * s0, oy0 + img_pt.1 * s0);

        assert!(canvas.test_double_click_at(img_pt.0, img_pt.1));
        let expected_pct = 100.0 * canvas.imp().display_scale_factor();
        let actual_pct = canvas
            .display_zoom_percent()
            .expect("display_zoom_percent must be present");
        assert!(
            (actual_pct - expected_pct).abs() < 0.5,
            "Hand double-click at Fit must zoom to 100% actual pixels ({expected_pct}%), got {actual_pct}%"
        );
        let (s1, ox1, oy1) = canvas.imp().fit().expect("canvas must be fitted");
        let mapped = (ox1 + img_pt.0 * s1, oy1 + img_pt.1 * s1);
        assert!(
            (mapped.0 - click_w.0).abs() < 0.5 && (mapped.1 - click_w.1).abs() < 0.5,
            "Hand double-click must keep clicked pixel anchored at {click_w:?}, got {mapped:?}"
        );

        assert!(canvas.test_double_click_at(img_pt.0, img_pt.1));
        assert!(
            (canvas.zoom_level() - 1.0).abs() < 1e-6,
            "second Hand double-click must return to Fit zoom 1.0, got {}",
            canvas.zoom_level()
        );
        assert_eq!(canvas.imp().pan.get(), (0.0, 0.0));

        win.close();
        win.destroy();
        flush_gtk_events();
    }

    // (d) `zoom_to_selection_or_object()` for none, selected Arrow, and marquee selection.
    {
        let win = gtk::Window::new();
        win.set_default_size(640, 480);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();
        canvas.allocate(640, 480, -1, None);
        assert!(canvas.load_surface(make_surface(1000, 800, |_, _| [255, 255, 255, 255])));
        canvas.allocate(640, 480, -1, None);

        assert!(
            !canvas.zoom_to_selection_or_object(),
            "zoom_to_selection_or_object must return false with no object or selection"
        );

        canvas.set_tool(DrawTool::Arrow);
        drag_canvas_img(&canvas, (200.0, 150.0), (400.0, 300.0), false);
        assert!(canvas.has_active_object());
        let (bx0, by0, bx1, by1) = canvas.test_active_object_bounds().unwrap();
        assert!(canvas.zoom_to_selection_or_object());
        let (s, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let fill = ((bx1 - bx0) * s / 640.0).max((by1 - by0) * s / 480.0);
        assert!(
            (fill - 0.82).abs() < 0.03,
            "zoom_to_selection_or_object must fit Arrow bounds to ~82% viewport, got {fill}"
        );
        let mid_w = (ox + (bx0 + bx1) * 0.5 * s, oy + (by0 + by1) * 0.5 * s);
        assert!(
            (mid_w.0 - 320.0).abs() < 1.0 && (mid_w.1 - 240.0).abs() < 1.0,
            "Arrow midpoint must center at (320, 240), got {mid_w:?}"
        );

        canvas.clear_active_object();
        *canvas.imp().selection.borrow_mut() = Some((600.0, 400.0, 800.0, 560.0));
        assert!(canvas.zoom_to_selection_or_object());
        let (s, ox, oy) = canvas.imp().fit().expect("canvas must be fitted");
        let fill = (200.0 * s / 640.0).max(160.0 * s / 480.0);
        assert!(
            (fill - 0.82).abs() < 0.03,
            "zoom_to_selection_or_object must fit marquee to ~82% viewport, got {fill}"
        );
        let mid_w = (ox + 700.0 * s, oy + 480.0 * s);
        assert!(
            (mid_w.0 - 320.0).abs() < 1.0 && (mid_w.1 - 240.0).abs() < 1.0,
            "marquee midpoint must center at (320, 240), got {mid_w:?}"
        );

        win.close();
        win.destroy();
        flush_gtk_events();
    }

    // (e) Pixel Grid (`physical_scale >= 8.0`) live snapshot runs cleanly with zero warnings.
    // (f) Interactive Mini-Map Navigator (`test_minimap_rect` + drag interception + cache reuse).
    {
        let win = gtk::Window::new();
        win.set_default_size(640, 480);
        let canvas = glib::Object::new::<LpDrawCanvas>();
        win.set_child(Some(&canvas));
        win.present();
        flush_gtk_events();
        canvas.allocate(640, 480, -1, None);
        assert!(canvas.load_surface(make_surface(1000, 800, |_, _| [100, 140, 180, 255])));
        canvas.allocate(640, 480, -1, None);

        // Pixel grid snapshot at scale >= 10.0.
        canvas.set_zoom(20.0);
        assert!(canvas.imp().fit().unwrap().0 >= 10.0);
        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
        flush_gtk_events();

        // Mini-map hidden at Fit (1.0), visible in bottom-right at 3.0x.
        canvas.zoom_reset();
        assert!(
            canvas.test_minimap_rect().is_none(),
            "mini-map must be hidden at Fit zoom"
        );
        canvas.set_zoom(3.0);
        let (mx, my, mw, mh) = canvas
            .test_minimap_rect()
            .expect("mini-map must be visible at 3.0x zoom");
        assert!(
            mx > 320.0 && my > 240.0 && mx + mw <= 640.0 && my + mh <= 480.0,
            "mini-map must sit in bottom-right quadrant of 640x480 canvas, got ({mx}, {my}, {mw}, {mh})"
        );

        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
        flush_gtk_events();
        let (rev_before, thumb_before) = canvas
            .imp()
            .minimap_thumb
            .borrow()
            .clone()
            .expect("mini-map snapshot must cache thumbnail texture");

        // Dragging inside mini-map with Arrow active pans toward top-left and commits NO object.
        let obj_before = layer_object_count(&canvas);
        let undo_before = undo_depth(&canvas);
        canvas.set_tool(DrawTool::Arrow);
        canvas.imp().handle_drag_begin(mx + 12.0, my + 12.0);
        canvas.imp().handle_drag_update(2.0, 2.0, false);
        canvas.imp().handle_drag_end(2.0, 2.0, false);
        release_gesture(&canvas);
        let pan_tl = canvas.imp().pan.get();
        assert!(
            pan_tl.0 > 0.0 && pan_tl.1 > 0.0,
            "mini-map drag toward top-left must shift pan positive, got {pan_tl:?}"
        );
        assert_eq!(layer_object_count(&canvas), obj_before);
        assert_eq!(undo_depth(&canvas), undo_before);

        // Dragging inside mini-map with Brush active pans toward bottom-right and commits NO stroke.
        canvas.set_tool(DrawTool::Brush);
        canvas
            .imp()
            .handle_drag_begin(mx + mw - 12.0, my + mh - 12.0);
        canvas.imp().handle_drag_update(-2.0, -2.0, false);
        canvas.imp().handle_drag_end(-2.0, -2.0, false);
        release_gesture(&canvas);
        let pan_br = canvas.imp().pan.get();
        assert!(
            pan_br.0 < 0.0 && pan_br.1 < 0.0,
            "mini-map drag toward bottom-right must shift pan negative, got {pan_br:?}"
        );
        assert_eq!(layer_object_count(&canvas), obj_before);
        assert_eq!(undo_depth(&canvas), undo_before);

        // Cached thumbnail survives pan frames without regeneration.
        let snap = gtk::Snapshot::new();
        canvas.imp().snapshot(&snap);
        let _ = snap.to_node();
        flush_gtk_events();
        let (rev_after, thumb_after) = canvas
            .imp()
            .minimap_thumb
            .borrow()
            .clone()
            .expect("cached mini-map thumbnail must survive pan snapshot");
        assert_eq!(rev_after, rev_before);
        assert_eq!(thumb_after, thumb_before);

        win.close();
        win.destroy();
        flush_gtk_events();
    }

    // (g) Live `LpEditWindow` zoom menu popover presets + `shortcuts-dialog.ui` Ctrl+1/2/3.
    {
        let shortcuts_xml = include_str!("../../../data/resources/shortcuts-dialog.ui");
        let shortcuts_builder = gtk::Builder::from_string(shortcuts_xml);
        assert!(
            shortcuts_builder
                .object::<adw::ShortcutsDialog>("shortcuts_dialog")
                .is_some(),
            "shortcuts-dialog.ui must instantiate AdwShortcutsDialog cleanly"
        );
        for accel in ["&lt;Ctrl&gt;1", "&lt;Ctrl&gt;2", "&lt;Ctrl&gt;3"] {
            assert!(
                shortcuts_xml.contains(accel),
                "shortcuts-dialog.ui must contain accelerator {accel}"
            );
        }

        let css = include_str!("../../../data/resources/edit.css");
        let provider = gtk::CssProvider::new();
        provider.load_from_string(css);
        let registered_display = gdk::Display::default();
        if let Some(ref display) = registered_display {
            gtk::style_context_add_provider_for_display(
                display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
            );
        }

        crate::widgets::LpWindow::ensure_type();
        let edit_win = crate::widgets::LpEditWindow::new(crate::widgets::LpImage::new_still());
        let gtk_win = gtk::Window::new();
        gtk_win.set_default_size(1280, 900);
        gtk_win.set_child(Some(&edit_win));
        gtk_win.present();
        flush_gtk_events();

        fn find_edit_zoom_widgets(
            root: &gtk::Widget,
            canvas: &mut Option<LpDrawCanvas>,
            tool_arrow: &mut Option<gtk::ToggleButton>,
            zoom_menu_btn: &mut Option<gtk::MenuButton>,
        ) {
            if let Some(c) = root.downcast_ref::<LpDrawCanvas>() {
                *canvas = Some(c.clone());
            }
            if let Some(tb) = root.downcast_ref::<gtk::ToggleButton>()
                && tb.icon_name().as_deref() == Some("loupe-tool-arrow-symbolic")
            {
                *tool_arrow = Some(tb.clone());
            }
            if let Some(mb) = root.downcast_ref::<gtk::MenuButton>()
                && mb
                    .tooltip_text()
                    .as_deref()
                    .is_some_and(|t| t.contains("Zoom Level & Presets"))
            {
                *zoom_menu_btn = Some(mb.clone());
            }
            let mut child = root.first_child();
            while let Some(c) = child {
                let next = c.next_sibling();
                find_edit_zoom_widgets(&c, canvas, tool_arrow, zoom_menu_btn);
                child = next;
            }
        }

        fn collect_buttons(root: &gtk::Widget, out: &mut Vec<gtk::Button>) {
            if let Some(btn) = root.downcast_ref::<gtk::Button>() {
                out.push(btn.clone());
            }
            let mut child = root.first_child();
            while let Some(c) = child {
                let next = c.next_sibling();
                collect_buttons(&c, out);
                child = next;
            }
        }

        let mut live_canvas = None;
        let mut tool_arrow = None;
        let mut zoom_menu_btn = None;
        find_edit_zoom_widgets(
            edit_win.upcast_ref::<gtk::Widget>(),
            &mut live_canvas,
            &mut tool_arrow,
            &mut zoom_menu_btn,
        );
        let live_canvas = live_canvas.expect("LpEditWindow must contain LpDrawCanvas");
        let tool_arrow = tool_arrow.expect("LpEditWindow must contain Arrow toggle");
        let zoom_menu_btn = zoom_menu_btn.expect("LpEditWindow must contain zoom_fit_btn MenuButton");
        let popover = zoom_menu_btn
            .popover()
            .and_downcast::<gtk::Popover>()
            .expect("zoom_fit_btn must own a GtkPopover");

        let mut popover_btns = Vec::new();
        if let Some(child) = popover.child() {
            collect_buttons(&child, &mut popover_btns);
        }
        let find_btn = |needle: &str| -> gtk::Button {
            popover_btns
                .iter()
                .find(|b| b.label().as_deref().is_some_and(|l| l.contains(needle)))
                .cloned()
                .unwrap_or_else(|| panic!("zoom popover missing button containing {needle:?}"))
        };

        let _fit_btn = find_btn("Fit to Window");
        let _p50_btn = find_btn("50%");
        let p100_btn = find_btn("Actual Size (100%)");
        let p200_btn = find_btn("200%");
        let _p400_btn = find_btn("400%");
        let _p800_btn = find_btn("800%");
        let sel_btn = find_btn("Zoom to Selection / Object");

        assert!(live_canvas.load_surface(make_surface(1920, 1280, |_, _| [140, 160, 180, 255])));
        flush_gtk_events();
        assert!(
            !sel_btn.is_sensitive(),
            "Zoom to Selection / Object must start insensitive"
        );

        p100_btn.emit_clicked();
        flush_gtk_events();
        assert!(
            (live_canvas.display_zoom_percent().unwrap() - 100.0).abs() < 0.5,
            "clicking Actual Size (100%) must set display_zoom_percent to ~100%"
        );
        assert_eq!(zoom_menu_btn.label().as_deref(), Some("100%"));

        p200_btn.emit_clicked();
        flush_gtk_events();
        assert!(
            (live_canvas.display_zoom_percent().unwrap() - 200.0).abs() < 0.5,
            "clicking 200% must set display_zoom_percent to ~200%"
        );
        assert_eq!(zoom_menu_btn.label().as_deref(), Some("200%"));

        tool_arrow.set_active(true);
        flush_gtk_events();
        drag_canvas_img(&live_canvas, (200.0, 200.0), (420.0, 340.0), false);
        assert!(live_canvas.has_active_object());
        assert!(
            sel_btn.is_sensitive(),
            "Zoom to Selection / Object must become sensitive when Arrow is selected"
        );

        let (bx0, by0, bx1, by1) = live_canvas.test_active_object_bounds().unwrap();
        let vw = live_canvas.width() as f64;
        let vh = live_canvas.height() as f64;
        sel_btn.emit_clicked();
        flush_gtk_events();
        let (s, ox, oy) = live_canvas.imp().fit().unwrap();
        let fill = ((bx1 - bx0) * s / vw).max((by1 - by0) * s / vh);
        assert!(
            (fill - 0.82).abs() < 0.03,
            "clicking Zoom to Selection / Object must fit Arrow to ~82% viewport, got {fill}"
        );
        let mid_w = (ox + (bx0 + bx1) * 0.5 * s, oy + (by0 + by1) * 0.5 * s);
        assert!(
            (mid_w.0 - vw * 0.5).abs() < 1.0 && (mid_w.1 - vh * 0.5).abs() < 1.0,
            "clicking Zoom to Selection / Object must center Arrow midpoint at ({}, {}), got {mid_w:?}",
            vw * 0.5,
            vh * 0.5
        );

        gtk_win.close();
        gtk_win.destroy();
        flush_gtk_events();
        if let Some(ref display) = registered_display {
            gtk::style_context_remove_provider_for_display(display, &provider);
        }
    }
}
