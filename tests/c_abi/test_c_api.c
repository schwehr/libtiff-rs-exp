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
static char g_owned_tmpdir[PATH_MAX] = "";

static void cleanup_owned_work_dir(void) {
    if (g_owned_tmpdir[0] != '\0') {
        /* Best-effort cleanup of temp dir if empty after test unlinks */
        rmdir(g_owned_tmpdir);
        g_owned_tmpdir[0] = '\0';
    }
}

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

static void global_err_noop(const char *module, const char *fmt, va_list ap) {
    (void)module;
    (void)fmt;
    (void)ap;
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
    TIFFSetWriteOffset(tf, 64ULL);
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
    CHECK(TIFFGetStrileOffset(tfd, 0U) >= 64ULL);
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

#define CUSTOM_CHAIN_TAG 65601U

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
    if (g_chain.orig.printdir != NULL) {
        g_chain.orig.printdir(tif, fd, flags);
    }
    if (g_chain.has_custom && fd) {
        fprintf(fd, "  CustomChainTag: %u\n", g_chain.custom_val);
    }
}

static int g_extender_calls = 0;

static void custom_tag_extender(TIFF *tif) {
    static const TIFFFieldInfo extra_fields[] = {
        {CUSTOM_CHAIN_TAG, 1, 1, TIFF_LONG, 0, 0, 0, "CustomChainTag"},
        {65210U, 1, 1, TIFF_LONG, FIELD_CUSTOM, 1, 0, "ExtLong"},
        {65211U, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_BYTE, FIELD_CUSTOM, 1, 1, "ExtBytes"},
        {65212U, TIFF_VARIABLE2, TIFF_VARIABLE2, TIFF_DOUBLE, FIELD_CUSTOM, 1, 1, "ExtDoubles32"},
        {65213U, 1, 1, TIFF_ASCII, FIELD_CUSTOM, 1, 0, "ExtAscii"},
    };
    g_extender_calls++;
    CHECK(TIFFMergeFieldInfo(tif, extra_fields, 5) == 0);
}

static void test_tags_extender_field_meta_and_chaining(void) {
    const char *ver = TIFFGetVersion();
    CHECK(ver != NULL);
    CHECK(strstr(ver, "LIBTIFF, Version 4.7.2") != NULL);
    CHECK(strstr(ver, "Sam Leffler") != NULL);
    CHECK(strstr(ver, "Silicon Graphics") != NULL);
    int ver_nls = 0;
    for (const char *vp = ver; *vp != '\0'; vp++) {
        if (*vp == '\n') {
            ver_nls++;
        }
    }
    CHECK(ver_nls == 2);

    /* TIFFDataWidth across all TIFFDataType enum entries (NOTYPE == 1, invalid 14/15/19 == 0) */
    CHECK(TIFFDataWidth(TIFF_NOTYPE) == 1);
    CHECK(TIFFDataWidth((TIFFDataType)14) == 0);
    CHECK(TIFFDataWidth((TIFFDataType)15) == 0);
    CHECK(TIFFDataWidth((TIFFDataType)19) == 0);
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

    /* TIFFFieldSetGetSize upstream parity for pairs, multi-tables, and IFD8 */
    const TIFFField *f_pn = TIFFFindField(tif, TIFFTAG_PAGENUMBER, TIFF_ANY);
    const TIFFField *f_cm = TIFFFindField(tif, TIFFTAG_COLORMAP, TIFF_ANY);
    const TIFFField *f_tf = TIFFFindField(tif, TIFFTAG_TRANSFERFUNCTION, TIFF_ANY);
    const TIFFField *f_so = TIFFFindField(tif, TIFFTAG_STRIPOFFSETS, TIFF_ANY);
    const TIFFField *f_si = TIFFFindField(tif, TIFFTAG_SUBIFD, TIFF_ANY);
    const TIFFField *f_gp = TIFFFindField(tif, TIFFTAG_GLOBALPARAMETERSIFD, TIFF_ANY);
    CHECK(f_pn != NULL && TIFFFieldSetGetSize(f_pn) == 4);
    CHECK(f_cm != NULL && TIFFFieldSetGetSize(f_cm) == 1);
    CHECK(f_tf != NULL && TIFFFieldSetGetSize(f_tf) == 1);
    CHECK(f_so != NULL && TIFFFieldSetGetSize(f_so) == 1);
    CHECK(f_si != NULL && TIFFFieldSetGetSize(f_si) == 8);
    CHECK(f_gp != NULL && TIFFFieldSetGetSize(f_gp) == 8);

    /* TIFFTagMethods chaining (upstream default printdir == NULL) */
    memset(&g_chain, 0, sizeof(g_chain));
    TIFFTagMethods *tm = TIFFAccessTagMethods(tif);
    CHECK(tm != NULL && tm->vsetfield != NULL && tm->vgetfield != NULL && tm->printdir == NULL);
    g_chain.orig = *tm;
    tm->vsetfield = chain_vset;
    tm->vgetfield = chain_vget;
    tm->printdir = chain_printdir;

    CHECK(TIFFSetField(tif, CUSTOM_CHAIN_TAG, 0xCAFEBABEU) == 1);
    uint32_t chain_got = 0;
    CHECK(TIFFGetField(tif, CUSTOM_CHAIN_TAG, &chain_got) == 1);
    CHECK(chain_got == 0xCAFEBABEU);
    uint32_t chain_def = 0;
    int vget_before_def = g_chain.vget_hits;
    CHECK(TIFFGetFieldDefaulted(tif, CUSTOM_CHAIN_TAG, &chain_def) == 1);
    CHECK(chain_def == 0xCAFEBABEU && g_chain.vget_hits > vget_before_def);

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
    uint16_t got_es_pre_cnt = 0;
    uint16_t *got_es_pre = NULL;
    CHECK(TIFFGetField(tif, TIFFTAG_EXTRASAMPLES, &got_es_pre_cnt, &got_es_pre) == 1 &&
          got_es_pre_cnt == 1 && got_es_pre != NULL && got_es_pre[0] == EXTRASAMPLE_UNASSALPHA);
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

    uint16_t def_resunit = 0, def_orient = 0, def_dt = 99, def_pred = 99;
    CHECK(call_vget_def(tif, TIFFTAG_RESOLUTIONUNIT, &def_resunit) == 1);
    CHECK(def_resunit == RESUNIT_INCH);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_ORIENTATION, &def_orient) == 1);
    CHECK(def_orient == ORIENTATION_TOPLEFT);
    /* PREDICTOR has no meaningful default under COMPRESSION_NONE -> returns 0 and writes 0 */
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_PREDICTOR, &def_pred) == 0 && def_pred == 0);
    /* Temporarily inspect unset DATATYPE default on separate read/minimal check */
    {
        MemBuf mb_dt;
        mem_buf_init(&mb_dt);
        TIFF *tdt = open_mem_client("def_dt.tif", "w", &mb_dt, NULL);
        CHECK(tdt != NULL);
        CHECK(TIFFGetFieldDefaulted(tdt, TIFFTAG_DATATYPE, &def_dt) == 1 && def_dt == 0U);
        TIFFClose(tdt);
        mem_buf_free(&mb_dt);
    }

    uint32_t got_w = 0;
    const char *got_desc = NULL;
    float got_xr = 0.0f, got_yr = 0.0f;
    uint16_t got_pg = 0, got_pgtot = 0;
    uint16_t got_dr0 = 0, got_dr1 = 0;
    uint16_t got_es_cnt = 0;
    uint16_t *got_es = NULL;
    uint16_t *got_tf0 = NULL, *got_tf1 = NULL, *got_tf2 = NULL;
    uint16_t *got_cm0 = NULL, *got_cm1 = NULL, *got_cm2 = NULL;
    const char *got_inks = NULL;
    uint16_t got_ninks = 0;
    uint32_t got_ext_l = 0;
    const char *got_ext_a = NULL;
    uint16_t got_eb_cnt = 0;
    uint8_t *got_eb = NULL;
    uint32_t got_ed_cnt = 0;
    double *got_ed = NULL;
    CHECK(call_vget(tif, TIFFTAG_IMAGEWIDTH, &got_w) == 1 && got_w == 8U);
    CHECK(TIFFGetField(tif, TIFFTAG_XRESOLUTION, &got_xr) == 1 && fabs(got_xr - 150.0f) < 1e-4f);
    CHECK(TIFFGetField(tif, TIFFTAG_YRESOLUTION, &got_yr) == 1 && fabs(got_yr - 300.0f) < 1e-4f);
    CHECK(TIFFGetField(tif, TIFFTAG_PAGENUMBER, &got_pg, &got_pgtot) == 1 && got_pg == 1 &&
          got_pgtot == 3);
    CHECK(TIFFGetField(tif, TIFFTAG_DOTRANGE, &got_dr0, &got_dr1) == 1 && got_dr0 == 0 &&
          got_dr1 == 255);
    /* MATTEING == 1 overwrites EXTRASAMPLES to [EXTRASAMPLE_ASSOCALPHA] (upstream parity) */
    CHECK(TIFFGetField(tif, TIFFTAG_EXTRASAMPLES, &got_es_cnt, &got_es) == 1 && got_es_cnt == 1 &&
          got_es != NULL && got_es[0] == EXTRASAMPLE_ASSOCALPHA);
    CHECK(TIFFGetField(tif, TIFFTAG_TRANSFERFUNCTION, &got_tf0, &got_tf1, &got_tf2) == 1 &&
          got_tf0 != NULL && got_tf1 != NULL && got_tf2 != NULL);
    CHECK(memcmp(got_tf0, tf_r, sizeof(tf_r)) == 0 && memcmp(got_tf1, tf_g, sizeof(tf_g)) == 0 &&
          memcmp(got_tf2, tf_b, sizeof(tf_b)) == 0);
    CHECK(TIFFGetField(tif, TIFFTAG_COLORMAP, &got_cm0, &got_cm1, &got_cm2) == 1 &&
          got_cm0 != NULL && got_cm1 != NULL && got_cm2 != NULL);
    CHECK(memcmp(got_cm0, tf_r, sizeof(tf_r)) == 0 && memcmp(got_cm1, tf_g, sizeof(tf_g)) == 0 &&
          memcmp(got_cm2, tf_b, sizeof(tf_b)) == 0);
    /* INKNAMES get takes single `const char **` (no count out-arg in upstream LibTIFF) */
    CHECK(TIFFGetField(tif, TIFFTAG_INKNAMES, &got_inks) == 1 && got_inks != NULL &&
          memcmp(got_inks, inks, sizeof(inks) - 1U) == 0);
    CHECK(TIFFGetField(tif, TIFFTAG_NUMBEROFINKS, &got_ninks) == 1 && got_ninks == 3);
    CHECK(TIFFGetField(tif, 65210U, &got_ext_l) == 1 && got_ext_l == 424242U);
    CHECK(TIFFGetField(tif, 65213U, &got_ext_a) == 1 && strcmp(got_ext_a, "custom_str") == 0);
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
    const char *std_hit = strstr(pbuf, "Image Width:");
    const char *chain_hit = strstr(pbuf, "CustomChainTag: 3405691582");
    CHECK(std_hit != NULL && chain_hit != NULL && std_hit < chain_hit);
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
    for (int i = 0; i < 32; i++) {
        CHECK(m2[i] == 0x5A);
    }
    m2 = (uint8_t *)_TIFFrealloc(m2, 16);
    CHECK(m2 != NULL);
    for (int i = 0; i < 16; i++) {
        CHECK(m2[i] == 0x5A);
    }
    uint8_t *m_null = (uint8_t *)_TIFFrealloc(NULL, 16);
    CHECK(m_null != NULL);
    m_null[0] = 0x11;
    m_null[15] = 0x22;
    _TIFFfree(m_null);
    _TIFFfree(NULL);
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
    uint8_t f32_orig[4], f32_swab[4];
    memcpy(f32_orig, &f32, 4);
    TIFFSwabFloat(&f32);
    memcpy(f32_swab, &f32, 4);
    for (int i = 0; i < 4; i++) {
        CHECK(f32_swab[i] == f32_orig[3 - i]);
    }
    TIFFSwabFloat(&f32);
    CHECK(f32 == 1.5f);

    double f64 = -42.25;
    uint8_t f64_orig[8], f64_swab[8];
    memcpy(f64_orig, &f64, 8);
    TIFFSwabDouble(&f64);
    memcpy(f64_swab, &f64, 8);
    for (int i = 0; i < 8; i++) {
        CHECK(f64_swab[i] == f64_orig[7 - i]);
    }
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
    uint8_t af32_orig[8], af32_swab[8];
    memcpy(af32_orig, af32, 8);
    TIFFSwabArrayOfFloat(af32, 2);
    memcpy(af32_swab, af32, 8);
    for (int e = 0; e < 2; e++) {
        for (int b = 0; b < 4; b++) {
            CHECK(af32_swab[e * 4 + b] == af32_orig[e * 4 + (3 - b)]);
        }
    }
    TIFFSwabArrayOfFloat(af32, 2);
    CHECK(af32[0] == 1.0f && af32[1] == 2.0f);

    double af64[2] = {3.0, 4.0};
    uint8_t af64_orig[16], af64_swab[16];
    memcpy(af64_orig, af64, 16);
    TIFFSwabArrayOfDouble(af64, 2);
    memcpy(af64_swab, af64, 16);
    for (int e = 0; e < 2; e++) {
        for (int b = 0; b < 8; b++) {
            CHECK(af64_swab[e * 8 + b] == af64_orig[e * 8 + (7 - b)]);
        }
    }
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
    CHECK(lx > 50.0f && lx < 65.0f && ly > 48.0f && ly < 60.0f && lz > 42.0f && lz < 55.0f);
    uint32_t lr = 0, lg = 0, lb = 0;
    TIFFXYZToRGB(cielab, lx, ly, lz, &lr, &lg, &lb);
    CHECK(lr >= 200U && lr <= 255U && lg >= 160U && lg <= 220U && lb >= 150U && lb <= 210U);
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
    CHECK(codec_count >= 21);
    CHECK(codecs[0].scheme == COMPRESSION_NONE && strcmp(codecs[0].name, "None") == 0);
    CHECK(codecs[1].scheme == COMPRESSION_LZW && strcmp(codecs[1].name, "LZW") == 0);
    CHECK(codecs[codec_count - 1].scheme == COMPRESSION_LERC &&
          strcmp(codecs[codec_count - 1].name, "LERC") == 0);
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
    CHECK(TIFFGetMaxCompressionRatio(ts) == 1032ULL);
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
    CHECK(TIFFGetMaxCompressionRatio(tt) == 1ULL);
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
    TIFF *traw_r = open_mem_client("raw_r.tif", "r", &mb_raw, NULL);
    CHECK(traw_r != NULL);
    uint8_t rdata_out[8] = {0};
    CHECK(TIFFReadRawStrip(traw_r, 0U, rdata_out, 8) == 8);
    CHECK(memcmp(rdata_out, rdata, 8) == 0);
    TIFFClose(traw_r);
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
    TIFF *trtile_r = open_mem_client("raw_tile_r.tif", "r", &mb_rtile, NULL);
    CHECK(trtile_r != NULL);
    uint8_t rt_out[256] = {0};
    CHECK(TIFFReadRawTile(trtile_r, 0U, rt_out, 256) == 256);
    CHECK(memcmp(rt_out, rt_data, sizeof(rt_data)) == 0);
    TIFFClose(trtile_r);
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

