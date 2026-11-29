/*
 * MJPEG (Motion JPEG) decoder, safe Rust port: FFmpeg glue.
 *
 * This file is free software under the same terms as FFmpeg (LGPL 2.1+).
 */

/**
 * @file
 * Registers the Rust port of mjpegdec.c as the decoder "mjpeg_rs".
 *
 * The port replaces part of the C decoder: Huffman-coded sequential and
 * progressive DCT pictures of 8 bits with one, three or four components.
 * For everything else this decoder calls FFmpeg's own
 * ff_mjpeg_decode_frame().
 *
 * The two share one state. The private context of this decoder starts
 * with a real MJpegDecodeContext, set up by ff_mjpeg_decode_init(). For
 * each packet the Rust code is shown the packet and the state
 * (state_from_c) and either says "delegate", in which case nothing has
 * been changed and the C decoder runs on its own context as if this
 * decoder did not exist, or processes the packet and hands back the state
 * the C decoder would have left (state_to_c). The one thing kept apart is
 * the C decoder's Huffman lookup tables: tables defined in a packet the
 * Rust code decoded are stored in their raw form (as the C decoder also
 * does) and the C lookup tables are rebuilt from that before the C
 * decoder next runs (sync_vlcs).
 *
 * This file never reads packet bytes or writes samples. It applies an
 * accepted frame header to the context the way ff_mjpeg_decode_sof() does
 * (dimensions, pixel format, frame buffer), attaches the ICC profile Rust
 * assembled, and calls FFmpeg's EXIF parser on the byte range Rust found.
 */

#include <assert.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "config.h"
#include "config_components.h"

#include "libavutil/attributes.h"
#include "libavutil/avassert.h"
#include "libavutil/common.h"
#include "libavutil/internal.h"
#include "libavutil/mem.h"
#include "libavutil/opt.h"
#include "libavutil/pixdesc.h"
#include "avcodec.h"
#include "codec_internal.h"
#include "decode.h"
#include "exif.h"
#include "idctdsp.h"
#include "mathops.h"
#include "mjpeg.h"
#include "mjpegdec.h"
#include "profiles.h"
#include "simple_idct.h"
#if ARCH_X86_64 && HAVE_X86ASM
#include "x86/simple_idct.h"
#endif

typedef struct MjpegRs MjpegRs;

/* The part of the decoder state the Rust code reads and updates. Must
 * match `State` in rust/mjpeg-core/src/lib.rs field for field. */
typedef struct MjState {
    uint64_t coefs_finished[4];
    uint16_t quant[4][64];
    int32_t qscale[4];
    int32_t restart_interval;
    int32_t width, height, bits;
    int32_t nb_components;
    int32_t component_id[4];
    int32_t h_count[4], v_count[4];
    int32_t quant_index[4];
    int32_t h_max, v_max;
    int32_t first_picture, interlaced, got_picture;
    int32_t rgb, lossless, ls, progressive;
    int32_t nb_seq_component_scans, cur_scan;
    int32_t nb_components_sos, ss, se, ah, al;
    int32_t mb_width, mb_height;
    int32_t comp_index[4], dc_index[4], ac_index[4];
    int32_t nb_blocks[4], h_scount[4], v_scount[4], quant_sindex[4];
    int32_t cs_itu601, adobe_transform;
    int32_t sar_num, sar_den;
    int32_t profile;
    int32_t pegasus_rct, flipped, orig_height;
    uint8_t huff_len[2][4][16];
    uint8_t huff_val[2][4][256];
    uint8_t huff_valid[2][4];
    uint8_t huff_dirty[2][4];
    uint8_t huff_valid2[4];
} MjState;

typedef struct MjParams {
    int32_t explode;
    int32_t idct;
    int32_t lowres;
    int32_t skip_all;
    int32_t special_tag;
    int32_t has_tag;
    int32_t hwaccel;
} MjParams;

enum { MJ_GRAY8, MJ_YUV444, MJ_YUV422, MJ_YUV420, MJ_YUV411, MJ_YUV440, MJ_GBRP,
       MJ_GBRAP, MJ_YUVA444, MJ_YUVA420 };

