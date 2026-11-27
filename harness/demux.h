/*
 * Shared between the demuxer fuzzer and the demuxer benchmark: the
 * per-demuxer hooks, and a file held in memory behind an AVIOContext whose
 * behaviour (seekable or not, whole or short reads, a read error at some
 * offset) can be chosen.
 *
 * Adding a demuxer to the harness means writing one demux_NAME.c that
 * fills in a DemuxOps and listing it here and in demux_common.c.
 */

#ifndef FFSAFE_HARNESS_DEMUX_H
#define FFSAFE_HARNESS_DEMUX_H

#include <stdint.h>

#include "libavformat/avformat.h"

#include "common.h"

typedef struct DemuxOps {
    const char *name;           /* how the harness refers to the demuxer */
    const char *c_name;         /* FFmpeg's C demuxer */
    const char *rs_name;        /* the Rust port */

    /* What the build takes off every non-zero probe score of the C
     * demuxer so that the port wins the probe (see the description file in
     * scripts/demuxers/). The fuzzer requires exactly this difference. */
    int c_probe_demoted;

    /* Byte values that mean something in this format, for the mutator. */
    const uint8_t *interesting;
    int nb_interesting;

    /* A mostly valid file. */
    void (*gen)(Buf *b);

    /* Optional: called on every file after mutation, to repair what would
     * otherwise stop most mutated files at the first check. It should
     * leave some files unrepaired. */
    void (*fixup)(Buf *b);

    /* Panics caught in the port's FFI module so far. */
    uint32_t (*panics)(void);
} DemuxOps;

/* Weak, so the harness links with whichever demux_NAME.c files exist. */
extern const DemuxOps dops_au __attribute__((weak));

const DemuxOps *find_demux(const char *name);

/* A file in memory, read through callbacks. */
typedef struct MemIO {
    const uint8_t *data;
    int64_t size;
    int64_t pos;

    /* Chosen per case: */
    int seekable;               /* a seek callback is installed */
    int report_size;            /* it answers AVSEEK_SIZE */
    int short_reads;            /* 0: reads return all that was asked for;
                                 * N: at most 1..N bytes, depending on the
                                 * position */
    uint64_t salt;
    int64_t fail_at;            /* >= 0: reading at or past this offset
                                 * fails with EIO */

    /* What the demuxer did with the callbacks. */
    uint64_t nb_reads, nb_seeks;
} MemIO;

/* An AVIOContext over m with a buffer of the given size. */
AVIOContext *memio_open(MemIO *m, int buffer_size);
void memio_close(AVIOContext **pb);

#endif
