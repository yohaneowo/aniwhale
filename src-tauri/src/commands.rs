//! Tauri commands: thin wrappers over anime-core. Rules worth knowing:
//! * Nothing here returns a Trakt token to the web view.
//! * Trakt writes only go through `confirm_plan_live` → `gate::confirm_live`,
//!   one exclusive write session at a time.
//! * Every command that changes something starts with `idle!`: while a write
//!   session runs it answers "正在送出，請稍候" before doing any work. The
//!   guarantee itself is in the database (triggers, `Db::set_session_guard`),
//!   so a change can never land in the middle of a session.

use crate::media_cmds::{self, PlayStarted};
use crate::plays;
use crate::state::{AppState, S_CLIENT_ID, S_MPV, S_REDIRECT};
use anime_core::bangumi::{self, CalendarDay};
use anime_core::gate::{self, Outcome};
use anime_core::library::{self, ScanReport};
use anime_core::mapping::Candidate;
use anime_core::model::{EpisodeEvent, Kind};
use anime_core::player;
use anime_core::store::{self, FileRow, Folder, MappingRow, Shelf, StoredPlan, Work, WriteLogRow};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::auth::callback_addr;
use anime_core::trakt::write::{bodies, Body};
use anime_core::trakt::{client_id_or_builtin, redirect_or_default, saved_client_id};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::PathBuf;
use tauri::{AppHandle, State};

type R<T> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

macro_rules! db {
    ($s:expr) => {
        $s.db().map_err(err)?
    };
}

/// Refuse while a write session runs (owner decision 2026-11-27).
macro_rules! idle {
    ($db:expr) => {
        gate::ensure_idle(&$db).map_err(err)?
    };
}

// ------------------------------------------------------------ app & settings

#[derive(Serialize)]
pub struct AppStatus {
    live_write: bool,
    pending_plans: usize,
    sending: bool,
}

/// Header refreshes also run during a send. Keep Settings-only work off this path.
#[tauri::command(async)]
pub fn app_status(state: State<AppState>) -> R<AppStatus> {
    read_app_status(&state)
}

fn read_app_status(state: &AppState) -> R<AppStatus> {
    let db = db!(state);
    Ok(AppStatus {
        live_write: gate::live_write_enabled(&db).map_err(err)?,
        pending_plans: store::count_plans(&db, "pending").map_err(err)?,
        // Checks the session lock and recovers abandoned sends, just like app_info.
        sending: gate::sending(&db).map_err(err)?,
    })
}

#[derive(Serialize)]
pub struct AppInfo {
    version: &'static str,
    data_dir: String,
    live_write: bool,
    trakt_client_id_set: bool,
    trakt_logged_in: bool,
    mpv_path: Option<String>,
    tables_loaded: bool,
    pending_plans: usize,
    /// a write session runs (here or in another window): the app is locked
    sending: bool,
    /// a send that died half way: the owner should re-check against Trakt
    interrupted_plans: usize,
    /// items waiting for a read-back or the owner (待對帳)
    holds: usize,
    show_rating_write: bool,
    trakt_account: Option<String>,
}

#[tauri::command(async)]
pub fn app_info(state: State<AppState>) -> R<AppInfo> {
    read_app_info(&state)
}

fn read_app_info(state: &AppState) -> R<AppInfo> {
    let db = db!(state);
    let trakt = state.trakt(&db).map_err(err)?;
    let mpv = player::find_mpv(db.setting(S_MPV).map_err(err)?.as_deref());
    Ok(AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        data_dir: state.data_dir.to_string_lossy().to_string(),
        live_write: gate::live_write_enabled(&db).map_err(err)?,
        trakt_client_id_set: !trakt.client_id.is_empty(),
        trakt_logged_in: trakt.logged_in(),
        mpv_path: mpv.map(|p| p.to_string_lossy().to_string()),
        tables_loaded: !state.tables().map_err(err)?.is_empty(),
        pending_plans: store::count_plans(&db, "pending").map_err(err)?,
        sending: gate::sending(&db).map_err(err)?,
        interrupted_plans: store::count_plans(&db, "interrupted").map_err(err)?,
        holds: store::holds(&db).map_err(err)?.len(),
        show_rating_write: store::show_rating_write(&db).map_err(err)?,
        trakt_account: store::account_name(&db).map_err(err)?,
    })
}