typedef struct MjSof {
    int32_t width, height;
    int32_t nb_components;
    int32_t pix_fmt;
    int32_t set_range;
    int32_t size_change;
    int32_t profile;
    int32_t h_max, v_max;
    int32_t component_id[4];
    int32_t h_count[4], v_count[4];
    int32_t quant_index[4];
    int32_t progressive;
    /* How ff_mjpeg_decode_sof() would have the finished picture stretched. */
    uint8_t upscale_h[4], upscale_v[4];
} MjSof;

typedef struct MjPlane {
    uint8_t *data;
    size_t len;
    size_t stride;
    size_t w, h;
} MjPlane;

#define MJPEG_RS_DELEGATE   0
#define MJPEG_RS_NEED_FRAME 2
#define MJPEG_RS_FRAME      3
#define MJPEG_RS_ERROR      16

size_t mjpeg_rs_state_size(void);
MjpegRs *mjpeg_rs_new(void);
void mjpeg_rs_free(MjpegRs *dec);
int mjpeg_rs_begin(MjpegRs *dec, const uint8_t *pkt, size_t pkt_size,
                   const MjParams *par, MjState *st, MjSof *sof);
int mjpeg_rs_finish(MjpegRs *dec, const uint8_t *pkt, size_t pkt_size,
                    const MjParams *par, MjState *st,
                    const MjPlane *planes, size_t nb_planes);
int64_t mjpeg_rs_icc_size(const MjpegRs *dec);
int mjpeg_rs_icc_copy(const MjpegRs *dec, const uint8_t *pkt, size_t pkt_size,
                      uint8_t *dst, size_t dst_size);
int mjpeg_rs_exif(const MjpegRs *dec, size_t index, size_t *pos, size_t *len);

typedef struct MjpegRsContext {
    /* FFmpeg's functions take priv_data to be this, so it comes first. */
    MJpegDecodeContext m;
    MjpegRs *dec;
    /* The C lookup table for [class][index] is older than the raw table. */
    uint8_t vlc_stale[2][4];
    MjState st;
    /* Packets that produced a frame in Rust, packets Rust handled without
     * a frame (errors, tables only), packets given to the C decoder. */
    uint64_t nb_frames, nb_other, nb_delegated;
} MjpegRsContext;

/* The fields are copied with memcpy below. */
static_assert(sizeof(((MjState *)0)->quant) == sizeof(((MJpegDecodeContext *)0)->quant_matrixes), "quant");
static_assert(sizeof(((MjState *)0)->coefs_finished) == sizeof(((MJpegDecodeContext *)0)->coefs_finished), "coefs");
static_assert(sizeof(((MjState *)0)->huff_len) == sizeof(((MJpegDecodeContext *)0)->raw_huffman_lengths), "lengths");
static_assert(sizeof(((MjState *)0)->huff_val) == sizeof(((MJpegDecodeContext *)0)->raw_huffman_values), "values");
static_assert(sizeof(int32_t) == sizeof(int) && MAX_COMPONENTS == 4, "int");
static_assert(sizeof(MjState) == 3056 && offsetof(MjState, huff_len) == 860, "state layout");
static_assert(sizeof(MjSof) == 112 && offsetof(MjSof, upscale_h) == 104, "frame header layout");
static_assert(sizeof(((MjSof *)0)->upscale_h) == sizeof(((MJpegDecodeContext *)0)->upscale_h) &&
              sizeof(((MjSof *)0)->upscale_v) == sizeof(((MJpegDecodeContext *)0)->upscale_v), "upscale");

#define COPY4(dst, src) memcpy(dst, src, 4 * sizeof(int32_t))

