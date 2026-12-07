//! Live JSON tuning overlays (`<key>.tune.json`) for custom or backported characters.
//!
//! Overlays apply **strictly** to custom characters (`CharData.custom.is_some()`), never to the 23 vanilla Open Beta
//! fighters. Placed in `<store>/chars/<key>.tune.json` or `<store>/../mods/<key>.tune.json` (typically
//! `<data>/mods/<key>.tune.json`), they are applied deterministically when `mvs-data` loads a custom character and
//! hot-reloaded automatically in The Lab whenever the file changes on disk — enabling 2-second iteration on stats,
//! hitboxes, animations, physics, VFX, and projectiles without recompiling or re-importing assets.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};

use crate::CharData;
use crate::boxes::BoxKind;
use crate::fighter::{ActorDef, Montage, Notify, Section, Segment, Slot};
use crate::value::{Props, Value};

/// Current `<key>.tune.json` schema version.
pub const TUNE_FORMAT: u32 = 1;

fn default_format() -> u32 {
    TUNE_FORMAT
}

/// Top-level JSON document for live-tuning a custom character.
///
/// Unknown top-level keys (such as `"_notes"` or `"$schema"`) are ignored on load so exported reference tables and
/// human comments can live cleanly alongside live overrides.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CharTune {
    #[serde(default = "default_format")]
    pub format: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Read-only reference exported by `--export-char-tune` (move slots, clips, colliders, submeshes, VFX); ignored on load.
    #[serde(rename = "_reference", default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<serde_json::Value>,
    /// Optional overall character scale override (`def.mesh_scale` and `boxes.mesh_scale`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_scale: Option<f64>,
    /// Optional movement & capsule overrides on `CharDef`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub def: Option<DefPatch>,
    /// Shallow-merged overrides on `fighter.pawn` (e.g. `Weight`, `GravityScale`, `AirControl`, `MaxAirSpecials`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub pawn: IndexMap<String, Value>,
    /// Per-component property merges on `fighter.components.pawn[<name>].p` (e.g. `Comp_HoldCharge_GEN_VARIABLE`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub components: IndexMap<String, IndexMap<String, Value>>,
    /// Baked hitbox/hurtbox shape overrides keyed by `shape.name` or any tag in `shape.tags`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub box_shapes: IndexMap<String, BoxShapePatch>,
    /// Spawned actor / projectile overrides on `fighter.actors[<name>]` (e.g. `CustomProjectileA_C`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub actors: IndexMap<String, ActorPatch>,
    /// Per-montage overrides on `fighter.montages[<name>]` (only specified fields are replaced; new names are inserted).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub montages: IndexMap<String, MontagePatch>,
}

/// Optional `CharDef` movement, physics, capsule, and default-hidden submesh overrides.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_walk: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_walk_crouched: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fly_speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_velocity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_jump_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_double_jump_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_jump_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_fall_speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_jumps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_radius: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_half: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_hidden: Option<Vec<String>>,
}

/// Live override for a baked hitbox/hurtbox/socket shape.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxShapePatch {
    /// Override sphere/capsule radius (UE cm).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    /// Multiply the shape's radius by this factor (applied after `radius` if both are present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_scale: Option<f64>,
    /// Override capsule half-height (UE cm).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_height: Option<f64>,
    /// Additive `[d_forward, d_up, d_depth]` shift (UE cm) applied to every baked frame of this shape in `box_data`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_delta: Option<[f64; 3]>,
    /// Optional replacement collider tags list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

/// Live override for a spawned actor or projectile definition (`fighter.actors[<name>]`).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActorPatch {
    /// Shallow-merged overrides on `actor.p` (projectile speed, damage, KB, gravity, lifetime, VFX, mesh, scale).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub p: Props,
    /// Shallow-merged overrides on `actor.components` (component props merged if both sides are objects).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub components: Props,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supers: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ifaces: Option<String>,
}

/// Live override for one montage (`fighter.montages[<name>]`).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MontagePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blend_in: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blend_out: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_blend_out: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blend_out_trigger_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sections: Option<Vec<Section>>,
    /// Replaces `DefaultSlot`'s animation clip segments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<Segment>>,
    /// Replaces all notifies on the montage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifies: Option<Vec<Notify>>,
}

