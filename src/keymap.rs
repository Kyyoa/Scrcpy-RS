//! XKB keysym -> Android KeyEvent keycode & modifier mapping.
//! Constants verified against Genymobile/scrcpy v5.2 `app/src/android/keycodes.h`
//! and `app/src/android/input.h`.

// Android meta states
pub const AMETA_SHIFT_ON: u32 = 0x01;
pub const AMETA_ALT_ON: u32 = 0x02;
pub const AMETA_CTRL_ON: u32 = 0x1000;
pub const AMETA_META_ON: u32 = 0x10000;

// Android keycodes
pub const AKEYCODE_HOME: u32 = 3;
pub const AKEYCODE_BACK: u32 = 4;
pub const AKEYCODE_DPAD_UP: u32 = 19;
pub const AKEYCODE_DPAD_DOWN: u32 = 20;
pub const AKEYCODE_DPAD_LEFT: u32 = 21;
pub const AKEYCODE_DPAD_RIGHT: u32 = 22;
pub const AKEYCODE_VOLUME_UP: u32 = 24;
pub const AKEYCODE_VOLUME_DOWN: u32 = 25;
pub const AKEYCODE_POWER: u32 = 26;
pub const AKEYCODE_TAB: u32 = 61;
pub const AKEYCODE_SPACE: u32 = 62;
pub const AKEYCODE_ENTER: u32 = 66;
pub const AKEYCODE_DEL: u32 = 67;
pub const AKEYCODE_MENU: u32 = 82;
pub const AKEYCODE_PAGE_UP: u32 = 92;
pub const AKEYCODE_PAGE_DOWN: u32 = 93;
pub const AKEYCODE_ESCAPE: u32 = 111;
pub const AKEYCODE_FORWARD_DEL: u32 = 112;
pub const AKEYCODE_MOVE_HOME: u32 = 122;
pub const AKEYCODE_MOVE_END: u32 = 123;
pub const AKEYCODE_APP_SWITCH: u32 = 187;

// Common XKB keysyms
const XK_BACKSPACE: u32 = 0xff08;
const XK_TAB: u32 = 0xff09;
const XK_RETURN: u32 = 0xff0d;
const XK_ESCAPE: u32 = 0xff1b;
const XK_DELETE: u32 = 0xffff;
const XK_HOME: u32 = 0xff50;
const XK_LEFT: u32 = 0xff51;
const XK_UP: u32 = 0xff52;
const XK_RIGHT: u32 = 0xff53;
const XK_DOWN: u32 = 0xff54;
const XK_PAGE_UP: u32 = 0xff55;
const XK_PAGE_DOWN: u32 = 0xff56;
const XK_END: u32 = 0xff57;
const XK_KP_ENTER: u32 = 0xff8d;
const XK_SPACE: u32 = 0x0020;
const XK_MENU: u32 = 0xff67;

pub fn keysym_to_android(sym: u32) -> Option<u32> {
    match sym {
        XK_BACKSPACE => Some(AKEYCODE_DEL),
        XK_TAB => Some(AKEYCODE_TAB),
        XK_RETURN | XK_KP_ENTER => Some(AKEYCODE_ENTER),
        XK_ESCAPE => Some(AKEYCODE_ESCAPE),
        XK_DELETE => Some(AKEYCODE_FORWARD_DEL),
        XK_HOME => Some(AKEYCODE_MOVE_HOME),
        XK_END => Some(AKEYCODE_MOVE_END),
        XK_LEFT => Some(AKEYCODE_DPAD_LEFT),
        XK_UP => Some(AKEYCODE_DPAD_UP),
        XK_RIGHT => Some(AKEYCODE_DPAD_RIGHT),
        XK_DOWN => Some(AKEYCODE_DPAD_DOWN),
        XK_PAGE_UP => Some(AKEYCODE_PAGE_UP),
        XK_PAGE_DOWN => Some(AKEYCODE_PAGE_DOWN),
        XK_SPACE => Some(AKEYCODE_SPACE),
        XK_MENU => Some(AKEYCODE_MENU),
        b @ 0x0030..=0x0039 => Some(7 + (b - 0x0030)), // 0..9
        b @ 0x0061..=0x007a => Some(29 + (b - 0x0061)), // a..z
        b @ 0x0041..=0x005a => Some(29 + (b - 0x0041)), // A..Z
        0x002c => Some(55),                             // ,
        0x002e => Some(56),                             // .
        0x0060 => Some(68),                             // `
        0x002d => Some(69),                             // -
        0x003d => Some(70),                             // =
        0x005b => Some(71),                             // [
        0x005d => Some(72),                             // ]
        0x005c => Some(73),                             // \
        0x003b => Some(74),                             // ;
        0x0027 => Some(75),                             // '
        0x002f => Some(76),                             // /
        0x0040 => Some(77),                             // @
        0x002b => Some(81),                             // +
        _ => None,
    }
}

