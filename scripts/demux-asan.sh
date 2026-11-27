#!/bin/bash
# Runs inside the container. Builds a second, minimal FFmpeg with
# AddressSanitizer and UndefinedBehaviorSanitizer on all the C code (the
# original demuxers, the shims, libavformat's I/O and packet handling),
# links the same Rust library, and runs the demuxer fuzzer for one demuxer
# under it.
#   demux-asan.sh DEMUXER [SECS] [PROCS] [FIRST_SEED]
set -euo pipefail
. /proj/scripts/demux-common.sh

DEMUXER_ARG=${1:?demuxer}
SECS=${2:-90}
PROCS=${3:-6}
FIRST=${4:-3000}
ASRC=$ROOT/ffmpeg-asan-demux
SAN="-fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer"

# FFmpeg cannot build out of tree next to a configured tree, so this build
# gets its own copy of the pristine source with the same demuxers added.
if [ ! -f "$ASRC/configure" ]; then
    mkdir -p "$ASRC"
    rsync -a --exclude .git "$PROJ/ffmpeg/" "$ASRC/"
fi
link_rustlib "$ASRC"
changed=$(add_demuxers "$ASRC" $ALL_DEMUXERS)
demuxers="" decoders="" extra=""
for d in $ALL_DEMUXERS; do
    load_demuxer "$d"
    demuxers="$demuxers,$C_DEMUXER,${d}_rs"
    [ -n "$ASAN_DECODERS" ] && decoders="$decoders,$ASAN_DECODERS"
    extra="$extra $ASAN_EXTRA"
done
[ -n "$decoders" ] && extra="$extra --enable-decoder=${decoders#,}"

cd "$ASRC"
want="$demuxers|$extra"
if [ -n "$changed" ] || [ ! -f config.h ] || [ "$(cat .ffsafe-config 2>/dev/null)" != "$want" ]; then
    # configure runs sanitized test programs, and gcc 12's sanitizer runtime
    # sometimes loops printing "DEADLYSIGNAL" before main (see
    # demux-fuzz.sh). So configure gets a time limit and a log size limit,
    # and is tried again.
    rm -f .ffsafe-config config.h
    for attempt in 1 2 3 4 5 6 7 8; do
        if (ulimit -f 400000
            timeout -s KILL 300 ./configure --disable-doc --disable-autodetect --disable-programs \
                --disable-everything --disable-x86asm --disable-stripping \
                --enable-demuxer="${demuxers#,}" --enable-protocol=file $extra \
                --extra-cflags="$SAN -g" --extra-ldflags="$SAN" \
                --extra-libs="$RUSTLIB_REL $SYSLIBS" >/tmp/demux-asan-configure.$$ 2>&1); then
            tail -n 2 /tmp/demux-asan-configure.$$
            echo "$want" >.ffsafe-config
            break
        fi
        rm -f ffbuild/config.log
        echo "configure attempt $attempt did not finish; trying again"
    done
    rm -f /tmp/demux-asan-configure.$$
    [ -f .ffsafe-config ] || { echo "configure never finished"; exit 1; }
fi
make -j"$JOBS" 2>&1 | grep -E "error|Error" || true

LIBS="libavformat/libavformat.a libavcodec/libavcodec.a libavutil/libavutil.a $RUSTLIB $SYSLIBS"
mkdir -p "$HARNESS"
gcc -O1 -g $SAN -Wall -I"$ASRC" "$PROJ/harness/demuxfuzz.c" $(demux_harness_sources) \
    $LIBS -o "$HARNESS/demuxfuzz-asan"
ls -l "$HARNESS/demuxfuzz-asan"

export ASAN_OPTIONS=detect_leaks=1
bash "$PROJ/scripts/demux-fuzz.sh" "$DEMUXER_ARG" "$SECS" "$PROCS" "$HARNESS/demuxfuzz-asan" "$FIRST"
