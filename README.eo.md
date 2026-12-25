<div align="center">

[![English](https://img.shields.io/badge/Language-English-77216F?style=for-the-badge)](README.md)
[![Esperanto](https://img.shields.io/badge/Lingvo-Esperanto-E95420?style=for-the-badge)](README.eo.md)

# Unity 7 · `unity-rs`

**Aŭtentika labortabla sperto de Unity 7.7.1 sur moderna Linukso — pelata de pur-Rusta Wayland-kompozitoro kaj ŝelo.**

[![Rust](https://img.shields.io/badge/Rust-1.85%2B-orange?style=flat-square&logo=rust)](wayland/Cargo.toml)
[![Smithay](https://img.shields.io/badge/Smithay-0.7.1-77216F?style=flat-square)](wayland/Cargo.toml)
[![Wayland](https://img.shields.io/badge/Wayland-DRM%2FKMS%20%2B%20Winit-E95420?style=flat-square&logo=wayland)](wayland/README.md)
[![Permesilo: GPL-3.0](https://img.shields.io/badge/Permesilo-GPL--3.0--or--later-blue?style=flat-square)](COPYING)

</div>

---

## Superrigardo

`unity-rs` konservas la ekzaktan aspekton, geometrion, klavkombinojn kaj laborfluon de la klasika labortablo **Unity 7.7.1** (`unity7-original`), samtempe rekonstruante la Wayland-kompozitoron kaj la ŝelon rekte en **Rust** per **Smithay**.

- **Pur-Rusta Wayland-kompozitoro kaj ŝelo (`unity-wayland`)**: Ruliĝas denaske en modernaj Linuksaj distribuoj (**Fedora 45**, Ubuntu, Debian, Arch, openSUSE) sen bezono de Compiz aŭ Nux. Ĝi funkcias kaj **rekte sur aparataro** (DRM/KMS + GBM + udev + libinput + libseat) kaj **ingite** ene de ekzistanta labortabla fenestro (Winit).
- **Referenca X11/Compiz-ilujo por Ubuntu 26.04 (`./unity-rs`)**: Reproduktebla konstruado en Bubblewrap-sablujo, eksterreta `.tar`-pakado kaj piksele ekzakta vida komparado kontraŭ la originala X11/Compiz-seanco de Unity 7.

---

## Ĉefaj Trajtoj

| Komponanto | Kion Vi Ricevas |
| :--- | :--- |
| **Pur-Rusta Ŝelo de Unity 7** | 30-piksela supra Panelo, Lanĉilo kun Kameleon-kolor nuanco el la fono kaj indikiloj de ruliĝantaj fenestroj, Dash kun neekzakta programserĉo, HUD, Alt+Tab-ŝaltilo, klavkombina supermeto kaj Seanca/Ŝalta Dialogo |
| **Ĉiea Menuo kaj Programintegriĝo** | Denaska D-Bus-ĉiea menuo (`com.canonical.dbusmenu` + GTK 3/4 `org.gtk.Menus`), Freedesktop `.desktop`- kaj Flatpak-katalogo, kaj servilflankaj fenestraj ornamaĵoj (SSD) de Unity 7 |
| **Superrigardaj Reĝimoj** | **Spread** (`Super+W`) kaj 2×2 **Expo** (`Super+S`) laborspaca ŝaltilo kun klavara kaj musa navigado |
| **Nul-Kopia GPU-Nebuligo** | Propra GLES 2.0 Dual-Kawase-nebuliga ĉeno (funkcias eĉ sur pli malnovaj Mesa-subtenataj grafikaj kartoj) |
| **Aparatara kaj Ingita Motoroj** | Rekta DRM/KMS-bildigo, plur-ekrana varma konektado, aparataraj kursoroj, `Ctrl+Alt+F1..F12` VT-ŝaltado, `ext-session-lock-v1`, plus senradika **XWayland** (`X11Wm`) por malnovaj X11-programoj |
| **Reprodukteblaj Eksterretaj Kestoj** | Ĉiuj Rust-dependecoj estas SHA-256-kontrolitaj kaj enpakitaj en `vendor/wayland-crates.tar.xz` (`cargo --frozen`) |

---

## Rapida Instalado

Klonu la deponejon kaj rulu la instalskripton:

```bash
git clone https://github.com/fMert/unity-rs.git
cd unity-rs
./install.sh
```

> **Strikta Antaŭkontrolo de Dependecoj:**
> Antaŭ ol kompili aŭ ŝanĝi ion en via sistemo, `./install.sh` kontrolas ĉiun bezonatan dependecon (Rust >= 1.85, Cargo, C-kompililo, `pkg-config`, denaskaj C-programaraj kapdosieroj, `Xwayland`, `tar`, `xz`, `sha256sum`). Se **io ajn** mankas aŭ estas tro malnova, la skripto tuj haltas, listigas ĉiun mankantan elementon kaj montras la ekzaktan instalkomandon por via Linuksa distribuo, por ke vi instalu ilin kaj denove rulu `./install.sh`.

Vi povas kontroli ĉu via sistemo estas preta sen kompili ion ajn:

```bash
./install.sh --check
```

---

## Antaŭkondiĉoj

Instalu la kompilajn kaj rultempajn dependecojn por via distribuo antaŭ ol ruli `./install.sh`:

<details open>
<summary><b>Fedora (inkluzive Fedora 45)</b></summary>

```bash
sudo dnf install rust cargo gcc pkgconf-pkg-config \
    libxkbcommon-devel mesa-libgbm-devel systemd-devel \
    libinput-devel libseat-devel libdrm-devel \
    xorg-x11-server-Xwayland tar xz coreutils
```

> **Konsiloj por Fedora:**
> - `libseat` funkcias aŭtomate per `systemd-logind` de Fedora (neniu kroma demono necesas).
> - `./install.sh` aŭtomate instalas la seancon `Unity (Wayland)` en `/usr/share/wayland-sessions/` kaj rulas `restorecon` por plena kongruo kun SELinux en deviga reĝimo.
> - Kaj sistemaj programoj kaj Flatpak-programoj aperas en Dash kaj en la Lanĉilo.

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
<summary><b>Se la Rust-versio de via distribuo estas pli malnova ol 1.85</b></summary>

Instalu aktualan Rust-ilujon per [rustup](https://rustup.rs/):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

</details>

---

## Opcioj de la Instalskripto

| Komando | Priskribo |
| :--- | :--- |
| `./install.sh` | Kontroli dependecojn, kompili la eldonan binaron el kontrolitaj lokaj kestoj, instali en `/usr/local` kaj registri `/usr/share/wayland-sessions/unity-wayland.desktop` |
| `./install.sh --check` | Ruli nur la striktan kontrolon de dependecoj (sen kompilo, sen sistemaj ŝanĝoj) |
| `./install.sh --user` | Instali en `~/.local` sen `sudo` (ideala por testi en ingita fenestro) |
| `./install.sh --prefix /opt/unity` | Instali en propran prefikson |
| `./install.sh --online` | Permesi al Cargo elŝuti kestojn rete anstataŭ uzi `vendor/wayland-crates.tar.xz` |
| `./install.sh --uninstall` | Pure forigi instalitajn binarojn, bildajn rimedojn, GTK-agordojn kaj seancan eron |

---

## Lanĉi Unity (Wayland)

- **El via Ensaluta Ekrano (GDM / SDDM / LightDM):**
  Elsalutu kaj elektu **Unity (Wayland)** en la seanca elektilo.
- **Ingita Antaŭrigardo (ene de via aktuala labortablo):**
  ```bash
  unity-wayland-session
  ```
- **Rekte sur Aparataro el TTY (`Ctrl+Alt+F3`):**
  ```bash
  unity-wayland-session
  ```
- **Pli malnova grafika karto / Programara Bildigo (ingita antaŭrigardo):**
  ```bash
  LIBGL_ALWAYS_SOFTWARE=1 unity-wayland-session
  ```

---

## Klavkombinoj

| Klavkombino | Ago |
| :--- | :--- |
| `Super` (mallonga premo) | Malfermi/fermi **Dash** (neekzakta programserĉo) |
| `Super` (longa teno) | Montri **Klavkombinan** supermeton kaj numerojn de la Lanĉilo |
| `Super` + `1`–`9` | Lanĉi aŭ fokusigi la eron 1–9 en la Lanĉilo |
| `Alt` (mallonga premo) | Malfermi/fermi **HUD** (serĉi fenestrajn menuojn kaj programojn) |
| `Alt` + `Tab` / `Alt` + `Shift` + `Tab` | Programa **Ŝaltilo** |
| `Alt` + `F4` | Fermi la fokusitan fenestron |
| `Super` + `W` / `Super` + `Shift` + `W` | **Spread** — disvastigi fenestrojn (aktuala / ĉiuj laborspacoj) |
| `Super` + `S` | **Expo** — 2×2 superrigardo de laborspacoj |
| `Super` + `D` | Montri/kaŝi la labortablon |
| `Super` + `↑` / `↓` / `←` / `→` | Maksimumigi, Restarigi/Minimumigi, Alglui Maldekstren / Dekstren |
| `Ctrl` + `Alt` + `Sagoj` | Ŝanĝi laborspacon (`+ Shift` movas la fokusitan fenestron) |
| `Ctrl` + `Alt` + `Nombroklavaro 1–9` | Krada fenestro-aranĝo kaj maksimumigo |
| `Ctrl` + `Alt` + `Delete` | Malfermi **Seancan / Ŝaltan Dialogon** |
| `Ctrl` + `Alt` + `F1`–`F12` | Ŝanĝi virtualan terminalon (aparatara DRM-reĝimo) |

---

## Referenca Konstruado por Ubuntu 26.04 kaj Egaleca Testado (`./unity-rs`)

Por programistoj laborantaj kun la kompleta X11/Compiz-pakaĵaro de Unity 7.7.1 por Ubuntu 26.04 kaj la piksel-kompara testaro (testita en Debian 13 / Ubuntu 26.04 `amd64` per Bubblewrap):

```bash
./unity-rs verify           # Kontroli SHA-256-sumojn de ĉiuj fontaj kaj kestaj arkivoj
./unity-rs sources          # Malpaki kontrolitajn fontojn en .unity/src/
./unity-rs build            # Kompili Nux, Compiz, unity-session, Unity kaj testi eksterretan APT-planon
./unity-rs bundle           # Rearkivi la lastan kompilon en .unity/Unity-7.7.1-ubuntu-26.04-amd64.tar
./unity-rs install          # Denaska instalado (nur Ubuntu 26.04 amd64)
./unity-rs wayland          # Izolita antaŭrigarda fenestro kun XWayland + Compiz Unity
./unity-rs wayland-session  # Izolita antaŭrigardo kun pur-Rusta Wayland + senradika XWayland
./unity-rs wayland-test     # Ruli aŭtomatan Wayland- kaj 1280x800 nul-piksel-diferencan testadon
```

Plia dokumentado:
- [Wayland-Arkitekturo kaj Testoj](wayland/README.md)
- [Enpakitaj Fontoj kaj Kontrolsumoj](vendor/README.md)
- [Kontrollisto de Vida Egaleco](docs/visual-parity.md)

---

## Permesilo kaj Agnoskoj

- Licencita sub **GNU General Public License v3.0 aŭ posta** ([COPYING](COPYING)) kaj **LGPL** kie aplikebla ([COPYING.LGPL](COPYING.LGPL)).
- La fenestra mastrumado, enigo kaj protokola bazo de la Wayland-kompozitoro estas adaptitaj el **Smithay Smallvil** ([MIT-permesilo](wayland/LICENSE.smithay)).
- Fonta heredaĵo de la labortabla ŝelo Unity 7 kaj `UWidgets` (bazita sur Blighty) — vidu [AUTHORS](AUTHORS) kaj [HACKING](HACKING).
