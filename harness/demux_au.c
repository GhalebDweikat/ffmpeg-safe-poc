/*
 * Sun AU: file generator for the demuxer fuzzer.
 *
 * A file is ".snd", five big-endian 32-bit fields (header size, data
 * size, encoding, sample rate, channels), an annotation field that fills
 * the rest of the header, and the samples.
 */

#include <string.h>

#include "demux.h"

uint32_t au_rs_panics(void);

static void be32(Buf *b, uint32_t v)
{
    put(b, v >> 24);
    put(b, v >> 16);
    put(b, v >> 8);
    put(b, v);
}

/* Every encoding the demuxer knows, with its bits per sample. */
static const struct { uint32_t id; int bits; } encodings[] = {
    { 1, 8 }, { 2, 8 }, { 3, 16 }, { 4, 24 }, { 5, 32 }, { 6, 32 }, { 7, 64 },
    { 23, 4 }, { 24, 4 }, { 25, 3 }, { 26, 5 }, { 27, 8 }, { 0x37323632, 2 },
};
#define NB_ENCODINGS (sizeof(encodings) / sizeof(encodings[0]))

static uint32_t edge32(void)
{
    static const uint32_t v[] = {
        0, 1, 2, 23, 24, 25, 0x7F, 0x80, 0xFF, 0x100, 0xFFFF, 0x10000,
        0x7FFFFFFE, 0x7FFFFFFF, 0x80000000, 0x80000001, 0xFFFFFFFE, 0xFFFFFFFF,
    };
    return v[rnd(sizeof(v) / sizeof(v[0]))];
}

static uint32_t any32(void)
{
    switch (rnd(3)) {
    case 0:  return edge32();
    case 1:  return (uint32_t)rnd64() >> rnd(32);
    default: return (uint32_t)rnd64();
    }
}

static void text(Buf *b, int max)
{
    int n = rnd(max + 1);
    while (n--)
        put(b, rnd(8) ? 'a' + rnd(26) : " \t=\n\r.-AZ\x80\xff"[rnd(12)]);
}

/* An annotation field of roughly the given kind. */
static void annotation(Buf *b)
{
    static const char *const keys[] = {
        "title", "artist", "album", "track", "genre", "TITLE", "Artist",
        "aLbUm", "date", "comment", "titl", "titles", " title", "", "track\n",
    };
    int lines, kind = rnd(10);

    if (kind == 0) {                    /* a plain comment, zero padded */
        text(b, 40);
        for (int i = rnd(8); i > 0; i--)
            put(b, 0);
        return;
    }
    lines = kind < 6 ? 1 + rnd(4) : rnd(40);
    for (int i = 0; i < lines; i++) {
        const char *k = keys[rnd(sizeof(keys) / sizeof(keys[0]))];
        if (rnd(12) == 0) {             /* a line with no '=' */
            text(b, 12);
        } else {
            for (; *k; k++)
                put(b, *k);
            put(b, '=');
            /* Mostly short values; now and then one that is longer than
             * a read of the header reader or of the I/O buffer. */
            text(b, rnd(40) ? 12 : rnd(2) ? 1100 : 5000);
        }
        switch (rnd(12)) {
        case 0:  put(b, 0); break;
        case 1:  break;
        case 2:  put(b, '\r'); put(b, '\n'); break;
        default: put(b, '\n');
        }
    }
    if (rnd(3))
        put(b, 0);
    for (int i = rnd(4) ? 0 : rnd(6); i > 0; i--)
        put(b, rnd(2) ? 0 : rnd(256));
}

static void gen(Buf *b)
{
    int e = rnd(NB_ENCODINGS);
    uint32_t id = encodings[e].id, rate, channels, header_size, data_size;
    uint32_t limit = INT32_MAX / (128 * encodings[e].bits);
    int ann_start, ann_len, data_len, block;

    if (rnd(20) == 0)
        id = rnd(2) ? rnd(40) : any32();

    switch (rnd(8)) {
    case 0:  channels = limit - 2 + rnd(5); break;      /* around the limit */
    case 1:  channels = any32(); break;
    case 2:  channels = 3 + rnd(300); break;
    default: channels = 1 + rnd(2);
    }
    switch (rnd(8)) {
    case 0:  rate = any32(); break;
    case 1:  rate = 1 + rnd(200); break;
    /* Rates that make channels * rate * bits pass 2^32. */
    case 2:  rate = 0xFFFFFFFFu / (channels ? channels : 1) / encodings[e].bits + rnd(3); break;
    default: {
        static const uint32_t rates[] = { 8000, 11025, 16000, 22050, 44100, 48000, 96000, 192000 };
        rate = rates[rnd(8)];
    }
    }

    b->n = 0;
    put(b, '.'); put(b, 's'); put(b, 'n'); put(b, 'd');
    be32(b, 0);                         /* header size, below */
    be32(b, 0);                         /* data size, below */
    be32(b, id);
    be32(b, rate);
    be32(b, channels);
    ann_start = b->n;
    if (rnd(3))
        annotation(b);
    ann_len = b->n - ann_start;

    /* Samples: from nothing to a few packets' worth. A packet is about a
     * tenth of a second, so slow streams get many packets from little. */
    block = encodings[e].bits * (channels < 4096 ? channels : 1) / 8;
    switch (rnd(10)) {
    case 0:  data_len = 0; break;
    case 1:  data_len = rnd(4 * block + 8); break;
    case 2:  data_len = rnd(200000); break;
    case 3:  data_len = rnd(30000); break;
    default: data_len = rnd(3000);
    }
    for (int i = 0; i < data_len; i++)
        put(b, i * 7 + (i >> 8));       /* position-dependent, cheap */

    switch (rnd(12)) {
    case 0:  header_size = any32(); break;
    case 1:  header_size = 24 + rnd(2 * ann_len + 8); break;
    case 2:  header_size = rnd(25); break;
    /* Larger than the file: the annotation runs into the end. */
    case 3:  header_size = 24 + ann_len + data_len + rnd(4); break;
    default: header_size = 24 + ann_len;
    }
    switch (rnd(8)) {
    case 0:  data_size = any32(); break;
    case 1:  data_size = 0xFFFFFFFF; break;             /* unknown */
    case 2:  data_size = rnd(2 * data_len + 2); break;
    default: data_size = data_len;
    }
    b->d[4]  = header_size >> 24; b->d[5]  = header_size >> 16;
    b->d[6]  = header_size >> 8;  b->d[7]  = header_size;
    b->d[8]  = data_size >> 24;   b->d[9]  = data_size >> 16;
    b->d[10] = data_size >> 8;    b->d[11] = data_size;

    /* Cut the file short: anywhere, or in the header. */
    if (rnd(10) == 0)
        b->n = rnd(b->n + 1);
    else if (rnd(20) == 0)
        b->n = rnd(26 + ann_len < b->n ? 26 + ann_len : b->n + 1);
}

static const uint8_t interesting[] = {
    0, 1, 2, 3, 7, 8, 23, 24, 25, 26, 27, 28, '=', '\n', 0x7f, 0x80, 0xff,
    '.', 's', 'n', 'd', '7', '2', '6',
};

const DemuxOps dops_au = {
    .name            = "au",
    .c_name          = "au",
    .rs_name         = "au_rs",
    .c_probe_demoted = 1,
    .interesting     = interesting,
    .nb_interesting  = sizeof(interesting),
    .gen             = gen,
    .panics          = au_rs_panics,
};
