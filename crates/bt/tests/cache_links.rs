//! Review H04 (phase 2A fix 2): BT never writes through a link left in the
//! cache. The owner's rule: the cache root and every level below it may
//! hold no junction, symlink, reparse point or hard link; one found, nothing
//! is added and the owner is told where it is.
//!
//! On c68b7bc only the path down to the info hash folder was checked: a
//! junction below it, or a file hard-linked to a file outside, was followed
//! by librqbit's storage and written to (docs/evidence/fix2_bt_on_c68b7bc.rs).

#![cfg(windows)]

mod common;

use anime_bt::{Engine, EngineConfig, Source, APP_UPLOAD_LIMIT};
use common::made_up_torrent;
use std::path::Path;
use std::time::Duration;

fn offline(root: &Path) -> EngineConfig {
    EngineConfig { cache_root: root.to_path_buf(), upload_limit_bps: APP_UPLOAD_LIMIT, dht: false, trackers: false, listen: None }
}

fn junction(link: &Path, to: &Path) {
    let ok = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(to).stdout(std::process::Stdio::null()).status().unwrap().success();
    assert!(ok, "mklink /J");
}

#[test]
fn h04_bt_never_writes_through_a_link_in_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("bt-cache");
    std::fs::create_dir_all(&cache).unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let (_, bytes) = made_up_torrent(&tmp.path().join("src"), "ep01.mkv", 512 * 1024, 9);
    let e = Engine::start(offline(&cache)).unwrap();
    let meta = e.inspect(&Source::Torrent(bytes), &[], Duration::from_secs(10)).unwrap();
    let dir = cache.join(&meta.info_hash);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. a junction somewhere below the torrent's folder
    junction(&dir.join("Extras"), &outside);
    let err = e.add(&meta, &dir, 0, &[]).unwrap_err();
    assert!(format!("{err:#}").contains("連結"), "{err:#}");
    assert!(e.running().is_empty(), "nothing added");
    std::fs::remove_dir(dir.join("Extras")).unwrap();

    // 2. the episode's file already there as a hard link to a file outside
    let owners = outside.join("owners-file.mkv");
    std::fs::write(&owners, b"the owner's own file").unwrap();
    std::fs::hard_link(&owners, dir.join("ep01.mkv")).unwrap();
    let err = e.add(&meta, &dir, 0, &[]).unwrap_err();
    assert!(format!("{err:#}").contains("硬連結"), "{err:#}");
    assert!(e.running().is_empty());
    assert_eq!(std::fs::read(&owners).unwrap(), b"the owner's own file", "the file outside is untouched");
    std::fs::remove_file(dir.join("ep01.mkv")).unwrap();

    // 3. a junction elsewhere in the cache (another torrent's folder): still nothing
    let other = cache.join("0000000000000000000000000000000000000000");
    junction(&other, &outside);
    assert!(e.add(&meta, &dir, 0, &[]).is_err());
    std::fs::remove_dir(&other).unwrap();

    // a clean cache: added, and the files stay inside
    let id = e.add(&meta, &dir, 0, &[]).unwrap();
    assert_eq!(e.running(), vec![id]);
    e.close_all();
    let outside_now: Vec<_> = std::fs::read_dir(&outside).unwrap().flatten().map(|d| d.file_name()).collect();
    assert_eq!(outside_now.len(), 1, "{outside_now:?}");
}

/// R3-04 (fix 3): the folder the cache is in was moved through a junction
/// (here the data folder; AppData moved elsewhere is the same). BT neither
/// starts nor writes anything there: nothing appears behind the junction.
#[test]
fn r3_04_bt_never_writes_through_a_link_above_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real-data");
    std::fs::create_dir_all(&real).unwrap();
    let data = tmp.path().join("data");
    junction(&data, &real);
    let cache = data.join("bt-cache");
    let started = Engine::start(offline(&cache));
    let added = started.as_ref().ok().map(|e| {
        let (_, bytes) = made_up_torrent(&tmp.path().join("src"), "ep01.mkv", 256 * 1024, 4);
        let meta = e.inspect(&Source::Torrent(bytes), &[], Duration::from_secs(10)).unwrap();
        let dir = cache.join(&meta.info_hash);
        let _ = std::fs::create_dir_all(&dir);
        e.add(&meta, &dir, 0, &[]).is_ok()
    });
    let behind: Vec<String> = std::fs::read_dir(&real).unwrap().flatten().map(|d| d.file_name().to_string_lossy().to_string()).collect();
    println!("{{\"engine_started\":{},\"torrent_added\":{added:?},\"behind_the_junction\":{behind:?}}}", started.is_ok());
    let e = started.err().expect("BT does not start on a cache under a junction");
    assert!(format!("{e:#}").contains("連結"), "{e:#}");
    assert!(behind.is_empty(), "nothing written through the junction: {behind:?}");
}
