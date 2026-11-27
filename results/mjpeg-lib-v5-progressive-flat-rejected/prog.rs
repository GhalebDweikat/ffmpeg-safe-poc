//! Progressive JPEG: the coefficient store, `decode_dc_progressive`,
//! `decode_block_progressive`, `decode_block_refinement`,
//! `mjpeg_decode_scan_progressive_ac` and `mjpeg_idct_scan_progressive_ac`
//! of `mjpegdec.c`.
//!
//! The coefficients of a progressive picture are collected scan by scan and
//! transformed when the picture ends. They are kept here, not in the C
//! decoder's arrays: the C decoder allocates and clears its arrays at every
//! progressive frame header before it reads them, and this port never
//! leaves a progressive picture open at the end of a packet (such packets
//! are delegated), so what the arrays hold after a packet decoded here can
//! never be seen.

use crate::huff::Table;
use crate::idct::{self, Idct};
use crate::scan::{put_block, unescape, xbits, Plane, Reader, PAD, ZIGZAG_T};
use crate::{Sof, State};

#[derive(Default)]
pub struct Store {
    /// `blocks`: per component, rows of blocks, each stored transposed.
    pub blocks: [Vec<[i16; 64]>; 4],
    /// `last_nnz`: per block, how far its coefficients reach.
    pub last_nnz: [Vec<u8>; 4],
    /// `block_stride`.
    pub stride: [usize; 4],
}

impl Store {
    /// What `ff_mjpeg_decode_sof` allocates for a progressive picture:
    /// everything zero.
    pub fn alloc(&mut self, sof: &Sof) {
        let bw = ((sof.width + sof.h_max * 8 - 1) / (sof.h_max * 8)).max(0) as usize;
        let bh = ((sof.height + sof.v_max * 8 - 1) / (sof.v_max * 8)).max(0) as usize;
        for i in 0..(sof.nb_components as usize).min(4) {
            let size = bw * bh * sof.h_count[i] as usize * sof.v_count[i] as usize;
            self.blocks[i].clear();
            self.blocks[i].resize(size, [0; 64]);
            self.last_nnz[i].clear();
            self.last_nnz[i].resize(size, 0);
            self.stride[i] = bw * sof.h_count[i] as usize;
        }
    }
}

/// `decode_dc_progressive`: the first scan of the first coefficient. It
/// clears the whole block.
#[inline(always)]
pub fn dc_first(
    rd: &mut Reader,
    buf: &[u8],
    block: &mut [i16; 64],
    dc: &Table,
    quant0: u16,
    al: u32,
    last_dc: &mut i32,
) -> Result<(), ()> {
    *block = [0; 64];
    let (code, len) = dc.lookup(rd.peek(buf));
    rd.skip(len);
    if !(0..=16).contains(&code) {
        return Err(());
    }
    let mut val = 0i32;
    if code != 0 {
        val = xbits(rd.peek(buf), code as u32);
        rd.skip(code as u32);
    }
    // Unsigned arithmetic in C, and the result is not clipped.
    let val = (val as u32).wrapping_mul(u32::from(quant0) << al).wrapping_add(*last_dc as u32);
    *last_dc = val as i32;
    block[0] = val as i16;
    Ok(())
}

/// A later scan of the first coefficient: one more bit.
#[inline(always)]
pub fn dc_refine(rd: &mut Reader, buf: &[u8], block: &mut [i16; 64], quant0: u16, al: u32) {
    let add = (rd.get1(buf) * i32::from(quant0)) << al;
    block[0] = i32::from(block[0]).wrapping_add(add) as i16;
}

/// `decode_block_progressive`: the first scan of coefficients `ss` to
/// `se` of one block.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn ac_first(
    rd: &mut Reader,
    buf: &[u8],
    block: &mut [i16; 64],
    last_nnz: &mut u8,
    ac: &Table,
    quant: &[u16; 64],
    ss: i32,
    se: i32,
    al: u32,
    eobrun: &mut i32,
) -> Result<(), ()> {
    if *eobrun != 0 {
        *eobrun -= 1;
        return Ok(());
    }
    let mut i = ss;
    loop {
        let w = rd.peek(buf);
        let (sym, len) = ac.lookup(w);
        // A symbol of -1 (no code) is a run of 0x0FFFFFFF with 15 bits.
        let run = ((sym as u32) >> 4) as i32;
        let code = (sym & 0xf) as u32;
        if code != 0 {
            i += run;
            let level = xbits(w << len, code) as u32;
            rd.skip(len + code);
            if i >= se {
                if i == se {
                    let k = se as usize & 63;
                    block[usize::from(ZIGZAG_T[k])] = level.wrapping_mul(u32::from(quant[k]) << al) as i16;
                    break;
                }
                return Err(());
            }
            let k = i as usize & 63;
            block[usize::from(ZIGZAG_T[k])] = level.wrapping_mul(u32::from(quant[k]) << al) as i16;
        } else if run == 0xf {
            // ZRL: 15 zeros (and the one the loop steps over).
            rd.skip(len);
            i += 15;
            if i >= se {
                return Err(());
            }
        } else {
            // End of band for this block and for `val - 1` more.
            let mut val = 1 << run;
            if run != 0 {
                val += ((w << len) >> (64 - run)) as i32;
            }
            rd.skip(len + run as u32);
            *eobrun = val - 1;
            break;
        }
        i += 1;
    }
    if i > i32::from(*last_nnz) {
        *last_nnz = i as u8;
    }
    Ok(())
}

