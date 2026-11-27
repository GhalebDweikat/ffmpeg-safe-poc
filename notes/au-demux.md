# Sun AU demuxer (`libavformat/au.c`, demuxer half, 190 lines, plus `pcm.c` and `av_rescale_rnd`): pilot for demuxer ports

## Summary

- **Did the method carry over?** Yes. Port in a safe crate, glue in a shim, FFmpeg's tests with the port as the default, a differential fuzzer against the original, sanitizers, overflow checks, broken variants, benchmark: every step has a demuxer counterpart and the port passed all of them. Four things had to be different from decoders:
  1. The unit compared is a session (open, then reads, seeks and flushes in any order), not a packet, and the state compared after every call includes the I/O layer.
  2. The I/O stays in C, so the Rust core is a state machine that asks for bytes ("read `n` bytes, with or without an end-of-file test") and the shim executes the reads with the same avio calls, in the same order, as `au.c`. This matters because the C demuxer's behaviour at the end of a file is accidental and visible.
  3. Two demuxers cannot both claim a file, so registering the port ahead of the original is not enough (see the next point).
  4. The fuzzer's comparison needed a test of its own, because most of what it compares (extradata, side data, chapters, stream metadata) is never set by AU, so no broken variant of the port could show whether those comparisons work.
- **Default-demuxer registration.** `add_demuxers` in `scripts/demux-common.sh` copies `shim/demux/au_rs.c` to `libavformat/au_rs.c` in the build copy, adds `extern const FFInputFormat ff_au_rs_demuxer;` to `allformats.c` and `OBJS-$(CONFIG_AU_RS_DEMUXER) += au_rs.o` to `libavformat/Makefile`, and applies one sed expression from `scripts/demuxers/au.sh` to the build copy of `au.c`: the line `return AVPROBE_SCORE_MAX;` becomes `return AVPROBE_SCORE_MAX - 1;`. The script applies it to the pristine file every time, requires that exactly one line changed, and prints the diff. `au_rs` returns the original score, so an AU file is detected as `au_rs` with `probe_score` 100, as stock FFmpeg reports for `au`; the C demuxer scores 99, there is no tie, and it stays reachable with `-f au` (no probe runs when a format is named). The harness states the same one point (`c_probe_demoted`) and the fuzzer requires exactly that difference on every case. Checked with `ffprobe`: default `au_rs`, score 100; `-f au` gives `au`.
- **What the fuzzer compares** (`harness/demuxfuzz.c`): the two `AVInputFormat`s once (flags, extensions, MIME type, codec tag tables, which callbacks exist); per case the probe score on a prefix of the file, and in a quarter of the accepted cases that FFmpeg's own format detection picks `au_rs`; the result of `avformat_open_input`; the format context (stream, program, chapter and group counts, start time, duration, bit rate, flags, metadata in order, the offset where the header ended); every stream (index, id, time base, start time, duration, nb_frames, disposition, discard, frame rates, metadata, wrap bits, the internal current and first timestamps, parsing mode, index size, and every field of the codec parameters with extradata and side data); then for up to 40 calls per case (`av_read_frame`, `av_seek_frame`, `avformat_seek_file`, `avformat_flush`, and the caller changing `block_align`, `bit_rate`, `sample_rate`, channel count or codec id on both sides) the return code, each packet (stream index, size, bytes, pts, dts, duration, flags, position, time base, side data), and all of the state above again. In one case in 8 `avformat_find_stream_info` is called too. A panic in the port fails the case even when results match.
- **I/O conditions**, drawn per case and identical for both sides: seekable (3 in 4) or not; file size known or not; reads that return all that was asked, or at most 1 to 8 bytes, or at most 1 to 700; an I/O buffer of 64, 257, 1024, 4096 or 32768 bytes; in one case in 25 a read error at a random offset; in one case in 8 both sides are first probed through their `AVIOContext`, as `avformat_open_input` does when no format is named. Compared after every call: `avio_tell`, the end-of-file and error flags, the read callback's position, and the number of read and seek callbacks.
- **FFmpeg's tests:** 6 of 6 with `au_rs` as the default, on the first build and after the broken-variant run: `fate-acodec-pcm-f32be`, `fate-acodec-pcm-f64be`, `fate-lavf-au`, `fate-seek-acodec-pcm-f32be`, `fate-seek-acodec-pcm-f64be`, `fate-seek-lavf-au`. I found no other FATE test that demuxes AU. `results/demux-au-fate.txt`
- **Fuzz, cases and mismatches:**

  | Run | Processes x seconds | Cases | Opened | Packets | Seeks | Mismatches | Panics |
  |---|---|---|---|---|---|---|---|
  | plain (`results/demux-au-fuzz.txt`) | 6 x 900 | 14,379,072 | 9,889,540 | 30,989,126 | 26,219,899 | 0 | 0 |
  | AddressSanitizer + UBSan (`results/demux-au-fuzz-asan.txt`) | 6 x 180 | 644,256 | 442,884 | 1,386,065 | 1,174,814 | 0 | 0 |
  | Rust with overflow checks (`results/demux-au-fuzz-overflow-checks.txt`) | 6 x 180 | 2,993,120 | not read | 6,456,540 | 5,459,635 | 0 | 0 |

  In the plain run 9.3 million cases were generated files, 4.3 million mutated seed files, 0.7 million random bytes; 3.6 million were not seekable, 4.8 million had short reads, 0.58 million a read error; 1.24 million called `avformat_find_stream_info`; 1.54 million were opened after probing; every one of the 13 encodings was opened at least 416,000 times. The sanitizer numbers are from a **second** run: the first one was invalid because of a fault in my harness (below) and is kept as `results/demux-au-fuzz-asan-first-run-harness-leak.txt`.
