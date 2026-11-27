# Sun/NeXT AU: a 24-byte header, an optional annotation field with
# metadata, then raw audio. The C demuxer is libavformat/au.c; its packets
# and seeking are libavformat/pcm.c.
C_DEMUXER=au
CONFIG=AU
# So that au_rs is what FFmpeg picks for an AU file (see add_demuxers in
# demux-common.sh): the one line of the build copy of au.c that returns the
# probe score returns one point less. harness/demux_au.c says the same
# (c_probe_demoted = 1), and the fuzzer requires exactly that difference.
C_SOURCE=au.c
C_PROBE_DEMOTE='s|^    return AVPROBE_SCORE_MAX;$|    return AVPROBE_SCORE_MAX - 1; /* ffsafe: one less, so that au_rs wins the probe */|'
C_PROBE_DEMOTE_LINES=1
# Every FATE test that demuxes AU: the two PCM codec tests that use AU as
# their container, the muxer/demuxer round trip, and the seek tests on the
# files those three leave behind.
FATE="fate-acodec-pcm-f32be fate-acodec-pcm-f64be fate-lavf-au fate-seek-acodec-pcm-f32be fate-seek-acodec-pcm-f64be fate-seek-lavf-au"
FATE_SAMPLES=""
# Decoders for the codecs AU can hold, so that avformat_find_stream_info
# does in the sanitizer build what it does in the full one.
ASAN_DECODERS="pcm_mulaw,pcm_alaw,pcm_s8,pcm_s16be,pcm_s24be,pcm_s32be,pcm_f32be,pcm_f64be,adpcm_g722,adpcm_g726le"
FUZZ_SEEDS="seed-mulaw.au seed-alaw.au seed-s8.au seed-s16.au seed-s24.au seed-s32.au seed-f32.au seed-f64.au seed-g722.au seed-g726.au seed-long-title.au"
BENCH_FILES="bench-mulaw-8k-mono.au bench-s16-44k-stereo.au"
BENCH_OPEN_FILES="seed-s16.au seed-mulaw.au seed-long-title.au"

make_files() {
    local tone="sine=frequency=440:sample_rate=8000:duration=2"
    local mix="sine=f=220:r=44100:d=1[a];anoisesrc=d=1:c=pink:r=44100:a=0.4:seed=5[b];[a][b]amix=inputs=2:normalize=0"
    # One real file per encoding FFmpeg's AU muxer writes. (It writes G.726
    # as encoding 23 only; 25, 26 and "7262" come from the generator.)
    enc seed-mulaw.au -f lavfi -i "$tone" -c:a pcm_mulaw -metadata title=Tone -metadata artist=ffsafe
    enc seed-alaw.au  -f lavfi -i "$tone" -c:a pcm_alaw
    enc seed-s8.au    -f lavfi -i "$tone" -ac 2 -c:a pcm_s8 -metadata album=Tests -metadata track=3 -metadata genre=Noise
    enc seed-s16.au   -f lavfi -i "$mix" -ac 2 -c:a pcm_s16be -metadata title="Mix of a tone and noise"
    enc seed-s24.au   -f lavfi -i "$mix" -t 0.5 -ac 1 -ar 48000 -c:a pcm_s24be
    enc seed-s32.au   -f lavfi -i "$mix" -t 0.3 -ac 6 -ar 22050 -c:a pcm_s32be
    enc seed-f32.au   -f lavfi -i "$mix" -t 0.5 -ac 2 -c:a pcm_f32be
    enc seed-f64.au   -f lavfi -i "$mix" -t 0.3 -ac 2 -ar 96000 -c:a pcm_f64be
    enc seed-g722.au  -f lavfi -i "$tone" -ar 16000 -ac 1 -c:a adpcm_g722
    enc seed-g726.au  -f lavfi -i "$tone" -ar 8000 -ac 1 -c:a adpcm_g726le -b:a 32k
    # An annotation longer than one read of the header reader.
    enc seed-long-title.au -f lavfi -i "$tone" -t 0.2 -c:a pcm_mulaw -metadata title="$(printf 'long title %.0s' $(seq 1 150))" -metadata genre=Long
    # Benchmark: many small packets (512 bytes each), and larger ones (16384).
    enc bench-mulaw-8k-mono.au    -f lavfi -i "sine=frequency=440:sample_rate=8000:duration=7200" -c:a pcm_mulaw
    enc bench-s16-44k-stereo.au   -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=600" -ac 2 -c:a pcm_s16be
}

# Deliberately broken variants: "name|sed expression for au-demux-core/src/*.rs".
MUTANTS=(
    "probe: zero channel count accepted|s/header\[4\.\.\]\.chunks_exact(4)/header[4..20].chunks_exact(4)/"
    "data size -1 not taken as unknown|s/duration: if self.data_size != -1 {/duration: if true {/"
    "bit rate not wrapped at 32 bits|s/bit_rate: i64::from(channels.wrapping_mul(rate).wrapping_mul(bps_u)),/bit_rate: i64::from(channels) * i64::from(rate) * i64::from(bps),/"
    "G.726 block size times channels|s/block_align: if ba != 0 { ba } else {/block_align: if false { ba } else {/"
    "channel limit off by one|s/channels >= (i32::MAX \/ (BLOCK_SIZE \* bps >> 3)) as u32/channels > (i32::MAX \/ (BLOCK_SIZE * bps >> 3)) as u32/"
    "annotation: newline does not end a value|s/if c == 0 || c == b'\\\\n' {/if c == 0 {/"
    "annotation: keys compared with case|s/k.as_bytes().eq_ignore_ascii_case(&self.key)/k.as_bytes() == \&self.key[..]/"
    "packet size not a power of two|s/1i32 << log2(n as u32)/n/"
    "seek: header size not added|s/Some(SeekTarget { pos: pos.wrapping_add(data_offset), dts })/Some(SeekTarget { pos, dts })/"
    "seek: timestamp not rounded to nearest|s|r = c / 2;|r = 0;|"
    # Not a wrong result but a panic, to check that one is caught at the
    # FFI boundary and reported by the fuzzer.
    "panic when 7 annotation bytes are left|s/let n = (self.remaining as usize).min(MAX_READ);/let n = (self.remaining as usize).min(MAX_READ); assert!(n != 7);/"
)
