// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone bundle installer. APT resolves the set against the target system.
//! Keep the operating system's newer providers when they satisfy dependencies.
use std::{env, fs, path::Path, process::Command};

const TARGETS: &str = "
unity unity-uwidgets unity-session unity-settings-daemon unity-control-center
unity-gtk3-module unity-gtk2-module unity-lens-applications unity-lens-files
unity-lens-photos unity-lens-video unity-lens-music unity-scope-home unity-scopes-runner
hud session-shortcuts indicator-appmenu indicator-application indicator-bluetooth
indicator-datetime indicator-keyboard indicator-power indicator-printers indicator-session
indicator-sound indicator-notifications ubuntu-unity-settings yaru-theme-unity yaru-theme-icon
fonts-ubuntu nemo xorg lightdm notify-osd dbus-x11 libgtk-nocsd0 policykit-1-gnome
libgl1-mesa-dri xserver-xorg-input-libinput unity-indicator-appearance vala-panel-appmenu
overlay-scrollbar-gtk2 notify-osd-icons";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut simulate = false;
    let mut offline = false;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--simulate" => simulate = true,
            "--offline" => offline = true,
            _ => return Err("Usage: ./install [--simulate] [--offline]".into()),
        }
    }
    let os = fs::read_to_string("/etc/os-release")?;
    if !os.lines().any(|l| l == "ID=ubuntu") || !os.lines().any(|l| l == "VERSION_ID=\"26.04\"") {
        return Err("Install on Ubuntu 26.04 amd64 only".into());
    }
    env::set_current_dir(env::current_exe()?.parent().unwrap())?;
    let index = include_str!(env!("UNITY_SUMS"));
    let mut apt = if simulate {
        let mut cmd = Command::new("/usr/bin/apt-get");
        cmd.arg("--simulate");
        cmd
    } else {
        let mut cmd = Command::new("/usr/bin/sudo");
        cmd.arg("/usr/bin/apt-get");
        cmd
    };
    if offline {
        apt.args([
            "-o",
            "Dir::Etc::sourcelist=/dev/null",
            "-o",
            "Dir::Etc::sourceparts=/dev/null",
        ]);
    }
    // --with-source exposes local files to the resolver without requesting
    // installation of every cached library or changing /etc/apt/sources.list.
    for entry in index.lines() {
        let (_, file) = entry.split_once("  ").ok_or("Invalid package manifest")?;
        apt.arg("--with-source")
            .arg(Path::new(file).canonicalize()?);
    }
    let mut check = Command::new("/usr/bin/sha256sum")
        .args(["--check", "--quiet", "-"])
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    std::io::Write::write_all(&mut check.stdin.take().unwrap(), index.as_bytes())?;
    if !check.wait()?.success() {
        return Err("Bundle verification failed".into());
    }
    if !apt
        .args(["--no-install-recommends", "--no-remove", "install"])
        .args(TARGETS.split_whitespace())
        .status()?
        .success()
    {
        return Err("APT could not install the Unity session".into());
    }
    let wayland_sum = include_str!(env!("UNITY_WAYLAND_SUM")).trim();
    if !wayland_sum.is_empty() && Path::new("unity-wayland").is_file() {
        let mut wcheck = Command::new("/usr/bin/sha256sum")
            .args(["--check", "--quiet", "-"])
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        std::io::Write::write_all(
            &mut wcheck.stdin.take().unwrap(),
            format!("{wayland_sum}\n").as_bytes(),
        )?;
        if !wcheck.wait()?.success() {
            return Err("Wayland compositor binary verification failed".into());
        }
        if !simulate {
            if !Command::new("/usr/bin/sudo")
                .args([
                    "/usr/bin/install",
                    "-m",
                    "0755",
                    "unity-wayland",
                    "/usr/bin/unity-wayland",
                ])
                .status()?
                .success()
            {
                return Err("Could not install /usr/bin/unity-wayland".into());
            }
        }
    }
    Ok(())
}
