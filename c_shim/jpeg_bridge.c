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
 * libjpeg-turbo 8-bit setjmp/longjmp containment bridge for JPEG and OJPEG codecs.
 * All libjpeg state, custom source/destination managers, and setjmp/longjmp
 * recovery live strictly inside this file with zero Rust stack frames between
 * setjmp and longjmp.
 */

#include <limits.h>
#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <jpeglib.h>
#include <jerror.h>

#define LIBTIFF_RS_JPEG_DECODE_NATIVE 0
#define LIBTIFF_RS_JPEG_DECODE_RGB 1
#define LIBTIFF_RS_JPEG_DECODE_RAW_YCBCR 2

#define LIBTIFF_RS_JPEG_ENC_GRAY 0
#define LIBTIFF_RS_JPEG_ENC_RGB 1
#define LIBTIFF_RS_JPEG_ENC_YCBCR_FROM_RGB 2
#define LIBTIFF_RS_JPEG_ENC_RAW_YCBCR 3
#define LIBTIFF_RS_JPEG_ENC_CMYK 4
#define LIBTIFF_RS_JPEG_ENC_UNKNOWN 5

#define LIBTIFF_RS_JPEG_WARN_SHORT_HEIGHT 1u
#define LIBTIFF_RS_JPEG_WARN_OVERTALL 2u
#define LIBTIFF_RS_JPEG_WARN_PREMATURE_EOF 4u
#define LIBTIFF_RS_JPEG_WARN_BENIGN 8u

#define LIBTIFF_RS_JPEG_INIT_OUT_CAP 512u
#define LIBTIFF_RS_JPEG_DEFAULT_MAX_MEM ((size_t)128u * 1024u * 1024u)

typedef struct {
    uint32_t width;
    uint32_t height;
    int32_t num_components;
    int32_t jpeg_color_space;
    int32_t data_precision;
    int32_t restart_interval;
    int32_t saw_sof;
    uint8_t h_samp[4];
    uint8_t v_samp[4];
    uint8_t comp_id[4];
    uint8_t quant_tbl_no[4];
    uint32_t warn_flags;
} LibtiffRsJpegHeader;

typedef struct {
    struct jpeg_error_mgr pub;
    jmp_buf jmp;
    char msg[JMSG_LENGTH_MAX];
    int corrupt_warn;
    int benign_warn;
} LibtiffRsJpegErr;

typedef struct {
    struct jpeg_source_mgr pub;
    const uint8_t *buf;
    size_t len;
    int eof_hits;
    JOCTET eoi_buf[2];
} LibtiffRsSourceMgr;

typedef struct {
    struct jpeg_destination_mgr pub;
    uint8_t * volatile *owner_buf;
    size_t *owner_cap;
    uint8_t *buf;
    size_t cap;
    size_t effective_cap;
    size_t len;
    size_t init_cap_hint;
    size_t max_mem_bytes;
} LibtiffRsDestMgr;

typedef struct {
    struct jpeg_decompress_struct dinfo;
    LibtiffRsJpegErr jerr;
    LibtiffRsSourceMgr src;
    int tables_loaded;
} LibtiffRsJpegDecCtx;

typedef struct {
    struct jpeg_compress_struct cinfo;
    LibtiffRsJpegErr jerr;
    LibtiffRsDestMgr dest;
    uint8_t * volatile buf;
    size_t cap;
} LibtiffRsJpegEncCtx;

int libtiff_rs_jpeg_bridge_abi_marker(void) {
    return 1;
}

void libtiff_rs_jpeg_free_buf(uint8_t *buf) {
    free(buf);
}

static void copy_err(char *err_buf, size_t err_cap, const char *msg) {
    if (err_buf != NULL && err_cap > 0) {
        size_t n = strlen(msg);
        if (n >= err_cap) {
            n = err_cap - 1;
        }
        memcpy(err_buf, msg, n);
        err_buf[n] = '\0';
    }
}

static int checked_mul_size(size_t a, size_t b, size_t *out) {
    if (a != 0 && b > SIZE_MAX / a) {
        *out = 0;
        return -1;
    }
    *out = a * b;
    return 0;
}

static int checked_add_size(size_t a, size_t b, size_t *out) {
#if SIZE_MAX <= 0xFFFFFFFFULL
    if (a > SIZE_MAX - b) {
        *out = 0;
        return -1;
    }
#endif
    *out = a + b;
    return 0;
}

static int checked_scanline_bytes(
    uint32_t width,
    uint32_t rows,
    int32_t components,
    size_t *out_row_bytes,
    size_t *out_needed
) {
    size_t rb = 0;
    int ov = 0;
    ov |= checked_mul_size((size_t)width, (size_t)components, &rb);
    ov |= checked_mul_size(rb, (size_t)rows, out_needed);
    *out_row_bytes = rb;
    return ov;
}

static size_t effective_max_mem_size(int64_t max_mem_bytes) {
    if (max_mem_bytes <= 0) {
        return LIBTIFF_RS_JPEG_DEFAULT_MAX_MEM;
    }
#if INT64_MAX > SIZE_MAX
    if ((uint64_t)max_mem_bytes > (uint64_t)SIZE_MAX) {
        return SIZE_MAX;
    }
#endif
    return (size_t)max_mem_bytes;
}

static void libtiff_rs_error_exit(j_common_ptr cinfo) {
    LibtiffRsJpegErr *err = (LibtiffRsJpegErr *)cinfo->err;
    (*cinfo->err->format_message)(cinfo, err->msg);
    longjmp(err->jmp, 1);
}

static int is_benign_warning(int msg_code) {
    return msg_code == JWRN_EXTRANEOUS_DATA ||
           msg_code == JWRN_JFIF_MAJOR ||
           msg_code == JWRN_BOGUS_ICC ||
           msg_code == JWRN_ADOBE_XFORM ||
           msg_code == JWRN_TOO_MUCH_DATA;
}

static void libtiff_rs_emit_message(j_common_ptr cinfo, int msg_level) {
    if (msg_level < 0) {
        LibtiffRsJpegErr *err = (LibtiffRsJpegErr *)cinfo->err;
        if (err->pub.num_warnings == 0) {
            (*cinfo->err->format_message)(cinfo, err->msg);
        }
        err->pub.num_warnings++;
        if (is_benign_warning(cinfo->err->msg_code)) {
            err->benign_warn = 1;
        } else {
            err->corrupt_warn = 1;
        }
    }
}

static void reset_err_flags(LibtiffRsJpegErr *jerr) {
    jerr->corrupt_warn = 0;
    jerr->benign_warn = 0;
    jerr->pub.num_warnings = 0;
    jerr->msg[0] = '\0';
}

static void init_err_mgr(LibtiffRsJpegErr *jerr) {
    memset(jerr, 0, sizeof(*jerr));
    jpeg_std_error(&jerr->pub);
    jerr->pub.error_exit = libtiff_rs_error_exit;
    jerr->pub.emit_message = libtiff_rs_emit_message;
}

static void apply_max_mem(j_common_ptr cinfo, int64_t max_mem_bytes) {
    size_t eff = effective_max_mem_size(max_mem_bytes);
#if LONG_MAX < INT64_MAX
    long limit = (eff > (size_t)LONG_MAX) ? LONG_MAX : (long)eff;
#else
    long limit = (long)eff;
#endif
    cinfo->mem->max_memory_to_use = limit;
}

