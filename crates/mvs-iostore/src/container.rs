//! Positioned multi-partition `.ucas` container reader (`IoStoreContainer`) and directory-level container set
//! (`IoStoreSet`) supporting AES-256 ECB decryption and per-block decompression.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;

use crate::compress::{OodleLib, decompress_block};
use crate::crypto::AesKey;
use crate::toc::{ChunkId, ChunkType, Toc};
use crate::{IoStoreError, Result};

/// One `.utoc` + its `.ucas` partition files (`foo.ucas`, `foo_s1.ucas`, `foo_s2.ucas`, ...).
pub struct IoStoreContainer {
    pub name: String,
    pub toc_path: PathBuf,
    pub toc: Toc,
    partitions: Vec<Mutex<File>>,
    key: Option<AesKey>,
    oodle: Option<Arc<OodleLib>>,
}

impl IoStoreContainer {
    /// Opens `toc_path` and all sibling `.ucas` partition files (`partition_count`).
    pub fn open(toc_path: &Path, key: Option<AesKey>, oodle: Option<Arc<OodleLib>>) -> Result<Self> {
        let toc = Toc::open(toc_path, key.as_ref())?;
        let name = toc_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| toc_path.display().to_string());
        let pcount = toc.header.partition_count.max(1);
        let mut partitions = Vec::with_capacity(pcount as usize);
        for i in 0..pcount {
            let ucas = partition_path(toc_path, i);
            let file = File::open(&ucas).map_err(|e| IoStoreError::Io(ucas, e))?;
            partitions.push(Mutex::new(file));
        }
        Ok(Self { name, toc_path: toc_path.to_path_buf(), toc, partitions, key, oodle })
    }

    /// Reads the raw uncompressed bytes of TOC entry `entry_idx`.
    pub fn read_entry(&self, entry_idx: usize) -> Result<Vec<u8>> {
        let ol = *self
            .toc
            .offset_lengths
            .get(entry_idx)
            .ok_or_else(|| IoStoreError::NotFound(format!("{}: TOC entry {entry_idx}", self.name)))?;
        if ol.length == 0 {
            return Ok(Vec::new());
        }
        let block_size = self.toc.header.compression_block_size as u64;
        if block_size == 0 {
            return Err(IoStoreError::Format(format!("{}: compression_block_size is 0", self.name)));
        }
        let encrypted = self.toc.header.is_encrypted();
        if encrypted && self.key.is_none() {
            return Err(IoStoreError::Crypto(format!(
                "{}: container is encrypted; supply --aes-key <hex|base64>",
                self.name
            )));
        }
        let first_block = (ol.offset / block_size) as usize;
        let last_block = ((ol.offset + ol.length - 1) / block_size) as usize;
        let mut skip = (ol.offset % block_size) as usize;
        let mut remaining = ol.length as usize;
        let mut out = Vec::with_capacity(remaining);
        let part_size = self.toc.header.partition_size;

        for bi in first_block..=last_block {
            let blk =
                *self.toc.blocks.get(bi).ok_or_else(|| {
                    IoStoreError::Format(format!("{}: compression block {bi} out of range", self.name))
                })?;
            let (part_idx, part_off) = if part_size > 0 && self.partitions.len() > 1 {
                ((blk.offset / part_size) as usize, blk.offset % part_size)
            } else {
                (0, blk.offset)
            };
            let part = self
                .partitions
                .get(part_idx)
                .ok_or_else(|| IoStoreError::Format(format!("{}: partition {part_idx} out of range", self.name)))?;

            let read_len = if encrypted { align16(blk.compressed_size as usize) } else { blk.compressed_size as usize };
            let mut raw = vec![0u8; read_len];
            {
                let mut f = part.lock().unwrap_or_else(|e| e.into_inner());
                f.seek(SeekFrom::Start(part_off)).map_err(|e| IoStoreError::Io(self.toc_path.clone(), e))?;
                f.read_exact(&mut raw).map_err(|e| IoStoreError::Io(self.toc_path.clone(), e))?;
            }
            if encrypted && let Some(k) = &self.key {
                k.decrypt_ecb(&mut raw)?;
            }
            let raw_slice = &raw[..blk.compressed_size as usize];
            let (method, method_name) = self.toc.block_method(blk.compression_method_index)?;
            let decoded = decompress_block(
                method,
                method_name,
                raw_slice,
                blk.uncompressed_size as usize,
                self.oodle.as_deref(),
            )?;
            if skip >= decoded.len() {
                return Err(IoStoreError::Format(format!(
                    "{}: block {bi} slice offset {skip} >= {}",
                    self.name,
                    decoded.len()
                )));
            }
            let take = remaining.min(decoded.len() - skip);
            out.extend_from_slice(&decoded[skip..skip + take]);
            remaining -= take;
            skip = 0;
        }

        Ok(out)
    }

    /// Reads a chunk by its [`ChunkId`], if present in this container.
    pub fn read_chunk(&self, id: ChunkId) -> Result<Option<Vec<u8>>> {
        let Some(&idx) = self.toc.chunk_by_id.get(&id) else { return Ok(None) };
        self.read_entry(idx).map(Some)
    }

    /// Reads the first chunk matching `kind` (useful for `global.utoc`'s `ScriptObjects` chunk).
    pub fn read_first_of_type(&self, kind: ChunkType) -> Result<Option<(ChunkId, Vec<u8>)>> {
        for (i, &cid) in self.toc.chunk_ids.iter().enumerate() {
            if cid.kind() == kind {
                return Ok(Some((cid, self.read_entry(i)?)));
            }
        }
        Ok(None)
    }
}

