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

// Faithful C++17 downstream consumer harness modeling VisionWorkbench
// `src/vw/FileIO/DiskImageResourceTIFF.cc`.

#define _POSIX_C_SOURCE 200809L

#include "tiffio.hxx"

#include <algorithm>
#include <array>
#include <cinttypes>
#include <cstdarg>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <sstream>
#include <stdexcept>
#include <string>
#include <unistd.h>
#include <vector>

namespace {

#define CHECK(cond)                                                                                \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            std::fprintf(stderr, "vw_harness CHECK FAILED at %s:%d: %s\n", __FILE__, __LINE__,     \
                         #cond);                                                                   \
            std::abort();                                                                          \
        }                                                                                          \
    } while (0)

// =========================================================================
// Deterministic 64-bit FNV-1a and CRC64-ECMA hashers
// =========================================================================

struct HashState {
    uint64_t fnv = 14695981039346656037ULL;
    uint64_t crc = 0ULL;

    void feed_bytes(const void *ptr, std::size_t len) {
        static const std::array<uint64_t, 256> table = []() {
            std::array<uint64_t, 256> t{};
            const uint64_t poly = 0xC96C5795D7870F42ULL;
            for (uint64_t i = 0; i < 256; i++) {
                uint64_t c = i;
                for (int b = 0; b < 8; b++) {
                    c = (c & 1ULL) ? ((c >> 1) ^ poly) : (c >> 1);
                }
                t[i] = c;
            }
            return t;
        }();
        const auto *bytes = static_cast<const uint8_t *>(ptr);
        for (std::size_t i = 0; i < len; i++) {
            uint8_t b = bytes[i];
            fnv ^= b;
            fnv *= 1099511628211ULL;
            crc = table[(crc ^ b) & 0xFFU] ^ (crc >> 8);
        }
    }

    template <typename T>
    void feed_pod(const T &val) {
        feed_bytes(&val, sizeof(T));
    }

    void feed_u16_le(uint16_t v) {
        uint8_t b[2] = {static_cast<uint8_t>(v & 0xFFU), static_cast<uint8_t>((v >> 8) & 0xFFU)};
        feed_bytes(b, 2);
    }

    void feed_u32_le(uint32_t v) {
        uint8_t b[4] = {
            static_cast<uint8_t>(v & 0xFFU),
            static_cast<uint8_t>((v >> 8) & 0xFFU),
            static_cast<uint8_t>((v >> 16) & 0xFFU),
            static_cast<uint8_t>((v >> 24) & 0xFFU),
        };
        feed_bytes(b, 4);
    }

    void feed_cstr(const char *s) {
        if (s) {
            feed_bytes(s, std::strlen(s) + 1U);
        } else {
            uint8_t z = 0;
            feed_bytes(&z, 1);
        }
    }
};

void emit_hash(const char *name, const HashState &hs) {
    std::printf("HASH vw:%s fnv1a=%016" PRIx64 " crc64=%016" PRIx64 "\n", name, hs.fnv, hs.crc);
}

// =========================================================================
// RAII Workdir & TIFF Handle Management
// =========================================================================

struct ScopedWorkDir {
    std::string dir;
    bool own = false;
    std::vector<std::string> files;

    explicit ScopedWorkDir(const char *arg_dir) {
        if (arg_dir && arg_dir[0] != '\0') {
            dir = arg_dir;
            own = false;
            return;
        }
        const char *base = std::getenv("TEST_WORK_DIR");
        if (base && base[0] != '\0') {
            dir = base;
            own = false;
            return;
        }
        const char *tmp = std::getenv("TMPDIR");
        if (!tmp || tmp[0] == '\0') {
            tmp = "/tmp";
        }
        char tmpl[512];
        int n = std::snprintf(tmpl, sizeof(tmpl), "%s/vw_harness.XXXXXX", tmp);
        CHECK(n > 0 && static_cast<std::size_t>(n) < sizeof(tmpl));
        char *made = mkdtemp(tmpl);
        CHECK(made != nullptr);
        dir = made;
        own = true;
    }

    std::string path_for(const char *name) {
        std::string p = dir + "/" + name;
        files.push_back(p);
        return p;
    }

