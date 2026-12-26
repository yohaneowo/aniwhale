//! Phase 3 OSC fix 1 (review round 1, 2026-11-29): the two High findings.
//!
//! * H1 — the bar's messages took a thread each (and every IPC command
//!   another, left behind when mpv did not answer; the error OSD held the
//!   `now` lock through its IPC call). Now: checked, queued per play with a
//!   bound, carried out by one worker; IPC commands give up and close.
//! * H2 — without the app's configuration folder mpv read the user's
//!   configuration and scripts, and a release program could pick up the
//!   compile machine's source tree. Now: a release program takes only the
//!   folder beside it (complete, or not at all), and without one mpv runs
//!   with `--no-config --load-scripts=no`.
//!
//! With the stand-in mpv of `crate::testkit`; nothing leaves the machine.

use crate::media_cmds;
use crate::osc::{self, Admitted, Queue, Request};
use crate::osc_tests::{app, bar, episode_file, play, said, states};
use crate::plays;
use crate::testkit::{self, thread_count, wait};
use anime_core::gate;
use anime_core::player::{self, PlayRequest};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ------------------------------------------------------------ H1

/// Only the bar's own messages, with exactly their arguments, short ones,
/// become requests; a known message with a wrong argument is refused on
/// the video (through the same queue); everything else is dropped.
#[test]
fn h1_the_bars_messages_are_checked_before_anything_runs() {
    let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(Request::parse(&s(&["aniwhale-ready"])), Some(Request::Ready));
    assert_eq!(Request::parse(&s(&["aniwhale-next"])), Some(Request::Next));
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", "5"])), Some(Request::PlayEpisode(5)));
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", " 12 "])), Some(Request::PlayEpisode(12)));
    assert_eq!(Request::parse(&s(&["aniwhale-danmaku-toggle"])), Some(Request::DanmakuToggle));
    assert_eq!(Request::parse(&s(&["aniwhale-danmaku-style", "opacity", "0.5"])), Some(Request::DanmakuStyle { key: "opacity".into(), value: "0.5".into() }));
    assert_eq!(Request::parse(&s(&["aniwhale-upscale", "high"])), Some(Request::Upscale("high".into())));
    assert_eq!(Request::parse(&s(&["aniwhale-mini"])), Some(Request::Mini));
    // a known message, a wrong argument: refused on the video
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", "x"])), Some(Request::Refused("不是集數".into())));
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", "0"])), Some(Request::Refused("不是集數".into())));
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", "-3"])), Some(Request::Refused("不是集數".into())));
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", "10000"])), Some(Request::Refused("不是集數".into())), "above MAX_EPISODE");
    assert_eq!(Request::parse(&s(&["aniwhale-upscale", "ultra"])), Some(Request::Refused("不認得的超分辨率選項：ultra".into())));
    // dropped without a word: the wrong number of arguments
    assert_eq!(Request::parse(&s(&[])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-ready", "now"])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-next", "1"])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode"])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", "5", "6"])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-danmaku-style", "opacity"])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-upscale"])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-mini", "x"])), None);
    // an unknown message, another script's message, the app's own message echoed
    assert_eq!(Request::parse(&s(&["aniwhale-quit"])), None);
    assert_eq!(Request::parse(&s(&["osc-visibility", "always"])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-state", "{}"])), None);
    // anything long
    let long = "9".repeat(osc::MAX_ARG_LEN + 1);
    assert_eq!(Request::parse(&s(&["aniwhale-play-episode", &long])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-danmaku-style", "opacity", &long])), None);
    assert_eq!(Request::parse(&s(&["aniwhale-danmaku-style", &long, "1"])), None);
    let just = "a".repeat(osc::MAX_ARG_LEN);
    assert!(Request::parse(&s(&["aniwhale-danmaku-style", &just, "1"])).is_some(), "at the limit is fine");
}

/// The queue of one play: a request already pending is folded into it,
/// more than its capacity waiting are dropped, more than its rate accepted
/// in one second are dropped — and it takes requests again when there is
/// room and the second is over.
#[test]
fn h1_a_queue_folds_duplicates_and_drops_beyond_its_bounds() {
    let t0 = Instant::now();
    let mut q = Queue::new(t0);
    assert_eq!(q.push(Request::Ready, t0), Admitted::Queued);
    assert_eq!(q.push(Request::Ready, t0), Admitted::Duplicate, "the bar asks every second until it hears back: one answer");
    assert_eq!(q.push(Request::Ready, t0), Admitted::Duplicate);
    assert_eq!(q.len(), 1);
    // distinct requests up to the capacity
    for ep in 1..osc::QUEUE_CAPACITY as u32 {
        assert_eq!(q.push(Request::PlayEpisode(ep), t0), Admitted::Queued, "episode {ep}");
    }
    assert_eq!(q.len(), osc::QUEUE_CAPACITY);
    assert_eq!(q.push(Request::PlayEpisode(100), t0), Admitted::Full);
    assert_eq!(q.push(Request::Next, t0), Admitted::Full);
    assert_eq!(q.push(Request::PlayEpisode(1), t0), Admitted::Duplicate, "a pending one is still folded, not dropped");
    assert_eq!(q.dropped, 2);
    // room again once one is taken
    assert_eq!(q.pop(), Some(Request::Ready), "in order");
    assert_eq!(q.push(Request::Next, t0), Admitted::Queued);
    // the rate: what was accepted this second counts
    let t1 = t0 + Duration::from_secs(10);
    let mut r = Queue::new(t1);
    let mut accepted = 0;
    for ep in 1..=100u32 {
        match r.push(Request::PlayEpisode(ep), t1) {
            Admitted::Queued => {
                accepted += 1;
                r.pop();
            }
            Admitted::TooMany => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(accepted, osc::RATE_PER_SECOND);
    assert_eq!(r.push(Request::Next, t1 + Duration::from_millis(900)), Admitted::TooMany, "still the same second");
    assert_eq!(r.push(Request::Next, t1 + Duration::from_millis(1000)), Admitted::Queued, "the next second");
    assert_eq!(r.dropped, 2);
}

#[test]
fn returning_to_an_earlier_setting_keeps_the_last_choice() {
    let now = Instant::now();
    let style = |value: &str| Request::DanmakuStyle { key: "opacity".into(), value: value.into() };
    for (first, second) in [(Request::Upscale("high".into()), Request::Upscale("off".into())), (style("0.8"), style("0.5"))] {
        let mut queue = Queue::new(now);
        assert_eq!(queue.push(first.clone(), now), Admitted::Queued);
        assert_eq!(queue.push(second.clone(), now), Admitted::Queued);
        assert_eq!(queue.push(first.clone(), now), Admitted::Queued);
        assert_eq!(queue.push(first.clone(), now), Admitted::Duplicate);
        assert_eq!(queue.pop(), Some(first.clone()));
        assert_eq!(queue.pop(), Some(second));
        assert_eq!(queue.pop(), Some(first));
        assert_eq!(queue.pop(), None);
    }
}

/// A flood of requests from a play's mpv (a script of the user's, or a
/// local IPC client) does not become a flood of threads: the follower only
/// checks and queues, one worker carries them out, the rest are dropped.
/// Meanwhile the follower goes on reading mpv's progress, and the play
/// ends normally when mpv quits.
#[test]
fn h1_a_flood_of_bar_messages_takes_no_thread_per_message() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (_w, file_a, path_a, _key) = crate::danmaku_recheck_tests::local_episode(&db, &lib, 1);
    episode_file(&db, &lib, 5);
    play(&st, &db, file_a);
    let mpv = testkit::mpv_for(&path_a.to_string_lossy());
    wait("the danmaku lookup is over", 10.0, || st.now.lock().unwrap().as_ref().is_some_and(|n| n.danmaku != "loading"));
    // the test holds the media admission: every request that would play an
    // episode waits for it (5 s) — a slow request, like a slow mpv
    let hold = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let before = thread_count();
    // 300 distinct requests, as fast as the pipe carries them (episodes
    // without a source: each would be refused on the video once admitted)
    for ep in 101..=400u32 {
        bar(&mpv, &["aniwhale-play-episode", &ep.to_string()]);
    }
    // the peak over the next second (threads of the old code would be
    // blocked on the admission for 5 s, so a peak is not missed). Other
    // tests of this binary run at the same time and have threads of their
    // own, so the bound is loose — the old code made one per message, 300
    let mut peak = before;
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(1500) {
        peak = peak.max(thread_count());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(peak <= before + 60, "a flood of 300 messages made {} threads (from {before} to {peak}); one worker per play is the rule", peak - before);
    // the follower still reads: a progress line reaches the page's state
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":123.5}"#);
    wait("progress during the flood", 3.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(123.5));
    drop(hold);
    // what was queued (at most the capacity) is answered on the video, in order
    wait("the queued requests are answered", 10.0, || said(&mpv).iter().filter(|t| t.contains("沒有來源")).count() >= 1);
    std::thread::sleep(Duration::from_millis(1500));
    let refused: Vec<String> = said(&mpv).into_iter().filter(|t| t.contains("沒有來源")).collect();
    assert!(refused.len() <= osc::QUEUE_CAPACITY + 1, "{} of 300 answered: at most the queue's capacity and the one in hand", refused.len());
    assert!(refused[0].contains("第 101 集"), "{:?}", refused[0]);
    // mpv quits: the play ends the usual way, the worker goes with it
    mpv.say(r#"{"event":"end-file","reason":"quit","playlist_entry_id":1}"#);
    wait("the play ends", 20.0, || st.plays.all().is_empty());
    plays::end_all_at_exit(&st);
}

/// The bar asks every second until it hears back, and a user may click
/// twice: a request equal to one still waiting is folded into it, and the
/// requests of one play run one after the other.
#[test]
fn h1_repeated_requests_of_one_play_are_folded_and_run_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (_w, file_a, path_a, _key) = crate::danmaku_recheck_tests::local_episode(&db, &lib, 1);
    play(&st, &db, file_a);
    let mpv = testkit::mpv_for(&path_a.to_string_lossy());
    wait("the initial danmaku state reaches the bar", 10.0, || states(&mpv).iter().any(|s| s["danmaku"]["state"] == "unconfigured"));
    let pushed_before = states(&mpv).len();
    for _ in 0..50 {
        bar(&mpv, &["aniwhale-ready"]);
    }
    wait("the state is pushed", 5.0, || states(&mpv).len() > pushed_before);
    std::thread::sleep(Duration::from_millis(1500));
    let pushed = states(&mpv).len() - pushed_before;
    assert!((1..=3).contains(&pushed), "50 ready messages at once: one state pushed, or two if one was in hand ({pushed})");
    // 30 refused requests at once: a few are answered, in order, never thirty
    for i in 0..30 {
        bar(&mpv, &["aniwhale-upscale", &format!("mode{i}")]);
    }
    std::thread::sleep(Duration::from_millis(2500));
    let refused: Vec<String> = said(&mpv).into_iter().filter(|t| t.contains("不認得的超分辨率選項")).collect();
    assert!(!refused.is_empty() && refused.len() <= osc::RATE_PER_SECOND, "{} answered", refused.len());
    let order: Vec<usize> = refused.iter().filter_map(|t| t.rsplit("mode").next()?.parse().ok()).collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted, "in the order they came");
    assert_eq!(order[0], 0);
    plays::end_all_at_exit(&st);
}

/// A named pipe server that takes one client, reads what it sends and never
/// answers; `hung_up` becomes true when that client closes its end.
fn silent_pipe(name: &str) -> (Arc<AtomicBool>, Arc<AtomicUsize>) {
    use tokio::io::AsyncReadExt;
    let hung_up = Arc::new(AtomicBool::new(false));
    let got = Arc::new(AtomicUsize::new(0));
    let (h, g, name) = (hung_up.clone(), got.clone(), name.to_string());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    // the server lives on the runtime of its own thread (a pipe made on a
    // runtime that is dropped is dead with it)
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let mut server = tokio::net::windows::named_pipe::ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
            ready_tx.send(()).unwrap();
            if server.connect().await.is_err() {
                return;
            }
            let mut buf = [0u8; 4096];
            loop {
                match server.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        g.fetch_add(n, Ordering::SeqCst);
                    }
                }
            }
            h.store(true, Ordering::SeqCst);
        });
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).expect("the silent pipe is up");
    (hung_up, got)
}

