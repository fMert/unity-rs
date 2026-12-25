// SPDX-License-Identifier: GPL-3.0-or-later
//! Authentic Unity 7 Left Launcher (`64px` width, from `y = PANEL_HEIGHT` to `output_h`):
//! - Translucent Chameleon Aubergine glass over 0-copy GPU blur + 1px white/14% right hairline
//! - 52×52 Unity 7 squircle tiles using real `launcher_icon_*` & `launcher_bfb.png` assets
//! - BFB Dash button at top, pinned favorites + deduplicated running apps, Workspace Switcher & Trash at bottom
//! - Left-edge running window pips (1, 2, 3), right-edge active arrow, `Super+1..9` badges
//! - Hover tooltip pill and right-click Quicklist popup menu

use super::{
    apps::AppCatalog,
    assets::{self, AssetCache},
    chameleon_glass_rgba, load_unity_resource, pixmap_to_memory_buffer, ShellCommand, ShellLayer,
    ShellPopupLayer, ShellWindowSnapshot, BTN_LEFT, BTN_RIGHT, LAUNCHER_WIDTH, PANEL_HEIGHT,
};
use smithay::{
    backend::renderer::element::memory::MemoryRenderBuffer,
    utils::{Logical, Point, Rectangle, Size},
};
use std::collections::HashSet;
use tiny_skia::{
    Color, FillRule, Paint, PathBuilder, Pixmap, Rect as SkRect, Stroke, Transform as SkTransform,
};

pub const TILE_SIZE: i32 = 52;
pub const TILE_X: i32 = (LAUNCHER_WIDTH - TILE_SIZE) / 2;
pub const TILE_GAP: i32 = 6;
pub const TILE_STEP: i32 = TILE_SIZE + TILE_GAP;