    ~ScopedWorkDir() {
        for (const auto &f : files) {
            unlink(f.c_str());
        }
        if (own && !dir.empty()) {
            rmdir(dir.c_str());
        }
    }
};

struct TiffDeleter {
    void operator()(TIFF *t) const {
        if (t) {
            TIFFClose(t);
        }
    }
};
using UniqueTiff = std::unique_ptr<TIFF, TiffDeleter>;

// =========================================================================
// VisionWorkbench-style C++ Exception Error Handler & Warning Suppression
// =========================================================================

struct VwIOErr : public std::runtime_error {
    std::string module;
    VwIOErr(const std::string &mod, const std::string &msg)
        : std::runtime_error(mod + ": " + msg), module(mod) {}
};

void vw_throwing_error_handler(const char *module, const char *fmt, va_list ap) {
    char buf[1024];
    std::vsnprintf(buf, sizeof(buf), fmt ? fmt : "", ap);
    throw VwIOErr(module ? module : "TIFF", buf);
}

void vw_silent_warning_handler(const char *, const char *, va_list) {}

struct ScopedVwHandlers {
    TIFFErrorHandler prev_err;
    TIFFErrorHandler prev_warn;

    ScopedVwHandlers()
        : prev_err(TIFFSetErrorHandler(vw_throwing_error_handler)),
          prev_warn(TIFFSetWarningHandler(vw_silent_warning_handler)) {}

    ~ScopedVwHandlers() {
        (void)TIFFSetErrorHandler(prev_err);
        (void)TIFFSetWarningHandler(prev_warn);
    }
};

// =========================================================================
// GeoTIFF / GDAL / VW Custom Tag Extender (TIFFMergeFieldInfo + TIFFSetTagExtender)
// =========================================================================

constexpr uint32_t VW_TIFFTAG_GEOPIXELSCALE = 33550U;
constexpr uint32_t VW_TIFFTAG_GEOTIEPOINTS = 33922U;
constexpr uint32_t VW_TIFFTAG_GEOTRANSMATRIX = 34264U;
constexpr uint32_t VW_TIFFTAG_GEOKEYDIRECTORY = 34735U;
constexpr uint32_t VW_TIFFTAG_GEODOUBLEPARAMS = 34736U;
constexpr uint32_t VW_TIFFTAG_GEOASCIIPARAMS = 34737U;
constexpr uint32_t VW_TIFFTAG_GDAL_METADATA = 42112U;
constexpr uint32_t VW_TIFFTAG_GDAL_NODATA = 42113U;
constexpr uint32_t VW_TIFFTAG_CUSTOM_STATS = 65001U;

TIFFExtendProc g_parent_extender = nullptr;

void vw_tag_extender(TIFF *tif) {
    static const TIFFFieldInfo vw_fields[] = {
        {VW_TIFFTAG_GEOPIXELSCALE, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_DOUBLE, FIELD_CUSTOM, 1, 1,
         const_cast<char *>("GeoPixelScale")},
        {VW_TIFFTAG_GEOTIEPOINTS, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_DOUBLE, FIELD_CUSTOM, 1, 1,
         const_cast<char *>("GeoTiePoints")},
        {VW_TIFFTAG_GEOTRANSMATRIX, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_DOUBLE, FIELD_CUSTOM, 1, 1,
         const_cast<char *>("GeoTransformationMatrix")},
        {VW_TIFFTAG_GEOKEYDIRECTORY, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_SHORT, FIELD_CUSTOM, 1, 1,
         const_cast<char *>("GeoKeyDirectory")},
        {VW_TIFFTAG_GEODOUBLEPARAMS, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_DOUBLE, FIELD_CUSTOM, 1, 1,
         const_cast<char *>("GeoDoubleParams")},
        {VW_TIFFTAG_GEOASCIIPARAMS, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_ASCII, FIELD_CUSTOM, 1, 0,
         const_cast<char *>("GeoASCIIParams")},
        {VW_TIFFTAG_GDAL_METADATA, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_ASCII, FIELD_CUSTOM, 1, 0,
         const_cast<char *>("GDALMetadata")},
        {VW_TIFFTAG_GDAL_NODATA, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_ASCII, FIELD_CUSTOM, 1, 0,
         const_cast<char *>("GDALNoDataValue")},
        {VW_TIFFTAG_CUSTOM_STATS, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_DOUBLE, FIELD_CUSTOM, 1, 1,
         const_cast<char *>("VWImageStats")},
    };
    (void)TIFFMergeFieldInfo(
        tif, vw_fields, static_cast<uint32_t>(sizeof(vw_fields) / sizeof(vw_fields[0])));
    if (g_parent_extender != nullptr) {
        g_parent_extender(tif);
    }
}

