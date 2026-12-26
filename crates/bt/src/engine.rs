//! librqbit, used as a library (prototype report §3: rqbit 9.1 streams
//! well and its upload limit is accurate).
//!
//! The session is made with the app's rules and nothing else:
//! * no persistence, no fast-resume, DHT without a state file: nothing
//!   carries over to the next start, so nothing ever resumes by itself;
//! * upload capped (100 KiB/s in the app) for the whole session — every peer
//!   of every torrent together — where the bytes are written to a socket
//!   (patched librqbit, `upload_pace`), with a bounded queue of what peers
//!   asked for (see [`paced_rate`]);
//! * no UPnP port forwarding, no local service discovery;
//! * torrents are only added by [`Engine::add`]; [`Engine::stop`] takes one
//!   out of the session (no peers, no upload; the files stay for the cache);
//! * every file name of a torrent is checked before anything is written,
//!   files only go into a folder inside the cache root, and nothing is added
//!   while the cache, or any folder above it up to the disk's root, holds a
//!   link of any kind (reviews H04, R3-04).

use crate::server::{BoxFuture, Opened, Opener, Server};
use anime_core::fs_safe;
use anyhow::{bail, Context, Result};
use librqbit::api::TorrentIdOrHash;
use librqbit::dht::Id20;
use librqbit::limits::LimitsConfig;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerMode, ListenerOptions, Session, SessionOptions};
use serde::Serialize;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// default folder (each torrent gets its own `output_folder` anyway);
    /// files are only written inside it
    pub cache_root: PathBuf,
    /// Maximum bytes uploaded in any second. Must exceed [`PACE_BURST`]
    /// to leave room for the minimum pacing rate of 1 B/s.
    pub upload_limit_bps: u32,
    pub dht: bool,
    pub trackers: bool,
    /// accept incoming peer connections on this address (port 0 = random)
    pub listen: Option<SocketAddr>,
}

/// 100 KiB/s: the owner's upload cap while downloading (2026-11-27).
pub const APP_UPLOAD_LIMIT: u32 = 100 * 1024;

/// Most shared data the session's pace lets out at once (one 16 KiB chunk).
pub const PACE_BURST: u32 = 16 * 1024;

/// The rate the session's upload pace runs at for a cap (review H03).
/// librqbit (patched, `third_party/librqbit-9.1.0/src/upload_pace.rs`)
/// spends tokens only on bytes a socket accepted, one bucket for all peers
/// and torrents, so in any window of `t` seconds at most
/// `PACE_BURST + rate * t` bytes of shared data are handed to the network.
/// For `cap > PACE_BURST`, even with a minimum rate of 1 B/s this is at most
/// `cap * t` for every window of one second or more. For the app: 81,920 B/s; at most 98,304 B
/// in any one second.
pub fn paced_rate(cap: u32) -> u32 {
    cap.saturating_sub(PACE_BURST).saturating_sub(cap / 25).max(1)
}

/// The session's limits for a cap (the rate of its upload pace).
pub fn upload_limits(cap: u32) -> LimitsConfig {
    LimitsConfig { upload_bps: NonZeroU32::new(paced_rate(cap)), download_bps: None }
}

/// Review H04: every file of a torrent, as librqbit will put it on disk, is a
/// plain relative path (no drive prefix, device name, stream, `..`, trailing
/// dot or space), and none is a symlink entry.
pub fn check_torrent_bytes(bytes: &[u8]) -> Result<()> {
    let t = librqbit::torrent_from_bytes(bytes).map_err(|e| anyhow::anyhow!("看不懂這個種子：{e}"))?;
    let info = t.info.data.validate().map_err(|e| anyhow::anyhow!("種子不合格：{e}"))?;
    check_files(&info)
}

fn check_files<B: AsRef<[u8]>>(info: &librqbit::ValidatedTorrentMetaV1Info<B>) -> Result<()> {
    for d in info.iter_file_details() {
        let parts = d.filename.to_vec();
        if d.attrs().symlink {
            bail!("種子裡有連結檔（{}），不使用", parts.join("/"));
        }
        fs_safe::check_components(&parts).with_context(|| format!("種子裡的檔名不安全，不使用：{}", parts.join("/").escape_default()))?;
    }
    Ok(())
}

