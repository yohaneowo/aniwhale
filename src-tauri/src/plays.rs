//! Every play the app started — a local file, BT, the cache — has one owner
//! here, and one way to end (phase 2A fix 1, fix 2 and fix 3).
//!
//! While a play runs, the thread that reads mpv's IPC only keeps what mpv
//! reports in memory and hands the newest sample to the play journal's one
//! writer ([`anime_core::journal::Writer`]); it never waits for the disk or
//! the database (reviews H02, R3-02).
//!
//! A play ends when the started file is over in mpv (or mpv closed), when
//! BT is switched off (BT plays), or when the app closes. Whichever comes
//! first runs [`end`], in this order: the torrent leaves the BT session (no
//! more upload; never waits for anything), the final progress goes through
//! the same writer, after anything of this play it was writing (R3-06), and
//! is on disk before anything else, then the journal entry is given to
//! SQLite: the resume point and a local episode event, nothing sent to
//! Trakt. While a Trakt write session locks the app that last step is
//! refused; the entry waits in the journal and is given to SQLite as soon
//! as the session is over ([`apply_pending`]) or at the next start (H06).
//! Only an ended entry of a play no longer in this app's list is applied by
//! anyone but its own end.
//!
//! A player showing a cached file never outlives its lease on the file: BT
//! and cache players run in a Windows job object that ends them with the
//! app, a crash included (R3-07). Whoever ends a BT or cache play — the
//! thread that follows mpv (the file is over, or the IPC connection broke
//! early), BT switched off, the app closing — closes its player first, and
//! the lease goes only when the job object is seen to have no process left
//! (fix 4, R3-07: checked by the end itself, never assumed); a player that
//! could not be closed keeps its lease until the next start (H07). A local
//! file's player may stay open; what is watched after the app closed is
//! not recorded.
//!
//! Fix 4 (R3-06): every play's journal file has a writer of its own, and
//! when the app closes every play is ended at the same time, each waiting
//! for its own final progress only.
//!
//! Fix 5: one local file or one cache item (one source) has at most one
//! play at a time ([`Plays::start`]); pressing 播放 again brings its mpv
//! window to the front ([`Active::raise`]). When the app closes, each play's
//! wait for its disk is its own, counted from when it starts waiting.

use crate::state::AppState;
use anime_bt::{Engine, SeedingGuard, Stats};
use anime_core::journal::{self, Entry, ItemEnd, PlayKind};
use anime_core::player::{Player, Progress};
use anime_core::store::{PlayEnd, Sample};
use anime_core::sync::{self, Prepared};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How often a running play's progress is handed to the journal writer.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(5);

pub struct Active {
    pub id: u64,
    pub token: String,
    pub kind: PlayKind,
    pub file_id: Option<i64>,
    pub item_id: Option<i64>,
    pub work_id: Option<i64>,
    pub episode: Option<u32>,
    pub pipe: String,
    /// phase 3d: a 放映廳 play's own state (its plan, proxy, renewal); its
    /// end writes no journal and nothing to SQLite but its resume row
    pub theater: Option<Arc<crate::theater::Job>>,
    player: Option<Player>,
    seeding: Mutex<Seeding>,
    last: Mutex<Sample>,
    /// when a sample was last handed to the journal writer
    sent: Mutex<Option<Instant>>,
    ended: AtomicBool,
    /// its end is done (the final progress on disk, given to SQLite or waiting)
    finished: (Mutex<bool>, Condvar),
    /// tests: a player that cannot be closed
    #[cfg(test)]
    pub(crate) unclosable: AtomicBool,
    /// Shorten both disk waits for a single play in the shutdown regression test.
    #[cfg(test)]
    pub(crate) finish_wait_override: Option<Duration>,
}

enum Seeding {
    None,
    Running(SeedingGuard<Engine>),
    /// the torrent's last stats, and whether the stop worked
    Stopped(Option<Stats>, bool),
}

impl Active {
    pub fn new(id: u64, token: String, kind: PlayKind, pipe: String) -> Active {
        Active {
            id,
            token,
            kind,
            file_id: None,
            item_id: None,
            work_id: None,
            episode: None,
            pipe,
            theater: None,
            player: None,
            seeding: Mutex::new(Seeding::None),
            last: Mutex::new(Sample::default()),
            sent: Mutex::new(None),
            ended: AtomicBool::new(false),
            finished: (Mutex::new(false), Condvar::new()),
            #[cfg(test)]
            unclosable: AtomicBool::new(false),
            #[cfg(test)]
            finish_wait_override: None,
        }
    }

    pub fn with_seeding(self, g: SeedingGuard<Engine>) -> Active {
        *self.seeding.lock().unwrap() = Seeding::Running(g);
        self
    }

    pub fn with_player(mut self, p: Player) -> Active {
        self.player = Some(p);
        self
    }

    /// Take the torrent out of the BT session, if this play has one (once;
    /// later calls give the same answer). Its last stats are read first,
    /// while it is still in the session (R2-M05). Returns them and whether
    /// the stop worked; `None` when there was no torrent.
    pub fn stop_seeding(&self) -> Option<(Option<Stats>, bool)> {
        let mut g = self.seeding.lock().unwrap_or_else(|p| p.into_inner());
        match std::mem::replace(&mut *g, Seeding::None) {
            Seeding::None => None,
            Seeding::Running(guard) => {
                let last = guard.engine().stats(guard.id());
                let ok = guard.stop().is_ok();
                *g = Seeding::Stopped(last.clone(), ok);
                Some((last, ok))
            }
            Seeding::Stopped(last, ok) => {
                *g = Seeding::Stopped(last.clone(), ok);
                Some((last, ok))
            }
        }
    }