- **Comparison self-test:** 40 of 40 planted differences reported (`results/demux-au-selftest.txt`).
- **Broken variants** (`results/demux-au-mutants.txt`), 11:

  | Layer | Caught |
  |---|---|
  | Rust unit tests | 10 of 11 (all but the deliberate panic, which no test input reaches) |
  | FFmpeg's tests | 2 of 11 (packet size, and seek offset; both by the three seek tests only) |
  | 10 s of differential fuzz, one process | 11 of 11, each within 280 cases |

- **Speed** (`results/demux-au-bench.txt`, one run, 31 passes, pinned to one CPU, files in memory):

  | Input | C | Rust | Rust/C time |
  |---|---|---|---|
  | 57.6 MB mu-law, 112,500 packets of 512 bytes | 4.47 million packets/s | 4.51 million | 0.99 |
  | 105.8 MB 16-bit stereo, 6,460 packets of 16384 bytes | 650,760 packets/s | 650,171 | 1.00 |
  | open, 8-byte annotation (two files) | 292,000 and 301,000 opens/s | 293,000 and 303,000 | 1.00 |
  | open, 1.7 KB annotation | 95,398 opens/s | 137,074 | 0.70 |

  Parity. Speed is simply not interesting for this demuxer: a packet is one `av_get_packet` on both sides, and the port adds one small function call to it. The one difference is that a long annotation parses faster in Rust than through `av_bprint_chars` a byte at a time, which matters to nobody.
- **Bugs in the port:** none found by any check. The core passed its unit tests on the first compile (after I corrected four expectations of my own tests by recomputing them, before the first run), FFmpeg's tests on the first build, and every fuzz run.
- **Bugs in my tooling, and what caught them:**
  1. The fuzzer's probed mode first probed only the port's `AVIOContext`. Probing reads ahead, so I/O flags differed and a backward seek on non-seekable input worked on one side only. Caught by the first 5-second fuzz runs as false mismatches; fixed by preparing both sides identically.
  2. The fuzzer did not free its seed files and packets at exit. Under the sanitizer build LeakSanitizer then ended each process before its output was flushed, so all six RESULT lines of the first sanitizer run were lost. Caught by the "ERROR: LeakSanitizer" lines in the verify summary and by "clean runs: 0". Fixed; run again.
  3. `demux-fuzz.sh` tested for findings with `grep | head -n 60 | grep` under `pipefail`, which turns more than 60 lines of findings into "no mismatches, no panics, no sanitizer reports". That is what it printed for the invalid sanitizer run. Caught by reading the file. Fixed: findings are collected first, and a process without a clean RESULT line now counts as a finding. **`scripts/fuzz.sh` for decoders has the same construct; I did not change it and did not demonstrate the fault there.**
  4. Smaller: a perl edit left a broken string in `demuxfuzz.c` (compiler); the variant table counted one failing unit test too many (seen in the first table); the summary printed sums with awk `%d`, which clamps the byte total of the long plain run at 2,147,483,647 in its saved file (fixed afterwards, that run was not repeated).
