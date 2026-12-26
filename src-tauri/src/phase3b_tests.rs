//! Phase 3b: the now-playing version (3a review 3, H3) through the app's
//! own code with the stand-in mpv, and the 統計 commands' view over a real
//! database. Nothing leaves the machine and no window opens.

use crate::danmaku_recheck_tests::local_episode;
use crate::embed::tests::Recorder;
use crate::media_cmds;
use crate::plays;
use crate::state::AppState;
use crate::stats_cmds;
use crate::testkit::{self, wait};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::stats::{Range, Scope};
use anime_core::store::{self, NewWork};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Events = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

fn app(dir: &std::path::Path) -> (AppState, Events) {
    let st = testkit::app(dir);
    st.embed.attach(Box::new(Recorder::at(1.0)));
    let events: Events = Arc::default();
    let e = events.clone();
    st.set_events(move |name, payload| e.lock().unwrap().push((name.to_string(), payload)));
    (st, events)
}

fn another_episode(db: &Db, dir: &std::path::Path) -> (i64, std::path::PathBuf) {
    let w = store::upsert_work(db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
    let path = dir.join("[G] テスト - 05 [1080p].mkv");
    std::fs::write(&path, vec![9u8; 4096]).unwrap();
    let folder = store::add_folder(db, &dir.to_string_lossy(), Some(w)).unwrap();
    let file = store::upsert_file(db, folder, &path.to_string_lossy(), 4096, Some(5), &serde_json::json!({})).unwrap();
    (file, path)
}

fn play(st: &AppState, db: &Db, file: i64) -> media_cmds::PlayStarted {
    let _adm = gate::admit_media(db, Duration::from_secs(5)).unwrap();
    media_cmds::play_local(st, db, file).unwrap()
}

/// H3: every snapshot of what plays carries the version it was taken at
/// (a `None` too); the version grows with every change under the lock and
/// never goes back; the `playback-ended` event carries the version after
/// the play's record was cleared, so a snapshot older than the end is
/// stale whatever order the page's requests were answered in.
#[test]
fn h3_the_now_snapshot_is_versioned_and_the_end_carries_its_version() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (_w, file_a, path_a, _key) = local_episode(&db, &lib, 1);
    let (file_b, _path_b) = another_episode(&db, &lib);
    // nothing plays: a None snapshot, versioned
    let s0 = st.now.lock().unwrap().snapshot();
    assert!(s0.now.is_none());
    let json = serde_json::to_value(&s0).unwrap();
    assert!(json.get("version").is_some() && json.get("now").is_some(), "{json}");
    // play A: the "request 2" of the review's order is captured here, before the switch
    play(&st, &db, file_a);
    let a = testkit::mpv_for(&path_a.to_string_lossy());
    let s_a = st.now.lock().unwrap().snapshot();
    assert!(s_a.version > s0.version);
    assert_eq!(s_a.now.as_ref().and_then(|n| n.episode), Some(4));
    // mpv reports: each report is a change (the version grows), the record follows
    a.say(r#"{"event":"property-change","name":"time-pos","data":65.0}"#);
    wait("the record follows mpv", 5.0, || st.now.lock().unwrap().as_ref().is_some_and(|n| n.position == Some(65.0)));
    let s_a2 = st.now.lock().unwrap().snapshot();
    assert!(s_a2.version > s_a.version, "a report changed the record: {} > {}", s_a2.version, s_a.version);
    // the switch to B: A ends (its event carries the version of the clearing), B begins later
    play(&st, &db, file_b);
    wait("A's end is reported", 10.0, || events.lock().unwrap().iter().any(|(n, _)| n == "playback-ended"));
    let ended = events.lock().unwrap().iter().find(|(n, _)| n == "playback-ended").map(|(_, p)| p.clone()).unwrap();
    let ended_version = ended["version"].as_u64().expect("the end carries a version");
    assert_eq!(ended["play_id"].as_u64(), s_a.now.as_ref().map(|n| n.id));
    assert!(ended_version > s_a2.version, "the end is newer than every snapshot of A: {ended_version} > {}", s_a2.version);
    // "request 1", captured after the switch: B, newer than the end
    let s_b = st.now.lock().unwrap().snapshot();
    assert_eq!(s_b.now.as_ref().and_then(|n| n.episode), Some(5), "B plays");
    assert!(s_b.version > ended_version, "{} > {ended_version}", s_b.version);
    // the review's order on the page: s_b (request 1) is applied, then s_a2 (request 2) arrives — older, dropped;
    // then A's end — older than s_b too: B stays. What the page does with these numbers is web/src/lib/now-playing-sync.ts
    assert!(s_a2.version < s_b.version && ended_version < s_b.version);
    // the app closes: the record is cleared once more, with a version of its own
    plays::end_all_at_exit(&st);
    let s_end = st.now.lock().unwrap().snapshot();
    assert!(s_end.now.is_none() && s_end.version > s_b.version);
}

/// H3: the commands that answer with the record answer with the versioned
/// snapshot, and nothing answers a bare record any more (source scan).
#[test]
fn h3_every_command_that_answers_with_the_record_answers_with_the_snapshot() {
    let media = include_str!("media_cmds.rs").replace("\r\n", "\n");
    for cmd in ["now_playing", "danmaku_set_offset", "danmaku_set_enabled"] {
        let sig = media.split(&format!("pub fn {cmd}(")).nth(1).unwrap().split('{').next().unwrap();
        assert!(sig.contains("-> R<NowSnapshot>"), "{cmd} answers {sig}");
    }
    assert!(!media.contains("R<Option<NowPlaying>>") && !media.contains("-> R<NowPlaying>"), "a command still answers a bare record");
    // the record is only ever changed through the versioned slot (no other field holds it)
    let state = include_str!("state.rs").replace("\r\n", "\n");
    assert!(state.contains("pub now: Mutex<NowSlot>,"));
    assert!(state.contains("fn deref_mut(&mut self) -> &mut Option<NowPlaying> {\n        self.version += 1;"));
    // the end of a play gives the event the version of the clearing, before the play leaves the list (3b fix 1, H6)
    let plays = include_str!("plays.rs").replace("\r\n", "\n");
    assert!(plays.contains("ev.version = crate::media_cmds::end_now(st, a.id);\n    st.plays.remove(a.id);"));
    assert!(plays.contains("pub version: Option<u64>,"), "an end carries a version only when it cleared the record");
    assert!(media.contains("pub fn end_now(st: &AppState, id: u64) -> Option<u64> {"));
}

/// 3b fix 1 (H6): the rule of the end's version. A normal end clears the
/// record and reports the version of that clearing (the record is `None`
/// at it). In the interleaving `remove(A) → begin(B) → end_now(A)` — a
/// switch that gave up waiting for A's end, so B's start found the list
/// without A and put B's record in place — A's end clears nothing and
/// reports no version: B's record and version stay as they are, and the
/// page's snapshot of B at that version is still applied (it was dropped
/// before, because A's end borrowed B's version).
#[test]
fn h6_an_end_that_clears_nothing_carries_no_version() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    media_cmds::begin_now(&st, 1, "A", "file", r"\\.\pipe\a", None, Some(1));
    let a = st.now.lock().unwrap().snapshot();
    assert_eq!(media_cmds::end_now(&st, 1), Some(a.version + 1), "the clearing is its own version");
    let none = st.now.lock().unwrap().snapshot();
    assert!(none.now.is_none() && none.version == a.version + 1);
    // the race: B's record is in place before A's end reaches the record
    media_cmds::begin_now(&st, 2, "A", "file", r"\\.\pipe\a", None, Some(1));
    media_cmds::begin_now(&st, 3, "B", "file", r"\\.\pipe\b", None, Some(2));
    let b = st.now.lock().unwrap().snapshot();
    assert_eq!(media_cmds::end_now(&st, 2), None, "A's end cleared nothing: no version to report");
    let after = st.now.lock().unwrap().snapshot();
    assert_eq!((after.version, after.now.as_ref().map(|n| n.id)), (b.version, Some(3)), "B's record and version are untouched");
    // a play ended twice, or never recorded: nothing, no version
    assert_eq!(media_cmds::end_now(&st, 2), None);
    assert_eq!(media_cmds::end_now(&st, 42), None);
    // the event the page gets says `version: null` then
    let ev = plays::PlaybackEnded { play_id: 2, version: None, ..Default::default() };
    assert_eq!(serde_json::to_value(&ev).unwrap().get("version"), Some(&serde_json::Value::Null));
    assert_eq!(media_cmds::end_now(&st, 3), Some(b.version + 1));
}

