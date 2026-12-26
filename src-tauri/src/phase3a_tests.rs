//! Phase 3a (owner 2026-11-29): the player inside the app's window, the
//! 正在播放 page's commands, and the seconds actually watched — through the
//! app's own code with the stand-in mpv (`crate::testkit`) and a host that
//! records what it is asked (`crate::embed::tests::Recorder`). Nothing
//! leaves the machine and no window opens.

use crate::danmaku_recheck_tests::local_episode;
use crate::embed::tests::Recorder;
use crate::embed::ViewRect;
use crate::media_cmds;
use crate::plays;
use crate::state::AppState;
use crate::testkit::{self, wait};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::store::{self, NewWork};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// An app with the recording host attached (as the real app has its child
/// window), and the events it emits.
fn app(dir: &std::path::Path) -> (AppState, Arc<Recorder>, Arc<Mutex<Vec<(String, serde_json::Value)>>>) {
    let st = testkit::app(dir);
    let rec = Recorder::at(1.5);
    st.embed.attach(Box::new(rec.clone()));
    let events: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::default();
    let e = events.clone();
    st.set_events(move |name, payload| e.lock().unwrap().push((name.to_string(), payload)));
    (st, rec, events)
}

/// A second local episode of the same work (another file).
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

fn names(events: &Mutex<Vec<(String, serde_json::Value)>>) -> Vec<String> {
    events.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
}

