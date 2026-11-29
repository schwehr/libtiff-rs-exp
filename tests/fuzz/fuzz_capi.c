/*
 * Copyright (c) 1988-1997 Sam Leffler
 * Copyright (c) 1991-1997 Silicon Graphics, Inc.
 *
 * Permission to use, copy, modify, distribute, and sell this software and
 * its documentation for any purpose is hereby granted without fee, provided
 * that (i) the above copyright notices and this permission notice appear in
 * all copies of the software and related documentation, and (ii) the names of
 * Sam Leffler and Silicon Graphics may not be used in any advertising or
 * publicity relating to the software without the specific, prior written
 * permission of Sam Leffler and Silicon Graphics.
 *
 * THE SOFTWARE IS PROVIDED "AS-IS" AND WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS, IMPLIED OR OTHERWISE, INCLUDING WITHOUT LIMITATION, ANY
 * WARRANTY OF MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.
 *
 * IN NO EVENT SHALL SAM LEFFLER OR SILICON GRAPHICS BE LIABLE FOR ANY
 * SPECIAL, INCIDENTAL, INDIRECT OR CONSEQUENTIAL DAMAGES OF ANY KIND,
 * OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
 * WHETHER OR NOT ADVISED OF THE POSSIBILITY OF DAMAGE, AND ON ANY THEORY OF
 * LIABILITY, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
 * OF THIS SOFTWARE.
 */

/*
 * Stage 7 Wave 7A deterministic C API fuzzer & differential raster hash harness.
 */

#include "tiffio.h"

#include <inttypes.h>
#include <limits.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define FUZZ_MAX_SINGLE_MEM (4ULL * 1024ULL * 1024ULL)
#define FUZZ_MAX_CUM_MEM    (8ULL * 1024ULL * 1024ULL)
#define FUZZ_MAX_BUF        (4ULL * 1024ULL * 1024ULL)
#define FUZZ_MAX_FILE_BYTES (2ULL * 1024ULL * 1024ULL)
#define FUZZ_MAX_DIRS       8
#define FUZZ_MAX_IFD_WALK   8
#define FUZZ_MAX_TAGS       96
#define FUZZ_DEFAULT_SEED   0x4C49425449464637ULL
#define FUZZ_DEFAULT_ITERS  2000
#define FUZZ_EXPECTED_SEEDS 30U

/* =========================================================================
 * Deterministic PRNG (xorshift64* + splitmix64 per-iteration seeding)
 * ========================================================================= */

typedef struct {
    uint64_t state;
} Rng;

static uint64_t splitmix64(uint64_t x) {
    x += 0x9E3779B97F4A7C15ULL;
    x = (x ^ (x >> 30)) * 0xBF58476D1CE4E5B9ULL;
    x = (x ^ (x >> 27)) * 0x94D049BB133111EBULL;
    return x ^ (x >> 31);
}

static uint64_t rng_next(Rng *r) {
    uint64_t x = r->state;
    if (x == 0) {
        x = 0x9E3779B97F4A7C15ULL;
    }
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    r->state = x;
    return x * 0x2545F4914F6CDD1DULL;
}

static void rng_seed_iter(Rng *r, uint64_t base_seed, uint64_t iter) {
    r->state = splitmix64(base_seed ^ (iter * 0xD6E8FEB86659FD93ULL));
    if (r->state == 0) {
        r->state = 0x9E3779B97F4A7C15ULL;
    }
    (void)rng_next(r);
}

static uint32_t rng_bound(Rng *r, uint32_t bound) {
    if (bound <= 1U) {
        return 0U;
    }
    return (uint32_t)(rng_next(r) % (uint64_t)bound);
}

static size_t rng_range_sz(Rng *r, size_t lo, size_t hi) {
    if (hi <= lo) {
        return lo;
    }
    return lo + (size_t)(rng_next(r) % (uint64_t)(hi - lo + 1U));
}

/* =========================================================================
 * Safe unaligned endian readers/writers
 * ========================================================================= */

static uint16_t read_u16_e(const uint8_t *p, int is_be) {
    if (is_be) {
        return (uint16_t)(((uint16_t)p[0] << 8) | (uint16_t)p[1]);
    }
    return (uint16_t)(((uint16_t)p[1] << 8) | (uint16_t)p[0]);
}

static uint32_t read_u32_e(const uint8_t *p, int is_be) {
    if (is_be) {
        return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) |
               (uint32_t)p[3];
    }
    return ((uint32_t)p[3] << 24) | ((uint32_t)p[2] << 16) | ((uint32_t)p[1] << 8) |
           (uint32_t)p[0];
}

static uint64_t read_u64_e(const uint8_t *p, int is_be) {
    uint64_t hi = (uint64_t)read_u32_e(is_be ? p : p + 4, is_be);
    uint64_t lo = (uint64_t)read_u32_e(is_be ? p + 4 : p, is_be);
    return (hi << 32) | lo;
}

static void write_u16_e(uint8_t *p, uint16_t v, int is_be) {
    if (is_be) {
        p[0] = (uint8_t)((v >> 8) & 0xFFU);
        p[1] = (uint8_t)(v & 0xFFU);
    } else {
        p[0] = (uint8_t)(v & 0xFFU);
        p[1] = (uint8_t)((v >> 8) & 0xFFU);
    }
}

static void write_u32_e(uint8_t *p, uint32_t v, int is_be) {
    if (is_be) {
        p[0] = (uint8_t)((v >> 24) & 0xFFU);
        p[1] = (uint8_t)((v >> 16) & 0xFFU);
        p[2] = (uint8_t)((v >> 8) & 0xFFU);
        p[3] = (uint8_t)(v & 0xFFU);
    } else {
        p[0] = (uint8_t)(v & 0xFFU);
        p[1] = (uint8_t)((v >> 8) & 0xFFU);
        p[2] = (uint8_t)((v >> 16) & 0xFFU);
        p[3] = (uint8_t)((v >> 24) & 0xFFU);
    }
}

static void write_u64_e(uint8_t *p, uint64_t v, int is_be) {
    if (is_be) {
        write_u32_e(p, (uint32_t)(v >> 32), 1);
        write_u32_e(p + 4, (uint32_t)(v & 0xFFFFFFFFULL), 1);
    } else {
        write_u32_e(p, (uint32_t)(v & 0xFFFFFFFFULL), 0);
        write_u32_e(p + 4, (uint32_t)(v >> 32), 0);
    }
}

/* =========================================================================
 * Silent handlers & UB-free in-memory TIFFClientOpen callbacks
 * ========================================================================= */

static void quiet_err(const char *module, const char *fmt, va_list ap) {
    (void)module;
    (void)fmt;
    (void)ap;
}

static void quiet_err_ext(thandle_t fd, const char *module, const char *fmt, va_list ap) {
    (void)fd;
    (void)module;
    (void)fmt;
    (void)ap;
}

static int quiet_err_extr(TIFF *tif, void *ud, const char *module, const char *fmt, va_list ap) {
    (void)tif;
    (void)module;
    (void)fmt;
    (void)ap;
    if (ud) {
        int *cnt = (int *)ud;
        (*cnt)++;
    }
    return 1;
}

typedef struct {
    uint8_t *data;
    size_t len;
    size_t cap;
    size_t pos;
    int read_only;
} MemBuf;

static void mem_buf_init(MemBuf *m, int read_only) {
    m->data = NULL;
    m->len = 0;
    m->cap = 0;
    m->pos = 0;
    m->read_only = read_only;
}

static void mem_buf_free(MemBuf *m) {
    free(m->data);
    m->data = NULL;
    m->len = 0;
    m->cap = 0;
    m->pos = 0;
}

static tmsize_t mem_read(thandle_t fd, void *buf, tmsize_t size) {
    MemBuf *m = (MemBuf *)fd;
    if (!m || !buf || size < 0) {
        return -1;
    }
    if (size == 0 || m->pos >= m->len) {
        return 0;
    }
    size_t avail = m->len - m->pos;
    size_t n = ((size_t)size < avail) ? (size_t)size : avail;
    memcpy(buf, m->data + m->pos, n);
    m->pos += n;
    return (tmsize_t)n;
}

static tmsize_t mem_write(thandle_t fd, void *buf, tmsize_t size) {
    MemBuf *m = (MemBuf *)fd;
    if (!m || m->read_only || !buf || size < 0) {
        return -1;
    }
    if (size == 0) {
        return 0;
    }
    size_t sz = (size_t)size;
    if (sz > FUZZ_MAX_FILE_BYTES || m->pos > FUZZ_MAX_FILE_BYTES - sz) {
        return -1;
    }
    size_t need = m->pos + sz;
    if (need > m->cap) {
        size_t new_cap = (m->cap == 0) ? 4096U : m->cap;
        while (new_cap < need) {
            if (new_cap > SIZE_MAX / 2U) {
                new_cap = need;
                break;
            }
            new_cap *= 2U;
        }
        uint8_t *nb = (uint8_t *)realloc(m->data, new_cap);
        if (!nb) {
            return -1;
        }
        memset(nb + m->cap, 0, new_cap - m->cap);
        m->data = nb;
        m->cap = new_cap;
    }
    memcpy(m->data + m->pos, buf, sz);
    m->pos = need;
    if (need > m->len) {
        m->len = need;
    }
    return size;
}

static toff_t mem_seek(thandle_t fd, toff_t off, int whence) {
    MemBuf *m = (MemBuf *)fd;
    if (!m) {
        return (toff_t)-1;
    }
    uint64_t base = 0;
    if (whence == SEEK_SET) {
        if (off > (toff_t)SIZE_MAX) {
            return (toff_t)-1;
        }
        m->pos = (size_t)off;
        return off;
    } else if (whence == SEEK_CUR) {
        base = (uint64_t)m->pos;
    } else if (whence == SEEK_END) {
        base = (uint64_t)m->len;
    } else {
        return (toff_t)-1;
    }

    if (off <= (uint64_t)INT64_MAX) {
        if (off > (uint64_t)SIZE_MAX - base) {
            return (toff_t)-1;
        }
        m->pos = (size_t)(base + off);
    } else {
        uint64_t back = (~off) + 1ULL;
        if (back > base) {
            return (toff_t)-1;
        }
        m->pos = (size_t)(base - back);
    }
    return (toff_t)m->pos;
}

