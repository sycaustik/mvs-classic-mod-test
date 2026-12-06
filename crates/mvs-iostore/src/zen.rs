//! UE5 Zen Package header parser (`FZenPackageSummary` UE 5.0–5.4, package `NameBatch`, `ImportMap`, and
//! `ExportMap`), resolving top-level export names and UE class paths via [`GlobalScriptObjects`].

use crate::global::{GlobalScriptObjects, MappedName, NameBatch, ObjectIndexKind, PackageObjectIndex};
use crate::toc::Reader;
use crate::{IoStoreError, Result};

/// 72-byte `FExportMapEntry` inside a UE5 Zen Package.
#[derive(Clone, Copy, Debug)]
pub struct ExportMapEntry {
    pub cooked_serial_offset: u64,
    pub cooked_serial_size: u64,
    pub object_name: MappedName,
    pub outer_index: PackageObjectIndex,
    pub class_index: PackageObjectIndex,
    pub super_index: PackageObjectIndex,
    pub template_index: PackageObjectIndex,
    pub public_export_hash: u64,
    pub object_flags: u32,
    pub filter_flags: u8,
}

/// Summary layout variant detected from a Zen Package header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZenSummaryVersion {
    /// UE 5.0 – 5.2 (44-byte summary ending with `GraphDataOffset`).
    Ue50To52,
    /// UE 5.3+ (52-byte summary ending with dependency bundle & imported package name offsets).
    Ue53Plus,
}

/// `EPackageFlags::PKG_UnversionedProperties`.
pub const PKG_UNVERSIONED_PROPERTIES: u32 = 0x0000_2000;
/// `EObjectFlags::RF_ClassDefaultObject`.
pub const RF_CLASS_DEFAULT_OBJECT: u32 = 0x0000_0010;

/// 32-byte `FBulkDataMapEntry` stored between `NameBatch` and `ImportedPublicExportHashes` in UE 5.2+ Zen packages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BulkDataMapEntry {
    pub serial_offset: u64,
    pub duplicate_serial_offset: u64,
    pub serial_size: u64,
    pub flags: u32,
    pub cooked_index: u8,
}

/// Parsed UE5 Zen Package header.
#[derive(Clone, Debug)]
pub struct ZenPackageHeader {
    pub summary_version: ZenSummaryVersion,
    pub has_versioning_info: bool,
    pub header_size: u32,
    pub package_name_raw: MappedName,
    pub package_flags: u32,
    pub cooked_header_size: u32,
    pub names: NameBatch,
    /// UE 5.2+ `BulkDataMap` (`DATA_RESOURCES`), indexed by 4-byte `dataIndex` inside cooked `FBulkData` headers.
    pub bulk_data_map: Vec<BulkDataMapEntry>,
    pub imported_public_export_hashes: Vec<u64>,
    pub imports: Vec<PackageObjectIndex>,
    pub exports: Vec<ExportMapEntry>,
    /// UE 5.3+ `ImportedPackageNames` table (or populated via [`Self::populate_imported_packages`] on UE 5.0–5.2).
    pub imported_package_names: Vec<String>,
    /// UE 5.0–5.2 `GraphData` referenced `FPackageId`s (when present between `GraphDataOffset` and `HeaderSize`).
    pub graph_imported_package_ids: Vec<u64>,
    /// Exact chunk-relative byte offset of each export decoded from `ExportBundleEntries` (`CommandType::Serialize`).
    pub export_bundle_offsets: Vec<Option<u64>>,
}

/// Resolved top-level export metadata from a Zen Package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZenExportInfo {
    pub index: usize,
    pub name: String,
    pub class_path: String,
    pub serial_offset: u64,
    pub serial_size: u64,
    pub is_top_level: bool,
}

const EXPORT_ENTRY_SIZE: usize = 72;
const SUMMARY_UE50_SIZE: usize = 44;
const SUMMARY_UE53_SIZE: usize = 52;

