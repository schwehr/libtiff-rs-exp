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

/* Faithful C11 downstream consumer harness modeling Leptonica `src/tiffio.c`. */

#define _POSIX_C_SOURCE 200809L

#include "tiffio.h"

#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <math.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(cond)                                                                                \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            fprintf(stderr, "leptonica_harness CHECK FAILED at %s:%d: %s\n", __FILE__, __LINE__,   \
                    #cond);                                                                        \
            abort();                                                                               \
        }                                                                                          \
    } while (0)

/* =========================================================================
 * Deterministic 64-bit FNV-1a and CRC64-ECMA hashers
 * ========================================================================= */

typedef struct {
    uint64_t fnv;
    uint64_t crc;
} HashState;

static uint64_t g_crc_table[256];
static int g_crc_init = 0;

static void hash_init(HashState *hs) {
    if (!g_crc_init) {
        const uint64_t poly = 0xC96C5795D7870F42ULL;
        for (uint64_t i = 0; i < 256; i++) {
            uint64_t c = i;
            for (int b = 0; b < 8; b++) {
                c = (c & 1ULL) ? ((c >> 1) ^ poly) : (c >> 1);
            }
            g_crc_table[i] = c;
        }
        g_crc_init = 1;
    }
    hs->fnv = 14695981039346656037ULL;
    hs->crc = 0ULL;
}

static void hash_bytes(HashState *hs, const void *ptr, size_t len) {
    const uint8_t *p = (const uint8_t *)ptr;
    for (size_t i = 0; i < len; i++) {
        uint8_t b = p[i];
        hs->fnv ^= b;
        hs->fnv *= 1099511628211ULL;
        hs->crc = g_crc_table[(hs->crc ^ b) & 0xFFU] ^ (hs->crc >> 8);
    }
}

static void hash_u16_le(HashState *hs, uint16_t v) {
    uint8_t b[2] = {(uint8_t)(v & 0xFFU), (uint8_t)((v >> 8) & 0xFFU)};
    hash_bytes(hs, b, 2);
}

static void hash_u32_le(HashState *hs, uint32_t v) {
    uint8_t b[4] = {
        (uint8_t)(v & 0xFFU),
        (uint8_t)((v >> 8) & 0xFFU),
        (uint8_t)((v >> 16) & 0xFFU),
        (uint8_t)((v >> 24) & 0xFFU),
    };
    hash_bytes(hs, b, 4);
}

static void hash_cstr(HashState *hs, const char *s) {
    if (s) {
        hash_bytes(hs, s, strlen(s) + 1U);
    } else {
        uint8_t z = 0;
        hash_bytes(hs, &z, 1);
    }
}

static void emit_hash(const char *name, const HashState *hs) {
    printf("HASH leptonica:%s fnv1a=%016" PRIx64 " crc64=%016" PRIx64 "\n", name, hs->fnv, hs->crc);
}

/* =========================================================================
 * Work Directory Management
 * ========================================================================= */

static const char *g_work_dir = NULL;
static char g_owned_tmpdir[PATH_MAX] = "";
static char g_tracked_files[32][PATH_MAX];
static size_t g_tracked_count = 0;

static void cleanup_workdir(void) {
    for (size_t i = 0; i < g_tracked_count; i++) {
        unlink(g_tracked_files[i]);
    }
    if (g_owned_tmpdir[0] != '\0') {
        rmdir(g_owned_tmpdir);
        g_owned_tmpdir[0] = '\0';
    }
}

static void init_workdir(const char *arg_dir) {
    if (arg_dir && arg_dir[0] != '\0') {
        g_work_dir = arg_dir;
    } else {
        const char *env_dir = getenv("TEST_WORK_DIR");
        if (env_dir && env_dir[0] != '\0') {
            g_work_dir = env_dir;
        } else {
            const char *tmp = getenv("TMPDIR");
            if (!tmp || tmp[0] == '\0') {
                tmp = "/tmp";
            }
            int n = snprintf(g_owned_tmpdir, sizeof(g_owned_tmpdir), "%s/leptonica_harness.XXXXXX",
                             tmp);
            CHECK(n > 0 && (size_t)n < sizeof(g_owned_tmpdir));
            CHECK(mkdtemp(g_owned_tmpdir) != NULL);
            g_work_dir = g_owned_tmpdir;
        }
    }
    atexit(cleanup_workdir);
}

static void make_work_path(char *out, size_t sz, const char *name) {
    int n = snprintf(out, sz, "%s/%s", g_work_dir, name);
    CHECK(n > 0 && (size_t)n < sz);
    if (g_tracked_count < 32) {
        snprintf(g_tracked_files[g_tracked_count++], PATH_MAX, "%s", out);
    }
}

