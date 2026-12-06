//! Reusable UE5 Relaunch inspection CLI logic shared by `mvs-import inspect-relaunch` and `mvs --inspect-relaunch`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use mvs_iostore::assets::material::read_material_instance;
use mvs_iostore::assets::mesh::{MeshReadOptions, read_skeletal_mesh};
use mvs_iostore::assets::skeleton::read_skeleton;
use mvs_iostore::assets::texture::read_texture;
use mvs_iostore::props::read_export_object;
use mvs_iostore::{
    AesKey, InspectOptions, PropContext, UeValue, ZenPackageHeader, inspect_relaunch_dir, open_relaunch_mount,
};
use mvs_store::Store;

use crate::relaunch::encode_mesh::encode_ue_skeletal_mesh;
use crate::relaunch::encode_skeleton::encode_ue_skeleton;
use crate::relaunch::encode_texture::encode_ue_texture;
use crate::relaunch::import_char::find_donor_character_material;
use crate::relaunch::reparent_material::{TextureInfo, reparent_ue_material};

const RELAUNCH_USAGE: &str = "inspect-relaunch <relaunch-dir> [options]
  --filter <substr>        case-insensitive substring filter on virtual paths (e.g. marceline, c031)
  --classes                parse Zen Package headers of matched .uasset files and report top-level UE classes
  --probe-assets           auto-extract UHT schema from shipping exe and dry-run decode/convert matched assets
  --store <dir>            optional Open Beta store directory for donor MVMT material re-parent testing
  --limit <n>              max matched paths to list (default 200; 0 = unlimited)
  --aes-key <hex|base64>   optional AES-256 key (auto-detected locally from shipping exe if omitted)
  --aes-key-file <path>    read AES-256 key from a local file
  --exe <path>             explicit path to MultiVersus-Win64-Shipping.exe for local AES key & schema extraction
  --oodle <dll|so>         optional oo2core_* library (built-in pure-Rust oozextract is used by default)
  --usmap <file>           optional local .usmap schema file (auto-extracted from shipping exe if omitted)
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

fn panic_payload_str(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

fn catch_result<T, E: std::fmt::Display>(f: impl FnOnce() -> Result<T, E>) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.to_string()),
        Err(payload) => Err(format!("PANIC: {}", panic_payload_str(payload.as_ref()))),
    }
}

/// Runs the UE5 Relaunch directory inspection CLI over `args` and prints the structural summary to stdout (and
/// optionally to `--out <file>`).
pub fn run_inspect(mut args: Vec<String>) -> Result<(), String> {
    let out_path = take_opt(&mut args, "--out").map(PathBuf::from);
    if let Some(p) = &out_path {
        let _ = std::fs::write(p, "mvs inspect-relaunch: starting...\n");
        let log_path = p.clone();
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
                let _ = writeln!(f, "\nFATAL PANIC: {info}");
            }
            prev(info);
        }));
    }
    match run_inspect_inner(args, out_path.as_deref()) {
        Ok(()) => Ok(()),
        Err(e) => {
            if let Some(p) = &out_path {
                let _ = std::fs::write(p, format!("ERROR: {e}\n"));
            }
            Err(e)
        }
    }
}

fn run_inspect_inner(mut args: Vec<String>, out_path: Option<&Path>) -> Result<(), String> {
    let filter = take_opt(&mut args, "--filter");
    let aes_key_raw = take_opt(&mut args, "--aes-key");
    let aes_key_file = take_opt(&mut args, "--aes-key-file").map(PathBuf::from);
    let exe_path = take_opt(&mut args, "--exe").map(PathBuf::from);
    let oodle_path = take_opt(&mut args, "--oodle").map(PathBuf::from);
    let usmap_path = take_opt(&mut args, "--usmap").map(PathBuf::from);
    let store_path = take_opt(&mut args, "--store").map(PathBuf::from);
    let limit = take_num(&mut args, "--limit")?.unwrap_or(200);
    let inspect_classes = take_flag(&mut args, "--classes");
    let probe_assets = take_flag(&mut args, "--probe-assets");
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

    if probe_assets {
        let out = catch_result(|| run_probe_assets(&root, &opts, store_path.as_deref(), out_path))?;
        print!("{out}");
        if let Some(p) = out_path {
            std::fs::write(p, &out).map_err(|e| format!("write {}: {e}", p.display()))?;
        }
        return Ok(());
    }

    let rep = catch_result(|| inspect_relaunch_dir(&root, &opts))?;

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
        if let Some(src) = &rep.usmap_source {
            let _ = writeln!(out, "usmap: {src}");
        } else if let Some(n) = rep.usmap_structs {
            let _ = writeln!(out, "usmap: {n} structs loaded");
        }
        if rep.container_header_packages > 0 {
            let _ = writeln!(out, "container header imports: {} packages", rep.container_header_packages);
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
        std::fs::write(p, &out).map_err(|e| format!("write {}: {e}", p.display()))?;
    }
    Ok(())
}