impl ZenPackageHeader {
    /// Parses a UE5 Zen Package header from the raw chunk bytes of an `ExportBundleData` chunk.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = Reader::new(data);
        let b_has_versioning = r.u32()?;
        let header_size = r.u32()?;
        let package_name_raw = MappedName::read(&mut r)?;
        let package_flags = r.u32()?;
        let cooked_header_size = r.u32()?;
        let imported_public_export_hashes_offset = r.i32()?;
        let import_map_offset = r.i32()?;
        let export_map_offset = r.i32()?;
        let export_bundle_entries_offset = r.i32()?;

        if (header_size as usize) > data.len() || (header_size as usize) < SUMMARY_UE50_SIZE {
            return Err(IoStoreError::Format(format!("invalid ZenPackage header_size {header_size}")));
        }

        // Auto-detect UE 5.3+ (52 bytes: dep headers, dep entries, imported package names at 40..52) vs UE 5.0-5.2
        // (44 bytes: GraphDataOffset at 40..44).
        let (summary_version, after_summary, imported_pkg_names_off, graph_data_off, bundle_end_off) = if data.len()
            >= SUMMARY_UE53_SIZE
        {
            let dep_hdr = i32::from_le_bytes(data[40..44].try_into().unwrap());
            let dep_ent = i32::from_le_bytes(data[44..48].try_into().unwrap());
            let imp_pkg = i32::from_le_bytes(data[48..52].try_into().unwrap());
            let hs = header_size as i32;
            let looks_53 =
                dep_hdr >= export_bundle_entries_offset && dep_hdr <= dep_ent && dep_ent <= imp_pkg && imp_pkg <= hs;
            if looks_53 {
                (ZenSummaryVersion::Ue53Plus, SUMMARY_UE53_SIZE, Some(imp_pkg as usize), None, Some(dep_hdr as usize))
            } else {
                let g = usize::try_from(dep_hdr).ok();
                (ZenSummaryVersion::Ue50To52, SUMMARY_UE50_SIZE, None, g, g)
            }
        } else {
            let g = usize::try_from(i32::from_le_bytes(data[40..44].try_into().unwrap())).ok();
            (ZenSummaryVersion::Ue50To52, SUMMARY_UE50_SIZE, None, g, g)
        };

        let mut pos = after_summary;
        if b_has_versioning != 0 {
            // FZenPackageVersioningInfo: ZenVersion(4) + PackageVersion(8) + LicenseeVersion(4) + CustomVersions TArray(4 + n*20)
            let mut vr = Reader::new(data);
            vr.pos = pos;
            vr.skip(16)?;
            let cv_count = vr.u32()? as usize;
            vr.skip(cv_count.checked_mul(20).ok_or_else(|| IoStoreError::Format("custom versions overflow".into()))?)?;
            pos = vr.pos;
        }