const QUICKLIST_ROW_H: i32 = 26;
const QUICKLIST_SEP_H: i32 = 9;
const QUICKLIST_PAD_Y: i32 = 5;
const QUICKLIST_MIN_W: i32 = 178;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherSlotKind {
    Bfb,
    App {
        desktop_id: String,
        app_id: String,
        icon_name: String,
        exec: String,
        terminal: bool,
        pinned: bool,
        window_ids: Vec<u64>,
        active: bool,
        shortcut_digit: Option<u8>,
    },
    WorkspaceSwitcher,
    Trash,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherSlot {
    pub label: String,
    pub rect: Rectangle<i32, Logical>,
    pub kind: LauncherSlotKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherAction {
    Command(ShellCommand),
    ToggleDash,
}

#[derive(Debug, Clone)]
struct QuicklistItem {
    label: String,
    bold: bool,
    enabled: bool,
    is_separator: bool,
    y: i32,
    h: i32,
    kind: QuicklistItemKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QuicklistItemKind {
    Header,
    Separator,
    NewWindow { exec: String, terminal: bool },
    TogglePin { desktop_id: String, pinned: bool },
    Quit { window_id: u64 },
}

#[derive(Debug, Clone)]
struct QuicklistPopup {
    rect: Rectangle<i32, Logical>,
    items: Vec<QuicklistItem>,
    hovered_row: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LauncherCacheKey {
    height: i32,
    chameleon: [u8; 3],
    slots: Vec<LauncherSlot>,
    hovered_idx: Option<usize>,
    super_held: bool,
    dash_open: bool,
    expo_active: bool,
    active_workspace: (u8, u8),
}

pub struct LauncherState {
    slots: Vec<LauncherSlot>,
    hovered_idx: Option<usize>,
    quicklist: Option<QuicklistPopup>,
    cached_key: Option<LauncherCacheKey>,
    cached_buf: Option<MemoryRenderBuffer>,
}

impl Default for LauncherState {
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherState {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            hovered_idx: None,
            quicklist: None,
            cached_key: None,
            cached_buf: None,
        }
    }

    #[allow(dead_code)]
    pub fn has_popup(&self) -> bool {
        self.quicklist.is_some()
    }

    pub fn close_popup(&mut self) -> bool {
        self.quicklist.take().is_some()
    }

    #[allow(dead_code)]
    pub fn slots(&self) -> &[LauncherSlot] {
        &self.slots
    }

    pub fn wants_pointer(&self, pos: Point<f64, Logical>, output_size: Size<i32, Logical>) -> bool {
        if pos.x >= 0.0
            && pos.x < LAUNCHER_WIDTH as f64
            && pos.y >= PANEL_HEIGHT as f64
            && pos.y < output_size.h as f64
        {
            return true;
        }
        if let Some(ql) = &self.quicklist {
            if point_in_rect(pos, ql.rect) {
                return true;
            }
        }
        false
    }

    /// Build the ordered Unity 7 launcher slots for the given output height, catalog, and windows.
    pub fn build_slots(
        output_h: i32,
        catalog: &AppCatalog,
        windows: &[ShellWindowSnapshot],
    ) -> Vec<LauncherSlot> {
        let launcher_h = (output_h - PANEL_HEIGHT).max(TILE_STEP * 3);
        let mut slots = Vec::new();

        // 1. Top BFB (Ubuntu Dash button).
        slots.push(LauncherSlot {
            label: "Search your computer".to_string(),
            rect: Rectangle::new(
                Point::from((TILE_X, PANEL_HEIGHT + TILE_GAP)),
                Size::from((TILE_SIZE, TILE_SIZE)),
            ),
            kind: LauncherSlotKind::Bfb,
        });

        // Bottom-anchored positions (Trash at bottom, Workspace Switcher directly above).
        let trash_y = PANEL_HEIGHT + launcher_h - TILE_GAP - TILE_SIZE;
        let expo_y = trash_y - TILE_STEP;
        let max_app_bottom = expo_y - TILE_GAP;

        // 2. Group running windows by canonical key (matched desktop_id or lowercased app_id).
        let mut pinned_keys = HashSet::new();
        let mut app_entries: Vec<(String, String, String, String, String, bool, bool)> = Vec::new();

        for fav_id in &catalog.favorites {
            if let Some(app) = catalog.find_by_app_id(fav_id) {
                let key = app.id.to_ascii_lowercase();
                if pinned_keys.insert(key) {
                    app_entries.push((
                        app.id.clone(),
                        app.id.clone(),
                        app.name.clone(),
                        app.icon.clone(),
                        app.exec.clone(),
                        app.terminal,
                        true,
                    ));
                }
            }
        }

        // Collect running non-favorite apps.
        let mut seen_keys = pinned_keys;
        for win in windows {
            if win.app_id == "unity-wayland-shell" {
                continue;
            }
            if let Some(app) = catalog.find_by_app_id(&win.app_id) {
                let key = app.id.to_ascii_lowercase();
                if seen_keys.insert(key) {
                    app_entries.push((
                        app.id.clone(),
                        win.app_id.clone(),
                        app.name.clone(),
                        app.icon.clone(),
                        app.exec.clone(),
                        app.terminal,
                        false,
                    ));
                }
            } else {
                let fallback_id = if win.app_id.trim().is_empty() {
                    format!("window-{}", win.id)
                } else {
                    win.app_id.clone()
                };
                let key = fallback_id.to_ascii_lowercase();
                if seen_keys.insert(key) {
                    let label = if !win.title.trim().is_empty() {
                        win.title.clone()
                    } else {
                        fallback_id.clone()
                    };
                    app_entries.push((
                        fallback_id.clone(),
                        win.app_id.clone(),
                        label,
                        win.app_id.clone(),
                        String::new(),
                        false,
                        false,
                    ));
                }
            }
        }

        let mut y = PANEL_HEIGHT + TILE_GAP + TILE_STEP;
        for (app_idx, (desktop_id, app_id, name, icon_name, exec, terminal, pinned)) in
            app_entries.into_iter().enumerate()
        {
            if y + TILE_SIZE > max_app_bottom {
                break;
            }
            let mut win_ids = Vec::new();
            let mut active = false;
            for win in windows {
                if window_matches_slot(win, &desktop_id, &app_id, catalog) {
                    win_ids.push(win.id);
                    if win.active && !win.minimized {
                        active = true;
                    }
                }
            }
            let shortcut_digit = if app_idx < 9 {
                Some((app_idx + 1) as u8)
            } else {
                None
            };
            slots.push(LauncherSlot {
                label: name,
                rect: Rectangle::new(Point::from((TILE_X, y)), Size::from((TILE_SIZE, TILE_SIZE))),
                kind: LauncherSlotKind::App {
                    desktop_id,
                    app_id,
                    icon_name,
                    exec,
                    terminal,
                    pinned,
                    window_ids: win_ids,
                    active,
                    shortcut_digit,
                },
            });
            y += TILE_STEP;
        }

        // 3. Bottom pinned icons: Workspace Switcher & Trash.
        slots.push(LauncherSlot {
            label: "Workspace Switcher".to_string(),
            rect: Rectangle::new(
                Point::from((TILE_X, expo_y)),
                Size::from((TILE_SIZE, TILE_SIZE)),
            ),
            kind: LauncherSlotKind::WorkspaceSwitcher,
        });
        slots.push(LauncherSlot {
            label: "Trash".to_string(),
            rect: Rectangle::new(
                Point::from((TILE_X, trash_y)),
                Size::from((TILE_SIZE, TILE_SIZE)),
            ),
            kind: LauncherSlotKind::Trash,
        });

        slots
    }

    pub fn sync_slots(
        &mut self,
        output_h: i32,
        catalog: &AppCatalog,
        windows: &[ShellWindowSnapshot],
    ) {
        self.slots = Self::build_slots(output_h, catalog, windows);
        if self.hovered_idx.is_some_and(|i| i >= self.slots.len()) {
            self.hovered_idx = None;
        }
    }

    pub fn hit_test_slot(&self, pos: Point<f64, Logical>) -> Option<usize> {
        if pos.x < 0.0 || pos.x >= LAUNCHER_WIDTH as f64 {
            return None;
        }
        self.slots
            .iter()
            .position(|slot| point_in_rect(pos, slot.rect))
    }

    /// Activate app slot `1..=9` (0-based `0..9` or 1-based? Supports 1-based `1..=9` from Super+1..9;
    /// if `slot == 0`, maps to first app slot as well for safety).
    pub fn activate_app_slot(
        &mut self,
        slot_num: usize,
        catalog: &AppCatalog,
        windows: &[ShellWindowSnapshot],
        output_h: i32,
    ) -> ShellCommand {
        self.sync_slots(output_h, catalog, windows);
        let target_digit = if slot_num == 0 { 1 } else { slot_num } as u8;
        let found = self.slots.iter().find(|s| {
            matches!(
                s.kind,
                LauncherSlotKind::App {
                    shortcut_digit: Some(d),
                    ..
                } if d == target_digit
            )
        });
        match found {
            Some(slot) => activate_slot_command(slot),
            None => ShellCommand::None,
        }
    }

    pub fn handle_motion(
        &mut self,
        pos: Point<f64, Logical>,
        output_size: Size<i32, Logical>,
        catalog: &AppCatalog,
        windows: &[ShellWindowSnapshot],
    ) -> bool {
        self.sync_slots(output_size.h, catalog, windows);

        let mut changed = false;
        if let Some(ql) = &mut self.quicklist {
            let new_row = if point_in_rect(pos, ql.rect) {
                let ly = pos.y as i32 - ql.rect.loc.y;
                ql.items
                    .iter()
                    .position(|it| !it.is_separator && it.enabled && ly >= it.y && ly < it.y + it.h)
            } else {
                None
            };
            if ql.hovered_row != new_row {
                ql.hovered_row = new_row;
                changed = true;
            }
        }

        let new_hover = self.hit_test_slot(pos);
        if self.hovered_idx != new_hover {
            self.hovered_idx = new_hover;
            changed = true;
        }
        changed
    }

    pub fn handle_button(
        &mut self,
        pos: Point<f64, Logical>,
        button: u32,
        pressed: bool,
        output_size: Size<i32, Logical>,
        catalog: &mut AppCatalog,
        windows: &[ShellWindowSnapshot],
    ) -> Option<LauncherAction> {
        self.sync_slots(output_size.h, catalog, windows);

        // 1. Click inside Quicklist popup.
        if let Some(ql) = self.quicklist.clone() {
            if point_in_rect(pos, ql.rect) {
                if !pressed {
                    return Some(LauncherAction::Command(ShellCommand::Consumed));
                }
                let ly = pos.y as i32 - ql.rect.loc.y;
                if let Some(item) = ql
                    .items
                    .iter()
                    .find(|it| !it.is_separator && it.enabled && ly >= it.y && ly < it.y + it.h)
                {
                    let cmd = match &item.kind {
                        QuicklistItemKind::NewWindow { exec, terminal } => {
                            if exec.is_empty() {
                                ShellCommand::Consumed
                            } else {
                                ShellCommand::LaunchApp {
                                    exec: exec.clone(),
                                    terminal: *terminal,
                                }
                            }
                        }
                        QuicklistItemKind::TogglePin { desktop_id, pinned } => {
                            if *pinned {
                                catalog
                                    .favorites
                                    .retain(|id| !id.eq_ignore_ascii_case(desktop_id));
                            } else if !catalog
                                .favorites
                                .iter()
                                .any(|id| id.eq_ignore_ascii_case(desktop_id))
                            {
                                catalog.favorites.push(desktop_id.clone());
                            }
                            ShellCommand::Consumed
                        }
                        QuicklistItemKind::Quit { window_id } => {
                            ShellCommand::CloseWindow(*window_id)
                        }
                        QuicklistItemKind::Header | QuicklistItemKind::Separator => {
                            ShellCommand::Consumed
                        }
                    };
                    self.quicklist = None;
                    return Some(LauncherAction::Command(cmd));
                }
                return Some(LauncherAction::Command(ShellCommand::Consumed));
            } else if pressed {
                self.quicklist = None;
                // If click was outside launcher too, consume to dismiss popup.
                if pos.x >= LAUNCHER_WIDTH as f64 || pos.y < PANEL_HEIGHT as f64 {
                    return Some(LauncherAction::Command(ShellCommand::Consumed));
                }
            }
        }

        // 2. Click inside Launcher strip.
        let in_launcher = pos.x >= 0.0
            && pos.x < LAUNCHER_WIDTH as f64
            && pos.y >= PANEL_HEIGHT as f64
            && pos.y < output_size.h as f64;
        if !in_launcher {
            return None;
        }
        if !pressed {
            return Some(LauncherAction::Command(ShellCommand::Consumed));
        }

        let Some(slot_idx) = self.hit_test_slot(pos) else {
            return Some(LauncherAction::Command(ShellCommand::Consumed));
        };
        let slot = self.slots[slot_idx].clone();

        if button == BTN_RIGHT {
            if let LauncherSlotKind::App {
                desktop_id,
                exec,
                terminal,
                pinned,
                window_ids,
                ..
            } = &slot.kind
            {
                self.quicklist = Some(build_quicklist_popup(
                    &slot.label,
                    slot.rect,
                    output_size,
                    desktop_id,
                    exec,
                    *terminal,
                    *pinned,
                    window_ids.first().copied(),
                ));
            }
            return Some(LauncherAction::Command(ShellCommand::Consumed));
        }

        if button == BTN_LEFT {
            return match slot.kind {
                LauncherSlotKind::Bfb => Some(LauncherAction::ToggleDash),
                _ => Some(LauncherAction::Command(activate_slot_command(&slot))),
            };
        }

        Some(LauncherAction::Command(ShellCommand::Consumed))
    }

    /// Render the launcher glass strip (cached) plus optional floating Quicklist or Tooltip popup.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        output_size: Size<i32, Logical>,
        chameleon: [u8; 3],
        catalog: &AppCatalog,
        windows: &[ShellWindowSnapshot],
        active_workspace: (u8, u8),
        super_held: bool,
        dash_open: bool,
        expo_active: bool,
        allow_tooltip: bool,
        assets: &mut AssetCache,
    ) -> (ShellLayer, Option<ShellPopupLayer>) {
        self.sync_slots(output_size.h, catalog, windows);
        let h = (output_size.h - PANEL_HEIGHT).max(1);

        let key = LauncherCacheKey {
            height: h,
            chameleon,
            slots: self.slots.clone(),
            hovered_idx: self.hovered_idx,
            super_held,
            dash_open,
            expo_active,
            active_workspace,
        };

        if self.cached_key.as_ref() != Some(&key) || self.cached_buf.is_none() {
            let buf = self.rasterize_launcher(
                h,
                chameleon,
                active_workspace,
                super_held,
                dash_open,
                expo_active,
                assets,
            );
            self.cached_key = Some(key);
            self.cached_buf = Some(buf);
        }

        let launcher_rect = Rectangle::new(
            Point::from((0, PANEL_HEIGHT)),
            Size::from((LAUNCHER_WIDTH, h)),
        );
        let launcher_layer = (
            launcher_rect,
            self.cached_buf.as_ref().unwrap().clone(),
            true,
        );

        let popup = if let Some(ql) = &self.quicklist {
            render_quicklist_popup(ql)
        } else if allow_tooltip {
            self.hovered_idx
                .and_then(|idx| self.slots.get(idx))
                .and_then(|slot| render_tooltip_pill(slot, output_size))
        } else {
            None
        };

        (launcher_layer, popup)
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_launcher(
        &self,
        height: i32,
        chameleon: [u8; 3],
        active_workspace: (u8, u8),
        super_held: bool,
        dash_open: bool,
        expo_active: bool,
        assets: &mut AssetCache,
    ) -> MemoryRenderBuffer {
        let mut pixmap = Pixmap::new(LAUNCHER_WIDTH as u32, height as u32).unwrap();

        // Translucent Chameleon Aubergine tint over GPU blur.
        pixmap.fill(chameleon_glass_rgba(chameleon, 184));

        // Subtle left edge shadow and crisp 1px white/14% right hairline border.
        fill_rect_rgba(&mut pixmap, 0, 0, 1, height, [0, 0, 0, 65]);
        fill_rect_rgba(
            &mut pixmap,
            LAUNCHER_WIDTH - 1,
            0,
            1,
            height,
            [255, 255, 255, 36],
        );

        let icon_back = load_unity_resource(assets, "launcher_icon_back_54.svg", 52, 52);
        let icon_edge = load_unity_resource(assets, "launcher_icon_edge_54.svg", 52, 52);
        let icon_shine = load_unity_resource(assets, "launcher_icon_shine_54.svg", 52, 52);
        let icon_glow = load_unity_resource(assets, "launcher_icon_glow_62.png", 62, 62)
            .or_else(|| load_unity_resource(assets, "round_glow_62x62.png", 62, 62));

        for (idx, slot) in self.slots.iter().enumerate() {
            let local_y = slot.rect.loc.y - PANEL_HEIGHT;
            if local_y + TILE_SIZE < 0 || local_y > height {
                continue;
            }
            let hovered = self.hovered_idx == Some(idx);

            match &slot.kind {
                LauncherSlotKind::Bfb => {
                    if dash_open || hovered {
                        if let Some(glow) = &icon_glow {
                            let alpha = if dash_open { 0.85 } else { 0.40 };
                            assets::blit_rgba(
                                pixmap.data_mut(),
                                LAUNCHER_WIDTH,
                                height,
                                glow,
                                TILE_X - 5,
                                local_y - 5,
                                alpha,
                            );
                        } else {
                            assets::fill_rounded_rect(
                                &mut pixmap,
                                TILE_X as f32 - 2.0,
                                local_y as f32 - 2.0,
                                TILE_SIZE as f32 + 4.0,
                                TILE_SIZE as f32 + 4.0,
                                9.0,
                                Color::from_rgba8(0xdd, 0x48, 0x14, if dash_open { 110 } else { 55 }),
                            );
                        }
                    }

                    // Squircle base.
                    draw_squircle_back(
                        &mut pixmap,
                        TILE_X,
                        local_y,
                        icon_back.as_ref(),
                        Color::from_rgba8(0x63, 0x26, 0x4b, 0xeb),
                    );

                    // Ubuntu BFB logo.
                    if let Some(bfb) = load_unity_resource(assets, "launcher_bfb.png", 38, 38) {
                        assets::blit_rgba(
                            pixmap.data_mut(),
                            LAUNCHER_WIDTH,
                            height,
                            &bfb,
                            TILE_X + 7,
                            local_y + 7,
                            1.0,
                        );
                    } else {
                        draw_ubuntu_cof_fallback(
                            &mut pixmap,
                            TILE_X as f32 + TILE_SIZE as f32 * 0.5,
                            local_y as f32 + TILE_SIZE as f32 * 0.5,
                        );
                    }

                    draw_squircle_overlay(
                        &mut pixmap,
                        TILE_X,
                        local_y,
                        icon_edge.as_ref(),
                        icon_shine.as_ref(),
                    );
                }
                LauncherSlotKind::App {
                    icon_name,
                    window_ids,
                    active,
                    shortcut_digit,
                    ..
                } => {
                    let running = !window_ids.is_empty();
                    if *active || hovered {
                        if let Some(glow) = &icon_glow {
                            let alpha = if *active { 0.65 } else { 0.35 };
                            assets::blit_rgba(
                                pixmap.data_mut(),
                                LAUNCHER_WIDTH,
                                height,
                                glow,
                                TILE_X - 5,
                                local_y - 5,
                                alpha,
                            );
                        }
                    }

                    let tile_tint = if *active {
                        Color::from_rgba8(0x52, 0x3a, 0x4a, 0xd8)
                    } else if running {
                        Color::from_rgba8(0x3f, 0x2b, 0x38, 0xc8)
                    } else if hovered {
                        Color::from_rgba8(0x4b, 0x35, 0x44, 0xbe)
                    } else {
                        Color::from_rgba8(0x2a, 0x19, 0x24, 0x98)
                    };
                    draw_squircle_back(&mut pixmap, TILE_X, local_y, icon_back.as_ref(), tile_tint);

                    if let Some(img) = assets.load_icon(icon_name, 38) {
                        assets::blit_rgba(
                            pixmap.data_mut(),
                            LAUNCHER_WIDTH,
                            height,
                            &img,
                            TILE_X + 7,
                            local_y + 7,
                            1.0,
                        );
                    } else {
                        draw_monogram_icon(&mut pixmap, TILE_X + 6, local_y + 6, 40, &slot.label);
                    }

                    draw_squircle_overlay(
                        &mut pixmap,
                        TILE_X,
                        local_y,
                        icon_edge.as_ref(),
                        icon_shine.as_ref(),
                    );

                    // Left-edge running indicator pips (1, 2, or 3).
                    if running {
                        draw_running_pips(
                            &mut pixmap,
                            local_y,
                            window_ids.len().min(3),
                            assets,
                        );
                    }

                    // Right-edge active arrow for focused application.
                    if *active {
                        draw_active_arrow(&mut pixmap, local_y, assets);
                    }

                    // Super+1..9 shortcut badge when Super is held.
                    if super_held {
                        if let Some(digit) = shortcut_digit {
                            draw_shortcut_badge(&mut pixmap, TILE_X + 16, local_y + 16, *digit);
                        }
                    }
                }
                LauncherSlotKind::WorkspaceSwitcher => {
                    let tint = if expo_active {
                        Color::from_rgba8(0x6e, 0x2a, 0x16, 0xe8)
                    } else if hovered {
                        Color::from_rgba8(0x4d, 0x34, 0x46, 0xd8)
                    } else {
                        Color::from_rgba8(0x32, 0x20, 0x2c, 0xc8)
                    };
                    draw_squircle_back(&mut pixmap, TILE_X, local_y, icon_back.as_ref(), tint);
                    draw_workspace_grid_icon(&mut pixmap, TILE_X + 10, local_y + 12, active_workspace);
                    draw_squircle_overlay(
                        &mut pixmap,
                        TILE_X,
                        local_y,
                        icon_edge.as_ref(),
                        icon_shine.as_ref(),
                    );
                }
                LauncherSlotKind::Trash => {
                    let tint = if hovered {
                        Color::from_rgba8(0x4d, 0x34, 0x46, 0xd8)
                    } else {
                        Color::from_rgba8(0x2c, 0x1b, 0x26, 0xb8)
                    };
                    draw_squircle_back(&mut pixmap, TILE_X, local_y, icon_back.as_ref(), tint);
                    if let Some(trash_img) = assets
                        .load_icon("user-trash", 36)
                        .or_else(|| assets.load_icon("user-trash-full", 36))
                    {
                        assets::blit_rgba(
                            pixmap.data_mut(),
                            LAUNCHER_WIDTH,
                            height,
                            &trash_img,
                            TILE_X + 8,
                            local_y + 8,
                            1.0,
                        );
                    } else {
                        draw_trash_fallback(&mut pixmap, TILE_X as f32 + 26.0, local_y as f32 + 26.0);
                    }
                    draw_squircle_overlay(
                        &mut pixmap,
                        TILE_X,
                        local_y,
                        icon_edge.as_ref(),
                        icon_shine.as_ref(),
                    );
                }
            }
        }

        pixmap_to_memory_buffer(&pixmap)
    }
}

fn activate_slot_command(slot: &LauncherSlot) -> ShellCommand {
    match &slot.kind {
        LauncherSlotKind::Bfb => ShellCommand::Consumed,
        LauncherSlotKind::App {
            exec,
            terminal,
            window_ids,
            ..
        } => match window_ids.len() {
            0 => {
                if exec.is_empty() {
                    ShellCommand::Consumed
                } else {
                    ShellCommand::LaunchApp {
                        exec: exec.clone(),
                        terminal: *terminal,
                    }
                }
            }
            1 => ShellCommand::FocusWindow(window_ids[0]),
            _ => ShellCommand::SpreadWindowGroup(window_ids.clone()),
        },
        LauncherSlotKind::WorkspaceSwitcher => ShellCommand::ToggleExpo,
        LauncherSlotKind::Trash => ShellCommand::LaunchApp {
            exec: "xdg-open trash:///".to_string(),
            terminal: false,
        },
    }
}

fn window_matches_slot(
    win: &ShellWindowSnapshot,
    desktop_id: &str,
    slot_app_id: &str,
    catalog: &AppCatalog,
) -> bool {
    if let Some(app) = catalog.find_by_app_id(&win.app_id) {
        return app.id.eq_ignore_ascii_case(desktop_id);
    }
    if !win.app_id.is_empty() && !slot_app_id.is_empty() {
        return win.app_id.eq_ignore_ascii_case(slot_app_id)
            || win.app_id.eq_ignore_ascii_case(desktop_id);
    }
    desktop_id == format!("window-{}", win.id)
}

#[allow(clippy::too_many_arguments)]
fn build_quicklist_popup(
    app_name: &str,
    tile_rect: Rectangle<i32, Logical>,
    output_size: Size<i32, Logical>,
    desktop_id: &str,
    exec: &str,
    terminal: bool,
    pinned: bool,
    quit_window_id: Option<u64>,
) -> QuicklistPopup {
    let mut items = Vec::new();
    let mut y = QUICKLIST_PAD_Y;

    items.push(QuicklistItem {
        label: app_name.to_string(),
        bold: true,
        enabled: false,
        is_separator: false,
        y,
        h: QUICKLIST_ROW_H,
        kind: QuicklistItemKind::Header,
    });
    y += QUICKLIST_ROW_H;

    items.push(QuicklistItem {
        label: String::new(),
        bold: false,
        enabled: false,
        is_separator: true,
        y,
        h: QUICKLIST_SEP_H,
        kind: QuicklistItemKind::Separator,
    });
    y += QUICKLIST_SEP_H;

    if !exec.is_empty() {
        items.push(QuicklistItem {
            label: "New Window".to_string(),
            bold: false,
            enabled: true,
            is_separator: false,
            y,
            h: QUICKLIST_ROW_H,
            kind: QuicklistItemKind::NewWindow {
                exec: exec.to_string(),
                terminal,
            },
        });
        y += QUICKLIST_ROW_H;
    }

    items.push(QuicklistItem {
        label: if pinned {
            "Unlock from Launcher".to_string()
        } else {
            "Lock to Launcher".to_string()
        },
        bold: false,
        enabled: true,
        is_separator: false,
        y,
        h: QUICKLIST_ROW_H,
        kind: QuicklistItemKind::TogglePin {
            desktop_id: desktop_id.to_string(),
            pinned,
        },
    });
    y += QUICKLIST_ROW_H;

    if let Some(win_id) = quit_window_id {
        items.push(QuicklistItem {
            label: String::new(),
            bold: false,
            enabled: false,
            is_separator: true,
            y,
            h: QUICKLIST_SEP_H,
            kind: QuicklistItemKind::Separator,
        });
        y += QUICKLIST_SEP_H;

        items.push(QuicklistItem {
            label: "Quit".to_string(),
            bold: false,
            enabled: true,
            is_separator: false,
            y,
            h: QUICKLIST_ROW_H,
            kind: QuicklistItemKind::Quit { window_id: win_id },
        });
        y += QUICKLIST_ROW_H;
    }

    let max_tw = items
        .iter()
        .map(|it| assets::measure_text(&it.label, 13.0, it.bold))
        .max()
        .unwrap_or(140);
    let w = (max_tw + 32).max(QUICKLIST_MIN_W);
    let h = y + QUICKLIST_PAD_Y;
    let x = LAUNCHER_WIDTH + 4;
    let top_y = (tile_rect.loc.y + (TILE_SIZE - h) / 2)
        .clamp(PANEL_HEIGHT + 4, (output_size.h - h - 4).max(PANEL_HEIGHT + 4));

    QuicklistPopup {
        rect: Rectangle::new(Point::from((x, top_y)), Size::from((w, h))),
        items,
        hovered_row: None,
    }
}

fn render_quicklist_popup(
    ql: &QuicklistPopup,
) -> Option<(Rectangle<i32, Logical>, MemoryRenderBuffer)> {
    let w = ql.rect.size.w.max(1);
    let h = ql.rect.size.h.max(1);
    let mut pixmap = Pixmap::new(w as u32, h as u32)?;

    assets::fill_rounded_rect(
        &mut pixmap,
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        5.0,
        Color::from_rgba8(0x21, 0x1e, 0x1d, 0xf2),
    );
    assets::stroke_rounded_rect(
        &mut pixmap,
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        5.0,
        1.0,
        Color::from_rgba8(0x5a, 0x56, 0x50, 0xff),
    );

    let stride = (w as usize) * 4;
    for (idx, item) in ql.items.iter().enumerate() {
        if item.is_separator {
            fill_rect_rgba(
                &mut pixmap,
                8,
                item.y + item.h / 2,
                w - 16,
                1,
                [0x4b, 0x47, 0x42, 255],
            );
            continue;
        }
        let hovered = ql.hovered_row == Some(idx) && item.enabled;
        if hovered {
            assets::fill_rounded_rect(
                &mut pixmap,
                3.0,
                item.y as f32 + 1.0,
                (w - 6) as f32,
                (item.h - 2) as f32,
                3.0,
                Color::from_rgba8(0xdd, 0x48, 0x14, 0xff),
            );
        }
        let col = if hovered || item.bold {
            [255, 255, 255, 255]
        } else {
            [0xe8, 0xe4, 0xdc, 255]
        };
        assets::draw_text(
            pixmap.data_mut(),
            stride,
            w,
            h,
            &item.label,
            14,
            item.y + 6,
            13.0,
            item.bold,
            col,
            w - 12,
        );
    }

    Some((ql.rect, pixmap_to_memory_buffer(&pixmap)))
}

fn render_tooltip_pill(
    slot: &LauncherSlot,
    output_size: Size<i32, Logical>,
) -> Option<(Rectangle<i32, Logical>, MemoryRenderBuffer)> {
    if slot.label.is_empty() {
        return None;
    }
    let arrow_w = 7;
    let tw = assets::measure_text(&slot.label, 13.0, false);
    let box_w = (tw + 22).clamp(48, 280);
    let w = arrow_w + box_w;
    let h = 28;
    let x = LAUNCHER_WIDTH + 2;
    let y = (slot.rect.loc.y + (TILE_SIZE - h) / 2)
        .clamp(PANEL_HEIGHT + 2, (output_size.h - h - 2).max(PANEL_HEIGHT + 2));

    let mut pixmap = Pixmap::new(w as u32, h as u32)?;

    // Left pointer triangle + dark rounded pill.
    let mut pb = PathBuilder::new();
    let cy = h as f32 * 0.5;
    pb.move_to(0.0, cy);
    pb.line_to(arrow_w as f32 + 1.0, cy - 5.5);
    pb.line_to(arrow_w as f32 + 1.0, cy + 5.5);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(0x1f, 0x1d, 0x1b, 0xee));
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, SkTransform::identity(), None);
    }

    assets::fill_rounded_rect(
        &mut pixmap,
        arrow_w as f32,
        0.5,
        box_w as f32 - 0.5,
        h as f32 - 1.0,
        5.0,
        Color::from_rgba8(0x1f, 0x1d, 0x1b, 0xee),
    );
    assets::stroke_rounded_rect(
        &mut pixmap,
        arrow_w as f32,
        0.5,
        box_w as f32 - 1.0,
        h as f32 - 1.0,
        5.0,
        1.0,
        Color::from_rgba8(0x56, 0x52, 0x4c, 0xd0),
    );

    let stride = (w as usize) * 4;
    assets::draw_text(
        pixmap.data_mut(),
        stride,
        w,
        h,
        &slot.label,
        arrow_w + 11,
        7,
        13.0,
        false,
        [255, 255, 255, 255],
        w - 8,
    );

    Some((
        Rectangle::new(Point::from((x, y)), Size::from((w, h))),
        pixmap_to_memory_buffer(&pixmap),
    ))
}