#[derive(Serialize)]
pub struct Settings {
    /// the owner's own Client ID (設定 → 進階); empty = the built-in one
    trakt_client_id: String,
    /// the owner's own redirect (設定 → 進階); empty = the default one
    trakt_redirect_uri: String,
    trakt_default_redirect_uri: &'static str,
    mpv_path: String,
    live_write: bool,
    show_rating_write: bool,
}

#[tauri::command(async)]
pub fn settings_get(state: State<AppState>) -> R<Settings> {
    let db = db!(state);
    Ok(Settings {
        // a retired id shows as empty: the built-in one is in use
        trakt_client_id: saved_client_id(db.setting(S_CLIENT_ID).map_err(err)?.as_deref()).to_string(),
        trakt_redirect_uri: db.setting(S_REDIRECT).map_err(err)?.unwrap_or_default().trim().to_string(),
        trakt_default_redirect_uri: anime_core::trakt::DEFAULT_REDIRECT,
        mpv_path: db.setting(S_MPV).map_err(err)?.unwrap_or_default(),
        live_write: gate::live_write_enabled(&db).map_err(err)?,
        show_rating_write: store::show_rating_write(&db).map_err(err)?,
    })
}

#[tauri::command(async)]
pub fn settings_set(state: State<AppState>, key: String, value: String) -> R<()> {
    let db = db!(state);
    idle!(db);
    let value = value.trim().to_string();
    match key.as_str() {
        S_CLIENT_ID => {
            // a login still waiting belongs to the old app and redirect
            state.login.cancel();
            // empty = back to the built-in Client ID
            let old = client_id_or_builtin(db.setting(S_CLIENT_ID).map_err(err)?.as_deref());
            db.immediate(|| {
                if old != client_id_or_builtin(Some(&value)) {
                    // a token belongs to the app that issued it
                    store::set_account(&db, None)?;
                    state.trakt(&db)?.logout()?;
                }
                db.set_setting(S_CLIENT_ID, &value)
            })
            .map_err(err)
        }
        S_REDIRECT => {
            // empty = back to the default redirect
            callback_addr(&redirect_or_default(Some(&value))).map_err(err)?;
            state.login.cancel();
            db.set_setting(S_REDIRECT, &value).map_err(err)
        }
        S_MPV => {
            if !value.is_empty() && !PathBuf::from(&value).is_file() {
                return Err(format!("找不到 {value}"));
            }
            db.set_setting(S_MPV, &value).map_err(err)
        }
        _ => Err(format!("不能改這個設定：{key}")),
    }
}

/// Live Trakt writing. Off by default; even when on, every write still needs
/// the owner to confirm the diff (see gate.rs). Refused while sending.
#[tauri::command(async)]
pub fn set_live_write(state: State<AppState>, enabled: bool) -> R<bool> {
    let db = db!(state);
    idle!(db);
    gate::set_live_write(&db, enabled).map_err(err)?;
    gate::live_write_enabled(&db).map_err(err)
}

/// Write the show rating too (optional, off by default): off, the diff only
/// says what to set on the Trakt website.
#[tauri::command(async)]
pub fn set_show_rating_write(state: State<AppState>, enabled: bool) -> R<bool> {
    let db = db!(state);
    idle!(db);
    gate::set_show_rating_write(&db, enabled).map_err(err)?;
    store::show_rating_write(&db).map_err(err)
}

// ------------------------------------------------------------ Trakt login

#[derive(Serialize)]
pub struct TraktStatus {
    client_id_set: bool,
    logged_in: bool,
    username: Option<String>,
    error: Option<String>,
    /// a login is waiting for the browser (it can be cancelled)
    login_pending: bool,
}

#[tauri::command(async)]
pub fn trakt_status(state: State<AppState>, check: bool) -> R<TraktStatus> {
    let db = db!(state);
    let t = state.trakt(&db).map_err(err)?;
    let logged_in = t.logged_in();
    let mut username = store::account_name(&db).map_err(err)?;
    let mut error = None;
    if logged_in && check {
        match t.whoami() {
            Ok(u) if store::account_id(&db).map_err(err)?.as_deref() == Some(u.id.as_str()) => username = Some(u.name),
            Ok(u) => error = Some(format!("目前的 token 屬於 {}，和登入時記下的帳號不同：差異不會送出，請登出再登入", u.name)),
            Err(e) => error = Some(err(e)),
        }
    }
    if logged_in && username.is_none() && error.is_none() {
        error = Some("不知道登入的是哪個 Trakt 帳號，請登出再登入一次".into());
    }
    Ok(TraktStatus { client_id_set: !t.client_id.is_empty(), logged_in, username, error, login_pending: state.login.pending() })
}