        // Package NameBatch starts immediately after summary (+ optional versioning info).
        let (names, after_names_pos) = {
            let mut nr = Reader::new(data);
            nr.pos = pos;
            match NameBatch::read(&mut nr) {
                Ok(n) => (n, nr.pos),
                Err(e) if b_has_versioning == 0 => {
                    // Fallback: try the other summary size in case offsets happened to satisfy both checks.
                    let alt = if after_summary == SUMMARY_UE53_SIZE { SUMMARY_UE50_SIZE } else { SUMMARY_UE53_SIZE };
                    let mut ar = Reader::new(data);
                    ar.pos = alt;
                    match NameBatch::read(&mut ar) {
                        Ok(n) => (n, ar.pos),
                        Err(_) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        };

        // ImportedPublicExportHashes sit between imported_public_export_hashes_offset and import_map_offset.
        let hash_start = usize::try_from(imported_public_export_hashes_offset).map_err(|_| {
            IoStoreError::Format(format!(
                "negative imported_public_export_hashes_offset {imported_public_export_hashes_offset}"
            ))
        })?;
        // ImportMap sits between import_map_offset and export_map_offset (8 bytes per FPackageObjectIndex).
        let imp_start = usize::try_from(import_map_offset)
            .map_err(|_| IoStoreError::Format(format!("negative import_map_offset {import_map_offset}")))?;
        let exp_start = usize::try_from(export_map_offset)
            .map_err(|_| IoStoreError::Format(format!("negative export_map_offset {export_map_offset}")))?;
        let bundle_start = usize::try_from(export_bundle_entries_offset).map_err(|_| {
            IoStoreError::Format(format!("negative export_bundle_entries_offset {export_bundle_entries_offset}"))
        })?;

        if hash_start > imp_start || imp_start > exp_start || exp_start > bundle_start || bundle_start > data.len() {
            return Err(IoStoreError::Format(format!(
                "inconsistent ZenPackage table offsets: hash={hash_start} import={imp_start} export={exp_start} bundle={bundle_start} len={}",
                data.len()
            )));
        }

        // UE 5.2+ BulkDataMap (`EUnrealEngineObjectUE5Version::DATA_RESOURCES`) sits between the end of NameBatch and
        // ImportedPublicExportHashesOffset: `[u64 byte_size][32B FBulkDataMapEntry...]` (with an optional UE 5.4+
        // `[u64 pad_size][pad bytes]` prefix).
        let bulk_data_map = if after_names_pos < hash_start {
            parse_bulk_data_map(&data[after_names_pos..hash_start])
        } else {
            Vec::new()
        };

        let mut hr = Reader::new(&data[hash_start..imp_start]);
        let hash_count = (imp_start - hash_start) / 8;
        let mut imported_public_export_hashes = Vec::with_capacity(hash_count);
        for _ in 0..hash_count {
            imported_public_export_hashes.push(hr.u64()?);
        }

        let mut ir = Reader::new(&data[imp_start..exp_start]);
        let import_count = (exp_start - imp_start) / 8;
        let mut imports = Vec::with_capacity(import_count);
        for _ in 0..import_count {
            imports.push(PackageObjectIndex(ir.u64()?));
        }

        let mut er = Reader::new(&data[exp_start..bundle_start]);
        let export_count = (bundle_start - exp_start) / EXPORT_ENTRY_SIZE;
        let mut exports = Vec::with_capacity(export_count);
        for _ in 0..export_count {
            let cooked_serial_offset = er.u64()?;
            let cooked_serial_size = er.u64()?;
            let object_name = MappedName::read(&mut er)?;
            let outer_index = PackageObjectIndex(er.u64()?);
            let class_index = PackageObjectIndex(er.u64()?);
            let super_index = PackageObjectIndex(er.u64()?);
            let template_index = PackageObjectIndex(er.u64()?);
            let public_export_hash = er.u64()?;
            let object_flags = er.u32()?;
            let filter_flags = er.u8()?;
            er.skip(3)?;
            exports.push(ExportMapEntry {
                cooked_serial_offset,
                cooked_serial_size,
                object_name,
                outer_index,
                class_index,
                super_index,
                template_index,
                public_export_hash,
                object_flags,
                filter_flags,
            });
        }

        // Parse FExportBundleEntry[] (8 bytes each: LocalExportIndex: u32, CommandType: u32) between
        // ExportBundleEntriesOffset and GraphDataOffset / DependencyBundleHeadersOffset.
        let mut export_bundle_offsets = vec![None; exports.len()];
        let bundle_end = bundle_end_off.unwrap_or(header_size as usize).min(header_size as usize);
        if bundle_end > bundle_start && (bundle_end - bundle_start).is_multiple_of(8) && !exports.is_empty() {
            let mut valid = true;
            let mut cursor = u64::from(header_size);
            let mut seen_serialize = 0usize;
            for chunk in data[bundle_start..bundle_end].as_chunks::<8>().0 {
                let local_idx = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
                let cmd = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                if local_idx >= exports.len() || cmd > 1 {
                    valid = false;
                    break;
                }
                if cmd == 1 {
                    export_bundle_offsets[local_idx] = Some(cursor);
                    cursor = cursor.saturating_add(exports[local_idx].cooked_serial_size);
                    seen_serialize += 1;
                }
            }
            if !valid || seen_serialize != exports.len() {
                export_bundle_offsets.fill(None);
            }
        }

        // UE 5.3+ stores ImportedPackageNames as an FNameBatchLoader or array of package names at the tail of the header.
        let mut imported_package_names = Vec::new();
        if let Some(off) = imported_pkg_names_off
            && off < header_size as usize
            && off >= bundle_start
        {
            let slice = &data[off..header_size as usize];
            let mut pr = Reader::new(slice);
            if let Ok(batch) = NameBatch::read(&mut pr) {
                imported_package_names = batch.names;
            }
        }

        // UE 5.0–5.2 GraphData (at GraphDataOffset..HeaderSize) lists referenced FPackageIds + external arcs.
        let mut graph_imported_package_ids = Vec::new();
        if let Some(off) = graph_data_off
            && off >= bundle_start
            && off < header_size as usize
            && let Some(ids) = parse_ue50_graph_data(&data[off..header_size as usize])
        {
            graph_imported_package_ids = ids;
        }

        Ok(Self {
            summary_version,
            has_versioning_info: b_has_versioning != 0,
            header_size,
            package_name_raw,
            package_flags,
            cooked_header_size,
            names,
            bulk_data_map,
            imported_public_export_hashes,
            imports,
            exports,
            imported_package_names,
            graph_imported_package_ids,
            export_bundle_offsets,
        })
    }

    /// Populates `imported_package_names` on UE 5.0–5.2 packages using `FIoContainerHeader` imports (or `GraphData`)
    /// and the mounted `IoStoreSet` `FPackageId -> path` table so `PackageImport` indices resolve to UE asset paths.
    pub fn populate_imported_packages(&mut self, package_id: u64, set: &crate::container::IoStoreSet) {
        if !self.imported_package_names.is_empty() {
            return;
        }
        let ids: &[u64] =
            set.imported_packages(package_id).filter(|s| !s.is_empty()).unwrap_or(&self.graph_imported_package_ids);
        if ids.is_empty() {
            return;
        }
        self.imported_package_names = ids
            .iter()
            .map(|&id| set.package_path(id).map(str::to_owned).unwrap_or_else(|| format!("Package({id:#018x})")))
            .collect();
    }

    /// True when the package uses UE5 unversioned property serialization (`PKG_UnversionedProperties`).
    pub fn is_unversioned(&self) -> bool {
        (self.package_flags & PKG_UNVERSIONED_PROPERTIES) != 0
    }

    /// Resolves the package's own name (e.g. `/Game/Panda_Main/Characters/C031/character_C031`).
    pub fn package_name(&self, global: Option<&GlobalScriptObjects>) -> Option<String> {
        self.package_name_raw.resolve(Some(&self.names), global.map(|g| &g.names))
    }

    /// Resolves an `FName` (`raw_index`, `number`) stored inside a Zen package export stream.
    pub fn resolve_fname(&self, raw_index: u32, number: u32, global: Option<&GlobalScriptObjects>) -> Option<String> {
        MappedName { raw_index, number }.resolve(Some(&self.names), global.map(|g| &g.names))
    }

    /// Rebases a legacy cooked `.uasset` offset (`>= cooked_header_size`) into the Zen package chunk (`header_size + ...`).
    pub fn rebase_cooked_offset(&self, cooked_offset: i64) -> Option<usize> {
        if self.cooked_header_size > 0 && cooked_offset >= i64::from(self.cooked_header_size) {
            let rel = (cooked_offset - i64::from(self.cooked_header_size)) as usize;
            (self.header_size as usize).checked_add(rel)
        } else {
            usize::try_from(cooked_offset).ok()
        }
    }

    /// Returns the raw serialized byte slice for export `export_idx` within the package chunk `raw`.
    ///
    /// Uses `ExportBundleEntries` serialize order when present, otherwise rebases `cooked_serial_offset` from
    /// `cooked_header_size` to `header_size` (falling back to `header_size + cooked_serial_offset` for zero-based
    /// offsets).
    pub fn export_data_slice<'a>(&self, raw: &'a [u8], export_idx: usize) -> Result<&'a [u8]> {
        let exp = self
            .exports
            .get(export_idx)
            .ok_or_else(|| IoStoreError::NotFound(format!("ZenPackage export {export_idx} out of range")))?;
        let start = if let Some(off) = self.export_bundle_offsets.get(export_idx).copied().flatten() {
            off as usize
        } else if self.cooked_header_size > 0 && exp.cooked_serial_offset >= u64::from(self.cooked_header_size) {
            (self.header_size as usize)
                .checked_add((exp.cooked_serial_offset - u64::from(self.cooked_header_size)) as usize)
                .ok_or_else(|| IoStoreError::Format("export offset overflow".into()))?
        } else {
            (self.header_size as usize)
                .checked_add(exp.cooked_serial_offset as usize)
                .ok_or_else(|| IoStoreError::Format("export offset overflow".into()))?
        };
        let end = start
            .checked_add(exp.cooked_serial_size as usize)
            .ok_or_else(|| IoStoreError::Format("export size overflow".into()))?;
        raw.get(start..end).ok_or_else(|| {
            IoStoreError::Format(format!(
                "export {export_idx} slice {start}..{end} out of bounds (len {}, hdr={}, cooked_hdr={}, raw_off={})",
                raw.len(),
                self.header_size,
                self.cooked_header_size,
                exp.cooked_serial_offset
            ))
        })
    }

