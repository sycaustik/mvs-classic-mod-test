//! Custom character layer builder (`<store>/chars/`): mounts validated custom character `.pak` files over the beta
//! (blocking overwrites of vanilla gameplay assets), runs the import pipeline with [`ExtraRoster`] in `Cx::shared`,
//! writes additive `gamedata` (extended `Index` + `/GameData/Char/<custom>` only) and look/asset packs, and manages
//! Windows-safe clear/sweep/staleness checks.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;
use mvs_pak::deps::file_base;
use mvs_pak::mods::hash_file;
use mvs_pak::{BuildPaths, PakSet, setup};
use mvs_store::chars_layer::{
    CHARS_FORMAT, CHARS_MANIFEST, CharsEntry, CharsManifest, chars_dir, read_chars, write_chars,
};
use mvs_store::manage::{Asked, clean_store, read_manifest, rename_retry, staleness, write_synced};
use mvs_store::{Manifest, Pack};
use mvs_uasset::PackageCache;
use mvs_uasset::package::FileSource;

use super::discover::{inspect_pak, is_relaunch_pak};
use super::spec::{CustomCharSpec, into_extra_fighter, load_spec, validate_key};
use super::{CustomCharEntryReport, CustomCharReport, CustomCharSource};
use crate::catalog::{CATALOG_VERSION, overlay};
use crate::deps::Deps;
use crate::fighter_port::{ExtraFighter, ExtraRoster};
use crate::game::{exported, fighter_entry_path, particles_index_path};
use crate::kind::{Cx, Item, Kind, Phase, Progress, Shared};
use crate::kinds::KINDS;
use crate::mods::GAMEPLAY_CLASSES;
use crate::reads::StoreReads;
use crate::run::memory::{Budget, Gate};
use crate::run::store_lock::StoreLock;
use crate::run::{Hooks, ImportError, ImportOptions, KindStatus, Switch, run_id, run_wave};

/// The report file inside `<store>/chars/`.
const REPORT: &str = "report.json";

/// Kinds that aggregate the full roster and must be rebuilt whole into `<store>/chars/` when custom characters exist.
const WHOLE_CHARS_KINDS: &[&str] = &["ui", "menuscene"];

/// Whether `<store>/chars/` currently has an active custom character layer manifest.
pub fn has_chars_layer(dir: &Path) -> bool {
    chars_dir(dir).join(CHARS_MANIFEST).is_file()
}

/// Reads the custom character build report in `dir`, when present.
pub fn read_chars_report(dir: &Path) -> Option<CustomCharReport> {
    let text = std::fs::read_to_string(chars_dir(dir).join(REPORT)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Removes `file` when present; ignores missing files and files held open on Windows until [`sweep_chars_layer`].
fn remove_optional(file: &Path) -> Result<(), ImportError> {
    match std::fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) => Ok(()),
        Err(e) => Err(ImportError::Io(file.to_path_buf(), e)),
    }
}

/// Deletes the custom character layer `<store>/chars/` under the store's lock. Removes the manifest and report first
/// and tolerates packs still held open on Windows until [`sweep_chars_layer`] runs after the store closes.
pub fn clear_chars_layer(dir: &Path) -> Result<(), ImportError> {
    let _lock = StoreLock::take(dir)?;
    let layer = chars_dir(dir);
    if !layer.exists() {
        return Ok(());
    }
    for name in [CHARS_MANIFEST, &format!("{CHARS_MANIFEST}.tmp"), REPORT, &format!("{REPORT}.tmp")] {
        let p = layer.join(name);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ImportError::Io(p, e)),
        }
    }
    clean_store(&layer, None, &|_| false)?;
    let _ = std::fs::remove_dir(&layer);
    Ok(())
}

/// Cleans unreferenced packs left in `<store>/chars/` after a live game closes its store (and removes the folder when
/// no manifest stays).
pub fn sweep_chars_layer(dir: &Path) -> Result<(), ImportError> {
    let _lock = StoreLock::take(dir)?;
    let layer = chars_dir(dir);
    if !layer.is_dir() {
        return Ok(());
    }
    match read_chars(&layer) {
        Ok(Some(m)) => {
            clean_store(&layer, Some(&m.as_manifest()), &|_| false)?;
        }
        Ok(None) => {
            for name in [REPORT, &format!("{REPORT}.tmp"), &format!("{CHARS_MANIFEST}.tmp")] {
                remove_optional(&layer.join(name))?;
            }
            clean_store(&layer, None, &|_| false)?;
            let _ = std::fs::remove_dir(&layer);
        }
        Err(_) => {}
    }
    Ok(())
}

