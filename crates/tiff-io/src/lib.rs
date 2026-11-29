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

#![forbid(unsafe_code)]

//! TIFF I/O streams, headers, IFD parsing/writing, geometry, and extensible tag registry.

pub mod codec_hooks;
pub mod directory;
pub mod field;
pub mod geometry;
pub mod header;
pub mod ifd;
pub mod stream;
pub mod tag_value;

#[cfg(test)]
pub(crate) static GLOBAL_EXTENDER_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod lib_tests;

pub use codec_hooks::{
    CodecDirSnapshot, CodecFactory, CodecFieldVal, CodecHooks, CodecInfo, CodecIoContext,
    NoopCodecFactory, NoopCodecHooks, NoopCodecIoContext, NotConfiguredCodecHooks,
};
pub use directory::{
    DirKind, DocIdentity, DocTagExtender, SubIfdWriteState, TiffDirectory, TiffDocument,
    TIFF_NON_EXISTENT_DIR_NUMBER,
};
pub use field::{
    codec_fields_for_scheme, core_tiff_fields, exif_fields, format_directory_fields,
    geotiff_and_gdal_fields, geotiff_gdal_fields, get_tag_extender, gps_fields,
    invoke_tag_extender, print_directory_tags, set_tag_extender, standard_fields, FieldCount,
    FieldDescriptor, FieldInfo, FieldRegistry, SetGetFieldType, TagExtender, TiffSetGetFieldType,
    FIELD_IGNORE,
};
pub use geometry::{ChoppedStripLayout, ImageGeometry};
pub use header::{Endian, TiffFormat, TiffHeader};
pub use ifd::{
    CycleTracker, DeferredStrilePatch, OnDiskSlot, ParsedIfd, RawIfdEntry, StrileArrayLocation,
    WrittenIfd, CLASSIC_MAX_END, CLASSIC_MAX_OFFSET, TIFF_MAX_DIR_COUNT, TIFF_MAX_IFD_ENTRIES,
};
pub use stream::{
    ClientCallbackIo, ClientIoOps, ClosureClientIo, DiagnosticHandler, FdIo, FileIo,
    FnDiagnosticHandler, MemoryIo, ModeEndianOverride, ModeFillOrder, ModeFormatOverride,
    NoopDiagnosticHandler, OpenAccess, OpenMode, SeekOrigin, TiffIo, VecDiagnosticHandler,
};
pub use tag_value::TagValue;

/// Smoke check confirming linkage with `tiff-core`.
pub fn io_version() -> &'static str {
    tiff_core::core_version()
}
