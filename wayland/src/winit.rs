// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{CalloopData, Result, Unity};
use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker, element::surface::WaylandSurfaceRenderElement,
            gles::GlesRenderer,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        winit::{dpi::PhysicalSize, window::Window},
    },
    utils::{Physical, Size, Transform},
};
use std::time::Duration;

pub struct OutputWindow {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    tracker: OutputDamageTracker,
}

impl OutputWindow {
    pub fn new(events: &mut EventLoop<CalloopData>, data: &mut CalloopData) -> Result<Self> {
        let (backend, source) = winit::init_from_attributes(
            Window::default_attributes()
                .with_inner_size(PhysicalSize::new(1280, 800))
                .with_resizable(false)
                .with_decorations(false)
                .with_title("Unity 7 — Wayland"),
        )?;
        let mode = Mode {
            size: backend.window_size(),
            refresh: 60_000,
        };
        let output = Output::new(
            "Unity-1".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Unity".into(),
                model: "Nested".into(),
            },
        );
        output.create_global::<Unity>(&data.display_handle);
        output.change_current_state(
            Some(mode),
            Some(Transform::Flipped180),
            None,
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        data.state.space.map_output(&output, (0, 0));
        let tracker = OutputDamageTracker::from_output(&output);
        let target = output.clone();
        events
            .handle()
            .insert_source(source, move |event, _, data| match event {
                WinitEvent::Input(event) => data.state.process_input_event(event),
                WinitEvent::Redraw => data.state.dirty = true,
                WinitEvent::CloseRequested => data.quit = true,
                WinitEvent::Resized { size, .. } if size.w > 0 && size.h > 0 => {
                    target.change_current_state(
                        Some(Mode {
                            size,
                            refresh: 60_000,
                        }),
                        None,
                        None,
                        None,
                    );
                    data.state.dirty = true;
                }
                _ => {}
            })?;
        Ok(Self {
            backend,
            output,
            tracker,
        })
    }
    pub fn size(&self) -> Size<i32, Physical> {
        self.backend.window_size()
    }
    pub fn draw(&mut self, state: &Unity) -> Result<bool> {
        let size = self.size();
        if size.w <= 0 || size.h <= 0 {
            return Ok(false);
        }
        let (renderer, mut fb) = self.backend.bind()?;
        smithay::desktop::space::render_output::<_, WaylandSurfaceRenderElement<GlesRenderer>, _, _>(
            &self.output,
            renderer,
            &mut fb,
            1.0,
            0,
            [&state.space],
            &[],
            &mut self.tracker,
            [0.0, 0.0, 0.0, 1.0],
        )?;
        drop(fb);
        self.backend.submit(None)?;
        let mut visible = false;
        for window in state.space.elements() {
            visible |= window.geometry().size.w > 0;
            window.send_frame(
                &self.output,
                state.start_time.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(self.output.clone()),
            );
        }
        Ok(visible)
    }
}
