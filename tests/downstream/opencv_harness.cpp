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

// Faithful C++17 downstream consumer harness modeling OpenCV
// `modules/imgcodecs/src/grfmt_tiff.cpp`.

#define _POSIX_C_SOURCE 200809L

#include "tiffio.h"

#include <algorithm>
#include <array>
#include <cinttypes>
#include <cmath>
#include <cstdarg>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <memory>
#include <string>
#include <unistd.h>
#include <vector>

namespace {

#define CHECK(cond)                                                                                \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            std::fprintf(stderr, "opencv_harness CHECK FAILED at %s:%d: %s\n", __FILE__,           \
                         __LINE__, #cond);                                                         \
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
            const uint64_t poly = 0xC96C5795D7870F42ULL; // ECMA-182 reflected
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

    void feed_u32_le(uint32_t v) {
        uint8_t b[4] = {
            static_cast<uint8_t>(v & 0xFFU),
            static_cast<uint8_t>((v >> 8) & 0xFFU),
            static_cast<uint8_t>((v >> 16) & 0xFFU),
            static_cast<uint8_t>((v >> 24) & 0xFFU),
        };
        feed_bytes(b, 4);
    }

    void feed_u16_le(uint16_t v) {
        uint8_t b[2] = {
            static_cast<uint8_t>(v & 0xFFU),
            static_cast<uint8_t>((v >> 8) & 0xFFU),
        };
        feed_bytes(b, 2);
    }
};

