//! Block decompression for UE5 IoStore and `.usmap`: supports None, Zlib, Zstd, LZ4, and Oodle natively (pure-Rust
//! `oozextract`, with optional dynamic `oo2core_*` shared library fast-path when supplied by the player).

use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flate2::read::ZlibDecoder;

use crate::{IoStoreError, Result};

thread_local! {
    static OODLE_EXTRACTOR: RefCell<oozextract::Extractor> = RefCell::new(oozextract::Extractor::new());
}

/// Compression methods recognized in `.utoc` method tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionMethod {
    None,
    Zlib,
    Gzip,
    Zstd,
    Lz4,
    Oodle,
    Unknown,
}

impl CompressionMethod {
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "" | "none" => Self::None,
            "zlib" => Self::Zlib,
            "gzip" => Self::Gzip,
            "zstd" => Self::Zstd,
            "lz4" => Self::Lz4,
            "oodle" => Self::Oodle,
            _ => Self::Unknown,
        }
    }
}

/// C signature of `OodleLZ_Decompress` exported by `oo2core_*_win64.dll` / `liboo2core*.so`.
type OodleDecompressFn = unsafe extern "C" fn(
    comp_buf: *const u8,
    comp_buf_size: isize,
    raw_buf: *mut u8,
    raw_len: isize,
    fuzz_safe: c_int,
    check_crc: c_int,
    verbosity: c_int,
    dec_buf_base: *mut c_void,
    dec_buf_size: isize,
    fp_callback: *const c_void,
    callback_user_data: *mut c_void,
    decoder_memory: *mut c_void,
    decoder_memory_size: isize,
    thread_phase: c_int,
) -> isize;

/// Dynamically loaded player-supplied Oodle shared library.
pub struct OodleLib {
    _lib: libloading::Library,
    decompress: OodleDecompressFn,
    path: PathBuf,
}

impl std::fmt::Debug for OodleLib {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OodleLib").field("path", &self.path).finish()
    }
}

// SAFETY: `OodleLZ_Decompress` with NULL scratch memory is stateless and thread-safe across calls.
unsafe impl Send for OodleLib {}
// SAFETY: `OodleLZ_Decompress` with NULL scratch memory is stateless and thread-safe across calls.
unsafe impl Sync for OodleLib {}

impl OodleLib {
    /// Loads `OodleLZ_Decompress` from `path` (e.g. `oo2core_9_win64.dll` in the player's relaunch install).
    pub fn load(path: &Path) -> Result<Arc<Self>> {
        // SAFETY: loading a user-specified shared library and resolving the standard C ABI symbol `OodleLZ_Decompress`.
        let lib = unsafe {
            libloading::Library::new(path)
                .map_err(|e| IoStoreError::Decompress(format!("load {}: {e}", path.display())))?
        };
        // SAFETY: symbol matches the documented OodleLZ_Decompress C ABI.
        let sym = unsafe {
            lib.get::<OodleDecompressFn>(b"OodleLZ_Decompress\0")
                .map_err(|e| IoStoreError::Decompress(format!("{} missing OodleLZ_Decompress: {e}", path.display())))?
        };
        let decompress = *sym;
        Ok(Arc::new(Self { _lib: lib, decompress, path: path.to_path_buf() }))
    }

    /// Searches common Unreal Engine install paths relative to `root` (game root or `Paks/` dir) for an Oodle library.
    pub fn find_near(root: &Path) -> Option<PathBuf> {
        let mut dirs = vec![root.to_path_buf()];
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            dirs.push(dir.to_path_buf());
        }
        for ancestor in root.ancestors().take(5) {
            dirs.push(ancestor.to_path_buf());
            dirs.push(ancestor.join("MultiVersus/Binaries/Win64"));
            dirs.push(ancestor.join("Binaries/Win64"));
            dirs.push(ancestor.join("Engine/Binaries/Win64"));
            dirs.push(ancestor.join("Engine/Binaries/ThirdParty/Oodle/Win64"));
        }
        for dir in dirs {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            let mut hits: Vec<PathBuf> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    let Some(name) = p.file_name().and_then(|n| n.to_str()) else { return false };
                    let low = name.to_ascii_lowercase();
                    (low.starts_with("oo2core_") && low.ends_with(".dll"))
                        || (low.starts_with("liboo2core") && low.contains(".so"))
                })
                .collect();
            hits.sort();
            if let Some(found) = hits.pop() {
                return Some(found);
            }
        }
        None
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Decompresses an Oodle Kraken/Mermaid/Selkie block into `dst`.
    pub fn decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<()> {
        // SAFETY: buffers are valid for their lengths; fuzz_safe=1, check_crc=0, verbosity=0, thread_phase=3 (Unthreaded).
        let got = unsafe {
            (self.decompress)(
                src.as_ptr(),
                src.len() as isize,
                dst.as_mut_ptr(),
                dst.len() as isize,
                1,
                0,
                0,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                3,
            )
        };
        if got < 0 || got as usize != dst.len() {
            return Err(IoStoreError::Decompress(format!(
                "OodleLZ_Decompress returned {got}, expected {} bytes",
                dst.len()
            )));
        }
        Ok(())
    }
}

