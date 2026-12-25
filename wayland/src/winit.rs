// SPDX-License-Identifier: GPL-3.0-or-later
//! Nested Winit output window with layer-shell rendering, cursor forwarding, and HiDPI support.

use crate::{Result, Unity};
use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker,
            element::surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            gles::GlesRenderer,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    desktop::layer_map_for_output,
    input::pointer::{CursorImageAttributes, CursorImageStatus},
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        winit::{dpi::PhysicalSize, window::Window},
    },
    utils::{Physical, Scale, Size, Transform},
    wayland::compositor::with_states,
};
use std::time::Duration;

pub struct OutputWindow {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    tracker: OutputDamageTracker,
}

impl OutputWindow {
    pub fn new(
        events: &mut EventLoop<'static, Unity>,
        state: &mut Unity,
        resizable: bool,
    ) -> Result<Self> {
        let (backend, source) = winit::init_from_attributes(
            Window::default_attributes()
                .with_inner_size(PhysicalSize::new(1280, 800))
                .with_resizable(resizable)
                .with_decorations(resizable)
                .with_title("Unity 7 — Wayland"),
        )?;
        let mode = Mode {
            size: backend.window_size(),
            refresh: 60_000,
        };
        let output = Output::new(
            "Unity-1".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Unity".into(),
                model: "Wayland".into(),
            },
        );
        output.create_global::<Unity>(&state.display_handle);
        output.change_current_state(
            Some(mode),
            Some(Transform::Flipped180),
            None,
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));
        let tracker = OutputDamageTracker::from_output(&output);
        let target = output.clone();
        events
            .handle()
            .insert_source(source, move |event, _, state| match event {
                WinitEvent::Input(event) => state.process_input_event(event),
                WinitEvent::Redraw => state.dirty = true,
                WinitEvent::CloseRequested => state.quit = true,
                WinitEvent::Resized { size, scale_factor } if size.w > 0 && size.h > 0 => {
                    target.change_current_state(
                        Some(Mode {
                            size,
                            refresh: 60_000,
                        }),
                        None,
                        Some(smithay::output::Scale::Fractional(scale_factor)),
                        None,
                    );
                    layer_map_for_output(&target).arrange();
                    state.dirty = true;
                    state.emit_ipc_event("workarea_changed", None);
                }
                _ => {}
            })?;
        Ok(Self {
            backend,
            output,
            tracker,
        })
    }

    pub fn size(&self) -> Size<i32, Physical> {
        self.backend.window_size()
    }

    pub fn sync_cursor(&mut self, state: &mut Unity) {
        if !state.cursor_dirty {
            return;
        }
        state.cursor_dirty = false;
        let win = self.backend.window();
        match &state.cursor_status {
            CursorImageStatus::Hidden => {
                win.set_cursor_visible(false);
            }
            CursorImageStatus::Named(icon) => {
                win.set_cursor_visible(true);
                win.set_cursor(*icon);
            }
            CursorImageStatus::Surface(_) => {
                win.set_cursor_visible(false);
            }
        }
    }

    pub fn draw(&mut self, state: &mut Unity) -> Result<bool> {
        let size = self.size();
        if size.w <= 0 || size.h <= 0 {
            return Ok(false);
        }
        self.sync_cursor(state);

        let scale = Scale::from(self.output.current_scale().fractional_scale());
        let (renderer, mut fb) = self.backend.bind()?;

        let mut custom_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = Vec::new();
        if let CursorImageStatus::Surface(ref surface) = state.cursor_status {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<std::sync::Mutex<CursorImageAttributes>>()
                    .and_then(|m| m.lock().ok())
                    .map(|a| a.hotspot)
                    .unwrap_or_default()
            });
            let cursor_pos = (state.pointer_location - hotspot.to_f64()).to_physical_precise_round(scale);
            custom_elements = render_elements_from_surface_tree(
                renderer,
                surface,
                cursor_pos,
                scale,
                1.0,
                smithay::backend::renderer::element::Kind::Cursor,
            );
        }

        smithay::desktop::space::render_output::<_, WaylandSurfaceRenderElement<GlesRenderer>, _, _>(
            &self.output,
            renderer,
            &mut fb,
            1.0,
            0,
            [&state.space],
            &custom_elements,
            &mut self.tracker,
            [0.0, 0.0, 0.0, 1.0],
        )?;
        drop(fb);
        self.backend.submit(None)?;

        let elapsed = state.start_time.elapsed();
        let mut visible = false;
        for window in state.space.elements() {
            visible |= window.geometry().size.w > 0;
            window.send_frame(
                &self.output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(self.output.clone()),
            );
        }
        for layer in layer_map_for_output(&self.output).layers() {
            visible |= layer.bbox().size.w > 0;
            layer.send_frame(
                &self.output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(self.output.clone()),
            );
        }
        Ok(visible)
    }
}
