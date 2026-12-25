// SPDX-License-Identifier: GPL-3.0-or-later
//! Unified, panic-free metadata and operations for both Wayland and XWayland windows.

use crate::decorations::CachedDeco;
use smithay::{
    desktop::Window,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::with_states,
        shell::xdg::XdgToplevelSurfaceData,
    },
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

// Keep X11 XIDs intact for indicator-appmenu and use a separate positive
// 32-bit range for native surfaces (X11 resource IDs have only 29 bits).
static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1 << 30);

/// Per-window compositor metadata stored inside `Window::user_data()`.
#[derive(Debug)]
pub struct WindowMeta {
    pub id: u64,
    pub inner: Mutex<WindowMetaInner>,
}

#[derive(Default)]
pub struct WindowMetaInner {
    pub minimized: bool,
    pub saved_geometry: Option<Rectangle<i32, Logical>>,
    pub prefers_ssd: bool,
    pub workspace: (u8, u8),
    pub appmenu_service: String,
    pub appmenu_path: String,
    pub gtk_bus_name: String,
    pub gtk_menubar_path: String,
    pub gtk_appmenu_path: String,
    pub gtk_window_path: String,
    pub deco_cache: Option<CachedDeco>,
}

impl std::fmt::Debug for WindowMetaInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowMetaInner")
            .field("minimized", &self.minimized)
            .field("saved_geometry", &self.saved_geometry)
            .field("prefers_ssd", &self.prefers_ssd)
            .field("workspace", &self.workspace)
            .finish()
    }
}

impl WindowMeta {
    pub fn get_or_init(window: &Window) -> &Self {
        window.user_data().insert_if_missing_threadsafe(|| WindowMeta {
            id: window.x11_surface().map(|x| u64::from(x.window_id()))
                .unwrap_or_else(|| NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed)),
            inner: Mutex::new(WindowMetaInner::default()),
        });
        window.user_data().get::<WindowMeta>().unwrap()
    }
}

/// Unity 7 grid placement zones (Ctrl+Alt+Numpad / Super+Left/Right).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileZone {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Compute target rectangle for a tile zone within the given work area.
pub fn tile_rect(work_area: Rectangle<i32, Logical>, zone: TileZone) -> Rectangle<i32, Logical> {
    let half_w = (work_area.size.w / 2).max(1);
    let rem_w = (work_area.size.w - half_w).max(1);
    let half_h = (work_area.size.h / 2).max(1);
    let rem_h = (work_area.size.h - half_h).max(1);
    let x = work_area.loc.x;
    let y = work_area.loc.y;
    match zone {
        TileZone::Left => Rectangle::new((x, y).into(), (half_w, work_area.size.h).into()),
        TileZone::Right => Rectangle::new((x + half_w, y).into(), (rem_w, work_area.size.h).into()),
        TileZone::Top => Rectangle::new((x, y).into(), (work_area.size.w, half_h).into()),
        TileZone::Bottom => {
            Rectangle::new((x, y + half_h).into(), (work_area.size.w, rem_h).into())
        }
        TileZone::TopLeft => Rectangle::new((x, y).into(), (half_w, half_h).into()),
        TileZone::TopRight => Rectangle::new((x + half_w, y).into(), (rem_w, half_h).into()),
        TileZone::BottomLeft => Rectangle::new((x, y + half_h).into(), (half_w, rem_h).into()),
        TileZone::BottomRight => {
            Rectangle::new((x + half_w, y + half_h).into(), (rem_w, rem_h).into())
        }
    }
}

/// Clamp or center a newly mapped window inside the work area so it never spawns off-screen
/// or hidden behind the Unity top panel / launcher.
pub fn clamp_initial_location(
    work_area: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
    requested: Option<Point<i32, Logical>>,
) -> Point<i32, Logical> {
    if let Some(pos) = requested {
        let max_x = (work_area.loc.x + work_area.size.w - size.w.min(work_area.size.w))
            .max(work_area.loc.x);
        let max_y = (work_area.loc.y + work_area.size.h - size.h.min(work_area.size.h))
            .max(work_area.loc.y);
        Point::from((
            pos.x.clamp(work_area.loc.x, max_x),
            pos.y.clamp(work_area.loc.y, max_y),
        ))
    } else {
        let cx = work_area.loc.x + ((work_area.size.w - size.w) / 2).max(0);
        let cy = work_area.loc.y + ((work_area.size.h - size.h) / 2).max(0);
        Point::from((cx, cy))
    }
}

