// SPDX-License-Identifier: GPL-3.0-or-later
//! Build a separate preview image; never run Compiz against the user's X server.
use super::*;
use std::os::unix::fs::FileTypeExt;

const EXTRA: &str = include_str!("../vendor/wayland-amd64.lock");
const IMAGE: &str = ".unity/wayland-root";
const BIN: &str = ".unity/wayland-target/debug/unity-wayland";

const CRATES: &str = include_str!("../vendor/wayland-crates.sha256");

pub fn verify() -> Result {
    let (hash, path) = CRATES
        .trim()
        .split_once("  ")
        .ok_or("Invalid Wayland archive checksum")?;
    if !valid(Path::new(path), hash)? {
        return Err(format!("Missing or changed: {path}").into());
    }
    Ok(())
}

fn compositor() -> Result {
    verify()?;
    let cache = Path::new(".unity/wayland-vendor");
    let stamp = cache.join(".archive");
    if fs::read_to_string(&stamp).as_deref().ok() != Some(CRATES) {
        if cache.exists() {
            fs::remove_dir_all(cache)?;
        }
        run(Command::new("tar").args(["-xJf", "vendor/wayland-crates.tar.xz", "-C", ".unity"]))?;
        fs::write(stamp, CRATES)?;
    }
    run(Command::new("cargo").args([
        "--config",
        "wayland/vendor.toml",
        "build",
        "--frozen",
        "--manifest-path",
        "wayland/Cargo.toml",
        "--target-dir",
        ".unity/wayland-target",
    ]))
}

pub fn compositor_release() -> Result<PathBuf> {
    verify()?;
    let cache = Path::new(".unity/wayland-vendor");
    let stamp = cache.join(".archive");
    if fs::read_to_string(&stamp).as_deref().ok() != Some(CRATES) {
        if cache.exists() {
            fs::remove_dir_all(cache)?;
        }
        run(Command::new("tar").args(["-xJf", "vendor/wayland-crates.tar.xz", "-C", ".unity"]))?;
        fs::write(stamp, CRATES)?;
    }
    run(Command::new("cargo").args([
        "--config",
        "wayland/vendor.toml",
        "build",
        "--release",
        "--frozen",
        "--manifest-path",
        "wayland/Cargo.toml",
        "--target-dir",
        ".unity/wayland-target",
    ]))?;
    Ok(PathBuf::from(".unity/wayland-target/release/unity-wayland"))
}