/* =========================================================================
 * Stage 6 / Mini-Wave 6D-1 semantic, security, codec, and RGBA regressions
 * ========================================================================= */

typedef struct {
    TIFFTagMethods parent;
    int calls;
    int vset_depth;
    int vget_depth;
    int max_vset_depth;
    int max_vget_depth;
} ReExtendState;

static ReExtendState g_re_ext;

static int re_ext_vset(TIFF *tif, uint32_t tag, va_list ap) {
    g_re_ext.vset_depth++;
    if (g_re_ext.vset_depth > g_re_ext.max_vset_depth) {
        g_re_ext.max_vset_depth = g_re_ext.vset_depth;
    }
    CHECK(g_re_ext.vset_depth <= 4);
    int r = g_re_ext.parent.vsetfield(tif, tag, ap);
    g_re_ext.vset_depth--;
    return r;
}

static int re_ext_vget(TIFF *tif, uint32_t tag, va_list ap) {
    g_re_ext.vget_depth++;
    if (g_re_ext.vget_depth > g_re_ext.max_vget_depth) {
        g_re_ext.max_vget_depth = g_re_ext.vget_depth;
    }
    CHECK(g_re_ext.vget_depth <= 4);
    int r = g_re_ext.parent.vgetfield(tif, tag, ap);
    g_re_ext.vget_depth--;
    return r;
}

static void re_ext_proc(TIFF *tif) {
    g_re_ext.calls++;
    TIFFTagMethods *tm = TIFFAccessTagMethods(tif);
    CHECK(tm != NULL);
    /* Re-extender must see default methods each directory, never itself */
    CHECK(tm->vsetfield != re_ext_vset && tm->vgetfield != re_ext_vget);
    g_re_ext.parent = *tm;
    tm->vsetfield = re_ext_vset;
    tm->vgetfield = re_ext_vget;
}

static void long8_extender(TIFF *tif) {
    static const TIFFFieldInfo fi[] = {
        {65214U, 1, 1, TIFF_LONG8, FIELD_CUSTOM, 1, 0, "ExtLong8"},
    };
    CHECK(TIFFMergeFieldInfo(tif, fi, 1) == 0);
}

static void init_contig_gray_or_rgb(TIFF *tif, uint32_t w, uint32_t h, uint16_t bps,
                                    uint16_t spp, uint16_t photo, uint16_t comp, uint32_t rps) {
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, w) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, h) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, bps) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, spp) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, photo) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_COMPRESSION, comp) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, rps) == 1);
}

