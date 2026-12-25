// SPDX-License-Identifier: GPL-3.0-or-later
//! Rootless XWayland window manager (`X11Wm`) integration for running X11 applications
//! side-by-side with native Wayland clients, including bidirectional clipboard/selection.

use crate::{
    grabs::{MoveSurfaceGrab, ResizeEdge, ResizeSurfaceGrab},
    window_ext, Unity,
};
use smithay::{
    delegate_xwayland_shell,
    desktop::Window,
    input::pointer::Focus,
    reexports::{
        wayland_server::protocol::wl_surface::WlSurface,
        x11rb::protocol::xproto::Window as X11Window,
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        selection::{
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata,
                request_primary_client_selection, set_primary_selection,
            },
            SelectionTarget,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge as X11ResizeEdge, WmWindowProperty, XwmId},
        X11Surface, X11Wm, XwmHandler,
    },
};
use std::os::fd::OwnedFd;

impl XWaylandShellHandler for Unity {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(
        &mut self,
        _xwm: XwmId,
        _wl_surface: WlSurface,
        surface: X11Surface,
    ) {
        self.dirty = true;
        let win = self.find_window_by_x11(&surface);
        if let Some(win) = win {
            self.emit_ipc_event("window_updated", Some(&win));
        }
    }
}

delegate_xwayland_shell!(Unity);

impl From<X11ResizeEdge> for ResizeEdge {
    fn from(edge: X11ResizeEdge) -> Self {
        match edge {
            X11ResizeEdge::Top => ResizeEdge::TOP,
            X11ResizeEdge::Bottom => ResizeEdge::BOTTOM,
            X11ResizeEdge::Left => ResizeEdge::LEFT,
            X11ResizeEdge::Right => ResizeEdge::RIGHT,
            X11ResizeEdge::TopLeft => ResizeEdge::TOP_LEFT,
            X11ResizeEdge::TopRight => ResizeEdge::TOP_RIGHT,
            X11ResizeEdge::BottomLeft => ResizeEdge::BOTTOM_LEFT,
            X11ResizeEdge::BottomRight => ResizeEdge::BOTTOM_RIGHT,
        }
    }
}

impl XwmHandler for Unity {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11Wm missing")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_mapped(true);
        let is_shell = window.class() == "unity-wayland-shell"
            || window.instance() == "unity-wayland-shell"
            || window.title() == "unity-wayland-shell";
        let (loc, rect) = if is_shell {
            let out = self.output_geometry();
            (out.loc, out)
        } else {
            let mut work_area = self.work_area();
            if self.ssd_enabled && !window.is_decorated() {
                work_area.loc.y += crate::decorations::TITLEBAR_HEIGHT;
                work_area.size.h = (work_area.size.h - crate::decorations::TITLEBAR_HEIGHT).max(1);
            }
            let mut geo = window.geometry();
            if geo.size.w <= 0 || geo.size.h <= 0 {
                geo.size = (
                    (work_area.size.w * 2 / 3).max(320),
                    (work_area.size.h * 2 / 3).max(240),
                )
                    .into();
            }
            let requested = if geo.loc.x != 0 || geo.loc.y != 0 {
                Some(geo.loc)
            } else {
                None
            };
            let loc = window_ext::clamp_initial_location(work_area, geo.size, requested);
            (loc, Rectangle::new(loc, geo.size))
        };
        let _ = window.configure(rect);

