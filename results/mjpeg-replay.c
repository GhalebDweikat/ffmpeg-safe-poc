/*
 * Run one fuzz case again and show where the two decoders differ.
 *
 * The differential fuzzer only keeps the last packet of a failing case,
 * but an MJPEG case is a sequence in which packets depend on the ones
 * before. With FFSAFE_MJPEG_DUMP=file in the environment the generator in
 * harness/codec_mjpeg.c keeps the configuration and every packet of the
 * current case in that file; this program feeds them to the C decoder and
 * to the port and prints, for every packet, the return codes, the frame
 * and the first sample that differs.
 *
 * Build and run (inside the container, FFSAFE_WORK=mjpeg tree):
 *   S=/build/w/mjpeg/ffmpeg; R=/build/w/mjpeg/rust-target/release/libffsafe_ffi.a
 *   gcc -O1 -g -I$S -I/proj/harness /proj/results/mjpeg-replay.c /proj/harness/common.c \
 *       /proj/harness/codec_mjpeg.c $S/libavformat/libavformat.a $S/libavcodec/libavcodec.a \
 *       $S/libswresample/libswresample.a $S/libavutil/libavutil.a $R \
 *       -lgcc_s -lutil -lrt -lpthread -lm -ldl -o /build/w/mjpeg/replay
 *   cd /build/w/mjpeg/fuzz
 *   FFSAFE_MJPEG_DUMP=case.bin ../harness/difffuzz mjpeg SEED 60   # until MISMATCH
 *   ../replay case.bin [log level]
 */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "libavcodec/avcodec.h"
#include "libavutil/imgutils.h"
#include "libavutil/log.h"
#include "libavutil/pixdesc.h"

#include "common.h"

int main(int argc, char **argv)
{
    const CodecOps *ops = find_codec("mjpeg");
    const char *names[2];
    AVCodecContext *ctx[2];
    AVFrame *frame[2];
    AVPacket *pkt = av_packet_alloc();
    static uint8_t data[64][MAX_PKT / 16];
    int size[64], nb = 0, tag, n;
    Cfg cfg = { 0 };
    FILE *f;

    if (argc < 2 || !(f = fopen(argv[1], "rb"))) {
        fprintf(stderr, "usage: %s DUMP [LOGLEVEL]\n", argv[0]);
        return 3;
    }
    av_log_set_level(argc > 2 ? atoi(argv[2]) : AV_LOG_QUIET);
    while ((tag = fgetc(f)) != EOF && fread(&n, sizeof(n), 1, f) == 1) {
        if (tag == 'C') {
            if (fread(&cfg, 1, sizeof(cfg), f) != sizeof(cfg))
                break;
        } else {
            /* 'F' is the mutated form of the packet before it. */
            int at = tag == 'F' && nb ? nb - 1 : nb;
            if (at >= 64 || n > (int)sizeof(data[0]) || fread(data[at], 1, n, f) != (size_t)n)
                break;
            size[at] = n;
            nb       = at + 1;
        }
    }
    fclose(f);
    printf("case: %dx%d opt=%d,%d,%d,%d extradata=%d packets=%d\n", cfg.w, cfg.h,
           cfg.opt[0], cfg.opt[1], cfg.opt[2], cfg.opt[3], cfg.extradata_size, nb);

    names[0] = ops->c_name;
    names[1] = getenv("REPLAY_RS") ? getenv("REPLAY_RS") : ops->rs_name;   /* REPLAY_RS=mjpeg: C against C */
    for (int d = 0; d < 2; d++) {
        const AVCodec *codec = avcodec_find_decoder_by_name(names[d]);
        ctx[d] = avcodec_alloc_context3(codec);
        cfg_to_context(&cfg, ctx[d]);
        ctx[d]->thread_count = 1;
        ops->setup(ctx[d], &cfg);
        frame[d] = av_frame_alloc();
        printf("open %s: %d\n", names[d], avcodec_open2(ctx[d], codec, NULL));
    }

    for (int i = 0; i < nb; i++) {
        int s[2], r[2];

        for (int d = 0; d < 2; d++) {
            av_packet_unref(pkt);
            av_new_packet(pkt, size[i] ? size[i] : 1);
            memcpy(pkt->data, data[i], size[i]);
            av_frame_unref(frame[d]);
            s[d] = avcodec_send_packet(ctx[d], pkt);
            r[d] = avcodec_receive_frame(ctx[d], frame[d]);
        }
        printf("packet %d: %d bytes  c=(%d,%d) rs=(%d,%d)", i, size[i], s[0], r[0], s[1], r[1]);
        if (!r[0])
            printf("  c: %s %dx%d", av_get_pix_fmt_name(frame[0]->format), frame[0]->width, frame[0]->height);
        if (!r[1])
            printf("  rs: %s %dx%d", av_get_pix_fmt_name(frame[1]->format), frame[1]->width, frame[1]->height);
        if (!r[0] && !r[1]) {
            const char *diff = frame_diff(frame[0], frame[1]);
            printf("  %s", diff ? diff : "same");
            if (diff && frame[0]->format == frame[1]->format && frame[0]->width == frame[1]->width &&
                frame[0]->height == frame[1]->height) {
                const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(frame[0]->format);
                int found = 0;
                for (int p = 0; p < av_pix_fmt_count_planes(frame[0]->format) && !found; p++) {
                    int w = av_image_get_linesize(frame[0]->format, frame[0]->width, p);
                    int h = p == 1 || p == 2 ? AV_CEIL_RSHIFT(frame[0]->height, desc->log2_chroma_h) : frame[0]->height;
                    int count = 0, fx = -1, fy = -1;
                    for (int y = 0; y < h; y++)
                        for (int x = 0; x < w; x++)
                            if (frame[0]->data[p][y * frame[0]->linesize[p] + x] !=
                                frame[1]->data[p][y * frame[1]->linesize[p] + x]) {
                                if (!count++) {
                                    fx = x;
                                    fy = y;
                                }
                            }
                    if (count) {
                        printf("\n  plane %d (%dx%d, linesize %d): %d samples differ, first at x=%d y=%d: c=%d rs=%d",
                               p, w, h, frame[0]->linesize[p], count, fx, fy,
                               frame[0]->data[p][fy * frame[0]->linesize[p] + fx],
                               frame[1]->data[p][fy * frame[1]->linesize[p] + fx]);
                        found = 1;
                    }
                }
            }
        }
        printf("\n");
        if (argc > 3) {
            char name[64];
            snprintf(name, sizeof(name), "packet-%d.bin", i);
            f = fopen(name, "wb");
            fwrite(data[i], 1, size[i], f);
            fclose(f);
        }
    }
    return 0;
}
