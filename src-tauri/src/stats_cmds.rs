//! Phase 3b: the 統計 page's commands. Everything is computed in
//! `anime_core::stats` (tested there); this file only reads the database,
//! the snapshot and the owner's zone, and opens the website for a member.
//! None of these commands writes to Trakt or to a guarded table: the
//! refresh writes the `cache` table only, which stays open while Trakt is
//! being written to, so none of them is refused while sending.
//!
//! Who is a member is member mode's call (phase 3c,
//! `member_cmds::is_member`: logged in and `/me` confirmed whose the token
//! is), asked with no lock of this module held — it takes the credentials
//! lock briefly and alone; the statistics session's own lock (the
//! database's IMMEDIATE transaction, `anime_core::stats::Session`) is never
//! held at the same time.

use crate::state::AppState;
use anime_core::danmaku::site;
use anime_core::stats::{self, Dashboard, Range, Refresh, Scope};
use anime_core::store;
use serde::Serialize;
use tauri::{AppHandle, State};

type R<T> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

/// The dashboard and what the page needs around it.
#[derive(Serialize)]
pub struct StatsView {
    pub dashboard: Dashboard,
    /// the owner is a member of the website (phase 3c: logged in and `/me`
    /// confirmed whose the token is — `member_cmds::is_member`); the page
    /// shows 「開啟 MovieHub 看完整統計」 only then
    pub member: bool,
    pub moviehub_url: String,
}

/// The dashboard for a range ("week" | "season" | "year" | "all") and a
/// scope ("shelf" | "all_trakt"), from the snapshot kept and the local
/// database. No network.
#[tauri::command(async)]
pub fn stats_dashboard(state: State<AppState>, range: String, scope: String) -> R<StatsView> {
    let range = Range::parse(&range).ok_or_else(|| format!("不認得的時間範圍：{range}"))?;
    let scope = Scope::parse(&scope).ok_or_else(|| format!("不認得的統計範圍：{scope}"))?;
    let db = state.db().map_err(err)?;
    stats_view_of(&state, &db, range, scope).map_err(err)
}

/// [`stats_dashboard`].
pub fn stats_view_of(state: &AppState, db: &anime_core::db::Db, range: Range, scope: Scope) -> anyhow::Result<StatsView> {
    let trakt = state.trakt(db)?;
    let logged_in = trakt.logged_in();
    // the snapshot of the account logged in (a logout clears the account id, so none is shown then)
    let snapshot = match store::account_id(db)? {
        Some(a) => stats::load_snapshot(db, &a)?,
        None => None,
    };
    let works = stats::shelf_works(db)?;
    let resume = stats::resume_points(db, stats::RESUME_LIMIT)?;
    // the owner's own zone: the quarter starts at local midnight
    let now = chrono::Local::now().fixed_offset();
    let dashboard = stats::dashboard(range, scope, stats::Inputs { snapshot: snapshot.as_ref(), works: &works, resume, now, logged_in });
    let base = site::base_or_default(db.setting(site::S_SITE_BASE)?.as_deref());
    // member mode decides (3b + 3c), after the dashboard is built: no lock is held here
    let member = crate::member_cmds::is_member(state, db)?;
    Ok(StatsView { dashboard, member, moviehub_url: stats::moviehub_url(&base) })
}

/// Ask Trakt whether the history changed and read it again if so (read
/// only). `force`: 重整 (the 10-minute check interval does not apply).
#[tauri::command(async)]
pub fn stats_refresh(state: State<AppState>, force: bool) -> R<Refresh> {
    let db = state.db().map_err(err)?;
    let trakt = state.trakt(&db).map_err(err)?;
    stats::refresh(&db, &trakt, chrono::Utc::now(), force).map_err(err)
}

/// The member's button: MovieHub on the website, in the browser.
#[tauri::command(async)]
pub fn stats_open_moviehub(app: AppHandle, state: State<AppState>) -> R<bool> {
    use tauri_plugin_opener::OpenerExt;
    let db = state.db().map_err(err)?;
    let base = site::base_or_default(db.setting(site::S_SITE_BASE).map_err(err)?.as_deref());
    app.opener().open_url(stats::moviehub_url(&base), None::<&str>).map_err(|e| format!("打不開瀏覽器：{e}"))?;
    Ok(true)
}