/// Login: the token is only kept once Trakt said whose it is, and in the
/// same step every pending diff of another account is voided (review 2H2).
#[tauri::command(async)]
pub fn trakt_login(app: AppHandle, state: State<AppState>) -> R<TraktStatus> {
    use tauri_plugin_opener::OpenerExt;
    let db = db!(state);
    idle!(db);
    let t = state.trakt(&db).map_err(err)?;
    // ends a login still waiting; 「取消登入」 ends this one (trakt_login_cancel)
    let attempt = state.login.begin().map_err(err)?;
    let tok = t.login(&attempt, |url| app.opener().open_url(url, None::<&str>).map_err(|e| anyhow::anyhow!("打不開瀏覽器：{e}"))).map_err(err)?;
    let who = match t.whoami() {
        Ok(u) => u,
        Err(e) => {
            t.forget_token(&tok);
            return Err(format!("Trakt 授權成功，但讀不到你的 Trakt 使用者 ID，這次登入沒有保存：{}", err(e)));
        }
    };
    let saved = db.immediate(|| {
        gate::ensure_idle(&db)?;
        attempt.check()?; // cancelled while Trakt was asked whose token it is
        store::set_account(&db, Some((&who.id, &who.name)))?;
        t.keep_token(&tok)
    });
    if let Err(e) = saved {
        t.forget_token(&tok);
        return Err(err(e));
    }
    Ok(TraktStatus { client_id_set: true, logged_in: true, username: Some(who.name), error: None, login_pending: false })
}

/// 「取消登入」: stop waiting for the browser now. On return port 8765 is
/// closed and the login's state and PKCE verifier are void; 「登入 Trakt」
/// works again at once. Not refused while sending: it only stops a login.
#[tauri::command(async)]
pub fn trakt_login_cancel(state: State<AppState>) -> R<bool> {
    Ok(state.login.cancel())
}

/// 「重新打開授權頁」: the waiting login's trakt.tv page again, for a
/// browser tab that was closed. False when no login is waiting.
#[tauri::command(async)]
pub fn trakt_login_reopen(app: AppHandle, state: State<AppState>) -> R<bool> {
    use tauri_plugin_opener::OpenerExt;
    let Some(url) = state.login.authorize_url() else { return Ok(false) };
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("打不開瀏覽器：{e}"))?;
    Ok(true)
}

#[tauri::command(async)]
pub fn trakt_logout(state: State<AppState>) -> R<()> {
    let db = db!(state);
    idle!(db);
    let t = state.trakt(&db).map_err(err)?;
    db.immediate(|| {
        store::set_account(&db, None)?;
        t.logout()
    })
    .map_err(err)
}

// ------------------------------------------------------------ Bangumi

const CALENDAR_KEY: &str = "bangumi_calendar";
const CALENDAR_TTL_HOURS: i64 = 6;

#[derive(Serialize)]
pub struct Calendar {
    fetched_at: String,
    days: Vec<CalendarDay>,
    stale: bool,
}

#[tauri::command(async)]
pub fn calendar(state: State<AppState>, refresh: bool) -> R<Calendar> {
    let db = db!(state);
    let cached = db.cache_get(CALENDAR_KEY).map_err(err)?;
    let fresh_enough =
        cached.as_ref().is_some_and(|(_, at)| chrono::DateTime::parse_from_rfc3339(at).is_ok_and(|t| chrono::Utc::now().signed_duration_since(t).num_hours() < CALENDAR_TTL_HOURS));
    if !refresh && fresh_enough {
        let (v, at) = cached.unwrap();
        return Ok(Calendar { fetched_at: at, days: serde_json::from_str(&v).map_err(|e| e.to_string())?, stale: false });
    }
    match bangumi::calendar(state.http.as_ref()) {
        Ok(days) => {
            db.cache_put(CALENDAR_KEY, &serde_json::to_string(&days).map_err(|e| e.to_string())?).map_err(err)?;
            Ok(Calendar { fetched_at: anime_core::db::now(), days, stale: false })
        }
        Err(e) => match cached {
            Some((v, at)) => Ok(Calendar { fetched_at: at, days: serde_json::from_str(&v).map_err(|e| e.to_string())?, stale: true }),
            None => Err(err(e)),
        },
    }
}

