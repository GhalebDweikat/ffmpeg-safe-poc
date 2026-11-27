# flac: FLAC audio

C source: `libavcodec/flacdec.c` (833 lines), with `flac.c` and `flacdata.c` (frame and STREAMINFO header parsing, tables), `flacdsp.c` and its templates `flacdsp_template.c` / `flacdsp_lpc_template.c` (prediction, decorrelation, wasted bits), the checked bit reader `get_bits.h` and the Rice reader `golomb.h`, and the x86 assembly `x86/flacdsp.asm` (`x86/flacdsp_init.c`). The port registers as `flac_rs`. This is the project's first audio decoder after TTA and the most widely used codec ported so far.

## Summary

All numbers are from the coordinator's verification run in the main build tree on an idle machine.

- **FFmpeg's tests:** 36 of 36 pass with the port as the default decoder (`results/flac-fate.txt`). The first build of the straight port passed only 13 of 36 (`results/flac-fate-first-build.txt`); cause and fix below.
- **Differential fuzz:** 151 million packets against the C decoder, no mismatch, no panic (`results/flac-fuzz.txt`). Overflow-checked build: 20 million more, clean (`results/flac-fuzz-overflow-checks.txt`).
- **Sanitizer fuzz:** 17.8 million packets under AddressSanitizer + UBSan on the C code, clean (`results/flac-fuzz-asan.txt`).
- **Benchmark, Rust/C time, one thread, C with its assembly:** clips 0.42 to 0.92 (19 clips), single paths 0.52 to 0.88 (18 paths), 31 passes (`results/flac-bench-final.txt`). The straight port was 1.13 to 3.39 on clips, measured under load (`results/flac-bench-v1.txt`).
- **Versions:** 3 — v1 straight port, v2 fast-rice, v3 final (`results/flac-lib-v1-straight-port/`, `-v2-fast-rice/`, `-v3-final/`, each a directory of the six core-crate source files).
- **Broken variants:** 6. Differential fuzz caught all 6, the unit tests 4, FFmpeg's tests 2 (`results/flac-mutants.txt`).
- **Bugs in the port:** two, both caught by FFmpeg's tests on the first build (the UTF-8 frame-number length and the test-program relink); none reached the fuzz stage. Details below.
- **Faults found in the C decoder:** a null-function-pointer crash reachable with an unusual caller configuration, and an assembly/C output difference on invalid input. One neutral line each below; the working notes are in `private/flac-c-findings.md` (not published).

## Files

| File | Lines |
|---|---|
| `rust/flac-core/src/lib.rs` | 297 of code (395 with comments); the decoder state machine, packet dispatch, frame parsing, output |
| `rust/flac-core/src/bits.rs` | 214 of code; the checked bit reader, the Rice reader, and the fast buffered run readers |
| `rust/flac-core/src/subframe.rs` | 403 of code; one channel: residuals, fixed and LPC prediction, wasted bits |
| `rust/flac-core/src/output.rs` | 230 of code; decorrelation and the four output formats |
| `rust/flac-core/src/header.rs` | 116 of code; STREAMINFO and frame headers |
| `rust/flac-core/src/crc.rs` | 67 of code; CRC-8 (header) and CRC-16 (frame), slice-by-8 |
| `rust/flac-core/src/tests.rs` | 16 unit tests with an independent frame writer |
| `rust/ffsafe-ffi/src/flac.rs` | 459, of which ~160 are the AVX2-vs-portable test |
| `shim/flac_rs.c` | 287 |
| `harness/codec_flac.c` | 845, of which ~250 are a small real FLAC encoder for the benchmark |
| `scripts/codecs/flac.sh` | ~90 |

## The format

Stream parameters come from a 34-byte STREAMINFO block, either in extradata (bare, or inside a "fLaC" file header) or, for raw streams, from a file header passed as the first packet. It gives maximum block size, sample rate, channel count (1 to 8) and bits per sample (4 to 32). A decoder can also start with no STREAMINFO and learn the parameters from the first frame.