static int mem_close(thandle_t fd) {
    (void)fd;
    return 0;
}

static toff_t mem_size(thandle_t fd) {
    MemBuf *m = (MemBuf *)fd;
    return m ? (toff_t)m->len : (toff_t)-1;
}

static TIFF *open_mem_write(const char *name, const char *mode, MemBuf *m) {
    mem_buf_init(m, 0);
    return TIFFClientOpen(name, mode, (thandle_t)m, mem_read, mem_write, mem_seek, mem_close,
                          mem_size, NULL, NULL);
}

static TIFF *open_mem_fuzz_read_with_err(
    const char *mode, MemBuf *m, int warn_unknown, int *err_counter, int *warn_counter
) {
    TIFFOpenOptions *opts = TIFFOpenOptionsAlloc();
    if (!opts) {
        return NULL;
    }
    TIFFOpenOptionsSetMaxSingleMemAlloc(opts, (tmsize_t)FUZZ_MAX_SINGLE_MEM);
    TIFFOpenOptionsSetMaxCumulatedMemAlloc(opts, (tmsize_t)FUZZ_MAX_CUM_MEM);
    TIFFOpenOptionsSetWarnAboutUnknownTags(opts, warn_unknown);
    TIFFOpenOptionsSetErrorHandlerExtR(opts, quiet_err_extr, err_counter);
    TIFFOpenOptionsSetWarningHandlerExtR(opts, quiet_err_extr, warn_counter);

    m->pos = 0;
    m->read_only = 1;
    TIFF *tif = TIFFClientOpenExt("fuzz.tif", mode, (thandle_t)m, mem_read, mem_write, mem_seek,
                                  mem_close, mem_size, NULL, NULL, opts);
    TIFFOpenOptionsFree(opts);
    return tif;
}

static TIFF *open_mem_fuzz_read(const char *mode, MemBuf *m, int warn_unknown) {
    return open_mem_fuzz_read_with_err(mode, m, warn_unknown, NULL, NULL);
}

/* =========================================================================
 * Seed Corpus Generation
 * ========================================================================= */

typedef struct {
    char name[48];
    uint8_t *data;
    size_t len;
} SeedEntry;

typedef struct {
    SeedEntry *items;
    size_t count;
    size_t cap;
} SeedCorpus;

static void corpus_init(SeedCorpus *c) {
    c->items = NULL;
    c->count = 0;
    c->cap = 0;
}

static void corpus_free(SeedCorpus *c) {
    for (size_t i = 0; i < c->count; i++) {
        free(c->items[i].data);
    }
    free(c->items);
    c->items = NULL;
    c->count = 0;
    c->cap = 0;
}

static int corpus_push(SeedCorpus *c, const char *name, MemBuf *mb) {
    if (!mb->data || mb->len == 0) {
        mem_buf_free(mb);
        return 0;
    }
    if (c->count == c->cap) {
        size_t next = (c->cap == 0) ? 32U : c->cap * 2U;
        SeedEntry *arr = (SeedEntry *)realloc(c->items, next * sizeof(SeedEntry));
        if (!arr) {
            mem_buf_free(mb);
            return 0;
        }
        c->items = arr;
        c->cap = next;
    }
    SeedEntry *e = &c->items[c->count++];
    snprintf(e->name, sizeof(e->name), "%s", name);
    e->data = mb->data;
    e->len = mb->len;
    mb->data = NULL;
    mb->len = 0;
    mb->cap = 0;
    return 1;
}

static void fill_rgb8(uint8_t *buf, uint32_t w, uint32_t h, uint32_t seed_bias) {
    for (uint32_t y = 0; y < h; y++) {
        for (uint32_t x = 0; x < w; x++) {
            size_t idx = ((size_t)y * (size_t)w + (size_t)x) * 3U;
            buf[idx + 0] = (uint8_t)((x * 17U + y * 11U + seed_bias) & 0xFFU);
            buf[idx + 1] = (uint8_t)((x * 7U + y * 23U + seed_bias * 3U) & 0xFFU);
            buf[idx + 2] = (uint8_t)(((x ^ y) * 19U + seed_bias * 5U) & 0xFFU);
        }
    }
}

