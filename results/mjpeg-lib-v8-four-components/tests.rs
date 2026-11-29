use crate::huff::{count_codes, Table};
use crate::idct::{dc_only, put_scalar, Idct};
use crate::scan::{decode_block, find_ff, unescape, xbits, Reader, PAD, ZIGZAG_T};
use crate::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// Bit `i` of the data, zero after its end: the stream as FFmpeg's reader
/// sees it.
fn bit(data: &[u8], i: usize) -> u64 {
    data.get(i / 8).map_or(0, |b| u64::from(b >> (7 - i % 8) & 1))
}

fn padded(data: &[u8]) -> Vec<u8> {
    let mut v = data.to_vec();
    v.extend_from_slice(&[0; PAD]);
    v
}

/// The window reader against a reader that takes one bit at a time, on
/// random data and random step sizes, up to and past the end.
#[test]
fn reader_matches_bit_at_a_time() {
    let mut rng = Rng(1);
    for round in 0..3000 {
        let len = rng.below(40) as usize;
        let data: Vec<u8> = (0..len).map(|_| if round % 3 == 0 { 0xff } else { rng.below(256) as u8 }).collect();
        let buf = padded(&data);
        let mut rd = Reader::new(len);
        let mut pos = 0usize;
        for _ in 0..200 {
            let w = rd.peek(&buf);
            for k in 0..57 {
                assert_eq!(w >> (63 - k) & 1, bit(&data, pos + k), "round {round} pos {pos} bit {k}");
            }
            assert_eq!(rd.bits_left(), len as i64 * 8 - pos as i64);
            let n = rng.below(33);
            rd.skip(n);
            // FFmpeg's reader stops 8 bits after the end.
            pos = (pos + n as usize).min(len * 8 + 8);
            assert_eq!(rd.pos(), pos);
        }
    }
}

#[test]
fn magnitudes() {
    assert_eq!(xbits(1 << 63, 1), 1);
    assert_eq!(xbits(0, 1), -1);
    assert_eq!(xbits(0b101 << 61, 3), 5);
    assert_eq!(xbits(0b011 << 61, 3), -4);
    assert_eq!(xbits(0, 16), -65535);
    assert_eq!(xbits(u64::MAX, 16), 65535);
}

/// Random code lengths that fit the code space, sometimes leaving holes.
fn random_lens(rng: &mut Rng) -> [u8; 16] {
    let mut lens = [0u8; 16];
    // Split leaves of a tree until there are enough.
    let mut leaves = vec![1usize, 1];
    let most = if rng.below(4) == 0 { 250 } else { 30 };
    let want = 2 + rng.below(most) as usize;
    while leaves.len() < want {
        let i = if rng.below(3) == 0 { leaves.len() - 1 } else { rng.below(leaves.len() as u32) as usize };
        if leaves[i] >= 16 {
            if leaves.iter().all(|&l| l >= 16) {
                break;
            }
            continue;
        }
        leaves[i] += 1;
        let l = leaves[i];
        leaves.push(l);
    }
    // Drop some, for an incomplete code.
    if rng.below(3) == 0 {
        for _ in 0..rng.below(4) {
            if leaves.len() > 1 {
                let i = rng.below(leaves.len() as u32) as usize;
                leaves.swap_remove(i);
            }
        }
    }
    leaves.truncate(256);
    for l in leaves {
        lens[l - 1] += 1;
    }
    lens
}

/// The table lookup against a search through the list of codes.
#[test]
fn table_matches_code_list() {
    let mut rng = Rng(7);
    for round in 0..400 {
        let lens = random_lens(&mut rng);
        let n = count_codes(&lens).expect("valid lengths");
        let mut vals = [0u8; 256];
        for v in vals.iter_mut() {
            *v = rng.below(256) as u8;
        }
        let is_ac = round % 2 == 0;
        let mut t = Table::default();
        t.set(&lens, &vals, is_ac);

        // (length, code) in order.
        let mut codes = Vec::new();
        let mut code = 0u32;
        for (i, &c) in lens.iter().enumerate() {
            for _ in 0..c {
                codes.push((i as u32 + 1, code >> (15 - i)));
                code += 1 << (15 - i);
            }
        }
        assert_eq!(codes.len(), n);
        // Which 9-bit prefixes lead to a second table.
        let long: Vec<u32> = codes.iter().filter(|c| c.0 > 9).map(|c| c.1 >> (c.0 - 9)).collect();

        for _ in 0..3000 {
            let w = (u64::from(rng.next()) << 32 | u64::from(rng.next())) ^ if rng.below(8) == 0 { u64::MAX } else { 0 };
            let top16 = (w >> 48) as u32;
            let found = codes.iter().position(|&(len, code)| top16 >> (16 - len) == code);
            let expect = match found {
                Some(k) => {
                    let v = vals[k];
                    let sym = if !is_ac {
                        i32::from(v)
                    } else if v == 0 {
                        4096
                    } else {
                        i32::from(v) + 16
                    };
                    (sym, codes[k].0)
                }
                None if long.contains(&(top16 >> 7)) => (-1, 9),
                None => (-1, 0),
            };
            assert_eq!(t.lookup(w), expect, "round {round} window {w:016x} lens {lens:?}");
        }
    }
}

#[test]
fn overfull_lengths_are_rejected() {
    let mut lens = [0u8; 16];
    lens[0] = 3;
    assert_eq!(count_codes(&lens), None);
    lens[0] = 2;
    assert_eq!(count_codes(&lens), Some(2));
    lens[15] = 1;
    assert_eq!(count_codes(&lens), None);
    assert_eq!(count_codes(&[0; 16]), Some(0));
}

#[test]
fn find_ff_everywhere() {
    for len in 0..40 {
        for at in 0..len {
            let mut v = vec![0x12u8; len];
            v[at] = 0xff;
            for from in 0..=len + 2 {
                let expect = if from <= at { Some(at) } else { None };
                assert_eq!(find_ff(&v, from), expect, "len {len} at {at} from {from}");
            }
        }
        assert_eq!(find_ff(&vec![0xfeu8; len], 0), None);
    }
}

