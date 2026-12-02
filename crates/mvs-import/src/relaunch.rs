//! Reusable UE5 Relaunch inspection CLI logic shared by `mvs-import inspect-relaunch` and `mvs --inspect-relaunch`.

use std::path::PathBuf;

use indexmap::IndexMap;
use mvs_iostore::{AesKey, InspectOptions, inspect_relaunch_dir};

const RELAUNCH_USAGE: &str = "inspect-relaunch <relaunch-dir> [options]
  --filter <substr>        case-insensitive substring filter on virtual paths (e.g. marceline, c036)
  --classes                parse Zen Package headers of matched .uasset files and report top-level UE classes
  --limit <n>              max matched paths to list (default 200; 0 = unlimited)
  --aes-key <hex|base64>   optional AES-256 key if containers are encrypted (never stored)
  --aes-key-file <path>    read AES-256 key from a local file
  --oodle <dll|so>         path to oo2core_* library from your local relaunch install (auto-searched if omitted)
  --usmap <file>           optional local .usmap schema file to validate struct count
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

/// Runs the UE5 Relaunch directory inspection CLI over `args` and prints the structural summary to stdout.
pub fn run_inspect(mut args: Vec<String>) -> Result<(), String> {
    let filter = take_opt(&mut args, "--filter");
    let aes_key_raw = take_opt(&mut args, "--aes-key");
    let aes_key_file = take_opt(&mut args, "--aes-key-file").map(PathBuf::from);
    let oodle_path = take_opt(&mut args, "--oodle").map(PathBuf::from);
    let usmap_path = take_opt(&mut args, "--usmap").map(PathBuf::from);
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
        oodle_path,
        usmap_path,
        filter: filter.clone(),
        inspect_classes,
        limit: if filter.is_some() { limit } else { 0 },
    };
    let rep = inspect_relaunch_dir(&root, &opts).map_err(|e| e.to_string())?;

    if json {
        let text = serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?;
        println!("{text}");
        return Ok(());
    }

    println!("paks dir: {}", rep.paks_dir.display());
    println!("oodle: {}", rep.oodle_path.as_ref().map_or_else(|| "(not found)".into(), |p| p.display().to_string()));
    println!(
        "global.utoc: {} (script objects: {})",
        if rep.has_global_utoc { "yes" } else { "no" },
        rep.global_script_objects.map_or_else(|| "n/a".into(), |n| n.to_string())
    );
    if let Some(n) = rep.usmap_structs {
        println!("usmap: {n} structs loaded");
    }
    println!("containers ({}):", rep.containers.len());
    for c in &rep.containers {
        let methods =
            if c.compression_methods.is_empty() { "None".to_owned() } else { c.compression_methods.join(",") };
        println!(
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
    println!("total indexed virtual paths: {}", rep.total_indexed_paths);

    // Summarize character directories when no filter is given (helps locate codenames like C036).
    if filter.is_none() && !rep.matched_paths.is_empty() {
        let mut char_dirs: IndexMap<String, (usize, Vec<String>)> = IndexMap::new();
        for p in &rep.matched_paths {
            let low = p.to_ascii_lowercase();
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
            println!("character folders discovered ({}):", char_dirs.len());
            for (folder, (count, cds)) in &char_dirs {
                let cd_str = if cds.is_empty() { String::new() } else { format!(" [{}]", cds.join(", ")) };
                println!("  {folder}: {count} files{cd_str}");
            }
        }
    } else if filter.is_some() {
        println!("matched paths ({}):", rep.matched_paths.len());
        if rep.matched_packages.is_empty() {
            for p in &rep.matched_paths {
                println!("  {p}");
            }
        } else {
            for pkg in &rep.matched_packages {
                let exps: Vec<String> = pkg.top_level_exports.iter().map(|(n, c)| format!("{n}:{c}")).collect();
                println!("  {} [{}] -> {}", pkg.path, pkg.summary_version, exps.join(", "));
            }
            if !rep.class_counts.is_empty() {
                println!("class counts across matched packages:");
                let mut pairs: Vec<(&String, &usize)> = rep.class_counts.iter().collect();
                pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                for (cls, n) in pairs {
                    println!("  {cls}: {n}");
                }
            }
        }
    }

    for w in &rep.warnings {
        println!("WARN: {w}");
    }
    Ok(())
}