pub fn metastate(shift: bool, ctrl: bool, alt: bool, logo: bool) -> u32 {
    let mut m = 0;
    if shift {
        m |= AMETA_SHIFT_ON;
    }
    if ctrl {
        m |= AMETA_CTRL_ON;
    }
    if alt {
        m |= AMETA_ALT_ON;
    }
    if logo {
        m |= AMETA_META_ON;
    }
    m
}

pub fn is_printable_text(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| !c.is_control())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    ToggleFullscreen,
    RotateDevice,
    Home,
    Back,
    Recents,
    Power,
    ScreenOff,
    ScreenOn,
    ExpandNotifications,
    ExpandSettings,
    CollapsePanels,
    ResetVideo,
    VolumeUp,
    VolumeDown,
    CopyFromDevice,
    PasteToDevice,
    ToggleFpsTitle,
    Quit,
}

pub fn match_shortcut(sym: u32, alt: bool, ctrl: bool, shift: bool) -> Option<ShortcutAction> {
    let lower = if (0x41..=0x5a).contains(&sym) {
        sym + 32
    } else {
        sym
    };

    if alt && !ctrl {
        return match lower {
            0x66 => Some(ShortcutAction::ToggleFullscreen),    // f
            0x72 if shift => Some(ShortcutAction::ResetVideo), // Shift+r
            0x72 => Some(ShortcutAction::RotateDevice),        // r
            0x68 => Some(ShortcutAction::Home),                // h
            0x62 => Some(ShortcutAction::Back),                // b
            0x73 if shift => Some(ShortcutAction::CollapsePanels), // Shift+s
            0x73 => Some(ShortcutAction::Recents),             // s
            0x70 => Some(ShortcutAction::Power),               // p
            0x6f if shift => Some(ShortcutAction::ScreenOn),   // Shift+o
            0x6f => Some(ShortcutAction::ScreenOff),           // o
            0x6e if shift => Some(ShortcutAction::ExpandSettings), // Shift+n
            0x6e => Some(ShortcutAction::ExpandNotifications), // n
            0x76 => Some(ShortcutAction::PasteToDevice),       // v
            0x63 => Some(ShortcutAction::CopyFromDevice),      // c
            0x69 => Some(ShortcutAction::ToggleFpsTitle),      // i
            0x71 => Some(ShortcutAction::Quit),                // q
            XK_UP => Some(ShortcutAction::VolumeUp),
            XK_DOWN => Some(ShortcutAction::VolumeDown),
            _ => None,
        };
    }

    if ctrl && !alt && !shift {
        return match lower {
            0x76 => Some(ShortcutAction::PasteToDevice),  // v
            0x63 => Some(ShortcutAction::CopyFromDevice), // c
            _ => None,
        };
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_covers_common_keys_and_shortcuts() {
        assert_eq!(keysym_to_android(b'a' as u32), Some(29));
        assert_eq!(keysym_to_android(b'Z' as u32), Some(54));
        assert_eq!(keysym_to_android(XK_RETURN), Some(AKEYCODE_ENTER));
        assert_eq!(keysym_to_android(XK_BACKSPACE), Some(AKEYCODE_DEL));
        assert_eq!(
            match_shortcut(b'O' as u32, true, false, true),
            Some(ShortcutAction::ScreenOn)
        );
        assert_eq!(
            match_shortcut(b'o' as u32, true, false, false),
            Some(ShortcutAction::ScreenOff)
        );
        assert_eq!(
            match_shortcut(b'v' as u32, false, true, false),
            Some(ShortcutAction::PasteToDevice)
        );
        assert!(!is_printable_text("\r"));
        assert!(is_printable_text("halo"));
    }
}
