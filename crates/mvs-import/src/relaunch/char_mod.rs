//! Portable single-file custom character mod bundles (`.mvschar`) and live JSON tuning export (`<key>.tune.json`).
//!
//! Enables a 2-second iteration loop on backported/custom characters without recompiling or re-importing assets:
//! - `--export-char-tune <key> [--store <dir>] [--base] [--all-montages] [--out <file>]`:
//!   writes a clean, self-documenting `<key>.tune.json` (defaults to `<data>/mods/<key>.tune.json`) containing all
//!   editable stats, hitboxes, montages, physics, VFX, and projectiles plus a read-only `_reference` table of move
//!   slots, animation clip lengths, colliders, submeshes, and VFX names.
//! - `--pack-char-mod <key> [--store <dir>] [--tune <file>] [--out <file.mvschar>]`:
//!   bundles an already-imported custom character's `<store>/chars/` packs (and any active `<key>.tune.json`) into a
//!   single `.mvschar` zip file for 1-second local reinstall.
//! - `--install-char-mod <file.mvschar> [--store <dir>] [--out <log>]`:
//!   installs a `.mvschar` bundle directly into `<store>/chars/`, rebasing `/GameData/Index` and `CharsManifest` to
//!   the target store's Open Beta manifest so no Relaunch install is needed to reinstall or switch builds.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use mvs_data::tune::export_tune;
use mvs_release::zip;
use mvs_store::chars_layer::{CHARS_FORMAT, CharsEntry, CharsManifest, chars_dir, read_chars, write_chars};
use mvs_store::manage::clean_store;
use mvs_store::writer::PackWriter;
use mvs_store::{KindRecord, Manifest, Pack, Store};
use serde::{Deserialize, Serialize};

use super::install_char::detect_store_dir;
use crate::custom_chars::validate_key;
use crate::run::run_id;
use crate::run::store_lock::StoreLock;

