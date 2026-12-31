use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::net::TcpStream;
use std::os::fd::RawFd;
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::config::{HwDecMode, VideoCodecChoice};
use crate::env_clean::scrubbed_command;
use crate::error::{Result, ScrcpyError};
use crate::protocol::{
    PacketMerger, StreamCodec, StreamFrame, read_codec_id, read_stream_frame, write_ivf_frame,
    write_ivf_header,
};
use crate::vpx::VpxDecoder;

#[derive(Clone)]
pub struct YuvFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed planar I420: Y (w*h) + U (w/2*h/2) + V (w/2*h/2).
    pub data: Vec<u8>,
}

#[derive(Default)]
struct FrameSlotState {
    latest: Option<YuvFrame>,
    ended: bool,
    error: Option<String>,
}

/// Single-slot latest-frame mailbox so slow rendering never builds a lag queue.
/// Uses a Linux `eventfd` to wake the Wayland poll loop immediately (<0.05 ms).
pub struct FrameMailbox {
    state: Mutex<FrameSlotState>,
    cv: Condvar,
    wake_fd: RawFd,
    pub decoded_frames: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub stream_w: AtomicU64,
    pub stream_h: AtomicU64,
}

impl FrameMailbox {
    pub fn new() -> Arc<Self> {
        // SAFETY: creating a non-blocking close-on-exec eventfd with zero initial count.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        Arc::new(Self {
            state: Mutex::new(FrameSlotState::default()),
            cv: Condvar::new(),
            wake_fd: fd,
            decoded_frames: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            stream_w: AtomicU64::new(0),
            stream_h: AtomicU64::new(0),
        })
    }

    pub fn wake_fd(&self) -> Option<RawFd> {
        (self.wake_fd >= 0).then_some(self.wake_fd)
    }

    fn signal_wake(&self) {
        if self.wake_fd >= 0 {
            let one: u64 = 1;
            // SAFETY: writes an 8-byte counter increment to a valid non-blocking eventfd.
            unsafe {
                let _ = libc::write(
                    self.wake_fd,
                    (&raw const one).cast::<libc::c_void>(),
                    std::mem::size_of::<u64>(),
                );
            }
        }
    }

    pub fn drain_wake(&self) {
        if self.wake_fd >= 0 {
            let mut val: u64 = 0;
            // SAFETY: drains the 8-byte counter from a valid non-blocking eventfd.
            unsafe {
                let _ = libc::read(
                    self.wake_fd,
                    (&raw mut val).cast::<libc::c_void>(),
                    std::mem::size_of::<u64>(),
                );
            }
        }
    }

    pub fn publish(&self, frame: YuvFrame) {
        self.decoded_frames.fetch_add(1, Ordering::Relaxed);
        self.stream_w.store(u64::from(frame.width), Ordering::Relaxed);
        self.stream_h.store(u64::from(frame.height), Ordering::Relaxed);
        if let Ok(mut g) = self.state.lock() {
            g.latest = Some(frame);
            self.cv.notify_one();
        }
        self.signal_wake();
    }

    pub fn take_latest(&self) -> (Option<YuvFrame>, bool, Option<String>) {
        let Ok(mut g) = self.state.lock() else {
            return (None, true, Some("frame mailbox poisoned".into()));
        };
        (g.latest.take(), g.ended, g.error.clone())
    }

    pub fn mark_ended(&self, error: Option<String>) {
        if let Ok(mut g) = self.state.lock() {
            g.ended = true;
            if error.is_some() {
                g.error = error;
            }
            self.cv.notify_all();
        }
        self.signal_wake();
    }

    pub fn wait_next(&self, timeout: std::time::Duration) -> (Option<YuvFrame>, bool, Option<String>) {
        let Ok(guard) = self.state.lock() else {
            return (None, true, Some("frame mailbox poisoned".into()));
        };
        let (mut g, _) = self
            .cv
            .wait_timeout_while(guard, timeout, |s| s.latest.is_none() && !s.ended)
            .unwrap_or_else(|e| e.into_inner());
        (g.latest.take(), g.ended, g.error.clone())
    }
}

impl Drop for FrameMailbox {
    fn drop(&mut self) {
        if self.wake_fd >= 0 {
            // SAFETY: FrameMailbox owns wake_fd exclusively.
            unsafe {
                let _ = libc::close(self.wake_fd);
            }
            self.wake_fd = -1;
        }
    }
}

