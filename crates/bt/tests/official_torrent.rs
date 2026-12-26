//! The real engine with the official *Tears of Steel* torrent (Blender
//! Foundation, CC-BY 3.0, linked from mango.blender.org/download; info hash
//! 02767050e0be2fd4db9a2ad6c12416ac806ed6ed). No other real torrent is
//! ever used in tests (the others are made up in the test from random data).
//!
//! * `the_official_torrent_without_any_network`: always runs. No DHT, no
//!   trackers, no listener, no peers: nothing leaves the machine.
//! * `local_swarm_*` (ignored; run by hand): the same file, fetched over
//!   HTTP from the official mirror and checked against the torrent's piece
//!   hashes, is seeded by a second engine on 127.0.0.1 only. Measures the
//!   start-up time with mpv. Every download is deleted after.
//! * `h04_*`: always runs, offline. Torrents made up in the test (never
//!   downloaded from anywhere) whose file names Windows would open outside
//!   the cache folder.
//!   `TOS_FILE=<…/tears_of_steel_1080p.webm> MPV=<mpv.exe> cargo test -p
//!   anime-bt --test official_torrent -- --ignored --nocapture --test-threads 1`

use anime_bt::{check_torrent_bytes, Engine, EngineConfig, Meta, Source, TorrentFile, APP_UPLOAD_LIMIT, PACE_BURST};
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TOS_HASH: &str = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";
const TOS_LEN: u64 = 571_346_576;
const TOS_NAME: &str = "tears_of_steel_1080p.webm";

fn torrent_bytes() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tears_of_steel_1080p.webm.torrent")).unwrap()
}

fn offline(root: &Path) -> EngineConfig {
    EngineConfig { cache_root: root.to_path_buf(), upload_limit_bps: APP_UPLOAD_LIMIT, dht: false, trackers: false, listen: None }
}

#[test]
fn the_official_torrent_without_any_network() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::start(offline(tmp.path())).unwrap();
    assert_eq!(e.upload_limit(), 100 * 1024);
    assert!(e.listen_addr().is_none(), "no listener in this test");
    let meta = e.inspect(&Source::Torrent(torrent_bytes()), &[], Duration::from_secs(10)).unwrap();
    assert_eq!(meta.info_hash, TOS_HASH);
    assert_eq!(meta.files.len(), 1);
    assert_eq!(meta.files[0].path, TOS_NAME);
    assert_eq!(meta.files[0].len, TOS_LEN);
    assert!(e.running().is_empty(), "inspecting adds nothing");
    let dir = tmp.path().join(TOS_HASH);
    let id = e.add(&meta, &dir, 0, &[]).unwrap();
    assert_eq!(e.running(), vec![id]);
    let st = e.stats(id).unwrap();
    assert_eq!((st.have_bytes, st.uploaded_bytes, st.finished), (0, 0, false));
    assert_eq!(st.total_bytes, TOS_LEN);
    let url = e.stream_url(id, 0).unwrap();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(url.ends_with("/tears_of_steel_1080p.webm"));
    // adding it again (a second play) is the same torrent
    assert_eq!(e.add(&meta, &dir, 0, &[]).unwrap(), id);
    // the end of playback takes it out of the session
    e.stop(id).unwrap();
    assert!(e.running().is_empty());
    assert!(e.stats(id).is_none());
    e.stop(id).unwrap(); // twice is fine
                         // closing stops everything; the engine cannot be used after
    e.close_all();
    assert!(e.is_closed());
    assert!(e.inspect(&Source::Torrent(torrent_bytes()), &[], Duration::from_secs(1)).is_err());
    drop(e);
}