static void state_from_c(MjState *st, const MjpegRsContext *c, const AVCodecContext *avctx)
{
    const MJpegDecodeContext *s = &c->m;

    memcpy(st->coefs_finished, s->coefs_finished, sizeof(st->coefs_finished));
    memcpy(st->quant, s->quant_matrixes, sizeof(st->quant));
    COPY4(st->qscale, s->qscale);
    st->restart_interval = s->restart_interval;
    st->width            = s->width;
    st->height           = s->height;
    st->bits             = s->bits;
    st->nb_components    = s->nb_components;
    COPY4(st->component_id, s->component_id);
    COPY4(st->h_count, s->h_count);
    COPY4(st->v_count, s->v_count);
    COPY4(st->quant_index, s->quant_index);
    st->h_max            = s->h_max;
    st->v_max            = s->v_max;
    st->first_picture    = s->first_picture;
    st->interlaced       = s->interlaced;
    st->got_picture      = s->got_picture;
    st->rgb              = s->rgb;
    st->lossless         = s->lossless;
    st->ls               = s->ls;
    st->progressive      = s->progressive;
    st->nb_seq_component_scans = s->nb_seq_component_scans;
    st->cur_scan         = s->cur_scan;
    st->nb_components_sos = s->nb_components_sos;
    st->ss               = s->Ss;
    st->se               = s->Se;
    st->ah               = s->Ah;
    st->al               = s->Al;
    st->mb_width         = s->mb_width;
    st->mb_height        = s->mb_height;
    COPY4(st->comp_index, s->comp_index);
    COPY4(st->dc_index, s->dc_index);
    COPY4(st->ac_index, s->ac_index);
    COPY4(st->nb_blocks, s->nb_blocks);
    COPY4(st->h_scount, s->h_scount);
    COPY4(st->v_scount, s->v_scount);
    COPY4(st->quant_sindex, s->quant_sindex);
    st->cs_itu601        = s->cs_itu601;
    st->adobe_transform  = s->adobe_transform;
    st->sar_num          = avctx->sample_aspect_ratio.num;
    st->sar_den          = avctx->sample_aspect_ratio.den;
    st->profile          = avctx->profile;
    st->pegasus_rct      = s->pegasus_rct;
    st->flipped          = s->flipped;
    st->orig_height      = s->orig_height;
    memcpy(st->huff_len, s->raw_huffman_lengths, sizeof(st->huff_len));
    memcpy(st->huff_val, s->raw_huffman_values, sizeof(st->huff_val));
    for (int class = 0; class < 2; class++)
        for (int index = 0; index < 4; index++) {
            st->huff_valid[class][index] = c->vlc_stale[class][index] ||
                                           s->vlcs[class][index].table;
            st->huff_dirty[class][index] = 0;
        }
    /* The table the C decoder reads the AC scans of progressive pictures
     * with: built from the same raw table as class 1. */
    for (int index = 0; index < 4; index++)
        st->huff_valid2[index] = c->vlc_stale[1][index] || s->vlcs[2][index].table;
}

static void state_to_c(MjpegRsContext *c, AVCodecContext *avctx, const MjState *st)
{
    MJpegDecodeContext *s = &c->m;

    memcpy(s->coefs_finished, st->coefs_finished, sizeof(st->coefs_finished));
    memcpy(s->quant_matrixes, st->quant, sizeof(st->quant));
    COPY4(s->qscale, st->qscale);
    s->restart_interval = st->restart_interval;
    s->width            = st->width;
    s->height           = st->height;
    s->bits             = st->bits;
    s->nb_components    = st->nb_components;
    COPY4(s->component_id, st->component_id);
    COPY4(s->h_count, st->h_count);
    COPY4(s->v_count, st->v_count);
    COPY4(s->quant_index, st->quant_index);
    s->h_max            = st->h_max;
    s->v_max            = st->v_max;
    s->first_picture    = st->first_picture;
    s->interlaced       = st->interlaced;
    s->got_picture      = st->got_picture;
    s->rgb              = st->rgb;
    s->lossless         = st->lossless;
    s->ls               = st->ls;
    s->progressive      = st->progressive;
    s->nb_seq_component_scans = st->nb_seq_component_scans;
    s->cur_scan         = st->cur_scan;
    s->nb_components_sos = st->nb_components_sos;
    s->Ss               = st->ss;
    s->Se               = st->se;
    s->Ah               = st->ah;
    s->Al               = st->al;
    s->mb_width         = st->mb_width;
    s->mb_height        = st->mb_height;
    COPY4(s->comp_index, st->comp_index);
    COPY4(s->dc_index, st->dc_index);
    COPY4(s->ac_index, st->ac_index);
    COPY4(s->nb_blocks, st->nb_blocks);
    COPY4(s->h_scount, st->h_scount);
    COPY4(s->v_scount, st->v_scount);
    COPY4(s->quant_sindex, st->quant_sindex);
    s->cs_itu601        = st->cs_itu601;
    s->adobe_transform  = st->adobe_transform;
    avctx->sample_aspect_ratio.num = st->sar_num;
    avctx->sample_aspect_ratio.den = st->sar_den;
    avctx->profile      = st->profile;
    for (int class = 0; class < 2; class++)
        for (int index = 0; index < 4; index++)
            if (st->huff_dirty[class][index]) {
                memcpy(s->raw_huffman_lengths[class][index], st->huff_len[class][index], 16);
                memcpy(s->raw_huffman_values[class][index], st->huff_val[class][index], 256);
                c->vlc_stale[class][index] = 1;
            }
}

