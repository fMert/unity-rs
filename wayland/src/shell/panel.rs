// SPDX-License-Identifier: GPL-3.0-or-later
//! Authentic Unity 7 Top Panel (`30px` height):
//! - Normal Ambiance/Yaru dark gradient (`#3c3b37 -> #2b2a27`) with crisp 1px bottom hairline
//! - Translucent dark glass over 0-copy GPU blur when Dash/HUD/Spread/Expo overlay is open
//! - Top-left `× — □` overlay buttons when Dash/HUD/Spread is open
//! - Integrated `× — □` maximized window buttons when active window is maximized
//! - Global Menu (`com.canonical.dbusmenu` / `org.gtk.Menus`) with dark Yaru dropdown menus
//! - Right-side system indicators (Volume, Battery, Network, Clock, Power + Session Dropdown)

use super::{
    assets::{self, AssetCache},
    dbus_menu::{SystemServices, SystemStatus, WindowMenuData},
    load_unity_resource, pixmap_to_memory_buffer, ShellCommand, ShellLayer, ShellOverlay,
    ShellPopupLayer, ShellWindowSnapshot, BTN_LEFT, PANEL_HEIGHT,
};
use smithay::{
    backend::renderer::element::memory::MemoryRenderBuffer,
    utils::{Logical, Point, Rectangle, Size},
};
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, Point as SkPoint,
    Rect as SkRect, SpreadMode, Stroke, Transform as SkTransform,
};

const PANEL_BTN_SIZE: i32 = 18;
const PANEL_BTN_Y: i32 = (PANEL_HEIGHT - PANEL_BTN_SIZE) / 2;
const PANEL_BTN_X: [i32; 3] = [4, 24, 44];
const PANEL_TEXT_AFTER_BUTTONS_X: i32 = 70;
const PANEL_TEXT_NORMAL_X: i32 = 10;
const MENU_ITEM_PAD_X: i32 = 8;

const POPUP_ROW_H: i32 = 26;
const POPUP_SEP_H: i32 = 9;
const POPUP_PAD_Y: i32 = 5;
const POPUP_MIN_W: i32 = 184;

