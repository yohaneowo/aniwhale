//! 放映廳 in the app (phase 3d part 1, docs/phase3d-1-spec.md §7): a member
//! plays a Jellyfin item of the website's theater through the local proxy.
//!
//! - Only a member whose identity `/me` confirmed for this very token sees
//!   the theater (§7.1); every command here answers `theater-not-member`
//!   otherwise, before anything goes on the network.
//! - **Snapshot** (§7.5): the site's token, the member and its token set,
//!   taken under the credentials lock, with the theater's generation read
//!   under it too. A play uses only its snapshot's token from then on.
//! - **A play** (§7.3): `plans` (with `ack` when the owner confirmed the
//!   reminder, §7.4), the plan checked by the client, the job registered
//!   (refused if the generation moved: its `end` still goes out with the
//!   snapshot), the resume row taken over, the local proxy started, mpv on
//!   the proxy's URL with the preload limits of D5 (`PRELOAD`).
//! - **While it plays** one worker per play: `renew` every
//!   `renewEverySeconds` with `played {seq, total}` (§3.2: `total` is the
//!   seconds mpv actually played, no pause and no seek; `seq` grows by one
//!   per new report and a retry repeats it); 401/402/403/404/409 and other
//!   refusals stop the play with a note, the network and 5xx are retried
//!   every 30 s until the grant lapses; the resume position written at most
//!   every 15 s.
//! - **The end** (finished, stopped, switched, the app closing, the
//!   identity changed): the proxy closes, the last position is written,
//!   `end` goes out with the last `played`, best effort. After 6 hours the
//!   edge refuses the signed link: `end` first, then the note.
//! - Nothing of a theater play goes to the play journal, `watch_time`,
//!   `bt_plays` or Trakt, nor to the website or Jellyfin besides the API
//!   above (§7.3.10).
//!
//! Lock order (§7.5): `credentials` → `TheaterState`. `TheaterState` is a
//! leaf: nothing is locked, written or asked over the network under it.
//!
//! **The generation** (review H1, H2, H4): the theater's generation moves
//! on with every identity change, in the same credentials hold. It carries
//! no secret; the page reads it ([`theater_identity`], and the
//! `theater-identity` event on every change) and sends it with every
//! command. A command whose generation is not the one now answers
//! `theater-identity-changed` before anything is asked, and so does one
//! whose generation moved on while it waited for the network (its answer
//! is dropped). A play's every step that reaches beyond itself — coming to
//! the front, taking the video area, starting mpv, asking for danmaku — is
//! checked against its own generation first.
//!
//! **One gate for every side effect** (review 2, docs/phase3d-1-spec.md
//! §18.4): the generation moves on only inside a hold of `credentials` (the
//! caller of [`retire_locked`] holds it). A side effect of a snapshot is
//! approved in such a hold too ([`approve`], [`approve_play`]): the
//! generation is checked and the step that cannot be taken back — handing a
//! request to the network, publishing a player — follows with no waiting in
//! between. So every side effect is ordered against every identity change:
//! approved before it (then it is that change's to clean up, like a request
//! on its way) or refused after it.

use crate::member_cmds;
use crate::plays::{Active, Key, Taken};
use crate::state::{AppState, S_MPV};
use anime_core::danmaku::{site, DanmakuSource, MatchAnswer, MatchQuery, SourceStatus};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::journal::PlayKind;
use anime_core::member::theater::{self as core_theater, theater_error_of, Ack, Detail, Item, Plan, Played, SearchHit, Status, TheaterClient};
use anime_core::member::theater_proxy::{Media, ProxyStop, TheaterProxy, Upstream, UreqUpstream};
use anime_core::member::theater_rows as rows;
use anime_core::player::{self, PlayRequest, Progress};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

/// What every theater command answers outside member mode (§7.1).
pub const NOT_MEMBER: &str = "theater-not-member";
/// What a theater command answers when the page's generation is not the
/// one now, or moved on while it ran (review H4).
pub const IDENTITY_CHANGED: &str = "theater-identity-changed";
/// mpv's preload limits for a theater play (decided D5, v2 §5.3.7).
pub const PRELOAD: [&str; 4] = ["--cache=yes", "--demuxer-max-bytes=64MiB", "--demuxer-readahead-secs=30", "--cache-secs=60"];
/// The notes a play ends with.
pub const IDENTITY_NOTE: &str = "會員身分換了，放映廳播放已停止";
pub const SIX_HOURS_NOTE: &str = "已連續播放 6 小時，請再按一次播放";
pub const RENEW_LAPSED_NOTE: &str = "連不上網站，這次播放的授權已過期，放映廳播放已停止";
/// Review H3: the last position waits for the Trakt write session.
pub const RESUME_PENDING_NOTE: &str = "正在送出到 Trakt：放映廳這次的續看位置先記在本機，送出結束後自動存上（關掉 app 也不會遺失）";
/// The signed link's life (§6.3).
const LINK_LIFE: Duration = Duration::from_secs(6 * 3600);
/// How long `end` may take when the app closes.
const END_WAIT_AT_EXIT: Duration = Duration::from_secs(3);
const ADMISSION_WAIT: Duration = Duration::from_secs(5);

/// Not in member mode (or not confirmed for this token): the command's answer.
#[derive(Debug)]
pub struct NotMember;
impl std::fmt::Display for NotMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "放映廳只給已確認身分的會員使用：到 會員 頁登入（{NOT_MEMBER}）")
    }
}
impl std::error::Error for NotMember {}

/// The identity changed since the page read it, or while the command ran:
/// nothing of the answer is used (review H4).
#[derive(Debug)]
pub struct IdentityChanged;
impl std::fmt::Display for IdentityChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "會員身分換了，放映廳的內容要重新讀取（{IDENTITY_CHANGED}）")
    }
}
impl std::error::Error for IdentityChanged {}

/// How often the worker of a play acts (tests shorten it).
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// `None`: the plan's `renewEverySeconds`
    pub renew: Option<Duration>,
    pub retry: Duration,
    pub resume: Duration,
    /// a grant's life when the server named no end of it (§6.3: 15 min);
    /// review M6: the server's `grantExpiresAt` is used whenever it is valid
    pub grant: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { renew: None, retry: Duration::from_secs(30), resume: Duration::from_secs(15), grant: Duration::from_secs(15 * 60) }
    }
}

// ── the theater's state: a leaf lock ───────────────────────────────────────────────────────────

#[derive(Default)]
struct Jobs {
    /// grows on every identity change (§7.5, D5)
    gen: u64,
    jobs: Vec<Arc<Job>>,
}

/// How long what the page was shown of an item is a press's basis (review
/// of 941c87ef, level 1): past it, a press asks the page to read it again.
const READING_LIFE: Duration = Duration::from_secs(60 * 60);
/// At most this many items are kept ([`Readings`]): a series' detail has up
/// to 100 seasons of 500 episodes, and lookups add theirs.
const READINGS_AT_MOST: usize = 60_000;

/// Review of 941c87ef, level 1: an item as this app read and parsed it and
/// handed it to the page — the only basis a press of 播放 goes on, so the
/// command alone cannot play what the page could not: an item `blocked`, of
/// a class this app does not know, a source it does not list, or a purchase
/// (holding, reminder) other than the one it named. In memory only.
#[derive(Debug, Clone, PartialEq)]
struct Reading {
    /// review of 9ef1222d, item 7: playable as the page's `blockState` says
    /// — not `blocked`, not locked, a source listed, its class one this app
    /// knows and not `moved` or `legacyActive`
    playable: bool,
    sources: Vec<String>,
    /// as the page sends it (`playArgs`): the lock's holder and time, with its number if any
    holding: Option<HoldingArgs>,
    /// the reminder it carried (holder, time, number)
    confirm: Option<Ack>,
}

impl Reading {
    fn of(item: &Item) -> Reading {
        let l = &item.lock;
        Reading {
            playable: !item.blocked && !l.locked && !item.sources.is_empty() && !matches!(l.class.as_str(), "unknown" | "moved" | "legacyActive"),
            sources: item.sources.iter().map(|s| s.id.clone()).collect(),
            holding: match (&l.holder_id, &l.unlocked_at) {
                (Some(h), Some(t)) => Some(HoldingArgs { holder_id: h.clone(), unlocked_at: t.clone(), purchase_no: l.purchase_no }),
                _ => None,
            },
            confirm: item.confirm.as_ref().map(|c| Ack { holder_id: c.holder_id.clone(), unlocked_at: c.unlocked_at.clone(), purchase_no: c.purchase_no }),
        }
    }
}

/// What is kept of one item (review of 9ef1222d, level 1): the newest of
/// this app's reads of it — by the order the reads were sent, not the order
/// their answers came — and what that read said. `reading` None: the site
/// answered 409 for the item; no read sent before that answer is a basis
/// again (`read` is the last read id issued then).
#[derive(Debug, Clone)]
struct Kept {
    read: u64,
    /// the order it was kept in (unique: the cap keeps exactly the newest)
    stamp: u64,
    at: Instant,
    reading: Option<Reading>,
}

/// The readings of one generation and member (another one empties them).
#[derive(Default)]
struct Readings {
    gen: u64,
    member_key: String,
    /// the last read id issued (ids grow by one per read, never reset)
    last_read: u64,
    /// the last stamp given ([`Kept::stamp`])
    last_stamp: u64,
    /// the newest read of anything [`Readings::trim`] took away: an item not
    /// kept is kept from no read up to it — its newer read, or the floor a
    /// 409 left, may be what went
    evicted: u64,
    items: std::collections::HashMap<String, Kept>,
    #[cfg(test)]
    life: Option<Duration>,
    #[cfg(test)]
    at_most: Option<usize>,
}

impl Readings {
    fn life(&self) -> Duration {
        #[cfg(test)]
        if let Some(l) = self.life {
            return l;
        }
        READING_LIFE
    }

    fn at_most(&self) -> usize {
        #[cfg(test)]
        if let Some(n) = self.at_most {
            return n;
        }
        READINGS_AT_MOST
    }

    fn stamp(&mut self) -> u64 {
        self.last_stamp += 1;
        self.last_stamp
    }

    /// Expired ones go; past [`Readings::at_most`] the oldest kept go, so
    /// that exactly that many stay (review of 9ef1222d, level 3 #1). What
    /// goes moves [`Readings::evicted`] on.
    fn trim(&mut self, now: Instant) {
        let life = self.life();
        let mut gone = self.evicted;
        self.items.retain(|_, x| {
            let keep = now.duration_since(x.at) <= life;
            if !keep {
                gone = gone.max(x.read);
            }
            keep
        });
        let at_most = self.at_most();
        if self.items.len() > at_most {
            let mut stamps: Vec<u64> = self.items.values().map(|x| x.stamp).collect();
            stamps.sort_unstable();
            let cut = stamps[stamps.len() - at_most];
            self.items.retain(|_, x| {
                let keep = x.stamp >= cut;
                if !keep {
                    gone = gone.max(x.read);
                }
                keep
            });
        }
        self.evicted = gone;
    }
}

