//! Glue between the store, Trakt (read-only here) and the planner: compute a
//! work's mapping, refresh its Trakt season facts, and prepare a pending plan
//! for the owner to review. Nothing in this module writes to Trakt.

use crate::db::Db;
use crate::mapping::{self, aired_before, check, date_match, parse_date, resolve_table, DateVerdict, MatchLog, Season, Subject, TableInput};
use crate::model::{hold_back, plan, EpisodeEvent, Kind, MapStatus, Mapping, Options, Plan, TraktState, MAX_EXTRA_EPS};
use crate::store::{self, Facts, MappingRow, StoredPlan};
use crate::tables::Tables;
use crate::trakt::write::Target;
use crate::trakt::Trakt;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AirStatus {
    Airing,
    Finished,
    /// no evidence either way (e.g. the last episode is listed without a date)
    Unknown,
}

impl AirStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AirStatus::Airing => "airing",
            AirStatus::Finished => "finished",
            AirStatus::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeasonFacts {
    pub trakt_season_eps: Option<u32>,
    /// listed episodes; unless finished, only the ones that already aired
    pub trakt_aired: Option<BTreeSet<u32>>,
    pub status: AirStatus,
}

/// An episode that aired this recently (or is still to come) is evidence
/// that the unit airs now.
const AIRING_WINDOW_DAYS: i64 = 30;

/// What Trakt's episode list says about the mapped unit (pure).
///
/// Every status needs evidence from Trakt (reviews H11, 2H9):
/// * finished: the unit's last episode is listed with an air date in the
///   past, or the season is closed (the show ended / was canceled, or a later
///   regular season has aired);
/// * airing: an episode of the unit is still to come, or aired within the
///   last 30 days;
/// * anything else is unknown — never exception E1, no ratings, and an
///   automatic mapping goes to the owner.
pub fn season_facts(seasons: &[Season], show_status: Option<&str>, season: u32, episode_start: u32, unit_eps: Option<u32>, now: DateTime<Utc>) -> SeasonFacts {
    let Some(s) = seasons.iter().find(|s| s.number == season) else {
        return SeasonFacts { trakt_season_eps: None, trakt_aired: None, status: AirStatus::Unknown };
    };
    let listed: BTreeSet<u32> = s.episodes.iter().map(|e| e.number).collect();
    let aired: BTreeSet<u32> = s.episodes.iter().filter(|e| e.first_aired.as_deref().is_some_and(|a| aired_before(a, now))).map(|e| e.number).collect();
    let last = match unit_eps {
        Some(u) => match episode_start.checked_add(u.saturating_sub(1)) {
            Some(n) => Some(n),
            None => return SeasonFacts { trakt_season_eps: listed.iter().max().copied(), trakt_aired: None, status: AirStatus::Unknown },
        },
        None => None,
    };
    let in_unit = |n: u32| n >= episode_start && last.is_none_or(|l| n <= l);
    let recent_from = now - Duration::days(AIRING_WINDOW_DAYS);
    let airs_now = s
        .episodes
        .iter()
        .any(|e| in_unit(e.number) && e.first_aired.as_deref().and_then(|a| DateTime::parse_from_rfc3339(a).ok()).is_some_and(|a| a.with_timezone(&Utc) >= recent_from));
    // only a date that parses and lies ahead: an empty or unreadable one is
    // no evidence of anything (review 3H7)
    let future =
        s.episodes.iter().any(|e| in_unit(e.number) && e.first_aired.as_deref().and_then(|a| DateTime::parse_from_rfc3339(a).ok()).is_some_and(|a| a.with_timezone(&Utc) > now));
    let closed = show_status.is_some_and(|st| matches!(st, "ended" | "canceled"))
        || seasons.iter().any(|o| o.number > season && o.episodes.iter().any(|e| e.first_aired.as_deref().is_some_and(|a| aired_before(a, now))));
    let status = match last {
        _ if future => AirStatus::Airing,
        Some(l) if aired.contains(&l) || closed => AirStatus::Finished,
        _ if airs_now => AirStatus::Airing,
        _ => AirStatus::Unknown,
    };
    let finished = status == AirStatus::Finished;
    SeasonFacts { trakt_season_eps: listed.iter().max().copied(), trakt_aired: Some(if finished { listed } else { aired }), status }
}