    /// Resolves a UE `FPackageIndex` (`0` = null, `> 0` = local export `idx-1`, `< 0` = import `-idx-1`) into an object
    /// path string.
    pub fn resolve_fpackage_index(&self, idx: i32, global: Option<&GlobalScriptObjects>) -> Option<String> {
        if idx == 0 {
            return None;
        }
        if idx > 0 {
            let ei = (idx - 1) as usize;
            return Some(self.export_object_path(ei, global));
        }
        let ii = (idx.unsigned_abs() - 1) as usize;
        let poi = *self.imports.get(ii)?;
        Some(self.resolve_index(poi, global))
    }

    /// Full object path of local export `ei` (e.g. `/Game/Foo/Bar.Bar` or `/Game/Foo/Bar.Outer:Inner`).
    pub fn export_object_path(&self, ei: usize, global: Option<&GlobalScriptObjects>) -> String {
        let gnames = global.map(|g| &g.names);
        let mut parts = Vec::new();
        let mut cur = ei;
        for _ in 0..16 {
            let Some(e) = self.exports.get(cur) else { break };
            let name = e.object_name.resolve(Some(&self.names), gnames).unwrap_or_else(|| format!("export_{cur}"));
            parts.push(name);
            match e.outer_index.kind() {
                ObjectIndexKind::Export(parent) if parent != cur => cur = parent,
                _ => break,
            }
        }
        parts.reverse();
        let pkg = self.package_name(global).unwrap_or_default();
        if parts.is_empty() {
            return pkg;
        }
        let mut out = if pkg.is_empty() { parts[0].clone() } else { format!("{pkg}.{}", parts[0]) };
        for seg in parts.iter().skip(1) {
            out.push(':');
            out.push_str(seg);
        }
        out
    }

