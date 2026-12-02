//! Reusable UE5 Relaunch inspection CLI logic shared by `mvs-import inspect-relaunch` and `mvs --inspect-relaunch`.

use std::fmt::Write as _;
use std::path::PathBuf;

use indexmap::IndexMap;
use mvs_iostore::{AesKey, InspectOptions, inspect_relaunch_dir};

const RELAUNCH_USAGE: &str = "inspect-relaunch <relaunch-dir> [options]
  --filter <substr>        case-insensitive substring filter on virtual paths (e.g. marceline, c036)
  --classes                parse Zen Package headers of matched .uasset files and report top-level UE classes
  --limit <n>              max matched paths to list (default 200; 0 = unlimited)
  --aes-key <hex|base64>   optional AES-256 key (auto-detected locally from shipping exe if omitted)
  --aes-key-file <path>    read AES-256 key from a local file
  --exe <path>             explicit path to MultiVersus-Win64-Shipping.exe for local AES key detection
  --oodle <dll|so>         optional oo2core_* library (built-in pure-Rust oozextract is used by default)
  --usmap <file>           optional local .usmap schema file to validate struct count
  --out <file>             also write full output to a text file
  --json                   output full inspection summary as JSON";

fn take_opt(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.remove(i);
    (i < args.len()).then(|| args.remove(i))
}

fn take_num(args: &mut Vec<String>, name: &str) -> Result<Option<usize>, String> {
    take_opt(args, name).map(|v| v.parse().map_err(|_| format!("{name}: not a number: {v}"))).transpose()
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    if let Some(i) = args.iter().position(|a| a == flag) {
        args.remove(i);
        true
    } else {
        false
    }
}

