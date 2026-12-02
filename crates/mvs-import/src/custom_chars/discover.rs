//! UE4 `.pak` inspector and auto-discovery for custom character packages: scans package headers (without decoding full
//! exports) to locate non-vanilla `CharacterData`, `SkinData`, `Pawn_*`, `Base_AnimBP_*`, and `BranchGroup` assets.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use mvs_pak::{AesKey, BuildPaths, PakSet};
use serde::Serialize;

use super::spec::{derive_key, validate_key};
use crate::catalog::header_classes;
use crate::fighter_port::{CHARACTER_DATA, CHARACTER_DATA_CLASS, asset_name};

const SKIN_DATA_CLASS: &str = "/Script/MultiVersus.SkinData";
const BRANCH_GROUP_CLASS: &str = "/Script/MultiVersus.BranchGroup";
const ANIM_BP_CLASSES: &[&str] = &["/Script/Engine.AnimBlueprint", "/Script/Engine.AnimBlueprintGeneratedClass"];
const BP_CLASSES: &[&str] = &["/Script/Engine.Blueprint", "/Script/Engine.BlueprintGeneratedClass"];

/// One custom character candidate discovered inside a `.pak`.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredChar {
    pub suggested_key: String,
    pub character_data: Option<String>,
    pub folder: Option<String>,
    pub animbp: Option<String>,
    pub pawn: Option<String>,
    pub default_skin: Option<String>,
    pub branch_groups: Vec<String>,
    pub anim_dirs: Option<Vec<String>>,
    pub skins: Vec<String>,
}

/// Summary of inspecting one `.pak` file as a custom character source.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PakInspection {
    pub pak: PathBuf,
    pub file_count: usize,
    pub package_count: usize,
    /// True when `.utoc`/`.ucas` files sit beside this `.pak` (UE5 relaunch IoStore container).
    pub is_relaunch_iostore: bool,
    /// Vanilla beta `CharacterData` packages overwritten by this `.pak` (blocked during custom character apply).
    pub vanilla_collisions: Vec<String>,
    /// Newly added non-vanilla characters discovered from `CharacterData` headers.
    pub discovered: Vec<DiscoveredChar>,
    /// Count of top-level export classes across packages in the `.pak`.
    pub class_counts: IndexMap<String, usize>,
    pub warnings: Vec<String>,
}

/// Whether a `.pak` has UE5 IoStore `.utoc`/`.ucas` siblings beside it.
pub fn is_relaunch_pak(pak: &Path) -> bool {
    ["utoc", "ucas"].iter().any(|e| pak.with_extension(e).is_file())
}

