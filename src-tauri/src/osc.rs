//! App-side IPC for the control bar in `mpv-config/scripts/aniwhale.lua`.
//!
//! * [`config_dir`]: the folder mpv is started with (`--config-dir`), so
//!   only the app's configuration is read, never the user's mpv.conf or a
//!   `portable_config` next to mpv.exe. A release build
//!   takes only the folder next to the program (or the one named by
//!   `ANIME_DESKTOP_MPV_CONFIG`), and only when every file the bar needs is
//!   there ([`REQUIRED`]); the source tree is a candidate in a development
//!   build alone. Without a folder, mpv is started with `--no-config` and
//!   its own OSC (`player::args`): nothing of the user's is read either way.
//! * [`push_state`]: what the bar shows that mpv does not know by itself —
//!   the episodes of the work (watched, playing, with a source), the next
//!   one, the danmaku (available, shown, loaded, how many), their style
//!   (the same setting 設定 → 彈幕 edits), the 超分辨率 choice — sent as one
//!   JSON message whenever any of it changes.
//! * [`Bar`]: what the bar asks for, received by the thread that follows
//!   mpv's IPC as `client-message`. That thread must not wait for anything.
//!   [`Request::parse`] checks names, argument counts and lengths. Style
//!   values are parsed later by the worker. Each accepted request goes
//!   on the play's own bounded queue ([`Queue`]: duplicate requests are
//!   folded where safe, more than [`QUEUE_CAPACITY`] pending or more
//!   than [`RATE_PER_SECOND`] accepted in a second are dropped), and one
//!   worker thread per play carries them out in order. Anything that starts
//!   a play goes through the usual flow (the media admission, the
//!   one-play-per-source rule, the leases, ending what plays now) in
//!   `media_cmds::play_local` / `play_cache_item`; what cannot be done is
//!   said on the video (mpv's OSD) instead of failing silently — with the
//!   `now` lock released before IPC. The follower closes the queue before
//!   ending the play and waits for the worker afterward.
//! * [`S_UPSCALE`]: the remembered 超分辨率 choice (off / standard / high);
//!   the shaders themselves are applied by the script.

use crate::media_cmds::{self, finished_file};
use crate::state::AppState;
use anime_core::danmaku::ass::Style;
use anime_core::gate;
use anime_core::media;
use anime_core::player;
use anime_core::store;
use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Setting: the 超分辨率 choice the owner made in the bar.
pub const S_UPSCALE: &str = "osc_upscale";
/// Its values; anything else is `off`.
pub const UPSCALE_MODES: [&str; 3] = ["off", "standard", "high"];

// ------------------------------------------------------------ the configuration folder (H2)

/// Environment variable naming the configuration folder to use (a
/// development setting: a release program run from `target\release`
/// without the folder next to it). It must be complete too.
pub const ENV_CONFIG_DIR: &str = "ANIME_DESKTOP_MPV_CONFIG";

/// The files the bar needs, relative to the folder. A folder missing any of
/// them is not used at all (half a bar — the script without its shaders, or
/// without its key bindings — is worse than mpv's own): `tools/build.ps1`
/// checks the same list before packaging.
pub const REQUIRED: [&str; 11] = [
    "scripts/aniwhale.lua",
    "mpv.conf",
    "input.conf",
    "shaders/anime4k/Anime4K_Clamp_Highlights.glsl",
    "shaders/anime4k/Anime4K_Restore_CNN_M.glsl",
    "shaders/anime4k/Anime4K_Restore_CNN_VL.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_M.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_VL.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_S.glsl",
    "shaders/anime4k/Anime4K_AutoDownscalePre_x2.glsl",
    "shaders/anime4k/Anime4K_AutoDownscalePre_x4.glsl",
];

/// The files of [`REQUIRED`] that `dir` lacks (none: the folder is complete).
pub fn missing_in(dir: &Path) -> Vec<&'static str> {
    REQUIRED.iter().copied().filter(|f| !dir.join(f).is_file()).collect()
}

/// Where the folder is looked for, in order: the one `ANIME_DESKTOP_MPV_CONFIG`
/// names (`env`), `mpv-config` next to the program (the installer puts it
/// there, like `mpv\mpv.exe`; a copied program takes the folder along), and
/// — in a development build only (`release` false) — the source tree's
/// `src-tauri/mpv-config`. A release build never reads the source tree
/// (review H2: the compile machine's work tree is not part of the program).
pub fn candidates(release: bool, env: Option<&str>, exe_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut c = vec![];
    if let Some(e) = env.filter(|e| !e.trim().is_empty()) {
        c.push(PathBuf::from(e));
    }
    if let Some(d) = exe_dir {
        c.push(d.join("mpv-config"));
    }
    if !release {
        c.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mpv-config"));
    }
    c
}

