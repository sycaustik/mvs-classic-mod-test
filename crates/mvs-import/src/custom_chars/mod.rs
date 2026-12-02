//! Opt-in custom and backported character importer (`<store>/chars/`): discovers custom fighters from community UE4
//! `.pak` files and `character.json` manifests, and builds additive store packs beside the untouched beta store.

pub mod apply;
pub mod discover;
pub mod spec;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use apply::{
    apply_custom_chars, chars_current, clear_chars_layer, has_chars_layer, read_chars_report, sweep_chars_layer,
};
pub use discover::{DiscoveredChar, PakInspection, inspect_pak, is_relaunch_pak};
pub use spec::{CustomCharSpec, derive_key, into_extra_fighter, load_spec, validate_key};

/// One custom character input passed to [`apply_custom_chars`]: a `.pak`, a JSON manifest, or both paired together.
#[derive(Clone, Debug, Default)]
pub struct CustomCharSource {
    pub pak: Option<PathBuf>,
    pub spec_path: Option<PathBuf>,
    pub spec: Option<CustomCharSpec>,
}

/// Result of one source processed by [`apply_custom_chars`].
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomCharEntryReport {
    pub file: String,
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Summary written to `<store>/chars/report.json` after [`apply_custom_chars`].
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomCharReport {
    pub entries: Vec<CustomCharEntryReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
}

/// Collects custom character sources from a directory:
/// - each `<name>.pak` in the root (paired with `<name>.json` if present),
/// - each subdirectory containing a `.pak` and/or `character.json`.
///
/// Entries are returned in deterministic name order.
pub fn collect_sources(dir: &Path) -> Result<Vec<CustomCharSource>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    let mut out = Vec::new();
    let mut used_jsons: Vec<PathBuf> = Vec::new();

    // First pass: direct `.pak` files (paired with `<stem>.json` when present) and character subdirectories.
    for path in &entries {
        if path.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pak")) {
            let sidecar = path.with_extension("json");
            let spec_path = sidecar.is_file().then_some(sidecar);
            if let Some(sp) = &spec_path {
                used_jsons.push(sp.clone());
            }
            out.push(CustomCharSource { pak: Some(path.clone()), spec_path, spec: None });
        } else if path.is_dir() {
            let mut sub_paks: Vec<PathBuf> = std::fs::read_dir(path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pak")))
                .collect();
            sub_paks.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
            let char_json = path.join("character.json");
            let spec_path = char_json.is_file().then_some(char_json);
            if !sub_paks.is_empty() {
                for (idx, pak) in sub_paks.into_iter().enumerate() {
                    let sp = if idx == 0 {
                        spec_path.clone().or_else(|| {
                            let s = pak.with_extension("json");
                            s.is_file().then_some(s)
                        })
                    } else {
                        let s = pak.with_extension("json");
                        s.is_file().then_some(s)
                    };
                    out.push(CustomCharSource { pak: Some(pak), spec_path: sp, spec: None });
                }
            } else if let Some(sp) = spec_path {
                out.push(CustomCharSource { pak: None, spec_path: Some(sp), spec: None });
            }
        }
    }

    // Second pass: standalone `.json` manifests not paired with a `.pak` in the root folder.
    for path in &entries {
        if path.is_file()
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
            && !used_jsons.contains(path)
        {
            out.push(CustomCharSource { pak: None, spec_path: Some(path.clone()), spec: None });
        }
    }

    Ok(out)
}
