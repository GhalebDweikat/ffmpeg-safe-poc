/*
 * Differential fuzzer for the safe demuxer ports.
 *
 * Gives the same file bytes to FFmpeg's C demuxer and to the Rust port of
 * it, each through its own in-memory AVIOContext, and requires that
 * everything a caller can see is the same:
 *
 *  - the probe score (allowing for the point the build takes off the C
 *    demuxer, see DemuxOps.c_probe_demoted), and that FFmpeg picks the port
 *    when no format is named;
 *  - the result of avformat_open_input, and after it the streams, every
 *    field of their codec parameters, time base, start time, duration,
 *    number of frames, the stream and format metadata in order, the file
 *    position where the header ended;
 *  - then, for a random series of calls (av_read_frame, av_seek_frame,
 *    avformat_seek_file, avformat_flush, and the caller changing the
 *    stream's parameters), every return code, every packet (stream, size,
 *    bytes, pts, dts, duration, flags, position, side data), and the state
 *    above again after each call;
 *  - what the demuxer did to the I/O layer: the position of the
 *    AVIOContext, its end-of-file and error flags, and the number of read
 *    and seek calls that reached the callbacks.
 *
 * The I/O conditions are chosen per case: seekable or not, size known or
 * not, whole or short reads, buffer size, a read error at some offset.
 *
 * usage: demuxfuzz DEMUXER SEED SECONDS [SEEDFILE ...]
 *        demuxfuzz DEMUXER perturbations
 *
 * Inputs are files from the demuxer's generator (some of them mutated),
 * random bytes, and, when seed files are given, mutations of those.
 *
 * A mismatch prints the seed, the case number and the configuration of the
 * case, saves the file as mismatch-demux.bin, and exits with status 2.
 * Running again with the same arguments reproduces it.
 *
 * Environment:
 *   FFSAFE_DEMUX_PERTURB=NAME  self-test of the comparison: change that one
 *       thing on the port's side just before it is compared (names are
 *       listed by "perturbations"). The run must end in a MISMATCH; if the
 *       comparison lets the change through it prints SELFTEST_MISSED and
 *       exits with status 4.
 *   FFSAFE_DEMUX_NO_TAMPER=1   do not change stream parameters between calls
 *   FFSAFE_DEMUX_NO_FSI=1      never call avformat_find_stream_info
 */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "libavcodec/avcodec.h"
#include "libavformat/avformat.h"
#include "libavformat/demux.h"
#include "libavformat/internal.h"
#include "libavutil/channel_layout.h"
#include "libavutil/dict.h"
#include "libavutil/log.h"
#include "libavutil/mem.h"

#include "demux.h"

#define PROBE_MAX 4096

typedef struct Side {
    MemIO mem;
    AVIOContext *pb;
    AVFormatContext *ctx;
    AVPacket *pkt;
} Side;

/* The configuration of the current case, for the mismatch report. */
static struct {
    const char *seed;
    unsigned long long number;
    const char *kind;
    int seekable, report_size, short_reads, buffer_size;
    int64_t fail_at;
    int probed, fsi;
    int op;
    char op_desc[160];
    const Buf *file;
} cur;

static char what[512];

/* ---- self-test of the comparison ---- */

enum {
    P_PROBE, P_DEFAULT_FORMAT, P_OPEN_RET, P_FSI_RET, P_READ_RET, P_SEEK_RET,
    /* format context */
    P_FMT_METADATA, P_FMT_DURATION, P_FMT_START_TIME, P_FMT_BIT_RATE, P_DATA_OFFSET,
    /* stream */
    P_ST_TIME_BASE, P_ST_START_TIME, P_ST_DURATION, P_ST_NB_FRAMES, P_ST_METADATA,
    P_ST_DISPOSITION, P_ST_CUR_DTS,
    /* codec parameters */
    P_CODEC_ID, P_CODEC_TAG, P_EXTRADATA, P_CODED_SIDE_DATA, P_BIT_RATE,
    P_BITS_PER_CODED_SAMPLE, P_CHANNELS, P_CHANNEL_ORDER, P_SAMPLE_RATE,
    P_BLOCK_ALIGN, P_FRAME_SIZE,
    /* I/O */
    P_AVIO_POSITION, P_IO_READS,
    /* packet */
    P_PKT_STREAM_INDEX, P_PKT_SIZE, P_PKT_DATA, P_PKT_PTS, P_PKT_DTS,
    P_PKT_DURATION, P_PKT_FLAGS, P_PKT_POS, P_PKT_SIDE_DATA,
    NB_PERTURB
};

static const char *const perturb_names[NB_PERTURB] = {
    "probe", "default_format", "open_ret", "fsi_ret", "read_ret", "seek_ret",
    "fmt_metadata", "fmt_duration", "fmt_start_time", "fmt_bit_rate", "data_offset",
    "st_time_base", "st_start_time", "st_duration", "st_nb_frames", "st_metadata",
    "st_disposition", "st_cur_dts",
    "codec_id", "codec_tag", "extradata", "coded_side_data", "bit_rate",
    "bits_per_coded_sample", "channels", "channel_order", "sample_rate",
    "block_align", "frame_size",
    "avio_position", "io_reads",
    "pkt_stream_index", "pkt_size", "pkt_data", "pkt_pts", "pkt_dts",
    "pkt_duration", "pkt_flags", "pkt_pos", "pkt_side_data",
};

static int perturb = -1;        /* which one, or -1 */
static int perturb_hit;         /* it was applied before the comparison in progress */

