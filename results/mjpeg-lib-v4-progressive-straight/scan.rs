//! One scan of a sequential JPEG: `mjpeg_decode_scan`, `decode_block`,
//! `ff_mjpeg_unescape_sos` and the bit reader of `get_bits.h` as they use
//! it.

use crate::huff::Table;
use crate::idct::{self, Idct};
use crate::State;

/// Zero bytes kept after the unescaped data, so that the reader can load
/// eight bytes at any position it can reach.
pub const PAD: usize = 16;

/// One plane of the picture: the visible samples only.
pub struct Plane<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
    pub w: usize,
    pub h: usize,
}

/// `ff_zigzag_direct`, transposed: where coefficient `i` of the stream
/// goes in a block stored column after column.
pub const ZIGZAG_T: [u8; 64] = {
    const ZIGZAG: [u8; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14,
        21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53,
        60, 61, 54, 47, 55, 62, 63,
    ];
    let mut t = [0u8; 64];
    let mut i = 0;
    while i < 64 {
        t[i] = (ZIGZAG[i] & 7) * 8 + (ZIGZAG[i] >> 3);
        i += 1;
    }
    t
};

/// The position of the first 0xFF at or after `from`.
#[inline]
pub fn find_ff(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while let Some(chunk) = buf.get(i..i + 8) {
        let w = u64::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7]]);
        // A byte of !w is zero where w has 0xFF; the lowest flagged byte
        // of the classic zero-byte test is exact.
        let x = !w;
        let z = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        if z != 0 {
            return Some(i + (z.trailing_zeros() / 8) as usize);
        }
        i += 8;
    }
    buf.get(i..)?.iter().position(|&b| b == 0xff).map(|k| i + k)
}

/// `ff_mjpeg_unescape_sos` for Huffman-coded data: copy the entropy-coded
/// bytes from `start` up to the next marker into `out`, removing the zero
/// byte stuffed after each 0xFF. A restart marker is consumed, any other
/// marker is left. Returns the position after what was consumed. `out`
/// ends with `PAD` zero bytes.
pub fn unescape(buf: &[u8], start: usize, out: &mut Vec<u8>) -> usize {
    let end = buf.len();
    out.clear();
    let start = start.min(end);
    let mut src = start;
    let mut ptr = start;
    let mut consumed = None;
    while let Some(i) = find_ff(buf, ptr) {
        ptr = i + 1;
        if ptr < end {
            // Copy verbatim data.
            out.extend_from_slice(&buf[src..ptr - 1]);
            let mut x = buf[ptr];
            ptr += 1;
            // Discard multiple optional 0xFF fill bytes.
            while x == 0xff && ptr < end {
                x = buf[ptr];
                ptr += 1;
            }
            src = ptr;
            if x == 0 {
                out.push(0xff);
            } else if (0xd0..=0xd7).contains(&x) {
                consumed = Some(ptr);
                break;
            } else {
                consumed = Some(ptr - 2);
                break;
            }
        }
    }
    let consumed = consumed.unwrap_or_else(|| {
        out.extend_from_slice(&buf[src..end]);
        end
    });
    out.extend_from_slice(&[0; PAD]);
    consumed
}

/// The position of FFmpeg's bit reader in the unescaped data. Reading past
/// the end yields zero bits (FFmpeg's padding), and the position stops 8
/// bits after the end.
#[derive(Clone, Copy)]
pub struct Reader {
    pos: usize,
    size_bits: usize,
    limit: usize,
}

impl Reader {
    /// A reader for `size` bytes of data, which are followed by `PAD` zero
    /// bytes.
    pub fn new(size: usize) -> Self {
        Reader { pos: 0, size_bits: size * 8, limit: size * 8 + 8 }
    }

    /// The next bits, first bit in bit 63; at least 57 are valid.
    #[inline(always)]
    pub fn peek(&self, buf: &[u8]) -> u64 {
        let b = self.pos >> 3;
        match buf.get(b..b + 8) {
            Some(c) => u64::from_be_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]) << (self.pos & 7),
            None => 0,
        }
    }

    #[inline(always)]
    pub fn skip(&mut self, n: u32) {
        self.pos = (self.pos + n as usize).min(self.limit);
    }

    /// `get_bits1`.
    #[inline(always)]
    pub fn get1(&mut self, buf: &[u8]) -> i32 {
        let bit = (self.peek(buf) >> 63) as i32;
        self.skip(1);
        bit
    }

    /// `get_bits_left`.
    #[inline(always)]
    pub fn bits_left(&self) -> i64 {
        self.size_bits as i64 - self.pos as i64
    }

    #[cfg(test)]
    pub fn pos(&self) -> usize {
        self.pos
    }
}

/// `get_xbits`: the top `n` bits (1 to 16) of `window` as a JPEG
/// magnitude: values with the first bit clear are negative.
#[inline(always)]
pub fn xbits(window: u64, n: u32) -> i32 {
    let v = (window >> (64 - n)) as i32;
    if window >> 63 == 0 {
        v - (1 << n) + 1
    } else {
        v
    }
}

