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
 * LibTIFF C++ stream bridge (libtiffxx) matching upstream tif_stream.cxx.
 * Every C++ stream operation is wrapped in try { ... } catch (...) { ... }
 * so no C++ exception can ever unwind across extern "C" Rust FFI frames.
 */

#include "tiffio.hxx"

#include <cstdint>
#include <cstdio>

static_assert(sizeof(std::streamsize) == sizeof(tmsize_t),
              "std::streamsize must match tmsize_t width");
static_assert(sizeof(std::ios::off_type) == sizeof(uint64_t),
              "std::ios::off_type must match uint64_t width");

namespace {

struct TiffIsData {
    std::istream *stream;
    std::ios::pos_type start_pos;
};

struct TiffOsData {
    std::ostream *stream;
    std::ios::pos_type start_pos;
};

}  // namespace

extern "C" {

static tmsize_t _tiffosReadProc(thandle_t, void *, tmsize_t) {
    return 0;
}

static tmsize_t _tiffisReadProc(thandle_t fd, void *buf, tmsize_t size) {
    try {
        TiffIsData *data = reinterpret_cast<TiffIsData *>(fd);
        if (!data || !data->stream || (!buf && size > 0) || size < 0) {
            return static_cast<tmsize_t>(-1);
        }
        std::streamsize request_size = static_cast<std::streamsize>(size);
        data->stream->read(static_cast<char *>(buf), request_size);
        return static_cast<tmsize_t>(data->stream->gcount());
    } catch (...) {
        return static_cast<tmsize_t>(-1);
    }
}

static tmsize_t _tiffosWriteProc(thandle_t fd, void *buf, tmsize_t size) {
    try {
        TiffOsData *data = reinterpret_cast<TiffOsData *>(fd);
        if (!data || !data->stream || (!buf && size > 0) || size < 0) {
            return static_cast<tmsize_t>(-1);
        }
        std::ostream *os = data->stream;
        std::ios::pos_type pos = os->tellp();
        if (pos == std::ios::pos_type(-1)) {
            return static_cast<tmsize_t>(-1);
        }
        std::streamsize request_size = static_cast<std::streamsize>(size);
        os->write(static_cast<const char *>(buf), request_size);
        if (os->fail()) {
            return static_cast<tmsize_t>(-1);
        }
        std::ios::pos_type after = os->tellp();
        if (after == std::ios::pos_type(-1) || after < pos) {
            return static_cast<tmsize_t>(-1);
        }
        return static_cast<tmsize_t>(after - pos);
    } catch (...) {
        return static_cast<tmsize_t>(-1);
    }
}

static tmsize_t _tiffisWriteProc(thandle_t, void *, tmsize_t) {
    return 0;
}

static uint64_t _tiffosSeekProc(thandle_t fd, uint64_t off, int whence) {
    try {
        TiffOsData *data = reinterpret_cast<TiffOsData *>(fd);
        if (!data || !data->stream) {
            return static_cast<uint64_t>(-1);
        }
        std::ostream *os = data->stream;
        if (os->fail()) {
            return static_cast<uint64_t>(-1);
        }

        switch (whence) {
            case SEEK_SET: {
                uint64_t start = static_cast<uint64_t>(data->start_pos);
                if (off > UINT64_MAX - start) {
                    return static_cast<uint64_t>(-1);
                }
                uint64_t new_offset = start + off;
                std::ios::off_type offset = static_cast<std::ios::off_type>(new_offset);
                if (offset < 0 || static_cast<uint64_t>(offset) != new_offset) {
                    return static_cast<uint64_t>(-1);
                }
                os->seekp(offset, std::ios::beg);
                break;
            }
            case SEEK_CUR: {
                std::ios::off_type offset = static_cast<std::ios::off_type>(off);
                os->seekp(offset, std::ios::cur);
                break;
            }
            case SEEK_END: {
                std::ios::off_type offset = static_cast<std::ios::off_type>(off);
                os->seekp(offset, std::ios::end);
                break;
            }
            default:
                return static_cast<uint64_t>(-1);
        }

        // Work around ostringstream refusing to seek past EOF by zero-filling intermediate gap.
        // Only applies to forward seeks (SEEK_SET or positive SEEK_CUR/SEEK_END offset); negative
        // SEEK_CUR/SEEK_END offsets that seek before BOF must fail rather than wrap to 2^64.
        if (os->fail() && (whence == SEEK_SET || static_cast<std::ios::off_type>(off) > 0)) {
            std::ios::iostate old_state = os->rdstate();
            std::ios::pos_type origin = std::ios::pos_type(-1);

            os->clear(os->rdstate() & ~std::ios::failbit);
            switch (whence) {
                case SEEK_SET:
                default:
                    origin = data->start_pos;
                    break;
                case SEEK_CUR:
                    origin = os->tellp();
                    break;
                case SEEK_END:
                    os->seekp(0, std::ios::end);
                    origin = os->tellp();
                    break;
            }
            os->clear(old_state);

            if (origin != std::ios::pos_type(-1) && static_cast<std::streamoff>(origin) >= 0) {
                uint64_t orig_u = static_cast<uint64_t>(origin);
                uint64_t start_u = static_cast<uint64_t>(data->start_pos);
                if (off <= static_cast<uint64_t>(INT64_MAX) - orig_u && (orig_u + off) > start_u) {
                    uint64_t target = orig_u + off;
                    os->clear(os->rdstate() & ~std::ios::failbit);
                    os->seekp(0, std::ios::end);
                    std::ios::pos_type end_pos = os->tellp();
                    if (end_pos != std::ios::pos_type(-1) &&
                        static_cast<std::streamoff>(end_pos) >= 0 &&
                        target >= static_cast<uint64_t>(end_pos)) {
                        uint64_t num_fill = target - static_cast<uint64_t>(end_pos);
                        static const char zeros[4096] = {0};
                        while (num_fill > 0) {
                            uint64_t chunk = num_fill > sizeof(zeros) ? sizeof(zeros) : num_fill;
                            os->write(zeros, static_cast<std::streamsize>(chunk));
                            if (!os->good()) {
                                break;
                            }
                            num_fill -= chunk;
                        }
                    }
                    os->seekp(static_cast<std::ios::off_type>(target), std::ios::beg);
                }
            }
        }

        if (os->fail()) {
            return static_cast<uint64_t>(-1);
        }
        std::ios::pos_type cur = os->tellp();
        if (cur == std::ios::pos_type(-1) || cur < data->start_pos) {
            return static_cast<uint64_t>(-1);
        }
        return static_cast<uint64_t>(cur - data->start_pos);
    } catch (...) {
        return static_cast<uint64_t>(-1);
    }
}

static uint64_t _tiffisSeekProc(thandle_t fd, uint64_t off, int whence) {
    try {
        TiffIsData *data = reinterpret_cast<TiffIsData *>(fd);
        if (!data || !data->stream) {
            return static_cast<uint64_t>(-1);
        }
        std::istream *is = data->stream;

        switch (whence) {
            case SEEK_SET: {
                uint64_t start = static_cast<uint64_t>(data->start_pos);
                if (off > UINT64_MAX - start) {
                    return static_cast<uint64_t>(-1);
                }
                uint64_t new_offset = start + off;
                std::ios::off_type offset = static_cast<std::ios::off_type>(new_offset);
                if (offset < 0 || static_cast<uint64_t>(offset) != new_offset) {
                    return static_cast<uint64_t>(-1);
                }
                is->seekg(offset, std::ios::beg);
                break;
            }
            case SEEK_CUR: {
                std::ios::off_type offset = static_cast<std::ios::off_type>(off);
                is->seekg(offset, std::ios::cur);
                break;
            }
            case SEEK_END: {
                std::ios::off_type offset = static_cast<std::ios::off_type>(off);
                is->seekg(offset, std::ios::end);
                break;
            }
            default:
                return static_cast<uint64_t>(-1);
        }

        if (is->fail()) {
            return static_cast<uint64_t>(-1);
        }
        std::ios::pos_type cur = is->tellg();
        if (cur == std::ios::pos_type(-1) || cur < data->start_pos) {
            return static_cast<uint64_t>(-1);
        }
        return static_cast<uint64_t>(cur - data->start_pos);
    } catch (...) {
        return static_cast<uint64_t>(-1);
    }
}

static uint64_t _tiffosSizeProc(thandle_t fd) {
    try {
        TiffOsData *data = reinterpret_cast<TiffOsData *>(fd);
        if (!data || !data->stream) {
            return 0;
        }
        std::ostream *os = data->stream;
        std::ios::pos_type pos = os->tellp();
        if (pos == std::ios::pos_type(-1)) {
            return 0;
        }
        os->seekp(0, std::ios::end);
        std::ios::pos_type len = os->tellp();
        os->seekp(pos);
        if (len == std::ios::pos_type(-1) || len < data->start_pos) {
            return 0;
        }
        return static_cast<uint64_t>(len - data->start_pos);
    } catch (...) {
        return 0;
    }
}

static uint64_t _tiffisSizeProc(thandle_t fd) {
    try {
        TiffIsData *data = reinterpret_cast<TiffIsData *>(fd);
        if (!data || !data->stream) {
            return 0;
        }
        std::istream *is = data->stream;
        std::ios::pos_type pos = is->tellg();
        if (pos == std::ios::pos_type(-1)) {
            return 0;
        }
        is->seekg(0, std::ios::end);
        std::ios::pos_type len = is->tellg();
        is->seekg(pos);
        if (len == std::ios::pos_type(-1) || len < data->start_pos) {
            return 0;
        }
        return static_cast<uint64_t>(len - data->start_pos);
    } catch (...) {
        return 0;
    }
}

static int _tiffosCloseProc(thandle_t fd) {
    try {
        // Non-owning wrapper: caller owns the underlying std::ostream.
        delete reinterpret_cast<TiffOsData *>(fd);
        return 0;
    } catch (...) {
        return -1;
    }
}

static int _tiffisCloseProc(thandle_t fd) {
    try {
        // Non-owning wrapper: caller owns the underlying std::istream.
        delete reinterpret_cast<TiffIsData *>(fd);
        return 0;
    } catch (...) {
        return -1;
    }
}

static int _tiffDummyMapProcCxx(thandle_t, void **base, toff_t *size) {
    (void)base;
    (void)size;
    return 0;
}

static void _tiffDummyUnmapProcCxx(thandle_t, void *base, toff_t size) {
    (void)base;
    (void)size;
}

}  // extern "C"

