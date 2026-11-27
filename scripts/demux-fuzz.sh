#!/bin/bash
# Runs inside the container. Differential fuzz of one demuxer's Rust port
# against the C demuxer: PROCS processes, SECS seconds each, every one on
# generated files, random bytes and mutations of the demuxer's seed files.
#   demux-fuzz.sh DEMUXER [SECS] [PROCS] [HARNESS_BINARY] [FIRST_SEED]
# Process i runs with seed FIRST_SEED + i (default 1000), so a second run
# with another FIRST_SEED covers new ground. A mismatching file is kept in
# $ROOT/fuzz.
set -uo pipefail
. /proj/scripts/demux-common.sh
load_demuxer "${1:?demuxer}"

SECS=${2:-180}
PROCS=${3:-6}
BIN=${4:-$HARNESS/demuxfuzz}
FIRST=${5:-1000}
LOGS=$(mktemp -d)
cd "$LOGS"

seeds=""
for f in $FUZZ_SEEDS; do
    [ -s "$FILES/$DEMUXER/$f" ] && seeds="$seeds $FILES/$DEMUXER/$f"
done
[ -n "$seeds" ] || echo "no seed files (run demux-harness.sh): generated input only"

# One fuzz process, in its own directory. Output is capped at 1 MB, and the
# process is killed if it overruns its time. gcc 12's AddressSanitizer
# runtime sometimes crashes in a loop before main() ("DEADLYSIGNAL" with no
# other output); that is a toolchain fault, so such a start is retried.
run_one() { # number, harness arguments...
    local i=$1 attempt
    shift
    mkdir -p "p$i"
    for attempt in 1 2 3 4 5 6; do
        (cd "p$i" && timeout -s KILL $((SECS + 120)) "$BIN" "$DEMUXER" "$@" 2>&1 | head -c 1000000 >"../p-$i.log")
        if grep -q "^RESULT\|MISMATCH" "p-$i.log" || ! grep -q "DEADLYSIGNAL" "p-$i.log"; then
            return
        fi
    done
    echo "SANITIZER_NEVER_STARTED $*" >"p-$i.log"
}

for i in $(seq 1 "$PROCS"); do
    run_one "$i" $((FIRST + i)) "$SECS" $seeds &
done
wait

echo "demuxer: $DEMUXER; processes: $PROCS, ${SECS}s each, seeds $((FIRST + 1)) to $((FIRST + PROCS)); seed files: $(echo $seeds | wc -w)"
# Anything that is not a clean RESULT line is a finding.
# (Collected first and tested afterwards: as a pipeline condition, "head"
# closing early makes grep fail under pipefail, and more than 60 lines of
# findings would then be reported as none.) A process that did not end
# with a clean RESULT line is a finding too.
findings=$(grep -hv "^RESULT .*mismatches=0 panics=0$" ./p-*.log | head -n 60 || true)
clean=$(cat ./p-*.log | grep -c "^RESULT .*mismatches=0 panics=0$" || true)
if [ -n "$findings" ] || [ "$clean" != "$PROCS" ]; then
    echo "$findings"
    echo "FINDINGS ABOVE ($clean of $PROCS processes ended with a clean RESULT line)"
    mkdir -p "$ROOT/fuzz"
    for i in $(seq 1 "$PROCS"); do
        [ -f "p$i/mismatch-demux.bin" ] && cp "p$i/mismatch-demux.bin" "$ROOT/fuzz/mismatch-seed$((FIRST + i)).bin" &&
            echo "kept $ROOT/fuzz/mismatch-seed$((FIRST + i)).bin"
    done
else
    echo "no mismatches, no panics, no sanitizer reports"
fi
cat ./p-*.log | awk '
    /^RESULT/ {
        for (i = 2; i <= NF; i++) {
            split($i, kv, "=")
            if (kv[2] ~ /^[0-9]+$/ && kv[1] != "seed") {
                if (!(kv[1] in sum)) order[++n] = kv[1]
                sum[kv[1]] += kv[2]
            }
        }
        runs++
    }
    END {
        printf "clean runs: %d\n", runs
        for (i = 1; i <= n; i++) printf "%-28s %.0f\n", order[i], sum[order[i]]
    }'
cd /
rm -rf "$LOGS"
