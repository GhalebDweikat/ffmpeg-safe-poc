#!/bin/bash
# Runs inside the container (FFSAFE_WORK=mjpeg). For every FATE test of the
# mjpeg description: how many packets mjpeg_rs decoded in Rust, how many it
# handled in Rust without a picture, and how many it gave to the C decoder.
# The shim appends these counts to the file named by FFSAFE_MJPEG_STATS each
# time a decoder is closed. A test with no counts never opened mjpeg_rs
# (its decoder uses mjpegdec.c directly, or it only copies packets).
#   bash /proj/results/mjpeg-fate-shares.sh > /proj/results/mjpeg-fate-shares.txt
set -uo pipefail
. /proj/scripts/common.sh
load_codec mjpeg
cd "$SRC"
D=$ROOT/stats
rm -rf "$D"
mkdir -p "$D"
printf "%-40s %-5s %12s %14s %10s  %s\n" test result rust_frames rust_no_frame delegated side
for t in $FATE_REAL $FATE_ENC; do
    if FFSAFE_MJPEG_STATS="$D/$t.txt" make "$t" SAMPLES="$SAMPLES" >/dev/null 2>&1; then r=PASS; else r=FAIL; fi
    if [ -s "$D/$t.txt" ]; then
        tr ' ' '\n' <"$D/$t.txt" | awk -F= -v t="$t" -v r="$r" '
            { s[$1] += $2 }
            END {
                side = s["delegated"] == 0 ? "rust" : (s["rust_frames"] + s["rust_no_frame"] == 0 ? "c" : "mixed")
                printf "%-40s %-5s %12d %14d %10d  %s\n", t, r, s["rust_frames"], s["rust_no_frame"], s["delegated"], side
            }'
    else
        printf "%-40s %-5s %12s %14s %10s  %s\n" "$t" "$r" - - - "not through mjpeg_rs"
    fi
done