struct ScopedTagExtender {
    TIFFExtendProc prev;
    ScopedTagExtender() : prev(TIFFSetTagExtender(vw_tag_extender)) { g_parent_extender = prev; }
    ~ScopedTagExtender() {
        (void)TIFFSetTagExtender(prev);
        g_parent_extender = nullptr;
    }
};

// =========================================================================
// Test 1: Exception Unwind & Warning Suppression
// =========================================================================

void test_exception_unwind_and_warnings(ScopedWorkDir &wd) {
    HashState hs;

    // 1a. Throw VwIOErr across TIFFOpen on missing file
    bool caught_open = false;
    try {
        std::string missing = wd.dir + "/missing_vw_image.tif";
        UniqueTiff t(TIFFOpen(missing.c_str(), "r"));
    } catch (const VwIOErr &e) {
        caught_open = (e.what() != nullptr && std::strlen(e.what()) > 0U);
    }
    CHECK(caught_open);
    hs.feed_u16_le(caught_open ? 1U : 0U);

    // 1b. Warning suppression does not throw and keeps state clean
    TIFFWarning("vw_test", "suppressed warning %d", 123);

    // 1c. Throw VwIOErr out of open handle (out-of-range tile & strip read) with RAII close
    std::string p = wd.path_for("vw_unwind.tif");
    {
        UniqueTiff wt(TIFFOpen(p.c_str(), "w"));
        CHECK(wt != nullptr);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, 16U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_TILEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_TILELENGTH, 16U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_NONE) == 1);
        std::vector<uint8_t> tile(256, 42);
        CHECK(TIFFWriteEncodedTile(wt.get(), 0U, tile.data(), 256) == 256);
        CHECK(TIFFWriteDirectory(wt.get()) == 1);
    }

    bool caught_tile = false;
    {
        UniqueTiff rt(TIFFOpen(p.c_str(), "r"));
        CHECK(rt != nullptr);
        std::vector<uint8_t> buf(256, 0);
        try {
            (void)TIFFReadEncodedTile(rt.get(), 99999U, buf.data(), 256);
        } catch (const VwIOErr &e) {
            caught_tile = (std::strlen(e.what()) > 0U);
        }
    }
    CHECK(caught_tile);
    hs.feed_u16_le(caught_tile ? 1U : 0U);

    // Also test strip OOB throw across extern "C-unwind"
    std::string p2 = wd.path_for("vw_unwind_strip.tif");
    {
        UniqueTiff wt(TIFFOpen(p2.c_str(), "w"));
        CHECK(wt != nullptr);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, 8U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, 4U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, 4U) == 1);
        uint8_t strip[32] = {0};
        CHECK(TIFFWriteEncodedStrip(wt.get(), 0U, strip, 32) == 32);
        CHECK(TIFFWriteDirectory(wt.get()) == 1);
    }

    bool caught_strip = false;
    {
        UniqueTiff rt(TIFFOpen(p2.c_str(), "r"));
        CHECK(rt != nullptr);
        uint8_t buf[32] = {0};
        try {
            (void)TIFFReadEncodedStrip(rt.get(), 99999U, buf, 32);
        } catch (const VwIOErr &e) {
            caught_strip = (std::strlen(e.what()) > 0U);
        }
    }
    CHECK(caught_strip);
    hs.feed_u16_le(caught_strip ? 1U : 0U);

    emit_hash("exception_unwind_and_warnings", hs);
}

// =========================================================================
// Pattern generators & Block Random-Access Runner
// =========================================================================

template <typename T>
T vw_sample(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed);

template <>
uint8_t vw_sample<uint8_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return static_cast<uint8_t>((x * 13U + y * 29U + ch * 47U + seed) & 0xFFU);
}

