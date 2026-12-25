//! The dry-run gate and the write session: the only way anything is written
//! to Trakt.
//!
//! 1. A plan is saved as `pending` together with the hash of exactly what
//!    would be sent ([`store::plan_hash`]), the mapping version and the Trakt
//!    user id it was computed for. Nothing is sent at that point.
//! 2. The owner sees the diff and presses one of two buttons, which are two
//!    separate commands (review H1):
//!    * [`confirm_dry_run`] only records the request bodies (`write_log`, mode
//!      `dry_run`). It makes no network request of any kind.
//!    * [`confirm_live`] refuses unless live writing is on right now. Live
//!      writing is off by default (`trakt_live_write`).
//!
//!    Both refuse any hash other than the stored one.
//! 3. A live confirmation is one exclusive write session (owner, 2026-11-27).
//!    From its start to its end every other change in the app — settings,
//!    the live switch, mappings, login, shelf, library, playback — is
//!    refused with [`BUSY`], by triggers on every other connection
//!    ([`Db::set_session_guard`]). Nothing the session checked at its start
//!    can change under it; the only thing that reaches a running session is
//!    [`abort`]. A second app window is kept out by an OS file lock, which
//!    also tells a live session from one a crash left behind ([`recover`]).
//! 4. The session checks that the login is the Trakt user the diff was made
//!    for, re-reads Trakt and re-plans. Anything new that was not confirmed
//!    makes the plan `stale`; otherwise only confirmed items Trakt still lacks
//!    are sent.
//! 5. Every POST is journalled first. Trakt answered 2xx: the items are held
//!    as `sent` until a read-back shows them. No clear answer (or a 5xx,
//!    which a gateway can send after Trakt stored the write): the session
//!    stops and the items are held as `unknown`. A held item is not written
//!    again until a read-back confirms it or the owner releases it (owner
//!    decision 2).
//! 6. The show rating (optional, off by default) goes last, and only if a
//!    read-back shows this session's season ratings and the mean still is the
//!    confirmed value. Its origin (ADR §3) is the state machine in
//!    [`crate::origin`]: each move is made in the transaction that journals
//!    the request or ends its journal entry ([`post`]), or ends its hold,
//!    and names the request (account, show, request id) it belongs to.

use crate::db::{now, Db, BUSY};
use crate::model::{ops_from_atoms, Atom, WriteOp};
use crate::origin::{self, Answer, Step};
use crate::store::{self, StoredPlan};
use crate::sync::{self, Computed};
use crate::trakt::write::{bodies, parts, Body, PostResult};
use crate::trakt::Trakt;
use anyhow::{bail, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{File, OpenOptions, TryLockError};

pub const LIVE_WRITE_SETTING: &str = "trakt_live_write";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// a dry run: nothing was sent; these are the bodies that would be
    DryRun {
        plan_id: i64,
        bodies: Vec<Body>,
    },
    /// Trakt already had everything
    NothingToSend {
        plan_id: i64,
    },
    Written {
        plan_id: i64,
        results: Vec<PostResult>,
    },
    /// something failed, got no answer, or was not found by Trakt
    Partial {
        plan_id: i64,
        results: Vec<PostResult>,
        error: Option<String>,
    },
    /// the owner pressed "中止送出"; `results` are the requests already sent
    Cancelled {
        plan_id: i64,
        results: Vec<PostResult>,
        reason: String,
    },
}

pub fn live_write_enabled(db: &Db) -> Result<bool> {
    db.flag(LIVE_WRITE_SETTING)
}

/// Switch live writing. Refused while a write session runs.
pub fn set_live_write(db: &Db, enabled: bool) -> Result<()> {
    ensure_idle(db)?;
    db.set_setting(LIVE_WRITE_SETTING, if enabled { "true" } else { "false" })
}

/// Write the show rating to Trakt (optional, off by default).
pub fn set_show_rating_write(db: &Db, enabled: bool) -> Result<()> {
    ensure_idle(db)?;
    db.set_setting(store::S_SHOW_RATING, if enabled { "true" } else { "false" })
}

fn atoms(ops: &[WriteOp]) -> Vec<Atom> {
    ops.iter().flat_map(|o| o.atoms()).collect()
}

