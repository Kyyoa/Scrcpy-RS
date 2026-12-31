use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use glow::HasContext;
use khronos_egl as egl;
use wayland_client::protocol::{
    wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use xkbcommon::xkb;

use crate::clipboard;
use crate::decoder::{FrameMailbox, YuvFrame};
use crate::error::{Result, ScrcpyError};
use crate::keymap::{
    AKEYCODE_APP_SWITCH, AKEYCODE_BACK, AKEYCODE_HOME, AKEYCODE_POWER, AKEYCODE_VOLUME_DOWN,
    AKEYCODE_VOLUME_UP, ShortcutAction, is_printable_text, keysym_to_android, match_shortcut,
    metastate,
};
use crate::protocol::{
    AKEY_EVENT_ACTION_DOWN, AKEY_EVENT_ACTION_UP, AMOTION_EVENT_ACTION_DOWN,
    AMOTION_EVENT_ACTION_HOVER_MOVE, AMOTION_EVENT_ACTION_MOVE, AMOTION_EVENT_ACTION_UP,
    AMOTION_EVENT_BUTTON_PRIMARY, AMOTION_EVENT_BUTTON_SECONDARY, AMOTION_EVENT_BUTTON_TERTIARY,
    COPY_KEY_COPY, ControlMessage, POINTER_ID_MOUSE, Position,
};

#[link(name = "wayland-egl")]
unsafe extern "C" {
    fn wl_egl_window_create(surface: *mut c_void, width: i32, height: i32) -> *mut c_void;
    fn wl_egl_window_resize(egl_window: *mut c_void, width: i32, height: i32, dx: i32, dy: i32);
    fn wl_egl_window_destroy(egl_window: *mut c_void);
}

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

const VERT_SHADER: &str = r#"
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
uniform vec2 u_scale;
void main() {
    gl_Position = vec4(a_pos * u_scale, 0.0, 1.0);
    v_uv = a_uv;
}
"#;

const FRAG_SHADER: &str = r#"
precision mediump float;
varying vec2 v_uv;
uniform sampler2D u_tex_y;
uniform sampler2D u_tex_u;
uniform sampler2D u_tex_v;
void main() {
    float y = (texture2D(u_tex_y, v_uv).r - 0.062745) * 1.164384;
    float u = texture2D(u_tex_u, v_uv).r - 0.5;
    float v = texture2D(u_tex_v, v_uv).r - 0.5;
    vec3 rgb = vec3(
        y + 1.596027 * v,
        y - 0.391762 * u - 0.812968 * v,
        y + 2.017232 * u
    );
    gl_FragColor = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}
"#;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportFit {
    pub scale_x: f32,
    pub scale_y: f32,
    pub rect_x: f64,
    pub rect_y: f64,
    pub rect_w: f64,
    pub rect_h: f64,
}

pub fn compute_viewport_fit(win_w: u32, win_h: u32, vid_w: u32, vid_h: u32) -> ViewportFit {
    let ww = win_w.max(1) as f64;
    let wh = win_h.max(1) as f64;
    let vw = vid_w.max(1) as f64;
    let vh = vid_h.max(1) as f64;

    let win_ar = ww / wh;
    let vid_ar = vw / vh;
    let (scale_x, scale_y, rect_w, rect_h) = if win_ar > vid_ar {
        let sx = vid_ar / win_ar;
        (sx, 1.0, ww * sx, wh)
    } else {
        let sy = win_ar / vid_ar;
        (1.0, sy, ww, wh * sy)
    };
    let rect_x = (ww - rect_w) * 0.5;
    let rect_y = (wh - rect_h) * 0.5;

    ViewportFit {
        scale_x: scale_x as f32,
        scale_y: scale_y as f32,
        rect_x,
        rect_y,
        rect_w,
        rect_h,
    }
}

