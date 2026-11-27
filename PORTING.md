# Porting a decoder

How to add one more FFmpeg decoder to this project. The four finished ports are the worked examples: `cinepak` for a decoder that keeps state between frames, `v210` for one with SIMD, `msrle` for palettes and several bit depths, `rpza` for the simplest case.

## The files of a port

For a decoder called `NAME`:

| File | What it is | Size in the examples |
|---|---|---|
| `rust/NAME-core/` | The decoder. `#![forbid(unsafe_code)]`, no dependencies. All bitstream parsing and every sample write. | 260 to 430 lines of code |
| `rust/ffsafe-ffi/src/NAME.rs` | C entry points. Turns (pointer, length) pairs into slices, catches panics. The only place `unsafe` is allowed. | 60 to 95 |
| `shim/NAME_rs.c` | FFmpeg glue: registers `NAME_rs`, gets the frame from FFmpeg, calls Rust, maps the result to FFmpeg return codes. Never reads packet bytes or writes samples. | about 105 |
| `harness/codec_NAME.c` | Packet generators for the fuzzer and the benchmark (a `CodecOps`, see `harness/common.h`). | 80 to 210 |
| `scripts/codecs/NAME.sh` | FFmpeg's tests for the decoder, the samples they need, test clips, broken variants. | about 25 |
| `notes/NAME.md` | What happened: versions and their speed, C behaviour that had to be copied, bugs found, what is not covered. | |
| `results/NAME-*` | Raw output of every check, and the earlier versions of the Rust. | |

A new decoder also needs one line each in `rust/Cargo.toml` (workspace member), `rust/ffsafe-ffi/Cargo.toml` (feature and dependency), `rust/ffsafe-ffi/src/lib.rs` (`mod`), and `harness/common.h` and `harness/common.c` (the `ops_NAME` declaration and list entry).

## Rules

1. **Bit-exact with the C decoder, through the libavcodec API.** Same return codes from `avcodec_send_packet` and `avcodec_receive_frame`, same frames: format, size, flags, picture type, colour properties, every visible sample, the palette; for audio the sample format, sample count, sample rate, channel layout and every sample. This includes damaged input: where the C decoder outputs a partly decoded frame, so does the port; where it rejects a packet, so does the port, with the same error code.
2. **No `unsafe` in the core crate, no dependencies, and it must not panic on any input.** A panic is caught at the FFI boundary and reported as `FFSAFE_PANIC`, which the fuzzer counts as a failure.
3. **Rust sees only what a caller can see.** The shim passes the packet and the visible part of each plane (`stride * (rows - 1) + visible row length`). Where the C decoder writes into row padding or into rows below the picture, the port drops those writes, and reproduces any effect they have on visible samples.
4. **The comparison is not weakened to make a port pass.** If the C decoder's output depends on something a caller cannot control (uninitialised memory, a read past the packet, undefined behaviour), write it down in `notes/NAME.md` with a way to reproduce it, and keep the fuzzer away from exactly that input and nothing more (see the height restriction in `harness/codec_v210.c`). That is a finding, not a failure.
5. **Single-threaded.** The ports do not split a frame across threads, and all comparisons and benchmarks run both decoders with one thread. Do not declare threading capabilities the port does not implement (v210 keeps frame threading because there it costs nothing).
6. **SIMD only through safe intrinsics.** Inside a function marked `#[target_feature(enable = "avx2")]` the value-only intrinsics of `core::arch::x86_64` are safe to call, so the core crate can still forbid `unsafe`. The one `unsafe` call of that function goes in the FFI module behind `is_x86_feature_detected!`. Keep a portable version, a unit test that the two agree, and a test hook so the fuzzer runs both (see `v210`). The machine has AVX2 but not AVX-512. Try plain Rust first: three of the four finished ports needed no intrinsics.
7. **The pristine FFmpeg clone in `ffmpeg/` is never edited.** Read the C there; the build works on a copy.

## The loop

Everything runs inside the Docker container (`ffsafe`); the project is mounted at `/proj` and build output goes to the volume at `/build`.

```bash
docker exec ffsafe bash /proj/scripts/build.sh            # Rust library + FFmpeg with every port
docker exec ffsafe bash /proj/scripts/fate.sh NAME        # FFmpeg's own tests, port as the default decoder
docker exec ffsafe bash /proj/scripts/harness.sh          # fuzzer, benchmark, test clips
docker exec ffsafe bash /proj/scripts/iterate.sh NAME     # rebuild Rust, unit tests, 8 s fuzz gate, benchmark
docker exec ffsafe bash /proj/scripts/fuzz.sh NAME 180 6  # long differential fuzz
docker exec ffsafe bash /proj/scripts/asan.sh NAME 90 4   # same under AddressSanitizer + UBSan
docker exec ffsafe bash /proj/scripts/mutants.sh NAME     # deliberately broken variants
docker exec ffsafe bash /proj/scripts/bench.sh NAME 31    # benchmark table only
```

