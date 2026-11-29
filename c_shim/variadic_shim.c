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
 * - Default TIFFTagMethods and variadic GetField/SetField/PrintDirectory dispatch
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
    if (fmt == NULL) {
        return;
    }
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

#if UINTPTR_MAX >= UINT64_MAX
typedef uint64_t LrsDiagWord;

static LrsDiagWord diag_gp_val(uint32_t kind, uint64_t iv, const char *sv) {
    return (kind == 5U) ? (uint64_t)(uintptr_t)sv : iv;
}
#else
typedef uintptr_t LrsDiagWord;

static LrsDiagWord diag_gp_val(uint32_t kind, uint64_t iv, const char *sv) {
    return (kind == 5U) ? (uintptr_t)sv : (uintptr_t)iv;
}
#endif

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
        LrsDiagWord g0 = (argc > 0U) ? diag_gp_val(kinds[0], ivals[0], svals[0]) : 0U;
        LrsDiagWord g1 = (argc > 1U) ? diag_gp_val(kinds[1], ivals[1], svals[1]) : 0U;
        LrsDiagWord g2 = (argc > 2U) ? diag_gp_val(kinds[2], ivals[2], svals[2]) : 0U;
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

    LrsDiagWord a[6] = {0};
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

#include <string.h>

typedef struct {
    int kind;
    uint32_t expected_count;
    int elem_kind;
} LibtiffRsFieldPlan;

typedef struct {
    int kind;
    int elem_kind;
    uint32_t count;
    uint64_t u64_val;
    int64_t i64_val;
    double f64_val;
    uint16_t pair[2];
    const void *p0;
    const void *p1;
    const void *p2;
} LibtiffRsArgValue;

enum {
    LRS_ARG_U8 = 1,
    LRS_ARG_I8,
    LRS_ARG_U16,
    LRS_ARG_I16,
    LRS_ARG_U32,
    LRS_ARG_I32,
    LRS_ARG_U64,
    LRS_ARG_I64,
    LRS_ARG_FLOAT,
    LRS_ARG_DOUBLE,
    LRS_ARG_ASCII,
    LRS_ARG_U16_PAIR,
    LRS_ARG_COLORMAP,
    LRS_ARG_TRANSFERFUNC,
    LRS_ARG_INKNAMES,
    LRS_ARG_C0_ARRAY,
    LRS_ARG_C16_ARRAY,
    LRS_ARG_C32_ARRAY,
    LRS_ARG_STRILE_ARRAY,
    LRS_ARG_PERSAMPLE,
    LRS_ARG_SAMPLE_EXTREME_SCALAR,
    LRS_ARG_SAMPLE_EXTREME_ARRAY,
    LRS_ARG_MATTEING,
    LRS_ARG_DATATYPE,
    LRS_ARG_FAXFILLFUNC
};

typedef void (*LrsFaxFillFunc)(unsigned char *, uint32_t *, uint32_t *,
                               uint32_t);

extern TIFFTagMethods *TIFFAccessTagMethods(TIFF *tif);

extern int libtiff_rs_vget_field_precheck(TIFF *tif, uint32_t tag);
extern int libtiff_rs_plan_set_field(TIFF *tif, uint32_t tag, LibtiffRsFieldPlan *out_plan);
extern int libtiff_rs_exec_set_field(TIFF *tif, uint32_t tag, const LibtiffRsArgValue *arg);
extern int libtiff_rs_exec_get_field(TIFF *tif, uint32_t tag, int defaulted,
                                     LibtiffRsArgValue *out_res);
extern int libtiff_rs_format_printdir(TIFF *tif, long flags, char **out_ptr, size_t *out_len);
extern void libtiff_rs_free_printdir_buf(char *ptr, size_t len);