/// The first complete candidate.
pub fn resolve(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|d| missing_in(d).is_empty()).cloned()
}

/// The folder of the app's mpv configuration ([`candidates`], [`resolve`]),
/// decided once. `None` when no candidate holds every file the bar needs:
/// mpv then runs with its own OSC and `--no-config` (`player::args`), and
/// the reason is written to stderr once.
pub fn config_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf()));
        let env = std::env::var(ENV_CONFIG_DIR).ok();
        let cands = candidates(!cfg!(debug_assertions), env.as_deref(), exe_dir.as_deref());
        let found = resolve(&cands);
        if found.is_none() {
            let looked: Vec<String> = cands.iter().map(|d| format!("{}（缺 {}）", d.display(), missing_in(d).join("、"))).collect();
            eprintln!("找不到完整的 mpv-config：mpv 改用內建控制列，不讀使用者的 mpv 設定。找過：{}", looked.join("；"));
        }
        found
    })
    .clone()
}

// ------------------------------------------------------------ the state the bar is told

/// One episode as the bar's 選集 menu lists it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub ep: u32,
    pub watched: bool,
    pub playing: bool,
    /// something to play: a local file of this episode, or a cache item of it
    pub source: bool,
}

#[derive(Serialize, Debug, Clone, Default)]
pub struct Danmaku {
    /// the video has danmaku data (matched): the switch does something
    pub available: bool,
    pub enabled: bool,
    pub loaded: bool,
    pub state: String,
    pub shown: usize,
}

/// What the bar is told ([`push_state`]).
#[derive(Serialize, Debug, Clone)]
pub struct OscState {
    pub title: String,
    pub episode: Option<u32>,
    /// the episode 下一集 plays: the one after this with a source
    pub next: Option<u32>,
    pub episodes: Vec<Episode>,
    pub danmaku: Danmaku,
    pub style: Style,
    pub upscale: String,
}

/// The episodes of a work for the bar: 1 … the work's count (or the highest
/// episode anything knows), capped at [`MAX_EPISODE`], each with whether it was watched, plays now,
/// and has a source (a local file, or a cache item — finished or not).
/// Only numbers in the selectable range 1 … [`MAX_EPISODE`] extend the bar.
pub fn episodes_of(db: &anime_core::db::Db, work_id: i64, playing: Option<u32>) -> Result<Vec<Episode>> {
    let work = store::work(db, work_id)?;
    // The bar needs only membership. Leave source ordering and selection to play_episode.
    let mut query = db.conn.prepare(
        "SELECT f.episode FROM files f JOIN folders d ON d.id = f.folder_id
         WHERE d.work_id = ?1 AND f.episode BETWEEN 1 AND ?2
         UNION ALL
         SELECT episode FROM bt_items WHERE work_id = ?1 AND episode BETWEEN 1 AND ?2",
    )?;
    let mut sources = HashSet::new();
    for episode in query.query_map((work_id, MAX_EPISODE), |row| row.get::<_, u32>(0))? {
        sources.insert(episode?);
    }
    let watched = store::watched_episodes(db, work_id)?;
    // An out-of-range count or event must not size the whole menu.
    let n = sources.iter().chain(&watched).copied().chain(playing).chain(work.eps).filter(|&ep| ep <= MAX_EPISODE).max().unwrap_or(0);
    Ok((1..=n).map(|ep| Episode { ep, watched: watched.contains(&ep), playing: playing == Some(ep), source: sources.contains(&ep) }).collect())
}

/// The episode 下一集 plays: the one right after `current`, if it has a source.
pub fn next_of(episodes: &[Episode], current: Option<u32>) -> Option<u32> {
    let want = current?.checked_add(1)?;
    episodes.iter().find(|e| e.ep == want && e.source).map(|e| e.ep)
}

/// The remembered 超分辨率 choice.
pub fn upscale_of(db: &anime_core::db::Db) -> String {
    let v = db.setting(S_UPSCALE).ok().flatten().unwrap_or_default();
    if UPSCALE_MODES.contains(&v.as_str()) {
        v
    } else {
        "off".into()
    }
}

