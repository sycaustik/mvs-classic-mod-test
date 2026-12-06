//! UE5 Zen Package property deserializer supporting both cooked unversioned properties (`FUnversionedHeader` +
//! `.usmap` schema) and tagged property fallback, plus UE5 native-serialized structs (including LWC `f64` math types)
//! and `FText` histories.

use indexmap::IndexMap;
use serde::Serialize;

use crate::global::{GlobalScriptObjects, MappedName};
use crate::toc::Reader;
use crate::usmap::{UnversionedHeader, Usmap, UsmapPropType};
use crate::zen::{RF_CLASS_DEFAULT_OBJECT, ZenPackageHeader};
use crate::{IoStoreError, Result};

/// Decoded UE5 property value tree.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum UeValue {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f32),
    Double(f64),
    Str(String),
    Name(String),
    Text(String),
    Object(Option<String>),
    SoftObject { package: String, asset: String, sub_path: String },
    Enum(String),
    Guid([u8; 16]),
    Array(Vec<UeValue>),
    Map(Vec<(UeValue, UeValue)>),
    Struct(IndexMap<String, UeValue>),
    Bytes(Vec<u8>),
}

impl UeValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::UInt(v) => i64::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(f64::from(*v)),
            Self::Double(v) => Some(*v),
            Self::Int(v) => Some(*v as f64),
            Self::UInt(v) => Some(*v as f64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) | Self::Name(s) | Self::Text(s) | Self::Enum(s) => Some(s.as_str()),
            Self::Object(Some(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_object_path(&self) -> Option<String> {
        match self {
            Self::Object(Some(s)) => Some(s.clone()),
            Self::SoftObject { package, asset, sub_path } => {
                if package.is_empty() || package == "None" {
                    return None;
                }
                if asset.is_empty() || asset == "None" {
                    Some(package.clone())
                } else if sub_path.is_empty() {
                    Some(format!("{package}.{asset}"))
                } else {
                    Some(format!("{package}.{asset}:{sub_path}"))
                }
            }
            Self::Str(s) | Self::Name(s) if !s.is_empty() && s != "None" => Some(s.clone()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[UeValue]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&IndexMap<String, UeValue>> {
        match self {
            Self::Struct(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_linear_color(&self) -> Option<[f32; 4]> {
        let m = self.as_struct()?;
        Some([
            m.get("R")?.as_f64()? as f32,
            m.get("G")?.as_f64()? as f32,
            m.get("B")?.as_f64()? as f32,
            m.get("A")?.as_f64()? as f32,
        ])
    }

    pub fn as_vec3(&self) -> Option<[f32; 3]> {
        let m = self.as_struct()?;
        Some([m.get("X")?.as_f64()? as f32, m.get("Y")?.as_f64()? as f32, m.get("Z")?.as_f64()? as f32])
    }
}

/// Context needed to deserialize properties from a UE5 Zen Package export.
pub struct PropContext<'a> {
    pub hdr: &'a ZenPackageHeader,
    pub global: Option<&'a GlobalScriptObjects>,
    pub usmap: Option<&'a Usmap>,
    /// True for UE 5.0+ Large World Coordinates (`FVector`, `FRotator`, `FQuat`, `FBox` use `f64`).
    pub lwc_doubles: bool,
    /// True for UE 5.1+ `FTopLevelAssetPath` (`FSoftObjectPath` has `PackageName` + `AssetName` + `SubPathString`).
    pub ue51_top_level_asset_path: bool,
}

impl<'a> PropContext<'a> {
    pub fn ue5(hdr: &'a ZenPackageHeader, global: Option<&'a GlobalScriptObjects>, usmap: Option<&'a Usmap>) -> Self {
        Self { hdr, global, usmap, lwc_doubles: true, ue51_top_level_asset_path: true }
    }
}

/// Result of reading a `UObject`'s property block and optional trailing `ObjectGuid`.
#[derive(Clone, Debug)]
pub struct DecodedObject {
    pub props: IndexMap<String, UeValue>,
    pub guid: Option<[u8; 16]>,
    /// Byte offset within the export slice where the class's native binary tail starts.
    pub tail_offset: usize,
}

/// Deserializes export `export_idx` from a Zen package chunk `raw` up to its native tail.
pub fn read_export_object(raw: &[u8], export_idx: usize, cx: &PropContext<'_>) -> Result<DecodedObject> {
    let slice = cx.hdr.export_data_slice(raw, export_idx)?;
    let class_name = cx.hdr.export_class_short_name(export_idx, cx.global);
    let flags = cx.hdr.exports[export_idx].object_flags;
    read_object_properties(slice, &class_name, flags, cx)
}

/// Deserializes export `export_idx` returning all top-level properties read before any trailing field error.
pub fn read_export_object_partial(
    raw: &[u8],
    export_idx: usize,
    cx: &PropContext<'_>,
) -> Result<(IndexMap<String, UeValue>, Option<String>)> {
    let slice = cx.hdr.export_data_slice(raw, export_idx)?;
    let class_name = cx.hdr.export_class_short_name(export_idx, cx.global);
    let mut r = Reader::new(slice);
    if !cx.hdr.is_unversioned() {
        return read_tagged_struct(&mut r, cx, 0).map(|m| (m, None));
    }
    let usmap = cx.usmap.ok_or_else(|| {
        IoStoreError::Format(format!("cannot deserialize unversioned struct {class_name} without a .usmap"))
    })?;
    let (hdr, consumed) = UnversionedHeader::read(&r.data[r.pos..])?;
    r.pos += consumed;
    let slots = usmap
        .flattened_slots(&class_name)
        .ok_or_else(|| IoStoreError::Format(format!("struct {class_name:?} not found in .usmap")))?;
    let mut out: IndexMap<String, UeValue> = IndexMap::new();
    for (slot_idx, is_zero) in hdr.entries {
        let Some(Some((prop, dim))) = slots.get(slot_idx) else {
            return Ok((out, Some(format!("unversioned slot {slot_idx} missing in {class_name}"))));
        };
        let val = if is_zero {
            zero_value(&prop.ty, usmap)
        } else {
            match read_unversioned_value(&mut r, &prop.ty, cx, 1) {
                Ok(v) => v,
                Err(e) => return Ok((out, Some(format!("{class_name}.{} ({:?}): {e}", prop.name, prop.ty)))),
            }
        };
        if prop.array_size > 1 {
            let entry = out
                .entry(prop.name.clone())
                .or_insert_with(|| UeValue::Array(vec![zero_value(&prop.ty, usmap); usize::from(prop.array_size)]));
            if let UeValue::Array(arr) = entry
                && let Some(cell) = arr.get_mut(usize::from(*dim))
            {
                *cell = val;
            }
        } else {
            out.insert(prop.name.clone(), val);
        }
    }
    Ok((out, None))
}

/// Deserializes a `UObject`'s properties (unversioned or tagged) plus optional non-CDO `ObjectGuid` from `export_data`.
pub fn read_object_properties(
    export_data: &[u8],
    struct_name: &str,
    object_flags: u32,
    cx: &PropContext<'_>,
) -> Result<DecodedObject> {
    let mut r = Reader::new(export_data);
    let props = if cx.hdr.is_unversioned() {
        read_unversioned_struct(&mut r, struct_name, cx, 0)?
    } else {
        read_tagged_struct(&mut r, cx, 0)?
    };
    let mut guid = None;
    if (object_flags & RF_CLASS_DEFAULT_OBJECT) == 0 && r.remaining() >= 4 {
        let has_guid = r.bool_u32()?;
        if has_guid {
            let g: [u8; 16] = r.take(16)?.try_into().unwrap();
            guid = Some(g);
        }
    }
    Ok(DecodedObject { props, guid, tail_offset: r.pos })
}

const MAX_DEPTH: usize = 32;

fn read_fname(r: &mut Reader<'_>, cx: &PropContext<'_>) -> Result<String> {
    let raw_index = r.u32()?;
    let number = r.u32()?;
    let mn = MappedName { raw_index, number };
    mn.resolve(Some(&cx.hdr.names), cx.global.map(|g| &g.names))
        .ok_or_else(|| IoStoreError::Format(format!("FName index {raw_index:#x} (num {number}) out of range")))
}

fn read_fpackage_index(r: &mut Reader<'_>, cx: &PropContext<'_>) -> Result<Option<String>> {
    let idx = r.i32()?;
    Ok(cx.hdr.resolve_fpackage_index(idx, cx.global))
}

/// Deserializes an unversioned UE5 struct (`FUnversionedHeader` + `.usmap` schema).
pub(crate) fn read_unversioned_struct(
    r: &mut Reader<'_>,
    struct_name: &str,
    cx: &PropContext<'_>,
    depth: usize,
) -> Result<IndexMap<String, UeValue>> {
    if depth > MAX_DEPTH {
        return Err(IoStoreError::Format(format!("struct recursion limit exceeded at {struct_name}")));
    }
    let usmap = cx.usmap.ok_or_else(|| {
        IoStoreError::Format(format!(
            "cannot deserialize unversioned struct {struct_name} without a .usmap mapping file (pass --usmap <file>)"
        ))
    })?;
    let (hdr, consumed) = UnversionedHeader::read(&r.data[r.pos..])?;
    r.pos += consumed;
    if hdr.entries.is_empty() {
        return Ok(IndexMap::new());
    }
    let slots = usmap
        .flattened_slots(struct_name)
        .ok_or_else(|| IoStoreError::Format(format!("struct {struct_name:?} not found in .usmap")))?;

    let mut out: IndexMap<String, UeValue> = IndexMap::new();
    for (slot_idx, is_zero) in hdr.entries {
        let Some(Some((prop, dim))) = slots.get(slot_idx) else {
            return Err(IoStoreError::Format(format!(
                "unversioned slot {slot_idx} missing in .usmap schema for {struct_name} (total slots {})",
                slots.len()
            )));
        };
        let val = if is_zero {
            zero_value(&prop.ty, usmap)
        } else {
            read_unversioned_value(r, &prop.ty, cx, depth + 1)
                .map_err(|e| IoStoreError::Format(format!("{struct_name}.{} ({:?}): {e}", prop.name, prop.ty)))?
        };
        if prop.array_size > 1 {
            let entry = out
                .entry(prop.name.clone())
                .or_insert_with(|| UeValue::Array(vec![zero_value(&prop.ty, usmap); usize::from(prop.array_size)]));
            if let UeValue::Array(arr) = entry
                && let Some(cell) = arr.get_mut(usize::from(*dim))
            {
                *cell = val;
            }
        } else {
            out.insert(prop.name.clone(), val);
        }
    }
    Ok(out)
}

fn read_unversioned_value(
    r: &mut Reader<'_>,
    ty: &UsmapPropType,
    cx: &PropContext<'_>,
    depth: usize,
) -> Result<UeValue> {
    if depth > MAX_DEPTH {
        return Err(IoStoreError::Format("property recursion limit exceeded".into()));
    }
    Ok(match ty {
        UsmapPropType::Bool => UeValue::Bool(r.bool_u8()?),
        UsmapPropType::Byte => UeValue::UInt(u64::from(r.u8()?)),
        UsmapPropType::Int8 => UeValue::Int(i64::from(r.i8()?)),
        UsmapPropType::Int16 => UeValue::Int(i64::from(r.i16()?)),
        UsmapPropType::UInt16 => UeValue::UInt(u64::from(r.u16()?)),
        UsmapPropType::Int => UeValue::Int(i64::from(r.i32()?)),
        UsmapPropType::UInt32 => UeValue::UInt(u64::from(r.u32()?)),
        UsmapPropType::Int64 => UeValue::Int(r.i64()?),
        UsmapPropType::UInt64 => UeValue::UInt(r.u64()?),
        UsmapPropType::Float => UeValue::Float(r.f32()?),
        UsmapPropType::Double => UeValue::Double(r.f64()?),
        UsmapPropType::Str | UsmapPropType::Utf8Str | UsmapPropType::AnsiStr => UeValue::Str(r.fstring()?),
        UsmapPropType::Name => UeValue::Name(read_fname(r, cx)?),
        UsmapPropType::Text => UeValue::Text(read_ftext(r, cx, depth + 1)?),
        UsmapPropType::Object | UsmapPropType::Interface => UeValue::Object(read_fpackage_index(r, cx)?),
        UsmapPropType::WeakObject => {
            // FWeakObjectPtr: ObjectIndex(i32) + ObjectSerialNumber(i32)
            let obj = read_fpackage_index(r, cx)?;
            let _serial = r.i32()?;
            UeValue::Object(obj)
        }
        UsmapPropType::LazyObject => {
            // FLazyObjectPtr: FGuid (16 bytes)
            let g: [u8; 16] = r.take(16)?.try_into().unwrap();
            UeValue::Guid(g)
        }
        UsmapPropType::SoftObject | UsmapPropType::AssetObject => read_soft_object_path(r, cx)?,
        UsmapPropType::Delegate => {
            let obj = read_fpackage_index(r, cx)?;
            let func = read_fname(r, cx)?;
            let mut m = IndexMap::new();
            m.insert("Object".into(), UeValue::Object(obj));
            m.insert("FunctionName".into(), UeValue::Name(func));
            UeValue::Struct(m)
        }
        UsmapPropType::MulticastDelegate => {
            let count =
                usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative delegate count".into()))?;
            if count.checked_mul(12).is_none_or(|n| n > r.remaining()) {
                return Err(IoStoreError::Format(format!(
                    "delegate count {count} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            let mut items = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                let obj = read_fpackage_index(r, cx)?;
                let func = read_fname(r, cx)?;
                let mut m = IndexMap::new();
                m.insert("Object".into(), UeValue::Object(obj));
                m.insert("FunctionName".into(), UeValue::Name(func));
                items.push(UeValue::Struct(m));
            }
            UeValue::Array(items)
        }
        UsmapPropType::FieldPath => {
            let count =
                usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative FieldPath count".into()))?;
            if count.checked_mul(8).is_none_or(|n| n > r.remaining()) {
                return Err(IoStoreError::Format(format!(
                    "FieldPath count {count} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            let mut segs = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                segs.push(read_fname(r, cx)?);
            }
            let owner = read_fpackage_index(r, cx)?;
            let mut m = IndexMap::new();
            m.insert("Path".into(), UeValue::Array(segs.into_iter().map(UeValue::Name).collect()));
            m.insert("Owner".into(), UeValue::Object(owner));
            UeValue::Struct(m)
        }
        UsmapPropType::Enum { inner, name } => {
            let raw = read_unversioned_value(r, inner, cx, depth + 1)?;
            let num = raw.as_i64().unwrap_or(0);
            let label = cx
                .usmap
                .and_then(|u| u.enums.get(name))
                .and_then(|m| m.get(&num))
                .map(|entry| format!("{name}::{entry}"))
                .unwrap_or_else(|| format!("{name}::{num}"));
            UeValue::Enum(label)
        }
        UsmapPropType::Array(inner) => {
            let count = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative array count".into()))?;
            if count > r.remaining() {
                return Err(IoStoreError::Format(format!("array count {count} exceeds remaining {}B", r.remaining())));
            }
            let mut items = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                items.push(read_unversioned_value(r, inner, cx, depth + 1)?);
            }
            UeValue::Array(items)
        }
        UsmapPropType::Set(inner) => {
            // TSet serialization in UE: NumElementsToRemove (i32) + removed elements + NumElements (i32) + elements.
            let rem =
                usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative set remove count".into()))?;
            if rem > r.remaining() {
                return Err(IoStoreError::Format(format!(
                    "set remove count {rem} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            for _ in 0..rem {
                let _ = read_unversioned_value(r, inner, cx, depth + 1)?;
            }
            let count = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative set count".into()))?;
            if count > r.remaining() {
                return Err(IoStoreError::Format(format!("set count {count} exceeds remaining {}B", r.remaining())));
            }
            let mut items = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                items.push(read_unversioned_value(r, inner, cx, depth + 1)?);
            }
            UeValue::Array(items)
        }
        UsmapPropType::Map(kty, vty) => {
            // TMap serialization: NumKeysToRemove + removed keys + NumEntries + (key, val) pairs.
            let rem =
                usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative map remove count".into()))?;
            if rem > r.remaining() {
                return Err(IoStoreError::Format(format!(
                    "map remove count {rem} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            for _ in 0..rem {
                let _ = read_unversioned_value(r, kty, cx, depth + 1)?;
            }
            let count = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative map count".into()))?;
            if count.checked_mul(2).is_none_or(|n| n > r.remaining()) {
                return Err(IoStoreError::Format(format!("map count {count} exceeds remaining {}B", r.remaining())));
            }
            let mut pairs = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                let k = read_unversioned_value(r, kty, cx, depth + 1)?;
                let v = read_unversioned_value(r, vty, cx, depth + 1)?;
                pairs.push((k, v));
            }
            UeValue::Map(pairs)
        }
        UsmapPropType::Optional(inner) => {
            let is_set = r.bool_u8()?;
            if is_set { read_unversioned_value(r, inner, cx, depth + 1)? } else { UeValue::Null }
        }
        UsmapPropType::Struct(sname) => read_struct_value(r, sname, cx, depth + 1)?,
    })
}

fn read_soft_object_path(r: &mut Reader<'_>, cx: &PropContext<'_>) -> Result<UeValue> {
    if cx.ue51_top_level_asset_path {
        let package = read_fname(r, cx)?;
        let asset = read_fname(r, cx)?;
        let sub_path = r.fstring()?;
        Ok(UeValue::SoftObject { package, asset, sub_path })
    } else {
        let full = read_fname(r, cx)?;
        let sub_path = r.fstring()?;
        let (package, asset) = match full.split_once('.') {
            Some((p, a)) => (p.to_owned(), a.to_owned()),
            None => (full, String::new()),
        };
        Ok(UeValue::SoftObject { package, asset, sub_path })
    }
}

fn read_scalar(r: &mut Reader<'_>, doubles: bool) -> Result<UeValue> {
    if doubles { Ok(UeValue::Double(r.f64()?)) } else { Ok(UeValue::Float(r.f32()?)) }
}

fn read_struct_value(r: &mut Reader<'_>, struct_name: &str, cx: &PropContext<'_>, depth: usize) -> Result<UeValue> {
    let d = cx.lwc_doubles;
    match struct_name {
        "Vector"
        | "Vector_NetQuantize"
        | "Vector_NetQuantize10"
        | "Vector_NetQuantize100"
        | "Vector_NetQuantizeNormal" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), read_scalar(r, d)?);
            m.insert("Y".into(), read_scalar(r, d)?);
            m.insert("Z".into(), read_scalar(r, d)?);
            Ok(UeValue::Struct(m))
        }
        "Vector3f" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Float(r.f32()?));
            m.insert("Y".into(), UeValue::Float(r.f32()?));
            m.insert("Z".into(), UeValue::Float(r.f32()?));
            Ok(UeValue::Struct(m))
        }
        "Vector3d" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Double(r.f64()?));
            m.insert("Y".into(), UeValue::Double(r.f64()?));
            m.insert("Z".into(), UeValue::Double(r.f64()?));
            Ok(UeValue::Struct(m))
        }
        "Vector2D" | "DeprecateSlateVector2D" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), read_scalar(r, d)?);
            m.insert("Y".into(), read_scalar(r, d)?);
            Ok(UeValue::Struct(m))
        }
        "Vector2f" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Float(r.f32()?));
            m.insert("Y".into(), UeValue::Float(r.f32()?));
            Ok(UeValue::Struct(m))
        }
        "Vector2d" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Double(r.f64()?));
            m.insert("Y".into(), UeValue::Double(r.f64()?));
            Ok(UeValue::Struct(m))
        }
        "Vector4" | "Plane" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), read_scalar(r, d)?);
            m.insert("Y".into(), read_scalar(r, d)?);
            m.insert("Z".into(), read_scalar(r, d)?);
            m.insert("W".into(), read_scalar(r, d)?);
            Ok(UeValue::Struct(m))
        }
        "Vector4f" | "Plane4f" | "Quat4f" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Float(r.f32()?));
            m.insert("Y".into(), UeValue::Float(r.f32()?));
            m.insert("Z".into(), UeValue::Float(r.f32()?));
            m.insert("W".into(), UeValue::Float(r.f32()?));
            Ok(UeValue::Struct(m))
        }
        "Vector4d" | "Plane4d" | "Quat4d" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Double(r.f64()?));
            m.insert("Y".into(), UeValue::Double(r.f64()?));
            m.insert("Z".into(), UeValue::Double(r.f64()?));
            m.insert("W".into(), UeValue::Double(r.f64()?));
            Ok(UeValue::Struct(m))
        }
        "Quat" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), read_scalar(r, d)?);
            m.insert("Y".into(), read_scalar(r, d)?);
            m.insert("Z".into(), read_scalar(r, d)?);
            m.insert("W".into(), read_scalar(r, d)?);
            Ok(UeValue::Struct(m))
        }
        "Rotator" => {
            let mut m = IndexMap::new();
            m.insert("Pitch".into(), read_scalar(r, d)?);
            m.insert("Yaw".into(), read_scalar(r, d)?);
            m.insert("Roll".into(), read_scalar(r, d)?);
            Ok(UeValue::Struct(m))
        }
        "Rotator3f" => {
            let mut m = IndexMap::new();
            m.insert("Pitch".into(), UeValue::Float(r.f32()?));
            m.insert("Yaw".into(), UeValue::Float(r.f32()?));
            m.insert("Roll".into(), UeValue::Float(r.f32()?));
            Ok(UeValue::Struct(m))
        }
        "Rotator3d" => {
            let mut m = IndexMap::new();
            m.insert("Pitch".into(), UeValue::Double(r.f64()?));
            m.insert("Yaw".into(), UeValue::Double(r.f64()?));
            m.insert("Roll".into(), UeValue::Double(r.f64()?));
            Ok(UeValue::Struct(m))
        }
        "LinearColor" => {
            let mut m = IndexMap::new();
            m.insert("R".into(), UeValue::Float(r.f32()?));
            m.insert("G".into(), UeValue::Float(r.f32()?));
            m.insert("B".into(), UeValue::Float(r.f32()?));
            m.insert("A".into(), UeValue::Float(r.f32()?));
            Ok(UeValue::Struct(m))
        }
        "Color" => {
            let b = r.u8()?;
            let g = r.u8()?;
            let red = r.u8()?;
            let a = r.u8()?;
            let mut m = IndexMap::new();
            m.insert("R".into(), UeValue::UInt(u64::from(red)));
            m.insert("G".into(), UeValue::UInt(u64::from(g)));
            m.insert("B".into(), UeValue::UInt(u64::from(b)));
            m.insert("A".into(), UeValue::UInt(u64::from(a)));
            Ok(UeValue::Struct(m))
        }
        "Guid" => {
            let g: [u8; 16] = r.take(16)?.try_into().unwrap();
            Ok(UeValue::Guid(g))
        }
        "Box" | "Box3d" => {
            let dbl = d || struct_name == "Box3d";
            let min = read_struct_value(r, if dbl { "Vector3d" } else { "Vector3f" }, cx, depth + 1)?;
            let max = read_struct_value(r, if dbl { "Vector3d" } else { "Vector3f" }, cx, depth + 1)?;
            let valid = r.bool_u8()?;
            let mut m = IndexMap::new();
            m.insert("Min".into(), min);
            m.insert("Max".into(), max);
            m.insert("IsValid".into(), UeValue::Bool(valid));
            Ok(UeValue::Struct(m))
        }
        "Box3f" => {
            let min = read_struct_value(r, "Vector3f", cx, depth + 1)?;
            let max = read_struct_value(r, "Vector3f", cx, depth + 1)?;
            let valid = r.bool_u8()?;
            let mut m = IndexMap::new();
            m.insert("Min".into(), min);
            m.insert("Max".into(), max);
            m.insert("IsValid".into(), UeValue::Bool(valid));
            Ok(UeValue::Struct(m))
        }
        "Box2D" | "Box2f" | "Box2d" => {
            let dbl = struct_name == "Box2d" || (d && struct_name == "Box2D");
            let min = read_struct_value(r, if dbl { "Vector2d" } else { "Vector2f" }, cx, depth + 1)?;
            let max = read_struct_value(r, if dbl { "Vector2d" } else { "Vector2f" }, cx, depth + 1)?;
            let valid = r.bool_u8()?;
            let mut m = IndexMap::new();
            m.insert("Min".into(), min);
            m.insert("Max".into(), max);
            m.insert("IsValid".into(), UeValue::Bool(valid));
            Ok(UeValue::Struct(m))
        }
        "IntPoint" | "Int32Point" | "IntVector2" | "Int32Vector2" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(i64::from(r.i32()?)));
            m.insert("Y".into(), UeValue::Int(i64::from(r.i32()?)));
            Ok(UeValue::Struct(m))
        }
        "UintPoint" | "Uint32Point" | "UintVector2" | "Uint32Vector2" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::UInt(u64::from(r.u32()?)));
            m.insert("Y".into(), UeValue::UInt(u64::from(r.u32()?)));
            Ok(UeValue::Struct(m))
        }
        "Int64Point" | "Int64Vector2" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(r.i64()?));
            m.insert("Y".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "UInt64Point" | "UInt64Vector2" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::UInt(r.u64()?));
            m.insert("Y".into(), UeValue::UInt(r.u64()?));
            Ok(UeValue::Struct(m))
        }
        "IntVector" | "Int32Vector" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(i64::from(r.i32()?)));
            m.insert("Y".into(), UeValue::Int(i64::from(r.i32()?)));
            m.insert("Z".into(), UeValue::Int(i64::from(r.i32()?)));
            Ok(UeValue::Struct(m))
        }
        "UintVector" | "Uint32Vector" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::UInt(u64::from(r.u32()?)));
            m.insert("Y".into(), UeValue::UInt(u64::from(r.u32()?)));
            m.insert("Z".into(), UeValue::UInt(u64::from(r.u32()?)));
            Ok(UeValue::Struct(m))
        }
        "Int64Vector" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(r.i64()?));
            m.insert("Y".into(), UeValue::Int(r.i64()?));
            m.insert("Z".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "UInt64Vector" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::UInt(r.u64()?));
            m.insert("Y".into(), UeValue::UInt(r.u64()?));
            m.insert("Z".into(), UeValue::UInt(r.u64()?));
            Ok(UeValue::Struct(m))
        }
        "IntVector4" | "Int32Vector4" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(i64::from(r.i32()?)));
            m.insert("Y".into(), UeValue::Int(i64::from(r.i32()?)));
            m.insert("Z".into(), UeValue::Int(i64::from(r.i32()?)));
            m.insert("W".into(), UeValue::Int(i64::from(r.i32()?)));
            Ok(UeValue::Struct(m))
        }
        "UintVector4" | "Uint32Vector4" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::UInt(u64::from(r.u32()?)));
            m.insert("Y".into(), UeValue::UInt(u64::from(r.u32()?)));
            m.insert("Z".into(), UeValue::UInt(u64::from(r.u32()?)));
            m.insert("W".into(), UeValue::UInt(u64::from(r.u32()?)));
            Ok(UeValue::Struct(m))
        }
        "Int64Vector4" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(r.i64()?));
            m.insert("Y".into(), UeValue::Int(r.i64()?));
            m.insert("Z".into(), UeValue::Int(r.i64()?));
            m.insert("W".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "UInt64Vector4" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::UInt(r.u64()?));
            m.insert("Y".into(), UeValue::UInt(r.u64()?));
            m.insert("Z".into(), UeValue::UInt(r.u64()?));
            m.insert("W".into(), UeValue::UInt(r.u64()?));
            Ok(UeValue::Struct(m))
        }
        "Sphere" | "Sphere3f" | "Sphere3d" => {
            let dbl = struct_name == "Sphere3d" || (d && struct_name == "Sphere");
            let center = read_struct_value(r, if dbl { "Vector3d" } else { "Vector3f" }, cx, depth + 1)?;
            let w = read_scalar(r, dbl)?;
            let mut m = IndexMap::new();
            m.insert("Center".into(), center);
            m.insert("W".into(), w);
            Ok(UeValue::Struct(m))
        }
        "TwoVectors" => {
            let v1 = read_struct_value(r, "Vector", cx, depth + 1)?;
            let v2 = read_struct_value(r, "Vector", cx, depth + 1)?;
            let mut m = IndexMap::new();
            m.insert("v1".into(), v1);
            m.insert("v2".into(), v2);
            Ok(UeValue::Struct(m))
        }
        "Matrix" | "Matrix44f" | "Matrix44d" => {
            let dbl = struct_name == "Matrix44d" || (d && struct_name == "Matrix");
            let mut vals = Vec::with_capacity(16);
            for _ in 0..16 {
                vals.push(read_scalar(r, dbl)?);
            }
            Ok(UeValue::Array(vals))
        }
        "DateTime" | "Timespan" => Ok(UeValue::Int(r.i64()?)),
        "FrameNumber" => Ok(UeValue::Int(i64::from(r.i32()?))),
        "NavAgentSelector" => Ok(UeValue::UInt(u64::from(r.u32()?))),
        "SmartName" => {
            let display = read_fname(r, cx)?;
            let mut m = IndexMap::new();
            m.insert("DisplayName".into(), UeValue::Name(display));
            Ok(UeValue::Struct(m))
        }
        "TopLevelAssetPath" => {
            let pkg = read_fname(r, cx)?;
            let asset = read_fname(r, cx)?;
            Ok(UeValue::SoftObject { package: pkg, asset, sub_path: String::new() })
        }
        "PfgFixedPoint" => {
            let mut m = IndexMap::new();
            m.insert("Data".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "PfgFixedVector2D" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(r.i64()?));
            m.insert("Y".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "PfgFixedVector" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(r.i64()?));
            m.insert("Y".into(), UeValue::Int(r.i64()?));
            m.insert("Z".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "PfgFixedRotator" => {
            let mut m = IndexMap::new();
            m.insert("Roll".into(), UeValue::Int(r.i64()?));
            m.insert("Pitch".into(), UeValue::Int(r.i64()?));
            m.insert("Yaw".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "PfgFixedQuat" => {
            let mut m = IndexMap::new();
            m.insert("X".into(), UeValue::Int(r.i64()?));
            m.insert("Y".into(), UeValue::Int(r.i64()?));
            m.insert("Z".into(), UeValue::Int(r.i64()?));
            m.insert("W".into(), UeValue::Int(r.i64()?));
            Ok(UeValue::Struct(m))
        }
        "GameplayTagContainer" => {
            let count = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative tag count".into()))?;
            if count.checked_mul(8).is_none_or(|n| n > r.remaining()) {
                return Err(IoStoreError::Format(format!(
                    "GameplayTagContainer count {count} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            let mut tags = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                tags.push(UeValue::Name(read_fname(r, cx)?));
            }
            Ok(UeValue::Array(tags))
        }
        "SoftObjectPath" | "SoftClassPath" | "StringAssetReference" | "StringClassReference" => {
            read_soft_object_path(r, cx)
        }
        "MaterialOverrideNanite" => {
            // UE 5.0–5.3 (< NaniteMaterialOverrideUsesEditorOnly): FSoftObjectPath, bEnableOverride (u32), FPackageIndex.
            let mat_ref = read_soft_object_path(r, cx)?;
            let enabled = r.bool_u32()?;
            let mat_obj = read_fpackage_index(r, cx)?;
            let mut m = IndexMap::new();
            m.insert("OverrideMaterialRef".into(), mat_ref);
            m.insert("bEnableOverride".into(), UeValue::Bool(enabled));
            m.insert("OverrideMaterial".into(), UeValue::Object(mat_obj));
            Ok(UeValue::Struct(m))
        }
        "PerPlatformFloat" => {
            let cooked = r.bool_u32()?;
            let val = r.f32()?;
            if !cooked {
                let n =
                    usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative PerPlatform count".into()))?;
                if n.checked_mul(12).is_none_or(|b| b > r.remaining()) {
                    return Err(IoStoreError::Format("PerPlatformFloat map out of bounds".into()));
                }
                for _ in 0..n {
                    let _ = read_fname(r, cx)?;
                    let _ = r.f32()?;
                }
            }
            let mut m = IndexMap::new();
            m.insert("bCooked".into(), UeValue::Bool(cooked));
            m.insert("Default".into(), UeValue::Float(val));
            Ok(UeValue::Struct(m))
        }
        "PerPlatformInt" => {
            let cooked = r.bool_u32()?;
            let val = r.i32()?;
            if !cooked {
                let n =
                    usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative PerPlatform count".into()))?;
                if n.checked_mul(12).is_none_or(|b| b > r.remaining()) {
                    return Err(IoStoreError::Format("PerPlatformInt map out of bounds".into()));
                }
                for _ in 0..n {
                    let _ = read_fname(r, cx)?;
                    let _ = r.i32()?;
                }
            }
            let mut m = IndexMap::new();
            m.insert("bCooked".into(), UeValue::Bool(cooked));
            m.insert("Default".into(), UeValue::Int(i64::from(val)));
            Ok(UeValue::Struct(m))
        }
        "PerPlatformBool" => {
            let cooked = r.bool_u32()?;
            let val = r.bool_u32()?;
            if !cooked {
                let n =
                    usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative PerPlatform count".into()))?;
                if n.checked_mul(12).is_none_or(|b| b > r.remaining()) {
                    return Err(IoStoreError::Format("PerPlatformBool map out of bounds".into()));
                }
                for _ in 0..n {
                    let _ = read_fname(r, cx)?;
                    let _ = r.bool_u32()?;
                }
            }
            let mut m = IndexMap::new();
            m.insert("bCooked".into(), UeValue::Bool(cooked));
            m.insert("Default".into(), UeValue::Bool(val));
            Ok(UeValue::Struct(m))
        }
        "PerPlatformFrameRate" => {
            let cooked = r.bool_u32()?;
            let num = r.i32()?;
            let den = r.i32()?;
            if !cooked {
                let n =
                    usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative PerPlatform count".into()))?;
                if n.checked_mul(16).is_none_or(|b| b > r.remaining()) {
                    return Err(IoStoreError::Format("PerPlatformFrameRate map out of bounds".into()));
                }
                for _ in 0..n {
                    let _ = read_fname(r, cx)?;
                    let _ = r.i32()?;
                    let _ = r.i32()?;
                }
            }
            let mut fr = IndexMap::new();
            fr.insert("Numerator".into(), UeValue::Int(i64::from(num)));
            fr.insert("Denominator".into(), UeValue::Int(i64::from(den)));
            let mut m = IndexMap::new();
            m.insert("bCooked".into(), UeValue::Bool(cooked));
            m.insert("Default".into(), UeValue::Struct(fr));
            Ok(UeValue::Struct(m))
        }
        "PerPlatformFString" => {
            let cooked = r.bool_u32()?;
            let val = r.fstring()?;
            if !cooked {
                let n =
                    usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative PerPlatform count".into()))?;
                if n.checked_mul(12).is_none_or(|b| b > r.remaining()) {
                    return Err(IoStoreError::Format("PerPlatformFString map out of bounds".into()));
                }
                for _ in 0..n {
                    let _ = read_fname(r, cx)?;
                    let _ = r.fstring()?;
                }
            }
            let mut m = IndexMap::new();
            m.insert("bCooked".into(), UeValue::Bool(cooked));
            m.insert("Default".into(), UeValue::Str(val));
            Ok(UeValue::Struct(m))
        }
        "PerQualityLevelInt" => {
            let cooked = r.bool_u32()?;
            let val = r.i32()?;
            let n = usize::try_from(r.i32()?)
                .map_err(|_| IoStoreError::Format("negative PerQualityLevelInt count".into()))?;
            if n.checked_mul(8).is_none_or(|b| b > r.remaining()) {
                return Err(IoStoreError::Format("PerQualityLevelInt map out of bounds".into()));
            }
            r.skip(n * 8)?;
            let mut m = IndexMap::new();
            m.insert("bCooked".into(), UeValue::Bool(cooked));
            m.insert("Default".into(), UeValue::Int(i64::from(val)));
            Ok(UeValue::Struct(m))
        }
        "PerQualityLevelFloat" => {
            let cooked = r.bool_u32()?;
            let val = r.f32()?;
            let n = usize::try_from(r.i32()?)
                .map_err(|_| IoStoreError::Format("negative PerQualityLevelFloat count".into()))?;
            if n.checked_mul(8).is_none_or(|b| b > r.remaining()) {
                return Err(IoStoreError::Format("PerQualityLevelFloat map out of bounds".into()));
            }
            r.skip(n * 8)?;
            let mut m = IndexMap::new();
            m.insert("bCooked".into(), UeValue::Bool(cooked));
            m.insert("Default".into(), UeValue::Float(val));
            Ok(UeValue::Struct(m))
        }
        "SkeletalMeshSamplingLODBuiltData" => {
            // FSkeletalMeshAreaWeightedTriangleSampler: Prob(TArray<f32>), Alias(TArray<i32>), TotalWeight(f32)
            let p_n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative sampler Prob".into()))?;
            r.skip(p_n.checked_mul(4).ok_or_else(|| IoStoreError::Format("sampler Prob overflow".into()))?)?;
            let a_n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative sampler Alias".into()))?;
            r.skip(a_n.checked_mul(4).ok_or_else(|| IoStoreError::Format("sampler Alias overflow".into()))?)?;
            let total_weight = r.f32()?;
            let mut m = IndexMap::new();
            m.insert("TotalWeight".into(), UeValue::Float(total_weight));
            Ok(UeValue::Struct(m))
        }
        "SkeletalMeshSamplingRegionBuiltData" => {
            let t_n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative region tris".into()))?;
            r.skip(t_n.checked_mul(4).ok_or_else(|| IoStoreError::Format("region tris overflow".into()))?)?;
            let b_n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative region bones".into()))?;
            r.skip(b_n.checked_mul(4).ok_or_else(|| IoStoreError::Format("region bones overflow".into()))?)?;
            let p_n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative region Prob".into()))?;
            r.skip(p_n.checked_mul(4).ok_or_else(|| IoStoreError::Format("region Prob overflow".into()))?)?;
            let a_n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative region Alias".into()))?;
            r.skip(a_n.checked_mul(4).ok_or_else(|| IoStoreError::Format("region Alias overflow".into()))?)?;
            let total_weight = r.f32()?;
            let v_n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative region verts".into()))?;
            r.skip(v_n.checked_mul(4).ok_or_else(|| IoStoreError::Format("region verts overflow".into()))?)?;
            let mut m = IndexMap::new();
            m.insert("TotalWeight".into(), UeValue::Float(total_weight));
            Ok(UeValue::Struct(m))
        }
        "RichCurveKey" => {
            let interp = r.u8()?;
            let tangent_mode = r.u8()?;
            let tangent_weight_mode = r.u8()?;
            let time = r.f32()?;
            let value = r.f32()?;
            let arrive = r.f32()?;
            let arrive_w = r.f32()?;
            let leave = r.f32()?;
            let leave_w = r.f32()?;
            let mut m = IndexMap::new();
            m.insert("InterpMode".into(), UeValue::UInt(u64::from(interp)));
            m.insert("TangentMode".into(), UeValue::UInt(u64::from(tangent_mode)));
            m.insert("TangentWeightMode".into(), UeValue::UInt(u64::from(tangent_weight_mode)));
            m.insert("Time".into(), UeValue::Float(time));
            m.insert("Value".into(), UeValue::Float(value));
            m.insert("ArriveTangent".into(), UeValue::Float(arrive));
            m.insert("ArriveTangentWeight".into(), UeValue::Float(arrive_w));
            m.insert("LeaveTangent".into(), UeValue::Float(leave));
            m.insert("LeaveTangentWeight".into(), UeValue::Float(leave_w));
            Ok(UeValue::Struct(m))
        }
        "SimpleCurveKey" => {
            let time = r.f32()?;
            let value = r.f32()?;
            let mut m = IndexMap::new();
            m.insert("Time".into(), UeValue::Float(time));
            m.insert("Value".into(), UeValue::Float(value));
            Ok(UeValue::Struct(m))
        }
        _ => {
            if cx.hdr.is_unversioned() {
                Ok(UeValue::Struct(read_unversioned_struct(r, struct_name, cx, depth + 1)?))
            } else {
                Ok(UeValue::Struct(read_tagged_struct(r, cx, depth + 1)?))
            }
        }
    }
}

fn read_format_arg(r: &mut Reader<'_>, cx: &PropContext<'_>, depth: usize) -> Result<String> {
    let ty = r.i8()?;
    Ok(match ty {
        0 => r.i64()?.to_string(),
        1 => r.u64()?.to_string(),
        2 => r.f32()?.to_string(),
        3 => r.f64()?.to_string(),
        4 => read_ftext(r, cx, depth + 1)?,
        5 => r.u8()?.to_string(),
        other => return Err(IoStoreError::Format(format!("unknown FFormatArgumentValue type {other}"))),
    })
}

fn read_ftext(r: &mut Reader<'_>, cx: &PropContext<'_>, depth: usize) -> Result<String> {
    if depth > MAX_DEPTH {
        return Err(IoStoreError::Format("FText recursion limit exceeded".into()));
    }
    let _flags = r.u32()?;
    let history = r.i8()?;
    match history {
        -1 => {
            // ETextHistoryType::None
            if r.bool_u32()? { r.fstring() } else { Ok(String::new()) }
        }
        0 => {
            // Base: Namespace, Key, SourceString
            let _ns = r.fstring()?;
            let _key = r.fstring()?;
            r.fstring()
        }
        1 | 3 => {
            // NamedFormat / ArgumentFormat
            let fmt = read_ftext(r, cx, depth + 1)?;
            let count =
                usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative FText arg count".into()))?;
            if count > r.remaining() {
                return Err(IoStoreError::Format(format!(
                    "FText arg count {count} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            for _ in 0..count {
                let _name = r.fstring()?;
                let _ = read_format_arg(r, cx, depth + 1)?;
            }
            Ok(fmt)
        }
        2 => {
            // OrderedFormat
            let fmt = read_ftext(r, cx, depth + 1)?;
            let count =
                usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative FText arg count".into()))?;
            if count > r.remaining() {
                return Err(IoStoreError::Format(format!(
                    "FText arg count {count} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            for _ in 0..count {
                let _ = read_format_arg(r, cx, depth + 1)?;
            }
            Ok(fmt)
        }
        4..=6 => {
            // AsNumber / AsPercent / AsCurrency
            if history == 6 {
                let _currency = r.fstring()?;
            }
            let src = read_format_arg(r, cx, depth + 1)?;
            if r.bool_u32()? {
                // FNumberFormattingOptions: 25 bytes
                r.skip(25)?;
            }
            let _culture = r.fstring()?;
            Ok(src)
        }
        7 | 8 => {
            // AsDate / AsTime
            let _dt = r.i64()?;
            let _style = r.i8()?;
            let _tz = r.fstring()?;
            let _culture = r.fstring()?;
            Ok(String::new())
        }
        9 => {
            // AsDateTime
            let _dt = r.i64()?;
            let _dstyle = r.i8()?;
            let _tstyle = r.i8()?;
            let _tz = r.fstring()?;
            let _culture = r.fstring()?;
            Ok(String::new())
        }
        10 => {
            // Transform
            let src = read_ftext(r, cx, depth + 1)?;
            let _ttype = r.u8()?;
            Ok(src)
        }
        11 => {
            // StringTableEntry
            let table = read_fname(r, cx)?;
            let key = r.fstring()?;
            Ok(format!("{table}:{key}"))
        }
        12 => {
            // TextGenerator
            let gen_name = read_fname(r, cx)?;
            if gen_name != "None" {
                let len =
                    usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative TextGenerator len".into()))?;
                r.skip(len)?;
            }
            Ok(String::new())
        }
        other => Err(IoStoreError::Format(format!("unsupported FText history type {other}"))),
    }
}

/// Zero/default value produced when an `FUnversionedHeader` zero-mask bit is set.
fn zero_value(ty: &UsmapPropType, usmap: &Usmap) -> UeValue {
    match ty {
        UsmapPropType::Bool => UeValue::Bool(false),
        UsmapPropType::Byte | UsmapPropType::UInt16 | UsmapPropType::UInt32 | UsmapPropType::UInt64 => UeValue::UInt(0),
        UsmapPropType::Int8 | UsmapPropType::Int16 | UsmapPropType::Int | UsmapPropType::Int64 => UeValue::Int(0),
        UsmapPropType::Float => UeValue::Float(0.0),
        UsmapPropType::Double => UeValue::Double(0.0),
        UsmapPropType::Str | UsmapPropType::Utf8Str | UsmapPropType::AnsiStr => UeValue::Str(String::new()),
        UsmapPropType::Name => UeValue::Name("None".into()),
        UsmapPropType::Text => UeValue::Text(String::new()),
        UsmapPropType::Object | UsmapPropType::Interface | UsmapPropType::WeakObject => UeValue::Object(None),
        UsmapPropType::LazyObject => UeValue::Guid([0u8; 16]),
        UsmapPropType::SoftObject | UsmapPropType::AssetObject => {
            UeValue::SoftObject { package: String::new(), asset: String::new(), sub_path: String::new() }
        }
        UsmapPropType::Enum { name, .. } => {
            let label = usmap
                .enums
                .get(name)
                .and_then(|m| m.get(&0))
                .map(|entry| format!("{name}::{entry}"))
                .unwrap_or_else(|| format!("{name}::0"));
            UeValue::Enum(label)
        }
        UsmapPropType::Array(_) | UsmapPropType::Set(_) | UsmapPropType::MulticastDelegate => {
            UeValue::Array(Vec::new())
        }
        UsmapPropType::Map(_, _) => UeValue::Map(Vec::new()),
        UsmapPropType::Optional(_) => UeValue::Null,
        UsmapPropType::Struct(sname) => zero_struct_value(sname),
        UsmapPropType::Delegate | UsmapPropType::FieldPath => UeValue::Struct(IndexMap::new()),
    }
}

fn zero_struct_value(struct_name: &str) -> UeValue {
    match struct_name {
        "Guid" => UeValue::Guid([0u8; 16]),
        "SoftObjectPath" | "SoftClassPath" => {
            UeValue::SoftObject { package: String::new(), asset: String::new(), sub_path: String::new() }
        }
        "GameplayTag" => UeValue::Name("None".into()),
        "GameplayTagContainer" => UeValue::Array(Vec::new()),
        "LinearColor" => {
            let mut m = IndexMap::new();
            for k in ["R", "G", "B", "A"] {
                m.insert(k.into(), UeValue::Float(0.0));
            }
            UeValue::Struct(m)
        }
        "Vector" | "Vector3f" | "Vector3d" => {
            let mut m = IndexMap::new();
            for k in ["X", "Y", "Z"] {
                m.insert(k.into(), UeValue::Float(0.0));
            }
            UeValue::Struct(m)
        }
        _ => UeValue::Struct(IndexMap::new()),
    }
}

/// Tagged property fallback reader for non-unversioned packages (uses each tag's `size` to stay aligned even on
/// exotic custom property types).
pub(crate) fn read_tagged_struct(
    r: &mut Reader<'_>,
    cx: &PropContext<'_>,
    depth: usize,
) -> Result<IndexMap<String, UeValue>> {
    if depth > MAX_DEPTH {
        return Err(IoStoreError::Format("tagged struct recursion limit exceeded".into()));
    }
    let mut out = IndexMap::new();
    loop {
        let name = read_fname(r, cx)?;
        if name == "None" {
            break;
        }
        let prop_type = read_fname(r, cx)?;
        let size =
            usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("negative tag size on {name}")))?;
        let _array_idx = r.i32()?;

        let mut struct_name = String::new();
        let mut enum_name = String::new();
        let mut bool_val = false;
        let mut inner_type = String::new();
        let mut value_type = String::new();

        match prop_type.as_str() {
            "StructProperty" => {
                struct_name = read_fname(r, cx)?;
                r.skip(16)?; // StructGuid
            }
            "BoolProperty" => {
                bool_val = r.bool_u8()?;
            }
            "ByteProperty" | "EnumProperty" => {
                enum_name = read_fname(r, cx)?;
            }
            "ArrayProperty" | "SetProperty" | "OptionalProperty" => {
                inner_type = read_fname(r, cx)?;
            }
            "MapProperty" => {
                inner_type = read_fname(r, cx)?;
                value_type = read_fname(r, cx)?;
            }
            _ => {}
        }

        if r.bool_u8()? {
            r.skip(16)?; // PropertyGuid
        }

        let payload_start = r.pos;
        let payload_end = payload_start
            .checked_add(size)
            .ok_or_else(|| IoStoreError::Format(format!("tag payload overflow on {name}")))?;
        if payload_end > r.data.len() {
            return Err(IoStoreError::Format(format!(
                "tagged property {name} ({prop_type}) payload {payload_start}..{payload_end} out of bounds"
            )));
        }

        let val = if prop_type == "BoolProperty" {
            UeValue::Bool(bool_val)
        } else {
            let mut pr = Reader::new(&r.data[payload_start..payload_end]);
            read_tagged_payload(&mut pr, &prop_type, &struct_name, &enum_name, &inner_type, &value_type, cx, depth + 1)
                .unwrap_or_else(|_| UeValue::Bytes(r.data[payload_start..payload_end].to_vec()))
        };
        r.pos = payload_end;
        out.insert(name, val);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn read_tagged_payload(
    r: &mut Reader<'_>,
    prop_type: &str,
    struct_name: &str,
    enum_name: &str,
    inner_type: &str,
    value_type: &str,
    cx: &PropContext<'_>,
    depth: usize,
) -> Result<UeValue> {
    Ok(match prop_type {
        "BoolProperty" => UeValue::Bool(r.bool_u8()?),
        "ByteProperty" => {
            if enum_name.is_empty() || enum_name == "None" {
                UeValue::UInt(u64::from(r.u8()?))
            } else {
                UeValue::Enum(read_fname(r, cx)?)
            }
        }
        "EnumProperty" => UeValue::Enum(read_fname(r, cx)?),
        "Int8Property" => UeValue::Int(i64::from(r.i8()?)),
        "Int16Property" => UeValue::Int(i64::from(r.i16()?)),
        "UInt16Property" => UeValue::UInt(u64::from(r.u16()?)),
        "IntProperty" => UeValue::Int(i64::from(r.i32()?)),
        "UInt32Property" => UeValue::UInt(u64::from(r.u32()?)),
        "Int64Property" => UeValue::Int(r.i64()?),
        "UInt64Property" => UeValue::UInt(r.u64()?),
        "FloatProperty" => UeValue::Float(r.f32()?),
        "DoubleProperty" => UeValue::Double(r.f64()?),
        "StrProperty" | "Utf8StrProperty" | "AnsiStrProperty" => UeValue::Str(r.fstring()?),
        "NameProperty" => UeValue::Name(read_fname(r, cx)?),
        "TextProperty" => UeValue::Text(read_ftext(r, cx, depth + 1)?),
        "ObjectProperty" | "InterfaceProperty" => UeValue::Object(read_fpackage_index(r, cx)?),
        "SoftObjectProperty" => read_soft_object_path(r, cx)?,
        "StructProperty" => read_struct_value(r, struct_name, cx, depth + 1)?,
        "ArrayProperty" => {
            let count = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative array count".into()))?;
            if count > r.remaining() {
                return Err(IoStoreError::Format(format!(
                    "tagged array count {count} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            let elem_struct = if inner_type == "StructProperty" {
                // Tagged StructProperty arrays begin with an inner FPropertyTag describing the element struct.
                let _aname = read_fname(r, cx)?;
                let _atype = read_fname(r, cx)?;
                let _asize = r.i32()?;
                let _aidx = r.i32()?;
                let sname = read_fname(r, cx)?;
                r.skip(16)?;
                if r.bool_u8()? {
                    r.skip(16)?;
                }
                sname
            } else {
                String::new()
            };
            let mut items = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                items.push(read_tagged_payload(r, inner_type, &elem_struct, "", "", "", cx, depth + 1)?);
            }
            UeValue::Array(items)
        }
        "MapProperty" => {
            let rem = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative map rem".into()))?;
            if rem > r.remaining() {
                return Err(IoStoreError::Format(format!(
                    "tagged map remove count {rem} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            for _ in 0..rem {
                let _ = read_tagged_payload(r, inner_type, "", "", "", "", cx, depth + 1)?;
            }
            let count = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("negative map count".into()))?;
            if count.checked_mul(2).is_none_or(|n| n > r.remaining()) {
                return Err(IoStoreError::Format(format!(
                    "tagged map count {count} exceeds remaining {}B",
                    r.remaining()
                )));
            }
            let mut pairs = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                let k = read_tagged_payload(r, inner_type, "", "", "", "", cx, depth + 1)?;
                let v = read_tagged_payload(r, value_type, "", "", "", "", cx, depth + 1)?;
                pairs.push((k, v));
            }
            UeValue::Map(pairs)
        }
        _ => UeValue::Bytes(r.take(r.remaining())?.to_vec()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::PackageObjectIndex;
    use crate::global::test_util::encode_name_batch;
    use crate::usmap::{UsmapProperty, UsmapStruct};
    use crate::zen::PKG_UNVERSIONED_PROPERTIES;

    fn build_test_usmap() -> Usmap {
        // Build a synthetic .usmap with:
        //   enum EBlendMode { Opaque=0, Masked=1 }
        //   struct MaterialParamInfo { Name: Name }
        //   struct MaterialTexParam { ParameterInfo: Struct(MaterialParamInfo), TextureValue: Object }
        //   struct MaterialInstanceConstant { Parent: Object, SRGB: Bool, Tint: Struct(LinearColor), BlendMode: Enum(EBlendMode), TextureParameterValues: Array<Struct(MaterialTexParam)> }
        let names = [
            "EBlendMode",
            "BLEND_Opaque",
            "BLEND_Masked",
            "MaterialParamInfo",
            "Name",
            "MaterialTexParam",
            "ParameterInfo",
            "TextureValue",
            "MaterialInstanceConstant",
            "Parent",
            "SRGB",
            "Tint",
            "LinearColor",
            "BlendMode",
            "TextureParameterValues",
        ];
        let mut p = Vec::new();
        p.extend_from_slice(&(names.len() as u32).to_le_bytes());
        for n in names {
            p.extend_from_slice(&(n.len() as u16).to_le_bytes());
            p.extend_from_slice(n.as_bytes());
        }
        // 1 enum
        p.extend_from_slice(&1u32.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes()); // EBlendMode
        p.extend_from_slice(&2u16.to_le_bytes());
        p.extend_from_slice(&1u32.to_le_bytes()); // BLEND_Opaque
        p.extend_from_slice(&2u32.to_le_bytes()); // BLEND_Masked
        // 3 structs
        p.extend_from_slice(&3u32.to_le_bytes());
        // MaterialParamInfo (1 prop: slot 0 Name)
        p.extend_from_slice(&3u32.to_le_bytes());
        p.extend_from_slice(&u32::MAX.to_le_bytes());
        p.extend_from_slice(&1u16.to_le_bytes());
        p.extend_from_slice(&1u16.to_le_bytes());
        p.extend_from_slice(&0u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&4u32.to_le_bytes());
        p.push(5); // Name

        // MaterialTexParam (2 props: slot 0 ParameterInfo, slot 1 TextureValue)
        p.extend_from_slice(&5u32.to_le_bytes());
        p.extend_from_slice(&u32::MAX.to_le_bytes());
        p.extend_from_slice(&2u16.to_le_bytes());
        p.extend_from_slice(&2u16.to_le_bytes());
        p.extend_from_slice(&0u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&6u32.to_le_bytes());
        p.push(9); // Struct
        p.extend_from_slice(&3u32.to_le_bytes()); // MaterialParamInfo
        p.extend_from_slice(&1u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&7u32.to_le_bytes());
        p.push(4); // Object

        // MaterialInstanceConstant (6 slots total, slot 1 intentionally empty/unmapped to test gap handling!)
        // slot 0: Parent (Object)
        // slot 1: <empty skipped slot>
        // slot 2: SRGB (Bool)
        // slot 3: Tint (Struct LinearColor)
        // slot 4: BlendMode (Enum EBlendMode / Byte)
        // slot 5: TextureParameterValues (Array<Struct MaterialTexParam>)
        p.extend_from_slice(&8u32.to_le_bytes());
        p.extend_from_slice(&u32::MAX.to_le_bytes());
        p.extend_from_slice(&6u16.to_le_bytes());
        p.extend_from_slice(&5u16.to_le_bytes());

        // slot 0: Parent
        p.extend_from_slice(&0u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&9u32.to_le_bytes());
        p.push(4);
        // slot 2: SRGB
        p.extend_from_slice(&2u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&10u32.to_le_bytes());
        p.push(1);
        // slot 3: Tint
        p.extend_from_slice(&3u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&11u32.to_le_bytes());
        p.push(9);
        p.extend_from_slice(&12u32.to_le_bytes());
        // slot 4: BlendMode
        p.extend_from_slice(&4u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&13u32.to_le_bytes());
        p.push(26); // Enum
        p.push(0); // Byte
        p.extend_from_slice(&0u32.to_le_bytes()); // EBlendMode
        // slot 5: TextureParameterValues
        p.extend_from_slice(&5u16.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&14u32.to_le_bytes());
        p.push(8); // Array
        p.push(9); // Struct
        p.extend_from_slice(&5u32.to_le_bytes()); // MaterialTexParam

        let mut usmap = Vec::new();
        usmap.extend_from_slice(&0x30C4u16.to_le_bytes());
        usmap.push(3); // v3
        usmap.push(0); // no versioning
        usmap.push(0); // uncompressed
        usmap.extend_from_slice(&(p.len() as u32).to_le_bytes());
        usmap.extend_from_slice(&(p.len() as u32).to_le_bytes());
        usmap.extend_from_slice(&p);
        Usmap::parse(&usmap, None).unwrap()
    }

    #[test]
    fn deserializes_unversioned_material_instance_with_zero_mask_and_gaps() {
        let usmap = build_test_usmap();
        let pkg_names = encode_name_batch(&["/Game/Characters/Marceline/MI_Marceline", "MI_Marceline", "BaseColor"]);
        let imp_pkg_names =
            encode_name_batch(&["/Game/Materials/M_CharacterMaster", "/Game/Characters/Marceline/T_Marceline_D"]);

        // PackageImport(0, 0) -> M_CharacterMaster; PackageImport(1, 0) -> T_Marceline_D
        let imp0 = PackageObjectIndex(2u64 << 62);
        let imp1 = PackageObjectIndex((2u64 << 62) | (1u64 << 32));

        let imp_off = 52 + pkg_names.len();
        let exp_off = imp_off + 16; // 2 imports
        let bundle_off = exp_off + 72; // 1 export
        let imp_names_off = bundle_off;
        let header_size = imp_names_off + imp_pkg_names.len();

        // Build export payload:
        // Fragment 1: skip=0, value_num=1, has_any_zeroes=0, is_last=0 -> slot 0 (Parent)
        // Fragment 2: skip=1 (skip gap slot 1!), value_num=4 (slots 2,3,4,5), has_any_zeroes=1, is_last=1
        //   zero_mask = 0b0001 -> slot 2 (SRGB) is zero (false!), slots 3,4,5 serialized!
        let mut exp_data = Vec::new();
        let f1: u16 = 1 << 9;
        let f2: u16 = 1 | 0x80 | 0x100 | (4 << 9);
        exp_data.extend_from_slice(&f1.to_le_bytes());
        exp_data.extend_from_slice(&f2.to_le_bytes());
        exp_data.push(0b0001); // SRGB is zero-masked -> false

        // slot 0: Parent = import 0 -> FPackageIndex = -1
        exp_data.extend_from_slice(&(-1i32).to_le_bytes());
        // slot 2: SRGB = zero-masked (0 bytes read)
        // slot 3: Tint (LinearColor = 4x f32)
        for c in [0.9f32, 0.2, 0.4, 1.0] {
            exp_data.extend_from_slice(&c.to_le_bytes());
        }
        // slot 4: BlendMode = 1 (BLEND_Masked)
        exp_data.push(1);
        // slot 5: TextureParameterValues = Array of 1 MaterialTexParam
        exp_data.extend_from_slice(&1i32.to_le_bytes());
        // MaterialTexParam header: skip=0, value_num=2, is_last=1
        exp_data.extend_from_slice(&(0x100u16 | (2 << 9)).to_le_bytes());
        // MaterialParamInfo header: skip=0, value_num=1, is_last=1
        exp_data.extend_from_slice(&(0x100u16 | (1 << 9)).to_le_bytes());
        // Name = "BaseColor" (package name index 2, number 0)
        exp_data.extend_from_slice(&2u32.to_le_bytes());
        exp_data.extend_from_slice(&0u32.to_le_bytes());
        // TextureValue = import 1 -> FPackageIndex = -2
        exp_data.extend_from_slice(&(-2i32).to_le_bytes());
        // bHasGuid = 0
        exp_data.extend_from_slice(&0u32.to_le_bytes());
        // Trailing native tail marker (4 bytes)
        let tail_start = exp_data.len();
        exp_data.extend_from_slice(b"TAIL");

        // Assemble full Zen package chunk
        let mut raw = Vec::new();
        raw.extend_from_slice(&0u32.to_le_bytes()); // bHasVersioningInfo
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes()); // pkg name 0
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&PKG_UNVERSIONED_PROPERTIES.to_le_bytes());
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        raw.extend_from_slice(&(imp_off as i32).to_le_bytes()); // hashes
        raw.extend_from_slice(&(imp_off as i32).to_le_bytes()); // imports
        raw.extend_from_slice(&(exp_off as i32).to_le_bytes()); // exports
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes()); // bundles
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes()); // dep hdrs
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes()); // dep entries
        raw.extend_from_slice(&(imp_names_off as i32).to_le_bytes()); // imported pkg names
        raw.extend_from_slice(&pkg_names);
        raw.extend_from_slice(&imp0.0.to_le_bytes());
        raw.extend_from_slice(&imp1.0.to_le_bytes());
        // Export 0: cooked_serial_offset = 0 (relative to header_size!)
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&(exp_data.len() as u64).to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes()); // MI_Marceline
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.push(0);
        raw.extend_from_slice(&[0u8; 3]);
        raw.extend_from_slice(&imp_pkg_names);
        assert_eq!(raw.len(), header_size);
        raw.extend_from_slice(&exp_data);

        let hdr = ZenPackageHeader::parse(&raw).unwrap();
        assert!(hdr.is_unversioned());
        let cx = PropContext::ue5(&hdr, None, Some(&usmap));
        let slice = hdr.export_data_slice(&raw, 0).unwrap();
        let obj = read_object_properties(slice, "MaterialInstanceConstant", 0, &cx).unwrap();

        assert_eq!(obj.tail_offset, tail_start);
        assert_eq!(&slice[obj.tail_offset..], b"TAIL");
        assert_eq!(
            obj.props.get("Parent").and_then(UeValue::as_object_path).as_deref(),
            Some("/Game/Materials/M_CharacterMaster.M_CharacterMaster")
        );
        assert_eq!(obj.props.get("SRGB").and_then(UeValue::as_bool), Some(false));
        assert_eq!(obj.props.get("Tint").and_then(UeValue::as_linear_color), Some([0.9, 0.2, 0.4, 1.0]));
        assert_eq!(obj.props.get("BlendMode").and_then(UeValue::as_str), Some("EBlendMode::BLEND_Masked"));
        let texs = obj.props.get("TextureParameterValues").and_then(UeValue::as_array).unwrap();
        assert_eq!(texs.len(), 1);
        let t0 = texs[0].as_struct().unwrap();
        assert_eq!(
            t0.get("ParameterInfo").and_then(UeValue::as_struct).and_then(|p| p.get("Name")).and_then(UeValue::as_str),
            Some("BaseColor")
        );
        assert_eq!(
            t0.get("TextureValue").and_then(UeValue::as_object_path).as_deref(),
            Some("/Game/Characters/Marceline/T_Marceline_D.T_Marceline_D")
        );
    }

    #[test]
    fn decodes_ue52_per_platform_and_nanite_override_structs() {
        let mut structs = IndexMap::new();
        structs.insert(
            "BaseMesh".into(),
            UsmapStruct {
                name: "BaseMesh".into(),
                super_struct: None,
                prop_count: 1,
                properties: vec![UsmapProperty {
                    schema_idx: 0,
                    array_size: 1,
                    name: "NaniteOverride".into(),
                    ty: UsmapPropType::Struct("MaterialOverrideNanite".into()),
                }],
            },
        );
        structs.insert(
            "DerivedMesh".into(),
            UsmapStruct {
                name: "DerivedMesh".into(),
                super_struct: Some("BaseMesh".into()),
                prop_count: 1,
                properties: vec![UsmapProperty {
                    schema_idx: 0,
                    array_size: 1,
                    name: "ScreenSize".into(),
                    ty: UsmapPropType::Struct("PerPlatformFloat".into()),
                }],
            },
        );
        let usmap = Usmap::from_parts(IndexMap::new(), structs);

        let pkg_names = encode_name_batch(&["/Game/Test/M", "M", "/Game/Mat/M_Nanite", "M_Nanite"]);
        let imp_off = 44 + pkg_names.len();
        let exp_off = imp_off;
        let bundle_off = exp_off + 72;

        let mut exp = Vec::new();
        // Derived-first slots: slot 0 = ScreenSize (DerivedMesh), slot 1 = NaniteOverride (BaseMesh).
        let frag: u16 = 0x100 | (2 << 9);
        exp.extend_from_slice(&frag.to_le_bytes());
        // PerPlatformFloat: bCooked = 1u32 (4 bytes!), Default = 0.75f32
        exp.extend_from_slice(&1u32.to_le_bytes());
        exp.extend_from_slice(&0.75f32.to_le_bytes());
        // MaterialOverrideNanite: SoftObjectPath (pkg=2, asset=3, sub=""), bEnableOverride=1u32, OverrideMaterial=0
        exp.extend_from_slice(&2u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&3u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0i32.to_le_bytes()); // empty sub_path FString
        exp.extend_from_slice(&1u32.to_le_bytes()); // bEnableOverride = true
        exp.extend_from_slice(&0i32.to_le_bytes()); // OverrideMaterial = None
        // bHasGuid = 0
        exp.extend_from_slice(&0u32.to_le_bytes());

        let mut raw = Vec::new();
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&PKG_UNVERSIONED_PROPERTIES.to_le_bytes());
        raw.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        for off in [imp_off, imp_off, exp_off, bundle_off, bundle_off] {
            raw.extend_from_slice(&(off as i32).to_le_bytes());
        }
        raw.extend_from_slice(&pkg_names);
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&(exp.len() as u64).to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..4 {
            raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        }
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&[0u8; 4]);
        raw.extend_from_slice(&exp);

        let hdr = ZenPackageHeader::parse(&raw).unwrap();
        let cx = PropContext::ue5(&hdr, None, Some(&usmap));
        let slice = hdr.export_data_slice(&raw, 0).unwrap();
        let obj = read_object_properties(slice, "DerivedMesh", 0, &cx).unwrap();
        assert_eq!(obj.tail_offset, exp.len());
        let ss = obj.props.get("ScreenSize").and_then(UeValue::as_struct).unwrap();
        assert_eq!(ss.get("bCooked"), Some(&UeValue::Bool(true)));
        assert_eq!(ss.get("Default"), Some(&UeValue::Float(0.75)));
        let nan = obj.props.get("NaniteOverride").and_then(UeValue::as_struct).unwrap();
        assert_eq!(nan.get("bEnableOverride"), Some(&UeValue::Bool(true)));
    }
}