/// H6 through the real end path: A plays (the stand-in mpv), B's record
/// takes the slot before A's end reaches it, then A's player goes away. The
/// follower ends A through `plays::end`; the event names A and carries no
/// version; B's record and version are as they were.
#[test]
fn h6_a_late_end_through_the_real_path_leaves_the_next_record_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, events) = app(tmp.path());
    let db = st.db().unwrap();
    let (_w, file_a, path_a, _key) = local_episode(&db, &tmp.path().join("lib"), 1);
    play(&st, &db, file_a);
    let a = testkit::mpv_for(&path_a.to_string_lossy());
    let s_a = st.now.lock().unwrap().snapshot();
    let a_id = s_a.now.as_ref().map(|n| n.id).unwrap();
    // B's start got here first (its switch gave up waiting for A): B's record is in place
    media_cmds::begin_now(&st, a_id + 1000, "B", "file", r"\\.\pipe\b", None, Some(5));
    let s_b = st.now.lock().unwrap().snapshot();
    // A's mpv is gone: the follower ends A like any other end
    a.hang_up();
    wait("A's end is reported", 15.0, || events.lock().unwrap().iter().any(|(n, _)| n == "playback-ended"));
    let ended = events.lock().unwrap().iter().find(|(n, _)| n == "playback-ended").map(|(_, p)| p.clone()).unwrap();
    assert_eq!(ended["play_id"].as_u64(), Some(a_id));
    assert_eq!(ended.get("version"), Some(&serde_json::Value::Null), "A's end must include a null version: {ended}");
    let after = st.now.lock().unwrap().snapshot();
    assert_eq!((after.version, after.now.as_ref().map(|n| n.id)), (s_b.version, Some(a_id + 1000)), "B's record and version are untouched");
    assert!(st.plays.all().is_empty(), "A left the list");
}