/// The bar's state for play `id`, if it still plays.
pub fn state_of(st: &AppState, id: u64) -> Option<OscState> {
    let now = st.now.lock().unwrap().clone().filter(|n| n.id == id)?;
    let db = st.db().ok()?;
    let episodes = now.work_id.and_then(|w| episodes_of(&db, w, now.episode).ok()).unwrap_or_default();
    let next = next_of(&episodes, now.episode);
    let style = db.setting(media::S_DANMAKU_STYLE).ok().flatten().and_then(|s| serde_json::from_str::<Style>(&s).ok()).unwrap_or_default().clamped();
    Some(OscState {
        title: now.title.clone(),
        episode: now.episode,
        next,
        episodes,
        danmaku: Danmaku { available: now.ass.is_some(), enabled: now.enabled, loaded: now.danmaku_loaded, state: now.danmaku.clone(), shown: now.shown },
        style,
        upscale: upscale_of(&db),
    })
}

/// The IPC pipe of play `id`, if it still plays. The `now` lock is taken
/// and released here: never held across an IPC call (review H1).
fn pipe_of(st: &AppState, id: u64) -> Option<String> {
    let g = st.now.lock().unwrap();
    g.as_ref().filter(|n| n.id == id).map(|n| n.pipe.clone())
}

/// Tell the bar of play `id` its state now (nothing if the play is over or
/// the bar cannot be reached; it asks again when it loads).
pub fn push_state(st: &AppState, id: u64) {
    let Some(pipe) = pipe_of(st, id) else { return };
    let Some(state) = state_of(st, id) else { return };
    if let Ok(json) = serde_json::to_string(&state) {
        let _ = player::script_message(&pipe, "aniwhale-state", &[&json]);
    }
}

/// A line on the video of play `id` (mpv's OSD), if it still plays. The
/// pipe is read under the `now` lock, the IPC call made without it.
pub(crate) fn say(st: &AppState, id: u64, text: &str) {
    if let Some(pipe) = pipe_of(st, id) {
        let _ = player::osd_message(&pipe, text);
    }
}

// ------------------------------------------------------------ what the bar asks for (H1)

/// The longest argument accepted in a message from the bar (an episode
/// number, a style key or value, an upscale mode: all short).
pub const MAX_ARG_LEN: usize = 64;
/// The highest episode number the bar may ask for.
pub const MAX_EPISODE: u32 = 9999;

/// One request of the bar, checked ([`Request::parse`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// the bar loaded (or a new file did): it wants the state
    Ready,
    Next,
    PlayEpisode(u32),
    DanmakuToggle,
    DanmakuStyle {
        key: String,
        value: String,
    },
    Upscale(String),
    Mini,
    /// a request of a known kind whose argument is wrong: answered on the
    /// video, through the same queue as everything else
    Refused(String),
}

impl Request {
    /// The request a `client-message` carries: `None` for anything that is
    /// not one of the bar's messages with exactly its arguments, each at
    /// most [`MAX_ARG_LEN`] bytes (dropped without a word — only the bar
    /// sends these, and the bar sends them right).
    pub fn parse(args: &[String]) -> Option<Request> {
        if args.is_empty() || args.len() > 3 || args.iter().any(|a| a.len() > MAX_ARG_LEN) {
            return None;
        }
        let arg = |i: usize| args[i].trim().to_string();
        Some(match (args[0].as_str(), args.len()) {
            ("aniwhale-ready", 1) => Request::Ready,
            ("aniwhale-next", 1) => Request::Next,
            ("aniwhale-play-episode", 2) => match arg(1).parse::<u32>() {
                Ok(ep) if (1..=MAX_EPISODE).contains(&ep) => Request::PlayEpisode(ep),
                _ => Request::Refused("不是集數".into()),
            },
            ("aniwhale-danmaku-toggle", 1) => Request::DanmakuToggle,
            ("aniwhale-danmaku-style", 3) => Request::DanmakuStyle { key: arg(1), value: arg(2) },
            ("aniwhale-upscale", 2) => {
                let mode = arg(1);
                if UPSCALE_MODES.contains(&mode.as_str()) {
                    Request::Upscale(mode)
                } else {
                    Request::Refused(format!("不認得的超分辨率選項：{mode}"))
                }
            }
            ("aniwhale-mini", 1) => Request::Mini,
            _ => return None,
        })
    }
}

/// How many requests may wait for one play's worker.
pub const QUEUE_CAPACITY: usize = 8;
/// How many requests one play accepts in a second (a duplicate folded into
/// a pending one costs nothing and does not count).
pub const RATE_PER_SECOND: usize = 20;