/// A file's last write time in milliseconds since 1970 (0 when unreadable).
fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

/// The primary hashed file representing a [`CustomCharSource`] (its `.pak`, else its `.json`).
fn source_file(src: &CustomCharSource) -> Option<&Path> {
    src.pak.as_deref().or(src.spec_path.as_deref())
}

/// Whether `<store>/chars/` matches `sources` over the current base store.
pub fn chars_current(store: &Path, sources: &[CustomCharSource]) -> bool {
    let layer = chars_dir(store);
    if sources.is_empty() {
        return !has_chars_layer(store);
    }
    let (Ok(Some(m)), Ok(Some(base))) = (read_chars(&layer), read_manifest(store)) else { return false };
    if !m.current_for(&base) || m.characters.len() != sources.len() {
        return false;
    }
    if KINDS.iter().any(|k| k.stored() && base.kinds.get(k.id()).is_some_and(|r| r.version != k.version())) {
        return false;
    }
    sources.iter().zip(&m.characters).all(|(src, entry)| {
        let Some(p) = source_file(src) else { return false };
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Ok(meta) = std::fs::metadata(p) else { return false };
        if name != entry.file || meta.len() != entry.bytes {
            return false;
        }
        modified_ms(p) == entry.modified || hash_file(p).is_ok_and(|(_, h)| h == entry.hash)
    })
}

