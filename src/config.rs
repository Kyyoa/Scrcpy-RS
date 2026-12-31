use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;

use crate::error::{Result, ScrcpyError};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SCRCPY_VERSION: &str = "5.2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodecChoice {
    Auto,
    H264,
    H265,
    Vp9,
    Vp8,
    Av1,
}

impl VideoCodecChoice {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "h264" => Ok(Self::H264),
            "h265" | "hevc" => Ok(Self::H265),
            "vp9" => Ok(Self::Vp9),
            "vp8" => Ok(Self::Vp8),
            "av1" => Ok(Self::Av1),
            _ => Err(ScrcpyError::Config(format!(
                "invalid codec '{s}' (expected auto|h264|h265|vp9|vp8|av1)"
            ))),
        }
    }

    pub fn as_server_name(self) -> &'static str {
        match self {
            Self::Auto | Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Vp9 => "vp9",
            Self::Vp8 => "vp8",
            Self::Av1 => "av1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwDecMode {
    Auto,
    Vaapi,
    Disabled,
}

impl HwDecMode {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "vaapi" => Ok(Self::Vaapi),
            "disabled" | "off" | "none" | "sw" => Ok(Self::Disabled),
            _ => Err(ScrcpyError::Config(format!(
                "invalid hwdec '{s}' (expected auto|vaapi|disabled)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelMode {
    Reverse,
    Forward,
}

impl TunnelMode {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "reverse" => Ok(Self::Reverse),
            "forward" => Ok(Self::Forward),
            _ => Err(ScrcpyError::Config(format!(
                "invalid tunnel '{s}' (expected reverse|forward)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceSelect {
    Any,
    Usb,
    TcpIp,
}

#[derive(Debug, Clone)]
pub enum Action {
    Run,
    Help,
    Version,
    ListDevices,
    ListMdns,
    ListEncoders,
    Pair { endpoint: String, code: String },
    FetchServer,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub action: Action,
    pub serial: Option<String>,
    pub device_select: DeviceSelect,
    /// `None`: disabled; `Some(None)`: auto-switch USB device to TCP/IP;
    /// `Some(Some(ep))`: connect to explicit IP[:PORT] (leading `+` forces reconnect).
    pub tcpip: Option<Option<String>>,
    pub server_path: Option<PathBuf>,
    pub codec: VideoCodecChoice,
    pub video_encoder: Option<String>,
    pub hwdec: HwDecMode,
    pub tunnel: TunnelMode,
    pub tunnel_host: Option<String>,
    pub tunnel_port: Option<u16>,
    pub max_size: u16,
    pub bit_rate: u32,
    pub max_fps: u32,
    pub audio: bool,
    pub control: bool,
    pub clipboard_autosync: bool,
    pub stay_awake: bool,
    pub show_touches: bool,
    pub turn_screen_off: bool,
    pub power_on: bool,
    pub power_off_on_close: bool,
    pub cleanup: bool,
    pub no_window: bool,
    pub crop: Option<String>,
    pub new_display: Option<String>,
    pub vd_desktop_mode: bool,
    pub vd_name: Option<String>,
    pub start_app: Option<String>,
    pub display_id: Option<u32>,
    pub orientation: Option<String>,
    pub record_path: Option<PathBuf>,
    pub title: Option<String>,
    pub port: u16,
    pub host_override: Option<String>,
    pub no_adb: bool,
    pub verbose: bool,
    pub show_fps_title: bool,
    pub max_frames: Option<u64>,
    pub video_codec_options: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            action: Action::Run,
            serial: env::var("ANDROID_SERIAL").ok().filter(|s| !s.is_empty()),
            device_select: DeviceSelect::Any,
            tcpip: None,
            server_path: env::var("SCRCPY_SERVER_PATH")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            codec: VideoCodecChoice::Auto,
            video_encoder: None,
            hwdec: HwDecMode::Auto,
            tunnel: TunnelMode::Reverse,
            tunnel_host: None,
            tunnel_port: None,
            max_size: 1280,
            bit_rate: 4_000_000,
            max_fps: 60,
            audio: false,
            control: true,
            clipboard_autosync: true,
            stay_awake: false,
            show_touches: false,
            turn_screen_off: false,
            power_on: true,
            power_off_on_close: false,
            cleanup: true,
            no_window: false,
            crop: None,
            new_display: None,
            vd_desktop_mode: false,
            vd_name: None,
            start_app: None,
            display_id: None,
            orientation: None,
            record_path: None,
            title: None,
            port: 27183,
            host_override: None,
            no_adb: false,
            verbose: false,
            show_fps_title: true,
            max_frames: None,
            video_codec_options: None,
        }
    }
}

pub fn config_file_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("scrcpy-rs").join("config.ini"))
}

pub fn parse_bit_rate(s: &str) -> Result<u32> {
    let t = s.trim();
    if t.is_empty() {
        return Err(ScrcpyError::Config("empty bit-rate".into()));
    }
    let (num, mult) = match t.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&t[..t.len() - 1], 1_000u64),
        Some(b'm' | b'M') => (&t[..t.len() - 1], 1_000_000u64),
        _ => (t, 1u64),
    };
    let val: u64 = num
        .parse()
        .map_err(|_| ScrcpyError::Config(format!("invalid bit-rate '{s}'")))?;
    let total = val
        .checked_mul(mult)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| ScrcpyError::Config(format!("bit-rate out of range '{s}'")))?;
    if total == 0 {
        return Err(ScrcpyError::Config("bit-rate must be > 0".into()));
    }
    Ok(total)
}