/// `decode_block`: one block of dequantised coefficients, stored
/// transposed. `Err` where the C function fails; otherwise whether any
/// coefficient but the first was stored.
#[inline(always)]
pub fn decode_block(
    rd: &mut Reader,
    buf: &[u8],
    block: &mut [i16; 64],
    dc: &Table,
    ac: &Table,
    quant: &[u16; 64],
    last_dc: &mut i32,
) -> Result<bool, ()> {
    // DC coefficient.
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
    // In C this is unsigned arithmetic stored in an int.
    let val = (val as u32).wrapping_mul(u32::from(quant[0])).wrapping_add(*last_dc as u32) as i32;
    *last_dc = val;
    block[0] = val.clamp(-32768, 32767) as i16;

    // AC coefficients.
    let mut i = 0u32;
    let mut any_ac = false;
    loop {
        let w = rd.peek(buf);
        let (sym, len) = ac.lookup(w);
        // A symbol of -1 (no code) adds 0x0FFFFFFF here and has 15 bits.
        i = i.wrapping_add((sym as u32) >> 4);
        let code = (sym & 0xf) as u32;
        if code != 0 {
            let level = xbits(w << len, code);
            rd.skip(len + code);
            if i > 63 {
                return Err(());
            }
            // Stored in 16 bits, as in C.
            block[usize::from(ZIGZAG_T[i as usize])] = level.wrapping_mul(i32::from(quant[i as usize])) as i16;
            any_ac = true;
        } else {
            rd.skip(len);
        }
        if i >= 63 {
            return Ok(any_ac);
        }
    }
}

/// Write an 8x8 block at (`px`, `py`), which is inside the plane; what
/// sticks out to the right or below is dropped (the C decoder writes it
/// into the frame's padding).
#[inline(always)]
pub(crate) fn put_block(p: &mut Plane<'_>, px: usize, py: usize, rows: &[u64; 8]) {
    let w = (p.w - px).min(8);
    let h = (p.h - py).min(8);
    let mut off = py * p.stride + px;
    if w == 8 && h == 8 {
        // The whole block is visible: one range check for all of it.
        if let Some(dst) = p.data.get_mut(off..off + 7 * p.stride + 8) {
            for (row, line) in rows.iter().zip(dst.chunks_mut(p.stride)) {
                if let Some((first, _)) = line.split_first_chunk_mut::<8>() {
                    *first = row.to_le_bytes();
                }
            }
        }
    } else if w == 8 {
        for row in &rows[..h] {
            if let Some(dst) = p.data.get_mut(off..off + 8) {
                dst.copy_from_slice(&row.to_le_bytes());
            }
            off += p.stride;
        }
    } else {
        for row in &rows[..h] {
            if let Some(dst) = p.data.get_mut(off..off + w) {
                dst.copy_from_slice(&row.to_le_bytes()[..w]);
            }
            off += p.stride;
        }
    }
}

/// `mjpeg_decode_scan` for a sequential 8-bit picture. The scan's
/// parameters are in `st`; its data starts at `*pos` in `pkt`, and `*pos`
/// is moved past what was consumed. `Err` where the C function fails; the
/// blocks decoded before that stay in the picture.
#[inline(always)]
pub fn decode_scan(
    st: &State,
    pkt: &[u8],
    pos: &mut usize,
    tables: &[[Table; 4]; 2],
    unesc: &mut Vec<u8>,
    planes: &mut [Plane<'_>],
    kind: Idct,
    put: &impl Fn(&[i16; 64]) -> [u64; 8],
) -> Result<(), ()> {
    let n = (st.nb_components_sos as usize).min(4);
    let mut last_dc = [0i32; 4];
    let mut restart_count = -1i32;
    let mut rd = Reader::new(0);
    unesc.clear();
    unesc.extend_from_slice(&[0; PAD]);

    for mb_y in 0..st.mb_height.max(0) as usize {
        for mb_x in 0..st.mb_width.max(0) as usize {
            // ff_mjpeg_should_restart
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
                let dc = &tables[0][st.dc_index[i] as usize & 3];
                let ac = &tables[1][st.ac_index[i] as usize & 3];
                let quant = &st.quant[st.quant_sindex[i] as usize & 3];
                let (mut x, mut y) = (0, 0);
                for _ in 0..st.nb_blocks[i] {
                    let px = (h * mb_x + x) * 8;
                    let py = (v * mb_y + y) * 8;
                    let mut block = [0i16; 64];
                    let any_ac = decode_block(&mut rd, unesc, &mut block, dc, ac, quant, &mut last_dc[i])?;
                    if let Some(p) = planes.get_mut(c) {
                        if px < p.w && py < p.h {
                            if any_ac {
                                put_block(p, px, py, &put(&block));
                            } else {
                                // Only the first coefficient: every sample
                                // has the same value, which needs no
                                // transform to find.
                                let v = idct::dc_only(block[0], kind);
                                put_block(p, px, py, &[u64::from_le_bytes([v; 8]); 8]);
                            }
                        }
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
