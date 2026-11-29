//! Safe Rust port of part of FFmpeg's MJPEG decoder (`libavcodec/mjpegdec.c`,
//! `mjpegdec_common.c`): Huffman-coded sequential and progressive DCT
//! pictures of 8 bits (SOF0, SOF1, SOF2) with one, three or four
//! components, including the layouts whose planes the C decoder stretches
//! after decoding and the colour step it applies to CMYK and YCCK pictures.
//! Everything else in that file is
//! left to the C decoder: [`Decoder::begin`] looks at a whole packet first
//! and says "delegate" unless every marker in it, in the decoder state it
//! arrives in, is something this port reproduces exactly.
//!
//! The decoder state that lasts from packet to packet (tables, restart
//! interval, picture layout, ...) is not kept here. It lives in the C
//! decoder's own context, which the shim shares between this port and the C
//! code; [`State`] is the part of it this port reads and updates, copied in
//! before a packet and out after it. So whichever side decodes a packet
//! finds the state the C decoder alone would have had.

#![forbid(unsafe_code)]

mod cmyk;
pub mod huff;
pub mod idct;
mod prog;
mod scan;
mod stretch;
#[cfg(test)]
mod tests;

pub use idct::Idct;
pub use scan::Plane;

use huff::{count_codes, Table};

pub const ERR_INVALIDDATA: i32 = 1;
pub const ERR_PATCHWELCOME: i32 = 2;

const SOF0: u8 = 0xc0;
const SOF1: u8 = 0xc1;
const SOF2: u8 = 0xc2;
const SOF3: u8 = 0xc3;
const DHT: u8 = 0xc4;
const SOI: u8 = 0xd8;
const EOI: u8 = 0xd9;
const SOS: u8 = 0xda;
const DQT: u8 = 0xdb;
const DRI: u8 = 0xdd;
const APP0: u8 = 0xe0;
const APP1: u8 = 0xe1;
const APP2: u8 = 0xe2;
const APP3: u8 = 0xe3;
const APP15: u8 = 0xef;
const SOF55: u8 = 0xf7;
const LSE: u8 = 0xf8;
const COM: u8 = 0xfe;

/// The fields of `MJpegDecodeContext` (and three of `AVCodecContext`) that
/// this port reads or changes. The shim fills it from the C context before
/// a packet and writes it back afterwards; the layout is fixed and must
/// match `MjState` in `shim/mjpeg_rs.c`.
#[repr(C)]
#[derive(Clone)]
pub struct State {
    pub coefs_finished: [u64; 4],
    pub quant: [[u16; 64]; 4],
    pub qscale: [i32; 4],
    pub restart_interval: i32,
    pub width: i32,
    pub height: i32,
    pub bits: i32,
    pub nb_components: i32,
    pub component_id: [i32; 4],
    pub h_count: [i32; 4],
    pub v_count: [i32; 4],
    pub quant_index: [i32; 4],
    pub h_max: i32,
    pub v_max: i32,
    pub first_picture: i32,
    pub interlaced: i32,
    pub got_picture: i32,
    pub rgb: i32,
    pub lossless: i32,
    pub ls: i32,
    pub progressive: i32,
    pub nb_seq_component_scans: i32,
    pub cur_scan: i32,
    pub nb_components_sos: i32,
    pub ss: i32,
    pub se: i32,
    pub ah: i32,
    pub al: i32,
    pub mb_width: i32,
    pub mb_height: i32,
    pub comp_index: [i32; 4],
    pub dc_index: [i32; 4],
    pub ac_index: [i32; 4],
    pub nb_blocks: [i32; 4],
    pub h_scount: [i32; 4],
    pub v_scount: [i32; 4],
    pub quant_sindex: [i32; 4],
    pub cs_itu601: i32,
    pub adobe_transform: i32,
    /// `avctx->sample_aspect_ratio`.
    pub sar_num: i32,
    pub sar_den: i32,
    /// `avctx->profile`.
    pub profile: i32,
    // Only read here.
    pub pegasus_rct: i32,
    pub flipped: i32,
    pub orig_height: i32,
    /// `raw_huffman_lengths`, `raw_huffman_values`: [class][index].
    pub huff_len: [[[u8; 16]; 4]; 2],
    pub huff_val: [[[u8; 256]; 4]; 2],
    /// Whether the C decoder has (or would have) a table there.
    pub huff_valid: [[u8; 4]; 2],
    /// Set here for tables this port replaced; the shim rebuilds the C
    /// decoder's tables from the raw ones before the C code next runs.
    pub huff_dirty: [[u8; 4]; 2],
    /// Whether the C decoder has the table it uses for the AC scans of
    /// progressive pictures at each index (built from the same raw table
    /// as class 1; after a failed table definition it can exist when the
    /// class 1 table does not).
    pub huff_valid2: [u8; 4],
}

pub const STATE_SIZE: usize = 3056;
const _: () = assert!(core::mem::size_of::<State>() == STATE_SIZE);
const _: () = assert!(core::mem::offset_of!(State, huff_len) == 860);

/// What the caller asked of the decoder: options that do not change during
/// a packet.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Params {
    /// `err_recognition & AV_EF_EXPLODE`.
    pub explode: i32,
    /// Which IDCT FFmpeg would use for 8 bits: 0 the C one, 1 the x86-64
    /// assembly, anything else one that is not ported.
    pub idct: i32,
    pub lowres: i32,
    /// `skip_frame == AVDISCARD_ALL`.
    pub skip_all: i32,
    /// A codec tag with special handling (AVRn, AVDJ, MTSJ).
    pub special_tag: i32,
    /// `codec_tag != 0`.
    pub has_tag: i32,
    /// A hardware decoder is attached.
    pub hwaccel: i32,
}

pub const PIX_GRAY8: i32 = 0;
pub const PIX_YUV444: i32 = 1;
pub const PIX_YUV422: i32 = 2;
pub const PIX_YUV420: i32 = 3;
pub const PIX_YUV411: i32 = 4;
pub const PIX_YUV440: i32 = 5;
pub const PIX_GBRP: i32 = 6;
/// Four planes of the picture's size; the components are decoded into them
/// in order.
pub const PIX_GBRAP: i32 = 7;
pub const PIX_YUVA444: i32 = 8;
/// As `PIX_YUV420` with a fourth plane of the picture's size.
pub const PIX_YUVA420: i32 = 9;

