//! UE5 IoStore `.utoc` parser (`FIoStoreTocHeader` versions 1..=8, `FIoChunkId`, big-endian 40-bit
//! `FIoOffsetAndLength`, 40-bit LE compression blocks, compression method names, and `FIoDirectoryIndexResource`).

use std::collections::HashMap;
use std::path::Path;

use crate::compress::CompressionMethod;
use crate::crypto::{AesKey, looks_like_directory_index};
use crate::{IoStoreError, Result};

/// 16-byte magic at the start of every UE4.26+/UE5 `.utoc` file.
pub const TOC_MAGIC: &[u8; 16] = b"-==--==--==--==-";

/// `EIoContainerFlags` bits.
pub mod flags {
    pub const COMPRESSED: u8 = 1 << 0;
    pub const ENCRYPTED: u8 = 1 << 1;
    pub const SIGNED: u8 = 1 << 2;
    pub const INDEXED: u8 = 1 << 3;
    pub const ON_DEMAND: u8 = 1 << 4;
}

/// UE5 `EIoChunkType` (`Engine/Source/Runtime/Core/Public/IO/IoChunkId.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ChunkType {
    Invalid = 0,
    ExportBundleData = 1,
    BulkData = 2,
    OptionalBulkData = 3,
    MemoryMappedBulkData = 4,
    ScriptObjects = 5,
    ContainerHeader = 6,
    ExternalFile = 7,
    ShaderCodeLibrary = 8,
    ShaderCode = 9,
    PackageStoreEntry = 10,
    DerivedData = 11,
    EditorDerivedData = 12,
    PackageResource = 13,
    Other = 255,
}

impl From<u8> for ChunkType {
    fn from(v: u8) -> Self {
        match v {
            0 => Self::Invalid,
            1 => Self::ExportBundleData,
            2 => Self::BulkData,
            3 => Self::OptionalBulkData,
            4 => Self::MemoryMappedBulkData,
            5 => Self::ScriptObjects,
            6 => Self::ContainerHeader,
            7 => Self::ExternalFile,
            8 => Self::ShaderCodeLibrary,
            9 => Self::ShaderCode,
            10 => Self::PackageStoreEntry,
            11 => Self::DerivedData,
            12 => Self::EditorDerivedData,
            13 => Self::PackageResource,
            _ => Self::Other,
        }
    }
}

/// 12-byte `FIoChunkId`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChunkId {
    pub id: u64,
    pub index: u16,
    pub raw_type: u8,
}

impl ChunkId {
    pub fn new(id: u64, index: u16, kind: ChunkType) -> Self {
        Self { id, index, raw_type: kind as u8 }
    }

    pub fn kind(self) -> ChunkType {
        ChunkType::from(self.raw_type)
    }
}

/// 10-byte `FIoOffsetAndLength` (big-endian 40-bit offset and 40-bit length in uncompressed container space).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OffsetAndLength {
    pub offset: u64,
    pub length: u64,
}

/// 12-byte `FIoStoreTocCompressedBlockEntry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressedBlock {
    /// 40-bit byte offset in the `.ucas` partition space.
    pub offset: u64,
    /// 24-bit compressed byte length (before AES 16-byte alignment).
    pub compressed_size: u32,
    /// 24-bit uncompressed byte length.
    pub uncompressed_size: u32,
    /// 0 = uncompressed; `1..=N` indexes `compression_methods[idx - 1]`.
    pub compression_method_index: u8,
}

/// Parsed 144-byte `FIoStoreTocHeader`.
#[derive(Clone, Debug)]
pub struct TocHeader {
    pub version: u8,
    pub header_size: u32,
    pub entry_count: u32,
    pub compressed_block_entry_count: u32,
    pub compressed_block_entry_size: u32,
    pub compression_method_name_count: u32,
    pub compression_method_name_length: u32,
    pub compression_block_size: u32,
    pub directory_index_size: u32,
    pub partition_count: u32,
    pub container_id: u64,
    pub encryption_key_guid: [u8; 16],
    pub container_flags: u8,
    pub perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub chunks_without_perfect_hash_count: u32,
}