pub fn map_window_to_device(
    wx: f64,
    wy: f64,
    win_w: u32,
    win_h: u32,
    vid_w: u32,
    vid_h: u32,
) -> Position {
    let fit = compute_viewport_fit(win_w, win_h, vid_w, vid_h);
    let nx = ((wx - fit.rect_x) / fit.rect_w.max(1.0)).clamp(0.0, 1.0);
    let ny = ((wy - fit.rect_y) / fit.rect_h.max(1.0)).clamp(0.0, 1.0);
    let x = (nx * vid_w.saturating_sub(1) as f64).round() as i32;
    let y = (ny * vid_h.saturating_sub(1) as f64).round() as i32;
    Position {
        x,
        y,
        screen_width: u16::try_from(vid_w).unwrap_or(u16::MAX),
        screen_height: u16::try_from(vid_h).unwrap_or(u16::MAX),
    }
}

pub type ControlSender = Arc<dyn Fn(ControlMessage) + Send + Sync>;

struct WaylandState {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    decoration_mgr: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,

    configured: bool,
    closed: bool,
    fullscreen: bool,
    win_w: u32,
    win_h: u32,
    pending_resize: bool,

    vid_w: u32,
    vid_h: u32,
    pointer_x: f64,
    pointer_y: f64,
    buttons: u32,
    left_down: bool,
    right_down: bool,

    xkb_ctx: xkb::Context,
    xkb_state: Option<xkb::State>,
    mod_shift: bool,
    mod_ctrl: bool,
    mod_alt: bool,
    mod_logo: bool,

    control_enabled: bool,
    clipboard_seq: u64,
    show_fps_title: bool,
    send_control: Option<ControlSender>,
}

impl WaylandState {
    fn new(
        init_w: u32,
        init_h: u32,
        vid_w: u32,
        vid_h: u32,
        control_enabled: bool,
        show_fps_title: bool,
        send_control: Option<ControlSender>,
    ) -> Self {
        Self {
            compositor: None,
            wm_base: None,
            decoration_mgr: None,
            seat: None,
            pointer: None,
            keyboard: None,
            toplevel: None,
            configured: false,
            closed: false,
            fullscreen: false,
            win_w: init_w.max(160),
            win_h: init_h.max(160),
            pending_resize: false,
            vid_w: vid_w.max(1),
            vid_h: vid_h.max(1),
            pointer_x: 0.0,
            pointer_y: 0.0,
            buttons: 0,
            left_down: false,
            right_down: false,
            xkb_ctx: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb_state: None,
            mod_shift: false,
            mod_ctrl: false,
            mod_alt: false,
            mod_logo: false,
            control_enabled,
            clipboard_seq: 1,
            show_fps_title,
            send_control,
        }
    }

    fn emit(&self, msg: ControlMessage) {
        if self.control_enabled
            && let Some(tx) = &self.send_control
        {
            tx(msg);
        }
    }

    fn current_pos(&self) -> Position {
        map_window_to_device(
            self.pointer_x,
            self.pointer_y,
            self.win_w,
            self.win_h,
            self.vid_w,
            self.vid_h,
        )
    }

    fn tap_keycode(&self, keycode: u32) {
        self.emit(ControlMessage::InjectKeycode {
            action: AKEY_EVENT_ACTION_DOWN,
            keycode,
            repeat: 0,
            metastate: 0,
        });
        self.emit(ControlMessage::InjectKeycode {
            action: AKEY_EVENT_ACTION_UP,
            keycode,
            repeat: 0,
            metastate: 0,
        });
    }

