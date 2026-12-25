// SPDX-License-Identifier: GPL-3.0-or-later
//! Authentic Unity 7 translucent glass overlays rendered onto premultiplied `tiny_skia::Pixmap`
//! buffers composited directly on top of 0-copy GPU-blurred regions:
//! - Dash (search bar, fuzzy-filtered app grid, bottom lens bar, normal & fullscreen modes)
//! - HUD (top command palette combining active window D-Bus menu commands + apps)
//! - Alt+Tab Switcher (centered app icon row + orange highlight + active app title)
//! - Keyboard Shortcuts Overlay (matching `unity-x11-1280x800.png` 2-column layout)
//! - Session / Shutdown Dialog (Lock, Suspend, Restart, Shut Down)

use super::{
    apps::{AppCatalog, DesktopApp},
    assets::{self, AssetCache},
    chameleon_glass_rgba,
    dbus_menu::{HudCommand, SystemServices, WindowMenuData},
    load_unity_resource, pixmap_to_memory_buffer, ShellCommand, ShellOverlay, ShellWindowSnapshot,
    BTN_LEFT, LAUNCHER_WIDTH, PANEL_HEIGHT,
};
use smithay::{
    backend::renderer::element::memory::MemoryRenderBuffer,
    input::keyboard::keysyms,
    utils::{Logical, Point, Rectangle, Size},
};
use tiny_skia::{
    Color, FillRule, Paint, PathBuilder, Pixmap, Rect as SkRect, Stroke, Transform as SkTransform,
};

pub const DASH_LENS_COUNT: usize = 6;
const DASH_LENS_BAR_H: i32 = 44;
const DASH_SEARCH_Y: i32 = 14;
const DASH_SEARCH_H: i32 = 40;
const DASH_GRID_TOP: i32 = 68;
const DASH_CELL_W: i32 = 114;
const DASH_CELL_H: i32 = 104;

const HUD_SEARCH_H: i32 = 42;
const HUD_ROW_H: i32 = 36;
const HUD_MAX_RESULTS: usize = 5;

const SESSION_BUTTON_COUNT: usize = 5;

#[derive(Debug, Clone, Copy)]
struct LensSpec {
    label: &'static str,
    icon_file: &'static str,
    category: Option<&'static str>,
}

const LENSES: [LensSpec; DASH_LENS_COUNT] = [
    LensSpec {
        label: "Home",
        icon_file: "lens-nav-home.svg",
        category: None,
    },
    LensSpec {
        label: "Applications",
        icon_file: "lens-nav-app.svg",
        category: None,
    },
    LensSpec {
        label: "Files",
        icon_file: "lens-nav-file.svg",
        category: Some("utility"),
    },
    LensSpec {
        label: "Videos",
        icon_file: "lens-nav-video.svg",
        category: Some("video"),
    },
    LensSpec {
        label: "Music",
        icon_file: "lens-nav-music.svg",
        category: Some("audio"),
    },
    LensSpec {
        label: "Photos",
        icon_file: "lens-nav-photo.svg",
        category: Some("graphics"),
    },
];

const SESSION_BUTTONS: [(&str, &str, &str); SESSION_BUTTON_COUNT] = [
    ("Lock", "lockscreen.png", "lockscreen_highlight.png"),
    ("Suspend", "suspend.png", "suspend_highlight.png"),
    ("Restart", "restart.png", "restart_highlight.png"),
    ("Shut Down", "shutdown.png", "shutdown_highlight.png"),
    ("Log Out", "logout.png", "logout_highlight.png"),
];

#[derive(Debug, Clone)]
pub enum HudResultItem {
    Menu(HudCommand),
    App {
        name: String,
        exec: String,
        terminal: bool,
    },
}

impl HudResultItem {
    pub fn title(&self) -> &str {
        match self {
            Self::Menu(c) => &c.title,
            Self::App { name, .. } => name,
        }
    }

    pub fn breadcrumb(&self) -> &str {
        match self {
            Self::Menu(c) => &c.breadcrumb,
            Self::App { .. } => "Application",
        }
    }
}

