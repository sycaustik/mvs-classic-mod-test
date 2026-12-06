//! End-to-end UE5 Relaunch character installer (`mvs --import-relaunch-char`): converts a character from the player's
//! local 2024–2025 MultiVersus Relaunch install (textures, skeletons, skeletal meshes, animations, re-parented
//! materials, `CharacterData`, `SkinData`) and writes an additive, opt-in `<store>/chars/` layer without mutating the
//! Open Beta base store or vanilla gameplay.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::{IndexMap, IndexSet};
use mvs_data::fighter::{
    Component, LookMeshes, Notify, NotifyTick, Section, Segment, SkinLook, SkinLookAudio, Slot, SubMesh,
};
use mvs_data::value::{Props as DataProps, Value as DataValue};
use mvs_data::{CharData, CustomCharMeta};
use mvs_iostore::assets::anim::read_anim_sequence;
use mvs_iostore::assets::material::read_material_instance;
use mvs_iostore::assets::mesh::{MeshReadOptions, read_skeletal_mesh};
use mvs_iostore::assets::skeleton::{UeReferenceSkeleton, read_skeleton};
use mvs_iostore::assets::texture::read_texture;
use mvs_iostore::assets::{UeMaterialInstance, UeSkeletalMesh};
use mvs_iostore::props::{UeValue, read_export_object, read_export_object_partial};
use mvs_iostore::{InspectOptions, PropContext, ZenPackageHeader, open_relaunch_mount};
use mvs_material::menuscene::{
    MontageSection, MontageSegment, PodiumFighter, PodiumFighterSkins, SceneData, SceneMontage, level_suffix,
    preview_suffix, read_entry as read_menuscene_entry,
};
use mvs_store::chars_layer::{CHARS_FORMAT, CharsEntry, CharsManifest, chars_dir, read_chars, write_chars};
use mvs_store::manage::{clean_store, read_manifest};
use mvs_store::writer::PackWriter;
use mvs_store::{KindRecord, Pack};

use crate::game::{
    FIGHTER_BIND_VERSION, MENUSCENE_BIND_VERSION, exported, fighter_entry_path, menuscene_dir, ui_entry_path,
};
use crate::jsonbin::json_bin;
use crate::kinds::fighter::draws::SkinMesh;
use crate::kinds::object::OBJECT_KIND_VERSION;
use crate::kinds::text::{GAME_CULTURE, TEXT_KIND_VERSION};
use crate::relaunch::encode_anim::encode_ue_anim_sequence;
use crate::relaunch::encode_mesh::encode_ue_skeletal_mesh;
use crate::relaunch::encode_skeleton::encode_ue_skeleton;
use crate::relaunch::encode_texture::encode_ue_texture;
use crate::relaunch::reparent_material::{TextureInfo, reparent_ue_material};
use crate::run::run_id;
use crate::run::store_lock::StoreLock;

const USAGE: &str = "import-relaunch-char <relaunch-dir> --char <filter> [options]
  --char <filter>     character folder/code filter in the relaunch install (e.g. C031 for Marceline)
  --key <roster-key>  override the custom roster key (default: derived from CharacterData.DisplayName)
  --donor <char-key>  Open Beta donor fighter template for base sim hooks (default: shaggy)
  --store <dir>       path to the MVS Classic store folder (default: auto-detected near mvs.exe)
  --out <file>        write the import summary to a text file (recommended on Windows)";

/// CLI entrypoint shared by `mvs --import-relaunch-char`.
pub fn run_import_relaunch_char(mut args: Vec<String>) -> Result<(), String> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let out_path = take_opt(&mut args, "--out")?.map(PathBuf::from);
    if let Some(p) = &out_path {
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, "mvs import-relaunch-char: starting...\n");
        let panic_out = p.clone();
        std::panic::set_hook(Box::new(move |info| {
            let _ = std::fs::write(&panic_out, format!("mvs import-relaunch-char PANIC: {info}\n"));
        }));
    }

    let result = run_import_inner(args, out_path.as_deref());
    match result {
        Ok(report) => {
            if let Some(p) = &out_path {
                std::fs::write(p, &report).map_err(|e| format!("{}: {e}", p.display()))?;
            }
            print!("{report}");
            Ok(())
        }
        Err(e) => {
            if let Some(p) = &out_path {
                let _ = std::fs::write(p, format!("mvs import-relaunch-char ERROR: {e}\n"));
            }
            Err(e)
        }
    }
}

fn run_import_inner(mut args: Vec<String>, out_path: Option<&Path>) -> Result<String, String> {
    let char_filter = take_opt(&mut args, "--char")?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("missing required --char <filter>\n{USAGE}"))?;
    let key_override = take_opt(&mut args, "--key")?;
    let donor_char = take_opt(&mut args, "--donor")?.unwrap_or_else(|| "shaggy".into());
    let store_arg = take_opt(&mut args, "--store")?.map(PathBuf::from);

    let relaunch_dir = PathBuf::from(args.first().ok_or_else(|| format!("missing <relaunch-dir>\n{USAGE}"))?);
    if args.len() > 1 {
        return Err(format!("import-relaunch-char: unknown arguments {:?}\n{USAGE}", &args[1..]));
    }

    let store_dir = match store_arg {
        Some(p) => p,
        None => detect_store_dir().ok_or_else(|| {
            "could not auto-detect the MVS Classic store folder; pass --store <path-to-store>".to_owned()
        })?,
    };

    install_relaunch_character(&relaunch_dir, &store_dir, &char_filter, key_override.as_deref(), &donor_char, out_path)
}

fn detect_store_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("store"));
        candidates.push(dir.join("data").join("store"));
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("data").join("store"));
            candidates.push(parent.join("store"));
            candidates.push(parent.join("content").join("store"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("store"));
        candidates.push(cwd.join("data").join("store"));
        candidates.push(cwd.join("content").join("store"));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("data").join("store"));
        }
    }
    for env_key in ["APPDATA", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(env_key) {
            let b = PathBuf::from(base);
            candidates.push(b.join("MVS Classic").join("store"));
            candidates.push(b.join("MVS Classic").join("data").join("store"));
            candidates.push(b.join("mvs-classic").join("store"));
            candidates.push(b.join("mvs-classic").join("data").join("store"));
        }
    }
    candidates.into_iter().find(|p| p.join("store.json").is_file())
}

fn take_opt(args: &mut Vec<String>, flag: &str) -> Result<Option<String>, String> {
    let Some(i) = args.iter().position(|a| a == flag) else {
        return Ok(None);
    };
    if i + 1 >= args.len() {
        return Err(format!("{flag} requires a value"));
    }
    let val = args.remove(i + 1);
    args.remove(i);
    Ok(Some(val))
}

