//! End-to-end UE5 Relaunch character installer (`mvs --import-relaunch-char`): converts a character from the player's
//! local 2024–2025 MultiVersus Relaunch install (textures, skeletons, skeletal meshes, animations, re-parented
//! materials, `CharacterData`, `SkinData`) and writes an additive, opt-in `<store>/chars/` layer without mutating the
//! Open Beta base store or vanilla gameplay.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::{IndexMap, IndexSet};
use mvs_data::fighter::{
    ActorDef, AttackEntry, Component, LookMeshes, Montage, Notify, NotifyTick, Section, Segment, SkinLook,
    SkinLookAudio, Slot, SubMesh,
};
use mvs_data::value::{Props as DataProps, Value as DataValue};
use mvs_data::{CharData, CustomCharMeta, F32s};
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
    FIGHTER_BIND_VERSION, MENUSCENE_BIND_VERSION, exported, fighter_entry_path, menuscene_dir, particles_system,
    system_name, ui_entry_path,
};
use crate::jsonbin::json_bin;
use crate::kinds::fighter::draws::SkinMesh;
use crate::kinds::object::OBJECT_KIND_VERSION;
use crate::kinds::text::{GAME_CULTURE, TEXT_KIND_VERSION};
use crate::relaunch::bake_boxes::{
    BakeShapeDef, bake_relaunch_boxes, build_default_shapes, find_bone_fuzzy, most_weighted_bone,
    weapon_bone_local_offsets,
};
use crate::relaunch::encode_anim::encode_ue_anim_sequence;
use crate::relaunch::encode_mesh::encode_ue_skeletal_mesh;
use crate::relaunch::encode_skeleton::encode_ue_skeleton;
use crate::relaunch::encode_texture::encode_ue_texture;
use crate::relaunch::reparent_material::{TextureInfo, reparent_ue_material};
use crate::relaunch::ue5_combat::{
    DecodedCombatNotifies, HitSlotHint, Ue5Collider, Ue5Vacuum, build_default_hitframe_notify, build_hitframe_notify,
    build_move_notify, build_play_vfx_notify, build_spawner_notify, decode_montage_combat_notifies,
    extract_colliders_from_value,
};
use crate::run::run_id;
use crate::run::store_lock::StoreLock;

/// Rock Out! (Air Neutral Attack): the Charge window, then the Release section (the strum) and its play rate.
const ROCK_OUT_CHARGE_T: f64 = 0.08;
const ROCK_OUT_RELEASE_T: f64 = 0.54;
const ROCK_OUT_RELEASE_LEN: f64 = 0.56;
const ROCK_OUT_RELEASE_RATE: f64 = 1.25;

/// Stake Throw (Air Neutral Special): where its Release sections start and the length of each. The Charge window
/// (0.06..0.72) outlasts the 0.60 s Comp_HoldCharge pack so a full hold banks AtMaxCharge.
const STAKE_RELEASE_T: f64 = 0.72;
const STAKE_RELEASE_LEN: f64 = 0.42;

/// Stake Throw's Release sections in montage order: (section, stakes, aimed down). The first is the one a release of
/// the button jumps to (`MontageSectionOveride`); the picks below jump from it to the others.
const STAKE_RELEASES: [(&str, usize, bool); 6] = [
    ("Release", 1, false),
    ("Release2", 2, false),
    ("Release3", 3, false),
    ("ReleaseDown", 1, true),
    ("Release2Down", 2, true),
    ("Release3Down", 3, true),
];

/// The picks at the start of `Release`, in check order (the first that passes jumps): (conditions, all of which must
/// pass, and the section). The charge is the fighter's charge percent after the saved charge is applied.
const STAKE_PICKS: &[(&[&str], &str)] = &[
    (&["Charge100Percent_C", "DownStickCondition_C"], "Release3Down"),
    (&["Charge100Percent_C"], "Release3"),
    (&["ChargeOver50Percent_C", "DownStickCondition_C"], "Release2Down"),
    (&["ChargeOver50Percent_C"], "Release2"),
    (&["DownStickCondition_C"], "ReleaseDown"),
];

/// One stake of a Stake Throw section.
struct StakeShot {
    /// Spawn time into the section.
    t: f64,
    /// Spawn offset (forward, up), cm.
    offset: (f64, f64),
    /// Direction (forward, up).
    dir: (f64, f64),
    speed: f64,
    max_speed: f64,
}

/// One Stake Throw section's stakes, thrown one after another along one line: forward 12 degrees down, or 45
/// degrees down with the stick held down.
fn stake_shots(count: usize, down: bool) -> Vec<StakeShot> {
    const FORWARD: (f64, f64) = (0.978, -0.208);
    const DOWN: (f64, f64) = (0.707, -0.707);
    const GAP: f64 = 0.07;
    let dir = if down { DOWN } else { FORWARD };
    (0..count.clamp(1, 3))
        .map(|i| StakeShot { t: 0.08 + GAP * i as f64, offset: (56.0, 94.0), dir, speed: 2050.0, max_speed: 2250.0 })
        .collect()
}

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

pub(super) fn detect_store_dir() -> Option<PathBuf> {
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
    skeleton: Option<String>,
}

#[derive(Clone, Debug)]
struct DecodedMontage {
    asset_name: String,
    length: f64,
    rate_scale: f64,
    segments: Vec<Segment>,
    sections: Vec<Section>,
    combat: DecodedCombatNotifies,
}

#[derive(Clone, Debug, Default)]
struct BaseVfxPalette {
    tornado: Option<String>,
    trail: Option<String>,
    charge: Option<String>,
    bat_smoke: Option<String>,
    shockwave: Option<String>,
    impact: Option<String>,
    slash: Option<String>,
    hit_big: Option<String>,
    hit_normal: Option<String>,
    music_note: Option<String>,
}

#[derive(Default)]
struct PatchSummary {
    mesh_scale: f64,
    move_bindings: Vec<String>,
    guitar_bone: Option<String>,
    idle_guitar_pos: [f64; 3],
    idle_guitar_scale: f64,
    idle_hand_dist: f64,
    idle_body_height: f64,
    idle_arm_span: f64,
    guitar_clips: Vec<String>,
    demon_clips: Vec<String>,
    wings_clips: Vec<String>,
    stake1_clips: Vec<String>,
    stake2_clips: Vec<String>,
    speaker_clips: Vec<String>,
    bat_mesh: Option<String>,
    wings_mesh: Option<String>,
    bat_anims: Vec<String>,
    stake_mesh: Option<String>,
    amp_mesh: Option<String>,
    baked_shapes: usize,
    baked_anims: usize,
    sample_hitbox_keys: Vec<String>,
    sample_curves: Vec<String>,
    sample_colliders: Vec<String>,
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

    type RawMontageEntry = (String, IndexMap<String, UeValue>, IndexMap<String, (String, IndexMap<String, UeValue>)>);

    let mut textures: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut texture_infos: IndexMap<String, TextureInfo> = IndexMap::new();
    let mut skeletons: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut skeleton_meta: IndexMap<String, UeReferenceSkeleton> = IndexMap::new();
    let mut primary_skeleton: Option<UeReferenceSkeleton> = None;
    let mut meshes: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut mesh_meta: IndexMap<String, UeSkeletalMesh> = IndexMap::new();
    let mut animations: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut anim_metas: Vec<ConvertedAnimMeta> = Vec::new();
    let mut raw_montages: Vec<RawMontageEntry> = Vec::new();
    let mut external_collider_sets: IndexMap<String, Vec<Ue5Collider>> = IndexMap::new();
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
                                    primary_skeleton = Some(sk.clone());
                                }
                                skeleton_meta.insert(obj_path.clone(), sk);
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
                                    skeleton: anim.skeleton.clone(),
                                });
                                animations.insert(anim.path, mva3);
                            }
                            Err(e) => warnings.push(format!("{path}: MVA3 encode: {e}")),
                        },
                        Err(e) => warnings.push(format!("{path}: AnimSequence: {e}")),
                    }
                }
                cls if cls.to_ascii_lowercase().contains("collider") => {
                    if let Ok((ip, _)) = catch_res(|| read_export_object_partial(&raw, exp.index, &cx)) {
                        let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                        let mut list = Vec::new();
                        extract_colliders_from_value(&UeValue::Struct(ip), &IndexMap::new(), &mut list);
                        if !list.is_empty() {
                            external_collider_sets.insert(obj_path.to_ascii_lowercase(), list.clone());
                            external_collider_sets.insert(asset_short(&obj_path).to_ascii_lowercase(), list);
                        }
                    }
                }
                "AnimMontage" => {
                    if let Ok(obj) = catch_res(|| read_export_object(&raw, exp.index, &cx)) {
                        let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                        let mut inner_by_path: IndexMap<String, (String, IndexMap<String, UeValue>)> = IndexMap::new();
                        for e in hdr.resolved_exports(mount.global_script.as_ref()) {
                            if e.is_top_level {
                                continue;
                            }
                            let cls = e.class_path.rsplit(['.', ':']).next().unwrap_or(&e.class_path);
                            let cl = cls.to_ascii_lowercase();
                            let want = cl.contains("hitbox")
                                || cl.contains("movecommand")
                                || cl.contains("chargeattack")
                                || cl.contains("spawnnotify")
                                || cl.contains("actionbranch")
                                || cl.contains("collider");
                            if !want {
                                continue;
                            }
                            if let Ok((ip, _)) = catch_res(|| read_export_object_partial(&raw, e.index, &cx)) {
                                let ep = hdr.export_object_path(e.index, mount.global_script.as_ref());
                                let ep_low = ep.to_ascii_lowercase();
                                let tail = ep_low.rsplit([':', '.', '/']).next().unwrap_or(&ep_low).to_owned();
                                if cl.contains("collider") {
                                    let mut list = Vec::new();
                                    extract_colliders_from_value(
                                        &UeValue::Struct(ip.clone()),
                                        &IndexMap::new(),
                                        &mut list,
                                    );
                                    if !list.is_empty() {
                                        external_collider_sets.insert(ep_low.clone(), list.clone());
                                        external_collider_sets.insert(tail.clone(), list);
                                    }
                                }
                                inner_by_path.insert(ep_low, (cls.to_owned(), ip.clone()));
                                inner_by_path.entry(tail).or_insert((cls.to_owned(), ip));
                            }
                        }
                        raw_montages.push((obj_path, obj.props, inner_by_path));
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

    // Parse all AnimMontages after all PfgColliderSet exports have been gathered.
    let decoded_montages: Vec<DecodedMontage> = raw_montages
        .iter()
        .filter_map(|(obj_path, props, inner)| parse_ue_montage(obj_path, props, inner, &external_collider_sets))
        .collect();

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

    // Pick the primary body mesh (prefer "body" submesh over 3-vert Core mesh so she's visible immediately!).
    let primary_body_mesh_for = |skin: &DecodedSkinMeta| -> Option<String> {
        skin.sub_meshes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("body"))
            .map(|(_, (m, _))| m.clone())
            .or_else(|| {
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
    write_checkpoint(out_path, &log, "baking hitboxes & combat data...");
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
    let vfx_palette = discover_base_vfx_palette(store_dir, &base_manifest);
    let mut char_data: CharData =
        mvs_data::decode(&donor_bytes).map_err(|e| format!("decode donor CharData {donor_char}: {e}"))?;
    let summary = patch_char_data(
        &mut char_data,
        &char_key,
        &default_body_mesh,
        &skins,
        primary_skeleton.as_ref(),
        &skeleton_meta,
        &mesh_meta,
        &animations,
        &anim_metas,
        &decoded_montages,
        &vfx_palette,
    );

    // 2. Build /Fighter/<key>.<key> draws JSON (including actor entries for Bat, Wings, Stake, Amp/Note).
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
    // A tune a `.mvschar` installed was made against the old import: its montages would replace the new ones whole.
    let stale_tune = layer.join(format!("{char_key}.tune.json"));
    if stale_tune.is_file() {
        std::fs::remove_file(&stale_tune).map_err(|e| format!("remove {}: {e}", stale_tune.display()))?;
        let _ = writeln!(log, "removed stale {}", stale_tune.display());
    }
    let live_tune = store_dir.parent().unwrap_or(store_dir).join("mods").join(format!("{char_key}.tune.json"));
    if live_tune.is_file() {
        let _ = writeln!(
            log,
            "WARNING: {} overrides this import's montages; export it again to see the new moves",
            live_tune.display()
        );
    }

    let _ = writeln!(log, "\nSUCCESS: installed {char_key:?} ({:?}) into {}", cmeta.display_name, layer.display());
    if !warnings.is_empty() {
        let _ = writeln!(log, "warnings ({}, showing up to 10):", warnings.len());
        for w in warnings.iter().take(10) {
            let _ = writeln!(log, "  {w}");
        }
    }
    let _ = writeln!(
        log,
        "\n--- SUBMESHES, WEAPONS, FORMS & BOXES ---\n  mesh_scale:      {:.3}\n  vfx_palette:     tornado={:?} trail={:?} charge={:?} bat_smoke={:?} shockwave={:?} impact={:?} slash={:?} hit_big={:?} hit_norm={:?} music={:?}\n  registered subs: {:?}\n  hidden at idle:  {:?}\n  guitar bone:     {:?} (idle_pos={:.1?}, idle_scale={:.3}, idle_hand_dist={:.1}, active_clips={})\n  guitar clips:    {:?}\n  demon/bat form:  bat={:?} wings={:?} bat_anims({}): {:?}\n  demon detected:  idle_h={:.1} idle_arm={:.1} demon_clips({}): {:?}\n  prop curves:     wings={} stake1={} stake2={} speaker={}\n  anim curves:     {:?}\n  projectiles:     stake={:?} amp={:?}\n  baked BoxIndex:  shapes={} anims={} collider_sets={} hb_keys={:?}\n  sample colliders: {:?}",
        summary.mesh_scale,
        vfx_palette.tornado,
        vfx_palette.trail,
        vfx_palette.charge,
        vfx_palette.bat_smoke,
        vfx_palette.shockwave,
        vfx_palette.impact,
        vfx_palette.slash,
        vfx_palette.hit_big,
        vfx_palette.hit_normal,
        vfx_palette.music_note,
        char_data.fighter.skin.sub_meshes.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(),
        char_data.def.sub_hidden,
        summary.guitar_bone,
        summary.idle_guitar_pos,
        summary.idle_guitar_scale,
        summary.idle_hand_dist,
        summary.guitar_clips.len(),
        summary.guitar_clips.iter().take(16).collect::<Vec<_>>(),
        summary.bat_mesh,
        summary.wings_mesh,
        summary.bat_anims.len(),
        summary.bat_anims.iter().take(10).collect::<Vec<_>>(),
        summary.idle_body_height,
        summary.idle_arm_span,
        summary.demon_clips.len(),
        summary.demon_clips.iter().take(16).collect::<Vec<_>>(),
        summary.wings_clips.len(),
        summary.stake1_clips.len(),
        summary.stake2_clips.len(),
        summary.speaker_clips.len(),
        summary.sample_curves,
        summary.stake_mesh,
        summary.amp_mesh,
        summary.baked_shapes,
        summary.baked_anims,
        external_collider_sets.len(),
        summary.sample_hitbox_keys,
        summary.sample_colliders,
    );
    let _ = writeln!(log, "\n--- CONVERTED MESHES ({}) ---", mesh_meta.len());
    for (p, m) in &mesh_meta {
        let verts = m.lods.first().map_or(0, |l| l.position.vertices);
        let _ = writeln!(log, "  {} (bones={}, verts={verts})", asset_short(p), m.ref_skeleton.bones.len());
    }
    let _ = writeln!(
        log,
        "\n--- LOCO & NAV STATE ---\n  anim: idle={:?} run={:?} run_stop={:?} jump1={:?} fall={:?}\n  nav:  dash={:?} dash_turn={:?} qdt={:?}",
        char_data.def.anim.idle,
        char_data.def.anim.run,
        char_data.def.anim.run_stop,
        char_data.def.anim.jump1,
        char_data.def.anim.fall,
        char_data.def.nav.dash,
        char_data.def.nav.dash_turn,
        char_data.fighter.pawn.get("QuickDashTurnAnim").and_then(|v| v.as_str()),
    );
    let _ = writeln!(
        log,
        "\n--- MOVE & NAV BINDINGS ({} bound, montages={}) ---",
        summary.move_bindings.len(),
        decoded_montages.len(),
    );
    for b in &summary.move_bindings {
        let _ = writeln!(log, "  {b}");
    }
    let mut all_mtgs: Vec<String> = decoded_montages
        .iter()
        .map(|m| {
            format!(
                "{}(len={:.2}s, h={}, m={}, s={})",
                m.asset_name,
                m.length,
                m.combat.hitboxes.len(),
                m.combat.moves.len(),
                m.combat.spawns.len()
            )
        })
        .collect();
    all_mtgs.sort();
    let _ = writeln!(log, "\n--- DECODED MONTAGES ({}) ---", all_mtgs.len());
    for m in &all_mtgs {
        let _ = writeln!(log, "  {m}");
    }
    let _ = writeln!(log, "\nLaunch MVS Classic and pick {:?} in Lab or Local Play!", cmeta.display_name);
    Ok(log)
}

fn open_base_pack(store_dir: &Path, base_manifest: &mvs_store::Manifest, kind: &str) -> Result<Pack, String> {
    let rec = base_manifest.kinds.get(kind).ok_or_else(|| format!("base store has no {kind} kind"))?;
    Pack::open(kind, store_dir.join(&rec.file)).map_err(|e| format!("open base {kind} pack: {e}"))
}

/// Scans the player's Open Beta base `"particles"` pack to resolve verified particle system names for moves,
/// impacts, trails, and projectiles (zero assets committed; only references existing Open Beta particles).
fn discover_base_vfx_palette(store_dir: &Path, base_manifest: &mvs_store::Manifest) -> BaseVfxPalette {
    let Ok(pack) = open_base_pack(store_dir, base_manifest, "particles") else {
        return BaseVfxPalette::default();
    };
    let names: Vec<String> = pack.paths().filter_map(particles_system).map(|p| system_name(p).to_owned()).collect();
    if names.is_empty() {
        return BaseVfxPalette::default();
    }
    let pick = |exact: &[&str], contains: &[&str]| -> Option<String> {
        for &e in exact {
            if let Some(found) = names.iter().find(|n| n.eq_ignore_ascii_case(e)) {
                return Some(found.clone());
            }
        }
        for &c in contains {
            if let Some(found) = names.iter().find(|n| {
                let l = n.to_ascii_lowercase();
                l.contains(c)
                    && !l.contains("decal")
                    && !l.contains("warning")
                    && !l.contains("_ui")
                    && !l.contains("arrow")
            }) {
                return Some(found.clone());
            }
        }
        None
    };

    BaseVfxPalette {
        tornado: pick(
            &[
                "PS_C015_Combo2_TornadoTrail",
                "PS_C015_NADAIR_TornadoTrail",
                "PS_CharacterSelectSwirl",
                "PS_C015_Tornado",
                "PS_C015_TornadoLoop",
                "PS_BatmanSmoke",
                "PS_BugsBunnyRocket_DarkSmoke",
            ],
            &["tornado", "swirl", "twister", "whirlwind", "batmansmoke", "darksmoke"],
        ),
        trail: pick(
            &["PS_CharacterSmokeTrail", "PS_C023A_ArrowTrail", "PS_RunTrail", "PS_AryaDashAllyTrail02"],
            &["smoketrail", "runtrail"],
        ),
        charge: pick(
            &["PS_AttackChargeUP_Short_nonLoop", "PS_AttackChargeUP", "PS_Garnet_GaunletActivate"],
            &["attackcharge", "chargeup"],
        ),
        bat_smoke: pick(
            &["PS_Arya_Poof", "PS_C023B_SmokeIntro", "PS_TomJerryPoof00", "PS_TomJerryPoof_Ghost", "PS_BatmanSmoke"],
            &["smokeintro", "poof00", "poof_ghost", "poof"],
        ),
        shockwave: pick(
            &[
                "PS_C019_NAU_RingBurst",
                "PS_C019_NANAIR_Burst",
                "PS_C023A_UmbrellaWindBurst",
                "PS_C021_SPN_Attract_Burst",
                "PS_TomJerryNAUAIR_Shockwave",
                "PS_C017_Burst",
            ],
            &["ringburst", "windburst", "shockwave", "burst"],
        ),
        impact: pick(
            &["PS_C017_NAD_StompImpact", "PS_JakeGroundImpact", "PS_BugsBunnyDirtBurst", "PS_ShaggyRageImpact"],
            &["stompimpact", "groundimpact", "dirtburst"],
        ),
        slash: None,
        hit_big: pick(
            &["PS_HitImpact_Big", "PS_ShaggyRageImpact", "PS_BatmanBombExplosion", "PS_HitImpact_Directional"],
            &["hitimpact_big", "rageimpact"],
        ),
        hit_normal: pick(&["PS_HitImpact_Directional", "PS_HitImpact01", "PS_HitImpact_TEMPLATE"], &["hitimpact"]),
        music_note: pick(
            &["PS_C023_SingNote", "PS_C023A_PianoNoteScroll", "PS_C023_Sing", "PS_C019_SPF_RingAura"],
            &["singnote", "pianonote", "ringaura"],
        ),
    }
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

/// Returns `true` iff a skin submesh belongs on the character's primary body skeleton (same bone count as the body
/// mesh, non-empty LODs, and not an alternate transformation form like the 440-bone Bat/Demon body or wings).
fn is_body_compatible_submesh(
    key: &str,
    mesh_path: &str,
    body_bones: usize,
    mesh_meta: &IndexMap<String, UeSkeletalMesh>,
) -> bool {
    let kl = key.to_ascii_lowercase();
    let pl = mesh_path.to_ascii_lowercase();
    if kl == "body"
        || kl.contains("bat")
        || kl.contains("demon")
        || kl.contains("wings")
        || kl.contains("core")
        || kl.contains("transform")
        || pl.contains("_b_skelmesh")
        || pl.contains("_wings_")
    {
        return false;
    }
    mesh_meta
        .get(mesh_path)
        .is_some_and(|m| !m.lods.is_empty() && body_bones > 0 && m.ref_skeleton.bones.len() == body_bones)
}

/// Returns `true` iff a body-compatible submesh should start HIDDEN at idle (no `PrimaryMesh` tag, inserted into
/// `cd.def.sub_hidden`): weapons (Axe Bass, shown only on active attack frames) and alternate facial expression layers
/// (eyesSlits, eyesLarge, browsMed, browsLarge, browLine*, teeth*, fangs — driven dynamically by animation curves so
/// only default `eyes` and `browsSmall` show at rest).
fn starts_hidden_submesh(key: &str, mesh_path: &str) -> bool {
    let kl = key.to_ascii_lowercase();
    let pl = mesh_path.to_ascii_lowercase();
    let tokens = [
        "guitar", "bass", "axe", "weapon", "speaker", "amp", "slit", "large", "med", "browline", "teeth", "fang",
        "mouth", "tongue", "eyelid", "blink", "angry", "sad", "happy",
    ];
    tokens.iter().any(|t| kl.contains(t) || pl.contains(t))
}

/// Maps per-clip `(t0, t1)` intervals into montage timeline `(start, dur)` intervals through the montage's `segments`.
fn map_clip_spans_to_montage(
    segments: &[Segment],
    clip_windows: &IndexMap<String, Vec<(f64, f64)>>,
    mtg_len: f64,
) -> Vec<(f64, f64)> {
    let mut raw: Vec<(f64, f64)> = Vec::new();
    for seg in segments {
        let Some(spans) = clip_windows.get(&seg.anim) else { continue };
        let rate = seg.rate.max(0.05);
        for &(c0, c1) in spans {
            let ov0 = c0.max(seg.a0);
            let ov1 = c1.min(seg.a1);
            if ov1 - ov0 < 0.025 {
                continue;
            }
            let m0 = (seg.start + (ov0 - seg.a0) / rate).clamp(0.0, mtg_len);
            let m1 = (seg.start + (ov1 - seg.a0) / rate).clamp(m0, mtg_len);
            if m1 - m0 >= 0.025 {
                raw.push((m0, m1));
            }
        }
    }
    raw.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (s, e) in raw {
        if let Some(last) = merged.last_mut()
            && s <= last.1 + 0.06
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    merged.into_iter().map(|(s, e)| (s, (e - s).max(0.04))).collect()
}

/// Picks the best-matching separate-skeleton (e.g. 440-bone Bat/Demon) animation clip for a Demon special montage.
fn pick_bat_anim<'a>(bat_anims: &'a [String], montage_name: &str) -> Option<&'a str> {
    if bat_anims.is_empty() {
        return None;
    }
    let q = montage_name.to_ascii_lowercase();
    let want_up = q.contains("_up");
    let want_down = q.contains("_down");
    let want_fwd = q.contains("forward") || q.contains("side");
    let want_air = q.contains("air");

    bat_anims
        .iter()
        .max_by_key(|a| {
            let l = a.to_ascii_lowercase();
            let mut s = 0i32;
            if want_up && l.contains("up") {
                s += 30;
            }
            if want_down && l.contains("down") {
                s += 30;
            }
            if want_fwd && (l.contains("forward") || l.contains("dash") || l.contains("charge") || l.contains("fly")) {
                s += 25;
            }
            if want_air && (l.contains("air") || l.contains("fly")) {
                s += 15;
            }
            if l.contains("attack") || l.contains("special") {
                s += 10;
            }
            if l.contains("idle") || l.contains("fly") {
                s += 5;
            }
            s
        })
        .map(String::as_str)
}

/// Computes UE row-vector rotation matrix `rotator_rows([pitch_deg, yaw_deg, 0.0], None)`.
fn ue_pitch_yaw_rows(pitch_deg: f64, yaw_deg: f64) -> [f64; 9] {
    let (sp, cp) = pitch_deg.to_radians().sin_cos();
    let (sy, cy) = yaw_deg.to_radians().sin_cos();
    [cp * cy, cp * sy, sp, -sy, cy, 0.0, -sp * cy, -sp * sy, cp]
}

struct AlignedMeshXform {
    scale: f64,
    rot: (f64, f64, f64),
    loc: [f64; 3],
}

/// Computes LOD0 PCA principal-axis alignment for a projectile mesh so that ANY 3D bind-pose orientation (vertical,
/// diagonal, horizontal) is auto-centered at `(0, 0, 0)`, scaled to `target_size` cm, and has its pointy tip pointed
/// strictly along flight velocity (`+X`)!
fn mesh_principal_axis_rot(
    mesh: &UeSkeletalMesh,
    target_size: f64,
    orient_along_flight: bool,
) -> Option<AlignedMeshXform> {
    let lod = mesh.lods.first()?;
    let nv = lod.position.vertices.min(lod.position.data.len() / 12);
    if nv == 0 {
        return None;
    }
    let mut pts: Vec<[f64; 3]> = Vec::with_capacity(nv);
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    let mut sum = [0.0f64; 3];
    for v in 0..nv {
        let base = v * 12;
        let px = f64::from(f32::from_le_bytes(lod.position.data[base..base + 4].try_into().unwrap()));
        let py = f64::from(f32::from_le_bytes(lod.position.data[base + 4..base + 8].try_into().unwrap()));
        let pz = f64::from(f32::from_le_bytes(lod.position.data[base + 8..base + 12].try_into().unwrap()));
        if !(px.is_finite() && py.is_finite() && pz.is_finite()) {
            continue;
        }
        pts.push([px, py, pz]);
        for (k, val) in [px, py, pz].into_iter().enumerate() {
            min[k] = min[k].min(val);
            max[k] = max[k].max(val);
            sum[k] += val;
        }
    }
    if pts.is_empty() {
        return None;
    }
    let inv_n = 1.0 / pts.len() as f64;
    let c = [sum[0] * inv_n, sum[1] * inv_n, sum[2] * inv_n];
    let ext = [(max[0] - min[0]).max(0.0), (max[1] - min[1]).max(0.0), (max[2] - min[2]).max(0.0)];

    if !orient_along_flight {
        let max_dim = ext[0].max(ext[1]).max(ext[2]);
        let s = if max_dim > 1.0 { (target_size / max_dim).clamp(0.12, 3.5) } else { 1.0 };
        return Some(AlignedMeshXform { scale: s, rot: (0.0, 0.0, 0.0), loc: [-s * c[0], -s * c[1], -s * c[2]] });
    }

    // 3x3 covariance matrix of centered vertices -> dominant eigenvector via power iteration from 3 orthogonal seeds.
    let mut cov = [[0.0f64; 3]; 3];
    for p in &pts {
        let d = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
        for r in 0..3 {
            for col in 0..3 {
                cov[r][col] += d[r] * d[col];
            }
        }
    }
    let mul_cov = |v: [f64; 3]| -> [f64; 3] {
        [
            cov[0][0] * v[0] + cov[0][1] * v[1] + cov[0][2] * v[2],
            cov[1][0] * v[0] + cov[1][1] * v[1] + cov[1][2] * v[2],
            cov[2][0] * v[0] + cov[2][1] * v[1] + cov[2][2] * v[2],
        ]
    };
    let mut best_u = [1.0, 0.0, 0.0];
    let mut best_val = -1.0f64;
    for seed in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.577, 0.577, 0.577]] {
        let mut v = seed;
        for _ in 0..32 {
            let w = mul_cov(v);
            let norm = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
            if norm <= 1e-12 {
                break;
            }
            v = [w[0] / norm, w[1] / norm, w[2] / norm];
        }
        let w = mul_cov(v);
        let rq = v[0] * w[0] + v[1] * w[1] + v[2] * w[2];
        if rq > best_val {
            best_val = rq;
            best_u = v;
        }
    }
    // Canonical deterministic sign before tip test: make largest-magnitude component positive.
    let dom = if best_u[2].abs() >= best_u[0].abs().max(best_u[1].abs()) {
        2
    } else if best_u[1].abs() >= best_u[0].abs() {
        1
    } else {
        0
    };
    if best_u[dom] < 0.0 {
        best_u = [-best_u[0], -best_u[1], -best_u[2]];
    }

    // Measure span along `best_u` and detect the pointier end (smaller perpendicular radius in outer 20% slice).
    // Use 5th–95th percentile span on dense meshes so stray origin/helper vertices cannot shrink the thrown prop.
    let mut projs: Vec<f64> = Vec::with_capacity(pts.len());
    for p in &pts {
        let d = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
        projs.push(d[0] * best_u[0] + d[1] * best_u[1] + d[2] * best_u[2]);
    }
    projs.sort_by(f64::total_cmp);
    let min_p = projs.first().copied().unwrap_or(0.0);
    let max_p = projs.last().copied().unwrap_or(0.0);
    let span = (max_p - min_p).max(ext[0].max(ext[1]).max(ext[2]));
    let robust_span = if projs.len() >= 20 {
        let k = projs.len() / 20;
        let p_span = projs[projs.len() - 1 - k] - projs[k];
        p_span.max(span * 0.25)
    } else {
        span
    };
    let s = if robust_span > 1.0 { (target_size / robust_span).clamp(0.15, 4.5) } else { 1.0 };
    if span > 1e-3 {
        let lo_cut = min_p + 0.22 * span;
        let hi_cut = max_p - 0.22 * span;
        let (mut lo_sum, mut lo_cnt) = (0.0f64, 0usize);
        let (mut hi_sum, mut hi_cnt) = (0.0f64, 0usize);
        for p in &pts {
            let d = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
            let pr = d[0] * best_u[0] + d[1] * best_u[1] + d[2] * best_u[2];
            let perp2 = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2] - pr * pr).max(0.0);
            if pr <= lo_cut {
                lo_sum += perp2;
                lo_cnt += 1;
            }
            if pr >= hi_cut {
                hi_sum += perp2;
                hi_cnt += 1;
            }
        }
        if lo_cnt > 0 && hi_cnt > 0 {
            let lo_avg = lo_sum / lo_cnt as f64;
            let hi_avg = hi_sum / hi_cnt as f64;
            if lo_avg < hi_avg * 0.90 {
                best_u = [-best_u[0], -best_u[1], -best_u[2]];
            }
        }
    }

    // Solve `u * rotator_rows([pitch, yaw, 0]) == (1, 0, 0)` (column 0 of rotator_rows is `(cp*cy, -sy, -sp*cy)`).
    let xz = best_u[0].hypot(best_u[2]);
    let yaw_deg = (-best_u[1]).atan2(xz).to_degrees();
    let pitch_deg = if xz > 1e-6 { (-best_u[2]).atan2(best_u[0]).to_degrees() } else { 0.0 };
    let r = ue_pitch_yaw_rows(pitch_deg, yaw_deg);
    let rel_loc = [
        -s * (c[0] * r[0] + c[1] * r[3] + c[2] * r[6]),
        -s * (c[0] * r[1] + c[1] * r[4] + c[2] * r[7]),
        -s * (c[0] * r[2] + c[1] * r[5] + c[2] * r[8]),
    ];
    Some(AlignedMeshXform { scale: s, rot: (pitch_deg, yaw_deg, 0.0), loc: rel_loc })
}