    fn handle_shortcut(&mut self, action: ShortcutAction) {
        match action {
            ShortcutAction::ToggleFullscreen => {
                if let Some(tl) = &self.toplevel {
                    self.fullscreen = !self.fullscreen;
                    if self.fullscreen {
                        tl.set_fullscreen(None);
                    } else {
                        tl.unset_fullscreen();
                    }
                }
            }
            ShortcutAction::RotateDevice => self.emit(ControlMessage::RotateDevice),
            ShortcutAction::Home => self.tap_keycode(AKEYCODE_HOME),
            ShortcutAction::Back => {
                self.emit(ControlMessage::BackOrScreenOn {
                    action: AKEY_EVENT_ACTION_DOWN,
                });
                self.emit(ControlMessage::BackOrScreenOn {
                    action: AKEY_EVENT_ACTION_UP,
                });
            }
            ShortcutAction::Recents => self.tap_keycode(AKEYCODE_APP_SWITCH),
            ShortcutAction::Power => self.tap_keycode(AKEYCODE_POWER),
            ShortcutAction::ScreenOff => self.emit(ControlMessage::SetDisplayPower { on: false }),
            ShortcutAction::ScreenOn => self.emit(ControlMessage::SetDisplayPower { on: true }),
            ShortcutAction::ExpandNotifications => {
                self.emit(ControlMessage::ExpandNotificationPanel)
            }
            ShortcutAction::ExpandSettings => self.emit(ControlMessage::ExpandSettingsPanel),
            ShortcutAction::CollapsePanels => self.emit(ControlMessage::CollapsePanels),
            ShortcutAction::ResetVideo => self.emit(ControlMessage::ResetVideo),
            ShortcutAction::VolumeUp => self.tap_keycode(AKEYCODE_VOLUME_UP),
            ShortcutAction::VolumeDown => self.tap_keycode(AKEYCODE_VOLUME_DOWN),
            ShortcutAction::CopyFromDevice => self.emit(ControlMessage::GetClipboard {
                copy_key: COPY_KEY_COPY,
            }),
            ShortcutAction::PasteToDevice => {
                if let Some(text) = clipboard::get_clipboard_text() {
                    let seq = self.clipboard_seq;
                    self.clipboard_seq += 1;
                    self.emit(ControlMessage::SetClipboard {
                        sequence: seq,
                        paste: true,
                        text,
                    });
                }
            }
            ShortcutAction::ToggleFpsTitle => {
                self.show_fps_title = !self.show_fps_title;
            }
            ShortcutAction::Quit => self.closed = true,
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor =
                        Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_mgr =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &wl_compositor::WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WaylandState {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for WaylandState {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if width > 0 && height > 0 {
                    let nw = width as u32;
                    let nh = height as u32;
                    if nw != state.win_w || nh != state.win_h {
                        state.win_w = nw;
                        state.win_h = nh;
                        state.pending_resize = true;
                    }
                }
            }
            xdg_toplevel::Event::Close => {
                state.closed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        _: zxdg_decoration_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        _: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_x = surface_x;
                state.pointer_y = surface_y;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_x = surface_x;
                state.pointer_y = surface_y;
                if state.left_down {
                    state.emit(ControlMessage::InjectTouchEvent {
                        action: AMOTION_EVENT_ACTION_MOVE,
                        pointer_id: POINTER_ID_MOUSE,
                        position: state.current_pos(),
                        pressure: 1.0,
                        action_button: 0,
                        buttons: state.buttons,
                    });
                } else {
                    state.emit(ControlMessage::InjectTouchEvent {
                        action: AMOTION_EVENT_ACTION_HOVER_MOVE,
                        pointer_id: POINTER_ID_MOUSE,
                        position: state.current_pos(),
                        pressure: 0.0,
                        action_button: 0,
                        buttons: state.buttons,
                    });
                }
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                let pressed = btn_state == wl_pointer::ButtonState::Pressed;
                match button {
                    BTN_LEFT => {
                        state.left_down = pressed;
                        if pressed {
                            state.buttons |= AMOTION_EVENT_BUTTON_PRIMARY;
                        } else {
                            state.buttons &= !AMOTION_EVENT_BUTTON_PRIMARY;
                        }
                        state.emit(ControlMessage::InjectTouchEvent {
                            action: if pressed {
                                AMOTION_EVENT_ACTION_DOWN
                            } else {
                                AMOTION_EVENT_ACTION_UP
                            },
                            pointer_id: POINTER_ID_MOUSE,
                            position: state.current_pos(),
                            pressure: if pressed { 1.0 } else { 0.0 },
                            action_button: AMOTION_EVENT_BUTTON_PRIMARY,
                            buttons: state.buttons,
                        });
                    }
                    BTN_RIGHT => {
                        state.right_down = pressed;
                        if pressed {
                            state.buttons |= AMOTION_EVENT_BUTTON_SECONDARY;
                        } else {
                            state.buttons &= !AMOTION_EVENT_BUTTON_SECONDARY;
                        }
                        state.emit(ControlMessage::BackOrScreenOn {
                            action: if pressed {
                                AKEY_EVENT_ACTION_DOWN
                            } else {
                                AKEY_EVENT_ACTION_UP
                            },
                        });
                    }
                    BTN_MIDDLE => {
                        if pressed {
                            state.buttons |= AMOTION_EVENT_BUTTON_TERTIARY;
                        } else {
                            state.buttons &= !AMOTION_EVENT_BUTTON_TERTIARY;
                        }
                        state.emit(ControlMessage::InjectKeycode {
                            action: if pressed {
                                AKEY_EVENT_ACTION_DOWN
                            } else {
                                AKEY_EVENT_ACTION_UP
                            },
                            keycode: AKEYCODE_HOME,
                            repeat: 0,
                            metastate: 0,
                        });
                    }
                    _ => {}
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                let step = -(value as f32) / 15.0;
                if step.abs() > 0.01 {
                    let (hscroll, vscroll) = match axis {
                        wl_pointer::Axis::VerticalScroll => (0.0, step),
                        wl_pointer::Axis::HorizontalScroll => (step, 0.0),
                        _ => (0.0, 0.0),
                    };
                    if hscroll != 0.0 || vscroll != 0.0 {
                        state.emit(ControlMessage::InjectScrollEvent {
                            position: state.current_pos(),
                            hscroll,
                            vscroll,
                            buttons: state.buttons,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let mut file = File::from(fd);
                if let Some(dup_fd) = fd_dup_safe(&mut file)
                    && let Ok(Some(keymap)) = unsafe {
                        xkb::Keymap::new_from_fd(
                            &state.xkb_ctx,
                            dup_fd,
                            size as usize,
                            xkb::KEYMAP_FORMAT_TEXT_V1,
                            xkb::KEYMAP_COMPILE_NO_FLAGS,
                        )
                    }
                {
                    state.xkb_state = Some(xkb::State::new(&keymap));
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(xkb_state) = state.xkb_state.as_mut() {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                    state.mod_shift =
                        xkb_state.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_EFFECTIVE);
                    state.mod_ctrl =
                        xkb_state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE);
                    state.mod_alt =
                        xkb_state.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE);
                    state.mod_logo =
                        xkb_state.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE);
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                let pressed = key_state == wl_keyboard::KeyState::Pressed;
                let xkb_code = xkb::Keycode::new(key + 8);
                let Some(xkb_state) = state.xkb_state.as_ref() else {
                    return;
                };
                let sym = xkb_state.key_get_one_sym(xkb_code).raw();
                let utf8 = xkb_state.key_get_utf8(xkb_code);

                if pressed
                    && let Some(action) =
                        match_shortcut(sym, state.mod_alt, state.mod_ctrl, state.mod_shift)
                {
                    state.handle_shortcut(action);
                    return;
                }

                // Prefer direct text injection for printable characters (no Shift/Ctrl/Alt mismatch).
                if pressed && !state.mod_ctrl && !state.mod_alt && is_printable_text(&utf8) {
                    state.emit(ControlMessage::InjectText(utf8));
                    return;
                }

                if let Some(keycode) = keysym_to_android(sym) {
                    let meta = metastate(
                        state.mod_shift,
                        state.mod_ctrl,
                        state.mod_alt,
                        state.mod_logo,
                    );
                    state.emit(ControlMessage::InjectKeycode {
                        action: if pressed {
                            AKEY_EVENT_ACTION_DOWN
                        } else {
                            AKEY_EVENT_ACTION_UP
                        },
                        keycode,
                        repeat: 0,
                        metastate: meta,
                    });
                } else if sym == 0xff1b && pressed {
                    state.tap_keycode(AKEYCODE_BACK);
                }
            }
            _ => {}
        }
    }
}

fn fd_dup_safe(file: &mut File) -> Option<OwnedFd> {
    let raw = file.as_raw_fd();
    let dup = unsafe { libc::dup(raw) };
    if dup < 0 {
        return None;
    }
    use std::os::fd::FromRawFd;
    Some(unsafe { OwnedFd::from_raw_fd(dup) })
}

struct GlYuvRenderer {
    gl: glow::Context,
    program: glow::Program,
    vbo: glow::Buffer,
    tex_y: glow::Texture,
    tex_u: glow::Texture,
    tex_v: glow::Texture,
    u_scale: Option<glow::UniformLocation>,
    tex_w: u32,
    tex_h: u32,
}

impl GlYuvRenderer {
    unsafe fn new(gl: glow::Context) -> Result<Self> {
        unsafe {
            let program = gl
                .create_program()
                .map_err(|e| ScrcpyError::Display(format!("create_program: {e}")))?;
            let vs = compile_shader(&gl, glow::VERTEX_SHADER, VERT_SHADER)?;
            let fs = compile_shader(&gl, glow::FRAGMENT_SHADER, FRAG_SHADER)?;
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.bind_attrib_location(program, 0, "a_pos");
            gl.bind_attrib_location(program, 1, "a_uv");
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(ScrcpyError::Display(format!(
                    "GL link failed: {}",
                    gl.get_program_info_log(program)
                )));
            }
            gl.delete_shader(vs);
            gl.delete_shader(fs);

            #[rustfmt::skip]
            let verts: [f32; 16] = [
                // x,    y,   u,   v
                -1.0,  1.0, 0.0, 0.0,
                -1.0, -1.0, 0.0, 1.0,
                 1.0,  1.0, 1.0, 0.0,
                 1.0, -1.0, 1.0, 1.0,
            ];
            let vbo = gl
                .create_buffer()
                .map_err(|e| ScrcpyError::Display(format!("create_buffer: {e}")))?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let bytes = std::slice::from_raw_parts(
                verts.as_ptr().cast::<u8>(),
                std::mem::size_of_val(&verts),
            );
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);

            let tex_y = create_plane_tex(&gl)?;
            let tex_u = create_plane_tex(&gl)?;
            let tex_v = create_plane_tex(&gl)?;

            gl.use_program(Some(program));
            if let Some(loc) = gl.get_uniform_location(program, "u_tex_y") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            if let Some(loc) = gl.get_uniform_location(program, "u_tex_u") {
                gl.uniform_1_i32(Some(&loc), 1);
            }
            if let Some(loc) = gl.get_uniform_location(program, "u_tex_v") {
                gl.uniform_1_i32(Some(&loc), 2);
            }
            let u_scale = gl.get_uniform_location(program, "u_scale");
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

            Ok(Self {
                gl,
                program,
                vbo,
                tex_y,
                tex_u,
                tex_v,
                u_scale,
                tex_w: 0,
                tex_h: 0,
            })
        }
    }

    unsafe fn upload_frame(&mut self, frame: &YuvFrame) {
        let w = frame.width as i32;
        let h = frame.height as i32;
        let cw = (frame.width / 2) as i32;
        let ch = (frame.height / 2) as i32;
        let y_len = (frame.width as usize) * (frame.height as usize);
        let uv_len = ((frame.width / 2) as usize) * ((frame.height / 2) as usize);
        if frame.data.len() < y_len + uv_len * 2 {
            return;
        }
        let y_plane = &frame.data[..y_len];
        let u_plane = &frame.data[y_len..y_len + uv_len];
        let v_plane = &frame.data[y_len + uv_len..y_len + uv_len * 2];
        let realloc = self.tex_w != frame.width || self.tex_h != frame.height;
        self.tex_w = frame.width;
        self.tex_h = frame.height;

        unsafe {
            upload_plane(&self.gl, glow::TEXTURE0, self.tex_y, w, h, y_plane, realloc);
            upload_plane(&self.gl, glow::TEXTURE1, self.tex_u, cw, ch, u_plane, realloc);
            upload_plane(&self.gl, glow::TEXTURE2, self.tex_v, cw, ch, v_plane, realloc);
        }
    }

    unsafe fn draw(&self, win_w: u32, win_h: u32) {
        unsafe {
            self.gl.viewport(0, 0, win_w as i32, win_h as i32);
            self.gl.clear_color(0.05, 0.05, 0.07, 1.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
            if self.tex_w == 0 || self.tex_h == 0 {
                return;
            }
            let fit = compute_viewport_fit(win_w, win_h, self.tex_w, self.tex_h);
            self.gl.use_program(Some(self.program));
            self.gl
                .uniform_2_f32(self.u_scale.as_ref(), fit.scale_x, fit.scale_y);
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            self.gl.enable_vertex_attrib_array(0);
            self.gl
                .vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 16, 0);
            self.gl.enable_vertex_attrib_array(1);
            self.gl
                .vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 16, 8);
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_y));
            self.gl.active_texture(glow::TEXTURE1);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_u));
            self.gl.active_texture(glow::TEXTURE2);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_v));
            self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }
}