/* True once, when perturbation p is the one asked for. */
static int hit(int p)
{
    if (perturb != p || perturb_hit)
        return 0;
    perturb_hit = 1;
    return 1;
}

static void mismatch(void)
{
    FILE *f = fopen("mismatch-demux.bin", "wb");
    if (f) {
        fwrite(cur.file->d, 1, cur.file->n, f);
        fclose(f);
    }
    printf("MISMATCH seed=%s case=%llu kind=%s file_len=%d io=(seekable=%d size_known=%d "
           "short_reads=%d buffer=%d fail_at=%lld probed=%d find_stream_info=%d) "
           "op=%d(%s) what=\"%s\" (saved mismatch-demux.bin)\n",
           cur.seed, cur.number, cur.kind, cur.file->n, cur.seekable, cur.report_size,
           cur.short_reads, cur.buffer_size, (long long)cur.fail_at, cur.probed, cur.fsi,
           cur.op, cur.op_desc, what);
    exit(2);
}

/* A comparison returned differ (non-zero) or not. */
static void expect_same(int differ)
{
    if (perturb_hit && !differ) {
        printf("SELFTEST_MISSED %s: the comparison did not notice\n", perturb_names[perturb]);
        exit(4);
    }
    if (differ)
        mismatch();
}

#define CMP(a, b, name)                                                         \
    do {                                                                        \
        if ((a) != (b)) {                                                       \
            snprintf(what, sizeof(what), "%s: c=%lld rs=%lld", name,            \
                     (long long)(a), (long long)(b));                           \
            return 1;                                                           \
        }                                                                       \
    } while (0)

/* ---- comparisons ---- */

/* Same entries in the same order. */
static int dict_diff(const AVDictionary *a, const AVDictionary *b, const char *name)
{
    const AVDictionaryEntry *x = NULL, *y = NULL;

    CMP(av_dict_count(a), av_dict_count(b), name);
    for (;;) {
        x = av_dict_iterate(a, x);
        y = av_dict_iterate(b, y);
        if (!x || !y)
            break;
        if (strcmp(x->key, y->key) || strcmp(x->value, y->value)) {
            snprintf(what, sizeof(what), "%s: c=(%.60s=%.60s) rs=(%.60s=%.60s)",
                     name, x->key, x->value, y->key, y->value);
            return 1;
        }
    }
    return 0;
}

static int side_data_diff(const AVPacketSideData *a, int na,
                          const AVPacketSideData *b, int nb, const char *name)
{
    CMP(na, nb, name);
    for (int i = 0; i < na; i++) {
        CMP(a[i].type, b[i].type, name);
        CMP(a[i].size, b[i].size, name);
        if (a[i].size && memcmp(a[i].data, b[i].data, a[i].size)) {
            snprintf(what, sizeof(what), "%s: bytes of entry %d", name, i);
            return 1;
        }
    }
    return 0;
}

static int par_diff(const AVCodecParameters *a, const AVCodecParameters *b)
{
    CMP(a->codec_type, b->codec_type, "codec_type");
    CMP(a->codec_id, b->codec_id, "codec_id");
    CMP(a->codec_tag, b->codec_tag, "codec_tag");
    CMP(a->extradata_size, b->extradata_size, "extradata_size");
    CMP(!a->extradata, !b->extradata, "extradata presence");
    if (a->extradata_size > 0 && memcmp(a->extradata, b->extradata, a->extradata_size)) {
        snprintf(what, sizeof(what), "extradata bytes");
        return 1;
    }
    if (side_data_diff(a->coded_side_data, a->nb_coded_side_data,
                       b->coded_side_data, b->nb_coded_side_data, "coded side data"))
        return 1;
    CMP(a->format, b->format, "format");
    CMP(a->bit_rate, b->bit_rate, "bit_rate");
    CMP(a->bits_per_coded_sample, b->bits_per_coded_sample, "bits_per_coded_sample");
    CMP(a->bits_per_raw_sample, b->bits_per_raw_sample, "bits_per_raw_sample");
    CMP(a->profile, b->profile, "profile");
    CMP(a->level, b->level, "level");
    CMP(a->width, b->width, "width");
    CMP(a->height, b->height, "height");
    CMP(a->sample_aspect_ratio.num, b->sample_aspect_ratio.num, "par sample_aspect_ratio");
    CMP(a->sample_aspect_ratio.den, b->sample_aspect_ratio.den, "par sample_aspect_ratio");
    CMP(a->framerate.num, b->framerate.num, "framerate");
    CMP(a->framerate.den, b->framerate.den, "framerate");
    CMP(a->field_order, b->field_order, "field_order");
    CMP(a->color_range, b->color_range, "color_range");
    CMP(a->color_primaries, b->color_primaries, "color_primaries");
    CMP(a->color_trc, b->color_trc, "color_trc");
    CMP(a->color_space, b->color_space, "color_space");
    CMP(a->chroma_location, b->chroma_location, "chroma_location");
    CMP(a->video_delay, b->video_delay, "video_delay");
    CMP(a->ch_layout.order, b->ch_layout.order, "channel order");
    CMP(a->ch_layout.nb_channels, b->ch_layout.nb_channels, "channels");
    if (a->ch_layout.order != AV_CHANNEL_ORDER_CUSTOM)
        CMP(a->ch_layout.u.mask, b->ch_layout.u.mask, "channel mask");
    /* (Tampered channel counts can be ones the layout API refuses.) */
    if (a->ch_layout.nb_channels > 0 && av_channel_layout_compare(&a->ch_layout, &b->ch_layout)) {
        snprintf(what, sizeof(what), "channel layout");
        return 1;
    }
    CMP(a->sample_rate, b->sample_rate, "sample_rate");
    CMP(a->block_align, b->block_align, "block_align");
    CMP(a->frame_size, b->frame_size, "frame_size");
    CMP(a->initial_padding, b->initial_padding, "initial_padding");
    CMP(a->trailing_padding, b->trailing_padding, "trailing_padding");
    CMP(a->seek_preroll, b->seek_preroll, "seek_preroll");
    CMP(a->alpha_mode, b->alpha_mode, "alpha_mode");
    return 0;
}

