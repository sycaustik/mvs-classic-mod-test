//! UE5 `global.utoc` global name batch (`FNameBatchLoader`) and script object table (`FScriptObjectEntry`), used by
//! Zen packages to resolve script class imports such as `/Script/MultiVersus.CharacterData`.

use std::collections::HashMap;

use crate::container::IoStoreContainer;
use crate::toc::{ChunkType, Reader};
use crate::{IoStoreError, Result};

/// Packed 8-byte UE5 `FMappedName` (index with top 2 bits storing `EType`, plus instance number).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MappedName {
    pub raw_index: u32,
    pub number: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MappedNameType {
    Package = 0,
    Container = 1,
    Global = 2,
}

impl MappedName {
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self { raw_index: r.u32()?, number: r.u32()? })
    }

    pub fn kind(self) -> MappedNameType {
        match self.raw_index >> 30 {
            0 => MappedNameType::Package,
            1 => MappedNameType::Container,
            _ => MappedNameType::Global,
        }
    }

    pub fn index(self) -> usize {
        (self.raw_index & 0x3FFF_FFFF) as usize
    }

    /// Formats the name using `pkg_names` (for package-local names) or `global_names` (for global names).
    pub fn resolve(&self, pkg_names: Option<&NameBatch>, global_names: Option<&NameBatch>) -> Option<String> {
        let base = match self.kind() {
            MappedNameType::Package => pkg_names.and_then(|n| n.get(self.index())),
            MappedNameType::Global | MappedNameType::Container => global_names.and_then(|n| n.get(self.index())),
        }?;
        if self.number == 0 { Some(base.to_owned()) } else { Some(format!("{base}_{}", self.number - 1)) }
    }
}

/// 8-byte UE5 `FPackageObjectIndex` (top 2 bits select Export / ScriptImport / PackageImport / Null).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PackageObjectIndex(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectIndexKind {
    Export(usize),
    ScriptImport(u64),
    PackageImport { imported_package_index: u32, imported_public_export_hash_index: u32 },
    Null,
}

impl PackageObjectIndex {
    pub const NULL: Self = Self(u64::MAX);

    pub fn kind(self) -> ObjectIndexKind {
        match self.0 >> 62 {
            0 => ObjectIndexKind::Export((self.0 & ((1u64 << 62) - 1)) as usize),
            1 => ObjectIndexKind::ScriptImport(self.0),
            2 => {
                let raw = self.0 & ((1u64 << 62) - 1);
                ObjectIndexKind::PackageImport {
                    imported_package_index: (raw & 0xFFFF_FFFF) as u32,
                    imported_public_export_hash_index: (raw >> 32) as u32,
                }
            }
            _ => ObjectIndexKind::Null,
        }
    }

    pub fn is_null(self) -> bool {
        (self.0 >> 62) == 3
    }
}

/// UE5 `FNameBatchLoader` serialized name table (used in both `global.utoc` and every Zen package header).
#[derive(Clone, Debug, Default)]
pub struct NameBatch {
    pub names: Vec<String>,
}

impl NameBatch {
    pub fn get(&self, idx: usize) -> Option<&str> {
        self.names.get(idx).map(String::as_str)
    }

    /// Parses an `FNameBatchLoader` stream starting at `r.pos`.
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self> {
        let num_names = r.u32()? as usize;
        if num_names == 0 {
            return Ok(Self { names: Vec::new() });
        }
        let num_string_bytes = r.u32()? as usize;
        let _hash_version = r.u64()?;
        // Skip CityHash64 hashes (8 bytes per name).
        let hash_bytes =
            num_names.checked_mul(8).ok_or_else(|| IoStoreError::Format("name batch hash overflow".into()))?;
        r.skip(hash_bytes)?;

        // Read 2-byte BIG-ENDIAN FSerializedNameHeader per name: bit 15 = UTF-16, bits 0..15 = char count.
        let header_bytes =
            r.take(num_names.checked_mul(2).ok_or_else(|| IoStoreError::Format("name headers overflow".into()))?)?;
        let str_bytes = r.take(num_string_bytes)?;

        let mut names = Vec::with_capacity(num_names);
        let mut cursor = 0usize;
        for h in header_bytes.as_chunks::<2>().0 {
            let is_utf16 = (h[0] & 0x80) != 0;
            let len = (((h[0] & 0x7F) as usize) << 8) | (h[1] as usize);
            if is_utf16 {
                let byte_len = len * 2;
                let slice = str_bytes
                    .get(cursor..cursor + byte_len)
                    .ok_or_else(|| IoStoreError::Format("name batch UTF-16 string out of bounds".into()))?;
                cursor += byte_len;
                let units: Vec<u16> = slice.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
                names.push(String::from_utf16_lossy(&units));
            } else {
                let slice = str_bytes
                    .get(cursor..cursor + len)
                    .ok_or_else(|| IoStoreError::Format("name batch ASCII string out of bounds".into()))?;
                cursor += len;
                names.push(String::from_utf8_lossy(slice).into_owned());
            }
        }
        Ok(Self { names })
    }
}

