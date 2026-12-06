//! Player-local static UE5 UHT reflection extractor (`MultiVersus-Win64-Shipping.exe` -> [`Usmap`]).
//!
//! Scans the player's own PE32+ executable `.text`, `.pdata`, and `.rdata` sections to locate the three UE5 UHT
//! registration helpers (`UECodeGen_Private::ConstructUEnum`, `ConstructUScriptStruct`, and `ConstructUClass`),
//! self-calibrates `FEnumParams` / `FStructParams` / `FClassParams` / `FPropertyParamsBase` struct layouts against
//! canonical Engine types (`EBlendMode`, `LinearColor`, `MaterialInstance`), and reconstructs a full [`Usmap`] schema
//! in memory without any external `.usmap` file or runtime dumper.

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use indexmap::IndexMap;
use rayon::prelude::*;

use crate::usmap::{Usmap, UsmapPropType, UsmapProperty, UsmapStruct};
use crate::{IoStoreError, Result};

/// Result of statically extracting UE5 reflection schemas from a local Shipping executable.
#[derive(Clone, Debug)]
pub struct ExeSchemaReport {
    pub usmap: Usmap,
    pub structs_extracted: usize,
    pub classes_extracted: usize,
    pub enums_extracted: usize,
    pub elapsed_ms: u64,
    pub layout_summary: String,
}

/// Extracts a UE5 [`Usmap`] reflection schema directly from a local `*-Win64-Shipping.exe` on disk.
pub fn extract_usmap_from_exe(exe_path: &Path) -> Result<ExeSchemaReport> {
    let bytes = std::fs::read(exe_path).map_err(|e| IoStoreError::Io(exe_path.to_path_buf(), e))?;
    extract_usmap_from_exe_bytes(&bytes)
}

/// Extracts a UE5 [`Usmap`] reflection schema from an in-memory PE32+ executable image.
pub fn extract_usmap_from_exe_bytes(exe: &[u8]) -> Result<ExeSchemaReport> {
    let start = Instant::now();
    let pe = PeImage::parse(exe)?;
    let calls_by_callee = collect_rdata_rdx_calls(&pe);
    if calls_by_callee.is_empty() {
        return Err(IoStoreError::Format("no UHT registration call sites found in executable".into()));
    }

    let mut ranked: Vec<(u32, usize)> = calls_by_callee.iter().map(|(&callee, list)| (callee, list.len())).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_callees: Vec<u32> = ranked.into_iter().take(64).map(|(c, _)| c).collect();

    // 1. Locate ConstructUEnum and extract all UEnums (callee_rva -> enum name + enumerators).
    let mut enum_callee = None;
    let mut enum_by_func: HashMap<u32, String> = HashMap::new();
    let mut enums: IndexMap<String, IndexMap<i64, String>> = IndexMap::new();
    let mut enum_layout_desc = String::from("none");
    for &callee in &top_callees {
        let sites = &calls_by_callee[&callee];
        if let Some(layout) = calibrate_enum_params(&pe, sites) {
            enum_callee = Some(callee);
            enum_layout_desc =
                format!("name+{:#x},items+{:#x},cnt+{:#x}", layout.name_off, layout.enumerators_off, layout.count_off);
            for s in sites {
                if let Some((ename, vals)) = read_enum(&pe, s.rdx_rva, layout) {
                    enum_by_func.insert(s.caller_rva, ename.clone());
                    enums.entry(ename).or_insert(vals);
                }
            }
            break;
        }
    }

    // 2. Locate ConstructUScriptStruct and calibrate FStructParams + FPropertyParamsBase on LinearColor.
    let mut struct_callee = None;
    let mut struct_layout = None;
    let mut prop_layout = None;
    for &callee in &top_callees {
        if Some(callee) == enum_callee {
            continue;
        }
        let sites = &calls_by_callee[&callee];
        if let Some((sl, pl)) = calibrate_struct_and_prop_params(&pe, sites) {
            struct_callee = Some(callee);
            struct_layout = Some(sl);
            prop_layout = Some(pl);
            break;
        }
    }
    let (Some(struct_callee), Some(sl), Some(mut pl)) = (struct_callee, struct_layout, prop_layout) else {
        return Err(IoStoreError::Format(
            "could not locate UE5 ConstructUScriptStruct (LinearColor anchor not found)".into(),
        ));
    };

    let struct_sites = &calls_by_callee[&struct_callee];
    let mut struct_by_func: HashMap<u32, String> = HashMap::new();
    for s in struct_sites {
        if let Some(name) = read_struct_name(&pe, s.rdx_rva, sl) {
            struct_by_func.insert(s.caller_rva, name);
        }
    }

    // Refine struct/enum function pointer offsets inside FStructPropertyParams / FEnumPropertyParams / FBytePropertyParams.
    calibrate_prop_ref_offsets(&pe, struct_sites, sl, &struct_by_func, &enum_by_func, &mut pl);

    // 3. Locate ConstructUClass via FClassRegisterCompiledInInfo entries in .rdata/.data.
    let class_candidates: Vec<u32> =
        top_callees.iter().copied().filter(|&c| Some(c) != enum_callee && c != struct_callee).collect();
    let (class_callee, class_names_raw, total_class_sites, rcx_locked) =
        find_class_callee_and_names(&pe, &class_candidates, &calls_by_callee)?;

    // Determine whether FClassRegisterCompiledInInfo stores C++ prefixes ("UTexture2D", "AActor") and strip them.
    let strip_prefix = detect_class_prefix(&class_names_raw);
    let mut class_by_func: HashMap<u32, String> = HashMap::with_capacity(class_names_raw.len());
    for (func_rva, raw_name) in class_names_raw {
        let clean = if strip_prefix { strip_ue_class_prefix(&raw_name) } else { raw_name };
        class_by_func.insert(func_rva, clean);
    }

    let class_sites = &calls_by_callee[&class_callee];
    let class_layout = calibrate_class_params(&pe, class_sites, &class_by_func, pl)?;

    // Re-run struct/enum ref offset calibration including class properties in case structs had few Enum properties.
    if pl.enum_func_off.is_none() || pl.struct_func_off.is_none() {
        calibrate_prop_ref_offsets_from_classes(
            &pe,
            class_sites,
            class_layout,
            &struct_by_func,
            &enum_by_func,
            &mut pl,
        );
    }

    // 4. Reconstruct all UScriptStructs and UClasses in Usmap format.
    let mut structs: IndexMap<String, UsmapStruct> =
        IndexMap::with_capacity(struct_sites.len() + class_sites.len() + 1);
    let mut unresolved_struct_refs = 0usize;
    let mut map_key_first_hits = 0usize;
    let mut map_val_first_hits = 0usize;
    let mut skipped_editor_only = 0usize;

    let mut structs_extracted = 0usize;
    for s in struct_sites {
        let Some(name) = struct_by_func.get(&s.caller_rva) else { continue };
        let super_struct = pe
            .read_u64_rva(s.rdx_rva + sl.super_func_off)
            .filter(|&va| va != 0)
            .and_then(|va| pe.va_to_rva(va))
            .map(|r| pe.follow_thunk(r))
            .and_then(|r| struct_by_func.get(&r).cloned())
            .filter(|sup| sup != name);

        let prop_ptrs = read_ptr_array(&pe, s.rdx_rva + sl.prop_array_off, s.rdx_rva + sl.num_props_off, sl.num_u16);
        let (prop_count, properties) = decode_property_list(
            &pe,
            &prop_ptrs,
            pl,
            &struct_by_func,
            &enum_by_func,
            &mut unresolved_struct_refs,
            &mut map_key_first_hits,
            &mut map_val_first_hits,
            &mut skipped_editor_only,
        );
        insert_preferred_struct(&mut structs, UsmapStruct { name: name.clone(), super_struct, prop_count, properties });
        structs_extracted += 1;
    }

    let mut classes_extracted = 0usize;
    for s in class_sites {
        let Some(name) = class_by_func.get(&s.caller_rva) else { continue };
        let (dep_cnt, prop_cnt) = read_class_counts(&pe, s.rdx_rva, class_layout);
        let dep_ptrs = read_ptr_array_count(&pe, s.rdx_rva + class_layout.dep_arr_off, dep_cnt);
        let super_struct = dep_ptrs
            .iter()
            .filter_map(|&va| pe.va_to_rva(va))
            .map(|r| pe.follow_thunk(r))
            .find_map(|r| class_by_func.get(&r).filter(|sup| *sup != name).cloned());

        let prop_ptrs = read_ptr_array_count(&pe, s.rdx_rva + class_layout.prop_arr_off, prop_cnt);
        let (prop_count, properties) = decode_property_list(
            &pe,
            &prop_ptrs,
            pl,
            &struct_by_func,
            &enum_by_func,
            &mut unresolved_struct_refs,
            &mut map_key_first_hits,
            &mut map_val_first_hits,
            &mut skipped_editor_only,
        );
        insert_preferred_struct(&mut structs, UsmapStruct { name: name.clone(), super_struct, prop_count, properties });
        classes_extracted += 1;
    }

    // CoreUObject::UObject is an intrinsic class with 0 UPROPERTY slots; ensure it exists so lookups resolve cleanly.
    structs.entry("Object".into()).or_insert_with(|| UsmapStruct {
        name: "Object".into(),
        super_struct: None,
        prop_count: 0,
        properties: Vec::new(),
    });

    let enums_extracted = enums.len();
    let usmap = Usmap::from_parts(enums, structs);
    let layout_summary = format!(
        "enum({enum_layout_desc}), struct(name+{:#x},super+{:#x},props+{:#x},cnt+{:#x}), \
         prop(flags+{:#x},dim+{:#x}/{}b,off+{:#x}/{}b,sref+{:?},eref+{:?}), \
         class(deps+{:#x},props+{:#x},{:?},matched={}/{},rcx={},prefix={}), unresolved_sref={}, skipped_editor={}, map_key_order={}:{}",
        sl.name_off,
        sl.super_func_off,
        sl.prop_array_off,
        sl.num_props_off,
        pl.flags_off,
        pl.array_dim_off,
        if pl.array_dim_u16 { 2 } else { 4 },
        pl.offset_off,
        if pl.offset_u16 { 2 } else { 4 },
        pl.struct_func_off,
        pl.enum_func_off,
        class_layout.dep_arr_off,
        class_layout.prop_arr_off,
        class_layout.counts_kind,
        class_by_func.len(),
        total_class_sites,
        rcx_locked,
        strip_prefix,
        unresolved_struct_refs,
        skipped_editor_only,
        map_key_first_hits,
        map_val_first_hits,
    );

    Ok(ExeSchemaReport {
        usmap,
        structs_extracted,
        classes_extracted,
        enums_extracted,
        elapsed_ms: start.elapsed().as_millis() as u64,
        layout_summary,
    })
}

