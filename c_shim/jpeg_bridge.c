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

#define LIBTIFF_RS_JPEG_INIT_OUT_CAP 512u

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
} LibtiffRsJpegHeader;

typedef struct {
    struct jpeg_error_mgr pub;
    jmp_buf jmp;
    char msg[JMSG_LENGTH_MAX];
    int corrupt_warn;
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
    uint8_t *buf;
    size_t cap;
    size_t len;
} LibtiffRsDestMgr;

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

static void libtiff_rs_error_exit(j_common_ptr cinfo) {
    LibtiffRsJpegErr *err = (LibtiffRsJpegErr *)cinfo->err;
    (*cinfo->err->format_message)(cinfo, err->msg);
    longjmp(err->jmp, 1);
}

static void libtiff_rs_emit_message(j_common_ptr cinfo, int msg_level) {
    if (msg_level < 0) {
        LibtiffRsJpegErr *err = (LibtiffRsJpegErr *)cinfo->err;
        if (err->pub.num_warnings == 0) {
            (*cinfo->err->format_message)(cinfo, err->msg);
        }
        err->pub.num_warnings++;
        if (cinfo->err->msg_code != JWRN_EXTRANEOUS_DATA) {
            err->corrupt_warn = 1;
        }
    }
}

static void init_err_mgr(LibtiffRsJpegErr *jerr) {
    memset(jerr, 0, sizeof(*jerr));
    jpeg_std_error(&jerr->pub);
    jerr->pub.error_exit = libtiff_rs_error_exit;
    jerr->pub.emit_message = libtiff_rs_emit_message;
}

static void apply_max_mem(j_common_ptr cinfo, int64_t max_mem_bytes) {
    if (max_mem_bytes > 0) {
#if LONG_MAX < INT64_MAX
        long limit = (max_mem_bytes > (int64_t)LONG_MAX) ? LONG_MAX : (long)max_mem_bytes;
#else
        long limit = (long)max_mem_bytes;
#endif
        cinfo->mem->max_memory_to_use = limit;
    }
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

static void libtiff_rs_dest_grow(j_compress_ptr cinfo, size_t new_cap) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    size_t used = dest->cap - dest->pub.free_in_buffer;
    uint8_t *new_buf = (uint8_t *)realloc(dest->buf, new_cap);
    if (new_buf == NULL) {
        ERREXIT(cinfo, JERR_OUT_OF_MEMORY);
    }
    dest->buf = new_buf;
    dest->cap = new_cap;
    dest->pub.next_output_byte = new_buf + used;
    dest->pub.free_in_buffer = new_cap - used;
}

static void libtiff_rs_init_destination(j_compress_ptr cinfo) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    dest->buf = NULL;
    dest->cap = 0;
    dest->len = 0;
    dest->pub.free_in_buffer = 0;
    libtiff_rs_dest_grow(cinfo, LIBTIFF_RS_JPEG_INIT_OUT_CAP);
}

static boolean libtiff_rs_empty_output_buffer(j_compress_ptr cinfo) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    size_t new_cap = (dest->cap <= SIZE_MAX / 2) ? (dest->cap * 2) : SIZE_MAX;
    dest->pub.free_in_buffer = 0;
    libtiff_rs_dest_grow(cinfo, new_cap);
    return TRUE;
}

static void libtiff_rs_term_destination(j_compress_ptr cinfo) {
    LibtiffRsDestMgr *dest = (LibtiffRsDestMgr *)cinfo->dest;
    dest->len = dest->cap - dest->pub.free_in_buffer;
}