/// The owner was shown `shown_hash` for this pending plan.
fn shown_plan(db: &Db, plan_id: i64, shown_hash: &str) -> Result<StoredPlan> {
    let plan = store::get_plan(db, plan_id)?;
    if plan.status != "pending" {
        bail!("這份差異的狀態是 {}，不能再確認", plan.status);
    }
    let stored = store::plan_hash(plan.work_id, &plan.target, &plan.ops);
    if stored != plan.hash {
        bail!("差異內容和建立時不一致（資料庫被改過？），不寫入");
    }
    if shown_hash != plan.hash {
        bail!("你確認的差異和目前存的不一樣，請重新整理後再確認");
    }
    Ok(plan)
}

/// "確認（試跑）": record what would be sent. Never touches the network, and
/// does not depend on the live-write setting.
pub fn confirm_dry_run(db: &Db, plan_id: i64, shown_hash: &str) -> Result<Outcome> {
    ensure_idle(db)?;
    let plan = shown_plan(db, plan_id, shown_hash)?;
    let b = bodies(&plan.target, &plan.ops);
    db.immediate(|| {
        if !store::transition_plan(db, plan_id, "pending", "dry_run_confirmed", Some(&json!({"bodies": b, "mode": "dry_run"})))? {
            bail!("這份差異已經被處理了");
        }
        for x in &b {
            store::log_dry_run(db, plan_id, &x.path, &x.body)?;
        }
        Ok(())
    })?;
    Ok(Outcome::DryRun { plan_id, bodies: b })
}

/// Throw a pending plan away.
pub fn discard(db: &Db, plan_id: i64) -> Result<()> {
    ensure_idle(db)?;
    if !store::transition_plan(db, plan_id, "pending", "discarded", None)? {
        bail!("只有待確認的差異可以丟掉");
    }
    Ok(())
}

/// The owner checked Trakt and lets a held item be written again. `id` is
/// the hold the page showed: hold ids are never reused, so a stale page
/// releases nothing else (5H3).
pub fn release_hold(db: &Db, id: i64) -> Result<()> {
    ensure_idle(db)?;
    if !store::release_hold(db, id)? {
        bail!("畫面上的這筆待對帳已經不在了（可能已讀回確認或已放行），沒有放行任何東西；請重新整理再看");
    }
    Ok(())
}

// ------------------------------------------------------------ the write session

fn lock_file(db: &Db) -> Result<File> {
    Ok(OpenOptions::new().create(true).truncate(false).write(true).open(db.lock_path())?)
}