/// An IPC command whose mpv does not answer gives up at its timeout, and
/// gives up for real: the connection is closed (the server sees the client
/// go), and no thread stays behind reading the pipe.
#[test]
fn h1_an_ipc_command_gives_up_and_closes_its_connection() {
    let name = format!(r"\\.\pipe\anime-desktop-silent-{}-{}", std::process::id(), line!());
    let (hung_up, got) = silent_pipe(&name);
    let t = Instant::now();
    let r = player::ipc_command(&name, serde_json::json!(["show-text", "hi", 3000]), Duration::from_millis(400));
    let took = t.elapsed();
    assert!(r.is_err(), "no answer: an error");
    assert!(took >= Duration::from_millis(350) && took < Duration::from_secs(3), "gave up at the timeout, took {took:?}");
    wait("the command reached the server", 2.0, || got.load(Ordering::SeqCst) > 0);
    // the server sees the client go: nothing is left reading the pipe (the
    // old code's reader thread held it open for as long as the server lived)
    wait("the client's end is closed once it gave up", 3.0, || hung_up.load(Ordering::SeqCst));
    // and a pipe nobody serves is an error at once, not a wait
    let t = Instant::now();
    assert!(player::ipc_command(r"\\.\pipe\anime-desktop-nobody-here", serde_json::json!(["x"]), Duration::from_secs(2)).is_err());
    assert!(t.elapsed() < Duration::from_secs(1));
}