pub fn window_id(window: &Window) -> u64 {
    WindowMeta::get_or_init(window).id
}

pub fn window_wl_surface(window: &Window) -> Option<WlSurface> {
    if let Some(toplevel) = window.toplevel() {
        Some(toplevel.wl_surface().clone())
    } else if let Some(x11) = window.x11_surface() {
        x11.wl_surface()
    } else {
        None
    }
}

pub fn window_matches_surface(window: &Window, surface: &WlSurface) -> bool {
    window_wl_surface(window).is_some_and(|s| &s == surface)
}

pub fn window_kind(window: &Window) -> &'static str {
    if window.is_x11() {
        "xwayland"
    } else {
        "wayland"
    }
}

pub fn window_title(window: &Window) -> String {
    if let Some(toplevel) = window.toplevel() {
        with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok())
                .and_then(|g| g.title.clone())
        })
        .unwrap_or_default()
    } else if let Some(x11) = window.x11_surface() {
        x11.title()
    } else {
        String::new()
    }
}

pub fn window_app_id(window: &Window) -> String {
    if let Some(toplevel) = window.toplevel() {
        with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok())
                .and_then(|g| g.app_id.clone())
        })
        .unwrap_or_default()
    } else if let Some(x11) = window.x11_surface() {
        let class = x11.class();
        if !class.is_empty() {
            class
        } else {
            x11.instance()
        }
    } else {
        String::new()
    }
}

pub fn window_is_maximized(window: &Window) -> bool {
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Maximized))
    } else if let Some(x11) = window.x11_surface() {
        x11.is_maximized()
    } else {
        false
    }
}

pub fn window_is_fullscreen(window: &Window) -> bool {
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Fullscreen))
    } else if let Some(x11) = window.x11_surface() {
        x11.is_fullscreen()
    } else {
        false
    }
}

pub fn window_is_activated(window: &Window) -> bool {
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Activated))
    } else if let Some(x11) = window.x11_surface() {
        x11.is_activated()
    } else {
        false
    }
}

pub fn window_is_minimized(window: &Window) -> bool {
    WindowMeta::get_or_init(window)
        .inner
        .lock()
        .map(|g| g.minimized)
        .unwrap_or(false)
}

pub fn window_set_minimized_flag(window: &Window, minimized: bool) {
    if let Ok(mut g) = WindowMeta::get_or_init(window).inner.lock() {
        g.minimized = minimized;
    }
}

pub fn window_saved_geometry(window: &Window) -> Option<Rectangle<i32, Logical>> {
    WindowMeta::get_or_init(window)
        .inner
        .lock()
        .ok()
        .and_then(|g| g.saved_geometry)
}

pub fn window_set_saved_geometry(window: &Window, rect: Option<Rectangle<i32, Logical>>) {
    if let Ok(mut g) = WindowMeta::get_or_init(window).inner.lock() {
        g.saved_geometry = rect;
    }
}

pub fn window_is_decorated(window: &Window) -> bool {
    if let Some(x11) = window.x11_surface() {
        // In Smithay, `X11Surface::is_decorated()` is true when the client sets
        // MWM_HINTS_DECORATIONS=0 (i.e. client draws its own CSD / borderless).
        !x11.is_decorated()
    } else {
        WindowMeta::get_or_init(window)
            .inner
            .lock()
            .map(|g| g.prefers_ssd)
            .unwrap_or(false)
    }
}

pub fn window_set_prefers_ssd(window: &Window, ssd: bool) {
    if let Ok(mut g) = WindowMeta::get_or_init(window).inner.lock() {
        g.prefers_ssd = ssd;
    }
}