/// What [`Queue::push`] did with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admitted {
    /// not one of the bar's messages (or the play is over): dropped without a word
    Ignored,
    Queued,
    /// the same request is pending already: folded into it
    Duplicate,
    /// [`QUEUE_CAPACITY`] pending: dropped
    Full,
    /// [`RATE_PER_SECOND`] accepted this second: dropped
    TooMany,
}

/// The requests waiting for one play's worker, bounded in number and rate.
/// Fix 2 (review 2, H1): the play's end is a state of the queue itself
/// ([`Queue::closed`]), set and read under the one mutex that guards it, so
/// the worker's check and its wait are one step and no wake-up is lost.
#[derive(Debug)]
pub struct Queue {
    pending: VecDeque<Request>,
    window: Instant,
    in_window: usize,
    pub dropped: usize,
    /// the play is over: nothing more is taken, nothing pending is run
    pub closed: bool,
    /// the worker has left its loop (set by the worker, under the lock)
    worker_gone: bool,
}

impl Queue {
    pub fn new(now: Instant) -> Queue {
        Queue { pending: VecDeque::new(), window: now, in_window: 0, dropped: 0, closed: false, worker_gone: false }
    }

    /// The play is over: what still waits is forgotten with it, and nothing
    /// is taken from now on. The caller holds the lock and notifies after.
    pub fn close(&mut self) {
        self.closed = true;
        self.pending.clear();
    }

    pub fn push(&mut self, r: Request, now: Instant) -> Admitted {
        if self.closed {
            return Admitted::Ignored;
        }
        // A setting can return to an earlier value (high, off, high). Only
        // consecutive identical edits are redundant, even while the worker is busy.
        let duplicate = match &r {
            Request::Upscale(_) | Request::DanmakuStyle { .. } => self.pending.back() == Some(&r),
            _ => self.pending.contains(&r),
        };
        if duplicate {
            return Admitted::Duplicate;
        }
        if now.duration_since(self.window) >= Duration::from_secs(1) {
            self.window = now;
            self.in_window = 0;
        }
        if self.in_window >= RATE_PER_SECOND {
            self.dropped += 1;
            return Admitted::TooMany;
        }
        if self.pending.len() >= QUEUE_CAPACITY {
            self.dropped += 1;
            return Admitted::Full;
        }
        self.in_window += 1;
        self.pending.push_back(r);
        Admitted::Queued
    }

    pub fn pop(&mut self) -> Option<Request> {
        self.pending.pop_front()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.pending.len()
    }
}

/// How long a follower waits, once its play's end is done, for the bar's
/// worker to be gone ([`Bar::end`]). The request in hand may be waiting for
/// the media admission (5 s) and then talking to mpv (3 s a call); a worker
/// not gone by then is reported, and still ends by itself: the queue is
/// closed, and it checks that before every wait.
pub const WORKER_END_WAIT: Duration = Duration::from_secs(15);

/// The bar workers of one app (fix 2, review 2 H1): how many are alive, so
/// a play that ended can be seen to leave none behind; in a test, also what
/// a worker does right before it waits (with the queue's lock held), to pin
/// the order of a worker about to wait and a play that ends just then.
#[derive(Default)]
pub struct Workers {
    live: AtomicUsize,
    #[cfg(test)]
    admitting_episode: Mutex<Option<std::sync::mpsc::Sender<u64>>>,
    #[cfg(test)]
    before_wait: Mutex<Option<Arc<dyn Fn(u64) + Send + Sync>>>,
}

/// One live worker, counted while it runs.
struct Live<'a>(&'a Workers);

impl Drop for Live<'_> {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Workers {
    /// How many bar workers of this app run now.
    pub fn live(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    fn enter(&self) -> Live<'_> {
        self.live.fetch_add(1, Ordering::SeqCst);
        Live(self)
    }

    /// Signal once an episode request has left the queue and reached media admission.
    #[cfg(test)]
    pub fn next_episode_admission(&self) -> std::sync::mpsc::Receiver<u64> {
        let (tx, rx) = std::sync::mpsc::channel();
        *self.admitting_episode.lock().unwrap() = Some(tx);
        rx
    }

    /// What every worker of this app does right before it waits (the queue
    /// is empty and not closed; the lock is held): `f` gets the play's id.
    #[cfg(test)]
    pub fn before_wait(&self, f: impl Fn(u64) + Send + Sync + 'static) {
        *self.before_wait.lock().unwrap() = Some(Arc::new(f));
    }

    #[cfg(test)]
    fn about_to_wait(&self, id: u64) {
        let hook = self.before_wait.lock().unwrap().clone();
        if let Some(h) = hook {
            h(id);
        }
    }
}

