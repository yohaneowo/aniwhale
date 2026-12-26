//! anime-desktop patch (phase 2A fix 2 and fix 3; reviews H03, R2-H12, R3-03,
//! R3-M01).
//!
//! The upload cap is applied where the bytes are handed to the socket: one
//! token bucket for the whole session (every peer of every torrent), for
//! every byte written to a peer — pieces, metadata, and the control
//! messages (handshake, bitfield, extended handshake, PEX, have, requests,
//! keep-alive) alike ([`PacedWriter`]).
//!
//! Fix 3 (R3-03): reading the bucket, the socket's non-blocking
//! `poll_write`, and taking exactly the bytes it accepted are one critical
//! section ([`UploadPace::write_with`]), and the bucket's clock is set to the
//! moment *after* that write. So tokens can never be taken by one writer and
//! spent later next to another writer's newer tokens (a writer that is
//! descheduled holds the lock, and the time it held it earns nothing). In
//! any window of `t` seconds the session hands at most `burst + rate * t`
//! bytes to the network. The clock is a parameter ([`PaceClock`]) so this
//! can be shown with a controlled clock.
//!
//! What a peer can make us queue is bounded too ([`UploadQueue`]): a request
//! over the per-peer or the session limit is dropped, never queued.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::io::AsyncWrite;

/// Smallest write the pace waits for (a write never goes out in tiny bits).
pub const MIN_WRITE: usize = 4096;

/// Where the pace reads the time.
pub trait PaceClock: Send + Sync {
    fn now(&self) -> Instant;
}

/// The real clock.
pub struct SystemClock;

impl PaceClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// What [`UploadPace::write_with`] did.
#[derive(Debug)]
pub enum Paced<T> {
    /// not enough tokens: nothing was written; try again after this long
    Wait(Duration),
    /// the write was made (its result)
    Done(T),
}

pub struct UploadPace {
    rate: f64,
    burst: f64,
    clock: Arc<dyn PaceClock>,
    /// tokens, and the time they were counted at
    state: Mutex<(f64, Instant)>,
    /// every byte the pace let out (for tests and stats)
    sent: AtomicUsize,
}

impl UploadPace {
    /// `rate` bytes per second, at most `burst` bytes at once (and at most
    /// `burst` saved up while idle). The bucket starts empty.
    pub fn new(rate: u32, burst: u32) -> UploadPace {
        UploadPace::with_clock(rate, burst, Arc::new(SystemClock))
    }

    /// [`UploadPace::new`] reading the time from `clock`.
    pub fn with_clock(rate: u32, burst: u32, clock: Arc<dyn PaceClock>) -> UploadPace {
        let rate = rate.max(1) as f64;
        let burst = (burst.max(MIN_WRITE as u32)) as f64;
        let now = clock.now();
        UploadPace {
            rate,
            burst,
            clock,
            state: Mutex::new((0.0, now)),
            sent: AtomicUsize::new(0),
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate as u32
    }

    pub fn burst(&self) -> u32 {
        self.burst as u32
    }

    /// Bytes let out so far.
    pub fn sent(&self) -> usize {
        self.sent.load(Ordering::Relaxed)
    }

    /// One paced write, all in one critical section: the tokens there are
    /// now (at least `min(want, MIN_WRITE)` must be), `write(n)` — a
    /// non-blocking write of at most `n` bytes, such as a socket's
    /// `poll_write` — and exactly the bytes it accepted taken from the
    /// bucket, whose clock is then set to the time after the write. Nothing
    /// is taken for a write that accepted nothing.
    pub fn write_with<F>(&self, want: usize, write: F) -> Paced<Poll<std::io::Result<usize>>>
    where
        F: FnOnce(usize) -> Poll<std::io::Result<usize>>,
    {
        if want == 0 {
            return Paced::Done(write(0));
        }
        let need = want.min(MIN_WRITE) as f64;
        let mut g = self.state.lock();
        let before = self.clock.now();
        let (tokens, last) = *g;
        let tokens = (tokens + before.saturating_duration_since(last).as_secs_f64() * self.rate)
            .min(self.burst);
        if tokens < need {
            *g = (tokens, before);
            return Paced::Wait(
                Duration::from_secs_f64((need - tokens) / self.rate).max(Duration::from_millis(1)),
            );
        }
        let n = (want as f64).min(tokens.floor()) as usize;
        let r = write(n);
        match &r {
            Poll::Ready(Ok(k)) if *k > 0 => {
                let k = (*k).min(n);
                // the time the write took earns nothing
                let after = self.clock.now().max(before);
                *g = (tokens - k as f64, after);
                self.sent.fetch_add(k, Ordering::Relaxed);
            }
            _ => *g = (tokens, before),
        }
        Paced::Done(r)
    }
}

/// Write all of `buf`, paced by `pace` (each write through
/// [`UploadPace::write_with`]).
pub async fn write_all_paced<W: AsyncWrite + Unpin + ?Sized>(
    w: &mut W,
    buf: &[u8],
    pace: &UploadPace,
) -> std::io::Result<()> {
    let mut off = 0usize;
    let mut sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
    std::future::poll_fn(|cx: &mut Context<'_>| {
        loop {
            if off == buf.len() {
                return Poll::Ready(Ok(()));
            }
            if let Some(s) = sleep.as_mut() {
                match s.as_mut().poll(cx) {
                    Poll::Ready(()) => sleep = None,
                    Poll::Pending => return Poll::Pending,
                }
            }
            match pace.write_with(buf.len() - off, |n| {
                Pin::new(&mut *w).poll_write(cx, &buf[off..off + n])
            }) {
                Paced::Wait(d) => sleep = Some(Box::pin(tokio::time::sleep(d))),
                Paced::Done(Poll::Ready(Ok(0))) => {
                    return Poll::Ready(Err(std::io::ErrorKind::WriteZero.into()));
                }
                Paced::Done(Poll::Ready(Ok(k))) => off += k,
                Paced::Done(Poll::Ready(Err(e))) => return Poll::Ready(Err(e)),
                Paced::Done(Poll::Pending) => return Poll::Pending,
            }
        }
    })
    .await
}