static void libtiff_rs_init_source(j_decompress_ptr cinfo) {
    LibtiffRsSourceMgr *src = (LibtiffRsSourceMgr *)cinfo->src;
    src->pub.next_input_byte = src->buf;
    src->pub.bytes_in_buffer = src->len;
    src->eof_hits = 0;
}

static boolean libtiff_rs_fill_input_buffer(j_decompress_ptr cinfo) {
    LibtiffRsSourceMgr *src = (LibtiffRsSourceMgr *)cinfo->src;
    if (src->eof_hits > 0) {
        ERREXIT(cinfo, JERR_INPUT_EOF);
    }
    src->eof_hits++;
    src->eoi_buf[0] = (JOCTET)0xFF;
    src->eoi_buf[1] = (JOCTET)JPEG_EOI;
    src->pub.next_input_byte = src->eoi_buf;
    src->pub.bytes_in_buffer = 2;
    return TRUE;
}

static void libtiff_rs_skip_input_data(j_decompress_ptr cinfo, long num_bytes) {
    LibtiffRsSourceMgr *src = (LibtiffRsSourceMgr *)cinfo->src;
    size_t rem = (num_bytes > 0) ? (size_t)num_bytes : 0;
    while (rem > src->pub.bytes_in_buffer) {
        rem -= src->pub.bytes_in_buffer;
        libtiff_rs_fill_input_buffer(cinfo);
    }
    src->pub.next_input_byte += rem;
    src->pub.bytes_in_buffer -= rem;
}

static void libtiff_rs_term_source(j_decompress_ptr cinfo) {
    (void)cinfo;
}

static void setup_mem_source(
    j_decompress_ptr dinfo,
    LibtiffRsSourceMgr *src,
    const uint8_t *buf,
    size_t len
) {
    src->buf = buf;
    src->len = len;
    src->eof_hits = 0;
    src->pub.next_input_byte = buf;
    src->pub.bytes_in_buffer = len;
    src->pub.init_source = libtiff_rs_init_source;
    src->pub.fill_input_buffer = libtiff_rs_fill_input_buffer;
    src->pub.skip_input_data = libtiff_rs_skip_input_data;
    src->pub.resync_to_restart = jpeg_resync_to_restart;
    src->pub.term_source = libtiff_rs_term_source;
    dinfo->src = &src->pub;
}

static void libtiff_rs_dest_grow(j_compress_ptr cinfo, size_t new_cap, size_t used) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    uint8_t *new_buf = NULL;
    if (new_cap > 0 && new_cap <= dest->max_mem_bytes && used <= new_cap) {
        new_buf = (uint8_t *)realloc(dest->buf, new_cap);
    }
    if (new_buf == NULL) {
        ERREXIT(cinfo, JERR_OUT_OF_MEMORY);
    }
    dest->buf = new_buf;
    dest->cap = new_cap;
    dest->effective_cap = new_cap;
    *dest->owner_buf = new_buf;
    *dest->owner_cap = new_cap;
    dest->pub.next_output_byte = new_buf + used;
    dest->pub.free_in_buffer = new_cap - used;
}

static void libtiff_rs_init_destination(j_compress_ptr cinfo) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    size_t init_cap = dest->init_cap_hint;
    if (init_cap < LIBTIFF_RS_JPEG_INIT_OUT_CAP) {
        init_cap = LIBTIFF_RS_JPEG_INIT_OUT_CAP;
    }
    if (init_cap > dest->max_mem_bytes) {
        init_cap = dest->max_mem_bytes;
    }
    dest->len = 0;
    if (dest->buf == NULL || dest->cap < init_cap) {
        libtiff_rs_dest_grow(cinfo, init_cap, 0);
    } else {
        dest->effective_cap = (dest->cap < dest->max_mem_bytes) ? dest->cap : dest->max_mem_bytes;
        dest->pub.next_output_byte = dest->buf;
        dest->pub.free_in_buffer = dest->effective_cap;
    }
}

static boolean libtiff_rs_empty_output_buffer(j_compress_ptr cinfo) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    size_t used = dest->effective_cap;
    size_t new_cap;
#if INT64_MAX >= SIZE_MAX
    if (dest->cap == SIZE_MAX) {
        ERREXIT(cinfo, JERR_OUT_OF_MEMORY);
    }
#endif
    new_cap = (dest->cap <= SIZE_MAX / 2) ? (dest->cap * 2) : SIZE_MAX;
    if (dest->cap < dest->max_mem_bytes && new_cap > dest->max_mem_bytes) {
        new_cap = dest->max_mem_bytes;
    }
    libtiff_rs_dest_grow(cinfo, new_cap, used);
    return TRUE;
}

static void libtiff_rs_term_destination(j_compress_ptr cinfo) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    dest->len = dest->effective_cap - dest->pub.free_in_buffer;
}

static void setup_mem_dest(
    j_compress_ptr cinfo,
    LibtiffRsDestMgr *dest,
    uint8_t * volatile *owner_buf,
    size_t *owner_cap,
    size_t cap_hint,
    int64_t max_mem_bytes
) {
    memset(dest, 0, sizeof(*dest));
    dest->owner_buf = owner_buf;
    dest->owner_cap = owner_cap;
    dest->buf = *owner_buf;
    dest->cap = *owner_cap;
    dest->init_cap_hint = cap_hint;
    dest->max_mem_bytes = effective_max_mem_size(max_mem_bytes);
    dest->pub.init_destination = libtiff_rs_init_destination;
    dest->pub.empty_output_buffer = libtiff_rs_empty_output_buffer;
    dest->pub.term_destination = libtiff_rs_term_destination;
    cinfo->dest = &dest->pub;
}

static void fill_header_from_dinfo(j_decompress_ptr dinfo, int saw_sof, LibtiffRsJpegHeader *out_hdr) {
    int i;
    if (out_hdr == NULL) {
        return;
    }
    memset(out_hdr, 0, sizeof(*out_hdr));
    out_hdr->saw_sof = saw_sof;
    if (saw_sof) {
        int n = dinfo->num_components;
        if (n > 4) {
            n = 4;
        }
        out_hdr->width = (uint32_t)dinfo->image_width;
        out_hdr->height = (uint32_t)dinfo->image_height;
        out_hdr->num_components = dinfo->num_components;
        out_hdr->jpeg_color_space = (int32_t)dinfo->jpeg_color_space;
        out_hdr->data_precision = dinfo->data_precision;
        out_hdr->restart_interval = (int32_t)dinfo->restart_interval;
        for (i = 0; i < n; i++) {
            out_hdr->h_samp[i] = (uint8_t)dinfo->comp_info[i].h_samp_factor;
            out_hdr->v_samp[i] = (uint8_t)dinfo->comp_info[i].v_samp_factor;
            out_hdr->comp_id[i] = (uint8_t)dinfo->comp_info[i].component_id;
            out_hdr->quant_tbl_no[i] = (uint8_t)dinfo->comp_info[i].quant_tbl_no;
        }
    }
}

