#!/bin/bash
# Runs inside the container. Benchmarks FFmpeg's C demuxer against the Rust
# port, pinned to one CPU, on files held in memory: packets per second over
# the large files of BENCH_FILES, and opens per second (header parsing) for
# BENCH_OPEN_FILES.
#   demux-bench.sh DEMUXER [PASSES] [CPU]
set -uo pipefail
. /proj/scripts/demux-common.sh
load_demuxer "${1:?demuxer}"

PASSES=${2:-31}
CPU=${3:-$BENCH_CPU}

row() { # file, what
    local line
    line=$(taskset -c "$CPU" "$HARNESS/demuxbench" "$DEMUXER" "$FILES/$DEMUXER/$1" "$PASSES" "$2") || { echo "$1: $line"; return; }
    get() { echo "$line" | tr ' ' '\n' | grep "^$1=" | cut -d= -f2; }
    printf "%-28s %-8s %10s %9s %12s %12s %8s %8s\n" "$1" "$(get what)" "$(get bytes)" "$(get count)" \
        "$(get c_per_s)" "$(get rs_per_s)" "$(get rs_over_c_median)" "$(get rs_over_c_min)"
}

printf "%-28s %-8s %10s %9s %12s %12s %8s %8s\n" file what bytes count "C per s" "Rust per s" "Rust/C" "(min)"
for f in $BENCH_FILES; do row "$f" packets; done
for f in $BENCH_OPEN_FILES; do row "$f" open; done
echo "Rust/C is the ratio of times (median of $PASSES passes, and of the fastest passes): below 1 the port is faster."