/// Inspects a single `.pak` file for custom character assets. When `beta` is provided, its encryption cipher and mount
/// table are reused so encrypted paks also open; otherwise opens standalone with a zero key (unencrypted community pak).
pub fn inspect_pak(
    pak: &Path,
    beta: Option<&Arc<PakSet>>,
    beta_paths: Option<&BuildPaths>,
) -> Result<PakInspection, String> {
    if is_relaunch_pak(pak) {
        return Ok(PakInspection {
            pak: pak.to_path_buf(),
            file_count: 0,
            package_count: 0,
            is_relaunch_iostore: true,
            vanilla_collisions: Vec::new(),
            discovered: Vec::new(),
            class_counts: IndexMap::new(),
            warnings: vec![
                "UE5 IoStore (.utoc/.ucas) detected beside this .pak; use the relaunch importer for 2024-2025 builds"
                    .into(),
            ],
        });
    }

    let alone = match beta {
        Some(b) => b.open_like(std::slice::from_ref(&pak.to_path_buf()), &|_, _| false),
        None => PakSet::open(std::slice::from_ref(&pak.to_path_buf()), &AesKey([0u8; 32])),
    }
    .map_err(|e| format!("{}: {e}", pak.display()))?;
    let alone = Arc::new(alone);
    let owned_paths = if beta_paths.is_none() {
        let bp = match BuildPaths::from_paks(&alone) {
            Ok(p) => p,
            Err(_) => {
                let project = alone
                    .paths()
                    .find_map(|p| {
                        let (proj, rest) = p.split_once('/')?;
                        (!proj.eq_ignore_ascii_case("Engine") && rest.to_ascii_lowercase().starts_with("content/"))
                            .then_some(proj)
                    })
                    .unwrap_or("MultiVersus");
                BuildPaths::new(project, &[]).map_err(|e| format!("{}: {e}", pak.display()))?
            }
        };
        Some(bp)
    } else {
        None
    };
    let paths = beta_paths.or(owned_paths.as_ref()).expect("paths resolved");

    let mut class_counts: IndexMap<String, usize> = IndexMap::new();
    let mut warnings = Vec::new();
    let mut pkg_classes: Vec<(String, Vec<String>)> = Vec::new();
    let file_count = alone.entries().len();

    for e in alone.entries() {
        let low = e.path.to_ascii_lowercase();
        if !low.ends_with(".uasset") && !low.ends_with(".umap") {
            continue;
        }
        let Some(obj_path) = paths.package_path(&e.path) else {
            warnings.push(format!("unmapped pak path: {}", e.path));
            continue;
        };
        match header_classes(&alone, &e.path, &obj_path) {
            Ok(classes) => {
                for c in &classes {
                    *class_counts.entry(c.clone()).or_default() += 1;
                }
                pkg_classes.push((obj_path, classes));
            }
            Err(err) => warnings.push(format!("{obj_path}: {err}")),
        }
    }

    let vanilla_cds: Vec<String> = CHARACTER_DATA.iter().map(|(_, p)| p.to_lowercase()).collect();
    let mut vanilla_collisions = Vec::new();
    let mut new_cds: Vec<String> = Vec::new();

    for (pkg, classes) in &pkg_classes {
        if classes.iter().any(|c| c == CHARACTER_DATA_CLASS) {
            if vanilla_cds.contains(&pkg.to_lowercase()) {
                vanilla_collisions.push(pkg.clone());
            } else {
                new_cds.push(pkg.clone());
            }
        }
    }

    let mut discovered = Vec::new();
    for cd in new_cds {
        let folder = cd.rfind('/').map(|i| cd[..i].to_owned());
        let folder_prefix = folder.as_ref().map(|f| format!("{}/", f.to_lowercase()));
        let in_folder = |p: &str| folder_prefix.as_ref().is_some_and(|pre| p.to_lowercase().starts_with(pre));

        let mut animbp: Option<String> = None;
        let mut pawn: Option<String> = None;
        let mut branch_groups: Vec<String> = Vec::new();
        let mut skins: Vec<String> = Vec::new();
        let mut has_animations_dir = false;
        let mut has_animation_dir = false;

        for (pkg, classes) in &pkg_classes {
            if !in_folder(pkg) {
                continue;
            }
            if let Some(f) = &folder
                && let Some(rel) = pkg.get(f.len() + 1..)
            {
                let low = rel.to_ascii_lowercase();
                if low.starts_with("animations/") {
                    has_animations_dir = true;
                } else if low.starts_with("animation/") {
                    has_animation_dir = true;
                }
            }
            let name = asset_name(pkg);
            let name_low = name.to_ascii_lowercase();
            if classes.iter().any(|c| c == SKIN_DATA_CLASS) {
                skins.push(pkg.clone());
            }
            if classes.iter().any(|c| c == BRANCH_GROUP_CLASS) {
                branch_groups.push(pkg.clone());
            }
            if animbp.is_none()
                && classes.iter().any(|c| ANIM_BP_CLASSES.contains(&c.as_str()))
                && name_low.contains("base_animbp")
            {
                animbp = Some(pkg.clone());
            }
            if pawn.is_none()
                && classes.iter().any(|c| BP_CLASSES.contains(&c.as_str()))
                && name_low.starts_with("pawn_")
            {
                pawn = Some(format!("{pkg}.{name}_C"));
            }
        }

        // Also check shared BranchGroups directory for branch groups named after the character.
        let stem_key = derive_key(asset_name(&cd));
        for (pkg, classes) in &pkg_classes {
            if classes.iter().any(|c| c == BRANCH_GROUP_CLASS)
                && !branch_groups.contains(pkg)
                && asset_name(pkg).to_ascii_lowercase().contains(&stem_key)
            {
                branch_groups.push(pkg.clone());
            }
        }

        let anim_dirs = if !has_animations_dir && has_animation_dir { Some(vec!["Animation".into()]) } else { None };
        let suggested_key = if validate_key(&stem_key).is_ok() {
            stem_key
        } else {
            let folder_stem = folder.as_deref().map(asset_name).map(derive_key).unwrap_or_default();
            if validate_key(&folder_stem).is_ok() { folder_stem } else { format!("custom_{stem_key}") }
        };

        discovered.push(DiscoveredChar {
            suggested_key,
            character_data: Some(cd),
            folder,
            animbp,
            pawn,
            default_skin: None,
            branch_groups,
            anim_dirs,
            skins,
        });
    }

    if discovered.is_empty() && vanilla_collisions.is_empty() {
        warnings.push("no CharacterData asset found (this pak may be a visual mod or missing a character.json)".into());
    }

    Ok(PakInspection {
        pak: pak.to_path_buf(),
        file_count,
        package_count: pkg_classes.len(),
        is_relaunch_iostore: false,
        vanilla_collisions,
        discovered,
        class_counts,
        warnings,
    })
}
