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

#define _POSIX_C_SOURCE 200809L

#include "tiffio.h"

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <math.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Private ABI prototypes exported by libtiff.so.6 (from c_shim/tiffiop_abi.h) */
extern uint32_t _TIFFMultiply32(TIFF *tif, uint32_t first, uint32_t second, const char *module);
extern uint64_t _TIFFMultiply64(TIFF *tif, uint64_t first, uint64_t second, const char *module);
extern uint64_t _TIFFAdd64(TIFF *tif, uint64_t first, uint64_t second, const char *module);
extern tmsize_t _TIFFMultiplySSize(TIFF *tif, tmsize_t first, tmsize_t second, const char *module);
extern tmsize_t _TIFFAddSSize(TIFF *tif, tmsize_t first, tmsize_t second, const char *module);
extern tmsize_t _TIFFCastUInt64ToSSize(TIFF *tif, uint64_t val, const char *module);
extern uint32_t _TIFFCastUInt64ToUInt32(TIFF *tif, uint64_t val, const char *module);
extern tmsize_t _TIFFComputeRowOffset(TIFF *tif, tmsize_t row_size, uint32_t row, const char *module);
extern uint64_t _TIFFComputeBitOffset(TIFF *tif, uint32_t pixel, uint16_t spp, uint16_t bps, const char *module);
extern uint64_t _TIFFComputeRowSize64(TIFF *tif, uint32_t width, uint16_t spp, uint16_t bps, const char *module);
extern void *_TIFFCheckMalloc(TIFF *tif, tmsize_t nmemb, tmsize_t elem_size, const char *what);
extern void *_TIFFCheckRealloc(TIFF *tif, void *buffer, tmsize_t nmemb, tmsize_t elem_size, const char *what);
extern uint32_t _TIFFClampDoubleToUInt32(double val);
extern const TIFFFieldArray *_TIFFGetExifFields(void);
extern const TIFFFieldArray *_TIFFGetGpsFields(void);
extern int _TIFFRewriteField(TIFF *tif, uint16_t tag, TIFFDataType in_datatype, tmsize_t count, void *data);
extern int TIFFSetCompressionScheme(TIFF *tif, int scheme);

#define CHECK(cond)                                                                                \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            fprintf(stderr, "CHECK FAILED at %s:%d: %s\n", __FILE__, __LINE__, #cond);             \
            abort();                                                                               \
        }                                                                                          \
    } while (0)

static const char *g_work_dir = NULL;

static void make_work_path(char *out, size_t out_sz, const char *name) {
    int n = snprintf(out, out_sz, "%s/%s", g_work_dir, name);
    CHECK(n > 0 && (size_t)n < out_sz);
}

/* =========================================================================
 * In-memory client stream for TIFFClientOpen / TIFFClientOpenExt
 * ========================================================================= */

typedef struct {
    uint8_t *data;
    size_t len;
    size_t cap;
    size_t pos;
    int close_calls;
    int magic;
} MemBuf;