/* =========================================================================
 * Quiet Error/Warning Handlers (Leptonica l_warning/l_error silencing)
 * ========================================================================= */

static void quiet_handler(const char *mod, const char *fmt, va_list ap) {
    (void)mod;
    (void)fmt;
    (void)ap;
}

/* =========================================================================
 * Memory TIFFClientOpen Stream (Leptonica pixReadMemTiff / pixWriteMemTiff)
 * ========================================================================= */

typedef struct {
    uint8_t *data;
    size_t len;
    size_t cap;
    size_t pos;
    int writable;
} LepMemStream;

static void lep_mem_init(LepMemStream *m, int writable) {
    memset(m, 0, sizeof(*m));
    m->writable = writable;
}

static void lep_mem_free(LepMemStream *m) {
    free(m->data);
    m->data = NULL;
    m->len = 0;
    m->cap = 0;
    m->pos = 0;
}

static tmsize_t lep_read_proc(thandle_t fd, void *buf, tmsize_t size) {
    LepMemStream *m = (LepMemStream *)fd;
    if (!m || size < 0) {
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

static tmsize_t lep_write_proc(thandle_t fd, void *buf, tmsize_t size) {
    LepMemStream *m = (LepMemStream *)fd;
    if (!m || !m->writable || size < 0) {
        return -1;
    }
    if (size == 0) {
        return 0;
    }
    size_t need = m->pos + (size_t)size;
    if (need > m->cap) {
        size_t new_cap = (m->cap == 0) ? 4096U : m->cap;
        while (new_cap < need) {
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
    memcpy(m->data + m->pos, buf, (size_t)size);
    m->pos = need;
    if (need > m->len) {
        m->len = need;
    }
    return size;
}

static toff_t lep_seek_proc(thandle_t fd, toff_t off, int whence) {
    LepMemStream *m = (LepMemStream *)fd;
    if (!m) {
        return (toff_t)-1;
    }
    int64_t base = 0;
    switch (whence) {
        case SEEK_SET:
            base = 0;
            break;
        case SEEK_CUR:
            base = (int64_t)m->pos;
            break;
        case SEEK_END:
            base = (int64_t)m->len;
            break;
        default:
            return (toff_t)-1;
    }
    if (whence == SEEK_SET && off > (toff_t)INT64_MAX) {
        return (toff_t)-1;
    }
    int64_t target = base + (int64_t)off;
    if (target < 0) {
        return (toff_t)-1;
    }
    if (!m->writable && (size_t)target > m->len) {
        return (toff_t)-1;
    }
    if (m->writable && (size_t)target > m->cap) {
        size_t new_cap = (m->cap == 0) ? 4096U : m->cap;
        while (new_cap < (size_t)target) {
            new_cap *= 2U;
        }
        uint8_t *nb = (uint8_t *)realloc(m->data, new_cap);
        if (!nb) {
            return (toff_t)-1;
        }
        memset(nb + m->cap, 0, new_cap - m->cap);
        m->data = nb;
        m->cap = new_cap;
    }
    if (m->writable && (size_t)target > m->len) {
        memset(m->data + m->len, 0, (size_t)target - m->len);
        m->len = (size_t)target;
    }
    m->pos = (size_t)target;
    return (toff_t)target;
}

static int lep_close_proc(thandle_t fd) {
    (void)fd;
    return 0;
}

static toff_t lep_size_proc(thandle_t fd) {
    LepMemStream *m = (LepMemStream *)fd;
    return m ? (toff_t)m->len : 0;
}

static int lep_map_proc(thandle_t fd, void **base, toff_t *size) {
    (void)fd;
    (void)base;
    (void)size;
    return 0;
}

static void lep_unmap_proc(thandle_t fd, void *base, toff_t size) {
    (void)fd;
    (void)base;
    (void)size;
}

static TIFF *open_lep_mem(LepMemStream *m, const char *name, const char *mode) {
    return TIFFClientOpen(name, mode, m, lep_read_proc, lep_write_proc, lep_seek_proc,
                          lep_close_proc, lep_size_proc, lep_map_proc, lep_unmap_proc);
}

/* Leptonica `fopenTiff` pattern: FILE* -> dup(fileno) -> TIFFFdOpen */
static TIFF *fopen_tiff_fd(FILE *fp, const char *name, const char *mode) {
    int fd = fileno(fp);
    CHECK(fd >= 0);
    int dup_fd = dup(fd);
    CHECK(dup_fd >= 0);
    TIFF *tif = TIFFFdOpen(dup_fd, name, mode);
    if (!tif) {
        close(dup_fd);
    }
    return tif;
}

/* =========================================================================
 * Helper: Read & hash scanlines + metadata + RGBA expansion
 * ========================================================================= */

static void read_and_hash_page(TIFF *tif, HashState *hs, int verify_rgba) {
    uint32_t w = 0, h = 0, rps = 0;
    uint16_t bps = 0, spp = 0, photo = 0, planar = 0, fillorder = 0, orient = 0, res_unit = 0;
    uint16_t comp = 0;
    float xres = 0.0f, yres = 0.0f;

    CHECK(TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &w) == 1);
    CHECK(TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &h) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_BITSPERSAMPLE, &bps) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_SAMPLESPERPIXEL, &spp) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_PHOTOMETRIC, &photo) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_PLANARCONFIG, &planar) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_FILLORDER, &fillorder) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_ORIENTATION, &orient) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_COMPRESSION, &comp) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_ROWSPERSTRIP, &rps) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_RESOLUTIONUNIT, &res_unit) == 1);

    hash_u32_le(hs, w);
    hash_u32_le(hs, h);
    hash_u16_le(hs, bps);
    hash_u16_le(hs, spp);
    hash_u16_le(hs, photo);
    hash_u16_le(hs, planar);
    hash_u16_le(hs, fillorder);
    hash_u16_le(hs, orient);
    hash_u16_le(hs, comp);
    hash_u32_le(hs, rps);
    hash_u16_le(hs, res_unit);

    if (TIFFGetField(tif, TIFFTAG_XRESOLUTION, &xres) == 1) {
        int32_t qx = (int32_t)llround((double)xres * 100.0);
        hash_u32_le(hs, (uint32_t)qx);
    }
    if (TIFFGetField(tif, TIFFTAG_YRESOLUTION, &yres) == 1) {
        int32_t qy = (int32_t)llround((double)yres * 100.0);
        hash_u32_le(hs, (uint32_t)qy);
    }

    const char *sw = NULL;
    if (TIFFGetField(tif, TIFFTAG_SOFTWARE, &sw) == 1) {
        hash_cstr(hs, sw);
    }
    const char *desc = NULL;
    if (TIFFGetField(tif, TIFFTAG_IMAGEDESCRIPTION, &desc) == 1) {
        hash_cstr(hs, desc);
    }

    if (photo == PHOTOMETRIC_PALETTE) {
        uint16_t *rmap = NULL, *gmap = NULL, *bmap = NULL;
        CHECK(TIFFGetField(tif, TIFFTAG_COLORMAP, &rmap, &gmap, &bmap) == 1);
        size_t n = (size_t)1U << bps;
        for (size_t i = 0; i < n; i++) {
            hash_u16_le(hs, rmap[i]);
            hash_u16_le(hs, gmap[i]);
            hash_u16_le(hs, bmap[i]);
        }
    }

    if (spp == 4 && photo == PHOTOMETRIC_RGB) {
        uint16_t ex_cnt = 0;
        uint16_t *ex_vals = NULL;
        if (TIFFGetField(tif, TIFFTAG_EXTRASAMPLES, &ex_cnt, &ex_vals) == 1) {
            hash_u16_le(hs, ex_cnt);
            for (uint16_t i = 0; i < ex_cnt; i++) {
                hash_u16_le(hs, ex_vals[i]);
            }
        }
    }

    tmsize_t ssz = TIFFScanlineSize(tif);
    CHECK(ssz > 0);
    uint8_t *row = (uint8_t *)calloc((size_t)ssz, 1U);
    CHECK(row != NULL);
    for (uint32_t y = 0; y < h; y++) {
        CHECK(TIFFReadScanline(tif, row, y, 0) == 1);
        hash_bytes(hs, row, (size_t)ssz);
    }
    free(row);

    if (verify_rgba) {
        uint32_t *rgba = (uint32_t *)calloc((size_t)w * (size_t)h, sizeof(uint32_t));
        CHECK(rgba != NULL);
        CHECK(TIFFReadRGBAImageOriented(tif, w, h, rgba, ORIENTATION_TOPLEFT, 1) == 1);
        for (size_t i = 0; i < (size_t)w * (size_t)h; i++) {
            hash_u32_le(hs, rgba[i]);
        }
        free(rgba);
    }
}

