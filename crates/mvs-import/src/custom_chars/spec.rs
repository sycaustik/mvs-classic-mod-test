//! Custom character descriptor (`character.json` / `<pak-stem>.json`): validates roster keys, blocks collisions with
//! the 23 vanilla beta fighters, and turns a manifest plus optional pak discovery into an [`ExtraFighter`].

use std::path::Path;

use mvs_data::CustomCharMeta;
use serde::{Deserialize, Serialize};

use super::discover::DiscoveredChar;
use crate::fighter_port::{CHARACTERS, ExtraFighter, FIGHTER_PORT, FighterSpec};

fn default_true() -> bool {
    true
}

/// Optional JSON manifest describing a custom or backported character. Any omitted asset path is filled from
/// auto-discovery when paired with a UE4 `.pak`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomCharSpec {
    /// Lowercase roster key (`[a-z][a-z0-9_]*`, 2..=32 chars). Must never collide with a vanilla beta key.
    pub key: String,
    /// CharacterData package path (`/Game/...`, without `.export`). Auto-discovered from `.pak` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character_data: Option<String>,
    /// Root folder under `/Game/...` holding the character's animations and meshes. Defaults to `character_data`'s parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Base animation Blueprint package (`/Game/.../Base_AnimBP_*`). Auto-discovered from `.pak` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animbp: Option<String>,
    /// Explicit pawn Blueprint class path (`/Game/.../Pawn_X.Pawn_X_C`). Auto-discovered when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pawn: Option<String>,
    /// Override default skin package path (`/Game/...`) when `CharacterData.Skins` has no single `IsDefaultSkin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_skin: Option<String>,
    /// Package prefixes of `BranchGroup` data assets for this character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_groups: Option<Vec<String>>,
    /// Animation subdirectories under `folder` (`.` for `folder` itself). Defaults to `["Animations"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anim_dirs: Option<Vec<String>>,
    /// Subpaths under `folder` to exclude from animation discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anim_skip: Option<Vec<String>>,
    /// Extra subdirectories under `folder` sampled by the hitbox builder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub box_dirs: Option<Vec<String>>,
    /// Extra skin packages built beside the default skin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_skins: Option<Vec<String>>,
    /// Discover montages by UE class anywhere under `anim_dirs`, regardless of file name.
    #[serde(default)]
    pub montages_by_type: bool,
    /// Record AnimBP node kinds in `FighterData`.
    #[serde(default)]
    pub anim_node_kinds: bool,
    /// Whether this character appears on the playable roster (false for data-only companions).
    #[serde(default = "default_true")]
    pub playable: bool,
    /// Optional vanilla beta fighter key whose `mvs-sim` `CharHooks` this character delegates to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_hooks: Option<String>,
    /// Optional vanilla beta fighter key whose `mvs-view` `CharRender` this character delegates to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_render: Option<String>,
    /// Free-form provenance tag (e.g. `"community-pak"`, `"relaunch-backport"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Validates a custom character key: lowercase ASCII `[a-z][a-z0-9_]*`, 2..=32 bytes, never colliding with a vanilla
/// beta roster or data-only key.
pub fn validate_key(key: &str) -> Result<(), String> {
    if key.len() < 2 || key.len() > 32 {
        return Err(format!("invalid custom character key {key:?}: length must be 2..=32"));
    }
    let bytes = key.as_bytes();
    if !bytes[0].is_ascii_lowercase()
        || !bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(format!("invalid custom character key {key:?}: use lowercase [a-z][a-z0-9_]*"));
    }
    if CHARACTERS.contains(&key) || FIGHTER_PORT.iter().any(|(k, _)| *k == key) {
        return Err(format!("custom character key {key:?} collides with a vanilla beta character"));
    }
    Ok(())
}

