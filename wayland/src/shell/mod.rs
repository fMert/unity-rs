// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Rust Unity 7 Wayland Shell orchestrating the Top Panel (`24px`),
//! Left Launcher (`64px`), Dash, HUD, Alt+Tab Switcher, Keyboard Shortcuts,
//! Session Dialog, D-Bus Global Menu / Indicators, and Chameleon wallpaper.

pub mod apps;
pub mod assets;
pub mod dbus_menu;
pub mod launcher;
pub mod overlays;
pub mod panel;

use apps::AppCatalog;
use assets::{AssetCache, RgbaImage};
use dbus_menu::{SystemServices, WindowMenuData};
use launcher::{LauncherAction, LauncherState};
use overlays::OverlayState;
use panel::{PanelAction, PanelState};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::{Logical, Point, Rectangle, Size, Transform},
};
use std::path::Path;
use tiny_skia::{Color, Pixmap};

/// Classic Unity 7 Top Panel height in logical pixels.
pub const PANEL_HEIGHT: i32 = 24;
/// Classic Unity 7 Left Launcher width in logical pixels.
pub const LAUNCHER_WIDTH: i32 = 64;

/// A shell surface layer `(rect_logical, premul_rgba_buffer, needs_blur)`.
pub type ShellLayer = (Rectangle<i32, Logical>, MemoryRenderBuffer, bool);
/// A floating popup/tooltip surface `(rect_logical, premul_rgba_buffer)`.
pub type ShellPopupLayer = (Rectangle<i32, Logical>, MemoryRenderBuffer);

pub(crate) const BTN_LEFT: u32 = 0x110;
pub(crate) const BTN_RIGHT: u32 = 0x111;