pub struct OverlayState {
    hovered_dash_idx: Option<usize>,
    hovered_lens_idx: Option<usize>,
    hovered_hud_idx: Option<usize>,
    hovered_session_idx: Option<usize>,
    hovered_dialog_close: bool,
    dash_scroll_row: usize,
    last_dash_cols: usize,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            hovered_dash_idx: None,
            hovered_lens_idx: None,
            hovered_hud_idx: None,
            hovered_session_idx: None,
            hovered_dialog_close: false,
            dash_scroll_row: 0,
            last_dash_cols: 5,
        }
    }

    pub fn reset_hover(&mut self) {
        self.hovered_dash_idx = None;
        self.hovered_lens_idx = None;
        self.hovered_hud_idx = None;
        self.hovered_session_idx = None;
        self.hovered_dialog_close = false;
        self.dash_scroll_row = 0;
    }

    /// Compute the exact logical bounding rectangle for `overlay` (also used for 0-copy GPU blur!).
    pub fn overlay_rect(
        overlay: &ShellOverlay,
        output_size: Size<i32, Logical>,
        hud_result_count: usize,
    ) -> Option<Rectangle<i32, Logical>> {
        let work_w = (output_size.w - LAUNCHER_WIDTH).max(200);
        let work_h = (output_size.h - PANEL_HEIGHT).max(200);
        match overlay {
            ShellOverlay::None => None,
            ShellOverlay::Dash { maximized, .. } => {
                let w = if *maximized { work_w } else { 660.min(work_w) };
                let h = if *maximized { work_h } else { 680.min(work_h) };
                Some(Rectangle::new(
                    Point::from((LAUNCHER_WIDTH, PANEL_HEIGHT)),
                    Size::from((w, h)),
                ))
            }
            ShellOverlay::Hud { .. } => {
                let w = 760.min(work_w);
                let rows = hud_result_count.clamp(1, HUD_MAX_RESULTS) as i32;
                let h = (62 + rows * HUD_ROW_H + 10).min(work_h);
                Some(Rectangle::new(
                    Point::from((LAUNCHER_WIDTH, PANEL_HEIGHT)),
                    Size::from((w, h)),
                ))
            }
            ShellOverlay::Switcher { app_ids, .. } => {
                let count = app_ids.len().max(1) as i32;
                let w = (count * 96 + 44).clamp(260, (output_size.w - 80).max(260));
                let h = 164;
                let x = (output_size.w - w) / 2;
                let y = (output_size.h - h) / 2;
                Some(Rectangle::new(Point::from((x, y)), Size::from((w, h))))
            }
            ShellOverlay::Shortcuts => {
                let w = 920.min((output_size.w - LAUNCHER_WIDTH - 40).max(320));
                let h = 580.min((output_size.h - PANEL_HEIGHT - 40).max(260));
                let x = LAUNCHER_WIDTH + (output_size.w - LAUNCHER_WIDTH - w) / 2;
                let y = PANEL_HEIGHT + (output_size.h - PANEL_HEIGHT - h) / 2;
                Some(Rectangle::new(Point::from((x, y)), Size::from((w, h))))
            }
            ShellOverlay::SessionDialog { .. } => {
                let w = 515.min((output_size.w - 40).max(280));
                let h = 170;
                let x = (output_size.w - w) / 2;
                let y = (output_size.h - h) / 2;
                Some(Rectangle::new(Point::from((x, y)), Size::from((w, h))))
            }
        }
    }

    pub fn dash_results<'a>(
        catalog: &'a AppCatalog,
        query: &str,
        lens: usize,
    ) -> Vec<&'a DesktopApp> {
        let spec = LENSES.get(lens).unwrap_or(&LENSES[0]);
        let mut results = catalog.search(query, spec.category, 60);
        // If user is on a specialty lens and typed a query with 0 category hits, fall back across all apps.
        if results.is_empty() && spec.category.is_some() && !query.trim().is_empty() {
            results = catalog.search(query, None, 60);
        }
        results
    }

    pub fn hud_results(
        query: &str,
        active_menu: Option<&WindowMenuData>,
        catalog: &AppCatalog,
    ) -> Vec<HudResultItem> {
        let needle = query.trim().to_lowercase();
        let mut scored: Vec<(i32, HudResultItem)> = Vec::new();

        if let Some(menu) = active_menu {
            for cmd in &menu.flat_commands {
                if let Some(score) = score_hud_command(cmd, &needle) {
                    scored.push((score + 50, HudResultItem::Menu(cmd.clone())));
                }
            }
        }

        // Supplement with matching desktop applications.
        for app in catalog.search(query, None, HUD_MAX_RESULTS) {
            let base = if needle.is_empty() { 10 } else { 40 };
            scored.push((
                base,
                HudResultItem::App {
                    name: app.name.clone(),
                    exec: app.exec.clone(),
                    terminal: app.terminal,
                },
            ));
        }

        scored.sort_by(|(sa, a), (sb, b)| {
            sb.cmp(sa)
                .then_with(|| a.title().to_lowercase().cmp(&b.title().to_lowercase()))
        });
        scored.truncate(HUD_MAX_RESULTS);
        scored.into_iter().map(|(_, item)| item).collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_key(
        &mut self,
        overlay: &mut ShellOverlay,
        keysym: u32,
        utf8_char: Option<char>,
        catalog: &AppCatalog,
        active_menu: Option<&WindowMenuData>,
        services: &SystemServices,
        windows: &[ShellWindowSnapshot],
    ) -> ShellCommand {
        match overlay {
            ShellOverlay::None => ShellCommand::None,
            ShellOverlay::Dash {
                query,
                lens,
                selected,
                ..
            } => {
                if keysym == keysyms::KEY_Escape {
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    return ShellCommand::Consumed;
                }
                let results = Self::dash_results(catalog, query, *lens);
                let count = results.len();
                let cols = self.last_dash_cols.max(1);

                match keysym {
                    keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                        let cmd = results
                            .get((*selected).min(count.saturating_sub(1)))
                            .map(|app| ShellCommand::LaunchApp {
                                exec: app.exec.clone(),
                                terminal: app.terminal,
                            })
                            .unwrap_or(ShellCommand::Consumed);
                        *overlay = ShellOverlay::None;
                        self.reset_hover();
                        cmd
                    }
                    keysyms::KEY_BackSpace => {
                        query.pop();
                        *selected = 0;
                        self.dash_scroll_row = 0;
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_Left => {
                        if count > 0 {
                            *selected = if *selected == 0 { count - 1 } else { *selected - 1 };
                        }
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_Right => {
                        if count > 0 {
                            *selected = (*selected + 1) % count;
                        }
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_Up => {
                        if count > 0 {
                            *selected = selected.saturating_sub(cols);
                        }
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_Down => {
                        if count > 0 {
                            *selected = (*selected + cols).min(count - 1);
                        }
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_Tab => {
                        *lens = (*lens + 1) % DASH_LENS_COUNT;
                        *selected = 0;
                        self.dash_scroll_row = 0;
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_ISO_Left_Tab => {
                        *lens = (*lens + DASH_LENS_COUNT - 1) % DASH_LENS_COUNT;
                        *selected = 0;
                        self.dash_scroll_row = 0;
                        ShellCommand::Consumed
                    }
                    _ => {
                        if let Some(ch) = utf8_char.filter(|c| !c.is_control()) {
                            query.push(ch);
                            *selected = 0;
                            self.dash_scroll_row = 0;
                        }
                        ShellCommand::Consumed
                    }
                }
            }
            ShellOverlay::Hud { query, selected } => {
                if keysym == keysyms::KEY_Escape {
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    return ShellCommand::Consumed;
                }
                let results = Self::hud_results(query, active_menu, catalog);
                let count = results.len();
                match keysym {
                    keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                        let cmd = if let Some(item) = results.get((*selected).min(count.saturating_sub(1))) {
                            execute_hud_item(item, services)
                        } else {
                            ShellCommand::Consumed
                        };
                        *overlay = ShellOverlay::None;
                        self.reset_hover();
                        cmd
                    }
                    keysyms::KEY_BackSpace => {
                        query.pop();
                        *selected = 0;
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_Up | keysyms::KEY_ISO_Left_Tab => {
                        if count > 0 {
                            *selected = if *selected == 0 { count - 1 } else { *selected - 1 };
                        }
                        ShellCommand::Consumed
                    }
                    keysyms::KEY_Down | keysyms::KEY_Tab => {
                        if count > 0 {
                            *selected = (*selected + 1) % count;
                        }
                        ShellCommand::Consumed
                    }
                    _ => {
                        if let Some(ch) = utf8_char.filter(|c| !c.is_control()) {
                            query.push(ch);
                            *selected = 0;
                        }
                        ShellCommand::Consumed
                    }
                }
            }
            ShellOverlay::Switcher { selected, app_ids } => match keysym {
                keysyms::KEY_Escape => {
                    *overlay = ShellOverlay::None;
                    ShellCommand::Consumed
                }
                keysyms::KEY_Left | keysyms::KEY_ISO_Left_Tab => {
                    if !app_ids.is_empty() {
                        *selected = if *selected == 0 {
                            app_ids.len() - 1
                        } else {
                            *selected - 1
                        };
                    }
                    ShellCommand::Consumed
                }
                keysyms::KEY_Right | keysyms::KEY_Tab => {
                    if !app_ids.is_empty() {
                        *selected = (*selected + 1) % app_ids.len();
                    }
                    ShellCommand::Consumed
                }
                keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                    let chosen = app_ids.get(*selected).cloned();
                    *overlay = ShellOverlay::None;
                    chosen
                        .and_then(|app| find_window_for_switcher_app(&app, windows))
                        .map(ShellCommand::FocusWindow)
                        .unwrap_or(ShellCommand::Consumed)
                }
                _ => ShellCommand::Consumed,
            },
            ShellOverlay::Shortcuts => {
                if matches!(
                    keysym,
                    keysyms::KEY_Escape | keysyms::KEY_Return | keysyms::KEY_KP_Enter
                ) {
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                }
                ShellCommand::Consumed
            }
            ShellOverlay::SessionDialog { selected } => match keysym {
                keysyms::KEY_Escape => {
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    ShellCommand::Consumed
                }
                keysyms::KEY_Left | keysyms::KEY_ISO_Left_Tab => {
                    *selected = (*selected + SESSION_BUTTON_COUNT - 1) % SESSION_BUTTON_COUNT;
                    ShellCommand::Consumed
                }
                keysyms::KEY_Right | keysyms::KEY_Tab => {
                    *selected = (*selected + 1) % SESSION_BUTTON_COUNT;
                    ShellCommand::Consumed
                }
                keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                    let sel = *selected;
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    session_button_command(sel)
                }
                _ => ShellCommand::Consumed,
            },
        }
    }

    pub fn handle_motion(
        &mut self,
        overlay: &ShellOverlay,
        pos: Point<f64, Logical>,
        output_size: Size<i32, Logical>,
        catalog: &AppCatalog,
        active_menu: Option<&WindowMenuData>,
    ) -> bool {
        let hud_count = match overlay {
            ShellOverlay::Hud { query, .. } => {
                Self::hud_results(query, active_menu, catalog).len()
            }
            _ => 0,
        };
        let Some(rect) = Self::overlay_rect(overlay, output_size, hud_count) else {
            return false;
        };

        let old = (
            self.hovered_dash_idx,
            self.hovered_lens_idx,
            self.hovered_hud_idx,
            self.hovered_session_idx,
            self.hovered_dialog_close,
        );
        self.hovered_dash_idx = None;
        self.hovered_lens_idx = None;
        self.hovered_hud_idx = None;
        self.hovered_session_idx = None;
        self.hovered_dialog_close = false;

        if point_in_rect(pos, rect) {
            let lx = pos.x as i32 - rect.loc.x;
            let ly = pos.y as i32 - rect.loc.y;
            match overlay {
                ShellOverlay::Dash { query, lens, .. } => {
                    if let Some(lens_idx) = hit_test_dash_lens(rect.size, lx, ly) {
                        self.hovered_lens_idx = Some(lens_idx);
                    } else {
                        let count = Self::dash_results(catalog, query, *lens).len();
                        self.hovered_dash_idx =
                            hit_test_dash_cell(rect.size, lx, ly, self.dash_scroll_row, count);
                    }
                }
                ShellOverlay::Hud { .. } => {
                    self.hovered_hud_idx = hit_test_hud_row(ly, hud_count);
                }
                ShellOverlay::Shortcuts => {
                    self.hovered_dialog_close = hit_test_dialog_close(lx, ly);
                }
                ShellOverlay::SessionDialog { .. } => {
                    self.hovered_dialog_close = hit_test_dialog_close(lx, ly);
                    if !self.hovered_dialog_close {
                        self.hovered_session_idx = hit_test_session_button(rect.size, lx, ly);
                    }
                }
                _ => {}
            }
        }

        old != (
            self.hovered_dash_idx,
            self.hovered_lens_idx,
            self.hovered_hud_idx,
            self.hovered_session_idx,
            self.hovered_dialog_close,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_button(
        &mut self,
        overlay: &mut ShellOverlay,
        pos: Point<f64, Logical>,
        button: u32,
        pressed: bool,
        output_size: Size<i32, Logical>,
        catalog: &AppCatalog,
        active_menu: Option<&WindowMenuData>,
        services: &SystemServices,
        windows: &[ShellWindowSnapshot],
    ) -> ShellCommand {
        if *overlay == ShellOverlay::None {
            return ShellCommand::None;
        }
        if !pressed {
            return ShellCommand::Consumed;
        }
        if button != BTN_LEFT {
            return ShellCommand::Consumed;
        }

        let hud_results = match overlay {
            ShellOverlay::Hud { query, .. } => Self::hud_results(query, active_menu, catalog),
            _ => Vec::new(),
        };
        let Some(rect) = Self::overlay_rect(overlay, output_size, hud_results.len()) else {
            return ShellCommand::None;
        };

        // Clicking outside dismisses the active modal overlay.
        if !point_in_rect(pos, rect) {
            *overlay = ShellOverlay::None;
            self.reset_hover();
            return ShellCommand::Consumed;
        }

        let lx = pos.x as i32 - rect.loc.x;
        let ly = pos.y as i32 - rect.loc.y;

        match overlay {
            ShellOverlay::Dash {
                query,
                lens,
                selected,
                ..
            } => {
                if let Some(lens_idx) = hit_test_dash_lens(rect.size, lx, ly) {
                    *lens = lens_idx;
                    *selected = 0;
                    self.dash_scroll_row = 0;
                    return ShellCommand::Consumed;
                }
                let results = Self::dash_results(catalog, query, *lens);
                if let Some(idx) =
                    hit_test_dash_cell(rect.size, lx, ly, self.dash_scroll_row, results.len())
                {
                    let cmd = ShellCommand::LaunchApp {
                        exec: results[idx].exec.clone(),
                        terminal: results[idx].terminal,
                    };
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    return cmd;
                }
                ShellCommand::Consumed
            }
            ShellOverlay::Hud { .. } => {
                if let Some(idx) = hit_test_hud_row(ly, hud_results.len()) {
                    let cmd = execute_hud_item(&hud_results[idx], services);
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    return cmd;
                }
                ShellCommand::Consumed
            }
            ShellOverlay::Switcher { app_ids, .. } => {
                if let Some(idx) = hit_test_switcher_item(rect.size, lx, ly, app_ids.len()) {
                    let chosen = app_ids[idx].clone();
                    *overlay = ShellOverlay::None;
                    return find_window_for_switcher_app(&chosen, windows)
                        .map(ShellCommand::FocusWindow)
                        .unwrap_or(ShellCommand::Consumed);
                }
                ShellCommand::Consumed
            }
            ShellOverlay::Shortcuts => {
                if hit_test_dialog_close(lx, ly) {
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                }
                ShellCommand::Consumed
            }
            ShellOverlay::SessionDialog { .. } => {
                if hit_test_dialog_close(lx, ly) {
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    return ShellCommand::Consumed;
                }
                if let Some(idx) = hit_test_session_button(rect.size, lx, ly) {
                    *overlay = ShellOverlay::None;
                    self.reset_hover();
                    return session_button_command(idx);
                }
                ShellCommand::Consumed
            }
            ShellOverlay::None => ShellCommand::None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        overlay: &ShellOverlay,
        output_size: Size<i32, Logical>,
        chameleon: [u8; 3],
        catalog: &AppCatalog,
        active_menu: Option<&WindowMenuData>,
        windows: &[ShellWindowSnapshot],
        assets: &mut AssetCache,
    ) -> Option<(Rectangle<i32, Logical>, MemoryRenderBuffer, bool)> {
        match overlay {
            ShellOverlay::None => None,
            ShellOverlay::Dash {
                query,
                lens,
                selected,
                ..
            } => {
                let rect = Self::overlay_rect(overlay, output_size, 0)?;
                let buf = self.render_dash(rect.size, chameleon, query, *lens, *selected, catalog, assets)?;
                Some((rect, buf, true))
            }
            ShellOverlay::Hud { query, selected } => {
                let results = Self::hud_results(query, active_menu, catalog);
                let rect = Self::overlay_rect(overlay, output_size, results.len())?;
                let buf = self.render_hud(rect.size, chameleon, query, *selected, &results, assets)?;
                Some((rect, buf, true))
            }
            ShellOverlay::Switcher { selected, app_ids } => {
                let rect = Self::overlay_rect(overlay, output_size, 0)?;
                let buf = self.render_switcher(
                    rect.size,
                    chameleon,
                    *selected,
                    app_ids,
                    catalog,
                    windows,
                    assets,
                )?;
                Some((rect, buf, true))
            }
            ShellOverlay::Shortcuts => {
                let rect = Self::overlay_rect(overlay, output_size, 0)?;
                let buf = self.render_shortcuts(rect.size, chameleon, assets)?;
                Some((rect, buf, true))
            }
            ShellOverlay::SessionDialog { selected } => {
                let rect = Self::overlay_rect(overlay, output_size, 0)?;
                let buf = self.render_session_dialog(rect.size, chameleon, *selected, assets)?;
                Some((rect, buf, true))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_dash(
        &mut self,
        size: Size<i32, Logical>,
        chameleon: [u8; 3],
        query: &str,
        lens: usize,
        selected: usize,
        catalog: &AppCatalog,
        assets: &mut AssetCache,
    ) -> Option<MemoryRenderBuffer> {
        let w = size.w.max(1);
        let h = size.h.max(1);
        let mut pixmap = Pixmap::new(w as u32, h as u32)?;

        // Translucent Chameleon Aubergine glass fill + subtle sheen.
        pixmap.fill(chameleon_glass_rgba(chameleon, 196));
        if let Some(sheen) = load_unity_resource(assets, "dash_sheen.png", (w / 2).max(1) as u32, 160)
        {
            assets::blit_rgba(pixmap.data_mut(), w, h, &sheen, 0, 0, 0.20);
        }

        // Crisp border on right & bottom edges.
        fill_rect_rgba(&mut pixmap, w - 1, 0, 1, h, [255, 255, 255, 38]);
        fill_rect_rgba(&mut pixmap, 0, h - 1, w, 1, [255, 255, 255, 38]);

        // Top Search Bar.
        let sb_x = 18;
        let sb_w = (w - 36).max(120);
        assets::fill_rounded_rect(
            &mut pixmap,
            sb_x as f32,
            DASH_SEARCH_Y as f32,
            sb_w as f32,
            DASH_SEARCH_H as f32,
            6.0,
            Color::from_rgba8(0x0a, 0x04, 0x08, 0x62),
        );
        assets::stroke_rounded_rect(
            &mut pixmap,
            sb_x as f32 + 0.5,
            DASH_SEARCH_Y as f32 + 0.5,
            sb_w as f32 - 1.0,
            DASH_SEARCH_H as f32 - 1.0,
            6.0,
            1.0,
            Color::from_rgba8(255, 255, 255, 70),
        );

        // Search icon.
        if let Some(icon) = load_unity_resource(assets, "search_magnify.svg", 22, 22) {
            assets::blit_rgba(pixmap.data_mut(), w, h, &icon, sb_x + 10, DASH_SEARCH_Y + 9, 0.90);
        } else {
            draw_search_glyph(&mut pixmap, sb_x as f32 + 20.0, DASH_SEARCH_Y as f32 + 19.0);
        }

        let stride = (w as usize) * 4;
        if query.is_empty() {
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                "Search your computer",
                sb_x + 40,
                DASH_SEARCH_Y + 11,
                16.0,
                false,
                [0xb5, 0xa8, 0xb2, 220],
                sb_x + sb_w - 12,
            );
        } else {
            let display = format!("{query}|");
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                &display,
                sb_x + 40,
                DASH_SEARCH_Y + 11,
                16.0,
                false,
                [255, 255, 255, 255],
                sb_x + sb_w - 12,
            );
        }

        // App Grid.
        let results = Self::dash_results(catalog, query, lens);
        let (cols, grid_x, visible_rows) = dash_grid_metrics(size);
        self.last_dash_cols = cols;

        if !results.is_empty() {
            let clamped_sel = selected.min(results.len() - 1);
            let sel_row = clamped_sel / cols;
            if sel_row < self.dash_scroll_row {
                self.dash_scroll_row = sel_row;
            } else if visible_rows > 0 && sel_row >= self.dash_scroll_row + visible_rows {
                self.dash_scroll_row = sel_row + 1 - visible_rows;
            }

            let start_idx = self.dash_scroll_row * cols;
            let max_visible = visible_rows * cols;
            for (vis_i, app) in results.iter().skip(start_idx).take(max_visible).enumerate() {
                let abs_idx = start_idx + vis_i;
                let col = vis_i % cols;
                let row = vis_i / cols;
                let cx = grid_x + (col as i32) * DASH_CELL_W;
                let cy = DASH_GRID_TOP + (row as i32) * DASH_CELL_H;

                let is_selected = abs_idx == clamped_sel;
                let is_hovered = self.hovered_dash_idx == Some(abs_idx);
                if is_selected || is_hovered {
                    let fill = if is_selected {
                        Color::from_rgba8(0xdd, 0x48, 0x14, 0xd8)
                    } else {
                        Color::from_rgba8(0xdd, 0x48, 0x14, 0x6e)
                    };
                    assets::fill_rounded_rect(
                        &mut pixmap,
                        cx as f32 + 4.0,
                        cy as f32 + 2.0,
                        DASH_CELL_W as f32 - 8.0,
                        DASH_CELL_H as f32 - 4.0,
                        6.0,
                        fill,
                    );
                }

                // 64x64 app icon centered horizontally.
                let ix = cx + (DASH_CELL_W - 64) / 2;
                let iy = cy + 8;
                if let Some(img) = assets.load_icon(&app.icon, 64) {
                    assets::blit_rgba(pixmap.data_mut(), w, h, &img, ix, iy, 1.0);
                } else {
                    draw_fallback_app_tile(&mut pixmap, ix + 6, iy + 6, 52, &app.name);
                }

                // Centered label below icon.
                let label_w = assets::measure_text(&app.name, 12.0, is_selected);
                let lx = (cx + (DASH_CELL_W - label_w.min(DASH_CELL_W - 12)) / 2).max(cx + 6);
                assets::draw_text(
                    pixmap.data_mut(),
                    stride,
                    w,
                    h,
                    &app.name,
                    lx,
                    cy + 78,
                    12.0,
                    is_selected,
                    [255, 255, 255, 248],
                    cx + DASH_CELL_W - 6,
                );
            }
        } else {
            let msg = "No matching applications";
            let mw = assets::measure_text(msg, 15.0, false);
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                msg,
                (w - mw) / 2,
                DASH_GRID_TOP + 60,
                15.0,
                false,
                [0xc8, 0xbc, 0xc4, 210],
                w - 20,
            );
        }

        // Bottom Lens Bar.
        let bar_y = h - DASH_LENS_BAR_H;
        fill_rect_rgba(&mut pixmap, 0, bar_y, w, DASH_LENS_BAR_H, [0x09, 0x03, 0x08, 0x70]);
        fill_rect_rgba(&mut pixmap, 0, bar_y, w, 1, [255, 255, 255, 34]);

        let spacing = 56;
        let total_w = spacing * (DASH_LENS_COUNT as i32);
        let start_x = (w - total_w) / 2;
        for (i, spec) in LENSES.iter().enumerate() {
            let bx = start_x + (i as i32) * spacing;
            let active = i == lens;
            let hovered = self.hovered_lens_idx == Some(i);
            let alpha = if active {
                1.0
            } else if hovered {
                0.85
            } else {
                0.50
            };

            if active {
                // Upward white notch triangle at top of active lens.
                let mut pb = PathBuilder::new();
                let mid_x = bx as f32 + spacing as f32 * 0.5;
                pb.move_to(mid_x - 6.0, bar_y as f32 + 1.0);
                pb.line_to(mid_x + 6.0, bar_y as f32 + 1.0);
                pb.line_to(mid_x, bar_y as f32 + 7.0);
                pb.close();
                if let Some(path) = pb.finish() {
                    let mut paint = Paint::default();
                    paint.set_color(Color::from_rgba8(255, 255, 255, 220));
                    paint.anti_alias = true;
                    pixmap.fill_path(&path, &paint, FillRule::Winding, SkTransform::identity(), None);
                }
            }

            if let Some(icon) = load_unity_resource(assets, spec.icon_file, 22, 22) {
                assets::blit_rgba(
                    pixmap.data_mut(),
                    w,
                    h,
                    &icon,
                    bx + (spacing - 22) / 2,
                    bar_y + 12,
                    alpha,
                );
            } else {
                let initial = spec.label.chars().next().unwrap_or('H').to_string();
                let tw = assets::measure_text(&initial, 14.0, true);
                assets::draw_text(
                    pixmap.data_mut(),
                    stride,
                    w,
                    h,
                    &initial,
                    bx + (spacing - tw) / 2,
                    bar_y + 14,
                    14.0,
                    true,
                    [255, 255, 255, (alpha * 255.0) as u8],
                    bx + spacing,
                );
            }
        }

        Some(pixmap_to_memory_buffer(&pixmap))
    }

    fn render_hud(
        &self,
        size: Size<i32, Logical>,
        chameleon: [u8; 3],
        query: &str,
        selected: usize,
        results: &[HudResultItem],
        assets: &mut AssetCache,
    ) -> Option<MemoryRenderBuffer> {
        let w = size.w.max(1);
        let h = size.h.max(1);
        let mut pixmap = Pixmap::new(w as u32, h as u32)?;

        pixmap.fill(chameleon_glass_rgba(chameleon, 210));
        fill_rect_rgba(&mut pixmap, w - 1, 0, 1, h, [255, 255, 255, 38]);
        fill_rect_rgba(&mut pixmap, 0, h - 1, w, 1, [255, 255, 255, 38]);

        // Search box.
        let sb_x = 16;
        let sb_y = 10;
        let sb_w = (w - 32).max(120);
        assets::fill_rounded_rect(
            &mut pixmap,
            sb_x as f32,
            sb_y as f32,
            sb_w as f32,
            HUD_SEARCH_H as f32,
            6.0,
            Color::from_rgba8(0x0a, 0x04, 0x08, 0x6c),
        );
        assets::stroke_rounded_rect(
            &mut pixmap,
            sb_x as f32 + 0.5,
            sb_y as f32 + 0.5,
            sb_w as f32 - 1.0,
            HUD_SEARCH_H as f32 - 1.0,
            6.0,
            1.0,
            Color::from_rgba8(255, 255, 255, 76),
        );

        if let Some(icon) = load_unity_resource(assets, "search_magnify.svg", 20, 20) {
            assets::blit_rgba(pixmap.data_mut(), w, h, &icon, sb_x + 11, sb_y + 11, 0.90);
        } else {
            draw_search_glyph(&mut pixmap, sb_x as f32 + 20.0, sb_y as f32 + 21.0);
        }

        let stride = (w as usize) * 4;
        if query.is_empty() {
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                "Type your command",
                sb_x + 40,
                sb_y + 12,
                16.0,
                false,
                [0xb5, 0xa8, 0xb2, 220],
                sb_x + sb_w - 12,
            );
        } else {
            let display = format!("{query}|");
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                &display,
                sb_x + 40,
                sb_y + 12,
                16.0,
                false,
                [255, 255, 255, 255],
                sb_x + sb_w - 12,
            );
        }

        // Results list.
        let list_y = 62;
        if results.is_empty() {
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                "No matching commands",
                26,
                list_y + 9,
                14.0,
                false,
                [0xb8, 0xae, 0xb5, 210],
                w - 20,
            );
        } else {
            let clamped_sel = selected.min(results.len() - 1);
            for (idx, item) in results.iter().enumerate() {
                let ry = list_y + (idx as i32) * HUD_ROW_H;
                let active = idx == clamped_sel;
                let hovered = self.hovered_hud_idx == Some(idx);
                if active || hovered {
                    let fill = if active {
                        Color::from_rgba8(0xdd, 0x48, 0x14, 0xe8)
                    } else {
                        Color::from_rgba8(0xdd, 0x48, 0x14, 0x70)
                    };
                    assets::fill_rounded_rect(
                        &mut pixmap,
                        14.0,
                        ry as f32 + 2.0,
                        (w - 28) as f32,
                        (HUD_ROW_H - 4) as f32,
                        4.0,
                        fill,
                    );
                }

                let title = item.title();
                let crumb = item.breadcrumb();
                let crumb_w = assets::measure_text(crumb, 12.0, false).min(w / 2);
                let title_max_x = (w - crumb_w - 36).max(160);
                assets::draw_text(
                    pixmap.data_mut(),
                    stride,
                    w,
                    h,
                    title,
                    26,
                    ry + 9,
                    14.0,
                    active,
                    [255, 255, 255, 255],
                    title_max_x,
                );
                if !crumb.is_empty() {
                    let cx = (w - crumb_w - 24).max(title_max_x + 8);
                    assets::draw_text(
                        pixmap.data_mut(),
                        stride,
                        w,
                        h,
                        crumb,
                        cx,
                        ry + 11,
                        12.0,
                        false,
                        if active {
                            [255, 232, 222, 235]
                        } else {
                            [0xc4, 0xb8, 0xc0, 215]
                        },
                        w - 18,
                    );
                }
            }
        }

        Some(pixmap_to_memory_buffer(&pixmap))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_switcher(
        &self,
        size: Size<i32, Logical>,
        chameleon: [u8; 3],
        selected: usize,
        app_ids: &[String],
        catalog: &AppCatalog,
        windows: &[ShellWindowSnapshot],
        assets: &mut AssetCache,
    ) -> Option<MemoryRenderBuffer> {
        let w = size.w.max(1);
        let h = size.h.max(1);
        let mut pixmap = Pixmap::new(w as u32, h as u32)?;

        assets::fill_rounded_rect(
            &mut pixmap,
            0.5,
            0.5,
            w as f32 - 1.0,
            h as f32 - 1.0,
            10.0,
            chameleon_glass_rgba(chameleon, 208),
        );
        assets::stroke_rounded_rect(
            &mut pixmap,
            0.5,
            0.5,
            w as f32 - 1.0,
            h as f32 - 1.0,
            10.0,
            1.0,
            Color::from_rgba8(255, 255, 255, 58),
        );

        let count = app_ids.len();
        let stride = (w as usize) * 4;
        if count == 0 {
            let msg = "No open windows";
            let mw = assets::measure_text(msg, 15.0, false);
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                msg,
                (w - mw) / 2,
                h / 2 - 8,
                15.0,
                false,
                [255, 255, 255, 220],
                w - 16,
            );
            return Some(pixmap_to_memory_buffer(&pixmap));
        }

        let clamped_sel = selected.min(count - 1);
        let tile = 80;
        let step = 96;
        let total_w = (count as i32) * step - (step - tile);
        let start_x = ((w - total_w) / 2).max(16);
        let tile_y = 26;

        for (idx, app_id) in app_ids.iter().enumerate() {
            let tx = start_x + (idx as i32) * step;
            let is_sel = idx == clamped_sel;
            let fill = if is_sel {
                Color::from_rgba8(0xdd, 0x48, 0x14, 0xe8)
            } else {
                Color::from_rgba8(0x28, 0x18, 0x24, 0x90)
            };
            assets::fill_rounded_rect(
                &mut pixmap,
                tx as f32,
                tile_y as f32,
                tile as f32,
                tile as f32,
                8.0,
                fill,
            );
            if is_sel {
                assets::stroke_rounded_rect(
                    &mut pixmap,
                    tx as f32 + 0.5,
                    tile_y as f32 + 0.5,
                    tile as f32 - 1.0,
                    tile as f32 - 1.0,
                    8.0,
                    1.5,
                    Color::from_rgba8(255, 255, 255, 190),
                );
            }

            let app_opt = catalog.find_by_app_id(app_id);
            let icon_name = app_opt.map(|a| a.icon.as_str()).unwrap_or(app_id.as_str());
            let display_name = app_opt
                .map(|a| a.name.clone())
                .or_else(|| {
                    windows
                        .iter()
                        .find(|win| win.app_id.eq_ignore_ascii_case(app_id))
                        .map(|win| {
                            if !win.title.is_empty() {
                                win.title.clone()
                            } else {
                                win.app_id.clone()
                            }
                        })
                })
                .unwrap_or_else(|| app_id.clone());

            if let Some(img) = assets.load_icon(icon_name, 56) {
                assets::blit_rgba(pixmap.data_mut(), w, h, &img, tx + 12, tile_y + 12, 1.0);
            } else {
                draw_fallback_app_tile(&mut pixmap, tx + 14, tile_y + 14, 52, &display_name);
            }
        }

        // Bold active app title centered below the icon row.
        let sel_id = &app_ids[clamped_sel];
        let active_label = catalog
            .find_by_app_id(sel_id)
            .map(|a| a.name.clone())
            .or_else(|| {
                windows
                    .iter()
                    .find(|win| win.app_id.eq_ignore_ascii_case(sel_id))
                    .map(|win| win.title.clone())
            })
            .unwrap_or_else(|| sel_id.clone());
        let lw = assets::measure_text(&active_label, 15.0, true);
        assets::draw_text(
            pixmap.data_mut(),
            stride,
            w,
            h,
            &active_label,
            ((w - lw) / 2).max(16),
            tile_y + tile + 18,
            15.0,
            true,
            [255, 255, 255, 255],
            w - 16,
        );

        Some(pixmap_to_memory_buffer(&pixmap))
    }

    fn render_shortcuts(
        &self,
        size: Size<i32, Logical>,
        chameleon: [u8; 3],
        assets: &mut AssetCache,
    ) -> Option<MemoryRenderBuffer> {
        let w = size.w.max(1);
        let h = size.h.max(1);
        let mut pixmap = Pixmap::new(w as u32, h as u32)?;

        assets::fill_rounded_rect(
            &mut pixmap,
            1.0,
            1.0,
            w as f32 - 2.0,
            h as f32 - 2.0,
            10.0,
            chameleon_glass_rgba(chameleon, 218),
        );
        assets::stroke_rounded_rect(
            &mut pixmap,
            1.0,
            1.0,
            w as f32 - 2.0,
            h as f32 - 2.0,
            10.0,
            1.2,
            Color::from_rgba8(255, 255, 255, 50),
        );

        draw_dialog_close_button(&mut pixmap, self.hovered_dialog_close, assets);

        let stride = (w as usize) * 4;
        let header = "Keyboard Shortcuts";
        let hw = assets::measure_text(header, 22.0, true);
        assets::draw_text(
            pixmap.data_mut(),
            stride,
            w,
            h,
            header,
            (w - hw) / 2,
            24,
            22.0,
            true,
            [255, 255, 255, 255],
            w - 24,
        );

        // Crisp horizontal divider.
        fill_rect_rgba(&mut pixmap, 32, 62, w - 64, 1, [255, 255, 255, 42]);

        const LEFT_SECTIONS: &[(&str, &[(&str, &str)])] = &[
            (
                "Launcher",
                &[
                    ("Super (Hold)", "Opens the Launcher, displays shortcuts."),
                    ("Alt + F1", "Opens Launcher keyboard navigation mode."),
                    ("Super + Tab", "Switches applications via the Launcher."),
                    ("Super + 1 to 9", "Same as clicking on a Launcher icon."),
                    ("Super + Shift + 1 to 9", "Opens a new window in the app."),
                    ("Super + T", "Opens the Trash."),
                ],
            ),
            (
                "HUD & Menu Bar",
                &[
                    ("Alt (Tap)", "Opens the HUD."),
                    ("Alt (Hold)", "Reveals the application menu."),
                    ("Alt + F10", "Opens the indicator menu."),
                    ("Cursor Left or Right", "Moves focus between indicators."),
                    ("Print", "Take a screenshot."),
                    ("Alt + Print", "Take a screenshot of the current window."),
                ],
            ),
            (
                "Switching",
                &[
                    ("Alt + Tab", "Switches between applications."),
                    ("Alt + `", "Switches windows of current application."),
                    ("Cursor Left or Right", "Moves the focus."),
                    ("Cursor Up or Down", "Enter / Exit spread mode or select windows."),
                    ("Alt + Q", "Closes the selected application / window."),
                ],
            ),
        ];

        const RIGHT_SECTIONS: &[(&str, &[(&str, &str)])] = &[
            (
                "Dash",
                &[
                    ("Super (Tap)", "Opens the Dash Home."),
                    ("Super + A", "Opens the Dash App Lens."),
                    ("Super + F", "Opens the Dash Files Lens."),
                    ("Super + M", "Opens the Dash Music Lens."),
                    ("Super + C", "Opens the Dash Photo Lens."),
                    ("Super + V", "Opens the Dash Video Lens."),
                    ("Ctrl + Tab", "Switches between Lenses."),
                    ("Arrow Keys", "Moves the focus."),
                    ("Enter", "Opens the currently focused item."),
                ],
            ),
            (
                "Workspaces",
                &[
                    ("Super + S", "Zooms out on all workspaces (Expo)."),
                    ("Ctrl + Alt + Arrows", "Switches workspaces."),
                    ("Ctrl + Alt + Shift + Arrows", "Moves focused window to workspace."),
                ],
            ),
            (
                "Windows",
                &[
                    ("Super + W", "Spreads all windows."),
                    ("Ctrl + Super + W", "Spreads all windows of the focused app."),
                    ("Ctrl + Super + Up", "Maximises the current window."),
                    ("Ctrl + Super + Down", "Restores or minimises the current window."),
                    ("Alt + F4", "Closes the current window."),
                    ("Ctrl + Alt + Num", "Places the window in corresponding position."),
                ],
            ),
        ];

        let col_gap = 28;
        let col_w = (w - 64 - col_gap) / 2;
        let key_w = (col_w as f32 * 0.42) as i32;

        draw_shortcut_column(
            pixmap.data_mut(),
            stride,
            w,
            h,
            32,
            82,
            col_w,
            key_w,
            LEFT_SECTIONS,
        );
        draw_shortcut_column(
            pixmap.data_mut(),
            stride,
            w,
            h,
            32 + col_w + col_gap,
            82,
            col_w,
            key_w,
            RIGHT_SECTIONS,
        );

        Some(pixmap_to_memory_buffer(&pixmap))
    }

    fn render_session_dialog(
        &self,
        size: Size<i32, Logical>,
        chameleon: [u8; 3],
        selected: usize,
        assets: &mut AssetCache,
    ) -> Option<MemoryRenderBuffer> {
        let w = size.w.max(1);
        let h = size.h.max(1);
        let mut pixmap = Pixmap::new(w as u32, h as u32)?;

        assets::fill_rounded_rect(
            &mut pixmap,
            1.0,
            1.0,
            w as f32 - 2.0,
            h as f32 - 2.0,
            10.0,
            chameleon_glass_rgba(chameleon, 222),
        );
        assets::stroke_rounded_rect(
            &mut pixmap,
            1.0,
            1.0,
            w as f32 - 2.0,
            h as f32 - 2.0,
            10.0,
            1.2,
            Color::from_rgba8(255, 255, 255, 58),
        );

        draw_dialog_close_button(&mut pixmap, self.hovered_dialog_close, assets);

        let stride = (w as usize) * 4;
        let header = "Goodbye. Would you like to...";
        let hw = assets::measure_text(header, 15.0, false);
        assets::draw_text(
            pixmap.data_mut(),
            stride,
            w,
            h,
            header,
            ((w - hw) / 2).max(36),
            20,
            15.0,
            false,
            [0xf0, 0xec, 0xe8, 255],
            w - 16,
        );

        let btn_size = 56;
        let spacing = (w - 40) / (SESSION_BUTTON_COUNT as i32);
        let btn_y = 60;
        let clamped_sel = selected.min(SESSION_BUTTON_COUNT - 1);

        for (i, (label, normal_file, hl_file)) in SESSION_BUTTONS.iter().enumerate() {
            let cx = 20 + (i as i32) * spacing + spacing / 2;
            let active = i == clamped_sel || self.hovered_session_idx == Some(i);

            if active {
                if let Some(ring) = PathBuilder::from_circle(
                    cx as f32,
                    (btn_y + btn_size / 2) as f32,
                    btn_size as f32 * 0.5 + 3.0,
                ) {
                    let mut paint = Paint::default();
                    paint.set_color(Color::from_rgba8(0xdd, 0x48, 0x14, 0x72));
                    paint.anti_alias = true;
                    pixmap.fill_path(&ring, &paint, FillRule::Winding, SkTransform::identity(), None);
                }
            }

            let icon = if active { hl_file } else { normal_file };
            if let Some(img) = super::load_unity_resource(assets, icon, 56, 56) {
                assets::blit_rgba(pixmap.data_mut(), w, h, &img, cx - btn_size / 2, btn_y, 1.0);
            } else {
                draw_session_icon_fallback(&mut pixmap, cx as f32, (btn_y + btn_size / 2) as f32, i, active);
            }

            let lw = assets::measure_text(label, 12.5, active);
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                w,
                h,
                label,
                cx - lw / 2,
                btn_y + btn_size + 10,
                12.5,
                active,
                if active {
                    [255, 255, 255, 255]
                } else {
                    [0xd0, 0xc8, 0xce, 235]
                },
                w - 8,
            );
        }

        Some(pixmap_to_memory_buffer(&pixmap))
    }
}

fn execute_hud_item(item: &HudResultItem, services: &SystemServices) -> ShellCommand {
    match item {
        HudResultItem::Menu(cmd) => {
            services.activate_hud_command(cmd);
            ShellCommand::Consumed
        }
        HudResultItem::App { exec, terminal, .. } => ShellCommand::LaunchApp {
            exec: exec.clone(),
            terminal: *terminal,
        },
    }
}

fn session_button_command(idx: usize) -> ShellCommand {
    match idx {
        0 => ShellCommand::LockSession,
        1 => ShellCommand::PowerAction("suspend".to_string()),
        2 => ShellCommand::PowerAction("reboot".to_string()),
        3 => ShellCommand::PowerAction("shutdown".to_string()),
        4 => ShellCommand::LogoutSession,
        _ => ShellCommand::None,
    }
}

fn find_window_for_switcher_app(app_id: &str, windows: &[ShellWindowSnapshot]) -> Option<u64> {
    if let Some(id_str) = app_id.strip_prefix("win:") {
        if let Ok(id) = id_str.parse::<u64>() {
            return windows.iter().find(|w| w.id == id).map(|w| w.id);
        }
    }
    windows
        .iter()
        .find(|w| w.app_id.eq_ignore_ascii_case(app_id) && !w.minimized)
        .or_else(|| windows.iter().find(|w| w.app_id.eq_ignore_ascii_case(app_id)))
        .map(|w| w.id)
}

fn score_hud_command(cmd: &HudCommand, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(20);
    }
    let title = cmd.title.to_lowercase();
    let crumb = cmd.breadcrumb.to_lowercase();
    if title == needle {
        return Some(1000);
    }
    if title.starts_with(needle) {
        return Some(850);
    }
    if title.contains(needle) {
        return Some(650);
    }
    if crumb.contains(needle) {
        return Some(480);
    }
    if is_subsequence(&title, needle) {
        return Some(320);
    }
    if is_subsequence(&crumb, needle) {
        return Some(220);
    }
    None
}

fn is_subsequence(haystack: &str, needle: &str) -> bool {
    let mut h = haystack.chars();
    for nc in needle.chars() {
        if !h.any(|hc| hc == nc) {
            return false;
        }
    }
    true
}

fn dash_grid_metrics(size: Size<i32, Logical>) -> (usize, i32, usize) {
    let avail_w = (size.w - 36).max(DASH_CELL_W);
    let cols = ((avail_w / DASH_CELL_W) as usize).clamp(3, 6);
    let total_grid_w = (cols as i32) * DASH_CELL_W;
    let grid_x = ((size.w - total_grid_w) / 2).max(12);
    let avail_h = (size.h - DASH_GRID_TOP - DASH_LENS_BAR_H - 8).max(DASH_CELL_H);
    let visible_rows = (avail_h / DASH_CELL_H).max(1) as usize;
    (cols, grid_x, visible_rows)
}

fn hit_test_dash_lens(size: Size<i32, Logical>, lx: i32, ly: i32) -> Option<usize> {
    let bar_y = size.h - DASH_LENS_BAR_H;
    if ly < bar_y || ly >= size.h {
        return None;
    }
    let spacing = 56;
    let total_w = spacing * (DASH_LENS_COUNT as i32);
    let start_x = (size.w - total_w) / 2;
    if lx < start_x || lx >= start_x + total_w {
        return None;
    }
    Some(((lx - start_x) / spacing) as usize)
}

fn hit_test_dash_cell(
    size: Size<i32, Logical>,
    lx: i32,
    ly: i32,
    scroll_row: usize,
    total_items: usize,
) -> Option<usize> {
    let (cols, grid_x, visible_rows) = dash_grid_metrics(size);
    if ly < DASH_GRID_TOP || ly >= size.h - DASH_LENS_BAR_H {
        return None;
    }
    let rx = lx - grid_x;
    let ry = ly - DASH_GRID_TOP;
    if rx < 0 || ry < 0 {
        return None;
    }
    let col = (rx / DASH_CELL_W) as usize;
    let row = (ry / DASH_CELL_H) as usize;
    if col >= cols || row >= visible_rows {
        return None;
    }
    let idx = (scroll_row + row) * cols + col;
    (idx < total_items).then_some(idx)
}

fn hit_test_hud_row(ly: i32, count: usize) -> Option<usize> {
    if count == 0 || ly < 62 {
        return None;
    }
    let idx = ((ly - 62) / HUD_ROW_H) as usize;
    (idx < count).then_some(idx)
}

fn hit_test_switcher_item(size: Size<i32, Logical>, lx: i32, ly: i32, count: usize) -> Option<usize> {
    if count == 0 || !(26..106).contains(&ly) {
        return None;
    }
    let tile = 80;
    let step = 96;
    let total_w = (count as i32) * step - (step - tile);
    let start_x = ((size.w - total_w) / 2).max(16);
    if lx < start_x {
        return None;
    }
    let rel = lx - start_x;
    let idx = (rel / step) as usize;
    let within = rel % step;
    (idx < count && within < tile).then_some(idx)
}

fn hit_test_dialog_close(lx: i32, ly: i32) -> bool {
    let dx = lx - 20;
    let dy = ly - 20;
    dx * dx + dy * dy <= 14 * 14
}

fn hit_test_session_button(size: Size<i32, Logical>, lx: i32, ly: i32) -> Option<usize> {
    if !(56..124).contains(&ly) {
        return None;
    }
    let spacing = (size.w - 40) / (SESSION_BUTTON_COUNT as i32);
    for i in 0..SESSION_BUTTON_COUNT {
        let cx = 20 + (i as i32) * spacing + spacing / 2;
        let dx = lx - cx;
        let dy = ly - 88;
        if dx * dx + dy * dy <= 32 * 32 {
            return Some(i);
        }
    }
    None
}

fn draw_dialog_close_button(pixmap: &mut Pixmap, hovered: bool, assets: &mut AssetCache) {
    let file = if hovered {
        "dialog_close_highlight.png"
    } else {
        "dialog_close.png"
    };
    if let Some(img) = load_unity_resource(assets, file, 24, 24) {
        let w = pixmap.width() as i32;
        let h = pixmap.height() as i32;
        assets::blit_rgba(pixmap.data_mut(), w, h, &img, 8, 8, 1.0);
        return;
    }

    let cx = 20.0;
    let cy = 20.0;
    if let Some(circle) = PathBuilder::from_circle(cx, cy, 10.0) {
        let mut fill = Paint::default();
        fill.set_color(if hovered {
            Color::from_rgba8(0xdd, 0x48, 0x14, 0xff)
        } else {
            Color::from_rgba8(0x18, 0x12, 0x16, 0xe8)
        });
        fill.anti_alias = true;
        pixmap.fill_path(&circle, &fill, FillRule::Winding, SkTransform::identity(), None);

        let mut stroke_paint = Paint::default();
        stroke_paint.set_color(Color::WHITE);
        stroke_paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.5,
            ..Stroke::default()
        };
        pixmap.stroke_path(&circle, &stroke_paint, &stroke, SkTransform::identity(), None);
    }

    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.0, cy - 4.0);
    pb.line_to(cx + 4.0, cy + 4.0);
    pb.move_to(cx + 4.0, cy - 4.0);
    pb.line_to(cx - 4.0, cy + 4.0);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(Color::WHITE);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.6,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, SkTransform::identity(), None);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_shortcut_column(
    buf: &mut [u8],
    stride: usize,
    buf_w: i32,
    buf_h: i32,
    x: i32,
    mut y: i32,
    col_w: i32,
    key_w: i32,
    sections: &[(&str, &[(&str, &str)])],
) {
    for (title, rows) in sections {
        assets::draw_text(
            buf,
            stride,
            buf_w,
            buf_h,
            title,
            x,
            y,
            16.0,
            true,
            [255, 255, 255, 255],
            x + col_w,
        );
        y += 28;
        for (shortcut, desc) in *rows {
            if y + 18 > buf_h - 14 {
                return;
            }
            assets::draw_text(
                buf,
                stride,
                buf_w,
                buf_h,
                shortcut,
                x,
                y,
                12.5,
                true,
                [255, 255, 255, 245],
                x + key_w - 6,
            );
            assets::draw_text(
                buf,
                stride,
                buf_w,
                buf_h,
                desc,
                x + key_w,
                y,
                12.5,
                false,
                [0xd8, 0xd0, 0xd6, 235],
                x + col_w,
            );
            y += 21;
        }
        y += 18;
    }
}