#[tauri::command(async)]
pub fn bangumi_subject(state: State<AppState>, bgm_id: u64) -> R<store::NewWork> {
    bangumi::subject(state.http.as_ref(), bgm_id).map_err(err)
}

// ------------------------------------------------------------ shelf

#[tauri::command(async)]
pub fn add_work(state: State<AppState>, bgm_id: u64, shelf: Option<String>) -> R<Work> {
    let db = db!(state);
    idle!(db);
    let w = bangumi::subject(state.http.as_ref(), bgm_id).map_err(err)?;
    let id = store::upsert_work(&db, &w).map_err(err)?;
    if let Some(s) = shelf.as_deref().and_then(Shelf::parse) {
        store::set_shelf(&db, id, Some(s)).map_err(err)?;
    }
    store::work(&db, id).map_err(err)
}

#[derive(Serialize)]
pub struct ShelfItem {
    work: Work,
    mapping_status: Option<String>,
    files: usize,
    watched: usize,
    pending_plan: bool,
}

#[tauri::command(async)]
pub fn shelf(state: State<AppState>) -> R<Vec<ShelfItem>> {
    let db = db!(state);
    let pending: BTreeSet<i64> = store::plans(&db, &["pending"], 100_000).map_err(err)?.into_iter().map(|p| p.work_id).collect();
    let mut out = vec![];
    for w in store::works(&db).map_err(err)? {
        out.push(ShelfItem {
            mapping_status: store::mapping(&db, w.id).map_err(err)?.map(|m| m.status.as_str().to_string()),
            files: store::files_of_work(&db, w.id).map_err(err)?.len(),
            watched: store::watched_episodes(&db, w.id).map_err(err)?.len(),
            pending_plan: pending.contains(&w.id),
            work: w,
        });
    }
    Ok(out)
}

#[derive(Serialize)]
pub struct EpisodeRow {
    ep: u32,
    watched: bool,
    files: Vec<FileRow>,
}

fn group_episodes(declared: Option<u32>, files: Vec<FileRow>, watched: &std::collections::BTreeSet<u32>) -> (Vec<EpisodeRow>, Vec<FileRow>) {
    let max_file_ep = files.iter().filter_map(|f| f.episode).max().unwrap_or(0);
    let n = declared.unwrap_or(0).max(max_file_ep).max(watched.last().copied().unwrap_or(0));
    let mut episodes: Vec<_> = (1..=n).map(|ep| EpisodeRow { ep, watched: watched.contains(&ep), files: Vec::new() }).collect();
    let mut other_files = Vec::new();
    // Keep the path order from files_of_work within each episode.
    for file in files {
        match file.episode {
            None => other_files.push(file),
            Some(0) => continue, // Rows start at 1 and only unnumbered files belong in other_files.
            Some(ep) => {
                let group = &mut episodes[(ep - 1) as usize].files;
                // Most episodes have one file. Avoid reserving spare FileRows for each one.
                if group.is_empty() {
                    *group = vec![file];
                } else {
                    group.push(file);
                }
            }
        }
    }
    (episodes, other_files)
}

#[test]
fn work_detail_keeps_file_order_and_skips_episode_zero() {
    let file =
        |path: &str, episode| FileRow { id: 1, folder_id: 1, path: path.into(), size: 1024, episode, position_sec: Some(30.0), duration_sec: Some(120.0), percent: Some(25.0) };
    let files = vec![file("zero", Some(0)), file("a", Some(3)), file("b", Some(3)), file("y", None), file("z", None)];
    let (rows, other) = group_episodes(Some(2), files, &std::collections::BTreeSet::from([1]));
    let summary: Vec<_> = rows.iter().map(|r| (r.ep, r.watched, r.files.len())).collect();
    assert_eq!(summary, [(1, true, 0), (2, false, 0), (3, false, 2)]);
    assert_eq!(rows[2].files, [file("a", Some(3)), file("b", Some(3))]);
    assert_eq!(other, [file("y", None), file("z", None)]);
}

