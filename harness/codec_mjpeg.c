/*
 * MJPEG / JPEG: packet generator for the differential fuzzer and the
 * benchmark.
 *
 * The port decodes part of what FFmpeg's decoder does (Huffman-coded
 * sequential pictures of 8 bits in the common layouts) and hands every
 * other packet to the C decoder, which shares its state. So the generator
 * writes sequences in which packets of both kinds follow one another, and
 * in which a packet may rely on what earlier packets left in the decoder:
 * quantisation and Huffman tables, the restart interval, the picture
 * layout. It keeps its own idea of that state (seq) so that a packet
 * without tables is still coded with the tables the decoder has.
 *
 * A packet is written by a small JPEG encoder that codes random
 * coefficients; it does not transform a picture.
 */

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "libavutil/cpu.h"
#include "libavutil/intreadwrite.h"
#include "libavutil/mem.h"
#include "libavutil/opt.h"
#include "libavutil/pixdesc.h"
#include "libavcodec/jpegtables.h"
#include "libavformat/avformat.h"

#include "common.h"

void mjpeg_rs_set_simd(int level);

/* A Huffman table as a DHT segment describes it, and its codes. */
typedef struct HT {
    uint8_t bits[16];
    uint8_t vals[256];
    int n;
    int defined;
    uint16_t code[256];
    uint8_t len[256];           /* 0: the symbol has no code */
} HT;

/* What the decoder should hold after the packets generated so far. */
static struct {
    HT ht[2][4];
    int restart;
    int last_w, last_h;
} seq;

static void ht_finish(HT *t)
{
    int code = 0, k = 0;

    memset(t->len, 0, sizeof(t->len));
    t->n = 0;
    for (int l = 1; l <= 16; l++) {
        for (int i = 0; i < t->bits[l - 1] && k < 256; i++, k++) {
            if (!t->len[t->vals[k]]) {
                t->code[t->vals[k]] = code;
                t->len[t->vals[k]]  = l;
            }
            code++;
        }
        code <<= 1;
    }
    t->n       = k;
    t->defined = 1;
}

static void ht_std(HT *t, const uint8_t *bits17, const uint8_t *vals, int n)
{
    memcpy(t->bits, bits17 + 1, 16);
    memset(t->vals, 0, sizeof(t->vals));
    memcpy(t->vals, vals, n);
    ht_finish(t);
}

/* Random code lengths that fit the code space: split leaves of a code
 * tree, often the deepest, so that 16-bit codes are common. Sometimes
 * codes are removed (the decoder then has bit patterns that are no code),
 * and rarely one is added that does not fit (the decoder refuses the
 * table). */
static void ht_random(HT *t, int is_ac)
{
    int lens[258], nl = 2, want, used[256] = { 0 }, k = 0;

    lens[0] = lens[1] = 1;
    if (is_ac)
        want = rnd(4) ? 162 + rnd(8) : 2 + rnd(254);
    else
        want = rnd(4) ? 12 + rnd(6) : 1 + rnd(40);
    while (nl < want) {
        int i = rnd(3) == 0 ? nl - 1 : rnd(nl);
        if (lens[i] >= 16) {
            for (i = 0; i < nl && lens[i] >= 16; i++)
                ;
            if (i == nl)
                break;
        }
        lens[i]++;
        lens[nl++] = lens[i];
    }
    if (rnd(4) == 0)
        for (int r = 1 + rnd(3); r > 0 && nl > 1; r--) {
            int i = rnd(nl);
            lens[i] = lens[nl - 1];
            nl--;
        }
    if (rnd(40) == 0 && nl < 256)
        lens[nl++] = 1 + rnd(4);
    if (rnd(60) == 0)
        nl = 0;

    memset(t->bits, 0, sizeof(t->bits));
    for (int i = 0; i < nl; i++)
        t->bits[lens[i] - 1]++;

    /* Symbols: the ones a stream needs first, in random order, then
     * others. Short codes go to whatever comes first. */
    memset(t->vals, 0, sizeof(t->vals));
    while (k < nl) {
        int s;
        if (is_ac)
            s = k < 162 && rnd(50) ? ff_mjpeg_val_ac_luminance[rnd(162)] : rnd(3) ? rnd(256) : rnd(15) << 4;
        else
            s = k < 12 && rnd(50) ? rnd(12) : rnd(40) ? rnd(17) : rnd(256);
        if (used[s] && rnd(200))
            continue;
        used[s]      = 1;
        t->vals[k++] = s;
    }
    ht_finish(t);
}

/* Bit writer with JPEG byte stuffing. */
typedef struct BW {
    Buf *b;
    unsigned acc;
    int n;
    int stuff;
} BW;

static void bw_put(BW *w, unsigned v, int nbits)
{
    for (int i = nbits - 1; i >= 0; i--) {
        w->acc = w->acc << 1 | (v >> i & 1);
        if (++w->n == 8) {
            put(w->b, w->acc);
            if (w->acc == 0xff && w->stuff)
                put(w->b, 0);
            w->acc = 0;
            w->n   = 0;
        }
    }
}

static void bw_flush(BW *w, int fill)
{
    while (w->n)
        bw_put(w, fill, 1);
}

/* Benchmark streams of progressive pictures are coded twice: first to
 * count the symbols, for Huffman tables made to fit them. */
static int counting;
static long ht_freq[2][4][257];

static int emit(BW *w, const HT *t, int sym)
{
    if (counting) {
        int k = t - &seq.ht[0][0];
        if (k >= 0 && k < 8)
            ht_freq[k / 4][k % 4][sym & 255]++;
        return 1;
    }
    if (!t->len[sym])
        return 0;
    bw_put(w, t->code[sym], t->len[sym]);
    return 1;
}

static int size_of(int v)
{
    int s = 0;
    for (v = v < 0 ? -v : v; v; v >>= 1)
        s++;
    return s;
}

static void put_mag(BW *w, int v, int s)
{
    if (s)
        bw_put(w, v > 0 ? v : v + (1 << s) - 1, s);
}

/* How the coefficients of a picture are chosen. */
typedef struct Style {
    int dc_only;
    int dense;                  /* every coefficient coded */
    int range;                  /* 0 small, 1 up to 10 bits, 2 anything the table allows */
    int no_eob;                 /* blocks sometimes lack their end marker */
    int per_block;              /* about this many coefficients */
} Style;

static int pick(int range)
{
    int v;
    switch (range) {
    case 0:  v = 1 + rnd(rnd(4) ? 3 : 40);                  break;
    case 1:  v = 1 + rnd(1 << (1 + rnd(10)));               break;
    default: v = rnd(3) ? 1 + rnd(1 << (1 + rnd(15))) : (1 << (1 + rnd(15))) - rnd(2); break;
    }
    if (v > 32767)
        v = 32767;
    return rnd(2) ? v : -v;
}

static int odd(int n);

static void enc_block(BW *w, const HT *dc, const HT *ac, const Style *st)
{
    int diff = rnd(3) ? 0 : pick(st->range), s, pos = 0;

    if (st->range == 2 && rnd(8) == 0)
        diff = rnd(2) ? 65535 : -65535 + rnd(40000);
    s = size_of(diff);
    if (!dc->len[s]) {
        /* Use a size the table has. */
        for (s = 0; s <= 16 && !dc->len[s]; s++)
            ;
        if (s > 16)
            s = rnd(17);        /* nothing usable: the decoder will fail */
        diff = s ? (1 << (s - 1)) + rnd(1 << (s - 1)) : 0;
        if (rnd(2))
            diff = -diff;
    }
    emit(w, dc, s);
    put_mag(w, diff, s);

    if (!st->dc_only) {
        int left = st->dense ? 63 : rnd(2 * st->per_block + 1);
        while (left-- > 0) {
            int run = st->dense ? 0 : rnd(4) ? rnd(3) : rnd(40);
            int next = pos + run + 1, v = pick(st->range), sz;
            if (next > 63) {
                /* Now and then run past the last coefficient with a code
                 * that has no value: the C decoder lets that pass. */
                if (odd(50))
                    emit(w, ac, 0xf0);
                break;
            }
            sz = size_of(v);
            while (run > 15 && emit(w, ac, 0xf0))
                run -= 16;
            if (run > 15)
                continue;
            if (!emit(w, ac, run << 4 | sz))
                continue;
            put_mag(w, v, sz);
            pos = next;
        }
    }
    if (pos < 63 && !(st->no_eob && rnd(6) == 0)) {
        if (!emit(w, ac, 0x00))
            /* No end-of-block code in this table: fill the block. */
            while (pos < 63 && emit(w, ac, 0x01)) {
                bw_put(w, rnd(2), 1);
                pos++;
            }
    }
}

/* Set for benchmark streams: nothing is perturbed. */
static int plain_stream;

