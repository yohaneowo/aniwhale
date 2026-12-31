//! App updates with tauri-plugin-updater.
//!
//! - After start-up the app asks the update URL (`plugins.updater.endpoints`,
//!   given when the installer is built: the release repo's GitHub Releases)
//!   for `latest.json`. A newer version is
//!   shown in a prompt (version, notes, 「立即更新」「稍後」). While the app
//!   stays open it asks again every hour ([`CHECK_EVERY`]), but not while
//!   anything plays: the prompt would come up over the player.
//! - 「立即更新」 downloads the new installer, checks its signature against
//!   the public key in the app (`plugins.updater.pubkey`) and installs it;
//!   the new version opens afterwards.
//! - 自動更新 (設定, on unless the owner turns it off): the new installer is
//!   downloaded in the background, checked, kept in the local data folder
//!   and installed when the app closes, or at the next start if closing
//!   could not.
//!
//! Never installed while Trakt is being written to (the write session) or
//! anything plays: [`admit`] takes the write session's own lock, so no
//! session starts, and closes the play list, so no play starts, until the
//! app has gone. Before the installer runs, what the plays left is in the
//! database and on disk ([`flush`]).
//!
//! The app closes itself: the plugin starts the installer (`/P /UPDATE`) and
//! ends this process at once. The installer never closes the app (no Restart
//! Manager): it first waits for the app's lock (`single.rs`, held by this
//! process until it has ended), so no file is replaced while the app runs;
//! if the lock is not free within its wait it installs nothing and the
//! update is tried again at the next close or start.

use crate::plays;
use crate::state::AppState;
use anime_core::gate;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};

/// The 自動更新 switch (settings table): "1" on, "0" off, none = [`AUTO_DEFAULT`].
pub const S_AUTO_UPDATE: &str = "auto_update";
/// 自動更新 is on by default: updates reach
/// people who never open 設定, and nothing is installed while they use the
/// app; only when it closes, and never during a Trakt write or a play.
pub const AUTO_DEFAULT: bool = true;

/// The update URL in tauri.conf.json is a placeholder on this reserved name
/// (it never resolves): the real one is given when the installer is built
/// (`tools/build.ps1`: `RELEASE_REPO` → that repo's GitHub Releases
/// `latest.json`, or `-UpdateUrl`). While the placeholder is set the app
/// does not ask.
pub const PLACEHOLDER_HOST: &str = "updates.invalid";

/// While the app stays open, the update URL is asked again this long after
/// the last check (by the button too).
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often the app looks whether a check is due.
const CHECK_TICK: Duration = Duration::from_secs(60);
/// How many times one release is downloaded in the background in one run: a
/// package that keeps failing is not fetched every hour. 「檢查更新」 and
/// switching 自動更新 on start the count again.
const MAX_DOWNLOADS: u32 = 3;

/// What 播放 says while an update is being installed.
pub const INSTALLING: &str = "正在安裝更新，app 馬上會關閉";
/// Why an update waits.
pub const WAIT_WRITING: &str = "正在寫入 Trakt：寫完才能安裝更新";
pub const WAIT_PLAYING: &str = "正在播放：播放結束（關掉 mpv）才能安裝更新";
pub const WAIT_PLAYER_OPEN: &str = "app 資料夾裡的 mpv 還開著：關掉它才能安裝更新";
pub const WAIT_MEDIA: &str = "BT 或快取操作還在進行：稍後再安裝更新";

/// What the web view shows (event `update-status`, command `update_status`).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Status {
    /// this version
    pub current: String,
    /// a real update URL is set in this build (not the placeholder)
    pub configured: bool,
    /// 自動更新
    pub auto: bool,
    pub checking: bool,
    /// the newer version the last check found
    pub available: Option<Available>,
    /// bytes downloaded so far / the whole size, while downloading
    pub downloading: Option<(u64, Option<u64>)>,
    /// the new version is downloaded and checked: it is installed when the app closes
    pub downloaded: bool,
    /// the last check, download or install that went wrong
    pub error: Option<String>,
    /// why the last install waited (a write session, a play)
    pub waiting: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Available {
    pub version: String,
    pub notes: Option<String>,
    pub date: Option<String>,
    #[serde(skip)]
    signature: String,
}

impl From<&Update> for Available {
    fn from(u: &Update) -> Available {
        Available {
            version: u.version.clone(),
            signature: u.signature.clone(),
            notes: u.body.clone().filter(|b| !b.trim().is_empty()),
            date: u.date.and_then(|d| d.format(&time::format_description::well_known::Rfc3339).ok()),
        }
    }
}

