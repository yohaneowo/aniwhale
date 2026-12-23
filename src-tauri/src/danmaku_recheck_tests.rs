//! When 「沒有」 and 「待確認」 are asked again, and 「重新比對」 (owner
//! 2026-11-29), through the app's own code with the stand-in mpv
//! (`crate::testkit`) and a stand-in for the website's danmaku proxy on this
//! machine (plain http to 127.0.0.1 with a test token). Nothing leaves the
//! machine.
//!
//! 1. A 「沒有」 an older version got without the work's Bangumi id kept the
//!    new request (with it) from being sent for 24 h. A request that sends
//!    more than the last one, or something else, is sent at once.
//! 2. 「沒有」 is asked again after an hour (`anime_core::danmaku` tests).
//! 3. 「重新比對」 on the work page and in the bar while playing: asks at
//!    once, refused while Trakt is written to, once per video in 10 s.

use crate::media_cmds;
use crate::plays;
use crate::state::AppState;
use crate::testkit::{self, wait};
use anime_core::danmaku::{self, site};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::media::{self, DanmakuState};
use anime_core::store::{self, NewWork};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TEST_TOKEN: &str = "ydtest_0123456789abcdef";

/// The match requests the stand-in got (JSON bodies), and what it answers.
#[derive(Clone)]
pub(crate) struct Proxy {
    matches: Arc<Mutex<Vec<serde_json::Value>>>,
    found: Arc<Mutex<bool>>,
}

impl Proxy {
    fn asked(&self) -> usize {
        self.matches.lock().unwrap().len()
    }
    fn last(&self) -> serde_json::Value {
        self.matches.lock().unwrap().last().cloned().unwrap()
    }
    /// from now on: one exact match (true) or nothing (false)
    pub(crate) fn finds(&self, yes: bool) {
        *self.found.lock().unwrap() = yes;
    }
}

/// The website's danmaku proxy on 127.0.0.1, used by the app with a test token.
pub(crate) fn use_proxy(st: &AppState, db: &Db) -> Proxy {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let p = Proxy { matches: Arc::default(), found: Arc::default() };
    let q = p.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut r = BufReader::new(s);
            let mut first = String::new();
            let _ = r.read_line(&mut first);
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            let _ = r.read_exact(&mut body);
            let answer = if first.starts_with("POST /api/danmaku/match") {
                q.matches.lock().unwrap().push(serde_json::from_slice(&body).unwrap_or_default());
                if *q.found.lock().unwrap() {
                    serde_json::json!({"provider": "dandanplay", "isMatched": true, "matches": [{"episodeId": "123450004", "animeTitle": "テスト", "episodeTitle": "テスト", "shift": 0}]})
                } else {
                    serde_json::json!({"provider": "dandanplay", "isMatched": false, "matches": []})
                }
            } else if first.starts_with("GET /api/danmaku/comment/123450004") {
                serde_json::json!({"comments": [{"id": 1, "time": 1.5, "mode": "scroll", "color": 16777215, "text": "hi"}]})
            } else {
                serde_json::json!({"error": "notFound"})
            };
            let b = answer.to_string();
            let status = if answer.get("error").is_some() { "404 Not Found" } else { "200 OK" };
            let mut s = r.into_inner();
            let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len());
        }
    });
    db.set_setting(site::S_SITE_BASE, &base).unwrap();
    site::store_token(st.secrets.as_ref(), &base, TEST_TOKEN).unwrap();
    p
}

/// A work with Bangumi id 7 and its local file for episode 4 (made-up
/// bytes `fill`): the work, the file's id, its path, its danmaku key.
pub(crate) fn local_episode(db: &Db, dir: &Path, fill: u8) -> (i64, i64, PathBuf, String) {
    let w = store::upsert_work(db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("[G] テスト - 04 [1080p].mkv");
    std::fs::write(&path, vec![fill; 4096]).unwrap();
    let folder = store::add_folder(db, &dir.to_string_lossy(), Some(w)).unwrap();
    let file = store::upsert_file(db, folder, &path.to_string_lossy(), 4096, Some(4), &serde_json::json!({})).unwrap();
    let (h, size) = danmaku::hash_file(&path).unwrap();
    (w, file, path, media::media_key(&h, size))
}

pub(crate) fn play(st: &AppState, db: &Db, file: i64) {
    let _adm = gate::admit_media(db, Duration::from_secs(5)).unwrap();
    assert_eq!(media_cmds::play_local(st, db, file).unwrap().source(), "file");
}

pub(crate) fn looked_up(st: &AppState) -> crate::state::NowPlaying {
    wait("the danmaku were looked up", 20.0, || st.now.lock().unwrap().as_ref().is_some_and(|n| n.danmaku != "loading"));
    st.now.lock().unwrap().clone().unwrap()
}

// ------------------------------------------------------------------ 1. a request that asks more is sent at once

/// The owner's case: an older version (which sent no Bangumi id) got
/// 「沒有」 for this file a moment ago. This version knows the work
/// (Bangumi 7) and the episode: playing the file asks the proxy at once,
/// with both, and the danmaku load.
#[test]
fn p1_an_older_nothing_does_not_hold_back_the_request_with_the_work() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let (_w, file, path, key) = local_episode(&db, &tmp.path().join("lib"), 2);
    let proxy = use_proxy(&st, &db);
    proxy.finds(true);
    // what the older version left: 「沒有」, just now, no record of what it sent
    media::save_danmaku_match(&db, &key, "[G] テスト - 04 [1080p]", "site:dandanplay", DanmakuState::None, None, &serde_json::json!([]), None).unwrap();
    play(&st, &db, file);
    let now = looked_up(&st);
    println!("{{\"asked\":{},\"danmaku\":{:?}}}", proxy.asked(), now.danmaku);
    assert_eq!(proxy.asked(), 1, "the older 「沒有」 held back the request with the Bangumi id");
    assert_eq!(proxy.last()["bangumiId"], 7);
    assert_eq!(proxy.last()["episode"], 4);
    assert_eq!(now.danmaku, "matched", "{:?}", now.danmaku_note);
    assert_eq!(media::danmaku(&db, &key).unwrap().unwrap().state, DanmakuState::Matched);
    let mpv = testkit::mpv_for(&path.to_string_lossy());
    mpv.loaded.store(true, std::sync::atomic::Ordering::SeqCst);
    wait("the danmaku were added to mpv", 20.0, || !mpv.sent("sub-add").is_empty());
    plays::end_all_at_exit(&st);
}

