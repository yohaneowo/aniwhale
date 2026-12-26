//! The play journal (phase 2A fix 2 and fix 3).
//!
//! While mpv plays, what it reports is written here — one small file per
//! play, replaced atomically — and never to SQLite. So following mpv never
//! waits for the database (a Trakt write session locks it), and the last
//! progress of a play survives the app closing or crashing at any moment.
//!
//! Fix 3 (reviews R3-02, R3-06): every file is written in the background
//! ([`Writer`]), never by the thread that reads mpv's IPC. That thread only
//! keeps the progress in memory and hands the writer the newest sample
//! (no waiting: a disk that stalls never holds back reading `end-file`).
//! A play's samples and its end are written in order: once the end of a
//! play was handed in, no older sample of it is written any more, and the
//! end waits for whatever of that play was being written. So the file of a
//! play says `ended` only when it holds the play's final progress.
//!
//! Fix 4 (R3-06, new High 3 of the e33d368 check): every play has a writer
//! of its own (one thread per play token). A play whose file stalls holds
//! back only itself: another play's samples and end reach the disk.
//!
//! A play is given to SQLite once, when it is over ([`apply`]): the resume
//! point and the episode event in one transaction, after which its file is
//! removed. While the app runs, only a file that says `ended` (its final
//! progress is on disk) of a play this app is no longer ending is given to
//! SQLite; at start-up (nothing plays) every file is. While a Trakt write
//! session runs the database refuses that write; the file stays and is
//! applied when the session has ended or at the next start. Applying is
//! idempotent: the session row goes in the same transaction that records the
//! event, so a file applied twice records nothing the second time.

use crate::db::{is_busy, Db};
use crate::store::{PlayEnd, Sample};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// What kind of play a journal file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayKind {
    /// a local file (`play_sessions`)
    File,
    /// a BT item streamed while downloading (`bt_plays`)
    Bt,
    /// a finished BT item from the cache (`bt_plays`)
    Cache,
    /// phase 3d: 放映廳 through the local proxy. Never journaled and never
    /// in `watch_time`, `bt_plays` or Trakt (docs/phase3d-1-spec.md §7.3.10):
    /// its resume point is the `theater_items` row only
    Theater,
}

impl PlayKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PlayKind::File => "file",
            PlayKind::Bt => "bt",
            PlayKind::Cache => "cache",
            PlayKind::Theater => "theater",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub token: String,
    pub kind: PlayKind,
    #[serde(flatten)]
    pub sample: Sample,
    /// the play is over (mpv finished the file, BT was switched off, the
    /// app closed) and this is its final progress: ready to be given to SQLite
    pub ended: bool,
    /// a BT play's download at its end (the cache page's state)
    #[serde(default)]
    pub item: Option<ItemEnd>,
    /// its player could not be closed (review R3-07): the lease on the
    /// cached files stays until the next start (the player is in the app's
    /// job object and ends with the app), so this is applied only then
    #[serde(default)]
    pub until_restart: bool,
}

/// Where a BT play's download stood when it ended (read before the torrent
/// left the session, review R2-M05).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ItemEnd {
    pub have_bytes: Option<u64>,
    pub uploaded_bytes: Option<u64>,
    /// the whole file is there and checked
    pub complete: bool,
}

/// The journal folder (`plays/` in the data folder).
#[derive(Debug, Clone)]
pub struct Journal {
    dir: PathBuf,
    /// one applier at a time (the end of a play, the retry after a send)
    apply_lock: Arc<Mutex<()>>,
}