/* One time in n, and never in a benchmark stream. */
static int odd(int n)
{
    return !plain_stream && rnd(n) == 0;
}

static void marker(Buf *b, int code)
{
    if (!plain_stream && rnd(60) == 0)
        put(b, 0xff);           /* fill byte */
    put(b, 0xff);
    put(b, code);
}

static void seg_start(Buf *b, int code, int *at)
{
    marker(b, code);
    *at = b->n;
    put(b, 0);
    put(b, 0);
}

static void seg_end(Buf *b, int at)
{
    int len = b->n - at;
    if (!plain_stream && rnd(150) == 0)
        len += rnd(5) - 2;
    if (at + 1 < MAX_PKT)
        AV_WB16(b->d + at, len);
}

static void put16(Buf *b, int v)
{
    put(b, v >> 8);
    put(b, v);
}

static void put_str(Buf *b, const char *s)
{
    while (*s)
        put(b, *s++);
}

static void write_dqt(Buf *b, int index, int kind)
{
    int at, pr = rnd(12) == 0;

    seg_start(b, 0xdb, &at);
    put(b, pr << 4 | index);
    for (int i = 0; i < 64; i++) {
        int q;
        switch (kind) {
        case 0:  q = 1 + rnd(4);                break;
        case 1:  q = 1 + rnd(40);               break;
        case 2:  q = rnd(30) ? 1 + rnd(255) : 0; break;
        default: q = 16;                        break;
        }
        if (pr)
            put16(b, kind == 2 ? rnd(65536) : q);
        else
            put(b, q);
    }
    seg_end(b, at);
}

static void write_dht_body(Buf *b, int class, int index, const HT *t)
{
    put(b, class << 4 | index);
    for (int i = 0; i < 16; i++)
        put(b, t->bits[i]);
    for (int i = 0; i < t->n; i++)
        put(b, t->vals[i]);
}

/* A table for [class][index]: the standard one or a random one. The
 * generator's picture of the decoder is updated either way. */
static void new_table(int class, int index, int random)
{
    HT *t = &seq.ht[class][index];

    if (random)
        ht_random(t, class);
    else if (class == 0)
        ht_std(t, index & 1 ? ff_mjpeg_bits_dc_chrominance : ff_mjpeg_bits_dc_luminance, ff_mjpeg_val_dc, 12);
    else if (index & 1)
        ht_std(t, ff_mjpeg_bits_ac_chrominance, ff_mjpeg_val_ac_chrominance, 162);
    else
        ht_std(t, ff_mjpeg_bits_ac_luminance, ff_mjpeg_val_ac_luminance, 162);
}

static void reset_seq(void)
{
    memset(&seq, 0, sizeof(seq));
    /* What a decoder has when it is opened. */
    for (int class = 0; class < 2; class++)
        for (int index = 0; index < 2; index++)
            new_table(class, index, 0);
}

static void write_app(Buf *b)
{
    int at, n;

    switch (rnd(24)) {
    case 0: case 1: case 2: case 3: case 4: case 5:     /* JFIF, with an aspect ratio */
        seg_start(b, 0xe0, &at);
        put_str(b, "JFIF");
        put(b, 0); put(b, 1); put(b, 2); put(b, rnd(3));
        put16(b, rnd(4) ? 1 + rnd(4) : rnd(2) * 65535);
        put16(b, rnd(4) ? 1 + rnd(4) : 0);
        if (rnd(3)) {
            int tw = rnd(4) ? 0 : rnd(4), th = rnd(4) ? 0 : rnd(4);
            put(b, tw);
            put(b, th);
            /* A thumbnail, which may hold bytes that look like markers. */
            for (int i = 0; i < tw * th * 3 + (int)rnd(3); i++)
                put(b, rnd(6) ? rnd(256) : 0xff);
        }
        seg_end(b, at);
        break;
    case 6:                                             /* Adobe: colour transform */
        seg_start(b, 0xee, &at);
        put_str(b, "Adobe");
        put16(b, 100); put16(b, 0); put16(b, 0);
        put(b, rnd(4) ? rnd(3) : rnd(256));
        seg_end(b, at);
        break;
    case 7: case 8:                                     /* ICC profile in parts */
        n = 1 + rnd(3);
        for (int i = 1; i <= n; i++) {
            int len = rnd(40);
            if (rnd(12) == 0)
                continue;                               /* a part is missing */
            seg_start(b, rnd(30) ? 0xe2 : 0xe1, &at);
            put_str(b, "ICC_PROFILE");
            put(b, 0);
            put(b, rnd(15) ? i : rnd(5));
            put(b, rnd(15) ? n : rnd(5));
            for (int k = 0; k < len; k++)
                put(b, rnd(256));
            seg_end(b, at);
        }
        break;
    case 9: case 10: {                                  /* EXIF: a small TIFF directory */
        int entries = 1 + rnd(3);
        seg_start(b, 0xe1, &at);
        put_str(b, "Exif");
        put(b, 0); put(b, 0);
        put_str(b, "MM");
        put16(b, 42);
        put16(b, 0); put16(b, 8);
        put16(b, entries);
        for (int i = 0; i < entries; i++) {
            put16(b, i == 0 ? 0x0112 : 0x0100 + rnd(0x40));    /* orientation first */
            put16(b, 3);                                        /* SHORT */
            put16(b, 0); put16(b, 1);
            put16(b, i == 0 ? 1 + rnd(8) : rnd(65536));
            put16(b, 0);
        }
        put16(b, 0); put16(b, 0);
        if (rnd(4) == 0)
            b->n -= rnd(12);
        seg_end(b, at);
        if (rnd(6) == 0) {                              /* a second one */
            seg_start(b, 0xe1, &at);
            put_str(b, "Exif");
            for (int k = rnd(30); k > 0; k--)
                put(b, rnd(256));
            seg_end(b, at);
        }
        break;
    }
    case 11:
        seg_start(b, 0xe0, &at);
        put_str(b, "AVI1");
        put(b, rnd(3)); put(b, 0);
        put16(b, 0); put16(b, 0); put16(b, 0); put16(b, 0);
        seg_end(b, at);
        break;
    case 12:                                            /* things only the C decoder handles */
        seg_start(b, 0xe0 + rnd(16), &at);
        switch (rnd(4)) {
        case 0: put_str(b, "LJIF"); for (int k = 0; k < 8; k++) put(b, 0); put(b, 1 + rnd(2)); break;
        case 1: put_str(b, "rloc"); put(b, rnd(4)); break;
        case 2: put_str(b, "mrfx"); put(b, rnd(6)); break;
        default: b->d[at - 1] = 0xe3; put_str(b, "_JPSJPS_"); put16(b, 4); put(b, 0); put(b, rnd(8)); put(b, rnd(4)); put(b, rnd(2)); break;
        }
        seg_end(b, at);
        break;
    case 13: case 14:                                   /* anything */
        seg_start(b, 0xe0 + rnd(16), &at);
        for (int k = rnd(60); k > 0; k--)
            put(b, rnd(256));
        seg_end(b, at);
        break;
    }
}

/* Avoided input class A: a class of input, described in the project's
 * private notes, is kept out of the fuzz because the reference decoder's
 * output for it is not a function of its input. It is delegated input
 * (never decoded by the port). FFSAFE_MJPEG_AVOID_A=off in the
 * environment lets it through. */
static int avoid_a;

static void write_com(Buf *b)
{
    static const char *const text[] = {
        "Metasoft MJPEG Codec 2", "Intel(R) JPEG Library, version 1,5,4,36",
        "CS=ITU601", "CS=ITU601", "CS=ITU601", "Lavc62.11.100", "CS=ITU601\n", "CS=ITU6010",
        "AVID\1\2\3\4\5\6\7\10\1", "AVID\1\2\3\4\5\6\7\10\2", "MULTISCOPE II", "", "x",
    };
    int at, n = sizeof(text) / sizeof(text[0]);

    seg_start(b, 0xfe, &at);
    put_str(b, text[avoid_a ? 2 + rnd(n - 2) : rnd(n)]);
    if (rnd(8) == 0)
        put(b, 0);
    seg_end(b, at);
}

/* The pictures the generator writes: horizontal and vertical sampling
 * factors of up to four components. The first rows are what the port
 * decodes; the rest goes to the C decoder (or is refused by it). */
