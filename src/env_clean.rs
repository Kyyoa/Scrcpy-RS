use std::process::Command;

/// Allowlisted environment variable names safe to forward to child tools
/// (`adb`, `ffmpeg`, `pw-cat`, `wl-copy`, `wl-paste`, `curl`).
/// Keeps host API keys, tokens, and session secrets isolated from children.
const SAFE_EXACT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
    "PIPEWIRE_REMOTE",
    "PULSE_SERVER",
    "LIBVA_DRIVER_NAME",
    "LIBVA_DRIVERS_PATH",
    "MESA_LOADER_DRIVER_OVERRIDE",
    "ANDROID_SERIAL",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "ADB_SERVER_SOCKET",
    "ADB_VENDOR_KEYS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

pub fn apply_scrubbed_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in SAFE_EXACT {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
}

pub fn scrubbed_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    apply_scrubbed_env(&mut cmd);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_excludes_secret_names() {
        for forbidden in [
            "OPENAI_API_KEY",
            "ELEVENLABS_API_KEY",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "ANTIGRAVITY_CSRF_TOKEN",
        ] {
            assert!(
                !SAFE_EXACT.contains(&forbidden),
                "secret var {forbidden} must not be allowlisted"
            );
        }
    }
}
