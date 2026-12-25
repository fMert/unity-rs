// SPDX-License-Identifier: GPL-3.0-or-later
//! Bare-metal DRM/KMS + GBM + udev + libinput + libseat hardware backend for `unity-wayland`.
//!
//! Provides direct scanout and hardware-accelerated GLES composition across one or more
//! GPUs and connectors, automatic monitor hotplug via udev, session pause/resume and
//! Ctrl+Alt+F1..F12 VT switching via libseat, and hardware input forwarding via libinput.

#![cfg(feature = "drm")]

use crate::{blur::BlurPipeline, decorations, overview, winit::UnityRenderElement, Result as AppResult, Unity};
use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmNode, NodeType,
        },
        egl::{EGLContext, EGLDisplay},
        input::{InputEvent, KeyState, KeyboardKeyEvent, Keycode},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            element::{
                memory::MemoryRenderBufferRenderElement,
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                AsRenderElements, Kind,
            },
            gles::GlesRenderer,
            ImportDma,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{primary_gpu, UdevBackend, UdevEvent},
    },
    desktop::layer_map_for_output,
    input::pointer::{CursorImageAttributes, CursorImageStatus},
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::{EventLoop, LoopHandle, RegistrationToken},
        drm::control::{connector, crtc, Device as ControlDevice, Mode as DrmMode, ModeTypeFlags},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::backend::GlobalId,
    },
    utils::{DeviceFd, Point, Scale, Transform},
    wayland::{compositor::with_states, shell::wlr_layer::Layer},
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

const SUPPORTED_FORMATS: &[Fourcc] = &[
    Fourcc::Abgr2101010,
    Fourcc::Argb2101010,
    Fourcc::Abgr8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Xrgb8888,
];

type GbmDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, Option<u64>, DrmDeviceFd>;

struct DrmOutputSurface {
    connector: connector::Handle,
    output: Output,
    global_id: GlobalId,
    compositor: GbmDrmCompositor,
    presented_lock: Option<u64>,
    blur: BlurPipeline,
    waiting_for_vblank: bool,
    pending_redraw: bool,
}

struct GpuDevice {
    render_node: Option<DrmNode>,
    path: PathBuf,
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    renderer: GlesRenderer,
    cursors: crate::cursor::Cursors,
    surfaces: HashMap<crtc::Handle, DrmOutputSurface>,
    registration_token: RegistrationToken,
}

struct DrmInner {
    session: LibSeatSession,
    libinput: Libinput,
    loop_handle: LoopHandle<'static, Unity>,
    primary_gpu_path: Option<PathBuf>,
    dmabuf_initialized: bool,
    gpus: HashMap<DrmNode, GpuDevice>,
    gpu_order: Vec<DrmNode>,
}

/// Hardware DRM/KMS + GBM + udev + libinput + libseat backend for `unity-wayland`.
pub struct DrmBackend {
    inner: Rc<RefCell<DrmInner>>,
}