/// Validates optional `base_hooks` and `base_render` references against the vanilla beta table.
fn validate_delegation(field: &str, target: Option<&str>) -> Result<(), String> {
    let Some(base) = target else { return Ok(()) };
    if !FIGHTER_PORT.iter().any(|(k, _)| *k == base) {
        return Err(format!("{field} {base:?} is not a known vanilla beta character key"));
    }
    Ok(())
}

/// Normalizes a UE package path by trimming any trailing `.Export` suffix and trailing `/`.
fn clean_pkg(p: &str) -> String {
    let p = crate::fighter_port::pkg_of(p.trim());
    p.trim_end_matches('/').to_owned()
}

/// Parent directory of a UE package path (`/Game/A/B/C` -> `/Game/A/B`).
fn parent_dir(pkg: &str) -> Option<String> {
    let slash = pkg.rfind('/')?;
    (slash > 0).then(|| pkg[..slash].to_owned())
}

/// Reads and parses a custom character manifest JSON file.
pub fn load_spec(path: &Path) -> Result<CustomCharSpec, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let spec: CustomCharSpec = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    validate_key(&spec.key)?;
    validate_delegation("baseHooks", spec.base_hooks.as_deref())?;
    validate_delegation("baseRender", spec.base_render.as_deref())?;
    Ok(spec)
}

/// Resolves a [`CustomCharSpec`] (optionally merged over auto-discovered pak assets) into an [`ExtraFighter`].
pub fn into_extra_fighter(spec: CustomCharSpec, discovered: Option<&DiscoveredChar>) -> Result<ExtraFighter, String> {
    validate_key(&spec.key)?;
    validate_delegation("baseHooks", spec.base_hooks.as_deref())?;
    validate_delegation("baseRender", spec.base_render.as_deref())?;

    let character_data =
        spec.character_data.as_deref().map(clean_pkg).or_else(|| discovered.and_then(|d| d.character_data.clone()));

    if spec.playable && character_data.is_none() {
        return Err(format!(
            "custom character {}: missing characterData (specify \"characterData\" in JSON or include a CharacterData asset in the pak)",
            spec.key
        ));
    }

    let folder = spec
        .folder
        .as_deref()
        .map(clean_pkg)
        .or_else(|| discovered.and_then(|d| d.folder.clone()))
        .or_else(|| character_data.as_deref().and_then(parent_dir))
        .ok_or_else(|| format!("custom character {}: cannot determine character folder", spec.key))?;

    let animbp = spec
        .animbp
        .as_deref()
        .map(clean_pkg)
        .or_else(|| discovered.and_then(|d| d.animbp.clone()))
        .ok_or_else(|| {
            format!(
                "custom character {}: missing animbp (specify \"animbp\" in JSON or include a Base_AnimBP asset in the pak)",
                spec.key
            )
        })?;

    let pawn = spec.pawn.as_deref().map(|s| s.trim().to_owned()).or_else(|| discovered.and_then(|d| d.pawn.clone()));

    let branch_groups = spec
        .branch_groups
        .map(|l| l.into_iter().map(|p| clean_pkg(&p)).collect::<Vec<_>>())
        .or_else(|| discovered.filter(|d| !d.branch_groups.is_empty()).map(|d| d.branch_groups.clone()));

    let anim_dirs = spec.anim_dirs.or_else(|| discovered.and_then(|d| d.anim_dirs.clone()));
    let default_skin =
        spec.default_skin.as_deref().map(clean_pkg).or_else(|| discovered.and_then(|d| d.default_skin.clone()));

    let fighter_spec = FighterSpec {
        folder,
        anim_dirs,
        anim_skip: spec.anim_skip,
        montages_by_type: spec.montages_by_type,
        branch_groups,
        anim_sets: None,
        animbp,
        anim_node_kinds: spec.anim_node_kinds,
        extra_skins: spec.extra_skins.map(|l| l.into_iter().map(|p| clean_pkg(&p)).collect()),
        default_skin,
        character_data: if spec.playable { None } else { character_data.clone() },
        pawn,
        box_dirs: spec.box_dirs,
        companion_of: None,
    };

    let meta = CustomCharMeta {
        base_hooks: spec.base_hooks,
        base_render: spec.base_render,
        source: spec.source.or_else(|| Some("community-pak".into())),
    };

    Ok(ExtraFighter {
        key: spec.key,
        character_data: if spec.playable { character_data } else { None },
        playable: spec.playable,
        spec: fighter_spec,
        meta,
    })
}