#[test]
fn unescape_cases() {
    let mut out = Vec::new();
    let data = |out: &Vec<u8>| out[..out.len() - PAD].to_vec();
    // Stuffed byte, then a restart marker, which is consumed.
    let b = [1, 0xff, 0, 2, 0xff, 0xd3, 9, 9];
    assert_eq!(unescape(&b, 0, &mut out), 6);
    assert_eq!(data(&out), [1, 0xff, 2]);
    // Fill bytes before a marker; another marker is left in place.
    let b = [5, 0xff, 0xff, 0xff, 0xd9, 7];
    assert_eq!(unescape(&b, 0, &mut out), 3);
    assert_eq!(data(&out), [5]);
    assert_eq!(unescape(&b, 3, &mut out), 3);
    assert_eq!(data(&out), [] as [u8; 0]);
    // No marker: everything, including a last 0xFF.
    let b = [5, 6, 0xff];
    assert_eq!(unescape(&b, 0, &mut out), 3);
    assert_eq!(data(&out), [5, 6, 0xff]);
    // Two 0xFF at the end count as a marker.
    let b = [5, 6, 0xff, 0xff];
    assert_eq!(unescape(&b, 0, &mut out), 2);
    assert_eq!(data(&out), [5, 6]);
    // A byte below 0xC0 after 0xFF ends the data too.
    let b = [5, 0xff, 0x01, 6];
    assert_eq!(unescape(&b, 0, &mut out), 1);
    assert_eq!(data(&out), [5]);
    assert_eq!(unescape(&b, 9, &mut out), 4);
}

#[test]
fn dc_only_shortcut_matches_idct() {
    for kind in [Idct::C, Idct::X86] {
        for dc in i16::MIN..=i16::MAX {
            let mut block = [0i16; 64];
            block[0] = dc;
            let v = dc_only(dc, kind);
            assert_eq!(put_scalar(&block, kind), [u64::from_le_bytes([v; 8]); 8], "{kind:?} {dc}");
        }
    }
}

// --- whole packets -----------------------------------------------------

const BITS_DC_LUM: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const BITS_AC_LUM: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const VAL_AC_LUM: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71,
    0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72,
    0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37,
    0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
    0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83,
    0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3,
    0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

/// The state of a decoder that has just been opened: the default tables
/// at indexes 0 and 1 (here the luma tables for both).
fn fresh_state() -> Box<State> {
    let mut st: Box<State> = Box::new(State {
        coefs_finished: [0; 4],
        quant: [[0; 64]; 4],
        qscale: [0; 4],
        restart_interval: 0,
        width: 0,
        height: 0,
        bits: 0,
        nb_components: 0,
        component_id: [0; 4],
        h_count: [0; 4],
        v_count: [0; 4],
        quant_index: [0; 4],
        h_max: 0,
        v_max: 0,
        first_picture: 1,
        interlaced: 0,
        got_picture: 0,
        rgb: 0,
        lossless: 0,
        ls: 0,
        progressive: 0,
        nb_seq_component_scans: 0,
        cur_scan: 0,
        nb_components_sos: 0,
        ss: 0,
        se: 0,
        ah: 0,
        al: 0,
        mb_width: 0,
        mb_height: 0,
        comp_index: [0; 4],
        dc_index: [0; 4],
        ac_index: [0; 4],
        nb_blocks: [0; 4],
        h_scount: [0; 4],
        v_scount: [0; 4],
        quant_sindex: [0; 4],
        cs_itu601: 0,
        adobe_transform: -1,
        sar_num: 0,
        sar_den: 1,
        profile: -99,
        pegasus_rct: 0,
        flipped: 0,
        orig_height: 0,
        huff_len: [[[0; 16]; 4]; 2],
        huff_val: [[[0; 256]; 4]; 2],
        huff_valid: [[0; 4]; 2],
        huff_dirty: [[0; 4]; 2],
        huff_valid2: [0; 4],
    });
    for index in 0..2 {
        st.huff_len[0][index] = BITS_DC_LUM;
        for (i, v) in st.huff_val[0][index].iter_mut().take(12).enumerate() {
            *v = i as u8;
        }
        st.huff_len[1][index] = BITS_AC_LUM;
        st.huff_val[1][index][..162].copy_from_slice(&VAL_AC_LUM);
        st.huff_valid[0][index] = 1;
        st.huff_valid[1][index] = 1;
        st.huff_valid2[index] = 1;
    }
    st
}

const PAR: Params = Params { explode: 0, idct: 0, lowres: 0, skip_all: 0, special_tag: 0, has_tag: 0, hwaccel: 0 };

fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![0xff, marker];
    v.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    v.extend_from_slice(body);
    v
}

fn dqt_segment(index: u8, q: u8) -> Vec<u8> {
    let mut body = vec![index];
    body.extend_from_slice(&[q; 64]);
    segment(DQT, &body)
}

