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

#include "tiffio.hxx"

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <limits>
#include <sstream>
#include <stdexcept>
#include <streambuf>
#include <string>
#include <unistd.h>
#include <vector>

#define CHECK(cond)                                                                                \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            std::fprintf(stderr, "CHECK FAILED at %s:%d: %s\n", __FILE__, __LINE__, #cond);        \
            std::abort();                                                                          \
        }                                                                                          \
    } while (0)

namespace {

void silent_error_handler(const char *, const char *, va_list) {}

void throwing_error_handler(const char *, const char *, va_list) {
    throw std::runtime_error("vw_err");
}

struct ScopedErrorHandler {
    TIFFErrorHandler prev;
    explicit ScopedErrorHandler(TIFFErrorHandler h) : prev(TIFFSetErrorHandler(h)) {}
    ~ScopedErrorHandler() { (void)TIFFSetErrorHandler(prev); }
};

// Custom streambuf wrapping an in-memory byte vector with programmable fault/throw injection.
class FaultyBuf : public std::streambuf {
  public:
    std::vector<char> data;
    std::size_t pos = 0;

    bool uninit_empty_tellp = false;
    bool throw_on_get = false;
    bool throw_on_put = false;
    bool throw_on_seek = false;
    bool throw_on_seek_end = false;
    bool fail_write_short = false;
    int fail_write_after_puts = -1;
    int fail_tellp_after_puts = -1;
    bool fail_all_seeks = false;
    bool shrink_end_to_zero = false;
    bool reject_seek_past_eof = false;
    int puts_seen = 0;

    FaultyBuf() = default;
    explicit FaultyBuf(std::string initial)
        : data(initial.begin(), initial.end()), pos(0) {}

  protected:
    int_type overflow(int_type ch) override {
        if (throw_on_put) {
            throw std::runtime_error("injected overflow throw");
        }
        if (fail_write_short) {
            return traits_type::eof();
        }
        if (ch != traits_type::eof()) {
            if (pos >= data.size()) {
                data.resize(pos + 1, '\0');
            }
            data[pos++] = static_cast<char>(ch);
            puts_seen++;
        }
        return ch;
    }

    std::streamsize xsputn(const char *s, std::streamsize n) override {
        if (throw_on_put) {
            throw std::runtime_error("injected xsputn throw");
        }
        if (fail_write_short ||
            (fail_write_after_puts >= 0 && puts_seen >= fail_write_after_puts)) {
            return 0;
        }
        if (n <= 0) {
            return 0;
        }
        std::size_t need = pos + static_cast<std::size_t>(n);
        if (need > data.size()) {
            data.resize(need, '\0');
        }
        std::memcpy(data.data() + pos, s, static_cast<std::size_t>(n));
        pos = need;
        puts_seen++;
        return n;
    }

    std::streamsize xsgetn(char *s, std::streamsize n) override {
        if (throw_on_get) {
            throw std::runtime_error("injected xsgetn throw");
        }
        if (n <= 0 || pos >= data.size()) {
            return 0;
        }
        std::size_t avail = data.size() - pos;
        std::size_t take = (static_cast<std::size_t>(n) < avail) ? static_cast<std::size_t>(n) : avail;
        std::memcpy(s, data.data() + pos, take);
        pos += take;
        return static_cast<std::streamsize>(take);
    }

    int_type underflow() override {
        if (throw_on_get) {
            throw std::runtime_error("injected underflow throw");
        }
        if (pos >= data.size()) {
            return traits_type::eof();
        }
        return traits_type::to_int_type(data[pos]);
    }

    pos_type seekoff(off_type off, std::ios_base::seekdir way,
                     std::ios_base::openmode) override {
        if (throw_on_seek || (throw_on_seek_end && way == std::ios_base::end)) {
            throw std::runtime_error("injected seekoff throw");
        }
        if (fail_all_seeks) {
            return pos_type(off_type(-1));
        }
        if (uninit_empty_tellp && data.empty() && way == std::ios_base::cur && off == 0) {
            return pos_type(off_type(-1));
        }
        if (fail_tellp_after_puts >= 0 && puts_seen >= fail_tellp_after_puts &&
            way == std::ios_base::cur && off == 0) {
            return pos_type(off_type(-1));
        }
        if (shrink_end_to_zero && way == std::ios_base::end && off == 0) {
            pos = 0;
            return pos_type(off_type(0));
        }
        off_type base = 0;
        switch (way) {
            case std::ios_base::beg:
                base = 0;
                break;
            case std::ios_base::cur:
                base = static_cast<off_type>(pos);
                break;
            case std::ios_base::end:
                base = static_cast<off_type>(data.size());
                break;
            default:
                return pos_type(off_type(-1));
        }
        off_type target = base + off;
        if (target < 0) {
            return pos_type(off_type(-1));
        }
        if (reject_seek_past_eof && static_cast<std::size_t>(target) > data.size()) {
            return pos_type(off_type(-1));
        }
        pos = static_cast<std::size_t>(target);
        return pos_type(target);
    }