    /// What mpv reported now (called by the thread that reads mpv's IPC,
    /// on every change): kept in memory, and every [`SAMPLE_EVERY`] handed
    /// to the journal writer. Never waits for the disk (review R3-02).
    pub fn sample(&self, st: &AppState, p: &Progress) {
        let s = Sample { position: p.position, duration: p.duration, percent: p.watched_percent(), watched_sec: p.watched_sec };
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = s;
        if self.ended.load(Ordering::SeqCst) {
            return;
        }
        // phase 3d: a 放映廳 play is never journaled (§7.3.10): its job keeps it in memory
        if let Some(job) = &self.theater {
            job.sample(p);
            return;
        }
        let mut sent = self.sent.lock().unwrap_or_else(|p| p.into_inner());
        if sent.is_none_or(|t| t.elapsed() >= SAMPLE_EVERY) {
            *sent = Some(Instant::now());
            st.writer.sample(Entry { token: self.token.clone(), kind: self.kind, sample: s, ended: false, item: None, until_restart: false });
        }
    }

    fn last(&self) -> Sample {
        *self.last.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The first caller ends the play; everyone after gets false.
    fn claim(&self) -> bool {
        !self.ended.swap(true, Ordering::SeqCst)
    }

    fn set_finished(&self) {
        *self.finished.0.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.finished.1.notify_all();
    }

    fn finish_wait(&self) -> Duration {
        #[cfg(test)]
        if let Some(wait) = self.finish_wait_override {
            return wait;
        }
        journal::FINISH_WAIT
    }

    /// Wait (at most `wait`) until this play's end is done, whoever runs it.
    pub fn wait_finished(&self, wait: Duration) -> bool {
        let g = self.finished.0.lock().unwrap_or_else(|p| p.into_inner());
        let (g, _) = self.finished.1.wait_timeout_while(g, wait, |done| !*done).unwrap_or_else(|p| p.into_inner());
        *g
    }

    /// Close the player: ask mpv to quit, wait up to `wait` for it to end by
    /// itself (its own last progress), then end it — for a BT or cache
    /// player its whole job object (R3-07). True only once every process of
    /// it is gone.
    pub fn close_player(&self, wait: Duration) -> bool {
        #[cfg(test)]
        if self.unclosable.load(Ordering::SeqCst) {
            return false;
        }
        let Some(p) = &self.player else { return true };
        if p.gone() {
            return true;
        }
        let _ = anime_core::player::ipc_command(&self.pipe, serde_json::json!(["quit"]), Duration::from_millis(500));
        p.close(wait)
    }

    /// Phase 3a: ask mpv to quit, without waiting (停止播放): the thread
    /// following it ends the play like any other.
    pub fn quit(&self) {
        let _ = anime_core::player::ipc_command(&self.pipe, serde_json::json!(["quit"]), Duration::from_millis(500));
    }

    /// Its end has begun (whoever runs it).
    pub fn ending(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// What it plays (fix 5): the local file, or the cache item.
    pub fn key(&self) -> Option<Key> {
        match self.kind {
            PlayKind::File => self.file_id.map(Key::File),
            PlayKind::Bt | PlayKind::Cache => self.item_id.map(Key::Item),
            PlayKind::Theater => self.theater.as_ref().map(|j| j.key()),
        }
    }

    /// 播放 pressed again for what already plays (fix 5). Phase 3a: the
    /// player is inside the app's window, so the app's window comes to the
    /// front and the page goes to 正在播放 (`show-now-playing`). A player
    /// with a window of its own (no host) is raised as before. False if
    /// nothing could be brought to the front.
    pub fn raise(&self, st: &AppState) -> bool {
        if st.embed.attached() {
            st.embed.focus();
            st.emit("show-now-playing", self.id);
            return true;
        }
        self.raise_window(st)
    }

    /// [`Active::raise`] without the page's `show-now-playing` (review 2: a
    /// 放映廳 play sends that in its identity's gate, and only the window
    /// part is done here).
    pub fn raise_window(&self, st: &AppState) -> bool {
        if st.embed.attached() {
            st.embed.focus();
            return true;
        }
        let Some(p) = &self.player else { return false };
        match window::raise(p.id()) {
            window::Raised::Front => true,
            window::Raised::NotFront => {
                // Windows kept the focus elsewhere: mpv puts itself on top for a moment
                let on_top = |on: bool| anime_core::player::ipc_command(&self.pipe, serde_json::json!(["set_property", "ontop", on]), Duration::from_millis(500));
                let _ = on_top(true);
                let _ = on_top(false);
                true
            }
            window::Raised::NoWindow => false,
        }
    }

    /// No process of the player runs: for a BT or cache player, its job
    /// object has none left (fix 4, R3-07). Asked right before the lease
    /// could go. A job with no process stays so (nothing puts one back in).
    pub fn player_gone(&self) -> bool {
        #[cfg(test)]
        if self.unclosable.load(Ordering::SeqCst) {
            return false;
        }
        self.player.as_ref().is_none_or(|p| p.gone())
    }
}

/// How long the end of a BT or cache play lets its player quit by itself
/// before its whole job is ended (R3-07).
pub const CLOSE_WAIT: Duration = Duration::from_millis(1500);

/// What a play plays (fix 5): one local file (`file_id`) or one cache item
/// (one source: its release for this episode, whether streamed over BT or
/// played from the cache). At most one play of each at a time.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    File(i64),
    Item(i64),
    /// phase 3d: one 放映廳 item and source
    Theater(u64),
}

/// Why [`Plays::start`] said no.
pub enum Taken {
    /// it plays now: its window can be brought to the front
    Playing(Arc<Active>),
    /// its last play is still ending (its final progress is being written),
    /// or another 播放 of it is starting right now
    Busy,
    /// an update is being installed: the app is about to close
    Updating,
}

/// While held, nothing else may start a play of its [`Key`] (fix 5). Kept
/// until the play is in the list ([`Plays::add`]) or did not start.
pub struct Starting<'a> {
    plays: &'a Plays,
    key: Key,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.plays.starting.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.key);
    }
}

