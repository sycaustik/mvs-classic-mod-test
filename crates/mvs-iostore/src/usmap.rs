//! `.usmap` unversioned property schema reader (`0x30C4` magic, versions 0..=4) and UE5 `FUnversionedHeader`
//! fragment decoder, enabling property deserialization of cooked UE5 Zen packages when the player supplies their
//! local `.usmap` file.

use std::collections::HashMap;
use std::path::Path;

use indexmap::IndexMap;

use crate::compress::{CompressionMethod, OodleLib, decompress_block};
use crate::toc::Reader;
use crate::{IoStoreError, Result};

const USMAP_MAGIC: u16 = 0x30C4;

/// Property type descriptor inside a `.usmap` schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsmapPropType {
    Byte,
    Bool,
    Int,
    Float,
    Object,
    Name,
    Delegate,
    Double,
    Array(Box<UsmapPropType>),
    Struct(String),
    Str,
    Text,
    Interface,
    MulticastDelegate,
    WeakObject,
    LazyObject,
    AssetObject,
    SoftObject,
    UInt64,
    UInt32,
    UInt16,
    Int64,
    Int16,
    Int8,
    Map(Box<UsmapPropType>, Box<UsmapPropType>),
    Set(Box<UsmapPropType>),
    Enum { inner: Box<UsmapPropType>, name: String },
    FieldPath,
    Optional(Box<UsmapPropType>),
    Utf8Str,
    AnsiStr,
}

/// One serializable property inside a `.usmap` struct schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsmapProperty {
    pub schema_idx: u16,
    pub array_size: u8,
    pub name: String,
    pub ty: UsmapPropType,
}

/// One struct / class schema inside a `.usmap`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsmapStruct {
    pub name: String,
    pub super_struct: Option<String>,
    pub prop_count: u16,
    pub properties: Vec<UsmapProperty>,
}

/// Decoded `.usmap` reflection schema (enums + structs with inheritance).
#[derive(Clone, Debug, Default)]
pub struct Usmap {
    pub version: u8,
    pub enums: IndexMap<String, IndexMap<i64, String>>,
    pub structs: IndexMap<String, UsmapStruct>,
    /// Case-insensitive struct lookup.
    struct_lower: HashMap<String, String>,
}

impl Usmap {
    /// Builds a [`Usmap`] directly from extracted enums and structs (e.g. static UHT reflection from a local game
    /// executable), populating the case-insensitive struct lookup table.
    pub fn from_parts(enums: IndexMap<String, IndexMap<i64, String>>, structs: IndexMap<String, UsmapStruct>) -> Self {
        let mut struct_lower = HashMap::with_capacity(structs.len());
        for name in structs.keys() {
            struct_lower.insert(name.to_ascii_lowercase(), name.clone());
        }
        Self { version: 4, enums, structs, struct_lower }
    }

    /// Returns true if a struct or class schema with `name` (case-insensitive) is present.
    pub fn has_struct(&self, name: &str) -> bool {
        self.struct_lower.contains_key(&name.to_ascii_lowercase())
    }

    /// Looks up a struct or class schema by `name` (case-insensitive).
    pub fn get_struct(&self, name: &str) -> Option<&UsmapStruct> {
        let key = self.struct_lower.get(&name.to_ascii_lowercase())?;
        self.structs.get(key)
    }

    /// Reads and parses a `.usmap` file from disk.
    pub fn open(path: &Path, oodle: Option<&OodleLib>) -> Result<Self> {
        let data = std::fs::read(path).map_err(|e| IoStoreError::Io(path.to_path_buf(), e))?;
        Self::parse(&data, oodle).map_err(|e| match e {
            IoStoreError::Format(m) => IoStoreError::Format(format!("{}: {m}", path.display())),
            other => other,
        })
    }