/* =========================================================================
 * Test 1: 1-bpp Bilevel Matrix (CCITT G3/G4/RLE, PackBits, LZW, Deflate, FillOrder, MinIs)
 * ========================================================================= */

static void run_1bpp_case(const char *name, uint16_t comp, uint16_t fillorder, uint16_t photo,
                          int use_g3_2d, int use_fd_stream) {
    const uint32_t w = 37U, h = 23U;
    const size_t stride = (w + 7U) / 8U;
    char path[PATH_MAX];
    FILE *fp = NULL;
    LepMemStream mem;
    lep_mem_init(&mem, 1);

    TIFF *wt = NULL;
    if (use_fd_stream) {
        char fname[128];
        snprintf(fname, sizeof(fname), "lep_%s.tif", name);
        make_work_path(path, sizeof(path), fname);
        fp = fopen(path, "w+b");
        CHECK(fp != NULL);
        wt = fopen_tiff_fd(fp, fname, "w");
    } else {
        wt = open_lep_mem(&mem, name, "w");
    }
    CHECK(wt != NULL);

    CHECK(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, w) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, h) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, 1) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PHOTOMETRIC, photo) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_COMPRESSION, comp) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_FILLORDER, fillorder) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_ROWSPERSTRIP, (comp == COMPRESSION_CCITTFAX4) ? h : 8U) == 1);
    if (comp == COMPRESSION_CCITTFAX3 && use_g3_2d) {
        CHECK(TIFFSetField(wt, TIFFTAG_GROUP3OPTIONS, (uint32_t)GROUP3OPT_2DENCODING) == 1);
    }
    CHECK(TIFFSetField(wt, TIFFTAG_XRESOLUTION, 300.0f) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_YRESOLUTION, 300.0f) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_RESOLUTIONUNIT, RESUNIT_INCH) == 1);

    uint8_t row[8];
    CHECK((size_t)TIFFScanlineSize(wt) == stride);
    for (uint32_t y = 0; y < h; y++) {
        memset(row, 0, sizeof(row));
        for (uint32_t x = 0; x < w; x++) {
            if (((x * 3U + y * 5U) % 7U) < 3U) {
                row[x / 8U] |= (uint8_t)(0x80U >> (x & 7U));
            }
        }
        CHECK(TIFFWriteScanline(wt, row, y, 0) == 1);
    }
    CHECK(TIFFWriteDirectory(wt) == 1);
    TIFFClose(wt);

    TIFF *rt = NULL;
    if (use_fd_stream) {
        rewind(fp);
        rt = fopen_tiff_fd(fp, name, "r");
    } else {
        mem.writable = 0;
        mem.pos = 0;
        rt = open_lep_mem(&mem, name, "r");
    }
    CHECK(rt != NULL);

    HashState hs;
    hash_init(&hs);
    read_and_hash_page(rt, &hs, 1);
    emit_hash(name, &hs);

    TIFFClose(rt);
    if (fp) {
        fclose(fp);
    }
    lep_mem_free(&mem);
}