/// Runs a live decode & conversion dry-run against matched relaunch packages using the auto-extracted UHT `Usmap`.
fn run_probe_assets(
    root: &Path,
    opts: &InspectOptions,
    store_path: Option<&Path>,
    out_path: Option<&Path>,
) -> Result<String, String> {
    let mount = open_relaunch_mount(root, opts, true).map_err(|e| e.to_string())?;
    let mut out = String::new();
    let _ = writeln!(out, "=== RELAUNCH ASSET PROBE ===");
    let _ = writeln!(out, "paks dir: {}", mount.paks_dir.display());
    let _ = writeln!(out, "oodle: {}", mount.oodle_backend);
    if let Some(src) = &mount.aes_key_source {
        let _ = writeln!(out, "aes key: {src}");
    }
    let _ = writeln!(
        out,
        "global.utoc script objects: {}",
        mount.global_script.as_ref().map_or_else(|| "n/a".into(), |g| g.entries.len().to_string())
    );
    let _ = writeln!(
        out,
        "container header: {} packages (versions={:?})",
        mount.set.container_header_package_count(),
        mount.set.container_header_versions
    );
    let _ = writeln!(out, "usmap: {}", mount.usmap_source.as_deref().unwrap_or("none"));
    if let Some(ls) = &mount.usmap_layout_summary {
        let _ = writeln!(out, "usmap layout: {ls}");
    }
    for w in &mount.warnings {
        let _ = writeln!(out, "WARN: {w}");
    }

    let key_classes = [
        "Texture2D",
        "Skeleton",
        "SkeletalMesh",
        "MaterialInstanceConstant",
        "AnimSequence",
        "AnimMontage",
        "CharacterData",
        "SkinData",
        "PfgFixedAnimDataAsset",
        "PfgBranchGroup",
        "PfgColliderSet",
        "ParticleSystem",
        "MvsAudioEventDataAsset",
    ];
    if let Some(usmap) = &mount.usmap {
        let _ = writeln!(out, "schema check (key classes):");
        for cls in key_classes {
            if let Some(st) = usmap.get_struct(cls) {
                let total_slots = usmap.flattened_slots(cls).map_or(0, |v| v.len());
                let sup = st.super_struct.as_deref().unwrap_or("-");
                let _ = writeln!(out, "  {cls}: super={sup}, own_slots={}, total_slots={total_slots}", st.prop_count);
            } else {
                let _ = writeln!(out, "  {cls}: MISSING");
            }
        }
    }

    let donor = store_path.and_then(|sp| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Store::open(sp).ok().and_then(|st| find_donor_character_material(&st, None))
        }))
        .ok()
        .flatten()
    });
    if let Some((dp, _)) = &donor {
        let _ = writeln!(out, "donor MVMT: {dp}");
    }

    let filter_low = opts.filter.as_deref().map(str::to_ascii_lowercase);
    let mut matched: Vec<String> = mount
        .set
        .paths()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            low.ends_with(".uasset") && filter_low.as_ref().is_none_or(|f| low.contains(f))
        })
        .map(str::to_owned)
        .collect();
    matched.sort();
    let _ = writeln!(out, "matched .uasset packages: {}", matched.len());
    if let Some(p) = out_path {
        let _ = std::fs::write(p, format!("{out}\n(scanning {} packages...)\n", matched.len()));
    }

    let mut tex_total = 0usize;
    let mut tex_ok = 0usize;
    let mut tex_samples = Vec::new();
    let mut tex_errs = Vec::new();
    let mut imported_textures: IndexMap<String, TextureInfo> = IndexMap::new();

    let mut skel_total = 0usize;
    let mut skel_ok = 0usize;
    let mut skel_samples = Vec::new();
    let mut skel_errs = Vec::new();

    let mut mesh_total = 0usize;
    let mut mesh_ok = 0usize;
    let mut mesh_samples = Vec::new();
    let mut mesh_errs = Vec::new();

    let mut mat_total = 0usize;
    let mut mat_ok = 0usize;
    let mut mat_reparent_ok = 0usize;
    let mut mat_samples = Vec::new();
    let mut mat_errs = Vec::new();
    let mut decoded_mats = Vec::new();

    let mut data_probes: IndexMap<&'static str, (usize, Vec<String>)> = IndexMap::new();
    for (cls, cap) in [
        ("CharacterData", 1),
        ("SkinData", 2),
        ("PfgBranchGroup", 1),
        ("PfgColliderSet", 1),
        ("PfgFixedAnimDataAsset", 2),
        ("AnimMontage", 2),
        ("AnimSequence", 2),
    ] {
        data_probes.insert(cls, (cap, Vec::new()));
    }

    for (pkg_idx, path) in matched.iter().enumerate() {
        if let Some(p) = out_path
            && pkg_idx > 0
            && pkg_idx.is_multiple_of(64)
        {
            let _ = std::fs::write(p, format!("{out}\n(scanning {}/{}: {path})\n", pkg_idx + 1, matched.len()));
        }
        let Some((container, entry_idx)) = mount.set.locate_path(path) else { continue };
        let package_id = container.toc.chunk_ids.get(entry_idx).map_or(0, |c| c.id);
        let Ok(raw) = catch_result(|| container.read_entry(entry_idx)) else { continue };
        let Ok(mut hdr) = catch_result(|| ZenPackageHeader::parse(&raw)) else { continue };
        hdr.populate_imported_packages(package_id, &mount.set);
        let cx = PropContext::ue5(&hdr, mount.global_script.as_ref(), mount.usmap.as_ref());

        for exp in hdr.resolved_exports(mount.global_script.as_ref()) {
            if !exp.is_top_level {
                continue;
            }
            let short = exp.class_path.rsplit(['.', ':']).next().unwrap_or(&exp.class_path);
            match short {
                "Texture2D" | "TextureCube" => {
                    tex_total += 1;
                    match catch_result(|| read_texture(&raw, exp.index, &cx, package_id, Some(&mount.set))) {
                        Ok(tex) => match catch_result(|| encode_ue_texture(&tex)) {
                            Ok(mvtx) => {
                                tex_ok += 1;
                                imported_textures.insert(
                                    tex.path.to_ascii_lowercase(),
                                    TextureInfo::default_2d(tex.path.clone(), tex.width, tex.height),
                                );
                                if tex_samples.len() < 4 {
                                    let streamed = tex.mips.iter().filter(|m| m.streamed).count();
                                    tex_samples.push(format!(
                                        "  {} -> {}x{} {}, mips={} (streamed={}), srgb={}, mvtx={}B",
                                        tex.path,
                                        tex.width,
                                        tex.height,
                                        tex.pixel_format,
                                        tex.mips.len(),
                                        streamed,
                                        tex.srgb,
                                        mvtx.len()
                                    ));
                                }
                            }
                            Err(e) => {
                                if tex_errs.len() < 5 {
                                    tex_errs.push(format!("  {path}: MVTX encode: {e}"));
                                }
                            }
                        },
                        Err(e) => {
                            if tex_errs.len() < 5 {
                                let hint = tail_hex_hint(&raw, exp.index, &cx, 32);
                                tex_errs.push(format!("  {path}: {e}{hint}"));
                            }
                        }
                    }
                }
                "Skeleton" => {
                    skel_total += 1;
                    match catch_result(|| read_skeleton(&raw, exp.index, &cx)) {
                        Ok(sk) => {
                            let obj_path = hdr.export_object_path(exp.index, mount.global_script.as_ref());
                            match catch_result(|| encode_ue_skeleton(&obj_path, &sk)) {
                                Ok(bytes) => {
                                    skel_ok += 1;
                                    let head: Vec<&str> = sk.bones.iter().take(6).map(String::as_str).collect();
                                    skel_samples.push(format!(
                                        "  {obj_path} -> {} bones {:?}, json={}B",
                                        sk.bones.len(),
                                        head,
                                        bytes.len()
                                    ));
                                }
                                Err(e) => {
                                    if skel_errs.len() < 5 {
                                        skel_errs.push(format!("  {path}: skeleton encode: {e}"));
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if skel_errs.len() < 5 {
                                let hint = tail_hex_hint(&raw, exp.index, &cx, 32);
                                skel_errs.push(format!("  {path}: {e}{hint}"));
                            }
                        }
                    }
                }
                "SkeletalMesh" => {
                    mesh_total += 1;
                    match catch_result(|| {
                        read_skeletal_mesh(
                            &raw,
                            exp.index,
                            &cx,
                            package_id,
                            Some(&mount.set),
                            MeshReadOptions::default(),
                        )
                    }) {
                        Ok(mesh) => match catch_result(|| encode_ue_skeletal_mesh(&mesh)) {
                            Ok(mvm1) => {
                                mesh_ok += 1;
                                if mesh_samples.len() < 4 {
                                    let lod0 = mesh.lods.first().map_or_else(
                                        || "no-lod".into(),
                                        |l| {
                                            format!(
                                                "verts={}, idx={}, secs={}, 16b_wt={}",
                                                l.position.vertices,
                                                l.index.count,
                                                l.sections.len(),
                                                l.weights.use_16bit_bone_weight
                                            )
                                        },
                                    );
                                    let first_mat = mesh
                                        .materials
                                        .first()
                                        .map(|m| format!("{}={}", m.slot_name, m.material.as_deref().unwrap_or("none")))
                                        .unwrap_or_default();
                                    mesh_samples.push(format!(
                                        "  {} -> bones={}, mats={} ({first_mat}), lods={}, lod0[{lod0}], mvm1={}B",
                                        mesh.path,
                                        mesh.ref_skeleton.bones.len(),
                                        mesh.materials.len(),
                                        mesh.lods.len(),
                                        mvm1.len()
                                    ));
                                }
                            }
                            Err(e) => {
                                if mesh_errs.len() < 5 {
                                    mesh_errs.push(format!("  {path}: MVM1 encode: {e}"));
                                }
                            }
                        },
                        Err(e) => {
                            if mesh_errs.len() < 5 {
                                let hint = tail_hex_hint(&raw, exp.index, &cx, 48);
                                mesh_errs.push(format!("  {path}: {e}{hint}"));
                            }
                        }
                    }
                }
                "MaterialInstanceConstant" => {
                    mat_total += 1;
                    match catch_result(|| read_material_instance(&raw, exp.index, &cx)) {
                        Ok(mi) => {
                            mat_ok += 1;
                            if mat_samples.len() < 4 {
                                let first_tex = mi
                                    .textures
                                    .first()
                                    .map(|(k, v)| format!("{k}={v}"))
                                    .unwrap_or_else(|| "none".into());
                                mat_samples.push(format!(
                                    "  {} -> parent={}, tex={} ({first_tex}), scalar={}, vec={}",
                                    mi.path,
                                    mi.parent.as_deref().unwrap_or("none"),
                                    mi.textures.len(),
                                    mi.scalars.len(),
                                    mi.vectors.len()
                                ));
                            }
                            decoded_mats.push(mi);
                        }
                        Err(e) => {
                            if mat_errs.len() < 5 {
                                mat_errs.push(format!("  {path}: {e}"));
                            }
                        }
                    }
                }
                _ => {
                    if let Some((cap, samples)) = data_probes.get_mut(short)
                        && samples.len() < *cap
                    {
                        // For PfgFixedAnimDataAsset prefer an attack montage FAD if available.
                        let want = short != "PfgFixedAnimDataAsset"
                            || samples.is_empty()
                            || path.to_ascii_lowercase().contains("attack");
                        if want {
                            let summary = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                probe_object_summary(path, &raw, exp.index, &cx, short == "AnimSequence")
                            }))
                            .unwrap_or_else(|p| format!("  {path}: PANIC: {}", panic_payload_str(p.as_ref())));
                            samples.push(summary);
                        }
                    }
                }
            }
        }
    }

    if let Some((_, donor_bytes)) = &donor {
        for mi in &decoded_mats {
            match catch_result(|| reparent_ue_material(donor_bytes, mi, &imported_textures)) {
                Ok(_) => mat_reparent_ok += 1,
                Err(e) => {
                    if mat_errs.len() < 5 {
                        mat_errs.push(format!("  {}: MVMT reparent: {e}", mi.path));
                    }
                }
            }
        }
    }

    let _ = writeln!(out, "\n--- VISUAL ASSET CONVERSION DRY-RUN ---");
    let _ = writeln!(out, "Texture2D/Cube -> MVTX: {tex_ok}/{tex_total}");
    for s in &tex_samples {
        let _ = writeln!(out, "{s}");
    }
    for e in &tex_errs {
        let _ = writeln!(out, "  ERR:{e}");
    }

    let _ = writeln!(out, "Skeleton -> skeleton JSON: {skel_ok}/{skel_total}");
    for s in &skel_samples {
        let _ = writeln!(out, "{s}");
    }
    for e in &skel_errs {
        let _ = writeln!(out, "  ERR:{e}");
    }

    let _ = writeln!(out, "SkeletalMesh -> MVM1: {mesh_ok}/{mesh_total}");
    for s in &mesh_samples {
        let _ = writeln!(out, "{s}");
    }
    for e in &mesh_errs {
        let _ = writeln!(out, "  ERR:{e}");
    }

    if donor.is_some() {
        let _ = writeln!(
            out,
            "MaterialInstanceConstant -> params/MVMT: decoded {mat_ok}/{mat_total}, reparented {mat_reparent_ok}/{mat_ok}"
        );
    } else {
        let _ = writeln!(out, "MaterialInstanceConstant -> params: {mat_ok}/{mat_total}");
    }
    for s in &mat_samples {
        let _ = writeln!(out, "{s}");
    }
    for e in &mat_errs {
        let _ = writeln!(out, "  ERR:{e}");
    }

    let _ = writeln!(out, "\n--- GAMEPLAY & ANIMATION SCHEMA PROBES ---");
    for (cls, (_, samples)) in &data_probes {
        let _ = writeln!(out, "[{cls}] ({} sampled):", samples.len());
        for s in samples {
            let _ = writeln!(out, "{s}");
        }
    }

    Ok(out)
}

