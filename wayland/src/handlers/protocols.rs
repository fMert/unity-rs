// SPDX-License-Identifier: GPL-3.0-or-later
//! Complete modern Wayland desktop protocol handlers:
//! dmabuf, single-pixel-buffer, alpha-modifier, content-type, presentation-time,
//! foreign-toplevel-list, idle-notify, idle-inhibit, ext-session-lock,
//! wlr-data-control, text-input-v3, keyboard-shortcuts-inhibit,
//! xwayland-keyboard-grab, xdg-foreign-v2, xdg-toplevel-icon, pointer-gestures.

use crate::Unity;
use smithay::{
    backend::allocator::dmabuf::Dmabuf,
    delegate_alpha_modifier, delegate_content_type, delegate_data_control, delegate_dmabuf,
    delegate_foreign_toplevel_list, delegate_idle_inhibit, delegate_idle_notify,
    delegate_keyboard_shortcuts_inhibit, delegate_pointer_gestures, delegate_presentation,
    delegate_session_lock, delegate_single_pixel_buffer, delegate_text_input_manager,
    delegate_xdg_foreign, delegate_xdg_toplevel_icon, delegate_xwayland_keyboard_grab,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel,
        wayland_server::{protocol::{wl_output::WlOutput, wl_surface::WlSurface}, Resource},
    },
    utils::SERIAL_COUNTER,
    wayland::{
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState},
        idle_inhibit::IdleInhibitHandler,
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor,
        },
        selection::wlr_data_control::{DataControlHandler, DataControlState},
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
        xdg_toplevel_icon::XdgToplevelIconHandler,
        xwayland_keyboard_grab::XWaylandKeyboardGrabHandler,
    },
};

//
// DMA-BUF (zero-copy GPU surfaces)
//

impl DmabufHandler for Unity {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        self.pending_dmabufs.push((dmabuf, notifier));
        self.dirty = true;
    }
}
delegate_dmabuf!(Unity);

//
// Single-pixel buffer, Alpha modifier, Content type, Presentation time, Text input, Pointer gestures
//

delegate_single_pixel_buffer!(Unity);
delegate_alpha_modifier!(Unity);
delegate_content_type!(Unity);
delegate_presentation!(Unity);
delegate_text_input_manager!(Unity);
delegate_pointer_gestures!(Unity);

//
// Foreign Toplevel List (standard taskbar/portal window listing)
//

impl ForeignToplevelListHandler for Unity {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list_state
    }
}
delegate_foreign_toplevel_list!(Unity);

//
// Idle Notify & Idle Inhibit (power management + media playback sleep inhibition)
//

impl IdleNotifierHandler for Unity {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}
delegate_idle_notify!(Unity);

impl IdleInhibitHandler for Unity {
    fn inhibit(&mut self, surface: WlSurface) {
        if !self.idle_inhibitors.contains(&surface) {
            self.idle_inhibitors.push(surface);
            self.idle_notifier_state.set_is_inhibited(true);
        }
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.retain(|s| s != &surface);
        self.idle_notifier_state
            .set_is_inhibited(!self.idle_inhibitors.is_empty());
    }
}
delegate_idle_inhibit!(Unity);

//
// Session Lock (ext-session-lock-v1 — hides all apps & blocks input while locked)
//

impl SessionLockHandler for Unity {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.session_locked { return; }
        self.lock_client = confirmation.ext_session_lock().client().map(|c| c.id());
        self.lock_generation = self.lock_generation.wrapping_add(1);
        self.pending_lock = Some(confirmation);
        self.session_locked = true;
        self.super_pressed_alone = false;
        self.alt_tap_start = None;
        self.switcher_pending = false;
        self.pressed_decoration = None;
        self.last_titlebar_click = None;
        self.cursor_status = smithay::input::pointer::CursorImageStatus::default_named();
        self.cursor_dirty = true;
        let _ = std::fs::remove_file(&self.backdrop_path);
        self.lock_surfaces.clear();
        // Clear focus from underlying desktop applications immediately.
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(kb) = self.seat.get_keyboard() {
            kb.unset_grab(self);
            kb.set_focus(self, None, serial);
        }
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.unset_grab(self, serial, 0);
            pointer.motion(self, None, &smithay::input::pointer::MotionEvent {
                location: self.pointer_location, serial, time: 0,
            });
            pointer.frame(self);
        }
        self.dirty = true;

    }

    fn unlock(&mut self) {
        self.session_locked = false;
        self.lock_client = None;
        self.pending_lock = None;
        self.lock_surfaces.clear();
        self.backdrop_dirty = true;
        self.refocus_top_window();
        self.dirty = true;
        self.emit_ipc_event("session_unlocked", None);
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        if !self.session_locked || !surface.wl_surface().client().is_some_and(|c| Some(c.id()) == self.lock_client) {
            return;
        }
        let Some(output) = smithay::output::Output::from_resource(&output) else { return };
        let Some(geo) = self.space.output_geometry(&output) else { return };
        let out_size = geo.size;
        surface.with_pending_state(|state| {
            state.size = Some((out_size.w.max(1) as u32, out_size.h.max(1) as u32).into());
        });
        surface.send_configure();
        let wl = surface.wl_surface().clone();
        self.lock_surfaces.insert(output, surface);
        if self.session_locked {
            let serial = SERIAL_COUNTER.next_serial();
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, Some(wl), serial);
            }
        }
        self.dirty = true;
    }
}
delegate_session_lock!(Unity);

//
// WLR Data Control (wl-copy / wl-paste / clipboard managers)
//

impl DataControlHandler for Unity {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}
delegate_data_control!(Unity);

//
// Keyboard Shortcuts Inhibit (games / VMs / RDP)
//

impl KeyboardShortcutsInhibitHandler for Unity {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
        self.shortcut_inhibitors.push(inhibitor);
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        self.shortcut_inhibitors.retain(|i| i != &inhibitor);
    }
}
delegate_keyboard_shortcuts_inhibit!(Unity);

//
// XWayland Keyboard Grab
//

impl XWaylandKeyboardGrabHandler for Unity {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        (!self.session_locked).then(|| surface.clone())
    }
}
delegate_xwayland_keyboard_grab!(Unity);

//
// XDG Foreign v2 (xdg-desktop-portal parented dialogs)
//

impl XdgForeignHandler for Unity {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}
delegate_xdg_foreign!(Unity);

//
// XDG Toplevel Icon
//

impl XdgToplevelIconHandler for Unity {
    fn set_icon(&mut self, _toplevel: XdgToplevel, _wl_surface: WlSurface) {
        self.dirty = true;
    }
}
delegate_xdg_toplevel_icon!(Unity);