struct BarInner {
    st: AppState,
    id: u64,
    /// the requests, and whether the play is over — one lock for both
    queue: Mutex<Queue>,
    wake: Condvar,
}

/// The bar of one play, held by the thread that follows its mpv: messages
/// go in through [`Bar::on_message`] (which never waits), one worker thread
/// carries them out in order. When the play is over the follower closes it
/// ([`Bar::close`]: the worker finishes what it has in hand and ends; what
/// still waited is forgotten with the play) and, once the play's end is
/// done, waits for the worker to be gone ([`Bar::end`]). Dropping it closes
/// it too.
pub struct Bar {
    inner: Arc<BarInner>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Bar {
    pub fn new(st: &AppState, id: u64) -> Bar {
        let inner = Arc::new(BarInner { st: st.clone(), id, queue: Mutex::new(Queue::new(Instant::now())), wake: Condvar::new() });
        let w = inner.clone();
        // a thread that cannot be made (the process is out of them) is no
        // panic on the follower: the bar then answers nothing for this play
        let worker = match std::thread::Builder::new().name(format!("osc-bar-{id}")).spawn(move || w.work()) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("控制列的工作執行緒開不起來（播放 {id}）：{e}");
                let mut q = inner.queue.lock().unwrap();
                q.close();
                q.worker_gone = true;
                None
            }
        };
        Bar { inner, worker }
    }

    /// A `client-message` of this play's mpv. Checked, queued, done.
    pub fn on_message(&self, args: &[String]) -> Admitted {
        let Some(r) = Request::parse(args) else { return Admitted::Ignored };
        let a = self.inner.queue.lock().unwrap().push(r, Instant::now());
        if a == Admitted::Queued {
            self.inner.wake.notify_one();
        }
        a
    }

    /// The play is over: closed under the queue's lock (what still waits is
    /// forgotten, nothing more is taken), then the worker is told. It ends
    /// once the request in hand, if any, is done. Called before the play's
    /// end runs (that end may be what the worker's own request waits for).
    pub fn close(&self) {
        self.inner.queue.lock().unwrap().close();
        self.inner.wake.notify_all();
    }

    /// [`close`](Bar::close), then wait at most `wait` for the worker to be
    /// gone; true when it is. Called once the play's end is done, so the
    /// worker's request in hand (a switch to another episode waits for this
    /// play's end) is not waited for in a circle.
    pub fn end(mut self, wait: Duration) -> bool {
        self.close();
        let gone = {
            let q = self.inner.queue.lock().unwrap();
            let (q, _) = self.inner.wake.wait_timeout_while(q, wait, |q| !q.worker_gone).unwrap();
            q.worker_gone
        };
        if gone {
            // the worker has left its loop: its thread ends now
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
        } else {
            eprintln!(
                "控制列的工作執行緒在播放 {} 結束後 {:?} 內還沒退出（手上的請求還在跑；做完就會退出。這個 app 現在有 {} 條）",
                self.inner.id,
                wait,
                self.inner.st.bar_workers.live()
            );
        }
        gone
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        self.close();
    }
}

/// The worker's leave: `worker_gone` set under the lock and the follower
/// told, however the worker's loop ends (a panic in a request included).
struct Leaving<'a>(&'a BarInner);

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.0.queue.lock().unwrap_or_else(|p| p.into_inner()).worker_gone = true;
        self.0.wake.notify_all();
    }
}

impl BarInner {
    fn work(&self) {
        let _live = self.st.bar_workers.enter();
        let _leaving = Leaving(self);
        loop {
            let r = {
                let q = self.queue.lock().unwrap();
                // check and wait in one step, under the lock a close takes:
                // a close before this sees the flag, a close after this
                // finds the worker waiting and wakes it — none falls between
                let mut q = self
                    .wake
                    .wait_while(q, |q| {
                        let must_wait = !q.closed && q.pending.is_empty();
                        #[cfg(test)]
                        if must_wait {
                            self.st.bar_workers.about_to_wait(self.id);
                        }
                        must_wait
                    })
                    .unwrap();
                match q.pop() {
                    Some(r) => r,
                    // closed (a close empties the queue): the play is over
                    None => return,
                }
            };
            run(&self.st, self.id, r);
        }
    }
}

