//! Test stand-ins: an app over a temporary folder (BT offline, secrets in
//! memory), a stand-in for mpv (a named pipe that speaks mpv's JSON IPC,
//! and a process that keeps running like an open mpv window), and torrents
//! of made-up data. Nothing leaves the machine.

use crate::media_cmds;
use crate::state::AppState;
use anime_core::db::Db;
use anime_core::gate;
use anime_core::media::{self, BtState, NewBtItem};
use anime_core::player::{self, PlayRequest, Player, Session};
use anime_core::store::{self, NewWork};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ServerOptions;

pub fn offline(root: std::path::PathBuf) -> anime_bt::EngineConfig {
    anime_bt::EngineConfig { cache_root: root, upload_limit_bps: anime_bt::APP_UPLOAD_LIMIT, dht: false, trackers: false, listen: None }
}

/// An app over `dir` whose mpv is the stand-in.
pub fn app(dir: &Path) -> AppState {
    app_with_http(dir, Arc::new(anime_core::http::UreqHttp::default()))
}

/// The app `st` started again (issue #52 tests): another app over the same
/// folder and the same secrets in memory, as the next start finds them.
pub fn restart(st: &AppState, http: Arc<dyn anime_core::http::Http>) -> AppState {
    let again = AppState::with_http(st.data_dir.clone(), offline, st.secrets.clone(), http).unwrap();
    again.set_spawner(spawn);
    again
}

/// [`app`] with its own HTTP transport (a stand-in for Bangumi and Trakt).
pub fn app_with_http(dir: &Path, http: Arc<dyn anime_core::http::Http>) -> AppState {
    let st = AppState::with_http(dir.to_path_buf(), offline, Arc::new(anime_core::secrets::MemoryStore::default()), http).unwrap();
    st.set_spawner(spawn);
    // any existing file passes the "mpv is there" check; the stand-in is started instead
    st.db().unwrap().set_setting(crate::state::S_MPV, &std::env::current_exe().unwrap().to_string_lossy()).unwrap();
    st
}

pub const HASH_A: &str = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";

