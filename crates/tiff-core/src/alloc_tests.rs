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
use crate::error::{FMT_ALLOC_FAILED_ELEMENTS, FMT_INVALID_MUL_SSIZE};

#[test]
fn test_open_options_builders_and_ssize_limits() {
    let mut opts = OpenOptions::new()
        .with_max_single_mem_alloc(1024)
        .with_max_cumulated_mem_alloc(4096)
        .with_warn_about_unknown_tags(true);
    assert_eq!(opts.max_single_mem_alloc, 1024);
    assert_eq!(opts.max_cumulated_mem_alloc, 4096);
    assert!(opts.warn_about_unknown_tags);
    assert_eq!(opts.clone(), opts);
    assert!(!format!("{opts:?}").is_empty());

    opts.set_max_single_mem_alloc_ssize(-10);
    assert_eq!(opts.max_single_mem_alloc, 0);
    opts.set_max_single_mem_alloc_ssize(0);
    assert_eq!(opts.max_single_mem_alloc, 0);
    opts.set_max_single_mem_alloc_ssize(2048);
    assert_eq!(opts.max_single_mem_alloc, 2048);

    opts.set_max_cumulated_mem_alloc_ssize(0);
    assert_eq!(opts.max_cumulated_mem_alloc, 0);
    opts.set_max_cumulated_mem_alloc_ssize(-1);
    assert_eq!(opts.max_cumulated_mem_alloc, 0);
    opts.set_max_cumulated_mem_alloc_ssize(8192);
    assert_eq!(opts.max_cumulated_mem_alloc, 8192);
}

#[test]
fn test_try_reserve_vec_bounds_and_oom() {
    let mut v: Vec<u32> = Vec::new();
    assert_eq!(try_reserve_vec(&mut v, 0, "trv"), Ok(()));
    assert_eq!(try_reserve_vec(&mut v, 16, "trv"), Ok(()));
    assert!(v.capacity() >= 16);

    assert_eq!(
        try_reserve_vec(&mut v, usize::MAX, "trv"),
        Err(TiffError::integer_overflow("trv"))
    );
    assert_eq!(
        try_reserve_vec(&mut v, (TIFF_TMSIZE_T_MAX / 4) + 1, "trv"),
        Err(TiffError::integer_overflow("trv"))
    );

    let mut bytes_vec: Vec<u8> = Vec::new();
    assert_eq!(
        try_reserve_vec(&mut bytes_vec, TIFF_TMSIZE_T_MAX + 1, "trv"),
        Err(TiffError::integer_overflow("trv"))
    );
    assert_eq!(
        try_reserve_vec(&mut bytes_vec, TIFF_TMSIZE_T_MAX, "trv"),
        Err(TiffError::out_of_memory("trv", TIFF_TMSIZE_T_MAX))
    );

    let e = alloc_failed_elements_error("TIFFReadDirectory", "strip offsets", 100, 8);
    assert_eq!(e.to_diagnostic().fmt, FMT_ALLOC_FAILED_ELEMENTS);
    assert_eq!(
        e.to_string(),
        "TIFFReadDirectory: Failed to allocate memory for strip offsets (100 elements of 8 bytes each)"
    );
}