fn parse_ini(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[')
        {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    map
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl Config {
    pub fn apply_ini_file(&mut self) -> Result<()> {
        let Some(path) = config_file_path() else {
            return Ok(());
        };
        let Ok(content) = fs::read_to_string(&path) else {
            return Ok(());
        };
        for (k, v) in parse_ini(&content) {
            match k.as_str() {
                "codec" => self.codec = VideoCodecChoice::parse(&v)?,
                "hwdec" => self.hwdec = HwDecMode::parse(&v)?,
                "tunnel" => self.tunnel = TunnelMode::parse(&v)?,
                "max_size" => {
                    self.max_size = v
                        .parse()
                        .map_err(|_| ScrcpyError::Config(format!("bad max_size '{v}'")))?
                }
                "bit_rate" => self.bit_rate = parse_bit_rate(&v)?,
                "max_fps" => {
                    self.max_fps = v
                        .parse()
                        .map_err(|_| ScrcpyError::Config(format!("bad max_fps '{v}'")))?
                }
                "audio" => {
                    if let Some(b) = parse_bool(&v) {
                        self.audio = b;
                    }
                }
                "stay_awake" => {
                    if let Some(b) = parse_bool(&v) {
                        self.stay_awake = b;
                    }
                }
                "show_touches" => {
                    if let Some(b) = parse_bool(&v) {
                        self.show_touches = b;
                    }
                }
                "turn_screen_off" => {
                    if let Some(b) = parse_bool(&v) {
                        self.turn_screen_off = b;
                    }
                }
                "clipboard_autosync" => {
                    if let Some(b) = parse_bool(&v) {
                        self.clipboard_autosync = b;
                    }
                }
                "show_fps_title" => {
                    if let Some(b) = parse_bool(&v) {
                        self.show_fps_title = b;
                    }
                }
                "server_path" if !v.is_empty() => self.server_path = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut cfg = Self::default();
        cfg.apply_ini_file()?;
        let mut args_vec: Vec<String> = args.into_iter().collect();
        if !args_vec.is_empty() {
            args_vec.remove(0);
        }
        let mut idx = 0usize;

        while idx < args_vec.len() {
            let arg = args_vec[idx].clone();
            idx += 1;
            if let Some((flag, val)) = split_long_eq(&arg) {
                cfg.apply_value_flag(flag, val)?;
                continue;
            }
            match arg.as_str() {
                "-h" | "--help" => {
                    cfg.action = Action::Help;
                    return Ok(cfg);
                }
                "-V" | "--version" => {
                    cfg.action = Action::Version;
                    return Ok(cfg);
                }
                "--list-devices" => {
                    cfg.action = Action::ListDevices;
                    return Ok(cfg);
                }
                "--mdns" => {
                    cfg.action = Action::ListMdns;
                    return Ok(cfg);
                }
                "--list-encoders" => {
                    cfg.action = Action::ListEncoders;
                    return Ok(cfg);
                }
                "--pair" => {
                    let endpoint = next_slice_val(&args_vec, &mut idx, "--pair")?;
                    let code = next_slice_val(&args_vec, &mut idx, "--pair <code>")?;
                    cfg.action = Action::Pair { endpoint, code };
                    return Ok(cfg);
                }
                "--fetch-server" => {
                    cfg.action = Action::FetchServer;
                    return Ok(cfg);
                }
                "-d" | "--select-usb" => cfg.device_select = DeviceSelect::Usb,
                "-e" | "--select-tcpip" => cfg.device_select = DeviceSelect::TcpIp,
                "--tcpip" => {
                    if let Some(next) = args_vec.get(idx)
                        && !next.starts_with('-')
                    {
                        cfg.tcpip = Some(Some(next.clone()));
                        idx += 1;
                    } else {
                        cfg.tcpip = Some(None);
                    }
                }
                "-v" | "--verbose" => cfg.verbose = true,
                "--audio" => cfg.audio = true,
                "--no-audio" => cfg.audio = false,
                "-n" | "--no-control" => cfg.control = false,
                "--no-clipboard" => cfg.clipboard_autosync = false,
                "--no-cleanup" => cfg.cleanup = false,
                "-w" | "--stay-awake" => cfg.stay_awake = true,
                "-t" | "--show-touches" => cfg.show_touches = true,
                "-S" | "--turn-screen-off" => cfg.turn_screen_off = true,
                "--no-power-on" => cfg.power_on = false,
                "--power-off-on-close" => cfg.power_off_on_close = true,
                "--no-window" => cfg.no_window = true,
                "--vd-desktop-mode" => cfg.vd_desktop_mode = true,
                "--force-adb-forward" => cfg.tunnel = TunnelMode::Forward,
                "--no-adb" => cfg.no_adb = true,
                "--no-fps-title" => cfg.show_fps_title = false,
                "-s" | "--serial" => {
                    cfg.apply_value_flag("--serial", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--server-path" => cfg.apply_value_flag(
                    "--server-path",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "--codec" | "--video-codec" => {
                    cfg.apply_value_flag("--codec", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--video-encoder" => cfg.apply_value_flag(
                    "--video-encoder",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "--hwdec" => {
                    cfg.apply_value_flag("--hwdec", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--tunnel" => {
                    cfg.apply_value_flag("--tunnel", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--tunnel-host" => cfg.apply_value_flag(
                    "--tunnel-host",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "--tunnel-port" => cfg.apply_value_flag(
                    "--tunnel-port",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "-m" | "--max-size" => cfg
                    .apply_value_flag("--max-size", &next_slice_val(&args_vec, &mut idx, &arg)?)?,
                "-b" | "--bit-rate" | "--video-bit-rate" => cfg
                    .apply_value_flag("--bit-rate", &next_slice_val(&args_vec, &mut idx, &arg)?)?,
                "--max-fps" => {
                    cfg.apply_value_flag("--max-fps", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--crop" => {
                    cfg.apply_value_flag("--crop", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--new-display" => cfg.apply_value_flag(
                    "--new-display",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "--vd-name" => {
                    cfg.apply_value_flag("--vd-name", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--start-app" => cfg.apply_value_flag(
                    "--start-app",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "--display-id" => cfg.apply_value_flag(
                    "--display-id",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "--capture-orientation" | "--orientation" => cfg.apply_value_flag(
                    "--orientation",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "-r" | "--record" => {
                    cfg.apply_value_flag("--record", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--title" | "--window-title" => {
                    cfg.apply_value_flag("--title", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--port" => {
                    cfg.apply_value_flag("--port", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--connect" => {
                    cfg.apply_value_flag("--connect", &next_slice_val(&args_vec, &mut idx, &arg)?)?
                }
                "--max-frames" => cfg.apply_value_flag(
                    "--max-frames",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                "--video-codec-options" => cfg.apply_value_flag(
                    "--video-codec-options",
                    &next_slice_val(&args_vec, &mut idx, &arg)?,
                )?,
                other if other.starts_with("-m") && other.len() > 2 => {
                    cfg.apply_value_flag("--max-size", &other[2..])?;
                }
                other if other.starts_with("-b") && other.len() > 2 => {
                    cfg.apply_value_flag("--bit-rate", &other[2..])?;
                }
                other => {
                    return Err(ScrcpyError::Config(format!("unknown argument: {other}")));
                }
            }
        }
        Ok(cfg)
    }

    fn apply_value_flag(&mut self, flag: &str, val: &str) -> Result<()> {
        match flag {
            "--serial" => self.serial = Some(val.to_string()),
            "--tcpip" => {
                if val.is_empty() {
                    self.tcpip = Some(None);
                } else {
                    self.tcpip = Some(Some(val.to_string()));
                }
            }
            "--server-path" => self.server_path = Some(PathBuf::from(val)),
            "--codec" | "--video-codec" => self.codec = VideoCodecChoice::parse(val)?,
            "--video-encoder" => self.video_encoder = Some(val.to_string()),
            "--hwdec" => self.hwdec = HwDecMode::parse(val)?,
            "--tunnel" => self.tunnel = TunnelMode::parse(val)?,
            "--tunnel-host" => self.tunnel_host = Some(val.to_string()),
            "--tunnel-port" => {
                self.tunnel_port = Some(
                    val.parse()
                        .map_err(|_| ScrcpyError::Config(format!("invalid tunnel-port '{val}'")))?,
                )
            }
            "--max-size" => {
                self.max_size = val
                    .parse()
                    .map_err(|_| ScrcpyError::Config(format!("invalid max-size '{val}'")))?
            }
            "--bit-rate" | "--video-bit-rate" => self.bit_rate = parse_bit_rate(val)?,
            "--max-fps" => {
                self.max_fps = val
                    .parse()
                    .map_err(|_| ScrcpyError::Config(format!("invalid max-fps '{val}'")))?
            }
            "--crop" => self.crop = Some(val.to_string()),
            "--new-display" => self.new_display = Some(val.to_string()),
            "--vd-name" => self.vd_name = Some(val.to_string()),
            "--start-app" => self.start_app = Some(val.to_string()),
            "--display-id" => {
                self.display_id = Some(
                    val.parse()
                        .map_err(|_| ScrcpyError::Config(format!("invalid display-id '{val}'")))?,
                )
            }
            "--orientation" | "--capture-orientation" => self.orientation = Some(val.to_string()),
            "--record" => self.record_path = Some(PathBuf::from(val)),
            "--title" | "--window-title" => self.title = Some(val.to_string()),
            "--port" => {
                self.port = val
                    .parse()
                    .map_err(|_| ScrcpyError::Config(format!("invalid port '{val}'")))?
            }
            "--connect" => self.host_override = Some(val.to_string()),
            "--max-frames" => {
                self.max_frames = Some(
                    val.parse()
                        .map_err(|_| ScrcpyError::Config(format!("invalid max-frames '{val}'")))?,
                )
            }
            "--video-codec-options" => self.video_codec_options = Some(val.to_string()),
            _ => return Err(ScrcpyError::Config(format!("unknown flag: {flag}"))),
        }
        Ok(())
    }
}

fn split_long_eq(arg: &str) -> Option<(&str, &str)> {
    if arg.starts_with("--") {
        arg.split_once('=')
    } else {
        None
    }
}

fn next_slice_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String> {
    let val = args
        .get(*idx)
        .ok_or_else(|| ScrcpyError::Config(format!("flag {flag} requires a value")))?
        .clone();
    *idx += 1;
    Ok(val)
}

pub fn help_text() -> &'static str {
    concat!(
        "Scrcpy-RS v",
        env!("CARGO_PKG_VERSION"),
        " by Kyyoa — minimal pure-Rust client for scrcpy v5.2\n",
        "\n",
        "USAGE:\n",
        "  scrcpy-rs [OPTIONS]\n",
        "\n",
        "DEVICE & WIRELESS:\n",
        "  -s, --serial <ID>          Target ADB device serial\n",
        "  -d, --select-usb           Select the single USB-connected device\n",
        "  -e, --select-tcpip         Select the single Wi-Fi / TCP/IP device\n",
        "      --tcpip [+<IP[:PORT]>] Auto-switch USB->Wi-Fi (no arg) or connect IP (default :5555)\n",
        "      --pair <IP:PORT> <PIN> Pair Android 11+ Wireless Debugging (no cable)\n",
        "      --mdns                 List discovered wireless ADB mDNS services\n",
        "      --list-devices         List connected ADB devices and exit\n",
        "      --list-encoders        List video/audio encoders on device and exit\n",
        "      --fetch-server         Download & verify scrcpy-server-v5.2 and exit\n",
        "      --server-path <PATH>   Use a local scrcpy-server-v5.2 binary\n",
        "      --tunnel <mode>        reverse (default) | forward\n",
        "      --force-adb-forward    Shorthand for --tunnel forward\n",
        "      --tunnel-host <HOST>   Remote ADB tunnel host (SSH / Tailscale / remote adb)\n",
        "      --tunnel-port <PORT>   Override remote tunnel port\n",
        "      --port <PORT>          Local TCP tunnel port (default: 27183)\n",
        "      --no-cleanup           Keep scrcpy-server.jar on device after exit\n",
        "\n",
        "VIDEO & PERFORMANCE:\n",
        "      --codec <name>         auto (probe device+VA-API) | vp9 | vp8 | h264 | h265 | av1\n",
        "      --video-encoder <NAME> Force specific Android MediaCodec encoder\n",
        "      --hwdec <mode>         auto (default) | vaapi | disabled\n",
        "  -m, --max-size <PX>        Max video dimension (default: 1280, 0 = native)\n",
        "  -b, --bit-rate <RATE>      Video bit rate, e.g. 4M or 8000K (default: 4M)\n",
        "      --max-fps <FPS>        Max frame rate (default: 60)\n",
        "      --crop <W:H:X:Y>       Crop screen on device before encoding\n",
        "      --orientation <VAL>    Device capture orientation (0|90|180|270|@90)\n",
        "      --display-id <ID>      Mirror a specific Android display ID\n",
        "      --new-display <SPEC>   Create virtual display (e.g. 1280x720/160)\n",
        "      --vd-desktop-mode      Enable desktop mode on virtual display (v5.2)\n",
        "      --vd-name <NAME>       Custom virtual display name (v5.2)\n",
        "      --start-app <PKG>      Launch Android app on start\n",
        "      --video-codec-options  Extra MediaCodec options string\n",
        "  -r, --record <FILE>        Save raw stream to file (ivf/h264/mkv)\n",
        "\n",
        "AUDIO & CONTROL:\n",
        "      --audio                Forward raw 48kHz stereo PCM via PipeWire (pw-cat)\n",
        "  -n, --no-control           View-only mode\n",
        "      --no-clipboard         Disable clipboard auto-sync\n",
        "  -w, --stay-awake           Keep device awake while plugged in\n",
        "  -t, --show-touches         Show taps on device\n",
        "  -S, --turn-screen-off      Turn physical screen off on connect\n",
        "      --no-power-on          Do not wake device on start\n",
        "      --power-off-on-close   Turn device screen off when closing\n",
        "\n",
        "WINDOW & MISC:\n",
        "      --title <TEXT>         Custom window title\n",
        "      --no-fps-title         Do not append live FPS to title\n",
        "      --no-window            Headless mode (demux/decode/record only)\n",
        "      --no-adb               Connect directly to --connect HOST:PORT (testing)\n",
        "      --connect <HOST:PORT>  Direct socket endpoint when --no-adb is set\n",
        "      --max-frames <N>       Exit cleanly after N decoded video frames\n",
        "  -v, --verbose              Verbose debug logs\n",
        "  -h, --help                 Show this help\n",
        "  -V, --version              Show version\n",
        "\n",
        "SHORTCUTS (inside Wayland window):\n",
        "  Right-click                Back / Wake screen\n",
        "  Middle-click               Home\n",
        "  Alt+f                      Toggle fullscreen\n",
        "  Alt+r                      Rotate device\n",
        "  Alt+h / Alt+b / Alt+s      Home / Back / Recents\n",
        "  Alt+p                      Power button\n",
        "  Alt+o / Alt+Shift+o        Screen off / Screen on\n",
        "  Alt+n                      Expand notifications\n",
        "  Alt+Up / Alt+Down          Volume up / down\n",
        "  Alt+v / Ctrl+v             Paste laptop clipboard to device\n",
        "  Alt+c / Ctrl+c             Copy from device to laptop clipboard\n",
        "  Alt+i                      Toggle live FPS in window title\n",
        "  Alt+q                      Quit\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bitrates() {
        assert_eq!(parse_bit_rate("4M").unwrap(), 4_000_000);
        assert_eq!(parse_bit_rate("512k").unwrap(), 512_000);
        assert_eq!(parse_bit_rate("2500000").unwrap(), 2_500_000);
        assert!(parse_bit_rate("0").is_err());
        assert!(parse_bit_rate("abc").is_err());
    }

    #[test]
    fn parse_cli_flags_and_shorthands() {
        let cfg = Config::from_args([
            "scrcpy-rs".into(),
            "-m1024".into(),
            "-b2M".into(),
            "--codec=vp9".into(),
            "--hwdec".into(),
            "vaapi".into(),
            "--audio".into(),
            "--vd-desktop-mode".into(),
        ])
        .unwrap();
        assert_eq!(cfg.max_size, 1024);
        assert_eq!(cfg.bit_rate, 2_000_000);
        assert_eq!(cfg.codec, VideoCodecChoice::Vp9);
        assert_eq!(cfg.hwdec, HwDecMode::Vaapi);
        assert!(cfg.audio);
        assert!(cfg.vd_desktop_mode);

        let tcp_auto = Config::from_args(["scrcpy-rs".into(), "--tcpip".into(), "-m1024".into()])
            .unwrap();
        assert_eq!(tcp_auto.tcpip, Some(None));
        assert_eq!(tcp_auto.max_size, 1024);

        let tcp_force = Config::from_args([
            "scrcpy-rs".into(),
            "--tcpip=+192.168.18.151".into(),
            "-e".into(),
        ])
        .unwrap();
        assert_eq!(tcp_force.tcpip, Some(Some("+192.168.18.151".into())));
        assert_eq!(tcp_force.device_select, DeviceSelect::TcpIp);
    }
}
