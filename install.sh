#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Installer for Unity 7 Wayland (unity-wayland) on Linux (Fedora, Ubuntu, Debian, Arch, openSUSE, ...).
# Strictly verifies all required build and runtime dependencies before building or modifying the system.

set -euo pipefail

MIN_RUST_MAJOR=1
MIN_RUST_MINOR=85

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

# Include rustup's default bin directory if present.
if [ -d "${HOME:-}/.cargo/bin" ]; then
    case ":$PATH:" in
        *":$HOME/.cargo/bin:"*) ;;
        *) PATH="$HOME/.cargo/bin:$PATH" ;;
    esac
fi

PREFIX="/usr/local"
USER_INSTALL=0
CHECK_ONLY=0
ONLINE_BUILD=0
UNINSTALL=0
SESSION_DIR="/usr/share/wayland-sessions"

usage() {
    cat <<'EOF'
Usage: ./install.sh [OPTIONS]

Build and install the pure-Rust Unity 7 Wayland compositor and shell (unity-wayland).
All required dependencies are checked before any build or installation begins.

Options:
  --check           Only check dependencies and exit without building or installing
  --user            Install to ~/.local without sudo (skips /usr/share/wayland-sessions)
  --prefix DIR      Install under DIR (default: /usr/local)
  --online          Allow Cargo to fetch crates online instead of using vendored crates
  --uninstall       Remove previously installed files for the selected prefix/--user
  -h, --help        Show this help message

Examples:
  ./install.sh                  # Check deps, build, and install system-wide to /usr/local
  ./install.sh --check          # Verify whether your system has all required dependencies
  ./install.sh --user           # Install for the current user in ~/.local (no sudo)
  ./install.sh --uninstall      # Uninstall from /usr/local
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --check)
            CHECK_ONLY=1
            shift
            ;;
        --user)
            USER_INSTALL=1
            PREFIX="${HOME:?HOME is not set}/.local"
            shift
            ;;
        --prefix)
            if [ "$#" -lt 2 ] || [ -z "$2" ]; then
                echo "Error: --prefix requires a directory argument." >&2
                exit 2
            fi
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#*=}"
            if [ -z "$PREFIX" ]; then
                echo "Error: --prefix requires a directory argument." >&2
                exit 2
            fi
            shift
            ;;
        --online)
            ONLINE_BUILD=1
            shift
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Error: Unknown option '$1'. Run './install.sh --help' for usage." >&2
            exit 2
            ;;
    esac
done

BINDIR="${PREFIX%/}/bin"
DATADIR="${PREFIX%/}/share"

# Color output when attached to a terminal.
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
    C_BOLD=$'\033[1m'
    C_RED=$'\033[1;31m'
    C_GREEN=$'\033[1;32m'
    C_YELLOW=$'\033[1;33m'
    C_CYAN=$'\033[1;36m'
    C_RESET=$'\033[0m'
else
    C_BOLD=""
    C_RED=""
    C_GREEN=""
    C_YELLOW=""
    C_CYAN=""
    C_RESET=""
fi

info() { printf '%s==>%s %s\n' "$C_CYAN" "$C_RESET" "$*"; }
ok()   { printf '%s[OK]%s %s\n' "$C_GREEN" "$C_RESET" "$*"; }
warn() { printf '%s[WARN]%s %s\n' "$C_YELLOW" "$C_RESET" "$*" >&2; }
err()  { printf '%s[ERROR]%s %s\n' "$C_RED" "$C_RESET" "$*" >&2; }

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    else
        err "Root privileges are required to write to '$PREFIX' or '$SESSION_DIR', but 'sudo' was not found."
        err "Re-run as root or use './install.sh --user' to install into ~/.local."
        exit 1
    fi
}

needs_sudo_for() {
    local target="$1"
    if [ "$(id -u)" -eq 0 ]; then
        return 1
    fi
    while [ ! -e "$target" ] && [ "$target" != "/" ]; do
        target="$(dirname "$target")"
    done
    [ ! -w "$target" ]
}

run_install_cmd() {
    local dest="$1"
    shift
    if needs_sudo_for "$dest"; then
        as_root "$@"
    else
        "$@"
    fi
}