#[test]
fn test_alloc_tracker_single_cumulated_and_free() {
    let opts = OpenOptions::new()
        .with_max_single_mem_alloc(100)
        .with_max_cumulated_mem_alloc(150);
    let mut tracker = AllocTracker::new(&opts);
    assert_eq!(tracker.max_single(), 100);
    assert_eq!(tracker.max_cumulated(), 150);
    assert_eq!(tracker.current_cumulated(), 0);
    assert_eq!(tracker.peak_cumulated(), 0);
    assert_eq!(tracker.clone(), tracker);
    assert!(!format!("{tracker:?}").is_empty());

    assert_eq!(
        tracker.record_alloc(0, "al"),
        Err(TiffError::invalid_argument("al", FMT_INVALID_ALLOC_SIZE))
    );
    assert_eq!(
        tracker.record_alloc(-5, "al"),
        Err(TiffError::invalid_argument("al", FMT_INVALID_ALLOC_SIZE))
    );
    assert_eq!(
        tracker.record_alloc(101, "al"),
        Err(TiffError::single_alloc_limit("al", 101, 100))
    );
    assert_eq!(tracker.current_cumulated(), 0);

    assert_eq!(tracker.record_alloc(80, "al"), Ok(80));
    assert_eq!(tracker.current_cumulated(), 80);
    assert_eq!(tracker.peak_cumulated(), 80);

    assert_eq!(
        tracker.record_alloc(71, "al"),
        Err(TiffError::cumulated_alloc_limit("al", 80, 71, 150))
    );
    assert_eq!(tracker.current_cumulated(), 80);

    // Overflow in checked_add inside check_limit
    assert_eq!(
        tracker.check_limit(TIFF_TMSIZE_T_MAX, "al"),
        Err(TiffError::single_alloc_limit("al", TIFF_TMSIZE_T_MAX, 100))
    );
    let mut cum_only = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(usize::MAX));
    assert_eq!(cum_only.record_alloc(100, "co"), Ok(100));
    assert_eq!(
        cum_only.check_limit(TIFF_TMSIZE_T_MAX, "co"),
        Ok(())
    );
    let mut cum_wrap = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(usize::MAX - 10));
    assert_eq!(cum_wrap.record_alloc(isize::MAX, "cw"), Ok(TIFF_TMSIZE_T_MAX));
    assert_eq!(
        cum_wrap.check_limit(TIFF_TMSIZE_T_MAX, "cw"),
        Err(TiffError::cumulated_alloc_limit(
            "cw",
            TIFF_TMSIZE_T_MAX,
            TIFF_TMSIZE_T_MAX,
            usize::MAX - 10
        ))
    );

    assert_eq!(tracker.record_alloc(70, "al"), Ok(70));
    assert_eq!(tracker.current_cumulated(), 150);
    assert_eq!(tracker.peak_cumulated(), 150);

    tracker.record_free(80);
    assert_eq!(tracker.current_cumulated(), 70);
    tracker.record_free(1000); // saturating underflow guard
    assert_eq!(tracker.current_cumulated(), 0);
    assert_eq!(tracker.peak_cumulated(), 150);

    assert_eq!(tracker.record_alloc_array(8, 10, "al"), Ok(80));
    assert_eq!(tracker.current_cumulated(), 80);
    assert_eq!(
        tracker.record_alloc_array(0, 10, "al"),
        Err(TiffError::invalid_argument("al", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(
        tracker.record_alloc_array(isize::MAX, 2, "al"),
        Err(TiffError::integer_overflow("al"))
    );

    // Single-only limit mode
    let mut single_only = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(32));
    assert_eq!(single_only.record_alloc(32, "so"), Ok(32));
    assert_eq!(single_only.record_alloc(32, "so"), Ok(32));
    assert_eq!(
        single_only.record_alloc(33, "so"),
        Err(TiffError::single_alloc_limit("so", 33, 32))
    );
}

#[test]
fn test_alloc_tracker_realloc_and_limits() {
    let opts = OpenOptions::new()
        .with_max_single_mem_alloc(100)
        .with_max_cumulated_mem_alloc(120);
    let mut tracker = AllocTracker::new(&opts);

    assert_eq!(tracker.record_alloc(60, "ra"), Ok(60));
    assert_eq!(tracker.record_alloc(40, "ra"), Ok(40));
    assert_eq!(tracker.current_cumulated(), 100);

    assert_eq!(
        tracker.record_realloc(60, 0, "ra"),
        Err(TiffError::invalid_argument("ra", FMT_INVALID_ALLOC_SIZE))
    );
    assert_eq!(
        tracker.record_realloc(60, -1, "ra"),
        Err(TiffError::invalid_argument("ra", FMT_INVALID_ALLOC_SIZE))
    );
    assert_eq!(
        tracker.record_realloc(60, 101, "ra"),
        Err(TiffError::single_alloc_limit("ra", 101, 100))
    );
    // Reject cumulated limit when growing (base 40 + 81 = 121 > 120; delta = 21)
    assert_eq!(
        tracker.record_realloc(60, 81, "ra"),
        Err(TiffError::cumulated_alloc_limit("ra", 100, 21, 120))
    );
    // Same-size realloc succeeds without changing current
    assert_eq!(tracker.record_realloc(60, 60, "ra"), Ok(60));
    assert_eq!(tracker.current_cumulated(), 100);

    // Growing within limit updates peak and current
    assert_eq!(tracker.record_realloc(60, 80, "ra"), Ok(80));
    assert_eq!(tracker.current_cumulated(), 120);
    assert_eq!(tracker.peak_cumulated(), 120);

    // Shrinking succeeds and reduces current while preserving peak
    assert_eq!(tracker.record_realloc(80, 20, "ra"), Ok(20));
    assert_eq!(tracker.current_cumulated(), 60);

    // Regression (BUG-019): shrinking/growing from untracked old_bytes > current must STILL check max_cumulated!
    let mut shrink_bypass = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(100));
    assert_eq!(shrink_bypass.record_alloc(50, "sb"), Ok(50));
    assert_eq!(
        shrink_bypass.record_realloc(200, 150, "sb"),
        Err(TiffError::cumulated_alloc_limit("sb", 0, 150, 100))
    );
    assert_eq!(
        shrink_bypass.record_realloc(200, 250, "sb"),
        Err(TiffError::cumulated_alloc_limit("sb", 0, 250, 100))
    );
    assert_eq!(shrink_bypass.current_cumulated(), 50);

    // Unlimited realloc, alloc & try_reserve_vec overflow checks
    let mut unlim = AllocTracker::default();
    assert_eq!(unlim.record_alloc(isize::MAX, "ul"), Ok(TIFF_TMSIZE_T_MAX));
    assert_eq!(unlim.record_alloc(isize::MAX, "ul"), Ok(TIFF_TMSIZE_T_MAX));
    assert_eq!(
        unlim.record_alloc(2, "ul"),
        Err(TiffError::integer_overflow("ul"))
    );
    assert_eq!(
        unlim.record_realloc(0, isize::MAX, "ul"),
        Err(TiffError::integer_overflow("ul"))
    );
    let mut ovf_vec: Vec<u8> = Vec::new();
    assert_eq!(
        unlim.try_reserve_vec(&mut ovf_vec, 2, "ul"),
        Err(TiffError::integer_overflow("ul"))
    );
    assert_eq!(
        unlim.realloc_bytes(&mut ovf_vec, 0, isize::MAX, "ul"),
        Err(TiffError::integer_overflow("ul"))
    );
    let mut cum_lim_ovf =
        AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(usize::MAX));
    assert_eq!(
        cum_lim_ovf.record_alloc(isize::MAX, "cl"),
        Ok(TIFF_TMSIZE_T_MAX)
    );
    assert_eq!(
        cum_lim_ovf.record_alloc(isize::MAX, "cl"),
        Ok(TIFF_TMSIZE_T_MAX)
    );
    assert_eq!(
        cum_lim_ovf.try_reserve_vec(&mut ovf_vec, 10, "cl"),
        Err(TiffError::cumulated_alloc_limit(
            "cl",
            TIFF_TMSIZE_T_MAX * 2,
            10,
            usize::MAX
        ))
    );
}