fn valid_token(t: &str) -> bool {
    !t.is_empty() && t.len() <= 64 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Journal {
    pub fn new(dir: impl Into<PathBuf>) -> Journal {
        Journal { dir: dir.into(), apply_lock: Arc::new(Mutex::new(())) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, token: &str) -> PathBuf {
        self.dir.join(format!("{token}.json"))
    }

    /// Replace the play's file: written next to it, flushed to disk, then
    /// renamed over it (a crash leaves the old one or the new one). Only the
    /// [`Writer`] calls this while the app runs. A write that fails takes
    /// its temporary file along (review R3-L01).
    pub fn write(&self, e: &Entry) -> Result<()> {
        anyhow::ensure!(valid_token(&e.token), "播放代號不對");
        std::fs::create_dir_all(&self.dir).with_context(|| format!("建立 {}", self.dir.display()))?;
        let tmp = self.dir.join(format!("{}.tmp", e.token));
        let r = (|| -> Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec(e)?)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, self.path(&e.token)).with_context(|| format!("寫入播放紀錄 {}", self.dir.display()))?;
            Ok(())
        })();
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        r
    }

    pub fn read(&self, token: &str) -> Option<Entry> {
        serde_json::from_slice(&std::fs::read(self.path(token)).ok()?).ok()
    }

    /// Every play in the journal (unreadable files are left alone).
    pub fn all(&self) -> Vec<Entry> {
        self.scan(None).unwrap_or_default()
    }

    /// Recovery also closes sessions without a file, so it needs a complete
    /// listing. A transient read failure must leave those sessions intact.
    fn scan(&self, recovering: Option<&Db>) -> Result<Vec<Entry>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e).with_context(|| format!("讀取播放紀錄目錄 {}", self.dir.display())),
        };
        let mut out = vec![];
        for file in rd {
            let path = match file {
                Ok(file) => file.path(),
                Err(e) if recovering.is_some() => return Err(e.into()),
                Err(_) => continue,
            };
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(token) = path.file_stem().and_then(|s| s.to_str()).filter(|s| valid_token(s)) else { continue };
            let bytes = std::fs::read(&path);
            if let Some(entry) = bytes.as_ref().ok().and_then(|b| serde_json::from_slice::<Entry>(b).ok()).filter(|e| e.token == token) {
                out.push(entry);
                continue;
            }
            let Some(db) = recovering else { continue };
            let active: bool =
                db.conn.query_row("SELECT EXISTS(SELECT 1 FROM play_sessions WHERE token=?1 UNION ALL SELECT 1 FROM bt_plays WHERE token=?1)", [token], |r| r.get(0))?;
            if active {
                // An I/O failure can be retried. Isolate malformed bytes instead of
                // blocking every startup or applying progress to a different play.
                bytes.with_context(|| format!("讀取播放紀錄 {}", path.display()))?;
                let bad = path.with_extension("json.bad");
                if !bad.try_exists()? {
                    std::fs::rename(&path, &bad).with_context(|| format!("隔離損壞的播放紀錄 {}", path.display()))?;
                }
            }
        }
        out.sort_by(|a, b| a.token.cmp(&b.token));
        Ok(out)
    }

    pub fn remove(&self, token: &str) {
        if valid_token(token) {
            let _ = std::fs::remove_file(self.path(token));
        }
    }

    /// Temporary files a write cut off (a crash, the power) left behind:
    /// removed at start-up, when nothing writes (review R3-L01).
    pub fn remove_leftovers(&self) -> usize {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return 0 };
        rd.flatten().filter(|d| d.path().extension().is_some_and(|x| x == "tmp")).filter(|d| std::fs::remove_file(d.path()).is_ok()).count()
    }
}

// ------------------------------------------------------------ the writers

/// How long the end of a play (and the app closing) waits for the disk.
pub const FINISH_WAIT: Duration = Duration::from_secs(60);

/// One play's writer (fix 4, review R3-06: every play has its own, so a
/// file that stalls holds back only its own play).
#[derive(Default)]
struct Slot {
    /// the newest entry to write (a sample replaces an older sample; the
    /// end replaces anything still waiting)
    next: Option<Entry>,
    /// its thread is writing something now
    writing: bool,
    /// its thread runs
    running: bool,
    /// the end was written (or failed), not yet taken by `finish`
    done: Option<std::result::Result<(), String>>,
}

