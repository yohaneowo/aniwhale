//! 放映廳的本機代理 (docs/phase3d-1-spec.md §7.3.3–4, v2 §5.3.4–6): mpv
//! plays `http://127.0.0.1:<port>/theater/<32 random bytes>`; the proxy asks
//! the edge for the file piece by piece with the plan's media cookie.
//!
//! Toward mpv (§7.3.3):
//! - bound to 127.0.0.1 only; a peer that is not 127.0.0.1 is dropped;
//! - `Host` must be exactly `127.0.0.1:<port>` (no DNS rebinding);
//! - `GET` only; any request with an `Origin` or `Referer` is 403 (a web
//!   page cannot use it);
//! - the path carries 32 random bytes; one URL is one play; a wrong token,
//!   and every request once the play ended, is 404 with no reason given;
//! - threat model: the random URL is a bearer. Programs of the same Windows
//!   user can read mpv's command line and the app's memory; the proxy does
//!   not defend against them.
//!
//! Toward the edge (§7.3.4):
//! - pieces that end at the next 10,000,000-byte boundary (the edge cuts
//!   there anyway, `jellyfin.conf` `$theater_range`), so a piece is asked as
//!   it is served;
//! - redirects are never followed (a 3xx stops the play);
//! - every answer is checked: 206, `Content-Range` start, end and total
//!   equal to what was asked and to the plan's `size`, and exactly that
//!   many bytes; the last piece ends at `size − 1`; anything else stops the
//!   play ("放映廳的回應不正確");
//! - a piece is asked only when mpv has taken the one before it (no
//!   prefetch); when mpv goes away the upstream answer is dropped at once;
//! - review 2 M⑤: each piece is asked and read on a thread of its own, and
//!   mpv's connection waits on it for at most `PIECE_WAIT` in all (the head
//!   and every read of the body; the time mpv itself takes is not counted).
//!   The wait also ends at once when mpv leaves or the play closes. So a
//!   stuck edge never keeps one of mpv's `MAX_CONNECTIONS` places: the place
//!   is given back then, and mpv's next request (a seek) is served. The
//!   thread given up on ends at its own next step (ureq: 15 s to connect,
//!   30 s per read; its next block can no longer be handed on). Such
//!   threads, with the live ones, are at most `MAX_UPSTREAMS`.
//! - before every upstream request the play's identity snapshot is checked
//!   (§7.5); a stale one stops the play.
//!
//! The signed URL and the cookie never leave memory: errors are fixed
//! words, Debug output hides them.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The edge's piece: a file answer ends at the next multiple of this.
pub const PIECE: u64 = 10_000_000;
/// mpv connections served at once by one play.
const MAX_CONNECTIONS: usize = 8;
/// Review L3: connections whose head is not read yet, at once (more are
/// closed at accept, before any thread), and the time a whole head may take.
const MAX_HEADS: usize = 8;
const HEAD_TIME: Duration = Duration::from_secs(5);
/// Review 2 M⑤: the time mpv's connection waits on the edge for one piece,
/// in all; how often a wait looks whether mpv is still there; and the
/// upstream threads at once, those given up on and still ending included.
const PIECE_WAIT: Duration = Duration::from_secs(120);
const TICK: Duration = Duration::from_millis(100);
const MAX_UPSTREAMS: usize = 24;

/// What the proxy fetches: the plan's media, nothing else.
#[derive(Clone)]
pub struct Media {
    url: String,
    cookie: String,
    pub size: u64,
    pub container: String,
}

impl Media {
    /// The file at `url`, asked for with `cookie`; `size` in bytes.
    pub fn new(url: &str, cookie: &str, size: u64, container: &str) -> Media {
        Media { url: url.into(), cookie: cookie.into(), size, container: container.into() }
    }

    /// [`Media::new`] for a file whose size only the edge knows: asks for its
    /// first byte.
    pub fn probe(upstream: &dyn Upstream, url: &str, cookie: &str, container: &str) -> anyhow::Result<Media> {
        let Ok(a) = upstream.get(url, cookie, 0, 0) else { anyhow::bail!("連不上放映廳") };
        if a.status != 206 {
            anyhow::bail!("放映廳拒絕了這次播放的影片請求（{}）", a.status);
        }
        let size = match a.content_range.as_deref().and_then(content_range) {
            Some((0, 0, size)) if size > 0 && a.content_length.is_none_or(|n| n == 1) => size,
            _ => anyhow::bail!("放映廳的回應不正確"),
        };
        // that one byte and nothing after it, as for every piece
        let mut body = vec![];
        if a.body.take(2).read_to_end(&mut body).is_err() || body.len() != 1 {
            anyhow::bail!("放映廳的回應不正確");
        }
        Ok(Media::new(url, cookie, size, container))
    }
}

impl std::fmt::Debug for Media {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Media").field("url", &"***").field("cookie", &"***").field("size", &self.size).field("container", &self.container).finish()
    }
}

/// One answer of the edge, as the proxy needs it.
pub struct UpstreamAnswer {
    pub status: u16,
    pub content_range: Option<String>,
    pub content_length: Option<u64>,
    pub body: Box<dyn Read + Send>,
}

/// The connection to the edge did not give an answer (nothing of the
/// network's own text is kept: it would name the URL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpstreamDown;

/// `GET <url>` with `Cookie` and `Range: bytes=<start>-<end>`, redirects not followed.
pub trait Upstream: Send + Sync {
    fn get(&self, url: &str, cookie: &str, start: u64, end: u64) -> Result<UpstreamAnswer, UpstreamDown>;
}

/// The real edge, over ureq: no redirects, 15 s to connect, 30 s per read.
pub struct UreqUpstream {
    agent: ureq::Agent,
    user_agent: String,
    origin: Option<String>,
}

impl UreqUpstream {
    /// `origin`: the site the grant was given to, when the edge checks it.
    pub fn new(user_agent: &str, origin: Option<&str>) -> UreqUpstream {
        let agent =
            ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout_read(Duration::from_secs(30)).timeout_write(Duration::from_secs(30)).redirects(0).build();
        UreqUpstream { agent, user_agent: user_agent.into(), origin: origin.map(String::from) }
    }
}

impl Upstream for UreqUpstream {
    fn get(&self, url: &str, cookie: &str, start: u64, end: u64) -> Result<UpstreamAnswer, UpstreamDown> {
        let mut req =
            self.agent.get(url).set("Cookie", cookie).set("Range", &format!("bytes={start}-{end}")).set("User-Agent", &self.user_agent).set("Accept-Encoding", "identity");
        if let Some(origin) = &self.origin {
            req = req.set("Origin", origin);
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(_) => return Err(UpstreamDown),
        };
        Ok(UpstreamAnswer {
            status: resp.status(),
            content_range: resp.header("Content-Range").map(String::from),
            content_length: resp.header("Content-Length").and_then(|v| v.trim().parse().ok()),
            body: Box::new(resp.into_reader()),
        })
    }
}

/// Why a play's proxy stopped serving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyStop {
    /// the owner closed it (the play ended)
    Closed,
    /// an answer of the edge was not what was asked (§7.3.4)
    BadAnswer,
    /// the edge refused (its status: 401/403 grant or link gone, 404, a 3xx …)
    Refused(u16),
    /// the identity snapshot is no longer the current one (§7.5)
    IdentityChanged,
}

impl ProxyStop {
    /// The note the play gets (none for an ordinary close).
    pub fn note(self) -> Option<&'static str> {
        match self {
            ProxyStop::Closed => None,
            ProxyStop::BadAnswer => Some("放映廳的回應不正確"),
            ProxyStop::Refused(_) => Some("放映廳拒絕了這次播放的影片請求"),
            ProxyStop::IdentityChanged => Some("會員身分換了，放映廳播放已停止"),
        }
    }
}

