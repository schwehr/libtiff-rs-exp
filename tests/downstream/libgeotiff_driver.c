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

#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "tiffio.h"
#include "xtiffio.h"
#include "geotiffio.h"
#include "geo_normalize.h"

#define CHECK(cond)                                                            \
    do {                                                                       \
        if (!(cond)) {                                                         \
            fprintf(stderr, "CHECK FAILED at %s:%d: %s\n", __FILE__, __LINE__, \
                    #cond);                                                    \
            return 1;                                                          \
        }                                                                      \
    } while (0)

#define CHECK_NEAR(a, b, tol)                                                  \
    do {                                                                       \
        double _va = (a);                                                      \
        double _vb = (b);                                                      \
        if (fabs(_va - _vb) > (tol)) {                                         \
            fprintf(stderr,                                                    \
                    "CHECK_NEAR FAILED at %s:%d: %.12g != %.12g (tol=%.3g)\n", \
                    __FILE__, __LINE__, _va, _vb, (double)(tol));              \
            return 1;                                                          \
        }                                                                      \
    } while (0)

enum {
    IMG_W = 64,
    IMG_H = 48
};

static uint8_t pattern_pixel(uint32_t row, uint32_t col) {
    return (uint8_t)((row * 7u + col * 13u + 19u) & 0xffu);
}

static int write_pattern_scanlines(TIFF *tif) {
    uint8_t rowbuf[IMG_W];
    for (uint32_t r = 0; r < IMG_H; ++r) {
        for (uint32_t c = 0; c < IMG_W; ++c) {
            rowbuf[c] = pattern_pixel(r, c);
        }
        if (TIFFWriteScanline(tif, rowbuf, r, 0) != 1) {
            fprintf(stderr, "TIFFWriteScanline failed at row %u\n", r);
            return 1;
        }
    }
    return 0;
}

static int verify_pattern_scanlines(TIFF *tif) {
    uint32_t w = 0;
    uint32_t h = 0;
    CHECK(TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &w) == 1);
    CHECK(TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &h) == 1);
    CHECK(w == IMG_W);
    CHECK(h == IMG_H);

    uint8_t rowbuf[IMG_W];
    for (uint32_t r = 0; r < IMG_H; ++r) {
        if (TIFFReadScanline(tif, rowbuf, r, 0) != 1) {
            fprintf(stderr, "TIFFReadScanline failed at row %u\n", r);
            return 1;
        }
        for (uint32_t c = 0; c < IMG_W; ++c) {
            if (rowbuf[c] != pattern_pixel(r, c)) {
                fprintf(stderr, "Pixel mismatch at (%u,%u): got %u want %u\n",
                        r, c, (unsigned)rowbuf[c],
                        (unsigned)pattern_pixel(r, c));
                return 1;
            }
        }
    }
    return 0;
}

static int setup_common_tiff_tags(TIFF *tif) {
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, (uint32_t)IMG_W) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, (uint32_t)IMG_H) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, (uint16_t)8) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, (uint16_t)1) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_COMPRESSION, (uint16_t)COMPRESSION_LZW) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, (uint16_t)PHOTOMETRIC_MINISBLACK) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PLANARCONFIG, (uint16_t)PLANARCONFIG_CONTIG) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, (uint32_t)16) == 1);
    return 0;
}

/* =========================================================================
 * Custom in-memory stream for XTIFFClientOpen
 * ========================================================================= */

typedef struct {
    uint8_t *data;
    size_t len;
    size_t cap;
    size_t pos;
    int close_calls;
} MemStream;

static tmsize_t mem_read(thandle_t h, void *buf, tmsize_t sz) {
    MemStream *m = (MemStream *)h;
    if (!m || sz < 0) {
        return -1;
    }
    if (m->pos >= m->len || sz == 0) {
        return 0;
    }
    size_t avail = m->len - m->pos;
    size_t n = ((size_t)sz < avail) ? (size_t)sz : avail;
    memcpy(buf, m->data + m->pos, n);
    m->pos += n;
    return (tmsize_t)n;
}