/// A frame header this port accepts: what `ff_mjpeg_decode_sof` would
/// conclude from it. The shim acts on it (dimensions, pixel format, frame
/// buffer).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Sof {
    pub width: i32,
    pub height: i32,
    pub nb_components: i32,
    /// One of the `PIX_*` values.
    pub pix_fmt: i32,
    /// The C decoder sets `color_range` for this format (from the
    /// `CS=ITU601` comment flag).
    pub set_range: i32,
    pub size_change: i32,
    pub profile: i32,
    pub h_max: i32,
    pub v_max: i32,
    pub component_id: [i32; 4],
    pub h_count: [i32; 4],
    pub v_count: [i32; 4],
    pub quant_index: [i32; 4],
    /// SOF2.
    pub progressive: i32,
    /// `upscale_h`, `upscale_v` of the C decoder: per plane, how the
    /// finished picture is stretched (0 not at all; horizontally 1, 2 or 4
    /// for a component coded at a half, a third or a quarter of the plane's
    /// width; vertically 1 or 2 for half or two thirds of its height).
    pub upscale_h: [u8; 4],
    pub upscale_v: [u8; 4],
}

pub const SOF_SIZE: usize = 112;
const _: () = assert!(core::mem::size_of::<Sof>() == SOF_SIZE);

pub const MAX_EXIF: usize = 8;

/// Side information found in the packet.
#[derive(Default, Clone)]
struct Info {
    sof_seen: bool,
    icc_num: u32,
    icc_read: u32,
    /// (position, length) of each part of the ICC profile, by sequence
    /// number.
    icc: Vec<Option<(usize, usize)>>,
    /// (position, length) of each EXIF payload, in order.
    exif: Vec<(usize, usize)>,
}

/// What [`Decoder::begin`] found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Begin {
    /// Not for this port: give the packet to the C decoder. Nothing was
    /// changed.
    Delegate,
    /// The packet was processed completely and holds no picture. The value
    /// is the error the C decoder returns (`ERR_*`).
    Done(i32),
    /// The packet has a frame header. The state is as it was just before
    /// it; the caller applies the header, gets a frame buffer, and calls
    /// [`Decoder::finish`].
    NeedFrame,
}

/// What [`Decoder::finish`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Finish {
    /// The picture is complete (as far as the C decoder would complete
    /// it) and is to be output.
    Frame,
    /// No picture; the error the C decoder returns (`ERR_*`).
    Error(i32),
    /// Called out of order, or with planes that do not fit the header.
    Bug,
}

enum Stop {
    Delegate,
    Done { err: i32, got_frame: bool },
    Sof { sof: Sof, resume: usize },
    Bug,
}

struct Pending {
    st: Box<State>,
    sof: Sof,
    resume: usize,
    pkt_len: usize,
}

#[derive(Default)]
pub struct Decoder {
    /// This port's own lookup tables: [class][index], rebuilt from the raw
    /// tables of the state when those change.
    tables: [[Table; 4]; 2],
    /// The AC tables as progressive scans read them (plain symbols).
    tables2: [Table; 4],
    /// The coefficients of a progressive picture.
    store: prog::Store,
    unesc: Vec<u8>,
    info: Info,
    pending: Option<Pending>,
    /// How the picture being decoded is stretched when it is finished
    /// (`upscale_h`, `upscale_v` of its frame header).
    upscale: ([u8; 4], [u8; 4]),
    /// Its `PIX_*` format.
    pix_fmt: i32,
}

/// `GetByteContext` with the unchecked readers: bytes after the end of the
/// packet read as zero, which is what FFmpeg's padding holds.
struct Bytes<'a> {
    buf: &'a [u8],
    pos: usize,
    start: usize,
}

impl Bytes<'_> {
    fn u8(&mut self) -> u32 {
        let v = self.buf.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        u32::from(v)
    }
    fn be16(&mut self) -> u32 {
        self.u8() << 8 | self.u8()
    }
    fn be24(&mut self) -> u32 {
        self.be16() << 8 | self.u8()
    }
    fn be32(&mut self) -> u32 {
        self.be16() << 16 | self.be16()
    }
    fn peek_u8(&self) -> u32 {
        u32::from(self.buf.get(self.pos).copied().unwrap_or(0))
    }
    fn peek_be32(&self) -> u32 {
        (0..4).fold(0, |v, k| v << 8 | u32::from(self.buf.get(self.pos + k).copied().unwrap_or(0)))
    }
    fn skip(&mut self, n: i32) {
        self.pos += n.max(0) as usize;
    }
    /// `bytestream2_get_bytes_left`: negative after reading past the end.
    fn left(&self) -> i64 {
        self.buf.len() as i64 - self.pos as i64
    }
    fn tell(&self) -> usize {
        self.pos - self.start
    }
}

/// `mjpeg_parse_len`: the length of a marker segment without its two
/// length bytes, or `None` if it does not fit.
fn parse_len(g: &mut Bytes<'_>) -> Option<i32> {
    let len = g.be16() as i32;
    if len < 2 || g.left() < i64::from(len - 2) {
        return None;
    }
    Some(len - 2)
}

/// `ff_mjpeg_find_marker`: the next marker (0xC0 to 0xFE) at or after
/// `*pos`, which is moved past it; -1 and the end if there is none.
fn find_marker(buf: &[u8], pos: &mut usize) -> i32 {
    let end = buf.len();
    let mut p = *pos;
    while let Some(i) = scan::find_ff(buf, p) {
        p = i + 1;
        while p < end {
            let val = buf[p];
            p += 1;
            if val != 0xff {
                if (SOF0..=COM).contains(&val) {
                    *pos = p;
                    return i32::from(val);
                }
                break;
            }
        }
    }
    *pos = end;
    -1
}

