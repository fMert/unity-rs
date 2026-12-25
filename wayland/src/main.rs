// SPDX-License-Identifier: GPL-3.0-or-later
// Input, grabs and protocol handling adapted from Smithay Smallvil (LICENSE.smithay).
mod grabs;
mod handlers;
mod input;
mod preview;
mod state;
mod winit;

use smithay::reexports::{
    calloop::EventLoop,
    wayland_server::{Display, DisplayHandle},
};
pub use state::Unity;
use std::{
    env,
    process::{Child, Command},
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct CalloopData {
    state: Unity,
    display_handle: DisplayHandle,
    quit: bool,
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn main() -> Result {
    let mut args = env::args_os().skip(1);
    let mode = args
        .next()
        .ok_or("Expected --unity, --test or -- COMMAND")?;
    let mut event_loop = EventLoop::try_new()?;
    let display = Display::new()?;
    let display_handle = display.handle();
    let state = Unity::new(&mut event_loop, display)?;
    let mut data = CalloopData {
        state,
        display_handle,
        quit: false,
    };
    let mut output = winit::OutputWindow::new(&mut event_loop, &mut data)?;
    let socket = &data.state.socket_name;
    let test = mode == "--test";
    let child = if mode == "--" {
        Command::new(args.next().ok_or("Missing Wayland application")?)
            .args(args)
            .env("WAYLAND_DISPLAY", socket)
            .env("XDG_SESSION_TYPE", "wayland")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .spawn()?
    } else if mode == "--unity" || test {
        preview::start(socket, output.size())?
    } else {
        return Err("Unknown mode".into());
    };
    eprintln!("Unity Wayland socket: {}", socket.to_string_lossy());
    let mut process = Process(child);
    let mut session = None;
    let started = Instant::now();
    let mut rendered = false;
    let mut capture: Option<std::thread::JoinHandle<std::result::Result<(), String>>> = None;
    let mut next_draw = started;
    loop {
        let now = Instant::now();
        let timeout = if data.state.dirty {
            next_draw.saturating_duration_since(now)
        } else {
            Duration::from_millis(100)
        };
        event_loop.dispatch(timeout, &mut data)?;
        if data.quit {
            if test {
                return Err("Closed during test".into());
            }
            return Ok(());
        }
        if let Some(status) = process.0.try_wait()? {
            if mode == "--" && status.success() {
                if !rendered {
                    return Err("Client exited without a visible Wayland surface".into());
                }
                eprintln!("Wayland client rendered successfully");
                return Ok(());
            }
            return Err(format!("Child exited: {status}").into());
        }
        if mode != "--" {
            preview::check_session(&mut session, started)?;
        }
        data.state.space.refresh();
        data.state.popups.cleanup();
        if data.state.dirty && Instant::now() >= next_draw {
            rendered |= output.draw(&data.state)?;
            data.state.dirty = false;
            next_draw = Instant::now() + Duration::from_micros(16_667);
        }
        data.display_handle.flush_clients()?;
        if capture.as_ref().is_some_and(|handle| handle.is_finished()) {
            return capture
                .take()
                .unwrap()
                .join()
                .map_err(|_| "Capture thread failed")?
                .map_err(Into::into);
        }
        if test && capture.is_none() && started.elapsed() >= Duration::from_secs(7) {
            if !rendered {
                return Err("No Wayland frames submitted".into());
            }
            // Keep dispatching Wayland while xprop and xwd wait for Xwayland.
            capture = Some(std::thread::spawn(|| {
                preview::capture().map_err(|e| e.to_string())
            }));
        }
    }
}
