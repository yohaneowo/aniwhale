//! Two danmaku bugs (owner 2026-11-29), through the app's own code with the
//! stand-in mpv (`crate::testkit`) and a stand-in for the website's danmaku
//! proxy on this machine (plain http to 127.0.0.1 with a test token, as the
//! app allows for a local test server). Nothing leaves the machine.
//!
//! 1. A cached episode's danmaku: its play wrote the key only for the file's
//!    path (`media_keys`), never to the item (`bt_items.media_key`), which is
//!    all the work page and the shelf read: a cached episode showed 「還沒匹配」
//!    forever. Now the play writes it to the item, and an item played before
//!    (key still NULL) is found through its finished file's path.
//! 2. 設定 → 彈幕: the token was bound to the base saved before, not the one
//!    typed next to it. Now one 儲存 saves both, the token for that base.

use crate::danmaku_recheck_tests::{local_episode, looked_up};
use crate::flow_tests::release_of;
use crate::media_cmds;
use crate::plays;
use crate::state::AppState;
use crate::testkit::{self, wait, work, HASH_A};
use anime_core::danmaku::{site, DanmakuSource};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::media::{self, DanmakuState};
use anime_core::sources::rss;
use anime_core::store::{self, NewWork};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

/// What the stand-in proxy was asked: each request's first line and JSON body.
type Asked = Arc<Mutex<Vec<(String, serde_json::Value)>>>;
use std::time::Duration;

const TEST_TOKEN: &str = "ydtest_0123456789abcdef";
const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
const DEV: &str = "https://dev.example.test";

/// A finished episode in the cache (as a play would have left it), its key
/// not yet on the item.
fn cached(st: &AppState, db: &Db, w: i64, ep: u32) -> (i64, PathBuf) {
    let (id, path) = testkit::cached_with_data(st, db, w, ep, HASH_A, &[3; 8192]);
    assert!(media::bt_item(db, id).unwrap().media_key.is_none());
    (id, path)
}

/// Both danmaku fixtures serve one comment, with a configurable match.
#[must_use = "keep the proxy alive until the app finishes its requests"]
pub(crate) struct Proxy {
    requests: Asked,
    found: Arc<AtomicBool>,
    stop: mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Proxy {
    pub(crate) fn asked(&self) -> usize {
        matches_asked(&self.requests).len()
    }

    pub(crate) fn last(&self) -> serde_json::Value {
        matches_asked(&self.requests).pop().unwrap()
    }

    pub(crate) fn finds(&self, yes: bool) {
        self.found.store(yes, Ordering::SeqCst);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        let result = self.worker.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

fn serve(s: std::net::TcpStream, requests: &Asked, found: &AtomicBool, episode_id: &str) -> std::io::Result<()> {
    s.set_nonblocking(false)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut r = BufReader::new(s.take(64 * 1024));
    let mut first = String::new();
    r.read_line(&mut first)?;
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 {
            return Ok(());
        }
        if h.trim().is_empty() {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap();
        }
    }
    assert!(len <= 64 * 1024);
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    requests.lock().unwrap().push((first.trim().to_string(), serde_json::from_slice(&body).unwrap_or_default()));
    let answer = if first.starts_with("POST /api/danmaku/match") {
        if found.load(Ordering::SeqCst) {
            serde_json::json!({"provider": "dandanplay", "isMatched": true, "matches": [{"episodeId": episode_id, "animeTitle": "テスト", "episodeTitle": "テスト", "shift": 0}]})
        } else {
            serde_json::json!({"provider": "dandanplay", "isMatched": false, "matches": []})
        }
    } else if first.starts_with(&format!("GET /api/danmaku/comment/{episode_id}")) {
        serde_json::json!({"comments": [{"id": 1, "time": 1.5, "mode": "scroll", "color": 16777215, "text": "hi"}]})
    } else {
        serde_json::json!({"error": "notFound"})
    };
    let b = answer.to_string();
    let status = if answer.get("error").is_some() { "404 Not Found" } else { "200 OK" };
    let mut s = r.into_inner().into_inner();
    write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())
}

pub(crate) fn start_proxy(st: &AppState, db: &Db, episode_id: &'static str, matched: bool) -> Proxy {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    db.set_setting(site::S_SITE_BASE, &base).unwrap();
    site::store_token(st.secrets.as_ref(), &base, TEST_TOKEN).unwrap();
    let requests = Asked::default();
    let found = Arc::new(AtomicBool::new(matched));
    let (log, matches) = (requests.clone(), found.clone());
    let (stop, shutdown) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        while shutdown.try_recv().is_err() {
            match listener.accept() {
                Ok((s, _)) => {
                    let _ = serve(s, &log, &matches, episode_id);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if shutdown.recv_timeout(Duration::from_millis(10)).is_ok() {
                        break;
                    }
                }
                Err(e) => panic!("danmaku proxy accept failed: {e}"),
            }
        }
    });
    Proxy { requests, found, stop, worker: Some(worker) }
}

