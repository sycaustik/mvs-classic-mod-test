use std::path::PathBuf;

use mvs_store::KindRecord;
use mvs_store::manage::write_manifest;

use super::*;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mvs-import-mods-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn record(file: &str) -> KindRecord {
    KindRecord {
        version: 1,
        file: file.into(),
        entries: 0,
        bytes: 0,
        failed: 0,
        partial: false,
        reads: Default::default(),
    }
}

/// A base store naming one kind outside the registry (no version check) and its layer built from `mods`.
fn store_with_layer(dir: &Path, mods: &[PathBuf]) {
    let base = Manifest {
        format: mvs_store::STORE_FORMAT,
        build_id: "b1".into(),
        catalog: None,
        catalog_version: None,
        kinds: [("probe".to_string(), record("probe@1-a.pack"))].into_iter().collect(),
    };
    write_manifest(dir, &base).unwrap();
    let layer = layer_dir(dir);
    std::fs::create_dir_all(&layer).unwrap();
    let infos: Vec<ModInfo> = mods
        .iter()
        .map(|p| {
            let (bytes, hash) = mvs_pak::mods::hash_file(p).unwrap();
            ModInfo { file: p.file_name().unwrap().to_string_lossy().into_owned(), bytes, hash, ..Default::default() }
        })
        .collect();
    let m = LayerManifest {
        format: LAYER_FORMAT,
        build_id: "b1".into(),
        mods: mods.iter().zip(&infos).map(|(p, i)| layer_mod(p, i)).collect(),
        base: [("probe".to_string(), "probe@1-a.pack".to_string())].into_iter().collect(),
        kinds: Default::default(),
    };
    write_layer(&layer, &m).unwrap();
}

#[test]
fn a_layer_is_current_until_a_mod_or_the_base_changes() {
    let dir = tmp("current");
    let mods_dir = dir.join("modsfolder");
    std::fs::create_dir_all(&mods_dir).unwrap();
    let a = mods_dir.join("a_P.pak");
    let b = mods_dir.join("b_P.pak");
    std::fs::write(&a, b"first mod").unwrap();
    std::fs::write(&b, b"second").unwrap();
    let store = dir.join("store");
    std::fs::create_dir_all(&store).unwrap();
    store_with_layer(&store, &[a.clone(), b.clone()]);
    assert!(mods_current(&store, &[a.clone(), b.clone()]));
    // another order, another set
    assert!(!mods_current(&store, &[b.clone(), a.clone()]));
    assert!(!mods_current(&store, std::slice::from_ref(&a)));
    // no mods: stale while the layer is there
    assert!(!mods_current(&store, &[]));

    // the same bytes written again: the write time moves, the hash holds
    std::fs::write(&a, b"first mod").unwrap();
    let f = std::fs::File::options().write(true).open(&a).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
    drop(f);
    assert!(mods_current(&store, &[a.clone(), b.clone()]));
    // other bytes of the same length
    std::fs::write(&a, b"first moe").unwrap();
    let f = std::fs::File::options().write(true).open(&a).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(10)).unwrap();
    drop(f);
    assert!(!mods_current(&store, &[a.clone(), b.clone()]));

    // the base's kind rebuilt
    store_with_layer(&store, &[a.clone(), b.clone()]);
    assert!(mods_current(&store, &[a.clone(), b.clone()]));
    let mut base = read_manifest(&store).unwrap().unwrap();
    base.kinds.insert("probe".into(), record("probe@1-b.pack"));
    write_manifest(&store, &base).unwrap();
    assert!(!mods_current(&store, &[a.clone(), b.clone()]));
    // a kind more in the base
    store_with_layer(&store, &[a.clone(), b.clone()]);
    let mut base = read_manifest(&store).unwrap().unwrap();
    base.kinds.insert("other".into(), record("other@1-a.pack"));
    write_manifest(&store, &base).unwrap();
    assert!(!mods_current(&store, &[a.clone(), b.clone()]));
    // a layer that does not read
    store_with_layer(&store, &[a.clone(), b.clone()]);
    std::fs::write(layer_dir(&store).join(mvs_store::layer::LAYER_MANIFEST), b"{").unwrap();
    assert!(!mods_current(&store, &[a, b]));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn no_mods_delete_the_layer() {
    let dir = tmp("clear");
    let m = dir.join("x_P.pak");
    std::fs::write(&m, b"mod").unwrap();
    store_with_layer(&dir, std::slice::from_ref(&m));
    std::fs::write(layer_dir(&dir).join("fighter@1-a.pack"), b"pack").unwrap();
    assert!(layer_dir(&dir).is_dir());
    assert!(has_layer(&dir));
    clear_layer(&dir).unwrap();
    assert!(!has_layer(&dir));
    assert!(!layer_dir(&dir).exists());
    assert!(mods_current(&dir, &[]));
    // the base stays
    assert!(read_manifest(&dir).unwrap().is_some());
    // no layer to delete
    clear_layer(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn sweep_layer_removes_orphaned_packs() {
    let dir = tmp("sweep");
    let m = dir.join("x_P.pak");
    std::fs::write(&m, b"mod").unwrap();
    store_with_layer(&dir, std::slice::from_ref(&m));
    let layer = layer_dir(&dir);
    let orphan = layer.join("fighter@1-old.pack");
    std::fs::write(&orphan, b"old").unwrap();
    sweep_layer(&dir).unwrap();
    assert!(!orphan.exists());
    assert!(has_layer(&dir));
    // without a manifest, sweep removes any leftover pack and the folder itself
    std::fs::remove_file(layer.join(mvs_store::layer::LAYER_MANIFEST)).unwrap();
    std::fs::write(&orphan, b"leftover").unwrap();
    assert!(mods_current(&dir, &[]));
    sweep_layer(&dir).unwrap();
    assert!(!layer.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_sim_kinds_never_read_a_mod() {
    for k in KINDS {
        let sim = k.side() == Side::Sim;
        assert_eq!(sim, k.id() == "gamedata", "{}", k.id());
        assert_eq!(sim, mvs_store::layer::NEVER_LAYERED.contains(&k.id()), "{}", k.id());
    }
}

#[test]
fn an_entry_is_reached_by_a_file_or_a_layer_entry_it_read() {
    let entries = vec![
        ("/A.A".to_string(), Reads::from_keys(["game/a/tex", "@material:/M.M"])),
        ("/B.B".to_string(), Reads::from_keys(["game/b/mesh", "@fighter:*"])),
        ("/C.C".to_string(), Reads::from_keys(["game/c/mesh"])),
    ];
    let deps = crate::deps::decode(&crate::deps::encode(&entries, &[])).unwrap();
    let changed: HashSet<&str> = ["game/c/mesh"].into_iter().collect();
    let none = IndexMap::new();
    assert!(!reached(&deps, "/A.A", &changed, &none));
    assert!(!reached(&deps, "/B.B", &changed, &none));
    assert!(reached(&deps, "/C.C", &changed, &none));
    assert!(!reached(&deps, "/D.D", &changed, &none));
    assert_eq!(
        mods_of(["game/c/mesh", "game/x"].into_iter(), &[("game/c/mesh".to_string(), 1)].into_iter().collect()),
        [1]
    );
    assert_eq!(folder("game/a/tex"), "game/a");
}