TIFF *TIFFStreamOpen(const char *name, std::ostream *os) {
    if (!name || !os) {
        return nullptr;
    }
    try {
        // Work around ostringstream returning tellp() == -1 when empty by seeding one byte.
        if (!os->fail() && static_cast<std::streamoff>(os->tellp()) < 0) {
            *os << '\0';
            os->seekp(0);
        }
        std::ios::pos_type start = os->tellp();
        if (os->fail() || start == std::ios::pos_type(-1)) {
            return nullptr;
        }
        TiffOsData *data = new TiffOsData{os, start};
        TIFF *tif = TIFFClientOpen(
            name, "wm", reinterpret_cast<thandle_t>(data), _tiffosReadProc, _tiffosWriteProc,
            _tiffosSeekProc, _tiffosCloseProc, _tiffosSizeProc, _tiffDummyMapProcCxx,
            _tiffDummyUnmapProcCxx);
        if (!tif) {
            delete data;
        }
        return tif;
    } catch (...) {
        return nullptr;
    }
}

TIFF *TIFFStreamOpen(const char *name, std::istream *is) {
    if (!name || !is) {
        return nullptr;
    }
    try {
        std::ios::pos_type start = is->tellg();
        if (is->fail() || start == std::ios::pos_type(-1)) {
            return nullptr;
        }
        TiffIsData *data = new TiffIsData{is, start};
        TIFF *tif = TIFFClientOpen(
            name, "rm", reinterpret_cast<thandle_t>(data), _tiffisReadProc, _tiffisWriteProc,
            _tiffisSeekProc, _tiffisCloseProc, _tiffisSizeProc, _tiffDummyMapProcCxx,
            _tiffDummyUnmapProcCxx);
        if (!tif) {
            delete data;
        }
        return tif;
    } catch (...) {
        return nullptr;
    }
}