#[derive(Default)]
pub struct TheaterState {
    jobs: Mutex<Jobs>,
    timing: Mutex<Timing>,
    upstream: OnceLock<Arc<dyn Upstream>>,
    /// a flusher of last positions runs ([`flush_pending_later`])
    flushing: AtomicBool,
    /// what the page was shown of each item, a press's basis ([`Readings`])
    readings: Mutex<Readings>,
    /// tests: controlled interleavings — a step waits twice at the barrier
    /// (it got there; the test did its part) before it goes on
    #[cfg(test)]
    pub holds: Holds,
}

/// Tests: where a step of the theater waits for the test (each taken once).
#[cfg(test)]
#[derive(Default)]
pub struct Holds {
    /// a play, registered, before it takes the video area and starts mpv
    pub before_switch: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// the stop of retired plays, before it does anything
    pub retired_stop: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// review 2 L1: the stop of retired plays, its `end` senders out, before the stops
    pub retired_stops: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// review 2 (table row 13): a renew's thread, made, before its send is approved
    pub renew_thread: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// review 2 (table row 9): 播放 pressed again, the play found to be this member's, before its window is raised
    pub after_mine: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// a play's danmaku request, before its generation is checked
    pub danmaku: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// review 2 H1: a play's mpv started, its spawn not returned yet
    pub in_spawn: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// review 2 H6: a play is waiting for the media admission
    pub at_admission: AtomicBool,
    /// review 2 H3: a periodic resume write, its sample taken, before the database
    pub resume_write: Mutex<Option<Arc<std::sync::Barrier>>>,
}

/// Tests: a theater play's spawn waits here once mpv runs (review 2 H1).
#[cfg(test)]
pub fn hold_in_spawn(st: &AppState) {
    hold(&st.theater.holds.in_spawn);
}

#[cfg(test)]
fn hold(at: &Mutex<Option<Arc<std::sync::Barrier>>>) {
    let b = at.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(b) = b {
        b.wait();
        b.wait();
    }
}

impl TheaterState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The generation now.
    pub fn gen(&self) -> u64 {
        self.lock().gen
    }

    /// Register a play taken at generation `gen`; false (not registered)
    /// once the generation moved on (§7.5).
    fn register(&self, job: &Arc<Job>, gen: u64) -> bool {
        let mut g = self.lock();
        if g.gen != gen {
            return false;
        }
        g.jobs.push(job.clone());
        true
    }

    fn unregister(&self, uid: &str) {
        self.lock().jobs.retain(|j| j.uid != uid);
    }

    /// §7.5 `retire_locked` step 1, under this leaf lock only: the
    /// generation moves on, every play is marked over and handed out.
    /// Nothing else is locked, written, asked or waited for here.
    fn retire(&self) -> Vec<Arc<Job>> {
        let mut g = self.lock();
        g.gen += 1;
        for j in &g.jobs {
            j.ended.store(true, Ordering::SeqCst);
        }
        std::mem::take(&mut g.jobs)
    }

    /// The plays registered now.
    pub fn jobs(&self) -> Vec<Arc<Job>> {
        self.lock().jobs.clone()
    }

    fn timing(&self) -> Timing {
        *self.timing.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn readings(&self) -> std::sync::MutexGuard<'_, Readings> {
        self.readings.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The readings to keep `snap`'s answer in: a late answer of a
    /// generation before keeps nothing (None); a newer generation or another
    /// member empties what was kept first.
    fn readings_of(&self, snap: &Snapshot) -> Option<std::sync::MutexGuard<'_, Readings>> {
        let mut r = self.readings();
        if snap.gen < r.gen {
            return None;
        }
        if r.gen != snap.gen || r.member_key != snap.member_key {
            r.gen = snap.gen;
            r.member_key = snap.member_key.clone();
            r.items.clear();
        }
        Some(r)
    }

    /// A new read's id, issued when it is sent (review of 9ef1222d, level 1):
    /// a read sent later has a larger one, whenever its answer comes.
    fn issue_read(&self) -> u64 {
        let mut r = self.readings();
        r.last_read += 1;
        r.last_read
    }

    /// The items read `read` of `snap` answered, as the page is shown them.
    /// An item is kept only when this read was sent after what is kept of it
    /// (a newer read, or the floor a 409 left) — an earlier read answered late
    /// changes nothing; nor, for an item not kept, does a read no later than
    /// the newest one trimmed away ([`Readings::evicted`]: what went may have
    /// been the item's newer read or its floor). Two copies of one item in one answer that differ:
    /// neither plays. A newer generation or another member: what was kept goes
    /// first. Then [`Readings::trim`].
    fn remember<'a>(&self, snap: &Snapshot, read: u64, items: impl Iterator<Item = &'a Item>) {
        let now = Instant::now();
        let Some(mut r) = self.readings_of(snap) else { return };
        for item in items {
            let mut reading = Reading::of(item);
            match r.items.get(&item.id) {
                Some(k) if k.read > read || (k.read == read && k.reading.is_none()) => continue,
                Some(k) if k.read == read => {
                    if k.reading.as_ref() == Some(&reading) {
                        continue;
                    }
                    reading.playable = false;
                }
                None if read <= r.evicted => continue,
                _ => {}
            }
            let stamp = r.stamp();
            r.items.insert(item.id.clone(), Kept { read, stamp, at: now, reading: Some(reading) });
        }
        r.trim(now);
    }

    /// What read `read` showed the page of `item_id` at `snap`'s
    /// generation, while it is the newest read kept of it and not expired.
    fn reading(&self, snap: &Snapshot, item_id: &str, read: u64) -> Option<Reading> {
        let r = self.readings();
        if r.gen != snap.gen || r.member_key != snap.member_key {
            return None;
        }
        r.items.get(item_id).filter(|x| x.read == read && x.at.elapsed() <= r.life()).and_then(|x| x.reading.clone())
    }

    /// The site said the item's purchase changed: what was shown of it is no
    /// basis any more, nor is any read of it sent before now.
    fn forget(&self, snap: &Snapshot, item_id: &str) {
        let mut r = self.readings();
        if r.gen == snap.gen && r.member_key == snap.member_key {
            let (read, stamp) = (r.last_read, r.stamp());
            r.items.insert(item_id.to_string(), Kept { read, stamp, at: Instant::now(), reading: None });
            r.trim(Instant::now());
        }
    }

    /// Tests: how long a reading is a basis.
    #[cfg(test)]
    pub fn set_reading_life(&self, life: Duration) {
        self.readings().life = Some(life);
    }

    /// Tests: how many items are kept at most.
    #[cfg(test)]
    pub fn set_readings_at_most(&self, n: usize) {
        self.readings().at_most = Some(n);
    }

    /// Tests: how many items are kept now (409 floors included).
    #[cfg(test)]
    pub fn readings_kept(&self) -> usize {
        self.readings().items.len()
    }

    #[cfg(test)]
    pub fn set_timing(&self, t: Timing) {
        *self.timing.lock().unwrap_or_else(|p| p.into_inner()) = t;
    }

    fn upstream(&self) -> Arc<dyn Upstream> {
        self.upstream.get_or_init(|| Arc::new(UreqUpstream::default())).clone()
    }

    /// Tests: the edge is a stand-in (nothing leaves the machine).
    #[cfg(test)]
    pub fn set_upstream(&self, u: Arc<dyn Upstream>) {
        let _ = self.upstream.set(u);
    }
}

// ── the identity changes (§7.5, D5) ───────────────────────────────────────────────────────────

/// How long the stop of a retired play waits for mpv to quit by itself
/// before its processes are ended, and then for its own end to send `end`.
const RETIRE_WAIT: Duration = Duration::from_secs(3);

/// The identity changes (登出, a token saved or removed, another site,
/// `/me` confirming someone else). **The caller holds `credentials`**, in
/// the same hold as the change itself, so no snapshot can fall between the
/// two. Under `TheaterState` only: the generation moves on and the plays
/// are taken out; everything else — the proxies, mpv, `end` with each
/// play's own snapshot — happens on another thread, which never takes
/// `credentials`. Returns at once.
pub fn retire_locked(st: &AppState) {
    // review 2 L1: the deadline is the retirement's own, taken here
    let deadline = Instant::now() + RETIRE_WAIT;
    let jobs = st.theater.retire();
    // the page drops everything of the identity before (review H4): the
    // generation only, nothing secret
    st.emit("theater-identity", st.theater.gen());
    if jobs.is_empty() {
        return;
    }
    let s = st.clone();
    std::thread::spawn(move || stop_retired(&s, &jobs, deadline));
}

/// The plays of the old identity stop: the note, the proxy closed, mpv
/// asked to quit and — even with a buffer to play from — closed by the
/// existing stop (its processes ended if it does not quit); `end` with the
/// old snapshot (by the play's own end, or here if that does not come).
fn stop_retired(st: &AppState, jobs: &[Arc<Job>], deadline: Instant) {
    #[cfg(test)]
    hold(&st.theater.holds.retired_stop);
    // review L1: one deadline from the retirement itself (review 2 L1: taken
    // in `retire_locked`, not once this thread runs), and `end` on its own
    // thread: a slow player never holds a grant (its quota) longer. Every
    // sender is out before any stop, which may wait (mpv's pipe).
    for j in jobs {
        let j = j.clone();
        std::thread::spawn(move || {
            while !j.end_sent.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            j.send_end();
        });
    }
    #[cfg(test)]
    hold(&st.theater.holds.retired_stops);
    for j in jobs {
        j.stop(IDENTITY_NOTE);
        j.wake();
    }
    let actives: Vec<Arc<Active>> = st.plays.all().into_iter().filter(|a| a.theater.as_ref().is_some_and(|t| jobs.iter().any(|j| j.uid == t.uid))).collect();
    for a in &actives {
        a.close_player(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(200)));
    }
}

// ── one gate for every side effect (review 2) ─────────────────────────────────────────────────

