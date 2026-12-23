//! Test helpers: a torrent of made-up data, a seeder engine on 127.0.0.1, and
//! a minimal BitTorrent peer (handshake, interested, requests, pieces) that
//! records when each piece's payload arrived. Nothing leaves the machine.

#![allow(dead_code)]

use anime_bt::{Engine, EngineConfig, Meta, Source};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PIECE: u32 = 256 * 1024;
pub const CHUNK: u32 = 16 * 1024;

/// `len` bytes of pseudo-random data in `dir/name`, and a torrent of it.
pub fn made_up_torrent(dir: &Path, name: &str, len: usize, seed: u64) -> (PathBuf, Vec<u8>) {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let data: Vec<u8> = (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    std::fs::write(&p, data).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let t = rt
        .block_on(async {
            let spawner = librqbit::spawn_utils::BlockingSpawner::new(1);
            librqbit::create_torrent(&p, librqbit::CreateTorrentOptions { name: None, trackers: vec![], piece_length: Some(PIECE) }, &spawner).await
        })
        .unwrap();
    (p, t.as_bytes().unwrap().to_vec())
}

pub fn seeder_config(root: &Path) -> EngineConfig {
    EngineConfig { cache_root: root.to_path_buf(), upload_limit_bps: anime_bt::APP_UPLOAD_LIMIT, dht: false, trackers: false, listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))) }
}

/// Seed a made-up file from `cache/<info hash>/<name>` (the app's layout);
/// returns the torrent's id in the engine and its metadata.
pub fn seed(e: &Engine, cache: &Path, name: &str, len: usize, seed_: u64) -> (usize, Meta) {
    let tmp = cache.parent().unwrap().join(format!("src-{seed_}"));
    let (file, bytes) = made_up_torrent(&tmp, name, len, seed_);
    let meta = e.inspect(&Source::Torrent(bytes), &[], Duration::from_secs(10)).unwrap();
    let dir = cache.join(&meta.info_hash);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::rename(&file, dir.join(name)).unwrap();
    let id = e.add(&meta, &dir, 0, &[]).unwrap();
    let t = Instant::now();
    while !e.stats(id).unwrap().finished {
        assert!(t.elapsed() < Duration::from_secs(60), "the seeder never checked its data");
        std::thread::sleep(Duration::from_millis(50));
    }
    (id, meta)
}

fn hash20(hex: &str) -> [u8; 20] {
    let mut out = [0u8; 20];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    out
}

/// How a fake peer behaves.
#[derive(Clone)]
pub struct Plan {
    /// requests sent at once at the start
    pub burst: usize,
    /// requests kept in flight (one more per piece received); 0 = only the burst
    pub in_flight: usize,
    /// stop reading the socket between these two times (seconds from t0)
    pub stall: Option<(f64, f64)>,
    pub until: f64,
}

/// What a fake peer saw: (time from t0, payload bytes) per piece.
#[derive(Default)]
pub struct Seen {
    pub pieces: Mutex<Vec<(f64, u64)>>,
    pub connected: AtomicBool,
    pub requested: AtomicUsize,
}