static int read_tables_stream(
    j_decompress_ptr dinfo,
    LibtiffRsSourceMgr *src,
    const uint8_t *tables,
    size_t tables_len,
    LibtiffRsJpegErr *jerr,
    int require_tables_only,
    char *err_buf,
    size_t err_cap
) {
    int rc;
    reset_err_flags(jerr);
    setup_mem_source(dinfo, src, tables, tables_len);
    rc = jpeg_read_header(dinfo, FALSE);
    if (jerr->corrupt_warn != 0 || src->eof_hits > 0) {
        copy_err(err_buf, err_cap, "truncated or corrupt JPEGTables stream");
        return -1;
    }
    if (require_tables_only && rc != JPEG_HEADER_TABLES_ONLY) {
        copy_err(err_buf, err_cap, "JPEGTables is not an abbreviated tables stream");
        return -1;
    }
    return (rc == JPEG_HEADER_OK) ? 1 : 0;
}

static int read_abbreviated_header(
    j_decompress_ptr dinfo,
    LibtiffRsSourceMgr *src,
    const uint8_t *tables,
    size_t tables_len,
    const uint8_t *input,
    size_t input_len,
    LibtiffRsJpegErr *jerr,
    char *err_buf,
    size_t err_cap
) {
    if (tables != NULL && tables_len > 0) {
        int has_input = (input != NULL && input_len > 0);
        int rc = read_tables_stream(dinfo, src, tables, tables_len, jerr, has_input, err_buf, err_cap);
        if (rc < 0) {
            return -1;
        }
        if (!has_input) {
            return rc;
        }
    }
    reset_err_flags(jerr);
    setup_mem_source(dinfo, src, input, input_len);
    jpeg_read_header(dinfo, TRUE);
    if (jerr->corrupt_warn != 0) {
        copy_err(err_buf, err_cap, jerr->msg);
        return -1;
    }
    return 1;
}

int libtiff_rs_jpeg_peek_header(
    const uint8_t *tables,
    size_t tables_len,
    const uint8_t *input,
    size_t input_len,
    int64_t max_mem_bytes,
    LibtiffRsJpegHeader *out_hdr,
    char *err_buf,
    size_t err_cap
) {
    struct jpeg_decompress_struct dinfo;
    LibtiffRsJpegErr jerr;
    LibtiffRsSourceMgr src;
    int saw_sof;

    if (out_hdr == NULL || ((tables == NULL || tables_len == 0) && (input == NULL || input_len == 0))) {
        copy_err(err_buf, err_cap, "empty JPEG input for header peek");
        return -1;
    }
    memset(out_hdr, 0, sizeof(*out_hdr));
    memset(&dinfo, 0, sizeof(dinfo));
    init_err_mgr(&jerr);
    dinfo.err = &jerr.pub;

    if (setjmp(jerr.jmp)) {
        copy_err(err_buf, err_cap, jerr.msg);
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }

    jpeg_create_decompress(&dinfo);
    apply_max_mem((j_common_ptr)&dinfo, max_mem_bytes);

    saw_sof = read_abbreviated_header(
        &dinfo, &src, tables, tables_len, input, input_len, &jerr, err_buf, err_cap);
    if (saw_sof < 0) {
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }

    fill_header_from_dinfo(&dinfo, saw_sof, out_hdr);
    jpeg_abort_decompress(&dinfo);
    jpeg_destroy_decompress(&dinfo);
    return 0;
}

static uint8_t *alloc_staging_or_err(j_common_ptr cinfo, size_t size, size_t max_mem_bytes) {
    uint8_t *buf = (size > 0 && size <= max_mem_bytes) ? (uint8_t *)malloc(size) : NULL;
    if (buf == NULL) {
        ERREXIT(cinfo, JERR_OUT_OF_MEMORY);
    }
    return buf;
}

static int valid_samp_factor(int s) {
    return s == 1 || s == 2 || s == 4;
}

typedef struct {
    size_t mcu_h;
    size_t x_blocks;
    size_t y_blocks;
    size_t clump_bytes;
    size_t row_clump_bytes;
    size_t y_buf_w;
    size_t c_buf_w;
    size_t y_plane_sz;
    size_t c_plane_sz;
    size_t staging_sz;
    size_t packed_needed;
} LibtiffRsRawYCbCrLayout;

static int compute_raw_ycbcr_layout(
    uint32_t width,
    uint32_t rows,
    int h_samp,
    int v_samp,
    LibtiffRsRawYCbCrLayout *out
) {
    size_t mcu_w = (size_t)h_samp * DCTSIZE;
    size_t mcu_h = (size_t)v_samp * DCTSIZE;
    size_t x_mcus = ((size_t)width - 1u) / mcu_w + 1u;
    size_t x_blocks = ((size_t)width - 1u) / (size_t)h_samp + 1u;
    size_t y_blocks = ((size_t)rows - 1u) / (size_t)v_samp + 1u;
    size_t clump_bytes = (size_t)h_samp * (size_t)v_samp + 2u;
    size_t c_total_sz = 0;
    int ov = 0;

    memset(out, 0, sizeof(*out));
    out->mcu_h = mcu_h;
    out->x_blocks = x_blocks;
    out->y_blocks = y_blocks;
    out->clump_bytes = clump_bytes;
    ov |= checked_mul_size(x_mcus, mcu_w, &out->y_buf_w);
    ov |= checked_mul_size(x_mcus, DCTSIZE, &out->c_buf_w);
    ov |= checked_mul_size(mcu_h, out->y_buf_w, &out->y_plane_sz);
    ov |= checked_mul_size(DCTSIZE, out->c_buf_w, &out->c_plane_sz);
    ov |= checked_mul_size(2u, out->c_plane_sz, &c_total_sz);
    ov |= checked_add_size(out->y_plane_sz, c_total_sz, &out->staging_sz);
    ov |= checked_mul_size(x_blocks, clump_bytes, &out->row_clump_bytes);
    ov |= checked_mul_size(y_blocks, out->row_clump_bytes, &out->packed_needed);
    return ov;
}