template <>
uint16_t vw_sample<uint16_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return static_cast<uint16_t>((x * 751U + y * 1597U + ch * 3301U + seed * 19U) & 0xFFFFU);
}

template <>
int16_t vw_sample<int16_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    int32_t v = static_cast<int32_t>((x * 911U + y * 1217U + ch * 2411U + seed) & 0xFFFFU) - 32768;
    return static_cast<int16_t>(v);
}

template <>
uint32_t vw_sample<uint32_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return (x * 2654435761U) ^ (y * 1597334677U) ^ (static_cast<uint32_t>(ch) * 40503U) ^ seed;
}

template <>
float vw_sample<float>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return 0.25f * static_cast<float>((x * 11U + y * 17U + ch * 7U + seed) % 199U) - 16.5f;
}

template <>
double vw_sample<double>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return 0.0625 * static_cast<double>((x * 19U + y * 23U + ch * 13U + seed) % 397U) - 9.125;
}

template <typename T>
void write_geotiff_gdal_tags(TIFF *tif, uint32_t seed) {
    static const double pixel_scale[3] = {10.5, 10.5, 0.0};
    static const double tiepoints[6] = {0.0, 0.0, 0.0, 440720.0, 3751320.0, 0.0};
    static const uint16_t geo_keys[16] = {
        1, 1, 0, 3,
        1024, 0, 1, 1,
        1025, 0, 1, 1,
        3072, 0, 1, 32611,
    };
    static const double geo_doubles[2] = {6378137.0, 298.257223563};
    static const double trans_matrix[16] = {
        10.5, 0.0, 0.0, 440720.0,
        0.0, -10.5, 0.0, 3751320.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    };
    const char *geo_ascii = "WGS 84 / UTM zone 11N|";
    const char *gdal_meta = "<GDALMetadata><Item name=\"VW_TEST\">ok</Item></GDALMetadata>";
    const char *gdal_nodata = "-9999.0";
    double stats[3] = {-10.0 + static_cast<double>(seed), 255.0, 42.5};

    CHECK(TIFFSetField(tif, VW_TIFFTAG_GEOPIXELSCALE, 3U, pixel_scale) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_GEOTIEPOINTS, 6U, tiepoints) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_GEOTRANSMATRIX, 16U, trans_matrix) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_GEOKEYDIRECTORY, 16U, geo_keys) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_GEODOUBLEPARAMS, 2U, geo_doubles) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_GEOASCIIPARAMS, geo_ascii) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_GDAL_METADATA, gdal_meta) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_GDAL_NODATA, gdal_nodata) == 1);
    CHECK(TIFFSetField(tif, VW_TIFFTAG_CUSTOM_STATS, 3U, stats) == 1);
}

void read_and_hash_geotiff_gdal_tags(TIFF *tif, HashState &hs) {
    uint16_t cnt16 = 0;
    double *dptr = nullptr;
    uint16_t *sptr = nullptr;
    const char *cstr = nullptr;

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GEOPIXELSCALE, &cnt16, &dptr) == 1 && cnt16 == 3U);
    hs.feed_bytes(dptr, 3U * sizeof(double));

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GEOTIEPOINTS, &cnt16, &dptr) == 1 && cnt16 == 6U);
    hs.feed_bytes(dptr, 6U * sizeof(double));

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GEOTRANSMATRIX, &cnt16, &dptr) == 1 && cnt16 == 16U);
    hs.feed_bytes(dptr, 16U * sizeof(double));

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GEOKEYDIRECTORY, &cnt16, &sptr) == 1 && cnt16 == 16U);
    for (uint16_t i = 0; i < cnt16; i++) {
        hs.feed_u16_le(sptr[i]);
    }

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GEODOUBLEPARAMS, &cnt16, &dptr) == 1 && cnt16 == 2U);
    hs.feed_bytes(dptr, 2U * sizeof(double));

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GEOASCIIPARAMS, &cstr) == 1);
    hs.feed_cstr(cstr);

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GDAL_METADATA, &cstr) == 1);
    hs.feed_cstr(cstr);

    CHECK(TIFFGetField(tif, VW_TIFFTAG_GDAL_NODATA, &cstr) == 1);
    hs.feed_cstr(cstr);

    CHECK(TIFFGetField(tif, VW_TIFFTAG_CUSTOM_STATS, &cnt16, &dptr) == 1 && cnt16 == 3U);
    hs.feed_bytes(dptr, 3U * sizeof(double));
}

