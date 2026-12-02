//! UE5 IoStore (`.utoc` / `.ucas` + `global.utoc`), Zen Package header, and `.usmap` schema reader for inspecting
//! and backporting 2024–2025 MultiVersus relaunch assets from the player's own local copy.

pub mod assets;
pub mod compress;
pub mod container;
pub mod crypto;
pub mod exekey;
pub mod global;
pub mod props;
pub mod toc;
pub mod usmap;
pub mod zen;

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::Serialize;

pub use compress::{CompressionMethod, OodleLib};
pub use container::{IoStoreContainer, IoStoreSet, normalize_virtual_path};
pub use crypto::AesKey;
pub use exekey::{ExeKeyScanReport, find_key_in_exe, find_shipping_exe_near};
pub use global::{GlobalScriptObjects, MappedName, NameBatch, PackageObjectIndex};
pub use props::{DecodedObject, PropContext, UeValue};
pub use toc::{ChunkId, ChunkType, Toc, TocHeader};
pub use usmap::{UnversionedHeader, Usmap, UsmapPropType, UsmapProperty, UsmapStruct};
pub use zen::{ZenExportInfo, ZenPackageHeader, ZenSummaryVersion};

/// Errors produced while reading UE5 IoStore containers, Zen packages, or `.usmap` schemas.
#[derive(Debug, thiserror::Error)]
pub enum IoStoreError {
    #[error("{path}: {1}", path = .0.display())]
    Io(PathBuf, #[source] std::io::Error),
    #[error("iostore format: {0}")]
    Format(String),
    #[error("iostore crypto: {0}")]
    Crypto(String),
    #[error("iostore decompress: {0}")]
    Decompress(String),
    #[error("iostore not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, IoStoreError>;

/// Summary of one `.utoc` container found in a relaunch install.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSummary {
    pub name: String,
    pub toc_version: u8,
    pub entries: u32,
    pub blocks: u32,
    pub partitions: u32,
    pub encrypted: bool,
    pub signed: bool,
    pub indexed: bool,
    pub directory_index_locked: bool,
    pub compression_methods: Vec<String>,
    pub mount_point: Option<String>,
    pub indexed_files: usize,
}

/// Summary of one matched package inspected with `--classes`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageSummary {
    pub path: String,
    pub summary_version: String,
    pub unversioned: bool,
    pub top_level_exports: Vec<(String, String)>,
}

/// Complete structural summary returned by [`inspect_relaunch_dir`].
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelaunchInspection {
    pub paks_dir: PathBuf,
    pub oodle_path: Option<PathBuf>,
    pub oodle_backend: String,
    pub aes_key_source: Option<String>,
    pub has_global_utoc: bool,
    pub global_script_objects: Option<usize>,
    pub usmap_structs: Option<usize>,
    pub containers: Vec<ContainerSummary>,
    pub total_indexed_paths: usize,
    pub matched_paths: Vec<String>,
    pub matched_packages: Vec<PackageSummary>,
    pub class_counts: IndexMap<String, usize>,
    pub warnings: Vec<String>,
}

/// Options for [`inspect_relaunch_dir`].
#[derive(Clone, Debug, Default)]
pub struct InspectOptions {
    pub aes_key: Option<AesKey>,
    /// Optional explicit path to `*-Win64-Shipping.exe` for local AES key auto-detection.
    pub exe_path: Option<PathBuf>,
    pub oodle_path: Option<PathBuf>,
    pub usmap_path: Option<PathBuf>,
    /// Case-insensitive substring filter applied to indexed virtual paths (e.g. `"marceline"` or `"c031"`).
    pub filter: Option<String>,
    /// When true, parses Zen Package headers of matched `.uasset` files to resolve top-level UE class names.
    pub inspect_classes: bool,
    /// Maximum number of matched paths to emit in the summary (0 = unlimited).
    pub limit: usize,
}

