# Scrcpy-RS · by Kyyoa

<p align="center">
  <b>Ultra-minimal 100% pure-Rust client for <code>scrcpy v5.2</code> on Linux Wayland.</b><br>
  Native EGL/GLES2 YUV420p GPU shader · VA-API hardware decode (VP9/VP8) · Zero C/C++ in repo · Zero Electron/Qt bloat.
</p>

## Why Scrcpy-RS?

Official `Genymobile/scrcpy` is already lightweight C, yet bundles SDL3, camera capture, V4L2 webcam, gamepad, and OTG subsystems. **Scrcpy-RS** strips the host client down to a single ~1 MB **100% Rust** binary speaking the exact **`scrcpy v5.2`** wire protocol (including `PACKET_FLAG_SESSION`, `vd-desktop-mode`, and `vd-name`), tailored for low-end Linux laptops such as Intel Celeron N4500 running Hyprland / Wayland.

| Component | Implementation | Purpose |
| :--- | :--- | :--- |
| Wire protocol | `src/protocol.rs` | Exact `scrcpy v5.2` framing, `PacketMerger`, IVF muxer, control & device messages |
| Server & ADB | `src/server.rs`, `src/adb.rs` | SHA-256 verified `scrcpy-server-v5.2` cache, `adb reverse`/`forward` tunnel, strict param validation |
| Video decode | `src/decoder.rs` | Hardware-first `VA-API` (`VP9`/`VP8`), `libopenh264` (`H.264`), `libdav1d` (`AV1`), latest-frame mailbox |
| Window & input | `src/renderer.rs`, `src/keymap.rs` | Native Wayland + `EGL` + `GLES2` YUV shader, `xkbcommon` keyboard, mouse/scroll, `Alt+*` shortcuts |
| Audio & clipboard | `src/audio.rs`, `src/clipboard.rs` | Optional zero-decode raw 48 kHz PCM via `pw-cat`, clipboard sync via `wl-copy`/`wl-paste` |
| Env isolation | `src/env_clean.rs` | Allowlist child environment scrubber (`SCRUB_ENV` pattern) |

> **Measured footprint (Fedora 44, Intel Celeron N4500 / JasperLake):**
> - Stripped release binary: **`726 KB`** (`100%` Rust source, zero C/C++, zero `libstdc++`)
> - `scrcpy-rs` RSS (headless demux/record): **`3.93–4.13 MB`**
> - `scrcpy-rs` RSS (live Wayland + EGL/GLES2 window incl. Mesa driver): **`58.09 MB`**
> - `ffmpeg` decoder child RSS (`VA-API` `VP9` / `libopenh264`): **`64–82 MB`** (GPU decodes `VP9`/`VP8` on `/dev/dri/renderD128`)

## Requirements

- **Runtime**: `adb` (`android-tools`), `ffmpeg`, Wayland compositor (`Hyprland`, `Sway`, `GNOME`, `KDE`). Optional: `pw-cat` (PipeWire audio), `wl-clipboard` (`wl-copy`/`wl-paste`), `vainfo` (VA-API auto-detect), `curl` (auto-fetch `scrcpy-server-v5.2`).
- **Build**: Rust `1.86+` (Edition 2024), `pkg-config`, `wayland-devel`, `mesa-libEGL-devel`, `mesa-libGLES-devel`, `libxkbcommon-devel`.

## Install

```bash
git clone https://github.com/Kyyoa/Scrcpy-RS.git
cd Scrcpy-RS
./install.sh
```

To uninstall:

```bash
./uninstall.sh
```

## Quick Usage

```bash
scrcpy-rs                              # Auto-probe phone encoders x laptop VA-API (VP9 -> VP8 -> H.264)
scrcpy-rs -m1024 -b3M --max-fps 60     # Extra light profile
scrcpy-rs --codec vp8 --hwdec vaapi    # Hardware VP8 decode on Intel JasperLake /dev/dri/renderD128
scrcpy-rs --codec h264                 # Force H.264 Baseline (HW encoder on MediaTek/Snapdragon)
scrcpy-rs --audio                      # Forward raw 48kHz stereo PCM to PipeWire (pw-cat)
scrcpy-rs --turn-screen-off -w         # Mirror with phone screen off & stay awake
scrcpy-rs --new-display 1280x720/160 --vd-desktop-mode
scrcpy-rs --tcpip                      # Auto-switch plugged USB device to Wi-Fi TCP/IP (:5555)
scrcpy-rs --tcpip 192.168.1.10         # Connect over Wi-Fi (default :5555; prefix + to force reconnect)
scrcpy-rs --pair 192.168.1.10:37123 123456    # Android 11+ Wireless Debugging pair (cable-free)
scrcpy-rs -d                           # Select USB device when both USB & Wi-Fi are connected
scrcpy-rs -e                           # Select Wi-Fi/TCP-IP device when both are connected
scrcpy-rs --mdns                       # Discover Android 11+ wireless ADB services on LAN
scrcpy-rs --tunnel-host 127.0.0.1 --tunnel-port 27183  # Remote ADB / SSH / Tailscale tunnel
scrcpy-rs --list-encoders              # Show phone video & audio encoders
scrcpy-rs --record out.ivf             # Save raw video stream
scrcpy-rs --fetch-server               # Pre-download & SHA-256 verify scrcpy-server-v5.2
scrcpy-rs --list-devices               # List connected ADB devices
```

Optional config file: `~/.config/scrcpy-rs/config.ini` (`codec`, `hwdec`, `tunnel`, `max_size`, `bit_rate`, `max_fps`, `audio`, `stay_awake`, `show_touches`, `turn_screen_off`, `clipboard_autosync`, `show_fps_title`, `server_path`).

## Shortcuts

| Binding | Action |
| :--- | :--- |
| `Right-click` | Back / Wake screen |
| `Middle-click` | Home |
| `Alt+f` | Toggle fullscreen |
| `Alt+r` | Rotate device |
| `Alt+h` / `Alt+b` / `Alt+s` | Home / Back / Recents |
| `Alt+p` | Power button |
| `Alt+o` / `Alt+Shift+o` | Screen off / Screen on |
| `Alt+n` / `Alt+Shift+n` | Expand notifications / Quick settings |
| `Alt+Shift+s` / `Alt+Shift+r` | Collapse panels / Reset video stream |
| `Alt+Up` / `Alt+Down` | Volume up / down |
| `Alt+v` / `Ctrl+v` | Paste laptop clipboard to device |
| `Alt+c` / `Ctrl+c` | Copy device clipboard to laptop |
| `Alt+i` | Toggle live FPS in window title |
| `Alt+q` | Quit |

## Security

- Never bundles `scrcpy-server` binary inside git; auto-downloads strictly from the official `Genymobile/scrcpy` `v5.2` GitHub release and verifies SHA-256 (`24c077cb675b72adfa759e9d46a561585201a999fba172e196de85c71aae7e56`).
- Zero `sh -c` shell execution; all server arguments reject shell metacharacters.
- Child processes receive a strict allowlist environment (`src/env_clean.rs`).

## License & Credits

MIT License (`LICENSE`). Built by **[Kyyoa](https://github.com/Kyyoa)**.
Wire protocol specification and ephemeral Android server binary come from **[Genymobile/scrcpy](https://github.com/Genymobile/scrcpy)** (`Apache-2.0`).