impl DrmBackend {
    /// Initializes libseat, libinput, udev GPU discovery, DRM/KMS connectors, and
    /// EGL/GLES rendering on the active seat.
    pub fn new(event_loop: &mut EventLoop<'static, Unity>, state: &mut Unity) -> AppResult<Self> {
        let (session, session_notifier) = LibSeatSession::new()?;
        let seat_name = session.seat();

        let udev_backend = UdevBackend::new(&seat_name)?;
        let primary_gpu_path = primary_gpu(&seat_name).ok().flatten();

        let mut libinput_context = Libinput::new_with_udev::<
            LibinputSessionInterface<LibSeatSession>,
        >(session.clone().into());
        libinput_context
            .udev_assign_seat(&seat_name)
            .map_err(|()| format!("Failed to assign libinput seat '{seat_name}'"))?;
        let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

        let initial_devices: Vec<(DrmNode, PathBuf)> = udev_backend
            .device_list()
            .filter_map(|(dev_id, path)| {
                DrmNode::from_dev_id(dev_id)
                    .ok()
                    .map(|node| (node, path.to_path_buf()))
            })
            .collect();

        let inner = Rc::new(RefCell::new(DrmInner {
            session,
            libinput: libinput_context,
            loop_handle: event_loop.handle(),
            primary_gpu_path: primary_gpu_path.clone(),
            dmabuf_initialized: false,
            gpus: HashMap::new(),
            gpu_order: Vec::new(),
        }));

        // Initialize primary boot GPU first so DMA-BUF formats and output layout start on it.
        let mut ordered_devices = initial_devices;
        if let Some(ref primary) = primary_gpu_path {
            ordered_devices.sort_by_key(|(_, path)| if path == primary { 0u8 } else { 1u8 });
        }
        for (node, path) in ordered_devices {
            if let Err(err) = DrmInner::on_device_added(&inner, node, &path, state) {
                eprintln!("Skipping DRM device {}: {err}", path.display());
            }
        }

        // Session pause/activate (VT switching & sleep/resume) via libseat.
        let inner_session = Rc::clone(&inner);
        event_loop.handle().insert_source(
            session_notifier,
            move |event, _, state| match event {
                SessionEvent::PauseSession => {
                    inner_session.borrow_mut().on_pause();
                }
                SessionEvent::ActivateSession => {
                    DrmInner::on_activate(&inner_session, state);
                }
            },
        )?;

        // GPU & monitor hotplug via udev.
        let inner_udev = Rc::clone(&inner);
        event_loop
            .handle()
            .insert_source(udev_backend, move |event, _, state| match event {
                UdevEvent::Added { device_id, path } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        if let Err(err) = DrmInner::on_device_added(&inner_udev, node, &path, state)
                        {
                            eprintln!("Failed to add DRM device {}: {err}", path.display());
                        }
                    }
                }
                UdevEvent::Changed { device_id } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        DrmInner::on_device_changed(&inner_udev, node, state);
                    }
                }
                UdevEvent::Removed { device_id } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        DrmInner::on_device_removed(&inner_udev, node, state);
                    }
                }
            })?;

        // Hardware keyboard, pointer, touch, and gesture input via libinput.
        let inner_input = Rc::clone(&inner);
        event_loop
            .handle()
            .insert_source(libinput_backend, move |event, _, state| {
                if let InputEvent::Keyboard { ref event } = event {
                    if event.state() == KeyState::Pressed {
                        if let Some(vt) = vt_switch_target(state, event.key_code()) {
                            let mut guard = inner_input.borrow_mut();
                            if let Err(err) = guard.session.change_vt(vt) {
                                eprintln!("Failed to switch to VT {vt}: {err}");
                            }
                            return;
                        }
                    }
                }
                state.process_input_event(event);
            })?;

        Ok(Self { inner })
    }

    /// Renders and queues frames across all active DRM/KMS outputs.
    /// Returns `true` if any output had visible content or submitted a frame.
    pub fn draw(&mut self, state: &mut Unity) -> AppResult<bool> {
        let mut inner = self.inner.borrow_mut();
        if !inner.session.is_active() {
            return Ok(false);
        }

        let mut any_visible = false;
        let gpu_nodes = inner.gpu_order.clone();

        for node in gpu_nodes {
            let Some(gpu) = inner.gpus.get_mut(&node) else {
                continue;
            };
            if !gpu.drm.is_active() {
                continue;
            }

            // Finalize any pending DMA-BUF imports against this GPU's GLES renderer.
            for (dmabuf, notifier) in state.pending_dmabufs.drain(..) {
                if gpu.renderer.import_dmabuf(&dmabuf, None).is_ok() {
                    let _ = notifier.successful::<Unity>();
                } else {
                    notifier.failed();
                }
            }

            for surface in gpu.surfaces.values_mut() {
                if surface.waiting_for_vblank {
                    surface.pending_redraw = true;
                    continue;
                }

                let output = &surface.output;
                let Some(output_geo) = state.space.output_geometry(output) else {
                    continue;
                };
                if output_geo.size.w <= 0 || output_geo.size.h <= 0 {
                    continue;
                }

                let scale = Scale::from(output.current_scale().fractional_scale());
                let (elements, clear_color, output_visible) = build_output_elements(
                    &mut gpu.renderer,
                    &mut surface.blur,
                    &mut gpu.cursors,
                    state,
                    output,
                    output_geo.loc,
                    output_geo.size,
                    scale,
                );
                any_visible |= output_visible;

                // Force a fresh scanout for this lock even if the old frame was black.
                if state.pending_lock.is_some() && surface.presented_lock != Some(state.lock_generation) {
                    surface.compositor.reset_buffer_ages();
                }
                match surface
                    .compositor
                    .render_frame::<GlesRenderer, UnityRenderElement>(
                        &mut gpu.renderer,
                        &elements,
                        clear_color,
                        FrameFlags::DEFAULT,
                    ) {
                    Ok(frame_result) => {
                        let is_empty = frame_result.is_empty;
                        if frame_result.needs_sync() {
                            if let PrimaryPlaneElement::Swapchain(ref elem) =
                                frame_result.primary_element
                            {
                                let _ = elem.sync.wait();
                            }
                        }
                        drop(frame_result);

                        if !is_empty {
                            match surface.compositor.queue_frame(state.session_locked.then_some(state.lock_generation)) {
                                Ok(()) => {
                                    surface.waiting_for_vblank = true;
                                    any_visible = true;
                                }
                                Err(err) => {
                                    eprintln!(
                                        "DRM queue_frame failed on {}: {err}",
                                        surface.output.name()
                                    );
                                }
                            }
                        } else {
                            send_output_frames(state, output);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "DRM render_frame failed on {}: {err}",
                            surface.output.name()
                        );
                    }
                }
            }
        }

        inner.confirm_lock(state);
        Ok(any_visible)
    }
}