/// A grey picture whose blocks all hold only a DC coefficient: the default
/// DC table codes size 0 as "00", the AC table end-of-block as "1010".
fn grey_packet(marker: u8, w: u16, h: u16, tables: bool, scan_bytes: &[u8]) -> Vec<u8> {
    let mut v = vec![0xff, SOI];
    if tables {
        v.extend(dqt_segment(0, 16));
    }
    let mut sof = vec![8];
    sof.extend_from_slice(&h.to_be_bytes());
    sof.extend_from_slice(&w.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    v.extend(segment(marker, &sof));
    v.extend(segment(SOS, &[1, 1, 0x00, 0, 63, 0]));
    v.extend_from_slice(scan_bytes);
    v.extend_from_slice(&[0xff, EOI]);
    v
}

/// Run a packet through both calls, with a grey plane of `w` x `h`.
fn run(dec: &mut Decoder, st: &mut State, pkt: &[u8], w: usize, h: usize) -> (Begin, Option<(Finish, Vec<u8>)>) {
    let mut sof = Sof::default();
    let b = dec.begin(pkt, &PAR, st, &mut sof);
    if b != Begin::NeedFrame {
        return (b, None);
    }
    assert_eq!((sof.width as usize, sof.height as usize, sof.pix_fmt), (w, h, PIX_GRAY8));
    let stride = w + 5;
    let mut data = vec![0x55u8; stride * (h - 1) + w];
    let f = {
        let mut planes = [Plane { data: &mut data, stride, w, h }];
        dec.finish_portable(pkt, &PAR, st, &mut planes)
    };
    (b, Some((f, data)))
}

#[test]
fn grey_picture_and_state() {
    let mut dec = Decoder::new();
    let mut st = fresh_state();
    // 9x9: four blocks; each "00" + "1010" (DC difference 0, end of block):
    // 001010 001010 001010 001010 = 0x28 0xA2 0x8A.
    let pkt = grey_packet(SOF0, 9, 9, true, &[0x28, 0xa2, 0x8a]);
    let (b, out) = run(&mut dec, &mut st, &pkt, 9, 9);
    assert_eq!(b, Begin::NeedFrame);
    let (f, data) = out.unwrap();
    assert_eq!(f, Finish::Frame);
    // DC predictor 1024, so every sample is 128; the 5 bytes of each row
    // after the 9 visible ones are not touched.
    for (i, &v) in data.iter().enumerate() {
        assert_eq!(v, if i % 14 < 9 { 128 } else { 0x55 }, "at {i}");
    }
    assert_eq!((st.width, st.height, st.bits, st.nb_components), (9, 9, 8, 1));
    assert_eq!((st.got_picture, st.first_picture, st.cur_scan, st.profile), (0, 0, 0, 0xc0));
    assert_eq!((st.mb_width, st.mb_height, st.nb_seq_component_scans), (2, 2, 1));
    assert_eq!(st.quant[0], [16; 64]);
    assert_eq!(st.coefs_finished[0], 1);

    // The next packet has no tables: it uses the ones in the state.
    st.quant[0][0] = 8;
    // First block: DC size 2 ("011"), bits "11" = +3 -> 1024 + 3 * 8.
    // 011 11 1010, then three blocks of 001010: 0111 1101 0001 0100 0101 0001 010(1 1111)
    let pkt = grey_packet(SOF1, 9, 9, false, &[0x7d, 0x14, 0x51, 0x5f]);
    let (_, out) = run(&mut dec, &mut st, &pkt, 9, 9);
    let (f, data) = out.unwrap();
    assert_eq!(f, Finish::Frame);
    assert_eq!(data[0], 131);
    assert_eq!(st.profile, 0xc1);
}

#[test]
fn truncated_scan_still_gives_a_picture() {
    let mut dec = Decoder::new();
    let mut st = fresh_state();
    // One block of data for four: the second block reads zero bits past
    // the end (DC "00", then AC code "00" = run 0 size 1, ...), the third
    // is refused because the reader is past the end.
    let pkt = grey_packet(SOF0, 9, 9, true, &[0x28]);
    let (_, out) = run(&mut dec, &mut st, &pkt, 9, 9);
    let (f, data) = out.unwrap();
    assert_eq!(f, Finish::Frame);
    assert_eq!(data[0], 128);
    // The lower two blocks were never written.
    assert_eq!(data[14 * 8], 0x55);

    let mut par = PAR;
    par.explode = 1;
    let mut st = fresh_state();
    let mut sof = Sof::default();
    assert_eq!(dec.begin(&pkt, &par, &mut st, &mut sof), Begin::NeedFrame);
    let mut data = vec![0u8; 14 * 8 + 9];
    let mut planes = [Plane { data: &mut data, stride: 14, w: 9, h: 9 }];
    assert_eq!(dec.finish_portable(&pkt, &par, &mut st, &mut planes), Finish::Error(ERR_INVALIDDATA));
    assert_eq!(st.got_picture, 0);
}

#[test]
fn tables_only_packet_updates_the_state() {
    let mut dec = Decoder::new();
    let mut st = fresh_state();
    let mut pkt = vec![0xff, SOI];
    pkt.extend(dqt_segment(2, 7));
    // A DC table at index 3: one code of length 1 for size 0.
    let mut body = vec![0x03];
    body.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    pkt.extend(segment(DHT, &body));
    pkt.extend(segment(DRI, &[0, 5]));
    let mut sof = Sof::default();
    assert_eq!(dec.begin(&pkt, &PAR, &mut st, &mut sof), Begin::Done(ERR_INVALIDDATA));
    assert_eq!(st.quant[2], [7; 64]);
    assert_eq!(st.qscale[2], 3);
    assert_eq!((st.huff_valid[0][3], st.huff_dirty[0][3], st.huff_len[0][3][0]), (1, 1, 1));
    assert_eq!(st.restart_interval, 5);
}

#[test]
fn what_is_delegated() {
    let mut dec = Decoder::new();
    let mut sof = Sof::default();
    let check = |dec: &mut Decoder, pkt: &[u8], st: &mut State, par: &Params, sof: &mut Sof| {
        let before = (st.quant, st.restart_interval, st.huff_len, st.cs_itu601, st.sar_num);
        let r = dec.begin(pkt, par, st, sof);
        if r == Begin::Delegate {
            // Nothing may have changed.
            assert!(before == (st.quant, st.restart_interval, st.huff_len, st.cs_itu601, st.sar_num));
        }
        r
    };
    let good = grey_packet(SOF0, 9, 9, true, &[0x28, 0xa2, 0x8a]);
    assert_eq!(check(&mut dec, &good, &mut fresh_state(), &PAR, &mut sof), Begin::NeedFrame);

    // Lossless and JPEG-LS frame headers.
    for marker in [SOF3, SOF55] {
        let pkt = grey_packet(marker, 9, 9, true, &[0x28]);
        assert_eq!(check(&mut dec, &pkt, &mut fresh_state(), &PAR, &mut sof), Begin::Delegate);
    }
    // 12 bits.
    let mut pkt = good.clone();
    let at = pkt.windows(2).position(|w| w == [0xff, SOF0]).unwrap();
    pkt[at + 4] = 12;
    assert_eq!(check(&mut dec, &pkt, &mut fresh_state(), &PAR, &mut sof), Begin::Delegate);
    // An unsupported marker after the tables: the tables stay as they were.
    let mut pkt = vec![0xff, SOI];
    pkt.extend(dqt_segment(0, 9));
    pkt.extend(segment(DRI, &[0, 5]));
    pkt.extend(segment(COM, b"CS=ITU601"));
    pkt.extend(grey_packet(SOF3, 9, 9, false, &[0x28]));
    assert_eq!(check(&mut dec, &pkt, &mut fresh_state(), &PAR, &mut sof), Begin::Delegate);
    // Decoder options and states that belong to the C decoder.
    for k in 0..9 {
        let mut st = fresh_state();
        let mut par = PAR;
        match k {
            0 => par.idct = -1,
            1 => par.lowres = 1,
            2 => par.hwaccel = 1,
            3 => par.special_tag = 1,
            4 => st.interlaced = 1,
            5 => st.got_picture = 1,
            6 => st.flipped = 1,
            7 => st.pegasus_rct = 1,
            // A first picture much lower than the container says: a field.
            _ => st.orig_height = 100,
        }
        assert_eq!(check(&mut dec, &good, &mut st, &par, &mut sof), Begin::Delegate, "case {k}");
    }
    // Comments.
    for (text, delegate) in [
        (&b"AVID\x11"[..], true),
        (b"MULTISCOPE II", true),
        (b"Metasoft MJPEG Codec 1", true),
        (b"Intel(R) JPEG Library, version 1,5,4,36", false),
        (b"CS=ITU601", false),
        (b"Lavc", false),
    ] {
        let mut pkt = segment(COM, text);
        pkt.extend_from_slice(&good);
        let mut st = fresh_state();
        let r = check(&mut dec, &pkt, &mut st, &PAR, &mut sof);
        assert_eq!(r == Begin::Delegate, delegate, "{:?}", core::str::from_utf8(text));
        if text == b"CS=ITU601" {
            assert_eq!(st.cs_itu601, 1);
        }
    }
}

/// An 8x8 grey progressive picture: one block, the given scans
/// (first coefficient, last coefficient, Ah/Al, data).
fn prog_packet(scans: &[(u8, u8, u8, &[u8])], eoi: bool) -> Vec<u8> {
    let mut v = vec![0xff, SOI];
    v.extend(dqt_segment(0, 16));
    v.extend(segment(SOF2, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0]));
    for &(ss, se, ahal, data) in scans {
        v.extend(segment(SOS, &[1, 1, 0x00, ss, se, ahal]));
        v.extend_from_slice(data);
    }
    if eoi {
        v.extend_from_slice(&[0xff, EOI]);
    }
    v
}

