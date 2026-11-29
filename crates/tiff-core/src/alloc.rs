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

use crate::error::{TiffError, TiffResult};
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

fn checked_elem_bytes<T>(count: usize, module: &'static str) -> TiffResult<usize> {
    count
        .checked_mul(size_of::<T>())
        .filter(|&b| b <= TIFF_TMSIZE_T_MAX)
        .ok_or_else(|| TiffError::integer_overflow(module))
}

fn checked_byte_len(bytes: isize, module: &'static str) -> TiffResult<usize> {
    if bytes <= 0 {
        return Err(TiffError::invalid_argument(module, FMT_INVALID_ALLOC_SIZE));
    }
    Ok(bytes as usize)
}

/// Fallibly reserves capacity for `additional` elements in `vec` using `Vec::try_reserve_exact`.
///
/// Rejects element-count byte overflows beyond [`TIFF_TMSIZE_T_MAX`] and converts allocator
/// `TryReserveError` into [`TiffError::OutOfMemory`] without aborting the process.
pub fn try_reserve_vec<T>(
    vec: &mut Vec<T>,
    additional: usize,
    module: &'static str,
) -> TiffResult<()> {
    let bytes = checked_elem_bytes::<T>(additional, module)?;
    vec.try_reserve_exact(additional)
        .map_err(|_| TiffError::out_of_memory(module, bytes))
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
    pub fn new(options: &OpenOptions) -> Self {
        Self {
            max_single: options.max_single_mem_alloc,
            max_cumulated: options.max_cumulated_mem_alloc,
            current_cumulated: 0,
            peak_cumulated: 0,
        }
    }

    /// Returns the configured single-allocation limit (`0` = unlimited).
    pub fn max_single(&self) -> usize {
        self.max_single
    }

    /// Returns the configured cumulated allocation limit (`0` = unlimited).
    pub fn max_cumulated(&self) -> usize {
        self.max_cumulated
    }

    /// Returns currently live tracked bytes.
    pub fn current_cumulated(&self) -> usize {
        self.current_cumulated
    }

    /// Returns peak live tracked bytes observed so far.
    pub fn peak_cumulated(&self) -> usize {
        self.peak_cumulated
    }

    /// Validates whether `bytes` satisfies single and cumulated allocation limits.
    pub fn check_limit(&self, bytes: usize, module: &'static str) -> TiffResult<()> {
        if bytes > TIFF_TMSIZE_T_MAX {
            return Err(TiffError::integer_overflow(module));
        }
        if self.max_single > 0 && bytes > self.max_single {
            return Err(TiffError::single_alloc_limit(
                module,
                bytes,
                self.max_single,
            ));
        }
        if self.max_cumulated > 0
            && self
                .current_cumulated
                .checked_add(bytes)
                .is_none_or(|total| total > self.max_cumulated)
        {
            return Err(TiffError::cumulated_alloc_limit(
                module,
                bytes,
                self.current_cumulated,
                self.max_cumulated,
            ));
        }
        Ok(())
    }

    fn add_tracked(&mut self, bytes: usize) {
        self.current_cumulated = self.current_cumulated.saturating_add(bytes);
        if self.current_cumulated > self.peak_cumulated {
            self.peak_cumulated = self.current_cumulated;
        }
    }

    /// Checks and records an allocation of `bytes` (`<= 0` rejected).
    pub fn record_alloc(&mut self, bytes: isize, module: &'static str) -> TiffResult<usize> {
        let len = checked_byte_len(bytes, module)?;
        self.check_limit(len, module)?;
        self.add_tracked(len);
        Ok(len)
    }

    /// Checks `nmemb * elem_size` (rejecting `<= 0` or overflow) and records the allocation.
    pub fn record_alloc_array(
        &mut self,
        nmemb: isize,
        elem_size: isize,
        module: &'static str,
    ) -> TiffResult<usize> {
        let total = multiply_ssize(nmemb, elem_size, module)?;
        self.record_alloc(total, module)
    }

    /// Checks and updates tracked bytes for a reallocation from `old_bytes` to `new_bytes`.
    pub fn record_realloc(
        &mut self,
        old_bytes: usize,
        new_bytes: isize,
        module: &'static str,
    ) -> TiffResult<usize> {
        let new_len = checked_byte_len(new_bytes, module)?;
        if self.max_single > 0 && new_len > self.max_single {
            return Err(TiffError::single_alloc_limit(
                module,
                new_len,
                self.max_single,
            ));
        }
        let base = self.current_cumulated.saturating_sub(old_bytes);
        if self.max_cumulated > 0
            && new_len > old_bytes
            && base
                .checked_add(new_len)
                .is_none_or(|total| total > self.max_cumulated)
        {
            return Err(TiffError::cumulated_alloc_limit(
                module,
                new_len,
                self.current_cumulated,
                self.max_cumulated,
            ));
        }
        self.current_cumulated = base.saturating_add(new_len);
        if self.current_cumulated > self.peak_cumulated {
            self.peak_cumulated = self.current_cumulated;
        }
        Ok(new_len)
    }

    /// Records freeing `bytes` back to the cumulated budget.
    pub fn record_free(&mut self, bytes: usize) {
        self.current_cumulated = self.current_cumulated.saturating_sub(bytes);
    }

    /// Enforces limits and fallibly reserves `additional` elements in `vec` via
    /// [`Vec::try_reserve_exact`], returning the newly tracked byte count.
    pub fn try_reserve_vec<T>(
        &mut self,
        vec: &mut Vec<T>,
        additional: usize,
        module: &'static str,
    ) -> TiffResult<usize> {
        let bytes = checked_elem_bytes::<T>(additional, module)?;
        self.check_limit(bytes, module)?;
        try_reserve_vec(vec, additional, module)?;
        self.add_tracked(bytes);
        Ok(bytes)
    }

    /// Allocates a zeroed `Vec<u8>` of `bytes` length after checking `<= 0` and open-option limits.
    pub fn alloc_bytes(&mut self, bytes: isize, module: &'static str) -> TiffResult<Vec<u8>> {
        let len = checked_byte_len(bytes, module)?;
        self.check_limit(len, module)?;
        let mut buf = Vec::new();
        try_reserve_vec(&mut buf, len, module)?;
        buf.resize(len, 0);
        self.add_tracked(len);
        Ok(buf)
    }

    /// Allocates a zeroed `Vec<u8>` of `nmemb * elem_size` bytes after checking `<= 0`,
    /// arithmetic overflow, and open-option limits.
    pub fn alloc_array_bytes(
        &mut self,
        nmemb: isize,
        elem_size: isize,
        module: &'static str,
    ) -> TiffResult<Vec<u8>> {
        let total = multiply_ssize(nmemb, elem_size, module)?;
        self.alloc_bytes(total, module)
    }

    /// Frees a buffer previously allocated by [`Self::alloc_bytes`] / [`Self::alloc_array_bytes`]
    /// and subtracts its length from tracked cumulated bytes.
    pub fn free_vec_bytes(&mut self, buf: Vec<u8>) {
        self.record_free(buf.len());
    }
}
