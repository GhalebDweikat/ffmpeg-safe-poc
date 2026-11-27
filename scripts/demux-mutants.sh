#!/bin/bash
# Runs inside the container. Checks that the checks have teeth: builds the
# deliberately broken variants of one demuxer's Rust core (listed in its
# description file) and records which test layer notices each one. The
# good library is restored afterwards.
#   demux-mutants.sh DEMUXER [FUZZ_SECS]
set -uo pipefail
. /proj/scripts/demux-common.sh
load_demuxer "${1:?demuxer}"
FUZZ_SECS=${2:-10}
CARGO_FEATURES=$(cargo_features "$SRC")

WORK=$ROOT/demux-mutants
rm -rf "$WORK"
mkdir -p "$WORK"
cp "$RUSTLIB" "$WORK/good.a"
restore() {
    cp "$WORK/good.a" "$RUSTLIB"
    relink "$SRC" >/dev/null
}
trap restore EXIT

# The variants are built without link-time optimisation: the code is the
# same, and each one then compiles in seconds.
export CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16

fate() { (cd "$SRC" && make "$1" SAMPLES="$SAMPLES" >/dev/null 2>&1 </dev/null); }
fate_group() { # test names -> the tests that fail, or "missed"
    local t r=""
    [ -n "$1" ] || { echo "-"; return; }
    for t in $1; do fate "$t" || r="$r ${t#fate-}"; done
    [ -n "$r" ] && echo "caught:$r" || echo "missed"
}
seeds=""
for f in $FUZZ_SEEDS; do
    [ -s "$FILES/$DEMUXER/$f" ] && seeds="$seeds $FILES/$DEMUXER/$f"
done

echo "columns: variant | Rust unit tests | FFmpeg's tests | differential fuzz (${FUZZ_SECS} s, one process)"
for m in "${MUTANTS[@]}"; do
    name=${m%%|*}
    expr=${m#*|}
    rm -rf "$WORK/src"
    rsync -a --exclude target "$PROJ/rust/" "$WORK/src/"
    files=$(find "$WORK/src/$DEMUXER-demux-core/src" -name "*.rs" | sort)
    before=$(cat $files | md5sum)
    sed -i "$expr" $files
    if [ "$before" = "$(cat $files | md5sum)" ]; then
        echo "$name | mutation did not apply"
        continue
    fi
    if ! (cd "$WORK/src" && CARGO_TARGET_DIR="$WORK/target" cargo build --release -p ffsafe-ffi $CARGO_FEATURES >"$WORK/build.log" 2>&1); then
        echo "$name | variant does not compile"
        continue
    fi

    # (Not a pipeline: with pipefail, a failing "cargo test" would hide grep's answer.)
    (cd "$WORK/src" && CARGO_TARGET_DIR="$WORK/target" cargo test --release -p "$DEMUXER-demux-core" >"$WORK/unit.log" 2>&1)
    if grep -q "test result: FAILED" "$WORK/unit.log"; then
        unit="caught ($(grep -c "^test .* ... FAILED" "$WORK/unit.log") tests)"
    else
        unit=missed
    fi

    cp "$WORK/target/release/libffsafe_ffi.a" "$RUSTLIB"
    relink "$SRC" >/dev/null
    tests=$(fate_group "$FATE")

    gcc -O2 -I"$SRC" "$PROJ/harness/demuxfuzz.c" $(demux_harness_sources) \
        $(HARNESS_LIBS "$SRC" "$RUSTLIB") -o "$WORK/demuxfuzz"
    out=$(cd "$WORK" && ./demuxfuzz "$DEMUXER" 7 "$FUZZ_SECS" $seeds | head -n 1)
    case "$out" in
    RESULT*) fuzz=missed ;;
    *) fuzz="caught: $(echo "$out" | grep -oE "case=[0-9]+|what=\"[^:\"]*" | tr '\n' ' ')" ;;
    esac

    echo "$name | $unit | $tests | $fuzz"
done

restore
trap - EXIT
echo "-- good library restored; FFmpeg's tests again:"
for t in $FATE; do
    fate "$t" && echo "PASS $t" || echo "FAIL $t"
done
