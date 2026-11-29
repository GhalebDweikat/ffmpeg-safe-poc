//! The last two loops over the samples at the end of
//! `ff_mjpeg_decode_frame_from_buf`: what the C decoder does to a picture of
//! four components that it takes for CMYK or YCCK.
//!
//! Such a picture is output with four planes, the fourth being K. Both
//! loops multiply the other three by K (a scale of 0 to 255, so
//! `x * k * 257 >> 16` stands for `x * k / 255`, rounded down a little
//! differently) and then set the fourth plane to 255 everywhere: what
//! leaves the decoder is the colour with black folded in and an opaque
//! "alpha" plane. 8-bit samples; all four planes have the picture's size.

use crate::scan::Plane;

/// Row `y` of each of the four planes, if they are four planes of one size.
fn rows<'a>(planes: &'a mut [Plane<'_>], y: usize) -> Option<[&'a mut [u8]; 4]> {
    let [p0, p1, p2, p3] = planes else {
        return None;
    };
    let (w, h) = (p0.w, p0.h);
    if [p1.w, p2.w, p3.w] != [w; 3] || [p1.h, p2.h, p3.h] != [h; 3] || y >= h {
        return None;
    }
    Some([
        p0.data.get_mut(y * p0.stride..y * p0.stride + w)?,
        p1.data.get_mut(y * p1.stride..y * p1.stride + w)?,
        p2.data.get_mut(y * p2.stride..y * p2.stride + w)?,
        p3.data.get_mut(y * p3.stride..y * p3.stride + w)?,
    ])
}

/// Adobe transform 0 on a picture output as GBRAP: the components are C,
/// M, Y, K, decoded into planes 0 to 3. Each is scaled by K, and the three
/// colours change planes: plane 0 (green) gets M, plane 1 (blue) gets Y,
/// plane 2 (red) gets C.
pub fn cmyk(planes: &mut [Plane<'_>]) {
    let h = planes.first().map_or(0, |p| p.h);
    for y in 0..h {
        let Some([d0, d1, d2, d3]) = rows(planes, y) else {
            return;
        };
        for (((d0, d1), d2), d3) in d0.iter_mut().zip(d1.iter_mut()).zip(d2.iter_mut()).zip(d3.iter_mut()) {
            let k = u32::from(*d3);
            let r = u32::from(*d0) * k;
            let g = u32::from(*d1) * k;
            let b = u32::from(*d2) * k;
            *d0 = ((g * 257) >> 16) as u8;
            *d1 = ((b * 257) >> 16) as u8;
            *d2 = ((r * 257) >> 16) as u8;
            *d3 = 255;
        }
    }
}

/// Adobe transform 2 on a picture output as YUVA444P: the components are
/// Y, Cb, Cr, K. The luma is inverted and scaled by K; the two chroma
/// planes are mirrored around 128 and their distance from it scaled by K.
/// The planes stay where they are.
pub fn ycck(planes: &mut [Plane<'_>]) {
    let h = planes.first().map_or(0, |p| p.h);
    for y in 0..h {
        let Some([d0, d1, d2, d3]) = rows(planes, y) else {
            return;
        };
        for (((d0, d1), d2), d3) in d0.iter_mut().zip(d1.iter_mut()).zip(d2.iter_mut()).zip(d3.iter_mut()) {
            let k = i32::from(*d3);
            let r = (255 - i32::from(*d0)) * k;
            let g = (128 - i32::from(*d1)) * k;
            let b = (128 - i32::from(*d2)) * k;
            // The shift of a negative value rounds down, as in C.
            *d0 = ((r * 257) >> 16) as u8;
            *d1 = (((g * 257) >> 16) + 128) as u8;
            *d2 = (((b * 257) >> 16) + 128) as u8;
            *d3 = 255;
        }
    }
}