/// Why an automatic mapping cannot stay automatic (owner decision
/// 2026-11-27: doubt goes to a person): the air status is unknown, or the
/// Bangumi unit does not fit the Trakt season even with exception E2.
pub fn doubts(f: &SeasonFacts, season: u32, episode_start: u32, unit_eps: Option<u32>) -> Vec<String> {
    let mut d = vec![];
    if f.status == AirStatus::Unknown {
        d.push("播出狀態不明：Trakt 上沒有這一季已經播完或正在播的證據".to_string());
    }
    match (f.trakt_season_eps, unit_eps) {
        (None, _) => d.push(format!("Trakt 第 {season} 季沒有集數表，無法核對")),
        (Some(ts), Some(u)) if f.status != AirStatus::Airing => {
            let last = u64::from(episode_start) + u64::from(u.saturating_sub(1));
            if ts < episode_start || last > u64::from(ts.saturating_add(MAX_EXTRA_EPS)) {
                d.push(format!("集數對不上：Bangumi {u} 集放不進 Trakt 第 {season} 季（{ts} 集，從第 {episode_start} 集起）"));
            }
        }
        _ => {}
    }
    d
}

pub fn subject_of(w: &store::Work) -> Subject {
    Subject { name: w.name.clone(), name_cn: w.name_cn.clone(), date: w.air_date.clone(), platform: w.platform.clone(), eps: w.eps }
}

/// Re-read the Trakt season of a show mapping and store the facts. They are
/// only stored if the mapping did not change while Trakt was being read (an
/// old read never overwrites a newer decision, review H3); if it did, this
/// fails and nothing is planned from the old read. An automatic mapping with
/// doubts becomes `uncertain` here.
pub fn refresh_season(db: &Db, trakt: &Trakt, work_id: i64) -> Result<Option<MappingRow>> {
    let w = store::work(db, work_id)?;
    let Some(row) = store::mapping(db, work_id)? else { return Ok(None) };
    if row.kind == Some(Kind::Show) {
        if let Some(id) = row.trakt_id {
            let seasons = trakt.show_seasons(id)?;
            let status = trakt.show_status(id)?;
            let f = season_facts(&seasons, status.as_deref(), row.season, row.episode_start, w.eps, Utc::now());
            let facts = Facts {
                trakt_season_eps: f.trakt_season_eps,
                trakt_aired: f.trakt_aired.clone(),
                airing: f.status == AirStatus::Airing,
                air_status: f.status.as_str().to_string(),
            };
            if !store::save_season_facts(db, work_id, row.version, &facts, &doubts(&f, row.season, row.episode_start, w.eps))? {
                anyhow::bail!("讀 Trakt 季資料時作品對照被改了，這次讀到的資料作廢（沒有寫入任何東西）");
            }
            return store::mapping(db, work_id);
        }
    }
    Ok(Some(row))
}