/* Bring the C decoder's lookup tables up to date with the raw tables, as
 * ff_mjpeg_decode_dht() would have built them. */
static int sync_vlcs(AVCodecContext *avctx, MjpegRsContext *c)
{
    MJpegDecodeContext *s = &c->m;

    for (int class = 0; class < 2; class++)
        for (int index = 0; index < 4; index++) {
            uint8_t bits_table[17];
            int ret;

            if (!c->vlc_stale[class][index])
                continue;
            bits_table[0] = 0;
            memcpy(bits_table + 1, s->raw_huffman_lengths[class][index], 16);
            ff_vlc_free(&s->vlcs[class][index]);
            if ((ret = ff_mjpeg_build_vlc(&s->vlcs[class][index], bits_table,
                                          s->raw_huffman_values[class][index],
                                          class > 0, avctx)) < 0)
                return ret;
            if (class > 0) {
                ff_vlc_free(&s->vlcs[2][index]);
                if ((ret = ff_mjpeg_build_vlc(&s->vlcs[2][index], bits_table,
                                              s->raw_huffman_values[class][index],
                                              0, avctx)) < 0)
                    return ret;
            }
            c->vlc_stale[class][index] = 0;
        }
    return 0;
}

/* Which inverse DCT the C decoder has, or would get from init_idct() at a
 * frame header of 8 bits: 0 for FFmpeg's C function, 1 for the x86-64
 * assembly (the two differ when intermediate values overflow), -1 for
 * one that is not ported. Nothing is changed. */
static int idct_kind(AVCodecContext *avctx, const MJpegDecodeContext *s)
{
    IDCTDSPContext tmp;
    const IDCTDSPContext *idsp = &s->idsp;

    if (avctx->bits_per_raw_sample != 8) {
        int bits = avctx->bits_per_raw_sample;
        memset(&tmp, 0, sizeof(tmp));
        avctx->bits_per_raw_sample = 8;
        ff_idctdsp_init(&tmp, avctx);
        avctx->bits_per_raw_sample = bits;
        idsp = &tmp;
    }
    if (idsp->idct_put == ff_simple_idct_put_int16_8bit)
        return 0;
#if ARCH_X86_64 && HAVE_X86ASM
    if (idsp->idct_put == ff_simple_idct8_put_sse2)
        return 1;
#if HAVE_AVX_EXTERNAL
    if (idsp->idct_put == ff_simple_idct8_put_avx)
        return 1;
#endif
#endif
    return -1;
}

static void reset_icc_profile(MJpegDecodeContext *s)
{
    if (s->iccentries) {
        for (int i = 0; i < s->iccnum; i++)
            av_freep(&s->iccentries[i].data);
        av_freep(&s->iccentries);
    }
    s->iccread = 0;
    s->iccnum  = 0;
}

/* What ff_mjpeg_decode_sof() does with a frame header the Rust code
 * accepted, in the same order. On failure the caller clears got_picture,
 * as the C decoder does. */