impl TocHeader {
    pub fn is_encrypted(&self) -> bool {
        (self.container_flags & flags::ENCRYPTED) != 0
    }

    pub fn is_signed(&self) -> bool {
        (self.container_flags & flags::SIGNED) != 0
    }

    pub fn is_indexed(&self) -> bool {
        (self.container_flags & flags::INDEXED) != 0
    }

    pub fn is_compressed(&self) -> bool {
        (self.container_flags & flags::COMPRESSED) != 0
    }
}

/// Decoded `.utoc` container table of contents.
#[derive(Clone, Debug)]
pub struct Toc {
    pub header: TocHeader,
    pub chunk_ids: Vec<ChunkId>,
    pub chunk_by_id: HashMap<ChunkId, usize>,
    pub offset_lengths: Vec<OffsetAndLength>,
    pub blocks: Vec<CompressedBlock>,
    pub compression_method_names: Vec<String>,
    pub compression_methods: Vec<CompressionMethod>,
    /// Mount point from `FIoDirectoryIndexResource`, if indexed and decrypted.
    pub mount_point: Option<String>,
    /// Virtual file paths (`<mount_point><rel>`) mapped to TOC entry index.
    pub files: Vec<(String, u32)>,
    /// True when the directory index was encrypted and no valid key was supplied to decrypt it.
    pub directory_index_locked: bool,
    /// Raw encrypted `FIoDirectoryIndexResource` bytes captured when `directory_index_locked` is true.
    pub encrypted_directory_index: Option<Vec<u8>>,
}