/// Run the approved mapping pipeline for one work. A `manual` / `skip` mapping
/// is kept unless `force` (bangumi2trakt never overwrites them on re-match).
/// The result is only saved if the mapping did not change while Trakt was
/// being searched; otherwise the owner's newer decision is returned as is.
pub fn compute_mapping(db: &Db, trakt: &Trakt, tables: &Tables, work_id: i64, force: bool) -> Result<MappingRow> {
    let existing = store::mapping(db, work_id)?;
    if let Some(existing) = &existing {
        if !force && matches!(existing.status, MapStatus::Manual | MapStatus::Skip) {
            return Ok(existing.clone());
        }
    }
    let expected = existing.as_ref().map(|e| e.version).unwrap_or(0);
    let w = store::work(db, work_id)?;
    let subject = subject_of(&w);
    let mut log = MatchLog::default();
    let verdict = date_match(trakt, &subject, &mut log)?;

    // The table only gives a candidate. It counts only if its TMDB id turns
    // into exactly one Trakt entry of the wanted kind (review H6); otherwise
    // the reason is kept and the mapping waits for the owner.
    let want = mapping::wanted_kind(&subject.platform);
    let hint = w.bgm_id.and_then(|b| tables.hints(b as u64).into_iter().next());
    let mut raw_hint = serde_json::Value::Null;
    let mut table = TableInput::None;
    let mut checked = None;
    if let Some(h) = &hint {
        raw_hint = json!({"source": h.source, "kind": h.kind, "tmdb_id": h.tmdb_id, "season": h.season});
        // a lookup Trakt cannot answer now leaves the table candidate unchecked (L1)
        let found = match trakt.lookup_tmdb(h.tmdb_id, h.kind) {
            Ok(f) => Some(f),
            Err(e) if crate::http::is_temporary(&e) => {
                log.failed.push(format!("用 TMDB {} 找 Trakt 條目：{e}", h.tmdb_id));
                table = TableInput::Unresolved(format!("{} 對照表的候選（TMDB {}）這次 Trakt 沒有回應", h.source, h.tmdb_id));
                None
            }
            Err(e) => return Err(e),
        };
        let ids: BTreeSet<u64> = found.iter().flatten().map(|c| c.trakt_id).collect();
        match found.as_ref().map(|f| (f.first(), ids.len())) {
            None => {}
            Some((Some(c), 1)) => {
                if matches!(verdict, DateVerdict::Uncertain { .. } | DateVerdict::MovieYear { .. } | DateVerdict::NotFound) && want.is_none_or(|k| k == c.kind) {
                    let sdate = subject.date.as_deref().and_then(parse_date);
                    checked = match check(trakt, c, sdate, subject.eps, want == Some(Kind::Show)) {
                        Ok(x) => x,
                        Err(e) if crate::http::is_temporary(&e) => {
                            log.failed.push(format!("核對對照表候選 {} {}：{e}", c.kind.as_str(), c.trakt_id));
                            None
                        }
                        Err(e) => return Err(e),
                    };
                }
                table = TableInput::Hint(mapping::TableHint { kind: c.kind, id: c.trakt_id, season: h.season, source: h.source.to_string() });
            }
            Some((None, _)) => table = TableInput::Unresolved(format!("{} 對照表的候選（TMDB {} {}）在 Trakt 找不到對應條目", h.source, h.kind.as_str(), h.tmdb_id)),
            Some((Some(_), n)) => table = TableInput::Unresolved(format!("{} 對照表的候選（TMDB {}）在 Trakt 對到 {n} 個條目", h.source, h.tmdb_id)),
        }
    }
    let mut r = resolve_table(&subject.platform, &verdict, &table, checked.as_ref());
    // something Trakt did not answer this time: never automatic (L1)
    if log.incomplete() && r.status == MapStatus::Auto {
        r.status = MapStatus::Uncertain;
        r.reasons.push(log.incomplete_reason());
    }
    let candidates: Vec<serde_json::Value> =
        log.checked.iter().map(|(c, why)| json!({"kind": c.kind, "trakt_id": c.trakt_id, "slug": c.slug, "title": c.title, "year": c.year, "why": why})).collect();
    let table_json = match &table {
        TableInput::Hint(t) => json!(t),
        _ => serde_json::Value::Null,
    };
    let p = r.placement.clone();
    let row = MappingRow {
        status: r.status,
        kind: p.as_ref().map(|p| p.kind),
        trakt_id: p.as_ref().map(|p| p.id),
        trakt_slug: p.as_ref().map(|p| p.slug.clone()).unwrap_or_default(),
        trakt_title: p.as_ref().map(|p| p.title.clone()).unwrap_or_default(),
        season: p.as_ref().and_then(|p| p.season).unwrap_or(1),
        episode_start: p.as_ref().and_then(|p| p.episode_start).unwrap_or(1),
        trakt_season_eps: None,
        trakt_aired: None,
        airing: false,
        source: r.source.clone(),
        reasons: r.reasons.clone(),
        candidates: json!({"queries": log.queries, "checked": candidates, "table": table_json, "table_raw": raw_hint, "failed": log.failed}),
        updated_at: String::new(),
        version: 0,
        air_status: String::new(),
    };
    if !db.immediate(|| {
        if store::work(db, work_id)?.uid != w.uid {
            anyhow::bail!("搜尋對照時作品被換掉了，請重新搜尋");
        }
        store::save_mapping_checked(db, work_id, &row, Some(expected))
    })? {
        // the owner decided something while Trakt was searched: theirs wins
        return store::mapping(db, work_id)?.context("對照被刪掉了");
    }
    Ok(refresh_season(db, trakt, work_id)?.unwrap_or(row))
}