// ------------------------------------------------------------------ 3. 重新比對

/// 「重新比對」 while the episode plays (the bar) or from the work page:
/// the proxy is asked at once although 「沒有」 is a minute old, with the
/// work's Bangumi id and the episode; the danmaku load into what plays.
/// A second press within 10 s asks nothing.
#[test]
fn p3_recheck_asks_at_once_and_counts_once_in_ten_seconds() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let (w, file, path, key) = local_episode(&db, &tmp.path().join("lib"), 2);
    let proxy = use_proxy(&st, &db);
    play(&st, &db, file);
    assert_eq!(looked_up(&st).danmaku, "none");
    assert_eq!(proxy.asked(), 1);
    let mpv = testkit::mpv_for(&path.to_string_lossy());
    mpv.loaded.store(true, std::sync::atomic::Ordering::SeqCst);

    // the proxy learns the file; a play now would not ask yet (a minute old)
    proxy.finds(true);
    // the bar: no work given, the playing video's own Bangumi id is used
    let row = media_cmds::danmaku_recheck_of(&st, &db, &key, None, None).unwrap().unwrap();
    assert_eq!(proxy.asked(), 2, "asked at once");
    assert_eq!((proxy.last()["bangumiId"].clone(), proxy.last()["episode"].clone()), (serde_json::json!(7), serde_json::json!(4)));
    assert_eq!(row.state, DanmakuState::Matched);
    assert_eq!(st.now.lock().unwrap().as_ref().unwrap().danmaku, "matched");
    wait("the danmaku were added to what plays", 20.0, || !mpv.sent("sub-add").is_empty());

    // pressed again at once: counted once
    let e = media_cmds::danmaku_recheck_of(&st, &db, &key, Some(w), Some(4)).unwrap_err();
    assert!(e.contains("秒後再試"), "{e}");
    assert_eq!(proxy.asked(), 2, "a second press within 10 s asks nothing");
    plays::end_all_at_exit(&st);

    // the work page, after the 10 s: its own work and episode are sent
    std::thread::sleep(Duration::from_secs(danmaku::RECHECK_GAP_SECS));
    proxy.finds(false);
    let row = media_cmds::danmaku_recheck_of(&st, &db, &key, Some(w), Some(4)).unwrap().unwrap();
    assert_eq!(proxy.asked(), 3);
    assert_eq!((proxy.last()["bangumiId"].clone(), proxy.last()["episode"].clone()), (serde_json::json!(7), serde_json::json!(4)));
    assert_eq!(row.state, DanmakuState::None, "what the proxy says now");
    // a video never played has nothing to re-match
    assert!(media_cmds::danmaku_recheck_of(&st, &db, "00:1", None, None).is_err());
    assert_eq!(proxy.asked(), 3);
}

/// 「重新比對」 is refused while Trakt is written to (nothing is asked, the
/// press is not counted); afterwards it works.
#[test]
fn p3_recheck_is_refused_while_trakt_is_written_to() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let (w, _file, _path, key) = local_episode(&db, &tmp.path().join("lib"), 3);
    let proxy = use_proxy(&st, &db);
    media::save_danmaku_match(&db, &key, "[G] テスト - 04 [1080p]", "site:dandanplay", DanmakuState::None, None, &serde_json::json!([]), None).unwrap();
    proxy.finds(true);
    // a write session (its row and its lock, as a real one holds them)
    let session = plays::tests::write_session(&st);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(db.lock_path()).unwrap();
    lock.lock().unwrap();
    let e = media_cmds::danmaku_recheck_of(&st, &db, &key, Some(w), Some(4)).unwrap_err();
    println!("{{\"during\":{e:?}}}");
    assert_eq!(e, anime_core::db::BUSY);
    assert_eq!(proxy.asked(), 0, "nothing asked while Trakt is written to");
    assert_eq!(media::danmaku(&db, &key).unwrap().unwrap().state, DanmakuState::None);
    plays::tests::end_session(&session);
    drop(lock);
    // the refused press was not counted
    let row = media_cmds::danmaku_recheck_of(&st, &db, &key, Some(w), Some(4)).unwrap().unwrap();
    assert_eq!(proxy.asked(), 1);
    assert_eq!(row.state, DanmakuState::Matched);
}

/// The button is in the app and the web view calls it.
#[test]
fn p3_the_recheck_command_is_there() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap();
    assert!(read("src-tauri/src/main.rs").contains("media_cmds::danmaku_recheck,"));
    assert!(read("web/src/lib/api.ts").contains("\"danmaku_recheck\", { mediaKey, workId, episode }"));
}