static int libtiff_rs_vgetfield_impl(TIFF *tif, uint32_t tag, va_list ap, int defaulted) {
    LibtiffRsArgValue res;
    memset(&res, 0, sizeof(res));
    if (tif == NULL) {
        return 0;
    }
    if (!libtiff_rs_exec_get_field(tif, tag, defaulted, &res)) {
        if (defaulted && res.kind == LRS_ARG_U16) {
            *va_arg(ap, uint16_t *) = (uint16_t)res.u64_val;
        }
        return 0;
    }

    switch (res.kind) {
        case LRS_ARG_U8:
            *va_arg(ap, uint8_t *) = (uint8_t)res.u64_val;
            return 1;
        case LRS_ARG_U16:
        case LRS_ARG_MATTEING:
        case LRS_ARG_DATATYPE:
            *va_arg(ap, uint16_t *) = (uint16_t)res.u64_val;
            return 1;
        case LRS_ARG_U32:
            *va_arg(ap, uint32_t *) = (uint32_t)res.u64_val;
            return 1;
        case LRS_ARG_U64:
            *va_arg(ap, uint64_t *) = res.u64_val;
            return 1;
        case LRS_ARG_I8:
            *va_arg(ap, int8_t *) = (int8_t)res.i64_val;
            return 1;
        case LRS_ARG_I16:
            *va_arg(ap, int16_t *) = (int16_t)res.i64_val;
            return 1;
        case LRS_ARG_I32:
        case LRS_ARG_PERSAMPLE:
            *va_arg(ap, int *) = (int)res.i64_val;
            return 1;
        case LRS_ARG_I64:
            *va_arg(ap, int64_t *) = res.i64_val;
            return 1;
        case LRS_ARG_FLOAT:
            *va_arg(ap, float *) = (float)res.f64_val;
            return 1;
        case LRS_ARG_DOUBLE:
        case LRS_ARG_SAMPLE_EXTREME_SCALAR:
            *va_arg(ap, double *) = res.f64_val;
            return 1;
        case LRS_ARG_ASCII:
        case LRS_ARG_INKNAMES:
            *va_arg(ap, const char **) = (const char *)res.p0;
            return 1;
        case LRS_ARG_U16_PAIR:
            *va_arg(ap, uint16_t *) = res.pair[0];
            *va_arg(ap, uint16_t *) = res.pair[1];
            return 1;
        case LRS_ARG_COLORMAP:
            *va_arg(ap, const uint16_t **) = (const uint16_t *)res.p0;
            *va_arg(ap, const uint16_t **) = (const uint16_t *)res.p1;
            *va_arg(ap, const uint16_t **) = (const uint16_t *)res.p2;
            return 1;
        case LRS_ARG_TRANSFERFUNC:
            *va_arg(ap, const uint16_t **) = (const uint16_t *)res.p0;
            if (res.elem_kind == 3) {
                *va_arg(ap, const uint16_t **) = (const uint16_t *)res.p1;
                *va_arg(ap, const uint16_t **) = (const uint16_t *)res.p2;
            }
            return 1;
        case LRS_ARG_C0_ARRAY:
            memcpy(va_arg(ap, void *), &res.p0, sizeof(res.p0));
            return 1;
        case LRS_ARG_FAXFILLFUNC: {
            LrsFaxFillFunc fn = NULL;
            if (sizeof(fn) <= sizeof(res.p0)) {
                memcpy(&fn, &res.p0, sizeof(fn));
            }
            *va_arg(ap, LrsFaxFillFunc *) = fn;
            return 1;
        }
        case LRS_ARG_C16_ARRAY:
            *va_arg(ap, uint16_t *) = (uint16_t)res.count;
            memcpy(va_arg(ap, void *), &res.p0, sizeof(res.p0));
            return 1;
        case LRS_ARG_C32_ARRAY:
            *va_arg(ap, uint32_t *) = res.count;
            memcpy(va_arg(ap, void *), &res.p0, sizeof(res.p0));
            return 1;
        case LRS_ARG_STRILE_ARRAY:
            *va_arg(ap, const uint64_t **) = (const uint64_t *)res.p0;
            return 1;
        case LRS_ARG_SAMPLE_EXTREME_ARRAY:
            *va_arg(ap, const double **) = (const double *)res.p0;
            return 1;
        default:
            return 0;
    }
}

int libtiff_rs_default_vsetfield(TIFF *tif, uint32_t tag, va_list ap) {
    LibtiffRsFieldPlan plan;
    if (tif == NULL || !libtiff_rs_plan_set_field(tif, tag, &plan)) {
        return 0;
    }

    LibtiffRsArgValue arg;
    memset(&arg, 0, sizeof(arg));
    arg.kind = plan.kind;
    arg.elem_kind = plan.elem_kind;
    arg.count = plan.expected_count;

    switch (plan.kind) {
        case LRS_ARG_U8:
            arg.u64_val = (uint64_t)(uint8_t)va_arg(ap, int);
            break;
        case LRS_ARG_U16:
        case LRS_ARG_MATTEING:
        case LRS_ARG_DATATYPE:
            arg.u64_val = (uint64_t)(uint16_t)va_arg(ap, int);
            break;
        case LRS_ARG_U32:
            arg.u64_val = (uint64_t)va_arg(ap, uint32_t);
            break;
        case LRS_ARG_U64:
            arg.u64_val = va_arg(ap, uint64_t);
            break;
        case LRS_ARG_I8:
            arg.i64_val = (int64_t)(int8_t)va_arg(ap, int);
            break;
        case LRS_ARG_I16:
            arg.i64_val = (int64_t)(int16_t)va_arg(ap, int);
            break;
        case LRS_ARG_I32:
        case LRS_ARG_PERSAMPLE:
            arg.i64_val = (int64_t)va_arg(ap, int);
            break;
        case LRS_ARG_I64:
            arg.i64_val = va_arg(ap, int64_t);
            break;
        case LRS_ARG_FLOAT:
        case LRS_ARG_DOUBLE:
        case LRS_ARG_SAMPLE_EXTREME_SCALAR:
            arg.f64_val = va_arg(ap, double);
            break;
        case LRS_ARG_ASCII:
            arg.p0 = va_arg(ap, const char *);
            break;
        case LRS_ARG_U16_PAIR:
            arg.pair[0] = (uint16_t)va_arg(ap, int);
            arg.pair[1] = (uint16_t)va_arg(ap, int);
            break;
        case LRS_ARG_COLORMAP:
            arg.p0 = va_arg(ap, const uint16_t *);
            arg.p1 = va_arg(ap, const uint16_t *);
            arg.p2 = va_arg(ap, const uint16_t *);
            break;
        case LRS_ARG_TRANSFERFUNC:
            arg.p0 = va_arg(ap, const uint16_t *);
            if (plan.elem_kind == 3) {
                arg.p1 = va_arg(ap, const uint16_t *);
                arg.p2 = va_arg(ap, const uint16_t *);
            }
            break;
        case LRS_ARG_INKNAMES:
            arg.count = (uint32_t)(uint16_t)va_arg(ap, int);
            arg.p0 = va_arg(ap, const char *);
            break;
        case LRS_ARG_C0_ARRAY:
        case LRS_ARG_SAMPLE_EXTREME_ARRAY:
            arg.p0 = va_arg(ap, const void *);
            break;
        case LRS_ARG_C16_ARRAY:
            arg.count = (uint32_t)(uint16_t)va_arg(ap, int);
            arg.p0 = va_arg(ap, const void *);
            break;
        case LRS_ARG_C32_ARRAY:
            arg.count = va_arg(ap, uint32_t);
            arg.p0 = va_arg(ap, const void *);
            break;
        case LRS_ARG_FAXFILLFUNC: {
            LrsFaxFillFunc fn = va_arg(ap, LrsFaxFillFunc);
            if (sizeof(fn) <= sizeof(arg.p0)) {
                memcpy((void *)&arg.p0, &fn, sizeof(fn));
            }
            break;
        }
        default:
            return 0;
    }

    return libtiff_rs_exec_set_field(tif, tag, &arg);
}