/// The same coefficients coded progressively (spectral selection, and
/// successive approximation of both kinds) and sequentially give the same
/// picture.
#[test]
fn progressive_matches_sequential() {
    let mut dec = Decoder::new();
    let grey = |dec: &mut Decoder, pkt: &[u8]| {
        let mut st = fresh_state();
        let (b, out) = run(dec, &mut st, pkt, 8, 8);
        assert_eq!(b, Begin::NeedFrame);
        let (f, data) = out.unwrap();
        assert_eq!(f, Finish::Frame);
        assert_eq!((st.got_picture, st.cur_scan), (0, 0));
        (data, st)
    };
    // DC difference 0, coefficient 1 = +1.
    let (seq, _) = grey(&mut dec, &grey_packet(SOF0, 8, 8, true, &[0x0d, 0x7f]));
    let (pro, st) = grey(&mut dec, &prog_packet(&[(0, 0, 0x00, &[0x3f]), (1, 63, 0x00, &[0x35])], true));
    assert_eq!(seq, pro);
    assert_ne!(seq[0], seq[7]);
    assert_eq!((st.progressive, st.profile), (1, 0xc2));
    // Every coefficient of the component has been coded.
    assert_eq!(st.coefs_finished[0], u64::MAX);
    // Without EOI the picture is still finished.
    let (pro, _) = grey(&mut dec, &prog_packet(&[(0, 0, 0x00, &[0x3f]), (1, 63, 0x00, &[0x35])], false));
    assert_eq!(seq, pro);

    // DC difference +1, sent as 0 at half precision and one more bit.
    let (seq, _) = grey(&mut dec, &grey_packet(SOF0, 8, 8, true, &[0x5a]));
    let (pro, _) = grey(&mut dec, &prog_packet(&[(0, 0, 0x01, &[0x3f]), (0, 0, 0x10, &[0x80])], true));
    assert_eq!(seq, pro);
    assert_eq!(seq[0], 130);

    // Coefficient 1 = +3: sent as +1 at half precision, then a correction
    // bit in a scan that codes nothing new (end of band).
    let (seq, _) = grey(&mut dec, &grey_packet(SOF0, 8, 8, true, &[0x1e, 0xbf]));
    let scans: [(u8, u8, u8, &[u8]); 3] = [(0, 0, 0x00, &[0x3f]), (1, 63, 0x01, &[0x35]), (1, 63, 0x10, &[0xaf])];
    let (pro, _) = grey(&mut dec, &prog_packet(&scans, true));
    assert_eq!(seq, pro);
}

#[test]
fn progressive_left_open_and_skip() {
    let mut dec = Decoder::new();
    let mut sof = Sof::default();
    // A frame header and nothing else: the picture would stay open for
    // the next packet, so the C decoder gets it.
    let mut st = fresh_state();
    assert_eq!(dec.begin(&prog_packet(&[], false), &PAR, &mut st, &mut sof), Begin::Delegate);
    // The sequential equivalent is taken: its picture is in the frame.
    let mut pkt = vec![0xff, SOI];
    pkt.extend(segment(SOF0, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0]));
    assert_eq!(dec.begin(&pkt, &PAR, &mut st, &mut sof), Begin::NeedFrame);

    // skip_frame = all: the packet ends at the frame header; tables after
    // it are not read, a restart interval before it neither.
    let mut par = PAR;
    par.skip_all = 1;
    let mut st = fresh_state();
    let mut pkt = vec![0xff, SOI];
    pkt.extend(segment(DRI, &[0, 5]));
    pkt.extend(dqt_segment(1, 9));
    pkt.extend(prog_packet(&[(0, 0, 0x00, &[0x3f])], true));
    assert_eq!(dec.begin(&pkt, &par, &mut st, &mut sof), Begin::NeedFrame);
    assert_eq!((sof.progressive, sof.width, sof.height), (1, 8, 8));
    assert_eq!((st.restart_interval, st.quant[1][0], st.quant[0][0], st.got_picture), (0, 9, 16, 0));
}