/// Candidate `.tune.json` paths for a custom character `key`, in application order (lowest to highest priority):
/// 1. `<store>/chars/<key>.tune.json` (bundled with a `.mvschar` install)
/// 2. `<store>/../mods/<key>.tune.json` (user's live override in `<data>/mods/`)
pub fn tune_paths(store_dir: &Path, key: &str) -> Vec<PathBuf> {
    let fname = format!("{key}.tune.json");
    let mut out = Vec::new();
    let chars_file = mvs_store::chars_layer::chars_dir(store_dir).join(&fname);
    if chars_file.is_file() {
        out.push(chars_file);
    }
    if let Some(parent) = store_dir.parent() {
        let mods_file = parent.join("mods").join(&fname);
        if mods_file.is_file() && !out.iter().any(|p| p == &mods_file) {
            out.push(mods_file);
        }
    }
    out
}

/// Deterministic FNV-1a 64-bit stamp over the paths, sizes, and mtimes of all active `.tune.json` files for `keys`.
/// Returns `0` when no tuning files exist.
pub fn stamp_for_chars(store: &mvs_store::Store, keys: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut any = false;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for &k in keys {
        for p in tune_paths(store.dir(), k) {
            let Ok(meta) = std::fs::metadata(&p) else { continue };
            any = true;
            feed(&mut h, p.to_string_lossy().as_bytes());
            feed(&mut h, &meta.len().to_le_bytes());
            let ns =
                meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0u128, |d| d.as_nanos());
            feed(&mut h, &ns.to_le_bytes());
        }
    }
    if any { h } else { 0 }
}

/// Shallow-merges `src` keys into `dst`, removing keys whose override value is `Value::Null`.
fn merge_props(dst: &mut Props, src: &Props) {
    for (k, v) in src {
        if matches!(v, Value::Null) {
            dst.shift_remove(k);
        } else {
            dst.insert(k.clone(), v.clone());
        }
    }
}

/// Deep-merges objects inside `src` onto `dst` (used for actor `components` so a partial component tweak preserves
/// sibling keys).
fn merge_actor_components(dst: &mut Props, src: &Props) {
    for (k, v) in src {
        if matches!(v, Value::Null) {
            dst.shift_remove(k);
        } else if let (Some(Value::Obj(d_obj)), Value::Obj(s_obj)) = (dst.get_mut(k), v) {
            merge_props(d_obj, s_obj);
        } else {
            dst.insert(k.clone(), v.clone());
        }
    }
}

/// Computes the starting float offset within one baked `box_data` frame for each shape in `shapes`.
fn shape_frame_offsets(shapes: &[crate::boxes::BoxShape]) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(shapes.len());
    let mut o = 2usize; // root (fwd, up)
    for sh in shapes {
        let len = if sh.kind == BoxKind::Socket {
            2
        } else if sh.kind != BoxKind::Hit && sh.capsule {
            7
        } else {
            4
        };
        out.push((o, len));
        o += len;
    }
    out
}

