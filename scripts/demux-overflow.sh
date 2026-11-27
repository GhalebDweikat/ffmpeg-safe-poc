#!/bin/bash
# Runs inside the container. Release builds of Rust let integer overflow
# and over-wide shifts wrap silently; a port that relies on that by
# accident can still differ from C on rare input. This builds the Rust
# library with overflow checks and debug assertions on (so such an
# operation panics, which the fuzzer reports), runs one demuxer's unit
# tests in a debug build, and runs the demuxer fuzzer against the checked
# library.
#   demux-overflow.sh DEMUXER [SECS] [PROCS] [FIRST_SEED]
set -uo pipefail
. /proj/scripts/demux-common.sh
load_demuxer "${1:?demuxer}"
SECS=${2:-120}
PROCS=${3:-6}
FIRST=${4:-5000}
T=$ROOT/rust-target-checked
CARGO_FEATURES=$(cargo_features "$SRC")

cd "$PROJ/rust"
echo "== unit tests, debug build"
CARGO_TARGET_DIR=$T cargo test -p "$DEMUXER-demux-core" 2>&1 | grep -E "^test .*FAILED|test result|panicked|^error"
echo "== library with overflow checks"
CARGO_TARGET_DIR=$T RUSTFLAGS="-C overflow-checks=on -C debug-assertions=on" \
    cargo build --release -p ffsafe-ffi $CARGO_FEATURES 2>&1 | grep -E "^error|Finished"
gcc -O2 -I"$SRC" "$PROJ/harness/demuxfuzz.c" $(demux_harness_sources) \
    $(HARNESS_LIBS "$SRC" "$T/release/libffsafe_ffi.a") -o "$HARNESS/demuxfuzz-checked" || exit 1
bash "$PROJ/scripts/demux-fuzz.sh" "$DEMUXER" "$SECS" "$PROCS" "$HARNESS/demuxfuzz-checked" "$FIRST"
