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

#include "tiffio.h"

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

/* Verify fundamental C ABI scalar typedefs */
_Static_assert(sizeof(tmsize_t) == sizeof(int64_t), "tmsize_t size");
_Static_assert(sizeof(toff_t) == sizeof(uint64_t), "toff_t size");
_Static_assert(sizeof(tdir_t) == sizeof(uint32_t), "tdir_t size");
_Static_assert(sizeof(TIFFRational_t) == 8, "TIFFRational_t size");
_Static_assert(sizeof(TIFFHeaderCommon) == 4, "TIFFHeaderCommon size");
_Static_assert(_Alignof(TIFFHeaderCommon) == 2, "TIFFHeaderCommon align");
_Static_assert(offsetof(TIFFHeaderCommon, tiff_magic) == 0, "TIFFHeaderCommon.tiff_magic offset");
_Static_assert(offsetof(TIFFHeaderCommon, tiff_version) == 2, "TIFFHeaderCommon.tiff_version offset");

_Static_assert(sizeof(TIFFHeaderClassic) == 8, "TIFFHeaderClassic size");
_Static_assert(_Alignof(TIFFHeaderClassic) == 4, "TIFFHeaderClassic align");
_Static_assert(offsetof(TIFFHeaderClassic, tiff_magic) == 0, "TIFFHeaderClassic.tiff_magic offset");
_Static_assert(offsetof(TIFFHeaderClassic, tiff_version) == 2, "TIFFHeaderClassic.tiff_version offset");
_Static_assert(offsetof(TIFFHeaderClassic, tiff_diroff) == 4, "TIFFHeaderClassic.tiff_diroff offset");
_Static_assert(sizeof(((TIFFHeaderClassic *)0)->tiff_diroff) == 4, "TIFFHeaderClassic.tiff_diroff size");

_Static_assert(sizeof(TIFFHeaderBig) == 16, "TIFFHeaderBig size");
_Static_assert(_Alignof(TIFFHeaderBig) == 8, "TIFFHeaderBig align");
_Static_assert(offsetof(TIFFHeaderBig, tiff_magic) == 0, "TIFFHeaderBig.tiff_magic offset");
_Static_assert(offsetof(TIFFHeaderBig, tiff_version) == 2, "TIFFHeaderBig.tiff_version offset");
_Static_assert(offsetof(TIFFHeaderBig, tiff_offsetsize) == 4, "TIFFHeaderBig.tiff_offsetsize offset");
_Static_assert(offsetof(TIFFHeaderBig, tiff_unused) == 6, "TIFFHeaderBig.tiff_unused offset");
_Static_assert(offsetof(TIFFHeaderBig, tiff_diroff) == 8, "TIFFHeaderBig.tiff_diroff offset");
_Static_assert(sizeof(((TIFFHeaderBig *)0)->tiff_diroff) == 8, "TIFFHeaderBig.tiff_diroff size");

/* TIFFDisplay (matches CTiffDisplay / TiffDisplay in color.rs & handle.rs) */
_Static_assert(sizeof(TIFFDisplay) == 84, "TIFFDisplay sizeof");
_Static_assert(_Alignof(TIFFDisplay) == 4, "TIFFDisplay alignof");
_Static_assert(offsetof(TIFFDisplay, d_mat) == 0, "TIFFDisplay.d_mat offset");
_Static_assert(offsetof(TIFFDisplay, d_YCR) == 36, "TIFFDisplay.d_YCR offset");
_Static_assert(offsetof(TIFFDisplay, d_YCG) == 40, "TIFFDisplay.d_YCG offset");
_Static_assert(offsetof(TIFFDisplay, d_YCB) == 44, "TIFFDisplay.d_YCB offset");
_Static_assert(offsetof(TIFFDisplay, d_Vrwr) == 48, "TIFFDisplay.d_Vrwr offset");
_Static_assert(offsetof(TIFFDisplay, d_Vrwg) == 52, "TIFFDisplay.d_Vrwg offset");
_Static_assert(offsetof(TIFFDisplay, d_Vrwb) == 56, "TIFFDisplay.d_Vrwb offset");
_Static_assert(offsetof(TIFFDisplay, d_Y0R) == 60, "TIFFDisplay.d_Y0R offset");
_Static_assert(offsetof(TIFFDisplay, d_Y0G) == 64, "TIFFDisplay.d_Y0G offset");
_Static_assert(offsetof(TIFFDisplay, d_Y0B) == 68, "TIFFDisplay.d_Y0B offset");
_Static_assert(offsetof(TIFFDisplay, d_gammaR) == 72, "TIFFDisplay.d_gammaR offset");
_Static_assert(offsetof(TIFFDisplay, d_gammaG) == 76, "TIFFDisplay.d_gammaG offset");
_Static_assert(offsetof(TIFFDisplay, d_gammaB) == 80, "TIFFDisplay.d_gammaB offset");