    pub fn parse(data: &[u8], oodle: Option<&OodleLib>) -> Result<Self> {
        let mut r = Reader::new(data);
        let magic = r.u16()?;
        if magic != USMAP_MAGIC {
            return Err(IoStoreError::Format(format!("bad .usmap magic {magic:#06x} (expected {USMAP_MAGIC:#06x})")));
        }
        let version = r.u8()?;
        if version > 4 {
            return Err(IoStoreError::Format(format!("unsupported .usmap version {version} (max 4)")));
        }
        if version >= 1 {
            let has_ver = r.u8()?;
            if has_ver != 0 {
                let _ue4 = r.i32()?;
                let _ue5 = r.i32()?;
                let cv_count = r.u32()? as usize;
                r.skip(
                    cv_count
                        .checked_mul(20)
                        .ok_or_else(|| IoStoreError::Format("usmap custom versions overflow".into()))?,
                )?;
                let _net_cl = r.u32()?;
            }
        }
        let compression = r.u8()?;
        let comp_size = r.u32()? as usize;
        let decomp_size = r.u32()? as usize;
        let comp_payload = r.take(comp_size)?;
        let payload = match compression {
            0 => decompress_block(CompressionMethod::None, "None", comp_payload, decomp_size, oodle)?,
            1 => decompress_block(CompressionMethod::Oodle, "Oodle", comp_payload, decomp_size, oodle)?,
            3 => decompress_block(CompressionMethod::Zstd, "Zstd", comp_payload, decomp_size, oodle)?,
            other => {
                return Err(IoStoreError::Decompress(format!("unsupported .usmap compression method {other}")));
            }
        };

        let mut pr = Reader::new(&payload);
        let name_count = pr.u32()? as usize;
        let mut names = Vec::with_capacity(name_count.min(pr.remaining()));
        for _ in 0..name_count {
            let len = if version >= 2 { pr.u16()? as usize } else { pr.u8()? as usize };
            let raw = pr.take(len)?;
            names.push(String::from_utf8_lossy(raw).into_owned());
        }

        let name_at = |idx: u32| -> Result<String> {
            names
                .get(idx as usize)
                .cloned()
                .ok_or_else(|| IoStoreError::Format(format!("usmap name index {idx} out of range ({})", names.len())))
        };

        let enum_count = pr.u32()? as usize;
        let mut enums = IndexMap::with_capacity(enum_count.min(pr.remaining()));
        for _ in 0..enum_count {
            let ename = name_at(pr.u32()?)?;
            let count = if version >= 3 { pr.u16()? as usize } else { pr.u8()? as usize };
            let mut entries = IndexMap::with_capacity(count.min(pr.remaining()));
            for i in 0..count {
                if version >= 4 {
                    let val = pr.i64()?;
                    let n = name_at(pr.u32()?)?;
                    entries.insert(val, n);
                } else {
                    let n = name_at(pr.u32()?)?;
                    entries.insert(i as i64, n);
                }
            }
            enums.insert(ename, entries);
        }

        let struct_count = pr.u32()? as usize;
        let mut structs = IndexMap::with_capacity(struct_count.min(pr.remaining()));
        let mut struct_lower = HashMap::with_capacity(struct_count.min(pr.remaining()));
        for _ in 0..struct_count {
            let sname = name_at(pr.u32()?)?;
            let super_idx = pr.u32()?;
            let super_struct = if super_idx == u32::MAX { None } else { Some(name_at(super_idx)?) };
            let prop_count = pr.u16()?;
            let serial_count = pr.u16()? as usize;
            let mut properties = Vec::with_capacity(serial_count.min(pr.remaining()));
            for _ in 0..serial_count {
                let schema_idx = pr.u16()?;
                let array_size = pr.u8()?;
                let pname = name_at(pr.u32()?)?;
                let ty = read_prop_type(&mut pr, &names)?;
                properties.push(UsmapProperty { schema_idx, array_size, name: pname, ty });
            }
            struct_lower.insert(sname.to_ascii_lowercase(), sname.clone());
            structs.insert(sname.clone(), UsmapStruct { name: sname, super_struct, prop_count, properties });
        }

        Ok(Self { version, enums, structs, struct_lower })
    }

    /// Looks up a struct by name (case-insensitive) and returns the full inherited slot table (root super struct
    /// first, then subclasses) preserving `None` slots so index `i` matches UE5 `FUnversionedHeader` schema index `i`.
    pub fn flattened_slots(&self, struct_name: &str) -> Option<Vec<Option<(UsmapProperty, u8)>>> {
        let mut chain = Vec::new();
        let mut cur = self.struct_lower.get(&struct_name.to_ascii_lowercase())?.as_str();
        for _ in 0..64 {
            let st = self.structs.get(cur)?;
            chain.push(st);
            match st.super_struct.as_deref() {
                Some(sup) => match self.struct_lower.get(&sup.to_ascii_lowercase()) {
                    Some(k) => cur = k.as_str(),
                    None => break,
                },
                None => break,
            }
        }
        chain.reverse();
        let mut out = Vec::new();
        for st in chain {
            // Each struct contributes `st.prop_count` slots; properties may span `array_size` consecutive indices.
            let mut slots: Vec<Option<(UsmapProperty, u8)>> = vec![None; st.prop_count as usize];
            for p in &st.properties {
                for dim in 0..p.array_size.max(1) {
                    let slot = (p.schema_idx as usize) + (dim as usize);
                    if let Some(cell) = slots.get_mut(slot) {
                        *cell = Some((p.clone(), dim));
                    }
                }
            }
            out.extend(slots);
        }
        Some(out)
    }

