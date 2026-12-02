//! The sub-mesh notifies of a key's montages and sequences, read from the build: AnimNotify_SubMeshSpawn (the mesh a
//! montage puts on the fighter or its preview, BaseFighter Add Montage Mesh / BP_CharacterPreview AddMontageMesh) and
//! AnimNotify_SubMeshAnimChange (the animation it plays then), each with its Mesh, Animation and Materials as object
//! paths. The paths part takes their meshes and clips (wherever they are in the paks: Morty's Meeseeks clip is in the
//! C020 folder), the fighter kind their actor rows.
//!
//! The assets read: the character's montages and sequences (the montages and seqNotifies parts' sets) and the montages
//! and idles its skins name (`skin_montages`), each with the sequences of its slot tracks.

use std::collections::HashSet;

use mvs_data::{Props, Value};

use super::bag::{arr_of, at, str_of, truthy};
use super::montages::{inner_of, montage_packages, sequence_packages};
use crate::fighter_port::{FighterSpec, asset_of, pkg_of};
use crate::kind::{Cx, KindError};
use crate::kinds::gamedata::shape::{properties, short_name};

/// The notify classes read, `_C` dropped.
pub const SPAWN: &str = "AnimNotify_SubMeshSpawn";
pub const ANIM_CHANGE: &str = "AnimNotify_SubMeshAnimChange";

/// One entry of a notify's Materials (FMaterialColorOverride): the material per player, each an object path or none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyMaterial {
    pub local: Option<String>,
    pub red: Option<String>,
    pub blue: Option<String>,
}

/// A sub-mesh notify instance.
#[derive(Clone, Debug)]
pub struct SubMeshNotify {
    /// [`SPAWN`] or [`ANIM_CHANGE`].
    pub cls: &'static str,
    pub mesh: Option<String>,
    pub animation: Option<String>,
    pub materials: Vec<NotifyMaterial>,
}

/// A non-empty string member.
fn text<'a>(p: &'a Props, k: &str) -> Option<&'a str> {
    str_of(p.get(k)).filter(|s| !s.is_empty())
}

/// The sub-mesh notifies of an asset's `Notifies` (its inner objects).
fn of_asset(cx: &Cx<'_>, path: &str, out: &mut Vec<SubMeshNotify>) -> Result<(), KindError> {
    let o = cx.object(path)?;
    let p = properties(&o)?;
    for n in arr_of(p.get("Notifies")) {
        let r = if truthy(at(n, "NotifyStateClass")) { at(n, "NotifyStateClass") } else { at(n, "Notify") };
        let Some(r) = str_of(r).filter(|x| !x.is_empty()) else { continue };
        let Some(inst) = inner_of(&o, r)? else { continue };
        let cls = match short_name(inst.class()).strip_suffix("_C") {
            Some(SPAWN) => SPAWN,
            Some(ANIM_CHANGE) => ANIM_CHANGE,
            _ => continue,
        };
        let ip = properties(&inst)?;
        let materials = arr_of(ip.get("Materials"))
            .iter()
            .map(|m| {
                let f = |k: &str| m.as_obj().and_then(|m| text(m, k)).map(str::to_owned);
                NotifyMaterial {
                    local: f("LocalPlayerMaterialOverride"),
                    red: f("RedMaterialOverride"),
                    blue: f("BlueMaterialOverride"),
                }
            })
            .collect();
        out.push(SubMeshNotify {
            cls,
            mesh: text(&ip, "Mesh").map(str::to_owned),
            animation: text(&ip, "Animation").map(str::to_owned),
            materials,
        });
    }
    Ok(())
}

/// The sub-mesh notifies of the key's montages and sequences and of `skin_montages` (packages), in that order, each
/// asset once; a montage's after its own, those of its slot tracks' sequences. A package the build lacks has none.
pub fn sub_mesh_notifies(
    cx: &Cx<'_>,
    port: &FighterSpec,
    skin_montages: &[String],
) -> Result<Vec<SubMeshNotify>, KindError> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let mut pkgs = montage_packages(cx, port);
    pkgs.extend(sequence_packages(cx, port));
    pkgs.extend(skin_montages.iter().cloned());
    for pkg in pkgs {
        if !seen.insert(pkg.to_lowercase()) || !cx.exists(&pkg) {
            continue;
        }
        let path = asset_of(&pkg);
        of_asset(cx, &path, &mut out)?;
        let p = properties(&cx.object(&path)?)?;
        for t in arr_of(p.get("SlotAnimTracks")) {
            for seg in arr_of(at(t, "AnimTrack").and_then(|a| at(a, "AnimSegments"))) {
                let Some(Value::Str(r)) = at(seg, "AnimReference") else { continue };
                let sp = pkg_of(r).to_owned();
                if !seen.insert(sp.to_lowercase()) || !cx.exists(&sp) {
                    continue;
                }
                of_asset(cx, &asset_of(&sp), &mut out)?;
            }
        }
    }
    Ok(out)
}