#[derive(Clone, Debug)]
struct DecodedSkinMeta {
    asset_name: String,
    object_path: String,
    slug: String,
    display_name: String,
    mesh_override: Option<String>,
    /// SubMesh key -> (mesh_object_path, override_materials)
    sub_meshes: IndexMap<String, (String, Vec<String>)>,
    /// Main mesh material overrides (LocalPlayer / Menu)
    materials: Vec<String>,
    variant_icon_mat: Option<String>,
    reward_thumb: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct DecodedCharMeta {
    display_name: String,
    slug: String,
    class_tail: String,
    default_skin_path: Option<String>,
    select_portrait_mat: Option<String>,
    collections_portrait_mat: Option<String>,
    reward_thumb: Option<String>,
}

struct ConvertedAnimMeta {
    object_path: String,
    asset_name: String,
    length: f64,
}

#[derive(Clone, Debug)]
struct DecodedMontage {
    asset_name: String,
    length: f64,
    rate_scale: f64,
    segments: Vec<Segment>,
    sections: Vec<Section>,
}

#[derive(Clone, Debug)]
struct DecodedBranchGroup {
    asset_name: String,
    summary: String,
}

/// Converts a Relaunch character matching `char_filter` from `relaunch_dir` and installs it into `<store_dir>/chars/`.
pub fn install_relaunch_character(
    relaunch_dir: &Path,
    store_dir: &Path,
    char_filter: &str,
    key_override: Option<&str>,
    donor_char: &str,
    out_path: Option<&Path>,
) -> Result<String, String> {
    let mut log = String::new();
    let _ = writeln!(log, "=== MVS CLASSIC RELAUNCH CHARACTER IMPORT ===");
    let _ = writeln!(log, "relaunch dir: {}", relaunch_dir.display());
    let _ = writeln!(log, "store dir:    {}", store_dir.display());
    let _ = writeln!(log, "char filter:  {char_filter}");

    let base_manifest = read_manifest(store_dir)
        .map_err(|e| format!("base store manifest: {e}"))?
        .ok_or_else(|| format!("no base store manifest in {}", store_dir.display()))?;
    let base_mat_pack = open_base_pack(store_dir, &base_manifest, "material")?;

    let (skin_donor_path, skin_donor_mvmt) =
        find_donor_skin_material(store_dir, &base_manifest, &base_mat_pack, donor_char)
            .ok_or_else(|| "base store has no character skin donor material".to_owned())?;
    let (slate_donor_path, slate_donor_mvmt) =
        find_donor_slate_material(store_dir, &base_manifest, &base_mat_pack, donor_char)
            .ok_or_else(|| "base store has no slate portrait donor material".to_owned())?;
    let _ = writeln!(log, "skin donor:   {skin_donor_path}");
    let _ = writeln!(log, "slate donor:  {slate_donor_path}");
    write_checkpoint(out_path, &log, "mounting relaunch install...");

    let mount = open_relaunch_mount(relaunch_dir, &InspectOptions::default(), true)
        .map_err(|e| format!("mount relaunch install: {e}"))?;
    let _ = writeln!(
        log,
        "relaunch mounted: {} paths, usmap={}",
        mount.set.path_count(),
        mount.usmap.as_ref().map_or(0, |u| u.structs.len())
    );

    let filter_low = char_filter.to_ascii_lowercase();
    let mut matched: Vec<String> = mount
        .set
        .paths()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            low.ends_with(".uasset") && low.contains(&filter_low)
        })
        .map(str::to_owned)
        .collect();
    matched.sort();
    if matched.is_empty() {
        return Err(format!("no .uasset packages matched filter {char_filter:?}"));
    }
    let _ = writeln!(log, "matched packages: {}", matched.len());
    write_checkpoint(out_path, &log, &format!("converting {} packages...", matched.len()));

    let mut textures: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut texture_infos: IndexMap<String, TextureInfo> = IndexMap::new();
    let mut skeletons: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut primary_skeleton: Option<UeReferenceSkeleton> = None;
    let mut meshes: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut mesh_meta: IndexMap<String, UeSkeletalMesh> = IndexMap::new();
    let mut animations: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut anim_metas: Vec<ConvertedAnimMeta> = Vec::new();
    let mut decoded_montages: Vec<DecodedMontage> = Vec::new();
    let mut branch_groups: Vec<DecodedBranchGroup> = Vec::new();
    let mut fad_probes: Vec<String> = Vec::new();
    let mut raw_materials: Vec<UeMaterialInstance> = Vec::new();
    let mut char_meta: Option<DecodedCharMeta> = None;
    let mut skins: Vec<DecodedSkinMeta> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for (idx, path) in matched.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(128) {
            write_checkpoint(out_path, &log, &format!("converting {}/{}: {path}", idx + 1, matched.len()));
        }
        let Some((container, entry_idx)) = mount.set.locate_path(path) else { continue };
        let package_id = container.toc.chunk_ids.get(entry_idx).map_or(0, |c| c.id);
        let Ok(raw) = catch_res(|| container.read_entry(entry_idx)) else { continue };
        let Ok(mut hdr) = catch_res(|| ZenPackageHeader::parse(&raw)) else { continue };
        hdr.populate_imported_packages(package_id, &mount.set);
        let cx = PropContext::ue5(&hdr, mount.global_script.as_ref(), mount.usmap.as_ref());

        for exp in hdr.resolved_exports(mount.global_script.as_ref()) {
            if !exp.is_top_level {
                continue;
            }
            let short = exp.class_path.rsplit(['.', ':']).next().unwrap_or(&exp.class_path);
            match short {
                "Texture2D" | "TextureCube" => {
                    match catch_res(|| read_texture(&raw, exp.index, &cx, package_id, Some(&mount.set))) {
                        Ok(tex) => match catch_res(|| encode_ue_texture(&tex)) {
                            Ok(mvtx) => {
                                texture_infos.insert(
                                    tex.path.to_ascii_lowercase(),
                                    TextureInfo::default_2d(tex.path.clone(), tex.width, tex.height),
                                );
                                textures.insert(tex.path, mvtx);
                            }
                            Err(e) => warnings.push(format!("{path}: MVTX encode: {e}")),
                        },
                        Err(e) => warnings.push(format!("{path}: Texture2D: {e}")),
                    }
                }
                "Skeleton" => match catch_res(|| read_skeleton(&raw, exp.index, &cx)) {
                    Ok(sk) => {
                        let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                        match catch_res(|| encode_ue_skeleton(&obj_path, &sk)) {
                            Ok(bytes) => {
                                if primary_skeleton.as_ref().is_none_or(|p| sk.bones.len() > p.bones.len()) {
                                    primary_skeleton = Some(sk);
                                }
                                skeletons.insert(obj_path, bytes);
                            }
                            Err(e) => warnings.push(format!("{path}: Skeleton encode: {e}")),
                        }
                    }
                    Err(e) => warnings.push(format!("{path}: Skeleton: {e}")),
                },
                "SkeletalMesh" => {
                    match catch_res(|| {
                        read_skeletal_mesh(
                            &raw,
                            exp.index,
                            &cx,
                            package_id,
                            Some(&mount.set),
                            MeshReadOptions::default(),
                        )
                    }) {
                        Ok(mesh) => match catch_res(|| encode_ue_skeletal_mesh(&mesh)) {
                            Ok(mvm1) => {
                                let mp = mesh.path.clone();
                                meshes.insert(mp.clone(), mvm1);
                                mesh_meta.insert(mp, mesh);
                            }
                            Err(e) => warnings.push(format!("{path}: MVM1 encode: {e}")),
                        },
                        Err(e) => warnings.push(format!("{path}: SkeletalMesh: {e}")),
                    }
                }
                "AnimSequence" => {
                    match catch_res(|| read_anim_sequence(&raw, exp.index, &cx, package_id, Some(&mount.set))) {
                        Ok(anim) => match catch_res(|| encode_ue_anim_sequence(&anim)) {
                            Ok(mva3) => {
                                let asset_name = asset_short(&anim.path).to_owned();
                                anim_metas.push(ConvertedAnimMeta {
                                    object_path: anim.path.clone(),
                                    asset_name,
                                    length: anim.sequence_length.max(0.1),
                                });
                                animations.insert(anim.path, mva3);
                            }
                            Err(e) => warnings.push(format!("{path}: MVA3 encode: {e}")),
                        },
                        Err(e) => warnings.push(format!("{path}: AnimSequence: {e}")),
                    }
                }
                "AnimMontage" => {
                    if let Ok(obj) = catch_res(|| read_export_object(&raw, exp.index, &cx)) {
                        let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                        let name = asset_short(&obj_path);
                        let low = name.to_ascii_lowercase();
                        if fad_probes.len() < 10
                            && (low.contains("combo1")
                                || low.contains("attack_up")
                                || low.contains("attack_neutral")
                                || low.contains("special_down_intro")
                                || low.contains("special_forward_montage")
                                || low.contains("special_up_intro"))
                        {
                            let inner: Vec<String> = hdr
                                .resolved_exports(mount.global_script.as_ref())
                                .into_iter()
                                .filter(|e| !e.is_top_level)
                                .filter_map(|e| {
                                    let cls = e.class_path.rsplit(['.', ':']).next().unwrap_or(&e.class_path);
                                    let lc = cls.to_ascii_lowercase();
                                    if lc.starts_with("ak_") || lc.contains("condition") || lc == "mvsactiongroup" {
                                        return None;
                                    }
                                    if (lc.contains("hit")
                                        || lc.contains("spawn")
                                        || lc.contains("move")
                                        || lc.contains("vis")
                                        || lc.contains("mesh")
                                        || lc.contains("proj")
                                        || lc.contains("stake")
                                        || lc.contains("charge")
                                        || lc.contains("attack"))
                                        && let Ok((ip, _)) =
                                            catch_res(|| read_export_object_partial(&raw, e.index, &cx))
                                    {
                                        let ks: Vec<&str> = ip.keys().map(String::as_str).take(8).collect();
                                        return Some(format!("{cls}{ks:?}"));
                                    }
                                    Some(cls.to_owned())
                                })
                                .collect();
                            fad_probes.push(format!(
                                "MTG {name}: combat_inner({}): {}",
                                inner.len(),
                                inner.iter().take(18).cloned().collect::<Vec<_>>().join(", ")
                            ));
                        }
                        if let Some(m) = parse_ue_montage(&obj_path, &obj.props) {
                            decoded_montages.push(m);
                        }
                    }
                }
                "PfgBranchGroup" => {
                    if let Ok(obj) = catch_res(|| read_export_object(&raw, exp.index, &cx)) {
                        let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                        branch_groups.push(summarize_branch_group(&obj_path, &obj.props));
                    }
                }
                "PfgFixedAnimDataAsset" => {
                    let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                    let name = asset_short(&obj_path);
                    let low_name = name.to_ascii_lowercase();
                    let interesting = low_name.contains("combo1")
                        || low_name.contains("attack_up")
                        || low_name.contains("air_forward")
                        || low_name.contains("special_down")
                        || low_name.contains("special_forward_montage")
                        || low_name.contains("special_up");
                    if fad_probes.len() < 8 && (interesting || fad_probes.len() < 2) {
                        let inner_classes: Vec<String> = hdr
                            .resolved_exports(mount.global_script.as_ref())
                            .into_iter()
                            .filter(|e| !e.is_top_level)
                            .map(|e| {
                                let cls = e.class_path.rsplit(['.', ':']).next().unwrap_or(&e.class_path);
                                let low_cls = cls.to_ascii_lowercase();
                                if (low_cls.contains("hit")
                                    || low_cls.contains("spawn")
                                    || low_cls.contains("move")
                                    || low_cls.contains("branch"))
                                    && let Ok((ip, _)) = catch_res(|| read_export_object_partial(&raw, e.index, &cx))
                                {
                                    let ks: Vec<&str> = ip.keys().map(String::as_str).take(8).collect();
                                    return format!("{cls}{ks:?}");
                                }
                                cls.to_owned()
                            })
                            .collect();
                        match catch_res(|| read_export_object_partial(&raw, exp.index, &cx)) {
                            Ok((props, _)) => {
                                let n_count =
                                    props.get("NotifyData").and_then(UeValue::as_array).map_or(0, |a| a.len());
                                fad_probes.push(format!(
                                    "{name}: NotifyData={n_count}, inner({}): {}",
                                    inner_classes.len(),
                                    inner_classes.iter().take(12).cloned().collect::<Vec<_>>().join(", ")
                                ));
                            }
                            Err(e) => {
                                fad_probes.push(format!("{name}: ERR {e}"));
                            }
                        }
                    }
                }
                "MaterialInstanceConstant" => match catch_res(|| read_material_instance(&raw, exp.index, &cx)) {
                    Ok(mi) => raw_materials.push(mi),
                    Err(e) => warnings.push(format!("{path}: MaterialInstanceConstant: {e}")),
                },
                "CharacterData" => {
                    if let Ok(obj) = catch_res(|| read_export_object(&raw, exp.index, &cx)) {
                        char_meta = Some(parse_char_meta(&obj.props));
                    }
                }
                "SkinData" => {
                    if let Ok(obj) = catch_res(|| read_export_object(&raw, exp.index, &cx)) {
                        let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                        skins.push(parse_skin_meta(&obj_path, &obj.props));
                    }
                }
                _ => {}
            }
        }
    }

    // Re-parent materials: material pack entries are keyed by bare object path (no `?ctx=`), while
    // fighter/ui entries reference them as DrawRefs (`<path>?ctx=skin` / `<path>?ctx=slate`).
    let mut materials: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut skin_mat_paths: IndexSet<String> = IndexSet::new();
    let mut slate_mat_paths: IndexSet<String> = IndexSet::new();
    for mi in &raw_materials {
        let is_ui = is_ui_material(mi);
        let (ctx, donor_bytes) =
            if is_ui { ("slate", slate_donor_mvmt.as_slice()) } else { ("skin", skin_donor_mvmt.as_slice()) };
        match catch_res(|| reparent_ue_material(donor_bytes, mi, &texture_infos)) {
            Ok(mvmt) => {
                if is_ui {
                    slate_mat_paths.insert(mi.path.clone());
                } else {
                    skin_mat_paths.insert(mi.path.clone());
                }
                materials.insert(mi.path.clone(), mvmt);
            }
            Err(e) => warnings.push(format!("{}: MVMT re-parent ({ctx}): {e}", mi.path)),
        }
    }

    let cmeta = char_meta.unwrap_or_else(|| DecodedCharMeta {
        display_name: char_filter.to_owned(),
        slug: format!("character_{}", char_filter.to_ascii_lowercase()),
        class_tail: "Bruiser".into(),
        ..Default::default()
    });
    let char_key = key_override
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| derive_roster_key(&cmeta.display_name, char_filter));
    if mvs_protocol::roster::CHARACTERS.contains(&char_key.as_str()) {
        return Err(format!("refusing to overwrite vanilla Open Beta character key {char_key:?}; pass --key <name>"));
    }

    // Sort skins so the CharacterData.DefaultSkin comes first.
    let def_skin_low = cmeta.default_skin_path.as_deref().map(str::to_ascii_lowercase);
    skins.sort_by(|a, b| {
        let a_def = def_skin_low.as_deref() == Some(a.object_path.to_ascii_lowercase().as_str());
        let b_def = def_skin_low.as_deref() == Some(b.object_path.to_ascii_lowercase().as_str());
        b_def.cmp(&a_def).then_with(|| a.asset_name.cmp(&b.asset_name))
    });
    if skins.is_empty() {
        return Err(format!("no SkinData assets found for {char_filter}"));
    }

    let _ = writeln!(log, "\nconverted assets for {char_key:?} ({:?}):", cmeta.display_name);
    let _ = writeln!(log, "  textures (MVTX):   {}", textures.len());
    let _ = writeln!(log, "  skeletons (JSON):  {}", skeletons.len());
    let _ = writeln!(log, "  meshes (MVM1):     {}", meshes.len());
    let _ = writeln!(log, "  animations (MVA3): {}", animations.len());
    let _ = writeln!(log, "  materials (MVMT):  {}", materials.len());
    let _ = writeln!(log, "  skins decoded:     {}", skins.len());

    // Pick Marceline's primary body mesh (prefer "body" submesh over 3-vert Core mesh so she's visible immediately!).
    let primary_body_mesh_for = |skin: &DecodedSkinMeta| -> Option<String> {
        skin.sub_meshes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("body"))
            .map(|(_, (m, _))| m.clone())
            .or_else(|| {
                // Otherwise pick the largest skeletal mesh in this skin's submeshes or MeshOverride.
                skin.sub_meshes
                    .values()
                    .map(|(m, _)| m)
                    .chain(skin.mesh_override.iter())
                    .max_by_key(|m| mesh_meta.get(*m).and_then(|u| u.lods.first()).map_or(0, |l| l.position.vertices))
                    .cloned()
            })
            .or_else(|| {
                mesh_meta
                    .values()
                    .max_by_key(|u| u.lods.first().map_or(0, |l| l.position.vertices))
                    .map(|u| u.path.clone())
            })
    };

    let default_skin = &skins[0];
    let default_body_mesh =
        primary_body_mesh_for(default_skin).ok_or_else(|| format!("no converted SkeletalMesh found for {char_key}"))?;
    let _ = writeln!(log, "  default skin:      {} ({})", default_skin.asset_name, default_skin.display_name);
    let _ = writeln!(log, "  primary body mesh: {default_body_mesh}");

    // 1. Build additive gamedata (/GameData/Index.Index + /GameData/Char/<key>.<key>).
    let base_gd = open_base_pack(store_dir, &base_manifest, mvs_data::KIND)?;
    let mut gd_index: mvs_data::Index =
        mvs_data::decode(&base_gd.bytes(mvs_data::path::INDEX).map_err(|e| e.to_string())?)
            .map_err(|e| format!("decode base gamedata Index: {e}"))?;
    if !gd_index.characters.contains(&char_key) {
        gd_index.characters.push(char_key.clone());
    }

    let donor_bytes = base_gd
        .bytes(&mvs_data::path::char(donor_char))
        .map_err(|e| format!("read donor gamedata Char/{donor_char}: {e}"))?;
    let mut char_data: CharData =
        mvs_data::decode(&donor_bytes).map_err(|e| format!("decode donor CharData {donor_char}: {e}"))?;
    let move_bindings = patch_char_data(
        &mut char_data,
        &char_key,
        &default_body_mesh,
        &skins,
        primary_skeleton.as_ref(),
        &mesh_meta,
        &anim_metas,
        &decoded_montages,
    );

    // 2. Build /Fighter/<key>.<key> draws JSON.
    let fighter_json = build_fighter_entry(&char_key, &skins, &primary_body_mesh_for, &mesh_meta, &skin_mat_paths)?;

    // 3. Build additive menuscene entries (Podium + Preview/<key>/Default + per-skin Previews).
    let menuscene_entries =
        build_menuscene_entries(store_dir, &base_manifest, &char_key, donor_char, &skins, &anim_metas)?;

    // 4. Build additive ui entries (menu + hud bundles with Marceline on Character Select & HUD portrait).
    let ui_entries = build_ui_entries(
        store_dir,
        &base_manifest,
        &char_key,
        donor_char,
        &cmeta,
        &skins,
        &slate_mat_paths,
        &textures,
        &texture_infos,
    )?;

    // 5. Write all additive packs + manifest atomically into <store>/chars/.
    write_checkpoint(out_path, &log, "writing <store>/chars/ packs...");
    let _lock = StoreLock::take(store_dir).map_err(|e| format!("store lock: {e}"))?;
    let layer = chars_dir(store_dir);
    std::fs::create_dir_all(&layer).map_err(|e| format!("{}: {e}", layer.display()))?;
    let old = read_chars(&layer).ok().flatten();
    let _ = clean_store(&layer, old.as_ref().map(CharsManifest::as_manifest).as_ref(), &|_| false);

    let run = run_id();
    let mut kinds: IndexMap<String, KindRecord> = IndexMap::new();

    if !textures.is_empty() {
        write_kind_pack(&layer, &run, "texture", &base_manifest, "application/octet-stream", &textures, &mut kinds)?;
    }
    if !skeletons.is_empty() {
        write_kind_pack(&layer, &run, "skeleton", &base_manifest, "application/json", &skeletons, &mut kinds)?;
    }
    if !meshes.is_empty() {
        write_kind_pack(&layer, &run, "mesh", &base_manifest, "application/octet-stream", &meshes, &mut kinds)?;
    }
    if !materials.is_empty() {
        write_kind_pack(&layer, &run, "material", &base_manifest, "application/octet-stream", &materials, &mut kinds)?;
    }
    if !animations.is_empty() {
        write_kind_pack(
            &layer,
            &run,
            "animation",
            &base_manifest,
            "application/octet-stream",
            &animations,
            &mut kinds,
        )?;
    }

    let mut gd_entries = IndexMap::new();
    gd_entries.insert(
        mvs_data::path::INDEX.to_owned(),
        mvs_data::value::encode(&gd_index).map_err(|e| format!("encode Index: {e}"))?,
    );
    gd_entries.insert(
        mvs_data::path::char(&char_key),
        mvs_data::value::encode(&char_data).map_err(|e| format!("encode CharData: {e}"))?,
    );
    write_kind_pack(&layer, &run, mvs_data::KIND, &base_manifest, "application/octet-stream", &gd_entries, &mut kinds)?;

    let mut fighter_entries = IndexMap::new();
    fighter_entries.insert(exported(&fighter_entry_path(&char_key)), fighter_json);
    write_kind_pack(&layer, &run, "fighter", &base_manifest, "application/json", &fighter_entries, &mut kinds)?;

    if !menuscene_entries.is_empty() {
        write_kind_pack(
            &layer,
            &run,
            "menuscene",
            &base_manifest,
            "application/octet-stream",
            &menuscene_entries,
            &mut kinds,
        )?;
    }
    if !ui_entries.is_empty() {
        write_kind_pack(&layer, &run, "ui", &base_manifest, "application/json", &ui_entries, &mut kinds)?;
    }

    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let manifest = CharsManifest {
        format: CHARS_FORMAT,
        build_id: base_manifest.build_id.clone(),
        characters: vec![CharsEntry {
            key: char_key.clone(),
            file: format!("relaunch:{char_filter}"),
            bytes: matched.len() as u64,
            hash: format!("relaunch-{char_filter}-{run}"),
            modified: now_ms,
        }],
        base: base_manifest.kinds.iter().map(|(k, r)| (k.clone(), r.file.clone())).collect(),
        kinds,
    };
    write_chars(&layer, &manifest).map_err(|e| format!("write chars manifest: {e}"))?;
    let _ = clean_store(&layer, Some(&manifest.as_manifest()), &|_| false);

    let _ = writeln!(log, "\nSUCCESS: installed {char_key:?} ({:?}) into {}", cmeta.display_name, layer.display());
    if !warnings.is_empty() {
        let _ = writeln!(log, "warnings ({}, showing up to 10):", warnings.len());
        for w in warnings.iter().take(10) {
            let _ = writeln!(log, "  {w}");
        }
    }
    let _ = writeln!(
        log,
        "\n--- MOVE BINDINGS ({} bound, montages={}, branch_groups={}) ---",
        move_bindings.len(),
        decoded_montages.len(),
        branch_groups.len()
    );
    for b in move_bindings.iter().take(30) {
        let _ = writeln!(log, "  {b}");
    }
    for bg in branch_groups.iter().take(12) {
        let _ = writeln!(log, "  BG {}: {}", bg.asset_name, bg.summary);
    }
    let loco_anims: Vec<&str> = anim_metas
        .iter()
        .map(|a| a.asset_name.as_str())
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            !l.contains("attack") && !l.contains("special") && !l.contains("emote") && !l.contains("taunt")
        })
        .collect();
    let _ = writeln!(log, "\n--- LOCOMOTION ANIMS ({}) ---\n  {:?}", loco_anims.len(), loco_anims);
    let specials: Vec<&DecodedMontage> =
        decoded_montages.iter().filter(|m| m.asset_name.to_ascii_lowercase().contains("special")).collect();
    let _ = writeln!(log, "\n--- SPECIAL MONTAGES ({}) ---", specials.len());
    for m in specials.iter().take(30) {
        let segs: Vec<&str> = m.segments.iter().map(|s| s.anim.as_str()).collect();
        let _ = writeln!(log, "  MTG {} (len={:.3}s): {:?}", m.asset_name, m.length, segs);
    }
    if let Some(usmap) = mount.usmap.as_ref() {
        let _ = writeln!(log, "\n--- FAD USMAP SCHEMAS ---");
        for sname in [
            "PfgFixedAnimDataAsset",
            "PfgSlotSet",
            "PFGBoneLocations",
            "PfgFixedSocketTransform",
            "PfgFixedTransform",
            "PfgFixedTransform2D",
        ] {
            if let Some(st) = usmap.structs.get(sname) {
                let props: Vec<String> = st.properties.iter().map(|p| format!("{}:{:?}", p.name, p.ty)).collect();
                let _ = writeln!(log, "  {sname} (super={:?}): {}", st.super_struct, props.join(", "));
            }
        }
    }
    for f in &fad_probes {
        let _ = writeln!(log, "  FAD {f}");
    }
    let _ = writeln!(log, "\nLaunch MVS Classic and pick {:?} in Lab or Local Play!", cmeta.display_name);
    Ok(log)
}