static int decode_raw_ycbcr_loop(
    j_decompress_ptr dinfo,
    uint8_t *out,
    size_t out_len,
    uint32_t rows_to_copy,
    size_t max_mem_bytes,
    size_t *out_written,
    uint8_t * volatile *staging_out,
    char *err_buf,
    size_t err_cap
) {
    int h_samp = dinfo->comp_info[0].h_samp_factor;
    int v_samp = dinfo->comp_info[0].v_samp_factor;
    LibtiffRsRawYCbCrLayout ly;
    size_t mcu_h;
    size_t y_buf_w;
    size_t c_buf_w;
    size_t x_blocks;
    size_t y_plane_sz;
    size_t c_plane_sz;
    JSAMPROW y_rows[MAX_SAMP_FACTOR * DCTSIZE];
    JSAMPROW cb_rows[DCTSIZE];
    JSAMPROW cr_rows[DCTSIZE];
    JSAMPARRAY planes[3];
    uint8_t *staging;
    uint8_t *dst = out;
    size_t r;

#if SIZE_MAX <= 0xFFFFFFFFULL
    if (compute_raw_ycbcr_layout(dinfo->output_width, rows_to_copy, h_samp, v_samp, &ly) != 0) {
        copy_err(err_buf, err_cap, "integer overflow in raw YCbCr JPEG dimensions");
        return -1;
    }
#else
    (void)compute_raw_ycbcr_layout(dinfo->output_width, rows_to_copy, h_samp, v_samp, &ly);
#endif
    mcu_h = ly.mcu_h;
    y_buf_w = ly.y_buf_w;
    c_buf_w = ly.c_buf_w;
    x_blocks = ly.x_blocks;
    y_plane_sz = ly.y_plane_sz;
    c_plane_sz = ly.c_plane_sz;

    if (out_len < ly.packed_needed) {
        copy_err(err_buf, err_cap, "output buffer too small for raw YCbCr JPEG chunk");
        return -1;
    }

    staging = alloc_staging_or_err((j_common_ptr)dinfo, ly.staging_sz, max_mem_bytes);
    *staging_out = staging;

    for (r = 0; r < mcu_h; r++) {
        y_rows[r] = staging + r * y_buf_w;
    }
    for (r = 0; r < DCTSIZE; r++) {
        cb_rows[r] = staging + y_plane_sz + r * c_buf_w;
        cr_rows[r] = staging + y_plane_sz + c_plane_sz + r * c_buf_w;
    }
    planes[0] = y_rows;
    planes[1] = cb_rows;
    planes[2] = cr_rows;

    while (dinfo->output_scanline < (JDIMENSION)rows_to_copy) {
        JDIMENSION start_row = dinfo->output_scanline;
        (void)jpeg_read_raw_data(dinfo, planes, (JDIMENSION)mcu_h);
        if (start_row < rows_to_copy) {
            size_t valid_rows = (size_t)rows_to_copy - (size_t)start_row;
            size_t n_by;
            size_t by;
            if (valid_rows > mcu_h) {
                valid_rows = mcu_h;
            }
            n_by = (valid_rows + (size_t)v_samp - 1u) / (size_t)v_samp;
            for (by = 0; by < n_by; by++) {
                size_t bx;
                for (bx = 0; bx < x_blocks; bx++) {
                    int dy;
                    for (dy = 0; dy < v_samp; dy++) {
                        int dx;
                        size_t sy = by * (size_t)v_samp + (size_t)dy;
                        for (dx = 0; dx < h_samp; dx++) {
                            *dst++ = y_rows[sy][bx * (size_t)h_samp + (size_t)dx];
                        }
                    }
                    *dst++ = cb_rows[by][bx];
                    *dst++ = cr_rows[by][bx];
                }
            }
        }
    }

    *out_written = ly.packed_needed;
    return 0;
}

static int decode_with_dinfo(
    j_decompress_ptr dinfo,
    LibtiffRsJpegErr *jerr,
    LibtiffRsSourceMgr *src,
    const uint8_t *tables,
    size_t tables_len,
    const uint8_t *input,
    size_t input_len,
    uint32_t expected_width,
    uint32_t expected_rows,
    int32_t expected_components,
    int32_t decode_mode,
    int32_t allow_no_eoi,
    int32_t allow_overtall,
    int64_t max_mem_bytes,
    uint8_t *out,
    size_t out_len,
    size_t *out_written,
    LibtiffRsJpegHeader *out_hdr,
    uint8_t * volatile *staging_out,
    char *err_buf,
    size_t err_cap
) {
    size_t eff_max_mem = effective_max_mem_size(max_mem_bytes);
    uint32_t warn_flags = 0;
    uint32_t rows_to_copy;
    int saw_sof;

    if (out_written != NULL) {
        *out_written = 0;
    }
    if (out_hdr != NULL) {
        memset(out_hdr, 0, sizeof(*out_hdr));
    }
    if (input == NULL || input_len == 0 || out == NULL || out_written == NULL ||
        expected_width == 0 || expected_rows == 0) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG decode");
        return -1;
    }
    if (decode_mode != LIBTIFF_RS_JPEG_DECODE_RAW_YCBCR && expected_components > 0) {
        size_t req_row_bytes = 0;
        size_t req_needed = 0;
        if (checked_scanline_bytes(
                expected_width, expected_rows, expected_components, &req_row_bytes, &req_needed) !=
            0) {
            copy_err(err_buf, err_cap, "integer overflow in decoded JPEG scanline size");
            return -1;
        }
    }

    apply_max_mem((j_common_ptr)dinfo, max_mem_bytes);

    saw_sof = read_abbreviated_header(
        dinfo, src, tables, tables_len, input, input_len, jerr, err_buf, err_cap);
    if (saw_sof <= 0) {
        jpeg_abort_decompress(dinfo);
        return -1;
    }

    fill_header_from_dinfo(dinfo, saw_sof, out_hdr);

    if (dinfo->data_precision != 8) {
        copy_err(err_buf, err_cap, "only 8-bit JPEG precision is supported");
        jpeg_abort_decompress(dinfo);
        return -1;
    }
    if ((uint32_t)dinfo->image_width != expected_width) {
        copy_err(err_buf, err_cap, "JPEG chunk dimensions do not match TIFF strip/tile geometry");
        jpeg_abort_decompress(dinfo);
        return -1;
    }
    if ((uint32_t)dinfo->image_height > expected_rows) {
        if (!allow_overtall) {
            copy_err(err_buf, err_cap, "JPEG chunk dimensions do not match TIFF strip/tile geometry");
            jpeg_abort_decompress(dinfo);
            return -1;
        }
        warn_flags |= LIBTIFF_RS_JPEG_WARN_OVERTALL;
        rows_to_copy = expected_rows;
    } else if ((uint32_t)dinfo->image_height < expected_rows) {
        warn_flags |= LIBTIFF_RS_JPEG_WARN_SHORT_HEIGHT;
        rows_to_copy = (uint32_t)dinfo->image_height;
    } else {
        rows_to_copy = expected_rows;
    }

    if (expected_components > 0 && dinfo->num_components != expected_components) {
        copy_err(err_buf, err_cap, "JPEG component count does not match TIFF SamplesPerPixel");
        jpeg_abort_decompress(dinfo);
        return -1;
    }

    if (decode_mode == LIBTIFF_RS_JPEG_DECODE_RAW_YCBCR) {
        if (dinfo->num_components != 3 || dinfo->jpeg_color_space != JCS_YCbCr ||
            !valid_samp_factor(dinfo->comp_info[0].h_samp_factor) ||
            !valid_samp_factor(dinfo->comp_info[0].v_samp_factor) ||
            dinfo->comp_info[1].h_samp_factor != 1 || dinfo->comp_info[1].v_samp_factor != 1 ||
            dinfo->comp_info[2].h_samp_factor != 1 || dinfo->comp_info[2].v_samp_factor != 1) {
            copy_err(err_buf, err_cap, "unsupported YCbCr subsampling or colorspace for raw decode");
            jpeg_abort_decompress(dinfo);
            return -1;
        }
        dinfo->raw_data_out = TRUE;
        dinfo->out_color_space = JCS_YCbCr;
        dinfo->do_fancy_upsampling = FALSE;
        jpeg_start_decompress(dinfo);
        if (decode_raw_ycbcr_loop(
                dinfo, out, out_len, rows_to_copy, eff_max_mem, out_written, staging_out,
                err_buf, err_cap) != 0) {
            jpeg_abort_decompress(dinfo);
            return -1;
        }
        free(*staging_out);
        *staging_out = NULL;
    } else {
        size_t row_bytes = 0;
        size_t needed = 0;
        if (decode_mode == LIBTIFF_RS_JPEG_DECODE_RGB && dinfo->num_components == 3) {
            dinfo->jpeg_color_space = JCS_YCbCr;
            dinfo->out_color_space = JCS_RGB;
        } else {
            dinfo->jpeg_color_space = JCS_UNKNOWN;
            dinfo->out_color_space = JCS_UNKNOWN;
        }

        jpeg_start_decompress(dinfo);
#if SIZE_MAX <= 0x10000000000ULL
        if (checked_scanline_bytes(
                dinfo->output_width, rows_to_copy, dinfo->output_components, &row_bytes, &needed) !=
            0) {
            copy_err(err_buf, err_cap, "integer overflow in decoded JPEG scanline size");
            jpeg_abort_decompress(dinfo);
            return -1;
        }
#else
        row_bytes = (size_t)dinfo->output_width * (size_t)dinfo->output_components;
        needed = row_bytes * (size_t)rows_to_copy;
#endif
        if (out_len < needed) {
            copy_err(err_buf, err_cap, "output buffer too small for decoded JPEG scanlines");
            jpeg_abort_decompress(dinfo);
            return -1;
        }
        while (dinfo->output_scanline < (JDIMENSION)rows_to_copy) {
            JSAMPROW rp = out + (size_t)dinfo->output_scanline * row_bytes;
            jpeg_read_scanlines(dinfo, &rp, 1);
        }
        *out_written = needed;
    }

    if (jerr->corrupt_warn == 0 && dinfo->output_scanline >= dinfo->output_height) {
        jpeg_finish_decompress(dinfo);
    } else {
        jpeg_abort_decompress(dinfo);
    }

    if (jerr->corrupt_warn != 0) {
        copy_err(err_buf, err_cap, jerr->msg);
        return -1;
    }
    if (src->eof_hits > 0) {
        if (!allow_no_eoi) {
            copy_err(err_buf, err_cap, "truncated JPEG stream (premature EOF)");
            return -1;
        }
        warn_flags |= LIBTIFF_RS_JPEG_WARN_PREMATURE_EOF;
    }
    if (jerr->benign_warn != 0) {
        warn_flags |= LIBTIFF_RS_JPEG_WARN_BENIGN;
    }
    if (out_hdr != NULL) {
        out_hdr->warn_flags = warn_flags;
    }
    return 0;
}