pub(crate) fn use_proxy(st: &AppState, db: &Db) -> Proxy {
    start_proxy(st, db, "123450005", true)
}

/// Without an embedded host, app exit leaves local players running.
pub(crate) struct LocalPlayer(pub testkit::FakeMpv);

impl Drop for LocalPlayer {
    fn drop(&mut self) {
        self.0.hang_up();
        let closed = self.0.player.close(Duration::ZERO);
        if !std::thread::panicking() {
            assert!(closed, "the local stand-in was still running");
        }
    }
}

fn episode_danmaku(st: &AppState, db: &Db, w: i64, ep: u32) -> serde_json::Value {
    let m = serde_json::to_value(media_cmds::work_media_of(st, db, w).unwrap()).unwrap();
    m["episodes"][ep.to_string()]["danmaku"].clone()
}

fn shelf_danmaku(st: &AppState, db: &Db, w: i64) -> u64 {
    let m = serde_json::to_value(media_cmds::shelf_media_of(st, db).unwrap()).unwrap();
    m[w.to_string()]["danmaku"].as_u64().unwrap_or(0)
}

// ------------------------------------------------------------------ 1. a cached episode's danmaku

/// Bug 1: a cached episode plays, its danmaku are matched; the key is now
/// the item's (`bt_items.media_key`), so the work page shows 「已匹配」 for
/// that episode (with the key 選擇候選 needs) and the shelf counts it.
#[test]
fn bug1_a_cached_play_writes_its_danmaku_key_to_the_item() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached(&st, &db, w, 5);
    let proxy = use_proxy(&st, &db);
    {
        let _adm = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        assert_eq!(media_cmds::play_cache_item(&st, &db, item).unwrap().source(), "cache");
    }
    let now = looked_up(&st);
    assert_eq!(now.danmaku, "matched", "{:?}", now.danmaku_note);
    assert!(proxy.requests.lock().unwrap().len() >= 2, "match and comments asked");
    let key = now.media_key.clone().unwrap();
    assert_eq!(media::cached_media_key(&db, &file.to_string_lossy()).unwrap().as_deref(), Some(key.as_str()), "the file's key");
    let on_item = media::bt_item(&db, item).unwrap().media_key;
    println!("{{\"now\":{key:?},\"item\":{on_item:?}}}");
    assert_eq!(on_item.as_deref(), Some(key.as_str()), "the cached item has no danmaku key: the work page cannot show its danmaku");
    // what the work page and the shelf show
    let d = episode_danmaku(&st, &db, w, 5);
    assert_eq!(d["state"], "matched", "{d}");
    assert_eq!(d["media_key"], key.as_str(), "the key 選擇候選 sends");
    assert_eq!(shelf_danmaku(&st, &db, w), 1);
    plays::end_all_at_exit(&st);
}