/// The 統計 commands' view over a real database: the shelf, the local
/// resume point and the member test, with no Trakt snapshot (nothing was
/// read) and no network.
#[test]
fn the_stats_view_reads_the_shelf_and_the_resume_points() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let (w, file, _path, _key) = local_episode(&db, &tmp.path().join("lib"), 1);
    store::set_shelf(&db, w, Some(store::Shelf::Watching)).unwrap();
    // a play stopped at 40 %
    let p = store::begin_play(&db, file).unwrap();
    store::save_play_progress(&db, &p.token, 560.0, Some(1400.0), Some(40.0)).unwrap();
    store::end_play(&db, &p.token, Some(40.0)).unwrap();
    let v = stats_cmds::stats_view_of(&st, &db, Range::Season, Scope::Shelf).unwrap();
    assert_eq!(v.dashboard.sync.state, "not_logged_in");
    assert_eq!(v.dashboard.watching, 1);
    assert_eq!(v.dashboard.progress.len(), 1);
    assert!(!v.dashboard.progress[0].counted, "no mapping yet: listed, not counted");
    assert_eq!(v.dashboard.resume.len(), 1);
    assert_eq!((v.dashboard.resume[0].episode, v.dashboard.resume[0].percent), (Some(4), 40.0));
    assert_eq!(v.dashboard.range, Range::Season);
    assert!(!v.member, "no member login (3b + 3c: member mode decides, not a bare token)");
    assert_eq!(v.moviehub_url, "https://yohaneowo.com/moviehub");
    // the JSON the page gets names every card
    let json = serde_json::to_value(&v).unwrap();
    for key in ["episodes", "watching", "want", "finished", "pending_sync", "unmapped", "resume", "bars", "progress", "stalled", "ratings", "sync"] {
        assert!(json["dashboard"].get(key).is_some(), "{key}");
    }
}