void emit_hash(const char *name, const HashState &hs) {
    std::printf("HASH opencv:%s fnv1a=%016" PRIx64 " crc64=%016" PRIx64 "\n", name, hs.fnv, hs.crc);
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
        int n = std::snprintf(tmpl, sizeof(tmpl), "%s/opencv_harness.XXXXXX", tmp);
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
// Scoped Error/Warning Handlers & ExtR Capture (grfmt_tiff.cpp pattern)
// =========================================================================

void quiet_handler(const char *, const char *, va_list) {}

struct ScopedTiffHandlers {
    TIFFErrorHandler prev_err;
    TIFFErrorHandler prev_warn;

    explicit ScopedTiffHandlers(TIFFErrorHandler err_h = quiet_handler,
                                TIFFErrorHandler warn_h = quiet_handler)
        : prev_err(TIFFSetErrorHandler(err_h)), prev_warn(TIFFSetWarningHandler(warn_h)) {}

    ~ScopedTiffHandlers() {
        (void)TIFFSetErrorHandler(prev_err);
        (void)TIFFSetWarningHandler(prev_warn);
    }
};

struct ExtRCapture {
    int err_calls = 0;
    int warn_calls = 0;
    bool userdata_matched = true;
    TIFF *expected_tif = nullptr;
    bool tif_matched = false;
    std::string last_err;
    std::string last_warn;
};

int ext_r_error_cb(TIFF *tif, void *user_data, const char *module, const char *fmt, va_list ap) {
    auto *cap = static_cast<ExtRCapture *>(user_data);
    if (!cap) {
        return 1;
    }
    cap->err_calls++;
    if (cap->expected_tif != nullptr && tif == cap->expected_tif) {
        cap->tif_matched = true;
    }
    char buf[512];
    std::vsnprintf(buf, sizeof(buf), fmt ? fmt : "", ap);
    cap->last_err = std::string(module ? module : "") + ":" + buf;
    return 1;
}

int ext_r_warn_cb(TIFF *tif, void *user_data, const char *module, const char *fmt, va_list ap) {
    auto *cap = static_cast<ExtRCapture *>(user_data);
    if (!cap) {
        return 1;
    }
    cap->warn_calls++;
    if (cap->expected_tif != nullptr && tif == cap->expected_tif) {
        cap->tif_matched = true;
    }
    char buf[512];
    std::vsnprintf(buf, sizeof(buf), fmt ? fmt : "", ap);
    cap->last_warn = std::string(module ? module : "") + ":" + buf;
    return 1;
}

// =========================================================================
// Memory Vector Stream for TIFFClientOpen (imdecode / imencode pattern)
// =========================================================================

struct VecStream {
    std::vector<uint8_t> *buf = nullptr;
    std::size_t pos = 0;
    bool writable = false;
    int close_calls = 0;
};

tmsize_t vec_read_proc(thandle_t fd, void *dst, tmsize_t size) {
    auto *vs = static_cast<VecStream *>(fd);
    if (!vs || !vs->buf || size < 0) {
        return -1;
    }
    if (size == 0 || vs->pos >= vs->buf->size()) {
        return 0;
    }
    std::size_t avail = vs->buf->size() - vs->pos;
    std::size_t take = std::min(avail, static_cast<std::size_t>(size));
    std::memcpy(dst, vs->buf->data() + vs->pos, take);
    vs->pos += take;
    return static_cast<tmsize_t>(take);
}

tmsize_t vec_write_proc(thandle_t fd, void *src, tmsize_t size) {
    auto *vs = static_cast<VecStream *>(fd);
    if (!vs || !vs->buf || !vs->writable || size < 0) {
        return -1;
    }
    if (size == 0) {
        return 0;
    }
    std::size_t need = vs->pos + static_cast<std::size_t>(size);
    if (need > vs->buf->size()) {
        vs->buf->resize(need, 0);
    }
    std::memcpy(vs->buf->data() + vs->pos, src, static_cast<std::size_t>(size));
    vs->pos = need;
    return size;
}

toff_t vec_seek_proc(thandle_t fd, toff_t off, int whence) {
    auto *vs = static_cast<VecStream *>(fd);
    if (!vs || !vs->buf) {
        return static_cast<toff_t>(-1);
    }
    int64_t base = 0;
    switch (whence) {
        case SEEK_SET:
            base = 0;
            break;
        case SEEK_CUR:
            base = static_cast<int64_t>(vs->pos);
            break;
        case SEEK_END:
            base = static_cast<int64_t>(vs->buf->size());
            break;
        default:
            return static_cast<toff_t>(-1);
    }
    int64_t soff = static_cast<int64_t>(off);
    if (whence == SEEK_SET && off > static_cast<toff_t>(std::numeric_limits<int64_t>::max())) {
        return static_cast<toff_t>(-1);
    }
    int64_t target = base + soff;
    if (target < 0) {
        return static_cast<toff_t>(-1);
    }
    if (!vs->writable && static_cast<std::size_t>(target) > vs->buf->size()) {
        return static_cast<toff_t>(-1);
    }
    if (vs->writable && static_cast<std::size_t>(target) > vs->buf->size()) {
        vs->buf->resize(static_cast<std::size_t>(target), 0);
    }
    vs->pos = static_cast<std::size_t>(target);
    return static_cast<toff_t>(target);
}

int vec_close_proc(thandle_t fd) {
    auto *vs = static_cast<VecStream *>(fd);
    if (vs) {
        vs->close_calls++;
    }
    return 0;
}

toff_t vec_size_proc(thandle_t fd) {
    auto *vs = static_cast<VecStream *>(fd);
    return (vs && vs->buf) ? static_cast<toff_t>(vs->buf->size()) : 0;
}

int vec_map_proc(thandle_t, void **, toff_t *) { return 0; }
void vec_unmap_proc(thandle_t, void *, toff_t) {}

UniqueTiff open_vec_write(VecStream &vs, std::vector<uint8_t> &buf, const char *name = "cv_mem_w") {
    buf.clear();
    vs = VecStream{&buf, 0, true, 0};
    return UniqueTiff(TIFFClientOpen(name, "w", &vs, vec_read_proc, vec_write_proc, vec_seek_proc,
                                     vec_close_proc, vec_size_proc, vec_map_proc, vec_unmap_proc));
}

UniqueTiff open_vec_read(VecStream &vs, std::vector<uint8_t> &buf, const char *name = "cv_mem_r",
                         TIFFOpenOptions *opts = nullptr) {
    vs = VecStream{&buf, 0, false, 0};
    return UniqueTiff(TIFFClientOpenExt(name, "rm", &vs, vec_read_proc, vec_write_proc,
                                        vec_seek_proc, vec_close_proc, vec_size_proc, vec_map_proc,
                                        vec_unmap_proc, opts));
}

// =========================================================================
// Test 1: Scoped handler silencing + ExtR capture check
// =========================================================================

void test_handlers_and_extr(ScopedWorkDir &wd) {
    // 1a. Global handler silencing via ScopedTiffHandlers (including nullptr handler)
    {
        ScopedTiffHandlers silence(nullptr, nullptr);
        std::vector<uint8_t> garbage = {'N', 'O', 'T', 'T', 'I', 'F', 'F', '!'};
        VecStream vs;
        UniqueTiff bad = open_vec_read(vs, garbage, "bad_silenced");
        CHECK(bad == nullptr);
    }

    // 1b. ExtR capture on open failure + in-handle error + unknown tag warning
    std::vector<uint8_t> good_mem;
    {
        VecStream vs;
        UniqueTiff wt = open_vec_write(vs, good_mem);
        CHECK(wt != nullptr);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, 4U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, 2U) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, 2U) == 1);
        // Register private tag 65123 only on writer handle so reader sees an unknown tag
        static const TIFFFieldInfo writer_only_field[1] = {
            {65123U, TIFF_VARIABLE, TIFF_VARIABLE, TIFF_SHORT, FIELD_CUSTOM, 1, 1,
             const_cast<char *>("OpenCVProbeAnon")},
        };
        CHECK(TIFFMergeFieldInfo(wt.get(), writer_only_field, 1U) == 0);
        uint16_t anon_val[2] = {11, 22};
        CHECK(TIFFSetField(wt.get(), 65123U, 2U, anon_val) == 1);
        uint8_t px[8] = {10, 20, 30, 40, 50, 60, 70, 80};
        CHECK(TIFFWriteEncodedStrip(wt.get(), 0U, px, 8) == 8);
        CHECK(TIFFWriteDirectory(wt.get()) == 1);
    }

    ExtRCapture cap;
    TIFFOpenOptions *opts = TIFFOpenOptionsAlloc();
    CHECK(opts != nullptr);
    TIFFOpenOptionsSetErrorHandlerExtR(opts, ext_r_error_cb, &cap);
    TIFFOpenOptionsSetWarningHandlerExtR(opts, ext_r_warn_cb, &cap);
    TIFFOpenOptionsSetWarnAboutUnknownTags(opts, 1);

    // Open-time ExtR error capture on truncated stream
    {
        std::vector<uint8_t> trunc_buf = {'I', 'I', '*', 0};
        VecStream vs;
        UniqueTiff bad = open_vec_read(vs, trunc_buf, "trunc_extr", opts);
        CHECK(bad == nullptr);
        CHECK(cap.err_calls >= 1);
    }

    // In-handle ExtR warning (unknown tag 65123) + in-handle ExtR error (OOB strip)
    int prev_err_calls = cap.err_calls;
    {
        VecStream vs;
        UniqueTiff rt = open_vec_read(vs, good_mem, "valid_extr", opts);
        CHECK(rt != nullptr);
        CHECK(cap.warn_calls >= 1);
        cap.expected_tif = rt.get();
        uint8_t dummy[8] = {0};
        CHECK(TIFFReadEncodedStrip(rt.get(), 9999U, dummy, 8) == -1);
        CHECK(cap.err_calls > prev_err_calls);
        CHECK(cap.tif_matched);
        TIFFWarningExtR(rt.get(), "opencv_extr", "explicit warning %d", 7);
        CHECK(cap.warn_calls >= 2);
    }
    TIFFOpenOptionsFree(opts);

    // Also test TIFFOpenExt on missing path with ExtR capture
    {
        ExtRCapture file_cap;
        TIFFOpenOptions *fopts = TIFFOpenOptionsAlloc();
        CHECK(fopts != nullptr);
        TIFFOpenOptionsSetErrorHandlerExtR(fopts, ext_r_error_cb, &file_cap);
        std::string missing = wd.dir + "/definitely_missing_opencv.tif";
        UniqueTiff mf(TIFFOpenExt(missing.c_str(), "r", fopts));
        CHECK(mf == nullptr);
        CHECK(file_cap.err_calls >= 1);
        TIFFOpenOptionsFree(fopts);
    }

    HashState hs;
    uint8_t ok = (cap.err_calls >= 2 && cap.warn_calls >= 2 && cap.tif_matched) ? 1 : 0;
    hs.feed_pod(ok);
    emit_hash("handlers_extr", hs);
}