static void add_stripped_rgb_seed(
    SeedCorpus *c, const char *name, const char *mode, uint32_t w, uint32_t h, uint32_t rps,
    uint16_t comp, uint16_t pred, uint16_t bps, uint32_t extra_tag, int extra_val, int is_ieee_fp
) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, mode, &mb);
    if (!t) {
        return;
    }
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, bps);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, comp);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, rps);
    if (pred != PREDICTOR_NONE) {
        TIFFSetField(t, TIFFTAG_PREDICTOR, pred);
    }
    if (is_ieee_fp) {
        TIFFSetField(t, TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_IEEEFP);
    }
    if (extra_tag != 0U) {
        TIFFSetField(t, (ttag_t)extra_tag, extra_val);
    }

    tmsize_t ssz = TIFFStripSize(t);
    uint32_t nstrips = TIFFNumberOfStrips(t);
    if (ssz > 0 && nstrips > 0) {
        uint8_t *sbuf = (uint8_t *)malloc((size_t)ssz);
        if (sbuf) {
            for (uint32_t s = 0; s < nstrips; s++) {
                uint32_t r0 = s * rps;
                uint32_t nr = (h > r0 && h - r0 < rps) ? (h - r0) : rps;
                size_t row_bytes = (size_t)w * 3U * ((size_t)bps / 8U);
                size_t strip_bytes = (size_t)nr * row_bytes;
                if (strip_bytes > (size_t)ssz) {
                    strip_bytes = (size_t)ssz;
                }
                if (bps == 8U) {
                    fill_rgb8(sbuf, w, nr, s * 13U + 1U);
                } else if (bps == 16U) {
                    uint16_t *p16 = (uint16_t *)sbuf;
                    size_t n16 = strip_bytes / 2U;
                    for (size_t i = 0; i < n16; i++) {
                        p16[i] = (uint16_t)(((i * 977U + s * 41U) & 0xFFFFU));
                    }
                } else if (bps == 32U && is_ieee_fp) {
                    float *pf = (float *)sbuf;
                    size_t nf = strip_bytes / sizeof(float);
                    for (size_t i = 0; i < nf; i++) {
                        pf[i] = 0.25f + 0.05f * (float)((i + s * 7U) & 63U);
                    }
                }
                if (TIFFWriteEncodedStrip(t, s, sbuf, (tmsize_t)strip_bytes) < 0) {
                    free(sbuf);
                    TIFFClose(t);
                    mem_buf_free(&mb);
                    return;
                }
            }
            free(sbuf);
        }
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_tiled_seed(
    SeedCorpus *c, const char *name, const char *mode, uint32_t w, uint32_t h, uint32_t tw,
    uint32_t tl, uint16_t comp, uint16_t photo, uint32_t extra_tag, int extra_val
) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, mode, &mb);
    if (!t) {
        return;
    }
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_TILEWIDTH, tw);
    TIFFSetField(t, TIFFTAG_TILELENGTH, tl);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, photo);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, comp);
    if (photo == PHOTOMETRIC_YCBCR && comp == COMPRESSION_JPEG) {
        TIFFSetField(t, TIFFTAG_YCBCRSUBSAMPLING, 2, 2);
        TIFFSetField(t, TIFFTAG_JPEGCOLORMODE, JPEGCOLORMODE_RGB);
    }
    if (extra_tag != 0U) {
        TIFFSetField(t, (ttag_t)extra_tag, extra_val);
    }

    tmsize_t tsz = TIFFTileSize(t);
    uint32_t ntiles = TIFFNumberOfTiles(t);
    size_t rgb_bytes = (size_t)tw * (size_t)tl * 3U;
    size_t alloc_sz = (tsz > 0 && (size_t)tsz > rgb_bytes) ? (size_t)tsz : rgb_bytes;
    if (alloc_sz > 0 && ntiles > 0) {
        uint8_t *tbuf = (uint8_t *)malloc(alloc_sz);
        if (tbuf) {
            for (uint32_t ti = 0; ti < ntiles; ti++) {
                fill_rgb8(tbuf, tw, tl, ti * 29U + 3U);
                if (TIFFWriteEncodedTile(t, ti, tbuf, (tmsize_t)rgb_bytes) < 0) {
                    free(tbuf);
                    TIFFClose(t);
                    mem_buf_free(&mb);
                    return;
                }
            }
            free(tbuf);
        }
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_ccitt_seed(
    SeedCorpus *c, const char *name, uint16_t comp, uint32_t g3_opts, uint16_t photo
) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, "wl", &mb);
    if (!t) {
        return;
    }
    uint32_t w = 16, h = 16, rps = 8;
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 1);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 1);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, photo);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, comp);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, rps);
    if (comp == COMPRESSION_CCITTFAX3 && g3_opts != 0U) {
        TIFFSetField(t, TIFFTAG_GROUP3OPTIONS, g3_opts);
    }
    uint8_t strip[16];
    for (uint32_t s = 0; s < 2U; s++) {
        for (size_t i = 0; i < sizeof(strip); i++) {
            strip[i] = (uint8_t)(((i * 37U + s * 19U) & 0xAAU) ^ 0x55U);
        }
        if (TIFFWriteEncodedStrip(t, s, strip, (tmsize_t)sizeof(strip)) < 0) {
            TIFFClose(t);
            mem_buf_free(&mb);
            return;
        }
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_pixarlog_seed(SeedCorpus *c, const char *name) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, "wl", &mb);
    if (!t) {
        return;
    }
    uint32_t w = 16, h = 12, rps = 6;
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, COMPRESSION_PIXARLOG);
    TIFFSetField(t, TIFFTAG_PIXARLOGDATAFMT, PIXARLOGDATAFMT_8BIT);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, rps);
    uint8_t row[16 * 3];
    for (uint32_t y = 0; y < h; y++) {
        for (uint32_t x = 0; x < w; x++) {
            row[x * 3 + 0] = (uint8_t)((x * 13U + y * 5U) & 0xFFU);
            row[x * 3 + 1] = (uint8_t)((x * 7U + y * 19U) & 0xFFU);
            row[x * 3 + 2] = (uint8_t)((x * 11U + y * 17U) & 0xFFU);
        }
        if (TIFFWriteScanline(t, row, y, 0) < 0) {
            TIFFClose(t);
            mem_buf_free(&mb);
            return;
        }
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_logluv_seed(SeedCorpus *c, const char *name, const char *mode, uint16_t comp) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, mode, &mb);
    if (!t) {
        return;
    }
    uint32_t w = 12, h = 10, rps = 5;
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 32);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_LOGLUV);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, comp);
    TIFFSetField(t, TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, rps);
    float row[12 * 3];
    for (uint32_t y = 0; y < h; y++) {
        for (uint32_t x = 0; x < w; x++) {
            float base = 0.1f + 0.04f * (float)(y * w + x);
            row[x * 3 + 0] = base * 0.95f;
            row[x * 3 + 1] = base;
            row[x * 3 + 2] = base * 1.08f;
        }
        if (TIFFWriteScanline(t, row, y, 0) < 0) {
            TIFFClose(t);
            mem_buf_free(&mb);
            return;
        }
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_palette_seed(SeedCorpus *c, const char *name, uint16_t bps, uint16_t comp) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, "wl", &mb);
    if (!t) {
        return;
    }
    uint32_t w = 16, h = 12, rps = 6;
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, bps);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 1);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_PALETTE);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, comp);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, rps);

    size_t nent = (size_t)1U << bps;
    uint16_t *cmap_r = (uint16_t *)calloc(nent, sizeof(uint16_t));
    uint16_t *cmap_g = (uint16_t *)calloc(nent, sizeof(uint16_t));
    uint16_t *cmap_b = (uint16_t *)calloc(nent, sizeof(uint16_t));
    if (!cmap_r || !cmap_g || !cmap_b) {
        free(cmap_r);
        free(cmap_g);
        free(cmap_b);
        TIFFClose(t);
        mem_buf_free(&mb);
        return;
    }
    for (size_t i = 0; i < nent; i++) {
        cmap_r[i] = (uint16_t)((i * 65535U) / (nent > 1U ? nent - 1U : 1U));
        cmap_g[i] = (uint16_t)(((nent - 1U - i) * 65535U) / (nent > 1U ? nent - 1U : 1U));
        cmap_b[i] = (uint16_t)(((i * 17U) & 0xFFU) * 257U);
    }
    TIFFSetField(t, TIFFTAG_COLORMAP, cmap_r, cmap_g, cmap_b);
    free(cmap_r);
    free(cmap_g);
    free(cmap_b);

    size_t row_bytes = ((size_t)w * (size_t)bps + 7U) / 8U;
    size_t s_bytes = (size_t)rps * row_bytes;
    uint8_t *sbuf = (uint8_t *)malloc(s_bytes);
    if (sbuf) {
        for (uint32_t s = 0; s < 2U; s++) {
            for (size_t i = 0; i < s_bytes; i++) {
                sbuf[i] = (uint8_t)((i * 29U + s * 17U) & 0xFFU);
            }
            if (TIFFWriteEncodedStrip(t, s, sbuf, (tmsize_t)s_bytes) < 0) {
                free(sbuf);
                TIFFClose(t);
                mem_buf_free(&mb);
                return;
            }
        }
        free(sbuf);
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_ycbcr_subsampled_seed(SeedCorpus *c, const char *name) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, "wl", &mb);
    if (!t) {
        return;
    }
    uint32_t w = 16, h = 12, rps = 6;
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_YCBCR);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, COMPRESSION_NONE);
    TIFFSetField(t, TIFFTAG_YCBCRSUBSAMPLING, 2, 2);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, rps);

    /* 16x6 per strip with [2,2] subsampling -> 8 * 3 * 6 = 144 bytes */
    uint8_t strip[8 * 3 * 6];
    for (uint32_t s = 0; s < 2U; s++) {
        for (size_t mcu = 0; mcu < 24U; mcu++) {
            uint8_t yv = (uint8_t)(40U + ((mcu * 7U + s * 19U) % 180U));
            strip[mcu * 6 + 0] = yv;
            strip[mcu * 6 + 1] = (uint8_t)(yv + 4U);
            strip[mcu * 6 + 2] = (uint8_t)(yv + 8U);
            strip[mcu * 6 + 3] = (uint8_t)(yv + 12U);
            strip[mcu * 6 + 4] = (uint8_t)(110U + ((mcu * 3U) & 31U));
            strip[mcu * 6 + 5] = (uint8_t)(140U - ((mcu * 5U) & 31U));
        }
        if (TIFFWriteRawStrip(t, s, strip, (tmsize_t)sizeof(strip)) < 0) {
            TIFFClose(t);
            mem_buf_free(&mb);
            return;
        }
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_separate_rgba_tf_seed(SeedCorpus *c, const char *name) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, "wl", &mb);
    if (!t) {
        return;
    }
    uint32_t w = 8, h = 8, rps = 4;
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 4);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_SEPARATE);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, COMPRESSION_NONE);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, rps);
    uint16_t extra = EXTRASAMPLE_UNASSALPHA;
    TIFFSetField(t, TIFFTAG_EXTRASAMPLES, 1, &extra);

    uint16_t tf[256];
    for (size_t i = 0; i < 256U; i++) {
        tf[i] = (uint16_t)(i * 257U);
    }
    TIFFSetField(t, TIFFTAG_TRANSFERFUNCTION, tf, tf, tf);

    uint8_t plane[8 * 4];
    for (uint32_t p = 0; p < 4U; p++) {
        for (uint32_t s = 0; s < 2U; s++) {
            uint32_t strile = p * 2U + s;
            for (size_t i = 0; i < sizeof(plane); i++) {
                plane[i] = (p == 3U) ? 240U : (uint8_t)((i * 11U + p * 43U + s * 17U) & 0xFFU);
            }
            if (TIFFWriteEncodedStrip(t, strile, plane, (tmsize_t)sizeof(plane)) < 0) {
                TIFFClose(t);
                mem_buf_free(&mb);
                return;
            }
        }
    }
    TIFFWriteDirectory(t);
    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void add_exif_subifd_multi_seed(SeedCorpus *c, const char *name, const char *mode) {
    MemBuf mb;
    TIFF *t = open_mem_write(name, mode, &mb);
    if (!t) {
        return;
    }

    /* EXIF directory */
    if (TIFFCreateEXIFDirectory(t) != 0) {
        TIFFClose(t);
        mem_buf_free(&mb);
        return;
    }
    TIFFSetField(t, EXIFTAG_ISOSPEED, 400U);
    uint64_t exif_off = 0;
    if (TIFFWriteCustomDirectory(t, &exif_off) != 1 || exif_off == 0) {
        TIFFClose(t);
        mem_buf_free(&mb);
        return;
    }

    /* IFD 0 with SubIFD + EXIF pointer */
    TIFFCreateDirectory(t);
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, 8U);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, 8U);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
    TIFFSetField(t, TIFFTAG_COMPRESSION, COMPRESSION_LZW);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, 8U);
    uint64_t sub_zero[1] = {0};
    TIFFSetField(t, TIFFTAG_SUBIFD, 1, sub_zero);
    TIFFSetField(t, TIFFTAG_EXIFIFD, exif_off);
    uint8_t px8[8 * 8 * 3];
    fill_rgb8(px8, 8U, 8U, 1U);
    TIFFWriteEncodedStrip(t, 0U, px8, (tmsize_t)sizeof(px8));
    TIFFWriteDirectory(t);

    /* SubIFD 0 */
    TIFFSetField(t, TIFFTAG_SUBFILETYPE, (uint32_t)FILETYPE_REDUCEDIMAGE);
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, 4U);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, 4U);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_COMPRESSION, COMPRESSION_NONE);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, 4U);
    uint8_t sub_px[4 * 4 * 3];
    fill_rgb8(sub_px, 4U, 4U, 5U);
    TIFFWriteEncodedStrip(t, 0U, sub_px, (tmsize_t)sizeof(sub_px));
    TIFFWriteDirectory(t);

    /* Main IFD 1 & IFD 2 */
    for (uint32_t dir = 1U; dir <= 2U; dir++) {
        TIFFSetField(t, TIFFTAG_IMAGEWIDTH, 8U);
        TIFFSetField(t, TIFFTAG_IMAGELENGTH, 4U);
        TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8);
        TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3);
        TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
        TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
        TIFFSetField(t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);
        TIFFSetField(t, TIFFTAG_COMPRESSION, (dir == 1U) ? COMPRESSION_ADOBE_DEFLATE : COMPRESSION_PACKBITS);
        TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, 4U);
        uint8_t px_d[8 * 4 * 3];
        fill_rgb8(px_d, 8U, 4U, dir * 11U);
        TIFFWriteEncodedStrip(t, 0U, px_d, (tmsize_t)sizeof(px_d));
        TIFFWriteDirectory(t);
    }

    TIFFClose(t);
    (void)corpus_push(c, name, &mb);
}