static int stream_diff(AVStream *a, AVStream *b)
{
    AVCodecParameters *p = b->codecpar;

    if (hit(P_ST_TIME_BASE))           b->time_base.den++;
    if (hit(P_ST_START_TIME))          b->start_time++;
    if (hit(P_ST_DURATION))            b->duration++;
    if (hit(P_ST_NB_FRAMES))           b->nb_frames++;
    if (hit(P_ST_METADATA))            av_dict_set(&b->metadata, "k", "v", 0);
    if (hit(P_ST_DISPOSITION))         b->disposition ^= AV_DISPOSITION_DEFAULT;
    if (hit(P_ST_CUR_DTS))             ffstream(b)->cur_dts++;
    if (hit(P_CODEC_ID))               p->codec_id = p->codec_id == AV_CODEC_ID_PCM_U8 ? AV_CODEC_ID_PCM_S8 : AV_CODEC_ID_PCM_U8;
    if (hit(P_CODEC_TAG))              p->codec_tag ^= 0x100;
    if (hit(P_EXTRADATA)) {
        av_freep(&p->extradata);
        p->extradata      = av_mallocz(4 + AV_INPUT_BUFFER_PADDING_SIZE);
        p->extradata_size = 4;
    }
    if (hit(P_CODED_SIDE_DATA))
        av_packet_side_data_new(&p->coded_side_data, &p->nb_coded_side_data,
                                AV_PKT_DATA_REPLAYGAIN, 8, 0);
    if (hit(P_BIT_RATE))               p->bit_rate ^= 1;
    if (hit(P_BITS_PER_CODED_SAMPLE))  p->bits_per_coded_sample++;
    if (hit(P_CHANNELS))               p->ch_layout.nb_channels++;
    if (hit(P_CHANNEL_ORDER))          p->ch_layout.order = AV_CHANNEL_ORDER_NATIVE;
    if (hit(P_SAMPLE_RATE))            p->sample_rate++;
    if (hit(P_BLOCK_ALIGN))            p->block_align++;
    if (hit(P_FRAME_SIZE))             p->frame_size++;

    CMP(a->index, b->index, "stream index");
    CMP(a->id, b->id, "stream id");
    CMP(a->time_base.num, b->time_base.num, "time_base.num");
    CMP(a->time_base.den, b->time_base.den, "time_base.den");
    CMP(a->start_time, b->start_time, "stream start_time");
    CMP(a->duration, b->duration, "stream duration");
    CMP(a->nb_frames, b->nb_frames, "nb_frames");
    CMP(a->disposition, b->disposition, "disposition");
    CMP(a->discard, b->discard, "discard");
    CMP(a->sample_aspect_ratio.num, b->sample_aspect_ratio.num, "sample_aspect_ratio");
    CMP(a->sample_aspect_ratio.den, b->sample_aspect_ratio.den, "sample_aspect_ratio");
    CMP(a->avg_frame_rate.num, b->avg_frame_rate.num, "avg_frame_rate");
    CMP(a->avg_frame_rate.den, b->avg_frame_rate.den, "avg_frame_rate");
    CMP(a->r_frame_rate.num, b->r_frame_rate.num, "r_frame_rate");
    CMP(a->r_frame_rate.den, b->r_frame_rate.den, "r_frame_rate");
    CMP(a->event_flags, b->event_flags, "stream event_flags");
    CMP(a->pts_wrap_bits, b->pts_wrap_bits, "pts_wrap_bits");
    CMP(a->attached_pic.size, b->attached_pic.size, "attached_pic");
    if (dict_diff(a->metadata, b->metadata, "stream metadata"))
        return 1;
    /* Not public, but what the timestamps of the next packets come from. */
    CMP(ffstream(a)->cur_dts, ffstream(b)->cur_dts, "cur_dts");
    CMP(ffstream(a)->first_dts, ffstream(b)->first_dts, "first_dts");
    CMP(ffstream(a)->need_parsing, ffstream(b)->need_parsing, "need_parsing");
    CMP(ffstream(a)->nb_index_entries, ffstream(b)->nb_index_entries, "index entries");
    return par_diff(a->codecpar, b->codecpar);
}

