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

//! Error types and structured `printf`-template diagnostics matching LibTIFF 4.7.2.

use std::fmt;
use std::io;

#[cfg(test)]
#[path = "error_tests.rs"]
mod error_tests;

/// Result type alias using [`TiffError`].
pub type TiffResult<T> = Result<T, TiffError>;

/// Upstream LibTIFF error template for named integer overflows.
pub const FMT_INTEGER_OVERFLOW_IN: &str = "Integer overflow in %s";
/// Upstream LibTIFF error template for unnamed integer overflows.
pub const FMT_INTEGER_OVERFLOW: &str = "Integer overflow";
/// Upstream LibTIFF error template when classic 32-bit file size is exceeded.
pub const FMT_MAX_FILE_SIZE_EXCEEDED: &str = "Maximum TIFF file size exceeded";
/// Upstream LibTIFF warning template for unrecognized IFD tags.
pub const FMT_UNKNOWN_FIELD: &str = "Unknown field with tag %d (0x%x) encountered";
/// Upstream LibTIFF error template for invalid signed multiply arguments.
pub const FMT_INVALID_MUL_SSIZE: &str = "Invalid argument to _TIFFMultiplySSize() in %s";
/// Upstream LibTIFF error template for invalid signed add arguments.
pub const FMT_INVALID_ADD_SSIZE: &str = "Invalid argument to _TIFFAddSSize() in %s";
/// Upstream LibTIFF error template when a single allocation exceeds open options.
pub const FMT_ALLOC_SINGLE_LIMIT: &str =
    "Memory allocation of %lu bytes is beyond the %lu byte limit defined in open options";
/// Upstream LibTIFF error template when cumulated allocations exceed open options.
pub const FMT_ALLOC_CUMULATED_LIMIT: &str =
    "Cumulated memory allocation of %lu + %lu bytes is beyond the %lu cumulated byte limit defined in open options";
/// Upstream LibTIFF error template when an element allocation fails or overflows.
pub const FMT_ALLOC_FAILED_ELEMENTS: &str =
    "Failed to allocate memory for %s (%ld elements of %ld bytes each)";

/// Typed argument for a structured [`Diagnostic`], preserving C `va_list` argument width.
#[derive(Debug, Clone, PartialEq)]
pub enum DiagArg {
    /// String argument (`%s`).
    Str(String),
    /// Signed 32-bit integer (`%d`, `%i`).
    I32(i32),
    /// Unsigned 32-bit integer (`%u`, `%x`, `%X`).
    U32(u32),
    /// Signed 64-bit integer (`%ld`, `%zd`).
    I64(i64),
    /// Unsigned 64-bit integer (`%lu`, `%lx`, `%lX`, `%zu`).
    U64(u64),
    /// Double-precision floating-point argument (`%f`, `%g`).
    F64(f64),
}

impl DiagArg {
    fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I32(v) => Some(i64::from(v)),
            Self::U32(v) => Some(i64::from(v)),
            Self::I64(v) => Some(v),
            Self::U64(v) => i64::try_from(v).ok(),
            Self::Str(_) | Self::F64(_) => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::U32(v) => Some(u64::from(v)),
            Self::U64(v) => Some(v),
            Self::I32(v) => u64::try_from(v).ok(),
            Self::I64(v) => u64::try_from(v).ok(),
            Self::Str(_) | Self::F64(_) => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::F64(v) => Some(v),
            Self::I32(v) => Some(f64::from(v)),
            Self::U32(v) => Some(f64::from(v)),
            Self::I64(v) => Some(v as f64),
            Self::U64(v) => Some(v as f64),
            Self::Str(_) => None,
        }
    }

    fn fmt_fallback(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::I32(v) => v.to_string(),
            Self::U32(v) => v.to_string(),
            Self::I64(v) => v.to_string(),
            Self::U64(v) => v.to_string(),
            Self::F64(v) => v.to_string(),
        }
    }
}

/// Structured diagnostic preserving upstream LibTIFF `fmt` templates and typed arguments.
///
/// Stage 6 C ABI uses `module`, `fmt`, and `args` to invoke C `TIFFErrorHandler*` /
/// `TIFFWarningHandler*` callbacks with exact upstream format strings expected by downstream
/// consumers such as GDAL.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    /// `true` for warning diagnostics (`TIFFWarning*`), `false` for errors (`TIFFError*`).
    pub is_warning: bool,
    /// Originating LibTIFF module/function name (e.g. `"TIFFReadDirectory"`).
    pub module: &'static str,
    /// Upstream `printf`-style format string template.
    pub fmt: &'static str,
    /// Typed arguments corresponding to placeholders in `fmt`.
    pub args: Vec<DiagArg>,
}

