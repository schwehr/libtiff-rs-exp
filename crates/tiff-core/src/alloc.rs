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

//! Open-time memory limits (`OpenOptions`), allocation tracking, and fallible `Vec` reservation.

use std::mem::size_of;

use crate::error::{DiagArg, Diagnostic, TiffError, TiffResult, FMT_ALLOC_FAILED_ELEMENTS};
use crate::math::{multiply_ssize, TIFF_TMSIZE_T_MAX};

#[cfg(test)]
#[path = "alloc_tests.rs"]
mod alloc_tests;

const FMT_INVALID_ALLOC_SIZE: &str = "Invalid allocation size in %s";

/// Options controlling memory limits and unknown-tag warnings when opening a TIFF stream.
///
/// Matches LibTIFF 4.7.2 `TIFFOpenOptions`: a limit of `0` denotes unlimited.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenOptions {
    /// Maximum single allocation size in bytes (`0` = unlimited).
    pub max_single_mem_alloc: usize,
    /// Maximum cumulated live allocation size in bytes (`0` = unlimited).
    pub max_cumulated_mem_alloc: usize,
    /// Emit warning diagnostics when encountering unknown tags.
    pub warn_about_unknown_tags: bool,
}

impl OpenOptions {
    /// Creates default [`OpenOptions`] (unlimited memory, unknown-tag warnings disabled).
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder setter for [`Self::max_single_mem_alloc`].
    pub fn with_max_single_mem_alloc(mut self, limit: usize) -> Self {
        self.max_single_mem_alloc = limit;
        self
    }

    /// Builder setter for [`Self::max_cumulated_mem_alloc`].
    pub fn with_max_cumulated_mem_alloc(mut self, limit: usize) -> Self {
        self.max_cumulated_mem_alloc = limit;
        self
    }

    /// Builder setter for [`Self::warn_about_unknown_tags`].
    pub fn with_warn_about_unknown_tags(mut self, warn: bool) -> Self {
        self.warn_about_unknown_tags = warn;
        self
    }

    /// Sets [`Self::max_single_mem_alloc`] from a C `tmsize_t` (`<= 0` means unlimited).
    pub fn set_max_single_mem_alloc_ssize(&mut self, limit: isize) {
        self.max_single_mem_alloc = if limit <= 0 { 0 } else { limit as usize };
    }

    /// Sets [`Self::max_cumulated_mem_alloc`] from a C `tmsize_t` (`<= 0` means unlimited).
    pub fn set_max_cumulated_mem_alloc_ssize(&mut self, limit: isize) {
        self.max_cumulated_mem_alloc = if limit <= 0 { 0 } else { limit as usize };
    }
}

#[cold]
fn overflow_err(module: &str) -> TiffError {
    TiffError::integer_overflow(module.to_owned())
}

fn checked_elem_bytes<T>(count: usize, module: &str) -> TiffResult<usize> {
    count
        .checked_mul(size_of::<T>())
        .filter(|&b| b <= TIFF_TMSIZE_T_MAX)
        .ok_or_else(|| overflow_err(module))
}

fn checked_byte_len(bytes: isize, module: &str) -> TiffResult<usize> {
    if bytes <= 0 {
        return Err(TiffError::invalid_argument(
            module.to_owned(),
            FMT_INVALID_ALLOC_SIZE,
        ));
    }
    Ok(bytes as usize)
}

/// Fallibly reserves capacity for `additional` elements in `vec` using `Vec::try_reserve_exact`.
///
/// Rejects element-count byte overflows beyond [`TIFF_TMSIZE_T_MAX`] and converts allocator
/// `TryReserveError` into [`TiffError::OutOfMemory`] without aborting the process.
pub fn try_reserve_vec<T>(vec: &mut Vec<T>, additional: usize, module: &str) -> TiffResult<()> {
    let bytes = checked_elem_bytes::<T>(additional, module)?;
    vec.try_reserve_exact(additional)
        .map_err(|_| TiffError::out_of_memory(module.to_owned(), bytes))
}

/// Constructs an upstream element-allocation failure diagnostic using [`FMT_ALLOC_FAILED_ELEMENTS`].
pub fn alloc_failed_elements_error(
    module: &str,
    what: &str,
    nmemb: isize,
    elem_size: isize,
) -> TiffError {
    TiffError::Diagnostic(Diagnostic::error(
        module.to_owned(),
        FMT_ALLOC_FAILED_ELEMENTS,
        vec![
            DiagArg::Str(what.to_owned()),
            DiagArg::I64(nmemb as i64),
            DiagArg::I64(elem_size as i64),
        ],
    ))
}

/// RAII-tracked byte buffer that automatically releases its tracked byte budget when freed
/// through [`AllocTracker::free_tracked`].
#[derive(Debug, PartialEq, Eq)]
pub struct TrackedBytes {
    buf: Vec<u8>,
    tracked: usize,
}

