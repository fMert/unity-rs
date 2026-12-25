// SPDX-License-Identifier: GPL-3.0-or-later
//! Nested Winit output window with layer-shell rendering, Unity 7 SSD decoration
//! composition, cursor forwarding, and HiDPI support.

use crate::{decorations, Result as AppResult, Unity};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{
                memory::MemoryRenderBufferRenderElement,
                render_elements,
                solid::SolidColorRenderElement,
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                utils::{CropRenderElement, RelocateRenderElement, RescaleRenderElement},
                AsRenderElements, Kind,
            },
            gles::GlesRenderer,
            ExportMem, ImportDma,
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
    utils::{Buffer as BufferCoord, Physical, Rectangle, Scale, Size, Transform},
    wayland::{compositor::with_states, shell::wlr_layer::Layer},
};
use std::io::Write as _;
use std::time::{Duration, Instant};

render_elements! {
    pub UnityRenderElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    RescaledSurface=CropRenderElement<RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>>,
    Solid=SolidColorRenderElement,
}

pub struct OutputWindow {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    tracker: OutputDamageTracker,
    backdrop_tracker: OutputDamageTracker,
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
        let backdrop_tracker = OutputDamageTracker::from_output(&output);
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
            backdrop_tracker,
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

        let mut backdrop_mapping = None;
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
            // Cursor -> Overlay/Top layers -> Overview or (Windows + Unity 7 SSD) -> Bottom/Background layers.
            let has_cursor_elements = !cursor_elements.is_empty();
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

            if state.overview.is_some() {
                // Overview (Spread / Expo) occupies the work area; keep Unity Panel & Launcher
                // visible around it via the shell window beneath, and skip backdrop export.
                elements.extend(crate::overview::render_overview(renderer, state, scale));
                for window in state.space.elements().rev() {
                    if Unity::is_shell_window(window) {
                        let win_loc = state.space.element_location(window).unwrap_or_default();
                        let render_loc =
                            (win_loc - window.geometry().loc).to_physical_precise_round(scale);
                        elements.extend(window.render_elements(renderer, render_loc, scale, 1.0));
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
                if let Some(background) = state.wallpaper.as_ref().and_then(|buffer| {
                    MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        (0.0, 0.0),
                        buffer,
                        None,
                        None,
                        Some(state.output_geometry().size),
                        Kind::Unspecified,
                    )
                    .ok()
                }) {
                    elements.push(UnityRenderElement::from(background));
                }
                self.tracker.render_output(
                    renderer,
                    &mut fb,
                    0,
                    &elements,
                    [0.18, 0.04, 0.14, 1.0],
                )?;
            } else {
                let mut desktop_start = elements.len();
                let hovered = state
                    .decoration_under(state.pointer_location)
                    .map(|(w, hit)| (crate::window_ext::window_id(&w), hit));
                for window in state.space.elements().rev() {
                    let win_loc = state.space.element_location(window).unwrap_or_default();
                    let render_loc =
                        (win_loc - window.geometry().loc).to_physical_precise_round(scale);
                    elements.extend(window.render_elements(renderer, render_loc, scale, 1.0));
                    if state.shell_raised && Unity::is_shell_window(window) {
                        desktop_start = elements.len();
                    }
                    for deco in decorations::render_window_decorations(
                        renderer,
                        window,
                        win_loc,
                        scale,
                        state,
                        hovered,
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

                let should_export_backdrop = state.backdrop_dirty
                    && state.has_ipc_subscribers()
                    && state
                        .last_backdrop_export
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(120));

                if should_export_backdrop {
                    state.backdrop_dirty = false;
                    state.last_backdrop_export = Some(Instant::now());
                    let region: Rectangle<i32, BufferCoord> =
                        Rectangle::from_size((size.w, size.h).into());
                    let wallpaper = state.wallpaper.as_ref().and_then(|buffer| {
                        MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            (0.0, 0.0),
                            buffer,
                            None,
                            None,
                            Some(state.output_geometry().size),
                            Kind::Unspecified,
                        )
                        .ok()
                    });

                    if !state.shell_raised && !has_cursor_elements {
                        // Common normal desktop path (hardware/named cursor, no raised overlay):
                        // single render pass + direct framebuffer copy (zero double render).
                        if let Some(background) = wallpaper {
                            elements.push(UnityRenderElement::from(background));
                        }
                        self.tracker.render_output(
                            renderer,
                            &mut fb,
                            0,
                            &elements,
                            [0.18, 0.04, 0.14, 1.0],
                        )?;
                        backdrop_mapping = renderer
                            .copy_framebuffer(&fb, region, Fourcc::Abgr8888)
                            .ok();
                    } else {
                        // Raised shell overlay or software cursor: render desktop-only slice with
                        // `backdrop_tracker` so `self.tracker` is never mutated twice in one frame
                        // and neither the overlay nor software cursor leaks into the blur texture.
                        if !state.shell_raised || wallpaper.is_some() {
                            if let Some(background) = wallpaper {
                                elements.push(UnityRenderElement::from(background));
                            }
                            self.backdrop_tracker.render_output(
                                renderer,
                                &mut fb,
                                0,
                                &elements[desktop_start..],
                                [0.18, 0.04, 0.14, 1.0],
                            )?;
                            backdrop_mapping = renderer
                                .copy_framebuffer(&fb, region, Fourcc::Abgr8888)
                                .ok();
                        }
                        self.tracker.render_output(
                            renderer,
                            &mut fb,
                            0,
                            &elements,
                            [0.18, 0.04, 0.14, 1.0],
                        )?;
                    }
                } else {
                    self.tracker.render_output(
                        renderer,
                        &mut fb,
                        0,
                        &elements,
                        [0.18, 0.04, 0.14, 1.0],
                    )?;
                }
            }
        }

        // Map only after swap: map_texture makes the context surfaceless.
        drop(fb);
        self.backend.submit(None)?;
        // ext-session-lock requires a cleared output before confirming the lock.
        if let Some(lock) = state.pending_lock.take() {
            lock.lock();
            state.emit_ipc_event("session_locked", None);
        }

        if let Some(mapping) = backdrop_mapping {
            if let Ok(pixels) = self.backend.renderer().map_texture(&mapping) {
                let expected_len = (size.w as usize)
                    .saturating_mul(size.h as usize)
                    .saturating_mul(4);
                if pixels.len() >= expected_len {
                    let next_gen = state.backdrop_gen.wrapping_add(1).max(1);
                    let tmp_path = state.backdrop_path.with_extension("rgba.tmp");
                    if let Ok(mut file) = std::fs::File::create(&tmp_path) {
                        let mut header = [0u8; 16];
                        header[0..4].copy_from_slice(&0x554E_4244u32.to_le_bytes()); // "UNBD"
                        header[4..8].copy_from_slice(&(size.w as u32).to_le_bytes());
                        header[8..12].copy_from_slice(&(size.h as u32).to_le_bytes());
                        header[12..16].copy_from_slice(&next_gen.to_le_bytes());
                        if file.write_all(&header).is_ok()
                            && file.write_all(&pixels[..expected_len]).is_ok()
                            && std::fs::rename(&tmp_path, &state.backdrop_path).is_ok()
                        {
                            state.backdrop_gen = next_gen;
                            state.emit_backdrop_updated(size.w, size.h, next_gen);
                        } else {
                            let _ = std::fs::remove_file(&tmp_path);
                        }
                    }
                }
            }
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