impl Drop for GlYuvRenderer {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_texture(self.tex_y);
            self.gl.delete_texture(self.tex_u);
            self.gl.delete_texture(self.tex_v);
            self.gl.delete_buffer(self.vbo);
            self.gl.delete_program(self.program);
        }
    }
}

unsafe fn compile_shader(gl: &glow::Context, ty: u32, src: &str) -> Result<glow::Shader> {
    unsafe {
        let sh = gl
            .create_shader(ty)
            .map_err(|e| ScrcpyError::Display(format!("create_shader: {e}")))?;
        gl.shader_source(sh, src);
        gl.compile_shader(sh);
        if !gl.get_shader_compile_status(sh) {
            let log = gl.get_shader_info_log(sh);
            gl.delete_shader(sh);
            return Err(ScrcpyError::Display(format!("shader compile failed: {log}")));
        }
        Ok(sh)
    }
}

unsafe fn create_plane_tex(gl: &glow::Context) -> Result<glow::Texture> {
    unsafe {
        let tex = gl
            .create_texture()
            .map_err(|e| ScrcpyError::Display(format!("create_texture: {e}")))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        Ok(tex)
    }
}

unsafe fn upload_plane(
    gl: &glow::Context,
    unit: u32,
    tex: glow::Texture,
    w: i32,
    h: i32,
    data: &[u8],
    realloc: bool,
) {
    unsafe {
        gl.active_texture(unit);
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        if realloc {
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::LUMINANCE as i32,
                w,
                h,
                0,
                glow::LUMINANCE,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
        } else {
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                w,
                h,
                glow::LUMINANCE,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
        }
    }
}