#[derive(Default)]
pub struct Plays {
    map: Mutex<BTreeMap<u64, Arc<Active>>>,
    /// keys a 播放 is starting a play of now (fix 5)
    starting: Mutex<HashSet<Key>>,
    /// an update is being installed: no play starts ([`Plays::close_for_update`])
    closed: std::sync::atomic::AtomicBool,
}

impl Plays {
    /// Start a play of `key` (fix 5): refused while one of it is in this
    /// app's list — running, or still ending — or another start of it runs.
    /// Checked and taken under the list's lock, so of two 播放 at the same
    /// time only one starts.
    pub fn start(&self, key: Key) -> Result<Starting<'_>, Taken> {
        let map = self.map.lock().unwrap();
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Taken::Updating);
        }
        if let Some(a) = map.values().find(|a| a.key() == Some(key)) {
            return Err(if a.ending() { Taken::Busy } else { Taken::Playing(a.clone()) });
        }
        if !self.starting.lock().unwrap_or_else(|p| p.into_inner()).insert(key) {
            return Err(Taken::Busy);
        }
        drop(map);
        Ok(Starting { plays: self, key })
    }

    /// Before an update is installed: true, and no play starts from now on,
    /// only when nothing plays, nothing is ending and no 播放 is starting.
    /// Checked and closed under the list's lock (the one [`Plays::start`]
    /// takes), so a play cannot start between the check and the install.
    pub fn close_for_update(&self) -> bool {
        let map = self.map.lock().unwrap();
        let starting = self.starting.lock().unwrap_or_else(|p| p.into_inner());
        if !map.is_empty() || !starting.is_empty() {
            return false;
        }
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        true
    }

    /// The update did not start: plays may start again.
    pub fn reopen(&self) {
        let _map = self.map.lock().unwrap();
        self.closed.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn add(&self, a: Active) -> Arc<Active> {
        let a = Arc::new(a);
        self.map.lock().unwrap().insert(a.id, a.clone());
        a
    }
    pub fn all(&self) -> Vec<Arc<Active>> {
        self.map.lock().unwrap().values().cloned().collect()
    }
    pub fn of(&self, kind: PlayKind) -> Vec<Arc<Active>> {
        self.all().into_iter().filter(|a| a.kind == kind).collect()
    }
    /// A play of this app with this token, running or being ended: its
    /// journal entry belongs to its own end (review R3-06).
    pub fn has(&self, token: &str) -> bool {
        self.map.lock().unwrap().values().any(|a| a.token == token)
    }
    fn remove(&self, id: u64) {
        self.map.lock().unwrap().remove(&id);
    }
}

/// Why a play ends.
pub enum Cause {
    /// what [`anime_core::player::follow`] returned: the started file is over
    Player(anyhow::Result<Progress>),
    /// the owner switched BT off
    BtOff,
    /// the app closes
    AppExit,
    /// phase 3a: something else was started in the one video area
    Switched,
}

/// What the web view is told (`playback-ended`).
#[derive(Serialize, Clone, Debug, Default)]
pub struct PlaybackEnded {
    /// phase 3a fix 1 (review H3): which play ended ([`Active::id`], the
    /// `id` of `now_playing`). The page clears its video area only for the
    /// play it shows: the end of an earlier play can arrive late (its Trakt
    /// diff took long) while another one already plays in the area.
    pub play_id: u64,
    /// phase 3b (review 3, H3): the now-playing version at which this play's
    /// record was cleared; a snapshot older than it is stale. 3b fix 1 (H6):
    /// `None` when this end cleared nothing (the next play's record was
    /// already in place) — an end never borrows another play's version.
    pub version: Option<u64>,
    /// the local file (0 for BT and cache plays)
    pub file_id: i64,
    /// the cache item (0 for local files)
    pub bt_item_id: i64,
    pub work_id: Option<i64>,
    pub episode: Option<u32>,
    pub percent: Option<f64>,
    pub watched: bool,
    pub prepared: Option<Prepared>,
    pub note: Option<String>,
    pub error: Option<String>,
    /// the torrent left the session (no seeding)
    pub stopped_seeding: bool,
    pub complete: bool,
    /// kept in the play journal, recorded once the Trakt write session is over
    pub waiting: bool,
    /// review 3 A1: a 放映廳 play — the generation of the identity it was
    /// played as (nothing secret). The page shows its end only while that is
    /// the generation now, and drops the notice once it is not. `None` for
    /// files, BT and cache.
    pub theater_gen: Option<u64>,
}

/// What the end of a play says while a Trakt write session locks the app.
pub const WAITING: &str = "正在送出到 Trakt：這次播放的進度先存在本機，送出結束後自動記上（關掉 app 也不會遺失）";

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

fn add_note(ev: &mut PlaybackEnded, n: String) {
    ev.note = Some(match ev.note.take() {
        Some(o) => format!("{o}；{n}"),
        None => n,
    });
}