/// Current `.mvschar` archive manifest format version.
pub const CHAR_MOD_FORMAT: u32 = 1;
/// Hard per-entry unpack safety cap (512 MiB).
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// Allowed store kinds inside a `.mvschar` bundle.
const ALLOWED_KINDS: &[&str] =
    &["texture", "skeleton", "mesh", "material", "animation", "gamedata", "fighter", "menuscene", "ui"];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CharModManifest {
    format: u32,
    key: String,
    source: String,
    created_ms: u64,
    has_tune: bool,
    kinds: IndexMap<String, CharModKind>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CharModKind {
    version: u64,
    entries: u64,
    bytes: u64,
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

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    if let Some(i) = args.iter().position(|a| a == flag) {
        args.remove(i);
        true
    } else {
        false
    }
}

fn resolve_store(store_arg: Option<String>) -> Result<PathBuf, String> {
    match store_arg {
        Some(p) => Ok(PathBuf::from(p)),
        None => detect_store_dir().ok_or_else(|| {
            "could not auto-detect the MVS Classic store folder; pass --store <path-to-store>".to_owned()
        }),
    }
}

fn emit_log(text: &str, out: Option<&Path>) -> Result<(), String> {
    if let Some(p) = out {
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(p, text).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    print!("{text}");
    Ok(())
}

/// CLI entrypoint for `mvs --export-char-tune <key> [--store <dir>] [--base] [--all-montages] [--out <file>]`.
pub fn run_export_char_tune(mut args: Vec<String>) -> Result<(), String> {
    let usage = "export-char-tune <char-key> [--store <dir>] [--base] [--all-montages] [--out <file.tune.json>]\n\
      <char-key>       installed custom character key (e.g. marceline)\n\
      --store <dir>    path to MVS Classic store folder (default: auto-detected)\n\
      --base           export untuned store data instead of currently live-tuned data\n\
      --all-montages   include non-combat/nav montages in addition to attacks & specials\n\
      --out <file>     output JSON path (default: <store>/../mods/<key>.tune.json)";

    let store_arg = take_opt(&mut args, "--store")?;
    let out_arg = take_opt(&mut args, "--out")?;
    let base_only = take_flag(&mut args, "--base");
    let all_montages = take_flag(&mut args, "--all-montages");
    let key = args.into_iter().next().ok_or_else(|| format!("missing <char-key>\n{usage}"))?;
    let store_dir = resolve_store(store_arg)?;

    let out_path = match out_arg {
        Some(p) => PathBuf::from(p),
        None => store_dir.parent().unwrap_or(&store_dir).join("mods").join(format!("{key}.tune.json")),
    };

    let summary = export_char_tune_file(&store_dir, &key, &out_path, base_only, all_montages)?;
    print!("{summary}");
    Ok(())
}

/// Exports a custom character's editable `<key>.tune.json` from `store_dir` to `out_path`.
pub fn export_char_tune_file(
    store_dir: &Path,
    key: &str,
    out_path: &Path,
    base_only: bool,
    all_montages: bool,
) -> Result<String, String> {
    validate_key(key)?;
    let store = Store::open(store_dir).map_err(|e| format!("open store {}: {e}", store_dir.display()))?;
    let cd = if base_only {
        mvs_data::raw_char_data(&store, key).map_err(|e| format!("load character {key:?}: {e}"))?
    } else {
        mvs_data::char_data(&store, key).map_err(|e| format!("load character {key:?}: {e}"))?
    };
    if cd.custom.is_none() {
        return Err(format!(
            "character {key:?} is a vanilla beta fighter; tuning overlays apply only to custom characters"
        ));
    }
    let tune = export_tune(&cd, all_montages);
    let json = serde_json::to_string_pretty(&tune).map_err(|e| format!("serialize tune JSON: {e}"))?;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(out_path, format!("{json}\n")).map_err(|e| format!("{}: {e}", out_path.display()))?;

    let mut log = String::new();
    let _ = writeln!(log, "=== MVS CLASSIC EXPORT CHARACTER TUNE ===");
    let _ = writeln!(log, "character: {key}");
    let _ = writeln!(log, "store dir: {}", store_dir.display());
    let _ = writeln!(log, "output:    {} ({} bytes)", out_path.display(), json.len() + 1);
    let _ = writeln!(
        log,
        "exported:  {} montages, {} actors, {} pawn stats, {} baked box shapes (in _reference)",
        tune.montages.len(),
        tune.actors.len(),
        tune.pawn.len(),
        cd.boxes.shapes.len()
    );
    let _ = writeln!(log, "Edit {} and save — The Lab auto-reloads changes in <1s!", out_path.display());
    Ok(log)
}

/// CLI entrypoint for `mvs --pack-char-mod <key> [--store <dir>] [--tune <file>] [--out <file.mvschar>]`.
pub fn run_pack_char_mod(mut args: Vec<String>) -> Result<(), String> {
    let usage = "pack-char-mod <char-key> [--store <dir>] [--tune <file.tune.json>] [--out <file.mvschar>]\n\
      <char-key>       installed custom character key in <store>/chars/ (e.g. marceline)\n\
      --store <dir>    path to MVS Classic store folder (default: auto-detected)\n\
      --tune <file>    optional .tune.json to bundle (default: auto-picks active mods/ or chars/ tune if present)\n\
      --out <file>     output .mvschar bundle path (default: <char-key>.mvschar)";

    let store_arg = take_opt(&mut args, "--store")?;
    let tune_arg = take_opt(&mut args, "--tune")?;
    let out_arg = take_opt(&mut args, "--out")?;
    let key = args.into_iter().next().ok_or_else(|| format!("missing <char-key>\n{usage}"))?;
    let store_dir = resolve_store(store_arg)?;
    let out_path = PathBuf::from(out_arg.unwrap_or_else(|| format!("{key}.mvschar")));
    let tune_path = tune_arg.map(PathBuf::from);

    let summary = pack_char_mod_file(&store_dir, &key, tune_path.as_deref(), &out_path)?;
    print!("{summary}");
    Ok(())
}

/// Bundles an installed custom character from `<store>/chars/` (plus optional `.tune.json`) into a single `.mvschar`
/// zip archive.
pub fn pack_char_mod_file(
    store_dir: &Path,
    key: &str,
    explicit_tune: Option<&Path>,
    out_path: &Path,
) -> Result<String, String> {
    validate_key(key)?;
    let layer = chars_dir(store_dir);
    let manifest = read_chars(&layer)
        .map_err(|e| format!("read {}: {e}", layer.display()))?
        .ok_or_else(|| format!("no custom characters installed in {}", layer.display()))?;
    let char_entry = manifest
        .characters
        .iter()
        .find(|c| c.key.eq_ignore_ascii_case(key))
        .ok_or_else(|| format!("character {key:?} is not installed in {}", layer.display()))?;

    let mut zip_entries: Vec<zip::Entry> = Vec::new();
    let mut mod_kinds: IndexMap<String, CharModKind> = IndexMap::new();
    for (kind, rec) in &manifest.kinds {
        if !ALLOWED_KINDS.contains(&kind.as_str()) {
            continue;
        }
        let pack_path = layer.join(&rec.file);
        let data = std::fs::read(&pack_path).map_err(|e| format!("read {}: {e}", pack_path.display()))?;
        mod_kinds.insert(kind.clone(), CharModKind { version: rec.version, entries: rec.entries, bytes: rec.bytes });
        zip_entries.push(zip::Entry { name: format!("packs/{kind}.pack"), data, executable: false });
    }
    if !mod_kinds.contains_key(mvs_data::KIND) {
        return Err(format!("custom character layer in {} has no gamedata pack", layer.display()));
    }

    // Bundle explicit --tune if provided, else the highest-priority active tune file (mods/ overrides chars/).
    let chosen_tune = match explicit_tune {
        Some(p) => Some(p.to_path_buf()),
        None => mvs_data::tune::tune_paths(store_dir, &char_entry.key).into_iter().last(),
    };
    let mut has_tune = false;
    if let Some(ref tp) = chosen_tune {
        let text = std::fs::read_to_string(tp).map_err(|e| format!("read tune {}: {e}", tp.display()))?;
        // Validate syntax before packing so a broken JSON file never lands in a bundle.
        let parsed =
            mvs_data::tune::parse_tune_str(&text).map_err(|e| format!("invalid tune {}: {e}", tp.display()))?;
        if let Some(ref tk) = parsed.key
            && !tk.eq_ignore_ascii_case(&char_entry.key)
        {
            return Err(format!("tune {} is for {:?}, not {:?}", tp.display(), tk, char_entry.key));
        }
        zip_entries.push(zip::Entry { name: "tune.json".into(), data: text.into_bytes(), executable: false });
        has_tune = true;
    }

    let created_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let mod_manifest = CharModManifest {
        format: CHAR_MOD_FORMAT,
        key: char_entry.key.clone(),
        source: char_entry.file.clone(),
        created_ms,
        has_tune,
        kinds: mod_kinds,
    };
    let manifest_bytes =
        serde_json::to_vec_pretty(&mod_manifest).map_err(|e| format!("serialize charmod.json: {e}"))?;
    zip_entries.insert(0, zip::Entry { name: "charmod.json".into(), data: manifest_bytes, executable: false });

    let archive = zip::write(&zip_entries)?;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(out_path, &archive).map_err(|e| format!("{}: {e}", out_path.display()))?;

    let mut log = String::new();
    let _ = writeln!(log, "=== MVS CLASSIC PACK CHARACTER MOD ===");
    let _ = writeln!(log, "character: {}", char_entry.key);
    let _ = writeln!(log, "store dir: {}", store_dir.display());
    let _ = writeln!(
        log,
        "output:    {} ({:.2} MiB, {} packs, tune={})",
        out_path.display(),
        archive.len() as f64 / (1024.0 * 1024.0),
        mod_manifest.kinds.len(),
        if has_tune {
            chosen_tune.as_ref().map_or("yes".to_owned(), |p| p.display().to_string())
        } else {
            "none".into()
        }
    );
    Ok(log)
}

/// CLI entrypoint for `mvs --install-char-mod <file.mvschar> [--store <dir>] [--out <log>]`.
pub fn run_install_char_mod(mut args: Vec<String>) -> Result<(), String> {
    let usage = "install-char-mod <file.mvschar> [--store <dir>] [--out <log>]\n\
      <file.mvschar>   portable character mod bundle created with --pack-char-mod\n\
      --store <dir>    path to MVS Classic store folder (default: auto-detected)\n\
      --out <file>     optional log output file";

    let store_arg = take_opt(&mut args, "--store")?;
    let out_arg = take_opt(&mut args, "--out")?;
    let bundle = args.into_iter().next().ok_or_else(|| format!("missing <file.mvschar>\n{usage}"))?;
    let store_dir = resolve_store(store_arg)?;

    let summary = install_char_mod_file(Path::new(&bundle), &store_dir)?;
    emit_log(&summary, out_arg.as_deref().map(Path::new))
}

/// Installs a `.mvschar` bundle into `store_dir`'s `<store>/chars/` layer, rebasing `/GameData/Index` and
/// `CharsManifest` to match the target Open Beta store.
pub fn install_char_mod_file(bundle_path: &Path, store_dir: &Path) -> Result<String, String> {
    let entries = zip::entries(bundle_path)?;
    let find_entry = |name: &str| entries.iter().find(|e| e.name.eq_ignore_ascii_case(name));
    let extract_bytes = |e: &zip::ZipEntry| -> Result<Vec<u8>, String> {
        let mut buf = Vec::with_capacity(usize::try_from(e.size.min(MAX_ENTRY_BYTES)).unwrap_or(0));
        zip::extract_entry(bundle_path, e.index, MAX_ENTRY_BYTES, &mut buf)?;
        Ok(buf)
    };

    let manifest_entry =
        find_entry("charmod.json").ok_or_else(|| format!("{}: missing charmod.json", bundle_path.display()))?;
    let manifest_bytes = extract_bytes(manifest_entry)?;
    let mod_manifest: CharModManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("{}: bad charmod.json: {e}", bundle_path.display()))?;
    if mod_manifest.format != CHAR_MOD_FORMAT {
        return Err(format!(
            "{}: unsupported charmod format {} (expected {CHAR_MOD_FORMAT})",
            bundle_path.display(),
            mod_manifest.format
        ));
    }
    let char_key = mod_manifest.key.clone();
    validate_key(&char_key)?;

    let base_store_file = store_dir.join("store.json");
    let base_text =
        std::fs::read_to_string(&base_store_file).map_err(|e| format!("read {}: {e}", base_store_file.display()))?;
    let base_manifest: Manifest =
        serde_json::from_str(&base_text).map_err(|e| format!("parse {}: {e}", base_store_file.display()))?;
    let base_gd_rec =
        base_manifest.kinds.get(mvs_data::KIND).ok_or_else(|| "base store has no gamedata kind".to_owned())?;
    let base_gd = Pack::open(mvs_data::KIND, store_dir.join(&base_gd_rec.file))
        .map_err(|e| format!("open base gamedata: {e}"))?;
    let idx_bytes = base_gd.bytes(mvs_data::path::INDEX).map_err(|e| format!("read base GameData/Index: {e}"))?;
    let mut gd_index: mvs_data::Index =
        mvs_data::decode(&idx_bytes).map_err(|e| format!("decode base GameData/Index: {e}"))?;
    if !gd_index.characters.contains(&char_key) {
        gd_index.characters.push(char_key.clone());
    }

    let _lock = StoreLock::take(store_dir).map_err(|e| format!("store lock: {e}"))?;
    let layer = chars_dir(store_dir);
    std::fs::create_dir_all(&layer).map_err(|e| format!("{}: {e}", layer.display()))?;
    let old = read_chars(&layer).ok().flatten();
    let _ = clean_store(&layer, old.as_ref().map(CharsManifest::as_manifest).as_ref(), &|_| false);

    let run = run_id();
    let mut out_kinds: IndexMap<String, KindRecord> = IndexMap::new();

    for (kind, meta) in &mod_manifest.kinds {
        if !ALLOWED_KINDS.contains(&kind.as_str()) {
            continue;
        }
        let zip_name = format!("packs/{kind}.pack");
        let Some(ze) = find_entry(&zip_name) else {
            return Err(format!("{}: missing {zip_name}", bundle_path.display()));
        };
        let pack_bytes = extract_bytes(ze)?;
        let version = base_manifest.kinds.get(kind).map_or(meta.version, |r| r.version);
        let file_name = format!("{kind}-{run}.pack");
        let dest_path = layer.join(&file_name);

        if kind == mvs_data::KIND {
            // Rebase /GameData/Index onto the target store's Open Beta Index while copying /GameData/Char/<key>!
            let tmp_pack_path = layer.join(format!("gamedata-src-{run}.tmp.pack"));
            std::fs::write(&tmp_pack_path, &pack_bytes)
                .map_err(|e| format!("write {}: {e}", tmp_pack_path.display()))?;
            let src_gd = Pack::open(mvs_data::KIND, &tmp_pack_path);
            let char_path = mvs_data::path::char(&char_key);
            let char_bytes = src_gd
                .and_then(|p| p.bytes(&char_path))
                .map_err(|e| format!("read {char_path} from bundle gamedata.pack: {e}"));
            let _ = std::fs::remove_file(&tmp_pack_path);
            let char_bytes = char_bytes?;
            // Sanity-check that the bundled CharData decodes cleanly and carries `custom`.
            let decoded: mvs_data::CharData =
                mvs_data::decode(&char_bytes).map_err(|e| format!("decode bundled CharData {char_key:?}: {e}"))?;
            if decoded.custom.is_none() {
                return Err(format!("bundled character {char_key:?} is missing custom metadata"));
            }

            let mut writer = PackWriter::create(&dest_path).map_err(|e| format!("create {file_name}: {e}"))?;
            let enc_idx = mvs_data::value::encode(&gd_index).map_err(|e| format!("encode Index: {e}"))?;
            writer
                .add(mvs_data::path::INDEX, "application/octet-stream", &enc_idx)
                .map_err(|e| format!("add Index: {e}"))?;
            writer
                .add(&char_path, "application/octet-stream", &char_bytes)
                .map_err(|e| format!("add {char_path}: {e}"))?;
            let summary = writer.finish().map_err(|e| format!("finish {file_name}: {e}"))?;
            out_kinds.insert(
                kind.clone(),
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
        } else {
            std::fs::write(&dest_path, &pack_bytes).map_err(|e| format!("write {}: {e}", dest_path.display()))?;
            let pack = Pack::open(kind, &dest_path).map_err(|e| format!("verify {file_name}: {e}"))?;
            out_kinds.insert(
                kind.clone(),
                KindRecord {
                    file: file_name,
                    version,
                    entries: pack.len() as u64,
                    bytes: pack_bytes.len() as u64,
                    failed: 0,
                    partial: false,
                    reads: IndexMap::new(),
                },
            );
        }
    }

    if !out_kinds.contains_key(mvs_data::KIND) {
        return Err(format!("{}: bundle contained no gamedata pack", bundle_path.display()));
    }

    // Install bundled tune.json into <store>/chars/<key>.tune.json (never overwrites user's <data>/mods/<key>.tune.json).
    let mut tune_installed = false;
    if let Some(te) = find_entry("tune.json") {
        let tune_bytes = extract_bytes(te)?;
        let tune_dest = layer.join(format!("{char_key}.tune.json"));
        std::fs::write(&tune_dest, &tune_bytes).map_err(|e| format!("write {}: {e}", tune_dest.display()))?;
        tune_installed = true;
    }

    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let bundle_bytes = std::fs::metadata(bundle_path).map_or(0, |m| m.len());
    let chars_manifest = CharsManifest {
        format: CHARS_FORMAT,
        build_id: base_manifest.build_id.clone(),
        characters: vec![CharsEntry {
            key: char_key.clone(),
            file: bundle_path.file_name().map_or_else(|| "char.mvschar".into(), |n| n.to_string_lossy().into_owned()),
            bytes: bundle_bytes,
            hash: format!("mvschar-{char_key}-{run}"),
            modified: now_ms,
        }],
        base: base_manifest.kinds.iter().map(|(k, r)| (k.clone(), r.file.clone())).collect(),
        kinds: out_kinds,
    };
    write_chars(&layer, &chars_manifest).map_err(|e| format!("write chars manifest: {e}"))?;
    let _ = clean_store(&layer, Some(&chars_manifest.as_manifest()), &|_| false);

    let mut log = String::new();
    let _ = writeln!(log, "=== MVS CLASSIC INSTALL CHARACTER MOD ===");
    let _ = writeln!(log, "bundle:    {}", bundle_path.display());
    let _ = writeln!(log, "store dir: {}", store_dir.display());
    let _ =
        writeln!(log, "installed: {char_key:?} ({} packs, bundled_tune={tune_installed})", chars_manifest.kinds.len());
    let _ = writeln!(log, "SUCCESS: {char_key:?} is ready in Lab and Local Play!");
    Ok(log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mvs_data::boxes::{BoxAnim, BoxIndex, BoxKind, BoxShape};
    use mvs_data::def::{AnimSet, DefExtra, NavSet, Sfx};
    use mvs_data::fighter::{
        Components, DefaultSkin, Montage, Paths, Section, Segment, Skeleton, Slot, SlotHolds, VoTags,
    };
    use mvs_data::tune::CharTune;
    use mvs_data::{CharData, CharDef, CustomCharMeta, F32s, FighterData, Index, Props, Value};
    use mvs_store::STORE_FORMAT;

    fn make_base_store(dir: &Path, build_id: &str) {
        std::fs::create_dir_all(dir).expect("mkdir store");
        let idx = Index {
            default_character: "shaggy".into(),
            default_stage: "trainingroomsmall".into(),
            characters: vec!["shaggy".into()],
            data_only: Vec::new(),
            match_needs: IndexMap::new(),
            stages: Vec::new(),
        };
        let gd_file = format!("gamedata-{build_id}.pack");
        let mut w = PackWriter::create(&dir.join(&gd_file)).expect("create gd");
        w.add(mvs_data::path::INDEX, "application/octet-stream", &mvs_data::value::encode(&idx).expect("enc idx"))
            .expect("add idx");
        let sum = w.finish().expect("finish gd");
        let mut kinds = IndexMap::new();
        kinds.insert(
            mvs_data::KIND.to_owned(),
            KindRecord {
                file: gd_file,
                version: mvs_data::KIND_VERSION,
                entries: sum.entries,
                bytes: sum.bytes,
                failed: 0,
                partial: false,
                reads: IndexMap::new(),
            },
        );
        let manifest = Manifest {
            format: STORE_FORMAT,
            build_id: build_id.to_owned(),
            catalog: None,
            catalog_version: None,
            kinds,
        };
        std::fs::write(dir.join("store.json"), serde_json::to_vec_pretty(&manifest).expect("ser manifest"))
            .expect("write store.json");
    }

    fn make_custom_char(key: &str) -> CharData {
        let mut montages = IndexMap::new();
        montages.insert(
            "Shaggy_Heavy_D_Montage".into(),
            Montage {
                name: "Shaggy_Heavy_D_Montage".into(),
                length: 1.28,
                blend_in: 0.05,
                blend_out: 0.22,
                auto_blend_out: true,
                blend_out_trigger_time: -1.0,
                blend_out_option: None,
                rate_scale: 1.0,
                sections: vec![Section { name: "Default".into(), next: None, t: 0.0 }],
                slots: vec![Slot {
                    slot: "DefaultSlot".into(),
                    segments: vec![Segment {
                        anim: "C031_Attack_Down".into(),
                        anim_type: "AnimSequence".into(),
                        start: 0.0,
                        a0: 0.0,
                        a1: 1.28,
                        rate: 1.0,
                        loops: 1.0,
                    }],
                    empty_segments: None,
                    additive: None,
                }],
                notifies: Vec::new(),
                group: Some("DefaultGroup".into()),
                holds_source: None,
                keeps_nav: None,
                skin_slot_notifies: Vec::new(),
            },
        );
        let mut anims = IndexMap::new();
        anims.insert(
            "C031_Attack_Down".into(),
            BoxAnim { num_frames: 1, length: 1.28, rate_scale: 1.0, root_motion: false, offset: 0, step: None },
        );
        let mut pawn = Props::new();
        pawn.insert("Weight".into(), Value::Num(55.0));
        CharData {
            key: key.to_owned(),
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
                    graph: mvs_data::fighter::SlotGraph { root: -1, nodes: Vec::new(), cached: None },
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
                shapes: vec![BoxShape {
                    name: "Hit_Main".into(),
                    kind: BoxKind::Hit,
                    bone: Some("root".into()),
                    tags: vec!["GuitarHitBox".into()],
                    order: None,
                    is_2d: true,
                    capsule: false,
                    abs_scale: Some(true),
                    radius: 50.0,
                    half_height: 50.0,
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
                }],
                anims,
                skel: None,
                socket_axes: None,
                actors: None,
                bone_boxes: None,
            },
            box_data: F32s(vec![0.0, 0.0, 10.0, 20.0, 0.0, 1.0]),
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
                key: key.to_owned(),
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
                anim: mvs_data::def::SetExtra {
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
    fn export_tune_pack_and_install_char_mod_round_trip_across_stores() {
        let root = std::env::temp_dir().join(format!("mvs_charmod_test_{}", run_id()));
        let store_a = root.join("data_a").join("store");
        let store_b = root.join("data_b").join("store");
        make_base_store(&store_a, "buildA");
        make_base_store(&store_b, "buildB");

        // Install synthetic custom character into store_a/chars/.
        let layer_a = chars_dir(&store_a);
        std::fs::create_dir_all(&layer_a).expect("mkdir chars");
        let idx = Index {
            default_character: "shaggy".into(),
            default_stage: "trainingroomsmall".into(),
            characters: vec!["shaggy".into(), "marceline".into()],
            data_only: Vec::new(),
            match_needs: IndexMap::new(),
            stages: Vec::new(),
        };
        let cd = make_custom_char("marceline");
        let mut w = PackWriter::create(&layer_a.join("gamedata-r1.pack")).expect("create chars gd");
        w.add(mvs_data::path::INDEX, "application/octet-stream", &mvs_data::value::encode(&idx).expect("enc idx"))
            .expect("add idx");
        w.add(
            &mvs_data::path::char("marceline"),
            "application/octet-stream",
            &mvs_data::value::encode(&cd).expect("enc cd"),
        )
        .expect("add cd");
        let sum = w.finish().expect("finish chars gd");
        let mut kinds = IndexMap::new();
        kinds.insert(
            mvs_data::KIND.to_owned(),
            KindRecord {
                file: "gamedata-r1.pack".into(),
                version: mvs_data::KIND_VERSION,
                entries: sum.entries,
                bytes: sum.bytes,
                failed: 0,
                partial: false,
                reads: IndexMap::new(),
            },
        );
        let mut base = IndexMap::new();
        base.insert(mvs_data::KIND.to_owned(), "gamedata-buildA.pack".into());
        write_chars(
            &layer_a,
            &CharsManifest {
                format: CHARS_FORMAT,
                build_id: "buildA".into(),
                characters: vec![CharsEntry {
                    key: "marceline".into(),
                    file: "relaunch:C031".into(),
                    bytes: 1,
                    hash: "h".into(),
                    modified: 0,
                }],
                base,
                kinds,
            },
        )
        .expect("write chars manifest");

        // 1. Export tune JSON into store_a/../mods/marceline.tune.json and tweak Weight + meshScale.
        let tune_file = root.join("data_a").join("mods").join("marceline.tune.json");
        export_char_tune_file(&store_a, "marceline", &tune_file, false, true).expect("export tune");
        let mut parsed: CharTune =
            serde_json::from_str(&std::fs::read_to_string(&tune_file).expect("read tune")).expect("parse tune");
        parsed.mesh_scale = Some(0.85);
        parsed.pawn.insert("Weight".into(), Value::Num(48.0));
        std::fs::write(&tune_file, serde_json::to_string_pretty(&parsed).expect("ser tune")).expect("save tune");

        // 2. Pack into a single portable .mvschar bundle (auto-picks mods/marceline.tune.json!).
        let bundle = root.join("marceline.mvschar");
        pack_char_mod_file(&store_a, "marceline", None, &bundle).expect("pack .mvschar");

        // 3. Install into a DIFFERENT Open Beta store (buildB) and verify rebasing + live tune overlay!
        install_char_mod_file(&bundle, &store_b).expect("install .mvschar into store_b");
        let reopened = Store::open(&store_b).expect("open store_b");
        assert!(reopened.has_custom_chars());
        let loaded = mvs_data::char_data(&reopened, "marceline").expect("load tuned marceline");
        assert!((loaded.def.mesh_scale - 0.85).abs() < 1e-9);
        assert_eq!(loaded.fighter.pawn.get("Weight").and_then(Value::as_f64), Some(48.0));

        let _ = std::fs::remove_dir_all(&root);
    }
}
