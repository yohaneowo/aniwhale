//! Phase 2A fix 5 (the last change, owner 2026-11-29): the three things it
//! does, through the app's own code with the stand-in mpv
//! (`crate::testkit`). Only what f5719db already had is used here, so this
//! same file runs on f5719db too (docs/phase2a-fix5.md §4: there, every
//! test fails).

use crate::media_cmds;
use crate::plays::{self, Active, Cause};
use crate::state::{AppState, SECRET_SERVICE};
use crate::testkit::{self, mpv_for, stuck, wait};
use anime_core::danmaku::site;
use anime_core::db::Db;
use anime_core::gate;
use anime_core::journal::PlayKind;
use anime_core::media::{self, BtState, NewBtItem, PlaySource};
use anime_core::player::Progress;
use anime_core::secrets::{CredentialManager, SecretStore};
use anime_core::sources::rss;
use anime_core::store::{self, NewWork};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HASH_A: &str = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";

fn work(db: &Db) -> i64 {
    store::upsert_work(db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap()
}

fn source_of(hash: &str) -> String {
    format!("magnet:?xt=urn:btih:{hash}")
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
            source_url: source_of(hash),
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

/// A local file of the library (episode `ep`).
fn local(db: &Db, dir: &Path, ep: u32) -> (i64, PathBuf) {
    let path = dir.join(format!("[G] テスト - {ep:02}.mkv"));
    std::fs::write(&path, vec![2u8; 2048]).unwrap();
    let folder = store::add_folder(db, &dir.to_string_lossy(), None).unwrap();
    (store::upsert_file(db, folder, &path.to_string_lossy(), 2048, Some(ep), &serde_json::json!({})).unwrap(), path)
}

fn progress(pct: f64) -> Progress {
    let mut p = Progress::default();
    p.apply_line(&format!(r#"{{"event":"property-change","name":"percent-pos","data":{pct}}}"#));
    p.apply_line(&format!(r#"{{"event":"property-change","name":"time-pos","data":{}}}"#, pct * 14.0));
    p
}

// ------------------------------------------------------------------ 1. 清除登入資料 is gone

/// Fix 5, 1: the 「清除登入資料」 button and its command are gone (no
/// command registered, nothing in 設定 or the web view's API calls it);
/// docs/credentials.md lists, for removing them by hand, the full name of
/// every Credential Manager entry the app keeps (as the app names them:
/// `<key>.anime-desktop`), each with its `cmdkey /delete:` line; and
/// `cmdkey /delete:<full name>` really removes such an entry (tried under a
/// throw-away service name).
#[test]
fn fix5_1_the_clear_button_and_command_are_gone_and_the_names_to_remove_by_hand_are_listed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_default();
    let main = read("src-tauri/src/main.rs");
    assert!(main.contains("tauri::generate_handler!["), "main.rs read");
    assert!(!main.contains("clear_login_data"), "the command is still registered");
    for f in ["src-tauri/src/commands.rs", "src-tauri/src/state.rs"] {
        assert!(!read(f).contains("fn clear_login_data"), "{f} still has it");
    }
    for f in ["web/src/pages/settings.tsx", "web/src/lib/api.ts"] {
        let s = read(f);
        assert!(!s.is_empty(), "{f} read");
        assert!(!s.contains("clear_login_data") && !s.contains("清除登入資料") && !s.contains("LoginDataCard"), "{f} still offers it");
    }
    assert!(!root.join("web/src/components/login-data-card.tsx").exists(), "the card is still there");

    // every entry the app keeps, by its full name in Credential Manager
    let doc = read("docs/credentials.md");
    let keys = [
        anime_core::trakt::TOKEN_KEY.to_string(),
        site::LEGACY_TOKEN_KEY.to_string(),
        site::token_key(site::DEFAULT_BASE),
        site::token_key("http://127.0.0.1:3000"),
        // fix 3 kept a local test server's token here
        "site_device_token@http://127.0.0.1:3000".to_string(),
    ];
    let names: Vec<String> = keys.iter().map(|k| format!("{k}.{SECRET_SERVICE}")).collect();
    println!("{names:?}");
    for n in &names {
        assert!(doc.contains(&format!("`{n}`")), "the doc does not list {n}");
        assert!(doc.contains(&format!("cmdkey /delete:\"{n}\"")), "the doc has no cmdkey line for {n}");
    }

    // cmdkey /delete:<full name> removes such an entry (a throw-away service)
    let service = format!("anime-desktop-fix5probe-{}", std::process::id());
    let store = CredentialManager::new(&service);
    for key in [anime_core::trakt::TOKEN_KEY.to_string(), site::token_key(site::DEFAULT_BASE)] {
        store.set(&key, "v").unwrap();
        let name = format!("{key}.{service}");
        let out = std::process::Command::new("cmdkey").arg(format!("/delete:{name}")).output().unwrap();
        let gone = store.get(&key).unwrap().is_none();
        let _ = store.delete(&key);
        assert!(out.status.success() && gone, "cmdkey /delete:{name}: {:?}", String::from_utf8_lossy(&out.stdout));
    }
}

// ------------------------------------------------------------------ 2. one play of a file or a source

/// Fix 5, 2: 播放 pressed again for the cached episode that plays opens no
/// new mpv and starts no new play (its window is brought to the front);
/// the same from the 選源 list for the same release (before any network).
/// Two 播放 at the same moment start one play. Once it ended, 播放 starts
/// a new one.
#[test]
fn fix5_2_a_cache_item_or_a_source_has_one_play_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, file) = cached(&st, &db, w, 5, HASH_A);
    let press = |st: &AppState| {
        let db = st.db().unwrap();
        let _adm = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        media_cmds::play_cache_item(st, &db, item)
    };
    assert_eq!(press(&st).unwrap().source(), "cache");
    let mpv = mpv_for(&file.to_string_lossy());
    assert_eq!(st.plays.all().len(), 1);
    // pressed again: no new play, no new player
    let again = press(&st);
    let newest = mpv_for(&file.to_string_lossy());
    println!("{{\"again\":{:?},\"plays\":{},\"new_mpv\":{}}}", again.as_ref().map(|r| r.source()).map_err(|e| e.to_string()), st.plays.all().len(), newest.pipe != mpv.pipe);
    assert!(again.is_ok(), "{:?}", again.err());
    assert_eq!(st.plays.all().len(), 1, "a second play of the same episode started");
    assert_eq!(newest.pipe, mpv.pipe, "a second mpv was started");
    // the same release from 選源 (BT is off: nothing would start anyway)
    let rel =
        rss::Release {
            site: "feed".into(), title: "[G] テスト - 05".into(), torrent: source_of(HASH_A), info_hash: Some(HASH_A.into()), size: None, published: None, page: None
        };
    let r = {
        let _adm = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        media_cmds::play_release(&st, &db, w, 5, &rel)
    };
    assert!(r.as_ref().is_ok_and(|r| r.item_id() == item), "{:?}", r.err());
    assert_eq!(st.plays.all().len(), 1);
    // the play ends (mpv closed); 播放 starts a new one
    mpv.say(r#"{"event":"end-file","reason":"quit","playlist_entry_id":1}"#);
    wait("the play has ended", 15.0, || st.plays.all().is_empty());
    assert_eq!(press(&st).unwrap().source(), "cache");
    assert_eq!(st.plays.all().len(), 1);
    plays::end_all_at_exit(&st);

    // two 播放 at the same moment (the backend alone, no admission between them)
    let (tmp2, st2) = {
        let t = tempfile::tempdir().unwrap();
        let s = testkit::app(t.path());
        (t, s)
    };
    let db2 = st2.db().unwrap();
    let w2 = work(&db2);
    let (item2, _) = cached(&st2, &db2, w2, 6, HASH_A);
    let go = std::sync::Barrier::new(2);
    let started: Vec<bool> = std::thread::scope(|s| {
        let h: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    let db = st2.db().unwrap();
                    go.wait();
                    media_cmds::play_cache_item(&st2, &db, item2).is_ok()
                })
            })
            .collect();
        h.into_iter().map(|h| h.join().unwrap()).collect()
    });
    println!("{{\"at_once\":{started:?},\"plays\":{}}}", st2.plays.all().len());
    assert_eq!(st2.plays.all().len(), 1, "two plays of the same episode at once");
    plays::end_all_at_exit(&st2);
    drop(tmp2);
}