1. **Read the C decoder completely**, including the helpers it calls (bit readers, VLC tables, DSP functions and their x86 assembly in `libavcodec/x86/`), the FATE tests that cover it (`grep -rn NAME tests/fate/`), and how it is registered (capabilities, options, pixel or sample formats).
2. **Write the description file** `scripts/codecs/NAME.sh` first: `C_DECODER`, `CONFIG`, `FATE_REAL` (tests on real samples), `FATE_ENC` (tests that go through FFmpeg's encoder, if it has one), `FATE_SAMPLES` (paths under `fate-suite.ffmpeg.org`, the first being a file of this codec), and `make_clips` (benchmark clips made with FFmpeg's encoder via `enc`, real samples via `real`; names starting with `seed-` are small clips used only as fuzz seeds, listed in `FUZZ_SEEDS`). If the clips are not in AVI or QuickTime, set `DEMUXERS` (and `PARSERS`) so the sanitizer build can read them. The NUT container (`.nut`) holds any codec.
3. **Straight port.** Port the C as directly as you can, without optimising. Write a few unit tests as you go (hand-made packets, edge sizes). Save a copy as `results/NAME-lib-v1-straight-port.rs` (or a directory, for a crate with several files).
4. **FFmpeg's tests** (`fate.sh NAME`). They must all pass with the port as the default decoder. Save the output as `results/NAME-fate.txt`.
5. **Harness.** Write `harness/codec_NAME.c`: `config` picks the stream parameters for a fuzz case, `gen` writes one mostly valid packet (it must set `b->n` itself), `synth` builds single-path streams for the benchmark where that makes sense. For bitstreams too complex to generate by hand, a simple generator plus real packets as seeds is fine; the fuzzer mutates both. Use `fixup` to repair checksums after mutation, and `options`/`setup` for decoder options. Sizes matter: cover odd sizes, 1-pixel pictures, and rows that exactly fill the stride.
6. **Differential fuzz** (`iterate.sh NAME 0` for a quick gate, `fuzz.sh` for long runs). Every mismatch is either a bug in the port or behaviour of the C decoder to be copied. A mismatch prints the seed and case number, saves the packet as `mismatch.bin`, and is reproducible by running `difffuzz NAME SEED SECONDS` again with the same seed.
7. **Benchmark** (`bench.sh`). The table gives decode time per frame for C and Rust and their ratio, per path and per clip. Save the first one as `results/NAME-bench-v1.txt`.
8. **Optimise** until every row is at parity (Rust/C at or below about 1.05; run-to-run variation is up to 10%). After every change the fuzz gate must pass again. What worked before: keep a slice of the current row instead of recomputing offsets; write fixed-size chunks (`as_chunks_mut`, `first_chunk`, `split_first_chunk`) so bounds checks disappear; build pixels in 32- or 64-bit words; do arithmetic in the narrowest type so the compiler vectorises it; avoid reading back what was just written with a different width (store-to-load stalls). Save each kept version in `results/`.
9. **Final checks.** `fate.sh` again, a long fuzz (`results/NAME-fuzz.txt`), the sanitizer fuzz (`results/NAME-fuzz-asan.txt`), the final benchmark (`results/NAME-bench-final.txt`), and broken variants: put five or six one-line bugs in `MUTANTS` in the description file (wrong constant, off-by-one, a skipped branch, a copied C quirk removed), run `mutants.sh`, and save the table as `results/NAME-mutants.txt`. A variant no check catches is either a gap in the fuzzer's generator, to be fixed, or equivalent code, to be explained.
10. **Write `notes/NAME.md`.**

## Several decoders at once

Each decoder can be built in its own tree, so several can be worked on at the same time without sharing a build:

```bash
docker exec -e FFSAFE_WORK=NAME -e FFSAFE_JOBS=6 -e FFSAFE_CPU=4 ffsafe bash /proj/scripts/build.sh
```

`FFSAFE_WORK=NAME` makes every script use `/build/w/NAME` (a copy of the main FFmpeg tree, its own Rust target directory, harness, clips and sanitizer build) and build only that decoder plus the finished ones. A decoder that is still being worked on has `STATUS=wip` in its description file, which keeps it out of the others' builds. `FFSAFE_JOBS` limits `make`, `FFSAFE_CPU` is the CPU benchmarks are pinned to. In this mode, touch only the files of your own decoder.