static void setup_mem_dest(j_compress_ptr cinfo, LibtiffRsDestMgr *dest) {
    memset(dest, 0, sizeof(*dest));
    dest->pub.init_destination = libtiff_rs_init_destination;
    dest->pub.empty_output_buffer = libtiff_rs_empty_output_buffer;
    dest->pub.term_destination = libtiff_rs_term_destination;
    cinfo->dest = &dest->pub;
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
        int rc;
        setup_mem_source(dinfo, src, tables, tables_len);
        rc = jpeg_read_header(dinfo, FALSE);
        if (input != NULL && input_len > 0) {
            if (rc != JPEG_HEADER_TABLES_ONLY) {
                copy_err(err_buf, err_cap, "JPEGTables is not an abbreviated tables stream");
                return -1;
            }
        } else {
            return (rc == JPEG_HEADER_OK) ? 1 : 0;
        }
    }
    jerr->corrupt_warn = 0;
    jerr->pub.num_warnings = 0;
    setup_mem_source(dinfo, src, input, input_len);
    jpeg_read_header(dinfo, TRUE);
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
    int i;

    if (out_hdr == NULL || ((tables == NULL || tables_len == 0) && (input == NULL || input_len == 0))) {
        copy_err(err_buf, err_cap, "empty JPEG input for header peek");
        return -1;
    }
    memset(out_hdr, 0, sizeof(*out_hdr));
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

    out_hdr->saw_sof = saw_sof;
    if (saw_sof) {
        int n = dinfo.num_components;
        if (n > 4) {
            n = 4;
        }
        out_hdr->width = (uint32_t)dinfo.image_width;
        out_hdr->height = (uint32_t)dinfo.image_height;
        out_hdr->num_components = dinfo.num_components;
        out_hdr->jpeg_color_space = (int32_t)dinfo.jpeg_color_space;
        out_hdr->data_precision = dinfo.data_precision;
        out_hdr->restart_interval = (int32_t)dinfo.restart_interval;
        for (i = 0; i < n; i++) {
            out_hdr->h_samp[i] = (uint8_t)dinfo.comp_info[i].h_samp_factor;
            out_hdr->v_samp[i] = (uint8_t)dinfo.comp_info[i].v_samp_factor;
            out_hdr->comp_id[i] = (uint8_t)dinfo.comp_info[i].component_id;
            out_hdr->quant_tbl_no[i] = (uint8_t)dinfo.comp_info[i].quant_tbl_no;
        }
    }

    jpeg_abort_decompress(&dinfo);
    jpeg_destroy_decompress(&dinfo);
    return 0;
}

static uint8_t *alloc_staging_or_err(j_common_ptr cinfo, size_t size) {
    uint8_t *buf = (uint8_t *)malloc(size);
    if (buf == NULL) {
        ERREXIT(cinfo, JERR_OUT_OF_MEMORY);
    }
    return buf;
}

static int valid_samp_factor(int s) {
    return s == 1 || s == 2 || s == 4;
}

