//! Safe Rust port of FFmpeg's Sun/NeXT AU demuxer: the demuxer half of
//! `libavformat/au.c`, with the helpers it relies on: `ff_codec_get_id`
//! (`libavformat/utils.c`), the packet-size and seek arithmetic of
//! `libavformat/pcm.c` (module [`pcm`]) and `av_rescale_rnd`
//! (`libavutil/mathematics.c`, module [`rescale`]).
//!
//! This crate does everything that depends on the bytes of the file: the
//! probe decision, the header, the stream parameters, the metadata in the
//! annotation field, the size of each packet and where a seek lands. It
//! does no I/O. The header reader is a state machine: it says which bytes
//! it wants next and how the end of the file is to be treated, the caller
//! reads them and hands them over. That keeps the order and the kind of
//! the reads the same as in the C demuxer, which matters because both are
//! visible to a caller (file position after a refused header, a byte past
//! the end of the file reading as zero).

#![forbid(unsafe_code)]

pub mod pcm;
pub mod rescale;

use std::collections::VecDeque;

/// `AVPROBE_SCORE_MAX`
pub const PROBE_SCORE_MAX: i32 = 100;

/// `au_probe`: the score for a file that starts with `buf`.
///
/// The magic alone is not enough: a header in which the header size, the
/// data size, the encoding, the sample rate or the channel count is zero
/// is not recognised (though `read_header` accepts some of those when the
/// format is forced).
pub fn probe(buf: &[u8]) -> i32 {
    let Some(header) = buf.first_chunk::<24>() else {
        return 0;
    };
    if header[..4] != *b".snd" {
        return 0;
    }
    if header[4..].chunks_exact(4).any(|word| word == [0; 4]) {
        return 0;
    }
    PROBE_SCORE_MAX
}

/// The codecs an AU file can hold, in the order the shim maps them to
/// FFmpeg's codec ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Codec {
    PcmMulaw = 0,
    PcmS8 = 1,
    PcmS16be = 2,
    PcmS24be = 3,
    PcmS32be = 4,
    PcmF32be = 5,
    PcmF64be = 6,
    AdpcmG726le = 7,
    AdpcmG722 = 8,
    PcmAlaw = 9,
}

const TAG_7262: u32 = u32::from_be_bytes(*b"7262");

/// `codec_au_tags`
pub const CODEC_TAGS: [(Codec, u32); 13] = [
    (Codec::PcmMulaw, 1),
    (Codec::PcmS8, 2),
    (Codec::PcmS16be, 3),
    (Codec::PcmS24be, 4),
    (Codec::PcmS32be, 5),
    (Codec::PcmF32be, 6),
    (Codec::PcmF64be, 7),
    (Codec::AdpcmG726le, 23),
    (Codec::AdpcmG722, 24),
    (Codec::AdpcmG726le, 25),
    (Codec::AdpcmG726le, 26),
    (Codec::PcmAlaw, 27),
    (Codec::AdpcmG726le, TAG_7262),
];

/// `ff_toupper4`: each of the four bytes in upper case.
fn toupper4(x: u32) -> u32 {
    u32::from_le_bytes(x.to_le_bytes().map(|b| b.to_ascii_uppercase()))
}

/// `ff_codec_get_id` on the AU table: an exact match first, then one that
/// ignores the case of the tag's bytes.
fn codec_get_id(tag: u32) -> Option<Codec> {
    CODEC_TAGS
        .iter()
        .find(|&&(_, t)| t == tag)
        .or_else(|| CODEC_TAGS.iter().find(|&&(_, t)| toupper4(t) == toupper4(tag)))
        .map(|&(codec, _)| codec)
}

/// `av_get_bits_per_sample` for the codecs of the table.
fn bits_per_sample(codec: Codec) -> i32 {
    match codec {
        Codec::PcmMulaw | Codec::PcmS8 | Codec::PcmAlaw => 8,
        Codec::PcmS16be => 16,
        Codec::PcmS24be => 24,
        Codec::PcmS32be | Codec::PcmF32be => 32,
        Codec::PcmF64be => 64,
        Codec::AdpcmG722 => 4,
        Codec::AdpcmG726le => 0,
    }
}

