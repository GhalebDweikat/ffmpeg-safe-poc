#!/bin/bash
# Runs inside the container. Tests the fuzzer's comparison itself: for
# every kind of difference the fuzzer knows how to plant (a changed stream
# duration, one flipped packet byte, an extra metadata entry, ...), it runs
# the fuzzer with that one thing altered on the port's side just before
# the comparison and requires the run to end in a MISMATCH. A comparison
# that silently skips something shows up here as MISSED.
#   demux-selftest.sh DEMUXER [SECS_PER_KIND]
set -uo pipefail
. /proj/scripts/demux-common.sh
load_demuxer "${1:?demuxer}"
SECS=${2:-20}

seeds=""
for f in $FUZZ_SEEDS; do
    [ -s "$FILES/$DEMUXER/$f" ] && seeds="$seeds $FILES/$DEMUXER/$f"
done
T=$(mktemp -d)
cd "$T"
caught=0; total=0
for p in $("$HARNESS/demuxfuzz" "$DEMUXER" perturbations); do
    total=$((total + 1))
    out=$(FFSAFE_DEMUX_PERTURB=$p "$HARNESS/demuxfuzz" "$DEMUXER" 11 "$SECS" $seeds 2>&1 | head -n 1)
    case "$out" in
    MISMATCH*)
        caught=$((caught + 1))
        printf "%-24s caught: %s\n" "$p" "$(echo "$out" | grep -oE "case=[0-9]+|what=\"[^\"]*\"" | tr '\n' ' ')"
        ;;
    *)  printf "%-24s MISSED: %s\n" "$p" "$out" ;;
    esac
done
echo "comparison self-test: $caught of $total planted differences reported"
cd /
rm -rf "$T"
[ "$caught" = "$total" ]