impl EngineConfig {
    /// What the app uses.
    pub fn app(cache_root: PathBuf) -> EngineConfig {
        EngineConfig { cache_root, upload_limit_bps: APP_UPLOAD_LIMIT, dht: true, trackers: true, listen: Some(SocketAddr::from(([0, 0, 0, 0], 0))) }
    }
}

/// What a torrent is, before anything is downloaded.
#[derive(Debug, Clone)]
pub enum Source {
    /// the bytes of a .torrent file
    Torrent(Vec<u8>),
    Magnet(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct TorrentFile {
    pub index: usize,
    /// path inside the torrent, `/`-separated
    pub path: String,
    pub len: u64,
}

#[derive(Debug, Clone)]
pub struct Meta {
    pub info_hash: String,
    pub name: String,
    pub files: Vec<TorrentFile>,
    /// the .torrent, resolved (a magnet's metadata included)
    pub torrent_bytes: Vec<u8>,
    pub seen_peers: Vec<SocketAddr>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Stats {
    /// bytes of the selected file(s) on disk and checked
    pub have_bytes: u64,
    pub total_bytes: u64,
    pub uploaded_bytes: u64,
    pub finished: bool,
    pub down_bps: f64,
    pub up_bps: f64,
    pub peers: usize,
    pub state: String,
    pub error: Option<String>,
}

pub struct Engine {
    handle: tokio::runtime::Handle,
    rt: Mutex<Option<tokio::runtime::Runtime>>,
    closed: AtomicBool,
    session: Arc<Session>,
    server: Server,
    cfg: EngineConfig,
}

/// Run a future on `handle` and wait for it from any thread, inside another
/// runtime too (Tauri's command threads), where `block_on` would panic.
fn run_on<T: Send + 'static>(handle: &tokio::runtime::Handle, fut: impl std::future::Future<Output = T> + Send + 'static) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    handle.spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.recv().map_err(|_| anyhow::anyhow!("BT 已經停止"))
}

struct RqbitOpener(Arc<Session>);

impl Opener for RqbitOpener {
    fn open(&self, torrent: usize, file: usize) -> BoxFuture<Result<Opened>> {
        let session = self.0.clone();
        Box::pin(async move {
            let h = session.get(TorrentIdOrHash::Id(torrent)).context("這個種子已經不在了")?;
            let (len, name) = h.with_metadata(|m| {
                let fi = m.file_infos.get(file);
                (fi.map(|f| f.len), fi.map(|f| f.relative_filename.to_string_lossy().to_string()))
            })?;
            let (Some(len), Some(name)) = (len, name) else { bail!("沒有第 {file} 個檔案") };
            let stream = h.stream(file).await?;
            Ok(Opened { reader: Box::new(stream), len, name })
        })
    }
}

fn files_of(info: &librqbit::ValidatedTorrentMetaV1Info<librqbit::ByteBufOwned>) -> Vec<TorrentFile> {
    info.iter_file_details().enumerate().filter(|(_, d)| !d.attrs().padding).map(|(index, d)| TorrentFile { index, path: d.filename.to_vec().join("/"), len: d.len }).collect()
}

impl Engine {
    /// Start a session (DHT, listener, the stream server). Only the BT
    /// controller calls this, and only while BT is switched on.
    pub fn start(cfg: EngineConfig) -> Result<Engine> {
        if cfg.upload_limit_bps <= PACE_BURST {
            bail!("BT 上傳上限必須大於每秒 {PACE_BURST} 位元組");
        }
        // the cache root and the way to it hold no link (R3-04)
        fs_safe::make_dirs(&cfg.cache_root).with_context(|| format!("建立快取資料夾 {}", cfg.cache_root.display()))?;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).thread_name("anime-bt").enable_all().build()?;
        let opts = SessionOptions {
            dht: if cfg.dht { Some(librqbit::DhtSessionConfig { persistence: None, ..Default::default() }) } else { None },
            disable_trackers: !cfg.trackers,
            fastresume: false,
            persistence: None,
            listen: cfg.listen.map(|listen_addr| ListenerOptions { mode: ListenerMode::TcpOnly, listen_addr, enable_upnp_port_forwarding: false, ..Default::default() }),
            ratelimits: upload_limits(cfg.upload_limit_bps),
            disable_local_service_discovery: true,
            ipv4_only: cfg.listen.is_some_and(|a| a.is_ipv4()),
            ..Default::default()
        };
        let handle = rt.handle().clone();
        let root = cfg.cache_root.clone();
        let session = run_on(&handle, async move { Session::new_with_opts(root, opts).await })?.context("啟動 BT 失敗")?;
        let s2 = session.clone();
        let server = run_on(&handle, async move { Server::start(Arc::new(RqbitOpener(s2))).await })??;
        Ok(Engine { handle, rt: Mutex::new(Some(rt)), closed: AtomicBool::new(false), session, server, cfg })
    }