/// Builds the opt-in custom character layer `<store>/chars/` from `sources` laid over `beta`. Passing an empty slice
/// clears the layer. The base store is never modified and must be current; vanilla fighters and stages in `gamedata`
/// are never overwritten.
pub fn apply_custom_chars(
    beta: &Arc<PakSet>,
    sources: &[CustomCharSource],
    opts: &ImportOptions,
    progress: &(dyn Fn(Progress<'_>) + Sync),
) -> Result<CustomCharReport, ImportError> {
    crate::run::memory::lower_priority();
    let dir = opts.store.as_path();
    let layer = chars_dir(dir);
    if !dir.is_dir() {
        return Err(ImportError::Kinds(format!("no store in {}: run the import first", dir.display())));
    }
    if sources.is_empty() {
        clear_chars_layer(dir)?;
        return Ok(CustomCharReport::default());
    }
    let _lock = StoreLock::take(dir)?;
    let build_id = match &opts.build_id {
        Some(b) => b.clone(),
        None => setup::build_id().map_err(|e| ImportError::Paks(e.to_string()))?,
    };
    let kinds: Vec<&dyn Kind> = KINDS.iter().copied().filter(|k| k.stored()).collect();
    let asked: Vec<Asked<'_>> =
        kinds.iter().map(|k| Asked { id: k.id(), version: k.version(), reads: k.reads() }).collect();
    let st = staleness(dir, &build_id, CATALOG_VERSION, &asked, false);
    let Some(base) = st.manifest.filter(|m| m.build_id == build_id) else {
        return Err(ImportError::Kinds("the store is not this build's: run the import first".into()));
    };
    if st.catalog || !st.kinds.is_empty() {
        return Err(ImportError::Kinds(format!(
            "the store is not current (stale: {}): run the import first",
            if st.catalog { "the catalog".to_string() } else { st.kinds.join(", ") }
        )));
    }
    if opts.cancel.load(Ordering::Relaxed) {
        return Err(ImportError::Cancelled);
    }

    let paths = Arc::new(BuildPaths::from_paks(beta).map_err(|e| ImportError::Paks(e.to_string()))?);
    let catalog_file = base.catalog.as_ref().expect("a current store names its catalog");
    let base_catalog = crate::run::read_catalog(&dir.join(catalog_file))?;

    // Map lower-cased package bases that exist in the beta as gameplay packages so custom character paks can never
    // silently overwrite vanilla beta gameplay data.
    let beta_gameplay_bases: HashSet<String> = base_catalog
        .packages
        .iter()
        .filter(|(_, exps)| {
            exps.iter().any(|(_, c)| GAMEPLAY_CLASSES.contains(&base_catalog.classes[*c as usize].as_str()))
        })
        .filter_map(|(pkg, _)| paths.package_file(pkg).map(|f| f.to_ascii_lowercase()))
        .collect();

    let mut extra_fighters: Vec<ExtraFighter> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut mount_paks: Vec<PathBuf> = Vec::new();
    let mut manifest_entries: Vec<CharsEntry> = Vec::new();
    let mut report = CustomCharReport::default();

    for src in sources {
        let label = source_file(src)
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "(inline)".into());
        let mut entry_rep = CustomCharEntryReport { file: label.clone(), ..Default::default() };

        // Hash the primary file for manifest staleness tracking.
        let (bytes, hash, modified) = match source_file(src) {
            Some(p) => match hash_file(p) {
                Ok((b, h)) => (b, h, modified_ms(p)),
                Err(e) => {
                    entry_rep.refused = Some(format!("{}: {e}", p.display()));
                    report.entries.push(entry_rep);
                    continue;
                }
            },
            None => (0, String::new(), 0),
        };

        let explicit_spec: Option<CustomCharSpec> = if let Some(s) = &src.spec {
            Some(s.clone())
        } else if let Some(sp) = &src.spec_path {
            match load_spec(sp) {
                Ok(s) => Some(s),
                Err(e) => {
                    entry_rep.refused = Some(e);
                    report.entries.push(entry_rep);
                    continue;
                }
            }
        } else {
            None
        };

        let inspection = if let Some(pak) = &src.pak {
            if is_relaunch_pak(pak) {
                entry_rep.refused =
                    Some("UE5 IoStore (.utoc/.ucas) relaunch pak; convert via relaunch pipeline first".into());
                report.entries.push(entry_rep);
                continue;
            }
            match inspect_pak(pak, Some(beta), Some(&paths)) {
                Ok(insp) => Some(insp),
                Err(e) => {
                    entry_rep.refused = Some(e);
                    report.entries.push(entry_rep);
                    continue;
                }
            }
        } else {
            None
        };

        if let Some(insp) = &inspection {
            entry_rep.warnings.extend(insp.warnings.clone());
            for col in &insp.vanilla_collisions {
                entry_rep.warnings.push(format!("ignored overwrite of vanilla CharacterData {col}"));
            }
        }

        let resolved: Result<Vec<ExtraFighter>, String> = match (explicit_spec, inspection.as_ref()) {
            (Some(spec), Some(insp)) => {
                let disc = insp
                    .discovered
                    .iter()
                    .find(|d| {
                        spec.character_data
                            .as_deref()
                            .zip(d.character_data.as_deref())
                            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
                    })
                    .or_else(|| (insp.discovered.len() == 1).then(|| &insp.discovered[0]));
                into_extra_fighter(spec, disc).map(|f| vec![f])
            }
            (Some(spec), None) => into_extra_fighter(spec, None).map(|f| vec![f]),
            (None, Some(insp)) => {
                if insp.discovered.is_empty() {
                    Err("no CharacterData discovered in pak and no JSON manifest beside it".into())
                } else {
                    insp.discovered
                        .iter()
                        .map(|d| {
                            validate_key(&d.suggested_key)?;
                            let spec = CustomCharSpec {
                                key: d.suggested_key.clone(),
                                playable: true,
                                ..CustomCharSpec::default()
                            };
                            into_extra_fighter(spec, Some(d))
                        })
                        .collect()
                }
            }
            (None, None) => Err("empty custom character source".into()),
        };

        let fighters = match resolved {
            Ok(fs) => fs,
            Err(e) => {
                entry_rep.refused = Some(e);
                report.entries.push(entry_rep);
                continue;
            }
        };

        let mut dup = None;
        for f in &fighters {
            if !seen_keys.insert(f.key.clone()) {
                dup = Some(f.key.clone());
                break;
            }
        }
        if let Some(k) = dup {
            entry_rep.refused = Some(format!("duplicate custom character key {k:?}"));
            report.entries.push(entry_rep);
            continue;
        }

        if let Some(pak) = &src.pak {
            mount_paks.push(pak.clone());
        }
        for f in fighters {
            entry_rep.keys.push(f.key.clone());
            manifest_entries.push(CharsEntry {
                key: f.key.clone(),
                file: label.clone(),
                bytes,
                hash: hash.clone(),
                modified,
            });
            extra_fighters.push(f);
        }
        report.entries.push(entry_rep);
    }

    if extra_fighters.is_empty() {
        clear_chars_layer(dir)?;
        return Ok(report);
    }

    // Mount custom paks over beta, skipping any package base that would overwrite a beta gameplay package.
    let nbeta = beta.pak_files().len();
    let mut all_paks: Vec<PathBuf> = beta.pak_files().to_vec();
    all_paks.extend(mount_paks.iter().cloned());
    let skip = |p: usize, path: &str| p >= nbeta && beta_gameplay_bases.contains(&file_base(path));
    let merged_paks = Arc::new(beta.open_like(&all_paks, &skip).map_err(|e| ImportError::Paks(e.to_string()))?);

    let mut changed_bases: HashSet<String> = HashSet::new();
    let mut headers: Vec<String> = Vec::new();
    for e in merged_paks.entries() {
        if e.pak < nbeta {
            continue;
        }
        changed_bases.insert(file_base(&e.path));
        let low = e.path.to_ascii_lowercase();
        if low.ends_with(".uasset") || low.ends_with(".umap") {
            headers.push(e.path.clone());
        }
    }
    let total = headers.len() as u64;
    progress(Progress { phase: Phase::Catalog, kind: None, done: 0, total, bytes: 0 });
    let (catalog, catalog_failed) = overlay(&base_catalog, &merged_paks, &paths, &headers);
    progress(Progress { phase: Phase::Catalog, kind: None, done: total, total, bytes: 0 });
    drop(base_catalog);
    if opts.cancel.load(Ordering::Relaxed) {
        return Err(ImportError::Cancelled);
    }

    std::fs::create_dir_all(&layer).map_err(|e| ImportError::Io(layer.clone(), e))?;
    let old = read_chars(&layer).ok().flatten();
    clean_store(&layer, old.as_ref().map(CharsManifest::as_manifest).as_ref(), &|_| false)?;

    let budget = opts.budget.unwrap_or_else(Budget::now);
    let pool = {
        let mut b = rayon::ThreadPoolBuilder::new().thread_name(|i| format!("chars {i}"));
        if let Some(n) = opts.threads {
            b = b.num_threads(n.max(1));
        }
        b.build().map_err(|e| ImportError::Kinds(format!("the thread pool: {e}")))?
    };

    let reads = StoreReads::over_layer(dir, &base, &layer);
    let empty = Manifest {
        format: mvs_store::STORE_FORMAT,
        build_id: build_id.clone(),
        catalog: None,
        catalog_version: None,
        kinds: Default::default(),
    };
    let switch = Switch::gathering(&layer, &reads, empty);
    let cache = PackageCache::new(merged_paks.clone() as Arc<dyn FileSource>, paths.clone(), budget.cache);
    let shared = Shared::default();
    let extra_keys: HashSet<String> = extra_fighters.iter().map(|f| f.key.clone()).collect();
    shared.insert(ExtraRoster { fighters: extra_fighters });

    let cx = Cx { paks: &merged_paks, paths: &paths, cache: &cache, catalog: &catalog, shared: &shared, store: &reads };
    let gate = Gate::new(budget.entries);
    let failures = Mutex::new(catalog_failed);
    let changed_refs: HashSet<&str> = changed_bases.iter().map(String::as_str).collect();
    let select =
        |k: &dyn Kind, list: Vec<Item>| select_char_items(dir, &base, &reads, &changed_refs, &extra_keys, k, list);
    let hooks = Hooks { select: Some(&select), failed_reads: None };

    // Topological waves across all stored kinds (gamedata runs before fighter, menuscene, ui, particles, material).
    let mut wave: Vec<usize> = vec![0; kinds.len()];
    for _ in 0..=kinds.len() {
        for (i, k) in kinds.iter().enumerate() {
            for &(r, _) in k.reads() {
                if let Some(j) = kinds.iter().position(|s| s.id() == r) {
                    wave[i] = wave[i].max(wave[j] + 1);
                }
            }
        }
    }
    let run = run_id();
    let waves = wave.iter().max().map_or(0, |w| w + 1);
    let mut failed_kinds: Vec<String> = Vec::new();
    for w in 0..waves {
        if opts.cancel.load(Ordering::Relaxed) {
            return Err(ImportError::Cancelled);
        }
        let ks: Vec<&dyn Kind> = kinds.iter().zip(&wave).filter(|(_, x)| **x == w).map(|(k, _)| *k).collect();
        let done = run_wave(&ks, &cx, &pool, &gate, &switch, &run, opts, &failed_kinds, &failures, &hooks, progress)?;
        failed_kinds.extend(done.iter().filter(|k| matches!(k.status, KindStatus::Failed(_))).map(|k| k.kind.clone()));
    }
    if opts.cancel.load(Ordering::Relaxed) {
        return Err(ImportError::Cancelled);
    }
    drop(cache);

    let next = switch.next();
    for f in failures.into_inner().unwrap_or_else(|e| e.into_inner()) {
        report.failures.push(format!("{} {}: {}", f.kind, f.path, f.message));
    }

    let manifest = CharsManifest {
        format: CHARS_FORMAT,
        build_id,
        characters: manifest_entries,
        base: base.kinds.iter().map(|(k, r)| (k.clone(), r.file.clone())).collect(),
        kinds: next.kinds,
    };
    write_chars(&layer, &manifest)?;
    clean_store(&layer, Some(&manifest.as_manifest()), &|_| false)?;

    let text = serde_json::to_vec_pretty(&report).map_err(|e| ImportError::Kinds(format!("chars report: {e}")))?;
    let report_tmp = layer.join(format!("{REPORT}.tmp"));
    write_synced(&report_tmp, &text)?;
    rename_retry(&report_tmp, &layer.join(REPORT))?;
    Ok(report)
}

/// Selects the additive entries written into `<store>/chars/` for kind `k`.
/// - `gamedata`: strictly `/GameData/Index.Index` + `/GameData/Char/<custom>.<custom>` only (never vanilla chars/stages).
/// - `fighter`: only the custom character entries.
/// - `ui`, `menuscene`: rebuilt whole so Character Select, Lab, Podium, and Prematch include the new characters.
/// - `particles`: index entry plus any newly added or reached particle systems.
/// - all other kinds: any entry absent from base or reached by custom pak reads / earlier layer packs.
fn select_char_items(
    dir: &Path,
    base: &Manifest,
    reads: &StoreReads,
    changed: &HashSet<&str>,
    extra_keys: &HashSet<String>,
    k: &dyn Kind,
    list: Vec<Item>,
) -> Vec<Item> {
    if k.id() == mvs_data::KIND {
        let want: HashSet<String> = std::iter::once(mvs_data::path::INDEX.to_owned())
            .chain(extra_keys.iter().map(|key| mvs_data::path::char(key)))
            .collect();
        return list.into_iter().filter(|i| want.contains(&i.path)).collect();
    }
    if k.id() == "fighter" {
        let want: HashSet<String> = extra_keys.iter().map(|key| exported(&fighter_entry_path(key))).collect();
        return list.into_iter().filter(|i| want.contains(&i.path)).collect();
    }
    if WHOLE_CHARS_KINDS.contains(&k.id()) {
        return list;
    }
    let Some(rec) = base.kinds.get(k.id()) else { return list };
    let (Ok(pack), Some(deps)) = (Pack::open(k.id(), dir.join(&rec.file)), crate::deps::read(dir, &rec.file)) else {
        return list;
    };
    let layer: IndexMap<String, Arc<Pack>> =
        reads.layer_kinds().keys().filter_map(|kind| Some((kind.clone(), reads.layer_pack(kind)?))).collect();
    let particles_idx = (k.id() == "particles").then(particles_index_path);
    list.into_iter()
        .filter(|i| {
            if particles_idx.as_deref() == Some(i.path.as_str()) {
                return true;
            }
            let known = pack.has(&i.path) || deps.entries.contains_key(&i.path);
            !known || reached(&deps, &i.path, changed, &layer)
        })
        .collect()
}

fn reached(deps: &Deps, path: &str, changed: &HashSet<&str>, layer: &IndexMap<String, Arc<Pack>>) -> bool {
    deps.reads_of(path).any(|key| match key.strip_prefix('@').and_then(|r| r.split_once(':')) {
        Some((kind, p)) => layer.get(kind).is_some_and(|l| p == "*" || l.has(p)),
        None => changed.contains(key),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_and_sweep_chars_layer_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("mvs_chars_layer_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        assert!(!has_chars_layer(&tmp));
        assert!(chars_current(&tmp, &[]));

        let layer = chars_dir(&tmp);
        std::fs::create_dir_all(&layer).unwrap();
        let m = CharsManifest {
            format: CHARS_FORMAT,
            build_id: "test".into(),
            characters: vec![CharsEntry {
                key: "marceline".into(),
                file: "marceline_P.pak".into(),
                bytes: 12,
                hash: "abc".into(),
                modified: 0,
            }],
            base: IndexMap::new(),
            kinds: IndexMap::new(),
        };
        write_chars(&layer, &m).unwrap();
        std::fs::write(layer.join(REPORT), b"{}").unwrap();
        assert!(has_chars_layer(&tmp));
        assert!(!chars_current(&tmp, &[]));

        clear_chars_layer(&tmp).unwrap();
        assert!(!has_chars_layer(&tmp));
        assert!(!layer.exists());

        // Sweeping an already-absent layer is a clean no-op.
        sweep_chars_layer(&tmp).unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