pub fn has_vaapi_device() -> bool {
    Path::new("/dev/dri/renderD128").exists()
}

pub fn vaapi_profiles() -> (bool, bool) {
    if !has_vaapi_device() {
        return (false, false);
    }
    let Ok(out) = scrubbed_command("vainfo").output() else {
        return (false, false);
    };
    let txt = String::from_utf8_lossy(&out.stdout);
    let vp9 = txt.contains("VAProfileVP9Profile0") && txt.contains("VAEntrypointVLD");
    let vp8 = txt.contains("VAProfileVP8Version0_3") && txt.contains("VAEntrypointVLD");
    (vp9, vp8)
}

pub fn pick_best_codec(
    choice: VideoCodecChoice,
    hwdec: HwDecMode,
    device_codecs: &[String],
) -> VideoCodecChoice {
    if choice != VideoCodecChoice::Auto {
        return choice;
    }
    let (vaapi_vp9, vaapi_vp8) = if hwdec != HwDecMode::Disabled {
        vaapi_profiles()
    } else {
        (false, false)
    };
    let has = |name: &str| device_codecs.iter().any(|c| c == name);

    if !device_codecs.is_empty() {
        if vaapi_vp9 && has("vp9") {
            return VideoCodecChoice::Vp9;
        }
        if vaapi_vp8 && has("vp8") {
            return VideoCodecChoice::Vp8;
        }
        if has("h264") {
            return VideoCodecChoice::H264;
        }
        if has("vp9") {
            return VideoCodecChoice::Vp9;
        }
        if has("vp8") {
            return VideoCodecChoice::Vp8;
        }
        if has("av1") {
            return VideoCodecChoice::Av1;
        }
    }

    if vaapi_vp9 {
        VideoCodecChoice::Vp9
    } else if vaapi_vp8 {
        VideoCodecChoice::Vp8
    } else {
        VideoCodecChoice::H264
    }
}

fn ffmpeg_decoder_args(codec: StreamCodec, hwdec: HwDecMode) -> Vec<String> {
    // Note: `-flags low_delay` cuts VP8 VA-API backlog from 3->1 and steady latency ~63ms->~25ms.
    // Do NOT add `-fflags nobuffer` here: on Fedora ffmpeg-free 8.1.4 it breaks IVF pipe framing.
    let mut args = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-flags".into(),
        "low_delay".into(),
    ];

    let use_vaapi = match hwdec {
        HwDecMode::Disabled => false,
        HwDecMode::Vaapi => true,
        HwDecMode::Auto => has_vaapi_device() && matches!(codec, StreamCodec::Vp8 | StreamCodec::Vp9),
    };

    if use_vaapi {
        args.extend([
            "-hwaccel".into(),
            "vaapi".into(),
            "-hwaccel_device".into(),
            "/dev/dri/renderD128".into(),
        ]);
    } else {
        args.extend(["-threads".into(), "2".into()]);
    }

    match codec {
        StreamCodec::H264 => {
            if !use_vaapi {
                args.extend(["-c:v".into(), "libopenh264".into()]);
            }
            args.extend(["-f".into(), "h264".into()]);
        }
        StreamCodec::H265 => {
            args.extend(["-f".into(), "hevc".into()]);
        }
        StreamCodec::Vp9 => {
            if !use_vaapi {
                args.extend(["-c:v".into(), "libvpx-vp9".into()]);
            }
            args.extend(["-f".into(), "ivf".into()]);
        }
        StreamCodec::Vp8 => {
            if !use_vaapi {
                args.extend(["-c:v".into(), "libvpx".into()]);
            }
            args.extend(["-f".into(), "ivf".into()]);
        }
        StreamCodec::Av1 => {
            if !use_vaapi {
                args.extend(["-c:v".into(), "libdav1d".into()]);
            }
            args.extend(["-f".into(), "ivf".into()]);
        }
        _ => {}
    }

    args.extend([
        "-i".into(),
        "pipe:0".into(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "pipe:1".into(),
    ]);
    args
}

struct FfmpegPipe {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: Option<JoinHandle<()>>,
    width: u32,
    height: u32,
}