pub struct WindowOptions {
    pub base_title: String,
    pub control_enabled: bool,
    pub show_fps_title: bool,
    pub send_control: Option<ControlSender>,
}

pub fn run_wayland_window(
    mailbox: Arc<FrameMailbox>,
    stop: Arc<AtomicBool>,
    opts: WindowOptions,
) -> Result<()> {
    // Wait briefly for initial video resolution so window opens at exact phone aspect ratio.
    let wait_deadline = Instant::now() + Duration::from_secs(8);
    let (mut init_w, mut init_h) = (405u32, 900u32);
    let mut first_frame: Option<YuvFrame> = None;
    while !stop.load(Ordering::Relaxed) && Instant::now() < wait_deadline {
        let (frame, ended, err) = mailbox.wait_next(Duration::from_millis(50));
        if let Some(f) = frame {
            init_w = f.width;
            init_h = f.height;
            first_frame = Some(f);
            break;
        }
        let sw = mailbox.stream_w.load(Ordering::Relaxed) as u32;
        let sh = mailbox.stream_h.load(Ordering::Relaxed) as u32;
        if sw > 0 && sh > 0 {
            init_w = sw;
            init_h = sh;
            break;
        }
        if ended {
            if let Some(e) = err {
                return Err(ScrcpyError::Decoder(e));
            }
            return Ok(());
        }
    }

    let max_init_h = 840.0f64;
    let scale = (max_init_h / init_h.max(1) as f64).min(1.0);
    let win_w = ((init_w as f64 * scale).round() as u32).max(240);
    let win_h = ((init_h as f64 * scale).round() as u32).max(240);

    let conn = Connection::connect_to_env()
        .map_err(|e| ScrcpyError::Display(format!("cannot connect to Wayland display: {e}")))?;
    let mut event_queue = conn.new_event_queue();
    let qh = event_queue.handle();

    let mut state = WaylandState::new(
        win_w,
        win_h,
        init_w,
        init_h,
        opts.control_enabled,
        opts.show_fps_title,
        opts.send_control,
    );

    let display = conn.display();
    display.get_registry(&qh, ());
    event_queue
        .roundtrip(&mut state)
        .map_err(|e| ScrcpyError::Display(format!("Wayland roundtrip failed: {e}")))?;
    // Second roundtrip binds seat capabilities (pointer + keyboard).
    event_queue
        .roundtrip(&mut state)
        .map_err(|e| ScrcpyError::Display(format!("Wayland seat roundtrip failed: {e}")))?;

    let compositor = state
        .compositor
        .as_ref()
        .ok_or_else(|| ScrcpyError::Display("missing wl_compositor".into()))?
        .clone();
    let wm_base = state
        .wm_base
        .as_ref()
        .ok_or_else(|| ScrcpyError::Display("missing xdg_wm_base".into()))?
        .clone();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(opts.base_title.clone());
    toplevel.set_app_id("scrcpy-rs".into());
    if let Some(dm) = &state.decoration_mgr {
        let deco = dm.get_toplevel_decoration(&toplevel, &qh, ());
        deco.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
    }
    state.toplevel = Some(toplevel.clone());
    surface.commit();

    while !state.configured && !state.closed {
        event_queue
            .blocking_dispatch(&mut state)
            .map_err(|e| ScrcpyError::Display(format!("Wayland configure failed: {e}")))?;
    }
    if state.closed {
        return Ok(());
    }

    let egl = egl::Instance::new(egl::Static);
    let wl_display_ptr = conn.backend().display_ptr().cast::<c_void>();
    let wl_surface_ptr = surface.id().as_ptr().cast::<c_void>();

    let egl_display = unsafe { egl.get_display(wl_display_ptr) }
        .ok_or_else(|| ScrcpyError::Display("eglGetDisplay returned null".into()))?;
    egl.initialize(egl_display)
        .map_err(|e| ScrcpyError::Display(format!("eglInitialize failed: {e}")))?;
    egl.bind_api(egl::OPENGL_ES_API)
        .map_err(|e| ScrcpyError::Display(format!("eglBindAPI failed: {e}")))?;

    let cfg_attrs = [
        egl::RENDERABLE_TYPE,
        egl::OPENGL_ES2_BIT,
        egl::RED_SIZE,
        8,
        egl::GREEN_SIZE,
        8,
        egl::BLUE_SIZE,
        8,
        egl::NONE,
    ];
    let egl_cfg = egl
        .choose_first_config(egl_display, &cfg_attrs)
        .map_err(|e| ScrcpyError::Display(format!("eglChooseConfig failed: {e}")))?
        .ok_or_else(|| ScrcpyError::Display("no suitable EGL config found".into()))?;

    let ctx_attrs = [egl::CONTEXT_CLIENT_VERSION, 2, egl::NONE];
    let egl_ctx = egl
        .create_context(egl_display, egl_cfg, None, &ctx_attrs)
        .map_err(|e| ScrcpyError::Display(format!("eglCreateContext failed: {e}")))?;

    let egl_win = unsafe { wl_egl_window_create(wl_surface_ptr, state.win_w as i32, state.win_h as i32) };
    if egl_win.is_null() {
        return Err(ScrcpyError::Display("wl_egl_window_create failed".into()));
    }
    let egl_surface = unsafe { egl.create_window_surface(egl_display, egl_cfg, egl_win, None) }
        .map_err(|e| {
            unsafe { wl_egl_window_destroy(egl_win) };
            ScrcpyError::Display(format!("eglCreateWindowSurface failed: {e}"))
        })?;

    egl.make_current(
        egl_display,
        Some(egl_surface),
        Some(egl_surface),
        Some(egl_ctx),
    )
    .map_err(|e| ScrcpyError::Display(format!("eglMakeCurrent failed: {e}")))?;
    let _ = egl.swap_interval(egl_display, 0);

    let gl = unsafe {
        glow::Context::from_loader_function(|sym| {
            egl.get_proc_address(sym)
                .map_or(std::ptr::null(), |f| f as *const c_void)
        })
    };
    let mut renderer = unsafe { GlYuvRenderer::new(gl)? };

    if let Some(frame) = first_frame.take() {
        state.vid_w = frame.width;
        state.vid_h = frame.height;
        unsafe {
            renderer.upload_frame(&frame);
            renderer.draw(state.win_w, state.win_h);
        }
        let _ = egl.swap_buffers(egl_display, egl_surface);
    }

    let mut last_title_tick = Instant::now();
    let mut last_decoded = mailbox.decoded_frames.load(Ordering::Relaxed);
    let mut last_fps_mode = state.show_fps_title;

    let result: Result<()> = (|| {
        while !stop.load(Ordering::Relaxed) && !state.closed {
            event_queue
                .dispatch_pending(&mut state)
                .map_err(|e| ScrcpyError::Display(format!("dispatch_pending: {e}")))?;
            let _ = conn.flush();

            if let Some(guard) = conn.prepare_read() {
                let wl_fd = guard.connection_fd().as_raw_fd();
                if let Some(wake_fd) = mailbox.wake_fd() {
                    let mut pfds = [
                        libc::pollfd {
                            fd: wl_fd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: wake_fd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 50) };
                    if rc > 0 && (pfds[0].revents & libc::POLLIN) != 0 {
                        let _ = guard.read();
                    } else {
                        drop(guard);
                    }
                    if rc > 0 && (pfds[1].revents & libc::POLLIN) != 0 {
                        mailbox.drain_wake();
                    }
                } else {
                    let mut pfd = libc::pollfd {
                        fd: wl_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let rc = unsafe { libc::poll(&mut pfd, 1, 8) };
                    if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                        let _ = guard.read();
                    } else {
                        drop(guard);
                    }
                }
            }
            event_queue
                .dispatch_pending(&mut state)
                .map_err(|e| ScrcpyError::Display(format!("dispatch_pending: {e}")))?;

            let mut need_draw = false;
            if state.pending_resize {
                state.pending_resize = false;
                unsafe {
                    wl_egl_window_resize(egl_win, state.win_w as i32, state.win_h as i32, 0, 0);
                }
                need_draw = true;
            }

            let (frame, ended, err) = mailbox.take_latest();
            if let Some(f) = frame {
                if f.width != state.vid_w || f.height != state.vid_h {
                    state.vid_w = f.width;
                    state.vid_h = f.height;
                }
                unsafe {
                    renderer.upload_frame(&f);
                }
                need_draw = true;
            }

            if need_draw {
                unsafe {
                    renderer.draw(state.win_w, state.win_h);
                }
                let _ = egl.swap_buffers(egl_display, egl_surface);
            }

            if last_title_tick.elapsed() >= Duration::from_secs(1)
                || last_fps_mode != state.show_fps_title
            {
                let now_frames = mailbox.decoded_frames.load(Ordering::Relaxed);
                let dt = last_title_tick.elapsed().as_secs_f64().max(0.001);
                let fps = (now_frames.saturating_sub(last_decoded)) as f64 / dt;
                last_decoded = now_frames;
                last_title_tick = Instant::now();
                last_fps_mode = state.show_fps_title;

                let title = if state.show_fps_title {
                    format!(
                        "{} · {}x{} · {:.0} fps",
                        opts.base_title, state.vid_w, state.vid_h, fps
                    )
                } else {
                    opts.base_title.clone()
                };
                toplevel.set_title(title);
            }

            if ended {
                if let Some(e) = err {
                    return Err(ScrcpyError::Decoder(e));
                }
                break;
            }
        }
        Ok(())
    })();

    stop.store(true, Ordering::Relaxed);
    drop(renderer);
    let _ = egl.make_current(egl_display, None, None, None);
    let _ = egl.destroy_surface(egl_display, egl_surface);
    let _ = egl.destroy_context(egl_display, egl_ctx);
    let _ = egl.terminate(egl_display);
    unsafe {
        wl_egl_window_destroy(egl_win);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_fit_preserves_aspect_and_maps_clicks() {
        let fit = compute_viewport_fit(1000, 1000, 500, 1000);
        assert!((fit.scale_x - 0.5).abs() < 1e-4);
        assert!((fit.scale_y - 1.0).abs() < 1e-4);
        assert!((fit.rect_x - 250.0).abs() < 1e-2);
        assert!((fit.rect_w - 500.0).abs() < 1e-2);

        let center = map_window_to_device(500.0, 500.0, 1000, 1000, 1080, 2160);
        assert_eq!(center.x, 540);
        assert_eq!(center.y, 1080);

        let clamped_left = map_window_to_device(10.0, 500.0, 1000, 1000, 1080, 2160);
        assert_eq!(clamped_left.x, 0);
    }
}
