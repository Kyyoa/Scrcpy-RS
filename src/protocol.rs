//! Byte-exact scrcpy v5.2 wire protocol implementation.
//! Derived from Genymobile/scrcpy v5.2 (`Streamer.java`, `demuxer.c`,
//! `control_msg.c`, `ControlMessageReader.java`, `DeviceMessageWriter.java`).

use std::io::{self, Read, Write};

use crate::error::{Result, ScrcpyError};

pub const DEVICE_NAME_FIELD_LEN: usize = 64;
pub const PACKET_HEADER_SIZE: usize = 12;
pub const MAX_PACKET_SIZE: usize = 64 * 1024 * 1024;

pub const PACKET_FLAG_SESSION: u64 = 1 << 63;
pub const PACKET_FLAG_CONFIG: u64 = 1 << 62;
pub const PACKET_FLAG_KEY_FRAME: u64 = 1 << 61;
pub const PACKET_PTS_MASK: u64 = PACKET_FLAG_KEY_FRAME - 1;

pub const CONTROL_MSG_MAX_SIZE: usize = 1 << 18;
pub const INJECT_TEXT_MAX_LEN: usize = 300;
pub const CLIPBOARD_TEXT_MAX_LEN: usize = CONTROL_MSG_MAX_SIZE - 14;
pub const POINTER_ID_MOUSE: u64 = u64::MAX;

pub const CODEC_ID_H264: u32 = 0x6832_3634;
pub const CODEC_ID_H265: u32 = 0x6832_3635;
pub const CODEC_ID_AV1: u32 = 0x0061_7631;
pub const CODEC_ID_VP8: u32 = 0x0076_7038;
pub const CODEC_ID_VP9: u32 = 0x0076_7039;
pub const CODEC_ID_OPUS: u32 = 0x6f70_7573;
pub const CODEC_ID_AAC: u32 = 0x0061_6163;
pub const CODEC_ID_FLAC: u32 = 0x666c_6163;
pub const CODEC_ID_RAW: u32 = 0x0072_6177;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamCodec {
    H264,
    H265,
    Av1,
    Vp8,
    Vp9,
    Opus,
    Aac,
    Flac,
    Raw,
}

impl StreamCodec {
    pub fn from_wire_id(id: u32) -> Result<Option<Self>> {
        match id {
            0 => Ok(None),
            1 => Err(ScrcpyError::Protocol(
                "device reported stream configuration error (codec id 1)".into(),
            )),
            CODEC_ID_H264 => Ok(Some(Self::H264)),
            CODEC_ID_H265 => Ok(Some(Self::H265)),
            CODEC_ID_AV1 => Ok(Some(Self::Av1)),
            CODEC_ID_VP8 => Ok(Some(Self::Vp8)),
            CODEC_ID_VP9 => Ok(Some(Self::Vp9)),
            CODEC_ID_OPUS => Ok(Some(Self::Opus)),
            CODEC_ID_AAC => Ok(Some(Self::Aac)),
            CODEC_ID_FLAC => Ok(Some(Self::Flac)),
            CODEC_ID_RAW => Ok(Some(Self::Raw)),
            other => Err(ScrcpyError::Protocol(format!(
                "unknown codec id: 0x{other:08x}"
            ))),
        }
    }

    pub fn is_annex_b(self) -> bool {
        matches!(self, Self::H264 | Self::H265)
    }

