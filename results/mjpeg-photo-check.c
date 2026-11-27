/*
 * Are the progressive benchmark streams that the harness makes from the
 * photo clips real pictures? Decodes the first frame of a clip and the
 * first progressive packet the harness makes from it (both with FFmpeg's C
 * decoder) and prints the PSNR of the luma plane between the two over the
 * 1280x720 area the harness uses. A high value means the harness's
 * transform, quantisation and progressive coding are right; garbage would
 * give about 10 dB.
 *
 * Build (inside the container, FFSAFE_WORK=mjpeg tree) as mjpeg-replay.c,
 * output /build/w/mjpeg/harness/photo-check (it must sit next to the
 * harness binaries: the clip is looked for in ../clips/mjpeg).
 */

#include <math.h>
#include <stdio.h>
#include <string.h>

#include "libavcodec/avcodec.h"
#include "libavformat/avformat.h"
#include "libavutil/pixdesc.h"

#include "common.h"

static AVFrame *decode(AVPacket *pkt, const AVCodecParameters *par)
{
    const AVCodec *codec = avcodec_find_decoder_by_name("mjpeg");
    AVCodecContext *ctx  = avcodec_alloc_context3(codec);
    AVFrame *f           = av_frame_alloc();

    if (par)
        avcodec_parameters_to_context(ctx, par);
    if (avcodec_open2(ctx, codec, NULL) < 0 || avcodec_send_packet(ctx, pkt) < 0 ||
        avcodec_receive_frame(ctx, f) < 0)
        return NULL;
    return f;
}

int main(int argc, char **argv)
{
    const CodecOps *ops = find_codec("mjpeg");
    const char *kinds[2] = { "prog-photo-420", "prog-photo-444" };
    const char *clips[2] = { "420-photo-1408x1152-q4.avi", "444-photo-1408x1152-q2.avi" };

    av_log_set_level(AV_LOG_ERROR);
    for (int k = 0; k < 2; k++) {
        Cfg cfg = { .w = 1280, .h = 720 };
        AVFormatContext *fmt = NULL;
        AVPacket *src = av_packet_alloc(), *prog = ops->synth(kinds[k], &cfg);
        AVFrame *a, *b;
        char path[512];
        double se = 0;

        snprintf(path, sizeof(path), "%s/%s", argc > 1 ? argv[1] : ".", clips[k]);
        if (!prog || avformat_open_input(&fmt, path, NULL, NULL) < 0 || av_read_frame(fmt, src) < 0) {
            printf("%s: cannot make or read\n", kinds[k]);
            return 1;
        }
        a = decode(src, fmt->streams[0]->codecpar);
        b = decode(prog, NULL);
        if (!a || !b) {
            printf("%s: decoding failed\n", kinds[k]);
            return 1;
        }
        for (int y = 0; y < 720; y++)
            for (int x = 0; x < 1280; x++) {
                int d = a->data[0][y * a->linesize[0] + x] - b->data[0][y * b->linesize[0] + x];
                se += d * d;
            }
        printf("%s: packet %d bytes, %dx%d %s, luma PSNR against the source frame %.1f dB\n", kinds[k],
               prog->size, b->width, b->height, av_get_pix_fmt_name(b->format),
               10 * log10(255.0 * 255.0 * 1280 * 720 / (se + 1e-9)));
    }
    return 0;
}