    pos_type seekpos(pos_type sp, std::ios_base::openmode which) override {
        if (throw_on_seek) {
            throw std::runtime_error("injected seekpos throw");
        }
        return seekoff(off_type(sp), std::ios_base::beg, which);
    }
};

struct ScopedTempDir {
    std::string dir;
    std::vector<std::string> files;
    ScopedTempDir() {
        const char *tmp_base = std::getenv("TEST_WORK_DIR");
        if (!tmp_base || tmp_base[0] == '\0') {
            tmp_base = std::getenv("TMPDIR");
        }
        if (!tmp_base || tmp_base[0] == '\0') {
            tmp_base = "/tmp";
        }
        char dir_tmpl[512];
        int tn = std::snprintf(dir_tmpl, sizeof(dir_tmpl), "%s/libtiff_cxx_test.XXXXXX", tmp_base);
        CHECK(tn > 0 && static_cast<std::size_t>(tn) < sizeof(dir_tmpl));
        char *tdir = mkdtemp(dir_tmpl);
        CHECK(tdir != nullptr);
        dir = tdir;
    }
    std::string file(const char *name) {
        std::string p = dir + "/" + name;
        files.push_back(p);
        return p;
    }
    ~ScopedTempDir() {
        for (const auto &f : files) {
            unlink(f.c_str());
        }
        if (!dir.empty()) {
            rmdir(dir.c_str());
        }
    }
};

std::string slurp_file(const std::string &path) {
    std::ifstream ifs(path, std::ios::in | std::ios::binary | std::ios::ate);
    CHECK(ifs.is_open());
    std::ifstream::pos_type sz = ifs.tellg();
    CHECK(sz >= 0);
    std::string out(static_cast<std::size_t>(sz), '\0');
    ifs.seekg(0, std::ios::beg);
    if (sz > 0) {
        ifs.read(&out[0], static_cast<std::streamsize>(sz));
        CHECK(ifs.good());
    }
    return out;
}

void write_4x2_gray_tiff(TIFF *tif, uint8_t base_val) {
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, 4U) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, 2U) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_COMPRESSION, COMPRESSION_NONE) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
    CHECK(TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
    uint8_t px[8];
    for (int i = 0; i < 8; i++) {
        px[i] = static_cast<uint8_t>(base_val + i);
    }
    CHECK(TIFFWriteEncodedStrip(tif, 0U, px, 8) == 8);
    CHECK(TIFFWriteDirectory(tif) == 1);
}

void test_null_and_invalid_open_guards() {
    std::ostringstream oss;
    std::istringstream iss("not_a_valid_tiff");

    CHECK(TIFFStreamOpen(nullptr, &oss) == nullptr);
    CHECK(TIFFStreamOpen("mem", static_cast<std::ostream *>(nullptr)) == nullptr);
    CHECK(TIFFStreamOpen(nullptr, &iss) == nullptr);
    CHECK(TIFFStreamOpen("mem", static_cast<std::istream *>(nullptr)) == nullptr);

    // Failed streams return nullptr cleanly.
    std::ostringstream bad_os;
    bad_os.setstate(std::ios::failbit);
    CHECK(TIFFStreamOpen("bad_os", &bad_os) == nullptr);

    std::istringstream bad_is("II*\0");
    bad_is.setstate(std::ios::failbit);
    CHECK(TIFFStreamOpen("bad_is", &bad_is) == nullptr);

    // Valid stream with invalid TIFF header -> TIFFClientOpen fails and frees TiffIsData cleanly.
    CHECK(TIFFStreamOpen("bad_hdr", &iss) == nullptr);

    // Custom streambuf whose header write fails -> TIFFClientOpen fails and frees TiffOsData cleanly.
    FaultyBuf fail_write_buf;
    fail_write_buf.fail_write_short = true;
    std::ostream os_fail_hdr(&fail_write_buf);
    CHECK(TIFFStreamOpen("fail_hdr", &os_fail_hdr) == nullptr);

    // Custom streambuf whose initial tellp throws -> catch(...) returns nullptr.
    FaultyBuf throw_seek_buf;
    throw_seek_buf.throw_on_seek = true;
    std::ostream os_throw(&throw_seek_buf);
    os_throw.exceptions(std::ios::badbit);
    CHECK(TIFFStreamOpen("os_throw", &os_throw) == nullptr);

    std::istream is_throw(&throw_seek_buf);
    is_throw.exceptions(std::ios::badbit);
    CHECK(TIFFStreamOpen("is_throw", &is_throw) == nullptr);
}