int libtiff_rs_default_vgetfield(TIFF *tif, uint32_t tag, va_list ap) {
    return libtiff_rs_vgetfield_impl(tif, tag, ap, 0);
}

void libtiff_rs_default_printdir(TIFF *tif, FILE *fd, long flags) {
    if (tif == NULL || fd == NULL) {
        return;
    }
    char *buf = NULL;
    size_t len = 0;
    if (!libtiff_rs_format_printdir(tif, flags, &buf, &len) || buf == NULL) {
        return;
    }
    if (len > 0) {
        (void)fwrite(buf, 1, len, fd);
    }
    libtiff_rs_free_printdir_buf(buf, len);
}

__attribute__((visibility("default")))
int TIFFVSetField(TIFF *tif, uint32_t tag, va_list ap) {
    if (tif == NULL) {
        return 0;
    }
    TIFFTagMethods *tm = TIFFAccessTagMethods(tif);
    if (tm == NULL || tm->vsetfield == NULL) {
        return 0;
    }
    return (*tm->vsetfield)(tif, tag, ap);
}

__attribute__((visibility("default")))
int TIFFSetField(TIFF *tif, uint32_t tag, ...) {
    va_list ap;
    va_start(ap, tag);
    int status = TIFFVSetField(tif, tag, ap);
    va_end(ap);
    return status;
}

__attribute__((visibility("default")))
int TIFFVGetField(TIFF *tif, uint32_t tag, va_list ap) {
    if (tif == NULL || !libtiff_rs_vget_field_precheck(tif, tag)) {
        return 0;
    }
    TIFFTagMethods *tm = TIFFAccessTagMethods(tif);
    if (tm == NULL || tm->vgetfield == NULL) {
        return 0;
    }
    return (*tm->vgetfield)(tif, tag, ap);
}

__attribute__((visibility("default")))
int TIFFGetField(TIFF *tif, uint32_t tag, ...) {
    va_list ap;
    va_start(ap, tag);
    int status = TIFFVGetField(tif, tag, ap);
    va_end(ap);
    return status;
}

__attribute__((visibility("default")))
int TIFFVGetFieldDefaulted(TIFF *tif, uint32_t tag, va_list ap) {
    if (tif == NULL) {
        return 0;
    }
    va_list ap_copy;
    va_copy(ap_copy, ap);
    int ok = TIFFVGetField(tif, tag, ap_copy);
    va_end(ap_copy);
    if (ok) {
        return 1;
    }
    return libtiff_rs_vgetfield_impl(tif, tag, ap, 1);
}

__attribute__((visibility("default")))
int TIFFGetFieldDefaulted(TIFF *tif, uint32_t tag, ...) {
    va_list ap;
    va_start(ap, tag);
    int status = TIFFVGetFieldDefaulted(tif, tag, ap);
    va_end(ap);
    return status;
}

__attribute__((visibility("default")))
void TIFFPrintDirectory(TIFF *tif, FILE *fd, long flags) {
    if (tif == NULL) {
        return;
    }
    libtiff_rs_default_printdir(tif, fd, flags);
    TIFFTagMethods *tm = TIFFAccessTagMethods(tif);
    if (tm != NULL && tm->printdir != NULL) {
        (*tm->printdir)(tif, fd, flags);
    }
}
