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
 * Private ABI prototypes exported by upstream libtiff.so.6 (4.7.2) that are
 * not declared in public tiffio.h but are imported by libtiff-tools
 * (tiffinfo, tiffcp) and related utilities. Signatures verified against the
 * compiled x86_64 /usr/lib/x86_64-linux-gnu/libtiff.so.6 binary ABI.
 */

#ifndef LIBTIFF_RS_TIFFIOP_ABI_H
#define LIBTIFF_RS_TIFFIOP_ABI_H

#include "tiffio.h"

#ifdef __cplusplus
extern "C" {
#endif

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

#ifdef __cplusplus
}
#endif

#endif /* LIBTIFF_RS_TIFFIOP_ABI_H */