fn tail_hex_hint(raw: &[u8], export_idx: usize, cx: &PropContext<'_>, max_bytes: usize) -> String {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(slice) = cx.hdr.export_data_slice(raw, export_idx) else { return String::new() };
        match read_export_object(raw, export_idx, cx) {
            Ok(obj) => {
                let tail = &slice[obj.tail_offset..];
                let hex: Vec<String> = tail.iter().take(max_bytes).map(|b| format!("{b:02x}")).collect();
                format!(
                    " [props={}, tail_off={}, tail_len={}, bdm={}, head={}]",
                    obj.props.len(),
                    obj.tail_offset,
                    tail.len(),
                    cx.hdr.bulk_data_map.len(),
                    hex.join(" ")
                )
            }
            Err(_) => {
                let hex: Vec<String> = slice.iter().take(max_bytes.min(24)).map(|b| format!("{b:02x}")).collect();
                format!(
                    " [slice_len={}, hdr={}, cooked_hdr={}, bdm={}, slice_head={}]",
                    slice.len(),
                    cx.hdr.header_size,
                    cx.hdr.cooked_header_size,
                    cx.hdr.bulk_data_map.len(),
                    hex.join(" ")
                )
            }
        }
    }))
    .unwrap_or_default()
}

fn probe_object_summary(
    path: &str,
    raw: &[u8],
    export_idx: usize,
    cx: &PropContext<'_>,
    show_tail_hex: bool,
) -> String {
    let mut s = format!("  {path}:");
    let slice = match cx.hdr.export_data_slice(raw, export_idx) {
        Ok(sl) => sl,
        Err(e) => {
            let _ = write!(s, " slice error: {e}");
            return s;
        }
    };
    match read_export_object(raw, export_idx, cx) {
        Ok(obj) => {
            let tail = &slice[obj.tail_offset..];
            let _ = writeln!(s, " {} props, tail={}B (exports={})", obj.props.len(), tail.len(), cx.hdr.exports.len());
            for (k, v) in &obj.props {
                let _ = writeln!(s, "    {k} = {}", format_ue_value_compact(v, 0));
            }
            if show_tail_hex {
                let hex: Vec<String> = tail.iter().take(64).map(|b| format!("{b:02x}")).collect();
                let _ = writeln!(s, "    <tail hex[0..{}]>: {}", tail.len().min(64), hex.join(" "));
                // Also list sub-export classes (e.g. AnimBoneCompressionSettings / ACL) for AnimSequence diagnostics.
                let subs: Vec<String> = cx
                    .hdr
                    .resolved_exports(cx.global)
                    .into_iter()
                    .filter(|e| e.index != export_idx)
                    .take(8)
                    .map(|e| format!("{}:{}", e.name, e.class_path))
                    .collect();
                if !subs.is_empty() {
                    let _ = writeln!(s, "    <sub-exports>: {}", subs.join(", "));
                }
            }
        }
        Err(e) => {
            let _ = write!(s, " DECODE ERR: {e}");
        }
    }
    s
}

