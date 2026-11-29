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

//! Thread-safe layered [`CodecRegistry`] (`TIFFRegisterCODEC` / `TIFFFindCODEC` /
//! `TIFFGetConfiguredCODECs`).

#![deny(unsafe_code)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use tiff_core::alloc::{AllocTracker, OpenOptions};
#[cfg(not(feature = "jbig"))]
use tiff_core::tags::COMPRESSION_JBIG;
use tiff_io::codec_hooks::{CodecFactory, CodecHooks, CodecInfo};

use crate::ccitt::CcittCodec;
use crate::codec::{CodecHooksAdapter, CompressionCodec};
use crate::deflate::DeflateCodec;
use crate::dump::DumpCodec;
#[cfg(feature = "jbig")]
use crate::jbig_codec::JbigCodec;
use crate::jpeg_codec::JpegCodec;
use crate::lerc_codec::LercCodec;
use crate::logluv::SgiLogCodec;
use crate::lzma_codec::LzmaCodec;
use crate::lzw::LzwCodec;
use crate::next::NextCodec;
use crate::ojpeg_codec::OjpegCodec;
use crate::packbits::PackBitsCodec;
use crate::pixarlog::PixarLogCodec;
use crate::thunderscan::ThunderScanCodec;
use crate::webp_codec::WebpCodec;
use crate::zstd_codec::ZstdCodec;

#[cfg(test)]
#[path = "registry_tests.rs"]
mod registry_tests;

type CodecBuilder = Arc<dyn Fn() -> Box<dyn CompressionCodec> + Send + Sync>;

#[derive(Clone)]
struct RegistryEntry {
    info: CodecInfo,
    builder: Option<CodecBuilder>,
}

fn add_builtin_codec<F>(table: &mut BTreeMap<u16, RegistryEntry>, builder: F)
where
    F: Fn() -> Box<dyn CompressionCodec> + Send + Sync + 'static,
{
    let proto = builder();
    let scheme = proto.scheme();
    let name: Cow<'static, str> = Cow::Owned(proto.name().to_owned());
    table.insert(
        scheme,
        RegistryEntry {
            info: CodecInfo {
                name,
                scheme,
                is_configured: true,
            },
            builder: Some(Arc::new(builder)),
        },
    );
}

#[cfg(not(feature = "jbig"))]
fn add_unconfigured_scheme(table: &mut BTreeMap<u16, RegistryEntry>, scheme: u16, name: &'static str) {
    table.insert(
        scheme,
        RegistryEntry {
            info: CodecInfo {
                name: Cow::Borrowed(name),
                scheme,
                is_configured: false,
            },
            builder: None,
        },
    );
}

fn builtin_table() -> &'static BTreeMap<u16, RegistryEntry> {
    static BUILTINS: OnceLock<BTreeMap<u16, RegistryEntry>> = OnceLock::new();
    BUILTINS.get_or_init(|| {
        let mut table = BTreeMap::new();
        add_builtin_codec(&mut table, || Box::new(DumpCodec));
        add_builtin_codec(&mut table, || Box::new(CcittCodec::rle()));
        add_builtin_codec(&mut table, || Box::new(CcittCodec::fax3()));
        add_builtin_codec(&mut table, || Box::new(CcittCodec::fax4()));
        add_builtin_codec(&mut table, || Box::new(LzwCodec::new()));
        add_builtin_codec(&mut table, || Box::new(OjpegCodec::new()));
        add_builtin_codec(&mut table, || Box::new(JpegCodec::new()));
        add_builtin_codec(&mut table, || Box::new(DeflateCodec::adobe_deflate()));
        add_builtin_codec(&mut table, || Box::new(NextCodec));
        add_builtin_codec(&mut table, || Box::new(CcittCodec::rlew()));
        add_builtin_codec(&mut table, || Box::new(PackBitsCodec));
        add_builtin_codec(&mut table, || Box::new(ThunderScanCodec));
        add_builtin_codec(&mut table, || Box::new(PixarLogCodec::new()));
        add_builtin_codec(&mut table, || Box::new(DeflateCodec::legacy_deflate()));
        #[cfg(feature = "jbig")]
        add_builtin_codec(&mut table, || Box::new(JbigCodec::new()));
        #[cfg(not(feature = "jbig"))]
        add_unconfigured_scheme(&mut table, COMPRESSION_JBIG, "ISO JBIG");
        add_builtin_codec(&mut table, || Box::new(SgiLogCodec::log32()));
        add_builtin_codec(&mut table, || Box::new(SgiLogCodec::log24()));
        add_builtin_codec(&mut table, || Box::new(LercCodec::new()));
        add_builtin_codec(&mut table, || Box::new(LzmaCodec::new()));
        add_builtin_codec(&mut table, || Box::new(ZstdCodec::new()));
        add_builtin_codec(&mut table, || Box::new(WebpCodec::new()));
        table
    })
}