/* =========================================================================
 * Test 2: 2/4/8-bpp Grayscale & Palette (COLORMAP)
 * ========================================================================= */

static void run_subbyte_and_palette_case(const char *name, uint16_t bps, uint16_t photo,
                                         uint16_t comp, int use_direct_fd) {
    const uint32_t w = 23U, h = 15U;
    char path[PATH_MAX];
    LepMemStream mem;
    lep_mem_init(&mem, 1);

    TIFF *wt = NULL;
    if (use_direct_fd) {
        char fname[128];
        snprintf(fname, sizeof(fname), "lep_%s.tif", name);
        make_work_path(path, sizeof(path), fname);
        int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
        CHECK(fd >= 0);
        wt = TIFFFdOpen(fd, fname, "w");
        CHECK(wt != NULL);
        CHECK(TIFFFileno(wt) == fd);
    } else {
        wt = open_lep_mem(&mem, name, "w");
        CHECK(wt != NULL);
    }

    CHECK(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, w) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, h) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, bps) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PHOTOMETRIC, photo) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_COMPRESSION, comp) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_ROWSPERSTRIP, 5U) == 1);

    if (photo == PHOTOMETRIC_PALETTE) {
        size_t n = (size_t)1U << bps;
        uint16_t rmap[256], gmap[256], bmap[256];
        for (size_t i = 0; i < n; i++) {
            uint16_t scale = (uint16_t)(65535U / (n - 1U));
            rmap[i] = (uint16_t)(i * scale);
            gmap[i] = (uint16_t)((n - 1U - i) * scale);
            bmap[i] = (uint16_t)(((i * 3U) % n) * scale);
        }
        CHECK(TIFFSetField(wt, TIFFTAG_COLORMAP, rmap, gmap, bmap) == 1);
    }

    tmsize_t ssz = TIFFScanlineSize(wt);
    CHECK(ssz > 0);
    uint8_t *row = (uint8_t *)calloc((size_t)ssz, 1U);
    CHECK(row != NULL);
    uint32_t mask = (1U << bps) - 1U;
    uint32_t ppb = 8U / bps;
    for (uint32_t y = 0; y < h; y++) {
        memset(row, 0, (size_t)ssz);
        for (uint32_t x = 0; x < w; x++) {
            uint32_t val = (x * 7U + y * 11U + bps) & mask;
            uint32_t shift = (ppb - 1U - (x % ppb)) * bps;
            row[x / ppb] |= (uint8_t)(val << shift);
        }
        CHECK(TIFFWriteScanline(wt, row, y, 0) == 1);
    }
    free(row);
    CHECK(TIFFWriteDirectory(wt) == 1);
    TIFFClose(wt);

    TIFF *rt = NULL;
    if (use_direct_fd) {
        int rfd = open(path, O_RDONLY);
        CHECK(rfd >= 0);
        rt = TIFFFdOpen(rfd, path, "r");
    } else {
        mem.writable = 0;
        mem.pos = 0;
        rt = open_lep_mem(&mem, name, "r");
    }
    CHECK(rt != NULL);

    HashState hs;
    hash_init(&hs);
    read_and_hash_page(rt, &hs, 1);
    emit_hash(name, &hs);
    TIFFClose(rt);
    lep_mem_free(&mem);
}

