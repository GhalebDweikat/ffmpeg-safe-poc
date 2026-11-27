#include <string.h>

#include "libavutil/error.h"
#include "libavutil/mem.h"

#include "demux.h"

static const DemuxOps *const all_demuxers[] = {
    &dops_au,
};

const DemuxOps *find_demux(const char *name)
{
    for (size_t i = 0; i < sizeof(all_demuxers) / sizeof(all_demuxers[0]); i++)
        if (all_demuxers[i] && !strcmp(all_demuxers[i]->name, name))
            return all_demuxers[i];
    return NULL;
}

/* The length of a short read depends only on the position, so that two
 * demuxers reading the same file see the same lengths whatever else they
 * did before. */
static uint32_t short_len(const MemIO *m)
{
    uint64_t h = (m->salt ^ (uint64_t)m->pos) * 0x9E3779B97F4A7C15ULL;
    h ^= h >> 29;
    h *= 0xBF58476D1CE4E5B9ULL;
    h ^= h >> 32;
    return 1 + (uint32_t)(h % (uint32_t)m->short_reads);
}

static int mem_read(void *opaque, uint8_t *buf, int buf_size)
{
    MemIO *m     = opaque;
    int64_t left = m->size - m->pos;
    int64_t n    = buf_size;

    m->nb_reads++;
    if (m->fail_at >= 0 && m->pos >= m->fail_at)
        return AVERROR(EIO);
    if (left <= 0)
        return AVERROR_EOF;
    if (n > left)
        n = left;
    if (m->fail_at >= 0 && n > m->fail_at - m->pos)
        n = m->fail_at - m->pos;
    if (m->short_reads) {
        uint32_t cap = short_len(m);
        if (n > cap)
            n = cap;
    }
    memcpy(buf, m->data + m->pos, n);
    m->pos += n;
    return (int)n;
}

/* Like a file: any position from 0 up can be seeked to, also past the end. */
static int64_t mem_seek(void *opaque, int64_t offset, int whence)
{
    MemIO *m = opaque;
    int64_t base;

    m->nb_seeks++;
    if (whence & AVSEEK_SIZE)
        return m->report_size ? m->size : AVERROR(ENOSYS);
    whence &= ~AVSEEK_FORCE;
    if (whence == SEEK_SET)
        base = 0;
    else if (whence == SEEK_CUR)
        base = m->pos;
    else if (whence == SEEK_END)
        base = m->size;
    else
        return AVERROR(EINVAL);
    if (offset > INT64_MAX - base || offset + base < 0)
        return AVERROR(EINVAL);
    m->pos = base + offset;
    return m->pos;
}

AVIOContext *memio_open(MemIO *m, int buffer_size)
{
    uint8_t *buffer = av_malloc(buffer_size);

    m->pos      = 0;
    m->nb_reads = m->nb_seeks = 0;
    if (!buffer)
        return NULL;
    return avio_alloc_context(buffer, buffer_size, 0, m, mem_read, NULL,
                              m->seekable ? mem_seek : NULL);
}

void memio_close(AVIOContext **pb)
{
    if (*pb)
        av_freep(&(*pb)->buffer);
    avio_context_free(pb);
}
