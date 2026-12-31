use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use crate::env_clean::scrubbed_command;
use crate::protocol::{StreamCodec, StreamFrame, read_codec_id, read_stream_frame};

pub fn pw_cat_args() -> &'static [&'static str] {
    &[
        "--playback",
        "--raw",
        "--rate",
        "48000",
        "--channels",
        "2",
        "--format",
        "s16",
        "--latency",
        "40ms",
        "-",
    ]
}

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
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
            Err(e) => {
                eprintln!("[audio] failed to read codec header: {e}");
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
        };

        if codec != StreamCodec::Raw {
            eprintln!(
                "[audio] expected raw PCM codec, got {} (skipping audio)",
                codec.name()
            );
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }

        let mut player = match spawn_pw_cat() {
            Ok(child) => child,
            Err(e) => {
                eprintln!("[audio] {e}");
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
        };
        let Some(mut stdin) = player.stdin.take() else {
            let _ = player.kill();
            let _ = player.wait();
            let _ = stream.shutdown(Shutdown::Both);
            return;
        };

        if verbose {
            eprintln!("[audio] streaming raw 48kHz stereo s16le PCM to pw-cat");
        }

        let mut buf = [0u8; 8192];
        while !stop.load(Ordering::Relaxed) {
            // scrcpy v5.2 sends framed packets with 12-byte headers on the audio socket.
            match read_stream_frame(&mut stream) {
                Ok(Some(StreamFrame::Packet {
                    config: false,
                    data,
                    ..
                })) => {
                    if let Err(e) = stdin.write_all(&data) {
                        eprintln!("[audio] pw-cat pipe closed: {e}");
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
        let _ = stream.shutdown(Shutdown::Both);
    })
}

fn spawn_pw_cat() -> Result<Child, String> {
    scrubbed_command("pw-cat")
        .args(pw_cat_args())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("failed to launch pw-cat: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pw_cat_args_include_raw_pcm_flags() {
        let args = pw_cat_args();
        assert!(
            args.contains(&"--raw"),
            "pw-cat requires --raw for headerless PCM on stdin"
        );
        assert!(args.contains(&"--playback"));
        assert_eq!(args.last().copied(), Some("-"));
    }

    #[test]
    fn pw_cat_accepts_raw_s16le_pcm() {
        if scrubbed_command("pw-cat")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let mut child = spawn_pw_cat().expect("pw-cat should spawn");
        let mut stdin = child.stdin.take().expect("stdin piped");
        // Write 40ms of silence (48000 Hz * 2 ch * 2 bytes * 0.04s = 7680 bytes).
        stdin.write_all(&[0u8; 7680]).expect("write raw PCM");
        drop(stdin);
        let status = child.wait().expect("wait pw-cat");
        assert!(status.success(), "pw-cat exited with {status}");
    }
}