/// A peer that connects to `addr` for the torrent `meta` and asks for its
/// chunks as planned. Runs until `plan.until`.
pub fn fake_peer(addr: SocketAddr, meta: &Meta, plan: Plan, t0: Instant, tag: u8) -> (Arc<Seen>, std::thread::JoinHandle<()>) {
    let seen = Arc::new(Seen::default());
    let s2 = seen.clone();
    let info = hash20(&meta.info_hash);
    let total: u64 = meta.files.iter().map(|f| f.len).sum();
    let h = std::thread::spawn(move || {
        let mut sock = TcpStream::connect(addr).unwrap();
        sock.set_nodelay(true).unwrap();
        let mut hs = vec![19u8];
        hs.extend_from_slice(b"BitTorrent protocol");
        hs.extend_from_slice(&[0u8; 8]);
        hs.extend_from_slice(&info);
        let mut id = *b"-XX0001-000000000000";
        id[19] = b'a' + tag;
        hs.extend_from_slice(&id);
        sock.write_all(&hs).unwrap();
        let mut back = [0u8; 68];
        sock.read_exact(&mut back).unwrap();
        assert_eq!(&back[28..48], &info);
        s2.connected.store(true, Ordering::SeqCst);
        // interested
        sock.write_all(&[0, 0, 0, 1, 2]).unwrap();
        // every chunk of the torrent, in order, over and over
        let chunks: Vec<(u32, u32, u32)> = (0..total.div_ceil(PIECE as u64))
            .flat_map(|p| {
                let plen = (total - p * PIECE as u64).min(PIECE as u64) as u32;
                (0..plen.div_ceil(CHUNK)).map(move |c| (p as u32, c * CHUNK, (plen - c * CHUNK).min(CHUNK)))
            })
            .collect();
        let mut next = 0usize;
        let mut writer = sock.try_clone().unwrap();
        let mut request = |n: usize, next: &mut usize| {
            let mut buf = vec![];
            for _ in 0..n {
                let (i, b, l) = chunks[*next % chunks.len()];
                *next += 1;
                buf.extend_from_slice(&13u32.to_be_bytes());
                buf.push(6);
                buf.extend_from_slice(&i.to_be_bytes());
                buf.extend_from_slice(&b.to_be_bytes());
                buf.extend_from_slice(&l.to_be_bytes());
            }
            let _ = writer.write_all(&buf);
            s2.requested.fetch_add(n, Ordering::SeqCst);
        };
        request(plan.burst.max(plan.in_flight), &mut next);
        sock.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let mut got = 0usize;
        let mut last_top_up = Instant::now();
        let mut buf = vec![];
        let mut tmp = vec![0u8; 64 * 1024];
        while t0.elapsed().as_secs_f64() < plan.until {
            let now = t0.elapsed().as_secs_f64();
            if plan.stall.is_some_and(|(a, b)| now >= a && now < b) {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            match sock.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
            // whole messages
            loop {
                if buf.len() < 4 {
                    break;
                }
                let len = u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize;
                if buf.len() < 4 + len {
                    break;
                }
                if len > 9 && buf[4] == 7 {
                    let payload = (len - 9) as u64;
                    s2.pieces.lock().unwrap().push((t0.elapsed().as_secs_f64(), payload));
                    got += 1;
                    if plan.in_flight > 0 {
                        request(1, &mut next);
                    }
                }
                buf.drain(..4 + len);
            }
            // dropped requests are never answered: top up now and then
            if plan.in_flight > 0 && last_top_up.elapsed() > Duration::from_secs(1) {
                request(plan.in_flight, &mut next);
                last_top_up = Instant::now();
            }
        }
        let _ = got;
    });
    (seen, h)
}

/// The most bytes in any window of `w` seconds, over (time, bytes) events
/// (windows start at an event).
pub fn worst_window(ev: &[(f64, u64)], w: f64) -> (f64, u64) {
    let mut ev = ev.to_vec();
    ev.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best = (0.0, 0);
    let mut j = 0;
    let mut sum = 0u64;
    for i in 0..ev.len() {
        while j < ev.len() && ev[j].0 < ev[i].0 + w {
            sum += ev[j].1;
            j += 1;
        }
        if sum > best.1 {
            best = (ev[i].0, sum);
        }
        sum -= ev[i].1;
    }
    best
}

/// The most a counter sampled over time grew in any window of `w` seconds.
pub fn worst_growth(samples: &[(f64, u64)], w: f64) -> (f64, u64) {
    let mut best = (0.0, 0);
    for (i, (t, v)) in samples.iter().enumerate() {
        // the last sample before t + w (samples are dense: every few ms)
        let end = samples[i..].iter().take_while(|(u, _)| *u <= t + w).last().map(|(_, x)| *x).unwrap_or(*v);
        if end - v > best.1 {
            best = (*t, end - v);
        }
    }
    best
}