static const struct Layout {
    int n;
    uint8_t hv[4];
    uint8_t rgb;                /* mostly written with the component ids R, G, B */
} layouts[] = {
    { 1, { 0x11 } }, { 3, { 0x11, 0x11, 0x11 } }, { 3, { 0x21, 0x11, 0x11 } },
    { 3, { 0x22, 0x11, 0x11 } }, { 3, { 0x41, 0x11, 0x11 } }, { 3, { 0x12, 0x11, 0x11 } },
    { 1, { 0x22 } }, { 1, { 0x13 } }, { 3, { 0x22, 0x22, 0x22 } }, { 1, { 0x44 } },
    /* 10: stretched after decoding, or four components, or unknown */
    { 3, { 0x42, 0x11, 0x11 } }, { 3, { 0x14, 0x11, 0x11 } }, { 3, { 0x22, 0x21, 0x21 } },
    { 3, { 0x22, 0x12, 0x12 } }, { 4, { 0x11, 0x11, 0x11, 0x11 } }, { 4, { 0x22, 0x11, 0x11, 0x22 } },
    { 3, { 0x31, 0x11, 0x11 } }, { 2, { 0x11, 0x11 } }, { 3, { 0x11, 0x22, 0x22 } },
    { 3, { 0x23, 0x11, 0x11 } }, { 3, { 0x12, 0x12, 0x11 } },
    /* 21: the other layouts the C decoder stretches, so that every case
     * of its switch is written; some only exist with the ids R, G, B. The
     * first six are those of FFmpeg's samples jpg-8930-1 to -5 and of the
     * XYB picture. */
    { 3, { 0x21, 0x11, 0x21 } }, { 3, { 0x11, 0x31, 0x11 }, 1 }, { 3, { 0x31, 0x11, 0x11 } },
    { 3, { 0x11, 0x41, 0x21 }, 1 }, { 3, { 0x41, 0x21, 0x11 } }, { 3, { 0x22, 0x22, 0x11 }, 1 },
    { 3, { 0x22, 0x12, 0x21 } }, { 3, { 0x21, 0x21, 0x11 } }, { 3, { 0x22, 0x21, 0x12 } },
    { 3, { 0x22, 0x11, 0x22 } }, { 3, { 0x22, 0x21, 0x11 } }, { 3, { 0x22, 0x11, 0x21 } },
    { 3, { 0x14, 0x12, 0x12 } }, { 3, { 0x24, 0x11, 0x11 } }, { 3, { 0x22, 0x12, 0x11 } },
    { 3, { 0x22, 0x11, 0x12 } }, { 3, { 0x21, 0x11, 0x11 }, 1 }, { 3, { 0x12, 0x11, 0x11 }, 1 },
    /* 39: more of four components (14 and 15 are the other two the C
     * decoder knows): the fourth at half size as well; everything at
     * double size, which is the same as 14; and two it does not know. */
    { 4, { 0x22, 0x11, 0x11, 0x11 } }, { 4, { 0x22, 0x22, 0x22, 0x22 } },
    { 4, { 0x21, 0x11, 0x11, 0x11 } }, { 4, { 0x11, 0x11, 0x11, 0x22 } },
};
/* Those of the table that are stretched (with some component ids at least). */
static const uint8_t stretched[] = {
    10, 11, 12, 13, 16, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38,
};
/* Those of four components, the known ones more often. */
static const uint8_t four[] = { 14, 15, 39, 14, 15, 39, 40, 41, 42 };

/* An Adobe segment. Its last byte says how the colours are coded: with
 * four components 0 is CMYK and 2 is YCCK, which the decoder multiplies
 * out when the picture is finished. */
static void write_adobe(Buf *b, int transform)
{
    int at;

    seg_start(b, 0xee, &at);
    put_str(b, "Adobe");
    put16(b, 100); put16(b, 0); put16(b, 0);
    put(b, transform);
    seg_end(b, at);
}

/* One scan: its header and data. comps lists component numbers. */
static void write_scan(Buf *b, int w, int h, const struct Layout *lay, const uint8_t *ids,
                       const int *comps, int nc, const Style *st, int rst_markers)
{
    int at, hmax = 1, vmax = 1, mbw, mbh, dc[4], ac[4], count = 0;
    BW bw = { .b = b, .stuff = !odd(300) };

    for (int i = 0; i < lay->n; i++) {
        hmax = FFMAX(hmax, lay->hv[i] >> 4);
        vmax = FFMAX(vmax, lay->hv[i] & 15);
    }
    seg_start(b, 0xda, &at);
    put(b, odd(200) ? rnd(6) : nc);
    for (int i = 0; i < nc; i++) {
        /* Usually tables the decoder has; luma and chroma tables by habit. */
        dc[i] = odd(4) ? rnd(4) : !!comps[i];
        ac[i] = odd(4) ? rnd(4) : !!comps[i];
        if (rnd(3) == 0 || !seq.ht[0][dc[i]].defined)
            for (int k = 0; k < 4 && !seq.ht[0][dc[i]].defined; k++)
                dc[i] = k;
        if (rnd(3) == 0 || !seq.ht[1][ac[i]].defined)
            for (int k = 0; k < 4 && !seq.ht[1][ac[i]].defined; k++)
                ac[i] = k;
        put(b, odd(100) ? rnd(256) : ids[comps[i]]);
        put(b, (odd(150) ? rnd(16) : dc[i]) << 4 | (odd(150) ? rnd(16) : ac[i]));
    }
    put(b, odd(20) ? rnd(64) : 0);
    put(b, odd(20) ? rnd(64) : 63);
    put(b, odd(20) ? rnd(256) : 0);
    seg_end(b, at);

    if (nc > 1) {
        mbw = (w + hmax * 8 - 1) / (hmax * 8);
        mbh = (h + vmax * 8 - 1) / (vmax * 8);
    } else {
        int hh = hmax / (lay->hv[comps[0]] >> 4), vv = vmax / (lay->hv[comps[0]] & 15);
        mbw = (w + hh * 8 - 1) / (hh * 8);
        mbh = (h + vv * 8 - 1) / (vv * 8);
    }
    if (odd(40))
        mbh = rnd(mbh + 2);     /* too little or too much data */

    for (int mb = 0; mb < mbw * mbh && b->n < MAX_PKT - 4096; mb++) {
        if (seq.restart && mb && mb % seq.restart == 0) {
            bw_flush(&bw, rnd(8) ? 1 : 0);
            if (rst_markers) {
                put(b, 0xff);
                if (rnd(100) == 0)
                    put(b, 0xff);
                put(b, 0xd0 + (rnd(30) ? count & 7 : rnd(8)));
            }
            count++;
        }
        for (int i = 0; i < nc; i++) {
            int blocks = nc > 1 ? (lay->hv[comps[i]] >> 4) * (lay->hv[comps[i]] & 15) : 1;
            while (blocks-- > 0)
                enc_block(&bw, &seq.ht[0][dc[i] & 3], &seq.ht[1][ac[i] & 3], st);
        }
    }
    /* The last byte is completed with ones, as the standard says, or
     * zeros; or the data simply ends in the last code. */
    bw_flush(&bw, plain_stream || rnd(3) ? 1 : 0);
    if (odd(30) && b->n > at + 12)
        b->n -= 1 + rnd(b->n - at - 12 < 6 ? b->n - at - 12 : 6);
}

/* ---- Progressive pictures -------------------------------------------- */

/* The quantised coefficients of a picture, in zigzag order. A progressive
 * picture sends each coefficient in several scans and later scans depend
 * on earlier ones, so the encoder needs the values themselves. */
typedef struct Model {
    int nc;
    int h[4], v[4], hmax, vmax;
    int bw[4], bh[4];           /* blocks per row, rows: padded to whole MCUs */
    int sw[4], sh[4];           /* the same for a scan of the component alone */
    int16_t (*blk[4])[64];
} Model;

static void model_init(Model *m, const struct Layout *lay, int w, int h)
{
    int mw, mh;

    m->nc   = lay->n;
    m->hmax = m->vmax = 1;
    for (int i = 0; i < lay->n; i++) {
        m->h[i] = lay->hv[i] >> 4;
        m->v[i] = lay->hv[i] & 15;
        m->hmax = FFMAX(m->hmax, m->h[i]);
        m->vmax = FFMAX(m->vmax, m->v[i]);
    }
    mw = (w + m->hmax * 8 - 1) / (m->hmax * 8);
    mh = (h + m->vmax * 8 - 1) / (m->vmax * 8);
    for (int i = 0; i < lay->n; i++) {
        int hh = FFMAX(m->hmax / m->h[i], 1), vv = FFMAX(m->vmax / m->v[i], 1);
        m->bw[i] = mw * m->h[i];
        m->bh[i] = mh * m->v[i];
        m->sw[i] = FFMIN((w + hh * 8 - 1) / (hh * 8), m->bw[i]);
        m->sh[i] = FFMIN((h + vv * 8 - 1) / (vv * 8), m->bh[i]);
        free(m->blk[i]);
        m->blk[i] = calloc(m->bw[i] * m->bh[i], sizeof(*m->blk[i]));
        if (!m->blk[i])
            exit(3);
    }
}

