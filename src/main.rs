mod adb;
mod audio;
mod clipboard;
mod config;
mod decoder;
mod env_clean;
mod error;
mod keymap;
mod protocol;
mod renderer;
mod server;
mod vpx;

use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use config::{APP_VERSION, Action, Config, SCRCPY_VERSION, VideoCodecChoice, help_text};
use decoder::{FrameMailbox, VideoRunnerArgs, pick_best_codec, spawn_video_demux_thread};
use error::Result;
use protocol::{ControlMessage, DeviceMessage, read_device_message, read_device_name};
use renderer::{ControlSender, WindowOptions, run_wayland_window};

static GLOBAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_: libc::c_int) {
    GLOBAL_STOP.store(true, Ordering::Relaxed);
}

fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGINT, handle_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handle_signal as *const () as libc::sighandler_t);
    }
}

fn spawn_control_threads(
    control_stream: TcpStream,
    stop: Arc<AtomicBool>,
    clipboard_autosync: bool,
    verbose: bool,
) -> Result<(ControlSender, thread::JoinHandle<()>)> {
    let mut reader_stream = control_stream.try_clone()?;
    let writer = Arc::new(Mutex::new(control_stream));
    let writer_clone = Arc::clone(&writer);
    let send_fn: ControlSender = Arc::new(move |msg: ControlMessage| {
        if let Ok(mut sock) = writer_clone.lock() {
            let mut buf = Vec::with_capacity(64);
            msg.serialize(&mut buf);
            let _ = sock.write_all(&buf);
        }
    });

    let rx_thread = thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match read_device_message(&mut reader_stream) {
                Ok(Some(DeviceMessage::Clipboard(text))) => {
                    if clipboard_autosync {
                        clipboard::set_clipboard_text(&text);
                    }
                    if verbose {
                        eprintln!("[control] device clipboard ({} bytes)", text.len());
                    }
                }
                Ok(Some(DeviceMessage::AckClipboard(seq))) => {
                    if verbose {
                        eprintln!("[control] ack clipboard seq={seq}");
                    }
                }
                Ok(Some(DeviceMessage::UhidOutput { .. })) => {}
                Ok(None) => break,
                Err(e) => {
                    if !stop.load(Ordering::Relaxed) && verbose {
                        eprintln!("[control] rx stopped: {e}");
                    }
                    break;
                }
            }
        }
    });

    Ok((send_fn, rx_thread))
}