## Things that have gone wrong before

- Shell scripts must have LF line endings.
- A unit test packet that happened to have a special size took a different decoder path than intended. Check which path a test really exercises.
- FFmpeg's tests passing means little on its own: they passed with a real bug in the v210 port, because none of their sizes reached it. The differential fuzzer has caught every deliberately broken variant so far; FFmpeg's tests about half.
- Benchmarking a stream that makes the decoder log an error times the logging. The benchmark sets the log level to quiet, but check that a synthetic stream is valid.
- The C decoders bound some writes by the frame's stride, not its width, and some write blocks that stick out past the end of a row. Both show up as fuzz mismatches at sizes where the row exactly fills the stride.
- gcc 12's AddressSanitizer sometimes dies in a "DEADLYSIGNAL" loop before `main`; `fuzz.sh` retries those starts.

# Porting a demuxer

How to add an FFmpeg demuxer. Everything above about decoders is assumed; this part says what is different. The worked example is Sun AU: `notes/au-demux.md`.

A demuxer port follows the decoder loop with three differences. The thing compared is a session, not a packet: open, then reads and seeks in any order. The I/O belongs to the shim, so the Rust core is a state machine that asks for bytes. And two demuxers cannot both claim a file, so the port needs a way to win FFmpeg's probe.

## The files of a port

For a demuxer called `NAME` (demuxer names have their own namespace: `tta` and `flac` exist as decoders too, so everything is called `NAME-demux`, `demux_NAME` or `demux-NAME`):

| File | What it is | Size for AU |
|---|---|---|
| `rust/NAME-demux-core/` | Everything that depends on the bytes of the file: probe decision, header, stream parameters, metadata, packet sizes, seek arithmetic. `#![forbid(unsafe_code)]`, no dependencies, no I/O. | 460 lines of code (320 for AU, 140 for the PCM and rescale helpers), 500 of tests |
| `rust/ffsafe-ffi/src/demux_NAME.rs` | C entry points (cargo feature `demux-NAME`). The only `unsafe`. Refuses lengths above `isize::MAX`, catches panics and counts them. | 290, and a 70-line test |
| `shim/demux/NAME_rs.c` | The `FFInputFormat` `NAME_rs`. Does the I/O with avio calls, creates streams and packets, copies what Rust decided into FFmpeg's structures. Never looks at file bytes. | 305 |
| `harness/demux_NAME.c` | File generator for the fuzzer (a `DemuxOps`, see `harness/demux.h`). | 190 |
| `scripts/demuxers/NAME.sh` | The C demuxer's names, the probe demotion, FFmpeg's tests, seed and benchmark files, broken variants. | 60 |
| `notes/NAME-demux.md`, `results/demux-NAME-*` | What happened, and the raw output of every check. | |

A new demuxer also needs one line each in `rust/Cargo.toml` (workspace member), `rust/ffsafe-ffi/Cargo.toml` (feature and dependency, two lines), `rust/ffsafe-ffi/src/lib.rs` (`mod`), `harness/demux.h` and `harness/demux_common.c` (the `dops_NAME` declaration and list entry). Create the crate before listing it in the workspace: a member that does not exist breaks every cargo call in the checkout, including other people's.

## Rules

The decoder rules apply (bit-exact, no `unsafe` and no panic in the core, the comparison is not weakened, `ffmpeg/` is never edited), with these in place of the ones about frames:

1. **Same as the C demuxer for everything a caller can see, through the libavformat API.** The probe score; the result of `avformat_open_input`; the streams and every field of their codec parameters; time base, start time, duration; stream and format metadata, in order; every packet (stream, size, bytes, pts, dts, duration, flags, position); every return code, including the ones for damaged and truncated files; where a seek lands and what is read after it.
2. **Same I/O.** A caller also sees what the demuxer does to its `AVIOContext`: the position after a header was refused, whether a byte past the end was read (it reads as zero, and sets the end-of-file flag), how often its read callback ran. So the shim makes the same avio calls in the same order as the C demuxer. If the C code reads a field with four `avio_r8` calls and no end-of-file test, so does the shim; if it tests `avio_feof` before every byte, so does the shim.
3. **Rust decides, the shim reads.** The core is a state machine without I/O: each step returns "read `n` bytes this way and give them to me", "done" or "error". The shim executes the reads and passes the bytes on unseen. Reading packet payload with `av_get_packet` is I/O; choosing its size is not, so the size comes from Rust.
4. **Values that live in FFmpeg's structures are read at the time of use.** The C helpers compute packet sizes and seek targets from the stream's `codecpar` at every call, so a caller (or `avformat_find_stream_info`) that changes it changes the result. The shim passes the current values to Rust at every call; the core does not keep its own copy of them.
5. **Every (pointer, length) the shim hands over is computed in signed arithmetic and checked** (`buf_size < 0` is refused before the cast), and the FFI module refuses any length above `isize::MAX` or above what the step asked for.

