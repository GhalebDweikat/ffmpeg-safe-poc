//! Port of the arithmetic of `libavformat/pcm.c`, the helper behind the
//! packets and the seeking of FFmpeg's raw-audio demuxers (AU, WAV, AIFF
//! and others): how many bytes the next packet has, and which byte a
//! timestamp is at.
//!
//! The C functions read the stream's parameters from FFmpeg's structures
//! at every call, so a caller that changes them between calls changes the
//! result. The functions here take the same values as arguments, read by
//! the shim at the same moment.

use crate::rescale::{rescale, rescale_rnd, ROUND_DOWN, ROUND_UP};

/// `PCM_DEMUX_TARGET_FPS`
const TARGET_FPS: i64 = 10;

/// The stream parameters the C helper looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    /// `codecpar->block_align`
    pub block_align: i32,
    /// `av_get_bits_per_sample(codecpar->codec_id)`
    pub bits_per_sample: i32,
    /// `codecpar->bit_rate`
    pub bit_rate: i64,
    /// `codecpar->sample_rate`
    pub sample_rate: i32,
    /// `codecpar->ch_layout.nb_channels`
    pub channels: i32,
}

/// `av_log2` of a positive number.
fn log2(v: u32) -> u32 {
    31 - (v | 1).leading_zeros()
}

/// `ff_pcm_default_packet_size`: the size of the next packet in bytes, a
/// power-of-two number of blocks lasting about a tenth of a second. `None`
/// where the C function returns `AVERROR(EINVAL)`.
pub fn default_packet_size(p: &Params) -> Option<i32> {
    if p.block_align <= 0 {
        return None;
    }

    let max_samples = i32::MAX / p.block_align;
    let mut bitrate = p.bit_rate;

    // Don't trust the codecpar bitrate if we can calculate it ourselves
    if p.bits_per_sample > 0
        && p.sample_rate > 0
        && p.channels > 0
        && i64::from(p.sample_rate) * i64::from(p.channels) < i64::MAX / i64::from(p.bits_per_sample)
    {
        bitrate = i64::from(p.bits_per_sample) * i64::from(p.sample_rate) * i64::from(p.channels);
    }

    let nb_samples = if bitrate > 0 {
        let n = (bitrate / 8 / TARGET_FPS / i64::from(p.block_align)).clamp(1, i64::from(max_samples)) as i32;
        1i32 << log2(n as u32)
    } else {
        // Fallback to a size based method for a non-pcm codec with unknown bitrate
        (4096 / p.block_align).clamp(1, max_samples)
    };

    Some(p.block_align * nb_samples)
}

/// Where a seek lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekTarget {
    /// Byte offset in the file to continue reading at.
    pub pos: i64,
    /// The timestamp of the first packet read there (the stream's
    /// `cur_dts`), in the stream's time base.
    pub dts: i64,
}

