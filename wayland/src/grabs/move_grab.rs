// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from Smithay Smallvil (LICENSE.smithay) with Unity Wayland & XWayland fixes.

use crate::{window_ext::TileZone, Unity};
use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle},
};

pub struct MoveSurfaceGrab {
    pub start_data: PointerGrabStartData<Unity>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
}

impl PointerGrab<Unity> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus.
        handle.motion(data, None, event);

        let delta = event.location - self.start_data.location;
        let new_location = (self.initial_window_location.to_f64() + delta).to_i32_round();
        data.space.map_element(self.window.clone(), new_location, false);
        if let Some(x11) = self.window.x11_surface() {
            let mut geo = x11.geometry();
            geo.loc = new_location;
            let _ = x11.configure(Rectangle::new(geo.loc, geo.size));
        }
        data.dirty = true;
    }

    fn relative_motion(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);

        if !handle.current_pressed().contains(&self.start_data.button) {
            // Unity 7 Compiz Grid edge-snapping on drag release:
            // top edge -> maximize; left/right edge -> half-screen tile.
            let wa = data.work_area();
            let loc = handle.current_location();
            let edge_thresh = 8.0;
            let delta = loc - self.start_data.location;
            if data.ssd_enabled && delta.x.abs().max(delta.y.abs()) >= 3.0 {
                if loc.y <= wa.loc.y as f64 + edge_thresh {
                    data.maximize_window(&self.window);
                } else if loc.x <= wa.loc.x as f64 + edge_thresh {
                    data.tile_window(&self.window, TileZone::Left);
                } else if loc.x >= (wa.loc.x + wa.size.w) as f64 - edge_thresh {
                    data.tile_window(&self.window, TileZone::Right);
                }
            }
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(&mut self, data: &mut Unity, handle: &mut PointerInnerHandle<'_, Unity>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event)
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event)
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event)
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event)
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event)
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event)
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event)
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut Unity,
        handle: &mut PointerInnerHandle<'_, Unity>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event)
    }

    fn start_data(&self) -> &PointerGrabStartData<Unity> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut Unity) {
        data.emit_ipc_event("geometry_changed", Some(&self.window));
    }
}
