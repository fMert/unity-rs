// SPDX-License-Identifier: GPL-3.0-or-later
//! Wayland protocol handler delegations (seat, selections, decorations, layer-shell,
//! fractional scale, viewporter, activation, cursor shape, and XWayland bridge).

pub mod appmenu;
mod compositor;
mod protocols;
mod xdg_shell;
mod xwayland;

use crate::{window_ext, Unity};
use smithay::{
    delegate_cursor_shape, delegate_data_device, delegate_fractional_scale, delegate_layer_shell,
    delegate_output, delegate_pointer_constraints, delegate_primary_selection,
    delegate_relative_pointer, delegate_seat, delegate_viewporter, delegate_xdg_activation,
    delegate_xdg_decoration,
    desktop::{layer_map_for_output, LayerSurface as DesktopLayerSurface, PopupKind},
    input::{
        pointer::{CursorImageStatus, PointerHandle},
        Seat, SeatHandler, SeatState,
    },
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        wayland_server::{
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        compositor::with_states,
        fractional_scale::{with_fractional_scale, FractionalScaleHandler},
        output::OutputHandler,
        pointer_constraints::{with_pointer_constraint, PointerConstraintsHandler},
        selection::{
            data_device::{
                set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                ServerDndGrabHandler,
            },
            primary_selection::{
                set_primary_focus, PrimarySelectionHandler, PrimarySelectionState,
            },
            SelectionHandler, SelectionSource, SelectionTarget,
        },
        shell::{
            wlr_layer::{Layer, LayerSurface, WlrLayerShellHandler, WlrLayerShellState},
            xdg::{
                decoration::XdgDecorationHandler, PopupSurface, ToplevelSurface,
            },
        },
        tablet_manager::TabletSeatHandler,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
    },
    xwayland::xwm::XwmId,
};
use std::os::fd::OwnedFd;

//
// Wl Seat
//

impl SeatHandler for Unity {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Unity> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.cursor_dirty = true;
        self.dirty = true;
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        set_primary_focus(dh, seat, client);
    }
}

delegate_seat!(Unity);

//
// Selections (Clipboard + Primary Selection + XWayland Bridge)
//

impl SelectionHandler for Unity {
    type SelectionUserData = XwmId;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if let Some(xwm) = self.xwm.as_mut() {
            let mime_types = source.map(|s| s.mime_types());
            let _ = xwm.new_selection(ty, mime_types);
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        _user_data: &Self::SelectionUserData,
    ) {
        let loop_handle = self.loop_handle.clone();
        if let Some(xwm) = self.xwm.as_mut() {
            let _ = xwm.send_selection(ty, mime_type, fd, loop_handle);
        }
    }
}

impl DataDeviceHandler for Unity {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Unity {}
impl ServerDndGrabHandler for Unity {}
delegate_data_device!(Unity);

impl PrimarySelectionHandler for Unity {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}
delegate_primary_selection!(Unity);

//
// XDG Decoration (SSD vs CSD negotiation — preserves Unity 7 no-double-titlebar rule)
//

impl XdgDecorationHandler for Unity {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        let mode = if self.ssd_enabled {
            DecorationMode::ServerSide
        } else {
            DecorationMode::ClientSide
        };
        let win = self.find_window_by_surface(toplevel.wl_surface());
        if let Some(win) = win {
            window_ext::window_set_prefers_ssd(&win, mode == DecorationMode::ServerSide);
        }
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        toplevel.send_pending_configure();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        let chosen = if self.ssd_enabled {
            mode
        } else {
            DecorationMode::ClientSide
        };
        let win = self.find_window_by_surface(toplevel.wl_surface());
        if let Some(win) = win {
            window_ext::window_set_prefers_ssd(&win, chosen == DecorationMode::ServerSide);
        }
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(chosen);
        });
        toplevel.send_pending_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        let mode = if self.ssd_enabled {
            DecorationMode::ServerSide
        } else {
            DecorationMode::ClientSide
        };
        let win = self.find_window_by_surface(toplevel.wl_surface());
        if let Some(win) = win {
            window_ext::window_set_prefers_ssd(&win, mode == DecorationMode::ServerSide);
        }
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        toplevel.send_pending_configure();
    }
}
delegate_xdg_decoration!(Unity);

//
// WLR Layer Shell (native Wayland panels, launchers, overlays, lockscreens)
//

impl WlrLayerShellHandler for Unity {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = output
            .as_ref()
            .and_then(smithay::output::Output::from_resource)
            .or_else(|| self.space.outputs().next().cloned());
        if let Some(output) = output {
            let mut map = layer_map_for_output(&output);
            let _ = map.map_layer(&DesktopLayerSurface::new(surface, namespace));
            map.arrange();
            self.dirty = true;
            drop(map);
            self.emit_ipc_event("workarea_changed", None);
        }
    }

    fn new_popup(&mut self, _parent: LayerSurface, popup: PopupSurface) {
        let _ = self.popups.track_popup(PopupKind::Xdg(popup));
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        let found = self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned()?;
            Some((o.clone(), layer))
        });
        if let Some((output, layer)) = found {
            let mut map = layer_map_for_output(&output);
            map.unmap_layer(&layer);
            map.arrange();
            drop(map);
            self.dirty = true;
            self.emit_ipc_event("workarea_changed", None);
        }
    }
}
delegate_layer_shell!(Unity);

//
// Output, Viewporter, Fractional Scale, XDG Activation, Cursor Shape
//

impl OutputHandler for Unity {}
delegate_output!(Unity);

delegate_viewporter!(Unity);

impl FractionalScaleHandler for Unity {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self
            .space
            .outputs()
            .next()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0);
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(scale);
            });
        });
    }
}
delegate_fractional_scale!(Unity);

impl XdgActivationHandler for Unity {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if token_data.timestamp.elapsed().as_secs() < 10 {
            let win = self.find_window_by_surface(&surface);
            if let Some(win) = win {
                let serial = SERIAL_COUNTER.next_serial();
                self.focus_window(Some(win), serial);
            }
        }
    }
}
delegate_xdg_activation!(Unity);

impl TabletSeatHandler for Unity {}
delegate_cursor_shape!(Unity);

delegate_relative_pointer!(Unity);

impl PointerConstraintsHandler for Unity {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer
            .current_focus()
            .as_ref()
            .is_some_and(|f| f == surface)
        {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active())
        }) {
            if let Some(win) = self.find_window_by_surface(surface) {
                if let Some(loc) = self.space.element_location(&win) {
                    self.pointer_location = loc.to_f64() + location;
                }
            }
        }
    }
}
delegate_pointer_constraints!(Unity);