/// Carry out one request of the bar of play `id`; what could not be done
/// is said on the video.
fn run(st: &AppState, id: u64, r: Request) {
    let result = match r {
        Request::Ready => {
            push_state(st, id);
            Ok(())
        }
        Request::Next => state_of(st, id).and_then(|s| s.next).context("沒有下一集，或下一集沒有來源").and_then(|next| play_episode(st, id, next)),
        Request::PlayEpisode(ep) => play_episode(st, id, ep),
        Request::DanmakuToggle => media_cmds::danmaku_toggle_of(st, id),
        Request::DanmakuStyle { key, value } => media_cmds::set_style_value_of(st, &key, &value).map(|_| ()),
        Request::Upscale(mode) => set_upscale(st, id, &mode),
        Request::Mini => {
            st.emit("show-mini", id);
            Ok(())
        }
        Request::Refused(text) => Err(anyhow!(text)),
    };
    if let Err(e) = result {
        say(st, id, &format!("{e:#}"));
    }
}

/// Remember the 超分辨率 choice (the script applied the shaders already).
/// Only the setting is written; refused while Trakt is written to, like
/// every change (the choice still holds for this play).
fn set_upscale(st: &AppState, id: u64, mode: &str) -> Result<()> {
    let db = st.db()?;
    gate::ensure_idle(&db)?;
    db.set_setting(S_UPSCALE, mode)?;
    push_state(st, id);
    Ok(())
}