static void model_random(Model *m, const Style *st)
{
    for (int c = 0; c < m->nc; c++)
        for (int n = 0; n < m->bw[c] * m->bh[c]; n++) {
            int16_t *blk = m->blk[c][n];
            int pos = 0, left = st->dense ? 63 : rnd(2 * st->per_block + 1);

            blk[0] = av_clip(rnd(3) ? (int)rnd(64) - 32 : pick(st->range), -2047, 2047);
            while (!st->dc_only && left-- > 0) {
                pos += 1 + (st->dense ? 0 : rnd(4) ? rnd(3) : rnd(40));
                if (pos > 63)
                    break;
                blk[pos] = av_clip(pick(st->range), -32767, 32767);
            }
        }
}

/* One scan of a progressive picture: components, band, and the bit
 * positions before (ah) and after (al) it. */
typedef struct PScan {
    int nc, comps[4];
    int ss, se, ah, al;
} PScan;

/* The scans of a picture. A plain script is the kind a real encoder
 * writes; otherwise the bands, bit positions and (sometimes) the order
 * and the parameters are random. */
static int prog_script(PScan *sc, const Model *m, int plain)
{
    int n = 0, first, dc_al = plain ? 1 : rnd(3) ? rnd(2) : rnd(4);

    if (plain || rnd(4)) {
        sc[n] = (PScan) { m->nc, { 0, 1, 2, 3 }, 0, 0, 0, dc_al };
        n++;
    } else {
        for (int c = 0; c < m->nc; c++)
            sc[n++] = (PScan) { 1, { c }, 0, 0, 0, dc_al };
    }
    for (int c = 0; c < m->nc; c++) {
        int cut[4] = { 1, 64, 64, 64 }, bands = 1;
        if (plain && c == 0) {
            cut[1] = 6;
            bands  = 2;
        } else if (!plain) {
            bands = 1 + rnd(3);
            for (int k = 1; k < bands; k++)
                cut[k] = cut[k - 1] + 1 + rnd(63 - cut[k - 1] > 0 ? 63 - cut[k - 1] : 1);
            for (int k = 1; k < bands; k++)
                if (cut[k] > 63)
                    bands = k;
        }
        cut[bands] = 64;
        first = n;
        for (int k = 0; k < bands; k++)
            sc[n++] = (PScan) { 1, { c }, cut[k], cut[k + 1] - 1, 0,
                                plain ? (c ? 1 : 2) : rnd(3) ? rnd(2) : rnd(4) };
        /* Then the remaining bits of each band, one scan per bit. */
        for (int k = first, end = n; k < end; k++)
            for (int a = sc[k].al; a > 0 && n < 56; a--) {
                sc[n]    = sc[k];
                sc[n].ah = a;
                sc[n].al = a - 1;
                if (plain && c == 0 && bands == 2 && a == sc[k].al) {
                    /* As real encoders do: refine the two bands as one. */
                    if (k > first)
                        continue;
                    sc[n].se = 63;
                }
                n++;
            }
    }
    for (int a = dc_al; a > 0; a--) {
        sc[n] = (PScan) { m->nc, { 0, 1, 2, 3 }, 0, 0, a, a - 1 };
        n++;
    }
    if (plain)
        return n;

    /* Out of order, repeated, missing, or with parameters that make no
     * sense. */
    if (rnd(4) == 0) {
        int a = rnd(n), b = rnd(n);
        PScan t = sc[a];
        sc[a] = sc[b];
        sc[b] = t;
    }
    if (rnd(10) == 0) {
        sc[n] = sc[rnd(n)];
        n++;
    }
    if (rnd(10) == 0 && n > 1) {
        n--;
        sc[rnd(n)] = sc[n];
    }
    if (rnd(8) == 0) {
        PScan *s = &sc[rnd(n)];
        switch (rnd(7)) {
        case 0: s->se = rnd(256);                       break;
        case 1: s->ss = rnd(70);                        break;
        case 2: s->ah = rnd(16);                        break;
        case 3: s->al = rnd(16);                        break;
        case 4: s->nc = 1 + rnd(m->nc); s->comps[1] = rnd(m->nc); break;
        case 5: s->se = 63; s->ss = rnd(2);             break;
        case 6: s->comps[0] = rnd(m->nc);               break;
        }
    }
    return n;
}

/* Bits of an end-of-band run that are sent after its code. */
typedef struct Corr {
    uint8_t bit[1200];
    int n;
} Corr;

static void put_corr(BW *w, Corr *c)
{
    for (int i = 0; i < c->n; i++)
        bw_put(w, c->bit[i], 1);
    c->n = 0;
}

static void flush_eob(BW *w, const HT *ac, int *eobrun, Corr *be)
{
    if (*eobrun) {
        int nb = 0;
        while ((*eobrun >> nb) > 1)
            nb++;
        emit(w, ac, nb << 4);
        if (nb)
            bw_put(w, *eobrun & ((1 << nb) - 1), nb);
        *eobrun = 0;
    }
    put_corr(w, be);
}

static void prog_scan(Buf *b, const Model *m, const uint8_t *ids, const PScan *sc, int rst_markers)
{
    int at, dc[4], ac[4], count = 0, mb = 0, eobrun = 0, pred[4] = { 0 }, max_run;
    BW bw = { .b = b, .stuff = !odd(300) };
    static Corr be, br;
    const HT *act;

    be.n = br.n = 0;
    seg_start(b, 0xda, &at);
    put(b, odd(200) ? rnd(6) : sc->nc);
    for (int i = 0; i < sc->nc; i++) {
        dc[i] = odd(4) ? rnd(4) : !!sc->comps[i];
        ac[i] = odd(4) ? rnd(4) : !!sc->comps[i];
        for (int k = 0; k < 4 && !seq.ht[0][dc[i]].defined; k++)
            dc[i] = k;
        for (int k = 0; k < 4 && !seq.ht[1][ac[i]].defined; k++)
            ac[i] = k;
        put(b, odd(100) ? rnd(256) : ids[sc->comps[i]]);
        put(b, (odd(150) ? rnd(16) : dc[i]) << 4 | (odd(150) ? rnd(16) : ac[i]));
    }
    put(b, sc->ss);
    put(b, sc->se);
    put(b, (sc->ah & 15) << 4 | (sc->al & 15));
    seg_end(b, at);
    act = &seq.ht[1][ac[0] & 3];

    /* The longest end-of-band run the table has a code for (benchmark
     * streams get a table made for them, which has what they use). */
    if (plain_stream) {
        max_run = 0x7fff;
    } else {
        int nb = 0;
        while (nb < 14 && act->len[(nb + 1) << 4])
            nb++;
        max_run = (2 << nb) - 1;
    }

#define RESTART()                                                           \
    if (seq.restart && mb && mb % seq.restart == 0) {                       \
        flush_eob(&bw, act, &eobrun, &be);                                  \
        bw_flush(&bw, rnd(8) ? 1 : 0);                                      \
        if (rst_markers) {                                                  \
            put(b, 0xff);                                                   \
            put(b, 0xd0 + (rnd(30) ? count & 7 : rnd(8)));                  \
        }                                                                   \
        count++;                                                            \
        memset(pred, 0, sizeof(pred));                                      \
    }

    if (sc->ss == 0) {
        /* First coefficients: all of each MCU, or the blocks of one
         * component. */
        int c0 = sc->comps[0] % m->nc;
        int mbw = sc->nc > 1 ? m->bw[c0] / m->h[c0] : m->sw[c0];
        int mbh = sc->nc > 1 ? m->bh[c0] / m->v[c0] : m->sh[c0];
        for (int y = 0; y < mbh; y++)
            for (int x = 0; x < mbw && b->n < MAX_PKT - 4096; x++, mb++) {
                RESTART()
                for (int i = 0; i < sc->nc; i++) {
                    int c = sc->comps[i] % m->nc;
                    int hh = sc->nc > 1 ? m->h[c] : 1, vv = sc->nc > 1 ? m->v[c] : 1;
                    const HT *dct = &seq.ht[0][dc[i] & 3];
                    for (int by = 0; by < vv; by++)
                        for (int bx = 0; bx < hh; bx++) {
                            int row = vv * y + by, col = hh * x + bx, d, diff, s;
                            if (row >= m->bh[c] || col >= m->bw[c])
                                continue;
                            d = m->blk[c][row * m->bw[c] + col][0] >> (sc->al & 15);
                            if (sc->ah) {
                                bw_put(&bw, d & 1, 1);
                                continue;
                            }
                            diff    = d - pred[i];
                            pred[i] = d;
                            s       = size_of(diff);
                            if (s > 16 || (!counting && !dct->len[s])) {
                                diff = 0;
                                s    = 0;
                            }
                            emit(&bw, dct, s);
                            put_mag(&bw, diff, s);
                        }
                }
            }
    } else {
        /* A band of one component, block after block. */
        int c = sc->comps[0] % m->nc, al = sc->al & 15;
        int se = FFMIN(sc->se, 63), ss = FFMIN(sc->ss, 63);
        for (int y = 0; y < m->sh[c]; y++)
            for (int x = 0; x < m->sw[c] && b->n < MAX_PKT - 4096; x++, mb++) {
                const int16_t *blk = m->blk[c][y * m->bw[c] + x];
                int r = 0;
                RESTART()
                if (!sc->ah) {
                    for (int k = ss; k <= se; k++) {
                        int v = blk[k], t = FFMIN((v < 0 ? -v : v) >> al, 32767), sz;
                        if (!t) {
                            r++;
                            continue;
                        }
                        flush_eob(&bw, act, &eobrun, &be);
                        while (r > 15 && emit(&bw, act, 0xf0))
                            r -= 16;
                        sz = size_of(t);
                        if (r > 15 || !emit(&bw, act, r << 4 | sz)) {
                            r++;                /* no code for it: leave it out */
                            continue;
                        }
                        put_mag(&bw, v < 0 ? -t : t, sz);
                        r = 0;
                    }
                    if (r > 0 && ++eobrun >= max_run)
                        flush_eob(&bw, act, &eobrun, &be);
                } else {
                    /* One more bit of the band: a bit for every coefficient
                     * that is already non-zero, and the ones that become
                     * non-zero now, coded with the run of zeros before
                     * them. */
                    int eob = -1, absv[64];
                    for (int k = ss; k <= se; k++) {
                        absv[k] = (blk[k] < 0 ? -blk[k] : blk[k]) >> al;
                        if (absv[k] == 1)
                            eob = k;
                    }
                    br.n = 0;
                    for (int k = ss; k <= se; k++) {
                        int t = absv[k];
                        if (!t) {
                            r++;
                            continue;
                        }
                        while (r > 15 && k <= eob) {
                            flush_eob(&bw, act, &eobrun, &be);
                            emit(&bw, act, 0xf0);
                            r -= 16;
                            put_corr(&bw, &br);
                        }
                        if (t > 1) {
                            br.bit[br.n++] = t & 1;
                            continue;
                        }
                        flush_eob(&bw, act, &eobrun, &be);
                        emit(&bw, act, r << 4 | 1);
                        bw_put(&bw, blk[k] >= 0, 1);
                        put_corr(&bw, &br);
                        r = 0;
                    }
                    if (r > 0 || br.n > 0) {
                        eobrun++;
                        memcpy(be.bit + be.n, br.bit, br.n);
                        be.n += br.n;
                        br.n  = 0;
                        if (eobrun >= max_run || be.n > 1000)
                            flush_eob(&bw, act, &eobrun, &be);
                    }
                }
            }
    }
#undef RESTART
    flush_eob(&bw, act, &eobrun, &be);
    bw_flush(&bw, plain_stream || rnd(3) ? 1 : 0);
    if (odd(30) && b->n > at + 12)
        b->n -= 1 + rnd(b->n - at - 12 < 6 ? b->n - at - 12 : 6);
}