/// `ff_pcm_read_seek` without its `avio_seek`: `None` where the C function
/// returns -1 before seeking.
///
/// `time_base` is the stream's (numerator, denominator), `data_offset` the
/// file position where the header ended, `backward` whether the caller
/// passed `AVSEEK_FLAG_BACKWARD`.
pub fn seek(p: &Params, time_base: (i32, i32), data_offset: i64, timestamp: i64, backward: bool) -> Option<SeekTarget> {
    let (num, den) = (i64::from(time_base.0), i64::from(time_base.1));

    // In C the product below is an `int` multiplication, whose overflow is
    // undefined; no header this crate accepts gets near it (see the
    // channel limit in the AU header), so wrapping is only there to keep
    // the function total.
    let block_align = if p.block_align != 0 {
        p.block_align
    } else {
        p.bits_per_sample.wrapping_mul(p.channels) >> 3
    };
    let byte_rate = if p.bit_rate != 0 {
        p.bit_rate >> 3
    } else {
        i64::from(block_align) * i64::from(p.sample_rate)
    };

    if block_align <= 0 || byte_rate <= 0 || timestamp.max(num) > i64::MAX / byte_rate {
        return None;
    }
    let timestamp = timestamp.max(0);
    let block_align = i64::from(block_align);

    // compute the position by aligning it to block_align
    let pos = rescale_rnd(
        timestamp * byte_rate,
        num,
        den * block_align,
        if backward { ROUND_DOWN } else { ROUND_UP },
    );

    if pos > (i64::MAX - data_offset.max(0)) / block_align {
        return None;
    }
    // (Wrapping only when the rescale above refused its arguments, which
    // needs a time base FFmpeg does not set.)
    let pos = pos.wrapping_mul(block_align);

    // recompute exact position
    let dts = rescale(pos, den, byte_rate.wrapping_mul(num));
    Some(SeekTarget { pos: pos.wrapping_add(data_offset), dts })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(block_align: i32, bits: i32, bit_rate: i64, rate: i32, ch: i32) -> Params {
        Params { block_align, bits_per_sample: bits, bit_rate, sample_rate: rate, channels: ch }
    }

    #[test]
    fn packet_sizes() {
        // 16-bit stereo at 44100 Hz: 176400 bytes a second, 4410 blocks in
        // a tenth, rounded down to 4096 blocks.
        assert_eq!(default_packet_size(&p(4, 16, 1_411_200, 44100, 2)), Some(16384));
        // 8-bit mono at 8000 Hz: 800 blocks, rounded down to 512.
        assert_eq!(default_packet_size(&p(1, 8, 64000, 8000, 1)), Some(512));
        // The bit rate is recomputed when it can be: the stored one is ignored.
        assert_eq!(default_packet_size(&p(1, 8, 1, 8000, 1)), Some(512));
        // No bits per sample (G.726): the stored bit rate is used.
        // 4000 bytes a second, 100 blocks in a tenth, rounded down to 64.
        assert_eq!(default_packet_size(&p(4, 0, 32000, 8000, 1)), Some(256));
        // No bit rate at all: 4096 bytes.
        assert_eq!(default_packet_size(&p(4, 0, 0, 8000, 1)), Some(4096));
        assert_eq!(default_packet_size(&p(3, 0, 0, 8000, 1)), Some(4095));
        assert_eq!(default_packet_size(&p(5000, 0, 0, 8000, 1)), Some(5000));
        // Very slow streams still get one block.
        assert_eq!(default_packet_size(&p(2, 16, 0, 1, 1)), Some(2));
        // Refused.
        assert_eq!(default_packet_size(&p(0, 16, 0, 8000, 1)), None);
        assert_eq!(default_packet_size(&p(-4, 16, 0, 8000, 1)), None);
        // The result never exceeds INT_MAX.
        assert_eq!(default_packet_size(&p(i32::MAX, 8, i64::MAX, i32::MAX, 1)), Some(i32::MAX));
        // A bit rate too large to compute is not computed.
        assert_eq!(default_packet_size(&p(1, 64, 0, i32::MAX, i32::MAX)), Some(4096));
        assert_eq!(default_packet_size(&p(3, 0, i64::MAX, 0, 0)), Some(3 << 29));
    }

    #[test]
    fn seeks() {
        let s16 = p(4, 16, 1_411_200, 44100, 2);
        // One second in: 44100 blocks of 4 bytes after a 24-byte header.
        assert_eq!(seek(&s16, (1, 44100), 24, 44100, false), Some(SeekTarget { pos: 24 + 176_400, dts: 44100 }));
        // Negative timestamps go to the start.
        assert_eq!(seek(&s16, (1, 44100), 24, -5, true), Some(SeekTarget { pos: 24, dts: 0 }));
        assert_eq!(seek(&s16, (1, 44100), 24, i64::MIN, false), Some(SeekTarget { pos: 24, dts: 0 }));
        // Too far to compute.
        assert_eq!(seek(&s16, (1, 44100), 24, i64::MAX / 176_400 + 1, false), None);
        assert!(seek(&s16, (1, 44100), 24, i64::MAX / 176_400, false).is_some());
        // A block size that does not divide the byte rate: the direction
        // of the seek decides the rounding. 3-byte blocks, 100 bytes a
        // second, time base 1/10: timestamp 1 is 10 bytes, 3.33 blocks.
        let odd = p(3, 0, 800, 10, 1);
        assert_eq!(seek(&odd, (1, 10), 0, 1, true), Some(SeekTarget { pos: 9, dts: 1 }));
        assert_eq!(seek(&odd, (1, 10), 0, 1, false), Some(SeekTarget { pos: 12, dts: 1 }));
        // No block size: computed from the sample size; no bit rate:
        // computed from the block size.
        let bare = p(0, 16, 0, 8000, 2);
        assert_eq!(seek(&bare, (1, 8000), 100, 8000, false), Some(SeekTarget { pos: 100 + 32000, dts: 8000 }));
        // Refused.
        assert_eq!(seek(&p(0, 0, 64000, 8000, 1), (1, 8000), 0, 0, false), None);
        assert_eq!(seek(&p(-1, 8, 64000, 8000, 1), (1, 8000), 0, 0, false), None);
        assert_eq!(seek(&p(1, 8, 4, 8000, 1), (1, 8000), 0, 0, false), None);
        assert_eq!(seek(&p(1, 8, -64000, 8000, 1), (1, 8000), 0, 0, false), None);
    }

    #[test]
    fn seek_far_away_gives_no_timestamp() {
        // Rounding up to the next block can push the timestamp computed
        // back from the position past INT64_MAX; the C code then stores
        // INT64_MIN (no timestamp) and seeks anyway. One byte a second,
        // 3-byte blocks, time base 1/10.
        let slow = p(3, 0, 8, 10, 1);
        let t = seek(&slow, (1, 10), 24, i64::MAX, false).unwrap();
        assert_eq!(t, SeekTarget { pos: 922_337_203_685_477_607, dts: i64::MIN });
        let t = seek(&slow, (1, 10), 24, i64::MAX, true).unwrap();
        assert_eq!(t, SeekTarget { pos: 922_337_203_685_477_604, dts: i64::MAX - 7 });
    }
}
