//! The app's side of the control bar with the stand-in mpv in `crate::testkit`. The
//! bar's messages arrive as `client-message` lines on the IPC connection
//! the app follows, and what the app tells the bar is read from the
//! commands the stand-in received. Nothing leaves the machine (the danmaku
//! proxy is the stand-in on 127.0.0.1 of `danmaku_fix_tests`), no window opens.

use crate::danmaku_fix_tests::{use_proxy, Proxy};
use crate::danmaku_recheck_tests::{local_episode, wait_loaded};
use crate::embed::testing::Recorder;
use crate::media_cmds;
use crate::osc;
use crate::plays;
use crate::state::AppState;
use crate::testkit::{self, wait, FakeMpv};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::media::{self, BtState};
use anime_core::store::{self, NewWork};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) type Events = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

/// An app with the recording host (the player is embedded, as in the real
/// app), and the events it emits.
pub(crate) fn app(dir: &std::path::Path) -> (AppState, Events) {
    let st = testkit::app(dir);
    st.embed.attach(Box::new(Recorder::at(1.0)));
    let events: Events = Arc::default();
    let e = events.clone();
    st.set_events(move |name, payload| e.lock().unwrap().push((name.to_string(), payload)));
    (st, events)
}

/// Another local episode of the work `local_episode` made (Bangumi 7, 12 episodes).
pub(crate) fn episode_file(db: &Db, dir: &std::path::Path, ep: u32) -> (i64, std::path::PathBuf) {
    let (_, file, path) = testkit::episode(db, dir, ep, ep as u8);
    (file, path)
}

/// A finished episode in the cache (what a BT play left), of the same work.
fn cached_episode(st: &AppState, db: &Db, w: i64, ep: u32) -> (i64, std::path::PathBuf) {
    let hash = format!("{:040x}", 0x5151u128 + ep as u128);
    testkit::cached_with_data(st, db, w, ep, &hash, &[7; 8192])
}

pub(crate) fn play(st: &AppState, db: &Db, file: i64) {
    let _adm = gate::admit_media(db, Duration::from_secs(5)).unwrap();
    assert!(!media_cmds::play_local(st, db, file).unwrap().already());
}

/// The bar says something (a `client-message` on the follower's connection).
pub(crate) fn bar(mpv: &FakeMpv, args: &[&str]) {
    mpv.say(&serde_json::json!({"event": "client-message", "args": args}).to_string());
}

fn commands<T>(mpv: &FakeMpv, select: impl Fn(&[serde_json::Value]) -> Option<T>) -> Vec<T> {
    mpv.commands
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, c)| {
            let v: serde_json::Value = serde_json::from_str(c).ok()?;
            select(v["command"].as_array()?)
        })
        .collect()
}

/// The states the app told this bar so far (`aniwhale-state`), oldest first.
pub(crate) fn states(mpv: &FakeMpv) -> Vec<serde_json::Value> {
    commands(mpv, |cmd| {
        if cmd.first()?.as_str()? != "script-message-to" || cmd.get(1)?.as_str()? != "aniwhale" || cmd.get(2)?.as_str()? != "aniwhale-state" {
            return None;
        }
        serde_json::from_str(cmd.get(3)?.as_str()?).ok()
    })
}

pub(crate) fn last_state(mpv: &FakeMpv) -> serde_json::Value {
    states(mpv).pop().expect("a state was pushed")
}

/// What the app said on the video (`show-text`).
pub(crate) fn said(mpv: &FakeMpv) -> Vec<String> {
    commands(mpv, |cmd| {
        if cmd.first()?.as_str()? != "show-text" {
            return None;
        }
        cmd.get(1)?.as_str().map(String::from)
    })
}

/// The stand-in mpv of the play of `key`, once that play is in the list (a
/// switch ends the play before it, which takes a moment under a loaded run).
pub(crate) fn player_of(st: &AppState, key: plays::Key, file: &std::path::Path) -> FakeMpv {
    wait("the play starts", 30.0, || st.plays.all().iter().any(|a| a.key() == Some(key)));
    testkit::mpv_for(&file.to_string_lossy())
}

pub(crate) fn names(events: &Events) -> Vec<String> {
    events.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
}

fn ep(state: &serde_json::Value, n: u32) -> serde_json::Value {
    state["episodes"].as_array().unwrap().iter().find(|e| e["ep"] == n).cloned().unwrap_or_else(|| panic!("episode {n} in {state}"))
}