/* A Huffman table made for the symbols a stream uses (the procedure of
 * the JPEG standard, section K.2), as real encoders of progressive
 * pictures do. */
static void ht_optimal(HT *t, long *freq)
{
    int bits[34] = { 0 }, codesize[257] = { 0 }, others[257], i, j, p = 0, used = 0;

    for (i = 0; i < 256; i++)
        used += freq[i] != 0;
    if (!used)
        return;
    for (i = 0; i < 257; i++)
        others[i] = -1;
    freq[256] = 1;
    for (;;) {
        int c1 = -1, c2 = -1;
        long v = 1000000000L;
        for (i = 0; i <= 256; i++)
            if (freq[i] && freq[i] <= v) {
                v  = freq[i];
                c1 = i;
            }
        v = 1000000000L;
        for (i = 0; i <= 256; i++)
            if (freq[i] && freq[i] <= v && i != c1) {
                v  = freq[i];
                c2 = i;
            }
        if (c2 < 0)
            break;
        freq[c1] += freq[c2];
        freq[c2]  = 0;
        for (codesize[c1]++; others[c1] >= 0; codesize[c1]++)
            c1 = others[c1];
        others[c1] = c2;
        for (codesize[c2]++; others[c2] >= 0; codesize[c2]++)
            c2 = others[c2];
    }
    for (i = 0; i <= 256; i++)
        if (codesize[i])
            bits[FFMIN(codesize[i], 32)]++;
    for (i = 32; i > 16; i--)
        while (bits[i] > 0) {
            for (j = i - 2; bits[j] == 0; j--)
                ;
            bits[i]     -= 2;
            bits[i - 1] += 1;
            bits[j + 1] += 2;
            bits[j]     -= 1;
        }
    while (bits[i] == 0)
        i--;
    bits[i]--;                  /* the code that stays unused */
    for (i = 1; i <= 16; i++)
        t->bits[i - 1] = bits[i];
    memset(t->vals, 0, sizeof(t->vals));
    for (i = 1; i <= 32; i++)
        for (j = 0; j < 256; j++)
            if (codesize[j] == i)
                t->vals[p++] = j;
    ht_finish(t);
}

static void write_progressive(Buf *b, const Model *m, const PScan *sc, int n, const uint8_t *ids, int rst_markers)
{
    for (int i = 0; i < n && b->n < MAX_PKT - 8192; i++) {
        prog_scan(b, m, ids, &sc[i], rst_markers);
        if (!plain_stream && !counting && rnd(20) == 0) {       /* a table changes between scans */
            int at, class = rnd(2), index = rnd(2);
            new_table(class, index, 1);
            seg_start(b, 0xc4, &at);
            write_dht_body(b, class, index, &seq.ht[class][index]);
            seg_end(b, at);
        }
    }
}

static void write_dqt_table(Buf *b, int index, const uint8_t *q)
{
    int at;

    seg_start(b, 0xdb, &at);
    put(b, index);
    for (int i = 0; i < 64; i++)
        put(b, q[i]);
    seg_end(b, at);
}

/* What kind of packet: kept apart from the random choices in the picture
 * so that the benchmark can ask for a plain one. */
typedef struct Pic {
    int w, h;
    int layout;
    int sof;                    /* marker */
    int bits;
    int plain;                  /* nothing unusual: benchmark */
    int rgb;                    /* plain pictures: component ids R, G, B */
    int adobe;                  /* plain pictures: an Adobe segment with transform adobe - 1 */
    Style st;
    const Model *photo;         /* coefficients to code, instead of random ones */
    const uint8_t (*qt)[64];    /* and their two quantisation tables */
} Pic;

/* Where the scans of the picture written last begin in its packet, and the
 * scans of a picture whose headers went out alone in the packet before
 * (see gen). */
static int scans_at;
static Buf tail;