static int decode_raw_ycbcr_loop(
    j_decompress_ptr dinfo,
    uint8_t *out,
    size_t out_len,
    uint32_t expected_rows,
    size_t *out_written,
    uint8_t **staging_out,
    char *err_buf,
    size_t err_cap
) {
    int h_samp = dinfo->comp_info[0].h_samp_factor;
    int v_samp = dinfo->comp_info[0].v_samp_factor;
    size_t mcu_w = (size_t)h_samp * DCTSIZE;
    size_t mcu_h = (size_t)v_samp * DCTSIZE;
    size_t x_mcus = ((size_t)dinfo->output_width + mcu_w - 1) / mcu_w;
    size_t y_buf_w = x_mcus * mcu_w;
    size_t c_buf_w = x_mcus * DCTSIZE;
    size_t x_blocks = ((size_t)dinfo->output_width + (size_t)h_samp - 1) / (size_t)h_samp;
    size_t y_blocks = ((size_t)expected_rows + (size_t)v_samp - 1) / (size_t)v_samp;
    size_t clump_bytes = (size_t)h_samp * (size_t)v_samp + 2;
    size_t needed = y_blocks * x_blocks * clump_bytes;
    size_t y_plane_sz = mcu_h * y_buf_w;
    size_t c_plane_sz = DCTSIZE * c_buf_w;
    JSAMPROW y_rows[MAX_SAMP_FACTOR * DCTSIZE];
    JSAMPROW cb_rows[DCTSIZE];
    JSAMPROW cr_rows[DCTSIZE];
    JSAMPARRAY planes[3];
    uint8_t *staging;
    uint8_t *dst = out;
    size_t r;

    if (out_len < needed) {
        copy_err(err_buf, err_cap, "output buffer too small for raw YCbCr JPEG chunk");
        return -1;
    }

    staging = alloc_staging_or_err((j_common_ptr)dinfo, y_plane_sz + 2 * c_plane_sz);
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

    while (dinfo->output_scanline < dinfo->output_height) {
        JDIMENSION start_row = dinfo->output_scanline;
        (void)jpeg_read_raw_data(dinfo, planes, (JDIMENSION)mcu_h);
        if (start_row < expected_rows) {
            size_t valid_rows = expected_rows - start_row;
            size_t n_by;
            size_t by;
            if (valid_rows > mcu_h) {
                valid_rows = mcu_h;
            }
            n_by = (valid_rows + (size_t)v_samp - 1) / (size_t)v_samp;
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

    *out_written = needed;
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
    int saw_sof;

    if (out_written != NULL) {
        *out_written = 0;
    }
    if (input == NULL || input_len == 0 || out == NULL || out_written == NULL) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG decode");
        return -1;
    }

    init_err_mgr(&jerr);
    dinfo.err = &jerr.pub;

    if (setjmp(jerr.jmp)) {
        copy_err(err_buf, err_cap, jerr.msg);
        free(staging);
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }

    jpeg_create_decompress(&dinfo);
    apply_max_mem((j_common_ptr)&dinfo, max_mem_bytes);

    saw_sof = read_abbreviated_header(
        &dinfo, &src, tables, tables_len, input, input_len, &jerr, err_buf, err_cap);
    if (saw_sof <= 0) {
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }

    if (dinfo.data_precision != 8) {
        copy_err(err_buf, err_cap, "only 8-bit JPEG precision is supported");
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }
    if ((uint32_t)dinfo.image_width != expected_width ||
        (uint32_t)dinfo.image_height != expected_rows) {
        copy_err(err_buf, err_cap, "JPEG chunk dimensions do not match TIFF strip/tile geometry");
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }
    if (expected_components > 0 && dinfo.num_components != expected_components) {
        copy_err(err_buf, err_cap, "JPEG component count does not match TIFF SamplesPerPixel");
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }

    if (decode_mode == LIBTIFF_RS_JPEG_DECODE_RAW_YCBCR) {
        if (dinfo.num_components != 3 || dinfo.jpeg_color_space != JCS_YCbCr ||
            !valid_samp_factor(dinfo.comp_info[0].h_samp_factor) ||
            !valid_samp_factor(dinfo.comp_info[0].v_samp_factor) ||
            dinfo.comp_info[1].h_samp_factor != 1 || dinfo.comp_info[1].v_samp_factor != 1 ||
            dinfo.comp_info[2].h_samp_factor != 1 || dinfo.comp_info[2].v_samp_factor != 1) {
            copy_err(err_buf, err_cap, "unsupported YCbCr subsampling or colorspace for raw decode");
            jpeg_destroy_decompress(&dinfo);
            return -1;
        }
        dinfo.raw_data_out = TRUE;
        dinfo.out_color_space = JCS_YCbCr;
        dinfo.do_fancy_upsampling = FALSE;
        jpeg_start_decompress(&dinfo);
        if (decode_raw_ycbcr_loop(
                &dinfo, out, out_len, expected_rows, out_written, (uint8_t **)&staging,
                err_buf, err_cap) != 0) {
            free(staging);
            jpeg_abort_decompress(&dinfo);
            jpeg_destroy_decompress(&dinfo);
            return -1;
        }
        free(staging);
        staging = NULL;
    } else {
        size_t row_bytes;
        size_t needed;
        if (decode_mode == LIBTIFF_RS_JPEG_DECODE_RGB) {
            if (dinfo.num_components == 3 && dinfo.jpeg_color_space != JCS_UNKNOWN) {
                dinfo.out_color_space = JCS_RGB;
            } else if (dinfo.num_components == 1) {
                dinfo.out_color_space = JCS_GRAYSCALE;
            }
        } else if (dinfo.jpeg_color_space == JCS_YCCK) {
            dinfo.out_color_space = JCS_CMYK;
        } else {
            dinfo.out_color_space = dinfo.jpeg_color_space;
        }

        jpeg_start_decompress(&dinfo);
        row_bytes = (size_t)dinfo.output_width * (size_t)dinfo.output_components;
        needed = row_bytes * (size_t)dinfo.output_height;
        if (out_len < needed) {
            copy_err(err_buf, err_cap, "output buffer too small for decoded JPEG scanlines");
            jpeg_abort_decompress(&dinfo);
            jpeg_destroy_decompress(&dinfo);
            return -1;
        }
        while (dinfo.output_scanline < dinfo.output_height) {
            JSAMPROW rp = out + (size_t)dinfo.output_scanline * row_bytes;
            jpeg_read_scanlines(&dinfo, &rp, 1);
        }
        *out_written = needed;
    }

    if (jerr.corrupt_warn != 0) {
        copy_err(err_buf, err_cap, jerr.msg);
        jpeg_abort_decompress(&dinfo);
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }

    jpeg_finish_decompress(&dinfo);
    if (jerr.corrupt_warn != 0 || (!allow_no_eoi && src.eof_hits > 0)) {
        copy_err(err_buf, err_cap, "truncated JPEG stream (premature EOF)");
        jpeg_destroy_decompress(&dinfo);
        return -1;
    }

    jpeg_destroy_decompress(&dinfo);
    return 0;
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
        jpeg_set_quality(cinfo, quality, TRUE);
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
        jpeg_set_quality(cinfo, quality, TRUE);
    }

    if (restart_interval > 0) {
        cinfo->restart_interval = (unsigned int)restart_interval;
    }
    return 0;
}