static void build_seed_corpus(SeedCorpus *c) {
    corpus_init(c);

    add_stripped_rgb_seed(c, "le_none", "wl", 16, 12, 6, COMPRESSION_NONE, PREDICTOR_NONE, 8, 0, 0, 0);
    add_stripped_rgb_seed(c, "be_none", "wb", 16, 12, 6, COMPRESSION_NONE, PREDICTOR_NONE, 8, 0, 0, 0);
    add_stripped_rgb_seed(c, "bigtiff_le", "w8", 16, 12, 6, COMPRESSION_NONE, PREDICTOR_NONE, 8, 0, 0, 0);
    add_stripped_rgb_seed(c, "bigtiff_be_deflate", "w8b", 16, 12, 6, COMPRESSION_ADOBE_DEFLATE, PREDICTOR_NONE, 8, 0, 0, 0);

    add_tiled_seed(c, "tiled_le_none", "wl", 40, 36, 32, 32, COMPRESSION_NONE, PHOTOMETRIC_RGB, 0, 0);
    add_tiled_seed(c, "tiled_be_lzw", "wb", 24, 20, 16, 16, COMPRESSION_LZW, PHOTOMETRIC_RGB, 0, 0);
    add_tiled_seed(c, "tiled_big_zstd", "w8", 24, 20, 16, 16, COMPRESSION_ZSTD, PHOTOMETRIC_RGB, 0, 0);

    add_stripped_rgb_seed(c, "lzw_le", "wl", 16, 12, 6, COMPRESSION_LZW, PREDICTOR_NONE, 8, 0, 0, 0);
    add_stripped_rgb_seed(c, "packbits_le", "wl", 16, 12, 6, COMPRESSION_PACKBITS, PREDICTOR_NONE, 8, 0, 0, 0);
    add_stripped_rgb_seed(c, "deflate_le", "wl", 16, 12, 6, COMPRESSION_ADOBE_DEFLATE, PREDICTOR_NONE, 8, 0, 0, 0);
    add_stripped_rgb_seed(c, "zstd_le", "wl", 16, 12, 6, COMPRESSION_ZSTD, PREDICTOR_NONE, 8, 0, 0, 0);
    add_stripped_rgb_seed(c, "lzma_le", "wl", 16, 12, 6, COMPRESSION_LZMA, PREDICTOR_NONE, 8, TIFFTAG_LZMAPRESET, 1, 0);
    add_stripped_rgb_seed(c, "jpeg_rgb", "wl", 16, 16, 16, COMPRESSION_JPEG, PREDICTOR_NONE, 8, TIFFTAG_JPEGQUALITY, 90, 0);
    add_tiled_seed(c, "jpeg_ycbcr_tiled", "wl", 32, 16, 16, 16, COMPRESSION_JPEG, PHOTOMETRIC_YCBCR, TIFFTAG_JPEGQUALITY, 90);
    add_stripped_rgb_seed(c, "webp_lossless", "wl", 16, 16, 16, COMPRESSION_WEBP, PREDICTOR_NONE, 8, TIFFTAG_WEBP_LOSSLESS, 1, 0);
    add_stripped_rgb_seed(c, "lerc_le", "wl", 16, 12, 6, COMPRESSION_LERC, PREDICTOR_NONE, 8, 0, 0, 0);

    add_ccitt_seed(c, "ccitt_rle", COMPRESSION_CCITTRLE, 0U, PHOTOMETRIC_MINISWHITE);
    add_ccitt_seed(c, "ccitt_g3", COMPRESSION_CCITTFAX3, GROUP3OPT_2DENCODING, PHOTOMETRIC_MINISWHITE);
    add_ccitt_seed(c, "ccitt_g4", COMPRESSION_CCITTFAX4, 0U, PHOTOMETRIC_MINISWHITE);

    add_pixarlog_seed(c, "pixarlog_le");
    add_logluv_seed(c, "logluv32_le", "wl", COMPRESSION_SGILOG);
    add_logluv_seed(c, "logluv24_be", "wb", COMPRESSION_SGILOG24);

    add_stripped_rgb_seed(c, "pred2_lzw16", "wl", 16, 8, 4, COMPRESSION_LZW, PREDICTOR_HORIZONTAL, 16, 0, 0, 0);
    add_stripped_rgb_seed(c, "pred3_deflate_f32", "wl", 8, 8, 4, COMPRESSION_ADOBE_DEFLATE, PREDICTOR_FLOATINGPOINT, 32, 0, 0, 1);

    add_palette_seed(c, "palette_8", 8, COMPRESSION_NONE);
    add_palette_seed(c, "palette_4", 4, COMPRESSION_LZW);
    add_ycbcr_subsampled_seed(c, "ycbcr_2x2");
    add_separate_rgba_tf_seed(c, "sep_rgba_tf");

    add_exif_subifd_multi_seed(c, "exif_subifd_multi", "wl");
    add_exif_subifd_multi_seed(c, "exif_subifd_big", "w8");
}

static int save_corpus_file(const SeedCorpus *c, const char *path) {
    FILE *f = fopen(path, "wb");
    if (!f) {
        return 0;
    }
    const uint8_t magic[8] = {'L', 'T', 'F', 'S', 'S', 'E', 'E', 'D'};
    uint32_t cnt = (uint32_t)c->count;
    if (fwrite(magic, 1, 8, f) != 8 || fwrite(&cnt, sizeof(cnt), 1, f) != 1) {
        fclose(f);
        return 0;
    }
    for (size_t i = 0; i < c->count; i++) {
        uint32_t nlen = (uint32_t)strlen(c->items[i].name);
        uint32_t dlen = (uint32_t)c->items[i].len;
        if (fwrite(&nlen, sizeof(nlen), 1, f) != 1 || fwrite(&dlen, sizeof(dlen), 1, f) != 1 ||
            (nlen > 0 && fwrite(c->items[i].name, 1, nlen, f) != nlen) ||
            (dlen > 0 && fwrite(c->items[i].data, 1, dlen, f) != dlen)) {
            fclose(f);
            return 0;
        }
    }
    fclose(f);
    return 1;
}

static int load_corpus_file(SeedCorpus *c, const char *path) {
    corpus_init(c);
    FILE *f = fopen(path, "rb");
    if (!f) {
        return 0;
    }
    uint8_t magic[8];
    uint32_t cnt = 0;
    if (fread(magic, 1, 8, f) != 8 || memcmp(magic, "LTFSSEED", 8) != 0 ||
        fread(&cnt, sizeof(cnt), 1, f) != 1 || cnt == 0 || cnt > 1024U) {
        fclose(f);
        return 0;
    }
    for (uint32_t i = 0; i < cnt; i++) {
        uint32_t nlen = 0, dlen = 0;
        if (fread(&nlen, sizeof(nlen), 1, f) != 1 || fread(&dlen, sizeof(dlen), 1, f) != 1 ||
            nlen >= 48U || dlen == 0 || dlen > FUZZ_MAX_FILE_BYTES) {
            fclose(f);
            corpus_free(c);
            return 0;
        }
        char name[48];
        memset(name, 0, sizeof(name));
        if (nlen > 0 && fread(name, 1, nlen, f) != nlen) {
            fclose(f);
            corpus_free(c);
            return 0;
        }
        MemBuf mb;
        mem_buf_init(&mb, 0);
        mb.data = (uint8_t *)malloc(dlen);
        if (!mb.data || fread(mb.data, 1, dlen, f) != dlen) {
            mem_buf_free(&mb);
            fclose(f);
            corpus_free(c);
            return 0;
        }
        mb.len = dlen;
        mb.cap = dlen;
        if (!corpus_push(c, name, &mb)) {
            fclose(f);
            corpus_free(c);
            return 0;
        }
    }
    fclose(f);
    return 1;
}

/* =========================================================================
 * Lightweight TIFF Structure Inspector & Structured + Byte-Level Mutator
 * ========================================================================= */

typedef struct {
    size_t offset;
    size_t count_pos;
    size_t next_pos;
} IfdLoc;

typedef struct {
    uint16_t tag;
    uint16_t dtype;
    uint64_t count;
    size_t entry_pos;
    size_t val_pos;
    int val_is_inline;
    uint64_t val_off;
} TagLoc;

typedef struct {
    int valid_hdr;
    int is_be;
    int is_big;
    size_t ifd_count;
    IfdLoc ifds[FUZZ_MAX_IFD_WALK];
    size_t tag_count;
    TagLoc tags[FUZZ_MAX_TAGS];
} TiffMap;

static void inspect_tiff_map(const uint8_t *buf, size_t len, TiffMap *map) {
    memset(map, 0, sizeof(*map));
    if (len < 8U) {
        return;
    }
    int is_be = -1;
    if (buf[0] == 'I' && buf[1] == 'I') {
        is_be = 0;
    } else if (buf[0] == 'M' && buf[1] == 'M') {
        is_be = 1;
    } else {
        return;
    }
    uint16_t ver = read_u16_e(buf + 2, is_be);
    uint64_t diroff = 0;
    int is_big = 0;
    if (ver == 42U) {
        diroff = (uint64_t)read_u32_e(buf + 4, is_be);
    } else if (ver == 43U) {
        if (len < 16U) {
            return;
        }
        is_big = 1;
        diroff = read_u64_e(buf + 8, is_be);
    } else {
        return;
    }

    map->valid_hdr = 1;
    map->is_be = is_be;
    map->is_big = is_big;

    size_t cur = (diroff <= (uint64_t)len) ? (size_t)diroff : len;
    for (size_t d = 0; d < FUZZ_MAX_IFD_WALK && cur < len; d++) {
        size_t cnt_sz = is_big ? 8U : 2U;
        size_t ent_sz = is_big ? 20U : 12U;
        size_t off_sz = is_big ? 8U : 4U;
        if (cur > len || len - cur < cnt_sz) {
            break;
        }
        uint64_t nent = is_big ? read_u64_e(buf + cur, is_be) : (uint64_t)read_u16_e(buf + cur, is_be);
        size_t entries_start = cur + cnt_sz;
        if (nent > 2048U || (nent * ent_sz) > len - entries_start) {
            break;
        }
        size_t next_pos = entries_start + (size_t)(nent * ent_sz);
        if (next_pos > len || len - next_pos < off_sz) {
            break;
        }
        IfdLoc *iloc = &map->ifds[map->ifd_count++];
        iloc->offset = cur;
        iloc->count_pos = cur;
        iloc->next_pos = next_pos;

        for (size_t i = 0; i < (size_t)nent && map->tag_count < FUZZ_MAX_TAGS; i++) {
            size_t epos = entries_start + i * ent_sz;
            TagLoc *tl = &map->tags[map->tag_count++];
            tl->tag = read_u16_e(buf + epos, is_be);
            tl->dtype = read_u16_e(buf + epos + 2U, is_be);
            tl->count = is_big ? read_u64_e(buf + epos + 4U, is_be)
                               : (uint64_t)read_u32_e(buf + epos + 4U, is_be);
            tl->entry_pos = epos;
            tl->val_pos = epos + (is_big ? 12U : 8U);
            tl->val_off = is_big ? read_u64_e(buf + tl->val_pos, is_be)
                                 : (uint64_t)read_u32_e(buf + tl->val_pos, is_be);
            tl->val_is_inline = (tl->count == 1U && tl->dtype <= 4U) ||
                                (is_big && tl->count <= 2U && tl->dtype <= 4U);
        }

        uint64_t nxt = is_big ? read_u64_e(buf + next_pos, is_be)
                              : (uint64_t)read_u32_e(buf + next_pos, is_be);
        if (nxt == 0 || nxt >= (uint64_t)len || nxt == (uint64_t)cur) {
            break;
        }
        cur = (size_t)nxt;
    }
}