int libtiff_rs_jpeg_decode(
    const uint8_t *tables,
    size_t tables_len,
    const uint8_t *input,
    size_t input_len,
    uint32_t expected_width,
    uint32_t expected_rows,
    int32_t expected_components,
    int32_t decode_mode,
    int32_t allow_no_eoi,
    int64_t max_mem_bytes,
    uint8_t *out,
    size_t out_len,
    size_t *out_written,
    char *err_buf,
    size_t err_cap
) {
    struct jpeg_decompress_struct dinfo;
    LibtiffRsJpegErr jerr;
    LibtiffRsSourceMgr src;
    uint8_t * volatile staging = NULL;
    int rc;

    memset(&dinfo, 0, sizeof(dinfo));
    init_err_mgr(&jerr);
    dinfo.err = &jerr.pub;
    if (setjmp(jerr.jmp)) {
        copy_err(err_buf, err_cap, jerr.msg);
        free(staging);
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }
    jpeg_create_decompress(&dinfo);
    rc = decode_with_dinfo(
        &dinfo,
        &jerr,
        &src,
        tables,
        tables_len,
        input,
        input_len,
        expected_width,
        expected_rows,
        expected_components,
        decode_mode,
        allow_no_eoi,
        0,
        max_mem_bytes,
        out,
        out_len,
        out_written,
        NULL,
        &staging,
        err_buf,
        err_cap);
    jpeg_destroy_decompress(&dinfo);
    return rc;
}

void libtiff_rs_jpeg_dec_ctx_free(LibtiffRsJpegDecCtx *ctx) {
    if (ctx != NULL) {
        jpeg_destroy_decompress(&ctx->dinfo);
        free(ctx);
    }
}

LibtiffRsJpegDecCtx *libtiff_rs_jpeg_dec_ctx_new(char *err_buf, size_t err_cap) {
    LibtiffRsJpegDecCtx *ctx = (LibtiffRsJpegDecCtx *)calloc(1, sizeof(*ctx));
    if (ctx != NULL) {
        init_err_mgr(&ctx->jerr);
        ctx->dinfo.err = &ctx->jerr.pub;
        if (setjmp(ctx->jerr.jmp) == 0) {
            jpeg_create_decompress(&ctx->dinfo);
            apply_max_mem((j_common_ptr)&ctx->dinfo, 0);
            return ctx;
        }
        copy_err(err_buf, err_cap, ctx->jerr.msg);
        libtiff_rs_jpeg_dec_ctx_free(ctx);
        return NULL;
    }
    copy_err(err_buf, err_cap, "out of memory allocating JPEG decode context");
    return NULL;
}

int libtiff_rs_jpeg_dec_ctx_load_tables(
    LibtiffRsJpegDecCtx *ctx,
    const uint8_t *tables,
    size_t tables_len,
    int64_t max_mem_bytes,
    char *err_buf,
    size_t err_cap
) {
    if (ctx == NULL) {
        copy_err(err_buf, err_cap, "null JPEG decode context");
        return -1;
    }
    ctx->tables_loaded = 0;
    jpeg_abort_decompress(&ctx->dinfo);
    if (tables == NULL || tables_len == 0) {
        return 0;
    }

    reset_err_flags(&ctx->jerr);
    if (setjmp(ctx->jerr.jmp)) {
        copy_err(err_buf, err_cap, ctx->jerr.msg);
        jpeg_abort_decompress(&ctx->dinfo);
        return -1;
    }

    apply_max_mem((j_common_ptr)&ctx->dinfo, max_mem_bytes);
    if (read_tables_stream(&ctx->dinfo, &ctx->src, tables, tables_len, &ctx->jerr, 1, err_buf, err_cap) < 0) {
        jpeg_abort_decompress(&ctx->dinfo);
        return -1;
    }
    jpeg_abort_decompress(&ctx->dinfo);
    ctx->tables_loaded = 1;
    return 0;
}

int libtiff_rs_jpeg_dec_ctx_decode(
    LibtiffRsJpegDecCtx *ctx,
    const uint8_t *input,
    size_t input_len,
    uint32_t expected_width,
    uint32_t expected_rows,
    int32_t expected_components,
    int32_t decode_mode,
    int32_t allow_no_eoi,
    int32_t allow_overtall,
    int64_t max_mem_bytes,
    uint8_t *out,
    size_t out_len,
    size_t *out_written,
    LibtiffRsJpegHeader *out_hdr,
    char *err_buf,
    size_t err_cap
) {
    uint8_t * volatile staging = NULL;
    if (ctx == NULL) {
        copy_err(err_buf, err_cap, "null JPEG decode context");
        return -1;
    }
    jpeg_abort_decompress(&ctx->dinfo);
    reset_err_flags(&ctx->jerr);
    if (setjmp(ctx->jerr.jmp)) {
        copy_err(err_buf, err_cap, ctx->jerr.msg);
        free(staging);
        jpeg_abort_decompress(&ctx->dinfo);
        return -1;
    }
    return decode_with_dinfo(
        &ctx->dinfo,
        &ctx->jerr,
        &ctx->src,
        NULL,
        0,
        input,
        input_len,
        expected_width,
        expected_rows,
        expected_components,
        decode_mode,
        allow_no_eoi,
        allow_overtall,
        max_mem_bytes,
        out,
        out_len,
        out_written,
        out_hdr,
        &staging,
        err_buf,
        err_cap);
}