// =========================================================================
// Helper: Read & hash decoded strip/tile/scanline raster + metadata tags
// =========================================================================

void read_and_hash_current_dir(TIFF *tif, HashState &hs, bool check_rgba_strips,
                               bool check_rgba_tiles, bool check_rgba_full) {
    uint32_t w = 0, h = 0;
    uint16_t bps = 0, spp = 0, photo = 0, planar = 0, sf = 0, comp = 0, pred = 0, res_unit = 0;
    float xres = 0.0f, yres = 0.0f;

    CHECK(TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &w) == 1);
    CHECK(TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &h) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_BITSPERSAMPLE, &bps) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_SAMPLESPERPIXEL, &spp) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_PHOTOMETRIC, &photo) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_PLANARCONFIG, &planar) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_SAMPLEFORMAT, &sf) == 1);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_COMPRESSION, &comp) == 1);
    int has_pred = TIFFGetFieldDefaulted(tif, TIFFTAG_PREDICTOR, &pred);
    CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_RESOLUTIONUNIT, &res_unit) == 1);

    hs.feed_u32_le(w);
    hs.feed_u32_le(h);
    hs.feed_u16_le(bps);
    hs.feed_u16_le(spp);
    hs.feed_u16_le(photo);
    hs.feed_u16_le(planar);
    hs.feed_u16_le(sf);
    hs.feed_u16_le(comp);
    hs.feed_u16_le(static_cast<uint16_t>(has_pred ? 1 : 0));
    hs.feed_u16_le(has_pred ? pred : 0U);
    hs.feed_u16_le(res_unit);

    if (TIFFGetField(tif, TIFFTAG_XRESOLUTION, &xres) == 1) {
        int32_t xr_q = static_cast<int32_t>(std::llround(static_cast<double>(xres) * 1000.0));
        hs.feed_pod(xr_q);
    }
    if (TIFFGetField(tif, TIFFTAG_YRESOLUTION, &yres) == 1) {
        int32_t yr_q = static_cast<int32_t>(std::llround(static_cast<double>(yres) * 1000.0));
        hs.feed_pod(yr_q);
    }

    if (photo == PHOTOMETRIC_PALETTE) {
        uint16_t *rmap = nullptr, *gmap = nullptr, *bmap = nullptr;
        CHECK(TIFFGetField(tif, TIFFTAG_COLORMAP, &rmap, &gmap, &bmap) == 1);
        std::size_t n_entries = 1ULL << bps;
        for (std::size_t i = 0; i < n_entries; i++) {
            hs.feed_u16_le(rmap[i]);
            hs.feed_u16_le(gmap[i]);
            hs.feed_u16_le(bmap[i]);
        }
    }

    if (TIFFIsTiled(tif)) {
        uint32_t tw = 0, tl = 0;
        CHECK(TIFFGetField(tif, TIFFTAG_TILEWIDTH, &tw) == 1);
        CHECK(TIFFGetField(tif, TIFFTAG_TILELENGTH, &tl) == 1);
        hs.feed_u32_le(tw);
        hs.feed_u32_le(tl);
        tmsize_t tsz = TIFFTileSize(tif);
        CHECK(tsz > 0);
        std::vector<uint8_t> tbuf(static_cast<std::size_t>(tsz), 0);
        uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
        for (uint16_t s = 0; s < planes; s++) {
            for (uint32_t y = 0; y < h; y += tl) {
                for (uint32_t x = 0; x < w; x += tw) {
                    tmsize_t got = TIFFReadTile(tif, tbuf.data(), x, y, 0, s);
                    CHECK(got == tsz);
                    hs.feed_bytes(tbuf.data(), static_cast<std::size_t>(got));
                }
            }
        }
        if (check_rgba_tiles) {
            std::vector<uint32_t> rgba_tile(static_cast<std::size_t>(tw) * tl, 0);
            for (uint32_t y = 0; y < h; y += tl) {
                for (uint32_t x = 0; x < w; x += tw) {
                    std::fill(rgba_tile.begin(), rgba_tile.end(), 0xA5A5A5A5U);
                    CHECK(TIFFReadRGBATile(tif, x, y, rgba_tile.data()) == 1);
                    uint32_t valid_rows = std::min(tl, h - y);
                    uint32_t valid_cols = std::min(tw, w - x);
                    for (uint32_t r = 0; r < valid_rows; r++) {
                        // TIFFReadRGBATile places row 0 at bottom of tile buffer:
                        uint32_t src_row = tl - 1U - r;
                        for (uint32_t c = 0; c < valid_cols; c++) {
                            hs.feed_u32_le(rgba_tile[src_row * tw + c]);
                        }
                    }
                }
            }
        }
    } else if (photo != PHOTOMETRIC_YCBCR) {
        tmsize_t ssz = TIFFScanlineSize(tif);
        CHECK(ssz > 0);
        std::vector<uint8_t> sbuf(static_cast<std::size_t>(ssz), 0);
        uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
        for (uint16_t s = 0; s < planes; s++) {
            for (uint32_t y = 0; y < h; y++) {
                CHECK(TIFFReadScanline(tif, sbuf.data(), y, s) == 1);
                hs.feed_bytes(sbuf.data(), static_cast<std::size_t>(ssz));
            }
        }
    }

    if (check_rgba_strips && !TIFFIsTiled(tif)) {
        uint32_t rps = 0;
        CHECK(TIFFGetFieldDefaulted(tif, TIFFTAG_ROWSPERSTRIP, &rps) == 1);
        if (rps > h) {
            rps = h;
        }
        std::vector<uint32_t> rgba_strip(static_cast<std::size_t>(w) * rps, 0);
        for (uint32_t row = 0; row < h; row += rps) {
            std::fill(rgba_strip.begin(), rgba_strip.end(), 0x5A5A5A5AU);
            CHECK(TIFFReadRGBAStrip(tif, row, rgba_strip.data()) == 1);
            uint32_t nrows = std::min(rps, h - row);
            // TIFFReadRGBAStrip packs bottom-up within `nrows` rows
            for (uint32_t r = 0; r < nrows; r++) {
                uint32_t src_row = nrows - 1U - r;
                for (uint32_t c = 0; c < w; c++) {
                    hs.feed_u32_le(rgba_strip[src_row * w + c]);
                }
            }
        }
    }

    if (check_rgba_full) {
        std::vector<uint32_t> raster(static_cast<std::size_t>(w) * h, 0);
        CHECK(TIFFReadRGBAImageOriented(tif, w, h, raster.data(), ORIENTATION_TOPLEFT, 1) == 1);
        for (uint32_t px : raster) {
            hs.feed_u32_le(px);
        }
    }
}