- **C behaviour copied:** see "C behaviour copied". The main ones: the bit rate is a 32-bit product that wraps; a byte past the end of the file reads as zero, so a 23-byte file opens and an annotation one byte short is accepted with its last value kept; the probe refuses headers the header reader accepts; a line without `=` in the annotation swallows the next key.
- **Findings in FFmpeg's code:** no memory-safety fault and no undefined behaviour found; nothing is kept away from the fuzzer. Three behaviours that look unintended (bit rate wrap, zero bytes past the end, probe and header reader disagreeing) and two overflows in `pcm.c` that AU cannot reach are written up in `private/au-demux-c-findings.md`.
- **Shared files changed** (all additive):
  - `rust/Cargo.toml`: one line, `"au-demux-core",` in `members`, before `"ffsafe-ffi"`.
  - `rust/ffsafe-ffi/Cargo.toml`: two lines after `mjpeg = ["dep:mjpeg-core"]` (a comment, and `demux-au = ["dep:au-demux-core"]`), and one line at the end of `[dependencies]`: `au-demux-core = { path = "../au-demux-core", optional = true }`. The `default` list is unchanged, so `demux-au` is only built when asked for.
  - `rust/ffsafe-ffi/src/lib.rs`: two lines after `mod cinepak;`: `#[cfg(feature = "demux-au")]` and `mod demux_au;`.
  - Nothing else: `scripts/common.sh`, `build.sh`, the other decoder scripts, `harness/common.[ch]`, `difffuzz.c`, `bench.c`, README and PORTING are untouched. `harness/common.c` is linked into the demuxer harness unchanged. Decoder mode was checked once after the three edits: `FFSAFE_WORK=rpza build.sh` and `fate.sh rpza`, 5 of 5, scratch tree deleted (`results/demux-au-decoder-mode-check.txt`).
- **Not covered or not verified:** see "Not covered". In short: no third-party AU files; one benchmark run; 644,256 sanitizer cases; log messages, allocation failures and files over 4 MB are not tested.
- **WAV:** see "What WAV would involve". Estimate: 5 to 8 times the AU work, most of it in the header reader and in deciding what stays in C.

## Files

| File | Lines | What |
|---|---|---|
| `rust/au-demux-core/src/lib.rs` | 322 of code, 380 of tests | probe, header state machine, annotation parser, codec table |
| `rust/au-demux-core/src/pcm.rs` | 69 of code | `ff_pcm_default_packet_size`, arithmetic of `ff_pcm_read_seek` |
| `rust/au-demux-core/src/rescale.rs` | 72 of code | `av_rescale_rnd`, both paths |
| `rust/ffsafe-ffi/src/demux_au.rs` | 364 with its test | C entry points, feature `demux-au` |
| `shim/demux/au_rs.c` | 305 | the `FFInputFormat` `au_rs` |
| `harness/demux.h`, `demux_common.c` | 75, 98 | `DemuxOps`, registry, in-memory I/O |
| `harness/demux_au.c` | 188 | file generator |
| `harness/demuxfuzz.c`, `demuxbench.c` | 913, 163 | fuzzer with its self-test, benchmark |
| `scripts/demux-common.sh` and ten `demux-*.sh` | about 625 together | build, harness, fate, selftest, fuzz, asan, overflow, mutants, bench, verify |
| `scripts/demuxers/au.sh` | 65 | description file |

Everything was built and run in `/build/w/demux-au` (`FFSAFE_DEMUX_WORK=au`), a copy of the main FFmpeg tree with its own Rust target, harness, files and sanitizer build.

## How the port is split

