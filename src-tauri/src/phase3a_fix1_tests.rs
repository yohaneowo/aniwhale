//! Phase 3a fix 1 (the first review of 411682d, docs/phase3a-fix1.md): H1
//! and H3 through the app's own code — the real BT engine (offline), the
//! stand-in mpv (`crate::testkit`), the recording host
//! (`crate::embed::tests::Recorder`) and a stand-in for Bangumi and Trakt
//! that answers slowly. Nothing leaves the machine and no window opens.
//! H2 and M4 are tested in `anime-core` (`db::tests`, `watch::tests`), H4 in
//! `anime-core` (`player::tests`).

use crate::embed::tests::Recorder;
use crate::media_cmds;
use crate::plays;
use crate::state::AppState;
use crate::testkit::{self, made_up_torrent, mpv_for, wait};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::http::{Http, Request, Response};
use anime_core::media::{self, NewBtItem};
use anime_core::store::{self, NewWork};
use std::io::{Read, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

type Events = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

/// The recording host attached (as the real app has its child window), and
/// the events the app emits.
fn attach(st: &AppState) -> (Arc<Recorder>, Events) {
    let rec = Recorder::at(1.5);
    st.embed.attach(Box::new(rec.clone()));
    let events: Events = Arc::default();
    let e = events.clone();
    st.set_events(move |name, payload| e.lock().unwrap().push((name.to_string(), payload)));
    (rec, events)
}

fn admitted<T>(db: &Db, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _adm = gate::admit_media(db, Duration::from_secs(5)).unwrap();
    f()
}

/// One plain HTTP request to the app's own stream server: the status and
/// the body (a `Range` when given).
fn http_get(url: &str, range: Option<&str>) -> (u16, Vec<u8>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (hostport, path) = rest.split_once('/').unwrap();
    let mut s = std::net::TcpStream::connect(hostport).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    let range = range.map(|r| format!("Range: {r}\r\n")).unwrap_or_default();
    write!(s, "GET /{path} HTTP/1.1\r\nHost: {hostport}\r\nConnection: close\r\n{range}\r\n").unwrap();
    let mut buf = vec![];
    s.read_to_end(&mut buf).unwrap();
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n").expect("a response head");
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, buf[split + 4..].to_vec())
}

/// Review H1: episode 1 of a two-episode torrent streams over BT; the owner
/// picks episode 2 of the same torrent (two unfinished cache items of it).
/// Before the fix, `add` handed the new play the first play's torrent and
/// the end of that play then took it out of the session: the new mpv got a
/// dead URL. Now the first play ends first, and the new play has a torrent
/// of its own: the only one in the session, its stream answering with the
/// episode's own bytes.
#[test]
fn h1_switching_to_another_episode_of_the_same_torrent_keeps_the_new_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let st = testkit::app(tmp.path());
    let (_rec, _events) = attach(&st);
    let db = st.db().unwrap();
    let w = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
    media::set_flag(&db, media::S_BT_ENABLED, true).unwrap();
    // a torrent of two episodes, its data complete in the cache (so a stream can answer without peers)
    let src = tmp.path().join("src");
    let name = "[G] テスト 01-02";
    let bytes = made_up_torrent(&src, name, &[("ep01.mkv", 200 * 1024), ("ep02.mkv", 200 * 1024)]);
    let hash = librqbit::torrent_from_bytes(&bytes).unwrap().info_hash.as_string();
    media::save_torrent(&st.cache_root, &hash, &bytes).unwrap();
    // (the engine is given the item's folder as the torrent's output folder: the files sit right in it)
    let dir = media::item_dir(&st.cache_root, Some(&hash));
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["ep01.mkv", "ep02.mkv"] {
        std::fs::rename(src.join(name).join(f), dir.join(f)).unwrap();
    }
    let ep2 = std::fs::read(dir.join("ep02.mkv")).unwrap();
    // two unfinished cache items of the torrent (as 選源 leaves them), one per episode
    let item = |ep: u32, index: usize, file: &str| -> i64 {
        let it = media::upsert_bt_item(
            &db,
            &st.cache_root,
            &NewBtItem {
                work_id: Some(w),
                episode: Some(ep),
                site: "feed".into(),
                title: format!("[G] テスト - {ep:02}"),
                parsed: serde_json::json!({}),
                source_url: format!("magnet:?xt=urn:btih:{hash}"),
                info_hash: Some(hash.clone()),
            },
        )
        .unwrap();
        media::set_bt_file(&db, it.id, &hash, &dir, index, file, 200 * 1024).unwrap();
        it.id
    };
    let (item1, item2) = (item(1, 0, "ep01.mkv"), item(2, 1, "ep02.mkv"));
    // episode 1 plays over BT
    let p1 = admitted(&db, || media_cmds::play_cache_item(&st, &db, item1)).unwrap();
    assert_eq!(p1.source(), "bt");
    let engine = st.bt.running().unwrap();
    let t1 = engine.find(&hash).expect("the torrent is in the session");
    assert_eq!(engine.running(), vec![t1]);
    let url1 = engine.stream_url(t1, 0).unwrap();
    let mpv1 = mpv_for(&url1);
    mpv1.say(r#"{"event":"property-change","name":"time-pos","data":30.0}"#);
    std::thread::sleep(Duration::from_millis(200));
    // episode 2 of the same torrent
    let p2 = admitted(&db, || media_cmds::play_cache_item(&st, &db, item2)).unwrap();
    assert_eq!(p2.source(), "bt");
    let running = engine.running();
    assert_eq!(running.len(), 1, "only the new play's torrent is in the session: {running:?}");
    let t2 = running[0];
    assert_ne!(t2, t1, "a torrent of its own: the first play's left with that play");
    assert_eq!(engine.find(&hash), Some(t2));
    let url2 = engine.stream_url(t2, 1).unwrap();
    let mpv2 = mpv_for(&url2);
    assert_ne!(mpv2.pipe, mpv1.pipe, "a new mpv, started on the new URL");
    assert!(mpv1.quits.load(std::sync::atomic::Ordering::SeqCst) >= 1, "the first mpv was asked to quit");
    // the new URL answers with the episode's own bytes
    let (status, body) = http_get(&url2, Some("bytes=0-15"));
    println!("{{\"first_torrent\":{t1},\"second_torrent\":{t2},\"running\":{running:?},\"get_status\":{status},\"body_bytes\":{}}}", body.len());
    assert_eq!(status, 206);
    assert_eq!(body, &ep2[..16]);
    // the first play ended and only the second is in the list and on the page
    wait("the first play ended", 10.0, || st.plays.all().len() == 1);
    assert_eq!(st.plays.all()[0].item_id, Some(item2));
    assert_eq!(st.now.lock().unwrap().as_ref().and_then(|n| n.episode), Some(2));
    plays::end_all_at_exit(&st);
    assert!(engine.running().is_empty());
    assert!(mpv1.player.gone() && mpv2.player.gone());
}