fn format_ue_value_compact(v: &UeValue, depth: usize) -> String {
    match v {
        UeValue::Null => "null".into(),
        UeValue::Bool(b) => b.to_string(),
        UeValue::Int(i) => i.to_string(),
        UeValue::UInt(u) => u.to_string(),
        UeValue::Float(f) => format!("{f:.4}"),
        UeValue::Double(d) => format!("{d:.4}"),
        UeValue::Str(s) | UeValue::Name(s) | UeValue::Text(s) => {
            if s.chars().count() > 100 {
                let prefix: String = s.chars().take(100).collect();
                format!("{prefix:?}...")
            } else {
                format!("{s:?}")
            }
        }
        UeValue::Enum(e) => e.clone(),
        UeValue::Object(o) => o.as_deref().unwrap_or("None").to_owned(),
        UeValue::SoftObject { package, asset, sub_path } => {
            if sub_path.is_empty() {
                format!("Soft({package}.{asset})")
            } else {
                format!("Soft({package}.{asset}:{sub_path})")
            }
        }
        UeValue::Guid(g) => format!("Guid({:02x}{:02x}{:02x}{:02x}...)", g[0], g[1], g[2], g[3]),
        UeValue::Bytes(b) => format!("Bytes({}B)", b.len()),
        UeValue::Array(items) => {
            if items.is_empty() {
                return "[]".into();
            }
            if depth >= 2 {
                return format!("[{} items]", items.len());
            }
            let shown: Vec<String> = items.iter().take(2).map(|x| format_ue_value_compact(x, depth + 1)).collect();
            if items.len() > 2 {
                format!("[{}, ... (+{} more)]", shown.join(", "), items.len() - 2)
            } else {
                format!("[{}]", shown.join(", "))
            }
        }
        UeValue::Map(pairs) => {
            if pairs.is_empty() {
                return "{}".into();
            }
            if depth >= 2 {
                return format!("Map({} entries)", pairs.len());
            }
            let shown: Vec<String> = pairs
                .iter()
                .take(2)
                .map(|(k, val)| {
                    format!("{}: {}", format_ue_value_compact(k, depth + 1), format_ue_value_compact(val, depth + 1))
                })
                .collect();
            if pairs.len() > 2 {
                format!("{{{}: ... (+{} more)}}", shown.join(", "), pairs.len() - 2)
            } else {
                format!("{{{}}}", shown.join(", "))
            }
        }
        UeValue::Struct(m) => {
            if m.is_empty() {
                return "{}".into();
            }
            if depth >= 2 {
                let keys: Vec<&str> = m.keys().take(6).map(String::as_str).collect();
                return format!("Struct({} fields: {:?})", m.len(), keys);
            }
            let shown: Vec<String> =
                m.iter().take(6).map(|(k, val)| format!("{k}={}", format_ue_value_compact(val, depth + 1))).collect();
            if m.len() > 6 {
                format!("{{{}, ... (+{} fields)}}", shown.join(", "), m.len() - 6)
            } else {
                format!("{{{}}}", shown.join(", "))
            }
        }
    }
}
