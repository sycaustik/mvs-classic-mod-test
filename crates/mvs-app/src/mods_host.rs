//! (the port's own) In-game Mods host: drives `mvs_ui::menu::mods::ModsState` on the running game's `Shell`,
//! reusing the launcher's mod folder watch, `.pak`/`.zip` add thread and `--import-worker mods` child process, and
//! signalling a live store hot-reload (`reload_ready`) once an apply succeeds.

use std::path::{Path, PathBuf};

use mvs_settings::Settings;
use mvs_ui::launcher::import_view::{ImportEvent, ImportPhase};
use mvs_ui::launcher::words as w;
use mvs_ui::menu::mods::{ModCmd, ModsState};

use crate::import::serve::read_setup;
use crate::import::{ImportRequest, Worker, WorkerOp};
use crate::launcher::mods::{Mods, Stamp, stamp};
use crate::launcher::setup_os::{self, data_root};
use crate::platform::Window;

/// Where the beta paks come from for an in-game mod apply.
#[derive(Clone, Debug, PartialEq, Eq)]
enum BetaSource {
    /// Normal player install: `setup.json` in `data_root`.
    Setup,
    /// Developer run: explicit paks folder (`MVS_PAKS` or `local.json` beside the store).
    Explicit(PathBuf),
}

/// The in-game mod manager state held on `Shell` so background builds and stamps survive menu transitions and
/// store hot-reloads.
#[derive(Debug)]
pub struct ModsHost {
    mods: Mods,
    worker: Option<Worker>,
    applying_stamp: Option<Stamp>,
    built_stamp: Option<Stamp>,
    progress: String,
    reload_ready: bool,
    report_loaded: bool,
}

impl ModsHost {
    pub fn new(data: &Path) -> ModsHost {
        ModsHost {
            mods: Mods::new(data),
            worker: None,
            applying_stamp: None,
            built_stamp: None,
            progress: String::new(),
            reload_ready: false,
            report_loaded: false,
        }
    }

    /// True when a background mod apply completed and the store is ready to hot-reload.
    pub fn reload_ready(&self) -> bool {
        self.reload_ready
    }

    /// Clears the pending hot-reload flag once the program begins reloading the store.
    pub fn take_reload_ready(&mut self) -> bool {
        std::mem::take(&mut self.reload_ready)
    }

    /// Records a reload failure (e.g., if reopening over a broken layer had to fall back to the base store).
    pub fn set_failed(&mut self, why: String) {
        self.mods.failed = Some(why);
        self.built_stamp = None;
    }

    /// Refreshes the cached report after `Shell::reload_store` opens the store again.
    pub fn on_store_reloaded(&mut self, store: &Path) {
        self.mods.read_report(store);
        self.report_loaded = true;
    }

    /// Polls folder changes, drag-and-drop files and any running background worker, then pushes the latest state into
    /// `st` before the menu frame draws.
    pub fn poll(
        &mut self,
        st: &mut ModsState,
        window: &mut Window,
        data: &Path,
        settings: &Settings,
        store: Option<&Path>,
    ) {
        let dropped = window.take_dropped();
        if st.open && !dropped.is_empty() && self.worker.is_none() {
            self.mods.add(&dropped);
        }
        if st.wanted {
            if self.worker.is_none() {
                self.mods.reload();
            } else {
                self.mods.rescan();
            }
            if let Some(dir) = store {
                self.mods.read_report(dir);
                self.report_loaded = true;
            }
        } else if st.open {
            if !self.report_loaded
                && let Some(dir) = store
            {
                self.mods.read_report(dir);
                self.report_loaded = true;
            }
            self.mods.poll();
        }
        self.poll_worker(store);
        let can_apply = self.can_apply(data, settings, store);
        self.push_state(st, store, can_apply);
    }