/// Bug 1, what was played before: an item whose key was never written
/// (NULL), whose finished file's key is kept (`media_keys`) with matched
/// danmaku, shows them on the work page and the shelf; one that waits for
/// the owner's choice (待確認) gives the key 選擇候選 needs. Changing nothing.
#[test]
fn bug1_a_cached_episode_played_before_shows_its_danmaku() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (i5, f5) = cached(&st, &db, w, 5);
    let (i6, f6) = cached(&st, &db, w, 6);
    std::fs::write(&f6, vec![4u8; 8192]).unwrap();
    let (k5, k6) = (media::media_key("aa".repeat(16).as_str(), 8192), media::media_key("bb".repeat(16).as_str(), 8192));
    media::save_media_key(&db, &f5.to_string_lossy(), &k5).unwrap();
    media::save_media_key(&db, &f6.to_string_lossy(), &k6).unwrap();
    media::save_danmaku_match(&db, &k5, "ep05", "site:dandanplay", DanmakuState::Matched, Some(("123450005", "テスト", "第5話", 0.0)), &serde_json::json!([]), None).unwrap();
    let cands = serde_json::json!([{"episode_id": "1", "anime_title": "A", "episode_title": "第6話", "shift": 0.0}, {"episode_id": "2", "anime_title": "B", "episode_title": "第6話", "shift": 0.0}]);
    media::save_danmaku_match(&db, &k6, "ep06", "site:dandanplay", DanmakuState::Confirm, None, &cands, None).unwrap();

    let d5 = episode_danmaku(&st, &db, w, 5);
    let d6 = episode_danmaku(&st, &db, w, 6);
    println!("{{\"ep5\":{d5},\"ep6\":{d6}}}");
    assert_eq!(d5["state"], "matched", "an episode played before shows 還沒匹配: {d5}");
    assert_eq!(d5["media_key"], k5.as_str());
    assert_eq!(d6["state"], "confirm", "{d6}");
    assert_eq!(d6["media_key"], k6.as_str(), "選擇候選 needs the key");
    assert_eq!(d6["candidates"].as_array().map(|c| c.len()), Some(2));
    assert_eq!(shelf_danmaku(&st, &db, w), 1, "only matched ones are counted");
    // only read: the items are as they were
    assert!(media::bt_item(&db, i5).unwrap().media_key.is_none() && media::bt_item(&db, i6).unwrap().media_key.is_none());
    // a file changed since (another size or time): its old key is not used
    std::fs::write(&f5, vec![5u8; 9000]).unwrap();
    assert!(episode_danmaku(&st, &db, w, 5).is_null());
}

fn local_file(db: &Db, folder: i64, path: &Path, episode: Option<u32>, key: &str) {
    std::fs::write(path, b"video").unwrap();
    let path = path.to_string_lossy();
    // The last scan can predate the play that saved the key.
    store::upsert_file(db, folder, &path, 1, episode, &serde_json::json!({})).unwrap();
    media::save_media_key(db, &path, key).unwrap();
}

#[test]
fn work_media_keeps_empty_episodes_and_prefers_bt_then_the_first_local_badge_by_path() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let folder = store::add_folder(&db, "show", Some(w)).unwrap();
    let (item, _) = cached(&st, &db, w, 1);
    media::set_bt_media_key(&db, item, "bt").unwrap();
    for (key, state) in [("bt", DanmakuState::Matched), ("first", DanmakuState::Confirm), ("later", DanmakuState::Matched)] {
        media::save_danmaku_match(&db, key, "video", "site", state, None, &serde_json::json!([]), None).unwrap();
    }
    for (name, ep, key) in [("one", 1, "first"), ("2-c", 2, "later"), ("2-b", 2, "first"), ("2-a", 2, "unknown"), ("three", 3, "unknown")] {
        local_file(&db, folder, &tmp.path().join(name), Some(ep), key);
    }
    store::upsert_file(&db, folder, "unkeyed", 1, Some(4), &serde_json::json!({})).unwrap();
    let m = serde_json::to_value(media_cmds::work_media_of(&st, &db, w).unwrap()).unwrap();
    let episodes = &m["episodes"];
    assert_eq!(episodes["1"]["danmaku"]["media_key"], "bt");
    assert_eq!(episodes["2"]["danmaku"]["media_key"], "first");
    for ep in ["3", "4"] {
        assert_eq!(episodes[ep], serde_json::json!({"bt": [], "danmaku": null}));
    }
}

#[test]
fn work_media_validates_local_keys_against_disk_and_propagates_badge_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let folder = store::add_folder(&db, "show", Some(w)).unwrap();
    media::save_danmaku_match(&db, "key", "video", "site", DanmakuState::Matched, None, &serde_json::json!([]), None).unwrap();
    for ep in 1..=4 {
        local_file(&db, folder, &tmp.path().join(ep.to_string()), Some(ep), "key");
    }
    std::fs::remove_file(tmp.path().join("1")).unwrap();
    db.conn.execute("UPDATE media_keys SET size = 1 WHERE path = ?1", [tmp.path().join("2").to_string_lossy()]).unwrap();
    db.conn.execute("UPDATE media_keys SET mtime = '0' WHERE path = ?1", [tmp.path().join("3").to_string_lossy()]).unwrap();
    let m = serde_json::to_value(media_cmds::work_media_of(&st, &db, w).unwrap()).unwrap();
    for ep in ["1", "2", "3"] {
        assert_eq!(m["episodes"][ep], serde_json::json!({"bt": [], "danmaku": null}));
    }
    assert_eq!(m["episodes"]["4"]["danmaku"]["media_key"], "key");
    db.conn.execute("UPDATE danmaku SET offset_sec = 'bad'", []).unwrap();
    assert!(media_cmds::work_media_of(&st, &db, w).is_err());
}

