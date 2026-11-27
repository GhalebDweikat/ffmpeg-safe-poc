//! Port of `av_rescale_rnd` and `av_rescale` from `libavutil/mathematics.c`:
//! `a * b / c` with a chosen rounding and without intermediate overflow.
//!
//! The port keeps the C function's two paths. When `b` or `c` does not fit
//! in 31 bits the C code multiplies into two 64-bit words and divides bit
//! by bit; if the quotient does not fit in 64 bits what comes out is the
//! quotient with its high bits lost, not an error. That is copied here
//! with wrapping arithmetic, so the two agree on every input.

pub const ROUND_ZERO: u32 = 0;
pub const ROUND_INF: u32 = 1;
pub const ROUND_DOWN: u32 = 2;
pub const ROUND_UP: u32 = 3;
pub const ROUND_NEAR_INF: u32 = 5;
pub const ROUND_PASS_MINMAX: u32 = 8192;

/// `av_rescale_rnd`.
pub fn rescale_rnd(a: i64, b: i64, c: i64, rnd: u32) -> i64 {
    let mut rnd = rnd;
    let base = rnd & !ROUND_PASS_MINMAX;
    if c <= 0 || b < 0 || !(base <= 5 && base != 4) {
        return i64::MIN;
    }

    if rnd & ROUND_PASS_MINMAX != 0 {
        if a == i64::MIN || a == i64::MAX {
            return a;
        }
        rnd -= ROUND_PASS_MINMAX;
    }

    if a < 0 {
        // -(uint64_t)av_rescale_rnd(-FFMAX(a, -INT64_MAX), b, c, rnd ^ ((rnd >> 1) & 1))
        let r = rescale_rnd(-a.max(-i64::MAX), b, c, rnd ^ ((rnd >> 1) & 1));
        return (r as u64).wrapping_neg() as i64;
    }

    let mut r: i64 = 0;
    if rnd == ROUND_NEAR_INF {
        r = c / 2;
    } else if rnd & 1 != 0 {
        r = c - 1;
    }

    let int_max = i64::from(i32::MAX);
    if b <= int_max && c <= int_max {
        if a <= int_max {
            (a * b + r) / c
        } else {
            let ad = a / c;
            let a2 = (a % c * b + r) / c;
            if ad >= int_max && b != 0 && ad > (i64::MAX - a2) / b {
                return i64::MIN;
            }
            ad * b + a2
        }
    } else {
        let (a, b, c, r) = (a as u64, b as u64, c as u64, r as u64);
        let mut a0 = a & 0xFFFF_FFFF;
        let mut a1 = a >> 32;
        let b0 = b & 0xFFFF_FFFF;
        let b1 = b >> 32;
        let mut t1 = a0.wrapping_mul(b1).wrapping_add(a1.wrapping_mul(b0));
        let t1a = t1 << 32;

        a0 = a0.wrapping_mul(b0).wrapping_add(t1a);
        a1 = a1
            .wrapping_mul(b1)
            .wrapping_add(t1 >> 32)
            .wrapping_add(u64::from(a0 < t1a));
        a0 = a0.wrapping_add(r);
        a1 = a1.wrapping_add(u64::from(a0 < r));

        for i in (0..64).rev() {
            a1 = a1.wrapping_add(a1.wrapping_add((a0 >> i) & 1));
            t1 = t1.wrapping_add(t1);
            if c <= a1 {
                a1 -= c;
                t1 = t1.wrapping_add(1);
            }
        }
        if t1 > i64::MAX as u64 {
            return i64::MIN;
        }
        t1 as i64
    }
}