impl Diagnostic {
    /// Constructs an error diagnostic.
    pub fn error(module: &'static str, fmt: &'static str, args: Vec<DiagArg>) -> Self {
        Self {
            is_warning: false,
            module,
            fmt,
            args,
        }
    }

    /// Constructs a warning diagnostic.
    pub fn warning(module: &'static str, fmt: &'static str, args: Vec<DiagArg>) -> Self {
        Self {
            is_warning: true,
            module,
            fmt,
            args,
        }
    }

    /// Formats `self.fmt` using `self.args` without invoking C varargs.
    pub fn format_message(&self) -> String {
        format_printf(self.fmt, &self.args)
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = self.format_message();
        if self.module.is_empty() {
            f.write_str(&msg)
        } else {
            write!(f, "{}: {msg}", self.module)
        }
    }
}

/// Formats a C `printf`-style format string using typed [`DiagArg`] values.
///
/// Never panics on malformed format specifiers or mismatched argument counts.
pub fn format_printf(fmt_str: &str, args: &[DiagArg]) -> String {
    let bytes = fmt_str.as_bytes();
    let mut out = String::with_capacity(fmt_str.len());
    let mut i = 0;
    let mut arg_idx = 0;

    while i < bytes.len() {
        if bytes[i] != b'%' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'%' {
                i += 1;
            }
            out.push_str(&fmt_str[start..i]);
            continue;
        }

        let spec_start = i;
        i += 1;
        if i >= bytes.len() {
            out.push('%');
            break;
        }
        if bytes[i] == b'%' {
            out.push('%');
            i += 1;
            continue;
        }

        // Parse optional flags (`#`, `0`), width, `.precision`, and length (`l`/`ll`/`z`).
        let mut alt_form = false;
        let mut zero_pad = false;
        while i < bytes.len() && matches!(bytes[i], b'#' | b'0') {
            if bytes[i] == b'#' {
                alt_form = true;
            } else {
                zero_pad = true;
            }
            i += 1;
        }

        let width_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let width: usize = fmt_str[width_start..i].parse().unwrap_or(0);

        let mut precision: Option<usize> = None;
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            let prec_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            precision = Some(fmt_str[prec_start..i].parse().unwrap_or(0));
        }

        while i < bytes.len() && matches!(bytes[i], b'l' | b'z' | b'h') {
            i += 1;
        }

        if i >= bytes.len() {
            out.push_str(&fmt_str[spec_start..]);
            break;
        }

        let conv = bytes[i];
        i += 1;
        let Some(arg) = args.get(arg_idx) else {
            out.push_str(&fmt_str[spec_start..i]);
            continue;
        };

        if format_specifier(&mut out, conv, arg, alt_form, zero_pad, width, precision) {
            arg_idx += 1;
        } else {
            out.push_str(&fmt_str[spec_start..i]);
        }
    }

    out
}

fn format_specifier(
    out: &mut String,
    conv: u8,
    arg: &DiagArg,
    alt_form: bool,
    zero_pad: bool,
    width: usize,
    precision: Option<usize>,
) -> bool {
    match conv {
        b's' => {
            out.push_str(&arg.fmt_fallback());
            true
        }
        b'd' | b'i' => {
            let rendered = match arg.as_i64() {
                Some(v) => format_int_width(v, zero_pad, width),
                None => arg.fmt_fallback(),
            };
            out.push_str(&rendered);
            true
        }
        b'u' => {
            let rendered = match arg.as_u64() {
                Some(v) => format_uint_width(v, zero_pad, width),
                None => arg.fmt_fallback(),
            };
            out.push_str(&rendered);
            true
        }
        b'x' | b'X' => {
            let upper = conv == b'X';
            let rendered = match arg.as_u64() {
                Some(v) => format_hex(v, upper, alt_form, zero_pad, width),
                None => arg.fmt_fallback(),
            };
            out.push_str(&rendered);
            true
        }
        b'f' | b'g' => {
            let rendered = match arg.as_f64() {
                Some(v) => match precision {
                    Some(p) => format!("{v:.p$}"),
                    None => format!("{v}"),
                },
                None => arg.fmt_fallback(),
            };
            out.push_str(&rendered);
            true
        }
        _ => false,
    }
}