fn insert_preferred_struct(map: &mut IndexMap<String, UsmapStruct>, entry: UsmapStruct) {
    if let Some(existing) = map.get(&entry.name)
        && existing.properties.len() >= entry.properties.len()
        && existing.super_struct.is_some()
    {
        return;
    }
    map.insert(entry.name.clone(), entry);
}

// --- Safe PE32+ image & `.pdata` helper ---

#[derive(Clone, Debug)]
struct PeSection {
    rva: u32,
    vsize: u32,
    raw: u32,
    raw_size: u32,
    executable: bool,
    readable_data: bool,
}

#[derive(Clone, Copy, Debug)]
struct RuntimeFunc {
    begin_rva: u32,
    end_rva: u32,
    unwind_rva: u32,
}

struct PeImage<'a> {
    data: &'a [u8],
    image_base: u64,
    sections: Vec<PeSection>,
    pdata: Vec<RuntimeFunc>,
}

impl<'a> PeImage<'a> {
    fn parse(data: &'a [u8]) -> Result<Self> {
        if u16_le(data, 0) != Some(0x5A4D) {
            return Err(IoStoreError::Format("not a PE executable (missing MZ header)".into()));
        }
        let pe = u32_le(data, 0x3C).ok_or_else(|| IoStoreError::Format("truncated DOS header".into()))? as usize;
        if u32_le(data, pe) != Some(0x0000_4550) {
            return Err(IoStoreError::Format("not a PE executable (missing PE signature)".into()));
        }
        let num_sections =
            u16_le(data, pe + 6).ok_or_else(|| IoStoreError::Format("truncated COFF header".into()))? as usize;
        let opt_size =
            u16_le(data, pe + 20).ok_or_else(|| IoStoreError::Format("truncated COFF header".into()))? as usize;
        let opt = pe + 24;
        let opt_magic = u16_le(data, opt).ok_or_else(|| IoStoreError::Format("truncated optional header".into()))?;
        if opt_magic != 0x020B {
            return Err(IoStoreError::Format(format!("expected PE32+ (0x20B), got {opt_magic:#x}")));
        }
        let image_base = u64_le(data, opt + 24).ok_or_else(|| IoStoreError::Format("truncated ImageBase".into()))?;
        let num_dirs = u32_le(data, opt + 108).unwrap_or(0);
        let (pdata_rva, pdata_size) = if num_dirs > 3 && opt_size >= 144 {
            (u32_le(data, opt + 136).unwrap_or(0), u32_le(data, opt + 140).unwrap_or(0))
        } else {
            (0, 0)
        };

        let mut sec_off = opt + opt_size;
        let mut sections = Vec::with_capacity(num_sections);
        for _ in 0..num_sections {
            let vsize = u32_le(data, sec_off + 8).ok_or_else(|| IoStoreError::Format("truncated section".into()))?;
            let rva = u32_le(data, sec_off + 12).ok_or_else(|| IoStoreError::Format("truncated section".into()))?;
            let raw_size =
                u32_le(data, sec_off + 16).ok_or_else(|| IoStoreError::Format("truncated section".into()))?;
            let raw = u32_le(data, sec_off + 20).ok_or_else(|| IoStoreError::Format("truncated section".into()))?;
            let chars = u32_le(data, sec_off + 36).ok_or_else(|| IoStoreError::Format("truncated section".into()))?;
            let executable = (chars & 0x2000_0000) != 0;
            let readable = (chars & 0x4000_0000) != 0;
            sections.push(PeSection { rva, vsize, raw, raw_size, executable, readable_data: readable && !executable });
            sec_off += 40;
        }

        let mut img = Self { data, image_base, sections, pdata: Vec::new() };
        if pdata_rva != 0
            && pdata_size >= 12
            && let Some(off) = img.rva_to_off(pdata_rva, pdata_size as usize)
        {
            let slice = &data[off..off + (pdata_size as usize)];
            let count = slice.len() / 12;
            let mut pdata = Vec::with_capacity(count);
            for chunk in slice.as_chunks::<12>().0 {
                let begin_rva = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let end_rva = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                let unwind_rva = u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
                if begin_rva != 0 && end_rva > begin_rva {
                    pdata.push(RuntimeFunc { begin_rva, end_rva, unwind_rva });
                }
            }
            pdata.sort_unstable_by_key(|f| f.begin_rva);
            img.pdata = pdata;
        }
        Ok(img)
    }

    #[inline]
    fn va_to_rva(&self, va: u64) -> Option<u32> {
        let delta = va.checked_sub(self.image_base)?;
        u32::try_from(delta).ok()
    }

    #[inline]
    fn rva_to_off(&self, rva: u32, len: usize) -> Option<usize> {
        for s in &self.sections {
            let max_span = s.vsize.max(s.raw_size);
            if rva >= s.rva && rva < s.rva.saturating_add(max_span) {
                let delta = (rva - s.rva) as usize;
                let file_off = (s.raw as usize).checked_add(delta)?;
                let sec_end = (s.raw as usize).saturating_add(s.raw_size as usize).min(self.data.len());
                if file_off.checked_add(len)? <= sec_end {
                    return Some(file_off);
                }
                return None;
            }
        }
        None
    }

    #[inline]
    fn is_exec_rva(&self, rva: u32) -> bool {
        self.sections
            .iter()
            .any(|s| s.executable && rva >= s.rva && rva < s.rva.saturating_add(s.vsize.max(s.raw_size)))
    }

    #[inline]
    fn is_data_rva(&self, rva: u32) -> bool {
        self.sections
            .iter()
            .any(|s| s.readable_data && rva >= s.rva && rva < s.rva.saturating_add(s.vsize.max(s.raw_size)))
    }

    /// Follows up to 2 near `jmp rel32` (`0xE9`) thunks to reach the canonical function entry RVA.
    #[inline]
    fn follow_thunk(&self, mut rva: u32) -> u32 {
        for _ in 0..2 {
            let Some(off) = self.rva_to_off(rva, 5) else { break };
            if self.data[off] != 0xE9 {
                break;
            }
            let disp =
                i32::from_le_bytes([self.data[off + 1], self.data[off + 2], self.data[off + 3], self.data[off + 4]]);
            let next = i64::from(rva) + 5 + i64::from(disp);
            let Ok(nr) = u32::try_from(next) else { break };
            if !self.is_exec_rva(nr) || nr == rva {
                break;
            }
            rva = nr;
        }
        rva
    }

    /// Looks up the `.pdata` `RUNTIME_FUNCTION` containing `rva` and returns `(local_begin_rva, primary_begin_rva)`.
    /// Follows `UNW_FLAG_CHAININFO` links so shrink-wrapped / PGO-split functions map back to their entry point.
    #[inline]
    fn find_func_entry(&self, rva: u32) -> Option<(u32, u32)> {
        if self.pdata.is_empty() {
            return None;
        }
        let idx = self.pdata.partition_point(|f| f.begin_rva <= rva);
        if idx == 0 {
            return None;
        }
        let rf = self.pdata[idx - 1];
        if rva >= rf.end_rva {
            return None;
        }
        let primary = self.resolve_primary_func(rf);
        Some((rf.begin_rva, primary))
    }

    fn resolve_primary_func(&self, mut rf: RuntimeFunc) -> u32 {
        for _ in 0..4 {
            let Some(uoff) = self.rva_to_off(rf.unwind_rva, 4) else { break };
            let flags = self.data[uoff] >> 3;
            // UNW_FLAG_CHAININFO == 0x04
            if (flags & 0x04) == 0 {
                break;
            }
            let code_count = usize::from(self.data[uoff + 2]);
            let aligned_codes = (code_count + 1) & !1;
            let chain_off = uoff + 4 + aligned_codes * 2;
            let Some(slice) = self.data.get(chain_off..chain_off + 12) else { break };
            let begin = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
            let end = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]);
            let unwind = u32::from_le_bytes([slice[8], slice[9], slice[10], slice[11]]);
            if begin == 0 || begin == rf.begin_rva {
                break;
            }
            rf = RuntimeFunc { begin_rva: begin, end_rva: end, unwind_rva: unwind };
        }
        rf.begin_rva
    }

    #[inline]
    fn read_u16_rva(&self, rva: u32) -> Option<u16> {
        let off = self.rva_to_off(rva, 2)?;
        u16_le(self.data, off)
    }

    #[inline]
    fn read_u32_rva(&self, rva: u32) -> Option<u32> {
        let off = self.rva_to_off(rva, 4)?;
        u32_le(self.data, off)
    }

    #[inline]
    fn read_i32_rva(&self, rva: u32) -> Option<i32> {
        self.read_u32_rva(rva).map(|v| v as i32)
    }

    #[inline]
    fn read_u64_rva(&self, rva: u32) -> Option<u64> {
        let off = self.rva_to_off(rva, 8)?;
        u64_le(self.data, off)
    }

    #[inline]
    fn read_i64_rva(&self, rva: u32) -> Option<i64> {
        self.read_u64_rva(rva).map(|v| v as i64)
    }

    /// Reads a NUL-terminated printable ASCII C-string at virtual address `va`.
    fn read_cstr_va(&self, va: u64, max_len: usize) -> Option<&'a str> {
        let rva = self.va_to_rva(va)?;
        if !self.is_data_rva(rva) {
            return None;
        }
        let off = self.rva_to_off(rva, 1)?;
        let tail = &self.data[off..self.data.len().min(off + max_len + 1)];
        let nul = tail.iter().position(|&b| b == 0)?;
        if nul == 0 || nul > max_len {
            return None;
        }
        let bytes = &tail[..nul];
        if !bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
            return None;
        }
        std::str::from_utf8(bytes).ok()
    }

    /// Reads a NUL-terminated UTF-16LE ASCII identifier string at virtual address `va` (used for UE `TEXT("UFoo")`).
    fn read_utf16_ident_va(&self, va: u64, max_chars: usize) -> Option<String> {
        let rva = self.va_to_rva(va)?;
        if !self.is_data_rva(rva) {
            return None;
        }
        let off = self.rva_to_off(rva, 4)?;
        let max_bytes = (max_chars + 1) * 2;
        let tail = &self.data[off..self.data.len().min(off + max_bytes)];
        let mut out = String::new();
        for &pair in tail.as_chunks::<2>().0 {
            let cu = u16::from_le_bytes(pair);
            if cu == 0 {
                break;
            }
            if !(0x20..=0x7E).contains(&cu) {
                return None;
            }
            let ch = cu as u8 as char;
            if out.is_empty() {
                if !ch.is_ascii_alphabetic() && ch != '_' {
                    return None;
                }
            } else if !ch.is_ascii_alphanumeric() && ch != '_' {
                return None;
            }
            out.push(ch);
            if out.len() > max_chars {
                return None;
            }
        }
        (out.len() >= 2).then_some(out)
    }
}

