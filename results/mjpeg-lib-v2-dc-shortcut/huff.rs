//! Huffman tables as `ff_mjpeg_build_vlc` (`mjpegdec_common.c`) builds
//! them with `ff_vlc_init_from_lengths` (`vlc.c`): a first table indexed by
//! the next 9 bits, and for longer codes a second table per 9-bit prefix.
//!
//! The structure is kept because it defines what happens with bits that
//! are not a code (tables may be incomplete): in the first table such an
//! entry yields symbol -1 and uses no bits; in a second table it yields -1
//! after the 9 bits of the prefix were used.

pub const VLC_BITS: u32 = 9;

/// `VLCElem`. `len` > 0: a code of that many bits (of this table's index)
/// for `sym`. `len` < 0: `sym` is the position of a second table indexed by
/// `-len` bits. `len` == 0: no code (`sym` is -1).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Elem {
    pub sym: i16,
    pub len: i8,
}

#[derive(Clone)]
pub struct Table {
    pub elems: Vec<Elem>,
    /// What the table was built from, so that it is rebuilt only when the
    /// definition changes.
    key_len: [u8; 16],
    key_val: [u8; 256],
    key_ac: bool,
    built: bool,
}

impl Default for Table {
    fn default() -> Self {
        Table { elems: Vec::new(), key_len: [0; 16], key_val: [0; 256], key_ac: false, built: false }
    }
}

/// The number of codes, or `None` if the lengths do not describe a prefix
/// code (`ff_vlc_init_from_lengths` then fails with "Overdetermined VLC
/// tree") or there are more than 256.
pub fn count_codes(lens: &[u8; 16]) -> Option<usize> {
    let mut code = 0u64;
    let mut n = 0usize;
    for (i, &count) in lens.iter().enumerate() {
        for _ in 0..count {
            code += 1u64 << (31 - i);
            if code > 1 << 32 {
                return None;
            }
            n += 1;
        }
    }
    (n <= 256).then_some(n)
}

impl Table {
    /// Make this the table for `lens[i]` codes of length `i + 1` whose
    /// symbols are `vals`, in order. `is_ac` selects the symbols of an AC
    /// table: the byte plus 16, and 4096 for the end-of-block byte 0. The
    /// caller has checked the lengths with [`count_codes`].
    pub fn set(&mut self, lens: &[u8; 16], vals: &[u8; 256], is_ac: bool) {
        let n = count_codes(lens).unwrap_or(0);
        if self.built && self.key_ac == is_ac && self.key_len == *lens && self.key_val[..n] == vals[..n] {
            return;
        }
        self.key_len = *lens;
        self.key_val = *vals;
        self.key_ac = is_ac;
        self.built = true;

        // (bits, code with its first bit in bit 31, symbol)
        let mut codes: Vec<(u32, u32, i16)> = Vec::with_capacity(n);
        let mut code = 0u64;
        let mut k = 0;
        for (i, &count) in lens.iter().enumerate() {
            for _ in 0..count {
                if k >= n {
                    break;
                }
                let v = vals[k];
                let sym = if !is_ac {
                    i16::from(v)
                } else if v == 0 {
                    16 * 256
                } else {
                    i16::from(v) + 16
                };
                codes.push((i as u32 + 1, code as u32, sym));
                code += 1u64 << (31 - i);
                k += 1;
            }
        }
        self.elems.clear();
        build(&mut self.elems, VLC_BITS, &mut codes);
    }

    /// `GET_VLC(code, ..., 9, 2)` on a window whose top bit is the next bit
    /// of the stream: the symbol (-1 if the bits are not a code) and the
    /// number of bits used.
    #[inline(always)]
    pub fn lookup(&self, window: u64) -> (i32, u32) {
        const HOLE: Elem = Elem { sym: -1, len: 0 };
        let e = self.elems.get((window >> (64 - VLC_BITS)) as usize).copied().unwrap_or(HOLE);
        if e.len >= 0 {
            return (i32::from(e.sym), e.len as u32);
        }
        let nb = (-e.len) as u32;
        let idx = ((window << VLC_BITS) >> (64 - nb)) as usize + e.sym as usize;
        let e2 = self.elems.get(idx).copied().unwrap_or(HOLE);
        (i32::from(e2.sym), VLC_BITS + e2.len as u32)
    }
}

/// `build_table` of `vlc.c` for codes in ascending order. Returns the
/// position of the table it appended.
fn build(table: &mut Vec<Elem>, nb_bits: u32, codes: &mut [(u32, u32, i16)]) -> usize {
    let size = 1usize << nb_bits;
    let index = table.len();
    table.resize(index + size, Elem::default());

    let mut i = 0;
    while i < codes.len() {
        let (n, code, sym) = codes[i];
        if n <= nb_bits {
            let j = (code >> (32 - nb_bits)) as usize;
            let nb = 1usize << (nb_bits - n);
            for e in table[index..index + size].iter_mut().skip(j).take(nb) {
                *e = Elem { sym, len: n as i8 };
            }
        } else {
            // Every code that shares this prefix goes into a second table.
            let prefix = code >> (32 - nb_bits);
            let mut sub_bits = n - nb_bits;
            codes[i] = (n - nb_bits, code << nb_bits, sym);
            let mut k = i + 1;
            while k < codes.len() {
                let (n, code, sym) = codes[k];
                if n <= nb_bits || code >> (32 - nb_bits) != prefix {
                    break;
                }
                codes[k] = (n - nb_bits, code << nb_bits, sym);
                sub_bits = sub_bits.max(n - nb_bits);
                k += 1;
            }
            let sub_bits = sub_bits.min(nb_bits);
            let sub = build(table, sub_bits, &mut codes[i..k]);
            // At most 256 codes: the position always fits.
            table[index + prefix as usize] = Elem { sym: sub as i16, len: -(sub_bits as i8) };
            i = k - 1;
        }
        i += 1;
    }
    for e in &mut table[index..index + size] {
        if e.len == 0 {
            e.sym = -1;
        }
    }
    index
}
