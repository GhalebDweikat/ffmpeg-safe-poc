/*
 * Sun AU demuxer, safe Rust port: FFmpeg glue.
 *
 * This file is free software under the same terms as FFmpeg (LGPL 2.1+).
 */

/**
 * @file
 * Registers the Rust port of the demuxer in au.c as the demuxer "au_rs".
 *
 * This file does the I/O and talks to the FFmpeg API; it does not look at
 * the bytes of the file. While the header is read, Rust says how many
 * bytes it wants next and whether the end of the file is to be tested for
 * (the two ways au.c reads: avio_r8 alone, and avio_feof before each
 * avio_r8); this file reads them with those same calls and hands them
 * over. It then copies the stream parameters and metadata Rust decided on
 * into FFmpeg's structures. For a packet it asks Rust for the size and
 * lets av_get_packet read that many bytes; for a seek it asks Rust for the
 * file position and the timestamp and calls avio_seek.
 */

#include <limits.h>
#include <stddef.h>
#include <stdint.h>

#include "libavutil/dict.h"
#include "libavutil/internal.h"
#include "libavutil/mem.h"
#include "libavcodec/codec_id.h"
#include "avformat.h"
#include "demux.h"
#include "internal.h"

typedef struct AuRsHeader AuRsHeader;

#define AU_RS_READ  0
#define AU_RS_DONE  1
#define AU_RS_ERROR 2
#define AU_RS_MAX_READ 1024

typedef struct AuRsStep {
    int32_t action;
    int32_t check_eof;
    int32_t n;
    int32_t error;
    uint32_t value;
} AuRsStep;

typedef struct AuRsStream {
    int32_t codec;
    uint32_t codec_tag;
    int32_t channels;
    int32_t sample_rate;
    int32_t bits_per_coded_sample;
    int32_t block_align;
    int64_t bit_rate;
    int32_t has_duration;
    int32_t pts_wrap_bits;
    int64_t duration;
    int64_t start_time;
    int32_t time_base_num;
    int32_t time_base_den;
} AuRsStream;

int au_rs_probe(const uint8_t *buf, size_t len);
AuRsHeader *au_rs_header_new(void);
void au_rs_header_free(AuRsHeader *h);
int au_rs_header_step(AuRsHeader *h, const uint8_t *data, size_t len, int eof,
                      AuRsStep *out);
int au_rs_header_next_tag(AuRsHeader *h, const uint8_t **key, size_t *key_len,
                          const uint8_t **value, size_t *value_len);
int au_rs_header_stream(const AuRsHeader *h, AuRsStream *out);
int au_rs_packet_size(int32_t block_align, int32_t bits_per_sample,
                      int64_t bit_rate, int32_t sample_rate, int32_t channels);
int au_rs_seek(int32_t block_align, int32_t bits_per_sample, int64_t bit_rate,
               int32_t sample_rate, int32_t channels,
               int32_t time_base_num, int32_t time_base_den,
               int64_t data_offset, int64_t timestamp, int backward,
               int64_t *pos, int64_t *dts);

/* The scores Rust returns are FFmpeg's. */
_Static_assert(AVPROBE_SCORE_MAX == 100, "probe scores changed");

/* FFmpeg's ids for the codecs Rust names by number (au_demux_core::Codec). */
static const enum AVCodecID au_rs_codec_ids[] = {
    AV_CODEC_ID_PCM_MULAW,
    AV_CODEC_ID_PCM_S8,
    AV_CODEC_ID_PCM_S16BE,
    AV_CODEC_ID_PCM_S24BE,
    AV_CODEC_ID_PCM_S32BE,
    AV_CODEC_ID_PCM_F32BE,
    AV_CODEC_ID_PCM_F64BE,
    AV_CODEC_ID_ADPCM_G726LE,
    AV_CODEC_ID_ADPCM_G722,
    AV_CODEC_ID_PCM_ALAW,
};

/* What a caller finds in AVInputFormat.codec_tag: the same table as the C
 * demuxer's. It is not used for reading files. */