fn image() -> Result {
    let dist = Path::new(DIST);
    if !dist.join("SHA256SUMS").is_file() {
        build()?;
        bundle()?;
    }
    run(Command::new("sha256sum")
        .args(["--check", "--quiet", "SHA256SUMS"])
        .current_dir(dist))?;
    fetch(EXTRA)?;
    let root = Path::new(IMAGE);
    let index = fs::read_to_string(dist.join("SHA256SUMS"))? + EXTRA;
    let stamp = root.join(".preview-packages");
    if fs::read_to_string(&stamp).ok().as_ref() == Some(&index) {
        return Ok(());
    }
    if root.exists() {
        fs::remove_dir_all(root)?;
    }
    fs::create_dir(root)?;
    for dir in ["bin", "sbin", "lib", "lib64"] {
        symlink(format!("usr/{dir}"), root.join(dir))?;
    }
    eprintln!("Extracting the isolated Unity preview…");
    for (_, path) in entries(&index) {
        let path = path.trim();
        let deb = if path.starts_with("pool/") && !path[5..].contains('/') {
            dist.join(path)
        } else {
            Path::new(CACHE).join(leaf(path))
        };
        run(Command::new("dpkg-deb").arg("-x").arg(deb).arg(root))?;
    }
    symlink("mawk", root.join("usr/bin/awk"))?;
    fs::write(
        root.join("etc/passwd"),
        "root:x:0:0:root:/root:/bin/bash\ndemo:x:1000:1000:Demo:/home/demo:/bin/bash\n",
    )?;
    fs::write(root.join("etc/group"), "root:x:0:\ndemo:x:1000:\n")?;
    // The archive is extracted without executing package install hooks.
    run(isolate().args(["--bind",IMAGE,"/","--dev","/dev","--proc","/proc","bash","-ec",r#"
        ldconfig
        dbus-uuidgen --ensure=/etc/machine-id
        glib-compile-schemas /usr/share/glib-2.0/schemas
        gio-querymodules /usr/lib/x86_64-linux-gnu/gio/modules
        /usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders --update-cache
        update-mime-database /usr/share/mime
        fc-cache -f
        for theme in Yaru Adwaita hicolor; do gtk-update-icon-cache -f "/usr/share/icons/$theme"; done
    "#]))?;
    fs::write(stamp, index)?;
    Ok(())
}

fn isolate() -> Command {
    let mut cmd = Command::new("bwrap");
    cmd.args([
        "--unshare-all",
        "--die-with-parent",
        "--uid",
        "1000",
        "--gid",
        "1000",
        "--clearenv",
        "--setenv",
        "PATH",
        "/run:/usr/sbin:/usr/bin:/sbin:/bin",
        "--setenv",
        "LC_ALL",
        "C.UTF-8",
        "--setenv",
        "HOME",
        "/home/demo",
        "--setenv",
        "USER",
        "demo",
    ]);
    cmd
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Unity,
    Session,
    Test,
}

pub fn preview(mode: Mode) -> Result {
    let test = mode == Mode::Test;
    let parent = if test {
        None
    } else {
        let socket = PathBuf::from(
            env::var_os("WAYLAND_DISPLAY").ok_or("Run in a Wayland session or use wayland-test")?,
        );
        let path = if socket.is_absolute() {
            socket
        } else {
            PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?)
                .join(socket)
        };
        if !path.metadata()?.file_type().is_socket() {
            return Err("Invalid parent Wayland socket".into());
        }
        Some(path)
    };
    compositor()?;
    image()?;
    let mut cmd = isolate();
    cmd.args([
        "--ro-bind",
        IMAGE,
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--ro-bind",
        "/sys",
        "/sys",
        "--tmpfs",
        "/home",
        "--dir",
        "/home/demo",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/tmp/.X11-unix",
        "--tmpfs",
        "/run",
        "--perms",
        "0700",
        "--dir",
        "/run/demo",
        "--setenv",
        "XDG_RUNTIME_DIR",
        "/run/demo",
        "--setenv",
        "XDG_CURRENT_DESKTOP",
        "Unity",
        "--setenv",
        "COMPIZ_CONFIG_PROFILE",
        "unity",
        "--ro-bind",
        BIN,
        "/run/unity-wayland",
        "--chdir",
        "/home/demo",
    ]);
    let use_software = test
        || env::var_os("UNITY_WAYLAND_SOFTWARE").is_some_and(|v| v != "0" && !v.is_empty())
        || !Path::new("/dev/dri/renderD128").exists();
    if use_software {
        cmd.args(["--setenv", "LIBGL_ALWAYS_SOFTWARE", "1"]);
    } else {
        cmd.args(["--dev-bind-try", "/dev/dri", "/dev/dri"]);
    }
    if let Some(socket) = parent {
        for var in [
            "XKB_DEFAULT_RULES",
            "XKB_DEFAULT_MODEL",
            "XKB_DEFAULT_LAYOUT",
            "XKB_DEFAULT_VARIANT",
            "XKB_DEFAULT_OPTIONS",
        ] {
            if let Ok(val) = env::var(var) {
                if !val.is_empty() {
                    cmd.args(["--setenv", var, &val]);
                }
            }
        }
        let shell_bin = Path::new(".unity/packages/unity/obj-x86_64-linux-gnu/unity-standalone/unity-wayland-shell");
        if mode == Mode::Session && shell_bin.is_file() {
            cmd.arg("--ro-bind")
                .arg(shell_bin)
                .arg("/run/unity-wayland-shell");
        }
        cmd.arg("--ro-bind").arg(socket).args([
            "/run/parent",
            "--setenv",
            "WAYLAND_DISPLAY",
            "/run/parent",
            "dbus-run-session",
            "--",
            "unity-wayland",
        ]);
        if mode == Mode::Session {
            if shell_bin.is_file() {
                cmd.args([
                    "--session",
                    "sh",
                    "-ec",
                    r#"
                        for svc in \
                            /usr/lib/x86_64-linux-gnu/unity/unity-panel-service \
                            /usr/lib/x86_64-linux-gnu/indicator-datetime/indicator-datetime-service \
                            /usr/lib/x86_64-linux-gnu/indicator-sound/indicator-sound-service \
                            /usr/lib/x86_64-linux-gnu/indicator-power/indicator-power-service \
                            /usr/lib/x86_64-linux-gnu/indicator-session/indicator-session-service \
                            /usr/lib/x86_64-linux-gnu/unity-scope-home/unity-scope-home \
                            /usr/libexec/notify-osd; do
                            [ -x "$svc" ] && GDK_BACKEND=x11 "$svc" >/dev/null 2>&1 &
                        done
                        [ -x /usr/bin/unity-scope-loader ] && /usr/bin/unity-scope-loader applications/applications.scope applications/scopes.scope commands.scope >/dev/null 2>&1 &
                        exec /run/unity-wayland-shell --no-window-decorations
                    "#,
                ]);
            } else {
                cmd.arg("--session");
            }
        } else {
            cmd.arg("--unity");
        }
    } else {
        fs::create_dir_all(".unity/captures")?;
        for name in ["inner.xwd", "outer.xwd", "outer.png"] {
            let file = Path::new(".unity/captures").join(name);
            if file.exists() {
                fs::remove_file(file)?;
            }
        }
        // Use Xvfb for the outer display only. A second instance connects via
        // Wayland with DISPLAY unset, just as it does on the user's desktop.
        cmd.args([
            "--bind",
            ".unity/captures",
            "/run/captures",
            "timeout",
            "--kill-after=5",
            "60",
            "xvfb-run",
            "-a",
            "-s",
            "-screen 0 1280x800x24 +extension GLX",
            "dbus-run-session",
            "--",
            "sh",
            "-ec",
            r#"
                GDK_BACKEND=wayland unity-wayland -- gtk3-demo --autoquit
                unity-wayland --session sh -ec '
                    test -n "$WAYLAND_DISPLAY"
                    test -n "$DISPLAY"
                    test -S "$UNITY_WAYLAND_IPC"
                    python3 -c "
import os, socket
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(os.environ[\"UNITY_WAYLAND_IPC\"])
s.sendall(b\"{\\\"op\\\":\\\"ping\\\"}\\n{\\\"op\\\":\\\"get_workarea\\\"}\\n{\\\"op\\\":\\\"get_workspace\\\"}\\n{\\\"op\\\":\\\"set_workspace\\\",\\\"col\\\":1,\\\"row\\\":0}\\n{\\\"op\\\":\\\"set_workspace\\\",\\\"col\\\":0,\\\"row\\\":0}\\n{\\\"op\\\":\\\"list_windows\\\"}\\n\")
data = s.recv(4096).decode()
assert \"\\\"pong\\\":true\" in data, data
assert \"\\\"workarea\\\"\" in data, data
assert \"\\\"cols\\\":2\" in data, data
assert \"\\\"col\\\":1,\\\"row\\\":0\" in data, data
assert \"\\\"windows\\\"\" in data, data
s.close()
"
                    GDK_BACKEND=x11 gtk3-demo --autoquit
                '
                export TEST_X_DISPLAY="$DISPLAY"
                exec unity-wayland -- unity-wayland --test
            "#,
        ]);
    }
    let log_path = ".unity/wayland-session.log";
    let log = fs::File::create(log_path)?;
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    eprintln!("Unity Wayland session log: {log_path}");
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("Wayland session failed ({status}). See {log_path}").into());
    }
    if test {
        compare_frames()?;
    }
    Ok(())
}

fn compare_frames() -> Result {
    let outer = ".unity/captures/outer.xwd";
    run(Command::new("convert").args([outer, ".unity/captures/outer.png"]))?;
    // A fixed reference also catches regressions inside Xwayland that would
    // be invisible when comparing only the input and output of the renderer.
    for baseline in [
        ".unity/captures/inner.xwd",
        "wayland/tests/unity-x11-1280x800.png",
    ] {
        let result = Command::new("compare")
            .args(["-metric", "AE", "-fuzz", "0", baseline, outer, "null:"])
            .output()?;
        if !result.status.success() {
            return Err(format!(
                "Pixel comparison against {baseline} failed (AE): {}",
                String::from_utf8_lossy(&result.stderr)
            )
            .into());
        }
    }
    eprintln!("Unity Wayland: 1280×800, zero differing pixels against X11 and Xwayland. See .unity/captures/outer.png");
    Ok(())
}