/// Fix 5, 2: the same for a local file (one `file_id`): pressed again, no
/// new mpv and no new play.
#[test]
fn fix5_2_a_local_file_has_one_play_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let (f, path) = local(&db, &lib, 3);
    let press = || {
        let _adm = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        media_cmds::play_local(&st, &db, f)
    };
    assert_eq!(press().unwrap().source(), "file");
    let mpv = mpv_for(&path.to_string_lossy());
    let again = press();
    let newest = mpv_for(&path.to_string_lossy());
    println!("{{\"again\":{:?},\"plays\":{},\"new_mpv\":{}}}", again.as_ref().map(|r| r.source()).map_err(|e| e.to_string()), st.plays.all().len(), newest.pipe != mpv.pipe);
    assert!(again.is_ok(), "{:?}", again.err());
    assert_eq!(st.plays.all().len(), 1, "a second play of the same file started");
    assert_eq!(newest.pipe, mpv.pipe, "a second mpv was started");
    plays::end_all_at_exit(&st);
    // a local file's player stays open when the app closes: the test ends it
    let _ = mpv.player.close(Duration::ZERO);
    let _ = newest.player.close(Duration::ZERO);
}

// ------------------------------------------------------------------ 3. each play's own wait when the app closes

/// Fix 5, 3: when the app closes, each play waits for its own disk,
/// counted from when it starts waiting — no one 60 s for all. A cached
/// episode plays (40 % on disk); its journal file stops answering; the app
/// closes: its player is being closed (about 1.5 s) when the play's own end
/// (the thread that follows mpv) starts writing its 90 % at 0.8 s. The disk
/// answers again at 60.4 s, inside that play's own wait (from 0.8 s, or
/// from about 1.5 s for the closing): closing the app waits for it, and the
/// 90 % is on disk when the app goes.
#[test]
fn fix5_3_closing_the_app_gives_each_play_its_own_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let w = work(&db);
    let (item, _) = cached(&st, &db, w, 5, HASH_A);
    let it = media::bt_item(&db, item).unwrap();
    let token = media::bt_begin_play(&db, &it, PlaySource::Cache).unwrap();
    // a cache player (in its job object) that does not quit when asked
    let mut a = Active::new(media_cmds::next_play_id(), token.clone(), PlayKind::Cache, r"\\.\pipe\anime-desktop-fix5-none".into()).with_player(testkit::lingering(true));
    a.item_id = Some(item);
    a.work_id = Some(w);
    a.episode = Some(5);
    let a = st.plays.add(a);
    a.sample(&st, &progress(40.0));
    wait("the 40 % is on disk", 5.0, || st.journal().read(&token).is_some_and(|e| e.sample.percent == Some(40.0)));
    let disk = stuck(&st.journal().dir().join(format!("{token}.tmp")));

    let t0 = Instant::now();
    let follow = {
        let (st, a) = (st.clone(), a.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            plays::end_with(&st, &a, Cause::Player(Ok(progress(90.0)))).is_some()
        })
    };
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60_400).saturating_sub(t0.elapsed()));
        drop(disk);
    });
    plays::end_all_at_exit(&st);
    let took = t0.elapsed();
    let on_disk = st.journal().read(&token).is_some_and(|e| e.ended && e.sample.percent == Some(90.0));
    let ended_by_follow = follow.join().unwrap();
    release.join().unwrap();
    println!("{{\"exit_took_s\":{:.3},\"final_on_disk_when_the_app_went\":{on_disk},\"ended_by_the_follow_thread\":{ended_by_follow}}}", took.as_secs_f64());
    assert!(ended_by_follow, "the test's order: the follow thread ends the play while its player is being closed");
    assert!(on_disk, "the app went after {took:?}, before the play's own wait was over and its 90 % on disk");
    assert!(took < Duration::from_secs(63), "{took:?}");
}
