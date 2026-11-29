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
 * Variadic C shim providing:
 * - Default stderr error/warning handlers matching upstream tif_unix.c
 * - va_copy-preserving dispatch for TIFFError*, TIFFWarning*, and Rust Diagnostics
 * - Default TIFFTagMethods placeholders (full variadic GetField/SetField/PrintDirectory
 *   are completed in Stage 6 Wave 6B).
 */

#include "tiffio.h"
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>

/* Rust accessors in crates/tiff-capi/src/error_ffi.rs */
extern TIFFErrorHandler libtiff_rs_get_error_handler(void);
extern TIFFErrorHandlerExt libtiff_rs_get_error_handler_ext(void);
extern TIFFErrorHandler libtiff_rs_get_warning_handler(void);
extern TIFFErrorHandlerExt libtiff_rs_get_warning_handler_ext(void);
extern void libtiff_rs_handle_diag_extract(
    TIFF *tif,
    int is_error,
    TIFFErrorHandlerExtR *out_handler,
    void **out_user_data,
    thandle_t *out_clientdata);

int libtiff_rs_variadic_shim_abi_marker(void) {
    return 1;
}

void TIFF_ATTRIBUTE((__format__(__printf__, 2, 0)))
libtiff_rs_default_error_handler(const char *module, const char *fmt, va_list ap) {
    if (module != NULL) {
        fprintf(stderr, "%s: ", module);
    }
    vfprintf(stderr, fmt, ap);
    fprintf(stderr, ".\n");
}

void TIFF_ATTRIBUTE((__format__(__printf__, 2, 0)))
libtiff_rs_default_warning_handler(const char *module, const char *fmt, va_list ap) {
    if (module != NULL) {
        fprintf(stderr, "%s: ", module);
    }
    fprintf(stderr, "Warning, ");
    vfprintf(stderr, fmt, ap);
    fprintf(stderr, ".\n");
}

static void dispatch_diag_va(
    int is_error,
    TIFF *tif,
    thandle_t clientdata,
    TIFFErrorHandlerExtR ext_handler,
    void *ext_user_data,
    const char *module,
    const char *fmt,
    va_list ap) {
    va_list ap_copy;
    if (ext_handler != NULL) {
        int stop;
        va_copy(ap_copy, ap);
        stop = (*ext_handler)(tif, ext_user_data, module, fmt, ap_copy);
        va_end(ap_copy);
        if (stop != 0) {
            return;
        }
    }

    TIFFErrorHandler h =
        is_error ? libtiff_rs_get_error_handler() : libtiff_rs_get_warning_handler();
    if (h != NULL) {
        va_copy(ap_copy, ap);
        (*h)(module, fmt, ap_copy);
        va_end(ap_copy);
    }

    TIFFErrorHandlerExt hext =
        is_error ? libtiff_rs_get_error_handler_ext() : libtiff_rs_get_warning_handler_ext();
    if (hext != NULL) {
        va_copy(ap_copy, ap);
        (*hext)(clientdata, module, fmt, ap_copy);
        va_end(ap_copy);
    }
}

static void dispatch_va_pack(
    int is_error,
    TIFF *tif,
    thandle_t clientdata,
    TIFFErrorHandlerExtR ext_handler,
    void *ext_user_data,
    const char *module,
    const char *fmt,
    ...) {
    va_list ap;
    va_start(ap, fmt);
    dispatch_diag_va(is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt, ap);
    va_end(ap);
}

static uintptr_t diag_gp_val(uint32_t kind, uint64_t iv, const char *sv) {
    return (kind == 5U) ? (uintptr_t)sv : (uintptr_t)iv;
}

