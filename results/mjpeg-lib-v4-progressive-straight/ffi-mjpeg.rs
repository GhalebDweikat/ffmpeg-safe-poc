//! C entry points for the safe MJPEG (Motion JPEG) decoder.
//!
//! The decoder object holds no stream state (that is in the C decoder's
//! context, see `mjpeg-core`), only lookup tables and what it found in the
//! packet it is working on. A packet takes two calls: `mjpeg_rs_begin`,
//! which may say "give this packet to the C decoder", and, if the packet
//! has a frame header, `mjpeg_rs_finish` once the shim has a frame buffer.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicI32, Ordering};

use mjpeg_core::{Begin, Decoder, Finish, Params, Plane, Sof, State};

/// `mjpeg_rs_begin`: the packet is not for this port.
pub const MJPEG_RS_DELEGATE: i32 = 0;
/// `mjpeg_rs_begin`: a frame header was found; call `mjpeg_rs_finish`.
pub const MJPEG_RS_NEED_FRAME: i32 = 2;
/// `mjpeg_rs_finish`: the picture is to be output.
pub const MJPEG_RS_FRAME: i32 = 3;
/// Added to the error (1 invalid data, 2 not implemented) with which the C
/// decoder rejects the packet.
pub const MJPEG_RS_ERROR: i32 = 16;
pub const MJPEG_RS_BAD_ARGS: i32 = -1;
/// `mjpeg_rs_finish` was called out of order or with planes that do not
/// fit the frame header.
pub const MJPEG_RS_BUG: i32 = -2;

static SIMD_LEVEL: AtomicI32 = AtomicI32::new(2);

/// Test hook: which IDCT to use: 0 the portable one, 1 SSE2, 2 (the
/// default) AVX2 where the CPU has it and SSE2 otherwise.
#[no_mangle]
pub extern "C" fn mjpeg_rs_set_simd(level: i32) {
    SIMD_LEVEL.store(level, Ordering::Relaxed);
}

/// The size the shim must have for the shared state structure.
#[no_mangle]
pub extern "C" fn mjpeg_rs_state_size() -> usize {
    std::mem::size_of::<State>()
}

/// Returns null on failure.
#[no_mangle]
pub extern "C" fn mjpeg_rs_new() -> *mut Decoder {
    catch_unwind(|| Box::into_raw(Box::new(Decoder::new()))).unwrap_or(ptr::null_mut())
}

/// # Safety
/// `dec` must be null or a pointer from `mjpeg_rs_new` that has not been
/// freed.
#[no_mangle]
pub unsafe extern "C" fn mjpeg_rs_free(dec: *mut Decoder) {
    if !dec.is_null() {
        drop(Box::from_raw(dec));
    }
}

/// Look at a packet and process it up to its frame header.
///
/// Returns `MJPEG_RS_DELEGATE` (nothing was changed), `MJPEG_RS_NEED_FRAME`
/// (`st` is the state just before the header, `sof` describes the header),
/// or `MJPEG_RS_ERROR` + code (`st` is the state after the packet); or a
/// negative error.
///
/// # Safety
/// `dec` must be a live pointer from `mjpeg_rs_new`, not used by another
/// thread during the call; `pkt` must be valid for reads of `pkt_size`
/// bytes (or `pkt_size` is 0); `par`, `st` and `sof` must point to the
/// structures of those names, valid for reads and (`st`, `sof`) writes and
/// not aliased during the call.
#[no_mangle]
pub unsafe extern "C" fn mjpeg_rs_begin(
    dec: *mut Decoder,
    pkt: *const u8,
    pkt_size: usize,
    par: *const Params,
    st: *mut State,
    sof: *mut Sof,
) -> i32 {
    let (Some(dec), Some(par), Some(st), Some(sof)) = (dec.as_mut(), par.as_ref(), st.as_mut(), sof.as_mut()) else {
        return MJPEG_RS_BAD_ARGS;
    };
    if pkt_size > isize::MAX as usize {
        return MJPEG_RS_BAD_ARGS;
    }
    let pkt = crate::bytes(pkt, pkt_size);
    match catch_unwind(AssertUnwindSafe(|| dec.begin(pkt, par, st, sof))) {
        Ok(Begin::Delegate) => MJPEG_RS_DELEGATE,
        Ok(Begin::NeedFrame) => MJPEG_RS_NEED_FRAME,
        Ok(Begin::Done(err)) => MJPEG_RS_ERROR + err,
        Err(_) => crate::FFSAFE_PANIC,
    }
}

