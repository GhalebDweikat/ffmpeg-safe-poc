/*
 * Demuxing benchmark for the safe demuxer ports.
 *
 * Loads a file into memory and times complete passes over it (open, read
 * every packet, close) through libavformat for FFmpeg's C demuxer and for
 * the Rust port, alternating between them. Before timing, it requires that
 * both give the same packets.
 *
 * usage: demuxbench DEMUXER FILE [PASSES] [packets|open]
 *
 * "packets" (the default) times whole passes and reports packets per
 * second; "open" times opening the file 2000 times per pass (probe not
 * included, the format is named) and reports opens per second.
 */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "libavformat/avformat.h"
#include "libavutil/log.h"

#include "demux.h"

#define OPENS_PER_PASS 2000

static uint8_t *data;
static int64_t size;

static double now_ms(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

static int cmp_double(const void *a, const void *b)
{
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

static uint64_t mix(uint64_t h, uint64_t v)
{
    return (h ^ v) * 0x100000001b3ULL;
}

/* One pass. Returns elapsed ms; optionally counts and hashes the packets. */
static double pass(const AVInputFormat *fmt, int open_only, uint64_t *hash, int64_t *packets)
{
    MemIO mem = { .data = data, .size = size, .seekable = 1, .report_size = 1, .fail_at = -1 };
    AVPacket *pkt = av_packet_alloc();
    uint64_t h = 0xcbf29ce484222325ULL;
    int64_t n  = 0;
    double t0  = now_ms();

    for (int rep = 0; rep < (open_only ? OPENS_PER_PASS : 1); rep++) {
        AVIOContext *pb      = memio_open(&mem, 32768);
        AVFormatContext *ctx = avformat_alloc_context();

        ctx->pb = pb;
        if (avformat_open_input(&ctx, "", fmt, NULL) < 0) {
            fprintf(stderr, "%s cannot open the file\n", fmt->name);
            exit(3);
        }
        while (!open_only && av_read_frame(ctx, pkt) >= 0) {
            n++;
            if (hash) {
                h = mix(h, pkt->size);
                h = mix(h, pkt->pts);
                h = mix(h, pkt->dts);
                h = mix(h, pkt->duration);
                h = mix(h, pkt->pos);
                h = mix(h, pkt->flags);
                for (int i = 0; i < pkt->size; i++)
                    h = mix(h, pkt->data[i]);
            }
            av_packet_unref(pkt);
        }
        if (open_only) {
            n++;
            if (hash && ctx->nb_streams)
                h = mix(mix(h, ctx->streams[0]->duration), ctx->streams[0]->codecpar->bit_rate);
        }
        avformat_close_input(&ctx);
        memio_close(&pb);
    }
    av_packet_free(&pkt);
    if (hash)
        *hash = h;
    if (packets)
        *packets = n;
    return now_ms() - t0;
}

int main(int argc, char **argv)
{
    const DemuxOps *ops;
    const AVInputFormat *fmt[2];
    uint64_t hash[2];
    int64_t packets[2];
    double *t[2], med[2];
    int passes, open_only;
    FILE *f;

    if (argc < 3 || !(ops = find_demux(argv[1]))) {
        fprintf(stderr, "usage: %s DEMUXER FILE [PASSES] [packets|open]\n", argv[0]);
        return 3;
    }
    passes    = argc > 3 ? atoi(argv[3]) : 31;
    open_only = argc > 4 && !strcmp(argv[4], "open");
    av_log_set_level(AV_LOG_QUIET);            /* log output would be timed too */
    fmt[0] = av_find_input_format(ops->c_name);
    fmt[1] = av_find_input_format(ops->rs_name);
    if (!fmt[0] || !fmt[1]) {
        fprintf(stderr, "demuxer %s or %s not found\n", ops->c_name, ops->rs_name);
        return 3;
    }

    f = fopen(argv[2], "rb");
    if (!f || fseek(f, 0, SEEK_END) || (size = ftell(f)) <= 0 || fseek(f, 0, SEEK_SET) ||
        !(data = malloc(size)) || fread(data, 1, size, f) != (size_t)size) {
        fprintf(stderr, "cannot read %s\n", argv[2]);
        return 3;
    }
    fclose(f);

    /* Correctness first: both demuxers must give the same packets. */
    for (int d = 0; d < 2; d++)
        pass(fmt[d], open_only, &hash[d], &packets[d]);
    if (hash[0] != hash[1] || packets[0] != packets[1] || !packets[0]) {
        printf("DIFFERENT %s: %s %lld packets %016llx, %s %lld packets %016llx\n",
               argv[2], fmt[0]->name, (long long)packets[0], (unsigned long long)hash[0],
               fmt[1]->name, (long long)packets[1], (unsigned long long)hash[1]);
        return 2;
    }

    for (int d = 0; d < 2; d++)
        t[d] = malloc(passes * sizeof(double));
    for (int i = 0; i < 3; i++)                /* warm-up */
        for (int d = 0; d < 2; d++)
            pass(fmt[d], open_only, NULL, NULL);
    for (int i = 0; i < passes; i++)
        for (int k = 0; k < 2; k++) {
            int d = (i + k) & 1;               /* alternate which goes first */
            t[d][i] = pass(fmt[d], open_only, NULL, NULL);
        }
    for (int d = 0; d < 2; d++) {
        qsort(t[d], passes, sizeof(double), cmp_double);
        med[d] = t[d][passes / 2];
    }

    printf("BENCH file=%s what=%s bytes=%lld count=%lld identical=yes "
           "c_median_ms=%.3f c_min_ms=%.3f rs_median_ms=%.3f rs_min_ms=%.3f "
           "c_per_s=%.0f rs_per_s=%.0f rs_over_c_median=%.3f rs_over_c_min=%.3f\n",
           argv[2], open_only ? "opens" : "packets", (long long)size, (long long)packets[0],
           med[0], t[0][0], med[1], t[1][0],
           1e3 * packets[0] / med[0], 1e3 * packets[1] / med[1],
           med[1] / med[0], t[1][0] / t[0][0]);
    return 0;
}