    pub fn ivf_fourcc(self) -> Option<[u8; 4]> {
        match self {
            Self::Vp8 => Some(*b"VP80"),
            Self::Vp9 => Some(*b"VP90"),
            Self::Av1 => Some(*b"AV01"),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Av1 => "av1",
            Self::Vp8 => "vp8",
            Self::Vp9 => "vp9",
            Self::Opus => "opus",
            Self::Aac => "aac",
            Self::Flac => "flac",
            Self::Raw => "raw",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionMeta {
    pub width: u32,
    pub height: u32,
    pub client_resized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamFrame {
    Session(SessionMeta),
    Packet {
        pts: u64,
        config: bool,
        key_frame: bool,
        data: Vec<u8>,
    },
}

pub fn read_device_name(reader: &mut impl Read) -> Result<String> {
    let mut buf = [0u8; DEVICE_NAME_FIELD_LEN];
    reader.read_exact(&mut buf)?;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    Ok(if s.is_empty() { "Android".into() } else { s })
}

pub fn read_codec_id(reader: &mut impl Read) -> Result<Option<StreamCodec>> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf)?;
    StreamCodec::from_wire_id(u32::from_be_bytes(buf))
}

pub fn parse_packet_header(header: [u8; PACKET_HEADER_SIZE]) -> ParsedHeader {
    let pts_flags = u64::from_be_bytes([
        header[0], header[1], header[2], header[3], header[4], header[5], header[6], header[7],
    ]);
    if (pts_flags & PACKET_FLAG_SESSION) != 0 {
        let width = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        let height = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let client_resized = (header[3] & 1) != 0;
        ParsedHeader::Session(SessionMeta {
            width,
            height,
            client_resized,
        })
    } else {
        let len = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let config = (pts_flags & PACKET_FLAG_CONFIG) != 0;
        let key_frame = (pts_flags & PACKET_FLAG_KEY_FRAME) != 0;
        let pts = if config { 0 } else { pts_flags & PACKET_PTS_MASK };
        ParsedHeader::Packet {
            pts,
            config,
            key_frame,
            len,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedHeader {
    Session(SessionMeta),
    Packet {
        pts: u64,
        config: bool,
        key_frame: bool,
        len: u32,
    },
}

pub fn read_stream_frame(reader: &mut impl Read) -> Result<Option<StreamFrame>> {
    let mut header = [0u8; PACKET_HEADER_SIZE];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    match parse_packet_header(header) {
        ParsedHeader::Session(meta) => {
            if meta.width == 0 || meta.height == 0 {
                return Err(ScrcpyError::Protocol(format!(
                    "invalid session video size: {}x{}",
                    meta.width, meta.height
                )));
            }
            Ok(Some(StreamFrame::Session(meta)))
        }
        ParsedHeader::Packet {
            pts,
            config,
            key_frame,
            len,
        } => {
            let size = len as usize;
            if size == 0 || size > MAX_PACKET_SIZE {
                return Err(ScrcpyError::Protocol(format!(
                    "invalid packet length: {size}"
                )));
            }
            let mut data = vec![0u8; size];
            reader.read_exact(&mut data)?;
            Ok(Some(StreamFrame::Packet {
                pts,
                config,
                key_frame,
                data,
            }))
        }
    }
}

/// Matches scrcpy v5.2 `sc_packet_merger` for H.264 / H.265 Annex-B streams:
/// prepends the latest SPS/PPS config packet before the first media packet and
/// before every key frame.
#[derive(Default)]
pub struct PacketMerger {
    config: Option<Vec<u8>>,
    sent_initial_config: bool,
}

impl PacketMerger {
    pub fn process(&mut self, config: bool, key_frame: bool, payload: Vec<u8>) -> Option<Vec<u8>> {
        if config {
            self.config = Some(payload);
            self.sent_initial_config = false;
            return None;
        }
        if let Some(cfg) = &self.config
            && (key_frame || !self.sent_initial_config)
        {
            self.sent_initial_config = true;
            let mut merged = Vec::with_capacity(cfg.len() + payload.len());
            merged.extend_from_slice(cfg);
            merged.extend_from_slice(&payload);
            return Some(merged);
        }
        Some(payload)
    }
}

pub fn write_ivf_header(
    writer: &mut impl Write,
    fourcc: [u8; 4],
    width: u16,
    height: u16,
    fps: u32,
) -> io::Result<()> {
    let mut hdr = [0u8; 32];
    hdr[0..4].copy_from_slice(b"DKIF");
    hdr[4..6].copy_from_slice(&0u16.to_le_bytes()); // version
    hdr[6..8].copy_from_slice(&32u16.to_le_bytes()); // header length
    hdr[8..12].copy_from_slice(&fourcc);
    hdr[12..14].copy_from_slice(&width.to_le_bytes());
    hdr[14..16].copy_from_slice(&height.to_le_bytes());
    hdr[16..20].copy_from_slice(&fps.max(1).to_le_bytes()); // timebase den
    hdr[20..24].copy_from_slice(&1u32.to_le_bytes()); // timebase num
    hdr[24..28].copy_from_slice(&0u32.to_le_bytes()); // frame count (unknown stream)
    hdr[28..32].copy_from_slice(&0u32.to_le_bytes()); // unused
    writer.write_all(&hdr)
}

pub fn write_ivf_frame(writer: &mut impl Write, frame_idx: u64, data: &[u8]) -> io::Result<()> {
    let mut hdr = [0u8; 12];
    let size = u32::try_from(data.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "IVF frame exceeds u32 length")
    })?;
    hdr[0..4].copy_from_slice(&size.to_le_bytes());
    hdr[4..12].copy_from_slice(&frame_idx.to_le_bytes());
    writer.write_all(&hdr)?;
    writer.write_all(data)
}

// Android input constants (from app/src/android/input.h)
pub const AKEY_EVENT_ACTION_DOWN: u8 = 0;
pub const AKEY_EVENT_ACTION_UP: u8 = 1;

pub const AMOTION_EVENT_ACTION_DOWN: u8 = 0;
pub const AMOTION_EVENT_ACTION_UP: u8 = 1;
pub const AMOTION_EVENT_ACTION_MOVE: u8 = 2;
pub const AMOTION_EVENT_ACTION_HOVER_MOVE: u8 = 7;

pub const AMOTION_EVENT_BUTTON_PRIMARY: u32 = 1 << 0;
pub const AMOTION_EVENT_BUTTON_SECONDARY: u32 = 1 << 1;
pub const AMOTION_EVENT_BUTTON_TERTIARY: u32 = 1 << 2;

pub const COPY_KEY_COPY: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
    pub screen_width: u16,
    pub screen_height: u16,
}

impl Position {
    fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.x.to_be_bytes());
        out.extend_from_slice(&self.y.to_be_bytes());
        out.extend_from_slice(&self.screen_width.to_be_bytes());
        out.extend_from_slice(&self.screen_height.to_be_bytes());
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlMessage {
    InjectKeycode {
        action: u8,
        keycode: u32,
        repeat: u32,
        metastate: u32,
    },
    InjectText(String),
    InjectTouchEvent {
        action: u8,
        pointer_id: u64,
        position: Position,
        pressure: f32,
        action_button: u32,
        buttons: u32,
    },
    InjectScrollEvent {
        position: Position,
        hscroll: f32,
        vscroll: f32,
        buttons: u32,
    },
    BackOrScreenOn {
        action: u8,
    },
    ExpandNotificationPanel,
    ExpandSettingsPanel,
    CollapsePanels,
    GetClipboard {
        copy_key: u8,
    },
    SetClipboard {
        sequence: u64,
        paste: bool,
        text: String,
    },
    SetDisplayPower {
        on: bool,
    },
    RotateDevice,
    ResetVideo,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "scrcpy v5.2 wire type reserved for virtual display resize")
    )]
    ResizeDisplay {
        width: u16,
        height: u16,
    },
}