static tmsize_t mem_write(thandle_t h, void *buf, tmsize_t sz) {
    MemStream *m = (MemStream *)h;
    if (!m || sz < 0) {
        return -1;
    }
    if (sz == 0) {
        return 0;
    }
    size_t end = m->pos + (size_t)sz;
    if (end > m->cap) {
        size_t new_cap = (m->cap == 0) ? 4096u : m->cap;
        while (new_cap < end) {
            new_cap *= 2u;
        }
        uint8_t *nb = (uint8_t *)realloc(m->data, new_cap);
        if (!nb) {
            return -1;
        }
        if (new_cap > m->cap) {
            memset(nb + m->cap, 0, new_cap - m->cap);
        }
        m->data = nb;
        m->cap = new_cap;
    }
    memcpy(m->data + m->pos, buf, (size_t)sz);
    m->pos = end;
    if (end > m->len) {
        m->len = end;
    }
    return sz;
}

static toff_t mem_seek(thandle_t h, toff_t off, int whence) {
    MemStream *m = (MemStream *)h;
    if (!m) {
        return (toff_t)-1;
    }
    int64_t target = 0;
    switch (whence) {
    case SEEK_SET:
        target = (int64_t)off;
        break;
    case SEEK_CUR:
        target = (int64_t)m->pos + (int64_t)off;
        break;
    case SEEK_END:
        target = (int64_t)m->len + (int64_t)off;
        break;
    default:
        return (toff_t)-1;
    }
    if (target < 0) {
        return (toff_t)-1;
    }
    m->pos = (size_t)target;
    return (toff_t)m->pos;
}

static int mem_close(thandle_t h) {
    MemStream *m = (MemStream *)h;
    if (m) {
        m->close_calls++;
    }
    return 0;
}

static toff_t mem_size(thandle_t h) {
    MemStream *m = (MemStream *)h;
    return m ? (toff_t)m->len : 0;
}

static int mem_map(thandle_t h, void **base, toff_t *size) {
    (void)h;
    (void)base;
    (void)size;
    return 0;
}

static void mem_unmap(thandle_t h, void *base, toff_t size) {
    (void)h;
    (void)base;
    (void)size;
}

/* =========================================================================
 * UTM EPSG:32610 (PixelScale + Tiepoints)
 * ========================================================================= */

static int write_utm(const char *path) {
    TIFF *tif = XTIFFOpen(path, "w");
    CHECK(tif != NULL);
    CHECK(setup_common_tiff_tags(tif) == 0);

    double scale[3] = {10.0, 10.0, 0.0};
    double tiepoints[6] = {0.0, 0.0, 0.0, 500000.0, 4200000.0, 0.0};
    CHECK(TIFFSetField(tif, TIFFTAG_GEOPIXELSCALE, 3, scale) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_GEOTIEPOINTS, 6, tiepoints) == 1);

    GTIF *gtif = GTIFNew(tif);
    CHECK(gtif != NULL);
    CHECK(GTIFKeySet(gtif, GTModelTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)ModelTypeProjected) == 1);
    CHECK(GTIFKeySet(gtif, GTRasterTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)RasterPixelIsArea) == 1);
    CHECK(GTIFKeySet(gtif, GTCitationGeoKey, TYPE_ASCII, 0,
                     "UTM Zone 10N Test") == 1);
    CHECK(GTIFKeySet(gtif, ProjectedCSTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)PCS_WGS84_UTM_zone_10N) == 1);
    CHECK(GTIFKeySet(gtif, PCSCitationGeoKey, TYPE_ASCII, 0,
                     "WGS 84 / UTM zone 10N") == 1);
    CHECK(GTIFKeySet(gtif, ProjLinearUnitsGeoKey, TYPE_SHORT, 1,
                     (unsigned short)Linear_Meter) == 1);

    CHECK(write_pattern_scanlines(tif) == 0);
    CHECK(GTIFWriteKeys(gtif) == 1);
    GTIFFree(gtif);
    XTIFFClose(tif);
    return 0;
}