impl Status {
    fn offer(&mut self, available: Option<Available>, downloaded: bool) {
        if !matches!((&self.available, &available), (Some(old), Some(new)) if old.version == new.version && old.signature == new.signature) {
            self.waiting = None;
        }
        self.checking = false;
        self.available = available;
        self.downloaded = downloaded;
    }
}

/// A downloaded, checked installer on disk (自動更新).
#[derive(Clone)]
struct Ready {
    update: Update,
    file: PathBuf,
}

impl Ready {
    fn matches(&self, offer: &Update) -> bool {
        self.update.version == offer.version && self.update.signature == offer.signature
    }
}

/// What is kept next to the downloaded installer: the server's answer it
/// came with (to check it again when it is installed).
#[derive(Serialize, Deserialize)]
struct Saved {
    raw: serde_json::Value,
    file: String,
}

const SAVED: &str = "pending.json";
const PACKAGE: &str = "package.exe";

/// The app's update state (managed by Tauri).
pub struct Updates {
    /// where a downloaded installer waits (`%LOCALAPPDATA%\<identifier>\updates`)
    dir: PathBuf,
    status: Mutex<Status>,
    found: Mutex<Option<Update>>,
    ready: Mutex<Option<Ready>>,
    /// when the last check ended
    checked: Mutex<Option<Instant>>,
    /// how many times each release (by its signature) was downloaded in the background
    downloads: Mutex<HashMap<String, u32>>,
    /// Serialize offer changes with downloads and installation, including
    /// publishing or invalidating the pending installer on disk.
    operation: tauri::async_runtime::Mutex<()>,
}

impl Updates {
    pub fn new(dir: PathBuf, current: &str, configured: bool) -> Updates {
        Updates {
            dir,
            status: Mutex::new(Status { current: current.into(), configured, ..Default::default() }),
            found: Mutex::new(None),
            ready: Mutex::new(None),
            checked: Mutex::new(None),
            downloads: Mutex::default(),
            operation: tauri::async_runtime::Mutex::new(()),
        }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn initialize_auto(&self, st: &AppState) {
        let enabled = auto(st);
        self.status.lock().unwrap().auto = enabled;
    }

    /// Is it time to ask the update URL again? Not while anything plays: a
    /// check that came due then is made once the play has ended.
    fn due(&self, st: &AppState, now: Instant) -> bool {
        st.plays.all().is_empty() && self.checked.lock().unwrap().is_none_or(|t| now.duration_since(t) >= CHECK_EVERY)
    }

    /// Count a background download of the release with this signature.
    /// false: it was tried [`MAX_DOWNLOADS`] times already.
    fn count_download(&self, signature: &str) -> bool {
        let mut downloads = self.downloads.lock().unwrap();
        let n = downloads.entry(signature.into()).or_default();
        if *n >= MAX_DOWNLOADS {
            return false;
        }
        *n += 1;
        true
    }

    /// The owner asked: the background download may be tried again.
    fn allow_downloads(&self) {
        self.downloads.lock().unwrap().clear();
    }

    fn set(&self, st: &AppState, f: impl FnOnce(&mut Status)) {
        let s = {
            let mut g = self.status.lock().unwrap();
            f(&mut g);
            g.clone()
        };
        st.emit("update-status", s);
    }
}

/// Is `endpoints` a real update URL (not empty, not the placeholder)?
pub fn configured(endpoints: &[String]) -> bool {
    endpoints.iter().any(|e| url_host(e).is_some_and(|h| !h.eq_ignore_ascii_case(PLACEHOLDER_HOST)))
}

fn url_host(u: &str) -> Option<&str> {
    let rest = u.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = host.split(':').next()?;
    (!host.is_empty()).then_some(host)
}

/// The update URLs in this build's tauri.conf.json.
pub fn endpoints<R: Runtime>(app: &AppHandle<R>) -> Vec<String> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("endpoints"))
        .and_then(|e| e.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn read_auto(st: &AppState) -> anyhow::Result<bool> {
    Ok(st.db()?.setting(S_AUTO_UPDATE)?.map_or(AUTO_DEFAULT, |v| v == "1"))
}

/// A failed preference read cannot authorize an automatic download or install.
pub fn auto(st: &AppState) -> bool {
    read_auto(st).unwrap_or(false)
}

/// Held from the moment an update may be installed until the app has gone:
/// no write session can start (its lock is held) and no play starts. Dropped
/// (the installer did not start), both are given back.
pub struct Admitted<'a> {
    _session: gate::MediaAdmission,
    plays: &'a plays::Plays,
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        self.plays.reopen();
    }
}

