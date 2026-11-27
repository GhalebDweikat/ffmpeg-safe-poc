//! FFmpeg's 8-bit "simple" inverse DCT followed by the clamped store
//! (`idct_put`), in the two forms FFmpeg has on x86-64: the C function
//! (`ff_simple_idct_put_int16_8bit`, `simple_idct_template.c`) and the
//! assembly (`ff_simple_idct8_put_sse2/avx`, `x86/simple_idct10.asm`). They
//! differ only when intermediate values overflow 16 bits. Copied from
//! `aic-core` (which reproduces the same two forms) and changed to store
//! unsigned pixels, without AIC's dequantisation.
//!
//! A block is stored transposed, column after column: entry `col * 8 + row`.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Idct {
    /// As the C function computes it: results of the row pass keep their
    /// low 16 bits.
    C,
    /// As the x86-64 assembly computes it: results of the row pass are
    /// saturated to 16 bits, and the rounding term of the column pass is
    /// added in 16 bits, where it can wrap.
    X86,
}

const W1: i32 = 22725;
const W2: i32 = 21407;
const W3: i32 = 19266;
const W4: i32 = 16383;
const W5: i32 = 12873;
const W6: i32 = 8867;
const W7: i32 = 4520;
const ROW_SHIFT: u32 = 11;
const COL_SHIFT: u32 = 20;
const DC_SHIFT: u32 = 3;

/// The eight sums of one IDCT pass, before the shift: `e[i] + o[i]` are
/// outputs 0 to 3 and `e[i] - o[i]` outputs 7 to 4. All 32-bit arithmetic
/// wraps, as it does in C (unsigned) and in the assembly.
fn idct_1d(s: [i32; 8], a: i32) -> ([i32; 4], [i32; 4]) {
    let m = |w: i32, x: i32| w.wrapping_mul(x);
    let (a0, a1, a2, a3) = (
        a.wrapping_add(m(W2, s[2])).wrapping_add(m(W4, s[4])).wrapping_add(m(W6, s[6])),
        a.wrapping_add(m(W6, s[2])).wrapping_sub(m(W4, s[4])).wrapping_sub(m(W2, s[6])),
        a.wrapping_sub(m(W6, s[2])).wrapping_sub(m(W4, s[4])).wrapping_add(m(W2, s[6])),
        a.wrapping_sub(m(W2, s[2])).wrapping_add(m(W4, s[4])).wrapping_sub(m(W6, s[6])),
    );
    let (b0, b1, b2, b3) = (
        m(W1, s[1]).wrapping_add(m(W3, s[3])).wrapping_add(m(W5, s[5])).wrapping_add(m(W7, s[7])),
        m(W3, s[1]).wrapping_sub(m(W7, s[3])).wrapping_sub(m(W1, s[5])).wrapping_sub(m(W5, s[7])),
        m(W5, s[1]).wrapping_sub(m(W1, s[3])).wrapping_add(m(W7, s[5])).wrapping_add(m(W3, s[7])),
        m(W7, s[1]).wrapping_sub(m(W5, s[3])).wrapping_add(m(W3, s[5])).wrapping_sub(m(W1, s[7])),
    );
    ([a0, a1, a2, a3], [b0, b1, b2, b3])
}

/// `idctRowCondDC`.
fn idct_row(row: &mut [i16; 8], kind: Idct) {
    if row[1..].iter().all(|&c| c == 0) {
        // A row with only its first coefficient is not multiplied by W4 but
        // shifted, which is not the same thing: W4 is 16383, not 16384.
        *row = [row[0].wrapping_shl(DC_SHIFT); 8];
        return;
    }
    let s = row.map(i32::from);
    let (e, o) = idct_1d(s, W4.wrapping_mul(s[0]).wrapping_add(1 << (ROW_SHIFT - 1)));
    let pack = |v: i32| match kind {
        Idct::C => v as i16,
        Idct::X86 => v.clamp(-32768, 32767) as i16,
    };
    for i in 0..4 {
        row[i] = pack(e[i].wrapping_add(o[i]) >> ROW_SHIFT);
        row[7 - i] = pack(e[i].wrapping_sub(o[i]) >> ROW_SHIFT);
    }
}

