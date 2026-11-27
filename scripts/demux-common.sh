# Sourced by the demux-*.sh scripts (all of which run inside the container).
# The demuxer counterpart of common.sh; it shares nothing with it, so that
# decoder work and demuxer work cannot disturb each other.
#
# Every ported demuxer has a description in scripts/demuxers/NAME.sh. A
# demuxer NAME consists of rust/NAME-demux-core, the FFI module
# rust/ffsafe-ffi/src/demux_NAME.rs (cargo feature demux-NAME),
# shim/demux/NAME_rs.c and harness/demux_NAME.c, and registers as NAME_rs.
#
# Where the demux-*.sh scripts work:
#   /build                  the main tree (the default): build.sh puts every
#                           finished demuxer there, next to the finished
#                           decoders, and these scripts use its FFmpeg
#                           build, Rust library and harness directory
#   /build/w/demux-NAME     with FFSAFE_DEMUX_WORK=NAME: that demuxer and
#                           the finished ones, for working on one. The tree
#                           starts as a copy of the main FFmpeg tree, so it
#                           also holds the finished decoder ports.
# A demuxer that is still being worked on has STATUS=wip in its description
# file, which keeps it out of the main tree and of the others' trees.
# What these scripts create has names of its own (files/, demuxfuzz*,
# demuxbench, demux-mutants/, ffmpeg-asan-demux/), so in the main tree they
# do not collide with what the decoder scripts create.
#
# Environment:
#   FFSAFE_DEMUX_WORK=NAME  see above
#   FFSAFE_JOBS=N           parallel make jobs (default: all CPUs)
#   FFSAFE_CPU=N            CPU the benchmarks are pinned to (default 6)
PROJ=/proj
BASE=/build
EVERY_DEMUXER=$(cd "$PROJ/scripts/demuxers" && ls ./*.sh | sed 's|^\./||; s|\.sh$||' | tr '\n' ' ')
ALL_DEMUXERS=""
for d in $EVERY_DEMUXER; do
    [ "$d" = "${FFSAFE_DEMUX_WORK:-}" ] && continue
    grep -q '^STATUS=wip' "$PROJ/scripts/demuxers/$d.sh" || ALL_DEMUXERS="$ALL_DEMUXERS $d"
done
if [ -n "${FFSAFE_DEMUX_WORK:-}" ]; then
    [ -f "$PROJ/scripts/demuxers/$FFSAFE_DEMUX_WORK.sh" ] || { echo "FFSAFE_DEMUX_WORK: unknown demuxer $FFSAFE_DEMUX_WORK"; exit 3; }
    ROOT=$BASE/w/demux-$FFSAFE_DEMUX_WORK
    ALL_DEMUXERS="$FFSAFE_DEMUX_WORK$ALL_DEMUXERS"
else
    ROOT=$BASE
    ALL_DEMUXERS=${ALL_DEMUXERS# }
fi
mkdir -p "$ROOT"
SRC=$ROOT/ffmpeg
SAMPLES=$BASE/samples
FILES=$ROOT/files
HARNESS=$ROOT/harness
export CARGO_TARGET_DIR=$ROOT/rust-target
RUSTLIB=$CARGO_TARGET_DIR/release/libffsafe_ffi.a
# As in common.sh: FFmpeg is configured with this relative path, and
# LIBLINK is a symlink to wherever this tree's Rust library is built.
LIBLINK=ffsafe-lib
RUSTLIB_REL=$LIBLINK/libffsafe_ffi.a
SYSLIBS="-lgcc_s -lutil -lrt -lpthread -lm -ldl"
JOBS=${FFSAFE_JOBS:-$(nproc)}
BENCH_CPU=${FFSAFE_CPU:-6}

# The cargo features of this build: the demuxers, and the decoder ports
# that the FFmpeg tree has registered (their shims need their symbols),
# except decoders still being worked on (STATUS=wip; the main tree has only
# a placeholder for those). In the main tree this is the list common.sh
# builds, so both families of scripts build the same library.
cargo_features() { # FFmpeg source tree
    local feat="" d
    for d in $ALL_DEMUXERS; do feat="$feat,demux-$d"; done
    for d in $(grep -oE "ff_[a-z0-9]+_rs_decoder" "$1/libavcodec/allcodecs.c" 2>/dev/null | sed 's/^ff_//; s/_rs_decoder$//' | sort -u); do
        grep -q '^STATUS=wip' "$PROJ/scripts/codecs/$d.sh" 2>/dev/null && continue
        feat="$feat,$d"
    done
    echo "--no-default-features --features ${feat#,}"
}

# The harness sources for the demuxers of this build.
demux_harness_sources() {
    local d
    echo "$PROJ/harness/common.c"
    echo "$PROJ/harness/demux_common.c"
    for d in $ALL_DEMUXERS; do
        [ -f "$PROJ/harness/demux_$d.c" ] && echo "$PROJ/harness/demux_$d.c"
    done
}

load_demuxer() { # name -> sets DEMUXER and the variables from its description
    DEMUXER=$1
    C_DEMUXER="" CONFIG="" C_SOURCE="" C_PROBE_DEMOTE="" C_PROBE_DEMOTE_LINES=1
    FATE="" FATE_SAMPLES="" FUZZ_SEEDS="" BENCH_FILES="" BENCH_OPEN_FILES=""
    ASAN_DECODERS="" ASAN_EXTRA="" MUTANTS=()
    make_files() { :; }
    [ -f "$PROJ/scripts/demuxers/$1.sh" ] || { echo "unknown demuxer $1 (have: $EVERY_DEMUXER)"; exit 3; }
    . "$PROJ/scripts/demuxers/$1.sh"
}

# Add demuxer ports to an FFmpeg source tree: copy the shim into
# libavformat, declare the demuxer, add the object file, and take the C
# demuxer's probe down so that the port is the one FFmpeg picks.
#
# Why the last step: av_probe_input_format3 takes the demuxer with the
# highest probe score and treats two demuxers with the same score as "no
# format". Port and original would always tie. So the description file
# gives a sed expression (C_PROBE_DEMOTE) that lowers every score the C
# demuxer's probe returns by one, applied here to the build copy of its
# source (C_SOURCE); the pristine clone is never touched. The port keeps
# the original scores, so what a caller sees by default is what stock
# FFmpeg gives; the C demuxer stays available by name (-f NAME), where the
# probe is not consulted.
#
# Prints "changed" if the tree needs configure again.
add_demuxers() { # source tree, demuxer names...
    local tree=$1 d n
    shift
    for d in "$@"; do
        load_demuxer "$d"
        cmp -s "$PROJ/shim/demux/${d}_rs.c" "$tree/libavformat/${d}_rs.c" ||
            cp "$PROJ/shim/demux/${d}_rs.c" "$tree/libavformat/${d}_rs.c"
        if ! grep -q "ff_${d}_rs_demuxer" "$tree/libavformat/allformats.c"; then
            sed -i "s/^extern const FFInputFormat  *ff_${C_DEMUXER}_demuxer;/extern const FFInputFormat  ff_${d}_rs_demuxer;\n&/" "$tree/libavformat/allformats.c"
            sed -i "0,/^OBJS-\$(CONFIG_${CONFIG}_DEMUXER) .*/s//OBJS-\$(CONFIG_${CONFIG}_RS_DEMUXER) += ${d}_rs.o\n&/" "$tree/libavformat/Makefile"
            grep -q "ff_${d}_rs_demuxer" "$tree/libavformat/allformats.c" && grep -q "${d}_rs.o" "$tree/libavformat/Makefile" ||
                { echo "could not register ${d}_rs" >&2; exit 1; }
            echo changed
        fi
        if [ -n "$C_PROBE_DEMOTE" ]; then
            # Always from the pristine file, so the result does not depend
            # on what an earlier run left.
            sed "$C_PROBE_DEMOTE" "$PROJ/ffmpeg/libavformat/$C_SOURCE" >"$tree/libavformat/$C_SOURCE.demoted"
            n=$(diff "$PROJ/ffmpeg/libavformat/$C_SOURCE" "$tree/libavformat/$C_SOURCE.demoted" | grep -c '^>' || true)
            [ "$n" = "$C_PROBE_DEMOTE_LINES" ] ||
                { echo "probe demotion of $C_SOURCE changed $n lines, expected $C_PROBE_DEMOTE_LINES" >&2; exit 1; }
            if cmp -s "$tree/libavformat/$C_SOURCE.demoted" "$tree/libavformat/$C_SOURCE"; then
                rm "$tree/libavformat/$C_SOURCE.demoted"
            else
                mv "$tree/libavformat/$C_SOURCE.demoted" "$tree/libavformat/$C_SOURCE"
            fi
        fi
    done
}

# Point a tree's library symlink at this build's Rust library.
link_rustlib() { # source tree
    ln -sfn "$CARGO_TARGET_DIR/release" "$1/$LIBLINK"
}

# After the Rust library changed: make does not know that the programs
# depend on it.
relink() { # source tree
    (cd "$1" && rm -f ffmpeg ffmpeg_g ffprobe ffprobe_g libavformat/tests/seek && make -j"$JOBS" 2>&1)
}

HARNESS_LIBS() { # source tree, Rust library
    echo "$1/libavformat/libavformat.a $1/libavcodec/libavcodec.a $1/libswresample/libswresample.a $1/libavutil/libavutil.a $2 $SYSLIBS"
}