impl DrmInner {
    fn confirm_lock(&self, state: &mut Unity) {
        if state.pending_lock.is_none() || !self.session.is_active() { return; }
        let outputs = self.gpus.values().flat_map(|gpu| gpu.surfaces.values());
        if all_outputs_locked(state.lock_generation, outputs.map(|s| s.presented_lock)) {
            if let Some(lock) = state.pending_lock.take() {
                lock.lock();
                state.emit_ipc_event("session_locked", None);
            }
        }
    }

    fn on_pause(&mut self) {
        self.libinput.suspend();
        for gpu in self.gpus.values_mut() {
            gpu.drm.pause();
            for surface in gpu.surfaces.values_mut() {
                surface.presented_lock = None;
                surface.waiting_for_vblank = false;
                surface.pending_redraw = false;
            }
        }
    }

    fn on_activate(inner: &Rc<RefCell<Self>>, state: &mut Unity) {
        let mut nodes = Vec::new();
        {
            let mut guard = inner.borrow_mut();
            if guard.libinput.resume().is_err() {
                eprintln!("Failed to resume libinput after VT switch");
            }
            for (&node, gpu) in guard.gpus.iter_mut() {
                if let Err(err) = gpu.drm.activate(true) {
                    eprintln!("Failed to reactivate DRM device {node:?}: {err}");
                    continue;
                }
                for surface in gpu.surfaces.values_mut() {
                    if let Err(err) = surface.compositor.reset_state() {
                        eprintln!(
                            "Failed to reset DRM compositor state on {}: {err}",
                            surface.output.name()
                        );
                    }
                    surface.compositor.reset_buffers();
                    surface.waiting_for_vblank = false;
                    surface.pending_redraw = false;
                }
                nodes.push(node);
            }
        }
        // Re-scan connectors in case displays changed while the VT was inactive.
        for node in nodes {
            let mut guard = inner.borrow_mut();
            guard.scan_connectors(node, state);
        }
        inner.borrow().relayout_outputs(state);
        state.dirty = true;
    }

