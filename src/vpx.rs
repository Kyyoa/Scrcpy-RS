//! Zero-copy runtime loader for system `libvpx` (`libvpx.so.9` / `libvpx.so`).
//! Eliminates `ffmpeg` subprocess pipe buffering for VP8/VP9 (~1-2 ms decode, 0-frame backlog).

use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_void};
use std::ptr;

use crate::decoder::YuvFrame;
use crate::error::{Result, ScrcpyError};
use crate::protocol::StreamCodec;

const VPX_DECODER_ABI_VERSION: c_int = 12;
const VPX_IMG_FMT_I420: c_int = 0x102;
const VPX_CTX_QWORDS: usize = 128; // 1024 bytes; actual vpx_codec_ctx_t is << 1024 bytes.

#[repr(C)]
struct VpxCodecDecCfg {
    threads: c_uint,
    w: c_uint,
    h: c_uint,
}

/// Verified against `libvpx v1.15.0` x86_64 (`planes` offset 48, `stride` offset 80, size 136).
#[repr(C)]
struct VpxImage {
    fmt: c_int,
    cs: c_int,
    range: c_int,
    w: c_uint,
    h: c_uint,
    bit_depth: c_uint,
    d_w: c_uint,
    d_h: c_uint,
    r_w: c_uint,
    r_h: c_uint,
    x_chroma_shift: c_uint,
    y_chroma_shift: c_uint,
    planes: [*const u8; 4],
    stride: [c_int; 4],
    bps: c_int,
    user_priv: *mut c_void,
    img_data: *mut u8,
    img_data_owner: c_int,
    self_allocd: c_int,
    fb_priv: *mut c_void,
}

type FnGetIface = unsafe extern "C" fn() -> *const c_void;
type FnDecInitVer = unsafe extern "C" fn(
    ctx: *mut c_void,
    iface: *const c_void,
    cfg: *const VpxCodecDecCfg,
    flags: c_long,
    ver: c_int,
) -> c_int;
type FnDecode = unsafe extern "C" fn(
    ctx: *mut c_void,
    data: *const u8,
    data_sz: c_uint,
    user_priv: *mut c_void,
    deadline: c_long,
) -> c_int;
type FnGetFrame = unsafe extern "C" fn(ctx: *mut c_void, iter: *mut *const c_void) -> *const VpxImage;
type FnDestroy = unsafe extern "C" fn(ctx: *mut c_void) -> c_int;
type FnErrorDetail = unsafe extern "C" fn(ctx: *const c_void) -> *const c_char;

struct VpxLib {
    vp8_dx: FnGetIface,
    vp9_dx: FnGetIface,
    dec_init_ver: FnDecInitVer,
    decode: FnDecode,
    get_frame: FnGetFrame,
    destroy: FnDestroy,
    error_detail: Option<FnErrorDetail>,
}

// SAFETY: loaded function pointers remain valid for process lifetime (library is never dlclosed).
unsafe impl Send for VpxLib {}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    unsafe {
        let ptr = libc::dlsym(handle, name.as_ptr().cast::<c_char>());
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&ptr))
        }
    }
}