#[test]
fn shelf_media_counts_each_episode_once_across_releases_and_local_files() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let folder = store::add_folder(&db, "show", Some(w)).unwrap();
    let (item, _) = cached(&st, &db, w, 1);
    let (_, missing) = cached(&st, &db, w, 2);
    std::fs::remove_file(missing).unwrap();
    media::set_bt_media_key(&db, item, "match").unwrap();
    db.conn
        .execute_batch(
            "INSERT INTO bt_items(work_id, episode, site, title, source_url, dir, state, added_at, updated_at, media_key)
             SELECT work_id, episode, site, title, 'other', dir, 'stopped', added_at, updated_at, 'pending' FROM bt_items",
        )
        .unwrap();
    media::save_danmaku_match(&db, "match", "video", "site", DanmakuState::Matched, None, &serde_json::json!([]), None).unwrap();
    media::save_danmaku_match(&db, "pending", "video", "site", DanmakuState::Confirm, None, &serde_json::json!([]), None).unwrap();
    for (name, ep, key) in [("one", 1, "match"), ("two", 2, "pending"), ("three", 3, "match"), ("three-alt", 3, "match"), ("three-other", 3, "pending")] {
        local_file(&db, folder, &tmp.path().join(name), Some(ep), key);
    }
    let shelf = serde_json::to_value(media_cmds::shelf_media_of(&st, &db).unwrap()).unwrap();
    assert_eq!(shelf, serde_json::json!({ (w.to_string()): { "bt": 2, "cached": 1, "danmaku": 2 } }));

    let other = store::upsert_work(&db, &NewWork { name: "other".into(), ..Default::default() }).unwrap();
    store::set_folder_work(&db, folder, Some(other)).unwrap();
    let shelf = serde_json::to_value(media_cmds::shelf_media_of(&st, &db).unwrap()).unwrap();
    assert_eq!(shelf[w.to_string()], serde_json::json!({ "bt": 2, "cached": 1, "danmaku": 1 }));
    assert_eq!(shelf[other.to_string()], serde_json::json!({ "bt": 0, "cached": 0, "danmaku": 2 }));
}

#[test]
fn shelf_media_rechecks_local_matches_and_skips_invalid_keys_and_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let folder = store::add_folder(&db, "show", Some(w)).unwrap();
    let loose = store::add_folder(&db, "loose", None).unwrap();
    media::save_danmaku_match(&db, "match", "video", "site", DanmakuState::Matched, None, &serde_json::json!([]), None).unwrap();
    local_file(&db, loose, &tmp.path().join("unassigned"), Some(4), "match");
    local_file(&db, folder, &tmp.path().join("extra"), None, "match");
    for ep in 1..=3 {
        local_file(&db, folder, &tmp.path().join(ep.to_string()), Some(ep), "match");
    }
    assert_eq!(shelf_danmaku(&st, &db, w), 3);
    std::fs::remove_file(tmp.path().join("1")).unwrap();
    std::fs::write(tmp.path().join("2"), b"longer").unwrap();
    db.conn.execute("UPDATE media_keys SET mtime = '0' WHERE path = ?1", [tmp.path().join("3").to_string_lossy()]).unwrap();
    local_file(&db, folder, &tmp.path().join("case.mkv"), Some(4), "match");
    db.conn.execute_batch("UPDATE media_keys SET path = upper(path) WHERE path LIKE '%case.mkv'").unwrap();
    assert!(media_cmds::shelf_media_of(&st, &db).unwrap().is_empty());

    local_file(&db, folder, &tmp.path().join("replacement"), Some(2), "match");
    assert_eq!(shelf_danmaku(&st, &db, w), 1);
    db.conn.execute_batch("UPDATE danmaku SET offset_sec = 'bad'").unwrap();
    assert!(media::danmaku(&db, "match").is_err());
    assert!(media_cmds::shelf_media_of(&st, &db).unwrap().is_empty());
    db.conn.execute_batch("UPDATE danmaku SET offset_sec = 0; UPDATE files SET episode = 'bad' WHERE episode = 2").unwrap();
    assert!(media_cmds::shelf_media_of(&st, &db).is_err(), "file decoding errors still propagate");
}

