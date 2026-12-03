//! End-to-end UE5 Relaunch character asset converter (`IoStoreSet` -> MVS Classic `MVTX` / `skeleton` / `MVM1` /
//! re-parented `MVMT` entries) ready to pack into `<store>/chars/`.

use indexmap::IndexMap;
use mvs_iostore::assets::UeMaterialInstance;
use mvs_iostore::assets::material::read_material_instance;
use mvs_iostore::assets::mesh::{MeshReadOptions, read_skeletal_mesh};
use mvs_iostore::assets::skeleton::read_skeleton;
use mvs_iostore::assets::texture::read_texture;
use mvs_iostore::{GlobalScriptObjects, IoStoreSet, PropContext, Usmap, ZenPackageHeader};
use mvs_store::Store;
use serde::Serialize;

use crate::relaunch::encode_mesh::encode_ue_skeletal_mesh;
use crate::relaunch::encode_skeleton::encode_ue_skeleton;
use crate::relaunch::encode_texture::encode_ue_texture;
use crate::relaunch::reparent_material::{TextureInfo, reparent_ue_material};

/// Options controlling UE5 Relaunch character asset conversion.
#[derive(Clone, Debug)]
pub struct RelaunchImportOptions {
    /// Case-insensitive virtual path filter selecting one character's assets (e.g. `"/Characters/C036/"` or `"marceline"`).
    pub filter: String,
    /// Optional explicit Open Beta donor `MVMT` path in the base store; auto-selected from character materials if `None`.
    pub donor_material: Option<String>,
    pub mesh_options: MeshReadOptions,
    pub lwc_doubles: bool,
    pub ue51_top_level_asset_path: bool,
}

impl RelaunchImportOptions {
    pub fn for_filter(filter: impl Into<String>) -> Self {
        Self {
            filter: filter.into(),
            donor_material: None,
            mesh_options: MeshReadOptions::default(),
            lwc_doubles: true,
            ue51_top_level_asset_path: true,
        }
    }
}

/// Summary of converted and skipped assets from a UE5 Relaunch character folder.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelaunchImportReport {
    pub scanned_packages: usize,
    pub textures: Vec<String>,
    pub skeletons: Vec<String>,
    pub meshes: Vec<String>,
    pub materials: Vec<String>,
    pub donor_material_used: Option<String>,
    pub skipped_classes: IndexMap<String, usize>,
    pub warnings: Vec<String>,
}

/// Converted MVS Classic store entries produced from a UE5 Relaunch character.
#[derive(Clone, Debug, Default)]
pub struct ConvertedCharAssets {
    /// Object path -> `MVTX` bytes.
    pub textures: IndexMap<String, Vec<u8>>,
    /// Object path -> `skeleton` JSON bytes.
    pub skeletons: IndexMap<String, Vec<u8>>,
    /// Object path -> `MVM1` bytes.
    pub meshes: IndexMap<String, Vec<u8>>,
    /// Object path -> re-parented `MVMT` bytes.
    pub materials: IndexMap<String, Vec<u8>>,
    pub report: RelaunchImportReport,
}

/// Finds a suitable Open Beta character `MVMT` entry in `store` to serve as the shader donor when re-parenting UE5
/// character `MaterialInstanceConstant` assets.
pub fn find_donor_character_material(store: &Store, preferred: Option<&str>) -> Option<(String, Vec<u8>)> {
    let pack = store.kind("material").ok()?;
    if let Some(p) = preferred
        && let Ok(bytes) = pack.bytes(p)
    {
        return Some((p.to_owned(), bytes));
    }
    let mut fallback: Option<String> = None;
    for path in pack.paths() {
        let low = path.to_ascii_lowercase();
        if !low.contains("/characters/") {
            continue;
        }
        let leaf = low.rsplit('/').next().unwrap_or(&low);
        if !leaf.starts_with("mi_") {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(path.to_owned());
        }
        let noisy = ["outline", "eye", "hair", "shadow", "vfx", "fx_", "portrait", "ui_", "alpha", "glass"]
            .iter()
            .any(|k| leaf.contains(k));
        if !noisy && let Ok(bytes) = pack.bytes(path) {
            return Some((path.to_owned(), bytes));
        }
    }
    let fb = fallback?;
    let bytes = pack.bytes(&fb).ok()?;
    Some((fb, bytes))
}

