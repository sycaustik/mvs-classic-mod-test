//! Shared UE5 binary primitives for native asset tails: `FStripDataFlags`, `FBoxSphereBounds` (LWC f64/f32),
//! `FBulkData` (inline or IoStore `BulkData` / `OptionalBulkData` / `MemoryMappedBulkData` chunk), and bulk arrays.

use crate::container::IoStoreSet;
use crate::global::{GlobalScriptObjects, MappedName};
use crate::toc::{ChunkId, ChunkType, Reader};
use crate::zen::ZenPackageHeader;
use crate::{IoStoreError, Result};

/// `EBulkDataFlags` bits used by UE5 IoStore cooked bulk data.
pub mod bulk_flags {
    pub const PAYLOAD_AT_END_OF_FILE: u32 = 0x0000_0001;
    pub const UNUSED: u32 = 0x0000_0020;
    pub const FORCE_INLINE_PAYLOAD: u32 = 0x0000_0040;
    pub const PAYLOAD_IN_SEPARATE_FILE: u32 = 0x0000_0100;
    pub const OPTIONAL_PAYLOAD: u32 = 0x0000_0800;
    pub const MEMORY_MAPPED_PAYLOAD: u32 = 0x0000_1000;
    pub const SIZE_64_BIT: u32 = 0x0000_2000;
    pub const DUPLICATE_NON_OPTIONAL_PAYLOAD: u32 = 0x0000_4000;
    pub const NO_OFFSET_FIXUP: u32 = 0x0001_0000;
}

/// 2-byte `FStripDataFlags`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StripFlags {
    pub global: u8,
    pub class: u8,
}

impl StripFlags {
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self { global: r.u8()?, class: r.u8()? })
    }

    pub fn editor_stripped(self) -> bool {
        (self.global & 1) != 0
    }

    pub fn av_stripped(self) -> bool {
        (self.global & 2) != 0
    }

    pub fn class_stripped(self, bit: u8) -> bool {
        (self.class & bit) != 0
    }
}

/// `FBoxSphereBounds` narrowed to `f32` (matches MVS Classic's `MVM1` bounds).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UeBoxSphereBounds {
    pub origin: [f32; 3],
    pub extent: [f32; 3],
    pub radius: f32,
}

impl UeBoxSphereBounds {
    pub(crate) fn read(r: &mut Reader<'_>, lwc_doubles: bool) -> Result<Self> {
        if lwc_doubles {
            Ok(Self {
                origin: [r.f64()? as f32, r.f64()? as f32, r.f64()? as f32],
                extent: [r.f64()? as f32, r.f64()? as f32, r.f64()? as f32],
                radius: r.f64()? as f32,
            })
        } else {
            Ok(Self {
                origin: [r.f32()?, r.f32()?, r.f32()?],
                extent: [r.f32()?, r.f32()?, r.f32()?],
                radius: r.f32()?,
            })
        }
    }
}

/// Parsed UE5 `FBulkData` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BulkDataHeader {
    pub flags: u32,
    pub element_count: i64,
    pub size_on_disk: i64,
    pub offset_in_file: i64,
}

/// Where a UE5 `FBulkData` payload lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BulkPlace {
    /// Stored directly inside the export stream (bytes already copied out).
    Inline(Vec<u8>),
    /// Stored in an IoStore chunk (`BulkData`, `OptionalBulkData`, or `MemoryMappedBulkData`) at `offset..offset+size`.
    Chunk { chunk_type: ChunkType, cooked_index: u16, offset: u64, size: usize, duplicate_offset: Option<u64> },
    /// Stored at the end of the owning `.uasset` Zen package chunk (`PAYLOAD_AT_END_OF_FILE` without separate file).
    EndOfPackage { offset_in_file: i64, size: usize },
    /// Empty / zero-byte payload.
    Empty,
}