/// The reason a mapping made by hand carries (rows of older versions have two
/// words more in front).
const CONFIRMED: &str = "手動確認";

/// The owner picked a mapping by hand → `manual` (can write).
pub fn set_manual_mapping(db: &Db, trakt: &Trakt, work_id: i64, kind: Kind, trakt_id: u64, title: &str, season: u32, episode_start: u32) -> Result<MappingRow> {
    if kind == Kind::Show {
        let offset = store::work(db, work_id)?.eps.unwrap_or(1).saturating_sub(1);
        episode_start.max(1).checked_add(offset).context("起始集數太大，請重新輸入")?;
    }
    let old = store::mapping(db, work_id)?;
    let mut reasons = vec![CONFIRMED.to_string()];
    if let Some(o) = &old {
        reasons.extend(o.reasons.iter().filter(|r| !r.ends_with(CONFIRMED)).cloned());
    }
    let row = MappingRow {
        status: MapStatus::Manual,
        kind: Some(kind),
        trakt_id: Some(trakt_id),
        trakt_slug: old.as_ref().filter(|o| o.trakt_id == Some(trakt_id)).map(|o| o.trakt_slug.clone()).unwrap_or_default(),
        trakt_title: title.to_string(),
        season: if kind == Kind::Movie { 1 } else { season },
        episode_start: if kind == Kind::Movie { 1 } else { episode_start.max(1) },
        trakt_season_eps: None,
        trakt_aired: None,
        airing: false,
        source: "manual".into(),
        reasons,
        candidates: old.map(|o| o.candidates).unwrap_or(json!({})),
        updated_at: String::new(),
        version: 0,
        air_status: String::new(),
    };
    store::save_mapping(db, work_id, &row)?;
    Ok(refresh_season(db, trakt, work_id)?.unwrap_or(row))
}

/// The owner accepts the `uncertain` mapping they were shown (`version`).
pub fn confirm_mapping(db: &Db, work_id: i64, version: i64) -> Result<MappingRow> {
    store::set_mapping_status(db, work_id, MapStatus::Manual, Some(version))
}