/* =========================================================================
 * Test 3: 24/32-bpp RGB/RGBA + EXTRASAMPLES + Resolution & ASCII Tags
 * ========================================================================= */

static void run_rgb_rgba_and_tags_case(const char *name, uint16_t spp, uint16_t extra_type,
                                       uint16_t comp, uint16_t pred) {
    const uint32_t w = 17U, h = 11U;
    LepMemStream mem;
    lep_mem_init(&mem, 1);
    TIFF *wt = open_lep_mem(&mem, name, "w");
    CHECK(wt != NULL);

    CHECK(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, w) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, h) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, spp) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_COMPRESSION, comp) == 1);
    if (pred != PREDICTOR_NONE) {
        CHECK(TIFFSetField(wt, TIFFTAG_PREDICTOR, pred) == 1);
    }
    CHECK(TIFFSetField(wt, TIFFTAG_ROWSPERSTRIP, 4U) == 1);
    if (spp == 4U) {
        uint16_t extra[1] = {extra_type};
        CHECK(TIFFSetField(wt, TIFFTAG_EXTRASAMPLES, 1, extra) == 1);
    }
    CHECK(TIFFSetField(wt, TIFFTAG_XRESOLUTION, 150.0f) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_YRESOLUTION, 150.0f) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_RESOLUTIONUNIT, RESUNIT_INCH) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_SOFTWARE, "Leptonica-Harness/1.84") == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_IMAGEDESCRIPTION, "Leptonica RGB/RGBA verification") == 1);

    uint8_t row[17 * 4];
    for (uint32_t y = 0; y < h; y++) {
        for (uint32_t x = 0; x < w; x++) {
            row[x * spp + 0] = (uint8_t)((x * 19U + y * 7U) & 0xFFU);
            row[x * spp + 1] = (uint8_t)((x * 11U + y * 23U) & 0xFFU);
            row[x * spp + 2] = (uint8_t)((x * 5U + y * 31U) & 0xFFU);
            if (spp == 4U) {
                row[x * spp + 3] = (uint8_t)(64U + ((x * 13U + y * 17U) % 192U));
            }
        }
        CHECK(TIFFWriteScanline(wt, row, y, 0) == 1);
    }
    CHECK(TIFFWriteDirectory(wt) == 1);
    TIFFClose(wt);

    mem.writable = 0;
    mem.pos = 0;
    TIFF *rt = open_lep_mem(&mem, name, "r");
    CHECK(rt != NULL);

    HashState hs;
    hash_init(&hs);
    read_and_hash_page(rt, &hs, 1);
    emit_hash(name, &hs);
    TIFFClose(rt);
    lep_mem_free(&mem);
}

/* =========================================================================
 * Test 4: Multi-page Append ("a" via TIFFOpen & TIFFFdOpen)
 * ========================================================================= */