    /// Short UE class/struct name of export `idx` (e.g. `"Texture2D"` from `"/Script/Engine.Texture2D"`), suitable for
    /// `.usmap` schema lookup.
    pub fn export_class_short_name(&self, idx: usize, global: Option<&GlobalScriptObjects>) -> String {
        let Some(e) = self.exports.get(idx) else { return String::new() };
        let full = self.resolve_index(e.class_index, global);
        full.rsplit(['.', ':']).next().unwrap_or(&full).to_owned()
    }

    /// Lists all exports with resolved names and UE class paths (script imports via `global`, local exports via name).
    pub fn resolved_exports(&self, global: Option<&GlobalScriptObjects>) -> Vec<ZenExportInfo> {
        let gnames = global.map(|g| &g.names);
        self.exports
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let name = e.object_name.resolve(Some(&self.names), gnames).unwrap_or_else(|| format!("export_{i}"));
                let class_path = self.resolve_index(e.class_index, global);
                ZenExportInfo {
                    index: i,
                    name,
                    class_path,
                    serial_offset: e.cooked_serial_offset,
                    serial_size: e.cooked_serial_size,
                    is_top_level: e.outer_index.is_null(),
                }
            })
            .collect()
    }

    fn resolve_index(&self, idx: PackageObjectIndex, global: Option<&GlobalScriptObjects>) -> String {
        match idx.kind() {
            ObjectIndexKind::Null => "(none)".into(),
            ObjectIndexKind::ScriptImport(_) => {
                global.and_then(|g| g.resolve_path(idx)).unwrap_or_else(|| format!("ScriptImport({:#x})", idx.0))
            }
            ObjectIndexKind::Export(ei) => self
                .exports
                .get(ei)
                .and_then(|e| e.object_name.resolve(Some(&self.names), global.map(|g| &g.names)))
                .map(|n| format!("Export({n})"))
                .unwrap_or_else(|| format!("Export({ei})")),
            ObjectIndexKind::PackageImport { imported_package_index, imported_public_export_hash_index } => {
                if let Some(pkg) = self.imported_package_names.get(imported_package_index as usize) {
                    let asset = pkg.rsplit('/').next().unwrap_or(pkg);
                    format!("{pkg}.{asset}")
                } else {
                    format!("PackageImport({imported_package_index}:{imported_public_export_hash_index})")
                }
            }
        }
    }
}

