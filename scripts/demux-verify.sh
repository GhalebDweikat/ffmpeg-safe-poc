#!/bin/bash
# Runs inside the container. Every check for one demuxer, with the raw
# output saved under results/ (as demux-NAME-*.txt) and a short summary
# printed.
#   demux-verify.sh NAME [FUZZ_SECS] [ASAN_SECS] [STEPS]
# STEPS is any of: fate selftest fuzz asan overflow mutants bench (default:
# all but bench, which wants an otherwise idle machine). Fuzz steps use 6
# processes.
set -uo pipefail
. /proj/scripts/demux-common.sh
d=${1:?demuxer}
FUZZ_SECS=${2:-180}
ASAN_SECS=${3:-90}
STEPS=${4:-fate selftest fuzz asan overflow mutants}
R=$PROJ/results
S=$PROJ/scripts
summary() { # step, file
    echo "$1: $(grep -E "^no mismatches|FINDINGS|^MISMATCH|ERROR: |runtime error|SANITIZER|panicked" "$2" | head -n 3 | tr '\n' ' ') $(grep -E "^(clean runs|cases|packets|seeks) " "$2" | tr -s ' ' | tr '\n' ' ')"
}

for step in $STEPS; do
    case $step in
    fate)
        bash "$S/demux-fate.sh" "$d" >"$R/demux-$d-fate.txt" 2>&1
        grep -E "^FATE|^FAIL|^format" "$R/demux-$d-fate.txt"
        ;;
    selftest)
        bash "$S/demux-selftest.sh" "$d" >"$R/demux-$d-selftest.txt" 2>&1
        grep -E "MISSED|^comparison" "$R/demux-$d-selftest.txt"
        ;;
    fuzz)
        bash "$S/demux-fuzz.sh" "$d" "$FUZZ_SECS" 6 >"$R/demux-$d-fuzz.txt" 2>&1
        summary fuzz "$R/demux-$d-fuzz.txt"
        ;;
    asan)
        bash "$S/demux-asan.sh" "$d" "$ASAN_SECS" 6 >"$R/demux-$d-fuzz-asan.txt" 2>&1
        summary asan "$R/demux-$d-fuzz-asan.txt"
        ;;
    overflow)
        bash "$S/demux-overflow.sh" "$d" "$ASAN_SECS" 6 >"$R/demux-$d-fuzz-overflow-checks.txt" 2>&1
        summary overflow "$R/demux-$d-fuzz-overflow-checks.txt"
        ;;
    mutants)
        bash "$S/demux-mutants.sh" "$d" >"$R/demux-$d-mutants.txt" 2>&1
        cat "$R/demux-$d-mutants.txt"
        ;;
    bench)
        bash "$S/demux-bench.sh" "$d" 31 >"$R/demux-$d-bench.txt" 2>&1
        cat "$R/demux-$d-bench.txt"
        ;;
    esac
done