/// `idctSparseColPut` on column `c`: the results are at most 12 bits.
fn idct_col(block: &mut [i16; 64], c: usize, kind: Idct) {
    let s: [i32; 8] = core::array::from_fn(|i| i32::from(block[8 * i + c]));
    // The rounding term, (1 << (COL_SHIFT - 1)) / W4 = 32, goes on the
    // first coefficient.
    let first = match kind {
        Idct::C => s[0] + 32,
        Idct::X86 => i32::from(block[c].wrapping_add(32)),
    };
    let (e, o) = idct_1d(s, W4.wrapping_mul(first));
    for i in 0..4 {
        block[8 * i + c] = (e[i].wrapping_add(o[i]) >> COL_SHIFT) as i16;
        block[8 * (7 - i) + c] = (e[i].wrapping_sub(o[i]) >> COL_SHIFT) as i16;
    }
}

/// One block the portable way. Each row of the result is eight pixels in a
/// little-endian word.
pub fn put_scalar(coeffs: &[i16; 64], kind: Idct) -> [u64; 8] {
    let mut block = [0i16; 64];
    for (i, b) in block.iter_mut().enumerate() {
        *b = coeffs[i % 8 * 8 + i / 8];
    }
    for row in block.as_chunks_mut::<8>().0 {
        idct_row(row, kind);
    }
    for c in 0..8 {
        idct_col(&mut block, c, kind);
    }
    let mut rows = [0u64; 8];
    for (row, src) in rows.iter_mut().zip(block.as_chunks::<8>().0) {
        *row = u64::from_le_bytes(src.map(|s| s.clamp(0, 255) as u8));
    }
    rows
}

/// The pixel value of a block that has nothing but its first coefficient:
/// what both forms of the IDCT compute for it, without the transform.
#[inline]
pub fn dc_only(dc: i16, kind: Idct) -> u8 {
    // Row 0 becomes eight copies of dc << 3; the other rows stay zero.
    let v = dc.wrapping_shl(DC_SHIFT);
    let first = match kind {
        Idct::C => i32::from(v) + 32,
        Idct::X86 => i32::from(v.wrapping_add(32)),
    };
    (W4.wrapping_mul(first) >> COL_SHIFT).clamp(0, 255) as u8
}