    /// Convenience wrapper over [`Self::flattened_slots`] returning only populated properties.
    pub fn flattened_properties(&self, struct_name: &str) -> Option<Vec<(UsmapProperty, u8)>> {
        Some(self.flattened_slots(struct_name)?.into_iter().flatten().collect())
    }
}

fn read_prop_type(r: &mut Reader<'_>, names: &[String]) -> Result<UsmapPropType> {
    let name_at = |idx: u32| -> Result<String> {
        names
            .get(idx as usize)
            .cloned()
            .ok_or_else(|| IoStoreError::Format(format!("usmap prop type name index {idx} out of range")))
    };
    let tag = r.u8()?;
    Ok(match tag {
        0 => UsmapPropType::Byte,
        1 => UsmapPropType::Bool,
        2 => UsmapPropType::Int,
        3 => UsmapPropType::Float,
        4 => UsmapPropType::Object,
        5 => UsmapPropType::Name,
        6 => UsmapPropType::Delegate,
        7 => UsmapPropType::Double,
        8 => UsmapPropType::Array(Box::new(read_prop_type(r, names)?)),
        9 => UsmapPropType::Struct(name_at(r.u32()?)?),
        10 => UsmapPropType::Str,
        11 => UsmapPropType::Text,
        12 => UsmapPropType::Interface,
        13 => UsmapPropType::MulticastDelegate,
        14 => UsmapPropType::WeakObject,
        15 => UsmapPropType::LazyObject,
        16 => UsmapPropType::AssetObject,
        17 => UsmapPropType::SoftObject,
        18 => UsmapPropType::UInt64,
        19 => UsmapPropType::UInt32,
        20 => UsmapPropType::UInt16,
        21 => UsmapPropType::Int64,
        22 => UsmapPropType::Int16,
        23 => UsmapPropType::Int8,
        24 => UsmapPropType::Map(Box::new(read_prop_type(r, names)?), Box::new(read_prop_type(r, names)?)),
        25 => UsmapPropType::Set(Box::new(read_prop_type(r, names)?)),
        26 => {
            let inner = Box::new(read_prop_type(r, names)?);
            let name = name_at(r.u32()?)?;
            UsmapPropType::Enum { inner, name }
        }
        27 => UsmapPropType::FieldPath,
        28 => UsmapPropType::Optional(Box::new(read_prop_type(r, names)?)),
        29 => UsmapPropType::Utf8Str,
        30 => UsmapPropType::AnsiStr,
        other => return Err(IoStoreError::Format(format!("unknown .usmap property type tag {other}"))),
    })
}

/// Decoded UE5 `FUnversionedHeader`: yields the exact schema indices present in a serialized object and whether each
/// slot is zero-valued (default) or carries serialized payload bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnversionedHeader {
    /// `(schema_slot_index, is_zero)` in stream serialization order.
    pub entries: Vec<(usize, bool)>,
}

