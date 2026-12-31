use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{Config, DeviceSelect, SCRCPY_VERSION, TunnelMode, VideoCodecChoice};
use crate::env_clean::scrubbed_command;
use crate::error::{Result, ScrcpyError};

pub const DEVICE_SERVER_PATH: &str = "/data/local/tmp/scrcpy-server.jar";
pub const DEFAULT_ADB_TCP_PORT: u16 = 5555;

#[derive(Debug, Clone)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub details: String,
}

fn validate_server_param(s: &str) -> Result<()> {
    const FORBIDDEN: &[char] = &[
        ' ', ';', '\'', '"', '*', '$', '?', '&', '`', '#', '\\', '|', '<', '>', '[', ']', '{', '}',
        '(', ')', '!', '~', '\r', '\n',
    ];
    if s.chars().any(|c| FORBIDDEN.contains(&c)) {
        return Err(ScrcpyError::Config(format!(
            "forbidden shell character in server param: {s}"
        )));
    }
    Ok(())
}

pub fn list_devices() -> Result<Vec<AdbDevice>> {
    let out = scrubbed_command("adb")
        .args(["devices", "-l"])
        .output()
        .map_err(|e| ScrcpyError::Adb(format!("failed to run adb: {e}")))?;
    if !out.status.success() {
        return Err(ScrcpyError::Adb(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut devices = Vec::new();
    for line in text.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        let details = parts.collect::<Vec<_>>().join(" ");
        devices.push(AdbDevice {
            serial: serial.to_string(),
            state: state.to_string(),
            details,
        });
    }
    Ok(devices)
}

pub fn is_tcpip_serial(serial: &str) -> bool {
    serial.contains(':') || serial.starts_with("adb-") && serial.contains("._adb-tls-connect")
}

pub fn list_mdns_services() -> Result<String> {
    let out = scrubbed_command("adb")
        .args(["mdns", "services"])
        .output()
        .map_err(|e| ScrcpyError::Adb(format!("failed to run adb mdns services: {e}")))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn pair_wireless(endpoint: &str, code: &str) -> Result<String> {
    validate_server_param(endpoint)?;
    validate_server_param(code)?;
    let out = scrubbed_command("adb")
        .args(["pair", endpoint, code])
        .output()
        .map_err(|e| ScrcpyError::Adb(format!("failed to run adb pair: {e}")))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    )
    .trim()
    .to_string();
    if !out.status.success() || combined.to_ascii_lowercase().contains("failed") {
        return Err(ScrcpyError::Adb(format!("adb pair failed: {combined}")));
    }
    Ok(combined)
}

pub fn normalize_tcpip_endpoint(raw: &str) -> (String, bool) {
    let (force, addr) = match raw.strip_prefix('+') {
        Some(rest) => (true, rest.trim()),
        None => (false, raw.trim()),
    };
    let endpoint = if addr.contains(':') {
        addr.to_string()
    } else {
        format!("{addr}:{DEFAULT_ADB_TCP_PORT}")
    };
    (endpoint, force)
}

pub fn connect_tcpip(raw_endpoint: &str) -> Result<String> {
    let (endpoint, force) = normalize_tcpip_endpoint(raw_endpoint);
    validate_server_param(&endpoint)?;
    if force {
        let _ = scrubbed_command("adb")
            .args(["disconnect", &endpoint])
            .output();
    }
    let out = scrubbed_command("adb")
        .args(["connect", &endpoint])
        .output()
        .map_err(|e| ScrcpyError::Adb(format!("failed to run adb connect: {e}")))?;
    let msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let lower = msg.to_ascii_lowercase();
    if !out.status.success() || lower.contains("failed") || lower.contains("cannot connect") {
        return Err(ScrcpyError::Adb(format!(
            "adb connect {endpoint} failed: {msg}"
        )));
    }
    Ok(endpoint)
}

pub fn get_device_ip(serial: &str) -> Result<String> {
    let out = scrubbed_command("adb")
        .args(["-s", serial, "shell", "ip", "-4", "addr", "show", "wlan0"])
        .output()
        .map_err(|e| ScrcpyError::Adb(format!("failed to query device IP: {e}")))?;
    if let Some(ip) = extract_ipv4_from_ip_addr(&String::from_utf8_lossy(&out.stdout)) {
        return Ok(ip);
    }
    let route = scrubbed_command("adb")
        .args(["-s", serial, "shell", "ip", "route"])
        .output()
        .map_err(|e| ScrcpyError::Adb(format!("failed to query ip route: {e}")))?;
    if let Some(ip) = extract_ipv4_from_ip_route(&String::from_utf8_lossy(&route.stdout)) {
        return Ok(ip);
    }
    Err(ScrcpyError::Adb(
        "could not detect device Wi-Fi IP (ensure phone is connected to Wi-Fi)".into(),
    ))
}

fn extract_ipv4_from_ip_addr(text: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("inet ") {
            let cidr = rest.split_whitespace().next()?;
            let ip = cidr.split('/').next()?;
            if !ip.starts_with("127.") {
                return Some(ip.to_string());
            }
        }
    }
    None
}

fn extract_ipv4_from_ip_route(text: &str) -> Option<String> {
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let Some(pos) = parts.iter().position(|&p| p == "src")
            && let Some(ip) = parts.get(pos + 1)
            && !ip.starts_with("127.")
        {
            return Some((*ip).to_string());
        }
    }
    None
}