static void test_security_and_tag_semantics_regressions(void) {
    /* 1. Grayscale 1-arg TIFFTAG_TRANSFERFUNCTION (must NOT touch caller stack past 1st pointer) */
    {
        MemBuf mb_tf;
        mem_buf_init(&mb_tf);
        TIFF *t = open_mem_client("gray_tf.tif", "w", &mb_tf, NULL);
        CHECK(t != NULL);
        CHECK(TIFFSetField(t, TIFFTAG_IMAGEWIDTH, 4U) == 1);
        CHECK(TIFFSetField(t, TIFFTAG_IMAGELENGTH, 2U) == 1);
        CHECK(TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        uint16_t tf_in[256];
        for (int i = 0; i < 256; i++) {
            tf_in[i] = (uint16_t)(i * 257);
        }
        CHECK(TIFFSetField(t, TIFFTAG_TRANSFERFUNCTION, tf_in) == 1);
        struct {
            uint64_t pre_sentinel;
            uint16_t *tf0;
            uint64_t post_sentinel_a;
            uint64_t post_sentinel_b;
        } tf_guard = {0x1122334455667788ULL, NULL, 0x99AABBCCDDEEFF00ULL, 0x0F1E2D3C4B5A6978ULL};
        CHECK(TIFFGetField(t, TIFFTAG_TRANSFERFUNCTION, &tf_guard.tf0) == 1);
        CHECK(tf_guard.pre_sentinel == 0x1122334455667788ULL);
        CHECK(tf_guard.post_sentinel_a == 0x99AABBCCDDEEFF00ULL);
        CHECK(tf_guard.post_sentinel_b == 0x0F1E2D3C4B5A6978ULL);
        CHECK(tf_guard.tf0 != NULL && memcmp(tf_guard.tf0, tf_in, sizeof(tf_in)) == 0);
        TIFFClose(t);

        /* Also verify gray+alpha (spp=2, extra=1) uses 1-arg TRANSFERFUNCTION */
        TIFF *tga = open_mem_client("gray_alpha_tf.tif", "w", &mb_tf, NULL);
        CHECK(tga != NULL);
        CHECK(TIFFSetField(tga, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(tga, TIFFTAG_SAMPLESPERPIXEL, 2) == 1);
        uint16_t ex = EXTRASAMPLE_ASSOCALPHA;
        CHECK(TIFFSetField(tga, TIFFTAG_EXTRASAMPLES, 1, &ex) == 1);
        CHECK(TIFFSetField(tga, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(tga, TIFFTAG_TRANSFERFUNCTION, tf_in) == 1);
        tf_guard.tf0 = NULL;
        CHECK(TIFFGetField(tga, TIFFTAG_TRANSFERFUNCTION, &tf_guard.tf0) == 1);
        CHECK(tf_guard.post_sentinel_a == 0x99AABBCCDDEEFF00ULL);
        CHECK(tf_guard.tf0 != NULL && memcmp(tf_guard.tf0, tf_in, sizeof(tf_in)) == 0);
        TIFFClose(tga);
        mem_buf_free(&mb_tf);
    }

    /* 2. PERSAMPLE close/handle-reuse isolation + TIFFGetField(TIFFTAG_PERSAMPLE) == 0 */
    {
        MemBuf mb_ps;
        mem_buf_init(&mb_ps);
        TIFF *t1 = open_mem_client("ps1.tif", "w", &mb_ps, NULL);
        CHECK(t1 != NULL);
        CHECK(TIFFSetField(t1, TIFFTAG_PERSAMPLE, PERSAMPLE_MULTI) == 1);
        uint16_t ps_val = 77;
        CHECK(TIFFGetField(t1, TIFFTAG_PERSAMPLE, &ps_val) == 0);
        TIFFClose(t1);

        TIFF *t2 = open_mem_client("ps2.tif", "w", &mb_ps, NULL);
        CHECK(t2 != NULL);
        CHECK(TIFFSetField(t2, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
        /* Must start at PERSAMPLE_MERGED cleanly even if t2 reuses allocator address of t1 */
        CHECK(TIFFSetField(t2, TIFFTAG_SMINSAMPLEVALUE, 1.25) == 1);
        double got_min = 0.0;
        CHECK(TIFFGetField(t2, TIFFTAG_SMINSAMPLEVALUE, &got_min) == 1 && fabs(got_min - 1.25) < 1e-9);
        TIFFClose(t2);
        mem_buf_free(&mb_ps);
    }

    /* 3. TIFFReadFromUserBuffer with overlapping inbuf == outbuf & partial overlap */
    {
        MemBuf mb_ub;
        mem_buf_init(&mb_ub);
        TIFF *tw = open_mem_client("ubuf.tif", "w", &mb_ub, NULL);
        CHECK(tw != NULL);
        init_contig_gray_or_rgb(tw, 8U, 4U, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_ADOBE_DEFLATE, 4U);
        uint8_t src_px[8 * 4 * 3];
        for (size_t i = 0; i < sizeof(src_px); i++) {
            src_px[i] = (uint8_t)((i * 11U + 5U) & 0xFFU);
        }
        CHECK(TIFFWriteEncodedStrip(tw, 0U, src_px, (tmsize_t)sizeof(src_px)) ==
              (tmsize_t)sizeof(src_px));
        CHECK(TIFFWriteDirectory(tw) == 1);
        TIFFClose(tw);

        TIFF *tr = open_mem_client("ubuf_r.tif", "r", &mb_ub, NULL);
        CHECK(tr != NULL);
        tmsize_t rsz = TIFFRawStripSize(tr, 0U);
        CHECK(rsz > 0 && (size_t)rsz < 256);
        uint8_t shared[256];
        memset(shared, 0, sizeof(shared));
        CHECK(TIFFReadRawStrip(tr, 0U, shared, rsz) == rsz);
        CHECK(TIFFReadFromUserBuffer(tr, 0U, shared, rsz, shared, (tmsize_t)sizeof(src_px)) == 1);
        CHECK(memcmp(shared, src_px, sizeof(src_px)) == 0);

        /* Also test partial overlap: outbuf shifted inside shared buffer */
        memset(shared, 0, sizeof(shared));
        CHECK(TIFFReadRawStrip(tr, 0U, shared, rsz) == rsz);
        CHECK(TIFFReadFromUserBuffer(tr, 0U, shared, rsz, shared + 8, (tmsize_t)sizeof(src_px)) == 1);
        CHECK(memcmp(shared + 8, src_px, sizeof(src_px)) == 0);
        TIFFClose(tr);
        mem_buf_free(&mb_ub);
    }

    /* 4. TIFFWriteEncodedTile(cc==0 -> -1 no OOB; cc<tile_size -> zero-pad) & WriteEncodedStrip edge cases */
    {
        MemBuf mb_edge;
        mem_buf_init(&mb_edge);
        TIFF *tw_t = open_mem_client("tile_edge.tif", "w", &mb_edge, NULL);
        CHECK(tw_t != NULL);
        CHECK(TIFFSetField(tw_t, TIFFTAG_IMAGEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_IMAGELENGTH, 16U) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_TILEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_TILELENGTH, 16U) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_COMPRESSION, COMPRESSION_NONE) == 1);
        uint8_t one_byte = 0xAA;
        CHECK(TIFFWriteEncodedTile(tw_t, 0U, &one_byte, 0) == -1);
        uint8_t short_tile[100];
        for (size_t i = 0; i < sizeof(short_tile); i++) {
            short_tile[i] = (uint8_t)(i + 1U);
        }
        CHECK(TIFFWriteEncodedTile(tw_t, 0U, short_tile, (tmsize_t)sizeof(short_tile)) == 100);
        CHECK(TIFFWriteDirectory(tw_t) == 1);
        TIFFClose(tw_t);

        TIFF *tr_t = open_mem_client("tile_edge_r.tif", "r", &mb_edge, NULL);
        CHECK(tr_t != NULL);
        uint8_t full_tile[256];
        memset(full_tile, 0xFF, sizeof(full_tile));
        CHECK(TIFFReadEncodedTile(tr_t, 0U, full_tile, 256) == 256);
        CHECK(memcmp(full_tile, short_tile, 100) == 0);
        for (size_t i = 100; i < 256; i++) {
            CHECK(full_tile[i] == 0x00U);
        }
        TIFFClose(tr_t);
        mem_buf_free(&mb_edge);

        /* Short last strip accepting TIFFStripSize() + YCbCr subsampled last strip + arbitrary cc */
        MemBuf mb_st;
        mem_buf_init(&mb_st);
        TIFF *tw_s = open_mem_client("strip_short.tif", "w", &mb_st, NULL);
        CHECK(tw_s != NULL);
        init_contig_gray_or_rgb(tw_s, 4U, 5U, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_NONE, 3U);
        tmsize_t ssz = TIFFStripSize(tw_s);
        CHECK(ssz == 36);
        uint8_t sbuf[36];
        for (int i = 0; i < 36; i++) {
            sbuf[i] = (uint8_t)(i + 10);
        }
        CHECK(TIFFWriteEncodedStrip(tw_s, 0U, sbuf, ssz) == ssz);
        CHECK(TIFFWriteEncodedStrip(tw_s, 1U, sbuf, ssz) == ssz);
        CHECK(TIFFWriteDirectory(tw_s) == 1);
        TIFFClose(tw_s);
        mem_buf_free(&mb_st);

        MemBuf mb_ycb;
        mem_buf_init(&mb_ycb);
        TIFF *tw_y = open_mem_client("strip_ycbcr_short.tif", "w", &mb_ycb, NULL);
        CHECK(tw_y != NULL);
        init_contig_gray_or_rgb(tw_y, 16U, 5U, 8, 3, PHOTOMETRIC_YCBCR, COMPRESSION_NONE, 4U);
        CHECK(TIFFSetField(tw_y, TIFFTAG_YCBCRSUBSAMPLING, 2, 2) == 1);
        tmsize_t ysz = TIFFStripSize(tw_y);
        CHECK(ysz == 96);
        uint8_t ybuf[96];
        memset(ybuf, 0x80, sizeof(ybuf));
        CHECK(TIFFWriteEncodedStrip(tw_y, 0U, ybuf, ysz) == ysz);
        CHECK(TIFFWriteEncodedStrip(tw_y, 1U, ybuf, ysz) == ysz);
        CHECK(TIFFWriteDirectory(tw_y) == 1);
        TIFFClose(tw_y);
        mem_buf_free(&mb_ycb);

        MemBuf mb_cc;
        mem_buf_init(&mb_cc);
        TIFF *tw_cc = open_mem_client("strip_arb_cc.tif", "w", &mb_cc, NULL);
        CHECK(tw_cc != NULL);
        init_contig_gray_or_rgb(tw_cc, 16U, 8U, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 4U);
        uint8_t arb[50];
        memset(arb, 0x55, sizeof(arb));
        CHECK(TIFFWriteEncodedStrip(tw_cc, 0U, arb, 5) == 5);
        CHECK(TIFFWriteEncodedStrip(tw_cc, 1U, arb, 50) == 50);
        CHECK(TIFFWriteDirectory(tw_cc) == 1);
        TIFFClose(tw_cc);
        mem_buf_free(&mb_cc);
    }

    /* 5. Multi-directory TIFFAccessTagMethods re-extender chaining (zero infinite recursion) */
    {
        memset(&g_re_ext, 0, sizeof(g_re_ext));
        TIFFExtendProc prev = TIFFSetTagExtender(re_ext_proc);
        MemBuf mb_re;
        mem_buf_init(&mb_re);
        TIFF *tw = open_mem_client("re_ext.tif", "w", &mb_re, NULL);
        CHECK(tw != NULL);
        for (int dir = 0; dir < 2; dir++) {
            init_contig_gray_or_rgb(tw, 2U, 2U, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2U);
            uint8_t px[4] = {(uint8_t)(dir + 1), 2, 3, 4};
            CHECK(TIFFWriteEncodedStrip(tw, 0U, px, 4) == 4);
            CHECK(TIFFWriteDirectory(tw) == 1);
        }
        TIFFClose(tw);

        TIFF *tr = open_mem_client("re_ext_r.tif", "r", &mb_re, NULL);
        CHECK(tr != NULL);
        uint32_t w0 = 0, w1 = 0;
        CHECK(TIFFGetField(tr, TIFFTAG_IMAGEWIDTH, &w0) == 1 && w0 == 2U);
        CHECK(TIFFReadDirectory(tr) == 1);
        CHECK(TIFFGetField(tr, TIFFTAG_IMAGEWIDTH, &w1) == 1 && w1 == 2U);
        CHECK(g_re_ext.calls >= 4);
        CHECK(g_re_ext.max_vset_depth == 1 && g_re_ext.max_vget_depth == 1);
        TIFFClose(tr);
        mem_buf_free(&mb_re);
        (void)TIFFSetTagExtender(prev);
    }

    /* 6. Per-tag arena pointer stability + strile cached pointer stability + tag rejections & semantics */
    {
        MemBuf mb_sem;
        mem_buf_init(&mb_sem);
        TIFF *t = open_mem_client("sem.tif", "w", &mb_sem, NULL);
        CHECK(t != NULL);
        CHECK(TIFFSetField(t, TIFFTAG_IMAGEDESCRIPTION, "stable_desc") == 1);
        CHECK(TIFFSetField(t, TIFFTAG_ARTIST, "stable_artist") == 1);
        const char *live_desc = NULL, *live_artist = NULL;
        CHECK(TIFFGetField(t, TIFFTAG_IMAGEDESCRIPTION, &live_desc) == 1);
        CHECK(TIFFGetField(t, TIFFTAG_ARTIST, &live_artist) == 1);
        CHECK(TIFFSetField(t, TIFFTAG_SOFTWARE, "unrelated_software") == 1);
        CHECK(TIFFUnsetField(t, TIFFTAG_ARTIST) == 1);
        CHECK(strcmp(live_desc, "stable_desc") == 0);
        (void)live_artist;

        /* Known-but-unset returns 1; unknown tag returns 0 */
        CHECK(TIFFUnsetField(t, TIFFTAG_COPYRIGHT) == 1);
        CHECK(TIFFUnsetField(t, 64999U) == 0);

        /* Short DateTime preserved cleanly */
        CHECK(TIFFSetField(t, TIFFTAG_DATETIME, "2026") == 1);

        /* Bad tag scalar / enum / array rejections (F4 upstream badvalue parity) */
        CHECK(TIFFSetField(t, TIFFTAG_ORIENTATION, 0) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_ORIENTATION, 99) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_FILLORDER, 3) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 0) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_PLANARCONFIG, 99) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_RESOLUTIONUNIT, 9) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_SAMPLEFORMAT, 7) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_TILEWIDTH, 15U) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_TILEDEPTH, 0U) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, 0U) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_XRESOLUTION, -1.0) == 0);
        {
            uint16_t too_many_es[4] = {EXTRASAMPLE_UNSPECIFIED, EXTRASAMPLE_UNSPECIFIED,
                                       EXTRASAMPLE_UNSPECIFIED, EXTRASAMPLE_UNSPECIFIED};
            CHECK(TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
            CHECK(TIFFSetField(t, TIFFTAG_EXTRASAMPLES, 4, too_many_es) == 0);
        }

        /* OkToChangeTag rejection after writing begins */
        init_contig_gray_or_rgb(t, 4U, 2U, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1U);
        uint8_t s0[4] = {1, 2, 3, 4};
        CHECK(TIFFWriteEncodedStrip(t, 0U, s0, 4) == 4);
        CHECK(TIFFSetField(t, TIFFTAG_IMAGEWIDTH, 8U) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 16) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 3) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 0);
        CHECK(TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 0);
        CHECK(TIFFWriteEncodedStrip(t, 1U, s0, 4) == 4);
        CHECK(TIFFWriteDirectory(t) == 1);
        TIFFClose(t);

        /* Stripped open in "r": cached STRIPOFFSETS/STRIPBYTECOUNTS stability, read-only dirs, DateTime */
        TIFF *r = open_mem_client("sem_r.tif", "r", &mb_sem, NULL);
        CHECK(r != NULL);
        const char *got_dt = NULL;
        CHECK(TIFFGetField(r, TIFFTAG_DATETIME, &got_dt) == 1 && strcmp(got_dt, "2026") == 0);
        uint64_t *off_a = NULL, *off_b = NULL, *cnt_a = NULL, *cnt_b = NULL;
        CHECK(TIFFGetField(r, TIFFTAG_STRIPOFFSETS, &off_a) == 1 && off_a != NULL);
        CHECK(TIFFGetField(r, TIFFTAG_STRIPOFFSETS, &off_b) == 1 && off_a == off_b);
        CHECK(TIFFGetField(r, TIFFTAG_STRIPBYTECOUNTS, &cnt_a) == 1 && cnt_a != NULL);
        CHECK(TIFFGetField(r, TIFFTAG_STRIPBYTECOUNTS, &cnt_b) == 1 && cnt_a == cnt_b);
        /* Reading mode WriteDirectory / CheckpointDirectory == 1 (upstream parity) */
        CHECK(TIFFWriteDirectory(r) == 1);
        CHECK(TIFFCheckpointDirectory(r) == 1);
        TIFFClose(r);
        mem_buf_free(&mb_sem);

        /* Tiled "rO" cached TILEOFFSETS / TILEBYTECOUNTS pointer stability */
        MemBuf mb_ro;
        mem_buf_init(&mb_ro);
        TIFF *tw_to = open_mem_client("tile_ro_w.tif", "w", &mb_ro, NULL);
        CHECK(tw_to != NULL);
        CHECK(TIFFSetField(tw_to, TIFFTAG_IMAGEWIDTH, 32U) == 1);
        CHECK(TIFFSetField(tw_to, TIFFTAG_IMAGELENGTH, 16U) == 1);
        CHECK(TIFFSetField(tw_to, TIFFTAG_TILEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(tw_to, TIFFTAG_TILELENGTH, 16U) == 1);
        CHECK(TIFFSetField(tw_to, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(tw_to, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        uint8_t tile_z[256];
        memset(tile_z, 0x11, sizeof(tile_z));
        CHECK(TIFFWriteEncodedTile(tw_to, 0U, tile_z, 256) == 256);
        CHECK(TIFFWriteEncodedTile(tw_to, 1U, tile_z, 256) == 256);
        CHECK(TIFFWriteDirectory(tw_to) == 1);
        TIFFClose(tw_to);

        TIFF *tr_ro = open_mem_client("tile_ro_r.tif", "rO", &mb_ro, NULL);
        CHECK(tr_ro != NULL);
        uint64_t *to_a = NULL, *to_b = NULL, *tc_a = NULL, *tc_b = NULL;
        CHECK(TIFFGetField(tr_ro, TIFFTAG_TILEOFFSETS, &to_a) == 1 && to_a != NULL);
        CHECK(TIFFGetField(tr_ro, TIFFTAG_TILEOFFSETS, &to_b) == 1 && to_a == to_b);
        CHECK(TIFFGetField(tr_ro, TIFFTAG_TILEBYTECOUNTS, &tc_a) == 1 && tc_a != NULL);
        CHECK(TIFFGetField(tr_ro, TIFFTAG_TILEBYTECOUNTS, &tc_b) == 1 && tc_a == tc_b);
        TIFFClose(tr_ro);
        mem_buf_free(&mb_ro);

        /* Contiguous ImageLength growth on WriteScanline & WriteRawStrip; SEPARATE rejects */
        MemBuf mb_grow;
        mem_buf_init(&mb_grow);
        TIFF *tg = open_mem_client("grow_sl.tif", "w", &mb_grow, NULL);
        CHECK(tg != NULL);
        CHECK(TIFFSetField(tg, TIFFTAG_IMAGEWIDTH, 4U) == 1);
        CHECK(TIFFSetField(tg, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(tg, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(tg, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(tg, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
        CHECK(TIFFSetField(tg, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
        uint8_t row4[4] = {10, 20, 30, 40};
        CHECK(TIFFWriteScanline(tg, row4, 0U, 0) == 1);
        CHECK(TIFFWriteScanline(tg, row4, 3U, 0) == 1);
        uint32_t grown_h = 0;
        CHECK(TIFFGetField(tg, TIFFTAG_IMAGELENGTH, &grown_h) == 1 && grown_h == 4U);
        uint8_t extra_strip[8] = {1, 2, 3, 4, 5, 6, 7, 8};
        CHECK(TIFFWriteRawStrip(tg, 2U, extra_strip, 8) == 8);
        CHECK(TIFFWriteDirectory(tg) == 1);
        TIFFClose(tg);
        mem_buf_free(&mb_grow);

        MemBuf mb_sep_rej;
        mem_buf_init(&mb_sep_rej);
        TIFF *tsr = open_mem_client("sep_rej.tif", "w", &mb_sep_rej, NULL);
        CHECK(tsr != NULL);
        CHECK(TIFFSetField(tsr, TIFFTAG_IMAGEWIDTH, 4U) == 1);
        CHECK(TIFFSetField(tsr, TIFFTAG_IMAGELENGTH, 2U) == 1);
        CHECK(TIFFSetField(tsr, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(tsr, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
        CHECK(TIFFSetField(tsr, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
        CHECK(TIFFSetField(tsr, TIFFTAG_PLANARCONFIG, PLANARCONFIG_SEPARATE) == 1);
        CHECK(TIFFSetField(tsr, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
        CHECK(TIFFWriteScanline(tsr, row4, 5U, 0) == -1);
        TIFFClose(tsr);
        mem_buf_free(&mb_sep_rej);

        /* ClassicTIFF LONG8 custom tag downgrade to TIFF_LONG */
        MemBuf mb_l8;
        mem_buf_init(&mb_l8);
        TIFFExtendProc prev_l8 = TIFFSetTagExtender(long8_extender);
        TIFF *tw8 = open_mem_client("classic_long8.tif", "w", &mb_l8, NULL);
        CHECK(tw8 != NULL);
        init_contig_gray_or_rgb(tw8, 2U, 2U, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2U);
        uint64_t l8_val = 1048576ULL;
        CHECK(TIFFSetField(tw8, 65214U, l8_val) == 1);
        uint8_t px4[4] = {1, 2, 3, 4};
        CHECK(TIFFWriteEncodedStrip(tw8, 0U, px4, 4) == 4);
        CHECK(TIFFWriteDirectory(tw8) == 1);
        TIFFClose(tw8);
        (void)TIFFSetTagExtender(prev_l8);

        TIFF *tr8 = open_mem_client("classic_long8_r.tif", "r", &mb_l8, NULL);
        CHECK(tr8 != NULL);
        const TIFFField *f_down = TIFFFindField(tr8, 65214U, TIFF_ANY);
        CHECK(f_down != NULL && TIFFFieldDataType(f_down) == TIFF_LONG &&
              TIFFFieldIsAnonymous(f_down) == 1);
        if (TIFFFieldPassCount(f_down)) {
            uint32_t *ptr = NULL;
            if (TIFFFieldSetGetCountSize(f_down) == 4) {
                uint32_t cnt32 = 0;
                CHECK(TIFFGetField(tr8, 65214U, &cnt32, &ptr) == 1 && cnt32 == 1U &&
                      ptr != NULL && ptr[0] == 1048576U);
            } else {
                uint16_t cnt16 = 0;
                CHECK(TIFFGetField(tr8, 65214U, &cnt16, &ptr) == 1 && cnt16 == 1U &&
                      ptr != NULL && ptr[0] == 1048576U);
            }
        } else {
            uint32_t got32 = 0;
            CHECK(TIFFGetField(tr8, 65214U, &got32) == 1 && got32 == 1048576U);
        }
        TIFFClose(tr8);
        mem_buf_free(&mb_l8);
    }

    /* 7. Geometry edge cases: Tile* on stripped image + YCbCr subsampled TileSize & StripSize */
    {
        MemBuf mb_g;
        mem_buf_init(&mb_g);
        TIFF *ts = open_mem_client("geom_stripped.tif", "w", &mb_g, NULL);
        CHECK(ts != NULL);
        init_contig_gray_or_rgb(ts, 16U, 10U, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_NONE, 4U);
        CHECK(TIFFTileSize(ts) == 192);
        CHECK(TIFFNumberOfTiles(ts) == 3U);
        CHECK(TIFFTileRowSize(ts) == 48);
        TIFFClose(ts);

        const uint16_t subs[4][2] = {{2, 1}, {2, 2}, {4, 1}, {4, 2}};
        const tmsize_t exp_tile_sz[4] = {512, 384, 384, 320};
        for (int i = 0; i < 4; i++) {
            TIFF *tyt = open_mem_client("geom_yt.tif", "w", &mb_g, NULL);
            CHECK(tyt != NULL);
            CHECK(TIFFSetField(tyt, TIFFTAG_IMAGEWIDTH, 16U) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_IMAGELENGTH, 16U) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_TILEWIDTH, 16U) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_TILELENGTH, 16U) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_BITSPERSAMPLE, 8) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_YCBCR) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(tyt, TIFFTAG_YCBCRSUBSAMPLING, subs[i][0], subs[i][1]) == 1);
            CHECK(TIFFTileSize(tyt) == exp_tile_sz[i]);
            TIFFClose(tyt);
        }

        TIFF *tys4 = open_mem_client("geom_ys4.tif", "w", &mb_g, NULL);
        CHECK(tys4 != NULL);
        init_contig_gray_or_rgb(tys4, 16U, 16U, 8, 3, PHOTOMETRIC_YCBCR, COMPRESSION_NONE, 5U);
        CHECK(TIFFSetField(tys4, TIFFTAG_YCBCRSUBSAMPLING, 4, 4) == 1);
        CHECK(TIFFStripSize(tys4) == 144);
        CHECK(TIFFSetField(tys4, TIFFTAG_YCBCRSUBSAMPLING, 1, 4) == 1);
        CHECK(TIFFStripSize(tys4) == 192);
        TIFFClose(tys4);
        mem_buf_free(&mb_g);
    }

    /* 8. Format-string safety, ExtR errors, checked-math overflow, MaxCumulatedMemAlloc OOM, strile OOB */
    {
        DiagCapture err_cap = {0};
        err_cap.stop_return = 1;
        TIFFOpenOptions *opts = TIFFOpenOptionsAlloc();
        CHECK(opts != NULL);
        TIFFOpenOptionsSetErrorHandlerExtR(opts, extr_handler, &err_cap);

        CHECK(TIFFOpenExt("/nonexistent_libtiff_rs_fmt_%s%n%x.tif", "r", opts) == NULL);
        CHECK(err_cap.calls >= 1);
        CHECK(strstr(err_cap.last_msg, "%s%n%x") != NULL);
        CHECK(strstr(err_cap.last_msg, " (os error ") == NULL);

        CHECK(TIFFOpen(NULL, "r") == NULL);
        CHECK(TIFFOpen("", "r") == NULL);

        memset(&err_cap, 0, sizeof(err_cap));
        err_cap.stop_return = 1;
        CHECK(TIFFOpenExt("bad_mode.tif", "z", opts) == NULL);
        CHECK(err_cap.calls >= 1);

        /* TIFFErrorExtR(NULL, ...) dispatches safely to global error handler */
        memset(&g_err_cap, 0, sizeof(g_err_cap));
        TIFFErrorHandler prev_e = TIFFSetErrorHandler(global_err_fn);
        TIFFErrorExtR(NULL, "NullExtR", "msg=%d", 123);
        CHECK(g_err_cap.calls == 1 && strcmp(g_err_cap.last_msg, "msg=123") == 0);
        (void)TIFFSetErrorHandler(prev_e);

        /* Checked-math overflow, MaxSingleMemAlloc, & MaxCumulatedMemAlloc OOM with ExtR */
        MemBuf mb_ov;
        mem_buf_init(&mb_ov);
        memset(&err_cap, 0, sizeof(err_cap));
        err_cap.stop_return = 1;
        TIFFOpenOptionsSetMaxSingleMemAlloc(opts, 512U);
        TIFF *tov = open_mem_client("ov.tif", "w", &mb_ov, opts);
        CHECK(tov != NULL);
        CHECK(_TIFFMultiply32(tov, UINT32_MAX, 2U, "ov32") == 0U);
        CHECK(_TIFFMultiply64(tov, UINT64_MAX, 2ULL, "ov64") == 0ULL);
        CHECK(_TIFFAdd64(tov, UINT64_MAX, 1ULL, "ova64") == 0ULL);
        CHECK(_TIFFCastUInt64ToUInt32(tov, 0x100000000ULL, "ovc32") == 0U);
        CHECK(_TIFFCheckMalloc(tov, (tmsize_t)(INT64_MAX / 2), 16, "ov_alloc") == NULL);
        CHECK(err_cap.calls >= 5);

        void *single_ok = _TIFFCheckMalloc(tov, 256, 1, "single_ok");
        CHECK(single_ok != NULL);
        _TIFFfree(single_ok);
        void *single_oom = _TIFFCheckMalloc(tov, 600, 1, "single_oom");
        CHECK(single_oom == NULL);
        TIFFClose(tov);

        /* MaxCumulatedMemAlloc triggers OOM when decoding/opening a large strip image */
        MemBuf mb_cum;
        mem_buf_init(&mb_cum);
        TIFF *tw_c = open_mem_client("cum_w.tif", "w", &mb_cum, NULL);
        CHECK(tw_c != NULL);
        init_contig_gray_or_rgb(tw_c, 64U, 64U, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 64U);
        uint8_t big_px[64 * 64];
        memset(big_px, 0x33, sizeof(big_px));
        CHECK(TIFFWriteEncodedStrip(tw_c, 0U, big_px, (tmsize_t)sizeof(big_px)) ==
              (tmsize_t)sizeof(big_px));
        CHECK(TIFFWriteDirectory(tw_c) == 1);
        TIFFClose(tw_c);

        memset(&err_cap, 0, sizeof(err_cap));
        err_cap.stop_return = 1;
        TIFFOpenOptionsSetMaxSingleMemAlloc(opts, 0U);
        TIFFOpenOptionsSetMaxCumulatedMemAlloc(opts, 512U);
        TIFF *tr_c = open_mem_client("cum_r.tif", "r", &mb_cum, opts);
        if (tr_c != NULL) {
            uint8_t dec_c[64 * 64];
            CHECK(TIFFReadEncodedStrip(tr_c, 0U, dec_c, (tmsize_t)sizeof(dec_c)) == -1);
            TIFFClose(tr_c);
        }
        CHECK(err_cap.calls >= 1);
        mem_buf_free(&mb_cum);

        /* OOB strile queries return err == 1 */
        MemBuf mb_o;
        mem_buf_init(&mb_o);
        TIFF *to = open_mem_client("strile_oob.tif", "w", &mb_o, NULL);
        CHECK(to != NULL);
        init_contig_gray_or_rgb(to, 2U, 2U, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2U);
        uint8_t px4[4] = {1, 2, 3, 4};
        CHECK(TIFFWriteEncodedStrip(to, 0U, px4, 4) == 4);
        CHECK(TIFFWriteDirectory(to) == 1);
        TIFFClose(to);

        TIFF *tro = open_mem_client("strile_oob_r.tif", "r", &mb_o, NULL);
        CHECK(tro != NULL);
        int err_off = 0, err_cnt = 0;
        CHECK(TIFFGetStrileOffsetWithErr(tro, 999U, &err_off) == 0ULL && err_off == 1);
        CHECK(TIFFGetStrileByteCountWithErr(tro, 999U, &err_cnt) == 0ULL && err_cnt == 1);
        TIFFClose(tro);
        mem_buf_free(&mb_o);
        mem_buf_free(&mb_ov);
        TIFFOpenOptionsFree(opts);
    }

    /* 9. BigTIFF + big-endian ("w8b") complete pixel round-trip */
    {
        MemBuf mb_be8;
        mem_buf_init(&mb_be8);
        TIFF *tw = open_mem_client("be_big.tif", "w8b", &mb_be8, NULL);
        CHECK(tw != NULL);
        CHECK(TIFFIsBigEndian(tw) == 1 && TIFFIsBigTIFF(tw) == 1);
        init_contig_gray_or_rgb(tw, 8U, 4U, 16, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 4U);
        uint16_t px_in[8 * 4];
        for (int i = 0; i < 32; i++) {
            px_in[i] = (uint16_t)(0x1200U + (uint16_t)(i * 17U));
        }
        CHECK(TIFFWriteEncodedStrip(tw, 0U, px_in, (tmsize_t)sizeof(px_in)) ==
              (tmsize_t)sizeof(px_in));
        CHECK(TIFFWriteDirectory(tw) == 1);
        TIFFClose(tw);

        TIFF *tr = open_mem_client("be_big_r.tif", "r", &mb_be8, NULL);
        CHECK(tr != NULL && TIFFIsBigEndian(tr) == 1 && TIFFIsBigTIFF(tr) == 1);
        uint16_t px_out[8 * 4] = {0};
        CHECK(TIFFReadEncodedStrip(tr, 0U, px_out, (tmsize_t)sizeof(px_out)) ==
              (tmsize_t)sizeof(px_out));
        CHECK(memcmp(px_in, px_out, sizeof(px_in)) == 0);
        TIFFClose(tr);
        mem_buf_free(&mb_be8);
    }
}

static void roundtrip_lossless_codec(const char *tag, uint16_t comp, uint32_t w, uint32_t h,
                                     uint16_t bps, uint16_t spp, uint16_t photo, uint16_t pred,
                                     int use_webp_lossless) {
    MemBuf mb;
    mem_buf_init(&mb);
    TIFF *tw = open_mem_client(tag, "w", &mb, NULL);
    CHECK(tw != NULL);
    init_contig_gray_or_rgb(tw, w, h, bps, spp, photo, comp, h);
    if (pred != 0) {
        CHECK(TIFFSetField(tw, TIFFTAG_PREDICTOR, pred) == 1);
    }
    if (use_webp_lossless) {
        CHECK(TIFFSetField(tw, TIFFTAG_WEBP_LOSSLESS, 1) == 1);
    }
    if (bps == 32) {
        CHECK(TIFFSetField(tw, TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_IEEEFP) == 1);
    }
    tmsize_t ssz = TIFFStripSize(tw);
    CHECK(ssz > 0);
    uint8_t *in_buf = (uint8_t *)malloc((size_t)ssz);
    uint8_t *out_buf = (uint8_t *)calloc(1U, (size_t)ssz);
    CHECK(in_buf != NULL && out_buf != NULL);
    if (bps == 32) {
        float *fp = (float *)in_buf;
        size_t n = (size_t)ssz / sizeof(float);
        for (size_t i = 0; i < n; i++) {
            fp[i] = 1.25f * (float)(i + 1U) - 0.5f;
        }
    } else {
        for (tmsize_t i = 0; i < ssz; i++) {
            in_buf[i] = (uint8_t)((i * 19U + 7U) & 0xFFU);
        }
    }
    CHECK(TIFFWriteEncodedStrip(tw, 0U, in_buf, ssz) == ssz);
    CHECK(TIFFWriteDirectory(tw) == 1);
    TIFFClose(tw);

    TIFF *tr = open_mem_client(tag, "r", &mb, NULL);
    CHECK(tr != NULL);
    CHECK(TIFFReadEncodedStrip(tr, 0U, out_buf, ssz) == ssz);
    CHECK(memcmp(in_buf, out_buf, (size_t)ssz) == 0);
    TIFFClose(tr);
    free(in_buf);
    free(out_buf);
    mem_buf_free(&mb);
}

static void test_codec_and_rgba_roundtrips(void) {
    /* 1. Lossless & Predictor C ABI pixel round-trips */
    roundtrip_lossless_codec("zstd.tif", COMPRESSION_ZSTD, 16U, 16U, 8, 3, PHOTOMETRIC_RGB, 0, 0);
    roundtrip_lossless_codec("lzma.tif", COMPRESSION_LZMA, 16U, 16U, 8, 3, PHOTOMETRIC_RGB, 0, 0);
    roundtrip_lossless_codec("webp.tif", COMPRESSION_WEBP, 16U, 16U, 8, 3, PHOTOMETRIC_RGB, 0, 1);
    roundtrip_lossless_codec("lerc.tif", COMPRESSION_LERC, 16U, 16U, 8, 3, PHOTOMETRIC_RGB, 0, 0);
    roundtrip_lossless_codec("packbits.tif", COMPRESSION_PACKBITS, 16U, 16U, 8, 1, PHOTOMETRIC_MINISBLACK, 0, 0);
    roundtrip_lossless_codec("ccitt_g4.tif", COMPRESSION_CCITTFAX4, 16U, 16U, 1, 1, PHOTOMETRIC_MINISWHITE, 0, 0);
    roundtrip_lossless_codec("pred2_8.tif", COMPRESSION_LZW, 16U, 16U, 8, 3, PHOTOMETRIC_RGB, PREDICTOR_HORIZONTAL, 0);
    roundtrip_lossless_codec("pred2_16.tif", COMPRESSION_ADOBE_DEFLATE, 16U, 8U, 16, 3, PHOTOMETRIC_RGB, PREDICTOR_HORIZONTAL, 0);
    roundtrip_lossless_codec("pred3_f32.tif", COMPRESSION_ADOBE_DEFLATE, 8U, 8U, 32, 3, PHOTOMETRIC_RGB, PREDICTOR_FLOATINGPOINT, 0);
    if (TIFFIsCODECConfigured(COMPRESSION_JBIG)) {
        roundtrip_lossless_codec("jbig.tif", COMPRESSION_JBIG, 16U, 16U, 1, 1, PHOTOMETRIC_MINISWHITE, 0, 0);
    }

    /* 2. JPEG YCbCr round-trip + TIFFIsUpSampled state transitions */
    {
        MemBuf mb_jpg;
        mem_buf_init(&mb_jpg);
        TIFF *jw = open_mem_client("jpeg_ycbcr.tif", "w", &mb_jpg, NULL);
        CHECK(jw != NULL);
        init_contig_gray_or_rgb(jw, 16U, 16U, 8, 3, PHOTOMETRIC_YCBCR, COMPRESSION_JPEG, 16U);
        CHECK(TIFFSetField(jw, TIFFTAG_JPEGQUALITY, 95) == 1);
        CHECK(TIFFSetField(jw, TIFFTAG_JPEGCOLORMODE, JPEGCOLORMODE_RGB) == 1);
        CHECK(TIFFIsUpSampled(jw) == 1);
        uint8_t j_in[16 * 16 * 3];
        for (size_t i = 0; i < 256; i++) {
            j_in[i * 3 + 0] = 200U;
            j_in[i * 3 + 1] = 80U;
            j_in[i * 3 + 2] = 40U;
        }
        CHECK(TIFFWriteEncodedStrip(jw, 0U, j_in, (tmsize_t)sizeof(j_in)) == (tmsize_t)sizeof(j_in));
        CHECK(TIFFWriteDirectory(jw) == 1);
        TIFFClose(jw);

        TIFF *jr = open_mem_client("jpeg_ycbcr_r.tif", "r", &mb_jpg, NULL);
        CHECK(jr != NULL);
        uint16_t j_photo = 0;
        CHECK(TIFFGetField(jr, TIFFTAG_PHOTOMETRIC, &j_photo) == 1 && j_photo == PHOTOMETRIC_YCBCR);
        CHECK(TIFFIsUpSampled(jr) == 0);
        CHECK(TIFFSetField(jr, TIFFTAG_JPEGCOLORMODE, JPEGCOLORMODE_RGB) == 1);
        CHECK(TIFFIsUpSampled(jr) == 1);
        uint8_t j_out[16 * 16 * 3] = {0};
        CHECK(TIFFReadEncodedStrip(jr, 0U, j_out, (tmsize_t)sizeof(j_out)) ==
              (tmsize_t)sizeof(j_out));
        CHECK(abs((int)j_out[0] - 200) <= 15 && abs((int)j_out[1] - 80) <= 15 &&
              abs((int)j_out[2] - 40) <= 15);
        TIFFClose(jr);
        mem_buf_free(&mb_jpg);
    }

    /* 3. RGBA edge cases: TIFFRGBAImageOK == 0, Palette, YCbCr, 16-bit, stoponerr=0, subwindow */
    {
        char emsg[1024];

        /* TIFFRGBAImageOK == 0 on unsupported photometric/spp and 64-bit */
        MemBuf mb_bad;
        mem_buf_init(&mb_bad);
        TIFF *tb = open_mem_client("rgba_bad.tif", "w", &mb_bad, NULL);
        CHECK(tb != NULL);
        init_contig_gray_or_rgb(tb, 4U, 4U, 8, 2, PHOTOMETRIC_RGB, COMPRESSION_NONE, 4U);
        emsg[0] = '\0';
        CHECK(TIFFRGBAImageOK(tb, emsg) == 0 && emsg[0] != '\0');
        TIFFClose(tb);
        mem_buf_free(&mb_bad);

        /* Palette RGBA */
        MemBuf mb_pal;
        mem_buf_init(&mb_pal);
        TIFF *tpw = open_mem_client("rgba_pal.tif", "w", &mb_pal, NULL);
        CHECK(tpw != NULL);
        init_contig_gray_or_rgb(tpw, 4U, 4U, 8, 1, PHOTOMETRIC_PALETTE, COMPRESSION_NONE, 4U);
        CHECK(TIFFSetField(tpw, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
        uint16_t cmap_r[256] = {0}, cmap_g[256] = {0}, cmap_b[256] = {0};
        cmap_r[5] = 0x1000U;
        cmap_g[5] = 0x2000U;
        cmap_b[5] = 0x3000U;
        cmap_r[9] = 0xA000U;
        cmap_g[9] = 0xB000U;
        cmap_b[9] = 0xC000U;
        CHECK(TIFFSetField(tpw, TIFFTAG_COLORMAP, cmap_r, cmap_g, cmap_b) == 1);
        uint8_t idx_px[16];
        memset(idx_px, 5, sizeof(idx_px));
        idx_px[15] = 9;
        CHECK(TIFFWriteEncodedStrip(tpw, 0U, idx_px, sizeof(idx_px)) == 16);
        CHECK(TIFFWriteDirectory(tpw) == 1);
        TIFFClose(tpw);

        TIFF *tpr = open_mem_client("rgba_pal_r.tif", "r", &mb_pal, NULL);
        CHECK(tpr != NULL);
        uint32_t pal_raster[16] = {0};
        CHECK(TIFFReadRGBAImageOriented(tpr, 4U, 4U, pal_raster, ORIENTATION_TOPLEFT, 1) == 1);
        CHECK(TIFFGetR(pal_raster[0]) == 0x10U && TIFFGetG(pal_raster[0]) == 0x20U &&
              TIFFGetB(pal_raster[0]) == 0x30U);
        CHECK(TIFFGetR(pal_raster[15]) == 0xA0U && TIFFGetG(pal_raster[15]) == 0xB0U &&
              TIFFGetB(pal_raster[15]) == 0xC0U);
        TIFFClose(tpr);
        mem_buf_free(&mb_pal);

        /* YCbCr RGBA */
        MemBuf mb_yr;
        mem_buf_init(&mb_yr);
        TIFF *tyw = open_mem_client("rgba_ycbcr.tif", "w", &mb_yr, NULL);
        CHECK(tyw != NULL);
        init_contig_gray_or_rgb(tyw, 4U, 4U, 8, 3, PHOTOMETRIC_YCBCR, COMPRESSION_NONE, 4U);
        CHECK(TIFFSetField(tyw, TIFFTAG_YCBCRSUBSAMPLING, 2, 2) == 1);
        CHECK(TIFFSetField(tyw, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
        /* 2x2 blocks -> 2*2 MCUs, each 4*Y + Cb + Cr = 6 bytes => 24 bytes total; neutral bright Y=200, Cb=128, Cr=128 */
        uint8_t ycb_raw[24];
        for (int b = 0; b < 4; b++) {
            ycb_raw[b * 6 + 0] = 200U;
            ycb_raw[b * 6 + 1] = 200U;
            ycb_raw[b * 6 + 2] = 200U;
            ycb_raw[b * 6 + 3] = 200U;
            ycb_raw[b * 6 + 4] = 128U;
            ycb_raw[b * 6 + 5] = 128U;
        }
        CHECK(TIFFWriteEncodedStrip(tyw, 0U, ycb_raw, sizeof(ycb_raw)) == 24);
        CHECK(TIFFWriteDirectory(tyw) == 1);
        TIFFClose(tyw);

        TIFF *tyr = open_mem_client("rgba_ycbcr_r.tif", "r", &mb_yr, NULL);
        CHECK(tyr != NULL);
        uint32_t y_raster[16] = {0};
        CHECK(TIFFReadRGBAImageOriented(tyr, 4U, 4U, y_raster, ORIENTATION_TOPLEFT, 1) == 1);
        CHECK(TIFFGetR(y_raster[0]) >= 180U && TIFFGetG(y_raster[0]) >= 180U &&
              TIFFGetB(y_raster[0]) >= 180U && TIFFGetA(y_raster[0]) == 255U);
        TIFFClose(tyr);
        mem_buf_free(&mb_yr);

        /* 16-bit RGBA + row_offset / col_offset subwindow */
        MemBuf mb_16;
        mem_buf_init(&mb_16);
        TIFF *t16w = open_mem_client("rgba_16.tif", "w", &mb_16, NULL);
        CHECK(t16w != NULL);
        init_contig_gray_or_rgb(t16w, 4U, 4U, 16, 3, PHOTOMETRIC_RGB, COMPRESSION_NONE, 4U);
        CHECK(TIFFSetField(t16w, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
        uint16_t px16[4 * 4 * 3];
        for (size_t i = 0; i < 16; i++) {
            uint16_t marker = (i == 5U) ? 0xE0E0U : 0x1212U;
            px16[i * 3 + 0] = marker;
            px16[i * 3 + 1] = 0x3434U;
            px16[i * 3 + 2] = 0xABABU;
        }
        CHECK(TIFFWriteEncodedStrip(t16w, 0U, px16, (tmsize_t)sizeof(px16)) ==
              (tmsize_t)sizeof(px16));
        CHECK(TIFFWriteDirectory(t16w) == 1);
        TIFFClose(t16w);

        TIFF *t16r = open_mem_client("rgba_16_r.tif", "r", &mb_16, NULL);
        CHECK(t16r != NULL);
        uint32_t r16[16] = {0};
        CHECK(TIFFReadRGBAImageOriented(t16r, 4U, 4U, r16, ORIENTATION_TOPLEFT, 1) == 1);
        CHECK(TIFFGetR(r16[0]) == 0x12U && TIFFGetG(r16[0]) == 0x34U && TIFFGetB(r16[0]) == 0xABU);
        CHECK(TIFFGetR(r16[5]) == 0xE0U);

        /* Subwindow with row_offset=1, col_offset=1 reads pixel (1,1) == index 5 */
        TIFFRGBAImage sub_img;
        memset(&sub_img, 0, sizeof(sub_img));
        CHECK(TIFFRGBAImageBegin(&sub_img, t16r, 1, emsg) == 1);
        sub_img.req_orientation = ORIENTATION_TOPLEFT;
        sub_img.row_offset = 1U;
        sub_img.col_offset = 1U;
        uint32_t sub_out[4] = {0};
        CHECK(TIFFRGBAImageGet(&sub_img, sub_out, 2U, 2U) == 1);
        CHECK(TIFFGetR(sub_out[0]) == 0xE0U && TIFFGetG(sub_out[0]) == 0x34U &&
              TIFFGetB(sub_out[0]) == 0xABU);
        TIFFRGBAImageEnd(&sub_img);
        TIFFClose(t16r);
        mem_buf_free(&mb_16);

        /* stoponerr=0 vs stoponerr=1 on corrupted strip 0 with intact strip 1 */
        MemBuf mb_cor;
        mem_buf_init(&mb_cor);
        TIFF *tcw = open_mem_client("rgba_corrupt.tif", "w", &mb_cor, NULL);
        CHECK(tcw != NULL);
        init_contig_gray_or_rgb(tcw, 4U, 4U, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_ADOBE_DEFLATE, 2U);
        CHECK(TIFFSetField(tcw, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
        uint8_t s_a[4 * 2 * 3], s_b[4 * 2 * 3];
        for (size_t i = 0; i < 8; i++) {
            s_a[i * 3 + 0] = 10U;
            s_a[i * 3 + 1] = 20U;
            s_a[i * 3 + 2] = 30U;
            s_b[i * 3 + 0] = 77U;
            s_b[i * 3 + 1] = 88U;
            s_b[i * 3 + 2] = 99U;
        }
        CHECK(TIFFWriteEncodedStrip(tcw, 0U, s_a, (tmsize_t)sizeof(s_a)) == (tmsize_t)sizeof(s_a));
        CHECK(TIFFWriteEncodedStrip(tcw, 1U, s_b, (tmsize_t)sizeof(s_b)) == (tmsize_t)sizeof(s_b));
        CHECK(TIFFWriteDirectory(tcw) == 1);
        TIFFClose(tcw);

        TIFF *tci = open_mem_client("rgba_corrupt_inspect.tif", "r", &mb_cor, NULL);
        CHECK(tci != NULL);
        uint64_t off0 = TIFFGetStrileOffset(tci, 0U);
        uint64_t cnt0 = TIFFGetStrileByteCount(tci, 0U);
        CHECK(off0 > 0 && cnt0 > 0 && off0 + cnt0 <= mb_cor.len);
        TIFFClose(tci);

        /* Corrupt strip 0 deflate payload while leaving strip 1 intact */
        memset(mb_cor.data + (size_t)off0, 0xFF, (size_t)cnt0);

        TIFFErrorHandler prev_cor_err = TIFFSetErrorHandler(global_err_noop);
        TIFF *tcr = open_mem_client("rgba_corrupt_r.tif", "r", &mb_cor, NULL);
        CHECK(tcr != NULL);
        uint32_t cor_raster[16];
        for (int i = 0; i < 16; i++) {
            cor_raster[i] = 0xDEAD1234U;
        }
        CHECK(TIFFReadRGBAImageOriented(tcr, 4U, 4U, cor_raster, ORIENTATION_TOPLEFT, 1) == 0);
        for (int i = 0; i < 16; i++) {
            cor_raster[i] = 0xDEAD1234U;
        }
        CHECK(TIFFReadRGBAImageOriented(tcr, 4U, 4U, cor_raster, ORIENTATION_TOPLEFT, 0) == 1);
        /* Strip 1 (rows 2..3 -> indices 8..15) must still be decoded */
        CHECK(TIFFGetR(cor_raster[8]) == 77U && TIFFGetG(cor_raster[8]) == 88U &&
              TIFFGetB(cor_raster[8]) == 99U);
        TIFFClose(tcr);
        (void)TIFFSetErrorHandler(prev_cor_err);
        mem_buf_free(&mb_cor);
    }
}

typedef struct {
    const char *name;
    uint16_t comp;
    uint16_t bps;
    uint16_t spp;
    uint16_t photo;
    uint16_t pred;
    uint32_t extra_tag;
    int extra_val;
    int is_lossy;
} PartialTileCodecCase;

static void test_partial_edge_tile_decode(void) {
    static const PartialTileCodecCase cases[] = {
        {"none", COMPRESSION_NONE, 8, 3, PHOTOMETRIC_RGB, 0, 0, 0, 0},
        {"packbits", COMPRESSION_PACKBITS, 8, 3, PHOTOMETRIC_RGB, 0, 0, 0, 0},
        {"lzw", COMPRESSION_LZW, 8, 3, PHOTOMETRIC_RGB, 0, 0, 0, 0},
        {"lzw_p2", COMPRESSION_LZW, 8, 3, PHOTOMETRIC_RGB, PREDICTOR_HORIZONTAL, 0, 0, 0},
        {"adobe_deflate", COMPRESSION_ADOBE_DEFLATE, 8, 3, PHOTOMETRIC_RGB, 0, 0, 0, 0},
        {"deflate", COMPRESSION_DEFLATE, 8, 3, PHOTOMETRIC_RGB, 0, 0, 0, 0},
        {"zstd", COMPRESSION_ZSTD, 8, 3, PHOTOMETRIC_RGB, 0, 0, 0, 0},
        {"lzma", COMPRESSION_LZMA, 8, 3, PHOTOMETRIC_RGB, 0, TIFFTAG_LZMAPRESET, 1, 0},
        {"jpeg", COMPRESSION_JPEG, 8, 3, PHOTOMETRIC_RGB, 0, TIFFTAG_JPEGQUALITY, 95, 1},
        {"lerc", COMPRESSION_LERC, 8, 3, PHOTOMETRIC_RGB, 0, 0, 0, 0},
        {"webp", COMPRESSION_WEBP, 8, 3, PHOTOMETRIC_RGB, 0, TIFFTAG_WEBP_LOSSLESS, 1, 0},
        {"ccitt_g4", COMPRESSION_CCITTFAX4, 1, 1, PHOTOMETRIC_MINISWHITE, 0, 0, 0, 0},
    };
    const uint32_t w = 100U;
    const uint32_t h = 80U;
    const uint32_t tw = 64U;
    const uint32_t tl = 64U;
    const size_t n_cases = sizeof(cases) / sizeof(cases[0]);

    for (size_t ci = 0; ci < n_cases; ci++) {
        const PartialTileCodecCase *tc = &cases[ci];
        MemBuf mb;
        mem_buf_init(&mb);

        TIFF *tw_t = open_mem_client(tc->name, "w", &mb, NULL);
        CHECK(tw_t != NULL);
        CHECK(TIFFSetField(tw_t, TIFFTAG_IMAGEWIDTH, w) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_IMAGELENGTH, h) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_TILEWIDTH, tw) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_TILELENGTH, tl) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_BITSPERSAMPLE, tc->bps) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_SAMPLESPERPIXEL, tc->spp) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_PHOTOMETRIC, tc->photo) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
        CHECK(TIFFSetField(tw_t, TIFFTAG_COMPRESSION, tc->comp) == 1);
        if (tc->pred != 0) {
            CHECK(TIFFSetField(tw_t, TIFFTAG_PREDICTOR, tc->pred) == 1);
        }
        if (tc->extra_tag != 0U) {
            CHECK(TIFFSetField(tw_t, (ttag_t)tc->extra_tag, tc->extra_val) == 1);
        }

        uint32_t ntiles = TIFFNumberOfTiles(tw_t);
        CHECK(ntiles == 4U);
        tmsize_t tsz_s = TIFFTileSize(tw_t);
        tmsize_t row_s = TIFFTileRowSize(tw_t);
        CHECK(tsz_s > 0 && row_s > 0);
        size_t tsz = (size_t)tsz_s;
        size_t row = (size_t)row_s;
        CHECK(tsz == row * 64U);

        uint8_t *tile_in[4];
        for (uint32_t ti = 0; ti < 4U; ti++) {
            tile_in[ti] = (uint8_t *)malloc(tsz);
            CHECK(tile_in[ti] != NULL);
            if (tc->bps == 1) {
                for (size_t i = 0; i < tsz; i++) {
                    size_t r_idx = i / row;
                    size_t b_idx = i % row;
                    tile_in[ti][i] = (uint8_t)(((r_idx / 4U + b_idx + ti) & 1U) ? 0xAAU : 0x55U);
                }
            } else {
                for (uint32_t y = 0; y < tl; y++) {
                    for (uint32_t x = 0; x < tw; x++) {
                        size_t off = ((size_t)y * (size_t)tw + (size_t)x) * 3U;
                        tile_in[ti][off + 0] = (uint8_t)((x * 3U + y * 2U + ti * 13U) & 0xFFU);
                        tile_in[ti][off + 1] = (uint8_t)((x * 2U + y * 3U + ti * 29U) & 0xFFU);
                        tile_in[ti][off + 2] = (uint8_t)(((x + y) * 2U + ti * 41U) & 0xFFU);
                    }
                }
            }
            CHECK(TIFFWriteEncodedTile(tw_t, ti, tile_in[ti], tsz_s) == tsz_s);
        }
        CHECK(TIFFWriteDirectory(tw_t) == 1);
        TIFFClose(tw_t);

        TIFF *tr = open_mem_client(tc->name, "r", &mb, NULL);
        CHECK(tr != NULL);
        CHECK((size_t)TIFFTileSize(tr) == tsz);
        CHECK((size_t)TIFFTileRowSize(tr) == row);

        uint8_t *full_out = (uint8_t *)malloc(tsz);
        uint8_t *sentinel_buf = (uint8_t *)malloc(tsz + 64U);
        CHECK(full_out != NULL && sentinel_buf != NULL);

        /* Test both bottom-edge tiles (ti = 2 at y=64,x=0 and ti = 3 at y=64,x=64) */
        for (uint32_t ti = 2U; ti <= 3U; ti++) {
            memset(full_out, 0, tsz);
            CHECK(TIFFReadEncodedTile(tr, ti, full_out, tsz_s) == tsz_s);
            if (!tc->is_lossy) {
                CHECK(memcmp(full_out, tile_in[ti], tsz) == 0);
            } else {
                for (size_t i = 0; i < row * 16U; i++) {
                    int diff = (int)full_out[i] - (int)tile_in[ti][i];
                    if (diff < 0) diff = -diff;
                    CHECK(diff <= 20);
                }
            }

            const size_t partial_lens[2] = {row * 16U, row * 16U + 5U};
            for (size_t li = 0; li < 2U; li++) {
                size_t out_len = partial_lens[li];
                CHECK(out_len > 0U && out_len < tsz);
                memset(sentinel_buf, 0xAA, tsz + 64U);
                tmsize_t got = TIFFReadEncodedTile(tr, ti, sentinel_buf, (tmsize_t)out_len);
                CHECK(got == (tmsize_t)out_len);
                CHECK(memcmp(sentinel_buf, full_out, out_len) == 0);
                for (size_t k = out_len; k < tsz + 64U; k++) {
                    CHECK(sentinel_buf[k] == 0xAAU);
                }
            }

            /* Passing 0 bytes must fail cleanly without touching sentinel buffer */
            TIFFErrorHandler prev_e = TIFFSetErrorHandler(global_err_noop);
            memset(sentinel_buf, 0xAA, tsz + 64U);
            CHECK(TIFFReadEncodedTile(tr, ti, sentinel_buf, 0) == -1);
            for (size_t k = 0; k < 64U; k++) {
                CHECK(sentinel_buf[k] == 0xAAU);
            }
            (void)TIFFSetErrorHandler(prev_e);
        }

        free(full_out);
        free(sentinel_buf);
        for (uint32_t ti = 0; ti < 4U; ti++) {
            free(tile_in[ti]);
        }
        TIFFClose(tr);
        mem_buf_free(&mb);
    }
}

int main(int argc, char **argv) {
    if (argc > 1 && argv[1][0] != '\0') {
        g_work_dir = argv[1];
    } else if (getenv("TEST_WORK_DIR") != NULL && getenv("TEST_WORK_DIR")[0] != '\0') {
        g_work_dir = getenv("TEST_WORK_DIR");
    } else {
        const char *tmp_base = getenv("TMPDIR");
        if (!tmp_base || tmp_base[0] == '\0') {
            tmp_base = "/tmp";
        }
        int tn = snprintf(g_owned_tmpdir, sizeof(g_owned_tmpdir), "%s/libtiff_c_api_test.XXXXXX",
                          tmp_base);
        CHECK(tn > 0 && (size_t)tn < sizeof(g_owned_tmpdir));
        CHECK(mkdtemp(g_owned_tmpdir) != NULL);
        atexit(cleanup_owned_work_dir);
        g_work_dir = g_owned_tmpdir;
    }

    test_open_close_accessors_flags_and_options();
    test_diagnostics_and_threads();
    test_tags_extender_field_meta_and_chaining();
    test_dirs_subifd_exif_gps_and_cog();
    test_io_codecs_swab_color_and_alloc();
    test_rgba_apis_and_hook_chaining();
    test_security_and_tag_semantics_regressions();
    test_codec_and_rgba_roundtrips();
    test_partial_edge_tile_decode();

    printf("PASS: test_c_api (all dynamic C ABI integration suites passed)\n");
    return 0;
}