static void apply_table_suppression(j_compress_ptr cinfo, int suppress_mask) {
    int i;
    boolean sup_q = (suppress_mask & 1) != 0;
    boolean sup_h = (suppress_mask & 2) != 0;
    for (i = 0; i < NUM_QUANT_TBLS; i++) {
        if (cinfo->quant_tbl_ptrs[i] != NULL) {
            cinfo->quant_tbl_ptrs[i]->sent_table = sup_q;
        }
    }
    for (i = 0; i < NUM_HUFF_TBLS; i++) {
        if (cinfo->dc_huff_tbl_ptrs[i] != NULL) {
            cinfo->dc_huff_tbl_ptrs[i]->sent_table = sup_h;
        }
        if (cinfo->ac_huff_tbl_ptrs[i] != NULL) {
            cinfo->ac_huff_tbl_ptrs[i]->sent_table = sup_h;
        }
    }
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

    if (out_buf == NULL || out_len == NULL || (tables_mode & 3) == 0) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG table generation");
        return -1;
    }
    *out_buf = NULL;
    *out_len = 0;

    init_err_mgr(&jerr);
    cinfo.err = &jerr.pub;
    memset(&dest, 0, sizeof(dest));

    if (setjmp(jerr.jmp)) {
        copy_err(err_buf, err_cap, jerr.msg);
        free(dest.buf);
        jpeg_destroy_compress(&cinfo);
        return -1;
    }

    jpeg_create_compress(&cinfo);
    apply_max_mem((j_common_ptr)&cinfo, max_mem_bytes);
    setup_mem_dest(&cinfo, &dest);

    if (configure_compress_params(
            &cinfo, 1, 1, components, enc_mode, quality, h_samp, v_samp, 0, -1, err_buf, err_cap) != 0) {
        jpeg_destroy_compress(&cinfo);
        return -1;
    }

    /* Emit only the table classes selected in tables_mode (bit 0 = DQT, bit 1 = DHT). */
    apply_table_suppression(&cinfo, (~tables_mode) & 3);
    jpeg_write_tables(&cinfo);

    *out_buf = dest.buf;
    *out_len = dest.len;
    jpeg_destroy_compress(&cinfo);
    return 0;
}