static int configure_compress_params(
    j_compress_ptr cinfo,
    uint32_t width,
    uint32_t rows,
    int32_t components,
    int32_t enc_mode,
    int32_t quality,
    int32_t h_samp,
    int32_t v_samp,
    int32_t restart_interval,
    int32_t separate_plane_id,
    char *err_buf,
    size_t err_cap
) {
    static const J_COLOR_SPACE k_in_colors[6] = {
        JCS_GRAYSCALE, JCS_RGB, JCS_RGB, JCS_YCbCr, JCS_CMYK, JCS_UNKNOWN
    };
    static const J_COLOR_SPACE k_out_colors[6] = {
        JCS_GRAYSCALE, JCS_RGB, JCS_YCbCr, JCS_YCbCr, JCS_CMYK, JCS_UNKNOWN
    };
    J_COLOR_SPACE target_jcs;
    int is_ycbcr;

    if (enc_mode < 0 || enc_mode >= 6) {
        copy_err(err_buf, err_cap, "unsupported JPEG encode color mode");
        return -1;
    }

    cinfo->image_width = (JDIMENSION)width;
    cinfo->image_height = (JDIMENSION)rows;
    cinfo->input_components = components;
    cinfo->in_color_space = k_in_colors[enc_mode];
    target_jcs = k_out_colors[enc_mode];
    is_ycbcr = (target_jcs == JCS_YCbCr);

    jpeg_set_defaults(cinfo);

    if (separate_plane_id >= 0 && is_ycbcr) {
        jpeg_set_colorspace(cinfo, JCS_YCbCr);
        cinfo->write_JFIF_header = FALSE;
        cinfo->write_Adobe_marker = FALSE;
        jpeg_set_quality(cinfo, quality, FALSE);
        cinfo->num_components = 1;
        cinfo->in_color_space = JCS_GRAYSCALE;
        cinfo->jpeg_color_space = JCS_GRAYSCALE;
        cinfo->comp_info[0].component_id = separate_plane_id;
        cinfo->comp_info[0].h_samp_factor = 1;
        cinfo->comp_info[0].v_samp_factor = 1;
        {
            int tbl = (separate_plane_id == 0) ? 0 : 1;
            cinfo->comp_info[0].quant_tbl_no = tbl;
            cinfo->comp_info[0].dc_tbl_no = tbl;
            cinfo->comp_info[0].ac_tbl_no = tbl;
        }
    } else {
        jpeg_set_colorspace(cinfo, target_jcs);
        cinfo->write_JFIF_header = FALSE;
        cinfo->write_Adobe_marker = FALSE;
        if (is_ycbcr) {
            cinfo->comp_info[0].h_samp_factor = h_samp;
            cinfo->comp_info[0].v_samp_factor = v_samp;
            cinfo->comp_info[1].h_samp_factor = 1;
            cinfo->comp_info[1].v_samp_factor = 1;
            cinfo->comp_info[2].h_samp_factor = 1;
            cinfo->comp_info[2].v_samp_factor = 1;
        }
        if (separate_plane_id >= 0) {
            cinfo->comp_info[0].component_id = separate_plane_id;
        }
        jpeg_set_quality(cinfo, quality, FALSE);
    }

    if (restart_interval > 0) {
        cinfo->restart_interval = (unsigned int)restart_interval;
    }
    return 0;
}

static void apply_table_suppression(j_compress_ptr cinfo, int suppress_mask) {
    int ci;
    boolean sup_q = (suppress_mask & 1) != 0;
    boolean sup_h = (suppress_mask & 2) != 0;
    int n_comps = cinfo->num_components;
    jpeg_suppress_tables(cinfo, TRUE);
    for (ci = 0; ci < n_comps; ci++) {
        if (!sup_q) {
            int qt = cinfo->comp_info[ci].quant_tbl_no;
            if (qt >= 0 && qt < NUM_QUANT_TBLS && cinfo->quant_tbl_ptrs[qt] != NULL) {
                cinfo->quant_tbl_ptrs[qt]->sent_table = FALSE;
            }
        }
        if (!sup_h) {
            int dc = cinfo->comp_info[ci].dc_tbl_no;
            int ac = cinfo->comp_info[ci].ac_tbl_no;
            if (dc >= 0 && dc < NUM_HUFF_TBLS && cinfo->dc_huff_tbl_ptrs[dc] != NULL) {
                cinfo->dc_huff_tbl_ptrs[dc]->sent_table = FALSE;
            }
            if (ac >= 0 && ac < NUM_HUFF_TBLS && cinfo->ac_huff_tbl_ptrs[ac] != NULL) {
                cinfo->ac_huff_tbl_ptrs[ac]->sent_table = FALSE;
            }
        }
    }
}

static int encode_tables_with_cinfo(
    j_compress_ptr cinfo,
    LibtiffRsDestMgr *dest,
    uint8_t * volatile *owner_buf,
    size_t *owner_cap,
    int32_t quality,
    int32_t tables_mode,
    int32_t enc_mode,
    int32_t components,
    int32_t h_samp,
    int32_t v_samp,
    int64_t max_mem_bytes,
    const uint8_t **out_buf,
    size_t *out_len,
    char *err_buf,
    size_t err_cap
) {
    apply_max_mem((j_common_ptr)cinfo, max_mem_bytes);
    setup_mem_dest(cinfo, dest, owner_buf, owner_cap, LIBTIFF_RS_JPEG_INIT_OUT_CAP, max_mem_bytes);

    if (configure_compress_params(
            cinfo, 1, 1, components, enc_mode, quality, h_samp, v_samp, 0, -1, err_buf, err_cap) != 0) {
        jpeg_abort_compress(cinfo);
        return -1;
    }

    /* Emit only the table classes selected in tables_mode (bit 0 = DQT, bit 1 = DHT). */
    apply_table_suppression(cinfo, (~tables_mode) & 3);
    jpeg_write_tables(cinfo);

    *out_buf = dest->buf;
    *out_len = dest->len;
    return 0;
}

int libtiff_rs_jpeg_encode_tables(
    int32_t quality,
    int32_t tables_mode,
    int32_t enc_mode,
    int32_t components,
    int32_t h_samp,
    int32_t v_samp,
    int64_t max_mem_bytes,
    uint8_t **out_buf,
    size_t *out_len,
    char *err_buf,
    size_t err_cap
) {
    struct jpeg_compress_struct cinfo;
    LibtiffRsJpegErr jerr;
    LibtiffRsDestMgr dest;
    uint8_t * volatile dest_buf = NULL;
    size_t dest_cap = 0;
    const uint8_t *res_ptr = NULL;
    int rc;

    if (out_buf == NULL || out_len == NULL || (tables_mode & 3) == 0 || components <= 0) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG table generation");
        return -1;
    }
    *out_buf = NULL;
    *out_len = 0;

    memset(&cinfo, 0, sizeof(cinfo));
    memset(&dest, 0, sizeof(dest));
    init_err_mgr(&jerr);
    cinfo.err = &jerr.pub;
    if (setjmp(jerr.jmp)) {
        copy_err(err_buf, err_cap, jerr.msg);
        free(dest_buf);
        jpeg_destroy_compress(&cinfo);
        return -1;
    }
    jpeg_create_compress(&cinfo);
    rc = encode_tables_with_cinfo(
        &cinfo,
        &dest,
        &dest_buf,
        &dest_cap,
        quality,
        tables_mode,
        enc_mode,
        components,
        h_samp,
        v_samp,
        max_mem_bytes,
        &res_ptr,
        out_len,
        err_buf,
        err_cap);
    if (rc == 0) {
        *out_buf = dest_buf;
    }
    jpeg_destroy_compress(&cinfo);
    return rc;
}