static void write_ifd_val_e(uint8_t *p, uint64_t v, int is_big, int is_be) {
    if (is_big) {
        write_u64_e(p, v, is_be);
    } else {
        write_u32_e(p, (uint32_t)v, is_be);
    }
}

static const TagLoc *pick_tag_by_id(const TiffMap *map, uint16_t tag, Rng *r) {
    size_t hits[FUZZ_MAX_TAGS];
    size_t n = 0;
    for (size_t i = 0; i < map->tag_count; i++) {
        if (map->tags[i].tag == tag) {
            hits[n++] = i;
        }
    }
    if (n == 0U) {
        return NULL;
    }
    return &map->tags[hits[rng_bound(r, (uint32_t)n)]];
}

static void mutate_light_valid_ish(uint8_t *buf, size_t *len_io, size_t cap, const TiffMap *map, Rng *r) {
    size_t len = *len_io;
    uint32_t mode = rng_bound(r, 4U);

    if (mode == 0U && map->tag_count > 0U) {
        /* Flip bytes inside strip/tile payload if StripOffsets/TileOffsets found */
        const TagLoc *offs = pick_tag_by_id(map, TIFFTAG_STRIPOFFSETS, r);
        const TagLoc *cnts = pick_tag_by_id(map, TIFFTAG_STRIPBYTECOUNTS, r);
        if (!offs || !cnts) {
            offs = pick_tag_by_id(map, TIFFTAG_TILEOFFSETS, r);
            cnts = pick_tag_by_id(map, TIFFTAG_TILEBYTECOUNTS, r);
        }
        if (offs && cnts) {
            uint64_t off_val = 0;
            uint64_t cnt_val = 0;
            if (offs->val_is_inline) {
                off_val = offs->val_off;
            } else if (offs->val_off <= (uint64_t)len) {
                size_t elem_sz = (offs->dtype == TIFF_LONG8 || offs->dtype == TIFF_IFD8) ? 8U : 4U;
                if (len - (size_t)offs->val_off >= elem_sz) {
                    off_val = (elem_sz == 8U) ? read_u64_e(buf + (size_t)offs->val_off, map->is_be)
                                              : (uint64_t)read_u32_e(buf + (size_t)offs->val_off, map->is_be);
                }
            }
            if (cnts->val_is_inline) {
                cnt_val = cnts->val_off;
            } else if (cnts->val_off <= (uint64_t)len) {
                size_t elem_sz = (cnts->dtype == TIFF_LONG8 || cnts->dtype == TIFF_IFD8) ? 8U : 4U;
                if (len - (size_t)cnts->val_off >= elem_sz) {
                    cnt_val = (elem_sz == 8U) ? read_u64_e(buf + (size_t)cnts->val_off, map->is_be)
                                              : (uint64_t)read_u32_e(buf + (size_t)cnts->val_off, map->is_be);
                }
            }
            if (off_val > 0ULL && off_val < (uint64_t)len) {
                size_t start = (size_t)off_val;
                size_t span = (cnt_val > 0ULL && cnt_val < (uint64_t)(len - start))
                                  ? (size_t)cnt_val
                                  : (len - start);
                if (span > 0U) {
                    uint32_t flips = 1U + rng_bound(r, 3U);
                    for (uint32_t f = 0; f < flips; f++) {
                        size_t p = start + (size_t)rng_bound(r, (uint32_t)span);
                        buf[p] ^= (uint8_t)(1U << rng_bound(r, 8U));
                    }
                    return;
                }
            }
        }
    }

    if (mode == 1U && map->valid_hdr) {
        /* Tweak orientation (1..8) or predictor or fillorder */
        const TagLoc *orient = pick_tag_by_id(map, TIFFTAG_ORIENTATION, r);
        if (orient && orient->val_pos + 2U <= len) {
            uint16_t new_o = (uint16_t)(1U + rng_bound(r, 8U));
            write_u16_e(buf + orient->val_pos, new_o, map->is_be);
            return;
        }
    }

    if (mode == 2U && len + 16U <= cap) {
        /* Append harmless trailing bytes */
        size_t extra = rng_range_sz(r, 1U, 16U);
        for (size_t i = 0; i < extra; i++) {
            buf[len + i] = (uint8_t)(rng_next(r) & 0xFFU);
        }
        *len_io = len + extra;
        return;
    }

    /* Flip 1-2 bits near end or middle of payload */
    if (len > 16U) {
        size_t p = rng_range_sz(r, 16U, len - 1U);
        buf[p] ^= (uint8_t)(1U << rng_bound(r, 8U));
    }
}

static void mutate_byte_level(uint8_t *buf, size_t *len_io, size_t cap, Rng *r) {
    size_t len = *len_io;
    if (len == 0U) {
        return;
    }
    uint32_t ops = 1U + rng_bound(r, 4U);
    for (uint32_t op_i = 0; op_i < ops && len > 0U; op_i++) {
        uint32_t kind = rng_bound(r, 5U);
        if (kind == 0U) {
            /* Bit flip */
            size_t p = rng_range_sz(r, 0U, len - 1U);
            buf[p] ^= (uint8_t)(1U << rng_bound(r, 8U));
        } else if (kind == 1U) {
            /* Byte overwrite with interesting or random values */
            static const uint8_t interesting[] = {0x00, 0x01, 0x7F, 0x80, 0xFF};
            size_t p = rng_range_sz(r, 0U, len - 1U);
            buf[p] = (rng_bound(r, 2U) == 0U) ? interesting[rng_bound(r, 5U)]
                                              : (uint8_t)(rng_next(r) & 0xFFU);
        } else if (kind == 2U && len > 8U) {
            /* Premature EOF truncation */
            uint32_t tmode = rng_bound(r, 4U);
            if (tmode == 0U) {
                len = rng_range_sz(r, 0U, (len > 16U) ? 16U : len - 1U);
            } else if (tmode == 1U) {
                len = len / 2U;
            } else if (tmode == 2U) {
                size_t cut = rng_range_sz(r, 1U, (len > 64U) ? 64U : len);
                len -= cut;
            } else {
                len = rng_range_sz(r, 1U, len - 1U);
            }
        } else if (kind == 3U && len >= 8U && len + 32U <= cap) {
            /* Duplicate/splice chunk */
            size_t src = rng_range_sz(r, 0U, len - 4U);
            size_t clen = rng_range_sz(r, 1U, 32U);
            if (src + clen > len) {
                clen = len - src;
            }
            size_t dst = rng_range_sz(r, 0U, len);
            memmove(buf + dst + clen, buf + dst, len - dst);
            memmove(buf + dst, buf + src, clen);
            len += clen;
        } else if (len >= 4U) {
            /* Multi-byte integer overwrite */
            size_t p = rng_range_sz(r, 0U, len - 4U);
            static const uint32_t vals[] = {0U, 1U, 0xFFFFU, 0x7FFFFFFFU, 0xFFFFFFFFU};
            uint32_t v = vals[rng_bound(r, 5U)];
            write_u32_e(buf + p, v, (int)rng_bound(r, 2U));
        }
    }
    *len_io = len;
}