static void write_picture(Buf *b, const Pic *p)
{
    const struct Layout *lay = &layouts[p->layout];
    uint8_t ids[4] = { 1, 2, 3, 4 }, qidx[4] = { 0, 1, 1, 0 };
    int at, plain = p->plain, comps[4] = { 0, 1, 2, 3 }, rst_markers = 1;
    int tables, soi = plain || rnd(25), scans, npsc = 0, keep_tables = 0;
    /* A progressive frame header mostly gets progressive scans; now and
     * then the scans of a sequential picture, which the decoder reads as
     * scans of first coefficients. */
    int progressive = p->sof == 0xc2 && (plain || rnd(8));
    static Model pm;
    static PScan psc[64];
    const Model *m = p->photo ? p->photo : &pm;

    plain_stream = plain;
    if (progressive) {
        if (!p->photo) {
            model_init(&pm, lay, p->w, p->h);
            model_random(&pm, &p->st);
        }
        npsc = prog_script(psc, m, plain);
    }

    if (!plain) {
        switch (rnd(12)) {
        case 0: ids[0] = 'R'; ids[1] = 'G'; ids[2] = 'B'; break;
        case 1: ids[0] = 0; ids[1] = 1; ids[2] = 2; ids[3] = 3; break;
        case 2: for (int i = 0; i < 4; i++) ids[i] = rnd(256); break;
        case 3: ids[1] = ids[0]; break;
        }
        if (lay->rgb && rnd(4))
            memcpy(ids, "RGB", 3);
        if (lay->n == 4 && rnd(3) == 0)
            memcpy(ids, "CMYK", 4);
        if (rnd(6) == 0)
            for (int i = 0; i < 4; i++)
                qidx[i] = rnd(4);
    } else if (p->rgb) {
        memcpy(ids, "RGB", 3);
    }

    if (soi) {
        marker(b, 0xd8);
        seq.restart = 0;
    }
    if (!plain) {
        for (int k = rnd(3) ? 0 : 1 + rnd(2); k > 0; k--)
            write_app(b);
        /* Adobe: mostly "no colour transform"; with four components, where
         * it decides what is done with them, half of the pictures have one,
         * mostly CMYK or YCCK. */
        if (rnd(16) == 0 || (lay->n == 4 && rnd(2)))
            write_adobe(b, lay->n == 4 ? (rnd(6) ? 2 * rnd(2) : rnd(4)) : rnd(4) ? 0 : rnd(3));
        if (rnd(6) == 0)
            write_com(b);
    } else if (p->adobe) {
        write_adobe(b, p->adobe - 1);
    }

    /* Tables: none (the decoder's own, from earlier packets), the
     * standard ones, or new ones. */
    tables = plain ? 1 : rnd(10) < 3 ? 0 : rnd(10) < 5 ? 1 : 2;
    if (p->qt) {
        write_dqt_table(b, 0, p->qt[0]);
        write_dqt_table(b, 1, p->qt[1]);
    } else if (plain || rnd(4))
        for (int i = 0; i < (lay->n > 1 ? 2 : 1) + (!plain && rnd(8) == 0); i++)
            write_dqt(b, i & 3, plain ? 0 : rnd(8) ? rnd(2) : 2 + rnd(2));
    if (plain && progressive) {
        /* Tables made for this picture: code it once to count. */
        int saved = b->n;
        for (int k = 0; k < 4; k++)
            new_table(k >> 1, k & 1, 0);
        memset(ht_freq, 0, sizeof(ht_freq));
        counting = 1;
        write_progressive(b, m, psc, npsc, ids, 1);
        counting = 0;
        b->n     = saved;
        for (int k = 0; k < 4; k++)
            ht_optimal(&seq.ht[k >> 1][k & 1], ht_freq[k >> 1][k & 1]);
        keep_tables = 1;
    }
    if (tables) {
        int combined = rnd(2);
        if (combined)
            seg_start(b, 0xc4, &at);
        for (int class = 0; class < 2; class++)
            for (int index = 0; index < (lay->n > 1 ? 2 : 1) + (!plain && rnd(6) == 0 ? rnd(3) : 0) && index < 4; index++) {
                if (!keep_tables)
                    new_table(class, index, tables == 2);
                if (!combined)
                    seg_start(b, 0xc4, &at);
                write_dht_body(b, class, index, &seq.ht[class][index]);
                if (!combined)
                    seg_end(b, at);
            }
        if (combined)
            seg_end(b, at);
    }
    if (!plain && rnd(3) == 0) {
        int mbw = (p->w + 7) / 8;
        seg_start(b, 0xdd, &at);
        seq.restart = rnd(3) ? 1 + rnd(2 * mbw + 2) : rnd(2) ? mbw : 1;
        put16(b, seq.restart);
        seg_end(b, at);
        rst_markers = rnd(20) != 0;
    }

    /* Frame header. */
    seg_start(b, p->sof, &at);
    put(b, p->bits);
    put16(b, p->h);
    put16(b, p->w);
    put(b, !plain && rnd(150) == 0 ? rnd(6) : lay->n);
    for (int i = 0; i < lay->n; i++) {
        put(b, ids[i]);
        put(b, lay->hv[i]);
        put(b, !plain && rnd(150) == 0 ? rnd(8) : qidx[i]);
    }
    seg_end(b, at);
    if (!plain && rnd(30) == 0)
        write_com(b);

    /* Scans: one with every component, or one per component, or (rarely)
     * something else. */
    scans_at = b->n;
    /* An Adobe segment after the frame header: the pixel format is chosen
     * by then, the colour step at the end of the picture is not. */
    if (!plain && (lay->n == 4 ? rnd(6) == 0 : rnd(80) == 0))
        write_adobe(b, rnd(6) ? 2 * rnd(2) : rnd(4));
    scans = progressive ? 99 : plain || lay->n == 1 ? 11 : rnd(12);
    switch (scans) {
    case 99:
        write_progressive(b, m, psc, npsc, ids, rst_markers);
        break;
    default:
        write_scan(b, p->w, p->h, lay, ids, comps, lay->n, &p->st, rst_markers);
        break;
    case 0: case 1: case 2:
        for (int i = 0; i < lay->n; i++) {
            write_scan(b, p->w, p->h, lay, ids, comps + i, 1, &p->st, rst_markers);
            if (rnd(8) == 0) {                  /* a table changes between scans */
                int class = rnd(2), index = rnd(2);
                new_table(class, index, 1);
                seg_start(b, 0xc4, &at);
                write_dht_body(b, class, index, &seq.ht[class][index]);
                seg_end(b, at);
            }
        }
        break;
    case 3:
        comps[0] = rnd(lay->n);
        comps[1] = rnd(lay->n);
        write_scan(b, p->w, p->h, lay, ids, comps, 1 + rnd(2), &p->st, rst_markers);
        if (rnd(2))
            write_scan(b, p->w, p->h, lay, ids, comps, 1, &p->st, rst_markers);
        break;
    }
    if (!plain && lay->n == 4 && rnd(12) == 0)  /* or after the scans */
        write_adobe(b, rnd(6) ? 2 * rnd(2) : rnd(4));
    if (plain || rnd(12))
        marker(b, 0xd9);
    seq.last_w = p->w;
    seq.last_h = p->h;
}

/* Debugging aid: with FFSAFE_MJPEG_DUMP=file in the environment, the
 * configuration and the packets of the current fuzz case (generated
 * streams only) are kept in that file, so that results/mjpeg-replay.c can
 * run a failing case again and show where the frames differ. The case is
 * held in memory and written when the fuzzer exits, which it does at the
 * first mismatch. */
static int dump_calls;
static const char *dump_path;
static uint8_t *dump_buf;
static size_t dump_len, dump_cap;

static void dump_write(void)
{
    FILE *f = fopen(dump_path, "wb");
    if (f) {
        fwrite(dump_buf, 1, dump_len, f);
        fclose(f);
    }
}

static void dump(int tag, const void *data, int n)
{
    static int checked;

    if (!checked) {
        checked   = 1;
        dump_path = getenv("FFSAFE_MJPEG_DUMP");
        if (dump_path)
            atexit(dump_write);
    }
    if (!dump_path)
        return;
    if (tag == 'C')
        dump_len = 0;
    if (dump_len + n + 8 > dump_cap) {
        dump_cap = 2 * (dump_len + n + 8);
        dump_buf = realloc(dump_buf, dump_cap);
        if (!dump_buf)
            exit(3);
    }
    dump_buf[dump_len++] = tag;
    memcpy(dump_buf + dump_len, &n, sizeof(n));
    memcpy(dump_buf + dump_len + sizeof(n), data, n);
    dump_len += sizeof(n) + n;
}

static void config(Cfg *cfg)
{
    (void)cfg;
    reset_seq();
    dump_calls = 0;
    tail.n     = 0;
}

/* Avoided input class B: a second class of input, described in the
 * project's private notes, is kept out of the fuzz for the same reason as
 * class A. It spans packets, so it is removed from every generated and
 * every mutated packet. It too is delegated input.
 * FFSAFE_MJPEG_AVOID_B=off in the environment lets it through. */
static void avoid_b(Buf *b)
{
    static int off = -1;

    if (off < 0)
        off = getenv("FFSAFE_MJPEG_AVOID_B") != NULL;
    if (off)
        return;
    for (int i = 1; i + 3 < b->n; i++) {
        int m = b->d[i];
        if (b->d[i - 1] == 0xff && ((m >= 0xc0 && m <= 0xc3) || m == 0xf7) && b->d[i + 3] == 9)
            b->d[i + 3] = 8;
        if (!memcmp(b->d + i - 1, "LJIF", 4))
            b->d[i + 2] = 'G';
    }
}

static void fixup(Buf *b, const Cfg *cfg)
{
    (void)cfg;
    avoid_b(b);
    dump('F', b->d, b->n);
}

/* opt[0]: which IDCT the C decoder gets (the port follows, or delegates);
 * opt[1]: which of the port's IDCTs (0 AVX2, 1 portable, 2 SSE2); opt[2]: decoder options;
 * opt[3]: codec tag and the like. */