/// `ff_mjpeg_decode_dqt`.
fn dqt(st: &mut State, par: &Params, g: &mut Bytes<'_>) -> Result<(), i32> {
    let mut len = parse_len(g).ok_or(ERR_INVALIDDATA)?;
    while len >= 65 {
        let b = g.u8();
        let pr = (b >> 4) as i32;
        if pr > 1 {
            return Err(ERR_INVALIDDATA);
        }
        if len < 1 + 64 * (1 + pr) {
            return Err(ERR_INVALIDDATA);
        }
        let index = (b & 0x0f) as usize;
        if index >= 4 {
            return Err(ERR_INVALIDDATA);
        }
        for i in 0..64 {
            let q = if pr != 0 { g.be16() } else { g.u8() };
            st.quant[index][i] = q as u16;
            if q == 0 && par.explode != 0 {
                return Err(ERR_INVALIDDATA);
            }
        }
        st.qscale[index] = i32::from(st.quant[index][1].max(st.quant[index][8])) >> 1;
        len -= 1 + 64 * (1 + pr);
    }
    Ok(())
}

enum DhtError {
    /// The segment is malformed; the tables before the fault are in place.
    Invalid,
    /// Code lengths the C table builder rejects.
    Unbuildable,
}

/// `ff_mjpeg_decode_dht`.
fn dht(st: &mut State, g: &mut Bytes<'_>) -> Result<(), DhtError> {
    let mut len = parse_len(g).ok_or(DhtError::Invalid)?;
    while len > 0 {
        if len < 17 {
            return Err(DhtError::Invalid);
        }
        let b = g.u8();
        let class = (b >> 4) as usize;
        if class >= 2 {
            return Err(DhtError::Invalid);
        }
        let index = (b & 0x0f) as usize;
        if index >= 4 {
            return Err(DhtError::Invalid);
        }
        let mut bits = [0u8; 16];
        let mut n = 0i32;
        for b in bits.iter_mut() {
            *b = g.u8() as u8;
            n += i32::from(*b);
        }
        len -= 17;
        if len < n || n > 256 {
            return Err(DhtError::Invalid);
        }
        let mut vals = [0u8; 256];
        for v in vals.iter_mut().take(n as usize) {
            *v = g.u8() as u8;
        }
        len -= n;
        if count_codes(&bits).is_none() {
            return Err(DhtError::Unbuildable);
        }
        st.huff_len[class][index] = bits;
        st.huff_val[class][index] = vals;
        st.huff_valid[class][index] = 1;
        if class == 1 {
            st.huff_valid2[index] = 1;
        }
        st.huff_dirty[class][index] = 1;
    }
    Ok(())
}

/// What the C decoder does with a comment.
enum Comment {
    Ok,
    /// Its length is wrong: the packet is rejected.
    Invalid,
    /// It switches on something this port leaves to C.
    Delegate,
}

/// `mjpeg_decode_com`.
fn com(st: &mut State, par: &Params, g: &mut Bytes<'_>) -> Comment {
    let Some(len) = parse_len(g) else {
        return Comment::Invalid;
    };
    if len == 0 {
        return Comment::Ok;
    }
    let len = len as usize;
    let Some(text) = g.buf.get(g.pos..g.pos + len) else {
        return Comment::Delegate;
    };
    g.pos += len;
    // A C string: one trailing newline is dropped, and it ends at the
    // first zero byte.
    let text = if text[len - 1] == b'\n' { &text[..len - 1] } else { text };
    let text = text.split(|&b| b == 0).next().unwrap_or(&[]);
    if text.starts_with(b"AVID") {
        Comment::Delegate
    } else if text == b"CS=ITU601" {
        st.cs_itu601 = 1;
        Comment::Ok
    } else if (text.starts_with(b"Intel(R) JPEG Library, version 1") && par.has_tag != 0)
        || text.starts_with(b"Metasoft MJPEG Codec")
        || text == b"MULTISCOPE II"
    {
        Comment::Delegate
    } else {
        Comment::Ok
    }
}

/// `mjpeg_decode_app`. `Err` for segments that set something this port
/// leaves to C.
fn app(st: &mut State, par: &Params, info: &mut Info, g: &mut Bytes<'_>, code: u8) -> Result<(), ()> {
    const fn tag(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }
    let Some(mut len) = parse_len(g) else {
        return Ok(());
    };
    if len < 4 {
        if par.explode == 0 {
            g.skip(len);
        }
        return Ok(());
    }
    let mut id = g.be32();
    len -= 4;

    'out: {
        if id == tag(b"AVI1") {
            if len < 1 {
                break 'out;
            }
            g.u8();
            len -= 1;
            break 'out;
        }
        if id == tag(b"JFIF") {
            if len < 8 {
                break 'out;
            }
            g.skip(4);
            st.sar_num = g.be16() as i32;
            st.sar_den = g.be16() as i32;
            if st.sar_num <= 0 || st.sar_den <= 0 {
                st.sar_num = 0;
                st.sar_den = 1;
            }
            len -= 8;
            if len >= 2 {
                let t_w = g.u8() as i32;
                let t_h = g.u8() as i32;
                // The thumbnail is taken off the length but not skipped:
                // the search for the next marker goes on inside it.
                if t_w != 0 && t_h != 0 && len - 10 - t_w * t_h * 3 > 0 {
                    len -= t_w * t_h * 3;
                }
                len -= 2;
            }
            break 'out;
        }
        if id == tag(b"Adob") && len >= 8 && g.peek_u8() == u32::from(b'e') && g.peek_be32() != tag(b"e_CM") {
            g.skip(7);
            st.adobe_transform = g.u8() as i32;
            len -= 8;
            break 'out;
        }
        if id == tag(b"LJIF") {
            return Err(());
        }
        // "colr" and "xfrm", compared as little-endian words.
        if (id == tag(b"rloc") || id == tag(b"mrfx")) && len > 0 {
            return Err(());
        }
        if code == APP3 && id == tag(b"_JPS") && len >= 10 {
            return Err(());
        }
        if code == APP1 && id == tag(b"Exif") && len >= 2 {
            g.skip(2);
            len -= 2;
            // Parsed later by FFmpeg's EXIF reader. Whatever it makes of
            // the bytes, the whole segment is consumed.
            if info.exif.len() >= MAX_EXIF {
                return Err(());
            }
            info.exif.push((g.pos, len as usize));
            break 'out;
        }
        if code == APP1 && len > 0x28 - 8 {
            id = g.be32();
            len -= 4;
        }
        if code == APP2 && id == tag(b"ICC_") && len >= 10 {
            let id1 = g.be32();
            let id2 = g.be24();
            len -= 7;
            if id1 != tag(b"PROF") || id2 != 0x49_4c_45 {
                break 'out;
            }
            g.skip(1);
            let seqno = g.u8();
            len -= 2;
            if seqno == 0 {
                break 'out;
            }
            let nummarkers = g.u8();
            len -= 1;
            if nummarkers == 0 || (info.icc_num != 0 && nummarkers != info.icc_num) || seqno > nummarkers {
                break 'out;
            }
            if info.icc_num == 0 {
                info.icc = vec![None; nummarkers as usize];
                info.icc_num = nummarkers;
            }
            let entry = &mut info.icc[seqno as usize - 1];
            if entry.is_some() {
                break 'out;
            }
            *entry = Some((g.pos, len as usize));
            g.skip(len);
            len = 0;
            info.icc_read += 1;
        }
    }
    if len > 0 {
        g.skip(len);
    }
    Ok(())
}