fn draw_search_glyph(pixmap: &mut Pixmap, cx: f32, cy: f32) {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(0xe6, 0xde, 0xe4, 0xdd));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 1.8,
        ..Stroke::default()
    };
    if let Some(ring) = PathBuilder::from_circle(cx - 2.0, cy - 2.0, 6.2) {
        pixmap.stroke_path(&ring, &paint, &stroke, SkTransform::identity(), None);
    }
    let mut pb = PathBuilder::new();
    pb.move_to(cx + 2.5, cy + 2.5);
    pb.line_to(cx + 7.5, cy + 7.5);
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &paint, &stroke, SkTransform::identity(), None);
    }
}

fn draw_fallback_app_tile(pixmap: &mut Pixmap, x: i32, y: i32, size: i32, name: &str) {
    assets::fill_rounded_rect(
        pixmap,
        x as f32,
        y as f32,
        size as f32,
        size as f32,
        8.0,
        Color::from_rgba8(0x5e, 0x27, 0x50, 0xe8),
    );
    let ch = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('A')
        .to_uppercase()
        .to_string();
    let tw = assets::measure_text(&ch, 22.0, true);
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let stride = (pw as usize) * 4;
    assets::draw_text(
        pixmap.data_mut(),
        stride,
        pw,
        ph,
        &ch,
        x + (size - tw) / 2,
        y + (size - 24) / 2,
        22.0,
        true,
        [255, 255, 255, 255],
        x + size,
    );
}