static int encode_raw_ycbcr_loop(
    j_compress_ptr cinfo,
    const uint8_t *input,
    size_t input_len,
    uint32_t width,
    uint32_t rows,
    int h_samp,
    int v_samp,
    uint8_t **staging_out,
    char *err_buf,
    size_t err_cap
) {
    size_t mcu_w = (size_t)h_samp * DCTSIZE;
    size_t mcu_h = (size_t)v_samp * DCTSIZE;
    size_t x_mcus = ((size_t)width + mcu_w - 1) / mcu_w;
    size_t y_buf_w = x_mcus * mcu_w;
    size_t c_buf_w = x_mcus * DCTSIZE;
    size_t x_blocks = ((size_t)width + (size_t)h_samp - 1) / (size_t)h_samp;
    size_t y_blocks = ((size_t)rows + (size_t)v_samp - 1) / (size_t)v_samp;
    size_t clump_bytes = (size_t)h_samp * (size_t)v_samp + 2;
    size_t row_clump_bytes = x_blocks * clump_bytes;
    size_t needed = y_blocks * row_clump_bytes;
    size_t y_plane_sz = mcu_h * y_buf_w;
    size_t c_plane_sz = DCTSIZE * c_buf_w;
    JSAMPROW y_rows[MAX_SAMP_FACTOR * DCTSIZE];
    JSAMPROW cb_rows[DCTSIZE];
    JSAMPROW cr_rows[DCTSIZE];
    JSAMPARRAY planes[3];
    uint8_t *staging;
    size_t r;

    if (input_len < needed) {
        copy_err(err_buf, err_cap, "input buffer too small for raw YCbCr JPEG encode");
        return -1;
    }

    staging = alloc_staging_or_err((j_common_ptr)cinfo, y_plane_sz + 2 * c_plane_sz);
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
            if (blk_y >= y_blocks) {
                blk_y = y_blocks - 1;
            }
            src_row = input + blk_y * row_clump_bytes;
            for (bx = 0; bx < x_blocks; bx++) {
                const uint8_t *clump = src_row + bx * clump_bytes;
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

    if (input == NULL || out_buf == NULL || out_len == NULL || width == 0 || rows == 0 ||
        components <= 0) {
        copy_err(err_buf, err_cap, "invalid arguments for JPEG encode");
        return -1;
    }
    *out_buf = NULL;
    *out_len = 0;

    init_err_mgr(&jerr);
    cinfo.err = &jerr.pub;
    memset(&dest, 0, sizeof(dest));

    if (setjmp(jerr.jmp)) {
        copy_err(err_buf, err_cap, jerr.msg);
        free(staging);
        free(dest.buf);
        jpeg_destroy_compress(&cinfo);
        return -1;
    }

    jpeg_create_compress(&cinfo);
    apply_max_mem((j_common_ptr)&cinfo, max_mem_bytes);
    setup_mem_dest(&cinfo, &dest);

    if (configure_compress_params(
            &cinfo, width, rows, components, enc_mode, quality, h_samp, v_samp,
            restart_interval, separate_plane_id, err_buf, err_cap) != 0) {
        jpeg_destroy_compress(&cinfo);
        return -1;
    }

    if (enc_mode == LIBTIFF_RS_JPEG_ENC_RAW_YCBCR) {
        cinfo.raw_data_in = TRUE;
    }
    apply_table_suppression(&cinfo, suppress_tables_mode & 3);
    jpeg_start_compress(&cinfo, FALSE);

    if (enc_mode == LIBTIFF_RS_JPEG_ENC_RAW_YCBCR) {
        if (encode_raw_ycbcr_loop(
                &cinfo, input, input_len, width, rows, h_samp, v_samp, (uint8_t **)&staging,
                err_buf, err_cap) != 0) {
            free(staging);
            free(dest.buf);
            jpeg_abort_compress(&cinfo);
            jpeg_destroy_compress(&cinfo);
            return -1;
        }
        free(staging);
        staging = NULL;
    } else {
        size_t row_bytes = (size_t)width * (size_t)components;
        size_t needed = row_bytes * (size_t)rows;
        if (input_len < needed) {
            copy_err(err_buf, err_cap, "input buffer too small for JPEG scanline encode");
            free(dest.buf);
            jpeg_abort_compress(&cinfo);
            jpeg_destroy_compress(&cinfo);
            return -1;
        }
        while (cinfo.next_scanline < cinfo.image_height) {
            /* Cast away const for libjpeg-turbo C89 JSAMPROW signature (read-only during compress). */
            JSAMPROW rp = (JSAMPROW)(uintptr_t)(input + (size_t)cinfo.next_scanline * row_bytes);
            jpeg_write_scanlines(&cinfo, &rp, 1);
        }
    }

    jpeg_finish_compress(&cinfo);
    *out_buf = dest.buf;
    *out_len = dest.len;
    jpeg_destroy_compress(&cinfo);
    return 0;
}