/// The pixel format `ff_mjpeg_decode_sof` chooses for 8-bit, non-lossless
/// pictures, whether it sets the colour range, and how it stretches each
/// plane after decoding (`upscale_h`, `upscale_v`). `None` for every layout
/// it refuses (all those of two components among them).
#[allow(clippy::type_complexity)]
fn pix_fmt(h: &[i32; 4], v: &[i32; 4], ids: &[i32; 4], adobe_transform: i32) -> Option<(i32, bool, [u8; 4], [u8; 4])> {
    let n = |x: i32| (x as u32) & 0xf;
    let mut id = n(h[0]) << 28 | n(v[0]) << 24 | n(h[1]) << 20 | n(v[1]) << 16 | n(h[2]) << 12 | n(v[2]) << 8
        | n(h[3]) << 4
        | n(v[3]);
    if id & 0xD0D0_D0D0 == 0 {
        id -= (id & 0xF0F0_F0F0) >> 1;
    }
    if id & 0x0D0D_0D0D == 0 {
        id -= (id & 0x0F0F_0F0F) >> 1;
    }
    // A factor of 1 next to a factor of 2 in the component it is compared
    // with: that plane is stretched by two in that direction. Nibble `i`
    // of the id belongs to component `3 - i / 2`, which is `j / 2`.
    let (mut up_h, mut up_v) = ([0u8; 4], [0u8; 4]);
    for i in 0..8u32 {
        let j = 6 + (i & 1) - (i & 6);
        let is = (id >> (4 * i)) & 0xF;
        let mut js = (id >> (4 * j)) & 0xF;
        if is == 1 && js != 2 && !(2..=5).contains(&i) {
            js = (id >> (8 + 4 * (i & 1))) & 0xF;
        }
        if is == 1 && js != 2 && !(2..=5).contains(&i) {
            js = (id >> (16 + 4 * (i & 1))) & 0xF;
        }
        if is == 1 && js == 2 {
            if i & 1 != 0 {
                up_h[(j / 2) as usize & 3] = 1;
            } else {
                up_v[(j / 2) as usize & 3] = 1;
            }
        }
    }
    let is_rgb = ids[0] == i32::from(b'R') && ids[1] == i32::from(b'G') && ids[2] == i32::from(b'B');
    let rgb_or_yuv444 = if adobe_transform == 0 || is_rgb { (PIX_GBRP, false) } else { (PIX_YUV444, true) };
    let (fmt, set_range) = match id {
        0x1111_1100 => rgb_or_yuv444,
        // Four components. With Adobe transform 0 they are taken as they
        // are (C, M, Y, K); otherwise as Y, Cb, Cr and a fourth plane.
        0x1111_1111 => {
            if adobe_transform == 0 {
                (PIX_GBRAP, false)
            } else {
                (PIX_YUVA444, true)
            }
        }
        // The second and third at half size in both directions: stretched
        // to full size for transforms 0 and 2, left as 4:2:0 chroma for any
        // other. (A fourth component at half size is always stretched: the
        // loop above has set its flags.)
        0x2211_1122 | 0x2211_1111 => {
            if adobe_transform == 0 || adobe_transform == 2 {
                (up_h[1], up_h[2]) = (1, 1);
                (up_v[1], up_v[2]) = (1, 1);
            }
            match adobe_transform {
                0 => (PIX_GBRAP, false),
                2 => (PIX_YUVA444, true),
                _ => (PIX_YUVA420, true),
            }
        }
        0x1141_2100 if is_rgb => {
            (up_h[0], up_h[1], up_h[2]) = (4, 0, 1);
            (PIX_GBRP, false)
        }
        0x1212_1100 | 0x2212_2100 | 0x2121_1100 | 0x2111_2100 | 0x2221_1200 | 0x2222_1100 | 0x2211_2200
        | 0x1122_2200 => rgb_or_yuv444,
        0x1100_0000 | 0x1300_0000 | 0x1400_0000 | 0x3100_0000 | 0x3300_0000 | 0x3400_0000 | 0x4100_0000
        | 0x4300_0000 | 0x4400_0000 => (PIX_GRAY8, false),
        0x1211_1100 | 0x1412_1200 | 0x1411_1100 | 0x2221_1100 | 0x2211_2100 => {
            if is_rgb || id == 0x1411_1100 {
                (up_v[1], up_v[2]) = (1, 1);
            }
            if is_rgb {
                (PIX_GBRP, false)
            } else {
                (PIX_YUV440, true)
            }
        }
        0x2111_1100 => {
            if is_rgb {
                (up_h[1], up_h[2]) = (1, 1);
                (PIX_GBRP, false)
            } else {
                (PIX_YUV422, true)
            }
        }
        0x1131_1100 if is_rgb => {
            (up_h[0], up_h[2]) = (2, 2);
            (PIX_GBRP, false)
        }
        0x3111_1100 => {
            (up_h[1], up_h[2]) = (2, 2);
            (PIX_YUV444, true)
        }
        0x2212_1100 | 0x2211_1200 | 0x4121_1100 => (PIX_YUV422, true),
        0x2211_1100 | 0x2311_1100 | 0x4211_1100 | 0x2411_1100 => {
            match id {
                0x4211_1100 => (up_h[1], up_h[2]) = (1, 1),
                0x2411_1100 => (up_v[1], up_v[2]) = (1, 1),
                0x2311_1100 => (up_v[1], up_v[2]) = (2, 2),
                _ => {}
            }
            (PIX_YUV420, true)
        }
        0x4111_1100 => (PIX_YUV411, true),
        _ => return None,
    };
    Some((fmt, set_range, up_h, up_v))
}