fn draw_squircle_back(
    pixmap: &mut Pixmap,
    x: i32,
    y: i32,
    asset: Option<&assets::RgbaImage>,
    fallback_color: Color,
) {
    assets::fill_rounded_rect(
        pixmap,
        x as f32 + 1.0,
        y as f32 + 1.0,
        TILE_SIZE as f32 - 2.0,
        TILE_SIZE as f32 - 2.0,
        7.0,
        fallback_color,
    );
    if let Some(img) = asset {
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        assets::blit_rgba(pixmap.data_mut(), pw, ph, img, x, y, 0.35);
    }
}

fn draw_squircle_overlay(
    pixmap: &mut Pixmap,
    x: i32,
    y: i32,
    edge: Option<&assets::RgbaImage>,
    shine: Option<&assets::RgbaImage>,
) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    if let Some(sh) = shine {
        assets::blit_rgba(pixmap.data_mut(), pw, ph, sh, x, y, 0.45);
    }
    if let Some(ed) = edge {
        assets::blit_rgba(pixmap.data_mut(), pw, ph, ed, x, y, 0.72);
    } else {
        assets::stroke_rounded_rect(
            pixmap,
            x as f32 + 1.0,
            y as f32 + 1.0,
            TILE_SIZE as f32 - 2.0,
            TILE_SIZE as f32 - 2.0,
            7.0,
            1.0,
            Color::from_rgba8(255, 255, 255, 58),
        );
    }
}