pub fn work(db: &Db) -> i64 {
    store::upsert_work(db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap()
}

pub fn episode(db: &Db, dir: &Path, ep: u32, fill: u8) -> (i64, i64, PathBuf) {
    let w = work(db);
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(format!("[G] テスト - {ep:02} [1080p].mkv"));
    std::fs::write(&path, vec![fill; 4096]).unwrap();
    let folder = store::add_folder(db, &dir.to_string_lossy(), Some(w)).unwrap();
    let file = store::upsert_file(db, folder, &path.to_string_lossy(), 4096, Some(ep), &serde_json::json!({})).unwrap();
    (w, file, path)
}

pub fn leases(db: &Db) -> i64 {
    db.conn.query_row("SELECT COUNT(*) FROM bt_plays", [], |r| r.get(0)).unwrap()
}

/// A finished episode in the cache (as a play would have left it).
pub fn cached(st: &AppState, db: &Db, w: i64, ep: u32, hash: &str) -> (i64, PathBuf) {
    cached_with_data(st, db, w, ep, hash, &[1; 4096])
}

pub fn cached_with_data(st: &AppState, db: &Db, w: i64, ep: u32, hash: &str, data: &[u8]) -> (i64, PathBuf) {
    let it = media::upsert_bt_item(
        db,
        &st.cache_root,
        &NewBtItem {
            work_id: Some(w),
            episode: Some(ep),
            site: "feed".into(),
            title: format!("[G] テスト - {ep:02}"),
            parsed: serde_json::json!({}),
            source_url: format!("magnet:?xt=urn:btih:{hash}"),
            info_hash: Some(hash.into()),
        },
    )
    .unwrap();
    let dir = PathBuf::from(&it.dir);
    std::fs::create_dir_all(&dir).unwrap();
    let name = format!("ep{ep:02}.mkv");
    let size = data.len() as u64;
    std::fs::write(dir.join(&name), data).unwrap();
    media::set_bt_file(db, it.id, hash, &dir, 0, &name, size).unwrap();
    media::set_bt_progress(db, it.id, size, 0).unwrap();
    media::set_bt_state(db, it.id, BtState::Complete, None).unwrap();
    (it.id, dir.join(name))
}

/// Play it from the cache, as the 「播放」 button does: its stand-in mpv and play token.
pub fn play_cached(st: &AppState, db: &Db, item: i64, file: &Path) -> (FakeMpv, String) {
    {
        let _adm = gate::admit_media(db, Duration::from_secs(1)).unwrap();
        assert_eq!(media_cmds::play_cache_item(st, db, item).unwrap().source(), "cache");
    }
    let token = st.plays.all().iter().find(|a| a.item_id == Some(item)).expect("playing").token.clone();
    (mpv_for(&file.to_string_lossy()), token)
}

pub fn percent(m: &FakeMpv, p: f64) {
    m.say(&format!(r#"{{"event":"property-change","name":"percent-pos","data":{p}}}"#));
    m.say(&format!(r#"{{"event":"property-change","name":"time-pos","data":{}}}"#, p * 14.0));
}

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap())
}

/// One stand-in mpv the app started.
#[derive(Clone)]
pub struct FakeMpv {
    pub pipe: String,
    pub file: String,
    pub player: Player,
    events: tokio::sync::mpsc::UnboundedSender<String>,
    pub quits: Arc<AtomicUsize>,
    /// mpv has opened the file: `track-list` shows a video track
    pub loaded: Arc<AtomicBool>,
    /// every command the app sent (one IPC client each), with when it came
    pub commands: Arc<Mutex<Vec<(Instant, String)>>>,
    /// its video filters now (as `get_property vf` answers)
    pub vf: Arc<Mutex<Vec<serde_json::Value>>>,
    /// phase 3a: the window it was told to draw into (`--wid`), and whether it is in the app's job object
    pub wid: Option<isize>,
    pub contain: bool,
    /// phase 3 OSC: the configuration folder it was started with (`--config-dir`)
    pub config_dir: Option<std::path::PathBuf>,
    /// phase 3d: the extra arguments (the theater's preload limits) and where it started
    pub extra_args: Vec<String>,
    pub start: Option<f64>,
}

/// What [`FakeMpv::hang_up`] sends down the events channel.
const HANG_UP: &str = "\u{0}hang up";

impl FakeMpv {
    /// mpv reports this (one JSON line) to the app's follower.
    pub fn say(&self, line: &str) {
        let _ = self.events.send(line.to_string());
    }

    /// Report 2.5 seconds of viewing across a pause and a seek.
    pub fn watch_with_pause_and_seek(&self) {
        let pos = |t: f64| self.say(&format!(r#"{{"event":"property-change","name":"time-pos","data":{t}}}"#));
        self.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
        pos(100.0);
        pos(100.5);
        pos(101.0); // 1.0 watched
        self.say(r#"{"event":"property-change","name":"pause","data":true}"#);
        pos(101.0);
        self.say(r#"{"event":"property-change","name":"pause","data":false}"#);
        pos(101.5); // 1.5
                    // A seek as mpv reports it: the target, then where it landed
        self.say(r#"{"event":"seek"}"#);
        pos(699.5); // a jump: nothing
        self.say(r#"{"event":"playback-restart"}"#);
        pos(700.0); // the landing: nothing
        pos(700.5); // 2.0
        pos(701.0); // 2.5
    }

    /// The IPC connection to the app's follower breaks (fix 4, R3-07)
    /// while the player keeps running: nothing more is reported, the pipe
    /// closes, the player's processes go on.
    pub fn hang_up(&self) {
        let _ = self.events.send(HANG_UP.to_string());
    }

    pub fn unregistered(&self) -> bool {
        !started().lock().unwrap().iter().any(|m| m.pipe == self.pipe)
    }

    /// The commands so far that contain `what`, with when they came.
    pub fn sent(&self, what: &str) -> Vec<Instant> {
        self.commands.lock().unwrap().iter().filter(|(_, c)| c.contains(what)).map(|(t, _)| *t).collect()
    }
}

/// What the stand-in reports as the display's refresh rate and the video's
/// own rate (a 144 Hz screen, a 23.976 fps episode, as measured).
pub const DISPLAY_FPS: f64 = 143.996;
pub const VIDEO_FPS: f64 = 24000.0 / 1001.0;

/// The answer of the stand-in to one command line. Its video filters
/// (`vf add` / `vf remove` by label) are kept in `vf`.
fn answer(line: &str, loaded: &AtomicBool, subs: &Mutex<Vec<String>>, vf: &Mutex<Vec<serde_json::Value>>) -> String {
    let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
    let cmd = v["command"].as_array().cloned().unwrap_or_default();
    let data = match (cmd.first().and_then(|c| c.as_str()), cmd.get(1).and_then(|c| c.as_str())) {
        (Some("get_property"), Some("track-list")) => {
            let mut t = vec![];
            if loaded.load(Ordering::SeqCst) {
                t.push(serde_json::json!({"id": 1, "type": "video"}));
            }
            for (i, p) in subs.lock().unwrap().iter().enumerate() {
                t.push(serde_json::json!({"id": i + 1, "type": "sub", "external": true, "external-filename": p}));
            }
            serde_json::Value::Array(t)
        }
        (Some("sub-add"), Some(p)) => {
            subs.lock().unwrap().push(p.to_string());
            serde_json::Value::Null
        }
        (Some("get_property"), Some("display-fps")) => serde_json::json!(DISPLAY_FPS),
        (Some("get_property"), Some("container-fps")) => serde_json::json!(VIDEO_FPS),
        (Some("get_property"), Some("vf")) => serde_json::Value::Array(vf.lock().unwrap().clone()),
        (Some("vf"), Some("add")) => {
            // "@label:name=key=value"
            let spec = cmd.get(2).and_then(|c| c.as_str()).unwrap_or_default();
            let (label, rest) = spec.strip_prefix('@').and_then(|r| r.split_once(':')).unwrap_or(("", spec));
            let (name, params) = rest.split_once('=').unwrap_or((rest, ""));
            let (k, v) = params.split_once('=').unwrap_or(("", ""));
            vf.lock().unwrap().push(serde_json::json!({"name": name, "label": label, "enabled": true, "params": {(k): v}}));
            serde_json::Value::Null
        }
        (Some("vf"), Some("remove")) => {
            let label = cmd.get(2).and_then(|c| c.as_str()).unwrap_or_default().trim_start_matches('@').to_string();
            vf.lock().unwrap().retain(|f| f["label"].as_str() != Some(label.as_str()));
            serde_json::Value::Null
        }
        _ => serde_json::Value::Null,
    };
    format!("{}\n", serde_json::json!({"request_id": 4242, "error": "success", "data": data}))
}

fn started() -> &'static Mutex<Vec<FakeMpv>> {
    static S: OnceLock<Mutex<Vec<FakeMpv>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// The stand-in the app started for `file` (the stream URL or the path).
pub fn mpv_for(file: &str) -> FakeMpv {
    for _ in 0..100 {
        if let Some(m) = started().lock().unwrap().iter().rev().find(|m| m.file == file) {
            return m.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("no mpv was started for {file}");
}

/// The stand-in the app started with IPC pipe `pipe` (phase 3d: a theater
/// play's URL is made at play time, its pipe is in the now-playing record).
pub fn mpv_by_pipe(pipe: &str) -> FakeMpv {
    started().lock().unwrap().iter().find(|m| m.pipe == pipe).cloned().unwrap_or_else(|| panic!("no mpv with pipe {pipe}"))
}

/// A process that stays alive (the mpv window left open), started like
/// the app starts mpv: `cmd` that starts `ping` (so it is a launcher whose
/// own child is the long-running process). For a BT or cache play it runs
/// in a job object like a real player (R3-07). Ended by the app (its own
/// child) or at the end of the test by its handle.
pub fn lingering(contain: bool) -> Player {
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/C", "ping", "-n", "120", "127.0.0.1"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    if contain {
        Player::spawn_contained(&mut cmd).unwrap()
    } else {
        Player::new(cmd.spawn().unwrap())
    }
}

static N: AtomicUsize = AtomicUsize::new(0);

/// What the app calls instead of starting mpv.
pub fn spawn(req: &PlayRequest) -> anyhow::Result<Session> {
    let file = player::target(req);
    let pipe = format!(r"\\.\pipe\anime-desktop-fake-mpv-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let quits = Arc::new(AtomicUsize::new(0));
    let loaded = Arc::new(AtomicBool::new(false));
    let commands: Arc<Mutex<Vec<(Instant, String)>>> = Arc::default();
    let subs: Arc<Mutex<Vec<String>>> = Arc::default();
    let vf: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let first = rt().block_on(async { ServerOptions::new().first_pipe_instance(true).create(&pipe) })?;
    let (name, q) = (pipe.clone(), quits.clone());
    let (ld, cm, vfs) = (loaded.clone(), commands.clone(), vf.clone());
    let (quit_tx, mut quit_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let player = lingering(req.contain);
    let server = rt().spawn(async move {
        // the app's follower is the client that observes properties; a
        // command (`ipc_command`, one connection each) may connect before it
        // under load — it is answered and the next client is waited for
        // (fix 1: the first client was taken for the follower, so an early
        // command made the real follower be answered and closed, which ended
        // the play; `r3_08` failed now and then in a parallel run)
        let mut server = first;
        let mut follower = loop {
            if server.connect().await.is_err() {
                return;
            }
            let mut r = BufReader::new(server);
            let mut line = String::new();
            if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                // hung up without a word: wait for the next client
                let Ok(next) = ServerOptions::new().create(&name) else { return };
                server = next;
                continue;
            }
            if line.contains("observe_property") {
                break r.into_inner();
            }
            cm.lock().unwrap().push((Instant::now(), line.trim().to_string()));
            if line.contains("\"quit\"") {
                q.fetch_add(1, Ordering::SeqCst);
                let _ = quit_tx.send(());
            }
            let a = answer(&line, &ld, &subs, &vfs);
            let _ = r.get_mut().write_all(a.as_bytes()).await;
            drop(r);
            let Ok(next) = ServerOptions::new().create(&name) else { return };
            server = next;
        };
        // every later client is one command (ipc_command): answered "success"
        let cmd_name = name.clone();
        let commands = async move {
            let mut clients = tokio::task::JoinSet::new();
            loop {
                let Ok(s) = ServerOptions::new().create(&cmd_name) else { return };
                if s.connect().await.is_err() {
                    return;
                }
                let (q, quit_tx, ld, cm, subs, vfs) = (q.clone(), quit_tx.clone(), ld.clone(), cm.clone(), subs.clone(), vfs.clone());
                while clients.try_join_next().is_some() {}
                clients.spawn(async move {
                    let mut r = BufReader::new(s);
                    let mut line = String::new();
                    if r.read_line(&mut line).await.unwrap_or(0) > 0 {
                        cm.lock().unwrap().push((Instant::now(), line.trim().to_string()));
                        if line.contains("\"quit\"") {
                            q.fetch_add(1, Ordering::SeqCst);
                            let _ = quit_tx.send(());
                        }
                        let a = answer(&line, &ld, &subs, &vfs);
                        let _ = r.get_mut().write_all(a.as_bytes()).await;
                    }
                });
            }
        };
        let events = async move {
            loop {
                tokio::select! {
                    l = rx.recv() => match l {
                        Some(l) if l == HANG_UP => return,
                        Some(l) => {
                            if follower.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                                return;
                            }
                        }
                        None => return,
                    },
                    _ = quit_rx.recv() => {
                        // mpv quits: its last report, then the pipe closes
                        let _ = follower.write_all(b"{\"event\":\"end-file\",\"reason\":\"quit\",\"playlist_entry_id\":1}\n").await;
                        return;
                    }
                }
            }
        };
        // A broken follower does not stop a live player's command pipe.
        tokio::join!(commands, events);
    });
    started().lock().unwrap().push(FakeMpv {
        pipe: pipe.clone(),
        file: file.clone(),
        player: player.clone(),
        events: tx,
        quits,
        loaded,
        commands,
        vf,
        wid: req.wid,
        contain: req.contain,
        config_dir: req.config_dir.clone(),
        extra_args: req.extra_args.clone(),
        start: req.start,
    });
    let (process, name) = (player.clone(), pipe.clone());
    rt().spawn(async move {
        while !process.gone() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        server.abort();
        let _ = server.await;
        started().lock().unwrap().retain(|m| m.pipe != name);
    });
    Ok(Session { player, pipe, file })
}

/// A torrent of made-up data: the files (relative path, length) under
/// `dir/<name>/`, or one file `dir/<name>` when there is a single one with
/// no folder. Returns the torrent's bytes.
pub fn made_up_torrent(dir: &Path, name: &str, files: &[(&str, usize)]) -> Vec<u8> {
    let single = files.len() == 1 && files[0].0.is_empty();
    let root = dir.join(name);
    for (i, (rel, len)) in files.iter().enumerate() {
        let p = if single { root.clone() } else { root.join(rel) };
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut x = 0x9e3779b97f4a7c15u64.wrapping_mul(i as u64 + 1);
        let data: Vec<u8> = (0..*len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        std::fs::write(&p, data).unwrap();
    }
    let t = rt()
        .block_on(async {
            let spawner = librqbit::spawn_utils::BlockingSpawner::new(1);
            librqbit::create_torrent(&root, librqbit::CreateTorrentOptions { name: None, trackers: vec![], piece_length: Some(64 * 1024) }, &spawner).await
        })
        .unwrap();
    t.as_bytes().unwrap().to_vec()
}

// ------------------------------------------------------------ a disk that stops answering

/// A file whose next open by anyone else waits until this is released: a
/// batch oplock (what Windows gives a program that caches a file). Opening
/// it again (`File::create`) blocks inside Windows until the oplock goes,
/// like a write to a disk that stopped answering (R3-02, R3-06).
pub struct StuckFile(isize, isize);

impl Drop for StuckFile {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        // SAFETY: our own handles, closed once
        unsafe {
            CloseHandle(self.0 as HANDLE);
            CloseHandle(self.1 as HANDLE);
        }
    }
}

/// Make `path` (created empty if missing) a [`StuckFile`].
pub fn stuck(path: &Path) -> StuckFile {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_IO_PENDING, ERROR_OPLOCK_NOT_GRANTED, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Ioctl::FSCTL_REQUEST_BATCH_OPLOCK;
    use windows_sys::Win32::System::Threading::CreateEventW;
    use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    if !path.exists() {
        std::fs::write(path, b"").unwrap();
    }
    let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: plain Win32 calls; the OVERLAPPED lives as long as the oplock (leaked with it)
    unsafe {
        let h = CreateFileW(
            w.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        );
        assert!(h != INVALID_HANDLE_VALUE, "open {}", path.display());
        let ev = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        let ov: &'static mut OVERLAPPED = Box::leak(Box::new(std::mem::zeroed()));
        ov.hEvent = ev;
        // Not granted while anyone else has the file open: a virus scanner looks at a file just
        // made for a moment.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let ok = DeviceIoControl(h, FSCTL_REQUEST_BATCH_OPLOCK, std::ptr::null(), 0, std::ptr::null_mut(), 0, std::ptr::null_mut(), ov);
            let error = GetLastError();
            if ok == 0 && error == ERROR_IO_PENDING {
                break;
            }
            assert!(ok == 0 && error == ERROR_OPLOCK_NOT_GRANTED && std::time::Instant::now() < until, "no oplock on {}: {error}", path.display());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        StuckFile(h as isize, ev as isize)
    }
}

// ------------------------------------------------------------ processes

/// The processes whose parent is `pid`.
pub fn children_of(pid: u32) -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    let mut out = vec![];
    // SAFETY: a process snapshot, closed below
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut e) != 0;
        while more {
            if e.th32ParentProcessID == pid {
                out.push(e.th32ProcessID);
            }
            more = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    out
}

/// How many threads this process has now (phase 3 OSC fix 1: a flood of
/// bar messages must not become a flood of threads).
pub fn thread_count() -> usize {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32};
    let me = std::process::id();
    let mut n = 0;
    // SAFETY: a thread snapshot, closed below
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            panic!("thread snapshot failed: {}", std::io::Error::last_os_error());
        }
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snap, &mut e) != 0;
        while more {
            if e.th32OwnerProcessID == me {
                n += 1;
            }
            more = Thread32Next(snap, &mut e) != 0;
        }
        let error = GetLastError();
        CloseHandle(snap);
        assert_eq!(error, ERROR_NO_MORE_FILES, "thread enumeration failed: {}", std::io::Error::from_raw_os_error(error as i32));
        assert!(n > 0, "snapshot contains no threads for the current process");
    }
    n
}

/// The process `pid` is running.
pub fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};
    // SAFETY: plain calls; the handle is closed
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return false;
        }
        let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        running
    }
}

/// End a process this test started (by its id; only ones the test made).
pub fn end_process(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    // SAFETY: plain calls; the handle is closed
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
}

/// Wait up to `secs` for `f`.
pub fn wait(what: &str, secs: f64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed().as_secs_f64() < secs, "{what}: not within {secs} s");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