do_uninstall() {
    info "Uninstalling Unity 7 Wayland from ${PREFIX}..."
    local removed=0
    for f in \
        "$BINDIR/unity-wayland" \
        "$BINDIR/unity-wayland-session" \
        "$DATADIR/unity-wayland/xdg-config/gtk-3.0/settings.ini" \
        "$DATADIR/unity-wayland/xdg-config/gtk-4.0/settings.ini"
    do
        if [ -e "$f" ] || [ -L "$f" ]; then
            run_install_cmd "$f" rm -f "$f"
            removed=1
        fi
    done

    if [ -d "$DATADIR/unity/icons" ]; then
        run_install_cmd "$DATADIR/unity/icons" rm -rf "$DATADIR/unity/icons"
        removed=1
    fi
    if [ -d "$DATADIR/unity-wayland" ]; then
        run_install_cmd "$DATADIR/unity-wayland" rm -rf "$DATADIR/unity-wayland"
    fi

    if [ "$USER_INSTALL" -eq 0 ] && [ -e "$SESSION_DIR/unity-wayland.desktop" ]; then
        run_install_cmd "$SESSION_DIR/unity-wayland.desktop" rm -f "$SESSION_DIR/unity-wayland.desktop"
        removed=1
    fi

    if [ "$removed" -eq 1 ]; then
        ok "Unity 7 Wayland has been removed."
    else
        warn "Nothing to remove under ${PREFIX}."
    fi
    exit 0
}

if [ "$UNINSTALL" -eq 1 ]; then
    do_uninstall
fi

detect_distro() {
    DISTRO_ID="unknown"
    DISTRO_LIKE=""
    DISTRO_NAME="Linux"
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        . /etc/os-release
        DISTRO_ID="${ID:-unknown}"
        DISTRO_LIKE="${ID_LIKE:-}"
        DISTRO_NAME="${PRETTY_NAME:-${NAME:-Linux}}"
    fi
}

rust_version_ok() {
    local ver="$1"
    local major minor
    major="${ver%%.*}"
    minor="${ver#*.}"
    minor="${minor%%.*}"
    minor="${minor%%-*}"
    case "$major" in ''|*[!0-9]*) return 1 ;; esac
    case "$minor" in ''|*[!0-9]*) return 1 ;; esac
    if [ "$major" -gt "$MIN_RUST_MAJOR" ]; then
        return 0
    fi
    if [ "$major" -eq "$MIN_RUST_MAJOR" ] && [ "$minor" -ge "$MIN_RUST_MINOR" ]; then
        return 0
    fi
    return 1
}