impl TrackedBytes {
    /// Returns an immutable slice of the allocated bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    /// Returns a mutable slice of the allocated bytes.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.buf
    }

    /// Returns the exact tracked byte budget held by this allocation.
    #[inline]
    pub fn tracked_bytes(&self) -> usize {
        self.tracked
    }

    /// Unwraps the inner `Vec<u8>`, returning `(buf, tracked_bytes)` for manual accounting.
    #[inline]
    pub fn into_raw_parts(self) -> (Vec<u8>, usize) {
        (self.buf, self.tracked)
    }
}

/// Per-handle allocation limit enforcer and live-byte tracker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AllocTracker {
    max_single: usize,
    max_cumulated: usize,
    current_cumulated: usize,
    peak_cumulated: usize,
}

impl AllocTracker {
    /// Creates an [`AllocTracker`] initialized from [`OpenOptions`].
    #[inline]
    pub fn new(options: &OpenOptions) -> Self {
        Self {
            max_single: options.max_single_mem_alloc,
            max_cumulated: options.max_cumulated_mem_alloc,
            current_cumulated: 0,
            peak_cumulated: 0,
        }
    }

    /// Returns the configured single-allocation limit (`0` = unlimited).
    #[inline]
    pub fn max_single(&self) -> usize {
        self.max_single
    }

    /// Returns the configured cumulated allocation limit (`0` = unlimited).
    #[inline]
    pub fn max_cumulated(&self) -> usize {
        self.max_cumulated
    }

    /// Returns currently live tracked bytes.
    #[inline]
    pub fn current_cumulated(&self) -> usize {
        self.current_cumulated
    }

    /// Returns peak live tracked bytes observed so far.
    #[inline]
    pub fn peak_cumulated(&self) -> usize {
        self.peak_cumulated
    }

    #[inline]
    fn commit_cumulated(&mut self, next: usize) {
        self.current_cumulated = next;
        if next > self.peak_cumulated {
            self.peak_cumulated = next;
        }
    }

    fn plan_alloc(&self, bytes: usize, module: &str) -> TiffResult<usize> {
        if bytes > TIFF_TMSIZE_T_MAX {
            return Err(overflow_err(module));
        }
        if self.max_single > 0 && bytes > self.max_single {
            return Err(TiffError::single_alloc_limit(
                module.to_owned(),
                bytes,
                self.max_single,
            ));
        }
        let next = self.current_cumulated.checked_add(bytes);
        if self.max_cumulated > 0 && next.is_none_or(|total| total > self.max_cumulated) {
            return Err(TiffError::cumulated_alloc_limit(
                module.to_owned(),
                self.current_cumulated,
                bytes,
                self.max_cumulated,
            ));
        }
        next.ok_or_else(|| overflow_err(module))
    }

    fn plan_realloc(&self, old_bytes: usize, new_len: usize, module: &str) -> TiffResult<usize> {
        if self.max_single > 0 && new_len > self.max_single {
            return Err(TiffError::single_alloc_limit(
                module.to_owned(),
                new_len,
                self.max_single,
            ));
        }
        let base = self.current_cumulated.saturating_sub(old_bytes);
        let new_total = base.checked_add(new_len).ok_or_else(|| overflow_err(module))?;
        if self.max_cumulated > 0 && new_total > self.max_cumulated {
            let (cur, req) = if new_len > old_bytes && old_bytes <= self.current_cumulated {
                (self.current_cumulated, new_len - old_bytes)
            } else {
                (base, new_len)
            };
            return Err(TiffError::cumulated_alloc_limit(
                module.to_owned(),
                cur,
                req,
                self.max_cumulated,
            ));
        }
        Ok(new_total)
    }

    /// Validates whether `bytes` satisfies single and cumulated allocation limits.
    #[inline]
    pub fn check_limit(&self, bytes: usize, module: &str) -> TiffResult<()> {
        self.plan_alloc(bytes, module).map(|_| ())
    }

    /// Checks and records an allocation of `bytes` (`<= 0` rejected).
    pub fn record_alloc(&mut self, bytes: isize, module: &str) -> TiffResult<usize> {
        let len = checked_byte_len(bytes, module)?;
        let next = self.plan_alloc(len, module)?;
        self.commit_cumulated(next);
        Ok(len)
    }

    /// Checks `nmemb * elem_size` (rejecting `<= 0` or overflow) and records the allocation.
    pub fn record_alloc_array(
        &mut self,
        nmemb: isize,
        elem_size: isize,
        module: &str,
    ) -> TiffResult<usize> {
        let total = multiply_ssize(nmemb, elem_size, module)?;
        self.record_alloc(total, module)
    }

    /// Checks and updates tracked bytes for a reallocation from `old_bytes` to `new_bytes`.
    pub fn record_realloc(
        &mut self,
        old_bytes: usize,
        new_bytes: isize,
        module: &str,
    ) -> TiffResult<usize> {
        let new_len = checked_byte_len(new_bytes, module)?;
        let new_total = self.plan_realloc(old_bytes, new_len, module)?;
        self.commit_cumulated(new_total);
        Ok(new_len)
    }