        let win = Window::new_x11_window(window);
        let _ = window_ext::window_id(&win);
        window_ext::window_set_workspace(&win, self.workspace);
        self.space.map_element(win.clone(), loc, !is_shell);
        if !is_shell {
            let serial = SERIAL_COUNTER.next_serial();
            self.focus_window(Some(win.clone()), serial);
            self.track_foreign_toplevel(&win);
        }
        self.emit_ipc_event("window_mapped", Some(&win));
        self.dirty = true;
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let loc = window.geometry().loc;
        let win = Window::new_x11_window(window);
        let _ = window_ext::window_id(&win);
        self.space.map_element(win, loc, false);
        self.dirty = true;
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let removed = self
            .space
            .elements()
            .find(|w| w.x11_surface() == Some(&window))
            .cloned();
        if let Some(win) = removed {
            self.space.unmap_elem(&win);
            if !window.is_override_redirect() {
                let _ = window.set_mapped(false);
                self.untrack_foreign_toplevel(&win);
                self.emit_ipc_event("window_unmapped", Some(&win));
                self.refocus_top_window();
            }
            self.dirty = true;
        }
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let removed = self
            .space
            .elements()
            .find(|w| w.x11_surface() == Some(&window))
            .cloned();
        if let Some(win) = removed {
            self.space.unmap_elem(&win);
            if !window.is_override_redirect() {
                self.untrack_foreign_toplevel(&win);
                self.emit_ipc_event("window_unmapped", Some(&win));
                self.refocus_top_window();
            }
            self.dirty = true;
        }
        self.minimized_windows
            .retain(|w| w.x11_surface() != Some(&window));
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let mut geo = window.geometry();
        if let Some(x) = x {
            geo.loc.x = x;
        }
        if let Some(y) = y {
            geo.loc.y = y;
        }
        if let Some(w) = w {
            geo.size.w = (w as i32).max(1);
        }
        if let Some(h) = h {
            geo.size.h = (h as i32).max(1);
        }
        let _ = window.configure(geo);
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.space.map_element(win.clone(), geo.loc, false);
            self.emit_ipc_event("geometry_changed", Some(&win));
        }
        self.dirty = true;
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<X11Window>,
    ) {
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.space.map_element(win.clone(), geometry.loc, false);
            if !window.is_override_redirect() {
                self.emit_ipc_event("geometry_changed", Some(&win));
            }
        }
        self.dirty = true;
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, _property: WmWindowProperty) {
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.track_foreign_toplevel(&win);
            self.emit_ipc_event("window_updated", Some(&win));
            self.dirty = true;
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.maximize_window(&win);
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.unmaximize_window(&win);
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.fullscreen_window(&win);
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.unfullscreen_window(&win);
        }
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let win = self.find_window_by_x11(&window);
        if let Some(win) = win {
            self.minimize_window(&win);
        }
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(win) = self
            .minimized_windows
            .iter()
            .find(|e| e.x11_surface() == Some(&window))
            .cloned()
        {
            let id = window_ext::window_id(&win);
            self.unminimize_window(id);
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        resize_edge: X11ResizeEdge,
    ) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let Some(start_data) = pointer.grab_start_data() else {
            return;
        };
        let Some(win) = self
            .space
            .elements()
            .find(|e| e.x11_surface() == Some(&window))
            .cloned()
        else {
            return;
        };
        let loc = self.space.element_location(&win).unwrap_or_default();
        let size = win.geometry().size;
        let grab = ResizeSurfaceGrab::start(
            start_data,
            win,
            resize_edge.into(),
            Rectangle::new(loc, size),
        );
        let serial = SERIAL_COUNTER.next_serial();
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let Some(start_data) = pointer.grab_start_data() else {
            return;
        };
        let Some(win) = self
            .space
            .elements()
            .find(|e| e.x11_surface() == Some(&window))
            .cloned()
        else {
            return;
        };
        let initial_window_location: Point<i32, Logical> =
            self.space.element_location(&win).unwrap_or_default();
        let grab = MoveSurfaceGrab {
            start_data,
            window: win,
            initial_window_location,
        };
        let serial = SERIAL_COUNTER.next_serial();
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    fn allow_selection_access(&mut self, xwm: XwmId, _selection: SelectionTarget) -> bool {
        self.seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .and_then(|surface| {
                self.space
                    .elements()
                    .find(|w| window_ext::window_matches_surface(w, &surface))
                    .and_then(|w| w.x11_surface().and_then(|x| x.xwm_id()))
            })
            == Some(xwm)
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        match selection {
            SelectionTarget::Clipboard => {
                let _ = request_data_device_client_selection(&self.seat, mime_type, fd);
            }
            SelectionTarget::Primary => {
                let _ = request_primary_client_selection(&self.seat, mime_type, fd);
            }
        }
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        match selection {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&self.display_handle, &self.seat, mime_types, xwm);
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, xwm);
            }
        }
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&self.seat).as_deref() == Some(&xwm) {
                    clear_data_device_selection(&self.display_handle, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(&self.seat).as_deref() == Some(&xwm) {
                    clear_primary_selection(&self.display_handle, &self.seat);
                }
            }
        }
    }
}