#[test]
fn pixel_formats() {
    const Z: [u8; 4] = [0; 4];
    const ONE: [i32; 4] = [1, 1, 1, 0];
    let ids = [1, 2, 3, 0];
    let f = |h: [i32; 4], v: [i32; 4]| super::pix_fmt(&h, &v, &ids, -1);
    assert_eq!(f([1, 0, 0, 0], [1, 0, 0, 0]), Some((PIX_GRAY8, false, Z, Z)));
    assert_eq!(f([2, 0, 0, 0], [2, 0, 0, 0]), Some((PIX_GRAY8, false, Z, Z)));
    assert_eq!(f(ONE, ONE), Some((PIX_YUV444, true, Z, Z)));
    assert_eq!(f([2, 2, 2, 0], [2, 2, 2, 0]), Some((PIX_YUV444, true, Z, Z)));
    assert_eq!(f([2, 1, 1, 0], ONE), Some((PIX_YUV422, true, Z, Z)));
    assert_eq!(f([2, 1, 1, 0], [2, 1, 1, 0]), Some((PIX_YUV420, true, Z, Z)));
    assert_eq!(f([4, 1, 1, 0], ONE), Some((PIX_YUV411, true, Z, Z)));
    assert_eq!(f(ONE, [2, 1, 1, 0]), Some((PIX_YUV440, true, Z, Z)));
    assert_eq!(f([1, 1, 0, 0], [1, 1, 0, 0]), None);

    // Four components: the Adobe transform decides (-1: no Adobe segment).
    const ALL: [i32; 4] = [1; 4];
    let four = |h: [i32; 4], v: [i32; 4], adobe: i32| super::pix_fmt(&h, &v, &[1, 2, 3, 4], adobe);
    assert_eq!(four(ALL, ALL, -1), Some((PIX_YUVA444, true, Z, Z)));
    assert_eq!(four(ALL, ALL, 1), Some((PIX_YUVA444, true, Z, Z)));
    assert_eq!(four(ALL, ALL, 2), Some((PIX_YUVA444, true, Z, Z)));
    assert_eq!(four(ALL, ALL, 0), Some((PIX_GBRAP, false, Z, Z)));
    assert_eq!(four([2; 4], [2; 4], 0), Some((PIX_GBRAP, false, Z, Z)));
    // The second and third at half size: 4:2:0 chroma, or stretched.
    let half = [2, 1, 1, 2];
    assert_eq!(four(half, half, -1), Some((PIX_YUVA420, true, Z, Z)));
    assert_eq!(four(half, half, 1), Some((PIX_YUVA420, true, Z, Z)));
    assert_eq!(four(half, half, 0), Some((PIX_GBRAP, false, [0, 1, 1, 0], [0, 1, 1, 0])));
    assert_eq!(four(half, half, 2), Some((PIX_YUVA444, true, [0, 1, 1, 0], [0, 1, 1, 0])));
    // The fourth at half size as well: that one is always stretched.
    let half = [2, 1, 1, 1];
    assert_eq!(four(half, half, -1), Some((PIX_YUVA420, true, [0, 0, 0, 1], [0, 0, 0, 1])));
    assert_eq!(four(half, half, 0), Some((PIX_GBRAP, false, [0, 1, 1, 1], [0, 1, 1, 1])));
    assert_eq!(four(half, half, 2), Some((PIX_YUVA444, true, [0, 1, 1, 1], [0, 1, 1, 1])));
    // Layouts the C decoder does not know.
    assert_eq!(four([2, 1, 1, 1], ALL, 0), None);
    assert_eq!(four([1, 1, 1, 2], [1, 1, 1, 2], 0), None);

    assert_eq!(super::pix_fmt(&ONE, &ONE, &ids, 0), Some((PIX_GBRP, false, Z, Z)));
    let rgb = [i32::from(b'R'), i32::from(b'G'), i32::from(b'B'), 0];
    let g = |h: [i32; 4], v: [i32; 4]| super::pix_fmt(&h, &v, &rgb, -1);
    assert_eq!(g(ONE, ONE), Some((PIX_GBRP, false, Z, Z)));

    // Stretched after decoding. Chroma coded narrower or lower than the
    // planes of the format:
    assert_eq!(f([4, 1, 1, 0], [2, 1, 1, 0]), Some((PIX_YUV420, true, [0, 1, 1, 0], Z)));
    assert_eq!(f([2, 1, 1, 0], [4, 1, 1, 0]), Some((PIX_YUV420, true, Z, [0, 1, 1, 0])));
    assert_eq!(f([2, 1, 1, 0], [3, 1, 1, 0]), Some((PIX_YUV420, true, Z, [0, 2, 2, 0])));
    assert_eq!(f(ONE, [4, 1, 1, 0]), Some((PIX_YUV440, true, Z, [0, 1, 1, 0])));
    assert_eq!(f([2, 2, 1, 0], [2, 1, 1, 0]), Some((PIX_YUV440, true, [0, 0, 1, 0], Z)));
    assert_eq!(f([2, 1, 1, 0], [2, 2, 1, 0]), Some((PIX_YUV422, true, Z, [0, 0, 1, 0])));
    assert_eq!(f(ONE, [2, 2, 1, 0]), Some((PIX_YUV444, true, Z, [0, 0, 1, 0])));
    // The first component coded smaller than the others.
    assert_eq!(f([1, 2, 2, 0], [1, 2, 2, 0]), Some((PIX_YUV444, true, [1, 0, 0, 0], [1, 0, 0, 0])));
    // Component ids R, G, B: planes of full size whatever the factors.
    assert_eq!(g([2, 1, 1, 0], ONE), Some((PIX_GBRP, false, [0, 1, 1, 0], Z)));
    assert_eq!(g(ONE, [2, 1, 1, 0]), Some((PIX_GBRP, false, Z, [0, 1, 1, 0])));
    assert_eq!(g([2, 2, 1, 0], [2, 1, 1, 0]), Some((PIX_GBRP, false, [0, 0, 1, 0], [0, 1, 1, 0])));
    // The layouts of FFmpeg's samples jpg-8930-1 to -5 and of the XYB
    // picture, in that order.
    assert_eq!(f([2, 1, 2, 0], ONE), Some((PIX_YUV444, true, [0, 1, 0, 0], Z)));
    assert_eq!(g([1, 3, 1, 0], ONE), Some((PIX_GBRP, false, [2, 0, 2, 0], Z)));
    assert_eq!(f([3, 1, 1, 0], ONE), Some((PIX_YUV444, true, [0, 2, 2, 0], Z)));
    assert_eq!(g([1, 4, 2, 0], ONE), Some((PIX_GBRP, false, [4, 0, 1, 0], Z)));
    assert_eq!(f([4, 2, 1, 0], ONE), Some((PIX_YUV422, true, [0, 0, 1, 0], Z)));
    assert_eq!(g([2, 2, 1, 0], [2, 2, 1, 0]), Some((PIX_GBRP, false, [0, 0, 1, 0], [0, 0, 1, 0])));
    // Two of those exist only with the ids R, G, B.
    assert_eq!(f([1, 3, 1, 0], ONE), None);
    assert_eq!(f([1, 4, 2, 0], ONE), None);
}

