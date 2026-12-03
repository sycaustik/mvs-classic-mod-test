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
    /// `FPackageId` (`ChunkId.id` for `ExportBundleData`) -> UE package path without `.uasset`/`.umap` extension.
    package_paths: std::collections::HashMap<u64, String>,
    /// `FPackageId` -> ordered `ImportedPackages` list decoded from `FIoContainerHeader` chunks.
    package_imports: std::collections::HashMap<u64, Vec<u64>>,
    /// Detected `FIoContainerHeader` version(s) if parsed.
    pub container_header_versions: Vec<u32>,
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
        let mut package_paths = std::collections::HashMap::new();
        let mut package_imports = std::collections::HashMap::new();
        let mut container_header_versions = Vec::new();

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
                if let Some(cid) = c.toc.chunk_ids.get(*entry_idx as usize)
                    && cid.kind() == ChunkType::ExportBundleData
                {
                    let pkg_path = strip_package_ext(&norm);
                    package_paths.insert(cid.id, pkg_path.to_owned());
                }
                let low = norm.to_ascii_lowercase();
                if let Some(old_key) = lower.insert(low, norm.clone())
                    && old_key != norm
                {
                    paths.shift_remove(&old_key);
                }
                paths.insert(norm, (cidx, *entry_idx));
            }
            if !c.toc.directory_index_locked
                && let Ok(Some((_, hdr_bytes))) = c.read_first_of_type(ChunkType::ContainerHeader)
                && let Some((ver, imps)) = parse_container_header_imports(&hdr_bytes)
            {
                container_header_versions.push(ver);
                package_imports.extend(imps);
            }
            containers.push(c);
        }

        Ok(Self {
            paks_dir: paks_dir.to_path_buf(),
            global,
            containers,
            paths,
            lower,
            package_paths,
            package_imports,
            container_header_versions,
        })
    }

    /// Every indexed virtual path across all mounted containers.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.paths.keys().map(String::as_str)
    }

    pub fn path_count(&self) -> usize {
        self.paths.len()
    }

    /// Resolves a UE5 `FPackageId` (`ChunkId.id`) to its UE package path (without `.uasset`/`.umap`).
    pub fn package_path(&self, package_id: u64) -> Option<&str> {
        self.package_paths.get(&package_id).map(String::as_str)
    }

    /// Returns the ordered `ImportedPackages` list decoded from `FIoContainerHeader` for `package_id`.
    pub fn imported_packages(&self, package_id: u64) -> Option<&[u64]> {
        self.package_imports.get(&package_id).map(Vec::as_slice)
    }

    /// Number of packages with `FIoContainerHeader` import tables loaded.
    pub fn container_header_package_count(&self) -> usize {
        self.package_imports.len()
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

fn strip_package_ext(path: &str) -> &str {
    for ext in [".uasset", ".umap"] {
        if path.len() > ext.len() && path[path.len() - ext.len()..].eq_ignore_ascii_case(ext) {
            return &path[..path.len() - ext.len()];
        }
    }
    path
}

/// Parses UE5 `FIoContainerHeader` (`Signature = 0x496f436e`) to recover each package's ordered `ImportedPackages`
/// (`FPackageId` list), used by UE 5.0–5.2 Zen packages to resolve `PackageImport` indices.
fn parse_container_header_imports(data: &[u8]) -> Option<(u32, std::collections::HashMap<u64, Vec<u64>>)> {
    const SIGNATURE: u32 = 0x496F_436E;
    if data.len() < 24 {
        return None;
    }
    let sig = u32::from_le_bytes(data[0..4].try_into().ok()?);
    if sig != SIGNATURE {
        return None;
    }
    let version = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let _container_id = u64::from_le_bytes(data[8..16].try_into().ok()?);

    // Some pre-OptionalSegmentPackages builds store a leading `uint32 PackageCount` before `PackageIds`.
    let try_at = |start: usize| -> Option<(Vec<u64>, &[u8])> {
        let count = usize::try_from(i32::from_le_bytes(data.get(start..start + 4)?.try_into().ok()?)).ok()?;
        let ids_end = start + 4 + count.checked_mul(8)?;
        let ids_slice = data.get(start + 4..ids_end)?;
        let store_len = usize::try_from(i32::from_le_bytes(data.get(ids_end..ids_end + 4)?.try_into().ok()?)).ok()?;
        let store_slice = data.get(ids_end + 4..ids_end + 4 + store_len)?;
        if count > 0 && store_len < count * 16 {
            return None;
        }
        let ids: Vec<u64> = ids_slice.as_chunks::<8>().0.iter().map(|&c| u64::from_le_bytes(c)).collect();
        Some((ids, store_slice))
    };

    let (pkg_ids, store_entries) = try_at(16).or_else(|| try_at(20))?;
    if pkg_ids.is_empty() {
        return Some((version, std::collections::HashMap::new()));
    }

    // Self-validate `FFilePackageStoreEntry` stride & `ImportedPackages` field offset:
    // - v0..=v2: ExportCount(4), ExportBundleCount(4), ImportedPackages(8), ShaderMapHashes(8) -> (stride 24, off 8)
    // - v3 (NoExportInfo): ImportedPackages(8), ShaderMapHashes(8) -> (stride 16, off 0)
    // - older/padded: (stride 32, off 16)
    let candidates: [(usize, usize); 3] =
        if version >= 3 { [(16, 0), (24, 8), (32, 16)] } else { [(24, 8), (16, 0), (32, 16)] };

    for (stride, imp_off) in candidates {
        let Some(table_bytes) = pkg_ids.len().checked_mul(stride) else { continue };
        if table_bytes > store_entries.len() {
            continue;
        }
        let check_n = pkg_ids.len().min(512);
        let mut valid = true;
        let mut non_empty = 0usize;
        for i in 0..check_n {
            let field_pos = i * stride + imp_off;
            let num = i32::from_le_bytes(store_entries[field_pos..field_pos + 4].try_into().unwrap());
            let rel = i32::from_le_bytes(store_entries[field_pos + 4..field_pos + 8].try_into().unwrap());
            if !(0..=65536).contains(&num) {
                valid = false;
                break;
            }
            if num > 0 {
                non_empty += 1;
                let Ok(abs) = usize::try_from((field_pos as i64) + i64::from(rel)) else {
                    valid = false;
                    break;
                };
                if abs < table_bytes || abs.checked_add((num as usize) * 8).is_none_or(|e| e > store_entries.len()) {
                    valid = false;
                    break;
                }
            }
        }
        if !valid || (pkg_ids.len() > 8 && non_empty == 0) {
            continue;
        }

        let mut map = std::collections::HashMap::with_capacity(pkg_ids.len());
        for (i, &pkg_id) in pkg_ids.iter().enumerate() {
            let field_pos = i * stride + imp_off;
            let num = i32::from_le_bytes(store_entries[field_pos..field_pos + 4].try_into().unwrap());
            let rel = i32::from_le_bytes(store_entries[field_pos + 4..field_pos + 8].try_into().unwrap());
            if num <= 0 {
                continue;
            }
            let Ok(abs) = usize::try_from((field_pos as i64) + i64::from(rel)) else { continue };
            let Some(end) = abs.checked_add((num as usize) * 8) else { continue };
            let Some(slice) = store_entries.get(abs..end) else { continue };
            let imps: Vec<u64> = slice.as_chunks::<8>().0.iter().map(|&c| u64::from_le_bytes(c)).collect();
            map.insert(pkg_id, imps);
        }
        return Some((version, map));
    }
    None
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

    #[test]
    fn parses_ue5_container_header_package_imports() {
        // Build a synthetic FIoContainerHeader v2 (stride 24, ImportedPackages at +8) with 2 packages.
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&0x496F_436Eu32.to_le_bytes()); // Signature
        hdr.extend_from_slice(&2u32.to_le_bytes()); // Version = OptionalSegmentPackages
        hdr.extend_from_slice(&0xCAFEu64.to_le_bytes()); // ContainerId
        // PackageIds: [0x1111, 0x2222]
        hdr.extend_from_slice(&2i32.to_le_bytes());
        hdr.extend_from_slice(&0x1111u64.to_le_bytes());
        hdr.extend_from_slice(&0x2222u64.to_le_bytes());
        // StoreEntries: 2 * 24 = 48 bytes header table + 2 * 8 = 16 bytes imported IDs payload (total 64 bytes)
        let mut entries = Vec::new();
        // Entry 0 (0x1111): imports [0xAAAA, 0xBBBB] at offset 48 (relative to field at byte 8 => +40)
        entries.extend_from_slice(&1i32.to_le_bytes()); // ExportCount
        entries.extend_from_slice(&1i32.to_le_bytes()); // ExportBundleCount
        entries.extend_from_slice(&2i32.to_le_bytes()); // ImportedPackages.num
        entries.extend_from_slice(&40i32.to_le_bytes()); // offset from byte 8 -> byte 48
        entries.extend_from_slice(&0i32.to_le_bytes()); // ShaderMapHashes.num
        entries.extend_from_slice(&0i32.to_le_bytes());
        // Entry 1 (0x2222): 0 imports
        entries.extend_from_slice(&[0u8; 24]);
        // Payload at offset 48
        entries.extend_from_slice(&0xAAAAu64.to_le_bytes());
        entries.extend_from_slice(&0xBBBBu64.to_le_bytes());

        hdr.extend_from_slice(&(entries.len() as i32).to_le_bytes());
        hdr.extend_from_slice(&entries);

        let (ver, map) = parse_container_header_imports(&hdr).unwrap();
        assert_eq!(ver, 2);
        assert_eq!(map.get(&0x1111).map(Vec::as_slice), Some(&[0xAAAAu64, 0xBBBBu64][..]));
        assert!(!map.contains_key(&0x2222));
    }
}