static void options(Cfg *cfg)
{
    switch (rnd(16)) {
    case 0: case 1: cfg->opt[0] = 1; break;     /* no CPU extensions: C IDCT */
    case 2:         cfg->opt[0] = 2; break;     /* C IDCT by option */
    case 3:         cfg->opt[0] = 3; break;     /* -idct simple, as in FFmpeg's tests */
    case 4:         cfg->opt[0] = 4 + rnd(5); break;    /* not ported: another IDCT, lowres */
    default:        cfg->opt[0] = 0; break;
    }
    cfg->opt[1] = rnd(8) < 2 ? 1 : rnd(6) == 0 ? 2 : 0;
    cfg->opt[2] = (rnd(5) == 0) | (rnd(24) == 0) << 1 | (rnd(40) == 0) << 2 | (rnd(40) == 0) << 3 |
                  (rnd(30) == 0) << 4;
    cfg->opt[3] = rnd(4) ? 0 : 1 + rnd(8);
    if (cfg->opt[2] & 2) {
        /* Tables in the extradata, for the option extern_huff. */
        static Buf e;
        HT t;
        e.n = 0;
        put(&e, 0); put(&e, 0);
        for (int k = rnd(3); k >= 0; k--) {
            int class = rnd(2), index = rnd(4);
            ht_random(&t, class);
            write_dht_body(&e, class, index, &t);
        }
        if (e.n <= (int)sizeof(cfg->extradata) && rnd(8)) {
            AV_WB16(e.d, e.n);
            memcpy(cfg->extradata, e.d, e.n);
            cfg->extradata_size = e.n;
        } else {
            cfg->extradata_size = 16;
            memset(cfg->extradata, 0x11, 16);
        }
    }
}

static void setup(AVCodecContext *ctx, const Cfg *cfg)
{
    static const uint32_t tags[] = {
        MKTAG('M', 'J', 'P', 'G'), MKTAG('M', 'J', 'P', 'G'), MKTAG('m', 'j', 'p', 'g'), MKTAG('A', 'V', 'R', 'n'),
        MKTAG('A', 'V', 'D', 'J'), MKTAG('M', 'T', 'S', 'J'), MKTAG('j', 'p', 'e', 'g'), 0,
    };

    if (!dump_calls++)
        dump('C', cfg, sizeof(*cfg));
    av_force_cpu_flags(cfg->opt[0] == 1 ? 0 : -1);
    mjpeg_rs_set_simd(cfg->opt[1] == 1 ? 0 : cfg->opt[1] == 2 ? 1 : 2);
    switch (cfg->opt[0]) {
    case 2: ctx->idct_algo = FF_IDCT_SIMPLEARM; break;
    case 3: ctx->idct_algo = FF_IDCT_SIMPLE;    break;
    case 4: ctx->idct_algo = FF_IDCT_INT;       break;
    case 5: ctx->idct_algo = FF_IDCT_FAAN;      break;
    case 6: case 7: case 8: ctx->lowres = cfg->opt[0] - 5; break;
    }
    if (cfg->opt[2] & 1)
        ctx->err_recognition |= AV_EF_EXPLODE;
    if (cfg->opt[2] & 2) {
        av_opt_set_int(ctx->priv_data, "extern_huff", 1, 0);
        if (!ctx->extradata && cfg->extradata_size) {       /* seed files */
            ctx->extradata = av_mallocz(cfg->extradata_size + AV_INPUT_BUFFER_PADDING_SIZE);
            memcpy(ctx->extradata, cfg->extradata, cfg->extradata_size);
            ctx->extradata_size = cfg->extradata_size;
        }
    }
    if (cfg->opt[2] & 4)
        ctx->skip_frame = AVDISCARD_ALL;
    if (cfg->opt[2] & 8)
        ctx->field_order = AV_FIELD_BB;
    if (cfg->opt[2] & 16)
        ctx->bits_per_raw_sample = rnd(2) ? 8 : 12;
    if (cfg->opt[3])
        ctx->codec_tag = tags[cfg->opt[3] - 1];
}

static void gen(Buf *b, const Cfg *cfg)
{
    static const uint8_t sofs[] = { 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc1, 0xc1,
                                    0xc2, 0xc2, 0xc2, 0xc2, 0xc2, 0xc2, 0xc3, 0xf7, 0xc5, 0xc9 };
    Pic p = { 0 };
    int at;

    avoid_a = (cfg->opt[3] == 4 || cfg->opt[3] == 5) && !getenv("FFSAFE_MJPEG_AVOID_A");
    b->n = 0;
    if (tail.n) {                               /* the scans of the picture begun in the last packet */
        memcpy(b->d, tail.d, tail.n);
        b->n   = tail.n;
        tail.n = 0;
        avoid_b(b);
        dump('P', b->d, b->n);
        return;
    }
    switch (rnd(40)) {
    case 0:                                     /* noise */
        for (int n = 1 + rnd(rnd(4) ? 64 : 2048); n > 0; n--)
            put(b, rnd(256));
        avoid_b(b);
        dump('P', b->d, b->n);
        return;
    case 1: case 2:                             /* tables only */
        if (rnd(2))
            marker(b, 0xd8), seq.restart = 0;
        for (int k = 1 + rnd(3); k > 0; k--)
            write_dqt(b, rnd(4), rnd(4));
        for (int k = rnd(4); k > 0; k--) {
            int class = rnd(2), index = rnd(3) ? rnd(2) : rnd(4);
            new_table(class, index, rnd(3) != 0);
            seg_start(b, 0xc4, &at);
            write_dht_body(b, class, index, &seq.ht[class][index]);
            seg_end(b, at);
        }
        if (rnd(3) == 0) {
            seg_start(b, 0xdd, &at);
            seq.restart = rnd(20);
            put16(b, seq.restart);
            seg_end(b, at);
        }
        if (rnd(4) == 0)
            marker(b, 0xd9);
        avoid_b(b);
        dump('P', b->d, b->n);
        return;
    }

    /* A picture. Mostly of the size the decoder was opened with; a first
     * picture of about half that height is taken for a field of an
     * interlaced one, which the port leaves to the C decoder. */
    p.w = cfg->w;
    p.h = cfg->h;
    switch (rnd(16)) {
    case 0: p.h = (cfg->h + 1) / 2;                     break;
    case 1: p.w = 1 + rnd(48); p.h = 1 + rnd(48);       break;
    case 2: if (seq.last_w) { p.w = seq.last_w; p.h = seq.last_h; } break;
    case 3: p.h = cfg->h + 1;                           break;
    }
    p.layout = rnd(8) == 0 ? rnd(sizeof(layouts) / sizeof(layouts[0])) :
               rnd(4) == 0 ? stretched[rnd(sizeof(stretched))] :
               rnd(5) == 0 ? four[rnd(sizeof(four))] : rnd(6);
    p.sof    = sofs[rnd(sizeof(sofs))];
    p.bits   = rnd(20) ? 8 : rnd(3) ? 12 : rnd(18);
    p.st.dc_only   = rnd(8) == 0;
    p.st.dense     = rnd(10) == 0;
    p.st.range     = rnd(3) ? 0 : 1 + rnd(2);
    p.st.no_eob    = rnd(30) == 0;
    p.st.per_block = 1 + rnd(8);
    write_picture(b, &p);

    if (rnd(24) == 0 && scans_at > 0 && scans_at < b->n) {
        /* The headers now, the scans in the next packet: for a sequential
         * picture the port takes in the frame header and gets the frame
         * buffer, and the C decoder finishes the picture. */
        tail.n = b->n - scans_at;
        memcpy(tail.d, b->d + scans_at, tail.n);
        b->n = scans_at;
    } else if (rnd(25) == 0) {                  /* a second picture in the packet */
        p.layout = rnd(6);
        write_picture(b, &p);
    } else if (rnd(25) == 0) {
        for (int n = 1 + rnd(30); n > 0; n--)
            put(b, rnd(4) ? rnd(256) : 0xff);
    }
    avoid_b(b);
    dump('P', b->d, b->n);
}

static const uint8_t zigzag[64] = {
     0,  1,  8, 16,  9,  2,  3, 10, 17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
};

/* The next frame of one of the benchmark clips (a photograph coded by
 * FFmpeg's encoder) as coefficients: decoded with FFmpeg's C decoder, cut
 * to w x h, transformed and quantised here. This gives real picture
 * content for progressive streams, which FFmpeg cannot encode. The clip
 * is looked for next to the harness (ROOT/harness, ROOT/clips). */