static int io_diff(Side *c, Side *rs, int exact)
{
    /* (Only where reading a byte moves the position.) */
    if (cur.fail_at < 0 && !rs->pb->eof_reached && avio_tell(rs->pb) < rs->mem.size &&
        hit(P_AVIO_POSITION))
        avio_r8(rs->pb);
    if (hit(P_IO_READS)) {
        if (!exact) {
            perturb_hit = 0;            /* not compared in this case; try again */
        } else {
            rs->mem.nb_reads++;
        }
    }
    CMP(avio_tell(c->pb), avio_tell(rs->pb), "avio position");
    /* The flags and the callbacks. (Both sides are always opened the same
     * way, so "exact" is always set; it is kept for a harness that cannot
     * arrange that.) */
    if (exact) {
        CMP(c->pb->eof_reached, rs->pb->eof_reached, "avio eof_reached");
        CMP(c->pb->error, rs->pb->error, "avio error");
        CMP(c->mem.pos, rs->mem.pos, "position of the read callback");
        CMP(c->mem.nb_reads, rs->mem.nb_reads, "number of read callbacks");
        CMP(c->mem.nb_seeks, rs->mem.nb_seeks, "number of seek callbacks");
    }
    return 0;
}

static int ctx_diff(Side *c, Side *rs, int io_exact)
{
    AVFormatContext *a = c->ctx, *b = rs->ctx;

    if (hit(P_FMT_METADATA))    av_dict_set(&b->metadata, "title", "perturbed", 0);
    if (hit(P_FMT_DURATION))    b->duration++;
    if (hit(P_FMT_START_TIME))  b->start_time++;
    if (hit(P_FMT_BIT_RATE))    b->bit_rate++;
    if (hit(P_DATA_OFFSET))     ffformatcontext(b)->data_offset++;

    CMP(a->nb_streams, b->nb_streams, "nb_streams");
    CMP(a->nb_programs, b->nb_programs, "nb_programs");
    CMP(a->nb_chapters, b->nb_chapters, "nb_chapters");
    CMP(a->nb_stream_groups, b->nb_stream_groups, "nb_stream_groups");
    CMP(a->start_time, b->start_time, "format start_time");
    CMP(a->duration, b->duration, "format duration");
    CMP(a->bit_rate, b->bit_rate, "format bit_rate");
    CMP(a->ctx_flags, b->ctx_flags, "ctx_flags");
    CMP(a->event_flags, b->event_flags, "format event_flags");
    CMP(a->io_repositioned, b->io_repositioned, "io_repositioned");
    if (dict_diff(a->metadata, b->metadata, "format metadata"))
        return 1;
    CMP(ffformatcontext(a)->data_offset, ffformatcontext(b)->data_offset, "data offset");
    for (unsigned i = 0; i < a->nb_streams; i++)
        if (stream_diff(a->streams[i], b->streams[i]))
            return 1;
    return io_diff(c, rs, io_exact);
}

static int packet_diff(const AVPacket *a, AVPacket *b)
{
    if (hit(P_PKT_STREAM_INDEX)) b->stream_index++;
    if (hit(P_PKT_SIZE)) {
        if (b->size > 0)
            av_shrink_packet(b, b->size - 1);
        else
            perturb_hit = 0;
    }
    if (hit(P_PKT_DATA)) {
        if (b->size > 0 && av_packet_make_writable(b) >= 0)
            b->data[b->size - 1] ^= 0x40;
        else
            perturb_hit = 0;
    }
    if (hit(P_PKT_PTS))       b->pts++;
    if (hit(P_PKT_DTS))       b->dts++;
    if (hit(P_PKT_DURATION))  b->duration++;
    if (hit(P_PKT_FLAGS))     b->flags ^= AV_PKT_FLAG_KEY;
    if (hit(P_PKT_POS))       b->pos++;
    if (hit(P_PKT_SIDE_DATA)) av_packet_new_side_data(b, AV_PKT_DATA_SKIP_SAMPLES, 10);

    CMP(a->stream_index, b->stream_index, "packet stream_index");
    CMP(a->size, b->size, "packet size");
    CMP(a->pts, b->pts, "packet pts");
    CMP(a->dts, b->dts, "packet dts");
    CMP(a->duration, b->duration, "packet duration");
    CMP(a->flags, b->flags, "packet flags");
    CMP(a->pos, b->pos, "packet pos");
    CMP(a->time_base.num, b->time_base.num, "packet time_base");
    CMP(a->time_base.den, b->time_base.den, "packet time_base");
    if (a->size > 0 && memcmp(a->data, b->data, a->size)) {
        int i = 0;
        while (a->data[i] == b->data[i])
            i++;
        snprintf(what, sizeof(what), "packet bytes: first difference at %d of %d", i, a->size);
        return 1;
    }
    return side_data_diff(a->side_data, a->side_data_elems,
                          b->side_data, b->side_data_elems, "packet side data");
}

/* What a caller sees of the two formats themselves, once at the start. */
static int format_diff(const AVInputFormat *a, const AVInputFormat *b)
{
    CMP(a->flags, b->flags, "AVInputFormat.flags");
    CMP(!a->extensions, !b->extensions, "AVInputFormat.extensions");
    if (a->extensions && strcmp(a->extensions, b->extensions))
        CMP(0, 1, "AVInputFormat.extensions");
    CMP(!a->mime_type, !b->mime_type, "AVInputFormat.mime_type");
    if (a->mime_type && strcmp(a->mime_type, b->mime_type))
        CMP(0, 1, "AVInputFormat.mime_type");
    CMP(!a->priv_class, !b->priv_class, "AVInputFormat.priv_class");
    CMP(!a->codec_tag, !b->codec_tag, "AVInputFormat.codec_tag");
    for (int l = 0; a->codec_tag && (a->codec_tag[l] || b->codec_tag[l]); l++) {
        const AVCodecTag *x = a->codec_tag[l], *y = b->codec_tag[l];
        CMP(!x, !y, "number of codec tag lists");
        for (int i = 0;; i++) {
            CMP(x[i].id, y[i].id, "codec tag list: id");
            CMP(x[i].tag, y[i].tag, "codec tag list: tag");
            if (x[i].id == AV_CODEC_ID_NONE)
                break;
        }
    }
    CMP(ffifmt(a)->priv_data_size > 0, ffifmt(b)->priv_data_size > 0, "private data") ;
    CMP(ffifmt(a)->flags_internal, ffifmt(b)->flags_internal, "flags_internal");
    CMP(!ffifmt(a)->read_seek, !ffifmt(b)->read_seek, "read_seek");
    CMP(!ffifmt(a)->read_seek2, !ffifmt(b)->read_seek2, "read_seek2");
    CMP(!ffifmt(a)->read_timestamp, !ffifmt(b)->read_timestamp, "read_timestamp");
    CMP(!ffifmt(a)->read_close, !ffifmt(b)->read_close, "read_close");
    return 0;
}