/// The session's OS lock if nobody holds it (released when dropped).
fn try_lock(db: &Db) -> Result<Option<File>> {
    let f = lock_file(db)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn session_exists(db: &Db) -> Result<bool> {
    Ok(db.conn.query_row("SELECT 1 FROM write_session", [], |_| Ok(())).optional()?.is_some())
}

/// Is a write session running right now (here or in another app window)? A
/// session row whose lock nobody holds was left by a crash: it is recovered.
pub fn sending(db: &Db) -> Result<bool> {
    if !session_exists(db)? {
        return Ok(false);
    }
    match try_lock(db)? {
        None => Ok(true),
        Some(_lock) => {
            recover_locked(db)?;
            Ok(false)
        }
    }
}

/// Every command that changes something calls this first (the triggers make
/// the refusal atomic; this gives the plain message before any work starts).
pub fn ensure_idle(db: &Db) -> Result<()> {
    if sending(db)? {
        bail!(BUSY);
    }
    Ok(())
}

/// What a media command says while another one holds the admission.
pub const MEDIA_BUSY: &str = "另一個 BT 或快取操作正在進行，請稍後再試";

/// Held while a media command changes something outside the database (BT
/// starting a download, cache files being removed). It is the write
/// session's own OS lock (review H08): while one is held no write session
/// can start, and none is given while a session runs. So the check that no
/// session runs and the side effect are one step: a session can no longer
/// start between them, and every database write of that command lands.
/// Released when dropped. The end of a playback (no more seeding) never
/// waits for this: stopping is never held back.
pub struct MediaAdmission {
    _lock: File,
}

/// Wait up to `wait` for the admission. Refused with [`BUSY`] while a write
/// session runs; with [`MEDIA_BUSY`] when another media command still holds it.
pub fn admit_media(db: &Db, wait: std::time::Duration) -> Result<MediaAdmission> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        if let Some(lock) = try_lock(db)? {
            if session_exists(db)? {
                recover_locked(db)?; // left by a crash: we hold the lock, so nobody is sending
            }
            return Ok(MediaAdmission { _lock: lock });
        }
        if session_exists(db)? {
            bail!(BUSY);
        }
        if std::time::Instant::now() >= deadline {
            bail!(MEDIA_BUSY);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// How long "確認，寫入 Trakt" waits for a media command to finish.
const SESSION_WAITS_FOR_MEDIA: std::time::Duration = std::time::Duration::from_secs(3);

/// The session's lock. A media command holding it (no session row) is
/// waited for a little; another window's session is not.
fn lock_for_session(db: &Db) -> Result<Option<File>> {
    let deadline = std::time::Instant::now() + SESSION_WAITS_FOR_MEDIA;
    loop {
        if let Some(l) = try_lock(db)? {
            return Ok(Some(l));
        }
        if session_exists(db)? || std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// "中止送出": nothing more is handed to the network after this. A request
/// already going out cannot be called back; the result lists what was sent.
/// Returns false when no session is running.
pub fn abort(db: &Db) -> Result<bool> {
    Ok(db.conn.execute("UPDATE write_session SET abort = 1", [])? == 1)
}

fn aborted(db: &Db) -> Result<bool> {
    Ok(db.conn.query_row("SELECT abort FROM write_session", [], |r| r.get::<_, i64>(0)).optional()?.unwrap_or(0) != 0)
}

#[derive(Debug)]
struct Aborted;
impl std::fmt::Display for Aborted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("你按了中止送出")
    }
}
impl std::error::Error for Aborted {}

/// At start-up (and whenever a dead session is found): the session's process
/// died. Requests it sent without an answer put their items on hold, its plan
/// becomes `interrupted` and the app is unlocked. Skipped while a session is
/// alive. Returns how many plans were recovered.
pub fn recover(db: &Db) -> Result<usize> {
    match try_lock(db)? {
        None => Ok(0),
        Some(_lock) => recover_locked(db),
    }
}

fn recover_locked(db: &Db) -> Result<usize> {
    db.immediate(|| {
        let session_account: Option<String> = db.conn.query_row("SELECT account_id FROM write_session", [], |r| r.get(0)).optional()?;
        db.conn.execute("DELETE FROM write_session", [])?;
        for (log_id, plan_id, request_id, items) in store::unanswered_requests(db)? {
            if let Ok(p) = store::get_plan(db, plan_id) {
                // A request journalled by an older version has no account:
                // held under no account, which holds the item back for every
                // account until the owner releases it (review 3H1).
                let acc = p.account_id.clone().or(session_account.clone()).unwrap_or_default();
                for a in &items {
                    store::add_hold(db, &acc, &p.target, a, "unknown", plan_id, p.work_id, &request_id)?;
                }
            }
            db.conn.execute("UPDATE write_log SET outcome = 'unknown' WHERE id = ?1", [log_id])?;
        }
        // no request is out now: an origin waiting on one that is neither
        // held nor out can never be settled (無法核實)
        origin::repair(db)?;
        Ok(db.conn.execute(
            "UPDATE write_plans SET status = 'interrupted', decided_at = ?1, result_json = json_object('error', ?2) WHERE status = 'sending'",
            params![now(), "app 在送出途中關閉或出錯；沒收到回覆的項目已列入待對帳"],
        )?)
    })
}

/// "確認，寫入 Trakt": one write session.
pub fn confirm_live(db: &Db, trakt: &Trakt, plan_id: i64, shown_hash: &str) -> Result<Outcome> {
    let plan = shown_plan(db, plan_id, shown_hash)?;
    let Some(account) = plan.account_id.clone() else {
        bail!("這份差異是舊版 app 產生的（沒有綁定 Trakt 帳號），請重新產生差異再確認（沒有寫入任何東西）");
    };
    if !live_write_enabled(db)? {
        bail!("實寫是關閉的，這次確認沒有送出任何東西（畫面上的設定可能過期了，請重新整理）");
    }
    let Some(lock) = lock_for_session(db)? else {
        if session_exists(db)? {
            bail!("另一個 anime-desktop 視窗正在送出到 Trakt，請等它完成再確認（這次沒有送出任何東西）");
        }
        bail!("另一個 anime-desktop 視窗正要送出到 Trakt，或 BT 正在開始播放、快取正在刪除，請等它完成再確認（這次沒有送出任何東西）");
    };
    if session_exists(db)? {
        recover_locked(db)?; // left by a crash: we hold the lock, so nobody is sending
    }
    db.set_session_guard(false)?;
    let r = match start(db, &plan, &account) {
        Ok(()) => {
            let r = send(db, trakt, &plan, &account);
            if r.is_err() {
                // never leave the plan `sending` behind an error. If even the
                // recovery cannot be written, the session row stays: the next
                // command (or the next start) recovers it, so no unanswered
                // request is ever closed without its holds (review 3H1).
                let _ = recover_locked(db);
            } else {
                let _ = db.conn.execute("DELETE FROM write_session", []);
            }
            r
        }
        Err(e) => Err(e),
    };
    db.set_session_guard(true)?;
    drop(lock);
    r
}

/// Lock the app for this plan: checked and claimed in one transaction.
fn start(db: &Db, plan: &StoredPlan, account: &str) -> Result<()> {
    db.immediate(|| {
        if !live_write_enabled(db)? {
            bail!("實寫是關閉的，這次確認沒有送出任何東西");
        }
        if store::account_id(db)?.as_deref() != Some(account) {
            bail!("目前登入的 Trakt 帳號不是產生這份差異的帳號，沒有寫入任何東西；請重新產生差異");
        }
        match store::mapping(db, plan.work_id)? {
            Some(m) if Some(m.version) == plan.mapping_version && m.status.can_write() && m.kind == Some(plan.target.kind) && m.trakt_id == Some(plan.target.trakt_id) => {}
            _ => bail!("作品對照在產生差異後改了，沒有寫入任何東西；請重新產生差異"),
        }
        if !store::claim_plan(db, plan.id)? {
            bail!("這份差異已經被處理了");
        }
        db.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, ?1, ?2, ?3)", params![plan.id, account, now()])?;
        Ok(())
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stop {
    Aborted,
    /// no clear answer (none, or a 5xx): Trakt may or may not have it
    Unknown,
    /// Trakt said no (4xx)
    Rejected,
}

#[derive(Default)]
struct Run {
    results: Vec<PostResult>,
    error: Option<String>,
    stop: Option<Stop>,
    not_found: usize,
    show_skipped: Option<String>,
    /// sent since the last read-back
    unread: bool,
}

fn send(db: &Db, trakt: &Trakt, plan: &StoredPlan, account: &str) -> Result<Outcome> {
    let plan_id = plan.id;
    let finish = |to: &str, v: serde_json::Value| store::transition_plan(db, plan_id, "sending", to, Some(&v));
    // The token is the account the diff was made for (review 2H2).
    let who = match trakt.whoami() {
        Ok(u) => u,
        Err(e) => {
            finish("pending", json!({"error": format!("{e:#}")}))?;
            return Err(e.context("讀不到登入的 Trakt 帳號，沒有寫入任何東西"));
        }
    };
    if who.id != account {
        let why = format!("登入的 Trakt 帳號（{}）不是產生這份差異的帳號，沒有寫入任何東西；請重新產生差異", who.name);
        finish("stale", json!({ "error": why }))?;
        bail!(why);
    }
    let fresh: Computed = match sync::fresh_for(db, trakt, plan) {
        Ok(x) => x,
        Err(e) => {
            // the re-read can itself move the mapping (an automatic one with doubts)
            let moved = store::mapping_version(db, plan.work_id)? != plan.mapping_version;
            finish(if moved { "stale" } else { "pending" }, json!({"error": format!("{e:#}")}))?;
            return Err(e.context("寫入前重新讀 Trakt 失敗，沒有寫入任何東西"));
        }
    };
    if fresh.target.kind != plan.target.kind || fresh.target.trakt_id != plan.target.trakt_id {
        finish("stale", json!({"error": "對照已改變"}))?;
        bail!("作品對照在確認後改變了，沒有寫入；請重新產生差異");
    }
    let confirmed = atoms(&plan.ops);
    let now_needed = atoms(&fresh.plan.ops);
    let unconfirmed: Vec<&Atom> = now_needed.iter().filter(|a| !confirmed.contains(a)).collect();
    if !unconfirmed.is_empty() {
        finish("stale", json!({"error": "差異已改變", "unconfirmed": unconfirmed}))?;
        bail!("Trakt 或本機狀態變了，新的差異裡有你沒確認過的項目，沒有寫入；請重新產生差異");
    }
    let to_send: Vec<Atom> = confirmed.into_iter().filter(|a| now_needed.contains(a)).collect();
    if to_send.is_empty() {
        finish("written", json!({"note": "Trakt 已經有了"}))?;
        return Ok(Outcome::NothingToSend { plan_id });
    }
    let (show, rest): (Vec<Atom>, Vec<Atom>) = to_send.into_iter().partition(Atom::is_show_rating);

    let mut run = Run::default();
    for (b, items) in parts(&plan.target, &ops_from_atoms(&rest)) {
        post(db, trakt, plan, account, &b, &items, &mut run, None)?;
        if run.stop.is_some() {
            break;
        }
    }
    if run.stop.is_none() && !show.is_empty() {
        show_rating(db, trakt, plan, account, &fresh, &show, &mut run)?;
    }
    if run.unread {
        // what Trakt already shows needs no hold
        let m = &fresh.mapping;
        let before = store::before_read(db, account, m.kind, m.trakt_id)?;
        if let Ok(t) = trakt.trakt_state(m) {
            store::resolve_holds(db, account, m, &t, &before)?;
        }
    }

    if run.error.is_none() && run.not_found > 0 {
        run.error = Some(format!("Trakt 回報有 {} 項找不到", run.not_found));
    }
    if run.error.is_none() {
        run.error = run.show_skipped.clone();
    }
    let Run { results, error, stop, not_found, show_skipped, .. } = run;
    let result = json!({"results": results, "error": error, "not_found": not_found, "show_rating": show_skipped});
    match stop {
        Some(Stop::Aborted) => {
            finish("cancelled", result)?;
            Ok(Outcome::Cancelled { plan_id, results, reason: Aborted.to_string() })
        }
        None if error.is_none() => {
            finish("written", result)?;
            Ok(Outcome::Written { plan_id, results })
        }
        _ => {
            let to = match stop {
                Some(Stop::Unknown) => "interrupted",
                _ if results.iter().any(|r| (200..300).contains(&r.status)) => "partial",
                _ => "failed",
            };
            finish(to, result)?;
            Ok(Outcome::Partial { plan_id, results, error })
        }
    }
}

/// Send one request; `run.stop` is set when the session has to stop.
/// `show` is (show id, step) for the show-rating request: the origin moves
/// in the same transaction as the journal entry ([`origin::on_send`]) and
/// again in the one that ends it ([`origin::on_answer`]), both naming this
/// request's id — no other request's answer can reach it (5H2). The
/// journal's outcome and the request's holds are one transaction too:
/// either all are written or the journal stays `sending` and [`recover`]
/// holds the items (review 3H1), the origin still waiting on them.
#[allow(clippy::too_many_arguments)]
fn post(db: &Db, trakt: &Trakt, plan: &StoredPlan, account: &str, b: &Body, items: &[Atom], run: &mut Run, show: Option<(u64, Step)>) -> Result<()> {
    if aborted(db)? {
        run.stop = Some(Stop::Aborted);
        return Ok(());
    }
    let (jid, rid) = db.immediate(|| {
        let id = store::journal_begin(db, plan.id, &b.path, &b.body, items)?;
        let rid = store::request_id(db, id)?;
        if let Some((show_id, step)) = show {
            origin::on_send(db, account, show_id, &rid, step)?;
        }
        Ok((id, rid))
    })?;
    let hold = |state: &str| -> Result<()> {
        for a in items {
            store::add_hold(db, account, &plan.target, a, state, plan.id, plan.work_id, &rid)?;
        }
        Ok(())
    };
    let answered = |a: Option<Answer>| match show {
        Some((show_id, _)) => origin::on_answer(db, account, show_id, &rid, a),
        None => Ok(()),
    };
    let before_attempt = || if aborted(db)? { Err(anyhow::Error::new(Aborted)) } else { Ok(()) };
    match trakt.post_sync(b, &before_attempt) {
        Ok(r) if (200..300).contains(&r.status) => {
            let not_found = r.not_found_count();
            db.immediate(|| {
                store::journal_end(db, jid, "sent", Some(r.status), Some(&r.response))?;
                hold("sent")?;
                // a reply that does not count this one show says nothing: held (5H5, 6H5)
                answered(items.first().and_then(|a| origin::answer_of_2xx(&r.response, a)))
            })?;
            run.unread = true;
            run.not_found += not_found;
            run.results.push(r);
            Ok(())
        }
        Ok(r) if (400..500).contains(&r.status) => {
            db.immediate(|| {
                store::journal_end(db, jid, "rejected", Some(r.status), Some(&r.response))?;
                answered(Some(Answer::NotApplied))
            })?;
            run.error = Some(format!("Trakt 回 HTTP {}，後面的沒有送", r.status));
            run.results.push(r);
            run.stop = Some(Stop::Rejected);
            Ok(())
        }
        Ok(r) => {
            // 5xx (a gateway may answer after Trakt stored the write) or
            // anything else that does not show the write was refused: the
            // result is unknown (review 3H2); the origin keeps waiting
            db.immediate(|| {
                store::journal_end(db, jid, "unknown", Some(r.status), Some(&r.response))?;
                hold("unknown")?;
                answered(None)
            })?;
            run.error = Some(format!("Trakt 回 HTTP {}，無法確定有沒有寫入：已停止送出，這一筆的項目列入待對帳", r.status));
            run.results.push(r);
            run.stop = Some(Stop::Unknown);
            Ok(())
        }
        Err(e) if e.downcast_ref::<Aborted>().is_some() => {
            db.immediate(|| {
                store::journal_end(db, jid, "cancelled", None, None)?;
                answered(Some(Answer::NotApplied))
            })?;
            run.stop = Some(Stop::Aborted);
            Ok(())
        }
        Err(e) => {
            db.immediate(|| {
                store::journal_end(db, jid, "unknown", None, None)?;
                hold("unknown")?;
                answered(None)
            })?;
            run.error = Some(format!("沒有收到 Trakt 的明確回覆（{e:#}）：已停止送出，這一筆的項目列入待對帳"));
            run.stop = Some(Stop::Unknown);
            Ok(())
        }
    }
}

/// The show rating, last: only if a read-back shows every rating this
/// session sent, and the mean of what Trakt shows is still the confirmed
/// value (owner decision 4; reviews 2H4, 2H5).
fn show_rating(db: &Db, trakt: &Trakt, plan: &StoredPlan, account: &str, fresh: &Computed, show: &[Atom], run: &mut Run) -> Result<()> {
    let m = &fresh.mapping;
    let before = store::before_read(db, account, m.kind, m.trakt_id)?;
    let t = match trakt.trakt_state(m) {
        Ok(t) => t,
        Err(e) => {
            run.show_skipped = Some(format!("整部評分沒有送出：讀回 Trakt 失敗（{e:#}）"));
            return Ok(());
        }
    };
    store::resolve_holds(db, account, m, &t, &before)?;
    run.unread = false;
    if store::holds_of(db, account, m.kind, m.trakt_id)?.iter().any(|h| h.item.starts_with("rating:")) {
        run.show_skipped = Some("整部評分沒有送出：季評分還沒在 Trakt 讀回確認（待對帳）".into());
        return Ok(());
    }
    let again = sync::plan_for(db, account, plan.work_id, m, &t, &before)?;
    let want: Vec<Atom> = atoms(&again.ops).into_iter().filter(Atom::is_show_rating).collect();
    if want != show {
        run.show_skipped = Some("整部評分沒有送出：讀回的季評分算出的整部評分和你確認的不同，下次產生差異會重新計算".into());
        return Ok(());
    }
    let ops = ops_from_atoms(show);
    // ADR §3: what this request does to the origin, from the read-back
    // right before it (the first overwrite stages what Trakt had; a restore
    // puts it back). `post` moves the origin with the request's journal.
    let mut step = Some(origin::step(store::show_origin(db, account, m.trakt_id)?, &t, m.season, &ops));
    for (b, items) in parts(&plan.target, &ops) {
        // one show-rating op, one request
        post(db, trakt, plan, account, &b, &items, run, step.take().map(|s| (m.trakt_id, s)))?;
        if run.stop.is_some() {
            break;
        }
    }
    Ok(())
}
