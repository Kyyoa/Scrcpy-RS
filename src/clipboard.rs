use std::io::Write;
use std::process::Stdio;

use crate::env_clean::scrubbed_command;

pub fn get_clipboard_text() -> Option<String> {
    let out = scrubbed_command("wl-paste")
        .args(["--no-newline"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.is_empty() { None } else { Some(text) }
}

pub fn set_clipboard_text(text: &str) {
    let Ok(mut child) = scrubbed_command("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    // wl-copy forks a lightweight Wayland owner process on exit; reap parent cleanly.
    let _ = child.wait();
}