/// Hold the first refresh until the test has observed B playing.
struct Slow {
    entered: mpsc::Sender<()>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl Http for Slow {
    fn send(&self, _req: &Request) -> anyhow::Result<Response> {
        if let Some(release) = self.release.lock().unwrap().take() {
            self.entered.send(())?;
            release.recv_timeout(Duration::from_secs(20))?;
        }
        anyhow::bail!("slow stand-in: no network")
    }
}

/// Review H3: episode A is watched (85 %) and its end refreshes the work on
/// Bangumi, which waits for B here. Before the fix
/// the start of B waited 10 s for A's end to finish and A's late
/// `playback-ended` then made the page hide B's video. Now A is released
/// (mpv closed, progress recorded) before the slow part, so B starts at
/// once, and A's event — arriving after B began — names A, not B.
#[test]
fn h3_a_late_end_of_the_old_play_names_it_and_never_delays_the_new_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (entered, refresh) = mpsc::channel();
    let (release, resume) = mpsc::sync_channel(0);
    let st = testkit::app_with_http(tmp.path(), Arc::new(Slow { entered, release: Mutex::new(Some(resume)) }));
    let (_rec, events) = attach(&st);
    let db = st.db().unwrap();
    // a work whose episode count is unknown: a watched episode refreshes it on Bangumi (the slow part)
    let w = store::upsert_work(&db, &NewWork { bgm_id: Some(9), name: "テスト".into(), eps: None, ..Default::default() }).unwrap();
    let lib = tmp.path().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let folder = store::add_folder(&db, &lib.to_string_lossy(), Some(w)).unwrap();
    let episode = |n: u32| {
        let path = lib.join(format!("[G] テスト - {n:02} [1080p].mkv"));
        std::fs::write(&path, vec![n as u8; 4096]).unwrap();
        (store::upsert_file(&db, folder, &path.to_string_lossy(), 4096, Some(n), &serde_json::json!({})).unwrap(), path)
    };
    let ((file_a, path_a), (file_b, path_b)) = (episode(4), episode(5));
    admitted(&db, || media_cmds::play_local(&st, &db, file_a)).unwrap();
    let a_id = st.plays.all()[0].id;
    let mpv_a = mpv_for(&path_a.to_string_lossy());
    mpv_a.say(r#"{"event":"property-change","name":"percent-pos","data":85.0}"#);
    mpv_a.say(r#"{"event":"property-change","name":"time-pos","data":1200.0}"#);
    wait("A's progress reached the app", 5.0, || st.now.lock().unwrap().as_ref().and_then(|n| n.position) == Some(1200.0));
    // Starting B ends A, whose refresh must not hold up B.
    let t0 = Instant::now();
    let r = admitted(&db, || media_cmds::play_local(&st, &db, file_b)).unwrap();
    let took = t0.elapsed();
    assert!(took < Duration::from_secs(6), "B waited {took:?} for A's end (its Bangumi refresh and Trakt preview)");
    assert!(!r.already());
    let b_id = st.plays.all().iter().find(|a| a.file_id == Some(file_b)).expect("B plays").id;
    assert_ne!(a_id, b_id);
    let _mpv_b = mpv_for(&path_b.to_string_lossy());
    assert_eq!(st.now.lock().unwrap().as_ref().map(|n| n.id), Some(b_id), "the page shows B");
    let ended_at = |events: &Events| events.lock().unwrap().iter().find(|(n, _)| n == "playback-ended").map(|(_, p)| p.clone());
    refresh.recv_timeout(Duration::from_secs(10)).expect("A entered the Bangumi refresh");
    assert!(ended_at(&events).is_none(), "A's end is still on Bangumi: no event yet");
    release.send(()).expect("A's refresh was still waiting for B");
    // A's end arrives late, after B began: it names A
    wait("A's playback-ended", 40.0, || ended_at(&events).is_some());
    let ev = ended_at(&events).unwrap();
    assert_eq!(ev["play_id"].as_u64(), Some(a_id), "the event names the play that ended: {ev}");
    assert_eq!(ev["watched"].as_bool(), Some(true));
    // B still plays and is still what the page shows
    assert_eq!(st.now.lock().unwrap().as_ref().map(|n| n.id), Some(b_id));
    assert_eq!(st.plays.all().iter().map(|a| a.id).collect::<Vec<_>>(), vec![b_id]);
    plays::end_all_at_exit(&st);
}