/// The same with SSE2. It follows FFmpeg's assembly: eight 1-D transforms
/// at a time, the 16-bit values multiplied in pairs by `pmaddwd`.
///
/// The intrinsics used take and return values, not pointers, so safe code
/// may call them inside a function compiled for SSE2.
#[cfg(target_arch = "x86_64")]
pub mod sse2 {
    use super::{Idct, COL_SHIFT, DC_SHIFT, ROW_SHIFT, W1, W2, W3, W4, W5, W6, W7};
    use core::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "sse2")]
    pub(super) fn load(v: &[i16; 8]) -> __m128i {
        _mm_set_epi16(v[7], v[6], v[5], v[4], v[3], v[2], v[1], v[0])
    }

    /// A pair of multipliers for `pmaddwd`.
    #[inline]
    #[target_feature(enable = "sse2")]
    fn pair(a: i32, b: i32) -> __m128i {
        _mm_set1_epi32((b << 16) | (a & 0xffff))
    }

    /// Eight 1-D transforms: `s[j]` holds coefficient j of each. `round`
    /// is added before the shift. The 32-bit results are narrowed to 16
    /// bits with saturation, or by dropping the high bits if `truncate`.
    #[inline]
    #[target_feature(enable = "sse2")]
    fn idct_1d<const SHIFT: i32>(s: [__m128i; 8], round: __m128i, truncate: bool) -> [__m128i; 8] {
        let half = |x02: __m128i, x46: __m128i, x13: __m128i, x57: __m128i| {
            let a = |c02: __m128i, c46: __m128i, sub: bool| {
                let v = _mm_add_epi32(_mm_madd_epi16(x02, c02), round);
                let w = _mm_madd_epi16(x46, c46);
                if sub {
                    _mm_sub_epi32(v, w)
                } else {
                    _mm_add_epi32(v, w)
                }
            };
            let b = |c13: __m128i, c57: __m128i, sub: bool| {
                let v = _mm_madd_epi16(x13, c13);
                let w = _mm_madd_epi16(x57, c57);
                if sub {
                    _mm_sub_epi32(v, w)
                } else {
                    _mm_add_epi32(v, w)
                }
            };
            let a = [
                a(pair(W4, W2), pair(W4, W6), false),
                a(pair(W4, W6), pair(W4, W2), true),
                a(pair(W4, -W6), pair(W4, -W2), true),
                a(pair(W4, -W2), pair(W4, -W6), false),
            ];
            let b = [
                b(pair(W1, W3), pair(W5, W7), false),
                b(pair(W3, -W7), pair(W1, W5), true),
                b(pair(W5, -W1), pair(W7, W3), false),
                b(pair(W7, -W5), pair(W3, -W1), false),
            ];
            let narrow = |v: __m128i| {
                let v = _mm_srai_epi32::<SHIFT>(v);
                if truncate {
                    _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(v))
                } else {
                    v
                }
            };
            let mut sum = [_mm_setzero_si128(); 4];
            let mut diff = [_mm_setzero_si128(); 4];
            for i in 0..4 {
                sum[i] = narrow(_mm_add_epi32(a[i], b[i]));
                diff[i] = narrow(_mm_sub_epi32(a[i], b[i]));
            }
            (sum, diff)
        };
        let (sl, dl) = half(
            _mm_unpacklo_epi16(s[0], s[2]),
            _mm_unpacklo_epi16(s[4], s[6]),
            _mm_unpacklo_epi16(s[1], s[3]),
            _mm_unpacklo_epi16(s[5], s[7]),
        );
        let (sh, dh) = half(
            _mm_unpackhi_epi16(s[0], s[2]),
            _mm_unpackhi_epi16(s[4], s[6]),
            _mm_unpackhi_epi16(s[1], s[3]),
            _mm_unpackhi_epi16(s[5], s[7]),
        );
        [
            _mm_packs_epi32(sl[0], sh[0]),
            _mm_packs_epi32(sl[1], sh[1]),
            _mm_packs_epi32(sl[2], sh[2]),
            _mm_packs_epi32(sl[3], sh[3]),
            _mm_packs_epi32(dl[3], dh[3]),
            _mm_packs_epi32(dl[2], dh[2]),
            _mm_packs_epi32(dl[1], dh[1]),
            _mm_packs_epi32(dl[0], dh[0]),
        ]
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    pub(super) fn transpose(r: [__m128i; 8]) -> [__m128i; 8] {
        let a = [
            _mm_unpacklo_epi16(r[0], r[1]),
            _mm_unpackhi_epi16(r[0], r[1]),
            _mm_unpacklo_epi16(r[2], r[3]),
            _mm_unpackhi_epi16(r[2], r[3]),
            _mm_unpacklo_epi16(r[4], r[5]),
            _mm_unpackhi_epi16(r[4], r[5]),
            _mm_unpacklo_epi16(r[6], r[7]),
            _mm_unpackhi_epi16(r[6], r[7]),
        ];
        let b = [
            _mm_unpacklo_epi32(a[0], a[2]),
            _mm_unpackhi_epi32(a[0], a[2]),
            _mm_unpacklo_epi32(a[1], a[3]),
            _mm_unpackhi_epi32(a[1], a[3]),
            _mm_unpacklo_epi32(a[4], a[6]),
            _mm_unpackhi_epi32(a[4], a[6]),
            _mm_unpacklo_epi32(a[5], a[7]),
            _mm_unpackhi_epi32(a[5], a[7]),
        ];
        [
            _mm_unpacklo_epi64(b[0], b[4]),
            _mm_unpackhi_epi64(b[0], b[4]),
            _mm_unpacklo_epi64(b[1], b[5]),
            _mm_unpackhi_epi64(b[1], b[5]),
            _mm_unpacklo_epi64(b[2], b[6]),
            _mm_unpackhi_epi64(b[2], b[6]),
            _mm_unpacklo_epi64(b[3], b[7]),
            _mm_unpackhi_epi64(b[3], b[7]),
        ]
    }

    /// See [`super::put_scalar`].
    #[inline]
    #[target_feature(enable = "sse2")]
    pub fn put(coeffs: &[i16; 64], kind: Idct) -> [u64; 8] {
        let x86 = kind == Idct::X86;
        let (cols, _) = coeffs.as_chunks::<8>();
        let mut s = [_mm_setzero_si128(); 8];
        for j in 0..8 {
            s[j] = load(&cols[j]);
        }

        // Rows. Lane r of s[j] is coefficient j of row r. A row with
        // nothing but its first coefficient is not transformed but set to
        // that coefficient times 8.
        let rest = _mm_or_si128(
            _mm_or_si128(_mm_or_si128(s[1], s[2]), _mm_or_si128(s[3], s[4])),
            _mm_or_si128(_mm_or_si128(s[5], s[6]), s[7]),
        );
        let dc_only = _mm_cmpeq_epi16(rest, _mm_setzero_si128());
        let dc = _mm_and_si128(_mm_slli_epi16::<{ DC_SHIFT as i32 }>(s[0]), dc_only);
        let mut t = idct_1d::<{ ROW_SHIFT as i32 }>(s, _mm_set1_epi32(1 << (ROW_SHIFT - 1)), !x86);
        for v in t.iter_mut() {
            *v = _mm_or_si128(_mm_andnot_si128(dc_only, *v), dc);
        }

        // Columns. The rounding term of 32 goes on the first coefficient:
        // the assembly adds it in 16 bits, where it can wrap; C adds it
        // in 32.
        let mut t = transpose(t);
        let round = if x86 {
            t[0] = _mm_add_epi16(t[0], _mm_set1_epi16(32));
            _mm_setzero_si128()
        } else {
            _mm_set1_epi32(32 * W4)
        };
        let t = idct_1d::<{ COL_SHIFT as i32 }>(t, round, false);

        // put_pixels_clamped
        let mut rows = [0u64; 8];
        for i in 0..4 {
            let p = _mm_packus_epi16(t[2 * i], t[2 * i + 1]);
            rows[2 * i] = _mm_cvtsi128_si64(p) as u64;
            rows[2 * i + 1] = _mm_cvtsi128_si64(_mm_unpackhi_epi64(p, p)) as u64;
        }
        rows
    }
}