template <typename T>
void run_block_case(ScopedWorkDir &wd, const char *case_name, const char *open_mode, bool tiled,
                    uint32_t w, uint32_t h, uint16_t spp, uint16_t planar, uint16_t comp,
                    uint16_t pred, uint16_t sf, bool with_geo_tags, uint32_t seed) {
    std::string path = wd.path_for((std::string(case_name) + ".tif").c_str());
    const uint16_t bps = static_cast<uint16_t>(sizeof(T) * 8U);
    const uint32_t tw = 16U, tl = 16U, rps = 7U;
    const bool expect_bigtiff = (std::strchr(open_mode, '8') != nullptr);

    {
        UniqueTiff wt(TIFFOpen(path.c_str(), open_mode));
        CHECK(wt != nullptr);
        CHECK(TIFFIsBigTIFF(wt.get()) == (expect_bigtiff ? 1 : 0));
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, bps) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, spp) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC,
                           (spp >= 3U) ? PHOTOMETRIC_RGB : PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, planar) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLEFORMAT, sf) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, comp) == 1);
        if (pred != PREDICTOR_NONE) {
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PREDICTOR, pred) == 1);
        }
        if (with_geo_tags) {
            write_geotiff_gdal_tags<T>(wt.get(), seed);
        }

        if (tiled) {
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILEWIDTH, tw) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILELENGTH, tl) == 1);
            CHECK(TIFFWriteCheck(wt.get(), 1, "vw_harness") == 1);
            tmsize_t tsz = TIFFTileSize(wt.get());
            CHECK(tsz > 0);
            uint32_t n_tiles = TIFFNumberOfTiles(wt.get());
            uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
            struct TileCoord {
                uint32_t tx;
                uint32_t ty;
                uint16_t s;
                uint32_t idx;
            };
            std::vector<TileCoord> coords;
            for (uint16_t s = 0; s < planes; s++) {
                for (uint32_t ty = 0; ty < h; ty += tl) {
                    for (uint32_t tx = 0; tx < w; tx += tw) {
                        uint32_t idx = TIFFComputeTile(wt.get(), tx, ty, 0, s);
                        CHECK(idx < n_tiles);
                        coords.push_back(TileCoord{tx, ty, s, idx});
                    }
                }
            }
            CHECK(coords.size() == n_tiles);
            // Random-access write order: stride-permuted non-sequential tile order
            std::vector<std::size_t> order(coords.size());
            for (std::size_t i = 0; i < order.size(); i++) {
                order[i] = i;
            }
            std::reverse(order.begin(), order.end());
            uint32_t tile_ch = (planar == PLANARCONFIG_CONTIG) ? spp : 1U;
            std::vector<T> tbuf(static_cast<std::size_t>(tw) * tl * tile_ch, T(0));
            CHECK(static_cast<tmsize_t>(tbuf.size() * sizeof(T)) == tsz);

            for (std::size_t k : order) {
                const TileCoord &tc = coords[k];
                for (uint32_t r = 0; r < tl; r++) {
                    for (uint32_t c = 0; c < tw; c++) {
                        uint32_t gx = std::min(tc.tx + c, w - 1U);
                        uint32_t gy = std::min(tc.ty + r, h - 1U);
                        if (planar == PLANARCONFIG_CONTIG) {
                            for (uint16_t ch = 0; ch < spp; ch++) {
                                tbuf[(r * tw + c) * spp + ch] =
                                    vw_sample<T>(gx, gy, ch, seed);
                            }
                        } else {
                            tbuf[r * tw + c] = vw_sample<T>(gx, gy, tc.s, seed);
                        }
                    }
                }
                CHECK(TIFFWriteEncodedTile(wt.get(), tc.idx, tbuf.data(), tsz) == tsz);
            }
        } else {
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, rps) == 1);
            CHECK(TIFFWriteCheck(wt.get(), 0, "vw_harness") == 1);
            uint32_t n_strips = TIFFNumberOfStrips(wt.get());
            uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
            struct StripCoord {
                uint32_t y0;
                uint32_t rows;
                uint16_t s;
                uint32_t idx;
            };
            std::vector<StripCoord> coords;
            for (uint16_t s = 0; s < planes; s++) {
                for (uint32_t y0 = 0; y0 < h; y0 += rps) {
                    uint32_t idx = TIFFComputeStrip(wt.get(), y0, s);
                    CHECK(idx < n_strips);
                    coords.push_back(StripCoord{y0, std::min(rps, h - y0), s, idx});
                }
            }
            CHECK(coords.size() == n_strips);
            // Reverse strip write order to test random-access strip writes
            for (std::size_t i = coords.size(); i > 0; i--) {
                const StripCoord &sc = coords[i - 1U];
                uint32_t row_ch = (planar == PLANARCONFIG_CONTIG) ? spp : 1U;
                std::vector<T> sbuf(static_cast<std::size_t>(sc.rows) * w * row_ch, T(0));
                tmsize_t bytes = static_cast<tmsize_t>(sbuf.size() * sizeof(T));
                for (uint32_t r = 0; r < sc.rows; r++) {
                    uint32_t gy = sc.y0 + r;
                    for (uint32_t x = 0; x < w; x++) {
                        if (planar == PLANARCONFIG_CONTIG) {
                            for (uint16_t ch = 0; ch < spp; ch++) {
                                sbuf[(r * w + x) * spp + ch] = vw_sample<T>(x, gy, ch, seed);
                            }
                        } else {
                            sbuf[r * w + x] = vw_sample<T>(x, gy, sc.s, seed);
                        }
                    }
                }
                CHECK(TIFFWriteEncodedStrip(wt.get(), sc.idx, sbuf.data(), bytes) == bytes);
            }
        }
        CHECK(TIFFWriteDirectory(wt.get()) == 1);
    }

    HashState hs;
    {
        UniqueTiff rt(TIFFOpen(path.c_str(), "r"));
        CHECK(rt != nullptr);
        CHECK(TIFFIsBigTIFF(rt.get()) == (expect_bigtiff ? 1 : 0));
        hs.feed_u16_le(static_cast<uint16_t>(TIFFIsBigTIFF(rt.get())));
        if (with_geo_tags) {
            read_and_hash_geotiff_gdal_tags(rt.get(), hs);
        }
        if (tiled) {
            tmsize_t tsz = TIFFTileSize(rt.get());
            uint32_t n_tiles = TIFFNumberOfTiles(rt.get());
            std::vector<uint8_t> tbuf(static_cast<std::size_t>(tsz), 0);
            uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
            // Random-access reverse read by TIFFComputeTile
            for (int32_t s = static_cast<int32_t>(planes) - 1; s >= 0; s--) {
                for (uint32_t ty = 0; ty < h; ty += tl) {
                    for (uint32_t tx = 0; tx < w; tx += tw) {
                        uint32_t idx =
                            TIFFComputeTile(rt.get(), tx, ty, 0, static_cast<uint16_t>(s));
                        CHECK(idx < n_tiles);
                        tmsize_t got = TIFFReadEncodedTile(rt.get(), idx, tbuf.data(), tsz);
                        CHECK(got == tsz);
                        hs.feed_bytes(tbuf.data(), static_cast<std::size_t>(got));
                    }
                }
            }
        } else {
            uint32_t n_strips = TIFFNumberOfStrips(rt.get());
            tmsize_t max_ssz = TIFFStripSize(rt.get());
            std::vector<uint8_t> sbuf(static_cast<std::size_t>(max_ssz), 0);
            uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
            for (int32_t s = static_cast<int32_t>(planes) - 1; s >= 0; s--) {
                for (uint32_t y0 = 0; y0 < h; y0 += rps) {
                    uint32_t idx = TIFFComputeStrip(rt.get(), y0, static_cast<uint16_t>(s));
                    CHECK(idx < n_strips);
                    tmsize_t got = TIFFReadEncodedStrip(rt.get(), idx, sbuf.data(), max_ssz);
                    CHECK(got > 0);
                    hs.feed_bytes(sbuf.data(), static_cast<std::size_t>(got));
                }
            }
        }
    }
    emit_hash(case_name, hs);
}