    fn on_device_added(
        inner: &Rc<RefCell<Self>>,
        node: DrmNode,
        path: &Path,
        state: &mut Unity,
    ) -> AppResult<()> {
        if node.ty() != NodeType::Primary {
            return Ok(());
        }

        let (fd, loop_handle, should_init_dmabuf) = {
            let mut guard = inner.borrow_mut();
            if guard.gpus.contains_key(&node) {
                return Ok(());
            }
            let fd = guard.session.open(
                path,
                OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
            )?;
            let is_primary = guard.primary_gpu_path.as_ref().is_none_or(|p| p == path);
            (
                fd,
                guard.loop_handle.clone(),
                !guard.dmabuf_initialized && is_primary,
            )
        };

        let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let (drm, drm_notifier) = DrmDevice::new(drm_fd.clone(), true)?;
        let gbm = GbmDevice::new(drm_fd)?;
        // SAFETY: `gbm` owns a valid DRM device fd for the lifetime of `EGLDisplay`.
        let egl_display = unsafe { EGLDisplay::new(gbm.clone())? };
        let egl_context = EGLContext::new(&egl_display)?;
        // SAFETY: `egl_context` is newly created and not active on another thread.
        let renderer = unsafe { GlesRenderer::new(egl_context)? };

        let render_node = node
            .node_with_type(NodeType::Render)
            .and_then(Result::ok)
            .or(Some(node));

        if should_init_dmabuf || !inner.borrow().dmabuf_initialized {
            let dmabuf_formats = renderer.dmabuf_formats();
            if dmabuf_formats.iter().next().is_some() {
                state
                    .dmabuf_state
                    .create_global::<Unity>(&state.display_handle, dmabuf_formats);
                inner.borrow_mut().dmabuf_initialized = true;
            }
        }

        let inner_vblank = Rc::clone(inner);
        let registration_token =
            loop_handle.insert_source(drm_notifier, move |event, metadata, state| match event {
                DrmEvent::VBlank(crtc) => {
                    inner_vblank
                        .borrow_mut()
                        .on_vblank(node, crtc, *metadata, state);
                }
                DrmEvent::Error(err) => {
                    eprintln!("DRM device {node:?} event error: {err}");
                }
            })?;

        let gpu = GpuDevice {
            render_node,
            path: path.to_path_buf(),
            drm,
            gbm,
            renderer,
            cursors: crate::cursor::Cursors::new(),
            surfaces: HashMap::new(),
            registration_token,
        };

        {
            let mut guard = inner.borrow_mut();
            guard.gpus.insert(node, gpu);
            if !guard.gpu_order.contains(&node) {
                if guard.primary_gpu_path.as_deref() == Some(path) {
                    guard.gpu_order.insert(0, node);
                } else {
                    guard.gpu_order.push(node);
                }
            }
            guard.scan_connectors(node, state);
            guard.relayout_outputs(state);
        }

        state.dirty = true;
        Ok(())
    }

    fn on_device_changed(inner: &Rc<RefCell<Self>>, node: DrmNode, state: &mut Unity) {
        let mut guard = inner.borrow_mut();
        if !guard.gpus.contains_key(&node) {
            return;
        }
        guard.scan_connectors(node, state);
        guard.relayout_outputs(state);
        state.dirty = true;
    }

    fn on_device_removed(inner: &Rc<RefCell<Self>>, node: DrmNode, state: &mut Unity) {
        let mut guard = inner.borrow_mut();
        guard.gpu_order.retain(|&n| n != node);
        if let Some(gpu) = guard.gpus.remove(&node) {
            guard.loop_handle.remove(gpu.registration_token);
            for surface in gpu.surfaces.into_values() {
                state.lock_surfaces.remove(&surface.output);
                state.space.unmap_output(&surface.output);
                state
                    .display_handle
                    .remove_global::<Unity>(surface.global_id);
            }
            guard.relayout_outputs(state);
            state.dirty = true;
        }
    }