/// Switches a USB-connected Android device to ADB TCP/IP (reusing an existing
/// `service.adb.tcp.port` if already enabled) and connects wirelessly.
pub fn switch_usb_to_tcpip(serial: &str, verbose: bool) -> Result<String> {
    let ip = get_device_ip(serial)?;
    let port_out = scrubbed_command("adb")
        .args(["-s", serial, "shell", "getprop", "service.adb.tcp.port"])
        .output()?;
    let existing = String::from_utf8_lossy(&port_out.stdout)
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|&p| p > 0);

    let port = if let Some(p) = existing {
        if verbose {
            eprintln!("[adb] TCP/IP mode already enabled on port {p}");
        }
        p
    } else {
        eprintln!("[adb] enabling TCP/IP mode on {serial} (port {DEFAULT_ADB_TCP_PORT})...");
        let status = scrubbed_command("adb")
            .args(["-s", serial, "tcpip", &DEFAULT_ADB_TCP_PORT.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .status()?;
        if !status.success() {
            return Err(ScrcpyError::Adb(format!(
                "adb tcpip {DEFAULT_ADB_TCP_PORT} failed ({status})"
            )));
        }
        let mut ready = false;
        for _ in 0..40 {
            thread::sleep(Duration::from_millis(250));
            let chk = scrubbed_command("adb")
                .args(["-s", serial, "shell", "getprop", "service.adb.tcp.port"])
                .output();
            if let Ok(o) = chk
                && String::from_utf8_lossy(&o.stdout).trim() == DEFAULT_ADB_TCP_PORT.to_string()
            {
                ready = true;
                break;
            }
        }
        if !ready {
            return Err(ScrcpyError::Adb(
                "timed out waiting for adbd TCP/IP mode".into(),
            ));
        }
        DEFAULT_ADB_TCP_PORT
    };

    let endpoint = format!("{ip}:{port}");
    eprintln!("[adb] connecting wirelessly to {endpoint}...");
    connect_tcpip(&endpoint)
}

pub fn pick_serial(requested: Option<&str>, select: DeviceSelect) -> Result<String> {
    if let Some(s) = requested {
        return Ok(s.to_string());
    }
    let devices = list_devices()?;
    let ready: Vec<&AdbDevice> = devices
        .iter()
        .filter(|d| d.state == "device")
        .filter(|d| match select {
            DeviceSelect::Any => true,
            DeviceSelect::Usb => !is_tcpip_serial(&d.serial),
            DeviceSelect::TcpIp => is_tcpip_serial(&d.serial),
        })
        .collect();
    match ready.as_slice() {
        [only] => Ok(only.serial.clone()),
        [] => {
            if let Some(unauth) = devices.iter().find(|d| d.state == "unauthorized") {
                Err(ScrcpyError::Adb(format!(
                    "device {} is unauthorized (accept USB debugging prompt on phone)",
                    unauth.serial
                )))
            } else {
                let kind = match select {
                    DeviceSelect::Usb => "USB ",
                    DeviceSelect::TcpIp => "TCP/IP ",
                    DeviceSelect::Any => "",
                };
                Err(ScrcpyError::Adb(format!(
                    "no authorized {kind}Android device found (enable USB debugging, pass --serial, or use --tcpip)"
                )))
            }
        }
        many => {
            let list = many
                .iter()
                .map(|d| d.serial.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(ScrcpyError::Adb(format!(
                "multiple devices attached ({list}); specify --serial, -d (USB), or -e (TCP/IP)"
            )))
        }
    }
}

pub fn query_device_encoders_raw(serial: &str, server_path: &Path, verbose: bool) -> Result<String> {
    push_server(serial, server_path, verbose)?;
    let out = scrubbed_command("adb")
        .args([
            "-s",
            serial,
            "shell",
            &format!("CLASSPATH={DEVICE_SERVER_PATH}"),
            "app_process",
            "/",
            "com.genymobile.scrcpy.Server",
            SCRCPY_VERSION,
            "list_encoders=true",
            "cleanup=false",
            "log_level=info",
        ])
        .output()
        .map_err(|e| ScrcpyError::Adb(format!("failed to probe encoders: {e}")))?;
    Ok(format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

pub fn parse_video_encoders(text: &str) -> Vec<String> {
    let mut codecs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("--video-codec=") {
            let codec = rest.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
            if !codec.is_empty() && !codecs.contains(&codec) {
                codecs.push(codec);
            }
        }
    }
    codecs
}

pub fn push_server(serial: &str, local_path: &Path, verbose: bool) -> Result<()> {
    let status = scrubbed_command("adb")
        .args(["-s", serial, "push"])
        .arg(local_path)
        .arg(DEVICE_SERVER_PATH)
        .stdout(if verbose {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped())
        .status()
        .map_err(|e| ScrcpyError::Adb(format!("failed to invoke adb push: {e}")))?;
    if !status.success() {
        return Err(ScrcpyError::Adb(format!(
            "adb push failed with status {status}"
        )));
    }
    Ok(())
}

pub fn generate_scid() -> u32 {
    // Low-overhead non-cryptographic 31-bit SCID matching scrcpy convention.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x1234_5678);
    let pid = u64::from(std::process::id());
    ((nanos ^ (pid << 17) ^ (nanos >> 13)) as u32) & 0x7FFF_FFFF
}

pub struct ServerSession {
    serial: String,
    socket_name: String,
    tunnel: TunnelMode,
    tunnel_active: bool,
    child: Child,
}

impl ServerSession {
    pub fn video_socket_cleanup(&mut self) {
        if !self.tunnel_active {
            return;
        }
        let flag = match self.tunnel {
            TunnelMode::Reverse => "reverse",
            TunnelMode::Forward => "forward",
        };
        let target = match self.tunnel {
            TunnelMode::Reverse => format!("localabstract:{}", self.socket_name),
            TunnelMode::Forward => String::new(),
        };
        if self.tunnel == TunnelMode::Reverse {
            let _ = scrubbed_command("adb")
                .args(["-s", &self.serial, flag, "--remove", &target])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        self.tunnel_active = false;
    }

    pub fn remove_forward_port(&mut self, port: u16) {
        if self.tunnel_active && self.tunnel == TunnelMode::Forward {
            let _ = scrubbed_command("adb")
                .args(["-s", &self.serial, "forward", "--remove", &format!("tcp:{port}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            self.tunnel_active = false;
        }
    }
}

impl Drop for ServerSession {
    fn drop(&mut self) {
        self.video_socket_cleanup();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct ConnectedStreams {
    pub video: Option<TcpStream>,
    pub audio: Option<TcpStream>,
    pub control: Option<TcpStream>,
    pub session: Option<ServerSession>,
}

fn setup_reverse(serial: &str, socket_name: &str, port: u16) -> Result<()> {
    let status = scrubbed_command("adb")
        .args([
            "-s",
            serial,
            "reverse",
            &format!("localabstract:{socket_name}"),
            &format!("tcp:{port}"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .status()
        .map_err(|e| ScrcpyError::Adb(format!("adb reverse failed to spawn: {e}")))?;
    if !status.success() {
        return Err(ScrcpyError::Adb(format!(
            "adb reverse failed with status {status}"
        )));
    }
    Ok(())
}

fn setup_forward(serial: &str, socket_name: &str, port: u16) -> Result<()> {
    let status = scrubbed_command("adb")
        .args([
            "-s",
            serial,
            "forward",
            &format!("tcp:{port}"),
            &format!("localabstract:{socket_name}"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .status()
        .map_err(|e| ScrcpyError::Adb(format!("adb forward failed to spawn: {e}")))?;
    if !status.success() {
        return Err(ScrcpyError::Adb(format!(
            "adb forward failed with status {status}"
        )));
    }
    Ok(())
}

fn build_server_args(
    cfg: &Config,
    resolved_codec: VideoCodecChoice,
    scid: u32,
    forward: bool,
) -> Result<Vec<String>> {
    let mut args = vec![
        format!("CLASSPATH={DEVICE_SERVER_PATH}"),
        "app_process".into(),
        "/".into(),
        "com.genymobile.scrcpy.Server".into(),
        SCRCPY_VERSION.into(),
        format!("scid={scid:08x}"),
        format!(
            "log_level={}",
            if cfg.verbose { "debug" } else { "info" }
        ),
    ];

    if resolved_codec != VideoCodecChoice::H264 {
        args.push(format!("video_codec={}", resolved_codec.as_server_name()));
    }
    if let Some(enc) = &cfg.video_encoder {
        validate_server_param(enc)?;
        args.push(format!("video_encoder={enc}"));
    }
    if !cfg.cleanup {
        args.push("cleanup=false".into());
    }
    if cfg.bit_rate > 0 {
        args.push(format!("video_bit_rate={}", cfg.bit_rate));
    }
    if cfg.max_size > 0 {
        args.push(format!("max_size={}", cfg.max_size));
    }
    if cfg.max_fps > 0 {
        args.push(format!("max_fps={}", cfg.max_fps));
    }
    if cfg.audio {
        // Zero-decode-CPU raw 48kHz stereo PCM piped straight into pw-cat.
        args.push("audio_codec=raw".into());
    } else {
        args.push("audio=false".into());
    }
    if !cfg.control {
        args.push("control=false".into());
    }
    if forward {
        args.push("tunnel_forward=true".into());
    }
    if cfg.stay_awake {
        args.push("stay_awake=true".into());
    }
    if cfg.show_touches {
        args.push("show_touches=true".into());
    }
    if cfg.power_off_on_close {
        args.push("power_off_on_close=true".into());
    }
    if !cfg.clipboard_autosync {
        args.push("clipboard_autosync=false".into());
    }
    if !cfg.power_on {
        args.push("power_on=false".into());
    }
    if let Some(crop) = &cfg.crop {
        validate_server_param(crop)?;
        args.push(format!("crop={crop}"));
    }
    if let Some(orient) = &cfg.orientation {
        validate_server_param(orient)?;
        args.push(format!("capture_orientation={orient}"));
    }
    if let Some(id) = cfg.display_id {
        args.push(format!("display_id={id}"));
    }
    if let Some(nd) = &cfg.new_display {
        validate_server_param(nd)?;
        args.push(format!("new_display={nd}"));
    }
    if cfg.vd_desktop_mode {
        args.push("vd_desktop_mode=true".into());
    }
    if let Some(name) = &cfg.vd_name {
        validate_server_param(name)?;
        args.push(format!("vd_name={name}"));
    }
    if let Some(app) = &cfg.start_app {
        validate_server_param(app)?;
        args.push(format!("start_app={app}"));
    }
    if let Some(opts) = &cfg.video_codec_options {
        validate_server_param(opts)?;
        args.push(format!("video_codec_options={opts}"));
    } else if resolved_codec == VideoCodecChoice::H264 {
        // Ensures compatibility with libopenh264 (Baseline profile) on Fedora ffmpeg-free.
        args.push("video_codec_options=profile=1".into());
    }

    Ok(args)
}

fn spawn_server(serial: &str, server_args: &[String]) -> Result<Child> {
    scrubbed_command("adb")
        .args(["-s", serial, "shell"])
        .args(server_args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| ScrcpyError::Server(format!("failed to start scrcpy-server: {e}")))
}

fn accept_with_timeout(listener: &TcpListener, timeout: Duration) -> Result<TcpStream> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                return Ok(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(ScrcpyError::Server(
                        "timed out waiting for scrcpy-server socket".into(),
                    ));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn connect_forward_first(host: &str, port: u16) -> Result<TcpStream> {
    let addr = format!("{host}:{port}");
    for _ in 0..100 {
        if let Ok(mut stream) = TcpStream::connect(&addr) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut dummy = [0u8; 1];
            if stream.read(&mut dummy).is_ok_and(|n| n == 1) {
                let _ = stream.set_read_timeout(None);
                return Ok(stream);
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(ScrcpyError::Server(
        "could not connect to scrcpy-server over adb forward".into(),
    ))
}

pub fn connect_direct(
    endpoint: &str,
    want_audio: bool,
    want_control: bool,
) -> Result<ConnectedStreams> {
    let video = TcpStream::connect(endpoint)?;
    let audio = if want_audio {
        Some(TcpStream::connect(endpoint)?)
    } else {
        None
    };
    let control = if want_control {
        let s = TcpStream::connect(endpoint)?;
        let _ = s.set_nodelay(true);
        Some(s)
    } else {
        None
    };
    Ok(ConnectedStreams {
        video: Some(video),
        audio,
        control,
        session: None,
    })
}

pub fn start_and_connect(
    cfg: &Config,
    serial: &str,
    resolved_codec: VideoCodecChoice,
    server_path: &Path,
    already_pushed: bool,
) -> Result<ConnectedStreams> {
    if !already_pushed {
        push_server(serial, server_path, cfg.verbose)?;
    }

    let scid = generate_scid();
    let socket_name = format!("scrcpy_{scid:08x}");
    let mut tunnel = if cfg.tunnel_host.is_some() {
        TunnelMode::Forward
    } else {
        cfg.tunnel
    };

    if tunnel == TunnelMode::Reverse {
        if let Err(err) = setup_reverse(serial, &socket_name, cfg.port) {
            if cfg.verbose {
                eprintln!("[adb] reverse failed ({err}), falling back to forward");
            }
            tunnel = TunnelMode::Forward;
        }
    }

    if tunnel == TunnelMode::Forward {
        setup_forward(serial, &socket_name, cfg.port)?;
    }

    let forward = tunnel == TunnelMode::Forward;
    let listener = if !forward {
        let l = TcpListener::bind(("127.0.0.1", cfg.port))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))?;
        let bound_port = l.local_addr()?.port();
        if bound_port != cfg.port {
            setup_reverse(serial, &socket_name, bound_port)?;
        }
        Some(l)
    } else {
        None
    };

    let server_args = build_server_args(cfg, resolved_codec, scid, forward)?;
    if cfg.verbose {
        eprintln!(
            "[adb] launching: adb -s {serial} shell {}",
            server_args.join(" ")
        );
    }

    let child = spawn_server(serial, &server_args)?;
    let mut session = ServerSession {
        serial: serial.to_string(),
        socket_name: socket_name.clone(),
        tunnel,
        tunnel_active: true,
        child,
    };

    let (video, audio, control) = if let Some(listener) = listener {
        let v = accept_with_timeout(&listener, Duration::from_secs(10))?;
        let a = if cfg.audio {
            Some(accept_with_timeout(&listener, Duration::from_secs(5))?)
        } else {
            None
        };
        let c = if cfg.control {
            let s = accept_with_timeout(&listener, Duration::from_secs(5))?;
            let _ = s.set_nodelay(true);
            Some(s)
        } else {
            None
        };
        session.video_socket_cleanup();
        (v, a, c)
    } else {
        let thost = cfg.tunnel_host.as_deref().unwrap_or("127.0.0.1");
        let tport = cfg.tunnel_port.unwrap_or(cfg.port);
        let addr = format!("{thost}:{tport}");
        let v = connect_forward_first(thost, tport)?;
        let a = if cfg.audio {
            Some(TcpStream::connect(&addr)?)
        } else {
            None
        };
        let c = if cfg.control {
            let s = TcpStream::connect(&addr)?;
            let _ = s.set_nodelay(true);
            Some(s)
        } else {
            None
        };
        session.remove_forward_port(cfg.port);
        (v, a, c)
    };

    Ok(ConnectedStreams {
        video: Some(video),
        audio,
        control,
        session: Some(session),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_validation_blocks_shell_meta() {
        assert!(validate_server_param("1280x720/160").is_ok());
        assert!(validate_server_param("profile=1").is_ok());
        assert!(validate_server_param("bad;rm").is_err());
        assert!(validate_server_param("$(id)").is_err());
        assert!(validate_server_param("a b").is_err());
    }

    #[test]
    fn wireless_helpers_and_encoder_parser() {
        assert_eq!(
            normalize_tcpip_endpoint("192.168.18.151"),
            ("192.168.18.151:5555".into(), false)
        );
        assert_eq!(
            normalize_tcpip_endpoint("+192.168.18.151:5556"),
            ("192.168.18.151:5556".into(), true)
        );
        assert!(is_tcpip_serial("192.168.18.151:5555"));
        assert!(!is_tcpip_serial("10DDB801G4000RA"));

        let sample_ip = "37: wlan0: <UP>\n    inet 192.168.18.151/24 brd 192.168.18.255";
        assert_eq!(
            extract_ipv4_from_ip_addr(sample_ip).as_deref(),
            Some("192.168.18.151")
        );
        let sample_route = "192.168.18.0/24 dev wlan0 proto kernel scope link src 192.168.18.151";
        assert_eq!(
            extract_ipv4_from_ip_route(sample_route).as_deref(),
            Some("192.168.18.151")
        );

        let enc = "[server] List of video encoders:\n    --video-codec=h264 --video-encoder=c2.mtk.avc.encoder (hw)\n    --video-codec=vp8 --video-encoder=c2.android.vp8.encoder (sw)\n";
        assert_eq!(parse_video_encoders(enc), vec!["h264", "vp8"]);
    }
}