impl UnversionedHeader {
    /// Reads an `FUnversionedHeader` (16-bit fragments + optional zero-mask bitset) from `r`.
    pub fn read(data: &[u8]) -> Result<(Self, usize)> {
        let mut r = Reader::new(data);
        let mut fragments: Vec<(u8, u8, bool)> = Vec::new();
        let mut zero_mask_bits = 0usize;
        let mut has_non_zero = false;
        loop {
            let packed = r.u16()?;
            let skip_num = (packed & 0x7F) as u8;
            let has_any_zeroes = (packed & 0x80) != 0;
            let value_num = ((packed >> 9) & 0x7F) as u8;
            let is_last = (packed & 0x100) != 0;
            fragments.push((skip_num, value_num, has_any_zeroes));
            if has_any_zeroes {
                zero_mask_bits += value_num as usize;
            } else if value_num > 0 {
                has_non_zero = true;
            }
            if is_last {
                break;
            }
        }
        let zero_mask: Vec<u8> = if zero_mask_bits > 0 {
            let bytes = if zero_mask_bits <= 8 {
                1
            } else if zero_mask_bits <= 16 {
                2
            } else {
                zero_mask_bits.div_ceil(32) * 4
            };
            r.take(bytes)?.to_vec()
        } else {
            Vec::new()
        };

        let mut entries = Vec::new();
        let mut schema_idx = 0usize;
        let mut bit_pos = 0usize;
        for (skip_num, value_num, has_any_zeroes) in fragments {
            schema_idx += skip_num as usize;
            for _ in 0..value_num {
                let is_zero = if has_any_zeroes {
                    let b = (zero_mask[bit_pos / 8] >> (bit_pos % 8)) & 1 != 0;
                    bit_pos += 1;
                    b
                } else {
                    false
                };
                entries.push((schema_idx, is_zero));
                schema_idx += 1;
            }
        }
        let _ = has_non_zero;
        Ok((Self { entries }, r.pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_zstd_usmap_v3_and_inheritance() {
        let mut payload = Vec::new();
        // 5 names: BaseObj, CharacterData, Health, Tags, EClass
        let names = ["BaseObj", "CharacterData", "Health", "Tags", "EClass"];
        payload.extend_from_slice(&(names.len() as u32).to_le_bytes());
        for n in names {
            payload.extend_from_slice(&(n.len() as u16).to_le_bytes());
            payload.extend_from_slice(n.as_bytes());
        }
        // 1 enum: EClass with 1 value
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&4u32.to_le_bytes()); // name = EClass
        payload.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
        payload.extend_from_slice(&2u32.to_le_bytes()); // entry name = Health

        // 2 structs: BaseObj (1 prop: Health: Float), CharacterData : BaseObj (1 prop: Tags: Array<Str>)
        payload.extend_from_slice(&2u32.to_le_bytes());
        // BaseObj
        payload.extend_from_slice(&0u32.to_le_bytes()); // name
        payload.extend_from_slice(&u32::MAX.to_le_bytes()); // super = none
        payload.extend_from_slice(&1u16.to_le_bytes()); // prop_count
        payload.extend_from_slice(&1u16.to_le_bytes()); // serializable_count
        payload.extend_from_slice(&0u16.to_le_bytes()); // schema_idx
        payload.push(1); // array_size
        payload.extend_from_slice(&2u32.to_le_bytes()); // Health
        payload.push(3); // Float
        // CharacterData
        payload.extend_from_slice(&1u32.to_le_bytes()); // name
        payload.extend_from_slice(&0u32.to_le_bytes()); // super = BaseObj
        payload.extend_from_slice(&1u16.to_le_bytes()); // prop_count
        payload.extend_from_slice(&1u16.to_le_bytes()); // serializable_count
        payload.extend_from_slice(&0u16.to_le_bytes()); // schema_idx
        payload.push(1); // array_size
        payload.extend_from_slice(&3u32.to_le_bytes()); // Tags
        payload.push(8); // Array
        payload.push(10); // Str

        let comp = zstd::bulk::compress(&payload, 3).unwrap();
        let mut usmap = Vec::new();
        usmap.extend_from_slice(&USMAP_MAGIC.to_le_bytes());
        usmap.push(3); // v3
        usmap.push(0); // has_versioning = 0
        usmap.push(3); // Zstd
        usmap.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        usmap.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        usmap.extend_from_slice(&comp);

        let parsed = Usmap::parse(&usmap, None).unwrap();
        assert_eq!(parsed.version, 3);
        let flat = parsed.flattened_properties("characterdata").unwrap();
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].0.name, "Health");
        assert_eq!(flat[0].0.ty, UsmapPropType::Float);
        assert_eq!(flat[1].0.name, "Tags");
        assert_eq!(flat[1].0.ty, UsmapPropType::Array(Box::new(UsmapPropType::Str)));
    }

    #[test]
    fn decodes_unversioned_header_fragments_and_zero_mask() {
        // 1 fragment: skip=2, has_any_zeroes=1, is_last=1, value_num=3 -> bits: 2 | 0x80 | 0x100 | (3 << 9)
        let frag: u16 = 2 | 0x80 | 0x100 | (3 << 9);
        // zero mask: bit 1 set (slot 3 is zero, slots 2 and 4 are non-zero)
        let mut raw = Vec::new();
        raw.extend_from_slice(&frag.to_le_bytes());
        raw.push(0b010);
        let (hdr, consumed) = UnversionedHeader::read(&raw).unwrap();
        assert_eq!(consumed, 3);
        assert_eq!(hdr.entries, vec![(2, false), (3, true), (4, false)]);
    }
}