/// mpv is started with the app's own configuration folder (the bar's
/// script, nothing of the user's); when the bar says it is ready, the app
/// tells it the state: the episodes of the work with their sources, the
/// one playing, the next one, the danmaku, the style, the upscale choice.
#[test]
fn the_bar_is_told_the_state_when_it_is_ready() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (w, file_a, path_a, _key) = local_episode(&db, &lib, 1);
    episode_file(&db, &lib, 5);
    cached_episode(&st, &db, w, 6);
    play(&st, &db, file_a);
    let mpv = testkit::mpv_for(&path_a.to_string_lossy());
    assert_eq!(mpv.config_dir, osc::config_dir(), "started with --config-dir on the app's folder");
    if let Some(dir) = &mpv.config_dir {
        assert!(dir.join("scripts").join("aniwhale.lua").is_file());
    }
    wait("the initial danmaku state reaches the bar", 10.0, || states(&mpv).iter().any(|s| s["danmaku"]["state"] == "unconfigured"));
    let before = states(&mpv).len();
    bar(&mpv, &["aniwhale-ready"]);
    wait("ready prompts a fresh state", 5.0, || states(&mpv).len() > before);
    let s = last_state(&mpv);
    assert_eq!(s["episode"], 4);
    assert_eq!(s["next"], 5, "episode 5 has a local file");
    assert_eq!(s["episodes"].as_array().unwrap().len(), 12, "the work's 12 episodes");
    assert_eq!((ep(&s, 4)["playing"].as_bool(), ep(&s, 4)["source"].as_bool()), (Some(true), Some(true)));
    assert_eq!((ep(&s, 5)["playing"].as_bool(), ep(&s, 5)["source"].as_bool()), (Some(false), Some(true)));
    assert_eq!(ep(&s, 6)["source"], true, "a cache item is a source");
    assert_eq!(ep(&s, 7)["source"], false);
    assert_eq!(ep(&s, 4)["watched"], false);
    assert_eq!(s["upscale"], "off", "the default");
    assert_eq!(s["style"]["opacity"], 0.8);
    assert_eq!(s["style"]["font_size"], 48);
    // no danmaku proxy configured: nothing to switch, and the bar is told so
    assert_eq!(s["danmaku"]["state"], "unconfigured");
    assert_eq!(s["danmaku"]["available"], false);
    assert_eq!(st.now.lock().unwrap().as_ref().unwrap().title, s["title"].as_str().unwrap());
    plays::end_all_at_exit(&st);
}

#[test]
fn sparse_episode_numbers_cannot_expand_the_menu_past_selectable_episodes() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (work, _, _, _) = local_episode(&db, &lib, 1);
    episode_file(&db, &lib, osc::MAX_EPISODE);
    cached_episode(&st, &db, work, osc::MAX_EPISODE + 1);
    let menu = osc::episodes_of(&db, work, Some(osc::MAX_EPISODE + 2)).unwrap();
    assert_eq!(menu.len(), osc::MAX_EPISODE as usize);
    assert!(menu.last().unwrap().source);
    assert_eq!(osc::next_of(&menu, Some(osc::MAX_EPISODE - 1)), Some(osc::MAX_EPISODE));
    assert_eq!(osc::next_of(&menu, Some(osc::MAX_EPISODE)), None);
    assert_eq!(osc::next_of(&menu, Some(u32::MAX)), None);
}

#[test]
fn a_dequeued_episode_request_cannot_switch_away_from_a_new_page_play() {
    for args in [vec!["aniwhale-next".to_owned()], vec!["aniwhale-play-episode".to_owned(), "5".to_owned()]] {
        let tmp = tempfile::tempdir().unwrap();
        let (st, _) = app(tmp.path());
        let db = st.db().unwrap();
        let lib = tmp.path().join("lib");
        let (_, a, _, _) = local_episode(&db, &lib, 1);
        episode_file(&db, &lib, 5);
        let (b, _) = episode_file(&db, &lib, 6);
        play(&st, &db, a);
        let id = st.now.lock().unwrap().as_ref().unwrap().id;
        let admission = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        let rx = st.bar_workers.next_episode_admission();
        let old_bar = osc::Bar::new(&st, id);
        assert_eq!(old_bar.on_message(&args), osc::Admitted::Queued);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), id);
        media_cmds::play_local(&st, &db, b).unwrap();
        drop(admission);
        assert!(old_bar.end(osc::WORKER_END_WAIT));
        let active = st.plays.all();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].file_id, Some(b), "{args:?} must leave the new play alone");
        plays::end_all_at_exit(&st);
    }
}

