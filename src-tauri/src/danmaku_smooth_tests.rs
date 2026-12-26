//! Smooth danmaku (owner 2026-11-29): while danmaku show, mpv gets the app's
//! `@danmaku` fps filter, the video's rate times the whole number closest
//! to the display's refresh rate; hidden, the filter is removed; never added
//! twice. Through the app with the stand-in mpv (a 144 Hz display, a
//! 23.976 fps video, `crate::testkit`) and the stand-in danmaku proxy.

use crate::danmaku_fix_tests::LocalPlayer;
use crate::danmaku_recheck_tests::{local_episode, looked_up, play, use_proxy, wait_loaded};
use crate::media_cmds;
use crate::plays;
use crate::testkit;
use anime_core::player;
use std::sync::atomic::Ordering;

fn ours(mpv: &testkit::FakeMpv) -> Vec<serde_json::Value> {
    mpv.vf.lock().unwrap().iter().filter(|f| f["label"] == "danmaku").cloned().collect()
}

#[test]
fn the_fps_filter_follows_the_danmaku() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let db = st.db().unwrap();
    let (w, file, path, key) = local_episode(&db, &tmp.path().join("lib"), 5);
    let proxy = use_proxy(&st, &db);
    proxy.finds(true);
    play(&st, &db, file);
    let local = LocalPlayer(testkit::mpv_for(&path.to_string_lossy()));
    assert_eq!(looked_up(&st).danmaku, "matched");
    let mpv = &local.0;
    mpv.loaded.store(true, Ordering::SeqCst);
    let adds = || mpv.sent(r#"["vf","add","@danmaku:fps=fps="#).len();
    let removes = || mpv.sent(r#"["vf","remove","@danmaku"]"#).len();

    // loaded and shown: 23.976 × 6 on the 143.996 Hz display
    wait_loaded(&st);
    assert_eq!(adds(), 1);
    assert!(!mpv.sent("sub-add").is_empty());
    assert!(mpv.sent("sub-add")[0] < mpv.sent(r#"["vf","add""#)[0], "the filter after the danmaku");
    let f = ours(mpv);
    println!("{{\"vf\":{}}}", serde_json::Value::Array(f.clone()));
    assert_eq!(f.len(), 1);
    assert_eq!(f[0]["name"], "fps");
    assert_eq!(f[0]["params"]["fps"], "144000/1001");

    // hidden (the switch: apply_danmaku_switches → danmaku_set_visible): removed
    player::danmaku_set_visible(&mpv.pipe, false).unwrap();
    assert!(ours(mpv).is_empty());
    assert_eq!(removes(), 1);
    player::danmaku_set_visible(&mpv.pipe, false).unwrap();
    assert_eq!(removes(), 1, "nothing to remove the second time");
    // shown again: added once, however often it is switched on
    player::danmaku_set_visible(&mpv.pipe, true).unwrap();
    player::danmaku_set_visible(&mpv.pipe, true).unwrap();
    assert_eq!(adds(), 2);
    assert_eq!(ours(mpv).len(), 1, "never added twice");

    // 重新比對 loads the danmaku file again: still one filter
    media_cmds::danmaku_recheck_of(&st, &db, &key, Some(w), Some(4)).unwrap();
    wait_loaded(&st);
    assert_eq!(mpv.sent("sub-add").len(), 2);
    assert!(mpv.sent(r#"["get_property","vf"]"#).len() >= 6);
    assert_eq!(adds(), 2, "loaded again, not added again");
    assert_eq!(ours(mpv).len(), 1);
    plays::end_all_at_exit(&st);
}