    /// Runs commands emitted by `ModsBrowser` during the frame (`ToggleUse`, `Toggle`, `Move`, `OpenFolder`, `Add`,
    /// `Apply`, `Cancel`, `DisableAllAndApply`).
    pub fn serve_cmds(
        &mut self,
        st: &mut ModsState,
        window: &Window,
        data: &Path,
        settings: &Settings,
        store: Option<&Path>,
    ) {
        let cmds = std::mem::take(&mut st.cmds);
        if cmds.is_empty() {
            return;
        }
        let mut changed = false;
        for cmd in cmds {
            match cmd {
                ModCmd::ToggleUse => {
                    self.mods.failed = None;
                    self.mods.toggle_use();
                    changed = true;
                }
                ModCmd::Toggle { file } => {
                    self.mods.failed = None;
                    self.mods.toggle(&file);
                    changed = true;
                }
                ModCmd::Move { file, to } => {
                    self.mods.failed = None;
                    self.mods.move_to(&file, to);
                    changed = true;
                }
                ModCmd::OpenFolder { select } => {
                    let dir = self.mods.dir().to_path_buf();
                    let _ = std::fs::create_dir_all(&dir);
                    let target = select
                        .as_deref()
                        .filter(|f| mvs_pak::mods::plain_name(f))
                        .map(|f| f.split('/').fold(dir.clone(), |p, part| p.join(part)))
                        .filter(|p| p.is_file());
                    let res = match target {
                        Some(file) => setup_os::show_in_folder(&file),
                        None => setup_os::open_folder(&dir),
                    };
                    if let Err(e) = res {
                        eprintln!("mvs: mods: open {}: {e}", dir.display());
                    }
                }
                ModCmd::Add => {
                    if let Some(file) =
                        setup_os::pick_file(window.hwnd, w::PICK_MOD, &[(w::PICK_MOD_TYPES, "*.pak;*.zip")])
                    {
                        self.mods.add(&[file]);
                        changed = true;
                    }
                }
                ModCmd::Apply => {
                    self.start_apply(data, settings, store);
                    changed = true;
                }
                ModCmd::Cancel => {
                    if let Some(wk) = self.worker.as_mut() {
                        wk.cancel();
                        self.progress = "Cancelling\u{2026}".into();
                        changed = true;
                    }
                }
                ModCmd::DisableAllAndApply => {
                    self.mods.failed = None;
                    self.mods.set_use(false);
                    self.start_apply(data, settings, store);
                    changed = true;
                }
            }
        }
        if changed {
            let can_apply = self.can_apply(data, settings, store);
            self.push_state(st, store, can_apply);
        }
    }

    fn can_apply(&self, data: &Path, settings: &Settings, store: Option<&Path>) -> bool {
        let Some(dir) = store else { return false };
        beta_source(data, settings, Some(dir)).is_some()
            || (self.mods.paks().0.is_empty() && mvs_import::mods::has_layer(dir))
    }

    fn start_apply(&mut self, data: &Path, settings: &Settings, store: Option<&Path>) {
        if self.worker.is_some() {
            return;
        }
        let Some(store_dir) = store else {
            self.mods.failed = Some("no store is open".into());
            return;
        };
        let (paks, _) = self.mods.paks();
        let beta_paks = if paks.is_empty() {
            PathBuf::new()
        } else {
            let Some(source) = beta_source(data, settings, Some(store_dir)) else {
                self.mods.failed = Some(mvs_ui::menu::custom_text::MODS_NO_BETA.into());
                return;
            };
            match source {
                BetaSource::Setup => PathBuf::new(),
                BetaSource::Explicit(p) => p,
            }
        };
        let root = data_root(settings, data);
        self.mods.failed = None;
        self.reload_ready = false;
        self.applying_stamp = Some(stamp(&paks));
        self.progress.clear();
        let req = ImportRequest {
            data_root: root,
            paks: beta_paks,
            mods: paks,
            store: Some(store_dir.to_path_buf()),
            ..Default::default()
        };
        match Worker::start(WorkerOp::Mods, &req) {
            Ok(wk) => self.worker = Some(wk),
            Err(e) => {
                self.applying_stamp = None;
                self.mods.failed = Some(e.to_string());
            }
        }
    }

