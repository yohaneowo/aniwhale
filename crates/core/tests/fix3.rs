//! Phase 2A fix 3 (review round 3 of 86c3c1b), anime-core: the cache under
//! a junction (R3-04) and what the website's danmaku proxy answers (R3-10).

use anime_core::danmaku::{self, ass::Style, site, MatchQuery};
use anime_core::db::Db;
use anime_core::http::{Recorder, Response};
use anime_core::media::{self, NewBtItem};
use anime_core::secrets::MemoryStore;
use std::path::Path;
use std::sync::Arc;

#[cfg(windows)]
fn junction(link: &Path, to: &Path) {
    let ok = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(to).stdout(std::process::Stdio::null()).status().unwrap().success();
    assert!(ok, "mklink /J");
}

#[cfg(unix)]
fn junction(link: &Path, to: &Path) {
    std::os::unix::fs::symlink(to, link).unwrap();
}

/// R3-04: the data folder (or AppData) was moved elsewhere through a
/// junction, so the cache root is behind it. Nothing in the cache is made,
/// opened or removed through the junction: saving a torrent, finding a
/// finished file and deleting an item are all refused, and the files behind
/// it stay as they are.
#[test]
fn r3_04_the_cache_is_never_used_through_a_link_above_it() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real-data");
    let hash = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";
    let owners = real.join("bt-cache").join(hash).join("ep05.mkv");
    std::fs::create_dir_all(owners.parent().unwrap()).unwrap();
    std::fs::write(&owners, b"the owner's file").unwrap();
    let data = tmp.path().join("data");
    junction(&data, &real);
    let root = data.join("bt-cache");
    let db = Db::open_in_memory().unwrap();
    let it = media::upsert_bt_item(
        &db,
        &root,
        &NewBtItem {
            work_id: None,
            episode: Some(5),
            site: "feed".into(),
            title: "[G] x - 05".into(),
            parsed: serde_json::json!({}),
            source_url: "u".into(),
            info_hash: Some(hash.into()),
        },
    )
    .unwrap();
    media::set_bt_file(&db, it.id, hash, &root.join(hash), 0, "ep05.mkv", 16).unwrap();
    let it = media::bt_item(&db, it.id).unwrap();
    let saved = media::save_torrent(&root, hash, b"d8:announce0:e");
    let opened = media::cached_file(&root, &it);
    let deleted = media::delete_cache_item(&db, &root, it.id);
    let behind: Vec<String> = std::fs::read_dir(real.join("bt-cache")).unwrap().flatten().map(|d| d.file_name().to_string_lossy().to_string()).collect();
    println!(
        "{{\"save_torrent\":{:?},\"cached_file\":{:?},\"delete\":{:?},\"behind_the_junction\":{behind:?}}}",
        saved.as_ref().map_err(|e| e.to_string()),
        opened.as_ref().map_err(|e| e.to_string()),
        deleted.as_ref().map_err(|e| e.to_string())
    );
    assert!(saved.is_err(), "no torrent written through the junction");
    assert!(opened.is_err(), "no file played through it");
    assert!(deleted.is_err(), "nothing removed through it");
    assert_eq!(behind, vec![hash.to_string()], "nothing new behind the junction");
    assert_eq!(std::fs::read(&owners).unwrap(), b"the owner's file");
    assert!(anime_core::fs_safe::check_tree(&root).unwrap_err().to_string().contains("連結"));
}

/// R3-10: whatever the proxy (or something in front of it) writes back when
/// it refuses never reaches SQLite or what the app shows: the danmaku row of
/// the video keeps one of the app's fixed codes and its own words.
#[test]
fn r3_10_the_proxys_error_text_never_reaches_sqlite() {
    let junk = "upstream says: token=ydt_LEAKED <img src=x onerror=alert(1)> db=hunter2";
    for status in [502u16, 503, 500, 400] {
        let db = Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let body = serde_json::json!({"error": junk, "message": junk}).to_string();
        let http = Arc::new(Recorder::new(move |_| Response { status, headers: vec![], body: body.clone() }));
        let secrets = Arc::new(MemoryStore::default());
        let base = "https://dev.example.test";
        site::store_token(secrets.as_ref(), base, "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG").unwrap();
        let proxy = site::SiteProxy::new(http, secrets, base);
        let q = MatchQuery { file_name: "[G] A - 01".into(), file_hash: "0123456789abcdef0123456789abcdef".into(), file_size: 99, duration: 0, bangumi_episode: None };
        let e = danmaku::prepare(&db, &proxy, &q, &Style::default(), tmp.path()).unwrap_err();
        let shown = format!("{e:#}");
        let row = media::danmaku(&db, &media::media_key(&q.file_hash, q.file_size)).unwrap().expect("the video's row");
        let stored = row.error.clone().unwrap_or_default();
        println!("{{\"status\":{status},\"shown\":{shown:?},\"stored\":{stored:?}}}");
        for bad in ["ydt_", "hunter2", "onerror", "upstream says"] {
            assert!(!shown.contains(bad), "{status}: shown {shown}");
            assert!(!stored.contains(bad), "{status}: stored {stored}");
        }
        assert!(stored.contains("（site-"), "{status}: a fixed code: {stored}");
    }
}
