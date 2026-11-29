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

use std::borrow::Cow;
use std::fmt;
use std::io;

#[cfg(test)]
#[path = "error_tests.rs"]
mod error_tests;

/// Result type alias using [`TiffError`].
pub type TiffResult<T> = Result<T, TiffError>;

/// Maximum field width or precision accepted by [`format_printf`] to prevent OOM DoS.
pub const MAX_PRINTF_WIDTH: usize = 1024;

/// Upstream LibTIFF error template for named integer overflows.
pub const FMT_INTEGER_OVERFLOW_IN: &str = "Integer overflow in %s";
/// Upstream LibTIFF error template for unnamed integer overflows.
pub const FMT_INTEGER_OVERFLOW: &str = "Integer overflow";
/// Upstream LibTIFF error template when classic 32-bit file size is exceeded.
pub const FMT_MAX_FILE_SIZE_EXCEEDED: &str = "Maximum TIFF file size exceeded";
/// Upstream LibTIFF warning template for unrecognized IFD tags.
pub const FMT_UNKNOWN_FIELD: &str = "Unknown field with tag %u (0x%x) encountered";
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
/// Upstream LibTIFF warning template for cyclic IFD chains.
pub const FMT_IFD_LOOP: &str =
    "TIFF directory %d has IFD looping to directory %u at offset 0x%lx (%lu)";
/// Upstream LibTIFF error template when a required directory field is missing.
pub const FMT_MISSING_TAG: &str = "TIFF directory is missing required \"%s\" field";

/// Typed argument for a structured [`Diagnostic`], preserving C `va_list` argument width.
#[derive(Debug, Clone, PartialEq)]
pub enum DiagArg {
    /// String argument (`%s`).
    Str(String),
    /// Signed 32-bit integer (`%d`, `%i`, `%c`).
    I32(i32),
    /// Unsigned 32-bit integer (`%u`, `%x`, `%X`, `%o`).
    U32(u32),
    /// Signed 64-bit integer (`%ld`, `%zd`).
    I64(i64),
    /// Unsigned 64-bit integer (`%lu`, `%lx`, `%lX`, `%zu`).
    U64(u64),
    /// Double-precision floating-point argument (`%f`, `%g`, `%e`).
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