/// `REFINE_BIT`: one more bit for a coefficient that is already non-zero.
/// `i` is the position the caller's loop is at, whose quantiser C uses.
#[inline(always)]
fn refine_bit(rd: &mut Reader, buf: &[u8], coeff: &mut i16, quant: u16, al: u32) {
    let sign = i32::from(*coeff >> 15);
    let add = (rd.get1(buf) * ((i32::from(quant) ^ sign) - sign)).wrapping_shl(al);
    *coeff = i32::from(*coeff).wrapping_add(add) as i16;
}

/// `ZERO_RUN`: step over `run` zero coefficients from `*i`, refining the
/// non-zero ones on the way. Beyond `last` nothing is non-zero, so the
/// rest of the run is added at once; `Err` if that leaves the band.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn zero_run(
    rd: &mut Reader,
    buf: &[u8],
    block: &mut [i16; 64],
    quant: &[u16; 64],
    i: &mut i32,
    mut run: i32,
    last: i32,
    se: i32,
    al: u32,
) -> Result<(), ()> {
    loop {
        if *i > last {
            *i += run;
            if *i > se {
                return Err(());
            }
            return Ok(());
        }
        let k = *i as usize & 63;
        let j = usize::from(ZIGZAG_T[k]);
        if block[j] != 0 {
            refine_bit(rd, buf, &mut block[j], quant[k], al);
        } else {
            if run == 0 {
                return Ok(());
            }
            run -= 1;
        }
        *i += 1;
    }
}

/// `decode_block_refinement`: a later scan of coefficients `ss` to `se`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn ac_refine(
    rd: &mut Reader,
    buf: &[u8],
    block: &mut [i16; 64],
    last_nnz: &mut u8,
    ac: &Table,
    quant: &[u16; 64],
    ss: i32,
    se: i32,
    al: u32,
    eobrun: &mut i32,
) -> Result<(), ()> {
    let mut i = ss;
    let last = se.min(i32::from(*last_nnz));

    if *eobrun != 0 {
        *eobrun -= 1;
    } else {
        loop {
            let w = rd.peek(buf);
            let (sym, len) = ac.lookup(w);
            let run = ((sym as u32) >> 4) as i32;
            if sym & 0xf != 0 {
                // A new coefficient, +-1: its sign bit, then the run of
                // zeros before it.
                let val = ((w << len) >> 63) as i32 - 1;
                rd.skip(len + 1);
                zero_run(rd, buf, block, quant, &mut i, run, last, se, al)?;
                let k = i as usize & 63;
                block[usize::from(ZIGZAG_T[k])] = ((i32::from(quant[k]) << al) ^ val).wrapping_sub(val) as i16;
                if i == se {
                    if i > i32::from(*last_nnz) {
                        *last_nnz = i as u8;
                    }
                    return Ok(());
                }
            } else if run == 0xf {
                rd.skip(len);
                zero_run(rd, buf, block, quant, &mut i, 15, last, se, al)?;
            } else {
                let mut r = 1 << run;
                if run != 0 {
                    r += ((w << len) >> (64 - run)) as i32;
                }
                rd.skip(len + run as u32);
                *eobrun = r - 1;
                break;
            }
            i += 1;
        }
        if i > i32::from(*last_nnz) {
            *last_nnz = i as u8;
        }
    }
    // The block is in an end-of-band run: only the bits for what is
    // already non-zero.
    while i <= last {
        let k = i as usize & 63;
        let j = usize::from(ZIGZAG_T[k]);
        if block[j] != 0 {
            refine_bit(rd, buf, &mut block[j], quant[k], al);
        }
        i += 1;
    }
    Ok(())
}

/// `mjpeg_decode_scan_progressive_ac`: a scan of coefficients `st.ss` to
/// `st.se` (the caller has checked them) of the scan's first component.
pub fn decode_scan_ac(
    st: &State,
    pkt: &[u8],
    pos: &mut usize,
    ac: &Table,
    unesc: &mut Vec<u8>,
    store: &mut Store,
) -> Result<(), ()> {
    let c = st.comp_index[0] as usize & 3;
    let quant = &st.quant[st.quant_sindex[0] as usize & 3];
    let (ss, se, al) = (st.ss, st.se, st.al as u32 & 15);
    let stride = store.stride[c];
    let mut eobrun = 0i32;
    let mut restart_count = -1i32;
    let mut rd = Reader::new(0);
    unesc.clear();
    unesc.extend_from_slice(&[0; PAD]);

    for mb_y in 0..st.mb_height.max(0) as usize {
        for mb_x in 0..st.mb_width.max(0) as usize {
            let mut restart = false;
            if st.restart_interval != 0 {
                if restart_count <= 0 {
                    restart_count = st.restart_interval;
                    restart = true;
                }
                restart_count -= 1;
            } else if restart_count < 0 {
                restart_count = 0;
                restart = true;
            }
            if restart {
                *pos = unescape(pkt, *pos, unesc);
                rd = Reader::new(unesc.len() - PAD);
                eobrun = 0;
            }
            let idx = mb_y * stride + mb_x;
            // Inside the store for every layout the frame header accepts.
            let (Some(block), Some(nnz)) = (store.blocks[c].get_mut(idx), store.last_nnz[c].get_mut(idx)) else {
                return Err(());
            };
            if st.ah != 0 {
                ac_refine(&mut rd, unesc, block, nnz, ac, quant, ss, se, al, &mut eobrun)?;
            } else {
                ac_first(&mut rd, unesc, block, nnz, ac, quant, ss, se, al, &mut eobrun)?;
            }
            if rd.bits_left() < 0 {
                return Err(());
            }
        }
    }
    Ok(())
}

