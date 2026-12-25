<div align="center">

[![English](https://img.shields.io/badge/Language-English-E95420?style=for-the-badge)](README.md)
[![Esperanto](https://img.shields.io/badge/Lingvo-Esperanto-77216F?style=for-the-badge)](README.eo.md)

# Unity 7 · `unity-rs`

**Authentic Unity 7.7.1 desktop experience brought to modern Linux — powered by a pure-Rust Wayland compositor & shell.**

[![Rust](https://img.shields.io/badge/Rust-1.85%2B-orange?style=flat-square&logo=rust)](wayland/Cargo.toml)
[![Smithay](https://img.shields.io/badge/Smithay-0.7.1-77216F?style=flat-square)](wayland/Cargo.toml)
[![Wayland](https://img.shields.io/badge/Wayland-DRM%2FKMS%20%2B%20Winit-E95420?style=flat-square&logo=wayland)](wayland/README.md)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=flat-square)](COPYING)

</div>

---

## Overview

`unity-rs` preserves the exact look, geometry, shortcuts, and workflow of the classic **Unity 7.7.1** desktop (`unity7-original`) while rebuilding the Wayland compositor and shell directly in **Rust** with **Smithay**.

- **Pure-Rust Wayland Compositor & Shell (`unity-wayland`)**: Runs natively across modern Linux distributions (**Fedora 45**, Ubuntu, Debian, Arch, openSUSE) without Compiz or Nux. Works both **bare-metal** (DRM/KMS + GBM + udev + libinput + libseat) and **nested** inside an existing desktop window (Winit).
- **Ubuntu 26.04 X11/Compiz Reference Toolchain (`./unity-rs`)**: Reproducible Bubblewrap sandbox build, offline-capable `.tar` packaging, and pixel-exact visual parity testing against the original X11/Compiz Unity 7 session.

---

## Highlights

| Component | What You Get |
| :--- | :--- |
| **Pure-Rust Unity 7 Shell** | 30 px top Panel, Launcher with Chameleon wallpaper tint & running-window pips, Dash with fuzzy app search, HUD, Alt+Tab Switcher, Shortcuts overlay, and Session/Power Dialog |
| **Global Menu & App Integration** | Native D-Bus Global Menu (`com.canonical.dbusmenu` + GTK 3/4 `org.gtk.Menus`), Freedesktop `.desktop` + Flatpak catalog, and Unity 7 server-side window decorations (SSD) |
| **Overview Modes** | **Spread** (`Super+W`) and 2×2 **Expo** (`Super+S`) workspace switcher with keyboard & pointer navigation |
| **Zero-Copy GPU Blur** | Custom GLES 2.0 Dual-Kawase blur pipeline (works even on older Mesa-supported GPUs) |
| **Bare-Metal & Nested Backends** | Direct DRM/KMS scanout, multi-monitor hotplug, hardware cursors, `Ctrl+Alt+F1..F12` VT switching, `ext-session-lock-v1`, plus rootless **XWayland** (`X11Wm`) for legacy X11 apps |
| **Reproducible Offline Crates** | All Rust dependencies are SHA-256 verified and vendored in `vendor/wayland-crates.tar.xz` (`cargo --frozen`) |

---

## Quick Installation

Clone the repository and run the installer script:

```bash
git clone https://github.com/fMert/unity-rs.git
cd unity-rs
./install.sh
```

> **Strict Pre-Flight Dependency Check:**
> Before compiling or modifying your system, `./install.sh` checks every required dependency (Rust >= 1.85, Cargo, C compiler, `pkg-config`, native C development headers, `Xwayland`, `tar`, `xz`, `sha256sum`). If **anything** is missing or outdated, the script stops immediately, lists every missing item, and prints the exact install command for your Linux distribution so you can install them and re-run `./install.sh`.

You can verify whether your system is ready without building anything:

```bash
./install.sh --check
```

---

## Prerequisites

Install the build and runtime dependencies for your distribution before running `./install.sh`:

<details open>
<summary><b>Fedora (including Fedora 45)</b></summary>

```bash
sudo dnf install rust cargo gcc pkgconf-pkg-config \
    libxkbcommon-devel mesa-libgbm-devel systemd-devel \
    libinput-devel libseat-devel libdrm-devel \
    xorg-x11-server-Xwayland tar xz coreutils
```

> **Fedora Tips:**
> - `libseat` works automatically through Fedora's `systemd-logind` (no extra daemon needed).
> - `./install.sh` automatically installs the `Unity (Wayland)` session entry into `/usr/share/wayland-sessions/` and runs `restorecon` so SELinux Enforcing mode is happy.
> - Both system apps and Flatpak apps appear in Dash and the Launcher.

</details>

<details>
<summary><b>Ubuntu / Debian</b></summary>

```bash
sudo apt-get update && sudo apt-get install --no-install-recommends \
    rustc cargo build-essential pkg-config \
    libxkbcommon-dev libgbm-dev libudev-dev \
    libinput-dev libseat-dev libdrm-dev \
    xwayland tar xz-utils coreutils
```

</details>

<details>
<summary><b>Arch Linux</b></summary>

```bash
sudo pacman -S --needed rust gcc pkgconf \
    libxkbcommon mesa systemd-libs libinput seatd libdrm \
    xorg-xwayland tar xz coreutils
```

</details>

<details>
<summary><b>openSUSE</b></summary>

```bash
sudo zypper install rust cargo gcc pkg-config \
    libxkbcommon-devel Mesa-libgbm-devel systemd-devel \
    libinput-devel libseat-devel libdrm-devel \
    xwayland tar xz coreutils
```

</details>

<details>
<summary><b>If your distribution's Rust is older than 1.85</b></summary>

Install an up-to-date Rust toolchain via [rustup](https://rustup.rs/):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

</details>

---

## Installer Options

| Command | Description |
| :--- | :--- |
| `./install.sh` | Check dependencies, build release binary from verified vendored crates, install to `/usr/local`, and register `/usr/share/wayland-sessions/unity-wayland.desktop` |
| `./install.sh --check` | Run the strict dependency check only (no build, no system changes) |
| `./install.sh --user` | Install to `~/.local` without `sudo` (great for testing in a nested window) |
| `./install.sh --prefix /opt/unity` | Install to a custom prefix |
| `./install.sh --online` | Let Cargo fetch crates online instead of using `vendor/wayland-crates.tar.xz` |
| `./install.sh --uninstall` | Cleanly remove installed binaries, assets, GTK settings, and session entry |

---

## Running Unity (Wayland)

- **From your Login Screen (GDM / SDDM / LightDM):**
  Log out and select **Unity (Wayland)** from the session selector.
- **Nested Preview (inside your current desktop):**
  ```bash
  unity-wayland-session
  ```
- **Bare-Metal from a TTY (`Ctrl+Alt+F3`):**
  ```bash
  unity-wayland-session
  ```
- **Older GPU / Software Rendering Fallback (nested preview):**
  ```bash
  LIBGL_ALWAYS_SOFTWARE=1 unity-wayland-session
  ```

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Super` (tap) | Toggle **Dash** (fuzzy app search) |
| `Super` (hold) | Show **Keyboard Shortcuts** overlay & Launcher slot numbers |
| `Super` + `1`–`9` | Launch or focus Launcher slot 1–9 |
| `Alt` (tap) | Toggle **HUD** (search window menus & applications) |
| `Alt` + `Tab` / `Alt` + `Shift` + `Tab` | Application **Switcher** |
| `Alt` + `F4` | Close focused window |
| `Super` + `W` / `Super` + `Shift` + `W` | **Spread** windows (current / all workspaces) |
| `Super` + `S` | **Expo** 2×2 workspace overview |
| `Super` + `D` | Toggle Show Desktop |
| `Super` + `↑` / `↓` / `←` / `→` | Maximize, Restore/Minimize, Tile Left / Right |
| `Ctrl` + `Alt` + `Arrows` | Switch workspace (`+ Shift` moves focused window) |
| `Ctrl` + `Alt` + `Numpad 1–9` | Grid tiling & maximize |
| `Ctrl` + `Alt` + `Delete` | Open **Session / Power Dialog** |
| `Ctrl` + `Alt` + `F1`–`F12` | Switch virtual terminal (bare-metal DRM mode) |

---

## Ubuntu 26.04 Reference Build & Parity Testing (`./unity-rs`)

For developers working on the full X11/Compiz Unity 7.7.1 Ubuntu 26.04 package set and pixel-parity test suite (tested on Debian 13 / Ubuntu 26.04 `amd64` with Bubblewrap):

```bash
./unity-rs verify           # Verify SHA-256 checksums of all source & crate archives
./unity-rs sources          # Extract verified sources into .unity/src/
./unity-rs build            # Build Nux, Compiz, unity-session, Unity & test offline APT plan
./unity-rs bundle           # Re-archive the latest build into .unity/Unity-7.7.1-ubuntu-26.04-amd64.tar
./unity-rs install          # Native install (Ubuntu 26.04 amd64 only)
./unity-rs wayland          # Isolated XWayland + Compiz Unity preview window
./unity-rs wayland-session  # Isolated pure-Rust Wayland + rootless XWayland preview
./unity-rs wayland-test     # Run automated Wayland & 1280x800 zero-pixel-diff verification
```

Further documentation:
- [Wayland Architecture & Tests](wayland/README.md)
- [Vendored Sources & Checksums](vendor/README.md)
- [Visual Parity Checklist](docs/visual-parity.md)

---

## License & Credits

- Licensed under the **GNU General Public License v3.0 or later** ([COPYING](COPYING)) and **LGPL** where applicable ([COPYING.LGPL](COPYING.LGPL)).
- Wayland compositor window management, input, and protocol scaffolding adapted from **Smithay Smallvil** ([MIT License](wayland/LICENSE.smithay)).
- Upstream Unity 7 desktop shell heritage and `UWidgets` (based on Blighty) — see [AUTHORS](AUTHORS) and [HACKING](HACKING).
