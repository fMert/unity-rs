// SPDX-License-Identifier: GPL-3.0-or-later
//! Core compositor state and Unity 7 window management operations.

use crate::{
    ipc::IpcServer,
    window_ext::{self, TileZone},
};
use smithay::{
    desktop::{layer_map_for_output, PopupManager, Space, Window, WindowSurfaceType},
    input::{
        keyboard::XkbConfig,
        pointer::CursorImageStatus,
        Seat, SeatState,
    },
    reexports::{
        calloop::{generic::Generic, EventLoop, Interest, LoopHandle, Mode, PostAction},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle,
        },
    },
    utils::{Logical, Point, Rectangle, Serial, SERIAL_COUNTER},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        fractional_scale::FractionalScaleManagerState,
        output::OutputManagerState,
        selection::{
            data_device::DataDeviceState,
            primary_selection::PrimarySelectionState,
        },
        shell::{
            wlr_layer::{Layer, WlrLayerShellState},
            xdg::{decoration::XdgDecorationState, XdgShellState},
        },
        shm::ShmState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Surface, X11Wm},
};
use std::{env, ffi::OsString, sync::Arc};

pub struct Unity {
    pub dirty: bool,
    pub quit: bool,
    pub start_time: std::time::Instant,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Unity>,

    pub space: Space<Window>,

    // Smithay protocol states
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Unity>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub viewporter_state: ViewporterState,
    pub fractional_scale_state: FractionalScaleManagerState,
    pub xdg_activation_state: XdgActivationState,
    pub cursor_shape_state: CursorShapeManagerState,
    pub xwayland_shell_state: XWaylandShellState,
    pub popups: PopupManager,

    pub seat: Seat<Self>,

    // Rootless XWayland WM (active in --session mode)
    pub xwm: Option<X11Wm>,
    pub xwayland_display: Option<u32>,

    // Pointer & cursor tracking
    pub cursor_status: CursorImageStatus,
    pub cursor_dirty: bool,
    pub pointer_location: Point<f64, Logical>,

    // Unity 7 WM state
    pub work_area_override: Option<Rectangle<i32, Logical>>,
    pub minimized_windows: Vec<Window>,
    pub show_desktop: bool,
    pub show_desktop_windows: Vec<Window>,
    pub ipc: Option<IpcServer>,
    pub handle_shortcuts: bool,
}