#[test]
fn work_detail_includes_declared_and_watched_episodes_without_files() {
    assert!(group_episodes(None, vec![], &std::collections::BTreeSet::new()).0.is_empty());
    assert_eq!(group_episodes(Some(12), vec![], &std::collections::BTreeSet::from([1])).0.len(), 12);
    let (rows, _) = group_episodes(Some(2), vec![], &std::collections::BTreeSet::from([4]));
    assert_eq!(rows.len(), 4);
    assert!(rows[3].watched && rows[3].files.is_empty());
}

#[derive(Serialize)]
pub struct WorkDetail {
    work: Work,
    mapping: Option<MappingRow>,
    episodes: Vec<EpisodeRow>,
    other_files: Vec<FileRow>,
    folders: Vec<Folder>,
    rating: Option<u8>,
    plans: Vec<PlanView>,
}

#[tauri::command(async)]
pub fn work_detail(state: State<AppState>, id: i64) -> R<WorkDetail> {
    let db = db!(state);
    let work = store::work(&db, id).map_err(err)?;
    let files = store::files_of_work(&db, id).map_err(err)?;
    let watched = store::watched_episodes(&db, id).map_err(err)?;
    let (episodes, other_files) = group_episodes(work.eps, files, &watched);
    let folders = store::folders(&db).map_err(err)?.into_iter().filter(|f| f.work_id == Some(id)).collect();
    let plans = store::plans_of_work(&db, id, 10).map_err(err)?.into_iter().map(|p| plan_view(&work, p)).collect();
    Ok(WorkDetail { mapping: store::mapping(&db, id).map_err(err)?, rating: store::local_rating(&db, id).map_err(err)?, work, episodes, other_files, folders, plans })
}

#[tauri::command(async)]
pub fn set_shelf(state: State<AppState>, id: i64, shelf: Option<String>) -> R<()> {
    let db = db!(state);
    idle!(db);
    store::set_shelf(&db, id, shelf.as_deref().and_then(Shelf::parse)).map_err(err)
}

#[tauri::command(async)]
pub fn remove_work(state: State<AppState>, id: i64) -> R<()> {
    let db = db!(state);
    idle!(db);
    store::delete_work(&db, id).map_err(err)
}

/// In-app rating (1–10) or None to remove it. Only becomes a Trakt write
/// through a reviewed plan.
#[tauri::command(async)]
pub fn rate_work(state: State<AppState>, id: i64, rating: Option<u8>) -> R<()> {
    let db = db!(state);
    idle!(db);
    let e = match rating {
        Some(n) if (1..=10).contains(&n) => EpisodeEvent::Rate(n),
        Some(_) => return Err("評分要是 1–10".into()),
        None => EpisodeEvent::Unrate,
    };
    store::add_event(&db, id, 1, e, None).map_err(err)
}

#[tauri::command(async)]
pub fn mark_watched(state: State<AppState>, id: i64, ep: u32) -> R<()> {
    let db = db!(state);
    idle!(db);
    store::add_event(&db, id, ep, EpisodeEvent::MarkWatched, None).map_err(err)?;
    store::update_shelf_after_progress(&db, id).map_err(err)
}

// ------------------------------------------------------------ library

#[tauri::command(async)]
pub fn pick_folder(app: AppHandle) -> R<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    Ok(app.dialog().file().blocking_pick_folder().and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().to_string()))
}

#[tauri::command(async)]
pub fn add_folder(state: State<AppState>, path: String, work_id: Option<i64>) -> R<ScanReport> {
    let db = db!(state);
    idle!(db);
    let p = PathBuf::from(&path);
    if !p.is_dir() {
        return Err(format!("不是資料夾：{path}"));
    }
    let id = store::add_folder(&db, &p.to_string_lossy(), work_id).map_err(err)?;
    library::scan(&db, id).map_err(err)
}

#[derive(Serialize)]
pub struct FolderView {
    folder: Folder,
    work_name: Option<String>,
    files: Vec<FileRow>,
}

#[tauri::command(async)]
pub fn folders(state: State<AppState>) -> R<Vec<FolderView>> {
    let db = db!(state);
    let mut out = vec![];
    for f in store::folders(&db).map_err(err)? {
        let work_name = match f.work_id {
            Some(w) => store::work(&db, w).ok().map(|w| if w.name_cn.is_empty() { w.name } else { w.name_cn }),
            None => None,
        };
        out.push(FolderView { files: store::files_of_folder(&db, f.id).map_err(err)?, work_name, folder: f });
    }
    Ok(out)
}