- **Probe.** The shim passes `(buf, buf_size)` after refusing a negative size; Rust returns 0 or 100.
- **Header.** `HeaderReader::step(bytes, eof)` returns `Read { n, check_eof }`, `Done` or `Error`. It asks for 4 bytes (magic), 8 (header and data size), 12 (encoding, rate, channels), each without an end-of-file test, then the annotation in pieces of at most 1024 with a test before every byte. The three separate header reads are there because `au.c` returns between them on a bad magic or a bad data size, and the file position after a refused header is visible to a caller that supplied the `AVIOContext`. Completed metadata entries are handed to the shim after each step, which sets them with `av_dict_set` in that order.
- **Stream.** Rust returns a struct with every value the shim stores, including start time, time base and wrap bits; the shim maps a codec number to FFmpeg's id.
- **Packets and seeks.** `au_rs_packet_size` and `au_rs_seek` are pure functions of the stream's current `codecpar` values (and time base, data offset, timestamp, direction), which the shim reads at each call, because the C helpers do and a caller or `avformat_find_stream_info` may change them in between. The shim calls `av_get_packet`, or sets the current timestamp and calls `avio_seek`, in the C order.
- **The shim's own table.** `AVInputFormat.codec_tag` must be a static C array, so the shim has a copy of the C tag table. It is not used for reading files, and the fuzzer compares it with the C demuxer's at start.

## C behaviour copied

- `bit_rate` is `channels * rate * bits` in 32-bit unsigned arithmetic: wrong above 2^32, and 0 for some headers.
- G.726 by encoding number (23, 25, 26) gets a block size equal to its bits per sample (4, 3, 5) whatever the channel count; G.726 as `7262` and G.722 get `max(bits * channels / 8, 1)`.
- Channel limit `INT_MAX / (128 * bits)`, checked before the sample rate; an unknown encoding is reported before both, but only after the whole annotation was read.
- A data size of all ones means unknown (no duration); any other value with the top bit set is refused after 12 bytes were read.
- Header sizes below 24, including negative ones, are taken as 24.
- The probe refuses a header with a zero in any of its five fields; the header reader accepts a zero data size and small header sizes.
- Annotation: only `=` and a zero byte are special while a key is read, so a line without `=` becomes part of the next key and that entry is lost; a value ends at a newline or a zero byte; nothing after a zero byte counts; keys are matched against title, artist, album, track, genre without regard to case and stored in lower case; a later entry replaces an earlier one with the same key (and `av_dict_set` then moves the last entry into its place, which the shim gets for free by making the same calls); a value cut off by the end of the field is dropped.
- A byte past the end of the file reads as zero: a file of 23 bytes opens with the channel count taken from three bytes; an annotation one byte longer than the file is accepted and the phantom zero ends its last value; with two bytes missing the open fails with end of file.
- `av_rescale_rnd`: the guard of the 31-bit path, and on the wide path the low 64 bits of a quotient that does not fit.
- Seek: the timestamp is clamped at 0 after the range check, the position is rounded down or up by the seek direction, the stream's current timestamp is set before `avio_seek` is tried (so it stays changed when the seek fails), and it becomes "no timestamp" when rounding up pushes it past `INT64_MAX`.
- Packet size: the bit rate is recomputed from bits, rate and channels when there are bits per sample (so not for G.726, which uses the stored, possibly wrapped value, and 4096 bytes when that is 0), a tenth of a second rounded down to a power of two blocks, at least one block.

## Not covered