fn format_int_width(v: i64, zero_pad: bool, width: usize) -> String {
    if zero_pad && width > 0 {
        format!("{v:0width$}")
    } else {
        v.to_string()
    }
}

fn format_uint_width(v: u64, zero_pad: bool, width: usize) -> String {
    if zero_pad && width > 0 {
        format!("{v:0width$}")
    } else {
        v.to_string()
    }
}

fn format_hex(v: u64, upper: bool, alt_form: bool, zero_pad: bool, width: usize) -> String {
    let digits = if upper {
        format!("{v:X}")
    } else {
        format!("{v:x}")
    };
    let prefix = if alt_form && v != 0 {
        if upper {
            "0X"
        } else {
            "0x"
        }
    } else {
        ""
    };
    if zero_pad && width > prefix.len() + digits.len() {
        let pad = width - prefix.len() - digits.len();
        format!("{prefix}{}{digits}", "0".repeat(pad))
    } else {
        format!("{prefix}{digits}")
    }
}

/// Unified error type for `libtiff-rs`.
#[derive(Debug, Clone, PartialEq)]
pub enum TiffError {
    /// Underlying I/O failure.
    Io {
        kind: io::ErrorKind,
        message: String,
    },
    /// Invalid TIFF/BigTIFF/MDI header magic, version, or offset size.
    InvalidHeader(String),
    /// Invalid argument passed to a TIFF routine.
    InvalidArgument {
        module: &'static str,
        fmt: &'static str,
    },
    /// Checked arithmetic overflow.
    IntegerOverflow { module: &'static str, named: bool },
    /// Memory allocation failure.
    OutOfMemory {
        module: &'static str,
        requested: usize,
    },
    /// Allocation rejected by [`crate::alloc::OpenOptions`] memory limits.
    AllocationLimitExceeded {
        module: &'static str,
        requested: usize,
        current: usize,
        limit: usize,
        cumulated: bool,
    },
    /// Classic 32-bit TIFF 4 GiB offset limit exceeded.
    MaxFileSizeExceeded { module: &'static str },
    /// Encountered an unknown TIFF field tag.
    UnknownTag { module: &'static str, tag: u32 },
    /// Malformed or out-of-bounds IFD structure.
    InvalidIfd(String),
    /// Detected cyclic IFD chain.
    IfdLoop { dir_index: u32, offset: u64 },
    /// Required TIFF tag is missing.
    MissingTag(u32),
    /// Tag count, type, or value is invalid.
    InvalidTagValue { tag: u32, message: String },
    /// Unsupported TIFF feature, bit depth, or photometric mode.
    Unsupported(String),
    /// Compression/decompression codec error.
    Codec { scheme: u16, message: String },
    /// Decompressed output exceeded configured compression-bomb limits.
    CompressionBomb { decoded: u64, limit: u64 },
    /// Arbitrary structured upstream diagnostic.
    Diagnostic(Diagnostic),
}

impl TiffError {
    /// Creates an [`Self::IntegerOverflow`] emitting `"Integer overflow in %s"`.
    pub fn integer_overflow(module: &'static str) -> Self {
        Self::IntegerOverflow {
            module,
            named: true,
        }
    }

    /// Creates an [`Self::IntegerOverflow`] emitting `"Integer overflow"`.
    pub fn integer_overflow_unnamed(module: &'static str) -> Self {
        Self::IntegerOverflow {
            module,
            named: false,
        }
    }

    /// Creates an [`Self::InvalidArgument`] with an upstream format template taking `module`.
    pub fn invalid_argument(module: &'static str, fmt: &'static str) -> Self {
        Self::InvalidArgument { module, fmt }
    }

    /// Creates an [`Self::OutOfMemory`] error.
    pub fn out_of_memory(module: &'static str, requested: usize) -> Self {
        Self::OutOfMemory { module, requested }
    }

    /// Creates an [`Self::AllocationLimitExceeded`] error for the single-allocation limit.
    pub fn single_alloc_limit(module: &'static str, requested: usize, limit: usize) -> Self {
        Self::AllocationLimitExceeded {
            module,
            requested,
            current: 0,
            limit,
            cumulated: false,
        }
    }

    /// Creates an [`Self::AllocationLimitExceeded`] error for the cumulated allocation limit.
    pub fn cumulated_alloc_limit(
        module: &'static str,
        requested: usize,
        current: usize,
        limit: usize,
    ) -> Self {
        Self::AllocationLimitExceeded {
            module,
            requested,
            current,
            limit,
            cumulated: true,
        }
    }

    /// Converts this error into a structured [`Diagnostic`] preserving upstream `fmt` templates.
    pub fn to_diagnostic(&self) -> Diagnostic {
        match self {
            Self::Io { message, .. } => {
                Diagnostic::error("TiffIo", "%s", vec![DiagArg::Str(message.clone())])
            }
            Self::InvalidHeader(msg) => {
                Diagnostic::error("TIFFOpen", "%s", vec![DiagArg::Str(msg.clone())])
            }
            Self::InvalidArgument { module, fmt } => {
                Diagnostic::error(module, fmt, vec![DiagArg::Str((*module).to_owned())])
            }
            Self::IntegerOverflow { module, named } => {
                if *named {
                    Diagnostic::error(
                        module,
                        FMT_INTEGER_OVERFLOW_IN,
                        vec![DiagArg::Str((*module).to_owned())],
                    )
                } else {
                    Diagnostic::error(module, FMT_INTEGER_OVERFLOW, Vec::new())
                }
            }
            Self::OutOfMemory { module, requested } => Diagnostic::error(
                module,
                "Out of memory allocating %lu bytes",
                vec![DiagArg::U64(*requested as u64)],
            ),
            Self::AllocationLimitExceeded {
                module,
                requested,
                current,
                limit,
                cumulated,
            } => {
                if *cumulated {
                    Diagnostic::error(
                        module,
                        FMT_ALLOC_CUMULATED_LIMIT,
                        vec![
                            DiagArg::U64(*requested as u64),
                            DiagArg::U64(*current as u64),
                            DiagArg::U64(*limit as u64),
                        ],
                    )
                } else {
                    Diagnostic::error(
                        module,
                        FMT_ALLOC_SINGLE_LIMIT,
                        vec![DiagArg::U64(*requested as u64), DiagArg::U64(*limit as u64)],
                    )
                }
            }
            Self::MaxFileSizeExceeded { module } => {
                Diagnostic::error(module, FMT_MAX_FILE_SIZE_EXCEEDED, Vec::new())
            }
            Self::UnknownTag { module, tag } => Diagnostic::warning(
                module,
                FMT_UNKNOWN_FIELD,
                vec![DiagArg::I32(*tag as i32), DiagArg::U32(*tag)],
            ),
            Self::InvalidIfd(msg) => {
                Diagnostic::error("TIFFReadDirectory", "%s", vec![DiagArg::Str(msg.clone())])
            }
            Self::IfdLoop { dir_index, offset } => Diagnostic::error(
                "TIFFReadDirectory",
                "TIFF directory %u has IFD looping at offset 0x%lx (%lu)",
                vec![
                    DiagArg::U32(*dir_index),
                    DiagArg::U64(*offset),
                    DiagArg::U64(*offset),
                ],
            ),
            Self::MissingTag(tag) => Diagnostic::error(
                "TIFFReadDirectory",
                "TIFF directory is missing required tag %u (0x%x)",
                vec![DiagArg::U32(*tag), DiagArg::U32(*tag)],
            ),
            Self::InvalidTagValue { tag, message } => Diagnostic::error(
                "TIFFSetField",
                "Invalid value for tag %u: %s",
                vec![DiagArg::U32(*tag), DiagArg::Str(message.clone())],
            ),
            Self::Unsupported(msg) => {
                Diagnostic::error("libtiff", "%s", vec![DiagArg::Str(msg.clone())])
            }
            Self::Codec { scheme, message } => Diagnostic::error(
                "TIFFCodec",
                "Codec %u error: %s",
                vec![
                    DiagArg::U32(u32::from(*scheme)),
                    DiagArg::Str(message.clone()),
                ],
            ),
            Self::CompressionBomb { decoded, limit } => Diagnostic::error(
                "TIFFCodec",
                "Decompressed size %lu exceeds limit %lu",
                vec![DiagArg::U64(*decoded), DiagArg::U64(*limit)],
            ),
            Self::Diagnostic(diag) => diag.clone(),
        }
    }
}

impl fmt::Display for TiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.to_diagnostic().fmt(f)
    }
}

impl std::error::Error for TiffError {}

impl From<io::Error> for TiffError {
    fn from(err: io::Error) -> Self {
        Self::Io {
            kind: err.kind(),
            message: err.to_string(),
        }
    }
}
