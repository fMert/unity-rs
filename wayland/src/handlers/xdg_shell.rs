// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from Smithay Smallvil (LICENSE.smithay) with full xdg_toplevel lifecycle
// (maximize, unmaximize, fullscreen, minimize, destroy) and panic-free surface lookup.

use crate::{
    grabs::{MoveSurfaceGrab, ResizeSurfaceGrab},
    window_ext, Unity,
};
use smithay::{
    delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, get_popup_toplevel_coords, PopupKind, PopupManager, Space, Window,
    },
    input::{
        pointer::{Focus, GrabStartData as PointerGrabStartData},
        Seat,
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            protocol::{wl_output::WlOutput, wl_seat, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::{Rectangle, Serial, SERIAL_COUNTER},
    wayland::{
        compositor::with_states,
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData,
        },
    },
};

impl XdgShellHandler for Unity {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface);
        let _ = window_ext::window_id(&window);
        window_ext::window_set_workspace(&window, self.workspace);
        // Place at work area origin (right beside Unity Launcher and below Unity Panel
        // when set_workarea is active; (0, 0) for rootful Xwayland & --test).
        let loc = self.work_area().loc;
        self.space.map_element(window.clone(), loc, false);
        let serial = SERIAL_COUNTER.next_serial();
        self.focus_window(Some(window.clone()), serial);
        self.track_foreign_toplevel(&window);
        self.emit_ipc_event("window_mapped", Some(&window));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let wl = surface.wl_surface();
        let win = self.find_window_by_surface(wl);
        if let Some(win) = win {
            self.space.unmap_elem(&win);
            self.untrack_foreign_toplevel(&win);
            self.emit_ipc_event("window_unmapped", Some(&win));
            self.refocus_top_window();
            self.dirty = true;
        }
        self.minimized_windows
            .retain(|w| !window_ext::window_matches_surface(w, wl));
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            let geometry = positioner.get_geometry();
            state.geometry = geometry;
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let win = self.find_window_by_surface(surface.wl_surface());
        if let Some(win) = win {
            self.maximize_window(&win);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let win = self.find_window_by_surface(surface.wl_surface());
        if let Some(win) = win {
            self.unmaximize_window(&win);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        let win = self.find_window_by_surface(surface.wl_surface());
        if let Some(win) = win {
            self.fullscreen_window(&win);
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let win = self.find_window_by_surface(surface.wl_surface());
        if let Some(win) = win {
            self.unfullscreen_window(&win);
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        let win = self.find_window_by_surface(surface.wl_surface());
        if let Some(win) = win {
            self.minimize_window(&win);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let wl_surface = surface.wl_surface();

        if let Some(start_data) = check_grab(&seat, wl_surface, serial) {
            let Some(pointer) = seat.get_pointer() else {
                return;
            };
            let Some(window) = self
                .space
                .elements()
                .find(|w| window_ext::window_matches_surface(w, wl_surface))
                .cloned()
            else {
                return;
            };
            let Some(initial_window_location) = self.space.element_location(&window) else {
                return;
            };

            let grab = MoveSurfaceGrab {
                start_data,
                window,
                initial_window_location,
            };

            pointer.set_grab(self, grab, serial, Focus::Clear);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let wl_surface = surface.wl_surface();

        if let Some(start_data) = check_grab(&seat, wl_surface, serial) {
            let Some(pointer) = seat.get_pointer() else {
                return;
            };
            let Some(window) = self
                .space
                .elements()
                .find(|w| window_ext::window_matches_surface(w, wl_surface))
                .cloned()
            else {
                return;
            };
            let Some(initial_window_location) = self.space.element_location(&window) else {
                return;
            };
            let initial_window_size = window.geometry().size;

            let grab = ResizeSurfaceGrab::start(
                start_data,
                window,
                edges.into(),
                Rectangle::new(initial_window_location, initial_window_size),
            );

            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Resizing);
                state.size = Some(initial_window_size);
            });
            surface.send_pending_configure();

            pointer.set_grab(self, grab, serial, Focus::Clear);
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let popup = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root, popup, &seat, serial) else {
            return;
        };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial)
                    || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, smithay::desktop::PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(
                self,
                smithay::desktop::PopupPointerGrab::new(&grab),
                serial,
                Focus::Keep,
            );
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let win = self.find_window_by_surface(surface.wl_surface());
        if let Some(win) = win {
            self.track_foreign_toplevel(&win);
            self.emit_ipc_event("window_updated", Some(&win));
            self.dirty = true;
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        let win = self.find_window_by_surface(surface.wl_surface());
        if let Some(win) = win {
            self.track_foreign_toplevel(&win);
            self.emit_ipc_event("window_updated", Some(&win));
        }
    }
}

delegate_xdg_shell!(Unity);

fn check_grab(
    seat: &Seat<Unity>,
    surface: &WlSurface,
    serial: Serial,
) -> Option<PointerGrabStartData<Unity>> {
    let pointer = seat.get_pointer()?;
    if !pointer.has_grab(serial) {
        return None;
    }
    let start_data = pointer.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;
    if !focus.id().same_client_as(&surface.id()) {
        return None;
    }
    Some(start_data)
}

/// Should be called on `WlSurface::commit`.
pub fn handle_commit(popups: &mut PopupManager, space: &Space<Window>, surface: &WlSurface) {
    if let Some(window) = space
        .elements()
        .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
        .cloned()
    {
        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .is_some_and(|d| d.lock().unwrap().initial_configure_sent)
        });

        if !initial_configure_sent {
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_configure();
            }
        }
    }

    popups.commit(surface);
    if let Some(popup) = popups.find_popup(surface) {
        if let PopupKind::Xdg(ref xdg) = popup {
            if !xdg.is_initial_configure_sent() {
                let _ = xdg.send_configure();
            }
        }
    }
}

impl Unity {
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| window_ext::window_matches_surface(w, &root))
        else {
            return;
        };
        let Some(output) = self.space.outputs().next() else {
            return;
        };
        let Some(output_geo) = self.space.output_geometry(output) else {
            return;
        };
        let Some(window_geo) = self.space.element_geometry(window) else {
            return;
        };

        let mut target = output_geo;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= window_geo.loc;

        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}