static int apply_sof(AVCodecContext *avctx, MjpegRsContext *c, const MjSof *sof, int skip)
{
    static const enum AVPixelFormat formats[][2] = {
        [MJ_GRAY8]  = { AV_PIX_FMT_GRAY8,    AV_PIX_FMT_GRAY8   },
        [MJ_YUV444] = { AV_PIX_FMT_YUVJ444P, AV_PIX_FMT_YUV444P },
        [MJ_YUV422] = { AV_PIX_FMT_YUVJ422P, AV_PIX_FMT_YUV422P },
        [MJ_YUV420] = { AV_PIX_FMT_YUVJ420P, AV_PIX_FMT_YUV420P },
        [MJ_YUV411] = { AV_PIX_FMT_YUVJ411P, AV_PIX_FMT_YUV411P },
        [MJ_YUV440] = { AV_PIX_FMT_YUVJ440P, AV_PIX_FMT_YUV440P },
        [MJ_GBRP]   = { AV_PIX_FMT_GBRP,     AV_PIX_FMT_GBRP    },
        /* Four components: one format each, with or without "CS=ITU601". */
        [MJ_GBRAP]   = { AV_PIX_FMT_GBRAP,    AV_PIX_FMT_GBRAP    },
        [MJ_YUVA444] = { AV_PIX_FMT_YUVA444P, AV_PIX_FMT_YUVA444P },
        [MJ_YUVA420] = { AV_PIX_FMT_YUVA420P, AV_PIX_FMT_YUVA420P },
    };
    MJpegDecodeContext *s = &c->m;
    int ret;

    if (sof->pix_fmt < 0 || sof->pix_fmt >= FF_ARRAY_ELEMS(formats) ||
        sof->nb_components < 1 || sof->nb_components > MAX_COMPONENTS)
        return AVERROR_BUG;

    avctx->profile = sof->profile;
    s->lossless    = 0;
    s->ls          = 0;
    s->progressive = sof->progressive;

    s->cur_scan = 0;
    memset(s->upscale_h, 0, sizeof(s->upscale_h));
    memset(s->upscale_v, 0, sizeof(s->upscale_v));

    if (avctx->bits_per_raw_sample != 8) {
        avctx->bits_per_raw_sample = 8;
        ff_idctdsp_init(&s->idsp, avctx);
        ff_permute_scantable(s->permutated_scantable, ff_zigzag_direct,
                             s->idsp.idct_permutation);
    }

    s->nb_components          = sof->nb_components;
    s->nb_seq_component_scans = 0;
    s->h_max                  = sof->h_max;
    s->v_max                  = sof->v_max;
    for (int i = 0; i < sof->nb_components; i++) {
        s->component_id[i] = sof->component_id[i];
        s->quant_index[i]  = sof->quant_index[i];
    }
    if (   sof->nb_components == 4
        && s->component_id[0] == 'C'
        && s->component_id[1] == 'M'
        && s->component_id[2] == 'Y'
        && s->component_id[3] == 'K')
        s->adobe_transform = 0;

    if (sof->size_change) {
        s->width  = sof->width;
        s->height = sof->height;
        s->bits   = 8;
        COPY4(s->h_count, sof->h_count);
        COPY4(s->v_count, sof->v_count);
        s->interlaced  = 0;
        s->got_picture = 0;

        ret = ff_set_dimensions(avctx, sof->width, sof->height);
        if (ret < 0)
            return ret;

        s->first_picture = 0;
    }

    s->rgb = 0;
    avctx->pix_fmt = formats[sof->pix_fmt][!!s->cs_itu601];
    if (sof->set_range)
        avctx->color_range = s->cs_itu601 ? AVCOL_RANGE_MPEG : AVCOL_RANGE_JPEG;
    /* The C decoder sets these where it chooses the format. Rust stretches
     * the pictures it finishes itself; the C code reads them if it is the
     * one to finish this picture (scans in a later packet). */
    memcpy(s->upscale_h, sof->upscale_h, sizeof(s->upscale_h));
    memcpy(s->upscale_v, sof->upscale_v, sizeof(s->upscale_v));

    s->pix_desc = av_pix_fmt_desc_get(avctx->pix_fmt);
    if (!s->pix_desc)
        return AVERROR_BUG;

    if (avctx->pix_fmt == s->hwaccel_sw_pix_fmt && !sof->size_change) {
        avctx->pix_fmt = s->hwaccel_pix_fmt;
    } else {
        /* This decoder offers no hardware formats. */
        enum AVPixelFormat pix_fmts[] = {
            avctx->pix_fmt,
            AV_PIX_FMT_NONE,
        };
        s->hwaccel_pix_fmt = ff_get_format(avctx, pix_fmts);
        if (s->hwaccel_pix_fmt < 0)
            return AVERROR(EINVAL);

        s->hwaccel_sw_pix_fmt = avctx->pix_fmt;
        avctx->pix_fmt        = s->hwaccel_pix_fmt;
    }

    if (skip) {
        /* skip_frame = all: the header is taken in, nothing is allocated. */
        s->picture_ptr->pict_type = AV_PICTURE_TYPE_I;
        s->picture_ptr->flags    |= AV_FRAME_FLAG_KEY;
        s->got_picture            = 1;
        return 0;
    }

    av_frame_unref(s->picture_ptr);
    ret = ff_get_buffer(avctx, s->picture_ptr, AV_GET_BUFFER_FLAG_REF);
    if (ret < 0)
        return ret;
    s->picture_ptr->pict_type = AV_PICTURE_TYPE_I;
    s->picture_ptr->flags    |= AV_FRAME_FLAG_KEY;
    s->got_picture            = 1;

    for (int i = 0; i < 4; i++)
        s->linesize[i] = s->picture_ptr->linesize[i] << s->interlaced;

    /* A progressive picture starts with no coefficient coded. The C
     * decoder also allocates its coefficient arrays here; the Rust code
     * keeps the coefficients of the pictures it decodes itself, and the C
     * decoder allocates afresh before it ever reads its own (see
     * notes/mjpeg.md). */
    if (sof->progressive)
        memset(s->coefs_finished, 0, sizeof(s->coefs_finished));

    return 0;
}

