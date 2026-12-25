// SPDX-License-Identifier: GPL-3.0-or-later
//! Input handling (keyboard + Unity 7 compositor shortcuts in --session mode,
//! absolute & relative pointer motion, click-to-focus, and scroll axes).

use crate::{
    state::Unity,
    window_ext::{self, TileZone},
};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    desktop::layer_map_for_output,
    input::{
        keyboard::{keysyms, FilterResult, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::SERIAL_COUNTER,
    wayland::shell::wlr_layer::Layer,
};

#[derive(Debug, Clone, Copy)]
enum CompositorAction {
    CloseFocused,
    CycleFocus(bool),
    MaximizeOrRestore,
    RestoreOrMinimize,
    Tile(TileZone),
    ToggleShowDesktop,
}

fn match_unity_shortcut(mods: &ModifiersState, sym: u32) -> Option<CompositorAction> {
    if mods.alt && !mods.ctrl && !mods.logo && sym == keysyms::KEY_F4 {
        return Some(CompositorAction::CloseFocused);
    }
    if mods.alt && !mods.ctrl && !mods.logo && (sym == keysyms::KEY_Tab || sym == keysyms::KEY_ISO_Left_Tab) {
        return Some(CompositorAction::CycleFocus(mods.shift || sym == keysyms::KEY_ISO_Left_Tab));
    }
    if mods.logo && !mods.alt {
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
        match sym {
            keysyms::KEY_KP_4 | keysyms::KEY_KP_Left => return Some(CompositorAction::Tile(TileZone::Left)),
            keysyms::KEY_KP_6 | keysyms::KEY_KP_Right => return Some(CompositorAction::Tile(TileZone::Right)),
            keysyms::KEY_KP_8 | keysyms::KEY_KP_Up => return Some(CompositorAction::Tile(TileZone::Top)),
            keysyms::KEY_KP_2 | keysyms::KEY_KP_Down => return Some(CompositorAction::Tile(TileZone::Bottom)),
            keysyms::KEY_KP_7 | keysyms::KEY_KP_Home => return Some(CompositorAction::Tile(TileZone::TopLeft)),
            keysyms::KEY_KP_9 | keysyms::KEY_KP_Page_Up => return Some(CompositorAction::Tile(TileZone::TopRight)),
            keysyms::KEY_KP_1 | keysyms::KEY_KP_End => return Some(CompositorAction::Tile(TileZone::BottomLeft)),
            keysyms::KEY_KP_3 | keysyms::KEY_KP_Page_Down => return Some(CompositorAction::Tile(TileZone::BottomRight)),
            keysyms::KEY_KP_5 | keysyms::KEY_KP_Begin => return Some(CompositorAction::MaximizeOrRestore),
            _ => {}
        }
    }
    None
}

impl Unity {
    fn execute_action(&mut self, action: CompositorAction) {
        match action {
            CompositorAction::CloseFocused => {
                if let Some(win) = self.focused_window() {
                    self.close_window(&win);
                }
            }
            CompositorAction::CycleFocus(reverse) => self.cycle_focus(reverse),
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
        }
    }

    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        self.dirty = true;
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let state = event.state();
                let handle_shortcuts = self.handle_shortcuts;

                let action = self.seat.get_keyboard().unwrap().input::<CompositorAction, _>(
                    self,
                    event.key_code(),
                    state,
                    serial,
                    time,
                    |_, modifiers, keysym| {
                        if handle_shortcuts && state == KeyState::Pressed {
                            let sym = keysym.modified_sym().raw();
                            if let Some(act) = match_unity_shortcut(modifiers, sym) {
                                return FilterResult::Intercept(act);
                            }
                        }
                        FilterResult::Forward
                    },
                );
                if let Some(action) = action {
                    self.execute_action(action);
                }
            }
            InputEvent::PointerMotion { event } => {
                let output_geo = self.output_geometry();
                let delta = event.delta();
                let mut pos = self.pointer_location + delta;
                pos.x = pos
                    .x
                    .clamp(output_geo.loc.x as f64, (output_geo.loc.x + output_geo.size.w - 1) as f64);
                pos.y = pos
                    .y
                    .clamp(output_geo.loc.y as f64, (output_geo.loc.y + output_geo.size.h - 1) as f64);
                self.pointer_location = pos;

                let serial = SERIAL_COUNTER.next_serial();
                let under = self.surface_under(pos);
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
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let Some(output) = self.space.outputs().next() else {
                    return;
                };
                let Some(output_geo) = self.space.output_geometry(output) else {
                    return;
                };

                let pos = event.position_transformed(output_geo.size) + output_geo.loc.to_f64();
                self.pointer_location = pos;

                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                let under = self.surface_under(pos);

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
            }
            InputEvent::PointerButton { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();
                let serial = SERIAL_COUNTER.next_serial();
                let button = event.button_code();
                let button_state = event.state();

                if ButtonState::Pressed == button_state && !pointer.is_grabbed() {
                    let pos = pointer.current_location();
                    // Check interactive overlay/top layer-shell surfaces first.
                    let layer_focus: Option<WlSurface> = self.space.outputs().next().and_then(|o| {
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
                    } else if let Some((window, _loc)) = self
                        .space
                        .element_under(pos)
                        .map(|(w, l)| (w.clone(), l))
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
                let source = event.source();

                let horizontal_amount = event.amount(Axis::Horizontal).unwrap_or_else(|| {
                    event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.
                });
                let vertical_amount = event.amount(Axis::Vertical).unwrap_or_else(|| {
                    event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.
                });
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