pub fn window_workspace(window: &Window) -> (u8, u8) {
    WindowMeta::get_or_init(window)
        .inner
        .lock()
        .map(|g| g.workspace)
        .unwrap_or((0, 0))
}

pub fn window_set_workspace(window: &Window, ws: (u8, u8)) {
    if let Ok(mut g) = WindowMeta::get_or_init(window).inner.lock() {
        g.workspace = ws;
    }
}

pub fn window_appmenu(window: &Window) -> (String, String) {
    WindowMeta::get_or_init(window)
        .inner
        .lock()
        .map(|g| (g.appmenu_service.clone(), g.appmenu_path.clone()))
        .unwrap_or_default()
}

pub fn window_set_appmenu(window: &Window, service: String, path: String) {
    if let Ok(mut g) = WindowMeta::get_or_init(window).inner.lock() {
        g.appmenu_service = service;
        g.appmenu_path = path;
    }
}

pub fn window_gtk_dbus(window: &Window) -> (String, String, String, String) {
    WindowMeta::get_or_init(window)
        .inner
        .lock()
        .map(|g| {
            (
                g.gtk_bus_name.clone(),
                g.gtk_menubar_path.clone(),
                g.gtk_appmenu_path.clone(),
                g.gtk_window_path.clone(),
            )
        })
        .unwrap_or_default()
}

pub fn window_set_gtk_dbus(
    window: &Window,
    bus_name: String,
    menubar_path: String,
    appmenu_path: String,
    window_path: String,
) {
    if let Ok(mut g) = WindowMeta::get_or_init(window).inner.lock() {
        g.gtk_bus_name = bus_name;
        g.gtk_menubar_path = menubar_path;
        g.gtk_appmenu_path = appmenu_path;
        g.gtk_window_path = window_path;
    }
}

pub fn window_is_override_redirect(window: &Window) -> bool {
    window
        .x11_surface()
        .is_some_and(|x11| x11.is_override_redirect())
}

pub fn window_send_pending_configure(window: &Window) {
    if let Some(toplevel) = window.toplevel() {
        toplevel.send_pending_configure();
    }
}

pub fn window_send_close(window: &Window) {
    if let Some(toplevel) = window.toplevel() {
        toplevel.send_close();
    } else if let Some(x11) = window.x11_surface() {
        let _ = x11.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_zones_cover_unity_work_area_without_gaps() {
        // 1920x1080 screen with Unity 30px top panel and 48px left launcher.
        let wa = Rectangle::new((48, 30).into(), (1872, 1050).into());
        let left = tile_rect(wa, TileZone::Left);
        let right = tile_rect(wa, TileZone::Right);
        assert_eq!(left.loc, Point::from((48, 30)));
        assert_eq!(left.size.w + right.size.w, wa.size.w);
        assert_eq!(right.loc.x, left.loc.x + left.size.w);
        assert_eq!(left.size.h, 1050);

        let tl = tile_rect(wa, TileZone::TopLeft);
        let br = tile_rect(wa, TileZone::BottomRight);
        assert_eq!(tl.size.w + br.size.w, wa.size.w);
        assert_eq!(tl.size.h + br.size.h, wa.size.h);
        assert_eq!(br.loc, Point::from((48 + tl.size.w, 30 + tl.size.h)));
    }

    #[test]
    fn clamp_initial_location_respects_panel_and_launcher() {
        let wa = Rectangle::new((48, 30).into(), (1232, 770).into());
        let centered = clamp_initial_location(wa, Size::from((600, 400)), None);
        assert_eq!(centered, Point::from((48 + 316, 30 + 185)));

        let clamped_tl =
            clamp_initial_location(wa, Size::from((600, 400)), Some(Point::from((0, 0))));
        assert_eq!(clamped_tl, Point::from((48, 30)));

        let clamped_br =
            clamp_initial_location(wa, Size::from((600, 400)), Some(Point::from((2000, 2000))));
        assert_eq!(clamped_br, Point::from((48 + 632, 30 + 370)));
    }
}