fn open_base_pack(store_dir: &Path, base_manifest: &mvs_store::Manifest, kind: &str) -> Result<Pack, String> {
    let rec = base_manifest.kinds.get(kind).ok_or_else(|| format!("base store has no {kind} kind"))?;
    Pack::open(kind, store_dir.join(&rec.file)).map_err(|e| format!("open base {kind} pack: {e}"))
}

fn write_kind_pack(
    layer: &Path,
    run: &str,
    kind: &str,
    base_manifest: &mvs_store::Manifest,
    content_type: &str,
    entries: &IndexMap<String, Vec<u8>>,
    out_kinds: &mut IndexMap<String, KindRecord>,
) -> Result<(), String> {
    let version = base_manifest.kinds.get(kind).map_or(1, |r| r.version);
    let file_name = format!("{kind}-{run}.pack");
    let path = layer.join(&file_name);
    let mut writer = PackWriter::create(&path).map_err(|e| format!("create {file_name}: {e}"))?;
    for (entry_path, bytes) in entries {
        writer.add(entry_path, content_type, bytes).map_err(|e| format!("{file_name} add {entry_path}: {e}"))?;
    }
    let summary = writer.finish().map_err(|e| format!("finish {file_name}: {e}"))?;
    out_kinds.insert(
        kind.to_owned(),
        KindRecord {
            file: file_name,
            version,
            entries: summary.entries,
            bytes: summary.bytes,
            failed: 0,
            partial: false,
            reads: IndexMap::new(),
        },
    );
    Ok(())
}

fn strip_draw_ctx(draw_ref: &str) -> &str {
    draw_ref.split_once("?ctx=").map_or(draw_ref, |(m, _)| m)
}

