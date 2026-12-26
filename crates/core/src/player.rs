//! mpv as the player: mpv draws video, its own OSC is the control bar,
//! subtitles (and danmaku) go through libass. We only start it, follow the
//! playback position over mpv's JSON IPC (a named pipe on Windows) and store
//! the position for resuming.
//!
//! Phase 3a (owner 2026-11-29): mpv draws inside the app's window. The app
//! makes a child window of its own ([`PlayRequest::wid`], see
//! `src-tauri/src/embed.rs`) and mpv is started with `--wid` on it: mpv's
//! window is then a child of that one and fills it (mpv follows the size of
//! the window it was given). mpv's own `fullscreen` cannot cover anything
//! when it is embedded, so the app follows that property instead and makes
//! its own window full-screen ([`Progress::fullscreen`]).
//!
//! Phase 3 OSC (owner 2026-11-29): the control bar is the app's own mpv
//! script (`src-tauri/mpv-config/scripts/aniwhale.lua`), loaded through
//! `--config-dir` on the folder shipped with the app
//! ([`PlayRequest::config_dir`]); mpv's own OSC is off and the user's mpv
//! configuration is not read. The bar asks the app to act (next episode,
//! an episode, the danmaku) with `script-message`, which arrives on the IPC
//! connection as a `client-message` ([`client_message`], [`follow_messages`]),
//! and the app tells the bar its state with [`script_message`].

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Saved position this close to the end (or ≥ 95 %) means "finished": start over.
pub const RESTART_TAIL_SEC: f64 = 30.0;
/// Rewind a little when resuming.
pub const RESUME_REWIND_SEC: f64 = 3.0;
/// Phase 3a: a position change bigger than this is a jump (a seek), not
/// playing, and adds nothing to the seconds watched. mpv reports `time-pos`
/// many times a second; even at 2× speed a step is well under a second.
pub const MAX_STEP_SEC: f64 = 5.0;

pub fn resume_position(position: Option<f64>, duration: Option<f64>, percent: Option<f64>) -> Option<f64> {
    let pos = position.filter(|p| *p > 5.0)?;
    if percent.is_some_and(|p| p >= 95.0) {
        return None;
    }
    if let Some(d) = duration.filter(|d| *d > 0.0) {
        if d - pos < RESTART_TAIL_SEC {
            return None;
        }
    }
    Some((pos - RESUME_REWIND_SEC).max(0.0))
}

/// Where the installer puts its own mpv: `mpv\mpv.exe` next to the app's
/// program (`bundle.resources`, see docs/installer-updater.md).
pub const BUNDLED_MPV: [&str; 2] = ["mpv", "mpv.exe"];

/// The installer's mpv next to the running program, if it is there.
pub fn bundled_mpv() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(BUNDLED_MPV[0]).join(BUNDLED_MPV[1])).filter(|p| p.is_file())
}

/// Look for mpv: the configured path, then the installer's own mpv, then
/// PATH, then common install folders.
pub fn find_mpv(configured: Option<&str>) -> Option<PathBuf> {
    find_mpv_with(configured, bundled_mpv())
}

/// [`find_mpv`] with the installer's mpv given (tests).
pub fn find_mpv_with(configured: Option<&str>, bundled: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(c) = configured.map(str::trim).filter(|c| !c.is_empty()) {
        let p = PathBuf::from(c);
        return p.is_file().then_some(p);
    }
    if let Some(b) = bundled.filter(|b| b.is_file()) {
        return Some(b);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("mpv.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let mut guesses = vec![];
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        guesses.push(PathBuf::from(&l).join("Programs").join("mpv").join("mpv.exe"));
        guesses.push(PathBuf::from(&l).join("mpv").join("mpv.exe"));
    }
    if let Some(h) = std::env::var_os("USERPROFILE") {
        guesses.push(PathBuf::from(h).join("scoop").join("apps").join("mpv").join("current").join("mpv.exe"));
    }
    guesses.push(PathBuf::from(r"C:\Program Files\mpv\mpv.exe"));
    guesses.into_iter().find(|p| p.is_file())
}

#[derive(Debug, Clone)]
pub struct PlayRequest {
    pub mpv: PathBuf,
    pub file: PathBuf,
    /// play this local stream (the BT server on 127.0.0.1) instead of `file`
    pub url: Option<String>,
    pub start: Option<f64>,
    pub title: String,
    /// extra args (tests use `--vo=null --ao=null --end=…`)
    pub extra_args: Vec<String>,
    /// a BT or cache play: the player ends with the app (R3-07)
    pub contain: bool,
    /// phase 3a: the window handle (HWND) mpv draws into, a child window of
    /// the app's (`--wid`); `None` = mpv's own window
    pub wid: Option<isize>,
    /// phase 3 OSC: the app's own mpv configuration folder (`--config-dir`:
    /// the control bar script, key bindings, the Anime4K shaders); `None` =
    /// mpv's own OSC and whatever configuration mpv finds by itself
    pub config_dir: Option<PathBuf>,
}

/// The name of the control bar script (`script-message-to` target).
pub const OSC_SCRIPT: &str = "aniwhale";

/// What the video says when the app's configuration folder is missing and
/// mpv's own OSC is the bar (review H2; `--osd-playing-msg`).
pub const NO_CONFIG_MSG: &str = "找不到 app 的播放控制列（mpv-config 資料夾），改用 mpv 內建控制列";

pub fn pipe_name() -> String {
    format!(r"\\.\pipe\anime-desktop-mpv-{}-{}", std::process::id(), crate::trakt::auth::random_token(6))
}

/// The command line (file always after `--` so a name starting with `-` is not an option).
pub fn args(req: &PlayRequest, pipe: &str) -> Vec<String> {
    let mut a = vec![
        "--force-window=yes".to_string(),
        "--keep-open=no".to_string(),
        "--idle=no".to_string(),
        "--save-position-on-quit=no".to_string(),
        format!("--input-ipc-server={pipe}"),
        format!("--title={}", req.title.replace(['\r', '\n'], " ")),
        // smooth danmaku (owner 2026-11-29, measured): decoding on
        // the GPU when it is safe (HEVC 10-bit no longer on the CPU), and the
        // output timed to the display, so the frames the `@danmaku` fps
        // filter adds land one per refresh ([`danmaku_smooth`])
        "--hwdec=auto-safe".to_string(),
        "--video-sync=display-resample".to_string(),
    ];
    match &req.config_dir {
        // phase 3 OSC: only the app's own configuration is read (its control
        // bar script, input.conf, shaders); mpv's OSC and seek bar are off
        Some(dir) => {
            a.push(format!("--config-dir={}", dir.display()));
            a.push("--osc=no".to_string());
            a.push("--osd-bar=no".to_string());
        }
        // phase 3 OSC fix 1 (review H2): the app's folder is missing — mpv
        // draws its own OSC, and still reads nothing of the user's: no
        // mpv.conf / input.conf of theirs (`--no-config` ignores every
        // configuration directory, MPV_HOME and portable_config included),
        // no scripts of theirs; the video says why the bar is the plain one
        None => {
            a.push("--no-config".to_string());
            a.push("--load-scripts=no".to_string());
            a.push("--osc=yes".to_string());
            a.push(format!("--osd-playing-msg={NO_CONFIG_MSG}"));
            a.push("--osd-playing-msg-duration=6000".to_string());
        }
    }
    if let Some(s) = req.start {
        a.push(format!("--start={s:.1}"));
    }
    if let Some(wid) = req.wid {
        // inside the app's window (phase 3a): mpv's window is a child of the
        // one given and fills it; the keyboard still reaches mpv when its
        // window is clicked (its own key bindings, OSC)
        a.push(format!("--wid={wid}"));
        a.push("--input-vo-keyboard=yes".to_string());
    }
    a.extend(req.extra_args.iter().cloned());
    a.push("--".into());
    a.push(target(req));
    a
}

/// What mpv opens: the stream URL or the file path.
pub fn target(req: &PlayRequest) -> String {
    req.url.clone().unwrap_or_else(|| req.file.to_string_lossy().to_string())
}

/// Only the app's own stream server is ever given to mpv as a URL.
pub fn is_local_stream(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| u.scheme() == "http" && u.host_str() == Some("127.0.0.1") && u.port().is_some())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub percent: Option<f64>,
    pub eof: bool,
    /// mpv went on to other media in the same window (a file dropped on it,
    /// a playlist): everything after that is not the file the app started,
    /// so only the progress from before is kept (review 3H8)
    #[serde(default)]
    pub switched: bool,
    /// phase 3a: seconds of the video actually played so far — the position
    /// moving forward while mpv was not paused and not seeking; a seek (a
    /// jump of more than [`MAX_STEP_SEC`], any change while it runs, and the
    /// step to where it landed) adds nothing, paused time adds nothing
    #[serde(default)]
    pub watched_sec: f64,
    /// mpv is paused (its `pause` property)
    #[serde(default)]
    pub paused: bool,
    /// mpv's `fullscreen` property, once reported (the app's window follows it)
    #[serde(default)]
    pub fullscreen: Option<bool>,
    /// mpv is seeking (its `seeking` property, or a `seek` event not yet
    /// followed by `playback-restart`): the next position is a jump
    #[serde(skip)]
    seeking: bool,
    /// a seek began and its landing was not reported yet. mpv reports the
    /// seek's target as `time-pos` while it seeks, and only after
    /// `playback-restart` the position it really landed on (a keyframe, up
    /// to [`MAX_STEP_SEC`] past a `seek 5`'s target): that first position
    /// after the seek is a new start, not a step played (dev §9 step 22:
    /// the right arrow's landings were counted)
    #[serde(skip)]
    landing: bool,
    /// the path mpv was started with; mpv's `path` property must say the same
    #[serde(skip)]
    expect_path: Option<String>,
    /// playlist entry of the started file, once mpv names it
    #[serde(skip)]
    entry: Option<i64>,
    /// that entry ended
    #[serde(skip)]
    ended: bool,
}

/// mpv's `path` is the string it was given; only slashes and (Windows)
/// letter case may differ.
fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_lowercase();
    a == b || norm(a) == norm(b)
}

impl Progress {
    /// Progress of the file at `path` (what [`spawn`] started).
    pub fn for_file(path: &str) -> Progress {
        Progress { expect_path: Some(path.to_string()), ..Progress::default() }
    }

    /// Percentage watched. mpv also reports `end-file` reason "eof" when it
    /// stops at `--end`, an A-B loop point or a profile's end position, so EOF
    /// alone is never trusted: it only rounds a near-complete position
    /// (≥ 95 %) up to 100. EOF without any reported position is "unknown"
    /// (None): no watched event, no Trakt diff (review H12).
    pub fn watched_percent(&self) -> Option<f64> {
        let p = self.percent.or_else(|| match (self.position, self.duration) {
            (Some(p), Some(d)) if d > 0.0 => Some((p / d * 100.0).clamp(0.0, 100.0)),
            _ => None,
        });
        match (p, self.eof) {
            (Some(p), true) if p >= 95.0 => Some(100.0),
            (Some(p), _) => Some(p),
            (None, _) => None,
        }
    }

    /// The started file is over: its entry ended or mpv went on to other
    /// media. Nothing after this is the app's file.
    pub fn is_over(&self) -> bool {
        self.ended || self.switched
    }