/// May an update be installed now? `install_dir`: the app's folder, where
/// nothing else may still run (the bundled mpv). Err: why it waits.
pub fn admit<'a>(st: &'a AppState, install_dir: Option<&Path>) -> Result<Admitted<'a>, String> {
    let db = st.db().map_err(|e| format!("{e:#}"))?;
    let session = gate::admit_media(&db, Duration::ZERO).map_err(|e| {
        let e = e.to_string();
        if e == anime_core::db::BUSY {
            WAIT_WRITING.to_string()
        } else if e == gate::MEDIA_BUSY {
            WAIT_MEDIA.to_string()
        } else {
            e
        }
    })?;
    if !st.plays.close_for_update() {
        return Err(WAIT_PLAYING.into());
    }
    let admitted = Admitted { _session: session, plays: &st.plays };
    if let Some(dir) = install_dir {
        if still_running_from(dir) {
            return Err(WAIT_PLAYER_OPEN.into());
        }
    }
    Ok(admitted)
}

#[cfg(windows)]
fn still_running_from(dir: &Path) -> bool {
    !crate::single::running_from(dir).is_empty()
}
#[cfg(not(windows))]
fn still_running_from(_dir: &Path) -> bool {
    false
}

/// Right before the installer runs (nothing plays, no write session can
/// start): what the play journal holds goes to the database, BT stops, the
/// journal writers finish and the database's log is folded into the file.
pub fn flush(st: &AppState) {
    plays::apply_pending(st);
    // On Windows the callback runs before ShellExecuteW, which can fail.
    // Permanent shutdown belongs to end_all_at_exit.
    st.bt.stop_for_update();
    st.writer.drain(Duration::from_secs(2));
    if let Ok(db) = st.db() {
        let _ = db.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
    }
}

/// This program's folder (what the installer replaces).
fn install_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

fn updater<R: Runtime>(app: &AppHandle<R>, st: &AppState) -> Result<Updater, String> {
    let st = st.clone();
    app.updater_builder().on_before_exit(move || flush(&st)).build().map_err(|e| format!("更新設定有誤：{e}"))
}

/// Install `update` (`bytes` its installer, checked again here). On success
/// the app is gone: it has started the installer and ended itself, and the
/// installer replaces the files once this process (and its lock) is gone
/// (`restart`: the new version opens when it is done). Err: why not now.
fn install(st: &AppState, update: &Update, bytes: &[u8], restart: bool) -> Result<(), String> {
    update.verify(bytes).map_err(|e| bad_package(&e))?;
    let admitted = admit(st, install_dir().as_deref())?;
    // the plugin runs `flush` (on_before_exit), starts the installer and ends the process
    let r = update.clone().restart_after_install(restart).install(bytes);
    drop(admitted);
    r.map_err(|e| format!("更新沒有開始（{e}）：請關掉 app 再打開一次"))
}

fn bad_package(e: &tauri_plugin_updater::Error) -> String {
    format!("下載的更新檔沒有通過簽章檢查，已丟棄，不會安裝（{e}）")
}

// ------------------------------------------------------------ the downloaded installer on disk

fn save(dir: &Path, update: &Update, bytes: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let file = dir.join(PACKAGE);
    let tmp = dir.join(format!("{PACKAGE}.part"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, &file)?;
    let saved = Saved { raw: update.raw_json.clone(), file: PACKAGE.into() };
    std::fs::write(dir.join(SAVED), serde_json::to_vec(&saved)?)?;
    Ok(file)
}

fn forget(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(SAVED));
    let _ = std::fs::remove_file(dir.join(PACKAGE));
    let _ = std::fs::remove_file(dir.join(format!("{PACKAGE}.part")));
}

/// The installer a previous run downloaded, if it is still a newer version
/// and its signature still checks out; anything else there is removed.
fn load(dir: &Path, updater: &Updater) -> Option<(Ready, Vec<u8>)> {
    let saved: Option<Saved> = std::fs::read(dir.join(SAVED)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let found = saved.and_then(|s| {
        let update = updater.restore_update(s.raw).ok()??;
        let file = dir.join(&s.file);
        let bytes = std::fs::read(&file).ok()?;
        update.verify(&bytes).ok()?;
        Some((Ready { update, file }, bytes))
    });
    if found.is_none() {
        forget(dir);
    }
    found
}

// ------------------------------------------------------------ what the app does

/// After start-up: an installer the last run downloaded is installed now
/// (自動更新; the new version opens), then the update URL is asked, and
/// again every hour while the app stays open.
pub fn start<R: Runtime>(app: AppHandle<R>, st: AppState) {
    let Some(u) = app.try_state::<Updates>() else { return };
    u.initialize_auto(&st);
    if !u.status().configured {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let u = app.state::<Updates>();
        {
            let _operation = u.operation.lock().await;
            restore(&app, &st, &u);
        }
        let _ = check(&app, &st, false).await;
        loop {
            tokio::time::sleep(CHECK_TICK).await;
            if u.due(&st, Instant::now()) {
                let _ = check(&app, &st, true).await;
            }
        }
    });
}