static int verify_utm(const char *path) {
    TIFF *tif = XTIFFOpen(path, "r");
    CHECK(tif != NULL);

    uint16_t count = 0;
    double *scale = NULL;
    double *tie = NULL;
    CHECK(TIFFGetField(tif, TIFFTAG_GEOPIXELSCALE, &count, &scale) == 1);
    CHECK(count == 3);
    CHECK(scale != NULL);
    CHECK_NEAR(scale[0], 10.0, 1e-9);
    CHECK_NEAR(scale[1], 10.0, 1e-9);
    CHECK_NEAR(scale[2], 0.0, 1e-9);

    count = 0;
    CHECK(TIFFGetField(tif, TIFFTAG_GEOTIEPOINTS, &count, &tie) == 1);
    CHECK(count == 6);
    CHECK(tie != NULL);
    CHECK_NEAR(tie[3], 500000.0, 1e-9);
    CHECK_NEAR(tie[4], 4200000.0, 1e-9);

    GTIF *gtif = GTIFNew(tif);
    CHECK(gtif != NULL);

    unsigned short model = 0;
    unsigned short raster = 0;
    unsigned short pcs = 0;
    unsigned short units = 0;
    char cit[128] = {0};

    CHECK(GTIFKeyGet(gtif, GTModelTypeGeoKey, &model, 0, 1) == 1);
    CHECK(model == ModelTypeProjected);
    CHECK(GTIFKeyGet(gtif, GTRasterTypeGeoKey, &raster, 0, 1) == 1);
    CHECK(raster == RasterPixelIsArea);
    CHECK(GTIFKeyGet(gtif, ProjectedCSTypeGeoKey, &pcs, 0, 1) == 1);
    CHECK(pcs == PCS_WGS84_UTM_zone_10N);
    CHECK(GTIFKeyGet(gtif, ProjLinearUnitsGeoKey, &units, 0, 1) == 1);
    CHECK(units == Linear_Meter);
    CHECK(GTIFKeyGetASCII(gtif, GTCitationGeoKey, cit, sizeof(cit)) > 0);
    CHECK(strcmp(cit, "UTM Zone 10N Test") == 0);

    GTIFDefn defn;
    memset(&defn, 0, sizeof(defn));
    CHECK(GTIFGetDefn(gtif, &defn) == 1);
    CHECK(defn.DefnSet == 1);
    CHECK(defn.Model == ModelTypeProjected);
    CHECK(defn.PCS == PCS_WGS84_UTM_zone_10N);
    CHECK(defn.UOMLength == Linear_Meter);
    CHECK_NEAR(defn.UOMLengthInMeters, 1.0, 1e-9);
    CHECK(defn.MapSys == MapSys_UTM_North);
    CHECK(defn.Zone == 10);

    double x = 10.5;
    double y = 20.5;
    CHECK(GTIFImageToPCS(gtif, &x, &y) == 1);
    CHECK_NEAR(x, 500105.0, 1e-9);
    CHECK_NEAR(y, 4199795.0, 1e-9);
    CHECK(GTIFPCSToImage(gtif, &x, &y) == 1);
    CHECK_NEAR(x, 10.5, 1e-9);
    CHECK_NEAR(y, 20.5, 1e-9);

    CHECK(verify_pattern_scanlines(tif) == 0);

    GTIFFree(gtif);
    XTIFFClose(tif);
    return 0;
}

/* =========================================================================
 * Geographic EPSG:4326 (GeoTransMatrix + Double GeoKey params)
 * ========================================================================= */