// =========================================================================
// Test 2: Sample Formats, Depths, Channels, Planar Configs, Codecs, Predictors
// =========================================================================

template <typename T>
T pattern_sample(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed);

template <>
uint8_t pattern_sample<uint8_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return static_cast<uint8_t>((x * 19U + y * 31U + ch * 53U + seed) & 0xFFU);
}

template <>
int8_t pattern_sample<int8_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    int v = static_cast<int>((x * 17U + y * 29U + ch * 41U + seed) & 0xFFU) - 128;
    return static_cast<int8_t>(v);
}

template <>
uint16_t pattern_sample<uint16_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return static_cast<uint16_t>((x * 971U + y * 1301U + ch * 2053U + seed * 37U) & 0xFFFFU);
}

template <>
int16_t pattern_sample<int16_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    int32_t v = static_cast<int32_t>((x * 733U + y * 1499U + ch * 2903U + seed) & 0xFFFFU) - 32768;
    return static_cast<int16_t>(v);
}

template <>
uint32_t pattern_sample<uint32_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return (x * 1103515245U + y * 12345U + ch * 2654435761U + seed * 65537U);
}

template <>
int32_t pattern_sample<int32_t>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    uint32_t u = (x * 982451653U) ^ (y * 2654435761U) ^ (static_cast<uint32_t>(ch) * 97531U) ^ seed;
    return static_cast<int32_t>(u);
}

template <>
float pattern_sample<float>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return 0.125f * static_cast<float>((x * 7U + y * 13U + ch * 5U + seed) % 251U) - 8.5f;
}

template <>
double pattern_sample<double>(uint32_t x, uint32_t y, uint16_t ch, uint32_t seed) {
    return 0.0625 * static_cast<double>((x * 11U + y * 17U + ch * 19U + seed) % 503U) - 12.25;
}