fn run() -> Result<()> {
    install_signal_handlers();
    let cfg = Config::from_args(std::env::args())?;

    match cfg.action {
        Action::Help => {
            print!("{}", help_text());
            return Ok(());
        }
        Action::Version => {
            println!(
                "scrcpy-rs {APP_VERSION} (protocol scrcpy v{SCRCPY_VERSION}) by Kyyoa"
            );
            return Ok(());
        }
        Action::ListDevices => {
            let devs = adb::list_devices()?;
            if devs.is_empty() {
                println!("No ADB devices connected.");
            } else {
                for d in devs {
                    println!("{}\t{}\t{}", d.serial, d.state, d.details);
                }
            }
            return Ok(());
        }
        Action::ListMdns => {
            let out = adb::list_mdns_services()?;
            println!("{out}");
            return Ok(());
        }
        Action::Pair { endpoint, code } => {
            let msg = adb::pair_wireless(&endpoint, &code)?;
            println!("{msg}");
            return Ok(());
        }
        Action::ListEncoders => {
            let server_path = server::ensure_server_binary(cfg.server_path.as_deref(), cfg.verbose)?;
            let serial = adb::pick_serial(cfg.serial.as_deref(), cfg.device_select)?;
            let raw = adb::query_device_encoders_raw(&serial, &server_path, cfg.verbose)?;
            print!("{raw}");
            return Ok(());
        }
        Action::FetchServer => {
            let path = server::ensure_server_binary(cfg.server_path.as_deref(), true)?;
            println!("{}", path.display());
            return Ok(());
        }
        Action::Run => {}
    }

    let (mut streams, resolved_codec) = if cfg.no_adb {
        let resolved = pick_best_codec(cfg.codec, cfg.hwdec, &[]);
        let ep = cfg.host_override.as_deref().unwrap_or("127.0.0.1:27183");
        (adb::connect_direct(ep, cfg.audio, cfg.control)?, resolved)
    } else {
        let server_path = server::ensure_server_binary(cfg.server_path.as_deref(), cfg.verbose)?;
        let serial = match &cfg.tcpip {
            Some(Some(ep)) => adb::connect_tcpip(ep)?,
            Some(None) => {
                let usb_serial = adb::pick_serial(cfg.serial.as_deref(), config::DeviceSelect::Usb)?;
                adb::switch_usb_to_tcpip(&usb_serial, cfg.verbose)?
            }
            None => adb::pick_serial(cfg.serial.as_deref(), cfg.device_select)?,
        };
        if cfg.verbose {
            eprintln!("[adb] selected device: {serial}");
        }

        let (resolved, already_pushed) = if cfg.codec == VideoCodecChoice::Auto {
            let raw = adb::query_device_encoders_raw(&serial, &server_path, cfg.verbose)?;
            let dev_codecs = adb::parse_video_encoders(&raw);
            let picked = pick_best_codec(cfg.codec, cfg.hwdec, &dev_codecs);
            if cfg.verbose {
                eprintln!(
                    "[scrcpy-rs] device encoders={:?} -> auto picked={}",
                    dev_codecs,
                    picked.as_server_name()
                );
            }
            (picked, true)
        } else {
            (cfg.codec, false)
        };

        if cfg.verbose {
            eprintln!(
                "[scrcpy-rs] codec={} hwdec={:?} max_size={} bit_rate={} max_fps={}",
                resolved.as_server_name(),
                cfg.hwdec,
                cfg.max_size,
                cfg.bit_rate,
                cfg.max_fps
            );
        }
        (
            adb::start_and_connect(&cfg, &serial, resolved, &server_path, already_pushed)?,
            resolved,
        )
    };

    let video_stream = streams
        .video
        .take()
        .ok_or_else(|| error::ScrcpyError::Protocol("missing video socket".into()))?;
    let mut handshake_stream = video_stream.try_clone()?;
    let device_name = read_device_name(&mut handshake_stream)?;
    drop(handshake_stream);

    eprintln!(
        "[scrcpy-rs] connected: {} (codec={}, max_size={}, {}M)",
        device_name,
        resolved_codec.as_server_name(),
        cfg.max_size,
        cfg.bit_rate as f64 / 1_000_000.0
    );

    let stop = Arc::new(AtomicBool::new(false));
    let signal_stop = Arc::clone(&stop);
    let signal_watcher = thread::spawn(move || {
        while !signal_stop.load(Ordering::Relaxed) {
            if GLOBAL_STOP.load(Ordering::Relaxed) {
                signal_stop.store(true, Ordering::Relaxed);
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });

    let control_shutdown = streams.control.as_ref().and_then(|s| s.try_clone().ok());
    let video_shutdown = video_stream.try_clone().ok();
    let audio_shutdown = streams.audio.as_ref().and_then(|s| s.try_clone().ok());

    let (send_control, control_rx) = if let Some(ctrl_sock) = streams.control.take() {
        let (tx, rx) = spawn_control_threads(
            ctrl_sock,
            Arc::clone(&stop),
            cfg.clipboard_autosync,
            cfg.verbose,
        )?;
        if cfg.turn_screen_off {
            tx(ControlMessage::SetDisplayPower { on: false });
        }
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };

    let audio_thread = streams
        .audio
        .take()
        .map(|s| audio::spawn_audio_thread(s, Arc::clone(&stop), cfg.verbose));

    let mailbox = FrameMailbox::new();
    let video_thread = spawn_video_demux_thread(
        video_stream,
        Arc::clone(&mailbox),
        Arc::clone(&stop),
        VideoRunnerArgs {
            hwdec: cfg.hwdec,
            max_fps: cfg.max_fps,
            record_path: cfg.record_path.clone(),
            max_frames: cfg.max_frames,
            verbose: cfg.verbose,
        },
    );

    let base_title = cfg
        .title
        .clone()
        .unwrap_or_else(|| format!("Scrcpy-RS · {device_name} · Kyyoa"));

    let main_result = if cfg.no_window {
        let start = Instant::now();
        loop {
            let (_, ended, err) = mailbox.wait_next(Duration::from_millis(100));
            if ended || stop.load(Ordering::Relaxed) {
                if let Some(e) = err {
                    break Err(error::ScrcpyError::Decoder(e));
                }
                break Ok(());
            }
            if let Some(limit) = cfg.max_frames
                && mailbox.decoded_frames.load(Ordering::Relaxed) >= limit
            {
                break Ok(());
            }
        }
        .map(|()| {
            let frames = mailbox.decoded_frames.load(Ordering::Relaxed);
            let bytes = mailbox.rx_bytes.load(Ordering::Relaxed);
            let w = mailbox.stream_w.load(Ordering::Relaxed);
            let h = mailbox.stream_h.load(Ordering::Relaxed);
            eprintln!(
                "[scrcpy-rs] headless summary: {w}x{h} frames={frames} rx_bytes={bytes} elapsed={:.2}s",
                start.elapsed().as_secs_f64()
            );
        })
    } else {
        run_wayland_window(
            Arc::clone(&mailbox),
            Arc::clone(&stop),
            WindowOptions {
                base_title,
                control_enabled: cfg.control,
                show_fps_title: cfg.show_fps_title,
                send_control,
            },
        )
    };

    stop.store(true, Ordering::Relaxed);
    if let Some(s) = video_shutdown {
        let _ = s.shutdown(Shutdown::Both);
    }
    if let Some(s) = audio_shutdown {
        let _ = s.shutdown(Shutdown::Both);
    }
    if let Some(s) = control_shutdown {
        let _ = s.shutdown(Shutdown::Both);
    }

    let _ = video_thread.join();
    if let Some(t) = audio_thread {
        let _ = t.join();
    }
    if let Some(t) = control_rx {
        let _ = t.join();
    }
    let _ = signal_watcher.join();
    drop(streams.session);

    main_result
}

fn main() {
    if let Err(err) = run() {
        eprintln!("scrcpy-rs: {err}");
        std::process::exit(1);
    }
}