static void mem_buf_init(MemBuf *m) {
    memset(m, 0, sizeof(*m));
    m->magic = 0x4D454D31;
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
    if (!m || m->magic != 0x4D454D31 || size < 0) {
        return -1;
    }
    if (m->pos >= m->len || size == 0) {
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
    if (!m || m->magic != 0x4D454D31 || size < 0) {
        return -1;
    }
    if (size == 0) {
        return 0;
    }
    size_t need = m->pos + (size_t)size;
    if (need > m->cap) {
        size_t new_cap = (m->cap == 0) ? 4096 : m->cap;
        while (new_cap < need) {
            new_cap *= 2;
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

static toff_t mem_seek(thandle_t fd, toff_t off, int whence) {
    MemBuf *m = (MemBuf *)fd;
    if (!m || m->magic != 0x4D454D31) {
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
    int64_t next = base + (int64_t)off;
    if (next < 0) {
        return (toff_t)-1;
    }
    m->pos = (size_t)next;
    return (toff_t)next;
}

static int mem_close(thandle_t fd) {
    MemBuf *m = (MemBuf *)fd;
    if (!m) {
        return -1;
    }
    m->close_calls++;
    return 0;
}

static toff_t mem_size(thandle_t fd) {
    MemBuf *m = (MemBuf *)fd;
    return m ? (toff_t)m->len : (toff_t)-1;
}

static int dummy_map(thandle_t fd, void **base, toff_t *size) {
    (void)fd;
    (void)base;
    (void)size;
    return 0;
}

static void dummy_unmap(thandle_t fd, void *base, toff_t size) {
    (void)fd;
    (void)base;
    (void)size;
}

static TIFF *open_mem_client(const char *name, const char *mode, MemBuf *m, TIFFOpenOptions *opts) {
    m->pos = 0;
    return TIFFClientOpenExt(name, mode, (thandle_t)m, mem_read, mem_write, mem_seek, mem_close,
                             mem_size, NULL, NULL, opts);
}

/* =========================================================================
 * Diagnostic handler helpers (global + Ext + ExtR + pthread isolation)
 * ========================================================================= */

typedef struct {
    int calls;
    int saw_percent_fmt;
    int stop_return;
    TIFF *last_tif;
    thandle_t last_fd;
    char last_module[128];
    char last_fmt[256];
    char last_msg[512];
} DiagCapture;

static DiagCapture g_err_cap;
static DiagCapture g_err_ext_cap;
static DiagCapture g_warn_cap;
static DiagCapture g_warn_ext_cap;

static void record_diag(DiagCapture *cap, TIFF *tif, thandle_t fd, const char *module,
                        const char *fmt, va_list ap) {
    cap->calls++;
    cap->last_tif = tif;
    cap->last_fd = fd;
    if (fmt && strchr(fmt, '%') != NULL) {
        cap->saw_percent_fmt = 1;
    }
    snprintf(cap->last_module, sizeof(cap->last_module), "%s", module ? module : "(null)");
    snprintf(cap->last_fmt, sizeof(cap->last_fmt), "%s", fmt ? fmt : "(null)");
    if (fmt) {
        vsnprintf(cap->last_msg, sizeof(cap->last_msg), fmt, ap);
    } else {
        cap->last_msg[0] = '\0';
    }
}

static void global_err_fn(const char *module, const char *fmt, va_list ap) {
    record_diag(&g_err_cap, NULL, NULL, module, fmt, ap);
}

static void global_err_ext_fn(thandle_t fd, const char *module, const char *fmt, va_list ap) {
    record_diag(&g_err_ext_cap, NULL, fd, module, fmt, ap);
}

static void global_warn_fn(const char *module, const char *fmt, va_list ap) {
    record_diag(&g_warn_cap, NULL, NULL, module, fmt, ap);
}

static void global_warn_ext_fn(thandle_t fd, const char *module, const char *fmt, va_list ap) {
    record_diag(&g_warn_ext_cap, NULL, fd, module, fmt, ap);
}

static int extr_handler(TIFF *tif, void *ud, const char *module, const char *fmt, va_list ap) {
    DiagCapture *cap = (DiagCapture *)ud;
    record_diag(cap, tif, NULL, module, fmt, ap);
    return cap->stop_return;
}

typedef struct {
    int thread_id;
    int ok;
    DiagCapture err_cap;
    DiagCapture warn_cap;
} ThreadDiagArgs;

static int thread_extr_err(TIFF *tif, void *ud, const char *module, const char *fmt, va_list ap) {
    DiagCapture *cap = (DiagCapture *)ud;
    record_diag(cap, tif, NULL, module, fmt, ap);
    return 1;
}

static int thread_extr_warn(TIFF *tif, void *ud, const char *module, const char *fmt, va_list ap) {
    DiagCapture *cap = (DiagCapture *)ud;
    record_diag(cap, tif, NULL, module, fmt, ap);
    return 1;
}

static void *diag_thread_worker(void *arg) {
    ThreadDiagArgs *ta = (ThreadDiagArgs *)arg;
    MemBuf mb;
    mem_buf_init(&mb);

    TIFFOpenOptions *opts = TIFFOpenOptionsAlloc();
    CHECK(opts != NULL);
    TIFFOpenOptionsSetErrorHandlerExtR(opts, thread_extr_err, &ta->err_cap);
    TIFFOpenOptionsSetWarningHandlerExtR(opts, thread_extr_warn, &ta->warn_cap);

    char name[64];
    snprintf(name, sizeof(name), "thread_%d.tif", ta->thread_id);
    TIFF *tif = open_mem_client(name, "w", &mb, opts);
    TIFFOpenOptionsFree(opts);
    CHECK(tif != NULL);

    for (int i = 0; i < 20; i++) {
        TIFFErrorExtR(tif, "ThrErr", "tid=%d iter=%d tag=%s", ta->thread_id, i, "err");
        TIFFWarningExtR(tif, "ThrWarn", "tid=%d iter=%d f=%.2f", ta->thread_id, i, 1.25 + i);
        /* Also trigger internal Rust unknown-tag error on this handle. */
        int ok = TIFFSetField(tif, 65400U + (uint32_t)ta->thread_id, 7);
        CHECK(ok == 0);
        CHECK(ta->err_cap.last_tif == tif);
        CHECK(ta->warn_cap.last_tif == tif);
        char expected_prefix[32];
        snprintf(expected_prefix, sizeof(expected_prefix), "tid=%d ", ta->thread_id);
        CHECK(strncmp(ta->warn_cap.last_msg, expected_prefix, strlen(expected_prefix)) == 0);
    }

    CHECK(ta->err_cap.calls == 40);
    CHECK(ta->warn_cap.calls == 20);
    CHECK(ta->err_cap.saw_percent_fmt == 1);
    CHECK(ta->warn_cap.saw_percent_fmt == 1);

    TIFFClose(tif);
    mem_buf_free(&mb);
    ta->ok = 1;
    return NULL;
}

static void test_open_close_accessors_flags_and_options(void) {
    char path[PATH_MAX];
    make_work_path(path, sizeof(path), "open_accessors.tif");
    unlink(path);

    /* File open/write/flush/close + reopen */
    TIFF *tf = TIFFOpen(path, "wl");
    CHECK(tf != NULL);
    CHECK(TIFFIsBigEndian(tf) == 0);
    CHECK(TIFFIsByteSwapped(tf) == 0);
    CHECK(TIFFIsBigTIFF(tf) == 0);
    CHECK(TIFFIsMSB2LSB(tf) == 1);
    CHECK(TIFFIsTiled(tf) == 0);
    CHECK(TIFFIsUpSampled(tf) == 0);
    CHECK(TIFFSetField(tf, TIFFTAG_IMAGEWIDTH, 4U) == 1);
    CHECK(TIFFSetField(tf, TIFFTAG_IMAGELENGTH, 2U) == 1);
    CHECK(TIFFSetField(tf, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tf, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(tf, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
    CHECK(TIFFSetField(tf, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
    uint8_t px[8] = {10, 20, 30, 40, 50, 60, 70, 80};
    CHECK(TIFFWriteEncodedStrip(tf, 0, px, 8) == 8);
    CHECK(TIFFFlushData(tf) == 1);
    CHECK(TIFFFlush(tf) == 1);
    TIFFClose(tf);

    /* Big-endian + BigTIFF + Lsb2Msb flags */
    MemBuf mb_big;
    mem_buf_init(&mb_big);
    TIFF *tb = open_mem_client("big.tif", "w8bL", &mb_big, NULL);
    CHECK(tb != NULL);
    CHECK(TIFFIsBigEndian(tb) == 1);
    CHECK(TIFFIsByteSwapped(tb) == 1);
    CHECK(TIFFIsBigTIFF(tb) == 1);
    CHECK(TIFFIsMSB2LSB(tb) == 0);
    TIFFClose(tb);
    mem_buf_free(&mb_big);

    /* TIFFFdOpen + TIFFCleanup leaves fd open; TIFFFdOpenExt + TIFFClose closes fd */
    int fd = open(path, O_RDONLY);
    CHECK(fd >= 0);
    TIFF *tfd = TIFFFdOpen(fd, path, "r");
    CHECK(tfd != NULL);
    CHECK(TIFFFileno(tfd) == fd);
    CHECK(TIFFGetMode(tfd) == O_RDONLY);
    CHECK(strcmp(TIFFFileName(tfd), path) == 0);
    const char *prev_fn = TIFFSetFileName(tfd, "renamed.tif");
    CHECK(strcmp(prev_fn, path) == 0);
    CHECK(strcmp(TIFFFileName(tfd), "renamed.tif") == 0);
    CHECK(TIFFSetFileno(tfd, fd + 10) == fd);
    CHECK(TIFFFileno(tfd) == fd + 10);
    CHECK(TIFFSetFileno(tfd, fd) == fd + 10);
    CHECK(TIFFSetMode(tfd, O_RDWR) == O_RDONLY);
    CHECK(TIFFGetMode(tfd) == O_RDWR);
    CHECK(TIFFSetMode(tfd, O_RDONLY) == O_RDWR);

    uint8_t got_px[8] = {0};
    CHECK(TIFFReadEncodedStrip(tfd, 0, got_px, 8) == 8);
    CHECK(memcmp(got_px, px, 8) == 0);

    TIFFCleanup(tfd);
    /* fd must still be valid and readable after TIFFCleanup */
    off_t seek_res = lseek(fd, 0, SEEK_SET);
    CHECK(seek_res == 0);
    uint8_t hdr[2] = {0, 0};
    CHECK(read(fd, hdr, 2) == 2);
    CHECK(hdr[0] == 'I' && hdr[1] == 'I');
    CHECK(close(fd) == 0);

    /* TIFFFdOpenExt + TIFFOpenExt + clientdata / clientinfo / procs */
    int fd2 = open(path, O_RDONLY);
    CHECK(fd2 >= 0);
    TIFFOpenOptions *opts = TIFFOpenOptionsAlloc();
    CHECK(opts != NULL);
    TIFFOpenOptionsSetMaxSingleMemAlloc(opts, 65536);
    TIFFOpenOptionsSetMaxCumulatedMemAlloc(opts, 262144);
    TIFFOpenOptionsSetWarnAboutUnknownTags(opts, 1);
    TIFF *tfd2 = TIFFFdOpenExt(fd2, path, "r", opts);
    CHECK(tfd2 != NULL);
    TIFFClose(tfd2);
    /* fd2 was closed by TIFFClose */
    CHECK(close(fd2) == -1 && errno == EBADF);

    TIFF *text = TIFFOpenExt(path, "r", opts);
    CHECK(text != NULL);
    TIFFClose(text);

    /* TIFFClientOpen: NULL map/unmap gets non-null dummy procs; custom map/unmap preserved */
    MemBuf mc;
    mem_buf_init(&mc);
    TIFF *tc = TIFFClientOpen("client.tif", "w", (thandle_t)&mc, mem_read, mem_write, mem_seek,
                              mem_close, mem_size, dummy_map, dummy_unmap);
    CHECK(tc != NULL);
    CHECK(TIFFClientdata(tc) == (thandle_t)&mc);
    MemBuf mc2;
    mem_buf_init(&mc2);
    CHECK(TIFFSetClientdata(tc, (thandle_t)&mc2) == (thandle_t)&mc);
    CHECK(TIFFClientdata(tc) == (thandle_t)&mc2);
    CHECK(TIFFSetClientdata(tc, (thandle_t)&mc) == (thandle_t)&mc2);
    CHECK(TIFFGetReadProc(tc) == mem_read);
    CHECK(TIFFGetWriteProc(tc) == mem_write);
    CHECK(TIFFGetSeekProc(tc) == mem_seek);
    CHECK(TIFFGetCloseProc(tc) == mem_close);
    CHECK(TIFFGetSizeProc(tc) == mem_size);
    CHECK(TIFFGetMapFileProc(tc) == dummy_map);
    CHECK(TIFFGetUnmapFileProc(tc) == dummy_unmap);

    int info_val1 = 111;
    int info_val2 = 222;
    CHECK(TIFFGetClientInfo(tc, "tag_a") == NULL);
    TIFFSetClientInfo(tc, &info_val1, "tag_a");
    CHECK(TIFFGetClientInfo(tc, "tag_a") == &info_val1);
    TIFFSetClientInfo(tc, &info_val2, "tag_a");
    CHECK(TIFFGetClientInfo(tc, "tag_a") == &info_val2);

    /* TIFFCleanup does NOT invoke mem_close */
    TIFFCleanup(tc);
    CHECK(mc.close_calls == 0);
    mem_buf_free(&mc);
    mem_buf_free(&mc2);

    /* MaxSingleMemAlloc enforcement via _TIFFCheckMalloc and WarnAboutUnknownTags */
    DiagCapture err_cap = {0};
    DiagCapture warn_cap = {0};
    err_cap.stop_return = 1;
    warn_cap.stop_return = 1;
    TIFFOpenOptionsSetMaxSingleMemAlloc(opts, 4096);
    TIFFOpenOptionsSetErrorHandlerExtR(opts, extr_handler, &err_cap);
    TIFFOpenOptionsSetWarningHandlerExtR(opts, extr_handler, &warn_cap);
    TIFF *tlim = TIFFOpenExt(path, "r", opts);
    CHECK(tlim != NULL);
    void *ok_mem = _TIFFCheckMalloc(tlim, 4, 8, "small_ok");
    CHECK(ok_mem != NULL);
    _TIFFfree(ok_mem);
    void *fail_mem = _TIFFCheckMalloc(tlim, 1024, 8, "too_big");
    CHECK(fail_mem == NULL);
    CHECK(err_cap.calls >= 1);
    TIFFClose(tlim);

    /* Unknown tag warning on read when WarnAboutUnknownTags == 1 */
    MemBuf mb_unk;
    mem_buf_init(&mb_unk);
    static const TIFFFieldInfo unk_fi[] = {
        {65111U, 1, 1, TIFF_LONG, FIELD_CUSTOM, 1, 0, "PrivateU32"},
    };
    TIFF *tw_unk = open_mem_client("unk_src.tif", "w", &mb_unk, NULL);
    CHECK(tw_unk != NULL);
    CHECK(TIFFMergeFieldInfo(tw_unk, unk_fi, 1) == 0);
    CHECK(TIFFSetField(tw_unk, TIFFTAG_IMAGEWIDTH, 2U) == 1);
    CHECK(TIFFSetField(tw_unk, TIFFTAG_IMAGELENGTH, 1U) == 1);
    CHECK(TIFFSetField(tw_unk, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tw_unk, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(tw_unk, TIFFTAG_ROWSPERSTRIP, 1U) == 1);
    CHECK(TIFFSetField(tw_unk, 65111U, 98765U) == 1);
    uint8_t tiny_px[2] = {1, 2};
    CHECK(TIFFWriteEncodedStrip(tw_unk, 0, tiny_px, 2) == 2);
    CHECK(TIFFWriteDirectory(tw_unk) == 1);
    TIFFClose(tw_unk);

    memset(&warn_cap, 0, sizeof(warn_cap));
    warn_cap.stop_return = 1;
    TIFFOpenOptionsSetMaxSingleMemAlloc(opts, 0);
    TIFFOpenOptionsSetMaxCumulatedMemAlloc(opts, 0);
    TIFFOpenOptionsSetWarnAboutUnknownTags(opts, 1);
    TIFFOpenOptionsSetWarningHandlerExtR(opts, extr_handler, &warn_cap);
    TIFF *tr_unk = open_mem_client("unk_dst.tif", "r", &mb_unk, opts);
    CHECK(tr_unk != NULL);
    CHECK(warn_cap.calls >= 1);
    CHECK(warn_cap.saw_percent_fmt == 1);
    const TIFFField *anon_f = TIFFFindField(tr_unk, 65111U, TIFF_ANY);
    CHECK(anon_f != NULL);
    CHECK(TIFFFieldIsAnonymous(anon_f) == 1);
    TIFFClose(tr_unk);
    mem_buf_free(&mb_unk);

    TIFFOpenOptionsFree(opts);
    TIFFOpenOptionsFree(NULL);
    unlink(path);
}

static void test_diagnostics_and_threads(void) {
    memset(&g_err_cap, 0, sizeof(g_err_cap));
    memset(&g_err_ext_cap, 0, sizeof(g_err_ext_cap));
    memset(&g_warn_cap, 0, sizeof(g_warn_cap));
    memset(&g_warn_ext_cap, 0, sizeof(g_warn_ext_cap));

    TIFFErrorHandler prev_eh = TIFFSetErrorHandler(global_err_fn);
    TIFFErrorHandlerExt prev_ehe = TIFFSetErrorHandlerExt(global_err_ext_fn);
    TIFFErrorHandler prev_wh = TIFFSetWarningHandler(global_warn_fn);
    TIFFErrorHandlerExt prev_whe = TIFFSetWarningHandlerExt(global_warn_ext_fn);

    int dummy_fd_tag = 42;
    TIFFError("ModE", "val=%d %s", 17, "ok");
    CHECK(g_err_cap.calls == 1);
    CHECK(g_err_ext_cap.calls == 1);
    CHECK(strcmp(g_err_cap.last_msg, "val=17 ok") == 0);

    TIFFErrorExt((thandle_t)&dummy_fd_tag, "ModEE", "x=%u", 99U);
    CHECK(g_err_ext_cap.calls == 2);
    CHECK(g_err_ext_cap.last_fd == (thandle_t)&dummy_fd_tag);
    CHECK(strcmp(g_err_ext_cap.last_msg, "x=99") == 0);

    TIFFWarning("ModW", "w=%.1f", 3.5);
    CHECK(g_warn_cap.calls == 1);
    CHECK(g_warn_ext_cap.calls == 1);
    CHECK(strcmp(g_warn_cap.last_msg, "w=3.5") == 0);

    TIFFWarningExt((thandle_t)&dummy_fd_tag, "ModWE", "y=%s", "warn");
    CHECK(g_warn_ext_cap.calls == 2);
    CHECK(g_warn_ext_cap.last_fd == (thandle_t)&dummy_fd_tag);
    CHECK(strcmp(g_warn_ext_cap.last_msg, "y=warn") == 0);

    /* Stop-propagation: ExtR returning 1 suppresses global, 0 falls through */
    DiagCapture err_extr = {0};
    DiagCapture warn_extr = {0};
    TIFFOpenOptions *opts = TIFFOpenOptionsAlloc();
    TIFFOpenOptionsSetErrorHandlerExtR(opts, extr_handler, &err_extr);
    TIFFOpenOptionsSetWarningHandlerExtR(opts, extr_handler, &warn_extr);

    MemBuf mb;
    mem_buf_init(&mb);
    TIFF *tif = open_mem_client("diag.tif", "w", &mb, opts);
    TIFFOpenOptionsFree(opts);
    CHECK(tif != NULL);

    int prev_e_calls = g_err_cap.calls;
    err_extr.stop_return = 1;
    TIFFErrorExtR(tif, "ExtMod", "n=%d s=%s", 55, "suppressed");
    CHECK(err_extr.calls == 1);
    CHECK(err_extr.saw_percent_fmt == 1);
    CHECK(strcmp(err_extr.last_msg, "n=55 s=suppressed") == 0);
    CHECK(g_err_cap.calls == prev_e_calls);

    err_extr.stop_return = 0;
    TIFFErrorExtR(tif, "ExtMod", "n=%d s=%s", 56, "fallthrough");
    CHECK(err_extr.calls == 2);
    CHECK(g_err_cap.calls == prev_e_calls + 1);
    CHECK(strcmp(g_err_cap.last_msg, "n=56 s=fallthrough") == 0);

    int prev_w_calls = g_warn_cap.calls;
    warn_extr.stop_return = 1;
    TIFFWarningExtR(tif, "WMod", "k=%d", 12);
    CHECK(warn_extr.calls == 1);
    CHECK(g_warn_cap.calls == prev_w_calls);

    warn_extr.stop_return = 0;
    TIFFWarningExtR(tif, "WMod", "k=%d", 13);
    CHECK(warn_extr.calls == 2);
    CHECK(g_warn_cap.calls == prev_w_calls + 1);
    CHECK(strcmp(g_warn_cap.last_msg, "k=13") == 0);

    TIFFClose(tif);
    mem_buf_free(&mb);

    /* Multi-threaded pthread ExtR isolation (two threads running concurrently) */
    ThreadDiagArgs targs[2];
    memset(targs, 0, sizeof(targs));
    targs[0].thread_id = 101;
    targs[1].thread_id = 202;
    pthread_t th[2];
    CHECK(pthread_create(&th[0], NULL, diag_thread_worker, &targs[0]) == 0);
    CHECK(pthread_create(&th[1], NULL, diag_thread_worker, &targs[1]) == 0);
    CHECK(pthread_join(th[0], NULL) == 0);
    CHECK(pthread_join(th[1], NULL) == 0);
    CHECK(targs[0].ok == 1 && targs[1].ok == 1);

    (void)TIFFSetErrorHandler(prev_eh);
    (void)TIFFSetErrorHandlerExt(prev_ehe);
    (void)TIFFSetWarningHandler(prev_wh);
    (void)TIFFSetWarningHandlerExt(prev_whe);
}

/* =========================================================================
 * Variadic tags, custom field extension, TIFFTagMethods chaining, PrintDir
 * ========================================================================= */

static int call_vset(TIFF *tif, uint32_t tag, ...) {
    va_list ap;
    va_start(ap, tag);
    int r = TIFFVSetField(tif, tag, ap);
    va_end(ap);
    return r;
}

static int call_vget(TIFF *tif, uint32_t tag, ...) {
    va_list ap;
    va_start(ap, tag);
    int r = TIFFVGetField(tif, tag, ap);
    va_end(ap);
    return r;
}

static int call_vget_def(TIFF *tif, uint32_t tag, ...) {
    va_list ap;
    va_start(ap, tag);
    int r = TIFFVGetFieldDefaulted(tif, tag, ap);
    va_end(ap);
    return r;
}

#define CUSTOM_CHAIN_TAG 65201U

typedef struct {
    TIFFTagMethods orig;
    uint32_t custom_val;
    int has_custom;
    int vset_hits;
    int vget_hits;
    int print_hits;
} TagChainState;

static TagChainState g_chain;

static int chain_vset(TIFF *tif, uint32_t tag, va_list ap) {
    g_chain.vset_hits++;
    if (tag == CUSTOM_CHAIN_TAG) {
        g_chain.custom_val = va_arg(ap, uint32_t);
        g_chain.has_custom = 1;
        return 1;
    }
    return g_chain.orig.vsetfield(tif, tag, ap);
}

static int chain_vget(TIFF *tif, uint32_t tag, va_list ap) {
    g_chain.vget_hits++;
    if (tag == CUSTOM_CHAIN_TAG) {
        if (!g_chain.has_custom) {
            return 0;
        }
        *va_arg(ap, uint32_t *) = g_chain.custom_val;
        return 1;
    }
    return g_chain.orig.vgetfield(tif, tag, ap);
}

static void chain_printdir(TIFF *tif, FILE *fd, long flags) {
    g_chain.print_hits++;
    g_chain.orig.printdir(tif, fd, flags);
    if (g_chain.has_custom && fd) {
        fprintf(fd, "  CustomChainTag: %u\n", g_chain.custom_val);
    }
}

static int g_extender_calls = 0;

static void custom_tag_extender(TIFF *tif) {
    static const TIFFFieldInfo extra_fields[] = {
        {65210U, 1, 1, TIFF_LONG, FIELD_CUSTOM, 1, 0, "ExtLong"},
        {65211U, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_BYTE, FIELD_CUSTOM, 1, 1, "ExtBytes"},
        {65212U, TIFF_VARIABLE2, TIFF_VARIABLE2, TIFF_DOUBLE, FIELD_CUSTOM, 1, 1, "ExtDoubles32"},
        {65213U, 1, 1, TIFF_ASCII, FIELD_CUSTOM, 1, 0, "ExtAscii"},
    };
    g_extender_calls++;
    CHECK(TIFFMergeFieldInfo(tif, extra_fields, 4) == 0);
}

static void test_tags_extender_field_meta_and_chaining(void) {
    const char *ver = TIFFGetVersion();
    CHECK(ver != NULL);
    CHECK(strstr(ver, "LIBTIFF, Version 4.7.2") != NULL);
    CHECK(strstr(ver, "Sam Leffler") != NULL);

    /* TIFFDataWidth across all TIFFDataType enum entries */
    CHECK(TIFFDataWidth(TIFF_NOTYPE) == 0);
    CHECK(TIFFDataWidth(TIFF_BYTE) == 1);
    CHECK(TIFFDataWidth(TIFF_ASCII) == 1);
    CHECK(TIFFDataWidth(TIFF_SHORT) == 2);
    CHECK(TIFFDataWidth(TIFF_LONG) == 4);
    CHECK(TIFFDataWidth(TIFF_RATIONAL) == 8);
    CHECK(TIFFDataWidth(TIFF_SBYTE) == 1);
    CHECK(TIFFDataWidth(TIFF_UNDEFINED) == 1);
    CHECK(TIFFDataWidth(TIFF_SSHORT) == 2);
    CHECK(TIFFDataWidth(TIFF_SLONG) == 4);
    CHECK(TIFFDataWidth(TIFF_SRATIONAL) == 8);
    CHECK(TIFFDataWidth(TIFF_FLOAT) == 4);
    CHECK(TIFFDataWidth(TIFF_DOUBLE) == 8);
    CHECK(TIFFDataWidth(TIFF_IFD) == 4);
    CHECK(TIFFDataWidth(TIFF_LONG8) == 8);
    CHECK(TIFFDataWidth(TIFF_SLONG8) == 8);
    CHECK(TIFFDataWidth(TIFF_IFD8) == 8);

    /* EXIF & GPS static field arrays */
    const TIFFFieldArray *exif_arr = _TIFFGetExifFields();
    const TIFFFieldArray *gps_arr = _TIFFGetGpsFields();
    CHECK(exif_arr != NULL && gps_arr != NULL && exif_arr != gps_arr);

    g_extender_calls = 0;
    TIFFExtendProc prev_ext = TIFFSetTagExtender(custom_tag_extender);

    MemBuf mb;
    mem_buf_init(&mb);
    TIFF *tif = open_mem_client("tags.tif", "w", &mb, NULL);
    CHECK(tif != NULL);
    CHECK(g_extender_calls >= 1);

    /* Tag list starts at 0 custom tags before FIELD_CUSTOM entries are set */
    CHECK(TIFFGetTagListCount(tif) == 0);

    const TIFFField *f_w = TIFFFindField(tif, TIFFTAG_IMAGEWIDTH, TIFF_ANY);
    CHECK(f_w != NULL);
    CHECK(TIFFFieldTag(f_w) == TIFFTAG_IMAGEWIDTH);
    CHECK(strcmp(TIFFFieldName(f_w), "ImageWidth") == 0);
    CHECK(TIFFFieldDataType(f_w) == TIFF_LONG);
    CHECK(TIFFFieldPassCount(f_w) == 0);
    CHECK(TIFFFieldReadCount(f_w) == 1);
    CHECK(TIFFFieldWriteCount(f_w) == 1);
    CHECK(TIFFFieldSetGetSize(f_w) == 4);
    CHECK(TIFFFieldSetGetCountSize(f_w) == 0);
    CHECK(TIFFFieldIsAnonymous(f_w) == 0);

    const TIFFField *f_ext_b = TIFFFieldWithTag(tif, 65211U);
    const TIFFField *f_ext_name = TIFFFieldWithName(tif, "ExtDoubles32");
    CHECK(f_ext_b != NULL && TIFFFieldPassCount(f_ext_b) == 1 && TIFFFieldSetGetCountSize(f_ext_b) == 2);
    CHECK(f_ext_name != NULL && TIFFFieldTag(f_ext_name) == 65212U && TIFFFieldSetGetCountSize(f_ext_name) == 4);

    /* TIFFTagMethods chaining */
    memset(&g_chain, 0, sizeof(g_chain));
    TIFFTagMethods *tm = TIFFAccessTagMethods(tif);
    CHECK(tm != NULL && tm->vsetfield != NULL && tm->vgetfield != NULL && tm->printdir != NULL);
    g_chain.orig = *tm;
    tm->vsetfield = chain_vset;
    tm->vgetfield = chain_vget;
    tm->printdir = chain_printdir;

    CHECK(TIFFSetField(tif, CUSTOM_CHAIN_TAG, 0xCAFEBABEU) == 1);
    uint32_t chain_got = 0;
    CHECK(TIFFGetField(tif, CUSTOM_CHAIN_TAG, &chain_got) == 1);
    CHECK(chain_got == 0xCAFEBABEU);

    /* Variadic Set/Get/GetDefaulted/VSet/VGet/VGetDefaulted/Unset across types */
    CHECK(call_vset(tif, TIFFTAG_IMAGEWIDTH, 8U) == 1);
    CHECK(call_vset(tif, TIFFTAG_IMAGELENGTH, 4U) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_XRESOLUTION, 150.0) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_YRESOLUTION, 300.0) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGEDESCRIPTION, "c_abi_test_img") == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PAGENUMBER, 1, 3) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_DOTRANGE, 0, 255) == 1);
    uint16_t extra_samples[1] = {EXTRASAMPLE_UNASSALPHA};
    CHECK(TIFFSetField(tif, TIFFTAG_EXTRASAMPLES, 1, extra_samples) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_MATTEING, 1) == 1);
    uint16_t matte = 0;
    CHECK(TIFFGetField(tif, TIFFTAG_MATTEING, &matte) == 1 && matte == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_DATATYPE, 2) == 1);
    uint16_t dt_val = 0;
    CHECK(TIFFGetField(tif, TIFFTAG_DATATYPE, &dt_val) == 1 && dt_val == 2);

    /* C16 / C32 / ASCII custom tags */
    uint8_t eb_in[4] = {1, 2, 3, 4};
    double ed_in[2] = {1.25, -3.5};
    CHECK(TIFFSetField(tif, 65210U, 424242U) == 1);
    CHECK(TIFFSetField(tif, 65211U, 4, eb_in) == 1);
    CHECK(TIFFSetField(tif, 65212U, (uint32_t)2, ed_in) == 1);
    CHECK(TIFFSetField(tif, 65213U, "custom_str") == 1);

    int tag_cnt = TIFFGetTagListCount(tif);
    CHECK(tag_cnt >= 4);
    int found_ext_long = 0;
    for (int i = 0; i < tag_cnt; i++) {
        if (TIFFGetTagListEntry(tif, i) == 65210U) {
            found_ext_long = 1;
            break;
        }
    }
    CHECK(found_ext_long == 1);

    /* TransferFunction (3 tables for RGB with spp - extra == 3) + ColorMap + InkNames + PerSample */
    uint16_t tf_r[256], tf_g[256], tf_b[256];
    for (int i = 0; i < 256; i++) {
        tf_r[i] = (uint16_t)(i * 257);
        tf_g[i] = (uint16_t)((255 - i) * 257);
        tf_b[i] = (uint16_t)(i * 128);
    }
    CHECK(TIFFSetField(tif, TIFFTAG_TRANSFERFUNCTION, tf_r, tf_g, tf_b) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_COLORMAP, tf_r, tf_g, tf_b) == 1);
    const char inks[] = "Red\0Green\0Blue\0";
    CHECK(TIFFSetField(tif, TIFFTAG_INKNAMES, (int)sizeof(inks) - 1, inks) == 1);

    CHECK(TIFFSetField(tif, TIFFTAG_PERSAMPLE, PERSAMPLE_MERGED) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SMINSAMPLEVALUE, 0.5) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SMAXSAMPLEVALUE, 254.5) == 1);
    double smin = 0.0, smax = 0.0;
    CHECK(TIFFGetField(tif, TIFFTAG_SMINSAMPLEVALUE, &smin) == 1 && fabs(smin - 0.5) < 1e-9);
    CHECK(TIFFGetField(tif, TIFFTAG_SMAXSAMPLEVALUE, &smax) == 1 && fabs(smax - 254.5) < 1e-9);

    CHECK(TIFFSetField(tif, TIFFTAG_PERSAMPLE, PERSAMPLE_MULTI) == 1);
    double mins_arr[3] = {1.0, 2.0, 3.0};
    double maxs_arr[3] = {200.0, 210.0, 220.0};
    CHECK(TIFFSetField(tif, TIFFTAG_SMINSAMPLEVALUE, mins_arr) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SMAXSAMPLEVALUE, maxs_arr) == 1);
    const double *got_mins = NULL;
    CHECK(TIFFGetField(tif, TIFFTAG_SMINSAMPLEVALUE, &got_mins) == 1 && got_mins[1] == 2.0);
    CHECK(TIFFUnsetField(tif, TIFFTAG_PERSAMPLE) == 1);

    uint16_t def_resunit = 0;
    CHECK(call_vget_def(tif, TIFFTAG_RESOLUTIONUNIT, &def_resunit) == 1);
    CHECK(def_resunit == RESUNIT_INCH);

    uint32_t got_w = 0;
    const char *got_desc = NULL;
    uint16_t got_eb_cnt = 0;
    uint8_t *got_eb = NULL;
    uint32_t got_ed_cnt = 0;
    double *got_ed = NULL;
    CHECK(call_vget(tif, TIFFTAG_IMAGEWIDTH, &got_w) == 1 && got_w == 8U);
    CHECK(TIFFGetField(tif, TIFFTAG_IMAGEDESCRIPTION, &got_desc) == 1 &&
          strcmp(got_desc, "c_abi_test_img") == 0);
    CHECK(TIFFGetField(tif, 65211U, &got_eb_cnt, &got_eb) == 1 && got_eb_cnt == 4 &&
          memcmp(got_eb, eb_in, 4) == 0);
    CHECK(TIFFGetField(tif, 65212U, &got_ed_cnt, &got_ed) == 1 && got_ed_cnt == 2 &&
          got_ed[0] == 1.25 && got_ed[1] == -3.5);

    /* UnsetField */
    CHECK(TIFFUnsetField(tif, TIFFTAG_IMAGEDESCRIPTION) == 1);
    CHECK(TIFFGetField(tif, TIFFTAG_IMAGEDESCRIPTION, &got_desc) == 0);

    /* TIFFPrintDirectory into FILE* inside work_dir */
    char ppath[PATH_MAX];
    make_work_path(ppath, sizeof(ppath), "printdir.txt");
    FILE *pf = fopen(ppath, "w+");
    CHECK(pf != NULL);
    TIFFPrintDirectory(tif, pf, TIFFPRINT_STRIPS | TIFFPRINT_COLORMAP | TIFFPRINT_CURVES);
    fflush(pf);
    CHECK(fseek(pf, 0, SEEK_END) == 0);
    long plen = ftell(pf);
    CHECK(plen > 0);
    rewind(pf);
    char *pbuf = (char *)calloc((size_t)plen + 1U, 1U);
    CHECK(pbuf != NULL);
    size_t pr = fread(pbuf, 1, (size_t)plen, pf);
    CHECK(pr == (size_t)plen);
    CHECK(strstr(pbuf, "CustomChainTag: 3405691582") != NULL);
    free(pbuf);
    fclose(pf);
    unlink(ppath);

    CHECK(g_chain.vset_hits > 0 && g_chain.vget_hits > 0 && g_chain.print_hits == 1);

    TIFFClose(tif);
    mem_buf_free(&mb);
    (void)TIFFSetTagExtender(prev_ext);
}