fn find_donor_skin_material(
    store_dir: &Path,
    base_manifest: &mvs_store::Manifest,
    mat_pack: &Pack,
    donor_char: &str,
) -> Option<(String, Vec<u8>)> {
    // 1. Prefer an actual `?ctx=skin` DrawRef from the donor fighter's `skinSlots`.
    if let Ok(fighter_pack) = open_base_pack(store_dir, base_manifest, "fighter") {
        let entry_path = exported(&fighter_entry_path(donor_char));
        if let Ok(bytes) = fighter_pack.bytes(&entry_path)
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(slots) = v.get("skinSlots").and_then(|s| s.as_object())
        {
            for per_mesh in slots.values().filter_map(|m| m.as_object()) {
                for mesh in per_mesh.values() {
                    for team in ["local", "menu", "red", "blue"] {
                        let Some(arr) = mesh.get(team).and_then(|a| a.as_array()) else { continue };
                        for draw in arr.iter().filter_map(|x| x.as_str()) {
                            if !draw.ends_with("?ctx=skin") {
                                continue;
                            }
                            let bare = strip_draw_ctx(draw);
                            let leaf = bare.rsplit('/').next().unwrap_or(bare).to_ascii_lowercase();
                            let noisy = ["outline", "eye", "shadow", "vfx", "fx_", "alpha", "glass"]
                                .iter()
                                .any(|k| leaf.contains(k));
                            if !noisy && let Ok(b) = mat_pack.bytes(bare) {
                                return Some((bare.to_owned(), b));
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback: scan material pack bare paths under `/characters/`.
    let mut fallback: Option<String> = None;
    for path in mat_pack.paths() {
        let low = path.to_ascii_lowercase();
        if !low.contains("/characters/") {
            continue;
        }
        let leaf = low.rsplit('/').next().unwrap_or(&low);
        let noisy = ["outline", "eye", "hair", "shadow", "vfx", "fx_", "portrait", "ui_", "alpha", "glass"]
            .iter()
            .any(|k| leaf.contains(k));
        if fallback.is_none() && !noisy {
            fallback = Some(path.to_owned());
        }
        if !noisy
            && (leaf.starts_with("mi_") || leaf.contains("_mic"))
            && let Ok(b) = mat_pack.bytes(path)
        {
            return Some((path.to_owned(), b));
        }
    }
    let fb = fallback?;
    let bytes = mat_pack.bytes(&fb).ok()?;
    Some((fb, bytes))
}

fn find_donor_slate_material(
    store_dir: &Path,
    base_manifest: &mvs_store::Manifest,
    mat_pack: &Pack,
    donor_char: &str,
) -> Option<(String, Vec<u8>)> {
    // 1. Prefer the donor fighter's actual Character Select portrait material from `ui/menu`.
    if let Ok(ui_pack) = open_base_pack(store_dir, base_manifest, "ui") {
        let menu_path = exported(&ui_entry_path("menu"));
        if let Ok(bytes) = ui_pack.bytes(&menu_path)
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(mats) = v.get("materials").and_then(|m| m.as_object())
        {
            if let Some(portrait_key) = v
                .get("roster")
                .and_then(|r| r.as_array())
                .and_then(|arr| arr.iter().find(|e| e.get("fighter").and_then(|f| f.as_str()) == Some(donor_char)))
                .and_then(|e| e.get("portrait"))
                .and_then(|p| p.as_str())
                && let Some(draw_ref) = mats.get(portrait_key).and_then(|d| d.as_str())
            {
                let bare = strip_draw_ctx(draw_ref);
                if let Ok(b) = mat_pack.bytes(bare) {
                    return Some((bare.to_owned(), b));
                }
            }
            for draw_ref in mats.values().filter_map(|d| d.as_str()) {
                let low = draw_ref.to_ascii_lowercase();
                if low.contains("characterselectportraitmaterial") || low.contains("varianticonmaterial") {
                    let bare = strip_draw_ctx(draw_ref);
                    if let Ok(b) = mat_pack.bytes(bare) {
                        return Some((bare.to_owned(), b));
                    }
                }
            }
        }
    }

    // 2. Fallback: scan material pack bare paths for portrait materials.
    let mut fallback: Option<String> = None;
    for path in mat_pack.paths() {
        let low = path.to_ascii_lowercase();
        if (low.contains("characterselectportraitmaterial") || low.contains("varianticonmaterial"))
            && let Ok(b) = mat_pack.bytes(path)
        {
            return Some((path.to_owned(), b));
        }
        if fallback.is_none() && low.contains("portrait") {
            fallback = Some(path.to_owned());
        }
    }
    let fb = fallback?;
    let bytes = mat_pack.bytes(&fb).ok()?;
    Some((fb, bytes))
}

fn is_ui_material(mi: &UeMaterialInstance) -> bool {
    let low = mi.path.to_ascii_lowercase();
    let parent_low = mi.parent.as_deref().unwrap_or("").to_ascii_lowercase();
    low.contains("portrait")
        || low.contains("varianticon")
        || low.contains("thumbnail")
        || parent_low.contains("charportraits")
        || parent_low.contains("portrait")
}

fn parse_char_meta(props: &IndexMap<String, UeValue>) -> DecodedCharMeta {
    let display_name = props
        .get("DisplayName")
        .and_then(UeValue::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Relaunch Fighter")
        .to_owned();
    let slug = props.get("Slug").and_then(UeValue::as_str).unwrap_or("").to_owned();
    let class_tail = props
        .get("Class")
        .and_then(UeValue::as_str)
        .and_then(|s| s.rsplit("::").next())
        .unwrap_or("Bruiser")
        .to_owned();
    DecodedCharMeta {
        display_name,
        slug,
        class_tail,
        default_skin_path: props.get("DefaultSkin").and_then(UeValue::as_object_path),
        select_portrait_mat: props.get("CharacterSelectPortraitMaterial").and_then(UeValue::as_object_path),
        collections_portrait_mat: props.get("CollectionsPortraitMaterial").and_then(UeValue::as_object_path),
        reward_thumb: props.get("RewardThumbnail").and_then(UeValue::as_object_path),
    }
}

fn parse_skin_meta(object_path: &str, props: &IndexMap<String, UeValue>) -> DecodedSkinMeta {
    let asset_name = asset_short(object_path).to_owned();
    let slug = props
        .get("Slug")
        .and_then(UeValue::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| asset_name.to_ascii_lowercase());
    let display_name = props
        .get("DisplayName")
        .and_then(UeValue::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| asset_name.clone());

    let extract_mat_list = |v: Option<&UeValue>| -> Vec<String> {
        let mut out = Vec::new();
        let Some(arr) = v.and_then(UeValue::as_array) else { return out };
        for item in arr {
            if let Some(s) = item.as_struct() {
                let m = s
                    .get("LocalPlayerMaterialOverride")
                    .or_else(|| s.get("MenuMaterialOverride"))
                    .or_else(|| s.get("RedMaterialOverride"))
                    .or_else(|| s.get("BlueMaterialOverride"))
                    .and_then(UeValue::as_object_path);
                if let Some(p) = m {
                    out.push(p);
                }
            }
        }
        out
    };

    let materials = extract_mat_list(props.get("Materials"));
    let mut sub_meshes = IndexMap::new();
    if let Some(UeValue::Map(pairs)) = props.get("SubMeshes") {
        for (k, v) in pairs {
            let Some(key) = k.as_str() else { continue };
            let Some(st) = v.as_struct() else { continue };
            if let Some(mesh_path) = st.get("Mesh").and_then(UeValue::as_object_path) {
                let mats = extract_mat_list(st.get("Materials"));
                sub_meshes.insert(key.to_owned(), (mesh_path, mats));
            }
        }
    }

    DecodedSkinMeta {
        asset_name,
        object_path: object_path.to_owned(),
        slug,
        display_name,
        mesh_override: props.get("MeshOverride").and_then(UeValue::as_object_path),
        sub_meshes,
        materials,
        variant_icon_mat: props.get("VariantIconMaterial").and_then(UeValue::as_object_path),
        reward_thumb: props.get("RewardThumbnail").and_then(UeValue::as_object_path),
    }
}

fn is_visible_submesh(key: &str, mesh_path: &str, mesh_meta: &IndexMap<String, UeSkeletalMesh>) -> bool {
    let kl = key.to_ascii_lowercase();
    let pl = mesh_path.to_ascii_lowercase();
    if kl == "body"
        || kl.contains("bat")
        || kl.contains("core")
        || kl.contains("transform")
        || pl.contains("_b_skelmesh")
    {
        return false;
    }
    mesh_meta.get(mesh_path).is_some_and(|m| m.ref_skeleton.bones.len() > 100 && !m.lods.is_empty())
}

fn find_demon_form_mesh(mesh_meta: &IndexMap<String, UeSkeletalMesh>) -> Option<String> {
    mesh_meta
        .iter()
        .find(|(path, m)| {
            let low = path.to_ascii_lowercase();
            (low.contains("_b_skelmesh") || low.contains("bat_skelmesh") || low.contains("demon"))
                && m.ref_skeleton.bones.len() > 100
                && !m.lods.is_empty()
        })
        .map(|(p, _)| p.clone())
}

#[derive(Clone, Debug, Default)]
struct MoveSlot {
    is_air: bool,
    button: String,
    direction: String,
    combo_step: u8,
}

fn is_generic_combat_notify(cls: &str) -> bool {
    let low = cls.to_ascii_lowercase();
    if low.contains("shaggy")
        || low.contains("sandwich")
        || low.contains("rage")
        || low.contains("ultrainstinct")
        || low.contains("spawnactor")
        || low.contains("addbuff")
        || low.contains("removebuff")
        || low.contains("particle")
        || low.contains("vfx")
        || low.contains("camera")
        || low.starts_with("ak_")
    {
        return false;
    }
    low.contains("hitframe")
        || low.contains("branch")
        || low.contains("movecommand")
        || low.contains("charge")
        || low.contains("clearhit")
        || low.contains("rotation")
        || low.contains("movement")
        || low.contains("gravity")
        || low.contains("input")
        || low.contains("playmontagenotify")
        || low.contains("evade")
        || low.contains("invincib")
        || low.contains("cancel")
        || low.contains("friction")
        || low.contains("velocity")
        || low.contains("stop")
}

fn collect_branch_move_slots(cd: &CharData) -> IndexMap<String, MoveSlot> {
    let mut slots: IndexMap<String, MoveSlot> = IndexMap::new();
    for (bg_name, bg) in &cd.fighter.branch_groups {
        let bg_air = bg_name.to_ascii_lowercase().contains("air");
        let Some(branches) = &bg.branches else { continue };
        for br in branches {
            if br.attack.is_empty() {
                continue;
            }
            let cond_air = br.conditions.iter().flatten().any(|c| c.to_ascii_lowercase().contains("air"));
            let cond_gnd = br.conditions.iter().flatten().any(|c| c.to_ascii_lowercase().contains("ground"));
            let is_air = if cond_air && !cond_gnd {
                true
            } else if cond_gnd && !cond_air {
                false
            } else {
                bg_air || br.attack.to_ascii_lowercase().contains("air")
            };
            slots.entry(br.attack.clone()).or_insert_with(|| MoveSlot {
                is_air,
                button: br.button.clone(),
                direction: br.direction.clone(),
                combo_step: 1,
            });
        }
    }

    // Propagate combo follow-ups (step 2, step 3) from AnimNotify_BranchWindow_C notifies inside montages.
    for step in 2..=3u8 {
        let prev_attacks: Vec<(String, MoveSlot)> =
            slots.iter().filter(|(_, s)| s.combo_step == step - 1).map(|(k, v)| (k.clone(), v.clone())).collect();
        for (atk, prev_slot) in prev_attacks {
            let Some(mtg) = cd.fighter.montages.get(&atk) else { continue };
            for n in &mtg.notifies {
                let Some(arr) = n.p.get("Branches").and_then(|v| v.as_arr()) else { continue };
                for b in arr {
                    let Some(obj) = b.as_obj() else { continue };
                    let Some(next_atk) = obj.get("Attack").and_then(|v| v.as_str()) else { continue };
                    if next_atk.is_empty() || slots.contains_key(next_atk) {
                        continue;
                    }
                    let btn = obj.get("Button").and_then(|v| v.as_str()).unwrap_or(&prev_slot.button);
                    let dir = obj.get("Direction").and_then(|v| v.as_str()).unwrap_or(&prev_slot.direction);
                    slots.insert(
                        next_atk.to_owned(),
                        MoveSlot {
                            is_air: prev_slot.is_air,
                            button: btn.to_owned(),
                            direction: dir.to_owned(),
                            combo_step: step,
                        },
                    );
                }
            }
        }
    }
    slots
}

fn is_banned_dash_attack(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.contains("attack_dash") || low.contains("dash_attack")
}

fn pick_montage_for_slot<'a>(
    montages: &'a [DecodedMontage],
    mname: &str,
    slot: Option<&MoveSlot>,
) -> Option<&'a DecodedMontage> {
    if let Some(sl) = slot {
        let btn = sl.button.to_ascii_lowercase();
        let dir = sl.direction.to_ascii_lowercase();
        // Check `special` BEFORE `attack` because UE's enum is `EActionButton::AB_SpecialAttack`!
        let is_special = btn.contains("special");
        let is_attack = !is_special && (btn.contains("attack") || btn.contains("normal"));
        let is_evade = btn.contains("evade") || btn.contains("dodge");
        let is_taunt = btn.contains("taunt");
        let is_up = dir.contains("up");
        let is_down = dir.contains("down");
        let is_side = dir.contains("forward") || dir.contains("side") || dir.contains("back");
        let is_neutral = dir.contains("neutral") || dir.is_empty();

        let find_exact = |needles: &[&str]| -> Option<&'a DecodedMontage> {
            for needle in needles {
                if let Some(m) = montages.iter().find(|m| {
                    let low = m.asset_name.to_ascii_lowercase();
                    !is_banned_dash_attack(&low) && low.contains(needle)
                }) {
                    return Some(m);
                }
            }
            None
        };

        if is_special {
            let prefs: &[&str] = if sl.is_air {
                if is_up {
                    &["air_special_up", "special_air_up", "special_up"]
                } else if is_down {
                    &["air_special_down", "special_air_down", "special_down"]
                } else if is_side {
                    &["air_special_forward_intro", "air_special_forward", "special_forward"]
                } else {
                    &["air_neutral_special", "air_special_neutral", "special_forward_intro", "special"]
                }
            } else if is_up {
                &["attack_special_up_intro", "attack_special_up", "special_up"]
            } else if is_down {
                &["attack_special_down_intro", "attack_special_down", "special_down"]
            } else if is_side {
                &["attack_special_forward_montage", "attack_special_forward_intro", "special_forward"]
            } else {
                &["attack_special_forward_intro", "air_neutral_special", "special_neutral", "special"]
            };
            if let Some(m) = find_exact(prefs) {
                return Some(m);
            }
        } else if is_attack && !sl.is_air {
            if is_side || sl.combo_step >= 2 {
                let target = match sl.combo_step {
                    1 => find_exact(&["attack_combo1", "attack_combo_01", "attack_forward", "attack_side"]),
                    2 => find_exact(&["attack_combo_02", "attack_combo2", "attack_forward"]),
                    _ => find_exact(&["attack_combo_03", "attack_combo3", "attack_combo_02"]),
                };
                if target.is_some() {
                    return target;
                }
            }
            if is_neutral {
                if let Some(m) = find_exact(&["attack_neutral", "attack_combo1"]) {
                    return Some(m);
                }
            } else if is_up {
                if let Some(m) = find_exact(&["attack_up"]) {
                    return Some(m);
                }
            } else if is_down && let Some(m) = find_exact(&["attack_down"]) {
                return Some(m);
            }
        } else if is_attack && sl.is_air {
            if is_neutral {
                if let Some(m) = find_exact(&["attack_air_neutral"]) {
                    return Some(m);
                }
            } else if is_side {
                if let Some(m) = find_exact(&["attack_air_forward", "attack_air_side"]) {
                    return Some(m);
                }
            } else if is_up {
                if let Some(m) = find_exact(&["attack_air_up"]) {
                    return Some(m);
                }
            } else if is_down && let Some(m) = find_exact(&["attack_air_down"]) {
                return Some(m);
            }
        } else if is_evade {
            let pref = if sl.is_air {
                if is_down {
                    &["evade_air_down", "evade_air_df", "evade_air_n"][..]
                } else if is_side {
                    &["evade_air_f", "evade_air_n"][..]
                } else {
                    &["evade_air_n", "evade_air_f"][..]
                }
            } else if is_side {
                &["evade_ground_f", "evade_f", "evade_air_f"][..]
            } else {
                &["evade_ground_n", "evade_n", "evade_air_n"][..]
            };
            if let Some(m) = find_exact(pref) {
                return Some(m);
            }
        } else if is_taunt && let Some(m) = find_exact(&["taunt_guitar_montage", "taunt_default", "taunt"]) {
            return Some(m);
        }
    }
    pick_best_montage(montages, mname)
}

#[allow(clippy::too_many_arguments)]
fn patch_char_data(
    cd: &mut CharData,
    char_key: &str,
    default_body_mesh: &str,
    skins: &[DecodedSkinMeta],
    primary_skeleton: Option<&UeReferenceSkeleton>,
    mesh_meta: &IndexMap<String, UeSkeletalMesh>,
    anim_metas: &[ConvertedAnimMeta],
    decoded_montages: &[DecodedMontage],
) -> Vec<String> {
    cd.key = char_key.to_owned();
    // Use generic NO_HOOKS instead of Shaggy's custom hooks (no Shaggy rage/sandwich/kick overrides).
    cd.custom = Some(CustomCharMeta { base_hooks: None, base_render: None, source: Some("relaunch".into()) });

    // Rebuild skeleton metadata from the Relaunch character's own skeleton so donor virtual_bones,
    // sockets, and mismatched mirror maps never distort bone poses.
    cd.fighter.skeleton.sockets.clear();
    cd.fighter.skeleton.virtual_bones = None;
    cd.fighter.skeleton.flip = None;
    cd.fighter.skeleton.mirror_node = None;
    cd.fighter.skeleton.mirror.clear();
    if let Some(sk) = primary_skeleton {
        let bone_set: IndexSet<&str> = sk.bones.iter().map(String::as_str).collect();
        for b in &sk.bones {
            if let Some(r) = b.contains("_L_").then(|| b.replacen("_L_", "_R_", 1))
                && bone_set.contains(r.as_str())
            {
                cd.fighter.skeleton.mirror.insert(b.clone(), r.clone());
                cd.fighter.skeleton.mirror.insert(r, b.clone());
            }
        }
    }

    // Clear donor-specific AnimBP blend spaces / bone-modify nodes that target donor bone indices.
    cd.fighter.anim_nodes = None;
    cd.fighter.anim_set_blend = None;
    cd.fighter.fall_space = None;
    cd.fighter.wall_spaces = None;
    cd.fighter.seq_notifies = None;
    cd.def.anim.fall_space = None;
    cd.def.anim.wall_spaces = None;
    cd.def.anim.composites.clear();
    cd.def.seq_notifies.clear();

    let def_skin = &skins[0];
    let body_name = asset_short(default_body_mesh).to_owned();
    cd.fighter.skin.name = def_skin.asset_name.clone();
    cd.fighter.skin.mesh = body_name.clone();
    cd.fighter.skin.sub_meshes.clear();
    cd.fighter.skin.prop_meshes = None;
    cd.def.sub_meshes.clear();
    cd.def.sub_hidden.clear();

    // Remove donor's SkeletalMeshComponents that belonged to donor submeshes so they don't collide.
    cd.fighter.components.pawn.retain(|_, c| c.ty != "SkeletalMeshComponent");

    let register_submesh = |cd: &mut CharData, sub_key: &str, sub_path: &str, start_hidden: bool| {
        let short = asset_short(sub_path).to_owned();
        let tag_lc = sub_key.to_ascii_lowercase();
        cd.fighter.skin.sub_meshes.push(SubMesh {
            key: sub_key.to_owned(),
            mesh: short.clone(),
            path: Some(sub_path.to_owned()),
            tags: Vec::new(),
        });
        if !cd.def.sub_meshes.contains(&tag_lc) {
            cd.def.sub_meshes.push(tag_lc.clone());
        }
        if start_hidden && !cd.def.sub_hidden.contains(&tag_lc) {
            cd.def.sub_hidden.push(tag_lc);
        }
        // `mvs-view/src/skins.rs::filed` requires a SkeletalMeshComponent in `components.pawn` with `ComponentTags`
        // containing the submesh tag. Only add `"PrimaryMesh"` when it should be visible at spawn!
        let mut tags = vec![DataValue::Str(sub_key.to_owned())];
        if !start_hidden {
            tags.push(DataValue::Str("PrimaryMesh".into()));
        }
        let mut p = DataProps::new();
        p.insert("SkeletalMesh".into(), DataValue::Str(short));
        p.insert("ComponentTags".into(), DataValue::Arr(tags));
        cd.fighter.components.pawn.insert(
            format!("SubMesh_{sub_key}"),
            Component { ty: "SkeletalMeshComponent".into(), p: DataValue::Obj(p), socket: None },
        );
    };

    let mut guitar_sub_tag: Option<String> = None;
    for (sub_key, (sub_path, _)) in &def_skin.sub_meshes {
        if is_visible_submesh(sub_key, sub_path, mesh_meta) {
            let is_guitar =
                sub_key.to_ascii_lowercase().contains("guitar") || sub_path.to_ascii_lowercase().contains("bass");
            if is_guitar {
                guitar_sub_tag = Some(sub_key.to_ascii_lowercase());
            }
            // Start Guitar/Axe Bass hidden at idle (its rest-pose bone is at origin under her feet in UE5;
            // it's shown via notifies during guitar attacks, specials, and taunts).
            register_submesh(cd, sub_key, sub_path, is_guitar);
        }
    }

    // Register Demon/Bat transformation mesh (e.g. `C031_B_SkelMesh`) as a hidden submesh (NO PrimaryMesh!)
    // toggled during her Demon Form Specials.
    let demon_mesh = find_demon_form_mesh(mesh_meta);
    let has_demon_form = if let Some(ref demon_path) = demon_mesh {
        register_submesh(cd, "DemonForm", demon_path, true);
        true
    } else {
        false
    };

    // Register all converted meshes in paths.meshes so mvs-view resolves them cleanly.
    cd.fighter.paths.meshes.clear();
    for path in mesh_meta.keys() {
        cd.fighter.paths.meshes.insert(asset_short(path).to_owned(), path.clone());
    }
    cd.fighter.paths.meshes.insert(body_name, default_body_mesh.to_owned());

    let anim_len_by_name: IndexMap<&str, f64> = anim_metas.iter().map(|a| (a.asset_name.as_str(), a.length)).collect();

    // Remap every animation clip in paths.clips to the Relaunch character's best-matching converted MVA3 sequence
    // so her skeleton never samples the donor's animations.
    if !anim_metas.is_empty() {
        let fallback_idle = pick_best_anim(anim_metas, "standing_idle");
        for (clip_name, clip_path) in cd.fighter.paths.clips.iter_mut() {
            let best = pick_best_anim(anim_metas, clip_name);
            *clip_path = best.map_or_else(
                || fallback_idle.map_or_else(|| anim_metas[0].object_path.clone(), |a| a.object_path.clone()),
                |a| a.object_path.clone(),
            );
        }
        for a in anim_metas {
            cd.fighter.paths.clips.insert(a.asset_name.clone(), a.object_path.clone());
        }

        // Clear donor alternate AnimSets (e.g. Shaggy Rage AnimSet) so only our remapped AnimSet runs.
        cd.def.anim_sets = None;
        cd.fighter.anim_sets = None;

        // Explicitly bind `cd.def.anim` locomotion clips to exact Relaunch `Nav_*` and `HR_*` sequences!
        let find_anim = |needles: &[&str]| -> Option<String> {
            for needle in needles {
                if let Some(a) = anim_metas.iter().find(|a| {
                    let l = a.asset_name.to_ascii_lowercase();
                    !is_banned_dash_attack(&l) && l.ends_with(needle)
                }) {
                    return Some(a.asset_name.clone());
                }
            }
            for needle in needles {
                if let Some(a) = anim_metas.iter().find(|a| {
                    let l = a.asset_name.to_ascii_lowercase();
                    !is_banned_dash_attack(&l) && !l.contains("attack") && !l.contains("special") && l.contains(needle)
                }) {
                    return Some(a.asset_name.clone());
                }
            }
            None
        };
        let set_exact = |slot: &mut Option<String>, needles: &[&str]| {
            if let Some(n) = find_anim(needles) {
                *slot = Some(n);
            }
        };
        set_exact(&mut cd.def.anim.idle, &["_nav_idle", "nav_idle"]);
        set_exact(&mut cd.def.anim.alt_enter, &["_nav_idlealt_enter"]);
        set_exact(&mut cd.def.anim.alt_loop, &["_nav_idlealt"]);
        set_exact(&mut cd.def.anim.idle_land, &["_nav_idle_land", "_land"]);
        set_exact(&mut cd.def.anim.crouch, &["_nav_crouch_idle", "crouch_idle"]);
        set_exact(&mut cd.def.anim.crouch_in, &["_nav_crouch_in", "crouch_in"]);
        set_exact(&mut cd.def.anim.crouch_out, &["_nav_crouch_out", "crouch_out"]);
        set_exact(&mut cd.def.anim.crouch_land, &["_nav_crouch_idle", "crouch_idle"]);
        set_exact(&mut cd.def.anim.run, &["_nav_run", "nav_run"]);
        set_exact(&mut cd.def.anim.run_stop, &["_nav_run_stop", "run_stop"]);
        set_exact(&mut cd.def.anim.run_land, &["_nav_run_land", "_nav_idle_land"]);
        set_exact(&mut cd.def.anim.jump1, &["_nav_jump", "nav_jump"]);
        set_exact(&mut cd.def.anim.jump2, &["_nav_doublejump", "_nav_jump"]);
        set_exact(&mut cd.def.anim.fall, &["_nav_fall", "nav_fall"]);
        set_exact(&mut cd.def.anim.fast_fall, &["_nav_fastfall", "_nav_fall"]);
        set_exact(&mut cd.def.anim.wall_enter, &["_nav_wall_enter"]);
        set_exact(&mut cd.def.anim.wall_idle, &["_nav_wall_idle"]);
        set_exact(&mut cd.def.anim.hr_front, &["_hr_01"]);
        set_exact(&mut cd.def.anim.hr_back, &["_hr_02", "_hr_01"]);
        set_exact(&mut cd.def.anim.fly_back, &["_hr_flybackb"]);
        set_exact(&mut cd.def.anim.fly_forward, &["_hr_flybackf"]);
        set_exact(&mut cd.def.anim.fly_back_intro, &["_hr_flybackb_enter"]);
        set_exact(&mut cd.def.anim.fly_forward_intro, &["_hr_flybackf_enter"]);
        set_exact(&mut cd.def.anim.wall_bounce_back, &["_hr_bounceb"]);
        set_exact(&mut cd.def.anim.wall_bounce_front, &["_hr_bouncef"]);
        set_exact(&mut cd.def.anim.floor_bounce_back, &["_hr_bounceb"]);
        set_exact(&mut cd.def.anim.floor_bounce_front, &["_hr_bouncef"]);
        set_exact(&mut cd.def.anim.recover, &["_hr_hardland"]);
        cd.def.anim.hr_n =
            vec![find_anim(&["_hr_01"]), find_anim(&["_hr_02"]), find_anim(&["_hr_03"]), find_anim(&["_hr_04"])];
        cd.def.anim.looping.clear();
    }

    // Grab a clean donor `AnimNotify_Hitframe_C` template so specials that replaced non-damaging donor moves
    // (like Shaggy's RageBuilder / Sandwich equip) still have active hitboxes that deal damage and knockback!
    let hitframe_template: Option<Notify> = cd
        .fighter
        .montages
        .values()
        .flat_map(|m| m.notifies.iter())
        .find(|n| n.cls == "AnimNotify_Hitframe_C")
        .cloned();

    // Bind `cd.def.nav` navigation montages (`dash`, `dash_turn`, `fwd_evade`, `spot_dodge`, `wall_jump`, `evades`)
    // directly to Marceline's exact `C031_Nav_*` / `C031_Evade_*` clips so walking/dashing NEVER plays Down Air!
    cd.def.nav_sets.clear();
    let mut nav_montage_clips: IndexMap<String, String> = IndexMap::new();
    let pick_nav_clip = |needles: &[&str]| -> Option<String> {
        for needle in needles {
            if let Some(a) = anim_metas.iter().find(|a| a.asset_name.to_ascii_lowercase().ends_with(needle)) {
                return Some(a.asset_name.clone());
            }
        }
        None
    };
    if let Some(m) = cd.def.nav.dash.clone()
        && let Some(c) = pick_nav_clip(&["_nav_run_start", "_nav_run"])
    {
        nav_montage_clips.insert(m, c);
    }
    if let Some(m) = cd.def.nav.dash_turn.clone()
        && let Some(c) = pick_nav_clip(&["_nav_run_turn", "_nav_run"])
    {
        nav_montage_clips.insert(m, c);
    }
    if let Some(m) = cd.def.nav.fwd_evade.clone()
        && let Some(c) = pick_nav_clip(&["_evade_f", "_evade_air_f"])
    {
        nav_montage_clips.insert(m, c);
    }
    if let Some(m) = cd.def.nav.spot_dodge.clone()
        && let Some(c) = pick_nav_clip(&["_evade_n", "_evade_air_n"])
    {
        nav_montage_clips.insert(m, c);
    }
    if let Some(m) = cd.def.nav.wall_jump.clone()
        && let Some(c) = pick_nav_clip(&["_nav_wall_jump", "_nav_jump"])
    {
        nav_montage_clips.insert(m, c);
    }
    if let Some(evades) = &cd.def.nav.evades {
        for ev in evades {
            if ev.attack_montage.is_empty() || nav_montage_clips.contains_key(&ev.attack_montage) {
                continue;
            }
            let ml = ev.attack_montage.to_ascii_lowercase();
            let clip = if ml.contains("air") {
                if ml.contains("down") {
                    pick_nav_clip(&["_evade_air_down", "_evade_air_df", "_evade_air_n"])
                } else if ml.contains("up") {
                    pick_nav_clip(&["_evade_air_up", "_evade_air_uf", "_evade_air_n"])
                } else if ml.contains("f") || ml.contains("side") {
                    pick_nav_clip(&["_evade_air_f", "_evade_air_n"])
                } else {
                    pick_nav_clip(&["_evade_air_n", "_evade_air_f"])
                }
            } else if ml.contains("f") || ml.contains("side") {
                pick_nav_clip(&["_evade_f", "_evade_n"])
            } else {
                pick_nav_clip(&["_evade_n", "_evade_f"])
            };
            if let Some(c) = clip {
                nav_montage_clips.insert(ev.attack_montage.clone(), c);
            }
        }
    }

    // Discover exact (Ground/Air, Button, Direction, ComboStep) for every donor montage from branch_groups,
    // re-bind to Marceline's real UE5 AnimMontage, strip Shaggy-specific notifies, and alias cd.boxes.anims
    // so mvs-sim's hitbox & hurtbox lookups succeed on every frame!
    let move_slots = collect_branch_move_slots(cd);
    let mut binding_log = Vec::new();
    let fallback_box_anim = cd.boxes.anims.values().next().cloned();
    let mut new_box_anims: Vec<(String, mvs_data::boxes::BoxAnim)> = Vec::new();

    if !decoded_montages.is_empty() {
        let valid_clips: IndexSet<&str> = anim_metas.iter().map(|a| a.asset_name.as_str()).collect();
        for (mname, mtg) in cd.fighter.montages.iter_mut() {
            // 1. Handle navigation montages (`dash`, `dash_turn`, `evades`, `wall_jump`) directly with exact Nav/Evade clips!
            if let Some(nav_clip) = nav_montage_clips.get(mname) {
                let clip_len = anim_len_by_name.get(nav_clip.as_str()).copied().unwrap_or(0.35).max(0.1);
                let seg = Segment {
                    anim: nav_clip.clone(),
                    anim_type: "AnimSequence".into(),
                    start: 0.0,
                    a0: 0.0,
                    a1: clip_len,
                    rate: 1.0,
                    loops: 1.0,
                };
                if let Some(slot) = mtg.slots.first_mut() {
                    slot.segments = vec![seg];
                } else {
                    mtg.slots.push(Slot {
                        slot: "DefaultSlot".into(),
                        segments: vec![seg],
                        empty_segments: None,
                        additive: None,
                    });
                }
                mtg.notifies
                    .retain(|n| is_generic_combat_notify(&n.cls) && !n.cls.to_ascii_lowercase().contains("hitframe"));
                continue;
            }

            let slot_info = move_slots.get(mname);
            let Some(src) = pick_montage_for_slot(decoded_montages, mname, slot_info) else { continue };
            let usable_segs: Vec<Segment> =
                src.segments.iter().filter(|s| valid_clips.contains(s.anim.as_str())).cloned().collect();
            if usable_segs.is_empty() {
                continue;
            }
            let old_clip = mtg.slots.first().and_then(|s| s.segments.first()).map(|s| s.anim.clone());
            let old_box =
                old_clip.as_deref().and_then(|c| cd.boxes.anims.get(c)).or(fallback_box_anim.as_ref()).cloned();

            let old_len = mtg.length.max(0.05);
            let new_len = src.length.max(0.1);
            let scale = new_len / old_len;
            mtg.length = new_len;
            mtg.rate_scale = src.rate_scale;

            for seg in &usable_segs {
                if let Some(mut ba) = old_box.clone() {
                    ba.length = anim_len_by_name.get(seg.anim.as_str()).copied().unwrap_or(new_len).max(0.1);
                    new_box_anims.push((seg.anim.clone(), ba));
                }
            }

            if let Some(slot) = mtg.slots.first_mut() {
                slot.segments = usable_segs;
            } else {
                mtg.slots.push(Slot {
                    slot: "DefaultSlot".into(),
                    segments: usable_segs,
                    empty_segments: None,
                    additive: None,
                });
            }
            if mtg.sections.is_empty() && !src.sections.is_empty() {
                mtg.sections.clone_from(&src.sections);
            } else {
                for sec in &mut mtg.sections {
                    sec.t = (sec.t * scale).min((new_len - 0.01).max(0.0));
                }
            }

            // Strip donor-specific notifies (Shaggy sandwich/rage/VFX/audio) while keeping generic combat notifies.
            mtg.notifies.retain(|n| is_generic_combat_notify(&n.cls));
            for n in &mut mtg.notifies {
                n.t = (n.t * scale).min((new_len - 0.01).max(0.0));
                if n.dur > 0.0 {
                    n.dur = (n.dur * scale).min((new_len - n.t).max(0.01));
                }
            }

            let is_special_slot = slot_info.is_some_and(|sl| sl.button.to_ascii_lowercase().contains("special"));
            let is_attack_slot =
                slot_info.is_some_and(|sl| sl.button.to_ascii_lowercase().contains("attack") || is_special_slot);

            // Guarantee every attack/special has an active hitframe (e.g. replaces Shaggy's non-damaging RageBuilder/RockEquip).
            if is_attack_slot
                && !mtg.notifies.iter().any(|n| n.cls.to_ascii_lowercase().contains("hitframe"))
                && let Some(mut hf) = hitframe_template.clone()
            {
                hf.t = (new_len * 0.22).min((new_len - 0.05).max(0.0));
                hf.dur = (new_len * 0.35).clamp(0.08, (new_len - hf.t).max(0.05));
                mtg.notifies.push(hf);
            }

            // Transform into Demon/Bat Form (`C031_B_SkelMesh`) during her Demon Form Specials!
            let src_low = src.asset_name.to_ascii_lowercase();
            let wants_demon = has_demon_form
                && is_special_slot
                && (src_low.contains("special_down")
                    || src_low.contains("special_up")
                    || src_low.contains("air_special_forward")
                    || src_low.contains("air_neutral_special"));
            if wants_demon {
                let t0 = (new_len * 0.08).min((new_len - 0.1).max(0.0));
                let dur = (new_len * 0.80).clamp(0.15, (new_len - t0).max(0.05));
                let always_dur = (dur - 0.03).max(0.05);
                // Show DemonForm on begin and ALWAYS re-hide on end OR blend-out/cancel!
                let mut sub_p = DataProps::new();
                sub_p.insert("SubmeshTag".into(), DataValue::Str("demonform".into()));
                sub_p.insert("Visible".into(), DataValue::Bool(true));
                sub_p.insert("ReverseAtNotifyEnd".into(), DataValue::Bool(true));
                sub_p.insert("ReverseWhenAnimBlendsOut".into(), DataValue::Bool(true));
                sub_p.insert("key".into(), DataValue::Str(format!("demon_{mname}")));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_SetSubmeshVisibility_C".into(),
                    inst: None,
                    t: t0,
                    dur,
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 9,
                    p: sub_p,
                    seq: None,
                    slot: None,
                });
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_AddInvisibility_C".into(),
                    inst: None,
                    t: t0,
                    dur: always_dur,
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 9,
                    p: DataProps::new(),
                    seq: None,
                    slot: None,
                });
                let mut vis_p = DataProps::new();
                vis_p.insert("SubMesh".into(), DataValue::Str("demonform".into()));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_SetSubmeshAlwaysVisible_C".into(),
                    inst: None,
                    t: t0,
                    dur: always_dur,
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 9,
                    p: vis_p,
                    seq: None,
                    slot: None,
                });
            } else if let Some(ref g_tag) = guitar_sub_tag
                && (is_attack_slot || src_low.contains("guitar") || src_low.contains("musical"))
            {
                let mut gp = DataProps::new();
                gp.insert("SubmeshTag".into(), DataValue::Str(g_tag.clone()));
                gp.insert("Visible".into(), DataValue::Bool(true));
                gp.insert("ReverseAtNotifyEnd".into(), DataValue::Bool(true));
                gp.insert("ReverseWhenAnimBlendsOut".into(), DataValue::Bool(true));
                gp.insert("key".into(), DataValue::Str(format!("guitar_{mname}")));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_SetSubmeshVisibility_C".into(),
                    inst: None,
                    t: 0.0,
                    dur: (new_len - 0.02).max(0.1),
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 8,
                    p: gp,
                    seq: None,
                    slot: None,
                });
            }

            if let Some(sl) = slot_info {
                let hits = mtg.notifies.iter().filter(|n| n.cls.to_ascii_lowercase().contains("hitframe")).count();
                binding_log.push(format!(
                    "[{}/{}/{}/#{}] {} -> {} (len={:.2}s, hitframes={hits}{})",
                    if sl.is_air { "Air" } else { "Gnd" },
                    sl.button,
                    sl.direction,
                    sl.combo_step,
                    mname,
                    src.asset_name,
                    new_len,
                    if wants_demon { ", DEMON" } else { "" }
                ));
            }
        }
    }

    for (clip, ba) in new_box_anims {
        cd.boxes.anims.entry(clip).or_insert(ba);
    }
    if let Some(fb) = fallback_box_anim {
        for a in anim_metas {
            cd.boxes.anims.entry(a.asset_name.clone()).or_insert_with(|| {
                let mut ba = fb.clone();
                ba.length = a.length.max(0.1);
                ba
            });
        }
    }

    // Build FighterData.skins from decoded Relaunch skins.
    let mut skin_looks = IndexMap::new();
    for sk in skins {
        skin_looks.insert(
            sk.asset_name.clone(),
            SkinLook {
                name: sk.asset_name.clone(),
                slug: sk.slug.clone(),
                intro_montage: None,
                victory_montage: None,
                defeat_montage: None,
                montages: None,
                preview_idle: None,
                homescreen_idle: None,
                scale: None,
                character_scale: None,
                lighting: None,
                audio: SkinLookAudio {
                    audio_name: char_key.to_owned(),
                    vo_table: String::new(),
                    override_events: Vec::new(),
                },
            },
        );
    }
    cd.fighter.skins = Some(skin_looks);
    binding_log
}