/// End a play: the one path for every cause. A BT or cache play's player
/// is closed first (R3-07: the started file is over, or mpv's IPC broke
/// early while it may still run). Returns the event for the web view, or
/// `None` if this play had already ended.
pub fn end(st: &AppState, a: &Arc<Active>, cause: Cause) -> Option<PlaybackEnded> {
    // no more upload, before anything that may wait (H02)
    let _ = a.stop_seeding();
    // phase 3a: every player is inside the app's window and in its job
    // object; one whose file is over (or whose IPC broke) is closed too
    if a.kind != PlayKind::File || st.embed.attached() {
        let _ = a.close_player(CLOSE_WAIT);
    }
    end_with(st, a, cause)
}

/// [`end`] once the caller closed (or tried to close) the player. Whether
/// the lease on the cached files may go is asked here, of the job object
/// itself (fix 4, R3-07): a BT or cache player with a process left keeps
/// it until the next start — the final progress is kept in the journal.
pub fn end_with(st: &AppState, a: &Arc<Active>, cause: Cause) -> Option<PlaybackEnded> {
    // no more upload, before anything else and whatever comes next
    let seeding = a.stop_seeding();
    if !a.claim() {
        return None;
    }
    let (mut ev, prepare_for) = finish(st, a, cause, seeding);
    // 3b fix 1 (H6): the record goes before the play leaves the list, so a
    // start that finds the list without this play finds the record cleared
    // too (the one interleaving left is a switch that gave up waiting)
    ev.version = crate::media_cmds::end_now(st, a.id);
    st.plays.remove(a.id);
    a.set_finished();
    // phase 3a fix 1 (review H3): the slow part — the Bangumi refresh and
    // the Trakt diff preview of a watched episode — only now, after the play
    // is released (its player and torrent gone, its progress on disk and in
    // SQLite, the video area free): a play started meanwhile never waits for
    // it, and the event it ends up in names this play (`play_id`)
    if let Some(work_id) = prepare_for {
        match prepare(st, work_id) {
            Ok(p) => ev.prepared = Some(p),
            Err(e) => ev.error = Some(err(e)),
        }
    }
    Some(ev)
}

/// The play's end up to and including SQLite: the event for the web view,
/// and the work whose Trakt diff is to be prepared afterwards (a watched
/// episode, not while the app exits).
fn finish(st: &AppState, a: &Arc<Active>, cause: Cause, seeding: Option<(Option<Stats>, bool)>) -> (PlaybackEnded, Option<i64>) {
    let exiting = matches!(cause, Cause::AppExit);
    let mut prepare_for = None;
    let mut ev = PlaybackEnded {
        play_id: a.id,
        file_id: a.file_id.unwrap_or(0),
        bt_item_id: a.item_id.unwrap_or(0),
        work_id: a.work_id,
        episode: a.episode,
        stopped_seeding: seeding.as_ref().map(|(_, ok)| *ok).unwrap_or(a.kind != PlayKind::Bt),
        complete: a.kind == PlayKind::Cache,
        ..Default::default()
    };
    let mut sample = a.last();
    match cause {
        Cause::Player(Ok(p)) => {
            if p.switched {
                add_note(&mut ev, "mpv 視窗裡換成了別的影片：只記換片前這個檔案的進度".into());
            }
            sample = Sample {
                position: p.position.or(sample.position),
                duration: p.duration.or(sample.duration),
                percent: p.watched_percent(),
                watched_sec: p.watched_sec.max(sample.watched_sec),
            };
        }
        Cause::Player(Err(e)) => ev.error = Some(err(e)),
        Cause::BtOff => add_note(&mut ev, "BT 關掉了，這次播放到此為止（記到最後的進度）".into()),
        Cause::Switched => add_note(&mut ev, "換播別的影片，這次播放到此為止（記到最後的進度）".into()),
        Cause::AppExit => {}
    }
    // phase 3d: a 放映廳 play — no journal, nothing for Trakt (§7.3.10): its
    // proxy closes, its resume row and `end` (theater::finish)
    if let Some(job) = &a.theater {
        ev.theater_gen = Some(job.gen());
        if let Some(n) = crate::theater::finish(st, job, exiting) {
            add_note(&mut ev, n);
        }
        ev.percent = sample.percent;
        return (ev, None);
    }
    // the BT item's own bookkeeping (cache page), from the stats read before
    // the torrent left the session (R2-M05)
    let item = match (a.kind, seeding) {
        (PlayKind::Bt, Some((Some(s), _))) => {
            ev.complete = s.finished;
            Some(ItemEnd { have_bytes: Some(s.have_bytes), uploaded_bytes: Some(s.uploaded_bytes), complete: s.finished })
        }
        (PlayKind::Bt, _) => Some(ItemEnd { have_bytes: None, uploaded_bytes: None, complete: false }),
        _ => None,
    };
    // the lease goes only if no process of the player is left (R3-07)
    let keep_lease = a.kind != PlayKind::File && !a.player_gone();
    let entry = Entry { token: a.token.clone(), kind: a.kind, sample, ended: true, item, until_restart: keep_lease };
    // the end is on disk before anything that may wait (H06), written after
    // anything of this play the writer had (R3-06)
    let journaled = match st.writer.finish(entry.clone(), a.finish_wait()) {
        Ok(()) => true,
        Err(e) => {
            add_note(&mut ev, err(e));
            false
        }
    };
    ev.percent = sample.percent;
    if keep_lease {
        if journaled {
            add_note(&mut ev, "播放器關不掉：這次播放的進度先存在本機，下次開 app 時記上（在那之前快取裡這一集不會被刪）".into());
        } else {
            add_note(&mut ev, "播放器關不掉，最後的進度可能遺失".into());
        }
        return (ev, None);
    }
    let applied = st.db().and_then(|db| journal::apply_one(&db, st.journal(), &entry));
    match applied {
        Ok(Some(x)) => match x.end {
            PlayEnd::Recorded { work_id, watched, .. } => {
                ev.watched = watched;
                if watched && !exiting {
                    prepare_for = Some(work_id);
                }
            }
            PlayEnd::NotRecorded { reason } | PlayEnd::Discarded { reason } => add_note(&mut ev, reason),
        },
        Ok(None) => {
            if journaled {
                ev.waiting = true;
                add_note(&mut ev, WAITING.into());
            } else {
                add_note(&mut ev, "正在送出到 Trakt，最後的進度可能遺失".into());
            }
            if !exiting {
                wait_then_apply(st.clone());
            }
        }
        Err(e) => ev.error = Some(err(e)),
    }
    (ev, prepare_for)
}