#[test]
fn failed_initial_check_keeps_the_cache_and_allows_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::start(offline(tmp.path())).unwrap();
    // A readable piece with no expected hash fails during the initial check, after insertion.
    let bytes = b"d4:infod6:lengthi1e4:name5:a.bin12:piece lengthi16384e6:pieces0:ee";
    let meta = e.inspect(&Source::Torrent(bytes.to_vec()), &[], Duration::from_secs(10)).unwrap();
    let cached = tmp.path().join("a.bin");
    std::fs::write(&cached, b"x").unwrap();
    let err = e.add(&meta, tmp.path(), 0, &[]).unwrap_err();
    assert!(err.to_string().contains("piece index invalid"), "{err:#}");
    assert_eq!(e.find(&meta.info_hash), None);
    assert_eq!(std::fs::read(cached).unwrap(), b"x");

    // In an empty folder there is no cached piece to check.
    let id = e.add(&meta, &tmp.path().join("retry"), 0, &[]).unwrap();
    assert_eq!(e.find(&meta.info_hash), Some(id));
}

#[test]
fn upload_cap_must_cover_the_session_burst_and_minimum_rate() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    for cap in [0, 8192, PACE_BURST] {
        assert!(Engine::start(EngineConfig { upload_limit_bps: cap, ..offline(&root) }).is_err());
    }
    assert!(!root.exists());
    let e = Engine::start(EngineConfig { upload_limit_bps: PACE_BURST + 1, ..offline(&root) }).unwrap();
    assert_eq!(e.upload_limit(), PACE_BURST + 1);
}

// ------------------------------------------------------------ local swarm (by hand)

fn env_path(k: &str) -> Option<PathBuf> {
    std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_file())
}

fn local(root: &Path, upload: u32) -> EngineConfig {
    EngineConfig { cache_root: root.to_path_buf(), upload_limit_bps: upload, dht: false, trackers: false, listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))) }
}

fn seed_copy(file: &Path, work: &Path) -> PathBuf {
    // The engine opens the metadata's file name for writing and may resize it.
    let root = work.join("seed");
    std::fs::create_dir(&root).unwrap();
    let mut source = std::fs::File::open(file).unwrap();
    let mut copy = std::fs::File::create_new(root.join(TOS_NAME)).unwrap();
    std::io::copy(&mut source, &mut copy).unwrap();
    root
}

#[test]
fn seeding_uses_an_independent_copy_of_the_supplied_file() {
    let source = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let file = source.path().join("renamed.webm");
    let sibling = source.path().join(TOS_NAME);
    std::fs::write(&file, b"input").unwrap();
    std::fs::write(&sibling, b"unrelated").unwrap();
    let root = seed_copy(&file, work.path());
    assert!(root.starts_with(work.path()));
    assert_eq!(std::fs::read(root.join(TOS_NAME)).unwrap(), b"input");
    std::fs::write(root.join(TOS_NAME), b"").unwrap();
    assert_eq!(std::fs::read(file).unwrap(), b"input");
    assert_eq!(std::fs::read(sibling).unwrap(), b"unrelated");
}

/// The seeder: the official file in its own folder (its cache root),
/// checked against the torrent, uploading at most 2 MiB/s (the prototype's
/// controlled seeder).
fn seeder(file: &Path, work: &Path) -> (Engine, SocketAddr) {
    let root = seed_copy(file, work);
    let e = Engine::start(local(&root, 2 * 1024 * 1024)).unwrap();
    let meta = e.inspect(&Source::Torrent(torrent_bytes()), &[], Duration::from_secs(10)).unwrap();
    let id = e.add(&meta, &root, 0, &[]).unwrap();
    let t = Instant::now();
    while !e.stats(id).unwrap().finished {
        assert!(t.elapsed() < Duration::from_secs(300), "the file does not match the torrent");
        std::thread::sleep(Duration::from_millis(200));
    }
    println!("{{\"seeder_ready_s\":{:.1}}}", t.elapsed().as_secs_f64());
    let addr = e.listen_addr().unwrap();
    (e, addr)
}

struct Mpv {
    child: std::process::Child,
    pipe: String,
}

impl Mpv {
    fn start(mpv: &Path, url: &str) -> Mpv {
        let pipe = format!(r"\\.\pipe\anime-bt-test-{}-{}", std::process::id(), rand_tag());
        let child = std::process::Command::new(mpv)
            .args(["--no-config", "--vo=null", "--ao=null", "--idle=no", "--keep-open=no", &format!("--input-ipc-server={pipe}"), "--", url])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        Mpv { child, pipe }
    }