impl FfmpegPipe {
    fn spawn(
        codec: StreamCodec,
        hwdec: HwDecMode,
        width: u32,
        height: u32,
        fps: u32,
        mailbox: Arc<FrameMailbox>,
        stop: Arc<AtomicBool>,
        max_frames: Option<u64>,
        verbose: bool,
    ) -> Result<Self> {
        let args = ffmpeg_decoder_args(codec, hwdec);
        if verbose {
            eprintln!("[decoder] spawning ffmpeg {}", args.join(" "));
        }
        let mut child = scrubbed_command("ffmpeg")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if verbose {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .spawn()
            .map_err(|e| ScrcpyError::Decoder(format!("failed to spawn ffmpeg: {e}")))?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| ScrcpyError::Decoder("missing ffmpeg stdin pipe".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| ScrcpyError::Decoder("missing ffmpeg stdout pipe".into()))?;

        if let Some(fourcc) = codec.ivf_fourcc() {
            let w = u16::try_from(width).unwrap_or(u16::MAX);
            let h = u16::try_from(height).unwrap_or(u16::MAX);
            write_ivf_header(&mut stdin, fourcc, w, h, fps)
                .map_err(|e| ScrcpyError::Decoder(format!("failed writing IVF header: {e}")))?;
        }

        let frame_bytes = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(3)
            / 2;

        let reader = thread::spawn(move || {
            loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let mut buf = vec![0u8; frame_bytes];
                if read_exact_or_eof(&mut stdout, &mut buf).is_err() {
                    break;
                }
                mailbox.publish(YuvFrame {
                    width,
                    height,
                    data: buf,
                });
                if let Some(limit) = max_frames
                    && mailbox.decoded_frames.load(Ordering::Relaxed) >= limit
                {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            reader: Some(reader),
            width,
            height,
        })
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some(stdin) = self.stdin.as_mut() {
            stdin.write_all(bytes)
        } else {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdin closed"))
        }
    }

    fn write_ivf(&mut self, idx: u64, bytes: &[u8]) -> io::Result<()> {
        if let Some(stdin) = self.stdin.as_mut() {
            write_ivf_frame(stdin, idx, bytes)
        } else {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdin closed"))
        }
    }

    fn shutdown(mut self) {
        self.stdin.take();
        if let Some(handle) = self.reader.take() {
            // Wait briefly for graceful flush on session resize; kill if stalled.
            let _ = self.child.wait();
            let _ = handle.join();
        } else {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for FfmpegPipe {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

fn read_exact_or_eof(r: &mut impl Read, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        let n = r.read(buf)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

pub struct VideoRunnerArgs {
    pub hwdec: HwDecMode,
    pub max_fps: u32,
    pub record_path: Option<std::path::PathBuf>,
    pub max_frames: Option<u64>,
    pub verbose: bool,
}

pub fn spawn_video_demux_thread(
    mut stream: TcpStream,
    mailbox: Arc<FrameMailbox>,
    stop: Arc<AtomicBool>,
    args: VideoRunnerArgs,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let result = run_video_demux(&mut stream, &mailbox, &stop, &args);
        match result {
            Ok(()) => mailbox.mark_ended(None),
            Err(e) => {
                if !stop.load(Ordering::Relaxed) {
                    mailbox.mark_ended(Some(e.to_string()));
                } else {
                    mailbox.mark_ended(None);
                }
            }
        }
    })
}

fn run_video_demux(
    stream: &mut TcpStream,
    mailbox: &Arc<FrameMailbox>,
    stop: &Arc<AtomicBool>,
    args: &VideoRunnerArgs,
) -> Result<()> {
    let codec = read_codec_id(stream)?
        .ok_or_else(|| ScrcpyError::Protocol("video stream disabled by device".into()))?;
    if args.verbose {
        eprintln!("[video] stream codec: {}", codec.name());
    }

    let first_session = match read_stream_frame(stream)? {
        Some(StreamFrame::Session(meta)) => meta,
        Some(_) => {
            return Err(ScrcpyError::Protocol(
                "expected v5.2 session metadata packet first".into(),
            ));
        }
        None => return Ok(()),
    };

    mailbox
        .stream_w
        .store(u64::from(first_session.width), Ordering::Relaxed);
    mailbox
        .stream_h
        .store(u64::from(first_session.height), Ordering::Relaxed);

    if args.verbose {
        eprintln!(
            "[video] initial session: {}x{} (client_resized={})",
            first_session.width, first_session.height, first_session.client_resized
        );
    }

    let mut recorder = if let Some(path) = &args.record_path {
        let f = File::create(path)?;
        let mut w = BufWriter::new(f);
        if let Some(fourcc) = codec.ivf_fourcc() {
            write_ivf_header(
                &mut w,
                fourcc,
                u16::try_from(first_session.width).unwrap_or(u16::MAX),
                u16::try_from(first_session.height).unwrap_or(u16::MAX),
                args.max_fps,
            )?;
        }
        Some(w)
    } else {
        None
    };

    // Prefer zero-backlog in-process libvpx for VP8/VP9 (~1-2 ms decode, 0 buffered frames)
    // unless the user explicitly requested VA-API via `--hwdec vaapi`.
    let mut vpx = if matches!(codec, StreamCodec::Vp8 | StreamCodec::Vp9)
        && args.hwdec != HwDecMode::Vaapi
    {
        match VpxDecoder::open(codec, 2) {
            Ok(dec) => {
                if args.verbose {
                    eprintln!("[decoder] using direct in-process libvpx ({}) [low-latency]", codec.name());
                }
                Some(dec)
            }
            Err(e) => {
                if args.verbose {
                    eprintln!("[decoder] libvpx unavailable ({e}), falling back to ffmpeg");
                }
                None
            }
        }
    } else {
        None
    };

    let mut pipe = if vpx.is_none() {
        Some(FfmpegPipe::spawn(
            codec,
            args.hwdec,
            first_session.width,
            first_session.height,
            args.max_fps,
            Arc::clone(mailbox),
            Arc::clone(stop),
            args.max_frames,
            args.verbose,
        )?)
    } else {
        None
    };

    let mut merger = PacketMerger::default();
    let mut frame_idx = 0u64;
    let mut rec_frame_idx = 0u64;

    while !stop.load(Ordering::Relaxed) {
        let Some(item) = read_stream_frame(stream)? else {
            break;
        };
        match item {
            StreamFrame::Session(meta) => {
                if args.verbose {
                    eprintln!(
                        "[video] session resize: {}x{} (client_resized={})",
                        meta.width, meta.height, meta.client_resized
                    );
                }
                mailbox
                    .stream_w
                    .store(u64::from(meta.width), Ordering::Relaxed);
                mailbox
                    .stream_h
                    .store(u64::from(meta.height), Ordering::Relaxed);
                if let Some(old) = pipe.as_ref()
                    && (meta.width != old.width || meta.height != old.height)
                {
                    if let Some(old_pipe) = pipe.take() {
                        old_pipe.shutdown();
                    }
                    pipe = Some(FfmpegPipe::spawn(
                        codec,
                        args.hwdec,
                        meta.width,
                        meta.height,
                        args.max_fps,
                        Arc::clone(mailbox),
                        Arc::clone(stop),
                        args.max_frames,
                        args.verbose,
                    )?);
                    frame_idx = 0;
                }
            }
            StreamFrame::Packet {
                config,
                key_frame,
                data,
                ..
            } => {
                mailbox
                    .rx_bytes
                    .fetch_add(data.len() as u64, Ordering::Relaxed);
                if codec.is_annex_b() {
                    if let Some(merged) = merger.process(config, key_frame, data) {
                        if let Some(rec) = recorder.as_mut() {
                            let _ = rec.write_all(&merged);
                        }
                        if let Some(p) = pipe.as_mut()
                            && p.write_bytes(&merged).is_err()
                        {
                            break;
                        }
                    }
                } else {
                    if config {
                        continue;
                    }
                    if let Some(rec) = recorder.as_mut() {
                        let _ = write_ivf_frame(rec, rec_frame_idx, &data);
                        rec_frame_idx += 1;
                    }
                    if let Some(dec) = vpx.as_mut() {
                        let frames = dec.decode(&data)?;
                        for frame in frames {
                            mailbox.publish(frame);
                            if let Some(limit) = args.max_frames
                                && mailbox.decoded_frames.load(Ordering::Relaxed) >= limit
                            {
                                stop.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    } else if let Some(p) = pipe.as_mut() {
                        if p.write_ivf(frame_idx, &data).is_err() {
                            break;
                        }
                        frame_idx += 1;
                    }
                }
            }
        }
    }

    if let Some(rec) = recorder.as_mut() {
        let _ = rec.flush();
    }
    if let Some(p) = pipe.take() {
        p.shutdown();
    }
    Ok(())
}
