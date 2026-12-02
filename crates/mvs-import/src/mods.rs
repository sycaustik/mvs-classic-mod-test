//! The mod layer: the look kinds' entries rebuilt over the player's mod paks, in `<store>/mods/`, beside the base
//! store that stays the beta's alone (`docs/mods-plan.md`).
//!
//! A mod import (`apply_mods`):
//! - opens each mod (one that does not read, or a 2024 game's, is refused), sorts its files by the classes of their
//!   headers, and opens the beta's paks with the mods over them, each mod's gameplay packages left out (`view`), and
//!   the look fields of the SkinData and CharacterData a mod gives laid over the beta's objects (`looks`);
//! - reads the base store's catalog again over the packages the mods give (a path may change class);
//! - runs every look kind of the store (`Kind::side`) through the import's waves over that pak set, with the store's
//!   kinds as the layer so far over the base (`StoreReads::over_layer`), each kind's list narrowed to the items the
//!   layer rebuilds: those whose recorded reads (the base pack's dependency file, `crate::deps`) the mods reach (a
//!   package base a mod gives any file of, an entry of the layer), and those the list finds only with the mods.
//!   menuscene, ui, atmosphere and banner, built from one scan every entry reads, are rebuilt whole once any of
//!   their reads is reached. A kind whose pack has no dependency file (a store imported before the record, every
//!   player's store until its next import) is rebuilt whole: no import of the base is forced;
//! - writes the layer's packs, its manifest (the mods with their bytes and hashes, the base's packs it was built
//!   over) and `report.json` (what each mod changes, its failures), then removes what the manifest does not name.
//!
//! An entry whose build fails keeps the beta's (the layer has none for it) and is listed with its mod.

pub mod looks;
mod view;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use indexmap::{IndexMap, IndexSet};
use mvs_pak::deps::Reads;
use mvs_pak::mods::{ModFailure, ModInfo, ModReport, ModTarget};
use mvs_pak::{BuildPaths, PakSet, setup};
use mvs_store::layer::{LAYER_FORMAT, LayerManifest, LayerMod, read_layer, write_layer};
use mvs_store::manage::{Asked, clean_store, read_manifest, staleness, write_synced};
use mvs_store::{Manifest, Pack};

use crate::catalog::{CATALOG_VERSION, overlay};
use crate::deps::Deps;
use crate::kind::{Cx, Failure, Item, Kind, Phase, Progress, Shared, Side};
use crate::kinds::KINDS;
use crate::reads::StoreReads;
use crate::run::memory::{Budget, Gate};
use crate::run::store_lock::StoreLock;
use crate::run::{Hooks, ImportError, ImportOptions, KindStatus, KindSummary, Switch, run_id, run_wave};

pub use looks::LookOverlay;
pub use view::{GAMEPLAY_CLASSES, LOOKS_SAME, LOOKS_UNUSED, ModFile, Taken, look_part, part_of};

/// The layer's folder inside a store folder.
pub fn layer_dir(store: &Path) -> PathBuf {
    mvs_store::layer::layer_dir(store)
}

/// The look kinds rebuilt whole when the mods reach any of their reads: each is built from one scan every entry
/// reads (`docs/mods-plan.md` "M0 answers").
pub const WHOLE_KINDS: &[&str] = &["menuscene", "ui", "atmosphere", "banner"];

/// The report's file in the layer's folder.
const REPORT: &str = "report.json";