/* ---- one side ---- */

static void side_io(Side *s, const Buf *file)
{
    s->mem = (MemIO){
        .data = file->d, .size = file->n,
        .seekable = cur.seekable, .report_size = cur.report_size,
        .short_reads = cur.short_reads, .salt = s->mem.salt, .fail_at = cur.fail_at,
    };
    s->pb = memio_open(&s->mem, cur.buffer_size);
    if (!s->pb)
        exit(3);
}

static int side_open(Side *s, const AVInputFormat *fmt)
{
    s->ctx = avformat_alloc_context();
    if (!s->ctx)
        exit(3);
    s->ctx->pb = s->pb;
    /* On failure the context is freed and s->ctx is NULL; the
     * AVIOContext is the caller's and stays. */
    return avformat_open_input(&s->ctx, "", fmt, NULL);
}

static void side_close(Side *s)
{
    avformat_close_input(&s->ctx);
    memio_close(&s->pb);
}

/* ---- input ---- */

typedef struct SeedFile {
    const char *name;
    uint8_t *data;
    int size;
} SeedFile;

static int64_t edge64(void)
{
    static const int64_t v[] = {
        0, 1, -1, 2, INT64_MIN, INT64_MIN + 1, INT64_MAX, INT64_MAX - 1,
        INT64_MAX / 2, 1LL << 31, 1LL << 32, -(1LL << 32), 1LL << 62,
        INT32_MAX, INT32_MIN,
    };
    return v[rnd(sizeof(v) / sizeof(v[0]))];
}

static int64_t timestamp(int scale)
{
    switch (rnd(10)) {
    case 0: case 1:
        return edge64();
    case 2: case 3: case 4:
        return (int64_t)rnd64() >> rnd(64);
    default:
        return (int64_t)rnd(4 * scale + 16) - 8;
    }
}

/* The caller changes the parameters of stream 0, the same way on both sides. */
static void tamper(AVFormatContext *a, AVFormatContext *b, char *desc, size_t desc_size)
{
    static const int block_aligns[] = { 0, 1, 2, 3, 5, 1024, 65536, INT32_MAX, -1, INT32_MIN };
    static const int64_t bit_rates[] = { 0, 1, 7, 8, 64000, 1411200, 1LL << 32, INT64_MAX, -8, INT64_MIN };
    static const int rates[]    = { 0, 1, 8000, 44100, INT32_MAX, -1 };
    static const int channels[] = { 0, 1, 2, 6, 65536, -1 };
    static const enum AVCodecID ids[] = {
        AV_CODEC_ID_PCM_S16LE, AV_CODEC_ID_PCM_U8, AV_CODEC_ID_PCM_F64BE,
        AV_CODEC_ID_ADPCM_G726LE, AV_CODEC_ID_ADPCM_G722, AV_CODEC_ID_MP3, AV_CODEC_ID_NONE,
    };
    AVCodecParameters *p = a->streams[0]->codecpar, *q = b->streams[0]->codecpar;
    int field = rnd(5);
    int64_t v;

    switch (field) {
    case 0:
        v = rnd(3) ? block_aligns[rnd(10)] : (int64_t)rnd(64);
        p->block_align = q->block_align = (int)v;
        break;
    case 1:
        v = rnd(3) ? bit_rates[rnd(10)] : (int64_t)rnd64() >> rnd(64);
        p->bit_rate = q->bit_rate = v;
        break;
    case 2:
        v = rates[rnd(6)];
        p->sample_rate = q->sample_rate = (int)v;
        break;
    case 3:
        v = channels[rnd(6)];
        p->ch_layout.nb_channels = q->ch_layout.nb_channels = (int)v;
        break;
    default:
        v = ids[rnd(7)];
        p->codec_id = q->codec_id = (enum AVCodecID)v;
    }
    snprintf(desc, desc_size, "tamper field=%d value=%lld", field, (long long)v);
}