static void mutate_structured(uint8_t *buf, size_t *len_io, size_t cap, const TiffMap *map, Rng *r) {
    size_t len = *len_io;
    if (!map->valid_hdr || len < 8U) {
        mutate_byte_level(buf, len_io, cap, r);
        return;
    }

    uint32_t ops = 1U + rng_bound(r, 3U);
    for (uint32_t op_i = 0; op_i < ops; op_i++) {
        uint32_t kind = rng_bound(r, 10U);
        if (kind == 0U) {
            /* Magic / header / BigTIFF offsetsize / root diroff corruption */
            uint32_t hsub = rng_bound(r, 4U);
            if (hsub == 0U) {
                buf[0] = (uint8_t)(rng_next(r) & 0xFFU);
                buf[1] = (uint8_t)(rng_next(r) & 0xFFU);
            } else if (hsub == 1U) {
                static const uint16_t vers[] = {0U, 41U, 42U, 43U, 44U, 0x4550U, 0xFFFFU};
                write_u16_e(buf + 2U, vers[rng_bound(r, 7U)], map->is_be);
            } else if (hsub == 2U && map->is_big && len >= 16U) {
                static const uint16_t osz[] = {0U, 4U, 8U, 16U, 0xFFFFU};
                write_u16_e(buf + 4U, osz[rng_bound(r, 5U)], map->is_be);
            } else {
                uint64_t bad_off = (rng_bound(r, 2U) == 0U) ? (uint64_t)(len + 64U) : 0xFFFFFFFFULL;
                if (map->is_big && len >= 16U) {
                    write_u64_e(buf + 8U, bad_off, map->is_be);
                } else {
                    write_u32_e(buf + 4U, (uint32_t)bad_off, map->is_be);
                }
            }
        } else if (kind == 1U && map->ifd_count > 0U) {
            /* IFD next-offset self-loops / cycles / OOB */
            size_t idx = (size_t)rng_bound(r, (uint32_t)map->ifd_count);
            size_t target = (rng_bound(r, 3U) == 0U)
                                ? 0U
                                : (size_t)rng_bound(r, (uint32_t)map->ifd_count);
            uint64_t loop_off = (rng_bound(r, 4U) == 0U) ? (uint64_t)(len + 128U)
                                                         : (uint64_t)map->ifds[target].offset;
            write_ifd_val_e(buf + map->ifds[idx].next_pos, loop_off, map->is_big, map->is_be);
        } else if (kind == 2U && map->ifd_count > 0U) {
            /* Huge IFD entry counts (0xFFFF / 0xFFFFFFFF) or 0 */
            size_t idx = (size_t)rng_bound(r, (uint32_t)map->ifd_count);
            size_t cpos = map->ifds[idx].count_pos;
            if (map->is_big && cpos + 8U <= len) {
                static const uint64_t bcnts[] = {0ULL, 1ULL, 0xFFFFULL, 0xFFFFFFFFULL,
                                                 0x7FFFFFFFFFFFFFFFULL};
                write_u64_e(buf + cpos, bcnts[rng_bound(r, 5U)], map->is_be);
            } else if (!map->is_big && cpos + 2U <= len) {
                static const uint16_t ccnts[] = {0U, 1U, 0x7FFFU, 0xFFFFU};
                write_u16_e(buf + cpos, ccnts[rng_bound(r, 4U)], map->is_be);
            }
        } else if (kind == 3U && map->tag_count > 0U) {
            /* OOB offsets on arbitrary tags or strile/subifd tags */
            size_t ti = (size_t)rng_bound(r, (uint32_t)map->tag_count);
            const TagLoc *tl = &map->tags[ti];
            uint64_t bad = (rng_bound(r, 3U) == 0U)
                               ? 0xFFFFFFFFULL
                               : ((rng_bound(r, 2U) == 0U) ? (uint64_t)(len + 256U) : 2ULL);
            if (tl->val_pos + (map->is_big ? 8U : 4U) <= len) {
                write_ifd_val_e(buf + tl->val_pos, bad, map->is_big, map->is_be);
            }
        } else if (kind == 4U && map->tag_count > 0U) {
            /* Compression-bomb strip/tile byte counts or huge dimensions */
            const TagLoc *bc = pick_tag_by_id(map, TIFFTAG_STRIPBYTECOUNTS, r);
            if (!bc) {
                bc = pick_tag_by_id(map, TIFFTAG_TILEBYTECOUNTS, r);
            }
            if (bc && bc->val_pos + (map->is_big ? 8U : 4U) <= len) {
                static const uint64_t bomb_sz[] = {0ULL, 1ULL, 0x04000000ULL, 0xFFFFFFFFULL};
                uint64_t bv = bomb_sz[rng_bound(r, 4U)];
                if (bc->val_is_inline) {
                    write_ifd_val_e(buf + bc->val_pos, bv, map->is_big, map->is_be);
                } else if (bc->val_off <= (uint64_t)len && len - (size_t)bc->val_off >= 4U) {
                    write_u32_e(buf + (size_t)bc->val_off, (uint32_t)bv, map->is_be);
                }
            }
            const TagLoc *dim = pick_tag_by_id(
                map, (rng_bound(r, 2U) == 0U) ? TIFFTAG_IMAGEWIDTH : TIFFTAG_IMAGELENGTH, r);
            if (dim && dim->val_pos + 4U <= len && rng_bound(r, 2U) == 0U) {
                static const uint32_t dims[] = {0U, 1U, 15U, 65535U, 0x10000000U, 0xFFFFFFFFU};
                write_u32_e(buf + dim->val_pos, dims[rng_bound(r, 6U)], map->is_be);
            }
        } else if (kind == 5U && map->tag_count > 0U) {
            /* Bogus BitsPerSample / SamplesPerPixel / Photometric */
            static const uint16_t targets[] = {TIFFTAG_BITSPERSAMPLE, TIFFTAG_SAMPLESPERPIXEL,
                                               TIFFTAG_PHOTOMETRIC};
            const TagLoc *tl = pick_tag_by_id(map, targets[rng_bound(r, 3U)], r);
            if (tl && tl->val_pos + 4U <= len) {
                if (tl->tag == TIFFTAG_BITSPERSAMPLE) {
                    static const uint16_t bps[] = {0U, 1U, 2U, 3U, 4U, 7U, 16U, 32U, 64U, 255U, 0xFFFFU};
                    uint16_t v = bps[rng_bound(r, 11U)];
                    if (tl->val_is_inline) {
                        write_u16_e(buf + tl->val_pos, v, map->is_be);
                    } else if (tl->val_off <= (uint64_t)len && len - (size_t)tl->val_off >= 2U) {
                        write_u16_e(buf + (size_t)tl->val_off, v, map->is_be);
                    }
                } else if (tl->tag == TIFFTAG_SAMPLESPERPIXEL) {
                    static const uint16_t spp[] = {0U, 1U, 2U, 3U, 4U, 7U, 255U, 0xFFFFU};
                    write_u16_e(buf + tl->val_pos, spp[rng_bound(r, 8U)], map->is_be);
                } else {
                    static const uint16_t ph[] = {0U, 1U, 2U, 3U, 4U, 5U, 6U, 8U, 9U, 10U,
                                                  32844U, 32845U, 0xFFFFU};
                    write_u16_e(buf + tl->val_pos, ph[rng_bound(r, 13U)], map->is_be);
                }
            }
        } else if (kind == 6U && map->tag_count > 0U) {
            /* Bogus YCbCrSubSampling / ColorMap / TransferFunction */
            const TagLoc *ycb = pick_tag_by_id(map, TIFFTAG_YCBCRSUBSAMPLING, r);
            if (ycb && ycb->val_pos + 4U <= len) {
                static const uint16_t subs[6][2] = {{0, 0}, {1, 3}, {3, 3}, {8, 8}, {4, 4}, {255, 255}};
                uint32_t si = rng_bound(r, 6U);
                write_u16_e(buf + ycb->val_pos, subs[si][0], map->is_be);
                write_u16_e(buf + ycb->val_pos + 2U, subs[si][1], map->is_be);
            }
            const TagLoc *cmap = pick_tag_by_id(map, TIFFTAG_COLORMAP, r);
            if (!cmap) {
                cmap = pick_tag_by_id(map, TIFFTAG_TRANSFERFUNCTION, r);
            }
            if (cmap && cmap->entry_pos + (map->is_big ? 20U : 12U) <= len) {
                static const uint32_t bad_cnt[] = {0U, 1U, 3U, 256U, 65536U, 0xFFFFFFFFU};
                uint32_t nc = bad_cnt[rng_bound(r, 6U)];
                if (map->is_big) {
                    write_u64_e(buf + cmap->entry_pos + 4U, (uint64_t)nc, map->is_be);
                } else {
                    write_u32_e(buf + cmap->entry_pos + 4U, nc, map->is_be);
                }
                if (rng_bound(r, 2U) == 0U) {
                    write_u16_e(buf + cmap->entry_pos + 2U, (uint16_t)TIFF_LONG, map->is_be);
                }
            }
        } else if (kind == 7U && map->tag_count > 0U) {
            /* Bogus StripOffsets / TileOffsets (count mismatch, zero, OOB, or flip strip<->tile) */
            const TagLoc *so = pick_tag_by_id(map, TIFFTAG_STRIPOFFSETS, r);
            if (!so) {
                so = pick_tag_by_id(map, TIFFTAG_TILEOFFSETS, r);
            }
            if (so && so->entry_pos + (map->is_big ? 20U : 12U) <= len) {
                uint32_t sub = rng_bound(r, 3U);
                if (sub == 0U) {
                    uint32_t nc = (rng_bound(r, 2U) == 0U) ? 0U : 0xFFFFU;
                    if (map->is_big) {
                        write_u64_e(buf + so->entry_pos + 4U, (uint64_t)nc, map->is_be);
                    } else {
                        write_u32_e(buf + so->entry_pos + 4U, nc, map->is_be);
                    }
                } else if (sub == 1U) {
                    write_ifd_val_e(buf + so->val_pos, (uint64_t)(len + 512U), map->is_big, map->is_be);
                } else {
                    /* Turn StripOffsets into TileOffsets (or vice versa) */
                    uint16_t swapped = (so->tag == TIFFTAG_STRIPOFFSETS) ? TIFFTAG_TILEOFFSETS
                                                                         : TIFFTAG_STRIPOFFSETS;
                    write_u16_e(buf + so->entry_pos, swapped, map->is_be);
                }
            }
        } else if (kind == 8U && map->tag_count > 0U) {
            /* Compression scheme / PlanarConfig / Predictor / SampleFormat swaps */
            const TagLoc *comp = pick_tag_by_id(map, TIFFTAG_COMPRESSION, r);
            if (comp && comp->val_pos + 2U <= len) {
                static const uint16_t comps[] = {
                    COMPRESSION_NONE,      COMPRESSION_CCITTRLE,  COMPRESSION_CCITTFAX3,
                    COMPRESSION_CCITTFAX4, COMPRESSION_LZW,       COMPRESSION_OJPEG,
                    COMPRESSION_JPEG,      COMPRESSION_NEXT,      COMPRESSION_CCITTRLEW,
                    COMPRESSION_PACKBITS,  COMPRESSION_THUNDERSCAN, COMPRESSION_PIXARLOG,
                    COMPRESSION_DEFLATE,   COMPRESSION_ADOBE_DEFLATE, COMPRESSION_JBIG,
                    COMPRESSION_SGILOG,    COMPRESSION_SGILOG24,  COMPRESSION_LERC,
                    COMPRESSION_LZMA,      COMPRESSION_ZSTD,      COMPRESSION_WEBP,
                    0xFFFFU};
                write_u16_e(buf + comp->val_pos, comps[rng_bound(r, 22U)], map->is_be);
            }
            const TagLoc *pc = pick_tag_by_id(map, TIFFTAG_PLANARCONFIG, r);
            if (pc && pc->val_pos + 2U <= len && rng_bound(r, 2U) == 0U) {
                static const uint16_t pcs[] = {0U, 1U, 2U, 3U};
                write_u16_e(buf + pc->val_pos, pcs[rng_bound(r, 4U)], map->is_be);
            }
        } else {
            /* Premature truncation or targeted byte corruption inside IFD */
            mutate_byte_level(buf, &len, cap, r);
            break;
        }
    }
    *len_io = len;
}

static size_t generate_mutated_input(
    const SeedCorpus *corpus, uint64_t iter, uint64_t base_seed, uint8_t *out_buf, size_t out_cap,
    size_t *out_seed_idx
) {
    Rng r;
    rng_seed_iter(&r, base_seed, iter);

    size_t seed_idx = (size_t)(iter % (uint64_t)corpus->count);
    if (iter >= (uint64_t)corpus->count) {
        seed_idx = (size_t)rng_bound(&r, (uint32_t)corpus->count);
    }
    *out_seed_idx = seed_idx;

    const SeedEntry *seed = &corpus->items[seed_idx];
    size_t len = (seed->len < out_cap) ? seed->len : out_cap;
    memcpy(out_buf, seed->data, len);

    /* Keep iter < corpus->count lightly mutated or clean occasionally, mix profiles */
    uint32_t profile = rng_bound(&r, 100U);
    TiffMap map;
    inspect_tiff_map(out_buf, len, &map);

    if (profile < 35U) {
        mutate_light_valid_ish(out_buf, &len, out_cap, &map, &r);
    } else if (profile < 60U) {
        mutate_byte_level(out_buf, &len, out_cap, &r);
    } else {
        mutate_structured(out_buf, &len, out_cap, &map, &r);
    }

    if (len > out_cap) {
        len = out_cap;
    }
    return len;
}