- **Real files.** The 11 seed files were written by FFmpeg's own AU muxer. No AU file from another program was used; I found none in the FATE samples the tests reference. Encodings 25, 26 and `7262` come only from the generator.
- **Volume.** 14.4 million plain cases, 0.64 million under sanitizers. The decoder ports saw a bug at 10 million packets that 2.6 million missed; a case here is a whole session, and the state space of this parser is small, but I have no coverage measurement.
- **One benchmark run**, in Docker on WSL2, not repeated.
- **The last harness change** (freeing memory at exit) was exercised by the sanitizer re-run only; the plain and overflow-checked runs used the binary from before it. FFmpeg's tests were last run at the end of the broken-variant stage, before the final `demux-build.sh` (same sources).
- **Integration.** Done after the pilot: `build.sh` adds the finished demuxers to the main tree, `fate.sh` without arguments runs their tests, and the `demux-*.sh` scripts work in the main tree when `FFSAFE_DEMUX_WORK` is not set. Checked once in the main tree: build, detection as `au_rs` with score 100, FFmpeg tests 6 of 6, 60 s x 4 processes of fuzz (1,355,456 cases, clean), and decoder work mode (`results/main-tree-integration-check.txt`). The self-test, sanitizer, overflow, broken-variant and benchmark scripts were not run in the main tree.
- **Not compared:** log messages; `AVFormatContext.probe_score` through `avformat_open_input` itself (the fuzzer probes with `av_probe_input_buffer2` and opens by name; `ffprobe` showed 100 once); programs, chapters and attached pictures beyond their counts.
- **Not tested:** allocation failures; files over 4 MB (so no annotation or packet larger than that); demuxer options and `AVFormatContext` flags other than the defaults; several threads; seeking with a stream index other than 0 or -1 (out of range is the caller's fault and reads out of bounds in generic code); non-x86 and 32-bit builds.
- **Visible difference by design:** `iformat->name` is `au_rs`, so `ffprobe` prints `format_name=au_rs`. Nothing in FFmpeg tests the name `au`.
- **The muxer** in `au.c` is untouched.
- **Layout to revisit:** `pcm.rs` and `rescale.rs` live in the AU crate; a second raw-audio demuxer should move them to a shared crate.

## What WAV would involve

`wavdec.c` is 1030 lines plus `riffdec.c` (326), against 190 for AU's demuxer half. What I measured or read:

- **I/O shape.** 106 avio calls in `wavdec.c` and 43 in `riffdec.c`; 62 of them are seeks, skips, position or size queries or end-of-file tests. AU's header has none of those. The state machine needs more request kinds (skip, seek, tell, size, read a little-endian field with or without an end-of-file test) and must reproduce the chunk loop's order of calls exactly; the two-request protocol here is the idea, not the implementation.
- **Two demuxers in one file** (`wav` and `w64`), 21 chunk tags, RF64/BW64 with `ds64`, big-endian RIFX.
- **Probe.** `wav_probe` returns the maximum or one less depending on the file, so the demotion expression must cover every return, and a score of 99 demoted to 98 must still beat the formats it was meant to beat. Check that first.
- **Options.** `ignore_length` and `max_size`: the port needs a private class and context, and the fuzzer must set options (it sets none today).
- **Things outside the file format that the C demuxer calls:** `ff_get_wav_header` with the large RIFF codec tag table, extradata and channel masks (extradata is compared by the fuzzer but AU never produced any); `ff_read_riff_info` and `bext` metadata; ID3v2 in `id3 ` chunks (`id3v2.c`, 1270 lines: decide whether it stays C behind the shim); S/PDIF and DTS detection inside PCM data, which probes other formats and can hand packets to another demuxer; an SMV video stream (a second stream, interleaving, its own seek); XMA2; cue points as chapters.
- **Generic index and parsers.** `AVFMT_GENERIC_INDEX` and `need_parsing` for some codecs mean packets pass through parsers and index entries are created; the fuzzer compares only the index size today.
- **Reuse.** `pcm.rs` and `rescale.rs` as they are; the scripts, the in-memory I/O, the comparison and its self-test as they are, plus new comparisons (chapters, index entries) each with a planted difference.
- **Tests.** About 436 lines of `tests/fate/*.mak` mention wav, against 5 for AU: expect hundreds of FATE tests to go through the port and a long first-failure list (FLAC failed 23 of 36 on its first build for comparison).
- **Estimate.** 5 to 8 times the AU work: a core of 1500 to 2500 lines, a shim of 600 to 900, a generator of 500 or more that builds chunk trees. The risk is not the parsing but the I/O order at chunk boundaries and ends of files, and where to draw the line around ID3, S/PDIF and SMV. I would port RIFF `fmt `/`data` with metadata chunks first, leave ID3, S/PDIF and SMV calling the C code through the shim, and say so.