check_dependencies() {
    detect_distro
    info "Checking build and runtime dependencies on ${DISTRO_NAME}..."

    local missing=()
    local missing_rust=0
    local rust_too_old=0
    local pkg_config_bin=""

    # 1. Rust compiler (>= 1.85) & Cargo
    if command -v rustc >/dev/null 2>&1; then
        local _r rustc_ver=""
        read -r _ rustc_ver _ < <(rustc --version 2>/dev/null || true)
        if [ -n "$rustc_ver" ] && rust_version_ok "$rustc_ver"; then
            ok "rustc ${rustc_ver} (>= ${MIN_RUST_MAJOR}.${MIN_RUST_MINOR})"
        else
            missing+=("rustc >= ${MIN_RUST_MAJOR}.${MIN_RUST_MINOR} (found: ${rustc_ver:-unknown})")
            rust_too_old=1
        fi
    else
        missing+=("rustc >= ${MIN_RUST_MAJOR}.${MIN_RUST_MINOR} (not installed)")
        missing_rust=1
    fi

    if command -v cargo >/dev/null 2>&1; then
        local _c cargo_ver=""
        read -r _ cargo_ver _ < <(cargo --version 2>/dev/null || true)
        ok "cargo (${cargo_ver:-found})"
    else
        missing+=("cargo (not installed)")
        missing_rust=1
    fi

    # 2. C compiler / linker
    local cc_bin=""
    for candidate in cc gcc clang; do
        if command -v "$candidate" >/dev/null 2>&1; then
            cc_bin="$candidate"
            break
        fi
    done
    if [ -n "$cc_bin" ]; then
        ok "C compiler ($cc_bin)"
    else
        missing+=("C compiler / linker (gcc or clang not installed)")
    fi

    # 3. pkg-config
    if command -v pkg-config >/dev/null 2>&1; then
        pkg_config_bin="pkg-config"
        ok "pkg-config"
    elif command -v pkgconf >/dev/null 2>&1; then
        pkg_config_bin="pkgconf"
        ok "pkgconf"
    else
        missing+=("pkg-config (not installed — required to locate native C libraries)")
    fi

    # 4. Native C development libraries (headers + .pc files)
    local pc_libs=(
        "xkbcommon:libxkbcommon development files"
        "gbm:Mesa GBM development files"
        "libudev:udev / systemd development files"
        "libinput:libinput development files"
        "libseat:libseat development files"
    )
    if [ -n "$pkg_config_bin" ]; then
        local entry pc_name pc_desc
        for entry in "${pc_libs[@]}"; do
            pc_name="${entry%%:*}"
            pc_desc="${entry#*:}"
            if "$pkg_config_bin" --exists "$pc_name" 2>/dev/null; then
                ok "$pc_name ($("$pkg_config_bin" --modversion "$pc_name" 2>/dev/null || echo found))"
            else
                missing+=("${pc_name} — ${pc_desc} (pkg-config '${pc_name}' not found)")
            fi
        done
    else
        missing+=("Native C dev libraries (xkbcommon, gbm, libudev, libinput, libseat — could not verify without pkg-config)")
    fi

    # 5. Archive verification/extraction tools for offline vendored crates
    if [ "$ONLINE_BUILD" -eq 0 ]; then
        for tool in tar xz sha256sum; do
            if command -v "$tool" >/dev/null 2>&1; then
                ok "$tool"
            else
                missing+=("${tool} (required to verify/extract vendor/wayland-crates.tar.xz)")
            fi
        done
    fi

    # 6. Required runtime dependency: Xwayland (spawned by unity-wayland --session)
    if command -v Xwayland >/dev/null 2>&1; then
        ok "Xwayland ($(command -v Xwayland))"
    elif [ -x /usr/bin/Xwayland ]; then
        ok "Xwayland (/usr/bin/Xwayland)"
    else
        missing+=("Xwayland (required at runtime by unity-wayland --session for X11 apps)")
    fi

    # 7. Helpful optional runtime checks (warnings only)
    if ! command -v fc-match >/dev/null 2>&1; then
        warn "Optional: 'fc-match' (fontconfig) not found. Font fallback works best with fontconfig installed."
    fi
    if ! command -v wpctl >/dev/null 2>&1 && ! command -v pactl >/dev/null 2>&1; then
        warn "Optional: Neither 'wpctl' (WirePlumber) nor 'pactl' (PulseAudio/PipeWire) found. Panel volume indicator will be inactive."
    fi
    if ! command -v dbus-run-session >/dev/null 2>&1; then
        warn "Optional: 'dbus-run-session' not found. Needed if launching from a bare TTY without an existing D-Bus session."
    fi

    # Abort cleanly if any required dependency is missing.
    if [ "${#missing[@]}" -gt 0 ]; then
        echo "" >&2
        err "Cannot build/install Unity 7 Wayland because the following required dependencies are missing:"
        echo "" >&2
        local item
        for item in "${missing[@]}"; do
            printf '  %s✗%s %s\n' "$C_RED" "$C_RESET" "$item" >&2
        done
        echo "" >&2
        printf '%sInstall the missing dependencies and re-run ./install.sh:%s\n\n' "$C_BOLD" "$C_RESET" >&2

        case "$DISTRO_ID" in
            fedora|rhel|centos|rocky|almalinux)
                cat >&2 <<'EOF'
  # Fedora / RHEL-family:
  sudo dnf install rust cargo gcc pkgconf-pkg-config \
      libxkbcommon-devel mesa-libgbm-devel systemd-devel \
      libinput-devel libseat-devel libdrm-devel \
      xorg-x11-server-Xwayland tar xz coreutils
EOF
                ;;
            ubuntu|debian|pop|linuxmint|elementary|zorin)
                cat >&2 <<'EOF'
  # Ubuntu / Debian:
  sudo apt-get update && sudo apt-get install --no-install-recommends \
      rustc cargo build-essential pkg-config \
      libxkbcommon-dev libgbm-dev libudev-dev \
      libinput-dev libseat-dev libdrm-dev \
      xwayland tar xz-utils coreutils