fn restore<R: Runtime>(app: &AppHandle<R>, st: &AppState, u: &Updates) {
    let Ok(updater) = updater(app, st) else { return };
    let mut cached = u.ready.lock().unwrap();
    match read_auto(st) {
        Ok(true) => {}
        Ok(false) => return forget(&u.dir),
        Err(_) => return,
    }
    let Some((ready, bytes)) = load(&u.dir, &updater) else { return };
    *cached = Some(ready.clone());
    *u.found.lock().unwrap() = Some(ready.update.clone());
    u.set(st, |s| s.offer(Some(Available::from(&ready.update)), true));
    drop(cached);
    if auto(st) {
        if let Err(why) = install(st, &ready.update, &bytes, true) {
            u.set(st, |s| s.waiting = Some(why));
        }
    }
}

/// Ask the update URL. Ok(Some): a newer version (自動更新 starts its
/// download in the background). `hourly`: only if it is still [`Updates::due`]
/// once the operation before it is over.
pub async fn check<R: Runtime>(app: &AppHandle<R>, st: &AppState, hourly: bool) -> Result<Option<Available>, String> {
    let u = app.state::<Updates>();
    let available = check_with(&u, st, hourly, async { updater(app, st)?.check().await.map_err(|e| format!("檢查更新失敗：{e}")) }).await?;
    let status = u.status();
    if available.is_some() && status.auto && !status.downloaded {
        spawn_download(app.clone(), st.clone());
    }
    Ok(available)
}

async fn check_with(u: &Updates, st: &AppState, hourly: bool, fetch: impl std::future::Future<Output = Result<Option<Update>, String>>) -> Result<Option<Available>, String> {
    let _operation = u.operation.lock().await;
    // while it waited, the button may have checked or a play started
    if hourly && !u.due(st, Instant::now()) {
        return Ok(None);
    }
    if !u.status().configured {
        return Err("這一版沒有設定更新網址".into());
    }
    u.set(st, |s| {
        s.checking = true;
        s.error = None;
    });
    let answer = fetch.await;
    *u.checked.lock().unwrap() = Some(Instant::now());
    match answer {
        Ok(Some(update)) => {
            let a = Available::from(&update);
            let mut cached = u.ready.lock().unwrap();
            let same = cached.as_ref().is_some_and(|r| r.matches(&update));
            if !same {
                // a newer version than the one downloaded: that one is not installed
                *cached = None;
                forget(&u.dir);
            }
            *u.found.lock().unwrap() = Some(update);
            let enabled = auto(st);
            u.set(st, |s| {
                s.auto = enabled;
                s.offer(Some(a.clone()), same);
            });
            drop(cached);
            st.emit("update-available", &a);
            Ok(Some(a))
        }
        Ok(None) => {
            let mut cached = u.ready.lock().unwrap();
            *cached = None;
            *u.found.lock().unwrap() = None;
            forget(&u.dir);
            let enabled = auto(st);
            u.set(st, |s| {
                s.auto = enabled;
                s.offer(None, false);
            });
            Ok(None)
        }
        Err(e) => {
            u.set(st, |s| {
                s.checking = false;
                s.error = Some(e.clone());
            });
            Err(e)
        }
    }
}

/// Verify the offered package and cache it only if auto-update is still on.
async fn download<R: Runtime>(app: &AppHandle<R>, st: &AppState) -> Result<(Update, Vec<u8>), String> {
    let u = app.state::<Updates>();
    let update = u.found.lock().unwrap().clone().ok_or("沒有可以安裝的新版本：請先檢查更新")?;
    if let Some(r) = u.ready.lock().unwrap().clone().filter(|r| r.matches(&update)) {
        if let Ok(bytes) = std::fs::read(&r.file) {
            if r.update.verify(&bytes).is_ok() {
                return Ok((r.update, bytes));
            }
        }
    }
    u.set(st, |s| {
        s.downloading = Some((0, None));
        s.error = None;
    });
    let mut got = 0u64;
    let mut last = std::time::Instant::now();
    let r = update
        .download(
            |n, total| {
                got += n as u64;
                if last.elapsed() > Duration::from_millis(250) {
                    last = std::time::Instant::now();
                    u.set(st, |s| s.downloading = Some((got, total)));
                }
            },
            || {},
        )
        .await;
    let bytes = match r {
        Ok(b) => b,
        Err(e) => {
            let msg = match e {
                tauri_plugin_updater::Error::Minisign(_)
                | tauri_plugin_updater::Error::SignatureUtf8(_)
                | tauri_plugin_updater::Error::MissingSignedVersion
                | tauri_plugin_updater::Error::SignedVersionMismatch { .. } => bad_package(&e),
                e => format!("下載更新失敗：{e}"),
            };
            u.set(st, |s| {
                s.downloading = None;
                s.error = Some(msg.clone());
            });
            return Err(msg);
        }
    };
    let mut cached = u.ready.lock().unwrap();
    let mut downloaded = false;
    if auto(st) {
        match save(&u.dir, &update, &bytes) {
            Ok(file) => {
                *cached = Some(Ready { update: update.clone(), file });
                downloaded = true;
            }
            Err(e) => u.set(st, |s| s.error = Some(format!("存不下更新檔：{e}"))),
        }
    }
    u.set(st, |s| {
        s.downloading = None;
        s.downloaded = downloaded;
    });
    Ok((update, bytes))
}

