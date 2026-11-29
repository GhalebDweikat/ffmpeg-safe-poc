# MJPEG (Motion JPEG), which also decodes .jpg files. The port takes
# Huffman-coded sequential and progressive 8-bit pictures of one, three or
# four components and hands everything else to FFmpeg's C decoder (see
# notes/mjpeg.md), so the tests below include
# every FATE test that decodes JPEG data in any form: those that go through
# mjpeg_rs, and those of the decoders that use mjpegdec.c in their own way
# (JPEG-LS, AMV, THP, SP5X, SMV, MxPEG, MJPEG-B, Media 100, TIFF).
C_DECODER=mjpeg
CONFIG=MJPEG
FATE_REAL="fate-jpg-12bpp fate-jpg-jfif fate-jpg-rgb-baseline fate-jpg-rgb-progressive fate-jpg-rgb-221 fate-jpg-rgb-1 fate-jpg-rgb-2 fate-jpg-rgb-3 fate-jpg-rgb-4 fate-jpg-rgb-5 fate-jpg-exif-autorotate fate-jpg-exif-rotation-override fate-exif-image-jpg fate-exif-image-embedded fate-exif-image-tiff fate-cover-art-ape fate-cover-art-flac fate-cover-art-m4a fate-cover-art-ogg fate-cover-art-wma fate-cover-art-wma-id3 fate-cover-art-wma-metadatalib fate-cover-art-wv fate-mjpeg-ticket3229 fate-avid-meridian fate-avid-interlaced fate-id3v2-priv fate-id3v2-invalid-tags fate-id3v2-utf16-bom fate-smjpeg-demux fate-jpegls-2bpc fate-jpegls-3bpc fate-jpegls-5bpc fate-jpegls-7bpc fate-jpegls-ilv0-rst fate-jpegls-ilv1-rst fate-amv fate-thp fate-sp5x fate-smvjpeg fate-mxpeg fate-mjpegb fate-media100"
FATE_ENC="fate-vsynth1-mjpeg fate-vsynth2-mjpeg fate-vsynth3-mjpeg fate-vsynth_lena-mjpeg fate-vsynth1-mjpeg-422 fate-vsynth2-mjpeg-422 fate-vsynth3-mjpeg-422 fate-vsynth_lena-mjpeg-422 fate-vsynth1-mjpeg-444 fate-vsynth2-mjpeg-444 fate-vsynth3-mjpeg-444 fate-vsynth_lena-mjpeg-444 fate-vsynth1-mjpeg-trell fate-vsynth2-mjpeg-trell fate-vsynth3-mjpeg-trell fate-vsynth_lena-mjpeg-trell fate-vsynth1-mjpeg-huffman fate-vsynth2-mjpeg-huffman fate-vsynth3-mjpeg-huffman fate-vsynth_lena-mjpeg-huffman fate-vsynth1-mjpeg-trell-huffman fate-vsynth2-mjpeg-trell-huffman fate-vsynth3-mjpeg-trell-huffman fate-vsynth_lena-mjpeg-trell-huffman fate-vsynth1-ljpeg fate-vsynth2-ljpeg fate-vsynth3-ljpeg fate-vsynth_lena-ljpeg fate-vsynth1-jpegls fate-vsynth2-jpegls fate-vsynth3-jpegls fate-vsynth_lena-jpegls fate-vsynth1-amv fate-vsynth2-amv fate-vsynth3-amv fate-vsynth_lena-amv fate-lavf-jpg fate-lavf-smjpeg fate-seek-lavf-jpg fate-seek-vsynth_lena-mjpeg fate-seek-vsynth_lena-ljpeg fate-seek-vsynth_lena-jpegls"
FATE_SAMPLES="mjpeg/mjpeg_field_order.avi jpg/12bpp.jpg jpg/20242.jpg jpg/Landscape_5.jpg jpg/george-insect-rgb-baseline.jpg jpg/george-insect-rgb-progressive.jpg jpg/george-insect-rgb-xyb.jpg jpg/jpg-8930-1.jpg jpg/jpg-8930-2.jpg jpg/jpg-8930-3.jpg jpg/jpg-8930-4.jpg jpg/jpg-8930-5.jpg exif/image_small.jpg exif/embedded_small.mp3 exif/image_small.tiff cover_art/Californication_cover.wma cover_art/Owner-iTunes_9.0.3.15.m4a cover_art/cover_art.flac cover_art/luckynight_cover.ape cover_art/luckynight_cover.wv cover_art/ogg_vorbiscomment_cover.opus cover_art/wma_with_ID3_APIC_trimmed.wma cover_art/wma_with_metadata_library_object_tag_trimmed.wma avid/avid_ntsc_interlaced.avi avid/avidmeridianntsc.mov smjpeg/scenwin.mjpg id3v2/id3v2_priv.mp3 id3v2/invalid-tags.mp3 audio-reference/yo.raw-short.wav wav/200828-005.wav jpegls/128.jls jpegls/32.jls jpegls/4.jls jpegls/8.jls jpegls/ilv0_rst.jls jpegls/ilv1_rst.jls amv/MTV_high_res_320x240_sample_Penguin_Joke_MTV_from_WMV.amv thp/pikmin2-opening1-partial.thp sp5x/sp5x_problem.avi smv/clock.smv mxpeg/m1.mxg mjpegb/mjpegb_part.mov mjpegb/media100.mov lena.pnm"
# Two seed files only: with the generated-stream processes that keeps a
# fuzz run within the eight processes this port may use.
FUZZ_SEEDS="seed-mix.avi seed-real3.avi"
SYNTH_SIZE=1280x720
SYNTH_FRAMES=12