/// Converts all supported visual assets (`Texture2D`/`TextureCube`, `Skeleton`, `SkeletalMesh`,
/// `MaterialInstanceConstant`) matching `opts.filter` from a mounted UE5 `IoStoreSet`.
pub fn convert_relaunch_character_assets(
    set: &IoStoreSet,
    global: Option<&GlobalScriptObjects>,
    usmap: Option<&Usmap>,
    donor_mvmt: Option<(&str, &[u8])>,
    opts: &RelaunchImportOptions,
) -> ConvertedCharAssets {
    let mut out = ConvertedCharAssets::default();
    if let Some((donor_path, _)) = donor_mvmt {
        out.report.donor_material_used = Some(donor_path.to_owned());
    }

    let filter_low = opts.filter.to_ascii_lowercase();
    let mut matched: Vec<String> = set
        .paths()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            low.ends_with(".uasset") && (filter_low.is_empty() || low.contains(&filter_low))
        })
        .map(str::to_owned)
        .collect();
    matched.sort();

    let mut imported_textures: IndexMap<String, TextureInfo> = IndexMap::new();
    let mut pending_materials: Vec<UeMaterialInstance> = Vec::new();

    // Pass 1: textures, skeletons, skeletal meshes, and material parameter extraction.
    for path in &matched {
        let Some((container, entry_idx)) = set.locate_path(path) else {
            continue;
        };
        let package_id = container.toc.chunk_ids.get(entry_idx).map_or(0, |c| c.id);
        let raw = match container.read_entry(entry_idx) {
            Ok(b) => b,
            Err(e) => {
                out.report.warnings.push(format!("{path}: chunk read failed: {e}"));
                continue;
            }
        };
        let mut hdr = match ZenPackageHeader::parse(&raw) {
            Ok(h) => h,
            Err(e) => {
                out.report.warnings.push(format!("{path}: ZenPackage header parse failed: {e}"));
                continue;
            }
        };
        hdr.populate_imported_packages(package_id, set);
        out.report.scanned_packages += 1;

        let cx = PropContext {
            hdr: &hdr,
            global,
            usmap,
            lwc_doubles: opts.lwc_doubles,
            ue51_top_level_asset_path: opts.ue51_top_level_asset_path,
        };

        for exp in hdr.resolved_exports(global) {
            if !exp.is_top_level {
                continue;
            }
            let short = exp.class_path.rsplit(['.', ':']).next().unwrap_or(&exp.class_path);
            match short {
                "Texture2D" | "TextureCube" => match read_texture(&raw, exp.index, &cx, package_id, Some(set)) {
                    Ok(tex) => match encode_ue_texture(&tex) {
                        Ok(mvtx) => {
                            let info = TextureInfo::default_2d(tex.path.clone(), tex.width, tex.height);
                            imported_textures.insert(tex.path.to_ascii_lowercase(), info);
                            out.report.textures.push(tex.path.clone());
                            out.textures.insert(tex.path, mvtx);
                        }
                        Err(e) => out.report.warnings.push(format!("{path}: MVTX encode: {e}")),
                    },
                    Err(e) => out.report.warnings.push(format!("{path}: Texture2D parse: {e}")),
                },
                "Skeleton" => match read_skeleton(&raw, exp.index, &cx) {
                    Ok(sk) => {
                        let obj_path = hdr.export_object_path(exp.index, global);
                        match encode_ue_skeleton(&obj_path, &sk) {
                            Ok(bytes) => {
                                out.report.skeletons.push(obj_path.clone());
                                out.skeletons.insert(obj_path, bytes);
                            }
                            Err(e) => out.report.warnings.push(format!("{path}: skeleton encode: {e}")),
                        }
                    }
                    Err(e) => out.report.warnings.push(format!("{path}: Skeleton parse: {e}")),
                },
                "SkeletalMesh" => {
                    match read_skeletal_mesh(&raw, exp.index, &cx, package_id, Some(set), opts.mesh_options) {
                        Ok(mesh) => match encode_ue_skeletal_mesh(&mesh) {
                            Ok(mvm1) => {
                                out.report.meshes.push(mesh.path.clone());
                                out.meshes.insert(mesh.path, mvm1);
                            }
                            Err(e) => out.report.warnings.push(format!("{path}: MVM1 encode: {e}")),
                        },
                        Err(e) => out.report.warnings.push(format!("{path}: SkeletalMesh parse: {e}")),
                    }
                }
                "MaterialInstanceConstant" => match read_material_instance(&raw, exp.index, &cx) {
                    Ok(mi) => pending_materials.push(mi),
                    Err(e) => out.report.warnings.push(format!("{path}: MaterialInstanceConstant parse: {e}")),
                },
                _ => {
                    *out.report.skipped_classes.entry(exp.class_path).or_default() += 1;
                }
            }
        }
    }

    // Pass 2: re-parent every extracted UE5 MaterialInstanceConstant onto the Open Beta donor MVMT.
    if let Some((_, donor_bytes)) = donor_mvmt {
        for mi in &pending_materials {
            match reparent_ue_material(donor_bytes, mi, &imported_textures) {
                Ok(mvmt) => {
                    out.report.materials.push(mi.path.clone());
                    out.materials.insert(mi.path.clone(), mvmt);
                }
                Err(e) => out.report.warnings.push(format!("{}: MVMT re-parent: {e}", mi.path)),
            }
        }
    } else if !pending_materials.is_empty() {
        out.report.warnings.push(format!(
            "{} MaterialInstanceConstant assets skipped (no Open Beta donor MVMT provided)",
            pending_materials.len()
        ));
    }

    out
}