/* Describe the visible samples of each plane of the picture for Rust:
 * rows - 1 full rows plus one visible row. Everything is computed in
 * signed int and checked before it becomes a size. Returns the number of
 * planes. */
static int describe_planes(const MJpegDecodeContext *s, MjPlane *planes)
{
    const AVFrame *pic = s->picture_ptr;
    const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(pic->format);
    int nb;

    if (!desc || (desc->flags & AV_PIX_FMT_FLAG_HWACCEL))
        return AVERROR_BUG;
    nb = av_pix_fmt_count_planes(pic->format);
    if (nb != 1 && nb != 3 && nb != 4)
        return AVERROR_BUG;
    if (s->width <= 0 || s->height <= 0 ||
        pic->width < s->width || pic->height < s->height)
        return AVERROR_BUG;
    /* The C decoder's colour step for CMYK and YCCK goes over the frame's
     * size, everything else over the picture's. They are the same here. */
    if (nb == 4 && (pic->width != s->width || pic->height != s->height))
        return AVERROR_BUG;

    for (int p = 0; p < nb; p++) {
        int w = s->width, h = s->height;
        int linesize = pic->linesize[p];
        int64_t len;

        if (p == 1 || p == 2) {
            w = AV_CEIL_RSHIFT(w, desc->log2_chroma_w);
            h = AV_CEIL_RSHIFT(h, desc->log2_chroma_h);
        }
        if (w <= 0 || h <= 0 || !pic->data[p] || linesize < w)
            return AVERROR_BUG;
        len = (int64_t)linesize * (h - 1) + w;
        if (len <= 0 || len > INT_MAX)
            return AVERROR_BUG;
        planes[p] = (MjPlane) {
            .data = pic->data[p], .len = len, .stride = linesize, .w = w, .h = h,
        };
    }
    return nb;
}

static int error_code(int code)
{
    return code == 2 ? AVERROR_PATCHWELCOME : AVERROR_INVALIDDATA;
}

