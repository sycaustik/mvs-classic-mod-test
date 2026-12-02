//! Custom character layer CLI commands: `chars inspect`, `chars apply`, and `chars clear`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use mvs_import::custom_chars::{
    PakInspection, apply_custom_chars, clear_chars_layer, collect_sources, inspect_pak, load_spec,
};
use mvs_import::kind::Progress;
use mvs_import::lock::MachineLock;
use mvs_import::run::{Budget, ImportOptions};
use mvs_store::chars_layer::{chars_dir, read_chars};
use mvs_store::dev_store_dir;

use super::{Res, open_paks, progress_line, take_num, take_opt};

const CHARS_USAGE: &str = "mvs-import [--paks <dir>] chars <subcommand>
  chars inspect <pak-or-dir> [--json]
      scans a custom character .pak or folder and reports discovered CharacterData, AnimBP, Pawn, skins, and warnings
  chars apply [--store <dir>] --chars <dir> [--threads <n>] [--budget <MB>]
      builds the opt-in <store>/chars/ layer from custom character .pak / .json sources over the beta
  chars clear [--store <dir>]
      deletes the <store>/chars/ layer from the store";

pub fn cmd_chars(paks: Option<PathBuf>, args: &mut Vec<String>) -> Res<()> {
    let sub = args.first().cloned();
    if sub.is_some() {
        args.remove(0);
    }
    match sub.as_deref() {
        Some("inspect") => cmd_inspect(paks, args),
        Some("apply") => cmd_apply(paks, args),
        Some("clear") => cmd_clear(args),
        _ => Err(CHARS_USAGE.to_string()),
    }
}

fn cmd_inspect(paks: Option<PathBuf>, args: &mut Vec<String>) -> Res<()> {
    let json = if let Some(i) = args.iter().position(|a| a == "--json") {
        args.remove(i);
        true
    } else {
        false
    };
    let Some(target) = args.first().map(PathBuf::from) else {
        return Err("chars inspect: pass a .pak file or custom characters directory".into());
    };
    if args.len() > 1 {
        return Err(format!("chars inspect: unknown arguments {:?}", &args[1..]));
    }
    let beta = match paks {
        Some(p) => Some(open_paks(Some(p))?),
        None => None,
    };
    let beta_paths = match &beta {
        Some(b) => Some(mvs_pak::BuildPaths::from_paks(b).map_err(|e| e.to_string())?),
        None => None,
    };

    let mut inspections: Vec<PakInspection> = Vec::new();
    if target.is_file() {
        inspections.push(inspect_pak(&target, beta.as_ref(), beta_paths.as_ref())?);
    } else if target.is_dir() {
        let sources = collect_sources(&target)?;
        for src in sources {
            if let Some(sp) = &src.spec_path {
                match load_spec(sp) {
                    Ok(s) if !json => println!("manifest {}: key={} playable={}", sp.display(), s.key, s.playable),
                    Err(e) if !json => println!("manifest {}: INVALID ({e})", sp.display()),
                    _ => {}
                }
            }
            if let Some(pak) = &src.pak {
                inspections.push(inspect_pak(pak, beta.as_ref(), beta_paths.as_ref())?);
            }
        }
    } else {
        return Err(format!("chars inspect: {} does not exist", target.display()));
    }

    if json {
        let text = serde_json::to_string_pretty(&inspections).map_err(|e| e.to_string())?;
        println!("{text}");
        return Ok(());
    }
    for insp in &inspections {
        println!(
            "{} ({} files, {} packages{})",
            insp.pak.display(),
            insp.file_count,
            insp.package_count,
            if insp.is_relaunch_iostore { ", UE5 IoStore" } else { "" }
        );
        for d in &insp.discovered {
            println!("  character candidate: key={}", d.suggested_key);
            if let Some(cd) = &d.character_data {
                println!("    characterData: {cd}");
            }
            if let Some(f) = &d.folder {
                println!("    folder:        {f}");
            }
            if let Some(bp) = &d.animbp {
                println!("    animbp:        {bp}");
            }
            if let Some(p) = &d.pawn {
                println!("    pawn:          {p}");
            }
            if !d.skins.is_empty() {
                println!("    skins ({}):     {}", d.skins.len(), d.skins.join(", "));
            }
            if !d.branch_groups.is_empty() {
                println!("    branchGroups:  {}", d.branch_groups.join(", "));
            }
        }
        for c in &insp.vanilla_collisions {
            println!("  COLLISION (blocked): {c}");
        }
        for (cls, n) in &insp.class_counts {
            println!("  class {cls}: {n}");
        }
        for w in &insp.warnings {
            println!("  WARN: {w}");
        }
    }
    Ok(())
}

fn cmd_apply(paks: Option<PathBuf>, args: &mut Vec<String>) -> Res<()> {
    let store = take_opt(args, "--store").map_or_else(dev_store_dir, PathBuf::from);
    let chars_src = take_opt(args, "--chars").map(PathBuf::from);
    let mut opts = ImportOptions { store, threads: take_num(args, "--threads")?, ..Default::default() };
    if let Some(mb) = take_num(args, "--budget")? {
        let mut b = Budget::now();
        b.cache = mb << 20;
        opts.budget = Some(b);
    }
    if !args.is_empty() {
        return Err(format!("chars apply: unknown arguments {args:?}"));
    }
    let sources = match &chars_src {
        Some(d) => collect_sources(d)?,
        None => Vec::new(),
    };
    let _lock = MachineLock::take(|pid| eprintln!("waiting for the import of process {pid} (the machine's lock)"))
        .map_err(|e| format!("the machine's import lock: {e}"))?;
    let beta = open_paks(paks)?;
    let t0 = Instant::now();
    let last = Mutex::new(Vec::new());
    let progress = |p: Progress<'_>| progress_line(&last, t0, p);
    let report = apply_custom_chars(&beta, &sources, &opts, &progress).map_err(|e| e.to_string())?;
    let elapsed = t0.elapsed().as_secs_f64();

    if sources.is_empty() {
        println!("no custom characters: layer of {} cleared; {elapsed:.1} s", opts.store.display());
        return Ok(());
    }
    for e in &report.entries {
        println!("{}", e.file);
        if let Some(why) = &e.refused {
            println!("  REFUSED: {why}");
            continue;
        }
        println!("  keys: {}", e.keys.join(", "));
        for w in &e.warnings {
            println!("  WARN: {w}");
        }
    }
    for f in &report.failures {
        println!("  FAIL: {f}");
    }
    let layer = chars_dir(&opts.store);
    if let Ok(Some(m)) = read_chars(&layer) {
        for (k, r) in &m.kinds {
            println!("chars layer {k}: {} entries, {} failed", r.entries, r.failed);
        }
    }
    println!("chars apply {elapsed:.1} s");
    Ok(())
}

fn cmd_clear(args: &mut Vec<String>) -> Res<()> {
    let store = take_opt(args, "--store").map_or_else(dev_store_dir, PathBuf::from);
    if !args.is_empty() {
        return Err(format!("chars clear: unknown arguments {args:?}"));
    }
    clear_chars_layer(&store).map_err(|e| e.to_string())?;
    println!("cleared custom character layer of {}", store.display());
    Ok(())
}