/// `BLOCK_SIZE`
const BLOCK_SIZE: i32 = 1024;

/// What the header says about the one audio stream of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    pub codec: Codec,
    /// The encoding field as it is in the file.
    pub codec_tag: u32,
    pub channels: i32,
    pub sample_rate: i32,
    pub bits_per_coded_sample: i32,
    pub bit_rate: i64,
    pub block_align: i32,
    /// In samples; `None` when the header gives no data size.
    pub duration: Option<i64>,
    pub start_time: i64,
    /// (numerator, denominator)
    pub time_base: (i32, i32),
    pub pts_wrap_bits: i32,
}

/// Why a header is refused, in the order the C demuxer checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    /// The file does not start with `.snd`.
    NotAu,
    /// A data size that is negative as a signed number and not the
    /// "unknown" value of all ones.
    NegativeDataSize(i32),
    /// The file ends inside the annotation field.
    Eof,
    /// An encoding that is not in the table.
    UnknownCodec(u32),
    /// A codec without a sample size (none of the table's has this).
    UnknownBitsPerSample,
    InvalidChannels(u32),
    InvalidSampleRate(u32),
}

/// What the caller is to do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Read `n` bytes and hand them to [`HeaderReader::step`]. If
    /// `check_eof` is false, bytes past the end of the file are zero (what
    /// `avio_r8` gives) and exactly `n` are handed over. If it is true,
    /// the end of the file is tested before every byte (`avio_feof`);
    /// fewer than `n` bytes with `eof` set are handed over when it is
    /// reached.
    Read { n: usize, check_eof: bool },
    /// The header is complete: see [`HeaderReader::stream`].
    Done,
    Error(HeaderError),
    /// The caller did not do what the previous step asked for.
    Misuse,
}

/// Most bytes asked for in one step.
pub const MAX_READ: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Start,
    Tag,
    Sizes,
    Fields,
    Annotation,
    Finished,
}

/// `au_read_header` as a state machine.
pub struct HeaderReader {
    stage: Stage,
    /// Bytes asked for by the previous step.
    asked: usize,
    header_size: i32,
    data_size: i32,
    id: u32,
    rate: u32,
    channels: u32,
    /// Bytes of the annotation field not yet seen.
    remaining: u32,
    annotation: Annotation,
    stream: Option<Stream>,
}