/// Review 2: approve one side effect of a snapshot taken at generation
/// `gen`. In a hold of `credentials` — the lock every identity change is made
/// under, so the generation cannot move during it — the generation is
/// checked and, still the one now, `f` runs in that same hold. Another one:
/// [`IdentityChanged`], `f` does not run. `f` waits for nothing (no network,
/// no mpv, no admission, no SQLite): it publishes, or it only says yes and
/// the caller hands its one request to the network right after.
pub(crate) fn approve<T>(st: &AppState, gen: u64, f: impl FnOnce() -> T) -> Result<T> {
    let _g = st.credentials();
    if st.theater.gen() != gen {
        return Err(IdentityChanged.into());
    }
    Ok(f())
}

/// Review 3 M5: a danmaku control (offset, on/off) pressed for play `id`,
/// approved once the media admission is held. A 放映廳 play only at the
/// generation `gen` the page pressed it at, which must be the one now and
/// the play's own, the play still current. Any other play: nothing to
/// approve here (the caller checks that `id` still plays).
pub fn approve_control(st: &AppState, id: u64, gen: Option<u64>) -> Result<()> {
    let Some(job) = st.plays.all().into_iter().find(|a| a.id == id).and_then(|a| a.theater.clone()) else { return Ok(()) };
    let gen = gen.ok_or(IdentityChanged)?;
    if approve(st, gen, || job.gen() == gen && job.current(&st.theater))? {
        Ok(())
    } else {
        Err(IdentityChanged.into())
    }
}

/// [`approve`] for a play's own step: its generation, and the play not over.
fn approve_play<T>(st: &AppState, job: &Job, f: impl FnOnce() -> T) -> Result<T> {
    let _g = st.credentials();
    if !job.current(&st.theater) {
        return Err(IdentityChanged.into());
    }
    Ok(f())
}

// ── the snapshot ───────────────────────────────────────────────────────────────────────────────

/// One request's view of the member (§7.5): the client over the token kept
/// when it was taken, whose rows the play's are, and the generation then.
pub struct Snapshot {
    pub client: TheaterClient,
    pub member_key: String,
    pub gen: u64,
}

/// The snapshot now: under the credentials lock, the confirmed member and
/// a client over the site's token, and — briefly under it — the theater's
/// generation. Not a confirmed member: [`NotMember`], nothing asked.
pub fn snapshot(st: &AppState, db: &Db) -> Result<Snapshot> {
    let _g = st.credentials();
    snapshot_locked(st, db)
}

/// [`snapshot`] for a caller holding the credentials lock.
pub fn snapshot_locked(st: &AppState, db: &Db) -> Result<Snapshot> {
    let id = member_cmds::confirmed_member_locked(st, db)?.ok_or(NotMember)?;
    let (base, origin) = member_cmds::site_of(db)?;
    let client = TheaterClient::new(st.http.clone(), st.secrets.as_ref(), &base, &id.member_id, Some(&id.token_set)).map_err(|_| NotMember)?;
    let gen = st.theater.gen();
    Ok(Snapshot { client, member_key: core_theater::member_key(&origin, &id.member_id), gen })
}

/// The answer the web view gets for an error: the fixed code in the text.
fn err(e: anyhow::Error) -> String {
    if e.chain().any(|c| c.downcast_ref::<NotMember>().is_some()) {
        return NotMember.to_string();
    }
    if e.chain().any(|c| c.downcast_ref::<IdentityChanged>().is_some()) {
        return IdentityChanged.to_string();
    }
    if let Some(t) = theater_error_of(&e) {
        return t.to_string();
    }
    format!("{e:#}")
}

type R<T> = Result<T, String>;

/// The snapshot for a command the page sent at generation `gen` (review
/// H4): not a member — [`NotMember`]; another generation now —
/// [`IdentityChanged`], before anything is asked.
fn snapshot_at(st: &AppState, db: &Db, gen: u64) -> Result<Snapshot> {
    let snap = snapshot(st, db)?;
    if snap.gen != gen {
        return Err(IdentityChanged.into());
    }
    Ok(snap)
}

/// The generation moved on while the command ran: its answer is dropped.
fn still_at(st: &AppState, snap: &Snapshot) -> Result<()> {
    if st.theater.gen() != snap.gen {
        return Err(IdentityChanged.into());
    }
    Ok(())
}

/// One command of the page at generation `gen`: checked when it is sent
/// and again when its answer is back (review H4).
fn with_snapshot<T>(st: &AppState, gen: u64, f: impl FnOnce(&Db, &Snapshot) -> Result<T>) -> R<T> {
    let db = st.db().map_err(|e| format!("{e:#}"))?;
    let snap = snapshot_at(st, &db, gen).map_err(err)?;
    let out = f(&db, &snap);
    still_at(st, &snap).map_err(err)?;
    out.map_err(err)
}

/// What the page knows of the identity (review H4): the generation now and
/// whether it is a confirmed member's — nothing secret, no member id.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TheaterIdentity {
    pub gen: u64,
    pub member: bool,
}

#[tauri::command(async)]
pub fn theater_identity(state: tauri::State<AppState>) -> R<TheaterIdentity> {
    identity_of(&state)
}
/// [`theater_identity`]: read under the credentials lock, so the two go together.
pub fn identity_of(st: &AppState) -> R<TheaterIdentity> {
    let db = st.db().map_err(|e| format!("{e:#}"))?;
    let _g = st.credentials();
    let member = snapshot_locked(st, &db).is_ok();
    Ok(TheaterIdentity { gen: st.theater.gen(), member })
}

// ── the read commands ─────────────────────────────────────────────────────────────────────────

#[tauri::command(async)]
pub fn theater_status(state: tauri::State<AppState>, gen: u64) -> R<Status> {
    status_of(&state, gen)
}
pub fn status_of(st: &AppState, gen: u64) -> R<Status> {
    with_snapshot(st, gen, |_, s| s.client.status())
}

#[tauri::command(async)]
pub fn theater_lookup(state: tauri::State<AppState>, gen: u64, tmdb_id: u64, season: Option<u32>, episode: Option<u32>) -> R<Vec<Item>> {
    lookup_of(&state, gen, tmdb_id, season, episode)
}
pub fn lookup_of(st: &AppState, gen: u64, tmdb_id: u64, season: Option<u32>, episode: Option<u32>) -> R<Vec<Item>> {
    with_snapshot(st, gen, |_, s| {
        // review of 9ef1222d, level 1: the read's id, issued as it is sent
        let read = st.theater.issue_read();
        let mut items = match (season, episode) {
            (Some(se), Some(ep)) => s.client.lookup_show(tmdb_id, se, ep),
            _ => s.client.lookup_movie(tmdb_id),
        }?;
        for i in &mut items {
            i.read_id = read;
        }
        // review of 941c87ef, level 1: what the page is shown is a press's basis
        st.theater.remember(s, read, items.iter());
        Ok(items)
    })
}

#[tauri::command(async)]
pub fn theater_search(state: tauri::State<AppState>, gen: u64, q: String) -> R<Vec<SearchHit>> {
    search_of(&state, gen, &q)
}
pub fn search_of(st: &AppState, gen: u64, q: &str) -> R<Vec<SearchHit>> {
    with_snapshot(st, gen, |_, s| s.client.search(q))
}

#[tauri::command(async)]
pub fn theater_item(state: tauri::State<AppState>, gen: u64, id: String) -> R<Detail> {
    item_of(&state, gen, &id)
}
pub fn item_of(st: &AppState, gen: u64, id: &str) -> R<Detail> {
    with_snapshot(st, gen, |_, s| {
        // review of 9ef1222d, level 1: the read's id, issued as it is sent
        let read = st.theater.issue_read();
        let mut detail = s.client.item(id)?;
        match &mut detail {
            Detail::Item { item } => item.read_id = read,
            Detail::Series { seasons, .. } => seasons.iter_mut().flat_map(|x| x.episodes.iter_mut()).for_each(|i| i.read_id = read),
        }
        // review of 941c87ef, level 1: what the page is shown is a press's basis
        match &detail {
            Detail::Item { item } => st.theater.remember(s, read, std::iter::once(item)),
            Detail::Series { seasons, .. } => st.theater.remember(s, read, seasons.iter().flat_map(|x| x.episodes.iter())),
        }
        Ok(detail)
    })
}

// ── the work ↔ 放映廳 mapping (§7.2, D6) ──────────────────────────────────────────────────────

/// A work's mapping, the member's own (`theater_links`, `theater_episode_links`).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mapping {
    /// the 放映廳 series or movie the work is mapped to
    pub item_id: Option<String>,
    /// manual or tmdb
    pub how: Option<String>,
    /// app episode → 放映廳 item, picked by hand (before the rule)
    pub episodes: Vec<EpisodeLink>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeLink {
    pub episode: u32,
    pub item_id: String,
}

/// A 放映廳 id: 32 hex characters (lower-cased), or the command refuses.
fn item_id_of(id: &str) -> Result<String> {
    let id = id.trim().to_ascii_lowercase();
    anyhow::ensure!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()), "放映廳的項目編號不正確");
    Ok(id)
}

fn mapping_with(db: &Db, member_key: &str, work_id: i64) -> Result<Mapping> {
    let link = rows::link_of(db, member_key, work_id)?;
    Ok(Mapping {
        item_id: link.as_ref().map(|l| l.item_id.clone()),
        how: link.map(|l| l.how),
        episodes: rows::episode_links(db, member_key, work_id)?.into_iter().map(|(episode, item_id)| EpisodeLink { episode, item_id }).collect(),
    })
}

#[tauri::command(async)]
pub fn theater_mapping(state: tauri::State<AppState>, gen: u64, work_id: i64) -> R<Mapping> {
    mapping_of(&state, gen, work_id)
}
/// The work's mapping for the member now (no network).
pub fn mapping_of(st: &AppState, gen: u64, work_id: i64) -> R<Mapping> {
    with_snapshot(st, gen, |db, snap| mapping_with(db, &snap.member_key, work_id))
}

#[tauri::command(async)]
pub fn theater_set_link(state: tauri::State<AppState>, gen: u64, work_id: i64, item_id: Option<String>) -> R<Mapping> {
    set_link_of(&state, gen, work_id, item_id.as_deref())
}
/// 選這部 / 更改對照 (manual): the work → a series or movie; `None` drops it.
/// The member's own rows, by the snapshot's member (review H4: never the
/// member of a generation the page did not show).
pub fn set_link_of(st: &AppState, gen: u64, work_id: i64, item_id: Option<&str>) -> R<Mapping> {
    let id = item_id.map(item_id_of).transpose().map_err(err)?;
    with_snapshot(st, gen, |db, snap| {
        rows::set_link(db, &snap.member_key, work_id, id.as_deref().map(|i| (i, "manual")))?;
        mapping_with(db, &snap.member_key, work_id)
    })
}