    /// Fold one IPC line into the state; returns true if something changed.
    /// Once mpv shows it went on to other media (another playlist entry
    /// starts or ends, a start after the end, a different `path`), the
    /// state is frozen at what the started file reached (review 3H8).
    pub fn apply_line(&mut self, line: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return false };
        if self.switched {
            return false;
        }
        let entry = v["playlist_entry_id"].as_i64();
        let other_entry = entry.is_some() && self.entry.is_some() && entry != self.entry;
        match v["event"].as_str() {
            Some("start-file") => {
                if self.ended || other_entry {
                    self.switched = true;
                } else {
                    self.entry = self.entry.or(entry);
                }
                self.switched
            }
            Some("property-change") if v["name"].as_str() == Some("path") => {
                let other = match (v["data"].as_str(), &self.expect_path) {
                    (Some(p), Some(want)) => !same_path(p, want),
                    _ => false,
                };
                self.switched = other;
                other
            }
            Some("property-change") => {
                let d = v["data"].as_f64();
                let b = v["data"].as_bool();
                match v["name"].as_str() {
                    Some("time-pos") if d.is_some() => {
                        // phase 3a: the seconds actually played (a small step
                        // forward while playing; never a seek or its landing,
                        // never while paused)
                        if let (Some(from), Some(to)) = (self.position, d) {
                            let step = to - from;
                            if !self.paused && !self.seeking && !self.landing && step > 0.0 && step <= MAX_STEP_SEC {
                                self.watched_sec += step;
                            }
                        }
                        if !self.seeking {
                            // the seek is over: this was where it landed
                            self.landing = false;
                        }
                        self.position = d;
                    }
                    Some("duration") if d.is_some() => self.duration = d,
                    Some("percent-pos") if d.is_some() => self.percent = d,
                    Some("pause") if b.is_some() => self.paused = b == Some(true),
                    Some("seeking") if b.is_some() => {
                        self.seeking = b == Some(true);
                        self.landing |= self.seeking;
                    }
                    Some("fullscreen") if b.is_some() => self.fullscreen = b,
                    _ => return false,
                }
                true
            }
            // a seek: the positions until it landed are jumps, whatever their size
            Some("seek") => {
                self.seeking = true;
                self.landing = true;
                false
            }
            Some("playback-restart") => {
                self.seeking = false;
                false
            }
            Some("end-file") => {
                if other_entry {
                    self.switched = true;
                    return true;
                }
                self.entry = self.entry.or(entry);
                self.ended = true;
                if v["reason"].as_str() == Some("eof") {
                    self.eof = true;
                }
                true
            }
            _ => false,
        }
    }
}

/// The mpv process the app started. Shared between the thread that follows
/// it and the end of the play, which can close it (review H07: a player
/// showing a cached file never outlives the lease on that file).
///
/// A contained player (review R3-07: BT and cache plays; since phase 3a
/// every play) runs in a Windows job object of its own that ends every
/// process in it when its last handle closes
/// (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). The handle is the app's alone
/// and stays open while the job may have live processes: when the app process ends —
/// closed, killed or crashed — Windows ends the player and anything it
/// started (a launcher's real mpv too).
///
/// Phase 3a fix 1 (review H4): the process is *created inside* the job —
/// `CreateProcessW` with the job in its `PROC_THREAD_ATTRIBUTE_JOB_LIST` —
/// not created first and assigned to the job after. There is no moment at
/// which the process exists outside the job, so an app that dies right
/// after creating it (a crash, a kill) leaves nothing behind: the job's last
/// handle goes with the app and Windows ends the process. It is still
/// created suspended and let run only once the app has seen it in the job;
/// one that is not there is ended before it ran, and nothing plays.
#[derive(Clone)]
pub struct Player(Arc<PlayerInner>);

struct PlayerInner {
    child: Mutex<Proc>,
    #[cfg(windows)]
    job: Option<job::Job>,
}

/// The player's process: one `std` started (a player with a window of its
/// own, not contained), or one created inside its job ([`job::Process`]).
enum Proc {
    Std(Child),
    #[cfg(windows)]
    InJob(job::Process),
}

impl Proc {
    fn id(&self) -> u32 {
        match self {
            Proc::Std(c) => c.id(),
            #[cfg(windows)]
            Proc::InJob(p) => p.id(),
        }
    }

    /// The process has ended (or cannot be asked, which counts as ended).
    fn exited(&mut self) -> bool {
        match self {
            Proc::Std(c) => !matches!(c.try_wait(), Ok(None)),
            #[cfg(windows)]
            Proc::InJob(p) => p.exited(),
        }
    }

    fn kill(&mut self) {
        match self {
            Proc::Std(c) => {
                let _ = c.kill();
            }
            #[cfg(windows)]
            Proc::InJob(p) => p.kill(),
        }
    }

    fn wait(&mut self) -> bool {
        match self {
            Proc::Std(c) => c.wait().is_ok(),
            #[cfg(windows)]
            Proc::InJob(p) => p.wait(),
        }
    }
}

/// Tests of review H4 (phase 3a fix 1): the app dies right here — the
/// player's process exists, suspended, and has not run — when this
/// variable names a file; the process id is written there first, so the
/// test can look for the process afterwards. Never set outside a test.
#[cfg(test)]
pub(crate) const DIE_IN_THE_GAP: &str = "ANIME_DESKTOP_TEST_DIE_IN_THE_GAP";

#[cfg(test)]
fn die_in_the_gap(pid: u32) {
    if let Some(p) = std::env::var_os(DIE_IN_THE_GAP) {
        let _ = std::fs::write(p, pid.to_string());
        std::process::exit(3);
    }
}

#[cfg(not(test))]
fn die_in_the_gap(_pid: u32) {}

impl Player {
    pub fn new(child: Child) -> Player {
        Player(Arc::new(PlayerInner {
            child: Mutex::new(Proc::Std(child)),
            #[cfg(windows)]
            job: None,
        }))
    }

    /// Start `cmd` inside a job object that ends with the app (see
    /// [`Player`]): the job first, the process created in it, suspended;
    /// it is let run only once seen in the job. One that cannot be made in
    /// a job is ended before it ran and nothing plays.
    pub fn spawn_contained(cmd: &mut Command) -> Result<Player> {
        #[cfg(windows)]
        {
            let job = job::Job::new().context("沒辦法讓播放器跟著 app 一起結束，這次不播放")?;
            let mut proc = job::Process::create_in(&job, cmd).context("啟動播放器失敗")?;
            // the moment the process exists it is in the job (H4); checked
            // before it runs: one that is not is ended, having never run
            if job.active() != Some(1) {
                proc.kill();
                proc.wait();
                bail!("播放器沒有進到 job object（不會跟著 app 一起結束），這次不播放");
            }
            die_in_the_gap(proc.id());
            if !proc.resume() {
                job.terminate();
                proc.wait();
                bail!("播放器沒有開始執行");
            }
            Ok(Player(Arc::new(PlayerInner { child: Mutex::new(Proc::InJob(proc)), job: Some(job) })))
        }
        #[cfg(not(windows))]
        Ok(Player::new(cmd.spawn().context("啟動播放器失敗")?))
    }

    fn child(&self) -> std::sync::MutexGuard<'_, Proc> {
        self.0.child.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn id(&self) -> u32 {
        self.child().id()
    }

    /// The player runs in a job object that ends it with the app.
    pub fn contained(&self) -> bool {
        #[cfg(windows)]
        return self.0.job.is_some();
        #[cfg(not(windows))]
        false
    }

    /// The process the app started has ended.
    pub fn exited(&self) -> bool {
        self.child().exited()
    }

    /// Every process of the player is gone (for a contained player: its
    /// whole job, so a launcher's real mpv too).
    pub fn gone(&self) -> bool {
        #[cfg(windows)]
        if let Some(j) = &self.0.job {
            return j.active() == Some(0);
        }
        self.exited()
    }

    /// Wait up to `wait` for the player to end by itself, then end it (it is
    /// this app's own child; a contained player's whole job). True only once
    /// every process of it is gone.
    pub fn close(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if self.gone() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        #[cfg(windows)]
        if let Some(j) = &self.0.job {
            j.terminate();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if self.gone() {
                    let _ = self.child().wait();
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            return false;
        }
        let mut c = self.child();
        c.kill();
        c.wait()
    }
}

/// A job object and a process created inside it (Windows; review R3-07 and
/// phase 3a fix 1, review H4).
#[cfg(windows)]
mod job {
    use anyhow::{bail, Result};
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    /// A job object handle. If a player could still be running, leave the
    /// handle to the OS at app exit so dropping a Player never kills it.
    pub struct Job(isize);

    impl Drop for Job {
        fn drop(&mut self) {
            if self.active() == Some(0) {
                // SAFETY: the last owner of a known-empty job.
                unsafe { CloseHandle(self.handle()) };
            }
        }
    }

    #[test]
    fn an_empty_job_releases_its_handle() {
        use windows_sys::Win32::System::JobObjects::OpenJobObjectW;
        let name = wide(OsStr::new(&format!("aniwhale-empty-job-{}", std::process::id())));
        // SAFETY: a unique, NUL-terminated name and default security.
        let h = unsafe { CreateJobObjectW(std::ptr::null(), name.as_ptr()) };
        assert!(!h.is_null());
        let job = Job(h as isize);
        assert_eq!(job.active(), Some(0));
        drop(job);
        // SAFETY: the name still lives. No process holds the empty job open.
        assert!(unsafe { OpenJobObjectW(0, 0, name.as_ptr()) }.is_null());
        assert_eq!(std::io::Error::last_os_error().kind(), std::io::ErrorKind::NotFound);
    }

    // SAFETY: a kernel handle, usable from any thread
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// A new, empty job that ends its processes when its last handle closes.
        pub fn new() -> Result<Job> {
            // SAFETY: plain Win32 calls on a handle made here
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    bail!("建立 job object 失敗：{}", std::io::Error::last_os_error());
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(h, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32) == 0 {
                    let e = std::io::Error::last_os_error();
                    CloseHandle(h);
                    bail!("設定 job object 失敗：{e}");
                }
                Ok(Job(h as isize))
            }
        }

        fn handle(&self) -> HANDLE {
            self.0 as HANDLE
        }

        /// How many processes run in the job (`None`: unknown).
        pub fn active(&self) -> Option<u32> {
            // SAFETY: our own job handle and a properly sized out struct
            unsafe {
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                let ok = QueryInformationJobObject(
                    self.handle(),
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut _,
                    std::mem::size_of_val(&info) as u32,
                    std::ptr::null_mut(),
                );
                (ok != 0).then_some(info.ActiveProcesses)
            }
        }