    fn as_u64_for_printf(&self, is_long: bool) -> Option<u64> {
        match *self {
            Self::U32(v) => Some(u64::from(v)),
            Self::U64(v) => Some(v),
            Self::I32(v) => Some(if is_long {
                (v as i64) as u64
            } else {
                u64::from(v as u32)
            }),
            Self::I64(v) => Some(v as u64),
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
    /// Originating LibTIFF module/function name or file handle name (e.g. `"TIFFReadDirectory"`).
    pub module: Cow<'static, str>,
    /// Upstream `printf`-style format string template.
    pub fmt: &'static str,
    /// Typed arguments corresponding to placeholders in `fmt`.
    pub args: Vec<DiagArg>,
}

impl Diagnostic {
    /// Constructs an error diagnostic.
    pub fn error(
        module: impl Into<Cow<'static, str>>,
        fmt: &'static str,
        args: Vec<DiagArg>,
    ) -> Self {
        Self {
            is_warning: false,
            module: module.into(),
            fmt,
            args,
        }
    }

    /// Constructs a warning diagnostic.
    pub fn warning(
        module: impl Into<Cow<'static, str>>,
        fmt: &'static str,
        args: Vec<DiagArg>,
    ) -> Self {
        Self {
            is_warning: true,
            module: module.into(),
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

#[derive(Clone, Copy)]
struct PrintfSpec {
    alt_form: bool,
    zero_pad: bool,
    left_align: bool,
    plus_sign: bool,
    space_sign: bool,
    is_long: bool,
    width: usize,
    precision: Option<usize>,
}

fn parse_capped_uint(bytes: &[u8], i: &mut usize) -> usize {
    let mut val = 0_usize;
    while *i < bytes.len() && bytes[*i].is_ascii_digit() {
        let d = (bytes[*i] - b'0') as usize;
        val = val.saturating_mul(10).saturating_add(d).min(MAX_PRINTF_WIDTH);
        *i += 1;
    }
    val
}

/// Formats a C `printf`-style format string using typed [`DiagArg`] values.
///
/// UTF-8 safe and bounded (`width`/`precision` capped at [`MAX_PRINTF_WIDTH`]) so untrusted
/// format strings cannot panic on non-ASCII char boundaries or trigger OOM aborts.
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

        let mut spec = PrintfSpec {
            alt_form: false,
            zero_pad: false,
            left_align: false,
            plus_sign: false,
            space_sign: false,
            is_long: false,
            width: 0,
            precision: None,
        };

        while i < bytes.len() && matches!(bytes[i], b'#' | b'0' | b'-' | b'+' | b' ') {
            match bytes[i] {
                b'#' => spec.alt_form = true,
                b'0' => spec.zero_pad = true,
                b'-' => spec.left_align = true,
                b'+' => spec.plus_sign = true,
                b' ' => spec.space_sign = true,
                _ => unreachable!(),
            }
            i += 1;
        }
        if spec.left_align {
            spec.zero_pad = false;
        }

        spec.width = parse_capped_uint(bytes, &mut i);

        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            spec.precision = Some(parse_capped_uint(bytes, &mut i));
        }

        while i < bytes.len() && matches!(bytes[i], b'l' | b'z' | b'h') {
            if matches!(bytes[i], b'l' | b'z') {
                spec.is_long = true;
            }
            i += 1;
        }

        if i >= bytes.len() {
            out.push_str(&fmt_str[spec_start..]);
            break;
        }

        // Advance by full UTF-8 character width so multi-byte characters after '%' never panic.
        let ch = fmt_str[i..].chars().next().expect("i < bytes.len()");
        i += ch.len_utf8();
        let Some(arg) = args.get(arg_idx) else {
            out.push_str(&fmt_str[spec_start..i]);
            continue;
        };

        if ch.is_ascii() && format_specifier(&mut out, ch as u8, arg, spec) {
            arg_idx += 1;
        } else {
            out.push_str(&fmt_str[spec_start..i]);
        }
    }

    out
}

fn pad_field(out: &mut String, prefix: &str, body: &str, spec: PrintfSpec) {
    let content_len = prefix.len() + body.len();
    if spec.width <= content_len {
        out.push_str(prefix);
        out.push_str(body);
        return;
    }
    let pad = spec.width - content_len;
    if spec.left_align {
        out.push_str(prefix);
        out.push_str(body);
        for _ in 0..pad {
            out.push(' ');
        }
    } else if spec.zero_pad {
        out.push_str(prefix);
        for _ in 0..pad {
            out.push('0');
        }
        out.push_str(body);
    } else {
        for _ in 0..pad {
            out.push(' ');
        }
        out.push_str(prefix);
        out.push_str(body);
    }
}

fn format_specifier(out: &mut String, conv: u8, arg: &DiagArg, spec: PrintfSpec) -> bool {
    match conv {
        b's' => {
            let full = arg.fmt_fallback();
            let text = match spec.precision {
                Some(max_bytes) if full.len() > max_bytes => {
                    let mut cut = max_bytes;
                    while cut > 0 && !full.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    &full[..cut]
                }
                _ => full.as_str(),
            };
            pad_field(out, "", text, PrintfSpec { zero_pad: false, ..spec });
            true
        }
        b'c' => {
            let ch = arg
                .as_i64()
                .and_then(|v| u8::try_from(v).ok())
                .map(|b| (b as char).to_string())
                .unwrap_or_else(|| arg.fmt_fallback());
            pad_field(out, "", &ch, PrintfSpec { zero_pad: false, ..spec });
            true
        }
        b'd' | b'i' => {
            if let Some(v) = arg.as_i64() {
                let (sign, mag) = if v < 0 {
                    ("-", v.unsigned_abs().to_string())
                } else if spec.plus_sign {
                    ("+", v.to_string())
                } else if spec.space_sign {
                    (" ", v.to_string())
                } else {
                    ("", v.to_string())
                };
                pad_field(out, sign, &mag, spec);
            } else {
                out.push_str(&arg.fmt_fallback());
            }
            true
        }
        b'u' => {
            if let Some(v) = arg.as_u64_for_printf(spec.is_long) {
                pad_field(out, "", &v.to_string(), spec);
            } else {
                out.push_str(&arg.fmt_fallback());
            }
            true
        }
        b'o' => {
            if let Some(v) = arg.as_u64_for_printf(spec.is_long) {
                let digits = format!("{v:o}");
                let prefix = if spec.alt_form && v != 0 { "0" } else { "" };
                pad_field(out, prefix, &digits, spec);
            } else {
                out.push_str(&arg.fmt_fallback());
            }
            true
        }
        b'x' | b'X' => {
            if let Some(v) = arg.as_u64_for_printf(spec.is_long) {
                let upper = conv == b'X';
                let digits = if upper {
                    format!("{v:X}")
                } else {
                    format!("{v:x}")
                };
                let prefix = if spec.alt_form && v != 0 {
                    if upper { "0X" } else { "0x" }
                } else {
                    ""
                };
                pad_field(out, prefix, &digits, spec);
            } else {
                out.push_str(&arg.fmt_fallback());
            }
            true
        }
        b'f' | b'g' | b'e' => {
            if let Some(v) = arg.as_f64() {
                let prec = spec.precision.unwrap_or(6);
                let rendered = if conv == b'e' {
                    format!("{v:.prec$e}")
                } else if conv == b'f' || spec.precision.is_some() {
                    format!("{v:.prec$}")
                } else {
                    format!("{v}")
                };
                pad_field(out, "", &rendered, spec);
            } else {
                out.push_str(&arg.fmt_fallback());
            }
            true
        }
        _ => false,
    }
}

/// Unified error type for `libtiff-rs`.
#[non_exhaustive]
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
        module: Cow<'static, str>,
        fmt: &'static str,
    },
    /// Checked arithmetic overflow.
    IntegerOverflow {
        module: Cow<'static, str>,
        named: bool,
    },
    /// Memory allocation failure.
    OutOfMemory {
        module: Cow<'static, str>,
        requested: usize,
    },
    /// Allocation rejected by [`crate::alloc::OpenOptions`] memory limits.
    AllocationLimitExceeded {
        module: Cow<'static, str>,
        requested: usize,
        current: usize,
        limit: usize,
        cumulated: bool,
    },
    /// Classic 32-bit TIFF 4 GiB offset limit exceeded.
    MaxFileSizeExceeded { module: Cow<'static, str> },
    /// Encountered an unknown TIFF field tag.
    UnknownTag {
        module: Cow<'static, str>,
        tag: u32,
    },
    /// Malformed or out-of-bounds IFD structure.
    InvalidIfd(String),
    /// Detected cyclic IFD chain.
    IfdLoop { dir_index: u32, offset: u64 },
    /// Required TIFF tag is missing.
    MissingTag { tag: u32, name: Cow<'static, str> },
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
    pub fn integer_overflow(module: impl Into<Cow<'static, str>>) -> Self {
        Self::IntegerOverflow {
            module: module.into(),
            named: true,
        }
    }

    /// Creates an [`Self::IntegerOverflow`] emitting `"Integer overflow"`.
    pub fn integer_overflow_unnamed(module: impl Into<Cow<'static, str>>) -> Self {
        Self::IntegerOverflow {
            module: module.into(),
            named: false,
        }
    }

    /// Creates an [`Self::InvalidArgument`] with an upstream format template taking `module`.
    pub fn invalid_argument(module: impl Into<Cow<'static, str>>, fmt: &'static str) -> Self {
        Self::InvalidArgument {
            module: module.into(),
            fmt,
        }
    }

    /// Creates an [`Self::OutOfMemory`] error.
    pub fn out_of_memory(module: impl Into<Cow<'static, str>>, requested: usize) -> Self {
        Self::OutOfMemory {
            module: module.into(),
            requested,
        }
    }

    /// Creates an [`Self::AllocationLimitExceeded`] error for the single-allocation limit.
    pub fn single_alloc_limit(
        module: impl Into<Cow<'static, str>>,
        requested: usize,
        limit: usize,
    ) -> Self {
        Self::AllocationLimitExceeded {
            module: module.into(),
            requested,
            current: 0,
            limit,
            cumulated: false,
        }
    }

    /// Creates an [`Self::AllocationLimitExceeded`] error for the cumulated allocation limit.
    ///
    /// Note: Argument order matches upstream LibTIFF (`current`, `requested`, `limit`) so
    /// `"Cumulated memory allocation of %lu + %lu bytes is beyond the %lu..."` matches 4.7.2.
    pub fn cumulated_alloc_limit(
        module: impl Into<Cow<'static, str>>,
        current: usize,
        requested: usize,
        limit: usize,
    ) -> Self {
        Self::AllocationLimitExceeded {
            module: module.into(),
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
                Diagnostic::error("TIFFRead", "%s", vec![DiagArg::Str(message.clone())])
            }
            Self::InvalidHeader(msg) => {
                Diagnostic::error("TIFFOpen", "%s", vec![DiagArg::Str(msg.clone())])
            }
            Self::InvalidArgument { module, fmt } => Diagnostic::error(
                module.clone(),
                fmt,
                vec![DiagArg::Str(module.as_ref().to_owned())],
            ),
            Self::IntegerOverflow { module, named } => {
                if *named {
                    Diagnostic::error(
                        module.clone(),
                        FMT_INTEGER_OVERFLOW_IN,
                        vec![DiagArg::Str(module.as_ref().to_owned())],
                    )
                } else {
                    Diagnostic::error(module.clone(), FMT_INTEGER_OVERFLOW, Vec::new())
                }
            }
            Self::OutOfMemory { module, requested } => Diagnostic::error(
                module.clone(),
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
                        module.clone(),
                        FMT_ALLOC_CUMULATED_LIMIT,
                        vec![
                            DiagArg::U64(*current as u64),
                            DiagArg::U64(*requested as u64),
                            DiagArg::U64(*limit as u64),
                        ],
                    )
                } else {
                    Diagnostic::error(
                        module.clone(),
                        FMT_ALLOC_SINGLE_LIMIT,
                        vec![DiagArg::U64(*requested as u64), DiagArg::U64(*limit as u64)],
                    )
                }
            }
            Self::MaxFileSizeExceeded { module } => {
                Diagnostic::error(module.clone(), FMT_MAX_FILE_SIZE_EXCEEDED, Vec::new())
            }
            Self::UnknownTag { module, tag } => Diagnostic::warning(
                module.clone(),
                FMT_UNKNOWN_FIELD,
                vec![DiagArg::U32(*tag), DiagArg::U32(*tag)],
            ),
            Self::InvalidIfd(msg) => {
                Diagnostic::error("TIFFReadDirectory", "%s", vec![DiagArg::Str(msg.clone())])
            }
            Self::IfdLoop { dir_index, offset } => Diagnostic::warning(
                "_TIFFCheckDirNumberAndOffset",
                FMT_IFD_LOOP,
                vec![
                    DiagArg::I32(*dir_index as i32),
                    DiagArg::U32(*dir_index),
                    DiagArg::U64(*offset),
                    DiagArg::U64(*offset),
                ],
            ),
            Self::MissingTag { name, .. } => Diagnostic::error(
                "TIFFReadDirectory",
                FMT_MISSING_TAG,
                vec![DiagArg::Str(name.as_ref().to_owned())],
            ),
            Self::InvalidTagValue { tag, message } => Diagnostic::error(
                "TIFFSetField",
                "Invalid value for tag %u: %s",
                vec![DiagArg::U32(*tag), DiagArg::Str(message.clone())],
            ),
            Self::Unsupported(msg) => {
                Diagnostic::error("TIFFClientOpen", "%s", vec![DiagArg::Str(msg.clone())])
            }
            Self::Codec { scheme, message } => Diagnostic::error(
                "TIFFReadEncodedStrip",
                "Codec %u error: %s",
                vec![
                    DiagArg::U32(u32::from(*scheme)),
                    DiagArg::Str(message.clone()),
                ],
            ),
            Self::CompressionBomb { decoded, limit } => Diagnostic::error(
                "TIFFReadEncodedStrip",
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