fn draw_running_pips(pixmap: &mut Pixmap, tile_y: i32, count: usize, assets: &mut AssetCache) {
    let cy = tile_y + TILE_SIZE / 2;
    if count == 1 {
        if let Some(arrow) = load_unity_resource(assets, "launcher_arrow_ltr_19.svg", 7, 13) {
            let pw = pixmap.width() as i32;
            let ph = pixmap.height() as i32;
            assets::blit_rgba(pixmap.data_mut(), pw, ph, &arrow, 0, cy - 6, 1.0);
            return;
        }
    }

    let mut paint = Paint::default();
    paint.set_color(Color::WHITE);
    paint.anti_alias = true;

    let offsets: &[i32] = match count {
        1 => &[0],
        2 => &[-5, 5],
        _ => &[-8, 0, 8],
    };
    for &dy in offsets {
        let mut pb = PathBuilder::new();
        let py = (cy + dy) as f32;
        pb.move_to(0.0, py - 3.2);
        pb.line_to(5.0, py);
        pb.line_to(0.0, py + 3.2);
        pb.close();
        if let Some(path) = pb.finish() {
            pixmap.fill_path(&path, &paint, FillRule::Winding, SkTransform::identity(), None);
        }
    }
}

fn draw_active_arrow(pixmap: &mut Pixmap, tile_y: i32, assets: &mut AssetCache) {
    let cy = tile_y + TILE_SIZE / 2;
    if let Some(arrow) = load_unity_resource(assets, "launcher_arrow_rtl_19.svg", 7, 13) {
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        assets::blit_rgba(
            pixmap.data_mut(),
            pw,
            ph,
            &arrow,
            LAUNCHER_WIDTH - 7,
            cy - 6,
            1.0,
        );
        return;
    }

    let mut paint = Paint::default();
    paint.set_color(Color::WHITE);
    paint.anti_alias = true;
    let mut pb = PathBuilder::new();
    let py = cy as f32;
    pb.move_to(LAUNCHER_WIDTH as f32, py - 4.0);
    pb.line_to((LAUNCHER_WIDTH - 6) as f32, py);
    pb.line_to(LAUNCHER_WIDTH as f32, py + 4.0);
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint, FillRule::Winding, SkTransform::identity(), None);
    }
}