#[tauri::command(async)]
pub fn rescan_folder(state: State<AppState>, folder_id: i64) -> R<ScanReport> {
    let db = db!(state);
    idle!(db);
    library::scan(&db, folder_id).map_err(err)
}

#[tauri::command(async)]
pub fn set_folder_work(state: State<AppState>, folder_id: i64, work_id: Option<i64>) -> R<()> {
    let db = db!(state);
    idle!(db);
    store::set_folder_work(&db, folder_id, work_id).map_err(err)
}

#[tauri::command(async)]
pub fn remove_folder(state: State<AppState>, folder_id: i64) -> R<()> {
    let db = db!(state);
    idle!(db);
    store::remove_folder(&db, folder_id).map_err(err)
}

// ------------------------------------------------------------ playback

/// Play a local file. Like every play, under the media admission (H08): no
/// Trakt write session starts until mpv runs, and none of this starts while
/// one runs.
#[tauri::command(async)]
pub fn play_file(state: State<AppState>, file_id: i64) -> R<PlayStarted> {
    let db = db!(state);
    let _adm = gate::admit_media(&db, std::time::Duration::from_secs(5)).map_err(err)?;
    idle!(db);
    media_cmds::play_local(&state, &db, file_id).map_err(err)
}

// ------------------------------------------------------------ mapping

#[tauri::command(async)]
pub fn compute_mapping(state: State<AppState>, work_id: i64, force: bool) -> R<MappingRow> {
    let db = db!(state);
    idle!(db);
    let _ = sync::refresh_work_info(&db, state.http.as_ref(), work_id);
    let trakt = state.trakt(&db).map_err(err)?;
    let tables = state.tables().map_err(err)?;
    sync::compute_mapping(&db, &trakt, &tables, work_id, force).map_err(err)
}

#[tauri::command(async)]
pub fn trakt_search(state: State<AppState>, query: String) -> R<Vec<Candidate>> {
    let db = db!(state);
    state.trakt(&db).map_err(err)?.search(&query).map_err(err)
}

#[tauri::command(async)]
pub fn set_manual_mapping(state: State<AppState>, work_id: i64, kind: String, trakt_id: u64, title: String, season: u32, episode_start: u32) -> R<MappingRow> {
    let db = db!(state);
    idle!(db);
    let kind = Kind::parse(&kind).ok_or("kind 要是 show 或 movie")?;
    let trakt = state.trakt(&db).map_err(err)?;
    sync::set_manual_mapping(&db, &trakt, work_id, kind, trakt_id, &title, season, episode_start).map_err(err)
}

/// The owner looked at an `uncertain` mapping and accepts it as is: the
/// mapping of `version`, the one on the page (review 2H8).
#[tauri::command(async)]
pub fn confirm_mapping(state: State<AppState>, work_id: i64, version: i64) -> R<()> {
    let db = db!(state);
    idle!(db);
    sync::confirm_mapping(&db, work_id, version).map(|_| ()).map_err(err)
}

#[tauri::command(async)]
pub fn skip_mapping(state: State<AppState>, work_id: i64) -> R<()> {
    let db = db!(state);
    idle!(db);
    sync::skip_mapping(&db, work_id).map(|_| ()).map_err(err)
}

#[tauri::command(async)]
pub fn refresh_tables(state: State<AppState>) -> R<bool> {
    idle!(db!(state));
    anime_core::tables::refresh(state.http.as_ref(), &state.tables_dir()).map_err(err)?;
    state.reset_tables();
    Ok(!state.tables().map_err(err)?.is_empty())
}

// ------------------------------------------------------------ plans (dry run → confirm)

#[derive(Serialize, Clone)]
pub struct PlanView {
    plan: StoredPlan,
    work_name: String,
    /// exactly what would be POSTed
    bodies: Vec<Body>,
}

fn plan_view(w: &Work, p: StoredPlan) -> PlanView {
    let work_name = if w.name_cn.is_empty() { w.name.clone() } else { w.name_cn.clone() };
    PlanView { bodies: bodies(&p.target, &p.ops), work_name, plan: p }
}

