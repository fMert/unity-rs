// SPDX-License-Identifier: GPL-3.0-or-later
//! Nested Winit output window with layer-shell rendering, Unity 7 SSD decoration
//! composition, cursor forwarding, and HiDPI support.

use crate::{decorations, Result as AppResult, Unity};
use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker,
            element::{
                memory::MemoryRenderBufferRenderElement,
                render_elements,
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                AsRenderElements, Kind,
            },
            gles::GlesRenderer,
            ImportDma,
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
    wayland::{compositor::with_states, shell::wlr_layer::Layer},
};
use std::time::Duration;

render_elements! {
    pub UnityRenderElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
}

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
    ) -> AppResult<Self> {
        let (mut backend, source) = winit::init_from_attributes::<GlesRenderer>(
            Window::default_attributes()
                .with_inner_size(PhysicalSize::new(1280, 800))
                .with_resizable(resizable)
                .with_decorations(resizable)
                .with_title("Unity 7 — Wayland"),
        )?;
        let dmabuf_formats = backend.renderer().dmabuf_formats();
        if dmabuf_formats.iter().next().is_some() {
            state
                .dmabuf_state
                .create_global::<Unity>(&state.display_handle, dmabuf_formats);
        }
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

    pub fn draw(&mut self, state: &mut Unity) -> AppResult<bool> {
        let size = self.size();
        if size.w <= 0 || size.h <= 0 {
            return Ok(false);
        }
        self.sync_cursor(state);

        let scale = Scale::from(self.output.current_scale().fractional_scale());
        let (renderer, mut fb) = self.backend.bind()?;

        // Finalize any pending DMA-BUF imports against the active GLES renderer.
        for (dmabuf, notifier) in state.pending_dmabufs.drain(..) {
            if renderer.import_dmabuf(&dmabuf, None).is_ok() {
                let _ = notifier.successful::<Unity>();
            } else {
                notifier.failed();
            }
        }

        let mut cursor_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = Vec::new();
        if let CursorImageStatus::Surface(ref surface) = state.cursor_status {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<std::sync::Mutex<CursorImageAttributes>>()
                    .and_then(|m| m.lock().ok())
                    .map(|a| a.hotspot)
                    .unwrap_or_default()
            });
            let cursor_pos =
                (state.pointer_location - hotspot.to_f64()).to_physical_precise_round(scale);
            cursor_elements = render_elements_from_surface_tree(
                renderer,
                surface,
                cursor_pos,
                scale,
                1.0,
                Kind::Cursor,
            );
        }

        if state.session_locked {
            // ext-session-lock-v1 security guarantee: never expose desktop windows while locked.
            let mut elements: Vec<UnityRenderElement> =
                cursor_elements.into_iter().map(UnityRenderElement::from).collect();
            for lock_surface in &state.lock_surfaces {
                let lock_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                    render_elements_from_surface_tree(
                        renderer,
                        lock_surface.wl_surface(),
                        (0, 0),
                        scale,
                        1.0,
                        Kind::Unspecified,
                    );
                elements.extend(lock_elems.into_iter().map(UnityRenderElement::from));
            }
            self.tracker
                .render_output(renderer, &mut fb, 0, &elements, [0.0, 0.0, 0.0, 1.0])?;
        } else if !state.ssd_enabled {
            // Exact Space render path for --unity / --test (0-pixel-diff visual parity).
            smithay::desktop::space::render_output::<
                _,
                WaylandSurfaceRenderElement<GlesRenderer>,
                _,
                _,
            >(
                &self.output,
                renderer,
                &mut fb,
                1.0,
                0,
                [&state.space],
                &cursor_elements,
                &mut self.tracker,
                [0.0, 0.0, 0.0, 1.0],
            )?;
        } else {
            // Full z-ordered scene with Unity 7 SSD window decorations (--session mode):
            // Cursor -> Overlay/Top layers -> Windows + Unity 7 SSD -> Bottom/Background layers.
            let mut elements: Vec<UnityRenderElement> =
                cursor_elements.into_iter().map(UnityRenderElement::from).collect();

            {
                let layer_map = layer_map_for_output(&self.output);
                for layer_kind in [Layer::Overlay, Layer::Top] {
                    for layer in layer_map.layers_on(layer_kind).rev() {
                        if let Some(geo) = layer_map.layer_geometry(layer) {
                            let loc = geo.loc.to_physical_precise_round(scale);
                            elements.extend(layer.render_elements(renderer, loc, scale, 1.0));
                        }
                    }
                }
            }

            for window in state.space.elements().rev() {
                let win_loc = state.space.element_location(window).unwrap_or_default();
                let render_loc =
                    (win_loc - window.geometry().loc).to_physical_precise_round(scale);
                elements.extend(window.render_elements(renderer, render_loc, scale, 1.0));
                for deco in decorations::render_window_decorations(
                    renderer,
                    window,
                    win_loc,
                    scale,
                    state.ssd_enabled,
                ) {
                    elements.push(UnityRenderElement::from(deco));
                }
            }

            {
                let layer_map = layer_map_for_output(&self.output);
                for layer_kind in [Layer::Bottom, Layer::Background] {
                    for layer in layer_map.layers_on(layer_kind).rev() {
                        if let Some(geo) = layer_map.layer_geometry(layer) {
                            let loc = geo.loc.to_physical_precise_round(scale);
                            elements.extend(layer.render_elements(renderer, loc, scale, 1.0));
                        }
                    }
                }
            }

            self.tracker.render_output(
                renderer,
                &mut fb,
                0,
                &elements,
                [0.18, 0.04, 0.14, 1.0], // Unity Aubergine desktop backdrop
            )?;
        }

        drop(fb);
        self.backend.submit(None)?;

        let elapsed = state.start_time.elapsed();
        let mut visible = false;
        if state.session_locked {
            for lock_surface in &state.lock_surfaces {
                visible = true;
                smithay::desktop::utils::send_frames_surface_tree(
                    lock_surface.wl_surface(),
                    &self.output,
                    elapsed,
                    Some(Duration::ZERO),
                    |_, _| Some(self.output.clone()),
                );
            }
        } else {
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
        }
        Ok(visible)
    }
}