// ------------------------------------------------------------------ 2. one 儲存 for the site and its token

fn token_of(st: &AppState, base: &str) -> Option<String> {
    st.secrets.get(&site::token_key(base)).unwrap()
}

fn saved_base(db: &Db) -> String {
    site::base_or_default(db.setting(site::S_SITE_BASE).unwrap().as_deref())
}

/// Bug 2: the website (yohaneowo.com) is saved; the owner types the dev
/// site and pastes a token, presses 儲存 once: the token is the dev site's,
/// the website gets none, and the dev site is saved.
#[test]
fn bug2_the_token_is_bound_to_the_base_saved_with_it() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    assert_eq!(saved_base(&db), site::DEFAULT_BASE);
    media_cmds::save_site(&st, &db, &format!("{DEV}/"), TOKEN).unwrap();
    println!("{{\"dev\":{:?},\"website\":{:?},\"base\":{:?}}}", token_of(&st, DEV).is_some(), token_of(&st, site::DEFAULT_BASE).is_some(), saved_base(&db));
    assert_eq!(token_of(&st, DEV).as_deref(), Some(TOKEN));
    assert_eq!(token_of(&st, site::DEFAULT_BASE), None, "the token went to the website");
    assert_eq!(saved_base(&db), DEV);
    assert!(matches!(st.danmaku(&db).unwrap().status(), anime_core::danmaku::SourceStatus::Ready { .. }));

    // back to the website with no token: the base changes, the dev site keeps its token
    media_cmds::save_site(&st, &db, "", "").unwrap();
    assert_eq!(saved_base(&db), site::DEFAULT_BASE);
    assert_eq!(token_of(&st, DEV).as_deref(), Some(TOKEN));
    assert_eq!(token_of(&st, site::DEFAULT_BASE), None);

    // a token refused (not one the website issues, or a website token for a
    // local test server over http), or a base refused: nothing is saved
    assert!(media_cmds::save_site(&st, &db, DEV, "ydt_short").is_err());
    assert_eq!(saved_base(&db), site::DEFAULT_BASE, "a refused token changed the base");
    assert!(media_cmds::save_site(&st, &db, "http://127.0.0.1:3000", TOKEN).is_err());
    assert_eq!(saved_base(&db), site::DEFAULT_BASE);
    assert_eq!(token_of(&st, "http://127.0.0.1:3000"), None);
    assert!(media_cmds::save_site(&st, &db, "http://evil.example", TOKEN).is_err());
    assert_eq!(saved_base(&db), site::DEFAULT_BASE);
    assert_eq!(token_of(&st, site::DEFAULT_BASE), None);
    // a local test server with its test token
    media_cmds::save_site(&st, &db, "http://127.0.0.1:3000", TEST_TOKEN).unwrap();
    assert_eq!(saved_base(&db), "http://127.0.0.1:3000");
    assert_eq!(token_of(&st, "http://127.0.0.1:3000").as_deref(), Some(TEST_TOKEN));
}

/// Bug 2: the two separate saves (網址 alone, token for whatever was saved
/// before) are gone from the app and the web view; one command saves both.
#[test]
fn bug2_no_separate_save_for_the_token() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap();
    let main = read("src-tauri/src/main.rs");
    assert!(main.contains("media_cmds::save_danmaku_site,") && main.contains("media_cmds::remove_device_token,"));
    assert!(!main.contains("set_device_token") && !main.contains("set_site_base"));
    let api = read("web/src/lib/api.ts");
    assert!(!api.contains("set_device_token") && !api.contains("set_site_base"));
}

// ------------------------------------------------------------------ 3. the work and the episode go with the match

/// The match requests the stand-in proxy got so far (their JSON bodies).
fn matches_asked(asked: &Asked) -> Vec<serde_json::Value> {
    asked.lock().unwrap().iter().filter(|(l, _)| l.starts_with("POST /api/danmaku/match")).map(|(_, b)| b.clone()).collect()
}

fn wait_for_match(asked: &Asked, n: usize) -> serde_json::Value {
    wait("the proxy was asked", 30.0, || matches_asked(asked).len() >= n);
    matches_asked(asked)[n - 1].clone()
}

