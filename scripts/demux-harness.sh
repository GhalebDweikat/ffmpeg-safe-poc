#!/bin/bash
# Runs inside the container. Builds the demuxer fuzzer and benchmark
# against the FFmpeg build tree, and makes each demuxer's test files.
#   demux-harness.sh [build-only]
set -euo pipefail
. /proj/scripts/demux-common.sh

mkdir -p "$HARNESS"
for h in demuxfuzz demuxbench; do
    gcc -O2 -Wall -I"$SRC" "$PROJ/harness/$h.c" $(demux_harness_sources) $(HARNESS_LIBS "$SRC" "$RUSTLIB") -o "$HARNESS/$h"
done
[ "${1:-}" = build-only ] && exit 0
ls -l "$HARNESS"

ff="$SRC/ffmpeg -hide_banner -loglevel error -y"
enc() { # output name, ffmpeg input and encoder arguments...
    local out="$FILES/$DEMUXER/$1"; shift
    [ -s "$out" ] || $ff "$@" "$out" </dev/null || { rm -f "$out"; echo "could not make $out"; }
}
real() { # FATE sample path, output name
    [ -s "$FILES/$DEMUXER/$2" ] || cp "$SAMPLES/$1" "$FILES/$DEMUXER/$2"
}
for d in $ALL_DEMUXERS; do
    load_demuxer "$d"
    mkdir -p "$FILES/$d"
    make_files
    echo "== $d files"
    ls -l "$FILES/$d" | awk 'NR > 1 { print $5, $9 }'
done