/// Decompresses `src` into an exact `uncompressed_size`-byte buffer using `method`.
pub fn decompress_block(
    method: CompressionMethod,
    method_name: &str,
    src: &[u8],
    uncompressed_size: usize,
    oodle: Option<&OodleLib>,
) -> Result<Vec<u8>> {
    match method {
        CompressionMethod::None => {
            if src.len() < uncompressed_size {
                return Err(IoStoreError::Decompress(format!(
                    "uncompressed block truncated ({} < {uncompressed_size})",
                    src.len()
                )));
            }
            Ok(src[..uncompressed_size].to_vec())
        }
        CompressionMethod::Zlib => {
            let mut dec = ZlibDecoder::new(src);
            let mut out = Vec::with_capacity(uncompressed_size);
            dec.read_to_end(&mut out).map_err(|e| IoStoreError::Decompress(format!("zlib: {e}")))?;
            if out.len() != uncompressed_size {
                return Err(IoStoreError::Decompress(format!(
                    "zlib decoded {} bytes, expected {uncompressed_size}",
                    out.len()
                )));
            }
            Ok(out)
        }
        CompressionMethod::Gzip => {
            let mut dec = flate2::read::GzDecoder::new(src);
            let mut out = Vec::with_capacity(uncompressed_size);
            dec.read_to_end(&mut out).map_err(|e| IoStoreError::Decompress(format!("gzip: {e}")))?;
            if out.len() != uncompressed_size {
                return Err(IoStoreError::Decompress(format!(
                    "gzip decoded {} bytes, expected {uncompressed_size}",
                    out.len()
                )));
            }
            Ok(out)
        }
        CompressionMethod::Zstd => {
            zstd::bulk::decompress(src, uncompressed_size).map_err(|e| IoStoreError::Decompress(format!("zstd: {e}")))
        }
        CompressionMethod::Lz4 => lz4_flex::block::decompress(src, uncompressed_size)
            .map_err(|e| IoStoreError::Decompress(format!("lz4: {e}"))),
        CompressionMethod::Oodle => {
            let mut out = vec![0u8; uncompressed_size];
            if let Some(lib) = oodle {
                lib.decompress(src, &mut out)?;
                return Ok(out);
            }
            let got = OODLE_EXTRACTOR.with(|cell| {
                let mut ex = cell.borrow_mut();
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ex.read_from_slice(src, &mut out))) {
                    Ok(res) => {
                        if res.is_err() {
                            *ex = oozextract::Extractor::new();
                        }
                        res.map_err(|e| format!("{e}"))
                    }
                    Err(payload) => {
                        *ex = oozextract::Extractor::new();
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                            .unwrap_or("unknown panic");
                        Err(format!("panic: {msg}"))
                    }
                }
            });
            let got = got.map_err(|e| IoStoreError::Decompress(format!("oodle (oozextract): {e}")))?;
            if got != uncompressed_size {
                return Err(IoStoreError::Decompress(format!(
                    "oodle (oozextract) decoded {got} bytes, expected {uncompressed_size}"
                )));
            }
            Ok(out)
        }
        CompressionMethod::Unknown => {
            Err(IoStoreError::Decompress(format!("unsupported compression method {method_name:?}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn native_codecs_roundtrip() {
        let payload = b"marceline-relaunch-test-payload-0123456789-repeated-repeated-repeated";

        // None
        assert_eq!(decompress_block(CompressionMethod::None, "None", payload, payload.len(), None).unwrap(), payload);

        // Zlib
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(payload).unwrap();
        let z = enc.finish().unwrap();
        assert_eq!(decompress_block(CompressionMethod::Zlib, "Zlib", &z, payload.len(), None).unwrap(), payload);

        // Zstd
        let zs = zstd::bulk::compress(payload, 3).unwrap();
        assert_eq!(decompress_block(CompressionMethod::Zstd, "Zstd", &zs, payload.len(), None).unwrap(), payload);

        // LZ4
        let l4 = lz4_flex::block::compress(payload);
        assert_eq!(decompress_block(CompressionMethod::Lz4, "LZ4", &l4, payload.len(), None).unwrap(), payload);

        // Oodle via pure-Rust oozextract (uncompressed Kraken block header 0x4C 0x06)
        let mut oodle_raw = vec![0x4Cu8, 0x06];
        oodle_raw.extend_from_slice(payload);
        assert_eq!(
            decompress_block(CompressionMethod::Oodle, "Oodle", &oodle_raw, payload.len(), None).unwrap(),
            payload
        );

        // Invalid Oodle block still returns an error
        assert!(decompress_block(CompressionMethod::Oodle, "Oodle", &[0x00u8; 4], 8, None).is_err());
    }
}