fn draw_session_icon_fallback(pixmap: &mut Pixmap, cx: f32, cy: f32, idx: usize, active: bool) {
    if let Some(circle) = PathBuilder::from_circle(cx, cy, 25.0) {
        let mut fill = Paint::default();
        fill.set_color(if active {
            Color::from_rgba8(0xdd, 0x48, 0x14, 0xff)
        } else {
            Color::from_rgba8(0x3a, 0x24, 0x34, 0xe0)
        });
        fill.anti_alias = true;
        pixmap.fill_path(&circle, &fill, FillRule::Winding, SkTransform::identity(), None);

        let mut stroke_paint = Paint::default();
        stroke_paint.set_color(Color::from_rgba8(255, 255, 255, if active { 230 } else { 110 }));
        stroke_paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.4,
            ..Stroke::default()
        };
        pixmap.stroke_path(&circle, &stroke_paint, &stroke, SkTransform::identity(), None);
    }
    let ch = match idx {
        0 => "L",
        1 => "Z",
        2 => "R",
        3 => "P",
        _ => "O",
    };
    let tw = assets::measure_text(ch, 18.0, true);
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let stride = (pw as usize) * 4;
    assets::draw_text(
        pixmap.data_mut(),
        stride,
        pw,
        ph,
        ch,
        cx as i32 - tw / 2,
        cy as i32 - 10,
        18.0,
        true,
        [255, 255, 255, 255],
        pw,
    );
}