void test_sstream_roundtrip_and_uninit_tellp() {
    // 1. std::ostringstream -> std::istringstream roundtrip + tellp() at true EOF after close (`F7`)
    std::ostringstream oss;
    TIFF *wt = TIFFStreamOpen("oss_mem", &oss);
    CHECK(wt != nullptr);
    write_4x2_gray_tiff(wt, 10U);
    TIFFClose(wt);

    std::string bytes = oss.str();
    CHECK(bytes.size() > 20);
    CHECK(oss.tellp() == static_cast<std::streampos>(bytes.size()));
    oss.write("TAIL", 4);
    CHECK(oss.str().size() == bytes.size() + 4U);
    CHECK(oss.str().compare(bytes.size(), 4U, "TAIL") == 0);

    std::istringstream iss(bytes);
    TIFF *rt = TIFFStreamOpen("iss_mem", &iss);
    CHECK(rt != nullptr);
    uint32_t w = 0, h = 0;
    CHECK(TIFFGetField(rt, TIFFTAG_IMAGEWIDTH, &w) == 1 && w == 4U);
    CHECK(TIFFGetField(rt, TIFFTAG_IMAGELENGTH, &h) == 1 && h == 2U);
    uint8_t px[8] = {0};
    CHECK(TIFFReadEncodedStrip(rt, 0U, px, 8) == 8);
    for (int i = 0; i < 8; i++) {
        CHECK(px[i] == static_cast<uint8_t>(10 + i));
    }
    TIFFClose(rt);

    // 2. std::stringstream with non-zero start_pos ("ABCD" prefix) + seek past EOF zero-fill
    std::stringstream ss;
    ss.write("ABCD", 4);
    TIFF *wt2 = TIFFStreamOpen("ss_prefix", static_cast<std::ostream *>(&ss));
    CHECK(wt2 != nullptr);

    TIFFReadWriteProc os_read = TIFFGetReadProc(wt2);
    TIFFReadWriteProc os_write = TIFFGetWriteProc(wt2);
    CHECK(os_write != nullptr);
    TIFFSeekProc os_seek = TIFFGetSeekProc(wt2);
    TIFFSizeProc os_size = TIFFGetSizeProc(wt2);
    TIFFMapFileProc map_fn = TIFFGetMapFileProc(wt2);
    TIFFUnmapFileProc unmap_fn = TIFFGetUnmapFileProc(wt2);
    thandle_t os_fd = TIFFClientdata(wt2);

    // _tiffosReadProc returns 0, map/unmap no-ops, (nullptr, 0) read/write return 0 cleanly.
    uint8_t tmp[4] = {0};
    CHECK(os_read(os_fd, tmp, 4) == 0);
    CHECK(os_write(os_fd, nullptr, 0) == 0);
    void *mbase = nullptr;
    toff_t msz = 0;
    CHECK(map_fn(os_fd, &mbase, &msz) == 0);
    unmap_fn(os_fd, mbase, msz);

    // Exercise _tiffosSeekProc past-EOF zero-fill across SEEK_SET, SEEK_CUR, and SEEK_END on ostringstream!
    std::ostringstream gap_oss;
    TIFF *wg = TIFFStreamOpen("gap_oss", &gap_oss);
    CHECK(wg != nullptr);
    thandle_t gfd = TIFFClientdata(wg);
    TIFFSeekProc gseek = TIFFGetSeekProc(wg);
    TIFFSizeProc gsize = TIFFGetSizeProc(wg);
    TIFFReadWriteProc gwrite = TIFFGetWriteProc(wg);
    toff_t cur_sz = gsize(gfd);
    CHECK(cur_sz >= 8ULL);
    // SEEK_SET past EOF -> zero-fills gap.
    CHECK(gseek(gfd, cur_sz + 8ULL, SEEK_SET) == cur_sz + 8ULL);
    // SEEK_CUR past EOF (first rewind to cur_sz, then jump +10 past EOF) -> zero-fills gap.
    CHECK(gseek(gfd, cur_sz, SEEK_SET) == cur_sz);
    CHECK(gseek(gfd, 12ULL, SEEK_CUR) == cur_sz + 12ULL);
    // SEEK_END past EOF -> zero-fills gap.
    CHECK(gseek(gfd, 4ULL, SEEK_END) == cur_sz + 16ULL);
    // Verify actual '\0' zero-fill bytes in gap_oss.str()
    {
        std::string gbytes = gap_oss.str();
        CHECK(gbytes.size() == cur_sz + 16ULL);
        for (std::size_t idx = static_cast<std::size_t>(cur_sz); idx < gbytes.size(); idx++) {
            CHECK(gbytes[idx] == '\0');
        }
    }
    // Clear-state checks first so _tiffosSeekProc exercises invalid whence & INT64_MAX+1 bounds
    CHECK(gseek(nullptr, 0ULL, SEEK_SET) == static_cast<toff_t>(-1));
    CHECK(gseek(gfd, 0ULL, 99) == static_cast<toff_t>(-1));
    CHECK(gseek(gfd, static_cast<toff_t>(std::numeric_limits<int64_t>::max()) + 1ULL, SEEK_SET) ==
          static_cast<toff_t>(-1));
    // INT64_MAX seek guard when orig_u > 0 across SEEK_CUR and SEEK_END (clear failbit between)
    CHECK(gseek(gfd, static_cast<toff_t>(std::numeric_limits<int64_t>::max()), SEEK_CUR) ==
          static_cast<toff_t>(-1));
    gap_oss.clear();
    CHECK(gseek(gfd, static_cast<toff_t>(std::numeric_limits<int64_t>::max()), SEEK_END) ==
          static_cast<toff_t>(-1));
    gap_oss.clear();
    // Negative seek past start sets fail state -> os->fail() early return in seek, write, size!
    CHECK(gseek(gfd, static_cast<toff_t>(-1000), SEEK_CUR) == static_cast<toff_t>(-1));
    // Now gap_oss is in fail state -> os->fail() early return in seek, write, size!
    CHECK(gseek(gfd, 0ULL, SEEK_SET) == static_cast<toff_t>(-1));
    CHECK(gwrite(gfd, tmp, 4) == -1);
    CHECK(gsize(gfd) == 0ULL);
    CHECK(gsize(nullptr) == 0ULL);
    CHECK(gwrite(nullptr, tmp, 4) == -1);
    CHECK(gwrite(gfd, nullptr, 4) == -1);
    CHECK(gwrite(gfd, tmp, -1) == -1);
    // Restore stream state so TIFFClose flushes cleanly (or close after write_4x2).
    gap_oss.clear();
    TIFFClose(wg);

    // Finish prefixed stream write cleanly at offset 4.
    CHECK(os_seek(os_fd, 0ULL, SEEK_SET) == 0ULL);
    write_4x2_gray_tiff(wt2, 50U);
    CHECK(os_size(os_fd) >= 20ULL);
    TIFFClose(wt2);

    std::string prefixed = ss.str();
    CHECK(prefixed.compare(0, 4, "ABCD") == 0);

    // Open prefixed stream at offset 4 for reading & test negative seek before start_pos!
    std::istringstream iss_pref(prefixed);
    iss_pref.seekg(4, std::ios::beg);
    TIFF *rt2 = TIFFStreamOpen("iss_pref", &iss_pref);
    CHECK(rt2 != nullptr);
    thandle_t ifd = TIFFClientdata(rt2);
    TIFFReadWriteProc is_read = TIFFGetReadProc(rt2);
    TIFFReadWriteProc is_write = TIFFGetWriteProc(rt2);
    TIFFSeekProc is_seek = TIFFGetSeekProc(rt2);
    TIFFSizeProc is_size = TIFFGetSizeProc(rt2);

    CHECK(is_write(ifd, tmp, 4) == 0);
    CHECK(is_read(ifd, nullptr, 0) == 0);
    CHECK(is_size(ifd) == prefixed.size() - 4U);
    CHECK(is_size(nullptr) == 0ULL);
    CHECK(is_read(nullptr, tmp, 4) == -1);
    CHECK(is_read(ifd, nullptr, 4) == -1);
    CHECK(is_read(ifd, tmp, -1) == -1);

    // Overflow & invalid whence & cur < start_pos checks on _tiffisSeekProc:
    CHECK(is_seek(nullptr, 0ULL, SEEK_SET) == static_cast<toff_t>(-1));
    CHECK(is_seek(ifd, 0ULL, 99) == static_cast<toff_t>(-1));
    CHECK(is_seek(ifd, std::numeric_limits<uint64_t>::max(), SEEK_SET) ==
          static_cast<toff_t>(-1)); // UINT64_MAX - start_pos(4) overflow
    CHECK(is_seek(ifd, static_cast<toff_t>(std::numeric_limits<int64_t>::max()) + 1ULL,
                  SEEK_SET) == static_cast<toff_t>(-1));
    // Seek to offset 0 (pos 4), then SEEK_CUR -2 lands at pos 2 (< start_pos 4)!
    CHECK(is_seek(ifd, 0ULL, SEEK_SET) == 0ULL);
    CHECK(is_seek(ifd, static_cast<toff_t>(-2), SEEK_CUR) == static_cast<toff_t>(-1));
    // Negative seek past start of buffer -> is->fail()
    CHECK(is_seek(ifd, static_cast<toff_t>(-1000), SEEK_CUR) == static_cast<toff_t>(-1));
    // Now iss_pref is in fail state -> tellg() == -1 in size proc
    CHECK(is_size(ifd) == 0ULL);
    iss_pref.clear();
    // Also verify SEEK_END in _tiffisSeekProc!
    CHECK(is_seek(ifd, 0ULL, SEEK_END) == prefixed.size() - 4U);
    CHECK(is_seek(ifd, static_cast<toff_t>(-4), SEEK_END) == prefixed.size() - 8U);
    CHECK(is_seek(ifd, 0ULL, SEEK_SET) == 0ULL);
    uint8_t px2[8] = {0};
    CHECK(TIFFReadEncodedStrip(rt2, 0U, px2, 8) == 8);
    CHECK(px2[0] == 50U && px2[7] == 57U);

    // istream short-read at EOF sets eofbit+failbit; is.clear() recovers SEEK_SET & size
    CHECK(is_seek(ifd, static_cast<toff_t>(prefixed.size() - 6U), SEEK_SET) ==
          static_cast<toff_t>(prefixed.size() - 6U));
    uint8_t tail_buf[16] = {0};
    CHECK(is_read(ifd, tail_buf, 16) == 2);
    CHECK(iss_pref.eof());
    iss_pref.clear();
    CHECK(is_seek(ifd, 0ULL, SEEK_SET) == 0ULL);
    CHECK(is_size(ifd) == prefixed.size() - 4U);
    TIFFClose(rt2);

    // 3. Uninitialized empty ostream where tellp() initially returns -1 before seeding '\0'
    FaultyBuf uninit_buf;
    uninit_buf.uninit_empty_tellp = true;
    std::ostream os_uninit(&uninit_buf);
    TIFF *wu = TIFFStreamOpen("uninit_os", &os_uninit);
    CHECK(wu != nullptr);
    write_4x2_gray_tiff(wu, 90U);
    TIFFClose(wu);
    CHECK(!uninit_buf.data.empty());
}