#[inline]
fn u16_le(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn u64_le(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8).map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

// --- Step 1: Collect `(caller_rva, rdx_rva)` call sites across `.text` ---

#[derive(Clone, Copy, Debug)]
struct CallSite {
    caller_rva: u32,
    rdx_rva: u32,
    rcx_rva: Option<u32>,
}

fn collect_rdata_rdx_calls(pe: &PeImage<'_>) -> HashMap<u32, Vec<CallSite>> {
    const CHUNK: usize = 2 << 20;
    let mut merged: HashMap<u32, Vec<CallSite>> = HashMap::new();

    for sec in pe.sections.iter().filter(|s| s.executable) {
        let start_off = sec.raw as usize;
        let end_off = start_off.saturating_add(sec.raw_size as usize).min(pe.data.len());
        if end_off <= start_off + 12 {
            continue;
        }
        let sec_len = end_off - start_off;
        let n_chunks = sec_len.div_ceil(CHUNK);

        let partial: Vec<HashMap<u32, Vec<CallSite>>> = (0..n_chunks)
            .into_par_iter()
            .map(|ci| {
                let rel_start = ci * CHUNK;
                let rel_end = (rel_start + CHUNK).min(sec_len);
                let mut local: HashMap<u32, Vec<CallSite>> = HashMap::new();
                let mut rel = rel_start;
                while rel + 5 <= rel_end {
                    let file_pos = start_off + rel;
                    let op = pe.data[file_pos];
                    if op != 0xE8 && op != 0xE9 {
                        rel += 1;
                        continue;
                    }
                    let call_rva = sec.rva + rel as u32;
                    let disp = i32::from_le_bytes([
                        pe.data[file_pos + 1],
                        pe.data[file_pos + 2],
                        pe.data[file_pos + 3],
                        pe.data[file_pos + 4],
                    ]);
                    let target_i64 = i64::from(call_rva) + 5 + i64::from(disp);
                    let Ok(raw_target) = u32::try_from(target_i64) else {
                        rel += 1;
                        continue;
                    };
                    if !pe.is_exec_rva(raw_target) {
                        rel += 1;
                        continue;
                    }
                    let (local_begin, caller_rva) = match pe.find_func_entry(call_rva) {
                        Some(pair) => pair,
                        None => (call_rva.saturating_sub(64), call_rva.saturating_sub(64)),
                    };
                    // Skip intra-function `jmp`s.
                    if op == 0xE9 && raw_target >= local_begin && raw_target < call_rva.saturating_add(256) {
                        rel += 1;
                        continue;
                    }

                    // Search backwards within the same function (up to 64 bytes) for the last
                    // `lea rdx, [rip + disp32]` (`48 8D 15`) and `lea rcx, [rip + disp32]` (`48 8D 0D`)
                    // pointing into readable data sections.
                    let back_bytes = ((call_rva - local_begin) as usize).min(64).min(rel);
                    let search_start = file_pos - back_bytes;
                    let mut rdx_rva = None;
                    let mut rcx_rva = None;
                    if file_pos >= search_start + 7 {
                        let mut p = file_pos - 7;
                        loop {
                            if pe.data[p] == 0x48 && pe.data[p + 1] == 0x8D {
                                let modrm = pe.data[p + 2];
                                if (modrm == 0x15 && rdx_rva.is_none()) || (modrm == 0x0D && rcx_rva.is_none()) {
                                    let lea_rva = sec.rva + (p - start_off) as u32;
                                    let ld = i32::from_le_bytes([
                                        pe.data[p + 3],
                                        pe.data[p + 4],
                                        pe.data[p + 5],
                                        pe.data[p + 6],
                                    ]);
                                    if let Ok(tr) = u32::try_from(i64::from(lea_rva) + 7 + i64::from(ld))
                                        && pe.is_data_rva(tr)
                                    {
                                        if modrm == 0x15 {
                                            rdx_rva = Some(tr);
                                        } else {
                                            rcx_rva = Some(tr);
                                        }
                                        if rdx_rva.is_some() && rcx_rva.is_some() {
                                            break;
                                        }
                                    }
                                }
                            }
                            if p == search_start {
                                break;
                            }
                            p -= 1;
                        }
                    }

                    if let Some(rdx_rva) = rdx_rva {
                        let callee = pe.follow_thunk(raw_target);
                        if callee != caller_rva {
                            local.entry(callee).or_default().push(CallSite { caller_rva, rdx_rva, rcx_rva });
                        }
                    }
                    rel += 1;
                }
                local
            })
            .collect();

        for part in partial {
            for (k, v) in part {
                merged.entry(k).or_default().extend(v);
            }
        }
    }

    // Deduplicate sites per callee by `rdx_rva`.
    for list in merged.values_mut() {
        list.sort_unstable_by_key(|s| (s.rdx_rva, s.caller_rva));
        list.dedup_by_key(|s| s.rdx_rva);
    }
    merged
}

// --- Step 2: ConstructUEnum calibration & extraction ---

#[derive(Clone, Copy, Debug)]
struct EnumParamsLayout {
    name_off: u32,
    enumerators_off: u32,
    count_off: u32,
}

fn calibrate_enum_params(pe: &PeImage<'_>, sites: &[CallSite]) -> Option<EnumParamsLayout> {
    const ANCHORS: [&str; 4] = ["EBlendMode", "EMaterialDomain", "TextureFilter", "ETextureMipGenSettings"];
    const NAME_OFFS: [u32; 3] = [0x10, 0x08, 0x18];
    const ITEM_COUNT_CANDS: [(u32, u32); 6] =
        [(0x20, 0x2C), (0x20, 0x28), (0x18, 0x24), (0x18, 0x20), (0x28, 0x34), (0x28, 0x30)];

    for &name_off in &NAME_OFFS {
        for s in sites {
            let Some(nva) = pe.read_u64_rva(s.rdx_rva + name_off) else { continue };
            let Some(name) = pe.read_cstr_va(nva, 96) else { continue };
            if !ANCHORS.contains(&name) {
                continue;
            }
            for &(enumerators_off, count_off) in &ITEM_COUNT_CANDS {
                let layout = EnumParamsLayout { name_off, enumerators_off, count_off };
                if let Some((ename, entries)) = read_enum(pe, s.rdx_rva, layout)
                    && ename == name
                    && (2..=256).contains(&entries.len())
                {
                    return Some(layout);
                }
            }
        }
    }
    None
}

fn read_enum(pe: &PeImage<'_>, rdx_rva: u32, layout: EnumParamsLayout) -> Option<(String, IndexMap<i64, String>)> {
    let name_va = pe.read_u64_rva(rdx_rva + layout.name_off)?;
    let ename = pe.read_cstr_va(name_va, 128)?;
    if !looks_like_ident(ename) {
        return None;
    }
    let count = pe.read_i32_rva(rdx_rva + layout.count_off)?;
    if !(1..=2048).contains(&count) {
        return None;
    }
    let items_va = pe.read_u64_rva(rdx_rva + layout.enumerators_off)?;
    let items_rva = pe.va_to_rva(items_va)?;
    if !pe.is_data_rva(items_rva) {
        return None;
    }
    let prefix = format!("{ename}::");
    let mut entries = IndexMap::with_capacity(count as usize);
    for i in 0..(count as u32) {
        let base = items_rva.checked_add(i * 16)?;
        let item_va = pe.read_u64_rva(base)?;
        let raw_item = pe.read_cstr_va(item_va, 160)?;
        let val = pe.read_i64_rva(base + 8)?;
        let clean = raw_item.strip_prefix(&prefix).unwrap_or(raw_item).to_owned();
        entries.insert(val, clean);
    }
    Some((ename.to_owned(), entries))
}

// --- Step 3: ConstructUScriptStruct + FPropertyParamsBase calibration ---

#[derive(Clone, Copy, Debug)]
struct StructParamsLayout {
    super_func_off: u32,
    name_off: u32,
    prop_array_off: u32,
    num_props_off: u32,
    num_u16: bool,
}

#[derive(Clone, Copy, Debug)]
struct PropParamsLayout {
    flags_off: u32,
    array_dim_off: u32,
    array_dim_u16: bool,
    offset_off: u32,
    offset_u16: bool,
    struct_func_off: Option<u32>,
    enum_func_off: Option<u32>,
    byte_enum_func_off: Option<u32>,
}

fn calibrate_struct_and_prop_params(
    pe: &PeImage<'_>,
    sites: &[CallSite],
) -> Option<(StructParamsLayout, PropParamsLayout)> {
    const NAME_OFFS: [u32; 4] = [0x18, 0x10, 0x20, 0x08];
    const PROP_CANDS: [(u32, u32, bool); 7] = [
        (0x28, 0x30, false),
        (0x28, 0x30, true),
        (0x20, 0x28, true),
        (0x20, 0x28, false),
        (0x20, 0x2C, false),
        (0x30, 0x38, false),
        (0x30, 0x38, true),
    ];

    for &name_off in &NAME_OFFS {
        for s in sites {
            let Some(nva) = pe.read_u64_rva(s.rdx_rva + name_off) else { continue };
            if pe.read_cstr_va(nva, 32) != Some("LinearColor") {
                continue;
            }
            for &(prop_array_off, num_props_off, num_u16) in &PROP_CANDS {
                let ptrs = read_ptr_array(pe, s.rdx_rva + prop_array_off, s.rdx_rva + num_props_off, num_u16);
                if ptrs.len() != 4 {
                    continue;
                }
                let mut by_name: HashMap<&str, u32> = HashMap::new();
                for &pva in &ptrs {
                    let Some(prva) = pe.va_to_rva(pva) else { continue };
                    let Some(pn_va) = pe.read_u64_rva(prva) else { continue };
                    if let Some(pn) = pe.read_cstr_va(pn_va, 32) {
                        by_name.insert(pn, prva);
                    }
                }
                if !["R", "G", "B", "A"].iter().all(|k| by_name.contains_key(k)) {
                    continue;
                }
                let rgba = [by_name["R"], by_name["G"], by_name["B"], by_name["A"]];
                if let Some(pl) = calibrate_prop_base_on_linear_color(pe, rgba) {
                    let super_func_off = calibrate_struct_super_offset(pe, sites, s.rdx_rva, name_off);
                    let sl = StructParamsLayout { super_func_off, name_off, prop_array_off, num_props_off, num_u16 };
                    return Some((sl, pl));
                }
            }
        }
    }
    None
}

fn calibrate_prop_base_on_linear_color(pe: &PeImage<'_>, rgba_rvas: [u32; 4]) -> Option<PropParamsLayout> {
    // Check `Flags` (EPropertyGenFlags::Float == 0x0A in low 6 bits) at +0x18 (or fallbacks).
    let flags_off = [0x18u32, 0x10, 0x14, 0x1C]
        .into_iter()
        .find(|&fo| rgba_rvas.iter().all(|&prva| pe.read_u32_rva(prva + fo).is_some_and(|f| (f & 0x3F) == 0x0A)))?;

    // Check known UE 5.0–5.3 `(array_dim_off, dim_u16, offset_off, off_u16)` layouts against R=0, G=4, B=8, A=12.
    const DIM_OFF_CANDS: [(u32, bool, u32, bool); 11] = [
        (0x30, true, 0x32, true),
        (0x30, false, 0x34, false),
        (0x20, true, 0x22, true),
        (0x20, false, 0x24, false),
        (0x1E, true, 0x20, true),
        (0x20, true, 0x30, true),
        (0x20, true, 0x30, false),
        (0x20, true, 0x38, true),
        (0x20, false, 0x38, false),
        (0x1E, true, 0x30, true),
        (0x28, true, 0x2A, true),
    ];

    for &(array_dim_off, array_dim_u16, offset_off, offset_u16) in &DIM_OFF_CANDS {
        let ok = rgba_rvas.iter().enumerate().all(|(i, &prva)| {
            let dim = read_dim_or_off(pe, prva + array_dim_off, array_dim_u16);
            let off = read_dim_or_off(pe, prva + offset_off, offset_u16);
            dim == Some(1) && off == Some((i as u32) * 4)
        });
        if ok {
            return Some(PropParamsLayout {
                flags_off,
                array_dim_off,
                array_dim_u16,
                offset_off,
                offset_u16,
                struct_func_off: None,
                enum_func_off: None,
                byte_enum_func_off: None,
            });
        }
    }

    // Generic fallback: find offset_off anywhere in 0x1C..=0x44 (step 2) matching {0, 4, 8, 12}.
    for offset_off in (0x1Cu32..=0x44).step_by(2) {
        for offset_u16 in [true, false] {
            let off_ok = rgba_rvas
                .iter()
                .enumerate()
                .all(|(i, &prva)| read_dim_or_off(pe, prva + offset_off, offset_u16) == Some((i as u32) * 4));
            if !off_ok {
                continue;
            }
            for (array_dim_off, array_dim_u16) in [
                (offset_off.saturating_sub(2), true),
                (offset_off.saturating_sub(4), false),
                (0x20, true),
                (0x20, false),
                (0x30, true),
            ] {
                if rgba_rvas.iter().all(|&prva| read_dim_or_off(pe, prva + array_dim_off, array_dim_u16) == Some(1)) {
                    return Some(PropParamsLayout {
                        flags_off,
                        array_dim_off,
                        array_dim_u16,
                        offset_off,
                        offset_u16,
                        struct_func_off: None,
                        enum_func_off: None,
                        byte_enum_func_off: None,
                    });
                }
            }
        }
    }
    None
}

fn calibrate_struct_super_offset(pe: &PeImage<'_>, sites: &[CallSite], lc_rdx: u32, name_off: u32) -> u32 {
    let callers: HashMap<u32, ()> = sites.iter().map(|s| (s.caller_rva, ())).collect();
    let mut best_off = 0x08u32;
    let mut best_hits = 0usize;
    for cand in [0x08u32, 0x00, 0x10] {
        if cand == name_off {
            continue;
        }
        // LinearColor has no super struct, so its super pointer must be NULL.
        if pe.read_u64_rva(lc_rdx + cand) != Some(0) {
            continue;
        }
        let mut hits = 0usize;
        for s in sites.iter().take(2000) {
            if let Some(va) = pe.read_u64_rva(s.rdx_rva + cand)
                && va != 0
                && let Some(rva) = pe.va_to_rva(va)
                && callers.contains_key(&pe.follow_thunk(rva))
            {
                hits += 1;
            }
        }
        if hits > best_hits {
            best_hits = hits;
            best_off = cand;
        }
    }
    best_off
}

fn read_struct_name(pe: &PeImage<'_>, rdx_rva: u32, sl: StructParamsLayout) -> Option<String> {
    let nva = pe.read_u64_rva(rdx_rva + sl.name_off)?;
    let s = pe.read_cstr_va(nva, 160)?;
    looks_like_ident(s).then(|| s.to_owned())
}

fn calibrate_prop_ref_offsets(
    pe: &PeImage<'_>,
    struct_sites: &[CallSite],
    sl: StructParamsLayout,
    struct_by_func: &HashMap<u32, String>,
    enum_by_func: &HashMap<u32, String>,
    pl: &mut PropParamsLayout,
) {
    let mut prop_rvas = Vec::new();
    for s in struct_sites.iter().take(1500) {
        let ptrs = read_ptr_array(pe, s.rdx_rva + sl.prop_array_off, s.rdx_rva + sl.num_props_off, sl.num_u16);
        for va in ptrs {
            if let Some(rva) = pe.va_to_rva(va) {
                prop_rvas.push(rva);
            }
        }
    }
    calibrate_prop_ref_offsets_from_rvas(pe, &prop_rvas, struct_by_func, enum_by_func, pl);
}

fn calibrate_prop_ref_offsets_from_classes(
    pe: &PeImage<'_>,
    class_sites: &[CallSite],
    cl: ClassParamsLayout,
    struct_by_func: &HashMap<u32, String>,
    enum_by_func: &HashMap<u32, String>,
    pl: &mut PropParamsLayout,
) {
    let mut prop_rvas = Vec::new();
    for s in class_sites.iter().take(1500) {
        let (_, prop_cnt) = read_class_counts(pe, s.rdx_rva, cl);
        let ptrs = read_ptr_array_count(pe, s.rdx_rva + cl.prop_arr_off, prop_cnt);
        for va in ptrs {
            if let Some(rva) = pe.va_to_rva(va) {
                prop_rvas.push(rva);
            }
        }
    }
    calibrate_prop_ref_offsets_from_rvas(pe, &prop_rvas, struct_by_func, enum_by_func, pl);
}

fn calibrate_prop_ref_offsets_from_rvas(
    pe: &PeImage<'_>,
    prop_rvas: &[u32],
    struct_by_func: &HashMap<u32, String>,
    enum_by_func: &HashMap<u32, String>,
    pl: &mut PropParamsLayout,
) {
    const REF_OFFS: [u32; 6] = [0x38, 0x28, 0x30, 0x40, 0x48, 0x20];
    let mut struct_hits = [0usize; 6];
    let mut enum_hits = [0usize; 6];
    let mut byte_hits = [0usize; 6];

    for &prva in prop_rvas {
        let Some(flags) = pe.read_u32_rva(prva + pl.flags_off) else { continue };
        let code = flags & 0x3F;
        if code == 0x19 {
            for (idx, &off) in REF_OFFS.iter().enumerate() {
                if let Some(va) = pe.read_u64_rva(prva + off)
                    && let Some(rva) = pe.va_to_rva(va)
                    && struct_by_func.contains_key(&pe.follow_thunk(rva))
                {
                    struct_hits[idx] += 1;
                }
            }
        } else if code == 0x1E {
            for (idx, &off) in REF_OFFS.iter().enumerate() {
                if let Some(va) = pe.read_u64_rva(prva + off)
                    && let Some(rva) = pe.va_to_rva(va)
                    && enum_by_func.contains_key(&pe.follow_thunk(rva))
                {
                    enum_hits[idx] += 1;
                }
            }
        } else if code == 0x00 {
            for (idx, &off) in REF_OFFS.iter().enumerate() {
                if let Some(va) = pe.read_u64_rva(prva + off)
                    && va != 0
                    && let Some(rva) = pe.va_to_rva(va)
                    && enum_by_func.contains_key(&pe.follow_thunk(rva))
                {
                    byte_hits[idx] += 1;
                }
            }
        }
    }

    if pl.struct_func_off.is_none()
        && let Some((idx, &h)) = struct_hits.iter().enumerate().max_by_key(|&(_, h)| *h)
        && h > 0
    {
        pl.struct_func_off = Some(REF_OFFS[idx]);
    }
    if pl.enum_func_off.is_none() {
        if let Some((idx, &h)) = enum_hits.iter().enumerate().max_by_key(|&(_, h)| *h)
            && h > 0
        {
            pl.enum_func_off = Some(REF_OFFS[idx]);
        } else if let Some(s_off) = pl.struct_func_off {
            pl.enum_func_off = Some(s_off);
        }
    }
    if pl.byte_enum_func_off.is_none() {
        if let Some((idx, &h)) = byte_hits.iter().enumerate().max_by_key(|&(_, h)| *h)
            && h > 0
        {
            pl.byte_enum_func_off = Some(REF_OFFS[idx]);
        } else {
            pl.byte_enum_func_off = pl.enum_func_off.or(pl.struct_func_off);
        }
    }
}

// --- Step 4: ConstructUClass discovery via `FClassRegisterCompiledInInfo` & calibration ---

fn find_class_callee_and_names(
    pe: &PeImage<'_>,
    candidates: &[u32],
    calls_by_callee: &HashMap<u32, Vec<CallSite>>,
) -> Result<(u32, HashMap<u32, String>, usize, usize)> {
    // Map every candidate caller RVA -> (candidate index, optional rcx FClassRegistrationInfo RVA).
    let mut caller_to_cand: HashMap<u32, (usize, Option<u32>)> = HashMap::new();
    for (ci, &callee) in candidates.iter().enumerate() {
        for s in &calls_by_callee[&callee] {
            caller_to_cand.entry(s.caller_rva).or_insert((ci, s.rcx_rva));
        }
    }

    // Track `(name, rcx_locked)` per caller; an exact `+0x18 == rcx_rva` match overrides any unlocked match.
    let mut matches_per_cand: Vec<HashMap<u32, (String, bool)>> = vec![HashMap::new(); candidates.len()];
    for sec in pe.sections.iter().filter(|s| s.readable_data) {
        let start = sec.raw as usize;
        let end = start.saturating_add(sec.raw_size as usize).min(pe.data.len());
        if end < start + 32 {
            continue;
        }
        let mut off = start;
        while off + 32 <= end {
            let va0 = u64_le(pe.data, off).unwrap_or(0);
            if let Some(rva0) = pe.va_to_rva(va0) {
                let canon0 = pe.follow_thunk(rva0);
                if let Some(&(ci, rcx_opt)) = caller_to_cand.get(&canon0) {
                    let va1 = u64_le(pe.data, off + 8).unwrap_or(0);
                    let va2 = u64_le(pe.data, off + 16).unwrap_or(0);
                    let va3 = u64_le(pe.data, off + 24).unwrap_or(0);
                    // Windows UE FClassRegisterCompiledInInfo::Name is always UTF-16LE (const TCHAR*).
                    if let Some(rva1) = pe.va_to_rva(va1)
                        && pe.is_exec_rva(rva1)
                        && let Some(name) = pe.read_utf16_ident_va(va2, 128)
                    {
                        let rcx_locked = rcx_opt.is_some_and(|rcx| pe.va_to_rva(va3) == Some(rcx));
                        if matches_per_cand[ci].get(&canon0).is_none_or(|e| rcx_locked && !e.1) {
                            matches_per_cand[ci].insert(canon0, (name, rcx_locked));
                        }
                    }
                }
            }
            off += 8;
        }
    }

    let (best_ci, best_raw) = matches_per_cand
        .into_iter()
        .enumerate()
        .max_by_key(|(_, m)| {
            let has_anchor = m.values().any(|(n, _)| {
                matches!(
                    n.as_str(),
                    "UTexture2D" | "Texture2D" | "UMaterialInstance" | "MaterialInstance" | "USkeletalMesh"
                )
            });
            let locked = m.values().filter(|(_, l)| *l).count();
            (usize::from(has_anchor), locked, m.len())
        })
        .ok_or_else(|| IoStoreError::Format("could not locate UE5 ConstructUClass".into()))?;

    if best_raw.is_empty() {
        return Err(IoStoreError::Format("no FClassRegisterCompiledInInfo records matched any ConstructUClass".into()));
    }
    let rcx_locked = best_raw.values().filter(|(_, l)| *l).count();
    let best_map: HashMap<u32, String> = best_raw.into_iter().map(|(k, (n, _))| (k, n)).collect();
    let callee = candidates[best_ci];
    let total = calls_by_callee[&callee].len();
    Ok((callee, best_map, total, rcx_locked))
}

fn detect_class_prefix(raw_names: &HashMap<u32, String>) -> bool {
    let prefixed = raw_names
        .values()
        .any(|n| matches!(n.as_str(), "UTexture2D" | "UMaterialInstance" | "USkeletalMesh" | "AActor"));
    let bare =
        raw_names.values().any(|n| matches!(n.as_str(), "Texture2D" | "MaterialInstance" | "SkeletalMesh" | "Actor"));
    if prefixed && !bare {
        return true;
    }
    if bare && !prefixed {
        return false;
    }
    // Fallback heuristic: in UE C++, >90% of UCLASS names start with U or A followed by uppercase/digit/_.
    let total = raw_names.len().max(1);
    let ua_count = raw_names
        .values()
        .filter(|n| {
            let b = n.as_bytes();
            b.len() >= 2 && (b[0] == b'U' || b[0] == b'A') && (b[1].is_ascii_uppercase() || b[1] == b'_')
        })
        .count();
    ua_count * 10 >= total * 8
}

fn strip_ue_class_prefix(name: &str) -> String {
    let b = name.as_bytes();
    if b.len() >= 2 && (b[0] == b'U' || b[0] == b'A') { name[1..].to_owned() } else { name.to_owned() }
}

#[derive(Clone, Copy, Debug)]
enum ClassCountsKind {
    /// Four `int32`s at `+0x38`: `NumDeps`, `NumFuncs`, `NumProps`, `NumIfaces` (standard UE 4.26–5.2).
    FourI32At38,
    /// Packed `u32` bitfield at `+0x38`: `deps:4 | funcs:11 | props:11 | ifaces:6`.
    BitfieldU32At38,
    /// Four `u16`s at `+0x38`: `NumDeps`, `NumFuncs`, `NumProps`, `NumIfaces`.
    FourU16At38,
}

#[derive(Clone, Copy, Debug)]
struct ClassParamsLayout {
    dep_arr_off: u32,
    prop_arr_off: u32,
    counts_kind: ClassCountsKind,
}

fn read_class_counts(pe: &PeImage<'_>, rdx_rva: u32, layout: ClassParamsLayout) -> (usize, usize) {
    match layout.counts_kind {
        ClassCountsKind::FourI32At38 => {
            let deps = pe.read_i32_rva(rdx_rva + 0x38).unwrap_or(0);
            let props = pe.read_i32_rva(rdx_rva + 0x40).unwrap_or(0);
            let deps = usize::try_from(deps).unwrap_or(0).min(128);
            let props = usize::try_from(props).unwrap_or(0).min(8192);
            (deps, props)
        }
        ClassCountsKind::BitfieldU32At38 => {
            let w = pe.read_u32_rva(rdx_rva + 0x38).unwrap_or(0);
            let deps = (w & 0xF) as usize;
            let props = ((w >> 15) & 0x7FF) as usize;
            (deps, props)
        }
        ClassCountsKind::FourU16At38 => {
            let deps = usize::from(pe.read_u16_rva(rdx_rva + 0x38).unwrap_or(0)).min(128);
            let props = usize::from(pe.read_u16_rva(rdx_rva + 0x3C).unwrap_or(0)).min(8192);
            (deps, props)
        }
    }
}

fn calibrate_class_params(
    pe: &PeImage<'_>,
    class_sites: &[CallSite],
    class_by_func: &HashMap<u32, String>,
    pl: PropParamsLayout,
) -> Result<ClassParamsLayout> {
    const CANDS: [ClassParamsLayout; 6] = [
        ClassParamsLayout { dep_arr_off: 0x18, prop_arr_off: 0x28, counts_kind: ClassCountsKind::FourI32At38 },
        ClassParamsLayout { dep_arr_off: 0x18, prop_arr_off: 0x28, counts_kind: ClassCountsKind::BitfieldU32At38 },
        ClassParamsLayout { dep_arr_off: 0x18, prop_arr_off: 0x28, counts_kind: ClassCountsKind::FourU16At38 },
        ClassParamsLayout { dep_arr_off: 0x18, prop_arr_off: 0x20, counts_kind: ClassCountsKind::FourI32At38 },
        ClassParamsLayout { dep_arr_off: 0x18, prop_arr_off: 0x30, counts_kind: ClassCountsKind::FourI32At38 },
        ClassParamsLayout { dep_arr_off: 0x20, prop_arr_off: 0x28, counts_kind: ClassCountsKind::FourI32At38 },
    ];

    let mut best: Option<(usize, ClassParamsLayout)> = None;
    for layout in CANDS {
        let mut score = 0usize;
        for s in class_sites.iter().take(600) {
            let Some(cname) = class_by_func.get(&s.caller_rva) else { continue };
            let (dep_cnt, prop_cnt) = read_class_counts(pe, s.rdx_rva, layout);
            if dep_cnt > 0 && dep_cnt <= 32 {
                let deps = read_ptr_array_count(pe, s.rdx_rva + layout.dep_arr_off, dep_cnt);
                if deps.len() == dep_cnt
                    && deps
                        .iter()
                        .filter_map(|&va| pe.va_to_rva(va))
                        .any(|r| class_by_func.contains_key(&pe.follow_thunk(r)))
                {
                    score += 2;
                }
            }
            if prop_cnt > 0 && prop_cnt <= 512 {
                let props = read_ptr_array_count(pe, s.rdx_rva + layout.prop_arr_off, prop_cnt);
                if props.len() == prop_cnt {
                    let mut valid_props = 0usize;
                    let mut anchor_hit = false;
                    for &pva in &props {
                        let Some(prva) = pe.va_to_rva(pva) else { continue };
                        let Some(nva) = pe.read_u64_rva(prva) else { continue };
                        let Some(pname) = pe.read_cstr_va(nva, 128) else { continue };
                        let Some(flags) = pe.read_u32_rva(prva + pl.flags_off) else { continue };
                        if looks_like_ident(pname) && (flags & 0x3F) <= 0x24 {
                            valid_props += 1;
                            if (cname == "MaterialInstance" && pname == "Parent")
                                || (cname == "Texture" && pname == "SRGB")
                            {
                                anchor_hit = true;
                            }
                        }
                    }
                    if valid_props == prop_cnt {
                        score += 3;
                        if anchor_hit {
                            score += 50;
                        }
                    }
                }
            }
        }
        if score > 0 && best.is_none_or(|(bs, _)| score > bs) {
            best = Some((score, layout));
        }
    }

    best.map(|(_, l)| l).ok_or_else(|| IoStoreError::Format("could not calibrate UE5 FClassParams layout".into()))
}

// --- Step 5: Exact backward UHT `ConstructFProperties` property tree decoder ---

/// `EPropertyFlags::CPF_EditorOnly` — excluded from UE5 cooked `FUnversionedStructSchema`.
const CPF_EDITOR_ONLY: u64 = 0x0000_0008_0000_0000;

struct ParsedProp {
    name: String,
    array_dim: u16,
    ty: UsmapPropType,
    editor_only: bool,
}

#[allow(clippy::too_many_arguments)]
fn decode_property_list(
    pe: &PeImage<'_>,
    prop_ptrs: &[u64],
    pl: PropParamsLayout,
    struct_by_func: &HashMap<u32, String>,
    enum_by_func: &HashMap<u32, String>,
    unresolved_struct_refs: &mut usize,
    map_key_first_hits: &mut usize,
    map_val_first_hits: &mut usize,
    skipped_editor_only: &mut usize,
) -> (u16, Vec<UsmapProperty>) {
    let mut cursor = prop_ptrs.len();
    let mut top = Vec::new();
    while cursor > 0 {
        let Some(p) = pop_property(
            pe,
            prop_ptrs,
            &mut cursor,
            pl,
            struct_by_func,
            enum_by_func,
            unresolved_struct_refs,
            map_key_first_hits,
            map_val_first_hits,
            0,
        ) else {
            break;
        };
        if p.editor_only {
            *skipped_editor_only += 1;
            continue;
        }
        top.push(p);
    }
    // UECodeGen_Private::ConstructFProperties walks PropertyArray backwards and prepends each top-level property
    // onto UStruct::ChildProperties; reversing the popped order reproduces exact ChildProperties head-to-tail order.
    top.reverse();

    let mut schema_idx = 0u16;
    let mut out = Vec::with_capacity(top.len());
    for p in top {
        let dim = p.array_dim.max(1);
        out.push(UsmapProperty { schema_idx, array_size: dim.min(u16::from(u8::MAX)) as u8, name: p.name, ty: p.ty });
        schema_idx = schema_idx.saturating_add(dim);
    }
    (schema_idx, out)
}

#[allow(clippy::too_many_arguments)]
fn pop_property(
    pe: &PeImage<'_>,
    prop_ptrs: &[u64],
    cursor: &mut usize,
    pl: PropParamsLayout,
    struct_by_func: &HashMap<u32, String>,
    enum_by_func: &HashMap<u32, String>,
    unresolved_struct_refs: &mut usize,
    map_key_first_hits: &mut usize,
    map_val_first_hits: &mut usize,
    depth: usize,
) -> Option<ParsedProp> {
    if *cursor == 0 || depth > 16 {
        return None;
    }
    *cursor -= 1;
    let pva = prop_ptrs[*cursor];
    let prva = pe.va_to_rva(pva)?;
    let nva = pe.read_u64_rva(prva)?;
    let name = pe.read_cstr_va(nva, 160)?.to_owned();
    let editor_only =
        pl.flags_off >= 8 && pe.read_u64_rva(prva + pl.flags_off - 8).is_some_and(|pf| (pf & CPF_EDITOR_ONLY) != 0);
    let flags = pe.read_u32_rva(prva + pl.flags_off)?;
    let code = flags & 0x3F;
    let raw_dim = read_dim_or_off(pe, prva + pl.array_dim_off, pl.array_dim_u16).unwrap_or(1);
    let array_dim = if code == 0x0C || raw_dim == 0 || raw_dim > 1024 {
        // Bool bitfields never have static array dimensions > 1; guard against unusual bool layouts too.
        if code == 0x0C && (1..=64).contains(&raw_dim) { raw_dim as u16 } else { 1 }
    } else {
        raw_dim as u16
    };

    let ty = match code {
        0x00 => {
            // EPropertyGenFlags::Byte (plain uint8 or TEnumAsByte<E> with EnumFunc != null)
            let ename = pl
                .byte_enum_func_off
                .and_then(|off| pe.read_u64_rva(prva + off))
                .filter(|&va| va != 0)
                .and_then(|va| pe.va_to_rva(va))
                .and_then(|r| enum_by_func.get(&pe.follow_thunk(r)).cloned());
            match ename {
                Some(ename) => UsmapPropType::Enum { inner: Box::new(UsmapPropType::Byte), name: ename },
                None => UsmapPropType::Byte,
            }
        }
        0x01 => UsmapPropType::Int8,
        0x02 => UsmapPropType::Int16,
        0x03 | 0x08 => UsmapPropType::Int,
        0x04 => UsmapPropType::Int64,
        0x05 => UsmapPropType::UInt16,
        0x06 | 0x09 => UsmapPropType::UInt32,
        0x07 => UsmapPropType::UInt64,
        0x0A => UsmapPropType::Float,
        0x0B | 0x20 => UsmapPropType::Double, // 0x20 = LargeWorldCoordinatesReal (f64 in UE5 Win64)
        0x0C => UsmapPropType::Bool,
        0x0D | 0x10 => UsmapPropType::SoftObject, // SoftClass | SoftObject
        0x0E => UsmapPropType::WeakObject,
        0x0F => UsmapPropType::LazyObject,
        0x11 | 0x12 => UsmapPropType::Object, // Class | Object
        0x13 => UsmapPropType::Interface,
        0x14 => UsmapPropType::Name,
        0x15 => UsmapPropType::Str,
        0x16 => {
            let inner = pop_property(
                pe,
                prop_ptrs,
                cursor,
                pl,
                struct_by_func,
                enum_by_func,
                unresolved_struct_refs,
                map_key_first_hits,
                map_val_first_hits,
                depth + 1,
            )?;
            UsmapPropType::Array(Box::new(inner.ty))
        }
        0x17 => {
            // FMapProperty::AddCppProperty sets KeyProp on the first popped inner and ValueProp on the second.
            let first = pop_property(
                pe,
                prop_ptrs,
                cursor,
                pl,
                struct_by_func,
                enum_by_func,
                unresolved_struct_refs,
                map_key_first_hits,
                map_val_first_hits,
                depth + 1,
            )?;
            let second = pop_property(
                pe,
                prop_ptrs,
                cursor,
                pl,
                struct_by_func,
                enum_by_func,
                unresolved_struct_refs,
                map_key_first_hits,
                map_val_first_hits,
                depth + 1,
            )?;
            let f_key = first.name.ends_with("_Key") || first.name.ends_with("_KeyProp");
            let s_key = second.name.ends_with("_Key") || second.name.ends_with("_KeyProp");
            if f_key && !s_key {
                *map_key_first_hits += 1;
            } else if s_key && !f_key {
                *map_val_first_hits += 1;
            }
            UsmapPropType::Map(Box::new(first.ty), Box::new(second.ty))
        }
        0x18 => {
            let inner = pop_property(
                pe,
                prop_ptrs,
                cursor,
                pl,
                struct_by_func,
                enum_by_func,
                unresolved_struct_refs,
                map_key_first_hits,
                map_val_first_hits,
                depth + 1,
            )?;
            UsmapPropType::Set(Box::new(inner.ty))
        }
        0x19 => {
            let sname = pl
                .struct_func_off
                .and_then(|off| pe.read_u64_rva(prva + off))
                .and_then(|va| pe.va_to_rva(va))
                .map(|r| pe.follow_thunk(r))
                .and_then(|r| struct_by_func.get(&r).cloned());
            match sname {
                Some(sn) => UsmapPropType::Struct(sn),
                None => {
                    *unresolved_struct_refs += 1;
                    UsmapPropType::Struct(format!("UnresolvedStruct_{prva:#x}"))
                }
            }
        }
        0x1A => UsmapPropType::Delegate,
        0x1B | 0x1C => UsmapPropType::MulticastDelegate,
        0x1D => UsmapPropType::Text,
        0x1E => {
            let inner = pop_property(
                pe,
                prop_ptrs,
                cursor,
                pl,
                struct_by_func,
                enum_by_func,
                unresolved_struct_refs,
                map_key_first_hits,
                map_val_first_hits,
                depth + 1,
            )?;
            let ename = pl
                .enum_func_off
                .and_then(|off| pe.read_u64_rva(prva + off))
                .filter(|&va| va != 0)
                .and_then(|va| pe.va_to_rva(va))
                .and_then(|r| enum_by_func.get(&pe.follow_thunk(r)).cloned());
            match ename {
                Some(ename) => UsmapPropType::Enum { inner: Box::new(inner.ty), name: ename },
                None => inner.ty,
            }
        }
        0x1F => UsmapPropType::FieldPath,
        0x21 => {
            let inner = pop_property(
                pe,
                prop_ptrs,
                cursor,
                pl,
                struct_by_func,
                enum_by_func,
                unresolved_struct_refs,
                map_key_first_hits,
                map_val_first_hits,
                depth + 1,
            )?;
            UsmapPropType::Optional(Box::new(inner.ty))
        }
        0x23 => UsmapPropType::Utf8Str,
        0x24 => UsmapPropType::AnsiStr,
        _ => return None,
    };

    Some(ParsedProp { name, array_dim, ty, editor_only })
}

// --- Small low-level readers ---

fn read_dim_or_off(pe: &PeImage<'_>, rva: u32, is_u16: bool) -> Option<u32> {
    if is_u16 { pe.read_u16_rva(rva).map(u32::from) } else { pe.read_u32_rva(rva) }
}

fn read_ptr_array(pe: &PeImage<'_>, arr_ptr_rva: u32, count_rva: u32, count_u16: bool) -> Vec<u64> {
    let count = if count_u16 {
        pe.read_u16_rva(count_rva).map(usize::from).unwrap_or(0)
    } else {
        pe.read_i32_rva(count_rva).and_then(|c| usize::try_from(c).ok()).unwrap_or(0)
    };
    if count == 0 || count > 8192 {
        return Vec::new();
    }
    read_ptr_array_count(pe, arr_ptr_rva, count)
}

fn read_ptr_array_count(pe: &PeImage<'_>, arr_ptr_rva: u32, count: usize) -> Vec<u64> {
    if count == 0 || count > 8192 {
        return Vec::new();
    }
    let Some(arr_va) = pe.read_u64_rva(arr_ptr_rva) else { return Vec::new() };
    if arr_va == 0 {
        return Vec::new();
    }
    let Some(arr_rva) = pe.va_to_rva(arr_va) else { return Vec::new() };
    if !pe.is_data_rva(arr_rva) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let Some(ptr) = pe.read_u64_rva(arr_rva + (i as u32) * 8) else { return Vec::new() };
        out.push(ptr);
    }
    out
}