// =========================================================================
// Test 3: TIFFStreamOpen (libtiffxx.so.6 std::stringstream block round-trip)
// =========================================================================

void test_stringstream_block_roundtrip() {
    // 3a. Tiled uint16 3-ch ADOBE_DEFLATE + PREDICTOR_HORIZONTAL via std::stringstream
    {
        std::stringstream ss(std::ios::in | std::ios::out | std::ios::binary);
        const uint32_t w = 32U, h = 24U, tw = 16U, tl = 16U;
        const uint16_t spp = 3U;

        {
            UniqueTiff wt(TIFFStreamOpen("vw_ss_tiled_w", static_cast<std::ostream *>(&ss)));
            CHECK(wt != nullptr);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILEWIDTH, tw) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILELENGTH, tl) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 16) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, spp) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_UINT) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_ADOBE_DEFLATE) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PREDICTOR, PREDICTOR_HORIZONTAL) == 1);
            write_geotiff_gdal_tags<uint16_t>(wt.get(), 77U);

            tmsize_t tsz = TIFFTileSize(wt.get());
            std::vector<uint16_t> tbuf(static_cast<std::size_t>(tw) * tl * spp);
            CHECK(static_cast<tmsize_t>(tbuf.size() * sizeof(uint16_t)) == tsz);
            for (uint32_t ty = 0; ty < h; ty += tl) {
                for (uint32_t tx = 0; tx < w; tx += tw) {
                    uint32_t idx = TIFFComputeTile(wt.get(), tx, ty, 0, 0);
                    for (uint32_t r = 0; r < tl; r++) {
                        for (uint32_t c = 0; c < tw; c++) {
                            for (uint16_t ch = 0; ch < spp; ch++) {
                                tbuf[(r * tw + c) * spp + ch] =
                                    vw_sample<uint16_t>(tx + c, ty + r, ch, 77U);
                            }
                        }
                    }
                    CHECK(TIFFWriteEncodedTile(wt.get(), idx, tbuf.data(), tsz) == tsz);
                }
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }

        ss.seekg(0, std::ios::beg);
        HashState hs;
        {
            UniqueTiff rt(TIFFStreamOpen("vw_ss_tiled_r", static_cast<std::istream *>(&ss)));
            CHECK(rt != nullptr);
            read_and_hash_geotiff_gdal_tags(rt.get(), hs);
            tmsize_t tsz = TIFFTileSize(rt.get());
            std::vector<uint8_t> tbuf(static_cast<std::size_t>(tsz));
            uint32_t n_tiles = TIFFNumberOfTiles(rt.get());
            for (uint32_t i = n_tiles; i > 0; i--) {
                tmsize_t got = TIFFReadEncodedTile(rt.get(), i - 1U, tbuf.data(), tsz);
                CHECK(got == tsz);
                hs.feed_bytes(tbuf.data(), static_cast<std::size_t>(got));
            }
        }
        emit_hash("sstream_tiled_u16_deflate_geo", hs);
    }

    // 3b. Striped float32 PLANARCONFIG_SEPARATE LZW + Predictor 3 via std::stringstream
    {
        std::stringstream ss(std::ios::in | std::ios::out | std::ios::binary);
        const uint32_t w = 21U, h = 13U, rps = 5U;
        const uint16_t spp = 3U;

        {
            UniqueTiff wt(TIFFStreamOpen("vw_ss_strip_w", static_cast<std::ostream *>(&ss)));
            CHECK(wt != nullptr);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 32) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, spp) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_SEPARATE) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_IEEEFP) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PREDICTOR, PREDICTOR_FLOATINGPOINT) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, rps) == 1);
            CHECK(TIFFWriteCheck(wt.get(), 0, "vw_harness") == 1);

            for (uint16_t s = 0; s < spp; s++) {
                for (uint32_t y0 = 0; y0 < h; y0 += rps) {
                    uint32_t rows = std::min(rps, h - y0);
                    uint32_t idx = TIFFComputeStrip(wt.get(), y0, s);
                    std::vector<float> sbuf(static_cast<std::size_t>(rows) * w);
                    for (uint32_t r = 0; r < rows; r++) {
                        for (uint32_t x = 0; x < w; x++) {
                            sbuf[r * w + x] = vw_sample<float>(x, y0 + r, s, 88U);
                        }
                    }
                    tmsize_t bytes = static_cast<tmsize_t>(sbuf.size() * sizeof(float));
                    CHECK(TIFFWriteEncodedStrip(wt.get(), idx, sbuf.data(), bytes) == bytes);
                }
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }

        ss.seekg(0, std::ios::beg);
        HashState hs;
        {
            UniqueTiff rt(TIFFStreamOpen("vw_ss_strip_r", static_cast<std::istream *>(&ss)));
            CHECK(rt != nullptr);
            tmsize_t max_ssz = TIFFStripSize(rt.get());
            std::vector<uint8_t> sbuf(static_cast<std::size_t>(max_ssz));
            uint32_t n_strips = TIFFNumberOfStrips(rt.get());
            for (uint32_t i = n_strips; i > 0; i--) {
                tmsize_t got = TIFFReadEncodedStrip(rt.get(), i - 1U, sbuf.data(), max_ssz);
                CHECK(got > 0);
                hs.feed_bytes(sbuf.data(), static_cast<std::size_t>(got));
            }
        }
        emit_hash("sstream_striped_f32_sep_lzw_p3", hs);
    }
}

} // namespace