/// All `.utoc`/`.ucas` containers mounted from a UE5 `Paks/` directory, with unified virtual path lookup.
pub struct IoStoreSet {
    pub paks_dir: PathBuf,
    pub global: Option<Arc<IoStoreContainer>>,
    pub containers: Vec<Arc<IoStoreContainer>>,
    /// Normalized virtual path (`/Game/...` or raw mount path) -> `(container_index, toc_entry_index)`.
    paths: IndexMap<String, (usize, u32)>,
    /// Lowercased path -> canonical path key in `paths`.
    lower: IndexMap<String, String>,
}

impl IoStoreSet {
    /// Opens `global.utoc` (if present) and every `*.utoc` in `paks_dir` (sorted by file name, later containers win
    /// on path collisions, matching UE5 `_P` patch order).
    pub fn open_dir(paks_dir: &Path, key: Option<AesKey>, oodle: Option<Arc<OodleLib>>) -> Result<Self> {
        let mut utocs: Vec<PathBuf> = std::fs::read_dir(paks_dir)
            .map_err(|e| IoStoreError::Io(paks_dir.to_path_buf(), e))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("utoc")))
            .collect();
        utocs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

        let mut global = None;
        let mut containers = Vec::new();
        let mut paths = IndexMap::new();
        let mut lower = IndexMap::new();

        for utoc in utocs {
            let is_global =
                utoc.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("global.utoc"));
            let c = Arc::new(IoStoreContainer::open(&utoc, key.clone(), oodle.clone())?);
            if is_global {
                global = Some(c);
                continue;
            }
            let cidx = containers.len();
            for (raw_path, entry_idx) in &c.toc.files {
                let norm = normalize_virtual_path(raw_path);
                let low = norm.to_ascii_lowercase();
                if let Some(old_key) = lower.insert(low, norm.clone())
                    && old_key != norm
                {
                    paths.shift_remove(&old_key);
                }
                paths.insert(norm, (cidx, *entry_idx));
            }
            containers.push(c);
        }

        Ok(Self { paks_dir: paks_dir.to_path_buf(), global, containers, paths, lower })
    }

    /// Every indexed virtual path across all mounted containers.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.paths.keys().map(String::as_str)
    }

    pub fn path_count(&self) -> usize {
        self.paths.len()
    }

    /// Reads the raw chunk bytes for a virtual path (case-insensitive lookup).
    pub fn read_path(&self, path: &str) -> Result<Vec<u8>> {
        let key = self.lower.get(&path.to_ascii_lowercase()).ok_or_else(|| IoStoreError::NotFound(path.to_owned()))?;
        let &(cidx, entry_idx) = self.paths.get(key).ok_or_else(|| IoStoreError::NotFound(path.to_owned()))?;
        self.containers[cidx].read_entry(entry_idx as usize)
    }

    /// Returns the container and TOC entry index for a virtual path (case-insensitive).
    pub fn locate_path(&self, path: &str) -> Option<(&IoStoreContainer, usize)> {
        let key = self.lower.get(&path.to_ascii_lowercase())?;
        let &(cidx, entry_idx) = self.paths.get(key)?;
        Some((&self.containers[cidx], entry_idx as usize))
    }

    /// Reads a chunk by [`ChunkId`] across all containers (highest-priority container last, checked in reverse).
    pub fn read_chunk(&self, id: ChunkId) -> Result<Option<Vec<u8>>> {
        for c in self.containers.iter().rev() {
            if let Some(bytes) = c.read_chunk(id)? {
                return Ok(Some(bytes));
            }
        }
        if let Some(g) = &self.global
            && let Some(bytes) = g.read_chunk(id)?
        {
            return Ok(Some(bytes));
        }
        Ok(None)
    }
}