impl Default for HeaderReader {
    fn default() -> Self {
        Self::new()
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

impl HeaderReader {
    pub fn new() -> Self {
        HeaderReader {
            stage: Stage::Start,
            asked: 0,
            header_size: 0,
            data_size: 0,
            id: 0,
            rate: 0,
            channels: 0,
            remaining: 0,
            annotation: Annotation::new(),
            stream: None,
        }
    }

    fn ask(&mut self, stage: Stage, n: usize, check_eof: bool) -> Step {
        self.stage = stage;
        self.asked = n;
        Step::Read { n, check_eof }
    }

    fn stop(&mut self, step: Step) -> Step {
        self.stage = Stage::Finished;
        self.asked = 0;
        step
    }

    /// Hand over the bytes the previous step asked for (none the first
    /// time) and get the next step. `eof` reports that the end of the file
    /// was found where the previous step asked for it to be tested.
    pub fn step(&mut self, data: &[u8], eof: bool) -> Step {
        match self.stage {
            Stage::Start => {
                if !data.is_empty() {
                    return self.stop(Step::Misuse);
                }
                self.ask(Stage::Tag, 4, false)
            }
            Stage::Tag => {
                if data.len() != self.asked {
                    return self.stop(Step::Misuse);
                }
                if data != b".snd" {
                    return self.stop(Step::Error(HeaderError::NotAu));
                }
                self.ask(Stage::Sizes, 8, false)
            }
            Stage::Sizes => {
                if data.len() != self.asked {
                    return self.stop(Step::Misuse);
                }
                self.header_size = be32(&data[0..4]) as i32;
                self.data_size = be32(&data[4..8]) as i32;
                // -1 (all ones) means "unknown"; any other negative size is refused.
                if self.data_size < 0 && self.data_size != -1 {
                    return self.stop(Step::Error(HeaderError::NegativeDataSize(self.data_size)));
                }
                self.ask(Stage::Fields, 12, false)
            }
            Stage::Fields => {
                if data.len() != self.asked {
                    return self.stop(Step::Misuse);
                }
                self.id = be32(&data[0..4]);
                self.rate = be32(&data[4..8]);
                self.channels = be32(&data[8..12]);
                // Whatever the header has beyond its 24 fixed bytes is the
                // annotation field; a header size below 24 is not an error.
                self.remaining = if self.header_size > 24 { (self.header_size - 24) as u32 } else { 0 };
                self.next_annotation_read()
            }
            Stage::Annotation => {
                if data.len() > self.asked {
                    return self.stop(Step::Misuse);
                }
                for &c in data {
                    self.annotation.push(c);
                }
                self.remaining -= data.len() as u32;
                if eof {
                    return self.stop(Step::Error(HeaderError::Eof));
                }
                if data.is_empty() {
                    // Neither bytes nor the end of the file.
                    return self.stop(Step::Misuse);
                }
                self.next_annotation_read()
            }
            Stage::Finished => Step::Misuse,
        }
    }

    fn next_annotation_read(&mut self) -> Step {
        if self.remaining > 0 {
            let n = (self.remaining as usize).min(MAX_READ);
            return self.ask(Stage::Annotation, n, true);
        }
        match self.finish() {
            Ok(stream) => {
                self.stream = Some(stream);
                self.stop(Step::Done)
            }
            Err(e) => self.stop(Step::Error(e)),
        }
    }

    /// The checks and the arithmetic that follow the annotation field.
    fn finish(&self) -> Result<Stream, HeaderError> {
        let (id, rate, channels) = (self.id, self.rate, self.channels);
        let codec = codec_get_id(id).ok_or(HeaderError::UnknownCodec(id))?;

        let mut bps = bits_per_sample(codec);
        let mut ba = 0;
        if codec == Codec::AdpcmG726le {
            if id == TAG_7262 {
                bps = 2;
            } else {
                // Encodings 23, 25 and 26 are G.726 with 4, 3 and 5 bits
                // per sample (24 is G.722).
                const BPCSS: [i32; 4] = [4, 0, 3, 5];
                let i = id.checked_sub(23).filter(|&i| i < 4).ok_or(HeaderError::UnknownBitsPerSample)?;
                ba = BPCSS[i as usize];
                bps = ba;
            }
        } else if bps == 0 {
            return Err(HeaderError::UnknownBitsPerSample);
        }
        if bps <= 0 {
            return Err(HeaderError::UnknownBitsPerSample);
        }

        if channels == 0 || channels >= (i32::MAX / (BLOCK_SIZE * bps >> 3)) as u32 {
            return Err(HeaderError::InvalidChannels(channels));
        }
        if rate == 0 || rate > i32::MAX as u32 {
            return Err(HeaderError::InvalidSampleRate(rate));
        }

        let bps_u = bps as u32;
        Ok(Stream {
            codec,
            codec_tag: id,
            channels: channels as i32,
            sample_rate: rate as i32,
            bits_per_coded_sample: bps,
            // The C code multiplies three 32-bit unsigned numbers, so the
            // bit rate is the product modulo 2^32 (and can be zero).
            bit_rate: i64::from(channels.wrapping_mul(rate).wrapping_mul(bps_u)),
            // For G.726 by encoding number the block size is the sample
            // size, whatever the channel count.
            block_align: if ba != 0 { ba } else { ((bps_u * channels / 8) as i32).max(1) },
            duration: if self.data_size != -1 {
                Some((i64::from(self.data_size) << 3) / (i64::from(channels) * i64::from(bps)))
            } else {
                None
            },
            start_time: 0,
            time_base: (1, rate as i32),
            pts_wrap_bits: 64,
        })
    }

    /// The stream, once [`Step::Done`] was returned.
    pub fn stream(&self) -> Option<&Stream> {
        self.stream.as_ref()
    }

    /// The next metadata entry completed by the bytes handed over so far:
    /// (key, value), to be set in that order, a later entry replacing an
    /// earlier one with the same key.
    pub fn next_tag(&mut self) -> Option<(&'static str, Vec<u8>)> {
        self.annotation.entries.pop_front().map(|(k, v)| (KEYS[k], v))
    }
}

/// The metadata keys the annotation field can set.
pub const KEYS: [&str; 5] = ["title", "artist", "album", "track", "genre"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnotationState {
    Key,
    Value,
    Finished,
}

/// `au_read_annotation`: `key=value` lines, ended by a zero byte.
///
/// Only `=` and a zero byte are special while a key is read, so a line
/// without `=` becomes the start of the next line's key (newline
/// included) and that entry is lost. A value ends at a newline or a zero
/// byte; one that is cut off by the end of the field is dropped.
struct Annotation {
    state: AnnotationState,
    /// The key or value being collected.
    token: Vec<u8>,
    key: Vec<u8>,
    entries: VecDeque<(usize, Vec<u8>)>,
}

impl Annotation {
    fn new() -> Self {
        Annotation { state: AnnotationState::Key, token: Vec::new(), key: Vec::new(), entries: VecDeque::new() }
    }

    fn push(&mut self, c: u8) {
        match self.state {
            AnnotationState::Key => {
                if c == 0 {
                    self.state = AnnotationState::Finished;
                } else if c == b'=' {
                    self.key = std::mem::take(&mut self.token);
                    self.state = AnnotationState::Value;
                } else {
                    self.token.push(c);
                }
            }
            AnnotationState::Value => {
                if c == 0 || c == b'\n' {
                    let value = std::mem::take(&mut self.token);
                    if let Some(i) = KEYS.iter().position(|k| k.as_bytes().eq_ignore_ascii_case(&self.key)) {
                        self.entries.push_back((i, value));
                    }
                    self.key.clear();
                    self.state = if c == 0 { AnnotationState::Finished } else { AnnotationState::Key };
                } else {
                    self.token.push(c);
                }
            }
            AnnotationState::Finished => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(header_size: u32, data_size: u32, id: u32, rate: u32, channels: u32) -> Vec<u8> {
        let mut h = b".snd".to_vec();
        for v in [header_size, data_size, id, rate, channels] {
            h.extend_from_slice(&v.to_be_bytes());
        }
        h
    }

    /// Drive the reader over a whole file the way the shim does.
    fn read(file: &[u8]) -> (Result<Stream, HeaderError>, Vec<(&'static str, Vec<u8>)>, usize) {
        let mut r = HeaderReader::new();
        let mut pos = 0;
        let mut tags = Vec::new();
        let mut data = Vec::new();
        let mut eof = false;
        // avio's end-of-file flag: set by a read that found nothing.
        let mut eof_reached = false;
        loop {
            let step = r.step(&data, eof);
            while let Some(t) = r.next_tag() {
                tags.push(t);
            }
            match step {
                Step::Read { n, check_eof } => {
                    data.clear();
                    eof = false;
                    for _ in 0..n {
                        if check_eof && eof_reached {
                            eof = true;
                            break;
                        }
                        if pos < file.len() {
                            data.push(file[pos]);
                            pos += 1;
                        } else {
                            eof_reached = true;
                            data.push(0);
                        }
                    }
                }
                Step::Done => return (Ok(*r.stream().unwrap()), tags, pos),
                Step::Error(e) => return (Err(e), tags, pos),
                Step::Misuse => panic!("misuse"),
            }
        }
    }

    fn stream(file: &[u8]) -> Stream {
        read(file).0.unwrap()
    }

    #[test]
    fn probe_decision() {
        let h = header(24, 100, 3, 44100, 2);
        assert_eq!(probe(&h), 100);
        assert_eq!(probe(&h[..23]), 0);
        assert_eq!(probe(&[]), 0);
        let mut bad = h.clone();
        bad[0] = b'S';
        assert_eq!(probe(&bad), 0);
        // Any zero field makes the probe say no.
        for field in 0..5 {
            let mut z = h.clone();
            z[4 + 4 * field..8 + 4 * field].fill(0);
            assert_eq!(probe(&z), 0, "field {field}");
            z[7 + 4 * field] = 1;
            assert_eq!(probe(&z), 100, "field {field}");
        }
        // What follows the header does not matter.
        let mut long = h.clone();
        long.extend_from_slice(&[0; 40]);
        assert_eq!(probe(&long), 100);
    }

    #[test]
    fn every_encoding() {
        // (id, codec, bits, block size for 2 channels)
        let cases = [
            (1, Codec::PcmMulaw, 8, 2),
            (2, Codec::PcmS8, 8, 2),
            (3, Codec::PcmS16be, 16, 4),
            (4, Codec::PcmS24be, 24, 6),
            (5, Codec::PcmS32be, 32, 8),
            (6, Codec::PcmF32be, 32, 8),
            (7, Codec::PcmF64be, 64, 16),
            (23, Codec::AdpcmG726le, 4, 4),
            (24, Codec::AdpcmG722, 4, 1),
            (25, Codec::AdpcmG726le, 3, 3),
            (26, Codec::AdpcmG726le, 5, 5),
            (27, Codec::PcmAlaw, 8, 2),
            (TAG_7262, Codec::AdpcmG726le, 2, 1),
        ];
        for (id, codec, bits, block_align) in cases {
            let s = stream(&header(24, 8000, id, 8000, 2));
            assert_eq!(s.codec, codec, "id {id}");
            assert_eq!(s.codec_tag, id);
            assert_eq!(s.bits_per_coded_sample, bits, "id {id}");
            assert_eq!(s.block_align, block_align, "id {id}");
            assert_eq!(s.bit_rate, 2 * 8000 * i64::from(bits), "id {id}");
            assert_eq!(s.duration, Some(64000 / (2 * i64::from(bits))), "id {id}");
            assert_eq!((s.channels, s.sample_rate), (2, 8000));
            assert_eq!((s.start_time, s.time_base, s.pts_wrap_bits), (0, (1, 8000), 64));
        }
        for id in [0, 8, 22, 28, 0x100, 0x0100_0000, u32::MAX] {
            assert_eq!(read(&header(24, 8000, id, 8000, 2)).0, Err(HeaderError::UnknownCodec(id)));
        }
    }

    #[test]
    fn limits() {
        // Channels: fewer than INT_MAX / (128 * bits).
        assert_eq!(stream(&header(24, 0, 3, 8000, 1_048_574)).channels, 1_048_574);
        assert_eq!(read(&header(24, 0, 3, 8000, 1_048_575)).0, Err(HeaderError::InvalidChannels(1_048_575)));
        assert_eq!(read(&header(24, 0, 3, 8000, 0)).0, Err(HeaderError::InvalidChannels(0)));
        assert_eq!(stream(&header(24, 0, TAG_7262, 8000, 8_388_606)).block_align, 2_097_151);
        assert!(read(&header(24, 0, TAG_7262, 8000, 8_388_607)).0.is_err());
        // Sample rate: 1 to INT_MAX.
        assert_eq!(stream(&header(24, 0, 3, 0x7FFF_FFFF, 1)).sample_rate, i32::MAX);
        assert_eq!(read(&header(24, 0, 3, 0x8000_0000, 1)).0, Err(HeaderError::InvalidSampleRate(0x8000_0000)));
        assert_eq!(read(&header(24, 0, 3, 0, 1)).0, Err(HeaderError::InvalidSampleRate(0)));
        // The channel count is checked before the sample rate, the codec before both.
        assert_eq!(read(&header(24, 0, 3, 0, 0)).0, Err(HeaderError::InvalidChannels(0)));
        assert_eq!(read(&header(24, 0, 9, 0, 0)).0, Err(HeaderError::UnknownCodec(9)));
        // Data size: -1 is "unknown", other negative values are refused
        // before anything else is looked at.
        assert_eq!(stream(&header(24, u32::MAX, 3, 8000, 1)).duration, None);
        assert_eq!(read(&header(24, 0x8000_0000, 9, 0, 0)).0, Err(HeaderError::NegativeDataSize(i32::MIN)));
        assert_eq!(read(&header(24, 0xFFFF_FFFE, 3, 8000, 1)).0, Err(HeaderError::NegativeDataSize(-2)));
        assert_eq!(stream(&header(24, 0x7FFF_FFFF, 1, 8000, 1)).duration, Some(i64::from(i32::MAX)));
        // One channel of 4-bit G.722 is half a byte per sample; a block is
        // never empty.
        assert_eq!(stream(&header(24, 0, 24, 8000, 1)).block_align, 1);
        // Header sizes below 24 are taken as 24.
        for size in [0, 1, 23, 0x8000_0000, u32::MAX] {
            let (s, tags, pos) = read(&header(size, 0, 3, 8000, 1));
            assert!(s.is_ok() && tags.is_empty() && pos == 24, "size {size}");
        }
    }

    #[test]
    fn bit_rate_wraps_at_32_bits() {
        let s = stream(&header(24, 0, 3, 1_000_000, 1000));
        assert_eq!(s.bit_rate, 16_000_000_000 % (1 << 32));
        let s = stream(&header(24, 0, 5, 1 << 27, 1));
        assert_eq!(s.bit_rate, 0);
    }

    #[test]
    fn refused_headers_stop_reading_early() {
        // Not AU: only the magic was read.
        assert_eq!(read(b"RIFFxxxxxxxxxxxxxxxxxxxxxxxxxxxx"), (Err(HeaderError::NotAu), vec![], 4));
        // Bad data size: the last three fields were not read.
        let (e, _, pos) = read(&header(24, 0x8000_0000, 3, 8000, 1));
        assert_eq!((e, pos), (Err(HeaderError::NegativeDataSize(i32::MIN)), 12));
        // An unknown codec is only reported after the annotation was read.
        let mut f = header(28, 0, 99, 8000, 1);
        f.extend_from_slice(b"abcdefgh");
        let (e, _, pos) = read(&f);
        assert_eq!((e, pos), (Err(HeaderError::UnknownCodec(99)), 28));
    }

    #[test]
    fn truncated_headers_read_as_zeros() {
        let h = header(24, 0, 3, 8000, 0x0000_0100);
        // Without its last byte the channel count is still 256.
        assert_eq!(stream(&h[..23]).channels, 256);
        // Without the last two it reads as zero.
        assert_eq!(read(&h[..22]).0, Err(HeaderError::InvalidChannels(0)));
        assert_eq!(read(b".snd").0, Err(HeaderError::UnknownCodec(0)));
        assert_eq!(read(b".sn").0, Err(HeaderError::NotAu));
    }

    fn annotated(text: &[u8]) -> Vec<u8> {
        let mut f = header(24 + text.len() as u32, 0, 3, 8000, 1);
        f.extend_from_slice(text);
        f
    }

    fn tags(text: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
        let (s, tags, pos) = read(&annotated(text));
        assert!(s.is_ok());
        assert_eq!(pos, 24 + text.len());
        tags
    }

    fn t(k: &'static str, v: &str) -> (&'static str, Vec<u8>) {
        (k, v.as_bytes().to_vec())
    }

    #[test]
    fn annotation() {
        assert_eq!(tags(b"title=Song\0"), [t("title", "Song")]);
        assert_eq!(tags(b"title=Song\nartist=Me\nalbum=A\ntrack=3\ngenre=G\0"),
                   [t("title", "Song"), t("artist", "Me"), t("album", "A"), t("track", "3"), t("genre", "G")]);
        // Keys are matched without regard to case and reported in lower case.
        assert_eq!(tags(b"TITLE=a\nArTiSt=b\n"), [t("title", "a"), t("artist", "b")]);
        // Unknown keys are dropped; nothing after the zero byte counts.
        assert_eq!(tags(b"date=1999\ntitle=x\0artist=y\n"), [t("title", "x")]);
        // A value may be empty and may contain '='.
        assert_eq!(tags(b"title=\nartist=a=b\n"), [t("title", ""), t("artist", "a=b")]);
        // A value the field ends in the middle of is dropped.
        assert_eq!(tags(b"title=x\nartist=unterminated"), [t("title", "x")]);
        // A line without '=' swallows the next line's key.
        assert_eq!(tags(b"hello\ntitle=x\nartist=y\n"), [t("artist", "y")]);
        // Keys must match completely.
        assert!(tags(b"titles=x\n title=y\ntitl=z\n=w\n").is_empty());
        // Repeated keys are all reported, in order.
        assert_eq!(tags(b"title=1\ntitle=2\n"), [t("title", "1"), t("title", "2")]);
        // A plain comment, as most real files have.
        assert!(tags(b"recorded with a microphone\0\0\0").is_empty());
        // Longer than one read.
        let mut long = b"title=".to_vec();
        long.extend(std::iter::repeat_n(b'x', 5000));
        long.extend_from_slice(b"\nartist=y\n");
        assert_eq!(tags(&long), [("title", vec![b'x'; 5000]), t("artist", "y")]);
    }

    #[test]
    fn file_ends_in_the_annotation() {
        // The first read past the end gives a zero byte, which ends the
        // value like a real one; the read after that fails.
        let mut f = annotated(b"title=abc\n\n\n\n");
        f.truncate(24 + 9);
        let (s, tags, _) = read(&f);
        assert_eq!((s, tags), (Err(HeaderError::Eof), vec![t("title", "abc")]));
        // If that phantom byte is the last of the field, the header is accepted.
        let mut f = annotated(b"title=abc\n");
        f.truncate(24 + 9);
        let (s, tags, pos) = read(&f);
        assert!(s.is_ok());
        assert_eq!((tags, pos), (vec![t("title", "abc")], 24 + 9));
    }

    #[test]
    fn reader_refuses_misuse() {
        let mut r = HeaderReader::new();
        assert_eq!(r.step(&[1], false), Step::Misuse);
        let mut r = HeaderReader::new();
        assert_eq!(r.step(&[], false), Step::Read { n: 4, check_eof: false });
        assert_eq!(r.step(b".sn", false), Step::Misuse);
        assert_eq!(r.step(b".snd", false), Step::Misuse);
        let mut r = HeaderReader::new();
        r.step(&[], false);
        r.step(b".snd", false);
        r.step(&[0, 0, 0, 30, 0, 0, 0, 0], false);
        assert_eq!(r.step(&[0, 0, 0, 3, 0, 0, 0x1f, 0x40, 0, 0, 0, 1], false), Step::Read { n: 6, check_eof: true });
        assert_eq!(r.step(&[], false), Step::Misuse);
    }

    #[test]
    fn tag_lookup_ignores_case_like_the_c_table_walk() {
        // No tag of the table has a letter in it, so the second,
        // case-insensitive walk finds nothing the first did not.
        for (_, tag) in CODEC_TAGS {
            assert_eq!(toupper4(tag), tag);
        }
        assert_eq!(toupper4(u32::from_le_bytes(*b"a1z{")), u32::from_le_bytes(*b"A1Z{"));
        assert_eq!(codec_get_id(u32::from_be_bytes(*b"7262")), Some(Codec::AdpcmG726le));
    }
}
