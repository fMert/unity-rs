// SPDX-License-Identifier: GPL-3.0-or-later
//! Input handling: keyboard + Unity 7 compositor shortcuts (workspaces, tiling,
//! maximize/restore, Alt+Tab, Alt+F4), SSD titlebar/button/edge interaction,
//! absolute & relative pointer motion, click-to-focus, and scroll axes.

use crate::{
    decorations::{self, DecoHit},
    grabs::{MoveSurfaceGrab, ResizeEdge, ResizeSurfaceGrab},
    overview::NavDir,
    state::{Unity, WORKSPACE_COLS, WORKSPACE_ROWS},
    window_ext::{self, TileZone},
};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    desktop::{layer_map_for_output, Window},
    input::{
        keyboard::{keysyms, FilterResult, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, CursorImageStatus, Focus, GrabStartData as PointerGrabStartData,
            MotionEvent, RelativeMotionEvent,
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::shell::wlr_layer::Layer,
};
use std::time::{Duration, Instant};

// UnityScreen::ShowHudTerminate uses the X event timestamps.
const ALT_TAP_DURATION_MS: u32 = 250;

#[derive(Debug, Clone, Copy)]
enum CompositorAction {
    Consumed,
    CloseFocused,
    CycleFocus(bool),
    MaximizeOrRestore,
    RestoreOrMinimize,
    Tile(TileZone),
    ToggleShowDesktop,
    SwitchWorkspace(i8, i8),
    MoveWindowWorkspace(i8, i8),
    ToggleSpread { all_workspaces: bool },
    ToggleExpo,
    OverviewEscape,
    OverviewNav(NavDir),
    OverviewCommit,
    ShellKey(u32, Option<char>),
    LauncherSlot(usize),
    OpenSessionDialog,
}

fn match_unity_shortcut(mods: &ModifiersState, sym: u32) -> Option<CompositorAction> {
    if mods.alt && !mods.ctrl && !mods.logo && sym == keysyms::KEY_F4 {
        return Some(CompositorAction::CloseFocused);
    }
    if mods.alt && !mods.ctrl && !mods.logo && (sym == keysyms::KEY_Tab || sym == keysyms::KEY_ISO_Left_Tab) {
        return Some(CompositorAction::CycleFocus(
            mods.shift || sym == keysyms::KEY_ISO_Left_Tab,
        ));
    }
    if mods.logo && !mods.alt {
        if !mods.ctrl {
            match sym {
                keysyms::KEY_w | keysyms::KEY_W => {
                    return Some(CompositorAction::ToggleSpread {
                        all_workspaces: mods.shift,
                    });
                }
                keysyms::KEY_s | keysyms::KEY_S if !mods.shift => {
                    return Some(CompositorAction::ToggleExpo);
                }
                keysyms::KEY_1..=keysyms::KEY_9 if !mods.shift => {
                    return Some(CompositorAction::LauncherSlot((sym - keysyms::KEY_1) as usize));
                }
                _ => {}
            }
        }
        match sym {
            keysyms::KEY_Up => return Some(CompositorAction::MaximizeOrRestore),
            keysyms::KEY_Down => return Some(CompositorAction::RestoreOrMinimize),
            keysyms::KEY_Left => return Some(CompositorAction::Tile(TileZone::Left)),
            keysyms::KEY_Right => return Some(CompositorAction::Tile(TileZone::Right)),
            keysyms::KEY_d | keysyms::KEY_D => return Some(CompositorAction::ToggleShowDesktop),
            _ => {}
        }
    }
    if mods.ctrl && mods.alt && !mods.logo {
        let dir = match sym {
            keysyms::KEY_Left => Some((-1, 0)),
            keysyms::KEY_Right => Some((1, 0)),
            keysyms::KEY_Up => Some((0, -1)),
            keysyms::KEY_Down => Some((0, 1)),
            _ => None,
        };
        if let Some((dc, dr)) = dir {
            return Some(if mods.shift {
                CompositorAction::MoveWindowWorkspace(dc, dr)
            } else {
                CompositorAction::SwitchWorkspace(dc, dr)
            });
        }
        match sym {
            keysyms::KEY_KP_4 | keysyms::KEY_KP_Left => return Some(CompositorAction::Tile(TileZone::Left)),
            keysyms::KEY_KP_6 | keysyms::KEY_KP_Right => {
                return Some(CompositorAction::Tile(TileZone::Right))
            }
            keysyms::KEY_KP_8 | keysyms::KEY_KP_Up => return Some(CompositorAction::Tile(TileZone::Top)),
            keysyms::KEY_KP_2 | keysyms::KEY_KP_Down => {
                return Some(CompositorAction::Tile(TileZone::Bottom))
            }
            keysyms::KEY_KP_7 | keysyms::KEY_KP_Home => {
                return Some(CompositorAction::Tile(TileZone::TopLeft))
            }
            keysyms::KEY_KP_9 | keysyms::KEY_KP_Page_Up => {
                return Some(CompositorAction::Tile(TileZone::TopRight))
            }
            keysyms::KEY_KP_1 | keysyms::KEY_KP_End => {
                return Some(CompositorAction::Tile(TileZone::BottomLeft))
            }
            keysyms::KEY_KP_3 | keysyms::KEY_KP_Page_Down => {
                return Some(CompositorAction::Tile(TileZone::BottomRight))
            }
            keysyms::KEY_KP_5 | keysyms::KEY_KP_Begin => return Some(CompositorAction::MaximizeOrRestore),
            keysyms::KEY_Delete => return Some(CompositorAction::OpenSessionDialog),
            _ => {}
        }
    }
    None
}

impl Unity {
    fn execute_action(&mut self, action: CompositorAction) {
        match action {
            CompositorAction::Consumed => {}
            CompositorAction::CloseFocused => {
                if let Some(win) = self.focused_window() {
                    self.close_window(&win);
                }
            }
            CompositorAction::CycleFocus(reverse) => {
                if self.shell.is_some()
                    || (self.has_ipc_subscribers() && self.space.elements().any(Self::is_shell_window))
                {
                    self.switcher_pending = true;
                    self.emit_shell_action(if reverse { "switcher_prev" } else { "switcher" });
                } else {
                    self.cycle_focus(reverse);
                }
            }
            CompositorAction::MaximizeOrRestore => {
                if let Some(win) = self.focused_window() {
                    if window_ext::window_is_maximized(&win) {
                        self.unmaximize_window(&win);
                    } else {
                        self.maximize_window(&win);
                    }
                }
            }
            CompositorAction::RestoreOrMinimize => {
                if let Some(win) = self.focused_window() {
                    if window_ext::window_is_fullscreen(&win) {
                        self.unfullscreen_window(&win);
                    } else if window_ext::window_is_maximized(&win) {
                        self.unmaximize_window(&win);
                    } else {
                        self.minimize_window(&win);
                    }
                }
            }
            CompositorAction::Tile(zone) => {
                if let Some(win) = self.focused_window() {
                    self.tile_window(&win, zone);
                }
            }
            CompositorAction::ToggleShowDesktop => self.toggle_show_desktop(),
            CompositorAction::SwitchWorkspace(dc, dr) => {
                let nc = (self.workspace.0 as i8 + dc).clamp(0, WORKSPACE_COLS as i8 - 1) as u8;
                let nr = (self.workspace.1 as i8 + dr).clamp(0, WORKSPACE_ROWS as i8 - 1) as u8;
                self.switch_workspace(nc, nr);
            }
            CompositorAction::MoveWindowWorkspace(dc, dr) => {
                let nc = (self.workspace.0 as i8 + dc).clamp(0, WORKSPACE_COLS as i8 - 1) as u8;
                let nr = (self.workspace.1 as i8 + dr).clamp(0, WORKSPACE_ROWS as i8 - 1) as u8;
                if let Some(win) = self.focused_window() {
                    self.move_window_to_workspace(&win, nc, nr, true);
                }
            }
            CompositorAction::ToggleSpread { all_workspaces } => {
                self.toggle_spread(all_workspaces);
            }
            CompositorAction::ToggleExpo => {
                self.toggle_expo();
            }
            CompositorAction::OverviewEscape => {
                self.exit_overview(true);
            }
            CompositorAction::OverviewNav(dir) => {
                self.overview_navigate(dir);
            }
            CompositorAction::OverviewCommit => {
                self.overview_commit();
            }
            CompositorAction::ShellKey(sym, ch) => {
                let snapshots = self.shell_window_snapshots();
                let cmd = self
                    .shell
                    .as_mut()
                    .map(|s| s.handle_key(sym, ch, &snapshots))
                    .unwrap_or(crate::shell::ShellCommand::None);
                self.execute_shell_command(cmd);
            }
            CompositorAction::LauncherSlot(slot) => {
                let snapshots = self.shell_window_snapshots();
                let cmd = self
                    .shell
                    .as_mut()
                    .map(|s| s.activate_launcher_slot(slot, &snapshots))
                    .unwrap_or(crate::shell::ShellCommand::None);
                self.execute_shell_command(cmd);
            }
            CompositorAction::OpenSessionDialog => {
                self.emit_shell_action("shutdown");
            }
        }
    }

    fn point_in_work_area(&self, pos: Point<f64, Logical>) -> bool {
        let wa = self.work_area();
        pos.x >= wa.loc.x as f64
            && pos.x < (wa.loc.x + wa.size.w) as f64
            && pos.y >= wa.loc.y as f64
            && pos.y < (wa.loc.y + wa.size.h) as f64
    }

    /// Surface hit-test restricted to Unity's shell / top layers (used outside `work_area`
    /// while Spread or Expo is active so Panel & Launcher buttons remain clickable).
    fn shell_surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (surface, loc) = self.surface_under(pos)?;
        let is_shell = self
            .find_window_by_surface(&surface)
            .is_none_or(|w| Self::is_shell_window(&w));
        is_shell.then_some((surface, loc))
    }

    pub(crate) fn decoration_under(&self, pos: Point<f64, Logical>) -> Option<(Window, DecoHit)> {
        if !self.ssd_enabled || self.shell_raised || self.session_locked || self.overview.is_some() {
            return None;
        }
        if let Some(out) = self.space.output_under(pos).next() {
            let map = layer_map_for_output(out);
            let rel = pos - self.space.output_geometry(out)?.loc.to_f64();
            if [Layer::Overlay, Layer::Top]
                .iter()
                .any(|&layer| map.layer_under(layer, rel).is_some())
            {
                return None;
            }
        }
        for win in self.space.elements().rev() {
            let Some(loc) = self.space.element_location(win) else {
                continue;
            };
            let size = win.geometry().size;
            if decorations::should_decorate(win, true) {
                if let Some(hit) = decorations::hit_test(loc, size, pos) {
                    return Some((win.clone(), hit));
                }
            }
            // Stop searching windows behind an opaque client surface that contains `pos`.
            if pos.x >= loc.x as f64
                && pos.x < (loc.x + size.w) as f64
                && pos.y >= loc.y as f64
                && pos.y < (loc.y + size.h) as f64
            {
                return None;
            }
        }
        None
    }

    pub(crate) fn clamp_pointer(&self, pos: Point<f64, Logical>)
        -> Option<(Point<f64, Logical>, Rectangle<i32, Logical>)>
    {
        clamp_to_outputs(pos, self.space.outputs().filter_map(|out| self.space.output_geometry(out)))
    }

    fn update_decoration_cursor(&mut self, pos: Point<f64, Logical>) {
        if let Some((_, hit)) = self.decoration_under(pos) {
            let icon = decorations::cursor_for_hit(hit);
            if !matches!(self.cursor_status, CursorImageStatus::Named(cur) if cur == icon) {
                self.cursor_status = CursorImageStatus::Named(icon);
                self.cursor_dirty = true;
            }
        }
    }

    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        self.dirty = true;
        self.idle_notifier_state.notify_activity(&self.seat);
        let locked = self.session_locked;
        if locked && self.overview.is_some() {
            self.exit_overview(false);
        }
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let state = event.state();
                let handle_shortcuts = self.handle_shortcuts && !locked && !self.are_shortcuts_inhibited();
                let mut shell_trigger: Option<&'static str> = None;

                let action = self.seat.get_keyboard().unwrap().input::<CompositorAction, _>(
                    self,
                    event.key_code(),
                    state,
                    serial,
                    time,
                    |unity, modifiers, keysym| {
                        let sym = keysym.modified_sym().raw();
                        let is_super = sym == keysyms::KEY_Super_L || sym == keysyms::KEY_Super_R;
                        let is_alt = sym == keysyms::KEY_Alt_L || sym == keysyms::KEY_Alt_R;
                        let code = event.key_code();
                        if state == KeyState::Released && unity.intercepted_keys.remove(&code) {
                            return FilterResult::Intercept(CompositorAction::Consumed);
                        }
                        if unity.overview.is_some() && !locked {
                            unity.super_pressed_alone = false;
                            unity.alt_tap_start = None;
                            if state == KeyState::Pressed {
                                if let Some(act) = match_unity_shortcut(modifiers, sym) {
                                    if matches!(
                                        act,
                                        CompositorAction::ToggleSpread { .. }
                                            | CompositorAction::ToggleExpo
                                    ) {
                                        unity.intercepted_keys.insert(code);
                                        return FilterResult::Intercept(act);
                                    }
                                }
                                let ov_act = match sym {
                                    keysyms::KEY_Escape => CompositorAction::OverviewEscape,
                                    keysyms::KEY_Left => CompositorAction::OverviewNav(NavDir::Left),
                                    keysyms::KEY_Right => {
                                        CompositorAction::OverviewNav(NavDir::Right)
                                    }
                                    keysyms::KEY_Up => CompositorAction::OverviewNav(NavDir::Up),
                                    keysyms::KEY_Down => CompositorAction::OverviewNav(NavDir::Down),
                                    keysyms::KEY_Tab => CompositorAction::OverviewNav(
                                        if modifiers.shift {
                                            NavDir::Prev
                                        } else {
                                            NavDir::Next
                                        },
                                    ),
                                    keysyms::KEY_ISO_Left_Tab => {
                                        CompositorAction::OverviewNav(NavDir::Prev)
                                    }
                                    keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                                        CompositorAction::OverviewCommit
                                    }
                                    _ => CompositorAction::Consumed,
                                };
                                unity.intercepted_keys.insert(code);
                                return FilterResult::Intercept(ov_act);
                            }
                            return FilterResult::Intercept(CompositorAction::Consumed);
                        }
                        if handle_shortcuts {
                            let shell_modal = unity
                                .shell
                                .as_ref()
                                .is_some_and(|s| s.has_modal_overlay());
                            if state == KeyState::Pressed {
                                if is_super && !modifiers.ctrl && !modifiers.alt && !modifiers.shift {
                                    unity.super_pressed_alone = true;
                                    unity.super_press_time = Some(Instant::now());
                                    shell_trigger = Some("super_press");
                                    unity.alt_tap_start = None;
                                } else if is_alt && !modifiers.ctrl && !modifiers.logo && !modifiers.shift {
                                    unity.alt_tap_start = Some(time);
                                    shell_trigger = Some("alt_press");
                                    unity.super_pressed_alone = false;
                                    unity.super_press_time = None;
                                } else {
                                    if unity.super_pressed_alone {
                                        shell_trigger = Some("super_cancel");
                                    }
                                    unity.super_pressed_alone = false;
                                    unity.super_press_time = None;
                                    unity.alt_tap_start = None;
                                }
                                if shell_modal && !is_super && !is_alt {
                                    if let Some(act) = match_unity_shortcut(modifiers, sym) {
                                        if matches!(
                                            act,
                                            CompositorAction::CycleFocus(_)
                                                | CompositorAction::ToggleSpread { .. }
                                                | CompositorAction::ToggleExpo
                                        ) {
                                            unity.intercepted_keys.insert(code);
                                            return FilterResult::Intercept(act);
                                        }
                                    }
                                    let ch = keysym.modified_sym().key_char().filter(|c| !c.is_control());
                                    unity.intercepted_keys.insert(code);
                                    return FilterResult::Intercept(CompositorAction::ShellKey(sym, ch));
                                }
                                if sym == keysyms::KEY_Escape
                                    && (unity.switcher_pending || unity.shell_raised || shell_modal)
                                {
                                    unity.switcher_pending = false;
                                    shell_trigger = Some("close_overlays");
                                    unity.intercepted_keys.insert(code);
                                    return FilterResult::Intercept(CompositorAction::Consumed);
                                }
                                if let Some(act) = match_unity_shortcut(modifiers, sym) {
                                    if unity.shell_raised
                                        && !matches!(
                                            act,
                                            CompositorAction::CycleFocus(_)
                                                | CompositorAction::ToggleSpread { .. }
                                                | CompositorAction::ToggleExpo
                                        )
                                    {
                                        return FilterResult::Forward;
                                    }
                                    if matches!(
                                        act,
                                        CompositorAction::ToggleSpread { .. }
                                            | CompositorAction::ToggleExpo
                                    ) {
                                        unity.super_pressed_alone = false;
                                        unity.super_press_time = None;
                                        shell_trigger = Some("super_cancel");
                                    }
                                    unity.intercepted_keys.insert(code);
                                    return FilterResult::Intercept(act);
                                }
                            } else if state == KeyState::Released {
                                if is_super && unity.super_pressed_alone {
                                    shell_trigger = Some("super_release");
                                    unity.super_pressed_alone = false;
                                    unity.super_press_time = None;
                                } else if is_super {
                                    unity.super_press_time = None;
                                } else if is_alt {
                                    shell_trigger = Some(if unity.switcher_pending {
                                        "switcher_commit"
                                    } else if unity
                                        .alt_tap_start
                                        .is_some_and(|start| time.wrapping_sub(start) <= ALT_TAP_DURATION_MS)
                                    {
                                        "hud"
                                    } else {
                                        "alt_release"
                                    });
                                    unity.switcher_pending = false;
                                    unity.alt_tap_start = None;
                                }
                            }
                        }
                        FilterResult::Forward
                    },
                );
                if let Some(action) = action {
                    self.execute_action(action);
                }
                if let Some(trigger) = shell_trigger {
                    self.emit_shell_action(trigger);
                }
            }
            InputEvent::PointerMotion { event } => {
                let delta = event.delta();
                let Some((pos, output_geo)) = self.clamp_pointer(self.pointer_location + delta) else {
                    return;
                };
                self.pointer_location = pos;

                let serial = SERIAL_COUNTER.next_serial();
                let spread_active = matches!(
                    self.overview,
                    Some(crate::overview::OverviewState {
                        kind: crate::overview::OverviewKind::Spread { .. },
                        ..
                    })
                );
                let out_size = output_geo.size;
                let local = pos - output_geo.loc.to_f64();
                let shell_wants = !locked
                    && self
                        .shell
                        .as_ref()
                        .is_some_and(|s| s.wants_pointer(local, out_size));
                if shell_wants && (self.overview.is_none() || !self.point_in_work_area(pos)) {
                    let snapshots = self.shell_window_snapshots();
                    if let Some(ref mut shell) = self.shell {
                        shell.handle_pointer_motion(local, out_size, &snapshots, spread_active);
                    }
                    self.cursor_status = CursorImageStatus::default_named();
                    self.cursor_dirty = true;
                }
                let under = if locked {
                    self.space.output_under(pos).next()
                        .and_then(|out| self.lock_surfaces.get(out))
                        .map(|s| (s.wl_surface().clone(), output_geo.loc.to_f64()))
                } else if self.overview.is_some() {
                    if self.point_in_work_area(pos) {
                        self.overview_pointer_motion(pos);
                        None
                    } else if shell_wants {
                        None
                    } else {
                        self.shell_surface_under(pos)
                    }
                } else if shell_wants {
                    None
                } else {
                    self.surface_under(pos)
                };
                let pointer = self.seat.get_pointer().unwrap();
                pointer.motion(
                    self,
                    under.clone(),
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.relative_motion(
                    self,
                    under,
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel: event.delta_unaccel(),
                        utime: event.time(),
                    },
                );
                pointer.frame(self);
                if !locked && self.overview.is_none() {
                    self.update_decoration_cursor(pos);
                }
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let Some(bounds) = self.space.outputs()
                    .filter_map(|out| self.space.output_geometry(out))
                    .reduce(Rectangle::merge) else { return };
                let raw = event.position_transformed(bounds.size) + bounds.loc.to_f64();
                let Some((pos, output_geo)) = self.clamp_pointer(raw) else { return };
                self.pointer_location = pos;

                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                let spread_active = matches!(
                    self.overview,
                    Some(crate::overview::OverviewState {
                        kind: crate::overview::OverviewKind::Spread { .. },
                        ..
                    })
                );
                let out_size = output_geo.size;
                let local = pos - output_geo.loc.to_f64();
                let shell_wants = !locked
                    && self
                        .shell
                        .as_ref()
                        .is_some_and(|s| s.wants_pointer(local, out_size));
                if shell_wants && (self.overview.is_none() || !self.point_in_work_area(pos)) {
                    let snapshots = self.shell_window_snapshots();
                    if let Some(ref mut shell) = self.shell {
                        shell.handle_pointer_motion(local, out_size, &snapshots, spread_active);
                    }
                    self.cursor_status = CursorImageStatus::default_named();
                    self.cursor_dirty = true;
                }
                let under = if locked {
                    self.space.output_under(pos).next()
                        .and_then(|out| self.lock_surfaces.get(out))
                        .map(|s| (s.wl_surface().clone(), output_geo.loc.to_f64()))
                } else if self.overview.is_some() {
                    if self.point_in_work_area(pos) {
                        self.overview_pointer_motion(pos);
                        None
                    } else if shell_wants {
                        None
                    } else {
                        self.shell_surface_under(pos)
                    }
                } else if shell_wants {
                    None
                } else {
                    self.surface_under(pos)
                };

                pointer.motion(
                    self,
                    under,
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
                if !locked && self.overview.is_none() {
                    self.update_decoration_cursor(pos);
                }
            }
            InputEvent::PointerButton { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();
                let serial = SERIAL_COUNTER.next_serial();
                let button = event.button_code();
                let button_state = event.state();

                const BTN_LEFT: u32 = 0x110;
                const BTN_RIGHT: u32 = 0x111;
                if !locked && !pointer.is_grabbed() {
                    let pos = pointer.current_location();
                    let geo = self.output_geometry();
                    let out_size = geo.size;
                    let local = pos - geo.loc.to_f64();
                    let spread_active = matches!(
                        self.overview,
                        Some(crate::overview::OverviewState {
                            kind: crate::overview::OverviewKind::Spread { .. },
                            ..
                        })
                    );
                    let shell_wants = self
                        .shell
                        .as_ref()
                        .is_some_and(|s| s.wants_pointer(local, out_size));
                    if shell_wants && (self.overview.is_none() || !self.point_in_work_area(pos)) {
                        let snapshots = self.shell_window_snapshots();
                        let pressed = button_state == ButtonState::Pressed;
                        let cmd = self
                            .shell
                            .as_mut()
                            .map(|s| {
                                s.handle_pointer_button(
                                    local,
                                    button,
                                    pressed,
                                    out_size,
                                    &snapshots,
                                    spread_active,
                                )
                            })
                            .unwrap_or(crate::shell::ShellCommand::None);
                        self.execute_shell_command(cmd);
                        return;
                    }
                }
                if self.overview.is_some() && !locked {
                    let pos = pointer.current_location();
                    if self.point_in_work_area(pos) {
                        if button_state == ButtonState::Pressed && button == BTN_LEFT {
                            if let Some(idx) = self.overview_hit_test(pos) {
                                if let Some(ref mut ov) = self.overview {
                                    ov.selected_index = idx;
                                }
                                self.overview_commit();
                            } else {
                                self.exit_overview(true);
                            }
                        }
                        return;
                    }
                    // Outside work_area (Panel / Launcher): only forward to Unity shell.
                    if self.shell_surface_under(pos).is_none() {
                        if button_state == ButtonState::Pressed && button == BTN_LEFT {
                            self.exit_overview(true);
                        }
                        return;
                    }
                    pointer.button(
                        self,
                        &ButtonEvent {
                            button,
                            state: button_state,
                            serial,
                            time: event.time_msec(),
                        },
                    );
                    pointer.frame(self);
                    return;
                }
                if button_state == ButtonState::Released && button == BTN_LEFT {
                    if let Some((id, hit)) = self.pressed_decoration.take() {
                        if let Some((window, current)) = self.decoration_under(pointer.current_location()) {
                            if id == window_ext::window_id(&window) && current == hit {
                                match hit {
                                    DecoHit::Close => self.close_window(&window),
                                    DecoHit::Minimize => self.minimize_window(&window),
                                    DecoHit::Maximize => self.maximize_window(&window),
                                    _ => {}
                                }
                            }
                        }
                        return;
                    }
                }
                if ButtonState::Pressed == button_state && !pointer.is_grabbed() && !locked {
                    self.alt_tap_start = None;
                    if self.super_pressed_alone {
                        self.super_pressed_alone = false;
                        self.emit_shell_action("super_cancel");
                    }
                    let pos = pointer.current_location();
                    let alt_held = self.seat.get_keyboard().is_some_and(|kb| kb.modifier_state().alt);

                    // Classic Unity 7 / Compiz Alt+Left-Drag move & Alt+Right-Drag resize
                    // anywhere inside a window (works for both CSD Wayland and XWayland apps).
                    if self.handle_shortcuts && alt_held && (button == BTN_LEFT || button == BTN_RIGHT) {
                        if let Some((window, loc)) =
                            self.space.element_under(pos).map(|(w, l)| (w.clone(), l))
                        {
                            if !window_ext::window_is_override_redirect(&window)
                                && !Unity::is_shell_window(&window)
                            {
                                self.focus_window(Some(window.clone()), serial);
                                let start_data = PointerGrabStartData {
                                    focus: None,
                                    button,
                                    location: pos,
                                };
                                if button == BTN_LEFT {
                                    if window_ext::window_is_maximized(&window) {
                                        self.unmaximize_window(&window);
                                    }
                                    let cur_loc = self.space.element_location(&window).unwrap_or(loc);
                                    let grab = MoveSurfaceGrab {
                                        start_data,
                                        window,
                                        initial_window_location: cur_loc,
                                    };
                                    pointer.set_grab(self, grab, serial, Focus::Clear);
                                } else {
                                    let size = window.geometry().size;
                                    let rel = pos - loc.to_f64();
                                    let mut edges = ResizeEdge::empty();
                                    edges |= if rel.x < size.w as f64 * 0.5 {
                                        ResizeEdge::LEFT
                                    } else {
                                        ResizeEdge::RIGHT
                                    };
                                    edges |= if rel.y < size.h as f64 * 0.5 {
                                        ResizeEdge::TOP
                                    } else {
                                        ResizeEdge::BOTTOM
                                    };
                                    let grab = ResizeSurfaceGrab::start(
                                        start_data,
                                        window,
                                        edges,
                                        Rectangle::new(loc, size),
                                    );
                                    pointer.set_grab(self, grab, serial, Focus::Clear);
                                }
                                return;
                            }
                        }
                    }

                    // Handle Unity 7 SSD titlebar / button / border clicks first.
                    if let Some((window, hit)) = self.decoration_under(pos) {
                        if button != BTN_LEFT {
                            return;
                        }
                        self.focus_window(Some(window.clone()), serial);
                        let loc = self.space.element_location(&window).unwrap_or_default();
                        let size = window.geometry().size;
                        match hit {
                            DecoHit::Close | DecoHit::Minimize | DecoHit::Maximize => {
                                self.pressed_decoration = Some((window_ext::window_id(&window), hit));
                                return;
                            }
                            DecoHit::Titlebar => {
                                let id = window_ext::window_id(&window);
                                let now = Instant::now();
                                if let Some((prev_id, prev_t)) = self.last_titlebar_click {
                                    if prev_id == id
                                        && now.duration_since(prev_t) < Duration::from_millis(400)
                                    {
                                        self.last_titlebar_click = None;
                                        if window_ext::window_is_maximized(&window) {
                                            self.unmaximize_window(&window);
                                        } else {
                                            self.maximize_window(&window);
                                        }
                                        return;
                                    }
                                }
                                self.last_titlebar_click = Some((id, now));
                                let start_data = PointerGrabStartData {
                                    focus: None,
                                    button,
                                    location: pos,
                                };
                                let grab = MoveSurfaceGrab {
                                    start_data,
                                    window,
                                    initial_window_location: loc,
                                };
                                pointer.set_grab(self, grab, serial, Focus::Clear);
                                return;
                            }
                            DecoHit::Resize(edges) => {
                                let start_data = PointerGrabStartData {
                                    focus: None,
                                    button,
                                    location: pos,
                                };
                                let grab = ResizeSurfaceGrab::start(
                                    start_data,
                                    window,
                                    edges,
                                    Rectangle::new(loc, size),
                                );
                                pointer.set_grab(self, grab, serial, Focus::Clear);
                                return;
                            }
                        }
                    }

                    // Check interactive overlay/top layer-shell surfaces.
                    let layer_focus: Option<WlSurface> = self.space.output_under(pos).next().and_then(|o| {
                        let out_geo = self.space.output_geometry(o)?;
                        let rel = pos - out_geo.loc.to_f64();
                        let map = layer_map_for_output(o);
                        for layer in [Layer::Overlay, Layer::Top] {
                            if let Some(surface) = map.layer_under(layer, rel) {
                                if surface.can_receive_keyboard_focus() {
                                    return Some(surface.wl_surface().clone());
                                }
                            }
                        }
                        None
                    });

                    if let Some(layer_surface) = layer_focus {
                        if let Some(keyboard) = self.seat.get_keyboard() {
                            keyboard.set_focus(self, Some(layer_surface), serial);
                        }
                    } else if let Some((window, _loc)) =
                        self.space.element_under(pos).map(|(w, l)| (w.clone(), l))
                    {
                        if !window_ext::window_is_override_redirect(&window) {
                            self.focus_window(Some(window), serial);
                        }
                    } else {
                        self.focus_window(None, serial);
                    }
                }

                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event, .. } => {
                if self.overview.is_some() && !locked && self.point_in_work_area(self.pointer_location)
                {
                    return;
                }
                let source = event.source();

                let horizontal_amount = event
                    .amount(Axis::Horizontal)
                    .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.);
                let vertical_amount = event
                    .amount(Axis::Vertical)
                    .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.);
                let horizontal_amount_discrete = event.amount_v120(Axis::Horizontal);
                let vertical_amount_discrete = event.amount_v120(Axis::Vertical);

                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal_amount != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal_amount);
                    if let Some(discrete) = horizontal_amount_discrete {
                        frame = frame.v120(Axis::Horizontal, discrete as i32);
                    }
                }
                if vertical_amount != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical_amount);
                    if let Some(discrete) = vertical_amount_discrete {
                        frame = frame.v120(Axis::Vertical, discrete as i32);
                    }
                }

                if source == AxisSource::Finger {
                    if event.amount(Axis::Horizontal) == Some(0.0) {
                        frame = frame.stop(Axis::Horizontal);
                    }
                    if event.amount(Axis::Vertical) == Some(0.0) {
                        frame = frame.stop(Axis::Vertical);
                    }
                }

                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unity_shortcuts_respect_modifiers_and_direction() {
        let mut mods = ModifiersState {
            logo: true,
            ..Default::default()
        };
        assert!(matches!(
            match_unity_shortcut(&mods, keysyms::KEY_d),
            Some(CompositorAction::ToggleShowDesktop)
        ));
        assert!(matches!(
            match_unity_shortcut(&mods, keysyms::KEY_w),
            Some(CompositorAction::ToggleSpread {
                all_workspaces: false
            })
        ));
        assert!(matches!(
            match_unity_shortcut(&mods, keysyms::KEY_s),
            Some(CompositorAction::ToggleExpo)
        ));
        mods.shift = true;
        assert!(matches!(
            match_unity_shortcut(&mods, keysyms::KEY_W),
            Some(CompositorAction::ToggleSpread {
                all_workspaces: true
            })
        ));
        assert!(match_unity_shortcut(&mods, keysyms::KEY_S).is_none());
        mods.shift = false;
        mods.logo = false;
        mods.alt = true;
        assert!(matches!(
            match_unity_shortcut(&mods, keysyms::KEY_Tab),
            Some(CompositorAction::CycleFocus(false))
        ));
        mods.ctrl = true;
        assert!(match_unity_shortcut(&mods, keysyms::KEY_Tab).is_none());
        assert!(matches!(
            match_unity_shortcut(&mods, keysyms::KEY_Left),
            Some(CompositorAction::SwitchWorkspace(-1, 0))
        ));
        mods.shift = true;
        assert!(matches!(
            match_unity_shortcut(&mods, keysyms::KEY_Down),
            Some(CompositorAction::MoveWindowWorkspace(0, 1))
        ));
    }
}