static void encode_raw_ycbcr_loop(
    j_compress_ptr cinfo,
    const uint8_t *input,
    const LibtiffRsRawYCbCrLayout *ly,
    int h_samp,
    int v_samp,
    size_t max_mem_bytes,
    uint8_t * volatile *staging_out
) {
    size_t mcu_h = ly->mcu_h;
    size_t y_buf_w = ly->y_buf_w;
    size_t c_buf_w = ly->c_buf_w;
    size_t x_blocks = ly->x_blocks;
    size_t y_plane_sz = ly->y_plane_sz;
    size_t c_plane_sz = ly->c_plane_sz;
    JSAMPROW y_rows[MAX_SAMP_FACTOR * DCTSIZE];
    JSAMPROW cb_rows[DCTSIZE];
    JSAMPROW cr_rows[DCTSIZE];
    JSAMPARRAY planes[3];
    uint8_t *staging;
    size_t r;

    staging = alloc_staging_or_err((j_common_ptr)cinfo, ly->staging_sz, max_mem_bytes);
    *staging_out = staging;

    for (r = 0; r < mcu_h; r++) {
        y_rows[r] = staging + r * y_buf_w;
    }
    for (r = 0; r < DCTSIZE; r++) {
        cb_rows[r] = staging + y_plane_sz + r * c_buf_w;
        cr_rows[r] = staging + y_plane_sz + c_plane_sz + r * c_buf_w;
    }
    planes[0] = y_rows;
    planes[1] = cb_rows;
    planes[2] = cr_rows;

    while (cinfo->next_scanline < cinfo->image_height) {
        size_t base_row = (size_t)cinfo->next_scanline;
        size_t by;
        for (by = 0; by < DCTSIZE; by++) {
            size_t blk_y = base_row / (size_t)v_samp + by;
            const uint8_t *src_row;
            size_t bx;
            size_t pad_x;
            if (blk_y >= ly->y_blocks) {
                blk_y = ly->y_blocks - 1;
            }
            src_row = input + blk_y * ly->row_clump_bytes;
            for (bx = 0; bx < x_blocks; bx++) {
                const uint8_t *clump = src_row + bx * ly->clump_bytes;
                int dy;
                for (dy = 0; dy < v_samp; dy++) {
                    int dx;
                    size_t dst_y = by * (size_t)v_samp + (size_t)dy;
                    for (dx = 0; dx < h_samp; dx++) {
                        y_rows[dst_y][bx * (size_t)h_samp + (size_t)dx] =
                            clump[dy * h_samp + dx];
                    }
                }
                cb_rows[by][bx] = clump[h_samp * v_samp];
                cr_rows[by][bx] = clump[h_samp * v_samp + 1];
            }
            /* Replicate rightmost sample into MCU padding columns. */
            for (pad_x = x_blocks * (size_t)h_samp; pad_x < y_buf_w; pad_x++) {
                int dy;
                for (dy = 0; dy < v_samp; dy++) {
                    size_t dst_y = by * (size_t)v_samp + (size_t)dy;
                    y_rows[dst_y][pad_x] = y_rows[dst_y][x_blocks * (size_t)h_samp - 1];
                }
            }
            for (pad_x = x_blocks; pad_x < c_buf_w; pad_x++) {
                cb_rows[by][pad_x] = cb_rows[by][x_blocks - 1];
                cr_rows[by][pad_x] = cr_rows[by][x_blocks - 1];
            }
        }
        jpeg_write_raw_data(cinfo, planes, (JDIMENSION)mcu_h);
    }
}

static int encode_image_with_cinfo(
    j_compress_ptr cinfo,
    LibtiffRsDestMgr *dest,
    uint8_t * volatile *owner_buf,
    size_t *owner_cap,
    const uint8_t *input,
    size_t input_len,
    uint32_t width,
    uint32_t rows,
    int32_t components,
    int32_t enc_mode,
    int32_t quality,
    int32_t suppress_tables_mode,
    int32_t h_samp,
    int32_t v_samp,
    int32_t restart_interval,
    int32_t separate_plane_id,
    size_t cap_hint,
    int64_t max_mem_bytes,
    const uint8_t **out_buf,
    size_t *out_len,
    uint8_t * volatile *staging_out,
    char *err_buf,
    size_t err_cap
) {
    size_t eff_max_mem = effective_max_mem_size(max_mem_bytes);
    LibtiffRsRawYCbCrLayout raw_ly;
    size_t row_bytes = 0;
    size_t needed = 0;

    if (enc_mode == LIBTIFF_RS_JPEG_ENC_RAW_YCBCR) {
        if (!valid_samp_factor(h_samp) || !valid_samp_factor(v_samp)) {
            copy_err(err_buf, err_cap, "unsupported YCbCr subsampling factor for raw encode");
            return -1;
        }
        if (compute_raw_ycbcr_layout(width, rows, h_samp, v_samp, &raw_ly) != 0) {
            copy_err(err_buf, err_cap, "integer overflow in raw YCbCr JPEG dimensions");
            return -1;
        }
        if (input_len < raw_ly.packed_needed) {
            copy_err(err_buf, err_cap, "input buffer too small for raw YCbCr JPEG encode");
            return -1;
        }
    } else {
        if (checked_scanline_bytes(width, rows, components, &row_bytes, &needed) != 0) {
            copy_err(err_buf, err_cap, "integer overflow in JPEG encode dimensions");
            return -1;
        }
        if (input_len < needed) {
            copy_err(err_buf, err_cap, "input buffer too small for JPEG scanline encode");
            return -1;
        }
    }

    apply_max_mem((j_common_ptr)cinfo, max_mem_bytes);
    setup_mem_dest(cinfo, dest, owner_buf, owner_cap, cap_hint, max_mem_bytes);

    if (configure_compress_params(
            cinfo, width, rows, components, enc_mode, quality, h_samp, v_samp,
            restart_interval, separate_plane_id, err_buf, err_cap) != 0) {
        jpeg_abort_compress(cinfo);
        return -1;
    }

    if (enc_mode == LIBTIFF_RS_JPEG_ENC_RAW_YCBCR) {
        cinfo->raw_data_in = TRUE;
    }
    /* Optimize coding when JPEGTABLESMODE_HUFF is off (tables_mode == 1 or explicit opt bit 4),
     * while preserving standard Annex K DHTs for standalone suppress_tables_mode == 0 callers. */
    if ((suppress_tables_mode & 4) != 0 ||
        (suppress_tables_mode != 0 && (suppress_tables_mode & 2) == 0)) {
        cinfo->optimize_coding = TRUE;
    }
    apply_table_suppression(cinfo, suppress_tables_mode & 3);
    jpeg_start_compress(cinfo, FALSE);

    if (enc_mode == LIBTIFF_RS_JPEG_ENC_RAW_YCBCR) {
        encode_raw_ycbcr_loop(
            cinfo, input, &raw_ly, h_samp, v_samp, eff_max_mem, staging_out);
        free(*staging_out);
        *staging_out = NULL;
    } else {
        while (cinfo->next_scanline < cinfo->image_height) {
            /* Cast away const for libjpeg-turbo C89 JSAMPROW signature (read-only during compress). */
            JSAMPROW rp = (JSAMPROW)(uintptr_t)(input + (size_t)cinfo->next_scanline * row_bytes);
            jpeg_write_scanlines(cinfo, &rp, 1);
        }
    }

    jpeg_finish_compress(cinfo);
    *out_buf = dest->buf;
    *out_len = dest->len;
    return 0;
}