    /// Seconds until mpv's playback position moved 0.5 s past where it started.
    fn wait_playing(self, timeout: Duration) -> Option<f64> {
        let t0 = Instant::now();
        let mut pipe = loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(&self.pipe) {
                Ok(f) => break f,
                Err(_) if t0.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => return None,
            }
        };
        writeln!(pipe, r#"{{"command":["observe_property",1,"time-pos"]}}"#).ok()?;
        wait_for_position(BufReader::new(pipe), t0, timeout, || drop(self))
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for_position(reader: impl BufRead + Send, t0: Instant, timeout: Duration, quit: impl FnOnce()) -> Option<f64> {
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let mut first = None;
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let Ok(p) = serde_json_lite(&line) else { continue };
                if p - *first.get_or_insert(p) >= 0.5 {
                    let _ = tx.send(t0.elapsed());
                    break;
                }
            }
        });
        let elapsed = rx.recv_timeout(timeout.saturating_sub(t0.elapsed())).ok();
        // Closing mpv's end of a silent pipe unblocks lines() before the scope joins the reader.
        quit();
        elapsed.filter(|d| *d <= timeout).map(|d| d.as_secs_f64())
    })
}

#[test]
fn partial_mpv_event_times_out_and_closes_the_pipe() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"{").unwrap();
    let timeout = Duration::from_millis(20);
    let t0 = Instant::now();
    assert_eq!(wait_for_position(BufReader::new(reader), t0, timeout, || drop(writer)), None);
    assert!(t0.elapsed() >= timeout);
}

/// time-pos out of an mpv event line, without a JSON dependency.
fn serde_json_lite(line: &str) -> Result<f64, ()> {
    if !line.contains("\"time-pos\"") || !line.contains("property-change") {
        return Err(());
    }
    let i = line.find("\"data\":").ok_or(())? + 7;
    let rest = &line[i..];
    let end = rest.find([',', '}']).ok_or(())?;
    rest[..end].trim().parse().map_err(|_| ())
}

fn rand_tag() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()
}

#[test]
#[ignore = "needs TOS_FILE (the official file) and MPV; run by hand"]
fn local_swarm_start_up_time_with_mpv() {
    let (Some(file), Some(mpv)) = (env_path("TOS_FILE"), env_path("MPV")) else { panic!("set TOS_FILE and MPV") };
    let work = tempfile::tempdir().unwrap();
    let (seed, seed_addr) = seeder(&file, work.path());
    let mut times = vec![];
    for run in 0..5 {
        // a cold engine and an empty folder every time
        let root = work.path().join(format!("leech-{run}"));
        let e = Engine::start(local(&root, APP_UPLOAD_LIMIT)).unwrap();
        let t0 = Instant::now();
        let meta = e.inspect(&Source::Torrent(torrent_bytes()), &[], Duration::from_secs(10)).unwrap();
        let id = e.add(&meta, &root.join(TOS_HASH), 0, &[seed_addr]).unwrap();
        let url = e.stream_url(id, 0).unwrap();
        let m = Mpv::start(&mpv, &url);
        let played = m.wait_playing(Duration::from_secs(60));
        let total = t0.elapsed().as_secs_f64();
        let st = e.stats(id).unwrap();
        e.stop(id).unwrap();
        e.close_all();
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
        println!(
            "{{\"run\":{run},\"start_up_s\":{},\"downloaded_bytes\":{},\"uploaded_bytes\":{},\"data_deleted\":{}}}",
            played.map(|p| format!("{p:.2}")).unwrap_or("null".into()),
            st.have_bytes,
            st.uploaded_bytes,
            !root.exists()
        );
        let _ = total;
        times.push(played.expect("mpv started playing"));
    }
    times.sort_by(f64::total_cmp);
    println!("{{\"start_up_median_s\":{:.2},\"min\":{:.2},\"max\":{:.2}}}", times[2], times[0], times[4]);
    assert!(times[2] <= 8.0, "median start-up within the prototype's 8 s bar");
    seed.close_all();
}

