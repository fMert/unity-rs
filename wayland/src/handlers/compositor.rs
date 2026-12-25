// SPDX-License-Identifier: GPL-3.0-or-later
//! Compositor and SHM buffer handlers (Wayland + XWayland + Layer Shell safe).

use crate::{grabs::resize_grab, state::ClientState, window_ext, Unity};
use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_shm,
    desktop::layer_map_for_output,
    reexports::wayland_server::{
        protocol::{wl_buffer, wl_surface::WlSurface},
        Client,
    },
    utils::SERIAL_COUNTER,
    wayland::{
        buffer::BufferHandler,
        compositor::{
            get_parent, is_sync_subsurface, with_states, CompositorClientState, CompositorHandler,
            CompositorState,
        },
        fractional_scale::with_fractional_scale,
        shell::wlr_layer::LayerSurfaceData,
        shm::{ShmHandler, ShmState},
    },
    xwayland::XWaylandClientData,
};

use super::xdg_shell;

impl CompositorHandler for Unity {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(xwayland_data) = client.get_data::<XWaylandClientData>() {
            return &xwayland_data.compositor_state;
        }
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.lock_surfaces.retain(|_, lock| lock.wl_surface() != surface);
        self.idle_inhibitors.retain(|s| s != surface);
        self.idle_notifier_state.set_is_inhibited(!self.idle_inhibitors.is_empty());
        self.dirty = true;
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.dirty = true;
        on_commit_buffer_handler::<Self>(surface);
        let mut resized = None;
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            let window = self
                .space
                .elements()
                .find(|w| window_ext::window_matches_surface(w, &root))
                .cloned();
            if let Some(window) = window {
                if !Self::is_shell_window(&window) { self.backdrop_dirty = true; }
                let old_size = window.geometry().size;
                window.on_commit();
                if window.geometry().size != old_size {
                    resized = Some(window.clone());
                }
                let needs_focus = !Self::is_shell_window(&window) && !window_ext::window_is_override_redirect(&window)
                    && window.geometry().size.w > 0
                    && self
                        .seat
                        .get_keyboard()
                        .is_some_and(|kb| kb.current_focus().is_none());
                if needs_focus {
                    let serial = SERIAL_COUNTER.next_serial();
                    self.focus_window(Some(window), serial);
                }
            }
        }

        // Handle layer-shell initial configure and rearrangement.
        let mut layer_arranged = false;
        if let Some(output) = self.space.outputs().next().cloned() {
            let mut map = layer_map_for_output(&output);
            if let Some(layer) = map.layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL).cloned() {
                let initial_configure_sent = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<LayerSurfaceData>()
                        .is_some_and(|d| d.lock().unwrap().initial_configure_sent)
                });
                if !initial_configure_sent {
                    layer.layer_surface().send_configure();
                }
                layer_arranged = map.arrange();
            }
            drop(map);
        }
        if layer_arranged {
            self.emit_ipc_event("workarea_changed", None);
        }

        // Keep fractional scale updated on committed surfaces.
        if let Some(output) = self.space.outputs().next() {
            let scale = output.current_scale().fractional_scale();
            with_states(surface, |states| {
                with_fractional_scale(states, |fs| {
                    fs.set_preferred_scale(scale);
                });
            });
        }

        xdg_shell::handle_commit(&mut self.popups, &self.space, surface);
        resize_grab::handle_commit(&mut self.space, surface);
        if let Some(window) = resized {
            self.emit_ipc_event("geometry_changed", Some(&window));
        }
    }
}

impl BufferHandler for Unity {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Unity {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

delegate_compositor!(Unity);
delegate_shm!(Unity);