    fn poll_worker(&mut self, store: Option<&Path>) {
        let Some(wk) = self.worker.as_mut() else { return };
        let events = wk.poll();
        let mut done = false;
        for ev in events {
            match ev {
                ImportEvent::Progress { phase, kind, done: cur, total, .. } => {
                    self.progress = format_progress(phase, kind.as_deref(), cur, total);
                }
                ImportEvent::Done { .. } => {
                    done = true;
                    self.built_stamp = self.applying_stamp.take();
                    self.mods.failed = None;
                    self.progress.clear();
                    if let Some(dir) = store {
                        self.mods.read_report(dir);
                        self.report_loaded = true;
                    }
                    self.reload_ready = true;
                }
                ImportEvent::Failed { say } => {
                    done = true;
                    self.applying_stamp = None;
                    self.progress.clear();
                    self.mods.failed = Some(w::say(&say));
                }
                ImportEvent::Cancelled => {
                    done = true;
                    self.applying_stamp = None;
                    self.progress.clear();
                }
                _ => {}
            }
        }
        if done {
            self.worker = None;
        }
    }

    fn is_stale(&self, store: Option<&Path>) -> bool {
        let Some(store_dir) = store else { return false };
        let (paks, _) = self.mods.paks();
        if paks.is_empty() && !mvs_import::mods::has_layer(store_dir) {
            return false;
        }
        if self.built_stamp.as_ref().is_some_and(|b| *b == stamp(&paks)) {
            return false;
        }
        !mvs_import::mods::mods_current(store_dir, &paks)
    }

    fn push_state(&mut self, st: &mut ModsState, store: Option<&Path>, can_apply: bool) {
        let stale = self.is_stale(store);
        // `Mods::dirty()` stays false once we checked the store directly above.
        self.mods.answered(self.mods.changes());
        let view = self.mods.view(stale, self.worker.is_some(), !can_apply);
        st.set_state(view, self.progress.clone(), can_apply);
    }
}

/// Formats a worker progress event into one short status line.
fn format_progress(phase: ImportPhase, kind: Option<&str>, done: u64, total: u64) -> String {
    let verb = match phase {
        ImportPhase::Catalog => "Scanning packages",
        ImportPhase::List => "Listing",
        ImportPhase::Build => "Building",
        ImportPhase::Write => "Writing",
        ImportPhase::Switch => "Finishing",
    };
    match (kind, total > 0) {
        (Some(k), true) => format!("{verb} {k} ({done} / {total})"),
        (Some(k), false) => format!("{verb} {k}"),
        (None, true) => format!("{verb} ({done} / {total})"),
        (None, false) => verb.to_owned(),
    }
}

/// Finds the beta paks source for `apply`: `setup.json` in `data_root` first, then developer overrides (`MVS_PAKS` or
/// `local.json` beside the store / under `content/`).
fn beta_source(data: &Path, settings: &Settings, store: Option<&Path>) -> Option<BetaSource> {
    let root = data_root(settings, data);
    if read_setup(&root).is_some() {
        return Some(BetaSource::Setup);
    }
    if let Some(p) = std::env::var_os("MVS_PAKS").filter(|v| !v.is_empty()).map(PathBuf::from)
        && p.is_dir()
    {
        return Some(BetaSource::Explicit(p));
    }
    let candidates: Vec<PathBuf> = store
        .and_then(Path::parent)
        .map(|p| p.join("local.json"))
        .into_iter()
        .chain(std::iter::once(PathBuf::from("content/local.json")))
        .collect();
    for file in candidates {
        if let Some(paks) = read_local_paks(&file)
            && paks.is_dir()
        {
            return Some(BetaSource::Explicit(paks));
        }
    }
    None
}

/// Reads `"paks"` from a developer `local.json` file.
fn read_local_paks(file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let raw = v.get("paks")?.as_str()?;
    let p = PathBuf::from(raw);
    if p.is_absolute() { Some(p) } else { file.parent().map(|d| d.join(p)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_progress_covers_phases() {
        assert_eq!(format_progress(ImportPhase::Catalog, None, 3, 10), "Scanning packages (3 / 10)");
        assert_eq!(format_progress(ImportPhase::Build, Some("texture"), 5, 20), "Building texture (5 / 20)");
        assert_eq!(format_progress(ImportPhase::Switch, None, 0, 0), "Finishing");
    }

    #[test]
    fn read_local_paks_resolves_relative_and_absolute() {
        let dir = std::env::temp_dir().join(format!("mvs-mods-host-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("local.json");
        std::fs::write(&f, r#"{ "paks": "beta/Paks" }"#).unwrap();
        assert_eq!(read_local_paks(&f), Some(dir.join("beta/Paks")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