/// Parses UE 5.2+ `BulkDataMap` (`[u64 byte_size][32B FBulkDataMapEntry...]`, or UE 5.4+ `[u64 pad][pad][byte_size][entries]`)
/// between the end of `NameBatch` and `ImportedPublicExportHashesOffset`.
fn parse_bulk_data_map(slice: &[u8]) -> Vec<BulkDataMapEntry> {
    const ENTRY_SIZE: usize = 32;
    let parse_entries = |bytes: &[u8]| -> Vec<BulkDataMapEntry> {
        let count = bytes.len() / ENTRY_SIZE;
        let mut out = Vec::with_capacity(count);
        for chunk in bytes.as_chunks::<ENTRY_SIZE>().0 {
            let serial_offset = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
            let duplicate_serial_offset = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
            let serial_size = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
            let flags = u32::from_le_bytes(chunk[24..28].try_into().unwrap());
            let cooked_index = chunk[28];
            out.push(BulkDataMapEntry { serial_offset, duplicate_serial_offset, serial_size, flags, cooked_index });
        }
        out
    };
    if slice.len() < 8 {
        return Vec::new();
    }
    let first = u64::from_le_bytes(slice[0..8].try_into().unwrap()) as usize;
    if first.is_multiple_of(ENTRY_SIZE) && 8usize.checked_add(first) == Some(slice.len()) {
        return parse_entries(&slice[8..]);
    }
    if let Some(after_pad) = 8usize.checked_add(first)
        && after_pad + 8 <= slice.len()
    {
        let map_bytes = u64::from_le_bytes(slice[after_pad..after_pad + 8].try_into().unwrap()) as usize;
        if map_bytes.is_multiple_of(ENTRY_SIZE)
            && after_pad.checked_add(8).and_then(|o| o.checked_add(map_bytes)) == Some(slice.len())
        {
            return parse_entries(&slice[after_pad + 8..]);
        }
    }
    Vec::new()
}

