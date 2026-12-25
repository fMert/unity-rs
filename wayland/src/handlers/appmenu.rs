// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Wayland Global Menu protocol (`org_kde_kwin_appmenu_manager` v2).
//!
//! Allows native Wayland apps (Qt5/Qt6, KDE, Electron, Chromium, GTK appmenu)
//! to advertise their `com.canonical.dbusmenu` D-Bus `(service_name, object_path)`
//! per `wl_surface`, which `unity-wayland` forwards over `$UNITY_WAYLAND_IPC`
//! to Unity 7's `WaylandAppMenuBridge` and Top Panel Global Menu.

use crate::{window_ext, Unity};
use smithay::reexports::wayland_server::{
    protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch,
    New,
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

impl Dispatch<OrgKdeKwinAppmenu, WlSurface> for Unity {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &OrgKdeKwinAppmenu,
        request: org_kde_kwin_appmenu::Request,
        surface: &WlSurface,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            org_kde_kwin_appmenu::Request::SetAddress {
                service_name,
                object_path,
            } => {
                let win = state.find_window_by_surface(surface);
                if let Some(win) = win {
                    window_ext::window_set_appmenu(&win, service_name, object_path);
                    state.emit_ipc_event("window_updated", Some(&win));
                }
            }
            org_kde_kwin_appmenu::Request::Release => {
                let win = state.find_window_by_surface(surface);
                if let Some(win) = win {
                    window_ext::window_set_appmenu(&win, String::new(), String::new());
                    state.emit_ipc_event("window_updated", Some(&win));
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &OrgKdeKwinAppmenu,
        surface: &WlSurface,
    ) {
        let win = state.find_window_by_surface(surface);
        if let Some(win) = win {
            window_ext::window_set_appmenu(&win, String::new(), String::new());
            state.emit_ipc_event("window_updated", Some(&win));
        }
    }
}
