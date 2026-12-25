// SPDX-License-Identifier: GPL-3.0-or-later
// Input, grabs and protocol handling adapted from Smithay Smallvil (LICENSE.smithay).
mod decorations;
#[cfg(feature = "drm")]
mod drm;
mod grabs;
mod handlers;
mod input;
mod ipc;
mod overview;
mod preview;
mod state;
mod window_ext;
mod winit;

use smithay::{
    reexports::{
        calloop::EventLoop,
        wayland_server::Display,
    },
    xwayland::{X11Wm, XWayland, XWaylandEvent},
};
pub use state::Unity;
use std::{
    env,
    ffi::OsString,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

enum OutputBackend {
    Winit(Box<winit::OutputWindow>),
    #[cfg(feature = "drm")]
    Drm(drm::DrmBackend),
}

impl OutputBackend {
    fn draw(&mut self, state: &mut Unity) -> Result<bool> {
        match self {
            Self::Winit(w) => w.draw(state),
            #[cfg(feature = "drm")]
            Self::Drm(d) => d.draw(state),
        }
    }

    fn size(&self) -> smithay::utils::Size<i32, smithay::utils::Physical> {
        match self {
            Self::Winit(w) => w.size(),
            #[cfg(feature = "drm")]
            Self::Drm(_) => (1280, 800).into(),
        }
    }
}

fn spawn_client(
    program: &OsString,
    args: &[OsString],
    socket: &std::ffi::OsStr,
    x_display: Option<u32>,
    ipc_path: Option<&std::path::Path>,
    backdrop_path: Option<&std::path::Path>,
) -> Result<Child> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("WAYLAND_DISPLAY", socket)
        .env("XDG_SESSION_TYPE", "wayland")
        .env_remove("WAYLAND_SOCKET");
    if let Some(d) = x_display {
        cmd.env("DISPLAY", format!(":{d}"));
    } else {
        cmd.env_remove("DISPLAY");
    }
    if let Some(ipc) = ipc_path {
        cmd.env("UNITY_WAYLAND_IPC", ipc);
    }
    if let Some(backdrop) = backdrop_path {
        cmd.env("UNITY_WAYLAND_BACKDROP", backdrop);
    }
    Ok(cmd.spawn()?)
}