/* =========================================================================
 * FNV-1a Raster Hash & Full C API Fuzz Exercise
 * ========================================================================= */

static uint64_t fnv1a_raster(const uint32_t *raster, size_t n_pixels) {
    uint64_t h = 14695981039346656037ULL;
    for (size_t i = 0; i < n_pixels; i++) {
        uint32_t px = raster[i];
        for (int b = 0; b < 4; b++) {
            uint8_t byte = (uint8_t)((px >> (b * 8)) & 0xFFU);
            h ^= (uint64_t)byte;
            h *= 1099511628211ULL;
        }
    }
    return h;
}

static void exercise_tags_and_queries(TIFF *tif) {
    uint32_t u32v = 0;
    uint16_t u16v = 0, u16b = 0;
    uint64_t u64v = 0;
    float fv = 0.0f;
    float *fp = NULL;
    const char *sp = NULL;
    uint16_t *u16p0 = NULL, *u16p1 = NULL, *u16p2 = NULL;
    uint64_t *u64p = NULL;
    uint32_t jt_cnt = 0;
    void *jt_ptr = NULL;

    (void)TIFFCurrentDirectory(tif);
    (void)TIFFCurrentDirOffset(tif);
    (void)TIFFLastDirectory(tif);
    (void)TIFFNumberOfDirectories(tif);
    (void)TIFFIsTiled(tif);
    (void)TIFFIsBigEndian(tif);
    (void)TIFFIsBigTIFF(tif);
    (void)TIFFIsByteSwapped(tif);
    (void)TIFFIsUpSampled(tif);
    (void)TIFFIsMSB2LSB(tif);
    (void)TIFFGetMaxCompressionRatio(tif);

    (void)TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &u32v);
    (void)TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &u32v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_BITSPERSAMPLE, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_SAMPLESPERPIXEL, &u16v);
    (void)TIFFGetField(tif, TIFFTAG_PHOTOMETRIC, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_COMPRESSION, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_PLANARCONFIG, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_ROWSPERSTRIP, &u32v);
    (void)TIFFGetField(tif, TIFFTAG_TILEWIDTH, &u32v);
    (void)TIFFGetField(tif, TIFFTAG_TILELENGTH, &u32v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_ORIENTATION, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_SAMPLEFORMAT, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_PREDICTOR, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_FILLORDER, &u16v);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_YCBCRSUBSAMPLING, &u16v, &u16b);
    (void)TIFFGetFieldDefaulted(tif, TIFFTAG_RESOLUTIONUNIT, &u16v);
    (void)TIFFGetField(tif, TIFFTAG_XRESOLUTION, &fv);
    (void)TIFFGetField(tif, TIFFTAG_YRESOLUTION, &fv);
    (void)TIFFGetField(tif, TIFFTAG_WHITEPOINT, &fp);
    (void)TIFFGetField(tif, TIFFTAG_IMAGEDESCRIPTION, &sp);
    (void)TIFFGetField(tif, TIFFTAG_SOFTWARE, &sp);
    (void)TIFFGetField(tif, TIFFTAG_INKNAMES, &sp);
    (void)TIFFGetField(tif, TIFFTAG_EXTRASAMPLES, &u16v, &u16p0);
    (void)TIFFGetField(tif, TIFFTAG_COLORMAP, &u16p0, &u16p1, &u16p2);
    /* Always pass 3 pointers for TransferFunction (handles spp-extra == 1 and != 1 safely) */
    (void)TIFFGetField(tif, TIFFTAG_TRANSFERFUNCTION, &u16p0, &u16p1, &u16p2);
    (void)TIFFGetField(tif, TIFFTAG_STRIPOFFSETS, &u64p);
    (void)TIFFGetField(tif, TIFFTAG_STRIPBYTECOUNTS, &u64p);
    (void)TIFFGetField(tif, TIFFTAG_TILEOFFSETS, &u64p);
    (void)TIFFGetField(tif, TIFFTAG_TILEBYTECOUNTS, &u64p);
    (void)TIFFGetField(tif, TIFFTAG_EXIFIFD, &u64v);
    (void)TIFFGetField(tif, TIFFTAG_GPSIFD, &u64v);
    (void)TIFFGetField(tif, TIFFTAG_SUBIFD, &u16v, &u64p);
    (void)TIFFGetField(tif, TIFFTAG_JPEGTABLES, &jt_cnt, &jt_ptr);

    int tcnt = TIFFGetTagListCount(tif);
    for (int i = 0; i < tcnt && i < 32; i++) {
        uint32_t tag = TIFFGetTagListEntry(tif, i);
        const TIFFField *fld = TIFFFieldWithTag(tif, tag);
        if (fld) {
            (void)TIFFFieldName(fld);
            (void)TIFFFieldDataType(fld);
        }
    }

    int err_s = 0;
    (void)TIFFGetStrileOffsetWithErr(tif, 0U, &err_s);
    (void)TIFFGetStrileByteCountWithErr(tif, 0U, &err_s);
    (void)TIFFGetStrileOffsetWithErr(tif, 0xFFFFFFFFU, &err_s);
}

static void exercise_one_buffer(const uint8_t *data, size_t len, uint64_t iter) {
    MemBuf mb;
    mem_buf_init(&mb, 1);
    mb.data = (uint8_t *)data;
    mb.len = len;
    mb.cap = len;

    const char *mode = ((iter & 7ULL) == 7ULL) ? "rD" : "r";
    TIFF *tif = open_mem_fuzz_read(mode, &mb, (int)(iter & 1ULL));
    if (!tif) {
        return;
    }

    uint64_t sub_targets[8];
    int sub_is_exif[8];
    size_t sub_count = 0;

    for (int dir = 0; dir < FUZZ_MAX_DIRS; dir++) {
        exercise_tags_and_queries(tif);

        uint64_t exif_off = 0;
        if (TIFFGetField(tif, TIFFTAG_EXIFIFD, &exif_off) == 1 && exif_off != 0 &&
            sub_count < 8U) {
            sub_targets[sub_count] = exif_off;
            sub_is_exif[sub_count] = 1;
            sub_count++;
        }
        uint16_t sub_cnt = 0;
        uint64_t *sub_offs = NULL;
        if (TIFFGetField(tif, TIFFTAG_SUBIFD, &sub_cnt, &sub_offs) == 1 && sub_cnt > 0 &&
            sub_offs != NULL && sub_offs[0] != 0 && sub_count < 8U) {
            sub_targets[sub_count] = sub_offs[0];
            sub_is_exif[sub_count] = 0;
            sub_count++;
        }

        uint32_t w = 0, h = 0;
        (void)TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &w);
        (void)TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &h);
        int is_tiled = TIFFIsTiled(tif);

        /* Scanlines */
        uint64_t sl_sz64 = TIFFScanlineSize64(tif);
        if (sl_sz64 > 0 && sl_sz64 <= FUZZ_MAX_BUF) {
            uint8_t *sl_buf = (uint8_t *)calloc(1U, (size_t)sl_sz64);
            if (sl_buf) {
                uint32_t rows[3] = {0U, 1U, (h > 0U) ? (h - 1U) : 0U};
                for (int r = 0; r < 3; r++) {
                    if (rows[r] < h || r == 0) {
                        (void)TIFFReadScanline(tif, sl_buf, rows[r], 0);
                    }
                }
                free(sl_buf);
            }
        }

        if (!is_tiled) {
            uint32_t nstrips = TIFFNumberOfStrips(tif);
            uint64_t strip_sz64 = TIFFStripSize64(tif);
            size_t enc_cap = (strip_sz64 > 0 && strip_sz64 <= FUZZ_MAX_BUF) ? (size_t)strip_sz64 : 4096U;
            uint8_t *enc_buf = (uint8_t *)calloc(1U, enc_cap);
            if (enc_buf) {
                uint32_t lim = (nstrips < 4U) ? nstrips : 4U;
                for (uint32_t s = 0; s < lim; s++) {
                    uint64_t raw_sz64 = TIFFRawStripSize64(tif, s);
                    size_t raw_cap = (raw_sz64 > 0 && raw_sz64 <= FUZZ_MAX_BUF) ? (size_t)raw_sz64 : 4096U;
                    uint8_t *raw_buf = (uint8_t *)calloc(1U, raw_cap);
                    if (raw_buf) {
                        (void)TIFFReadRawStrip(tif, s, raw_buf, (tmsize_t)raw_cap);
                        free(raw_buf);
                    }
                    (void)TIFFReadEncodedStrip(tif, s, enc_buf, (tmsize_t)enc_cap);
                }
                free(enc_buf);
            }
        } else {
            uint32_t ntiles = TIFFNumberOfTiles(tif);
            uint64_t tile_sz64 = TIFFTileSize64(tif);
            size_t tile_cap = (tile_sz64 > 0 && tile_sz64 <= FUZZ_MAX_BUF) ? (size_t)tile_sz64 : 4096U;
            uint8_t *tile_buf = (uint8_t *)calloc(1U, tile_cap);
            if (tile_buf) {
                uint32_t lim = (ntiles < 4U) ? ntiles : 4U;
                for (uint32_t ti = 0; ti < lim; ti++) {
                    (void)TIFFReadEncodedTile(tif, ti, tile_buf, (tmsize_t)tile_cap);
                }
                free(tile_buf);
            }
            /* Also probe mismatched strip read safely */
            uint8_t small_buf[256];
            (void)TIFFReadEncodedStrip(tif, 0U, small_buf, (tmsize_t)sizeof(small_buf));
        }

        /* RGBA APIs */
        char emsg[1024];
        memset(emsg, 0, sizeof(emsg));
        (void)TIFFRGBAImageOK(tif, emsg);

        TIFFRGBAImage img;
        memset(&img, 0, sizeof(img));
        if (TIFFRGBAImageBegin(&img, tif, (int)(iter & 1ULL), emsg) == 1) {
            uint32_t rw = (img.width > 0U && img.width <= 1024U) ? img.width : 64U;
            uint32_t rh = (img.height > 0U && img.height <= 1024U) ? img.height : 64U;
            while ((uint64_t)rw * (uint64_t)rh * 4ULL > FUZZ_MAX_BUF && rh > 1U) {
                rh /= 2U;
            }
            while ((uint64_t)rw * (uint64_t)rh * 4ULL > FUZZ_MAX_BUF && rw > 1U) {
                rw /= 2U;
            }
            if (img.width > 0U && img.height > 0U && rw > 0U && rh > 0U &&
                (uint64_t)rw * (uint64_t)rh * 4ULL <= FUZZ_MAX_BUF) {
                uint32_t *raster = (uint32_t *)calloc((size_t)rw * (size_t)rh, sizeof(uint32_t));
                if (raster) {
                    (void)TIFFRGBAImageGet(&img, raster, rw, rh);
                    free(raster);
                }
            }
            TIFFRGBAImageEnd(&img);
        }

        if (w > 0U && h > 0U && (uint64_t)w * (uint64_t)h * 4ULL <= FUZZ_MAX_BUF) {
            uint32_t *raster = (uint32_t *)calloc((size_t)w * (size_t)h, sizeof(uint32_t));
            if (raster) {
                (void)TIFFReadRGBAImageOriented(tif, w, h, raster, ORIENTATION_BOTLEFT,
                                                (int)(iter & 1ULL));
                free(raster);
            }
        }

        if (!is_tiled) {
            uint32_t rps = 0;
            (void)TIFFGetFieldDefaulted(tif, TIFFTAG_ROWSPERSTRIP, &rps);
            uint32_t srows = (rps == 0U || rps > h) ? h : rps;
            if (w > 0U && srows > 0U && (uint64_t)w * (uint64_t)srows * 4ULL <= FUZZ_MAX_BUF) {
                uint32_t *sraster = (uint32_t *)calloc((size_t)w * (size_t)srows, sizeof(uint32_t));
                if (sraster) {
                    (void)TIFFReadRGBAStrip(tif, 0U, sraster);
                    free(sraster);
                }
            }
        } else {
            uint32_t tw = 0, tl = 0;
            if (TIFFGetField(tif, TIFFTAG_TILEWIDTH, &tw) == 1 &&
                TIFFGetField(tif, TIFFTAG_TILELENGTH, &tl) == 1 && tw > 0U && tl > 0U &&
                (uint64_t)tw * (uint64_t)tl * 4ULL <= FUZZ_MAX_BUF) {
                uint32_t *traster = (uint32_t *)calloc((size_t)tw * (size_t)tl, sizeof(uint32_t));
                if (traster) {
                    (void)TIFFReadRGBATile(tif, 0U, 0U, traster);
                    free(traster);
                }
            }
        }

        if (TIFFReadDirectory(tif) != 1) {
            break;
        }
    }

    for (size_t i = 0; i < sub_count; i++) {
        if (sub_is_exif[i]) {
            if (TIFFReadEXIFDirectory(tif, sub_targets[i]) == 1) {
                uint32_t iso = 0;
                (void)TIFFGetField(tif, EXIFTAG_ISOSPEED, &iso);
            }
        } else {
            if (TIFFSetSubDirectory(tif, sub_targets[i]) == 1) {
                exercise_tags_and_queries(tif);
            }
        }
    }

    TIFFClose(tif);
}