/// The stretch loops on rows and columns small enough to work out by
/// hand from the C code.
#[test]
fn stretch_by_hand() {
    use crate::stretch::stretch;
    // One plane of `w` x `h` with rows `stride` apart; bytes between the
    // rows are 0x55 and must stay.
    fn run(rows: &[&[u8]], stride: usize, up_h: u8, up_v: u8) -> Vec<Vec<u8>> {
        let (w, h) = (rows[0].len(), rows.len());
        let mut data = vec![0x55u8; stride * (h - 1) + w];
        for (y, r) in rows.iter().enumerate() {
            data[y * stride..y * stride + w].copy_from_slice(r);
        }
        {
            let mut planes = [Plane { data: &mut data, stride, w, h }];
            stretch(&mut planes, &[up_h, 0, 0, 0], &[up_v, 0, 0, 0]);
        }
        for y in 0..h - 1 {
            assert!(data[y * stride + w..(y + 1) * stride].iter().all(|&b| b == 0x55));
        }
        (0..h).map(|y| data[y * stride..y * stride + w].to_vec()).collect()
    }
    let h1 = |row: &[u8], kind: u8| run(&[row], row.len() + 3, kind, 0).remove(0);
    // Half width: 0 marks samples that were not decoded.
    assert_eq!(h1(&[7], 1), [7]);
    assert_eq!(h1(&[7, 9], 1), [7, 7]);
    assert_eq!(h1(&[10, 20, 0, 0], 1), [10, 15, 20, 20]);
    assert_eq!(h1(&[10, 20, 30, 0, 0], 1), [10, 15, 20, 25, 30]);
    // A third.
    assert_eq!(h1(&[5], 2), [5]);
    assert_eq!(h1(&[5, 8], 2), [5, 5]);
    assert_eq!(h1(&[9, 30, 0, 0, 0, 0], 2), [9, 16, 23, 30, 30, 30]);
    // A quarter.
    assert_eq!(h1(&[8, 40], 4), [8, 8]);
    assert_eq!(h1(&[8, 40, 99], 4), [8, 8, 8]);
    assert_eq!(h1(&[8, 40, 0, 0, 0, 0, 0, 0], 4), [8, 16, 24, 32, 40, 40, 40, 40]);
    // Any other value does nothing.
    assert_eq!(h1(&[1, 2, 3], 3), [1, 2, 3]);

    let col = |v: &[u8], factor: u8| -> Vec<u8> {
        let rows: Vec<&[u8]> = v.chunks(1).collect();
        run(&rows, 4, 0, factor).into_iter().map(|r| r[0]).collect()
    };
    // Half height.
    assert_eq!(col(&[3], 1), [3]);
    assert_eq!(col(&[10, 20, 0, 0], 1), [10, 15, 20, 20]);
    assert_eq!(col(&[10, 20, 30, 0, 0], 1), [10, 15, 20, 25, 30]);
    // Two thirds: the last row is made from a row beyond the coded ones.
    assert_eq!(col(&[10, 20, 30, 40, 50, 60], 2), [10, 15, 25, 30, 35, 45]);
    assert_eq!(col(&[10, 20], 2), [10, 15]);

    // Both: only the upper half of the rows is widened first.
    let out = run(&[&[10, 20, 91, 92], &[30, 40, 93, 94], &[95, 96, 97, 98], &[99, 90, 89, 88]], 6, 1, 1);
    assert_eq!(out, [[10, 15, 20, 20], [20, 25, 30, 30], [30, 35, 40, 40], [30, 35, 40, 40]]);
    // Five rows: three are widened.
    let out = run(&[&[10, 20], &[30, 40], &[50, 60], &[1, 2], &[3, 4]], 2, 1, 1);
    assert_eq!(out, [[10, 10], [20, 20], [30, 30], [40, 40], [50, 50]]);
}

/// The fast forms of two of the widening loops against the loops as the C
/// code writes them: every width up to 70, random samples.
#[test]
fn widen_fast_matches_plain() {
    use crate::stretch::{widen2, widen2_plain, widen4, widen4_plain};
    let mut rng = Rng(7);
    let mut src = Vec::new();
    for w in 1..=70usize {
        for _ in 0..50 {
            let row: Vec<u8> = (0..w).map(|_| rng.below(256) as u8).collect();
            let (mut a, mut b) = (row.clone(), row.clone());
            widen2_plain(&mut a);
            widen2(&mut b, &mut src);
            assert_eq!(a, b, "half width, w={w}");
            let (mut a, mut b) = (row.clone(), row.clone());
            widen4_plain(&mut a);
            widen4(&mut b, &mut src);
            assert_eq!(a, b, "quarter width, w={w}");
        }
    }
}

/// A three-component picture whose second component is coded at half the
/// width of its plane (the layout of FFmpeg's sample jpg-8930-1): decoded
/// and stretched here, with the frame header saying so.
#[test]
fn stretched_layout_is_decoded() {
    let mut pkt = vec![0xff, SOI];
    pkt.extend(dqt_segment(0, 16));
    pkt.extend(segment(SOF0, &[8, 0, 8, 0, 16, 3, 1, 0x21, 0, 2, 0x11, 0, 3, 0x21, 0]));
    pkt.extend(segment(SOS, &[3, 1, 0x00, 2, 0x00, 3, 0x00, 0, 63, 0]));
    // Five blocks, each "no DC difference" and "end of block".
    pkt.extend_from_slice(&[0x28, 0xa2, 0x8a, 0x2b]);
    pkt.extend_from_slice(&[0xff, EOI]);

    let mut dec = Decoder::new();
    let mut st = fresh_state();
    let mut sof = Sof::default();
    assert_eq!(dec.begin(&pkt, &PAR, &mut st, &mut sof), Begin::NeedFrame);
    assert_eq!((sof.width, sof.height, sof.pix_fmt), (16, 8, PIX_YUV444));
    assert_eq!((sof.upscale_h, sof.upscale_v), ([0, 1, 0, 0], [0; 4]));
    let stride = 19;
    let mut data = [vec![0x55u8; stride * 7 + 16], vec![0x55u8; stride * 7 + 16], vec![0x55u8; stride * 7 + 16]];
    let f = {
        let [a, b, c] = &mut data;
        let mut planes = [
            Plane { data: a, stride, w: 16, h: 8 },
            Plane { data: b, stride, w: 16, h: 8 },
            Plane { data: c, stride, w: 16, h: 8 },
        ];
        dec.finish_portable(&pkt, &PAR, &mut st, &mut planes)
    };
    assert_eq!(f, Finish::Frame);
    for (i, d) in data.iter().enumerate() {
        for y in 0..8 {
            // Every sample is 128: the second plane's right half was never
            // decoded, it is the stretched left half.
            assert!(d[y * stride..y * stride + 16].iter().all(|&b| b == 128), "plane {i} row {y}");
            if y < 7 {
                assert!(d[y * stride + 16..(y + 1) * stride].iter().all(|&b| b == 0x55));
            }
        }
    }
}