# Several clips or pictures joined into one AVI stream, packets copied, so
# that one fuzz process mutates packets of every kind in turn (the decoder
# takes size and layout from each packet).
join() { # output name, parts (clips of this codec, or sample paths)...
    local out=$1 list="$CLIPS/$CODEC/$1.txt" p
    shift
    [ -s "$CLIPS/$CODEC/$out" ] && return
    : >"$list"
    for p in "$@"; do
        case "$p" in
        seed-*|ycck-*|cmyk-*) echo "file '$CLIPS/$CODEC/$p'" >>"$list" ;;
        *)      echo "file '$SAMPLES/$p'" >>"$list" ;;
        esac
    done
    enc "$out" -f concat -safe 0 -i "$list" -map 0:v:0 -c copy -tag:v MJPG
    rm -f "$list"
}

# A picture of four components, which FFmpeg's encoder cannot write: one
# frame of the photograph, converted to CMYK and coded by ImageMagick
# (libjpeg-turbo). ImageMagick always writes YCCK, with an Adobe segment
# that says so (transform 2); for a name beginning with "cmyk" that byte is
# set to 0 afterwards, so that the decoder takes the same four components
# for CMYK (the colours are then wrong; the decoder's work is that for a
# CMYK file).
four() { # output name, size, convert arguments...
    local out="$CLIPS/$CODEC/$1" size=$2 src=/tmp/ffsafe-four-$$.ppm at
    shift 2
    [ -s "$out" ] && return
    $ff -f rawvideo -pix_fmt yuv420p -s 352x288 -i "$SRC/tests/data/vsynth2.yuv" \
        -vf "scale=${size/x/:}" -frames:v 1 "$src" &&
        convert "$src" -colorspace CMYK "$@" "$out" || { rm -f "$out"; echo "could not make $out"; }
    rm -f "$src"
    [ -s "$out" ] || return 0
    case "$(basename "$out")" in
    cmyk-*|seed-cmyk-*)
        at=$(grep -abo Adobe "$out" | cut -d: -f1 | sed -n 1p)
        printf '\0' | dd of="$out" bs=1 seek=$((at + 11)) conv=notrunc status=none ;;
    esac
}