static void test_multipage_append(void) {
    char path[PATH_MAX];
    make_work_path(path, sizeof(path), "lep_append.tif");

    /* Page 0: create via TIFFOpen "w" (1-bpp CCITTFAX4) */
    {
        TIFF *wt = TIFFOpen(path, "w");
        CHECK(wt != NULL);
        CHECK(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, 24U) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, 12U) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, 1) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISWHITE) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_COMPRESSION, COMPRESSION_CCITTFAX4) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_ROWSPERSTRIP, 12U) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_SOFTWARE, "Leptonica-Page0") == 1);
        uint8_t row[3];
        for (uint32_t y = 0; y < 12U; y++) {
            row[0] = (uint8_t)(0xA5U ^ (y * 17U));
            row[1] = (uint8_t)(0x5AU + y);
            row[2] = (uint8_t)(0x3CU ^ (y * 7U));
            CHECK(TIFFWriteScanline(wt, row, y, 0) == 1);
        }
        CHECK(TIFFWriteDirectory(wt) == 1);
        TIFFClose(wt);
    }

    /* Page 1: append via TIFFOpen "a" (4-bpp Palette LZW) */
    {
        TIFF *at = TIFFOpen(path, "a");
        CHECK(at != NULL);
        CHECK(TIFFSetField(at, TIFFTAG_IMAGEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(at, TIFFTAG_IMAGELENGTH, 10U) == 1);
        CHECK(TIFFSetField(at, TIFFTAG_BITSPERSAMPLE, 4) == 1);
        CHECK(TIFFSetField(at, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(at, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_PALETTE) == 1);
        CHECK(TIFFSetField(at, TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
        CHECK(TIFFSetField(at, TIFFTAG_ROWSPERSTRIP, 5U) == 1);
        uint16_t r[16], g[16], b[16];
        for (uint16_t i = 0; i < 16U; i++) {
            r[i] = (uint16_t)(i * 4369U);
            g[i] = (uint16_t)((15U - i) * 4369U);
            b[i] = (uint16_t)(((i * 5U) & 15U) * 4369U);
        }
        CHECK(TIFFSetField(at, TIFFTAG_COLORMAP, r, g, b) == 1);
        CHECK(TIFFSetField(at, TIFFTAG_IMAGEDESCRIPTION, "Appended-Page1") == 1);
        uint8_t row[8];
        for (uint32_t y = 0; y < 10U; y++) {
            for (uint32_t x = 0; x < 8U; x++) {
                row[x] = (uint8_t)(((x + y) & 0x0FU) * 0x11U);
            }
            CHECK(TIFFWriteScanline(at, row, y, 0) == 1);
        }
        CHECK(TIFFWriteDirectory(at) == 1);
        TIFFClose(at);
    }

    /* Page 2: append via TIFFFdOpen "a" (32-bpp RGBA ADOBE_DEFLATE) */
    {
        int fd = open(path, O_RDWR);
        CHECK(fd >= 0);
        TIFF *at2 = TIFFFdOpen(fd, path, "a");
        CHECK(at2 != NULL);
        CHECK(TIFFSetField(at2, TIFFTAG_IMAGEWIDTH, 10U) == 1);
        CHECK(TIFFSetField(at2, TIFFTAG_IMAGELENGTH, 8U) == 1);
        CHECK(TIFFSetField(at2, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(at2, TIFFTAG_SAMPLESPERPIXEL, 4) == 1);
        CHECK(TIFFSetField(at2, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
        CHECK(TIFFSetField(at2, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
        CHECK(TIFFSetField(at2, TIFFTAG_COMPRESSION, COMPRESSION_ADOBE_DEFLATE) == 1);
        CHECK(TIFFSetField(at2, TIFFTAG_ROWSPERSTRIP, 4U) == 1);
        uint16_t ex[1] = {EXTRASAMPLE_UNASSALPHA};
        CHECK(TIFFSetField(at2, TIFFTAG_EXTRASAMPLES, 1, ex) == 1);
        uint8_t row[40];
        for (uint32_t y = 0; y < 8U; y++) {
            for (uint32_t x = 0; x < 10U; x++) {
                row[x * 4U + 0] = (uint8_t)(x * 23U);
                row[x * 4U + 1] = (uint8_t)(y * 29U);
                row[x * 4U + 2] = (uint8_t)((x + y) * 17U);
                row[x * 4U + 3] = (uint8_t)(128U + x * 10U);
            }
            CHECK(TIFFWriteScanline(at2, row, y, 0) == 1);
        }
        CHECK(TIFFWriteDirectory(at2) == 1);
        TIFFClose(at2);
    }

    HashState hs;
    hash_init(&hs);
    TIFF *rt = TIFFOpen(path, "r");
    CHECK(rt != NULL);
    CHECK(TIFFNumberOfDirectories(rt) == 3);
    tdir_t idx = 0;
    do {
        CHECK(TIFFCurrentDirectory(rt) == idx);
        read_and_hash_page(rt, &hs, 1);
        idx++;
    } while (TIFFReadDirectory(rt) == 1);
    CHECK(idx == 3);

    CHECK(TIFFSetDirectory(rt, 1) == 1);
    read_and_hash_page(rt, &hs, 1);
    CHECK(TIFFSetDirectory(rt, 2) == 1);
    read_and_hash_page(rt, &hs, 1);
    CHECK(TIFFSetDirectory(rt, 0) == 1);
    read_and_hash_page(rt, &hs, 1);
    TIFFClose(rt);

    emit_hash("multipage_append_3pages", &hs);
}

/* =========================================================================
 * Test 5: TIFFReadRGBAImageOriented across all 8 orientations & TIFFGetFieldDefaulted
 * ========================================================================= */

static void test_orientations_and_defaults(void) {
    const uint32_t w = 19U, h = 13U;
    static const uint16_t src_orients[4] = {
        ORIENTATION_TOPLEFT,
        ORIENTATION_BOTLEFT,
        ORIENTATION_RIGHTTOP,
        ORIENTATION_LEFTBOT,
    };

    HashState hs;
    hash_init(&hs);

    for (size_t s = 0; s < 4U; s++) {
        LepMemStream mem;
        lep_mem_init(&mem, 1);
        TIFF *wt = open_lep_mem(&mem, "orient_w", "w");
        CHECK(wt != NULL);
        CHECK(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, w) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, h) == 1);
        /* Deliberately omit BITSPERSAMPLE/SAMPLESPERPIXEL/PLANARCONFIG/FILLORDER when writing?
         * For RGB 8-bit we set them, and test a minimal 1-bpp directory below for defaulted tags. */
        CHECK(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_ROWSPERSTRIP, 5U) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_ORIENTATION, src_orients[s]) == 1);

        uint8_t row[19 * 3];
        for (uint32_t y = 0; y < h; y++) {
            for (uint32_t x = 0; x < w; x++) {
                row[x * 3U + 0] = (uint8_t)((x * 13U + y * 5U + s * 17U) & 0xFFU);
                row[x * 3U + 1] = (uint8_t)((x * 7U + y * 19U + 40U) & 0xFFU);
                row[x * 3U + 2] = (uint8_t)((x * 29U + y * 3U + 90U) & 0xFFU);
            }
            CHECK(TIFFWriteScanline(wt, row, y, 0) == 1);
        }
        CHECK(TIFFWriteDirectory(wt) == 1);
        TIFFClose(wt);

        mem.writable = 0;
        mem.pos = 0;
        TIFF *rt = open_lep_mem(&mem, "orient_r", "r");
        CHECK(rt != NULL);

        uint32_t rgba[19 * 13];
        for (int req = ORIENTATION_TOPLEFT; req <= ORIENTATION_LEFTBOT; req++) {
            memset(rgba, 0, sizeof(rgba));
            CHECK(TIFFReadRGBAImageOriented(rt, w, h, rgba, req, 1) == 1);
            for (size_t i = 0; i < (size_t)w * h; i++) {
                hash_u32_le(&hs, rgba[i]);
            }
        }
        TIFFClose(rt);
        lep_mem_free(&mem);
    }

    /* Minimal directory with omitted optional tags -> verify TIFFGetFieldDefaulted */
    {
        LepMemStream mem;
        lep_mem_init(&mem, 1);
        TIFF *wt = open_lep_mem(&mem, "defaults_w", "w");
        CHECK(wt != NULL);
        CHECK(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, 8U) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, 4U) == 1);
        CHECK(TIFFSetField(wt, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        uint8_t px[4] = {0xAA, 0x55, 0xF0, 0x0F};
        CHECK(TIFFWriteEncodedStrip(wt, 0U, px, 4) == 4);
        CHECK(TIFFWriteDirectory(wt) == 1);
        TIFFClose(wt);

        mem.writable = 0;
        mem.pos = 0;
        TIFF *rt = open_lep_mem(&mem, "defaults_r", "r");
        CHECK(rt != NULL);
        read_and_hash_page(rt, &hs, 1);
        uint16_t sf = 0;
        CHECK(TIFFGetFieldDefaulted(rt, TIFFTAG_SAMPLEFORMAT, &sf) == 1);
        hash_u16_le(&hs, sf);
        /* Verify omitted PLANARCONFIG & ROWSPERSTRIP via TIFFGetField as well as Defaulted */
        uint16_t pc_get = 0;
        int got_pc = TIFFGetField(rt, TIFFTAG_PLANARCONFIG, &pc_get);
        hash_u16_le(&hs, (uint16_t)(got_pc ? 1U : 0U));
        hash_u16_le(&hs, got_pc ? pc_get : 0U);
        uint32_t rps_get = 0;
        int got_rps = TIFFGetField(rt, TIFFTAG_ROWSPERSTRIP, &rps_get);
        hash_u16_le(&hs, (uint16_t)(got_rps ? 1U : 0U));
        hash_u32_le(&hs, got_rps ? rps_get : 0U);
        TIFFClose(rt);
        lep_mem_free(&mem);
    }

    emit_hash("orientations_and_defaults", &hs);
}

int main(int argc, char **argv) {
    init_workdir((argc >= 2) ? argv[1] : NULL);

    TIFFErrorHandler prev_err = TIFFSetErrorHandler(quiet_handler);
    TIFFErrorHandler prev_warn = TIFFSetWarningHandler(quiet_handler);

    /* 1-bpp bilevel matrix */
    run_1bpp_case("bilevel_g3_1d_msb_miniswhite_fd", COMPRESSION_CCITTFAX3, FILLORDER_MSB2LSB,
                  PHOTOMETRIC_MINISWHITE, 0, 1);
    run_1bpp_case("bilevel_g3_2d_lsb_miniswhite_mem", COMPRESSION_CCITTFAX3, FILLORDER_LSB2MSB,
                  PHOTOMETRIC_MINISWHITE, 1, 0);
    run_1bpp_case("bilevel_g4_msb_miniswhite_fd", COMPRESSION_CCITTFAX4, FILLORDER_MSB2LSB,
                  PHOTOMETRIC_MINISWHITE, 0, 1);
    run_1bpp_case("bilevel_g4_lsb_minisblack_mem", COMPRESSION_CCITTFAX4, FILLORDER_LSB2MSB,
                  PHOTOMETRIC_MINISBLACK, 0, 0);
    run_1bpp_case("bilevel_rle_msb_miniswhite_fd", COMPRESSION_CCITTRLE, FILLORDER_MSB2LSB,
                  PHOTOMETRIC_MINISWHITE, 0, 1);
    run_1bpp_case("bilevel_packbits_lsb_minisblack_mem", COMPRESSION_PACKBITS, FILLORDER_LSB2MSB,
                  PHOTOMETRIC_MINISBLACK, 0, 0);
    run_1bpp_case("bilevel_lzw_msb_minisblack_fd", COMPRESSION_LZW, FILLORDER_MSB2LSB,
                  PHOTOMETRIC_MINISBLACK, 0, 1);
    run_1bpp_case("bilevel_deflate_lsb_miniswhite_mem", COMPRESSION_ADOBE_DEFLATE,
                  FILLORDER_LSB2MSB, PHOTOMETRIC_MINISWHITE, 0, 0);

    /* 2/4/8-bpp grayscale & palette */
    run_subbyte_and_palette_case("gray_2bpp_deflate_fd", 2, PHOTOMETRIC_MINISBLACK,
                                 COMPRESSION_ADOBE_DEFLATE, 1);
    run_subbyte_and_palette_case("gray_4bpp_lzw_mem", 4, PHOTOMETRIC_MINISWHITE, COMPRESSION_LZW,
                                 0);
    run_subbyte_and_palette_case("gray_8bpp_packbits_fd", 8, PHOTOMETRIC_MINISBLACK,
                                 COMPRESSION_PACKBITS, 1);
    run_subbyte_and_palette_case("palette_2bpp_lzw_mem", 2, PHOTOMETRIC_PALETTE, COMPRESSION_LZW,
                                 0);
    run_subbyte_and_palette_case("palette_4bpp_deflate_fd", 4, PHOTOMETRIC_PALETTE,
                                 COMPRESSION_ADOBE_DEFLATE, 1);
    run_subbyte_and_palette_case("palette_8bpp_packbits_mem", 8, PHOTOMETRIC_PALETTE,
                                 COMPRESSION_PACKBITS, 0);

    /* 24/32-bpp RGB/RGBA + EXTRASAMPLES + Resolution & ASCII tags */
    run_rgb_rgba_and_tags_case("rgb_24bpp_deflate", 3, 0, COMPRESSION_ADOBE_DEFLATE,
                               PREDICTOR_NONE);
    run_rgb_rgba_and_tags_case("rgba_32bpp_unass_lzw_p2", 4, EXTRASAMPLE_UNASSALPHA,
                               COMPRESSION_LZW, PREDICTOR_HORIZONTAL);
    run_rgb_rgba_and_tags_case("rgba_32bpp_assoc_deflate", 4, EXTRASAMPLE_ASSOCALPHA,
                               COMPRESSION_ADOBE_DEFLATE, PREDICTOR_NONE);

    test_multipage_append();
    test_orientations_and_defaults();

    (void)TIFFSetWarningHandler(prev_warn);
    (void)TIFFSetErrorHandler(prev_err);
    return 0;
}
