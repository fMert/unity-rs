// SPDX-License-Identifier: GPL-3.0-or-later
//! Core compositor state and Unity 7 window management operations.

use crate::{
    ipc::IpcServer,
    window_ext::{self, TileZone},
};
use smithay::{
    backend::allocator::dmabuf::Dmabuf,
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
        alpha_modifier::AlphaModifierState,
        compositor::{CompositorClientState, CompositorState},
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufState, ImportNotifier},
        foreign_toplevel_list::{ForeignToplevelHandle, ForeignToplevelListState},
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        idle_notify::IdleNotifierState,
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
        },
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        selection::{
            data_device::DataDeviceState,
            primary_selection::PrimarySelectionState,
            wlr_data_control::DataControlState,
        },
        session_lock::{LockSurface, SessionLockManagerState},
        shell::{
            wlr_layer::{Layer, WlrLayerShellState},
            xdg::{decoration::XdgDecorationState, XdgShellState},
        },
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        text_input::TextInputManagerState,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xdg_foreign::XdgForeignState,
        xdg_toplevel_icon::XdgToplevelIconManager,
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Surface, X11Wm},
};
use std::{collections::HashMap, env, ffi::OsString, path::PathBuf, sync::Arc, time::Instant};

pub const WORKSPACE_COLS: u8 = 2;
pub const WORKSPACE_ROWS: u8 = 2;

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
    pub data_control_state: DataControlState,
    pub viewporter_state: ViewporterState,
    pub fractional_scale_state: FractionalScaleManagerState,
    pub xdg_activation_state: XdgActivationState,
    pub cursor_shape_state: CursorShapeManagerState,
    pub relative_pointer_state: RelativePointerManagerState,
    pub pointer_constraints_state: PointerConstraintsState,
    pub pointer_gestures_state: PointerGesturesState,
    pub dmabuf_state: DmabufState,
    pub single_pixel_buffer_state: SinglePixelBufferState,
    pub alpha_modifier_state: AlphaModifierState,
    pub content_type_state: ContentTypeState,
    pub presentation_state: PresentationState,
    pub foreign_toplevel_list_state: ForeignToplevelListState,
    pub idle_notifier_state: IdleNotifierState<Self>,
    pub idle_inhibit_state: IdleInhibitManagerState,
    pub session_lock_state: SessionLockManagerState,
    pub text_input_state: TextInputManagerState,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub xwayland_keyboard_grab_state: XWaylandKeyboardGrabState,
    pub xdg_foreign_state: XdgForeignState,
    pub xdg_toplevel_icon_state: XdgToplevelIconManager,
    pub xwayland_shell_state: XWaylandShellState,
    pub popups: PopupManager,

    pub seat: Seat<Self>,

    // Runtime modern desktop state
    pub pending_dmabufs: Vec<(Dmabuf, ImportNotifier)>,
    pub foreign_toplevels: HashMap<u64, ForeignToplevelHandle>,
    pub idle_inhibitors: Vec<WlSurface>,
    pub session_locked: bool,
    pub lock_surfaces: Vec<LockSurface>,
    pub shortcut_inhibitors: Vec<KeyboardShortcutsInhibitor>,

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
    pub workspace: (u8, u8),
    pub hidden_workspace_windows: Vec<(Window, Point<i32, Logical>)>,
    pub show_desktop: bool,
    pub show_desktop_windows: Vec<Window>,
    pub ipc: Option<IpcServer>,
    pub handle_shortcuts: bool,
    pub ssd_enabled: bool,
    pub shell_raised: bool,
    pub backdrop_path: PathBuf,
    pub backdrop_gen: u32,
    pub last_backdrop_export: Option<Instant>,
    pub last_titlebar_click: Option<(u64, Instant)>,
    pub super_pressed_alone: bool,
    pub alt_pressed_alone: bool,
    pub super_press_time: Option<Instant>,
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
        let data_control_state =
            DataControlState::new::<Self, _>(&dh, Some(&primary_selection_state), |_| true);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&dh);
        let xdg_activation_state = XdgActivationState::new::<Self>(&dh);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&dh);
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&dh);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&dh);
        let pointer_gestures_state = PointerGesturesState::new::<Self>(&dh);
        let dmabuf_state = DmabufState::new();
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&dh);
        let alpha_modifier_state = AlphaModifierState::new::<Self>(&dh);
        let content_type_state = ContentTypeState::new::<Self>(&dh);
        let presentation_state = PresentationState::new::<Self>(&dh, 1); // CLOCK_MONOTONIC
        let foreign_toplevel_list_state = ForeignToplevelListState::new::<Self>(&dh);
        let idle_notifier_state = IdleNotifierState::new(&dh, loop_handle.clone());
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&dh);
        let session_lock_state = SessionLockManagerState::new::<Self, _>(&dh, |_| true);
        let text_input_state = TextInputManagerState::new::<Self>(&dh);
        let keyboard_shortcuts_inhibit_state = KeyboardShortcutsInhibitState::new::<Self>(&dh);
        let xwayland_keyboard_grab_state = XWaylandKeyboardGrabState::new::<Self>(&dh);
        let xdg_foreign_state = XdgForeignState::new::<Self>(&dh);
        let xdg_toplevel_icon_state = XdgToplevelIconManager::new::<Self>(&dh);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&dh);
        crate::handlers::appmenu::AppMenuManagerState::init(&dh);
        let popups = PopupManager::default();

        let runtime_dir = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let backdrop_path =
            runtime_dir.join(format!("unity-wayland-backdrop-{}.rgba", std::process::id()));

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
            data_control_state,
            viewporter_state,
            fractional_scale_state,
            xdg_activation_state,
            cursor_shape_state,
            relative_pointer_state,
            pointer_constraints_state,
            pointer_gestures_state,
            dmabuf_state,
            single_pixel_buffer_state,
            alpha_modifier_state,
            content_type_state,
            presentation_state,
            foreign_toplevel_list_state,
            idle_notifier_state,
            idle_inhibit_state,
            session_lock_state,
            text_input_state,
            keyboard_shortcuts_inhibit_state,
            xwayland_keyboard_grab_state,
            xdg_foreign_state,
            xdg_toplevel_icon_state,
            xwayland_shell_state,
            popups,
            seat,

            pending_dmabufs: Vec::new(),
            foreign_toplevels: HashMap::new(),
            idle_inhibitors: Vec::new(),
            session_locked: false,
            lock_surfaces: Vec::new(),
            shortcut_inhibitors: Vec::new(),

            xwm: None,
            xwayland_display: None,

            cursor_status: CursorImageStatus::default_named(),
            cursor_dirty: false,
            pointer_location: Point::default(),

            work_area_override: None,
            minimized_windows: Vec::new(),
            workspace: (0, 0),
            hidden_workspace_windows: Vec::new(),
            show_desktop: false,
            show_desktop_windows: Vec::new(),
            ipc,
            handle_shortcuts,
            ssd_enabled: handle_shortcuts,
            shell_raised: false,
            backdrop_path,
            backdrop_gen: 0,
            last_backdrop_export: None,
            last_titlebar_click: None,
            super_pressed_alone: false,
            alt_pressed_alone: false,
            super_press_time: None,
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

    pub fn track_foreign_toplevel(&mut self, window: &Window) {
        if window_ext::window_is_override_redirect(window) {
            return;
        }
        let id = window_ext::window_id(window);
        let title = window_ext::window_title(window);
        let app_id = window_ext::window_app_id(window);
        if let Some(handle) = self.foreign_toplevels.get(&id) {
            handle.send_title(&title);
            handle.send_app_id(&app_id);
            handle.send_done();
        } else {
            let handle = self
                .foreign_toplevel_list_state
                .new_toplevel::<Self>(title, app_id);
            self.foreign_toplevels.insert(id, handle);
        }
    }

    pub fn untrack_foreign_toplevel(&mut self, window: &Window) {
        let id = window_ext::window_id(window);
        if let Some(handle) = self.foreign_toplevels.remove(&id) {
            self.foreign_toplevel_list_state.remove_toplevel(&handle);
        }
    }

    pub fn are_shortcuts_inhibited(&self) -> bool {
        let Some(focus) = self.seat.get_keyboard().and_then(|kb| kb.current_focus()) else {
            return false;
        };
        self.shortcut_inhibitors
            .iter()
            .any(|inh| inh.is_active() && inh.wl_surface() == &focus)
    }

    pub fn focused_window(&self) -> Option<Window> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        self.space
            .elements()
            .find(|w| window_ext::window_matches_surface(w, &focus))
            .cloned()
    }

    pub fn is_shell_window(window: &Window) -> bool {
        window_ext::window_app_id(window) == "unity-wayland-shell"
            || window_ext::window_title(window) == "unity-wayland-shell"
    }

    /// Raise the Unity 7 shell overlay (Dash/HUD/Shortcuts) above all windows, or lower it
    /// back beneath normal application windows while keeping Launcher & Panel visible.
    pub fn set_shell_raised(&mut self, raised: bool) {
        self.shell_raised = raised;
        let shell = self
            .space
            .elements()
            .find(|w| Self::is_shell_window(w))
            .cloned();
        let Some(shell) = shell else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        if raised {
            self.space.raise_element(&shell, true);
            if let Some(xwm) = self.xwm.as_mut() {
                if let Some(x11) = shell.x11_surface() {
                    let _ = xwm.raise_window(x11);
                }
            }
            let surface = window_ext::window_wl_surface(&shell);
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, surface, serial);
            }
        } else {
            // Keep shell at the bottom of the stack beneath normal windows.
            let loc = self.space.element_location(&shell).unwrap_or_default();
            let others: Vec<Window> = self
                .space
                .elements()
                .filter(|w| !Self::is_shell_window(w))
                .cloned()
                .collect();
            self.space.map_element(shell, loc, false);
            for other in others {
                self.space.raise_element(&other, false);
            }
            self.refocus_top_window();
        }
        self.dirty = true;
    }

    pub fn focus_window(&mut self, target: Option<Window>, serial: Serial) {
        let target_id = target.as_ref().map(window_ext::window_id);
        let mut raised_x11 = None;
        if let Some(ref win) = target {
            let is_shell = Self::is_shell_window(win);
            if !window_ext::window_is_override_redirect(win) && (!is_shell || self.shell_raised) {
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
            .find(|w| !window_ext::window_is_override_redirect(w) && !Self::is_shell_window(w))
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

    pub fn switch_workspace(&mut self, col: u8, row: u8) {
        let target = (
            col.min(WORKSPACE_COLS - 1),
            row.min(WORKSPACE_ROWS - 1),
        );
        if target == self.workspace {
            return;
        }
        // Hide current workspace windows.
        let current: Vec<(Window, Point<i32, Logical>)> = self
            .space
            .elements()
            .filter(|w| !window_ext::window_is_override_redirect(w))
            .map(|w| (w.clone(), self.space.element_location(w).unwrap_or_default()))
            .collect();
        for (win, loc) in current {
            self.space.unmap_elem(&win);
            self.hidden_workspace_windows.push((win, loc));
        }

        self.workspace = target;

        // Restore windows belonging to the target workspace.
        let mut remaining = Vec::new();
        for (win, loc) in std::mem::take(&mut self.hidden_workspace_windows) {
            if window_ext::window_workspace(&win) == target {
                self.space.map_element(win, loc, false);
            } else {
                remaining.push((win, loc));
            }
        }
        self.hidden_workspace_windows = remaining;

        self.refocus_top_window();
        self.emit_ipc_event("workspace_changed", None);
        self.dirty = true;
    }

    pub fn move_window_to_workspace(&mut self, window: &Window, col: u8, row: u8, follow: bool) {
        let target = (
            col.min(WORKSPACE_COLS - 1),
            row.min(WORKSPACE_ROWS - 1),
        );
        window_ext::window_set_workspace(window, target);
        if target != self.workspace {
            let loc = self.space.element_location(window).unwrap_or_default();
            self.space.unmap_elem(window);
            self.hidden_workspace_windows.push((window.clone(), loc));
            if follow {
                self.switch_workspace(target.0, target.1);
                let serial = SERIAL_COUNTER.next_serial();
                self.focus_window(Some(window.clone()), serial);
            } else {
                self.refocus_top_window();
            }
        }
        self.emit_ipc_event("window_updated", Some(window));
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

impl Drop for Unity {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.backdrop_path);
        let _ = std::fs::remove_file(self.backdrop_path.with_extension("rgba.tmp"));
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