/// One plane of the frame: the visible samples, `stride * (h - 1) + w`
/// bytes.
#[repr(C)]
pub struct MjpegRsPlane {
    pub data: *mut u8,
    pub len: usize,
    pub stride: usize,
    pub w: usize,
    pub h: usize,
}

/// Decode the rest of the packet `mjpeg_rs_begin` stopped in onto the
/// frame the shim allocated. `st` receives the state after the packet.
///
/// Returns `MJPEG_RS_FRAME`, or `MJPEG_RS_ERROR` + code (the picture may
/// be partly written and is not output); or a negative error.
///
/// # Safety
/// As for `mjpeg_rs_begin`, with the same packet; in addition `planes`
/// must point to `nb_planes` plane descriptions, each of whose `data` is
/// valid for reads and writes of `len` bytes; the planes must not overlap
/// and must not be aliased during the call.
#[no_mangle]
pub unsafe extern "C" fn mjpeg_rs_finish(
    dec: *mut Decoder,
    pkt: *const u8,
    pkt_size: usize,
    par: *const Params,
    st: *mut State,
    planes: *const MjpegRsPlane,
    nb_planes: usize,
) -> i32 {
    let (Some(dec), Some(par), Some(st)) = (dec.as_mut(), par.as_ref(), st.as_mut()) else {
        return MJPEG_RS_BAD_ARGS;
    };
    if pkt_size > isize::MAX as usize || planes.is_null() || nb_planes == 0 || nb_planes > 4 {
        return MJPEG_RS_BAD_ARGS;
    }
    let pkt = crate::bytes(pkt, pkt_size);
    let desc = slice::from_raw_parts(planes, nb_planes);
    // No plane may be longer than a Rust slice can be, and no two may
    // share memory.
    for (i, p) in desc.iter().enumerate() {
        if p.data.is_null() || p.len == 0 || p.len > isize::MAX as usize {
            return MJPEG_RS_BAD_ARGS;
        }
        let (a0, a1) = (p.data as usize, (p.data as usize).wrapping_add(p.len));
        if a1 < a0 {
            return MJPEG_RS_BAD_ARGS;
        }
        for q in &desc[..i] {
            let (b0, b1) = (q.data as usize, q.data as usize + q.len);
            if a0 < b1 && b0 < a1 {
                return MJPEG_RS_BAD_ARGS;
            }
        }
    }
    let mut planes: Vec<Plane<'_>> = desc
        .iter()
        .map(|p| Plane { data: slice::from_raw_parts_mut(p.data, p.len), stride: p.stride, w: p.w, h: p.h })
        .collect();

    let result = catch_unwind(AssertUnwindSafe(|| {
        #[cfg(target_arch = "x86_64")]
        {
            let level = SIMD_LEVEL.load(Ordering::Relaxed);
            if level >= 2 && std::is_x86_feature_detected!("avx2") {
                // SAFETY: `finish_avx2` is safe code compiled for AVX2;
                // the only requirement for calling it is that the CPU
                // supports AVX2, which was checked just now.
                return unsafe { dec.finish_avx2(pkt, par, st, &mut planes) };
            }
            if level >= 1 && cfg!(target_feature = "sse2") {
                // SAFETY: `finish_sse2` is safe code compiled for SSE2;
                // the only requirement for calling it is that the CPU
                // supports SSE2, and this crate itself is compiled for
                // SSE2 (checked just above, at compile time), as all
                // x86-64 code is.
                return unsafe { dec.finish_sse2(pkt, par, st, &mut planes) };
            }
        }
        dec.finish_portable(pkt, par, st, &mut planes)
    }));
    match result {
        Ok(Finish::Frame) => MJPEG_RS_FRAME,
        Ok(Finish::Error(err)) => MJPEG_RS_ERROR + err,
        Ok(Finish::Bug) => MJPEG_RS_BUG,
        Err(_) => crate::FFSAFE_PANIC,
    }
}