/// "不同步這部": for the work, whatever its mapping is now.
pub fn skip_mapping(db: &Db, work_id: i64) -> Result<MappingRow> {
    store::set_mapping_status(db, work_id, MapStatus::Skip, None)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Prepared {
    Plan { plan: StoredPlan },
    NothingToWrite { notes: Vec<String> },
    NoPlan { reason: String },
}

/// One computation of "what this work still needs on Trakt", shared by the
/// preview and by the write session's re-check right before sending.
#[derive(Debug, Clone)]
pub struct Computed {
    pub target: Target,
    pub plan: Plan,
    pub mapping_version: i64,
    pub mapping: Mapping,
    pub account: String,
}

/// The planner with this app's show-rating option and the account's
/// reconcile holds; a read-back that shows a held item ends its hold first.
/// `before`: what the read `t` can speak for, taken right before it (5H4).
pub fn plan_for(db: &Db, account: &str, work_id: i64, m: &Mapping, t: &TraktState, before: &store::BeforeRead) -> Result<Plan> {
    store::resolve_holds(db, account, m, t, before)?;
    let held: BTreeSet<String> = store::holds_of(db, account, m.kind, m.trakt_id)?.into_iter().map(|h| h.item).collect();
    let owed = m.kind == Kind::Show && store::show_rating_owed(db, account, m.trakt_id)?;
    let o = Options { write_show_rating: store::show_rating_write(db)?, origin: store::show_origin(db, account, m.trakt_id)?, show_rating_owed: owed };
    let mut p = plan(m, t, None, &store::events(db, work_id)?, &o);
    let rating_op = p.ops.iter().any(|op| op.atoms().iter().any(|a| matches!(a.hold_key(), Some(k) if k.starts_with("rating:"))));
    let rating_held = held.iter().any(|k| k.starts_with("rating:"));
    if owed && !rating_op && !rating_held && crate::model::r5_settled(t, m.season, o.origin) {
        // the show rating on Trakt already is what R5 wants (or there is
        // nothing R5 could do), as this read shows it, this plan changes no
        // rating and no rating of the show is on hold — a held one can still
        // change what R5 wants, and may end without a read-back that would
        // owe it again (the owner's release) — as far as this read can speak
        // for the debt (5H4, 6)
        store::end_show_rating_debt(db, account, m.trakt_id, before)?;
    }
    hold_back(&mut p, &held);
    Ok(p)
}

fn compute_ops(db: &Db, trakt: &Trakt, work_id: i64) -> Result<std::result::Result<Computed, String>> {
    let w = store::work(db, work_id)?;
    let Some(row) = store::mapping(db, work_id)? else { return Ok(Err("還沒有作品對照".into())) };
    if !row.status.can_write() {
        return Ok(Err(format!("對照狀態是 {}，要先在作品頁確認對照才會產生差異", row.status.as_str())));
    }
    // Session pins the token. Keep that pin local to this batch of reads.
    let reader = Trakt::new(trakt.http.clone(), trakt.secrets.clone(), &trakt.client_id, &trakt.redirect_uri).with_pacer(trakt.pacer().clone());
    if !reader.logged_in() {
        return Ok(Err("還沒登入 Trakt：登入後才能讀回 Trakt 現況、產生差異".into()));
    }
    if store::account_id(db)?.is_none() {
        return Ok(Err("不知道登入的是哪個 Trakt 帳號：請到設定頁登出再登入一次（差異要綁定帳號）".into()));
    }
    let Some(session) = crate::stats::Session::open(db, &reader)? else {
        return Ok(Err("Trakt 登入已變更，請重新讀取".into()));
    };
    let row = refresh_season(db, &reader, work_id)?.unwrap_or(row);
    if !row.status.can_write() {
        return Ok(Err(format!(
            "自動對照有疑問，要先在作品頁確認對照：{}",
            row.reasons.iter().filter(|r| r.starts_with("自動對照改成待確認")).cloned().collect::<Vec<_>>().join("；")
        )));
    }
    let Some(m) = store::model_mapping(&w, &row) else { return Ok(Err("對照缺 Trakt 條目".into())) };
    // what this read-back can speak for: the state right before it is taken (5H4)
    let before = store::before_read(db, &session.account, m.kind, m.trakt_id)?;
    let t = reader.trakt_state(&m)?;
    let p = session.write(db, || plan_for(db, &session.account, work_id, &m, &t, &before))?;
    let title = if row.trakt_title.is_empty() { format!("trakt {}", m.trakt_id) } else { row.trakt_title.clone() };
    Ok(Ok(Computed { target: Target { kind: m.kind, trakt_id: m.trakt_id, title }, plan: p, mapping_version: row.version, mapping: m, account: session.account }))
}

/// Read Trakt, plan, and save a pending plan for review. Sends nothing.
pub fn prepare_plan(db: &Db, trakt: &Trakt, work_id: i64) -> Result<Prepared> {
    crate::gate::ensure_idle(db)?;
    match compute_ops(db, trakt, work_id)? {
        Err(reason) => Ok(Prepared::NoPlan { reason }),
        Ok(c) if c.plan.ops.is_empty() => Ok(Prepared::NothingToWrite { notes: c.plan.notes.into_iter().chain(c.plan.manual).collect() }),
        Ok(c) => {
            let id = store::insert_plan(db, work_id, &c.target, &c.plan, c.mapping_version, &c.account)?;
            Ok(Prepared::Plan { plan: store::get_plan(db, id)? })
        }
    }
}

/// For the write session: the same computation right before sending.
pub fn fresh_for(db: &Db, trakt: &Trakt, plan: &StoredPlan) -> Result<Computed> {
    match compute_ops(db, trakt, plan.work_id)? {
        Err(reason) => anyhow::bail!(reason),
        Ok(c) => Ok(c),
    }
}

/// A finished episode (state machine input), e.g. from "標記看過" tests.
pub fn record_progress(db: &Db, work_id: i64, ep: u32, percent: f64) -> Result<bool> {
    store::add_event(db, work_id, ep, EpisodeEvent::Progress(percent as f32), None)?;
    store::update_shelf_after_progress(db, work_id)?;
    Ok(percent >= crate::model::WATCHED_THRESHOLD as f64)
}

const BGM_REFRESH_HOURS: i64 = 24;

/// Bangumi data saved while a show was new (no episode count yet) goes stale:
/// refresh it at most once a day while the count is unknown or the mapping
/// is not known to be finished, so a finished show stops being planned as
/// new (review M5). Local events and the mapping are kept. Returns whether it
/// refreshed.
pub fn refresh_work_info(db: &Db, http: &dyn crate::http::Http, work_id: i64) -> Result<bool> {
    let w = store::work(db, work_id)?;
    let Some(bgm) = w.bgm_id else { return Ok(false) };
    let open = store::mapping(db, work_id)?.is_some_and(|m| m.kind == Some(Kind::Show) && m.air_status != "finished");
    if w.eps.is_some() && !open {
        return Ok(false);
    }
    let key = format!("bgm_subject_refreshed:{bgm}");
    if let Some((_, at)) = db.cache_get(&key)? {
        if DateTime::parse_from_rfc3339(&at).is_ok_and(|t| Utc::now().signed_duration_since(t).num_hours() < BGM_REFRESH_HOURS) {
            return Ok(false);
        }
    }
    let fresh = crate::bangumi::subject(http, bgm as u64)?;
    store::upsert_work(db, &fresh)?;
    db.cache_put(&key, "1")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Recorder};
    use crate::mapping::Episode;
    use crate::secrets::{MemoryStore, SecretStore};
    use chrono::TimeZone;
    use std::sync::Arc;

    fn season(n: u32, eps: &[(u32, Option<&str>)]) -> Season {
        Season { number: n, episodes: eps.iter().map(|(e, a)| Episode { number: *e, first_aired: a.map(String::from) }).collect() }
    }

    #[test]
    fn manual_episode_range_cannot_wrap_or_overwrite_a_mapping() -> Result<()> {
        let db = Db::open_in_memory()?;
        let work = store::upsert_work(&db, &store::NewWork { eps: Some(12), ..Default::default() })?;
        let http = Arc::new(Recorder::new(|_| panic!("invalid mapping should not fetch a season")));
        let trakt = Trakt::new(http, Arc::new(MemoryStore::default()), "cid", "");
        let original = set_manual_mapping(&db, &trakt, work, Kind::Movie, 1, "movie", 1, 1)?;
        assert!(set_manual_mapping(&db, &trakt, work, Kind::Show, 2, "show", 1, u32::MAX).is_err());
        assert_eq!(store::mapping_version(&db, work)?, Some(original.version));
        let f = season_facts(&[season(1, &[(12, None)])], Some("ended"), 1, u32::MAX, Some(12), Utc::now());
        assert_eq!(f.status, AirStatus::Unknown);
        assert!(!doubts(&f, 1, u32::MAX, Some(12)).is_empty());
        Ok(())
    }

    #[test]
    fn automatic_match_cannot_land_on_a_reused_work_id() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("library");
        let db = Db::open(&path)?;
        let id = store::upsert_work(&db, &store::NewWork { name: "Original".into(), ..Default::default() })?;
        let http = Arc::new(Recorder::new(move |_| {
            let other = Db::open(&path).unwrap();
            store::delete_work(&other, id).unwrap();
            let replacement = store::upsert_work(&other, &store::NewWork { name: "Replacement".into(), ..Default::default() }).unwrap();
            assert_eq!(replacement, id);
            json_response(200, json!([]))
        }));
        let trakt = Trakt::new(http, Arc::new(MemoryStore::default()), "cid", "").unpaced();
        assert!(compute_mapping(&db, &trakt, &Tables::default(), id, false).is_err());
        assert_eq!(store::work(&db, id)?.name, "Replacement");
        assert!(store::mapping(&db, id)?.is_none());
        Ok(())
    }

    #[test]
    fn login_change_during_read_leaves_the_hold_unresolved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("library");
        let db = Db::open(&path)?;
        let id = store::upsert_work(&db, &store::NewWork::default())?;
        store::set_account(&db, Some(("a", "Alice")))?;
        let secrets = Arc::new(MemoryStore::default());
        let token = json!({"access_token":"AT", "refresh_token":"RT", "created_at":Utc::now().timestamp(), "expires_in":7776000});
        secrets.set(crate::trakt::TOKEN_KEY, &token.to_string())?;
        let http = Arc::new(Recorder::new(move |r| {
            if r.url.contains("/history/movies/") {
                store::set_account(&Db::open(&path).unwrap(), Some(("b", "Bob"))).unwrap();
                return json_response(200, json!([{}]));
            }
            json_response(200, json!([]))
        }));
        let trakt = Trakt::new(http, secrets, "cid", "").unpaced();
        let mapping = set_manual_mapping(&db, &trakt, id, Kind::Movie, 1, "movie", 1, 1)?;
        let target = Target { kind: Kind::Movie, trakt_id: 1, title: "movie".into() };
        let plan = store::insert_plan(&db, id, &target, &Plan::default(), mapping.version, "a")?;
        let atom = crate::model::Atom::MovieHistory { watched_at: None };
        store::add_hold(&db, "a", &target, &atom, "unknown", plan, id, "request")?;
        let err = prepare_plan(&db, &trakt, id).unwrap_err();
        assert!(err.is::<crate::stats::SessionChanged>(), "{err:#}");
        assert_eq!(store::holds_of(&db, "a", Kind::Movie, 1)?.len(), 1);
        assert!(trakt.pinned_token().is_none());
        Ok(())
    }

    #[test]
    fn finished_show_lists_every_episode() {
        let s = season(1, &[(1, Some("2020-01-01T00:00:00Z")), (2, Some("2020-01-08T00:00:00Z")), (3, Some("2020-01-15T00:00:00Z"))]);
        let f = season_facts(&[s], None, 1, 1, Some(3), Utc::now());
        assert_eq!(f.status, AirStatus::Finished);
        assert_eq!(f.trakt_season_eps, Some(3));
        assert_eq!(f.trakt_aired, Some(BTreeSet::from([1, 2, 3])));
    }

    #[test]
    fn ended_show_with_undated_last_episode_is_finished() {
        let s = season(1, &[(1, Some("2020-01-01T00:00:00Z")), (2, Some("2020-01-08T00:00:00Z")), (3, None)]);
        let f = season_facts(&[s.clone()], Some("ended"), 1, 1, Some(3), Utc::now());
        assert_eq!(f.status, AirStatus::Finished);
        assert_eq!(f.trakt_aired, Some(BTreeSet::from([1, 2, 3])));
        // same list, no closing evidence: unknown, only dated episodes count
        let f = season_facts(&[s], Some("returning series"), 1, 1, Some(3), Utc::now());
        assert_eq!(f.status, AirStatus::Unknown);
        assert_eq!(f.trakt_aired, Some(BTreeSet::from([1, 2])));
    }

    #[test]
    fn airing_show_only_counts_aired_episodes() {
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 0, 0, 0).unwrap();
        let s = season(1, &[(1, Some("2026-10-05T15:00:00Z")), (2, Some("2026-10-12T15:00:00Z")), (3, Some("2026-12-20T15:00:00Z"))]);
        let f = season_facts(&[s.clone()], None, 1, 1, Some(12), now);
        assert_eq!(f.status, AirStatus::Airing);
        assert_eq!(f.trakt_aired, Some(BTreeSet::from([1, 2])));
        // Trakt lists only aired episodes so far, the latest one this month: airing
        let s2 = season(1, &[(1, Some("2026-11-09T15:00:00Z")), (2, Some("2026-11-16T15:00:00Z"))]);
        assert_eq!(season_facts(&[s2.clone()], None, 1, 1, Some(12), now).status, AirStatus::Airing);
        // unknown Bangumi count
        assert_eq!(season_facts(&[s], None, 1, 1, None, now).status, AirStatus::Airing);
        // ...but nothing aired lately and nothing to come: no evidence of airing (2H9)
        assert_eq!(season_facts(&[s2], None, 1, 1, Some(12), now + Duration::days(90)).status, AirStatus::Unknown);
    }

    #[test]
    fn old_show_with_fewer_trakt_episodes_needs_a_closed_season() {
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 0, 0, 0).unwrap();
        let s1 = season(1, &[(1, Some("2019-01-01T00:00:00Z")), (2, Some("2019-01-08T00:00:00Z"))]);
        // Bangumi 3, Trakt 2, show ended: finished → exception 2 / ADR row 4 decide
        let f = season_facts(&[s1.clone()], Some("ended"), 1, 1, Some(3), now);
        assert_eq!(f.status, AirStatus::Finished, "a real count mismatch goes to exception 2 / ADR row 4");
        // a later season that already aired also closes S1
        let s2 = season(2, &[(1, Some("2020-01-01T00:00:00Z"))]);
        assert_eq!(season_facts(&[s1.clone(), s2], None, 1, 1, Some(3), now).status, AirStatus::Finished);
        // nothing says it is over: unknown, ratings wait
        let f = season_facts(&[s1], None, 1, 1, Some(3), now);
        assert_eq!(f.status, AirStatus::Unknown);
        assert_eq!(doubts(&f, 1, 1, Some(3)).len(), 1, "unknown status alone: 3 vs 2 fits exception 2");
    }

    /// 2H9: Bangumi 26 episodes, Trakt S1 lists 12 that aired years ago, the
    /// show is not marked ended: unknown status and a count that does not fit.
    #[test]
    fn an_old_show_with_far_fewer_trakt_episodes_is_doubtful() {
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 0, 0, 0).unwrap();
        let eps: Vec<(u32, Option<String>)> = (1..=12).map(|e| (e, Some(format!("2019-01-{:02}T10:00:00Z", e * 2)))).collect();
        let s1 = Season { number: 1, episodes: eps.into_iter().map(|(e, a)| Episode { number: e, first_aired: a }).collect() };
        let f = season_facts(&[s1], None, 1, 1, Some(26), now);
        assert_eq!(f.status, AirStatus::Unknown, "not airing: nothing aired lately, nothing to come");
        let d = doubts(&f, 1, 1, Some(26));
        assert_eq!(d.len(), 2, "{d:?}");
        assert!(d[1].contains("集數對不上"));
    }

    #[test]
    fn stale_bangumi_info_is_refreshed_once_a_day() {
        let db = Db::open_in_memory().unwrap();
        let id = store::upsert_work(&db, &store::NewWork { bgm_id: Some(77), name: "新番".into(), ..Default::default() }).unwrap();
        let http = Recorder::new(|_| {
            json_response(200, json!({"id": 77, "name": "新番", "name_cn": "", "date": "2026-10-05", "platform": "TV", "eps": 12, "total_episodes": 12, "images": {}}))
        });
        assert!(refresh_work_info(&db, &http, id).unwrap());
        assert_eq!(store::work(&db, id).unwrap().eps, Some(12));
        let n = http.requests().len();
        assert!(!refresh_work_info(&db, &http, id).unwrap(), "count known now and not airing");
        assert_eq!(http.requests().len(), n);
    }
}