/// Applies `tune` deterministically in place onto a custom character's `CharData`.
pub fn apply_tune(cd: &mut CharData, tune: &CharTune) -> Result<(), String> {
    if cd.custom.is_none() {
        return Err(format!("refusing to apply tune overlay to vanilla character {:?}", cd.key));
    }
    if tune.format != 0 && tune.format != TUNE_FORMAT {
        return Err(format!("unsupported tune format {} (expected {TUNE_FORMAT})", tune.format));
    }
    if let Some(ref tk) = tune.key
        && !tk.eq_ignore_ascii_case(&cd.key)
    {
        return Err(format!("tune file is for {:?}, not {:?}", tk, cd.key));
    }

    if let Some(ms) = tune.mesh_scale
        && ms.is_finite()
        && ms > 0.05
    {
        cd.def.mesh_scale = ms;
        cd.boxes.mesh_scale = ms;
    }

    if let Some(ref d) = tune.def {
        if let Some(v) = d.max_walk {
            cd.def.max_walk = v;
        }
        if let Some(v) = d.max_walk_crouched {
            cd.def.max_walk_crouched = v;
        }
        if let Some(v) = d.max_fly_speed {
            cd.def.max_fly_speed = v;
        }
        if let Some(v) = d.jump_velocity {
            cd.def.jump_velocity = v;
        }
        if let Some(v) = d.max_jump_height {
            cd.def.max_jump_height = v;
        }
        if let Some(v) = d.max_double_jump_height {
            cd.def.max_double_jump_height = v;
        }
        if let Some(v) = d.max_wall_jump_height {
            cd.def.max_wall_jump_height = v;
        }
        if let Some(v) = d.fast_fall_speed {
            cd.def.fast_fall_speed = v;
        }
        if let Some(v) = d.max_jumps {
            cd.def.max_jumps = v;
        }
        if let Some(v) = d.cap_radius {
            cd.def.cap_radius = v;
        }
        if let Some(v) = d.cap_half {
            cd.def.cap_half = v;
        }
        if let Some(ref hidden) = d.sub_hidden {
            cd.def.sub_hidden.clone_from(hidden);
        }
    }

    if !tune.pawn.is_empty() {
        merge_props(&mut cd.fighter.pawn, &tune.pawn);
    }

    for (comp_name, props) in &tune.components {
        if let Some(comp) = cd.fighter.components.pawn.get_mut(comp_name)
            && let Value::Obj(dst) = &mut comp.p
        {
            merge_props(dst, props);
        }
    }

    if !tune.box_shapes.is_empty() {
        let offsets = shape_frame_offsets(&cd.boxes.shapes);
        let stride = cd.boxes.stride as usize;
        // Deduplicate `(offset, num_frames)` slices so shared fallback rest poses are only shifted once.
        let mut unique_slices: Vec<(usize, usize)> = Vec::new();
        let mut seen_offsets: HashSet<(u32, u32)> = HashSet::new();
        for a in cd.boxes.anims.values() {
            if seen_offsets.insert((a.offset, a.num_frames)) {
                unique_slices.push((a.offset as usize, a.num_frames as usize));
            }
        }
        for (selector, patch) in &tune.box_shapes {
            for (si, sh) in cd.boxes.shapes.iter_mut().enumerate() {
                let matched =
                    sh.name.eq_ignore_ascii_case(selector) || sh.tags.iter().any(|t| t.eq_ignore_ascii_case(selector));
                if !matched {
                    continue;
                }
                if let Some(r) = patch.radius {
                    sh.radius = r.max(1.0);
                }
                if let Some(rs) = patch.radius_scale {
                    sh.radius = (sh.radius * rs).max(1.0);
                }
                if let Some(hh) = patch.half_height {
                    sh.half_height = hh.max(0.0);
                }
                if let Some(ref tags) = patch.tags {
                    sh.tags.clone_from(tags);
                }
                if let Some([df, du, dd]) = patch.offset_delta
                    && (df != 0.0 || du != 0.0 || dd != 0.0)
                    && stride > 0
                {
                    let (so, slen) = offsets[si];
                    let (df32, du32, dd32) = (df as f32, du as f32, dd as f32);
                    for &(base_off, nf) in &unique_slices {
                        for fr in 0..nf {
                            let idx = base_off + fr * stride + so;
                            if idx + slen > cd.box_data.0.len() {
                                break;
                            }
                            match slen {
                                2 => {
                                    cd.box_data.0[idx] += df32;
                                    cd.box_data.0[idx + 1] += du32;
                                }
                                4 => {
                                    cd.box_data.0[idx] += df32;
                                    cd.box_data.0[idx + 1] += du32;
                                    cd.box_data.0[idx + 2] += dd32;
                                }
                                7 => {
                                    cd.box_data.0[idx] += df32;
                                    cd.box_data.0[idx + 1] += du32;
                                    cd.box_data.0[idx + 2] += dd32;
                                    cd.box_data.0[idx + 3] += df32;
                                    cd.box_data.0[idx + 4] += du32;
                                    cd.box_data.0[idx + 5] += dd32;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    if !tune.actors.is_empty() {
        let actors = cd.fighter.actors.get_or_insert_with(IndexMap::new);
        for (name, patch) in &tune.actors {
            let entry = actors.entry(name.clone()).or_insert_with(|| ActorDef {
                p: Props::new(),
                components: Props::new(),
                supers: None,
                ifaces: None,
            });
            merge_props(&mut entry.p, &patch.p);
            merge_actor_components(&mut entry.components, &patch.components);
            if let Some(ref s) = patch.supers {
                entry.supers = Some(s.clone());
            }
            if let Some(ref i) = patch.ifaces {
                entry.ifaces = Some(i.clone());
            }
        }
    }

    let default_group =
        cd.fighter.montages.values().find_map(|m| m.group.clone()).or_else(|| Some("DefaultGroup".into()));
    for (mname, patch) in &tune.montages {
        let mtg = cd.fighter.montages.entry(mname.clone()).or_insert_with(|| Montage {
            name: mname.clone(),
            length: patch.length.unwrap_or(1.0),
            blend_in: patch.blend_in.unwrap_or(0.05),
            blend_out: patch.blend_out.unwrap_or(0.20),
            auto_blend_out: patch.auto_blend_out.unwrap_or(true),
            blend_out_trigger_time: patch.blend_out_trigger_time.unwrap_or(-1.0),
            blend_out_option: None,
            rate_scale: patch.rate_scale.unwrap_or(1.0),
            sections: vec![Section { name: "Default".into(), next: None, t: 0.0 }],
            slots: vec![Slot {
                slot: "DefaultSlot".into(),
                segments: Vec::new(),
                empty_segments: None,
                additive: None,
            }],
            notifies: Vec::new(),
            group: default_group.clone(),
            holds_source: None,
            keeps_nav: None,
            skin_slot_notifies: Vec::new(),
        });
        if let Some(v) = patch.length {
            mtg.length = v.max(0.05);
        }
        if let Some(v) = patch.rate_scale {
            mtg.rate_scale = v.max(0.05);
        }
        if let Some(v) = patch.blend_in {
            mtg.blend_in = v.max(0.0);
        }
        if let Some(v) = patch.blend_out {
            mtg.blend_out = v.max(0.0);
        }
        if let Some(v) = patch.auto_blend_out {
            mtg.auto_blend_out = v;
        }
        if let Some(v) = patch.blend_out_trigger_time {
            mtg.blend_out_trigger_time = v;
        }
        if let Some(ref secs) = patch.sections {
            mtg.sections.clone_from(secs);
        }
        if let Some(ref segs) = patch.segments {
            mtg.slots =
                vec![Slot { slot: "DefaultSlot".into(), segments: segs.clone(), empty_segments: None, additive: None }];
        }
        if let Some(ref notifies) = patch.notifies {
            mtg.notifies.clone_from(notifies);
        }
    }

    Ok(())
}

/// Parses a `.tune.json` string with exact JSON field path diagnostics.
pub fn parse_tune_str(text: &str) -> Result<CharTune, String> {
    let mut de = serde_json::Deserializer::from_str(text);
    serde_path_to_error::deserialize(&mut de).map_err(|e| e.to_string())
}

/// Parses and applies one `.tune.json` file on disk onto `cd`, reporting exact JSON path errors when invalid.
pub fn apply_file(cd: &mut CharData, path: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let tune = parse_tune_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    apply_tune(cd, &tune).map_err(|e| format!("{}: {e}", path.display()))
}

/// Applies every active `.tune.json` file for custom character `cd` inside `store`.
/// On parse/validation error, writes `<file>.error.txt` beside the broken tune file and logs to stderr without
/// crashing the game; removes any stale `.error.txt` on success.
pub fn apply_store_tunes(store: &mvs_store::Store, cd: &mut CharData) {
    if cd.custom.is_none() {
        return;
    }
    for path in tune_paths(store.dir(), &cd.key) {
        let err_path = path.with_extension("error.txt");
        let mut candidate = cd.clone();
        match apply_file(&mut candidate, &path) {
            Ok(()) => {
                *cd = candidate;
                let _ = std::fs::remove_file(&err_path);
            }
            Err(e) => {
                eprintln!("mvs-data: live tune overlay failed: {e}");
                let _ = std::fs::write(&err_path, format!("{e}\n"));
            }
        }
    }
}

/// Builds a self-documenting [`CharTune`] snapshot from an installed custom character's [`CharData`] so a player or
/// coding agent can immediately edit stats, hitboxes, montages, physics, VFX, and projectiles.
pub fn export_tune(cd: &CharData, include_all_montages: bool) -> CharTune {
    // 1. Collect human-readable move slot bindings from `fighter.branch_groups` + custom finisher montages.
    let mut move_slots = serde_json::Map::new();
    let mut combat_montages: IndexSet<String> = IndexSet::new();
    for (bg_name, bg) in &cd.fighter.branch_groups {
        let is_air = bg_name.to_ascii_lowercase().contains("air");
        let Some(branches) = &bg.branches else { continue };
        for b in branches {
            if b.attack.is_empty() || !cd.fighter.montages.contains_key(&b.attack) {
                continue;
            }
            let btn = b.button.rsplit("::").next().unwrap_or(&b.button);
            let dir = b.direction.rsplit("::").next().unwrap_or(&b.direction);
            let slot_key = format!("{}/{}/{}", if is_air { "Air" } else { "Gnd" }, btn, dir);
            move_slots.entry(slot_key).or_insert_with(|| serde_json::Value::String(b.attack.clone()));
            combat_montages.insert(b.attack.clone());
        }
    }
    // Also include every montage that is targeted by any BranchWindow inside already-bound montages (combos/finishers)
    // or carries HitFrame / Spawner / MoveCommand / ChargingAttack notifies.
    let mut queue: Vec<String> = combat_montages.iter().cloned().collect();
    while let Some(mn) = queue.pop() {
        let Some(m) = cd.fighter.montages.get(&mn) else { continue };
        for n in &m.notifies {
            if let Some(arr) = n.p.get("Branches").and_then(Value::as_arr) {
                for row in arr {
                    if let Some(atk) = row.as_obj().and_then(|o| o.get("Attack")).and_then(Value::as_str)
                        && cd.fighter.montages.contains_key(atk)
                        && combat_montages.insert(atk.to_owned())
                    {
                        queue.push(atk.to_owned());
                    }
                }
            }
        }
    }
    for (mname, m) in &cd.fighter.montages {
        let has_combat = m.notifies.iter().any(|n| {
            matches!(
                n.cls.as_str(),
                "AnimNotify_HitFrame_C"
                    | "AnimNotify_Spawner_C"
                    | "AnimNotify_ChargingAttack_C"
                    | "AnimNotify_HoldChargeSet_C"
            )
        });
        if has_combat {
            combat_montages.insert(mname.clone());
        }
    }

    // 2. Gather reference metadata (`clips`, `colliders`, `submeshes`, `vfx`).
    let mut clips_ref = serde_json::Map::new();
    let mut clip_names: Vec<&String> = cd.boxes.anims.keys().collect();
    clip_names.sort();
    for cn in clip_names {
        let len = (cd.boxes.anims[cn].length * 1000.0).round() / 1000.0;
        clips_ref.insert(cn.clone(), serde_json::json!(len));
    }
    let colliders_ref: Vec<serde_json::Value> = cd
        .boxes
        .shapes
        .iter()
        .map(|s| {
            serde_json::json!({
                "name": s.name,
                "kind": s.kind,
                "tags": s.tags,
                "bone": s.bone,
                "radius": (s.radius * 100.0).round() / 100.0,
                "halfHeight": (s.half_height * 100.0).round() / 100.0,
            })
        })
        .collect();
    let submeshes_ref: Vec<String> = cd.fighter.skin.sub_meshes.iter().map(|s| s.key.clone()).collect();
    let mut vfx_set: IndexSet<String> = IndexSet::new();
    for m in cd.fighter.montages.values() {
        for n in &m.notifies {
            for k in ["ParticleSystem", "HitEffect", "OnHitVfx"] {
                if let Some(s) = n.p.get(k).and_then(Value::as_str)
                    && !s.is_empty()
                {
                    vfx_set.insert(s.to_owned());
                }
            }
        }
    }
    if let Some(actors) = &cd.fighter.actors {
        for a in actors.values() {
            for k in ["TrailVfx", "HitVfx", "ParticleSystem"] {
                if let Some(s) = a.p.get(k).and_then(Value::as_str)
                    && !s.is_empty()
                {
                    vfx_set.insert(s.to_owned());
                }
            }
        }
    }
    let vfx_ref: Vec<String> = vfx_set.into_iter().collect();

    // 3. Export editable pawn stats (keep compact numeric/bool combat & movement fields).
    let mut pawn_out: IndexMap<String, Value> = IndexMap::new();
    for k in [
        "Weight",
        "GravityScale",
        "AirControl",
        "MaxAirJumps",
        "MaxAirSpecials",
        "MaxAirEvades",
        "MaxWalkSpeed",
        "JumpZVelocity",
        "FastFallSpeed",
        "GroundFriction",
        "BrakingDecelerationWalking",
        "BrakingDecelerationFalling",
    ] {
        if let Some(v) = cd.fighter.pawn.get(k) {
            pawn_out.insert(k.to_owned(), v.clone());
        }
    }

    // 4. Export editable components (e.g. `Comp_HoldCharge_GEN_VARIABLE`).
    let mut comps_out: IndexMap<String, IndexMap<String, Value>> = IndexMap::new();
    if let Some(hc) = cd.fighter.components.pawn.get("Comp_HoldCharge_GEN_VARIABLE")
        && let Value::Obj(obj) = &hc.p
    {
        comps_out.insert("Comp_HoldCharge_GEN_VARIABLE".to_owned(), obj.clone());
    }

    // 5. Export custom projectile / spawned actors (`CustomProjectile*`).
    let mut actors_out: IndexMap<String, ActorPatch> = IndexMap::new();
    if let Some(actors) = &cd.fighter.actors {
        for (name, def) in actors {
            if name.starts_with("CustomProjectile") {
                actors_out.insert(
                    name.clone(),
                    ActorPatch {
                        p: def.p.clone(),
                        components: def.components.clone(),
                        supers: def.supers.clone(),
                        ifaces: def.ifaces.clone(),
                    },
                );
            }
        }
    }

    // 6. Export montages (all combat/finisher montages by default, or every montage with `--all-montages`).
    let mut montages_out: IndexMap<String, MontagePatch> = IndexMap::new();
    for (mname, m) in &cd.fighter.montages {
        if !include_all_montages && !combat_montages.contains(mname) {
            continue;
        }
        let segs = m.slots.first().map(|s| s.segments.clone()).unwrap_or_default();
        montages_out.insert(
            mname.clone(),
            MontagePatch {
                length: Some(m.length),
                rate_scale: Some(m.rate_scale),
                blend_in: Some(m.blend_in),
                blend_out: Some(m.blend_out),
                auto_blend_out: Some(m.auto_blend_out),
                blend_out_trigger_time: Some(m.blend_out_trigger_time),
                sections: Some(m.sections.clone()),
                segments: Some(segs),
                notifies: Some(m.notifies.clone()),
            },
        );
    }

    CharTune {
        format: TUNE_FORMAT,
        key: Some(cd.key.clone()),
        reference: Some(serde_json::json!({
            "note": "Read-only reference (ignored on load). Edit meshScale, def, pawn, components, boxShapes, actors, or montages and save — The Lab auto-reloads changes in <1s!",
            "moves": move_slots,
            "clips": clips_ref,
            "colliders": colliders_ref,
            "submeshes": submeshes_ref,
            "vfx": vfx_ref,
        })),
        mesh_scale: Some(cd.def.mesh_scale),
        def: Some(DefPatch {
            max_walk: Some(cd.def.max_walk),
            max_walk_crouched: Some(cd.def.max_walk_crouched),
            max_fly_speed: Some(cd.def.max_fly_speed),
            jump_velocity: Some(cd.def.jump_velocity),
            max_jump_height: Some(cd.def.max_jump_height),
            max_double_jump_height: Some(cd.def.max_double_jump_height),
            max_wall_jump_height: Some(cd.def.max_wall_jump_height),
            fast_fall_speed: Some(cd.def.fast_fall_speed),
            max_jumps: Some(cd.def.max_jumps),
            cap_radius: Some(cd.def.cap_radius),
            cap_half: Some(cd.def.cap_half),
            sub_hidden: Some(cd.def.sub_hidden.clone()),
        }),
        pawn: pawn_out,
        components: comps_out,
        box_shapes: IndexMap::new(),
        actors: actors_out,
        montages: montages_out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boxes::{BoxAnim, BoxIndex, BoxShape};
    use crate::def::{AnimSet, DefExtra, NavSet, Sfx};
    use crate::fighter::{Components, DefaultSkin, NotifyTick, Paths, Skeleton, SlotHolds, VoTags};
    use crate::{CharDef, CustomCharMeta, F32s, FighterData};

    fn dummy_custom_char() -> CharData {
        let mut montages = IndexMap::new();
        montages.insert(
            "Test_Attack_Montage".into(),
            Montage {
                name: "Test_Attack_Montage".into(),
                length: 1.0,
                blend_in: 0.05,
                blend_out: 0.15,
                auto_blend_out: true,
                blend_out_trigger_time: -1.0,
                blend_out_option: None,
                rate_scale: 1.0,
                sections: vec![Section { name: "Default".into(), next: None, t: 0.0 }],
                slots: vec![Slot {
                    slot: "DefaultSlot".into(),
                    segments: vec![Segment {
                        anim: "Clip_A".into(),
                        anim_type: "AnimSequence".into(),
                        start: 0.0,
                        a0: 0.0,
                        a1: 1.0,
                        rate: 1.0,
                        loops: 1.0,
                    }],
                    empty_segments: None,
                    additive: None,
                }],
                notifies: vec![Notify {
                    cls: "AnimNotify_HitFrame_C".into(),
                    inst: None,
                    t: 0.2,
                    dur: 0.12,
                    state: true,
                    tick: NotifyTick::Queued,
                    track: 1,
                    p: Props::new(),
                    seq: None,
                    slot: None,
                }],
                group: Some("DefaultGroup".into()),
                holds_source: None,
                keeps_nav: None,
                skin_slot_notifies: Vec::new(),
            },
        );
        let mut anims = IndexMap::new();
        anims.insert(
            "Clip_A".into(),
            BoxAnim { num_frames: 2, length: 1.0, rate_scale: 1.0, root_motion: false, offset: 0, step: None },
        );
        // Second clip sharing offset 0 (like a rest-pose fallback) must NOT be double-shifted!
        anims.insert(
            "Clip_SharedRest".into(),
            BoxAnim { num_frames: 2, length: 0.5, rate_scale: 1.0, root_motion: false, offset: 0, step: None },
        );
        let shapes = vec![BoxShape {
            name: "Hit_BatSlamCenter".into(),
            kind: BoxKind::Hit,
            bone: Some("root".into()),
            tags: vec!["BatSlamHitBox".into()],
            order: None,
            is_2d: true,
            capsule: false,
            abs_scale: Some(true),
            radius: 60.0,
            half_height: 60.0,
            vbone: None,
            on_capsule: None,
            is_box: None,
            extent: None,
            abs_rot: None,
            missing: None,
            overlaps: None,
            unscaled: None,
            rot: None,
            scale: None,
            com: None,
            axes: None,
            axes_const: None,
        }];
        // Stride = 2 (root) + 4 (hit sphere: fwd, up, depth, r_scale) = 6; 2 frames = 12 floats.
        let box_data = F32s(vec![0.0, 0.0, 10.0, 20.0, 0.0, 1.0, 0.0, 0.0, 15.0, 25.0, 0.0, 1.0]);
        let mut pawn = Props::new();
        pawn.insert("Weight".into(), Value::Num(55.0));
        CharData {
            key: "marceline".into(),
            fighter: FighterData {
                pawn,
                base: Props::new(),
                components: Components { base: IndexMap::new(), pawn: IndexMap::new() },
                anim_set: Props::new(),
                anim_sets: None,
                anim_set_blend: None,
                polymorph_anim_sets: None,
                anim_assets: IndexMap::new(),
                fall_space: None,
                wall_spaces: None,
                seq_notifies: None,
                branch_groups: IndexMap::new(),
                montages,
                buffs: None,
                actors: None,
                actor_montages: None,
                slot_holds: SlotHolds {
                    class: String::new(),
                    nodes: Vec::new(),
                    stages: Vec::new(),
                    machines: IndexMap::new(),
                    graph: crate::fighter::SlotGraph { root: -1, nodes: Vec::new(), cached: None },
                    layer: IndexMap::new(),
                },
                anim_nodes: None,
                skeleton: Skeleton {
                    sockets: IndexMap::new(),
                    virtual_bones: None,
                    mirror_axis: None,
                    mirror: IndexMap::new(),
                    flip: None,
                    mirror_node: Some(false),
                },
                vo: None,
                vo_tags: VoTags { enemy: String::new(), ally: String::new() },
                skin: DefaultSkin {
                    name: String::new(),
                    mesh: String::new(),
                    sub_meshes: Vec::new(),
                    intro_montage: None,
                    prop_meshes: None,
                },
                skins: None,
                taunts: Vec::new(),
                taunt_table: None,
                dance_montage: None,
                mesh_composites: None,
                paths: Paths { meshes: IndexMap::new(), clips: IndexMap::new() },
            },
            boxes: BoxIndex {
                mesh_scale: 0.9,
                mesh_z: 0.0,
                stride: 6,
                com: None,
                shapes,
                anims,
                skel: None,
                socket_axes: None,
                actors: None,
                bone_boxes: None,
            },
            box_data,
            def: CharDef {
                anim: AnimSet {
                    idle: None,
                    idle_land: None,
                    alt_enter: None,
                    alt_loop: None,
                    crouch: None,
                    crouch_land: None,
                    run: None,
                    run_stop: None,
                    run_stop2: None,
                    crouch_in: None,
                    crouch_out: None,
                    crouch_override: false,
                    crouch_in_from_run: false,
                    run_stop_blend_time: 0.1,
                    run_land: None,
                    wall_enter: None,
                    wall_idle: None,
                    fall: None,
                    fast_fall: None,
                    jump1: None,
                    jump2: None,
                    hr_front: None,
                    hr_back: None,
                    hr_n: Vec::new(),
                    recover: None,
                    fly_back: None,
                    fly_forward: None,
                    fly_back_intro: None,
                    fly_forward_intro: None,
                    rotate_90_on_hit: false,
                    fly_back_orient: 0.0,
                    fly_forward_orient: 0.0,
                    fall_lean_amount: 0.0,
                    fall_lean_speed: 0.0,
                    wall_bounce_back: None,
                    wall_bounce_front: None,
                    floor_bounce_back: None,
                    floor_bounce_front: None,
                    looping: Vec::new(),
                    fall_space: None,
                    wall_spaces: None,
                    composites: IndexMap::new(),
                    hover: None,
                    run_base_speed: 600.0,
                },
                anim_sets: None,
                anim_set_blend: None,
                max_walk: 600.0,
                max_walk_crouched: 200.0,
                crouched_half: 40.0,
                max_custom_speed: 600.0,
                max_fly_speed: 600.0,
                jump_velocity: 1100.0,
                max_jump_height: 300.0,
                max_double_jump_height: 300.0,
                max_wall_jump_height: 300.0,
                fast_fall_speed: 1400.0,
                key: "marceline".into(),
                max_jumps: 2.0,
                max_hover_speed: None,
                hover_speed_mult: 1.0,
                cap_half: 90.0,
                rest_gap: 0.0,
                cap_radius: 40.0,
                inner_cap_radius: 30.0,
                inner_cap_half: 80.0,
                mesh_scale: 0.9,
                mesh_x: 0.0,
                sfx: Sfx {
                    jump: String::new(),
                    jump_double: String::new(),
                    land: String::new(),
                    wall_attach: String::new(),
                    wall_exit: String::new(),
                    wall_jump: String::new(),
                    crouch_enter: String::new(),
                    crouch_exit: String::new(),
                    vo_jump: None,
                    vo_land: None,
                    vo_evade: None,
                    vo_death: None,
                },
                vo_tag_enemy: String::new(),
                vo_tag_ally: String::new(),
                pickup_ground: String::new(),
                pickup_air: String::new(),
                nav: NavSet {
                    dash: None,
                    dash_turn: None,
                    evades: None,
                    fwd_evade: None,
                    spot_dodge: None,
                    wall_jump: None,
                    hold: Vec::new(),
                },
                nav_sets: IndexMap::new(),
                throw_speed: 1000.0,
                taunts: Vec::new(),
                rock: false,
                use_2d: true,
                crouch_evade_recharge: None,
                sub_meshes: Vec::new(),
                sub_hidden: Vec::new(),
                seq_notifies: IndexMap::new(),
                abilities: Vec::new(),
                ability_cooldown_vo: Vec::new(),
                ability_cooldown_sfx: Vec::new(),
            },
            def_extra: DefExtra {
                anim: crate::def::SetExtra {
                    alt_idle_delay: 0.0,
                    crouch_run: None,
                    edge_idle: None,
                    run_rate_land: false,
                },
                anim_sets: None,
                knock_back_shapes: Vec::new(),
                default_terminal: 1200.0,
            },
            perks: None,
            skin_audio: None,
            custom: Some(CustomCharMeta {
                base_hooks: Some("shaggy".into()),
                base_render: Some("shaggy".into()),
                source: Some("relaunch".into()),
            }),
        }
    }

    #[test]
    fn refuses_vanilla_character_and_applies_box_montage_and_stat_patches() {
        let mut vanilla = dummy_custom_char();
        vanilla.custom = None;
        let empty = CharTune::default();
        assert!(apply_tune(&mut vanilla, &empty).is_err());

        let mut cd = dummy_custom_char();
        let exported = export_tune(&cd, false);
        let json = serde_json::to_string_pretty(&exported).expect("serialize tune");
        let parsed: CharTune = serde_json::from_str(&json).expect("deserialize tune");
        assert!(parsed.reference.is_some());
        assert!(parsed.montages.contains_key("Test_Attack_Montage"));

        let mut patch = CharTune {
            format: TUNE_FORMAT,
            key: Some("marceline".into()),
            mesh_scale: Some(0.84),
            def: Some(DefPatch { max_walk: Some(680.0), ..Default::default() }),
            ..Default::default()
        };
        patch.pawn.insert("Weight".into(), Value::Num(52.0));
        patch.box_shapes.insert(
            "BatSlamHitBox".into(),
            BoxShapePatch {
                radius: Some(70.0),
                radius_scale: Some(1.1),
                offset_delta: Some([12.0, -5.0, 0.0]),
                ..Default::default()
            },
        );
        patch.montages.insert(
            "Test_Attack_Montage".into(),
            MontagePatch { length: Some(1.35), blend_out: Some(0.25), ..Default::default() },
        );
        apply_tune(&mut cd, &patch).expect("apply patch");

        assert!((cd.def.mesh_scale - 0.84).abs() < 1e-9);
        assert!((cd.boxes.mesh_scale - 0.84).abs() < 1e-9);
        assert!((cd.def.max_walk - 680.0).abs() < 1e-9);
        assert_eq!(cd.fighter.pawn.get("Weight").and_then(Value::as_f64), Some(52.0));
        assert!((cd.boxes.shapes[0].radius - 77.0).abs() < 1e-6);
        // Frame 0 and Frame 1 shifted EXACTLY ONCE even though two BoxAnims shared offset 0!
        assert!((cd.box_data.0[2] - 22.0).abs() < 1e-5);
        assert!((cd.box_data.0[3] - 15.0).abs() < 1e-5);
        assert!((cd.box_data.0[8] - 27.0).abs() < 1e-5);
        assert!((cd.box_data.0[9] - 20.0).abs() < 1e-5);
        assert!((cd.fighter.montages["Test_Attack_Montage"].length - 1.35).abs() < 1e-9);
        assert!((cd.fighter.montages["Test_Attack_Montage"].blend_out - 0.25).abs() < 1e-9);
    }
}