fn build_fighter_entry(
    char_key: &str,
    skins: &[DecodedSkinMeta],
    primary_body_mesh_for: &dyn Fn(&DecodedSkinMeta) -> Option<String>,
    mesh_meta: &IndexMap<String, UeSkeletalMesh>,
    skin_mat_paths: &IndexSet<String>,
) -> Result<Vec<u8>, String> {
    let mut looks: IndexMap<String, LookMeshes> = IndexMap::new();
    let mut skin_slots: IndexMap<String, IndexMap<String, SkinMesh>> = IndexMap::new();
    let fallback_skin_draw = skin_mat_paths
        .iter()
        .find(|p| {
            let l = p.to_ascii_lowercase();
            !l.contains("invisible") && !l.contains("outline") && !l.contains("shadow") && !l.contains("vfx")
        })
        .or_else(|| skin_mat_paths.first())
        .map(|p| format!("{p}?ctx=skin"));

    let make_skin_mesh = |mesh_path: &str, overrides: &[String]| -> SkinMesh {
        let slot_count = mesh_meta.get(mesh_path).map_or(1, |m| m.materials.len().max(1));
        let mut slots_vec: Vec<Option<String>> = Vec::with_capacity(slot_count);
        for si in 0..slot_count {
            let slot0_fallback = slots_vec.first().and_then(|s| s.clone());
            let candidate = overrides
                .get(si)
                .cloned()
                .or_else(|| {
                    mesh_meta.get(mesh_path).and_then(|m| m.materials.get(si)).and_then(|sm| sm.material.clone())
                })
                .filter(|p| skin_mat_paths.contains(p))
                .map(|p| format!("{p}?ctx=skin"))
                .or(slot0_fallback)
                .or_else(|| fallback_skin_draw.clone());
            slots_vec.push(candidate);
        }
        SkinMesh {
            skinned: vec![true; slot_count],
            red: slots_vec.clone(),
            blue: slots_vec.clone(),
            local: slots_vec.clone(),
            menu: slots_vec,
            white_vertex_color: Some(true),
        }
    };

    for sk in skins {
        let Some(body_path) = primary_body_mesh_for(sk) else { continue };
        let body_name = asset_short(&body_path).to_owned();
        let mut look_subs = Vec::new();
        let mut per_mesh = IndexMap::new();

        let body_overrides = sk
            .sub_meshes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("body"))
            .map(|(_, (_, mats))| mats.as_slice())
            .filter(|m| !m.is_empty())
            .unwrap_or(&sk.materials);
        per_mesh.insert(String::new(), make_skin_mesh(&body_path, body_overrides));

        for (sub_key, (sub_path, sub_mats)) in &sk.sub_meshes {
            if is_visible_submesh(sub_key, sub_path, mesh_meta) {
                look_subs.push(SubMesh {
                    key: sub_key.clone(),
                    mesh: asset_short(sub_path).to_owned(),
                    path: Some(sub_path.clone()),
                    tags: Vec::new(),
                });
                per_mesh.insert(sub_key.clone(), make_skin_mesh(sub_path, sub_mats));
            }
        }
        if let Some(demon_path) = find_demon_form_mesh(mesh_meta) {
            look_subs.push(SubMesh {
                key: "DemonForm".into(),
                mesh: asset_short(&demon_path).to_owned(),
                path: Some(demon_path.clone()),
                tags: Vec::new(),
            });
            per_mesh.insert("DemonForm".into(), make_skin_mesh(&demon_path, &[]));
        }

        looks.insert(
            sk.asset_name.clone(),
            LookMeshes { mesh: body_name, mesh_path: body_path, sub_meshes: look_subs, prop_meshes: None },
        );
        skin_slots.insert(sk.asset_name.clone(), per_mesh);
    }

    let entry = serde_json::json!({
        "key": char_key,
        "bindVersion": FIGHTER_BIND_VERSION,
        "objectVersion": OBJECT_KIND_VERSION,
        "textVersion": TEXT_KIND_VERSION,
        "culture": GAME_CULTURE,
        "looks": looks,
        "skinSlots": skin_slots,
    });
    serde_json::to_vec(&entry).map_err(|e| format!("serialize fighter entry: {e}"))
}