/// `mjpeg_decode_scan` for a progressive picture: a scan of the first
/// coefficient of each block of the scan's components (whatever `st.se`
/// says).
pub fn decode_scan_dc(
    st: &State,
    pkt: &[u8],
    pos: &mut usize,
    tables: &[Table; 4],
    unesc: &mut Vec<u8>,
    store: &mut Store,
) -> Result<(), ()> {
    let n = (st.nb_components_sos as usize).min(4);
    let al = st.al as u32 & 15;
    let mut last_dc = [0i32; 4];
    let mut restart_count = -1i32;
    let mut rd = Reader::new(0);
    unesc.clear();
    unesc.extend_from_slice(&[0; PAD]);

    for mb_y in 0..st.mb_height.max(0) as usize {
        for mb_x in 0..st.mb_width.max(0) as usize {
            let mut restart = false;
            if st.restart_interval != 0 {
                if restart_count <= 0 {
                    restart_count = st.restart_interval;
                    restart = true;
                }
                restart_count -= 1;
            } else if restart_count < 0 {
                restart_count = 0;
                restart = true;
            }
            if restart {
                *pos = unescape(pkt, *pos, unesc);
                rd = Reader::new(unesc.len() - PAD);
                last_dc = [4 << 8; 4];
            }
            if rd.bits_left() < 0 {
                return Err(());
            }
            for i in 0..n {
                let c = st.comp_index[i] as usize & 3;
                let h = st.h_scount[i].max(1) as usize;
                let v = st.v_scount[i] as usize;
                let dc = &tables[st.dc_index[i] as usize & 3];
                let quant0 = st.quant[st.quant_sindex[i] as usize & 3][0];
                let (mut x, mut y) = (0, 0);
                for _ in 0..st.nb_blocks[i] {
                    let idx = store.stride[c] * (v * mb_y + y) + (h * mb_x + x);
                    // Inside the store for every layout the frame header
                    // accepts.
                    let Some(block) = store.blocks[c].get_mut(idx) else {
                        return Err(());
                    };
                    if st.ah != 0 {
                        dc_refine(&mut rd, unesc, block, quant0, al);
                    } else {
                        dc_first(&mut rd, unesc, block, dc, quant0, al, &mut last_dc[i])?;
                    }
                    x += 1;
                    if x == h {
                        x = 0;
                        y += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

/// `mjpeg_idct_scan_progressive_ac`: transform every block of every
/// component onto the picture.
#[inline(always)]
pub fn idct_pass(
    st: &State,
    store: &Store,
    planes: &mut [Plane<'_>],
    kind: Idct,
    put: &impl Fn(&[i16; 64]) -> [u64; 8],
) {
    for c in 0..(st.nb_components.clamp(0, 4) as usize) {
        let h = (st.h_max / st.h_count[c].max(1)).max(1);
        let v = (st.v_max / st.v_count[c].max(1)).max(1);
        let mb_width = ((st.width + h * 8 - 1) / (h * 8)).max(0) as usize;
        let mb_height = ((st.height + v * 8 - 1) / (v * 8)).max(0) as usize;
        let Some(p) = planes.get_mut(c) else {
            continue;
        };
        for mb_y in 0..mb_height {
            let Some(row) = store.blocks[c].get(mb_y * store.stride[c]..) else {
                break;
            };
            for (mb_x, block) in row.iter().take(mb_width).enumerate() {
                let (px, py) = (mb_x * 8, mb_y * 8);
                // (The C decoder writes every block; one that starts
                // outside the plane would land in the frame's padding.)
                if px < p.w && py < p.h {
                    // As in sequential pictures: a block with nothing but
                    // its first coefficient needs no transform.
                    match flat_value(block, kind) {
                        Some(v) => put_block(p, px, py, &[u64::from_le_bytes([v; 8]); 8]),
                        None => put_block(p, px, py, &put(block)),
                    }
                }
            }
        }
    }
}

/// The value of every sample of a block that has nothing but its first
/// coefficient.
#[inline(always)]
fn flat_value(block: &[i16; 64], kind: Idct) -> Option<u8> {
    block[1..].iter().all(|&c| c == 0).then(|| idct::dc_only(block[0], kind))
}