pub fn float_to_u16fp(f: f32) -> u16 {
    let clamped = f.clamp(0.0, 1.0);
    let u = (clamped * 65536.0) as u32;
    u.min(u16::MAX as u32) as u16
}

pub fn float_to_i16fp(f: f32) -> i16 {
    let clamped = f.clamp(-1.0, 1.0);
    let i = (clamped * 32768.0) as i32;
    i.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

pub fn utf8_truncate_len(s: &str, max_bytes: usize) -> usize {
    if s.len() <= max_bytes {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

impl ControlMessage {
    pub fn serialize(&self, out: &mut Vec<u8>) {
        out.clear();
        match self {
            Self::InjectKeycode {
                action,
                keycode,
                repeat,
                metastate,
            } => {
                out.push(0);
                out.push(*action);
                out.extend_from_slice(&keycode.to_be_bytes());
                out.extend_from_slice(&repeat.to_be_bytes());
                out.extend_from_slice(&metastate.to_be_bytes());
            }
            Self::InjectText(text) => {
                let len = utf8_truncate_len(text, INJECT_TEXT_MAX_LEN);
                out.push(1);
                out.extend_from_slice(&(len as u32).to_be_bytes());
                out.extend_from_slice(&text.as_bytes()[..len]);
            }
            Self::InjectTouchEvent {
                action,
                pointer_id,
                position,
                pressure,
                action_button,
                buttons,
            } => {
                out.push(2);
                out.push(*action);
                out.extend_from_slice(&pointer_id.to_be_bytes());
                position.write_to(out);
                out.extend_from_slice(&float_to_u16fp(*pressure).to_be_bytes());
                out.extend_from_slice(&action_button.to_be_bytes());
                out.extend_from_slice(&buttons.to_be_bytes());
            }
            Self::InjectScrollEvent {
                position,
                hscroll,
                vscroll,
                buttons,
            } => {
                out.push(3);
                position.write_to(out);
                let h = float_to_i16fp((*hscroll / 16.0).clamp(-1.0, 1.0));
                let v = float_to_i16fp((*vscroll / 16.0).clamp(-1.0, 1.0));
                out.extend_from_slice(&(h as u16).to_be_bytes());
                out.extend_from_slice(&(v as u16).to_be_bytes());
                out.extend_from_slice(&buttons.to_be_bytes());
            }
            Self::BackOrScreenOn { action } => {
                out.push(4);
                out.push(*action);
            }
            Self::ExpandNotificationPanel => out.push(5),
            Self::ExpandSettingsPanel => out.push(6),
            Self::CollapsePanels => out.push(7),
            Self::GetClipboard { copy_key } => {
                out.push(8);
                out.push(*copy_key);
            }
            Self::SetClipboard {
                sequence,
                paste,
                text,
            } => {
                let len = utf8_truncate_len(text, CLIPBOARD_TEXT_MAX_LEN);
                out.push(9);
                out.extend_from_slice(&sequence.to_be_bytes());
                out.push(u8::from(*paste));
                out.extend_from_slice(&(len as u32).to_be_bytes());
                out.extend_from_slice(&text.as_bytes()[..len]);
            }
            Self::SetDisplayPower { on } => {
                out.push(10);
                out.push(u8::from(*on));
            }
            Self::RotateDevice => out.push(11),
            Self::ResetVideo => out.push(17),
            Self::ResizeDisplay { width, height } => {
                out.push(21);
                out.extend_from_slice(&width.to_be_bytes());
                out.extend_from_slice(&height.to_be_bytes());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceMessage {
    Clipboard(String),
    AckClipboard(u64),
    UhidOutput { id: u16, data: Vec<u8> },
}

pub fn read_device_message(reader: &mut impl Read) -> Result<Option<DeviceMessage>> {
    let mut ty = [0u8; 1];
    match reader.read_exact(&mut ty) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    match ty[0] {
        0 => {
            let mut len_buf = [0u8; 4];
            reader.read_exact(&mut len_buf)?;
            let len = u32::from_be_bytes(len_buf) as usize;
            if len > CONTROL_MSG_MAX_SIZE {
                return Err(ScrcpyError::Protocol(format!(
                    "clipboard payload too large: {len}"
                )));
            }
            let mut data = vec![0u8; len];
            reader.read_exact(&mut data)?;
            Ok(Some(DeviceMessage::Clipboard(
                String::from_utf8_lossy(&data).into_owned(),
            )))
        }
        1 => {
            let mut seq_buf = [0u8; 8];
            reader.read_exact(&mut seq_buf)?;
            Ok(Some(DeviceMessage::AckClipboard(u64::from_be_bytes(
                seq_buf,
            ))))
        }
        2 => {
            let mut meta = [0u8; 4];
            reader.read_exact(&mut meta)?;
            let id = u16::from_be_bytes([meta[0], meta[1]]);
            let size = u16::from_be_bytes([meta[2], meta[3]]) as usize;
            let mut data = vec![0u8; size];
            reader.read_exact(&mut data)?;
            Ok(Some(DeviceMessage::UhidOutput { id, data }))
        }
        other => Err(ScrcpyError::Protocol(format!(
            "unknown device message type: {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn session_and_packet_headers_match_v52() {
        let mut s_hdr = [0u8; 12];
        s_hdr[0] = 0x80;
        s_hdr[3] = 0x01; // client_resized
        s_hdr[4..8].copy_from_slice(&1080u32.to_be_bytes());
        s_hdr[8..12].copy_from_slice(&2400u32.to_be_bytes());
        assert_eq!(
            parse_packet_header(s_hdr),
            ParsedHeader::Session(SessionMeta {
                width: 1080,
                height: 2400,
                client_resized: true,
            })
        );

        let pts_flags = PACKET_FLAG_KEY_FRAME | 123_456u64;
        let mut p_hdr = [0u8; 12];
        p_hdr[0..8].copy_from_slice(&pts_flags.to_be_bytes());
        p_hdr[8..12].copy_from_slice(&512u32.to_be_bytes());
        assert_eq!(
            parse_packet_header(p_hdr),
            ParsedHeader::Packet {
                pts: 123_456,
                config: false,
                key_frame: true,
                len: 512,
            }
        );

        let mut c_hdr = [0u8; 12];
        c_hdr[0..8].copy_from_slice(&PACKET_FLAG_CONFIG.to_be_bytes());
        c_hdr[8..12].copy_from_slice(&32u32.to_be_bytes());
        assert_eq!(
            parse_packet_header(c_hdr),
            ParsedHeader::Packet {
                pts: 0,
                config: true,
                key_frame: false,
                len: 32,
            }
        );
    }

    #[test]
    fn control_message_wire_sizes_and_bytes() {
        let mut buf = Vec::new();

        ControlMessage::InjectKeycode {
            action: AKEY_EVENT_ACTION_DOWN,
            keycode: 4,
            repeat: 0,
            metastate: 0,
        }
        .serialize(&mut buf);
        assert_eq!(buf.len(), 14);
        assert_eq!(buf[0], 0);
        assert_eq!(buf[5], 4);

        ControlMessage::InjectTouchEvent {
            action: AMOTION_EVENT_ACTION_DOWN,
            pointer_id: POINTER_ID_MOUSE,
            position: Position {
                x: 100,
                y: 200,
                screen_width: 1080,
                screen_height: 2400,
            },
            pressure: 1.0,
            action_button: AMOTION_EVENT_BUTTON_PRIMARY,
            buttons: AMOTION_EVENT_BUTTON_PRIMARY,
        }
        .serialize(&mut buf);
        assert_eq!(buf.len(), 32);
        assert_eq!(u16::from_be_bytes([buf[22], buf[23]]), 0xFFFF);

        ControlMessage::InjectScrollEvent {
            position: Position {
                x: 50,
                y: 60,
                screen_width: 1080,
                screen_height: 2400,
            },
            hscroll: 0.0,
            vscroll: 16.0,
            buttons: 0,
        }
        .serialize(&mut buf);
        assert_eq!(buf.len(), 21);
        assert_eq!(i16::from_be_bytes([buf[15], buf[16]]), 0x7FFF);

        ControlMessage::SetClipboard {
            sequence: 7,
            paste: true,
            text: "halo".into(),
        }
        .serialize(&mut buf);
        assert_eq!(buf.len(), 18);
        assert_eq!(buf[9], 1);
        assert_eq!(&buf[14..], b"halo");

        ControlMessage::ResizeDisplay {
            width: 720,
            height: 1280,
        }
        .serialize(&mut buf);
        assert_eq!(buf, vec![21, 0x02, 0xD0, 0x05, 0x00]);
    }

    #[test]
    fn device_message_roundtrip() {
        let mut raw = Vec::new();
        raw.push(0);
        raw.extend_from_slice(&5u32.to_be_bytes());
        raw.extend_from_slice(b"kyyoa");
        raw.push(1);
        raw.extend_from_slice(&42u64.to_be_bytes());

        let mut cur = Cursor::new(raw);
        assert_eq!(
            read_device_message(&mut cur).unwrap(),
            Some(DeviceMessage::Clipboard("kyyoa".into()))
        );
        assert_eq!(
            read_device_message(&mut cur).unwrap(),
            Some(DeviceMessage::AckClipboard(42))
        );
        assert_eq!(read_device_message(&mut cur).unwrap(), None);
    }

    #[test]
    fn packet_merger_prepends_config_on_keyframes() {
        let mut m = PacketMerger::default();
        assert_eq!(m.process(true, false, vec![0, 0, 0, 1, 0x67]), None);
        assert_eq!(
            m.process(false, true, vec![0, 0, 0, 1, 0x65]),
            Some(vec![0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x65])
        );
        assert_eq!(
            m.process(false, false, vec![0, 0, 0, 1, 0x41]),
            Some(vec![0, 0, 0, 1, 0x41])
        );
        assert_eq!(
            m.process(false, true, vec![0, 0, 0, 1, 0x65]),
            Some(vec![0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x65])
        );
    }

    #[test]
    fn ivf_header_and_frame_layout() {
        let mut out = Vec::new();
        write_ivf_header(&mut out, *b"VP90", 720, 1280, 60).unwrap();
        write_ivf_frame(&mut out, 3, &[1, 2, 3, 4]).unwrap();
        assert_eq!(&out[0..4], b"DKIF");
        assert_eq!(&out[8..12], b"VP90");
        assert_eq!(u16::from_le_bytes([out[12], out[13]]), 720);
        assert_eq!(u16::from_le_bytes([out[14], out[15]]), 1280);
        assert_eq!(u32::from_le_bytes([out[32], out[33], out[34], out[35]]), 4);
        assert_eq!(
            u64::from_le_bytes(out[36..44].try_into().unwrap()),
            3
        );
        assert_eq!(&out[44..], &[1, 2, 3, 4]);
    }

    #[test]
    fn utf8_truncation_respects_boundaries() {
        let s = "abcé";
        assert_eq!(utf8_truncate_len(s, 4), 3);
        assert_eq!(utf8_truncate_len(s, 5), 5);
    }
}