type Check = Box<dyn Fn() -> bool + Send + Sync>;
type OnStop = Box<dyn Fn(ProxyStop) + Send + Sync>;

struct Inner {
    media: Media,
    upstream: Arc<dyn Upstream>,
    token: String,
    port: u16,
    /// the identity snapshot is still the current one
    current: Check,
    on_stop: OnStop,
    stopped: Mutex<Option<ProxyStop>>,
    closed: AtomicBool,
    /// the proxy was dropped: the port closes too
    gone: AtomicBool,
    /// the mpv connections being served (to cut them on close)
    conns: Mutex<Vec<(usize, TcpStream)>>,
    next_conn: AtomicUsize,
    /// connections accepted whose head is not read yet (review L3)
    heads: AtomicUsize,
    /// upstream pieces asked so far (tests)
    pieces: AtomicUsize,
    /// upstream threads alive (review 2 M⑤)
    upstreams: AtomicUsize,
    /// `PIECE_WAIT`, in ms (tests make it shorter)
    piece_wait_ms: AtomicU64,
}

impl Inner {
    /// Stop serving for `why` (the first reason wins); every open mpv
    /// connection is cut.
    fn stop(&self, why: ProxyStop) {
        let first = {
            let mut s = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
            let first = s.is_none();
            if first {
                *s = Some(why);
            }
            first
        };
        self.closed.store(true, Ordering::SeqCst);
        for (_, c) in self.conns.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
        if first {
            (self.on_stop)(why);
        }
    }
}

/// One play's proxy. Dropping it closes it and its port.
pub struct TheaterProxy {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for TheaterProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TheaterProxy").field("port", &self.inner.port).field("media", &self.inner.media).finish_non_exhaustive()
    }
}

impl TheaterProxy {
    /// Serve `media` on 127.0.0.1:<random port>. `current` is asked before
    /// every upstream request (false: the play stops, `IdentityChanged`);
    /// `on_stop` hears the first reason the proxy stopped, once. An empty
    /// file is refused (`InvalidInput`): it has no byte to ask for.
    pub fn start(
        media: Media,
        upstream: Arc<dyn Upstream>,
        current: impl Fn() -> bool + Send + Sync + 'static,
        on_stop: impl Fn(ProxyStop) + Send + Sync + 'static,
    ) -> std::io::Result<TheaterProxy> {
        if media.size == 0 {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let inner = Arc::new(Inner {
            media,
            upstream,
            token: crate::random_hex(32),
            port,
            current: Box::new(current),
            on_stop: Box::new(on_stop),
            stopped: Mutex::new(None),
            closed: AtomicBool::new(false),
            gone: AtomicBool::new(false),
            conns: Mutex::new(vec![]),
            next_conn: AtomicUsize::new(0),
            heads: AtomicUsize::new(0),
            pieces: AtomicUsize::new(0),
            upstreams: AtomicUsize::new(0),
            piece_wait_ms: AtomicU64::new(PIECE_WAIT.as_millis() as u64),
        });
        let accept = inner.clone();
        std::thread::Builder::new().name("theater-proxy".into()).spawn(move || {
            for sock in listener.incoming() {
                if accept.gone.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(sock) = sock else { continue };
                // review L3: no thread for a connection past the limit of heads not read yet
                if accept.heads.fetch_add(1, Ordering::SeqCst) >= MAX_HEADS {
                    accept.heads.fetch_sub(1, Ordering::SeqCst);
                    let _ = sock.shutdown(Shutdown::Both);
                    continue;
                }
                let inner = accept.clone();
                let spawned = std::thread::Builder::new().name("theater-proxy-conn".into()).spawn(move || serve(sock, &inner));
                if spawned.is_err() {
                    accept.heads.fetch_sub(1, Ordering::SeqCst);
                }
            }
        })?;
        Ok(TheaterProxy { inner })
    }

    /// The URL mpv plays.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/theater/{}", self.inner.port, self.inner.token)
    }

    pub fn port(&self) -> u16 {
        self.inner.port
    }

    /// Why it stopped, once it did.
    pub fn stopped(&self) -> Option<ProxyStop> {
        *self.inner.stopped.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The play ended: every later request is 404, open ones are cut. The
    /// port stays open (answering 404) until the proxy is dropped.
    pub fn close(&self) {
        self.inner.stop(ProxyStop::Closed);
    }

    /// Upstream pieces asked so far.
    pub fn pieces_asked(&self) -> usize {
        self.inner.pieces.load(Ordering::SeqCst)
    }
}

impl Drop for TheaterProxy {
    fn drop(&mut self) {
        self.close();
        self.inner.gone.store(true, Ordering::SeqCst);
        // wake the accept loop, which then ends and closes the port
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.inner.port)), Duration::from_millis(500));
    }
}

struct Head {
    method: String,
    target: String,
    host: Option<String>,
    range: Option<String>,
    origin_or_referer: bool,
}

/// The request's head, all of it within `HEAD_TIME` (review L3: not 10 s per read).
fn read_head(sock: &mut TcpStream) -> Option<Head> {
    let deadline = Instant::now() + HEAD_TIME;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        sock.set_read_timeout(Some(left)).ok()?;
        let n = sock.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let mut head = Head { method, target, host: None, range: None, origin_or_referer: false };
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            // a second Host is as good as a wrong one
            "host" => head.host = if head.host.is_some() { Some(String::new()) } else { Some(v.trim().to_string()) },
            "range" => head.range = Some(v.trim().to_string()),
            "origin" | "referer" => head.origin_or_referer = true,
            _ => {}
        }
    }
    Some(head)
}

fn reply(sock: &mut TcpStream, status: &str, extra: &[(&str, String)]) {
    let mut s = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\nCache-Control: no-store\r\n");
    for (k, v) in extra {
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    s.push_str("\r\n");
    let _ = sock.write_all(s.as_bytes());
}

/// Constant-time-ish comparison (the token is the secret here).
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn content_type(container: &str) -> &'static str {
    match container.to_ascii_lowercase().as_str() {
        "mkv" | "matroska" => "video/x-matroska",
        "mp4" | "m4v" | "mov" => "video/mp4",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "ts" | "m2ts" | "mpegts" => "video/mp2t",
        _ => "application/octet-stream",
    }
}

/// mpv's `Range`: none (the whole file), `bytes=X-` or `bytes=X-Y`.
/// `Err(())`: anything else, or a start past the end (416).
fn wanted(range: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(r) = range else { return Ok(None) };
    let spec = r.strip_prefix("bytes=").ok_or(())?.trim();
    let (s, e) = spec.split_once('-').ok_or(())?;
    let start: u64 = s.trim().parse().map_err(|_| ())?;
    let end = match e.trim() {
        "" => size - 1,
        e => e.parse::<u64>().map_err(|_| ())?.min(size - 1),
    };
    if start >= size || end < start {
        return Err(());
    }
    Ok(Some((start, end)))
}

/// `bytes S-E/T` exactly.
fn content_range(v: &str) -> Option<(u64, u64, u64)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (se, t) = rest.split_once('/')?;
    let (s, e) = se.split_once('-')?;
    Some((s.parse().ok()?, e.parse().ok()?, t.parse().ok()?))
}

/// The last byte of the piece that starts at `start`.
fn piece_end(start: u64, size: u64, last: u64) -> u64 {
    ((start / PIECE + 1) * PIECE - 1).min(size - 1).min(last)
}