EOF
                ;;
            arch|cachyos|endeavouros|manjaro|garuda)
                cat >&2 <<'EOF'
  # Arch Linux:
  sudo pacman -S --needed rust gcc pkgconf \
      libxkbcommon mesa systemd-libs libinput seatd libdrm \
      xorg-xwayland tar xz coreutils
EOF
                ;;
            opensuse*|sles)
                cat >&2 <<'EOF'
  # openSUSE:
  sudo zypper install rust cargo gcc pkg-config \
      libxkbcommon-devel Mesa-libgbm-devel systemd-devel \
      libinput-devel libseat-devel libdrm-devel \
      xwayland tar xz coreutils
EOF
                ;;
            *)
                case "$DISTRO_LIKE" in
                    *fedora*|*rhel*)
                        cat >&2 <<'EOF'
  # Fedora / RHEL-family:
  sudo dnf install rust cargo gcc pkgconf-pkg-config \
      libxkbcommon-devel mesa-libgbm-devel systemd-devel \
      libinput-devel libseat-devel libdrm-devel \
      xorg-x11-server-Xwayland tar xz coreutils
EOF
                        ;;
                    *debian*|*ubuntu*)
                        cat >&2 <<'EOF'
  # Ubuntu / Debian:
  sudo apt-get update && sudo apt-get install --no-install-recommends \
      rustc cargo build-essential pkg-config \
      libxkbcommon-dev libgbm-dev libudev-dev \
      libinput-dev libseat-dev libdrm-dev \
      xwayland tar xz-utils coreutils
EOF
                        ;;
                    *arch*)
                        cat >&2 <<'EOF'
  # Arch Linux:
  sudo pacman -S --needed rust gcc pkgconf \
      libxkbcommon mesa systemd-libs libinput seatd libdrm \
      xorg-xwayland tar xz coreutils
EOF
                        ;;
                    *)
                        cat >&2 <<'EOF'
  Please install: Rust >= 1.85 (rustc + cargo), gcc/clang, pkg-config,
  development headers for libxkbcommon, libgbm (Mesa), libudev (systemd),
  libinput, libseat, libdrm, plus Xwayland, tar, xz, and sha256sum.
EOF
                        ;;
                esac
                ;;
        esac

        if [ "$missing_rust" -eq 1 ] || [ "$rust_too_old" -eq 1 ]; then
            cat >&2 <<'EOF'

  # If your distribution's Rust package is missing or older than 1.85, install via rustup:
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  source "$HOME/.cargo/env"
EOF
        fi

        echo "" >&2
        exit 1
    fi

    echo ""
    ok "All required dependencies are satisfied!"
}

prepare_vendored_crates() {
    local archive="vendor/wayland-crates.tar.xz"
    local sha_file="vendor/wayland-crates.sha256"
    local vendor_dir=".unity/wayland-vendor"
    local stamp="${vendor_dir}/.archive"

    if [ ! -f "$archive" ] || [ ! -f "$sha_file" ]; then
        err "Missing vendored crates archive ($archive) or checksum ($sha_file)."
        err "Re-run with '--online' if you want Cargo to download crates from crates.io."
        exit 1
    fi

    info "Verifying vendored Rust crate archive (SHA-256)..."
    sha256sum --check --quiet "$sha_file"

    local expected_stamp
    expected_stamp="$(cat "$sha_file")"
    if [ ! -f "$stamp" ] || [ "$(cat "$stamp")" != "$expected_stamp" ]; then
        info "Extracting vendored Rust crates into ${vendor_dir}..."
        mkdir -p .unity
        rm -rf "$vendor_dir"
        tar -xJf "$archive" -C .unity
        printf '%s\n' "$expected_stamp" > "$stamp"
    fi
}

build_compositor() {
    info "Building unity-wayland (release mode with DRM/KMS + Winit + pure-Rust Unity 7 shell)..."
    if [ "$ONLINE_BUILD" -eq 1 ]; then
        cargo build --release --locked \
            --manifest-path wayland/Cargo.toml \
            --target-dir .unity/wayland-target
    else
        prepare_vendored_crates
        cargo --config wayland/vendor.toml build --release --frozen \
            --manifest-path wayland/Cargo.toml \
            --target-dir .unity/wayland-target
    fi
}