/// Derives a sanitized custom character key candidate from a UE asset name or file stem (e.g.
/// `character_Marceline` -> `marceline`, `MyFighter_P` -> `myfighter`).
pub fn derive_key(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    for pre in ["character_", "char_", "pawn_"] {
        if let Some(rest) = s.strip_prefix(pre) {
            s = rest.to_owned();
            break;
        }
    }
    if let Some(rest) = s.strip_suffix("_p") {
        s = rest.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' {
            out.push(b as char);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_owned();
    if out.len() > 32 { out[..32].to_owned() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_validation_rejects_vanilla_and_invalid() {
        assert!(validate_key("marceline").is_ok());
        assert!(validate_key("custom_c030").is_ok());

        // Collisions with vanilla beta characters (playable and data-only) are refused.
        assert!(validate_key("shaggy").is_err());
        assert!(validate_key("velma").is_err());
        assert!(validate_key("velmapolice").is_err());

        // Bad syntax or length.
        assert!(validate_key("").is_err());
        assert!(validate_key("a").is_err());
        assert!(validate_key("Marceline").is_err());
        assert!(validate_key("9bot").is_err());
        assert!(validate_key("bad-key").is_err());
        assert!(validate_key("a".repeat(33).as_str()).is_err());
    }

    #[test]
    fn merge_spec_over_discovered() {
        let disc = DiscoveredChar {
            suggested_key: "marceline".into(),
            character_data: Some("/Game/Panda_Main/Characters/Marceline/character_marceline".into()),
            folder: Some("/Game/Panda_Main/Characters/Marceline".into()),
            animbp: Some("/Game/Panda_Main/Characters/Marceline/Animations/Base_AnimBP_Marceline".into()),
            pawn: Some("/Game/Panda_Main/Characters/Marceline/Pawn_Marceline.Pawn_Marceline_C".into()),
            default_skin: None,
            branch_groups: vec!["/Game/Panda_Main/Characters/Marceline/Branchgroups/BranchGroup_Marceline".into()],
            anim_dirs: None,
            skins: vec!["/Game/Panda_Main/Characters/Marceline/Skins/Marceline_S00".into()],
        };
        let spec = CustomCharSpec {
            key: "marceline".into(),
            base_hooks: Some("shaggy".into()),
            base_render: None,
            source: Some("community-pak".into()),
            playable: true,
            ..CustomCharSpec::default()
        };
        let ef = into_extra_fighter(spec, Some(&disc)).expect("merged extra fighter");
        assert_eq!(ef.key, "marceline");
        assert_eq!(ef.character_data.as_deref(), Some("/Game/Panda_Main/Characters/Marceline/character_marceline"));
        assert_eq!(ef.spec.folder, "/Game/Panda_Main/Characters/Marceline");
        assert_eq!(ef.spec.animbp, "/Game/Panda_Main/Characters/Marceline/Animations/Base_AnimBP_Marceline");
        assert_eq!(
            ef.spec.pawn.as_deref(),
            Some("/Game/Panda_Main/Characters/Marceline/Pawn_Marceline.Pawn_Marceline_C")
        );
        assert_eq!(ef.meta.base_hooks.as_deref(), Some("shaggy"));
        assert_eq!(ef.meta.base_render, None);
    }

    #[test]
    fn derive_key_cleans_names() {
        assert_eq!(derive_key("character_Marceline"), "marceline");
        assert_eq!(derive_key("MyCoolFighter_P"), "mycoolfighter");
        assert_eq!(derive_key("Char_C030-Test"), "c030_test");
    }
}
