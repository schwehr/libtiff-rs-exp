#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

ARCH_DIR="$(dpkg-architecture -qDEB_HOST_MULTIARCH 2>/dev/null || echo "$(uname -m)-linux-gnu")"
SYS_LIB_DIR="/usr/lib/$ARCH_DIR"
if [ ! -f "$SYS_LIB_DIR/libtiff.so.6" ] && command -v pkg-config >/dev/null 2>&1; then
    PC_LIBDIR="$(env -u PKG_CONFIG_PATH pkg-config --variable=libdir libtiff-4 2>/dev/null || true)"
    if [ -n "$PC_LIBDIR" ] && [ -f "$PC_LIBDIR/libtiff.so.6" ]; then
        SYS_LIB_DIR="$PC_LIBDIR"
    fi
fi
if [ ! -f "$SYS_LIB_DIR/libtiff.so.6" ]; then
    SYS_LIB_DIR="/usr/lib/x86_64-linux-gnu"
fi
SYS_LIBTIFF="$SYS_LIB_DIR/libtiff.so.6"
if [ ! -e "$SYS_LIBTIFF" ]; then
    echo "ERROR: System LibTIFF not found at $SYS_LIBTIFF" >&2
    exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_bench.XXXXXX")"
cleanup() {
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT

C_SRC="$TMP_DIR/c_bench.c"

cat > "$C_SRC" <<'EOF'
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <tiffio.h>

typedef struct {
    uint8_t *data;
    toff_t size;
    toff_t cap;
    toff_t pos;
} MemBuf;

static tmsize_t mem_read(thandle_t h, void *buf, tmsize_t size) {
    MemBuf *m = (MemBuf *)h;
    if (m->pos >= m->size) return 0;
    toff_t avail = m->size - m->pos;
    tmsize_t n = (tmsize_t)((toff_t)size < avail ? (toff_t)size : avail);
    memcpy(buf, m->data + m->pos, (size_t)n);
    m->pos += (toff_t)n;
    return n;
}

static tmsize_t mem_write(thandle_t h, void *buf, tmsize_t size) {
    MemBuf *m = (MemBuf *)h;
    toff_t end = m->pos + (toff_t)size;
    if (end > m->cap) {
        toff_t new_cap = m->cap ? m->cap * 2 : 4096;
        while (new_cap < end) new_cap *= 2;
        uint8_t *p = (uint8_t *)realloc(m->data, (size_t)new_cap);
        if (!p) return -1;
        m->data = p;
        m->cap = new_cap;
    }
    memcpy(m->data + m->pos, buf, (size_t)size);
    m->pos = end;
    if (end > m->size) m->size = end;
    return size;
}

static toff_t mem_seek(thandle_t h, toff_t off, int whence) {
    MemBuf *m = (MemBuf *)h;
    toff_t target = 0;
    if (whence == SEEK_SET) target = off;
    else if (whence == SEEK_CUR) target = m->pos + off;
    else if (whence == SEEK_END) target = m->size + off;
    m->pos = target;
    return target;
}

static int mem_close(thandle_t h) {
    (void)h;
    return 0;
}

static toff_t mem_size(thandle_t h) {
    return ((MemBuf *)h)->size;
}

static double now_sec(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec * 1e-9;
}

static void *xmalloc(size_t n) {
    void *p = malloc(n);
    if (!p) {
        fprintf(stderr, "malloc(%zu) failed\n", n);
        exit(2);
    }
    return p;
}

#define BENCH_SET_FIELD(t, tag, ...) \
    do { \
        if (TIFFSetField((t), (tag), __VA_ARGS__) != 1) { \
            fprintf(stderr, "TIFFSetField(%u) failed\n", (unsigned)(tag)); \
            exit(2); \
        } \
    } while (0)

static uint8_t *gen_rgb8(size_t w, size_t h, size_t *out_len) {
    size_t n = w * h * 3;
    uint8_t *out = (uint8_t *)xmalloc(n);
    size_t idx = 0;
    for (size_t y = 0; y < h; y++) {
        for (size_t x = 0; x < w; x++) {
            size_t block = ((x / 8) + (y / 4)) & 0xFF;
            size_t smooth = ((x * 2 + y * 3) / 4) & 0xFF;
            out[idx++] = (uint8_t)((x & 3) < 2 ? block : smooth);
            out[idx++] = (uint8_t)((smooth + x / 16) & 0xFF);
            out[idx++] = (uint8_t)((block ^ (y / 8)) & 0xFF);
        }
    }
    *out_len = n;
    return out;
}

static uint8_t *gen_bilevel(size_t w, size_t h, size_t *out_len) {
    size_t rb = (w + 7) / 8;
    size_t n = rb * h;
    uint8_t *out = (uint8_t *)xmalloc(n);
    size_t idx = 0;
    for (size_t y = 0; y < h; y++) {
        for (size_t xb = 0; xb < rb; xb++) {
            uint8_t b = 0;
            for (size_t bit = 0; bit < 8; bit++) {
                size_t x = xb * 8 + bit;
                if (x < w && (((x / 17) + (y / 11)) % 5 == 0 || (((x / 5) ^ (y / 7)) & 7) == 0)) {
                    b |= (uint8_t)(0x80 >> bit);
                }
            }
            out[idx++] = b;
        }
    }
    *out_len = n;
    return out;
}

static uint8_t *gen_rgb_f32(size_t w, size_t h, size_t *out_len) {
    size_t n = w * h * 3 * sizeof(float);
    uint8_t *out = (uint8_t *)xmalloc(n);
    float *f = (float *)out;
    size_t idx = 0;
    for (size_t y = 0; y < h; y++) {
        for (size_t x = 0; x < w; x++) {
            float fx = (float)x * 0.0125f + 1.0f;
            float fy = (float)y * 0.025f + 0.5f;
            f[idx++] = fx + fy * 0.5f;
            f[idx++] = fx * 0.75f + fy;
            f[idx++] = fy * 1.25f - fx * 0.1f;
        }
    }
    *out_len = n;
    return out;
}

static void encode_c(
    MemBuf *mb, uint32_t w, uint32_t h, uint16_t bps, uint16_t spp,
    uint16_t photo, uint16_t sf, uint16_t comp, uint16_t pred, uint32_t rps,
    uint32_t extra_tag, int extra_val,
    const uint8_t *pixels, size_t pixel_len
) {
    mb->size = 0;
    mb->pos = 0;
    TIFF *t = TIFFClientOpen("bench", "wl", (thandle_t)mb,
        mem_read, mem_write, mem_seek, mem_close, mem_size, NULL, NULL);
    if (!t) {
        fprintf(stderr, "TIFFClientOpen(wl) failed\n");
        exit(2);
    }
    BENCH_SET_FIELD(t, TIFFTAG_IMAGEWIDTH, w);
    BENCH_SET_FIELD(t, TIFFTAG_IMAGELENGTH, h);
    BENCH_SET_FIELD(t, TIFFTAG_BITSPERSAMPLE, bps);
    BENCH_SET_FIELD(t, TIFFTAG_SAMPLESPERPIXEL, spp);
    BENCH_SET_FIELD(t, TIFFTAG_PHOTOMETRIC, photo);
    BENCH_SET_FIELD(t, TIFFTAG_SAMPLEFORMAT, sf);
    BENCH_SET_FIELD(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    BENCH_SET_FIELD(t, TIFFTAG_COMPRESSION, comp);
    if (pred != PREDICTOR_NONE) BENCH_SET_FIELD(t, TIFFTAG_PREDICTOR, pred);
    if (extra_tag != 0) BENCH_SET_FIELD(t, (ttag_t)extra_tag, extra_val);
    BENCH_SET_FIELD(t, TIFFTAG_ROWSPERSTRIP, rps);

    uint32_t nstrips = TIFFNumberOfStrips(t);
    tsize_t stripsz = TIFFStripSize(t);
    for (uint32_t s = 0; s < nstrips; s++) {
        size_t start = (size_t)s * (size_t)stripsz;
        size_t len = pixel_len - start;
        if (len > (size_t)stripsz) len = (size_t)stripsz;
        if (TIFFWriteEncodedStrip(t, s, (void *)(pixels + start), (tsize_t)len) < 0) {
            fprintf(stderr, "TIFFWriteEncodedStrip failed on strip %u\n", s);
            exit(2);
        }
    }
    TIFFClose(t);
}

static void decode_c(MemBuf *mb, uint8_t *out, size_t out_len) {
    mb->pos = 0;
    TIFF *t = TIFFClientOpen("bench", "r", (thandle_t)mb,
        mem_read, mem_write, mem_seek, mem_close, mem_size, NULL, NULL);
    if (!t) {
        fprintf(stderr, "TIFFClientOpen(r) failed\n");
        exit(2);
    }
    uint32_t nstrips = TIFFNumberOfStrips(t);
    tsize_t stripsz = TIFFStripSize(t);
    for (uint32_t s = 0; s < nstrips; s++) {
        size_t start = (size_t)s * (size_t)stripsz;
        size_t avail = out_len - start;
        if (avail > (size_t)stripsz) avail = (size_t)stripsz;
        if (TIFFReadEncodedStrip(t, s, out + start, (tsize_t)avail) < 0) {
            fprintf(stderr, "TIFFReadEncodedStrip failed on strip %u\n", s);
            exit(2);
        }
    }
    TIFFClose(t);
}

static void bench_case(
    const char *label, uint32_t w, uint32_t h, uint16_t bps, uint16_t spp,
    uint16_t photo, uint16_t sf, uint16_t comp, uint16_t pred, uint32_t rps,
    size_t iters, uint32_t extra_tag, int extra_val, int lossy,
    const uint8_t *pixels, size_t len
) {
    MemBuf mb = { NULL, 0, 0, 0 };
    uint8_t *dec = (uint8_t *)xmalloc(len);
    encode_c(&mb, w, h, bps, spp, photo, sf, comp, pred, rps, extra_tag, extra_val, pixels, len);
    decode_c(&mb, dec, len);
    if (lossy) {
        double sum_sq = 0.0;
        for (size_t i = 0; i < len; i++) {
            double d = (double)dec[i] - (double)pixels[i];
            sum_sq += d * d;
        }
        double mse = sum_sq / (double)(len > 0 ? len : 1);
        if (mse > 400.0) {
            fprintf(stderr, "C lossy decode MSE %.2f > 400.0 on %s\n", mse, label);
            exit(2);
        }
    } else if (memcmp(dec, pixels, len) != 0) {
        fprintf(stderr, "C decode verification mismatch on %s\n", label);
        exit(2);
    }

    double total_mb = ((double)len * (double)iters) / (1024.0 * 1024.0);
    double t0 = now_sec();
    for (size_t i = 0; i < iters; i++) {
        encode_c(&mb, w, h, bps, spp, photo, sf, comp, pred, rps, extra_tag, extra_val, pixels, len);
    }
    double enc_s = now_sec() - t0;

    double t1 = now_sec();
    for (size_t i = 0; i < iters; i++) {
        decode_c(&mb, dec, len);
    }
    double dec_s = now_sec() - t1;
    if (enc_s <= 0.0 || dec_s <= 0.0) {
        fprintf(stderr, "Invalid non-positive timing on %s (enc_s=%.9f dec_s=%.9f)\n",
                label, enc_s, dec_s);
        exit(2);
    }

    printf("%s|%.2f|%.2f|%llu\n", label, total_mb / enc_s, total_mb / dec_s,
           (unsigned long long)mb.size);
    free(mb.data);
    free(dec);
}

int main(void) {
    size_t rgb_len = 0, bw_len = 0, f32_len = 0;
    uint8_t *rgb = gen_rgb8(1024, 512, &rgb_len);
    uint8_t *bw = gen_bilevel(2048, 1024, &bw_len);
    uint8_t *f32 = gen_rgb_f32(512, 512, &f32_len);

    bench_case("None", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_NONE, PREDICTOR_NONE, 64, 30, 0, 0, 0, rgb, rgb_len);
    bench_case("PackBits", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_PACKBITS, PREDICTOR_NONE, 64, 30, 0, 0, 0, rgb, rgb_len);
    bench_case("LZW", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_LZW, PREDICTOR_NONE, 64, 20, 0, 0, 0, rgb, rgb_len);
    bench_case("CCITT G4", 2048, 1024, 1, 1, PHOTOMETRIC_MINISWHITE, SAMPLEFORMAT_UINT, COMPRESSION_CCITTFAX4, PREDICTOR_NONE, 128, 40, 0, 0, 0, bw, bw_len);
    bench_case("Predictor 2 (LZW)", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_LZW, PREDICTOR_HORIZONTAL, 64, 20, 0, 0, 0, rgb, rgb_len);
    bench_case("Predictor 3 (LZW f32)", 512, 512, 32, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_IEEEFP, COMPRESSION_LZW, PREDICTOR_FLOATINGPOINT, 64, 15, 0, 0, 0, f32, f32_len);

    bench_case("Deflate", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_ADOBE_DEFLATE, PREDICTOR_NONE, 64, 15, 0, 0, 0, rgb, rgb_len);
    bench_case("Zstd", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_ZSTD, PREDICTOR_NONE, 64, 15, 0, 0, 0, rgb, rgb_len);
    bench_case("LZMA", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_LZMA, PREDICTOR_NONE, 64, 5, 0, 0, 0, rgb, rgb_len);
    bench_case("LERC", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_LERC, PREDICTOR_NONE, 64, 15, 0, 0, 0, rgb, rgb_len);
    bench_case("WebP", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_WEBP, PREDICTOR_NONE, 64, 10, TIFFTAG_WEBP_LOSSLESS, 1, 0, rgb, rgb_len);
    bench_case("JPEG", 1024, 512, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, PREDICTOR_NONE, 64, 20, TIFFTAG_JPEGQUALITY, 90, 1, rgb, rgb_len);

    free(rgb);
    free(bw);
    free(f32);
    return 0;
}
EOF

CC_BIN="${CC:-gcc}"
DIST_DIR="${DIST_DIR:-$ROOT/dist}"
DIST_LIB="$DIST_DIR/lib"
DIST_INC="$DIST_DIR/include"
OUR_LIBTIFF="$DIST_LIB/libtiff.so.6"

if [ ! -f "$OUR_LIBTIFF" ] || [ ! -f "$DIST_INC/tiffio.h" ]; then
    echo "=== Building missing release artifacts in $DIST_DIR ==="
    DIST_DIR="$DIST_DIR" "$ROOT/scripts/build_release_libs.sh" release
fi

C_BIN_SYS="$TMP_DIR/c_bench_sys"
C_BIN_OURS="$TMP_DIR/c_bench_ours"

echo "=== Building C comparison benchmark against System $SYS_LIBTIFF ==="
"$CC_BIN" -O3 "$C_SRC" "$SYS_LIBTIFF" -Wl,-rpath,"$SYS_LIB_DIR" -o "$C_BIN_SYS"

echo "=== Building C comparison benchmark against libtiff-rs C ABI ($OUR_LIBTIFF) ==="
"$CC_BIN" -O3 -I"$DIST_INC" "$C_SRC" "$OUR_LIBTIFF" -Wl,-rpath,"$DIST_LIB" -o "$C_BIN_OURS"

RESOLVED_OURS_LIB="$(LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" ldd "$C_BIN_OURS" | awk '/libtiff\.so\.6[[:space:]]*=>/ { print $3; exit }')"
EXPECTED_DIST_DIR="$(readlink -f "$DIST_LIB")"
RESOLVED_OURS_REAL="$(readlink -f "$RESOLVED_OURS_LIB" 2>/dev/null || true)"
SYS_LIBTIFF_REAL="$(readlink -f "$SYS_LIBTIFF")"
if [ -z "$RESOLVED_OURS_REAL" ] || [ "$(dirname "$RESOLVED_OURS_REAL")" != "$EXPECTED_DIST_DIR" ] || [ "$RESOLVED_OURS_REAL" = "$SYS_LIBTIFF_REAL" ]; then
    echo "ERROR: c_bench_ours did not resolve libtiff.so.6 from $EXPECTED_DIST_DIR (got '$RESOLVED_OURS_LIB' -> '$RESOLVED_OURS_REAL')" >&2
    LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" ldd "$C_BIN_OURS" >&2
    exit 1
fi

echo "=== Building Rust release codec benchmark (tiff-codecs/examples/codec_bench.rs) ==="
cargo build --release -p tiff-codecs --example codec_bench --quiet
RS_BIN="${CARGO_TARGET_DIR:-$ROOT/target}/release/examples/codec_bench"

RS_OUT="$TMP_DIR/rs.txt"
C_OURS_OUT="$TMP_DIR/c_ours.txt"
C_SYS_OUT="$TMP_DIR/c_sys.txt"

"$RS_BIN" > "$RS_OUT"
LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$C_BIN_OURS" > "$C_OURS_OUT"
env -u LD_LIBRARY_PATH "$C_BIN_SYS" > "$C_SYS_OUT"

python3 - "$RS_OUT" "$C_OURS_OUT" "$C_SYS_OUT" <<'PY'
import sys

def parse(path):
    rows = {}
    order = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            label, enc, dec, sz = line.split("|")
            rows[label] = (float(enc), float(dec), int(sz))
            order.append(label)
    return order, rows

order, rs = parse(sys.argv[1])
_, ours = parse(sys.argv[2])
_, c_sys = parse(sys.argv[3])

missing = [
    f"{side}:{label}"
    for side, tbl in (("c_ours", ours), ("c_sys", c_sys))
    for label in order
    if label not in tbl
]
extra = [
    f"{side}:{label}"
    for side, tbl in (("c_ours", ours), ("c_sys", c_sys))
    for label in sorted(set(tbl) - set(order))
]
if missing or extra:
    if missing:
        print(f"ERROR: Missing benchmark codec row(s): {missing}", file=sys.stderr)
    if extra:
        print(f"ERROR: Unexpected benchmark codec row(s): {extra}", file=sys.stderr)
    sys.exit(1)

print("")
print("=== Codec Throughput Comparison (MB/s): Rust tiff-codecs vs libtiff-rs C ABI (dist/lib/libtiff.so.6) vs System libtiff.so.6 ===")
header = (
    f"{'Codec':<22} | {'Rust Enc':>8} | {'C-ABI Enc':>9} | {'Sys Enc':>8} | {'R/Sys':>6} | {'C/Sys':>6} | "
    f"{'Rust Dec':>8} | {'C-ABI Dec':>9} | {'Sys Dec':>8} | {'R/Sys':>6} | {'C/Sys':>6} | "
    f"{'Rust B':>8} | {'C-ABI B':>8} | {'Sys B':>8}"
)
print(header)
print("-" * len(header))
for label in order:
    r_enc, r_dec, r_sz = rs[label]
    o_enc, o_dec, o_sz = ours[label]
    s_enc, s_dec, s_sz = c_sys[label]
    r_enc_ratio = r_enc / s_enc if s_enc > 0 else 0.0
    o_enc_ratio = o_enc / s_enc if s_enc > 0 else 0.0
    r_dec_ratio = r_dec / s_dec if s_dec > 0 else 0.0
    o_dec_ratio = o_dec / s_dec if s_dec > 0 else 0.0
    print(
        f"{label:<22} | {r_enc:8.1f} | {o_enc:9.1f} | {s_enc:8.1f} | {r_enc_ratio:5.2f}x | {o_enc_ratio:5.2f}x | "
        f"{r_dec:8.1f} | {o_dec:9.1f} | {s_dec:8.1f} | {r_dec_ratio:5.2f}x | {o_dec_ratio:5.2f}x | "
        f"{r_sz:8d} | {o_sz:8d} | {s_sz:8d}"
    )
print("")
PY