fn spawn_download<R: Runtime>(app: AppHandle<R>, st: AppState) {
    tauri::async_runtime::spawn(async move {
        let u = app.state::<Updates>();
        let _operation = u.operation.lock().await;
        let Some(signature) = u.found.lock().unwrap().as_ref().map(|f| f.signature.clone()) else { return };
        if auto(&st) && u.count_download(&signature) {
            let _ = download(&app, &st).await;
        }
    });
}

/// 「立即更新」: download (or take the one already downloaded), check, and
/// install; the new version opens. Err: why not (nothing changed).
pub async fn install_now<R: Runtime>(app: &AppHandle<R>, st: &AppState) -> Result<(), String> {
    let u = app.state::<Updates>();
    let _operation = u.operation.try_lock().map_err(|_| "正在檢查或下載更新，請稍後再試")?;
    // say why it waits before downloading anything
    drop(admit(st, install_dir().as_deref()).inspect_err(|why| u.set(st, |s| s.waiting = Some(why.clone())))?);
    let (update, bytes) = download(app, st).await?;
    u.set(st, |s| s.waiting = None);
    install(st, &update, &bytes, true).inspect_err(|why| u.set(st, |s| s.waiting = Some(why.clone())))
}

/// The app closes (after every play was ended, `plays::end_all_at_exit`):
/// with 自動更新 on, a downloaded installer is installed now, unless
/// something played when the app was closed or Trakt is being written to;
/// then it waits for the next close or start. The app does not reopen.
pub fn at_exit<R: Runtime>(app: &AppHandle<R>, st: &AppState, was_playing: bool) {
    let Some(u) = app.try_state::<Updates>() else { return };
    let Ok(_operation) = u.operation.try_lock() else { return };
    if was_playing || !auto(st) {
        return;
    }
    let Some(ready) = u.ready.lock().unwrap().clone() else { return };
    let Ok(bytes) = std::fs::read(&ready.file) else { return };
    let _ = install(st, &ready.update, &bytes, false);
}

// ------------------------------------------------------------ commands

type R<T> = Result<T, String>;

#[tauri::command]
pub fn update_status(app: AppHandle) -> Status {
    app.state::<Updates>().status()
}

/// 設定 →「檢查更新」.
#[tauri::command]
pub async fn update_check(app: AppHandle, state: tauri::State<'_, AppState>) -> R<Option<Available>> {
    app.state::<Updates>().allow_downloads();
    check(&app, &state, false).await
}

/// The prompt's 「立即更新」: on success the app closes and the new version opens.
#[tauri::command]
pub async fn update_install(app: AppHandle, state: tauri::State<'_, AppState>) -> R<()> {
    install_now(&app, &state).await
}