/// The size of the ICC profile the last packet carried in full, or -1.
///
/// # Safety
/// `dec` must be a live pointer from `mjpeg_rs_new`.
#[no_mangle]
pub unsafe extern "C" fn mjpeg_rs_icc_size(dec: *const Decoder) -> i64 {
    let Some(dec) = dec.as_ref() else {
        return -1;
    };
    dec.icc_size().and_then(|n| i64::try_from(n).ok()).unwrap_or(-1)
}

/// Copy the ICC profile of the packet into `dst`, which must be exactly
/// `mjpeg_rs_icc_size` bytes. Returns 0, or a negative error.
///
/// # Safety
/// As for `mjpeg_rs_begin`, with the same packet; `dst` must be valid for
/// writes of `dst_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn mjpeg_rs_icc_copy(
    dec: *const Decoder,
    pkt: *const u8,
    pkt_size: usize,
    dst: *mut u8,
    dst_size: usize,
) -> i32 {
    let Some(dec) = dec.as_ref() else {
        return MJPEG_RS_BAD_ARGS;
    };
    if pkt_size > isize::MAX as usize || dst_size > isize::MAX as usize || (dst.is_null() && dst_size != 0) {
        return MJPEG_RS_BAD_ARGS;
    }
    let pkt = crate::bytes(pkt, pkt_size);
    let dst: &mut [u8] = if dst_size == 0 { &mut [] } else { slice::from_raw_parts_mut(dst, dst_size) };
    match catch_unwind(AssertUnwindSafe(|| dec.icc_copy(pkt, dst))) {
        Ok(true) => 0,
        Ok(false) => MJPEG_RS_BAD_ARGS,
        Err(_) => crate::FFSAFE_PANIC,
    }
}

/// Where EXIF payload number `index` of the last packet is. Returns 1 and
/// sets `pos` and `len`, or 0 if there are no more.
///
/// # Safety
/// `dec` must be a live pointer from `mjpeg_rs_new`; `pos` and `len` must
/// be valid for one write each.
#[no_mangle]
pub unsafe extern "C" fn mjpeg_rs_exif(dec: *const Decoder, index: usize, pos: *mut usize, len: *mut usize) -> i32 {
    let (Some(dec), Some(pos), Some(len)) = (dec.as_ref(), pos.as_mut(), len.as_mut()) else {
        return 0;
    };
    match dec.exif().get(index) {
        Some(&(p, l)) => {
            *pos = p;
            *len = l;
            1
        }
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use mjpeg_core::idct::{put_avx2, put_scalar, put_sse2};
    use mjpeg_core::Idct;

    /// The SSE2 block function and the portable one agree, for both kinds
    /// of IDCT, on small, large and extreme coefficients.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn sse2_matches_portable() {
        if !cfg!(target_feature = "sse2") {
            return;
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 40) as u32
        };
        for round in 0..300_000 {
            let mut coeffs = [0i16; 64];
            let fill = next() % 65;
            for _ in 0..fill {
                let v = match round % 4 {
                    0 => next() % 64,
                    1 => next() % 2048,
                    2 => next() % 65536,
                    _ => [0xffff, 0xfffe, 0x8000, 0x7fff, 1, 2][(next() % 6) as usize],
                };
                coeffs[(next() % 64) as usize] = v as i16;
            }
            for kind in [Idct::C, Idct::X86] {
                // SAFETY: this crate is compiled for SSE2 (checked above).
                let simd = unsafe { put_sse2(&coeffs, kind) };
                assert_eq!(simd, put_scalar(&coeffs, kind), "round {round} {kind:?} {coeffs:?}");
                if std::is_x86_feature_detected!("avx2") {
                    // SAFETY: the CPU has AVX2 (checked just now).
                    let simd = unsafe { put_avx2(&coeffs, kind) };
                    assert_eq!(simd, put_scalar(&coeffs, kind), "AVX2 round {round} {kind:?} {coeffs:?}");
                }
            }
        }
    }
}