Each packet is one frame: a header (sync code, block-size and sample-rate codes, a channel-assignment code, a sample-size code, a UTF-8-coded frame or sample number, and a CRC-8 over the header), then one subframe per channel, byte alignment, and a CRC-16 over the whole frame. A subframe is constant, verbatim, a fixed predictor of order 0 to 4, or an LPC predictor of order 1 to 32; its residual is Rice-coded in partitions. Two-channel frames may be stored decorrelated (left/side, side/right, mid/side). Sample size, sample rate and channel count can change from frame to frame. Output is S16, S32, S16P or S32P, chosen from the stream's bit depth and the caller's `request_sample_fmt`; samples are left-shifted to fill 16 or 32 bits.

The decoder keeps the stream parameters and the decoded channels across packets, so the port is a heap object C holds as an opaque pointer, as Cinepak is. A packet is decoded in two calls because FFmpeg allocates the output buffer between them: `flac_rs_decode` parses and reports the frame's shape and the context changes to apply; the shim allocates; `flac_rs_output` writes the samples.

## Versions

Rust/C time from `bench.sh`. v1's numbers were taken under load (other agents running) and only its ratios mean anything; v2/v3 were on the quieter two-agent machine; the Summary's final numbers are the coordinator's idle-machine run.

| Version | What changed | What it bought |
|---|---|---|
| v1 straight port (`results/flac-lib-v1-straight-port/`) | the C read loops transcribed directly: one Rice code at a time through a checked bit reader, prediction and decorrelation sample by sample | correct, but 1.13 to 3.39 on clips: the per-code bit reader and the generic prediction loops are far slower than C's assembly and its cached reader |
| v2 fast-rice (`-v2-fast-rice/`) | a buffered bit reader for runs: a 64-bit window topped up branch-free, Rice codes and verbatim/escaped runs decoded whole inside it, falling back to the checked reader only near the packet end; CRC-16 slice-by-8; decorrelation and output rewritten over zipped slices and fixed-size chunks so the compiler vectorises them | most paths to parity or better; the residual decode and the decorrelation stop being the bottleneck. Still slow on LPC: the 16-bit LPC loop was 1.3 to 1.9 |
| v3 final (`-v3-final/`) | LPC prediction specialised per order (`const N`) with the taps unrolled, the four newest samples carried in registers and the newest added last to shorten the dependency chain between samples; the 16-bit LPC function kept out of the AVX2 build (where the compiler otherwise packs the taps into one 10-cycle `vpmulld` on the critical path) | every path 0.52 to 0.88, every clip 0.42 to 0.92 |

### Why the straight port was slow, and the one real lever

The decoder is almost all serial bit reading and sample-to-sample prediction, so the gains are from the same moves as the other ports (keep a window, write fixed-size chunks, do the arithmetic in the narrowest type) plus one LPC-specific point: each predicted sample depends on the one before it, so the LPC loop runs at the speed of the path from a sample to its successor. Carrying the recent samples in variables instead of re-loading them, adding the newest last, specialising per order, and *not* letting the compiler vectorise the multiply (which lengthens that path) are what bring the 16-bit LPC to parity with FFmpeg's `ff_flac_lpc_16_sse4`. As with the other ports, these changes would speed up the C too; they are not a property of the language. The 32-bit LPC, the wasted-bits shift and the decorrelation have C assembly, and the port matches it with plain safe Rust the compiler vectorises.

### AVX2

Like v210, the decoder is compiled twice: once for any x86-64 CPU and once for a function compiled with `target_feature(enable = "avx2,bmi1,bmi2,lzcnt")`, by inlining the whole decoder into two entry points (`Decoder::decode_avx2` / `output_avx2`). The core crate still forbids `unsafe`; the one `unsafe` call, behind `is_x86_feature_detected!` for all four features, is in the FFI crate. A test (`avx2_matches_portable` in `rust/ffsafe-ffi/src/flac.rs`) decodes frames of every order, stereo mode and output format with both and checks they agree, and the fuzzer forces the portable paths on a quarter of cases. The AVX2 build mostly helps the vectorised output/decorrelation; the hand-tuned LPC inner loop is the plain-x86-64 one on purpose (see v3).