int main(int argc, char **argv) {
    ScopedWorkDir wd((argc >= 2) ? argv[1] : nullptr);
    ScopedVwHandlers handlers;
    ScopedTagExtender extender;

    test_exception_unwind_and_warnings(wd);

    // Block random-access tile/strip matrix across types, planar configs, codecs, predictors 1-3,
    // BigTIFF ("w8"), and GeoTIFF/GDAL custom tags
    run_block_case<uint8_t>(wd, "u8_tiled_contig_packbits_p1", "w", true, 37U, 29U, 3U,
                            PLANARCONFIG_CONTIG, COMPRESSION_PACKBITS, PREDICTOR_NONE,
                            SAMPLEFORMAT_UINT, true, 1U);

    run_block_case<uint16_t>(wd, "u16_striped_sep_lzw_p2", "w", false, 29U, 21U, 3U,
                             PLANARCONFIG_SEPARATE, COMPRESSION_LZW, PREDICTOR_HORIZONTAL,
                             SAMPLEFORMAT_UINT, false, 2U);

    run_block_case<int16_t>(wd, "i16_tiled_sep_deflate_p2", "w", true, 35U, 25U, 3U,
                            PLANARCONFIG_SEPARATE, COMPRESSION_ADOBE_DEFLATE, PREDICTOR_HORIZONTAL,
                            SAMPLEFORMAT_INT, true, 3U);

    run_block_case<uint32_t>(wd, "u32_striped_contig_none_p1", "w", false, 25U, 19U, 1U,
                             PLANARCONFIG_CONTIG, COMPRESSION_NONE, PREDICTOR_NONE,
                             SAMPLEFORMAT_UINT, false, 4U);

    run_block_case<float>(wd, "f32_tiled_contig_deflate_p3", "w", true, 35U, 27U, 3U,
                          PLANARCONFIG_CONTIG, COMPRESSION_ADOBE_DEFLATE, PREDICTOR_FLOATINGPOINT,
                          SAMPLEFORMAT_IEEEFP, true, 5U);

    run_block_case<double>(wd, "f64_striped_sep_lzw_p3", "w", false, 23U, 17U, 2U,
                           PLANARCONFIG_SEPARATE, COMPRESSION_LZW, PREDICTOR_FLOATINGPOINT,
                           SAMPLEFORMAT_IEEEFP, false, 6U);

    // BigTIFF ("w8") tiled & striped block round-trips with GeoTIFF/GDAL tags
    run_block_case<float>(wd, "bigtiff_f32_tiled_sep_deflate_p3_geo", "w8", true, 33U, 25U, 3U,
                          PLANARCONFIG_SEPARATE, COMPRESSION_ADOBE_DEFLATE,
                          PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_IEEEFP, true, 7U);

    run_block_case<uint16_t>(wd, "bigtiff_u16_striped_contig_lzw_p2", "w8", false, 27U, 19U, 4U,
                             PLANARCONFIG_CONTIG, COMPRESSION_LZW, PREDICTOR_HORIZONTAL,
                             SAMPLEFORMAT_UINT, true, 8U);

    test_stringstream_block_roundtrip();

    return 0;
}