/// Reads a UE5 `FBulkData` header (either a UE 5.2+ 4-byte `BulkDataMap` index or a legacy inline header) and any
/// inline payload bytes from `r`.
pub(crate) fn read_bulk_data(
    r: &mut Reader<'_>,
    pkg_hdr: Option<&ZenPackageHeader>,
) -> Result<(BulkDataHeader, BulkPlace)> {
    let mut from_map = None;
    if let Some(map) = pkg_hdr.map(|h| h.bulk_data_map.as_slice()).filter(|m| !m.is_empty()) {
        let idx = r.i32()?;
        if let Ok(ui) = usize::try_from(idx)
            && let Some(&entry) = map.get(ui)
        {
            let dup = ((entry.flags & bulk_flags::DUPLICATE_NON_OPTIONAL_PAYLOAD) != 0
                && entry.duplicate_serial_offset != u64::MAX)
                .then_some(entry.duplicate_serial_offset);
            from_map = Some((
                entry.flags,
                entry.serial_size as i64,
                entry.serial_size as i64,
                entry.serial_offset as i64,
                u16::from(entry.cooked_index),
                dup,
            ));
        } else {
            r.pos -= 4;
        }
    }

    let (flags, element_count, size_on_disk, offset_in_file, cooked_index, duplicate_offset) =
        if let Some(meta) = from_map {
            meta
        } else {
            let flags = r.u32()?;
            let (element_count, size_on_disk) = if (flags & bulk_flags::SIZE_64_BIT) != 0 {
                (r.i64()?, r.i64()?)
            } else {
                (i64::from(r.i32()?), i64::from(r.i32()?))
            };
            let offset_in_file = r.i64()?;
            let mut duplicate_offset = None;
            if (flags & bulk_flags::DUPLICATE_NON_OPTIONAL_PAYLOAD) != 0 {
                let dup_flags = r.u32()?;
                let _dup_size = if (dup_flags & bulk_flags::SIZE_64_BIT) != 0 { r.i64()? } else { i64::from(r.i32()?) };
                let dup_off = r.i64()?;
                duplicate_offset = u64::try_from(dup_off).ok();
            }
            (flags, element_count, size_on_disk, offset_in_file, 0u16, duplicate_offset)
        };

    let hdr = BulkDataHeader { flags, element_count, size_on_disk, offset_in_file };
    let size = usize::try_from(size_on_disk)
        .map_err(|_| IoStoreError::Format(format!("negative FBulkData size_on_disk {size_on_disk}")))?;
    if size == 0 || (flags & bulk_flags::UNUSED) != 0 {
        return Ok((hdr, BulkPlace::Empty));
    }

    let place = if (flags & bulk_flags::FORCE_INLINE_PAYLOAD) != 0 {
        let bytes = r.take(size)?.to_vec();
        BulkPlace::Inline(bytes)
    } else if (flags & bulk_flags::OPTIONAL_PAYLOAD) != 0 {
        let offset = u64::try_from(offset_in_file)
            .map_err(|_| IoStoreError::Format(format!("negative OptionalBulkData offset {offset_in_file}")))?;
        BulkPlace::Chunk { chunk_type: ChunkType::OptionalBulkData, cooked_index, offset, size, duplicate_offset }
    } else if (flags & bulk_flags::MEMORY_MAPPED_PAYLOAD) != 0 {
        let offset = u64::try_from(offset_in_file)
            .map_err(|_| IoStoreError::Format(format!("negative MemoryMappedBulkData offset {offset_in_file}")))?;
        BulkPlace::Chunk {
            chunk_type: ChunkType::MemoryMappedBulkData,
            cooked_index,
            offset,
            size,
            duplicate_offset: None,
        }
    } else if (flags & bulk_flags::PAYLOAD_IN_SEPARATE_FILE) != 0 {
        let offset = u64::try_from(offset_in_file)
            .map_err(|_| IoStoreError::Format(format!("negative BulkData offset {offset_in_file}")))?;
        BulkPlace::Chunk { chunk_type: ChunkType::BulkData, cooked_index, offset, size, duplicate_offset: None }
    } else if (flags & bulk_flags::PAYLOAD_AT_END_OF_FILE) == 0 {
        // Legacy inline fallback (neither separate file nor end-of-file).
        let bytes = r.take(size)?.to_vec();
        BulkPlace::Inline(bytes)
    } else {
        BulkPlace::EndOfPackage { offset_in_file, size }
    };

    Ok((hdr, place))
}

/// Materializes the payload bytes of a [`BulkPlace`], reading the companion IoStore bulk chunk for `package_id` when
/// needed.
pub fn resolve_bulk_bytes(place: &BulkPlace, package_id: u64, set: Option<&IoStoreSet>) -> Result<Vec<u8>> {
    resolve_bulk_bytes_in_pkg(place, package_id, set, None)
}