template <typename T>
void run_typed_case(ScopedWorkDir &wd, const char *case_name, bool use_file, uint32_t w,
                    uint32_t h, uint16_t spp, uint16_t photo, uint16_t planar, bool tiled,
                    uint16_t comp, uint16_t pred, uint16_t sample_fmt, float xres, float yres,
                    uint16_t res_unit, uint32_t seed, bool check_rgba) {
    std::vector<uint8_t> mem_buf;
    std::string file_path;
    if (use_file) {
        file_path = wd.path_for((std::string(case_name) + ".tif").c_str());
    }

    auto configure_and_write = [&](TIFF *tif) {
        uint16_t bps = static_cast<uint16_t>(sizeof(T) * 8U);
        CHECK(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, w) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, h) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, bps) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, spp) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, photo) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_PLANARCONFIG, planar) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_SAMPLEFORMAT, sample_fmt) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_COMPRESSION, comp) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
        if (pred != PREDICTOR_NONE) {
            CHECK(TIFFSetField(tif, TIFFTAG_PREDICTOR, pred) == 1);
        }
        if (spp == 4 && photo == PHOTOMETRIC_RGB) {
            uint16_t extra[1] = {
                static_cast<uint16_t>((seed & 1U) ? EXTRASAMPLE_ASSOCALPHA : EXTRASAMPLE_UNASSALPHA)};
            CHECK(TIFFSetField(tif, TIFFTAG_EXTRASAMPLES, 1, extra) == 1);
        }
        CHECK(TIFFSetField(tif, TIFFTAG_XRESOLUTION, xres) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_YRESOLUTION, yres) == 1);
        CHECK(TIFFSetField(tif, TIFFTAG_RESOLUTIONUNIT, res_unit) == 1);

        if (tiled) {
            uint32_t tw = 16U, tl = 16U;
            CHECK(TIFFSetField(tif, TIFFTAG_TILEWIDTH, tw) == 1);
            CHECK(TIFFSetField(tif, TIFFTAG_TILELENGTH, tl) == 1);
            tmsize_t tsz = TIFFTileSize(tif);
            CHECK(tsz > 0);
            uint32_t tile_ch = (planar == PLANARCONFIG_CONTIG) ? spp : 1U;
            std::vector<T> tbuf(static_cast<std::size_t>(tw) * tl * tile_ch, T(0));
            CHECK(tbuf.size() * sizeof(T) == static_cast<std::size_t>(tsz));

            uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
            for (uint16_t s = 0; s < planes; s++) {
                for (uint32_t ty = 0; ty < h; ty += tl) {
                    for (uint32_t tx = 0; tx < w; tx += tw) {
                        for (uint32_t r = 0; r < tl; r++) {
                            for (uint32_t c = 0; c < tw; c++) {
                                uint32_t gx = std::min(tx + c, w - 1U);
                                uint32_t gy = std::min(ty + r, h - 1U);
                                if (planar == PLANARCONFIG_CONTIG) {
                                    for (uint16_t ch = 0; ch < spp; ch++) {
                                        tbuf[(r * tw + c) * spp + ch] =
                                            pattern_sample<T>(gx, gy, ch, seed);
                                    }
                                } else {
                                    tbuf[r * tw + c] = pattern_sample<T>(gx, gy, s, seed);
                                }
                            }
                        }
                        CHECK(TIFFWriteTile(tif, tbuf.data(), tx, ty, 0, s) == tsz);
                    }
                }
            }
        } else {
            uint32_t rps = std::max(1U, h / 3U);
            CHECK(TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, rps) == 1);
            uint32_t row_ch = (planar == PLANARCONFIG_CONTIG) ? spp : 1U;
            std::vector<T> row(static_cast<std::size_t>(w) * row_ch, T(0));
            CHECK(static_cast<tmsize_t>(row.size() * sizeof(T)) == TIFFScanlineSize(tif));
            uint32_t planes = (planar == PLANARCONFIG_SEPARATE) ? spp : 1U;
            for (uint16_t s = 0; s < planes; s++) {
                for (uint32_t y = 0; y < h; y++) {
                    for (uint32_t x = 0; x < w; x++) {
                        if (planar == PLANARCONFIG_CONTIG) {
                            for (uint16_t ch = 0; ch < spp; ch++) {
                                row[x * spp + ch] = pattern_sample<T>(x, y, ch, seed);
                            }
                        } else {
                            row[x] = pattern_sample<T>(x, y, s, seed);
                        }
                    }
                    CHECK(TIFFWriteScanline(tif, row.data(), y, s) == 1);
                }
            }
        }
        CHECK(TIFFWriteDirectory(tif) == 1);
    };

    if (use_file) {
        UniqueTiff wt(TIFFOpen(file_path.c_str(), "w"));
        CHECK(wt != nullptr);
        configure_and_write(wt.get());
    } else {
        VecStream vs;
        UniqueTiff wt = open_vec_write(vs, mem_buf, "cv_write");
        CHECK(wt != nullptr);
        configure_and_write(wt.get());
    }

    HashState hs;
    if (use_file) {
        UniqueTiff rt(TIFFOpen(file_path.c_str(), "r"));
        CHECK(rt != nullptr);
        read_and_hash_current_dir(rt.get(), hs, check_rgba && !tiled, check_rgba && tiled,
                                  check_rgba);
    } else {
        VecStream vs;
        UniqueTiff rt = open_vec_read(vs, mem_buf, "cv_read");
        CHECK(rt != nullptr);
        read_and_hash_current_dir(rt.get(), hs, check_rgba && !tiled, check_rgba && tiled,
                                  check_rgba);
    }
    emit_hash(case_name, hs);
}

// =========================================================================
// Test 3: Specialized Photometrics (PALETTE, YCBCR, LOGLUV, CIELAB)
// =========================================================================