void libtiff_rs_dispatch_diag(
    int is_error,
    TIFF *tif,
    thandle_t clientdata,
    TIFFErrorHandlerExtR ext_handler,
    void *ext_user_data,
    const char *module,
    const char *fmt,
    uint32_t argc,
    const uint32_t *kinds,
    const uint64_t *ivals,
    const double *dvals,
    const char *const *svals) {
    uint32_t fmask = 0;
    for (uint32_t i = 0; i < argc && i < 3U; i++) {
        if (kinds[i] == 4U) {
            fmask |= (1U << i);
        }
    }

    if (fmask != 0U && argc <= 3U) {
        uintptr_t g0 = (argc > 0U) ? diag_gp_val(kinds[0], ivals[0], svals[0]) : 0U;
        uintptr_t g1 = (argc > 1U) ? diag_gp_val(kinds[1], ivals[1], svals[1]) : 0U;
        uintptr_t g2 = (argc > 2U) ? diag_gp_val(kinds[2], ivals[2], svals[2]) : 0U;
        switch (argc) {
            case 1:
                dispatch_va_pack(
                    is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt, dvals[0]);
                return;
            case 2:
                switch (fmask) {
                    case 1:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, dvals[0], g1);
                        return;
                    case 2:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, g0, dvals[1]);
                        return;
                    default:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, dvals[0], dvals[1]);
                        return;
                }
            default:
                switch (fmask) {
                    case 1:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, dvals[0], g1, g2);
                        return;
                    case 2:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, g0, dvals[1], g2);
                        return;
                    case 3:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, dvals[0], dvals[1], g2);
                        return;
                    case 4:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, g0, g1, dvals[2]);
                        return;
                    case 5:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, dvals[0], g1, dvals[2]);
                        return;
                    case 6:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, g0, dvals[1], dvals[2]);
                        return;
                    default:
                        dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data,
                                         module, fmt, dvals[0], dvals[1], dvals[2]);
                        return;
                }
        }
    }

    uintptr_t a[6] = {0};
    uint32_t count = (argc <= 6U) ? argc : 6U;
    for (uint32_t i = 0; i < count; i++) {
        a[i] = diag_gp_val(kinds[i], ivals[i], svals[i]);
    }

    switch (count) {
        case 0:
            dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt);
            break;
        case 1:
            dispatch_va_pack(
                is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt, a[0]);
            break;
        case 2:
            dispatch_va_pack(
                is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt, a[0], a[1]);
            break;
        case 3:
            dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt,
                             a[0], a[1], a[2]);
            break;
        case 4:
            dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt,
                             a[0], a[1], a[2], a[3]);
            break;
        case 5:
            dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt,
                             a[0], a[1], a[2], a[3], a[4]);
            break;
        default:
            dispatch_va_pack(is_error, tif, clientdata, ext_handler, ext_user_data, module, fmt,
                             a[0], a[1], a[2], a[3], a[4], a[5]);
            break;
    }
}

__attribute__((visibility("default")))
void TIFFError(const char *module, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    dispatch_diag_va(1, NULL, NULL, NULL, NULL, module, fmt, ap);
    va_end(ap);
}

__attribute__((visibility("default")))
void TIFFErrorExt(thandle_t fd, const char *module, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    dispatch_diag_va(1, NULL, fd, NULL, NULL, module, fmt, ap);
    va_end(ap);
}

__attribute__((visibility("default")))
void TIFFErrorExtR(TIFF *tif, const char *module, const char *fmt, ...) {
    TIFFErrorHandlerExtR ext_handler = NULL;
    void *ext_user_data = NULL;
    thandle_t clientdata = NULL;
    va_list ap;
    libtiff_rs_handle_diag_extract(tif, 1, &ext_handler, &ext_user_data, &clientdata);
    va_start(ap, fmt);
    dispatch_diag_va(1, tif, clientdata, ext_handler, ext_user_data, module, fmt, ap);
    va_end(ap);
}

__attribute__((visibility("default")))
void TIFFWarning(const char *module, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    dispatch_diag_va(0, NULL, NULL, NULL, NULL, module, fmt, ap);
    va_end(ap);
}

__attribute__((visibility("default")))
void TIFFWarningExt(thandle_t fd, const char *module, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    dispatch_diag_va(0, NULL, fd, NULL, NULL, module, fmt, ap);
    va_end(ap);
}

__attribute__((visibility("default")))
void TIFFWarningExtR(TIFF *tif, const char *module, const char *fmt, ...) {
    TIFFErrorHandlerExtR ext_handler = NULL;
    void *ext_user_data = NULL;
    thandle_t clientdata = NULL;
    va_list ap;
    libtiff_rs_handle_diag_extract(tif, 0, &ext_handler, &ext_user_data, &clientdata);
    va_start(ap, fmt);
    dispatch_diag_va(0, tif, clientdata, ext_handler, ext_user_data, module, fmt, ap);
    va_end(ap);
}

/* Temporary Wave 6A defaults; Stage 6 Wave 6B replaces via variadic GetField/SetField/PrintDir. */
int libtiff_rs_default_vsetfield(TIFF *tif, uint32_t tag, va_list ap) {
    (void)tif;
    (void)tag;
    (void)ap;
    return 0;
}

int libtiff_rs_default_vgetfield(TIFF *tif, uint32_t tag, va_list ap) {
    (void)tif;
    (void)tag;
    (void)ap;
    return 0;
}

void libtiff_rs_default_printdir(TIFF *tif, FILE *fd, long flags) {
    (void)tif;
    (void)fd;
    (void)flags;
}