/// The data folder for a real-machine run of the 統計 page (run by hand:
/// `ANIME_DESKTOP_3B_SEED=<folder>`): a shelf with works in every state the
/// page shows, a made-up Trakt snapshot for a made-up account (nothing of
/// the owner's; the app started on it never reaches Trakt, there is no
/// token), a local resume point on a dummy file inside the folder, and —
/// with `ANIME_DESKTOP_3B_SECRET_SERVICE` — a made-up device token in the
/// Credential Manager store the app started with the same
/// `ANIME_DESKTOP_DATA_DIR` and `ANIME_DESKTOP_SECRET_SERVICE` reads
/// (3b + 3c: the one rule, `state::secret_service_for` — always under
/// `anime-desktop-test.`, never the owner's). Since 3c the token alone makes
/// the 會員 page say logged in but not confirmed; the 統計 page's member
/// button needs a login against an admin (a stand-in) whose `/me` answers.
#[test]
#[ignore = "makes the data folder for a real-machine run; run by hand"]
fn seed_a_data_folder_for_the_real_machine_run() {
    use anime_core::stats::{Activities, HistoryItem, ItemKey, RatingItem, RatingKey, Snapshot};
    use chrono::{Duration as D, Timelike, Utc};
    let dir = std::path::PathBuf::from(std::env::var("ANIME_DESKTOP_3B_SEED").expect("ANIME_DESKTOP_3B_SEED"));
    std::fs::create_dir_all(&dir).unwrap();
    let service = std::env::var("ANIME_DESKTOP_3B_SECRET_SERVICE").ok();
    let secrets: Arc<dyn anime_core::secrets::SecretStore> = if let Some(explicit) = &service {
        let name = crate::state::secret_service_for(Some(&dir), Some(explicit)).unwrap();
        assert!(name.starts_with(anime_core::secrets::TEST_SERVICE_PREFIX), "{name}");
        Arc::new(anime_core::secrets::CredentialManager::new(&name))
    } else {
        Arc::new(anime_core::secrets::MemoryStore::default())
    };
    let st = AppState::with(dir.clone(), testkit::offline, secrets).unwrap();
    let db = st.db().unwrap();
    let now = Utc::now();
    // `days` ago at `hour` UTC
    let ago = |days: i64, hour: u32| now - D::days(days) - D::hours(now.hour() as i64) + D::hours(hour as i64);
    let mapping = |kind: &str, trakt_id: u64, aired: Vec<u32>, status: &str| -> store::MappingRow {
        serde_json::from_value(serde_json::json!({"status": status, "kind": kind, "trakt_id": trakt_id, "trakt_slug": "", "trakt_title": format!("trakt {trakt_id}"), "season": 1, "episode_start": 1,
            "trakt_season_eps": 12, "trakt_aired": aired, "airing": true, "source": "seed", "reasons": [], "candidates": {}, "updated_at": anime_core::db::now(), "version": 1, "air_status": "airing"})).unwrap()
    };
    let mut history: Vec<HistoryItem> = vec![];
    let mut ratings = vec![];
    let ep = |history: &mut Vec<HistoryItem>, show: u64, title: &str, number: u32, days: i64, hour: u32| {
        let id = history.len() as u64 + 1;
        history.push(HistoryItem { id, watched_at: ago(days, hour), key: ItemKey::Episode { show, season: 1, number }, title: title.into() });
    };
    let progress =
        |work: i64, e: u32, pct: f32, days: i64| store::add_event(&db, work, e, anime_core::model::EpisodeEvent::Progress(pct), Some(ago(days, 22).to_rfc3339())).unwrap();
    // A: 在看, mapped, Trakt has 1–5, the app recorded 1–6 (episode 6 waits), 9 aired → 4 behind; a resume point on episode 7
    let a = store::upsert_work(&db, &NewWork { bgm_id: Some(511936), name: "ロメリア戦記".into(), name_cn: "罗梅莉亚战记".into(), eps: Some(12), ..Default::default() }).unwrap();
    store::set_shelf(&db, a, Some(store::Shelf::Watching)).unwrap();
    store::save_mapping(&db, a, &mapping("show", 900001, (1..=9).collect(), "auto")).unwrap();
    for e in 1..=6 {
        progress(a, e, 95.0, 40 - e as i64 * 6);
    }
    for e in 1..=5 {
        ep(&mut history, 900001, "Romelia Senki", e, 40 - e as i64 * 6, 14);
    }
    let lib = dir.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let path = lib.join("[G] 罗梅莉亚战记 - 07 [1080p].mkv");
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let folder = store::add_folder(&db, &lib.to_string_lossy(), Some(a)).unwrap();
    let f7 = store::upsert_file(&db, folder, &path.to_string_lossy(), 4096, Some(7), &serde_json::json!({})).unwrap();
    let p = store::begin_play(&db, f7).unwrap();
    store::save_play_progress(&db, &p.token, 750.0, Some(1420.0), Some(52.8)).unwrap();
    store::end_play(&db, &p.token, Some(52.8)).unwrap();
    // B: 在看, caught up (8 aired, 8 watched), episode 3 watched twice
    let b = store::upsert_work(&db, &NewWork { bgm_id: Some(400002), name: "テストB".into(), name_cn: "測試作品 B".into(), eps: Some(12), ..Default::default() }).unwrap();
    store::set_shelf(&db, b, Some(store::Shelf::Watching)).unwrap();
    store::save_mapping(&db, b, &mapping("show", 900002, (1..=8).collect(), "manual")).unwrap();
    for e in 1..=8 {
        ep(&mut history, 900002, "Test B", e, 50 - e as i64 * 6, 13);
        progress(b, e, 96.0, 50 - e as i64 * 6);
    }
    ep(&mut history, 900002, "Test B", 3, 2, 20);
    // C: 在看, mapping uncertain, two episodes watched locally
    let c = store::upsert_work(&db, &NewWork { bgm_id: Some(400003), name: "テストC".into(), name_cn: "對照未定的作品 C".into(), eps: Some(12), ..Default::default() }).unwrap();
    store::set_shelf(&db, c, Some(store::Shelf::Watching)).unwrap();
    store::save_mapping(&db, c, &mapping("show", 900003, vec![], "uncertain")).unwrap();
    for e in 1..=2 {
        progress(c, e, 99.0, 10 - e as i64);
    }
    // D: 在看 but stalled: 5 of 24, the last one 31 days ago
    let d = store::upsert_work(&db, &NewWork { bgm_id: Some(400004), name: "テストD".into(), name_cn: "停滯的作品 D".into(), eps: Some(24), ..Default::default() }).unwrap();
    store::set_shelf(&db, d, Some(store::Shelf::Watching)).unwrap();
    store::save_mapping(&db, d, &mapping("show", 900004, (1..=24).collect(), "auto")).unwrap();
    for e in 1..=5 {
        ep(&mut history, 900004, "Test D", e, 36 - e as i64, 15);
    }
    // E: finished this season (12 of 12), rated 8; F: a movie, rated 9; both on 看過
    let e_ = store::upsert_work(&db, &NewWork { bgm_id: Some(400005), name: "テストE".into(), name_cn: "追完的作品 E".into(), eps: Some(12), ..Default::default() }).unwrap();
    store::set_shelf(&db, e_, Some(store::Shelf::Watched)).unwrap();
    store::save_mapping(&db, e_, &mapping("show", 900005, (1..=12).collect(), "auto")).unwrap();
    for e in 1..=12 {
        ep(&mut history, 900005, "Test E", e, 55 - e as i64 * 4, 12);
    }
    ratings.push(RatingItem { key: RatingKey::Season { show: 900005, season: 1 }, rating: 8, rated_at: ago(6, 23), title: "Test E".into() });
    let f = store::upsert_work(
        &db,
        &NewWork { bgm_id: Some(400006), name: "テスト映画F".into(), name_cn: "電影 F".into(), platform: "劇場版".into(), eps: Some(1), ..Default::default() },
    )
    .unwrap();
    store::set_shelf(&db, f, Some(store::Shelf::Watched)).unwrap();
    store::save_mapping(&db, f, &mapping("movie", 900006, vec![], "auto")).unwrap();
    let id = history.len() as u64 + 1;
    history.push(HistoryItem { id, watched_at: ago(12, 20), key: ItemKey::Movie { movie: 900006 }, title: "Film F".into() });
    ratings.push(RatingItem { key: RatingKey::Movie { movie: 900006 }, rating: 9, rated_at: ago(12, 21), title: "Film F".into() });
    // 想看
    for (i, name) in ["想看的作品 G", "想看的作品 H", "想看的作品 I"].iter().enumerate() {
        let w = store::upsert_work(&db, &NewWork { bgm_id: Some(400010 + i as i64), name: name.to_string(), eps: Some(12), ..Default::default() }).unwrap();
        store::set_shelf(&db, w, Some(store::Shelf::Want)).unwrap();
    }
    // plays of a show not on the shelf (the 全部 Trakt 歷史 scope), some last season, and ratings of others
    for e in 1..=24 {
        ep(&mut history, 700001, "Other Show", e, 100 - e as i64 * 4, 11);
    }
    for (show, rating, days) in [(700001u64, 7u8, 5i64), (700002, 8, 15), (700003, 6, 25), (700004, 10, 70)] {
        ratings.push(RatingItem { key: RatingKey::Season { show, season: 1 }, rating, rated_at: ago(days, 10), title: format!("show {show}") });
    }
    store::set_account(&db, Some(("test-account", "測試帳號"))).unwrap();
    anime_core::stats::save_snapshot(
        &db,
        &Snapshot { account: "test-account".into(), fetched_at: now - D::minutes(50), activities: Activities::default(), history, ratings, skipped: 1 },
    )
    .unwrap();
    // a made-up device token, in the test store only (3c's rule names it; never the owner's)
    if service.is_some() {
        seed_unconfirmed_member(&st, &db);
    }
    println!("seeded {}", dir.display());
}