    fn run<T: Send + 'static>(&self, fut: impl std::future::Future<Output = T> + Send + 'static) -> Result<T> {
        if self.closed.load(Ordering::SeqCst) {
            bail!("BT 已經停止");
        }
        run_on(&self.handle, fut)
    }

    pub fn upload_limit(&self) -> u32 {
        self.cfg.upload_limit_bps
    }

    /// Where other peers reach this engine (tests seed from one engine to another).
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.session.listen_addr()
    }

    /// Read the file list without downloading anything (a magnet's
    /// metadata comes from peers; `timeout` bounds that).
    pub fn inspect(&self, src: &Source, peers: &[SocketAddr], timeout: Duration) -> Result<Meta> {
        let add = match src {
            Source::Torrent(b) => AddTorrent::from_bytes(b.clone()),
            Source::Magnet(m) => AddTorrent::from_url(m.clone()),
        };
        let opts = AddTorrentOptions { list_only: true, initial_peers: (!peers.is_empty()).then(|| peers.to_vec()), ..Default::default() };
        let session = self.session.clone();
        let resp = self
            .run(async move { tokio::time::timeout(timeout, session.add_torrent(add, Some(opts))).await })?
            .map_err(|_| anyhow::anyhow!("{} 秒內拿不到種子資料（沒有人分享？）", timeout.as_secs()))??;
        let AddTorrentResponse::ListOnly(l) = resp else { bail!("種子已經在下載中") };
        check_files(&l.info)?;
        Ok(Meta {
            info_hash: l.info_hash.as_string(),
            name: l.info.name().map(|n| n.to_string()).unwrap_or_default(),
            files: files_of(&l.info),
            torrent_bytes: l.torrent_bytes.to_vec(),
            seen_peers: l.seen_peers,
        })
    }

    /// Start downloading one file of a torrent into `dir`; returns the
    /// torrent's id. Already there (a second play): the same id. `dir` must
    /// be inside the cache root, the cache must hold no link at any level,
    /// and every file name of the torrent is checked first (H04).
    pub fn add(&self, meta: &Meta, dir: &Path, file: usize, peers: &[SocketAddr]) -> Result<usize> {
        check_torrent_bytes(&meta.torrent_bytes)?;
        fs_safe::inside(&self.cfg.cache_root, dir).context("下載資料夾不在快取資料夾裡")?;
        fs_safe::check_tree(&self.cfg.cache_root)?;
        let mut initial: Vec<SocketAddr> = meta.seen_peers.clone();
        initial.extend_from_slice(peers);
        let opts = AddTorrentOptions {
            only_files: Some(vec![file]),
            output_folder: Some(dir.to_string_lossy().to_string()),
            // resume what an earlier play left on disk (pieces are checked first)
            overwrite: true,
            initial_peers: (!initial.is_empty()).then_some(initial),
            disable_trackers: !self.cfg.trackers,
            ..Default::default()
        };
        let session = self.session.clone();
        let bytes = meta.torrent_bytes.clone();
        self.run(async move {
            let resp = session.add_torrent(AddTorrent::from_bytes(bytes), Some(opts)).await?;
            let (id, handle, added) = match resp {
                AddTorrentResponse::Added(id, h) => (id, h, true),
                AddTorrentResponse::AlreadyManaged(id, h) => (id, h, false),
                AddTorrentResponse::ListOnly(_) => bail!("unexpected list-only answer"),
            };
            if let Err(err) = handle.wait_until_initialized().await {
                // A failed handle still occupies its hash. Release only our new entry and keep the cache.
                if added {
                    let _ = session.delete(TorrentIdOrHash::Id(id), false).await;
                }
                return Err(err);
            }
            Ok(id)
        })?
    }

    pub fn stream_url(&self, id: usize, file: usize) -> Result<String> {
        let h = self.session.get(TorrentIdOrHash::Id(id)).context("這個種子已經不在了")?;
        let name = h.with_metadata(|m| m.file_infos.get(file).map(|f| f.relative_filename.to_string_lossy().to_string()))?.unwrap_or_default();
        Ok(self.server.url(id, file, name.rsplit(['/', '\\']).next().unwrap_or("")))
    }

    /// The first `n` bytes of a file (waits for those pieces): for the
    /// danmaku hash of a file still downloading.
    pub fn read_prefix(&self, id: usize, file: usize, n: u64, timeout: Duration) -> Result<Vec<u8>> {
        let h = self.session.get(TorrentIdOrHash::Id(id)).context("這個種子已經不在了")?;
        self.run(async move {
            tokio::time::timeout(timeout, async move {
                let s = h.stream(file).await?;
                let mut buf = vec![];
                s.take(n).read_to_end(&mut buf).await?;
                Ok::<_, anyhow::Error>(buf)
            })
            .await
            .map_err(|_| anyhow::anyhow!("{} 秒內沒下載到檔頭", timeout.as_secs()))?
        })?
    }

    pub fn stats(&self, id: usize) -> Option<Stats> {
        let h = self.session.get(TorrentIdOrHash::Id(id))?;
        let s = h.stats();
        let live = s.live.as_ref();
        Some(Stats {
            have_bytes: s.progress_bytes,
            total_bytes: s.total_bytes,
            uploaded_bytes: s.uploaded_bytes,
            finished: s.finished,
            down_bps: live.map(|l| l.download_speed.mbps * 1024.0 * 1024.0).unwrap_or(0.0),
            up_bps: live.map(|l| l.upload_speed.mbps * 1024.0 * 1024.0).unwrap_or(0.0),
            peers: live.map(|l| l.snapshot.peer_stats.live as usize).unwrap_or(0),
            state: s.state.to_string(),
            error: s.error.clone(),
        })
    }

    /// Shared data handed to the network so far, every peer and torrent
    /// together, counted where the upload pace lets it out (review H03).
    pub fn upload_sent(&self) -> u64 {
        self.session.upload_pace.as_ref().map(|p| p.sent() as u64).unwrap_or(0)
    }

    /// Upload requests of peers waiting right now, all together (review R2-H12).
    pub fn upload_queue_len(&self) -> usize {
        self.session.upload_queue.len()
    }

    /// Torrents in the session right now.
    pub fn running(&self) -> Vec<usize> {
        self.session.with_torrents(|it| it.map(|(id, _)| id).collect())
    }

    /// The torrent with this info hash (hex), if it is in the session right
    /// now (phase 3a fix 1, review H1: a second play of a torrent that is
    /// still in the session — another episode of the same torrent — would be
    /// handed the first play's torrent by [`Engine::add`], file selection
    /// and all).
    pub fn find(&self, info_hash: &str) -> Option<usize> {
        let id: Id20 = info_hash.parse().ok()?;
        self.session.get(TorrentIdOrHash::Hash(id)).map(|h| h.id())
    }

    /// Take a torrent out of the session: every peer connection closes, no
    /// more upload. The files stay (the cache).
    pub fn stop(&self, id: usize) -> Result<()> {
        if self.session.get(TorrentIdOrHash::Id(id)).is_none() {
            return Ok(());
        }
        let session = self.session.clone();
        self.run(async move { session.delete(TorrentIdOrHash::Id(id), false).await })?
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Stop everything: torrents, DHT, listener, stream server. Safe from
    /// any thread; later calls on this engine fail with 「BT 已經停止」.
    /// New work is refused first (H01), then every torrent leaves, then the
    /// runtime goes, which also cuts off work still in flight (a magnet's
    /// metadata lookup, an add waiting for its first check).
    pub fn close_all(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let Some(rt) = self.rt.lock().unwrap_or_else(|p| p.into_inner()).take() else { return };
        for id in self.running() {
            let s = self.session.clone();
            let _ = run_on(&self.handle, async move { s.delete(TorrentIdOrHash::Id(id), false).await });
        }
        self.server.stop();
        let s = self.session.clone();
        let _ = run_on(&self.handle, async move { s.stop().await });
        rt.shutdown_background();
    }

    pub fn info_hash_hex(h: &Id20) -> String {
        h.as_string()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.close_all();
    }
}