    /// Records freeing `bytes` back to the cumulated budget.
    #[inline]
    pub fn record_free(&mut self, bytes: usize) {
        self.current_cumulated = self.current_cumulated.saturating_sub(bytes);
    }

    /// Enforces limits against the resulting total capacity (`vec.len() + additional`) and
    /// fallibly reserves `additional` elements via [`Vec::try_reserve_exact`], returning the
    /// net newly tracked byte delta.
    pub fn try_reserve_vec<T>(
        &mut self,
        vec: &mut Vec<T>,
        additional: usize,
        module: &str,
    ) -> TiffResult<usize> {
        let needed_cap = vec
            .len()
            .checked_add(additional)
            .ok_or_else(|| overflow_err(module))?;
        let cur_cap = vec.capacity();
        if needed_cap <= cur_cap {
            return Ok(0);
        }
        let new_bytes = checked_elem_bytes::<T>(needed_cap, module)?;
        let old_bytes = cur_cap.saturating_mul(size_of::<T>());
        let delta = new_bytes.saturating_sub(old_bytes);

        if self.max_single > 0 && new_bytes > self.max_single {
            return Err(TiffError::single_alloc_limit(
                module.to_owned(),
                new_bytes,
                self.max_single,
            ));
        }
        let next = self.current_cumulated.checked_add(delta);
        if self.max_cumulated > 0 && next.is_none_or(|total| total > self.max_cumulated) {
            return Err(TiffError::cumulated_alloc_limit(
                module.to_owned(),
                self.current_cumulated,
                delta,
                self.max_cumulated,
            ));
        }
        let next = next.ok_or_else(|| overflow_err(module))?;

        vec.try_reserve_exact(additional)
            .map_err(|_| TiffError::out_of_memory(module.to_owned(), new_bytes))?;
        self.commit_cumulated(next);
        Ok(delta)
    }

    /// Allocates a zeroed `Vec<u8>` of `bytes` length after checking `<= 0` and open-option limits.
    pub fn alloc_bytes(&mut self, bytes: isize, module: &str) -> TiffResult<Vec<u8>> {
        let len = checked_byte_len(bytes, module)?;
        let next = self.plan_alloc(len, module)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len)
            .map_err(|_| TiffError::out_of_memory(module.to_owned(), len))?;
        buf.resize(len, 0);
        self.commit_cumulated(next);
        Ok(buf)
    }

    /// Allocates an uninitialized-content `Vec<u8>` with exact capacity `bytes` (skipping zero-fill)
    /// inside a [`TrackedBytes`] handle for decode buffers that will be overwritten immediately.
    pub fn alloc_tracked_capacity(&mut self, bytes: isize, module: &str) -> TiffResult<TrackedBytes> {
        let len = checked_byte_len(bytes, module)?;
        let next = self.plan_alloc(len, module)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len)
            .map_err(|_| TiffError::out_of_memory(module.to_owned(), len))?;
        self.commit_cumulated(next);
        Ok(TrackedBytes { buf, tracked: len })
    }

    /// Reallocates `buf` to `new_bytes` (`<= 0` rejected), updating tracked cumulated accounting
    /// only if allocation succeeds.
    pub fn realloc_bytes(
        &mut self,
        buf: &mut Vec<u8>,
        old_bytes: usize,
        new_bytes: isize,
        module: &str,
    ) -> TiffResult<usize> {
        let new_len = checked_byte_len(new_bytes, module)?;
        if new_len > buf.capacity() {
            let new_total = self.plan_realloc(old_bytes, new_len, module)?;
            let additional = new_len - buf.len();
            buf.try_reserve_exact(additional)
                .map_err(|_| TiffError::out_of_memory(module.to_owned(), new_len))?;
            self.commit_cumulated(new_total);
            buf.resize(new_len, 0);
        } else {
            let new_len_recorded = self.record_realloc(old_bytes, new_bytes, module)?;
            buf.resize(new_len_recorded, 0);
        }
        Ok(new_len)
    }

    /// Allocates a zeroed `Vec<u8>` of `nmemb * elem_size` bytes after checking `<= 0`,
    /// arithmetic overflow, and open-option limits.
    pub fn alloc_array_bytes(
        &mut self,
        nmemb: isize,
        elem_size: isize,
        module: &str,
    ) -> TiffResult<Vec<u8>> {
        let total = multiply_ssize(nmemb, elem_size, module)?;
        self.alloc_bytes(total, module)
    }

    /// Frees a buffer previously allocated by [`Self::alloc_bytes`] / [`Self::alloc_array_bytes`]
    /// and subtracts its length from tracked cumulated bytes.
    pub fn free_vec_bytes(&mut self, buf: Vec<u8>) {
        self.record_free(buf.len());
    }

    /// Frees a [`TrackedBytes`] allocation and releases its exact tracked budget.
    pub fn free_tracked(&mut self, tracked: TrackedBytes) {
        self.record_free(tracked.tracked);
    }
}