/// 設定 → 自動更新 (refused while Trakt is being written to, like every setting).
#[tauri::command(async)]
pub fn set_auto_update(app: AppHandle, state: tauri::State<AppState>, enabled: bool) -> R<bool> {
    // Publish the setting and cached installer in the same order as the writes.
    let u = app.state::<Updates>();
    let mut cached = u.ready.lock().unwrap();
    let db = state.db().map_err(|e| format!("{e:#}"))?;
    db.immediate(|| {
        gate::ensure_idle(&db)?;
        db.set_setting(S_AUTO_UPDATE, if enabled { "1" } else { "0" })
    })
    .map_err(|e| format!("{e:#}"))?;
    if !enabled {
        *cached = None;
        forget(&u.dir);
    }
    u.set(&state, |s| {
        s.auto = enabled;
        s.downloaded = cached.is_some();
    });
    if enabled {
        u.allow_downloads();
    }
    if enabled && cached.is_none() && u.found.lock().unwrap().is_some() {
        spawn_download(app.clone(), (*state).clone());
    }
    Ok(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plays::tests::{app, app_with_a_play, end_session, progress, write_session};
    use crate::plays::{end, Cause, Key, Taken};

    /// The same rule as every command (config_tests): while Trakt is being
    /// written to, the switch is refused, and an install never starts (it
    /// first takes the write session's lock, `admit`).
    #[test]
    fn update_commands_are_refused_while_sending() {
        let src = include_str!("updates.rs").replace("\r\n", "\n");
        let body = |cmd: &str| src.split(&format!("fn {cmd}")).nth(1).unwrap().split("\n}\n").next().unwrap().to_string();
        assert!(body("set_auto_update").contains("gate::ensure_idle(&db)"));
        assert!(body("update_install").contains("install_now("));
        assert!(body("install_now").contains("admit(st"));
        let inst = src.split("\nfn install(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(inst.find("admit(st").unwrap() < inst.find(".install(bytes)").unwrap());
    }

    #[test]
    fn auto_update_is_on_unless_switched_off() {
        let tmp = tempfile::tempdir().unwrap();
        let st = app(tmp.path());
        let u = Updates::new(tmp.path().join("updates"), "1", true);
        u.initialize_auto(&st);
        u.set(&st, |s| s.checking = true);
        assert!(u.status().auto);
        st.db().unwrap().set_setting(S_AUTO_UPDATE, "0").unwrap();
        u.initialize_auto(&st);
        assert!(!u.status().auto);
        st.db().unwrap().set_setting(S_AUTO_UPDATE, "1").unwrap();
        assert!(auto(&st));
        st.db().unwrap().conn.execute("UPDATE settings SET value = x'ff' WHERE key = ?1", [S_AUTO_UPDATE]).unwrap();
        assert!(read_auto(&st).is_err());
        assert!(!auto(&st));
    }

    #[test]
    fn removing_an_offer_waits_for_the_in_flight_download_to_publish() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let tmp = tempfile::tempdir().unwrap();
        let st = app(tmp.path());
        let u = Updates::new(tmp.path().join("updates"), "1", true);
        let downloading = u.operation.try_lock().unwrap();
        let mut check = std::pin::pin!(check_with(&u, &st, false, async { Ok(None) }));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(check.as_mut().poll(&mut cx).is_pending());
        std::fs::create_dir_all(&u.dir).unwrap();
        std::fs::write(u.dir.join(PACKAGE), b"old installer").unwrap();
        u.set(&st, |s| s.downloaded = true);
        drop(downloading);
        assert!(matches!(check.as_mut().poll(&mut cx), std::task::Poll::Ready(Ok(None))));
        assert!(!u.status().downloaded);
        assert!(!u.dir.join(PACKAGE).exists());
    }

    #[test]
    fn asks_again_an_hour_after_the_last_check_but_not_during_a_play() {
        let (tmp, st, a, _) = app_with_a_play(40.0);
        let u = Updates::new(tmp.path().join("updates"), "1", true);
        // a check that failed counts too: the next one is an hour later
        assert!(tauri::async_runtime::block_on(check_with(&u, &st, false, async { Err("offline".into()) })).is_err());
        let checked = u.checked.lock().unwrap().unwrap();
        assert!(!u.due(&st, checked + CHECK_EVERY), "something plays");
        end(&st, &a, Cause::Player(Ok(progress(50.0)))).unwrap();
        assert!(!u.due(&st, checked + CHECK_EVERY - Duration::from_secs(1)));
        assert!(u.due(&st, checked + CHECK_EVERY));
    }

    #[test]
    fn a_release_that_keeps_failing_is_not_downloaded_every_hour() {
        let u = Updates::new(PathBuf::new(), "1", true);
        for _ in 0..MAX_DOWNLOADS {
            assert!(u.count_download("first"));
        }
        assert!(!u.count_download("first"));
        assert!(u.count_download("replacement"), "another release starts its own count");
        for _ in 1..MAX_DOWNLOADS {
            assert!(u.count_download("replacement"));
        }
        assert!(!u.count_download("replacement"));
        assert!(!u.count_download("first"), "offered again, the first keeps its count");
        u.allow_downloads();
        assert!(u.count_download("first") && u.count_download("replacement"));
    }

    /// An hourly check that waited for another operation looks again whether
    /// it is due: the button may have checked meanwhile, or a play started.
    #[test]
    fn a_waiting_hourly_check_is_dropped_when_it_is_no_longer_due() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let (tmp, st, a, _) = app_with_a_play(40.0);
        let u = Updates::new(tmp.path().join("updates"), "1", true);
        let asked = std::cell::Cell::new(0);
        let hourly = || {
            check_with(&u, &st, true, async {
                asked.set(asked.get() + 1);
                Ok(None)
            })
        };
        let mut cx = Context::from_waker(Waker::noop());

        // never checked, but something plays when its turn comes
        let running = u.operation.try_lock().unwrap();
        let mut check = std::pin::pin!(hourly());
        assert!(check.as_mut().poll(&mut cx).is_pending());
        drop(running);
        assert!(matches!(check.as_mut().poll(&mut cx), Poll::Ready(Ok(None))));
        assert_eq!(asked.get(), 0);

        end(&st, &a, Cause::Player(Ok(progress(50.0)))).unwrap();
        // the button's check ends while the hourly one waits
        let running = u.operation.try_lock().unwrap();
        let mut check = std::pin::pin!(hourly());
        assert!(check.as_mut().poll(&mut cx).is_pending());
        *u.checked.lock().unwrap() = Some(Instant::now());
        drop(running);
        assert!(matches!(check.as_mut().poll(&mut cx), Poll::Ready(Ok(None))));
        assert_eq!(asked.get(), 0);

        // still due: it asks
        *u.checked.lock().unwrap() = None;
        assert!(tauri::async_runtime::block_on(hourly()).is_ok());
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn install_blocker_belongs_only_to_the_current_release() {
        let release = |version: &str, signature: &str| Some(Available { version: version.into(), signature: signature.into(), notes: None, date: None });
        let mut s = Status { waiting: Some(WAIT_PLAYER_OPEN.into()), available: release("2", "first"), ..Default::default() };
        s.offer(release("2", "first"), true);
        assert_eq!(s.waiting.as_deref(), Some(WAIT_PLAYER_OPEN));
        s.offer(release("2", "first"), false);
        assert_eq!(s.waiting.as_deref(), Some(WAIT_PLAYER_OPEN));
        s.offer(release("2", "replacement"), false);
        assert!(s.waiting.is_none() && !s.downloaded);
        s.waiting = Some(WAIT_WRITING.into());
        s.offer(release("3", "replacement"), false);
        assert!(s.waiting.is_none() && !s.downloaded);
        s.waiting = Some(WAIT_WRITING.into());
        s.offer(None, false);
        assert!(s.waiting.is_none() && s.available.is_none());
    }

    #[test]
    fn failed_installer_launch_leaves_bt_and_progress_writes_available() {
        let tmp = tempfile::tempdir().unwrap();
        let st = app(tmp.path());
        let admitted = admit(&st, None).unwrap();
        flush(&st);
        // Returning from the plugin instead of terminating drops admission.
        drop(admitted);
        st.bt.switch(true, || Ok(()), || {}).unwrap();
        let a = crate::plays::Active::new(1, "after-update".into(), anime_core::journal::PlayKind::File, "unused".into());
        a.sample(&st, &progress(35.0));
        st.writer.drain(Duration::from_secs(5));
        assert_eq!(st.journal().read("after-update").unwrap().sample.percent, Some(35.0));
    }

    #[test]
    fn the_placeholder_url_is_not_an_update_url() {
        assert!(!configured(&[]));
        assert!(!configured(&["https://updates.invalid/anime-desktop/latest.json".into()]));
        assert!(!configured(&["https://UPDATES.INVALID:443/x".into()]));
        assert!(!configured(&["not a url".into()]));
        assert!(configured(&["https://github.com/o/r/releases/latest/download/latest.json".into()]));
        assert!(configured(&["http://127.0.0.1:8765/latest.json".into()]));
    }

    /// The shipped tauri.conf.json: a public key, a placeholder update URL
    /// (the release repo is given when building; no name is written in),
    /// only https, a version-bound signature, a passive install, and update
    /// packages made by the build.
    #[test]
    fn the_shipped_config_has_a_placeholder_url_and_a_public_key() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let up = &conf["plugins"]["updater"];
        let eps: Vec<String> = up["endpoints"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        assert_eq!(eps, ["https://updates.invalid/RELEASE_REPO/releases/latest/download/latest.json"]);
        assert!(!configured(&eps));
        assert!(!up["pubkey"].as_str().unwrap().is_empty());
        assert_eq!(up["dangerousInsecureTransportProtocol"].as_bool(), None);
        assert_eq!(up["requireSignedVersion"].as_bool(), Some(true));
        assert_eq!(up["windows"]["installMode"].as_str(), Some("passive"));
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"].as_bool(), Some(true));
        // one version for the app and the update check: Cargo.toml's
        assert!(conf.get("version").is_none());
    }

    /// The uninstaller keeps the user's data (no check box, nothing under %APPDATA% removed).
    #[test]
    fn the_uninstaller_never_removes_the_users_data() {
        let nsi = include_str!("../nsis/installer.nsi");
        let hooks = include_str!("../nsis/hooks.nsh");
        for s in [nsi, hooks] {
            assert!(!s.contains("DeleteAppDataCheckbox"));
            assert!(!s.to_lowercase().contains("rmdir /r \"$appdata"), "nothing under %APPDATA% is removed");
        }
        assert!(hooks.contains(r#"RMDir /r "$LOCALAPPDATA\${BUNDLEID}\updates""#));
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let nsis = &conf["bundle"]["windows"]["nsis"];
        assert_eq!(nsis["template"].as_str(), Some("nsis/installer.nsi"));
        assert_eq!(nsis["installerHooks"].as_str(), Some("nsis/hooks.nsh"));
        assert_eq!(nsis["installMode"].as_str(), Some("currentUser"));
    }

    #[test]
    fn a_program_is_under_the_app_folder_in_any_case_or_slash() {
        let dir = Path::new(r"C:\Users\a\AppData\Local\anime-desktop");
        assert!(crate::single::is_under(r"C:\Users\a\AppData\Local\anime-desktop\mpv\mpv.exe", dir));
        assert!(crate::single::is_under(r"c:/users/A/appdata/local/ANIME-DESKTOP/mpv/mpv.exe", dir));
        assert!(!crate::single::is_under(r"C:\Users\a\AppData\Local\anime-desktop-old\mpv.exe", dir));
        assert!(!crate::single::is_under(r"C:\Users\a\scoop\apps\mpv\current\mpv.exe", dir));
        assert!(!crate::single::is_under(r"C:\Users\a\AppData\Local\anime-desktop", dir));
    }

    /// While Trakt is being written to, no update is installed; once the
    /// session is over it may be.
    #[test]
    fn no_update_during_a_trakt_write_session() {
        let tmp = tempfile::tempdir().unwrap();
        let st = app(tmp.path());
        let s = write_session(&st);
        // the session's own OS lock, held as a running session holds it
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(s.lock_path()).unwrap();
        lock.lock().unwrap();
        assert_eq!(admit(&st, None).err().as_deref(), Some(WAIT_WRITING));
        // nothing was closed by the refusal: plays may start
        assert!(st.plays.start(Key::File(1)).is_ok());
        end_session(&s);
        drop(lock);
        let a = admit(&st, None).unwrap();
        // and while it is admitted, no write session can start (its lock is held)
        let db = st.db().unwrap();
        assert!(gate::admit_media(&db, Duration::ZERO).is_err());
        drop(a);
        assert!(gate::admit_media(&db, Duration::ZERO).is_ok());
    }

    /// While anything plays (or a 播放 is starting), no update is
    /// installed; once admitted, no play starts until the update is given up.
    #[test]
    fn no_update_while_playing_and_no_play_while_updating() {
        let (_tmp, st, a, _w) = app_with_a_play(40.0);
        assert_eq!(admit(&st, None).err().as_deref(), Some(WAIT_PLAYING));
        assert!(end(&st, &a, Cause::Player(Ok(progress(50.0)))).is_some());
        {
            let starting = st.plays.start(Key::File(2)).ok().unwrap();
            assert_eq!(admit(&st, None).err().as_deref(), Some(WAIT_PLAYING), "a 播放 is starting");
            drop(starting);
        }
        let admitted = admit(&st, None).unwrap();
        assert!(matches!(st.plays.start(Key::File(3)), Err(Taken::Updating)));
        assert!(matches!(st.plays.start(Key::Item(a.item_id.unwrap())), Err(Taken::Updating)));
        drop(admitted);
        assert!(st.plays.start(Key::File(3)).is_ok(), "the update did not start: plays again");
    }

    /// Something still running from the app's folder (the bundled mpv)
    /// holds the update back, and gives back what was closed.
    #[cfg(windows)]
    #[test]
    fn no_update_while_a_program_runs_from_the_app_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let st = app(tmp.path());
        let dir = tmp.path().join("app");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("held.exe");
        std::fs::copy(r"C:\Windows\System32\PING.EXE", &exe).unwrap();
        let mut child = std::process::Command::new(&exe).args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let r = admit(&st, Some(&dir)).err();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(r.as_deref(), Some(WAIT_PLAYER_OPEN));
        assert!(st.plays.start(Key::File(1)).is_ok());
        assert!(admit(&st, Some(&dir)).is_ok());
    }

    /// Before the installer runs, a play's end that waited in the journal
    /// (it ended during a Trakt write session) is in the database.
    #[test]
    fn flush_puts_what_the_journal_holds_in_the_database() {
        let (_tmp, st, a, w) = app_with_a_play(40.0);
        let session = write_session(&st);
        assert!(end(&st, &a, Cause::Player(Ok(progress(50.0)))).unwrap().waiting);
        assert_eq!(anime_core::store::events(&st.db().unwrap(), w).unwrap().len(), 0);
        end_session(&session);
        let admitted = admit(&st, None).unwrap();
        flush(&st);
        assert_eq!(anime_core::store::events(&st.db().unwrap(), w).unwrap().len(), 1);
        assert!(st.journal().all().is_empty());
        drop(admitted);
    }
}
