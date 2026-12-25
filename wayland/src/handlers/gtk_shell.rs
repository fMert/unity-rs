// SPDX-License-Identifier: GPL-3.0-or-later
//! `gtk_shell1` / `gtk_surface1` Wayland protocol support for native GTK 3 apps.
//!
//! Advertising `GLOBAL_APP_MENU | GLOBAL_MENU_BAR` causes GDK's Wayland backend to
//! report `gtk-shell-shows-menubar = TRUE` and `gtk-shell-shows-app-menu = TRUE` so
//! GTK 3 applications hide their redundant in-window menubar and let Unity 7's top
//! panel display the Global Menu cleanly.

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    unused_imports,
    unused_unsafe,
    unused_variables,
    clippy::all
)]
pub mod protocol {
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::backend as wayland_backend;
    use smithay::reexports::wayland_server::protocol::*;

    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/gtk-shell.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/gtk-shell.xml");
}

use crate::{window_ext, Unity};
use protocol::{
    gtk_shell1::{self, GtkShell1},
    gtk_surface1::{self, GtkSurface1},
};
use smithay::{
    reexports::wayland_server::{
        protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle,
        GlobalDispatch, New, WEnum,
    },
    utils::SERIAL_COUNTER,
};

pub struct GtkShellState;

impl GtkShellState {
    pub fn init(dh: &DisplayHandle) {
        dh.create_global::<Unity, GtkShell1, ()>(5, ());
    }
}

impl GlobalDispatch<GtkShell1, ()> for Unity {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<GtkShell1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let shell = data_init.init(resource, ());
        let caps = (gtk_shell1::Capability::GlobalAppMenu as u32)
            | (gtk_shell1::Capability::GlobalMenuBar as u32);
        shell.capabilities(caps);
    }
}

impl Dispatch<GtkShell1, ()> for Unity {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &GtkShell1,
        request: gtk_shell1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let gtk_shell1::Request::GetGtkSurface {
            gtk_surface,
            surface,
        } = request
        {
            data_init.init(gtk_surface, surface);
        }
    }
}

impl Dispatch<GtkSurface1, WlSurface> for Unity {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &GtkSurface1,
        request: gtk_surface1::Request,
        surface: &WlSurface,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if state.session_locked {
            return;
        }
        match request {
            gtk_surface1::Request::Present { .. }
            | gtk_surface1::Request::RequestFocus { .. } => {
                if let Some(win) = state.find_window_by_surface(surface) {
                    let serial = SERIAL_COUNTER.next_serial();
                    state.focus_window(Some(win), serial);
                }
            }
            gtk_surface1::Request::TitlebarGesture { gesture, .. } => {
                let Some(win) = state.find_window_by_surface(surface) else {
                    return;
                };
                match gesture {
                    WEnum::Value(gtk_surface1::Gesture::DoubleClick) => {
                        if window_ext::window_is_maximized(&win) {
                            state.unmaximize_window(&win);
                        } else {
                            state.maximize_window(&win);
                        }
                    }
                    WEnum::Value(gtk_surface1::Gesture::MiddleClick) => {
                        let id = window_ext::window_id(&win);
                        let loc = state.space.element_location(&win).unwrap_or_default();
                        let others: Vec<_> = state
                            .space
                            .elements()
                            .filter(|e| {
                                window_ext::window_id(e) != id && !Unity::is_shell_window(e)
                            })
                            .cloned()
                            .collect();
                        state.space.map_element(win, loc, false);
                        for other in others {
                            let oloc = state.space.element_location(&other).unwrap_or_default();
                            state.space.map_element(other, oloc, false);
                        }
                        state.refocus_top_window();
                        state.dirty = true;
                    }
                    _ => {}
                }
            }
            gtk_surface1::Request::SetDbusProperties {
                application_id,
                app_menu_path,
                menubar_path,
                window_object_path,
                unique_bus_name,
                ..
            } => {
                if let Some(win) = state.find_window_by_surface(surface) {
                    let bus = unique_bus_name
                        .filter(|s| !s.is_empty())
                        .or(application_id)
                        .unwrap_or_default();
                    window_ext::window_set_gtk_dbus(
                        &win,
                        bus,
                        menubar_path.unwrap_or_default(),
                        app_menu_path.unwrap_or_default(),
                        window_object_path.unwrap_or_default(),
                    );
                    state.dirty = true;
                }
            }
            gtk_surface1::Request::SetModal
            | gtk_surface1::Request::UnsetModal
            | gtk_surface1::Request::Release => {}
        }
    }
}