static void dump_hash_one_buffer(
    const uint8_t *data, size_t len, uint64_t iter, size_t seed_idx, const char *seed_name
) {
    MemBuf mb;
    mem_buf_init(&mb, 1);
    mb.data = (uint8_t *)data;
    mb.len = len;
    mb.cap = len;

    int err_count = 0;
    int warn_count = 0;
    TIFF *tif = open_mem_fuzz_read_with_err("r", &mb, 0, &err_count, &warn_count);
    if (!tif) {
        printf("ITER %" PRIu64 " SEED %zu %s ERR open_fail\n", iter, seed_idx, seed_name);
        fflush(stdout);
        return;
    }

    uint32_t w = 0, h = 0;
    if (TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &w) != 1 ||
        TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &h) != 1 || w == 0U || h == 0U ||
        (uint64_t)w * (uint64_t)h * 4ULL > FUZZ_MAX_BUF) {
        TIFFClose(tif);
        printf("ITER %" PRIu64 " SEED %zu %s ERR dim_bound\n", iter, seed_idx, seed_name);
        fflush(stdout);
        return;
    }

    uint32_t *raster = (uint32_t *)calloc((size_t)w * (size_t)h, sizeof(uint32_t));
    if (!raster) {
        TIFFClose(tif);
        printf("ITER %" PRIu64 " SEED %zu %s ERR alloc_fail\n", iter, seed_idx, seed_name);
        fflush(stdout);
        return;
    }

    int ok = TIFFReadRGBAImageOriented(tif, w, h, raster, ORIENTATION_BOTLEFT, 1);
    if (ok == 1) {
        uint64_t hash = fnv1a_raster(raster, (size_t)w * (size_t)h);
        const char *tag = (err_count > 0) ? "OK_ERR" : ((warn_count > 0) ? "OK_WARN" : "OK_CLEAN");
        printf("ITER %" PRIu64 " SEED %zu %s %s %ux%u %016" PRIx64 "\n", iter, seed_idx, seed_name,
               tag, w, h, hash);
    } else {
        printf("ITER %" PRIu64 " SEED %zu %s ERR decode_fail\n", iter, seed_idx, seed_name);
    }
    fflush(stdout);

    free(raster);
    TIFFClose(tif);
}

/* =========================================================================
 * CLI & Entrypoint
 * ========================================================================= */

static uint64_t parse_u64(const char *s, uint64_t fallback) {
    if (!s || s[0] == '\0') {
        return fallback;
    }
    char *end = NULL;
    unsigned long long v = strtoull(s, &end, 0);
    if (end == s || *end != '\0') {
        return fallback;
    }
    return (uint64_t)v;
}

int main(int argc, char **argv) {
    TIFFSetErrorHandler(quiet_err);
    TIFFSetWarningHandler(quiet_err);
    TIFFSetErrorHandlerExt(quiet_err_ext);
    TIFFSetWarningHandlerExt(quiet_err_ext);

    uint64_t base_seed = parse_u64(getenv("FUZZ_SEED"), FUZZ_DEFAULT_SEED);
    uint64_t iters = parse_u64(getenv("FUZZ_ITERS"), FUZZ_DEFAULT_ITERS);
    uint64_t start_iter = 0ULL;
    int dump_hashes = 0;
    int dump_seeds = 0;
    const char *save_corpus_path = NULL;
    const char *load_corpus_path = NULL;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--seed") == 0 && i + 1 < argc) {
            base_seed = parse_u64(argv[++i], base_seed);
        } else if (strcmp(argv[i], "--iters") == 0 && i + 1 < argc) {
            iters = parse_u64(argv[++i], iters);
        } else if (strcmp(argv[i], "--start-iter") == 0 && i + 1 < argc) {
            start_iter = parse_u64(argv[++i], 0ULL);
        } else if (strcmp(argv[i], "--only-iter") == 0 && i + 1 < argc) {
            start_iter = parse_u64(argv[++i], 0ULL);
            iters = start_iter + 1ULL;
        } else if (strcmp(argv[i], "--dump-hashes") == 0) {
            dump_hashes = 1;
            if (i + 1 < argc && argv[i + 1][0] != '-') {
                iters = parse_u64(argv[++i], iters);
            }
        } else if (strcmp(argv[i], "--dump-seeds") == 0) {
            dump_seeds = 1;
        } else if (strcmp(argv[i], "--save-corpus") == 0 && i + 1 < argc) {
            save_corpus_path = argv[++i];
        } else if (strcmp(argv[i], "--load-corpus") == 0 && i + 1 < argc) {
            load_corpus_path = argv[++i];
        } else if (argv[i][0] != '-') {
            iters = parse_u64(argv[i], iters);
        } else {
            fprintf(stderr, "Unknown option: %s\n", argv[i]);
            return 2;
        }
    }

    SeedCorpus corpus;
    if (load_corpus_path != NULL) {
        if (!load_corpus_file(&corpus, load_corpus_path)) {
            fprintf(stderr, "ERROR: Failed to load seed corpus from %s\n", load_corpus_path);
            return 2;
        }
    } else {
        build_seed_corpus(&corpus);
    }

    if (corpus.count != FUZZ_EXPECTED_SEEDS) {
        fprintf(stderr, "ERROR: Expected %u seeds in corpus, got %zu!\n", FUZZ_EXPECTED_SEEDS,
                corpus.count);
        corpus_free(&corpus);
        return 2;
    }

    if (save_corpus_path != NULL && !save_corpus_file(&corpus, save_corpus_path)) {
        fprintf(stderr, "ERROR: Failed to save seed corpus to %s\n", save_corpus_path);
        corpus_free(&corpus);
        return 2;
    }

    size_t work_cap = (size_t)FUZZ_MAX_FILE_BYTES;
    uint8_t *work_buf = (uint8_t *)malloc(work_cap);
    if (!work_buf) {
        corpus_free(&corpus);
        return 2;
    }

    if (dump_seeds) {
        for (size_t si = 0; si < corpus.count; si++) {
            dump_hash_one_buffer(corpus.items[si].data, corpus.items[si].len, (uint64_t)si, si,
                                 corpus.items[si].name);
        }
    } else {
        for (uint64_t iter = start_iter; iter < iters; iter++) {
            size_t seed_idx = 0;
            size_t len =
                generate_mutated_input(&corpus, iter, base_seed, work_buf, work_cap, &seed_idx);
            if (dump_hashes) {
                dump_hash_one_buffer(work_buf, len, iter, seed_idx, corpus.items[seed_idx].name);
            } else {
                exercise_one_buffer(work_buf, len, iter);
            }
        }

        if (!dump_hashes) {
            uint64_t completed = (iters > start_iter) ? (iters - start_iter) : (uint64_t)0;
            printf("PASS: fuzz_capi completed %" PRIu64 " iterations (seed=0x%" PRIx64
                   ", seeds=%zu, start=%" PRIu64 ")\n",
                   completed, base_seed, corpus.count, start_iter);
        }
    }

    free(work_buf);
    corpus_free(&corpus);
    return 0;
}