static int mjpeg_rs_decode_frame(AVCodecContext *avctx, AVFrame *frame,
                                 int *got_frame, AVPacket *avpkt)
{
    MjpegRsContext *c = avctx->priv_data;
    MJpegDecodeContext *s = &c->m;
    MjParams par;
    MjPlane planes[4];
    MjSof sof = { 0 };
    int64_t icc_size;
    size_t pos, len;
    int ret, r, nb_planes;

    if (avpkt->size < 0)
        return AVERROR_BUG;

    par = (MjParams) {
        .explode     = !!(avctx->err_recognition & AV_EF_EXPLODE),
        .idct        = idct_kind(avctx, s),
        .lowres      = avctx->lowres,
        .skip_all    = avctx->skip_frame == AVDISCARD_ALL,
        .special_tag = avctx->codec_tag == MKTAG('A', 'V', 'R', 'n') ||
                       avctx->codec_tag == MKTAG('A', 'V', 'D', 'J') ||
                       avctx->codec_tag == MKTAG('M', 'T', 'S', 'J'),
        .has_tag     = avctx->codec_tag != 0,
        .hwaccel     = avctx->hwaccel != NULL,
    };
    state_from_c(&c->st, c, avctx);

    r = mjpeg_rs_begin(c->dec, avpkt->data, avpkt->size, &par, &c->st, &sof);
    if (r < 0)
        return AVERROR_BUG;
    if (r == MJPEG_RS_DELEGATE) {
        /* Not ported: FFmpeg's decoder, on the state it would have. */
        c->nb_delegated++;
        if ((ret = sync_vlcs(avctx, c)) < 0)
            return ret;
        return ff_mjpeg_decode_frame(avctx, frame, got_frame, avpkt);
    }

    c->nb_other++;

    /* What ff_mjpeg_decode_frame_from_buf() does before the first marker. */
    s->force_pal8 = 0;
    s->total_ls_decoded_height = 0;
    s->buf_size = avpkt->size;
    av_exif_free(&s->exif_metadata);
    av_freep(&s->stereo3d);
    if (s->iccnum != 0)
        reset_icc_profile(s);

    /* The state after the packet, or just before its frame header. */
    state_to_c(c, avctx, &c->st);
    if (r >= MJPEG_RS_ERROR)
        return error_code(r - MJPEG_RS_ERROR);
    if (r != MJPEG_RS_NEED_FRAME)
        return AVERROR_BUG;

    ret = apply_sof(avctx, c, &sof, par.skip_all);
    if (ret < 0) {
        s->got_picture = 0;
        return ret;
    }
    if (par.skip_all) {
        /* As the C decoder: the packet ends at its frame header, without a
         * picture and without an error. */
        s->got_picture = 0;
        return avpkt->size;
    }
    nb_planes = describe_planes(s, planes);
    if (nb_planes < 0)
        return nb_planes;

    r = mjpeg_rs_finish(c->dec, avpkt->data, avpkt->size, &par, &c->st, planes, nb_planes);
    if (r < 0)
        return AVERROR_BUG;
    state_to_c(c, avctx, &c->st);
    if (r >= MJPEG_RS_ERROR)
        return error_code(r - MJPEG_RS_ERROR);
    if (r != MJPEG_RS_FRAME)
        return AVERROR_BUG;

    /* The end of the picture: "eoi_parser" and "the_end" of the C decoder,
     * for the formats that get here (Rust has stretched the planes where
     * the layout asks for it and multiplied out CMYK and YCCK; nothing to
     * flip). */
    if ((ret = av_frame_ref(frame, s->picture_ptr)) < 0)
        return ret;
    *got_frame = 1;
    c->nb_other--;
    c->nb_frames++;

    if (avctx->pix_fmt == AV_PIX_FMT_GBRP) {
        FFSWAP(uint8_t *, frame->data[0], frame->data[2]);
        FFSWAP(uint8_t *, frame->data[0], frame->data[1]);
        FFSWAP(int, frame->linesize[0], frame->linesize[2]);
        FFSWAP(int, frame->linesize[0], frame->linesize[1]);
    }

    icc_size = mjpeg_rs_icc_size(c->dec);
    if (icc_size >= 0) {
        AVFrameSideData *sd;

        if (icc_size > INT_MAX)
            return AVERROR_BUG;
        ret = ff_frame_new_side_data(avctx, frame, AV_FRAME_DATA_ICC_PROFILE, icc_size, &sd);
        if (ret < 0) {
            av_log(avctx, AV_LOG_ERROR, "Could not allocate frame side data\n");
            return ret;
        }
        if (sd && mjpeg_rs_icc_copy(c->dec, avpkt->data, avpkt->size, sd->data, sd->size) < 0)
            return AVERROR_BUG;
    }

    /* EXIF: FFmpeg's parser, on the payloads Rust located, in order; as in
     * the C decoder only the first that parses counts. */
    for (size_t i = 0; mjpeg_rs_exif(c->dec, i, &pos, &len); i++) {
        if (s->exif_metadata.entries) {
            av_log(avctx, AV_LOG_WARNING, "multiple EXIF\n");
            continue;
        }
        if (pos > avpkt->size || len > avpkt->size - pos)
            return AVERROR_BUG;
        ret = av_exif_parse_buffer(avctx, avpkt->data + pos, len, &s->exif_metadata, AV_EXIF_TIFF_HEADER);
        if (ret < 0)
            av_log(avctx, AV_LOG_WARNING, "unable to parse EXIF buffer\n");
    }
    if (s->exif_metadata.entries) {
        ret = ff_decode_exif_attach_ifd(avctx, frame, &s->exif_metadata);
        av_exif_free(&s->exif_metadata);
        if (ret < 0)
            av_log(avctx, AV_LOG_WARNING, "couldn't attach EXIF metadata\n");
    }

    return avpkt->size;
}