/// Converts UE5 IoStore relative mount paths (e.g. `../../../MultiVersus/Content/Characters/C031/foo.uasset`,
/// `../../../Engine/Content/...`, `../../../MultiVersus/Plugins/X/Content/...`) to canonical `/Game/...` / `/Engine/...`
/// object-style paths with extensions preserved.
pub fn normalize_virtual_path(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("../") {
        s = rest.to_owned();
    }
    let s = s.trim_start_matches('/');
    // Engine/Content/<rest> -> /Engine/<rest>
    if let Some(rest) = strip_prefix_ci(s, "Engine/Content/") {
        return format!("/Engine/{rest}");
    }
    // <Project>/Plugins/<Plugin>/Content/<rest> -> /<Plugin>/<rest>
    if let Some((_proj, after_proj)) = s.split_once('/')
        && let Some(after_plugins) = strip_prefix_ci(after_proj, "Plugins/")
    {
        // Plugins may be nested (e.g. Plugins/GameFeatures/MyPlugin/Content/...)
        if let Some(idx) = find_ci(after_plugins, "/Content/") {
            let plugin_dir = &after_plugins[..idx];
            let plugin_name = plugin_dir.rsplit('/').next().unwrap_or(plugin_dir);
            let rest = &after_plugins[idx + "/Content/".len()..];
            return format!("/{plugin_name}/{rest}");
        }
    }
    // <Project>/Content/<rest> -> /Game/<rest>
    if let Some((_proj, after_proj)) = s.split_once('/')
        && let Some(rest) = strip_prefix_ci(after_proj, "Content/")
    {
        return format!("/Game/{rest}");
    }
    format!("/{s}")
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)).then(|| &s[prefix.len()..])
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    haystack.to_ascii_lowercase().find(&needle.to_ascii_lowercase())
}

fn partition_path(toc_path: &Path, index: u32) -> PathBuf {
    if index == 0 {
        toc_path.with_extension("ucas")
    } else {
        let stem = toc_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        toc_path.with_file_name(format!("{stem}_s{index}.ucas"))
    }
}

fn align16(n: usize) -> usize {
    (n + 15) & !15
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use aes::Aes256;
    use aes::cipher::{BlockEncrypt, KeyInit};

    use super::*;
    use crate::toc::CompressedBlock;
    use crate::toc::test_util::build_synthetic_toc;

    #[test]
    fn normalizes_relaunch_mount_paths() {
        assert_eq!(
            normalize_virtual_path("../../../MultiVersus/Content/Panda_Main/Characters/C031/character_C031.uasset"),
            "/Game/Panda_Main/Characters/C031/character_C031.uasset"
        );
        assert_eq!(
            normalize_virtual_path("../../../Engine/Content/EngineMaterials/WorldGridMaterial.uasset"),
            "/Engine/EngineMaterials/WorldGridMaterial.uasset"
        );
        assert_eq!(
            normalize_virtual_path("../../../MultiVersus/Plugins/GameFeatures/Marceline/Content/Mesh.uasset"),
            "/Marceline/Mesh.uasset"
        );
    }

    #[test]
    fn reads_compressed_encrypted_ucas_chunk() {
        let tmp = std::env::temp_dir().join(format!("mvs_iostore_container_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let key = AesKey([0xA5u8; 32]);
        let plain_chunk = b"UE5 Zen Package payload for Marceline test 0123456789!";
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(plain_chunk).unwrap();
        let compressed = enc.finish().unwrap();

        let mut on_disk = compressed.clone();
        let padded = align16(on_disk.len());
        on_disk.resize(padded, 0);
        let cipher = Aes256::new((&key.0).into());
        for blk in on_disk.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(blk.into());
        }

        let cid = ChunkId::new(0xDEAD_BEEF, 0, ChunkType::ExportBundleData);
        let blk = CompressedBlock {
            offset: 0,
            compressed_size: compressed.len() as u32,
            uncompressed_size: plain_chunk.len() as u32,
            compression_method_index: 1,
        };
        let toc_bytes = build_synthetic_toc(
            cid,
            0,
            plain_chunk.len() as u64,
            &[blk],
            &["Zlib"],
            "Panda_Main/Characters/Marceline/character_marceline.uasset",
            Some(&key),
        );
        std::fs::write(tmp.join("pakchunk0-Windows.utoc"), &toc_bytes).unwrap();
        std::fs::write(tmp.join("pakchunk0-Windows.ucas"), &on_disk).unwrap();

        let set = IoStoreSet::open_dir(&tmp, Some(key), None).unwrap();
        assert_eq!(set.path_count(), 1);
        let got = set.read_path("/Game/Panda_Main/Characters/Marceline/character_marceline.uasset").unwrap();
        assert_eq!(got, plain_chunk);
        assert_eq!(set.read_chunk(cid).unwrap().unwrap(), plain_chunk);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