/// Resolves a game root directory or `MultiVersus/Content/Paks` directory to the `Paks` folder holding `.utoc` files.
pub fn resolve_paks_dir(root: &Path) -> Result<PathBuf> {
    let candidates =
        [root.to_path_buf(), root.join("MultiVersus/Content/Paks"), root.join("Content/Paks"), root.join("Paks")];
    for c in candidates {
        if c.is_dir()
            && std::fs::read_dir(&c)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("utoc")))
        {
            return Ok(c);
        }
    }
    Err(IoStoreError::NotFound(format!(
        "no .utoc files found in {} (or MultiVersus/Content/Paks underneath it)",
        root.display()
    )))
}

/// Inspects a local UE5 MultiVersus Relaunch installation directory, reporting container metadata, compression codecs,
/// encryption status, global script objects, and matched character packages.
pub fn inspect_relaunch_dir(root: &Path, opts: &InspectOptions) -> Result<RelaunchInspection> {
    let paks_dir = resolve_paks_dir(root)?;
    let mut warnings = Vec::new();

    let oodle_path = opts.oodle_path.clone().or_else(|| OodleLib::find_near(&paks_dir));
    let oodle = match &oodle_path {
        Some(p) => match OodleLib::load(p) {
            Ok(lib) => Some(lib),
            Err(e) => {
                warnings.push(format!("failed to load Oodle library {}: {e}", p.display()));
                None
            }
        },
        None => None,
    };
    let oodle_backend = match &oodle {
        Some(lib) => format!("dll ({})", lib.path().display()),
        None => "built-in (oozextract)".into(),
    };

    let usmap_structs = match &opts.usmap_path {
        Some(p) => match Usmap::open(p, oodle.as_deref()) {
            Ok(u) => Some(u.structs.len()),
            Err(e) => {
                warnings.push(format!("failed to read .usmap {}: {e}", p.display()));
                None
            }
        },
        None => None,
    };

    let mut aes_key_source = opts.aes_key.as_ref().map(|_| "user-supplied".to_owned());
    let mut set = IoStoreSet::open_dir(&paks_dir, opts.aes_key.clone(), oodle.clone())?;

    // If any container is AES-locked and no explicit key was supplied, attempt local key recovery from the player's
    // own shipping exe beside the paks folder.
    if opts.aes_key.is_none()
        && let Some(enc_idx) = set.containers.iter().find_map(|c| c.toc.encrypted_directory_index.as_deref())
    {
        let exe_path = opts.exe_path.clone().or_else(|| find_shipping_exe_near(&paks_dir));
        if let Some(exe) = exe_path {
            let exe_name = exe.file_name().and_then(|n| n.to_str()).unwrap_or("exe").to_owned();
            match find_key_in_exe(&exe, enc_idx) {
                Ok(rep) => {
                    if let Some(key) = rep.key {
                        let strat = rep.strategy.unwrap_or("unknown");
                        aes_key_source = Some(format!(
                            "auto from {exe_name} ({strat}, {} tested in {}ms)",
                            rep.candidates_tested, rep.elapsed_ms
                        ));
                        set = IoStoreSet::open_dir(&paks_dir, Some(key), oodle)?;
                    } else {
                        aes_key_source = Some(format!(
                            "not found in {exe_name} ({} candidates tested in {}ms)",
                            rep.candidates_tested, rep.elapsed_ms
                        ));
                    }
                }
                Err(e) => {
                    warnings.push(format!("auto AES key scan of {} failed: {e}", exe.display()));
                }
            }
        }
    }

    let mut containers = Vec::new();
    let push_summary = |c: &IoStoreContainer, out: &mut Vec<ContainerSummary>| {
        out.push(ContainerSummary {
            name: c.name.clone(),
            toc_version: c.toc.header.version,
            entries: c.toc.header.entry_count,
            blocks: c.toc.header.compressed_block_entry_count,
            partitions: c.toc.header.partition_count,
            encrypted: c.toc.header.is_encrypted(),
            signed: c.toc.header.is_signed(),
            indexed: c.toc.header.is_indexed(),
            directory_index_locked: c.toc.directory_index_locked,
            compression_methods: c.toc.compression_method_names.clone(),
            mount_point: c.toc.mount_point.clone(),
            indexed_files: c.toc.files.len(),
        });
    };
    if let Some(g) = &set.global {
        push_summary(g, &mut containers);
    }
    for c in &set.containers {
        push_summary(c, &mut containers);
    }

    if containers.iter().any(|c| c.directory_index_locked) {
        warnings.push(
            "one or more .utoc containers are AES-encrypted; pass --aes-key <0x...|base64> or --aes-key-file <path> to unlock directory listings"
                .into(),
        );
    }

    let global_script = if let Some(g) = &set.global {
        match GlobalScriptObjects::load(g) {
            Ok(gs) => Some(gs),
            Err(e) => {
                warnings.push(format!("global.utoc ScriptObjects unreadable: {e}"));
                None
            }
        }
    } else {
        None
    };

    let filter_low = opts.filter.as_deref().map(str::to_ascii_lowercase);
    let mut matched_paths: Vec<String> = set
        .paths()
        .filter(|p| filter_low.as_ref().is_none_or(|f| p.to_ascii_lowercase().contains(f)))
        .map(str::to_owned)
        .collect();
    matched_paths.sort();
    if opts.limit > 0 && matched_paths.len() > opts.limit {
        matched_paths.truncate(opts.limit);
    }

    let mut matched_packages = Vec::new();
    let mut class_counts: IndexMap<String, usize> = IndexMap::new();
    let probe_paths: Vec<String> = if opts.inspect_classes {
        matched_paths.clone()
    } else if !matched_paths.is_empty() {
        // Probe up to 3 representative `.uasset` files (preferring Marceline or character data assets) so a single
        // inspection pass verifies Oodle decompression, Zen header version, and unversioned property status.
        let mut picks = Vec::new();
        for pred in [
            |low: &str| low.ends_with(".uasset") && low.contains("marceline"),
            |low: &str| low.ends_with(".uasset") && low.contains("/characters/") && low.contains("character_"),
            |low: &str| low.ends_with(".uasset"),
        ] {
            for p in &matched_paths {
                if picks.len() >= 3 {
                    break;
                }
                let low = p.to_ascii_lowercase();
                if pred(&low) && !picks.contains(p) {
                    picks.push(p.clone());
                }
            }
        }
        picks
    } else {
        Vec::new()
    };

    for p in &probe_paths {
        let low = p.to_ascii_lowercase();
        if !low.ends_with(".uasset") && !low.ends_with(".umap") {
            continue;
        }
        match set.read_path(p) {
            Ok(bytes) => match ZenPackageHeader::parse(&bytes) {
                Ok(hdr) => {
                    let exps: Vec<(String, String)> = hdr
                        .resolved_exports(global_script.as_ref())
                        .into_iter()
                        .filter(|e| e.is_top_level)
                        .map(|e| {
                            *class_counts.entry(e.class_path.clone()).or_default() += 1;
                            (e.name, e.class_path)
                        })
                        .collect();
                    let sv = match hdr.summary_version {
                        ZenSummaryVersion::Ue50To52 => "UE5.0-5.2",
                        ZenSummaryVersion::Ue53Plus => "UE5.3+",
                    };
                    matched_packages.push(PackageSummary {
                        path: p.clone(),
                        summary_version: sv.into(),
                        unversioned: hdr.is_unversioned(),
                        top_level_exports: exps,
                    });
                }
                Err(e) => warnings.push(format!("{p}: ZenPackage parse error: {e}")),
            },
            Err(e) => warnings.push(format!("{p}: chunk read error: {e}")),
        }
    }

    Ok(RelaunchInspection {
        paks_dir,
        oodle_path,
        oodle_backend,
        aes_key_source,
        has_global_utoc: set.global.is_some(),
        global_script_objects: global_script.as_ref().map(|g| g.entries.len()),
        usmap_structs,
        containers,
        total_indexed_paths: set.path_count(),
        matched_paths,
        matched_packages,
        class_counts,
        warnings,
    })
}