fn draw_shortcut_badge(pixmap: &mut Pixmap, x: i32, y: i32, digit: u8) {
    let sz = 20;
    assets::fill_rounded_rect(
        pixmap,
        x as f32,
        y as f32,
        sz as f32,
        sz as f32,
        4.0,
        Color::from_rgba8(0x14, 0x0c, 0x12, 0xe4),
    );
    assets::stroke_rounded_rect(
        pixmap,
        x as f32 + 0.5,
        y as f32 + 0.5,
        sz as f32 - 1.0,
        sz as f32 - 1.0,
        4.0,
        1.0,
        Color::from_rgba8(255, 255, 255, 165),
    );
    let text = digit.to_string();
    let tw = assets::measure_text(&text, 13.0, true);
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let stride = (pw as usize) * 4;
    assets::draw_text(
        pixmap.data_mut(),
        stride,
        pw,
        ph,
        &text,
        x + (sz - tw) / 2,
        y + 3,
        13.0,
        true,
        [255, 255, 255, 255],
        x + sz,
    );
}

fn draw_monogram_icon(pixmap: &mut Pixmap, x: i32, y: i32, size: i32, label: &str) {
    const PALETTE: [[u8; 3]; 6] = [
        [0xdd, 0x48, 0x14],
        [0x77, 0x21, 0x6f],
        [0x2c, 0x7a, 0xb8],
        [0x2e, 0x8b, 0x57],
        [0xc4, 0x6b, 0x1c],
        [0x4c, 0x5b, 0xa8],
    ];
    let hash = label.bytes().fold(0usize, |acc, b| acc.wrapping_add(b as usize));
    let rgb = PALETTE[hash % PALETTE.len()];
    assets::fill_rounded_rect(
        pixmap,
        x as f32,
        y as f32,
        size as f32,
        size as f32,
        7.0,
        Color::from_rgba8(rgb[0], rgb[1], rgb[2], 0xff),
    );
    let ch = label
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('A')
        .to_uppercase()
        .to_string();
    let tw = assets::measure_text(&ch, 20.0, true);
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
        y + 10,
        20.0,
        true,
        [255, 255, 255, 255],
        x + size,
    );
}

