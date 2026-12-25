//! Phase 2A fix 3 (review round 3 of 86c3c1b): whole plays and starts
//! through the app's own code, with the stand-in mpv (`crate::testkit`).
//!
//! A disk that stops answering is a batch oplock on the play journal's
//! temporary file (`testkit::stuck`): the next `File::create` of it waits
//! inside Windows until the test lets go, as a write to a stalled disk does.

use crate::media_cmds;
use crate::plays;
use crate::testkit::{self, alive, children_of, made_up_torrent, mpv_for, stuck, wait};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::media::{self, BtState, NewBtItem};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::sources::rss;
use anime_core::store::{self, NewWork};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn work(db: &Db) -> i64 {
    store::upsert_work(db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap()
}

/// A database a test version left: its schema at `version` (dumped from
/// 86c3c1b's migrations), then `rows` as that version wrote them.
fn test_version_db(path: &Path, version: u32, rows: &str) {
    let schema = match version {
        7 => include_str!("../../crates/core/tests/fixtures/test-versions/v7.sql"),
        8 => include_str!("../../crates/core/tests/fixtures/test-versions/v8.sql"),
        _ => panic!("no schema for version {version}"),
    };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let c = Connection::open(path).unwrap();
    c.execute_batch(schema).unwrap();
    c.pragma_update(None, "user_version", version as i64).unwrap();
    c.execute_batch(rows).unwrap();
}

fn leases(db: &Db) -> i64 {
    db.conn.query_row("SELECT COUNT(*) FROM bt_plays", [], |r| r.get(0)).unwrap()
}

/// A finished episode 5 in the cache (as a play would have left it).
fn cached_episode(st: &crate::state::AppState, db: &Db, w: i64) -> (i64, PathBuf) {
    let hash = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";
    let it = media::upsert_bt_item(
        db,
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
    media::set_bt_file(db, it.id, hash, &dir, 0, "ep05.mkv", 4096).unwrap();
    media::set_bt_progress(db, it.id, 4096, 0).unwrap();
    media::set_bt_state(db, it.id, BtState::Complete, None).unwrap();
    (it.id, dir.join("ep05.mkv"))
}

/// Play it from the cache, as the 「播放」 button does.
fn play_cached(st: &crate::state::AppState, db: &Db, item: i64, file: &Path) -> testkit::FakeMpv {
    {
        let _adm = gate::admit_media(db, Duration::from_secs(1)).unwrap();
        assert_eq!(media_cmds::play_cache_item(st, db, item).unwrap().source(), "cache");
    }
    mpv_for(&file.to_string_lossy())
}

fn percent(m: &testkit::FakeMpv, p: f64) {
    m.say(&format!(r#"{{"event":"property-change","name":"percent-pos","data":{p}}}"#));
    m.say(&format!(r#"{{"event":"property-change","name":"time-pos","data":{}}}"#, p * 14.0));
}

/// The journal file of the one play running (its last sample, or its end).
fn journal_of(st: &crate::state::AppState, token: &str) -> Option<anime_core::journal::Entry> {
    st.journal().read(token)
}

// ------------------------------------------------------------------ the database (R3-01, R3-05, R3-09; fix 4: no rebuild)

/// The start-up refusal of fix 4 (`db::NotThisVersion`), as the owner reads it.
fn refusal(e: &anyhow::Error) -> String {
    e.chain().find_map(|c| c.downcast_ref::<anime_core::db::NotThisVersion>()).map(|n| n.to_string()).unwrap_or_else(|| panic!("not the database refusal: {e:#}"))
}

/// R3-01: a test version still has its database open (its connection: the
/// file is in use). The start stops before anything changes — no upgrade
/// (none exists), no backup, the file as it was — whatever that program's
/// file is called.
#[test]
fn r3_01_a_test_versions_database_in_use_stops_the_start() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("anime-desktop.sqlite3");
    test_version_db(&path, 8, "INSERT INTO works(id, name, eps, added_at, updated_at) VALUES (1, 'テスト', 12, 'n', 'n');");
    let old_app = Connection::open(&path).unwrap();
    old_app.execute_batch("PRAGMA journal_mode = WAL; BEGIN; SELECT * FROM works; ").unwrap();
    let before = std::fs::read(&path).unwrap();
    let e = crate::state::AppState::with(tmp.path().to_path_buf(), testkit::offline, Arc::new(MemoryStore::default())).err().expect("the start stops");
    assert!(refusal(&e).contains(&path.display().to_string()), "{e:#}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "the test version's database is as it was");
    let v: i64 = old_app.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 8, "not upgraded");
    let names: Vec<String> = std::fs::read_dir(tmp.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    assert!(names.iter().all(|n| !n.contains("backup")), "nothing moved or copied: {names:?}");
}

/// R3-05: a test version (version 8) left a local file's play with 86 %
/// saved on its session row. The new version never upgrades it, so it
/// never ends that play with less than it had: the start stops (fix 4: no
/// rebuild), the row and its 86 % stay as the test version left them, and
/// the Trakt and device tokens are where they were.
#[test]
fn r3_05_a_test_versions_play_stays_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let video = tmp.path().join("lib").join("[G] テスト - 04.mkv");
    std::fs::create_dir_all(video.parent().unwrap()).unwrap();
    std::fs::write(&video, vec![0u8; 1000]).unwrap();
    let path = tmp.path().join("anime-desktop.sqlite3");
    let v = video.to_string_lossy().replace('\'', "''");
    test_version_db(
        &path,
        8,
        &format!(
            "INSERT INTO works(id, name, eps, added_at, updated_at) VALUES (1, 'テスト', 12, 'n', 'n');
             INSERT INTO folders(id, path, work_id, added_at) VALUES (1, 'lib', 1, 'n');
             INSERT INTO files(id, folder_id, path, size, episode, seen_at) VALUES (1, 1, '{v}', 1000, 4, 'n');
             INSERT INTO play_sessions(token, file_id, work_id, path, size, mtime, started_at, owner, percent) VALUES ('v8play', 1, 1, '{v}', 1000, 'n', 'n', '', 86.0);"
        ),
    );
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(anime_core::trakt::TOKEN_KEY, "{\"access_token\":\"old\"}").unwrap();
    secrets.set("site_device_token", "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG").unwrap();
    for _ in 0..2 {
        let e = crate::state::AppState::with(tmp.path().to_path_buf(), testkit::offline, secrets.clone()).err().expect("the start stops");
        assert!(refusal(&e).starts_with("偵測到開發測試版的資料庫"), "{e:#}");
    }
    let b = Connection::open(&path).unwrap();
    let (ver, pct): (i64, f64) =
        (b.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap(), b.query_row("SELECT percent FROM play_sessions WHERE token = 'v8play'", [], |r| r.get(0)).unwrap());
    assert_eq!((ver, pct), (8, 86.0), "the play with its 86 %, as the test version left it");
    assert!(secrets.get(anime_core::trakt::TOKEN_KEY).unwrap().is_some());
    assert!(secrets.get("site_device_token").unwrap().is_some());
}

/// R3-09: a version-7 app was playing a batch's item when it was rebound
/// from episode 7 to episode 8 (its token and 90 % saved on the item). The
/// new version records nothing from that: it does not start on that
/// database at all (fix 4), and its rows stay as they were.
#[test]
fn r3_09_a_test_versions_rebound_play_is_never_recorded() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("anime-desktop.sqlite3");
    test_version_db(
        &path,
        7,
        "INSERT INTO works(id, name, eps, added_at, updated_at) VALUES (1, 'テスト', 12, 'n', 'n');
         INSERT INTO bt_items(id, work_id, episode, site, title, source_url, dir, state, position_sec, duration_sec, percent, play_token, added_at, updated_at)
             VALUES (1, 1, 8, 'feed', '[G] テスト [01-12]', 'magnet:?xt=urn:btih:x', 'C:/c/x', 'running', 1260.0, 1400.0, 90.0, 'v7token', 'n', '2026-11-27T10:00:00Z');",
    );
    let e = crate::state::AppState::with(tmp.path().to_path_buf(), testkit::offline, Arc::new(MemoryStore::default())).err().expect("the start stops");
    let _ = refusal(&e);
    let c = Connection::open(&path).unwrap();
    let events: i64 = c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap();
    assert_eq!(events, 0, "nothing recorded to episode 8 (or any)");
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 7);
}

/// A first start with nothing there: a new database, this version's schema (2 since phase 3a).
#[test]
fn a_first_start_makes_a_database() {
    let tmp = tempfile::tempdir().unwrap();
    let st = crate::state::AppState::with(tmp.path().to_path_buf(), testkit::offline, Arc::new(MemoryStore::default())).unwrap();
    let db = st.db().unwrap();
    assert_eq!(db.schema_version().unwrap(), anime_core::db::SCHEMA_VERSION);
}

// ------------------------------------------------------------------ R3-02

/// R3-02: the disk stops answering while an episode streams over BT (the
/// play journal's next write waits), and then mpv reports the end. The
/// thread that reads mpv's IPC never waits for the disk: the torrent leaves
/// the BT session at once; the final progress is written once the disk
/// answers, and the play is recorded with it.
#[test]
fn r3_02_a_stuck_disk_never_holds_back_the_end_of_an_episode() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let bytes = made_up_torrent(&tmp.path().join("src"), "[G] テスト - 03 [1080p].mkv", &[("", 300 * 1024)]);
    media::set_flag(&db, media::S_BT_ENABLED, true).unwrap();
    let hash = librqbit::torrent_from_bytes(&bytes).unwrap().info_hash.as_string();
    media::save_torrent(&st.cache_root, &hash, &bytes).unwrap();
    let rel = rss::Release {
        site: "feed".into(),
        title: "[G] テスト - 03 [1080p]".into(),
        torrent: format!("magnet:?xt=urn:btih:{hash}"),
        info_hash: Some(hash.clone()),
        size: None,
        published: None,
        page: None,
    };
    let started = {
        let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
        media_cmds::play_release(&st, &db, w, 3, &rel).unwrap()
    };
    let engine = st.bt.running().unwrap();
    let url = engine.stream_url(engine.running()[0], 0).unwrap();
    let mpv = mpv_for(&url);
    let token = st.plays.all()[0].token.clone();
    // the disk stops answering before mpv reports anything
    let disk = stuck(&st.journal().dir().join(format!("{token}.tmp")));
    mpv.say(&format!(r#"{{"event":"property-change","name":"path","data":"{url}"}}"#));
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":1200.0}"#);
    mpv.say(r#"{"event":"property-change","name":"percent-pos","data":85.7}"#);
    std::thread::sleep(Duration::from_millis(300));
    mpv.say(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#);
    let ended_at = Instant::now();
    let stopped = (|| {
        while ended_at.elapsed() < Duration::from_secs(3) {
            if engine.running().is_empty() {
                return Some(ended_at.elapsed());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    })();
    println!("{{\"stopped_seeding_after_s\":{:?}}}", stopped.map(|d| d.as_secs_f64()));
    let stopped = stopped.expect("the torrent left the session while the disk was stuck");
    assert!(stopped < Duration::from_secs(1), "{stopped:?}");
    assert!(store::events(&db, w).unwrap().is_empty(), "the disk still holds the final progress back");
    drop(disk);
    wait("the play is recorded", 15.0, || store::events(&db, w).map(|e| e.len()).unwrap_or(0) == 1);
    assert!(store::watched_episodes(&db, w).unwrap().contains(&3));
    assert_eq!(media::bt_item(&db, started.item_id()).unwrap().position_sec, Some(1200.0), "with the final progress");
    let _ = mpv.player.close(Duration::ZERO);
}

// ------------------------------------------------------------------ R3-06

/// R3-06: a cached episode's end is on its way to disk (the disk is slow)
/// when a Trakt send finishes and the app gives what waited in the journal
/// to SQLite. The journal still holds the play's last sample (40 %), not its
/// end: that sample must not end the play. The end (90 %) is recorded, once.
#[test]
fn r3_06_an_older_sample_never_ends_a_play() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached_episode(&st, &db, w);
    let mpv = play_cached(&st, &db, item, &file);
    let token = st.plays.all()[0].token.clone();
    percent(&mpv, 40.0);
    wait("the 40 % sample is on disk", 5.0, || journal_of(&st, &token).is_some_and(|e| e.sample.percent == Some(40.0)));
    let disk = stuck(&st.journal().dir().join(format!("{token}.tmp")));
    percent(&mpv, 90.0);
    mpv.say(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#);
    std::thread::sleep(Duration::from_millis(500));
    // a send just finished: what waited in the journal goes to SQLite
    plays::apply_pending(&st);
    assert!(store::events(&db, w).unwrap().is_empty(), "the 40 % sample did not end the play");
    drop(disk);
    wait("the play is recorded", 10.0, || st.plays.all().is_empty() && !store::events(&db, w).unwrap().is_empty());
    plays::apply_pending(&st);
    assert_eq!(store::events(&db, w).unwrap().len(), 1, "once");
    assert!(store::watched_episodes(&db, w).unwrap().contains(&5), "with its 90 %");
    let _ = mpv.player.close(Duration::ZERO);
}

/// R3-06: the app closes while the end of a play is on its way to a slow
/// disk (mpv answered the app's quit with its last report, 90 %). The app
/// goes only once that final progress is on disk and recorded.
#[test]
fn r3_06_closing_the_app_waits_for_the_final_progress() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached_episode(&st, &db, w);
    let mpv = play_cached(&st, &db, item, &file);
    let token = st.plays.all()[0].token.clone();
    percent(&mpv, 40.0);
    wait("the 40 % sample is on disk", 5.0, || journal_of(&st, &token).is_some_and(|e| e.sample.percent == Some(40.0)));
    let disk = stuck(&st.journal().dir().join(format!("{token}.tmp")));
    percent(&mpv, 90.0);
    std::thread::sleep(Duration::from_millis(200));
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2500));
        drop(disk);
    });
    let t = Instant::now();
    plays::end_all_at_exit(&st);
    let took = t.elapsed();
    let on_disk = journal_of(&st, &token);
    let events = store::events(&db, w).unwrap().len();
    println!("{{\"exit_took_s\":{:.2},\"events\":{events},\"journal\":{on_disk:?}}}", took.as_secs_f64());
    assert!(events == 1 || on_disk.as_ref().is_some_and(|e| e.ended && e.sample.percent == Some(90.0)), "the final progress is on disk when the app goes");
    assert!(store::watched_episodes(&db, w).unwrap().contains(&5), "and recorded");
    release.join().unwrap();
}

// ------------------------------------------------------------------ R3-07

/// The helper process of the next test: an app in the folder named in the
/// environment plays a cached episode, says which player it started, and
/// waits (until the test kills it, like a crash).
#[test]
#[ignore = "a helper started by r3_07_a_crash_takes_the_cache_player_along"]
fn r3_07_helper_plays_from_the_cache() {
    let Ok(dir) = std::env::var("ANIME_DESKTOP_TEST_DIR") else { return };
    let st = testkit::app(Path::new(&dir));
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached_episode(&st, &db, w);
    let mpv = play_cached(&st, &db, item, &file);
    println!("PLAYER {}", mpv.player.id());
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
}

/// R3-07: the app dies (killed: no exit handler runs) while a cached
/// episode plays. Its player — the program the app started and what that
/// started, here `cmd` and its `ping` — ends with it, so the next start can
/// remove the cache without a player still reading it.
#[test]
fn r3_07_a_crash_takes_the_cache_player_along() {
    use std::io::BufRead;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fix3_tests::r3_07_helper_plays_from_the_cache", "--ignored", "--nocapture", "--test-threads=1"])
        .env("ANIME_DESKTOP_TEST_DIR", tmp.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(app.stdout.take().unwrap());
    let mut line = String::new();
    let player = loop {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0, "the helper did not start");
        // (libtest may print the test's name on the same line)
        if let Some(p) = line.split("PLAYER ").nth(1) {
            break p.trim().parse::<u32>().unwrap();
        }
    };
    wait("the player starts its own program", 5.0, || !children_of(player).is_empty());
    let tree: Vec<u32> = std::iter::once(player).chain(children_of(player)).collect();
    assert!(tree.iter().all(|p| alive(*p)));
    // the app dies
    app.kill().unwrap();
    let _ = app.wait();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) && tree.iter().any(|p| alive(*p)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left: Vec<u32> = tree.iter().copied().filter(|p| alive(*p)).collect();
    println!("{{\"player_tree\":{tree:?},\"alive_after_the_crash\":{left:?}}}");
    for p in &left {
        testkit::end_process(*p); // ours: started by this test's helper
    }
    assert!(left.is_empty(), "the player outlived the app: {left:?}");
    // the next start: nothing plays, the cache can go
    let next = testkit::app(tmp.path());
    let db = next.db().unwrap();
    assert_eq!(leases(&db), 0);
    let item = media::bt_items(&db).unwrap()[0].id;
    media::delete_cache_item(&db, &next.cache_root, item).unwrap();
}

/// R3-07 / H07: the app closes while a cached episode plays. The whole
/// player — the program the app started and what that started — is gone
/// before the lease on the file goes.
#[test]
fn r3_07_closing_the_app_ends_the_whole_player_before_its_lease_goes() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached_episode(&st, &db, w);
    let mpv = play_cached(&st, &db, item, &file);
    let pid = mpv.player.id();
    wait("the player starts its own program", 5.0, || !children_of(pid).is_empty());
    let tree: Vec<u32> = std::iter::once(pid).chain(children_of(pid)).collect();
    assert_eq!(leases(&db), 1);
    plays::end_all_at_exit(&st);
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(2) && tree.iter().any(|p| alive(*p)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left: Vec<u32> = tree.iter().copied().filter(|p| alive(*p)).collect();
    println!("{{\"player_tree\":{tree:?},\"alive_after_closing\":{left:?},\"leases\":{}}}", leases(&db));
    for p in &left {
        testkit::end_process(*p);
    }
    assert!(left.is_empty(), "a program of the player still runs: {left:?}");
    assert_eq!(leases(&db), 0, "and then the lease went");
}

/// R3-07: when the app closes and a cached episode's player cannot be
/// closed, the lease on its file stays (nothing can delete the file while
/// the app runs); its progress is kept and recorded at the next start, when
/// the player is gone with the app (its job object).
#[test]
fn r3_07_a_player_that_cannot_be_closed_keeps_its_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached_episode(&st, &db, w);
    let mpv = play_cached(&st, &db, item, &file);
    st.plays.all()[0].unclosable.store(true, Ordering::SeqCst);
    percent(&mpv, 92.0);
    std::thread::sleep(Duration::from_millis(200));
    plays::end_all_at_exit(&st);
    assert_eq!(leases(&db), 1, "the lease stays while the player may still run");
    assert!(media::delete_cache_item(&db, &st.cache_root, item).is_err(), "nothing deletes the file");
    assert!(store::events(&db, w).unwrap().is_empty());
    assert!(st.journal().all().iter().any(|e| e.ended && e.until_restart && e.sample.percent == Some(92.0)), "its end is kept");
    plays::apply_pending(&st);
    assert_eq!(leases(&db), 1, "not given back while the app runs");
    let _ = mpv.player.close(Duration::ZERO); // the app's process ending does this (its job object)
    drop(st);
    let next = testkit::app(tmp.path());
    let db = next.db().unwrap();
    assert_eq!(leases(&db), 0, "the next start gives it back");
    assert!(store::watched_episodes(&db, w).unwrap().contains(&5), "and records the play");
}

// ------------------------------------------------------------------ R3-08

/// R3-08: danmaku turned on (or a candidate picked) while mpv is still
/// opening the file: they load in the background once mpv is ready. If a
/// Trakt write session started meanwhile, nothing reaches mpv until it is
/// over; then they load.
#[test]
fn r3_08_background_danmaku_wait_for_the_send_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    media::set_flag(&db, media::S_DANMAKU_ENABLED, true).unwrap();
    let (item, file) = cached_episode(&st, &db, w);
    let mpv = play_cached(&st, &db, item, &file);
    let id = st.now.lock().unwrap().as_ref().unwrap().id;
    let ass = st.danmaku_dir().join("k.ass");
    std::fs::create_dir_all(ass.parent().unwrap()).unwrap();
    std::fs::write(&ass, "[Script Info]\n").unwrap();
    st.with_now(id, |n| {
        n.ass = Some(ass.clone());
        n.enabled = true;
        n.danmaku_loaded = false;
    });
    // what a switch turned on or a candidate picked does
    let s = st.clone();
    let loader = std::thread::spawn(move || media_cmds::load_if_on(&s, id));
    std::thread::sleep(Duration::from_millis(400));
    // a write session starts (its row and its lock, as a real one holds them)
    let session = plays::tests::write_session(&st);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(db.lock_path()).unwrap();
    lock.lock().unwrap();
    // now mpv has opened the file
    mpv.loaded.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(2));
    let during = mpv.sent("sub-add").len() + mpv.sent("secondary-sid").len();
    let ended = Instant::now();
    plays::tests::end_session(&session);
    drop(lock);
    wait("the danmaku load after the send", 10.0, || !mpv.sent("sub-add").is_empty());
    loader.join().unwrap();
    println!("{{\"commands_during_the_send\":{during},\"sub_add_after_s\":{:.2}}}", mpv.sent("sub-add")[0].duration_since(ended).as_secs_f64());
    assert_eq!(during, 0, "nothing reached mpv while Trakt was written to");
    assert!(mpv.sent("sub-add")[0] >= ended);
    let _ = mpv.player.close(Duration::ZERO);
}