/// Shared, thread-safe layered registry mapping TIFF `COMPRESSION_*` schemes to
/// [`CompressionCodec`] constructors and [`CodecHooks`] factories.
///
/// [`CodecRegistry::new`] shares an immutable built-in base layer (`OnceLock`) overlaid by a
/// mutable override map so `register_codec` overrides built-ins cleanly and `unregister_codec`
/// restores the underlying built-in entry. Cloning [`CodecRegistry`] yields a shared handle backed
/// by the same override table (see [`RegistryRef`]).
#[derive(Clone)]
pub struct CodecRegistry {
    builtins: Option<&'static BTreeMap<u16, RegistryEntry>>,
    overrides: Arc<RwLock<BTreeMap<u16, RegistryEntry>>>,
}

/// Shared handle alias for [`CodecRegistry`] reflecting reference-counted thread-safe cloning.
pub type RegistryRef = CodecRegistry;

impl fmt::Debug for CodecRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let codecs = self.configured_codecs();
        f.debug_struct("CodecRegistry")
            .field("configured_count", &codecs.len())
            .finish()
    }
}

impl Default for CodecRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CodecRegistry {
    /// Creates an independent [`CodecRegistry`] pre-populated with the layered built-in LibTIFF
    /// codec table (all Stage 3/4 schemes configured, with JBIG gated on feature `jbig`).
    pub fn new() -> Self {
        Self {
            builtins: Some(builtin_table()),
            overrides: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// Creates an independent empty [`CodecRegistry`] with zero built-in or overridden schemes.
    pub fn empty() -> Self {
        Self {
            builtins: None,
            overrides: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// Returns a reference to the process-wide default [`CodecRegistry`] initialized with all
    /// built-in codecs (`OnceLock`).
    pub fn default_registry() -> &'static CodecRegistry {
        static DEFAULT_REG: OnceLock<CodecRegistry> = OnceLock::new();
        DEFAULT_REG.get_or_init(Self::new)
    }

    /// Clones a shared [`RegistryRef`] handle pointing at the same underlying registry table.
    pub fn clone_ref(&self) -> RegistryRef {
        self.clone()
    }

    /// Boxes this registry handle as a [`CodecFactory`] trait object for `tiff-io`.
    pub fn as_factory(&self) -> Arc<dyn CodecFactory> {
        Arc::new(self.clone())
    }

    fn insert_override(&self, scheme: u16, entry: RegistryEntry) -> Option<CodecInfo> {
        let displaced = {
            let mut map = self.overrides.write().unwrap_or_else(PoisonError::into_inner);
            map.insert(scheme, entry)
        };
        let prev_info = match displaced {
            Some(ref old) => Some(old.info.clone()),
            None => self
                .builtins
                .and_then(|base| base.get(&scheme).map(|e| e.info.clone())),
        };
        // Explicit drop outside the write lock guarantees displaced codec closures/mutexes never
        // tear down while holding the registry lock.
        drop(displaced);
        prev_info
    }

    /// Registers an active codec prototype instance (`TIFFRegisterCODEC`), returning any prior
    /// entry metadata replaced at the same scheme ID.
    pub fn register_codec(&self, codec: Box<dyn CompressionCodec>) -> Option<CodecInfo> {
        let scheme = codec.scheme();
        let name: Cow<'static, str> = Cow::Owned(codec.name().to_owned());
        let proto = Mutex::new(codec);
        self.register_builder(scheme, name, move || {
            let guard = proto.lock().unwrap_or_else(PoisonError::into_inner);
            guard.clone_codec()
        })
    }

    /// Registers a lock-free constructor closure for `scheme` and `name`.
    pub fn register_builder<F>(
        &self,
        scheme: u16,
        name: impl Into<Cow<'static, str>>,
        builder: F,
    ) -> Option<CodecInfo>
    where
        F: Fn() -> Box<dyn CompressionCodec> + Send + Sync + 'static,
    {
        let entry = RegistryEntry {
            info: CodecInfo {
                name: name.into(),
                scheme,
                is_configured: true,
            },
            builder: Some(Arc::new(builder)),
        };
        self.insert_override(scheme, entry)
    }

    /// Registers an unconfigured codec entry (`is_configured == false`) for scheme discovery.
    pub fn register_unconfigured(
        &self,
        scheme: u16,
        name: impl Into<Cow<'static, str>>,
    ) -> Option<CodecInfo> {
        let entry = RegistryEntry {
            info: CodecInfo {
                name: name.into(),
                scheme,
                is_configured: false,
            },
            builder: None,
        };
        self.insert_override(scheme, entry)
    }

    /// Removes any dynamic override for `scheme` (`TIFFUnRegisterCODEC`), restoring the built-in
    /// entry if present and returning the removed override metadata.
    pub fn unregister_codec(&self, scheme: u16) -> Option<CodecInfo> {
        let removed = {
            let mut map = self.overrides.write().unwrap_or_else(PoisonError::into_inner);
            map.remove(&scheme)
        };
        let info = removed.as_ref().map(|old| old.info.clone());
        drop(removed);
        info
    }

    /// Lists all actively configured codecs in ascending scheme order (`TIFFGetConfiguredCODECs`).
    pub fn configured_codecs(&self) -> Vec<CodecInfo> {
        let mut merged: BTreeMap<u16, CodecInfo> = self
            .builtins
            .map(|base| {
                base.iter()
                    .map(|(&k, e)| (k, e.info.clone()))
                    .collect()
            })
            .unwrap_or_default();
        {
            let map = self.overrides.read().unwrap_or_else(PoisonError::into_inner);
            for (&k, e) in map.iter() {
                merged.insert(k, e.info.clone());
            }
        }
        merged
            .into_values()
            .filter(|info| info.is_configured)
            .collect()
    }

    /// Instantiates a fresh [`CompressionCodec`] for `scheme`, returning `None` if unregistered or
    /// unconfigured.
    pub fn create_codec(&self, scheme: u16) -> Option<Box<dyn CompressionCodec>> {
        let builder = {
            let map = self.overrides.read().unwrap_or_else(PoisonError::into_inner);
            map.get(&scheme)
                .or_else(|| self.builtins.and_then(|base| base.get(&scheme)))
                .filter(|e| e.info.is_configured)
                .and_then(|e| e.builder.clone())
        };
        builder.map(|f| f())
    }
}

impl CodecFactory for CodecRegistry {
    fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
        self.create_codec(scheme)
            .map(|codec| Box::new(CodecHooksAdapter::new(codec)) as Box<dyn CodecHooks>)
    }

    fn create_hooks_with_options(
        &self,
        scheme: u16,
        options: &OpenOptions,
    ) -> Option<Box<dyn CodecHooks>> {
        self.create_codec(scheme).map(|codec| {
            Box::new(CodecHooksAdapter::with_tracker(
                codec,
                AllocTracker::new(options),
            )) as Box<dyn CodecHooks>
        })
    }

    fn find_codec(&self, scheme: u16) -> Option<CodecInfo> {
        let map = self.overrides.read().unwrap_or_else(PoisonError::into_inner);
        map.get(&scheme)
            .or_else(|| self.builtins.and_then(|base| base.get(&scheme)))
            .map(|e| e.info.clone())
    }
}