make_clips() {
    local ts="testsrc2=rate=30:size" mb="mandelbrot=rate=30:size" mj="-c:v mjpeg"
    local photo="-f rawvideo -pix_fmt yuv420p -s 352x288 -i $SRC/tests/data/vsynth2.yuv"
    # Benchmark clips: every subsampling FFmpeg's encoder writes, at 720p or
    # larger, at high, medium and low quality; a photographic clip; MPEG
    # range (the encoder then writes the comment "CS=ITU601").
    enc 420-testsrc2-720p-q3.avi    -f lavfi -i "$ts=1280x720" -frames:v 24 -pix_fmt yuvj420p $mj -q:v 3
    enc 422-testsrc2-720p-q3.avi    -f lavfi -i "$ts=1280x720" -frames:v 24 -pix_fmt yuvj422p $mj -q:v 3
    enc 444-testsrc2-720p-q3.avi    -f lavfi -i "$ts=1280x720" -frames:v 24 -pix_fmt yuvj444p $mj -q:v 3
    enc 420-testsrc2-1080p-q12.avi  -f lavfi -i "$ts=1920x1080" -frames:v 12 -pix_fmt yuvj420p $mj -q:v 12
    enc 420-mandelbrot-720p-q2.avi  -f lavfi -i "$mb=1280x720" -frames:v 24 -pix_fmt yuvj420p $mj -q:v 2 -huffman optimal
    enc 422-mandelbrot-720p-q6.avi  -f lavfi -i "$mb=1280x720" -frames:v 24 -pix_fmt yuvj422p $mj -q:v 6
    enc 420-photo-1408x1152-q4.avi  $photo -vf scale=1408:1152 -frames:v 16 -pix_fmt yuvj420p $mj -q:v 4
    enc 444-photo-1408x1152-q2.avi  $photo -vf scale=1408:1152 -frames:v 12 -pix_fmt yuvj444p $mj -q:v 2 -huffman optimal
    enc 420-mpeg-range-720p-q4.avi  $photo -vf scale=1280:720 -frames:v 16 -pix_fmt yuv420p -color_range mpeg -strict unofficial $mj -q:v 4
    # Real pictures (.jpg) of FFmpeg's test suite that the port decodes.
    real jpg/20242.jpg                      real-jfif-photo.jpg
    real jpg/george-insect-rgb-baseline.jpg real-rgb-baseline.jpg
    real jpg/Landscape_5.jpg                real-exif-landscape.jpg
    # The one progressive picture of the test suite (64x43, RGB). Larger
    # progressive pictures are made by the harness from the photo clips
    # above (bench "paths" prog-photo-*).
    rm -f "$CLIPS/$CODEC/delegated-progressive.jpg"
    real jpg/george-insect-rgb-progressive.jpg real-rgb-progressive.jpg
    # Pictures FFmpeg stretches after decoding (64x64 and 64x43, progressive).
    real jpg/jpg-8930-1.jpg                 real-stretch-h2.jpg
    real jpg/jpg-8930-4.jpg                 real-stretch-rgb-h4.jpg
    real jpg/george-insect-rgb-xyb.jpg      real-stretch-rgb-hv.jpg
    # Four components, from ImageMagick: YCCK with every component at full
    # size (its default), with all but the first at half size (what its
    # -sampling-factor 2x2 gives), with only the chroma at half size
    # (libjpeg's own default for YCCK), progressive; and CMYK.
    four ycck-photo-444.jpg      1408x1152 -quality 90
    four ycck-photo-k-half.jpg   1408x1152 -quality 85 -sampling-factor 2x2
    four ycck-photo-420.jpg      1408x1152 -quality 85 -sampling-factor 2x2,1x1,1x1,2x2
    four ycck-photo-prog.jpg     1408x1152 -quality 85 -sampling-factor 2x2,1x1,1x1,2x2 -interlace Plane
    four cmyk-photo-444.jpg      1408x1152 -quality 90
    # Delegated to the C decoder: these rows only have to be no slower.
    real jpg/12bpp.jpg                         delegated-12bpp.jpg
    real mjpeg/mjpeg_field_order.avi           delegated-two-fields.avi

    # Parts of the fuzz seeds: small, odd sizes, every layout, default and
    # optimal Huffman tables, restart-free; lossless JPEG (not ported).
    enc seed-p1.avi -f lavfi -i "$ts=98x62"  -frames:v 4 -pix_fmt yuvj420p $mj -q:v 3
    enc seed-p2.avi -f lavfi -i "$ts=74x50"  -frames:v 4 -pix_fmt yuvj422p $mj -q:v 2 -huffman optimal
    enc seed-p3.avi -f lavfi -i "$mb=33x17"  -frames:v 4 -pix_fmt yuvj444p $mj -q:v 5
    enc seed-p4.avi -f lavfi -i "$ts=64x48"  -frames:v 4 -pix_fmt yuv420p -color_range mpeg -strict unofficial $mj -q:v 8
    enc seed-p5.avi -f lavfi -i "$ts=40x24"  -frames:v 3 -pix_fmt bgr24 -c:v ljpeg
    enc seed-p6.avi -f lavfi -i "$mb=98x62"  -frames:v 4 -pix_fmt yuvj420p $mj -q:v 1 -huffman optimal
    enc seed-p7.avi -f lavfi -i "$ts=40x24"  -frames:v 3 -pix_fmt yuvj420p -c:v ljpeg
    # Supported and unsupported packets alternate, as do sizes and layouts.
    join seed-mix.avi seed-p1.avi seed-p5.avi seed-p2.avi seed-p3.avi seed-p7.avi seed-p4.avi seed-p6.avi mjpeg/mjpeg_field_order.avi
    # Small pictures of four components for the second seed file.
    four seed-ycck-1.jpg 67x45 -quality 80 -sampling-factor 1x1
    four seed-ycck-2.jpg 50x38 -quality 70 -sampling-factor 2x2
    four seed-ycck-3.jpg 41x33 -quality 75 -sampling-factor 2x2,1x1,1x1,2x2 -interlace Plane
    four seed-cmyk-4.jpg 36x28 -quality 85 -sampling-factor 1x1
    four seed-cmyk-5.jpg 44x30 -quality 60 -sampling-factor 2x2,1x1,1x1,2x2
    # The smallest picture comes first: the stream then has its size, and no
    # later picture is "much lower than the stream" and taken for a field
    # of an interlaced picture, which would send it to the C decoder. (In
    # the seed file of milestones 1 to 3 the first picture was 538 rows
    # high, and most cases began with two delegated packets for that
    # reason.) The interlaced path has the two-field clip of seed-mix.
    rm -f "$CLIPS/$CODEC/seed-real.avi" "$CLIPS/$CODEC/seed-real2.avi"
    join seed-real3.avi seed-cmyk-4.jpg jpg/20242.jpg jpg/george-insect-rgb-progressive.jpg \
        jpg/george-insect-rgb-baseline.jpg seed-ycck-1.jpg jpg/12bpp.jpg exif/image_small.jpg \
        jpg/george-insect-rgb-xyb.jpg jpg/jpg-8930-1.jpg jpg/jpg-8930-2.jpg jpg/Landscape_5.jpg seed-ycck-2.jpg \
        jpg/jpg-8930-3.jpg jpg/jpg-8930-4.jpg seed-ycck-3.jpg jpg/jpg-8930-5.jpg seed-cmyk-5.jpg
}