void test_throwing_streambuf_and_fault_branches() {
    // Prepare valid TIFF bytes first.
    std::ostringstream seed_os;
    TIFF *wseed = TIFFStreamOpen("seed", &seed_os);
    CHECK(wseed != nullptr);
    write_4x2_gray_tiff(wseed, 33U);
    TIFFClose(wseed);
    std::string valid_tiff = seed_os.str();

    // 1. Throwing std::ostream wrapper (xsputn + seekoff + seekpos throws)
    FaultyBuf obuf;
    std::ostream os(&obuf);
    TIFF *wt = TIFFStreamOpen("throw_os", &os);
    CHECK(wt != nullptr);
    thandle_t ofd = TIFFClientdata(wt);
    TIFFReadWriteProc os_write = TIFFGetWriteProc(wt);
    TIFFSeekProc os_seek = TIFFGetSeekProc(wt);
    TIFFSizeProc os_size = TIFFGetSizeProc(wt);

    // Normal write first, then short-write failure, then tellp-after-write failure
    char payload[4] = {'A', 'B', 'C', 'D'};
    CHECK(os_write(ofd, payload, 4) == 4);
    obuf.fail_write_short = true;
    CHECK(os_write(ofd, payload, 4) == -1);
    os.clear();
    obuf.fail_write_short = false;
    obuf.fail_tellp_after_puts = obuf.puts_seen + 1;
    CHECK(os_write(ofd, payload, 4) == -1);
    os.clear();
    obuf.fail_tellp_after_puts = -1;

    // Seek past EOF where start_pos == 0 and seek_end shrink returns len < start_pos
    CHECK(os_seek(ofd, 2ULL, SEEK_SET) == 2ULL);
    obuf.shrink_end_to_zero = true;
    CHECK(os_seek(ofd, 0ULL, SEEK_END) == 0ULL);
    obuf.shrink_end_to_zero = false;
    // Test _tiffosSizeProc len < start_pos by opening at non-zero start_pos with shrink_end_to_zero
    FaultyBuf obuf_pref("PREFIX");
    obuf_pref.pos = 6;
    std::ostream os_pref(&obuf_pref);
    TIFF *wp = TIFFStreamOpen("pref_shrink", &os_pref);
    CHECK(wp != nullptr);
    thandle_t pfd = TIFFClientdata(wp);
    TIFFSizeProc p_size = TIFFGetSizeProc(wp);
    TIFFSeekProc p_seek = TIFFGetSeekProc(wp);
    obuf_pref.shrink_end_to_zero = true;
    CHECK(p_size(pfd) == 0ULL);
    CHECK(p_seek(pfd, 0ULL, SEEK_END) == static_cast<toff_t>(-1));
    // Also test SEEK_SET UINT64_MAX overflow when start_pos == 6 > 0!
    CHECK(p_seek(pfd, std::numeric_limits<uint64_t>::max(), SEEK_SET) == static_cast<toff_t>(-1));
    obuf_pref.shrink_end_to_zero = false;
    // Also exercise _tiffosSeekProc when stream is in fail state during zero-fill or negative origin
    TIFFClose(wp);

    // Same shrink_end_to_zero check for _tiffisSizeProc len < start_pos
    std::string pref_valid = std::string("PREF") + valid_tiff;
    FaultyBuf ibuf_pref(pref_valid);
    ibuf_pref.pos = 4;
    std::istream is_pref(&ibuf_pref);
    TIFF *rp = TIFFStreamOpen("is_pref_shrink", &is_pref);
    CHECK(rp != nullptr);
    thandle_t rpfd = TIFFClientdata(rp);
    TIFFSizeProc rp_size = TIFFGetSizeProc(rp);
    ibuf_pref.shrink_end_to_zero = true;
    CHECK(rp_size(rpfd) == 0ULL);
    ibuf_pref.shrink_end_to_zero = false;
    TIFFClose(rp);

    // Inject throws in xsputn, seekoff, seekpos -> caught cleanly across C ABI boundary!
    os.exceptions(std::ios::badbit);
    obuf.throw_on_put = true;
    CHECK(os_write(ofd, payload, 4) == -1);
    os.exceptions(std::ios::goodbit);
    os.clear();
    obuf.throw_on_put = false;

    os.exceptions(std::ios::badbit);
    obuf.throw_on_seek = true;
    CHECK(os_seek(ofd, 0ULL, SEEK_SET) == static_cast<toff_t>(-1));
    CHECK(os_size(ofd) == 0ULL);
    os.exceptions(std::ios::goodbit);
    os.clear();
    obuf.throw_on_seek = false;

    os.exceptions(std::ios::badbit);
    obuf.throw_on_seek_end = true;
    CHECK(os_size(ofd) == 0ULL);
    os.exceptions(std::ios::goodbit);
    os.clear();
    obuf.throw_on_seek_end = false;

    // Clear stream before TIFFClose
    os.clear();
    TIFFClose(wt);

    // 2. Throwing std::istream wrapper (xsgetn + seekoff throws)
    FaultyBuf ibuf(valid_tiff);
    std::istream is(&ibuf);
    TIFF *rt = TIFFStreamOpen("throw_is", &is);
    CHECK(rt != nullptr);
    thandle_t ifd = TIFFClientdata(rt);
    TIFFReadWriteProc is_read = TIFFGetReadProc(rt);
    TIFFSeekProc is_seek = TIFFGetSeekProc(rt);
    TIFFSizeProc is_size = TIFFGetSizeProc(rt);

    uint8_t rbuf[8] = {0};
    is.exceptions(std::ios::badbit);
    ibuf.throw_on_get = true;
    CHECK(is_read(ifd, rbuf, 4) == -1);
    is.exceptions(std::ios::goodbit);
    is.clear();
    ibuf.throw_on_get = false;

    is.exceptions(std::ios::badbit);
    ibuf.throw_on_seek = true;
    CHECK(is_seek(ifd, 0ULL, SEEK_SET) == static_cast<toff_t>(-1));
    CHECK(is_size(ifd) == 0ULL);
    is.exceptions(std::ios::goodbit);
    is.clear();
    ibuf.throw_on_seek = false;

    is.exceptions(std::ios::badbit);
    ibuf.throw_on_seek_end = true;
    CHECK(is_size(ifd) == 0ULL);
    is.exceptions(std::ios::goodbit);
    is.clear();
    ibuf.throw_on_seek_end = false;

    TIFFClose(rt);

    // 3. Trigger throwing std::streambuf THROUGH Rust FFI frames (WriteEncodedStrip, WriteDirectory,
    //    Flush, ReadEncodedStrip, ReadDirectory, TIFFClose) -> clean error returns & zero leak!
    {
        FaultyBuf wfb;
        std::ostream wos(&wfb);
        TIFF *wf = TIFFStreamOpen("rust_throw_w", &wos);
        CHECK(wf != nullptr);
        CHECK(TIFFSetField(wf, TIFFTAG_IMAGEWIDTH, 4U) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_IMAGELENGTH, 2U) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
        uint8_t px8[8] = {1, 2, 3, 4, 5, 6, 7, 8};

        wos.exceptions(std::ios::badbit);
        wfb.throw_on_put = true;
        CHECK(TIFFWriteEncodedStrip(wf, 0U, px8, 8) == -1);
        wos.exceptions(std::ios::goodbit);
        wos.clear();
        wfb.throw_on_put = false;

        CHECK(TIFFWriteEncodedStrip(wf, 0U, px8, 8) == 8);

        wos.exceptions(std::ios::badbit);
        wfb.throw_on_put = true;
        CHECK(TIFFWriteDirectory(wf) == 0);
        wos.exceptions(std::ios::goodbit);
        wos.clear();
        wfb.throw_on_put = false;
        CHECK(TIFFWriteDirectory(wf) == 1);

        CHECK(TIFFSetField(wf, TIFFTAG_IMAGEWIDTH, 4U) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_IMAGELENGTH, 2U) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(wf, TIFFTAG_ROWSPERSTRIP, 2U) == 1);
        CHECK(TIFFWriteEncodedStrip(wf, 0U, px8, 8) == 8);

        wos.exceptions(std::ios::badbit);
        wfb.throw_on_seek = true;
        CHECK(TIFFFlush(wf) == 0);
        wos.exceptions(std::ios::goodbit);
        wos.clear();
        wfb.throw_on_seek = false;

        // TIFFClose while stream throws on put/seek must not throw across C ABI or leak
        wos.exceptions(std::ios::badbit);
        wfb.throw_on_put = true;
        TIFFClose(wf);
    }

    {
        // Multi-directory bytes generated via readable+writable TIFFOpen for read-path throws through Rust FFI
        ScopedTempDir td;
        std::string mpath = td.file("multi_seed.tif");
        TIFF *mw = TIFFOpen(mpath.c_str(), "w");
        CHECK(mw != nullptr);
        write_4x2_gray_tiff(mw, 1U);
        write_4x2_gray_tiff(mw, 2U);
        TIFFClose(mw);

        FaultyBuf rfb(slurp_file(mpath));
        std::istream ris(&rfb);
        TIFF *rf = TIFFStreamOpen("rust_throw_r", &ris);
        CHECK(rf != nullptr);

        uint8_t out8[8] = {0};
        ris.exceptions(std::ios::badbit);
        rfb.throw_on_get = true;
        CHECK(TIFFReadEncodedStrip(rf, 0U, out8, 8) == -1);
        ris.exceptions(std::ios::goodbit);
        ris.clear();
        rfb.throw_on_get = false;

        ris.exceptions(std::ios::badbit);
        rfb.throw_on_get = true;
        rfb.throw_on_seek = true;
        CHECK(TIFFReadDirectory(rf) == 0);
        ris.exceptions(std::ios::goodbit);
        ris.clear();
        rfb.throw_on_get = false;
        rfb.throw_on_seek = false;

        ris.exceptions(std::ios::badbit);
        rfb.throw_on_seek = true;
        TIFFClose(rf);
    }

    // 4. Mid-fill 4096-byte chunked write failure in _tiffosSeekProc (!os->good() break)
    {
        FaultyBuf mfb;
        std::ostream mos(&mfb);
        TIFF *mf = TIFFStreamOpen("midfill", &mos);
        CHECK(mf != nullptr);
        thandle_t mfd = TIFFClientdata(mf);
        TIFFSeekProc mseek = TIFFGetSeekProc(mf);
        TIFFSizeProc msize = TIFFGetSizeProc(mf);
        toff_t base = msize(mfd);
        CHECK(base >= 8ULL);
        int puts_before = mfb.puts_seen;
        mfb.reject_seek_past_eof = true;
        mfb.fail_write_after_puts = puts_before + 1;
        CHECK(mseek(mfd, base + 10000ULL, SEEK_SET) == static_cast<toff_t>(-1));
        CHECK(mfb.puts_seen == puts_before + 1);
        mfb.fail_write_after_puts = -1;
        mfb.reject_seek_past_eof = false;
        mos.clear();
        TIFFClose(mf);
    }
}