void test_special_photometrics(ScopedWorkDir &wd) {
    // 3a. PHOTOMETRIC_PALETTE (8-bit indexed, LZW, striped, RGBAStrip + RGBAImageOriented)
    {
        std::vector<uint8_t> mem;
        const uint32_t w = 21U, h = 15U, rps = 6U;
        {
            VecStream vs;
            UniqueTiff wt = open_vec_write(vs, mem, "pal_w");
            CHECK(wt != nullptr);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_PALETTE) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, rps) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
            uint16_t rmap[256], gmap[256], bmap[256];
            for (int i = 0; i < 256; i++) {
                rmap[i] = static_cast<uint16_t>(i * 257U);
                gmap[i] = static_cast<uint16_t>(((255 - i) * 257U));
                bmap[i] = static_cast<uint16_t>(((i * 5) & 0xFFU) * 257U);
            }
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COLORMAP, rmap, gmap, bmap) == 1);
            std::vector<uint8_t> row(w);
            for (uint32_t y = 0; y < h; y++) {
                for (uint32_t x = 0; x < w; x++) {
                    row[x] = static_cast<uint8_t>((x * 13U + y * 17U) & 0xFFU);
                }
                CHECK(TIFFWriteScanline(wt.get(), row.data(), y, 0) == 1);
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }
        HashState hs;
        VecStream vs;
        UniqueTiff rt = open_vec_read(vs, mem, "pal_r");
        CHECK(rt != nullptr);
        read_and_hash_current_dir(rt.get(), hs, true, false, true);
        emit_hash("palette_8bit_lzw", hs);
    }

    // 3b. PHOTOMETRIC_YCBCR (2x2 subsampled contig striped + 1x1 tiled + 1x1 separate)
    {
        std::vector<uint8_t> mem;
        const uint32_t w = 16U, h = 12U, rps = 6U;
        {
            VecStream vs;
            UniqueTiff wt = open_vec_write(vs, mem, "ycbcr_2x2_w");
            CHECK(wt != nullptr);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_YCBCR) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_NONE) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_YCBCRSUBSAMPLING, 2, 2) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, rps) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);

            tmsize_t ssz = TIFFStripSize(wt.get());
            CHECK(ssz == static_cast<tmsize_t>((w / 2U) * (rps / 2U) * 6U));
            std::vector<uint8_t> sbuf(static_cast<std::size_t>(ssz));
            for (uint32_t s = 0; s < TIFFNumberOfStrips(wt.get()); s++) {
                for (std::size_t i = 0; i < sbuf.size(); i++) {
                    sbuf[i] = static_cast<uint8_t>(24U + ((i * 19U + s * 43U) % 200U));
                }
                CHECK(TIFFWriteRawStrip(wt.get(), s, sbuf.data(), ssz) == ssz);
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }
        HashState hs;
        VecStream vs;
        UniqueTiff rt = open_vec_read(vs, mem, "ycbcr_2x2_r");
        CHECK(rt != nullptr);
        read_and_hash_current_dir(rt.get(), hs, true, false, true);
        emit_hash("ycbcr_2x2_contig_striped", hs);
    }

    {
        std::string p = wd.path_for("ycbcr_tiled.tif");
        const uint32_t w = 22U, h = 18U, tw = 16U, tl = 16U;
        {
            UniqueTiff wt(TIFFOpen(p.c_str(), "w"));
            CHECK(wt != nullptr);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILEWIDTH, tw) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILELENGTH, tl) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_YCBCR) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_YCBCRSUBSAMPLING, 1, 1) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);

            tmsize_t tsz = TIFFTileSize(wt.get());
            CHECK(tsz == static_cast<tmsize_t>(tw * tl * 3U));
            std::vector<uint8_t> tbuf(static_cast<std::size_t>(tsz));
            uint32_t ntiles = TIFFNumberOfTiles(wt.get());
            for (uint32_t t = 0; t < ntiles; t++) {
                for (uint32_t i = 0; i < tw * tl; i++) {
                    tbuf[i * 3 + 0] = static_cast<uint8_t>(16U + ((i * 11U + t * 29U) % 219U));
                    tbuf[i * 3 + 1] = static_cast<uint8_t>(96U + ((i * 7U + t * 13U) & 63U));
                    tbuf[i * 3 + 2] = static_cast<uint8_t>(96U + ((i * 17U + t * 31U) & 63U));
                }
                CHECK(TIFFWriteEncodedTile(wt.get(), t, tbuf.data(), tsz) == tsz);
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }
        HashState hs;
        UniqueTiff rt(TIFFOpen(p.c_str(), "r"));
        CHECK(rt != nullptr);
        read_and_hash_current_dir(rt.get(), hs, false, true, true);
        emit_hash("ycbcr_1x1_contig_tiled", hs);
    }

    // 3c. PHOTOMETRIC_LOGLUV (SGILOG float32 + RGBA decode)
    {
        std::string p = wd.path_for("logluv_sgilog.tif");
        const uint32_t w = 12U, h = 10U;
        {
            UniqueTiff wt(TIFFOpen(p.c_str(), "w"));
            CHECK(wt != nullptr);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 32) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_LOGLUV) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_SGILOG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, 5U) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);

            std::vector<float> row(w * 3U);
            for (uint32_t y = 0; y < h; y++) {
                for (uint32_t x = 0; x < w; x++) {
                    float base = 0.1f + 0.05f * static_cast<float>(y * w + x);
                    row[x * 3 + 0] = base * 0.95f;
                    row[x * 3 + 1] = base;
                    row[x * 3 + 2] = base * 1.08f;
                }
                CHECK(TIFFWriteScanline(wt.get(), row.data(), y, 0) == 1);
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }
        HashState hs;
        UniqueTiff rt(TIFFOpen(p.c_str(), "r"));
        CHECK(rt != nullptr);
        std::vector<uint32_t> raster(static_cast<std::size_t>(w) * h, 0);
        CHECK(TIFFReadRGBAImageOriented(rt.get(), w, h, raster.data(), ORIENTATION_TOPLEFT, 1) == 1);
        for (uint32_t px : raster) {
            hs.feed_u32_le(px);
        }
        // Also verify RGBA strip decode on LogLuv
        std::vector<uint32_t> strip_rgba(static_cast<std::size_t>(w) * 5U, 0);
        for (uint32_t row = 0; row < h; row += 5U) {
            CHECK(TIFFReadRGBAStrip(rt.get(), row, strip_rgba.data()) == 1);
            for (uint32_t px : strip_rgba) {
                hs.feed_u32_le(px);
            }
        }
        emit_hash("logluv_sgilog", hs);
    }

    // 3d. PHOTOMETRIC_CIELAB (8-bit NONE & 16-bit DEFLATE with WHITEPOINT)
    for (int is16 = 0; is16 <= 1; is16++) {
        std::vector<uint8_t> mem;
        const uint32_t w = 10U, h = 6U;
        {
            VecStream vs;
            UniqueTiff wt = open_vec_write(vs, mem, is16 ? "cielab16_w" : "cielab8_w");
            CHECK(wt != nullptr);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, is16 ? 16 : 8) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_CIELAB) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION,
                               is16 ? COMPRESSION_ADOBE_DEFLATE : COMPRESSION_NONE) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, 3U) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT) == 1);
            float wp[2] = {0.3127f, 0.3290f};
            CHECK(TIFFSetField(wt.get(), TIFFTAG_WHITEPOINT, wp) == 1);

            if (!is16) {
                std::vector<uint8_t> row(w * 3U);
                for (uint32_t y = 0; y < h; y++) {
                    for (uint32_t x = 0; x < w; x++) {
                        uint32_t idx = y * w + x;
                        row[x * 3 + 0] = static_cast<uint8_t>((idx * 4U) & 0xFFU);
                        row[x * 3 + 1] = static_cast<uint8_t>(static_cast<int8_t>(idx * 3 - 40));
                        row[x * 3 + 2] = static_cast<uint8_t>(static_cast<int8_t>(40 - idx * 2));
                    }
                    CHECK(TIFFWriteScanline(wt.get(), row.data(), y, 0) == 1);
                }
            } else {
                std::vector<uint16_t> row(w * 3U);
                for (uint32_t y = 0; y < h; y++) {
                    for (uint32_t x = 0; x < w; x++) {
                        uint32_t idx = y * w + x;
                        row[x * 3 + 0] = static_cast<uint16_t>((idx * 1024U) & 0xFFFFU);
                        row[x * 3 + 1] = static_cast<uint16_t>(static_cast<int16_t>(idx * 400 - 3000));
                        row[x * 3 + 2] = static_cast<uint16_t>(static_cast<int16_t>(2500 - idx * 300));
                    }
                    CHECK(TIFFWriteScanline(wt.get(), row.data(), y, 0) == 1);
                }
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }
        HashState hs;
        VecStream vs;
        UniqueTiff rt = open_vec_read(vs, mem, is16 ? "cielab16_r" : "cielab8_r");
        CHECK(rt != nullptr);
        read_and_hash_current_dir(rt.get(), hs, true, false, true);
        emit_hash(is16 ? "cielab_16bit_deflate" : "cielab_8bit_none", hs);
    }
}