    fn on_vblank(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        _metadata: Option<DrmEventMetadata>,
        state: &mut Unity,
    ) {
        let Some(gpu) = self.gpus.get_mut(&node) else {
            return;
        };
        let Some(surface) = gpu.surfaces.get_mut(&crtc) else {
            return;
        };

        match surface.compositor.frame_submitted() {
            Ok(Some(generation)) => surface.presented_lock = generation,
            Ok(None) => return,
            Err(err) => {
                surface.presented_lock = None;
                surface.pending_redraw = true;
                eprintln!("DRM frame_submitted failed on {}: {err}", surface.output.name());
            }
        }
        surface.waiting_for_vblank = false;
        send_output_frames(state, &surface.output);

        if surface.pending_redraw {
            surface.pending_redraw = false;
            state.dirty = true;
        }
        self.confirm_lock(state);
    }

    fn scan_connectors(&mut self, node: DrmNode, state: &mut Unity) {
        let Some(gpu) = self.gpus.get_mut(&node) else {
            return;
        };
        if !gpu.drm.is_active() {
            return;
        }
        let Ok(resources) = gpu.drm.resource_handles() else {
            return;
        };

        let mut connected_handles = HashSet::new();
        let mut connected_infos = Vec::new();
        for &conn_handle in resources.connectors() {
            let Ok(info) = gpu.drm.get_connector(conn_handle, false) else {
                continue;
            };
            if info.state() == connector::State::Connected {
                connected_handles.insert(conn_handle);
                connected_infos.push((conn_handle, info));
            }
        }

        // Remove outputs whose connectors were disconnected.
        let disconnected_crtcs: Vec<crtc::Handle> = gpu
            .surfaces
            .iter()
            .filter(|(_, s)| !connected_handles.contains(&s.connector))
            .map(|(&crtc, _)| crtc)
            .collect();
        for crtc in disconnected_crtcs {
            if let Some(surface) = gpu.surfaces.remove(&crtc) {
                state.lock_surfaces.remove(&surface.output);
                state.space.unmap_output(&surface.output);
                state
                    .display_handle
                    .remove_global::<Unity>(surface.global_id);
            }
        }

        let mut used_crtcs: HashSet<crtc::Handle> = gpu.surfaces.keys().copied().collect();
        let active_connectors: HashSet<connector::Handle> =
            gpu.surfaces.values().map(|s| s.connector).collect();

        // Attach newly connected connectors.
        for (conn_handle, conn_info) in connected_infos {
            if active_connectors.contains(&conn_handle) {
                continue;
            }
            let Some(drm_mode) = select_preferred_mode(&conn_info) else {
                continue;
            };
            let Some(crtc) = select_crtc(&gpu.drm, &resources, &conn_info, &used_crtcs) else {
                eprintln!(
                    "No free CRTC available for connector {}-{} on {}",
                    conn_info.interface().as_str(),
                    conn_info.interface_id(),
                    gpu.path.display()
                );
                continue;
            };

            let name = format!(
                "{}-{}",
                conn_info.interface().as_str(),
                conn_info.interface_id()
            );
            let (phys_w, phys_h) = conn_info.size().unwrap_or((0, 0));
            let output = Output::new(
                name.clone(),
                PhysicalProperties {
                    size: (phys_w as i32, phys_h as i32).into(),
                    subpixel: Subpixel::from(conn_info.subpixel()),
                    make: "DRM".into(),
                    model: name.clone(),
                },
            );
            let global_id = output.create_global::<Unity>(&state.display_handle);

            for &mode in conn_info.modes() {
                output.add_mode(OutputMode::from(mode));
            }
            let wl_mode = OutputMode::from(drm_mode);
            output.change_current_state(
                Some(wl_mode),
                Some(Transform::Normal),
                Some(OutputScale::Integer(1)),
                Some((0, 0).into()),
            );
            output.set_preferred(wl_mode);

            let drm_surface = match gpu.drm.create_surface(crtc, drm_mode, &[conn_handle]) {
                Ok(surf) => surf,
                Err(err) => {
                    eprintln!("Failed to create DRM surface for {name}: {err}");
                    state.display_handle.remove_global::<Unity>(global_id);
                    continue;
                }
            };

            let allocator = GbmAllocator::new(
                gpu.gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            );
            let exporter = GbmFramebufferExporter::new(gpu.gbm.clone(), gpu.render_node);
            let renderer_formats = gpu.renderer.egl_context().dmabuf_render_formats().clone();
            let cursor_size = gpu.drm.cursor_size();

            let compositor = match DrmCompositor::new(
                &output,
                drm_surface,
                None,
                allocator,
                exporter,
                SUPPORTED_FORMATS.iter().copied(),
                renderer_formats,
                cursor_size,
                Some(gpu.gbm.clone()),
            ) {
                Ok(comp) => comp,
                Err(err) => {
                    eprintln!("Failed to create DrmCompositor for {name}: {err}");
                    state.display_handle.remove_global::<Unity>(global_id);
                    continue;
                }
            };

            used_crtcs.insert(crtc);
            gpu.surfaces.insert(
                crtc,
                DrmOutputSurface {
                    connector: conn_handle,
                    output,
                    global_id,
                    compositor,
                    presented_lock: None,
                    blur: BlurPipeline::new(),
                    waiting_for_vblank: false,
                    pending_redraw: false,
                },
            );
        }
    }