/// Materializes a [`BulkPlace`], also supporting `PAYLOAD_AT_END_OF_FILE` data stored inside the owning `.uasset`
/// chunk `pkg = Some((raw, hdr))`.
pub fn resolve_bulk_bytes_in_pkg(
    place: &BulkPlace,
    package_id: u64,
    set: Option<&IoStoreSet>,
    pkg: Option<(&[u8], &ZenPackageHeader)>,
) -> Result<Vec<u8>> {
    match place {
        BulkPlace::Empty => Ok(Vec::new()),
        BulkPlace::Inline(b) => Ok(b.clone()),
        BulkPlace::EndOfPackage { offset_in_file, size } => {
            if let Some((raw, hdr)) = pkg
                && let Some(start) = hdr.rebase_cooked_offset(*offset_in_file)
                && let Some(end) = start.checked_add(*size)
                && let Some(slice) = raw.get(start..end)
            {
                return Ok(slice.to_vec());
            }
            // Fallback: try external BulkData chunk if offset wasn't inside the owning package chunk.
            let offset = u64::try_from(*offset_in_file)
                .map_err(|_| IoStoreError::Format(format!("negative trailing bulk offset {offset_in_file}")))?;
            resolve_bulk_bytes_in_pkg(
                &BulkPlace::Chunk {
                    chunk_type: ChunkType::BulkData,
                    cooked_index: 0,
                    offset,
                    size: *size,
                    duplicate_offset: None,
                },
                package_id,
                set,
                None,
            )
        }
        BulkPlace::Chunk { chunk_type, cooked_index, offset, size, duplicate_offset } => {
            let set = set.ok_or_else(|| {
                IoStoreError::NotFound(format!("external {chunk_type:?} bulk chunk requires an open IoStoreSet"))
            })?;
            let (raw, use_offset, actual_type) =
                if let Some(raw) = set.read_chunk(ChunkId::new(package_id, *cooked_index, *chunk_type))? {
                    (raw, *offset, *chunk_type)
                } else if *chunk_type == ChunkType::OptionalBulkData
                    && let Some(dup_off) = *duplicate_offset
                    && let Some(raw) = set.read_chunk(ChunkId::new(package_id, *cooked_index, ChunkType::BulkData))?
                {
                    (raw, dup_off, ChunkType::BulkData)
                } else if *chunk_type == ChunkType::MemoryMappedBulkData
                    && let Some(raw) = set.read_chunk(ChunkId::new(package_id, *cooked_index, ChunkType::BulkData))?
                {
                    (raw, *offset, ChunkType::BulkData)
                } else {
                    return Err(IoStoreError::NotFound(format!(
                        "IoStore chunk {chunk_type:?} (idx {cooked_index}) for package {package_id:#018x}"
                    )));
                };
            if raw.len() == *size {
                return Ok(raw);
            }
            let start = use_offset as usize;
            let end =
                start.checked_add(*size).ok_or_else(|| IoStoreError::Format("bulk chunk slice overflow".into()))?;
            raw.get(start..end).map(|s| s.to_vec()).ok_or_else(|| {
                IoStoreError::Format(format!(
                    "{actual_type:?} chunk slice {start}..{end} out of bounds (chunk len {})",
                    raw.len()
                ))
            })
        }
    }
}

/// Reads an `FName` from a Zen package export stream.
pub(crate) fn read_fname(
    r: &mut Reader<'_>,
    hdr: &ZenPackageHeader,
    global: Option<&GlobalScriptObjects>,
) -> Result<String> {
    let raw_index = r.u32()?;
    let number = r.u32()?;
    MappedName { raw_index, number }
        .resolve(Some(&hdr.names), global.map(|g| &g.names))
        .ok_or_else(|| IoStoreError::Format(format!("FName index {raw_index:#x} (num {number}) out of range")))
}

/// Reads a `TArray::BulkSerialize` (`element_size: i32`, `count: i32`, `count * element_size` bytes).
pub(crate) fn read_bulk_array<'a>(
    r: &mut Reader<'a>,
    expected_elem_size: Option<usize>,
    what: &str,
) -> Result<(usize, usize, &'a [u8])> {
    let elem_size =
        usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{what}: negative bulk element size")))?;
    let count =
        usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{what}: negative bulk element count")))?;
    if let Some(exp) = expected_elem_size
        && elem_size != exp
        && count > 0
    {
        return Err(IoStoreError::Format(format!("{what}: element size {elem_size}, expected {exp}")));
    }
    let byte_len = elem_size
        .checked_mul(count)
        .ok_or_else(|| IoStoreError::Format(format!("{what}: bulk array size overflow")))?;
    let bytes = r.take(byte_len)?;
    Ok((elem_size, count, bytes))
}

/// Skips a `TArray<T>` where each element has fixed size `elem_bytes`.
pub(crate) fn skip_fixed_array(r: &mut Reader<'_>, elem_bytes: usize, what: &str) -> Result<()> {
    let count = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{what}: negative array count")))?;
    let bytes =
        count.checked_mul(elem_bytes).ok_or_else(|| IoStoreError::Format(format!("{what}: array size overflow")))?;
    r.skip(bytes)
}