static const AVCodecTag au_rs_codec_tags[] = {
    { AV_CODEC_ID_PCM_MULAW,  1 },
    { AV_CODEC_ID_PCM_S8,     2 },
    { AV_CODEC_ID_PCM_S16BE,  3 },
    { AV_CODEC_ID_PCM_S24BE,  4 },
    { AV_CODEC_ID_PCM_S32BE,  5 },
    { AV_CODEC_ID_PCM_F32BE,  6 },
    { AV_CODEC_ID_PCM_F64BE,  7 },
    { AV_CODEC_ID_ADPCM_G726LE, 23 },
    { AV_CODEC_ID_ADPCM_G722,24 },
    { AV_CODEC_ID_ADPCM_G726LE, 25 },
    { AV_CODEC_ID_ADPCM_G726LE, 26 },
    { AV_CODEC_ID_PCM_ALAW,  27 },
    { AV_CODEC_ID_ADPCM_G726LE, MKBETAG('7','2','6','2') },
    { AV_CODEC_ID_NONE,       0 },
};

static const AVCodecTag *const au_rs_tag_lists[] = { au_rs_codec_tags, NULL };

static int au_rs_read_probe(const AVProbeData *p)
{
    int score;

    if (!p->buf || p->buf_size < 0)
        return 0;
    score = au_rs_probe(p->buf, (size_t)p->buf_size);
    return score < 0 ? 0 : score;
}

/* Set the metadata entries Rust has completed, in its order. */
static int au_rs_set_tags(AVFormatContext *s, AuRsHeader *h)
{
    const uint8_t *key, *value;
    size_t key_len, value_len;
    int ret;

    while ((ret = au_rs_header_next_tag(h, &key, &key_len, &value, &value_len)) > 0) {
        char *k, *v;

        if (!key_len || key_len > INT_MAX || value_len > INT_MAX)
            return AVERROR_BUG;
        k = av_strndup((const char *)key, key_len);
        v = value_len ? av_strndup((const char *)value, value_len) : av_strdup("");
        if (!k || !v) {
            av_log(s, AV_LOG_ERROR, "Memory error while parsing AU metadata.\n");
            av_free(k);
            av_free(v);
            continue;
        }
        av_dict_set(&s->metadata, k, v, AV_DICT_DONT_STRDUP_KEY | AV_DICT_DONT_STRDUP_VAL);
    }
    return ret < 0 ? AVERROR_BUG : 0;
}