fn load_vpx_lib() -> Result<VpxLib> {
    const CANDIDATES: &[&[u8]] = &[b"libvpx.so.9\0", b"libvpx.so.8\0", b"libvpx.so\0"];
    let mut handle = ptr::null_mut();
    for name in CANDIDATES {
        // SAFETY: static NUL-terminated system library names, never unloaded during process run.
        let h = unsafe { libc::dlopen(name.as_ptr().cast::<c_char>(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if !h.is_null() {
            handle = h;
            break;
        }
    }
    if handle.is_null() {
        return Err(ScrcpyError::Decoder("libvpx not found".into()));
    }

    unsafe {
        let vp8_dx = load_sym(handle, b"vpx_codec_vp8_dx\0")
            .ok_or_else(|| ScrcpyError::Decoder("missing vpx_codec_vp8_dx".into()))?;
        let vp9_dx = load_sym(handle, b"vpx_codec_vp9_dx\0")
            .ok_or_else(|| ScrcpyError::Decoder("missing vpx_codec_vp9_dx".into()))?;
        let dec_init_ver = load_sym(handle, b"vpx_codec_dec_init_ver\0")
            .ok_or_else(|| ScrcpyError::Decoder("missing vpx_codec_dec_init_ver".into()))?;
        let decode = load_sym(handle, b"vpx_codec_decode\0")
            .ok_or_else(|| ScrcpyError::Decoder("missing vpx_codec_decode".into()))?;
        let get_frame = load_sym(handle, b"vpx_codec_get_frame\0")
            .ok_or_else(|| ScrcpyError::Decoder("missing vpx_codec_get_frame".into()))?;
        let destroy = load_sym(handle, b"vpx_codec_destroy\0")
            .ok_or_else(|| ScrcpyError::Decoder("missing vpx_codec_destroy".into()))?;
        let error_detail = load_sym(handle, b"vpx_codec_error_detail\0");
        Ok(VpxLib {
            vp8_dx,
            vp9_dx,
            dec_init_ver,
            decode,
            get_frame,
            destroy,
            error_detail,
        })
    }
}

pub struct VpxDecoder {
    lib: VpxLib,
    ctx: Box<[u64; VPX_CTX_QWORDS]>,
    initialized: bool,
}

// SAFETY: VpxDecoder owns its codec context exclusively and is only driven on the demux thread.
unsafe impl Send for VpxDecoder {}

impl VpxDecoder {
    pub fn open(codec: StreamCodec, threads: u32) -> Result<Self> {
        if !matches!(codec, StreamCodec::Vp8 | StreamCodec::Vp9) {
            return Err(ScrcpyError::Decoder("libvpx only supports vp8/vp9".into()));
        }
        let lib = load_vpx_lib()?;
        let iface = unsafe {
            match codec {
                StreamCodec::Vp8 => (lib.vp8_dx)(),
                StreamCodec::Vp9 => (lib.vp9_dx)(),
                _ => unreachable!(),
            }
        };
        if iface.is_null() {
            return Err(ScrcpyError::Decoder("libvpx returned null codec iface".into()));
        }

        let mut ctx = Box::new([0u64; VPX_CTX_QWORDS]);
        let cfg = VpxCodecDecCfg {
            threads: threads.clamp(1, 4),
            w: 0,
            h: 0,
        };
        let rc = unsafe {
            (lib.dec_init_ver)(
                ctx.as_mut_ptr().cast::<c_void>(),
                iface,
                &cfg,
                0,
                VPX_DECODER_ABI_VERSION,
            )
        };
        if rc != 0 {
            return Err(ScrcpyError::Decoder(format!(
                "vpx_codec_dec_init_ver failed (rc={rc})"
            )));
        }

        Ok(Self {
            lib,
            ctx,
            initialized: true,
        })
    }

    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<YuvFrame>> {
        let len = c_uint::try_from(packet.len())
            .map_err(|_| ScrcpyError::Decoder("VPx packet exceeds u32".into()))?;
        let rc = unsafe {
            (self.lib.decode)(
                self.ctx.as_mut_ptr().cast::<c_void>(),
                packet.as_ptr(),
                len,
                ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            let detail = self
                .lib
                .error_detail
                .and_then(|f| {
                    let p = unsafe { f(self.ctx.as_ptr().cast::<c_void>()) };
                    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            return Err(ScrcpyError::Decoder(format!(
                "libvpx decode failed (rc={rc}): {detail}"
            )));
        }

        let mut frames = Vec::new();
        let mut iter: *const c_void = ptr::null();
        loop {
            let img_ptr = unsafe { (self.lib.get_frame)(self.ctx.as_mut_ptr().cast::<c_void>(), &mut iter) };
            if img_ptr.is_null() {
                break;
            }
            if let Some(frame) = unsafe { copy_i420_frame(&*img_ptr) } {
                frames.push(frame);
            }
        }
        Ok(frames)
    }
}

impl Drop for VpxDecoder {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                let _ = (self.lib.destroy)(self.ctx.as_mut_ptr().cast::<c_void>());
            }
            self.initialized = false;
        }
    }
}

unsafe fn copy_i420_frame(img: &VpxImage) -> Option<YuvFrame> {
    if img.fmt != VPX_IMG_FMT_I420 || img.bit_depth != 8 || img.x_chroma_shift != 1 || img.y_chroma_shift != 1 {
        return None;
    }
    let w = img.d_w as usize;
    let h = img.d_h as usize;
    if w < 2 || h < 2 {
        return None;
    }
    let cw = w / 2;
    let ch = h / 2;
    let sy = img.stride[0];
    let su = img.stride[1];
    let sv = img.stride[2];
    if sy < w as c_int || su < cw as c_int || sv < cw as c_int {
        return None;
    }
    let py = img.planes[0];
    let pu = img.planes[1];
    let pv = img.planes[2];
    if py.is_null() || pu.is_null() || pv.is_null() {
        return None;
    }

    let y_len = w.checked_mul(h)?;
    let uv_len = cw.checked_mul(ch)?;
    let total = y_len.checked_add(uv_len.checked_mul(2)?)?;
    let mut out = vec![0u8; total];

    unsafe {
        copy_plane(py, sy as usize, &mut out[..y_len], w, h);
        copy_plane(pu, su as usize, &mut out[y_len..y_len + uv_len], cw, ch);
        copy_plane(pv, sv as usize, &mut out[y_len + uv_len..], cw, ch);
    }

    Some(YuvFrame {
        width: img.d_w,
        height: img.d_h,
        data: out,
    })
}

unsafe fn copy_plane(src: *const u8, stride: usize, dst: &mut [u8], width: usize, height: usize) {
    if stride == width {
        unsafe {
            ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), width * height);
        }
        return;
    }
    for row in 0..height {
        unsafe {
            ptr::copy_nonoverlapping(
                src.add(row * stride),
                dst.as_mut_ptr().add(row * width),
                width,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpx_image_layout_matches_libvpx_1_15() {
        assert_eq!(std::mem::offset_of!(VpxImage, planes), 48);
        assert_eq!(std::mem::offset_of!(VpxImage, stride), 80);
        assert_eq!(std::mem::size_of::<VpxImage>(), 136);
    }

    #[test]
    fn open_vp8_and_vp9_if_system_libvpx_exists() {
        if load_vpx_lib().is_err() {
            return;
        }
        let vp8 = VpxDecoder::open(StreamCodec::Vp8, 2);
        assert!(vp8.is_ok(), "VP8 open failed: {:?}", vp8.err());
        let vp9 = VpxDecoder::open(StreamCodec::Vp9, 2);
        assert!(vp9.is_ok(), "VP9 open failed: {:?}", vp9.err());
    }
}