/// Builds the mod layer of `opts.store` from `mods` (lowest priority first, as `mvs_pak::mods::mod_paks` lists
/// them) laid over `beta`, and writes its report beside it; no mods deletes the layer. The base store is never
/// written and has to be current. Kinds the sim reads (`gamedata`) are never in the layer.
pub fn apply_mods(
    beta: &Arc<PakSet>,
    mods: &[PathBuf],
    opts: &ImportOptions,
    progress: &(dyn Fn(Progress<'_>) + Sync),
) -> Result<ModReport, ImportError> {
    crate::run::memory::lower_priority();
    let dir = opts.store.as_path();
    let layer = layer_dir(dir);
    if !dir.is_dir() {
        return Err(ImportError::Kinds(format!("no store in {}: run the import first", dir.display())));
    }
    if mods.is_empty() {
        clear_layer(dir)?;
        return Ok(ModReport::default());
    }
    let _lock = StoreLock::take(dir)?;
    let build_id = match &opts.build_id {
        Some(b) => b.clone(),
        None => setup::build_id().map_err(|e| ImportError::Paks(e.to_string()))?,
    };
    // the base store has to be current: the layer is built over its packs and their records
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
    let view = view::open(beta, &paths, &base_catalog, mods).map_err(ImportError::Paks)?;
    let total = view.headers.len() as u64;
    progress(Progress { phase: Phase::Catalog, kind: None, done: 0, total, bytes: 0 });
    let (catalog, catalog_failed) = overlay(&base_catalog, &view.paks, &paths, &view.headers);
    progress(Progress { phase: Phase::Catalog, kind: None, done: total, total, bytes: 0 });
    drop(base_catalog);
    if opts.cancel.load(Ordering::Relaxed) {
        return Err(ImportError::Cancelled);
    }

    std::fs::create_dir_all(&layer).map_err(|e| ImportError::Io(layer.clone(), e))?;
    // what an earlier run left that no manifest names (a dead run's packs); the old layer's packs stay until the new
    // manifest is written
    let old = read_layer(&layer).ok().flatten();
    clean_store(&layer, old.as_ref().map(LayerManifest::as_manifest).as_ref(), &|_| false)?;
    let budget = opts.budget.unwrap_or_else(Budget::now);
    let pool = {
        let mut b = rayon::ThreadPoolBuilder::new().thread_name(|i| format!("mods {i}"));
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
    let cache = view.cache(&paths, budget.cache);
    let shared = Shared::default();
    let cx = Cx { paks: &view.paks, paths: &paths, cache: &cache, catalog: &catalog, shared: &shared, store: &reads };
    let gate = Gate::new(budget.entries);
    let failures = Mutex::new(catalog_failed);
    let failed_reads: crate::run::FailedReads = Mutex::new(Vec::new());
    let changed = view.changed();
    let select = |k: &dyn Kind, list: Vec<Item>| select_items(dir, &base, &reads, &changed, k, list);
    let hooks = Hooks { select: Some(&select), failed_reads: Some(&failed_reads) };

    // the look kinds of the store, in waves by their reads (the import's rule)
    let look: Vec<&dyn Kind> = kinds.iter().copied().filter(|k| k.side() == Side::Look).collect();
    let mut wave: Vec<usize> = vec![0; look.len()];
    for _ in 0..=look.len() {
        for (i, k) in look.iter().enumerate() {
            for &(r, _) in k.reads() {
                if let Some(j) = look.iter().position(|s| s.id() == r) {
                    wave[i] = wave[i].max(wave[j] + 1);
                }
            }
        }
    }
    let run = run_id();
    let waves = wave.iter().max().map_or(0, |w| w + 1);
    let mut failed_kinds: Vec<String> = Vec::new();
    let mut summaries: Vec<KindSummary> = Vec::new();
    for w in 0..waves {
        if opts.cancel.load(Ordering::Relaxed) {
            return Err(ImportError::Cancelled);
        }
        let ks: Vec<&dyn Kind> = look.iter().zip(&wave).filter(|(_, x)| **x == w).map(|(k, _)| *k).collect();
        let done = run_wave(&ks, &cx, &pool, &gate, &switch, &run, opts, &failed_kinds, &failures, &hooks, progress)?;
        failed_kinds.extend(done.iter().filter(|k| matches!(k.status, KindStatus::Failed(_))).map(|k| k.kind.clone()));
        summaries.extend(done);
    }
    if opts.cancel.load(Ordering::Relaxed) {
        return Err(ImportError::Cancelled);
    }
    drop(cache);

    let next = switch.next();
    let mut report = ModReport { mods: view.infos.clone() };
    let failures = failures.into_inner().unwrap_or_else(|e| e.into_inner());
    let failed_reads = failed_reads.into_inner().unwrap_or_else(|e| e.into_inner());
    let built = Built { dir, base: &base, layer: &layer, next: &next, summaries: &summaries };
    fill_report(&mut report, &view, &built, &failures, &failed_reads);

    let manifest = LayerManifest {
        format: LAYER_FORMAT,
        build_id,
        mods: mods.iter().zip(&view.infos).map(|(p, i)| layer_mod(p, i)).collect(),
        base: base.kinds.iter().map(|(k, r)| (k.clone(), r.file.clone())).collect(),
        kinds: next.kinds,
    };
    write_layer(&layer, &manifest)?;
    clean_store(&layer, Some(&manifest.as_manifest()), &|_| false)?;
    let text = serde_json::to_vec_pretty(&report).map_err(|e| ImportError::Kinds(format!("the report: {e}")))?;
    let report_tmp = layer.join(format!("{REPORT}.tmp"));
    write_synced(&report_tmp, &text)?;
    mvs_store::manage::rename_retry(&report_tmp, &layer.join(REPORT))?;
    Ok(report)
}

/// The pak set a mod import's look kinds read: the beta's paks with `mods` over them, each mod's gameplay packages
/// left out, refused mods left out, and the overlay of the look fields of the SkinData and CharacterData they give
/// (the dev CLI's import over them, `ImportOptions::overlay`, the layer's check).
pub fn mods_over(beta: &Arc<PakSet>, mods: &[PathBuf]) -> Result<(Arc<PakSet>, Option<Arc<LookOverlay>>), String> {
    let paths = Arc::new(BuildPaths::from_paks(beta).map_err(|e| e.to_string())?);
    // (the beta's catalog only names the classes of a package a mod gives the bulk of alone: never gameplay)
    let view = view::open(beta, &paths, &crate::catalog::Catalog::default(), mods)?;
    Ok((view.paks, view.overlay))
}

/// Whether the store in `dir` currently has an active mod layer manifest.
pub fn has_layer(dir: &Path) -> bool {
    layer_dir(dir).join(mvs_store::layer::LAYER_MANIFEST).is_file()
}

/// Removes `file` when present; ignores missing files and files still held open on Windows (`sweep_layer` removes
/// them once the store closes).
fn remove_optional(file: &Path) -> Result<(), ImportError> {
    match std::fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) => Ok(()),
        Err(e) => Err(ImportError::Io(file.to_path_buf(), e)),
    }
}

/// Deletes the layer of the store in `dir` under the store's lock (no mods: the store is the beta's alone). Removes
/// the manifest and report first and tolerates packs still held open by a live game on Windows until [`sweep_layer`]
/// runs after the store closes.
pub fn clear_layer(dir: &Path) -> Result<(), ImportError> {
    let _lock = StoreLock::take(dir)?;
    let layer = layer_dir(dir);
    if !layer.exists() {
        return Ok(());
    }
    for name in [
        mvs_store::layer::LAYER_MANIFEST,
        &format!("{}.tmp", mvs_store::layer::LAYER_MANIFEST),
        REPORT,
        &format!("{REPORT}.tmp"),
    ] {
        let p = layer.join(name);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ImportError::Io(p, e)),
        }
    }
    clean_store(&layer, None, &|_| false)?;
    // (remove the folder when empty; on Windows a pack still open in the running game leaves it until sweep_layer)
    let _ = std::fs::remove_dir(&layer);
    Ok(())
}