/* =========================================================================
 * Multi-IFD + SubIFD + EXIF + GPS + Custom directory + COG deferred striles
 * ========================================================================= */

static void write_minimal_gray_dir(TIFF *tif, uint32_t w, uint32_t h, uint8_t fill) {
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, w) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, h) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_COMPRESSION, COMPRESSION_NONE) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, h) == 1);
    size_t sz = (size_t)w * (size_t)h;
    uint8_t *buf = (uint8_t *)malloc(sz);
    CHECK(buf != NULL);
    memset(buf, fill, sz);
    CHECK(TIFFWriteEncodedStrip(tif, 0, buf, (tmsize_t)sz) == (tmsize_t)sz);
    free(buf);
}

static void test_dirs_subifd_exif_gps_and_cog(void) {
    char path[PATH_MAX];
    make_work_path(path, sizeof(path), "dirs_cog.tif");
    unlink(path);

    /* 1. Write EXIF, GPS, custom IFD, then IFD0 (with SubIFD) -> SubIFD0 -> IFD1 -> IFD2 */
    TIFF *wt = TIFFOpen(path, "wD");
    CHECK(wt != NULL);

    CHECK(TIFFCreateEXIFDirectory(wt) == 0);
    CHECK(TIFFSetField(wt, EXIFTAG_ISOSPEED, 800U) == 1);
    uint64_t exif_off = 0;
    CHECK(TIFFWriteCustomDirectory(wt, &exif_off) == 1);
    CHECK(exif_off != 0);

    CHECK(TIFFCreateGPSDirectory(wt) == 0);
    uint8_t gps_ver[4] = {2, 3, 0, 0};
    CHECK(TIFFSetField(wt, GPSTAG_VERSIONID, gps_ver) == 1);
    uint64_t gps_off = 0;
    CHECK(TIFFWriteCustomDirectory(wt, &gps_off) == 1);
    CHECK(gps_off != 0);

    /* Custom directory using _TIFFGetExifFields() or custom TIFFFieldArray */
    const TIFFFieldArray *exif_schema = _TIFFGetExifFields();
    CHECK(TIFFCreateCustomDirectory(wt, exif_schema) == 0);
    CHECK(TIFFSetField(wt, EXIFTAG_ISOSPEED, 1600U) == 1);
    uint64_t custom_off = 0;
    CHECK(TIFFWriteCustomDirectory(wt, &custom_off) == 1);
    CHECK(custom_off != 0);

    /* Main IFD 0 with SubIFD + EXIF/GPS pointers */
    CHECK(TIFFCreateDirectory(wt) == 0);
    write_minimal_gray_dir(wt, 4, 2, 0x11);
    uint64_t sub_zero[1] = {0};
    CHECK(TIFFSetField(wt, TIFFTAG_SUBIFD, 1, sub_zero) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_EXIFIFD, exif_off) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_GPSIFD, gps_off) == 1);
    CHECK(TIFFWriteDirectory(wt) == 1);

    /* SubIFD 0 */
    CHECK(TIFFSetField(wt, TIFFTAG_SUBFILETYPE, (uint32_t)FILETYPE_REDUCEDIMAGE) == 1);
    write_minimal_gray_dir(wt, 2, 1, 0x77);
    CHECK(TIFFWriteDirectory(wt) == 1);

    /* Main IFD 1 with deferred/forced striles + checkpoint */
    CHECK(TIFFDeferStrileArrayWriting(wt) == 1);
    write_minimal_gray_dir(wt, 4, 2, 0x22);
    CHECK(TIFFCheckpointDirectory(wt) == 1);
    CHECK(TIFFForceStrileArrayWriting(wt) == 1);
    CHECK(TIFFWriteDirectory(wt) == 1);

    /* Main IFD 2 */
    write_minimal_gray_dir(wt, 4, 2, 0x33);
    CHECK(TIFFWriteDirectory(wt) == 1);

    /* Inspect directories, rewrite IFD 0, unlink IFD 2 (1-based index 2 -> unlinks IFD 1) */
    CHECK(TIFFNumberOfDirectories(wt) == 3);
    CHECK(TIFFSetDirectory(wt, 0) == 1);
    CHECK(TIFFCurrentDirectory(wt) == 0);
    CHECK(TIFFLastDirectory(wt) == 0);
    CHECK(TIFFCurrentDirOffset(wt) != 0);
    CHECK(TIFFSetField(wt, TIFFTAG_SUBFILETYPE, 0U) == 1);
    CHECK(TIFFRewriteDirectory(wt) == 1);

    CHECK(TIFFSetDirectory(wt, 2) == 1);
    CHECK(TIFFLastDirectory(wt) == 1);
    CHECK(TIFFUnlinkDirectory(wt, 2) == 1);
    CHECK(TIFFNumberOfDirectories(wt) == 2);
    TIFFFreeDirectory(wt);
    TIFFClose(wt);

    /* Read back with "rD" + _TIFFRewriteField test on writable handle */
    TIFF *rt = TIFFOpen(path, "rD");
    CHECK(rt != NULL);
    CHECK(TIFFNumberOfDirectories(rt) == 2);

    uint16_t sub_cnt = 0;
    uint64_t *sub_offs = NULL;
    CHECK(TIFFGetField(rt, TIFFTAG_SUBIFD, &sub_cnt, &sub_offs) == 1);
    CHECK(sub_cnt == 1 && sub_offs[0] != 0);

    uint64_t got_exif = 0, got_gps = 0;
    CHECK(TIFFGetField(rt, TIFFTAG_EXIFIFD, &got_exif) == 1 && got_exif == exif_off);
    CHECK(TIFFGetField(rt, TIFFTAG_GPSIFD, &got_gps) == 1 && got_gps == gps_off);

    int err = -1;
    uint64_t s0_off = TIFFGetStrileOffsetWithErr(rt, 0, &err);
    CHECK(err == 0 && s0_off != 0);
    CHECK(TIFFGetStrileOffset(rt, 0) == s0_off);
    uint64_t s0_cnt = TIFFGetStrileByteCountWithErr(rt, 0, &err);
    CHECK(err == 0 && s0_cnt == 8);
    CHECK(TIFFGetStrileByteCount(rt, 0) == 8);

    /* Jump into SubIFD */
    uint64_t ifd0_off = TIFFCurrentDirOffset(rt);
    CHECK(TIFFSetSubDirectory(rt, sub_offs[0]) == 1);
    uint32_t sw = 0;
    CHECK(TIFFGetField(rt, TIFFTAG_IMAGEWIDTH, &sw) == 1 && sw == 2U);
    uint8_t sub_px[2] = {0};
    CHECK(TIFFReadEncodedStrip(rt, 0, sub_px, 2) == 2);
    CHECK(sub_px[0] == 0x77 && sub_px[1] == 0x77);
    CHECK(TIFFReadDirectory(rt) == 0); /* end of SubIFD chain */

    /* Read EXIF, GPS, Custom dirs */
    CHECK(TIFFReadEXIFDirectory(rt, got_exif) == 1);
    uint32_t iso = 0;
    CHECK(TIFFGetField(rt, EXIFTAG_ISOSPEED, &iso) == 1 && iso == 800U);

    CHECK(TIFFReadGPSDirectory(rt, got_gps) == 1);
    uint8_t *gv_ptr = NULL;
    CHECK(TIFFGetField(rt, GPSTAG_VERSIONID, &gv_ptr) == 1 && gv_ptr != NULL);
    CHECK(gv_ptr[0] == 2 && gv_ptr[1] == 3);

    CHECK(TIFFReadCustomDirectory(rt, custom_off, exif_schema) == 1);
    CHECK(TIFFGetField(rt, EXIFTAG_ISOSPEED, &iso) == 1 && iso == 1600U);

    /* Return to main chain via SetSubDirectory(ifd0_off) and advance to IFD1 */
    CHECK(TIFFSetSubDirectory(rt, ifd0_off) == 1);
    CHECK(TIFFReadDirectory(rt) == 1);
    uint8_t ifd1_px[8] = {0};
    CHECK(TIFFReadEncodedStrip(rt, 0, ifd1_px, 8) == 8);
    CHECK(ifd1_px[0] == 0x33);
    TIFFClose(rt);

    /* _TIFFRewriteField + TIFFSetupStrips */
    TIFF *rwt = TIFFOpen(path, "r+");
    CHECK(rwt != NULL);
    uint32_t new_subfile = FILETYPE_PAGE;
    CHECK(_TIFFRewriteField(rwt, TIFFTAG_SUBFILETYPE, TIFF_LONG, 1, &new_subfile) == 1);
    TIFFClose(rwt);

    TIFF *verify_rw = TIFFOpen(path, "r");
    CHECK(verify_rw != NULL);
    uint32_t got_subfile = 0;
    CHECK(TIFFGetField(verify_rw, TIFFTAG_SUBFILETYPE, &got_subfile) == 1 && got_subfile == FILETYPE_PAGE);
    TIFFClose(verify_rw);

    unlink(path);
}