impl Toc {
    pub fn open(path: &Path, key: Option<&AesKey>) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| IoStoreError::Io(path.to_path_buf(), e))?;
        Self::parse(&bytes, key).map_err(|e| match e {
            IoStoreError::Format(m) => IoStoreError::Format(format!("{}: {m}", path.display())),
            other => other,
        })
    }

    pub fn parse(data: &[u8], key: Option<&AesKey>) -> Result<Self> {
        let mut r = Reader::new(data);
        let magic = r.take(16)?;
        if magic != TOC_MAGIC {
            return Err(IoStoreError::Format("bad .utoc magic (not an IoStore TOC)".into()));
        }
        let version = r.u8()?;
        let _reserved0 = r.u8()?;
        let _reserved1 = r.u16()?;
        let header_size = r.u32()?;
        if header_size < 144 || (header_size as usize) > data.len() {
            return Err(IoStoreError::Format(format!("invalid toc_header_size {header_size}")));
        }
        let entry_count = r.u32()?;
        let compressed_block_entry_count = r.u32()?;
        let compressed_block_entry_size = r.u32()?;
        let compression_method_name_count = r.u32()?;
        let compression_method_name_length = r.u32()?;
        let compression_block_size = r.u32()?;
        let directory_index_size = r.u32()?;
        let partition_count = r.u32()?;
        let container_id = r.u64()?;
        let mut encryption_key_guid = [0u8; 16];
        encryption_key_guid.copy_from_slice(r.take(16)?);
        let container_flags = r.u8()?;
        let _reserved3 = r.u8()?;
        let _reserved4 = r.u16()?;
        let perfect_hash_seeds_count = r.u32()?;
        let partition_size = r.u64()?;
        let chunks_without_perfect_hash_count = r.u32()?;
        let _reserved7 = r.u32()?;
        let _reserved8 = r.take(40)?;

        let header = TocHeader {
            version,
            header_size,
            entry_count,
            compressed_block_entry_count,
            compressed_block_entry_size,
            compression_method_name_count,
            compression_method_name_length,
            compression_block_size,
            directory_index_size,
            partition_count,
            container_id,
            encryption_key_guid,
            container_flags,
            perfect_hash_seeds_count,
            partition_size,
            chunks_without_perfect_hash_count,
        };

        r.pos = header_size as usize;

        // 1. Chunk IDs (12 bytes each)
        let n_entries = entry_count as usize;
        let mut chunk_ids = Vec::with_capacity(n_entries);
        let mut chunk_by_id = HashMap::with_capacity(n_entries);
        for i in 0..n_entries {
            let b = r.take(12)?;
            let id = u64::from_le_bytes(b[0..8].try_into().unwrap());
            let index = u16::from_le_bytes([b[8], b[9]]);
            let raw_type = b[11];
            let cid = ChunkId { id, index, raw_type };
            chunk_ids.push(cid);
            chunk_by_id.insert(cid, i);
        }

        // 2. Chunk offsets & lengths (10 bytes each, big-endian 40-bit values!)
        let mut offset_lengths = Vec::with_capacity(n_entries);
        for _ in 0..n_entries {
            let b = r.take(10)?;
            let offset = read_be40(&b[0..5]);
            let length = read_be40(&b[5..10]);
            offset_lengths.push(OffsetAndLength { offset, length });
        }

        // 3. Perfect hash seeds & overflow list (v4 / v5+)
        if version >= 4 {
            let seed_bytes = (perfect_hash_seeds_count as usize)
                .checked_mul(4)
                .ok_or_else(|| IoStoreError::Format("perfect hash seeds overflow".into()))?;
            r.skip(seed_bytes)?;
            if version >= 5 {
                let ov_bytes = (chunks_without_perfect_hash_count as usize)
                    .checked_mul(4)
                    .ok_or_else(|| IoStoreError::Format("overflow chunks overflow".into()))?;
                r.skip(ov_bytes)?;
            }
        }

        // 4. Compression blocks (12 bytes each by default)
        if compressed_block_entry_size != 12 {
            return Err(IoStoreError::Format(format!(
                "unsupported compressed_block_entry_size {compressed_block_entry_size} (expected 12)"
            )));
        }
        let n_blocks = compressed_block_entry_count as usize;
        let mut blocks = Vec::with_capacity(n_blocks);
        for _ in 0..n_blocks {
            let b = r.take(12)?;
            let offset = read_le40(&b[0..5]);
            let compressed_size = read_le24(&b[5..8]);
            let uncompressed_size = read_le24(&b[8..11]);
            let compression_method_index = b[11];
            blocks.push(CompressedBlock { offset, compressed_size, uncompressed_size, compression_method_index });
        }

        // 5. Compression method names
        let name_len = compression_method_name_length as usize;
        let mut compression_method_names = Vec::with_capacity(compression_method_name_count as usize);
        let mut compression_methods = Vec::with_capacity(compression_method_name_count as usize);
        for _ in 0..compression_method_name_count {
            let raw = r.take(name_len)?;
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            let name = String::from_utf8_lossy(&raw[..end]).into_owned();
            compression_methods.push(CompressionMethod::from_name(&name));
            compression_method_names.push(name);
        }

        // 6. Optional signatures
        if header.is_signed() {
            let hash_size = r.i32()?;
            if hash_size < 0 {
                return Err(IoStoreError::Format(format!("negative signature hash_size {hash_size}")));
            }
            let hs = hash_size as usize;
            r.skip(hs)?; // toc signature
            r.skip(hs)?; // block signature
            r.skip(n_blocks.checked_mul(20).ok_or_else(|| IoStoreError::Format("block sigs overflow".into()))?)?;
        }

        // 7. Optional directory index
        let mut mount_point = None;
        let mut files = Vec::new();
        let mut directory_index_locked = false;
        let mut encrypted_directory_index = None;
        if header.is_indexed() && directory_index_size > 0 {
            let mut dir_buf = r.take(directory_index_size as usize)?.to_vec();
            if header.is_encrypted() {
                if let Some(k) = key {
                    k.decrypt_ecb(&mut dir_buf)?;
                    if !looks_like_directory_index(&dir_buf) {
                        return Err(IoStoreError::Crypto(
                            "AES key did not decrypt the .utoc directory index cleanly".into(),
                        ));
                    }
                    let (mp, parsed) = parse_directory_index(&dir_buf)?;
                    mount_point = Some(mp);
                    files = parsed;
                } else {
                    directory_index_locked = true;
                    encrypted_directory_index = Some(dir_buf);
                }
            } else {
                let (mp, parsed) = parse_directory_index(&dir_buf)?;
                mount_point = Some(mp);
                files = parsed;
            }
        }

        Ok(Toc {
            header,
            chunk_ids,
            chunk_by_id,
            offset_lengths,
            blocks,
            compression_method_names,
            compression_methods,
            mount_point,
            files,
            directory_index_locked,
            encrypted_directory_index,
        })
    }

    /// Returns the compression method and name for a block's `compression_method_index`.
    pub fn block_method(&self, idx: u8) -> Result<(CompressionMethod, &str)> {
        if idx == 0 {
            return Ok((CompressionMethod::None, "None"));
        }
        let i = (idx - 1) as usize;
        let m = *self
            .compression_methods
            .get(i)
            .ok_or_else(|| IoStoreError::Format(format!("compression method index {idx} out of range")))?;
        let name = self.compression_method_names.get(i).map_or("?", String::as_str);
        Ok((m, name))
    }
}