/// Builds a native MVS Classic projectile `ActorDef` (used for `CustomProjectileA_C` Stake and `CustomProjectileB_C`
/// Dark Wind Tornado) that moves, hits, knocks back, and renders its aligned UE5 `SkeletalMesh` and/or Open Beta
/// `ParticleSystem` VFX.
#[allow(clippy::too_many_arguments)]
fn build_custom_projectile_def(
    mesh_short: Option<&str>,
    mesh: Option<&UeSkeletalMesh>,
    particle_vfx: Option<&str>,
    particle_scale: f64,
    damage: f64,
    base_kb: f64,
    kb_scaling: f64,
    kb_dir: (f64, f64),
    sphere_radius: f64,
    gravity_scale: f64,
    max_lifetime: f64,
    destroy_on_env: bool,
    target_size: f64,
    orient_along_flight: bool,
    aim_down_vel: bool,
    on_hit_vfx: Option<&str>,
) -> ActorDef {
    let mut kb_vec = DataProps::new();
    kb_vec.insert("X".into(), DataValue::Num(kb_dir.0));
    kb_vec.insert("Y".into(), DataValue::Num(kb_dir.1));

    let mut hit_dmg = DataProps::new();
    hit_dmg.insert("Damage".into(), DataValue::Num(damage));
    hit_dmg.insert("BaseKnockBack".into(), DataValue::Num(base_kb));
    hit_dmg.insert("KnockBackScaling".into(), DataValue::Num(kb_scaling));
    hit_dmg.insert("KnockBackDirection".into(), DataValue::Obj(kb_vec.clone()));
    hit_dmg.insert("KnockBackDirectionVector".into(), DataValue::Obj(kb_vec));
    hit_dmg.insert("HitReaction".into(), DataValue::Num(2.0));
    hit_dmg.insert("HitPauseTime".into(), DataValue::Num(0.1));
    hit_dmg.insert("HitStunMult".into(), DataValue::Num(1.0));
    hit_dmg.insert("KBI_Multiplier".into(), DataValue::Num(1.0));
    hit_dmg.insert("HitEachActorOnlyOnce".into(), DataValue::Bool(true));
    hit_dmg.insert("PlayOnHitEffects".into(), DataValue::Bool(true));
    if let Some(vfx) = on_hit_vfx {
        hit_dmg.insert("OnHitEffectOverride".into(), DataValue::Str(vfx.to_owned()));
    }

    let mut p = DataProps::new();
    p.insert("EnableProjectileMovement".into(), DataValue::Bool(true));
    p.insert("HitBoxOn?".into(), DataValue::Bool(true));
    p.insert("Supports2DHitboxes".into(), DataValue::Bool(false));
    p.insert("DestroyOnHitFighter".into(), DataValue::Bool(true));
    p.insert("DestroyOnCollideWithEnvironment".into(), DataValue::Bool(destroy_on_env));
    p.insert("DestroyOnHitHeavyProjectile".into(), DataValue::Bool(true));
    p.insert("MaxLifetime".into(), DataValue::Num(max_lifetime));
    p.insert("ProjectileAttackType".into(), DataValue::Num(0.0));
    if aim_down_vel {
        p.insert("AimDownProjectileMovement".into(), DataValue::Bool(true));
    }
    p.insert("HitBoxDamage".into(), DataValue::Obj(hit_dmg));

    let mut plat_resp = DataProps::new();
    plat_resp.insert("Channel".into(), DataValue::Str("Platform".into()));
    plat_resp.insert("Response".into(), DataValue::Str("ECR_Ignore".into()));
    let mut coll_resps = DataProps::new();
    coll_resps.insert("ResponseArray".into(), DataValue::Arr(vec![DataValue::Obj(plat_resp)]));
    let mut body_inst = DataProps::new();
    body_inst.insert("CollisionProfileName".into(), DataValue::Str("ProjectileNavNoPlatform".into()));
    body_inst.insert("CollisionEnabled".into(), DataValue::Str("ECollisionEnabled::QueryOnly".into()));
    body_inst.insert("CollisionResponses".into(), DataValue::Obj(coll_resps));

    let mut capsule = DataProps::new();
    capsule.insert("CapsuleRadius".into(), DataValue::Num(24.0));
    capsule.insert("CapsuleHalfHeight".into(), DataValue::Num(24.0));
    capsule.insert("BodyInstance".into(), DataValue::Obj(body_inst));

    let mut pmv = DataProps::new();
    pmv.insert("bRotationFollowsVelocity".into(), DataValue::Bool(true));
    pmv.insert("ProjectileGravityScale".into(), DataValue::Num(gravity_scale));
    pmv.insert("bShouldBounce".into(), DataValue::Bool(false));

    let mut hitbox = DataProps::new();
    hitbox.insert("ComponentTags".into(), DataValue::Arr(vec![DataValue::Str("HitBox".into())]));
    hitbox.insert("SphereRadius".into(), DataValue::Num(sphere_radius));

    let mut components = DataProps::new();
    components.insert("Capsule".into(), DataValue::Obj(capsule));
    components.insert("ProjectileMovement".into(), DataValue::Obj(pmv));
    components.insert("HitBox".into(), DataValue::Obj(hitbox));

    if let Some(ms) = mesh_short {
        let AlignedMeshXform { scale, rot: rel_rot, loc: rel_loc } = mesh
            .and_then(|m| mesh_principal_axis_rot(m, target_size, orient_along_flight))
            .unwrap_or(AlignedMeshXform { scale: 1.0, rot: (0.0, 0.0, 0.0), loc: [0.0, 0.0, 0.0] });

        let mut rel_scale = DataProps::new();
        rel_scale.insert("X".into(), DataValue::Num(scale));
        rel_scale.insert("Y".into(), DataValue::Num(scale));
        rel_scale.insert("Z".into(), DataValue::Num(scale));
        let mut rel_loc_p = DataProps::new();
        rel_loc_p.insert("X".into(), DataValue::Num(rel_loc[0]));
        rel_loc_p.insert("Y".into(), DataValue::Num(rel_loc[1]));
        rel_loc_p.insert("Z".into(), DataValue::Num(rel_loc[2]));
        let mut skel_comp = DataProps::new();
        skel_comp.insert("SkeletalMesh".into(), DataValue::Str(ms.to_owned()));
        skel_comp.insert("RelativeLocation".into(), DataValue::Obj(rel_loc_p));
        skel_comp.insert("RelativeScale3D".into(), DataValue::Obj(rel_scale));
        if rel_rot.0.abs() > 1e-3 || rel_rot.1.abs() > 1e-3 || rel_rot.2.abs() > 1e-3 {
            let mut rot_p = DataProps::new();
            rot_p.insert("Pitch".into(), DataValue::Num(rel_rot.0));
            rot_p.insert("Yaw".into(), DataValue::Num(rel_rot.1));
            rot_p.insert("Roll".into(), DataValue::Num(rel_rot.2));
            skel_comp.insert("RelativeRotation".into(), DataValue::Obj(rot_p));
        }
        components.insert("SkeletalMesh".into(), DataValue::Obj(skel_comp));
    }

    if let Some(vfx) = particle_vfx {
        let mut pscale = DataProps::new();
        pscale.insert("X".into(), DataValue::Num(particle_scale));
        pscale.insert("Y".into(), DataValue::Num(particle_scale));
        pscale.insert("Z".into(), DataValue::Num(particle_scale));
        let mut ps = DataProps::new();
        ps.insert("Template".into(), DataValue::Str(vfx.to_owned()));
        ps.insert("RelativeScale3D".into(), DataValue::Obj(pscale));
        ps.insert("bVisible".into(), DataValue::Bool(true));
        components.insert("ParticleSystem".into(), DataValue::Obj(ps));
    }

    ActorDef { p, components, supers: Some("SpawnedActorParent_C".into()), ifaces: Some("BPI_Projectiles_C".into()) }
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
        || low.contains("sectionjump")
        || low.contains("buttonhold")
        || low.contains("buttonpressed")
}

fn is_donor_variant_cond(c: &str) -> bool {
    let l = c.to_ascii_lowercase();
    l.contains("ragecondition")
        || l.contains("rockequipped")
        || l.contains("extrahungry")
        || l.contains("allieswithindash")
        || l.contains("shirtnotequipped")
        || l.contains("smoothmoves")
        || l.contains("haseducated")
        || l.contains("satchelequipped")
        || l.contains("pieequipped")
        || l.contains("fighterholdingenemy")
        || l.contains("holdingenemy")
}

fn is_universal_branch_cond(c: &str) -> bool {
    matches!(
        c,
        "PlayerOnGroundCondition_C"
            | "PlayerInAirCondition_C"
            | "AirSpecialLimitCondition_C"
            | "DownStickCondition_C"
            | "OppositeFacingStickCondition_C"
            | "CurrentAttackHitCondition_C"
            | "CurrentAttackNotHitCondition_C"
            | "NotFlyingCondition_C"
            | "NotMinionCondition_C"
    )
}

fn attack_entry_to_value(e: &AttackEntry) -> DataValue {
    let mut o = DataProps::new();
    o.insert("RequiredButtonInput".into(), DataValue::Num(f64::from(e.required_button_input)));
    o.insert("RequiredDirectionInput".into(), DataValue::Num(f64::from(e.required_direction_input)));
    o.insert("AttackMontage".into(), DataValue::Str(e.attack_montage.clone()));
    if let Some(slot) = e.ability_slot {
        o.insert("AbilitySlot".into(), DataValue::Num(f64::from(slot)));
    }
    o.insert("DisplayName".into(), e.display_name.as_ref().map_or(DataValue::Null, |s| DataValue::Str(s.clone())));
    o.insert(
        "Conditions".into(),
        DataValue::Arr(
            e.conditions.iter().map(|c| c.as_ref().map_or(DataValue::Null, |s| DataValue::Str(s.clone()))).collect(),
        ),
    );
    o.insert("AllowPreAttackRotation".into(), DataValue::Bool(e.allow_pre_attack_rotation));
    DataValue::Obj(o)
}

fn sanitize_pawn_attack_tables(pawn: &mut DataProps) {
    for key in ["AttacksNormalGround", "AttacksNormalAir", "AttacksSpecialGround", "AttacksSpecialAir"] {
        let Some(val) = pawn.get(key).cloned() else { continue };
        let Ok(rows) = mvs_data::value::from_value::<Vec<AttackEntry>>(val) else { continue };
        let mut has_plain: IndexSet<(i32, i32)> = IndexSet::new();
        let mut last_idx: IndexMap<(i32, i32), usize> = IndexMap::new();
        for (i, r) in rows.iter().enumerate() {
            let k = (r.required_button_input, r.required_direction_input);
            last_idx.insert(k, i);
            if !r.conditions.iter().flatten().any(|c| is_donor_variant_cond(c)) {
                has_plain.insert(k);
            }
        }
        let mut cleaned: Vec<DataValue> = Vec::with_capacity(rows.len());
        for (i, mut r) in rows.into_iter().enumerate() {
            let k = (r.required_button_input, r.required_direction_input);
            let is_variant = r.conditions.iter().flatten().any(|c| is_donor_variant_cond(c));
            if is_variant && (has_plain.contains(&k) || last_idx.get(&k) != Some(&i)) {
                continue;
            }
            r.conditions.retain(|c| c.as_deref().is_some_and(is_universal_branch_cond));
            r.ability_slot = None;
            cleaned.push(attack_entry_to_value(&r));
        }
        pawn.insert(key.into(), DataValue::Arr(cleaned));
    }
}

/// Drops donor-specific variant rows (Shaggy Rage/Sandwich/Perk overrides) and clears donor cooldown/ability gates on
/// the 4 pawn free-attack tables and `branch_groups` so every Marceline normal and special triggers cleanly!
fn sanitize_donor_attack_tables(cd: &mut CharData) {
    sanitize_pawn_attack_tables(&mut cd.fighter.pawn);
    for (bg_name, bg) in &mut cd.fighter.branch_groups {
        let bg_air = bg_name.to_ascii_lowercase().contains("air");
        let Some(branches) = &mut bg.branches else { continue };
        let mut has_plain: IndexSet<(String, String, bool)> = IndexSet::new();
        let mut last_idx: IndexMap<(String, String, bool), usize> = IndexMap::new();
        let key_of = |br: &mvs_data::fighter::Branch| -> (String, String, bool) {
            let air = br.conditions.iter().flatten().any(|c| c.to_ascii_lowercase().contains("air"))
                || (!br.conditions.iter().flatten().any(|c| c.to_ascii_lowercase().contains("ground")) && bg_air);
            (br.button.clone(), br.direction.clone(), air)
        };
        for (i, br) in branches.iter().enumerate() {
            let k = key_of(br);
            last_idx.insert(k.clone(), i);
            if !br.conditions.iter().flatten().any(|c| is_donor_variant_cond(c)) {
                has_plain.insert(k);
            }
        }
        let mut kept = Vec::with_capacity(branches.len());
        for (i, mut br) in std::mem::take(branches).into_iter().enumerate() {
            let k = key_of(&br);
            let is_variant = br.conditions.iter().flatten().any(|c| is_donor_variant_cond(c));
            if is_variant && (has_plain.contains(&k) || last_idx.get(&k) != Some(&i)) {
                continue;
            }
            br.conditions.retain(|c| c.as_deref().is_some_and(is_universal_branch_cond));
            br.ability_slot = None;
            kept.push(br);
        }
        *branches = kept;
    }
}

fn collect_pawn_attack_slots(pawn: &DataProps, slots: &mut IndexMap<String, MoveSlot>) {
    for (key, is_air, default_btn) in [
        ("AttacksNormalGround", false, "Attack"),
        ("AttacksNormalAir", true, "Attack"),
        ("AttacksSpecialGround", false, "SpecialAttack"),
        ("AttacksSpecialAir", true, "SpecialAttack"),
    ] {
        let Some(val) = pawn.get(key).cloned() else { continue };
        let Ok(rows) = mvs_data::value::from_value::<Vec<AttackEntry>>(val) else { continue };
        for r in rows {
            if r.attack_montage.is_empty() {
                continue;
            }
            let button = match r.required_button_input {
                0 => "Attack",
                1 => "SpecialAttack",
                _ => default_btn,
            };
            let direction = match r.required_direction_input {
                0 => "Up",
                1 => "Down",
                2 | 6 | 7 => "Forward",
                3 | 8 | 9 => "Back",
                _ => "Neutral",
            };
            slots.entry(r.attack_montage).or_insert_with(|| MoveSlot {
                is_air,
                button: button.into(),
                direction: direction.into(),
                combo_step: 1,
            });
        }
    }
}