#[tauri::command(async)]
pub fn prepare_plan(state: State<AppState>, work_id: i64) -> R<Prepared> {
    let db = db!(state);
    idle!(db);
    let _ = sync::refresh_work_info(&db, state.http.as_ref(), work_id);
    let trakt = state.trakt(&db).map_err(err)?;
    sync::prepare_plan(&db, &trakt, work_id).map_err(err)
}

fn plan_limit(statuses: &[&str], history_limit: Option<usize>) -> usize {
    const DEFAULT: usize = 200;
    // Pending is uncapped (review 2M2). Empty statuses means all plans.
    if statuses == ["pending"] {
        usize::MAX
    } else if statuses.is_empty() || statuses.iter().any(|s| matches!(*s, "pending" | "sending" | "interrupted")) {
        DEFAULT
    } else {
        history_limit.unwrap_or(DEFAULT).min(DEFAULT)
    }
}

#[test]
fn history_limit_only_reduces_completed_lists() {
    assert_eq!(plan_limit(&["written", "failed"], Some(20)), 20);
    assert_eq!(plan_limit(&["written"], None), 200);
    assert_eq!(plan_limit(&["written"], Some(500)), 200);
    for limit in [None, Some(20)] {
        assert_eq!(plan_limit(&["pending"], limit), usize::MAX);
        assert_eq!(plan_limit(&["sending", "interrupted"], limit), 200);
        assert_eq!(plan_limit(&["written", "interrupted"], limit), 200);
        assert_eq!(plan_limit(&[], limit), 200);
    }
}

#[tauri::command(async)]
pub fn plans(state: State<AppState>, statuses: Vec<String>, history_limit: Option<usize>) -> R<Vec<PlanView>> {
    let db = db!(state);
    let s: Vec<&str> = statuses.iter().map(String::as_str).collect();
    let mut out = vec![];
    for p in store::plans(&db, &s, plan_limit(&s, history_limit)).map_err(err)? {
        let w = store::work(&db, p.work_id).map_err(err)?;
        out.push(plan_view(&w, p));
    }
    Ok(out)
}

/// The owner pressed "確認（試跑）" on the diff they were shown (by its hash).
/// Records the request bodies only; never sends anything, whatever the
/// live-write setting is right now.
#[tauri::command(async)]
pub fn confirm_plan_dry_run(state: State<AppState>, plan_id: i64, hash: String) -> R<Outcome> {
    let db = db!(state);
    idle!(db);
    gate::confirm_dry_run(&db, plan_id, &hash).map_err(err)
}

/// The owner pressed "確認，寫入 Trakt". Refused unless live writing is on.
/// The whole send is one write session: the app is locked until it ends.
#[tauri::command(async)]
pub fn confirm_plan_live(state: State<AppState>, plan_id: i64, hash: String) -> R<Outcome> {
    let db = db!(state);
    idle!(db);
    let trakt = state.trakt(&db).map_err(err)?;
    // phase 3c fix 2 (H3): whose the notifications of this write will be is
    // fixed now, before the write starts — the member confirmed, the Trakt
    // account, the token set — as one snapshot under the credentials lock;
    // whatever changes while Trakt is written does not move them
    let snapshot = crate::member_cmds::write_snapshot(&state, &db).unwrap_or(None);
    let r = gate::confirm_live(&db, &trakt, plan_id, &hash).map_err(err);
    // plays that ended while it ran waited in the journal (H06)
    plays::apply_pending(&state);
    // phase 3c: a member tells the server what Trakt took (display and
    // statistics only; queued and retried, never part of the write). Fix 1
    // (H3): queued here and now, not by a later thread, and only when the
    // gate ran (an error before it sent nothing)
    if r.is_ok() {
        crate::member_cmds::after_live_write(&state, &db, plan_id, snapshot);
    }
    r
}

/// "中止送出": the only command that reaches a running write session.
#[tauri::command(async)]
pub fn abort_send(state: State<AppState>) -> R<bool> {
    let db = db!(state);
    gate::abort(&db).map_err(err)
}

#[tauri::command(async)]
pub fn discard_plan(state: State<AppState>, plan_id: i64) -> R<()> {
    let db = db!(state);
    idle!(db);
    gate::discard(&db, plan_id).map_err(err)
}

#[derive(Serialize)]
pub struct HoldView {
    hold: store::Hold,
    /// "第 1 季第 3 集的觀看紀錄"
    item: String,
    work_name: Option<String>,
}