static int write_geo(const char *path) {
    TIFF *tif = XTIFFOpen(path, "w");
    CHECK(tif != NULL);
    CHECK(setup_common_tiff_tags(tif) == 0);

    double matrix[16] = {
        0.01,  0.0,   0.0, -122.5,
        0.0,  -0.01,  0.0,   38.0,
        0.0,   0.0,   0.0,    0.0,
        0.0,   0.0,   0.0,    1.0
    };
    CHECK(TIFFSetField(tif, TIFFTAG_GEOTRANSMATRIX, 16, matrix) == 1);

    GTIF *gtif = GTIFNew(tif);
    CHECK(gtif != NULL);
    CHECK(GTIFKeySet(gtif, GTModelTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)ModelTypeGeographic) == 1);
    CHECK(GTIFKeySet(gtif, GTRasterTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)RasterPixelIsPoint) == 1);
    CHECK(GTIFKeySet(gtif, GeographicTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)GCS_WGS_84) == 1);
    CHECK(GTIFKeySet(gtif, GeogCitationGeoKey, TYPE_ASCII, 0,
                     "WGS 84 Geographic") == 1);
    CHECK(GTIFKeySet(gtif, GeogAngularUnitsGeoKey, TYPE_SHORT, 1,
                     (unsigned short)Angular_Degree) == 1);
    CHECK(GTIFKeySet(gtif, GeogSemiMajorAxisGeoKey, TYPE_DOUBLE, 1,
                     6378137.0) == 1);
    CHECK(GTIFKeySet(gtif, GeogInvFlatteningGeoKey, TYPE_DOUBLE, 1,
                     298.257223563) == 1);

    CHECK(write_pattern_scanlines(tif) == 0);
    CHECK(GTIFWriteKeys(gtif) == 1);
    GTIFFree(gtif);
    XTIFFClose(tif);
    return 0;
}

static int verify_geo(const char *path) {
    TIFF *tif = XTIFFOpen(path, "r");
    CHECK(tif != NULL);

    uint16_t count = 0;
    double *matrix = NULL;
    CHECK(TIFFGetField(tif, TIFFTAG_GEOTRANSMATRIX, &count, &matrix) == 1);
    CHECK(count == 16);
    CHECK(matrix != NULL);
    CHECK_NEAR(matrix[0], 0.01, 1e-12);
    CHECK_NEAR(matrix[3], -122.5, 1e-12);
    CHECK_NEAR(matrix[5], -0.01, 1e-12);
    CHECK_NEAR(matrix[7], 38.0, 1e-12);

    GTIF *gtif = GTIFNew(tif);
    CHECK(gtif != NULL);

    unsigned short model = 0;
    unsigned short raster = 0;
    unsigned short gcs = 0;
    unsigned short ang_units = 0;
    double semi_major = 0.0;
    double inv_flat = 0.0;
    char cit[128] = {0};

    CHECK(GTIFKeyGet(gtif, GTModelTypeGeoKey, &model, 0, 1) == 1);
    CHECK(model == ModelTypeGeographic);
    CHECK(GTIFKeyGet(gtif, GTRasterTypeGeoKey, &raster, 0, 1) == 1);
    CHECK(raster == RasterPixelIsPoint);
    CHECK(GTIFKeyGet(gtif, GeographicTypeGeoKey, &gcs, 0, 1) == 1);
    CHECK(gcs == GCS_WGS_84);
    CHECK(GTIFKeyGet(gtif, GeogAngularUnitsGeoKey, &ang_units, 0, 1) == 1);
    CHECK(ang_units == Angular_Degree);
    CHECK(GTIFKeyGetASCII(gtif, GeogCitationGeoKey, cit, sizeof(cit)) > 0);
    CHECK(strcmp(cit, "WGS 84 Geographic") == 0);
    CHECK(GTIFKeyGetDOUBLE(gtif, GeogSemiMajorAxisGeoKey, &semi_major, 0, 1) == 1);
    CHECK_NEAR(semi_major, 6378137.0, 1e-6);
    CHECK(GTIFKeyGetDOUBLE(gtif, GeogInvFlatteningGeoKey, &inv_flat, 0, 1) == 1);
    CHECK_NEAR(inv_flat, 298.257223563, 1e-9);

    GTIFDefn defn;
    memset(&defn, 0, sizeof(defn));
    CHECK(GTIFGetDefn(gtif, &defn) == 1);
    CHECK(defn.DefnSet == 1);
    CHECK(defn.Model == ModelTypeGeographic);
    CHECK(defn.GCS == GCS_WGS_84);
    CHECK(defn.UOMAngle == Angular_Degree);
    CHECK_NEAR(defn.SemiMajor, 6378137.0, 1e-3);

    double x = 10.0;
    double y = 20.0;
    CHECK(GTIFImageToPCS(gtif, &x, &y) == 1);
    CHECK_NEAR(x, -122.4, 1e-9);
    CHECK_NEAR(y, 37.8, 1e-9);
    CHECK(GTIFPCSToImage(gtif, &x, &y) == 1);
    CHECK_NEAR(x, 10.0, 1e-9);
    CHECK_NEAR(y, 20.0, 1e-9);

    CHECK(verify_pattern_scanlines(tif) == 0);

    GTIFFree(gtif);
    XTIFFClose(tif);
    return 0;
}