// The upload cap on a real connection: tests/upload_cap.rs (made-up data on
// 127.0.0.1, every run; it replaced the by-hand swarm measure, fix 2).

// ------------------------------------------------------------ H04 (always runs, offline)

fn bstr(b: &[u8]) -> Vec<u8> {
    let mut v = format!("{}:", b.len()).into_bytes();
    v.extend_from_slice(b);
    v
}

/// A made-up two-file torrent: `bad` (1 byte) and `ok.mkv` (16 KiB). Never
/// downloaded from anywhere; there are no peers.
fn forged(bad: &str) -> Vec<u8> {
    let mut files = b"l".to_vec();
    for (name, len) in [(bad, 1u64), ("ok.mkv", 16384)] {
        files.extend_from_slice(format!("d6:lengthi{len}e4:pathl").as_bytes());
        files.extend(bstr(name.as_bytes()));
        files.extend_from_slice(b"ee");
    }
    files.push(b'e');
    let mut info = b"d5:files".to_vec();
    info.extend(files);
    info.extend_from_slice(b"4:name");
    info.extend(bstr(b"forged"));
    info.extend_from_slice(b"12:piece lengthi16384e6:pieces");
    info.extend(bstr(&[7u8; 40]));
    info.push(b'e');
    let mut t = b"d4:info".to_vec();
    t.extend(info);
    t.push(b'e');
    t
}

/// Review H04: a torrent's file name with a drive prefix (`C:x` — relative to
/// that drive's current folder, which `PathBuf::push` lets replace the cache
/// folder), a stream (`a:b`), a device (`CON`) or a trailing dot or space is
/// refused before anything is written; so is a folder outside the cache.
#[test]
fn h04_torrent_file_names_windows_would_open_elsewhere_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    // `C:x` resolves against the current folder of drive C: make that a test folder
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let was = std::env::current_dir().unwrap();
    std::env::set_current_dir(&cwd).unwrap();
    let drive = cwd.to_string_lossy().chars().next().unwrap();
    let root = tmp.path().join("cache");
    let e = Engine::start(offline(&root)).unwrap();
    let bad = [format!("{drive}:evil.bin"), "evil.bin:stream".to_string(), "CON".to_string(), "evil.bin.".to_string(), "evil.bin ".to_string()];
    let mut refused = vec![];
    for name in &bad {
        let t = forged(name);
        assert!(check_torrent_bytes(&t).is_err(), "{name:?}");
        let inspected = e.inspect(&Source::Torrent(t.clone()), &[], Duration::from_secs(10));
        // even with a file list that hides the bad name
        let meta = Meta {
            info_hash: "ab".repeat(20),
            name: "forged".into(),
            files: vec![TorrentFile { index: 1, path: "ok.mkv".into(), len: 16384 }],
            torrent_bytes: t,
            seen_peers: vec![],
        };
        let added = e.add(&meta, &root.join("ab".repeat(20)), 1, &[]);
        refused.push((name.clone(), inspected.is_err(), added.is_err()));
    }
    // a good torrent, but a folder outside the cache root
    let meta = e.inspect(&Source::Torrent(torrent_bytes()), &[], Duration::from_secs(10)).unwrap();
    let outside = e.add(&meta, &tmp.path().join("outside"), 0, &[]);
    e.close_all();
    drop(e);
    let escaped: Vec<String> = std::fs::read_dir(&cwd).unwrap().flatten().map(|x| x.file_name().to_string_lossy().to_string()).collect();
    std::env::set_current_dir(was).unwrap();
    for (name, inspect_refused, add_refused) in &refused {
        assert!(inspect_refused, "{name:?}: inspect accepted it");
        assert!(add_refused, "{name:?}: add accepted it");
    }
    assert!(escaped.is_empty(), "files written outside the cache: {escaped:?}");
    assert!(outside.is_err(), "a folder outside the cache root");
    assert!(!tmp.path().join("outside").exists());
}