## How the port becomes the default

`av_probe_input_format3` takes the demuxer with the highest probe score and treats a tie as "no format", so the port and the original cannot both keep their score. The build lowers the C demuxer's score by one point, in the build copy only, with a sed expression from the description file (`C_SOURCE`, `C_PROBE_DEMOTE`, `C_PROBE_DEMOTE_LINES`); `add_demuxers` in `scripts/demux-common.sh` applies it to the pristine file, checks that exactly the expected number of lines changed, and installs the result. The port returns the original scores, so by default a caller gets what stock FFmpeg gives (`probe_score` included). The C demuxer stays available by name (`-f NAME`, `av_find_input_format`), where no probe runs. `harness/demux_NAME.c` states the same demotion (`c_probe_demoted`) and the fuzzer requires exactly that difference between the two scores, on every case.

Two things to check for a new format: that the format's name is not tested anywhere in FFmpeg (`grep -rn '"NAME"' libavformat fftools`; `iformat->name` is `NAME_rs` when the port is used), and that every `return` of the C probe with a non-zero score is covered by the sed expression.

## The loop

Everything runs in the container. While a demuxer is being ported, put `STATUS=wip` in its description file and work with `FFSAFE_DEMUX_WORK=NAME`: every `demux-*.sh` script then uses `/build/w/demux-NAME`, a copy of the main FFmpeg tree with its own Rust target directory, harness, files and sanitizer build, holding that demuxer and the finished ones. When it is finished, remove the `STATUS` line: `build.sh` then adds the demuxer to the main tree with the finished decoders, its cargo feature becomes part of every build's Rust library (`FINISHED_DEMUXERS` in `scripts/common.sh`), `fate.sh` without arguments runs its tests after the decoders', and the `demux-*.sh` scripts without `FFSAFE_DEMUX_WORK` work in the main tree (`/build/ffmpeg`, `/build/harness`, `/build/rust-target`; what they create there has names of its own: `/build/files`, `demuxfuzz*`, `demuxbench`, `/build/demux-mutants`, `/build/ffmpeg-asan-demux`).

```bash
E="docker exec -e FFSAFE_DEMUX_WORK=NAME -e FFSAFE_JOBS=12 ffsafe bash /proj/scripts"
$E/demux-build.sh               # Rust library, FFmpeg with NAME_rs, probe demotion
$E/demux-harness.sh             # fuzzer, benchmark, seed and benchmark files
$E/demux-fate.sh NAME           # FFmpeg's own tests, port as the default demuxer
$E/demux-selftest.sh NAME       # does the fuzzer's comparison notice each kind of difference?
$E/demux-fuzz.sh NAME 180 6     # differential fuzz
$E/demux-asan.sh NAME 90 6      # same under AddressSanitizer + UBSan
$E/demux-overflow.sh NAME 120 6 # same against Rust built with overflow checks
$E/demux-mutants.sh NAME        # deliberately broken variants
$E/demux-bench.sh NAME 31       # packets per second and opens per second, C and Rust
$E/demux-verify.sh NAME         # all of the above but the benchmark, output saved in results/
```

