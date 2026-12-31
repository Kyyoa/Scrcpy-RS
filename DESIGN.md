# Scrcpy-RS · DESIGN.md

## Goal
Ultra-minimal **100% pure-Rust** client for the official **`scrcpy v5.2`** wire protocol, built by **Kyyoa** for lightweight Linux Wayland desktops (e.g. Intel Celeron N4500 / Hyprland).

## Non-Goals
- No Android APK/server rewrite (uses official SHA-256-verified `scrcpy-server-v5.2` pushed ephemerally to `/data/local/tmp/scrcpy-server.jar`).
- No Electron, Qt, GTK runtime bloat, camera mirroring, OTG, gamepad emulation, or V4L2 sink.
- No third-party C/C++ source files in this repository.

## Architecture
1. **`protocol.rs`**: Exact `scrcpy v5.2` framing (`PACKET_FLAG_SESSION`, `PACKET_FLAG_CONFIG`, `PACKET_FLAG_KEY_FRAME`), H.264/H.265 `PacketMerger`, VP8/VP9/AV1 `IVF` stream muxer, `ControlMessage` serializer, and `DeviceMessage` deserializer.
2. **`server.rs` & `adb.rs`**: Verified official `scrcpy-server-v5.2` cache/downloader (`SHA-256` pinned) + scrubbed-env `adb` tunnel manager (`reverse` with automatic `forward` fallback, strict shell-metachar validation, cleanup on `Drop`).
3. **`decoder.rs`**: Streaming `ffmpeg` decoder with hardware-first `VA-API` detection (`/dev/dri/renderD128` VP9/VP8 on Intel JasperLake), `libopenh264` fallback for H.264 Baseline, `libdav1d` for AV1, dynamic resize restart on session packets, and a single-slot latest-frame mailbox (zero latency backlog).
4. **`renderer.rs`**: Native Wayland (`xdg-shell` + optional `xdg-decoration` SSD) + `libwayland-egl` + `EGL` + `GLES2` planar YUV420p GLSL shader renderer with aspect-ratio letterboxing, click-coordinate inverse mapping, `xkbcommon` keyboard mapping, pointer/scroll control, and live FPS window title.
5. **`audio.rs` & `clipboard.rs`**: Optional zero-decode-CPU raw `48kHz s16le` stereo PCM via `pw-cat`, plus Wayland clipboard sync via `wl-copy`/`wl-paste`.
6. **`env_clean.rs`**: Allowlist-based child environment scrubber so host API keys and tokens never leak to `adb`/`ffmpeg`/`pw-cat`/`curl`.