/// Returns true if decrypted bytes parse as a valid UE5 `FIoDirectoryIndexResource`.
pub fn verify_directory_index(buf: &[u8]) -> bool {
    looks_like_directory_index(buf) && parse_directory_index(buf).is_ok()
}

struct DirEntry {
    name: u32,
    first_child: u32,
    next_sibling: u32,
    first_file: u32,
}

struct FileEntry {
    name: u32,
    next_file: u32,
    user_data: u32,
}

fn parse_directory_index(buf: &[u8]) -> Result<(String, Vec<(String, u32)>)> {
    let mut r = Reader::new(buf);
    let mount_point = r.fstring()?;
    let dir_count = r.u32()? as usize;
    let mut dirs = Vec::with_capacity(dir_count);
    for _ in 0..dir_count {
        dirs.push(DirEntry { name: r.u32()?, first_child: r.u32()?, next_sibling: r.u32()?, first_file: r.u32()? });
    }
    let file_count = r.u32()? as usize;
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        files.push(FileEntry { name: r.u32()?, next_file: r.u32()?, user_data: r.u32()? });
    }
    let str_count = r.u32()? as usize;
    let mut strings = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        strings.push(r.fstring()?);
    }

    let mut out = Vec::with_capacity(file_count);
    if !dirs.is_empty() {
        walk_dir(&dirs, &files, &strings, 0, &mount_point, &mut out);
    }
    Ok((mount_point, out))
}

fn walk_dir(
    dirs: &[DirEntry],
    files: &[FileEntry],
    strings: &[String],
    dir_idx: u32,
    prefix: &str,
    out: &mut Vec<(String, u32)>,
) {
    const NONE: u32 = u32::MAX;
    let mut cur = dir_idx;
    while cur != NONE {
        let Some(d) = dirs.get(cur as usize) else { break };
        let path = if d.name == NONE {
            prefix.to_owned()
        } else if let Some(seg) = strings.get(d.name as usize) {
            if prefix.ends_with('/') || prefix.is_empty() {
                format!("{prefix}{seg}/")
            } else {
                format!("{prefix}/{seg}/")
            }
        } else {
            prefix.to_owned()
        };

        let mut fidx = d.first_file;
        while fidx != NONE {
            let Some(f) = files.get(fidx as usize) else { break };
            if let Some(name) = strings.get(f.name as usize) {
                let full = if path.ends_with('/') || path.is_empty() {
                    format!("{path}{name}")
                } else {
                    format!("{path}/{name}")
                };
                out.push((full, f.user_data));
            }
            fidx = f.next_file;
        }

        if d.first_child != NONE {
            walk_dir(dirs, files, strings, d.first_child, &path, out);
        }
        cur = d.next_sibling;
    }
}

fn read_be40(b: &[u8]) -> u64 {
    ((b[0] as u64) << 32) | ((b[1] as u64) << 24) | ((b[2] as u64) << 16) | ((b[3] as u64) << 8) | (b[4] as u64)
}

