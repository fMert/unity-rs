// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Wayland Global Menu protocol (`org_kde_kwin_appmenu_manager` v2).
//!
//! Allows native Wayland apps (Qt5/Qt6, KDE, Electron, Chromium, GTK appmenu)
//! to advertise their `com.canonical.dbusmenu` D-Bus `(service_name, object_path)`
//! per `wl_surface`, which `unity-wayland` forwards over `$UNITY_WAYLAND_IPC`
//! to Unity 7's `WaylandAppMenuBridge` and Top Panel Global Menu.

use crate::{window_ext, Unity};
use smithay::reexports::wayland_server::{
    protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use wayland_protocols_plasma::appmenu::server::{
    org_kde_kwin_appmenu::{self, OrgKdeKwinAppmenu},
    org_kde_kwin_appmenu_manager::{self, OrgKdeKwinAppmenuManager},
};

pub struct AppMenuManagerState;

impl AppMenuManagerState {
    pub fn init(dh: &DisplayHandle) {
        dh.create_global::<Unity, OrgKdeKwinAppmenuManager, ()>(2, ());
    }
}

impl GlobalDispatch<OrgKdeKwinAppmenuManager, ()> for Unity {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<OrgKdeKwinAppmenuManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<OrgKdeKwinAppmenuManager, ()> for Unity {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &OrgKdeKwinAppmenuManager,
        request: org_kde_kwin_appmenu_manager::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let org_kde_kwin_appmenu_manager::Request::Create { id, surface } = request {
            data_init.init(id, surface);
        }
    }
}

// Qt can advertise the menu before creating an xdg_toplevel. Keep the
// address on the wl_surface and ignore destruction of a superseded object.
#[derive(Default)]
struct Address {
    owner: Option<smithay::reexports::wayland_server::backend::ObjectId>,
    service: String,
    path: String,
}

fn with_address<T>(surface: &WlSurface, f: impl FnOnce(&mut Address) -> T) -> T {
    use std::sync::Mutex;
    smithay::wayland::compositor::with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(Mutex::<Address>::default);
        let mut current = states.data_map.get::<Mutex<Address>>().unwrap().lock().unwrap();
        f(&mut current)
    })
}

pub fn apply_address(surface: &WlSurface, window: &smithay::desktop::Window) {
    with_address(surface, |address| {
        window_ext::window_set_appmenu(window, address.service.clone(), address.path.clone());
    });
}

fn notify(state: &mut Unity, surface: &WlSurface) {
    let win = state
        .all_windows()
        .find(|w| window_ext::window_matches_surface(w, surface))
        .cloned();
    if let Some(win) = win {
        apply_address(surface, &win);
        state.emit_ipc_event("window_updated", Some(&win));
    }
}

impl Dispatch<OrgKdeKwinAppmenu, WlSurface> for Unity {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &OrgKdeKwinAppmenu,
        request: org_kde_kwin_appmenu::Request,
        surface: &WlSurface,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let org_kde_kwin_appmenu::Request::SetAddress {
            service_name,
            object_path,
        } = request
        {
            with_address(surface, |address| {
                address.owner = Some(resource.id());
                address.service = service_name;
                address.path = object_path;
            });
            notify(state, surface);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        resource: &OrgKdeKwinAppmenu,
        surface: &WlSurface,
    ) {
        if surface.is_alive()
            && with_address(surface, |address| {
                if address.owner != Some(resource.id()) {
                    return false;
                }
                *address = Address::default();
                true
            })
        {
            notify(state, surface);
        }
    }
}