/// Run the shipped script in mpv's Lua interpreter, with no window or user configuration.
#[test]
#[ignore = "requires mpv with Lua on PATH"]
fn lua_bar_handles_scaled_windows_and_pending_menu_actions() {
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("osc-test.lua");
    let checks = r#"
state.osd_h, state.scale = 720, 2
for _, width in ipairs({636, 1199, 1200}) do
    state.osd_w = width
    state.render()
    assert((#state.buttons == 1) == (width < 1200), "wrong layout at " .. width)
end

local function ids()
    state.render()
    local out = {}
    for _, b in ipairs(state.buttons) do out[#out + 1] = b.id end
    table.sort(out)
    return table.concat(out, " ")
end
assert(ids() == "danmaku danmaku_settings episodes fullscreen mini next play speed upscale", ids())
-- another app's bar: the file's tracks, and none of the buttons it has no use for
apply_state('{"tracks":true,"hide":{"danmaku":true,"mini":true,"episodes":true}}')
assert(ids() == "audio fullscreen next play speed sub upscale", ids())
local tracks, chosen = {}, nil
local get_native, set_property = mp.get_property_native, mp.set_property
mp.get_property_native = function(p) if p == "track-list" then return tracks end return get_native(p) end
mp.set_property = function(p, v) chosen = p .. "=" .. v end
ACTIONS.audio()
assert(#state.menu.items == 1 and state.menu.items[1].disabled)
close_menu()
tracks = {
    { type = "audio", id = 1, lang = "ja", codec = "truehd", ["demux-channel-count"] = 8, selected = true },
    { type = "sub", id = 1, title = "繁體中文", lang = "zh", codec = "hdmv_pgs_subtitle" },
    { type = "sub", id = 2, codec = "ass", selected = true },
}
ACTIONS.audio()
assert(state.menu.items[1].hint == "TRUEHD 8 聲道" and state.menu.items[1].active)
ACTIONS.sub()
state.render()
assert(state.menu.items[1].hint == "zh · PGS" and state.menu.items[2].active and not state.menu.items[3].active)
menu_pick(1)
assert(chosen == "sid=1" and not state.menu)
ACTIONS.sub()
menu_pick(3)
assert(chosen == "sid=no")
-- two subtitles at once: only the main one is `sid`
tracks[2].selected, tracks[2]["main-selection"] = true, 1
tracks[3]["main-selection"] = 0
ACTIONS.sub()
assert(not state.menu.items[1].active and state.menu.items[2].active and not state.menu.items[3].active)
close_menu()
tracks[3].selected, tracks[3]["main-selection"] = false, nil
ACTIONS.sub()
assert(not state.menu.items[1].active and not state.menu.items[2].active and state.menu.items[3].active)
close_menu()
mp.get_property_native, mp.set_property = get_native, set_property
state.app = nil

local sent
mp.commandv = function(cmd, name) if cmd == "script-message" then sent = name end end
mp.set_property_bool("fullscreen", true)
assert(mp.get_property_bool("fullscreen"))
ACTIONS.mini()
assert(not mp.get_property_bool("fullscreen") and sent == "aniwhale-mini")

state.app = { style = { opacity = 0.8 } }
danmaku_menu("danmaku_settings")
menu_pick(1)
menu_pick(2)
assert(sent == "aniwhale-danmaku-style" and style().opacity == 0.8)
apply_state('{"style":{"opacity":0.3}}')
assert(state.menu.items[1].hint == "30%")

state.app.episodes = {}
for i = 1, 20 do state.app.episodes[i] = { ep = i, source = true } end
episodes_menu("episodes")
state.render()
local box = state.menu.item_boxes[1]
on_mouse_pos(nil, { x = box.x0 + 1, y = box.y0 + 1, hover = true })
assert(state.menu.sel == 1)
on_wheel(1)
state.render()
sent = nil
menu_select()
assert(not sent and not state.menu.hover and not state.menu.sel)
assert(io.open("passed", "w")):close()
"#;
    std::fs::write(&script, [include_str!("../mpv-config/scripts/aniwhale.lua"), checks].concat()).unwrap();
    std::fs::write(tmp.path().join("frame.ppm"), b"P6\n2 2\n255\n\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
    let output = std::process::Command::new("mpv")
        .current_dir(tmp.path())
        .args(["--no-config", "--load-scripts=no", "--vo=null", "--ao=null", "--script=osc-test.lua", "--frames=1", "--image-display-duration=0.1", "frame.ppm"])
        .output()
        .unwrap();
    assert!(output.status.success() && tmp.path().join("passed").exists(), "{output:?}");
}

/// 下一集: the bar asks, the app plays the next episode through the usual
/// flow — the one playing ends first (its progress recorded, 85 %: watched),
/// the next one starts and the new bar is told it plays episode 5 after a
/// watched episode 4; with no episode after it, the bar is told on the video
/// and nothing changes.
#[test]
fn next_plays_the_following_episode_through_the_usual_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (w, file_a, path_a, _key) = local_episode(&db, &lib, 1);
    let (file_b, path_b) = episode_file(&db, &lib, 5);
    play(&st, &db, file_a);
    let a_id = st.plays.all()[0].id;
    let a = testkit::mpv_for(&path_a.to_string_lossy());
    a.say(r#"{"event":"property-change","name":"percent-pos","data":85.0}"#);
    a.say(r#"{"event":"property-change","name":"time-pos","data":1200.0}"#);
    std::thread::sleep(Duration::from_millis(200));
    bar(&a, &["aniwhale-next"]);
    let b = player_of(&st, plays::Key::File(file_b), &path_b);
    assert_ne!(a.pipe, b.pipe);
    wait("A was asked to quit", 5.0, || a.quits.load(Ordering::SeqCst) >= 1);
    wait("A's end is recorded", 10.0, || !store::events(&db, w).unwrap().is_empty());
    assert!(store::watched_episodes(&db, w).unwrap().contains(&4), "episode 4 at 85 %: watched");
    wait("B is the one play", 10.0, || {
        let p = st.plays.all();
        p.len() == 1 && p[0].file_id == Some(file_b)
    });
    assert_eq!(st.now.lock().unwrap().as_ref().and_then(|n| n.episode), Some(5));
    wait("the page was told", 5.0, || names(&events).contains(&"now-playing".to_string()));
    assert!(a.player.gone(), "A's player is closed");
    // the new bar: episode 5, episode 4 watched, nothing after (episode 6 has no source)
    bar(&b, &["aniwhale-ready"]);
    wait("B's bar has its state", 5.0, || !states(&b).is_empty());
    let s = last_state(&b);
    assert_eq!(s["episode"], 5);
    assert!(s["next"].is_null(), "{s}");
    assert_eq!(ep(&s, 4)["watched"], true);
    assert_eq!(ep(&s, 5)["playing"], true);
    bar(&b, &["aniwhale-next"]);
    wait("told on the video", 5.0, || said(&b).iter().any(|t| t.contains("沒有下一集")));
    assert_eq!(st.plays.all().len(), 1);
    assert_eq!(st.plays.all()[0].file_id, Some(file_b));
    assert_ne!(st.plays.all()[0].id, a_id);
    plays::end_all_at_exit(&st);
}

/// 選集: an episode with a local file plays like 播放 on the page; one whose
/// only source is a finished cache item plays from the cache; one without a
/// source, or a message that is not an episode, is answered on the video
/// and changes nothing.
#[test]
fn picking_an_episode_plays_its_source_and_one_without_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (w, file_a, path_a, _key) = local_episode(&db, &lib, 1);
    let (item6, cache_path) = cached_episode(&st, &db, w, 6);
    play(&st, &db, file_a);
    let a = testkit::mpv_for(&path_a.to_string_lossy());
    bar(&a, &["aniwhale-play-episode", "9"]);
    wait("no source: said on the video", 5.0, || said(&a).iter().any(|t| t.contains("第 9 集沒有來源")));
    bar(&a, &["aniwhale-play-episode", "x"]);
    wait("not a number: said on the video", 5.0, || said(&a).iter().any(|t| t.contains("不是集數")));
    assert_eq!(st.plays.all().len(), 1);
    assert_eq!(st.plays.all()[0].file_id, Some(file_a), "A still plays");
    bar(&a, &["aniwhale-play-episode", "6"]);
    let c = player_of(&st, plays::Key::Item(item6), &cache_path);
    wait("the cache item plays", 10.0, || {
        let p = st.plays.all();
        p.len() == 1 && p[0].item_id == Some(item6)
    });
    let now = st.now.lock().unwrap().clone().unwrap();
    assert_eq!((now.source, now.episode), ("cache", Some(6)));
    assert!(a.player.gone());
    assert!(!c.player.gone());
    // the lease on the cached file is this play's (the usual flow)
    assert_eq!(media::bt_item(&db, item6).unwrap().state, BtState::Complete);
    plays::end_all_at_exit(&st);
}

fn play_with_danmaku(st: &AppState, db: &Db, dir: &std::path::Path) -> (Proxy, FakeMpv, String) {
    let (_, file, path, key) = local_episode(db, &dir.join("lib"), 1);
    let proxy = use_proxy(st, db);
    play(st, db, file);
    let mpv = testkit::mpv_for(&path.to_string_lossy());
    mpv.loaded.store(true, Ordering::SeqCst);
    wait_loaded(st);
    (proxy, mpv, key)
}

/// 彈幕設定 on the bar: one value changes the one style setting 設定 → 彈幕
/// edits, the danmaku of the playing video are rendered again with it and
/// loaded in place of the old track (the old one removed), and the bar is
/// told the new value. A value the app does not know is refused on the
/// video. (While Trakt is written to, the admission refuses it like every
/// danmaku command; that gate has its own tests.)
#[test]
fn a_style_value_from_the_bar_is_saved_and_the_danmaku_rendered_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let (_proxy, mpv, _) = play_with_danmaku(&st, &db, tmp.path());
    let ass = st.now.lock().unwrap().as_ref().unwrap().ass.clone().unwrap();
    assert!(std::fs::read_to_string(&ass).unwrap().contains("&H33FFFFFF"), "opacity 0.8 → alpha 0x33");
    assert_eq!(mpv.sent("sub-add").len(), 1);
    wait("the bar knows they are loaded", 5.0, || states(&mpv).last().is_some_and(|s| s["danmaku"]["loaded"] == true && s["danmaku"]["available"] == true));
    bar(&mpv, &["aniwhale-danmaku-style", "opacity", "0.5"]);
    wait("the setting is saved", 5.0, || db.setting(media::S_DANMAKU_STYLE).unwrap().is_some_and(|s| s.contains("\"opacity\":0.5")));
    wait("the file is rendered again and loaded in place of the old track", 20.0, || mpv.sent("sub-remove").len() == 1 && mpv.sent("sub-add").len() == 2);
    assert!(std::fs::read_to_string(&ass).unwrap().contains("&H80FFFFFF"), "opacity 0.5 → alpha 0x80");
    wait("the bar is told the new value", 5.0, || states(&mpv).last().is_some_and(|s| s["style"]["opacity"] == 0.5 && s["danmaku"]["loaded"] == true));
    // the other values the menu offers
    bar(&mpv, &["aniwhale-danmaku-style", "font_size", "56"]);
    wait("font size", 5.0, || db.setting(media::S_DANMAKU_STYLE).unwrap().is_some_and(|s| s.contains("\"font_size\":56")));
    bar(&mpv, &["aniwhale-danmaku-style", "scroll_secs", "12"]);
    wait("scroll", 5.0, || db.setting(media::S_DANMAKU_STYLE).unwrap().is_some_and(|s| s.contains("\"scroll_secs\":12.0")));
    bar(&mpv, &["aniwhale-danmaku-style", "area", "0.5"]);
    wait("area", 5.0, || db.setting(media::S_DANMAKU_STYLE).unwrap().is_some_and(|s| s.contains("\"area\":0.5")));
    let saved: anime_core::danmaku::ass::Style = serde_json::from_str(&db.setting(media::S_DANMAKU_STYLE).unwrap().unwrap()).unwrap();
    assert_eq!((saved.opacity, saved.font_size, saved.scroll_secs, saved.area), (0.5, 56, 12.0, 0.5), "one setting, every value kept");
    // refused: an unknown value (said on the video, nothing saved)
    bar(&mpv, &["aniwhale-danmaku-style", "colour", "1"]);
    wait("unknown key", 5.0, || said(&mpv).iter().any(|t| t.contains("不認得的彈幕設定")));
    assert!(db.setting(media::S_DANMAKU_STYLE).unwrap().unwrap().contains("\"opacity\":0.5"), "unchanged");
    plays::end_all_at_exit(&st);
}

/// The bar's danmaku switch (and `d`): the video's own switch flips, the
/// loaded track is hidden or shown (with the smoothing filter), the row
/// remembers it and the bar is told; without danmaku data it says so.
#[test]
fn the_danmaku_switch_on_the_bar_hides_and_shows_them() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let (_proxy, mpv, key) = play_with_danmaku(&st, &db, tmp.path());
    assert_eq!(mpv.vf.lock().unwrap().len(), 1, "the smoothing filter while they show");
    bar(&mpv, &["aniwhale-danmaku-toggle"]);
    wait("hidden", 5.0, || !mpv.sent(r#"["set_property","secondary-sub-visibility",false]"#).is_empty() && !st.now.lock().unwrap().as_ref().unwrap().enabled);
    wait("the filter goes with them", 5.0, || mpv.vf.lock().unwrap().is_empty());
    assert!(!media::danmaku(&db, &key).unwrap().unwrap().enabled, "remembered for this video");
    wait("the bar is told", 5.0, || states(&mpv).last().is_some_and(|s| s["danmaku"]["enabled"] == false));
    let shown_before = mpv.sent(r#"["set_property","secondary-sub-visibility",true]"#).len();
    bar(&mpv, &["aniwhale-danmaku-toggle"]);
    wait("shown again", 5.0, || mpv.sent(r#"["set_property","secondary-sub-visibility",true]"#).len() > shown_before && st.now.lock().unwrap().as_ref().unwrap().enabled);
    wait("the filter is back", 5.0, || mpv.vf.lock().unwrap().len() == 1);
    wait("the bar is told", 5.0, || states(&mpv).last().is_some_and(|s| s["danmaku"]["enabled"] == true));
    plays::end_all_at_exit(&st);
    // a video without danmaku data: the switch does nothing but say so
    let tmp2 = tempfile::tempdir().unwrap();
    let (st2, _e) = app(tmp2.path());
    let db2 = st2.db().unwrap();
    let (_w2, file2, path2, _k2) = local_episode(&db2, &tmp2.path().join("lib"), 2);
    play(&st2, &db2, file2);
    let m2 = testkit::mpv_for(&path2.to_string_lossy());
    wait("looked up", 10.0, || st2.now.lock().unwrap().as_ref().is_some_and(|n| n.danmaku != "loading"));
    bar(&m2, &["aniwhale-danmaku-toggle"]);
    wait("said on the video", 5.0, || said(&m2).iter().any(|t| t.contains("還沒有彈幕資料")));
    plays::end_all_at_exit(&st2);
}

/// 超分辨率: the choice is remembered (one setting) and given to the bar of
/// the next play; a value the app does not know changes nothing. 小窗 tells
/// the page to show the corner box.
#[test]
fn the_upscale_choice_is_remembered_and_mini_tells_the_page() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (_w, file_a, path_a, _key) = local_episode(&db, &lib, 1);
    let (file_b, path_b) = episode_file(&db, &lib, 5);
    play(&st, &db, file_a);
    let a = testkit::mpv_for(&path_a.to_string_lossy());
    bar(&a, &["aniwhale-upscale", "high"]);
    wait("remembered", 5.0, || db.setting(osc::S_UPSCALE).unwrap().as_deref() == Some("high"));
    wait("the bar is told", 5.0, || states(&a).last().is_some_and(|s| s["upscale"] == "high"));
    bar(&a, &["aniwhale-upscale", "ultra"]);
    wait("refused", 5.0, || said(&a).iter().any(|t| t.contains("不認得的超分辨率")));
    assert_eq!(db.setting(osc::S_UPSCALE).unwrap().as_deref(), Some("high"));
    bar(&a, &["aniwhale-mini"]);
    wait("the page is told", 5.0, || names(&events).contains(&"show-mini".to_string()));
    // the next play starts with the choice
    bar(&a, &["aniwhale-play-episode", "5"]);
    let b = player_of(&st, plays::Key::File(file_b), &path_b);
    wait("B plays", 10.0, || st.plays.all().len() == 1 && st.plays.all()[0].file_id == Some(file_b));
    bar(&b, &["aniwhale-ready"]);
    wait("B's bar", 5.0, || !states(&b).is_empty());
    assert_eq!(last_state(&b)["upscale"], "high");
    bar(&b, &["aniwhale-upscale", "off"]);
    wait("off again", 5.0, || db.setting(osc::S_UPSCALE).unwrap().as_deref() == Some("off"));
    assert_eq!(osc::upscale_of(&db), "off");
    plays::end_all_at_exit(&st);
}

/// The follower of a play never waits for the bar's requests: a request
/// that takes long (playing an episode ends the current play, which the
/// follower itself reports) still lets the follower read on.
#[test]
fn the_follower_keeps_reading_while_a_request_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (_w, file_a, path_a, _key) = local_episode(&db, &lib, 1);
    let (file_b, path_b) = episode_file(&db, &lib, 5);
    play(&st, &db, file_a);
    let a = testkit::mpv_for(&path_a.to_string_lossy());
    bar(&a, &["aniwhale-play-episode", "5"]);
    // the switch ends A; A's own follower is what notices A's end (the quit)
    let b = player_of(&st, plays::Key::File(file_b), &path_b);
    wait("A ended and B plays", 10.0, || {
        let p = st.plays.all();
        p.len() == 1 && p[0].file_id == Some(file_b)
    });
    assert!(a.quits.load(Ordering::SeqCst) >= 1);
    // and B's bar gets its state (its follower is free)
    bar(&b, &["aniwhale-ready"]);
    wait("B's state", 5.0, || !states(&b).is_empty());
    assert_eq!(last_state(&b)["episode"], 5);
    plays::end_all_at_exit(&st);
}

/// Both followers forward bar messages and use the app's mpv configuration.
/// The style command shares its apply path with the bar.
#[test]
fn the_bar_is_wired_into_the_app() {
    let media = include_str!("media_cmds.rs").replace("\r\n", "\n");
    let body = |name: &str| media.split_once(&format!("fn {name}(")).unwrap().1.split_once("\n}\n").unwrap().0;
    for name in ["follow_play", "follow_bt"] {
        assert!(body(name).contains("follow_messages(&st, &a, &session)"), "{name}");
    }
    let messages = body("follow_messages");
    assert!(messages.contains("crate::osc::Bar::new(st, a.id)"));
    assert!(messages.contains("bar.on_message(m)"));
    assert!(!media.contains("crate::osc::on_message("), "do not spawn a thread per message");
    for name in ["start_bt", "play_cached", "play_local"] {
        assert!(body(name).contains("play_request(st,"), "{name}");
    }
    assert!(body("play_request").contains("config_dir: crate::osc::config_dir()"));
    assert!(body("set_danmaku_style").contains("apply_style(&state, &db, style)"));
}

/// Not a check: makes the data folder for a run of the real app on this
/// machine (the owner's data is never touched). Run by hand with
/// `ANIME_DESKTOP_OSC_SEED=<data folder>` and `ANIME_DESKTOP_OSC_LIB=<folder
/// holding the episodes>` (optionally `ANIME_DESKTOP_OSC_SITE=<danmaku site
/// base>`): the work (Bangumi 511936, 12 episodes), the folder scanned.
#[test]
#[ignore = "makes the data folder for a real-machine run; run by hand"]
fn seed_a_data_folder_for_the_real_machine_run() {
    let dir = std::path::PathBuf::from(std::env::var("ANIME_DESKTOP_OSC_SEED").expect("ANIME_DESKTOP_OSC_SEED"));
    let lib = std::env::var("ANIME_DESKTOP_OSC_LIB").expect("ANIME_DESKTOP_OSC_LIB");
    std::fs::create_dir_all(&dir).unwrap();
    let st = AppState::with(dir, testkit::offline, Arc::new(anime_core::secrets::MemoryStore::default())).unwrap();
    let db = st.db().unwrap();
    let w = store::upsert_work(&db, &NewWork { bgm_id: Some(511936), name: "ロメリア戦記".into(), name_cn: "罗梅莉亚战记".into(), eps: Some(12), ..Default::default() }).unwrap();
    let folder = store::add_folder(&db, &lib, Some(w)).unwrap();
    let report = anime_core::library::scan(&db, folder).unwrap();
    if let Ok(base) = std::env::var("ANIME_DESKTOP_OSC_SITE") {
        db.set_setting(anime_core::danmaku::site::S_SITE_BASE, &base).unwrap();
    }
    println!("work {w}, folder {folder}: {report:?}");
}
