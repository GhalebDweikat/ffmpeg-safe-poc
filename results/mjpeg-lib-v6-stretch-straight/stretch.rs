//! The two loops at the end of `ff_mjpeg_decode_frame_from_buf` that widen
//! and heighten planes in place. The C decoder uses them for layouts in
//! which a component is coded smaller than the plane of the pixel format it
//! chose: the component is decoded into the top left of its plane and then
//! stretched over the rest (`upscale_h`, `upscale_v`). 8-bit samples.
//!
//! Both loops work in place and read samples the same pass has already
//! written, so the order of the writes is part of the result. Each function
//! here goes through the samples in the order of the C loop.

use crate::scan::Plane;

/// `upscale_h` 1: a row coded at half its width.
fn widen2(line: &mut [u8]) {
    let w = line.len();
    if w == 0 {
        return;
    }
    line[w - 1] = line[(w - 1) / 2];
    for index in (1..w.saturating_sub(1)).rev() {
        line[index] = ((u32::from(line[index / 2]) + u32::from(line[(index + 1) / 2])) >> 1) as u8;
    }
}

/// `upscale_h` 2: a row coded at a third of its width.
fn widen3(line: &mut [u8]) {
    let w = line.len();
    if w == 0 {
        return;
    }
    line[w - 1] = line[(w - 1) / 3];
    if w > 1 {
        line[w - 2] = line[w - 1];
    }
    for index in (1..w.saturating_sub(2)).rev() {
        let sum = u32::from(line[index / 3]) + u32::from(line[(index + 1) / 3]) + u32::from(line[(index + 2) / 3]);
        line[index] = ((sum + 1) / 3) as u8;
    }
}

/// `upscale_h` 4: a row coded at a quarter of its width.
fn widen4(line: &mut [u8]) {
    let w = line.len();
    if w == 0 {
        return;
    }
    line[w - 1] = line[(w - 1) >> 2];
    if w > 1 {
        line[w - 2] = ((u32::from(line[(w - 1) >> 2]) * 3 + u32::from(line[(w - 2) >> 2])) >> 2) as u8;
    }
    if w > 2 {
        line[w - 3] = ((u32::from(line[(w - 1) >> 2]) + u32::from(line[(w - 2) >> 2])) >> 1) as u8;
    }
    for index in (1..w.saturating_sub(3)).rev() {
        let sum = u32::from(line[(index + 3) >> 2])
            + u32::from(line[(index + 2) >> 2])
            + u32::from(line[(index + 1) >> 2])
            + u32::from(line[index >> 2]);
        line[index] = (sum >> 2) as u8;
    }
}

/// The horizontal loop for one plane. When the plane is also heightened
/// by two afterwards, only the rows that pass reads are widened.
fn widen(p: &mut Plane<'_>, kind: u8, halved: bool) {
    let rows = if halved { (p.h + 1) >> 1 } else { p.h };
    for y in 0..rows {
        let Some(line) = p.data.get_mut(y * p.stride..y * p.stride + p.w) else {
            return;
        };
        match kind {
            1 => widen2(line),
            2 => widen3(line),
            4 => widen4(line),
            _ => {}
        }
    }
}

/// The vertical loop for one plane: `factor` 1 for rows coded at half the
/// height, 2 for two thirds. From the last row up; row `i` is made from
/// rows `i * factor / (factor + 1)` and the same of `i + 1`, which lie at
/// or above it and have not been rewritten yet (the second can be row `i`
/// itself).
fn heighten(p: &mut Plane<'_>, factor: u8) {
    let (w, h, stride) = (p.w, p.h, p.stride);
    let u = usize::from(factor);
    // Rows `stride` apart, each at least `w` long: what the caller checked.
    if w == 0 || h == 0 || stride < w || p.data.len() < stride * (h - 1) + w {
        return;
    }
    for i in (1..h).rev() {
        let s1 = i * u / (u + 1);
        let s2 = (i + 1) * u / (u + 1);
        if u != 2 && (s1 == s2 || i == h - 1) {
            p.data.copy_within(s1 * stride..s1 * stride + w, i * stride);
            continue;
        }
        let (above, rest) = p.data.split_at_mut(i * stride);
        let dst = &mut rest[..w];
        let a = &above[s1 * stride..s1 * stride + w];
        if s2 >= i {
            for (d, &x) in dst.iter_mut().zip(a) {
                *d = ((u16::from(x) + u16::from(*d)) >> 1) as u8;
            }
        } else {
            let b = &above[s2 * stride..s2 * stride + w];
            for ((d, &x), &y) in dst.iter_mut().zip(a).zip(b) {
                *d = ((u16::from(x) + u16::from(y)) >> 1) as u8;
            }
        }
    }
}

/// Stretch the planes of a finished picture as the frame header's layout
/// requires: all horizontal stretches first, then all vertical ones.
pub fn stretch(planes: &mut [Plane<'_>], up_h: &[u8; 4], up_v: &[u8; 4]) {
    for (i, p) in planes.iter_mut().enumerate().take(4) {
        if up_h[i] != 0 {
            widen(p, up_h[i], up_v[i] == 1);
        }
    }
    for (i, p) in planes.iter_mut().enumerate().take(4) {
        if up_v[i] != 0 {
            heighten(p, up_v[i]);
        }
    }
}