fn looks_like_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b':')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::PackageObjectIndex;
    use crate::global::test_util::encode_name_batch;
    use crate::props::{PropContext, UeValue, read_export_object};
    use crate::zen::{PKG_UNVERSIONED_PROPERTIES, ZenPackageHeader};

    /// Builds a minimal valid PE32+ executable containing `.text`, `.rdata`, and `.pdata` sections with UE 5.2-layout
    /// `ConstructUEnum`, `ConstructUScriptStruct`, `ConstructUClass`, and `FClassRegisterCompiledInInfo` tables, then
    /// verifies full extraction and unversioned `ZenPackage` round-trip decoding.
    #[test]
    fn extracts_ue52_usmap_from_synthetic_pe_and_decodes_unversioned_package() {
        const IMAGE_BASE: u64 = 0x0000_0001_4000_0000;
        const TEXT_RVA: u32 = 0x1000;
        const TEXT_RAW: u32 = 0x0400;
        const RDATA_RVA: u32 = 0x4000;
        const RDATA_RAW: u32 = 0x2400;
        const PDATA_RVA: u32 = 0x9000;
        const PDATA_RAW: u32 = 0x6400;

        let mut text = vec![0xCCu8; 0x2000];
        let mut rdata = vec![0u8; 0x4000];
        let mut pdata = Vec::<u8>::new();

        let mut rpos = 0usize;
        let alloc_bytes = |rdata: &mut [u8], rpos: &mut usize, bytes: &[u8], align: usize| -> u64 {
            *rpos = (*rpos + align - 1) & !(align - 1);
            let at = *rpos;
            rdata[at..at + bytes.len()].copy_from_slice(bytes);
            *rpos += bytes.len();
            IMAGE_BASE + u64::from(RDATA_RVA) + at as u64
        };
        let alloc_cstr = |rdata: &mut [u8], rpos: &mut usize, s: &str| -> u64 {
            let mut b = s.as_bytes().to_vec();
            b.push(0);
            alloc_bytes(rdata, rpos, &b, 1)
        };
        let alloc_utf16 = |rdata: &mut [u8], rpos: &mut usize, s: &str| -> u64 {
            let mut b = Vec::with_capacity((s.len() + 1) * 2);
            for u in s.encode_utf16() {
                b.extend_from_slice(&u.to_le_bytes());
            }
            b.extend_from_slice(&0u16.to_le_bytes());
            alloc_bytes(rdata, rpos, &b, 2)
        };

        // Helper stubs at start of .text: ConstructUEnum @ +0x00, ConstructUScriptStruct @ +0x10, ConstructUClass @ +0x20
        let fn_construct_enum = TEXT_RVA;
        let fn_construct_struct = TEXT_RVA + 0x10;
        let fn_construct_class = TEXT_RVA + 0x20;
        let fn_dummy_static_class = TEXT_RVA + 0x30;
        for off in [0usize, 0x10, 0x20, 0x30] {
            text[off] = 0xC3;
        }

        let mut tpos = 0x80usize;
        let mut emit_z_construct = |callee_rva: u32, params_va: u64| -> u64 {
            tpos = (tpos + 15) & !15;
            let fn_off = tpos;
            let fn_rva = TEXT_RVA + fn_off as u32;
            // sub rsp, 0x28
            text[tpos..tpos + 4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
            tpos += 4;
            // lea rdx, [rip + disp32]
            let lea_rva = TEXT_RVA + tpos as u32;
            let params_rva = (params_va - IMAGE_BASE) as u32;
            let disp = (i64::from(params_rva) - (i64::from(lea_rva) + 7)) as i32;
            text[tpos..tpos + 3].copy_from_slice(&[0x48, 0x8D, 0x15]);
            text[tpos + 3..tpos + 7].copy_from_slice(&disp.to_le_bytes());
            tpos += 7;
            // call callee_rva
            let call_rva = TEXT_RVA + tpos as u32;
            let cdisp = (i64::from(callee_rva) - (i64::from(call_rva) + 5)) as i32;
            text[tpos] = 0xE8;
            text[tpos + 1..tpos + 5].copy_from_slice(&cdisp.to_le_bytes());
            tpos += 5;
            // add rsp, 0x28; ret
            text[tpos..tpos + 5].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
            tpos += 5;
            let end_rva = TEXT_RVA + tpos as u32;
            pdata.extend_from_slice(&fn_rva.to_le_bytes());
            pdata.extend_from_slice(&end_rva.to_le_bytes());
            pdata.extend_from_slice(&0u32.to_le_bytes());
            IMAGE_BASE + u64::from(fn_rva)
        };

        // Helper for UE 5.2 FPropertyParamsBaseWithOffset + optional ref func at +0x38
        // Layout: Name(0), Rep(8), PropFlags(10), Flags(18), ObjFlags(1C), Getter(20), Setter(28),
        //         ArrayDim:u16(30), Offset:u16(32), pad(34), RefFunc:u64(38)
        let emit_prop = |rdata: &mut [u8],
                         rpos: &mut usize,
                         name: &str,
                         code: u32,
                         array_dim: u16,
                         offset: u16,
                         ref_va: u64|
         -> u64 {
            let nva = alloc_cstr(rdata, rpos, name);
            let mut buf = vec![0u8; 0x40];
            buf[0x00..0x08].copy_from_slice(&nva.to_le_bytes());
            buf[0x18..0x1C].copy_from_slice(&code.to_le_bytes());
            buf[0x30..0x32].copy_from_slice(&array_dim.to_le_bytes());
            buf[0x32..0x34].copy_from_slice(&offset.to_le_bytes());
            buf[0x38..0x40].copy_from_slice(&ref_va.to_le_bytes());
            alloc_bytes(rdata, rpos, &buf, 8)
        };
        let emit_ptr_table = |rdata: &mut [u8], rpos: &mut usize, ptrs: &[u64]| -> u64 {
            let mut buf = Vec::with_capacity(ptrs.len() * 8);
            for &p in ptrs {
                buf.extend_from_slice(&p.to_le_bytes());
            }
            alloc_bytes(rdata, rpos, &buf, 8)
        };

        // 1. Enum: EBlendMode { BLEND_Opaque = 0, BLEND_Masked = 1 }
        let e0_n = alloc_cstr(&mut rdata, &mut rpos, "EBlendMode::BLEND_Opaque");
        let e1_n = alloc_cstr(&mut rdata, &mut rpos, "EBlendMode::BLEND_Masked");
        let mut eitems = Vec::new();
        eitems.extend_from_slice(&e0_n.to_le_bytes());
        eitems.extend_from_slice(&0i64.to_le_bytes());
        eitems.extend_from_slice(&e1_n.to_le_bytes());
        eitems.extend_from_slice(&1i64.to_le_bytes());
        let eitems_va = alloc_bytes(&mut rdata, &mut rpos, &eitems, 8);
        let ename_va = alloc_cstr(&mut rdata, &mut rpos, "EBlendMode");
        let mut eparams = vec![0u8; 0x38];
        eparams[0x10..0x18].copy_from_slice(&ename_va.to_le_bytes());
        eparams[0x20..0x28].copy_from_slice(&eitems_va.to_le_bytes());
        eparams[0x2C..0x30].copy_from_slice(&2i32.to_le_bytes());
        let eparams_va = alloc_bytes(&mut rdata, &mut rpos, &eparams, 8);
        let z_eblend = emit_z_construct(fn_construct_enum, eparams_va);

        // 2. Struct anchor: LinearColor { R, G, B, A: Float @ 0, 4, 8, 12 }
        let p_r = emit_prop(&mut rdata, &mut rpos, "R", 0x0A, 1, 0, 0);
        let p_g = emit_prop(&mut rdata, &mut rpos, "G", 0x0A, 1, 4, 0);
        let p_b = emit_prop(&mut rdata, &mut rpos, "B", 0x0A, 1, 8, 0);
        let p_a = emit_prop(&mut rdata, &mut rpos, "A", 0x0A, 1, 12, 0);
        let lc_props_va = emit_ptr_table(&mut rdata, &mut rpos, &[p_r, p_g, p_b, p_a]);
        let lc_name_va = alloc_cstr(&mut rdata, &mut rpos, "LinearColor");
        let mut lc_params = vec![0u8; 0x40];
        lc_params[0x18..0x20].copy_from_slice(&lc_name_va.to_le_bytes());
        lc_params[0x28..0x30].copy_from_slice(&lc_props_va.to_le_bytes());
        lc_params[0x30..0x34].copy_from_slice(&4i32.to_le_bytes());
        let lc_params_va = alloc_bytes(&mut rdata, &mut rpos, &lc_params, 8);
        let z_linear_color = emit_z_construct(fn_construct_struct, lc_params_va);

        // 3. Struct: ParamItem { Tint: LinearColor, Blend: Enum(EBlendMode, Byte) }
        let p_tint = emit_prop(&mut rdata, &mut rpos, "Tint", 0x19, 1, 0, z_linear_color);
        let p_blend_under = emit_prop(&mut rdata, &mut rpos, "Blend_Underlying", 0x00, 1, 16, 0);
        let p_blend = emit_prop(&mut rdata, &mut rpos, "Blend", 0x1E, 1, 16, z_eblend);
        let pi_props_va = emit_ptr_table(&mut rdata, &mut rpos, &[p_tint, p_blend_under, p_blend]);
        let pi_name_va = alloc_cstr(&mut rdata, &mut rpos, "ParamItem");
        let mut pi_params = vec![0u8; 0x40];
        pi_params[0x18..0x20].copy_from_slice(&pi_name_va.to_le_bytes());
        pi_params[0x28..0x30].copy_from_slice(&pi_props_va.to_le_bytes());
        pi_params[0x30..0x34].copy_from_slice(&3i32.to_le_bytes());
        let pi_params_va = alloc_bytes(&mut rdata, &mut rpos, &pi_params, 8);
        let z_param_item = emit_z_construct(fn_construct_struct, pi_params_va);

        // 4. Class: UMaterialInstance { Parent: Object, Items: Array<ParamItem>, Weights: Map<Name, Float>,
        //    plus an editor-only property that must be excluded from the cooked schema }
        let p_parent = emit_prop(&mut rdata, &mut rpos, "Parent", 0x12, 1, 0, 0);
        let p_editor_only = {
            let nva = alloc_cstr(&mut rdata, &mut rpos, "EditorComment");
            let mut buf = vec![0u8; 0x40];
            buf[0x00..0x08].copy_from_slice(&nva.to_le_bytes());
            buf[0x10..0x18].copy_from_slice(&CPF_EDITOR_ONLY.to_le_bytes());
            buf[0x18..0x1C].copy_from_slice(&0x15u32.to_le_bytes()); // Str
            buf[0x30..0x32].copy_from_slice(&1u16.to_le_bytes());
            alloc_bytes(&mut rdata, &mut rpos, &buf, 8)
        };
        let p_item_elem = emit_prop(&mut rdata, &mut rpos, "Items", 0x19, 1, 0, z_param_item);
        let p_items = emit_prop(&mut rdata, &mut rpos, "Items", 0x16, 1, 8, 0);
        let p_map_val = emit_prop(&mut rdata, &mut rpos, "Weights", 0x0A, 1, 0, 0);
        let p_map_key = emit_prop(&mut rdata, &mut rpos, "Weights_Key", 0x14, 1, 0, 0);
        let p_map = emit_prop(&mut rdata, &mut rpos, "Weights", 0x17, 1, 24, 0);
        let mi_props_va = emit_ptr_table(
            &mut rdata,
            &mut rpos,
            &[p_parent, p_editor_only, p_item_elem, p_items, p_map_val, p_map_key, p_map],
        );
        let mut mi_params = vec![0u8; 0x50];
        mi_params[0x28..0x30].copy_from_slice(&mi_props_va.to_le_bytes());
        mi_params[0x40..0x44].copy_from_slice(&7i32.to_le_bytes());
        let mi_params_va = alloc_bytes(&mut rdata, &mut rpos, &mi_params, 8);
        let z_mi = emit_z_construct(fn_construct_class, mi_params_va);

        // 5. Subclass: UMaterialInstanceConstant : UMaterialInstance { Score: Double (LWC 0x20) }
        let mic_deps_va = emit_ptr_table(&mut rdata, &mut rpos, &[z_mi]);
        let p_score = emit_prop(&mut rdata, &mut rpos, "Score", 0x20, 1, 40, 0);
        let mic_props_va = emit_ptr_table(&mut rdata, &mut rpos, &[p_score]);
        let mut mic_params = vec![0u8; 0x50];
        mic_params[0x18..0x20].copy_from_slice(&mic_deps_va.to_le_bytes());
        mic_params[0x28..0x30].copy_from_slice(&mic_props_va.to_le_bytes());
        mic_params[0x38..0x3C].copy_from_slice(&1i32.to_le_bytes());
        mic_params[0x40..0x44].copy_from_slice(&1i32.to_le_bytes());
        let mic_params_va = alloc_bytes(&mut rdata, &mut rpos, &mic_params, 8);
        let z_mic = emit_z_construct(fn_construct_class, mic_params_va);

        // FClassRegisterCompiledInInfo entries in .rdata
        let u_mi_name = alloc_utf16(&mut rdata, &mut rpos, "UMaterialInstance");
        let u_mic_name = alloc_utf16(&mut rdata, &mut rpos, "UMaterialInstanceConstant");
        let static_va = IMAGE_BASE + u64::from(fn_dummy_static_class);
        let mut reg_tbl = Vec::new();
        for (outer, uname) in [(z_mi, u_mi_name), (z_mic, u_mic_name)] {
            reg_tbl.extend_from_slice(&outer.to_le_bytes());
            reg_tbl.extend_from_slice(&static_va.to_le_bytes());
            reg_tbl.extend_from_slice(&uname.to_le_bytes());
            reg_tbl.extend_from_slice(&0u64.to_le_bytes());
        }
        let _ = alloc_bytes(&mut rdata, &mut rpos, &reg_tbl, 8);

        // Assemble minimal valid PE32+ file
        let mut pe_bytes = vec![0u8; (PDATA_RAW as usize) + 0x1000];
        pe_bytes[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes());
        pe_bytes[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        let pe = 0x80usize;
        pe_bytes[pe..pe + 4].copy_from_slice(&0x0000_4550u32.to_le_bytes());
        pe_bytes[pe + 6..pe + 8].copy_from_slice(&3u16.to_le_bytes()); // 3 sections
        pe_bytes[pe + 20..pe + 22].copy_from_slice(&0xF0u16.to_le_bytes()); // optional header size
        let opt = pe + 24;
        pe_bytes[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
        pe_bytes[opt + 24..opt + 32].copy_from_slice(&IMAGE_BASE.to_le_bytes());
        pe_bytes[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        pe_bytes[opt + 136..opt + 140].copy_from_slice(&PDATA_RVA.to_le_bytes());
        pe_bytes[opt + 140..opt + 144].copy_from_slice(&(pdata.len() as u32).to_le_bytes());

        let mut sec_at = opt + 0xF0;
        let secs = [
            (b".text\0\0\0", 0x2000u32, TEXT_RVA, 0x2000u32, TEXT_RAW, 0x6000_0020u32),
            (b".rdata\0\0", 0x4000u32, RDATA_RVA, 0x4000u32, RDATA_RAW, 0x4000_0040u32),
            (b".pdata\0\0", 0x1000u32, PDATA_RVA, 0x1000u32, PDATA_RAW, 0x4000_0040u32),
        ];
        for (name, vsize, rva, rsize, raw, chars) in secs {
            pe_bytes[sec_at..sec_at + 8].copy_from_slice(name);
            pe_bytes[sec_at + 8..sec_at + 12].copy_from_slice(&vsize.to_le_bytes());
            pe_bytes[sec_at + 12..sec_at + 16].copy_from_slice(&rva.to_le_bytes());
            pe_bytes[sec_at + 16..sec_at + 20].copy_from_slice(&rsize.to_le_bytes());
            pe_bytes[sec_at + 20..sec_at + 24].copy_from_slice(&raw.to_le_bytes());
            pe_bytes[sec_at + 36..sec_at + 40].copy_from_slice(&chars.to_le_bytes());
            sec_at += 40;
        }
        pe_bytes[TEXT_RAW as usize..TEXT_RAW as usize + text.len()].copy_from_slice(&text);
        pe_bytes[RDATA_RAW as usize..RDATA_RAW as usize + rdata.len()].copy_from_slice(&rdata);
        pe_bytes[PDATA_RAW as usize..PDATA_RAW as usize + pdata.len()].copy_from_slice(&pdata);

        let rep = extract_usmap_from_exe_bytes(&pe_bytes).unwrap();
        assert_eq!(rep.enums_extracted, 1);
        assert_eq!(rep.structs_extracted, 2);
        assert_eq!(rep.classes_extracted, 2);
        assert!(rep.layout_summary.contains("skipped_editor=1"));
        assert_eq!(rep.usmap.enums["EBlendMode"].get(&1).map(String::as_str), Some("BLEND_Masked"));

        // UE5 FUnversionedStructSchema orders most-derived properties first, then super properties.
        let flat = rep.usmap.flattened_properties("MaterialInstanceConstant").unwrap();
        let names: Vec<&str> = flat.iter().map(|(p, _)| p.name.as_str()).collect();
        assert_eq!(names, vec!["Score", "Parent", "Items", "Weights"]);
        assert_eq!(flat[0].0.ty, UsmapPropType::Double);
        assert_eq!(flat[3].0.ty, UsmapPropType::Map(Box::new(UsmapPropType::Name), Box::new(UsmapPropType::Float)));

        // Round-trip: decode an unversioned MaterialInstanceConstant export using the extracted Usmap!
        let pkg_names = encode_name_batch(&["/Game/Test/MI_Test", "MI_Test", "MaterialInstanceConstant", "ScaleParam"]);
        let imp_off = 44 + pkg_names.len();
        let exp_off = imp_off;
        let bundle_off = exp_off + 72;

        let mut exp = Vec::new();
        // FUnversionedHeader on MaterialInstanceConstant:
        // Fragment 1: skip=0, value_num=1 (slot 0: Score), is_last=0
        // Fragment 2: skip=1 (skip slot 1: Parent), value_num=2 (slots 2,3: Items, Weights), is_last=1
        let frag1: u16 = 1 << 9;
        let frag2: u16 = 1 | 0x100 | (2 << 9);
        exp.extend_from_slice(&frag1.to_le_bytes());
        exp.extend_from_slice(&frag2.to_le_bytes());
        // Slot 0: Score = 42.5 (f64 LWC)
        exp.extend_from_slice(&42.5f64.to_le_bytes());
        // Slot 2: Items = [ ParamItem { Tint=(0.5, 0.25, 0.0, 1.0), Blend=BLEND_Masked(1) } ]
        exp.extend_from_slice(&1i32.to_le_bytes()); // array count = 1
        let pi_frag: u16 = 0x100 | (2 << 9); // skip=0, value_num=2, is_last=1
        exp.extend_from_slice(&pi_frag.to_le_bytes());
        for f in [0.5f32, 0.25, 0.0, 1.0] {
            exp.extend_from_slice(&f.to_le_bytes());
        }
        exp.push(1); // Blend = 1 (BLEND_Masked)
        // Slot 3: Weights = { "ScaleParam": 2.5 }
        exp.extend_from_slice(&0i32.to_le_bytes()); // removed = 0
        exp.extend_from_slice(&1i32.to_le_bytes()); // count = 1
        exp.extend_from_slice(&3u32.to_le_bytes()); // "ScaleParam"
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&2.5f32.to_le_bytes());
        // bHasGuid = 0
        exp.extend_from_slice(&0u32.to_le_bytes());

        let mut raw_pkg = Vec::new();
        raw_pkg.extend_from_slice(&0u32.to_le_bytes());
        raw_pkg.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        raw_pkg.extend_from_slice(&0u32.to_le_bytes());
        raw_pkg.extend_from_slice(&0u32.to_le_bytes());
        raw_pkg.extend_from_slice(&PKG_UNVERSIONED_PROPERTIES.to_le_bytes());
        raw_pkg.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        for off in [imp_off, imp_off, exp_off, bundle_off, bundle_off] {
            raw_pkg.extend_from_slice(&(off as i32).to_le_bytes());
        }
        raw_pkg.extend_from_slice(&pkg_names);
        // Export 0: MI_Test, class = Export(1) -> wait: make class_index = Export(0) or pass read_object_properties
        // Set class_index to Export(1) not needed — just add a dummy class export or test read_object_properties!
        raw_pkg.extend_from_slice(&0u64.to_le_bytes());
        raw_pkg.extend_from_slice(&(exp.len() as u64).to_le_bytes());
        raw_pkg.extend_from_slice(&1u32.to_le_bytes());
        raw_pkg.extend_from_slice(&0u32.to_le_bytes());
        raw_pkg.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw_pkg.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw_pkg.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw_pkg.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        raw_pkg.extend_from_slice(&0u64.to_le_bytes());
        raw_pkg.extend_from_slice(&0u32.to_le_bytes());
        raw_pkg.extend_from_slice(&[0u8; 4]);
        raw_pkg.extend_from_slice(&exp);

        let hdr = ZenPackageHeader::parse(&raw_pkg).unwrap();
        let cx = PropContext::ue5(&hdr, None, Some(&rep.usmap));
        let slice = hdr.export_data_slice(&raw_pkg, 0).unwrap();
        let decoded = crate::props::read_object_properties(slice, "MaterialInstanceConstant", 0, &cx).unwrap();
        assert_eq!(decoded.tail_offset, exp.len());
        assert_eq!(decoded.props.get("Score"), Some(&UeValue::Double(42.5)));
        let items = decoded.props.get("Items").and_then(UeValue::as_array).unwrap();
        assert_eq!(items.len(), 1);
        let item0 = items[0].as_struct().unwrap();
        assert_eq!(item0.get("Blend").and_then(UeValue::as_str), Some("EBlendMode::BLEND_Masked"));
        assert_eq!(item0.get("Tint").and_then(UeValue::as_linear_color), Some([0.5, 0.25, 0.0, 1.0]));
        let _ = read_export_object;
    }
}
