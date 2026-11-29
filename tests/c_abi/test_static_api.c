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

#include <limits.h>
#include <math.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Private ABI symbol exported in libtiff.a / libtiff.so.6 (from c_shim/tiffiop_abi.h) */
extern const TIFFFieldArray *_TIFFGetGpsFields(void);

#define CHECK(cond)                                                                                \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            fprintf(stderr, "CHECK FAILED at %s:%d: %s\n", __FILE__, __LINE__, #cond);             \
            abort();                                                                               \
        }                                                                                          \
    } while (0)

static struct {
    int calls;
    thandle_t last_fd;
    char last_msg[256];
} g_warn_ext;

static void static_warn_ext_handler(thandle_t fd, const char *module, const char *fmt, va_list ap) {
    (void)module;
    g_warn_ext.calls++;
    g_warn_ext.last_fd = fd;
    if (fmt) {
        vsnprintf(g_warn_ext.last_msg, sizeof(g_warn_ext.last_msg), fmt, ap);
    }
}

static void static_warn_noop(const char *module, const char *fmt, va_list ap) {
    (void)module;
    (void)fmt;
    (void)ap;
}

static char g_owned_tmpdir[PATH_MAX] = "";
static char g_owned_file[PATH_MAX] = "";

static void cleanup_static_tmpdir(void) {
    if (g_owned_file[0] != '\0') {
        unlink(g_owned_file);
        g_owned_file[0] = '\0';
    }
    if (g_owned_tmpdir[0] != '\0') {
        rmdir(g_owned_tmpdir);
        g_owned_tmpdir[0] = '\0';
    }
}