/// mpv is started inside the app's window: with the host's handle
/// (`--wid`) and in the app's job object, a local file too (it has no
/// window of its own to stay open in). The page's video area places the
/// host at the window's scale; the page's own record knows the work and
/// the episode.
#[test]
fn the_player_is_started_inside_the_apps_window() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, rec, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let (w, file, path, _key) = local_episode(&db, &tmp.path().join("lib"), 1);
    let r = play(&st, &db, file);
    assert!(!r.already());
    let mpv = testkit::mpv_for(&path.to_string_lossy());
    assert_eq!(mpv.wid, Some(0x5151), "started with --wid on the host");
    assert!(mpv.contain, "in the app's job object");
    let now = st.now.lock().unwrap().clone().unwrap();
    assert_eq!((now.work_id, now.episode), (Some(w), Some(4)));
    assert!(!now.fullscreen && !now.paused);
    // the page says where its video area is: the host goes there, in device pixels
    assert!(st.embed.set_view(Some(ViewRect { x: 16.0, y: 100.0, w: 800.0, h: 450.0 }), 1));
    assert_eq!(rec.placed.lock().unwrap().last().map(|d| (d.x, d.y, d.w, d.h)), Some((24, 150, 1200, 675)));
    // what mpv reports reaches the page's record
    mpv.say(r#"{"event":"property-change","name":"duration","data":1420.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":65.0}"#);
    mpv.say(r#"{"event":"property-change","name":"pause","data":true}"#);
    wait("the page's record follows mpv", 5.0, || st.now.lock().unwrap().as_ref().is_some_and(|n| n.paused && n.position == Some(65.0) && n.duration == Some(1420.0)));
    // the app closes: the file's player is closed too (it is inside the app)
    plays::end_all_at_exit(&st);
    assert!(mpv.player.gone(), "an embedded player does not outlive the app");
    assert!(st.plays.all().is_empty());
}

/// One video area: starting another video ends the one playing (its mpv
/// quits, its progress is recorded like any end), and the new one plays.
/// Pressing 播放 for what already plays starts nothing: the app's window
/// comes to the front and the page goes to 正在播放.
#[test]
fn starting_another_video_ends_the_first_and_play_again_shows_the_page() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, rec, events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (w, file_a, path_a, _key) = local_episode(&db, &lib, 1);
    let (file_b, path_b) = another_episode(&db, &lib);
    play(&st, &db, file_a);
    let a_id = st.plays.all()[0].id;
    let a = testkit::mpv_for(&path_a.to_string_lossy());
    a.say(r#"{"event":"property-change","name":"percent-pos","data":85.0}"#);
    a.say(r#"{"event":"property-change","name":"time-pos","data":1200.0}"#);
    wait("A's progress reached the app", 5.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(1200.0));
    // 播放 again for A: nothing new, the window to the front, the page to 正在播放
    let again = play(&st, &db, file_a);
    assert!(again.already() && again.raised());
    assert_eq!(*rec.focused.lock().unwrap(), 1);
    assert!(names(&events).contains(&"show-now-playing".to_string()));
    assert_eq!(st.plays.all().len(), 1);
    // B starts: A is asked to quit and ends with its 85 %
    let r = play(&st, &db, file_b);
    assert!(!r.already());
    // (the stand-in does not exit on quit by itself, so the end of A may ask it once more while it is being closed)
    assert!(a.quits.load(std::sync::atomic::Ordering::SeqCst) >= 1, "A's mpv was asked to quit");
    let b = testkit::mpv_for(&path_b.to_string_lossy());
    assert_ne!(a.pipe, b.pipe);
    wait("A's end is recorded", 10.0, || !store::events(&db, w).unwrap().is_empty());
    assert!(store::watched_episodes(&db, w).unwrap().contains(&4), "A (episode 4) at 85 %: watched");
    let plays_now = st.plays.all();
    assert_eq!(plays_now.len(), 1);
    assert_eq!(plays_now[0].file_id, Some(file_b));
    assert_eq!(st.now.lock().unwrap().as_ref().and_then(|n| n.episode), Some(5), "the page shows B");
    // (fix 1, H3: the event comes after A's Trakt preview, and names A)
    wait("the page was told A ended", 10.0, || names(&events).contains(&"playback-ended".to_string()));
    let ended = events.lock().unwrap().iter().find(|(n, _)| n == "playback-ended").map(|(_, p)| p.clone()).unwrap();
    assert_eq!(ended["play_id"].as_u64(), Some(a_id), "{ended}");
    plays::end_all_at_exit(&st);
    assert!(a.player.gone() && b.player.gone());
}

/// Full screen: mpv's `fullscreen` property (its OSC button, `f`, a
/// double-click) puts the app's window into full screen, once per change,
/// and the page is told; the page's own button sets mpv's property and the
/// window at once; the video ending brings the window back.
#[test]
fn the_window_follows_mpvs_fullscreen_and_comes_back_when_the_video_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, rec, events) = app(tmp.path());
    let db = st.db().unwrap();
    let (_w, file, path, _key) = local_episode(&db, &tmp.path().join("lib"), 1);
    play(&st, &db, file);
    let mpv = testkit::mpv_for(&path.to_string_lossy());
    mpv.say(r#"{"event":"property-change","name":"fullscreen","data":false}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":1.0}"#);
    wait("the initial fullscreen report was processed", 5.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(1.0));
    assert!(rec.fullscreen.lock().unwrap().is_empty(), "false at the start: nothing to change");
    let fs_events = || events.lock().unwrap().iter().filter(|(n, _)| n == "player-fullscreen").map(|(_, p)| p.clone()).collect::<Vec<_>>();
    mpv.say(r#"{"event":"property-change","name":"fullscreen","data":true}"#);
    wait("the page was told the window went full-screen", 5.0, || !fs_events().is_empty());
    assert_eq!(*rec.fullscreen.lock().unwrap(), vec![true]);
    assert!(st.embed.is_fullscreen());
    assert!(st.now.lock().unwrap().as_ref().unwrap().fullscreen);
    assert_eq!(fs_events(), vec![serde_json::json!(true)]);
    mpv.say(r#"{"event":"property-change","name":"fullscreen","data":true}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":2.0}"#);
    wait("the repeated fullscreen report was processed", 5.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(2.0));
    assert_eq!(*rec.fullscreen.lock().unwrap(), vec![true], "said again: nothing more");
    // the page's button: mpv's property is set, the window at once
    assert!(!media_cmds::player_fullscreen_of(&st, false));
    assert_eq!(*rec.fullscreen.lock().unwrap(), vec![true, false]);
    assert!(!mpv.sent(r#"["set_property","fullscreen",false]"#).is_empty(), "mpv's own property follows the page's button");
    assert_eq!(fs_events(), vec![serde_json::json!(true), serde_json::json!(false)]);
    // full-screen again, then the video ends: the window comes back
    assert!(media_cmds::player_fullscreen_of(&st, true));
    assert!(st.embed.is_fullscreen());
    mpv.say(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#);
    wait("the play ended", 10.0, || st.plays.all().is_empty());
    wait("the window is back", 5.0, || !st.embed.is_fullscreen());
    assert_eq!(*rec.fullscreen.lock().unwrap(), vec![true, false, true, false]);
    assert_eq!(fs_events().last(), Some(&serde_json::json!(false)));
}

/// 停止播放 asks mpv to quit; the play then ends the way it does when mpv
/// is closed: its last progress is recorded, the page is told.
#[test]
fn stop_asks_mpv_to_quit_and_the_play_ends_as_usual() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _rec, events) = app(tmp.path());
    let db = st.db().unwrap();
    let (w, file, path, _key) = local_episode(&db, &tmp.path().join("lib"), 1);
    assert!(!media_cmds::player_stop_of(&st), "nothing played");
    play(&st, &db, file);
    let mpv = testkit::mpv_for(&path.to_string_lossy());
    mpv.say(r#"{"event":"property-change","name":"percent-pos","data":42.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":600.0}"#);
    wait("the progress report reached the app", 5.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(600.0));
    assert!(media_cmds::player_stop_of(&st));
    // Closing the still-running stand-in after end-file can send a second quit.
    wait("mpv was asked to quit", 5.0, || mpv.quits.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    wait("the play ended", 10.0, || st.plays.all().is_empty());
    assert!(st.now.lock().unwrap().is_none());
    let ev = store::events(&db, w).unwrap();
    assert_eq!(ev.len(), 1, "progress recorded: {ev:?}");
    assert!(!store::watched_episodes(&db, w).unwrap().contains(&4), "42 %: not watched");
    wait("the page was told playback ended", 10.0, || names(&events).contains(&"playback-ended".to_string()));
    assert!(mpv.player.gone());
}

/// The seconds actually watched travel with the play: the position moving
/// forward while playing counts, paused time and seeks do not, and the
/// play's final entry in the journal carries the total.
#[test]
fn watched_seconds_reach_the_plays_journal_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _rec, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let (_w, file, path, _key) = local_episode(&db, &tmp.path().join("lib"), 1);
    play(&st, &db, file);
    let token = st.plays.all()[0].token.clone();
    let mpv = testkit::mpv_for(&path.to_string_lossy());
    let pos = |t: f64| mpv.say(&format!(r#"{{"event":"property-change","name":"time-pos","data":{t}}}"#));
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    pos(100.0);
    pos(100.5);
    pos(101.0); // 1.0 watched
    mpv.say(r#"{"event":"property-change","name":"pause","data":true}"#);
    pos(101.0);
    mpv.say(r#"{"event":"property-change","name":"pause","data":false}"#);
    pos(101.5); // 1.5
                // a seek as mpv reports it: the target, then where it landed
    mpv.say(r#"{"event":"seek"}"#);
    pos(699.5); // a jump: nothing
    mpv.say(r#"{"event":"playback-restart"}"#);
    pos(700.0); // the landing: nothing
    pos(700.5); // 2.0
    pos(701.0); // 2.5
    mpv.say(r#"{"event":"property-change","name":"percent-pos","data":50.0}"#);
    // a Trakt write session holds the app: the end stays in the journal, where its total can be read
    let session = crate::fix4_tests::trakt_send(&st);
    mpv.say(r#"{"event":"end-file","reason":"quit","playlist_entry_id":1}"#);
    wait("the play ended into the journal", 10.0, || st.plays.all().is_empty());
    let entry = st.journal().read(&token).expect("the final entry waits in the journal");
    assert!(entry.ended);
    assert!((entry.sample.watched_sec - 2.5).abs() < 1e-6, "{:?}", entry.sample);
    assert_eq!(entry.sample.position, Some(701.0));
    crate::fix4_tests::end_send(session);
    plays::apply_pending(&st);
    assert!(st.journal().all().is_empty(), "given to SQLite once the session is over");
    // and lands in watch_time (schema version 2) with the work and episode the play started for
    let rows = anime_core::watch::rows(&db).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let uid = store::work(&db, _w).unwrap().uid;
    assert_eq!((rows[0].kind.as_str(), rows[0].work_uid.as_deref(), rows[0].episode, rows[0].file_id), ("file", Some(uid.as_str()), Some(4), Some(file)));
    assert!((rows[0].watched_sec - 2.5).abs() < 1e-6);
    assert_eq!((rows[0].position_sec, rows[0].duration_sec), (Some(701.0), Some(1400.0)));
    assert!((anime_core::watch::total(&db, &uid, 4).unwrap() - 2.5).abs() < 1e-6);
}

/// The three commands of the 正在播放 page are registered.
#[test]
fn the_player_commands_are_there() {
    let main = include_str!("main.rs");
    for c in ["media_cmds::player_view,", "media_cmds::player_stop,", "media_cmds::player_fullscreen,"] {
        assert!(main.contains(c), "{c}");
    }
    // the host is made in the window's set-up, on the main thread, and attached to the state
    assert!(main.contains("embed::win::create_host(") && main.contains("st.embed.attach("));
}