        /// End every process in the job.
        pub fn terminate(&self) {
            // SAFETY: our own job handle
            unsafe { TerminateJobObject(self.handle(), 1) };
        }
    }

    /// A process created inside a job: its handle, and its first thread's
    /// until it is let run.
    pub struct Process {
        process: isize,
        thread: isize,
        pid: u32,
    }

    // SAFETY: kernel handles, usable from any thread
    unsafe impl Send for Process {}
    unsafe impl Sync for Process {}

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: our own handles, closed once
            unsafe {
                CloseHandle(self.process as HANDLE);
                if self.thread != 0 {
                    CloseHandle(self.thread as HANDLE);
                }
            }
        }
    }

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain([0]).collect()
    }

    /// One argument as the C runtime reads it back (what `std::process::Command`
    /// does on Windows): quoted when it holds a space, a tab or nothing, a
    /// quote inside escaped, backslashes before a quote doubled.
    fn append_arg(out: &mut Vec<u16>, arg: &OsStr, force_quotes: bool) {
        let (quote, backslash) = ('"' as u16, '\\' as u16);
        let chars: Vec<u16> = arg.encode_wide().collect();
        let quoted = force_quotes || chars.is_empty() || chars.iter().any(|&c| c == ' ' as u16 || c == '\t' as u16);
        if quoted {
            out.push(quote);
        }
        let mut backslashes = 0usize;
        for &c in &chars {
            if c == backslash {
                backslashes += 1;
            } else {
                if c == quote {
                    // n + 1 more backslashes: 2n + 1 before a quote inside
                    out.extend(std::iter::repeat_n(backslash, backslashes + 1));
                }
                backslashes = 0;
            }
            out.push(c);
        }
        if quoted {
            // n more backslashes: 2n before the closing quote
            out.extend(std::iter::repeat_n(backslash, backslashes));
            out.push(quote);
        }
    }

    /// The program as `CreateProcessW`'s `lpApplicationName` (NH1): the
    /// program itself when it is a path (it has a folder part: the resolved
    /// mpv, `\\?\` or not); none for a bare name, which Windows finds from
    /// the command line as before.
    pub(crate) fn application_name(program: &OsStr) -> Option<&OsStr> {
        let p = std::path::Path::new(program);
        p.parent().filter(|d| !d.as_os_str().is_empty()).map(|_| program)
    }

    /// The command line for `CreateProcessW`: the program (always quoted)
    /// and every argument, NUL-terminated.
    pub(crate) fn command_line<'a>(program: &OsStr, args: impl Iterator<Item = &'a OsStr>) -> Vec<u16> {
        let mut out = vec![];
        append_arg(&mut out, program, true);
        for a in args {
            out.push(' ' as u16);
            append_arg(&mut out, a, false);
        }
        out.push(0);
        out
    }

    /// `NUL`, inheritable: the player's standard input, output and error
    /// (what `Stdio::null()` gives).
    unsafe fn open_nul() -> Result<HANDLE> {
        let name = wide(OsStr::new("NUL"));
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: 1 };
        // SAFETY: a plain call with a NUL-terminated name and a filled-in struct
        let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, OPEN_EXISTING, 0, std::ptr::null_mut()) };
        if h == INVALID_HANDLE_VALUE {
            bail!("開 NUL 失敗：{}", std::io::Error::last_os_error());
        }
        Ok(h)
    }

    impl Process {
        /// Create `cmd`'s process inside `job` (`PROC_THREAD_ATTRIBUTE_JOB_LIST`),
        /// suspended, with no console window, NUL for its standard handles,
        /// the app's own environment and `cmd`'s working folder if it set one.
        /// `cmd`'s own environment changes and stdio settings are not carried
        /// over (the app sets none for a player).
        ///
        /// Phase 3a fix 2 (review 2, NH1): a program given as a path (the
        /// resolved mpv) is the `lpApplicationName`, so Windows runs that file
        /// and never has to find it in the command line — a command line's
        /// program is cut at `MAX_PATH`, and a valid `\\?\` path to mpv longer
        /// than that failed with error 206. The command line still starts with
        /// the quoted program (argv[0]). A bare name (`cmd`, tests) is left for
        /// Windows to find.
        pub fn create_in(job: &Job, cmd: &std::process::Command) -> Result<Process> {
            anyhow::ensure!(cmd.get_envs().next().is_none(), "the player is started with the app's own environment");
            let mut line = command_line(cmd.get_program(), cmd.get_args());
            let app: Option<Vec<u16>> = application_name(cmd.get_program()).map(wide);
            let cwd: Option<Vec<u16>> = cmd.get_current_dir().map(|d| wide(d.as_os_str()));
            // SAFETY: Win32 calls on handles and buffers owned here; every
            // handle made here is closed, the attribute list deleted
            unsafe {
                let nul = open_nul()?;
                let mut size = 0usize;
                // asked for the size first (this call fails by design)
                InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
                let mut buf = vec![0u8; size.max(1)];
                let list = buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
                if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                    let e = std::io::Error::last_os_error();
                    CloseHandle(nul);
                    bail!("準備程序屬性失敗：{e}");
                }
                let mut job_handle: HANDLE = job.handle();
                if UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                    &mut job_handle as *mut HANDLE as *const c_void,
                    std::mem::size_of::<HANDLE>(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0
                {
                    let e = std::io::Error::last_os_error();
                    DeleteProcThreadAttributeList(list);
                    CloseHandle(nul);
                    bail!("把 job object 交給程序建立失敗：{e}");
                }
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                si.StartupInfo.hStdInput = nul;
                si.StartupInfo.hStdOutput = nul;
                si.StartupInfo.hStdError = nul;
                si.lpAttributeList = list;
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
                let ok = CreateProcessW(
                    app.as_ref().map(|a| a.as_ptr()).unwrap_or(std::ptr::null()),
                    line.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    flags,
                    std::ptr::null(),
                    cwd.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
                    &si.StartupInfo,
                    &mut pi,
                );
                let e = std::io::Error::last_os_error();
                DeleteProcThreadAttributeList(list);
                CloseHandle(nul);
                if ok == 0 {
                    bail!("{}：{e}", cmd.get_program().to_string_lossy());
                }
                Ok(Process { process: pi.hProcess as isize, thread: pi.hThread as isize, pid: pi.dwProcessId })
            }
        }

        pub fn id(&self) -> u32 {
            self.pid
        }

        /// Let the process (created suspended) run. True if it did.
        pub fn resume(&mut self) -> bool {
            if self.thread == 0 {
                return true;
            }
            // SAFETY: our own thread handle, closed here once
            unsafe {
                let ok = ResumeThread(self.thread as HANDLE) != u32::MAX;
                CloseHandle(self.thread as HANDLE);
                self.thread = 0;
                ok
            }
        }

        /// The process has ended (or cannot be asked).
        pub fn exited(&self) -> bool {
            // SAFETY: our own process handle
            unsafe { WaitForSingleObject(self.process as HANDLE, 0) != WAIT_TIMEOUT }
        }

        pub fn kill(&self) {
            // SAFETY: our own process handle
            unsafe { TerminateProcess(self.process as HANDLE, 1) };
        }

        /// Wait for the process to end. True once it has.
        pub fn wait(&self) -> bool {
            // SAFETY: our own process handle
            unsafe { WaitForSingleObject(self.process as HANDLE, INFINITE) == WAIT_OBJECT_0 }
        }
    }
}

pub struct Session {
    pub player: Player,
    pub pipe: String,
    /// the file mpv was started with
    pub file: String,
}

pub fn spawn(req: &PlayRequest) -> Result<Session> {
    if !req.mpv.is_file() {
        bail!("找不到 mpv：{}（設定頁可以指定 mpv.exe）", req.mpv.display());
    }
    match &req.url {
        Some(u) if !is_local_stream(u) => bail!("只播放本機的串流"),
        Some(_) => {}
        None if !req.file.is_file() => bail!("找不到檔案：{}", req.file.display()),
        None => {}
    }
    let pipe = pipe_name();
    let mut cmd = Command::new(&req.mpv);
    cmd.args(args(req, &pipe)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // a BT or cache player ends with the app (R3-07)
    let player = if req.contain {
        Player::spawn_contained(&mut cmd).with_context(|| format!("啟動 mpv 失敗：{}", req.mpv.display()))?
    } else {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW); // no console; mpv still opens its video window
        }
        Player::new(cmd.spawn().with_context(|| format!("啟動 mpv 失敗：{}", req.mpv.display()))?)
    };
    Ok(Session { player, pipe, file: target(req) })
}