static int au_rs_read_header(AVFormatContext *s)
{
    AVIOContext *pb = s->pb;
    AuRsHeader *h;
    AuRsStep step;
    AuRsStream info;
    uint8_t buf[AU_RS_MAX_READ];
    int n = 0, eof = 0, ret;
    AVStream *st;

    h = au_rs_header_new();
    if (!h)
        return AVERROR(ENOMEM);

    for (;;) {
        if (au_rs_header_step(h, buf, (size_t)n, eof, &step) < 0) {
            ret = AVERROR_BUG;
            goto end;
        }
        if ((ret = au_rs_set_tags(s, h)) < 0)
            goto end;
        if (step.action != AU_RS_READ)
            break;
        if (step.n <= 0 || step.n > (int)sizeof(buf)) {
            ret = AVERROR_BUG;
            goto end;
        }
        eof = 0;
        for (n = 0; n < step.n; n++) {
            if (step.check_eof && avio_feof(pb)) {
                eof = 1;
                break;
            }
            buf[n] = avio_r8(pb);
        }
    }

    if (step.action == AU_RS_ERROR) {
        switch (step.error) {
        case 1:                 /* not an AU file */
            ret = AVERROR_INVALIDDATA;
            break;
        case 2:
            av_log(s, AV_LOG_ERROR, "Invalid negative data size '%d' found\n", (int)step.value);
            ret = AVERROR_INVALIDDATA;
            break;
        case 3:                 /* the file ends inside the annotation */
            ret = AVERROR_EOF;
            break;
        case 4:
            avpriv_request_sample(s, "unknown or unsupported codec tag: %u", step.value);
            ret = AVERROR_PATCHWELCOME;
            break;
        case 5:
            avpriv_request_sample(s, "Unknown bits per sample");
            ret = AVERROR_PATCHWELCOME;
            break;
        case 6:
            av_log(s, AV_LOG_ERROR, "Invalid number of channels %u\n", step.value);
            ret = AVERROR_INVALIDDATA;
            break;
        case 7:
            av_log(s, AV_LOG_ERROR, "Invalid sample rate: %u\n", step.value);
            ret = AVERROR_INVALIDDATA;
            break;
        default:
            ret = AVERROR_BUG;
        }
        goto end;
    }
    if (step.action != AU_RS_DONE || au_rs_header_stream(h, &info) < 0 ||
        info.codec < 0 || info.codec >= (int)FF_ARRAY_ELEMS(au_rs_codec_ids)) {
        ret = AVERROR_BUG;
        goto end;
    }

    st = avformat_new_stream(s, NULL);
    if (!st) {
        ret = AVERROR(ENOMEM);
        goto end;
    }
    st->codecpar->codec_type  = AVMEDIA_TYPE_AUDIO;
    st->codecpar->codec_tag   = info.codec_tag;
    st->codecpar->codec_id    = au_rs_codec_ids[info.codec];
    st->codecpar->ch_layout.nb_channels = info.channels;
    st->codecpar->sample_rate = info.sample_rate;
    st->codecpar->bits_per_coded_sample = info.bits_per_coded_sample;
    st->codecpar->bit_rate    = info.bit_rate;
    st->codecpar->block_align = info.block_align;
    if (info.has_duration)
        st->duration = info.duration;

    st->start_time = info.start_time;
    avpriv_set_pts_info(st, info.pts_wrap_bits, info.time_base_num, info.time_base_den);

    ret = 0;
end:
    au_rs_header_free(h);
    return ret;
}

static int au_rs_read_packet(AVFormatContext *s, AVPacket *pkt)
{
    const AVCodecParameters *par = s->streams[0]->codecpar;
    int ret, size;

    size = au_rs_packet_size(par->block_align, av_get_bits_per_sample(par->codec_id),
                             par->bit_rate, par->sample_rate, par->ch_layout.nb_channels);
    if (size == 0)
        return AVERROR(EINVAL);
    if (size < 0)
        return AVERROR_BUG;

    ret = av_get_packet(s->pb, pkt, size);

    pkt->flags &= ~AV_PKT_FLAG_CORRUPT;
    pkt->stream_index = 0;

    return ret;
}

static int au_rs_read_seek(AVFormatContext *s, int stream_index, int64_t timestamp, int flags)
{
    AVStream *st = s->streams[0];
    const AVCodecParameters *par = st->codecpar;
    int64_t pos, dts, ret;

    ret = au_rs_seek(par->block_align, av_get_bits_per_sample(par->codec_id),
                     par->bit_rate, par->sample_rate, par->ch_layout.nb_channels,
                     st->time_base.num, st->time_base.den,
                     ffformatcontext(s)->data_offset, timestamp,
                     !!(flags & AVSEEK_FLAG_BACKWARD), &pos, &dts);
    if (ret == 0)
        return -1;
    if (ret < 0)
        return AVERROR_BUG;

    ffstream(st)->cur_dts = dts;
    if ((ret = avio_seek(s->pb, pos, SEEK_SET)) < 0)
        return ret;
    return 0;
}

const FFInputFormat ff_au_rs_demuxer = {
    .p.name      = "au_rs",
    .p.long_name = NULL_IF_CONFIG_SMALL("Sun AU, safe Rust port"),
    .p.codec_tag = au_rs_tag_lists,
    .read_probe  = au_rs_read_probe,
    .read_header = au_rs_read_header,
    .read_packet = au_rs_read_packet,
    .read_seek   = au_rs_read_seek,
};