fn fill_rect_rgba(pixmap: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4]) {
    if w <= 0 || h <= 0 {
        return;
    }
    let Some(rect) = SkRect::from_xywh(x as f32, y as f32, w as f32, h as f32) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
    paint.anti_alias = false;
    pixmap.fill_rect(rect, &paint, SkTransform::identity(), None);
}

fn point_in_rect(pos: Point<f64, Logical>, rect: Rectangle<i32, Logical>) -> bool {
    pos.x >= rect.loc.x as f64
        && pos.x < (rect.loc.x + rect.size.w) as f64
        && pos.y >= rect.loc.y as f64
        && pos.y < (rect.loc.y + rect.size.h) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_catalog() -> AppCatalog {
        let make = |id: &str, name: &str, exec: &str, cats: &[&str]| DesktopApp {
            id: id.into(),
            name: name.into(),
            generic_name: String::new(),
            comment: String::new(),
            exec: exec.into(),
            icon: String::new(),
            wm_class: String::new(),
            categories: cats.iter().map(|s| (*s).to_string()).collect(),
            terminal: false,
            desktop_path: PathBuf::from(format!("/usr/share/applications/{id}")),
        };
        AppCatalog {
            apps: vec![
                make("firefox.desktop", "Firefox Web Browser", "firefox", &["Network"]),
                make("files.desktop", "Files", "nautilus", &["Utility"]),
                make("vlc.desktop", "VLC Media Player", "vlc", &["Video", "Audio"]),
            ],
            favorites: vec!["firefox.desktop".into()],
        }
    }

    #[test]
    fn overlay_blur_rects_match_unity_geometry() {
        let out = Size::from((1280, 800));
        let dash_normal = ShellOverlay::Dash {
            maximized: false,
            query: String::new(),
            lens: 0,
            selected: 0,
        };
        assert_eq!(
            OverlayState::overlay_rect(&dash_normal, out, 0),
            Some(Rectangle::new(
                Point::from((LAUNCHER_WIDTH, PANEL_HEIGHT)),
                Size::from((660, 680)),
            ))
        );

        let dash_max = ShellOverlay::Dash {
            maximized: true,
            query: String::new(),
            lens: 0,
            selected: 0,
        };
        assert_eq!(
            OverlayState::overlay_rect(&dash_max, out, 0),
            Some(Rectangle::new(
                Point::from((LAUNCHER_WIDTH, PANEL_HEIGHT)),
                Size::from((1280 - LAUNCHER_WIDTH, 800 - PANEL_HEIGHT)),
            ))
        );

        let hud = ShellOverlay::Hud {
            query: "save".into(),
            selected: 0,
        };
        let hud_rect = OverlayState::overlay_rect(&hud, out, 3).unwrap();
        assert_eq!(hud_rect.loc, Point::from((LAUNCHER_WIDTH, PANEL_HEIGHT)));
        assert_eq!(hud_rect.size.w, 760);
        assert_eq!(hud_rect.size.h, 62 + 3 * HUD_ROW_H + 10);

        let shortcuts_rect = OverlayState::overlay_rect(&ShellOverlay::Shortcuts, out, 0).unwrap();
        assert_eq!(shortcuts_rect.size, Size::from((920, 580)));
    }

    #[test]
    fn dash_keyboard_search_navigation_and_launch() {
        let mut st = OverlayState::new();
        let catalog = test_catalog();
        let services = SystemServices::start();
        let mut overlay = ShellOverlay::Dash {
            maximized: false,
            query: String::new(),
            lens: 0,
            selected: 0,
        };

        // Type "vl" -> filters down to VLC Media Player.
        assert_eq!(
            st.handle_key(&mut overlay, keysyms::KEY_v, Some('v'), &catalog, None, &services, &[]),
            ShellCommand::Consumed
        );
        assert_eq!(
            st.handle_key(&mut overlay, keysyms::KEY_l, Some('l'), &catalog, None, &services, &[]),
            ShellCommand::Consumed
        );
        if let ShellOverlay::Dash { query, .. } = &overlay {
            assert_eq!(query, "vl");
        } else {
            panic!("expected Dash");
        }

        // Press Enter -> launches VLC and closes Dash.
        let cmd = st.handle_key(
            &mut overlay,
            keysyms::KEY_Return,
            None,
            &catalog,
            None,
            &services,
            &[],
        );
        assert_eq!(
            cmd,
            ShellCommand::LaunchApp {
                exec: "vlc".into(),
                terminal: false,
            }
        );
        assert_eq!(overlay, ShellOverlay::None);
    }

    #[test]
    fn hud_combines_menu_commands_and_apps_with_fuzzy_search() {
        let catalog = test_catalog();
        let menu = WindowMenuData {
            window_id: 7,
            top_items: Vec::new(),
            flat_commands: vec![
                HudCommand {
                    title: "Save As...".into(),
                    breadcrumb: "File > Save As...".into(),
                    action: Some("win.save-as".into()),
                    dbusmenu_id: None,
                    service: "org.gnome.gedit".into(),
                    path: "/org/gnome/gedit/window/1".into(),
                    is_gtk: true,
                },
                HudCommand {
                    title: "Quit".into(),
                    breadcrumb: "File > Quit".into(),
                    action: Some("app.quit".into()),
                    dbusmenu_id: None,
                    service: "org.gnome.gedit".into(),
                    path: "/org/gnome/gedit".into(),
                    is_gtk: true,
                },
            ],
        };

        let results = OverlayState::hud_results("sav", Some(&menu), &catalog);
        assert!(!results.is_empty());
        assert_eq!(results[0].title(), "Save As...");
        assert_eq!(results[0].breadcrumb(), "File > Save As...");
    }
}
