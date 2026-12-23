//! Review H02: a torrent stops when its episode stops, not when mpv quits.
//!
//! A stand-in for mpv: a named pipe the test serves (mpv's JSON IPC) and a
//! child process that keeps running (the mpv window left open). The app's
//! BT end of play is [`follow`] followed by the seeding guard's stop (see
//! `follow_bt` in `src-tauri/src/media_cmds.rs`); this test runs exactly
//! that with a fake engine. The started file ends (mpv went on to a file
//! dropped on its window, or the owner stopped it), the IPC never comes up,
//! or it breaks: the torrent is out of the session within seconds while the
//! player process still runs.
//!
//! On b7e96cb `follow` only returned once the pipe closed and the process
//! exited, so the torrent stayed in the session (and kept uploading).

#![cfg(windows)]

use anime_bt::{Backend, Bt};
use anime_core::player::{follow_with, Player, Session};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::windows::named_pipe::ServerOptions;

#[derive(Default)]
struct Fake {
    torrents: Mutex<Vec<usize>>,
}
impl Backend for Fake {
    fn stop_torrent(&self, id: usize) -> anyhow::Result<()> {
        self.torrents.lock().unwrap().retain(|x| *x != id);
        Ok(())
    }
    fn torrents(&self) -> Vec<usize> {
        self.torrents.lock().unwrap().clone()
    }
    fn close(&self) {
        self.torrents.lock().unwrap().clear();
    }
}

const URL: &str = "http://127.0.0.1:50123/token/1/0/ep05.mkv";

/// A process that stays alive (the mpv window left open). Killed by its own
/// PID at the end of the test.
fn lingering_player() -> std::process::Child {
    std::process::Command::new("cmd")
        .args(["/C", "ping", "-n", "60", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

fn kill(pid: u32) {
    let _ = std::process::Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

fn pipe_name() -> String {
    format!(r"\\.\pipe\anime-bt-h02-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos())
}

/// Serve mpv's side of the IPC: these event lines, then keep the
/// connection open for a long time (mpv still running).
fn serve(rt: &tokio::runtime::Runtime, name: &str, lines: Vec<String>) {
    let server = rt.block_on(async { ServerOptions::new().first_pipe_instance(true).create(name) }).unwrap();
    rt.spawn(async move {
        server.connect().await.unwrap();
        let mut s = server;
        for l in lines {
            // the app may hang up as soon as the started file is over
            if s.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = s.flush().await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(s);
    });
}

/// The app's BT play: start (a torrent in the engine, a seeding guard),
/// follow mpv, stop seeding. Returns how long until the torrent left.
fn play_and_measure(pipe: String, ipc_timeout: Duration) -> (Duration, Vec<usize>, Option<f64>, u32) {
    let bt = Bt::new(|| Ok(Fake::default()));
    let permit = bt.admit(|| Ok(true)).unwrap();
    bt.step(&permit, |e| {
        e.torrents.lock().unwrap().push(1);
        Ok(())
    })
    .unwrap();
    let guard = bt.seeding_guard(&permit, 1);
    let child = lingering_player();
    let pid = child.id();
    let t0 = Instant::now();
    let session = Session { player: Player::new(child), pipe, file: URL.into() };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = follow_with(&session, Duration::from_millis(100), ipc_timeout, |_| {});
        let stopped = guard.stop().is_ok();
        let _ = tx.send((r.ok().and_then(|p| p.watched_percent()), stopped));
    });
    let got = rx.recv_timeout(Duration::from_secs(8));
    let took = t0.elapsed();
    let left = permit.engine().torrents();
    let pct = got.as_ref().ok().and_then(|(p, _)| *p);
    (if got.is_ok() { took } else { Duration::MAX }, left, pct, pid)
}

fn line(s: &str) -> String {
    s.to_string()
}

#[test]
fn h02_the_episode_ends_while_the_mpv_window_stays_open() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    for (case, events) in [
        (
            "a file dropped on the mpv window",
            vec![
                line(r#"{"event":"start-file","playlist_entry_id":1}"#),
                format!(r#"{{"event":"property-change","id":1,"name":"path","data":"{URL}"}}"#),
                line(r#"{"event":"property-change","id":4,"name":"percent-pos","data":42.0}"#),
                line(r#"{"event":"end-file","reason":"stop","playlist_entry_id":1}"#),
                line(r#"{"event":"start-file","playlist_entry_id":2}"#),
                line(r#"{"event":"property-change","id":1,"name":"path","data":"D:\\other\\film.mkv"}"#),
            ],
        ),
        (
            "the episode played to its end, the window kept open",
            vec![
                format!(r#"{{"event":"property-change","id":1,"name":"path","data":"{URL}"}}"#),
                line(r#"{"event":"property-change","id":4,"name":"percent-pos","data":99.5}"#),
                line(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#),
            ],
        ),
        (
            "another file loaded over the IPC (mpv names a new path)",
            vec![
                format!(r#"{{"event":"property-change","id":1,"name":"path","data":"{URL}"}}"#),
                line(r#"{"event":"property-change","id":4,"name":"percent-pos","data":30.0}"#),
                line(r#"{"event":"property-change","id":1,"name":"path","data":"D:\\other\\film.mkv"}"#),
            ],
        ),
    ] {
        let name = pipe_name();
        serve(&rt, &name, events);
        let (took, left, pct, pid) = play_and_measure(name, Duration::from_secs(5));
        kill(pid);
        println!("{{\"case\":\"{case}\",\"stopped_after_s\":{:.2},\"percent\":{pct:?}}}", took.as_secs_f64());
        assert!(took < Duration::from_secs(4), "{case}: the torrent left only after {took:?} (mpv still open)");
        assert!(left.is_empty(), "{case}: the torrent is out of the session");
        assert!(pct.is_some(), "{case}: the progress of the started file is kept");
    }
}

/// The IPC never comes up (mpv hung, or something else took the pipe name)
/// while the player process keeps running: the torrent stops when the IPC
/// wait gives up, without waiting for the process.
#[test]
fn h02_no_ipc_stops_the_torrent_without_waiting_for_the_player() {
    let (took, left, _, pid) = play_and_measure(pipe_name(), Duration::from_secs(1));
    kill(pid);
    assert!(took < Duration::from_secs(4), "stopped only after {took:?}");
    assert!(left.is_empty());
}