/// Cleans unreferenced packs left in the mod layer of `dir` after a live game closes its store (and removes the layer
/// folder when no manifest stays).
pub fn sweep_layer(dir: &Path) -> Result<(), ImportError> {
    let _lock = StoreLock::take(dir)?;
    let layer = layer_dir(dir);
    if !layer.is_dir() {
        return Ok(());
    }
    match read_layer(&layer) {
        Ok(Some(m)) => {
            clean_store(&layer, Some(&m.as_manifest()), &|_| false)?;
        }
        Ok(None) => {
            for name in [REPORT, &format!("{REPORT}.tmp"), &format!("{}.tmp", mvs_store::layer::LAYER_MANIFEST)] {
                remove_optional(&layer.join(name))?;
            }
            clean_store(&layer, None, &|_| false)?;
            let _ = std::fs::remove_dir(&layer);
        }
        Err(_) => {}
    }
    Ok(())
}

/// The manifest's line of a mod.
fn layer_mod(path: &Path, info: &ModInfo) -> LayerMod {
    LayerMod { file: info.file.clone(), bytes: info.bytes, hash: info.hash.clone(), modified: modified_ms(path) }
}

/// A file's last write time in milliseconds since 1970 (0 when it does not read).
fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

/// The items of `list` the layer rebuilds for kind `k`: those the base's pack and dependency file do not know (found
/// only with the mods), and those whose recorded reads the mods reach; all of them for a kind with no record, and
/// for a [`WHOLE_KINDS`] kind once one of its items is chosen.
fn select_items(
    dir: &Path,
    base: &Manifest,
    reads: &StoreReads,
    changed: &HashSet<&str>,
    k: &dyn Kind,
    list: Vec<Item>,
) -> Vec<Item> {
    let Some(rec) = base.kinds.get(k.id()) else { return list };
    let (Ok(pack), Some(deps)) = (Pack::open(k.id(), dir.join(&rec.file)), crate::deps::read(dir, &rec.file)) else {
        // no record (a store imported before the dependency files): the kind whole
        return list;
    };
    let layer: IndexMap<String, Arc<Pack>> =
        reads.layer_kinds().keys().filter_map(|kind| Some((kind.clone(), reads.layer_pack(kind)?))).collect();
    let chosen = |i: &Item| {
        let known = pack.has(&i.path) || deps.entries.contains_key(&i.path);
        !known || reached(&deps, &i.path, changed, &layer)
    };
    if WHOLE_KINDS.contains(&k.id()) {
        return if list.iter().any(chosen) { list } else { Vec::new() };
    }
    list.into_iter().filter(chosen).collect()
}