/// `av_rescale`: round to nearest, halfway cases away from zero.
pub fn rescale(a: i64, b: i64, c: i64) -> i64 {
    rescale_rnd(a, b, c, ROUND_NEAR_INF)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the function is meant to compute, for results that fit.
    fn reference(a: i64, b: i64, c: i64, rnd: u32) -> Option<i64> {
        let (a, b, c) = (i128::from(a), i128::from(b), i128::from(c));
        let p = a * b;
        let q = match rnd {
            ROUND_ZERO => p / c,
            ROUND_INF => {
                if p >= 0 {
                    (p + c - 1) / c
                } else {
                    -((-p + c - 1) / c)
                }
            }
            ROUND_DOWN => p.div_euclid(c),
            ROUND_UP => -((-p).div_euclid(c)),
            _ => {
                if p >= 0 {
                    (p + c / 2) / c
                } else {
                    -((-p + c / 2) / c)
                }
            }
        };
        i64::try_from(q).ok()
    }

    #[test]
    fn rounding_modes() {
        assert_eq!(rescale_rnd(7, 1, 2, ROUND_ZERO), 3);
        assert_eq!(rescale_rnd(7, 1, 2, ROUND_INF), 4);
        assert_eq!(rescale_rnd(7, 1, 2, ROUND_DOWN), 3);
        assert_eq!(rescale_rnd(7, 1, 2, ROUND_UP), 4);
        assert_eq!(rescale_rnd(7, 1, 2, ROUND_NEAR_INF), 4);
        assert_eq!(rescale_rnd(-7, 1, 2, ROUND_ZERO), -3);
        assert_eq!(rescale_rnd(-7, 1, 2, ROUND_INF), -4);
        assert_eq!(rescale_rnd(-7, 1, 2, ROUND_DOWN), -4);
        assert_eq!(rescale_rnd(-7, 1, 2, ROUND_UP), -3);
        assert_eq!(rescale_rnd(-7, 1, 2, ROUND_NEAR_INF), -4);
        assert_eq!(rescale(5, 1, 10), 1);
        assert_eq!(rescale(4, 1, 10), 0);
    }

    #[test]
    fn refused_arguments() {
        assert_eq!(rescale_rnd(1, 1, 0, ROUND_ZERO), i64::MIN);
        assert_eq!(rescale_rnd(1, 1, -5, ROUND_ZERO), i64::MIN);
        assert_eq!(rescale_rnd(1, -1, 5, ROUND_ZERO), i64::MIN);
        assert_eq!(rescale_rnd(1, 1, 5, 4), i64::MIN);
        assert_eq!(rescale_rnd(1, 1, 5, 6), i64::MIN);
        assert_eq!(rescale_rnd(i64::MAX, 1, 5, ROUND_UP | ROUND_PASS_MINMAX), i64::MAX);
        assert_eq!(rescale_rnd(i64::MIN, 1, 5, ROUND_UP | ROUND_PASS_MINMAX), i64::MIN);
        assert_eq!(rescale_rnd(11, 1, 5, ROUND_UP | ROUND_PASS_MINMAX), 3);
    }

    #[test]
    fn results_that_do_not_fit() {
        // Small path: the guard returns INT64_MIN.
        assert_eq!(rescale_rnd(i64::MAX, 2, 1, ROUND_ZERO), i64::MIN);
        // Large path: a quotient of 2^63 or more is reported as INT64_MIN
        // when its low 64 bits have the top bit set.
        assert_eq!(rescale_rnd(i64::MAX, 1 << 32, 1 << 31, ROUND_ZERO), i64::MIN);
        // INT64_MIN is negated through its neighbour.
        assert_eq!(rescale_rnd(i64::MIN, 1, 1, ROUND_ZERO), -i64::MAX);
    }

    #[test]
    fn matches_wide_arithmetic() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };
        let mut checked = [0u32; 2];
        for case in 0..200_000u32 {
            let sa = next() % 64;
            let sb = next() % 64;
            let sc = next() % 63;
            let mut a = (next() >> sa) as i64;
            if case % 3 == 0 {
                a = a.wrapping_neg();
            }
            let b = ((next() >> 1) >> sb) as i64;
            let c = (((next() >> 1) >> sc) as i64).max(1);
            for rnd in [ROUND_ZERO, ROUND_INF, ROUND_DOWN, ROUND_UP, ROUND_NEAR_INF] {
                // Only results that fit are compared; what the function
                // returns for the others is pinned by the fuzzer.
                if let Some(want) = reference(a, b, c, rnd) {
                    assert_eq!(rescale_rnd(a, b, c, rnd), want, "a={a} b={b} c={c} rnd={rnd}");
                    let big = b > i64::from(i32::MAX) || c > i64::from(i32::MAX);
                    checked[usize::from(big)] += 1;
                }
            }
        }
        assert!(checked[0] > 10_000 && checked[1] > 10_000, "{checked:?}");
    }
}
