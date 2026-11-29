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
use crate::error::FMT_INVALID_MUL_SSIZE;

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

    // usize::MAX * 4 overflows usize
    assert_eq!(
        try_reserve_vec(&mut v, usize::MAX, "trv"),
        Err(TiffError::integer_overflow("trv"))
    );

    // Fits in usize (on 64-bit) but exceeds TIFF_TMSIZE_T_MAX (isize::MAX)
    assert_eq!(
        try_reserve_vec(&mut v, (TIFF_TMSIZE_T_MAX / 4) + 1, "trv"),
        Err(TiffError::integer_overflow("trv"))
    );

    // Exactly TIFF_TMSIZE_T_MAX bytes of u8: passes arithmetic checks, hits allocator OOM.
    let mut bytes_vec: Vec<u8> = Vec::new();
    assert_eq!(
        try_reserve_vec(&mut bytes_vec, TIFF_TMSIZE_T_MAX + 1, "trv"),
        Err(TiffError::integer_overflow("trv"))
    );
    assert_eq!(
        try_reserve_vec(&mut bytes_vec, TIFF_TMSIZE_T_MAX, "trv"),
        Err(TiffError::out_of_memory("trv", TIFF_TMSIZE_T_MAX))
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

    // Reject <= 0
    assert_eq!(
        tracker.record_alloc(0, "al"),
        Err(TiffError::invalid_argument("al", FMT_INVALID_ALLOC_SIZE))
    );
    assert_eq!(
        tracker.record_alloc(-5, "al"),
        Err(TiffError::invalid_argument("al", FMT_INVALID_ALLOC_SIZE))
    );

    // Single limit exceeded
    assert_eq!(
        tracker.record_alloc(101, "al"),
        Err(TiffError::single_alloc_limit("al", 101, 100))
    );
    assert_eq!(tracker.current_cumulated(), 0);

    // Cumulated tracking across multiple allocations and frees
    assert_eq!(tracker.record_alloc(80, "al"), Ok(80));
    assert_eq!(tracker.current_cumulated(), 80);
    assert_eq!(tracker.peak_cumulated(), 80);

    assert_eq!(
        tracker.record_alloc(71, "al"),
        Err(TiffError::cumulated_alloc_limit("al", 71, 80, 150))
    );
    assert_eq!(tracker.current_cumulated(), 80);

    assert_eq!(tracker.record_alloc(70, "al"), Ok(70));
    assert_eq!(tracker.current_cumulated(), 150);
    assert_eq!(tracker.peak_cumulated(), 150);

    tracker.record_free(80);
    assert_eq!(tracker.current_cumulated(), 70);
    assert_eq!(tracker.peak_cumulated(), 150);

    assert_eq!(tracker.record_alloc_array(8, 10, "al"), Ok(80));
    assert_eq!(tracker.current_cumulated(), 150);
    assert_eq!(
        tracker.record_alloc_array(0, 10, "al"),
        Err(TiffError::invalid_argument("al", FMT_INVALID_MUL_SSIZE))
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

    // Reject <= 0
    assert_eq!(
        tracker.record_realloc(60, 0, "ra"),
        Err(TiffError::invalid_argument("ra", FMT_INVALID_ALLOC_SIZE))
    );
    // Reject single limit
    assert_eq!(
        tracker.record_realloc(60, 101, "ra"),
        Err(TiffError::single_alloc_limit("ra", 101, 100))
    );
    // Reject cumulated limit when growing (base 40 + 81 = 121 > 120)
    assert_eq!(
        tracker.record_realloc(60, 81, "ra"),
        Err(TiffError::cumulated_alloc_limit("ra", 81, 100, 120))
    );
    // Growing within limit updates peak and current
    assert_eq!(tracker.record_realloc(60, 80, "ra"), Ok(80));
    assert_eq!(tracker.current_cumulated(), 120);
    assert_eq!(tracker.peak_cumulated(), 120);

    // Shrinking succeeds and reduces current while preserving peak
    assert_eq!(tracker.record_realloc(80, 20, "ra"), Ok(20));
    assert_eq!(tracker.current_cumulated(), 60);
    assert_eq!(tracker.peak_cumulated(), 120);
}

#[test]
fn test_alloc_tracker_vec_and_byte_buffers() {
    let opts = OpenOptions::new()
        .with_max_single_mem_alloc(64)
        .with_max_cumulated_mem_alloc(96);
    let mut tracker = AllocTracker::new(&opts);

    let mut u16_buf: Vec<u16> = Vec::new();
    assert_eq!(tracker.try_reserve_vec(&mut u16_buf, 16, "tv"), Ok(32));
    assert_eq!(tracker.current_cumulated(), 32);
    assert_eq!(
        tracker.try_reserve_vec(&mut u16_buf, usize::MAX, "tv"),
        Err(TiffError::integer_overflow("tv"))
    );
    assert_eq!(
        tracker.try_reserve_vec(&mut u16_buf, 33, "tv"),
        Err(TiffError::single_alloc_limit("tv", 66, 64))
    );

    assert_eq!(
        tracker.alloc_bytes(0, "ab"),
        Err(TiffError::invalid_argument("ab", FMT_INVALID_ALLOC_SIZE))
    );
    assert_eq!(
        tracker.alloc_array_bytes(0, 8, "aab"),
        Err(TiffError::invalid_argument("aab", FMT_INVALID_MUL_SSIZE))
    );

    let buf = tracker.alloc_bytes(32, "ab").unwrap();
    assert_eq!(buf.len(), 32);
    assert!(buf.iter().all(|&b| b == 0));
    assert_eq!(tracker.current_cumulated(), 64);

    let arr = tracker.alloc_array_bytes(4, 8, "aab").unwrap();
    assert_eq!(arr.len(), 32);
    assert_eq!(tracker.current_cumulated(), 96);

    assert_eq!(
        tracker.alloc_bytes(1, "ab"),
        Err(TiffError::cumulated_alloc_limit("ab", 1, 96, 96))
    );

    tracker.free_vec_bytes(buf);
    tracker.free_vec_bytes(arr);
    tracker.record_free(32);
    assert_eq!(tracker.current_cumulated(), 0);

    // Unlimited tracker still rejects > TIFF_TMSIZE_T_MAX and OOMs cleanly.
    let mut unlimited = AllocTracker::default();
    assert_eq!(
        unlimited.check_limit(TIFF_TMSIZE_T_MAX + 1, "ul"),
        Err(TiffError::integer_overflow("ul"))
    );
    assert_eq!(
        unlimited.alloc_bytes(isize::MAX, "ul"),
        Err(TiffError::out_of_memory("ul", TIFF_TMSIZE_T_MAX))
    );
    let mut oom_vec: Vec<u8> = Vec::new();
    assert_eq!(
        unlimited.try_reserve_vec(&mut oom_vec, TIFF_TMSIZE_T_MAX, "ul"),
        Err(TiffError::out_of_memory("ul", TIFF_TMSIZE_T_MAX))
    );
}