    /// Places all connected outputs left-to-right horizontally in the compositor Space.
    fn relayout_outputs(&self, state: &mut Unity) {
        let mut x = 0i32;
        for node in &self.gpu_order {
            let Some(gpu) = self.gpus.get(node) else {
                continue;
            };
            let mut outputs: Vec<&Output> = gpu.surfaces.values().map(|s| &s.output).collect();
            outputs.sort_by_key(|o| o.name());

            for output in outputs {
                let width = output
                    .current_mode()
                    .map(|m| {
                        let logical_w =
                            (m.size.w as f64 / output.current_scale().fractional_scale()).round();
                        logical_w.max(1.0) as i32
                    })
                    .unwrap_or(0);
                output.change_current_state(None, None, None, Some((x, 0).into()));
                state.space.map_output(output, (x, 0));
                layer_map_for_output(output).arrange();
                x += width;
            }
        }
        if let Some((pos, _)) = state.clamp_pointer(state.pointer_location) {
            state.pointer_location = pos;
        }
        state.emit_ipc_event("workarea_changed", None);
    }
}

fn select_preferred_mode(info: &connector::Info) -> Option<DrmMode> {
    info.modes()
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or_else(|| info.modes().first())
        .copied()
}

fn select_crtc(
    drm: &DrmDevice,
    resources: &smithay::reexports::drm::control::ResourceHandles,
    conn_info: &connector::Info,
    used_crtcs: &HashSet<crtc::Handle>,
) -> Option<crtc::Handle> {
    if let Some(enc_handle) = conn_info.current_encoder() {
        if let Ok(enc_info) = drm.get_encoder(enc_handle) {
            if let Some(crtc) = enc_info.crtc() {
                if !used_crtcs.contains(&crtc) {
                    return Some(crtc);
                }
            }
        }
    }

    for &enc_handle in conn_info.encoders() {
        let Ok(enc_info) = drm.get_encoder(enc_handle) else {
            continue;
        };
        for crtc in resources.filter_crtcs(enc_info.possible_crtcs()) {
            if !used_crtcs.contains(&crtc) {
                return Some(crtc);
            }
        }
    }
    None
}

