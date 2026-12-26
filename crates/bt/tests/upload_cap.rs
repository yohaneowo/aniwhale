//! Review H03 and R2-H12 (phase 2A fix 2): the upload cap holds where the
//! bytes are handed to the network, for every peer of every torrent
//! together, in every one-second window; and what peers can make the app
//! queue is bounded.
//!
//! The acceptance rule, straight from the owner's cap: in no window of one
//! second are more than 102,400 bytes of shared data written to sockets.
//!
//! Permits issued at enqueue time used to accumulate without bound while
//! a peer was stalled and burst onto the wire when it resumed.

mod common;

use anime_bt::{paced_rate, Engine, APP_UPLOAD_LIMIT, PACE_BURST};
use common::*;
use librqbit::upload_pace::{write_all_paced, PaceClock, Paced, UploadPace, UploadQueue, UploadTicket, MAX_QUEUED_PER_PEER, MAX_QUEUED_PER_SESSION};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::AsyncWrite;

const CAP: u64 = APP_UPLOAD_LIMIT as u64;

/// A socket that takes at most 4 KiB per write, records when it took what,
/// and stops taking anything between `stall.0` and `stall.1` (TCP
/// backpressure: the peer stopped reading), then takes again.
struct FakeSocket {
    t0: Instant,
    stall: Option<(f64, f64)>,
    took: Arc<Mutex<Vec<(f64, u64)>>>,
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl AsyncWrite for FakeSocket {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        if let Some((a, b)) = self.stall {
            let now = self.t0.elapsed().as_secs_f64();
            if now >= a && now < b {
                let wake = self.t0 + Duration::from_secs_f64(b);
                let t = self.timer.get_or_insert_with(|| Box::pin(tokio::time::sleep_until(wake.into())));
                std::task::ready!(t.as_mut().poll(cx));
            }
        }
        let n = buf.len().min(4096);
        self.took.lock().unwrap().push((self.t0.elapsed().as_secs_f64(), n as u64));
        Poll::Ready(Ok(n))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn a_stall_timer_already_ready_on_poll_allows_the_write() {
    // Model a deadline that passed between sampling the stall and polling the timer.
    let timer = tokio::time::sleep_until(tokio::time::Instant::now() - Duration::from_secs(1));
    let mut socket = FakeSocket { t0: Instant::now(), stall: Some((0.0, 60.0)), took: Arc::default(), timer: Some(Box::pin(timer)) };
    let mut cx = Context::from_waker(std::task::Waker::noop());
    assert!(matches!(Pin::new(&mut socket).poll_write(&mut cx, &[1]), Poll::Ready(Ok(1))));
}

/// Three peers (two of one torrent, one of another) share the session's
/// pace and ask for piece after piece; one connection stalls for 2.5 s and
/// then takes again. In every sliding window of one second the sockets
/// together took at most the cap, also right after the stall.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h03_the_cap_counts_what_the_sockets_took() {
    let pace = Arc::new(UploadPace::new(paced_rate(APP_UPLOAD_LIMIT), PACE_BURST));
    let took = Arc::new(Mutex::new(vec![]));
    let t0 = Instant::now();
    let piece = vec![7u8; 13 + 16 * 1024];
    let mut tasks = vec![];
    for stall in [None, Some((1.0, 3.5)), None] {
        let (pace, took, piece) = (pace.clone(), took.clone(), piece.clone());
        tasks.push(tokio::spawn(async move {
            let mut s = FakeSocket { t0, stall, took, timer: None };
            while t0.elapsed() < Duration::from_secs(6) {
                write_all_paced(&mut s, &piece, &pace).await.unwrap();
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let took = took.lock().unwrap().clone();
    let total: u64 = took.iter().map(|(_, b)| b).sum();
    let (at, worst) = worst_window(&took, 1.0);
    let after: u64 = took.iter().filter(|(t, _)| *t >= 3.5 && *t < 4.5).map(|(_, b)| b).sum();
    println!("{{\"cap\":{CAP},\"worst_second\":{worst},\"worst_at_s\":{at:.2},\"second_after_the_stall\":{after},\"total\":{total},\"pace_sent\":{}}}", pace.sent());
    assert!(worst <= CAP, "the second from {at:.2} s: {worst} B > {CAP} B");
    assert!(after <= CAP);
    assert_eq!(pace.sent() as u64, total, "the pace counted exactly what the sockets took");
    assert!(worst >= CAP / 2, "uploads still happen: {worst} B in the busiest second");
}

/// End to end on 127.0.0.1: the app's engine seeds two made-up torrents;
/// one peer of each asks for chunk after chunk (one of them stops reading
/// for 3 s and resumes), and a third peer sends 400 requests at once.
/// * what the engine hands to the network, all together: ≤ 102,400 B in
///   every one-second window (the pace's own count);
/// * the peers that keep reading received ≤ 102,400 B in every one-second
///   window, all together;
/// * the flooding peer gets at most what its bounded queue holds, and the
///   session's queue never holds more than its limit (R2-H12).
#[test]
fn h03_r2h12_the_seeder_shares_at_most_the_cap_and_queues_little() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("bt-cache");
    let e = Arc::new(Engine::start(seeder_config(&cache)).unwrap());
    let (_a, ma) = seed(&e, &cache, "a.bin", 4 * 1024 * 1024, 1);
    let (_b, mb) = seed(&e, &cache, "b.bin", 4 * 1024 * 1024, 2);
    let addr = e.listen_addr().unwrap();
    let t0 = Instant::now();
    let until = 9.0;
    let (p1, h1) = fake_peer(addr, &ma, Plan { burst: 0, in_flight: 6, stall: None, until }, t0, 1);
    let (p2, h2) = fake_peer(addr, &mb, Plan { burst: 0, in_flight: 32, stall: Some((2.0, 5.0)), until }, t0, 2);
    let (p3, h3) = fake_peer(addr, &ma, Plan { burst: 400, in_flight: 0, stall: None, until }, t0, 3);
    let mut sent = vec![];
    let mut most_queued = 0;
    while t0.elapsed().as_secs_f64() < until {
        sent.push((t0.elapsed().as_secs_f64(), e.upload_sent()));
        most_queued = most_queued.max(e.upload_queue_len());
        std::thread::sleep(Duration::from_millis(5));
    }
    for h in [h1, h2, h3] {
        h.join().unwrap();
    }
    let (at, worst_sent) = worst_growth(&sent, 1.0);
    let normal: Vec<(f64, u64)> = p1.pieces.lock().unwrap().iter().chain(p3.pieces.lock().unwrap().iter()).cloned().collect();
    let (nat, worst_normal) = worst_window(&normal, 1.0);
    let p2_pieces = p2.pieces.lock().unwrap().clone();
    let (rat, worst_p2) = worst_window(&p2_pieces, 1.0);
    let flood = p3.pieces.lock().unwrap().len();
    let total = sent.last().unwrap().1;
    println!(
        "{{\"cap\":{CAP},\"handed_to_network_worst_second\":{worst_sent},\"at_s\":{at:.2},\"total_handed\":{total},\"avg_Bps\":{:.0},\
\"readers_worst_second\":{worst_normal},\"readers_at_s\":{nat:.2},\"stalled_peer_worst_second_received\":{worst_p2},\"stalled_at_s\":{rat:.2},\
\"flooder_requested\":{},\"flooder_got\":{flood},\"most_queued\":{most_queued}}}",
        total as f64 / until,
        p3.requested.load(std::sync::atomic::Ordering::SeqCst)
    );
    assert!(p1.connected.load(std::sync::atomic::Ordering::SeqCst) && p2.connected.load(std::sync::atomic::Ordering::SeqCst));
    assert!(worst_sent <= CAP, "handed to the network from {at:.2} s: {worst_sent} B > {CAP} B");
    assert!(worst_normal <= CAP, "received by the peers that kept reading, from {nat:.2} s: {worst_normal} B > {CAP} B");
    assert!(total as f64 / until <= CAP as f64);
    assert!(total >= CAP * 3, "the seeder does share: {total} B in {until} s");
    assert!(most_queued <= MAX_QUEUED_PER_SESSION, "{most_queued} requests waiting");
    // Allow for requests that arrive after a previous write has completed.
    assert!(flood <= MAX_QUEUED_PER_PEER + 2, "the flooding peer got {flood} pieces");
    assert!(!p2_pieces.is_empty() && p2_pieces.iter().any(|(t, _)| *t > 5.0), "the stalled peer is served again after it resumes");
}

/// H03 alone: one peer pipelines 32 requests, stops reading for 7 s (long
/// enough for the socket buffers to fill), then reads again. What the engine
/// hands to the network stays within the cap in every second, also when the
/// peer resumes (previously 442,368 B in the first second).
#[test]
fn h03_a_peer_that_stalls_gets_no_burst_when_it_resumes() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("bt-cache");
    let e = Arc::new(Engine::start(seeder_config(&cache)).unwrap());
    let (_b, mb) = seed(&e, &cache, "b.bin", 4 * 1024 * 1024, 2);
    let addr = e.listen_addr().unwrap();
    let t0 = Instant::now();
    let until = 11.0;
    let (p2, h2) = fake_peer(addr, &mb, Plan { burst: 0, in_flight: 32, stall: Some((1.0, 8.0)), until }, t0, 2);
    let mut sent = vec![];
    while t0.elapsed().as_secs_f64() < until {
        sent.push((t0.elapsed().as_secs_f64(), e.upload_sent()));
        std::thread::sleep(Duration::from_millis(5));
    }
    h2.join().unwrap();
    let (at, worst) = worst_growth(&sent, 1.0);
    let after: u64 = sent.iter().find(|(t, _)| *t >= 9.0).map(|x| x.1).unwrap_or(0) - sent.iter().find(|(t, _)| *t >= 8.0).map(|x| x.1).unwrap_or(0);
    println!("{{\"handed_to_network_worst_second\":{worst},\"at_s\":{at:.2},\"second_after_resuming\":{after},\"pieces\":{}}}", p2.pieces.lock().unwrap().len());
    assert!(worst <= CAP, "handed to the network from {at:.2} s: {worst} B > {CAP} B");
    assert!(p2.pieces.lock().unwrap().iter().any(|(t, _)| *t > 8.0), "served again after it resumed");
}

/// A clock the test moves.
struct TestClock {
    base: Instant,
    ns: AtomicU64,
}

impl TestClock {
    fn new() -> TestClock {
        TestClock { base: Instant::now(), ns: AtomicU64::new(0) }
    }
    fn advance(&self, d: Duration) {
        self.ns.fetch_add(d.as_nanos() as u64, Ordering::SeqCst);
    }
    fn secs(&self) -> f64 {
        self.ns.load(Ordering::SeqCst) as f64 / 1e9
    }
}

impl PaceClock for TestClock {
    fn now(&self) -> Instant {
        self.base + Duration::from_nanos(self.ns.load(Ordering::SeqCst))
    }
}

/// R3-03, with a clock the test controls: eight writers (peers of several
/// torrents) share the session's pace. Their sockets take a part of what
/// they are given, or nothing; and now and then a writer is descheduled in
/// the middle of its write for 0.3–1.4 s of the clock while the others keep
/// trying. Taking tokens, the write and counting what the socket took are
/// one step, so in every window of one second of the clock the sockets
/// took at most burst + rate = 98,304 B (the cap is 102,400 B).
#[test]
fn r3_03_with_a_controlled_clock_paused_writers_never_exceed_the_cap() {
    let clock = Arc::new(TestClock::new());
    let pace = Arc::new(UploadPace::with_clock(paced_rate(APP_UPLOAD_LIMIT), PACE_BURST, clock.clone()));
    let took: Arc<Mutex<Vec<(f64, u64)>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let until = 60.0;
    let writers: Vec<_> = (0..8u64)
        .map(|w| {
            let (clock, pace, took, stop) = (clock.clone(), pace.clone(), took.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut i = 0u64;
                while !stop.load(Ordering::SeqCst) {
                    i += 1;
                    let r = pace.write_with(13 + 16 * 1024, |n| {
                        if i % 17 == w {
                            // descheduled in the middle of the write
                            clock.advance(Duration::from_millis(300 + 150 * w));
                        }
                        if i.is_multiple_of(5) {
                            return Poll::Pending; // the socket is full: takes nothing
                        }
                        let k = n.min(4096 * (1 + (i % 4) as usize));
                        took.lock().unwrap().push((clock.secs(), k as u64));
                        Poll::Ready(Ok(k))
                    });
                    if matches!(r, Paced::Wait(_)) {
                        std::thread::yield_now();
                    }
                }
            })
        })
        .collect();
    // time passes: 1 ms of the clock at a time
    while clock.secs() < until {
        clock.advance(Duration::from_millis(1));
        for _ in 0..20 {
            std::thread::yield_now();
        }
    }
    stop.store(true, Ordering::SeqCst);
    for w in writers {
        w.join().unwrap();
    }
    let took = took.lock().unwrap().clone();
    let total: u64 = took.iter().map(|(_, b)| b).sum();
    let (at, worst) = worst_window(&took, 1.0);
    let bound = PACE_BURST as u64 + paced_rate(APP_UPLOAD_LIMIT) as u64;
    println!(
        "{{\"writers\":8,\"clock_s\":{:.1},\"writes\":{},\"worst_second\":{worst},\"at_s\":{at:.2},\"bound\":{bound},\"cap\":{CAP},\"avg_Bps\":{:.0}}}",
        clock.secs(),
        took.len(),
        total as f64 / clock.secs()
    );
    assert!(worst <= bound, "the second from {at:.2} s: {worst} B > {bound} B");
    assert!(worst <= CAP);
    assert_eq!(pace.sent() as u64, total, "the pace counted exactly what the sockets took");
    // (the pauses take clock time in which nothing is written)
    assert!(total as f64 / clock.secs() > paced_rate(APP_UPLOAD_LIMIT) as f64 * 0.2, "uploads still happen");
}

/// A socket whose first write blocks the writer's thread until `release`
/// (the writer is descheduled right after it got its tokens, before the
/// socket took anything), then takes up to 16 KiB per write.
struct PausedOnce {
    t0: Instant,
    release: Instant,
    first: bool,
    took: Arc<Mutex<Vec<(f64, u64)>>>,
}

impl AsyncWrite for PausedOnce {
    fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        if self.first {
            self.first = false;
            if let Some(d) = self.release.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
        }
        let n = buf.len().min(16 * 1024);
        let at = self.t0.elapsed().as_secs_f64();
        self.took.lock().unwrap().push((at, n as u64));
        Poll::Ready(Ok(n))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// R3-03, in real time: twelve writers (each on its own thread) get their
/// tokens and are then held up before their sockets take anything, until
/// 2 s; meanwhile the others keep getting tokens. Whatever they were given
/// must not land in one second together with the tokens given since: in
/// every window of one second the sockets took at most the cap.
#[test]
fn r3_03_writers_held_up_after_their_tokens_never_land_in_one_second() {
    let pace = Arc::new(UploadPace::new(paced_rate(APP_UPLOAD_LIMIT), PACE_BURST));
    let took: Arc<Mutex<Vec<(f64, u64)>>> = Arc::default();
    let t0 = Instant::now();
    let release = t0 + Duration::from_secs(2);
    let piece = vec![7u8; 13 + 16 * 1024];
    let writers: Vec<_> = (0..12)
        .map(|_| {
            let (pace, took, piece) = (pace.clone(), took.clone(), piece.clone());
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async {
                    let mut s = PausedOnce { t0, release, first: true, took };
                    while t0.elapsed() < Duration::from_secs(5) {
                        write_all_paced(&mut s, &piece, &pace).await.unwrap();
                    }
                })
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    let took = took.lock().unwrap().clone();
    let (at, worst) = worst_window(&took, 1.0);
    let after: u64 = took.iter().filter(|(t, _)| *t >= 2.0 && *t < 3.0).map(|(_, b)| b).sum();
    println!("{{\"writers\":12,\"worst_second\":{worst},\"at_s\":{at:.2},\"second_after_the_release\":{after},\"cap\":{CAP}}}");
    assert!(took.iter().any(|&(t, bytes)| t >= release.duration_since(t0).as_secs_f64() && bytes > 0), "writers sent data after release");
    assert!(worst <= CAP, "the second from {at:.2} s: {worst} B > {CAP} B");
}

/// R3-03: what the app writes to a peer that only connects — the
/// handshake, the bitfield, the extended handshake, unchoke — goes through
/// the session's pace too (counted by it), and still arrives.
#[test]
fn r3_03_control_messages_go_through_the_pace() {
    use std::io::{Read, Write};
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("bt-cache");
    let e = Arc::new(Engine::start(seeder_config(&cache)).unwrap());
    let (_a, ma) = seed(&e, &cache, "a.bin", 1024 * 1024, 1);
    let before = e.upload_sent();
    let mut sock = std::net::TcpStream::connect(e.listen_addr().unwrap()).unwrap();
    let mut hs = vec![19u8];
    hs.extend_from_slice(b"BitTorrent protocol");
    hs.extend_from_slice(&[0, 0, 0, 0, 0, 0x10, 0, 0]); // extended messages
    hs.extend_from_slice(&hash20(&ma.info_hash));
    hs.extend_from_slice(b"-XX0001-controlonly1");
    sock.write_all(&hs).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut back = [0u8; 68];
    sock.read_exact(&mut back).unwrap();
    let mut got = 68usize;
    let mut buf = [0u8; 4096];
    let t = Instant::now();
    sock.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    while t.elapsed() < Duration::from_secs(2) {
        match sock.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(_) => {}
        }
    }
    let counted = e.upload_sent() - before;
    println!("{{\"received_by_the_peer\":{got},\"counted_by_the_pace\":{counted}}}");
    assert!(counted >= 68, "the handshake went out under the pace: {counted} B counted");
    assert!(counted as usize >= got, "every byte the peer got was counted by the pace: {got} B got, {counted} B counted");
}

#[test]
fn upload_tickets_enforce_both_limits_and_release_capacity() {
    let session = UploadQueue::default();
    let mut tickets = Vec::new();
    while tickets.len() < MAX_QUEUED_PER_SESSION {
        let peer = UploadQueue::default();
        for _ in 0..MAX_QUEUED_PER_PEER {
            tickets.push(UploadTicket::take(&peer, &session).unwrap());
        }
        assert!(UploadTicket::take(&peer, &session).is_none());
        assert_eq!(peer.len(), MAX_QUEUED_PER_PEER);
        assert_eq!(session.len(), tickets.len());
    }
    let extra = UploadQueue::default();
    assert!(UploadTicket::take(&extra, &session).is_none());
    assert!(extra.is_empty());
    tickets.pop();
    tickets.push(UploadTicket::take(&extra, &session).unwrap());
    drop(tickets);
    assert!(extra.is_empty() && session.is_empty());
}

/// Observe a write in progress. Total chunks received over several seconds
/// can exceed the queue capacity as completed writes free their slots.
#[test]
fn r3_m01_a_request_being_written_keeps_its_place() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("bt-cache");
    let mut config = seeder_config(&cache);
    config.upload_limit_bps = 24 * 1024;
    let e = Engine::start(config).unwrap();
    let (_, ma) = seed(&e, &cache, "a.bin", PIECE as usize, 1);
    let t0 = Instant::now();
    let (p, h) = fake_peer(e.listen_addr().unwrap(), &ma, Plan { burst: 2, in_flight: 0, stall: None, until: 7.0 }, t0, 3);
    // The 16 KiB burst may cover the first chunk. A further 2 KiB exceeds
    // the handshake and framing, so the second chunk must be in flight.
    let mut during = None;
    while !h.is_finished() {
        if e.upload_sent() > u64::from(CHUNK) + 2048 {
            let queued = e.upload_queue_len();
            if e.upload_sent() < 2 * u64::from(CHUNK) {
                during = Some(queued);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    h.join().unwrap();
    assert_eq!(during, Some(1), "the second write must retain its ticket");
    assert_eq!(p.pieces.lock().unwrap().len(), 2);
    assert_eq!(e.upload_queue_len(), 0);
}