fn main() -> Result {
    let mut args = env::args_os().skip(1);
    let mode = args
        .next()
        .ok_or("Expected --unity, --session, --test or -- COMMAND")?;
    let is_test = mode == "--test";
    let is_drm_flag = mode == "--drm";
    let is_session = mode == "--session" || is_drm_flag;
    let is_unity = mode == "--unity";
    let is_exec = mode == "--";
    if !(is_test || is_session || is_unity || is_exec) {
        return Err("Unknown mode. Expected --unity, --session, --drm, --test or -- COMMAND".into());
    }
    let use_drm = is_drm_flag
        || (is_session && env::var_os("WAYLAND_DISPLAY").is_none() && env::var_os("DISPLAY").is_none());
    #[cfg(not(feature = "drm"))]
    if use_drm {
        return Err("Bare-metal TTY/DRM backend requires building unity-wayland with `--features drm`".into());
    }

    let mut event_loop: EventLoop<'static, Unity> = EventLoop::try_new()?;
    let display = Display::new()?;
    let mut state = Unity::new(&mut event_loop, display, is_test, is_session)?;
    let mut output = if use_drm {
        #[cfg(feature = "drm")]
        {
            OutputBackend::Drm(drm::DrmBackend::new(&mut event_loop, &mut state)?)
        }
        #[cfg(not(feature = "drm"))]
        {
            unreachable!()
        }
    } else {
        OutputBackend::Winit(Box::new(winit::OutputWindow::new(&mut event_loop, &mut state, is_session)?))
    };
    let socket = state.socket_name.clone();
    let ipc_path = state.ipc.as_ref().map(|s| s.socket_path().to_path_buf());
    let backdrop_path = is_session.then(|| state.backdrop_path.clone());

    let mut pending_session_cmd: Option<(OsString, Vec<OsString>)> = None;
    let mut process: Option<Process> = None;

    if is_exec {
        let program = args.next().ok_or("Missing Wayland application")?;
        let rest: Vec<OsString> = args.collect();
        process = Some(Process(spawn_client(
            &program,
            &rest,
            &socket,
            None,
            ipc_path.as_deref(),
            backdrop_path.as_deref(),
        )?));
    } else if is_unity || is_test {
        process = Some(Process(preview::start(&socket, output.size())?));
    } else if is_session {
        if let Some(program) = args.next() {
            pending_session_cmd = Some((program, args.collect()));
        }
        // Start rootless XWayland managed by Smithay's X11Wm so X11 and native
        // Wayland applications run side-by-side seamlessly.
        let (xwayland, xw_client) = XWayland::spawn(
            &state.display_handle,
            None,
            std::iter::empty::<(String, String)>(),
            true,
            Stdio::null(),
            Stdio::inherit(),
            |_| {},
        )?;
        let loop_handle = event_loop.handle();
        event_loop.handle().insert_source(xwayland, move |event, _, state| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                match X11Wm::start_wm(loop_handle.clone(), x11_socket, xw_client.clone()) {
                    Ok(wm) => {
                        state.xwm = Some(wm);
                        state.xwayland_display = Some(display_number);
                        eprintln!("Unity rootless XWayland ready on :{display_number}");
                    }
                    Err(err) => {
                        eprintln!("Failed to start X11Wm: {err}");
                    }
                }
            }
            XWaylandEvent::Error => {
                eprintln!("Rootless XWayland exited unexpectedly");
            }
        })?;
    }

    eprintln!("Unity Wayland socket: {}", socket.to_string_lossy());
    if let Some(ref ipc) = ipc_path {
        eprintln!("Unity Wayland IPC: {}", ipc.display());
    }

    let mut session = None;
    let started = Instant::now();
    let mut rendered = false;
    let mut capture: Option<std::thread::JoinHandle<std::result::Result<(), String>>> = None;
    let mut next_draw = started;

    loop {
        let now = Instant::now();
        let timeout = if state.dirty {
            next_draw.saturating_duration_since(now)
        } else {
            Duration::from_millis(50)
        };
        event_loop.dispatch(timeout, &mut state)?;
        state.poll_ipc();

        if state.quit {
            if is_test {
                return Err("Closed during test".into());
            }
            return Ok(());
        }

        // Launch --session command once rootless XWayland is ready (or after short fallback).
        if is_session && process.is_none() {
            if let Some(display_num) = state.xwayland_display {
                if let Some((program, rest)) = pending_session_cmd.take() {
                    process = Some(Process(spawn_client(
                        &program,
                        &rest,
                        &socket,
                        Some(display_num),
                        ipc_path.as_deref(),
                        backdrop_path.as_deref(),
                    )?));
                }
            } else if pending_session_cmd.is_some() && started.elapsed() >= Duration::from_secs(5) {
                if let Some((program, rest)) = pending_session_cmd.take() {
                    process = Some(Process(spawn_client(
                        &program,
                        &rest,
                        &socket,
                        None,
                        ipc_path.as_deref(),
                        backdrop_path.as_deref(),
                    )?));
                }
            }
        }

        if let Some(ref mut proc_guard) = process {
            if let Some(status) = proc_guard.0.try_wait()? {
                if (is_exec || is_session) && status.success() {
                    if is_exec && !rendered {
                        return Err("Client exited without a visible Wayland surface".into());
                    }
                    eprintln!("Wayland client exited cleanly");
                    return Ok(());
                }
                return Err(format!("Child exited: {status}").into());
            }
        }

        if is_unity || is_test {
            preview::check_session(&mut session, started)?;
        }

        state.space.refresh();
        state.popups.cleanup();
        if state.backdrop_dirty && !state.session_locked && state.has_ipc_subscribers()
            && state.last_backdrop_export.is_none_or(|t| t.elapsed() >= Duration::from_millis(120))
        {
            state.dirty = true;
        }
        if state.dirty && Instant::now() >= next_draw {
            rendered |= output.draw(&mut state)?;
            state.dirty = false;
            next_draw = Instant::now() + Duration::from_micros(16_667);
        }
        state.display_handle.flush_clients()?;

        if capture.as_ref().is_some_and(|handle| handle.is_finished()) {
            return capture
                .take()
                .unwrap()
                .join()
                .map_err(|_| "Capture thread failed")?
                .map_err(Into::into);
        }
        if is_test && capture.is_none() && started.elapsed() >= Duration::from_secs(7) {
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