#[derive(Default)]
struct WState {
    plays: HashMap<String, Slot>,
    /// plays whose end was handed in: no sample of them is written any more
    closed: HashSet<String>,
    stop: bool,
}

struct Shared {
    journal: Journal,
    state: Mutex<WState>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, WState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// The writers of the play journal while the app runs (reviews R3-02,
/// R3-06): one thread per play, started with its first entry and gone once
/// its end is written (or the app closes). Nobody else writes a play's file.
pub struct Writer {
    shared: Arc<Shared>,
}

impl Writer {
    pub fn start(journal: Journal) -> Writer {
        Writer { shared: Arc::new(Shared { journal, state: Mutex::new(WState::default()), cv: Condvar::new() }) }
    }

    pub fn journal(&self) -> &Journal {
        &self.shared.journal
    }

    /// Make sure the play `token` has its thread. False if none could be started.
    fn wake(&self, g: &mut WState, token: &str) -> bool {
        let slot = g.plays.entry(token.to_string()).or_default();
        if !slot.running {
            let (s, t) = (self.shared.clone(), token.to_string());
            match std::thread::Builder::new().name(format!("play-journal-{token}")).spawn(move || run(&s, &t)) {
                Ok(_) => slot.running = true,
                Err(_) => return false,
            }
        }
        self.shared.cv.notify_all();
        true
    }

    /// Keep `e` as its play's newest sample. Never waits for the disk (the
    /// caller is the thread that reads mpv). Dropped once the play's end
    /// was handed in.
    pub fn sample(&self, mut e: Entry) {
        e.ended = false;
        let mut g = self.shared.lock();
        if g.closed.contains(&e.token) || g.stop {
            return;
        }
        let token = e.token.clone();
        g.plays.entry(token.clone()).or_default().next = Some(e);
        if !self.wake(&mut g, &token) {
            // no thread for it now: the next sample tries again
            g.plays.remove(&token);
        }
    }