int main(int argc, char **argv)
{
    const DemuxOps *ops;
    const AVInputFormat *c_fmt, *rs_fmt;
    CodecOps mut_ops = { 0 };
    SeedFile *seeds = NULL;
    int nb_seeds = 0;
    static Buf file;
    static uint8_t probe_buf[PROBE_MAX + AVPROBE_PADDING_SIZE];
    Side c = { 0 }, rs = { 0 };
    uint64_t cases = 0, opened = 0, refused = 0, packets = 0, packet_bytes = 0,
             read_errors = 0, seeks = 0, seeks_ok = 0, flushes = 0, tampers = 0,
             probes_yes = 0, default_checks = 0, probe_ties = 0, probed_opens = 0,
             probed_other = 0, fsi = 0, with_metadata = 0, gen_cases = 0,
             real_cases = 0, random_cases = 0, not_seekable = 0, size_unknown = 0,
             short_read_cases = 0, read_error_cases = 0;
    /* Opened files by the codec tag of their first stream. */
    uint32_t tags[32];
    uint64_t tag_count[32] = { 0 };
    int nb_tags = 0;
    int no_tamper = !!getenv("FFSAFE_DEMUX_NO_TAMPER");
    int no_fsi    = !!getenv("FFSAFE_DEMUX_NO_FSI");
    double seconds;
    time_t start;

    if (argc < 3 || !(ops = find_demux(argv[1]))) {
        fprintf(stderr, "usage: %s DEMUXER SEED SECONDS [SEEDFILE ...]\n"
                        "       %s DEMUXER perturbations\n", argv[0], argv[0]);
        return 3;
    }
    if (!strcmp(argv[2], "perturbations")) {
        for (int i = 0; i < NB_PERTURB; i++)
            printf("%s\n", perturb_names[i]);
        return 0;
    }
    if (argc < 4)
        return 3;
    if (getenv("FFSAFE_DEMUX_PERTURB")) {
        for (int i = 0; i < NB_PERTURB; i++)
            if (!strcmp(perturb_names[i], getenv("FFSAFE_DEMUX_PERTURB")))
                perturb = i;
        if (perturb < 0) {
            fprintf(stderr, "unknown perturbation\n");
            return 3;
        }
    }
    cur.seed = argv[2];
    cur.file = &file;
    rng      = strtoull(argv[2], NULL, 0) * 0x9E3779B97F4A7C15ULL + 1;
    seconds  = atof(argv[3]);
    av_log_set_level(AV_LOG_QUIET);

    c_fmt  = av_find_input_format(ops->c_name);
    rs_fmt = av_find_input_format(ops->rs_name);
    if (!c_fmt || !rs_fmt) {
        fprintf(stderr, "demuxer %s or %s not found\n", ops->c_name, ops->rs_name);
        return 3;
    }
    cur.kind = "formats";
    if (format_diff(c_fmt, rs_fmt))
        mismatch();

    for (int i = 4; i < argc; i++) {
        FILE *f = fopen(argv[i], "rb");
        SeedFile s = { argv[i], malloc(MAX_PKT), 0 };
        if (!f || !s.data || (s.size = (int)fread(s.data, 1, MAX_PKT, f)) <= 0) {
            fprintf(stderr, "cannot read %s\n", argv[i]);
            return 3;
        }
        fclose(f);
        s.data = realloc(s.data, s.size);
        seeds  = realloc(seeds, (nb_seeds + 1) * sizeof(*seeds));
        seeds[nb_seeds++] = s;
    }
    mut_ops.interesting    = ops->interesting;
    mut_ops.nb_interesting = ops->nb_interesting;

    c.pkt  = av_packet_alloc();
    rs.pkt = av_packet_alloc();
    start  = time(NULL);

    for (;;) {
        AVProbeData pd = { .filename = "" };
        int sc, sr, rc, rr, nops, pick, probe_len, at_end;
        uint32_t panics_before = ops->panics ? ops->panics() : 0;

        if ((cases & 15) == 0 && difftime(time(NULL), start) >= seconds)
            break;
        cases++;
        cur.number = cases;
        cur.op     = -1;
        snprintf(cur.op_desc, sizeof(cur.op_desc), "open");

        /* The file. */
        pick = rnd(20);
        if (nb_seeds && pick < 6) {
            const SeedFile *s = &seeds[rnd(nb_seeds)];
            cur.kind = s->name;
            memcpy(file.d, s->data, s->size);
            file.n = s->size;
            /* Seed files can be large; most cases use the start of one. */
            if (rnd(4) && file.n > 4096)
                file.n = 2048 + rnd(file.n > 70000 ? 68000 : file.n - 2048);
            if (rnd(6))
                mutate(&file, &mut_ops);
            real_cases++;
        } else if (pick == 19) {
            cur.kind = "random";
            file.n   = rnd(300);
            for (int i = 0; i < file.n; i++)
                file.d[i] = rnd(256);
            random_cases++;
        } else {
            cur.kind = "generated";
            ops->gen(&file);
            if (rnd(5) < 2)
                mutate(&file, &mut_ops);
            /* A valid start with noise after it. */
            if (rnd(40) == 0)
                for (int i = rnd(40), end = i + 64; i < end && i < file.n; i++)
                    file.d[i] = rnd(256);
            gen_cases++;
        }
        if (ops->fixup)
            ops->fixup(&file);

        /* The I/O conditions. */
        {
            static const int buffer_sizes[] = { 64, 257, 1024, 4096, 32768 };
            cur.seekable    = rnd(4) != 0;
            cur.report_size = cur.seekable && rnd(5) != 0;
            cur.short_reads = rnd(3) ? 0 : rnd(2) ? 1 + rnd(7) : 1 + rnd(700);
            cur.buffer_size = buffer_sizes[rnd(5)];
            cur.fail_at     = rnd(25) ? -1 : (int64_t)rnd(file.n + 2);
            cur.probed      = rnd(8) == 0;
            cur.fsi         = !no_fsi && rnd(8) == 0;
            c.mem.salt = rs.mem.salt = rnd64();
            not_seekable     += !cur.seekable;
            size_unknown     += !cur.report_size;
            short_read_cases += cur.short_reads > 0;
            read_error_cases += cur.fail_at >= 0;
        }

        /* The probe, on the start of the file or on less than that. */
        probe_len = file.n < PROBE_MAX ? file.n : PROBE_MAX;
        if (rnd(4) == 0)
            probe_len = rnd(probe_len + 1);
        memcpy(probe_buf, file.d, probe_len);
        memset(probe_buf + probe_len, 0, AVPROBE_PADDING_SIZE);
        pd.buf      = probe_buf;
        pd.buf_size = probe_len;
        sc = ffifmt(c_fmt)->read_probe(&pd);
        sr = ffifmt(rs_fmt)->read_probe(&pd);
        if (hit(P_PROBE))
            sr += 2;
        snprintf(what, sizeof(what), "probe score for the first %d bytes: c=%d rs=%d "
                 "(the build takes %d off the C score)", probe_len, sc, sr, ops->c_probe_demoted);
        expect_same(sr != (sc ? sc + ops->c_probe_demoted : 0));
        if (sr > 0) {
            probes_yes++;
            /* With no format named, FFmpeg must pick the port. */
            if (rnd(4) == 0) {
                int score = 0;
                const AVInputFormat *found = av_probe_input_format3(&pd, 1, &score);
                default_checks++;
                if (hit(P_DEFAULT_FORMAT))
                    found = c_fmt;
                if (found != rs_fmt || score != sr) {
                    /* Unless a third demuxer claims the file as strongly. */
                    const AVInputFormat *f, *other = NULL;
                    void *it = NULL;
                    while ((f = av_demuxer_iterate(&it)))
                        if (f != c_fmt && f != rs_fmt && ffifmt(f)->read_probe &&
                            ffifmt(f)->read_probe(&pd) >= sr)
                            other = f;
                    snprintf(what, sizeof(what), "format picked by default: %s score %d, "
                             "port's score %d", found ? found->name : "none", score, sr);
                    expect_same(!other || perturb_hit);
                    probe_ties++;
                }
            }
        }

        /* Open. */
        side_io(&c, &file);
        side_io(&rs, &file);
        if (cur.probed) {
            /* What avformat_open_input does when no format is named:
             * probe through the AVIOContext, then open with the result. */
            const AVInputFormat *found = NULL, *found_c = NULL;
            int score = av_probe_input_buffer2(rs.pb, &found, "", NULL, 0, 0);
            /* The same on the C side, which leaves its AVIOContext in the
             * same state; it is then opened by name. */
            int score_c = av_probe_input_buffer2(c.pb, &found_c, "", NULL, 0, 0);
            if (score != score_c || found != found_c)
                exit(3);
            if (score >= 0 && found == rs_fmt) {
                probed_opens++;
            } else {
                /* Not recognised as this format, or another format's:
                 * nothing to compare; open by name instead. */
                probed_other++;
                cur.probed = 0;
                memio_close(&rs.pb);
                side_io(&rs, &file);
                memio_close(&c.pb);
                side_io(&c, &file);
            }
        }
        rc = side_open(&c, c_fmt);
        rr = side_open(&rs, rs_fmt);
        if (hit(P_OPEN_RET))
            rr--;
        snprintf(what, sizeof(what), "avformat_open_input: c=%d (%s) rs=%d (%s)",
                 rc, av_err2str(rc), rr, av_err2str(rr));
        expect_same(rc != rr);
        if (rc < 0) {
            refused++;
            expect_same(io_diff(&c, &rs, 1));
            goto next;
        }
        opened++;
        expect_same(ctx_diff(&c, &rs, 1));
        with_metadata += av_dict_count(c.ctx->metadata) > 0;
        if (c.ctx->nb_streams) {
            uint32_t tag = c.ctx->streams[0]->codecpar->codec_tag;
            int i = 0;
            while (i < nb_tags && tags[i] != tag)
                i++;
            if (i < 32) {
                tags[i] = tag;
                tag_count[i]++;
                nb_tags += i == nb_tags;
            }
        }

        if (cur.fsi) {
            snprintf(cur.op_desc, sizeof(cur.op_desc), "find_stream_info");
            rc = avformat_find_stream_info(c.ctx, NULL);
            rr = avformat_find_stream_info(rs.ctx, NULL);
            if (hit(P_FSI_RET))
                rr--;
            snprintf(what, sizeof(what), "avformat_find_stream_info: c=%d rs=%d", rc, rr);
            expect_same(rc != rr);
            expect_same(ctx_diff(&c, &rs, 1));
            fsi++;
        }

        nops = 1 + rnd(40);
        at_end = 0;
        for (cur.op = 0; cur.op < nops; cur.op++) {
            pick = rnd(20);
            /* After a read that failed (mostly the end of the file): stop
             * the case, or seek, more often than otherwise. */
            if (at_end) {
                int r = rnd(10);
                if (r < 4)
                    break;
                if (r < 8)
                    pick = 13 + rnd(5);
                at_end = 0;
            }
            if (pick < 13) {
                snprintf(cur.op_desc, sizeof(cur.op_desc), "av_read_frame");
                rc = av_read_frame(c.ctx, c.pkt);
                rr = av_read_frame(rs.ctx, rs.pkt);
                if (rc >= 0 && hit(P_READ_RET))
                    rr = AVERROR(EIO);
                snprintf(what, sizeof(what), "av_read_frame: c=%d (%s) rs=%d (%s)",
                         rc, av_err2str(rc), rr, av_err2str(rr));
                expect_same(rc != rr);
                if (rc >= 0) {
                    expect_same(packet_diff(c.pkt, rs.pkt));
                    packets++;
                    packet_bytes += c.pkt->size;
                } else {
                    read_errors++;
                    at_end = 1;
                }
                av_packet_unref(c.pkt);
                av_packet_unref(rs.pkt);
            } else if (pick < 17) {
                int idx   = rnd(4) ? 0 : -1;
                int flags = rnd(3) ? rnd(2) : rnd(16);
                int64_t ts = timestamp(file.n);
                snprintf(cur.op_desc, sizeof(cur.op_desc),
                         "av_seek_frame stream=%d ts=%lld flags=%d", idx, (long long)ts, flags);
                rc = av_seek_frame(c.ctx, idx, ts, flags);
                rr = av_seek_frame(rs.ctx, idx, ts, flags);
                if (hit(P_SEEK_RET))
                    rr--;
                snprintf(what, sizeof(what), "av_seek_frame: c=%d rs=%d", rc, rr);
                expect_same(rc != rr);
                seeks++;
                seeks_ok += rc >= 0;
            } else if (pick == 17) {
                int idx   = rnd(4) ? 0 : -1;
                int flags = rnd(3) ? 0 : rnd(16);
                int64_t ts = timestamp(file.n), lo = ts, hi = ts;
                if (rnd(4))
                    lo = rnd(2) ? INT64_MIN : ts > INT64_MIN + 100 ? ts - rnd(100) : ts;
                if (rnd(4))
                    hi = rnd(2) ? INT64_MAX : ts < INT64_MAX - 100 ? ts + rnd(100) : ts;
                snprintf(cur.op_desc, sizeof(cur.op_desc),
                         "avformat_seek_file stream=%d min=%lld ts=%lld max=%lld flags=%d",
                         idx, (long long)lo, (long long)ts, (long long)hi, flags);
                rc = avformat_seek_file(c.ctx, idx, lo, ts, hi, flags);
                rr = avformat_seek_file(rs.ctx, idx, lo, ts, hi, flags);
                snprintf(what, sizeof(what), "avformat_seek_file: c=%d rs=%d", rc, rr);
                expect_same(rc != rr);
                seeks++;
                seeks_ok += rc >= 0;
            } else if (pick == 18 || no_tamper) {
                snprintf(cur.op_desc, sizeof(cur.op_desc), "avformat_flush");
                rc = avformat_flush(c.ctx);
                rr = avformat_flush(rs.ctx);
                snprintf(what, sizeof(what), "avformat_flush: c=%d rs=%d", rc, rr);
                expect_same(rc != rr);
                flushes++;
            } else {
                tamper(c.ctx, rs.ctx, cur.op_desc, sizeof(cur.op_desc));
                tampers++;
            }
            expect_same(ctx_diff(&c, &rs, 1));
        }

next:
        side_close(&c);
        side_close(&rs);
        if (ops->panics && ops->panics() != panics_before) {
            snprintf(what, sizeof(what), "the port panicked (and the results matched all the same)");
            mismatch();
        }
    }

    /* Nothing of the harness may be left allocated: under the sanitizer
     * build a leak report at exit also loses the RESULT line below. */
    av_packet_free(&c.pkt);
    av_packet_free(&rs.pkt);
    for (int i = 0; i < nb_seeds; i++)
        free(seeds[i].data);
    free(seeds);

    if (perturb >= 0) {
        printf("SELFTEST_MISSED %s: no case gave the chance to apply it\n", perturb_names[perturb]);
        return 4;
    }
    printf("RESULT demuxer=%s seed=%s cases=%llu generated=%llu mutated_real=%llu random=%llu "
           "probe_yes=%llu default_format_checks=%llu claimed_by_another_format=%llu "
           "opened=%llu refused=%llu with_metadata=%llu opened_after_probing=%llu "
           "probing_found_other=%llu find_stream_info=%llu packets=%llu packet_bytes=%llu "
           "read_errors=%llu seeks=%llu seeks_ok=%llu flushes=%llu tampers=%llu "
           "not_seekable=%llu size_unknown=%llu short_reads=%llu read_error_at_offset=%llu",
           ops->name, argv[2], (unsigned long long)cases, (unsigned long long)gen_cases,
           (unsigned long long)real_cases, (unsigned long long)random_cases,
           (unsigned long long)probes_yes, (unsigned long long)default_checks,
           (unsigned long long)probe_ties, (unsigned long long)opened,
           (unsigned long long)refused, (unsigned long long)with_metadata,
           (unsigned long long)probed_opens, (unsigned long long)probed_other,
           (unsigned long long)fsi, (unsigned long long)packets,
           (unsigned long long)packet_bytes, (unsigned long long)read_errors,
           (unsigned long long)seeks, (unsigned long long)seeks_ok,
           (unsigned long long)flushes, (unsigned long long)tampers,
           (unsigned long long)not_seekable, (unsigned long long)size_unknown,
           (unsigned long long)short_read_cases, (unsigned long long)read_error_cases);
    for (int i = 0; i < nb_tags; i++)
        printf(" opened_tag_%u=%llu", tags[i], (unsigned long long)tag_count[i]);
    printf(" mismatches=0 panics=0\n");
    return 0;
}
