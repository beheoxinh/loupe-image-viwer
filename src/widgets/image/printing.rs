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

impl LpImage {
    pub fn print_data(&self, scale: f64) -> Option<gdk::Texture> {
        if !scale.is_finite() || scale <= 0. {
            return None;
        }

        let imp = self.imp();
        let frame_buffer = imp.active_frame_buffer();
        if frame_buffer.is_empty() {
            return None;
        }

        let orientation = self.metadata().orientation();

        let render_options = tiling::RenderOptions {
            scaling_filter: gsk::ScalingFilter::Trilinear,
            background_color: None,
            scaling: 1.,
        };

        let snapshot = gtk::Snapshot::new();

        imp.snapshot_rotate_mirror(
            &snapshot,
            orientation.rotate().degrees() as f64,
            orientation.mirror(),
            scale,
        );

        frame_buffer.add_to_snapshot(&snapshot, scale, &render_options, None);

        let node = snapshot.to_node()?;

        let renderer = gsk::CairoRenderer::new();
        renderer
            .realize_for_display(&gdk::Display::default()?)
            .ok()?;

        let texture = renderer.render_texture(&node, None);

        renderer.unrealize();

        Some(texture)
    }
}