enum Fail {
    /// stop the play
    Stop(ProxyStop),
    /// only this connection ends (mpv went away, or the network failed or
    /// waited too long: mpv may ask again)
    Drop,
    /// too many upstream threads alive: 503 if mpv has no head yet
    Busy,
}

/// Ask the edge for `[start, end]` and check the answer's head.
fn fetch(inner: &Inner, start: u64, end: u64) -> Result<UpstreamAnswer, Fail> {
    if inner.closed.load(Ordering::SeqCst) {
        return Err(Fail::Drop);
    }
    if !(inner.current)() {
        return Err(Fail::Stop(ProxyStop::IdentityChanged));
    }
    inner.pieces.fetch_add(1, Ordering::SeqCst);
    let a = inner.upstream.get(&inner.media.url, &inner.media.cookie, start, end).map_err(|_| Fail::Drop)?;
    if a.status != 206 {
        // a 200 ignored the Range; anything else is a refusal (a 3xx is never followed)
        return Err(Fail::Stop(if (200..300).contains(&a.status) { ProxyStop::BadAnswer } else { ProxyStop::Refused(a.status) }));
    }
    let len = end - start + 1;
    let range_ok = a.content_range.as_deref().and_then(content_range) == Some((start, end, inner.media.size));
    if !range_ok || a.content_length.is_some_and(|n| n != len) {
        return Err(Fail::Stop(ProxyStop::BadAnswer));
    }
    Ok(a)
}

/// What a piece's thread hands to mpv's connection.
enum Up {
    /// the head was checked: the body follows
    Head,
    Data(Vec<u8>),
    Fail(Fail),
}

/// One upstream thread's place among `MAX_UPSTREAMS`; given back when it ends.
struct UpSlot(Arc<Inner>);

impl Drop for UpSlot {
    fn drop(&mut self) {
        self.0.upstreams.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Ask the edge for `[start, end]` on a thread of its own (review 2 M⑤),
/// which checks the head, then reads exactly that many bytes, one block at
/// a time and only when the block before was taken (no prefetch). Too few
/// or too many bytes are a bad answer. When mpv's side is
/// gone the next block cannot be handed on, and the thread drops the
/// answer, which ends the upstream request.
fn ask(inner: &Arc<Inner>, start: u64, end: u64) -> Result<Receiver<Up>, Fail> {
    if inner.closed.load(Ordering::SeqCst) {
        return Err(Fail::Drop);
    }
    if inner.upstreams.fetch_add(1, Ordering::SeqCst) >= MAX_UPSTREAMS {
        inner.upstreams.fetch_sub(1, Ordering::SeqCst);
        return Err(Fail::Busy);
    }
    let slot = UpSlot(inner.clone());
    let (tx, rx) = sync_channel(0);
    let spawned = std::thread::Builder::new().name("theater-proxy-up".into()).spawn(move || {
        let inner = &slot.0;
        let mut answer = match fetch(inner, start, end) {
            Ok(b) => b,
            Err(f) => {
                let _ = tx.send(Up::Fail(f));
                return;
            }
        };
        if tx.send(Up::Head).is_err() {
            return;
        }
        let mut left = end - start + 1;
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let mut up = match answer.body.read(&mut buf[..want]) {
                Ok(0) => Up::Fail(Fail::Stop(ProxyStop::BadAnswer)),
                Ok(n) => {
                    left -= n as u64;
                    Up::Data(buf[..n].to_vec())
                }
                Err(_) => Up::Fail(Fail::Drop),
            };
            // pass stops receiving after the last block. Check EOF before
            // handing it over, under the same piece deadline.
            if left == 0 && answer.content_length.is_none() {
                match answer.body.read(&mut [0u8; 1]) {
                    Ok(0) => {}
                    Ok(_) => up = Up::Fail(Fail::Stop(ProxyStop::BadAnswer)),
                    Err(_) => up = Up::Fail(Fail::Drop),
                }
            }
            let last = matches!(up, Up::Fail(_));
            if tx.send(up).is_err() || last {
                return;
            }
        }
    });
    // a thread not made drops its closure, and with it the place
    spawned.map(|_| rx).map_err(|_| Fail::Drop)
}

/// mpv closed (or reset) its connection.
fn mpv_gone(sock: &TcpStream) -> bool {
    if sock.set_nonblocking(true).is_err() {
        return true;
    }
    let mut b = [0u8; 1];
    let gone = match sock.peek(&mut b) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => e.kind() != std::io::ErrorKind::WouldBlock,
    };
    sock.set_nonblocking(false).is_err() || gone
}