fn seed_unconfirmed_member(st: &AppState, db: &Db) {
    use anime_core::danmaku::site;
    site::store_token(st.secrets.as_ref(), site::DEFAULT_BASE, "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG").unwrap();
    let status = crate::member_cmds::status_of(st, db, false).unwrap();
    assert!(status.logged_in);
    assert!(status.display_name.is_none() && status.member_trakt.is_none() && status.account.is_none());
}

#[test]
fn the_seed_token_logs_in_without_confirming_a_member() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    seed_unconfirmed_member(&st, &st.db().unwrap());
}

/// Removes what the seed put in the test Credential Manager store (the same
/// `ANIME_DESKTOP_3B_SEED` and `ANIME_DESKTOP_3B_SECRET_SERVICE` name it).
#[test]
#[ignore = "clean-up after a real-machine run; run by hand"]
fn remove_the_seeded_test_secret() {
    use anime_core::secrets::SecretStore;
    let dir = std::path::PathBuf::from(std::env::var("ANIME_DESKTOP_3B_SEED").expect("ANIME_DESKTOP_3B_SEED"));
    let explicit = std::env::var("ANIME_DESKTOP_3B_SECRET_SERVICE").expect("ANIME_DESKTOP_3B_SECRET_SERVICE");
    let service = crate::state::secret_service_for(Some(&dir), Some(&explicit)).unwrap();
    assert!(service.starts_with(anime_core::secrets::TEST_SERVICE_PREFIX), "{service}");
    anime_core::secrets::CredentialManager::new(&service).delete(&anime_core::danmaku::site::token_key(anime_core::danmaku::site::DEFAULT_BASE)).unwrap();
}