#[tauri::command(async)]
pub fn theater_set_episode(state: tauri::State<AppState>, gen: u64, work_id: i64, episode: u32, item_id: Option<String>) -> R<Mapping> {
    set_episode_of(&state, gen, work_id, episode, item_id.as_deref())
}
/// 從集數清單挑: one app episode → a 放映廳 item; `None` goes back to the rule.
pub fn set_episode_of(st: &AppState, gen: u64, work_id: i64, episode: u32, item_id: Option<&str>) -> R<Mapping> {
    let id = item_id.map(item_id_of).transpose().map_err(err)?;
    with_snapshot(st, gen, |db, snap| {
        rows::set_episode_link(db, &snap.member_key, work_id, episode, id.as_deref())?;
        mapping_with(db, &snap.member_key, work_id)
    })
}

/// 到網站解鎖 / 到網站處理: the 放映廳 page of a series or a movie on the
/// website saved now, in the system browser (§7.2: the app never unlocks,
/// pays or abandons).
#[tauri::command(async)]
pub fn theater_open_site(app: tauri::AppHandle, state: tauri::State<AppState>, gen: u64, kind: String, id: Option<String>) -> R<bool> {
    use tauri_plugin_opener::OpenerExt;
    let url = site_url_of(&state, gen, &kind, id.as_deref())?;
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("打不開瀏覽器：{e}"))?;
    Ok(true)
}
/// [`theater_open_site`]'s address (members only): on the site of the
/// snapshot itself (review deviation 12: never a site saved after it, so
/// an item of one site is never opened on another).
pub fn site_url_of(st: &AppState, gen: u64, kind: &str, id: Option<&str>) -> R<String> {
    let id = id.map(item_id_of).transpose().map_err(err)?;
    with_snapshot(st, gen, |_, snap| Ok(core_theater::site_page(snap.client.site_base(), kind, id.as_deref())))
}

// ── one play ───────────────────────────────────────────────────────────────────────────────────

/// `played` (§3.2): `seq` grows by one per new report, a retry repeats the
/// one not yet taken.
#[derive(Debug, Default)]
pub struct Counter {
    seq: u64,
    pending: Option<Played>,
}

impl Counter {
    /// The report to send now: the one not yet taken, or a new one.
    pub fn next(&mut self, total: f64) -> Played {
        if let Some(p) = self.pending {
            return p;
        }
        self.seq += 1;
        let p = Played { seq: self.seq, total };
        self.pending = Some(p);
        p
    }
    /// The server took the pending report.
    pub fn taken(&mut self) {
        self.pending = None;
    }
    /// The last report (`end`): after every one sent.
    pub fn last(&mut self, total: f64) -> Played {
        self.pending = None;
        self.seq += 1;
        Played { seq: self.seq, total }
    }
}

/// What mpv reported last.
#[derive(Debug, Default, Clone, Copy)]
struct Pos {
    position: Option<f64>,
    duration: Option<f64>,
    watched: f64,
    /// written to the resume row since it changed
    saved: bool,
}

/// One theater play.
pub struct Job {
    pub uid: String,
    snap: Snapshot,
    plan: Plan,
    pub item_id: String,
    pub source_id: String,
    /// the play's title, work and episode as the page sent them (its
    /// danmaku are matched with these: review 2 H2)
    title: String,
    work_id: Option<i64>,
    episode: Option<u32>,
    key: u64,
    started: Instant,
    /// the play is over: the worker stops, nothing more is written
    ended: AtomicBool,
    end_sent: AtomicBool,
    note: Mutex<Option<String>>,
    pipe: Mutex<Option<String>>,
    proxy: Mutex<Option<TheaterProxy>>,
    pos: Mutex<Pos>,
    /// review 2 H3: one resume write at a time, sample and database together;
    /// true once the end's write was made — nothing is written after it
    writing: Mutex<bool>,
    played: Mutex<Counter>,
    wake: (Mutex<bool>, Condvar),
    /// renewals sent (tests)
    renewals: AtomicU64,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job").field("uid", &self.uid).field("plan", &self.plan).finish_non_exhaustive()
    }
}