const SESSION_ITEMS: &[(&str, SessionMenuAction)] = &[
    ("Lock", SessionMenuAction::Lock),
    ("Log Out...", SessionMenuAction::OpenDialog(4)),
    ("", SessionMenuAction::Separator),
    ("Suspend", SessionMenuAction::Power("suspend")),
    ("Restart...", SessionMenuAction::OpenDialog(2)),
    ("Shut Down...", SessionMenuAction::OpenDialog(3)),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionMenuAction {
    Lock,
    Power(&'static str),
    OpenDialog(usize),
    Separator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelHit {
    OverlayClose,
    OverlayMinimize,
    OverlayMaximize,
    WinClose(u64),
    WinMinimize(u64),
    WinMaximize(u64),
    MenuItem(usize),
    PowerButton,
    IndicatorVolume,
    IndicatorBattery,
    IndicatorNetwork,
    IndicatorClock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelAction {
    Command(ShellCommand),
    CloseOverlay,
    ToggleDashMaximized,
    OpenSessionDialog(usize),
}

#[derive(Debug, Clone, Default)]
struct PanelLayout {
    width: i32,
    maximized_window: Option<u64>,
    buttons: Vec<(Rectangle<i32, Logical>, PanelHit)>,
    menu_items: Vec<(Rectangle<i32, Logical>, usize, String)>,
    indicators: Vec<(Rectangle<i32, Logical>, PanelHit)>,
    right_zone_left: i32,
}

#[derive(Debug, Clone)]
struct PopupLayout {
    rect: Rectangle<i32, Logical>,
    rows: Vec<PopupRow>,
}

#[derive(Debug, Clone)]
struct PopupRow {
    y: i32,
    h: i32,
    label: String,
    enabled: bool,
    is_separator: bool,
    entry_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PanelCacheKey {
    width: i32,
    overlay_mode: bool,
    is_dash: bool,
    dash_maximized: bool,
    maximized_win: Option<u64>,
    title: String,
    show_menu: bool,
    menu_labels: Vec<String>,
    open_menu_idx: Option<usize>,
    open_session_menu: bool,
    hovered_hit: Option<PanelHit>,
    pressed_hit: Option<PanelHit>,
    status: SystemStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PopupCacheKey {
    rect: Rectangle<i32, Logical>,
    is_session: bool,
    menu_idx: Option<usize>,
    win_id: Option<u64>,
    hovered_row: Option<usize>,
    labels: Vec<(String, bool, bool)>,
}

pub struct PanelState {
    pub always_show_menus: bool,
    hovered_hit: Option<PanelHit>,
    pressed_hit: Option<PanelHit>,
    panel_hovered: bool,
    open_menu_idx: Option<usize>,
    open_menu_window_id: Option<u64>,
    open_session_menu: bool,
    hovered_popup_row: Option<usize>,
    layout: PanelLayout,
    popup_layout: Option<PopupLayout>,
    cached_key: Option<PanelCacheKey>,
    cached_buf: Option<MemoryRenderBuffer>,
    cached_popup_key: Option<PopupCacheKey>,
    cached_popup_buf: Option<MemoryRenderBuffer>,
}

impl Default for PanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl PanelState {
    pub fn new() -> Self {
        Self {
            always_show_menus: true,
            hovered_hit: None,
            pressed_hit: None,
            panel_hovered: false,
            open_menu_idx: None,
            open_menu_window_id: None,
            open_session_menu: false,
            hovered_popup_row: None,
            layout: PanelLayout::default(),
            popup_layout: None,
            cached_key: None,
            cached_buf: None,
            cached_popup_key: None,
            cached_popup_buf: None,
        }
    }

    pub fn has_popup(&self) -> bool {
        self.open_menu_idx.is_some() || self.open_session_menu
    }

    pub fn close_popups(&mut self) -> bool {
        if self.has_popup() {
            self.open_menu_idx = None;
            self.open_menu_window_id = None;
            self.open_session_menu = false;
            self.hovered_popup_row = None;
            self.popup_layout = None;
            true
        } else {
            false
        }
    }

    pub fn on_active_window_changed(&mut self, active_window_id: Option<u64>) {
        if self.open_menu_idx.is_some() && self.open_menu_window_id != active_window_id {
            self.open_menu_idx = None;
            self.open_menu_window_id = None;
            self.hovered_popup_row = None;
            self.popup_layout = None;
        }
    }

    pub fn wants_pointer(&self, pos: Point<f64, Logical>, output_size: Size<i32, Logical>) -> bool {
        if pos.x >= 0.0
            && pos.x < output_size.w as f64
            && pos.y >= 0.0
            && pos.y < PANEL_HEIGHT as f64
        {
            return true;
        }
        if let Some(popup) = &self.popup_layout {
            if point_in_rect(pos, popup.rect) {
                return true;
            }
        }
        false
    }

    pub fn hit_test_panel(&self, pos: Point<f64, Logical>) -> Option<PanelHit> {
        if pos.y < 0.0 || pos.y >= PANEL_HEIGHT as f64 || pos.x < 0.0 || pos.x >= self.layout.width as f64 {
            return None;
        }
        for &(rect, hit) in &self.layout.buttons {
            if point_in_rect(pos, rect) {
                return Some(hit);
            }
        }
        for (rect, idx, _) in &self.layout.menu_items {
            if point_in_rect(pos, *rect) {
                return Some(PanelHit::MenuItem(*idx));
            }
        }
        for &(rect, hit) in &self.layout.indicators {
            if point_in_rect(pos, rect) {
                return Some(hit);
            }
        }
        None
    }

    pub fn hit_test_popup(&self, pos: Point<f64, Logical>) -> Option<usize> {
        let popup = self.popup_layout.as_ref()?;
        if !point_in_rect(pos, popup.rect) {
            return None;
        }
        let local_y = pos.y as i32 - popup.rect.loc.y;
        for (idx, row) in popup.rows.iter().enumerate() {
            if !row.is_separator && row.enabled && local_y >= row.y && local_y < row.y + row.h {
                return Some(idx);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_motion(
        &mut self,
        pos: Point<f64, Logical>,
        output_size: Size<i32, Logical>,
        windows: &[ShellWindowSnapshot],
        active_menu: Option<&WindowMenuData>,
        status: &SystemStatus,
        overlay: &ShellOverlay,
        spread_active: bool,
        alt_held: bool,
    ) -> bool {
        let in_panel = pos.x >= 0.0
            && pos.x < output_size.w as f64
            && pos.y >= 0.0
            && pos.y < PANEL_HEIGHT as f64;
        let old_panel_hovered = self.panel_hovered;
        self.panel_hovered = in_panel;

        self.sync_layout(
            output_size,
            windows,
            active_menu,
            status,
            overlay,
            spread_active,
            alt_held,
        );

        let new_hit = self.hit_test_panel(pos);
        let new_popup_row = self.hit_test_popup(pos);

        // Unity 7 behavior: sliding across top-level menu items switches the open dropdown!
        let mut switched_menu = false;
        if self.open_menu_idx.is_some() {
            if let Some(PanelHit::MenuItem(idx)) = new_hit {
                if self.open_menu_idx != Some(idx) {
                    self.open_menu_idx = Some(idx);
                    self.hovered_popup_row = None;
                    self.sync_popup_layout(output_size, active_menu);
                    switched_menu = true;
                }
            }
        }

        let changed = old_panel_hovered != self.panel_hovered
            || self.hovered_hit != new_hit
            || self.hovered_popup_row != new_popup_row
            || switched_menu;
        self.hovered_hit = new_hit;
        self.hovered_popup_row = new_popup_row;
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_button(
        &mut self,
        pos: Point<f64, Logical>,
        button: u32,
        pressed: bool,
        output_size: Size<i32, Logical>,
        windows: &[ShellWindowSnapshot],
        active_menu: Option<&WindowMenuData>,
        status: &SystemStatus,
        services: &SystemServices,
        overlay: &ShellOverlay,
        spread_active: bool,
        alt_held: bool,
    ) -> Option<PanelAction> {
        self.sync_layout(
            output_size,
            windows,
            active_menu,
            status,
            overlay,
            spread_active,
            alt_held,
        );

        if button != BTN_LEFT {
            if pressed && self.has_popup() {
                self.close_popups();
                return Some(PanelAction::Command(ShellCommand::Consumed));
            }
            return None;
        }

        // 1. Check click inside open dropdown popup first.
        if let Some(popup) = self.popup_layout.clone() {
            if point_in_rect(pos, popup.rect) {
                if !pressed {
                    return Some(PanelAction::Command(ShellCommand::Consumed));
                }
                if let Some(row_idx) = self.hit_test_popup(pos) {
                    let row = &popup.rows[row_idx];
                    if self.open_session_menu {
                        let action = SESSION_ITEMS
                            .get(row.entry_index)
                            .map(|(_, act)| *act)
                            .unwrap_or(SessionMenuAction::Separator);
                        self.close_popups();
                        return match action {
                            SessionMenuAction::Lock => {
                                Some(PanelAction::Command(ShellCommand::LockSession))
                            }
                            SessionMenuAction::Power(p) => {
                                Some(PanelAction::Command(ShellCommand::PowerAction(p.into())))
                            }
                            SessionMenuAction::OpenDialog(sel) => {
                                Some(PanelAction::OpenSessionDialog(sel))
                            }
                            SessionMenuAction::Separator => {
                                Some(PanelAction::Command(ShellCommand::Consumed))
                            }
                        };
                    } else if let (Some(menu_idx), Some(win_id), Some(menu_data)) =
                        (self.open_menu_idx, self.open_menu_window_id, active_menu)
                    {
                        if let Some(top) = menu_data.top_items.get(menu_idx) {
                            if let Some(entry) = top.children.get(row.entry_index) {
                                services.activate_menu_item(win_id, entry);
                            }
                        }
                        self.close_popups();
                        return Some(PanelAction::Command(ShellCommand::Consumed));
                    }
                }
                return Some(PanelAction::Command(ShellCommand::Consumed));
            }
        }

        // 2. Check click on top panel bar.
        let in_panel = pos.x >= 0.0
            && pos.x < output_size.w as f64
            && pos.y >= 0.0
            && pos.y < PANEL_HEIGHT as f64;
        if !in_panel {
            if pressed && self.has_popup() {
                self.close_popups();
                return Some(PanelAction::Command(ShellCommand::Consumed));
            }
            if !pressed {
                self.pressed_hit = None;
            }
            return None;
        }

        let hit = self.hit_test_panel(pos);
        if pressed {
            self.pressed_hit = hit;
            match hit {
                Some(PanelHit::MenuItem(idx)) => {
                    self.open_session_menu = false;
                    if self.open_menu_idx == Some(idx) {
                        self.close_popups();
                    } else {
                        self.open_menu_idx = Some(idx);
                        self.open_menu_window_id = active_menu.map(|m| m.window_id);
                        self.hovered_popup_row = None;
                        self.sync_popup_layout(output_size, active_menu);
                    }
                    return Some(PanelAction::Command(ShellCommand::Consumed));
                }
                Some(PanelHit::PowerButton) => {
                    self.open_menu_idx = None;
                    self.open_menu_window_id = None;
                    self.open_session_menu = !self.open_session_menu;
                    self.hovered_popup_row = None;
                    self.sync_popup_layout(output_size, active_menu);
                    return Some(PanelAction::Command(ShellCommand::Consumed));
                }
                _ => {
                    self.close_popups();
                    return Some(PanelAction::Command(ShellCommand::Consumed));
                }
            }
        }

        let released = self.pressed_hit.take();
        if released != hit {
            return Some(PanelAction::Command(ShellCommand::Consumed));
        }
        match released {
            Some(PanelHit::OverlayClose) => Some(PanelAction::CloseOverlay),
            Some(PanelHit::OverlayMaximize) => Some(PanelAction::ToggleDashMaximized),
            Some(PanelHit::WinClose(id)) => {
                Some(PanelAction::Command(ShellCommand::CloseWindow(id)))
            }
            Some(PanelHit::WinMinimize(id)) => {
                Some(PanelAction::Command(ShellCommand::MinimizeWindow(id)))
            }
            Some(PanelHit::WinMaximize(id)) => {
                Some(PanelAction::Command(ShellCommand::ToggleMaximizeWindow(id)))
            }
            _ => Some(PanelAction::Command(ShellCommand::Consumed)),
        }
    }

    /// Render the top panel bar (cached) and optional dropdown popup (cached).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        output_size: Size<i32, Logical>,
        windows: &[ShellWindowSnapshot],
        active_menu: Option<&WindowMenuData>,
        status: &SystemStatus,
        overlay: &ShellOverlay,
        spread_active: bool,
        alt_held: bool,
        assets: &mut AssetCache,
    ) -> (ShellLayer, Option<ShellPopupLayer>) {
        self.sync_layout(
            output_size,
            windows,
            active_menu,
            status,
            overlay,
            spread_active,
            alt_held,
        );

        let w = output_size.w.max(1);
        let overlay_mode = is_overlay_panel_mode(overlay, spread_active);
        let (is_dash, dash_maximized) = match overlay {
            ShellOverlay::Dash { maximized, .. } => (true, *maximized),
            _ => (false, false),
        };
        let active_win = active_window(windows);
        let maximized_win = if !overlay_mode {
            active_win.filter(|win| win.maximized).map(|win| win.id)
        } else {
            None
        };
        let title = active_window_title(active_win);
        let show_menu = !self.layout.menu_items.is_empty();
        let menu_labels: Vec<String> = self
            .layout
            .menu_items
            .iter()
            .map(|(_, _, l)| l.clone())
            .collect();

        let key = PanelCacheKey {
            width: w,
            overlay_mode,
            is_dash,
            dash_maximized,
            maximized_win,
            title: title.clone(),
            show_menu,
            menu_labels,
            open_menu_idx: self.open_menu_idx,
            open_session_menu: self.open_session_menu,
            hovered_hit: self.hovered_hit,
            pressed_hit: self.pressed_hit,
            status: status.clone(),
        };

        if self.cached_key.as_ref() != Some(&key) || self.cached_buf.is_none() {
            let buf = self.rasterize_panel(
                w,
                overlay_mode,
                is_dash,
                dash_maximized,
                &title,
                status,
                assets,
            );
            self.cached_key = Some(key);
            self.cached_buf = Some(buf);
        }

        let panel_rect = Rectangle::new(Point::from((0, 0)), Size::from((w, PANEL_HEIGHT)));
        let panel_layer = (
            panel_rect,
            self.cached_buf.as_ref().unwrap().clone(),
            overlay_mode,
        );

        let popup_layer = self.render_popup(active_menu);
        (panel_layer, popup_layer)
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_layout(
        &mut self,
        output_size: Size<i32, Logical>,
        windows: &[ShellWindowSnapshot],
        active_menu: Option<&WindowMenuData>,
        status: &SystemStatus,
        overlay: &ShellOverlay,
        spread_active: bool,
        alt_held: bool,
    ) {
        let w = output_size.w.max(1);
        let overlay_mode = is_overlay_panel_mode(overlay, spread_active);
        let is_dash = matches!(overlay, ShellOverlay::Dash { .. });
        let active_win = active_window(windows);
        let maximized_window = if !overlay_mode {
            active_win.filter(|win| win.maximized).map(|win| win.id)
        } else {
            None
        };

        let mut layout = PanelLayout {
            width: w,
            maximized_window,
            buttons: Vec::new(),
            menu_items: Vec::new(),
            indicators: Vec::new(),
            right_zone_left: w,
        };

        // Right-side indicators (right to left).
        let mut cursor_x = w - 6;

        // Power button (26px wide).
        let power_w = 26;
        cursor_x -= power_w;
        layout.indicators.push((
            Rectangle::new(Point::from((cursor_x, 0)), Size::from((power_w, PANEL_HEIGHT))),
            PanelHit::PowerButton,
        ));
        cursor_x -= 6;

        // Clock.
        let clock = if status.clock_text.is_empty() {
            "--:--"
        } else {
            status.clock_text.as_str()
        };
        let clock_w = assets::measure_text(clock, 13.0, true) + 12;
        cursor_x -= clock_w;
        layout.indicators.push((
            Rectangle::new(Point::from((cursor_x, 0)), Size::from((clock_w, PANEL_HEIGHT))),
            PanelHit::IndicatorClock,
        ));
        cursor_x -= 4;

        // Network indicator.
        let net_w = 22;
        cursor_x -= net_w;
        layout.indicators.push((
            Rectangle::new(Point::from((cursor_x, 0)), Size::from((net_w, PANEL_HEIGHT))),
            PanelHit::IndicatorNetwork,
        ));
        cursor_x -= 4;

        // Battery indicator (if present).
        if let Some(pct) = status.battery_pct {
            let txt = format!("{pct}%");
            let bat_w = 22 + assets::measure_text(&txt, 12.0, false) + 8;
            cursor_x -= bat_w;
            layout.indicators.push((
                Rectangle::new(Point::from((cursor_x, 0)), Size::from((bat_w, PANEL_HEIGHT))),
                PanelHit::IndicatorBattery,
            ));
            cursor_x -= 4;
        }

        // Volume indicator.
        if status.muted || status.volume_pct.is_some() {
            let txt = if status.muted {
                String::new()
            } else {
                format!("{}%", status.volume_pct.unwrap_or(0))
            };
            let vol_w = 20 + if txt.is_empty() { 4 } else { assets::measure_text(&txt, 12.0, false) + 8 };
            cursor_x -= vol_w;
            layout.indicators.push((
                Rectangle::new(Point::from((cursor_x, 0)), Size::from((vol_w, PANEL_HEIGHT))),
                PanelHit::IndicatorVolume,
            ));
            cursor_x -= 4;
        }

        layout.right_zone_left = cursor_x.max(120);

        // Left buttons.
        if overlay_mode {
            layout.buttons.push((
                Rectangle::new(
                    Point::from((PANEL_BTN_X[0], PANEL_BTN_Y)),
                    Size::from((PANEL_BTN_SIZE, PANEL_BTN_SIZE)),
                ),
                PanelHit::OverlayClose,
            ));
            layout.buttons.push((
                Rectangle::new(
                    Point::from((PANEL_BTN_X[1], PANEL_BTN_Y)),
                    Size::from((PANEL_BTN_SIZE, PANEL_BTN_SIZE)),
                ),
                PanelHit::OverlayMinimize,
            ));
            if is_dash {
                layout.buttons.push((
                    Rectangle::new(
                        Point::from((PANEL_BTN_X[2], PANEL_BTN_Y)),
                        Size::from((PANEL_BTN_SIZE, PANEL_BTN_SIZE)),
                    ),
                    PanelHit::OverlayMaximize,
                ));
            }
        } else if let Some(win_id) = maximized_window {
            layout.buttons.push((
                Rectangle::new(
                    Point::from((PANEL_BTN_X[0], PANEL_BTN_Y)),
                    Size::from((PANEL_BTN_SIZE, PANEL_BTN_SIZE)),
                ),
                PanelHit::WinClose(win_id),
            ));
            layout.buttons.push((
                Rectangle::new(
                    Point::from((PANEL_BTN_X[1], PANEL_BTN_Y)),
                    Size::from((PANEL_BTN_SIZE, PANEL_BTN_SIZE)),
                ),
                PanelHit::WinMinimize(win_id),
            ));
            layout.buttons.push((
                Rectangle::new(
                    Point::from((PANEL_BTN_X[2], PANEL_BTN_Y)),
                    Size::from((PANEL_BTN_SIZE, PANEL_BTN_SIZE)),
                ),
                PanelHit::WinMaximize(win_id),
            ));
        }

        // Global Menu items (never drawn simultaneously with window title).
        let show_global_menu = !overlay_mode
            && active_menu.is_some_and(|m| !m.top_items.is_empty())
            && (self.always_show_menus
                || self.panel_hovered
                || alt_held
                || self.open_menu_idx.is_some());

        if show_global_menu {
            if let Some(menu) = active_menu {
                let mut mx = if maximized_window.is_some() {
                    PANEL_TEXT_AFTER_BUTTONS_X
                } else {
                    PANEL_TEXT_NORMAL_X
                };
                for (idx, item) in menu.top_items.iter().enumerate() {
                    if item.is_separator || item.label.is_empty() {
                        continue;
                    }
                    let tw = assets::measure_text(&item.label, 13.0, false);
                    let item_w = tw + MENU_ITEM_PAD_X * 2;
                    if mx + item_w > layout.right_zone_left - 8 {
                        break;
                    }
                    layout.menu_items.push((
                        Rectangle::new(Point::from((mx, 0)), Size::from((item_w, PANEL_HEIGHT))),
                        idx,
                        item.label.clone(),
                    ));
                    mx += item_w;
                }
            }
        }

        self.layout = layout;
        self.sync_popup_layout(output_size, active_menu);
    }

    fn sync_popup_layout(
        &mut self,
        output_size: Size<i32, Logical>,
        active_menu: Option<&WindowMenuData>,
    ) {
        if self.open_session_menu {
            let mut rows = Vec::new();
            let mut y = POPUP_PAD_Y;
            let mut max_tw = 140;
            for (idx, (label, act)) in SESSION_ITEMS.iter().enumerate() {
                if *act == SessionMenuAction::Separator {
                    rows.push(PopupRow {
                        y,
                        h: POPUP_SEP_H,
                        label: String::new(),
                        enabled: false,
                        is_separator: true,
                        entry_index: idx,
                    });
                    y += POPUP_SEP_H;
                } else {
                    max_tw = max_tw.max(assets::measure_text(label, 13.0, false));
                    rows.push(PopupRow {
                        y,
                        h: POPUP_ROW_H,
                        label: (*label).to_string(),
                        enabled: true,
                        is_separator: false,
                        entry_index: idx,
                    });
                    y += POPUP_ROW_H;
                }
            }
            let w = (max_tw + 32).max(POPUP_MIN_W);
            let h = y + POPUP_PAD_Y;
            let x = (output_size.w - w - 4).max(0);
            self.popup_layout = Some(PopupLayout {
                rect: Rectangle::new(Point::from((x, PANEL_HEIGHT)), Size::from((w, h))),
                rows,
            });
            return;
        }

        if let (Some(menu_idx), Some(menu_data)) = (self.open_menu_idx, active_menu) {
            if let Some(top) = menu_data.top_items.get(menu_idx) {
                let anchor_x = self
                    .layout
                    .menu_items
                    .iter()
                    .find(|(_, idx, _)| *idx == menu_idx)
                    .map(|(r, _, _)| r.loc.x)
                    .unwrap_or(PANEL_TEXT_NORMAL_X);
                let mut rows = Vec::new();
                let mut y = POPUP_PAD_Y;
                let mut max_tw = 140;
                for (c_idx, entry) in top.children.iter().enumerate() {
                    if entry.is_separator {
                        rows.push(PopupRow {
                            y,
                            h: POPUP_SEP_H,
                            label: String::new(),
                            enabled: false,
                            is_separator: true,
                            entry_index: c_idx,
                        });
                        y += POPUP_SEP_H;
                    } else if !entry.label.is_empty() {
                        max_tw = max_tw.max(assets::measure_text(&entry.label, 13.0, false));
                        rows.push(PopupRow {
                            y,
                            h: POPUP_ROW_H,
                            label: entry.label.clone(),
                            enabled: entry.enabled,
                            is_separator: false,
                            entry_index: c_idx,
                        });
                        y += POPUP_ROW_H;
                    }
                }
                if rows.is_empty() {
                    self.popup_layout = None;
                    return;
                }
                let w = (max_tw + 34).max(POPUP_MIN_W).min(output_size.w - 8);
                let h = (y + POPUP_PAD_Y).min((output_size.h - PANEL_HEIGHT - 8).max(40));
                let x = anchor_x.clamp(0, (output_size.w - w).max(0));
                self.popup_layout = Some(PopupLayout {
                    rect: Rectangle::new(Point::from((x, PANEL_HEIGHT)), Size::from((w, h))),
                    rows,
                });
                return;
            }
        }

        self.popup_layout = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_panel(
        &self,
        width: i32,
        overlay_mode: bool,
        is_dash: bool,
        dash_maximized: bool,
        title: &str,
        status: &SystemStatus,
        assets: &mut AssetCache,
    ) -> MemoryRenderBuffer {
        let mut pixmap = Pixmap::new(width as u32, PANEL_HEIGHT as u32).unwrap();

        if overlay_mode {
            // Translucent dark Aubergine glass over 0-copy GPU blur.
            pixmap.fill(Color::from_rgba8(0x16, 0x08, 0x12, 0xc2));
            fill_rect_rgba(&mut pixmap, 0, PANEL_HEIGHT - 1, width, 1, [255, 255, 255, 26]);
        } else {
            // Classic Unity 7 Ambiance/Yaru vertical gradient `#3c3b37 -> #2b2a27`.
            let stops = vec![
                GradientStop::new(0.0, Color::from_rgba8(0x3c, 0x3b, 0x37, 0xff)),
                GradientStop::new(1.0, Color::from_rgba8(0x2b, 0x2a, 0x27, 0xff)),
            ];
            if let Some(shader) = LinearGradient::new(
                SkPoint::from_xy(0.0, 0.0),
                SkPoint::from_xy(0.0, PANEL_HEIGHT as f32),
                stops,
                SpreadMode::Pad,
                SkTransform::identity(),
            ) {
                let paint = Paint {
                    shader,
                    anti_alias: false,
                    ..Paint::default()
                };
                if let Some(r) = SkRect::from_xywh(0.0, 0.0, width as f32, PANEL_HEIGHT as f32) {
                    pixmap.fill_rect(r, &paint, SkTransform::identity(), None);
                }
            }
            // Top subtle specular + bottom crisp 1px dark hairline.
            fill_rect_rgba(&mut pixmap, 0, 0, width, 1, [255, 255, 255, 14]);
            fill_rect_rgba(&mut pixmap, 0, PANEL_HEIGHT - 1, width, 1, [0x18, 0x17, 0x15, 255]);
        }

        // Draw left overlay or maximized window buttons.
        for &(rect, hit) in &self.layout.buttons {
            let hovered = self.hovered_hit == Some(hit);
            let pressed = self.pressed_hit == Some(hit);
            draw_panel_button(
                &mut pixmap,
                rect,
                hit,
                is_dash,
                dash_maximized,
                hovered,
                pressed,
                assets,
            );
        }

        // Draw either Global Menu items OR active window title (never both!).
        if !self.layout.menu_items.is_empty() {
            for (rect, idx, label) in &self.layout.menu_items {
                let open = self.open_menu_idx == Some(*idx);
                let hovered = self.hovered_hit == Some(PanelHit::MenuItem(*idx));
                if open || hovered {
                    let bg = if open {
                        [0xdd, 0x48, 0x14, 240]
                    } else {
                        [0xdd, 0x48, 0x14, 150]
                    };
                    fill_rect_rgba(&mut pixmap, rect.loc.x, 1, rect.size.w, PANEL_HEIGHT - 2, bg);
                }
                let text_col = if open || hovered {
                    [255, 255, 255, 255]
                } else {
                    [0xdf, 0xdb, 0xd2, 255]
                };
                let stride = (width as usize) * 4;
                assets::draw_text(
                    pixmap.data_mut(),
                    stride,
                    width,
                    PANEL_HEIGHT,
                    label,
                    rect.loc.x + MENU_ITEM_PAD_X,
                    5,
                    13.0,
                    false,
                    text_col,
                    rect.loc.x + rect.size.w - 2,
                );
            }
        } else if !overlay_mode {
            let title_x = if self.layout.maximized_window.is_some() {
                PANEL_TEXT_AFTER_BUTTONS_X
            } else {
                PANEL_TEXT_NORMAL_X
            };
            let stride = (width as usize) * 4;
            assets::draw_text(
                pixmap.data_mut(),
                stride,
                width,
                PANEL_HEIGHT,
                title,
                title_x,
                5,
                13.0,
                true,
                [0xdf, 0xdb, 0xd2, 255],
                (self.layout.right_zone_left - 12).max(title_x),
            );
        }

        // Draw right-side indicators.
        for &(rect, hit) in &self.layout.indicators {
            let hovered = self.hovered_hit == Some(hit);
            match hit {
                PanelHit::PowerButton => {
                    if self.open_session_menu || hovered {
                        let bg = if self.open_session_menu {
                            [0xdd, 0x48, 0x14, 235]
                        } else {
                            [255, 255, 255, 28]
                        };
                        fill_rect_rgba(&mut pixmap, rect.loc.x, 1, rect.size.w, PANEL_HEIGHT - 2, bg);
                    }
                    draw_power_glyph(
                        &mut pixmap,
                        rect.loc.x as f32 + rect.size.w as f32 * 0.5,
                        PANEL_HEIGHT as f32 * 0.5,
                        if self.open_session_menu || hovered {
                            Color::WHITE
                        } else {
                            Color::from_rgba8(0xdf, 0xdb, 0xd2, 255)
                        },
                    );
                }
                PanelHit::IndicatorClock => {
                    let clock = if status.clock_text.is_empty() {
                        "--:--"
                    } else {
                        status.clock_text.as_str()
                    };
                    let stride = (width as usize) * 4;
                    assets::draw_text(
                        pixmap.data_mut(),
                        stride,
                        width,
                        PANEL_HEIGHT,
                        clock,
                        rect.loc.x + 6,
                        5,
                        13.0,
                        true,
                        [0xdf, 0xdb, 0xd2, 255],
                        rect.loc.x + rect.size.w,
                    );
                }
                PanelHit::IndicatorNetwork => {
                    draw_network_glyph(
                        &mut pixmap,
                        rect.loc.x as f32 + rect.size.w as f32 * 0.5,
                        PANEL_HEIGHT as f32 * 0.5 + 1.0,
                        status.network_online,
                    );
                }
                PanelHit::IndicatorBattery => {
                    if let Some(pct) = status.battery_pct {
                        draw_battery_glyph(
                            &mut pixmap,
                            rect.loc.x as f32 + 3.0,
                            (PANEL_HEIGHT - 9) as f32 * 0.5,
                            pct,
                            status.battery_charging,
                        );
                        let txt = format!("{pct}%");
                        let stride = (width as usize) * 4;
                        assets::draw_text(
                            pixmap.data_mut(),
                            stride,
                            width,
                            PANEL_HEIGHT,
                            &txt,
                            rect.loc.x + 22,
                            6,
                            12.0,
                            false,
                            [0xdf, 0xdb, 0xd2, 255],
                            rect.loc.x + rect.size.w,
                        );
                    }
                }
                PanelHit::IndicatorVolume => {
                    draw_volume_glyph(
                        &mut pixmap,
                        rect.loc.x as f32 + 4.0,
                        PANEL_HEIGHT as f32 * 0.5,
                        status.muted,
                        status.volume_pct.unwrap_or(0),
                    );
                    if !status.muted {
                        if let Some(pct) = status.volume_pct {
                            let txt = format!("{pct}%");
                            let stride = (width as usize) * 4;
                            assets::draw_text(
                                pixmap.data_mut(),
                                stride,
                                width,
                                PANEL_HEIGHT,
                                &txt,
                                rect.loc.x + 20,
                                6,
                                12.0,
                                false,
                                [0xdf, 0xdb, 0xd2, 255],
                                rect.loc.x + rect.size.w,
                            );
                        }
                    }
                }
                _ => {}
            }
        }

        pixmap_to_memory_buffer(&pixmap)
    }

    fn render_popup(
        &mut self,
        _active_menu: Option<&WindowMenuData>,
    ) -> Option<(Rectangle<i32, Logical>, MemoryRenderBuffer)> {
        let popup = self.popup_layout.as_ref()?;
        let labels: Vec<(String, bool, bool)> = popup
            .rows
            .iter()
            .map(|r| (r.label.clone(), r.enabled, r.is_separator))
            .collect();
        let key = PopupCacheKey {
            rect: popup.rect,
            is_session: self.open_session_menu,
            menu_idx: self.open_menu_idx,
            win_id: self.open_menu_window_id,
            hovered_row: self.hovered_popup_row,
            labels,
        };

        if self.cached_popup_key.as_ref() != Some(&key) || self.cached_popup_buf.is_none() {
            let w = popup.rect.size.w.max(1);
            let h = popup.rect.size.h.max(1);
            let mut pixmap = Pixmap::new(w as u32, h as u32)?;

            // Dark Yaru/Ambiance menu fill + crisp border.
            assets::fill_rounded_rect(
                &mut pixmap,
                0.5,
                0.5,
                w as f32 - 1.0,
                h as f32 - 1.0,
                4.0,
                Color::from_rgba8(0x2c, 0x2b, 0x29, 0xf6),
            );
            assets::stroke_rounded_rect(
                &mut pixmap,
                0.5,
                0.5,
                w as f32 - 1.0,
                h as f32 - 1.0,
                4.0,
                1.0,
                Color::from_rgba8(0x4a, 0x48, 0x43, 0xff),
            );

            let stride = (w as usize) * 4;
            for (idx, row) in popup.rows.iter().enumerate() {
                if row.is_separator {
                    let sy = row.y + row.h / 2;
                    fill_rect_rgba(&mut pixmap, 8, sy, w - 16, 1, [0x45, 0x43, 0x3e, 255]);
                    continue;
                }
                let hovered = self.hovered_popup_row == Some(idx) && row.enabled;
                if hovered {
                    assets::fill_rounded_rect(
                        &mut pixmap,
                        3.0,
                        row.y as f32 + 1.0,
                        (w - 6) as f32,
                        (row.h - 2) as f32,
                        3.0,
                        Color::from_rgba8(0xdd, 0x48, 0x14, 0xff),
                    );
                }
                let text_col = if hovered {
                    [255, 255, 255, 255]
                } else if row.enabled {
                    [0xec, 0xe9, 0xe2, 255]
                } else {
                    [0x80, 0x7d, 0x76, 255]
                };
                assets::draw_text(
                    pixmap.data_mut(),
                    stride,
                    w,
                    h,
                    &row.label,
                    14,
                    row.y + 6,
                    13.0,
                    false,
                    text_col,
                    w - 12,
                );
            }

            self.cached_popup_key = Some(key);
            self.cached_popup_buf = Some(pixmap_to_memory_buffer(&pixmap));
        }

        Some((popup.rect, self.cached_popup_buf.as_ref()?.clone()))
    }
}

fn is_overlay_panel_mode(overlay: &ShellOverlay, spread_active: bool) -> bool {
    spread_active || matches!(overlay, ShellOverlay::Dash { .. } | ShellOverlay::Hud { .. })
}

fn active_window(windows: &[ShellWindowSnapshot]) -> Option<&ShellWindowSnapshot> {
    windows.iter().find(|w| w.active && !w.minimized)
}

fn active_window_title(win: Option<&ShellWindowSnapshot>) -> String {
    match win {
        Some(w) if !w.title.trim().is_empty() => w.title.clone(),
        Some(w) if !w.app_id.trim().is_empty() => w.app_id.clone(),
        _ => "Ubuntu Desktop".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_panel_button(
    pixmap: &mut Pixmap,
    rect: Rectangle<i32, Logical>,
    hit: PanelHit,
    is_dash: bool,
    dash_maximized: bool,
    hovered: bool,
    pressed: bool,
    assets: &mut AssetCache,
) {
    let suffix = if pressed {
        "_pressed"
    } else if hovered {
        "_prelight"
    } else {
        ""
    };

    let filename: Option<String> = match hit {
        PanelHit::OverlayClose => Some(format!("close_dash{suffix}.svg")),
        PanelHit::OverlayMinimize => Some("minimize_dash_disabled.svg".to_string()),
        PanelHit::OverlayMaximize => {
            if !is_dash {
                Some("maximize_dash_disabled.svg".to_string())
            } else if dash_maximized {
                Some(format!("unmaximize_dash{suffix}.svg"))
            } else {
                Some(format!("maximize_dash{suffix}.svg"))
            }
        }
        PanelHit::WinClose(_) => {
            let st = if pressed {
                "focused_pressed"
            } else if hovered {
                "focused_prelight"
            } else {
                "focused_normal"
            };
            Some(format!("close_{st}.svg"))
        }
        PanelHit::WinMinimize(_) => {
            let st = if pressed {
                "focused_pressed"
            } else if hovered {
                "focused_prelight"
            } else {
                "focused_normal"
            };
            Some(format!("minimize_{st}.svg"))
        }
        PanelHit::WinMaximize(_) => {
            let st = if pressed {
                "focused_pressed"
            } else if hovered {
                "focused_prelight"
            } else {
                "focused_normal"
            };
            Some(format!("maximize_{st}.svg"))
        }
        _ => None,
    };

    if let Some(name) = filename {
        if let Some(img) = load_unity_resource(
            assets,
            &name,
            rect.size.w as u32,
            rect.size.h as u32,
        ) {
            let pw = pixmap.width() as i32;
            let ph = pixmap.height() as i32;
            assets::blit_rgba(pixmap.data_mut(), pw, ph, &img, rect.loc.x, rect.loc.y, 1.0);
            return;
        }
    }

    // Authentic Unity 7 vector fallback when external SVG is absent.
    let cx = rect.loc.x as f32 + rect.size.w as f32 * 0.5;
    let cy = rect.loc.y as f32 + rect.size.h as f32 * 0.5;
    let r = 7.0;
    let (fill, glyph_col) = match hit {
        PanelHit::OverlayClose | PanelHit::WinClose(_) => {
            let c = if pressed {
                Color::from_rgba8(0xb8, 0x38, 0x0e, 0xff)
            } else if hovered {
                Color::from_rgba8(0xf0, 0x62, 0x2d, 0xff)
            } else if matches!(hit, PanelHit::OverlayClose) {
                Color::from_rgba8(0xdd, 0xdd, 0xdd, 0x42)
            } else {
                Color::from_rgba8(0xdd, 0x48, 0x14, 0xff)
            };
            (c, Color::WHITE)
        }
        PanelHit::OverlayMinimize => (
            Color::from_rgba8(0x66, 0x62, 0x60, 0x50),
            Color::from_rgba8(0xbb, 0xb8, 0xb2, 0x80),
        ),
        _ => {
            let c = if pressed {
                Color::from_rgba8(0x3a, 0x38, 0x35, 0xff)
            } else if hovered {
                Color::from_rgba8(0x6e, 0x6b, 0x64, 0xff)
            } else {
                Color::from_rgba8(0x52, 0x50, 0x4b, 0xd8)
            };
            (c, Color::from_rgba8(0xf2, 0xef, 0xe8, 0xff))
        }
    };

    fill_circle(pixmap, cx, cy, r, fill);
    let mut stroke_paint = Paint::default();
    stroke_paint.set_color(glyph_col);
    stroke_paint.anti_alias = true;
    let stroke = Stroke {
        width: 1.4,
        ..Stroke::default()
    };

    let mut pb = PathBuilder::new();
    match hit {
        PanelHit::OverlayClose | PanelHit::WinClose(_) => {
            pb.move_to(cx - 2.8, cy - 2.8);
            pb.line_to(cx + 2.8, cy + 2.8);
            pb.move_to(cx + 2.8, cy - 2.8);
            pb.line_to(cx - 2.8, cy + 2.8);
        }
        PanelHit::OverlayMinimize | PanelHit::WinMinimize(_) => {
            pb.move_to(cx - 3.2, cy + 0.5);
            pb.line_to(cx + 3.2, cy + 0.5);
        }
        PanelHit::OverlayMaximize | PanelHit::WinMaximize(_) => {
            pb.move_to(cx - 2.8, cy - 2.5);
            pb.line_to(cx + 2.8, cy - 2.5);
            pb.line_to(cx + 2.8, cy + 2.5);
            pb.line_to(cx - 2.8, cy + 2.5);
            pb.close();
        }
        _ => {}
    }
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &stroke_paint, &stroke, SkTransform::identity(), None);
    }
}

fn draw_power_glyph(pixmap: &mut Pixmap, cx: f32, cy: f32, color: Color) {
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 1.6,
        ..Stroke::default()
    };

    // Open ring from ~-55 deg to +235 deg + top vertical stem.
    let r = 5.2f32;
    let mut pb = PathBuilder::new();
    let steps = 20;
    let start_deg = -50.0f32;
    let end_deg = 230.0f32;
    for i in 0..=steps {
        let deg = start_deg + (end_deg - start_deg) * (i as f32 / steps as f32);
        let rad = deg.to_radians();
        let x = cx + r * rad.cos();
        let y = cy + r * rad.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.move_to(cx, cy - r - 1.2);
    pb.line_to(cx, cy - 0.5);
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &paint, &stroke, SkTransform::identity(), None);
    }
}

fn draw_network_glyph(pixmap: &mut Pixmap, cx: f32, cy: f32, online: bool) {
    let col = if online {
        Color::from_rgba8(0xdf, 0xdb, 0xd2, 0xff)
    } else {
        Color::from_rgba8(0x88, 0x84, 0x7e, 0xc0)
    };
    fill_circle(pixmap, cx, cy + 3.5, 1.5, col);

    let mut paint = Paint::default();
    paint.set_color(col);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 1.4,
        ..Stroke::default()
    };
    for radius in [4.2f32, 7.2f32] {
        let mut pb = PathBuilder::new();
        for i in 0..=10 {
            let deg = -135.0 + 90.0 * (i as f32 / 10.0);
            let rad = deg.to_radians();
            let x = cx + radius * rad.cos();
            let y = cy + 3.5 + radius * rad.sin();
            if i == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
        if let Some(path) = pb.finish() {
            pixmap.stroke_path(&path, &paint, &stroke, SkTransform::identity(), None);
        }
    }
}

fn draw_battery_glyph(pixmap: &mut Pixmap, x: f32, y: f32, pct: u8, charging: bool) {
    let border = Color::from_rgba8(0xdf, 0xdb, 0xd2, 0xff);
    assets::stroke_rounded_rect(pixmap, x, y, 14.0, 9.0, 1.5, 1.2, border);
    assets::fill_rounded_rect(pixmap, x + 14.5, y + 2.5, 2.0, 4.0, 0.5, border);

    let fill_w = (10.0 * (pct.min(100) as f32 / 100.0)).max(1.0);
    let fill_col = if charging {
        Color::from_rgba8(0x73, 0xd2, 0x16, 0xff)
    } else if pct <= 15 {
        Color::from_rgba8(0xef, 0x29, 0x29, 0xff)
    } else {
        border
    };
    assets::fill_rounded_rect(pixmap, x + 2.0, y + 2.0, fill_w, 5.0, 0.5, fill_col);
}

fn draw_volume_glyph(pixmap: &mut Pixmap, x: f32, cy: f32, muted: bool, pct: u8) {
    let col = if muted {
        Color::from_rgba8(0x9a, 0x95, 0x8e, 0xff)
    } else {
        Color::from_rgba8(0xdf, 0xdb, 0xd2, 0xff)
    };
    let mut paint = Paint::default();
    paint.set_color(col);
    paint.anti_alias = true;

    let mut pb = PathBuilder::new();
    pb.move_to(x, cy - 2.2);
    pb.line_to(x + 3.0, cy - 2.2);
    pb.line_to(x + 6.5, cy - 5.2);
    pb.line_to(x + 6.5, cy + 5.2);
    pb.line_to(x + 3.0, cy + 2.2);
    pb.line_to(x, cy + 2.2);
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint, FillRule::Winding, SkTransform::identity(), None);
    }

    let stroke = Stroke {
        width: 1.3,
        ..Stroke::default()
    };
    if muted {
        let mut xb = PathBuilder::new();
        xb.move_to(x + 9.0, cy - 2.8);
        xb.line_to(x + 13.5, cy + 2.8);
        xb.move_to(x + 13.5, cy - 2.8);
        xb.line_to(x + 9.0, cy + 2.8);
        if let Some(path) = xb.finish() {
            pixmap.stroke_path(&path, &paint, &stroke, SkTransform::identity(), None);
        }
    } else if pct > 0 {
        let arcs = if pct > 55 { 2 } else { 1 };
        for a in 0..arcs {
            let r = 3.2 + a as f32 * 2.5;
            let mut ab = PathBuilder::new();
            for i in 0..=8 {
                let deg = -48.0 + 96.0 * (i as f32 / 8.0);
                let rad = deg.to_radians();
                let px = x + 7.2 + r * rad.cos();
                let py = cy + r * rad.sin();
                if i == 0 {
                    ab.move_to(px, py);
                } else {
                    ab.line_to(px, py);
                }
            }
            if let Some(path) = ab.finish() {
                pixmap.stroke_path(&path, &paint, &stroke, SkTransform::identity(), None);
            }
        }
    }
}

fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, SkTransform::identity(), None);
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
    use crate::shell::dbus_menu::MenuEntry;

    fn sample_status() -> SystemStatus {
        SystemStatus {
            clock_text: "14:30".into(),
            date_text: "Fri Dec 25".into(),
            battery_pct: Some(85),
            battery_charging: false,
            volume_pct: Some(70),
            muted: false,
            network_online: true,
        }
    }

    fn sample_menu(win_id: u64) -> WindowMenuData {
        WindowMenuData {
            window_id: win_id,
            top_items: vec![
                MenuEntry {
                    id: "file".into(),
                    label: "File".into(),
                    enabled: true,
                    is_separator: false,
                    action: None,
                    dbusmenu_id: Some(1),
                    children: vec![MenuEntry {
                        id: "new".into(),
                        label: "New Window".into(),
                        enabled: true,
                        is_separator: false,
                        action: Some("app.new".into()),
                        dbusmenu_id: Some(2),
                        children: Vec::new(),
                    }],
                },
                MenuEntry {
                    id: "edit".into(),
                    label: "Edit".into(),
                    enabled: true,
                    is_separator: false,
                    action: None,
                    dbusmenu_id: Some(3),
                    children: Vec::new(),
                },
            ],
            flat_commands: Vec::new(),
        }
    }

    #[test]
    fn panel_overlay_buttons_hit_test() {
        let mut panel = PanelState::new();
        let out = Size::from((1280, 800));
        let status = sample_status();
        let dash = ShellOverlay::Dash {
            maximized: false,
            query: String::new(),
            lens: 0,
            selected: 0,
        };
        panel.sync_layout(out, &[], None, &status, &dash, false, false);

        assert_eq!(
            panel.hit_test_panel(Point::from((12.0, 12.0))),
            Some(PanelHit::OverlayClose)
        );
        assert_eq!(
            panel.hit_test_panel(Point::from((32.0, 12.0))),
            Some(PanelHit::OverlayMinimize)
        );
        assert_eq!(
            panel.hit_test_panel(Point::from((52.0, 12.0))),
            Some(PanelHit::OverlayMaximize)
        );
        assert_eq!(
            panel.hit_test_panel(Point::from((1265.0, 12.0))),
            Some(PanelHit::PowerButton)
        );
    }

    #[test]
    fn panel_maximized_window_buttons_and_global_menu_layout() {
        let mut panel = PanelState::new();
        let out = Size::from((1280, 800));
        let status = sample_status();
        let wins = vec![ShellWindowSnapshot {
            id: 42,
            app_id: "gedit".into(),
            title: "Document 1".into(),
            active: true,
            maximized: true,
            fullscreen: false,
            minimized: false,
            workspace: (0, 0),
        }];
        let menu = sample_menu(42);
        panel.sync_layout(out, &wins, Some(&menu), &status, &ShellOverlay::None, false, false);

        assert_eq!(
            panel.hit_test_panel(Point::from((10.0, 12.0))),
            Some(PanelHit::WinClose(42))
        );
        assert_eq!(
            panel.hit_test_panel(Point::from((30.0, 12.0))),
            Some(PanelHit::WinMinimize(42))
        );
        assert_eq!(
            panel.hit_test_panel(Point::from((50.0, 12.0))),
            Some(PanelHit::WinMaximize(42))
        );
        // Global menu starts cleanly to the right of the window buttons (`x >= 70`).
        assert_eq!(panel.layout.menu_items.len(), 2);
        assert!(panel.layout.menu_items[0].0.loc.x >= PANEL_TEXT_AFTER_BUTTONS_X);
        let first_mid_x = panel.layout.menu_items[0].0.loc.x as f64 + 10.0;
        assert_eq!(
            panel.hit_test_panel(Point::from((first_mid_x, 12.0))),
            Some(PanelHit::MenuItem(0))
        );
    }

    #[test]
    fn panel_renders_and_opens_session_dropdown() {
        let mut panel = PanelState::new();
        let mut assets = AssetCache::new();
        let out = Size::from((1280, 800));
        let status = sample_status();
        let ((rect, _buf, needs_blur), popup) = panel.render(
            out,
            &[],
            None,
            &status,
            &ShellOverlay::None,
            false,
            false,
            &mut assets,
        );
        assert_eq!(rect.size, Size::from((1280, PANEL_HEIGHT)));
        assert!(!needs_blur);
        assert!(popup.is_none());

        panel.open_session_menu = true;
        let ((_, _, _), popup) = panel.render(
            out,
            &[],
            None,
            &status,
            &ShellOverlay::None,
            false,
            false,
            &mut assets,
        );
        let (popup_rect, _) = popup.expect("session dropdown should render");
        assert_eq!(popup_rect.loc.y, PANEL_HEIGHT);
        assert!(popup_rect.size.w >= POPUP_MIN_W);
    }
}