/* TIFFYCbCrToRGB (matches CTiffYCbCrToRgb in handle.rs) */
_Static_assert(sizeof(TIFFYCbCrToRGB) == 48, "TIFFYCbCrToRGB sizeof");
_Static_assert(_Alignof(TIFFYCbCrToRGB) == 8, "TIFFYCbCrToRGB alignof");
_Static_assert(offsetof(TIFFYCbCrToRGB, clamptab) == 0, "TIFFYCbCrToRGB.clamptab offset");
_Static_assert(offsetof(TIFFYCbCrToRGB, Cr_r_tab) == 8, "TIFFYCbCrToRGB.Cr_r_tab offset");
_Static_assert(offsetof(TIFFYCbCrToRGB, Cb_b_tab) == 16, "TIFFYCbCrToRGB.Cb_b_tab offset");
_Static_assert(offsetof(TIFFYCbCrToRGB, Cr_g_tab) == 24, "TIFFYCbCrToRGB.Cr_g_tab offset");
_Static_assert(offsetof(TIFFYCbCrToRGB, Cb_g_tab) == 32, "TIFFYCbCrToRGB.Cb_g_tab offset");
_Static_assert(offsetof(TIFFYCbCrToRGB, Y_tab) == 40, "TIFFYCbCrToRGB.Y_tab offset");

/* TIFFCIELabToRGB (matches CTiffCieLabToRgb / CieLabToRgb in color.rs & handle.rs) */
_Static_assert(sizeof(TIFFCIELabToRGB) == 18124, "TIFFCIELabToRGB sizeof");
_Static_assert(_Alignof(TIFFCIELabToRGB) == 4, "TIFFCIELabToRGB alignof");
_Static_assert(offsetof(TIFFCIELabToRGB, range) == 0, "TIFFCIELabToRGB.range offset");
_Static_assert(offsetof(TIFFCIELabToRGB, rstep) == 4, "TIFFCIELabToRGB.rstep offset");
_Static_assert(offsetof(TIFFCIELabToRGB, gstep) == 8, "TIFFCIELabToRGB.gstep offset");
_Static_assert(offsetof(TIFFCIELabToRGB, bstep) == 12, "TIFFCIELabToRGB.bstep offset");
_Static_assert(offsetof(TIFFCIELabToRGB, X0) == 16, "TIFFCIELabToRGB.X0 offset");
_Static_assert(offsetof(TIFFCIELabToRGB, Y0) == 20, "TIFFCIELabToRGB.Y0 offset");
_Static_assert(offsetof(TIFFCIELabToRGB, Z0) == 24, "TIFFCIELabToRGB.Z0 offset");
_Static_assert(offsetof(TIFFCIELabToRGB, display) == 28, "TIFFCIELabToRGB.display offset");
_Static_assert(offsetof(TIFFCIELabToRGB, Yr2r) == 112, "TIFFCIELabToRGB.Yr2r offset");
_Static_assert(offsetof(TIFFCIELabToRGB, Yg2g) == 6116, "TIFFCIELabToRGB.Yg2g offset");
_Static_assert(offsetof(TIFFCIELabToRGB, Yb2b) == 12120, "TIFFCIELabToRGB.Yb2b offset");