/// The error line on the video is sent without the `now` lock: while mpv
/// does not answer (3 s), the progress updates and the page's queries that
/// need that lock go on.
#[test]
fn h1_saying_on_the_video_does_not_hold_the_now_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let name = format!(r"\\.\pipe\anime-desktop-silent-{}-{}", std::process::id(), line!());
    let (_hung_up, _got) = silent_pipe(&name);
    std::thread::sleep(Duration::from_millis(100));
    media_cmds::begin_now(&st, 77, "t", "file", &name, None, None);
    let s = st.clone();
    let saying = std::thread::spawn(move || {
        let t = Instant::now();
        osc::say(&s, 77, "沒有下一集");
        t.elapsed()
    });
    std::thread::sleep(Duration::from_millis(300));
    // the lock is free while the OSD call waits for mpv
    let t = Instant::now();
    let free = loop {
        if let Ok(g) = st.now.try_lock() {
            break g.as_ref().map(|n| n.id) == Some(77);
        }
        if t.elapsed() > Duration::from_millis(500) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(free, "the now lock was held through the IPC call");
    let took = saying.join().unwrap();
    assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(5), "{took:?}");
    media_cmds::end_now(&st, 77);
}

// ------------------------------------------------------------ H2

/// Without the app's folder, mpv is started so that nothing of the user's
/// is read: `--no-config` (no configuration directory at all), no scripts,
/// mpv's own OSC, and the video says why the bar is the plain one.
#[test]
fn h2_without_the_folder_mpv_reads_nothing_of_the_users() {
    let req =
        PlayRequest { mpv: "mpv.exe".into(), file: "a.mkv".into(), url: None, start: None, title: "t".into(), extra_args: vec![], contain: true, wid: Some(1), config_dir: None };
    let a = player::args(&req, "p");
    let dd = a.iter().position(|x| x == "--").expect("the file after --");
    for opt in ["--no-config", "--load-scripts=no", "--osc=yes", "--osd-playing-msg-duration=6000"] {
        let i = a.iter().position(|x| x == opt).unwrap_or_else(|| panic!("{opt} in {a:?}"));
        assert!(i < dd, "{opt} is an option, before the file");
    }
    assert!(a.contains(&format!("--osd-playing-msg={}", player::NO_CONFIG_MSG)));
    assert!(!a.iter().any(|x| x.starts_with("--config-dir=")));
    // with the folder: it alone, and none of the fallback
    let with = PlayRequest { config_dir: Some(PathBuf::from(r"C:\app\mpv-config")), ..req };
    let b = player::args(&with, "p");
    assert!(b.contains(&r"--config-dir=C:\app\mpv-config".to_string()));
    assert!(!b.contains(&"--no-config".to_string()) && !b.contains(&"--load-scripts=no".to_string()));
    assert!(!b.iter().any(|x| x.starts_with("--osd-playing-msg")));
}