/// log2 of the chroma subsampling of a `PIX_*` format.
pub fn chroma_shift(pix_fmt: i32) -> (u32, u32) {
    match pix_fmt {
        PIX_YUV422 => (1, 0),
        PIX_YUV420 | PIX_YUVA420 => (1, 1),
        PIX_YUV411 => (2, 0),
        PIX_YUV440 => (0, 1),
        _ => (0, 0),
    }
}

/// Four components with the ids 'C', 'M', 'Y', 'K': the C decoder then
/// sets the Adobe transform to 0, whatever an Adobe segment said before.
fn names_cmyk(sof: &Sof) -> bool {
    sof.nb_components == 4 && sof.component_id == [b'C', b'M', b'Y', b'K'].map(i32::from)
}

/// The first part of `ff_mjpeg_decode_sof`, up to the point where it
/// allocates the picture, for the headers this port accepts. `None` for
/// every other header, valid or not.
fn parse_sof(st: &State, pkt_len: usize, g: &mut Bytes<'_>, profile: i32) -> Option<Sof> {
    let progressive = profile == i32::from(SOF2);
    let mut len = parse_len(g)?;
    if len < 6 {
        return None;
    }
    let bits = g.u8();
    if bits != 8 || st.pegasus_rct != 0 {
        return None;
    }
    let height = g.be16() as i32;
    let width = g.be16() as i32;
    // av_image_check_size
    let stride = 8 * i64::from(width) + 128 * 8;
    if width <= 0 || height <= 0 || stride >= i64::from(i32::MAX) || stride * (i64::from(height) + 128) >= i64::from(i32::MAX) {
        return None;
    }
    // A valid frame requires at least 1 bit for DC + 1 bit for AC for each 8x8 block.
    if !progressive && pkt_len != 0 && i64::from((width + 7) / 8) * i64::from((height + 7) / 8) > pkt_len as i64 * 4 {
        return None;
    }
    let nb = g.u8() as i32;
    if nb <= 0 || nb > 4 {
        return None;
    }
    len -= 6;
    if len != 3 * nb {
        return None;
    }
    let mut sof = Sof {
        width,
        height,
        nb_components: nb,
        profile,
        h_max: 1,
        v_max: 1,
        progressive: i32::from(progressive),
        ..Sof::default()
    };
    for i in 0..nb as usize {
        sof.component_id[i] = g.u8() as i32;
        let b = g.u8() as i32;
        sof.h_count[i] = b >> 4;
        sof.v_count[i] = b & 0x0f;
        sof.h_max = sof.h_max.max(sof.h_count[i]);
        sof.v_max = sof.v_max.max(sof.v_count[i]);
        sof.quant_index[i] = g.u8() as i32;
        if sof.quant_index[i] >= 4 || sof.h_count[i] == 0 || sof.v_count[i] == 0 {
            return None;
        }
    }
    let size_change = width != st.width
        || height != st.height
        || st.bits != 8
        || st.h_count != sof.h_count
        || st.v_count != sof.v_count;
    sof.size_change = i32::from(size_change);
    // A first picture much lower than the stream's height is taken for one
    // field of an interlaced picture.
    if size_change && st.first_picture != 0 && st.orig_height != 0 && height < st.orig_height.wrapping_mul(3) / 4 {
        return None;
    }
    // The component ids as the C decoder has them when it chooses the
    // format: the new ones, and beyond them those of earlier headers.
    let mut ids = st.component_id;
    ids[..nb as usize].copy_from_slice(&sof.component_id[..nb as usize]);
    let adobe_transform = if names_cmyk(&sof) { 0 } else { st.adobe_transform };
    let (fmt, set_range, up_h, up_v) = pix_fmt(&sof.h_count, &sof.v_count, &ids, adobe_transform)?;
    sof.pix_fmt = fmt;
    sof.set_range = i32::from(set_range);
    sof.upscale_h = up_h;
    sof.upscale_v = up_v;
    Some(sof)
}

/// What `ff_mjpeg_decode_sof` (and the caller's switch) change in the
/// state for a header [`parse_sof`] accepted, when the picture could be
/// allocated.
fn apply_sof(st: &mut State, sof: &Sof) {
    st.profile = sof.profile;
    st.lossless = 0;
    st.ls = 0;
    st.progressive = sof.progressive;
    st.cur_scan = 0;
    st.nb_components = sof.nb_components;
    st.nb_seq_component_scans = 0;
    st.h_max = sof.h_max;
    st.v_max = sof.v_max;
    for i in 0..sof.nb_components as usize {
        st.component_id[i] = sof.component_id[i];
        st.quant_index[i] = sof.quant_index[i];
    }
    if names_cmyk(sof) {
        st.adobe_transform = 0;
    }
    if sof.size_change != 0 {
        st.width = sof.width;
        st.height = sof.height;
        st.bits = 8;
        st.h_count = sof.h_count;
        st.v_count = sof.v_count;
        st.interlaced = 0;
        st.first_picture = 0;
    }
    st.rgb = 0;
    st.got_picture = 1;
    if sof.progressive != 0 {
        st.coefs_finished = [0; 4];
    }
}