fn build_menuscene_entries(
    store_dir: &Path,
    base_manifest: &mvs_store::Manifest,
    char_key: &str,
    donor_char: &str,
    skins: &[DecodedSkinMeta],
    anim_metas: &[ConvertedAnimMeta],
) -> Result<IndexMap<String, Vec<u8>>, String> {
    let mut out = IndexMap::new();
    let Ok(pack) = open_base_pack(store_dir, base_manifest, "menuscene") else {
        return Ok(out);
    };
    let dir = menuscene_dir();

    let idle_anim = pick_best_anim(anim_metas, "characterselect")
        .or_else(|| pick_best_anim(anim_metas, "idle"))
        .or_else(|| anim_metas.first());
    let victory_anim = pick_best_anim(anim_metas, "victory").or(idle_anim);
    let defeat_anim = pick_best_anim(anim_metas, "defeat").or(idle_anim);

    let make_montage = |name: &str, anim: Option<&ConvertedAnimMeta>| -> Option<SceneMontage> {
        let a = anim?;
        Some(SceneMontage {
            slot: Some("DefaultSlot".into()),
            blend_in: Some(0.15),
            blend_out: Some(0.15),
            notifies: None,
            name: name.to_owned(),
            segments: vec![MontageSegment {
                clip: a.asset_name.clone(),
                start: 0.0,
                from: 0.0,
                to: a.length,
                rate: 1.0,
            }],
            sections: vec![MontageSection { name: "Default".into(), next: "Default".into(), start: 0.0 }],
            length: a.length,
        })
    };

    // 1. Clone donor Preview/<donor>/Default.Default -> Preview/<char_key>/Default.Default (+ each skin).
    let donor_prev_path = format!("{dir}{}", preview_suffix(donor_char, ""));
    if let Ok(donor_bytes) = pack.bytes(&donor_prev_path)
        && let Ok(donor_entry) = read_menuscene_entry(&donor_bytes, "donor preview")
    {
        for (si, sk) in skins.iter().enumerate() {
            let mut e = donor_entry.clone();
            let suffix = if si == 0 { preview_suffix(char_key, "") } else { preview_suffix(char_key, &sk.asset_name) };
            let prev_name = if si == 0 {
                format!("Preview/{char_key}/Default")
            } else {
                format!("Preview/{char_key}/{}", sk.asset_name)
            };
            e.name = prev_name;
            e.bind_version = MENUSCENE_BIND_VERSION;
            if let SceneData::Preview(ref mut p) = e.data {
                p.skin = sk.asset_name.clone();
                p.preview_idle = make_montage("PreviewIdle", idle_anim);
                p.homescreen_idle = make_montage("HomescreenIdle", idle_anim);
            }
            let bytes = json_bin(mvs_material::menuscene::MAGIC, &e, &[] as &[&[u8]], &[])
                .map_err(|err| format!("encode preview {suffix}: {err}"))?;
            out.insert(format!("{dir}{suffix}"), bytes);
            if si == 0 {
                // Also write named default skin preview so selecting S00 explicitly hits it too.
                let mut e2 = e;
                e2.name = format!("Preview/{char_key}/{}", sk.asset_name);
                let bytes2 = json_bin(mvs_material::menuscene::MAGIC, &e2, &[] as &[&[u8]], &[])
                    .map_err(|err| format!("encode preview {}: {err}", sk.asset_name))?;
                out.insert(format!("{dir}{}", preview_suffix(char_key, &sk.asset_name)), bytes2);
            }
        }
    }

    // 2. Clone Podium and insert char_key into PodiumScene.fighters.
    let podium_path = format!("{dir}{}", level_suffix(mvs_material::menuscene::LevelName::Podium));
    if let Ok(podium_bytes) = pack.bytes(&podium_path)
        && let Ok(mut entry) = read_menuscene_entry(&podium_bytes, "podium")
        && let SceneData::Podium(ref mut podium) = entry.data
        && let Some(donor_pf) = podium.fighters.get(donor_char).cloned()
    {
        let mut pf = donor_pf.default.clone();
        pf.skin = skins[0].asset_name.clone();
        if let Some(m) = make_montage("Victory", victory_anim) {
            pf.victory = m;
        }
        if let Some(m) = make_montage("Defeat", defeat_anim) {
            pf.defeat = m;
        }
        let mut extra_skins = IndexMap::new();
        for sk in skins.iter().skip(1) {
            let mut s_pf = pf.clone();
            s_pf.skin = sk.asset_name.clone();
            extra_skins.insert(sk.asset_name.clone(), s_pf);
        }
        podium.fighters.insert(
            char_key.to_owned(),
            PodiumFighterSkins {
                default: PodiumFighter { ..pf },
                skins: (!extra_skins.is_empty()).then_some(extra_skins),
            },
        );
        let bytes = json_bin(mvs_material::menuscene::MAGIC, &entry, &[] as &[&[u8]], &[])
            .map_err(|err| format!("encode podium: {err}"))?;
        out.insert(podium_path, bytes);
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn build_ui_entries(
    store_dir: &Path,
    base_manifest: &mvs_store::Manifest,
    char_key: &str,
    donor_char: &str,
    cmeta: &DecodedCharMeta,
    skins: &[DecodedSkinMeta],
    slate_mat_paths: &IndexSet<String>,
    textures: &IndexMap<String, Vec<u8>>,
    texture_infos: &IndexMap<String, TextureInfo>,
) -> Result<IndexMap<String, Vec<u8>>, String> {
    let mut out = IndexMap::new();
    let Ok(ui_pack) = open_base_pack(store_dir, base_manifest, "ui") else {
        return Ok(out);
    };

    let def_skin = &skins[0];
    let portrait_mat_path = cmeta
        .select_portrait_mat
        .clone()
        .or_else(|| def_skin.variant_icon_mat.clone())
        .filter(|p| slate_mat_paths.contains(p));
    let collections_mat_path = cmeta
        .collections_portrait_mat
        .clone()
        .or_else(|| portrait_mat_path.clone())
        .filter(|p| slate_mat_paths.contains(p));
    let portrait_tex_path =
        cmeta.reward_thumb.clone().or_else(|| def_skin.reward_thumb.clone()).filter(|p| textures.contains_key(p));

    // Patch menu bundle (fields `fighters`, `roster`, `cosmetics`, `materials`, `textures` are top-level).
    let menu_path = exported(&ui_entry_path("menu"));
    if let Ok(menu_bytes) = ui_pack.bytes(&menu_path)
        && let Ok(mut root) = serde_json::from_slice::<serde_json::Value>(&menu_bytes)
    {
        // Register character's slate materials (as `?ctx=slate` DrawRefs) and portrait textures in the bundle.
        let reg_mat = |root: &mut serde_json::Value, obj_path: &str| -> String {
            let key = asset_short(obj_path).to_owned();
            if let Some(m) = root.get_mut("materials").and_then(|v| v.as_object_mut()) {
                m.insert(key.clone(), serde_json::Value::String(format!("{obj_path}?ctx=slate")));
            }
            key
        };
        let reg_tex = |root: &mut serde_json::Value, obj_path: &str| -> String {
            let key = asset_short(obj_path).to_owned();
            if let Some(t) = root.get_mut("textures").and_then(|v| v.as_object_mut()) {
                let (w, h) =
                    texture_infos.get(&obj_path.to_ascii_lowercase()).map_or((512, 512), |i| (i.width, i.height));
                t.insert(
                    key.clone(),
                    serde_json::json!({
                        "path": obj_path,
                        "srgb": true,
                        "ax": "TA_Clamp",
                        "ay": "TA_Clamp",
                        "filter": "bilinear",
                        "w": w,
                        "h": h,
                        "mips": 1,
                    }),
                );
            }
            key
        };

        let mut portrait_key = portrait_mat_path.as_deref().map(|p| reg_mat(&mut root, p));
        let collections_key = collections_mat_path.as_deref().map(|p| reg_mat(&mut root, p));
        let thumb_key = portrait_tex_path.as_deref().map(|p| reg_tex(&mut root, p));

        // Fallback to donor portrait key if no slate portrait material was re-parented.
        let donor_portrait = root
            .get("roster")
            .and_then(|r| r.as_array())
            .and_then(|arr| arr.iter().find(|e| e.get("fighter").and_then(|f| f.as_str()) == Some(donor_char)))
            .and_then(|e| e.get("portrait"))
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .to_owned();
        if portrait_key.is_none() && !donor_portrait.is_empty() {
            portrait_key = Some(donor_portrait);
        }
        let portrait_name = portrait_key.clone().unwrap_or_default();

        // Build SkinInfo entries.
        let mut skin_infos = Vec::new();
        for (si, sk) in skins.iter().enumerate() {
            let icon_k = sk
                .variant_icon_mat
                .as_deref()
                .filter(|p| slate_mat_paths.contains(*p))
                .map(|p| reg_mat(&mut root, p))
                .unwrap_or_else(|| portrait_name.clone());
            let sk_thumb = sk
                .reward_thumb
                .as_deref()
                .filter(|p| textures.contains_key(*p))
                .map(|p| reg_tex(&mut root, p))
                .or_else(|| thumb_key.clone());
            skin_infos.push(serde_json::json!({
                "name": sk.asset_name,
                "path": sk.object_path,
                "slug": sk.slug,
                "displayName": sk.display_name,
                "icon": icon_k,
                "rarity": "None",
                "isDefault": si == 0,
                "thumb": sk_thumb,
            }));
        }

        // 1. Add to top-level `fighters[char_key]`
        if let Some(fighters) = root.get_mut("fighters").and_then(|v| v.as_object_mut()) {
            let mut f_entry = fighters.get(donor_char).cloned().unwrap_or_else(|| serde_json::json!({}));
            if let Some(obj) = f_entry.as_object_mut() {
                obj.insert("slug".into(), serde_json::json!(cmeta.slug));
                obj.insert("displayName".into(), serde_json::json!(cmeta.display_name));
                obj.insert(
                    "skin".into(),
                    serde_json::json!({
                        "name": def_skin.asset_name,
                        "slug": def_skin.slug,
                        "displayName": def_skin.display_name,
                        "icon": portrait_name,
                    }),
                );
                obj.insert("skins".into(), serde_json::Value::Array(skin_infos));
                if let Some(ck) = &collections_key {
                    obj.insert("collectionsPortrait".into(), serde_json::json!(ck));
                }
                obj.insert("bio".into(), serde_json::json!(""));
            }
            fighters.insert(char_key.to_owned(), f_entry);
        }

        // 2. Append to top-level `roster` (Character Select grid!)
        if let Some(roster) = root.get_mut("roster").and_then(|v| v.as_array_mut()) {
            roster.retain(|e| e.get("fighter").and_then(|f| f.as_str()) != Some(char_key));
            let mut tile = roster
                .iter()
                .find(|e| e.get("fighter").and_then(|f| f.as_str()) == Some(donor_char))
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            if let Some(obj) = tile.as_object_mut() {
                obj.insert("slug".into(), serde_json::json!(cmeta.slug));
                obj.insert("displayName".into(), serde_json::json!(cmeta.display_name));
                obj.insert("portrait".into(), serde_json::json!(portrait_name));
                obj.insert("class".into(), serde_json::json!(cmeta.class_tail));
                obj.insert("fighter".into(), serde_json::json!(char_key));
                obj.insert("experimental".into(), serde_json::json!(true));
                if let Some(ck) = &collections_key {
                    obj.insert("collectionsPortrait".into(), serde_json::json!(ck));
                }
            }
            roster.push(tile);
        }

        // 3. Register in top-level `cosmetics.characters`
        if let Some(cos) = root.get_mut("cosmetics").and_then(|v| v.as_object_mut())
            && let Some(chars) = cos.get_mut("characters").and_then(|v| v.as_object_mut())
        {
            let slug_key = if cmeta.slug.is_empty() { format!("character_{char_key}") } else { cmeta.slug.clone() };
            chars.insert(
                slug_key,
                serde_json::json!({
                    "key": char_key,
                    "fighter": char_key,
                    "taunts": [],
                    "default_taunt": { "slug": "", "path": "" },
                }),
            );
        }
        out.insert(menu_path, serde_json::to_vec(&root).map_err(|e| format!("encode menu ui: {e}"))?);
    }

    // Patch hud bundle (in-match HUD portrait).
    let hud_path = exported(&ui_entry_path("hud"));
    if let Ok(hud_bytes) = ui_pack.bytes(&hud_path)
        && let Ok(mut root) = serde_json::from_slice::<serde_json::Value>(&hud_bytes)
    {
        let portrait_key = if let Some(mp) = portrait_mat_path.as_deref() {
            let k = asset_short(mp).to_owned();
            if let Some(m) = root.get_mut("materials").and_then(|v| v.as_object_mut()) {
                m.insert(k.clone(), serde_json::Value::String(format!("{mp}?ctx=slate")));
            }
            Some(k)
        } else {
            root.get("portraits").and_then(|p| p.get(donor_char)).and_then(|v| v.as_str()).map(str::to_owned)
        };
        if let Some(pk) = portrait_key
            && let Some(portraits) = root.get_mut("portraits").and_then(|v| v.as_object_mut())
        {
            portraits.insert(char_key.to_owned(), serde_json::Value::String(pk));
        }
        out.insert(hud_path, serde_json::to_vec(&root).map_err(|e| format!("encode hud ui: {e}"))?);
    }

    Ok(out)
}

fn ue_f64(v: Option<&UeValue>, default: f64) -> f64 {
    match v {
        Some(UeValue::Float(x)) if x.is_finite() => f64::from(*x),
        Some(UeValue::Double(x)) if x.is_finite() => *x,
        Some(UeValue::Int(x)) => *x as f64,
        Some(UeValue::UInt(x)) => *x as f64,
        _ => default,
    }
}

fn parse_ue_montage(object_path: &str, props: &IndexMap<String, UeValue>) -> Option<DecodedMontage> {
    let asset_name = asset_short(object_path).to_owned();
    let rate_scale = ue_f64(props.get("RateScale"), 1.0).max(0.05);
    let mut segments = Vec::new();
    let mut max_end = 0.0_f64;

    if let Some(tracks) = props.get("SlotAnimTracks").and_then(UeValue::as_array)
        && let Some(first_track) = tracks.first().and_then(UeValue::as_struct)
        && let Some(anim_track) = first_track.get("AnimTrack").and_then(UeValue::as_struct)
        && let Some(segs) = anim_track.get("AnimSegments").and_then(UeValue::as_array)
    {
        for seg in segs.iter().filter_map(UeValue::as_struct) {
            let Some(anim_ref) = seg.get("AnimReference").and_then(UeValue::as_object_path) else { continue };
            let anim = asset_short(&anim_ref).to_owned();
            let start = ue_f64(seg.get("StartPos"), 0.0).max(0.0);
            let a0 = ue_f64(seg.get("AnimStartTime"), 0.0).max(0.0);
            let a1 = ue_f64(seg.get("AnimEndTime"), 0.5).max(a0 + 0.01);
            let rate = ue_f64(seg.get("AnimPlayRate"), 1.0).max(0.05);
            let loops = ue_f64(seg.get("LoopingCount"), 1.0).max(1.0);
            let end = start + ((a1 - a0) / rate) * loops;
            max_end = max_end.max(end);
            segments.push(Segment { anim, anim_type: "AnimSequence".into(), start, a0, a1, rate, loops });
        }
    }
    if segments.is_empty() {
        return None;
    }

    let length = ue_f64(props.get("SequenceLength"), max_end).max(max_end).max(0.1);
    let mut sections = Vec::new();
    if let Some(secs) = props.get("CompositeSections").and_then(UeValue::as_array) {
        for sec in secs.iter().filter_map(UeValue::as_struct) {
            let Some(name) = sec.get("SectionName").and_then(UeValue::as_str) else { continue };
            let next = sec
                .get("NextSectionName")
                .and_then(UeValue::as_str)
                .filter(|s| !s.is_empty() && *s != "None")
                .map(str::to_owned);
            let t = ue_f64(sec.get("SegmentBeginTime"), 0.0).clamp(0.0, length);
            sections.push(Section { name: name.to_owned(), next, t });
        }
    }

    Some(DecodedMontage { asset_name, length, rate_scale, segments, sections })
}

fn summarize_branch_group(object_path: &str, props: &IndexMap<String, UeValue>) -> DecodedBranchGroup {
    let asset_name = asset_short(object_path).to_owned();
    let mut parts = Vec::new();
    if let Some(bgs) = props.get("BranchGroups").and_then(UeValue::as_array)
        && !bgs.is_empty()
    {
        let names: Vec<String> =
            bgs.iter().filter_map(UeValue::as_object_path).map(|p| asset_short(&p).to_owned()).collect();
        parts.push(format!("sub={names:?}"));
    }
    if let Some(branches) = props.get("Branches").and_then(UeValue::as_array) {
        let mut bs = Vec::new();
        for b in branches.iter().filter_map(UeValue::as_struct).take(12) {
            let btn = b.get("Button").or_else(|| b.get("RequiredButtonInput")).and_then(UeValue::as_str).unwrap_or("?");
            let dir =
                b.get("Direction").or_else(|| b.get("RequiredDirectionInput")).and_then(UeValue::as_str).unwrap_or("?");
            let target = b
                .get("Action")
                .or_else(|| b.get("Attack"))
                .or_else(|| b.get("Ability"))
                .or_else(|| b.get("Montage"))
                .and_then(UeValue::as_object_path)
                .map(|p| asset_short(&p).to_owned())
                .unwrap_or_else(|| "?".into());
            bs.push(format!("{btn}/{dir}->{target}"));
        }
        parts.push(format!("branches({}): {}", branches.len(), bs.join(", ")));
    }
    if parts.is_empty() {
        let keys: Vec<&str> = props.keys().map(String::as_str).collect();
        parts.push(format!("props={keys:?}"));
    }
    DecodedBranchGroup { asset_name, summary: parts.join("; ") }
}

fn pick_best_montage<'a>(montages: &'a [DecodedMontage], query: &str) -> Option<&'a DecodedMontage> {
    let q = query.to_ascii_lowercase();
    let want_air = q.contains("air");
    let want_ground = q.contains("ground") || (!want_air && q.contains("jab"));
    let want_special = q.contains("special")
        || q.contains("sandwich")
        || q.contains("rage")
        || q.contains("super")
        || q.contains("kick");
    let want_up = q.contains("_up") || q.contains("up_") || q.ends_with("up") || q.contains("uppercut");
    let want_down = q.contains("_down") || q.contains("down_") || q.ends_with("down") || q.contains("stomp");
    let want_side = q.contains("side") || q.contains("forward") || q.contains("fwd");
    let want_neutral = q.contains("neutral") || q.contains("jab");
    let want_dodge = q.contains("dodge") || q.contains("evade");
    let want_taunt = q.contains("taunt") || q.contains("emote");
    let want_victory = q.contains("victory") || q.contains("win");
    let want_defeat = q.contains("defeat") || q.contains("lose");
    let want_intro = q.contains("intro");

    let mut best: Option<(i32, &'a DecodedMontage)> = None;
    for m in montages {
        let n = m.asset_name.to_ascii_lowercase();
        // Open Beta MVS Classic has no Dash Attack; never map Attack_Dash onto any move or dodge.
        if is_banned_dash_attack(&n) {
            continue;
        }
        if n.contains("bat") && !want_special {
            continue;
        }
        let mut score = 0i32;
        if want_dodge && (n.contains("dodge") || n.contains("evade")) {
            score += 40;
        }
        if want_taunt && (n.contains("taunt") || n.contains("emote")) {
            score += 40;
        }
        if want_victory && n.contains("victory") {
            score += 40;
        }
        if want_defeat && n.contains("defeat") {
            score += 40;
        }
        if want_intro && n.contains("intro") {
            score += 40;
        }

        let is_air = n.contains("air");
        let is_ground = n.contains("ground") || n.contains("gnd");
        let is_special = n.contains("special") || n.contains("spec");
        let is_attack = n.contains("attack") || n.contains("atk") || n.contains("jab") || n.contains("combo");

        if want_air {
            score += if is_air { 20 } else { -10 };
        } else if want_ground {
            score += if is_ground {
                15
            } else if is_air {
                -10
            } else {
                0
            };
        }
        if want_special {
            score += if is_special {
                25
            } else if is_attack {
                5
            } else {
                -10
            };
        } else if !want_dodge && !want_taunt && !want_victory && !want_defeat && !want_intro {
            score += if is_attack && !is_special {
                20
            } else if is_special {
                -5
            } else {
                0
            };
        }

        if want_up && (n.contains("up")) {
            score += 20;
        }
        if want_down && (n.contains("down")) {
            score += 20;
        }
        if want_side && (n.contains("side") || n.contains("forward") || n.contains("fwd")) {
            score += 20;
        }
        if want_neutral && (n.contains("neutral") || n.contains("jab") || n.contains("combo")) {
            score += 20;
        }

        if score > 0 && best.is_none_or(|(bs, _)| score > bs) {
            best = Some((score, m));
        }
    }
    best.map(|(_, m)| m)
}

fn is_standing_idle_anim(name_low: &str) -> bool {
    name_low.contains("idle")
        && !name_low.contains("crouch")
        && !name_low.contains("wall")
        && !name_low.contains("air")
        && !name_low.contains("bat")
        && !name_low.contains("emote")
        && !name_low.contains("taunt")
        && !name_low.contains("victory")
        && !name_low.contains("defeat")
        && !name_low.contains("select")
        && !name_low.contains("attack")
        && !name_low.contains("special")
        && !name_low.contains("evade")
        && !name_low.contains("dodge")
        && !name_low.contains("hit")
        && !name_low.contains("hurt")
}

fn pick_best_anim<'a>(anims: &'a [ConvertedAnimMeta], query: &str) -> Option<&'a ConvertedAnimMeta> {
    let q = query.to_ascii_lowercase();
    let standing_idle = anims.iter().find(|a| is_standing_idle_anim(&a.asset_name.to_ascii_lowercase()));

    if (q == "standing_idle"
        || (q.contains("idle") && !q.contains("crouch") && !q.contains("wall") && !q.contains("select")))
        && let Some(a) = standing_idle
    {
        return Some(a);
    }

    let tokens: &[&str] = if q.contains("characterselect") || q.contains("select") {
        &["characterselect", "idle"]
    } else if q.contains("victory") {
        &["victory", "emote"]
    } else if q.contains("defeat") {
        &["defeat", "emote"]
    } else if q.contains("intro") {
        &["intro", "emote"]
    } else if q.contains("taunt") {
        &["taunt", "emote"]
    } else if q.contains("crouch") && (q.contains("enter") || q.contains("in")) {
        &["crouch_enter", "crouch_in", "crouch"]
    } else if q.contains("crouch") && (q.contains("exit") || q.contains("out")) {
        &["crouch_exit", "crouch_out", "crouch"]
    } else if q.contains("crouch") {
        &["crouch_idle", "crouch_loop", "crouch"]
    } else if q.contains("run") && q.contains("stop") {
        &["run_stop", "run_end", "float_stop", "run", "float"]
    } else if q.contains("run") || q.contains("sprint") {
        &["run_loop", "run_f", "run", "float_f", "float_loop", "float", "hover", "move", "walk"]
    } else if q.contains("walk") {
        &["walk", "float_f", "float", "run"]
    } else if q.contains("wall") {
        &["wall_idle", "wall_slide", "wall"]
    } else if q.contains("jump") {
        &["jump", "air_up"]
    } else if q.contains("fall") {
        &["fall", "float"]
    } else if q.contains("land") {
        &["land"]
    } else if q.contains("dodge") || q.contains("evade") {
        &["evade_ground", "evade_air", "evade", "dodge"]
    } else if q.contains("tumble") {
        &["tumble", "fly", "hit", "hurt"]
    } else if q.contains("hit") || q.contains("hurt") || q.contains("knock") {
        &["hit", "hurt", "tumble", "fall"]
    } else if q.contains("air") && q.contains("down") {
        &["air_down", "attack_air"]
    } else if q.contains("air") && q.contains("up") {
        &["air_up", "attack_air"]
    } else if q.contains("air") && (q.contains("side") || q.contains("forward")) {
        &["air_forward", "air_side", "attack_air"]
    } else if q.contains("air") {
        &["attack_air", "air"]
    } else if q.contains("special") {
        &["special"]
    } else if q.contains("attack") || q.contains("jab") || q.contains("combo") || q.contains("tilt") {
        &["attack_combo", "attack_neutral", "attack_ground", "attack"]
    } else {
        &[]
    };

    let want_combat = q.contains("attack") || q.contains("special") || q.contains("jab") || q.contains("combo");
    for tok in tokens {
        if let Some(a) = anims.iter().find(|a| {
            let low = a.asset_name.to_ascii_lowercase();
            if is_banned_dash_attack(&low) || low.contains("bat") {
                return false;
            }
            if !want_combat && (low.contains("attack") || low.contains("special")) {
                return false;
            }
            low.contains(tok)
        }) {
            return Some(a);
        }
    }
    standing_idle
        .or_else(|| {
            anims.iter().find(|a| {
                let l = a.asset_name.to_ascii_lowercase();
                !l.contains("attack") && !l.contains("special") && !l.contains("bat") && !l.contains("crouch")
            })
        })
        .or_else(|| anims.first())
}

fn derive_roster_key(display_name: &str, fallback_filter: &str) -> String {
    let first_word =
        display_name.split(|c: char| !c.is_ascii_alphanumeric()).find(|s| !s.is_empty()).unwrap_or(fallback_filter);
    let clean: String =
        first_word.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
    if clean.is_empty() { fallback_filter.to_ascii_lowercase() } else { clean }
}

fn asset_short(object_path: &str) -> &str {
    object_path.rsplit(['.', '/']).next().filter(|s| !s.is_empty()).unwrap_or(object_path)
}

fn write_checkpoint(out_path: Option<&Path>, log: &str, status: &str) {
    if let Some(p) = out_path {
        let _ = std::fs::write(p, format!("{log}\n({status})\n"));
    }
}

fn catch_res<T, E: std::fmt::Display>(f: impl FnOnce() -> Result<T, E>) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.to_string()),
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| p.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("panic");
            Err(format!("panic: {msg}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_clean_roster_key_from_display_name() {
        assert_eq!(derive_roster_key("Marceline the Vampire Queen", "C031"), "marceline");
        assert_eq!(derive_roster_key("Samurai Jack", "C032"), "samurai");
        assert_eq!(derive_roster_key("", "C031"), "c031");
    }
}