/// A release program looks only beside itself (and where the development
/// variable points); the source tree is a candidate of a development build
/// alone. A folder is taken only when every file the bar needs is there.
#[test]
fn h2_a_release_program_takes_only_a_complete_folder_beside_it() {
    let exe = PathBuf::from(r"C:\Program Files\AniWhale");
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mpv-config");
    assert_eq!(osc::candidates(true, None, Some(&exe)), vec![exe.join("mpv-config")], "release: beside the program, nothing else");
    assert_eq!(osc::candidates(true, None, None), Vec::<PathBuf>::new(), "release, no program path: nothing (never the source tree)");
    assert_eq!(osc::candidates(true, Some(r"D:\dev\mpv-config"), Some(&exe)), vec![PathBuf::from(r"D:\dev\mpv-config"), exe.join("mpv-config")], "the variable first");
    assert_eq!(osc::candidates(true, Some("  "), Some(&exe)), vec![exe.join("mpv-config")], "an empty variable is none");
    assert_eq!(osc::candidates(false, None, Some(&exe)), vec![exe.join("mpv-config"), source.clone()], "a development build: the source tree last");
    assert!(!osc::candidates(true, None, Some(&exe)).contains(&source));
    // complete or not at all
    let tmp = tempfile::tempdir().unwrap();
    let half = tmp.path().join("half");
    std::fs::create_dir_all(half.join("scripts")).unwrap();
    std::fs::copy(source.join("scripts/aniwhale.lua"), half.join("scripts/aniwhale.lua")).unwrap();
    let missing = osc::missing_in(&half);
    assert_eq!(missing.len(), osc::REQUIRED.len() - 1, "{missing:?}");
    assert!(missing.contains(&"mpv.conf") && missing.contains(&"shaders/anime4k/Anime4K_Upscale_CNN_x2_VL.glsl"));
    assert_eq!(osc::resolve(&[half.clone()]), None, "the script alone is not the bar");
    assert_eq!(osc::resolve(&[half.clone(), source.clone()]), Some(source.clone()), "the next complete candidate");
    let full = tmp.path().join("full");
    for f in osc::REQUIRED {
        let to = full.join(f);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(source.join(f), &to).unwrap();
    }
    assert!(osc::missing_in(&full).is_empty());
    assert_eq!(osc::resolve(&[half.clone(), full.clone()]), Some(full.clone()));
    std::fs::remove_file(full.join("shaders/anime4k/Anime4K_Clamp_Highlights.glsl")).unwrap();
    assert_eq!(osc::resolve(&[full.clone()]), None, "one shader gone: not used");
    assert_eq!(osc::resolve(&[]), None);
    assert_eq!(osc::resolve(&osc::candidates(false, None, None)), Some(source));
}

/// The build script checks the same list before packaging, and makes the
/// copy of the program with the folder beside it.
#[test]
fn h2_the_build_script_ships_every_required_file() {
    let build = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/build.ps1")).unwrap();
    for f in osc::REQUIRED {
        assert!(build.contains(&format!("\"{f}\"")), "{f} in build.ps1's required list");
    }
    assert!(build.contains("Assert-MpvConfigComplete $mpvConfig"), "checked before the build");
    assert!(build.contains("Assert-MpvConfigComplete $outConfig"), "and the copy beside the program");
    assert!(build.contains(r#"Join-Path $repo "target\release\anime-desktop.exe""#));
    // and every follower's player is started with what config_dir decided
    let media = include_str!("media_cmds.rs");
    assert_eq!(media.matches("config_dir: crate::osc::config_dir()").count(), 3);
}