// DRM arranges outputs left-to-right. Select by horizontal position first so a
// pointer crossing onto a shorter display can slide along its bottom edge.
fn clamp_to_outputs(
    pos: Point<f64, Logical>,
    outputs: impl Iterator<Item = Rectangle<i32, Logical>>,
) -> Option<(Point<f64, Logical>, Rectangle<i32, Logical>)> {
    let output = outputs.filter(|r| r.size.w > 0 && r.size.h > 0).min_by_key(|r| {
        let x = pos.x.floor() as i32;
        x.abs_diff(x.clamp(r.loc.x, r.loc.x + r.size.w - 1))
    })?;
    let clamp = |v: f64, start: i32, length: i32| {
        v.clamp(start as f64, (start + length) as f64 - 0.001)
    };
    Some(((clamp(pos.x, output.loc.x, output.size.w),
           clamp(pos.y, output.loc.y, output.size.h)).into(), output))
}

#[test]
fn pointer_crosses_displays_and_stays_in_connected_area() {
    let left = Rectangle::new((0, 0).into(), (1920, 1080).into());
    let right = Rectangle::new((1920, 0).into(), (1280, 720).into());
    for (x, expected) in [(1919.9, left), (1920.0, right), (4000.0, right), (-1.0, left)] {
        let (pos, output) = clamp_to_outputs((x, 900.0).into(), [right, left].into_iter()).unwrap();
        assert_eq!(output, expected);
        assert!(output.to_f64().contains(pos));
    }
}