/// Checks whether a pressed key corresponds to `Ctrl+Alt+F1..F12` for VT switching.
fn vt_switch_target(state: &Unity, keycode: Keycode) -> Option<i32> {
    let keyboard = state.seat.get_keyboard()?;
    let mods = keyboard.modifier_state();
    if !(mods.ctrl && mods.alt) {
        return None;
    }
    // Linux evdev F1..=F10 (59..=68) -> XKB 67..=76; F11..=F12 (87..=88) -> XKB 95..=96.
    match keycode.raw() {
        67..=76 => Some((keycode.raw() - 66) as i32),
        95 => Some(11),
        96 => Some(12),
        _ => None,
    }
}

fn build_output_elements(
    renderer: &mut GlesRenderer,
    blur: &mut BlurPipeline,
    cursors: &mut crate::cursor::Cursors,
    state: &mut Unity,
    output: &Output,
    output_loc: Point<i32, smithay::utils::Logical>,
    output_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    scale: Scale<f64>,
) -> (Vec<UnityRenderElement>, [f32; 4], bool) {
    let mut cursor_elements: Vec<UnityRenderElement> = Vec::new();
    if let CursorImageStatus::Surface(ref surface) = state.cursor_status {
        let hotspot = with_states(surface, |states| {
            states
                .data_map
                .get::<std::sync::Mutex<CursorImageAttributes>>()
                .and_then(|m| m.lock().ok())
                .map(|a| a.hotspot)
                .unwrap_or_default()
        });
        let cursor_pos = (state.pointer_location - output_loc.to_f64() - hotspot.to_f64())
            .to_physical_precise_round(scale);
        let surface_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = render_elements_from_surface_tree(
            renderer,
            surface,
            cursor_pos,
            scale,
            1.0,
            Kind::Cursor,
        );
        cursor_elements.extend(surface_elements.into_iter().map(UnityRenderElement::from));
    } else if let CursorImageStatus::Named(icon) = state.cursor_status {
        let cursor = cursors.get(icon);
        let loc = (state.pointer_location - output_loc.to_f64() - cursor.hotspot).to_physical(scale);
        if let Ok(element) = MemoryRenderBufferRenderElement::from_buffer(
            renderer, loc, &cursor.buffer, None, None, None, Kind::Cursor,
        ) {
            cursor_elements.push(UnityRenderElement::from(element));
        }
    }

    if state.session_locked {
        // ext-session-lock-v1 security guarantee: never expose desktop windows while locked.
        let mut elements = cursor_elements;
        let mut visible = false;
        if let Some(lock_surface) = state.lock_surfaces.get(output) {
            visible = true;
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
        return (elements, [0.0, 0.0, 0.0, 1.0], visible);
    }

    let mut desktop_elements: Vec<UnityRenderElement> = Vec::new();
    let mut visible = false;

    {
        let layer_map = layer_map_for_output(output);
        for layer_kind in [Layer::Overlay, Layer::Top] {
            for layer in layer_map.layers_on(layer_kind).rev() {
                if let Some(geo) = layer_map.layer_geometry(layer) {
                    visible |= geo.size.w > 0;
                    let loc = geo.loc.to_physical_precise_round(scale);
                    desktop_elements.extend(layer.render_elements(renderer, loc, scale, 1.0));
                }
            }
        }
    }

    if state.ssd_enabled && state.overview.is_some() {
        visible = true;
        desktop_elements.extend(overview::render_overview(renderer, state, scale));
    } else {
        let hovered = state
            .decoration_under(state.pointer_location)
            .map(|(w, hit)| (crate::window_ext::window_id(&w), hit));
        for window in state.space.elements().rev() {
            if Unity::is_shell_window(window) {
                continue;
            }
            let win_loc = state.space.element_location(window).unwrap_or_default();
            let rel_loc = win_loc - output_loc;
            let render_loc = (rel_loc - window.geometry().loc).to_physical_precise_round(scale);
            visible |= window.geometry().size.w > 0;
            desktop_elements.extend(window.render_elements(renderer, render_loc, scale, 1.0));
            if state.ssd_enabled {
                for deco in decorations::render_window_decorations(
                    renderer,
                    window,
                    rel_loc,
                    scale,
                    state,
                    hovered,
                ) {
                    desktop_elements.push(UnityRenderElement::from(deco));
                }
            }
        }
    }

    {
        let layer_map = layer_map_for_output(output);
        for layer_kind in [Layer::Bottom, Layer::Background] {
            for layer in layer_map.layers_on(layer_kind).rev() {
                if let Some(geo) = layer_map.layer_geometry(layer) {
                    visible |= geo.size.w > 0;
                    let loc = geo.loc.to_physical_precise_round(scale);
                    desktop_elements.extend(layer.render_elements(renderer, loc, scale, 1.0));
                }
            }
        }
    }

    let wp_buf = state
        .shell
        .as_mut()
        .map(|sh| sh.wallpaper_buffer(output_size).clone())
        .or_else(|| state.wallpaper.clone());
    if let Some(buffer) = wp_buf {
        if let Ok(bg) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            (0.0, 0.0),
            &buffer,
            None,
            None,
            Some(output_size),
            Kind::Unspecified,
        ) {
            desktop_elements.push(UnityRenderElement::from(bg));
            visible = true;
        }
    }

    let phys_size = output_size.to_physical_precise_round(scale);
    let mut elements = cursor_elements;

    if state.ssd_enabled && state.shell.is_some() {
        let snapshots = state.shell_window_snapshots();
        let spread_active = matches!(
            state.overview,
            Some(overview::OverviewState {
                kind: overview::OverviewKind::Spread { .. },
                ..
            })
        );
        let expo_active = matches!(
            state.overview,
            Some(overview::OverviewState {
                kind: overview::OverviewKind::Expo,
                ..
            })
        );
        if let Some(ref mut shell) = state.shell {
            let layers = shell.render_layer_pairs(
                output_size,
                &snapshots,
                state.workspace,
                spread_active,
                expo_active,
            );
            let blurred_tex = crate::blur::capture_size(phys_size, scale, &layers).and_then(|capture| {
                blur.blur_elements_scaled(
                    renderer, capture, scale, &desktop_elements,
                    [0.18, 0.04, 0.14, 1.0], crate::blur::DEFAULT_BLUR_PASSES,
                ).map(|texture| (texture, capture))
            });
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
                    visible = true;
                }
                if needs_blur {
                    if let Some((ref btex, capture)) = blurred_tex {
                        if let Some(blur_elem) = blur.region_element(btex, capture, rect, scale) {
                            elements.push(UnityRenderElement::from(blur_elem));
                        }
                    }
                }
            }
        }
    }

    elements.extend(desktop_elements);

    let clear_color = if state.ssd_enabled {
        [0.18, 0.04, 0.14, 1.0] // Unity Aubergine desktop backdrop
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };

    (elements, clear_color, visible)
}

fn send_output_frames(state: &Unity, output: &Output) {
    let elapsed = state.start_time.elapsed();
    if state.session_locked {
        if let Some(lock_surface) = state.lock_surfaces.get(output) {
            smithay::desktop::utils::send_frames_surface_tree(
                lock_surface.wl_surface(),
                output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
    } else {
        for window in state.space.elements() {
            window.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
        for layer in layer_map_for_output(output).layers() {
            layer.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }
}

// Only a completed page flip counts. A desktop frame still in flight, a new
// connector, or a frame from a previous lock must never satisfy this barrier.
fn all_outputs_locked(generation: u64, mut presented: impl Iterator<Item = Option<u64>>) -> bool {
    presented.next() == Some(Some(generation)) && presented.all(|v| v == Some(generation))
}

#[test]
fn lock_waits_for_every_output_in_the_current_generation() {
    assert!(!all_outputs_locked(2, [].into_iter()));
    assert!(!all_outputs_locked(2, [Some(2), None].into_iter()));
    assert!(!all_outputs_locked(2, [Some(1), Some(2)].into_iter()));
    assert!(all_outputs_locked(2, [Some(2), Some(2)].into_iter()));
    assert!(all_outputs_locked(2, [Some(2)].into_iter()));
}