/// The piece's next word, waited for at most what is left of its
/// `PIECE_WAIT` (`waited` counts the waiting so far); mpv leaving or the
/// play closing ends the wait at once (review 2 M⑤).
fn next(inner: &Inner, rx: &Receiver<Up>, waited: &mut Duration, sock: &TcpStream) -> Result<Up, Fail> {
    let limit = Duration::from_millis(inner.piece_wait_ms.load(Ordering::SeqCst));
    loop {
        if inner.closed.load(Ordering::SeqCst) {
            return Err(Fail::Drop);
        }
        let Some(left) = limit.checked_sub(*waited).filter(|d| !d.is_zero()) else { return Err(Fail::Drop) };
        let t = Instant::now();
        let r = rx.recv_timeout(left.min(TICK));
        *waited += t.elapsed();
        match r {
            Ok(Up::Fail(f)) => return Err(f),
            Ok(up) => return Ok(up),
            Err(RecvTimeoutError::Timeout) => {
                if mpv_gone(sock) {
                    return Err(Fail::Drop);
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Err(Fail::Drop),
        }
    }
}

/// Copy the piece's `len` bytes to mpv as its thread hands them on. A failed
/// write: mpv went away.
fn pass(inner: &Inner, rx: &Receiver<Up>, mut waited: Duration, len: u64, sock: &mut TcpStream) -> Result<(), Fail> {
    let mut left = len;
    while left > 0 {
        match next(inner, rx, &mut waited, sock)? {
            Up::Data(d) => {
                sock.write_all(&d).map_err(|_| Fail::Drop)?;
                left -= d.len() as u64;
            }
            Up::Head | Up::Fail(_) => return Err(Fail::Drop),
        }
    }
    Ok(())
}

/// Ask for the piece and wait for its checked head.
fn piece(inner: &Arc<Inner>, start: u64, end: u64, sock: &TcpStream) -> Result<(Receiver<Up>, Duration), Fail> {
    let rx = ask(inner, start, end)?;
    let mut waited = Duration::ZERO;
    match next(inner, &rx, &mut waited, sock)? {
        Up::Head => Ok((rx, waited)),
        Up::Data(_) | Up::Fail(_) => Err(Fail::Drop),
    }
}

/// This machine's 127.0.0.1, nothing else (not another loopback address, not IPv6).
fn local_peer(a: SocketAddr) -> bool {
    matches!(a, SocketAddr::V4(v4) if *v4.ip() == Ipv4Addr::LOCALHOST)
}

/// One accepted connection's place among the heads not read yet; given back once.
struct HeadSlot<'a>(&'a Inner);

impl Drop for HeadSlot<'_> {
    fn drop(&mut self) {
        self.0.heads.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve(mut sock: TcpStream, inner: &Arc<Inner>) {
    let slot = HeadSlot(inner);
    if !sock.peer_addr().is_ok_and(local_peer) {
        let _ = sock.shutdown(Shutdown::Both);
        return;
    }
    let head = read_head(&mut sock);
    drop(slot);
    let Some(h) = head else { return };
    if inner.closed.load(Ordering::SeqCst) {
        return reply(&mut sock, "404 Not Found", &[]);
    }
    if h.host.as_deref() != Some(format!("127.0.0.1:{}", inner.port).as_str()) || h.origin_or_referer {
        return reply(&mut sock, "403 Forbidden", &[]);
    }
    if h.method != "GET" {
        return reply(&mut sock, "405 Method Not Allowed", &[("Allow", "GET".into())]);
    }
    let path = h.target.split('?').next().unwrap_or("");
    let ok = path.strip_prefix("/theater/").is_some_and(|t| same(t, &inner.token));
    if !ok {
        return reply(&mut sock, "404 Not Found", &[]);
    }
    let size = inner.media.size;
    let (status, start, end) = match wanted(h.range.as_deref(), size) {
        Ok(None) => ("200 OK", 0, size - 1),
        Ok(Some((s, e))) => ("206 Partial Content", s, e),
        Err(()) => return reply(&mut sock, "416 Range Not Satisfiable", &[("Content-Range", format!("bytes */{size}"))]),
    };
    // register the connection, so a close cuts it
    let id = inner.next_conn.fetch_add(1, Ordering::SeqCst);
    {
        let mut conns = inner.conns.lock().unwrap_or_else(|e| e.into_inner());
        if conns.len() >= MAX_CONNECTIONS {
            drop(conns);
            return reply(&mut sock, "503 Service Unavailable", &[]);
        }
        match sock.try_clone() {
            Ok(c) => conns.push((id, c)),
            Err(_) => return,
        }
    }
    let result = stream(inner, &mut sock, status, start, end);
    inner.conns.lock().unwrap_or_else(|e| e.into_inner()).retain(|(i, _)| *i != id);
    match result {
        Ok(()) => {
            let _ = sock.flush();
            let _ = sock.shutdown(Shutdown::Write);
        }
        Err(Fail::Busy) => {
            reply(&mut sock, "503 Service Unavailable", &[]);
            let _ = sock.shutdown(Shutdown::Both);
        }
        Err(Fail::Drop) => {
            let _ = sock.shutdown(Shutdown::Both);
        }
        Err(Fail::Stop(why)) => {
            let _ = sock.shutdown(Shutdown::Both);
            inner.stop(why);
        }
    }
}

/// Answer mpv's `[start, end]`: the first piece is fetched and checked
/// before mpv gets a head (a refusal then is a clean stop), the rest one by
/// one as mpv reads.
fn stream(inner: &Arc<Inner>, sock: &mut TcpStream, status: &str, start: u64, end: u64) -> Result<(), Fail> {
    let size = inner.media.size;
    let first_end = piece_end(start, size, end);
    let (rx, waited) = piece(inner, start, first_end, sock)?;
    let mut head = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
        content_type(&inner.media.container),
        end - start + 1
    );
    if status.starts_with("206") {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{size}\r\n"));
    }
    head.push_str("\r\n");
    sock.write_all(head.as_bytes()).map_err(|_| Fail::Drop)?;
    pass(inner, &rx, waited, first_end - start + 1, sock)?;
    let mut pos = first_end + 1;
    while pos <= end {
        let piece_last = piece_end(pos, size, end);
        // mpv has its head: past it, too many upstream threads only ends this connection
        let (rx, waited) = piece(inner, pos, piece_last, sock).map_err(|f| if matches!(f, Fail::Busy) { Fail::Drop } else { f })?;
        pass(inner, &rx, waited, piece_last - pos + 1, sock)?;
        pos = piece_last + 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    const URL: &str = "https://jellyfin.yohaneowo.com/Videos/0123456789abcdef0123456789abcdef/stream.mkv?ApiKey=SECRETAPIKEY&yo=SECRETLINK";
    const COOKIE: &str = "yo_media_d=abcdefghijABCDEFGHIJ0123456789-_abcdefghijk";

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Mode {
        Good,
        Status(u16),
        StartOff,
        EndOff,
        TotalOff,
        NoRange,
        LengthOff,
        NoLength,
        Long,
        Short,
        Garbled,
        /// review 2 M⑤: the head does not come until `release`
        HoldHead,
        /// review 2 M⑤: one read of the body comes, then nothing until `release`
        HoldBody,
    }

    /// Holds the stand-in edge until released.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        cv: std::sync::Condvar,
    }
    impl Gate {
        fn wait(&self) {
            let mut o = self.open.lock().unwrap();
            while !*o {
                o = self.cv.wait(o).unwrap();
            }
        }
        fn release(&self) {
            *self.open.lock().unwrap() = true;
            self.cv.notify_all();
        }
    }

    /// The edge, in memory: answers each piece from `data`, or wrongly as `mode` says.
    struct Fake {
        data: Arc<Vec<u8>>,
        mode: Mutex<Mode>,
        /// `mode` applies to pieces from here on
        bad_from: Mutex<u64>,
        asked: Mutex<Vec<(String, String, u64, u64)>>,
        /// bytes handed out of bodies, and bodies dropped
        read: Arc<AtomicU64>,
        dropped: Arc<AtomicUsize>,
        /// bytes per read() of a body
        step: usize,
        gate: Arc<Gate>,
    }

    struct Body {
        data: Arc<Vec<u8>>,
        pos: usize,
        end: usize,
        step: usize,
        read: Arc<AtomicU64>,
        dropped: Arc<AtomicUsize>,
        /// after the first read, wait for this
        hold: Option<Arc<Gate>>,
        start: usize,
    }
    impl Read for Body {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(g) = &self.hold {
                if self.pos > self.start {
                    g.wait();
                }
            }
            let n = buf.len().min(self.step).min(self.end - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            self.read.fetch_add(n as u64, Ordering::SeqCst);
            Ok(n)
        }
    }
    impl Drop for Body {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Fake {
        fn new(size: usize, step: usize) -> Arc<Fake> {
            let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            Arc::new(Fake {
                data: Arc::new(data),
                mode: Mutex::new(Mode::Good),
                bad_from: Mutex::new(0),
                asked: Mutex::new(vec![]),
                read: Arc::default(),
                dropped: Arc::default(),
                step,
                gate: Arc::default(),
            })
        }
        fn set(&self, m: Mode) {
            *self.mode.lock().unwrap() = m;
        }
        fn ranges(&self) -> Vec<(u64, u64)> {
            self.asked.lock().unwrap().iter().map(|a| (a.2, a.3)).collect()
        }
    }

    impl Upstream for Fake {
        fn get(&self, url: &str, cookie: &str, start: u64, end: u64) -> Result<UpstreamAnswer, UpstreamDown> {
            self.asked.lock().unwrap().push((url.into(), cookie.into(), start, end));
            let size = self.data.len() as u64;
            let mode = if start >= *self.bad_from.lock().unwrap() { *self.mode.lock().unwrap() } else { Mode::Good };
            let (mut s, mut e, mut t) = (start, end, size);
            let mut status = 206;
            let mut body_end = end + 1;
            let mut length = Some(end - start + 1);
            let mut range = None;
            let mut hold = None;
            match mode {
                Mode::Good => {}
                Mode::HoldHead => self.gate.wait(),
                Mode::HoldBody => hold = Some(self.gate.clone()),
                Mode::Status(st) => status = st,
                Mode::StartOff => s += 1,
                Mode::EndOff => e += 1,
                Mode::TotalOff => t += 1,
                Mode::NoRange => status = 200,
                Mode::LengthOff => length = Some(end - start),
                Mode::NoLength => length = None,
                Mode::Long => {
                    body_end += 1;
                    length = None;
                }
                Mode::Short => {
                    body_end = end;
                    length = None;
                }
                Mode::Garbled => range = Some("bytes=0-1/2".to_string()),
            }
            let range = range.unwrap_or_else(|| format!("bytes {s}-{e}/{t}"));
            Ok(UpstreamAnswer {
                status,
                content_range: (status == 206).then_some(range),
                content_length: length,
                body: Box::new(Body {
                    data: self.data.clone(),
                    pos: start as usize,
                    end: body_end as usize,
                    step: self.step,
                    read: self.read.clone(),
                    dropped: self.dropped.clone(),
                    hold,
                    start: start as usize,
                }),
            })
        }
    }

    struct Play {
        proxy: TheaterProxy,
        stops: Arc<Mutex<Vec<ProxyStop>>>,
    }

    #[test]
    fn a_size_only_the_edge_knows_is_asked_for() {
        let fake = Fake::new(1234, 64);
        let media = Media::probe(fake.as_ref(), URL, COOKIE, "mkv").unwrap();
        assert_eq!((media.size, media.container.as_str()), (1234, "mkv"));
        assert_eq!(fake.asked.lock().unwrap().as_slice(), [(URL.to_string(), COOKIE.to_string(), 0, 0)]);
        fake.set(Mode::NoLength);
        assert!(Media::probe(fake.as_ref(), URL, COOKIE, "mkv").is_ok());
        for mode in [Mode::Status(403), Mode::NoRange, Mode::Garbled, Mode::LengthOff, Mode::Short, Mode::Long] {
            fake.set(mode);
            let e = Media::probe(fake.as_ref(), URL, COOKIE, "mkv").unwrap_err().to_string();
            assert!(!e.contains("SECRET"), "{e}");
        }
    }

    #[test]
    fn an_empty_file_is_not_served() {
        let e = TheaterProxy::start(Media::new(URL, COOKIE, 0, "mkv"), Fake::new(0, 1), || true, |_| {}).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    }

    fn start(fake: &Arc<Fake>, current: impl Fn() -> bool + Send + Sync + 'static) -> Play {
        let stops = Arc::new(Mutex::new(vec![]));
        let s = stops.clone();
        let media = Media::new(URL, COOKIE, fake.data.len() as u64, "mkv");
        let proxy = TheaterProxy::start(media, fake.clone(), current, move |why| s.lock().unwrap().push(why)).unwrap();
        Play { proxy, stops }
    }

    fn path(p: &TheaterProxy) -> String {
        p.url().splitn(4, '/').nth(3).map(|x| format!("/{x}")).unwrap()
    }

    fn raw(port: u16, req: &str) -> (String, Vec<u8>) {
        let Ok(mut s) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else { return ("REFUSED".into(), vec![]) };
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let _ = s.write_all(req.as_bytes());
        let mut out = vec![];
        let _ = s.read_to_end(&mut out);
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).unwrap_or(out.len());
        (String::from_utf8_lossy(&out[..split]).to_string(), out[split..].to_vec())
    }

    fn get(p: &TheaterProxy, extra: &str) -> (String, Vec<u8>) {
        raw(p.port(), &format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{extra}\r\n", path(p), p.port()))
    }

    fn wait(what: impl Fn() -> bool) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if what() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        what()
    }

    const SIZE: usize = 25_000_123;

    #[test]
    fn d3_pieces_follow_the_edge_boundaries_and_the_last_one_ends_normally() {
        let fake = Fake::new(SIZE, 1 << 20);
        let play = start(&fake, || true);
        let (h, body) = get(&play.proxy, "Range: bytes=0-\r\n");
        assert!(h.starts_with("HTTP/1.1 206"), "{h}");
        assert!(h.contains(&format!("Content-Range: bytes 0-{}/{SIZE}", SIZE - 1)) && h.contains(&format!("Content-Length: {SIZE}")), "{h}");
        assert!(h.contains("video/x-matroska"));
        assert_eq!(body.len(), SIZE);
        assert!(body == *fake.data, "the bytes in order");
        assert_eq!(fake.ranges(), vec![(0, 9_999_999), (10_000_000, 19_999_999), (20_000_000, SIZE as u64 - 1)]);
        let asked = fake.asked.lock().unwrap().clone();
        assert!(asked.iter().all(|a| a.0 == URL && a.1 == COOKIE), "the plan's URL and cookie, every piece");

        // mpv seeks: from the middle of a piece to its boundary, then whole pieces
        fake.asked.lock().unwrap().clear();
        let (h, body) = get(&play.proxy, "Range: bytes=15000000-\r\n");
        assert!(h.contains(&format!("Content-Range: bytes 15000000-{}/{SIZE}", SIZE - 1)), "{h}");
        assert_eq!(body, fake.data[15_000_000..]);
        assert_eq!(fake.ranges(), vec![(15_000_000, 19_999_999), (20_000_000, SIZE as u64 - 1)]);

        // a closed range inside one piece, and no Range at all
        fake.asked.lock().unwrap().clear();
        let (h, body) = get(&play.proxy, "Range: bytes=100-199\r\n");
        assert!(h.contains(&format!("Content-Range: bytes 100-199/{SIZE}")) && h.contains("Content-Length: 100"), "{h}");
        assert_eq!(body, fake.data[100..200]);
        assert_eq!(fake.ranges(), vec![(100, 199)]);
        let (h, body) = get(&play.proxy, "");
        assert!(h.starts_with("HTTP/1.1 200") && !h.contains("Content-Range"), "{h}");
        assert_eq!(body.len(), SIZE);
        assert_eq!(get(&play.proxy, &format!("Range: bytes={SIZE}-\r\n")).0.split("\r\n").next(), Some("HTTP/1.1 416 Range Not Satisfiable"));
        assert_eq!(get(&play.proxy, "Range: bytes=-500\r\n").0.split("\r\n").next(), Some("HTTP/1.1 416 Range Not Satisfiable"));
        assert_eq!(get(&play.proxy, "Range: bytes=0-1,5-6\r\n").0.split("\r\n").next(), Some("HTTP/1.1 416 Range Not Satisfiable"));
        assert!(play.proxy.stopped().is_none() && play.stops.lock().unwrap().is_empty());
    }

    #[test]
    fn d3_only_this_machine_the_right_host_get_no_origin_and_the_token() {
        let fake = Fake::new(1000, 1000);
        let play = start(&fake, || true);
        let p = &play.proxy;
        let port = p.port();
        let good = path(p);
        assert!(p.url().starts_with(&format!("http://127.0.0.1:{port}/theater/")));
        let token = good.trim_start_matches("/theater/");
        assert_eq!(token.len(), 64, "32 random bytes");
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));

        let status = |req: String| raw(port, &req).0.split("\r\n").next().unwrap_or("").to_string();
        let host = format!("127.0.0.1:{port}");
        assert_eq!(status(format!("GET {good} HTTP/1.1\r\nHost: {host}\r\n\r\n")), "HTTP/1.1 200 OK");
        for bad_host in [format!("localhost:{port}"), format!("evil.example:{port}"), "127.0.0.1".into(), format!("127.0.0.1:{}", port.wrapping_add(1)), format!("[::1]:{port}")] {
            assert_eq!(status(format!("GET {good} HTTP/1.1\r\nHost: {bad_host}\r\n\r\n")), "HTTP/1.1 403 Forbidden", "{bad_host}");
        }
        assert_eq!(status(format!("GET {good} HTTP/1.1\r\n\r\n")), "HTTP/1.1 403 Forbidden", "no Host");
        assert_eq!(status(format!("GET {good} HTTP/1.1\r\nHost: {host}\r\nHost: evil.example\r\n\r\n")), "HTTP/1.1 403 Forbidden", "two Hosts");
        assert_eq!(status(format!("GET {good} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://127.0.0.1:{port}\r\n\r\n")), "HTTP/1.1 403 Forbidden");
        assert_eq!(status(format!("GET {good} HTTP/1.1\r\nHost: {host}\r\nOrigin: null\r\n\r\n")), "HTTP/1.1 403 Forbidden");
        assert_eq!(status(format!("GET {good} HTTP/1.1\r\nHost: {host}\r\nReferer: https://evil.example/\r\n\r\n")), "HTTP/1.1 403 Forbidden");
        for m in ["HEAD", "POST", "PUT", "OPTIONS", "DELETE"] {
            assert_eq!(status(format!("{m} {good} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n\r\n")), "HTTP/1.1 405 Method Not Allowed", "{m}");
        }
        let mut wrong = token.to_string();
        wrong.replace_range(0..2, if &token[0..2] == "00" { "11" } else { "00" });
        for bad in [format!("/theater/{wrong}"), format!("/theater/{}", &token[..63]), format!("/theater/{token}0"), "/".into(), format!("/{token}"), format!("/theater/{token}/x")]
        {
            assert_eq!(status(format!("GET {bad} HTTP/1.1\r\nHost: {host}\r\n\r\n")), "HTTP/1.1 404 Not Found", "{bad}");
        }
        assert_eq!(fake.ranges().len(), 1, "only the one good request reached the edge");

        // the peer must be 127.0.0.1 itself
        assert!(local_peer("127.0.0.1:5000".parse().unwrap()));
        for other in ["127.0.0.2:5000", "192.168.1.2:5000", "[::1]:5000", "[::ffff:127.0.0.1]:5000"] {
            assert!(!local_peer(other.parse().unwrap()), "{other}");
        }
    }

    #[test]
    fn d3_after_the_play_ends_its_url_is_dead() {
        let fake = Fake::new(1000, 1000);
        let play = start(&fake, || true);
        assert!(get(&play.proxy, "").0.starts_with("HTTP/1.1 200"));
        play.proxy.close();
        play.proxy.close();
        let (h, _) = get(&play.proxy, "");
        assert!(h.starts_with("HTTP/1.1 404"), "{h}");
        assert_eq!(play.proxy.stopped(), Some(ProxyStop::Closed));
        assert_eq!(*play.stops.lock().unwrap(), vec![ProxyStop::Closed], "heard once");
        assert_eq!(fake.ranges().len(), 1);
        // dropped: the port closes
        let port = play.proxy.port();
        drop(play);
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        assert!(wait(|| TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)));
    }

    #[test]
    fn unknown_length_pieces_require_eof_before_their_last_block() {
        let fake = Fake::new(10_000_011, 10);
        let range = "Range: bytes=9999990-10000009\r\n";
        fake.set(Mode::NoLength);
        let play = start(&fake, || true);
        assert_eq!(get(&play.proxy, range).1, fake.data[9_999_990..10_000_010]);
        assert!(play.proxy.stopped().is_none());

        fake.set(Mode::Long);
        for (bad_from, delivered) in [(0, 0), (10_000_000, 10)] {
            *fake.bad_from.lock().unwrap() = bad_from;
            let play = start(&fake, || true);
            let (_, body) = get(&play.proxy, range);
            assert_eq!(body, fake.data[9_999_990..9_999_990 + delivered]);
            assert!(wait(|| play.proxy.stopped() == Some(ProxyStop::BadAnswer)));
        }
    }

    #[test]
    fn d3_any_wrong_answer_of_the_edge_stops_the_play() {
        let cases = [
            (Mode::StartOff, ProxyStop::BadAnswer),
            (Mode::EndOff, ProxyStop::BadAnswer),
            (Mode::TotalOff, ProxyStop::BadAnswer),
            (Mode::NoRange, ProxyStop::BadAnswer),
            (Mode::LengthOff, ProxyStop::BadAnswer),
            (Mode::Short, ProxyStop::BadAnswer),
            (Mode::Garbled, ProxyStop::BadAnswer),
            (Mode::Status(302), ProxyStop::Refused(302)),
            (Mode::Status(401), ProxyStop::Refused(401)),
            (Mode::Status(403), ProxyStop::Refused(403)),
            (Mode::Status(404), ProxyStop::Refused(404)),
            (Mode::Status(416), ProxyStop::Refused(416)),
            (Mode::Status(502), ProxyStop::Refused(502)),
        ];
        for (mode, want) in cases {
            for first_piece in [true, false] {
                let fake = Fake::new(SIZE, 1 << 20);
                fake.set(mode);
                let play = start(&fake, || true);
                if !first_piece {
                    // the first piece (9_999_990..9_999_999) is right, the next one is not
                    *fake.bad_from.lock().unwrap() = 10_000_000;
                    let (h, body) = get(&play.proxy, "Range: bytes=9999990-\r\n");
                    assert!(h.starts_with("HTTP/1.1 206"), "{mode:?}: {h}");
                    assert!(body.len() < SIZE - 9_999_990, "{mode:?}: cut short");
                    assert_eq!(&body[..10], &fake.data[9_999_990..10_000_000]);
                } else {
                    let (h, body) = get(&play.proxy, "Range: bytes=0-\r\n");
                    // a piece cut short is found while passing it, after the head went out
                    if mode != Mode::Short {
                        assert!(h.is_empty() || !h.starts_with("HTTP/1.1 2"), "{mode:?}: no success head: {h}");
                    }
                    assert!(body.len() < 10_000_000);
                }
                assert!(wait(|| play.proxy.stopped().is_some()), "{mode:?}");
                assert_eq!(play.proxy.stopped(), Some(want), "{mode:?} first={first_piece}");
                // the reason is set before the owner hears it
                assert!(wait(|| !play.stops.lock().unwrap().is_empty()));
                assert_eq!(play.stops.lock().unwrap().clone(), vec![want]);
                let (h, _) = get(&play.proxy, "");
                assert!(h.starts_with("HTTP/1.1 404"), "{mode:?}: dead after: {h}");
                assert!(play.proxy.stopped().unwrap().note().is_some());
            }
        }
    }

    #[test]
    fn d3_when_mpv_goes_away_the_upstream_answer_is_dropped_and_nothing_is_fetched_ahead() {
        let fake = Fake::new(SIZE, 16 * 1024);
        let play = start(&fake, || true);
        let mut s = ask_open(&play.proxy, "0-");
        let mut buf = vec![0u8; 200_000];
        s.read_exact(&mut buf).unwrap();
        // mpv reads slowly: the proxy does not run ahead to the next piece
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(fake.ranges().len(), 1, "no prefetch");
        assert!(fake.read.load(Ordering::SeqCst) < 10_000_000, "the piece is passed as mpv takes it");
        drop(s);
        assert!(wait(|| fake.dropped.load(Ordering::SeqCst) == 1), "upstream dropped when mpv left");
        let read = fake.read.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(fake.read.load(Ordering::SeqCst), read, "nothing more is read");
        assert!(read < 10_000_000);
        assert_eq!(fake.ranges().len(), 1);
        assert!(play.proxy.stopped().is_none(), "a seek is not the end of the play");
        // mpv asks again (a seek): served
        let (h, body) = get(&play.proxy, &format!("Range: bytes={}-\r\n", SIZE - 10));
        assert!(h.starts_with("HTTP/1.1 206"));
        assert_eq!(body, fake.data[SIZE - 10..]);
    }

    fn served(p: &TheaterProxy) -> usize {
        p.inner.conns.lock().unwrap().len()
    }

    fn set_wait(p: &TheaterProxy, d: Duration) {
        p.inner.piece_wait_ms.store(d.as_millis() as u64, Ordering::SeqCst);
    }

    /// mpv's request, sent; the connection stays open.
    fn ask_open(p: &TheaterProxy, range: &str) -> TcpStream {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, p.port())).unwrap();
        write!(s, "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nRange: bytes={range}\r\n\r\n", path(p), p.port()).unwrap();
        s
    }

    /// Review 2 M⑤: the edge never sends its head. mpv leaving gives its
    /// place back at once; mpv staying is cut after the piece's wait, with
    /// no head; neither stops the play.
    #[test]
    fn r2_m5_a_head_the_edge_never_sends_gives_the_place_back() {
        let fake = Fake::new(SIZE, 64 * 1024);
        fake.set(Mode::HoldHead);
        let play = start(&fake, || true);
        // mpv leaves (a seek): its place is back long before the wait ends
        let s = ask_open(&play.proxy, "0-");
        assert!(wait(|| served(&play.proxy) == 1 && fake.ranges().len() == 1));
        let t = Instant::now();
        drop(s);
        assert!(wait(|| served(&play.proxy) == 0));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // mpv stays: cut once the piece has waited PIECE_WAIT (here 1 s)
        set_wait(&play.proxy, Duration::from_secs(1));
        let mut s = ask_open(&play.proxy, "0-");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let t = Instant::now();
        let mut out = vec![];
        let _ = s.read_to_end(&mut out);
        let cut = t.elapsed();
        assert!(out.is_empty(), "no head: {}", String::from_utf8_lossy(&out));
        assert!(cut >= Duration::from_millis(800) && cut < Duration::from_secs(4), "{cut:?}");
        assert!(wait(|| served(&play.proxy) == 0));
        assert!(play.proxy.stopped().is_none());
        // the threads given up on end once the edge moves
        fake.gate.release();
        assert!(wait(|| play.proxy.inner.upstreams.load(Ordering::SeqCst) == 0));
    }

    /// Review 2 M⑤: the edge sends the head and some of the body, then
    /// nothing. mpv staying is cut after the piece's wait (the time mpv
    /// itself takes is not counted); mpv leaving gives its place back at once.
    #[test]
    fn r2_m5_a_body_the_edge_stops_sending_is_cut_and_gives_the_place_back() {
        let fake = Fake::new(SIZE, 64 * 1024);
        fake.set(Mode::HoldBody);
        let play = start(&fake, || true);
        set_wait(&play.proxy, Duration::from_secs(1));
        let mut s = ask_open(&play.proxy, "0-");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        // mpv is slow to read at first: not counted against the piece
        std::thread::sleep(Duration::from_millis(1500));
        let t = Instant::now();
        let mut out = vec![];
        let _ = s.read_to_end(&mut out);
        let cut = t.elapsed();
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).expect("a head");
        assert!(String::from_utf8_lossy(&out[..split]).starts_with("HTTP/1.1 206"));
        assert_eq!(out.len() - split, 64 * 1024, "the one read the edge sent");
        assert!(cut < Duration::from_secs(4), "{cut:?}");
        assert!(wait(|| served(&play.proxy) == 0));
        assert!(play.proxy.stopped().is_none());
        // mpv leaving: its place is back long before the wait ends
        set_wait(&play.proxy, Duration::from_secs(60));
        let mut s = ask_open(&play.proxy, "0-");
        let mut b = vec![0u8; 1000];
        s.read_exact(&mut b).unwrap();
        assert!(wait(|| served(&play.proxy) == 1));
        let t = Instant::now();
        drop(s);
        assert!(wait(|| served(&play.proxy) == 0));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        fake.gate.release();
        assert!(wait(|| play.proxy.inner.upstreams.load(Ordering::SeqCst) == 0));
        assert!(wait(|| fake.dropped.load(Ordering::SeqCst) == 2), "each upstream answer dropped");
    }

    /// Review 2 M⑤: seek after seek against a stuck edge. The places fill
    /// (the next request is 503); once mpv lets go of them and the edge
    /// answers again, the next seek is served, before the stuck ones end.
    #[test]
    fn r2_m5_after_seeks_against_a_stuck_edge_the_next_seek_is_served() {
        let fake = Fake::new(SIZE, 64 * 1024);
        fake.set(Mode::HoldHead);
        let play = start(&fake, || true);
        let stuck: Vec<TcpStream> = (0..MAX_CONNECTIONS).map(|i| ask_open(&play.proxy, &format!("{}-", i * 1000))).collect();
        assert!(wait(|| served(&play.proxy) == MAX_CONNECTIONS));
        let (h, _) = get(&play.proxy, "Range: bytes=500-\r\n");
        assert!(h.starts_with("HTTP/1.1 503"), "{h}");
        drop(stuck);
        // more quick seeks, each let go at once
        for i in 0..6 {
            let s = ask_open(&play.proxy, &format!("{}-", 100_000 + i * 1000));
            std::thread::sleep(Duration::from_millis(50));
            drop(s);
        }
        assert!(wait(|| served(&play.proxy) == 0));
        let given_up = play.proxy.inner.upstreams.load(Ordering::SeqCst);
        assert!(given_up > 0, "the stuck upstream threads are still there");
        fake.set(Mode::Good);
        let t = Instant::now();
        let (h, body) = get(&play.proxy, &format!("Range: bytes={}-\r\n", SIZE - 100));
        assert!(h.starts_with("HTTP/1.1 206"), "{h}");
        assert_eq!(body, fake.data[SIZE - 100..]);
        assert!(t.elapsed() < Duration::from_secs(2));
        assert!(play.proxy.stopped().is_none());
        fake.gate.release();
        assert!(wait(|| play.proxy.inner.upstreams.load(Ordering::SeqCst) == 0));
    }

    /// Review L3: connections that never finish their head take no more
    /// than `MAX_HEADS` threads (one more is closed at once), each for at
    /// most `HEAD_TIME` in all (a head sent a byte at a time does not
    /// renew it), and mpv is served again once they are gone.
    #[test]
    fn l3_heads_not_read_yet_are_limited_in_number_and_time() {
        let fake = Fake::new(SIZE, 64 * 1024);
        let play = start(&fake, || true);
        let port = play.proxy.port();
        let idle: Vec<TcpStream> = (0..MAX_HEADS).map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap()).collect();
        assert!(wait(|| play.proxy.inner.heads.load(Ordering::SeqCst) == MAX_HEADS));
        // one more: closed at accept
        let mut extra = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        extra.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let t = Instant::now();
        let mut b = [0u8; 16];
        let r = extra.read(&mut b);
        assert!(matches!(r, Ok(0)) || r.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::WouldBlock && e.kind() != std::io::ErrorKind::TimedOut), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(fake.ranges().len(), 0);
        // they go: mpv is served again
        drop(idle);
        assert!(wait(|| play.proxy.inner.heads.load(Ordering::SeqCst) == 0));
        let (head, body) = get(&play.proxy, "Range: bytes=0-9\r\n");
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        assert_eq!(body, fake.data[..10]);
        // a head a byte at a time is cut at HEAD_TIME in all
        let mut drip = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let t = Instant::now();
        let req = format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Slow: ", path(&play.proxy));
        let mut cut = None;
        for (i, c) in req.bytes().chain(std::iter::repeat(b'a')).enumerate() {
            if drip.write_all(&[c]).is_err() || i > 400 {
                cut = Some(t.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            if t.elapsed() > HEAD_TIME + Duration::from_secs(1) {
                // the write may still succeed once: see whether the proxy has closed it
                drip.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                let mut b = [0u8; 16];
                if matches!(drip.read(&mut b), Ok(0) | Err(_)) && play.proxy.inner.heads.load(Ordering::SeqCst) == 0 {
                    cut = Some(t.elapsed());
                }
                break;
            }
        }
        let cut = cut.expect("the drip was cut");
        assert!(cut >= HEAD_TIME - Duration::from_millis(200) && cut < HEAD_TIME + Duration::from_secs(3), "{cut:?}");
        assert!(wait(|| play.proxy.inner.heads.load(Ordering::SeqCst) == 0));
        assert_eq!(fake.ranges().len(), 1);
    }

    #[test]
    fn d3_closing_cuts_an_open_answer() {
        let fake = Fake::new(SIZE, 16 * 1024);
        let play = start(&fake, || true);
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, play.proxy.port())).unwrap();
        write!(s, "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", path(&play.proxy), play.proxy.port()).unwrap();
        let mut buf = vec![0u8; 100_000];
        s.read_exact(&mut buf).unwrap();
        play.proxy.close();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut rest = vec![];
        let _ = s.read_to_end(&mut rest);
        assert!(rest.len() < SIZE, "cut");
        assert!(wait(|| fake.dropped.load(Ordering::SeqCst) == 1));
    }

    #[test]
    fn d3_a_stale_identity_stops_before_the_next_upstream_request() {
        let fake = Fake::new(SIZE, 1 << 20);
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        // current for the first piece only
        let play = start(&fake, move || c.fetch_add(1, Ordering::SeqCst) == 0);
        let (h, body) = get(&play.proxy, "Range: bytes=0-\r\n");
        assert!(h.starts_with("HTTP/1.1 206"));
        assert_eq!(body.len(), 10_000_000, "the first piece only");
        assert_eq!(fake.ranges().len(), 1);
        assert!(wait(|| play.proxy.stopped().is_some()));
        assert_eq!(play.proxy.stopped(), Some(ProxyStop::IdentityChanged));
        assert_eq!(ProxyStop::IdentityChanged.note(), Some("會員身分換了，放映廳播放已停止"));

        // stale from the start: the edge is never asked
        let fake = Fake::new(1000, 1000);
        let play = start(&fake, || false);
        let (h, _) = get(&play.proxy, "");
        assert!(!h.starts_with("HTTP/1.1 2"), "{h}");
        assert!(fake.ranges().is_empty());
        assert!(wait(|| play.proxy.stopped() == Some(ProxyStop::IdentityChanged)));
    }

    #[test]
    fn d3_nothing_prints_the_signed_url_or_the_cookie() {
        let fake = Fake::new(1000, 1000);
        let play = start(&fake, || true);
        let shown = format!("{:?} {:?}", play.proxy, Media::new(URL, COOKIE, 1, "mkv"));
        for secret in ["SECRETAPIKEY", "SECRETLINK", "yo_media", "abcdefghij", "jellyfin"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }

    #[test]
    fn d3_ranges_and_pieces() {
        assert_eq!(wanted(None, 100), Ok(None));
        assert_eq!(wanted(Some("bytes=0-"), 100), Ok(Some((0, 99))));
        assert_eq!(wanted(Some("bytes=10-20"), 100), Ok(Some((10, 20))));
        assert_eq!(wanted(Some("bytes=10-500"), 100), Ok(Some((10, 99))));
        for bad in ["bytes=100-", "bytes=-5", "bytes=5-4", "bytes=a-", "items=0-", "bytes=0-1,3-4"] {
            assert_eq!(wanted(Some(bad), 100), Err(()), "{bad}");
        }
        assert_eq!(content_range("bytes 0-9/10"), Some((0, 9, 10)));
        assert_eq!(content_range("bytes 0-9/*"), None);
        assert_eq!(piece_end(0, 25_000_123, u64::MAX), 9_999_999);
        assert_eq!(piece_end(9_999_999, 25_000_123, u64::MAX), 9_999_999);
        assert_eq!(piece_end(10_000_000, 25_000_123, u64::MAX), 19_999_999);
        assert_eq!(piece_end(20_000_000, 25_000_123, u64::MAX), 25_000_122);
        assert_eq!(piece_end(5, 25_000_123, 50), 50);
    }

    /// A one-shot HTTP server on 127.0.0.1: answers `answers` in turn, records each request head.
    fn stand_in(answers: Vec<String>) -> (u16, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let heads = Arc::new(Mutex::new(vec![]));
        let h = heads.clone();
        let t = std::thread::spawn(move || {
            for a in answers {
                let Ok((mut s, _)) = l.accept() else { return };
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut buf = vec![];
                let mut b = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut b) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&b[..n]),
                    }
                }
                h.lock().unwrap().push(String::from_utf8_lossy(&buf).to_string());
                let _ = s.write_all(a.as_bytes());
            }
        });
        (port, heads, t)
    }

    #[test]
    fn d3_the_real_upstream_sends_the_cookie_and_range_and_never_follows_a_redirect() {
        // the place a redirect would lead: must never be asked
        let elsewhere = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        elsewhere.set_nonblocking(true).unwrap();
        let other = elsewhere.local_addr().unwrap().port();
        let (port, heads, t) = stand_in(vec![
            format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{other}/Videos/x/stream\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 10-14/100\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".into(),
        ]);
        let up = UreqUpstream::new("test/1", Some("https://studio.example"));
        let url = format!("http://127.0.0.1:{port}/Videos/0123456789abcdef0123456789abcdef/stream.mkv?ApiKey=SECRETAPIKEY&yo=SECRETLINK");
        let a = up.get(&url, COOKIE, 0, 9).ok().unwrap();
        assert_eq!(a.status, 302);
        std::thread::sleep(Duration::from_millis(200));
        assert!(elsewhere.accept().is_err(), "the Location was not visited");
        let mut a = up.get(&url, COOKIE, 10, 14).ok().unwrap();
        assert_eq!((a.status, a.content_range.as_deref(), a.content_length), (206, Some("bytes 10-14/100"), Some(5)));
        let mut body = String::new();
        a.body.read_to_string(&mut body).unwrap();
        assert_eq!(body, "hello");
        t.join().unwrap();
        let heads = heads.lock().unwrap().clone();
        assert!(heads[0].contains(&format!("Cookie: {COOKIE}")) && heads[0].contains("Range: bytes=0-9"), "{}", heads[0]);
        assert!(heads[1].contains("Range: bytes=10-14"));
        assert!(heads.iter().all(|h| h.contains("User-Agent: test/1") && h.contains("Origin: https://studio.example")));

        // nobody there: a bare UpstreamDown, nothing of the URL
        let gone = format!("http://127.0.0.1:{port}/Videos/x/stream?ApiKey=SECRETAPIKEY");
        assert_eq!(up.get(&gone, COOKIE, 0, 1).err(), Some(UpstreamDown));
    }

    #[test]
    fn d3_a_redirect_from_the_edge_stops_the_play_through_the_real_upstream() {
        let (port, _heads, t) = stand_in(vec!["HTTP/1.1 302 Found\r\nLocation: https://evil.example/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()]);
        let url = format!("http://127.0.0.1:{port}/Videos/0123456789abcdef0123456789abcdef/stream");
        let proxy = TheaterProxy::start(Media::new(&url, COOKIE, 100, "mp4"), Arc::new(UreqUpstream::new("test", None)), || true, |_| {}).unwrap();
        let (h, _) = get(&proxy, "");
        assert!(!h.starts_with("HTTP/1.1 2"), "{h}");
        assert!(wait(|| proxy.stopped().is_some()));
        assert_eq!(proxy.stopped(), Some(ProxyStop::Refused(302)));
        t.join().unwrap();
    }
}