// =========================================================================
// Test 4: Multi-page imwritemulti / imdecodemulti via TIFFClientOpen
// =========================================================================

void test_multipage_vector_roundtrip() {
    std::vector<uint8_t> mem;
    {
        VecStream vs;
        UniqueTiff wt = open_vec_write(vs, mem, "cv_multi_w");
        CHECK(wt != nullptr);

        // Page 0: 8-bit 1ch MINISBLACK LZW striped
        {
            const uint32_t w = 13U, h = 9U;
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, 4U) == 1);
            std::vector<uint8_t> row(w);
            for (uint32_t y = 0; y < h; y++) {
                for (uint32_t x = 0; x < w; x++) {
                    row[x] = pattern_sample<uint8_t>(x, y, 0, 1);
                }
                CHECK(TIFFWriteScanline(wt.get(), row.data(), y, 0) == 1);
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }

        // Page 1: 8-bit 3ch RGB PackBits tiled
        {
            const uint32_t w = 20U, h = 18U, tw = 16U, tl = 16U;
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILEWIDTH, tw) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILELENGTH, tl) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 8) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_PACKBITS) == 1);
            std::vector<uint8_t> tile(tw * tl * 3U);
            for (uint32_t ty = 0; ty < h; ty += tl) {
                for (uint32_t tx = 0; tx < w; tx += tw) {
                    for (uint32_t r = 0; r < tl; r++) {
                        for (uint32_t c = 0; c < tw; c++) {
                            for (uint16_t ch = 0; ch < 3; ch++) {
                                tile[(r * tw + c) * 3U + ch] =
                                    pattern_sample<uint8_t>(tx + c, ty + r, ch, 2);
                            }
                        }
                    }
                    CHECK(TIFFWriteTile(wt.get(), tile.data(), tx, ty, 0, 0) ==
                          static_cast<tmsize_t>(tile.size()));
                }
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }

        // Page 2: 16-bit 4ch RGBA ADOBE_DEFLATE + PREDICTOR_HORIZONTAL striped
        {
            const uint32_t w = 11U, h = 7U;
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 16) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 4) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_ADOBE_DEFLATE) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PREDICTOR, PREDICTOR_HORIZONTAL) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_ROWSPERSTRIP, 3U) == 1);
            uint16_t extra[1] = {EXTRASAMPLE_UNASSALPHA};
            CHECK(TIFFSetField(wt.get(), TIFFTAG_EXTRASAMPLES, 1, extra) == 1);
            std::vector<uint16_t> row(w * 4U);
            for (uint32_t y = 0; y < h; y++) {
                for (uint32_t x = 0; x < w; x++) {
                    for (uint16_t ch = 0; ch < 4; ch++) {
                        row[x * 4U + ch] = pattern_sample<uint16_t>(x, y, ch, 3);
                    }
                }
                CHECK(TIFFWriteScanline(wt.get(), row.data(), y, 0) == 1);
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }

        // Page 3: float32 1ch MINISBLACK ADOBE_DEFLATE + PREDICTOR_FLOATINGPOINT tiled
        {
            const uint32_t w = 19U, h = 17U, tw = 16U, tl = 16U;
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGEWIDTH, w) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_IMAGELENGTH, h) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILEWIDTH, tw) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_TILELENGTH, tl) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_BITSPERSAMPLE, 32) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_IEEEFP) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_COMPRESSION, COMPRESSION_ADOBE_DEFLATE) == 1);
            CHECK(TIFFSetField(wt.get(), TIFFTAG_PREDICTOR, PREDICTOR_FLOATINGPOINT) == 1);
            std::vector<float> tile(tw * tl);
            for (uint32_t ty = 0; ty < h; ty += tl) {
                for (uint32_t tx = 0; tx < w; tx += tw) {
                    for (uint32_t r = 0; r < tl; r++) {
                        for (uint32_t c = 0; c < tw; c++) {
                            tile[r * tw + c] = pattern_sample<float>(tx + c, ty + r, 0, 4);
                        }
                    }
                    CHECK(TIFFWriteTile(wt.get(), tile.data(), tx, ty, 0, 0) ==
                          static_cast<tmsize_t>(tile.size() * sizeof(float)));
                }
            }
            CHECK(TIFFWriteDirectory(wt.get()) == 1);
        }
    }

    HashState hs;
    VecStream vs;
    UniqueTiff rt = open_vec_read(vs, mem, "cv_multi_r");
    CHECK(rt != nullptr);
    CHECK(TIFFNumberOfDirectories(rt.get()) == 4);

    // Sequential walk via TIFFReadDirectory
    tdir_t dir_count = 0;
    do {
        CHECK(TIFFCurrentDirectory(rt.get()) == dir_count);
        bool rgba_ok = (dir_count <= 2);
        read_and_hash_current_dir(rt.get(), hs, rgba_ok && !TIFFIsTiled(rt.get()),
                                  rgba_ok && TIFFIsTiled(rt.get()), rgba_ok);
        dir_count++;
    } while (TIFFReadDirectory(rt.get()) == 1);
    CHECK(dir_count == 4);

    // Random-access directory switching via TIFFSetDirectory
    for (tdir_t target : {tdir_t(2), tdir_t(0), tdir_t(3), tdir_t(1)}) {
        CHECK(TIFFSetDirectory(rt.get(), target) == 1);
        CHECK(TIFFCurrentDirectory(rt.get()) == target);
        bool rgba_ok = (target <= 2);
        read_and_hash_current_dir(rt.get(), hs, false, false, rgba_ok);
    }

    emit_hash("multipage_vector_4dirs", hs);
}

} // namespace

