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

pub fn preview(test: bool) -> Result {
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
        "LIBGL_ALWAYS_SOFTWARE",
        "1",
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
    if let Some(socket) = parent {
        cmd.arg("--ro-bind").arg(socket).args([
            "/run/parent",
            "--setenv",
            "WAYLAND_DISPLAY",
            "/run/parent",
            "dbus-run-session",
            "--",
            "unity-wayland",
            "--unity",
        ]);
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
            "45",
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
                export TEST_X_DISPLAY="$DISPLAY"
                exec unity-wayland -- unity-wayland --test
            "#,
        ]);
    }
    let log_path = ".unity/wayland-session.log";
    let log = fs::File::create(log_path)?;
    cmd.stdout(log.try_clone()?).stderr(log);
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