/// [`Key::Theater`] of an item and source (one play of each at a time).
fn key_of(item_id: &str, source_id: &str) -> u64 {
    // FNV-1a: a stable number, nothing secret
    let mut h: u64 = 0xcbf29ce484222325;
    for b in item_id.bytes().chain(*b"/").chain(source_id.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl Job {
    pub fn key(&self) -> Key {
        Key::Theater(self.key)
    }

    #[cfg(test)]
    pub fn plan_id(&self) -> &str {
        &self.plan.plan_id
    }

    pub fn note(&self) -> Option<String> {
        self.note.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    #[cfg(test)]
    pub fn renewals(&self) -> u64 {
        self.renewals.load(Ordering::SeqCst)
    }

    /// Tests: the play is over (its end began).
    #[cfg(test)]
    pub fn is_over(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// Tests: identify the live stand-in before spawn returns its pipe.
    #[cfg(test)]
    pub fn proxy_url(&self) -> String {
        self.proxy.lock().unwrap().as_ref().unwrap().url()
    }

    /// Tests: the pipe of its mpv, once one was started.
    #[cfg(test)]
    pub fn pipe_now(&self) -> Option<String> {
        self.pipe.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The snapshot is still the current one (§7.5): the theater's
    /// generation has not moved and the play is not over.
    fn current(&self, theater: &TheaterState) -> bool {
        !self.ended.load(Ordering::SeqCst) && theater.gen() == self.snap.gen
    }

    /// What mpv reports (the IPC thread: memory only, never the disk).
    pub fn sample(&self, p: &Progress) {
        let mut g = self.pos.lock().unwrap_or_else(|e| e.into_inner());
        let position = p.position.or(g.position);
        let duration = p.duration.or(g.duration);
        if position != g.position || duration != g.duration {
            g.saved = false;
        }
        g.position = position;
        g.duration = duration;
        g.watched = g.watched.max(p.watched_sec);
    }

    fn watched(&self) -> f64 {
        self.pos.lock().unwrap_or_else(|e| e.into_inner()).watched
    }

    /// Stop the play with `note` (the first note wins): mpv is asked to
    /// quit, the thread following it ends the play like any other.
    pub fn stop(&self, note: &str) {
        {
            let mut n = self.note.lock().unwrap_or_else(|p| p.into_inner());
            if n.is_none() {
                *n = Some(note.to_string());
            }
        }
        let pipe = self.pipe.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(pipe) = pipe {
            let _ = player::ipc_command(&pipe, serde_json::json!(["quit"]), Duration::from_millis(500));
        }
        if let Some(p) = self.proxy.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            p.close();
        }
    }

    /// The link is past its 6 hours (§7.3.8): by the plan's own end, or by the clock.
    fn link_expired(&self) -> bool {
        let by_plan = chrono::DateTime::parse_from_rfc3339(&self.plan.link_expires_at).is_ok_and(|t| t <= chrono::Utc::now());
        by_plan || self.started.elapsed() + Duration::from_secs(120) >= LINK_LIFE
    }

    /// `end` once, with the last `played` (best effort; errors dropped).
    fn send_end(&self) {
        if self.end_sent.swap(true, Ordering::SeqCst) {
            return;
        }
        let played = self.played.lock().unwrap_or_else(|p| p.into_inner()).last(self.watched());
        let _ = self.snap.client.end(&self.plan.plan_id, Some(played));
    }

    /// The generation of the identity this play was started as (review 3 A1: its end names it).
    pub fn gen(&self) -> u64 {
        self.snap.gen
    }

    fn wake(&self) {
        *self.wake.0.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.wake.1.notify_all();
    }

    /// Wait up to `d`, or until woken; true once the play is over.
    fn sleep(&self, d: Duration) -> bool {
        let g = self.wake.0.lock().unwrap_or_else(|p| p.into_inner());
        let (mut g, _) = self.wake.1.wait_timeout_while(g, d, |woken| !*woken).unwrap_or_else(|p| p.into_inner());
        *g = false;
        self.ended.load(Ordering::SeqCst)
    }

    /// The resume position, under this play's ownership of the row only
    /// (§7.3.10): one short immediate transaction. Written, or the row is
    /// another play's now (a later play took it): done. A Trakt write
    /// session holds the database: the error, and the position stays to
    /// write (the next write tries again; the end keeps it, review H3).
    ///
    /// Review 2 H3: the writes of one play are one after the other — the
    /// sample is taken and written under one lock — and `last` (the end's)
    /// is the last: a periodic write that took its sample earlier lands
    /// before it, none lands after it. Never by the seconds (the owner may
    /// seek back).
    fn write_resume(&self, st: &AppState, last: bool) -> Result<()> {
        let mut over = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        if *over {
            return Ok(());
        }
        if last {
            *over = true;
        }
        let p = *self.pos.lock().unwrap_or_else(|e| e.into_inner());
        if p.saved || p.position.is_none() {
            return Ok(());
        }
        #[cfg(test)]
        if !last {
            hold(&st.theater.holds.resume_write);
        }
        st.db().and_then(|db| rows::write_resume(&db, &self.snap.member_key, &self.item_id, &self.source_id, &self.uid, p.position, p.duration))?;
        let mut g = self.pos.lock().unwrap_or_else(|e| e.into_inner());
        if g.position == p.position && g.duration == p.duration {
            g.saved = true;
        }
        Ok(())
    }

    /// Review H3: the end could not write the last position — it is kept
    /// where a Trakt write session does not reach (`cache`, on disk) and
    /// written by this play's own id once it can be ([`flush_pending_later`],
    /// and at the next start). The note says so; nothing is unguarded.
    fn keep_last(&self, st: &AppState, exiting: bool) -> String {
        let p = *self.pos.lock().unwrap_or_else(|e| e.into_inner());
        match st.db().and_then(|db| rows::keep_pending(&db, &self.snap.member_key, &self.item_id, &self.source_id, &self.uid, p.position, p.duration)) {
            Ok(()) => {
                if !exiting {
                    flush_pending_later(st);
                }
                RESUME_PENDING_NOTE.to_string()
            }
            Err(e) => format!("放映廳這次的續看位置沒有存到：{e:#}"),
        }
    }
}

/// Review H3: the last positions kept while Trakt was written to are
/// written once no write session runs — one flusher at a time, checking
/// every second, until none is left (at most two hours; what is left then
/// waits for the next start, which calls this too).
pub fn flush_pending_later(st: &AppState) {
    if st.theater.flushing.swap(true, Ordering::SeqCst) {
        return;
    }
    let s = st.clone();
    std::thread::spawn(move || {
        let mut clean = false;
        // review 2 M⑥: one batch a try, going round the entries
        let mut after = String::new();
        for _ in 0..7200 {
            let left = s.db().and_then(|db| {
                if gate::sending(&db)? {
                    return Ok(1);
                }
                let (left, next) = rows::apply_pending_after(&db, &after)?;
                after = next;
                Ok(left)
            });
            if matches!(left, Ok(0)) {
                clean = true;
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if !clean {
            // review 2 M⑥: what is left is said (how many, since when), never dropped
            if let Ok(stats) = s.db().and_then(|db| rows::pending_stats(&db)) {
                eprintln!("{stats}");
            }
        }
        s.theater.flushing.store(false, Ordering::SeqCst);
        // one kept after the last look: this flusher was still marked running
        if clean && s.db().and_then(|db| rows::pending_count(&db)).unwrap_or(0) > 0 {
            flush_pending_later(&s);
        }
    });
}

/// What 播放 asks for.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayArgs {
    /// the generation the page showed the item at (review H4)
    pub gen: u64,
    pub item_id: String,
    pub media_source_id: String,
    /// the purchase the owner confirmed in the reminder (§7.4): all three
    /// fields, the number required (issue #52)
    pub ack: Option<AckArgs>,
    /// review 2 M1: the purchase the item is held by now (its holding),
    /// whether or not a reminder is needed — what the operation is about.
    /// Issue #52: from the item's `lock`, so its number may be absent
    #[serde(default)]
    pub holding: Option<HoldingArgs>,
    /// review of 9ef1222d, level 1: the app's read the page showed the item
    /// from (`Item::read_id`); none: refused
    #[serde(default)]
    pub read_id: Option<u64>,
    pub title: String,
    pub work_id: Option<i64>,
    pub episode: Option<u32>,
}

/// The purchase the owner confirmed (issue #52, design v3 2.3 point 2).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AckArgs {
    pub holder_id: String,
    pub unlocked_at: String,
    pub purchase_no: u32,
}

/// The purchase the item is held by (its `lock`): the number may be absent.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingArgs {
    pub holder_id: String,
    pub unlocked_at: String,
    #[serde(default)]
    pub purchase_no: Option<u32>,
}

/// A purchase number the site takes (1..=2³¹−1).
fn purchase_no_ok(n: u32) -> bool {
    (1..=core_theater::PURCHASE_NO_MAX).contains(&n)
}

/// Issue #52 (design v3 2.3 point 2): the ack and the holding of one press,
/// checked before anything is kept or sent. An ack's number is in range, and
/// the holding — the purchase the operation's key names — is the very
/// purchase the ack confirms (all three fields). Review of 941c87ef, level 2
/// #1: an ack needs a holding of its own, given apart from it (from the
/// item's lock); none given, it is refused (the ack never stands in for it).
/// A holding's number, when there is one, is in range; neither names an
/// empty holder or time. Anything else: [`TheaterError::BadRequest`],
/// nothing kept, nothing sent.
fn purchase_of_press(args: &PlayArgs) -> Result<(Option<Ack>, Option<HoldingArgs>)> {
    let bad = || anyhow::Error::from(core_theater::TheaterError::BadRequest);
    let ack = match &args.ack {
        Some(a) if !purchase_no_ok(a.purchase_no) || a.holder_id.is_empty() || a.unlocked_at.is_empty() => return Err(bad()),
        Some(a) => Some(Ack { holder_id: a.holder_id.clone(), unlocked_at: a.unlocked_at.clone(), purchase_no: a.purchase_no }),
        None => None,
    };
    let holding = match (&args.holding, &ack) {
        (Some(h), _) if h.purchase_no.is_some_and(|n| !purchase_no_ok(n)) || h.holder_id.is_empty() || h.unlocked_at.is_empty() => return Err(bad()),
        (Some(h), Some(a)) if !same_purchase(h, a) => return Err(bad()),
        (None, Some(_)) => return Err(bad()),
        (h, _) => h.clone(),
    };
    Ok((ack, holding))
}

/// Review of 941c87ef, level 1: a press goes on only as the page was shown
/// the item — this app's own reading of it at this generation ([`Reading`]),
/// not expired, playable (as the page's `blockState`), the source one it
/// lists, the holding exactly the one it named. Review of 9ef1222d: the
/// press names the read it came from (`read_id`), and that read must be the
/// newest kept of the item (level 1); the press confirmed exactly when that
/// read carried a reminder, and then exactly that reminder (level 2 #1: with
/// none and no ack, a kept operation's own confirmation may still be used
/// next, in [`operation_for`]). Nothing is taken from the reading in place
/// of what the press says (no ack is put in, no number changed). No read id:
/// [`TheaterError::BadRequest`]. Otherwise [`TheaterError::PlanChanged`]: the
/// page reads the item again and the member presses again — nothing is
/// kept, sent or started.
fn press_as_read(st: &AppState, snap: &Snapshot, item_id: &str, source_id: &str, read: Option<u64>, holding: Option<&HoldingArgs>, ack: Option<&Ack>) -> Result<()> {
    let read = read.filter(|r| *r > 0).ok_or(core_theater::TheaterError::BadRequest)?;
    let ok = st.theater.reading(snap, item_id, read).is_some_and(|r| {
        let confirmed = match (ack, &r.confirm) {
            (Some(a), Some(c)) => a == c,
            (None, None) => true,
            _ => false,
        };
        r.playable && r.sources.iter().any(|s| s == source_id) && r.holding.as_ref() == holding && confirmed
    });
    if ok {
        Ok(())
    } else {
        Err(core_theater::TheaterError::PlanChanged.into())
    }
}

/// Tests: the page was shown exactly the item a press names (its source,
/// holding and reminder), playable — as a read of it would have kept.
/// Answers the read's id, for the press to carry.
#[cfg(test)]
pub fn shown_as_pressed_for_test(st: &AppState, args: &PlayArgs) -> u64 {
    let read = st.theater.issue_read();
    let Ok(db) = st.db() else { return read };
    let Ok(snap) = snapshot(st, &db) else { return read };
    let Some(mut r) = st.theater.readings_of(&snap) else { return read };
    let reading = Reading {
        playable: true,
        sources: vec![args.media_source_id.trim().to_ascii_lowercase()],
        holding: args.holding.clone(),
        confirm: args.ack.as_ref().map(|a| Ack { holder_id: a.holder_id.clone(), unlocked_at: a.unlocked_at.clone(), purchase_no: a.purchase_no }),
    };
    let stamp = r.stamp();
    r.items.insert(args.item_id.trim().to_ascii_lowercase(), Kept { read, stamp, at: Instant::now(), reading: Some(reading) });
    read
}

/// The holding is the purchase the ack names: all three fields, the number present.
fn same_purchase(h: &HoldingArgs, a: &Ack) -> bool {
    h.holder_id == a.holder_id && h.unlocked_at == a.unlocked_at && h.purchase_no == Some(a.purchase_no)
}

/// What 播放 answers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TheaterStarted {
    pub play_id: u64,
    pub resume_from: Option<f64>,
    pub charged: bool,
    /// it already played: nothing new started
    pub already: bool,
    /// `already`, and its window actually came to the front (review L2)
    pub raised: bool,
}

#[tauri::command(async)]
pub fn theater_play(state: tauri::State<AppState>, args: PlayArgs) -> R<TheaterStarted> {
    play(&state, &args).map_err(err)
}

/// 線上看 (§7.3, §7.4).
pub fn play(st: &AppState, args: &PlayArgs) -> Result<TheaterStarted> {
    let db = st.db()?;
    // not a member: nothing else, no network (§7.1); the page's generation
    // is not the one now: nothing else either (review H4)
    let snap = snapshot_at(st, &db, args.gen)?;
    let item_id = args.item_id.trim().to_ascii_lowercase();
    let source_id = args.media_source_id.trim().to_ascii_lowercase();
    let key = Key::Theater(key_of(&item_id, &source_id));
    // one play of it at a time (fix 5): pressed again, its window comes to the front
    let _starting = match st.plays.start(key) {
        Ok(s) => s,
        Err(Taken::Playing(a)) => {
            // review H1: only a play of this very member and generation, still
            // current, comes to the front; one of the identity before is
            // still ending (its stop is on its way): nothing of it is shown
            // review 2: the page is told to show it (show-now-playing) in the
            // same gate; only the window is brought up after it (nothing of
            // the play is shown that is not on the screen already)
            let mine = approve(st, snap.gen, || {
                let mine = a.theater.as_ref().is_some_and(|j| j.snap.gen == snap.gen && j.snap.member_key == snap.member_key && j.current(&st.theater));
                if mine && st.embed.attached() {
                    st.emit("show-now-playing", a.id);
                }
                mine
            })?;
            if !mine {
                return Err(anyhow!(crate::media_cmds::STILL_ENDING));
            }
            #[cfg(test)]
            hold(&st.theater.holds.after_mine);
            let raised = a.raise_window(st);
            return Ok(TheaterStarted { play_id: a.id, resume_from: None, charged: false, already: true, raised });
        }
        Err(Taken::Busy) => return Err(anyhow!(crate::media_cmds::STILL_ENDING)),
        Err(Taken::Updating) => return Err(anyhow!(crate::updates::INSTALLING)),
    };
    // no play starts while Trakt is written to (§7.3.11)
    #[cfg(test)]
    st.theater.holds.at_admission.store(true, Ordering::SeqCst);
    let _adm = gate::admit_media(&db, ADMISSION_WAIT)?;
    let mpv = player::find_mpv(db.setting(S_MPV)?.as_deref()).context("找不到 mpv.exe：請到設定頁指定 mpv 的位置（或把 mpv 加到 PATH）")?;
    let (ack, holding) = purchase_of_press(args)?;
    // review of 941c87ef, level 1: only as the page was shown it (blocked: never)
    press_as_read(st, &snap, &item_id, &source_id, args.read_id, holding.as_ref(), ack.as_ref())?;
    // review M2: the operation's id is kept until its answer came (a lost
    // answer: the next press, or the next start, asks with the same id)
    let op = operation_for(&db, &snap, &item_id, &source_id, holding.as_ref(), ack)?;
    // review 2 H6: everything that waits is behind (the admission above all):
    // the send is approved now, against every identity change. Refused — the
    // identity changed while this waited — nothing goes out, and an id made
    // for this press goes too (one kept from a lost answer stays)
    if let Err(e) = approve(st, snap.gen, || ()) {
        if op.fresh {
            settle_request(&db, &op);
        }
        return Err(e);
    }
    // the network, under no lock
    let plan = match snap.client.plan(&op.request_id, &item_id, &source_id, op.ack.as_ref()) {
        Ok(p) => {
            settle_request(&db, &op);
            p
        }
        Err(e) => {
            // answered (refused): the operation is over; the network, a busy
            // server or planPending: it may have been done — the id stays
            if operation_over(&e) {
                settle_request(&db, &op);
            }
            // review of 941c87ef, level 1: the purchase changed — what the page was shown is no basis now
            if matches!(theater_error_of(&e), Some(core_theater::TheaterError::ConfirmRequired(_) | core_theater::TheaterError::PlanChanged)) {
                st.theater.forget(&snap, &item_id);
            }
            return Err(e);
        }
    };
    let job = Arc::new(Job {
        uid: core_theater::new_request_id(),
        snap,
        plan,
        item_id: item_id.clone(),
        source_id: source_id.clone(),
        title: args.title.clone(),
        work_id: args.work_id,
        episode: args.episode,
        key: key_of(&item_id, &source_id),
        started: Instant::now(),
        ended: AtomicBool::new(false),
        end_sent: AtomicBool::new(false),
        note: Mutex::new(None),
        pipe: Mutex::new(None),
        proxy: Mutex::new(None),
        pos: Mutex::new(Pos::default()),
        writing: Mutex::new(false),
        played: Mutex::new(Counter::default()),
        wake: (Mutex::new(false), Condvar::new()),
        renewals: AtomicU64::new(0),
    });
    // the identity changed since the snapshot: not registered; its plan still ends (§7.3.9, review L3)
    if !st.theater.register(&job, job.snap.gen) {
        let j = job.clone();
        std::thread::spawn(move || j.send_end());
        return Err(anyhow!("{IDENTITY_NOTE}"));
    }
    match start(st, &db, &job, args, key, mpv) {
        Ok(s) => Ok(s),
        Err(e) => {
            // never started: nothing holds its slot
            job.ended.store(true, Ordering::SeqCst);
            st.theater.unregister(&job.uid);
            drop(job.proxy.lock().unwrap_or_else(|p| p.into_inner()).take());
            let j = job.clone();
            std::thread::spawn(move || j.send_end());
            Err(e)
        }
    }
}

/// Review M2: the `plans` operations not yet answered — each its
/// `requestId`, whose it is, what it asked for, the purchase it is about
/// and the `ack` it was sent with (no stream secret: no link, cookie, key or
/// token; the token set is a random id, not the token). Review 2 M1: one per
/// (site and member, token set, item, source, purchase), each in its own
/// setting (`theater_pending_plan:<…>`), at most [`PENDING_PLANS_MAX`].
/// Review 2 M⑥: under [`anime_core::db::V3_PENDING_PLANS`], which the downgrade clears.
/// Issue #52: the purchase is its holder, time and number; the setting's
/// last part is the number (empty when the holding has none).
pub const PENDING_PLAN_PREFIX: &str = "theater_pending_plan:";
const PENDING_PLANS_MAX: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingPlan {
    request_id: String,
    /// the site and the member (`member_key`: a hash of both)
    member_key: String,
    token_set: String,
    item_id: String,
    source_id: String,
    /// the purchase (the item's holding), whether or not a reminder was shown
    holder_id: Option<String>,
    unlocked_at: Option<String>,
    /// issue #52: the holding's number (none: the holding has none)
    #[serde(default)]
    purchase_no: Option<u32>,
    /// the `ack` it was sent with (sent again with the same id): holder,
    /// time and number
    ack: Option<(String, String, u32)>,
    kept_at: String,
}

impl PendingPlan {
    fn holding(&self) -> Option<HoldingArgs> {
        match (&self.holder_id, &self.unlocked_at) {
            (Some(h), Some(u)) => Some(HoldingArgs { holder_id: h.clone(), unlocked_at: u.clone(), purchase_no: self.purchase_no }),
            _ => None,
        }
    }

    fn ack(&self) -> Option<Ack> {
        self.ack.as_ref().map(|(holder_id, unlocked_at, n)| Ack { holder_id: holder_id.clone(), unlocked_at: unlocked_at.clone(), purchase_no: *n })
    }

    /// Issue #52 (review v2 second level 2): a kept operation is used only
    /// when it is whole and agrees with itself — its setting is the one its
    /// own fields make (so a setting of 0.1.1, with no number part, never
    /// is), its numbers are in range, its holding is whole or absent, and the
    /// ack it was sent with confirms exactly its holding.
    fn sound(&self, setting: &str) -> bool {
        let holding = self.holding();
        let parts_agree = self.holder_id.is_some() == self.unlocked_at.is_some() && (holding.is_some() || self.purchase_no.is_none());
        let numbers_ok = self.purchase_no.is_none_or(purchase_no_ok) && self.ack.as_ref().is_none_or(|a| purchase_no_ok(a.2));
        let ack_ok = match (self.ack(), &holding) {
            (Some(a), Some(h)) => same_purchase(h, &a),
            (Some(_), None) => false,
            (None, _) => true,
        };
        parts_agree && numbers_ok && ack_ok && pending_key(&self.member_key, &self.token_set, &self.item_id, &self.source_id, holding.as_ref()) == setting
    }
}

/// The setting of one operation: what it is about, nothing secret. Issue
/// #52: `…|{holderId}|{unlockedAt}|{purchaseNo or empty}` — two purchases of
/// the same row in the same second are two operations.
fn pending_key(member_key: &str, token_set: &str, item_id: &str, source_id: &str, holding: Option<&HoldingArgs>) -> String {
    let (h, u) = holding.map(|a| (a.holder_id.as_str(), a.unlocked_at.as_str())).unwrap_or(("", ""));
    let n = holding.and_then(|a| a.purchase_no).map(|n| n.to_string()).unwrap_or_default();
    format!("{PENDING_PLAN_PREFIX}{member_key}|{token_set}|{item_id}|{source_id}|{h}|{u}|{n}")
}

/// Issue #52 (design v3 2.3 point 2): the operations kept by 0.1.1 — whose
/// setting has no number part, or whose value does not read in the new
/// shape (its ack had no number), or that does not agree with itself — are
/// removed before any operation is read. Their ack named no number: it is
/// never sent again. Nothing outside [`PENDING_PLAN_PREFIX`] is touched.
/// Answers how many went.
pub fn drop_unsound_pending_plans(db: &Db) -> Result<usize> {
    let rows = pending_rows(db)?;
    let mut gone = 0;
    for (k, v) in rows {
        let sound = serde_json::from_str::<PendingPlan>(&v).is_ok_and(|p| p.sound(&k));
        if !sound {
            db.delete_setting(&k)?;
            gone += 1;
        }
    }
    Ok(gone)
}

/// Every setting under [`PENDING_PLAN_PREFIX`], as stored.
fn pending_rows(db: &Db) -> Result<Vec<(String, String)>> {
    let mut q = db.conn.prepare("SELECT key, value FROM settings WHERE substr(key, 1, length(?1)) = ?1")?;
    let rows = q.query_map([PENDING_PLAN_PREFIX], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The operations kept now: (setting, operation). The unsound ones are
/// removed first (issue #52), so none of them is read or counted.
fn pending_plans(db: &Db) -> Result<Vec<(String, PendingPlan)>> {
    drop_unsound_pending_plans(db)?;
    Ok(pending_rows(db)?.into_iter().filter_map(|(k, v)| serde_json::from_str::<PendingPlan>(&v).ok().map(|p| (k, p))).collect())
}

/// One press of 線上看: its operation's setting, `requestId`, whether the id
/// was made now, and the `ack` to send.
struct Operation {
    setting: String,
    request_id: String,
    fresh: bool,
    ack: Option<Ack>,
}

/// The operation of this press (review 2 M1): the one still waiting for its
/// answer for this site and member, token set, item, source and purchase —
/// the purchase from the item's holding, not from whether a reminder was
/// shown this time (one already registered asks for no reminder again, but
/// it is the same operation) — with the `ack` it was sent with; otherwise a
/// new id, kept before it is sent. Another purchase, item, source or token
/// is another operation; the oldest kept goes past [`PENDING_PLANS_MAX`].
///
/// Issue #52: the purchase is all three fields, so the same row bought again
/// in the same second is another operation, and an ack kept is only ever
/// one of this very purchase. The operations of 0.1.1 are removed before
/// anything is read ([`drop_unsound_pending_plans`]). Whatever the ack comes
/// from — this press or the kept operation — it is checked against the
/// holding the setting names before it is used (`holding` and `ack` were
/// checked against each other by [`purchase_of_press`]).
fn operation_for(db: &Db, snap: &Snapshot, item_id: &str, source_id: &str, holding: Option<&HoldingArgs>, ack: Option<Ack>) -> Result<Operation> {
    drop_unsound_pending_plans(db)?;
    let token_set = snap.client.token_set().unwrap_or_default().to_string();
    let setting = pending_key(&snap.member_key, &token_set, item_id, source_id, holding);
    if let Some(p) = db.setting(&setting)?.and_then(|v| serde_json::from_str::<PendingPlan>(&v).ok()) {
        if p.request_id.len() == 36 && p.holding().as_ref() == holding {
            let ack = ack.or_else(|| p.ack());
            final_ack_ok(holding, ack.as_ref())?;
            // review of 941c87ef, level 3 #2: kept with no ack, confirmed now
            // (all three fields checked above): the ack is kept with it before
            // it is sent, its id the same — a later press without a reminder,
            // or after a restart, sends it again
            if let (None, Some(a)) = (&p.ack, &ack) {
                let kept = PendingPlan { ack: Some((a.holder_id.clone(), a.unlocked_at.clone(), a.purchase_no)), ..p.clone() };
                db.set_setting(&setting, &serde_json::to_string(&kept)?)?;
            }
            return Ok(Operation { setting, request_id: p.request_id, fresh: false, ack });
        }
    }
    final_ack_ok(holding, ack.as_ref())?;
    let p = PendingPlan {
        request_id: core_theater::new_request_id(),
        member_key: snap.member_key.clone(),
        token_set,
        item_id: item_id.into(),
        source_id: source_id.into(),
        holder_id: holding.map(|a| a.holder_id.clone()),
        unlocked_at: holding.map(|a| a.unlocked_at.clone()),
        purchase_no: holding.and_then(|a| a.purchase_no),
        ack: ack.as_ref().map(|a| (a.holder_id.clone(), a.unlocked_at.clone(), a.purchase_no)),
        kept_at: anime_core::db::now(),
    };
    db.set_setting(&setting, &serde_json::to_string(&p)?)?;
    keep_at_most(db, &setting)?;
    Ok(Operation { setting, request_id: p.request_id, fresh: true, ack })
}

/// The ack about to be sent confirms the purchase the operation's setting
/// names (issue #52): all three fields; otherwise nothing is sent.
fn final_ack_ok(holding: Option<&HoldingArgs>, ack: Option<&Ack>) -> Result<()> {
    match (ack, holding) {
        (None, _) => Ok(()),
        (Some(a), Some(h)) if purchase_no_ok(a.purchase_no) && same_purchase(h, a) => Ok(()),
        _ => Err(core_theater::TheaterError::BadRequest.into()),
    }
}

/// Review 3 L2: at most [`PENDING_PLANS_MAX`] operations are kept, the one
/// just made (`new`) among them: the oldest of the others go, in a stable
/// order (the time kept, to the second, then the setting).
fn keep_at_most(db: &Db, new: &str) -> Result<()> {
    let mut others: Vec<(String, PendingPlan)> = pending_plans(db)?.into_iter().filter(|(k, _)| k != new).collect();
    if others.len() >= PENDING_PLANS_MAX {
        others.sort_by(|a, b| a.1.kept_at.cmp(&b.1.kept_at).then_with(|| a.0.cmp(&b.0)));
        for (k, _) in others.iter().take(others.len() + 1 - PENDING_PLANS_MAX) {
            db.delete_setting(k)?;
        }
    }
    Ok(())
}

/// Tests (review 3 L2): keep one operation for each of the items `items`
/// and for `new` (its row first), all kept in the same second, then trim as
/// a new press of `new` does. Answers the settings: the items', then `new`'s.
#[cfg(test)]
pub fn keep_pending_plans_for_test(db: &Db, items: &[String], new: &str) -> Result<(Vec<String>, String)> {
    let key = |item: &str| pending_key("0123456789abcdef", "t", item, "s", None);
    // the new one's row first (as when its setting was there already, overwritten in place)
    for item in std::iter::once(&new.to_string()).chain(items.iter()) {
        let p = PendingPlan {
            request_id: core_theater::new_request_id(),
            member_key: "0123456789abcdef".into(),
            token_set: "t".into(),
            item_id: item.clone(),
            source_id: "s".into(),
            holder_id: None,
            unlocked_at: None,
            purchase_no: None,
            ack: None,
            kept_at: "2026-12-12T00:00:00Z".into(),
        };
        db.set_setting(&key(item), &serde_json::to_string(&p)?)?;
    }
    keep_at_most(db, &key(new))?;
    Ok((items.iter().map(|i| key(i)).collect(), key(new)))
}

/// The operation was answered: it is not kept any more (only if it is still
/// this very id: a later press may have made it another).
fn settle_request(db: &Db, op: &Operation) {
    let mine = db.setting(&op.setting).ok().flatten().and_then(|v| serde_json::from_str::<PendingPlan>(&v).ok()).is_some_and(|p| p.request_id == op.request_id);
    if mine {
        let _ = db.delete_setting(&op.setting);
    }
}

/// Is the answer to `plans` an answer to the operation (it is over)? The
/// network or a busy server: it may have been done — kept. Review 2 M1:
/// `planPending` (409) — the website still works on this very id — kept,
/// to be asked again with it.
fn operation_over(e: &anyhow::Error) -> bool {
    !theater_error_of(e).is_some_and(|t| t.is_transient() || matches!(t, core_theater::TheaterError::PlanPending))
}

/// Tests: the operation kept now (the newest one).
#[cfg(test)]
pub fn pending_request_id(db: &Db) -> Option<String> {
    let mut kept = pending_plans(db).ok()?;
    kept.sort_by(|a, b| a.1.kept_at.cmp(&b.1.kept_at));
    kept.pop().map(|(_, p)| p.request_id)
}

/// Tests: every operation kept, as stored: (setting, value).
#[cfg(test)]
pub fn pending_settings_raw(db: &Db) -> Vec<(String, String)> {
    pending_rows(db).unwrap()
}

/// Tests: every operation kept, as stored.
#[cfg(test)]
pub fn pending_plans_raw(db: &Db) -> Vec<String> {
    let mut q = db.conn.prepare("SELECT value FROM settings WHERE substr(key, 1, length(?1)) = ?1").unwrap();
    q.query_map([PENDING_PLAN_PREFIX], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn start(st: &AppState, db: &Db, job: &Arc<Job>, args: &PlayArgs, key: Key, mpv: std::path::PathBuf) -> Result<TheaterStarted> {
    // a last position kept while Trakt was written to lands first (the
    // admission is held: no write session runs), then the resume row is
    // this play's from now on (§7.3.10). Review H3: a row it cannot take
    // fails the start (its plan is ended): a play never runs with no row.
    // Review 2 H3: the row's own waiting position is written in the same
    // transaction as the take (one that cannot be fails the take, the row
    // stays the old play's); the others are the flusher's
    if rows::pending_count(db)? > 0 {
        flush_pending_later(st);
    }
    let kept = rows::take_resume_row(db, &job.snap.member_key, &job.item_id, &job.source_id, &job.uid, args.work_id, args.episode, &args.title)
        .context("放映廳的續看位置讀不到，這次不播放")?;
    let resume_from = player::resume_position(kept.0, kept.1, None);
    // the proxy: the identity checked before every upstream request; a stop
    // of its own stops the play
    let theater = st.theater.clone();
    let weak: Weak<Job> = Arc::downgrade(job);
    let w2 = weak.clone();
    let proxy = TheaterProxy::start(
        Media::of(&job.plan),
        st.theater.upstream(),
        move || weak.upgrade().is_some_and(|j| j.current(&theater)),
        move |why| {
            if let Some(j) = w2.upgrade() {
                on_proxy_stop(&j, why);
            }
        },
    )?;
    let url = proxy.url();
    *job.proxy.lock().unwrap_or_else(|p| p.into_inner()) = Some(proxy);
    #[cfg(test)]
    hold(&st.theater.holds.before_switch);
    let req = PlayRequest {
        mpv,
        file: std::path::PathBuf::new(),
        url: Some(url),
        start: resume_from,
        title: args.title.clone(),
        extra_args: PRELOAD.iter().map(|s| s.to_string()).collect(),
        contain: true,
        wid: st.embed.wid(),
        config_dir: crate::osc::config_dir(),
    };
    // one video area: whatever else plays ends first. Review H1: a play
    // whose identity changed since it was registered takes nothing of it —
    // checked before each other play is closed and again right before mpv
    // starts (and once more after, below: a change in between stops it)
    let still = || job.current(&st.theater);
    if !crate::media_cmds::switch_away_while(st, key, &still)? || !still() {
        return Err(anyhow!("{IDENTITY_NOTE}"));
    }
    let session = st.spawn_player(&req)?;
    // a stop from now on asks this mpv to quit too
    *job.pipe.lock().unwrap_or_else(|p| p.into_inner()) = Some(session.pipe.clone());
    let id = crate::media_cmds::next_play_id();
    let mut a = Active::new(id, job.uid.clone(), PlayKind::Theater, session.pipe.clone()).with_player(session.player.clone());
    a.work_id = args.work_id;
    a.episode = args.episode;
    a.theater = Some(job.clone());
    // review 2 H1: the player is published (the plays, the 正在播放 record)
    // only if no identity change came since — approved in the hold every
    // change is made in, so a change after it finds the play in the list and
    // stops it. A change while mpv was starting: this mpv is closed here,
    // never shown, and nothing of the play is answered
    let active = match approve_play(st, job, || {
        let active = st.plays.add(a);
        crate::media_cmds::begin_now(st, id, &args.title, "theater", &session.pipe, args.work_id, args.episode);
        active
    }) {
        Ok(a) => a,
        Err(_) => {
            let _ = player::ipc_command(&session.pipe, serde_json::json!(["quit"]), Duration::from_millis(500));
            session.player.close(RETIRE_WAIT);
            return Err(anyhow!("{IDENTITY_NOTE}"));
        }
    };
    let bangumi = crate::media_cmds::bangumi_episode(db, args.work_id, args.episode);
    // review H2: asked with this play's own snapshot, while it is current
    let src = Arc::new(PlayDanmaku { src: job.snap.client.danmaku_source(), job: Arc::downgrade(job), theater: st.theater.clone() });
    let hash = danmaku_hash_of(&job.snap.member_key, &job.item_id);
    crate::media_cmds::start_danmaku(st.clone(), id, crate::media_cmds::DanmakuInput::Theater { name: job.title.clone(), hash, size: job.plan.size, src }, bangumi);
    let (s, j) = (st.clone(), job.clone());
    std::thread::spawn(move || worker(s, j));
    let s = st.clone();
    std::thread::spawn(move || crate::media_cmds::follow_play(s, active, session));
    // retired while it was starting (its stop found no mpv yet): it stops now
    if !job.current(&st.theater) {
        job.stop(IDENTITY_NOTE);
    }
    Ok(TheaterStarted { play_id: id, resume_from, charged: job.plan.charged, already: false, raised: false })
}

// ── a play's danmaku (review H2) ────────────────────────────────────────────────────────────────

/// The danmaku source of one theater play: the website's proxy over the
/// play's own snapshot (its site and token — never the ones saved later),
/// asked only while the play is current: checked before a request leaves
/// and again when its answer is back. Not current: [`site::Disabled`] (so
/// nothing of it is kept as the video's match), and nothing is sent.
pub struct PlayDanmaku {
    src: site::SiteProxy,
    job: Weak<Job>,
    theater: Arc<TheaterState>,
}

impl PlayDanmaku {
    fn current(&self) -> Result<()> {
        if self.job.upgrade().is_some_and(|j| j.current(&self.theater)) {
            Ok(())
        } else {
            Err(site::Disabled(IDENTITY_NOTE).into())
        }
    }
}

impl DanmakuSource for PlayDanmaku {
    fn id(&self) -> &'static str {
        self.src.id()
    }
    fn status(&self) -> SourceStatus {
        match self.current() {
            Ok(()) => self.src.status(),
            Err(e) => SourceStatus::NotConfigured { reason: e.to_string() },
        }
    }
    fn match_file(&self, q: &MatchQuery) -> Result<MatchAnswer> {
        #[cfg(test)]
        hold(&self.theater.holds.danmaku);
        self.current()?;
        let a = self.src.match_file(q);
        self.current()?;
        a
    }
    fn comments(&self, episode_id: &str) -> Result<Vec<anime_core::danmaku::Comment>> {
        self.comments_for(episode_id, None)
    }
    fn comments_for(&self, episode_id: &str, provider: Option<&str>) -> Result<Vec<anime_core::danmaku::Comment>> {
        #[cfg(test)]
        hold(&self.theater.holds.danmaku);
        self.current()?;
        let c = self.src.comments_for(episode_id, provider);
        self.current()?;
        c
    }
}

/// Review 2 H2: a theater video's danmaku "hash" — the member's and the
/// item's, never only the item's: what one member's plays keep of its
/// danmaku (the match, the name it was asked with, the last request) is
/// that member's own, and another member's play of the same item and size
/// never reads it. Never sent (it is no MD5: no `fileHash` goes out).
pub fn danmaku_hash_of(member_key: &str, item_id: &str) -> String {
    format!("theater-{member_key}-{item_id}")
}

/// A theater video's danmaku key (`theater-<member>-<item>:<size>`).
pub fn danmaku_key_of(member_key: &str, item_id: &str, size: u64) -> String {
    anime_core::media::media_key(&danmaku_hash_of(member_key, item_id), size)
}

/// What 選這集 and 重新比對 of a theater video ask with: the play of it that
/// is current now (this member's, this generation's) — its own snapshot,
/// and the name, size and episode of that very play (review 2 H2: rebuilt
/// from the play, never read from what was kept).
pub struct TheaterDanmaku {
    pub src: Arc<dyn DanmakuSource>,
    pub hash: String,
    pub name: String,
    pub size: u64,
    pub work_id: Option<i64>,
    pub episode: Option<u32>,
}

/// [`TheaterDanmaku`] for a theater video's key. None plays now for this
/// identity: refused, nothing is sent (another member's token never asks
/// for it), and the caller changes nothing.
pub fn danmaku_play_for(st: &AppState, media_key: &str) -> Result<TheaterDanmaku> {
    for j in st.theater.jobs() {
        if j.current(&st.theater) && danmaku_key_of(&j.snap.member_key, &j.item_id, j.plan.size) == media_key {
            return Ok(TheaterDanmaku {
                src: Arc::new(PlayDanmaku { src: j.snap.client.danmaku_source(), job: Arc::downgrade(&j), theater: st.theater.clone() }),
                hash: danmaku_hash_of(&j.snap.member_key, &j.item_id),
                name: j.title.clone(),
                size: j.plan.size,
                work_id: j.work_id,
                episode: j.episode,
            });
        }
    }
    Err(site::Disabled("放映廳影片的彈幕只在這位會員正在播放它時才向網站比對").into())
}

/// The proxy stopped serving (§7.3.4, §7.3.8).
fn on_proxy_stop(job: &Arc<Job>, why: ProxyStop) {
    match why {
        ProxyStop::Closed => {}
        ProxyStop::IdentityChanged => job.stop(IDENTITY_NOTE),
        // the signed link is past its 6 hours: `end` first, then the note
        ProxyStop::Refused(401 | 403) if job.link_expired() => {
            job.send_end();
            job.stop(SIX_HOURS_NOTE);
        }
        ProxyStop::Refused(s) => job.stop(&format!("放映廳拒絕了這次播放的影片請求（HTTP {s}），播放已停止")),
        ProxyStop::BadAnswer => job.stop(why.note().unwrap_or("放映廳的回應不正確")),
    }
}

/// The longest a grant is taken to live, whatever the server says (§6.3: 15 min).
const MAX_GRANT: Duration = Duration::from_secs(3600);
/// A renewal is not started with less of the grant left than this.
const RENEW_MARGIN: Duration = Duration::from_secs(1);
/// Review 2 M3: an answer moves the grant on only if its end is later than
/// the one known by more than this.
const GRANT_STEP: Duration = Duration::from_secs(1);
/// Review 2 M3: the shortest wait before a renewal whose answer did not move
/// the grant on is asked again (then twice as long, up to the retry time).
const RENEW_FLOOR: Duration = Duration::from_secs(5);

/// Review 3 M1: when to ask again after an answer that did not move the
/// grant on (a success with the same end, or the network): after `wait`,
/// but never later than [`RENEW_MARGIN`] before the grant's end. None: the
/// grant ends within that margin — nothing more is asked, the play stops.
fn retry_at(now: Instant, grant_until: Instant, wait: Duration) -> Option<Instant> {
    let last = grant_until.checked_sub(RENEW_MARGIN)?;
    (now < last).then(|| (now + wait).min(last))
}

/// Review M6: the grant's end as the server said it (`grantExpiresAt`,
/// RFC 3339), as a point of the monotonic clock: what is left of it now,
/// at most [`MAX_GRANT`]. Not a time: `keep` (the end known before), or —
/// none yet — `fallback` from now.
fn grant_deadline(server: &str, keep: Option<Instant>, fallback: Duration) -> Instant {
    let now = Instant::now();
    match chrono::DateTime::parse_from_rfc3339(server.trim()) {
        Ok(t) => now + (t.with_timezone(&chrono::Utc) - chrono::Utc::now()).to_std().unwrap_or(Duration::ZERO).min(MAX_GRANT),
        Err(_) => keep.unwrap_or(now + fallback),
    }
}

/// The renewal and the resume position of one play, until it ends.
fn worker(st: AppState, job: Arc<Job>) {
    let t = st.theater.timing();
    let every = t.renew.unwrap_or(Duration::from_secs(job.plan.renew_every_seconds));
    let mut next_resume = Instant::now() + t.resume;
    // review M6: the server's end of the grant (the plan's), on the monotonic clock
    let mut grant_until = grant_deadline(&job.plan.grant_expires_at, None, t.grant);
    let mut next_renew = (Instant::now() + every).min(grant_until.checked_sub(RENEW_MARGIN).unwrap_or(grant_until));
    // review 2 M3: the wait after an answer that did not move the grant on
    let floor = RENEW_FLOOR.min(t.retry);
    let mut backoff = floor;
    loop {
        let now = Instant::now();
        // review 3 M1: never asleep past the grant's end
        let until = next_renew.min(next_resume).min(grant_until).saturating_duration_since(now);
        if job.sleep(until) {
            return;
        }
        let now = Instant::now();
        // review 3 M1: awake, the grant's end first — ended, nothing more is asked
        if now >= grant_until {
            job.stop(RENEW_LAPSED_NOTE);
            return;
        }
        if now >= next_resume {
            // refused (a Trakt write session): the next write, or the end, tries again
            let _ = job.write_resume(&st, false);
            next_resume = now + t.resume;
        }
        // SQLite may have waited for a writer across the grant deadline.
        let now = Instant::now();
        if now >= grant_until {
            job.stop(RENEW_LAPSED_NOTE);
            return;
        }
        if now < next_renew {
            continue;
        }
        if !job.current(&st.theater) {
            if !job.ended.load(Ordering::SeqCst) {
                job.stop(IDENTITY_NOTE);
            }
            return;
        }
        let played = job.played.lock().unwrap_or_else(|p| p.into_inner()).next(job.watched());
        // review M6: the call is waited for only until the grant ends (the
        // answer of a call still on its way then is dropped)
        let (tx, rx) = std::sync::mpsc::channel();
        let (j, s) = (job.clone(), st.clone());
        std::thread::spawn(move || {
            #[cfg(test)]
            hold(&s.theater.holds.renew_thread);
            // review 2: approved on this thread, right before it goes to the
            // network (the thread's start is a wait of its own)
            let answer = approve_play(&s, &j, || Instant::now() < grant_until).and_then(|valid| {
                anyhow::ensure!(valid, RENEW_LAPSED_NOTE);
                j.renewals.fetch_add(1, Ordering::SeqCst);
                j.snap.client.renew(&j.plan.plan_id, Some(played))
            });
            let _ = tx.send(answer);
        });
        let answer = match rx.recv_timeout(grant_until.saturating_duration_since(Instant::now())) {
            Ok(a) => a,
            Err(_) => {
                job.stop(RENEW_LAPSED_NOTE);
                return;
            }
        };
        match answer {
            Ok(expires_at) => {
                job.played.lock().unwrap_or_else(|p| p.into_inner()).taken();
                // review 2 M3: only an end that is valid, still ahead and later
                // than the one known moves the grant on. Anything else (no
                // time, the same end, one already past) keeps the end known
                // and is asked again after a wait with a floor, doubling up
                // to the retry time — never at once, again and again
                let answered = grant_deadline(&expires_at, Some(grant_until), t.grant);
                let now = Instant::now();
                if answered > grant_until + GRANT_STEP {
                    grant_until = answered;
                    backoff = floor;
                    next_renew = (now + every).min(grant_until.checked_sub(RENEW_MARGIN).unwrap_or(grant_until));
                } else {
                    // review 3 M1: the same line as for the network below
                    let Some(at) = retry_at(now, grant_until, backoff) else {
                        job.stop(RENEW_LAPSED_NOTE);
                        return;
                    };
                    next_renew = at;
                    backoff = (backoff * 2).min(t.retry.max(floor));
                }
            }
            // not sent: the identity changed since (its retirement stops the play)
            Err(e) if e.chain().any(|c| c.downcast_ref::<IdentityChanged>().is_some()) => {
                job.stop(IDENTITY_NOTE);
                return;
            }
            Err(e) => match theater_error_of(&e) {
                // the network, a busy or down server: again in 30 s — or
                // sooner, while the grant still has time — until it ends
                Some(te) if te.is_transient() => {
                    let Some(at) = retry_at(Instant::now(), grant_until, t.retry) else {
                        job.stop(RENEW_LAPSED_NOTE);
                        return;
                    };
                    next_renew = at;
                }
                // 401, 402, 403, 404, 409 …: the play stops, with why
                Some(te) => {
                    job.stop(te.message());
                    return;
                }
                None => {
                    job.stop(&format!("{e:#}"));
                    return;
                }
            },
        }
    }
}

/// The end of a theater play (from [`plays::finish`]): the proxy closes,
/// the last position is written, `end` goes out (best effort; when the app
/// closes, waited for a few seconds). Returns the note for the web view.
pub fn finish(st: &AppState, job: &Arc<Job>, exiting: bool) -> Option<String> {
    job.ended.store(true, Ordering::SeqCst);
    job.wake();
    drop(job.proxy.lock().unwrap_or_else(|p| p.into_inner()).take());
    // review H3: a last position the database refuses is kept and written later
    let kept = job.write_resume(st, true).err().map(|_| job.keep_last(st, exiting));
    st.theater.unregister(&job.uid);
    let j = job.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        j.send_end();
        let _ = tx.send(());
    });
    if exiting {
        let _ = rx.recv_timeout(END_WAIT_AT_EXIT);
    }
    match (job.note(), kept) {
        (Some(n), Some(k)) => Some(format!("{n}；{k}")),
        (n, k) => n.or(k),
    }
}