impl Unity {
    pub fn new(
        event_loop: &mut EventLoop<'static, Unity>,
        display: Display<Self>,
        test_mode: bool,
        handle_shortcuts: bool,
    ) -> crate::Result<Self> {
        let start_time = std::time::Instant::now();
        let dh = display.handle();
        let loop_handle = event_loop.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&dh);
        let xdg_activation_state = XdgActivationState::new::<Self>(&dh);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&dh);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&dh);
        let popups = PopupManager::default();

        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "unity-seat0");
        Self::init_keyboard(&mut seat, test_mode)?;
        seat.add_pointer();

        let space = Space::default();
        let socket_name = Self::init_wayland_listener(display, event_loop)?;
        let ipc = IpcServer::bind(event_loop).ok();

        Ok(Self {
            dirty: true,
            quit: false,
            start_time,
            display_handle: dh,
            loop_handle,

            space,
            socket_name,

            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            viewporter_state,
            fractional_scale_state,
            xdg_activation_state,
            cursor_shape_state,
            xwayland_shell_state,
            popups,
            seat,

            xwm: None,
            xwayland_display: None,

            cursor_status: CursorImageStatus::default_named(),
            cursor_dirty: false,
            pointer_location: Point::default(),

            work_area_override: None,
            minimized_windows: Vec::new(),
            show_desktop: false,
            show_desktop_windows: Vec::new(),
            ipc,
            handle_shortcuts,
        })
    }

    fn init_keyboard(seat: &mut Seat<Self>, test_mode: bool) -> crate::Result {
        if !test_mode {
            let rules = env::var("XKB_DEFAULT_RULES").unwrap_or_default();
            let model = env::var("XKB_DEFAULT_MODEL").unwrap_or_default();
            let layout = env::var("XKB_DEFAULT_LAYOUT").unwrap_or_default();
            let variant = env::var("XKB_DEFAULT_VARIANT").unwrap_or_default();
            let options = env::var("XKB_DEFAULT_OPTIONS").ok().filter(|s| !s.is_empty());
            if !rules.is_empty()
                || !model.is_empty()
                || !layout.is_empty()
                || !variant.is_empty()
                || options.is_some()
            {
                let xkb = XkbConfig {
                    rules: &rules,
                    model: &model,
                    layout: &layout,
                    variant: &variant,
                    options,
                };
                if seat.add_keyboard(xkb, 200, 25).is_ok() {
                    return Ok(());
                }
            }
        }
        seat.add_keyboard(XkbConfig::default(), 200, 25)?;
        Ok(())
    }

    fn init_wayland_listener(
        display: Display<Unity>,
        event_loop: &mut EventLoop<'static, Unity>,
    ) -> crate::Result<OsString> {
        let listener =
            ListeningSocketSource::with_name(&format!("unity-wayland-{}", std::process::id()))?;
        let socket_name = listener.socket_name().to_os_string();
        let handle = event_loop.handle();
        handle.insert_source(listener, |stream, _, state| {
            if let Err(error) = state
                .display_handle
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                eprintln!("Cannot accept Wayland client: {error}");
            }
        })?;
        handle.insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // SAFETY: dispatch does not move or drop the registered display.
                unsafe {
                    display.get_mut().dispatch_clients(state)?;
                }
                Ok(PostAction::Continue)
            },
        )?;
        Ok(socket_name)
    }

    pub fn output_geometry(&self) -> Rectangle<i32, Logical> {
        self.space
            .outputs()
            .next()
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1280, 800).into()))
    }

    /// Returns the usable desktop work area (excluding Unity panel/launcher layer zones
    /// or an explicit IPC work area override).
    pub fn work_area(&self) -> Rectangle<i32, Logical> {
        if let Some(override_rect) = self.work_area_override {
            return override_rect;
        }
        if let Some(output) = self.space.outputs().next() {
            let zone = layer_map_for_output(output).non_exclusive_zone();
            if zone.size.w > 0 && zone.size.h > 0 {
                return zone;
            }
        }
        self.output_geometry()
    }

    pub fn find_window_by_id(&self, id: u64) -> Option<Window> {
        self.space
            .elements()
            .find(|w| window_ext::window_id(w) == id)
            .cloned()
    }

    pub fn find_window_by_surface(&self, surface: &WlSurface) -> Option<Window> {
        self.space
            .elements()
            .find(|w| window_ext::window_matches_surface(w, surface))
            .cloned()
    }

    pub fn find_window_by_x11(&self, x11: &X11Surface) -> Option<Window> {
        self.space
            .elements()
            .find(|w| w.x11_surface() == Some(x11))
            .cloned()
    }

    pub fn focused_window(&self) -> Option<Window> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        self.space
            .elements()
            .find(|w| window_ext::window_matches_surface(w, &focus))
            .cloned()
    }

    /// Focus, activate, and raise `target` (or clear focus if `None`), keeping
    /// activation states synchronized across all Wayland and XWayland windows.
    pub fn focus_window(&mut self, target: Option<Window>, serial: Serial) {
        let target_id = target.as_ref().map(window_ext::window_id);
        let mut raised_x11 = None;
        if let Some(ref win) = target {
            if !window_ext::window_is_override_redirect(win) {
                self.space.raise_element(win, true);
                if let Some(x11) = win.x11_surface() {
                    raised_x11 = Some(x11.clone());
                }
            }
        }
        if let (Some(xwm), Some(x11)) = (self.xwm.as_mut(), raised_x11) {
            let _ = xwm.raise_window(&x11);
        }
        for win in self.space.elements() {
            if window_ext::window_is_override_redirect(win) {
                continue;
            }
            let active = target_id == Some(window_ext::window_id(win));
            win.set_activated(active);
            window_ext::window_send_pending_configure(win);
        }
        let surface = target.as_ref().and_then(window_ext::window_wl_surface);
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, surface, serial);
        }
        self.dirty = true;
        self.emit_ipc_event("focus_changed", target.as_ref());
    }

    pub fn refocus_top_window(&mut self) {
        let top = self
            .space
            .elements()
            .rev()
            .find(|w| !window_ext::window_is_override_redirect(w))
            .cloned();
        let serial = SERIAL_COUNTER.next_serial();
        self.focus_window(top, serial);
    }

    pub fn maximize_window(&mut self, window: &Window) {
        if window_ext::window_is_maximized(window) {
            return;
        }
        if window_ext::window_saved_geometry(window).is_none() {
            let loc = self.space.element_location(window).unwrap_or_default();
            let size = window.geometry().size;
            if size.w > 0 && size.h > 0 {
                window_ext::window_set_saved_geometry(window, Some(Rectangle::new(loc, size)));
            }
        }
        let target = self.work_area();
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Maximized);
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.size = Some(target.size);
            });
            toplevel.send_pending_configure();
        } else if let Some(x11) = window.x11_surface() {
            let _ = x11.set_maximized(true);
            let _ = x11.configure(target);
        }
        self.space.map_element(window.clone(), target.loc, false);
        self.dirty = true;
        self.emit_ipc_event("window_updated", Some(window));
    }

    pub fn unmaximize_window(&mut self, window: &Window) {
        let saved = window_ext::window_saved_geometry(window);
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.size = saved.map(|r| r.size);
            });
            toplevel.send_pending_configure();
        } else if let Some(x11) = window.x11_surface() {
            let _ = x11.set_maximized(false);
            if let Some(rect) = saved {
                let _ = x11.configure(rect);
            }
        }
        if let Some(rect) = saved {
            self.space.map_element(window.clone(), rect.loc, false);
            window_ext::window_set_saved_geometry(window, None);
        }
        self.dirty = true;
        self.emit_ipc_event("window_updated", Some(window));
    }

    pub fn fullscreen_window(&mut self, window: &Window) {
        if window_ext::window_is_fullscreen(window) {
            return;
        }
        if window_ext::window_saved_geometry(window).is_none() {
            let loc = self.space.element_location(window).unwrap_or_default();
            let size = window.geometry().size;
            if size.w > 0 && size.h > 0 {
                window_ext::window_set_saved_geometry(window, Some(Rectangle::new(loc, size)));
            }
        }
        let target = self.output_geometry();
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.size = Some(target.size);
            });
            toplevel.send_pending_configure();
        } else if let Some(x11) = window.x11_surface() {
            let _ = x11.set_fullscreen(true);
            let _ = x11.configure(target);
        }
        self.space.map_element(window.clone(), target.loc, true);
        self.dirty = true;
        self.emit_ipc_event("window_updated", Some(window));
    }

    pub fn unfullscreen_window(&mut self, window: &Window) {
        let target = if window_ext::window_is_maximized(window) {
            Some(self.work_area())
        } else {
            window_ext::window_saved_geometry(window)
        };
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.size = target.map(|r| r.size);
            });
            toplevel.send_pending_configure();
        } else if let Some(x11) = window.x11_surface() {
            let _ = x11.set_fullscreen(false);
            if let Some(rect) = target {
                let _ = x11.configure(rect);
            }
        }
        if let Some(rect) = target {
            self.space.map_element(window.clone(), rect.loc, false);
            if !window_ext::window_is_maximized(window) {
                window_ext::window_set_saved_geometry(window, None);
            }
        }
        self.dirty = true;
        self.emit_ipc_event("window_updated", Some(window));
    }

    pub fn minimize_window(&mut self, window: &Window) {
        if window_ext::window_is_minimized(window) {
            return;
        }
        if let Some(loc) = self.space.element_location(window) {
            let size = window.geometry().size;
            if window_ext::window_saved_geometry(window).is_none() && size.w > 0 && size.h > 0 {
                window_ext::window_set_saved_geometry(window, Some(Rectangle::new(loc, size)));
            }
        }
        window_ext::window_set_minimized_flag(window, true);
        self.space.unmap_elem(window);
        self.minimized_windows.push(window.clone());
        self.emit_ipc_event("window_updated", Some(window));
        self.refocus_top_window();
        self.dirty = true;
    }

    pub fn unminimize_window(&mut self, id: u64) -> bool {
        let Some(pos) = self
            .minimized_windows
            .iter()
            .position(|w| window_ext::window_id(w) == id)
        else {
            return false;
        };
        let window = self.minimized_windows.remove(pos);
        window_ext::window_set_minimized_flag(&window, false);
        let loc = window_ext::window_saved_geometry(&window)
            .map(|r| r.loc)
            .unwrap_or_else(|| self.work_area().loc);
        self.space.map_element(window.clone(), loc, true);
        let serial = SERIAL_COUNTER.next_serial();
        self.focus_window(Some(window.clone()), serial);
        self.emit_ipc_event("window_updated", Some(&window));
        self.dirty = true;
        true
    }

    pub fn move_resize_window(&mut self, window: &Window, rect: Rectangle<i32, Logical>) {
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.size = Some((rect.size.w.max(1), rect.size.h.max(1)).into());
            });
            toplevel.send_pending_configure();
        } else if let Some(x11) = window.x11_surface() {
            let _ = x11.set_maximized(false);
            let _ = x11.set_fullscreen(false);
            let _ = x11.configure(rect);
        }
        self.space.map_element(window.clone(), rect.loc, false);
        self.dirty = true;
        self.emit_ipc_event("geometry_changed", Some(window));
    }

    pub fn tile_window(&mut self, window: &Window, zone: TileZone) {
        if window_ext::window_saved_geometry(window).is_none() {
            let loc = self.space.element_location(window).unwrap_or_default();
            let size = window.geometry().size;
            if size.w > 0 && size.h > 0 {
                window_ext::window_set_saved_geometry(window, Some(Rectangle::new(loc, size)));
            }
        }
        let rect = window_ext::tile_rect(self.work_area(), zone);
        self.move_resize_window(window, rect);
    }

    pub fn close_window(&mut self, window: &Window) {
        window_ext::window_send_close(window);
        self.dirty = true;
    }

    pub fn cycle_focus(&mut self, reverse: bool) {
        let windows: Vec<Window> = self
            .space
            .elements()
            .filter(|w| !window_ext::window_is_override_redirect(w))
            .cloned()
            .collect();
        if windows.len() < 2 {
            return;
        }
        let target = if reverse {
            // Second-from-top or wrap
            windows.get(windows.len() - 2).cloned()
        } else {
            // Bottom-most brought to top (MRU cycle)
            windows.first().cloned()
        };
        if let Some(win) = target {
            let serial = SERIAL_COUNTER.next_serial();
            self.focus_window(Some(win), serial);
        }
    }

    pub fn toggle_show_desktop(&mut self) {
        if !self.show_desktop {
            let windows: Vec<Window> = self
                .space
                .elements()
                .filter(|w| !window_ext::window_is_override_redirect(w))
                .cloned()
                .collect();
            self.show_desktop_windows = windows.clone();
            for w in &windows {
                self.minimize_window(w);
            }
            self.show_desktop = true;
        } else {
            let restore = std::mem::take(&mut self.show_desktop_windows);
            for w in restore {
                let id = window_ext::window_id(&w);
                self.unminimize_window(id);
            }
            self.show_desktop = false;
        }
        self.emit_ipc_event("show_desktop_changed", None);
        self.dirty = true;
    }

    /// Hit-test across Overlay/Top layers -> Space windows -> Bottom/Background layers.
    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.outputs().next();
        if let Some(output) = output {
            let output_geo = self.space.output_geometry(output).unwrap_or_default();
            let rel_pos = pos - output_geo.loc.to_f64();
            let map = layer_map_for_output(output);
            for layer in [Layer::Overlay, Layer::Top] {
                if let Some(surface) = map.layer_under(layer, rel_pos) {
                    if let Some(layer_geo) = map.layer_geometry(surface) {
                        if let Some((s, p)) = surface.surface_under(
                            rel_pos - layer_geo.loc.to_f64(),
                            WindowSurfaceType::ALL,
                        ) {
                            return Some((s, (p + layer_geo.loc + output_geo.loc).to_f64()));
                        }
                    }
                }
            }
        }
        if let Some(hit) = self
            .space
            .element_under(pos)
            .and_then(|(window, location)| {
                window
                    .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + location).to_f64()))
            })
        {
            return Some(hit);
        }
        if let Some(output) = output {
            let output_geo = self.space.output_geometry(output).unwrap_or_default();
            let rel_pos = pos - output_geo.loc.to_f64();
            let map = layer_map_for_output(output);
            for layer in [Layer::Bottom, Layer::Background] {
                if let Some(surface) = map.layer_under(layer, rel_pos) {
                    if let Some(layer_geo) = map.layer_geometry(surface) {
                        if let Some((s, p)) = surface.surface_under(
                            rel_pos - layer_geo.loc.to_f64(),
                            WindowSurfaceType::ALL,
                        ) {
                            return Some((s, (p + layer_geo.loc + output_geo.loc).to_f64()));
                        }
                    }
                }
            }
        }
        None
    }
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