/// Play episode `ep` of the work that play `id` is of, through the usual
/// flow: a local file of the episode first, else a cache item of it (a
/// finished one before an unfinished one, which needs BT). Under the media
/// admission like 播放 pressed on the page; whatever plays now ends first
/// (`switch_away`, inside the flow).
pub fn play_episode(st: &AppState, id: u64, ep: u32) -> Result<()> {
    let db = st.db()?;
    #[cfg(test)]
    if let Some(tx) = st.bar_workers.admitting_episode.lock().unwrap().take() {
        let _ = tx.send(id);
    }
    let _adm = gate::admit_media(&db, Duration::from_secs(5))?;
    // A page start can replace the originating play while this worker waits.
    let work_id = st.now.lock().unwrap().as_ref().filter(|n| n.id == id).and_then(|n| n.work_id).context("這次播放已經結束，或不知道是哪部作品")?;
    match episode_source(&db, &st.cache_root, work_id, ep)? {
        EpisodeSource::Local(id) => media_cmds::play_local(st, &db, id)?,
        EpisodeSource::Cache(id) => media_cmds::play_cache_item(st, &db, id)?,
    };
    // the page follows what plays now
    st.emit("now-playing", ());
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum EpisodeSource {
    Local(i64),
    Cache(i64),
}

fn episode_source(db: &anime_core::db::Db, cache_root: &Path, work_id: i64, ep: u32) -> Result<EpisodeSource> {
    if let Some(id) = store::first_file_id_for_episode(db, work_id, ep)? {
        return Ok(EpisodeSource::Local(id));
    }
    let items = media::bt_items_for_episode(db, work_id, ep)?;
    let item = items
        .iter()
        .find(|i| finished_file(cache_root, i).is_some())
        .or_else(|| items.iter().rev().find(|i| i.info_hash.is_some()))
        .or(items.first())
        .with_context(|| format!("第 {ep} 集沒有來源"))?;
    Ok(EpisodeSource::Cache(item.id))
}

#[cfg(test)]
mod episode_source_tests {
    use super::*;

    #[test]
    fn episode_source_prefers_the_first_local_path_across_folders() -> Result<()> {
        let db = anime_core::db::Db::open_in_memory()?;
        db.conn.execute_batch(
            "INSERT INTO works(id,uid,name,added_at,updated_at) VALUES (1,'local:1','Show','n','n'),(2,'local:2','Other','n','n');
             INSERT INTO folders(id,path,work_id,added_at) VALUES (1,'D:/a',1,'n'),(2,'D:/Z',1,'n'),(3,'D:/B',2,'n');
             INSERT INTO files(id,folder_id,path,size,episode,seen_at) VALUES
                (11,1,'D:/a/02.mkv',5,2,'n'),(12,2,'D:/Z/02.mkv',5,2,'n'),(13,3,'D:/B/02.mkv',5,2,'n'),
                (14,2,'D:/Z/01.mkv',5,1,'n'),(15,2,'D:/Z/00.mkv',5,NULL,'n');
             INSERT INTO bt_items(work_id,episode,site,title,source_url,dir,state,added_at,updated_at)
                VALUES (1,2,'site','Show 02','url','dir','new','n','n');",
        )?;
        let cache = tempfile::tempdir()?;
        assert_eq!(episode_source(&db, cache.path(), 1, 2)?, EpisodeSource::Local(12));
        assert_eq!(episode_source(&db, cache.path(), 2, 2)?, EpisodeSource::Local(13));
        assert_eq!(episode_source(&db, cache.path(), 1, 3).unwrap_err().to_string(), "第 3 集沒有來源");
        Ok(())
    }

    #[test]
    fn episode_source_uses_first_finished_then_last_hashed_then_first_item() -> Result<()> {
        let db = anime_core::db::Db::open_in_memory()?;
        let cache = tempfile::tempdir()?;
        let dir = cache.path().join("batch");
        std::fs::create_dir(&dir)?;
        db.conn.execute_batch(
            "INSERT INTO works(id,uid,name,added_at,updated_at) VALUES (1,'local:1','Show','n','n'),(2,'local:2','Other','n','n');
             INSERT INTO bt_items(id,work_id,episode,site,title,source_url,dir,state,added_at,updated_at) VALUES
                (1,2,2,'site','Other','other','dir','new','n','n'),(2,1,NULL,'site','Special','special','dir','new','n','n'),
                (3,NULL,2,'site','Unlinked','unlinked','dir','new','n','n'),(4,1,1,'site','Show 01','batch','dir','new','n','n'),
                (30,1,2,'site','Show 02','batch','dir','new','n','n'),(10,1,2,'site','Show 02','a','dir','new','n','n'),
                (20,1,2,'site','Show 02','b','dir','new','n','n'),(40,1,2,'site','Show 02','c','dir','new','n','n');",
        )?;
        let pick = || episode_source(&db, cache.path(), 1, 2);
        assert_eq!(media::bt_items_for_episode(&db, 1, 2)?.iter().map(|i| i.id).collect::<Vec<_>>(), [10, 20, 30, 40]);
        assert_eq!(pick()?, EpisodeSource::Cache(10));
        db.conn.execute(
            "UPDATE bt_items SET info_hash = printf('%040x', id), dir = ?1, file_name = id || '.mkv',
             state = 'complete', file_len = 2, have_bytes = 2 WHERE id IN (20,30)",
            [dir.to_string_lossy().as_ref()],
        )?;
        assert_eq!(pick()?, EpisodeSource::Cache(30), "missing files are not finished");
        std::fs::write(dir.join("20.mkv"), b"ab")?;
        std::fs::write(dir.join("30.mkv"), b"ab")?;
        assert_eq!(pick()?, EpisodeSource::Cache(20));
        std::fs::write(dir.join("20.mkv"), b"a")?;
        assert_eq!(pick()?, EpisodeSource::Cache(30));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configuration_folder_holds_the_bar() {
        let dir = resolve(&candidates(false, None, None)).expect("the source tree has mpv-config");
        for f in ["scripts/aniwhale.lua", "mpv.conf", "input.conf", "shaders/anime4k/Anime4K_Clamp_Highlights.glsl", "shaders/anime4k/LICENSE"] {
            assert!(dir.join(f).is_file(), "{f}");
        }
        // the script's name is the one the app addresses
        assert_eq!(player::OSC_SCRIPT, "aniwhale");
        // the shaders the script applies are all shipped, and all required
        let lua = std::fs::read_to_string(dir.join("scripts/aniwhale.lua")).unwrap();
        for name in [
            "Anime4K_Clamp_Highlights",
            "Anime4K_Restore_CNN_M",
            "Anime4K_Restore_CNN_VL",
            "Anime4K_Upscale_CNN_x2_M",
            "Anime4K_Upscale_CNN_x2_VL",
            "Anime4K_Upscale_CNN_x2_S",
            "Anime4K_AutoDownscalePre_x2",
            "Anime4K_AutoDownscalePre_x4",
        ] {
            assert!(lua.contains(name), "{name} in the script");
            assert!(dir.join("shaders/anime4k").join(format!("{name}.glsl")).is_file(), "{name} shipped");
            assert!(REQUIRED.contains(&format!("shaders/anime4k/{name}.glsl").as_str()), "{name} required");
        }
        assert!(missing_in(&dir).is_empty());
        // the keys the owner asked for
        let input = std::fs::read_to_string(dir.join("input.conf")).unwrap();
        for line in [
            "SPACE          cycle pause",
            "LEFT           seek -5",
            "RIGHT          seek 5",
            "UP             add volume 5",
            "DOWN           add volume -5",
            "f              cycle fullscreen",
            "d              script-message aniwhale-danmaku-toggle",
        ] {
            assert!(input.contains(line), "{line}");
        }
        let conf = std::fs::read_to_string(dir.join("mpv.conf")).unwrap();
        assert!(conf.contains("osc=no") && conf.contains("osd-bar=no"));
    }

    #[test]
    fn the_next_episode_is_the_one_after_with_a_source() {
        let eps = vec![
            Episode { ep: 1, watched: true, playing: false, source: true },
            Episode { ep: 2, watched: false, playing: true, source: true },
            Episode { ep: 3, watched: false, playing: false, source: true },
            Episode { ep: 4, watched: false, playing: false, source: false },
        ];
        assert_eq!(next_of(&eps, Some(2)), Some(3));
        assert_eq!(next_of(&eps, Some(3)), None, "episode 4 has no source");
        assert_eq!(next_of(&eps, Some(4)), None, "the last one");
        assert_eq!(next_of(&eps, None), None, "a file whose episode is unknown");
    }
}

#[cfg(test)]
mod episode_bar_tests {
    use super::*;
    use anime_core::model::EpisodeEvent;

    #[test]
    fn sources_are_per_work_and_duplicates_share_one_slot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = crate::testkit::app(dir.path());
        let db = st.db()?;
        db.conn.execute_batch(
            "INSERT INTO works(id,uid,name,eps,added_at,updated_at) VALUES (1,'local:1','One',2,'n','n'), (2,'local:2','Two',NULL,'n','n');
             INSERT INTO folders(id,path,work_id,added_at) VALUES (1,'a',1,'n'), (2,'b',2,'n'), (3,'c',1,'n');
             INSERT INTO files(folder_id,path,size,episode,seen_at) VALUES
                (1,'a/1',1,1,'n'), (3,'c/1',1,1,'n'), (3,'c/3',1,3,'n'), (1,'a/unknown',1,NULL,'n'), (2,'b/2',1,2,'n');
             INSERT INTO bt_items(work_id,episode,site,title,source_url,dir,state,added_at,updated_at) VALUES
                (1,1,'s','one','u1','d1','complete','n','n'), (1,4,'s','four','u2','d2','stopped','n','n'),
                (1,4,'s','four','u3','d3','running','n','n'), (1,NULL,'s','unknown','u4','d4','new','n','n'),
                (2,2,'s','two','u5','d5','complete','n','n');",
        )?;
        store::add_event(&db, 1, 1, EpisodeEvent::MarkWatched, None)?;
        store::add_event(&db, 2, 7, EpisodeEvent::MarkWatched, None)?;
        let mut expected = vec![
            Episode { ep: 1, watched: true, playing: false, source: true },
            Episode { ep: 2, watched: false, playing: false, source: false },
            Episode { ep: 3, watched: false, playing: true, source: true },
            Episode { ep: 4, watched: false, playing: false, source: true },
        ];
        assert_eq!(episodes_of(&db, 1, Some(3))?, expected);
        store::add_event(&db, 1, 5, EpisodeEvent::MarkWatched, None)?;
        expected[2].playing = false;
        expected.push(Episode { ep: 5, watched: true, playing: false, source: false });
        assert_eq!(episodes_of(&db, 1, None)?, expected);
        expected.push(Episode { ep: 6, watched: false, playing: true, source: false });
        assert_eq!(episodes_of(&db, 1, Some(6))?, expected);
        Ok(())
    }

    #[test]
    fn empty_declared_and_out_of_range_episodes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = crate::testkit::app(dir.path());
        let db = st.db()?;
        let work = store::upsert_work(&db, &store::NewWork { name: "One".into(), ..Default::default() })?;
        assert!(episodes_of(&db, work, None)?.is_empty());
        db.conn.execute("UPDATE works SET eps = ?1 WHERE id = ?2", (MAX_EPISODE, work))?;
        let episodes = episodes_of(&db, work, None)?;
        assert_eq!(episodes.len(), MAX_EPISODE as usize);
        assert_eq!(episodes.last(), Some(&Episode { ep: MAX_EPISODE, watched: false, playing: false, source: false }));

        db.conn.execute("UPDATE works SET eps = ?1 WHERE id = ?2", (u32::MAX, work))?;
        let folder = store::add_folder(&db, "a", Some(work))?;
        db.conn.execute("INSERT INTO files(folder_id,path,size,episode,seen_at) VALUES (?1,'a/1',1,1,'n'), (?1,'a/bad',1,-1,'n')", [folder])?;
        store::add_event(&db, work, u32::MAX, EpisodeEvent::MarkWatched, None)?;
        assert_eq!(episodes_of(&db, work, Some(u32::MAX))?, [Episode { ep: 1, watched: false, playing: false, source: true }]);
        Ok(())
    }
}