/// The header of a scan: `ff_mjpeg_decode_sos` up to the point where it
/// decodes the data.
fn sos_header(st: &mut State, g: &mut Bytes<'_>) -> Result<(), i32> {
    if st.got_picture == 0 {
        return Err(ERR_INVALIDDATA);
    }
    let len = parse_len(g).ok_or(ERR_INVALIDDATA)?;
    if len < 1 {
        return Err(ERR_INVALIDDATA);
    }
    st.nb_components_sos = g.u8() as i32;
    let n = st.nb_components_sos;
    if n == 0 || n > 4 {
        return Err(ERR_PATCHWELCOME);
    }
    if len != 4 + 2 * n {
        return Err(ERR_INVALIDDATA);
    }
    for i in 0..n as usize {
        let id = g.u8() as i32;
        let nb = st.nb_components.clamp(0, 4) as usize;
        let index = st.component_id[..nb].iter().position(|&c| c == id).ok_or(ERR_INVALIDDATA)?;
        st.quant_sindex[i] = st.quant_index[index];
        st.nb_blocks[i] = st.h_count[index] * st.v_count[index];
        st.h_scount[i] = st.h_count[index];
        st.v_scount[i] = st.v_count[index];
        st.comp_index[i] = index as i32;
        let b = g.u8() as i32;
        st.dc_index[i] = b >> 4;
        st.ac_index[i] = b & 0x0f;
        if st.dc_index[i] >= 4 || st.ac_index[i] >= 4 {
            return Err(ERR_INVALIDDATA);
        }
        // For a progressive picture C tests the AC table of the first
        // component of the scan, whichever component this is.
        let ac_ok = if st.progressive != 0 {
            st.huff_valid2[st.ac_index[0] as usize & 3]
        } else {
            st.huff_valid[1][st.ac_index[i] as usize]
        };
        if st.huff_valid[0][st.dc_index[i] as usize] == 0 || ac_ok == 0 {
            return Err(ERR_INVALIDDATA);
        }
    }
    st.ss = g.u8() as i32;
    st.se = g.u8() as i32;
    let b = g.u8() as i32;
    st.ah = b >> 4;
    st.al = b & 0x0f;

    if n > 1 {
        // Interleaved.
        st.mb_width = (st.width + st.h_max * 8 - 1) / (st.h_max * 8);
        st.mb_height = (st.height + st.v_max * 8 - 1) / (st.v_max * 8);
    } else {
        let h = st.h_max / st.h_scount[0].max(1);
        let v = st.v_max / st.v_scount[0].max(1);
        st.mb_width = (st.width + h * 8 - 1) / (h * 8).max(1);
        st.mb_height = (st.height + v * 8 - 1) / (v * 8).max(1);
        st.nb_blocks[0] = 1;
        st.h_scount[0] = 1;
        st.v_scount[0] = 1;
    }
    if st.progressive == 0 {
        st.nb_seq_component_scans += n;
        if st.nb_seq_component_scans > st.nb_components {
            return Err(ERR_INVALIDDATA);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Look at every marker of the packet without decoding anything, to
    /// find out whether it is for this port.
    Classify,
    /// Process the packet up to its frame header.
    Headers,
    /// Process the rest, decoding the scans.
    Decode,
}

/// Whether the decoder, as configured and in the state it is in, is one
/// this port stands in for at all.
fn supported(st: &State, par: &Params, pkt_len: usize) -> bool {
    (par.idct == 0 || par.idct == 1)
        && par.lowres == 0
        && par.special_tag == 0
        && par.hwaccel == 0
        && st.interlaced == 0
        && st.got_picture == 0
        && st.flipped == 0
        && st.pegasus_rct == 0
        && pkt_len <= (i32::MAX / 8) as usize
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// What happens at the end of a picture, output or not: a progressive
    /// picture that had at least one scan is transformed. (A picture that
    /// is output is then stretched, see `stretch.rs`.)
    #[inline(always)]
    fn end_picture(
        &mut self,
        st: &State,
        par: &Params,
        planes: &mut [Plane<'_>],
        put: &impl Fn(&[i16; 64]) -> [u64; 8],
    ) {
        if st.progressive != 0 && st.cur_scan != 0 && st.got_picture != 0 {
            let kind = if par.idct == 1 { Idct::X86 } else { Idct::C };
            prog::idct_pass(st, &self.store, planes, kind, put);
        }
    }

    /// The last step for a picture of four components that is output, after
    /// the stretching: CMYK and YCCK are multiplied out (`cmyk.rs`). The
    /// format is the one chosen at the frame header; the transform is the
    /// one in force now, which an Adobe segment after the frame header may
    /// have changed.
    fn colour_step(&self, st: &State, planes: &mut [Plane<'_>]) {
        match (self.pix_fmt, st.adobe_transform) {
            (PIX_GBRAP, 0) => cmyk::cmyk(planes),
            (PIX_YUVA444, 2) => cmyk::ycck(planes),
            _ => {}
        }
    }

    /// The loop of `ff_mjpeg_decode_frame_from_buf` from position `start`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        st: &mut State,
        par: &Params,
        pkt: &[u8],
        start: usize,
        mode: Mode,
        planes: &mut [Plane<'_>],
        put: &impl Fn(&[i16; 64]) -> [u64; 8],
    ) -> Stop {
        let mut pos = start;
        while pos < pkt.len() {
            let code = find_marker(pkt, &mut pos);
            if code < 0 {
                break;
            }
            let code = code as u8;
            let mut g = Bytes { buf: pkt, pos, start: pos };

            match code {
                APP0..=APP15 => {
                    if app(st, par, &mut self.info, &mut g, code).is_err() {
                        return Stop::Delegate;
                    }
                }
                COM => match com(st, par, &mut g) {
                    Comment::Ok => {}
                    Comment::Invalid => return Stop::Done { err: ERR_INVALIDDATA, got_frame: false },
                    Comment::Delegate => return Stop::Delegate,
                },
                DQT => {
                    if let Err(err) = dqt(st, par, &mut g) {
                        return Stop::Done { err, got_frame: false };
                    }
                }
                _ => {}
            }

            if matches!(code, SOF55 | LSE) {
                return Stop::Delegate;
            }
            // With skip_frame = all the C decoder looks at nothing but
            // the segments above and frame headers; the search for the
            // next marker goes on right behind every other marker.
            if par.skip_all != 0 && !matches!(code, SOF0 | SOF1 | SOF2 | SOF3) {
                pos += g.tell();
                continue;
            }

            match code {
                SOI => st.restart_interval = 0,
                DHT => match dht(st, &mut g) {
                    Ok(()) => {}
                    Err(DhtError::Unbuildable) => return Stop::Delegate,
                    Err(DhtError::Invalid) => {
                        st.got_picture = 0;
                        return Stop::Done { err: ERR_INVALIDDATA, got_frame: false };
                    }
                },
                SOF0 | SOF1 | SOF2 => {
                    // One frame header per packet; a second one would
                    // replace the picture.
                    if self.info.sof_seen {
                        return if mode == Mode::Decode { Stop::Bug } else { Stop::Delegate };
                    }
                    let Some(sof) = parse_sof(st, pkt.len(), &mut g, i32::from(code)) else {
                        return Stop::Delegate;
                    };
                    self.info.sof_seen = true;
                    match mode {
                        Mode::Classify => {
                            apply_sof(st, &sof);
                            if par.skip_all != 0 {
                                // The header is taken in, no picture is
                                // allocated, and the packet ends here.
                                st.got_picture = 0;
                                return Stop::Done { err: 0, got_frame: false };
                            }
                        }
                        Mode::Headers => return Stop::Sof { sof, resume: g.pos },
                        Mode::Decode => return Stop::Bug,
                    }
                }
                SOF3 | SOF55 | LSE => return Stop::Delegate,
                EOI => {
                    if mode == Mode::Decode {
                        self.end_picture(st, par, planes, put);
                    }
                    st.cur_scan = 0;
                    if st.got_picture != 0 {
                        if mode == Mode::Decode {
                            stretch::stretch(planes, &self.upscale.0, &self.upscale.1);
                            self.colour_step(st, planes);
                        }
                        st.got_picture = 0;
                        return Stop::Done { err: 0, got_frame: true };
                    }
                }
                SOS => {
                    st.cur_scan = st.cur_scan.wrapping_add(1);
                    let mut ret = sos_header(st, &mut g);
                    if ret.is_ok() && st.progressive != 0 && st.ss != 0 {
                        // A scan of coefficients ss to se of one component.
                        if st.se < st.ss || st.se > 63 {
                            ret = Err(ERR_INVALIDDATA);
                        } else {
                            st.coefs_finished[st.comp_index[0] as usize & 3] |= (2u64 << st.se).wrapping_sub(1u64 << st.ss);
                            if mode == Mode::Decode {
                                let a = st.ac_index[0] as usize & 3;
                                self.tables2[a].set(&st.huff_len[1][a], &st.huff_val[1][a], false);
                                let ac = &self.tables2[a];
                                if prog::decode_scan_ac(st, pkt, &mut g.pos, ac, &mut self.unesc, &mut self.store).is_err() {
                                    ret = Err(ERR_INVALIDDATA);
                                }
                            }
                        }
                    } else if ret.is_ok() && st.progressive != 0 {
                        // A scan of first coefficients.
                        for i in 0..st.nb_components_sos as usize {
                            st.coefs_finished[st.comp_index[i] as usize & 3] |= 1;
                        }
                        if mode == Mode::Decode {
                            for i in 0..st.nb_components_sos as usize {
                                let d = st.dc_index[i] as usize & 3;
                                self.tables[0][d].set(&st.huff_len[0][d], &st.huff_val[0][d], false);
                            }
                            let dc = &self.tables[0];
                            if prog::decode_scan_dc(st, pkt, &mut g.pos, dc, &mut self.unesc, &mut self.store).is_err() {
                                ret = Err(ERR_INVALIDDATA);
                            }
                        }
                    } else if ret.is_ok() {
                        for i in 0..st.nb_components_sos as usize {
                            st.coefs_finished[st.comp_index[i] as usize & 3] |= 1;
                        }
                        if mode == Mode::Decode {
                            for i in 0..st.nb_components_sos as usize {
                                let (d, a) = (st.dc_index[i] as usize & 3, st.ac_index[i] as usize & 3);
                                self.tables[0][d].set(&st.huff_len[0][d], &st.huff_val[0][d], false);
                                self.tables[1][a].set(&st.huff_len[1][a], &st.huff_val[1][a], true);
                            }
                            let kind = if par.idct == 1 { Idct::X86 } else { Idct::C };
                            if scan::decode_scan(st, pkt, &mut g.pos, &self.tables, &mut self.unesc, planes, kind, put)
                                .is_err()
                            {
                                ret = Err(ERR_INVALIDDATA);
                            }
                        }
                    }
                    if let Err(err) = ret {
                        if par.explode != 0 {
                            st.got_picture = 0;
                            return Stop::Done { err, got_frame: false };
                        }
                    }
                }
                DRI => {
                    if g.be16() != 4 {
                        return Stop::Done { err: ERR_INVALIDDATA, got_frame: false };
                    }
                    st.restart_interval = g.be16() as i32;
                }
                _ => {}
            }
            pos += g.tell();
        }
        if st.got_picture != 0 && st.cur_scan != 0 {
            // "EOI missing, emulating"
            if mode == Mode::Decode {
                self.end_picture(st, par, planes, put);
                stretch::stretch(planes, &self.upscale.0, &self.upscale.1);
                self.colour_step(st, planes);
            }
            st.cur_scan = 0;
            st.got_picture = 0;
            return Stop::Done { err: 0, got_frame: true };
        }
        Stop::Done { err: ERR_INVALIDDATA, got_frame: false }
    }

    /// Start on a packet. `st` is the decoder state before it; on
    /// `Done` it is the state after it, on `NeedFrame` the state just
    /// before the frame header, which is written to `sof`.
    pub fn begin(&mut self, pkt: &[u8], par: &Params, st: &mut State, sof: &mut Sof) -> Begin {
        self.pending = None;
        if !supported(st, par, pkt.len()) {
            return Begin::Delegate;
        }
        let none = |_: &[i16; 64]| [0u64; 8];

        // First on a copy: any marker this port does not reproduce sends
        // the whole packet to the C decoder, with the state untouched.
        let mut scratch = Box::new(st.clone());
        scratch.adobe_transform = -1;
        self.info = Info::default();
        if let Stop::Delegate | Stop::Bug = self.walk(&mut scratch, par, pkt, 0, Mode::Classify, &mut [], &none) {
            return Begin::Delegate;
        }
        // A progressive picture that would stay open at the end of the
        // packet (a segment after its header is malformed, or it has no
        // scan) is left to the C decoder: the next packet would go on with
        // coefficients that the C decoder must then hold.
        if scratch.got_picture != 0 && scratch.progressive != 0 {
            return Begin::Delegate;
        }

        st.adobe_transform = -1;
        st.huff_dirty = [[0; 4]; 2];
        self.info = Info::default();
        match self.walk(st, par, pkt, 0, Mode::Headers, &mut [], &none) {
            Stop::Done { err, .. } => Begin::Done(err),
            Stop::Sof { sof: s, resume } => {
                *sof = s;
                self.pending = Some(Pending { st: Box::new(st.clone()), sof: s, resume, pkt_len: pkt.len() });
                Begin::NeedFrame
            }
            // Cannot happen: the first pass saw the same markers.
            Stop::Delegate | Stop::Bug => Begin::Done(ERR_INVALIDDATA),
        }
    }

    /// Decode the rest of the packet [`Decoder::begin`] stopped in, onto
    /// `planes` (the visible samples of the frame the caller allocated for
    /// the header). `st` receives the state after the packet. `put` turns
    /// a block of coefficients into pixels.
    #[inline(always)]
    pub fn finish(
        &mut self,
        pkt: &[u8],
        par: &Params,
        st: &mut State,
        planes: &mut [Plane<'_>],
        put: impl Fn(&[i16; 64]) -> [u64; 8],
    ) -> Finish {
        let Some(p) = self.pending.take() else {
            return Finish::Bug;
        };
        if p.pkt_len != pkt.len() {
            return Finish::Bug;
        }
        // The planes must be those of the header's format and size.
        let (hs, vs) = chroma_shift(p.sof.pix_fmt);
        let (w, h) = (p.sof.width as usize, p.sof.height as usize);
        let nb_planes = match p.sof.pix_fmt {
            PIX_GRAY8 => 1,
            PIX_GBRAP | PIX_YUVA444 | PIX_YUVA420 => 4,
            _ => 3,
        };
        if planes.len() != nb_planes {
            return Finish::Bug;
        }
        for (i, pl) in planes.iter().enumerate() {
            // (No chroma shift for the formats whose planes are all of the
            // picture's size.)
            let (pw, ph) = if i == 0 || i == 3 {
                (w, h)
            } else {
                ((w + (1 << hs) - 1) >> hs, (h + (1 << vs) - 1) >> vs)
            };
            if pl.w != pw || pl.h != ph || pl.stride < pw || pw == 0 || ph == 0 {
                return Finish::Bug;
            }
            if pl.data.len() != pl.stride * (ph - 1) + pw {
                return Finish::Bug;
            }
        }

        *st = *p.st;
        apply_sof(st, &p.sof);
        if p.sof.progressive != 0 {
            self.store.alloc(&p.sof);
        }
        self.upscale = (p.sof.upscale_h, p.sof.upscale_v);
        self.pix_fmt = p.sof.pix_fmt;
        match self.walk(st, par, pkt, p.resume, Mode::Decode, planes, &put) {
            Stop::Done { got_frame: true, .. } => Finish::Frame,
            Stop::Done { err, .. } => Finish::Error(err),
            _ => Finish::Bug,
        }
    }

    /// [`Decoder::finish`] with the portable IDCT.
    pub fn finish_portable(
        &mut self,
        pkt: &[u8],
        par: &Params,
        st: &mut State,
        planes: &mut [Plane<'_>],
    ) -> Finish {
        let kind = if par.idct == 1 { Idct::X86 } else { Idct::C };
        self.finish(pkt, par, st, planes, |b| idct::put_scalar(b, kind))
    }

    /// [`Decoder::finish`] with the SSE2 IDCT. Same output.
    ///
    /// Safe code can only call this from another function compiled for
    /// SSE2; anyone else has to use `unsafe`, even though every x86-64 CPU
    /// has SSE2.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "sse2")]
    pub fn finish_sse2(
        &mut self,
        pkt: &[u8],
        par: &Params,
        st: &mut State,
        planes: &mut [Plane<'_>],
    ) -> Finish {
        let kind = if par.idct == 1 { Idct::X86 } else { Idct::C };
        self.finish(pkt, par, st, planes, |b| idct::put_sse2(b, kind))
    }

    /// [`Decoder::finish`] with the AVX2 IDCT. Same output. Only for CPUs
    /// that have AVX2, which the caller has to check.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    pub fn finish_avx2(
        &mut self,
        pkt: &[u8],
        par: &Params,
        st: &mut State,
        planes: &mut [Plane<'_>],
    ) -> Finish {
        let kind = if par.idct == 1 { Idct::X86 } else { Idct::C };
        self.finish(pkt, par, st, planes, |b| idct::put_avx2(b, kind))
    }

    /// The size of the ICC profile the packet carries in full, if any.
    pub fn icc_size(&self) -> Option<usize> {
        if self.info.icc_num == 0 || self.info.icc_num != self.info.icc_read {
            return None;
        }
        Some(self.info.icc.iter().flatten().map(|&(_, len)| len).sum())
    }

    /// Copy the parts of the ICC profile, in order, into `dst`. False if
    /// `dst` is not exactly as long as [`Decoder::icc_size`] says.
    pub fn icc_copy(&self, pkt: &[u8], dst: &mut [u8]) -> bool {
        let mut at = 0;
        for &(pos, len) in self.info.icc.iter().flatten() {
            let (Some(src), Some(d)) = (pkt.get(pos..pos + len), dst.get_mut(at..at + len)) else {
                return false;
            };
            d.copy_from_slice(src);
            at += len;
        }
        at == dst.len()
    }

    /// (position, length) of each EXIF payload of the packet, in order.
    pub fn exif(&self) -> &[(usize, usize)] {
        &self.info.exif
    }
}
