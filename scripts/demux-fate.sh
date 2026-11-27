#!/bin/bash
# Runs inside the container. Runs FFmpeg's own tests that demux a ported
# format, unmodified. Because the port wins the probe, these tests read
# their files with the Rust code. First it shows which demuxer FFmpeg
# picks for a file of the format when it is not told (the first file of
# FUZZ_SEEDS, made by demux-harness.sh).
#   demux-fate.sh [DEMUXER ...]     (default: every ported demuxer)
set -uo pipefail
. /proj/scripts/demux-common.sh

cd "$SRC"
total_fail=0
for d in ${@:-$ALL_DEMUXERS}; do
    load_demuxer "$d"
    for f in $FATE_SAMPLES; do
        mkdir -p "$SAMPLES/$(dirname "$f")"
        [ -s "$SAMPLES/$f" ] || curl -fsSL "https://fate-suite.ffmpeg.org/$f" -o "$SAMPLES/$f"
    done
    first="$FILES/$d/${FUZZ_SEEDS%% *}"
    if [ -s "$first" ]; then
        echo "== $d: demuxer FFmpeg picks by default, and the C one by name"
        ./ffprobe -v error -show_entries format=format_name,probe_score -of csv "$first" </dev/null
        ./ffprobe -v error -f "$C_DEMUXER" -show_entries format=format_name -of csv "$first" </dev/null
    fi
    pass=0; fail=0
    for t in $FATE; do
        if make "$t" SAMPLES="$SAMPLES" >"/tmp/demux-$t.log" 2>&1 </dev/null; then
            echo "PASS $t"; pass=$((pass + 1))
        else
            echo "FAIL $t"; tail -n 12 "/tmp/demux-$t.log"; fail=$((fail + 1))
        fi
    done
    echo "FATE $d: $pass passed, $fail failed"
    total_fail=$((total_fail + fail))
done
exit $((total_fail > 0))
