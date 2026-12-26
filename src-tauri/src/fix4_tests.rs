//! Phase 2A fix 4 (the e33d368 check, owner 2026-11-29): whole starts and
//! plays through the app's own code, with the stand-in mpv
//! (`crate::testkit`). Only what e33d368 already had is used here, so this
//! same file runs on e33d368 too (docs/phase2a-fix4.md §5: there, every test
//! fails).
//!
//! A disk that stops answering is a batch oplock on a play journal's
//! temporary file (`testkit::stuck`): the next `File::create` of it waits
//! inside Windows until the test lets go.

use crate::media_cmds;
use crate::plays;
use crate::state::AppState;
use crate::testkit::{self, alive, children_of, mpv_for, stuck, wait};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::journal::{Entry, Journal, PlayKind, Writer};
use anime_core::media::{self, BtState, NewBtItem};
use anime_core::model::EpisodeEvent;
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::store::{self, NewWork, Sample};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const HASH_A: &str = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";
const HASH_B: &str = "1111111111111111111111111111111111111111";

fn work(db: &Db) -> i64 {
    store::upsert_work(db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap()
}

fn leases(db: &Db) -> i64 {
    db.conn.query_row("SELECT COUNT(*) FROM bt_plays", [], |r| r.get(0)).unwrap()
}

/// A finished episode in the cache (as a play would have left it).
fn cached(st: &AppState, db: &Db, w: i64, ep: u32, hash: &str) -> (i64, PathBuf) {
    let it = media::upsert_bt_item(
        db,
        &st.cache_root,
        &NewBtItem {
            work_id: Some(w),
            episode: Some(ep),
            site: "feed".into(),
            title: format!("[G] テスト - {ep:02}"),
            parsed: serde_json::json!({}),
            source_url: format!("magnet:?xt=urn:btih:{hash}"),
            info_hash: Some(hash.into()),
        },
    )
    .unwrap();
    let dir = PathBuf::from(&it.dir);
    std::fs::create_dir_all(&dir).unwrap();
    let name = format!("ep{ep:02}.mkv");
    std::fs::write(dir.join(&name), vec![1u8; 4096]).unwrap();
    media::set_bt_file(db, it.id, hash, &dir, 0, &name, 4096).unwrap();
    media::set_bt_progress(db, it.id, 4096, 0).unwrap();
    media::set_bt_state(db, it.id, BtState::Complete, None).unwrap();
    (it.id, dir.join(name))
}

/// Play it from the cache, as the 「播放」 button does: its stand-in mpv and play token.
fn play(st: &AppState, db: &Db, item: i64, file: &Path) -> (testkit::FakeMpv, String) {
    {
        let _adm = gate::admit_media(db, Duration::from_secs(1)).unwrap();
        assert_eq!(media_cmds::play_cache_item(st, db, item).unwrap().source(), "cache");
    }
    let token = st.plays.all().iter().find(|a| a.item_id == Some(item)).expect("playing").token.clone();
    (mpv_for(&file.to_string_lossy()), token)
}

fn percent(m: &testkit::FakeMpv, p: f64) {
    m.say(&format!(r#"{{"event":"property-change","name":"percent-pos","data":{p}}}"#));
    m.say(&format!(r#"{{"event":"property-change","name":"time-pos","data":{}}}"#, p * 14.0));
}

fn end_file(m: &testkit::FakeMpv) {
    m.say(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#);
}

/// The play's journal file says this.
fn on_disk(st: &AppState, token: &str, pct: f64, ended: bool) -> bool {
    st.journal().read(token).is_some_and(|e| e.sample.percent == Some(pct) && e.ended == ended)
}

/// The episode `ep` was recorded with `pct` (by the next start, or by the
/// last run once its send was over: whoever came first, once).
fn recorded(db: &Db, w: i64, ep: u32, pct: f32) -> bool {
    store::events(db, w).unwrap().iter().any(|e| e.ep == ep && matches!(e.event, EpisodeEvent::Progress(p) if (p - pct).abs() < 0.01))
}

/// A Trakt write session as a real one holds it: its row and its OS lock
/// (a row without the lock is a session a crash left, ended at once).
pub(crate) fn trakt_send(st: &AppState) -> (Db, std::fs::File) {
    let s = plays::tests::write_session(st);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(s.lock_path()).unwrap();
    lock.lock().unwrap();
    (s, lock)
}

pub(crate) fn end_send(send: (Db, std::fs::File)) {
    plays::tests::end_session(&send.0);
    drop(send);
}

fn journal_entry(token: &str, pct: f64) -> Entry {
    Entry {
        token: token.into(),
        kind: PlayKind::Cache,
        sample: Sample { position: Some(pct * 14.0), duration: Some(1400.0), percent: Some(pct), watched_sec: 0.0 },
        ended: false,
        item: None,
        until_restart: false,
    }
}

// ------------------------------------------------------------------ 1. no rebuild

/// Every file and folder under `dir`: its path, its bytes (`None`: a
/// folder) and when it was last written.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>, SystemTime)> {
    let mut out = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let md = std::fs::symlink_metadata(e.path()).unwrap();
            if md.is_dir() {
                todo.push(e.path());
                out.push((e.path(), None, md.modified().unwrap()));
            } else {
                out.push((e.path(), Some(std::fs::read(e.path()).unwrap()), md.modified().unwrap()));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn with_suffix(p: &Path, s: &str) -> PathBuf {
    PathBuf::from(format!("{}{s}", p.display()))
}

/// The data folder a version-8 test version left when it was last closed
/// by a crash: its database with rows only in the `-wal`, the `-shm`, and
/// the play journal with a play of it. Made in `src` (open there), copied.
fn test_versions_data(src: &Path, data: &Path) {
    std::fs::create_dir_all(src).unwrap();
    let from = src.join("anime-desktop.sqlite3");
    let c = Connection::open(&from).unwrap();
    c.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;").unwrap();
    c.execute_batch(include_str!("../../crates/core/tests/fixtures/test-versions/v8.sql")).unwrap();
    c.pragma_update(None, "user_version", 8).unwrap();
    c.execute_batch("INSERT INTO works(id, name, eps, added_at, updated_at) VALUES (1, 'テスト', 12, 'n', 'n');").unwrap();
    std::fs::create_dir_all(data.join("plays")).unwrap();
    for s in ["", "-wal", "-shm"] {
        std::fs::copy(with_suffix(&from, s), with_suffix(&data.join("anime-desktop.sqlite3"), s)).unwrap();
    }
    std::fs::write(data.join("plays").join("v8play.json"), br#"{"token":"v8play","kind":"cache","position":1200.0,"duration":1400.0,"percent":85.7,"ended":false}"#).unwrap();
    drop(c);
}

const TRAKT: &str = "{\"access_token\":\"trakt-of-the-test-version\"}";
const DEVICE: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";

fn tokens() -> Arc<MemoryStore> {
    let s = Arc::new(MemoryStore::default());
    s.set("trakt-token", TRAKT).unwrap();
    s.set("site_device_token", DEVICE).unwrap();
    s.set("site_device_token@https://yohaneowo.com:443", DEVICE).unwrap();
    s
}

/// What a start did: whether it went on, what is in the data folder after
/// it, and whether the tokens are as they were (for the log).
fn outcome(data: &Path, secrets: &MemoryStore, started: &anyhow::Result<AppState>) -> String {
    let mut names: Vec<String> = std::fs::read_dir(data).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    format!("{{\"started\":{},\"data_folder_after\":{names:?},\"tokens_as_they_were\":{}}}", started.is_ok(), tokens_as_they_were(secrets))
}

fn tokens_as_they_were(s: &MemoryStore) -> bool {
    s.get("trakt-token").unwrap().as_deref() == Some(TRAKT)
        && s.get("site_device_token").unwrap().as_deref() == Some(DEVICE)
        && s.get("site_device_token@https://yohaneowo.com:443").unwrap().as_deref() == Some(DEVICE)
}

/// Fix 4, item 1 (owner 2026-11-29): the new version finds a test
/// version's data folder — its database (rows only in the `-wal`), `-shm`,
/// the play journal — and the Trakt and device tokens. It does not start,
/// and nothing is touched: no file renamed, removed, made or written (bytes
/// and times), no token cleared; the message names the full path to move
/// aside. Starting again does the same.
#[test]
fn fix4_a_test_versions_database_is_left_exactly_as_it_was() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    test_versions_data(&tmp.path().join("src"), &data);
    let secrets = tokens();
    let db = data.join("anime-desktop.sqlite3");
    let before = snapshot(&data);
    assert!(before.iter().any(|(p, ..)| p.ends_with("anime-desktop.sqlite3-wal")) && before.iter().any(|(p, ..)| p.ends_with("anime-desktop.sqlite3-shm")));
    for _ in 0..2 {
        let started = AppState::with(data.clone(), testkit::offline, secrets.clone());
        println!("{}", outcome(&data, &secrets, &started));
        let e = started.err().expect("the start stops");
        let text = format!("{e:#}");
        println!("{{\"message\":{text:?}}}");
        assert!(text.contains(&format!("偵測到開發測試版的資料庫，請先把 {} 移走或改名，再重新開啟", db.display())), "{text}");
        assert!(
            text.contains(&format!("{}-wal", db.display())) && text.contains(&format!("{}-shm", db.display())) && text.contains(&data.join("plays").display().to_string()),
            "{text}"
        );
        assert_eq!(snapshot(&data), before, "the database, its -wal and -shm and the play journal are exactly as they were");
        assert!(tokens_as_they_were(&secrets), "no token was cleared");
    }
    // the test version's database is still whole (its wal's rows are there)
    let c = Connection::open(&db).unwrap();
    let (v, name): (i64, String) = (c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap(), c.query_row("SELECT name FROM works", [], |r| r.get(0)).unwrap());
    assert_eq!((v, name.as_str()), (8, "テスト"));
}

/// Fix 4, item 1: the owner moved the database away but its `-wal` and
/// `-shm` stayed (or a fix 3 start was cut off half way, new High 1). They
/// are never made part of a new database, and nothing is moved: the start
/// stops and says to move them too.
#[test]
fn fix4_a_wal_without_its_database_is_left_where_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    test_versions_data(&tmp.path().join("src"), &data);
    std::fs::rename(data.join("anime-desktop.sqlite3"), tmp.path().join("moved-away.sqlite3")).unwrap();
    let secrets = tokens();
    let before = snapshot(&data);
    let started = AppState::with(data.clone(), testkit::offline, secrets.clone());
    println!("{}", outcome(&data, &secrets, &started));
    let e = started.err().expect("the start stops");
    let text = format!("{e:#}");
    assert!(text.contains(&format!("{}-wal", data.join("anime-desktop.sqlite3").display())), "{text}");
    assert_eq!(snapshot(&data), before, "nothing renamed, removed or made");
    assert!(tokens_as_they_were(&secrets));
}

/// Fix 4, item 1 (new High 2 of the e33d368 check): the database was moved
/// aside but its play journal stayed. A new database would throw those
/// plays away (their tokens are not in it): the start stops, the journal
/// stays.
#[test]
fn fix4_a_play_journal_without_its_database_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    test_versions_data(&tmp.path().join("src"), &data);
    for s in ["", "-wal", "-shm"] {
        std::fs::rename(with_suffix(&data.join("anime-desktop.sqlite3"), s), with_suffix(&tmp.path().join("moved-away.sqlite3"), s)).unwrap();
    }
    let secrets = tokens();
    let before = snapshot(&data);
    for _ in 0..2 {
        let started = AppState::with(data.clone(), testkit::offline, secrets.clone());
        println!("{}", outcome(&data, &secrets, &started));
        let e = started.err().expect("the start stops");
        assert!(format!("{e:#}").contains(&data.join("plays").display().to_string()), "{e:#}");
    }
    assert_eq!(snapshot(&data), before, "the play journal is as it was, nothing made");
    assert!(data.join("plays").join("v8play.json").exists());
    assert!(tokens_as_they_were(&secrets));
}

// ------------------------------------------------------------------ 2. R3-06 / new High 3

/// R3-06 (new High 3), the journal writers alone: play A's file stops
/// answering while its sample is being written. Play B's end reaches the
/// disk at once, and closing the app does not wait on A for longer than
/// it is given.
#[test]
fn fix4_r3_06_one_plays_stuck_file_never_holds_back_another() {
    let tmp = tempfile::tempdir().unwrap();
    let journal = Journal::new(tmp.path().join("plays"));
    let w = Writer::start(journal.clone());
    w.sample(journal_entry("play-a", 30.0));
    wait("A's 30 % is on disk", 5.0, || journal.read("play-a").is_some());
    let disk = stuck(&journal.dir().join("play-a.tmp"));
    w.sample(journal_entry("play-a", 35.0));
    std::thread::sleep(Duration::from_millis(300));
    w.sample(journal_entry("play-b", 40.0));
    let mut end = journal_entry("play-b", 90.0);
    end.ended = true;
    let t = Instant::now();
    let r = w.finish(end.clone(), Duration::from_secs(5));
    let took = t.elapsed();
    println!("{{\"b_end_on_disk_after_s\":{:.3},\"result\":{:?}}}", took.as_secs_f64(), r.as_ref().map_err(|e| e.to_string()));
    assert!(r.is_ok() && took < Duration::from_secs(1), "B's end waited for A's disk: {took:?} {r:?}");
    assert_eq!(journal.read("play-b"), Some(end), "B's final progress is on disk");
    assert_eq!(journal.read("play-a").and_then(|e| e.sample.percent), Some(30.0), "A is still stuck");
    let t = Instant::now();
    w.shutdown(Duration::from_millis(500));
    assert!(t.elapsed() < Duration::from_secs(2), "closing waits for A at most what it is given");
    drop(disk);
}

/// R3-06 (new High 3), the check's own case through the app: cached
/// episodes A (ep 5) and B (ep 6) play. A's file stops answering as A ends
/// (80 %); B has 40 % on disk; a Trakt write session starts; B plays to
/// 90 % and ends. B's end is on disk while A is still stuck; the app is
/// closed during the send. The next start records B with its 90 %.
#[test]
fn fix4_r3_06_a_stuck_play_never_holds_back_another_plays_end() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (ia, fa) = cached(&st, &db, w, 5, HASH_A);
    let (ib, fb) = cached(&st, &db, w, 6, HASH_B);
    let (a, ta) = play(&st, &db, ia, &fa);
    let (b, tb) = play(&st, &db, ib, &fb);
    percent(&a, 30.0);
    percent(&b, 40.0);
    wait("A's 30 % and B's 40 % are on disk", 5.0, || on_disk(&st, &ta, 30.0, false) && on_disk(&st, &tb, 40.0, false));
    // A's disk stops answering; A plays on to 80 % and ends (its end waits for the disk)
    let disk = stuck(&st.journal().dir().join(format!("{ta}.tmp")));
    percent(&a, 80.0);
    end_file(&a);
    std::thread::sleep(Duration::from_millis(500));
    // a Trakt write session runs
    let session = trakt_send(&st);
    // B plays to 90 % and ends
    percent(&b, 90.0);
    std::thread::sleep(Duration::from_millis(100));
    end_file(&b);
    let t = Instant::now();
    let landed = (|| {
        while t.elapsed() < Duration::from_secs(8) {
            if on_disk(&st, &tb, 90.0, true) {
                return Some(t.elapsed());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    })();
    println!("{{\"b_end_on_disk_after_s\":{:?},\"a_on_disk\":{:?}}}", landed.map(|d| d.as_secs_f64()), st.journal().read(&ta).and_then(|e| e.sample.percent));
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        drop(disk);
    });
    // the app is closed during the send (A's disk answers again a little later)
    plays::end_all_at_exit(&st);
    release.join().unwrap();
    assert!(landed.is_some(), "B's final progress waited for A's disk");
    assert!(store::events(&db, w).unwrap().is_empty(), "nothing given to SQLite during the send");
    drop(st);
    end_send(session);
    let next = testkit::app(tmp.path());
    let db = next.db().unwrap();
    wait("B is recorded with its 90 %, A with its 80 %", 10.0, || recorded(&db, w, 6, 90.0) && recorded(&db, w, 5, 80.0));
    assert!(store::watched_episodes(&db, w).unwrap().contains(&6));
    assert_eq!(store::events(&db, w).unwrap().len(), 2, "each once");
}

/// R3-06: the app closes while A's end waits for a stuck disk and B still
/// plays (90 % in memory). Every play is ended at the same time, each
/// waiting for its own file: B's final progress is on disk while A is
/// still stuck.
#[test]
fn fix4_r3_06_closing_the_app_waits_for_each_play_on_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (ia, fa) = cached(&st, &db, w, 5, HASH_A);
    let (ib, fb) = cached(&st, &db, w, 6, HASH_B);
    let (a, ta) = play(&st, &db, ia, &fa);
    let (b, tb) = play(&st, &db, ib, &fb);
    percent(&a, 30.0);
    percent(&b, 40.0);
    wait("A's 30 % and B's 40 % are on disk", 5.0, || on_disk(&st, &ta, 30.0, false) && on_disk(&st, &tb, 40.0, false));
    let disk = stuck(&st.journal().dir().join(format!("{ta}.tmp")));
    percent(&a, 80.0);
    end_file(&a);
    // A's end now waits for its disk (after its player is closed)
    std::thread::sleep(Duration::from_millis(2500));
    let session = trakt_send(&st);
    percent(&b, 90.0);
    std::thread::sleep(Duration::from_millis(200));
    let s = st.clone();
    let exit = std::thread::spawn(move || plays::end_all_at_exit(&s));
    let t = Instant::now();
    let landed = (|| {
        while t.elapsed() < Duration::from_secs(8) {
            if on_disk(&st, &tb, 90.0, true) {
                return Some(t.elapsed());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    })();
    println!("{{\"b_final_on_disk_after_s\":{:?}}}", landed.map(|d| d.as_secs_f64()));
    drop(disk);
    exit.join().unwrap();
    assert!(landed.is_some(), "closing the app waited on A before ending B");
    drop(st);
    end_send(session);
    let next = testkit::app(tmp.path());
    let db = next.db().unwrap();
    wait("B is recorded with its 90 %", 10.0, || recorded(&db, w, 6, 90.0));
}

// ------------------------------------------------------------------ 3. R3-07

/// R3-07: mpv's IPC connection breaks early (the follow thread gets
/// nothing more) while the cache player — `cmd` and the `ping` it started
/// — still runs. The lease on the cached file goes only once no process of
/// the player's job is left.
#[test]
fn fix4_r3_07_ipc_ending_early_never_frees_the_lease_of_a_running_player() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached(&st, &db, w, 5, HASH_A);
    let (mpv, _) = play(&st, &db, item, &file);
    let pid = mpv.player.id();
    wait("the player starts its own program", 5.0, || !children_of(pid).is_empty());
    let tree: Vec<u32> = std::iter::once(pid).chain(children_of(pid)).collect();
    percent(&mpv, 50.0);
    wait("progress before IPC closes", 5.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(50.0 * 14.0));
    let watch = Watch::start(&st, &mpv);
    mpv.hang_up();
    wait("the play has ended", 15.0, || st.plays.all().is_empty());
    let seen = watch.stop();
    let left: Vec<u32> = tree.iter().copied().filter(|p| alive(*p)).collect();
    println!("{{\"lease_gone_while_the_player_ran\":{seen},\"leases\":{},\"alive\":{left:?}}}", leases(&db));
    for p in &left {
        testkit::end_process(*p);
    }
    assert!(!seen, "the lease went while a process of the player still ran");
    assert_eq!(leases(&db), 0, "and went once the player was gone");
    assert!(left.is_empty(), "{left:?}");
}

/// R3-07: the same, with a player that cannot be closed: its lease stays
/// (the file cannot be deleted while the app runs), its progress is kept,
/// and the next start gives the lease back and records the play.
#[test]
fn fix4_r3_07_ipc_ending_early_with_a_player_that_cannot_be_closed_keeps_its_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached(&st, &db, w, 5, HASH_A);
    let (mpv, token) = play(&st, &db, item, &file);
    st.plays.all()[0].unclosable.store(true, Ordering::SeqCst);
    percent(&mpv, 92.0);
    std::thread::sleep(Duration::from_millis(200));
    mpv.hang_up();
    wait("the play has ended", 15.0, || st.plays.all().is_empty());
    println!("{{\"leases\":{},\"journal\":{:?}}}", leases(&db), st.journal().read(&token));
    assert_eq!(leases(&db), 1, "the lease stays while the player may still run");
    assert!(media::delete_cache_item(&db, &st.cache_root, item).is_err(), "nothing deletes the file");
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

/// R3-07: the app closes while a cached episode plays; the follow thread
/// sees mpv's quit first (the close race). Whoever ends the play, the lease
/// goes only after the whole job is gone.
#[test]
fn fix4_r3_07_in_the_close_race_the_lease_goes_after_the_whole_player() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached(&st, &db, w, 5, HASH_A);
    let (mpv, _) = play(&st, &db, item, &file);
    let pid = mpv.player.id();
    wait("the player starts its own program", 5.0, || !children_of(pid).is_empty());
    percent(&mpv, 60.0);
    wait("progress before app exit", 5.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(60.0 * 14.0));
    let watch = Watch::start(&st, &mpv);
    plays::end_all_at_exit(&st);
    let gone_at_exit = mpv.player.gone();
    let seen = watch.stop();
    println!("{{\"lease_gone_while_the_player_ran\":{seen},\"leases\":{}}}", leases(&db));
    let _ = mpv.player.close(Duration::ZERO);
    assert!(!seen, "the lease went while a process of the player still ran");
    assert_eq!(leases(&db), 0);
    assert!(gone_at_exit, "the player job was still running when app exit returned");
}

/// Watches, every millisecond, whether the lease is gone while a process
/// of the player's job still runs.
struct Watch {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<bool>,
}

impl Watch {
    fn start(st: &AppState, mpv: &testkit::FakeMpv) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let (s, player, st) = (stop.clone(), mpv.player.clone(), st.clone());
        let (ready, started) = std::sync::mpsc::sync_channel(0);
        let thread = std::thread::spawn(move || {
            let db = st.db().unwrap();
            // Check the lease first. Once the job is empty it stays empty.
            let released_early = || leases(&db) == 0 && !player.gone();
            let mut seen = released_early();
            ready.send(()).unwrap();
            while !s.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
                seen |= released_early();
            }
            released_early() || seen
        });
        started.recv_timeout(Duration::from_secs(10)).expect("first lease sample");
        Watch { stop, thread }
    }

    fn stop(self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().unwrap()
    }
}

/// R3-07 with the real mpv, by hand (MPV=…\mpv.exe, FFMPEG=…\ffmpeg.exe): a
/// cached episode (a 3-second clip) played to its end. mpv quits by itself
/// at the end of the file; the follow thread confirms the player's job has
/// no process left before the lease goes; the play is recorded.
#[test]
#[ignore = "needs MPV and FFMPEG; run by hand"]
fn fix4_r3_07_a_real_mpv_played_to_the_end() {
    let mpv = std::env::var("MPV").expect("MPV");
    let ff = std::env::var("FFMPEG").expect("FFMPEG");
    let tmp = tempfile::tempdir().unwrap();
    let st = AppState::with(tmp.path().to_path_buf(), testkit::offline, Arc::new(MemoryStore::default())).unwrap();
    // the real mpv, without a window or sound
    st.set_spawner(|req| {
        let mut r = req.clone();
        r.extra_args.extend(["--vo=null".to_string(), "--ao=null".to_string()]);
        anime_core::player::spawn(&r)
    });
    let db = st.db().unwrap();
    db.set_setting(crate::state::S_MPV, &mpv).unwrap();
    let w = work(&db);
    let (item, file) = cached(&st, &db, w, 5, HASH_A);
    let made = std::process::Command::new(ff)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24:duration=3", "-c:v", "libx264", "-preset", "ultrafast", "-f", "matroska"])
        .arg(&file)
        .status()
        .unwrap();
    assert!(made.success());
    let len = std::fs::metadata(&file).unwrap().len();
    media::set_bt_file(&db, item, HASH_A, file.parent().unwrap(), 0, "ep05.mkv", len).unwrap();
    media::set_bt_progress(&db, item, len, 0).unwrap();
    let before = children_of(std::process::id());
    {
        let _adm = gate::admit_media(&db, Duration::from_secs(1)).unwrap();
        assert_eq!(media_cmds::play_cache_item(&st, &db, item).unwrap().source(), "cache");
    }
    // the mpv this play started (a child of this process; nothing else in its job)
    let mpvs: Vec<u32> = children_of(std::process::id()).into_iter().filter(|p| !before.contains(p)).collect();
    assert!(!mpvs.is_empty());
    assert_eq!(leases(&db), 1);
    let t = Instant::now();
    let mut lease_gone_while_running = false;
    while !st.plays.all().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(30), "the play did not end");
        if leases(&db) == 0 && mpvs.iter().any(|p| alive(*p)) {
            lease_gone_while_running = true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    println!(
        "{{\"ended_after_s\":{:.2},\"lease_gone_while_mpv_ran\":{lease_gone_while_running},\"leases\":{},\"watched\":{:?}}}",
        t.elapsed().as_secs_f64(),
        leases(&db),
        store::watched_episodes(&db, w).unwrap()
    );
    assert!(!lease_gone_while_running);
    assert_eq!(leases(&db), 0);
    assert!(mpvs.iter().all(|p| !alive(*p)), "mpv is gone");
    assert!(store::watched_episodes(&db, w).unwrap().contains(&5), "played to the end: watched");
}