# Deliberately broken variants: "name|sed expression for mjpeg-core/src/*.rs".
# Variants seven to nine and the fourteenth are in the logic that keeps the C decoder's state in step
# and decides what is delegated: they only show in sequences where the C
# decoder takes over after Rust-decoded packets, or the other way round.
MUTANTS=(
    "data end noticed one macroblock early|s/if rd.bits_left() < 0 {/if rd.bits_left() <= 0 {/"
    "DC predictor reset to a wrong value|s/last_dc = \[4 << 8; 4\];/last_dc = [4 << 7; 4];/"
    "zero run past the block end refused|s/^            rd.skip(len);$/            rd.skip(len); if i > 63 \&\& sym != 4096 { return Err(()); }/"
    "DC-only shortcut ignores the IDCT form|s/Idct::X86 => i32::from(v.wrapping_add(32)),/Idct::X86 => i32::from(v) + 32,/"
    "0xFF 0x01 taken for a stuffed byte|s/if x == 0 {/if x < 2 {/"
    "AVX2 IDCT: one constant wrong|s/m(x13, pair(W3, -W7)), m(x57, pair(W1, W5))/m(x13, pair(W3, -W7)), m(x57, pair(W3, W5))/"
    "new Huffman tables not passed on to C|s/st.huff_dirty\[class\]\[index\] = 1;/st.huff_dirty[class][index] = 0;/"
    "first-picture flag left set for C|s/^        st.first_picture = 0;$/        st.first_picture = st.first_picture;/"
    "picture begun earlier not left to C|s/\&\& st.got_picture == 0/\&\& st.got_picture >= 0/"
    "progressive: correction bit with the wrong sign|s/let add = (rd.get1(buf) \* ((i32::from(quant) ^ sign) - sign)).wrapping_shl(al);/let add = (rd.get1(buf) * i32::from(quant)).wrapping_shl(al);/"
    "progressive: end-of-band run one too long|s/\*eobrun = val - 1;/*eobrun = val;/"
    "progressive: refinement looks past the block's recorded end|s/let last = se.min(i32::from(\*last_nnz));/let last = se;/"
    "progressive: first coefficient clipped|s/^    block\[0\] = val as i16;$/    block[0] = (val as i32).clamp(-32768, 32767) as i16;/"
    "progressive picture left open not given to C|s/if scratch.got_picture != 0 \&\& scratch.progressive != 0 {/if scratch.got_picture != 0 \&\& scratch.progressive > 1 {/"
    "stretch: one row too few widened before heightening|s/let rows = if halved { (p.h + 1) >> 1 } else { p.h };/let rows = if halved { p.h >> 1 } else { p.h };/"
    "stretch: half-width row ends on the wrong sample|s/line\[w - 1\] = src\[(w - 1) \/ 2\];/line[w - 1] = src[(w - 2) \/ 2];/"
    "stretch: thirds rounded down|s/line\[index\] = ((sum + 1) \/ 3) as u8;/line[index] = (sum \/ 3) as u8;/"
    "stretch: quarter-width samples rounded to nearest|s/quad\[1\] = ((3 \* a + b) >> 2) as u8;/quad[1] = ((3 * a + b + 2) >> 2) as u8;/"
    "stretch: last row averaged where C copies it|s/if u != 2 \&\& (s1 == s2 || i == h - 1) {/if u != 2 \&\& s1 == s2 {/"
    "stretch: two-thirds rows taken as halves|s/let s1 = i \* u \/ (u + 1);/let s1 = i \/ 2;/"
    "stretch skipped when the picture has no end marker|s/^                stretch::stretch(planes, \&self.upscale.0, \&self.upscale.1);$//"
    "stretch: vertical flags of the frame header dropped|s/sof.upscale_v = up_v;/sof.upscale_v = [0; 4];/"
    "cmyk: one colour left in the plane it was decoded into|s/\*d0 = ((g \* 257) >> 16) as u8;/*d0 = ((r * 257) >> 16) as u8;/"
    "cmyk: scaled by 256 where C has 257|s/\*d1 = ((b \* 257) >> 16) as u8;/*d1 = ((b * 256) >> 16) as u8;/"
    "ycck: luma not inverted|s/let r = (255 - i32::from(\*d0)) \* k;/let r = i32::from(*d0) * k;/"
    "ycck: negative chroma rounded toward zero|s/\*d1 = (((g \* 257) >> 16) + 128) as u8;/*d1 = (((g * 257) \/ 65536) + 128) as u8;/"
    "cmyk, ycck: fourth plane left as decoded|s/^            \*d3 = 255;$//"
    "four components: the ids C, M, Y, K ignored|s/let adobe_transform = if names_cmyk(\&sof) { 0 } else { st.adobe_transform };/let adobe_transform = st.adobe_transform;/"
    "colour step skipped when the picture has no end marker|s/^                self.colour_step(st, planes);$//"
    "colour step: YCCK applied whatever the format|s/(PIX_YUVA444, 2) => cmyk::ycck(planes),/(_, 2) => cmyk::ycck(planes),/"
    "four components: chroma of YCCK not stretched|s/if adobe_transform == 0 || adobe_transform == 2 {/if adobe_transform == 0 {/"
    "four components: fourth plane expected at chroma size|s/let (pw, ph) = if i == 0 || i == 3 {/let (pw, ph) = if i == 0 {/"
)