int libtiff_rs_jpeg_encode_image(
    const uint8_t *input,
    size_t input_len,
    uint32_t width,
    uint32_t rows,
    int32_t components,
    int32_t enc_mode,
    int32_t quality,
    int32_t suppress_tables_mode,
    int32_t h_samp,
    int32_t v_samp,
    int32_t restart_interval,
    int32_t separate_plane_id,
    int64_t max_mem_bytes,
    uint8_t **out_buf,
    size_t *out_len,
    char *err_buf,
    size_t err_cap
) {
    struct jpeg_compress_struct cinfo;
    LibtiffRsJpegErr jerr;
    LibtiffRsDestMgr dest;
    uint8_t * volatile staging = NULL;
    uint8_t * volatile dest_buf = NULL;
    size_t dest_cap = 0;
    const uint8_t *res_ptr = NULL;
    int rc;

    if (input == NULL || out_buf == NULL || out_len == NULL || width == 0 || rows == 0 ||
        components <= 0) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG encode");
        return -1;
    }
    *out_buf = NULL;
    *out_len = 0;

    memset(&cinfo, 0, sizeof(cinfo));
    memset(&dest, 0, sizeof(dest));
    init_err_mgr(&jerr);
    cinfo.err = &jerr.pub;
    if (setjmp(jerr.jmp)) {
        copy_err(err_buf, err_cap, jerr.msg);
        free(staging);
        free(dest_buf);
        jpeg_destroy_compress(&cinfo);
        return -1;
    }
    jpeg_create_compress(&cinfo);
    rc = encode_image_with_cinfo(
        &cinfo,
        &dest,
        &dest_buf,
        &dest_cap,
        input,
        input_len,
        width,
        rows,
        components,
        enc_mode,
        quality,
        suppress_tables_mode,
        h_samp,
        v_samp,
        restart_interval,
        separate_plane_id,
        input_len,
        max_mem_bytes,
        &res_ptr,
        out_len,
        &staging,
        err_buf,
        err_cap);
    if (rc == 0) {
        *out_buf = dest_buf;
    }
    jpeg_destroy_compress(&cinfo);
    return rc;
}

void libtiff_rs_jpeg_enc_ctx_free(LibtiffRsJpegEncCtx *ctx) {
    if (ctx != NULL) {
        jpeg_destroy_compress(&ctx->cinfo);
        free(ctx->buf);
        free(ctx);
    }
}

LibtiffRsJpegEncCtx *libtiff_rs_jpeg_enc_ctx_new(char *err_buf, size_t err_cap) {
    LibtiffRsJpegEncCtx *ctx = (LibtiffRsJpegEncCtx *)calloc(1, sizeof(*ctx));
    if (ctx != NULL) {
        init_err_mgr(&ctx->jerr);
        ctx->cinfo.err = &ctx->jerr.pub;
        if (setjmp(ctx->jerr.jmp) == 0) {
            jpeg_create_compress(&ctx->cinfo);
            apply_max_mem((j_common_ptr)&ctx->cinfo, 0);
            return ctx;
        }
        copy_err(err_buf, err_cap, ctx->jerr.msg);
        libtiff_rs_jpeg_enc_ctx_free(ctx);
        return NULL;
    }
    copy_err(err_buf, err_cap, "out of memory allocating JPEG encode context");
    return NULL;
}

int libtiff_rs_jpeg_enc_ctx_encode_tables(
    LibtiffRsJpegEncCtx *ctx,
    int32_t quality,
    int32_t tables_mode,
    int32_t enc_mode,
    int32_t components,
    int32_t h_samp,
    int32_t v_samp,
    int64_t max_mem_bytes,
    const uint8_t **out_buf,
    size_t *out_len,
    char *err_buf,
    size_t err_cap
) {
    if (ctx == NULL || out_buf == NULL || out_len == NULL || (tables_mode & 3) == 0 ||
        components <= 0) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG table generation");
        return -1;
    }
    *out_buf = NULL;
    *out_len = 0;
    jpeg_abort_compress(&ctx->cinfo);
    reset_err_flags(&ctx->jerr);
    if (setjmp(ctx->jerr.jmp)) {
        copy_err(err_buf, err_cap, ctx->jerr.msg);
        jpeg_abort_compress(&ctx->cinfo);
        return -1;
    }
    return encode_tables_with_cinfo(
        &ctx->cinfo,
        &ctx->dest,
        &ctx->buf,
        &ctx->cap,
        quality,
        tables_mode,
        enc_mode,
        components,
        h_samp,
        v_samp,
        max_mem_bytes,
        out_buf,
        out_len,
        err_buf,
        err_cap);
}

int libtiff_rs_jpeg_enc_ctx_encode(
    LibtiffRsJpegEncCtx *ctx,
    const uint8_t *input,
    size_t input_len,
    uint32_t width,
    uint32_t rows,
    int32_t components,
    int32_t enc_mode,
    int32_t quality,
    int32_t suppress_tables_mode,
    int32_t h_samp,
    int32_t v_samp,
    int32_t restart_interval,
    int32_t separate_plane_id,
    size_t cap_hint,
    int64_t max_mem_bytes,
    const uint8_t **out_buf,
    size_t *out_len,
    char *err_buf,
    size_t err_cap
) {
    uint8_t * volatile staging = NULL;
    if (ctx == NULL || input == NULL || out_buf == NULL || out_len == NULL ||
        width == 0 || rows == 0 || components <= 0) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG encode");
        return -1;
    }
    *out_buf = NULL;
    *out_len = 0;
    jpeg_abort_compress(&ctx->cinfo);
    reset_err_flags(&ctx->jerr);
    if (setjmp(ctx->jerr.jmp)) {
        copy_err(err_buf, err_cap, ctx->jerr.msg);
        free(staging);
        jpeg_abort_compress(&ctx->cinfo);
        return -1;
    }
    return encode_image_with_cinfo(
        &ctx->cinfo,
        &ctx->dest,
        &ctx->buf,
        &ctx->cap,
        input,
        input_len,
        width,
        rows,
        components,
        enc_mode,
        quality,
        suppress_tables_mode,
        h_samp,
        v_samp,
        restart_interval,
        separate_plane_id,
        cap_hint,
        max_mem_bytes,
        out_buf,
        out_len,
        &staging,
        err_buf,
        err_cap);
}
