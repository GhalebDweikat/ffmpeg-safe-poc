#!/bin/bash
# Runs inside the container. Builds the Rust library with the demuxer
# ports, adds each one to a copy of the FFmpeg source as the demuxer
# "NAME_rs" (see add_demuxers in demux-common.sh for how it becomes the
# default), and builds FFmpeg. This is for the tree of a demuxer being
# worked on (FFSAFE_DEMUX_WORK=NAME), which starts as a copy of the main
# one, so build that first (build.sh). Without FFSAFE_DEMUX_WORK there is
# nothing separate to build: build.sh puts the finished demuxers into the
# main tree itself, and this script just runs it.
set -euo pipefail
. /proj/scripts/demux-common.sh
[ -n "${FFSAFE_DEMUX_WORK:-}" ] || exec env -u FFSAFE_WORK bash "$PROJ/scripts/build.sh"

echo "== FFmpeg: copy source and add the demuxers ($ROOT)"
if [ ! -f "$SRC/configure" ]; then
    [ -x "$BASE/ffmpeg/ffmpeg" ] || { echo "build the main tree first (build.sh)"; exit 1; }
    cp -a "$BASE/ffmpeg" "$SRC"
fi
CARGO_FEATURES=$(cargo_features "$SRC")

echo "== Rust: unit tests and static library ($CARGO_FEATURES)"
cd "$PROJ/rust"
for d in $ALL_DEMUXERS; do
    cargo test --release -p "$d-demux-core" 2>&1 | grep -E "^test .*FAILED|test result|^error|^warning: unused" || true
done
cargo test --release -p ffsafe-ffi $CARGO_FEATURES 2>&1 | grep -E "^test .*FAILED|test result|^error" || true
cargo build --release -p ffsafe-ffi $CARGO_FEATURES 2>&1 | grep -E "^error|^warning|Finished" -A 12 | head -n 60
ls -l "$RUSTLIB"

link_rustlib "$SRC"
changed=$(add_demuxers "$SRC" $ALL_DEMUXERS)
grep "_rs_demuxer" "$SRC/libavformat/allformats.c"
for d in $ALL_DEMUXERS; do
    load_demuxer "$d"
    [ -z "$C_PROBE_DEMOTE" ] || diff "$PROJ/ffmpeg/libavformat/$C_SOURCE" "$SRC/libavformat/$C_SOURCE" || true
done

cd "$SRC"
if [ -n "$changed" ] || [ ! -f config.h ] || ! grep -q "$RUSTLIB_REL" ffbuild/config.mak; then
    echo "== FFmpeg: configure"
    ./configure --disable-doc --disable-autodetect \
        --extra-libs="$RUSTLIB_REL $SYSLIBS" | tail -n 4
fi

echo "== FFmpeg: make"
relink "$SRC" | grep -E "warning: .*_rs\.c|error|Error|_rs\.c:" || true
ls -l ffmpeg
./ffmpeg -hide_banner -demuxers | grep -E " ($(echo $ALL_DEMUXERS | tr ' ' '|'))(_rs)? "