fn read_le40(b: &[u8]) -> u64 {
    (b[0] as u64) | ((b[1] as u64) << 8) | ((b[2] as u64) << 16) | ((b[3] as u64) << 24) | ((b[4] as u64) << 32)
}

fn read_le24(b: &[u8]) -> u32 {
    (b[0] as u32) | ((b[1] as u32) << 8) | ((b[2] as u32) << 16)
}

/// Bounds-checked little-endian binary reader.
pub(crate) struct Reader<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or_else(|| IoStoreError::Format("offset overflow".into()))?;
        if end > self.data.len() {
            return Err(IoStoreError::Format(format!(
                "unexpected EOF at {} (need {n}, len {})",
                self.pos,
                self.data.len()
            )));
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub(crate) fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n)?;
        Ok(())
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub(crate) fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    pub(crate) fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub(crate) fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub(crate) fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(crate) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub(crate) fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub(crate) fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(crate) fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub(crate) fn bool_u8(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    pub(crate) fn bool_u32(&mut self) -> Result<bool> {
        Ok(self.u32()? != 0)
    }

    pub(crate) fn fstring(&mut self) -> Result<String> {
        let len = self.i32()?;
        if len == 0 {
            return Ok(String::new());
        }
        if len > 0 {
            let raw = self.take(len as usize)?;
            let end = raw.strip_suffix(&[0]).unwrap_or(raw);
            Ok(String::from_utf8_lossy(end).into_owned())
        } else {
            let chars = len.unsigned_abs() as usize;
            let byte_len =
                chars.checked_mul(2).ok_or_else(|| IoStoreError::Format("FString length overflow".into()))?;
            let raw = self.take(byte_len)?;
            let mut u16s: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
            if u16s.last() == Some(&0) {
                u16s.pop();
            }
            Ok(String::from_utf16_lossy(&u16s))
        }
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use aes::Aes256;
    use aes::cipher::{BlockEncrypt, KeyInit};

    use super::*;

    pub(crate) fn write_be40(out: &mut Vec<u8>, v: u64) {
        out.extend_from_slice(&[
            ((v >> 32) & 0xFF) as u8,
            ((v >> 24) & 0xFF) as u8,
            ((v >> 16) & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            (v & 0xFF) as u8,
        ]);
    }

    pub(crate) fn write_le40(out: &mut Vec<u8>, v: u64) {
        out.extend_from_slice(&[
            (v & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            ((v >> 16) & 0xFF) as u8,
            ((v >> 24) & 0xFF) as u8,
            ((v >> 32) & 0xFF) as u8,
        ]);
    }

    pub(crate) fn write_le24(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&[(v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8]);
    }

    pub(crate) fn write_fstring(out: &mut Vec<u8>, s: &str) {
        let len = (s.len() + 1) as i32;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    /// Builds a valid synthetic UE5 v5 `.utoc` with one directory and one file for unit tests.
    pub(crate) fn build_synthetic_toc(
        chunk_id: ChunkId,
        offset: u64,
        length: u64,
        blocks: &[CompressedBlock],
        methods: &[&str],
        file_name: &str,
        key: Option<&AesKey>,
    ) -> Vec<u8> {
        let mut dir_idx = Vec::new();
        write_fstring(&mut dir_idx, "../../../MultiVersus/Content/");
        // 1 root dir entry (name=NONE, first_child=NONE, next_sibling=NONE, first_file=0)
        dir_idx.extend_from_slice(&1u32.to_le_bytes());
        for v in [u32::MAX, u32::MAX, u32::MAX, 0u32] {
            dir_idx.extend_from_slice(&v.to_le_bytes());
        }
        // 1 file entry (name=0, next_file=NONE, user_data=0)
        dir_idx.extend_from_slice(&1u32.to_le_bytes());
        for v in [0u32, u32::MAX, 0u32] {
            dir_idx.extend_from_slice(&v.to_le_bytes());
        }
        // 1 string
        dir_idx.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut dir_idx, file_name);

        let mut cflags = flags::INDEXED;
        if !methods.is_empty() {
            cflags |= flags::COMPRESSED;
        }
        if let Some(k) = key {
            cflags |= flags::ENCRYPTED;
            let rem = dir_idx.len() % 16;
            if rem != 0 {
                dir_idx.resize(dir_idx.len() + (16 - rem), 0);
            }
            let cipher = Aes256::new((&k.0).into());
            for chunk in dir_idx.as_chunks_mut::<16>().0 {
                cipher.encrypt_block(chunk.into());
            }
        }

        let mut out = Vec::new();
        out.extend_from_slice(TOC_MAGIC);
        out.push(5); // version = PerfectHashWithOverflow
        out.push(0);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&144u32.to_le_bytes()); // header size
        out.extend_from_slice(&1u32.to_le_bytes()); // entry count
        out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
        out.extend_from_slice(&12u32.to_le_bytes());
        out.extend_from_slice(&(methods.len() as u32).to_le_bytes());
        out.extend_from_slice(&32u32.to_le_bytes());
        out.extend_from_slice(&65536u32.to_le_bytes()); // block size
        out.extend_from_slice(&(dir_idx.len() as u32).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes()); // partition count
        out.extend_from_slice(&1u64.to_le_bytes()); // container id
        out.extend_from_slice(&[0u8; 16]); // guid
        out.push(cflags);
        out.push(0);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // seeds
        out.extend_from_slice(&(1024u64 * 1024u64).to_le_bytes()); // partition size
        out.extend_from_slice(&0u32.to_le_bytes()); // overflow
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 40]);
        assert_eq!(out.len(), 144);

        // ChunkId
        out.extend_from_slice(&chunk_id.id.to_le_bytes());
        out.extend_from_slice(&chunk_id.index.to_le_bytes());
        out.push(0);
        out.push(chunk_id.raw_type);

        // OffsetAndLength
        write_be40(&mut out, offset);
        write_be40(&mut out, length);

        // Blocks
        for b in blocks {
            write_le40(&mut out, b.offset);
            write_le24(&mut out, b.compressed_size);
            write_le24(&mut out, b.uncompressed_size);
            out.push(b.compression_method_index);
        }

        // Method names
        for m in methods {
            let mut slot = [0u8; 32];
            slot[..m.len()].copy_from_slice(m.as_bytes());
            out.extend_from_slice(&slot);
        }

        // Directory index
        out.extend_from_slice(&dir_idx);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::build_synthetic_toc;
    use super::*;

    #[test]
    fn parses_plain_and_encrypted_utoc() {
        let cid = ChunkId::new(0x1234_5678_9ABC_DEF0, 0, ChunkType::ExportBundleData);
        let blk =
            CompressedBlock { offset: 0, compressed_size: 16, uncompressed_size: 20, compression_method_index: 1 };

        let plain = build_synthetic_toc(cid, 0, 20, &[blk], &["Zlib"], "character_marceline.uasset", None);
        let toc = Toc::parse(&plain, None).unwrap();
        assert_eq!(toc.header.version, 5);
        assert_eq!(toc.files, vec![("../../../MultiVersus/Content/character_marceline.uasset".into(), 0)]);
        assert_eq!(toc.offset_lengths[0], OffsetAndLength { offset: 0, length: 20 });
        assert_eq!(toc.block_method(1).unwrap(), (CompressionMethod::Zlib, "Zlib"));

        let key = AesKey([0x77u8; 32]);
        let enc = build_synthetic_toc(cid, 0, 20, &[blk], &["Zstd"], "character_marceline.uasset", Some(&key));
        // Without key, header parses and marks directory_index_locked.
        let locked = Toc::parse(&enc, None).unwrap();
        assert!(locked.directory_index_locked);
        assert!(locked.files.is_empty());
        // With right key, directory index decrypts cleanly.
        let unlocked = Toc::parse(&enc, Some(&key)).unwrap();
        assert!(!unlocked.directory_index_locked);
        assert_eq!(unlocked.files.len(), 1);
        // With wrong key, returns Crypto error.
        let wrong = AesKey([0x88u8; 32]);
        assert!(Toc::parse(&enc, Some(&wrong)).is_err());
    }
}