fn keys_of(v: &serde_json::Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

/// A torrent kept in the cache (no network needed to read it), its data
/// already in the cache folder, and a release on a feed for it.
fn release_with_data(st: &AppState, src: &Path, name: &str, title: &str) -> rss::Release {
    let bytes = testkit::made_up_torrent(src, name, &[("", 300 * 1024)]);
    let release = release_of(&st.cache_root, &bytes, title);
    let dir = media::item_dir(&st.cache_root, release.info_hash.as_deref());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(src.join(name), dir.join(name)).unwrap();
    release
}

/// Owner 2026-11-29: the match request also carries the work's Bangumi
/// subject id (`bangumiId`) and the episode number (`episode`), from all
/// three ways to play — a local file, a cached episode, BT — and nothing
/// else new; a work without a Bangumi id sends neither (never guessed).
#[test]
fn bangumi_id_and_episode_go_with_every_match() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let proxy = use_proxy(&st, &db);
    let asked = &proxy.requests;
    let press = |f: &dyn Fn() -> anyhow::Result<media_cmds::PlayStarted>| {
        let _adm = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        f().unwrap()
    };
    let mut n = 0;

    // a local file of the work, episode 4
    let (w, file, path, _) = local_episode(&db, &tmp.path().join("lib"), 2);
    assert_eq!(press(&|| media_cmds::play_local(&st, &db, file)).source(), "file");
    let _local = LocalPlayer(testkit::mpv_for(&path.to_string_lossy()));
    n += 1;
    let local = wait_for_match(asked, n);

    // a cached episode 5
    let (item, _) = cached(&st, &db, w, 5);
    assert_eq!(press(&|| media_cmds::play_cache_item(&st, &db, item)).source(), "cache");
    n += 1;
    let cache = wait_for_match(asked, n);

    // BT, episode 3 (the data is already in the cache folder: nothing leaves the machine)
    media::set_flag(&db, media::S_BT_ENABLED, true).unwrap();
    let rel = release_with_data(&st, &tmp.path().join("src"), "[G] テスト - 03 [1080p].mkv", "[G] テスト - 03 [1080p]");
    assert_eq!(press(&|| media_cmds::play_release(&st, &db, w, 3, &rel)).source(), "bt");
    n += 1;
    let bt = wait_for_match(asked, n);

    println!("{{\"file\":{local},\"cache\":{cache},\"bt\":{bt}}}");
    for (what, body, ep) in [("file", &local, 4), ("cache", &cache, 5), ("bt", &bt, 3)] {
        assert_eq!(body["bangumiId"], 7, "{what}: {body}");
        assert_eq!(body["episode"], ep, "{what}: {body}");
        assert_eq!(keys_of(body), ["bangumiId", "episode", "fileHash", "fileName", "fileSize"], "{what}: nothing else new");
    }

    // a work with no Bangumi id: neither is sent
    let other = store::upsert_work(&db, &NewWork { bgm_id: None, name: "ローカル".into(), eps: Some(12), ..Default::default() }).unwrap();
    let (item2, f2) = cached(&st, &db, other, 2);
    std::fs::write(&f2, vec![6u8; 8192]).unwrap();
    assert_eq!(press(&|| media_cmds::play_cache_item(&st, &db, item2)).source(), "cache");
    n += 1;
    let none = wait_for_match(asked, n);
    assert_eq!(keys_of(&none), ["fileHash", "fileName", "fileSize"], "{none}");
    assert_eq!(matches_asked(asked).len(), 4);
    plays::end_all_at_exit(&st);
}

/// The two come from the work and the episode as stored, only when both
/// are known: no work, no Bangumi id or no episode number: nothing.
#[test]
fn bangumi_id_and_episode_only_when_both_are_known() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let other = store::upsert_work(&db, &NewWork { bgm_id: None, name: "ローカル".into(), eps: Some(12), ..Default::default() }).unwrap();
    assert_eq!(media_cmds::bangumi_episode(&db, Some(w), Some(5)), Some((7, 5)));
    assert_eq!(media_cmds::bangumi_episode(&db, Some(w), None), None, "no episode number");
    assert_eq!(media_cmds::bangumi_episode(&db, Some(other), Some(5)), None, "no Bangumi id");
    assert_eq!(media_cmds::bangumi_episode(&db, None, Some(5)), None, "no work");
    assert_eq!(media_cmds::bangumi_episode(&db, Some(9999), Some(5)), None, "a work that is not there");
}