fn prepare(st: &AppState, work_id: i64) -> anyhow::Result<Prepared> {
    let db = st.db()?;
    let _ = sync::refresh_work_info(&db, st.http.as_ref(), work_id);
    let trakt = st.trakt(&db)?;
    sync::prepare_plan(&db, &trakt, work_id)
}

/// Give every ended play waiting in the journal to SQLite (after a Trakt
/// write session is over). A watched episode gets its reviewed diff
/// prepared, nothing is sent. The web view is told what was recorded.
pub fn apply_pending(st: &AppState) {
    let Ok(db) = st.db() else { return };
    let Ok(done) = journal::apply(&db, st.journal(), &|t| st.plays.has(t)) else { return };
    if done.is_empty() {
        return;
    }
    for a in &done {
        if let PlayEnd::Recorded { work_id, watched: true, .. } = a.end {
            let _ = prepare(st, work_id);
        }
    }
    st.emit("plays-recorded", &done);
}

/// A play ended while a write session ran: once the session is over, give
/// what waits in the journal to SQLite (the app also does this right after
/// its own send, and at the next start).
fn wait_then_apply(st: AppState) {
    std::thread::spawn(move || {
        for _ in 0..3600 {
            std::thread::sleep(Duration::from_secs(1));
            let busy = st.db().and_then(|db| anime_core::gate::sending(&db)).unwrap_or(true);
            if !busy {
                apply_pending(&st);
                return;
            }
        }
    });
}

/// The owner switched BT off (the controller already took every torrent
/// out of the session, after `stop_bt_seeding`): every BT play ends, its
/// player is closed (its stream is gone), its end recorded like any other.
pub fn end_bt_plays(st: &AppState) {
    for a in st.plays.of(PlayKind::Bt) {
        let st = st.clone();
        std::thread::spawn(move || {
            let _ = a.close_player(Duration::from_secs(2));
            if let Some(ev) = end_with(&st, &a, Cause::BtOff) {
                st.emit("playback-ended", ev);
            }
        });
    }
}

/// Before BT is switched off or the app closes: each BT play's torrent
/// leaves the session while its stats can still be read (R2-M05).
pub fn stop_bt_seeding(st: &AppState) {
    for a in st.plays.of(PlayKind::Bt) {
        let _ = a.stop_seeding();
    }
}

/// The app closes: BT stops for good (each play's torrent first), then every
/// play at the same time (fix 4, R3-06): its BT or cache player is closed
/// (H07: never a player on a cached file without its lease; one that could
/// not be closed keeps its lease until the next start, R3-07) and the play
/// is ended with its last progress. The app goes once every play's final
/// progress is on disk, whoever ended it (R3-06), or that play's own wait
/// is over: each play waits [`journal::FINISH_WAIT`] for its own file,
/// counted from when it starts waiting (fix 5: no one deadline shared by
/// all), so one that stalls or starts waiting later holds back or cuts
/// short no other. Nothing then waits for the journal writers: every play
/// had its own wait. Nothing here waits for a Trakt write session: what it
/// refuses stays in the journal for the next start.
pub fn end_all_at_exit(st: &AppState) {
    stop_bt_seeding(st);
    st.bt.exit();
    let plays = st.plays.all();
    std::thread::scope(|s| {
        for a in &plays {
            s.spawn(move || {
                // phase 3a: an embedded player has no window of its own to stay open in
                if a.kind != PlayKind::File || st.embed.attached() {
                    let _ = a.close_player(CLOSE_WAIT);
                }
                // this play's own wait for its disk starts now (fix 5)
                let started = Instant::now();
                // ended here: its end waits for its file itself (`finish`, FINISH_WAIT)
                let _ = end_with(st, a, Cause::AppExit);
                // the follow thread may be ending it: its final progress first
                a.wait_finished(a.finish_wait().saturating_sub(started.elapsed()));
            });
        }
    });
    st.writer.shutdown(Duration::ZERO);
}

/// Bringing a player's window to the front (fix 5).
#[cfg(not(windows))]
#[allow(dead_code)]
mod window {
    pub enum Raised {
        Front,
        NotFront,
        NoWindow,
    }
    pub fn raise(_pid: u32) -> Raised {
        Raised::NoWindow
    }
}