/// A peer connection's writer with every byte under the session's pace
/// (fix 3, R3-03: control messages too). Without a pace it writes as is.
pub struct PacedWriter<W> {
    inner: W,
    pace: Option<Arc<UploadPace>>,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<W> PacedWriter<W> {
    pub fn new(inner: W, pace: Option<Arc<UploadPace>>) -> PacedWriter<W> {
        PacedWriter {
            inner,
            pace,
            sleep: None,
        }
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for PacedWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let Some(pace) = this.pace.clone() else {
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        };
        loop {
            if let Some(s) = this.sleep.as_mut() {
                match s.as_mut().poll(cx) {
                    Poll::Ready(()) => this.sleep = None,
                    Poll::Pending => return Poll::Pending,
                }
            }
            let inner = &mut this.inner;
            match pace.write_with(buf.len(), |n| Pin::new(inner).poll_write(cx, &buf[..n])) {
                Paced::Wait(d) => this.sleep = Some(Box::pin(tokio::time::sleep(d))),
                Paced::Done(r) => return r,
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Most upload requests one peer may have waiting.
pub const MAX_QUEUED_PER_PEER: usize = 8;
/// Most upload requests the whole session may have waiting.
pub const MAX_QUEUED_PER_SESSION: usize = 32;

/// Counts upload requests waiting to be written (a peer's and the session's).
#[derive(Clone, Default, Debug)]
pub struct UploadQueue(Arc<AtomicUsize>);

impl UploadQueue {
    fn reserve(&self, limit: usize) -> Option<usize> {
        self.0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < limit).then_some(n + 1)
            })
            .ok()
    }

    pub fn len(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One queued upload request; it keeps its place until its write is over
/// (R3-M01) or it is dropped (the connection gone, the queue dropped).
#[derive(Debug)]
pub struct UploadTicket {
    peer: UploadQueue,
    session: UploadQueue,
}

impl UploadTicket {
    /// A place in both queues, or `None` (the request is dropped).
    pub fn take(peer: &UploadQueue, session: &UploadQueue) -> Option<UploadTicket> {
        peer.reserve(MAX_QUEUED_PER_PEER)?;
        if session.reserve(MAX_QUEUED_PER_SESSION).is_none() {
            peer.0.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(UploadTicket {
            peer: peer.clone(),
            session: session.clone(),
        })
    }
}

impl Drop for UploadTicket {
    fn drop(&mut self) {
        self.peer.0.fetch_sub(1, Ordering::SeqCst);
        self.session.0.fetch_sub(1, Ordering::SeqCst);
    }
}