fn open_pipe(pipe: &str, player: &Player, timeout: Duration) -> Result<std::fs::File> {
    let deadline = Instant::now() + timeout;
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(pipe) {
            Ok(f) => return Ok(f),
            Err(e) => {
                if player.exited() {
                    bail!("mpv 在連上 IPC 前就結束了");
                }
                if Instant::now() > deadline {
                    bail!("連不上 mpv IPC（{e}）");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Follow playback until the file the app started is over: its playlist
/// entry ended, mpv went on to other media in the same window, the IPC
/// connection could not be made or broke, or mpv exited. Returns at once
/// then, even if the mpv window stays open with something else (review H02:
/// a BT torrent must stop when its episode stops, not when mpv quits), and
/// never waits for the player process.
/// `on_tick` is called at most every `tick` with the latest progress. It
/// must not wait for anything (the app writes the play journal, never
/// SQLite): the end is noticed only between two calls. The final progress
/// is what this returns; it is not given to `on_tick` (fix 2, H02: the
/// caller stops seeding first, then keeps it).
pub fn follow(s: &Session, tick: Duration, on_tick: impl FnMut(&Progress)) -> Result<Progress> {
    follow_all(s, tick, Duration::from_secs(15), on_tick, |_| {})
}

/// [`follow`], waiting at most `ipc_timeout` for mpv's IPC to come up.
pub fn follow_with(s: &Session, tick: Duration, ipc_timeout: Duration, on_tick: impl FnMut(&Progress)) -> Result<Progress> {
    follow_all(s, tick, ipc_timeout, on_tick, |_| {})
}

/// [`follow`], and every `client-message` mpv's scripts broadcast
/// (`script-message …`, phase 3 OSC: the control bar asking the app to act)
/// given to `on_message` with its arguments. Like `on_tick`, it must not
/// wait for anything: the bar's requests are carried out on other threads.
pub fn follow_messages(s: &Session, tick: Duration, on_tick: impl FnMut(&Progress), on_message: impl FnMut(&[String])) -> Result<Progress> {
    follow_all(s, tick, Duration::from_secs(15), on_tick, on_message)
}

/// The arguments of a `client-message` event line (what a script sent with
/// `script-message`), `None` for any other line.
pub fn client_message(line: &str) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["event"].as_str() != Some("client-message") {
        return None;
    }
    Some(v["args"].as_array()?.iter().filter_map(|a| a.as_str().map(String::from)).collect())
}

/// [`follow_with`] and [`follow_messages`] in one.
pub fn follow_all(s: &Session, tick: Duration, ipc_timeout: Duration, mut on_tick: impl FnMut(&Progress), mut on_message: impl FnMut(&[String])) -> Result<Progress> {
    let mut progress = Progress::for_file(&s.file);
    let pipe = open_pipe(&s.pipe, &s.player, ipc_timeout)?;
    {
        let mut w = pipe.try_clone()?;
        // `path` first: mpv answers each with the current value. `pause`,
        // `seeking` and `fullscreen` (phase 3a): the seconds watched, and
        // the app's window following mpv's full-screen switch
        for (i, prop) in ["path", "time-pos", "duration", "percent-pos", "pause", "seeking", "fullscreen"].iter().enumerate() {
            writeln!(w, r#"{{"command":["observe_property",{},"{}"]}}"#, i + 1, prop)?;
        }
        w.flush()?;
    }
    let mut last = Instant::now() - tick;
    for line in BufReader::new(pipe).lines() {
        let Ok(line) = line else { break };
        if let Some(args) = client_message(&line) {
            on_message(&args);
            continue;
        }
        let changed = progress.apply_line(&line);
        if progress.is_over() {
            break;
        }
        if changed && last.elapsed() >= tick {
            on_tick(&progress);
            last = Instant::now();
        }
    }
    Ok(progress)
}

// ------------------------------------------------------------ commands while playing

/// The request id every [`ipc_command`] uses (one command per connection).
const IPC_REQUEST_ID: i64 = 4242;
/// More than this much of answer without the one awaited: mpv is not
/// answering sensibly, the connection is dropped.
const IPC_MAX_ANSWER: usize = 1 << 20;

/// Send one command to a playing mpv over a fresh IPC connection (mpv's
/// pipe takes several clients; the one [`follow`] reads is left alone) and
/// wait for its answer, at most `timeout`.
///
/// Phase 3 OSC fix 1 (review H1): this runs on the caller's thread, with
/// overlapped I/O ([`ipc::Conn`]). When the time is up, the pending read is
/// cancelled and the connection closed before this returns: a thread was
/// spawned per command before, and one whose mpv did not answer stayed
/// behind reading the pipe, its handle open, for as long as mpv lived.
pub fn ipc_command(pipe: &str, command: Value, timeout: Duration) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    let conn = ipc::Conn::open(pipe, deadline).context("mpv 已經關了")?;
    let line = format!("{}\n", serde_json::json!({"command": command, "request_id": IPC_REQUEST_ID}));
    conn.write_all(line.as_bytes(), deadline)?;
    read_answer(deadline, |chunk| conn.read(chunk, deadline))
}

fn read_answer(deadline: Instant, mut read: impl FnMut(&mut [u8]) -> Result<usize>) -> Result<Value> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut remaining = IPC_MAX_ANSWER;
    loop {
        if Instant::now() >= deadline {
            bail!("mpv 沒有回應");
        }
        if remaining == 0 {
            bail!("mpv 的回應太長");
        }
        let limit = remaining.min(chunk.len());
        let n = read(&mut chunk[..limit])?;
        if n == 0 || Instant::now() >= deadline {
            bail!("mpv 沒有回應");
        }
        remaining -= n;
        for part in chunk[..n].split_inclusive(|&b| b == b'\n') {
            buf.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let line = serde_json::from_slice::<Value>(&buf);
            buf.clear();
            let Ok(v) = line else { continue };
            if v["request_id"].as_i64() == Some(IPC_REQUEST_ID) {
                if v["error"].as_str() == Some("success") {
                    return Ok(v["data"].clone());
                }
                bail!("mpv：{}", v["error"].as_str().unwrap_or("?"));
            }
        }
    }
}

/// One IPC connection to mpv whose every read and write gives up at a
/// deadline (review H1). On Windows the pipe is opened for overlapped I/O:
/// an operation that is not done by the deadline is cancelled
/// (`CancelIoEx`) and waited out before the buffers go, and the handle is
/// closed with the connection — no thread, nothing left reading.
#[cfg(windows)]
pub mod ipc {
    use super::{bail, Context, Instant, Result};
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING};
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    pub struct Conn {
        file: HANDLE,
        event: HANDLE,
    }

    // SAFETY: two kernel handles owned here, used from one thread at a time
    unsafe impl Send for Conn {}

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
    }

    fn millis_until(deadline: Instant) -> u32 {
        deadline.saturating_duration_since(Instant::now()).as_millis().min(u32::MAX as u128 - 1) as u32
    }

    impl Conn {
        /// Connect to `pipe`; a pipe whose instances are all busy is waited
        /// for until `deadline` (mpv makes a new instance per client).
        pub fn open(pipe: &str, deadline: Instant) -> Result<Conn> {
            let name = wide(pipe);
            loop {
                // SAFETY: plain Win32 calls on a NUL-terminated name
                let file = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
                if file != INVALID_HANDLE_VALUE {
                    // SAFETY: a manual-reset event of our own
                    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
                    if event.is_null() {
                        let e = std::io::Error::last_os_error();
                        // SAFETY: our own handle, closed once
                        unsafe { CloseHandle(file) };
                        bail!("{e}");
                    }
                    return Ok(Conn { file, event });
                }
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_PIPE_BUSY as i32) || Instant::now() >= deadline {
                    return Err(e).context(format!("連不上 {pipe}"));
                }
                // SAFETY: plain call; waits for an instance or the time given
                unsafe { WaitNamedPipeW(name.as_ptr(), millis_until(deadline).max(1)) };
            }
        }

        /// One overlapped operation started by `start`, waited for until
        /// `deadline`; cancelled and waited out if the time is up.
        fn io(&self, deadline: Instant, start: impl FnOnce(*mut OVERLAPPED) -> i32) -> Result<usize> {
            // SAFETY: the OVERLAPPED lives on this stack frame for the whole
            // operation: a pending one is cancelled and waited for below
            // before this returns, so the kernel never writes to a gone frame
            unsafe {
                let mut ov: OVERLAPPED = std::mem::zeroed();
                ov.hEvent = self.event;
                // (ReadFile / WriteFile reset the event themselves when they
                // start an overlapped operation; made sure of here)
                ResetEvent(self.event);
                let ok = start(&mut ov);
                if ok == 0 {
                    let e = GetLastError();
                    if e == ERROR_BROKEN_PIPE {
                        bail!("mpv 已經關了");
                    }
                    if e != ERROR_IO_PENDING && e != ERROR_MORE_DATA {
                        bail!("{}", std::io::Error::from_raw_os_error(e as i32));
                    }
                }
                if WaitForSingleObject(self.event, millis_until(deadline)) != WAIT_OBJECT_0 {
                    CancelIoEx(self.file, &ov);
                    let mut n = 0u32;
                    // the cancelled (or just finished) operation is waited out
                    GetOverlappedResult(self.file, &ov, &mut n, 1);
                    bail!("mpv 沒有回應");
                }
                let mut n = 0u32;
                if GetOverlappedResult(self.file, &ov, &mut n, 0) == 0 {
                    let e = GetLastError();
                    if e == ERROR_BROKEN_PIPE {
                        bail!("mpv 已經關了");
                    }
                    if e != ERROR_MORE_DATA {
                        bail!("{}", std::io::Error::from_raw_os_error(e as i32));
                    }
                }
                Ok(n as usize)
            }
        }

        pub fn write_all(&self, mut buf: &[u8], deadline: Instant) -> Result<()> {
            while !buf.is_empty() {
                let len = buf.len().min(u32::MAX as usize) as u32;
                let ptr = buf.as_ptr();
                // SAFETY: `buf` outlives the operation (see `io`)
                let n = self.io(deadline, |ov| unsafe { WriteFile(self.file, ptr, len, std::ptr::null_mut(), ov) })?;
                if n == 0 {
                    bail!("mpv 已經關了");
                }
                buf = &buf[n.min(buf.len())..];
            }
            Ok(())
        }

        /// Some bytes (0 at the end of the stream).
        pub fn read(&self, buf: &mut [u8], deadline: Instant) -> Result<usize> {
            let len = buf.len().min(u32::MAX as usize) as u32;
            let ptr = buf.as_mut_ptr();
            // SAFETY: `buf` outlives the operation (see `io`)
            self.io(deadline, |ov| unsafe { ReadFile(self.file, ptr, len, std::ptr::null_mut(), ov) })
        }
    }

    impl Drop for Conn {
        fn drop(&mut self) {
            // SAFETY: our own handles, closed once; nothing is pending (every
            // operation is finished or cancelled and waited out in `io`)
            unsafe {
                CloseHandle(self.file);
                CloseHandle(self.event);
            }
        }
    }
}

/// Not Windows: the app does not run here (mpv's IPC is a named pipe), but
/// the crate builds — a plain blocking connection with a deadline checked
/// between operations.
#[cfg(not(windows))]
pub mod ipc {
    use super::{bail, Instant, Result};
    use std::io::{Read, Write};

    pub struct Conn(std::fs::File);

    impl Conn {
        pub fn open(pipe: &str, _deadline: Instant) -> Result<Conn> {
            Ok(Conn(std::fs::OpenOptions::new().read(true).write(true).open(pipe)?))
        }
        pub fn write_all(&self, buf: &[u8], _deadline: Instant) -> Result<()> {
            (&self.0).write_all(buf)?;
            Ok(())
        }
        pub fn read(&self, buf: &mut [u8], deadline: Instant) -> Result<usize> {
            if Instant::now() >= deadline {
                bail!("mpv 沒有回應");
            }
            Ok((&self.0).read(buf)?)
        }
    }
}

/// Phase 3 OSC: tell the control bar script something (`script-message-to
/// aniwhale <name> <args…>`); a bar that is not loaded (yet) gets nothing,
/// which is not an error here (it asks again when it is).
pub fn script_message(pipe: &str, name: &str, args: &[&str]) -> Result<()> {
    let mut cmd = vec![Value::from("script-message-to"), Value::from(OSC_SCRIPT), Value::from(name)];
    cmd.extend(args.iter().map(|a| Value::from(*a)));
    ipc_command(pipe, Value::Array(cmd), Duration::from_secs(3)).map(|_| ())
}

/// A line of text on the video for a few seconds (mpv's OSD).
pub fn osd_message(pipe: &str, text: &str) -> Result<()> {
    ipc_command(pipe, serde_json::json!(["show-text", text, 3000]), Duration::from_secs(3)).map(|_| ())
}

/// The danmaku track's delay: the source's own shift plus the owner's offset.
pub fn danmaku_delay(shift: f64, offset: f64) -> f64 {
    ((shift + offset) * 100.0).round() / 100.0
}

/// Commands that show an ASS file as the secondary subtitle with its own
/// styling (the video's subtitles stay the primary ones).
pub fn danmaku_setup_commands(track_id: i64, delay: f64, visible: bool) -> Vec<Value> {
    vec![
        serde_json::json!(["set_property", "secondary-sub-ass-override", "no"]),
        serde_json::json!(["set_property", "secondary-sid", track_id]),
        serde_json::json!(["set_property", "secondary-sub-delay", delay]),
        serde_json::json!(["set_property", "secondary-sub-visibility", visible]),
    ]
}

/// Every track mpv gave an external subtitle file (loaded more than once).
pub fn external_tracks(track_list: &Value, path: &str) -> Vec<i64> {
    track_list
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["type"].as_str() == Some("sub") && t["external-filename"].as_str().is_some_and(|ext| same_path(ext, path)))
        .filter_map(|t| t["id"].as_i64())
        .collect()
}

/// The track mpv gave an external subtitle file.
pub fn find_external_track(track_list: &Value, path: &str) -> Option<i64> {
    track_list.as_array()?.iter().rev().find_map(|t| {
        let ext = t["external-filename"].as_str()?;
        (t["type"].as_str() == Some("sub") && same_path(ext, path)).then(|| t["id"].as_i64()).flatten()
    })
}

