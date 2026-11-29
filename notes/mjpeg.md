# mjpeg (Motion JPEG / JPEG), milestones 1 to 4

A partial port of `libavcodec/mjpegdec.c` (3105 lines) and `mjpegdec_common.c`: `mjpeg_rs` decodes Huffman-coded sequential and progressive 8-bit pictures in Rust and hands every other packet to FFmpeg's own C decoder, which runs on the same state. This is the first port in the project that replaces part of a decoder. Milestone 1 was sequential pictures (SOF0, SOF1); milestone 2 added progressive pictures (SOF2) and the `skip_frame` path that libavformat uses to probe streams; milestone 3 added the layouts whose planes FFmpeg stretches after decoding; milestone 4 added pictures of four components (CMYK, YCCK, and three components with a fourth plane).

## Summary

- **The line.** Rust decodes a packet only if every marker in it, in the decoder state it arrives in, is something the port reproduces exactly; otherwise the whole packet goes to the C decoder untouched. Rust takes: SOF0, SOF1 and SOF2 at 8 bits, one frame header per packet, 1 or 3 components in the layouts that FFmpeg maps to GRAY8, YUV(J)444P, 422P, 420P, 411P, 440P (JPEG or MPEG range as the C decoder decides) or GBRP (ids "RGB" or Adobe transform 0), including the layouts in which a component is coded smaller than its plane and the plane is stretched afterwards (milestone 3); 4 components in the three layouts FFmpeg knows, output as GBRAP, YUVA444P or YUVA420P, with the colour step FFmpeg applies to CMYK and YCCK when the picture is finished (milestone 4); every kind of scan those pictures can have (interleaved, per component, spectral selection, successive approximation), restart markers, all table segments, damaged data, packets without a picture; JFIF, Adobe, AVI1, ICC and EXIF segments; and `skip_frame` = all. Delegated: lossless, JPEG-LS, other bit depths, 2 components, layouts FFmpeg does not know, interlaced fields, AVID and other vendor comments and tags, `lowres`, other IDCTs, and a progressive picture that a packet would leave unfinished. Exact list under "The line".
- **Shares.** Real samples of FFmpeg's suite that reach this codec id: 24 files; 21 are decoded entirely in Rust, probe included (20242.jpg, Landscape_5.jpg, the baseline and the progressive george-insect pictures, the two EXIF samples, all 8 cover-art files, the SMJPEG clip, and since milestone 3 the XYB picture and the five odd-subsampling pictures), 3 in C (12bpp, the two-field AVI, the Avid Meridian clip). FATE: of 85 tests, 41 have their frames decoded in Rust (1314 frames, no packet of those tests goes to C), 8 decode in C, 10 only copy packets (the decoder is opened by libavformat's probe, which Rust now handles), and 26 never reach `mjpeg_rs` (decoders that call mjpegdec.c themselves). After milestone 1 it was 14 samples and 34 tests, with every file's first packet also going through C once for the probe; after milestone 2, 15 samples and 35 tests (`results/mjpeg-fate-shares.txt`, `results/mjpeg-sample-shares.txt`). Milestone 4 moves none of them: FFmpeg's suite has no JPEG of four components. Its real material is ten pictures written by ImageMagick (libjpeg-turbo) from a photograph, five large ones for the benchmark and five small ones among the fuzz seeds; all ten are decoded in Rust, with the output of the C decoder (`results/mjpeg-four-real.txt`).
- **Delegation design.** No nested decoder. The private context of `mjpeg_rs` begins with a real `MJpegDecodeContext` set up by `ff_mjpeg_decode_init`; a delegated packet is `ff_mjpeg_decode_frame` on that context. Rust keeps no stream state: the shim copies the fields Rust needs out of the C context before a packet and writes back what Rust returns. It is exact because the C decoder, when it runs, runs on its own context with its own picture and frame pool, and because the fields Rust returns are checked against the C decoder by fuzzing sequences in which the two alternate. Milestone 2 changed the shared state in one field (below) and added one rule: a progressive picture never stays open across packets on the Rust side.
- **FFmpeg tests:** 85 of 85 with `mjpeg_rs` as the default decoder, after each milestone (`results/mjpeg-fate.txt` is the run on the final code). With every port in one build, all 244 tests of the fifteen decoders and the demuxer pass (`results/fate-all.txt`). They passed on the first build of each milestone: sequential, progressive, the stretched layouts, four components.
- **Differential fuzz, packets and mismatches** (`results/mjpeg-fuzz*.txt` hold the milestone 4 runs. The rows of milestones 1 and 2 are the worker's runs as this file recorded them; both were repeated independently by the coordinator, milestone 2 with 62.7 million packets, 3.4 million under sanitizers and 10.1 million with overflow checks, all clean):

  | run | code | packets | result |
  |---|---|---|---|
  | milestone 1: `fuzz.sh mjpeg 900 6` | sequential final | 85,026,777 | 0 mismatches |
  | milestone 1: `overflow.sh mjpeg 120 6` | sequential final | 11,049,053 | 0 mismatches, 0 panics |
  | milestone 1: `asan.sh mjpeg 120 4` | sequential final | 2,848,686 | 0 mismatches, no sanitizer report |
  | milestone 2: `overflow.sh mjpeg 120 6` (overflow checks, debug assertions) | final | 9,803,095 | 0 mismatches, 0 panics |
  | milestone 2: `fuzz.sh mjpeg 900 6` | final | 74,823,190 | 0 mismatches, 0 panics |
  | milestone 2: `asan.sh mjpeg 120 4` (ASan + UBSan on all C) | final | 2,671,387 | 0 mismatches, no sanitizer report |
  | milestone 3: `fuzz.sh mjpeg 600 10` | final | 56,876,192 | 0 mismatches, 0 panics |
  | milestone 3: `overflow.sh mjpeg 180 6` | final | 8,538,918 | 0 mismatches, 0 panics |
  | milestone 3: `asan.sh mjpeg 180 4` and `asan.sh mjpeg 120 6` | final | 4,024,103 | 0 mismatches, no sanitizer report |
  | milestone 4: `fuzz.sh mjpeg 600 10` | final | 62,464,931 | 0 mismatches, 0 panics |
  | milestone 4: `overflow.sh mjpeg 180 6` | final | 14,331,323 | 0 mismatches, 0 panics |
  | milestone 4: `asan.sh mjpeg 180 6` | final | 4,823,577 | 0 mismatches, no sanitizer report |

  An earlier long run in milestone 1 (63.8 million packets) stopped twice at a mismatch; both were input class B of "Findings", not the port. The three milestone 4 runs were made twice on the same library, before and after the second seed file was reordered (see "What went wrong"); the table has the second set, the first was 64,392,209, 14,655,750 and 4,907,671 packets, also without a mismatch (`results/mjpeg-fuzz-m4-first-set.txt`). Of the generated packets 59% are handled in Rust (29% give a frame, 29% are errors, tables only or probes) and 41% are delegated, much as before: four-component pictures moved to the Rust side, and the generator now writes more of them, two unknown layouts included. Of the mutated real packets 60% (seed-mix) and 80% (seed-real3) are handled in Rust. Unit tests: 21, also run in a debug build.
- **Benchmark, Rust/C decode time** (`results/mjpeg-bench-*.txt`; final: 31 passes, machine otherwise idle):

  | | sequential clips (9) | real .jpg (4) | sequential paths (5) | progressive paths (4) | stretched paths (6) | stretched .jpg (3) | four-component paths (7) | four-component .jpg (5) | delegated (2) |
  |---|---|---|---|---|---|---|---|---|---|
  | straight port, sequential (v1, busy machine) | 1.13 to 1.30 | 1.03 to 1.14 | 0.96 to 1.39 | | | | | | 0.92, 1.01 |
  | straight port, progressive (v4, 15 passes) | | | | 0.97 to 1.00 | | | | | |
  | final of milestone 2 | 0.58 to 0.98 | 0.94 to 0.96 | 0.52 to 0.98 | 0.97 to 1.01 | | | | | 1.00, 1.01 |
  | straight port, stretch loops (v6, 15 passes) | | | | | 0.92 to 1.26 | 1.00 to 1.05 | | | |
  | final of milestone 3 | 0.62 to 0.99 | 0.93 to 0.97 | 0.53 to 0.98 | 0.98 to 1.00 | 0.67 to 1.00 | 0.85 to 1.05 | | | 0.99, 1.01 |
  | final (straight port of the colour loops, v8) | 0.62 to 0.95 | 0.92 to 0.98 | 0.53 to 0.98 | 0.96 to 1.03 | 0.68 to 1.00 | 0.82 to 0.95 | 0.62 to 0.97 | 0.69 to 0.86 | 1.00, 1.01 |

  One row of the final table reads above parity: `path:prog-gray` at 1.026, in code milestone 4 did not touch (0.995 in the milestone 3 table). Timed on its own with 101 passes it is 1.00 (three runs: 1.004, 1.003, 1.005). The 1.05 of milestone 3 (`real-stretch-rgb-hv`, one 64x43 picture) is 0.95 in this table and was 1.01 with 301 passes then; rows of a single small picture move that much.
- **Versions:** sequential 3 (straight port; DC-only shortcut; AVX2 IDCT). Progressive 1 kept (straight port, which uses the same IDCTs) and 1 rejected (flat-block shortcut in the final transform pass: slower where there are no flat blocks). Stretched layouts 2 (straight port of the two loops; two of the three widening loops rebuilt so that the compiler vectorises them). Four components 1 (straight port of the two colour loops, ahead of C as written).
- **Bugs in the port found by a check:** one, in milestone 2: a subtraction that wraps in C (`coefs_finished` for a band ending at coefficient 63) panicked in the debug build; the unit test `progressive_matches_sequential` caught it before any fuzzing. No fuzz run, FFmpeg test or sanitizer run of any milestone found a fault in the port. Mistakes outside the decoder are under "What went wrong".
- **Found in the C decoder:** two classes of input on which its output is not a function of its input; the fuzzer first reported both as mismatches. See "Findings"; details are in private notes, and the generator keeps away from both. Nothing new in milestones 2, 3 and 4.
- **C behaviour copied:** see "C behaviour that had to be copied".
- **Not covered, not verified:** see the last sections. The main ones: EXIF parsing stays in C; allocation-failure paths and caller-supplied buffers are not fuzzed; the fuzzer does not compare the sample aspect ratio; there is one real progressive sample (64x43), so large progressive pictures are the harness's own encodings of real photographs; FFmpeg's suite has no picture of four components, so those are ImageMagick's.
- **Changes needed in shared files:** none. Three suggestions under "Shared files".
- **Left for a milestone 5:** at the end.

## Files

| File | Lines |
|---|---|
| `rust/mjpeg-core/src/lib.rs` (state, marker loop, classification, layout table) | 1325 |
| `rust/mjpeg-core/src/scan.rs` (unescaping, bit reader, blocks, sequential scan) | 334 |
| `rust/mjpeg-core/src/prog.rs` (progressive: coefficient store, block functions, scans, final transform) | 425 |
| `rust/mjpeg-core/src/huff.rs` | 159 |
| `rust/mjpeg-core/src/idct.rs` (portable, SSE2, AVX2) | 417 |
| `rust/mjpeg-core/src/stretch.rs` (widening and heightening of finished planes) | 183 |
| `rust/mjpeg-core/src/cmyk.rs` (the colour step for CMYK and YCCK) | 76 |
| `rust/mjpeg-core/src/tests.rs` | 1041 |
| `rust/ffsafe-ffi/src/mjpeg.rs` | 293 |
| `shim/mjpeg_rs.c` | 758 |
| `harness/codec_mjpeg.c` | 1709 |
| `scripts/codecs/mjpeg.sh` | 168 |

Also in `results/`: `mjpeg-replay.c` (re-runs one fuzz case and shows where frames differ), `mjpeg-shim-mutant.txt` (a broken variant of the shim, made by hand in milestone 3), `mjpeg-four-real.txt` (the ten ImageMagick pictures of milestone 4 decoded by both decoders), `mjpeg-fate-shares.sh`, `mjpeg-photo-check.c` (checks the harness's progressive photo streams against their source).

## The line

Decided per packet by `Decoder::begin`: `supported()` looks at options and state, then the marker loop runs once on a copy of the state without decoding (`Mode::Classify`) and returns "delegate" at the first thing listed below. Nothing has been changed when it does.

**Decoded in Rust**

- Frame header SOF0, SOF1 or SOF2, precision 8, exactly one per packet, dimensions that pass `av_image_check_size` (and for SOF0/1 the packet-size test), 1 to 4 components each with sampling factors 1 to 15 and a quantisation table index below 4, and a layout for which `ff_mjpeg_decode_sof` chooses one of: GRAY8 (one component, any factors of the nine it lists); YUV444P; YUV422P; YUV420P; YUV411P; YUV440P; GBRP (ids `R`,`G`,`B`, or Adobe transform 0 with factors that give 4:4:4 planes); and for four components GBRAP, YUVA444P or YUVA420P (milestone 4; see "Four components"). The "J" formats and `color_range` follow the sticky `CS=ITU601` flag exactly as in C. Equal factors above 1 are reduced as C reduces them. `pix_fmt()` in `lib.rs` is a port of the id arithmetic, of the switch over the 26 three-component, 9 one-component and 3 four-component ids C accepts, and of what both decide about stretching: for each plane, whether the finished picture is widened (from a half, a third or a quarter) and heightened (from a half or two thirds). Since milestone 3 the stretched layouts are decoded too; see "Stretched layouts".
- Sequential scans: any number of components per scan that the frame has, interleaved or one per scan, in any order, repeated components, tables changed between scans.
- Progressive scans: scans of first coefficients (first pass and refinement, any components), scans of a band of one component (first pass with end-of-band runs, refinement), in any order, repeated, missing, overlapping, with any `Ah`/`Al`; the transform of all blocks when the picture ends.
- For both: restart interval with or without restart markers; missing EOI; data that ends early or is damaged (the picture decoded so far is output, or the packet fails with `AV_EF_EXPLODE`); scan headers the C decoder rejects, with the state C leaves.
- DQT (8 and 16 bit, zero entries), DHT, DRI, SOI, EOI, RSTn, and markers the C decoder ignores or only logs, including the error returns of malformed DQT, DHT, DRI and COM segments.
- APPn: JFIF (aspect ratio; the thumbnail quirk below), Adobe (transform), AVI1, ICC profile (parts located, checked and assembled in Rust; the shim attaches the side data), EXIF (Rust locates each payload; the shim calls FFmpeg's `av_exif_parse_buffer` and `ff_decode_exif_attach_ifd`), anything else skipped as C skips it.
- COM: `CS=ITU601` sets the flag; other text is ignored.
- Packets with no picture: tables only, garbage, empty: the state is updated and the packet returns `AVERROR_INVALIDDATA`, as in C.
- `skip_frame` = all (libavformat's probe): only APPn, COM, DQT and the frame header are processed, nothing is allocated, the packet returns without a picture and without an error.

**Delegated to C, packet by packet**

- SOF3 (lossless), SOF55 and LSE (JPEG-LS).
- A frame header with precision other than 8; with 2 components; with a layout C does not know; or that C would reject for any reason (so every frame-header error path is C's).
- A second frame header in the packet.
- A first picture lower than three quarters of the container's height: C takes it for one field of an interlaced picture.
- A progressive picture that the packet would leave open: a frame header with no scan after it, or a malformed COM, DQT or DRI segment after the frame header (C returns at once and keeps the picture for the next packet).
- A DHT whose code lengths the C table builder rejects.
- COM beginning `AVID`, `Metasoft MJPEG Codec`, `Intel(R) JPEG Library, version 1` (when the stream has a codec tag), or equal to `MULTISCOPE II`.
- APP segments `LJIF`, `colr`, `xfrm`, and `_JPS` in APP3 (stereo).
- More than 8 EXIF segments; a packet above INT_MAX/8 bytes.

**Delegated for as long as the condition holds**

- Options: `lowres` other than 0; an IDCT other than FFmpeg's 8-bit "simple" IDCT in its C or x86-64 assembly form (`-idct int`, `faan`, `xvid`, ...; the shim looks at which function `ff_idctdsp_init` chose); a hardware decoder.
- Codec tags `AVRn`, `AVDJ`, `MTSJ`.
- Decoder state: `interlaced`, `got_picture` (a picture begun in an earlier packet), `flipped`, `pegasus_rct`.

`extern_huff` is not delegated: `ff_mjpeg_decode_init` reads the tables and they reach Rust through the shared state.

## Delegation

**One context.** `MjpegRsContext` starts with an `MJpegDecodeContext`, so `ff_mjpeg_decode_init`, `ff_mjpeg_decode_frame`, `ff_mjpeg_decode_end` and `ff_mjpeg_build_vlc` work on it as they do for the C decoder. For every packet:

1. `state_from_c` copies the fields Rust reads or changes into `MjState`: quantisation matrices, raw Huffman tables and whether each exists, restart interval, picture size and layout, component ids, the fields of the last scan header, `got_picture`, `first_picture`, `interlaced`, `cs_itu601`, `rgb`/`lossless`/`ls`/`progressive`, the scan counters, `coefs_finished`, and from the codec context aspect ratio and profile. `MjState` in the shim and `State` in Rust are one `repr(C)` structure (3056 bytes; size and an offset asserted on both sides, and compared at init).
2. `mjpeg_rs_begin` answers "delegate" (nothing was changed; the shim calls `ff_mjpeg_decode_frame`), or an error with the state after the packet, or "need a frame" with the state just before the frame header.
3. For "need a frame" the shim does what `ff_mjpeg_decode_sof` does, in the same order, from the values Rust parsed (`apply_sof`): profile, `bits_per_raw_sample` and IDCT set-up, the size-change block with `ff_set_dimensions`, pixel format and colour range, the `ff_get_format` step; with `skip_frame` = all it stops there as C does and the packet is over; otherwise `av_frame_unref` and `ff_get_buffer` on `s->picture_ptr` and the line sizes. Then `mjpeg_rs_finish` decodes the rest of the packet onto the visible samples, stretches the planes of a picture that is output where the layout asks for it, multiplies out a CMYK or YCCK picture (milestone 4), and returns the state after it, which `state_to_c` writes back. The shim then does C's end of picture for the supported formats: `av_frame_ref`, the GBRP plane swap, ICC side data, EXIF.

**Why not a nested `AVCodecContext`.** Where a damaged picture has undecoded parts, they show what the recycled buffer of the frame pool held, usually the previous picture. To match that, the port must take its buffers from the same pool, in the same order of `ff_get_buffer` and unref calls, and write into the same `s->picture` as the single C decoder. A nested decoder has its own pool and picture. With one context this holds by construction, and what is left to argue is a list of fields.

**Why it is exact.**
- A delegated packet: the C code runs on the C context. The only thing that could differ from a pure C decoder is that context's content, that is, what Rust-handled packets left in it.
- A Rust-handled packet: the marker loop (`Decoder::walk`) is a port of the loop of `ff_mjpeg_decode_frame_from_buf` and its segment functions that writes each field where the C code writes it, so partial updates before an error are the same. The fields a supported packet can change are those in `MjState` plus what `apply_sof` sets. Fields a supported packet cannot change (JPEG-LS parameters, `rct`, `xfrm`, ...) are never touched. Per-packet resets of `ff_mjpeg_decode_frame_from_buf` are done by the shim.
- The C decoder's Huffman lookup tables are not written back at once. A table defined in a Rust-handled packet is stored in raw form (`raw_huffman_lengths/values`, which C keeps too) and marked stale; `sync_vlcs` rebuilds stale tables with `ff_mjpeg_build_vlc`, including the third table C builds for progressive AC, just before the C decoder next runs. This is why a DHT that C's builder rejects is delegated.
- The classification pass cannot know whether a scan will fail. It does not need to: with `AV_EF_EXPLODE` a failing scan ends the packet early, and everything classification looked at after it is simply not reached. After a scan the real pass resumes the marker search where unescaping stopped (as C does) and classification resumes at the end of the scan header; between the two positions there is only entropy-coded data, stuffing, fill bytes and restart markers, which the search passes over, so both find the same next marker.
- The judge is the fuzzer: its sequences alternate Rust-handled and delegated packets, with and without tables, sequential and progressive, and four of the thirty-two broken variants below are faults in exactly this state-keeping; each is caught within seconds.

**What milestone 2 changed in the shared state.**
- One new field, `huff_valid2[4]`: whether the C decoder has, at each index, the table it reads progressive AC scans with. Its content is always the raw class 1 table (C writes the raw table only after both lookup tables were built), but after a failed table definition it can exist when the class 1 table does not, so its existence is passed separately. It took the four bytes of padding at the end of the structure; the size is unchanged.
- `progressive` is now set by Rust for SOF2, `coefs_finished` is cleared at a progressive frame header and updated by progressive scans, `Sof` gained `progressive`, and `apply_sof` gained the `skip_frame` exit.
- **The coefficients are not shared.** The milestone 1 outline said the shim would allocate C's coefficient arrays (`blocks`, `last_nnz`) and Rust would write into them. Instead Rust keeps the coefficients of the pictures it decodes (`prog::Store`), and C's arrays are left alone. This is exact because (a) C allocates and clears its arrays at every progressive frame header before it reads them, and reads them only within a progressive picture; and (b) Rust never leaves a progressive picture open at the end of a packet: classification delegates every packet in which the picture would stay open (the two cases under "The line"), so there is no later packet in which C could go on with coefficients that Rust decoded. One of the broken variants removes rule (b): the C decoder then crashes on the first such sequence, which is how the fuzzer reports it. Sharing the arrays would have needed C's coefficient order (it depends on which IDCT FFmpeg picked) and its in-place changes by the IDCT, for no observable gain.

**What milestone 3 changed in the shared state.** Nothing in `MjState`. `Sof` gained `upscale_h[4]` and `upscale_v[4]` (104 to 112 bytes, size and offset asserted on both sides), and `apply_sof` copies them into the C context where C would set them. Rust does not read them back: it stretches from the frame header of the packet it is decoding. The C context needs them for one case only, a sequential picture whose frame header Rust took in and whose scans arrive in a later packet, which C decodes and then stretches itself.

**What milestone 4 changed in the shared state.** Nothing in `MjState`, and nothing in the layout of `Sof`: its `pix_fmt` takes three more values (GBRAP, YUVA444P, YUVA420P). In the shim `describe_planes` accepts four planes, and `apply_sof` sets `adobe_transform` to 0 for the component ids `C`,`M`,`Y`,`K`, where C does. That one line cannot be observed from outside: the field is written again from Rust's state when the packet ends, and both decoders reset it at the start of every packet. `adobe_transform` itself has been in `MjState` since milestone 1 (GBRP needs it at the frame header); milestone 4 reads it a second time, at the end of the picture. When C finishes a four-component picture that Rust began, the colour step is C's and depends on the Adobe segments of that later packet only.

**Rust keeps no stream state.** The decoder object holds its own Huffman lookup tables (rebuilt when the raw table they were built from changes), a scratch buffer, the coefficient store of the progressive picture being decoded, and what it found in the current packet (ICC parts, EXIF positions, the state at the frame header between the two calls).

## Versions

Sequential (milestone 1):

1. **Straight port** (`results/mjpeg-lib-v1-straight-port/`, `results/mjpeg-bench-v1.txt`). Unescape each restart interval into a buffer as C does; one 8-byte load per symbol; Huffman tables with C's two-level structure; the IDCT of `aic-core` (portable and SSE2, both of FFmpeg's forms) with an unsigned store. Clips 1.13 to 1.30, paths 0.96 to 1.39 (11 passes, busy machine).
2. **DC-only shortcut** (`results/mjpeg-lib-v2-dc-shortcut/`, `results/mjpeg-bench-v2.txt`). A block with nothing but its first coefficient is filled with one value computed without the transform (`idct::dc_only`, exact for both IDCT forms, checked against the IDCT for all 65536 inputs); a fully visible block is stored with one range check. Testsrc2 clips 0.69 to 0.78; photographic clips stayed at 1.06 to 1.11.
3. **AVX2 IDCT** (`results/mjpeg-lib-v3-avx2-idct/`, `results/mjpeg-bench-v3.txt`). The eight 1-D transforms of a pass in one 256-bit register, chosen at run time with `is_x86_feature_detected!("avx2")`; SSE2 and portable code remain. All rows at or below parity.

Progressive (milestone 2):

4. **Straight port** (`results/mjpeg-lib-v4-progressive-straight/`, `results/mjpeg-bench-v4-progressive-straight.txt`): the final code. The block functions follow the C ones statement by statement, with the same bit reader as the sequential code (one 8-byte load per symbol or correction bit); the final pass uses the IDCTs of version 3. Progressive paths 0.97 to 1.00 at 15 passes.
5. **Flat-block shortcut in the final pass: rejected** (`results/mjpeg-lib-v5-progressive-flat-rejected/`, `results/mjpeg-bench-v5-progressive-flat.txt`). Testing every block for "only the first coefficient" before the transform gained 0.4 to 1.4% on the photographic streams (within noise) and cost 3 to 5% on streams where no block is flat (1.03 and 1.05). The test reads all 64 coefficients; the sequential decoder gets the same information for free while decoding. Not kept.

Stretched layouts (milestone 3):

6. **Straight port of the two stretch loops** (`results/mjpeg-lib-v6-stretch-straight/`, `results/mjpeg-bench-v6-stretch-straight.txt`). Nothing changes in decoding: the block geometry of milestones 1 and 2 already put each component where C puts it, so the layout table and two loops over the finished planes were all that was missing. Heightening and widening from a third were at or ahead of C at once (0.92 to 0.97). Widening from a half was 1.06 and the layout that widens one plane from a quarter and another from a half 1.26 (15 passes): C's loops are scalar and so were these, with bounds checks on top.
7. **Widening from a copy of the source samples** (`results/mjpeg-lib-v7-stretch-final/`, `results/mjpeg-bench-v7-stretch-final.txt`): the final code of milestone 3. C writes a row from the right and reads at half (or a quarter of) the position it writes, so it never reads a sample it has already written. The row can therefore be built from a copy of its left half or quarter, two or four output samples from two neighbouring source samples, in a loop the compiler vectorises. The last one or three samples keep their own rules. The loops as C writes them are kept (for rows of fewer than three or four samples, where the special cases overlap) and a unit test compares the two forms on every width up to 70. 0.87 and 0.67 in its table. Widening from a third was left as the straight port (1.00).

Four components (milestone 4):

8. **Straight port of the two colour loops** (`results/mjpeg-lib-v8-four-components/`, `results/mjpeg-bench-final.txt`): the final code. As in milestone 3 nothing changes in decoding: a fourth component is one more plane for scan and block code that was already there, so the three new cases of the layout table, the two loops of `cmyk.rs` and a plane check were all that was missing. The loops take one row of each plane and go through the four rows together with iterators. Rust was ahead of C at once, by the cost of the colour step. C's loops read and write through four pointers that the compiler must assume overlap; for a 1280x720 picture they take about 0.74 ms (CMYK) and 1.03 ms (YCCK) of 5.8 and 6.1 ms, and the port's about 0.16 and 0.50 ms (each the difference between the `cmyk` or `ycck` row of the table below and `four-444`, the same kind of stream without an Adobe segment). No second version was made.

Final table (31 passes, idle machine):

| input | C us/frame | Rust us/frame | Rust/C |
|---|---|---|---|
| path:gray | 1264.98 | 1229.36 | 0.972 |
| path:411 | 1943.63 | 1904.69 | 0.980 |
| path:440 | 2612.29 | 2523.75 | 0.966 |
| path:420-dc-only | 677.40 | 356.30 | 0.526 |
| path:444-dense | 16939.62 | 15076.32 | 0.890 |
| path:prog-gray (1.00 with 101 passes, see the summary) | 2521.52 | 2587.25 | 1.026 |
| path:prog-420 | 3495.74 | 3473.01 | 0.993 |
| path:prog-photo-420 | 2189.35 | 2109.00 | 0.963 |
| path:prog-photo-444 | 3945.35 | 3921.24 | 0.994 |
| path:stretch-h2 (4:2:0 planes, chroma widened from a half) | 1798.55 | 1563.93 | 0.870 |
| path:stretch-h3 (4:4:4 planes, chroma widened from a third) | 4051.04 | 4063.68 | 1.003 |
| path:stretch-h4-rgb (GBRP, one plane from a quarter, one from a half) | 3385.84 | 2283.99 | 0.675 |
| path:stretch-v2 (4:2:0 planes, chroma heightened from a half) | 1693.12 | 1584.04 | 0.936 |
| path:stretch-v3 (4:2:0 planes, chroma heightened from two thirds) | 1833.46 | 1686.95 | 0.920 |
| path:prog-stretch-hv (GBRP, progressive, one plane widened and heightened) | 5312.30 | 5005.64 | 0.942 |
| path:four-444 (YUVA444P, no Adobe segment: four planes as decoded) | 5043.46 | 4909.36 | 0.973 |
| path:four-420 (YUVA420P: 4:2:0 and a fourth plane, as decoded) | 3186.80 | 3080.87 | 0.967 |
| path:cmyk (GBRAP, transform 0: multiplied by K, planes exchanged) | 5785.77 | 5069.02 | 0.876 |
| path:ycck (YUVA444P, transform 2: multiplied by K) | 6070.65 | 5406.81 | 0.891 |
| path:ycck-420 (the same with the chroma coded at half size and stretched first) | 4867.18 | 3662.15 | 0.752 |
| path:cmyk-half (GBRAP, M, Y and K coded at half size and stretched first) | 4343.05 | 2685.69 | 0.618 |
| path:prog-ycck-420 (progressive YCCK from the photograph, chroma stretched) | 5419.58 | 4064.17 | 0.750 |
| 420-mandelbrot-720p-q2 (optimal Huffman) | 1319.81 | 1197.85 | 0.908 |
| 420-mpeg-range-720p-q4 (photo, `CS=ITU601`) | 1201.74 | 1131.35 | 0.941 |
| 420-photo-1408x1152-q4 | 2013.11 | 1871.18 | 0.929 |
| 420-testsrc2-1080p-q12 | 1670.22 | 1027.55 | 0.615 |
| 420-testsrc2-720p-q3 | 1014.74 | 703.97 | 0.694 |
| 422-mandelbrot-720p-q6 | 1393.91 | 1060.27 | 0.761 |
| 422-testsrc2-720p-q3 | 1296.79 | 930.85 | 0.718 |
| 444-photo-1408x1152-q2 (optimal Huffman) | 4081.23 | 3892.80 | 0.954 |
| 444-testsrc2-720p-q3 | 1850.46 | 1256.97 | 0.679 |
| real-exif-landscape (200x300) | 159.13 | 155.10 | 0.975 |
| real-jfif-photo (807x538) | 1248.81 | 1166.59 | 0.934 |
| real-rgb-baseline (64x43, GBRP) | 24.28 | 23.19 | 0.955 |
| real-rgb-progressive (64x43, GBRP, progressive) | 47.35 | 43.43 | 0.917 |
| real-stretch-h2 (jpg-8930-1, 64x64, progressive; one plane widened from a half) | 18.42 | 16.09 | 0.874 |
| real-stretch-rgb-h4 (jpg-8930-4, 64x64, GBRP, progressive; from a quarter and from a half) | 56.17 | 45.90 | 0.817 |
| real-stretch-rgb-hv (the XYB picture, 64x43, GBRP, progressive; one plane widened and heightened) | 21.52 | 20.39 | 0.948 |
| ycck-photo-444 (ImageMagick, 1408x1152, YCCK, all four at full size) | 9076.97 | 7829.96 | 0.863 |
| ycck-photo-420 (YCCK, chroma at half size) | 7560.32 | 5429.84 | 0.718 |
| ycck-photo-k-half (YCCK, chroma and K at half size) | 8112.14 | 5597.46 | 0.690 |
| ycck-photo-prog (YCCK, chroma at half size, progressive, 18 scans) | 11011.83 | 9129.11 | 0.829 |
| cmyk-photo-444 (the 444 file with the transform byte set to 0: CMYK) | 8640.18 | 7345.76 | 0.850 |
| delegated-12bpp (999x749) | 2910.33 | 2927.49 | 1.006 |
| delegated-two-fields (468x312) | 1397.11 | 1396.04 | 0.999 |

All paths are 1280x720. FFmpeg's MJPEG encoder writes sequential 4:2:0, 4:2:2 and 4:4:4 only, so grey, 4:1:1, 4:4:0 and everything progressive are measured on streams the harness writes. So are the stretched layouts, which no encoder in FFmpeg writes: the six `stretch` paths code random small coefficients (about five per block), not photographs, and the three real stretched pictures are all 64 pixels wide. For those small pictures a 31-pass median moves by several percent from run to run.

**Four-component material.** FFmpeg's encoder writes no JPEG of four components and its test suite holds none. The seven `four`, `cmyk` and `ycck` paths are the harness's: six code random small coefficients like the stretch paths, and `prog-ycck-420` codes the photograph of the 4:2:0 clip progressively, with its luma used again as K. The five `.jpg` rows are real encoder output: one frame of the same photograph at 1408x1152, converted to CMYK and written by ImageMagick 6.9 (libjpeg-turbo 2.1.5), which codes CMYK as YCCK with an Adobe segment saying so. Its default at quality 90 has all four components at full size; `-sampling-factor 2x2` halves everything but the first component, K included; `2x2,1x1,1x1,2x2` is libjpeg's usual YCCK layout; `-interlace Plane` makes it progressive. `cmyk-photo-444` is the first of these with the Adobe transform byte changed from 2 to 0, so that the decoder takes the four components for CMYK. `results/mjpeg-four-real.txt` shows that both decoders give the same frames for all of them and that none goes to C.

**Progressive material.** FFmpeg's test suite has one progressive JPEG, 64x43 pixels (the `real-rgb-progressive` row; one frame, the noisiest kind of row). That is all the real progressive material there is. The four `prog-*` paths are written by the harness: `prog-gray` and `prog-420` code random small coefficients (about five per block); `prog-photo-420` and `prog-photo-444` take the frames of the two photographic clips (decoded with FFmpeg's C decoder, cut to 1280x720), transform and quantise them, and code them the way encoders of progressive JPEG do: Huffman tables made for the picture, eleven scans for a colour picture (first coefficients at half precision; luma bands 1-5 and 6-63 at quarter precision, chroma 1-63 at half; then one scan per remaining bit), end-of-band runs. `results/mjpeg-photo-check.c` decodes such a packet and the clip's own frame with the C decoder and compares them: 57.4 dB and 55.1 dB luma PSNR (`results/mjpeg-photo-check.txt`), so the streams are the photographs. They are not the output of a production encoder: no restart markers, no optimisation of the scan sequence.

The progressive rows are at parity rather than ahead because nothing in them is a shortcut: the C decoder also transforms every block once, and the entropy decoder is a straight port. A bit window refilled every few symbols, and correction bits taken several at a time, are the obvious next steps for both kinds of picture if more speed is wanted.

The delegated rows measure the cost of the port deciding not to decode: one pass over the packet's markers and the state copy. It is within the noise.

### Safe SIMD

The core crate keeps `#![forbid(unsafe_code)]`. `Decoder::finish_sse2` and `finish_avx2` are safe functions marked `#[target_feature]`; the closures inside them call the IDCT, and the generic decode loop is inlined into each. The two `unsafe` calls are in the FFI module, the AVX2 one behind the CPU check. A test there compares SSE2 and AVX2 with the portable IDCT on 300,000 blocks for both IDCT forms, and the hook `mjpeg_rs_set_simd` lets the fuzzer run the portable code in a quarter of its cases and SSE2 in an eighth.

## C behaviour that had to be copied

Sequential and general:

- **Which IDCT.** FFmpeg gives the decoder `ff_simple_idct8_put_avx` or `_sse2` (x86-64 assembly) by default and `ff_simple_idct_put_int16_8bit` (C) with CPU flags off, without assembly, or with some `-idct` values. They differ when intermediate values overflow 16 bits. JPEG coefficients are products cut to 16 bits, so damaged or hostile data reaches those cases. The shim compares the function pointer FFmpeg chose and Rust reproduces that form. The IDCT is re-chosen at a frame header when `bits_per_raw_sample` changes, as in C.
- **Dequantisation.** DC: `value * quant[0] + last_dc` in unsigned arithmetic, the running value unclipped, clipped to 16 bits only in the block. AC: the product keeps its low 16 bits.
- **Bits that are no code.** Huffman tables may be incomplete. C's two-level table yields symbol -1 using 0 bits (9 bits if the miss is in a second-level table). For DC that is an error; for AC the -1 is taken as run 0x0FFFFFFF and size 15, which fails the range test. Reproduced by building the same two levels.
- **A zero-size AC code past the end of the block** is not an error in C: the range test is only made for codes that carry a value.
- **Reading past the data.** The reader returns zero bits after the end (FFmpeg's padding) and its position stops 8 bits after it. "Overread" is tested once per MCU, after restart handling: the last MCU of a restart interval, and of the scan, may read past the end unnoticed.
- **Unescaping per restart interval.** Data runs to the next 0xFF followed by a non-zero byte. A restart marker is consumed without looking at its number; any other byte ends the data, including bytes below 0xC0 that are not markers at all; 0xFF fill bytes are skipped; two 0xFF at the very end count as a marker. When data runs out, later restart intervals decode from an empty buffer, that is, zero bits.
- **A restart interval survives from packet to packet** when a packet has no SOI, like tables.
- **Unchecked reads at the end of a packet** (segment length, DRI) read FFmpeg's zero padding; Rust reads zero beyond the packet.
- **JFIF thumbnail.** When a thumbnail size is given, C takes the thumbnail's bytes off the segment length without skipping them, so the search for the next marker continues inside the thumbnail.
- **APPn shorter than 4 bytes** is skipped, except with `AV_EF_EXPLODE`, where only its length field is consumed.
- **Comments are C strings:** compared up to the first zero byte, one trailing newline dropped.
- **A repeated component id:** the scan header's lookup takes the first match, so every scan of that id goes to the first such component.
- **Blocks are written wherever their top-left sample is visible**, whole. What sticks out right or below goes into the frame's padding in C and is dropped in Rust.
- **A picture is output whatever its scans did** (unless `AV_EF_EXPLODE`), and without EOI as long as one scan header was seen. Undecoded parts show the previous content of the pool buffer.
- **A sequential picture left open** by a packet that ends after its frame header is continued by the next packet, which Rust leaves to C (the picture itself is shared).
- **Error codes.** Almost everything is `AVERROR_INVALIDDATA`; a scan header with 0 or more than 4 components is `AVERROR_PATCHWELCOME`.

Progressive:

- **What kind of scan it is depends on `Ss` alone.** `Ss` = 0: a scan of first coefficients, whatever `Se` says (the rest of the band is not read). `Ss` > 0: a band of the scan's *first* component, even if the header lists several; the block grid is then the interleaved one, so only part of the component is visited.
- **The table test at a progressive scan header** uses the AC table index of the scan's first component for every component of the scan.
- **`Se` < `Ss` or `Se` > 63 fails the scan; nothing else about `Ss`, `Se`, `Ah`, `Al` is checked.** `Ah` only decides first pass or refinement; scans may repeat, overlap or come in any order.
- **A first scan of first coefficients clears the whole block**, so one that comes after band scans wipes them. Its value is not clipped: it wraps in 16 bits (sequential pictures clip).
- **Refinement of the first coefficient** adds `bit * quant << Al`, wrapping in 16 bits, to whatever is there.
- **How far a block's coefficients reach (`last_nnz`)** is tracked by scan position, not by content: it moves to where a first-pass band scan stopped in that block, including an end-of-band code at an empty block, but not for a block inside an end-of-band run, and not when the scan fails in that block. Refinement only gives correction bits to coefficients up to that position; non-zero coefficients beyond it (possible after a failed scan) get none.
- **Refinement codes:** any non-zero size is taken as "new coefficient, plus or minus one"; a correction bit uses the quantiser of the position the loop is at; a run that leaves the band is an error only when it is reached.
- **End-of-band runs** carry over from block to block, are reset at a restart, and the "data ended" test of a band scan comes after each block, not before.
- **The picture is transformed when it ends only if a scan header was seen** since the frame header; then every block of every component is transformed, coded or not (a block never coded is all zero and gives sample value 0, not mid-grey: the level shift comes from the first coefficient's predictor). A picture that ends without any scan is output as the buffer was.
- **`coefs_finished`** (a bit mask per component, only used for a warning) is kept as C keeps it, including the wrap for a band ending at 63.
- **`skip_frame` = all.** C processes APPn, COM and DQT, and of the rest only frame headers: DHT, DRI, SOI and scans are not parsed, and not skipped either (the marker search goes on inside them). The packet ends at the first frame header after everything up to the pixel format negotiation; it returns success without a frame.

Stretched layouts (milestone 3):

- **What is stretched is decided by two rules, and both are copied.** First a general one on the reduced sampling factors: a component with factor 1 where the component it is compared with has factor 2 is stretched by two in that direction (the second with the third and the reverse; the first with the fourth, then the third, then the second). Then the switch over the layout id overrides or adds to it for 12 ids, for seven of them only with the ids `R`, `G`, `B`. The comment in C calls the first rule "not complete test"; the port does not complete it.
- **The stretch does not always fill the plane.** With ids `R`,`G`,`B` and vertical factors 4,1,1 the planes are full size, the two small components are coded at a quarter of the height and stretched by two: the lower half of each is made from rows that were never decoded. They show what the pool buffer held, as undecoded parts of a damaged picture do.
- **In place, in C's order.** Widening goes through a row from the right, heightening through the rows from the bottom, each reading samples at a fraction of the position it writes. For widening from a half and from a quarter no sample is read after it was written, which is what lets the port build the row from a copy of its left part (see "Versions"); for a third, and for heightening, the port keeps C's order.
- **The last samples of a widened row have rules of their own**: one (half), two (third) or three (quarter) samples at the right edge are set before the loop, each by its own formula.
- **Heightening by two copies every other row and the last one**, and averages the rest; heightening from two thirds averages two rows for every row (they can be the same row, and the lower one can be the row being written).
- **When a plane is both widened and heightened by two, only its upper half is widened** (rounded up), since heightening reads nothing else.
- **Only a picture that is output is stretched**, once, after the progressive transform and before the GBRP plane swap, so the flags are indexed by component, not by output plane.
- **The flags outlive the packet.** C clears them at every frame header and sets them where it chooses the format, before the `skip_frame` exit. A sequential picture left open by its packet is stretched when a later packet finishes it, by C, from the flags the shim stored.

Four components (milestone 4):

- **The format is decided at the frame header, by the Adobe transform as it stands then.** Transform 0: GBRAP, the four components taken as they are. Any other value, or no Adobe segment: YUVA444P when all four are coded at one size, YUVA420P when the second and third are at half size. Transform 2 is the exception to the last: it gives YUVA444P there too, with the second and third stretched to full size (as transform 0 gives GBRAP with them stretched). The colour range is set for the two YUVA formats and not for GBRAP.
- **The component ids `C`,`M`,`Y`,`K` set the transform to 0**, also against an Adobe segment that said something else.
- **The colour step is decided at the end of the picture, by the transform as it stands then.** An Adobe segment after the frame header, or after the scans, changes the transform and not the format. A picture chosen as GBRAP is multiplied out only if the transform is still 0 at the end, one chosen as YUVA444P only if it is 2 by then; a picture can be chosen as one and end as neither, and is then output as decoded, the fourth plane as coded.
- **CMYK (GBRAP, transform 0 at the end):** each colour is multiplied by K as `x * k * 257 >> 16`. That is `x * k / 255` rounded down, except that 255 times 255 gives 254. The same loop moves the colours: plane 0 gets M, plane 1 gets Y, plane 2 gets C (GBRAP is green, blue, red). The fourth plane is then set to 255. The frame's plane pointers are not exchanged as they are for GBRP.
- **YCCK (YUVA444P, transform 2 at the end):** luma becomes `(255 - y) * k * 257 >> 16`, each chroma `((128 - c) * k * 257 >> 16) + 128`, with the shift of a negative product rounding down. The fourth plane is set to 255.
- **Order at the end of a picture:** progressive transform, stretch, colour step. So K multiplies the stretched planes, and where K itself is coded at half size, the stretched K.
- **A fourth component at half size is always stretched** (the general rule of milestone 3's list sets its flags from the first component's factors), also in YUVA420P, where the second and third stay at half size.
- **Both loops read every sample of the picture, decoded or not.** Undecoded parts of a damaged picture, and parts a stretch made from undecoded rows, are multiplied too.
- **The colour loops go over the frame's size, the stretch over the picture's** (`picture_ptr->width` against `s->width`). The two are the same in every packet the port takes; the shim returns `AVERROR_BUG` for four planes if they are not.

## Findings in the C decoder

Details and reproduction are not in this file.

- Input class A: on a class of input the C decoder's output is not a function of its input. The generator keeps it out of the fuzz (`FFSAFE_MJPEG_AVOID_A` in the environment lets it through).
- Input class B: a second such class, which spans packets; it is removed from every generated and every mutated packet (`FFSAFE_MJPEG_AVOID_B` lets it through).
- One minor observation with no effect on output.

Both classes are input the port delegates: on them the comparison is the C decoder against the C decoder on the port's context. They were recognised by running two instances of the C decoder against each other with `results/mjpeg-replay.c`. Milestone 2 found nothing new: the sanitizer run, which covers the C decoder's progressive code on the delegated packets too, reported nothing. Nor did milestones 3 and 4.

## Do the checks have teeth?

`results/mjpeg-mutants.txt`: thirty-two broken variants, the last ten added in milestone 4. The whole table was run again on the final code and with the milestone 4 generator.

| variant | unit tests | FFmpeg's tests | fuzz, 10 s |
|---|---|---|---|
| data end noticed one macroblock early | missed | missed | case 4 |
| DC predictor reset to a wrong value | caught | caught | case 1 |
| zero run past the block end refused | missed | missed | case 26 |
| DC-only shortcut ignores the IDCT form | caught | missed | case 1321 |
| 0xFF 0x01 taken for a stuffed byte | caught | missed | case 2399 |
| AVX2 IDCT: one constant wrong | missed | caught | case 9 |
| new Huffman tables not passed on to C | caught | missed | case 2 |
| first-picture flag left set for C | caught | missed | case 78 |
| picture begun earlier not left to C | caught | missed | case 1 |
| progressive: correction bit with the wrong sign | missed | caught | case 2 |
| progressive: end-of-band run one too long | missed | caught | case 2 |
| progressive: refinement looks past the block's recorded end | missed | missed | case 27 |
| progressive: first coefficient clipped | missed | missed | case 111 |
| progressive picture left open not given to C | caught | missed | caught (the fuzzer process died: the C decoder crashed) |
| stretch: one row too few widened before heightening | caught | caught | case 2 |
| stretch: half-width row ends on the wrong sample | caught | missed | case 5 |
| stretch: thirds rounded down | missed | caught | case 37 |
| stretch: quarter-width samples rounded to nearest | caught | caught | case 91 |
| stretch: last row averaged where C copies it | caught | missed | case 9 |
| stretch: two-thirds rows taken as halves | caught | missed | case 83 |
| stretch skipped when the picture has no end marker | missed | missed | case 3 |
| stretch: vertical flags of the frame header dropped | missed | caught | case 2 |
| cmyk: one colour left in the plane it was decoded into | caught | missed | case 9 |
| cmyk: scaled by 256 where C has 257 | caught | missed | case 11 |
| ycck: luma not inverted | caught | missed | case 17 |
| ycck: negative chroma rounded toward zero | caught | missed | case 17 |
| cmyk, ycck: fourth plane left as decoded | caught | missed | case 9 |
| four components: the ids C, M, Y, K ignored | caught | missed | case 11 |
| colour step skipped when the picture has no end marker | caught (missed at first) | missed | case 17 |
| colour step: YCCK applied whatever the format | caught | missed | case 2 |
| four components: chroma of YCCK not stretched | caught | missed | case 17 |
| four components: fourth plane expected at chroma size | caught (missed at first) | missed | case 12 |

The fuzzer catches 32 of 32, the unit tests 22, FFmpeg's tests 8. For variant 14 the table's fuzz column is empty after "caught:": the fuzzer printed neither a result nor a mismatch because the C decoder, handed an open progressive picture whose arrays it never allocated, crashed. Variants 7 to 9 and 14 are faults in the delegation and state-keeping; FFmpeg's tests cannot see them because no test alternates the two decoders within a stream.

FFmpeg's tests catch none of the ten four-component variants: its suite has no such picture. The fuzzer catches each within 17 cases. The unit tests caught eight in the full run; a test for a picture without its end marker and one for 4:2:0 planes with a fourth plane were then added, and the unit-test column was run again on its own (end of `results/mjpeg-mutants.txt`): ten of ten, 22 of 32 over the whole table. The fuzz and FFmpeg columns are from the full run, which the two new tests do not affect.

Of the eight stretch variants FFmpeg's tests catch four, all through the six real pictures with stretched layouts; none of those pictures is heightened from two thirds or lacks its end marker, the widened ones are 64 wide (the broken edge rule only shows at odd widths), and the one heightened plane is 43 rows high (the broken copy rule only shows at even heights). So the other four are the fuzzer's alone, and the unit tests' for three of them. The unit test of "thirds rounded down" misses because the hand-worked rows happen to round the same either way. A variant of the shim cannot be made by `mutants.sh`, which only edits the Rust core. In milestone 3 one was made by hand in the build tree's copy of the shim (the stretch flags not handed to the C context); six fuzz processes each reported a mismatch within 277 cases (`results/mjpeg-shim-mutant.txt`). Milestone 4 made none: what it adds to the shim is three rows of the format table, which the fuzzer checks on every four-component frame because it compares the frames' formats, a plane count that Rust checks against the frame header, and one line with no observable effect (see "Delegation").

Compared with the milestone 2 table, "picture begun earlier not left to C" went from case 713 to case 27 in milestone 3 and to case 1 here: the generator splits a picture over two packets on purpose, where before that state only arose by accident.

## The fuzzer's generator

`harness/codec_mjpeg.c` is a small JPEG encoder (it does not transform a picture, except for the benchmark's photo streams). It keeps its own picture of the decoder's Huffman tables and restart interval across the packets of a case, so a packet without tables is still coded with the tables the decoder holds. A case mixes: supported and unsupported frame headers (SOF0/1/2/3/55 and others; about 29% SOF2), 43 layouts of which 40 are decoded in Rust, with some component ids at least (28 of the 40 are stretched, again with some ids or Adobe transforms at least; the table reaches every case of C's switch for three and for four components), the ids `R`,`G`,`B` (mostly, for the layouts that only exist with them) and an Adobe segment more often than before milestone 3, precision 8 and others, picture sizes equal to, half of, or unrelated to the container's; packets with all, some or no tables; tables-only packets; standard and random Huffman tables (16-bit codes common, sometimes incomplete, rarely invalid; the codes of end-of-band runs often present); 8- and 16-bit quantisation tables with zeros; restart intervals with and without markers; JFIF with and without thumbnail, Adobe, ICC in parts (missing, repeated, out of order), EXIF (valid, cut, repeated), AVI1, the segments and comments only C handles; missing SOI and EOI, fill bytes, two pictures in a packet, trailing bytes. Then the fuzzer mutates 60% of the packets.

Since milestone 3 one picture in 24 is cut in two packets, headers in the first and scans in the second. For a sequential picture Rust then handles the frame header and gets the frame buffer, and the C decoder decodes the scans onto it and finishes the picture: the only sequence in which C relies on what the shim stored at a Rust-handled frame header beyond the fields of `MjState`.

Since milestone 4 about one picture in seven has four components (before, fewer than one in a hundred, and delegated): the three layouts C knows, one of them also with every factor doubled, and two it does not know. A third of them carry the ids `C`,`M`,`Y`,`K`; half have an Adobe segment before the frame header, mostly with transform 0 or 2, sometimes 1 or 3; one in six has an Adobe segment between the frame header and the scans and one in twelve has one after the scans, so that the transform at the end of the picture differs from the one the format was chosen by. A segment after the frame header travels with the scans when a picture is cut in two packets: the C decoder then finishes, and applies its own colour step to, a four-component picture that Rust began.

Sequential pictures are coded from random symbols block by block (small, up to 10 bits, or at the limits; blocks without end marker; interleaved, per-component and odd scans).

Progressive pictures are coded from a coefficient model, because later scans of a coefficient depend on earlier ones: random coefficients for the whole picture, then a random sequence of scans: first coefficients interleaved or per component at a random bit position; each component's coefficients 1 to 63 cut into one to three bands, each with its own bit position; one refinement scan per remaining bit; end-of-band runs as long as the table has codes for; correction bits in the right places. That gives valid pictures that exercise every branch of the three block functions. Then, some of the time: two scans swapped (refinement before first pass, bands before first coefficients), a scan repeated, a scan dropped, or one scan given senseless parameters (`Se` up to 255, `Ss` up to 69, random `Ah` or `Al`, several components in a band scan, a band starting at 0, another component); a Huffman table replaced between scans; symbols the table lacks left out (the stream then goes out of step with the model). One SOF2 picture in eight gets the scans of a sequential picture instead. Damage comes from mutation, and from the truncation of scan data.

`options`/`setup` vary per case: C IDCT through CPU flags or option, `-idct simple`, IDCTs and `lowres` values that are delegated, the port's portable or SSE2 IDCT, `AV_EF_EXPLODE`, `extern_huff` with valid or broken extradata, `skip_frame` = all, field order, a preset `bits_per_raw_sample`, eight codec tags.

Seeds for the mutation mode: `seed-mix.avi` (small encodes of 4:2:0, 4:2:2, 4:4:4, MPEG range, default and optimal tables, lossless JPEG in two formats, and the two-field sample, joined so that supported and unsupported packets alternate) and `seed-real3.avi` (the twelve .jpg files of the test suite that reach this decoder, the progressive one among them, and five small pictures of four components from ImageMagick: YCCK at full size, with everything but the first component at half size, progressive with only the chroma at half size, and two CMYK; the smallest picture first, see "What went wrong"). Two seed files, because `fuzz.sh` starts one process per seed file on top of the generated ones and this port was limited to eight.

Coverage was judged from the broken variants and from the share of packets on each side, not measured with a coverage tool.

## What went wrong

- Milestone 4: no check failed; FFmpeg's tests, the fuzz gate and the long runs were clean on the first build.
- Milestone 4: the share of mutated real packets that reach Rust came out lower than before, 38% against 48%, although five pictures the port decodes had been added to the seed file. Each picture fuzzed on its own gave 84%. The cause was the seed file, and it was there since milestone 1: its first picture is 538 rows high, the stream takes that for its height, and a case that begins at one of the small pictures has that picture taken by C for one field of an interlaced picture; the packet after it is delegated as well. The 48% and 25% in earlier versions of this file were mostly that, and nobody had asked why a file of which eleven twelfths are decodable gave less than half. The seed file now begins with its smallest picture (36x28) and gives 80%.
- Milestone 4: ImageMagick, asked for a CMYK JPEG, writes YCCK, and its `-sampling-factor 2x2` halves K along with the chroma. So there is no CMYK picture from a real encoder here: the two CMYK pictures are YCCK files whose Adobe transform byte was set to 0 afterwards. The half-size K turned out useful: it is the layout in which three planes are stretched before the colour step.
- Milestone 3: no check failed. Two of the new broken variants were first aimed at the widening loops as C writes them; after the rewrite those only run for rows of fewer than three or four samples, so the variants would have tested almost nothing. They were re-aimed at the fast forms before the table was run.
- Milestone 3: the first benchmark gave 1.05 for the smallest real picture; 301 passes gave 1.01. A one-frame row of 25 microseconds needs more than 31 passes.
- Milestone 2: the wrapping subtraction described in the Summary, caught by a debug-build unit test. It would have been silent in a release build (the wrapped value is the right one), which is the kind of thing `overflow.sh` exists for.
- Milestone 2: the flat-block shortcut was measured before it was kept, and was not kept.
- Milestone 1: the first fuzz gate reported mismatches within seconds. They were the two input classes of "Findings"; telling that apart from a port bug needed a tool the harness does not have, because the fuzzer saves only the last packet of a sequence. `results/mjpeg-replay.c` plus a dump switch in the generator (`FFSAFE_MJPEG_DUMP`) fill that gap.
- Milestone 1: the first avoidance for input class B was too narrow; the long run on v2 met the class twice in 63.8 million packets. Each case was reproduced from its seed and shown to be the C decoder differing from itself before the avoidance was widened. (The output of that run is kept with the private notes.)
- Milestone 1: the benchmark generator wrote "plain" streams that were still randomly perturbed. Seen as frame counts of 10 and 11 instead of 12 in the first table. Fixed before v2; the v1 synthetic rows are therefore not comparable with later ones.
- Milestone 1 notes and harness comments described the two input classes; they were made neutral at the start of milestone 2.
- Small: a unit test that did not compile, one broken string in the shim, a missing include in a check program.

## Shared files

No change was needed. Suggestions:

- `harness/difffuzz.c` saves only the last packet of a failing case. For decoders with state across packets, saving the whole case (and the configuration) would make every mismatch reproducible without a per-codec dump switch.
- `harness/common.c` `frame_diff` does not compare `sample_aspect_ratio` or cropping. The port sets the aspect ratio as C does (FFmpeg's tests print it), but the fuzzer would not notice a difference.
- `scripts/fuzz.sh` starts GEN processes plus one per seed file; a limit on the total would let a description list more seed files.

## Not ported, not covered

- **EXIF parsing** is FFmpeg's (`exif.c`), called from the shim on the range Rust located. A limit of the port, as agreed in the task.
- **Everything on the delegated side of the line**, by design. On those packets the port adds no safety.
- **A progressive picture spread over packets** (frame header in one, scans in the next) is decoded by C. No real file was seen that does this.
- **Allocation and negotiation failures** (`ff_set_dimensions`, `ff_get_format`, `ff_get_buffer` failing at the frame header): `apply_sof` is written to leave the state C leaves, but the harness cannot make them fail, so this is untested. The coefficient store of a progressive picture is allocated in Rust; if that allocation fails the process aborts where C would return an error.
- **Caller-supplied buffers.** A negative or too small line size makes the shim return `AVERROR_BUG` where C would decode. Not fuzzed.
- **Builds with hardware decoders** (NVDEC, VAAPI): the port offers software formats only. Not built.
- **Other architectures:** the shim treats any IDCT that is not one of the two it knows as "not ported" and delegates. Not built.
- **Frame threading:** not declared, as in the C decoder.
- **Log messages** on Rust-handled packets are mostly absent; return codes are the same.
- **Stereo (`_JPS`), flipped and AVID streams** are delegated although small; they were left out to keep the line short.

## Not verified

- Benchmarks of v1 and v2 were taken on a busy machine with 11 passes; the final table is from an idle one with 31.
- Input class B was confirmed as a difference between two instances of the C decoder only.
- The claim that fields outside `MjState` cannot be changed by a supported packet, and the claim that C never reads its coefficient arrays before clearing them, rest on reading the C code and on the fuzzer; they were not checked mechanically.
- Milestone 3's sanitizer runs shared the machine with other fuzz processes and covered 4.0 million packets in two runs, about what one run covers on an idle machine.
- When the C decoder finishes a sequential picture that Rust began, the stretch is C's, from the flags the shim stored. That hand-over is tested by the generator's split pictures and by the hand-made broken shim, not by any real file.
- The fuzzer's packets are small pictures (up to 250 pixels a side); large pictures are covered by FFmpeg's tests and the benchmark streams only (the benchmark checks that both decoders produce the same frames before timing).
- How well the progressive generator covers the block functions was judged by the four progressive broken variants, each caught within 16 cases, not by a coverage tool.
- No picture of four components comes from FFmpeg's test suite, and none from Photoshop or another CMYK workflow was tried. The ten real ones are ImageMagick's, all from one photograph; the CMYK ones among them have wrong colours by construction (see "What went wrong"), which changes nothing for the decoder's work.
- The shim returns `AVERROR_BUG` for a four-plane picture whose frame is not of the picture's size, because C's colour loops go over the frame and the port's over the picture. Reading the C code says the two are equal for every packet the port takes; no fuzz run produced the error. The shim line that sets the transform for the ids `C`,`M`,`Y`,`K` has no effect that a test could see (see "Delegation").
- The fuzz, sanitizer, benchmark and broken-variant outputs in `results/` are those of milestone 4; each milestone overwrote the files of the one before. For milestone 1: their numbers above are from this file's earlier version and from the coordinator's independent run.

## Left for a milestone 5

In rough order of how much real material they would move to the Rust side (stretched layouts were milestone 3 and four components milestone 4):

1. **Interlaced two-field packets and the AVID conventions** (the two delegated video samples; common in old capture files): field detection at the first frame header, two pictures per packet onto alternate rows, field polarity from `AVI1`/`AVID` segments, the `AVRn`/`AVDJ` cropping, and with them the `got_picture` state across the two halves. Mostly state logic of the kind milestone 1 mirrored, no new decoding.
2. **12-bit and other precisions** (one sample): 16-bit output, the 10- and 12-bit forms of the IDCT in C and assembly, the output shift for odd precisions.
3. **Lossless (SOF3)**: a different decoder in the same file (predictors, RGB and YUV paths, Bayer for DNG, the colour transforms). FFmpeg's `ljpeg` encoder exists, so clips are easy. The two input classes of "Findings" live next to this code.
4. **A progressive picture left open across packets**, `lowres`, other IDCTs, flipped output, stereo.
5. **JPEG-LS** is a separate file (`jpeglsdec.c`) that shares the marker loop.
6. The decoders that call mjpegdec.c directly (MJPEG-B, THP, SP5X, AMV, SMV, MxPEG, Media 100, and TIFF, CRI and TDSC, which nest the C decoder by name) are untouched by this port and would each need their own entry.