static av_cold int mjpeg_rs_decode_init(AVCodecContext *avctx)
{
    MjpegRsContext *c = avctx->priv_data;
    int ret;

    if (mjpeg_rs_state_size() != sizeof(MjState))
        return AVERROR_BUG;
    if ((ret = ff_mjpeg_decode_init(avctx)) < 0)
        return ret;
    c->dec = mjpeg_rs_new();
    if (!c->dec)
        return AVERROR(ENOMEM);
    return 0;
}

static av_cold int mjpeg_rs_decode_close(AVCodecContext *avctx)
{
    MjpegRsContext *c = avctx->priv_data;
    const char *stats = getenv("FFSAFE_MJPEG_STATS");
    FILE *f;

    /* For the notes: how many packets went which way. */
    if (stats && (c->nb_frames || c->nb_other || c->nb_delegated) && (f = fopen(stats, "a"))) {
        fprintf(f, "rust_frames=%"PRIu64" rust_no_frame=%"PRIu64" delegated=%"PRIu64"\n",
                c->nb_frames, c->nb_other, c->nb_delegated);
        fclose(f);
    }
    mjpeg_rs_free(c->dec);
    c->dec = NULL;
    return ff_mjpeg_decode_end(avctx);
}

static av_cold void mjpeg_rs_decode_flush(AVCodecContext *avctx)
{
    MjpegRsContext *c = avctx->priv_data;

    /* decode_flush() of mjpegdec.c */
    c->m.got_picture    = 0;
    c->m.smv_next_frame = 0;
}

#define OFFSET(x) offsetof(MJpegDecodeContext, x)
#define VD AV_OPT_FLAG_VIDEO_PARAM | AV_OPT_FLAG_DECODING_PARAM
static const AVOption options[] = {
    { "extern_huff", "Use external huffman table.",
      OFFSET(extern_huff), AV_OPT_TYPE_BOOL, { .i64 = 0 }, 0, 1, VD },
    { NULL },
};

static const AVClass mjpeg_rs_class = {
    .class_name = "MJPEG decoder",
    .item_name  = av_default_item_name,
    .option     = options,
    .version    = LIBAVUTIL_VERSION_INT,
};

const FFCodec ff_mjpeg_rs_decoder = {
    .p.name         = "mjpeg_rs",
    CODEC_LONG_NAME("MJPEG (Motion JPEG), safe Rust port"),
    .p.type         = AVMEDIA_TYPE_VIDEO,
    .p.id           = AV_CODEC_ID_MJPEG,
    .priv_data_size = sizeof(MjpegRsContext),
    .init           = mjpeg_rs_decode_init,
    .close          = mjpeg_rs_decode_close,
    FF_CODEC_DECODE_CB(mjpeg_rs_decode_frame),
    .flush          = mjpeg_rs_decode_flush,
    .p.capabilities = AV_CODEC_CAP_DR1,
    .p.max_lowres   = 3,
    .p.priv_class   = &mjpeg_rs_class,
    .p.profiles     = NULL_IF_CONFIG_SMALL(ff_mjpeg_profiles),
    .caps_internal  = FF_CODEC_CAP_INIT_CLEANUP |
                      FF_CODEC_CAP_SKIP_FRAME_FILL_PARAM |
                      FF_CODEC_CAP_ICC_PROFILES,
};