/// Load danmaku into a playing mpv: hide the secondary subtitle first, drop
/// a track of the same file loaded before (phase 3 OSC: the style changed,
/// the file was rendered again), add the ASS file without selecting it,
/// then make it the secondary subtitle. Returns the track id. (The app only
/// loads danmaku while both switches are on, review M04.)
pub fn danmaku_load(pipe: &str, ass: &std::path::Path, delay: f64, visible: bool) -> Result<i64> {
    wait_loaded(pipe, Duration::from_secs(90))?;
    danmaku_load_ready(pipe, ass, delay, visible)
}

/// Load after the caller has already waited for mpv, without retrying a
/// lost connection while the app holds its media admission.
pub fn danmaku_load_ready(pipe: &str, ass: &std::path::Path, delay: f64, visible: bool) -> Result<i64> {
    let t = Duration::from_secs(5);
    let path = ass.to_string_lossy().to_string();
    ipc_command(pipe, serde_json::json!(["set_property", "secondary-sub-visibility", false]), t)?;
    if let Ok(tracks) = ipc_command(pipe, serde_json::json!(["get_property", "track-list"]), t) {
        for id in external_tracks(&tracks, &path) {
            let _ = ipc_command(pipe, serde_json::json!(["sub-remove", id]), t);
        }
    }
    ipc_command(pipe, serde_json::json!(["sub-add", path, "auto", "彈幕"]), t)?;
    let tracks = ipc_command(pipe, serde_json::json!(["get_property", "track-list"]), t)?;
    let id = find_external_track(&tracks, &path).context("mpv 沒有載入彈幕檔")?;
    // mpv may have picked it as the main subtitle (a video without its own)
    if ipc_command(pipe, serde_json::json!(["get_property", "sid"]), t).ok().and_then(|v| v.as_i64()) == Some(id) {
        let _ = ipc_command(pipe, serde_json::json!(["set_property", "sid", "no"]), t);
    }
    for c in danmaku_setup_commands(id, delay, visible) {
        ipc_command(pipe, c, t)?;
    }
    // smooth movement while they show; a filter that cannot be added leaves
    // the danmaku as they were (in steps), never unloaded
    let _ = danmaku_smooth(pipe, visible);
    Ok(id)
}