## Why the first build failed 23 of 36 tests, and the fix

The straight port passed only 13 of 36 on its first build. Every failure was the same bug: the frame/sample number in the frame header is stored in FFmpeg's extended UTF-8 (`GET_UTF8`), where a leading byte with the top bit set has one continuation byte per further set bit. The port computed the continuation-byte count from a fixed starting mask instead of deriving it from the top bit, so it mis-read the number's length on exactly the headers FFmpeg's encoder writes, desynchronised the bitstream and rejected the frame. It had passed the 13 tests whose streams happened to use one-byte numbers. Fixed by deriving the mask from the leading byte (`let mut bit = (first & 0x80) >> 1;`), with a unit test covering one- to six-byte numbers and the invalid leads. After the fix, 35 of 36; see the next section for the 36th.

## Bugs in the port, and what caught them

1. **The UTF-8 frame-number length** (above). Caught by FFmpeg's tests (23 of them). The fuzzer would also have caught it immediately; it never got the chance.
2. **`fate-api-flac` linked a stale Rust library.** Two FATE tests build their own programs (`api-flac-test`, `api-dump-stream-meta-test`) that link `libffsafe_ffi.a`, and `make` does not know they depend on it, so after a Rust change they kept an old library and crashed on a format the new one handled. This is a harness/build-graph bug, not a decoder bug. Worked around inside `scripts/codecs/flac.sh` (it deletes those two test binaries when the Rust library is newer, forcing a relink). That took the count to 36 of 36.

No bug survived to the fuzz stage. The AVX2-vs-portable test passed on its first run once its generator was fixed to emit codes the fast reader handles (its first version produced long unary runs that both paths send to the slow reader, so it tested nothing interesting until widened).

### Harness bug of my own

The benchmark's synthetic-stream generator (`harness/codec_flac.c`) at first wrote Rice partitions whose predictor order could exceed the partition's sample count, which the decoder rejects, so some synth paths decoded nothing and were silently skipped. Caught by reading the `bench` output (a path reporting far fewer frames than asked). Fixed by clamping the partition order in the generator.

## C behaviour that had to be copied