void test_visionworkbench_unwind_and_streams() {
    // 1. VisionWorkbench-style C++ exception unwind from TIFFErrorHandler across extern "C-unwind"
    {
        ScopedErrorHandler guard(throwing_error_handler);
        bool caught = false;
        try {
            (void)TIFFOpen("/nonexistent_libtiff_rs_vw_probe.tif", "r");
        } catch (const std::runtime_error &e) {
            caught = (std::strcmp(e.what(), "vw_err") == 0);
        }
        CHECK(caught);

        // Also unwind out of an open-handle error through Rust FFI frames cleanly
        std::ostringstream os;
        TIFF *tw = TIFFStreamOpen("vw_open", &os);
        CHECK(tw != nullptr);
        write_4x2_gray_tiff(tw, 7U);
        TIFFClose(tw);

        std::istringstream is(os.str());
        TIFF *tr = TIFFStreamOpen("vw_open_r", &is);
        CHECK(tr != nullptr);
        uint8_t dummy[8] = {0};
        bool caught_open = false;
        try {
            (void)TIFFReadEncodedStrip(tr, 999U, dummy, 8);
        } catch (const std::runtime_error &e) {
            caught_open = (std::strcmp(e.what(), "vw_err") == 0);
        }
        CHECK(caught_open);
        TIFFClose(tr);
    }

    // 2. Compressed multi-IFD (LZW tiled + Deflate striped) + std::fstream + BigTIFF stream readback
    {
        ScopedTempDir td;
        std::string comp_path = td.file("comp_multi.tif");
        TIFF *w = TIFFOpen(comp_path.c_str(), "w");
        CHECK(w != nullptr);

        // IFD 0: LZW tiled
        CHECK(TIFFSetField(w, TIFFTAG_IMAGEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_IMAGELENGTH, 16U) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_TILEWIDTH, 16U) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_TILELENGTH, 16U) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_SAMPLESPERPIXEL, 1) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_COMPRESSION, COMPRESSION_LZW) == 1);
        uint8_t tile0[256];
        for (int i = 0; i < 256; i++) {
            tile0[i] = static_cast<uint8_t>((i * 5) & 0xFF);
        }
        CHECK(TIFFWriteEncodedTile(w, 0U, tile0, 256) == 256);
        CHECK(TIFFWriteDirectory(w) == 1);

        // IFD 1: Deflate striped
        CHECK(TIFFSetField(w, TIFFTAG_IMAGEWIDTH, 8U) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_IMAGELENGTH, 4U) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_BITSPERSAMPLE, 8) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_SAMPLESPERPIXEL, 3) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_COMPRESSION, COMPRESSION_ADOBE_DEFLATE) == 1);
        CHECK(TIFFSetField(w, TIFFTAG_ROWSPERSTRIP, 4U) == 1);
        uint8_t strip1[8 * 4 * 3];
        for (std::size_t i = 0; i < sizeof(strip1); i++) {
            strip1[i] = static_cast<uint8_t>((i * 3U + 11U) & 0xFFU);
        }
        CHECK(TIFFWriteEncodedStrip(w, 0U, strip1, static_cast<tmsize_t>(sizeof(strip1))) ==
              static_cast<tmsize_t>(sizeof(strip1)));
        CHECK(TIFFWriteDirectory(w) == 1);
        TIFFClose(w);

        std::istringstream iss(slurp_file(comp_path));
        TIFF *r = TIFFStreamOpen("comp_multi_r", &iss);
        CHECK(r != nullptr);
        uint8_t tile_out[256] = {0};
        CHECK(TIFFReadEncodedTile(r, 0U, tile_out, 256) == 256);
        CHECK(std::memcmp(tile_out, tile0, sizeof(tile0)) == 0);
        CHECK(TIFFReadDirectory(r) == 1);
        uint8_t strip_out[8 * 4 * 3] = {0};
        CHECK(TIFFReadEncodedStrip(r, 0U, strip_out, static_cast<tmsize_t>(sizeof(strip_out))) ==
              static_cast<tmsize_t>(sizeof(strip_out)));
        CHECK(std::memcmp(strip_out, strip1, sizeof(strip1)) == 0);
        TIFFClose(r);

        // std::fstream write + read round-trip
        std::string fspath = td.file("stream_test.tif");
        {
            std::fstream fs(fspath,
                            std::ios::in | std::ios::out | std::ios::binary | std::ios::trunc);
            CHECK(fs.is_open());
            TIFF *fw = TIFFStreamOpen("fs_w", static_cast<std::ostream *>(&fs));
            CHECK(fw != nullptr);
            write_4x2_gray_tiff(fw, 42U);
            TIFFClose(fw);

            fs.seekg(0, std::ios::beg);
            TIFF *fr = TIFFStreamOpen("fs_r", static_cast<std::istream *>(&fs));
            CHECK(fr != nullptr);
            uint8_t fpx[8] = {0};
            CHECK(TIFFReadEncodedStrip(fr, 0U, fpx, 8) == 8);
            for (int i = 0; i < 8; i++) {
                CHECK(fpx[i] == static_cast<uint8_t>(42 + i));
            }
            TIFFClose(fr);
        }

        // BigTIFF stream read round-trip
        std::string btpath = td.file("bigtiff_stream.tif");
        TIFF *bt = TIFFOpen(btpath.c_str(), "w8");
        CHECK(bt != nullptr);
        write_4x2_gray_tiff(bt, 120U);
        TIFFClose(bt);

        {
            std::ifstream bfs(btpath, std::ios::in | std::ios::binary);
            CHECK(bfs.is_open());
            TIFF *br = TIFFStreamOpen("big_is", &bfs);
            CHECK(br != nullptr && TIFFIsBigTIFF(br) == 1);
            uint8_t bpx[8] = {0};
            CHECK(TIFFReadEncodedStrip(br, 0U, bpx, 8) == 8);
            for (int i = 0; i < 8; i++) {
                CHECK(bpx[i] == static_cast<uint8_t>(120 + i));
            }
            TIFFClose(br);
        }
    }
}

}  // namespace

int main() {
    TIFFErrorHandler prev_err = TIFFSetErrorHandler(silent_error_handler);

    test_null_and_invalid_open_guards();
    test_sstream_roundtrip_and_uninit_tellp();
    test_throwing_streambuf_and_fault_branches();
    test_visionworkbench_unwind_and_streams();

    (void)TIFFSetErrorHandler(prev_err);
    std::printf("PASS: test_tiffxx (all C++ stream, fault, and exception-firewall tests passed)\n");
    return 0;
}