1. **Read the C demuxer completely**, with every helper it calls, down to the avio calls. Write down, for each read: which avio function, how many bytes, and what happens at the end of the file. Write down every value it stores in FFmpeg's structures and the arithmetic type it was computed in (the AU bit rate is a 32-bit unsigned product; that is part of the behaviour). Find the tests: `grep -rn NAME tests/fate/`, including the `seek` and `lavf` lists that name formats without a file extension.
2. **Write the description file** `scripts/demuxers/NAME.sh`: `C_DEMUXER`, `CONFIG`, the probe demotion, `FATE`, `FATE_SAMPLES` (paths under `fate-suite.ffmpeg.org`), `ASAN_DECODERS` (the decoders `avformat_find_stream_info` would use), and `make_files` (seed files for the mutation fuzzer in `FUZZ_SEEDS`, large files in `BENCH_FILES`, files for the open benchmark in `BENCH_OPEN_FILES`; made with FFmpeg's muxer via `enc`, or real samples via `real`).
3. **Port.** The core first, with unit tests that drive the state machine the way the shim will, including the end of the file at every stage. Run them once in a debug build (`cargo test -p NAME-demux-core`), where overflow panics. Then the FFI module and the shim.
4. **FFmpeg's tests** (`demux-fate.sh`). The script first shows which demuxer FFmpeg picks for a file of the format.
5. **Harness.** `harness/demux_NAME.c`: `gen` writes one mostly valid file: every codec the format can hold, edge values in every field, sizes that do not match the file, truncation. `interesting` lists byte values that matter. The fuzzer adds mutation, random bytes and the I/O conditions itself.
6. **Self-test of the comparison** (`demux-selftest.sh`). For each kind of difference the fuzzer can plant (40 at present) it must report a mismatch. If a new format sets something the fuzzer does not compare yet (chapters, programs, attached pictures, index entries), add the comparison and a planted difference for it in `harness/demuxfuzz.c` first.
7. **Differential fuzz** (`demux-fuzz.sh`). A mismatch prints the seed, the case number, the kind of input, the I/O conditions, the call that differed and both values, and saves the file; `demuxfuzz NAME SEED SECONDS SEEDFILES...` with the same arguments reproduces it. Every mismatch is a bug in the port, behaviour of the C demuxer to be copied, or a fault in the C demuxer. For the last, write it up in `private/`, and keep the fuzzer away from exactly that input behind an environment switch.
8. **Sanitizers, overflow checks, broken variants, benchmark.** As for decoders. Put eight to ten one-line bugs in `MUTANTS`, at least one in each of: probe, header checks, each stored field with unusual arithmetic, metadata, packet size, seek. A variant the fuzzer misses is a gap in the generator until shown otherwise.
9. **A long fuzz before reporting** (15 minutes on 6 processes), with a `FIRST_SEED` different from the earlier runs.
10. **Write `notes/NAME-demux.md`.**

## What the fuzzer does (`harness/demuxfuzz.c`)

One case is one file and one session. The file is generated (40% of those mutated), random bytes, or a mutated seed file. The I/O conditions are drawn per case: seekable or not; file size known or not; reads that return everything, or at most 1 to 8 bytes, or at most 1 to 700 bytes (the length depends only on the position, so both demuxers see the same lengths); a buffer of 64 to 32768 bytes; in one case in 25 a read error at a random offset. Both demuxers get their own `AVIOContext` over the same bytes with the same conditions. In one case in 8 the file is first probed through the `AVIOContext` as `avformat_open_input` does when no format is named, and the port must be what is found; in one case in 8 `avformat_find_stream_info` is called after opening. Then up to 40 calls: `av_read_frame`, `av_seek_frame` (stream or default, any flags, timestamps from in range to `INT64_MIN` and `INT64_MAX`), `avformat_seek_file`, `avformat_flush`, and the caller changing `block_align`, `bit_rate`, `sample_rate`, the channel count or the codec id of the stream on both sides. After every call the whole visible state is compared again, the I/O state included.

## Things that are different from decoders, and went wrong here

- The fuzzer's first version probed only the port's side before opening and compared it with a C side that had not been probed. Probing reads ahead, so the two `AVIOContext`s were in different states and a backward seek on a non-seekable stream succeeded on one side only. Both sides must be prepared identically; then the I/O state can be compared exactly.
- A file that ends early is the normal case for a demuxer, not an error path. The header reader must be tested with the file ending at every byte, and the C code's behaviour there is often accidental (AU: a header cut after 23 bytes still opens, because the missing byte reads as zero).
- Speed is mostly not a question for a demuxer of raw audio: the time is in `av_get_packet`, which both sides call. Measure it once and say so.
- Unit tests catch most header mistakes at once; FFmpeg's tests catch few (their files are all valid, and all of one or two codecs).
- The first sanitizer run reported nothing useful and looked clean. The fuzzer did not free its seed files and packets at exit; LeakSanitizer then ends the process before standard output is flushed, so every process lost its RESULT line, and the script's test for findings (`grep | head | grep` under `pipefail`) took more than 60 lines of leak report for "none". Now the harness frees everything, and `demux-fuzz.sh` counts a process without a clean RESULT line as a finding. Read "clean runs" in every result file: it must equal the number of processes. (`scripts/fuzz.sh` for decoders has the same `grep | head | grep` test.)
- A deliberately broken variant that panics is worth having: it shows that a panic is caught at the FFI boundary and reaches the fuzzer as a failed case.