/* =========================================================================
 * Striped, tiled, scanline, raw/encoded, user-buffer, codecs, swab, color, alloc
 * ========================================================================= */

static int g_custom_codec_init_calls = 0;
static int custom_codec_init(TIFF *tif, int scheme) {
    (void)tif;
    (void)scheme;
    g_custom_codec_init_calls++;
    return 1;
}

static void test_io_codecs_swab_color_and_alloc(void) {
    /* Allocators & memory ops */
    uint8_t *m1 = (uint8_t *)_TIFFmalloc(32);
    CHECK(m1 != NULL);
    _TIFFmemset(m1, 0x5A, 32);
    uint8_t *m2 = (uint8_t *)_TIFFmalloc(32);
    CHECK(m2 != NULL);
    _TIFFmemset(m2, 0, 32);
    CHECK(m2[0] == 0 && m2[31] == 0);
    _TIFFmemcpy(m2, m1, 32);
    CHECK(_TIFFmemcmp(m1, m2, 32) == 0);
    m1[10] = 0x5B;
    CHECK(_TIFFmemcmp(m1, m2, 32) > 0);
    m2 = (uint8_t *)_TIFFrealloc(m2, 64);
    CHECK(m2 != NULL);
    _TIFFfree(m1);
    _TIFFfree(m2);

    void *cm = _TIFFCheckMalloc(NULL, 4, 4, "chk_m");
    CHECK(cm != NULL);
    cm = _TIFFCheckRealloc(NULL, cm, 8, 4, "chk_r");
    CHECK(cm != NULL);
    _TIFFfree(cm);

    CHECK(_TIFFMultiply32(NULL, 6U, 7U, "mul32") == 42U);
    CHECK(_TIFFMultiply64(NULL, 100000ULL, 200000ULL, "mul64") == 20000000000ULL);
    CHECK(_TIFFAdd64(NULL, 10ULL, 20ULL, "add64") == 30ULL);
    CHECK(_TIFFMultiplySSize(NULL, 5, 9, "muls") == 45);
    CHECK(_TIFFAddSSize(NULL, 12, 30, "adds") == 42);
    CHECK(_TIFFCastUInt64ToSSize(NULL, 1234ULL, "css") == 1234);
    CHECK(_TIFFCastUInt64ToUInt32(NULL, 5678ULL, "cu32") == 5678U);
    CHECK(_TIFFComputeRowOffset(NULL, 100, 3U, "rowoff") == 300);
    CHECK(_TIFFComputeBitOffset(NULL, 3U, 2, 4, "bitoff") == 24ULL);
    CHECK(_TIFFComputeRowSize64(NULL, 5U, 1, 1, "row64") == 1ULL);
    CHECK(_TIFFClampDoubleToUInt32(-5.0) == 0U);
    CHECK(_TIFFClampDoubleToUInt32(1e20) == UINT32_MAX);

    /* Swab & BitRev */
    uint16_t s16 = 0x1234U;
    TIFFSwabShort(&s16);
    CHECK(s16 == 0x3412U);
    uint32_t s32 = 0x12345678U;
    TIFFSwabLong(&s32);
    CHECK(s32 == 0x78563412U);
    uint64_t s64 = 0x0102030405060708ULL;
    TIFFSwabLong8(&s64);
    CHECK(s64 == 0x0807060504030201ULL);
    float f32 = 1.5f;
    TIFFSwabFloat(&f32);
    TIFFSwabFloat(&f32);
    CHECK(f32 == 1.5f);
    double f64 = -42.25;
    TIFFSwabDouble(&f64);
    TIFFSwabDouble(&f64);
    CHECK(f64 == -42.25);

    uint16_t a16[2] = {0x0102, 0x0304};
    TIFFSwabArrayOfShort(a16, 2);
    CHECK(a16[0] == 0x0201 && a16[1] == 0x0403);
    uint8_t a24[6] = {1, 2, 3, 4, 5, 6};
    TIFFSwabArrayOfTriples(a24, 2);
    CHECK(a24[0] == 3 && a24[1] == 2 && a24[2] == 1 && a24[3] == 6);
    uint32_t a32[2] = {0x11223344U, 0xAABBCCDDU};
    TIFFSwabArrayOfLong(a32, 2);
    CHECK(a32[0] == 0x44332211U && a32[1] == 0xDDCCBBAAU);
    uint64_t a64[1] = {0x0102030405060708ULL};
    TIFFSwabArrayOfLong8(a64, 1);
    CHECK(a64[0] == 0x0807060504030201ULL);
    float af32[2] = {1.0f, 2.0f};
    TIFFSwabArrayOfFloat(af32, 2);
    TIFFSwabArrayOfFloat(af32, 2);
    CHECK(af32[0] == 1.0f && af32[1] == 2.0f);
    double af64[2] = {3.0, 4.0};
    TIFFSwabArrayOfDouble(af64, 2);
    TIFFSwabArrayOfDouble(af64, 2);
    CHECK(af64[0] == 3.0 && af64[1] == 4.0);

    uint8_t bits[2] = {0x80, 0x01};
    TIFFReverseBits(bits, 2);
    CHECK(bits[0] == 0x01 && bits[1] == 0x80);
    const unsigned char *brev0 = TIFFGetBitRevTable(0);
    const unsigned char *brev1 = TIFFGetBitRevTable(1);
    CHECK(brev0[0x80] == 0x80 && brev1[0x80] == 0x01);

    /* Color: CIELab & YCbCr trailing buffer layout */
    TIFFDisplay disp = {
        {{3.2410f, -1.5374f, -0.4986f}, {-0.9692f, 1.8760f, 0.0416f}, {0.0556f, -0.2040f, 1.0570f}},
        100.0f, 100.0f, 100.0f, 255U, 255U, 255U, 1.0f, 1.0f, 1.0f, 2.4f, 2.4f, 2.4f};
    float ref_white[3] = {D50_X0, D50_Y0, D50_Z0};
    TIFFCIELabToRGB *cielab = (TIFFCIELabToRGB *)_TIFFmalloc((tmsize_t)sizeof(TIFFCIELabToRGB));
    CHECK(cielab != NULL);
    CHECK(TIFFCIELabToRGBInit(cielab, &disp, ref_white) == 0);
    float lx = 0, ly = 0, lz = 0;
    TIFFCIELabToXYZ(cielab, 200U, 10, -5, &lx, &ly, &lz);
    uint32_t lr = 0, lg = 0, lb = 0;
    TIFFXYZToRGB(cielab, lx, ly, lz, &lr, &lg, &lb);
    CHECK(lr <= 255U && lg <= 255U && lb <= 255U);
    _TIFFfree(cielab);

    size_t ycbcr_hdr_rounded =
        ((sizeof(TIFFYCbCrToRGB) + sizeof(long) - 1) / sizeof(long)) * sizeof(long);
    size_t ycbcr_sz = ycbcr_hdr_rounded + 4 * 256 * sizeof(TIFFRGBValue) +
                      2 * 256 * sizeof(int) + 3 * 256 * sizeof(int32_t);
    TIFFYCbCrToRGB *ycbcr = (TIFFYCbCrToRGB *)_TIFFmalloc((tmsize_t)ycbcr_sz);
    CHECK(ycbcr != NULL);
    float luma[3] = {0.299f, 0.587f, 0.114f};
    float rbw[6] = {0.0f, 255.0f, 128.0f, 255.0f, 128.0f, 255.0f};
    CHECK(TIFFYCbCrToRGBInit(ycbcr, luma, rbw) == 0);
    uint32_t yr = 0, yg = 0, yb = 0;
    TIFFYCbCrtoRGB(ycbcr, 180U, 128, 128, &yr, &yg, &yb);
    CHECK(yr >= 175U && yr <= 185U && yg >= 175U && yg <= 185U && yb >= 175U && yb <= 185U);
    _TIFFfree(ycbcr);

    /* Codec discovery, registration, and TIFFSetCompressionScheme */
    CHECK(TIFFIsCODECConfigured(COMPRESSION_NONE) == 1);
    CHECK(TIFFIsCODECConfigured(COMPRESSION_LZW) == 1);
    CHECK(TIFFIsCODECConfigured(COMPRESSION_ADOBE_DEFLATE) == 1);
    CHECK(TIFFIsCODECConfigured(COMPRESSION_PACKBITS) == 1);
    CHECK(TIFFFindCODEC(COMPRESSION_ADOBE_DEFLATE) != NULL);

    TIFFCodec *codecs = TIFFGetConfiguredCODECs();
    CHECK(codecs != NULL);
    int codec_count = 0;
    while (codecs[codec_count].name != NULL) {
        codec_count++;
    }
    CHECK(codec_count >= 5);
    _TIFFfree(codecs);

    g_custom_codec_init_calls = 0;
    TIFFCodec *reg_c = TIFFRegisterCODEC(65501U, "CustomTestCodec", custom_codec_init);
    CHECK(reg_c != NULL);
    CHECK(TIFFIsCODECConfigured(65501U) == 1);
    const TIFFCodec *found_c = TIFFFindCODEC(65501U);
    CHECK(found_c == reg_c && strcmp(found_c->name, "CustomTestCodec") == 0);

    MemBuf mb_c;
    mem_buf_init(&mb_c);
    TIFF *tc = open_mem_client("codec.tif", "w", &mb_c, NULL);
    CHECK(tc != NULL);
    CHECK(TIFFSetCompressionScheme(tc, 65501) == 1);
    CHECK(g_custom_codec_init_calls == 1);
    TIFFClose(tc);
    mem_buf_free(&mb_c);

    TIFFUnRegisterCODEC(reg_c);
    CHECK(TIFFFindCODEC(65501U) == NULL);

    /* Striped scanline & Deflate strip I/O + TIFFReadFromUserBuffer + BufferSetup */
    MemBuf mb_s;
    mem_buf_init(&mb_s);
    TIFF *ts = open_mem_client("striped.tif", "w", &mb_s, NULL);
    CHECK(ts != NULL);
    CHECK(TIFFSetField(ts, TIFFTAG_IMAGEWIDTH, 10U) == 1);
    CHECK(TIFFSetField(ts, TIFFTAG_IMAGELENGTH, 6U) == 1);
    CHECK(TIFFSetField(ts, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(ts, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
    CHECK(TIFFSetField(ts, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
    CHECK(TIFFSetField(ts, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(ts, TIFFTAG_COMPRESSION, COMPRESSION_ADOBE_DEFLATE) == 1);
    uint32_t def_rps = TIFFDefaultStripSize(ts, 0U);
    CHECK(def_rps >= 1U);
    CHECK(TIFFSetField(ts, TIFFTAG_ROWSPERSTRIP, 3U) == 1);
    CHECK(TIFFSetupStrips(ts) == 1);
    CHECK(TIFFWriteCheck(ts, 0, "striped") == 1);
    CHECK(TIFFWriteBufferSetup(ts, NULL, -1) == 1);
    CHECK(TIFFGetMaxCompressionRatio(ts) >= 1ULL);
    CHECK(TIFFScanlineSize(ts) == 30);
    CHECK(TIFFScanlineSize64(ts) == 30ULL);
    CHECK(TIFFRasterScanlineSize(ts) == 30);
    CHECK(TIFFRasterScanlineSize64(ts) == 30ULL);
    CHECK(TIFFStripSize(ts) == 90);
    CHECK(TIFFStripSize64(ts) == 90ULL);
    CHECK(TIFFVStripSize(ts, 2U) == 60);
    CHECK(TIFFVStripSize64(ts, 2U) == 60ULL);
    CHECK(TIFFNumberOfStrips(ts) == 2U);
    CHECK(TIFFComputeStrip(ts, 4U, 0) == 1U);

    uint8_t strip0[90], strip1[90];
    for (int i = 0; i < 90; i++) {
        strip0[i] = (uint8_t)(i + 1);
        strip1[i] = (uint8_t)(100 + i);
    }
    CHECK(TIFFWriteEncodedStrip(ts, 0, strip0, 90) == 90);
    CHECK(TIFFWriteEncodedStrip(ts, 1, strip1, 90) == 90);
    CHECK(TIFFCurrentStrip(ts) == 1U);
    CHECK(TIFFWriteDirectory(ts) == 1);
    TIFFClose(ts);

    TIFF *trs = open_mem_client("striped_r.tif", "r", &mb_s, NULL);
    CHECK(trs != NULL);
    CHECK(TIFFReadBufferSetup(trs, NULL, 4096) == 1);
    tmsize_t raw_sz = TIFFRawStripSize(trs, 0);
    CHECK(raw_sz > 0 && (uint64_t)raw_sz == TIFFRawStripSize64(trs, 0));
    uint8_t *raw_buf = (uint8_t *)malloc((size_t)raw_sz);
    uint8_t dec_buf[90] = {0};
    CHECK(raw_buf != NULL);
    CHECK(TIFFReadRawStrip(trs, 0, raw_buf, raw_sz) == raw_sz);
    CHECK(TIFFReadFromUserBuffer(trs, 0, raw_buf, raw_sz, dec_buf, 90) == 1);
    CHECK(memcmp(dec_buf, strip0, 90) == 0);
    free(raw_buf);

    uint8_t enc_out[90] = {0};
    CHECK(TIFFReadEncodedStrip(trs, 1, enc_out, -1) == 90);
    CHECK(memcmp(enc_out, strip1, 90) == 0);
    TIFFClose(trs);
    mem_buf_free(&mb_s);

    /* Uncompressed scanline read/write + TIFFCurrentRow */
    MemBuf mb_sl;
    mem_buf_init(&mb_sl);
    TIFF *tsl = open_mem_client("scanline.tif", "w", &mb_sl, NULL);
    CHECK(tsl != NULL);
    CHECK(TIFFSetField(tsl, TIFFTAG_IMAGEWIDTH, 6U) == 1);
    CHECK(TIFFSetField(tsl, TIFFTAG_IMAGELENGTH, 4U) == 1);
    CHECK(TIFFSetField(tsl, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tsl, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(tsl, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
    CHECK(TIFFSetField(tsl, TIFFTAG_COMPRESSION, COMPRESSION_NONE) == 1);
    CHECK(TIFFSetField(tsl, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
    for (uint32_t r = 0; r < 4U; r++) {
        uint8_t row[6];
        for (int c = 0; c < 6; c++) {
            row[c] = (uint8_t)(r * 16U + (uint32_t)c);
        }
        CHECK(TIFFWriteScanline(tsl, row, r, 0) == 1);
        CHECK(TIFFCurrentRow(tsl) == r + 1U);
    }
    CHECK(TIFFWriteDirectory(tsl) == 1);
    TIFFClose(tsl);

    TIFF *tsl_r = open_mem_client("scanline_r.tif", "r", &mb_sl, NULL);
    CHECK(tsl_r != NULL);
    for (uint32_t r = 0; r < 4U; r++) {
        uint8_t row[6] = {0};
        CHECK(TIFFReadScanline(tsl_r, row, r, 0) == 1);
        CHECK(row[0] == (uint8_t)(r * 16U) && row[5] == (uint8_t)(r * 16U + 5U));
    }
    TIFFClose(tsl_r);
    mem_buf_free(&mb_sl);

    /* Tiled I/O (TIFFWriteTile/ReadTile/WriteEncodedTile/ReadEncodedTile/RawTile) */
    MemBuf mb_t;
    mem_buf_init(&mb_t);
    TIFF *tt = open_mem_client("tiled.tif", "w", &mb_t, NULL);
    CHECK(tt != NULL);
    uint32_t tw = 0, th = 0;
    TIFFDefaultTileSize(tt, &tw, &th);
    CHECK(tw >= 16U && th >= 16U);
    CHECK(TIFFSetField(tt, TIFFTAG_IMAGEWIDTH, 32U) == 1);
    CHECK(TIFFSetField(tt, TIFFTAG_IMAGELENGTH, 16U) == 1);
    CHECK(TIFFSetField(tt, TIFFTAG_TILEWIDTH, 16U) == 1);
    CHECK(TIFFSetField(tt, TIFFTAG_TILELENGTH, 16U) == 1);
    CHECK(TIFFSetField(tt, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tt, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(tt, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
    CHECK(TIFFSetField(tt, TIFFTAG_COMPRESSION, COMPRESSION_NONE) == 1);
    CHECK(TIFFIsTiled(tt) == 1);
    CHECK(TIFFWriteCheck(tt, 1, "tiled") == 1);
    CHECK(TIFFNumberOfTiles(tt) == 2U);
    CHECK(TIFFTileRowSize(tt) == 16);
    CHECK(TIFFTileRowSize64(tt) == 16ULL);
    CHECK(TIFFTileSize(tt) == 256);
    CHECK(TIFFTileSize64(tt) == 256ULL);
    CHECK(TIFFVTileSize(tt, 4U) == 64);
    CHECK(TIFFVTileSize64(tt, 4U) == 64ULL);
    CHECK(TIFFComputeTile(tt, 16U, 0U, 0U, 0) == 1U);
    CHECK(TIFFCheckTile(tt, 16U, 0U, 0U, 0) == 1);
    CHECK(TIFFCheckTile(tt, 40U, 0U, 0U, 0) == 0);

    uint8_t tile0[256], tile1[256];
    memset(tile0, 0x3A, sizeof(tile0));
    memset(tile1, 0x7C, sizeof(tile1));
    CHECK(TIFFWriteTile(tt, tile0, 0U, 0U, 0U, 0) == 256);
    CHECK(TIFFWriteEncodedTile(tt, 1U, tile1, 256) == 256);
    CHECK(TIFFCurrentTile(tt) == 1U);
    CHECK(TIFFWriteDirectory(tt) == 1);
    TIFFClose(tt);

    TIFF *ttr = open_mem_client("tiled_r.tif", "r", &mb_t, NULL);
    CHECK(ttr != NULL);
    uint8_t got_tile[256] = {0};
    CHECK(TIFFReadTile(ttr, got_tile, 0U, 0U, 0U, 0) == 256);
    CHECK(got_tile[0] == 0x3A && got_tile[255] == 0x3A);
    CHECK(TIFFReadEncodedTile(ttr, 1U, got_tile, -1) == 256);
    CHECK(got_tile[0] == 0x7C && got_tile[255] == 0x7C);
    memset(got_tile, 0, sizeof(got_tile));
    CHECK(TIFFReadRawTile(ttr, 1U, got_tile, -1) == 256);
    CHECK(got_tile[0] == 0x7C);
    TIFFClose(ttr);
    mem_buf_free(&mb_t);

    /* TIFFWriteRawStrip / TIFFWriteRawTile + JPEG YCbCr TIFFIsUpSampled check */
    MemBuf mb_raw;
    mem_buf_init(&mb_raw);
    TIFF *traw = open_mem_client("raw.tif", "w", &mb_raw, NULL);
    CHECK(traw != NULL);
    CHECK(TIFFSetField(traw, TIFFTAG_IMAGEWIDTH, 4U) == 1);
    CHECK(TIFFSetField(traw, TIFFTAG_IMAGELENGTH, 2U) == 1);
    CHECK(TIFFSetField(traw, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(traw, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(traw, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
    uint8_t rdata[8] = {1, 2, 3, 4, 5, 6, 7, 8};
    CHECK(TIFFWriteRawStrip(traw, 0U, rdata, 8) == 8);
    CHECK(TIFFWriteDirectory(traw) == 1);
    TIFFClose(traw);
    mem_buf_free(&mb_raw);

    MemBuf mb_rtile;
    mem_buf_init(&mb_rtile);
    TIFF *trtile = open_mem_client("raw_tile.tif", "w", &mb_rtile, NULL);
    CHECK(trtile != NULL);
    CHECK(TIFFSetField(trtile, TIFFTAG_IMAGEWIDTH, 16U) == 1);
    CHECK(TIFFSetField(trtile, TIFFTAG_IMAGELENGTH, 16U) == 1);
    CHECK(TIFFSetField(trtile, TIFFTAG_TILEWIDTH, 16U) == 1);
    CHECK(TIFFSetField(trtile, TIFFTAG_TILELENGTH, 16U) == 1);
    CHECK(TIFFSetField(trtile, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(trtile, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    uint8_t rt_data[256];
    memset(rt_data, 0x2B, sizeof(rt_data));
    CHECK(TIFFWriteRawTile(trtile, 0U, rt_data, 256) == 256);
    CHECK(TIFFWriteDirectory(trtile) == 1);
    TIFFClose(trtile);
    mem_buf_free(&mb_rtile);
}

/* =========================================================================
 * RGBA interfaces + custom get / put hook chaining
 * ========================================================================= */

typedef int (*RgbaGetFn)(TIFFRGBAImage *, uint32_t *, uint32_t, uint32_t);

static struct {
    RgbaGetFn orig_get;
    tileContigRoutine orig_put_contig;
    tileSeparateRoutine orig_put_separate;
    int get_calls;
    int put_contig_calls;
    int put_separate_calls;
} g_rgba_hooks;

static int my_rgba_get(TIFFRGBAImage *img, uint32_t *raster, uint32_t w, uint32_t h) {
    g_rgba_hooks.get_calls++;
    return g_rgba_hooks.orig_get(img, raster, w, h);
}

static void my_put_contig(TIFFRGBAImage *img, uint32_t *cp, uint32_t x, uint32_t y, uint32_t w,
                          uint32_t h, int32_t fromskew, int32_t toskew, unsigned char *pp) {
    g_rgba_hooks.put_contig_calls++;
    g_rgba_hooks.orig_put_contig(img, cp, x, y, w, h, fromskew, toskew, pp);
}

static void my_put_separate(TIFFRGBAImage *img, uint32_t *cp, uint32_t x, uint32_t y, uint32_t w,
                            uint32_t h, int32_t fromskew, int32_t toskew, unsigned char *r,
                            unsigned char *g, unsigned char *b, unsigned char *a) {
    g_rgba_hooks.put_separate_calls++;
    g_rgba_hooks.orig_put_separate(img, cp, x, y, w, h, fromskew, toskew, r, g, b, a);
}

static void test_rgba_apis_and_hook_chaining(void) {
    /* 1. Contiguous RGB 4x3 image (2 strips: rows 0..2, row 2) */
    MemBuf mb_rgb;
    mem_buf_init(&mb_rgb);
    TIFF *tw = open_mem_client("rgba_rgb.tif", "w", &mb_rgb, NULL);
    CHECK(tw != NULL);
    CHECK(TIFFSetField(tw, TIFFTAG_IMAGEWIDTH, 4U) == 1);
    CHECK(TIFFSetField(tw, TIFFTAG_IMAGELENGTH, 3U) == 1);
    CHECK(TIFFSetField(tw, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tw, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
    CHECK(TIFFSetField(tw, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
    CHECK(TIFFSetField(tw, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(tw, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
    CHECK(TIFFSetField(tw, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
    uint8_t s0[24], s1[12];
    for (int r = 0; r < 2; r++) {
        for (int c = 0; c < 4; c++) {
            int i = (r * 4 + c) * 3;
            s0[i + 0] = (uint8_t)(10 + c * 10 + r);
            s0[i + 1] = (uint8_t)(20 + r);
            s0[i + 2] = (uint8_t)(30 + c);
        }
    }
    for (int c = 0; c < 4; c++) {
        s1[c * 3 + 0] = (uint8_t)(100 + c * 10);
        s1[c * 3 + 1] = 200U;
        s1[c * 3 + 2] = 50U;
    }
    CHECK(TIFFWriteEncodedStrip(tw, 0, s0, sizeof(s0)) == (tmsize_t)sizeof(s0));
    CHECK(TIFFWriteEncodedStrip(tw, 1, s1, sizeof(s1)) == (tmsize_t)sizeof(s1));
    CHECK(TIFFWriteDirectory(tw) == 1);
    TIFFClose(tw);

    TIFF *tr = open_mem_client("rgba_rgb_r.tif", "r", &mb_rgb, NULL);
    CHECK(tr != NULL);
    char emsg[1024] = {0};
    CHECK(TIFFRGBAImageOK(tr, emsg) == 1);

    uint32_t raster[12] = {0};
    /* TIFFReadRGBAImage -> BOTLEFT orientation (row 0 of raster == source row 2) */
    CHECK(TIFFReadRGBAImage(tr, 4U, 3U, raster, 1) == 1);
    CHECK(TIFFGetR(raster[0]) == 100U && TIFFGetG(raster[0]) == 200U &&
          TIFFGetB(raster[0]) == 50U && TIFFGetA(raster[0]) == 255U);

    /* TIFFReadRGBAImageOriented TOPLEFT -> raster[0] == source row 0 */
    CHECK(TIFFReadRGBAImageOriented(tr, 4U, 3U, raster, ORIENTATION_TOPLEFT, 1) == 1);
    CHECK(TIFFGetR(raster[0]) == 10U && TIFFGetG(raster[0]) == 20U &&
          TIFFGetB(raster[0]) == 30U && TIFFGetA(raster[0]) == 255U);

    /* TIFFReadRGBAStrip & TIFFReadRGBAStripExt */
    uint32_t strip_r[8] = {0};
    CHECK(TIFFReadRGBAStrip(tr, 0U, strip_r) == 1);
    CHECK(TIFFGetR(strip_r[4]) == 10U && TIFFGetG(strip_r[4]) == 20U);
    uint32_t strip_last[4] = {0};
    CHECK(TIFFReadRGBAStripExt(tr, 2U, strip_last, 1) == 1);
    CHECK(TIFFGetR(strip_last[0]) == 100U && TIFFGetG(strip_last[0]) == 200U);

    /* TIFFRGBAImageBegin / Get / End with custom get + put.contig chaining */
    memset(&g_rgba_hooks, 0, sizeof(g_rgba_hooks));
    TIFFRGBAImage img;
    memset(&img, 0, sizeof(img));
    CHECK(TIFFRGBAImageBegin(&img, tr, 1, emsg) == 1);
    g_rgba_hooks.orig_get = img.get;
    g_rgba_hooks.orig_put_contig = img.put.contig;
    img.get = my_rgba_get;
    img.put.contig = my_put_contig;
    img.req_orientation = ORIENTATION_TOPLEFT;
    memset(raster, 0, sizeof(raster));
    CHECK(TIFFRGBAImageGet(&img, raster, 4U, 3U) == 1);
    CHECK(g_rgba_hooks.get_calls == 1 && g_rgba_hooks.put_contig_calls >= 2);
    CHECK(TIFFGetR(raster[0]) == 10U && TIFFGetR(raster[8]) == 100U);
    TIFFRGBAImageEnd(&img);
    TIFFClose(tr);
    mem_buf_free(&mb_rgb);

    /* 2. Separate-plane RGB with custom put.separate chaining */
    MemBuf mb_sep;
    mem_buf_init(&mb_sep);
    TIFF *tsep_w = open_mem_client("rgba_sep.tif", "w", &mb_sep, NULL);
    CHECK(tsep_w != NULL);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_IMAGEWIDTH, 2U) == 1);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_IMAGELENGTH, 2U) == 1);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_PLANARCONFIG, PLANARCONFIG_SEPARATE) == 1);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
    CHECK(TIFFSetField(tsep_w, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
    uint8_t pr[4] = {11, 12, 13, 14};
    uint8_t pg[4] = {21, 22, 23, 24};
    uint8_t pb[4] = {31, 32, 33, 34};
    CHECK(TIFFWriteEncodedStrip(tsep_w, 0, pr, 4) == 4);
    CHECK(TIFFWriteEncodedStrip(tsep_w, 1, pg, 4) == 4);
    CHECK(TIFFWriteEncodedStrip(tsep_w, 2, pb, 4) == 4);
    CHECK(TIFFWriteDirectory(tsep_w) == 1);
    TIFFClose(tsep_w);

    TIFF *tsep_r = open_mem_client("rgba_sep_r.tif", "r", &mb_sep, NULL);
    CHECK(tsep_r != NULL);
    memset(&img, 0, sizeof(img));
    CHECK(TIFFRGBAImageBegin(&img, tsep_r, 1, emsg) == 1);
    CHECK(img.isContig == 0);
    g_rgba_hooks.orig_put_separate = img.put.separate;
    img.put.separate = my_put_separate;
    img.req_orientation = ORIENTATION_TOPLEFT;
    uint32_t sep_raster[4] = {0};
    CHECK(TIFFRGBAImageGet(&img, sep_raster, 2U, 2U) == 1);
    CHECK(g_rgba_hooks.put_separate_calls == 1);
    CHECK(TIFFGetR(sep_raster[0]) == 11U && TIFFGetG(sep_raster[0]) == 21U &&
          TIFFGetB(sep_raster[0]) == 31U && TIFFGetA(sep_raster[0]) == 255U);
    TIFFRGBAImageEnd(&img);
    TIFFClose(tsep_r);
    mem_buf_free(&mb_sep);

    /* 3. Tiled RGBA: TIFFReadRGBATile & TIFFReadRGBATileExt */
    MemBuf mb_tr;
    mem_buf_init(&mb_tr);
    TIFF *ttr_w = open_mem_client("rgba_tile.tif", "w", &mb_tr, NULL);
    CHECK(ttr_w != NULL);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_IMAGEWIDTH, 32U) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_IMAGELENGTH, 16U) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_TILEWIDTH, 16U) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_TILELENGTH, 16U) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(ttr_w, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
    uint8_t tile_px[16 * 16 * 3];
    for (size_t i = 0; i < 256; i++) {
        tile_px[i * 3 + 0] = 44U;
        tile_px[i * 3 + 1] = 55U;
        tile_px[i * 3 + 2] = 66U;
    }
    CHECK(TIFFWriteEncodedTile(ttr_w, 0U, tile_px, sizeof(tile_px)) == (tmsize_t)sizeof(tile_px));
    for (size_t i = 0; i < 256; i++) {
        tile_px[i * 3 + 0] = 77U;
        tile_px[i * 3 + 1] = 88U;
        tile_px[i * 3 + 2] = 99U;
    }
    CHECK(TIFFWriteEncodedTile(ttr_w, 1U, tile_px, sizeof(tile_px)) == (tmsize_t)sizeof(tile_px));
    CHECK(TIFFWriteDirectory(ttr_w) == 1);
    TIFFClose(ttr_w);

    TIFF *ttr_r = open_mem_client("rgba_tile_r.tif", "r", &mb_tr, NULL);
    CHECK(ttr_r != NULL);
    uint32_t tile_out[256] = {0};
    CHECK(TIFFReadRGBATile(ttr_r, 0U, 0U, tile_out) == 1);
    CHECK(TIFFGetR(tile_out[0]) == 44U && TIFFGetG(tile_out[0]) == 55U && TIFFGetB(tile_out[0]) == 66U);
    CHECK(TIFFReadRGBATileExt(ttr_r, 16U, 0U, tile_out, 1) == 1);
    CHECK(TIFFGetR(tile_out[0]) == 77U && TIFFGetG(tile_out[0]) == 88U && TIFFGetB(tile_out[0]) == 99U);
    TIFFClose(ttr_r);
    mem_buf_free(&mb_tr);
}

int main(int argc, char **argv) {
    if (argc > 1 && argv[1][0] != '\0') {
        g_work_dir = argv[1];
    } else if (getenv("TEST_WORK_DIR") != NULL) {
        g_work_dir = getenv("TEST_WORK_DIR");
    } else if (getenv("TMPDIR") != NULL) {
        g_work_dir = getenv("TMPDIR");
    } else {
        g_work_dir = "/tmp";
    }

    test_open_close_accessors_flags_and_options();
    test_diagnostics_and_threads();
    test_tags_extender_field_meta_and_chaining();
    test_dirs_subifd_exif_gps_and_cog();
    test_io_codecs_swab_color_and_alloc();
    test_rgba_apis_and_hook_chaining();

    printf("PASS: test_c_api (all dynamic C ABI integration suites passed)\n");
    return 0;
}
