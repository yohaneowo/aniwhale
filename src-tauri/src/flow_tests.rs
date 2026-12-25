//! Whole plays through the app's own code (phase 2A fix 2): the command
//! bodies' functions, the real BT engine (offline), the play journal and
//! SQLite, with a stand-in for mpv (`crate::testkit`).

use crate::media_cmds;
use crate::plays;
use crate::testkit::{self, made_up_torrent, mpv_for};
use anime_core::gate;
use anime_core::media::{self, BtState, NewBtItem};
use anime_core::sources::rss;
use anime_core::store::{self, NewWork};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn work(db: &anime_core::db::Db) -> i64 {
    store::upsert_work(db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap()
}

fn wait(what: &str, secs: f64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed().as_secs_f64() < secs, "{what}: not within {secs} s");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A torrent kept in the cache (so no network is needed to read it) and a
/// release on a feed for it.
fn release_of(cache: &Path, bytes: &[u8], title: &str) -> rss::Release {
    let hash = {
        let t = librqbit::torrent_from_bytes(bytes).unwrap();
        t.info_hash.as_string()
    };
    media::save_torrent(cache, &hash, bytes).unwrap();
    rss::Release { site: "feed".into(), title: title.into(), torrent: format!("magnet:?xt=urn:btih:{hash}"), info_hash: Some(hash), size: None, published: None, page: None }
}

/// H02 (fix 2): another connection holds SQLite's write lock while the
/// episode ends in mpv. The torrent leaves the BT session at once — nothing
/// on the way waits for the database (what mpv reports goes to the play
/// journal) — and the play is recorded once the lock is free.
#[test]
fn h02_seeding_stops_before_anything_waits_for_the_database() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let bytes = made_up_torrent(&tmp.path().join("src"), "[G] テスト - 03 [1080p].mkv", &[("", 300 * 1024)]);
    media::set_flag(&db, media::S_BT_ENABLED, true).unwrap();
    let rel = release_of(&st.cache_root, &bytes, "[G] テスト - 03 [1080p]");
    let started = {
        let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
        media_cmds::play_release(&st, &db, w, 3, &rel).unwrap()
    };
    assert_eq!(started.source(), "bt");
    let engine = st.bt.running().unwrap();
    assert_eq!(engine.running().len(), 1, "the torrent is in the session");
    let item = media::bt_item(&db, started.item_id()).unwrap();
    let url = engine.stream_url(engine.running()[0], 0).unwrap();
    let mpv = mpv_for(&url);
    mpv.say(&format!(r#"{{"event":"property-change","name":"path","data":"{url}"}}"#));
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":1200.0}"#);
    mpv.say(r#"{"event":"property-change","name":"percent-pos","data":85.7}"#);
    std::thread::sleep(Duration::from_millis(300));
    // another connection takes the write lock and keeps it for 3 s
    let path = st.db_path.clone();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let other = anime_core::db::Db::open(&path).unwrap();
        other.conn.execute_batch("BEGIN IMMEDIATE; UPDATE settings SET value = value;").unwrap();
        locked_tx.send(Instant::now()).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        other.conn.execute_batch("COMMIT").unwrap();
    });
    let locked_at = locked_rx.recv().unwrap();
    mpv.say(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#);
    let ended_at = Instant::now();
    wait("the torrent leaves the session", 1.5, || engine.running().is_empty());
    let took = ended_at.elapsed();
    let lock_held = locked_at.elapsed() < Duration::from_secs(3);
    println!("{{\"stopped_seeding_after_s\":{:.3},\"lock_still_held\":{lock_held}}}", took.as_secs_f64());
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert!(lock_held, "the torrent left while the database was still locked");
    holder.join().unwrap();
    wait("the play is recorded", 10.0, || store::events(&db, w).map(|e| e.len()).unwrap_or(0) == 1);
    assert!(store::watched_episodes(&db, w).unwrap().contains(&3));
    assert_eq!(media::bt_item(&db, item.id).unwrap().position_sec, Some(1200.0), "the resume point too");
    let _ = mpv.player.close(Duration::ZERO);
}

/// H07 (fix 2): a cached episode is playing when the app closes. Its player
/// is closed before its lease on the file goes, so nothing can delete the
/// file under a running player; the next start can delete it.
#[test]
fn h07_closing_the_app_closes_a_cache_player_before_its_lease_goes() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let hash = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";
    let it = media::upsert_bt_item(
        &db,
        &st.cache_root,
        &NewBtItem {
            work_id: Some(w),
            episode: Some(5),
            site: "feed".into(),
            title: "[G] テスト - 05".into(),
            parsed: serde_json::json!({}),
            source_url: format!("magnet:?xt=urn:btih:{hash}"),
            info_hash: Some(hash.into()),
        },
    )
    .unwrap();
    let dir = PathBuf::from(&it.dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ep05.mkv"), vec![1u8; 4096]).unwrap();
    media::set_bt_file(&db, it.id, hash, &dir, 0, "ep05.mkv", 4096).unwrap();
    media::set_bt_progress(&db, it.id, 4096, 0).unwrap();
    media::set_bt_state(&db, it.id, BtState::Complete, None).unwrap();
    {
        let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
        let s = media_cmds::play_cache_item(&st, &db, it.id).unwrap();
        assert_eq!(s.source(), "cache");
    }
    let mpv = mpv_for(&dir.join("ep05.mkv").to_string_lossy());
    let leases = |db: &anime_core::db::Db| db.conn.query_row("SELECT COUNT(*) FROM bt_plays", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(leases(&db), 1);
    assert!(media::delete_cache_item(&db, &st.cache_root, it.id).is_err(), "not while it plays");
    plays::end_all_at_exit(&st);
    let gone = mpv.player.exited();
    println!("{{\"player_gone\":{gone},\"leases_left\":{},\"quit_asked\":{}}}", leases(&db), mpv.quits.load(std::sync::atomic::Ordering::SeqCst));
    assert!(gone, "the cache player is closed with the app");
    assert_eq!(leases(&db), 0, "and only then is the lease gone");
    drop(st);
    let next = testkit::app(tmp.path());
    let db = next.db().unwrap();
    media::delete_cache_item(&db, &next.cache_root, it.id).unwrap();
    assert!(!dir.exists());
}

/// H11 (fix 2): episode 7 of a batch is in the cache, finished. The same
/// link is picked for episode 8, but its only video is episode 7: refused,
/// and nothing was rebound — episode 7's item is still episode 7, and
/// playing it from the cache records episode 7.
#[test]
fn h11_a_failed_pick_rebinds_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    media::set_flag(&db, media::S_BT_ENABLED, true).unwrap();
    let bytes = made_up_torrent(&tmp.path().join("src"), "Show", &[("[G] Show - 07 [1080p].mkv", 200 * 1024), ("readme.txt", 100)]);
    let rel = release_of(&st.cache_root, &bytes, "[G] Show [01-12][1080p]");
    // episode 7, finished in the cache (as a play would have left it)
    let hash = rel.info_hash.clone().unwrap();
    let it = media::upsert_bt_item(
        &db,
        &st.cache_root,
        &NewBtItem {
            work_id: Some(w),
            episode: Some(7),
            site: "feed".into(),
            title: rel.title.clone(),
            parsed: serde_json::json!({}),
            source_url: rel.torrent.clone(),
            info_hash: Some(hash.clone()),
        },
    )
    .unwrap();
    let dir = PathBuf::from(&it.dir);
    let meta_file = {
        let e = st.bt.admit(|| Ok(true)).unwrap();
        let m = e.engine().inspect(&anime_bt::Source::Torrent(bytes.clone()), &[], Duration::from_secs(10)).unwrap();
        m.files.iter().find(|f| f.path.ends_with("[G] Show - 07 [1080p].mkv")).unwrap_or_else(|| panic!("{:?}", m.files)).clone()
    };
    let name = meta_file.path.as_str();
    std::fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
    std::fs::copy(tmp.path().join("src").join("Show").join("[G] Show - 07 [1080p].mkv"), dir.join(name)).unwrap();
    media::set_bt_file(&db, it.id, &hash, &dir, meta_file.index, name, meta_file.len).unwrap();
    media::set_bt_progress(&db, it.id, meta_file.len, 0).unwrap();
    media::set_bt_state(&db, it.id, BtState::Complete, None).unwrap();
    let before = media::bt_item(&db, it.id).unwrap();
    // the same link for episode 8
    let e = {
        let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
        media_cmds::play_release(&st, &db, w, 8, &rel).err().expect("refused")
    };
    assert!(format!("{e:#}").contains("第 7 集"), "{e:#}");
    assert_eq!(media::bt_item(&db, it.id).unwrap(), before, "episode 7's item is untouched");
    assert_eq!(media::bt_items(&db).unwrap().len(), 1, "no item for episode 8 either");
    // played again from the cache: it is episode 7
    {
        let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
        assert_eq!(media_cmds::play_cache_item(&st, &db, it.id).unwrap().source(), "cache");
    }
    let mpv = mpv_for(&dir.join(name).to_string_lossy());
    mpv.say(r#"{"event":"property-change","name":"percent-pos","data":96.0}"#);
    mpv.say(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#);
    wait("the play is recorded", 10.0, || store::events(&db, w).map(|e| e.len()).unwrap_or(0) == 1);
    let watched = store::watched_episodes(&db, w).unwrap();
    assert!(watched.contains(&7) && !watched.contains(&8), "{watched:?}");
    let _ = mpv.player.close(Duration::ZERO);
    // the play is recorded before it has left the list; until then a new
    // play of it is refused as still ending (fix 5), so wait for that
    wait("the play has ended", 10.0, || st.plays.all().is_empty());
    // and a stored file that names another episode is never played as this one
    db.conn.execute("UPDATE bt_items SET episode = 8 WHERE id = ?1", [it.id]).unwrap();
    let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
    let e = media_cmds::play_cache_item(&st, &db, it.id).err().expect("refused");
    assert!(format!("{e:#}").contains("第 7 集，不是第 8 集"), "{e:#}");
}

/// R2-M05 (fix 2): a download that finished while it was streaming stays
/// finished when the owner switches BT off: its stats are read before the
/// torrent leaves the session, and the cache plays it without BT.
#[test]
fn r2m05_switching_bt_off_keeps_a_finished_download_finished() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    media::set_flag(&db, media::S_BT_ENABLED, true).unwrap();
    let bytes = made_up_torrent(&tmp.path().join("src"), "[G] テスト - 02 [1080p].mkv", &[("", 256 * 1024)]);
    let rel = release_of(&st.cache_root, &bytes, "[G] テスト - 02 [1080p]");
    // the whole file is already in the item's folder (as a finished download)
    let hash = rel.info_hash.clone().unwrap();
    let dir = media::item_dir(&st.cache_root, Some(&hash));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(tmp.path().join("src").join("[G] テスト - 02 [1080p].mkv"), dir.join("[G] テスト - 02 [1080p].mkv")).unwrap();
    let s = {
        let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
        media_cmds::play_release(&st, &db, w, 2, &rel).unwrap()
    };
    let engine = st.bt.running().unwrap();
    let tid = engine.running()[0];
    wait("the engine checked the file", 20.0, || engine.stats(tid).is_some_and(|x| x.finished));
    // what `set_media_flag("bt_enabled", false)` does
    st.bt.switch(false, || media::set_flag(&db, media::S_BT_ENABLED, false), || plays::stop_bt_seeding(&st)).unwrap();
    plays::end_bt_plays(&st);
    wait("the play ended", 10.0, || st.plays.all().is_empty());
    let item = media::bt_item(&db, s.item_id()).unwrap();
    assert_eq!(item.state, BtState::Complete, "{item:?}");
    assert!(media_cmds::finished_file(&st.cache_root, &item).is_some(), "plays from the cache without BT");
}
