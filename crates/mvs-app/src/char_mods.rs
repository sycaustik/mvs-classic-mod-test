//! (the port's own) Custom character files a player drops in: a `.mvschar` bundle (`--pack-char-mod`) in the mods
//! folder (`<data>/mods`, beside the store) is installed into the store's chars layer when the game opens the store,
//! and again only when the file changes; a file dragged onto the launcher or the game (`.mvschar`, or a
//! `<key>.tune.json` live tune) is copied into that folder first. No Relaunch install is read: the bundle carries the
//! character as it was imported.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The mods folder of a store: `<store>/../mods` (`<data>/mods`).
pub fn mods_dir_of_store(store_dir: &Path) -> PathBuf {
    store_dir.parent().unwrap_or(store_dir).join("mods")
}

/// The file the last install of each bundle is noted in, in the mods folder: one line per bundle, its file name,
/// size and modified time.
const STAMPS: &str = "mvschar-installed.txt";
/// The install log a player can read (the game has no console on Windows).
const LOG: &str = "mvschar-install.log";

/// A file the player can drop: a character bundle or a live tune.
pub fn is_droppable(p: &Path) -> bool {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    p.is_file() && (name.ends_with(".mvschar") || name.ends_with(".tune.json"))
}

/// Takes the dropped files out of a program's arguments (a file dragged onto an exe arrives as its only argument):
/// the rest stays for the program.
pub fn take_dropped(args: Vec<String>) -> (Vec<PathBuf>, Vec<String>) {
    let (dropped, rest): (Vec<String>, Vec<String>) = args.into_iter().partition(|a| is_droppable(Path::new(a)));
    (dropped.into_iter().map(PathBuf::from).collect(), rest)
}

/// Copies dropped files into `<data>/mods`, each under its own name (a tune's name is its character key). Returns
/// one line per file for the log.
pub fn copy_dropped(data_dir: &Path, files: &[PathBuf]) -> Vec<String> {
    let dir = data_dir.join("mods");
    let mut notes = Vec::new();
    if files.is_empty() {
        return notes;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        notes.push(format!("{}: {e}", dir.display()));
        return notes;
    }
    for f in files {
        let Some(name) = f.file_name() else { continue };
        let to = dir.join(name);
        if std::path::absolute(f).ok() == std::path::absolute(&to).ok() {
            continue;
        }
        notes.push(match std::fs::copy(f, &to) {
            Ok(_) => format!("copied {} to {}", f.display(), to.display()),
            Err(e) => format!("copy {} to {}: {e}", f.display(), to.display()),
        });
    }
    append_log(&dir, &notes);
    notes
}

fn stamp_of(p: &Path) -> Option<String> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("{} {t}", m.len()))
}

fn append_log(dir: &Path, lines: &[String]) {
    use std::io::Write as _;
    if lines.is_empty() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(LOG)) {
        for l in lines {
            let _ = writeln!(f, "{l}");
        }
    }
}

/// Installs every `.mvschar` in the store's mods folder that is new or changed since its last install. Run before
/// the store opens. Returns one line per bundle looked at (also appended to the mods folder's log); a bundle that
/// fails is noted and the game goes on without it.
pub fn install_dropped(store_dir: &Path) -> Vec<String> {
    let dir = mods_dir_of_store(store_dir);
    let Ok(read) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut bundles: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("mvschar")))
        .collect();
    if bundles.is_empty() {
        return Vec::new();
    }
    bundles.sort();
    let stamps_path = dir.join(STAMPS);
    let old = std::fs::read_to_string(&stamps_path).unwrap_or_default();
    let mut stamps: Vec<(String, String)> =
        old.lines().filter_map(|l| l.split_once('\t')).map(|(n, s)| (n.to_owned(), s.to_owned())).collect();
    let mut notes = Vec::new();
    for b in &bundles {
        let name = b.file_name().and_then(|n| n.to_str()).unwrap_or("").to_owned();
        let Some(now) = stamp_of(b) else { continue };
        if stamps.iter().any(|(n, s)| *n == name && *s == now) {
            continue;
        }
        match mvs_import::relaunch::install_char_mod_file(b, store_dir) {
            Ok(_) => {
                notes.push(format!("installed {name}"));
                stamps.retain(|(n, _)| *n != name);
                stamps.push((name, now));
            }
            Err(e) => notes.push(format!("{name}: {e}")),
        }
    }
    let mut text = String::new();
    for (n, s) in &stamps {
        text.push_str(n);
        text.push('\t');
        text.push_str(s);
        text.push('\n');
    }
    if text != old
        && let Err(e) = std::fs::write(&stamps_path, text)
    {
        notes.push(format!("{}: {e}", stamps_path.display()));
    }
    append_log(&dir, &notes);
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_droppable_files() {
        let dir = std::env::temp_dir().join(format!("mvs-char-mods-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let bundle = dir.join("marceline.mvschar");
        let tune = dir.join("marceline.tune.json");
        std::fs::write(&bundle, b"x").expect("write");
        std::fs::write(&tune, b"{}").expect("write");
        let args = vec![
            "--play".to_owned(),
            bundle.display().to_string(),
            dir.join("missing.mvschar").display().to_string(),
            tune.display().to_string(),
        ];
        let (dropped, rest) = take_dropped(args);
        assert_eq!(dropped, vec![bundle.clone(), tune.clone()]);
        assert_eq!(rest.len(), 2);

        let data = dir.join("data");
        let notes = copy_dropped(&data, &dropped);
        assert_eq!(notes.len(), 2);
        assert!(data.join("mods").join("marceline.mvschar").is_file());
        assert!(data.join("mods").join("marceline.tune.json").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_mods_folder_installs_nothing() {
        let dir = std::env::temp_dir().join(format!("mvs-char-mods-none-{}", std::process::id()));
        assert_eq!(install_dropped(&dir.join("store")), Vec::<String>::new());
    }
}
