//! C entry points for the safe Sun AU demuxer.
//!
//! The demuxer shim (`shim/demux/au_rs.c`) does the I/O through FFmpeg's
//! avio functions and calls in here for every decision: the probe score,
//! what to read next while the header is parsed, the stream parameters and
//! metadata, the size of each packet, and the target of a seek.
//!
//! Every (pointer, length) pair is refused if the length is larger than
//! `isize::MAX` (no object can be that large, so such a length means the
//! caller's arithmetic went wrong), and every call into the core crate is
//! wrapped so that a panic is reported instead of unwinding into C.

use std::panic::{AssertUnwindSafe, UnwindSafe};
use std::sync::atomic::{AtomicU32, Ordering};

use au_demux_core::pcm::{self, Params};
use au_demux_core::{probe, HeaderError, HeaderReader, Step, MAX_READ};

pub const AU_RS_BAD_ARGS: i32 = -1;

const MAX_LEN: usize = isize::MAX as usize;

/// Panics caught so far. A panic is a bug in the port, and the shim cannot
/// always turn one into a result that differs from the C demuxer (a probe
/// has no error to return), so the fuzzer asks for this count.
static PANICS: AtomicU32 = AtomicU32::new(0);

/// Number of panics caught in this module since the program started.
#[no_mangle]
pub extern "C" fn au_rs_panics() -> u32 {
    PANICS.load(Ordering::Relaxed)
}

fn catch_unwind<T>(f: impl FnOnce() -> T + UnwindSafe) -> Result<T, ()> {
    std::panic::catch_unwind(f).map_err(|_| {
        PANICS.fetch_add(1, Ordering::Relaxed);
    })
}

/// `au_rs_header_step` actions.
pub const AU_RS_READ: i32 = 0;
pub const AU_RS_DONE: i32 = 1;
pub const AU_RS_ERROR: i32 = 2;

/// The probe score (0 to 100) for a file that starts with `len` bytes at
/// `buf`, or a negative error.
///
/// # Safety
/// `buf` must be valid for reads of `len` bytes, or `len` must be 0.
#[no_mangle]
pub unsafe extern "C" fn au_rs_probe(buf: *const u8, len: usize) -> i32 {
    if len > MAX_LEN || (buf.is_null() && len != 0) {
        return AU_RS_BAD_ARGS;
    }
    let buf = crate::bytes(buf, len);
    catch_unwind(|| probe(buf)).unwrap_or(crate::FFSAFE_PANIC)
}