/// Parses UE 5.0–5.2 `GraphData` (`ReferencedPackagesCount` + `(FPackageId, TArray<FArc>)` pairs) when it occupies
/// `GraphDataOffset..HeaderSize` cleanly.
fn parse_ue50_graph_data(slice: &[u8]) -> Option<Vec<u64>> {
    let mut r = Reader::new(slice);
    let count = usize::try_from(r.i32().ok()?).ok()?;
    if count > 65536 {
        return None;
    }
    let mut ids = Vec::with_capacity(count);
    for _ in 0..count {
        let pkg_id = r.u64().ok()?;
        let arcs = usize::try_from(r.i32().ok()?).ok()?;
        let skip_bytes = arcs.checked_mul(8)?;
        r.skip(skip_bytes).ok()?;
        ids.push(pkg_id);
    }
    (r.pos == slice.len()).then_some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::test_util::encode_name_batch;

    #[test]
    fn parses_ue53_zen_package_header_and_resolves_exports() {
        // Build global script objects with /Script/MultiVersus.CharacterData
        let mut g_raw = encode_name_batch(&["/Script/MultiVersus", "CharacterData"]);
        g_raw.extend_from_slice(&2i32.to_le_bytes());
        let pkg_id = PackageObjectIndex((1u64 << 62) | 1);
        let cls_id = PackageObjectIndex((1u64 << 62) | 2);
        for (ni, gi, oi) in [(0u32, pkg_id.0, u64::MAX), (1u32, cls_id.0, pkg_id.0)] {
            g_raw.extend_from_slice(&((2u32 << 30) | ni).to_le_bytes());
            g_raw.extend_from_slice(&0u32.to_le_bytes());
            g_raw.extend_from_slice(&gi.to_le_bytes());
            g_raw.extend_from_slice(&oi.to_le_bytes());
            g_raw.extend_from_slice(&u64::MAX.to_le_bytes());
        }
        let global = GlobalScriptObjects::parse(&g_raw).unwrap();

        // Build UE 5.3 ZenPackage header (52-byte summary)
        let names = encode_name_batch(&["/Game/Characters/Marceline/character_marceline", "character_marceline"]);
        let imp_off = SUMMARY_UE53_SIZE + names.len();
        let exp_off = imp_off + 8; // 1 import
        let bundle_off = exp_off + EXPORT_ENTRY_SIZE; // 1 export
        let header_size = bundle_off;

        let mut buf = Vec::new();
        buf.extend_from_slice(&0u32.to_le_bytes()); // bHasVersioningInfo = 0
        buf.extend_from_slice(&(header_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // package name index 0 (Package type)
        buf.extend_from_slice(&0u32.to_le_bytes()); // number
        buf.extend_from_slice(&0u32.to_le_bytes()); // packageFlags
        buf.extend_from_slice(&(header_size as u32).to_le_bytes()); // cookedHeaderSize
        buf.extend_from_slice(&(imp_off as i32).to_le_bytes()); // importedPublicExportHashesOffset
        buf.extend_from_slice(&(imp_off as i32).to_le_bytes()); // importMapOffset
        buf.extend_from_slice(&(exp_off as i32).to_le_bytes()); // exportMapOffset
        buf.extend_from_slice(&(bundle_off as i32).to_le_bytes()); // exportBundleEntriesOffset
        buf.extend_from_slice(&(bundle_off as i32).to_le_bytes()); // depBundleHeadersOffset (UE 5.3)
        buf.extend_from_slice(&(bundle_off as i32).to_le_bytes()); // depBundleEntriesOffset
        buf.extend_from_slice(&(bundle_off as i32).to_le_bytes()); // importedPackageNamesOffset
        assert_eq!(buf.len(), SUMMARY_UE53_SIZE);

        buf.extend_from_slice(&names);
        buf.extend_from_slice(&cls_id.0.to_le_bytes()); // 1 import

        // 1 export (72 bytes)
        buf.extend_from_slice(&(header_size as u64).to_le_bytes()); // cookedSerialOffset
        buf.extend_from_slice(&64u64.to_le_bytes()); // cookedSerialSize
        buf.extend_from_slice(&1u32.to_le_bytes()); // objectName = "character_marceline"
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes()); // outer = NULL (top-level)
        buf.extend_from_slice(&cls_id.0.to_le_bytes()); // class = CharacterData
        buf.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes()); // super
        buf.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes()); // template
        buf.extend_from_slice(&0u64.to_le_bytes()); // publicExportHash
        buf.extend_from_slice(&0u32.to_le_bytes()); // objectFlags
        buf.push(0); // filterFlags
        buf.extend_from_slice(&[0u8; 3]);
        assert_eq!(buf.len(), header_size);

        let hdr = ZenPackageHeader::parse(&buf).unwrap();
        assert_eq!(hdr.summary_version, ZenSummaryVersion::Ue53Plus);
        assert_eq!(hdr.package_name(Some(&global)).as_deref(), Some("/Game/Characters/Marceline/character_marceline"));
        let exps = hdr.resolved_exports(Some(&global));
        assert_eq!(exps.len(), 1);
        assert_eq!(exps[0].name, "character_marceline");
        assert_eq!(exps[0].class_path, "/Script/MultiVersus.CharacterData");
        assert!(exps[0].is_top_level);
    }

    #[test]
    fn rebases_ue52_cooked_header_and_bundle_entries() {
        // Build a UE 5.2 (44-byte summary) 2-export ZenPackage where cooked_header_size (1000) > header_size,
        // and ExportBundleEntries serializes export 1 before export 0.
        let names = encode_name_batch(&["/Game/Test/Multi", "Exp0", "Exp1"]);
        let imp_off = SUMMARY_UE50_SIZE + names.len();
        let exp_off = imp_off;
        let bundle_off = exp_off + 2 * EXPORT_ENTRY_SIZE;
        let graph_off = bundle_off + 4 * 8; // 2 Create + 2 Serialize entries
        let header_size = graph_off;
        let cooked_header_size = 1000u32;

        let mut buf = Vec::new();
        buf.extend_from_slice(&0u32.to_le_bytes()); // bHasVersioningInfo
        buf.extend_from_slice(&(header_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&cooked_header_size.to_le_bytes());
        buf.extend_from_slice(&(imp_off as i32).to_le_bytes());
        buf.extend_from_slice(&(imp_off as i32).to_le_bytes());
        buf.extend_from_slice(&(exp_off as i32).to_le_bytes());
        buf.extend_from_slice(&(bundle_off as i32).to_le_bytes());
        buf.extend_from_slice(&(graph_off as i32).to_le_bytes());
        assert_eq!(buf.len(), SUMMARY_UE50_SIZE);

        buf.extend_from_slice(&names);
        // Export 0: cooked_serial_offset = 1006, size = 4
        // Export 1: cooked_serial_offset = 1000, size = 6
        for (off, sz, name_idx) in [(1006u64, 4u64, 1u32), (1000u64, 6u64, 2u32)] {
            buf.extend_from_slice(&off.to_le_bytes());
            buf.extend_from_slice(&sz.to_le_bytes());
            buf.extend_from_slice(&name_idx.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            for _ in 0..4 {
                buf.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
            }
            buf.extend_from_slice(&0u64.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&[0u8; 4]);
        }
        // ExportBundleEntries: Create 1, Create 0, Serialize 1 (6 bytes), Serialize 0 (4 bytes)
        for (idx, cmd) in [(1u32, 0u32), (0, 0), (1, 1), (0, 1)] {
            buf.extend_from_slice(&idx.to_le_bytes());
            buf.extend_from_slice(&cmd.to_le_bytes());
        }
        assert_eq!(buf.len(), header_size);
        buf.extend_from_slice(b"EXP1!!");
        buf.extend_from_slice(b"EXP0");

        let hdr = ZenPackageHeader::parse(&buf).unwrap();
        assert_eq!(hdr.summary_version, ZenSummaryVersion::Ue50To52);
        assert_eq!(hdr.export_data_slice(&buf, 1).unwrap(), b"EXP1!!");
        assert_eq!(hdr.export_data_slice(&buf, 0).unwrap(), b"EXP0");
        assert_eq!(hdr.rebase_cooked_offset(1006), Some(header_size + 6));
    }
}