/* TIFFRGBAImage (matches CTiffRgbaImage in handle.rs) */
_Static_assert(sizeof(TIFFRGBAImage) == 144, "TIFFRGBAImage sizeof");
_Static_assert(_Alignof(TIFFRGBAImage) == 8, "TIFFRGBAImage alignof");
_Static_assert(offsetof(TIFFRGBAImage, tif) == 0, "TIFFRGBAImage.tif offset");
_Static_assert(offsetof(TIFFRGBAImage, stoponerr) == 8, "TIFFRGBAImage.stoponerr offset");
_Static_assert(offsetof(TIFFRGBAImage, isContig) == 12, "TIFFRGBAImage.isContig offset");
_Static_assert(offsetof(TIFFRGBAImage, alpha) == 16, "TIFFRGBAImage.alpha offset");
_Static_assert(offsetof(TIFFRGBAImage, width) == 20, "TIFFRGBAImage.width offset");
_Static_assert(offsetof(TIFFRGBAImage, height) == 24, "TIFFRGBAImage.height offset");
_Static_assert(offsetof(TIFFRGBAImage, bitspersample) == 28, "TIFFRGBAImage.bitspersample offset");
_Static_assert(offsetof(TIFFRGBAImage, samplesperpixel) == 30, "TIFFRGBAImage.samplesperpixel offset");
_Static_assert(offsetof(TIFFRGBAImage, orientation) == 32, "TIFFRGBAImage.orientation offset");
_Static_assert(offsetof(TIFFRGBAImage, req_orientation) == 34, "TIFFRGBAImage.req_orientation offset");
_Static_assert(offsetof(TIFFRGBAImage, photometric) == 36, "TIFFRGBAImage.photometric offset");
_Static_assert(offsetof(TIFFRGBAImage, redcmap) == 40, "TIFFRGBAImage.redcmap offset");
_Static_assert(offsetof(TIFFRGBAImage, greencmap) == 48, "TIFFRGBAImage.greencmap offset");
_Static_assert(offsetof(TIFFRGBAImage, bluecmap) == 56, "TIFFRGBAImage.bluecmap offset");
_Static_assert(offsetof(TIFFRGBAImage, get) == 64, "TIFFRGBAImage.get offset");
_Static_assert(offsetof(TIFFRGBAImage, put) == 72, "TIFFRGBAImage.put offset");
_Static_assert(sizeof(((TIFFRGBAImage *)0)->put) == 8, "TIFFRGBAImage.put size");
_Static_assert(offsetof(TIFFRGBAImage, put.any) == 72, "TIFFRGBAImage.put.any offset");
_Static_assert(offsetof(TIFFRGBAImage, put.contig) == 72, "TIFFRGBAImage.put.contig offset");
_Static_assert(offsetof(TIFFRGBAImage, put.separate) == 72, "TIFFRGBAImage.put.separate offset");
_Static_assert(sizeof(((TIFFRGBAImage *)0)->put.any) == 8, "TIFFRGBAImage.put.any size");
_Static_assert(sizeof(((TIFFRGBAImage *)0)->put.contig) == 8, "TIFFRGBAImage.put.contig size");
_Static_assert(sizeof(((TIFFRGBAImage *)0)->put.separate) == 8, "TIFFRGBAImage.put.separate size");
_Static_assert(offsetof(TIFFRGBAImage, Map) == 80, "TIFFRGBAImage.Map offset");
_Static_assert(offsetof(TIFFRGBAImage, BWmap) == 88, "TIFFRGBAImage.BWmap offset");
_Static_assert(offsetof(TIFFRGBAImage, PALmap) == 96, "TIFFRGBAImage.PALmap offset");
_Static_assert(offsetof(TIFFRGBAImage, ycbcr) == 104, "TIFFRGBAImage.ycbcr offset");
_Static_assert(offsetof(TIFFRGBAImage, cielab) == 112, "TIFFRGBAImage.cielab offset");
_Static_assert(offsetof(TIFFRGBAImage, UaToAa) == 120, "TIFFRGBAImage.UaToAa offset");
_Static_assert(offsetof(TIFFRGBAImage, Bitdepth16To8) == 128, "TIFFRGBAImage.Bitdepth16To8 offset");
_Static_assert(offsetof(TIFFRGBAImage, row_offset) == 136, "TIFFRGBAImage.row_offset offset");
_Static_assert(offsetof(TIFFRGBAImage, col_offset) == 140, "TIFFRGBAImage.col_offset offset");

/* TIFFCodec (matches CTiffCodec in handle.rs) */
_Static_assert(sizeof(TIFFCodec) == 24, "TIFFCodec sizeof");
_Static_assert(_Alignof(TIFFCodec) == 8, "TIFFCodec alignof");
_Static_assert(offsetof(TIFFCodec, name) == 0, "TIFFCodec.name offset");
_Static_assert(offsetof(TIFFCodec, scheme) == 8, "TIFFCodec.scheme offset");
_Static_assert(offsetof(TIFFCodec, init) == 16, "TIFFCodec.init offset");

/* TIFFTagMethods (matches CTiffTagMethods in handle.rs) */
_Static_assert(sizeof(TIFFTagMethods) == 24, "TIFFTagMethods sizeof");
_Static_assert(_Alignof(TIFFTagMethods) == 8, "TIFFTagMethods alignof");
_Static_assert(offsetof(TIFFTagMethods, vsetfield) == 0, "TIFFTagMethods.vsetfield offset");
_Static_assert(offsetof(TIFFTagMethods, vgetfield) == 8, "TIFFTagMethods.vgetfield offset");
_Static_assert(offsetof(TIFFTagMethods, printdir) == 16, "TIFFTagMethods.printdir offset");

/* TIFFFieldInfo (matches CTiffFieldInfo in handle.rs) */
_Static_assert(sizeof(TIFFFieldInfo) == 24, "TIFFFieldInfo sizeof");
_Static_assert(_Alignof(TIFFFieldInfo) == 8, "TIFFFieldInfo alignof");
_Static_assert(offsetof(TIFFFieldInfo, field_tag) == 0, "TIFFFieldInfo.field_tag offset");
_Static_assert(offsetof(TIFFFieldInfo, field_readcount) == 4, "TIFFFieldInfo.field_readcount offset");
_Static_assert(offsetof(TIFFFieldInfo, field_writecount) == 6, "TIFFFieldInfo.field_writecount offset");
_Static_assert(offsetof(TIFFFieldInfo, field_type) == 8, "TIFFFieldInfo.field_type offset");
_Static_assert(offsetof(TIFFFieldInfo, field_bit) == 12, "TIFFFieldInfo.field_bit offset");
_Static_assert(offsetof(TIFFFieldInfo, field_oktochange) == 14, "TIFFFieldInfo.field_oktochange offset");
_Static_assert(offsetof(TIFFFieldInfo, field_passcount) == 15, "TIFFFieldInfo.field_passcount offset");
_Static_assert(offsetof(TIFFFieldInfo, field_name) == 16, "TIFFFieldInfo.field_name offset");

int main(void) {
    printf("PASS: test_layout (all 7 C ABI structs + scalar typedefs verified)\n");
    return 0;
}