/// The same with AVX2: the eight 1-D transforms of a pass side by side in
/// one 256-bit register, where the SSE2 code (and FFmpeg's assembly) does
/// them four at a time.
#[cfg(target_arch = "x86_64")]
pub mod avx2 {
    use super::sse2::{load, transpose};
    use super::{Idct, COL_SHIFT, DC_SHIFT, ROW_SHIFT, W1, W2, W3, W4, W5, W6, W7};
    use core::arch::x86_64::*;

    /// A pair of multipliers for `vpmaddwd`.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn pair(a: i32, b: i32) -> __m256i {
        _mm256_set1_epi32((b << 16) | (a & 0xffff))
    }

    /// Eight 1-D transforms: lane r of `s[j]` is coefficient j of
    /// transform r. See `sse2::idct_1d`.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn idct_1d<const SHIFT: i32>(s: [__m128i; 8], round: __m256i, truncate: bool) -> [__m128i; 8] {
        // Coefficients j and k of each transform next to each other.
        let join = |a: __m128i, b: __m128i| _mm256_set_m128i(_mm_unpackhi_epi16(a, b), _mm_unpacklo_epi16(a, b));
        let (x02, x46, x13, x57) = (join(s[0], s[2]), join(s[4], s[6]), join(s[1], s[3]), join(s[5], s[7]));
        let m = |x: __m256i, c: __m256i| _mm256_madd_epi16(x, c);
        let even = |c02: __m256i| _mm256_add_epi32(m(x02, c02), round);
        let a = [
            _mm256_add_epi32(even(pair(W4, W2)), m(x46, pair(W4, W6))),
            _mm256_sub_epi32(even(pair(W4, W6)), m(x46, pair(W4, W2))),
            _mm256_sub_epi32(even(pair(W4, -W6)), m(x46, pair(W4, -W2))),
            _mm256_add_epi32(even(pair(W4, -W2)), m(x46, pair(W4, -W6))),
        ];
        let b = [
            _mm256_add_epi32(m(x13, pair(W1, W3)), m(x57, pair(W5, W7))),
            _mm256_sub_epi32(m(x13, pair(W3, -W7)), m(x57, pair(W1, W5))),
            _mm256_add_epi32(m(x13, pair(W5, -W1)), m(x57, pair(W7, W3))),
            _mm256_add_epi32(m(x13, pair(W7, -W5)), m(x57, pair(W3, -W1))),
        ];
        let narrow = |v: __m256i| {
            let v = _mm256_srai_epi32::<SHIFT>(v);
            let v = if truncate { _mm256_srai_epi32::<16>(_mm256_slli_epi32::<16>(v)) } else { v };
            _mm_packs_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v))
        };
        [
            narrow(_mm256_add_epi32(a[0], b[0])),
            narrow(_mm256_add_epi32(a[1], b[1])),
            narrow(_mm256_add_epi32(a[2], b[2])),
            narrow(_mm256_add_epi32(a[3], b[3])),
            narrow(_mm256_sub_epi32(a[3], b[3])),
            narrow(_mm256_sub_epi32(a[2], b[2])),
            narrow(_mm256_sub_epi32(a[1], b[1])),
            narrow(_mm256_sub_epi32(a[0], b[0])),
        ]
    }

    /// See [`super::put_scalar`].
    #[inline]
    #[target_feature(enable = "avx2")]
    pub fn put(coeffs: &[i16; 64], kind: Idct) -> [u64; 8] {
        let x86 = kind == Idct::X86;
        let (cols, _) = coeffs.as_chunks::<8>();
        let mut s = [_mm_setzero_si128(); 8];
        for j in 0..8 {
            s[j] = load(&cols[j]);
        }

        // Rows; a row with nothing but its first coefficient is set to
        // that coefficient times 8.
        let rest = _mm_or_si128(
            _mm_or_si128(_mm_or_si128(s[1], s[2]), _mm_or_si128(s[3], s[4])),
            _mm_or_si128(_mm_or_si128(s[5], s[6]), s[7]),
        );
        let dc_only = _mm_cmpeq_epi16(rest, _mm_setzero_si128());
        let dc = _mm_and_si128(_mm_slli_epi16::<{ DC_SHIFT as i32 }>(s[0]), dc_only);
        let mut t = idct_1d::<{ ROW_SHIFT as i32 }>(s, _mm256_set1_epi32(1 << (ROW_SHIFT - 1)), !x86);
        for v in t.iter_mut() {
            *v = _mm_or_si128(_mm_andnot_si128(dc_only, *v), dc);
        }

        // Columns; see the SSE2 code for the two ways of rounding.
        let mut t = transpose(t);
        let round = if x86 {
            t[0] = _mm_add_epi16(t[0], _mm_set1_epi16(32));
            _mm256_setzero_si256()
        } else {
            _mm256_set1_epi32(32 * W4)
        };
        let t = idct_1d::<{ COL_SHIFT as i32 }>(t, round, false);

        let mut rows = [0u64; 8];
        for i in 0..4 {
            let p = _mm_packus_epi16(t[2 * i], t[2 * i + 1]);
            rows[2 * i] = _mm_cvtsi128_si64(p) as u64;
            rows[2 * i + 1] = _mm_cvtsi128_si64(_mm_unpackhi_epi64(p, p)) as u64;
        }
        rows
    }
}

/// [`put_sse2`], [`put_avx2`] and [`put_scalar`] must agree; the test of
/// that needs `unsafe` to call the SIMD ones and so lives in the FFI crate.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
pub fn put_sse2(coeffs: &[i16; 64], kind: Idct) -> [u64; 8] {
    sse2::put(coeffs, kind)
}

/// See [`put_sse2`].
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub fn put_avx2(coeffs: &[i16; 64], kind: Idct) -> [u64; 8] {
    avx2::put(coeffs, kind)
}