/// Items sent without a clear answer, or not yet seen in a read-back (待對帳).
#[tauri::command(async)]
pub fn holds(state: State<AppState>) -> R<Vec<HoldView>> {
    let db = db!(state);
    let mut out = vec![];
    for h in store::holds(&db).map_err(err)? {
        let work_name = h.work_id.and_then(|w| store::work(&db, w).ok()).map(|w| if w.name_cn.is_empty() { w.name } else { w.name_cn });
        out.push(HoldView { item: h.atom.describe(), work_name, hold: h });
    }
    Ok(out)
}

/// The owner checked the Trakt website: the item may be written again.
#[tauri::command(async)]
pub fn release_hold(state: State<AppState>, id: i64) -> R<()> {
    let db = db!(state);
    idle!(db);
    gate::release_hold(&db, id).map_err(err)
}

#[tauri::command(async)]
pub fn write_log(state: State<AppState>, plan_id: Option<i64>) -> R<Vec<WriteLogRow>> {
    let db = db!(state);
    store::write_log(&db, plan_id).map_err(err)
}

#[cfg(test)]
mod status_tests {
    use super::*;
    use anime_core::tables;
    use serde_json::json;
    use std::fs::{self, File};

    fn fixture() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::testkit::app(dir.path());
        (dir, state)
    }

    fn start_send(state: &AppState) -> File {
        let db = state.db().unwrap();
        gate::set_live_write(&db, true).unwrap();
        let lock = File::create(db.lock_path()).unwrap();
        lock.try_lock().unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO works(id, name, added_at, updated_at) VALUES (1, 'test', 'n', 'n');
             INSERT INTO write_plans(id, work_id, created_at, status, target_json, ops_json, notes_json, book_json, hash)
             VALUES (1, 1, 'n', 'sending', '{}', '[]', '[]', '{}', 'a'),
                    (2, 1, 'n', 'pending', '{}', '[]', '[]', '{}', 'b');
             INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, 1, 'test', 'n');",
            )
            .unwrap();
        lock
    }

    #[test]
    fn status_tracks_another_window_and_recovers_abandoned_sends() {
        let (_dir, state) = fixture();
        let status = || serde_json::to_value(read_app_status(&state).unwrap()).unwrap();
        assert_eq!(status(), json!({"live_write": false, "pending_plans": 0, "sending": false}));
        let lock = start_send(&state);
        assert_eq!(status(), json!({"live_write": true, "pending_plans": 1, "sending": true}));
        assert!(gate::ensure_idle(&state.db().unwrap()).is_err());
        drop(lock);
        assert_eq!(status(), json!({"live_write": true, "pending_plans": 1, "sending": false}));
        assert_eq!(store::count_plans(&state.db().unwrap(), "interrupted").unwrap(), 1);
        let info = read_app_info(&state).unwrap();
        assert_eq!(info.interrupted_plans, 1);
        assert_eq!(status(), json!({"live_write": info.live_write, "pending_plans": info.pending_plans, "sending": info.sending}));
    }

    #[test]
    fn only_full_info_loads_the_mapping_cache() {
        let (_dir, state) = fixture();
        fs::create_dir_all(state.tables_dir()).unwrap();
        let (bd, fr) = tables::cache_paths(&state.tables_dir());
        fs::write(&bd, "invalid").unwrap();
        fs::write(fr, "[]").unwrap();
        assert!(read_app_status(&state).is_ok());
        assert!(read_app_info(&state).is_err());
        fs::write(bd, r#"{"items":[{"sites":[{"site":"bangumi","id":"1"}]}]}"#).unwrap();
        assert!(read_app_info(&state).unwrap().tables_loaded);
    }

    #[test]
    fn header_poll_does_not_decode_holds() {
        let (_dir, state) = fixture();
        state
            .db()
            .unwrap()
            .conn
            .execute_batch(
                "INSERT INTO holds(account_id, kind, trakt_id, item, atom_json, state, created_at, request_id)
             VALUES ('test', 'show', 1, 'history:1:1', 'invalid', 'unknown', 'n', 'test');",
            )
            .unwrap();
        let _lock = start_send(&state);
        assert!(read_app_status(&state).unwrap().sending);
        assert!(read_app_info(&state).is_err());
    }

    mod bench;
}