    /// The end of a play: `e` (its final progress, `ended`) is written by
    /// the play's own writer, after anything of this play it was writing,
    /// and replaces any sample still waiting. Waits until it is on disk (at
    /// most `wait`). Another play's file never holds it back.
    pub fn finish(&self, mut e: Entry, wait: Duration) -> Result<()> {
        e.ended = true;
        let token = e.token.clone();
        let mut g = self.shared.lock();
        g.closed.insert(token.clone());
        let slot = g.plays.entry(token.clone()).or_default();
        slot.done = None;
        slot.next = Some(e.clone());
        let running = slot.running;
        if running {
            self.shared.cv.notify_all();
        } else if g.stop || !self.wake(&mut g, &token) {
            // the writers are gone (the app closes) or none could start: written here
            g.plays.remove(&token);
            drop(g);
            return self.shared.journal.write(&e);
        }
        let deadline = Instant::now() + wait;
        loop {
            let taken = g.plays.get_mut(&token).and_then(|s| s.done.take().map(|r| (r, s.running)));
            if let Some((r, running)) = taken {
                if !running {
                    g.plays.remove(&token);
                }
                return r.map_err(|m| anyhow::anyhow!(m));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                anyhow::bail!("播放紀錄 {} 秒內沒寫進磁碟（磁碟沒有回應），最後的進度可能只記到上一次存的", wait.as_secs());
            }
            g = self.shared.cv.wait_timeout(g, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Nothing waits and nothing is being written.
    pub fn idle(&self) -> bool {
        self.shared.lock().plays.values().all(|s| s.next.is_none() && !s.writing)
    }

    /// Wait for outstanding writes while media admission prevents new
    /// plays. Keep the writer usable if the installer cannot start.
    pub fn drain(&self, wait: Duration) {
        drop(self.shared.cv.wait_timeout_while(self.shared.lock(), wait, |g| g.plays.values().any(|s| s.next.is_some() || s.writing)).unwrap_or_else(|p| p.into_inner()));
    }

    /// The app closes: every play's writer writes what waits for it, then
    /// stops (all of them at most `wait`; one stuck on its file holds back
    /// no other).
    pub fn shutdown(&self, wait: Duration) {
        let mut g = self.shared.lock();
        g.stop = true;
        self.shared.cv.notify_all();
        let deadline = Instant::now() + wait;
        while g.plays.values().any(|s| s.running) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            g = self.shared.cv.wait_timeout(g, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
}

impl Drop for Writer {
    /// The app state went away without closing (tests): each thread writes
    /// what waits, then ends.
    fn drop(&mut self) {
        let mut g = self.shared.lock();
        g.stop = true;
        self.shared.cv.notify_all();
    }
}

/// The writer of the play `token`: what waits for it, newest first, until
/// its end is written or the app closes.
fn run(s: &Shared, token: &str) {
    loop {
        let e = {
            let mut g = s.lock();
            loop {
                let closed = g.closed.contains(token);
                let stop = g.stop;
                let Some(slot) = g.plays.get_mut(token) else { return };
                if let Some(e) = slot.next.take() {
                    slot.writing = true;
                    break e;
                }
                // its end is written, or the app closes: this writer is done
                if closed || stop {
                    slot.running = false;
                    if slot.done.is_none() {
                        g.plays.remove(token);
                    }
                    s.cv.notify_all();
                    return;
                }
                g = s.cv.wait(g).unwrap_or_else(|p| p.into_inner());
            }
        };
        let r = s.journal.write(&e).map_err(|err| format!("播放紀錄寫不進本機：{err:#}"));
        let mut g = s.lock();
        if let Some(slot) = g.plays.get_mut(token) {
            slot.writing = false;
            if e.ended {
                slot.done = Some(r);
            }
        }
        s.cv.notify_all();
    }
}

// ------------------------------------------------------------ given to SQLite

/// One play given to SQLite.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Applied {
    pub token: String,
    pub kind: PlayKind,
    pub percent: Option<f64>,
    pub end: PlayEnd,
}

fn apply_unlocked(db: &Db, journal: &Journal, e: &Entry) -> Result<Option<Applied>> {
    let r = match e.kind {
        PlayKind::File => crate::store::end_play_with(db, &e.token, &e.sample),
        PlayKind::Bt | PlayKind::Cache => db.immediate(|| {
            if let Some(i) = &e.item {
                crate::media::bt_item_end(db, &e.token, i)?;
            }
            crate::media::bt_end_play_with(db, &e.token, &e.sample)
        }),
        // nothing of a 放映廳 play is recorded here (the app never writes one)
        PlayKind::Theater => Ok(crate::store::PlayEnd::Discarded { reason: "放映廳的播放不寫播放紀錄".into() }),
    };
    match r {
        Ok(end) => {
            journal.remove(&e.token);
            Ok(Some(Applied { token: e.token.clone(), kind: e.kind, percent: e.sample.percent, end }))
        }
        Err(err) if is_busy(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Give one journal entry to SQLite. `Ok(None)`: a write session holds the
/// database; the entry stays for later.
pub fn apply_one(db: &Db, journal: &Journal, e: &Entry) -> Result<Option<Applied>> {
    let _one = journal.apply_lock.lock().unwrap_or_else(|p| p.into_inner());
    apply_unlocked(db, journal, e)
}

/// While the app runs: give every play whose end is on disk to SQLite —
/// only files that say `ended`, not held until a restart, of plays
/// `ending(token)` says this app is no longer ending itself (review R3-06:
/// an older sample never ends a play). Stops at the first refusal by a
/// write session (the rest wait for the next try).
pub fn apply(db: &Db, journal: &Journal, ending: &dyn Fn(&str) -> bool) -> Result<Vec<Applied>> {
    let _one = journal.apply_lock.lock().unwrap_or_else(|p| p.into_inner());
    let mut out = vec![];
    for e in journal.all() {
        if !e.ended || e.until_restart || ending(&e.token) {
            continue;
        }
        match apply_unlocked(db, journal, &e)? {
            Some(a) => out.push(a),
            None => break,
        }
    }
    Ok(out)
}

/// At start-up (one app at a time: nothing plays yet, no writer runs):
/// temporary files a cut-off write left go; then every journal entry is
/// given to SQLite, ended or not (the last sample of a play a crash cut
/// off); then every play session row a crash left without a journal entry
/// (it never reported progress) is ended with nothing to record.
pub fn recover(db: &Db, journal: &Journal) -> Result<Vec<Applied>> {
    journal.remove_leftovers();
    let mut out = vec![];
    {
        let _one = journal.apply_lock.lock().unwrap_or_else(|p| p.into_inner());
        for e in journal.scan(Some(db))? {
            match apply_unlocked(db, journal, &e)? {
                Some(a) => out.push(a),
                None => anyhow::bail!(crate::db::BUSY),
            }
        }
    }
    let bt: Vec<(String, String)> =
        db.conn.prepare("SELECT token, source FROM bt_plays ORDER BY started_at")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    for (token, source) in bt {
        let kind = if source == "bt" { PlayKind::Bt } else { PlayKind::Cache };
        let end = crate::media::bt_end_play_with(db, &token, &Sample::default())?;
        out.push(Applied { token, kind, percent: None, end });
    }
    let files: Vec<String> = db.conn.prepare("SELECT token FROM play_sessions ORDER BY started_at")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for token in files {
        let end = crate::store::end_play(db, &token, None)?;
        out.push(Applied { token, kind: PlayKind::File, percent: None, end });
    }
    crate::media::bt_recover(db)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(token: &str, pct: f64) -> Entry {
        Entry {
            token: token.into(),
            kind: PlayKind::Bt,
            sample: Sample { position: Some(pct), duration: Some(100.0), percent: Some(pct), watched_sec: 0.0 },
            ended: false,
            item: None,
            until_restart: false,
        }
    }

    #[test]
    fn unreadable_journal_preserves_the_session_for_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open_in_memory().unwrap();
        let j = Journal::new(tmp.path());
        db.conn.execute("INSERT INTO bt_plays(token,item_id,source,started_at) VALUES ('tok',1,'cache','now')", []).unwrap();
        // A directory at the entry path reliably fails read() on Windows and Unix.
        std::fs::create_dir(j.path("tok")).unwrap();
        assert!(recover(&db, &j).is_err());
        assert_eq!(db.conn.query_row("SELECT count(*) FROM bt_plays WHERE token='tok'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        std::fs::remove_dir(j.path("tok")).unwrap();
        j.write(&entry("tok", 42.0)).unwrap();
        let recovered = recover(&db, &j).unwrap();
        assert_eq!(recovered[0].percent, Some(42.0));
        assert!(recover(&db, &j).unwrap().is_empty());
    }

    #[test]
    fn mismatched_journal_token_cannot_transfer_progress() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open_in_memory().unwrap();
        let j = Journal::new(tmp.path());
        db.conn.execute("INSERT INTO bt_plays(token,item_id,source,started_at) VALUES ('tok',1,'cache','now')", []).unwrap();
        let bad = serde_json::to_vec(&entry("another", 96.0)).unwrap();
        std::fs::write(j.path("tok"), &bad).unwrap();
        let recovered = recover(&db, &j).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].token, "tok");
        assert_eq!(recovered[0].percent, None);
        assert_eq!(std::fs::read(tmp.path().join("tok.json.bad")).unwrap(), bad);
    }

    #[test]
    fn a_play_is_written_whole_or_not_at_all_and_read_back() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path().join("plays"));
        assert!(j.all().is_empty());
        let mut e = entry("tok-1", 10.0);
        j.write(&e).unwrap();
        e.sample.percent = Some(85.0);
        e.ended = true;
        j.write(&e).unwrap();
        assert_eq!(j.read("tok-1"), Some(e.clone()));
        assert_eq!(j.all(), vec![e]);
        // a half-written temporary file (a crash while writing) is not an entry
        std::fs::write(j.dir().join("tok-2.tmp"), b"{\"tok").unwrap();
        std::fs::write(j.dir().join("tok-3.json"), b"not json").unwrap();
        assert_eq!(j.all().len(), 1);
        assert!(j.write(&Entry { token: "../x".into(), kind: PlayKind::File, sample: Sample::default(), ended: true, item: None, until_restart: false }).is_err());
        j.remove("tok-1");
        assert_eq!(j.all().len(), 0);
    }

    /// R3-L01: a temporary file a cut-off write left is removed at start-up;
    /// a failed write takes its own along.
    #[test]
    fn r3_l01_no_temporary_file_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path().join("plays"));
        j.write(&entry("tok-1", 10.0)).unwrap();
        std::fs::write(j.dir().join("tok-2.tmp"), b"{\"tok").unwrap();
        // a write that cannot be renamed into place (its name is a folder)
        std::fs::create_dir_all(j.dir().join("tok-3.json")).unwrap();
        assert!(j.write(&entry("tok-3", 5.0)).is_err());
        assert!(!j.dir().join("tok-3.tmp").exists(), "a failed write leaves no temporary file");
        let db = Db::open_in_memory().unwrap();
        recover(&db, &j).unwrap();
        let left: Vec<String> = std::fs::read_dir(j.dir()).unwrap().flatten().map(|d| d.file_name().to_string_lossy().to_string()).collect();
        assert!(left.iter().all(|n| !n.ends_with(".tmp")), "{left:?}");
    }

    /// R3-06: once the end of a play is handed in, a sample of it that comes
    /// later (the IPC thread was behind) is not written over the end.
    #[test]
    fn r3_06_no_sample_is_written_over_the_end() {
        let tmp = tempfile::tempdir().unwrap();
        let w = Writer::start(Journal::new(tmp.path().join("plays")));
        w.sample(entry("tok", 40.0));
        let mut end = entry("tok", 85.0);
        end.ended = true;
        w.finish(end.clone(), Duration::from_secs(10)).unwrap();
        w.sample(entry("tok", 41.0));
        w.shutdown(Duration::from_secs(10));
        assert_eq!(w.journal().read("tok"), Some(end), "the end stays the end");
    }

    /// Fix 4 (R3-06): every play has a writer of its own, gone once the
    /// play's end is written; a sample after the end is dropped.
    #[test]
    fn fix4_every_play_has_a_writer_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let w = Writer::start(Journal::new(tmp.path().join("plays")));
        for t in ["a", "b", "c"] {
            w.sample(entry(t, 10.0));
        }
        let t0 = Instant::now();
        while w.journal().all().len() < 3 {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(w.shared.lock().plays.values().filter(|s| s.running).count(), 3, "one writer each");
        for t in ["a", "b", "c"] {
            let mut e = entry(t, 90.0);
            e.ended = true;
            w.finish(e, Duration::from_secs(10)).unwrap();
        }
        while !w.shared.lock().plays.is_empty() {
            assert!(t0.elapsed() < Duration::from_secs(5), "the writers are gone once the ends are written");
            std::thread::sleep(Duration::from_millis(10));
        }
        w.sample(entry("a", 1.0));
        assert!(w.idle() && w.shared.lock().plays.is_empty(), "nothing after the end");
        assert!(w.journal().all().iter().all(|e| e.ended && e.sample.percent == Some(90.0)));
        w.shutdown(Duration::from_secs(1));
    }
}