#[cfg(test)]
mod tests {
    use mvs_iostore::assets::bulk::bulk_flags;
    use mvs_iostore::global::{GlobalScriptObjects, PackageObjectIndex};
    use mvs_iostore::toc::{ChunkId, ChunkType, CompressedBlock};
    use mvs_material::material::Entry;

    use super::*;
    use crate::jsonbin::{BodyRef, write_json_bin};
    use crate::kinds::material::MATERIAL_MAGIC;
    use crate::kinds::texture::read_header;

    fn encode_name_batch(names: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        if names.is_empty() {
            return out;
        }
        let str_bytes: usize = names.iter().map(|s| s.len()).sum();
        out.extend_from_slice(&(str_bytes as u32).to_le_bytes());
        out.extend_from_slice(&0xC164_0000u64.to_le_bytes());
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

    fn write_fstring(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    fn write_be40(out: &mut Vec<u8>, v: u64) {
        out.extend_from_slice(&[
            ((v >> 32) & 0xFF) as u8,
            ((v >> 24) & 0xFF) as u8,
            ((v >> 16) & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            (v & 0xFF) as u8,
        ]);
    }

    fn write_le40(out: &mut Vec<u8>, v: u64) {
        out.extend_from_slice(&[
            (v & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            ((v >> 16) & 0xFF) as u8,
            ((v >> 24) & 0xFF) as u8,
            ((v >> 32) & 0xFF) as u8,
        ]);
    }

    fn write_le24(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&[(v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8]);
    }

    fn build_single_entry_utoc(cid: ChunkId, payload_len: u64, file_name: &str) -> Vec<u8> {
        let mut dir_idx = Vec::new();
        write_fstring(&mut dir_idx, "../../../MultiVersus/Content/");
        dir_idx.extend_from_slice(&1u32.to_le_bytes());
        for v in [u32::MAX, u32::MAX, u32::MAX, 0u32] {
            dir_idx.extend_from_slice(&v.to_le_bytes());
        }
        dir_idx.extend_from_slice(&1u32.to_le_bytes());
        for v in [0u32, u32::MAX, 0u32] {
            dir_idx.extend_from_slice(&v.to_le_bytes());
        }
        dir_idx.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut dir_idx, file_name);

        let mut hdr = Vec::with_capacity(144);
        hdr.extend_from_slice(b"-==--==--==--==-");
        hdr.push(5); // v5
        hdr.extend_from_slice(&[0u8; 3]);
        hdr.extend_from_slice(&144u32.to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes()); // entry count
        hdr.extend_from_slice(&1u32.to_le_bytes()); // block count
        hdr.extend_from_slice(&12u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes()); // compression methods
        hdr.extend_from_slice(&32u32.to_le_bytes());
        hdr.extend_from_slice(&65536u32.to_le_bytes());
        hdr.extend_from_slice(&(dir_idx.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes());
        hdr.extend_from_slice(&1u64.to_le_bytes());
        hdr.extend_from_slice(&[0u8; 16]);
        hdr.push(1 << 3); // INDEXED
        hdr.extend_from_slice(&[0u8; 3]);
        hdr.extend_from_slice(&0u32.to_le_bytes()); // perfect_hash_seeds_count
        hdr.extend_from_slice(&0u64.to_le_bytes()); // partition_size
        hdr.extend_from_slice(&0u32.to_le_bytes()); // chunks_without_perfect_hash_count
        hdr.extend_from_slice(&0u32.to_le_bytes()); // reserved
        hdr.extend_from_slice(&[0u8; 40]);
        assert_eq!(hdr.len(), 144);

        let mut out = hdr;
        out.extend_from_slice(&cid.id.to_le_bytes());
        out.extend_from_slice(&cid.index.to_le_bytes());
        out.push(0);
        out.push(cid.raw_type);
        write_be40(&mut out, 0);
        write_be40(&mut out, payload_len);
        let blk = CompressedBlock {
            offset: 0,
            compressed_size: payload_len as u32,
            uncompressed_size: payload_len as u32,
            compression_method_index: 0,
        };
        write_le40(&mut out, blk.offset);
        write_le24(&mut out, blk.compressed_size);
        write_le24(&mut out, blk.uncompressed_size);
        out.push(blk.compression_method_index);
        out.extend_from_slice(&dir_idx);
        out
    }

    #[test]
    fn converts_relaunch_texture_and_material_from_iostore_set() {
        // Global script objects: /Script/Engine.Texture2D and /Script/Engine.MaterialInstanceConstant
        let mut g_raw = encode_name_batch(&["/Script/Engine", "Texture2D", "MaterialInstanceConstant"]);
        g_raw.extend_from_slice(&3i32.to_le_bytes());
        let eng_id = PackageObjectIndex((1u64 << 62) | 1);
        let tex_cls = PackageObjectIndex((1u64 << 62) | 2);
        let mat_cls = PackageObjectIndex((1u64 << 62) | 3);
        for (ni, gi, oi) in [(0u32, eng_id.0, u64::MAX), (1u32, tex_cls.0, eng_id.0), (2u32, mat_cls.0, eng_id.0)] {
            g_raw.extend_from_slice(&((2u32 << 30) | ni).to_le_bytes());
            g_raw.extend_from_slice(&0u32.to_le_bytes());
            g_raw.extend_from_slice(&gi.to_le_bytes());
            g_raw.extend_from_slice(&oi.to_le_bytes());
            g_raw.extend_from_slice(&u64::MAX.to_le_bytes());
        }
        let global = GlobalScriptObjects::parse(&g_raw).unwrap();

        // Build a minimal cooked Texture2D Zen package
        let t_names =
            encode_name_batch(&["/Game/Characters/Marceline/T_Marceline_D", "T_Marceline_D", "None", "PF_DXT1"]);
        let mut t_exp = Vec::new();
        t_exp.extend_from_slice(&2u32.to_le_bytes());
        t_exp.extend_from_slice(&0u32.to_le_bytes());
        t_exp.extend_from_slice(&0u32.to_le_bytes());
        t_exp.extend_from_slice(&[1u8, 0, 1, 0]);
        t_exp.extend_from_slice(&1u32.to_le_bytes());
        t_exp.extend_from_slice(&3u32.to_le_bytes());
        t_exp.extend_from_slice(&0u32.to_le_bytes());
        t_exp.extend_from_slice(&0i64.to_le_bytes());
        t_exp.extend_from_slice(&4i32.to_le_bytes());
        t_exp.extend_from_slice(&4i32.to_le_bytes());
        t_exp.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut t_exp, "PF_DXT1");
        t_exp.extend_from_slice(&0i32.to_le_bytes());
        t_exp.extend_from_slice(&1i32.to_le_bytes());
        t_exp.extend_from_slice(&bulk_flags::FORCE_INLINE_PAYLOAD.to_le_bytes());
        t_exp.extend_from_slice(&8i32.to_le_bytes());
        t_exp.extend_from_slice(&8i32.to_le_bytes());
        t_exp.extend_from_slice(&0i64.to_le_bytes());
        t_exp.extend_from_slice(&[0xAAu8; 8]);
        t_exp.extend_from_slice(&4i32.to_le_bytes());
        t_exp.extend_from_slice(&4i32.to_le_bytes());
        t_exp.extend_from_slice(&1i32.to_le_bytes());

        let imp_off = 52 + t_names.len();
        let exp_off = imp_off;
        let bundle_off = exp_off + 72;
        let mut tex_pkg = Vec::new();
        tex_pkg.extend_from_slice(&0u32.to_le_bytes());
        tex_pkg.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        tex_pkg.extend_from_slice(&0u32.to_le_bytes());
        tex_pkg.extend_from_slice(&0u32.to_le_bytes());
        tex_pkg.extend_from_slice(&0u32.to_le_bytes());
        tex_pkg.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        for off in [imp_off, imp_off, exp_off, bundle_off, bundle_off, bundle_off, bundle_off] {
            tex_pkg.extend_from_slice(&(off as i32).to_le_bytes());
        }
        tex_pkg.extend_from_slice(&t_names);
        tex_pkg.extend_from_slice(&0u64.to_le_bytes());
        tex_pkg.extend_from_slice(&(t_exp.len() as u64).to_le_bytes());
        tex_pkg.extend_from_slice(&1u32.to_le_bytes());
        tex_pkg.extend_from_slice(&0u32.to_le_bytes());
        tex_pkg.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        tex_pkg.extend_from_slice(&tex_cls.0.to_le_bytes());
        tex_pkg.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        tex_pkg.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        tex_pkg.extend_from_slice(&0u64.to_le_bytes());
        tex_pkg.extend_from_slice(&0u32.to_le_bytes());
        tex_pkg.extend_from_slice(&[0u8; 4]);
        tex_pkg.extend_from_slice(&t_exp);

        let tmp = std::env::temp_dir().join(format!("mvs_relaunch_import_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let cid = ChunkId::new(0x1234, 0, ChunkType::ExportBundleData);
        let utoc = build_single_entry_utoc(cid, tex_pkg.len() as u64, "Characters/Marceline/T_Marceline_D.uasset");
        std::fs::write(tmp.join("pakchunk0.utoc"), &utoc).unwrap();
        std::fs::write(tmp.join("pakchunk0.ucas"), &tex_pkg).unwrap();

        // Minimal donor MVMT
        let donor_hdr = br#"{
            "kind": "material",
            "version": 1, "material": "/Game/Beta/MI_Donor.MI_Donor", "base": "/Game/Beta/M_Master.M_Master",
            "shaderMap": "0000000000000000000000000000000000000000", "qualityLevel": 0, "featureLevel": 3,
            "domain": "MD_Surface", "blend": "BLEND_Opaque", "shadingModel": "MSM_DefaultLit", "shadingModels": 2,
            "twoSided": false, "opacityMaskClipValue": 0.3333, "ditheredLODTransition": false,
            "castDynamicShadowAsMasked": false, "translucencyLightingMode": "TLM_VolumetricNonDirectional",
            "decalBlendMode": "DBM_Translucent", "disableDepthTest": false, "responsiveAA": false,
            "translucencyVertexFog": true, "separateTranslucency": true, "allowTranslucentCustomDepthWrites": false,
            "usedSceneTextures": 0, "usedDBufferTextures": 0, "compilationFlags": [0, 0],
            "uniforms": {
                "layoutName": "Material", "size": 16, "resources": [], "vectorPreshaders": [],
                "scalarPreshaders": [], "preshaderNames": [], "scalars": [], "vectors": [],
                "textures": [], "values": []
            },
            "collections": [], "codes": [], "params": [],
            "shaders": { "offset": 0, "length": 0 }, "preshader": { "offset": 0, "length": 0 }
        }"#;
        let donor_mvmt = write_json_bin(MATERIAL_MAGIC, donor_hdr, &[&[][..]], &[BodyRef { offset: 0, length: 0 }]);
        assert!(matches!(Entry::decode(&donor_mvmt, "donor"), Ok(Entry::Material(_))));

        let set = IoStoreSet::open_dir(&tmp, None, None).unwrap();
        let res = convert_relaunch_character_assets(
            &set,
            Some(&global),
            None,
            Some(("/Game/Beta/MI_Donor.MI_Donor", &donor_mvmt)),
            &RelaunchImportOptions::for_filter("marceline"),
        );

        assert_eq!(res.report.scanned_packages, 1);
        assert_eq!(res.textures.len(), 1);
        assert!(res.report.warnings.is_empty(), "unexpected warnings: {:?}", res.report.warnings);
        let mvtx = res.textures.get("/Game/Characters/Marceline/T_Marceline_D.T_Marceline_D").unwrap();
        let hdr = read_header(mvtx).unwrap();
        assert_eq!((hdr.width, hdr.height), (4, 4));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