fn draw_workspace_grid_icon(pixmap: &mut Pixmap, x: i32, y: i32, active: (u8, u8)) {
    let cell_w = 14.0;
    let cell_h = 12.0;
    let gap = 4.0;
    for row in 0..2u8 {
        for col in 0..2u8 {
            let cx = x as f32 + col as f32 * (cell_w + gap);
            let cy = y as f32 + row as f32 * (cell_h + gap);
            let is_active = active == (col, row);
            let fill = if is_active {
                Color::from_rgba8(0xdd, 0x48, 0x14, 0xff)
            } else {
                Color::from_rgba8(0xd8, 0xd4, 0xd0, 0x85)
            };
            assets::fill_rounded_rect(pixmap, cx, cy, cell_w, cell_h, 2.0, fill);
            assets::stroke_rounded_rect(
                pixmap,
                cx,
                cy,
                cell_w,
                cell_h,
                2.0,
                1.0,
                Color::from_rgba8(255, 255, 255, if is_active { 230 } else { 110 }),
            );
        }
    }
}

fn draw_ubuntu_cof_fallback(pixmap: &mut Pixmap, cx: f32, cy: f32) {
    let mut paint = Paint::default();
    paint.set_color(Color::WHITE);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 3.0,
        ..Stroke::default()
    };
    if let Some(ring) = PathBuilder::from_circle(cx, cy, 11.0) {
        pixmap.stroke_path(&ring, &paint, &stroke, SkTransform::identity(), None);
    }
    for deg in [0.0f32, 120.0, 240.0] {
        let rad = deg.to_radians();
        let dx = cx + 13.0 * rad.cos();
        let dy = cy + 13.0 * rad.sin();
        if let Some(dot) = PathBuilder::from_circle(dx, dy, 3.2) {
            pixmap.fill_path(&dot, &paint, FillRule::Winding, SkTransform::identity(), None);
        }
    }
}