#[test]
fn test_alloc_tracker_vec_and_byte_buffers() {
    let opts = OpenOptions::new()
        .with_max_single_mem_alloc(64)
        .with_max_cumulated_mem_alloc(96);
    let mut tracker = AllocTracker::new(&opts);

    // Non-empty Vec + spare capacity + single-limit bypass regression (BUG-019)
    let mut u16_buf: Vec<u16> = Vec::new();
    assert_eq!(tracker.try_reserve_vec(&mut u16_buf, 16, "tv"), Ok(32));
    assert_eq!(tracker.current_cumulated(), 32);
    u16_buf.resize(8, 7);
    // Remaining spare capacity is >= 8 elements -> delta must be 0!
    assert_eq!(tracker.try_reserve_vec(&mut u16_buf, 8, "tv"), Ok(0));
    assert_eq!(tracker.current_cumulated(), 32);
    // Growing beyond max_single (total needed 40 u16 = 80 bytes > 64) must fail!
    assert_eq!(
        tracker.try_reserve_vec(&mut u16_buf, 32, "tv"),
        Err(TiffError::single_alloc_limit("tv", 80, 64))
    );
    assert_eq!(
        tracker.try_reserve_vec(&mut u16_buf, usize::MAX, "tv"),
        Err(TiffError::integer_overflow("tv"))
    );

    // ZST Vec has 0 byte delta
    let mut zst_buf: Vec<()> = Vec::new();
    assert_eq!(tracker.try_reserve_vec(&mut zst_buf, 100, "zst"), Ok(0));

    // Cumulated limit hit on delta
    assert_eq!(
        tracker.try_reserve_vec(&mut u16_buf, 20, "tv"),
        Ok(24) // 28 total elems (56 bytes) - 16 existing cap (32 bytes) = +24
    );
    assert_eq!(tracker.current_cumulated(), 56);

    assert_eq!(
        tracker.alloc_bytes(0, "ab"),
        Err(TiffError::invalid_argument("ab", FMT_INVALID_ALLOC_SIZE))
    );
    assert_eq!(
        tracker.alloc_array_bytes(0, 8, "aab"),
        Err(TiffError::invalid_argument("aab", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(
        tracker.alloc_bytes(65, "ab"),
        Err(TiffError::single_alloc_limit("ab", 65, 64))
    );

    let mut tracked = tracker.alloc_tracked_capacity(16, "tc").unwrap();
    assert_eq!(tracked.tracked_bytes(), 16);
    assert_eq!(tracked.as_slice().len(), 0);
    tracked.as_mut_slice();
    assert_eq!(tracker.current_cumulated(), 72);
    let (raw_v, raw_sz) = tracked.into_raw_parts();
    assert_eq!(raw_sz, 16);
    assert!(raw_v.capacity() >= 16);
    tracker.record_free(raw_sz);
    assert_eq!(tracker.current_cumulated(), 56);

    let tracked2 = tracker.alloc_tracked_capacity(16, "tc").unwrap();
    tracker.free_tracked(tracked2);
    assert_eq!(tracker.current_cumulated(), 56);

    let mut buf = tracker.alloc_bytes(16, "ab").unwrap();
    assert_eq!(buf.len(), 16);
    assert!(buf.iter().all(|&b| b == 0));
    assert_eq!(tracker.current_cumulated(), 72);

    // Reallocate buf within single limit -> +16
    assert_eq!(tracker.realloc_bytes(&mut buf, 16, 32, "rb"), Ok(32));
    assert_eq!(tracker.current_cumulated(), 88);
    // Reallocate shrink within existing capacity -> -24
    assert_eq!(tracker.realloc_bytes(&mut buf, 32, 8, "rb"), Ok(8));
    assert_eq!(tracker.current_cumulated(), 64);
    // Reject single limit & cumulated limit on realloc_bytes
    assert_eq!(
        tracker.realloc_bytes(&mut buf, 8, 65, "rb"),
        Err(TiffError::single_alloc_limit("rb", 65, 64))
    );
    assert_eq!(
        tracker.realloc_bytes(&mut buf, 8, 41, "rb"),
        Err(TiffError::cumulated_alloc_limit("rb", 64, 33, 96))
    );

    let arr = tracker.alloc_array_bytes(4, 8, "aab").unwrap();
    assert_eq!(arr.len(), 32);
    assert_eq!(tracker.current_cumulated(), 96);

    assert_eq!(
        tracker.alloc_bytes(1, "ab"),
        Err(TiffError::cumulated_alloc_limit("ab", 96, 1, 96))
    );

    tracker.free_vec_bytes(buf);
    tracker.free_vec_bytes(arr);
    tracker.record_free(56);
    assert_eq!(tracker.current_cumulated(), 0);

    // Unlimited tracker OOM paths for all helpers (same element type u8 and tracked capacity).
    let mut unlimited = AllocTracker::default();
    assert_eq!(
        unlimited.check_limit(TIFF_TMSIZE_T_MAX + 1, "ul"),
        Err(TiffError::integer_overflow("ul"))
    );
    assert_eq!(
        unlimited.alloc_bytes(isize::MAX, "ul"),
        Err(TiffError::out_of_memory("ul", TIFF_TMSIZE_T_MAX))
    );
    assert_eq!(
        unlimited.alloc_tracked_capacity(isize::MAX, "ul"),
        Err(TiffError::out_of_memory("ul", TIFF_TMSIZE_T_MAX))
    );
    let mut oom_vec: Vec<u8> = Vec::new();
    assert_eq!(
        unlimited.try_reserve_vec(&mut oom_vec, TIFF_TMSIZE_T_MAX, "ul"),
        Err(TiffError::out_of_memory("ul", TIFF_TMSIZE_T_MAX))
    );
    assert_eq!(
        unlimited.realloc_bytes(&mut oom_vec, 0, isize::MAX, "ul"),
        Err(TiffError::out_of_memory("ul", TIFF_TMSIZE_T_MAX))
    );
    // Also hit `try_reserve_vec` cumulated-limit check directly on a 16-byte tracker.
    let mut tight = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(16));
    let mut tight_v: Vec<u16> = Vec::new();
    assert_eq!(
        tight.try_reserve_vec(&mut tight_v, 9, "tv"),
        Err(TiffError::cumulated_alloc_limit("tv", 0, 18, 16))
    );
}