static int photo_model(Model *m, const struct Layout *lay, int w, int h, const char *clip,
                       const uint8_t qt[2][64])
{
    static AVFormatContext *fmt;
    static AVCodecContext *dec;
    static AVFrame *frame;
    static AVPacket *pkt;
    static char open_name[64];
    static float cs[8][8];
    const AVPixFmtDescriptor *desc;

    if (strcmp(open_name, clip)) {
        char path[640], *slash;
        const AVCodec *codec = avcodec_find_decoder_by_name("mjpeg");
        ssize_t n = readlink("/proc/self/exe", path, 400);

        avformat_close_input(&fmt);
        avcodec_free_context(&dec);
        if (n < 0)
            return -1;
        path[n] = 0;
        if (!(slash = strrchr(path, '/')))
            return -1;
        snprintf(slash, 200, "/../clips/mjpeg/%s", clip);
        if (avformat_open_input(&fmt, path, NULL, NULL) < 0 || avformat_find_stream_info(fmt, NULL) < 0)
            return -1;
        dec = avcodec_alloc_context3(codec);
        avcodec_parameters_to_context(dec, fmt->streams[0]->codecpar);
        if (avcodec_open2(dec, codec, NULL) < 0)
            return -1;
        if (!frame) {
            frame = av_frame_alloc();
            pkt   = av_packet_alloc();
        }
        snprintf(open_name, sizeof(open_name), "%s", clip);
        for (int x = 0; x < 8; x++)
            for (int u = 0; u < 8; u++)
                cs[x][u] = cos((2 * x + 1) * u * 3.14159265358979323846 / 16) * (u ? 0.5 : 0.35355339059327373);
    }
    for (int tries = 0;; tries++) {
        int r = av_read_frame(fmt, pkt);
        if (r < 0) {
            if (tries > 2)
                return -1;
            av_seek_frame(fmt, 0, 0, AVSEEK_FLAG_BACKWARD);
            avcodec_flush_buffers(dec);
            continue;
        }
        r = avcodec_send_packet(dec, pkt);
        av_packet_unref(pkt);
        if (r >= 0 && avcodec_receive_frame(dec, frame) >= 0)
            break;
        if (tries > 50)
            return -1;
    }
    desc = av_pix_fmt_desc_get(frame->format);
    if (!desc || frame->width < w || frame->height < h || FFMIN(lay->n, 3) > av_pix_fmt_count_planes(frame->format))
        return -1;

    model_init(m, lay, w, h);
    for (int c = 0; c < m->nc; c++) {
        /* A fourth component is the luma again. */
        int sp = c == 3 ? 0 : c;
        int pw = sp ? AV_CEIL_RSHIFT(w, desc->log2_chroma_w) : w;
        int ph = sp ? AV_CEIL_RSHIFT(h, desc->log2_chroma_h) : h;
        for (int by = 0; by < m->bh[c]; by++)
            for (int bx = 0; bx < m->bw[c]; bx++) {
                float in[8][8], tmp[8][8];
                int16_t *blk = m->blk[c][by * m->bw[c] + bx];
                for (int y = 0; y < 8; y++)
                    for (int x = 0; x < 8; x++)
                        in[y][x] = frame->data[sp][FFMIN(by * 8 + y, ph - 1) * frame->linesize[sp] +
                                                   FFMIN(bx * 8 + x, pw - 1)] - 128.0f;
                for (int y = 0; y < 8; y++)
                    for (int u = 0; u < 8; u++) {
                        float sum = 0;
                        for (int x = 0; x < 8; x++)
                            sum += in[y][x] * cs[x][u];
                        tmp[y][u] = sum;
                    }
                for (int k = 0; k < 64; k++) {
                    int v = zigzag[k] >> 3, u = zigzag[k] & 7;
                    float sum = 0;
                    for (int y = 0; y < 8; y++)
                        sum += tmp[y][u] * cs[y][v];
                    blk[k] = av_clip(lrintf(sum / qt[c != 0][k]), -1023, 1023);
                }
            }
    }
    return 0;
}

/* Single-layout streams for what FFmpeg's encoder cannot write: three
 * layouts and two extremes of coefficient density (sequential, standard
 * tables, small random values), and progressive pictures (tables made for
 * the picture, the usual scan sequence) from random values and from the
 * photographs of two benchmark clips. */
static AVPacket *synth(const char *kind, Cfg *cfg)
{
    static Buf b;
    static Model photo;
    static uint8_t qt[2][64];
    const char *clip = NULL;
    AVPacket *pkt;
    Pic p = { .w = cfg->w, .h = cfg->h, .sof = 0xc0, .bits = 8, .plain = 1, .st = { .per_block = 5 } };

    if (!strcmp(kind, "gray")) {
        p.layout = 0;
    } else if (!strcmp(kind, "411")) {
        p.layout = 4;
    } else if (!strcmp(kind, "440")) {
        p.layout = 5;
    } else if (!strcmp(kind, "420-dc-only")) {
        p.layout     = 3;
        p.st.dc_only = 1;
    } else if (!strcmp(kind, "444-dense")) {
        p.layout   = 1;
        p.st.dense = 1;
    } else if (!strcmp(kind, "prog-420")) {
        p.layout = 3;
        p.sof    = 0xc2;
    } else if (!strcmp(kind, "prog-gray")) {
        p.layout = 0;
        p.sof    = 0xc2;
    } else if (!strcmp(kind, "prog-photo-420")) {
        p.layout = 3;
        p.sof    = 0xc2;
        clip     = "420-photo-1408x1152-q4.avi";
    } else if (!strcmp(kind, "prog-photo-444")) {
        p.layout = 1;
        p.sof    = 0xc2;
        clip     = "444-photo-1408x1152-q2.avi";
    } else if (!strcmp(kind, "stretch-h2")) {           /* 4:2:0 planes, chroma at a quarter of the width */
        p.layout = 10;
    } else if (!strcmp(kind, "stretch-h3")) {           /* 4:4:4 planes, chroma at a third */
        p.layout = 16;
    } else if (!strcmp(kind, "stretch-h4-rgb")) {       /* R at a quarter, B at half the width of G */
        p.layout = 24;
        p.rgb    = 1;
    } else if (!strcmp(kind, "stretch-v2")) {           /* 4:2:0 planes, chroma at a quarter of the height */
        p.layout = 34;
    } else if (!strcmp(kind, "stretch-v3")) {           /* 4:2:0 planes, chroma at a third of the height */
        p.layout = 19;
    } else if (!strcmp(kind, "prog-stretch-hv")) {      /* progressive; the third plane at half width and height */
        p.layout = 26;
        p.sof    = 0xc2;
        p.rgb    = 1;
    } else if (!strcmp(kind, "four-444")) {             /* four planes, nothing done to them */
        p.layout = 14;
    } else if (!strcmp(kind, "four-420")) {             /* 4:2:0 and a fourth plane at full size */
        p.layout = 15;
    } else if (!strcmp(kind, "cmyk")) {                 /* CMYK: multiplied out, planes exchanged */
        p.layout = 14;
        p.adobe  = 1;
    } else if (!strcmp(kind, "ycck")) {                 /* YCCK: multiplied out */
        p.layout = 14;
        p.adobe  = 3;
    } else if (!strcmp(kind, "ycck-420")) {             /* chroma stretched both ways first */
        p.layout = 15;
        p.adobe  = 3;
    } else if (!strcmp(kind, "cmyk-half")) {            /* M, Y and K stretched both ways first */
        p.layout = 39;
        p.adobe  = 1;
    } else if (!strcmp(kind, "prog-ycck-420")) {        /* progressive, from the photograph */
        p.layout = 15;
        p.adobe  = 3;
        p.sof    = 0xc2;
        clip     = "420-photo-1408x1152-q4.avi";
    } else {
        return NULL;
    }
    reset_seq();
    if (clip) {
        for (int k = 0; k < 64; k++) {
            qt[0][k] = 2 + k / 3;
            qt[1][k] = 3 + k / 2;
        }
        if (photo_model(&photo, &layouts[p.layout], cfg->w, cfg->h, clip, qt) < 0)
            return NULL;
        p.photo = &photo;
        p.qt    = qt;
    }
    b.n = 0;
    write_picture(&b, &p);
    if (b.n >= MAX_PKT - 8192)
        return NULL;
    pkt = av_packet_alloc();
    av_new_packet(pkt, b.n);
    memcpy(pkt->data, b.d, b.n);
    return pkt;
}

static const uint8_t interesting[] = {
    0x00, 0x01, 0x08, 0x0c, 0x11, 0x12, 0x21, 0x22, 0x41, 0x3f, 0x7f, 0x80, 0xc0, 0xc1, 0xc2, 0xc3, 0xc4,
    0xd0, 0xd1, 0xd7, 0xd8, 0xd9, 0xda, 0xdb, 0xdd, 0xe0, 0xe1, 0xe2, 0xee, 0xf7, 0xfe, 0xff, 0xff, 0xff,
};

const CodecOps ops_mjpeg = {
    .name           = "mjpeg",
    .c_name         = "mjpeg",
    .rs_name        = "mjpeg_rs",
    .id             = AV_CODEC_ID_MJPEG,
    .interesting    = interesting,
    .nb_interesting = sizeof(interesting),
    .config         = config,
    .gen            = gen,
    .options        = options,
    .setup          = setup,
    .fixup          = fixup,
    .synth_kinds    = "gray 411 440 420-dc-only 444-dense prog-gray prog-420 prog-photo-420 prog-photo-444 "
                      "stretch-h2 stretch-h3 stretch-h4-rgb stretch-v2 stretch-v3 prog-stretch-hv "
                      "four-444 four-420 cmyk ycck ycck-420 cmyk-half prog-ycck-420",
    .synth          = synth,
};
