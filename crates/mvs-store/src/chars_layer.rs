//! (the port's own) Opt-in custom character store layer (`<store>/chars/`): holds additive packs for custom or
//! backported characters (including their `gamedata` entries and extended `/GameData/Index`) without mutating the
//! beta's base store or loosening the visual-only rule of `<store>/mods/`.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::manage::{rename_retry, write_synced};
use crate::{KindRecord, Manifest, Result, StoreError};

/// The custom character layer's folder inside a store folder.
pub const CHARS_DIR: &str = "chars";
/// The custom character layer's manifest file name.
pub const CHARS_MANIFEST: &str = "manifest";
/// The custom character manifest format version this reader reads.
pub const CHARS_FORMAT: u32 = 1;

/// One custom or backported character source included in the layer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CharsEntry {
    /// Playable character key added by this source (never a vanilla beta roster key).
    pub key: String,
    /// Source descriptor or `.pak` file name relative to the custom characters folder.
    pub file: String,
    pub bytes: u64,
    /// SHA-256, lower-case hex.
    pub hash: String,
    /// Last write time in milliseconds since 1970.
    pub modified: u64,
}

/// `<store>/chars/manifest`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CharsManifest {
    pub format: u32,
    /// The base store's build id.
    pub build_id: String,
    /// Custom characters included in this layer, in roster append order.
    pub characters: Vec<CharsEntry>,
    /// Every kind of the base store when this layer was built, with its pack file.
    pub base: IndexMap<String, String>,
    /// The layer's own packs by kind (files inside `<store>/chars/`).
    pub kinds: IndexMap<String, KindRecord>,
}

impl CharsManifest {
    /// Whether this layer was built over the base store `base` names now.
    pub fn current_for(&self, base: &Manifest) -> bool {
        self.format == CHARS_FORMAT
            && self.build_id == base.build_id
            && self.base.len() == base.kinds.len()
            && base.kinds.iter().all(|(k, r)| self.base.get(k) == Some(&r.file))
    }

    /// The layer's packs as a store manifest of its folder (what `clean_store` keeps).
    pub fn as_manifest(&self) -> Manifest {
        Manifest {
            format: crate::STORE_FORMAT,
            build_id: self.build_id.clone(),
            catalog: None,
            catalog_version: None,
            kinds: self.kinds.clone(),
        }
    }

    /// The custom character keys provided by this layer.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.characters.iter().map(|c| c.key.as_str())
    }
}

/// The custom character layer folder of the store in `dir`.
pub fn chars_dir(dir: &Path) -> PathBuf {
    dir.join(CHARS_DIR)
}

/// Reads the custom character layer manifest in `layer`, `None` when absent.
pub fn read_chars(layer: &Path) -> Result<Option<CharsManifest>> {
    let file = layer.join(CHARS_MANIFEST);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StoreError::Io(file, e)),
    };
    let m: CharsManifest = serde_json::from_str(&text).map_err(|e| StoreError::Format(file.clone(), e.to_string()))?;
    if m.format != CHARS_FORMAT {
        return Err(StoreError::Format(
            file,
            format!("chars layer format {} (this reader reads {CHARS_FORMAT})", m.format),
        ));
    }
    Ok(Some(m))
}

/// Writes the custom character layer manifest atomically into `layer`.
pub fn write_chars(layer: &Path, m: &CharsManifest) -> Result<()> {
    let text =
        serde_json::to_vec_pretty(m).map_err(|e| StoreError::Format(layer.join(CHARS_MANIFEST), e.to_string()))?;
    let tmp = layer.join(format!("{CHARS_MANIFEST}.tmp"));
    write_synced(&tmp, &text)?;
    rename_retry(&tmp, &layer.join(CHARS_MANIFEST))
}

/// Opens the custom character layer of `dir` when present and current for `base`; stale or broken layers are ignored.
pub fn open_chars(dir: &Path, base: &Manifest) -> Option<(PathBuf, CharsManifest)> {
    let layer = chars_dir(dir);
    match read_chars(&layer) {
        Ok(None) => None,
        Ok(Some(m)) if m.current_for(base) => Some((layer, m)),
        Ok(Some(_)) => {
            eprintln!("store: the custom character layer in {} is not built over this store: ignored", layer.display());
            None
        }
        Err(e) => {
            eprintln!("store: the custom character layer does not read ({e}): ignored");
            None
        }
    }
}