/// The two colour loops on values small enough to work out by hand from
/// the C code, and at the ends of the range.
#[test]
fn cmyk_by_hand() {
    use crate::cmyk::{cmyk, ycck};
    // One row of each plane, `stride` 6 for a width of 4; a second row so
    // that the bytes between the rows (0x55) are seen to stay.
    fn run(f: fn(&mut [Plane<'_>]), rows: [[u8; 4]; 4]) -> [[u8; 4]; 4] {
        let mut data = [[0x55u8; 10]; 4];
        for (d, r) in data.iter_mut().zip(&rows) {
            d[..4].copy_from_slice(r);
            d[6..].copy_from_slice(r);
        }
        {
            let [a, b, c, d] = &mut data;
            let mut planes = [
                Plane { data: a, stride: 6, w: 4, h: 2 },
                Plane { data: b, stride: 6, w: 4, h: 2 },
                Plane { data: c, stride: 6, w: 4, h: 2 },
                Plane { data: d, stride: 6, w: 4, h: 2 },
            ];
            f(&mut planes);
        }
        let mut out = [[0u8; 4]; 4];
        for (o, d) in out.iter_mut().zip(&data) {
            assert_eq!(d[..4], d[6..], "both rows");
            assert_eq!(d[4..6], [0x55; 2]);
            o.copy_from_slice(&d[..4]);
        }
        out
    }
    // x * k * 257 >> 16: 255 * 255 gives 254, not 255.
    // C, M, Y land in planes 2, 0, 1.
    let out = run(cmyk, [[255, 100, 128, 9], [255, 200, 130, 9], [255, 50, 132, 9], [255, 128, 124, 0]]);
    assert_eq!(out, [[254, 100, 63, 0], [254, 25, 64, 0], [254, 50, 62, 0], [255; 4]]);
    // Luma inverted and scaled; chroma mirrored around 128 and scaled,
    // negative products rounded down.
    let out = run(ycck, [[0, 128, 255, 9], [255, 130, 0, 9], [0, 132, 128, 9], [255, 124, 255, 0]]);
    assert_eq!(out, [[254, 61, 0, 0], [1, 127, 255, 128], [255, 126, 128, 128], [255; 4]]);

    // Planes that are not four of one size are left alone.
    let mut a = [7u8; 4];
    let mut b = [7u8; 3];
    let mut planes = [Plane { data: &mut a, stride: 4, w: 4, h: 1 }, Plane { data: &mut b, stride: 3, w: 3, h: 1 }];
    cmyk(&mut planes);
    ycck(&mut planes);
    assert_eq!((a, b), ([7; 4], [7; 3]));
}

/// Pictures of four components, 8x8, one block each with only a first
/// coefficient: samples 128, 130, 132 and 124. What comes out depends on
/// the component ids and on Adobe segments before and after the frame
/// header.
#[test]
fn four_components() {
    // Differences 0, +1, +2, -2 from the predictor 1024, times 16:
    // "00" "1010", "010" "1" "1010", "011" "10" "1010", "011" "01" "1010".
    let scan = [0x29, 0x69, 0xd4, 0xda];
    let adobe = |transform: u8| segment(0xee, &[b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, transform]);
    let decode_with = |ids: [u8; 4], before: Option<u8>, after: Option<u8>, eoi: bool| {
        let mut pkt = vec![0xff, SOI];
        pkt.extend(dqt_segment(0, 16));
        if let Some(t) = before {
            pkt.extend(adobe(t));
        }
        let mut sof = vec![8, 0, 8, 0, 8, 4];
        let mut sos = vec![4];
        for id in ids {
            sof.extend_from_slice(&[id, 0x11, 0]);
            sos.extend_from_slice(&[id, 0x00]);
        }
        sos.extend_from_slice(&[0, 63, 0]);
        pkt.extend(segment(SOF0, &sof));
        if let Some(t) = after {
            pkt.extend(adobe(t));
        }
        pkt.extend(segment(SOS, &sos));
        pkt.extend_from_slice(&scan);
        if eoi {
            pkt.extend_from_slice(&[0xff, EOI]);
        }

        let mut dec = Decoder::new();
        let mut st = fresh_state();
        let mut sof = Sof::default();
        assert_eq!(dec.begin(&pkt, &PAR, &mut st, &mut sof), Begin::NeedFrame);
        assert_eq!((sof.width, sof.height, sof.nb_components), (8, 8, 4));
        assert_eq!((sof.upscale_h, sof.upscale_v), ([0; 4], [0; 4]));
        let stride = 11;
        let mut data = [0; 4].map(|_: i32| vec![0x55u8; stride * 7 + 8]);
        let f = {
            let [a, b, c, d] = &mut data;
            let mut planes = [
                Plane { data: a, stride, w: 8, h: 8 },
                Plane { data: b, stride, w: 8, h: 8 },
                Plane { data: c, stride, w: 8, h: 8 },
                Plane { data: d, stride, w: 8, h: 8 },
            ];
            dec.finish_portable(&pkt, &PAR, &mut st, &mut planes)
        };
        assert_eq!(f, Finish::Frame);
        // Every plane is one value; the bytes between the rows are not
        // touched.
        let mut values = [0u8; 4];
        for (v, d) in values.iter_mut().zip(&data) {
            *v = d[0];
            for y in 0..8 {
                assert!(d[y * stride..y * stride + 8].iter().all(|&b| b == *v));
                if y < 7 {
                    assert!(d[y * stride + 8..(y + 1) * stride].iter().all(|&b| b == 0x55));
                }
            }
        }
        (sof.pix_fmt, sof.set_range, values, st.adobe_transform)
    };
    let decode = |ids: [u8; 4], before: Option<u8>, after: Option<u8>| decode_with(ids, before, after, true);
    let plain = [128, 130, 132, 124];
    // No Adobe segment: three planes and a fourth, as decoded.
    assert_eq!(decode([1, 2, 3, 4], None, None), (PIX_YUVA444, 1, plain, -1));
    // Adobe transform 0: CMYK, multiplied out, the colours in other planes.
    assert_eq!(decode([1, 2, 3, 4], Some(0), None), (PIX_GBRAP, 0, [63, 64, 62, 255], 0));
    // The ids C, M, Y, K mean the same, also against an Adobe segment.
    assert_eq!(decode(*b"CMYK", None, None), (PIX_GBRAP, 0, [63, 64, 62, 255], 0));
    assert_eq!(decode(*b"CMYK", Some(2), None), (PIX_GBRAP, 0, [63, 64, 62, 255], 0));
    // Adobe transform 2: YCCK.
    assert_eq!(decode([1, 2, 3, 4], Some(2), None), (PIX_YUVA444, 1, [61, 127, 126, 255], 2));
    // Any other transform: as without.
    assert_eq!(decode([1, 2, 3, 4], Some(1), None), (PIX_YUVA444, 1, plain, 1));
    // The format is chosen at the frame header, the colour step by the
    // transform in force at the end of the picture.
    assert_eq!(decode([1, 2, 3, 4], None, Some(2)), (PIX_YUVA444, 1, [61, 127, 126, 255], 2));
    assert_eq!(decode([1, 2, 3, 4], None, Some(0)), (PIX_YUVA444, 1, plain, 0));
    assert_eq!(decode([1, 2, 3, 4], Some(0), Some(2)), (PIX_GBRAP, 0, plain, 2));
    assert_eq!(decode(*b"CMYK", None, Some(1)), (PIX_GBRAP, 0, plain, 1));
    // A picture without its end marker is output all the same, and gets
    // the same colour step.
    assert_eq!(decode_with(*b"CMYK", None, None, false), (PIX_GBRAP, 0, [63, 64, 62, 255], 0));
    assert_eq!(decode_with([1, 2, 3, 4], Some(2), None, false), (PIX_YUVA444, 1, [61, 127, 126, 255], 2));
}

/// Four components with the second and third at half size and no Adobe
/// segment: 4:2:0 planes and a fourth plane of the picture's size.
#[test]
fn four_components_420() {
    let mut pkt = vec![0xff, SOI];
    pkt.extend(dqt_segment(0, 16));
    pkt.extend(segment(SOF0, &[8, 0, 16, 0, 16, 4, 1, 0x22, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x22, 0]));
    pkt.extend(segment(SOS, &[4, 1, 0x00, 2, 0x00, 3, 0x00, 4, 0x00, 0, 63, 0]));
    // One unit of ten blocks (4, 1, 1, 4), each "no DC difference" and
    // "end of block"; the last byte filled with ones.
    pkt.extend_from_slice(&[0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xaf]);
    pkt.extend_from_slice(&[0xff, EOI]);

    let mut dec = Decoder::new();
    let mut st = fresh_state();
    let mut sof = Sof::default();
    assert_eq!(dec.begin(&pkt, &PAR, &mut st, &mut sof), Begin::NeedFrame);
    assert_eq!((sof.width, sof.height, sof.pix_fmt, sof.set_range), (16, 16, PIX_YUVA420, 1));
    assert_eq!((sof.upscale_h, sof.upscale_v), ([0; 4], [0; 4]));
    let sizes = [16usize, 8, 8, 16];
    let mut data = sizes.map(|n| vec![0x55u8; (n + 3) * (n - 1) + n]);
    let f = {
        let [a, b, c, d] = &mut data;
        let mut planes = [
            Plane { data: a, stride: 19, w: 16, h: 16 },
            Plane { data: b, stride: 11, w: 8, h: 8 },
            Plane { data: c, stride: 11, w: 8, h: 8 },
            Plane { data: d, stride: 19, w: 16, h: 16 },
        ];
        dec.finish_portable(&pkt, &PAR, &mut st, &mut planes)
    };
    assert_eq!(f, Finish::Frame);
    for (d, n) in data.iter().zip(sizes) {
        for y in 0..n {
            assert!(d[y * (n + 3)..y * (n + 3) + n].iter().all(|&b| b == 128));
            if y < n - 1 {
                assert!(d[y * (n + 3) + n..(y + 1) * (n + 3)].iter().all(|&b| b == 0x55));
            }
        }
    }
    // The planes of another format are refused.
    let mut st = fresh_state();
    assert_eq!(dec.begin(&pkt, &PAR, &mut st, &mut sof), Begin::NeedFrame);
    let mut data = [0; 4].map(|_: i32| vec![0u8; 19 * 15 + 16]);
    let [a, b, c, d] = &mut data;
    let mut planes = [
        Plane { data: a, stride: 19, w: 16, h: 16 },
        Plane { data: b, stride: 19, w: 16, h: 16 },
        Plane { data: c, stride: 19, w: 16, h: 16 },
        Plane { data: d, stride: 19, w: 16, h: 16 },
    ];
    assert_eq!(dec.finish_portable(&pkt, &PAR, &mut st, &mut planes), Finish::Bug);
}

/// A block whose last coefficient is coded with the longest code of the
/// table, at the very end of the data.
#[test]
fn long_code_at_the_end() {
    let mut dc = Table::default();
    let mut vals = [0u8; 256];
    for (i, v) in vals.iter_mut().take(12).enumerate() {
        *v = i as u8;
    }
    dc.set(&BITS_DC_LUM, &vals, false);
    let mut ac = Table::default();
    let mut vals = [0u8; 256];
    vals[..162].copy_from_slice(&VAL_AC_LUM);
    ac.set(&BITS_AC_LUM, &vals, true);
    let quant = [1u16; 64];

    // DC "00"; then the last AC code of the table (16 ones but for the
    // last bit: 0xFFFE is symbol 0xFA, run 15, size 10) four times, which
    // puts coefficients at 16, 32, 48 and 64: the fourth is out of range.
    let mut bits: Vec<u8> = vec![0, 0];
    for _ in 0..4 {
        bits.extend_from_slice(&[1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0]);
        bits.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    }
    let pack = |bits: &[u8]| {
        let mut v = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            v[i / 8] |= b << (7 - i % 8);
        }
        v
    };
    let data = pack(&bits);
    let buf = padded(&data);
    let mut rd = Reader::new(data.len());
    let mut block = [0i16; 64];
    let mut last_dc = 1024;
    assert!(decode_block(&mut rd, &buf, &mut block, &dc, &ac, &quant, &mut last_dc).is_err());
    assert_eq!(block[0], 1024);
    assert_eq!(block[usize::from(ZIGZAG_T[16])], 513);
    assert_eq!(block[usize::from(ZIGZAG_T[48])], 513);

    // Three of them and an end-of-block ("1010") that is cut off after two
    // bits: the missing bits read as zero, "1000" is the code of symbol 3
    // (run 0, size 3), whose bits are zero too: -7 at position 49.
    let mut bits: Vec<u8> = vec![0, 0];
    for _ in 0..3 {
        bits.extend_from_slice(&[1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0]);
        bits.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    }
    bits.extend_from_slice(&[1, 0]);
    let data = pack(&bits);
    let buf = padded(&data);
    let mut rd = Reader::new(data.len());
    let mut block = [0i16; 64];
    let mut last_dc = 1024;
    // The block goes on reading zero bits: "00" is symbol 1 (run 0, size
    // 1) with a zero bit, -1, until position 63.
    assert_eq!(decode_block(&mut rd, &buf, &mut block, &dc, &ac, &quant, &mut last_dc), Ok(true));
    assert_eq!(block[usize::from(ZIGZAG_T[49])], -7);
    assert_eq!(block[usize::from(ZIGZAG_T[63])], -1);
    assert!(rd.bits_left() < 0);
}