install_files() {
    local bin_src=".unity/wayland-target/release/unity-wayland"
    if [ ! -x "$bin_src" ]; then
        err "Expected compiled binary not found at ${bin_src}."
        exit 1
    fi

    info "Installing binaries to ${BINDIR}..."
    run_install_cmd "$BINDIR" install -d -m 0755 "$BINDIR"
    run_install_cmd "$BINDIR/unity-wayland" install -m 0755 "$bin_src" "$BINDIR/unity-wayland"
    run_install_cmd "$BINDIR/unity-wayland-session" install -m 0755 "tools/unity-wayland-session" "$BINDIR/unity-wayland-session"

    info "Installing Unity 7 shell icons and GTK settings to ${DATADIR}..."
    run_install_cmd "$DATADIR/unity/icons" install -d -m 0755 "$DATADIR/unity/icons"
    if [ -d resources ]; then
        local assets=()
        for asset in resources/*; do
            [ -f "$asset" ] && assets+=("$asset")
        done
        if [ "${#assets[@]}" -gt 0 ]; then
            run_install_cmd "$DATADIR/unity/icons" install -m 0644 -t "$DATADIR/unity/icons" "${assets[@]}"
        fi
    fi

    for gtk_ver in gtk-3.0 gtk-4.0; do
        run_install_cmd "$DATADIR/unity-wayland/xdg-config/$gtk_ver" \
            install -d -m 0755 "$DATADIR/unity-wayland/xdg-config/$gtk_ver"
        run_install_cmd "$DATADIR/unity-wayland/xdg-config/$gtk_ver/settings.ini" \
            install -m 0644 "data/unity-wayland-gtk-settings.ini" \
            "$DATADIR/unity-wayland/xdg-config/$gtk_ver/settings.ini"
    done

    if [ "$USER_INSTALL" -eq 0 ]; then
        info "Registering display manager Wayland session at ${SESSION_DIR}/unity-wayland.desktop..."
        local tmp_desktop
        tmp_desktop="$(mktemp)"
        trap 'rm -f "$tmp_desktop"' EXIT
        cat > "$tmp_desktop" <<EOF
[Desktop Entry]
Name=Unity (Wayland)
Comment=Unity 7 desktop environment powered by Rust and Smithay
TryExec=${BINDIR}/unity-wayland
Exec=${BINDIR}/unity-wayland-session
Type=Application
DesktopNames=Unity;Unity7;ubuntu;UnityWayland;
EOF
        run_install_cmd "$SESSION_DIR" install -d -m 0755 "$SESSION_DIR"
        run_install_cmd "$SESSION_DIR/unity-wayland.desktop" \
            install -m 0644 "$tmp_desktop" "$SESSION_DIR/unity-wayland.desktop"
        rm -f "$tmp_desktop"
        trap - EXIT
    fi

    # Restore SELinux file contexts on Fedora / RHEL if restorecon is available.
    if command -v restorecon >/dev/null 2>&1; then
        run_install_cmd "$BINDIR" restorecon -RF "$BINDIR/unity-wayland" "$BINDIR/unity-wayland-session" >/dev/null 2>&1 || true
        if [ "$USER_INSTALL" -eq 0 ] && [ -f "$SESSION_DIR/unity-wayland.desktop" ]; then
            run_install_cmd "$SESSION_DIR" restorecon -F "$SESSION_DIR/unity-wayland.desktop" >/dev/null 2>&1 || true
        fi
    fi
}

check_dependencies

if [ "$CHECK_ONLY" -eq 1 ]; then
    exit 0
fi

build_compositor
install_files

echo ""
ok "${C_BOLD}Unity 7 Wayland installed successfully!${C_RESET}"
echo ""
echo "How to run:"
if [ "$USER_INSTALL" -eq 0 ]; then
    echo "  • Login screen (GDM / SDDM / LightDM): select \"Unity (Wayland)\""
fi
echo "  • Nested preview inside your current desktop:"
echo "      ${BINDIR}/unity-wayland-session"
echo "  • Bare-metal from a TTY (Ctrl+Alt+F3):"
echo "      ${BINDIR}/unity-wayland-session"
if [ "$USER_INSTALL" -eq 1 ]; then
    echo ""
    echo "Note: Installed to ${BINDIR}. Make sure it is in your PATH."
fi
echo ""
echo "To uninstall later: ./install.sh $([ "$USER_INSTALL" -eq 1 ] && echo '--user ')--uninstall"