/// Wait until mpv has opened the file (a BT stream may take a while): an
/// external subtitle can only be added then.
pub fn wait_loaded(pipe: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(v) = ipc_command(pipe, serde_json::json!(["get_property", "track-list"]), Duration::from_secs(3)) {
            if v.as_array().is_some_and(|a| a.iter().any(|t| matches!(t["type"].as_str(), Some("video" | "audio")))) {
                return Ok(());
            }
        }
        if Instant::now() > deadline {
            bail!("mpv 還沒開始播放，彈幕晚點再載入");
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

pub fn danmaku_set_delay(pipe: &str, delay: f64) -> Result<()> {
    ipc_command(pipe, serde_json::json!(["set_property", "secondary-sub-delay", delay]), Duration::from_secs(3)).map(|_| ())
}

pub fn danmaku_set_visible(pipe: &str, on: bool) -> Result<()> {
    ipc_command(pipe, serde_json::json!(["set_property", "secondary-sub-visibility", on]), Duration::from_secs(3))?;
    // the fps filter only while danmaku show (no work for nothing)
    let _ = danmaku_smooth(pipe, on);
    Ok(())
}

// ------------------------------------------------------------ smooth danmaku

/// The label of the app's fps filter in mpv's `vf` list.
pub const SMOOTH_LABEL: &str = "danmaku";
/// The refresh rate assumed when mpv does not know the display's.
pub const FALLBACK_DISPLAY_FPS: f64 = 60.0;
/// How far above the refresh rate the target may be: display-resample
/// stretches playback by about 1 % at most, more would drop frames.
const ABOVE_DISPLAY: f64 = 1.01;

/// Why danmaku moved in steps (owner 2026-11-29, measured): mpv's
/// gpu-next draws subtitles at the time of the video frame shown, so a
/// `\move` advances only once per video frame (24 times a second on a 144 Hz
/// display). An fps filter that repeats each frame up to the refresh rate
/// makes every refresh a new frame, and the danmaku are drawn again each
/// time (124–138 changes a second measured, no dropped frames, 0.36 ms GPU
/// per frame). The video itself looks the same: each frame is only repeated.
///
/// The target: the whole multiple of the video's own rate closest to the
/// display's (one step lower when that is more than 1 % above it), as the
/// filter's `fps` value (exact for the 1000/1001 rates: 23.976 × 6 on 144 Hz
/// is `144000/1001`). `None`: no filter — the video's rate is unknown or
/// implausible (any target would repeat frames unevenly, worse than steps),
/// or the multiple is 1 (the video already runs at the refresh rate). An
/// unknown or implausible display rate counts as 60 Hz.
pub fn smooth_fps(video_fps: Option<f64>, display_fps: Option<f64>) -> Option<String> {
    let video = video_fps.filter(|v| v.is_finite() && (5.0..=240.0).contains(v))?;
    let display = display_fps.filter(|d| d.is_finite() && (20.0..=1000.0).contains(d)).unwrap_or(FALLBACK_DISPLAY_FPS);
    let mut n = (display / video).round().max(1.0) as u64;
    if n > 1 && n as f64 * video > display * ABOVE_DISPLAY {
        n -= 1;
    }
    if n <= 1 {
        return None;
    }
    // 1000/1001 rates (23.976, 29.97, 59.94): exact as a fraction
    let k = (video * 1.001).round();
    if (video - k).abs() > 0.005 && (video - k * 1000.0 / 1001.0).abs() < 0.005 {
        return Some(format!("{}/1001", n * k as u64 * 1000));
    }
    if (video - video.round()).abs() < 0.005 {
        return Some(format!("{}", n * video.round() as u64));
    }
    Some(format!("{:.3}", n as f64 * video))
}

/// The `vf` commands that bring mpv's filter list (`get_property vf`) to
/// `want` (an fps value from [`smooth_fps`], `None` = no filter): nothing
/// when it is there already (never added twice), replaced when its value
/// differs, removed when it is not wanted. Other filters are never touched.
pub fn smooth_commands(current_vf: &Value, want: Option<&str>) -> Vec<Value> {
    let ours = current_vf.as_array().into_iter().flatten().find(|f| f["label"].as_str() == Some(SMOOTH_LABEL));
    let have = ours.map(|f| f["params"]["fps"].as_str().unwrap_or_default().to_string());
    let remove = serde_json::json!(["vf", "remove", format!("@{SMOOTH_LABEL}")]);
    let add = |w: &str| serde_json::json!(["vf", "add", format!("@{SMOOTH_LABEL}:fps=fps={w}")]);
    match (have, want) {
        (Some(h), Some(w)) if h == w => vec![],
        (Some(_), Some(w)) => vec![remove, add(w)],
        (None, Some(w)) => vec![add(w)],
        (Some(_), None) => vec![remove],
        (None, None) => vec![],
    }
}

/// Danmaku shown (`on`): the fps filter for this video and display; hidden:
/// no filter. Reads `container-fps` and `display-fps` (else
/// `estimated-display-fps`) from mpv.
pub fn danmaku_smooth(pipe: &str, on: bool) -> Result<()> {
    let t = Duration::from_secs(3);
    let get = |p: &str| ipc_command(pipe, serde_json::json!(["get_property", p]), t).ok();
    let want = if on {
        let display = get("display-fps").and_then(|v| v.as_f64()).or_else(|| get("estimated-display-fps").and_then(|v| v.as_f64()));
        smooth_fps(get("container-fps").and_then(|v| v.as_f64()), display)
    } else {
        None
    };
    let vf = get("vf").unwrap_or(Value::Null);
    for c in smooth_commands(&vf, want.as_deref()) {
        ipc_command(pipe, c, t)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::os::windows::ffi::OsStrExt;

    #[test]
    fn ipc_events_count_towards_the_deadline_and_byte_limit() {
        use std::io::Read;
        let reply = format!("{{\"request_id\":{IPC_REQUEST_ID},\"error\":\"success\",\"data\":1}}\n");
        let deadline = Instant::now() + Duration::from_secs(10);
        for extra in [0, 1] {
            let mut input = format!("{{}}\n{}{}", " ".repeat(IPC_MAX_ANSWER - reply.len() - 3 + extra), reply).into_bytes();
            input.extend_from_slice(b"{}\n");
            let mut bytes = input.as_slice();
            let result = read_answer(deadline, |buf| Ok(bytes.read(buf)?));
            if extra == 0 {
                assert_eq!(result.unwrap(), 1);
            } else {
                assert!(result.unwrap_err().to_string().contains("太長"));
            }
        }
        assert!(read_answer(Instant::now(), |_| panic!("the deadline already passed")).is_err());
    }

    #[test]
    fn ready_loader_does_not_wait_for_a_closed_player() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        let e = danmaku_load_ready(missing.to_str().unwrap(), &missing, 0.0, true).unwrap_err();
        assert!(e.to_string().contains("mpv 已經關了"));
    }

    #[test]
    fn stream_urls_and_danmaku_commands() {
        assert!(is_local_stream("http://127.0.0.1:50123/tok/1/0/ep.mkv"));
        assert!(!is_local_stream("http://127.0.0.1/x"), "no port: not ours");
        assert!(!is_local_stream("https://127.0.0.1:1/x"));
        assert!(!is_local_stream("http://example.com:80/x"));
        assert!(!is_local_stream("file:///C:/x.mkv"));
        let req = PlayRequest {
            mpv: "mpv.exe".into(),
            file: "".into(),
            url: Some("http://127.0.0.1:5/t/1/0/a.mkv".into()),
            start: None,
            title: "t".into(),
            extra_args: vec![],
            contain: false,
            wid: None,
            config_dir: None,
        };
        assert_eq!(args(&req, "p").last().unwrap(), "http://127.0.0.1:5/t/1/0/a.mkv");
        let inert = tempfile::NamedTempFile::new().unwrap();
        let bad = PlayRequest { mpv: inert.path().to_owned(), url: Some("http://evil.example:80/x".into()), ..req.clone() };
        assert_eq!(spawn(&bad).err().unwrap().to_string(), "只播放本機的串流");
        assert_eq!(danmaku_delay(-1.5, 2.0), 0.5);
        let c = danmaku_setup_commands(3, 0.5, false);
        assert_eq!(c[0], serde_json::json!(["set_property", "secondary-sub-ass-override", "no"]));
        assert_eq!(c[1], serde_json::json!(["set_property", "secondary-sid", 3]));
        assert_eq!(c[3], serde_json::json!(["set_property", "secondary-sub-visibility", false]));
        let tracks = serde_json::json!([
            {"id": 1, "type": "video"},
            {"id": 1, "type": "sub", "external": false},
            {"id": 2, "type": "sub", "external": true, "external-filename": "C:\\data\\danmaku\\k.ass"}
        ]);
        assert_eq!(find_external_track(&tracks, "c:/data/danmaku/k.ass"), Some(2));
        assert_eq!(find_external_track(&tracks, "c:/other.ass"), None);
    }

    /// The installer's mpv comes after the one set in 設定 and before PATH.
    #[test]
    fn the_bundled_mpv_comes_after_the_configured_one() {
        let tmp = tempfile::tempdir().unwrap();
        let (own, bundled) = (tmp.path().join("own.exe"), tmp.path().join("mpv").join("mpv.exe"));
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::write(&own, b"").unwrap();
        std::fs::write(&bundled, b"").unwrap();
        assert_eq!(find_mpv_with(Some(own.to_str().unwrap()), Some(bundled.clone())), Some(own));
        assert_eq!(find_mpv_with(None, Some(bundled.clone())), Some(bundled.clone()));
        assert_eq!(find_mpv_with(Some("  "), Some(bundled.clone())), Some(bundled));
        // a configured path that is gone is not replaced by another mpv
        assert_eq!(find_mpv_with(Some(tmp.path().join("gone.exe").to_str().unwrap()), None), None);
    }

    /// With the real mpv (MPV=…\mpv.exe, FFMPEG=…\ffmpeg.exe): danmaku
    /// become the secondary subtitle; the offset and the switch reach mpv
    /// while it plays.
    #[test]
    #[ignore = "needs MPV and FFMPEG; run by hand"]
    fn danmaku_controls_reach_a_real_mpv() {
        let mpv = PathBuf::from(std::env::var("MPV").expect("MPV"));
        let tmp = tempfile::tempdir().unwrap();
        let video = tmp.path().join("v.mkv");
        let ff = std::env::var("FFMPEG").expect("FFMPEG");
        let st = Command::new(ff)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24:duration=30", "-c:v", "libx264", "-preset", "ultrafast"])
            .arg(&video)
            .status()
            .unwrap();
        assert!(st.success());
        let ass = tmp.path().join("k.ass");
        let cs = vec![crate::danmaku::Comment { time: 1.0, mode: crate::danmaku::Mode::Scroll, color: 0xffffff, text: "hello".into() }];
        std::fs::write(&ass, crate::danmaku::ass::render(&cs, &Default::default()).ass).unwrap();
        let req = PlayRequest {
            mpv,
            file: video,
            url: None,
            start: None,
            title: "t".into(),
            extra_args: vec!["--vo=null".into(), "--ao=null".into(), "--pause".into()],
            contain: true,
            wid: None,
            config_dir: None,
        };
        struct Kill(Session);
        impl Drop for Kill {
            fn drop(&mut self) {
                self.0.player.close(Duration::ZERO);
            }
        }
        let k = Kill(spawn(&req).unwrap());
        let _keep = open_pipe(&k.0.pipe, &k.0.player, Duration::from_secs(15)).unwrap();
        let pipe = k.0.pipe.clone();
        let id = danmaku_load(&pipe, &ass, 1.5, true).unwrap();
        let get = |p: &str| ipc_command(&pipe, serde_json::json!(["get_property", p]), Duration::from_secs(3)).unwrap();
        assert_eq!(get("secondary-sid").as_i64(), Some(id));
        assert_eq!(get("secondary-sub-delay").as_f64(), Some(1.5));
        // mpv answers the choice "no" as JSON false
        let o = get("secondary-sub-ass-override");
        assert!(o == serde_json::json!(false) || o == serde_json::json!("no"), "{o}");
        danmaku_set_delay(&pipe, -2.0).unwrap();
        assert_eq!(get("secondary-sub-delay").as_f64(), Some(-2.0));
        // the fps filter (vo=null knows no display: 60 Hz, 24 fps × 2)
        let ours = |vf: &Value| vf.as_array().unwrap().iter().filter(|f| f["label"] == SMOOTH_LABEL).cloned().collect::<Vec<_>>();
        let shown = ours(&get("vf"));
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(smooth_commands(&get("vf"), smooth_fps(get("container-fps").as_f64(), None).as_deref()), Vec::<Value>::new(), "mpv's own vf list reads as ours: {shown:?}");
        danmaku_set_visible(&pipe, true).unwrap();
        assert_eq!(ours(&get("vf")).len(), 1, "not added twice");
        danmaku_set_visible(&pipe, false).unwrap();
        assert_eq!(get("secondary-sub-visibility").as_bool(), Some(false));
        assert!(ours(&get("vf")).is_empty(), "removed when hidden");
        println!("{{\"track\":{id},\"delay\":-2.0,\"visible\":false,\"vf_shown\":{}}}", Value::Array(shown));
    }

    #[test]
    fn resume_rules() {
        assert_eq!(resume_position(None, None, None), None);
        assert_eq!(resume_position(Some(3.0), Some(1400.0), None), None, "barely started");
        assert_eq!(resume_position(Some(600.0), Some(1400.0), Some(42.0)), Some(597.0));
        assert_eq!(resume_position(Some(1390.0), Some(1400.0), Some(99.0)), None, "finished: start over");
        assert_eq!(resume_position(Some(1380.0), Some(1400.0), None), None);
    }

    #[test]
    fn ipc_lines() {
        let mut p = Progress::default();
        assert!(p.apply_line(r#"{"event":"property-change","id":2,"name":"duration","data":1420.5}"#));
        assert!(p.apply_line(r#"{"event":"property-change","id":1,"name":"time-pos","data":710.25}"#));
        assert!(!p.apply_line(r#"{"event":"property-change","id":1,"name":"time-pos","data":null}"#));
        assert!(!p.apply_line(r#"{"request_id":0,"error":"success"}"#));
        assert!(!p.apply_line("garbage"));
        assert!((p.watched_percent().unwrap() - 50.0).abs() < 0.1);
        p.apply_line(r#"{"event":"property-change","id":3,"name":"percent-pos","data":81.0}"#);
        assert_eq!(p.watched_percent(), Some(81.0));
        p.apply_line(r#"{"event":"end-file","reason":"eof"}"#);
        assert_eq!(p.watched_percent(), Some(81.0), "eof at 81 % (e.g. --end) is not 'finished'");
        p.apply_line(r#"{"event":"property-change","id":3,"name":"percent-pos","data":99.7}"#);
        assert_eq!(p.watched_percent(), Some(100.0));
        let mut q = Progress::default();
        q.apply_line(r#"{"event":"end-file","reason":"eof"}"#);
        assert_eq!(q.watched_percent(), None, "no position at all: unknown, not watched (H12)");
        let mut short = Progress::default();
        short.apply_line(r#"{"event":"property-change","id":2,"name":"duration","data":20.0}"#);
        short.apply_line(r#"{"event":"property-change","id":1,"name":"time-pos","data":19.6}"#);
        short.apply_line(r#"{"event":"end-file","reason":"eof"}"#);
        assert_eq!(short.watched_percent(), Some(100.0), "a position at the end plus eof is finished");
        let mut quit = Progress::default();
        quit.apply_line(r#"{"event":"property-change","id":3,"name":"percent-pos","data":30.0}"#);
        quit.apply_line(r#"{"event":"end-file","reason":"quit"}"#);
        assert_eq!(quit.watched_percent(), Some(30.0));
    }

    /// 3H8: another file dropped on the mpv window (mpv replaces the
    /// playlist entry) never counts for the file the app started.
    #[test]
    fn other_media_in_the_same_window_is_not_the_started_file() {
        let lines = |p: &mut Progress, ls: &[&str]| {
            ls.iter().for_each(|l| {
                p.apply_line(l);
            })
        };
        // a dropped file: the entry ends, another starts
        let mut p = Progress::for_file(r"D:\anime\02.mkv");
        lines(
            &mut p,
            &[
                r#"{"event":"start-file","playlist_entry_id":1}"#,
                r#"{"event":"property-change","name":"path","data":"D:\\anime\\02.mkv"}"#,
                r#"{"event":"property-change","name":"percent-pos","data":8.0}"#,
                r#"{"event":"end-file","reason":"stop","playlist_entry_id":1}"#,
                r#"{"event":"start-file","playlist_entry_id":2}"#,
                r#"{"event":"property-change","name":"path","data":"D:\\other\\film.mkv"}"#,
                r#"{"event":"property-change","name":"percent-pos","data":100.0}"#,
                r#"{"event":"end-file","reason":"eof","playlist_entry_id":2}"#,
            ],
        );
        assert!(p.switched);
        assert_eq!(p.watched_percent(), Some(8.0), "only what the started file reached");
        // the IPC connected late: the first thing mpv reports is another path
        let mut late = Progress::for_file(r"D:\anime\02.mkv");
        lines(
            &mut late,
            &[
                r#"{"event":"property-change","name":"path","data":"D:\\other\\film.mkv"}"#,
                r#"{"event":"property-change","name":"percent-pos","data":100.0}"#,
                r#"{"event":"end-file","reason":"eof","playlist_entry_id":2}"#,
            ],
        );
        assert!(late.switched);
        assert_eq!(late.watched_percent(), None);
        // the started file to its end: counted, slashes and case aside
        let mut ok = Progress::for_file(r"D:\Anime\02.mkv");
        lines(
            &mut ok,
            &[
                r#"{"event":"property-change","name":"path","data":"d:/anime/02.mkv"}"#,
                r#"{"event":"property-change","name":"percent-pos","data":99.0}"#,
                r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#,
            ],
        );
        assert!(!ok.switched);
        assert_eq!(ok.watched_percent(), Some(100.0));
    }

    /// Owner 2026-11-29: the fps filter's target for the usual video and display rates.
    #[test]
    fn smooth_fps_is_the_multiple_of_the_video_rate_nearest_the_display() {
        let ntsc = |n: f64| n * 1000.0 / 1001.0;
        let cases: &[(f64, f64, Option<&str>)] = &[
            // 23.976
            (ntsc(24.0), 60.0, Some("48000/1001")),
            (ntsc(24.0), 120.0, Some("120000/1001")),
            (ntsc(24.0), 144.0, Some("144000/1001")),
            (ntsc(24.0), 143.996, Some("144000/1001")),
            (ntsc(24.0), 165.0, Some("144000/1001")),
            // 24
            (24.0, 60.0, Some("48")),
            (24.0, 120.0, Some("120")),
            (24.0, 144.0, Some("144")),
            (24.0, 143.996, Some("144")),
            (24.0, 165.0, Some("144")),
            // 25
            (25.0, 60.0, Some("50")),
            (25.0, 120.0, Some("100")),
            (25.0, 144.0, Some("125")),
            (25.0, 165.0, Some("150")),
            // 29.97
            (ntsc(30.0), 60.0, Some("60000/1001")),
            (ntsc(30.0), 120.0, Some("120000/1001")),
            (ntsc(30.0), 144.0, Some("120000/1001")),
            (ntsc(30.0), 165.0, Some("150000/1001")),
            // 60: already at the refresh rate on 60 Hz
            (60.0, 60.0, None),
            (60.0, 120.0, Some("120")),
            (60.0, 144.0, Some("120")),
            (60.0, 165.0, Some("120")),
        ];
        for &(v, d, want) in cases {
            let got = smooth_fps(Some(v), Some(d));
            assert_eq!(got.as_deref(), want, "{v} fps on {d} Hz");
            // never more than 1 % above the display, at least twice the video
            if let Some(g) = got {
                let f: f64 = match g.split_once('/') {
                    Some((a, b)) => a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap(),
                    None => g.parse().unwrap(),
                };
                assert!(f <= d * 1.01 && f >= v * 2.0 - 1e-9, "{v} on {d}: {f}");
            }
        }
        // the display's rate unknown or implausible: 60 Hz
        assert_eq!(smooth_fps(Some(ntsc(24.0)), None).as_deref(), Some("48000/1001"));
        assert_eq!(smooth_fps(Some(24.0), Some(0.0)).as_deref(), Some("48"));
        assert_eq!(smooth_fps(Some(24.0), Some(f64::NAN)).as_deref(), Some("48"));
        // the video's rate unknown or implausible: no filter
        assert_eq!(smooth_fps(None, Some(144.0)), None);
        assert_eq!(smooth_fps(Some(0.0), Some(144.0)), None);
        assert_eq!(smooth_fps(Some(1000.0), Some(144.0)), None);
        assert_eq!(smooth_fps(Some(f64::INFINITY), Some(144.0)), None);
        // an odd rate: three decimals (4 × 15.3 = 61.2 is more than 1 % above 60)
        assert_eq!(smooth_fps(Some(15.3), Some(60.0)).as_deref(), Some("45.900"));
    }

    /// Owner 2026-11-29: the filter is added once while danmaku show,
    /// replaced when its value changes, removed when they are hidden.
    #[test]
    fn smooth_filter_is_added_once_and_removed_when_hidden() {
        let none = serde_json::json!([]);
        let ours = serde_json::json!([{"name": "fps", "label": "danmaku", "enabled": true, "params": {"fps": "144000/1001"}}]);
        let theirs = serde_json::json!([{"name": "scale", "label": "user", "params": {"w": "1280"}}]);
        let add = serde_json::json!(["vf", "add", "@danmaku:fps=fps=144000/1001"]);
        let remove = serde_json::json!(["vf", "remove", "@danmaku"]);
        assert_eq!(smooth_commands(&none, Some("144000/1001")), vec![add.clone()]);
        assert_eq!(smooth_commands(&Value::Null, Some("144000/1001")), vec![add.clone()], "mpv did not answer: added");
        assert_eq!(smooth_commands(&theirs, Some("144000/1001")), vec![add.clone()], "another filter is not ours");
        assert!(smooth_commands(&ours, Some("144000/1001")).is_empty(), "there already: not added twice");
        assert_eq!(smooth_commands(&ours, Some("120000/1001")), vec![remove.clone(), serde_json::json!(["vf", "add", "@danmaku:fps=fps=120000/1001"])]);
        assert_eq!(smooth_commands(&ours, None), vec![remove], "hidden: removed");
        assert!(smooth_commands(&none, None).is_empty());
        assert!(smooth_commands(&theirs, None).is_empty(), "never someone else's filter");
    }

    /// Owner 2026-11-29: GPU decoding when safe, output timed to the display.
    #[test]
    fn smooth_playback_args() {
        let req = PlayRequest {
            mpv: "mpv.exe".into(),
            file: "a.mkv".into(),
            url: None,
            start: None,
            title: "t".into(),
            extra_args: vec!["--hwdec=no".into()],
            contain: false,
            wid: None,
            config_dir: None,
        };
        let a = args(&req, "p");
        let at = |s: &str| a.iter().position(|x| x == s);
        assert!(at("--hwdec=auto-safe").is_some() && at("--video-sync=display-resample").is_some());
        assert!(at("--video-sync=display-resample") < at("--"));
        assert!(at("--hwdec=auto-safe") < at("--hwdec=no"), "the owner's own arguments still come after (and win)");
    }

    #[test]
    fn file_goes_after_double_dash() {
        let req = PlayRequest {
            mpv: "mpv.exe".into(),
            file: "-evil.mkv".into(),
            url: None,
            start: Some(12.0),
            title: "a\nb".into(),
            extra_args: vec![],
            contain: false,
            wid: None,
            config_dir: None,
        };
        let a = args(&req, r"\\.\pipe\x");
        assert_eq!(a[a.len() - 2], "--");
        assert_eq!(a.last().unwrap(), "-evil.mkv");
        assert!(a.contains(&"--start=12.0".to_string()));
        assert!(a.contains(&"--title=a b".to_string()));
    }

    /// Phase 3a: inside the app's window, mpv is given the child window
    /// (`--wid`) and keeps its keyboard; without one, nothing of that.
    #[test]
    fn embedded_args() {
        let req = PlayRequest {
            mpv: "mpv.exe".into(),
            file: "a.mkv".into(),
            url: None,
            start: None,
            title: "t".into(),
            extra_args: vec![],
            contain: true,
            wid: Some(0x1234),
            config_dir: None,
        };
        let a = args(&req, "p");
        assert!(a.contains(&"--wid=4660".to_string()));
        assert!(a.contains(&"--input-vo-keyboard=yes".to_string()));
        assert!(a.iter().position(|x| x == "--wid=4660") < a.iter().position(|x| x == "--"));
        let own = PlayRequest { wid: None, ..req };
        assert!(!args(&own, "p").iter().any(|x| x.starts_with("--wid=")));
    }

    /// Phase 3 OSC: with the app's configuration folder, mpv reads only it
    /// (`--config-dir`) and its own OSC and seek bar are off. Without one
    /// (the folder is missing), mpv's own OSC is the control bar — and
    /// (fix 1, review H2) still nothing of the user's is read: no
    /// configuration directory at all (`--no-config`: not `%APPDATA%\mpv`,
    /// not MPV_HOME, not `portable_config`), no scripts, and the video says
    /// why the bar is the plain one.
    #[test]
    fn osc_args() {
        let req = PlayRequest {
            mpv: "mpv.exe".into(),
            file: "a.mkv".into(),
            url: None,
            start: None,
            title: "t".into(),
            extra_args: vec![],
            contain: true,
            wid: Some(1),
            config_dir: Some(PathBuf::from(r"C:\app\mpv-config")),
        };
        let a = args(&req, "p");
        assert!(a.contains(&r"--config-dir=C:\app\mpv-config".to_string()));
        assert!(a.contains(&"--osc=no".to_string()) && a.contains(&"--osd-bar=no".to_string()));
        assert!(!a.contains(&"--osc=yes".to_string()));
        assert!(!a.contains(&"--no-config".to_string()), "the app's folder is read");
        assert!(a.iter().position(|x| x.starts_with("--config-dir=")) < a.iter().position(|x| x == "--"));
        let plain = PlayRequest { config_dir: None, ..req };
        let b = args(&plain, "p");
        assert!(b.contains(&"--osc=yes".to_string()) && !b.iter().any(|x| x.starts_with("--config-dir=")));
        assert!(b.contains(&"--no-config".to_string()), "H2: the user's mpv configuration is never read: {b:?}");
        assert!(b.contains(&"--load-scripts=no".to_string()), "H2: nor their scripts: {b:?}");
        assert!(b.contains(&format!("--osd-playing-msg={NO_CONFIG_MSG}")), "the video says why");
        assert!(b.contains(&"--osd-playing-msg-duration=6000".to_string()));
        assert!(b.iter().position(|x| x == "--no-config") < b.iter().position(|x| x == "--"), "an option, before the file");
    }

    /// Phase 3 OSC: what the bar sends arrives as a `client-message`; the
    /// follower hands it over and the progress is left alone.
    #[test]
    fn client_messages_are_parsed_and_change_no_progress() {
        assert_eq!(client_message(r#"{"event":"client-message","args":["aniwhale-play-episode","5"]}"#), Some(vec!["aniwhale-play-episode".to_string(), "5".to_string()]));
        assert_eq!(client_message(r#"{"event":"client-message","args":[]}"#), Some(vec![]));
        assert_eq!(client_message(r#"{"event":"property-change","name":"pause","data":true}"#), None);
        assert_eq!(client_message("nonsense"), None);
        let mut p = Progress::default();
        assert!(!p.apply_line(r#"{"event":"client-message","args":["aniwhale-next"]}"#));
        assert_eq!(p, Progress::default());
        let tracks = serde_json::json!([
            {"id": 2, "type": "sub", "external": true, "external-filename": "C:\\d\\k.ass"},
            {"id": 3, "type": "sub", "external": true, "external-filename": "c:/d/k.ass"},
            {"id": 4, "type": "sub", "external": true, "external-filename": "c:/d/other.ass"}
        ]);
        assert_eq!(external_tracks(&tracks, r"C:\d\k.ass"), vec![2, 3], "every copy of the same file");
        assert_eq!(OSC_SCRIPT, "aniwhale");
    }

    /// Phase 3a: the seconds watched are the position moving forward while
    /// playing. Paused time, seeks (a `seek` event, the `seeking` property,
    /// or a jump of more than [`MAX_STEP_SEC`]) add nothing; playing on
    /// after a seek counts again from the new position.
    #[test]
    fn watched_seconds_count_only_what_played() {
        let mut p = Progress::default();
        let line = |p: &mut Progress, l: &str| {
            p.apply_line(l);
        };
        let pos = |p: &mut Progress, t: f64| line(p, &format!(r#"{{"event":"property-change","name":"time-pos","data":{t}}}"#));
        pos(&mut p, 10.0);
        assert_eq!(p.watched_sec, 0.0, "the first position is a start, not a step");
        pos(&mut p, 10.5);
        pos(&mut p, 11.0);
        assert!((p.watched_sec - 1.0).abs() < 1e-9);
        // paused: nothing (the position does not move; a frame step would)
        line(&mut p, r#"{"event":"property-change","name":"pause","data":true}"#);
        assert!(p.paused);
        pos(&mut p, 11.0);
        pos(&mut p, 11.04);
        assert!((p.watched_sec - 1.0).abs() < 1e-9, "paused: not counted");
        line(&mut p, r#"{"event":"property-change","name":"pause","data":false}"#);
        pos(&mut p, 11.5);
        assert!((p.watched_sec - 1.46).abs() < 1e-9, "playing again: counted from where it was");
        // a seek by its event (mpv's order: `seek`, the target, `playback-restart`,
        // where it landed): the jump and the landing are not counted, playing on is
        line(&mut p, r#"{"event":"seek"}"#);
        pos(&mut p, 300.0);
        line(&mut p, r#"{"event":"playback-restart"}"#);
        pos(&mut p, 300.3);
        assert!((p.watched_sec - 1.46).abs() < 1e-9, "the landing is a start");
        pos(&mut p, 300.8);
        assert!((p.watched_sec - 1.96).abs() < 1e-9);
        // a seek by the property
        line(&mut p, r#"{"event":"property-change","name":"seeking","data":true}"#);
        pos(&mut p, 302.0);
        line(&mut p, r#"{"event":"property-change","name":"seeking","data":false}"#);
        pos(&mut p, 302.2);
        pos(&mut p, 302.7);
        assert!((p.watched_sec - 2.46).abs() < 1e-9);
        // a jump with no event at all: too big to be playing
        pos(&mut p, 900.0);
        assert!((p.watched_sec - 2.46).abs() < 1e-9);
        // backwards: nothing
        pos(&mut p, 800.0);
        assert!((p.watched_sec - 2.46).abs() < 1e-9);
        // 2× speed: steps of a second still count
        pos(&mut p, 801.0);
        assert!((p.watched_sec - 3.46).abs() < 1e-9);
        assert_eq!(p.fullscreen, None);
        line(&mut p, r#"{"event":"property-change","name":"fullscreen","data":true}"#);
        assert_eq!(p.fullscreen, Some(true));
        // the started file over: frozen
        line(&mut p, r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#);
        assert!(p.is_over());
    }

    /// The seconds watched from IPC lines; time-pos given as bare numbers.
    fn watched_of(lines: &[&str]) -> f64 {
        let mut p = Progress::default();
        for l in lines {
            let l = match l.parse::<f64>() {
                Ok(t) => format!(r#"{{"event":"property-change","id":2,"name":"time-pos","data":{t}}}"#),
                Err(_) => l.to_string(),
            };
            p.apply_line(&l);
        }
        p.watched_sec
    }

    const SEEK: &str = r#"{"event":"seek"}"#;
    const SEEKING: &str = r#"{"event":"property-change","id":6,"name":"seeking","data":true}"#;
    const RESTART: &str = r#"{"event":"playback-restart"}"#;
    const SETTLED: &str = r#"{"event":"property-change","id":6,"name":"seeking","data":false}"#;

    /// Dev §9 step 22: `seek 5` (the right arrow) as mpv 0.42 reports it —
    /// the target while seeking, then the keyframe it landed on, 4.834 s past
    /// the target, after `playback-restart`. Only the playing is counted;
    /// the landing was counted before (about 5 s a press).
    #[test]
    fn watched_seconds_skip_where_an_arrow_seek_landed() {
        let one = [SEEK, "155.208", SEEKING, RESTART, SETTLED, "160.042", "160.083", "160.125", "160.167", "160.208"];
        let mut lines = vec!["150.083", "150.125", "150.167", "150.208"];
        for _ in 0..6 {
            lines.extend(one);
        }
        // (six presses on the same numbers: each is still one seek) 0.125
        // played before, 0.166 after each landing
        let w = watched_of(&lines);
        assert!((w - (0.125 + 6.0 * 0.166)).abs() < 1e-6, "{w}");
        assert!(w < 1.2, "no landing counted: {w}");
    }

    /// The landing can come before `seeking` false (the review's record of
    /// mpv 0.42: `playback-restart`, `time-pos 160.000`, `seeking false`,
    /// `time-pos 160.041667`): the landing is still not counted, the
    /// playing after it is.
    #[test]
    fn watched_seconds_skip_a_landing_reported_before_seeking_ends() {
        let lines = [
            "150.125",
            "150.167",
            "150.208", // playing: 0.083
            SEEK,
            "155.208333",
            SEEKING,
            RESTART,
            "160.0",
            SETTLED,
            "160.041667",
            "160.083333",
        ];
        let w = watched_of(&lines);
        assert!((w - (0.083 + 0.083333)).abs() < 1e-6, "{w}");
    }

    /// A drag on the bar (aniwhale.lua): keyframe seeks while the mouse
    /// moves, an exact one on release; mpv 0.42's lines. Landings forward
    /// within 5 s of the target (a move landing past it) are not counted
    /// either, nor the exact release's own small landing.
    #[test]
    fn watched_seconds_skip_a_drag_on_the_bar() {
        let lines = [
            "63.042", "63.083", "63.125", // playing: 0.083
            SEEK, "120.0092", SEEKING, RESTART, SETTLED, "120.042", // a move: keyframe before the target
            "120.083", // playing between moves: 0.041
            SEEK, "124.5095", SEEKING, RESTART, SETTLED, "127.042", // a move landing 2.53 s past its target
            SEEK, "133.510", SEEKING, RESTART, SETTLED, "133.583", // the release: exact
            "133.625", "133.667", // playing: 0.084
        ];
        let w = watched_of(&lines);
        assert!((w - (0.083 + 0.041 + 0.084)).abs() < 1e-6, "{w}");
    }

    /// Paused: the position standing still adds nothing however long; a
    /// seek made while paused, mpv unpaused before it landed, adds nothing
    /// either; playing on counts.
    #[test]
    fn watched_seconds_skip_a_pause_and_a_seek_made_paused() {
        let pause = r#"{"event":"property-change","id":5,"name":"pause","data":true}"#;
        let play = r#"{"event":"property-change","id":5,"name":"pause","data":false}"#;
        let lines = [
            "10.0", "10.25", "10.5", // 0.5
            pause, "10.5", "10.5", // standing
            SEEK, "15.5", SEEKING, // RIGHT while paused
            play,    // SPACE before it landed
            RESTART, SETTLED, "20.0", // landed 4.5 s past the target
            "20.25", "20.5", // 0.5
        ];
        let w = watched_of(&lines);
        assert!((w - 1.0).abs() < 1e-9, "{w}");
    }

    /// Phase 3a fix 1 (review H4): a contained player is in its job from the
    /// moment it exists (created inside it, suspended, let run once seen
    /// there), and the command line handed to Windows is the one `std`
    /// would build: the program quoted, an argument with a space quoted, a
    /// quote inside escaped, an empty argument kept.
    #[cfg(windows)]
    #[test]
    fn h4_a_contained_player_is_in_its_job_from_the_start() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping", "-n", "60", "127.0.0.1"]);
        let p = Player::spawn_contained(&mut cmd).unwrap();
        assert!(p.contained() && !p.gone() && !p.exited() && p.id() != 0);
        assert!(p.0.job.as_ref().unwrap().active().is_some_and(|n| n >= 1), "the job counts it");
        assert!(p.close(Duration::ZERO), "closed whole (its job)");
        assert!(p.gone() && p.exited());
        let os = std::ffi::OsStr::new;
        let line = job::command_line(
            os(r"C:\Program Files\mpv\mpv.exe"),
            [r"--title=a b", r"--input-ipc-server=\.\pipe\x", "--", r#"C:\v\he said "hi".mkv"#, "", r"ends\"].iter().map(|a| os(a)),
        );
        assert_eq!(line.last(), Some(&0));
        assert_eq!(
            String::from_utf16_lossy(&line[..line.len() - 1]),
            r#""C:\Program Files\mpv\mpv.exe" "--title=a b" --input-ipc-server=\.\pipe\x -- "C:\v\he said \"hi\".mkv" "" ends\"#
        );
        // a program that does not exist: an error, nothing in the job, nothing left
        let mut none = Command::new(r"C:\no\such\player.exe");
        assert!(Player::spawn_contained(&mut none).is_err());
    }

    /// Phase 3a fix 2 (review 2, NH1): mpv configured by a valid `\\?\` path
    /// longer than `MAX_PATH` (the setting and `find_mpv` accept it). The
    /// contained start left `lpApplicationName` empty, so Windows took the
    /// program from the command line, which is cut at `MAX_PATH`: error 206,
    /// nothing played. Now the resolved path is the application name; the
    /// command line still starts with it quoted. A copy of `cmd.exe` stands in
    /// for mpv; no window, no pipe; ended by closing its job.
    #[cfg(windows)]
    #[test]
    fn nh1_a_player_at_a_long_extended_path_starts_in_its_job() {
        let os = std::ffi::OsStr::new;
        assert_eq!(job::application_name(os("cmd")), None, "a bare name is left to Windows");
        assert_eq!(job::application_name(os(r"mpv\mpv.exe")), Some(os(r"mpv\mpv.exe")));
        assert_eq!(job::application_name(os(r"\\?\C:\p\mpv.exe")), Some(os(r"\\?\C:\p\mpv.exe")));

        let tmp = tempfile::tempdir().unwrap();
        // `\\?\C:\…` from canonicalize; folders added until the path is well past MAX_PATH (260)
        let mut dir = tmp.path().canonicalize().unwrap();
        assert!(dir.as_os_str().to_string_lossy().starts_with(r"\\?\"), "{}", dir.display());
        while dir.as_os_str().encode_wide().count() < 300 {
            dir.push("x".repeat(40));
        }
        std::fs::create_dir_all(&dir).unwrap();
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let stand_in = dir.join("mpv-stand-in.exe");
        std::fs::copy(system32.join("cmd.exe"), &stand_in).unwrap();
        let len = stand_in.as_os_str().encode_wide().count();
        assert!(len > 260, "the path is {len} UTF-16 units; the test needs one past MAX_PATH");
        // what the app does: the setting is accepted, find_mpv gives the path back as given
        let configured = stand_in.to_str().unwrap();
        assert_eq!(find_mpv_with(Some(configured), None), Some(stand_in.clone()));

        let mut cmd = Command::new(&stand_in);
        cmd.args(["/C", "ping", "-n", "60", "127.0.0.1"]);
        let p = Player::spawn_contained(&mut cmd).unwrap_or_else(|e| panic!("a player at a {len}-unit extended path did not start: {e:#}"));
        assert!(p.contained() && !p.gone() && !p.exited() && p.id() != 0);
        assert!(p.0.job.as_ref().unwrap().active().is_some_and(|n| n >= 1), "created in its job (H4 kept)");
        println!("{{\"path_utf16_units\":{len},\"pid\":{},\"in_job\":true}}", p.id());
        assert!(p.close(Duration::ZERO), "closed whole (its job)");
        assert!(p.gone() && p.exited());
        // the command line still names the program first, quoted
        let line = job::command_line(stand_in.as_os_str(), [os("/C")].into_iter());
        assert_eq!(String::from_utf16_lossy(&line[..line.len() - 1]), format!("\"{configured}\" /C"));
    }

    /// The process `pid` is running.
    #[cfg(windows)]
    fn alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};
        // SAFETY: plain calls; the handle is closed
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                return false;
            }
            let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            CloseHandle(h);
            running
        }
    }

    /// End a process this test's own helper made (by its id; nothing else).
    #[cfg(windows)]
    fn end_process(pid: u32) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
        // SAFETY: plain calls; the handle is closed
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }

    /// H4 helper, run as a process of its own by the test below (does
    /// nothing on its own): an app that starts a player and dies right after
    /// the player's process was created, before it runs
    /// (`die_in_the_gap`). Exit code 3 from there; 7 if the hook did not fire.
    #[cfg(windows)]
    #[test]
    #[ignore = "started by h4_an_app_that_dies_right_after_making_the_player_leaves_no_process"]
    fn h4_helper_the_app_dies_in_the_gap() {
        if std::env::var_os(DIE_IN_THE_GAP).is_none() {
            return;
        }
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping", "-n", "60", "127.0.0.1"]);
        let p = Player::spawn_contained(&mut cmd).unwrap();
        // still here: the hook did not fire
        p.close(Duration::ZERO);
        std::process::exit(7);
    }

    /// Phase 3a fix 1 (review H4): the app dies right after the player's
    /// process was created (before: between `spawn` and the job
    /// assignment, which left a suspended mpv behind). Now the process is
    /// created inside the job, so it goes with the app's last job handle:
    /// no process of that id is left.
    #[cfg(windows)]
    #[test]
    fn h4_an_app_that_dies_right_after_making_the_player_leaves_no_process() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("pid");
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["player::tests::h4_helper_the_app_dies_in_the_gap", "--ignored", "--exact", "--nocapture"])
            .env(DIE_IN_THE_GAP, &pid_file)
            // no pipes: a process left behind would hold the helper's end of one open and this would never return
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(out.code(), Some(3), "the helper did not die in the gap (exit {out:?})");
        let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        // the player's process (created suspended, never run) went with the app
        let t = Instant::now();
        let mut left = alive(pid);
        while left && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
            left = alive(pid);
        }
        println!("{{\"helper_exit\":{:?},\"player_pid\":{pid},\"player_left_behind\":{left}}}", out.code());
        if left {
            end_process(pid);
        }
        assert!(!left, "the player's process {pid} was left behind (suspended) when the app died");
    }
}