#[derive(Debug, Clone)]
pub struct ShellWindowSnapshot {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub active: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub minimized: bool,
    pub workspace: (u8, u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellOverlay {
    None,
    Dash {
        maximized: bool,
        query: String,
        lens: usize,
        selected: usize,
    },
    Hud {
        query: String,
        selected: usize,
    },
    Switcher {
        selected: usize,
        app_ids: Vec<String>,
    },
    Shortcuts,
    SessionDialog {
        selected: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellCommand {
    None,
    Consumed,
    FocusWindow(u64),
    CloseWindow(u64),
    MinimizeWindow(u64),
    ToggleMaximizeWindow(u64),
    SpreadWindowGroup(Vec<u64>),
    ToggleExpo,
    TerminateSpread,
    LaunchApp { exec: String, terminal: bool },
    LockSession,
    LogoutSession,
    PowerAction(String),
}

type ActiveMenuMetaKey = (u64, String, String, String, String, String, String, String);

pub struct UnityShell {
    catalog: AppCatalog,
    assets: AssetCache,
    services: SystemServices,
    panel: PanelState,
    launcher: LauncherState,
    overlays: OverlayState,
    overlay: ShellOverlay,
    super_held: bool,
    alt_held: bool,
    chameleon_rgb: [u8; 3],
    wallpaper_cache: Option<(Size<i32, Logical>, MemoryRenderBuffer)>,
    ssd_atlas_cache: Option<Option<Vec<u8>>>,
    last_active_window_id: Option<u64>,
    last_requested_menu: Option<ActiveMenuMetaKey>,
}

impl Default for UnityShell {
    fn default() -> Self {
        Self::new()
    }
}

impl UnityShell {
    pub fn new() -> Self {
        Self {
            catalog: AppCatalog::load(),
            assets: AssetCache::new(),
            services: SystemServices::start(),
            panel: PanelState::new(),
            launcher: LauncherState::new(),
            overlays: OverlayState::new(),
            overlay: ShellOverlay::None,
            super_held: false,
            alt_held: false,
            chameleon_rgb: [0x38, 0x10, 0x2a],
            wallpaper_cache: None,
            ssd_atlas_cache: None,
            last_active_window_id: None,
            last_requested_menu: None,
        }
    }

    pub fn overlay(&self) -> &ShellOverlay {
        &self.overlay
    }

    pub fn catalog(&self) -> &AppCatalog {
        &self.catalog
    }

    pub fn services(&self) -> &SystemServices {
        &self.services
    }

    pub fn has_modal_overlay(&self) -> bool {
        self.overlay != ShellOverlay::None
    }

    /// Sync active window menu metadata with background D-Bus services; returns `true` when
    /// menus or system indicators updated and a redraw is needed.
    pub fn tick(
        &mut self,
        _windows: &[ShellWindowSnapshot],
        active_window_id: Option<u64>,
        active_window_meta: Option<(String, String, String, String, String, String, String)>,
    ) -> bool {
        if self.last_active_window_id != active_window_id {
            self.last_active_window_id = active_window_id;
            self.panel.on_active_window_changed(active_window_id);
        }

        if let (Some(win_id), Some((app_id, am_srv, am_path, gtk_bus, gtk_mb, gtk_am, gtk_win))) =
            (active_window_id, active_window_meta)
        {
            let key = (
                win_id,
                app_id.clone(),
                am_srv.clone(),
                am_path.clone(),
                gtk_bus.clone(),
                gtk_mb.clone(),
                gtk_am.clone(),
                gtk_win.clone(),
            );
            if self.last_requested_menu.as_ref() != Some(&key) {
                self.last_requested_menu = Some(key);
                self.services.request_window_menu(
                    win_id, app_id, am_srv, am_path, gtk_bus, gtk_mb, gtk_am, gtk_win,
                );
            }
        } else if active_window_id.is_none() {
            self.last_requested_menu = None;
        }

        self.services.take_dirty()
    }

    /// Return the cached wallpaper `MemoryRenderBuffer` for `output_size` (and update Chameleon RGB).
    pub fn wallpaper_buffer(&mut self, output_size: Size<i32, Logical>) -> &MemoryRenderBuffer {
        let size = Size::from((output_size.w.max(1), output_size.h.max(1)));
        let needs_build = self
            .wallpaper_cache
            .as_ref()
            .is_none_or(|(cached_sz, _)| *cached_sz != size);
        if needs_build {
            let (img, chameleon) = self.assets.load_wallpaper(size.w as u32, size.h as u32);
            self.chameleon_rgb = chameleon;
            let buf = rgba_image_to_memory_buffer(&img);
            self.wallpaper_cache = Some((size, buf));
        }
        &self.wallpaper_cache.as_ref().unwrap().1
    }

    /// Return the pure-Rust SVG SSD window button atlas bytes (`decorations::ATLAS_BYTES`) if available.
    pub fn ssd_button_atlas(&mut self) -> Option<&[u8]> {
        if self.ssd_atlas_cache.is_none() {
            self.ssd_atlas_cache = Some(self.assets.load_ssd_button_atlas());
        }
        self.ssd_atlas_cache.as_ref().and_then(|opt| opt.as_deref())
    }

    /// Return logical rectangles that require 0-copy GPU blur underneath them.
    pub fn blur_regions(&self, output_size: Size<i32, Logical>) -> Vec<Rectangle<i32, Logical>> {
        let w = output_size.w.max(1);
        let h = output_size.h.max(1);
        let mut regions = Vec::with_capacity(3);

        // Launcher always sits on 0-copy GPU blurred glass.
        if h > PANEL_HEIGHT {
            regions.push(Rectangle::new(
                Point::from((0, PANEL_HEIGHT)),
                Size::from((LAUNCHER_WIDTH.min(w), h - PANEL_HEIGHT)),
            ));
        }

        // Top panel switches to translucent glass over GPU blur when an overlay is open.
        if self.overlay != ShellOverlay::None {
            regions.push(Rectangle::new(
                Point::from((0, 0)),
                Size::from((w, PANEL_HEIGHT.min(h))),
            ));
            let hud_count = match &self.overlay {
                ShellOverlay::Hud { query, .. } => {
                    let active_menu = self.active_window_menu_by_id(self.last_active_window_id);
                    OverlayState::hud_results(query, active_menu.as_ref(), &self.catalog).len()
                }
                _ => 0,
            };
            if let Some(rect) = OverlayState::overlay_rect(&self.overlay, output_size, hud_count) {
                regions.push(rect);
            }
        }

        regions
    }

    /// Render shell surfaces as `(rect_logical, premul_rgba_buffer, needs_blur)` in **front-to-back**
    /// order so `winit.rs` and `drm.rs` can emit each `MemoryRenderBufferRenderElement` with
    /// `blur.region_element(...)` directly behind it whenever `needs_blur == true`.
    pub fn render_layer_pairs(
        &mut self,
        output_size: Size<i32, Logical>,
        windows: &[ShellWindowSnapshot],
        active_workspace: (u8, u8),
        spread_active: bool,
        expo_active: bool,
    ) -> Vec<ShellLayer> {
        // Ensure Chameleon tint is derived from the current wallpaper.
        if self.wallpaper_cache.is_none() {
            let _ = self.wallpaper_buffer(output_size);
        }

        let active_menu = self.active_menu_for_windows(windows);
        let status = self.services.status();
        let dash_open = matches!(self.overlay, ShellOverlay::Dash { .. });

        let (panel_layer, panel_popup) = self.panel.render(
            output_size,
            windows,
            active_menu.as_ref(),
            &status,
            &self.overlay,
            spread_active,
            self.alt_held,
            &mut self.assets,
        );

        let allow_tooltip = !self.has_modal_overlay() && !self.panel.has_popup();
        let (launcher_layer, launcher_popup) = self.launcher.render(
            output_size,
            self.chameleon_rgb,
            &self.catalog,
            windows,
            active_workspace,
            self.super_held,
            dash_open,
            expo_active,
            allow_tooltip,
            &mut self.assets,
        );

        let overlay_layer = self.overlays.render(
            &self.overlay,
            output_size,
            self.chameleon_rgb,
            &self.catalog,
            active_menu.as_ref(),
            windows,
            &mut self.assets,
        );

        // Front-to-back order: Popups/Tooltips -> Active Modal Overlay -> Top Panel -> Launcher.
        let mut layers = Vec::with_capacity(5);
        if let Some((rect, buf)) = panel_popup {
            layers.push((rect, buf, false));
        } else if let Some((rect, buf)) = launcher_popup {
            layers.push((rect, buf, false));
        }
        if let Some(ov) = overlay_layer {
            layers.push(ov);
        }
        layers.push(panel_layer);
        layers.push(launcher_layer);
        layers
    }

    pub fn toggle_dash(&mut self) {
        self.panel.close_popups();
        self.launcher.close_popup();
        self.overlays.reset_hover();
        if matches!(self.overlay, ShellOverlay::Dash { .. }) {
            self.overlay = ShellOverlay::None;
        } else {
            self.overlay = ShellOverlay::Dash {
                maximized: false,
                query: String::new(),
                lens: 0,
                selected: 0,
            };
        }
    }

    pub fn toggle_hud(&mut self) {
        self.panel.close_popups();
        self.launcher.close_popup();
        self.overlays.reset_hover();
        if matches!(self.overlay, ShellOverlay::Hud { .. }) {
            self.overlay = ShellOverlay::None;
        } else {
            self.overlay = ShellOverlay::Hud {
                query: String::new(),
                selected: 0,
            };
        }
    }

    pub fn open_shortcuts(&mut self) {
        self.panel.close_popups();
        self.launcher.close_popup();
        self.overlays.reset_hover();
        self.overlay = ShellOverlay::Shortcuts;
    }

    pub fn close_shortcuts(&mut self) {
        if self.overlay == ShellOverlay::Shortcuts {
            self.overlay = ShellOverlay::None;
            self.overlays.reset_hover();
        }
    }

    pub fn open_session_dialog(&mut self) {
        self.panel.close_popups();
        self.launcher.close_popup();
        self.overlays.reset_hover();
        self.overlay = ShellOverlay::SessionDialog { selected: 3 };
    }

    pub fn open_switcher(&mut self, windows: &[ShellWindowSnapshot], reverse: bool) {
        self.panel.close_popups();
        self.launcher.close_popup();

        if let ShellOverlay::Switcher { selected, app_ids } = &mut self.overlay {
            if !app_ids.is_empty() {
                *selected = if reverse {
                    if *selected == 0 {
                        app_ids.len() - 1
                    } else {
                        *selected - 1
                    }
                } else {
                    (*selected + 1) % app_ids.len()
                };
            }
            return;
        }

        let app_ids = collect_switcher_app_ids(windows);
        if app_ids.is_empty() {
            return;
        }
        let selected = if app_ids.len() > 1 {
            if reverse { app_ids.len() - 1 } else { 1 }
        } else {
            0
        };
        self.overlay = ShellOverlay::Switcher { selected, app_ids };
    }

    pub fn commit_switcher(&mut self, windows: &[ShellWindowSnapshot]) -> ShellCommand {
        let chosen = match &self.overlay {
            ShellOverlay::Switcher { selected, app_ids } => app_ids.get(*selected).cloned(),
            _ => return ShellCommand::None,
        };
        self.overlay = ShellOverlay::None;
        let Some(app_id) = chosen else {
            return ShellCommand::Consumed;
        };
        if let Some(id_str) = app_id.strip_prefix("win:") {
            if let Ok(id) = id_str.parse::<u64>() {
                return ShellCommand::FocusWindow(id);
            }
        }
        windows
            .iter()
            .find(|w| w.app_id.eq_ignore_ascii_case(&app_id) && !w.minimized)
            .or_else(|| windows.iter().find(|w| w.app_id.eq_ignore_ascii_case(&app_id)))
            .map(|w| ShellCommand::FocusWindow(w.id))
            .unwrap_or(ShellCommand::Consumed)
    }

    pub fn cancel_overlay(&mut self) -> bool {
        let closed_popup = self.panel.close_popups() | self.launcher.close_popup();
        if self.overlay != ShellOverlay::None {
            self.overlay = ShellOverlay::None;
            self.overlays.reset_hover();
            return true;
        }
        closed_popup
    }

    pub fn set_super_held(&mut self, held: bool) {
        self.super_held = held;
    }

    pub fn set_alt_held(&mut self, held: bool) {
        self.alt_held = held;
    }

    pub fn activate_launcher_slot(
        &mut self,
        slot: usize,
        windows: &[ShellWindowSnapshot],
    ) -> ShellCommand {
        self.cancel_overlay();
        let out_h = self
            .wallpaper_cache
            .as_ref()
            .map(|(sz, _)| sz.h)
            .unwrap_or(800);
        self.launcher
            .activate_app_slot(slot, &self.catalog, windows, out_h)
    }

    pub fn handle_key(
        &mut self,
        keysym: u32,
        utf8_char: Option<char>,
        windows: &[ShellWindowSnapshot],
    ) -> ShellCommand {
        if self.overlay != ShellOverlay::None {
            let active_menu = self.active_menu_for_windows(windows);
            let cmd = self.overlays.handle_key(
                &mut self.overlay,
                keysym,
                utf8_char,
                &self.catalog,
                active_menu.as_ref(),
                &self.services,
                windows,
            );
            return self.intercept_power_action(cmd);
        }
        if keysym == smithay::input::keyboard::keysyms::KEY_Escape
            && (self.panel.close_popups() || self.launcher.close_popup())
        {
            return ShellCommand::Consumed;
        }
        ShellCommand::None
    }

    pub fn handle_pointer_motion(
        &mut self,
        pos: Point<f64, Logical>,
        output_size: Size<i32, Logical>,
        windows: &[ShellWindowSnapshot],
        spread_active: bool,
    ) -> bool {
        let active_menu = self.active_menu_for_windows(windows);
        let status = self.services.status();

        let p_dirty = self.panel.handle_motion(
            pos,
            output_size,
            windows,
            active_menu.as_ref(),
            &status,
            &self.overlay,
            spread_active,
            self.alt_held,
        );
        let l_dirty = self
            .launcher
            .handle_motion(pos, output_size, &self.catalog, windows);
        let o_dirty = self.overlays.handle_motion(
            &self.overlay,
            pos,
            output_size,
            &self.catalog,
            active_menu.as_ref(),
        );
        p_dirty || l_dirty || o_dirty
    }

    pub fn handle_pointer_button(
        &mut self,
        pos: Point<f64, Logical>,
        button: u32,
        pressed: bool,
        output_size: Size<i32, Logical>,
        windows: &[ShellWindowSnapshot],
        spread_active: bool,
    ) -> ShellCommand {
        let active_menu = self.active_menu_for_windows(windows);
        let status = self.services.status();

        // 1. Top panel and its dropdowns always take priority on top edge / open popup.
        if let Some(action) = self.panel.handle_button(
            pos,
            button,
            pressed,
            output_size,
            windows,
            active_menu.as_ref(),
            &status,
            &self.services,
            &self.overlay,
            spread_active,
            self.alt_held,
        ) {
            return match action {
                PanelAction::Command(cmd) => self.intercept_power_action(cmd),
                PanelAction::CloseOverlay => {
                    if self.overlay != ShellOverlay::None {
                        self.overlay = ShellOverlay::None;
                        self.overlays.reset_hover();
                        ShellCommand::Consumed
                    } else if spread_active {
                        ShellCommand::TerminateSpread
                    } else {
                        ShellCommand::Consumed
                    }
                }
                PanelAction::ToggleDashMaximized => {
                    if let ShellOverlay::Dash { maximized, .. } = &mut self.overlay {
                        *maximized = !*maximized;
                    }
                    ShellCommand::Consumed
                }
                PanelAction::OpenSessionDialog(sel) => {
                    self.launcher.close_popup();
                    self.overlays.reset_hover();
                    self.overlay = ShellOverlay::SessionDialog { selected: sel };
                    ShellCommand::Consumed
                }
            };
        }

        // 2. Left launcher and its quicklist popup.
        if let Some(action) = self.launcher.handle_button(
            pos,
            button,
            pressed,
            output_size,
            &mut self.catalog,
            windows,
        ) {
            return match action {
                LauncherAction::ToggleDash => {
                    self.toggle_dash();
                    ShellCommand::Consumed
                }
                LauncherAction::Command(cmd) => {
                    if !matches!(cmd, ShellCommand::None | ShellCommand::Consumed) {
                        self.overlay = ShellOverlay::None;
                        self.overlays.reset_hover();
                    }
                    self.intercept_power_action(cmd)
                }
            };
        }

        // 3. Active modal overlay (or click outside overlay to dismiss it).
        if self.overlay != ShellOverlay::None {
            let cmd = self.overlays.handle_button(
                &mut self.overlay,
                pos,
                button,
                pressed,
                output_size,
                &self.catalog,
                active_menu.as_ref(),
                &self.services,
                windows,
            );
            return self.intercept_power_action(cmd);
        }

        ShellCommand::None
    }

    pub fn wants_pointer(&self, pos: Point<f64, Logical>, output_size: Size<i32, Logical>) -> bool {
        if self.has_modal_overlay() {
            return true;
        }
        self.panel.wants_pointer(pos, output_size) || self.launcher.wants_pointer(pos, output_size)
    }

    fn active_window_menu_by_id(&self, id: Option<u64>) -> Option<WindowMenuData> {
        id.and_then(|wid| self.services.menu_for_window(wid))
    }

    fn active_menu_for_windows(&self, windows: &[ShellWindowSnapshot]) -> Option<WindowMenuData> {
        let active_id = windows
            .iter()
            .find(|w| w.active && !w.minimized)
            .map(|w| w.id)
            .or(self.last_active_window_id);
        self.active_window_menu_by_id(active_id)
    }

    fn intercept_power_action(&self, cmd: ShellCommand) -> ShellCommand {
        if let ShellCommand::PowerAction(ref action) = cmd {
            self.services.trigger_power_action(action);
        }
        cmd
    }
}

fn collect_switcher_app_ids(windows: &[ShellWindowSnapshot]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |win: &ShellWindowSnapshot| {
        if win.app_id == "unity-wayland-shell" {
            return;
        }
        let key = if win.app_id.trim().is_empty() {
            format!("win:{}", win.id)
        } else {
            win.app_id.clone()
        };
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&key)) {
            out.push(key);
        }
    };

    for win in windows.iter().filter(|w| w.active && !w.minimized) {
        push_unique(win);
    }
    for win in windows {
        push_unique(win);
    }
    out
}

/// Load a Unity 7 asset from `/usr/share/themes/Yaru/unity`, `/usr/share/unity/icons`,
/// or the local repository `resources/` directory as fallback.
pub(crate) fn load_unity_resource(
    assets: &mut AssetCache,
    filename: &str,
    w: u32,
    h: u32,
) -> Option<RgbaImage> {
    if let Some(img) = assets.load_unity_asset(filename, w, h) {
        return Some(img);
    }
    for base in ["resources", "../resources"] {
        let candidate = Path::new(base).join(filename);
        if candidate.is_file() {
            return assets.load_image(&candidate, w, h);
        }
    }
    None
}

/// Blend Unity's Chameleon wallpaper RGB with authentic dark Aubergine `#28061c` for translucent glass.
pub(crate) fn chameleon_glass_rgba(chameleon: [u8; 3], alpha: u8) -> Color {
    let base = [0x28u8, 0x06u8, 0x1cu8];
    let mix = |c: u8, b: u8| -> u8 {
        let v = (c as f32 * 0.36 + b as f32 * 0.64).round();
        v.clamp(8.0, 76.0) as u8
    };
    Color::from_rgba8(
        mix(chameleon[0], base[0]),
        mix(chameleon[1], base[1]),
        mix(chameleon[2], base[2]),
        alpha,
    )
}

/// Wrap a premultiplied RGBA8 `tiny_skia::Pixmap` directly into a Smithay `MemoryRenderBuffer`.
pub(crate) fn pixmap_to_memory_buffer(pixmap: &Pixmap) -> MemoryRenderBuffer {
    MemoryRenderBuffer::from_slice(
        pixmap.data(),
        Fourcc::Abgr8888,
        (pixmap.width() as i32, pixmap.height() as i32),
        1,
        Transform::Normal,
        None,
    )
}

fn rgba_image_to_memory_buffer(img: &RgbaImage) -> MemoryRenderBuffer {
    let mut premul = Vec::with_capacity(img.data.len());
    for px in img.data.chunks_exact(4) {
        let a = px[3];
        if a == 255 {
            premul.extend_from_slice(px);
        } else if a == 0 {
            premul.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let a16 = a as u16;
            premul.push(((px[0] as u16 * a16 + 127) / 255) as u8);
            premul.push(((px[1] as u16 * a16 + 127) / 255) as u8);
            premul.push(((px[2] as u16 * a16 + 127) / 255) as u8);
            premul.push(a);
        }
    }
    MemoryRenderBuffer::from_slice(
        &premul,
        Fourcc::Abgr8888,
        (img.width as i32, img.height as i32),
        1,
        Transform::Normal,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_blur_regions_update_with_overlay_state() {
        let mut shell = UnityShell::new();
        let out = Size::from((1280, 800));

        // Normal desktop: only Launcher needs GPU blur.
        let normal = shell.blur_regions(out);
        assert_eq!(normal.len(), 1);
        assert_eq!(
            normal[0],
            Rectangle::new(
                Point::from((0, PANEL_HEIGHT)),
                Size::from((LAUNCHER_WIDTH, 800 - PANEL_HEIGHT)),
            )
        );

        // Open Dash: Launcher + Top Panel + Dash rect all get 0-copy GPU blur.
        shell.toggle_dash();
        let dash_regions = shell.blur_regions(out);
        assert_eq!(dash_regions.len(), 3);
        assert_eq!(
            dash_regions[1],
            Rectangle::new(Point::from((0, 0)), Size::from((1280, PANEL_HEIGHT)))
        );
        assert_eq!(
            dash_regions[2],
            Rectangle::new(
                Point::from((LAUNCHER_WIDTH, PANEL_HEIGHT)),
                Size::from((660, 680)),
            )
        );

        assert!(shell.cancel_overlay());
        assert!(!shell.has_modal_overlay());
    }

    #[test]
    fn shell_switcher_cycles_and_commits_focus() {
        let mut shell = UnityShell::new();
        let wins = vec![
            ShellWindowSnapshot {
                id: 1,
                app_id: "firefox".into(),
                title: "Firefox".into(),
                active: true,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
            ShellWindowSnapshot {
                id: 2,
                app_id: "gedit".into(),
                title: "Gedit".into(),
                active: false,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
        ];

        shell.open_switcher(&wins, false);
        assert_eq!(
            shell.overlay(),
            &ShellOverlay::Switcher {
                selected: 1,
                app_ids: vec!["firefox".into(), "gedit".into()],
            }
        );

        assert_eq!(shell.commit_switcher(&wins), ShellCommand::FocusWindow(2));
        assert_eq!(shell.overlay(), &ShellOverlay::None);
    }

    #[test]
    fn shell_render_layer_pairs_emits_front_to_back_layers() {
        let mut shell = UnityShell::new();
        let out = Size::from((1280, 800));

        let layers = shell.render_layer_pairs(out, &[], (0, 0), false, false);
        // Top Panel (no blur) + Launcher (needs blur).
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].0.size, Size::from((1280, PANEL_HEIGHT)));
        assert!(!layers[0].2);
        assert_eq!(
            layers[1].0,
            Rectangle::new(
                Point::from((0, PANEL_HEIGHT)),
                Size::from((LAUNCHER_WIDTH, 800 - PANEL_HEIGHT)),
            )
        );
        assert!(layers[1].2);

        // Open Dash: Dash (blur) -> Top Panel (blur) -> Launcher (blur).
        shell.toggle_dash();
        let layers = shell.render_layer_pairs(out, &[], (0, 0), false, false);
        assert_eq!(layers.len(), 3);
        assert!(layers[0].2);
        assert!(layers[1].2);
        assert!(layers[2].2);
    }
}
