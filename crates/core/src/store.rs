//! Typed access to the local database (works, mappings, library, events, plans).

use crate::db::{now, Db};
use crate::model::{Atom, EpisodeEvent, Kind, LocalEvent, MapStatus, Mapping, Plan, TraktState, WriteOp};
use crate::origin;
use crate::trakt::write::Target;
use anyhow::{bail, Context, Result};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shelf {
    Want,
    Watching,
    Watched,
}

impl Shelf {
    pub fn as_str(self) -> &'static str {
        match self {
            Shelf::Want => "want",
            Shelf::Watching => "watching",
            Shelf::Watched => "watched",
        }
    }
    pub fn parse(s: &str) -> Option<Shelf> {
        match s {
            "want" => Some(Shelf::Want),
            "watching" => Some(Shelf::Watching),
            "watched" => Some(Shelf::Watched),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Work {
    pub id: i64,
    /// Stable identity for watch history, assigned on insertion by [`crate::db::WORK_UID_SQL`].
    /// Re-adding a Bangumi subject restores its history. Local works get fresh IDs.
    #[serde(default)]
    pub uid: String,
    pub bgm_id: Option<i64>,
    pub name: String,
    pub name_cn: String,
    pub air_date: Option<String>,
    pub platform: String,
    pub eps: Option<u32>,
    pub image_url: String,
    pub shelf: Option<Shelf>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewWork {
    pub bgm_id: Option<i64>,
    pub name: String,
    #[serde(default)]
    pub name_cn: String,
    #[serde(default)]
    pub air_date: Option<String>,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub eps: Option<u32>,
    #[serde(default)]
    pub image_url: String,
}

fn work_row(r: &Row) -> rusqlite::Result<Work> {
    work_fields(r, r.get("id")?)
}

fn work_fields(r: &Row, id: i64) -> rusqlite::Result<Work> {
    Ok(Work {
        id,
        uid: r.get("uid")?,
        bgm_id: r.get("bgm_id")?,
        name: r.get("name")?,
        name_cn: r.get("name_cn")?,
        air_date: r.get("air_date")?,
        platform: r.get("platform")?,
        eps: r.get::<_, Option<i64>>("eps")?.filter(|e| *e > 0).map(|e| e as u32),
        image_url: r.get("image_url")?,
        shelf: r.get::<_, Option<String>>("shelf")?.as_deref().and_then(Shelf::parse),
    })
}

pub fn upsert_work(db: &Db, w: &NewWork) -> Result<i64> {
    Ok(db.conn.query_row(
        &format!(
            "INSERT INTO works(bgm_id, name, name_cn, air_date, platform, eps, image_url, added_at, updated_at, uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, {})
             ON CONFLICT(bgm_id) DO UPDATE SET
                 name = excluded.name, name_cn = excluded.name_cn, air_date = COALESCE(excluded.air_date, works.air_date),
                 platform = COALESCE(NULLIF(excluded.platform, ''), works.platform), eps = COALESCE(excluded.eps, works.eps),
                 image_url = COALESCE(NULLIF(excluded.image_url, ''), works.image_url), updated_at = excluded.updated_at
             RETURNING id",
            crate::db::WORK_UID_SQL
        ),
        params![w.bgm_id, w.name, w.name_cn, w.air_date, w.platform, w.eps, w.image_url, now()],
        |r| r.get(0),
    )?)
}

pub fn work(db: &Db, id: i64) -> Result<Work> {
    db.conn.query_row("SELECT * FROM works WHERE id = ?1", [id], work_row).with_context(|| format!("work {id}"))
}

pub fn works(db: &Db) -> Result<Vec<Work>> {
    let mut st = db.conn.prepare("SELECT * FROM works ORDER BY updated_at DESC, id DESC")?;
    let rows = st.query_map([], work_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Preserve the mapping version high-water mark when deleting a work.
pub fn delete_work(db: &Db, id: i64) -> Result<()> {
    db.immediate(|| {
        if let Some(v) = mapping_version(db, id)? {
            if v > mapping_seq(db)? {
                db.set_setting(S_MAPPING_SEQ, &v.to_string())?;
            }
        }
        db.conn.execute("DELETE FROM works WHERE id = ?1", [id])?;
        Ok(())
    })
}

fn touch(db: &Db, id: i64) -> Result<()> {
    db.conn.execute("UPDATE works SET updated_at = ?2 WHERE id = ?1", params![id, now()])?;
    Ok(())
}

/// Put a work on a shelf. Moving to "want" records an AddWant event (the
/// planner turns it into a watchlist write only if nothing was watched, R2/R3).
pub fn set_shelf(db: &Db, id: i64, shelf: Option<Shelf>) -> Result<()> {
    db.immediate(|| {
        db.conn.execute("UPDATE works SET shelf = ?2, updated_at = ?3 WHERE id = ?1", params![id, shelf.map(|s| s.as_str()), now()])?;
        if shelf == Some(Shelf::Want) {
            add_event(db, id, 1, EpisodeEvent::AddWant, None)?;
        }
        Ok(())
    })
}

// ------------------------------------------------------------ events

pub fn event_to_str(e: &EpisodeEvent) -> String {
    serde_json::to_string(e).unwrap()
}

pub fn add_event(db: &Db, work_id: i64, ep: u32, e: EpisodeEvent, at: Option<String>) -> Result<()> {
    db.immediate(|| {
        db.conn.execute("INSERT INTO events(work_id, ep, event, at) VALUES (?1, ?2, ?3, ?4)", params![work_id, ep, event_to_str(&e), at.unwrap_or_else(now)])?;
        touch(db, work_id)
    })
}

pub fn events(db: &Db, work_id: i64) -> Result<Vec<LocalEvent>> {
    let mut st = db.conn.prepare("SELECT ep, event, at FROM events WHERE work_id = ?1 ORDER BY id")?;
    let rows = st.query_map([work_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(|(ep, ev, at)| Ok(LocalEvent { ep: ep as u32, event: serde_json::from_str(&ev)?, at: Some(at) })).collect()
}

/// Episode numbers whose local state reached Watched.
pub fn watched_episodes(db: &Db, work_id: i64) -> Result<BTreeSet<u32>> {
    use crate::model::{next_state, EpisodeState};
    // A single qualifying event is enough, and later rewatches cannot undo it.
    Ok(events(db, work_id)?.into_iter().filter(|e| next_state(EpisodeState::None, e.event) == EpisodeState::Watched).map(|e| e.ep).collect())
}

/// The latest in-app rating of the work (None = never rated or removed).
pub fn local_rating(db: &Db, work_id: i64) -> Result<Option<u8>> {
    let mut r = None;
    for e in events(db, work_id)? {
        match e.event {
            EpisodeEvent::Rate(n) => r = Some(n),
            EpisodeEvent::Unrate => r = None,
            _ => {}
        }
    }
    Ok(r)
}

/// After an episode event: in progress → "watching"; every episode watched → "watched".
pub fn update_shelf_after_progress(db: &Db, work_id: i64) -> Result<()> {
    let w = work(db, work_id)?;
    let watched = watched_episodes(db, work_id)?;
    let all = match (w.eps, w.platform.as_str()) {
        (_, p) if crate::mapping::MOVIE_PLATFORMS.contains(&p) => watched.contains(&1),
        (Some(n), _) => (1..=n).all(|e| watched.contains(&e)),
        (None, _) => false,
    };
    let next = if all { Some(Shelf::Watched) } else { Some(Shelf::Watching) };
    if w.shelf != Some(Shelf::Watched) && w.shelf != next {
        db.conn.execute("UPDATE works SET shelf = ?2 WHERE id = ?1", params![work_id, next.map(|s| s.as_str())])?;
    }
    Ok(())
}

// ------------------------------------------------------------ mappings

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MappingRow {
    pub status: MapStatus,
    pub kind: Option<Kind>,
    pub trakt_id: Option<u64>,
    pub trakt_slug: String,
    pub trakt_title: String,
    pub season: u32,
    pub episode_start: u32,
    pub trakt_season_eps: Option<u32>,
    pub trakt_aired: Option<BTreeSet<u32>>,
    pub airing: bool,
    pub source: String,
    pub reasons: Vec<String>,
    pub candidates: serde_json::Value,
    pub updated_at: String,
    /// Each changed mapping decision invalidates season reads and plans
    /// computed for the previous version.
    #[serde(default)]
    pub version: i64,
    /// "airing" | "finished" | "unknown" (from the last season refresh)
    #[serde(default)]
    pub air_status: String,
}

impl MappingRow {
    /// The fields that decide where writes go.
    fn decision(&self) -> (MapStatus, Option<Kind>, Option<u64>, u32, u32) {
        (self.status, self.kind, self.trakt_id, self.season, self.episode_start)
    }
}

pub fn mapping_version(db: &Db, work_id: i64) -> Result<Option<i64>> {
    Ok(db.conn.query_row("SELECT version FROM mappings WHERE work_id = ?1", [work_id], |r| r.get(0)).optional()?)
}

/// The highest mapping version ever handed out (see [`next_mapping_version`]).
const S_MAPPING_SEQ: &str = "mapping_version_seq";

fn mapping_seq(db: &Db) -> Result<i64> {
    Ok(db.setting(S_MAPPING_SEQ)?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// SQLite may reuse deleted work IDs. Never reuse mapping versions,
/// so an old page cannot confirm a replacement work's mapping.
fn next_mapping_version(db: &Db, cur: i64) -> Result<i64> {
    let max: i64 = db.conn.query_row("SELECT COALESCE(MAX(version), 0) FROM mappings", [], |r| r.get(0))?;
    let v = cur.max(max).max(mapping_seq(db)?) + 1;
    db.set_setting(S_MAPPING_SEQ, &v.to_string())?;
    Ok(v)
}

/// Save a mapping decision. A changed decision bumps the version and
/// supersedes the work's pending plans (their diffs were for the old target).
/// `expected` = Some(v): only if the stored version is still v (0 = only if
/// there is no mapping yet), so a slow auto match never overwrites a decision
/// the owner made meanwhile. Returns false when that check failed.
pub fn save_mapping_checked(db: &Db, work_id: i64, m: &MappingRow, expected: Option<i64>) -> Result<bool> {
    db.immediate(|| {
        let old = mapping(db, work_id)?;
        let cur = old.as_ref().map(|o| o.version).unwrap_or(0);
        if expected.is_some_and(|e| e != cur) {
            return Ok(false);
        }
        let changed = old.as_ref().is_none_or(|o| o.decision() != m.decision());
        let version = if changed { next_mapping_version(db, cur)? } else { cur };
        write_mapping(db, work_id, m, version)?;
        if changed {
            db.conn.execute(
                "UPDATE write_plans SET status = 'superseded', decided_at = ?2, result_json = ?3 WHERE work_id = ?1 AND status = 'pending'",
                params![work_id, now(), serde_json::json!({"note": "作品對照改了，這份差異作廢"}).to_string()],
            )?;
        }
        Ok(true)
    })
}

/// A decision the owner made now: always wins.
pub fn save_mapping(db: &Db, work_id: i64, m: &MappingRow) -> Result<()> {
    save_mapping_checked(db, work_id, m, None).map(|_| ())
}

/// Change only the status, reading and writing the row in one transaction
/// (an older copy of the row is never written back). `expected` = the
/// version the owner was shown: a confirmation is only for that mapping
/// (review 2H8).
pub fn set_mapping_status(db: &Db, work_id: i64, status: MapStatus, expected: Option<i64>) -> Result<MappingRow> {
    db.immediate(|| {
        let mut row = mapping(db, work_id)?.context("這部作品還沒有對照")?;
        if expected.is_some_and(|v| v != row.version) {
            bail!("作品對照在你看的時候改過了（現在是 {}），請重新整理、看過新的對照再確認", row_target(&row));
        }
        if status.can_write() && (row.kind.is_none() || row.trakt_id.is_none()) {
            bail!("沒有 Trakt 條目，不能設為可寫入");
        }
        row.status = status;
        save_mapping_checked(db, work_id, &row, Some(row.version))?;
        mapping(db, work_id)?.context("對照被刪掉了")
    })
}

fn row_target(m: &MappingRow) -> String {
    match (m.kind, m.trakt_id) {
        (Some(k), Some(id)) => format!("{} {} {}", k.as_str(), id, m.trakt_title),
        _ => "沒有條目".into(),
    }
}

/// What Trakt's episode list says about the mapped season (`sync::season_facts`).
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub trakt_season_eps: Option<u32>,
    pub trakt_aired: Option<BTreeSet<u32>>,
    pub airing: bool,
    pub air_status: String,
}

/// Store season facts read from Trakt, only if the mapping is still at
/// `version` (an older read never overwrites a newer decision, H3). An
/// automatic mapping with `doubts` (air status unknown, the counts do not
/// fit) becomes `uncertain` in the same transaction: a person has to look
/// (owner decision 2026-11-27, review 2H9).
pub fn save_season_facts(db: &Db, work_id: i64, version: i64, f: &Facts, doubts: &[String]) -> Result<bool> {
    db.immediate(|| {
        let Some(mut row) = mapping(db, work_id)? else { return Ok(false) };
        if row.version != version {
            return Ok(false);
        }
        row.trakt_season_eps = f.trakt_season_eps;
        row.trakt_aired = f.trakt_aired.clone();
        row.airing = f.airing;
        row.air_status = f.air_status.clone();
        if row.status == MapStatus::Auto && !doubts.is_empty() {
            row.status = MapStatus::Uncertain;
            row.reasons.extend(doubts.iter().map(|d| format!("自動對照改成待確認：{d}")));
        }
        save_mapping_checked(db, work_id, &row, Some(version))
    })
}

fn write_mapping(db: &Db, work_id: i64, m: &MappingRow, version: i64) -> Result<()> {
    db.conn.execute(
        "INSERT INTO mappings(work_id, status, kind, trakt_id, trakt_slug, trakt_title, season, episode_start, trakt_season_eps,
                              trakt_aired_json, airing, source, reasons_json, candidates_json, updated_at, version, air_status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT(work_id) DO UPDATE SET status = excluded.status, kind = excluded.kind, trakt_id = excluded.trakt_id,
           trakt_slug = excluded.trakt_slug, trakt_title = excluded.trakt_title, season = excluded.season,
           episode_start = excluded.episode_start, trakt_season_eps = excluded.trakt_season_eps,
           trakt_aired_json = excluded.trakt_aired_json, airing = excluded.airing, source = excluded.source,
           reasons_json = excluded.reasons_json, candidates_json = excluded.candidates_json, updated_at = excluded.updated_at,
           version = excluded.version, air_status = excluded.air_status",
        params![
            work_id,
            m.status.as_str(),
            m.kind.map(|k| k.as_str()),
            m.trakt_id.map(|i| i as i64),
            m.trakt_slug,
            m.trakt_title,
            m.season,
            m.episode_start,
            m.trakt_season_eps,
            m.trakt_aired.as_ref().map(|a| serde_json::to_string(a).unwrap()),
            m.airing as i64,
            m.source,
            serde_json::to_string(&m.reasons)?,
            m.candidates.to_string(),
            now(),
            version,
            m.air_status,
        ],
    )?;
    Ok(())
}

pub fn mapping(db: &Db, work_id: i64) -> Result<Option<MappingRow>> {
    Ok(db
        .conn
        .query_row("SELECT * FROM mappings WHERE work_id = ?1", [work_id], |r| {
            Ok(MappingRow {
                status: MapStatus::parse(&r.get::<_, String>("status")?).unwrap_or(MapStatus::Uncertain),
                kind: r.get::<_, Option<String>>("kind")?.as_deref().and_then(Kind::parse),
                trakt_id: r.get::<_, Option<i64>>("trakt_id")?.map(|i| i as u64),
                trakt_slug: r.get("trakt_slug")?,
                trakt_title: r.get("trakt_title")?,
                season: r.get("season")?,
                episode_start: r.get("episode_start")?,
                trakt_season_eps: r.get("trakt_season_eps")?,
                trakt_aired: r.get::<_, Option<String>>("trakt_aired_json")?.and_then(|s| serde_json::from_str(&s).ok()),
                airing: r.get::<_, i64>("airing")? != 0,
                source: r.get("source")?,
                reasons: serde_json::from_str(&r.get::<_, String>("reasons_json")?).unwrap_or_default(),
                candidates: serde_json::from_str(&r.get::<_, String>("candidates_json")?).unwrap_or_default(),
                updated_at: r.get("updated_at")?,
                version: r.get("version")?,
                air_status: r.get("air_status")?,
            })
        })
        .optional()?)
}

/// The planner's view of a mapping (None if it cannot be planned at all).
pub fn model_mapping(w: &Work, m: &MappingRow) -> Option<Mapping> {
    Some(Mapping {
        status: m.status,
        kind: m.kind?,
        trakt_id: m.trakt_id?,
        season: m.season,
        episode_start: m.episode_start.max(1),
        unit_eps: if m.kind == Some(Kind::Movie) { Some(1) } else { w.eps },
        trakt_season_eps: m.trakt_season_eps,
        target_eps: None,
        trakt_aired: m.trakt_aired.clone(),
        airing: m.air_status == "airing",
        air_unknown: m.air_status == "unknown",
    })
}

// ------------------------------------------------------------ Trakt account (review 2H2)

/// The Trakt user id read at login (`/users/settings`), and the name shown.
pub const S_ACCOUNT_ID: &str = "trakt_account_id";
pub const S_ACCOUNT_NAME: &str = "trakt_account_name";
/// Write the show rating to Trakt (owner decision 2026-11-27: optional, off).
pub const S_SHOW_RATING: &str = "trakt_write_show_rating";

/// [`set_account`] advances this on every logout and login, even to the
/// same account, so outstanding reads cannot commit across logins.
pub const S_LOGIN_GENERATION: &str = "trakt_login_generation";

pub fn account_id(db: &Db) -> Result<Option<String>> {
    Ok(db.setting(S_ACCOUNT_ID)?.filter(|s| !s.is_empty()))
}

/// The login generation (0 before any login on this database).
pub fn login_generation(db: &Db) -> Result<i64> {
    Ok(db.setting(S_LOGIN_GENERATION)?.and_then(|s| s.trim().parse().ok()).unwrap_or(0))
}

pub fn account_name(db: &Db) -> Result<Option<String>> {
    Ok(db.setting(S_ACCOUNT_NAME)?.filter(|s| !s.is_empty()))
}

/// Logged in as `who` (id, name), or logged out (None). Every pending diff
/// that was not computed for that account is void: a diff for A is never
/// sent with B's login. Returns how many were voided.
pub fn set_account(db: &Db, who: Option<(&str, &str)>) -> Result<usize> {
    db.immediate(|| {
        match who {
            Some((id, name)) => {
                db.set_setting(S_ACCOUNT_ID, id)?;
                db.set_setting(S_ACCOUNT_NAME, name)?;
            }
            None => {
                db.delete_setting(S_ACCOUNT_ID)?;
                db.delete_setting(S_ACCOUNT_NAME)?;
            }
        }
        db.set_setting(S_LOGIN_GENERATION, &(login_generation(db)? + 1).to_string())?;
        Ok(db.conn.execute(
            "UPDATE write_plans SET status = 'superseded', decided_at = ?1, result_json = ?2
             WHERE status = 'pending' AND (account_id IS NULL OR account_id IS NOT ?3)",
            params![now(), serde_json::json!({"note": "Trakt 登入換了帳號或登出，這份差異作廢"}).to_string(), who.map(|w| w.0)],
        )?)
    })
}

pub fn show_rating_write(db: &Db) -> Result<bool> {
    db.flag(S_SHOW_RATING)
}

// ------------------------------------------------------------ show rating origin (ADR §3)

/// The origin's whole lifecycle is in [`crate::origin`]; this is its read.
pub use crate::origin::show_origin;

/// See [`crate::model::Options::show_rating_owed`].
pub fn show_rating_owed(db: &Db, account: &str, show_id: u64) -> Result<bool> {
    Ok(db.conn.query_row("SELECT 1 FROM show_rating_owed WHERE account_id = ?1 AND show_id = ?2", params![account, show_id as i64], |_| Ok(())).optional()?.is_some())
}

/// Each confirmed season-rating change adds a separate debt mark.
fn show_rating_owed_marks(db: &Db, account: &str, show_id: u64) -> Result<Vec<String>> {
    let mut st = db.conn.prepare("SELECT mark FROM show_rating_owed WHERE account_id = ?1 AND show_id = ?2 ORDER BY rowid")?;
    let rows = st.query_map(params![account, show_id as i64], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(rows)
}

/// A read-back confirmed a season-rating change the app made: the show
/// rating owes the mean (R5). Adds a debt row; returns its mark.
fn owe_show_rating(db: &Db, account: &str, show_id: u64) -> Result<String> {
    let mark: String = db.conn.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    db.conn.execute("INSERT INTO show_rating_owed(account_id, show_id, since, mark) VALUES (?1, ?2, ?3, ?4)", params![account, show_id as i64, now(), mark])?;
    Ok(mark)
}

/// When the show rating matches the mean, clear the captured debt and any
/// marks this read itself created. Return true if no other debt remains.
pub fn end_show_rating_debt(db: &Db, account: &str, show_id: u64, before: &BeforeRead) -> Result<bool> {
    let made = before.made.borrow();
    for mark in before.owed_marks.iter().chain(made.iter()) {
        db.conn.execute("DELETE FROM show_rating_owed WHERE account_id = ?1 AND show_id = ?2 AND mark = ?3", params![account, show_id as i64, mark])?;
    }
    Ok(!show_rating_owed(db, account, show_id)?)
}

/// Capture holds and debt marks with [`before_read`] immediately before
/// reading Trakt. Reuse this snapshot for every operation on that response
/// so it cannot settle requests or debt added while the read was in flight.
#[derive(Debug, Default)]
pub struct BeforeRead {
    pub holds: Vec<Hold>,
    owed_marks: Vec<String>,
    /// the debt rows this read made by confirming season ratings
    made: std::cell::RefCell<Vec<String>>,
}

pub fn before_read(db: &Db, account: &str, kind: Kind, trakt_id: u64) -> Result<BeforeRead> {
    Ok(BeforeRead {
        holds: holds_of(db, account, kind, trakt_id)?,
        owed_marks: if kind == Kind::Show { show_rating_owed_marks(db, account, trakt_id)? } else { vec![] },
        made: Default::default(),
    })
}

/// A sent item awaiting confirmation (`sent` for 2xx, `unknown` for an
/// unclear answer). Block retries until read-back or owner release.
/// A hold ID always identifies the same request, even on a stale page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hold {
    pub id: i64,
    pub account_id: String,
    pub kind: Kind,
    pub trakt_id: u64,
    pub item: String,
    pub atom: Atom,
    pub state: String,
    pub plan_id: Option<i64>,
    pub work_id: Option<i64>,
    pub created_at: String,
    /// the request this hold waits on (`write_log.request_id`)
    pub request_id: String,
}

/// Hold `atom`, sent by the request `request_id`. A hold of an older
/// request for the same item is replaced by a new row (new id); SQLite
/// refuses that while an origin waits on the older request.
#[allow(clippy::too_many_arguments)]
pub fn add_hold(db: &Db, account: &str, target: &Target, atom: &Atom, state: &str, plan_id: i64, work_id: i64, request_id: &str) -> Result<()> {
    let Some(item) = atom.hold_key() else { return Ok(()) };
    db.conn
        .execute("DELETE FROM holds WHERE account_id = ?1 AND kind = ?2 AND trakt_id = ?3 AND item = ?4", params![account, target.kind.as_str(), target.trakt_id as i64, item])?;
    db.conn.execute(
        "INSERT INTO holds(account_id, kind, trakt_id, item, atom_json, state, plan_id, work_id, created_at, request_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![account, target.kind.as_str(), target.trakt_id as i64, item, serde_json::to_string(atom)?, state, plan_id, work_id, now(), request_id],
    )?;
    Ok(())
}

fn hold_row(r: &Row) -> rusqlite::Result<Hold> {
    let conv = |e: serde_json::Error| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e));
    Ok(Hold {
        id: r.get("id")?,
        account_id: r.get("account_id")?,
        kind: Kind::parse(&r.get::<_, String>("kind")?).unwrap_or(Kind::Show),
        trakt_id: r.get::<_, i64>("trakt_id")? as u64,
        item: r.get("item")?,
        atom: serde_json::from_str(&r.get::<_, String>("atom_json")?).map_err(conv)?,
        state: r.get("state")?,
        plan_id: r.get("plan_id")?,
        work_id: r.get("work_id")?,
        created_at: r.get("created_at")?,
        request_id: r.get("request_id")?,
    })
}

/// The account's holds on one Trakt entry, and the ones held under no
/// account (an unanswered request of an older version, review 3H1): those
/// hold the item back for every account.
pub fn holds_of(db: &Db, account: &str, kind: Kind, trakt_id: u64) -> Result<Vec<Hold>> {
    let mut st = db.conn.prepare("SELECT * FROM holds WHERE account_id IN (?1, '') AND kind = ?2 AND trakt_id = ?3 ORDER BY id")?;
    let rows = st.query_map(params![account, kind.as_str(), trakt_id as i64], hold_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn holds(db: &Db) -> Result<Vec<Hold>> {
    let mut st = db.conn.prepare("SELECT * FROM holds ORDER BY id DESC")?;
    let rows = st.query_map([], hold_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// Keep work()'s decoding rules even for malformed non-title fields. The
// review row already has an id of its own, so give the work id an alias.
const REVIEW_WORK: &str = "w.id AS linked_id, w.uid, w.bgm_id, w.name, w.name_cn, w.air_date, w.platform, w.eps, w.image_url, w.shelf";

fn review_title(r: &Row) -> rusqlite::Result<String> {
    let id = r.get::<_, Option<i64>>("linked_id")?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let w = work_fields(r, id)?;
    Ok(if w.name_cn.is_empty() { w.name } else { w.name_cn })
}

/// Keep holds visible even if the work was deleted or cannot be read.
pub fn holds_with_titles(db: &Db) -> Result<Vec<(Hold, Option<String>)>> {
    let mut st = db.conn.prepare(&format!("SELECT h.*, {REVIEW_WORK} FROM holds h LEFT JOIN works w ON w.id = h.work_id ORDER BY h.id DESC"))?;
    let rows = st.query_map([], |r| Ok((hold_row(r)?, review_title(r).ok())))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The owner checked Trakt, found the item is not there, and lets it be
/// written again. `id` is the hold the page showed; one that is gone (read
/// back, released, replaced) releases nothing (5H3). A show-rating hold
/// takes the origin waiting on its request along, in the same transaction:
/// that request was not applied ([`crate::origin::on_release`]).
pub fn release_hold(db: &Db, id: i64) -> Result<bool> {
    db.immediate(|| {
        let h = db.conn.query_row("SELECT * FROM holds WHERE id = ?1", [id], hold_row).optional()?;
        let Some(h) = h else { return Ok(false) };
        if h.atom.is_show_rating() {
            origin::on_release(db, &h.account_id, h.trakt_id, &h.request_id)?;
        }
        Ok(db.conn.execute("DELETE FROM holds WHERE id = ?1 AND request_id = ?2", params![id, h.request_id])? == 1)
    })
}

/// Resolve confirmed holds only while they still name the captured request.
/// Accountless holds require owner release. Confirming a season rating adds
/// debt for the show mean. Confirming a show rating settles its origin in
/// the same transaction as removing the hold ([`crate::origin::on_read_back`]).
pub fn resolve_holds(db: &Db, account: &str, m: &Mapping, t: &TraktState, before: &BeforeRead) -> Result<usize> {
    let mut n = 0;
    for h in &before.holds {
        if h.account_id != account || h.kind != m.kind || h.trakt_id != m.trakt_id {
            continue;
        }
        if crate::model::confirmed(&h.atom, m.season, t) == Some(true) {
            let (ended, owed) = db.immediate(|| {
                let same = db.conn.query_row("SELECT 1 FROM holds WHERE id = ?1 AND request_id = ?2", params![h.id, h.request_id], |_| Ok(())).optional()?.is_some();
                if !same {
                    return Ok((0, None));
                }
                let mut owed = None;
                if m.kind == Kind::Show && matches!(h.atom, Atom::SeasonRating { .. } | Atom::RemoveSeasonRating { .. }) {
                    owed = Some(owe_show_rating(db, account, m.trakt_id)?);
                }
                if h.atom.is_show_rating() {
                    origin::on_read_back(db, account, m.trakt_id, &h.request_id)?;
                }
                Ok((db.conn.execute("DELETE FROM holds WHERE id = ?1", [h.id])?, owed))
            })?;
            n += ended;
            if let Some(mark) = owed {
                before.made.borrow_mut().push(mark);
            }
        }
    }
    Ok(n)
}

// ------------------------------------------------------------ write plans

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredPlan {
    pub id: i64,
    pub work_id: i64,
    pub created_at: String,
    pub status: String,
    pub target: Target,
    pub ops: Vec<WriteOp>,
    pub notes: Vec<String>,
    /// to set by hand on the Trakt website (not sent)
    #[serde(default)]
    pub manual: Vec<String>,
    pub hash: String,
    pub result: Option<serde_json::Value>,
    pub decided_at: Option<String>,
    /// mapping version the diff was computed for (None: made by an older app)
    #[serde(default)]
    pub mapping_version: Option<i64>,
    #[serde(default)]
    pub confirm: Option<serde_json::Value>,
    /// the Trakt user the diff was computed for (None: made by an older app)
    #[serde(default)]
    pub account_id: Option<String>,
}

/// The fingerprint the owner confirms: everything that would be sent.
pub fn plan_hash(work_id: i64, target: &Target, ops: &[WriteOp]) -> String {
    let canon = serde_json::to_string(&(work_id, target.kind, target.trakt_id, ops)).unwrap();
    let d = Sha256::digest(canon.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// Save a new pending plan computed for mapping version `for_version` and
/// Trakt user `account`; older pending plans of the same work are superseded.
/// Refused if the mapping or the login changed while it was computed.
pub fn insert_plan(db: &Db, work_id: i64, target: &Target, plan: &Plan, for_version: i64, account: &str) -> Result<i64> {
    let hash = plan_hash(work_id, target, &plan.ops);
    db.immediate(|| {
        if mapping_version(db, work_id)? != Some(for_version) {
            bail!("作品對照在產生差異時被改過，這份差異作廢；請重新產生");
        }
        if account_id(db)?.as_deref() != Some(account) {
            bail!("Trakt 登入在產生差異時換了，這份差異作廢；請重新產生");
        }
        db.conn.execute("UPDATE write_plans SET status = 'superseded', decided_at = ?2 WHERE work_id = ?1 AND status = 'pending'", params![work_id, now()])?;
        db.conn.execute(
            "INSERT INTO write_plans(work_id, created_at, status, target_json, ops_json, notes_json, book_json, hash, mapping_version, account_id, manual_json)
             VALUES (?1, ?2, 'pending', ?3, ?4, ?5, '{}', ?6, ?7, ?8, ?9)",
            params![
                work_id,
                now(),
                serde_json::to_string(target)?,
                serde_json::to_string(&plan.ops)?,
                serde_json::to_string(&plan.notes)?,
                hash,
                for_version,
                account,
                serde_json::to_string(&plan.manual)?,
            ],
        )?;
        Ok(db.conn.last_insert_rowid())
    })
}

fn plan_row(r: &Row) -> rusqlite::Result<StoredPlan> {
    fn parse<T: serde::de::DeserializeOwned>(r: &Row, c: &str) -> rusqlite::Result<T> {
        let s: String = r.get(c)?;
        serde_json::from_str(&s).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
    }
    Ok(StoredPlan {
        id: r.get("id")?,
        work_id: r.get("work_id")?,
        created_at: r.get("created_at")?,
        status: r.get("status")?,
        target: parse(r, "target_json")?,
        ops: parse(r, "ops_json")?,
        notes: parse(r, "notes_json")?,
        manual: parse(r, "manual_json")?,
        hash: r.get("hash")?,
        result: r.get::<_, Option<String>>("result_json")?.and_then(|s| serde_json::from_str(&s).ok()),
        decided_at: r.get("decided_at")?,
        mapping_version: r.get("mapping_version")?,
        confirm: r.get::<_, Option<String>>("confirm_json")?.and_then(|s| serde_json::from_str(&s).ok()),
        account_id: r.get("account_id")?,
    })
}

pub fn get_plan(db: &Db, id: i64) -> Result<StoredPlan> {
    db.conn.query_row("SELECT * FROM write_plans WHERE id = ?1", [id], plan_row).with_context(|| format!("plan {id}"))
}

/// The newest `limit` plans in `statuses` (every status if empty). The status
/// filter runs in SQL before the limit, so an old pending plan never drops out
/// behind newer handled ones (review M7). There is at most one pending plan
/// per work, so the pending list needs no limit at all (2M2).
pub fn plans(db: &Db, statuses: &[&str], limit: usize) -> Result<Vec<StoredPlan>> {
    plans_where(db, statuses, None, limit)
}

pub fn plans_of_work(db: &Db, work_id: i64, limit: usize) -> Result<Vec<StoredPlan>> {
    plans_where(db, &[], Some(work_id), limit)
}

/// As in plans(), decode the entire selected page before surfacing a
/// missing or unreadable work. A broken reference must not shorten the list.
pub fn plans_with_titles(db: &Db, statuses: &[&str], limit: usize) -> Result<Vec<(StoredPlan, String)>> {
    // Limit before joining so a short history page only reads its own works.
    let (page, args) = plans_query(statuses, None, limit);
    let sql = format!("SELECT p.*, {REVIEW_WORK} FROM ({page}) p LEFT JOIN works w ON w.id = p.work_id ORDER BY p.id DESC");
    let mut st = db.conn.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args), |r| Ok((plan_row(r)?, review_title(r))))?.collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(p, title)| {
            let title = title.with_context(|| format!("work {}", p.work_id))?;
            Ok((p, title))
        })
        .collect()
}

fn plans_where(db: &Db, statuses: &[&str], work_id: Option<i64>, limit: usize) -> Result<Vec<StoredPlan>> {
    let (sql, args) = plans_query(statuses, work_id, limit);
    let mut st = db.conn.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args), plan_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn plans_query(statuses: &[&str], work_id: Option<i64>, limit: usize) -> (String, Vec<rusqlite::types::Value>) {
    use rusqlite::types::Value as V;
    let mut sql = "SELECT * FROM write_plans WHERE 1 = 1".to_string();
    let mut args: Vec<V> = vec![];
    if !statuses.is_empty() {
        sql.push_str(&format!(" AND status IN ({})", vec!["?"; statuses.len()].join(", ")));
        args.extend(statuses.iter().map(|s| V::Text(s.to_string())));
    }
    if let Some(w) = work_id {
        sql.push_str(" AND work_id = ?");
        args.push(V::Integer(w));
    }
    sql.push_str(" ORDER BY id DESC LIMIT ?");
    args.push(V::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
    (sql, args)
}

pub fn count_plans(db: &Db, status: &str) -> Result<usize> {
    Ok(db.conn.query_row("SELECT COUNT(*) FROM write_plans WHERE status = ?1", [status], |r| r.get::<_, i64>(0))? as usize)
}

/// Compare-and-swap a plan's status; false if it was not in `from`.
pub fn transition_plan(db: &Db, id: i64, from: &str, to: &str, result: Option<&serde_json::Value>) -> Result<bool> {
    let n = db.conn.execute(
        "UPDATE write_plans SET status = ?3, result_json = COALESCE(?4, result_json), decided_at = ?5 WHERE id = ?1 AND status = ?2",
        params![id, from, to, result.map(|r| r.to_string()), now()],
    )?;
    Ok(n == 1)
}

/// pending → sending (a live confirmation took it).
pub fn claim_plan(db: &Db, id: i64) -> Result<bool> {
    let n = db
        .conn
        .execute("UPDATE write_plans SET status = 'sending', confirm_json = '{\"mode\":\"live\"}', decided_at = ?2 WHERE id = ?1 AND status = 'pending'", params![id, now()])?;
    Ok(n == 1)
}

pub fn log_dry_run(db: &Db, plan_id: i64, path: &str, body: &serde_json::Value) -> Result<()> {
    db.conn.execute(
        "INSERT INTO write_log(plan_id, at, mode, method, path, body_json, outcome) VALUES (?1, ?2, 'dry_run', 'POST', ?3, ?4, 'dry_run')",
        params![plan_id, now(), path, body.to_string()],
    )?;
    Ok(())
}

/// Write-ahead journal: the request (and the items it carries) is recorded
/// as `sending` before it goes out, so a crash in between leaves those items
/// on hold at the next start (review M6, owner decision 2). Each request
/// gets a request id that is never reused ([`request_id`], review 5H2).
pub fn journal_begin(db: &Db, plan_id: i64, path: &str, body: &serde_json::Value, atoms: &[Atom]) -> Result<i64> {
    db.conn.execute(
        "INSERT INTO write_log(plan_id, at, mode, method, path, body_json, outcome, atoms_json, request_id)
         VALUES (?1, ?2, 'live', 'POST', ?3, ?4, 'sending', ?5, lower(hex(randomblob(16))))",
        params![plan_id, now(), path, body.to_string(), serde_json::to_string(atoms)?],
    )?;
    Ok(db.conn.last_insert_rowid())
}

/// The request id of journal entry `log_id`.
pub fn request_id(db: &Db, log_id: i64) -> Result<String> {
    db.conn
        .query_row("SELECT request_id FROM write_log WHERE id = ?1 AND request_id IS NOT NULL", [log_id], |r| r.get(0))
        .with_context(|| format!("journal entry {log_id} has no request id"))
}

/// Journal rows still `sending` (their process died): (log id, plan id,
/// request id, items). A row journalled by an older version has no items
/// stored: they are read back from the request body (review 3H1).
pub fn unanswered_requests(db: &Db) -> Result<Vec<(i64, i64, String, Vec<Atom>)>> {
    // migration 5 gave every unanswered row one; this only guards against a row without
    db.conn.execute("UPDATE write_log SET request_id = lower(hex(randomblob(16))) WHERE outcome = 'sending' AND request_id IS NULL", [])?;
    let mut st = db.conn.prepare("SELECT id, plan_id, request_id, atoms_json, path, body_json FROM write_log WHERE outcome = 'sending'")?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(id, plan, rid, a, path, body)| {
            let atoms = match a.and_then(|a| serde_json::from_str::<Vec<Atom>>(&a).ok()).filter(|items| !items.is_empty()) {
                Some(items) => items,
                None => {
                    let items = crate::trakt::write::atoms_of_body(&path, &serde_json::from_str(&body)?);
                    if items.is_empty() && path != crate::trakt::write::SYNC_WATCHLIST {
                        bail!("無法還原 Trakt 傳送紀錄 {id} 的待對帳項目");
                    }
                    items
                }
            };
            Ok((id, plan, rid, atoms))
        })
        .collect()
}

/// `outcome`: sent (2xx) | rejected (any other status) | unknown (no answer:
/// it may or may not be on Trakt) | cancelled (never went out).
pub fn journal_end(db: &Db, id: i64, outcome: &str, status: Option<u16>, response: Option<&serde_json::Value>) -> Result<()> {
    if !["sent", "rejected", "unknown", "cancelled"].contains(&outcome) {
        bail!("bad outcome {outcome}");
    }
    db.conn.execute(
        "UPDATE write_log SET outcome = ?2, status = ?3, response_json = ?4, at = ?5 WHERE id = ?1",
        params![id, outcome, status, response.map(|r| r.to_string()), now()],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteLogRow {
    pub plan_id: i64,
    pub at: String,
    pub mode: String,
    pub path: String,
    pub body: serde_json::Value,
    pub status: Option<u16>,
    #[serde(default)]
    pub outcome: Option<String>,
    /// what Trakt answered (`response_json`), when it did (fix 1, H4: the
    /// 觀看通知 confirm each item against it)
    #[serde(default)]
    pub response: Option<serde_json::Value>,
}

pub fn write_log(db: &Db, plan_id: Option<i64>) -> Result<Vec<WriteLogRow>> {
    let mut st = db
        .conn
        .prepare("SELECT plan_id, at, mode, path, body_json, status, outcome, response_json FROM write_log WHERE (?1 IS NULL OR plan_id = ?1) ORDER BY id DESC LIMIT 500")?;
    let rows = st
        .query_map([plan_id], |r| {
            Ok(WriteLogRow {
                plan_id: r.get(0)?,
                at: r.get(1)?,
                mode: r.get(2)?,
                path: r.get(3)?,
                body: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                status: r.get(5)?,
                outcome: r.get(6)?,
                response: r.get::<_, Option<String>>(7)?.and_then(|t| serde_json::from_str(&t).ok()),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ------------------------------------------------------------ library

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Folder {
    pub id: i64,
    pub path: String,
    pub work_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileRow {
    pub id: i64,
    pub folder_id: i64,
    pub path: String,
    pub size: u64,
    pub episode: Option<u32>,
    pub position_sec: Option<f64>,
    pub duration_sec: Option<f64>,
    pub percent: Option<f64>,
}

pub fn add_folder(db: &Db, path: &str, work_id: Option<i64>) -> Result<i64> {
    db.conn.execute(
        "INSERT INTO folders(path, work_id, added_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(path) DO UPDATE SET work_id = COALESCE(excluded.work_id, folders.work_id)",
        params![path, work_id, now()],
    )?;
    Ok(db.conn.query_row("SELECT id FROM folders WHERE path = ?1", [path], |r| r.get(0))?)
}

#[derive(Debug, Serialize, PartialEq)]
pub struct WorkTitle {
    pub id: i64,
    pub name: String,
    pub name_cn: String,
}

/// All choices for folder assignment, in the same order as the shelf.
pub fn work_titles(db: &Db) -> Result<Vec<WorkTitle>> {
    let mut st = db.conn.prepare("SELECT id, name, name_cn FROM works ORDER BY updated_at DESC, id DESC")?;
    let rows = st.query_map([], |r| Ok(WorkTitle { id: r.get(0)?, name: r.get(1)?, name_cn: r.get(2)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn folders(db: &Db) -> Result<Vec<Folder>> {
    let mut st = db.conn.prepare("SELECT id, path, work_id FROM folders ORDER BY id")?;
    let rows = st.query_map([], |r| Ok(Folder { id: r.get(0)?, path: r.get(1)?, work_id: r.get(2)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn set_folder_work(db: &Db, folder_id: i64, work_id: Option<i64>) -> Result<()> {
    db.conn.execute("UPDATE folders SET work_id = ?2 WHERE id = ?1", params![folder_id, work_id])?;
    Ok(())
}

pub fn remove_folder(db: &Db, folder_id: i64) -> Result<()> {
    db.conn.execute("DELETE FROM folders WHERE id = ?1", [folder_id])?;
    Ok(())
}

pub fn folder_path(db: &Db, folder_id: i64) -> Result<Option<String>> {
    Ok(db.conn.query_row("SELECT path FROM folders WHERE id = ?1", [folder_id], |r| r.get(0)).optional()?)
}

pub fn upsert_file(db: &Db, folder_id: i64, path: &str, size: u64, episode: Option<u32>, parsed: &serde_json::Value) -> Result<i64> {
    db.conn.execute(
        "INSERT INTO files(folder_id, path, size, episode, parsed_json, seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(path) DO UPDATE SET folder_id = excluded.folder_id, size = excluded.size, episode = excluded.episode,
           parsed_json = excluded.parsed_json, seen_at = excluded.seen_at",
        params![folder_id, path, size as i64, episode, parsed.to_string(), now()],
    )?;
    Ok(db.conn.query_row("SELECT id FROM files WHERE path = ?1", [path], |r| r.get(0))?)
}

/// Forget files of the folder that the scan did not see, except under
/// `unreadable` directories (a folder that could not be read this time keeps
/// its files and their resume points, M3).
pub fn prune_files(db: &Db, folder_id: i64, keep: &HashSet<String>, unreadable: &[std::path::PathBuf]) -> Result<usize> {
    let existing: Vec<(i64, String)> = {
        let mut st = db.conn.prepare("SELECT id, path FROM files WHERE folder_id = ?1")?;
        let rows = st.query_map([folder_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut n = 0;
    for (id, p) in existing {
        let shielded = unreadable.iter().any(|d| std::path::Path::new(&p).starts_with(d));
        if !keep.contains(&p) && !shielded {
            db.conn.execute("DELETE FROM files WHERE id = ?1", [id])?;
            n += 1;
        }
    }
    Ok(n)
}

fn file_row(r: &Row) -> rusqlite::Result<FileRow> {
    Ok(FileRow {
        id: r.get("id")?,
        folder_id: r.get("folder_id")?,
        path: r.get("path")?,
        size: r.get::<_, i64>("size")? as u64,
        episode: r.get::<_, Option<i64>>("episode")?.map(|e| e as u32),
        position_sec: r.get("position_sec")?,
        duration_sec: r.get("duration_sec")?,
        percent: r.get("percent")?,
    })
}

const FILE_SELECT: &str = "SELECT f.id, f.folder_id, f.path, f.size, f.episode, p.position_sec, p.duration_sec, p.percent
                           FROM files f LEFT JOIN playback p ON p.file_id = f.id";
const FILE_ORDER: &str = "f.episode IS NULL, f.episode, f.path";

pub fn files_of_work(db: &Db, work_id: i64) -> Result<Vec<FileRow>> {
    let mut st = db.conn.prepare(&format!("{FILE_SELECT} JOIN folders d ON d.id = f.folder_id WHERE d.work_id = ?1 ORDER BY {FILE_ORDER}"))?;
    let rows = st.query_map([work_id], file_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The first match in `files_of_work` order, without loading playback data.
pub fn first_file_id_for_episode(db: &Db, work_id: i64, episode: u32) -> Result<Option<i64>> {
    // Ordering by path alone makes SQLite walk the path index even for a miss.
    let sql = format!(
        "SELECT f.id FROM files f JOIN folders d ON d.id = f.folder_id
         WHERE d.work_id = ?1 AND f.episode = ?2 ORDER BY {FILE_ORDER} LIMIT 1"
    );
    Ok(db.conn.query_row(&sql, params![work_id, episode], |r| r.get(0)).optional()?)
}

pub fn files_of_folder(db: &Db, folder_id: i64) -> Result<Vec<FileRow>> {
    let mut st = db.conn.prepare(&format!("{FILE_SELECT} WHERE f.folder_id = ?1 ORDER BY {FILE_ORDER}"))?;
    let rows = st.query_map([folder_id], file_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn file(db: &Db, id: i64) -> Result<FileRow> {
    db.conn.query_row(&format!("{FILE_SELECT} WHERE f.id = ?1"), [id], file_row).with_context(|| format!("file {id}"))
}

/// The work a file belongs to (through its folder).
pub fn work_of_file(db: &Db, file_id: i64) -> Result<Option<i64>> {
    Ok(db.conn.query_row("SELECT d.work_id FROM files f JOIN folders d ON d.id = f.folder_id WHERE f.id = ?1", [file_id], |r| r.get(0)).optional()?.flatten())
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ShelfItem {
    pub work: Work,
    pub mapping_status: Option<String>,
    pub files: usize,
    pub watched: usize,
    /// The latest in-app rating of the work.
    pub rating: Option<u8>,
    pub pending_plan: bool,
}

fn file_counts_by_work(db: &Db) -> Result<HashMap<i64, usize>> {
    // Count only links that the single-work query could reach, even if a
    // previous writer left a dangling or malformed work_id.
    let mut st = db.conn.prepare(
        "SELECT w.id, COUNT(*) FROM files f JOIN folders d ON d.id = f.folder_id
         JOIN works w ON w.id = d.work_id GROUP BY w.id",
    )?;
    let counts = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(counts)
}

/// Keep work IDs and their file counts in one read snapshot, even if another
/// connection removes a work and reuses its ID while the shelf is loading.
pub fn shelf_items(db: &Db) -> Result<Vec<ShelfItem>> {
    let tx = db.conn.unchecked_transaction()?;
    let pending: BTreeSet<i64> = tx.prepare("SELECT work_id FROM write_plans WHERE status = 'pending'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let counts = file_counts_by_work(db)?;
    let mut st = db.conn.prepare(
        "SELECT w.*, m.status AS mapping_status, EXISTS (SELECT 1 FROM events e WHERE e.work_id = w.id) AS has_events
         FROM works w LEFT JOIN mappings m ON m.work_id = w.id
         ORDER BY w.updated_at DESC, w.id DESC",
    )?;
    let mut rows = st.query([])?;
    let mut out = vec![];
    while let Some(row) = rows.next()? {
        let work = work_row(row)?;
        let status: Option<String> = row.get("mapping_status")?;
        let has_events: bool = row.get("has_events")?;
        out.push(ShelfItem {
            mapping_status: status.map(|s| MapStatus::parse(&s).unwrap_or(MapStatus::Uncertain).as_str().to_string()),
            files: counts.get(&work.id).copied().unwrap_or_default(),
            watched: if has_events { watched_episodes(db, work.id)?.len() } else { 0 },
            rating: if has_events { local_rating(db, work.id)? } else { None },
            pending_plan: pending.contains(&work.id),
            work,
        });
    }
    tx.commit()?;
    Ok(out)
}

#[derive(Debug, Serialize, PartialEq)]
pub struct FolderView {
    pub folder: Folder,
    pub work_name: Option<String>,
    pub files: Vec<FileRow>,
}

fn files_by_folder(db: &Db) -> Result<HashMap<i64, Vec<FileRow>>> {
    // Filter orphan files before sorting or decoding. Unassigned folders still count.
    let mut st = db.conn.prepare(&format!("{FILE_SELECT} JOIN folders d ON d.id = f.folder_id ORDER BY f.folder_id, {FILE_ORDER}"))?;
    let mut files = HashMap::new();
    for row in st.query_map([], file_row)? {
        let file = row?;
        files.entry(file.folder_id).or_insert_with(Vec::new).push(file);
    }
    Ok(files)
}

/// Read files, folder links and display names from the same snapshot.
pub fn folder_views(db: &Db) -> Result<Vec<FolderView>> {
    let tx = db.conn.unchecked_transaction()?;
    let mut files = files_by_folder(db)?;
    let mut out = vec![];
    for folder in folders(db)? {
        let work_name = folder.work_id.and_then(|id| work(db, id).ok()).map(|w| if w.name_cn.is_empty() { w.name } else { w.name_cn });
        out.push(FolderView { files: files.remove(&folder.id).unwrap_or_default(), work_name, folder });
    }
    tx.commit()?;
    Ok(out)
}

/// What mpv reports back is bound to what was started: a session row that
/// goes away with the file, its folder or its work (foreign keys), plus the
/// path and a fingerprint of the file taken at the start.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlayStart {
    pub token: String,
    pub file: FileRow,
    pub work_id: Option<i64>,
}

pub(crate) fn fingerprint(path: &str) -> Option<(i64, String)> {
    metadata_fingerprint(&std::fs::metadata(path).ok()?)
}

pub(crate) fn metadata_fingerprint(md: &std::fs::Metadata) -> Option<(i64, String)> {
    let mtime = md.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos().to_string();
    Some((md.len() as i64, mtime))
}

pub fn begin_play(db: &Db, file_id: i64) -> Result<PlayStart> {
    let initial = file(db, file_id)?;
    let (size, mtime) = fingerprint(&initial.path).with_context(|| format!("讀不到檔案 {}", initial.path))?;
    let token = crate::trakt::auth::random_token(12);
    db.immediate(|| {
        let file = file(db, file_id)?;
        if file.path != initial.path || file.folder_id != initial.folder_id {
            bail!("檔案已變更，請重新選擇");
        }
        let work_id = work_of_file(db, file_id)?;
        db.conn.execute(
            "INSERT INTO play_sessions(token, file_id, work_id, path, size, mtime, started_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![token, file_id, work_id, file.path, size, mtime, now()],
        )?;
        Ok(PlayStart { token, file, work_id })
    })
}

/// The resume point while mpv plays, only while the play session stands and
/// its file id still means the same path (M4). False = not saved.
pub fn save_play_progress(db: &Db, token: &str, position: f64, duration: Option<f64>, percent: Option<f64>) -> Result<bool> {
    let n = db.conn.execute(
        "INSERT INTO playback(file_id, position_sec, duration_sec, percent, updated_at)
         SELECT s.file_id, ?2, ?3, ?4, ?5 FROM play_sessions s JOIN files f ON f.id = s.file_id AND f.path = s.path WHERE s.token = ?1
         ON CONFLICT(file_id) DO UPDATE SET position_sec = excluded.position_sec, duration_sec = COALESCE(excluded.duration_sec, playback.duration_sec),
           percent = COALESCE(excluded.percent, playback.percent), updated_at = excluded.updated_at",
        params![token, position, duration, percent, now()],
    )?;
    Ok(n == 1)
}

/// Last mpv sample, kept in [`crate::journal`] until the play ends and SQLite records it once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub percent: Option<f64>,
    /// Seconds played, excluding pauses and seeks. Older journal entries default to zero.
    #[serde(default)]
    pub watched_sec: f64,
}

/// The end of a local file's play with its last sample: the resume point
/// and the episode event in one transaction (once per session).
pub fn end_play_with(db: &Db, token: &str, s: &Sample) -> Result<PlayEnd> {
    db.immediate(|| {
        // Record watched time while the session still identifies the file.
        crate::watch::record_file_play(db, token, s)?;
        let outcome = finish_file(db, token, s)?;
        db.conn.execute("DELETE FROM play_sessions WHERE token = ?1", [token])?;
        Ok(outcome)
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlayEnd {
    /// a progress event for this work's episode
    Recorded { work_id: i64, episode: u32, watched: bool },
    /// No work, episode number or sufficient progress. A resume point may still be saved.
    NotRecorded { reason: String },
    /// The original work or file changed during playback.
    Discarded { reason: String },
}

/// Record an episode only if its number is known and the original work,
/// folder binding and file still match the session.
pub fn end_play(db: &Db, token: &str, percent: Option<f64>) -> Result<PlayEnd> {
    end_play_with(db, token, &Sample { percent, ..Default::default() })
}

fn finish_file(db: &Db, token: &str, s: &Sample) -> Result<PlayEnd> {
    let row: Option<(i64, Option<i64>, String, i64, String)> = db
        .conn
        .query_row("SELECT file_id, work_id, path, size, mtime FROM play_sessions WHERE token = ?1", [token], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .optional()?;
    let discard = |why: &str| Ok(PlayEnd::Discarded { reason: format!("{why}，這次播放不記錄") });
    let Some((file_id, work_id, path, size, mtime)) = row else {
        return discard("播放途中作品、資料夾或檔案被移除了");
    };
    let current = db.conn.query_row(&format!("{FILE_SELECT} WHERE f.id = ?1"), [file_id], file_row).optional()?;
    let Some(f) = current.filter(|f| f.path == path) else { return discard("播放途中檔案換了") };
    if work_of_file(db, file_id)? != work_id {
        return discard("播放途中資料夾改成了別的作品");
    }
    if fingerprint(&path) != Some((size, mtime)) {
        return discard("檔案在播放途中被換掉了");
    }
    if let Some(pos) = s.position {
        save_play_progress(db, token, pos, s.duration, s.percent)?;
    }
    let Some(work_id) = work_id else { return Ok(PlayEnd::NotRecorded { reason: "這個資料夾還沒有指定作品".into() }) };
    let Some(ep) = f.episode else {
        return Ok(PlayEnd::NotRecorded { reason: "檔名認不出集數，不當成看過正片（只記續播位置）".into() });
    };
    let Some(pct) = s.percent.filter(|p| *p >= crate::model::MIN_PROGRESS as f64) else {
        return Ok(PlayEnd::NotRecorded { reason: "進度不明或太少".into() });
    };
    let watched = crate::sync::record_progress(db, work_id, ep, pct)?;
    Ok(PlayEnd::Recorded { work_id, episode: ep, watched })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Plan;

    fn db_with_work() -> (Db, i64) {
        let db = Db::open_in_memory().unwrap();
        let id = upsert_work(&db, &NewWork { bgm_id: Some(100), name: "テスト".into(), eps: Some(2), ..Default::default() }).unwrap();
        set_account(&db, Some(("uuid-me", "me"))).unwrap();
        (db, id)
    }

    #[test]
    fn upsert_by_bangumi_id() {
        let (db, id) = db_with_work();
        let again = upsert_work(&db, &NewWork { bgm_id: Some(100), name: "テスト2".into(), ..Default::default() }).unwrap();
        assert_eq!(id, again);
        let w = work(&db, id).unwrap();
        assert_eq!(w.name, "テスト2");
        assert_eq!(w.eps, Some(2), "missing eps does not erase the known count");
    }

    #[test]
    fn shelf_and_event_mutations_roll_back_together() -> Result<()> {
        let (db, id) = db_with_work();
        db.conn.execute_batch("CREATE TEMP TRIGGER no_event BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'blocked'); END;")?;
        assert!(set_shelf(&db, id, Some(Shelf::Want)).is_err());
        assert_eq!(work(&db, id)?.shelf, None);
        db.conn.execute_batch("DROP TRIGGER no_event; CREATE TEMP TRIGGER no_touch BEFORE UPDATE ON works BEGIN SELECT RAISE(ABORT, 'blocked'); END;")?;
        assert!(add_event(&db, id, 1, EpisodeEvent::AddWant, None).is_err());
        assert!(events(&db, id)?.is_empty());
        Ok(())
    }

    #[test]
    fn shelf_follows_progress() {
        let (db, id) = db_with_work();
        add_event(&db, id, 1, EpisodeEvent::Progress(50.0), None).unwrap();
        update_shelf_after_progress(&db, id).unwrap();
        assert_eq!(work(&db, id).unwrap().shelf, Some(Shelf::Watching));
        add_event(&db, id, 1, EpisodeEvent::Progress(95.0), None).unwrap();
        add_event(&db, id, 2, EpisodeEvent::Progress(85.0), None).unwrap();
        update_shelf_after_progress(&db, id).unwrap();
        assert_eq!(work(&db, id).unwrap().shelf, Some(Shelf::Watched));
        assert_eq!(watched_episodes(&db, id).unwrap(), BTreeSet::from([1, 2]));
    }

    #[test]
    fn watched_episodes_survive_rewatches_but_ratings_alone_do_not_count() -> Result<()> {
        let (db, id) = db_with_work();
        add_event(&db, id, 1, EpisodeEvent::MarkWatched, None)?;
        add_event(&db, id, 1, EpisodeEvent::Progress(10.0), None)?;
        add_event(&db, id, 2, EpisodeEvent::Rate(9), None)?;
        add_event(&db, id, 2, EpisodeEvent::Unrate, None)?;
        assert_eq!(watched_episodes(&db, id)?, BTreeSet::from([1]));
        Ok(())
    }

    fn map_show(db: &Db, id: i64, trakt_id: u64) -> i64 {
        save_mapping(
            db,
            id,
            &MappingRow {
                status: MapStatus::Manual,
                kind: Some(Kind::Show),
                trakt_id: Some(trakt_id),
                trakt_slug: String::new(),
                trakt_title: String::new(),
                season: 1,
                episode_start: 1,
                trakt_season_eps: None,
                trakt_aired: None,
                airing: false,
                source: "manual".into(),
                reasons: vec![],
                candidates: serde_json::json!({}),
                updated_at: String::new(),
                version: 0,
                air_status: String::new(),
            },
        )
        .unwrap();
        mapping_version(db, id).unwrap().unwrap()
    }

    fn watchlist_plan() -> (Target, Plan) {
        let target = Target { kind: Kind::Show, trakt_id: 9, title: "x".into() };
        let plan = Plan { ops: vec![WriteOp::AddWatchlist { season: 1 }], ..Default::default() };
        (target, plan)
    }

    fn pending_watchlist() -> (Db, i64, i64, Target, Plan, i64) {
        let (db, id) = db_with_work();
        let (target, plan) = watchlist_plan();
        let version = map_show(&db, id, target.trakt_id);
        let pending = insert_plan(&db, id, &target, &plan, version, "uuid-me").unwrap();
        (db, id, version, target, plan, pending)
    }

    #[test]
    fn review_plans_match_filtered_page_and_keep_work_errors() -> Result<()> {
        let (db, first, version, target, plan, old) = pending_watchlist();
        transition_plan(&db, old, "pending", "written", None)?;
        let recent = insert_plan(&db, first, &target, &plan, version, "uuid-me")?;
        transition_plan(&db, recent, "pending", "failed", None)?;
        let second = upsert_work(&db, &NewWork { name: "second".into(), name_cn: "localized".into(), ..Default::default() })?;
        let v = map_show(&db, second, target.trakt_id);
        let pending = insert_plan(&db, second, &target, &plan, v, "uuid-me")?;
        let history = ["written", "failed"];
        assert_eq!(plans_with_titles(&db, &history, 1)?, [(get_plan(&db, recent)?, work(&db, first)?.name)]);
        assert_eq!(plans_with_titles(&db, &["pending"], usize::MAX)?, [(get_plan(&db, pending)?, "localized".into())]);
        assert_eq!(plans_with_titles(&db, &[], 3)?.into_iter().map(|(p, _)| p).collect::<Vec<_>>(), plans(&db, &[], 3)?);

        db.conn.execute_batch("PRAGMA foreign_keys = OFF")?;
        db.conn.execute("UPDATE write_plans SET work_id = 999 WHERE id = ?1", [old])?;
        assert_eq!(plans_with_titles(&db, &history, 1)?.len(), 1);
        let error = plans_with_titles(&db, &history, 2).unwrap_err();
        assert_eq!(format!("{error:#}"), format!("{:#}", work(&db, 999).unwrap_err()));
        db.conn.execute("UPDATE write_plans SET ops_json = 'bad' WHERE id = ?1", [old])?;
        assert_eq!(plans_with_titles(&db, &history, 1)?.len(), 1);
        assert_eq!(plans_with_titles(&db, &history, 2).unwrap_err().to_string(), plans(&db, &history, 2).unwrap_err().to_string());
        Ok(())
    }

    #[test]
    fn review_holds_keep_orphans_and_only_tolerate_work_errors() -> Result<()> {
        let (db, id, _, target, _, plan) = pending_watchlist();
        for (episode, work) in [(1, id), (2, 999), (3, id)] {
            add_hold(&db, "me", &target, &Atom::HistoryEpisode { season: 1, episode, watched_at: None }, "unknown", plan, work, "r")?;
        }
        db.conn.execute("UPDATE holds SET work_id = NULL WHERE id = (SELECT MAX(id) FROM holds)", [])?;
        let rows = holds_with_titles(&db)?;
        assert_eq!(rows.iter().map(|(h, _)| h.clone()).collect::<Vec<_>>(), holds(&db)?);
        assert_eq!(rows.into_iter().map(|(_, title)| title).collect::<Vec<_>>(), [None, None, Some(work(&db, id)?.name)]);
        db.conn.execute("UPDATE works SET name_cn = 'translated'", [])?;
        assert_eq!(holds_with_titles(&db)?[2].1.as_deref(), Some("translated"));
        db.conn.execute("UPDATE works SET eps = 'invalid'", [])?;
        assert_eq!(holds_with_titles(&db)?[2].1, None);
        assert_eq!(plans_with_titles(&db, &[], 1).unwrap_err().to_string(), format!("work {id}"));
        db.conn.execute("UPDATE holds SET atom_json = 'bad' WHERE work_id IS NULL", [])?;
        assert_eq!(holds_with_titles(&db).unwrap_err().to_string(), holds(&db).unwrap_err().to_string());
        Ok(())
    }

    #[test]
    fn new_plan_supersedes_pending_one() {
        let (db, id, v, t, p, a) = pending_watchlist();
        let b = insert_plan(&db, id, &t, &p, v, "uuid-me").unwrap();
        assert_eq!(get_plan(&db, a).unwrap().status, "superseded");
        assert_eq!(get_plan(&db, b).unwrap().status, "pending");
        assert!(transition_plan(&db, b, "pending", "sending", None).unwrap());
        assert!(!transition_plan(&db, b, "pending", "sending", None).unwrap(), "second confirm loses the race");
    }

    #[test]
    fn recovery_retains_unreadable_requests_until_they_can_be_held() -> Result<()> {
        let (db, id) = db_with_work();
        let v = map_show(&db, id, 9);
        let target = Target { kind: Kind::Show, trakt_id: 9, title: "x".into() };
        let plan = insert_plan(&db, id, &target, &Plan::default(), v, "uuid-me")?;
        db.conn.execute("UPDATE write_plans SET notes_json = 'broken' WHERE id = ?1", [plan])?;
        assert!(shelf_items(&db)?[0].pending_plan);
        assert!(claim_plan(&db, plan)?);
        let body = serde_json::json!({"shows":[{"seasons":[{"number":1,"episodes":[{"number":2}]}]}]});
        let log = journal_begin(&db, plan, crate::trakt::write::SYNC_HISTORY, &body, &[])?;
        assert!(crate::gate::recover(&db).is_err());
        assert_eq!(unanswered_requests(&db)?[0].0, log);
        db.conn.execute("UPDATE write_plans SET notes_json = '[]' WHERE id = ?1", [plan])?;
        db.conn.execute("UPDATE write_log SET atoms_json = 'broken', body_json = 'null' WHERE id = ?1", [log])?;
        assert!(crate::gate::recover(&db).is_err());
        assert_eq!(get_plan(&db, plan)?.status, "sending");
        db.conn.execute("UPDATE write_log SET body_json = ?1 WHERE id = ?2", params![body.to_string(), log])?;
        assert_eq!(crate::gate::recover(&db)?, 1);
        let held = holds(&db)?;
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].item, "history:1:2");
        Ok(())
    }

    #[test]
    fn hash_covers_target_and_ops() {
        let t = Target { kind: Kind::Show, trakt_id: 9, title: "x".into() };
        let ops = vec![WriteOp::AddWatchlist { season: 1 }];
        let h = plan_hash(1, &t, &ops);
        assert_ne!(h, plan_hash(2, &t, &ops));
        assert_ne!(h, plan_hash(1, &Target { trakt_id: 10, ..t.clone() }, &ops));
        assert_ne!(h, plan_hash(1, &t, &[WriteOp::AddWatchlist { season: 2 }]));
        assert_eq!(h, plan_hash(1, &Target { title: "display only".into(), ..t }, &ops));
    }

    #[test]
    fn logging_in_as_someone_else_voids_pending_diffs() {
        let (db, id, v, t, p, a) = pending_watchlist();
        assert_eq!(set_account(&db, Some(("uuid-me", "me renamed"))).unwrap(), 0, "same account: the diff stays");
        assert_eq!(get_plan(&db, a).unwrap().status, "pending");
        assert_eq!(set_account(&db, Some(("uuid-b", "b"))).unwrap(), 1);
        assert_eq!(get_plan(&db, a).unwrap().status, "superseded");
        assert!(insert_plan(&db, id, &t, &p, v, "uuid-me").is_err(), "a diff computed for the old login is refused");
        let b = insert_plan(&db, id, &t, &p, v, "uuid-b").unwrap();
        set_account(&db, None).unwrap();
        assert_eq!(get_plan(&db, b).unwrap().status, "superseded", "logging out voids every pending diff");
        assert_eq!(account_id(&db).unwrap(), None);
    }

    #[test]
    fn mapping_versions_guard_season_facts_and_plans() {
        let (db, id, v, t, p, plan) = pending_watchlist();
        // the owner picks another show: version moves on, the pending plan is void
        let v2 = map_show(&db, id, 10);
        assert_eq!(v2, v + 1);
        assert_eq!(get_plan(&db, plan).unwrap().status, "superseded");
        let f = Facts { trakt_season_eps: Some(12), trakt_aired: None, airing: false, air_status: "finished".into() };
        assert!(!save_season_facts(&db, id, v, &f, &[]).unwrap(), "an old read is dropped");
        assert!(save_season_facts(&db, id, v2, &f, &[]).unwrap());
        assert!(insert_plan(&db, id, &t, &p, v, "uuid-me").is_err(), "a plan computed for the old mapping is refused");
        // saving the same decision again keeps the version (and the plans)
        let plan2 = insert_plan(&db, id, &Target { trakt_id: 10, ..t }, &p, v2, "uuid-me").unwrap();
        assert_eq!(map_show(&db, id, 10), v2);
        assert_eq!(get_plan(&db, plan2).unwrap().status, "pending");
    }

    #[test]
    fn pending_plans_are_found_behind_many_newer_ones() {
        let (db, _, _, t, p, first) = pending_watchlist();
        let other = upsert_work(&db, &NewWork { bgm_id: Some(101), name: "b".into(), ..Default::default() }).unwrap();
        let vo = map_show(&db, other, 11);
        for _ in 0..30 {
            let x = insert_plan(&db, other, &Target { trakt_id: 11, ..t.clone() }, &p, vo, "uuid-me").unwrap();
            transition_plan(&db, x, "pending", "written", None).unwrap();
        }
        let pending = plans(&db, &["pending"], 5).unwrap();
        assert_eq!(pending.iter().map(|p| p.id).collect::<Vec<_>>(), vec![first]);
        assert_eq!(count_plans(&db, "written").unwrap(), 30);
    }

    /// 2M2: 201 works with a pending diff each: every one can be reached.
    #[test]
    fn the_pending_list_has_no_cut_off() {
        let (db, _) = db_with_work();
        let (t, p) = watchlist_plan();
        let mut ids = vec![];
        for i in 0..201 {
            let w = upsert_work(&db, &NewWork { bgm_id: Some(1000 + i), name: format!("w{i}"), ..Default::default() }).unwrap();
            let v = map_show(&db, w, 9);
            ids.push(insert_plan(&db, w, &t, &p, v, "uuid-me").unwrap());
        }
        let all = plans(&db, &["pending"], usize::MAX).unwrap();
        assert_eq!(all.len(), 201);
        assert!(all.iter().any(|p| p.id == ids[0]), "the oldest one too");
    }

    #[test]
    fn work_titles_match_shelf_order_including_ties_and_unassigned_works() -> Result<()> {
        let (db, first) = db_with_work();
        let second = upsert_work(&db, &NewWork { name: "second".into(), name_cn: "translated".into(), ..Default::default() })?;
        let third = upsert_work(&db, &NewWork { name: "third".into(), ..Default::default() })?;
        add_folder(&db, "assigned", Some(second))?;
        db.conn.execute("UPDATE works SET updated_at = CASE WHEN id = ?1 THEN '2026-02-01' ELSE '2026-01-01' END", [first])?;

        let titles = work_titles(&db)?;
        assert_eq!(titles.iter().map(|w| w.id).collect::<Vec<_>>(), [first, third, second]);
        let expected = shelf_items(&db)?
            .into_iter()
            .map(|item| {
                let work = item.work;
                WorkTitle { id: work.id, name: work.name, name_cn: work.name_cn }
            })
            .collect::<Vec<_>>();
        assert_eq!(titles, expected);
        Ok(())
    }

    #[test]
    fn shelf_items_count_files_across_current_folder_links() -> Result<()> {
        let (db, first) = db_with_work();
        let second = upsert_work(&db, &NewWork { name: "second".into(), ..Default::default() })?;
        let version = map_show(&db, first, 9);
        let (target, plan) = watchlist_plan();
        insert_plan(&db, first, &target, &plan, version, "uuid-me")?;
        add_event(&db, first, 1, EpisodeEvent::MarkWatched, None)?;
        let a = add_folder(&db, "a", Some(first))?;
        let b = add_folder(&db, "b", Some(first))?;
        let loose = add_folder(&db, "loose", None)?;
        for (folder, path, ep) in [(a, "a/1", Some(1)), (b, "b/1", Some(1)), (b, "b/extra", None), (loose, "loose/1", Some(1))] {
            upsert_file(&db, folder, path, 1, ep, &serde_json::Value::Null)?;
        }
        let items = shelf_items(&db)?;
        assert_eq!(items.iter().map(|i| i.work.clone()).collect::<Vec<_>>(), works(&db)?);
        let item = items.iter().find(|i| i.work.id == first).unwrap();
        assert_eq!((item.files, item.watched, item.mapping_status.as_deref(), item.pending_plan), (3, 1, Some("manual"), true));
        let other = items.iter().find(|i| i.work.id == second).unwrap();
        assert_eq!((other.files, other.watched, &other.mapping_status, other.pending_plan), (0, 0, &None, false));
        set_folder_work(&db, b, Some(second))?;
        for item in shelf_items(&db)? {
            assert_eq!(item.files, files_of_work(&db, item.work.id)?.len());
        }
        delete_work(&db, first)?;
        assert_eq!(file_counts_by_work(&db)?, HashMap::from([(second, 2)]));
        Ok(())
    }

    #[test]
    fn shelf_items_preserve_order_status_and_episode_state() -> Result<()> {
        let (db, first) = db_with_work();
        let second = upsert_work(&db, &NewWork { name: "second".into(), ..Default::default() })?;
        let third = upsert_work(&db, &NewWork { name: "third".into(), ..Default::default() })?;
        map_show(&db, first, 9);
        map_show(&db, second, 10);
        db.conn.execute_batch(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE mappings SET status = 'unknown';
             PRAGMA ignore_check_constraints = OFF;",
        )?;
        db.conn.execute("UPDATE mappings SET status = 'not_found' WHERE work_id = ?1", [second])?;
        add_event(&db, first, 1, EpisodeEvent::Progress(95.0), None)?;
        add_event(&db, first, 1, EpisodeEvent::Progress(10.0), None)?;
        add_event(&db, first, 2, EpisodeEvent::Progress(50.0), None)?;
        add_event(&db, second, 1, EpisodeEvent::Rate(8), None)?;
        db.conn.execute("UPDATE works SET updated_at = CASE WHEN id = ?1 THEN '2026-02-01' ELSE '2026-01-01' END", [first])?;

        let items = shelf_items(&db)?;
        assert_eq!(items.iter().map(|i| i.work.id).collect::<Vec<_>>(), [first, third, second]);
        assert_eq!(items.iter().map(|i| i.mapping_status.as_deref()).collect::<Vec<_>>(), [Some("uncertain"), None, Some("not_found")]);
        assert_eq!(items.iter().map(|i| i.watched).collect::<Vec<_>>(), [1, 0, 0]);
        assert_eq!(items.iter().map(|i| i.rating).collect::<Vec<_>>(), [None, None, Some(8)]);
        Ok(())
    }

    #[test]
    fn shelf_items_skip_unused_payloads_for_works_without_events() -> Result<()> {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        let (db, id) = db_with_work();
        let version = map_show(&db, id, 9);
        let target = Target { kind: Kind::Show, trakt_id: 9, title: "x".into() };
        let plan = Plan { ops: vec![WriteOp::AddWatchlist { season: 1 }], ..Default::default() };
        let pending = insert_plan(&db, id, &target, &plan, version, "uuid-me")?;
        db.conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read { table_name: "mappings", column_name: "candidates_json" }
            | AuthAction::Read { table_name: "write_plans", column_name: "ops_json" }
            | AuthAction::Read { table_name: "events", column_name: "event" } => Authorization::Deny,
            _ => Authorization::Allow,
        }));
        let items = shelf_items(&db)?;
        assert_eq!((items[0].mapping_status.as_deref(), items[0].watched, items[0].pending_plan), (Some("manual"), 0, true));
        assert!(transition_plan(&db, pending, "pending", "written", None)?);
        assert!(!shelf_items(&db)?[0].pending_plan);
        Ok(())
    }

    #[test]
    fn folder_views_preserve_order_names_and_playback() -> Result<()> {
        let (db, first) = db_with_work();
        let second = upsert_work(&db, &NewWork { name: "second".into(), name_cn: "localized".into(), ..Default::default() })?;
        let a = add_folder(&db, "z", Some(first))?;
        add_folder(&db, "empty", Some(second))?;
        let b = add_folder(&db, "b", None)?;
        for (folder, path, ep) in [(a, "z/extra", None), (a, "z/2", Some(2)), (b, "b/1", Some(1)), (a, "z/z", Some(1)), (a, "z/a", Some(1))] {
            upsert_file(&db, folder, path, 42, ep, &serde_json::Value::Null)?;
        }
        db.conn.execute(
            "INSERT INTO playback(file_id, position_sec, duration_sec, percent, updated_at)
             SELECT id, 10, 40, 25, 'now' FROM files WHERE path = 'z/z'",
            [],
        )?;
        let views = folder_views(&db)?;
        assert_eq!(views.iter().map(|v| v.folder.clone()).collect::<Vec<_>>(), folders(&db)?);
        assert_eq!(views.iter().map(|v| v.work_name.as_deref()).collect::<Vec<_>>(), [Some("テスト"), Some("localized"), None]);
        assert_eq!(views[0].files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["z/a", "z/z", "z/2", "z/extra"]);
        assert_eq!(views[0].files[1].percent, Some(25.0));
        for view in views {
            assert_eq!(view.files, files_of_folder(&db, view.folder.id)?);
        }
        Ok(())
    }

    #[test]
    fn folder_views_skip_orphan_files_before_decoding() -> Result<()> {
        let (db, work) = db_with_work();
        let loose = add_folder(&db, "loose", None)?;
        upsert_file(&db, loose, "loose/1", 1, Some(1), &serde_json::Value::Null)?;
        // Simulate rows left by a writer without foreign key enforcement. A
        // missing work still leaves a real folder, a missing folder does not.
        db.conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO folders(id, path, work_id, added_at) VALUES (42, 'detached', 99, 'now');
             INSERT INTO files(folder_id, path, size, seen_at) VALUES (42, 'detached/file', 1, 'now'), (99, X'FF', 1, 'now');
             PRAGMA foreign_keys = ON;",
        )?;
        let views = folder_views(&db)?;
        assert_eq!(views.len(), 2);
        for (view, folder) in views.into_iter().zip(folders(&db)?) {
            assert_eq!(view.work_name, None);
            assert_eq!(view.folder, folder);
            assert_eq!(view.files, files_of_folder(&db, folder.id)?);
        }
        assert_eq!(shelf_items(&db)?[0].files, files_of_work(&db, work)?.len());
        Ok(())
    }

    #[test]
    fn shelf_skips_files_with_invalid_work_links() -> Result<()> {
        let (db, work) = db_with_work();
        db.conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO folders(id, path, work_id, added_at) VALUES (42, 'broken', 'missing', 'now');
             INSERT INTO files(folder_id, path, size, seen_at) VALUES (42, 'broken/file', 1, 'now');
             PRAGMA foreign_keys = ON;",
        )?;
        assert_eq!(shelf_items(&db)?[0].files, files_of_work(&db, work)?.len());
        Ok(())
    }

    #[test]
    fn library_reads_keep_one_snapshot_during_id_reuse() -> Result<()> {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        fn check<T: PartialEq + std::fmt::Debug>(read: fn(&Db) -> Result<T>, table: &'static str, column: &'static str) -> Result<()> {
            let tmp = tempfile::tempdir()?;
            let path = tmp.path().join("library.db");
            let reader = Db::open(&path)?;
            let writer = Db::open(&path)?;
            let id = upsert_work(&reader, &NewWork { name: "old".into(), ..Default::default() })?;
            let folder = add_folder(&reader, "old", Some(id))?;
            upsert_file(&reader, folder, "old/1", 1, Some(1), &serde_json::Value::Null)?;
            let before = read(&reader)?;
            // Reuse both IDs between the file query and the parent lookup.
            reader.conn.authorizer(Some(move |ctx: AuthContext<'_>| {
                if matches!(ctx.action, AuthAction::Read { table_name, column_name } if table_name == table && column_name == column) {
                    writer
                        .immediate(|| {
                            remove_folder(&writer, folder)?;
                            delete_work(&writer, id)?;
                            let new = upsert_work(&writer, &NewWork { name: "new".into(), ..Default::default() })?;
                            assert_eq!(new, id);
                            assert_eq!(add_folder(&writer, "new", Some(new))?, folder);
                            Ok(())
                        })
                        .unwrap();
                }
                Authorization::Allow
            }));
            assert_eq!(read(&reader)?, before);
            reader.conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
            assert_eq!(work(&reader, id)?.name, "new");
            assert_eq!(folder_path(&reader, folder)?.as_deref(), Some("new"));
            assert!(files_of_folder(&reader, folder)?.is_empty());
            assert_ne!(read(&reader)?, before);
            Ok(())
        }
        check(shelf_items, "works", "name")?;
        check(folder_views, "folders", "path")
    }

    #[test]
    fn replaced_file_gets_no_resume_point_and_read_errors_can_retry() -> Result<()> {
        let (db, _) = db_with_work();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("movie.mkv");
        std::fs::write(&path, b"a")?;
        let folder = add_folder(&db, &dir.path().to_string_lossy(), None)?;
        let file_id = upsert_file(&db, folder, &path.to_string_lossy(), 1, None, &serde_json::json!({}))?;
        let play = begin_play(&db, file_id)?;
        let sample = Sample { position: Some(10.0), ..Default::default() };
        std::fs::write(&path, b"replacement")?;
        assert!(matches!(end_play_with(&db, &play.token, &sample)?, PlayEnd::Discarded { .. }));
        assert_eq!(file(&db, file_id)?.position_sec, None);
        let next = begin_play(&db, file_id)?;
        db.conn.execute("UPDATE files SET size = 'invalid' WHERE id = ?1", [file_id])?;
        assert!(end_play_with(&db, &next.token, &sample).is_err());
        db.conn.execute("UPDATE files SET size = 11 WHERE id = ?1", [file_id])?;
        assert!(matches!(end_play_with(&db, &next.token, &sample)?, PlayEnd::NotRecorded { .. }));
        assert_eq!(file(&db, file_id)?.position_sec, Some(10.0));
        Ok(())
    }

    #[test]
    fn playback_is_only_saved_for_the_same_file() {
        let (db, _) = db_with_work();
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("01.mkv");
        std::fs::write(&a, b"x").unwrap();
        let folder = add_folder(&db, &dir.path().to_string_lossy(), None).unwrap();
        let old = upsert_file(&db, folder, &a.to_string_lossy(), 1, Some(1), &serde_json::json!({})).unwrap();
        let play = begin_play(&db, old).unwrap();
        assert!(save_play_progress(&db, &play.token, 100.0, Some(1400.0), Some(7.0)).unwrap());
        // the folder is removed while mpv still plays; a new folder reuses the id
        remove_folder(&db, folder).unwrap();
        let folder2 = add_folder(&db, "D:/b", None).unwrap();
        let new = upsert_file(&db, folder2, "D:/b/05.mkv", 1, Some(5), &serde_json::json!({})).unwrap();
        assert_eq!(new, old, "SQLite handed the id on");
        assert!(!save_play_progress(&db, &play.token, 900.0, Some(1400.0), Some(64.0)).unwrap());
        assert_eq!(file(&db, new).unwrap().position_sec, None, "the old player wrote nothing into the new file");
        assert!(matches!(end_play(&db, &play.token, Some(100.0)).unwrap(), PlayEnd::Discarded { .. }));
    }
}
