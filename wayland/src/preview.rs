// SPDX-License-Identifier: GPL-3.0-or-later
//! Rootful Xwayland is a temporary client. Compiz only sees its isolated display.
use crate::{Process, Result};
use smithay::utils::{Physical, Size};
use std::{
    ffi::OsStr,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub fn start(socket: &OsStr, size: Size<i32, Physical>) -> Result<Child> {
    if !Path::new("/.preview-packages").exists() {
        return Err("Use ./unity-rs wayland to start the isolated preview".into());
    }
    let _ = std::fs::remove_file("/tmp/.X11-unix/X0");
    let _ = std::fs::remove_file("/tmp/.X0-lock");
    Ok(Command::new("Xwayland")
        .env("WAYLAND_DISPLAY", socket)
        .env_remove("DISPLAY")
        .args([
            ":0",
            "-noreset",
            // Unity uses physical key positions. Preserve the XKB geometry supplied by Xwayland.
            "-nokeymap",
            "-nolisten",
            "tcp",
            "-shm",
            "-geometry",
            &format!("{}x{}", size.w, size.h),
        ])
        .spawn()?)
}

fn x11(name: &str) -> Command {
    let mut cmd = Command::new(name);
    cmd.env_remove("WAYLAND_DISPLAY")
        .env("DISPLAY", ":0")
        .env("GDK_BACKEND", "x11")
        .env("XDG_SESSION_TYPE", "x11")
        .env("QT_QPA_PLATFORM", "xcb");
    cmd
}

pub fn check_session(session: &mut Option<Process>, started: Instant) -> Result {
    if let Some(child) = session {
        if let Some(status) = child.0.try_wait()? {
            return Err(format!("Compiz exited: {status}").into());
        }
    } else if Path::new("/tmp/.X11-unix/X0").exists() {
        // Compiz can wait for the X server in its own process while we service Wayland.
        *session = Some(Process(
            x11("compiz")
                .args([
                    "composite",
                    "opengl",
                    "compiztoolbox",
                    "scale",
                    "unityshell",
                ])
                .spawn()?,
        ));
    } else if started.elapsed() > Duration::from_secs(10) {
        return Err("Xwayland did not start".into());
    }
    Ok(())
}

pub fn capture() -> Result {
    let props = x11("xprop").args(["-root", "_NET_SUPPORTED"]).output()?;
    if !String::from_utf8_lossy(&props.stdout).contains("_UNITY_SHELL") {
        return Err("Unity shell not registered".into());
    }
    for (mut cmd, name) in [(x11("xwd"), "inner"), (Command::new("xwd"), "outer")] {
        if name == "outer" {
            cmd.env("DISPLAY", std::env::var("TEST_X_DISPLAY")?);
        }
        if !cmd
            .args([
                "-root",
                "-silent",
                "-out",
                &format!("/run/captures/{name}.xwd"),
            ])
            .stdout(Stdio::null())
            .status()?
            .success()
        {
            return Err("Screen capture failed".into());
        }
    }
    Ok(())
}