fn collect_branch_move_slots(cd: &CharData) -> IndexMap<String, MoveSlot> {
    let mut slots: IndexMap<String, MoveSlot> = IndexMap::new();
    // Scan the 4 pawn free-attack tables FIRST so Ground/Air Specials (e.g. Shaggy_GrabSandwich, Shaggy_Charge,
    // Shaggy_Air_Fall_Smash) that don't appear in branch_groups ALWAYS get their exact (air, button, direction) slot!
    collect_pawn_attack_slots(&cd.fighter.pawn, &mut slots);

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
                let want_sub = needle.contains("intro")
                    || needle.contains("end")
                    || needle.contains("land")
                    || needle.contains("outro");
                if !want_sub
                    && let Some(m) = montages.iter().find(|m| {
                        let low = m.asset_name.to_ascii_lowercase();
                        !is_banned_dash_attack(&low)
                            && low.contains(needle)
                            && !low.contains("_intro")
                            && !low.contains("_end")
                            && !low.contains("_land")
                            && !low.contains("_outro")
                    })
                {
                    return Some(m);
                }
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
                    &["air_special_up_montage", "air_special_up", "special_air_up", "attack_special_up", "special_up"]
                } else if is_down {
                    &[
                        "air_special_down_montage",
                        "air_special_down",
                        "special_air_down",
                        "attack_special_down",
                        "special_down",
                    ]
                } else if is_side {
                    &["air_special_forward_montage", "air_special_forward", "air_special_side", "special_forward"]
                } else {
                    // Official MultiVersus Air Neutral Special = "Stake Throw".
                    &[
                        "attack_air_neutral",
                        "air_neutral_special",
                        "air_special_neutral",
                        "special_neutral",
                        "neutral_special",
                        "special",
                    ]
                }
            } else if is_up {
                &["attack_special_up_montage", "attack_special_up", "special_up"]
            } else if is_down {
                &["attack_special_down_montage", "attack_special_down", "special_down"]
            } else if is_side {
                &["attack_special_forward_montage", "attack_special_forward", "special_forward"]
            } else {
                &[
                    "attack_special_forward_intro",
                    "attack_special_neutral",
                    "neutral_special",
                    "special_neutral",
                    "stance",
                    "strum",
                    "air_neutral_special",
                    "taunt_guitar",
                    "special",
                ]
            };
            if let Some(m) = find_exact(prefs) {
                return Some(m);
            }
        } else if is_attack && !sl.is_air {
            if is_side || sl.combo_step >= 2 {
                // Official MultiVersus Ground Side Attack = 2-hit "Slash and Rock" (Axe Swipe -> Bass Strum).
                let target = match sl.combo_step {
                    1 => find_exact(&[
                        "attack_combo_02",
                        "attack_combo2",
                        "attack_combo1",
                        "attack_forward",
                        "attack_side",
                    ]),
                    _ => find_exact(&["attack_combo_03", "attack_combo3", "attack_combo_02", "attack_forward"]),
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
                // Official MultiVersus Air Neutral Attack = "Rock Out!".
                if let Some(m) = find_exact(&["air_neutral_special", "attack_air_neutral"]) {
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
    skeleton_meta: &IndexMap<String, UeReferenceSkeleton>,
    mesh_meta: &IndexMap<String, UeSkeletalMesh>,
    animations: &IndexMap<String, Vec<u8>>,
    anim_metas: &[ConvertedAnimMeta],
    decoded_montages: &[DecodedMontage],
    vfx: &BaseVfxPalette,
) -> PatchSummary {
    let mut summary = PatchSummary::default();
    cd.key = char_key.to_owned();
    // Use generic NO_HOOKS + CUSTOM_GENERIC curve-driven face hook instead of Shaggy's hooks.
    cd.custom = Some(CustomCharMeta { base_hooks: None, base_render: None, source: Some("relaunch".into()) });
    cd.def.rock = false;
    sanitize_donor_attack_tables(cd);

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
    let body_mesh = mesh_meta.get(default_body_mesh);
    let body_bones = body_mesh.map_or(0, |m| m.ref_skeleton.bones.len());
    cd.fighter.skin.name = def_skin.asset_name.clone();
    cd.fighter.skin.mesh = body_name.clone();
    cd.fighter.skin.sub_meshes.clear();
    cd.fighter.skin.prop_meshes = None;
    cd.def.sub_meshes.clear();
    cd.def.sub_hidden.clear();

    // Remove donor's SkeletalMeshComponents that belonged to donor submeshes so they don't collide.
    cd.fighter.components.pawn.retain(|_, c| c.ty != "SkeletalMeshComponent");

    // Register ONLY bone-count-compatible submeshes on the primary body skeleton (excludes 440-bone Bat/Wings).
    // Keep default `eyes` + `browsSmall` visible (`PrimaryMesh`), while starting alt face layers (`eyesSlits`,
    // `eyesLarge`, `browsMed`, `browsLarge`, `browLine*`, `teeth*`, `fangs`) and `Guitar` HIDDEN in `sub_hidden`
    // so she never stacks 11 face layers or drags the Axe Bass on the floor at idle!
    let mut guitar_sub_key: Option<String> = None;
    let mut guitar_mesh_path: Option<String> = None;
    let mut speaker_sub_key: Option<String> = None;
    for (sub_key, (sub_path, _)) in &def_skin.sub_meshes {
        if !is_body_compatible_submesh(sub_key, sub_path, body_bones, mesh_meta) {
            continue;
        }
        let short = asset_short(sub_path).to_owned();
        let tag_lc = sub_key.to_ascii_lowercase();
        let hidden = starts_hidden_submesh(sub_key, sub_path);
        if guitar_sub_key.is_none() && (tag_lc.contains("guitar") || tag_lc.contains("bass") || tag_lc.contains("axe"))
        {
            guitar_sub_key = Some(tag_lc.clone());
            guitar_mesh_path = Some(sub_path.clone());
        }
        if speaker_sub_key.is_none() && (tag_lc.contains("speaker") || tag_lc.contains("amp")) {
            speaker_sub_key = Some(tag_lc.clone());
        }
        cd.fighter.skin.sub_meshes.push(SubMesh {
            key: sub_key.to_owned(),
            mesh: short.clone(),
            path: Some(sub_path.to_owned()),
            tags: Vec::new(),
        });
        if !cd.def.sub_meshes.contains(&tag_lc) {
            cd.def.sub_meshes.push(tag_lc.clone());
        }
        if hidden && !cd.def.sub_hidden.contains(&tag_lc) {
            cd.def.sub_hidden.push(tag_lc);
        }
        let mut tags = vec![DataValue::Str(sub_key.to_owned())];
        if !hidden {
            tags.push(DataValue::Str("PrimaryMesh".into()));
        }
        let mut p = DataProps::new();
        p.insert("SkeletalMesh".into(), DataValue::Str(short));
        p.insert("ComponentTags".into(), DataValue::Arr(tags));
        cd.fighter.components.pawn.insert(
            format!("SubMesh_{sub_key}"),
            Component { ty: "SkeletalMeshComponent".into(), p: DataValue::Obj(p), socket: None },
        );
    }
    if speaker_sub_key.is_none()
        && let Some(sp_path) = mesh_meta.iter().find_map(|(p, m)| {
            let sl = asset_short(p).to_ascii_lowercase();
            (sl.contains("speaker") && !m.lods.is_empty() && body_bones > 0 && m.ref_skeleton.bones.len() == body_bones)
                .then_some(p)
        })
    {
        let short = asset_short(sp_path).to_owned();
        speaker_sub_key = Some("speaker".into());
        cd.fighter.skin.sub_meshes.push(SubMesh {
            key: "Speaker".into(),
            mesh: short.clone(),
            path: Some(sp_path.clone()),
            tags: Vec::new(),
        });
        if !cd.def.sub_meshes.iter().any(|s| s == "speaker") {
            cd.def.sub_meshes.push("speaker".into());
        }
        if !cd.def.sub_hidden.iter().any(|s| s == "speaker") {
            cd.def.sub_hidden.push("speaker".into());
        }
        let mut p = DataProps::new();
        p.insert("SkeletalMesh".into(), DataValue::Str(short));
        p.insert("ComponentTags".into(), DataValue::Arr(vec![DataValue::Str("Speaker".into())]));
        cd.fighter.components.pawn.insert(
            "SubMesh_Speaker".into(),
            Component { ty: "SkeletalMeshComponent".into(), p: DataValue::Obj(p), socket: None },
        );
    }

    // Locate separate-skeleton Bat/Demon form meshes (440-bone), Bat animations, and Stake/Amp meshes.
    let bat_mesh_path = def_skin
        .sub_meshes
        .iter()
        .find(|(k, (p, _))| {
            let kl = k.to_ascii_lowercase();
            let pl = p.to_ascii_lowercase();
            kl.contains("bat") || pl.contains("_b_skelmesh")
        })
        .map(|(_, (p, _))| p.clone())
        .or_else(|| mesh_meta.keys().find(|p| p.to_ascii_lowercase().contains("_b_skelmesh")).cloned());
    let wings_mesh_path = def_skin
        .sub_meshes
        .iter()
        .find(|(k, (p, _))| k.to_ascii_lowercase().contains("wings") || p.to_ascii_lowercase().contains("_wings_"))
        .map(|(_, (p, _))| p.clone())
        .or_else(|| mesh_meta.keys().find(|p| p.to_ascii_lowercase().contains("_wings_")).cloned());
    let bat_bones = bat_mesh_path.as_deref().and_then(|p| mesh_meta.get(p)).map_or(0, |m| m.ref_skeleton.bones.len());
    let bat_skel_paths: IndexSet<String> = skeleton_meta
        .iter()
        .filter(|(_, sk)| bat_bones > 0 && sk.bones.len() != body_bones && sk.bones.len().abs_diff(bat_bones) <= 32)
        .map(|(p, _)| p.to_ascii_lowercase())
        .collect();
    let bat_anims: Vec<String> = anim_metas
        .iter()
        .filter(|a| {
            a.skeleton.as_deref().is_some_and(|s| bat_skel_paths.contains(&s.to_ascii_lowercase()))
                || a.asset_name.to_ascii_lowercase().contains("_b_")
        })
        .map(|a| a.asset_name.clone())
        .collect();
    let bat_mesh_short = bat_mesh_path.as_deref().map(|p| asset_short(p).to_owned());
    let wings_mesh_short = wings_mesh_path.as_deref().map(|p| asset_short(p).to_owned());

    let skin_body_meshes: IndexSet<String> = skins
        .iter()
        .flat_map(|s| {
            s.sub_meshes
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("body"))
                .map(|(_, (p, _))| p.to_ascii_lowercase())
                .chain(s.mesh_override.iter().map(|p| p.to_ascii_lowercase()))
        })
        .collect();
    let prop_meshes: Vec<&String> = mesh_meta
        .keys()
        .filter(|p| {
            let l = p.to_ascii_lowercase();
            let short = asset_short(p).to_ascii_lowercase();
            *p != default_body_mesh
                && !skin_body_meshes.contains(&l)
                && !short.contains("_b_skelmesh")
                && !short.contains("_bat_skelmesh")
                && !short.contains("_wings_")
                && !short.contains("core")
                && !short.contains("eyes")
                && !short.contains("brow")
                && !short.contains("teeth")
                && !short.contains("fang")
                && mesh_meta.get(*p).is_some_and(|m| !m.lods.is_empty())
        })
        .collect();
    let pick_prop_path = |tokens: &[&str]| -> Option<String> {
        for tok in tokens {
            if let Some(p) = prop_meshes.iter().find(|p| p.to_ascii_lowercase().contains(tok)) {
                return Some((*p).clone());
            }
        }
        None
    };
    let fallback_prop_path = prop_meshes
        .iter()
        .find(|p| !p.to_ascii_lowercase().contains("bass") && !p.to_ascii_lowercase().contains("guitar"))
        .or_else(|| prop_meshes.first())
        .map(|p| (*p).clone())
        .or_else(|| guitar_mesh_path.clone())
        .unwrap_or_else(|| default_body_mesh.to_owned());
    let stake1_mesh_path = pick_prop_path(&["stake1", "stake_1", "stake", "wood", "spear", "dagger", "spike", "proj"]);
    let stake2_mesh_path = pick_prop_path(&["stake2", "stake_2"]).or_else(|| stake1_mesh_path.clone());
    let stake_proj_path = stake1_mesh_path.clone().unwrap_or_else(|| fallback_prop_path.clone());
    let amp_proj_path = pick_prop_path(&["amp", "speaker", "note", "music", "mic", "bass", "guitar"])
        .unwrap_or_else(|| stake_proj_path.clone());
    let stake1_mesh_short = stake1_mesh_path.as_deref().map(|p| asset_short(p).to_owned());
    let stake2_mesh_short = stake2_mesh_path.as_deref().map(|p| asset_short(p).to_owned());
    let stake_mesh_short = asset_short(&stake_proj_path).to_owned();
    let amp_mesh_short = asset_short(&amp_proj_path).to_owned();

    summary.bat_mesh.clone_from(&bat_mesh_short);
    summary.wings_mesh.clone_from(&wings_mesh_short);
    summary.bat_anims.clone_from(&bat_anims);
    summary.stake_mesh = Some(stake_mesh_short.clone());
    summary.amp_mesh = Some(amp_mesh_short.clone());

    // Register native Comp_HoldCharge so Stake Throw saves charge across jump/dodge cancels (`0.60s` full pack
    // matches Stake Throw's `0.66s` charge window so holding to the end banks 100% `AtMaxCharge`).
    let mut charge_row = DataProps::new();
    charge_row.insert("Key".into(), DataValue::Num(0.0));
    charge_row.insert("Value".into(), DataValue::Num(0.60));
    let mut hc_props = DataProps::new();
    hc_props.insert("ChargePack".into(), DataValue::Arr(vec![DataValue::Obj(charge_row)]));
    hc_props.insert("ChargeMultiplier".into(), DataValue::Num(1.0));
    cd.fighter.components.pawn.insert(
        "Comp_HoldCharge_GEN_VARIABLE".into(),
        Component { ty: "Comp_HoldCharge_C".into(), p: DataValue::Obj(hc_props), socket: None },
    );

    // Register CustomProjectileA_C (Stake Throw: PCA-aligned ~115 cm wooden stake + subtle smoke trail, aims down velocity!)
    // and CustomProjectileB_C (Dark Wind Tornado: real swirling Tornado ParticleSystem VFX, no speaker box!).
    let actor_defs = cd.fighter.actors.get_or_insert_with(IndexMap::new);
    actor_defs.insert(
        "CustomProjectileA_C".into(),
        build_custom_projectile_def(
            Some(&stake_mesh_short),
            mesh_meta.get(&stake_proj_path),
            vfx.trail.as_deref(),
            0.75,
            5.0,
            1150.0,
            11.5,
            (0.76, -0.65),
            48.0,
            0.04,
            2.0,
            true,
            115.0,
            true,
            true,
            vfx.hit_normal.as_deref(),
        ),
    );
    let tornado_mesh = if vfx.tornado.is_some() { None } else { Some(amp_mesh_short.as_str()) };
    actor_defs.insert(
        "CustomProjectileB_C".into(),
        build_custom_projectile_def(
            tornado_mesh,
            tornado_mesh.and_then(|_| mesh_meta.get(&amp_proj_path)),
            vfx.tornado.as_deref(),
            1.45,
            8.0,
            1450.0,
            14.5,
            (0.88, 0.47),
            68.0,
            0.0,
            2.4,
            false,
            85.0,
            false,
            false,
            vfx.hit_big.as_deref(),
        ),
    );

    // Register all converted meshes in paths.meshes so mvs-view resolves them cleanly.
    cd.fighter.paths.meshes.clear();
    for path in mesh_meta.keys() {
        cd.fighter.paths.meshes.insert(asset_short(path).to_owned(), path.clone());
    }
    cd.fighter.paths.meshes.insert(body_name, default_body_mesh.to_owned());

    let anim_len_by_name: IndexMap<&str, f64> = anim_metas.iter().map(|a| (a.asset_name.as_str(), a.length)).collect();

    // Filter locomotion candidates to body-skeleton clips so 440-bone Bat animations never get bound to human idle/run!
    let body_anim_metas: Vec<&ConvertedAnimMeta> = anim_metas
        .iter()
        .filter(|a| !a.skeleton.as_deref().is_some_and(|s| bat_skel_paths.contains(&s.to_ascii_lowercase())))
        .collect();
    let body_anims_owned: Vec<ConvertedAnimMeta> = body_anim_metas
        .iter()
        .map(|a| ConvertedAnimMeta {
            object_path: a.object_path.clone(),
            asset_name: a.asset_name.clone(),
            length: a.length,
            skeleton: a.skeleton.clone(),
        })
        .collect();
    let loco_pool = if body_anims_owned.is_empty() { anim_metas } else { &body_anims_owned };

    // Remap every animation clip in paths.clips to the Relaunch character's best-matching converted MVA3 sequence
    // so her skeleton never samples the donor's animations.
    let mut donor_clip_to_new: IndexMap<String, String> = IndexMap::new();
    if !loco_pool.is_empty() {
        let fallback_idle = pick_best_anim(loco_pool, "standing_idle");
        for (clip_name, clip_path) in cd.fighter.paths.clips.iter_mut() {
            let best = pick_best_anim(loco_pool, clip_name).or(fallback_idle).unwrap_or(&loco_pool[0]);
            *clip_path = best.object_path.clone();
            donor_clip_to_new.insert(clip_name.clone(), best.asset_name.clone());
        }
        for a in anim_metas {
            cd.fighter.paths.clips.insert(a.asset_name.clone(), a.object_path.clone());
        }

        // Clear donor alternate AnimSets and extra locomotion overrides so only our remapped AnimSet runs.
        cd.def.anim_sets = None;
        cd.fighter.anim_sets = None;
        cd.def.anim.run_stop2 = None;
        cd.def_extra.anim.edge_idle = None;
        cd.def_extra.anim.crouch_run = None;

        // Explicitly bind `cd.def.anim` locomotion clips to exact Relaunch `Nav_*` and `HR_*` sequences!
        let find_anim = |needles: &[&str]| -> Option<String> {
            for needle in needles {
                if let Some(a) = loco_pool.iter().find(|a| {
                    let l = a.asset_name.to_ascii_lowercase();
                    !is_banned_dash_attack(&l) && l.ends_with(needle)
                }) {
                    return Some(a.asset_name.clone());
                }
            }
            for needle in needles {
                if let Some(a) = loco_pool.iter().find(|a| {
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

    // Bind `cd.def.nav` navigation montages directly to Marceline's exact `C031_Nav_*` / `C031_Evade_*` clips.
    cd.def.nav_sets.clear();
    let mut nav_montage_clips: IndexMap<String, String> = IndexMap::new();
    let pick_nav_clip = |needles: &[&str]| -> Option<String> {
        for needle in needles {
            if let Some(a) = loco_pool.iter().find(|a| a.asset_name.to_ascii_lowercase().ends_with(needle)) {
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
    if let Some(qdt) =
        cd.fighter.pawn.get("QuickDashTurnAnim").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_owned)
        && let Some(c) = pick_nav_clip(&["_nav_run_turn", "_nav_run"])
    {
        nav_montage_clips.insert(qdt, c);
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

    // ---- PHASE 1: Bind Nav montages & match every combat donor montage to a DecodedMontage, collecting all extra
    //      UE5 ColliderSet hitbox shapes & vacuum sockets so Phase 2 can bake Marceline's real 543-bone BoxIndex!
    let move_slots = collect_branch_move_slots(cd);
    let valid_clips: IndexSet<&str> = anim_metas.iter().map(|a| a.asset_name.as_str()).collect();
    let mut combat_bindings: Vec<(String, usize)> = Vec::new();
    let mut extra_hit_shapes: Vec<BakeShapeDef> = Vec::new();
    let mut extra_sockets: Vec<String> = Vec::new();

    if !decoded_montages.is_empty() {
        for (mname, mtg) in cd.fighter.montages.iter_mut() {
            let slot_info = move_slots.get(mname);
            let ml = mname.to_ascii_lowercase();

            let is_special_land = ml.contains("fall_smash_land") || (ml.contains("special") && ml.contains("land"));
            let inferred_nav = nav_montage_clips.get(mname).cloned().or_else(|| {
                if slot_info.is_some() || is_special_land {
                    return None;
                }
                if ml.contains("turn") {
                    pick_nav_clip(&["_nav_run_turn", "_nav_run"])
                } else if ml.contains("dash") || ml.contains("run") || ml.contains("walk") {
                    pick_nav_clip(&["_nav_run_start", "_nav_run"])
                } else if ml.contains("evade") || ml.contains("dodge") {
                    if ml.contains("air") {
                        pick_nav_clip(&["_evade_air_n", "_evade_air_f"])
                    } else {
                        pick_nav_clip(&["_evade_n", "_evade_f"])
                    }
                } else if ml.contains("wall") && ml.contains("jump") {
                    pick_nav_clip(&["_nav_wall_jump", "_nav_jump"])
                } else if ml.contains("jump") {
                    pick_nav_clip(&["_nav_jump"])
                } else if ml.contains("land") || ml.contains("recover") || ml.contains("getup") {
                    pick_nav_clip(&["_nav_idle_land", "_hr_hardland", "_nav_idle"])
                } else if ml.contains("ledge")
                    || ml.contains("crouch")
                    || ml.contains("idle")
                    || ml.contains("pickup")
                    || ml.contains("throw")
                {
                    pick_nav_clip(&["_nav_idle"])
                } else {
                    None
                }
            });
            if let Some(nav_clip) = inferred_nav {
                let clip_len = anim_len_by_name.get(nav_clip.as_str()).copied().unwrap_or(0.35).max(0.1);
                let old_len = mtg.length.max(0.05);
                let scale = clip_len / old_len;
                mtg.length = clip_len;
                for sec in &mut mtg.sections {
                    sec.t = (sec.t * scale).min((clip_len - 0.01).max(0.0));
                }
                let seg = Segment {
                    anim: nav_clip.clone(),
                    anim_type: "AnimSequence".into(),
                    start: 0.0,
                    a0: 0.0,
                    a1: clip_len,
                    rate: 1.0,
                    loops: 1.0,
                };
                let slot_name = mtg.slots.first().map_or_else(|| "DefaultSlot".into(), |s| s.slot.clone());
                mtg.slots = vec![Slot { slot: slot_name, segments: vec![seg], empty_segments: None, additive: None }];
                mtg.notifies
                    .retain(|n| is_generic_combat_notify(&n.cls) && !n.cls.to_ascii_lowercase().contains("hitframe"));
                summary.move_bindings.push(format!("[NAV] {mname} -> {nav_clip} (len={clip_len:.2}s)"));
                continue;
            }

            let src = if is_special_land {
                [
                    "air_special_down_land",
                    "special_down_land",
                    "air_special_down_end",
                    "special_down_end",
                    "special_down_outro",
                    "attack_special_down",
                ]
                .iter()
                .find_map(|needle| decoded_montages.iter().find(|m| m.asset_name.to_ascii_lowercase().contains(needle)))
                .or_else(|| pick_montage_for_slot(decoded_montages, mname, slot_info))
            } else {
                pick_montage_for_slot(decoded_montages, mname, slot_info)
            };
            let Some(src) = src else { continue };
            let Some(src_idx) = decoded_montages.iter().position(|d| std::ptr::eq(d, src)) else { continue };
            if !src.segments.iter().any(|s| valid_clips.contains(s.anim.as_str())) {
                continue;
            }
            for (hi, hb) in src.combat.hitboxes.iter().enumerate() {
                if summary.sample_hitbox_keys.is_empty() && !hb.raw_keys.is_empty() {
                    summary.sample_hitbox_keys.clone_from(&hb.raw_keys);
                }
                for c in &hb.colliders {
                    if summary.sample_colliders.len() < 8 {
                        let fields = if summary.sample_colliders.len() < 3 {
                            c.raw_fields.as_deref().map(|f| format!(" {f}")).unwrap_or_default()
                        } else {
                            String::new()
                        };
                        summary.sample_colliders.push(format!(
                            "{}(bone={:?}, end={:?}, off=({:.0},{:.0}), r={:.0}, hx={:.0}, hh={:.0}, rot={:.0}{fields})",
                            src.asset_name,
                            c.bone,
                            c.bone_end,
                            c.offset[0],
                            c.offset[2],
                            c.radius,
                            c.half_x,
                            c.half_height,
                            c.rotation_deg
                        ));
                    }
                }
                if let Some(ref v) = hb.vacuum
                    && !v.socket.is_empty()
                    && v.socket != "None"
                {
                    extra_sockets.push(v.socket.clone());
                }
                // Pre-register any concrete UE5 ColliderSet shapes under the exact same tag names Phase 3 emits.
                let _ = build_hitframe_notify(
                    &src.asset_name,
                    hi,
                    hb,
                    false,
                    HitSlotHint::default(),
                    &mut extra_hit_shapes,
                );
            }
            combat_bindings.push((mname.clone(), src_idx));
        }
    }

    // ---- PHASE 2: Bake Marceline's real 543-bone FK BoxIndex + F32s + exact curve-driven prop/form windows!
    let guitar_mesh = guitar_mesh_path.as_deref().and_then(|p| mesh_meta.get(p));
    let detected_guitar_bone = guitar_mesh.and_then(most_weighted_bone);
    let guitar_offsets = match (guitar_mesh, detected_guitar_bone.as_deref()) {
        (Some(gm), Some(gb)) => weapon_bone_local_offsets(gm, gb),
        _ => ([0.0, 0.0, 0.0], [0.0, 0.0, 50.0]),
    };

    let mut guitar_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut demon_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut wings_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut stake1_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut stake2_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut speaker_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    if let Some(bm) = body_mesh {
        // Relaunch character rigs are ~15% taller than Open Beta fighters (e.g. Shaggy): scale down to 0.85x so
        // Marceline's visual height, hurtboxes, and hitboxes match Open Beta roster proportions while boots stay flush.
        let donor_scale =
            if cd.boxes.mesh_scale.is_finite() && cd.boxes.mesh_scale > 0.1 { cd.boxes.mesh_scale } else { 1.0 };
        let m_scale = (donor_scale * 0.85).clamp(0.75, 0.90);
        cd.def.mesh_scale = m_scale;
        summary.mesh_scale = m_scale;
        let m_z = if cd.boxes.mesh_z.is_finite() { cd.boxes.mesh_z } else { -cd.def.cap_half };
        let shapes = build_default_shapes(
            &bm.ref_skeleton,
            detected_guitar_bone.as_deref(),
            guitar_offsets,
            extra_hit_shapes,
            &extra_sockets,
        );
        let clip_pairs: Vec<(String, String)> =
            anim_metas.iter().map(|a| (a.asset_name.clone(), a.object_path.clone())).collect();
        let mut baked = bake_relaunch_boxes(
            bm,
            skeleton_meta,
            animations,
            &clip_pairs,
            &shapes,
            m_scale,
            m_z,
            detected_guitar_bone.as_deref(),
        );
        // Alias donor clip names in paths.clips to their remapped Marceline BoxAnim so BoxSampler always hits.
        let fallback_ba = baked.index.anims.values().next().cloned();
        for (donor_name, new_name) in &donor_clip_to_new {
            if let Some(ba) = baked.index.anims.get(new_name).cloned().or_else(|| fallback_ba.clone()) {
                baked.index.anims.entry(donor_name.clone()).or_insert(ba);
            }
        }
        summary.guitar_bone.clone_from(&baked.guitar_bone);
        summary.idle_guitar_pos = baked.idle_guitar_pos;
        summary.idle_guitar_scale = baked.idle_guitar_scale;
        summary.idle_hand_dist = baked.idle_hand_dist;
        summary.idle_body_height = baked.idle_body_height;
        summary.idle_arm_span = baked.idle_arm_span;
        summary.guitar_clips = baked.guitar_windows.keys().cloned().collect();
        summary.demon_clips = baked.demon_windows.keys().cloned().collect();
        summary.wings_clips = baked.wings_windows.keys().cloned().collect();
        summary.stake1_clips = baked.stake1_windows.keys().cloned().collect();
        summary.stake2_clips = baked.stake2_windows.keys().cloned().collect();
        summary.speaker_clips = baked.speaker_windows.keys().cloned().collect();
        summary.sample_curves = baked.sample_curves;
        summary.baked_shapes = baked.index.shapes.len();
        summary.baked_anims = baked.index.anims.len();
        guitar_windows = baked.guitar_windows;
        demon_windows = baked.demon_windows;
        wings_windows = baked.wings_windows;
        stake1_windows = baked.stake1_windows;
        stake2_windows = baked.stake2_windows;
        speaker_windows = baked.speaker_windows;
        cd.boxes = baked.index;
        cd.box_data = F32s(baked.data);
    }

    // ---- PHASE 3: Apply real UE5 hitboxes, movement commands, early-release + dodge-cancelable charges,
    //      crisp combo/recovery cancel windows, held-only Axe Bass, animated Bat/Demon transform, and projectiles!
    let default_branch_group = cd.fighter.branch_groups.keys().next().cloned();
    let pick_evade_branch_group = |is_air: bool| -> Option<String> {
        cd.fighter
            .branch_groups
            .iter()
            .find(|(name, bg)| {
                let nl = name.to_ascii_lowercase();
                let air_ok = if is_air { nl.contains("air") } else { !nl.contains("air") };
                air_ok
                    && (nl.contains("evade") || nl.contains("dodge"))
                    && bg
                        .branches
                        .as_deref()
                        .is_none_or(|bs| !bs.iter().any(|b| b.button.to_ascii_lowercase().contains("attack")))
            })
            .or_else(|| {
                cd.fighter.branch_groups.iter().find(|(name, _)| {
                    let nl = name.to_ascii_lowercase();
                    nl.contains("evade") || nl.contains("dodge")
                })
            })
            .map(|(k, _)| k.clone())
    };
    let gnd_evade_bg = pick_evade_branch_group(false);
    let air_evade_bg = pick_evade_branch_group(true);

    let root_vfx_bone: String =
        body_mesh.and_then(|bm| bm.ref_skeleton.bones.first().cloned()).unwrap_or_else(|| "Root".into());
    let com_vfx_bone: String = body_mesh
        .and_then(|bm| {
            bm.ref_skeleton
                .bones
                .iter()
                .find(|b| {
                    b.eq_ignore_ascii_case("fml_un_COM")
                        || b.to_ascii_lowercase().ends_with("_com")
                        || b.to_ascii_lowercase().contains("pelvis")
                })
                .cloned()
        })
        .unwrap_or_else(|| root_vfx_bone.clone());
    let wrist_bone = |exact: &[&str], contains: &[&str]| -> Option<String> {
        let bones = &body_mesh?.ref_skeleton.bones;
        find_bone_fuzzy(bones, exact, contains).map(|i| bones[i].clone())
    };
    let r_wrist_bone = wrist_bone(&["fml_un_R_wrist", "hand_r"], &["r_wrist", "r_hand"]);
    let l_wrist_bone = wrist_bone(&["fml_un_L_wrist", "hand_l"], &["l_wrist", "l_hand"]);

    let jab_step2_montage: Option<String> = move_slots
        .iter()
        .find(|(_, sl)| {
            let btn = sl.button.to_ascii_lowercase();
            !sl.is_air
                && !btn.contains("special")
                && (btn.contains("attack") || btn.contains("normal"))
                && sl.combo_step == 2
        })
        .map(|(name, _)| name.clone());

    let find_decoded_montage = |needle: &str| -> Option<&DecodedMontage> {
        decoded_montages.iter().find(|m| m.asset_name.to_ascii_lowercase().contains(needle))
    };
    let has_bass_finisher_f = find_decoded_montage("special_forward_finisher_f").is_some();
    let has_bass_finisher_u = find_decoded_montage("special_forward_finisher_u").is_some();
    let has_bass_finisher_d = find_decoded_montage("special_forward_finisher_d").is_some();

    let make_branch_row = |attack: &str, button: &str, direction: &str, allow_rot: bool| -> DataValue {
        let mut o = DataProps::new();
        o.insert("Attack".into(), DataValue::Str(attack.to_owned()));
        o.insert("Button".into(), DataValue::Str(button.to_owned()));
        o.insert("Direction".into(), DataValue::Str(direction.to_owned()));
        o.insert("Conditions".into(), DataValue::Arr(Vec::new()));
        o.insert("Priority".into(), DataValue::Num(10.0));
        o.insert("AllowPreAttackRotation".into(), DataValue::Bool(allow_rot));
        DataValue::Obj(o)
    };

    let find_valid_clip = |suffixes: &[&str]| -> Option<(String, f64)> {
        for suf in suffixes {
            if let Some(a) = anim_metas.iter().find(|a| a.asset_name.to_ascii_lowercase().ends_with(suf)) {
                return Some((a.asset_name.clone(), a.length.max(0.1)));
            }
        }
        None
    };

    let make_seg = |anim: String, start: f64, dur: f64, clip_len: f64| -> Segment {
        let rate = (clip_len / dur.max(0.08)).clamp(0.75, 2.5);
        let a1 = (dur * rate).min(clip_len).max(0.05);
        Segment { anim, anim_type: "AnimSequence".into(), start, a0: 0.0, a1, rate, loops: 1.0 }
    };

    let make_move_cmd_notify = |t: f64, dur: f64, dx: f64, dy: f64, stop_on_end: bool| -> Notify {
        let mut v = DataProps::new();
        v.insert("X".into(), DataValue::Num(dx));
        v.insert("Y".into(), DataValue::Num(dy));
        let mut p = DataProps::new();
        p.insert("MoveVector".into(), DataValue::Obj(v));
        p.insert("StopOnEnd".into(), DataValue::Bool(stop_on_end));
        // Always override both horizontal and vertical axes so horizontal Bat lunges cancel falling speed
        // and downward Elbow Drops cancel upward momentum immediately.
        p.insert("XYOverride".into(), DataValue::Bool(true));
        p.insert("ZOverride".into(), DataValue::Bool(true));
        Notify {
            cls: "AnimNotify_MoveCommand_C".into(),
            inst: None,
            t,
            dur,
            state: true,
            tick: NotifyTick::Queued,
            track: 2,
            p,
            seq: None,
            slot: None,
        }
    };
    let make_gravity_notify = |t: f64, dur: f64, scale_g: f64| -> Notify {
        let mut p = DataProps::new();
        p.insert("NewGravityScale".into(), DataValue::Num(scale_g));
        Notify {
            cls: "AnimNotify_SetGravity_C".into(),
            inst: None,
            t,
            dur,
            state: true,
            tick: NotifyTick::Queued,
            track: 3,
            p,
            seq: None,
            slot: None,
        }
    };
    let make_flying_mode_notify = |t: f64, dur: f64| -> Notify {
        Notify {
            cls: "AnimNotify_SetFlyingMoveMode_C".into(),
            inst: None,
            t,
            dur: dur.max(0.05),
            state: true,
            tick: NotifyTick::Queued,
            track: 3,
            p: DataProps::new(),
            seq: None,
            slot: None,
        }
    };
    let make_movement_stop_notify = |t: f64, dur: f64| -> Notify {
        Notify {
            cls: "AnimNotify_MovementStopAnim_C".into(),
            inst: None,
            t,
            dur: dur.max(0.05),
            state: true,
            tick: NotifyTick::Queued,
            track: 4,
            p: DataProps::new(),
            seq: None,
            slot: None,
        }
    };
    let make_camera_shake_notify = |t: f64, shake_cls: &str| -> Notify {
        let mut p = DataProps::new();
        p.insert("CameraShake".into(), DataValue::Str(shake_cls.to_owned()));
        Notify {
            cls: "AnimNotify_CameraShake_C".into(),
            inst: None,
            t,
            dur: 0.05,
            state: true,
            tick: NotifyTick::Queued,
            track: 8,
            p,
            seq: None,
            slot: None,
        }
    };
    let make_cond_section_jump_notify = |t: f64, dur: f64, single: bool, cond: &str, section: &str| -> Notify {
        let mut p = DataProps::new();
        p.insert("Conditions".into(), DataValue::Arr(vec![DataValue::Str(cond.to_owned())]));
        p.insert("JumpToSection".into(), DataValue::Str(section.to_owned()));
        Notify {
            cls: if single {
                "AnimNotify_ConditionSectionJumpSingleCheck_C".into()
            } else {
                "AnimNotify_ConditionSectionJump_C".into()
            },
            inst: None,
            t,
            dur: dur.max(0.04),
            state: true,
            tick: NotifyTick::Queued,
            track: 5,
            p,
            seq: None,
            slot: None,
        }
    };
    let make_hold_charge_notify = |t: f64, dur: f64, clear: bool, max_dmg: f64, max_kb: f64| -> Notify {
        let mut p = DataProps::new();
        p.insert("ChargeNumber".into(), DataValue::Num(0.0));
        if clear {
            p.insert("ClearCharge".into(), DataValue::Bool(true));
            p.insert("MaxDamageMultiplier".into(), DataValue::Num(max_dmg));
            p.insert("MaxKnockBackMultiplier".into(), DataValue::Num(max_kb));
        }
        Notify {
            cls: "AnimNotify_HoldChargeSet_C".into(),
            inst: None,
            t,
            dur: dur.max(0.04),
            state: true,
            tick: NotifyTick::Queued,
            track: 5,
            p,
            seq: None,
            slot: None,
        }
    };

    #[allow(clippy::too_many_arguments)]
    let make_custom_hit = |max_len: f64,
                           t: f64,
                           dur: f64,
                           dmg: f64,
                           bkb: f64,
                           kbs: f64,
                           dir: (f64, f64),
                           hp_frames: i32,
                           hitstun_mult: f64,
                           tags: &[&str],
                           vac: Option<Ue5Vacuum>,
                           hit_vfx: Option<&str>|
     -> Notify {
        let mut p = DataProps::new();
        p.insert("Damage".into(), DataValue::Num(dmg));
        p.insert("BaseKnockBack".into(), DataValue::Num(bkb));
        p.insert("KnockBackScaling".into(), DataValue::Num(kbs));
        let mut dp = DataProps::new();
        dp.insert("X".into(), DataValue::Num(dir.0));
        dp.insert("Y".into(), DataValue::Num(dir.1));
        p.insert("KnockBackDirection".into(), DataValue::Obj(dp));
        p.insert("HitReaction".into(), DataValue::Num(if bkb >= 1400.0 { 2.0 } else { 1.0 }));
        p.insert("HitPauseTime".into(), DataValue::Num(f64::from(hp_frames) / 60.0));
        p.insert("HitStunMult".into(), DataValue::Num(hitstun_mult));
        p.insert("KBI_Multiplier".into(), DataValue::Num(1.0));
        p.insert("HitEachActorOnlyOnce".into(), DataValue::Bool(true));
        p.insert("ApplyHitPauseToDamageDealer".into(), DataValue::Bool(true));
        p.insert("PlayOnHitEffects".into(), DataValue::Bool(true));
        if let Some(hv) = hit_vfx {
            p.insert("OnHitEffectOverride".into(), DataValue::Str(hv.to_owned()));
        }
        p.insert("HitBoxTags".into(), DataValue::Arr(tags.iter().map(|t| DataValue::Str((*t).into())).collect()));
        if let Some(vac) = vac {
            p.insert("VacuumKnockback".into(), DataValue::Bool(true));
            let mut vp = DataProps::new();
            vp.insert("UseVacuumKnockBack".into(), DataValue::Bool(true));
            vp.insert("VacuumStrengthAlpha".into(), DataValue::Num(vac.strength));
            vp.insert("VacuumTowardsInstigatingFighter".into(), DataValue::Bool(true));
            vp.insert("VacuumTargetSocket".into(), DataValue::Str(vac.socket));
            let mut voff = DataProps::new();
            voff.insert("X".into(), DataValue::Num(vac.offset.0));
            voff.insert("Y".into(), DataValue::Num(vac.offset.1));
            vp.insert("VacuumSocketOffset".into(), DataValue::Obj(voff));
            vp.insert("VacuumDuration".into(), DataValue::Num(vac.duration));
            p.insert("VacuumInfo".into(), DataValue::Obj(vp));
        }
        let ct = t.clamp(0.0, (max_len - 0.04).max(0.0));
        Notify {
            cls: "AnimNotify_Hitframe_C".into(),
            inst: None,
            t: ct,
            dur: dur.clamp(0.04, (max_len - ct).max(0.04)),
            state: true,
            tick: NotifyTick::Queued,
            track: 1,
            p,
            seq: None,
            slot: None,
        }
    };

    for (mname, src_idx) in combat_bindings {
        let Some(mtg) = cd.fighter.montages.get_mut(&mname) else { continue };
        let src = &decoded_montages[src_idx];
        let slot_info = move_slots.get(&mname);
        let mut usable_segs: Vec<Segment> =
            src.segments.iter().filter(|s| valid_clips.contains(s.anim.as_str())).cloned().collect();
        if usable_segs.is_empty() {
            continue;
        }

        let old_len = mtg.length.max(0.05);
        let mut raw_len = src.length.max(0.1);
        let src_low = src.asset_name.to_ascii_lowercase();
        let ml = mname.to_ascii_lowercase();
        let is_air_slot = slot_info.map_or_else(|| src_low.contains("air") || ml.contains("air"), |sl| sl.is_air);
        let is_special_slot = slot_info.is_some_and(|sl| sl.button.to_ascii_lowercase().contains("special"))
            || (slot_info.is_none() && src_low.contains("special"))
            || ml.contains("fall_smash");
        let is_attack_slot = slot_info
            .is_some_and(|sl| sl.button.to_ascii_lowercase().contains("attack") || is_special_slot)
            || !src.combat.hitboxes.is_empty()
            || ml.contains("fall_smash");
        let base_slot_hint = HitSlotHint {
            is_air: is_air_slot,
            is_special: is_special_slot,
            combo_step: slot_info.map_or(0, |sl| sl.combo_step),
            direction: slot_info.map_or("", |sl| sl.direction.as_str()),
            is_multi_hit_linker: false,
            on_hit_vfx_big: vfx.hit_big.as_deref(),
            on_hit_vfx_normal: vfx.hit_normal.as_deref(),
        };
        let dir_low = base_slot_hint.direction.to_ascii_lowercase();
        let is_up_special = is_special_slot && (dir_low.contains("up") || src_low.contains("special_up"));
        let is_down_special =
            is_special_slot && (dir_low.contains("down") || src_low.contains("special_down")) && !ml.contains("land");
        let is_gnd_neutral_special = is_special_slot
            && !is_air_slot
            && (dir_low.contains("neutral") || dir_low.is_empty() || src_low.contains("special_forward_intro"));
        // Official MultiVersus Air Neutral Special = "Stake Throw" (`C031_Attack_Air_Neutral_Montage`).
        let is_air_neutral_special = is_special_slot
            && is_air_slot
            && (dir_low.contains("neutral") || dir_low.is_empty() || src_low.contains("attack_air_neutral"));
        let is_side_special = is_special_slot
            && !is_up_special
            && !is_down_special
            && !is_gnd_neutral_special
            && !is_air_neutral_special
            && (dir_low.contains("forward")
                || dir_low.contains("side")
                || dir_low.contains("back")
                || src_low.contains("special_forward"));
        // Official MultiVersus Air Neutral Attack = "Rock Out!" (`C031_Air_Neutral_Special_Montage`).
        let is_air_neutral_atk =
            !is_special_slot && is_air_slot && (dir_low.contains("neutral") || src_low.contains("air_neutral_special"));
        let is_rock_out = is_air_neutral_atk;
        let is_stake_throw = is_air_neutral_special;
        let is_gnd_down_atk =
            !is_special_slot && !is_air_slot && (dir_low.contains("down") || src_low.contains("attack_down"));
        let is_gnd_neutral_atk =
            !is_special_slot && !is_air_slot && (dir_low.contains("neutral") || src_low.contains("attack_neutral"));
        let is_air_forward_atk = !is_special_slot
            && is_air_slot
            && (dir_low.contains("forward")
                || dir_low.contains("side")
                || dir_low.contains("back")
                || src_low.contains("air_forward"));
        let is_jab_step = !is_air_slot
            && !is_special_slot
            && (base_slot_hint.combo_step >= 1
                && (dir_low.contains("forward")
                    || dir_low.contains("side")
                    || dir_low.contains("back")
                    || src_low.contains("combo_01")
                    || src_low.contains("combo_02")
                    || src_low.contains("combo_03")
                    || src_low.contains("combo1")
                    || src_low.contains("combo2")
                    || src_low.contains("combo3")));

        // Stitch verified Relaunch multi-phase clips directly so Intro -> Dive -> Land, Stance Swap + Bass Loop,
        // Charge + Release Rock Out, Build-up + Throw Stake Throw, and Ground Down Axe Slam play full animations!
        let mut stitched_special = false;
        let mut forced_len: Option<f64> = None;
        let mut down_dive_t = 0.34_f64;
        let mut down_land_t = 1.28_f64;
        let mut custom_charge_window: Option<(f64, f64, f64)> = None; // (charge_t, release_t, pressed_btn)

        if is_down_special {
            // Authentic 3-section Flying Elbow Drop: Default (Intro) -> Dive (2x Loop, ConditionSectionJump on
            // PlayerOnGroundCondition_C -> Land) -> Land (full heavy Impact & grounded recovery)!
            let intro = if is_air_slot {
                find_valid_clip(&["_attack_special_air_down_intro", "_attack_special_down_intro"])
            } else {
                find_valid_clip(&["_attack_special_down_intro"])
            };
            let loop_c = find_valid_clip(&["_attack_special_down_loop"]);
            let hit_c = find_valid_clip(&["_attack_special_down_hit"]);
            if let (Some((ic, il)), Some((lc, ll)), Some((hc, hl))) = (intro, loop_c, hit_c) {
                down_dive_t = if is_air_slot { 0.28 } else { 0.34 };
                let loop_dur = 0.47;
                down_land_t = down_dive_t + loop_dur * 2.0;
                let land_dur = 0.60;
                let total_len = down_land_t + land_dur;
                usable_segs = vec![
                    make_seg(ic, 0.0, down_dive_t, il),
                    make_seg(lc.clone(), down_dive_t, loop_dur, ll),
                    make_seg(lc, down_dive_t + loop_dur, loop_dur, ll),
                    make_seg(hc, down_land_t, land_dur, hl),
                ];
                forced_len = Some(total_len);
                raw_len = total_len;
                stitched_special = true;
            }
        } else if is_side_special && is_air_slot {
            let intro = find_valid_clip(&["_attack_air_special_forward_intro"]);
            let hit_c = find_valid_clip(&["_attack_air_special_forward_hit"]);
            if let (Some((ic, il)), Some((hc, hl))) = (intro, hit_c) {
                usable_segs = vec![make_seg(ic, 0.0, 0.46, il), make_seg(hc, 0.46, 0.66, hl)];
                forced_len = Some(1.12);
                raw_len = 1.12;
                stitched_special = true;
            }
        } else if is_side_special && !is_air_slot {
            // Keep Dark Wind's exact wing-flap timing + let the ending transform-back animation finish smoothly!
            if let Some((fc, fl)) = find_valid_clip(&["_attack_special_forward"]) {
                let len = fl.clamp(1.16, 1.40);
                usable_segs = vec![make_seg(fc, 0.0, len, fl)];
                forced_len = Some(len);
                raw_len = len;
                stitched_special = true;
            }
        } else if is_up_special {
            let clip = if is_air_slot {
                find_valid_clip(&["_attack_air_special_up", "_attack_special_up"])
            } else {
                find_valid_clip(&["_attack_special_up", "_attack_air_special_up"])
            };
            if let Some((uc, ul)) = clip {
                let len = ul.clamp(0.84, 1.02);
                usable_segs = vec![make_seg(uc, 0.0, len, ul)];
                forced_len = Some(len);
                raw_len = len;
                stitched_special = true;
            }
        } else if is_gnd_neutral_special {
            // Ground Neutral Special ("Stance Swap"): Intro + 2x Bass Stance Loop so the player has plenty of
            // comfortable stance hold time (~1.45s) to pick Forward / Up / Down Bass Finisher!
            let intro = find_valid_clip(&["_attack_special_neutral_intro", "_attack_special_forward_intro"]);
            let loop_c = find_valid_clip(&["_attack_special_forward_loop"]);
            if let (Some((ic, il)), Some((lc, ll))) = (intro, loop_c) {
                usable_segs = vec![
                    make_seg(ic, 0.0, 0.44, il),
                    make_seg(lc.clone(), 0.44, 0.64, ll),
                    make_seg(lc, 1.08, 0.64, ll),
                ];
                forced_len = Some(1.72);
                raw_len = 1.72;
                stitched_special = true;
            } else {
                forced_len = Some(1.60);
                raw_len = 1.60;
            }
        } else if is_rock_out {
            // Air Neutral Attack ("Rock Out!"): a short Charge clip, then the strum of the Release clip played a little
            // fast with its slow return-to-idle tail cut, so she is falling again ~0.3 s after the strum.
            let chg = find_valid_clip(&["_attack_air_special_neutral_charge"]);
            let rel = find_valid_clip(&["_attack_air_special_neutral_release"]);
            if let (Some((cc, cl)), Some((rc, rl))) = (chg, rel) {
                let total_len = ROCK_OUT_RELEASE_T + ROCK_OUT_RELEASE_LEN;
                let rel_seg = Segment {
                    anim: rc,
                    anim_type: "AnimSequence".into(),
                    start: ROCK_OUT_RELEASE_T,
                    a0: 0.0,
                    a1: (ROCK_OUT_RELEASE_LEN * ROCK_OUT_RELEASE_RATE).min(rl).max(0.05),
                    rate: ROCK_OUT_RELEASE_RATE,
                    loops: 1.0,
                };
                usable_segs = vec![make_seg(cc, 0.0, ROCK_OUT_RELEASE_T, cl), rel_seg];
                forced_len = Some(total_len);
                raw_len = total_len;
                stitched_special = true;
            }
            custom_charge_window = Some((ROCK_OUT_CHARGE_T, ROCK_OUT_RELEASE_T, 0.0));
        } else if is_stake_throw {
            // Air Neutral Special ("Stake Throw"): Build-up/Charge animation (0.00..0.72), then one Throw section per
            // stake count and aim (`STAKE_RELEASES`), each the same short throw, with saveable charge via
            // Comp_HoldCharge.
            let charge_end = STAKE_RELEASE_T;
            let throw_dur = STAKE_RELEASE_LEN;
            let total_len = charge_end + throw_dur * STAKE_RELEASES.len() as f64;
            let buildup_clip = find_valid_clip(&[
                "_attack_air_neutral_charge",
                "_attack_air_neutral_intro",
                "_attack_air_neutral_store",
            ])
            .or_else(|| {
                usable_segs.first().map(|s| {
                    let cl = anim_len_by_name.get(s.anim.as_str()).copied().unwrap_or(0.72).max(0.1);
                    (s.anim.clone(), cl)
                })
            })
            .or_else(|| find_valid_clip(&["_attack_air_neutral_store_grounded"]));
            let throw_seg_opt = find_valid_clip(&[
                "_attack_air_neutral_throw",
                "_attack_air_neutral_release",
                "_attack_air_neutral_fire",
                "_stake_throw",
            ])
            .map(|(tc, tl)| make_seg(tc, charge_end, throw_dur, tl))
            .or_else(|| {
                if usable_segs.len() > 1 {
                    let s = usable_segs
                        .iter()
                        .rev()
                        .find(|s| {
                            let l = s.anim.to_ascii_lowercase();
                            l.contains("throw") || l.contains("release") || l.contains("fire")
                        })
                        .or_else(|| {
                            usable_segs.iter().rev().find(|s| {
                                let l = s.anim.to_ascii_lowercase();
                                !l.contains("store") && !l.contains("charge") && !l.contains("loop")
                            })
                        })
                        .unwrap_or_else(|| usable_segs.last().expect("non-empty"));
                    let cl = anim_len_by_name.get(s.anim.as_str()).copied().unwrap_or(0.60).max(0.1);
                    Some(make_seg(s.anim.clone(), charge_end, throw_dur, cl))
                } else {
                    let mut seg = usable_segs[0].clone();
                    let clen = anim_len_by_name.get(seg.anim.as_str()).copied().unwrap_or(seg.a1).max(0.1);
                    let throw_t = src
                        .combat
                        .spawns
                        .first()
                        .map(|sp| sp.t)
                        .or_else(|| src.combat.hitboxes.first().map(|h| h.t))
                        .unwrap_or(clen * 0.35);
                    let start_off =
                        if throw_t > 0.20 { (throw_t - 0.12).clamp(0.0, (clen - 0.25).max(0.0)) } else { 0.0 };
                    let rem = (clen - start_off).max(0.1);
                    let rate = (rem / throw_dur).clamp(0.85, 2.2);
                    seg.start = charge_end;
                    seg.a0 = start_off;
                    seg.a1 = (start_off + throw_dur * rate).min(clen).max(start_off + 0.05);
                    seg.rate = rate;
                    seg.loops = 1.0;
                    Some(seg)
                }
            });
            if let (Some((bc, bl)), Some(tseg)) = (buildup_clip, throw_seg_opt) {
                let mut bseg = make_seg(bc, 0.0, charge_end, bl);
                // If single clip is reused for build-up, hold the first windup slice during Charge.
                if usable_segs.len() == 1 && bseg.anim == tseg.anim && tseg.a0 > 0.15 {
                    bseg.a0 = 0.0;
                    bseg.a1 = tseg.a0;
                    bseg.rate = (tseg.a0 / charge_end).clamp(0.35, 1.5);
                }
                usable_segs = vec![bseg];
                for k in 0..STAKE_RELEASES.len() {
                    let mut s = tseg.clone();
                    s.start = charge_end + throw_dur * k as f64;
                    usable_segs.push(s);
                }
                forced_len = Some(total_len);
                raw_len = total_len;
                stitched_special = true;
                custom_charge_window = Some((0.06, charge_end, 1.0));
            }
        } else if is_gnd_down_atk {
            // Ground Down Attack -> Chargeable Overhead Axe Down Slam using the 2nd slam animation of C031_Attack_Down!
            let charge_end = 0.52;
            let release_dur = 0.76;
            let total_len = charge_end + release_dur;
            let base_seg = if usable_segs.len() >= 2 { &usable_segs[1] } else { &usable_segs[0] };
            let clen = anim_len_by_name.get(base_seg.anim.as_str()).copied().unwrap_or(base_seg.a1).max(0.5);
            let slam_start = if usable_segs.len() >= 2 {
                base_seg.a0.clamp(0.0, (clen - 0.55).max(0.0))
            } else if src.combat.hitboxes.len() >= 2 {
                let h0_end = src.combat.hitboxes[0].t + src.combat.hitboxes[0].dur;
                (src.combat.hitboxes[1].t - 0.30).max(h0_end + 0.02).clamp(0.20, (clen - 0.55).max(0.20))
            } else if let Some(h0) = src.combat.hitboxes.first() {
                let h0_end = h0.t + h0.dur;
                (h0_end + 0.04).max(clen * 0.20).clamp(0.32, (clen - 0.65).max(0.32))
            } else {
                (clen * 0.22).clamp(0.32, (clen - 0.55).max(0.32))
            };
            let slam_peak = (slam_start + 0.22).min((clen - 0.35).max(slam_start + 0.06));
            let windup_span = (slam_peak - slam_start).max(0.06);
            let windup_seg = Segment {
                anim: base_seg.anim.clone(),
                anim_type: "AnimSequence".into(),
                start: 0.0,
                a0: slam_start,
                a1: slam_peak,
                rate: (windup_span / charge_end).clamp(0.25, 1.2),
                loops: 1.0,
            };
            let rem_span = (clen - slam_peak).max(0.15);
            let slam_rate = (rem_span.min(1.05) / release_dur).clamp(0.85, 1.65);
            let slam_seg = Segment {
                anim: base_seg.anim.clone(),
                anim_type: "AnimSequence".into(),
                start: charge_end,
                a0: slam_peak,
                a1: (slam_peak + release_dur * slam_rate).min(clen).max(slam_peak + 0.08),
                rate: slam_rate,
                loops: 1.0,
            };
            usable_segs = vec![windup_seg, slam_seg];
            forced_len = Some(total_len);
            raw_len = total_len;
            stitched_special = true;
            custom_charge_window = Some((0.10, charge_end, 0.0));
        }

        // Compute the true active combat end time while preserving smooth follow-through recovery tails!
        let first_hit_t = if stitched_special {
            f64::INFINITY
        } else {
            src.combat.hitboxes.iter().map(|h| h.t).fold(f64::INFINITY, f64::min)
        };
        let mut last_active_end = if stitched_special {
            0.0_f64
        } else {
            src.combat.hitboxes.iter().map(|h| h.t + h.dur).fold(0.0_f64, f64::max)
        };
        if !stitched_special {
            for mv in &src.combat.moves {
                last_active_end = last_active_end.max(mv.t + mv.dur);
            }
            for sp in &src.combat.spawns {
                last_active_end = last_active_end.max(sp.t + sp.dur);
            }
        }
        let mut new_len = if let Some(fl) = forced_len {
            fl
        } else if is_jab_step && base_slot_hint.combo_step == 1 {
            // 2-hit "Slash and Rock" Hit 1: keep smooth return-to-idle follow-through (cancelable early via
            // MovementStopAnim + BranchWindow so standing still never snaps back!).
            let target = if last_active_end > 0.08 { last_active_end + 0.48 } else { 0.92 };
            target.clamp(0.76, 0.98).min(raw_len)
        } else if is_jab_step && base_slot_hint.combo_step >= 2 {
            // 2-hit "Slash and Rock" Hit 2: full smooth Bass Strum follow-through (cancelable early!).
            let target = if last_active_end > 0.08 { last_active_end + 0.56 } else { 1.12 };
            target.clamp(0.88, 1.18).min(raw_len)
        } else if is_gnd_neutral_atk {
            // Ground Neutral Stake Spin: keep the full spin-out & stake-stow ending animation (cancelable early!).
            raw_len.clamp(1.30, 1.85).min(raw_len)
        } else if is_attack_slot && last_active_end > 0.05 && raw_len > last_active_end + 0.50 {
            // Preserve smooth visual follow-through (~0.38s past last active hitbox) while recovery cancel opens early.
            (last_active_end + 0.38).clamp(0.55, raw_len)
        } else if is_attack_slot && last_active_end <= 0.05 && raw_len > 1.25 {
            1.05
        } else {
            raw_len
        };
        if is_up_special {
            new_len = new_len.min(1.05);
        } else if is_side_special && !is_air_slot {
            new_len = new_len.min(1.42);
        } else if is_side_special && is_air_slot {
            new_len = new_len.min(1.18);
        }

        // Detect exact UE5 curve-driven visibility windows AFTER stitching `usable_segs`!
        let mut g_spans = map_clip_spans_to_montage(&usable_segs, &guitar_windows, new_len);
        if g_spans.is_empty()
            && (is_gnd_neutral_special
                || is_rock_out
                || is_jab_step
                || is_air_forward_atk
                || is_gnd_down_atk
                || src_low.contains("guitar")
                || src_low.contains("bass"))
        {
            g_spans.push((0.0, (new_len - 0.04).max(0.10)));
        }
        let uses_guitar = !g_spans.is_empty();
        let d_spans = map_clip_spans_to_montage(&usable_segs, &demon_windows, new_len);
        let w_spans = map_clip_spans_to_montage(&usable_segs, &wings_windows, new_len);
        let s1_spans = map_clip_spans_to_montage(&usable_segs, &stake1_windows, new_len);
        let s2_spans = map_clip_spans_to_montage(&usable_segs, &stake2_windows, new_len);
        let spk_spans = map_clip_spans_to_montage(&usable_segs, &speaker_windows, new_len);

        // Stake Throw's donor notifies fit its Default, Charge and first Release section, not the copies after it.
        let scale = if is_stake_throw && stitched_special {
            (STAKE_RELEASE_T + STAKE_RELEASE_LEN).min(new_len) / old_len
        } else {
            new_len / old_len
        };
        let is_stake_layout = is_stake_throw && stitched_special;
        mtg.length = new_len;
        mtg.rate_scale = if stitched_special { 1.0 } else { src.rate_scale };
        // Smooth blend-out back to idle/run/fall so finished attacks never snap instantaneously!
        if is_attack_slot {
            mtg.blend_out = mtg.blend_out.max(0.20);
            mtg.blend_out_trigger_time = -1.0;
        }

        // Replace ALL donor slots (e.g. Shaggy's split KickGround/KickAir tracks) with a single DefaultSlot so
        // MontagePlayer::slot_for never falls back to an unpatched secondary donor track!
        mtg.slots =
            vec![Slot { slot: "DefaultSlot".into(), segments: usable_segs, empty_segments: None, additive: None }];

        // Chargeable moves: Ground Neutral Stake Spin, Ground Up, Ground Down Axe Smash, Air Forward, Air Neutral
        // Rock Out!, and Air Neutral Special Stake Throw (with charge saving!).
        let has_ue5_charge = custom_charge_window.is_some()
            || (!is_jab_step
                && !is_special_slot
                && (!src.combat.charges.is_empty()
                    || src.sections.iter().any(|s| s.name.to_ascii_lowercase().contains("charge"))
                    || src_low.contains("charge")));

        // Strip donor-specific notifies, old hitframes, old submesh/spawner notifies, and stale charge/section-jump
        // notifies (we re-emit clean early-release + dodge-cancelable charges below whenever `has_ue5_charge` is true).
        mtg.notifies.retain(|n| {
            let nl = n.cls.to_ascii_lowercase();
            is_generic_combat_notify(&n.cls)
                && !nl.contains("hitframe")
                && !nl.contains("submesh")
                && !nl.contains("spawner")
                && !nl.contains("activatespawned")
                && !nl.contains("chargingattack")
                && !nl.contains("chargeholdui")
                && !nl.contains("holdchargeset")
                && !nl.contains("sectionjump")
                && !nl.contains("buttonhold")
                && !nl.contains("buttonpressed")
        });
        // Strip stale donor MovementStopAnim on attack slots (we emit crisp, accurately-timed recovery
        // MovementStopAnim below after the active hit!) and strip donor Shaggy abort notifies on Specials.
        if is_attack_slot {
            mtg.notifies.retain(|n| {
                let nl = n.cls.to_ascii_lowercase();
                !nl.contains("movementstopanim") && !nl.contains("crouchstopanim")
            });
        }
        if is_special_slot {
            let strip_air_gnd = is_up_special || is_down_special || is_side_special || is_stake_throw;
            mtg.notifies.retain(|n| {
                let nl = n.cls.to_ascii_lowercase();
                !strip_air_gnd
                    || (!nl.contains("offgroundstopanim")
                        && !nl.contains("aerialattack")
                        && !nl.contains("stopwalkoffedge")
                        && !nl.contains("groundattack"))
            });
        }
        // Always replace ALL donor movement/gravity/friction/air-control/flying-mode notifies on stitched specials
        // (or whenever UE5 provided moves) so donor Shaggy physics NEVER suppress Bat movement!
        if !src.combat.moves.is_empty()
            || is_air_forward_atk
            || is_up_special
            || is_down_special
            || is_side_special
            || is_stake_throw
            || is_gnd_down_atk
            || is_rock_out
        {
            mtg.notifies.retain(|n| {
                let nl = n.cls.to_ascii_lowercase();
                !nl.contains("movecommand")
                    && !nl.contains("launchself")
                    && !nl.contains("setgravity")
                    && !nl.contains("setgroundfriction")
                    && !nl.contains("setaircontrol")
                    && !nl.contains("setflyingmovemode")
                    && !nl.contains("blockfastfall")
                    && !nl.contains("retainvelocity")
            });
        }
        for n in &mut mtg.notifies {
            n.t = (n.t * scale).min((new_len - 0.01).max(0.0));
            if n.dur > 0.0 {
                n.dur = (n.dur * scale).min((new_len - n.t).max(0.01));
            }
        }

        // Wire clean Montage Sections + early-release & dodge/jump-cancelable Charge window (or 3-section Dive->Land)!
        let mut charge_release_t: Option<f64> = None;
        if is_down_special && stitched_special {
            // 3-section Flying Elbow Drop: Default (Intro) -> Dive (ConditionSectionJump on ground -> Land) -> Land!
            mtg.sections = vec![
                Section { name: "Default".into(), next: Some("Dive".into()), t: 0.0 },
                Section { name: "Dive".into(), next: Some("Land".into()), t: down_dive_t },
                Section { name: "Land".into(), next: None, t: down_land_t },
            ];
            let jump_start = if is_air_slot { down_dive_t + 0.02 } else { down_dive_t + 0.08 };
            mtg.notifies.push(make_cond_section_jump_notify(
                jump_start,
                (down_land_t - jump_start).max(0.10),
                false,
                "PlayerOnGroundCondition_C",
                "Land",
            ));
        } else if has_ue5_charge && is_attack_slot && new_len > 0.30 {
            let ue_chg = src.combat.charges.first();
            let (charge_t, release_t, pressed_btn) = if let Some((ct, rt, pb)) = custom_charge_window {
                (ct, rt, pb)
            } else {
                let ct = ue_chg
                    .map(|c| c.t)
                    .or_else(|| {
                        src.sections.iter().find(|s| s.name.to_ascii_lowercase().contains("charge")).map(|s| s.t)
                    })
                    .unwrap_or(0.06)
                    .clamp(0.03, (new_len - 0.24).max(0.03));
                let rt = if first_hit_t.is_finite() && first_hit_t > ct + 0.10 {
                    // Always land strictly BEFORE `first_hit_t` so tapping never skips Hit 1!
                    (first_hit_t - 0.05).clamp(ct + 0.08, (new_len - 0.14).max(ct + 0.08))
                } else {
                    let dur = ue_chg.map_or(0.28, |c| c.dur).clamp(0.12, 0.50);
                    (ct + dur).clamp(ct + 0.08, (new_len - 0.14).max(ct + 0.08))
                };
                (ct, rt, if is_special_slot { 1.0 } else { 0.0 })
            };
            let charge_dur = (release_t - charge_t).max(0.08);
            let max_dmg = if is_stake_throw {
                1.55
            } else if is_gnd_down_atk || is_rock_out {
                1.45
            } else {
                ue_chg.map_or(1.40, |c| c.dmg_mult)
            };
            let max_kb = if is_stake_throw {
                1.45
            } else if is_gnd_down_atk || is_rock_out {
                1.40
            } else {
                ue_chg.map_or(1.35, |c| c.kb_mult)
            };

            // Guarantee Default -> Charge -> Release (non-looping!) so releasing the button at ANY moment
            // calls `release_charge` -> `jump_to_section("Release")` and swings immediately!
            mtg.sections = vec![
                Section { name: "Default".into(), next: Some("Charge".into()), t: 0.0 },
                Section { name: "Charge".into(), next: Some("Release".into()), t: charge_t },
                Section { name: "Release".into(), next: None, t: release_t },
            ];

            // Stake Throw charge-saving via native Comp_HoldCharge:
            // - At Default (t=0.02): if a full charge was already saved earlier, jump straight to Release!
            // - During Charge: record elapsed charge into Comp_HoldCharge (saved on jump/dodge cancel!).
            // - At Release: apply + consume saved Comp_HoldCharge, then pick the Release section by the charge (1, 2
            //   or 3 stakes) and the stick (down: aimed down).
            // The hold, the consume and the picks are branching points so they run in time order inside one tick:
            // the hold's end banks the charge before the consume reads it, and the first pick that passes jumps
            // (the montage player stops at a jump), so the picks go from the most specific to the least.
            if is_stake_throw {
                mtg.notifies.push(make_cond_section_jump_notify(
                    0.02,
                    0.04,
                    true,
                    "C023A_HoldChargeFull_Condition_C",
                    "Release",
                ));
                let mut hold = make_hold_charge_notify(charge_t, charge_dur, false, max_dmg, max_kb);
                hold.tick = NotifyTick::BranchingPoint;
                mtg.notifies.push(hold);
                let mut consume = make_hold_charge_notify(release_t + 0.002, 0.04, true, max_dmg, max_kb);
                consume.tick = NotifyTick::BranchingPoint;
                mtg.notifies.push(consume);
                if is_stake_layout {
                    for (k, &(name, _, _)) in STAKE_RELEASES.iter().enumerate().skip(1) {
                        mtg.sections.push(Section {
                            name: name.into(),
                            next: None,
                            t: release_t + STAKE_RELEASE_LEN * k as f64,
                        });
                    }
                    let mut pt = release_t + 0.004;
                    for &(conds, section) in STAKE_PICKS {
                        let mut pick = make_cond_section_jump_notify(pt, 0.04, true, conds[0], section);
                        pick.p.insert(
                            "Conditions".into(),
                            DataValue::Arr(conds.iter().map(|c| DataValue::Str((*c).into())).collect()),
                        );
                        pick.tick = NotifyTick::BranchingPoint;
                        mtg.notifies.push(pick);
                        pt += 0.002;
                    }
                }
            }

            let mut cp = DataProps::new();
            cp.insert("PressedButton".into(), DataValue::Num(pressed_btn));
            cp.insert("OnlyEndOnNotifyEnd".into(), DataValue::Bool(false));
            cp.insert("MontageSectionOveride".into(), DataValue::Str("Release".into()));
            cp.insert("MaxDamageMultiplier".into(), DataValue::Num(max_dmg));
            cp.insert("MaxKnockBackMultiplier".into(), DataValue::Num(max_kb));
            cp.insert("MaxBuffStackMultiplier".into(), DataValue::Num(1.0));
            cp.insert("ModifyMontageWithChargeMultiplier".into(), DataValue::Bool(false));
            mtg.notifies.push(Notify {
                cls: "AnimNotify_ChargingAttack_C".into(),
                inst: None,
                t: charge_t,
                dur: charge_dur,
                state: true,
                tick: NotifyTick::Queued,
                track: 5,
                p: cp,
                seq: None,
                slot: None,
            });

            let mut hp = DataProps::new();
            hp.insert("Use Charge Multiplier".into(), DataValue::Bool(false));
            mtg.notifies.push(Notify {
                cls: "AnimNotify_ChargeHoldUI_C".into(),
                inst: None,
                t: charge_t,
                dur: charge_dur,
                state: true,
                tick: NotifyTick::Queued,
                track: 5,
                p: hp,
                seq: None,
                slot: None,
            });

            // Clean attached charge glow VFX while holding charge.
            if let Some(ref chg_vfx) = vfx.charge {
                mtg.notifies.push(build_play_vfx_notify(
                    chg_vfx,
                    &com_vfx_bone,
                    charge_t,
                    charge_dur,
                    [0.0, 0.0, 0.0],
                    0.85,
                    true,
                ));
            }

            // Allow dodge-canceling (and jump-canceling on Stake Throw to save charge!) out of Charge!
            if let Some(ebg) = if is_air_slot { &air_evade_bg } else { &gnd_evade_bg } {
                let mut bp = DataProps::new();
                bp.insert("BranchGroups".into(), DataValue::Arr(vec![DataValue::Str(ebg.clone())]));
                bp.insert("CanBranchToEvade".into(), DataValue::Bool(true));
                if is_stake_throw {
                    bp.insert("CanBranchToJump".into(), DataValue::Bool(true));
                }
                bp.insert("Immediate".into(), DataValue::Bool(true));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_BranchWindow_C".into(),
                    inst: None,
                    t: charge_t,
                    dur: charge_dur,
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 4,
                    p: bp,
                    seq: None,
                    slot: None,
                });
            }
            charge_release_t = Some(release_t);
        } else {
            // Non-charge move: never keep a donor self-looping Charge section (like Shaggy_Charge_Montage)!
            mtg.sections = vec![Section { name: "Default".into(), next: None, t: 0.0 }];
        }
        let has_charge_wired = charge_release_t.is_some();

        // 1. Emit Hitframes!
        let mut unused_shapes = Vec::new();
        let mut hit_count = 0usize;
        let mut first_hit_summary = String::new();
        let mut actual_first_hit = f64::INFINITY;
        let mut actual_last_hit_end = 0.0_f64;

        let mut push_hit = |notifies: &mut Vec<Notify>, n: Notify, col_cnt: usize| {
            if hit_count == 0 {
                actual_first_hit = n.t;
                let d = n.p.get("Damage").and_then(DataValue::as_f64).unwrap_or(0.0);
                let b = n.p.get("BaseKnockBack").and_then(DataValue::as_f64).unwrap_or(0.0);
                let s = n.p.get("KnockBackScaling").and_then(DataValue::as_f64).unwrap_or(0.0);
                let dx =
                    n.p.get("KnockBackDirection")
                        .and_then(DataValue::as_obj)
                        .and_then(|o| o.get("X"))
                        .and_then(DataValue::as_f64)
                        .unwrap_or(0.0);
                let dy =
                    n.p.get("KnockBackDirection")
                        .and_then(DataValue::as_obj)
                        .and_then(|o| o.get("Y"))
                        .and_then(DataValue::as_f64)
                        .unwrap_or(0.0);
                first_hit_summary = format!(" dmg={d:.1} kb={b:.0}/{s:.1} dir=({dx:.2},{dy:.2}) col={col_cnt}");
            }
            actual_last_hit_end = actual_last_hit_end.max(n.t + n.dur);
            notifies.push(n);
            hit_count += 1;
        };

        if is_attack_slot {
            if is_side_special && is_air_slot {
                // "Grab and Slap" Command Grab: Root-anchored Bat catch + strong horizontal drag -> heavy Bat Slap!
                let grab_hit = make_custom_hit(
                    new_len,
                    0.08,
                    0.34,
                    3.5,
                    85.0,
                    0.1,
                    (0.98, 0.14),
                    3,
                    2.25,
                    &["BatFrontHitBox", "BatBodyHitBox"],
                    Some(Ue5Vacuum {
                        socket: "BatVacuumFront".into(),
                        offset: (0.0, 0.0),
                        duration: 0.34,
                        strength: 0.98,
                    }),
                    vfx.hit_normal.as_deref(),
                );
                let slap_hit = make_custom_hit(
                    new_len,
                    0.48,
                    0.20,
                    10.0,
                    1850.0,
                    19.0,
                    (0.94, 0.34),
                    10,
                    1.20,
                    &["BatFrontHitBox", "BatBodyHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                );
                push_hit(&mut mtg.notifies, grab_hit, 2);
                push_hit(&mut mtg.notifies, slap_hit, 2);
            } else if is_down_special {
                // Authentic "Flying Elbow Drop":
                // - Dive section (`down_dive_t..down_land_t`): tight diving elbow hitbox on BatDownHitBox + BatBodyHitBox
                //   that drags hit enemies straight down into the ground impact!
                // - Land section (`down_land_t..`): wide, flat floor-level shockwave (`BatSlamHitBox`) on floor contact!
                let dive_hit = make_custom_hit(
                    new_len,
                    down_dive_t + 0.02,
                    (down_land_t - down_dive_t - 0.04).max(0.20),
                    5.5,
                    220.0,
                    0.25,
                    (0.20, -0.98),
                    5,
                    1.90,
                    &["BatDownHitBox", "BatBodyHitBox"],
                    Some(Ue5Vacuum {
                        socket: "BatVacuumDown".into(),
                        offset: (0.0, 0.0),
                        duration: 0.24,
                        strength: 0.92,
                    }),
                    vfx.hit_normal.as_deref(),
                );
                let slam_hit = make_custom_hit(
                    new_len,
                    down_land_t + 0.01,
                    0.16,
                    10.5,
                    1750.0,
                    18.5,
                    (0.58, 0.81),
                    10,
                    1.20,
                    &["BatSlamHitBox", "BatDownHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                );
                push_hit(&mut mtg.notifies, dive_hit, 2);
                push_hit(&mut mtg.notifies, slam_hit, 4);
            } else if is_side_special && !is_air_slot {
                // "Dark Wind": Root-anchored Bat wing flap + delayed Tornado projectile (spawned at wing flap).
                let flap = make_custom_hit(
                    new_len,
                    0.26,
                    0.32,
                    7.5,
                    1400.0,
                    14.0,
                    (0.88, 0.47),
                    7,
                    1.10,
                    &["BatFrontHitBox", "BatBodyHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                );
                push_hit(&mut mtg.notifies, flap, 2);
            } else if is_up_special {
                // "To the Skies": 2-hit rising Bat wing flap on Root-anchored hitboxes!
                let scoop = make_custom_hit(
                    new_len,
                    0.06,
                    0.18,
                    3.5,
                    160.0,
                    0.20,
                    (0.15, 0.99),
                    3,
                    2.05,
                    &["BatBodyHitBox", "BatUpHitBox"],
                    Some(Ue5Vacuum {
                        socket: "BatVacuumUp".into(),
                        offset: (0.0, 0.0),
                        duration: 0.22,
                        strength: 0.95,
                    }),
                    vfx.hit_normal.as_deref(),
                );
                let rise_ko = make_custom_hit(
                    new_len,
                    0.26,
                    0.22,
                    9.0,
                    1750.0,
                    18.5,
                    (0.18, 0.98),
                    9,
                    1.15,
                    &["BatUpHitBox", "BatBodyHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                );
                push_hit(&mut mtg.notifies, scoop, 2);
                push_hit(&mut mtg.notifies, rise_ko, 2);
            } else if is_gnd_neutral_special {
                // "Stance Swap": Axe Bass hook that pulls enemies in for directional Bass Finishers (F/U/D)!
                let hook = make_custom_hit(
                    new_len,
                    0.16,
                    0.24,
                    5.0,
                    180.0,
                    0.25,
                    (0.94, 0.25),
                    5,
                    2.10,
                    &["GuitarHitBox", "WideSpinHitBox", "FrontSweepHitBox"],
                    Some(Ue5Vacuum {
                        socket: "VacuumFront".into(),
                        offset: (0.0, 0.0),
                        duration: 0.26,
                        strength: 0.94,
                    }),
                    vfx.hit_normal.as_deref(),
                );
                push_hit(&mut mtg.notifies, hook, 3);
            } else if is_gnd_down_atk {
                // Chargeable Overhead Axe Down Slam smash attack!
                let rel_t = charge_release_t.unwrap_or(0.52);
                let smash = make_custom_hit(
                    new_len,
                    rel_t + 0.05,
                    0.18,
                    9.5,
                    1650.0,
                    17.5,
                    (0.72, 0.69),
                    10,
                    1.15,
                    &["GuitarHitBox", "DownSweepHitBox", "WideSpinHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                );
                push_hit(&mut mtg.notifies, smash, 3);
                mtg.notifies.push(make_camera_shake_notify(rel_t + 0.07, "CameraShakeMedium_C"));
            } else if is_rock_out {
                // Chargeable Air Neutral Attack ("Rock Out!"): full Release double Bass Shockwave!
                let rel_t = charge_release_t.unwrap_or(ROCK_OUT_RELEASE_T);
                let hit1 = make_custom_hit(
                    new_len,
                    rel_t + 0.05,
                    0.10,
                    4.0,
                    120.0,
                    0.15,
                    (0.88, 0.47),
                    4,
                    2.00,
                    &["GuitarHitBox", "WideSpinHitBox", "BodyHitBox"],
                    Some(Ue5Vacuum {
                        socket: "VacuumFront".into(),
                        offset: (0.0, 0.0),
                        duration: 0.22,
                        strength: 0.94,
                    }),
                    vfx.hit_normal.as_deref(),
                );
                let hit2 = make_custom_hit(
                    new_len,
                    rel_t + 0.17,
                    0.14,
                    8.5,
                    1550.0,
                    16.0,
                    (0.78, 0.62),
                    8,
                    1.15,
                    &["GuitarHitBox", "WideSpinHitBox", "FrontSweepHitBox", "BodyHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                );
                push_hit(&mut mtg.notifies, hit1, 3);
                push_hit(&mut mtg.notifies, hit2, 4);
            } else if is_stake_throw {
                // "Stake Throw": damage comes cleanly from the 3 diagonal downward Stake projectiles below!
            } else if is_gnd_neutral_atk && src.combat.hitboxes.len() <= 1 {
                // Ground Neutral ("Stake Spin"): guarantee TWO cleanly connecting spin hits matching both spins
                // of Marceline's animation even when UE5 decoded only 1 HitFrame!
                let t1 = if let Some(rt) = charge_release_t {
                    (rt + 0.05).min((new_len - 0.36).max(0.10))
                } else {
                    src.combat.hitboxes.first().map_or(0.18, |h| h.t).clamp(0.10, (new_len - 0.36).max(0.10))
                };
                let t2 = (t1 + 0.20).min((new_len - 0.18).max(t1 + 0.12));
                let hit1 = make_custom_hit(
                    new_len,
                    t1,
                    0.15,
                    4.5,
                    60.0,
                    0.08,
                    (0.94, 0.34),
                    4,
                    2.25,
                    &["WideSpinHitBox", "FrontSweepHitBox", "BodyHitBox"],
                    Some(Ue5Vacuum {
                        socket: "VacuumFront".into(),
                        offset: (0.0, 0.0),
                        duration: 0.26,
                        strength: 0.96,
                    }),
                    vfx.hit_normal.as_deref(),
                );
                let hit2 = make_custom_hit(
                    new_len,
                    t2,
                    0.18,
                    8.5,
                    1550.0,
                    16.5,
                    (0.86, 0.51),
                    8,
                    1.15,
                    &["WideSpinHitBox", "FrontSweepHitBox", "BodyHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                );
                push_hit(&mut mtg.notifies, hit1, 3);
                push_hit(&mut mtg.notifies, hit2, 3);
            } else if !src.combat.hitboxes.is_empty() {
                let ue5_n = src.combat.hitboxes.len();
                for (hi, hb) in src.combat.hitboxes.iter().enumerate() {
                    let mut hint = base_slot_hint;
                    // Multi-hit Ground Neutral Stake Spin: all non-final hits link tightly into the finisher!
                    hint.is_multi_hit_linker =
                        !is_air_slot && !is_special_slot && is_gnd_neutral_atk && (hi + 1 < ue5_n);
                    let mut n = build_hitframe_notify(&src.asset_name, hi, hb, uses_guitar, hint, &mut unused_shapes);
                    n.t = n.t.clamp(0.0, (new_len - 0.04).max(0.0));
                    n.dur = n.dur.clamp(0.04, (new_len - n.t).max(0.04));
                    push_hit(&mut mtg.notifies, n, hb.colliders.len());
                }
            } else {
                let t0 = (new_len * 0.20).min((new_len - 0.06).max(0.0));
                let dur = (new_len * 0.28).clamp(0.08, (new_len - t0).max(0.06));
                let n = build_default_hitframe_notify(&src.asset_name, t0, dur, uses_guitar, base_slot_hint);
                push_hit(&mut mtg.notifies, n, 0);
            }
        }

        // 2. Emit Movement Physics!
        let mut move_count = 0usize;
        if is_up_special {
            // "To the Skies": Crisp ~600 cm upward Bat rise on BOTH ground AND air!
            mtg.notifies.push(make_gravity_notify(0.02, 0.44, 1.20));
            mtg.notifies.push(make_move_cmd_notify(0.05, 0.36, 120.0, 560.0, false));
            move_count += 2;
        } else if is_down_special {
            // "Flying Elbow Drop": Ground leap / Air stall -> fast continuous angled Elbow Dive until floor contact
            // -> dead-stop Ground Impact + CameraShakeLarge_C on Land!
            if is_air_slot {
                mtg.notifies.push(make_gravity_notify(0.02, down_dive_t - 0.02, 0.08));
                mtg.notifies.push(make_move_cmd_notify(0.03, 0.22, 18.0, 75.0, false));
                mtg.notifies.push(make_move_cmd_notify(
                    down_dive_t + 0.01,
                    (down_land_t - down_dive_t - 0.01).max(0.30),
                    260.0,
                    -2100.0,
                    false,
                ));
            } else {
                mtg.notifies.push(make_gravity_notify(0.02, down_dive_t - 0.02, 0.90));
                mtg.notifies.push(make_move_cmd_notify(0.04, 0.28, 85.0, 360.0, false));
                mtg.notifies.push(make_move_cmd_notify(
                    down_dive_t + 0.01,
                    (down_land_t - down_dive_t - 0.01).max(0.30),
                    240.0,
                    -1950.0,
                    false,
                ));
            }
            // Plant Marceline solidly on the ground on Land impact (non-zero dx ensures apply_impulse runs!).
            mtg.notifies.push(make_move_cmd_notify(down_land_t, 0.06, 1.0, 0.0, true));
            mtg.notifies.push(make_camera_shake_notify(down_land_t + 0.01, "CameraShakeLarge_C"));
            move_count += 4;
        } else if is_side_special && !is_air_slot {
            // "Dark Wind": Smooth forward Bat glide into the wing-flap Tornado launch!
            mtg.notifies.push(make_move_cmd_notify(0.14, 0.34, 280.0, 0.0, true));
            move_count += 1;
        } else if is_side_special && is_air_slot {
            // "Grab and Slap": SetFlyingMoveMode + MoveCommand guarantees constant horizontal Bat carry whether
            // triggered from standstill jump OR dash-jump (zero falling_lateral friction or gravity drop!).
            mtg.notifies.push(make_flying_mode_notify(0.04, 0.44));
            mtg.notifies.push(make_move_cmd_notify(0.06, 0.40, 680.0, 0.0, true));
            move_count += 2;
        } else if is_stake_throw {
            // "Stake Throw": a slow fall while charging and a short hang as the stakes leave; no launch, so she
            // keeps her drift and can act again right after the last stake.
            let rel_t = charge_release_t.unwrap_or(STAKE_RELEASE_T);
            if let Some(ct) = mtg.sections.iter().find(|s| s.name == "Charge").map(|s| s.t) {
                mtg.notifies.push(make_gravity_notify(ct, (rel_t - ct).max(0.05), 0.45));
                move_count += 1;
            }
            let n_sections = if is_stake_layout { STAKE_RELEASES.len() } else { 1 };
            for k in 0..n_sections {
                let s0 = rel_t + STAKE_RELEASE_LEN * k as f64 + 0.01;
                mtg.notifies.push(make_gravity_notify(s0, 0.22, 0.60));
                move_count += 1;
            }
        } else if is_gnd_down_atk || is_rock_out || is_air_forward_atk {
            // No movement of their own: Ground Down Smash stands still, and Rock Out! and Air Forward keep the
            // fighter's fall and drift (her gravity and momentum stay as they were when the move started).
        } else {
            for mv in &src.combat.moves {
                let mut n = build_move_notify(mv);
                n.t = n.t.clamp(0.0, (new_len - 0.03).max(0.0));
                n.dur = n.dur.clamp(0.03, (new_len - n.t).max(0.03));
                mtg.notifies.push(n);
                move_count += 1;
            }
        }

        // 3. Re-align AnimNotify_BranchWindow_C + AnimNotify_MovementStopAnim_C for crisp cancelable recovery with
        //    silky-smooth full follow-through animations when idle!
        let f_hit = if actual_first_hit.is_finite() { actual_first_hit } else { (new_len * 0.20).min(0.25) };
        let l_hit = if actual_last_hit_end > 0.05 { actual_last_hit_end } else { (new_len * 0.50).min(0.65) };
        if is_attack_slot {
            // On 2-hit Ground Side Attack ("Slash and Rock") and Ground Neutral Special ("Stance Swap"), drop stale
            // donor combo `Branches` windows so we emit clean, exact Marceline combo / Bass Finisher routes below!
            if is_jab_step
                || is_gnd_neutral_special
                || is_down_special
                || is_stake_throw
                || is_gnd_down_atk
                || is_rock_out
            {
                mtg.notifies.retain(|n| {
                    !(n.cls == "AnimNotify_BranchWindow_C"
                        && n.p.get("Branches").and_then(DataValue::as_arr).is_some_and(|a| !a.is_empty()))
                });
            }

            let recovery_t = if is_down_special {
                // Real heavy ground-pound landing weight (~0.34s after Land impact before standing up / canceling!).
                (down_land_t + 0.34).min((new_len - 0.08).max(down_land_t + 0.10))
            } else if is_stake_throw {
                // Unused: Stake Throw's cancel windows are per Release section (below).
                new_len
            } else if is_rock_out {
                let rel_t = charge_release_t.unwrap_or(ROCK_OUT_RELEASE_T);
                (rel_t + 0.30).min((new_len - 0.10).max(rel_t + 0.20))
            } else if is_gnd_down_atk {
                let rel_t = charge_release_t.unwrap_or(0.52);
                (rel_t + 0.32).min((new_len - 0.08).max(rel_t + 0.18))
            } else if is_gnd_neutral_special {
                // Keep Stance Swap active for directional Bass Finishers; normal attack recovery only at tail.
                (new_len - 0.26).max(0.45)
            } else if is_side_special {
                0.76_f64.min((new_len - 0.10).max(0.45))
            } else if is_jab_step && base_slot_hint.combo_step == 1 {
                (l_hit + 0.08).clamp(0.36, (new_len - 0.12).max(0.36))
            } else if is_jab_step && base_slot_hint.combo_step >= 2 {
                (l_hit + 0.10).clamp(0.46, (new_len - 0.12).max(0.46))
            } else if is_gnd_neutral_atk {
                (l_hit + 0.10).clamp(0.42, (new_len - 0.12).max(0.42))
            } else {
                let ue5_cancel = if stitched_special {
                    None
                } else {
                    let c = src
                        .combat
                        .branches
                        .iter()
                        .filter(|b| b.t >= f_hit + 0.02 && b.t < new_len - 0.04)
                        .map(|b| b.t)
                        .fold(f64::INFINITY, f64::min);
                    c.is_finite().then_some(c)
                };
                ue5_cancel.unwrap_or(l_hit + 0.06).clamp(0.10, (new_len - 0.06).max(0.10))
            };

            let mut has_recovery_cancel = false;
            for n in &mut mtg.notifies {
                if n.cls != "AnimNotify_BranchWindow_C" {
                    continue;
                }
                // Preserve the charge dodge/jump-cancel window we just emitted at track 4 before `release_t`.
                if let Some(rt) = charge_release_t
                    && n.t + n.dur <= rt + 0.02
                {
                    continue;
                }
                let is_combo = n.p.get("Branches").and_then(DataValue::as_arr).is_some_and(|a| !a.is_empty());
                let has_groups = n.p.get("BranchGroups").and_then(DataValue::as_arr).is_some_and(|a| !a.is_empty());
                if is_combo {
                    let t0 = (l_hit - 0.03).max(f_hit + 0.04).clamp(0.06, (new_len - 0.06).max(0.06));
                    n.t = t0;
                    n.dur = (new_len - t0).max(0.05);
                } else if has_groups {
                    has_recovery_cancel = true;
                    n.t = recovery_t;
                    n.dur = (new_len - recovery_t).max(0.05);
                    n.p.insert("CanBranchToJump".into(), DataValue::Bool(true));
                    n.p.insert("CanBranchToEvade".into(), DataValue::Bool(true));
                    n.p.insert("Immediate".into(), DataValue::Bool(true));
                }
            }

            // Stake Throw: a donor window after the charge would span every Release section (and open a later
            // section before its throw), so each section gets its own: jump / dodge / attacks open 0.10 s after its
            // last stake, with MovementStopAnim, to the section's end.
            if is_stake_throw {
                let rt = charge_release_t.unwrap_or(STAKE_RELEASE_T);
                mtg.notifies.retain(|n| n.cls != "AnimNotify_BranchWindow_C" || n.t + n.dur <= rt + 0.02);
                let n_sections = if is_stake_layout { STAKE_RELEASES.len() } else { 1 };
                for (k, &(_, count, down)) in STAKE_RELEASES.iter().take(n_sections).enumerate() {
                    let s0 = rt + STAKE_RELEASE_LEN * k as f64;
                    let s1 = (s0 + STAKE_RELEASE_LEN).min(new_len);
                    let last = stake_shots(count, down).last().map_or(0.08, |s| s.t);
                    let rec = s0 + last + 0.10;
                    let dur = (s1 - rec - 0.005).max(0.05);
                    if let Some(ref bg) = default_branch_group {
                        let mut bp = DataProps::new();
                        bp.insert("BranchGroups".into(), DataValue::Arr(vec![DataValue::Str(bg.clone())]));
                        bp.insert("CanBranchToJump".into(), DataValue::Bool(true));
                        bp.insert("CanBranchToEvade".into(), DataValue::Bool(true));
                        bp.insert("Immediate".into(), DataValue::Bool(true));
                        mtg.notifies.push(Notify {
                            cls: "AnimNotify_BranchWindow_C".into(),
                            inst: None,
                            t: rec,
                            dur,
                            state: true,
                            tick: NotifyTick::Queued,
                            track: 4,
                            p: bp,
                            seq: None,
                            slot: None,
                        });
                    }
                    mtg.notifies.push(make_movement_stop_notify(rec, dur));
                }
                has_recovery_cancel = true;
            }

            // Ground Side Attack ("Slash and Rock") Step 1 -> Step 2: buffered + immediate optional combo chain!
            if is_jab_step
                && base_slot_hint.combo_step == 1
                && let Some(ref step2_mtg) = jab_step2_montage
            {
                let mut rows = Vec::new();
                for &(dir, rot) in &[
                    ("EActionDirection::AD_Forward", false),
                    ("EActionDirection::AD_Neutral", false),
                    ("EActionDirection::AD_Back", true),
                    ("EActionDirection::AD_ForwardUp", false),
                    ("EActionDirection::AD_ForwardDown", false),
                    ("EActionDirection::AD_BackUp", true),
                    ("EActionDirection::AD_BackDown", true),
                ] {
                    rows.push(make_branch_row(step2_mtg, "EActionButton::AB_HeavyAttack", dir, rot));
                }
                let split_t = (f_hit + 0.05).clamp(0.14, (new_len - 0.14).max(0.14));
                let imm_end = (split_t + 0.38).min(new_len);
                let mut buf_p = DataProps::new();
                buf_p.insert("Branches".into(), DataValue::Arr(rows.clone()));
                buf_p.insert("Immediate".into(), DataValue::Bool(false));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_BranchWindow_C".into(),
                    inst: None,
                    t: 0.06,
                    dur: (split_t - 0.06).max(0.06),
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 4,
                    p: buf_p,
                    seq: None,
                    slot: None,
                });
                let mut imm_p = DataProps::new();
                imm_p.insert("Branches".into(), DataValue::Arr(rows));
                imm_p.insert("Immediate".into(), DataValue::Bool(true));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_BranchWindow_C".into(),
                    inst: None,
                    t: split_t,
                    dur: (imm_end - split_t).max(0.08),
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 4,
                    p: imm_p,
                    seq: None,
                    slot: None,
                });
            }

            // Ground Neutral Special ("Stance Swap") -> directional Bass Finishers (Power Slide / Flying Strum / Shred)!
            if is_gnd_neutral_special && (has_bass_finisher_f || has_bass_finisher_u || has_bass_finisher_d) {
                let mut rows = Vec::new();
                for btn in ["EActionButton::AB_HeavyAttack", "EActionButton::AB_SpecialAttack"] {
                    if has_bass_finisher_f {
                        for &(dir, rot) in &[
                            ("EActionDirection::AD_Forward", false),
                            ("EActionDirection::AD_Neutral", false),
                            ("EActionDirection::AD_Back", true),
                        ] {
                            rows.push(make_branch_row("Marceline_BassFinisher_F_Montage", btn, dir, rot));
                        }
                    }
                    if has_bass_finisher_u {
                        for &(dir, rot) in &[
                            ("EActionDirection::AD_Up", false),
                            ("EActionDirection::AD_ForwardUp", false),
                            ("EActionDirection::AD_BackUp", true),
                        ] {
                            rows.push(make_branch_row("Marceline_BassFinisher_U_Montage", btn, dir, rot));
                        }
                    }
                    if has_bass_finisher_d {
                        for &(dir, rot) in &[
                            ("EActionDirection::AD_Down", false),
                            ("EActionDirection::AD_ForwardDown", false),
                            ("EActionDirection::AD_BackDown", true),
                        ] {
                            rows.push(make_branch_row("Marceline_BassFinisher_D_Montage", btn, dir, rot));
                        }
                    }
                }
                let mut fp = DataProps::new();
                fp.insert("Branches".into(), DataValue::Arr(rows));
                fp.insert("CanBranchToJump".into(), DataValue::Bool(true));
                fp.insert("CanBranchToEvade".into(), DataValue::Bool(true));
                fp.insert("Immediate".into(), DataValue::Bool(true));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_BranchWindow_C".into(),
                    inst: None,
                    t: 0.22,
                    dur: (new_len - 0.22).max(0.20),
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 4,
                    p: fp,
                    seq: None,
                    slot: None,
                });
            }

            // Air Neutral Attack ("Rock Out!"): cancelable on hit into Jump / Air Dodge / Aerials via
            // CurrentAttackHitCondition_C (checks `montage_hit` directly on the first press!).
            if is_rock_out {
                let hc_t = (f_hit + 0.04).clamp(0.10, (new_len - 0.08).max(0.10));
                let mut hp = DataProps::new();
                hp.insert(
                    "BranchWindowConditions".into(),
                    DataValue::Arr(vec![DataValue::Str("CurrentAttackHitCondition_C".into())]),
                );
                hp.insert("CanBranchToJump".into(), DataValue::Bool(true));
                hp.insert("CanBranchToEvade".into(), DataValue::Bool(true));
                hp.insert("Immediate".into(), DataValue::Bool(true));
                if let Some(bg) = default_branch_group.as_ref().or(air_evade_bg.as_ref()) {
                    hp.insert("BranchGroups".into(), DataValue::Arr(vec![DataValue::Str(bg.clone())]));
                }
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_BranchWindow_C".into(),
                    inst: None,
                    t: hc_t,
                    dur: (new_len - hc_t).max(0.06),
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 4,
                    p: hp,
                    seq: None,
                    slot: None,
                });
            }

            if !has_recovery_cancel && let Some(ref bg) = default_branch_group {
                let mut bp = DataProps::new();
                bp.insert("BranchGroups".into(), DataValue::Arr(vec![DataValue::Str(bg.clone())]));
                bp.insert("CanBranchToJump".into(), DataValue::Bool(true));
                bp.insert("CanBranchToEvade".into(), DataValue::Bool(true));
                bp.insert("Immediate".into(), DataValue::Bool(true));
                mtg.notifies.push(Notify {
                    cls: "AnimNotify_BranchWindow_C".into(),
                    inst: None,
                    t: recovery_t,
                    dur: (new_len - recovery_t).max(0.05),
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 4,
                    p: bp,
                    seq: None,
                    slot: None,
                });
            }

            // Emit AnimNotify_MovementStopAnim_C on the recovery tail so moving/dashing cancels cleanly right after
            // active frames while standing still lets the full follow-through animation blend smoothly back to idle!
            if !is_gnd_neutral_special && !is_stake_throw && new_len > recovery_t + 0.04 {
                mtg.notifies.push(make_movement_stop_notify(recovery_t, new_len - recovery_t));
            }
        }

        // 4. Emit exact curve-driven submesh visibility toggles (Axe Bass & Amp Speakers; NEVER ReverseWhenAnimBlendsOut!).
        let emit_submesh_vis = |notifies: &mut Vec<Notify>, tag: &str, spans: &[(f64, f64)]| {
            for &(s, d) in spans {
                let t0 = s.clamp(0.0, (new_len - 0.03).max(0.0));
                let dur = d.clamp(0.03, (new_len - t0).max(0.03));
                let mut vp = DataProps::new();
                vp.insert("SubmeshTag".into(), DataValue::Str(tag.to_owned()));
                vp.insert("Visible".into(), DataValue::Bool(true));
                vp.insert("ReverseAtNotifyEnd".into(), DataValue::Bool(true));
                vp.insert("ReverseWhenAnimBlendsOut".into(), DataValue::Bool(false));
                notifies.push(Notify {
                    cls: "AnimNotify_SetSubmeshVisibility_C".into(),
                    inst: None,
                    t: t0,
                    dur,
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 6,
                    p: vp,
                    seq: None,
                    slot: None,
                });
            }
        };
        if let Some(ref gtag) = guitar_sub_key {
            emit_submesh_vis(&mut mtg.notifies, gtag, &g_spans);
        }
        if let Some(ref stag) = speaker_sub_key {
            emit_submesh_vis(&mut mtg.notifies, stag, &spk_spans);
        }

        // 5. Wire exact curve-driven separate-skeleton layers (Bat/Demon, Wings, Held Stake 1, Held Stake 2)!
        //    `mvs-view` syncs `LockRoot` directly to `fi.montages.montage.pos`, so held stakes stay 100% locked
        //    through Charge holds, Release jumps, and Hitpause with a single clean notify!
        let fallback_demon = is_special_slot
            && !is_gnd_neutral_special
            && !is_stake_throw
            && !is_rock_out
            && !uses_guitar
            && (is_up_special
                || is_down_special
                || is_side_special
                || src_low.contains("_b_")
                || src_low.contains("demon"));
        let effective_demon_spans: Vec<(f64, f64)> = if is_down_special && stitched_special {
            // Stay Demon Bat cleanly through Intro -> Dive -> Ground Slam, shifting back during stand-up!
            vec![(0.0, (new_len - 0.18).max(down_land_t + 0.30))]
        } else if !d_spans.is_empty() && !is_gnd_neutral_special && !is_stake_throw {
            d_spans
        } else if fallback_demon {
            vec![(0.0, (new_len - 0.12).clamp(0.20, new_len.max(0.05)))]
        } else {
            Vec::new()
        };
        let emit_spawned_layer = |notifies: &mut Vec<Notify>,
                                  mesh_short: &str,
                                  anim_name: &str,
                                  loop_anim: bool,
                                  hide_owner: bool,
                                  t_start: f64,
                                  dur_raw: f64| {
            let t0 = if t_start < 0.03 { 0.0 } else { t_start.clamp(0.0, (new_len - 0.04).max(0.0)) };
            let dur = dur_raw.clamp(0.04, (new_len - t0).max(0.04));
            let mut bp = DataProps::new();
            bp.insert("Mesh".into(), DataValue::Str(mesh_short.to_owned()));
            bp.insert("Animation".into(), DataValue::Str(anim_name.to_owned()));
            bp.insert("AnimStartTime".into(), DataValue::Num(if loop_anim { 0.0 } else { t0 }));
            bp.insert("LoopAnimation".into(), DataValue::Bool(loop_anim));
            bp.insert("Socket".into(), DataValue::Str("None".into()));
            bp.insert("HideOwnerBody".into(), DataValue::Bool(hide_owner));
            bp.insert("LockRoot".into(), DataValue::Bool(true));
            notifies.push(Notify {
                cls: "AnimNotify_SubMeshSpawn_C".into(),
                inst: None,
                t: t0,
                dur,
                state: true,
                tick: NotifyTick::Queued,
                track: 7,
                p: bp,
                seq: None,
                slot: None,
            });
        };

        let mut demon_spawned = false;
        if !effective_demon_spans.is_empty()
            && let Some(ref bmesh) = bat_mesh_short
        {
            let custom_bat_clip = pick_bat_anim(&bat_anims, &src.asset_name);
            let banim = custom_bat_clip.unwrap_or(mname.as_str());
            let loop_bat = custom_bat_clip.is_some();
            for &(ds, ddur) in &effective_demon_spans {
                emit_spawned_layer(&mut mtg.notifies, bmesh, banim, loop_bat, true, ds, ddur);
            }
            demon_spawned = true;
        }
        let effective_wings_spans: Vec<(f64, f64)> = if is_down_special && stitched_special {
            effective_demon_spans.clone()
        } else if !w_spans.is_empty() && !is_gnd_neutral_special && !is_stake_throw {
            w_spans
        } else {
            effective_demon_spans.clone()
        };
        if !effective_wings_spans.is_empty()
            && let Some(ref wmesh) = wings_mesh_short
        {
            let custom_bat_clip = pick_bat_anim(&bat_anims, &src.asset_name);
            let wanim = custom_bat_clip.unwrap_or(mname.as_str());
            let loop_w = custom_bat_clip.is_some();
            for &(ws, wdur) in &effective_wings_spans {
                let we = ws + wdur;
                let overlaps_demon =
                    effective_demon_spans.iter().any(|&(ds, dd)| ws < ds + dd + 0.02 && we + 0.02 > ds);
                emit_spawned_layer(&mut mtg.notifies, wmesh, wanim, loop_w, overlaps_demon, ws, wdur);
            }
        }
        // Held Stakes: guarantee BOTH stakes stay visible across the full Ground Neutral Stake Spin (even if one UE5
        // prop curve was short/missing) and throughout Stake Throw's build-up until the 3rd stake leaves!
        // Stake Throw: held from the start to the last stake of the first Release section, and in each later section
        // (reached by a jump) from just after its start to its last stake.
        let stake_rt = charge_release_t.unwrap_or(STAKE_RELEASE_T);
        let stake_hold_spans: Vec<(f64, f64)> = if is_stake_throw {
            let n_sections = if is_stake_layout { STAKE_RELEASES.len() } else { 1 };
            STAKE_RELEASES
                .iter()
                .take(n_sections)
                .enumerate()
                .map(|(k, &(_, count, down))| {
                    let s0 = stake_rt + STAKE_RELEASE_LEN * k as f64;
                    let last = stake_shots(count, down).last().map_or(0.08, |s| s.t);
                    let start = if k == 0 { 0.0 } else { s0 + 0.01 };
                    (start, (s0 + last + 0.02 - start).min((new_len - 0.04 - start).max(0.05)))
                })
                .collect()
        } else {
            Vec::new()
        };
        let gnd_stake_end = (l_hit + 0.22).clamp(0.45, (new_len - 0.14).max(0.45));
        let eff_s1_spans: Vec<(f64, f64)> = if is_gnd_neutral_atk {
            vec![(0.0, gnd_stake_end)]
        } else if is_stake_throw {
            stake_hold_spans.clone()
        } else {
            s1_spans.clone()
        };
        let eff_s2_spans: Vec<(f64, f64)> = if is_gnd_neutral_atk {
            vec![(0.0, gnd_stake_end)]
        } else if is_stake_throw {
            stake_hold_spans.clone()
        } else {
            s2_spans.clone()
        };
        // Held stakes hang on her wrists (Stake 1 right, Stake 2 left, as the stake colliders resolve), unanimated:
        // the stake meshes' own bones are not in her clips, so sampling the montage onto them left each stake in its
        // rest pose at her root, under her feet. No wrist bone: no held stake.
        let emit_held_stake = |notifies: &mut Vec<Notify>, mesh_short: &str, bone: &str, t_start: f64, dur_raw: f64| {
            let t0 = if t_start < 0.03 { 0.0 } else { t_start.clamp(0.0, (new_len - 0.04).max(0.0)) };
            let mut bp = DataProps::new();
            bp.insert("Mesh".into(), DataValue::Str(mesh_short.to_owned()));
            bp.insert("Animation".into(), DataValue::Str(String::new()));
            bp.insert("AnimStartTime".into(), DataValue::Num(0.0));
            bp.insert("LoopAnimation".into(), DataValue::Bool(false));
            bp.insert("Socket".into(), DataValue::Str(bone.to_owned()));
            bp.insert("HideOwnerBody".into(), DataValue::Bool(false));
            bp.insert("LockRoot".into(), DataValue::Bool(false));
            notifies.push(Notify {
                cls: "AnimNotify_SubMeshSpawn_C".into(),
                inst: None,
                t: t0,
                dur: dur_raw.clamp(0.04, (new_len - t0).max(0.04)),
                state: true,
                tick: NotifyTick::Queued,
                track: 7,
                p: bp,
                seq: None,
                slot: None,
            });
        };
        if let (Some(st1), Some(bone)) = (stake1_mesh_short.as_deref(), r_wrist_bone.as_deref()) {
            for &(ss, sdur) in &eff_s1_spans {
                emit_held_stake(&mut mtg.notifies, st1, bone, ss, sdur);
            }
        }
        if let (Some(st2), Some(bone)) = (stake2_mesh_short.as_deref(), l_wrist_bone.as_deref())
            && stake1_mesh_short.as_deref() != Some(st2)
        {
            for &(ss, sdur) in &eff_s2_spans {
                emit_held_stake(&mut mtg.notifies, st2, bone, ss, sdur);
            }
        }

        // 6. Wire exact official projectile spawns:
        //    - Air Neutral Special ("Stake Throw"): 3 diagonal downward PCA-aligned Wooden Stakes (-35°, -45°, -55°)
        //      fired inside the Release section!
        //    - Ground Side Special ("Dark Wind"): forward swirling Tornado (`CustomProjectileB_C`) timed to wing flap.
        let mut spawn_count = 0usize;
        let ue5_tornado_t = src.combat.spawns.first().map(|sp| sp.t * (new_len / src.length.max(0.1)));
        let tornado_t = ue5_tornado_t.unwrap_or(0.50).clamp(0.44, 0.58);
        if is_stake_throw {
            let n_sections = if is_stake_layout { STAKE_RELEASES.len() } else { 1 };
            for (k, &(_, count, down)) in STAKE_RELEASES.iter().take(n_sections).enumerate() {
                let s0 = stake_rt + STAKE_RELEASE_LEN * k as f64;
                for sh in stake_shots(count, down) {
                    mtg.notifies.push(build_spawner_notify(
                        "CustomProjectileA_C",
                        s0 + sh.t,
                        sh.offset,
                        sh.dir,
                        sh.speed,
                        sh.max_speed,
                    ));
                    spawn_count += 1;
                }
            }
        } else if is_side_special && !is_air_slot {
            mtg.notifies.push(build_spawner_notify(
                "CustomProjectileB_C",
                tornado_t,
                (92.0, 92.0),
                (1.0, 0.0),
                1200.0,
                1400.0,
            ));
            spawn_count += 1;
        }

        // 7. Wire clean, attached Open Beta VFX (`AnimNotify_PlayVFX_C`) anchored to `root_vfx_bone` or `com_vfx_bone`
        //    with `KillOnNotifyEnd: true` and zero depth offset (`loc = [0, 0, z]`) so nothing floats scattered midair!
        let mut vfx_count = 0usize;
        if demon_spawned {
            if let Some(ref bs) = vfx.bat_smoke {
                mtg.notifies.push(build_play_vfx_notify(bs, &root_vfx_bone, 0.02, 0.22, [0.0, 0.0, 90.0], 0.85, true));
                vfx_count += 1;
            }
            if let Some(ref tr) = vfx.trail {
                let tr_dur = if is_down_special {
                    (down_land_t - 0.06).clamp(0.20, 1.15)
                } else {
                    (new_len - 0.22).clamp(0.20, 0.65)
                };
                mtg.notifies.push(build_play_vfx_notify(
                    tr,
                    &root_vfx_bone,
                    0.06,
                    tr_dur,
                    [0.0, 0.0, 85.0],
                    0.90,
                    true,
                ));
                vfx_count += 1;
            }
        }
        if is_down_special {
            let slam_t = down_land_t + 0.01;
            if let Some(ref imp) = vfx.impact {
                mtg.notifies.push(build_play_vfx_notify(
                    imp,
                    &root_vfx_bone,
                    slam_t,
                    0.28,
                    [0.0, 0.0, 12.0],
                    1.35,
                    true,
                ));
                vfx_count += 1;
            }
            if let Some(ref sw) = vfx.shockwave {
                mtg.notifies.push(build_play_vfx_notify(
                    sw,
                    &root_vfx_bone,
                    slam_t,
                    0.26,
                    [0.0, 0.0, 26.0],
                    1.20,
                    true,
                ));
                vfx_count += 1;
            }
        } else if is_gnd_neutral_special {
            if let Some(ref sw) = vfx.shockwave {
                mtg.notifies.push(build_play_vfx_notify(sw, &com_vfx_bone, f_hit, 0.28, [0.0, 0.0, 0.0], 1.15, true));
                vfx_count += 1;
            }
            if let Some(ref mn) = vfx.music_note {
                mtg.notifies.push(build_play_vfx_notify(
                    mn,
                    &com_vfx_bone,
                    0.18,
                    (new_len - 0.30).max(0.40),
                    [0.0, 0.0, 24.0],
                    1.05,
                    true,
                ));
                vfx_count += 1;
            }
        } else if is_rock_out {
            // One shockwave ring per strum, centred on her body, each played to its own end (KillOnNotifyEnd false:
            // cut at 0.28 s it popped out half-grown); the second smaller, as in the Relaunch move-list video.
            let rel_t = charge_release_t.unwrap_or(ROCK_OUT_RELEASE_T);
            if let Some(ref sw) = vfx.shockwave {
                for &(dt, scale) in &[(0.05, 1.10), (0.17, 0.85)] {
                    mtg.notifies.push(build_play_vfx_notify(
                        sw,
                        &com_vfx_bone,
                        rel_t + dt,
                        0.10,
                        [0.0, 0.0, 0.0],
                        scale,
                        false,
                    ));
                    vfx_count += 1;
                }
            }
        } else if is_side_special && !is_air_slot {
            if let Some(ref sw) = vfx.shockwave {
                mtg.notifies.push(build_play_vfx_notify(
                    sw,
                    &root_vfx_bone,
                    tornado_t,
                    0.20,
                    [0.0, 0.0, 90.0],
                    1.00,
                    true,
                ));
                vfx_count += 1;
            }
        } else if is_gnd_down_atk {
            let rel_t = charge_release_t.unwrap_or(0.52);
            if let Some(ref imp) = vfx.impact {
                mtg.notifies.push(build_play_vfx_notify(
                    imp,
                    &root_vfx_bone,
                    rel_t + 0.07,
                    0.24,
                    [0.0, 0.0, 12.0],
                    1.15,
                    true,
                ));
                vfx_count += 1;
            }
            if let Some(ref sw) = vfx.shockwave {
                mtg.notifies.push(build_play_vfx_notify(
                    sw,
                    &root_vfx_bone,
                    rel_t + 0.07,
                    0.22,
                    [0.0, 0.0, 22.0],
                    1.00,
                    true,
                ));
                vfx_count += 1;
            }
        }

        if let Some(sl) = slot_info {
            summary.move_bindings.push(format!(
                "[{}/{}/{}/#{}] {} -> {} (len={:.2}s, hits={hit_count}/ue5={}, moves={move_count}, spawns={spawn_count}, vfx={vfx_count}{}{}{}{}{}{})",
                if sl.is_air { "Air" } else { "Gnd" },
                sl.button,
                sl.direction,
                sl.combo_step,
                mname,
                src.asset_name,
                new_len,
                src.combat.hitboxes.len(),
                first_hit_summary,
                if stitched_special { ", STITCHED" } else { "" },
                if has_charge_wired { ", CHARGE" } else { "" },
                if uses_guitar { ", GUITAR" } else { "" },
                if demon_spawned { ", DEMON" } else { "" },
                if !eff_s1_spans.is_empty() || !eff_s2_spans.is_empty() { ", STAKES" } else { "" },
            ));
        }
    }

    // Register Marceline's 3 real decoded Bass Riff Finishers reachable from Ground Neutral Special ("Stance Swap"):
    //   Forward / Neutral / Back -> Power Slide, Up -> Flying Strum, Down -> Shred Slide (moves forward!).
    let template_group =
        cd.fighter.montages.values().find_map(|m| m.group.clone()).or_else(|| Some("DefaultGroup".into()));
    let bass_finisher_specs: [(&str, &str, f64, &str); 3] = [
        ("Marceline_BassFinisher_F_Montage", "special_forward_finisher_f", 1.20, "F"),
        ("Marceline_BassFinisher_U_Montage", "special_forward_finisher_u", 1.20, "U"),
        ("Marceline_BassFinisher_D_Montage", "special_forward_finisher_d", 1.20, "D"),
    ];
    for (fin_name, needle, fin_len, kind) in bass_finisher_specs {
        let Some(src) = find_decoded_montage(needle) else { continue };
        let usable: Vec<Segment> =
            src.segments.iter().filter(|s| valid_clips.contains(s.anim.as_str())).cloned().collect();
        if usable.is_empty() {
            continue;
        }
        let mut fin_notifies: Vec<Notify> = Vec::new();
        // Keep Axe Bass visible throughout the Bass Finisher.
        if let Some(ref gtag) = guitar_sub_key {
            let mut vp = DataProps::new();
            vp.insert("SubmeshTag".into(), DataValue::Str(gtag.clone()));
            vp.insert("Visible".into(), DataValue::Bool(true));
            vp.insert("ReverseAtNotifyEnd".into(), DataValue::Bool(true));
            vp.insert("ReverseWhenAnimBlendsOut".into(), DataValue::Bool(false));
            fin_notifies.push(Notify {
                cls: "AnimNotify_SetSubmeshVisibility_C".into(),
                inst: None,
                t: 0.0,
                dur: (fin_len - 0.06).max(0.10),
                state: true,
                tick: NotifyTick::Queued,
                track: 6,
                p: vp,
                seq: None,
                slot: None,
            });
        }
        if let Some(ref mn) = vfx.music_note {
            fin_notifies.push(build_play_vfx_notify(mn, &com_vfx_bone, 0.08, 0.50, [0.0, 0.0, 20.0], 1.10, true));
        }
        match kind {
            "F" => {
                // Power Slide: fast forward guitar slide into heavy Bass KO!
                fin_notifies.push(make_move_cmd_notify(0.08, 0.34, 440.0, 0.0, true));
                fin_notifies.push(make_custom_hit(
                    fin_len,
                    0.12,
                    0.20,
                    4.0,
                    160.0,
                    0.20,
                    (0.95, 0.20),
                    4,
                    2.05,
                    &["GuitarHitBox", "WideSpinHitBox", "FrontSweepHitBox"],
                    Some(Ue5Vacuum {
                        socket: "VacuumFront".into(),
                        offset: (0.0, 0.0),
                        duration: 0.24,
                        strength: 0.94,
                    }),
                    vfx.hit_normal.as_deref(),
                ));
                fin_notifies.push(make_custom_hit(
                    fin_len,
                    0.34,
                    0.20,
                    9.5,
                    1750.0,
                    18.0,
                    (0.90, 0.44),
                    9,
                    1.15,
                    &["GuitarHitBox", "WideSpinHitBox", "FrontSweepHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                ));
                if let Some(ref sw) = vfx.shockwave {
                    fin_notifies.push(build_play_vfx_notify(
                        sw,
                        &com_vfx_bone,
                        0.34,
                        0.26,
                        [0.0, 0.0, 0.0],
                        1.25,
                        true,
                    ));
                }
            }
            "U" => {
                // Flying Strum: rising upward Axe Bass strum into vertical KO!
                fin_notifies.push(make_gravity_notify(0.04, 0.40, 0.90));
                fin_notifies.push(make_move_cmd_notify(0.06, 0.32, 90.0, 420.0, false));
                fin_notifies.push(make_custom_hit(
                    fin_len,
                    0.10,
                    0.18,
                    4.0,
                    160.0,
                    0.20,
                    (0.20, 0.98),
                    4,
                    2.05,
                    &["GuitarHitBox", "UpSweepHitBox", "WideSpinHitBox"],
                    Some(Ue5Vacuum {
                        socket: "VacuumFront".into(),
                        offset: (0.0, 0.0),
                        duration: 0.22,
                        strength: 0.94,
                    }),
                    vfx.hit_normal.as_deref(),
                ));
                fin_notifies.push(make_custom_hit(
                    fin_len,
                    0.30,
                    0.22,
                    9.5,
                    1750.0,
                    18.5,
                    (0.24, 0.97),
                    9,
                    1.15,
                    &["GuitarHitBox", "UpSweepHitBox", "WideSpinHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                ));
                if let Some(ref sw) = vfx.shockwave {
                    fin_notifies.push(build_play_vfx_notify(
                        sw,
                        &com_vfx_bone,
                        0.30,
                        0.26,
                        [0.0, 0.0, 0.0],
                        1.25,
                        true,
                    ));
                }
            }
            _ => {
                // Shred Slide (Down Finisher): moves forward sliding on the Axe Bass into a heavy slam shockwave!
                fin_notifies.push(make_move_cmd_notify(0.08, 0.36, 480.0, 0.0, true));
                fin_notifies.push(make_custom_hit(
                    fin_len,
                    0.12,
                    0.20,
                    4.5,
                    140.0,
                    0.20,
                    (0.88, 0.47),
                    4,
                    2.05,
                    &["GuitarHitBox", "DownSweepHitBox", "WideSpinHitBox", "FrontSweepHitBox"],
                    Some(Ue5Vacuum {
                        socket: "VacuumFront".into(),
                        offset: (0.0, 0.0),
                        duration: 0.24,
                        strength: 0.94,
                    }),
                    vfx.hit_normal.as_deref(),
                ));
                fin_notifies.push(make_custom_hit(
                    fin_len,
                    0.34,
                    0.20,
                    10.5,
                    1850.0,
                    19.5,
                    (0.68, 0.73),
                    10,
                    1.20,
                    &["GuitarHitBox", "DownSweepHitBox", "WideSpinHitBox"],
                    None,
                    vfx.hit_big.as_deref(),
                ));
                if let Some(ref imp) = vfx.impact {
                    fin_notifies.push(build_play_vfx_notify(
                        imp,
                        &root_vfx_bone,
                        0.34,
                        0.24,
                        [0.0, 0.0, 12.0],
                        1.20,
                        true,
                    ));
                }
                if let Some(ref sw) = vfx.shockwave {
                    fin_notifies.push(build_play_vfx_notify(
                        sw,
                        &com_vfx_bone,
                        0.34,
                        0.24,
                        [0.0, 0.0, 0.0],
                        1.20,
                        true,
                    ));
                }
            }
        }
        if let Some(ref bg) = default_branch_group {
            let mut bp = DataProps::new();
            bp.insert("BranchGroups".into(), DataValue::Arr(vec![DataValue::Str(bg.clone())]));
            bp.insert("CanBranchToJump".into(), DataValue::Bool(true));
            bp.insert("CanBranchToEvade".into(), DataValue::Bool(true));
            bp.insert("Immediate".into(), DataValue::Bool(true));
            fin_notifies.push(Notify {
                cls: "AnimNotify_BranchWindow_C".into(),
                inst: None,
                t: 0.62,
                dur: (fin_len - 0.62).max(0.10),
                state: true,
                tick: NotifyTick::Queued,
                track: 4,
                p: bp,
                seq: None,
                slot: None,
            });
        }
        fin_notifies.push(make_movement_stop_notify(0.62, (fin_len - 0.62).max(0.10)));
        cd.fighter.montages.insert(
            fin_name.into(),
            Montage {
                name: fin_name.into(),
                length: fin_len,
                blend_in: 0.05,
                blend_out: 0.22,
                auto_blend_out: true,
                blend_out_trigger_time: -1.0,
                blend_out_option: None,
                rate_scale: 1.0,
                sections: vec![Section { name: "Default".into(), next: None, t: 0.0 }],
                slots: vec![Slot {
                    slot: "DefaultSlot".into(),
                    segments: usable,
                    empty_segments: None,
                    additive: None,
                }],
                notifies: fin_notifies,
                group: template_group.clone(),
                holds_source: None,
                keeps_nav: None,
                skin_slot_notifies: Vec::new(),
            },
        );
        summary
            .move_bindings
            .push(format!("[BASS/{kind}] {fin_name} -> {} (len={fin_len:.2}s, hits=2, GUITAR)", src.asset_name));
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
    summary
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

    let make_slot_mats = |mesh_path: &str, overrides: &[String]| -> Vec<Option<String>> {
        let slot_count = mesh_meta.get(mesh_path).map_or(1, |m| m.materials.len().max(1));
        let mut slots_vec: Vec<Option<String>> = Vec::with_capacity(slot_count);
        for si in 0..slot_count {
            let raw_mat = overrides.get(si).cloned().or_else(|| {
                mesh_meta.get(mesh_path).and_then(|m| m.materials.get(si)).and_then(|sm| sm.material.clone())
            });
            // Explicitly respect invisible material slots (e.g. MI_Invisible) as `None` so sections aren't painted opaque.
            if raw_mat.as_deref().is_some_and(|p| p.to_ascii_lowercase().contains("invisible")) {
                slots_vec.push(None);
                continue;
            }
            let slot0_fallback = slots_vec.first().and_then(|s| s.clone());
            let candidate = raw_mat
                .filter(|p| skin_mat_paths.contains(p))
                .map(|p| format!("{p}?ctx=skin"))
                .or(slot0_fallback)
                .or_else(|| fallback_skin_draw.clone());
            slots_vec.push(candidate);
        }
        slots_vec
    };

    let make_skin_mesh = |mesh_path: &str, overrides: &[String]| -> SkinMesh {
        let slots_vec = make_slot_mats(mesh_path, overrides);
        let slot_count = slots_vec.len();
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
        let body_bones = mesh_meta.get(&body_path).map_or(0, |m| m.ref_skeleton.bones.len());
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

        let mut has_speaker_sub = false;
        for (sub_key, (sub_path, sub_mats)) in &sk.sub_meshes {
            if is_body_compatible_submesh(sub_key, sub_path, body_bones, mesh_meta) {
                let kl = sub_key.to_ascii_lowercase();
                if kl.contains("speaker") || kl.contains("amp") {
                    has_speaker_sub = true;
                }
                look_subs.push(SubMesh {
                    key: sub_key.clone(),
                    mesh: asset_short(sub_path).to_owned(),
                    path: Some(sub_path.clone()),
                    tags: Vec::new(),
                });
                per_mesh.insert(sub_key.clone(), make_skin_mesh(sub_path, sub_mats));
            }
        }
        if !has_speaker_sub
            && let Some(sp_path) = mesh_meta.iter().find_map(|(p, m)| {
                let sl = asset_short(p).to_ascii_lowercase();
                (sl.contains("speaker")
                    && !m.lods.is_empty()
                    && body_bones > 0
                    && m.ref_skeleton.bones.len() == body_bones)
                    .then_some(p)
            })
        {
            look_subs.push(SubMesh {
                key: "Speaker".into(),
                mesh: asset_short(sp_path).to_owned(),
                path: Some(sp_path.clone()),
                tags: Vec::new(),
            });
            per_mesh.insert("Speaker".into(), make_skin_mesh(sp_path, &[]));
        }

        looks.insert(
            sk.asset_name.clone(),
            LookMeshes { mesh: body_name, mesh_path: body_path, sub_meshes: look_subs, prop_meshes: None },
        );
        skin_slots.insert(sk.asset_name.clone(), per_mesh);
    }

    // Populate `"actors"` for every converted SkeletalMesh so `AnimNotify_SubMeshSpawn_C` (440-bone Bat/Demon form +
    // Wings) and `CustomProjectileA_C` / `CustomProjectileB_C` (Stake / Amp) preload and render with real materials!
    let mut actors: IndexMap<String, serde_json::Value> = IndexMap::new();
    let default_skin = &skins[0];
    for mp in mesh_meta.keys() {
        let short = asset_short(mp).to_owned();
        let overrides =
            default_skin.sub_meshes.values().find(|(p, _)| p == mp).map(|(_, mats)| mats.as_slice()).unwrap_or(&[]);
        let mats = make_slot_mats(mp, overrides);
        actors.insert(short, serde_json::json!({ "mesh": mp, "materials": mats }));
    }

    let entry = serde_json::json!({
        "key": char_key,
        "bindVersion": FIGHTER_BIND_VERSION,
        "objectVersion": OBJECT_KIND_VERSION,
        "textVersion": TEXT_KIND_VERSION,
        "culture": GAME_CULTURE,
        "looks": looks,
        "skinSlots": skin_slots,
        "actors": actors,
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
    // Prefer registering the character's raw portrait/thumb texture directly in `hud.textures` (which `brush_path`
    // renders 1:1 uncropped without inheriting the donor Shaggy Slate portrait material's UV zoom/crop!).
    let hud_portrait_tex = portrait_tex_path.clone().or_else(|| {
        textures
            .keys()
            .find(|p| {
                let l = p.to_ascii_lowercase();
                (l.contains("portrait") || l.contains("icon") || l.contains("thumb") || l.contains("hud"))
                    && !l.contains("_n.")
                    && !l.contains("_orm")
                    && !l.contains("mask")
                    && !l.contains("vfx")
            })
            .cloned()
    });
    let hud_path = exported(&ui_entry_path("hud"));
    if let Ok(hud_bytes) = ui_pack.bytes(&hud_path)
        && let Ok(mut root) = serde_json::from_slice::<serde_json::Value>(&hud_bytes)
    {
        let portrait_key = if let Some(tp) = hud_portrait_tex.as_deref() {
            let k = asset_short(tp).to_owned();
            if let Some(t) = root.get_mut("textures").and_then(|v| v.as_object_mut()) {
                let (w, h) = texture_infos.get(&tp.to_ascii_lowercase()).map_or((512, 512), |i| (i.width, i.height));
                t.insert(
                    k.clone(),
                    serde_json::json!({
                        "path": tp,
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
            Some(k)
        } else if let Some(mp) = portrait_mat_path.as_deref() {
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

fn parse_ue_montage(
    object_path: &str,
    props: &IndexMap<String, UeValue>,
    inner_by_path: &IndexMap<String, (String, IndexMap<String, UeValue>)>,
    external_collider_sets: &IndexMap<String, Vec<Ue5Collider>>,
) -> Option<DecodedMontage> {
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

    let combat = decode_montage_combat_notifies(props, length, inner_by_path, external_collider_sets);
    Some(DecodedMontage { asset_name, length, rate_scale, segments, sections, combat })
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
    let want_attack = q.contains("attack")
        || q.contains("atk")
        || q.contains("heavy")
        || q.contains("light")
        || q.contains("jab")
        || q.contains("combo")
        || q.contains("tilt")
        || q.contains("spike")
        || q.contains("knee")
        || q.contains("punch")
        || q.contains("uppercut")
        || q.contains("stomp");
    let want_up = q.contains("_up") || q.contains("up_") || q.ends_with("up") || q.contains("uppercut");
    let want_down = q.contains("_down") || q.contains("down_") || q.ends_with("down") || q.contains("stomp");
    let want_side = q.contains("side") || q.contains("forward") || q.contains("fwd");
    let want_neutral = q.contains("neutral") || q.contains("jab");
    let want_dodge = q.contains("dodge") || q.contains("evade");
    let want_taunt = q.contains("taunt") || q.contains("emote");
    let want_victory = q.contains("victory") || q.contains("win");
    let want_defeat = q.contains("defeat") || q.contains("lose");
    let want_intro = q.contains("intro");
    // Never map an unrecognized non-combat montage (e.g. a locomotion/dash/system montage) onto an Attack montage!
    if !want_attack && !want_special && !want_dodge && !want_taunt && !want_victory && !want_defeat && !want_intro {
        return None;
    }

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
        } else if want_attack {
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

    #[test]
    fn submesh_filters_reject_mismatched_skeleton_wings_and_hide_alt_faces_and_guitar() {
        let mut meta = IndexMap::new();
        let mk_mesh = |path: &str, bones: usize| UeSkeletalMesh {
            path: path.into(),
            ref_skeleton: UeReferenceSkeleton {
                bones: (0..bones).map(|i| format!("b{i}")).collect(),
                parents: vec![-1; bones],
                pose: vec![0.0; bones * 10],
            },
            lods: vec![mvs_iostore::assets::UeSkelMeshLod::default()],
            ..Default::default()
        };
        meta.insert("/C031/C031_Wings_SkelMesh.C031_Wings_SkelMesh".into(), mk_mesh("wings", 440));
        meta.insert("/C031/C031_B_SkelMesh.C031_B_SkelMesh".into(), mk_mesh("bat", 440));
        meta.insert("/C031/C031_Bass_SkelMesh.C031_Bass_SkelMesh".into(), mk_mesh("bass", 543));
        meta.insert("/C031/C031_Eyes_SkelMesh.C031_Eyes_SkelMesh".into(), mk_mesh("eyes", 543));
        meta.insert("/C031/C031_EyesSlits_SkelMesh.C031_EyesSlits_SkelMesh".into(), mk_mesh("eyesSlits", 543));

        // 440-bone Wings and BatMesh MUST be rejected from the 543-bone human body!
        assert!(!is_body_compatible_submesh("wings", "/C031/C031_Wings_SkelMesh.C031_Wings_SkelMesh", 543, &meta));
        assert!(!is_body_compatible_submesh("BatMesh", "/C031/C031_B_SkelMesh.C031_B_SkelMesh", 543, &meta));
        // 543-bone Guitar & facial submeshes are body-compatible...
        assert!(is_body_compatible_submesh("Guitar", "/C031/C031_Bass_SkelMesh.C031_Bass_SkelMesh", 543, &meta));
        assert!(is_body_compatible_submesh("eyes", "/C031/C031_Eyes_SkelMesh.C031_Eyes_SkelMesh", 543, &meta));
        assert!(is_body_compatible_submesh(
            "eyesSlits",
            "/C031/C031_EyesSlits_SkelMesh.C031_EyesSlits_SkelMesh",
            543,
            &meta
        ));
        // ...but ONLY default eyes & browsSmall start visible at idle!
        assert!(!starts_hidden_submesh("eyes", "/C031/C031_Eyes_SkelMesh.C031_Eyes_SkelMesh"));
        assert!(!starts_hidden_submesh("browsSmall", "/C031/C031_BrowsSmall_SkelMesh.C031_BrowsSmall_SkelMesh"));
        assert!(starts_hidden_submesh("Guitar", "/C031/C031_Bass_SkelMesh.C031_Bass_SkelMesh"));
        assert!(starts_hidden_submesh("eyesSlits", "/C031/C031_EyesSlits_SkelMesh.C031_EyesSlits_SkelMesh"));
        assert!(starts_hidden_submesh("fangs", "/C031/C031_Fangs_SkelMesh.C031_Fangs_SkelMesh"));
        assert!(starts_hidden_submesh("browsLarge", "/C031/C031_BrowsLarge_SkelMesh.C031_BrowsLarge_SkelMesh"));
    }

    #[test]
    fn maps_clip_guitar_spans_through_montage_segments() {
        let segs = vec![Segment {
            anim: "C031_Attack_Neutral".into(),
            anim_type: "AnimSequence".into(),
            start: 0.1,
            a0: 0.2,
            a1: 1.0,
            rate: 2.0,
            loops: 1.0,
        }];
        let mut wins = IndexMap::new();
        wins.insert("C031_Attack_Neutral".into(), vec![(0.4, 0.8)]);
        let mapped = map_clip_spans_to_montage(&segs, &wins, 1.0);
        assert_eq!(mapped.len(), 1);
        assert!((mapped[0].0 - 0.2).abs() < 1e-6);
        assert!((mapped[0].1 - 0.2).abs() < 1e-6);
    }

    #[test]
    fn special_slot_picker_prefers_full_montage_and_grounded_stance_swap() {
        let mk = |name: &str| DecodedMontage {
            asset_name: name.into(),
            length: 0.8,
            rate_scale: 1.0,
            segments: Vec::new(),
            sections: Vec::new(),
            combat: DecodedCombatNotifies::default(),
        };
        let montages = vec![
            mk("C031_Attack_Special_Down_Intro_Montage"),
            mk("C031_Attack_Special_Down_Montage"),
            mk("C031_Attack_Special_Forward_Intro_Montage"),
            mk("C031_Attack_Special_Forward_Montage"),
            mk("C031_Attack_Special_Up_Intro_Montage"),
            mk("C031_Attack_Special_Up_Montage"),
            mk("C031_Air_Neutral_Special_Montage"),
            mk("C031_Attack_Air_Neutral_Montage"),
            mk("C031_Attack_Combo1_Montage"),
            mk("C031_Attack_Combo_02_Montage"),
            mk("C031_Attack_Combo_03_Montage"),
        ];
        let gnd_n_spec =
            MoveSlot { is_air: false, button: "AB_SpecialAttack".into(), direction: "Neutral".into(), combo_step: 1 };
        let air_n_spec =
            MoveSlot { is_air: true, button: "AB_SpecialAttack".into(), direction: "Neutral".into(), combo_step: 1 };
        let air_n_atk = MoveSlot { is_air: true, button: "Attack".into(), direction: "Neutral".into(), combo_step: 1 };
        let gnd_f_atk1 =
            MoveSlot { is_air: false, button: "Attack".into(), direction: "Forward".into(), combo_step: 1 };
        let gnd_f_atk2 =
            MoveSlot { is_air: false, button: "AB_HeavyAttack".into(), direction: "Forward".into(), combo_step: 2 };
        let gnd_d_spec =
            MoveSlot { is_air: false, button: "AB_SpecialAttack".into(), direction: "Down".into(), combo_step: 1 };
        let gnd_u_spec =
            MoveSlot { is_air: false, button: "AB_SpecialAttack".into(), direction: "Up".into(), combo_step: 1 };
        assert_eq!(
            pick_montage_for_slot(&montages, "Shaggy_Ground_Neutral_Special", Some(&gnd_n_spec))
                .map(|m| m.asset_name.as_str()),
            Some("C031_Attack_Special_Forward_Intro_Montage"),
        );
        assert_eq!(
            pick_montage_for_slot(&montages, "Shaggy_Air_Neutral_Special", Some(&air_n_spec))
                .map(|m| m.asset_name.as_str()),
            Some("C031_Attack_Air_Neutral_Montage"),
        );
        assert_eq!(
            pick_montage_for_slot(&montages, "Shaggy_AirAttack_Heavy_N_Montage", Some(&air_n_atk))
                .map(|m| m.asset_name.as_str()),
            Some("C031_Air_Neutral_Special_Montage"),
        );
        assert_eq!(
            pick_montage_for_slot(&montages, "Shaggy_NeutralAttack1_Montage", Some(&gnd_f_atk1))
                .map(|m| m.asset_name.as_str()),
            Some("C031_Attack_Combo_02_Montage"),
        );
        assert_eq!(
            pick_montage_for_slot(&montages, "Shaggy_NeutralAttack2_Montage", Some(&gnd_f_atk2))
                .map(|m| m.asset_name.as_str()),
            Some("C031_Attack_Combo_03_Montage"),
        );
        assert_eq!(
            pick_montage_for_slot(&montages, "Shaggy_Ground_Down_Special", Some(&gnd_d_spec))
                .map(|m| m.asset_name.as_str()),
            Some("C031_Attack_Special_Down_Montage"),
        );
        assert_eq!(
            pick_montage_for_slot(&montages, "Shaggy_Ground_Up_Special", Some(&gnd_u_spec))
                .map(|m| m.asset_name.as_str()),
            Some("C031_Attack_Special_Up_Montage"),
        );
    }

    #[test]
    fn custom_projectile_pca_centers_scales_and_points_tip_along_plus_x() {
        let mk_mesh = |pts: &[[f32; 3]]| -> UeSkeletalMesh {
            let mut pos_bytes = Vec::with_capacity(pts.len() * 12);
            for p in pts {
                for c in p {
                    pos_bytes.extend_from_slice(&c.to_le_bytes());
                }
            }
            UeSkeletalMesh {
                path: "/Character_C031/C031_Stake1_SkelMesh.C031_Stake1_SkelMesh".into(),
                lods: vec![mvs_iostore::assets::UeSkelMeshLod {
                    position: mvs_iostore::assets::UePositionBuffer { vertices: pts.len(), data: pos_bytes },
                    ..Default::default()
                }],
                ..Default::default()
            }
        };

        // 1. Vertical stake from z=100 to z=136 -> Pitch=-90°, scale=2.0, centroid centered at origin.
        let vmesh = mk_mesh(&[[0.0, 0.0, 100.0], [0.0, 0.0, 136.0]]);
        let def = build_custom_projectile_def(
            Some("C031_Stake1_SkelMesh"),
            Some(&vmesh),
            Some("PS_Finn_DashTrail"),
            0.9,
            6.5,
            1200.0,
            12.5,
            (0.92, 0.39),
            40.0,
            0.05,
            2.0,
            true,
            72.0,
            true,
            true,
            Some("PS_HitImpact_Directional"),
        );
        assert_eq!(def.p.get("AimDownProjectileMovement").and_then(DataValue::as_bool), Some(true));
        assert!(def.components.contains_key("ParticleSystem"));
        let sk = def.components.get("SkeletalMesh").and_then(DataValue::as_obj).unwrap();
        let sc = sk.get("RelativeScale3D").and_then(DataValue::as_obj).unwrap();
        assert!((sc.get("X").and_then(DataValue::as_f64).unwrap() - 2.0).abs() < 1e-4);
        let rot = sk.get("RelativeRotation").and_then(DataValue::as_obj).unwrap();
        assert!((rot.get("Pitch").and_then(DataValue::as_f64).unwrap() - (-90.0)).abs() < 1e-4);
        let loc = sk.get("RelativeLocation").and_then(DataValue::as_obj).unwrap();
        assert!((loc.get("X").and_then(DataValue::as_f64).unwrap() - (-236.0)).abs() < 1e-3);

        // 2. Arbitrary 3D diagonal cone with wide butt at (+10,+10,+10) and pointy tip at (-20,-10,-5):
        //    PCA + tip detector must orient the pointy tip onto +X and place the centroid at (0,0,0)!
        let u = [-30.0f64, -20.0, -15.0];
        let ulen = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
        let dir = [u[0] / ulen, u[1] / ulen, u[2] / ulen];
        let mut pts = Vec::new();
        // Wide butt ring (radius 4) around origin = (10,10,10)
        for &(a, b) in &[(4.0, 0.0), (-4.0, 0.0), (0.0, 4.0), (0.0, -4.0)] {
            pts.push([10.0 + a as f32, 10.0 + b as f32, 10.0]);
        }
        // Narrow mid-shaft
        for &(a, b) in &[(1.5, 0.0), (-1.5, 0.0)] {
            pts.push([-5.0 + a as f32, 0.0 + b as f32, 2.5]);
        }
        // Single sharp tip vertex
        pts.push([-20.0, -10.0, -5.0]);
        let dmesh = mk_mesh(&pts);
        let AlignedMeshXform { scale: s, rot: (pitch, yaw, _), loc: rel_loc } =
            mesh_principal_axis_rot(&dmesh, 60.0, true).unwrap();
        let r = ue_pitch_yaw_rows(pitch, yaw);
        let dir_rot = [
            dir[0] * r[0] + dir[1] * r[3] + dir[2] * r[6],
            dir[0] * r[1] + dir[1] * r[4] + dir[2] * r[7],
            dir[0] * r[2] + dir[1] * r[5] + dir[2] * r[8],
        ];
        // Pointy tip direction maps cleanly onto +X!
        assert!(dir_rot[0] > 0.96, "expected tip along +X, got {dir_rot:?}");
        // Transformed centroid lands at (0, 0, 0)!
        let c = pts
            .iter()
            .fold([0.0f64; 3], |acc, p| [acc[0] + f64::from(p[0]), acc[1] + f64::from(p[1]), acc[2] + f64::from(p[2])]);
        let c = [c[0] / pts.len() as f64, c[1] / pts.len() as f64, c[2] / pts.len() as f64];
        let c_world = [
            s * (c[0] * r[0] + c[1] * r[3] + c[2] * r[6]) + rel_loc[0],
            s * (c[0] * r[1] + c[1] * r[4] + c[2] * r[7]) + rel_loc[1],
            s * (c[0] * r[2] + c[1] * r[5] + c[2] * r[8]) + rel_loc[2],
        ];
        assert!(c_world[0].abs() < 1e-6 && c_world[1].abs() < 1e-6 && c_world[2].abs() < 1e-6);

        // 3. Particle-only Tornado projectile omits SkeletalMesh and includes ParticleSystem.
        let tornado = build_custom_projectile_def(
            None,
            None,
            Some("PS_BatmanSmoke"),
            1.65,
            7.5,
            1400.0,
            14.0,
            (0.88, 0.47),
            62.0,
            0.0,
            2.2,
            false,
            85.0,
            false,
            false,
            Some("PS_HitImpact_Big"),
        );
        assert!(!tornado.components.contains_key("SkeletalMesh"));
        let ps = tornado.components.get("ParticleSystem").and_then(DataValue::as_obj).unwrap();
        assert_eq!(ps.get("Template").and_then(DataValue::as_str), Some("PS_BatmanSmoke"));
    }

    #[test]
    fn sanitizes_donor_attack_tables_and_collects_free_special_slots() {
        let mk_entry = |btn: i32, dir: i32, mtg: &str, conds: &[&str], ability_slot: Option<i32>| AttackEntry {
            required_button_input: btn,
            required_direction_input: dir,
            attack_montage: mtg.into(),
            ability_slot,
            display_name: None,
            conditions: conds.iter().map(|c| Some((*c).into())).collect(),
            allow_pre_attack_rotation: true,
        };
        let mut pawn = DataProps::new();
        pawn.insert(
            "AttacksSpecialGround".into(),
            DataValue::Arr(vec![
                attack_entry_to_value(&mk_entry(
                    1,
                    4,
                    "Shaggy_RockThrow_Ground_Montage",
                    &["RockEquippedCondition_C"],
                    None,
                )),
                attack_entry_to_value(&mk_entry(
                    1,
                    4,
                    "Shaggy_Charge_Montage",
                    &["NotRagedCondition_C", "AllyNotWithinRangeCondition_C"],
                    Some(0),
                )),
                attack_entry_to_value(&mk_entry(1, 1, "Shaggy_Rage_D_Montage", &["RageCondition_C"], None)),
                attack_entry_to_value(&mk_entry(
                    1,
                    1,
                    "Shaggy_GrabSandwich_Montage",
                    &["NotRagedCondition_C"],
                    Some(1),
                )),
            ]),
        );
        pawn.insert(
            "AttacksSpecialAir".into(),
            DataValue::Arr(vec![attack_entry_to_value(&mk_entry(
                1,
                1,
                "Shaggy_Air_Fall_Smash_Montage",
                &["PlayerInAirCondition_C", "AirSpecialLimitCondition_C", "NotRagedCondition_C"],
                Some(2),
            ))]),
        );

        sanitize_pawn_attack_tables(&mut pawn);

        let gnd: Vec<AttackEntry> =
            mvs_data::value::from_value(pawn.get("AttacksSpecialGround").unwrap().clone()).unwrap();
        assert_eq!(gnd.len(), 2);
        assert_eq!(gnd[0].attack_montage, "Shaggy_Charge_Montage");
        assert!(gnd[0].conditions.is_empty());
        assert_eq!(gnd[0].ability_slot, None);
        assert_eq!(gnd[1].attack_montage, "Shaggy_GrabSandwich_Montage");
        assert!(gnd[1].conditions.is_empty());
        assert_eq!(gnd[1].ability_slot, None);

        let air: Vec<AttackEntry> =
            mvs_data::value::from_value(pawn.get("AttacksSpecialAir").unwrap().clone()).unwrap();
        assert_eq!(air.len(), 1);
        assert_eq!(air[0].attack_montage, "Shaggy_Air_Fall_Smash_Montage");
        assert_eq!(
            air[0].conditions,
            vec![Some("PlayerInAirCondition_C".into()), Some("AirSpecialLimitCondition_C".into())]
        );
        assert_eq!(air[0].ability_slot, None);

        let mut slots = IndexMap::new();
        collect_pawn_attack_slots(&pawn, &mut slots);
        let n_spec = slots.get("Shaggy_Charge_Montage").unwrap();
        assert!(!n_spec.is_air && n_spec.button == "SpecialAttack" && n_spec.direction == "Neutral");
        let d_spec = slots.get("Shaggy_GrabSandwich_Montage").unwrap();
        assert!(!d_spec.is_air && d_spec.button == "SpecialAttack" && d_spec.direction == "Down");
        let ad_spec = slots.get("Shaggy_Air_Fall_Smash_Montage").unwrap();
        assert!(ad_spec.is_air && ad_spec.button == "SpecialAttack" && ad_spec.direction == "Down");
    }
}