/// Whether the recorded reads of entry `path` hold a package base a mod gives or an entry of the layer (`@kind:*`:
/// any entry of the kind).
fn reached(deps: &Deps, path: &str, changed: &HashSet<&str>, layer: &IndexMap<String, Arc<Pack>>) -> bool {
    deps.reads_of(path).any(|key| match key.strip_prefix('@').and_then(|r| r.split_once(':')) {
        Some((kind, p)) => layer.get(kind).is_some_and(|l| p == "*" || l.has(p)),
        None => changed.contains(key),
    })
}

/// The mods whose winning files `reads` holds, in list order.
fn mods_of<'a>(reads: impl Iterator<Item = &'a str>, owner: &IndexMap<String, usize>) -> Vec<usize> {
    let mut out: Vec<usize> = reads.filter_map(|k| owner.get(k).copied()).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The folder of a package base (`a/b/c` of `a/b/c/d`).
fn folder(base: &str) -> &str {
    base.rfind('/').map_or("", |s| &base[..s])
}

/// What the run made, for its report.
struct Built<'a> {
    dir: &'a Path,
    base: &'a Manifest,
    layer: &'a Path,
    next: &'a Manifest,
    summaries: &'a [KindSummary],
}

/// Fills each mod's files, targets and failures from the view, the layer's records and the run's failures.
fn fill_report(
    report: &mut ModReport,
    view: &view::View,
    built: &Built<'_>,
    failures: &[Failure],
    failed_reads: &[(String, String, Reads)],
) {
    // a SkinData or CharacterData is what the look fields the run took of the mod's own object change (none: the
    // file is not read, another mod's wins, or the beta has no such package)
    let taken = view.overlay.as_ref().map(|o| o.taken()).unwrap_or_default();
    let none = IndexSet::new();
    let fields_of = |m: usize, g: &ModFile| -> Option<&IndexSet<&'static str>> {
        (g.in_beta && view.owner.get(&g.base) == Some(&m)).then(|| taken.get(&(m, g.base.clone())).unwrap_or(&none))
    };
    let part = |m: usize, g: &ModFile| -> &'static str {
        if g.taken == Taken::LookFields { look_part(g, fields_of(m, g)) } else { part_of(g) }
    };
    for (m, (info, files)) in report.mods.iter_mut().zip(&view.files).enumerate() {
        info.files = files.iter().map(|g| (g.path.clone(), part(m, g).to_string())).collect();
        info.looks = files
            .iter()
            .filter(|g| g.taken == Taken::LookFields)
            .filter_map(|g| Some((g.path.clone(), fields_of(m, g)?.iter().map(|f| f.to_string()).collect())))
            .collect();
    }
    // a mod's SkinData or CharacterData whose object did not read: the beta's stays
    for ((m, base), why) in view.overlay.as_ref().map(|o| o.failed()).unwrap_or_default() {
        let path = view.files[m].iter().find(|g| g.base == base).map_or(base.clone(), |g| g.path.clone());
        report.mods[m].failures.push(ModFailure { path, kind: "looks".into(), reason: why });
    }
    // a failed build goes to the mods whose files it read, else to the mod whose package it names
    for f in failures {
        let reads = failed_reads.iter().find(|(k, p, _)| *k == f.kind && *p == f.path).map(|(_, _, r)| r);
        let mut to = reads.map(|r| mods_of(r.iter(), &view.owner)).unwrap_or_default();
        if to.is_empty()
            && let Some(m) = view.paths_base(&f.path).and_then(|b| view.owner.get(&b).copied())
        {
            to.push(m);
        }
        for m in to {
            report.mods[m].failures.push(ModFailure {
                path: f.path.clone(),
                kind: f.kind.clone(),
                reason: f.message.clone(),
            });
        }
    }
    // a kind that failed whole is every mod's failure
    for s in built.summaries {
        if let KindStatus::Failed(why) = &s.status {
            for m in report.mods.iter_mut().filter(|m| m.refused.is_none()) {
                m.failures.push(ModFailure { path: String::new(), kind: s.kind.clone(), reason: why.clone() });
            }
        }
    }
    // targets: the fighters and stages whose entries read a mod's files; their parts, the mod's files they read or
    // that lie in the folders they read from
    let names = fighter_names(built.dir, built.base);
    let mut reach: IndexMap<String, (HashSet<String>, HashSet<String>)> = IndexMap::new();
    for kind in ["fighter", "stagedraw", "scenery"] {
        let mut sources: Vec<(&Path, &str)> = Vec::new();
        if let Some(r) = built.base.kinds.get(kind) {
            sources.push((built.dir, &r.file));
        }
        if let Some(r) = built.next.kinds.get(kind) {
            sources.push((built.layer, &r.file));
        }
        for (d, file) in sources {
            let Some(deps) = crate::deps::read(d, file) else { continue };
            for path in deps.entries.keys() {
                let key = path.rsplit('/').next().and_then(|n| n.split('.').next()).unwrap_or(path).to_lowercase();
                let e = reach.entry(key).or_default();
                for k in deps.reads_of(path).filter(|k| !k.starts_with('@')) {
                    e.0.insert(k.to_string());
                    e.1.insert(folder(k).to_string());
                }
            }
        }
    }
    for (m, info) in report.mods.iter_mut().enumerate() {
        let mine: Vec<&ModFile> =
            view.files[m].iter().filter(|g| g.taken != Taken::Ignored && view.owner.get(&g.base) == Some(&m)).collect();
        let parts_of = |g: &ModFile| -> Option<&'static str> {
            Some(part(m, g)).filter(|p| *p != LOOKS_SAME && *p != LOOKS_UNUSED)
        };
        for (key, (bases, folders)) in &reach {
            if !mine.iter().any(|g| bases.contains(&g.base)) {
                continue;
            }
            let parts: IndexSet<&str> = mine
                .iter()
                .filter(|g| bases.contains(&g.base) || folders.contains(folder(&g.base)))
                .filter_map(|g| parts_of(g))
                .collect();
            let name = names.get(key).cloned().unwrap_or_else(|| key.clone());
            info.changes.push(ModTarget {
                key: key.clone(),
                name,
                parts: parts.into_iter().map(str::to_string).collect(),
            });
        }
    }
}