int main(int argc, char **argv) {
    const char *work_dir = (argc > 1 && argv[1][0] != '\0') ? argv[1] : getenv("TEST_WORK_DIR");
    if (!work_dir || work_dir[0] == '\0') {
        const char *tmp_base = getenv("TMPDIR");
        if (!tmp_base || tmp_base[0] == '\0') {
            tmp_base = "/tmp";
        }
        int tn = snprintf(g_owned_tmpdir, sizeof(g_owned_tmpdir), "%s/libtiff_static_api_test.XXXXXX",
                          tmp_base);
        CHECK(tn > 0 && (size_t)tn < sizeof(g_owned_tmpdir));
        CHECK(mkdtemp(g_owned_tmpdir) != NULL);
        atexit(cleanup_static_tmpdir);
        work_dir = g_owned_tmpdir;
    }

    /* 1. _TIFFcalloc zero-initialization check */
    uint32_t *zbuf = (uint32_t *)_TIFFcalloc(16, (tmsize_t)sizeof(uint32_t));
    CHECK(zbuf != NULL);
    for (int i = 0; i < 16; i++) {
        CHECK(zbuf[i] == 0U);
        zbuf[i] = (uint32_t)(i + 1);
    }
    _TIFFfree(zbuf);

    /* 2. All 11 LOGLUV_PUBLIC symbols */
    int l10 = LogL10fromY(1.0, SGILOGENCODE_NODITHER);
    double y10 = LogL10toY(l10);
    CHECK(l10 >= 0 && l10 <= 1023);
    CHECK(fabs(y10 - 1.0) < 0.05);

    int l16 = LogL16fromY(1.0, SGILOGENCODE_NODITHER);
    double y16 = LogL16toY(l16);
    CHECK(fabs(y16 - 1.0) < 0.01);

    int uv_code = uv_encode(U_NEU, V_NEU, SGILOGENCODE_NODITHER);
    CHECK(uv_code >= 0);
    double u_out = 0.0, v_out = 0.0;
    CHECK(uv_decode(&u_out, &v_out, uv_code) == 0);
    CHECK(fabs(u_out - U_NEU) < 0.02 && fabs(v_out - V_NEU) < 0.02);

    float xyz_in[3] = {0.5f, 0.5f, 0.5f};
    uint32_t luv24 = LogLuv24fromXYZ(xyz_in, SGILOGENCODE_NODITHER);
    float xyz24[3] = {0.0f, 0.0f, 0.0f};
    LogLuv24toXYZ(luv24, xyz24);
    CHECK(xyz24[1] > 0.3f && xyz24[1] < 0.7f);

    uint32_t luv32 = LogLuv32fromXYZ(xyz_in, SGILOGENCODE_NODITHER);
    float xyz32[3] = {0.0f, 0.0f, 0.0f};
    LogLuv32toXYZ(luv32, xyz32);
    CHECK(xyz32[1] > 0.45f && xyz32[1] < 0.55f);

    uint8_t rgb24[3] = {0, 0, 0};
    XYZtoRGB24(xyz32, rgb24);
    CHECK(rgb24[0] > 0 || rgb24[1] > 0 || rgb24[2] > 0);

    /* 3. _TIFFGetGpsFields */
    const TIFFFieldArray *gps = _TIFFGetGpsFields();
    CHECK(gps != NULL);

    /* 4. TIFFWarningExt */
    memset(&g_warn_ext, 0, sizeof(g_warn_ext));
    TIFFErrorHandler prev_w = TIFFSetWarningHandler(static_warn_noop);
    TIFFErrorHandlerExt prev_we = TIFFSetWarningHandlerExt(static_warn_ext_handler);
    int fd_marker = 77;
    TIFFWarningExt((thandle_t)&fd_marker, "StaticMod", "code=%d msg=%s", 123, "static_ok");
    CHECK(g_warn_ext.calls == 1);
    CHECK(g_warn_ext.last_fd == (thandle_t)&fd_marker);
    CHECK(strcmp(g_warn_ext.last_msg, "code=123 msg=static_ok") == 0);
    (void)TIFFSetWarningHandler(prev_w);
    (void)TIFFSetWarningHandlerExt(prev_we);

    /* 5. Complete TIFF write/read roundtrip + TIFFSetWriteOffset */
    char path[PATH_MAX];
    int pn = snprintf(path, sizeof(path), "%s/static_roundtrip_%ld.tif", work_dir, (long)getpid());
    CHECK(pn > 0 && (size_t)pn < sizeof(path));
    if (g_owned_tmpdir[0] != '\0') {
        snprintf(g_owned_file, sizeof(g_owned_file), "%s", path);
    }
    unlink(path);

    TIFF *wt = TIFFOpen(path, "w");
    CHECK(wt != NULL);
    TIFFSetWriteOffset(wt, 128ULL);
    CHECK(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, 8U) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, 4U) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
    CHECK(TIFFSetField(wt, TIFFTAG_ROWSPERSTRIP, 4U) == 1);
    uint8_t img_in[8 * 4 * 3];
    for (size_t i = 0; i < sizeof(img_in); i++) {
        img_in[i] = (uint8_t)((i * 7U + 3U) & 0xFFU);
    }
    CHECK(TIFFWriteEncodedStrip(wt, 0U, img_in, (tmsize_t)sizeof(img_in)) ==
          (tmsize_t)sizeof(img_in));
    CHECK(TIFFWriteDirectory(wt) == 1);
    TIFFClose(wt);

    TIFF *rt = TIFFOpen(path, "r");
    CHECK(rt != NULL);
    uint32_t w = 0, h = 0;
    uint16_t def_orient = 0, def_resunit = 0;
    CHECK(TIFFGetField(rt, TIFFTAG_IMAGEWIDTH, &w) == 1 && w == 8U);
    CHECK(TIFFGetField(rt, TIFFTAG_IMAGELENGTH, &h) == 1 && h == 4U);
    CHECK(TIFFGetFieldDefaulted(rt, TIFFTAG_ORIENTATION, &def_orient) == 1 &&
          def_orient == ORIENTATION_TOPLEFT);
    CHECK(TIFFGetFieldDefaulted(rt, TIFFTAG_RESOLUTIONUNIT, &def_resunit) == 1 &&
          def_resunit == RESUNIT_INCH);
    uint64_t off0 = TIFFGetStrileOffset(rt, 0U);
    CHECK(off0 >= 128ULL);
    uint8_t img_out[8 * 4 * 3] = {0};
    CHECK(TIFFReadEncodedStrip(rt, 0U, img_out, (tmsize_t)sizeof(img_out)) ==
          (tmsize_t)sizeof(img_out));
    CHECK(memcmp(img_in, img_out, sizeof(img_in)) == 0);
    TIFFClose(rt);

    unlink(path);
    printf("PASS: test_static_api (static archive, LogLuv, GPS fields, roundtrip passed)\n");
    return 0;
}