/// The header reader, and the metadata entry whose bytes C is looking at.
pub struct AuRsHeader {
    reader: HeaderReader,
    tag: Option<(&'static str, Vec<u8>)>,
}

/// What the shim is to do next.
#[repr(C)]
pub struct AuRsStep {
    /// `AU_RS_READ`, `AU_RS_DONE` or `AU_RS_ERROR`.
    pub action: i32,
    /// `AU_RS_READ`: test for the end of the file before each byte.
    pub check_eof: i32,
    /// `AU_RS_READ`: number of bytes, at most `MAX_READ` (1024).
    pub n: i32,
    /// `AU_RS_ERROR`: 1 not an AU file, 2 negative data size, 3 file ends
    /// in the annotation, 4 unknown encoding, 5 unknown sample size,
    /// 6 invalid channel count, 7 invalid sample rate.
    pub error: i32,
    /// `AU_RS_ERROR`: the field that was refused, for the log.
    pub value: u32,
}

/// The stream the header describes.
#[repr(C)]
pub struct AuRsStream {
    /// Index into the shim's table of FFmpeg codec ids (`au_demux_core::Codec`).
    pub codec: i32,
    pub codec_tag: u32,
    pub channels: i32,
    pub sample_rate: i32,
    pub bits_per_coded_sample: i32,
    pub block_align: i32,
    pub bit_rate: i64,
    pub has_duration: i32,
    pub pts_wrap_bits: i32,
    pub duration: i64,
    pub start_time: i64,
    pub time_base_num: i32,
    pub time_base_den: i32,
}

/// A new header reader, or null.
#[no_mangle]
pub extern "C" fn au_rs_header_new() -> *mut AuRsHeader {
    match catch_unwind(|| Box::new(AuRsHeader { reader: HeaderReader::new(), tag: None })) {
        Ok(h) => Box::into_raw(h),
        Err(_) => std::ptr::null_mut(),
    }
}

/// # Safety
/// `h` must be null or a pointer from `au_rs_header_new` that has not been
/// freed.
#[no_mangle]
pub unsafe extern "C" fn au_rs_header_free(h: *mut AuRsHeader) {
    if !h.is_null() {
        drop(Box::from_raw(h));
    }
}

/// Hand over the bytes the previous step asked for (none on the first
/// call) and get the next step. `eof` is non-zero if the end of the file
/// was found where the previous step asked for it to be tested. Returns 0
/// and writes `*out`, or a negative error.
///
/// # Safety
/// `h` must be a live pointer from `au_rs_header_new`, not used by another
/// thread during the call; `data` must be valid for reads of `len` bytes
/// (or `len` is 0); `out` must be valid for one write.
#[no_mangle]
pub unsafe extern "C" fn au_rs_header_step(
    h: *mut AuRsHeader,
    data: *const u8,
    len: usize,
    eof: i32,
    out: *mut AuRsStep,
) -> i32 {
    let Some(h) = h.as_mut() else {
        return AU_RS_BAD_ARGS;
    };
    // No step asks for more than MAX_READ bytes.
    if out.is_null() || len > MAX_READ || (data.is_null() && len != 0) {
        return AU_RS_BAD_ARGS;
    }
    let data = crate::bytes(data, len);
    let step = match catch_unwind(AssertUnwindSafe(|| h.reader.step(data, eof != 0))) {
        Ok(step) => step,
        Err(_) => return crate::FFSAFE_PANIC,
    };
    let mut s = AuRsStep { action: AU_RS_ERROR, check_eof: 0, n: 0, error: 0, value: 0 };
    match step {
        Step::Read { n, check_eof } => {
            s.action = AU_RS_READ;
            s.check_eof = i32::from(check_eof);
            s.n = n as i32;
        }
        Step::Done => s.action = AU_RS_DONE,
        Step::Error(e) => {
            (s.error, s.value) = match e {
                HeaderError::NotAu => (1, 0),
                HeaderError::NegativeDataSize(v) => (2, v as u32),
                HeaderError::Eof => (3, 0),
                HeaderError::UnknownCodec(v) => (4, v),
                HeaderError::UnknownBitsPerSample => (5, 0),
                HeaderError::InvalidChannels(v) => (6, v),
                HeaderError::InvalidSampleRate(v) => (7, v),
            };
        }
        Step::Misuse => return AU_RS_BAD_ARGS,
    }
    out.write(s);
    0
}

/// The next metadata entry completed by the bytes handed over so far.
/// Returns 1 and writes the key and the value as (pointer, length) pairs
/// that stay valid until the next call with this reader, 0 if there is
/// none, or a negative error. Neither string contains a zero byte, and
/// neither is zero-terminated.
///
/// # Safety
/// `h` must be a live pointer from `au_rs_header_new`, not used by another
/// thread during the call; the four output pointers must each be valid
/// for one write.
#[no_mangle]
pub unsafe extern "C" fn au_rs_header_next_tag(
    h: *mut AuRsHeader,
    key: *mut *const u8,
    key_len: *mut usize,
    value: *mut *const u8,
    value_len: *mut usize,
) -> i32 {
    let Some(h) = h.as_mut() else {
        return AU_RS_BAD_ARGS;
    };
    if key.is_null() || key_len.is_null() || value.is_null() || value_len.is_null() {
        return AU_RS_BAD_ARGS;
    }
    h.tag = match catch_unwind(AssertUnwindSafe(|| h.reader.next_tag())) {
        Ok(tag) => tag,
        Err(_) => return crate::FFSAFE_PANIC,
    };
    match &h.tag {
        Some((k, v)) => {
            key.write(k.as_ptr());
            key_len.write(k.len());
            value.write(v.as_ptr());
            value_len.write(v.len());
            1
        }
        None => 0,
    }
}

/// The stream, after a step returned `AU_RS_DONE`. Returns 0 and writes
/// `*out`, or a negative error.
///
/// # Safety
/// `h` must be a live pointer from `au_rs_header_new`; `out` must be valid
/// for one write.
#[no_mangle]
pub unsafe extern "C" fn au_rs_header_stream(h: *const AuRsHeader, out: *mut AuRsStream) -> i32 {
    let Some(h) = h.as_ref() else {
        return AU_RS_BAD_ARGS;
    };
    if out.is_null() {
        return AU_RS_BAD_ARGS;
    }
    let Some(s) = h.reader.stream() else {
        return AU_RS_BAD_ARGS;
    };
    out.write(AuRsStream {
        codec: s.codec as i32,
        codec_tag: s.codec_tag,
        channels: s.channels,
        sample_rate: s.sample_rate,
        bits_per_coded_sample: s.bits_per_coded_sample,
        block_align: s.block_align,
        bit_rate: s.bit_rate,
        has_duration: i32::from(s.duration.is_some()),
        pts_wrap_bits: s.pts_wrap_bits,
        duration: s.duration.unwrap_or(0),
        start_time: s.start_time,
        time_base_num: s.time_base.0,
        time_base_den: s.time_base.1,
    });
    0
}

/// The size in bytes of the next packet, from the stream's parameters as
/// they are now: a positive number, 0 where the C helper refuses the
/// parameters (`AVERROR(EINVAL)`), or a negative error.
#[no_mangle]
pub extern "C" fn au_rs_packet_size(
    block_align: i32,
    bits_per_sample: i32,
    bit_rate: i64,
    sample_rate: i32,
    channels: i32,
) -> i32 {
    let p = Params { block_align, bits_per_sample, bit_rate, sample_rate, channels };
    match catch_unwind(|| pcm::default_packet_size(&p)) {
        Ok(Some(size)) if size > 0 => size,
        Ok(Some(_)) => AU_RS_BAD_ARGS,
        Ok(None) => 0,
        Err(_) => crate::FFSAFE_PANIC,
    }
}

/// Where a seek to `timestamp` lands. Returns 1 and writes the file
/// position to seek to and the stream's new current timestamp, 0 where
/// the C helper gives up before seeking (it returns -1), or a negative
/// error.
///
/// # Safety
/// `pos` and `dts` must each be valid for one write.
#[no_mangle]
pub unsafe extern "C" fn au_rs_seek(
    block_align: i32,
    bits_per_sample: i32,
    bit_rate: i64,
    sample_rate: i32,
    channels: i32,
    time_base_num: i32,
    time_base_den: i32,
    data_offset: i64,
    timestamp: i64,
    backward: i32,
    pos: *mut i64,
    dts: *mut i64,
) -> i32 {
    if pos.is_null() || dts.is_null() {
        return AU_RS_BAD_ARGS;
    }
    let p = Params { block_align, bits_per_sample, bit_rate, sample_rate, channels };
    match catch_unwind(|| pcm::seek(&p, (time_base_num, time_base_den), data_offset, timestamp, backward != 0)) {
        Ok(Some(t)) => {
            pos.write(t.pos);
            dts.write(t.dts);
            1
        }
        Ok(None) => 0,
        Err(_) => crate::FFSAFE_PANIC,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_through_the_c_interface() {
        let mut file = b".snd".to_vec();
        for v in [24u32 + 11, 1000, 3, 44100, 2] {
            file.extend_from_slice(&v.to_be_bytes());
        }
        file.extend_from_slice(b"title=Song\0");
        // SAFETY: every pointer is to a live local of the right type and
        // every length is that of the slice it comes with.
        unsafe {
            assert_eq!(au_rs_probe(file.as_ptr(), file.len()), 100);
            assert_eq!(au_rs_probe(file.as_ptr(), usize::MAX), AU_RS_BAD_ARGS);
            assert_eq!(au_rs_probe(std::ptr::null(), 0), 0);

            let h = au_rs_header_new();
            let mut step = AuRsStep { action: -1, check_eof: 0, n: 0, error: 0, value: 0 };
            let mut pos = 0;
            let mut len = 0;
            let mut tags = Vec::new();
            loop {
                assert_eq!(au_rs_header_step(h, file.as_ptr().add(pos), len, 0, &mut step), 0);
                pos += len;
                let (mut k, mut kl, mut v, mut vl) = (std::ptr::null(), 0, std::ptr::null(), 0);
                while au_rs_header_next_tag(h, &mut k, &mut kl, &mut v, &mut vl) == 1 {
                    tags.push((crate::bytes(k, kl).to_vec(), crate::bytes(v, vl).to_vec()));
                }
                if step.action != AU_RS_READ {
                    break;
                }
                len = step.n as usize;
            }
            assert_eq!(step.action, AU_RS_DONE);
            assert_eq!(pos, file.len());
            assert_eq!(tags, [(b"title".to_vec(), b"Song".to_vec())]);
            let mut s = std::mem::zeroed::<AuRsStream>();
            assert_eq!(au_rs_header_stream(h, &mut s), 0);
            assert_eq!((s.codec, s.codec_tag, s.channels, s.sample_rate), (2, 3, 2, 44100));
            assert_eq!((s.bits_per_coded_sample, s.block_align, s.bit_rate), (16, 4, 1_411_200));
            assert_eq!((s.has_duration, s.duration, s.start_time), (1, 250, 0));
            assert_eq!((s.time_base_num, s.time_base_den, s.pts_wrap_bits), (1, 44100, 64));
            // Using the reader after it finished is refused, as is a
            // length no step asked for.
            assert_eq!(au_rs_header_step(h, file.as_ptr(), 0, 0, &mut step), AU_RS_BAD_ARGS);
            assert_eq!(au_rs_header_step(h, file.as_ptr(), usize::MAX, 0, &mut step), AU_RS_BAD_ARGS);
            au_rs_header_free(h);

            let (mut p, mut d) = (0, 0);
            assert_eq!(au_rs_seek(4, 16, 1_411_200, 44100, 2, 1, 44100, 35, 44100, 0, &mut p, &mut d), 1);
            assert_eq!((p, d), (35 + 176_400, 44100));
            assert_eq!(au_rs_seek(0, 0, 0, 0, 0, 1, 44100, 35, 0, 0, &mut p, &mut d), 0);
        }
        assert_eq!(au_rs_packet_size(4, 16, 1_411_200, 44100, 2), 16384);
        assert_eq!(au_rs_packet_size(0, 16, 1_411_200, 44100, 2), 0);
    }
}