/// Runs the UE5 Relaunch directory inspection CLI over `args` and prints the structural summary to stdout (and
/// optionally to `--out <file>`).
pub fn run_inspect(mut args: Vec<String>) -> Result<(), String> {
    let filter = take_opt(&mut args, "--filter");
    let aes_key_raw = take_opt(&mut args, "--aes-key");
    let aes_key_file = take_opt(&mut args, "--aes-key-file").map(PathBuf::from);
    let exe_path = take_opt(&mut args, "--exe").map(PathBuf::from);
    let oodle_path = take_opt(&mut args, "--oodle").map(PathBuf::from);
    let usmap_path = take_opt(&mut args, "--usmap").map(PathBuf::from);
    let out_path = take_opt(&mut args, "--out").map(PathBuf::from);
    let limit = take_num(&mut args, "--limit")?.unwrap_or(200);
    let inspect_classes = take_flag(&mut args, "--classes");
    let json = take_flag(&mut args, "--json");

    let Some(root) = args.first().map(PathBuf::from) else {
        return Err(RELAUNCH_USAGE.to_string());
    };
    if args.len() > 1 {
        return Err(format!("inspect-relaunch: unknown arguments {:?}\n{RELAUNCH_USAGE}", &args[1..]));
    }

    let aes_key = if let Some(raw) = aes_key_raw {
        Some(AesKey::parse(&raw).map_err(|e| e.to_string())?)
    } else if let Some(file) = aes_key_file {
        Some(AesKey::from_file(&file).map_err(|e| e.to_string())?)
    } else if let Ok(env_key) = std::env::var("MVS_RELAUNCH_AES_KEY") {
        Some(AesKey::parse(&env_key).map_err(|e| format!("MVS_RELAUNCH_AES_KEY: {e}"))?)
    } else {
        None
    };

    let opts = InspectOptions {
        aes_key,
        exe_path,
        oodle_path,
        usmap_path,
        filter: filter.clone(),
        inspect_classes,
        limit: if filter.is_some() { limit } else { 0 },
    };
    let rep = inspect_relaunch_dir(&root, &opts).map_err(|e| e.to_string())?;

    let mut out = String::new();
    if json {
        out = serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?;
        out.push('\n');
    } else {
        let _ = writeln!(out, "paks dir: {}", rep.paks_dir.display());
        let _ = writeln!(out, "oodle: {}", rep.oodle_backend);
        if let Some(src) = &rep.aes_key_source {
            let _ = writeln!(out, "aes key: {src}");
        }
        let _ = writeln!(
            out,
            "global.utoc: {} (script objects: {})",
            if rep.has_global_utoc { "yes" } else { "no" },
            rep.global_script_objects.map_or_else(|| "n/a".into(), |n| n.to_string())
        );
        if let Some(n) = rep.usmap_structs {
            let _ = writeln!(out, "usmap: {n} structs loaded");
        }
        let _ = writeln!(out, "containers ({}):", rep.containers.len());
        for c in &rep.containers {
            let methods =
                if c.compression_methods.is_empty() { "None".to_owned() } else { c.compression_methods.join(",") };
            let _ = writeln!(
                out,
                "  {} (v{}, {} entries, {} blocks, {} part{}, codecs=[{}], enc={}, idx={}{})",
                c.name,
                c.toc_version,
                c.entries,
                c.blocks,
                c.partitions,
                if c.partitions == 1 { "" } else { "s" },
                methods,
                c.encrypted,
                c.indexed_files,
                if c.directory_index_locked { " LOCKED" } else { "" }
            );
        }
        let _ = writeln!(out, "total indexed virtual paths: {}", rep.total_indexed_paths);

        // Summarize character directories and any GameFeature plugin mount roots when no filter is given.
        if filter.is_none() && !rep.matched_paths.is_empty() {
            let mut char_dirs: IndexMap<String, (usize, Vec<String>)> = IndexMap::new();
            let mut plugin_roots: IndexMap<String, usize> = IndexMap::new();
            for p in &rep.matched_paths {
                let low = p.to_ascii_lowercase();
                if let Some(rest) = p.strip_prefix('/')
                    && let Some((mount, _)) = rest.split_once('/')
                {
                    let mlow = mount.to_ascii_lowercase();
                    if mlow != "game" && mlow != "engine" {
                        *plugin_roots.entry(mount.to_owned()).or_default() += 1;
                    }
                }
                if let Some(pos) = low.find("/characters/") {
                    let rest = &p[pos + "/characters/".len()..];
                    if let Some((folder, tail)) = rest.split_once('/') {
                        let entry = char_dirs.entry(folder.to_owned()).or_default();
                        entry.0 += 1;
                        let leaf = tail.rsplit('/').next().unwrap_or(tail).to_ascii_lowercase();
                        if leaf.starts_with("character_") && leaf.ends_with(".uasset") {
                            entry.1.push(p.clone());
                        }
                    }
                }
            }
            if !char_dirs.is_empty() {
                let _ = writeln!(out, "character folders discovered ({}):", char_dirs.len());
                for (folder, (count, cds)) in &char_dirs {
                    let cd_str = if cds.is_empty() { String::new() } else { format!(" [{}]", cds.join(", ")) };
                    let _ = writeln!(out, "  {folder}: {count} files{cd_str}");
                }
            }
            if !plugin_roots.is_empty() {
                let _ = writeln!(out, "plugin mount roots ({}):", plugin_roots.len());
                for (root, count) in &plugin_roots {
                    let _ = writeln!(out, "  /{root}: {count} files");
                }
            }
            if !rep.matched_packages.is_empty() {
                let _ = writeln!(out, "sample packages probed ({}):", rep.matched_packages.len());
                for pkg in &rep.matched_packages {
                    let exps: Vec<String> = pkg.top_level_exports.iter().map(|(n, c)| format!("{n}:{c}")).collect();
                    let unv = if pkg.unversioned { "unversioned" } else { "tagged" };
                    let _ = writeln!(out, "  {} [{}, {unv}] -> {}", pkg.path, pkg.summary_version, exps.join(", "));
                }
            }
        } else if filter.is_some() {
            let _ = writeln!(out, "matched paths ({}):", rep.matched_paths.len());
            if rep.matched_packages.is_empty() {
                for p in &rep.matched_paths {
                    let _ = writeln!(out, "  {p}");
                }
            } else {
                for pkg in &rep.matched_packages {
                    let exps: Vec<String> = pkg.top_level_exports.iter().map(|(n, c)| format!("{n}:{c}")).collect();
                    let unv = if pkg.unversioned { "unversioned" } else { "tagged" };
                    let _ = writeln!(out, "  {} [{}, {unv}] -> {}", pkg.path, pkg.summary_version, exps.join(", "));
                }
                if !rep.class_counts.is_empty() {
                    let _ = writeln!(out, "class counts across matched packages:");
                    let mut pairs: Vec<(&String, &usize)> = rep.class_counts.iter().collect();
                    pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                    for (cls, n) in pairs {
                        let _ = writeln!(out, "  {cls}: {n}");
                    }
                }
            }
        }

        for w in &rep.warnings {
            let _ = writeln!(out, "WARN: {w}");
        }
    }

    print!("{out}");
    if let Some(p) = out_path {
        std::fs::write(&p, &out).map_err(|e| format!("write {}: {e}", p.display()))?;
    }
    Ok(())
}
