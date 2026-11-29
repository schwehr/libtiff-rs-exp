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

use super::*;
use tiff_core::tags::{TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH};

#[test]
fn test_io_version_and_public_reexports() {
    assert_eq!(io_version(), "4.7.2");
    assert_eq!(TIFF_MAX_DIR_COUNT, 1_048_576);
    assert_eq!(TIFF_MAX_IFD_ENTRIES, 4096);
    assert_eq!(CLASSIC_MAX_OFFSET, u64::from(u32::MAX));
    assert_eq!(CLASSIC_MAX_END, 1_u64 << 32);
    assert_eq!(TIFF_NON_EXISTENT_DIR_NUMBER, u32::MAX);

    let _: fn(&mut FieldRegistry, &DocIdentity) -> tiff_core::error::TiffResult<()> =
        |_, _| Ok(());
    let slot = OnDiskSlot {
        entry_offset: 10,
        data_offset: 0,
        byte_len: 4,
        data_type: tiff_core::tags::TiffDataType::Long,
        is_inline: true,
    };
    assert!(slot.is_inline);
    let _custom = DirKind::Custom;
    let _extender: Option<DocTagExtender> = None;

    let io = Box::new(MemoryIo::new("lib_smoke"));
    let mut doc = TiffDocument::open(io, "w").unwrap();
    assert_eq!(doc.dir_kind(), DirKind::Main(TIFF_NON_EXISTENT_DIR_NUMBER));
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]))
        .unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8]))
        .unwrap();
    assert_eq!(doc.geometry().unwrap().width, 8);
    doc.write_directory().unwrap();
    assert_eq!(doc.number_of_directories().unwrap(), 1);
    assert_eq!(doc.dir_kind(), DirKind::Main(0));
}