impl view::View {
    /// The package base of an entry path that names a build object (`/Game/A/B.B`), when a mod gives it.
    fn paths_base(&self, path: &str) -> Option<String> {
        let (pkg, _) = mvs_pak::paths::split_object_path(path);
        self.files.iter().flatten().find(|g| g.path.eq_ignore_ascii_case(pkg)).map(|g| g.base.clone())
    }
}

/// The fighters' display names as the base store's menu bundle gives them (the player's text), by key.
fn fighter_names(dir: &Path, base: &Manifest) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    let Some(rec) = base.kinds.get("ui") else { return out };
    let Ok(pack) = Pack::open("ui", dir.join(&rec.file)) else { return out };
    let Some(path) = pack.paths().find(|p| p.ends_with("/menu.menu")).map(str::to_owned) else { return out };
    let Ok(bytes) = pack.bytes(&path) else { return out };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return out };
    if let Some(f) = v.get("fighters").and_then(|f| f.as_object()) {
        for (key, info) in f {
            if let Some(n) = info.get("displayName").and_then(|n| n.as_str()).filter(|n| !n.is_empty()) {
                out.insert(key.to_lowercase(), n.to_string());
            }
        }
    }
    out
}

/// Whether the layer in `store` was built from exactly `mods` (files, sizes, hashes) over the base store as it is
/// now (each kind's version and build): false means `apply_mods` has to run before the game starts.
pub fn mods_current(store: &Path, mods: &[PathBuf]) -> bool {
    let layer = layer_dir(store);
    if mods.is_empty() {
        return !has_layer(store);
    }
    let (Ok(Some(l)), Ok(Some(base))) = (read_layer(&layer), read_manifest(store)) else { return false };
    if !l.current_for(&base) || l.mods.len() != mods.len() {
        return false;
    }
    // each kind of the registry the base holds at the version this importer builds
    if KINDS.iter().any(|k| k.stored() && base.kinds.get(k.id()).is_some_and(|r| r.version != k.version())) {
        return false;
    }
    mods.iter().zip(&l.mods).all(|(p, m)| {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Ok(meta) = std::fs::metadata(p) else { return false };
        if name != m.file || meta.len() != m.bytes {
            return false;
        }
        // the write time first; the hash only when it moved
        modified_ms(p) == m.modified || mvs_pak::mods::hash_file(p).is_ok_and(|(_, h)| h == m.hash)
    })
}

/// The report of the layer in `store`, when there is one.
pub fn read_report(store: &Path) -> Option<ModReport> {
    let text = std::fs::read_to_string(layer_dir(store).join(REPORT)).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests;