- **A frame may overrun its packet by a few bits and still be accepted.** The decoder compares `get_bits_count()/8` with the packet size only after decoding, and the checked reader returns zeros from the padding; a frame missing its last byte decodes. The port reads only the packet, treats bits past the end as zero, and reports the same `bytes_read` (which can be one past the packet), so the CRC-16 check and the overread check come out identically.
- **The Rice escape threshold depends on the parameter.** `get_sr_golomb_flac` is called with limit `(INT_MAX >> (k-1)) + 2`; for large `k` a short run of zeros is the escape or an error, not an ordinary code. The port reproduces the exact limit.
- **State left behind by a rejected packet.** `decode_frame` writes the channel count, sample rate, bit depth and sample format into the context as it parses, in a fixed order, *before* the checks that can fail; a later failure leaves those changes in place. The port returns the same partial `Updates` on an error so the shim applies them.
- **The forced 16 bits after a bad inline STREAMINFO.** `ff_flac_parse_streaminfo` sets `bps = 16` (and `max_blocksize = 16`) before returning its error; an inline header that fails this way leaves the decoder with `bps = 16` and no format. The port mirrors this exactly (this is also the root of C fault #1 below).
- **The x86 16-bit output saturates where the C truncates** (C fault #2 below). The port carries both behaviours and the shim picks the one the current build/CPU uses (`flac_rs_quirks`, mirroring `ff_flacdsp_init_x86`).
- **`use_buggy_lpc`.** The option that makes old-encoder streams use the 32-bit LPC loop regardless of width is ported and fuzzed.
- All sample arithmetic wraps (the C computes in unsigned types; the assembly agrees), matched with `wrapping_*` throughout.

## Faults found in the C decoder

Working notes with root cause and reproduction are in `private/flac-c-findings.md` (not published). In brief:

- With a context opened on no extradata and a sample format preset to one FLAC does not support, a FLAC file header passed as the first packet followed by a valid frame can lead the C decoder to call through a null decorrelation pointer (a crash); with the default format it instead becomes permanently stuck on the stream. The port mirrors the state and returns an error. Recorded in `results/flac-c-null-call.txt`.
- For interleaved 16-bit output the x86 assembly saturates out-of-range samples where the C code truncates, so a damaged packet decodes differently depending on CPU and build. No memory-safety issue.

Neither is a memory-safety problem; the sanitizer run on the C code (17.8 million packets) was clean.

## Which decoder options and context fields the fuzzer covers

Per case the harness varies (`config`/`options`/`setup` in `harness/codec_flac.c`): `request_sample_fmt` (NONE, the four FLAC formats, and several the decoder does not support — U8, FLT, DBLP, S64, U8P — to exercise the format-choice logic); `err_recognition` (combinations of `CRCCHECK`, `COMPLIANT`, `EXPLODE`, `BITSTREAM`), so the CRC-16 check and the explode-vs-log paths are both hit; the `use_buggy_lpc` private option; a sample format preset on the context before opening (one of NONE/S16/S32/S16P/S32P only — see the format-preset fault above, which the fuzzer stays away from); extradata in all its shapes (none, bare STREAMINFO, STREAMINFO inside a "fLaC" header, and malformed variants: too short, block size below 16, bps below 4, random); and the CPU flag level (none, SSE2, SSSE3, all), with the Rust AVX2 paths turned off on a quarter of cases, so the assembly/C output difference is covered on both decoders. `checksum`/`CRC` repair after mutation is in `fixup` (header CRC-8 always, frame CRC-16 usually), so mutated packets get past the header to the decoder proper. Streams with and without extradata, mono to 8 channels, 8/12/16/20/24/32-bit, and raw file headers / Ogg header packets / Vorbis comment blocks passed as packet data are all generated.

## Do the checks have teeth?

`results/flac-mutants.txt`: 6 deliberately broken variants (the UTF-8 length bug, the Rice escape threshold, an escaped partition read unsigned, the 32-bit-LPC width condition off by one, mid/side side halved by division instead of arithmetic shift, and the 16-bit saturation dropped). Differential fuzz caught all 6, each within its first cases; the unit tests caught 4; FFmpeg's tests caught 2 (the UTF-8 length and the mid/side one — the others need damaged or wide-coefficient input their samples do not contain).

## What is not ported, not covered, not verified

- **Not ported:** frame threading (the C decoder declares `FRAME_THREADS`; the port does not, and all comparisons are single-threaded). The ARM and RISC-V DSP paths (irrelevant on this x86 machine).
- **Not covered:** the generated fuzz streams use block sizes up to a few thousand samples and occasionally the 65535 maximum; the largest real frames come only from the clips. Packets over ~1 MB are not generated. The sanitizer build has no assembly, so there the comparison is against FFmpeg's C DSP only. Big-endian hosts are not tested (the port assumes native 16/32-bit output is little-endian, as FFmpeg's sample formats are on this machine). The format-preset crash path is deliberately kept out of the fuzzer; it is documented, not fuzzed.
- **Not verified:** that no input-dependent mismatch of lower frequency than ~151 million packets remains (this is the project's second audio port and the TTA experience — a bug found only at ~10 million by a longer run — argues for treating any volume as a lower bound, though FLAC's reader was fuzzed harder from the start and has an explicit end-of-packet unit test); error codes of a refused `avcodec_open2` beyond success/failure; the benchmark on hardware other than the one idle machine; behaviour with caller-supplied buffers (`get_buffer2`).
- **Changes needed in shared files:** none required. The audio rough edges in the shared harness (bench prints size `0x0`; bench hands `setup` an all-zero `Cfg` for file inputs; `difffuzz` does not print a case's configuration on a mismatch) were worked around inside `harness/codec_flac.c`: the synth paths set their own parameters, and a `FLAC_FUZZ_VERBOSE=1` hook in `setup` prints each decoder's configuration as it opens, as the TTA worker did.
