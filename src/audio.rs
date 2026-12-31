use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use crate::env_clean::scrubbed_command;
use crate::protocol::{StreamCodec, read_codec_id, read_stream_frame, StreamFrame};

/// Forwards raw 48kHz stereo signed 16-bit PCM directly into PipeWire (`pw-cat`)
/// with zero intermediate audio decoding overhead.
pub fn spawn_audio_thread(
    mut stream: TcpStream,
    stop: Arc<AtomicBool>,
    verbose: bool,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let codec = match read_codec_id(&mut stream) {
            Ok(Some(c)) => c,
            Ok(None) => {
                if verbose {
                    eprintln!("[audio] disabled by device");
                }
                return;
            }
            Err(e) => {
                eprintln!("[audio] failed to read codec header: {e}");
                return;
            }
        };

        if codec != StreamCodec::Raw {
            eprintln!(
                "[audio] expected raw PCM codec, got {} (skipping audio)",
                codec.name()
            );
            return;
        }

        let mut player = match spawn_pw_cat() {
            Ok(child) => child,
            Err(e) => {
                eprintln!("[audio] {e}");
                return;
            }
        };
        let Some(mut stdin) = player.stdin.take() else {
            let _ = player.kill();
            let _ = player.wait();
            return;
        };

        let mut buf = [0u8; 8192];
        while !stop.load(Ordering::Relaxed) {
            // scrcpy v5.2 sends framed packets with 12-byte headers on the audio socket.
            match read_stream_frame(&mut stream) {
                Ok(Some(StreamFrame::Packet { config: false, data, .. })) => {
                    if stdin.write_all(&data).is_err() {
                        break;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {
                    // Fallback drain check if peer closed during shutdown
                    let _ = stream.read(&mut buf);
                    break;
                }
            }
        }
        drop(stdin);
        let _ = player.kill();
        let _ = player.wait();
    })
}

fn spawn_pw_cat() -> Result<Child, String> {
    scrubbed_command("pw-cat")
        .args([
            "--playback",
            "--rate",
            "48000",
            "--channels",
            "2",
            "--format",
            "s16",
            "--latency",
            "40ms",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch pw-cat: {e}"))
}