/// Bringing a player's window to the front (fix 5).
#[cfg(windows)]
mod window {
    use std::collections::HashSet;
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GetWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow, GW_OWNER, SW_RESTORE,
    };

    pub enum Raised {
        /// its window is the foreground window now
        Front,
        /// it has a window, but Windows did not let it be the foreground one
        NotFront,
        NoWindow,
    }

    /// The process `pid` and every process it started, and they started (a
    /// launcher's real mpv too).
    fn tree(pid: u32) -> HashSet<u32> {
        let mut parent = vec![];
        // SAFETY: a process snapshot, closed below
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap != INVALID_HANDLE_VALUE {
                let mut e: PROCESSENTRY32W = std::mem::zeroed();
                e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                let mut more = Process32FirstW(snap, &mut e) != 0;
                while more {
                    parent.push((e.th32ProcessID, e.th32ParentProcessID));
                    more = Process32NextW(snap, &mut e) != 0;
                }
                CloseHandle(snap);
            }
        }
        let mut out = HashSet::from([pid]);
        loop {
            let more: Vec<u32> = parent.iter().filter(|(c, p)| out.contains(p) && !out.contains(c) && c != p).map(|(c, _)| *c).collect();
            if more.is_empty() {
                return out;
            }
            out.extend(more);
        }
    }

    struct Find {
        pids: HashSet<u32>,
        found: Option<HWND>,
    }

    unsafe extern "system" fn visit(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `l` is the `Find` handed to EnumWindows below, alive for the call
        let f = unsafe { &mut *(l as *mut Find) };
        let mut pid = 0u32;
        // SAFETY: plain calls on the window EnumWindows gives
        unsafe {
            GetWindowThreadProcessId(h, &mut pid);
            if f.pids.contains(&pid) && IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() {
                f.found = Some(h);
                return 0;
            }
        }
        1
    }

    /// The top-level window of the player `pid` (or of what it started).
    pub fn find(pid: u32) -> Option<HWND> {
        let mut f = Find { pids: tree(pid), found: None };
        // SAFETY: `visit` only uses `f` during the call
        unsafe { EnumWindows(Some(visit), &mut f as *mut Find as LPARAM) };
        f.found
    }

    /// Tests: the foreground window is one of the player `pid`.
    #[cfg(test)]
    pub fn foreground_is(pid: u32) -> bool {
        let mut fg = 0u32;
        // SAFETY: plain calls
        unsafe { GetWindowThreadProcessId(windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow(), &mut fg) };
        tree(pid).contains(&fg)
    }

    /// Bring the top-level window of the player `pid` (or of what it
    /// started) to the front, restored if it was minimized.
    pub fn raise(pid: u32) -> Raised {
        let Some(h) = find(pid) else { return Raised::NoWindow };
        // SAFETY: plain calls on a window handle just found
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            BringWindowToTop(h);
            if SetForegroundWindow(h) != 0 {
                Raised::Front
            } else {
                Raised::NotFront
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use anime_core::media::{self, NewBtItem, PlaySource};
    use anime_core::store::{self, NewWork};

    pub(crate) fn offline(root: std::path::PathBuf) -> anime_bt::EngineConfig {
        anime_bt::EngineConfig { cache_root: root, upload_limit_bps: anime_bt::APP_UPLOAD_LIMIT, dht: false, trackers: false, listen: None }
    }

    pub(crate) fn app(dir: &std::path::Path) -> AppState {
        AppState::with(dir.to_path_buf(), offline, Arc::new(anime_core::secrets::MemoryStore::default())).unwrap()
    }

    /// An app in a temporary folder with one work and one cached episode
    /// playing (no network: progress stays under the watched threshold, so
    /// no Trakt diff is prepared).
    pub(crate) fn app_with_a_play(pct: f64) -> (tempfile::TempDir, AppState, Arc<Active>, i64) {
        let tmp = tempfile::tempdir().unwrap();
        let st = app(tmp.path());
        let db = st.db().unwrap();
        let w = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        let it = media::upsert_bt_item(
            &db,
            &st.cache_root,
            &NewBtItem {
                work_id: Some(w),
                episode: Some(3),
                site: "feed".into(),
                title: "[G] テスト - 03".into(),
                parsed: serde_json::json!({}),
                source_url: "u".into(),
                info_hash: None,
            },
        )
        .unwrap();
        let token = media::bt_begin_play(&db, &it, PlaySource::Cache).unwrap();
        let mut a = Active::new(1, token, PlayKind::Cache, r"\\.\pipe\none".into());
        a.item_id = Some(it.id);
        a.work_id = Some(w);
        a.episode = Some(3);
        let a = st.plays.add(a);
        a.sample(&st, &progress(pct));
        (tmp, st, a, w)
    }

    pub(crate) fn progress(pct: f64) -> Progress {
        let mut p = Progress::default();
        p.apply_line(&format!(r#"{{"event":"property-change","name":"percent-pos","data":{pct}}}"#));
        p.apply_line(&format!(r#"{{"event":"property-change","name":"time-pos","data":{}}}"#, pct * 14.0));
        p
    }

    /// Hold the app the way a Trakt write session does (another connection
    /// with the session row and the guard off).
    pub(crate) fn write_session(st: &AppState) -> anime_core::db::Db {
        let s = st.db().unwrap();
        s.set_session_guard(false).unwrap();
        s.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, 1, 'a', 'n')", []).unwrap();
        s
    }

    pub(crate) fn end_session(s: &anime_core::db::Db) {
        s.conn.execute("DELETE FROM write_session", []).unwrap();
    }

    /// mpv's end and the app closing race: the play is ended once.
    #[test]
    fn h06_a_play_ends_once_whoever_comes_first() {
        let (_tmp, st, a, w) = app_with_a_play(40.0);
        let (x, y) = std::thread::scope(|s| {
            let x = s.spawn(|| end(&st, &a, Cause::Player(Ok(progress(55.0)))).is_some());
            let y = s.spawn(|| end(&st, &a, Cause::AppExit).is_some());
            (x.join().unwrap(), y.join().unwrap())
        });
        assert!(x ^ y, "exactly one end: {x} {y}");
        let db = st.db().unwrap();
        assert_eq!(store::events(&db, w).unwrap().len(), 1, "one local event");
        assert!(st.plays.all().is_empty());
        assert!(st.journal().all().is_empty(), "given to SQLite, nothing left waiting");
        assert!(end(&st, &a, Cause::AppExit).is_none(), "nothing more after the end");
    }

    #[test]
    fn failed_journal_write_during_a_send_does_not_promise_recovery() {
        let (_tmp, st, a, _w) = app_with_a_play(40.0);
        crate::testkit::wait("initial sample", 5.0, || st.writer.idle());
        std::fs::create_dir(st.journal().dir().join(format!("{}.tmp", a.token))).unwrap();
        let session = write_session(&st);
        let ev = end(&st, &a, Cause::Player(Ok(progress(85.0)))).unwrap();
        end_session(&session);
        assert!(!ev.waiting);
        let note = ev.note.unwrap();
        assert!(note.contains("最後的進度可能遺失") && !note.contains(WAITING), "{note}");
        assert_eq!(st.journal().read(&a.token).unwrap().sample.percent, Some(40.0));
    }

    /// H06 (fix 2), first order: the play ends while a Trakt write session
    /// locks the app (mpv reported 85 %, the database only ever saw less),
    /// then the app goes away before the session is over. The next start
    /// records the play once, with the 85 %.
    #[test]
    fn h06_the_end_during_a_send_survives_closing_the_app() {
        let (tmp, st, a, w) = app_with_a_play(40.0);
        let session = write_session(&st);
        let ev = end(&st, &a, Cause::Player(Ok(progress(85.0)))).unwrap();
        assert!(ev.waiting, "{ev:?}");
        assert_eq!(store::events(&st.db().unwrap(), w).unwrap().len(), 0, "nothing written while sending");
        let waiting = st.journal().all();
        assert_eq!(waiting.len(), 1);
        assert!(waiting[0].ended && waiting[0].sample.percent == Some(85.0), "{waiting:?}");
        // the app is gone (no retry ran); the session ends later
        std::mem::forget(st);
        end_session(&session);
        let next = app(tmp.path());
        let rec = next.recovered.lock().unwrap().clone();
        assert_eq!(rec.len(), 1, "{rec:?}");
        assert!(matches!(rec[0].end, PlayEnd::Recorded { episode: 3, watched: true, .. }), "{rec:?}");
        assert_eq!(store::events(&next.db().unwrap(), w).unwrap().len(), 1, "once");
        assert!(next.journal().all().is_empty());
        drop(next);
        assert!(app(tmp.path()).recovered.lock().unwrap().is_empty(), "never twice");
    }

    /// H06 (fix 2), other order: the app closes first, while sending; the
    /// play's last progress (85 %, only in the journal) is recorded at the
    /// next start.
    #[test]
    fn h06_closing_the_app_during_a_send_keeps_the_last_progress() {
        let (tmp, st, a, w) = app_with_a_play(40.0);
        a.sample(&st, &progress(85.0));
        let session = write_session(&st);
        end_all_at_exit(&st);
        assert!(st.plays.all().is_empty());
        assert_eq!(store::events(&st.db().unwrap(), w).unwrap().len(), 0);
        drop(st);
        end_session(&session);
        let next = app(tmp.path());
        let rec = next.recovered.lock().unwrap().clone();
        assert!(matches!(rec.as_slice(), [x] if matches!(x.end, PlayEnd::Recorded { episode: 3, watched: true, .. })), "{rec:?}");
        assert_eq!(store::events(&next.db().unwrap(), w).unwrap().len(), 1);
    }

    /// The session ends while the app keeps running: what waited is recorded
    /// then, once (`apply_pending`, run after the app's own send).
    #[test]
    fn h06_what_waited_is_recorded_when_the_send_is_over() {
        let (_tmp, st, a, w) = app_with_a_play(40.0);
        let session = write_session(&st);
        assert!(end(&st, &a, Cause::Player(Ok(progress(90.0)))).unwrap().waiting);
        apply_pending(&st);
        assert_eq!(store::events(&st.db().unwrap(), w).unwrap().len(), 0, "still sending: still waiting");
        end_session(&session);
        apply_pending(&st);
        apply_pending(&st);
        assert_eq!(store::events(&st.db().unwrap(), w).unwrap().len(), 1);
        assert!(st.journal().all().is_empty());
    }

    /// Fix 5: one play of a key at a time. A second start of what plays is
    /// told it plays (its window can be raised); while it is ending, or
    /// while another start of it runs, it is busy; once it is gone (or the
    /// start did not happen), it can start again. Other keys are free.
    #[test]
    fn fix5_one_play_of_a_file_or_an_item_at_a_time() {
        let (_tmp, st, a, _w) = app_with_a_play(40.0);
        let item = a.item_id.unwrap();
        assert!(matches!(st.plays.start(Key::Item(item)), Err(Taken::Playing(p)) if p.id == a.id));
        assert!(st.plays.start(Key::Item(item + 1)).is_ok(), "another item is free");
        assert!(st.plays.start(Key::File(item)).is_ok(), "a file of the same number is another key");
        {
            let s = st.plays.start(Key::File(7)).ok().expect("free");
            assert!(matches!(st.plays.start(Key::File(7)), Err(Taken::Busy)), "a start of it runs");
            drop(s);
        }
        assert!(st.plays.start(Key::File(7)).is_ok(), "the start did not happen: free again");
        // ending: busy; ended: free
        assert!(a.claim());
        assert!(matches!(st.plays.start(Key::Item(item)), Err(Taken::Busy)));
        st.plays.remove(a.id);
        assert!(st.plays.start(Key::Item(item)).is_ok());
    }

    /// Fix 5: 播放 pressed again for the cached episode that plays says it
    /// already plays (nothing new starts; the stand-in has no window to raise).
    #[test]
    fn fix5_pressing_play_again_says_it_already_plays() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        let w = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        let it = media::upsert_bt_item(
            &db,
            &st.cache_root,
            &NewBtItem {
                work_id: Some(w),
                episode: Some(3),
                site: "feed".into(),
                title: "[G] テスト - 03".into(),
                parsed: serde_json::json!({}),
                source_url: "u".into(),
                info_hash: None,
            },
        )
        .unwrap();
        let dir = std::path::PathBuf::from(&it.dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ep03.mkv"), vec![1u8; 4096]).unwrap();
        media::set_bt_file(&db, it.id, "02767050e0be2fd4db9a2ad6c12416ac806ed6ed", &dir, 0, "ep03.mkv", 4096).unwrap();
        media::set_bt_progress(&db, it.id, 4096, 0).unwrap();
        media::set_bt_state(&db, it.id, anime_core::media::BtState::Complete, None).unwrap();
        let first = crate::media_cmds::play_cache_item(&st, &db, it.id).unwrap();
        assert!(!first.already());
        let again = crate::media_cmds::play_cache_item(&st, &db, it.id).unwrap();
        assert!(again.already() && again.item_id() == it.id && again.source() == "cache");
        assert_eq!(st.plays.all().len(), 1);
        end_all_at_exit(&st);
    }

    /// Fix 5 with the real mpv, by hand (MPV=…\mpv.exe, FFMPEG=…\ffmpeg.exe):
    /// a cached episode plays in a small mpv window (paused, no sound);
    /// 播放 pressed again starts nothing and brings that window to the front.
    #[test]
    #[cfg(windows)]
    #[ignore = "needs MPV and FFMPEG, opens a small mpv window; run by hand"]
    fn fix5_pressing_play_again_raises_the_real_mpv_window() {
        let mpv = std::env::var("MPV").expect("MPV");
        let ff = std::env::var("FFMPEG").expect("FFMPEG");
        let tmp = tempfile::tempdir().unwrap();
        let st = app(tmp.path());
        st.set_spawner(|req| {
            let mut r = req.clone();
            r.extra_args.extend(["--ao=null".to_string(), "--pause".to_string(), "--geometry=320x180".to_string()]);
            anime_core::player::spawn(&r)
        });
        let db = st.db().unwrap();
        db.set_setting(crate::state::S_MPV, &mpv).unwrap();
        let w = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        let it = media::upsert_bt_item(
            &db,
            &st.cache_root,
            &NewBtItem {
                work_id: Some(w),
                episode: Some(3),
                site: "feed".into(),
                title: "[G] テスト - 03".into(),
                parsed: serde_json::json!({}),
                source_url: "u".into(),
                info_hash: None,
            },
        )
        .unwrap();
        let dir = std::path::PathBuf::from(&it.dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ep03.mkv");
        let made = std::process::Command::new(ff)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24:duration=3", "-c:v", "libx264", "-preset", "ultrafast", "-f", "matroska"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(made.success());
        let len = std::fs::metadata(&file).unwrap().len();
        media::set_bt_file(&db, it.id, "02767050e0be2fd4db9a2ad6c12416ac806ed6ed", &dir, 0, "ep03.mkv", len).unwrap();
        media::set_bt_progress(&db, it.id, len, 0).unwrap();
        media::set_bt_state(&db, it.id, anime_core::media::BtState::Complete, None).unwrap();
        assert!(!crate::media_cmds::play_cache_item(&st, &db, it.id).unwrap().already());
        let a = st.plays.all()[0].clone();
        let pid = a.player.as_ref().unwrap().id();
        // its window shows up
        let t = Instant::now();
        while window::find(pid).is_none() {
            assert!(t.elapsed() < Duration::from_secs(15), "no mpv window");
            std::thread::sleep(Duration::from_millis(100));
        }
        let again = crate::media_cmds::play_cache_item(&st, &db, it.id).unwrap();
        let front = window::foreground_is(pid);
        println!("{{\"already\":{},\"raised\":{},\"mpv_is_the_foreground_window\":{front},\"plays\":{}}}", again.already(), again.raised(), st.plays.all().len());
        assert!(again.already() && again.raised());
        assert_eq!(st.plays.all().len(), 1);
        end_all_at_exit(&st);
        assert!(a.player_gone());
    }

    /// A play still running is never given to SQLite by someone else.
    #[test]
    fn a_running_play_stays_in_the_journal() {
        let (_tmp, st, a, w) = app_with_a_play(70.0);
        // the writer has it on disk
        crate::testkit::wait("the sample is written", 5.0, || st.journal().all().len() == 1);
        apply_pending(&st);
        assert_eq!(store::events(&st.db().unwrap(), w).unwrap().len(), 0);
        assert_eq!(st.journal().all().len(), 1);
        let _ = end(&st, &a, Cause::AppExit);
        assert_eq!(store::events(&st.db().unwrap(), w).unwrap().len(), 1);
    }
}