fn draw_trash_fallback(pixmap: &mut Pixmap, cx: f32, cy: f32) {
    let col = Color::from_rgba8(0xe2, 0xde, 0xd8, 0xee);
    assets::fill_rounded_rect(pixmap, cx - 10.0, cy - 11.0, 20.0, 3.0, 1.0, col);
    assets::fill_rounded_rect(pixmap, cx - 4.0, cy - 14.0, 8.0, 2.5, 1.0, col);
    assets::stroke_rounded_rect(pixmap, cx - 8.5, cy - 7.0, 17.0, 20.0, 2.5, 1.8, col);
    let mut paint = Paint::default();
    paint.set_color(col);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 1.4,
        ..Stroke::default()
    };
    let mut pb = PathBuilder::new();
    for ox in [-3.5f32, 0.0, 3.5] {
        pb.move_to(cx + ox, cy - 3.0);
        pb.line_to(cx + ox, cy + 9.0);
    }
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &paint, &stroke, SkTransform::identity(), None);
    }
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
    use crate::shell::apps::DesktopApp;
    use std::path::PathBuf;

    fn sample_catalog() -> AppCatalog {
        let make = |id: &str, name: &str, exec: &str| DesktopApp {
            id: id.into(),
            name: name.into(),
            generic_name: String::new(),
            comment: String::new(),
            exec: exec.into(),
            icon: String::new(),
            wm_class: String::new(),
            categories: vec!["Utility".into()],
            terminal: false,
            desktop_path: PathBuf::from(format!("/usr/share/applications/{id}")),
        };
        AppCatalog {
            apps: vec![
                make("firefox.desktop", "Firefox", "firefox"),
                make("org.gnome.Terminal.desktop", "Terminal", "gnome-terminal"),
            ],
            favorites: vec!["firefox.desktop".into()],
        }
    }

    #[test]
    fn launcher_builds_slots_with_pips_and_shortcuts() {
        let catalog = sample_catalog();
        let windows = vec![
            ShellWindowSnapshot {
                id: 1,
                app_id: "firefox".into(),
                title: "Mozilla Firefox".into(),
                active: true,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
            ShellWindowSnapshot {
                id: 2,
                app_id: "firefox".into(),
                title: "Tab 2".into(),
                active: false,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
            ShellWindowSnapshot {
                id: 3,
                app_id: "org.gnome.Terminal".into(),
                title: "bash".into(),
                active: false,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
        ];

        let slots = LauncherState::build_slots(800, &catalog, &windows);
        assert_eq!(slots.len(), 5); // BFB, Firefox, Terminal, WorkspaceSwitcher, Trash
        assert_eq!(slots[0].kind, LauncherSlotKind::Bfb);
        match &slots[1].kind {
            LauncherSlotKind::App {
                desktop_id,
                pinned,
                window_ids,
                active,
                shortcut_digit,
                ..
            } => {
                assert_eq!(desktop_id, "firefox.desktop");
                assert!(*pinned);
                assert_eq!(window_ids, &vec![1, 2]);
                assert!(*active);
                assert_eq!(*shortcut_digit, Some(1));
            }
            other => panic!("expected Firefox app slot, got {other:?}"),
        }
        match &slots[2].kind {
            LauncherSlotKind::App {
                desktop_id,
                pinned,
                window_ids,
                shortcut_digit,
                ..
            } => {
                assert_eq!(desktop_id, "org.gnome.Terminal.desktop");
                assert!(!*pinned);
                assert_eq!(window_ids, &vec![3]);
                assert_eq!(*shortcut_digit, Some(2));
            }
            other => panic!("expected Terminal app slot, got {other:?}"),
        }
        assert_eq!(slots[3].kind, LauncherSlotKind::WorkspaceSwitcher);
        assert_eq!(slots[4].kind, LauncherSlotKind::Trash);
    }

    #[test]
    fn launcher_slot_click_spreads_multi_window_app_and_focuses_single() {
        let mut launcher = LauncherState::new();
        let catalog = sample_catalog();
        let windows = vec![
            ShellWindowSnapshot {
                id: 10,
                app_id: "firefox".into(),
                title: "A".into(),
                active: true,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
            ShellWindowSnapshot {
                id: 11,
                app_id: "firefox".into(),
                title: "B".into(),
                active: false,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
            ShellWindowSnapshot {
                id: 20,
                app_id: "org.gnome.Terminal".into(),
                title: "Term".into(),
                active: false,
                maximized: false,
                fullscreen: false,
                minimized: false,
                workspace: (0, 0),
            },
        ];

        assert_eq!(
            launcher.activate_app_slot(1, &catalog, &windows, 800),
            ShellCommand::SpreadWindowGroup(vec![10, 11])
        );
        assert_eq!(
            launcher.activate_app_slot(2, &catalog, &windows, 800),
            ShellCommand::FocusWindow(20)
        );
    }
}