/* =========================================================================
 * XTIFFClientOpen memory round-trip with custom TransverseMercator params
 * ========================================================================= */

static int test_client_open_memory(void) {
    MemStream ms;
    memset(&ms, 0, sizeof(ms));

    TIFF *wtif = XTIFFClientOpen("mem_geotiff.tif", "w", (thandle_t)&ms,
                                 mem_read, mem_write, mem_seek, mem_close,
                                 mem_size, mem_map, mem_unmap);
    CHECK(wtif != NULL);
    CHECK(setup_common_tiff_tags(wtif) == 0);

    double scale[3] = {25.0, 25.0, 0.0};
    double tie[6] = {0.0, 0.0, 0.0, 400000.0, 4500000.0, 0.0};
    CHECK(TIFFSetField(wtif, TIFFTAG_GEOPIXELSCALE, 3, scale) == 1);
    CHECK(TIFFSetField(wtif, TIFFTAG_GEOTIEPOINTS, 6, tie) == 1);

    GTIF *wgtif = GTIFNew(wtif);
    CHECK(wgtif != NULL);
    CHECK(GTIFKeySet(wgtif, GTModelTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)ModelTypeProjected) == 1);
    CHECK(GTIFKeySet(wgtif, GTRasterTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)RasterPixelIsArea) == 1);
    CHECK(GTIFKeySet(wgtif, GTCitationGeoKey, TYPE_ASCII, 0,
                     "Memory Stream GeoTIFF") == 1);
    CHECK(GTIFKeySet(wgtif, ProjectedCSTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)KvUserDefined) == 1);
    CHECK(GTIFKeySet(wgtif, ProjectionGeoKey, TYPE_SHORT, 1,
                     (unsigned short)KvUserDefined) == 1);
    CHECK(GTIFKeySet(wgtif, ProjCoordTransGeoKey, TYPE_SHORT, 1,
                     (unsigned short)CT_TransverseMercator) == 1);
    CHECK(GTIFKeySet(wgtif, GeographicTypeGeoKey, TYPE_SHORT, 1,
                     (unsigned short)GCS_WGS_84) == 1);
    CHECK(GTIFKeySet(wgtif, ProjLinearUnitsGeoKey, TYPE_SHORT, 1,
                     (unsigned short)Linear_Meter) == 1);
    CHECK(GTIFKeySet(wgtif, ProjNatOriginLatGeoKey, TYPE_DOUBLE, 1, 0.0) == 1);
    CHECK(GTIFKeySet(wgtif, ProjNatOriginLongGeoKey, TYPE_DOUBLE, 1, -123.0) == 1);
    CHECK(GTIFKeySet(wgtif, ProjScaleAtNatOriginGeoKey, TYPE_DOUBLE, 1, 0.9996) == 1);
    CHECK(GTIFKeySet(wgtif, ProjFalseEastingGeoKey, TYPE_DOUBLE, 1, 500000.0) == 1);
    CHECK(GTIFKeySet(wgtif, ProjFalseNorthingGeoKey, TYPE_DOUBLE, 1, 0.0) == 1);

    CHECK(write_pattern_scanlines(wtif) == 0);
    CHECK(GTIFWriteKeys(wgtif) == 1);
    GTIFFree(wgtif);
    XTIFFClose(wtif);
    CHECK(ms.close_calls == 1);
    CHECK(ms.len > 100);

    ms.pos = 0;
    TIFF *rtif = XTIFFClientOpen("mem_geotiff.tif", "r", (thandle_t)&ms,
                                 mem_read, mem_write, mem_seek, mem_close,
                                 mem_size, mem_map, mem_unmap);
    CHECK(rtif != NULL);

    GTIF *rgtif = GTIFNew(rtif);
    CHECK(rgtif != NULL);

    double false_easting = 0.0;
    double nat_long = 0.0;
    char cit[128] = {0};
    CHECK(GTIFKeyGetASCII(rgtif, GTCitationGeoKey, cit, sizeof(cit)) > 0);
    CHECK(strcmp(cit, "Memory Stream GeoTIFF") == 0);
    CHECK(GTIFKeyGetDOUBLE(rgtif, ProjFalseEastingGeoKey, &false_easting, 0, 1) == 1);
    CHECK_NEAR(false_easting, 500000.0, 1e-9);
    CHECK(GTIFKeyGetDOUBLE(rgtif, ProjNatOriginLongGeoKey, &nat_long, 0, 1) == 1);
    CHECK_NEAR(nat_long, -123.0, 1e-9);

    GTIFDefn defn;
    memset(&defn, 0, sizeof(defn));
    CHECK(GTIFGetDefn(rgtif, &defn) == 1);
    CHECK(defn.DefnSet == 1);
    CHECK(defn.CTProjection == CT_TransverseMercator);
    CHECK(defn.nParms >= 5);

    double x = 4.0;
    double y = 8.0;
    CHECK(GTIFImageToPCS(rgtif, &x, &y) == 1);
    CHECK_NEAR(x, 400100.0, 1e-9);
    CHECK_NEAR(y, 4499800.0, 1e-9);
    CHECK(GTIFPCSToImage(rgtif, &x, &y) == 1);
    CHECK_NEAR(x, 4.0, 1e-9);
    CHECK_NEAR(y, 8.0, 1e-9);

    CHECK(verify_pattern_scanlines(rtif) == 0);

    GTIFFree(rgtif);
    XTIFFClose(rtif);
    CHECK(ms.close_calls == 2);
    free(ms.data);
    return 0;
}

static void usage(const char *prog) {
    fprintf(stderr,
            "Usage:\n"
            "  %s write-utm <out.tif>\n"
            "  %s verify-utm <in.tif>\n"
            "  %s write-geo <out.tif>\n"
            "  %s verify-geo <in.tif>\n"
            "  %s test-mem\n",
            prog, prog, prog, prog, prog);
}

int main(int argc, char **argv) {
    if (argc < 2) {
        usage(argv[0]);
        return 2;
    }
    const char *cmd = argv[1];
    if (strcmp(cmd, "write-utm") == 0 && argc == 3) {
        return write_utm(argv[2]);
    }
    if (strcmp(cmd, "verify-utm") == 0 && argc == 3) {
        return verify_utm(argv[2]);
    }
    if (strcmp(cmd, "write-geo") == 0 && argc == 3) {
        return write_geo(argv[2]);
    }
    if (strcmp(cmd, "verify-geo") == 0 && argc == 3) {
        return verify_geo(argv[2]);
    }
    if (strcmp(cmd, "test-mem") == 0 && argc == 2) {
        return test_client_open_memory();
    }
    usage(argv[0]);
    return 2;
}
