// SPDX-License-Identifier: GPL-3.0-or-later
//! Nested Winit output window with layer-shell rendering, Unity 7 SSD decoration
//! composition, cursor forwarding, and HiDPI support.

use crate::{blur::BlurPipeline, decorations, Result as AppResult, Unity};
use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker,
            element::{
                memory::MemoryRenderBufferRenderElement,
                render_elements,
                solid::SolidColorRenderElement,
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                texture::TextureRenderElement,
                utils::{CropRenderElement, RelocateRenderElement, RescaleRenderElement},
                AsRenderElements, Kind,
            },
            gles::{GlesRenderer, GlesTexture},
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
    RescaledSurface=CropRenderElement<RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>>,
    Solid=SolidColorRenderElement,
    Texture=TextureRenderElement<GlesTexture>,
}

pub struct OutputWindow {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    tracker: OutputDamageTracker,
    blur: BlurPipeline,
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
            Some(smithay::output::Scale::Fractional(backend.window().scale_factor())),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));
        let tracker = OutputDamageTracker::from_output(&output);
        let blur = BlurPipeline::new();
        let target = output.clone();
        events
            .handle()
            .insert_source(source, move |event, _, state| match event {
                WinitEvent::Input(event) => state.process_input_event(event),
                WinitEvent::Redraw => state.dirty = true,
                WinitEvent::CloseRequested => state.quit = true,
                WinitEvent::Resized { size, scale_factor } if size.w > 0 && size.h > 0 => {
                    let previous = state.output_geometry();
                    let old_mode = target.current_mode();
                    target.change_current_state(
                        Some(Mode {
                            size,
                            refresh: 60_000,
                        }),
                        None,
                        Some(smithay::output::Scale::Fractional(scale_factor)),
                        None,
                    );
                    if let Some(mode) = target.current_mode() {
                        target.set_preferred(mode);
                        if let Some(old) = old_mode.filter(|old| *old != mode) {
                            target.delete_mode(old);
                        }
                    }
                    let screen = state.output_geometry();
                    if let Some(work) = &mut state.work_area_override {
                        work.size.w = (work.size.w + screen.size.w - previous.size.w).max(1);
                        work.size.h = (work.size.h + screen.size.h - previous.size.h).max(1);
                    }
                    for lock in &state.lock_surfaces {
                        lock.with_pending_state(|s| {
                            s.size = Some((screen.size.w as u32, screen.size.h as u32).into());
                        });
                        lock.send_configure();
                    }
                    for window in state.all_windows() {
                        window.with_surfaces(|_, states| {
                            smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| {
                                fs.set_preferred_scale(scale_factor);
                            });
                        });
                    }
                    layer_map_for_output(&target).arrange();
                    state.last_backdrop_export = None;
                    state.reflow_windows();
                    state.emit_ipc_event("workarea_changed", None);
                }
                _ => {}
            })?;
        Ok(Self {
            backend,
            output,
            tracker,
            blur,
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
        let output_logical_size = state.output_geometry().size;

        // Pre-pass (pure Rust Unity 7 shell in --session mode): run 0-copy GPU Dual-Kawase blur
        // on the live desktop scene into an offscreen GlesTexture BEFORE binding the window EGLSurface.
        let mut prepared_scene: Option<Vec<UnityRenderElement>> = None;
        if state.ssd_enabled && !state.session_locked {
            let renderer = self.backend.renderer();
            for (dmabuf, notifier) in state.pending_dmabufs.drain(..) {
                if renderer.import_dmabuf(&dmabuf, None).is_ok() {
                    let _ = notifier.successful::<Unity>();
                } else {
                    notifier.failed();
                }
            }

            let mut desktop_elements: Vec<UnityRenderElement> = Vec::new();
            {
                let layer_map = layer_map_for_output(&self.output);
                for layer_kind in [Layer::Overlay, Layer::Top] {
                    for layer in layer_map.layers_on(layer_kind).rev() {
                        if let Some(geo) = layer_map.layer_geometry(layer) {
                            let loc = geo.loc.to_physical_precise_round(scale);
                            desktop_elements.extend(layer.render_elements(renderer, loc, scale, 1.0));
                        }
                    }
                }
            }

            if state.overview.is_some() {
                desktop_elements.extend(crate::overview::render_overview(renderer, state, scale));
            } else {
                let hovered = state
                    .decoration_under(state.pointer_location)
                    .map(|(w, hit)| (crate::window_ext::window_id(&w), hit));
                for window in state.space.elements().rev() {
                    if Unity::is_shell_window(window) {
                        continue;
                    }
                    let win_loc = state.space.element_location(window).unwrap_or_default();
                    let render_loc =
                        (win_loc - window.geometry().loc).to_physical_precise_round(scale);
                    desktop_elements.extend(window.render_elements(renderer, render_loc, scale, 1.0));
                    for deco in decorations::render_window_decorations(
                        renderer,
                        window,
                        win_loc,
                        scale,
                        state,
                        hovered,
                    ) {
                        desktop_elements.push(UnityRenderElement::from(deco));
                    }
                }
            }

            {
                let layer_map = layer_map_for_output(&self.output);
                for layer_kind in [Layer::Bottom, Layer::Background] {
                    for layer in layer_map.layers_on(layer_kind).rev() {
                        if let Some(geo) = layer_map.layer_geometry(layer) {
                            let loc = geo.loc.to_physical_precise_round(scale);
                            desktop_elements.extend(layer.render_elements(renderer, loc, scale, 1.0));
                        }
                    }
                }
            }

            // Paint authentic Unity 7 wallpaper / Aubergine gradient behind everything.
            let wp_buf = state
                .shell
                .as_mut()
                .map(|sh| sh.wallpaper_buffer(output_logical_size).clone())
                .or_else(|| state.wallpaper.clone());
            if let Some(buffer) = wp_buf {
                if let Ok(bg) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    (0.0, 0.0),
                    &buffer,
                    None,
                    None,
                    Some(output_logical_size),
                    Kind::Unspecified,
                ) {
                    desktop_elements.push(UnityRenderElement::from(bg));
                }
            }

            // 0-copy GPU-resident Dual-Kawase blur directly on the desktop scene.
            let blurred_tex = if state.shell.is_some() {
                self.blur.blur_elements_scaled(
                    renderer,
                    size,
                    scale,
                    &desktop_elements,
                    [0.18, 0.04, 0.14, 1.0],
                    crate::blur::DEFAULT_BLUR_PASSES,
                )
            } else {
                None
            };

            let mut elements: Vec<UnityRenderElement> = Vec::new();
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
                let cursor_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                    render_elements_from_surface_tree(
                    renderer,
                    surface,
                    cursor_pos,
                    scale,
                    1.0,
                    Kind::Cursor,
                );
                elements.extend(cursor_elems.into_iter().map(UnityRenderElement::from));
            }

            // Compose Pure Rust Unity 7 Shell layers (Popups -> Modal Overlay -> Top Panel -> Launcher)
            // with 0-copy GPU-blurred glass placed immediately beneath every translucent shell surface.
            let snapshots = state.shell_window_snapshots();
            let spread_active = matches!(
                state.overview,
                Some(crate::overview::OverviewState {
                    kind: crate::overview::OverviewKind::Spread { .. },
                    ..
                })
            );
            let expo_active = matches!(
                state.overview,
                Some(crate::overview::OverviewState {
                    kind: crate::overview::OverviewKind::Expo,
                    ..
                })
            );
            if let Some(ref mut shell) = state.shell {
                let layers = shell.render_layer_pairs(
                    output_logical_size,
                    &snapshots,
                    state.workspace,
                    spread_active,
                    expo_active,
                );
                for (rect, buf, needs_blur) in layers {
                    let phys_loc = rect.loc.to_physical_precise_round(scale);
                    if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        phys_loc,
                        &buf,
                        None,
                        None,
                        Some(rect.size),
                        Kind::Unspecified,
                    ) {
                        elements.push(UnityRenderElement::from(elem));
                    }
                    if needs_blur {
                        if let Some(ref btex) = blurred_tex {
                            if let Some(blur_elem) =
                                self.blur.region_element(btex, size, rect, scale)
                            {
                                elements.push(UnityRenderElement::from(blur_elem));
                            }
                        }
                    }
                }
            }

            elements.extend(desktop_elements);
            prepared_scene = Some(elements);
        }

        let (renderer, mut fb) = self.backend.bind()?;

        // Finalize any pending DMA-BUF imports against the active GLES renderer.
        for (dmabuf, notifier) in state.pending_dmabufs.drain(..) {
            if renderer.import_dmabuf(&dmabuf, None).is_ok() {
                let _ = notifier.successful::<Unity>();
            } else {
                notifier.failed();
            }
        }

        if let Some(elements) = prepared_scene {
            self.tracker.render_output(
                renderer,
                &mut fb,
                0,
                &elements,
                [0.18, 0.04, 0.14, 1.0],
            )?;
        } else {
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
                if state.overview.is_some() {
                    state.exit_overview(false);
                }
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
            } else {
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
            }
        }

        drop(fb);
        self.backend.submit(None)?;
        // ext-session-lock requires a cleared output before confirming the lock.
        if let Some(lock) = state.pending_lock.take() {
            lock.lock();
            state.emit_ipc_event("session_locked", None);
        }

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