/// One 32-byte `FScriptObjectEntry` inside `global.utoc`'s `ScriptObjects` chunk.
#[derive(Clone, Copy, Debug)]
pub struct ScriptObjectEntry {
    pub object_name: MappedName,
    pub global_index: PackageObjectIndex,
    pub outer_index: PackageObjectIndex,
    pub cdo_class_index: PackageObjectIndex,
}

/// Global name table and script object registry decoded from `global.utoc`.
#[derive(Clone, Debug, Default)]
pub struct GlobalScriptObjects {
    pub names: NameBatch,
    pub entries: HashMap<PackageObjectIndex, ScriptObjectEntry>,
}

impl GlobalScriptObjects {
    /// Loads `GlobalScriptObjects` from `global.utoc`'s `ScriptObjects` chunk.
    pub fn load(global: &IoStoreContainer) -> Result<Self> {
        let Some((_, bytes)) = global.read_first_of_type(ChunkType::ScriptObjects)? else {
            return Err(IoStoreError::NotFound("global.utoc has no ScriptObjects chunk".into()));
        };
        Self::parse(&bytes)
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = Reader::new(data);
        let names = NameBatch::read(&mut r)?;
        let count = r.i32()?;
        if count < 0 {
            return Err(IoStoreError::Format(format!("negative script object count {count}")));
        }
        let n = count as usize;
        let mut entries = HashMap::with_capacity(n);
        for _ in 0..n {
            let object_name = MappedName::read(&mut r)?;
            let global_index = PackageObjectIndex(r.u64()?);
            let outer_index = PackageObjectIndex(r.u64()?);
            let cdo_class_index = PackageObjectIndex(r.u64()?);
            entries.insert(global_index, ScriptObjectEntry { object_name, global_index, outer_index, cdo_class_index });
        }
        Ok(Self { names, entries })
    }

    /// Resolves a script `FPackageObjectIndex` into its full UE object path (e.g. `/Script/MultiVersus.CharacterData`).
    pub fn resolve_path(&self, mut idx: PackageObjectIndex) -> Option<String> {
        let mut parts = Vec::new();
        for _ in 0..16 {
            let entry = self.entries.get(&idx)?;
            let name = entry.object_name.resolve(Some(&self.names), Some(&self.names))?;
            parts.push(name);
            if entry.outer_index.is_null() {
                break;
            }
            idx = entry.outer_index;
        }
        if parts.is_empty() {
            return None;
        }
        parts.reverse();
        // Top-level script package is e.g. `/Script/MultiVersus`; nested objects join with `.` then `:`.
        let mut out = parts[0].clone();
        for (i, seg) in parts.iter().enumerate().skip(1) {
            out.push(if i == 1 { '.' } else { ':' });
            out.push_str(seg);
        }
        Some(out)
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    pub(crate) fn encode_name_batch(names: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        if names.is_empty() {
            return out;
        }
        let str_bytes: usize = names.iter().map(|s| s.len()).sum();
        out.extend_from_slice(&(str_bytes as u32).to_le_bytes());
        out.extend_from_slice(&0xC164_0000u64.to_le_bytes()); // CityHash64 version
        for _ in names {
            out.extend_from_slice(&0u64.to_le_bytes());
        }
        for s in names {
            let len = s.len();
            out.push(((len >> 8) & 0x7F) as u8);
            out.push((len & 0xFF) as u8);
        }
        for s in names {
            out.extend_from_slice(s.as_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::encode_name_batch;
    use super::*;

    #[test]
    fn parses_script_objects_and_resolves_class_path() {
        let mut raw = encode_name_batch(&["/Script/MultiVersus", "CharacterData"]);
        raw.extend_from_slice(&2i32.to_le_bytes());
        let pkg_idx = PackageObjectIndex((1u64 << 62) | 0x100);
        let cls_idx = PackageObjectIndex((1u64 << 62) | 0x200);
        // Entry 0: /Script/MultiVersus (outer = NULL)
        raw.extend_from_slice(&(2u32 << 30).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&pkg_idx.0.to_le_bytes());
        raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        // Entry 1: CharacterData (outer = /Script/MultiVersus)
        raw.extend_from_slice(&((2u32 << 30) | 1).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&cls_idx.0.to_le_bytes());
        raw.extend_from_slice(&pkg_idx.0.to_le_bytes());
        raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());

        let g = GlobalScriptObjects::parse(&raw).unwrap();
        assert_eq!(g.resolve_path(cls_idx).as_deref(), Some("/Script/MultiVersus.CharacterData"));
    }
}