int main(int argc, char **argv) {
    const char *arg_dir = (argc >= 2) ? argv[1] : nullptr;
    ScopedWorkDir wd(arg_dir);
    ScopedTiffHandlers global_silencer;

    test_handlers_and_extr(wd);

    // File TIFFOpen & Memory TIFFClientOpen across depths, formats, channels, planar, tiled/striped
    run_typed_case<uint8_t>(wd, "u8_1ch_file_none", true, 17U, 11U, 1U, PHOTOMETRIC_MINISBLACK,
                            PLANARCONFIG_CONTIG, false, COMPRESSION_NONE, PREDICTOR_NONE,
                            SAMPLEFORMAT_UINT, 300.0f, 300.0f, RESUNIT_INCH, 10U, true);

    run_typed_case<int8_t>(wd, "i8_1ch_mem_lzw", false, 15U, 9U, 1U, PHOTOMETRIC_MINISBLACK,
                           PLANARCONFIG_CONTIG, false, COMPRESSION_LZW, PREDICTOR_NONE,
                           SAMPLEFORMAT_INT, 72.0f, 72.0f, RESUNIT_INCH, 20U, false);

    run_typed_case<uint16_t>(wd, "u16_1ch_miniswhite_deflate_p2", true, 19U, 13U, 1U,
                             PHOTOMETRIC_MINISWHITE, PLANARCONFIG_CONTIG, false,
                             COMPRESSION_ADOBE_DEFLATE, PREDICTOR_HORIZONTAL, SAMPLEFORMAT_UINT,
                             150.0f, 150.0f, RESUNIT_INCH, 30U, true);

    run_typed_case<int16_t>(wd, "i16_3ch_sep_tiled_deflate_p2", false, 23U, 19U, 3U,
                            PHOTOMETRIC_RGB, PLANARCONFIG_SEPARATE, true, COMPRESSION_ADOBE_DEFLATE,
                            PREDICTOR_HORIZONTAL, SAMPLEFORMAT_INT, 96.0f, 96.0f, RESUNIT_CENTIMETER,
                            40U, false);

    run_typed_case<uint32_t>(wd, "u32_1ch_file_lzw", true, 13U, 9U, 1U, PHOTOMETRIC_MINISBLACK,
                             PLANARCONFIG_CONTIG, false, COMPRESSION_LZW, PREDICTOR_NONE,
                             SAMPLEFORMAT_UINT, 200.0f, 200.0f, RESUNIT_INCH, 50U, false);

    run_typed_case<int32_t>(wd, "i32_4ch_contig_tiled_deflate", false, 21U, 19U, 4U,
                            PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG, true, COMPRESSION_ADOBE_DEFLATE,
                            PREDICTOR_NONE, SAMPLEFORMAT_INT, 72.0f, 72.0f, RESUNIT_NONE, 60U,
                            false);

    run_typed_case<float>(wd, "f32_3ch_contig_deflate_p3", true, 16U, 10U, 3U, PHOTOMETRIC_RGB,
                          PLANARCONFIG_CONTIG, false, COMPRESSION_ADOBE_DEFLATE,
                          PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_IEEEFP, 96.5f, 72.25f,
                          RESUNIT_CENTIMETER, 70U, false);

    run_typed_case<double>(wd, "f64_4ch_sep_tiled_lzw_p3", false, 25U, 19U, 4U, PHOTOMETRIC_RGB,
                           PLANARCONFIG_SEPARATE, true, COMPRESSION_LZW, PREDICTOR_FLOATINGPOINT,
                           SAMPLEFORMAT_IEEEFP, 300.0f, 300.0f, RESUNIT_INCH, 80U, false);

    run_typed_case<uint8_t>(wd, "u8_3ch_packbits_contig", true, 19U, 14U, 3U, PHOTOMETRIC_RGB,
                            PLANARCONFIG_CONTIG, false, COMPRESSION_PACKBITS, PREDICTOR_NONE,
                            SAMPLEFORMAT_UINT, 72.0f, 72.0f, RESUNIT_INCH, 90U, true);

    run_typed_case<uint8_t>(wd, "u8_4ch_lzw_p2_unass", false, 14U, 11U, 4U, PHOTOMETRIC_RGB,
                            PLANARCONFIG_CONTIG, false, COMPRESSION_LZW, PREDICTOR_HORIZONTAL,
                            SAMPLEFORMAT_UINT, 120.0f, 120.0f, RESUNIT_INCH, 101U, true);

    test_special_photometrics(wd);
    test_multipage_vector_roundtrip();

    return 0;
}
