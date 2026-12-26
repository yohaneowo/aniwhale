//! Work mapping: Bangumi subject → Trakt movie, or Trakt show + season + first
//! episode.
//!
//! The date matcher is a port of bangumi2trakt `bgm2trakt/matcher.py` (MIT, same
//! author): search Trakt by title, then use the subject's air date to find the
//! episode that premiered that day (±3 days), or a season that premiered within
//! 45 days with the same episode count. Constants are unchanged.
//!
//! [`resolve`] is the pipeline the owner approved: the date matcher decides; a
//! table (Fribb / bangumi-data) only supplies a candidate; whenever the two
//! disagree, or the date result sits on a known weak spot (prototype report §5),
//! the mapping waits for a person (`uncertain`) and cannot write (R7).
//! Owner decision 2026-11-27: any doubt goes to a person — more than one date
//! candidate (across works or within one), a table candidate that cannot be
//! verified, a movie matched by its year only. The table never picks between
//! date candidates (review 2H7).

use crate::model::{Kind, MapStatus};
use anyhow::Result;
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

pub const EP_TOLERANCE_DAYS: i64 = 3;
pub const SEASON_TOLERANCE_DAYS: i64 = 45;
pub const ROLLOVER_GAP_DAYS: i64 = 180;
pub const MAX_CANDIDATES: usize = 12;
pub const MOVIE_PLATFORMS: &[&str] = &["剧场版", "电影", "劇場版", "電影", "Movie", "movie"];
pub const EITHER_PLATFORMS: &[&str] = &["OVA", "OAD", "WEB"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Subject {
    pub name: String,
    #[serde(default)]
    pub name_cn: String,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub eps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub kind: Kind,
    pub trakt_id: u64,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub year: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Episode {
    pub number: u32,
    #[serde(default)]
    pub first_aired: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Season {
    pub number: u32,
    #[serde(default)]
    pub episodes: Vec<Episode>,
}

/// Where the catalog data comes from (Trakt in the app, recorded JSON in tests).
pub trait Catalog {
    fn search(&self, query: &str) -> Result<Vec<Candidate>>;
    fn seasons(&self, show_id: u64) -> Result<Vec<Season>>;
}

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    s.get(..10).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
}

fn jst() -> FixedOffset {
    FixedOffset::east_opt(9 * 3600).unwrap()
}

/// Trakt timestamps are UTC; anime air dates on Bangumi are Japan local time.
pub fn aired_date(iso: &str) -> Option<NaiveDate> {
    DateTime::parse_from_rfc3339(iso).ok().map(|d| d.with_timezone(&jst()).date_naive())
}

pub fn aired_before(iso: &str, now: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(iso).map(|d| d.with_timezone(&Utc) <= now).unwrap_or(false)
}

fn season_suffixes() -> &'static [Regex] {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        [
            r"\s*第\s*[0-9０-９一二三四五六七八九十]+\s*(?:期|季|部|章|クール|シーズン).*$",
            r"\s*(?:season|Season|SEASON)\s*\d+.*$",
            r"\s*\d+(?:st|nd|rd|th)\s*(?:season|Season|SEASON).*$",
            r"\s*(?:Part|PART|part)\.?\s*\d+.*$",
            r"\s*[(（][^()（）]*[)）]\s*$",
            r"\s+(?:II|III|IV|V|Ⅱ|Ⅲ|Ⅳ|Ⅴ|\d)$",
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    })
}

fn head_split() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[\s:：～~\-－!！]").unwrap())
}

/// Title queries in bangumi2trakt's order: names, names without season
/// suffixes, and the first word ("鬼滅の刃 遊郭編" → "鬼滅の刃").
pub fn search_queries(s: &Subject) -> Vec<String> {
    let titles: Vec<&str> = [s.name.as_str(), s.name_cn.as_str()].into_iter().filter(|t| !t.is_empty()).collect();
    let mut out: Vec<String> = vec![];
    for t in &titles {
        if !out.iter().any(|o| o == t) {
            out.push(t.to_string());
        }
    }
    for t in &titles {
        let mut base = t.to_string();
        for re in season_suffixes() {
            let stripped = re.replace(&base, "").trim().to_string();
            if !stripped.is_empty() {
                base = stripped;
            }
        }
        if !out.contains(&base) {
            out.push(base);
        }
        let head = head_split().split(t.trim()).next().unwrap_or("").to_string();
        if head.chars().count() >= 2 && !out.contains(&head) {
            out.push(head);
        }
    }
    out
}

/// Expected Trakt type for a Bangumi platform; None = either (OVA/OAD/WEB).
pub fn wanted_kind(platform: &str) -> Option<Kind> {
    if MOVIE_PLATFORMS.contains(&platform) {
        Some(Kind::Movie)
    } else if EITHER_PLATFORMS.contains(&platform) {
        None
    } else {
        Some(Kind::Show)
    }
}

/// The episode that aired closest to `target` (within 3 days). Ties prefer
/// regular seasons, then lower season / episode numbers.
pub fn locate_episode(seasons: &[Season], target: NaiveDate) -> Option<(u32, u32)> {
    let mut best: Option<(i64, bool, u32, u32)> = None;
    for s in seasons {
        for ep in &s.episodes {
            let Some(d) = ep.first_aired.as_deref().and_then(aired_date) else { continue };
            let key = ((d - target).num_days().abs(), s.number == 0, s.number, ep.number);
            if best.is_none_or(|b| key < b) {
                best = Some(key);
            }
        }
    }
    best.filter(|b| b.0 <= EP_TOLERANCE_DAYS).map(|b| (b.2, b.3))
}

pub fn season_span(s: &Season) -> Option<(NaiveDate, NaiveDate)> {
    let dates: Vec<NaiveDate> = s.episodes.iter().filter_map(|e| e.first_aired.as_deref().and_then(aired_date)).collect();
    Some((*dates.iter().min()?, *dates.iter().max()?))
}

/// A regular season that premiered within 45 days of `target` with `eps` (±
/// slack) episodes. Returns (season, days off).
pub fn locate_season(seasons: &[Season], target: NaiveDate, eps: Option<u32>, slack: u32) -> Option<(u32, i64)> {
    let mut best: Option<(u32, i64)> = None;
    for (n, delta) in seasons_fitting(seasons, target, eps, slack) {
        if best.is_none_or(|b| delta < b.1) {
            best = Some((n, delta));
        }
    }
    best
}

/// Every regular season that premiered within 45 days of `target` with
/// `eps` (± slack) episodes: (season, days off).
fn seasons_fitting(seasons: &[Season], target: NaiveDate, eps: Option<u32>, slack: u32) -> Vec<(u32, i64)> {
    let Some(eps) = eps.filter(|e| *e > 0).map(|e| e as i64) else { return vec![] };
    let mut out = vec![];
    for s in seasons {
        let Some(span) = season_span(s) else { continue };
        if s.number == 0 || (s.episodes.len() as i64 - eps).abs() > slack as i64 {
            continue;
        }
        let delta = (span.0 - target).num_days().abs();
        if delta <= SEASON_TOLERANCE_DAYS {
            out.push((s.number, delta));
        }
    }
    out
}

/// `count` consecutive episodes starting at (season, start); rolls over into the
/// next regular season only for a large overflow and a short gap (bangumi2trakt).
pub fn episode_range(seasons: &[Season], season: u32, start: u32, count: Option<usize>) -> Vec<(u32, u32)> {
    let mut ordered: Vec<&Season> = seasons.iter().filter(|s| (season == 0) == (s.number == 0)).collect();
    ordered.sort_by_key(|s| s.number);
    let mut flat = vec![];
    for s in &ordered {
        let mut eps: Vec<u32> = s.episodes.iter().map(|e| e.number).collect();
        eps.sort_unstable();
        flat.extend(eps.into_iter().map(|e| (s.number, e)));
    }
    let Some(i) = flat.iter().position(|x| *x == (season, start)) else { return vec![] };
    let rest: Vec<(u32, u32)> = flat[i..].iter().copied().filter(|x| x.0 == season).collect();
    match count {
        None => rest,
        Some(c) if c as i64 - rest.len() as i64 <= 2 => rest.into_iter().take(c).collect(),
        Some(c) => {
            let out: Vec<(u32, u32)> = flat[i..].iter().copied().take(c).collect();
            for n in 1..out.len() {
                let (a, b) = (out[n - 1], out[n]);
                if a.0 != b.0 {
                    let prev = ordered.iter().find(|s| s.number == a.0).and_then(|s| season_span(s));
                    let next = ordered.iter().find(|s| s.number == b.0).and_then(|s| season_span(s));
                    match (prev, next) {
                        (Some(p), Some(nx)) if (nx.0 - p.1).num_days() <= ROLLOVER_GAP_DAYS => {}
                        _ => return out[..n].to_vec(),
                    }
                }
            }
            out
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub kind: Kind,
    /// Trakt id in the app; the 276 replay test also uses TMDB ids here
    pub id: u64,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub season: Option<u32>,
    #[serde(default)]
    pub episode_start: Option<u32>,
}

impl Placement {
    fn from_candidate(c: &Candidate) -> Self {
        let title = match c.year {
            Some(y) => format!("{} ({y})", c.title),
            None => c.title.clone(),
        };
        let (season, episode_start) = if c.kind == Kind::Show { (Some(1), Some(1)) } else { (None, None) };
        Placement { kind: c.kind, id: c.trakt_id, slug: c.slug.clone(), title, season, episode_start }
    }
}

/// How sure one candidate's date check is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sure {
    Yes,
    No,
    /// more than one season of this work fits the date: a question for the
    /// owner, whatever the other candidates say (review 3H4)
    Several,
}

/// bangumi2trakt `_check`: Ok(None) = implausible candidate. The bool is
/// "confident"; a work with several fitting seasons is not.
pub fn check<C: Catalog + ?Sized>(catalog: &C, c: &Candidate, sdate: Option<NaiveDate>, eps: Option<u32>, tv: bool) -> Result<Option<(Placement, bool, String)>> {
    Ok(check_one(catalog, c, sdate, eps, tv)?.map(|(p, sure, why)| (p, sure == Sure::Yes, why)))
}

fn check_one<C: Catalog + ?Sized>(catalog: &C, c: &Candidate, sdate: Option<NaiveDate>, eps: Option<u32>, tv: bool) -> Result<Option<(Placement, Sure, String)>> {
    let mut p = Placement::from_candidate(c);
    if c.kind == Kind::Movie {
        let (Some(d), Some(y)) = (sdate, c.year) else {
            return Ok(Some((p, Sure::No, "缺少年份，無法核對".into())));
        };
        use chrono::Datelike;
        let sy = d.year();
        return Ok(if y == sy {
            Some((p, Sure::Yes, "上映年份一致".into()))
        } else if (y - sy).abs() <= 1 {
            Some((p, Sure::No, format!("上映年份差一年（{y} vs {sy}）")))
        } else {
            None
        });
    }
    if let (Some(d), Some(y)) = (sdate, c.year) {
        use chrono::Datelike;
        if y > d.year() {
            return Ok(None);
        }
    }
    let Some(d) = sdate else {
        return Ok(Some((p, Sure::No, "Bangumi 條目沒有放送日期，無法核對".into())));
    };
    let seasons = catalog.seasons(c.trakt_id)?;
    let hit = locate_episode(&seasons, d);
    // two regular seasons of one show both premiere around the date: which
    // one is not a question the date can answer (2H7)
    let near: std::collections::BTreeSet<u32> = seasons
        .iter()
        .filter(|s| s.number != 0)
        .filter(|s| s.episodes.iter().any(|e| e.first_aired.as_deref().and_then(aired_date).is_some_and(|a| (a - d).num_days().abs() <= EP_TOLERANCE_DAYS)))
        .map(|s| s.number)
        .collect();
    if near.len() > 1 {
        if let Some((s, e)) = hit {
            p.season = Some(s);
            p.episode_start = Some(e);
        }
        let list: Vec<String> = near.iter().map(|n| format!("S{n}")).collect();
        return Ok(Some((p, Sure::Several, format!("{} 都有在 {d} ±{EP_TOLERANCE_DAYS} 天內播出的集，同一部作品裡有不只一季符合，要你選", list.join("、")))));
    }
    // the 45-day fallbacks keep every season that fits, too (3H4)
    let several = |mut placement: Placement, fits: &[(u32, i64)]| {
        placement.season = fits.iter().min_by_key(|(_, off)| *off).map(|(n, _)| *n);
        let list: Vec<String> = fits.iter().map(|(n, off)| format!("S{n}（相差 {off} 天）")).collect();
        let reason = format!("{} 都在 {d} 前後 {SEASON_TOLERANCE_DAYS} 天內開播且集數相近，同一部作品裡有不只一季符合，要你選", list.join("、"));
        (placement, Sure::Several, reason)
    };
    if let (Some((0, e)), true) = (hit, tv) {
        let fits = seasons_fitting(&seasons, d, eps, 1);
        if fits.len() > 1 {
            return Ok(Some(several(p, &fits)));
        }
        if let Some((s, off)) = locate_season(&seasons, d, eps, 1) {
            p.season = Some(s);
            return Ok(Some((p, Sure::Yes, format!("S0E{e} 播出日期相符，但 S{s} 相差 {off} 天開播且集數相近，按正片季處理"))));
        }
    }
    if let Some((s, e)) = hit {
        p.season = Some(s);
        p.episode_start = Some(e);
        return Ok(Some((p, Sure::Yes, format!("S{s}E{e} 的播出日期與 {d} 相符"))));
    }
    let fits = seasons_fitting(&seasons, d, eps, 0);
    if fits.len() > 1 {
        return Ok(Some(several(p, &fits)));
    }
    if let Some((s, off)) = locate_season(&seasons, d, eps, 0) {
        p.season = Some(s);
        return Ok(Some((p, Sure::Yes, format!("S{s} 首播與 {d} 相差 {off} 天，但集數一致（{}）", eps.unwrap_or(0)))));
    }
    Ok(Some((p, Sure::No, format!("沒有在 {d} ±{EP_TOLERANCE_DAYS} 天內播出的集"))))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum DateVerdict {
    Auto {
        placement: Placement,
        reason: String,
    },
    Uncertain {
        placement: Placement,
        reason: String,
    },
    /// more than one work or season passes the date check: only a person
    /// picks, a table cannot (2H7)
    Ambiguous {
        placement: Placement,
        reason: String,
    },
    /// the search found exactly one movie of the release year: that is
    /// evidence, but only a year — a table may confirm this movie, never
    /// replace it with another one (review 3H5)
    MovieYear {
        placement: Placement,
        reason: String,
    },
    NotFound,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MatchLog {
    pub queries: Vec<String>,
    pub checked: Vec<(Candidate, String)>,
    /// searches or candidate checks Trakt could not answer this time (a 5xx,
    /// or 429 after every retry): skipped, so the candidate list may be
    /// incomplete (phase 1 read test L1)
    #[serde(default)]
    pub failed: Vec<String>,
}

impl MatchLog {
    /// Some search or check was skipped: the result must not be automatic.
    pub fn incomplete(&self) -> bool {
        !self.failed.is_empty()
    }

    /// The reason shown when an incomplete search keeps a match with a person.
    pub fn incomplete_reason(&self) -> String {
        format!("Trakt 這次有 {} 個查詢沒有回應（{}），候選可能不全，要你確認", self.failed.len(), self.failed.join("；"))
    }
}

/// bangumi2trakt `Matcher.match`, over a deduplicated candidate list.
///
/// A query Trakt cannot answer right now (5xx, or 429 after every retry) is
/// skipped and the next one is tried; it is noted in `log.failed`. Only when
/// every query fails is that an error. A candidate whose seasons cannot be
/// read is skipped the same way. Callers must not take an incomplete search
/// as an automatic match ([`MatchLog::incomplete`]).
pub fn date_match<C: Catalog + ?Sized>(catalog: &C, s: &Subject, log: &mut MatchLog) -> Result<DateVerdict> {
    let sdate = s.date.as_deref().and_then(parse_date);
    let want = wanted_kind(&s.platform);
    let mut seen = std::collections::HashSet::new();
    let mut candidates = vec![];
    let mut answered = 0;
    let mut last_err = None;
    for q in search_queries(s) {
        log.queries.push(q.clone());
        let found = match catalog.search(&q) {
            Ok(f) => f,
            Err(e) if crate::http::is_temporary(&e) => {
                log.failed.push(format!("搜尋「{q}」：{e}"));
                last_err = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        answered += 1;
        for c in found {
            if seen.insert((c.kind, c.trakt_id)) {
                candidates.push(c);
            }
        }
        if candidates.len() >= MAX_CANDIDATES {
            break;
        }
    }
    if answered == 0 {
        if let Some(e) = last_err {
            return Err(e.context("Trakt 搜尋每個查詢都沒有回應，等一下再試"));
        }
    }
    // Every candidate is checked (bangumi2trakt stopped at the first confident
    // one). Two different works or seasons passing the date check is not a
    // match, it is a question for the owner (review H6).
    let mut fallback: Option<(Placement, String)> = None;
    let mut confident_hits: Vec<(Placement, String)> = vec![];
    // a candidate with several fitting seasons keeps the whole match with a
    // person, even when another candidate alone is confident (3H4)
    let mut several = false;
    for c in candidates.iter().take(MAX_CANDIDATES) {
        let checked = match check_one(catalog, c, sdate, s.eps, want == Some(Kind::Show)) {
            Ok(x) => x,
            Err(e) if crate::http::is_temporary(&e) => {
                log.failed.push(format!("讀 {} {} 的季資料：{e}", c.kind.as_str(), c.trakt_id));
                log.checked.push((c.clone(), "Trakt 沒有回應，這次沒有核對".into()));
                continue;
            }
            Err(e) => return Err(e),
        };
        let Some((p, sure, reason)) = checked else {
            log.checked.push((c.clone(), "不合理，跳過".into()));
            continue;
        };
        log.checked.push((c.clone(), reason.clone()));
        if sure != Sure::No && want.is_none_or(|w| w == c.kind) {
            let same = |q: &Placement| q.kind == p.kind && q.id == p.id && q.season == p.season && q.episode_start == p.episode_start;
            if !confident_hits.iter().any(|(q, _)| same(q)) {
                confident_hits.push((p.clone(), reason.clone()));
            }
            several |= sure == Sure::Several;
        }
        if fallback.is_none() {
            fallback = Some((p, reason));
        }
    }
    let verdict = verdict_of(confident_hits, several, fallback);
    // a skipped query or candidate might have been a second fitting work:
    // what looks like the one match is only a suggestion (L1)
    Ok(match verdict {
        DateVerdict::Auto { placement, reason } | DateVerdict::MovieYear { placement, reason } if log.incomplete() => {
            DateVerdict::Uncertain { placement, reason: format!("{reason}；{}", log.incomplete_reason()) }
        }
        v => v,
    })
}

fn verdict_of(mut confident_hits: Vec<(Placement, String)>, several: bool, fallback: Option<(Placement, String)>) -> DateVerdict {
    match confident_hits.len() {
        1 if !several => {
            let (placement, reason) = confident_hits.remove(0);
            if placement.kind == Kind::Movie {
                // a release year is all the date check has for a movie
                DateVerdict::MovieYear { placement, reason: format!("{reason}，但電影只核對得到上映年份，要對照表佐證或你確認") }
            } else {
                DateVerdict::Auto { placement, reason }
            }
        }
        1 => {
            let (placement, reason) = confident_hits.remove(0);
            DateVerdict::Ambiguous { placement, reason }
        }
        0 => match fallback {
            Some((placement, reason)) => DateVerdict::Uncertain { placement, reason },
            None => DateVerdict::NotFound,
        },
        n => {
            let list: Vec<String> = confident_hits
                .iter()
                .map(|(p, _)| {
                    format!("{} {}{}", p.kind.as_str(), if p.title.is_empty() { p.id.to_string() } else { p.title.clone() }, p.season.map(|s| format!(" S{s}")).unwrap_or_default())
                })
                .collect();
            let (placement, _) = confident_hits.remove(0);
            DateVerdict::Ambiguous { placement, reason: format!("有 {n} 個候選都符合播出日期（{}），要你選", list.join("、")) }
        }
    }
}

/// A candidate from a mapping table (Fribb via bangumi-data's AniDB id, or
/// bangumi-data's own TMDB field), already translated to the same id space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableHint {
    pub kind: Kind,
    pub id: u64,
    /// season if the table states one
    #[serde(default)]
    pub season: Option<u32>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resolution {
    pub status: MapStatus,
    pub placement: Option<Placement>,
    pub source: String,
    pub reasons: Vec<String>,
}

/// Weak spots of the date matcher (prototype report §5): the owner has to look.
fn weak_spots(platform: &str, p: &Placement) -> Vec<String> {
    let mut r = vec![];
    if p.kind == Kind::Show && p.season == Some(0) {
        r.push("落到 Trakt 第 0 季（特別篇）".into());
    }
    if EITHER_PLATFORMS.contains(&platform) {
        r.push(format!("{platform} 只靠播出日期配對，曾配錯（例：配到 The Simpsons）"));
    }
    if p.kind == Kind::Show && p.episode_start.unwrap_or(1) > 1 {
        r.push(format!("分割季：從第 {} 集開始", p.episode_start.unwrap_or(1)));
    }
    r
}

/// What the mapping table contributed.
#[derive(Debug, Clone, PartialEq)]
pub enum TableInput {
    None,
    /// translated to exactly one Trakt entry
    Hint(TableHint),
    /// the table has a candidate that cannot be verified (its TMDB id does not
    /// translate to one Trakt entry): never auto, the owner looks (review H6)
    Unresolved(String),
}

/// The approved pipeline. `table_checked` is the date check run on the table's
/// candidate (only needed when the date matcher alone was not sure).
pub fn resolve(platform: &str, date: &DateVerdict, table: Option<&TableHint>, table_checked: Option<&(Placement, bool, String)>) -> Resolution {
    let t = match table {
        Some(t) => TableInput::Hint(t.clone()),
        None => TableInput::None,
    };
    resolve_table(platform, date, &t, table_checked)
}

pub fn resolve_table(platform: &str, date: &DateVerdict, table: &TableInput, table_checked: Option<&(Placement, bool, String)>) -> Resolution {
    let mut reasons = vec![];
    if let TableInput::Unresolved(why) = table {
        let placement = match date {
            DateVerdict::Auto { placement, reason }
            | DateVerdict::Uncertain { placement, reason }
            | DateVerdict::Ambiguous { placement, reason }
            | DateVerdict::MovieYear { placement, reason } => {
                reasons.push(format!("日期配對：{reason}"));
                Some(placement.clone())
            }
            DateVerdict::NotFound => {
                reasons.push("日期配對沒找到".into());
                None
            }
        };
        reasons.push(format!("{why}，無法核實，要你確認"));
        return Resolution { status: MapStatus::Uncertain, placement, source: "date".into(), reasons };
    }
    let table = match table {
        TableInput::Hint(t) => Some(t),
        _ => None,
    };
    let want = wanted_kind(platform);
    match date {
        DateVerdict::Ambiguous { placement, reason } => {
            reasons.push(format!("日期配對有歧義：{reason}"));
            if let Some(t) = table {
                reasons.push(format!("{} 對照表的候選不能代替你在符合日期的候選中挑一個", t.source));
            }
            Resolution { status: MapStatus::Uncertain, placement: Some(placement.clone()), source: "date".into(), reasons }
        }
        DateVerdict::Auto { placement, reason } => {
            reasons.push(format!("日期配對：{reason}"));
            if let Some(t) = table {
                let same_work = t.kind == placement.kind && t.id == placement.id;
                let same_season = t.season.is_none() || placement.kind == Kind::Movie || t.season == placement.season;
                if !(same_work && same_season) {
                    reasons.push(format!("{} 對照表給的是 {} {}{}，和日期配對不一致", t.source, t.kind.as_str(), t.id, t.season.map(|s| format!(" S{s}")).unwrap_or_default()));
                    return Resolution { status: MapStatus::Uncertain, placement: Some(placement.clone()), source: "date".into(), reasons };
                }
                reasons.push(format!("{} 對照表一致", t.source));
            }
            let weak = weak_spots(platform, placement);
            let status = if weak.is_empty() { MapStatus::Auto } else { MapStatus::Uncertain };
            reasons.extend(weak);
            Resolution { status, placement: Some(placement.clone()), source: "date".into(), reasons }
        }
        DateVerdict::Uncertain { .. } | DateVerdict::MovieYear { .. } | DateVerdict::NotFound => {
            let mut year_movie = None;
            let fallback = match date {
                DateVerdict::Uncertain { placement, reason } => {
                    reasons.push(format!("日期配對沒把握：{reason}"));
                    Some(placement.clone())
                }
                DateVerdict::MovieYear { placement, reason } => {
                    reasons.push(format!("日期配對：{reason}"));
                    year_movie = Some(placement);
                    Some(placement.clone())
                }
                _ => {
                    reasons.push("日期配對沒找到".into());
                    None
                }
            };
            if let (Some(t), Some((p, true, why))) = (table, table_checked) {
                let kind_ok = want.is_none_or(|k| k == p.kind);
                if !kind_ok {
                    reasons.push(format!("{} 對照表的候選是 {}，但 Bangumi 標的是 {platform}，類型不符", t.source, p.kind.as_str()));
                }
                // the table may confirm the one movie the search found, not swap it (3H5)
                let same_movie = year_movie.is_none_or(|a| a.kind == p.kind && a.id == p.id);
                if let (Some(a), false) = (year_movie, same_movie) {
                    reasons.push(format!(
                        "搜尋只找到一部同年電影 {}（{}），{} 對照表卻指向另一部 {}（{}），要你選",
                        if a.title.is_empty() { a.id.to_string() } else { a.title.clone() },
                        a.id,
                        t.source,
                        if p.title.is_empty() { p.id.to_string() } else { p.title.clone() },
                        p.id
                    ));
                }
                if kind_ok && same_movie && p.kind == t.kind && p.id == t.id && (t.season.is_none() || p.kind == Kind::Movie || t.season == p.season) {
                    reasons.push(format!("{} 對照表的候選經日期核實：{why}", t.source));
                    let weak = weak_spots(platform, p);
                    let status = if weak.is_empty() { MapStatus::Auto } else { MapStatus::Uncertain };
                    reasons.extend(weak);
                    return Resolution { status, placement: Some(p.clone()), source: "table+date".into(), reasons };
                }
            }
            if let Some(t) = table {
                reasons.push(format!("{} 對照表有候選 {} {}，但沒有經日期核實", t.source, t.kind.as_str(), t.id));
            }
            let status = if fallback.is_some() || table.is_some() { MapStatus::Uncertain } else { MapStatus::NotFound };
            Resolution { status, placement: fallback, source: "date".into(), reasons }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn ep(n: u32, day: &str) -> Episode {
        // 10:00 UTC = 19:00 JST same day
        Episode { number: n, first_aired: Some(format!("{day}T10:00:00.000Z")) }
    }

    fn weekly(season: u32, first: &str, count: u32) -> Season {
        let d0 = NaiveDate::parse_from_str(first, "%Y-%m-%d").unwrap();
        Season { number: season, episodes: (0..count).map(|i| ep(i + 1, &(d0 + chrono::Duration::days(7 * i as i64)).to_string())).collect() }
    }

    struct Fake {
        search: HashMap<String, Vec<Candidate>>,
        seasons: HashMap<u64, Vec<Season>>,
    }
    impl Catalog for Fake {
        fn search(&self, q: &str) -> Result<Vec<Candidate>> {
            Ok(self.search.get(q).cloned().unwrap_or_default())
        }
        fn seasons(&self, id: u64) -> Result<Vec<Season>> {
            Ok(self.seasons.get(&id).cloned().unwrap_or_default())
        }
    }

    fn show(id: u64, title: &str, year: i32) -> Candidate {
        Candidate { kind: Kind::Show, trakt_id: id, slug: String::new(), title: title.into(), year: Some(year) }
    }

    /// Trakt as the read test met it: some queries answer 500 (L1).
    struct Flaky {
        inner: Fake,
        failing_queries: Vec<&'static str>,
        failing_seasons: Vec<u64>,
        status: u16,
    }
    impl Catalog for Flaky {
        fn search(&self, q: &str) -> Result<Vec<Candidate>> {
            if self.failing_queries.contains(&q) || self.failing_queries.contains(&"*") {
                return Err(crate::http::StatusError::new(crate::http::Method::Get, "https://api.trakt.tv/search/show,movie?query=x", self.status).into());
            }
            self.inner.search(q)
        }
        fn seasons(&self, id: u64) -> Result<Vec<Season>> {
            if self.failing_seasons.contains(&id) {
                return Err(crate::http::StatusError::new(crate::http::Method::Get, &format!("https://api.trakt.tv/shows/{id}/seasons"), self.status).into());
            }
            self.inner.seasons(id)
        }
    }

    fn strike_the_blood() -> (Subject, Fake) {
        // the read test's case: the Japanese name answers 500, the Chinese one works
        let s = Subject {
            name: "ストライク・ザ・ブラッド II".into(), name_cn: "噬血狂袭 II".into(), date: Some("2026-07-08".into()), platform: "TV".into(), eps: Some(12)
        };
        let fake = Fake {
            search: HashMap::from([("噬血狂袭 II".to_string(), vec![show(3, "Strike the Blood", 2026)])]),
            seasons: HashMap::from([(3, vec![weekly(1, "2026-07-06", 12)])]),
        };
        (s, fake)
    }

    /// L1: a query Trakt answers with 500 is skipped, the next one is tried,
    /// and the result waits for the owner instead of being automatic.
    #[test]
    fn a_500_on_one_query_moves_on_to_the_next_and_is_never_auto() {
        for status in [500, 502, 503, 429] {
            let (s, inner) = strike_the_blood();
            let flaky = Flaky { inner, failing_queries: vec!["ストライク・ザ・ブラッド II"], failing_seasons: vec![], status };
            let mut log = MatchLog::default();
            let v = date_match(&flaky, &s, &mut log).unwrap();
            assert!(log.queries.len() >= 2, "went on to the next query: {:?}", log.queries);
            assert_eq!(log.failed.len(), 1, "{:?}", log.failed);
            assert!(log.failed[0].contains(&format!("HTTP {status}")));
            match &v {
                DateVerdict::Uncertain { placement, reason } => {
                    assert_eq!(placement.id, 3, "the candidate the next query found");
                    assert!(reason.contains("候選可能不全"), "{reason}");
                }
                v => panic!("HTTP {status}: an incomplete search is never automatic: {v:?}"),
            }
            assert_eq!(resolve("TV", &v, None, None).status, MapStatus::Uncertain);
            // the same search with every query answered is automatic
            let (s, fake) = strike_the_blood();
            assert!(matches!(date_match(&fake, &s, &mut MatchLog::default()).unwrap(), DateVerdict::Auto { .. }));
        }
    }

    #[test]
    fn every_query_failing_is_an_error_and_other_errors_still_stop() {
        let (s, inner) = strike_the_blood();
        let flaky = Flaky { inner, failing_queries: vec!["*"], failing_seasons: vec![], status: 500 };
        let e = date_match(&flaky, &s, &mut MatchLog::default()).unwrap_err();
        assert!(format!("{e:#}").contains("每個查詢都沒有回應"), "{e:#}");
        assert_eq!(crate::http::status_of(&e), Some(500));
        // a 404 (or a bad answer) is not "try the next one": it stops as before
        let (s, inner) = strike_the_blood();
        let flaky = Flaky { inner, failing_queries: vec!["ストライク・ザ・ブラッド II"], failing_seasons: vec![], status: 404 };
        assert!(date_match(&flaky, &s, &mut MatchLog::default()).is_err());
    }

    #[test]
    fn a_candidate_whose_seasons_fail_is_skipped_and_the_result_is_not_auto() {
        let (s, mut inner) = strike_the_blood();
        // two candidates: 3 fits the date; 4's seasons cannot be read right now
        inner.search.get_mut("噬血狂袭 II").unwrap().push(show(4, "Strike the Blood (other)", 2026));
        let flaky = Flaky { inner, failing_queries: vec![], failing_seasons: vec![4], status: 500 };
        let mut log = MatchLog::default();
        let v = date_match(&flaky, &s, &mut log).unwrap();
        assert!(matches!(v, DateVerdict::Uncertain { ref placement, .. } if placement.id == 3), "{v:?}");
        assert!(log.checked.iter().any(|(c, why)| c.trakt_id == 4 && why.contains("沒有回應")));
    }

    #[test]
    fn jst_conversion_moves_late_utc_to_next_day() {
        assert_eq!(aired_date("2026-10-03T16:30:00.000Z"), NaiveDate::from_ymd_opt(2026, 10, 4));
        assert_eq!(aired_date("2026-10-03T10:00:00Z"), NaiveDate::from_ymd_opt(2026, 10, 3));
    }

    #[test]
    fn queries_strip_season_suffixes() {
        let s = Subject { name: "鬼滅の刃 遊郭編".into(), name_cn: "鬼灭之刃 第2季".into(), ..Default::default() };
        let q = search_queries(&s);
        assert_eq!(q[0], "鬼滅の刃 遊郭編");
        assert!(q.contains(&"鬼滅の刃".to_string()));
        assert!(q.contains(&"鬼灭之刃".to_string()));
    }

    #[test]
    fn episode_within_three_days() {
        let seasons = vec![weekly(1, "2026-01-05", 12), weekly(2, "2026-07-06", 12)];
        let d = NaiveDate::from_ymd_opt(2026, 7, 8).unwrap();
        assert_eq!(locate_episode(&seasons, d), Some((2, 1)));
        let far = NaiveDate::from_ymd_opt(2026, 7, 10).unwrap(); // 4 days after S2E1, 3 before S2E2
        assert_eq!(locate_episode(&seasons, far), Some((2, 2)));
        let none = NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
        assert_eq!(locate_episode(&seasons, none), None);
    }

    #[test]
    fn split_cour_starts_mid_season() {
        // Trakt S1 has 24 eps; the Bangumi 2nd-cour subject starts at ep 13.
        let seasons = vec![weekly(1, "2026-01-05", 24)];
        let d = NaiveDate::from_ymd_opt(2026, 3, 30).unwrap(); // 12 weeks later
        assert_eq!(locate_episode(&seasons, d), Some((1, 13)));
    }

    #[test]
    fn special_on_same_day_prefers_regular_season() {
        let mut s0 = Season { number: 0, episodes: vec![ep(1, "2026-04-01")] };
        s0.episodes.push(ep(2, "2025-01-01"));
        let seasons = vec![s0, weekly(1, "2026-04-08", 12)];
        let c = show(7, "X", 2026);
        let fake = Fake { search: HashMap::new(), seasons: HashMap::from([(7, seasons)]) };
        let d = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
        let (p, ok, why) = check(&fake, &c, Some(d), Some(12), true).unwrap().unwrap();
        assert!(ok, "{why}");
        assert_eq!((p.season, p.episode_start), (Some(1), Some(1)));
        // not a TV subject: stays on the special
        let (p, ok, _) = check(&fake, &c, Some(d), Some(12), false).unwrap().unwrap();
        assert!(ok);
        assert_eq!((p.season, p.episode_start), (Some(0), Some(1)));
    }

    #[test]
    fn ambiguous_premieres_suggest_a_fitting_season_even_with_a_special() {
        for special in [false, true] {
            let mut seasons = vec![weekly(3, "2026-04-21", 12), weekly(2, "2026-04-11", 12)];
            if special {
                seasons.push(weekly(0, "2026-04-01", 1));
            }
            let fake = Fake { search: HashMap::new(), seasons: HashMap::from([(7, seasons)]) };
            let (p, sure, _) = check_one(&fake, &show(7, "X", 2026), parse_date("2026-04-01"), Some(12), true).unwrap().unwrap();
            assert_eq!(sure, Sure::Several);
            assert_eq!((p.season, p.episode_start), (Some(2), Some(1)));
        }
    }

    #[test]
    fn season_premiere_within_45_days_with_same_count() {
        let seasons = vec![weekly(1, "2026-02-20", 12)];
        let fake = Fake { search: HashMap::new(), seasons: HashMap::from([(9, seasons)]) };
        let d = NaiveDate::from_ymd_opt(2026, 1, 10).unwrap(); // 41 days early
        let (p, ok, _) = check(&fake, &show(9, "Y", 2026), Some(d), Some(12), true).unwrap().unwrap();
        assert!(ok);
        assert_eq!(p.season, Some(1));
        let (_, ok, _) = check(&fake, &show(9, "Y", 2026), Some(d), Some(13), true).unwrap().unwrap();
        assert!(!ok, "episode count differs → not confident");
    }

    #[test]
    fn show_that_starts_after_subject_is_implausible() {
        let fake = Fake { search: HashMap::new(), seasons: HashMap::new() };
        let d = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
        assert!(check(&fake, &show(1, "Z", 2021), Some(d), Some(12), true).unwrap().is_none());
    }

    #[test]
    fn movie_year_rules() {
        let fake = Fake { search: HashMap::new(), seasons: HashMap::new() };
        let m = |y| Candidate { kind: Kind::Movie, trakt_id: 5, slug: String::new(), title: "M".into(), year: Some(y) };
        let d = NaiveDate::from_ymd_opt(2023, 3, 31).unwrap();
        assert!(check(&fake, &m(2023), Some(d), None, false).unwrap().unwrap().1);
        assert!(!check(&fake, &m(2022), Some(d), None, false).unwrap().unwrap().1);
        assert!(check(&fake, &m(2020), Some(d), None, false).unwrap().is_none());
    }

    #[test]
    fn date_match_takes_first_confident_candidate_of_the_wanted_kind() {
        let s = Subject { name: "テスト".into(), date: Some("2026-07-08".into()), platform: "TV".into(), eps: Some(12), ..Default::default() };
        let movie = Candidate { kind: Kind::Movie, trakt_id: 1, slug: String::new(), title: "Test".into(), year: Some(2026) };
        let fake = Fake {
            search: HashMap::from([("テスト".to_string(), vec![movie, show(2, "Old", 2010), show(3, "Test", 2026)])]),
            seasons: HashMap::from([(2, vec![weekly(1, "2010-01-01", 12)]), (3, vec![weekly(1, "2026-07-06", 12)])]),
        };
        let mut log = MatchLog::default();
        match date_match(&fake, &s, &mut log).unwrap() {
            DateVerdict::Auto { placement, .. } => assert_eq!((placement.id, placement.season, placement.episode_start), (3, Some(1), Some(1))),
            v => panic!("{v:?}"),
        }
    }

    /// A movie that only matches by its release year needs the table.
    #[test]
    fn a_movie_matched_by_year_alone_is_not_auto() {
        let s = Subject { name: "劇場版".into(), date: Some("2023-03-31".into()), platform: "剧场版".into(), ..Default::default() };
        let other = Candidate { kind: Kind::Movie, trakt_id: 5, slug: String::new(), title: "Some Other Film".into(), year: Some(2023) };
        let fake = Fake { search: HashMap::from([("劇場版".to_string(), vec![other.clone()])]), seasons: HashMap::new() };
        let v = date_match(&fake, &s, &mut MatchLog::default()).unwrap();
        assert!(matches!(v, DateVerdict::MovieYear { .. }), "{v:?}");
        assert_eq!(resolve("剧场版", &v, None, None).status, MapStatus::Uncertain);
        // the table names the same film and the year agrees: auto
        let hint = TableHint { kind: Kind::Movie, id: 5, season: None, source: "Fribb".into() };
        let checked = check(&fake, &other, s.date.as_deref().and_then(parse_date), None, false).unwrap().unwrap();
        assert_eq!(resolve("剧场版", &v, Some(&hint), Some(&checked)).status, MapStatus::Auto);
    }

    #[test]
    fn rollover_and_extras() {
        let seasons = vec![weekly(1, "2026-01-05", 12), weekly(2, "2026-04-06", 12)];
        // 13 Bangumi eps on a 12-ep season: overflow 1 → truncated (extra = special)
        assert_eq!(episode_range(&seasons, 1, 1, Some(13)).len(), 12);
        // 24 eps spanning two seasons that follow each other → rolls over
        let r = episode_range(&seasons, 1, 1, Some(24));
        assert_eq!(r.len(), 24);
        assert_eq!(r[12], (2, 1));
        // second season years later → no rollover
        let gap = vec![weekly(1, "2020-01-05", 12), weekly(2, "2026-04-06", 12)];
        assert_eq!(episode_range(&gap, 1, 1, Some(24)).len(), 12);
    }

    fn pl(id: u64, season: u32, start: u32) -> Placement {
        Placement { kind: Kind::Show, id, slug: String::new(), title: String::new(), season: Some(season), episode_start: Some(start) }
    }

    #[test]
    fn resolve_agreement_disagreement_and_weak_spots() {
        let auto = DateVerdict::Auto { placement: pl(10, 1, 1), reason: "r".into() };
        let agree = TableHint { kind: Kind::Show, id: 10, season: Some(1), source: "Fribb".into() };
        let other = TableHint { kind: Kind::Show, id: 11, season: Some(1), source: "Fribb".into() };
        let other_season = TableHint { kind: Kind::Show, id: 10, season: Some(2), source: "Fribb".into() };
        assert_eq!(resolve("TV", &auto, None, None).status, MapStatus::Auto);
        assert_eq!(resolve("TV", &auto, Some(&agree), None).status, MapStatus::Auto);
        assert_eq!(resolve("TV", &auto, Some(&other), None).status, MapStatus::Uncertain);
        assert_eq!(resolve("TV", &auto, Some(&other_season), None).status, MapStatus::Uncertain);
        assert_eq!(resolve("OVA", &auto, None, None).status, MapStatus::Uncertain);
        let s0 = DateVerdict::Auto { placement: pl(10, 0, 3), reason: "r".into() };
        assert_eq!(resolve("TV", &s0, None, None).status, MapStatus::Uncertain);
        let split = DateVerdict::Auto { placement: pl(10, 1, 13), reason: "r".into() };
        assert_eq!(resolve("TV", &split, Some(&agree), None).status, MapStatus::Uncertain);
    }

    #[test]
    fn resolve_table_candidate_needs_date_check() {
        let unsure = DateVerdict::Uncertain { placement: pl(20, 1, 1), reason: "r".into() };
        let t = TableHint { kind: Kind::Show, id: 10, season: Some(1), source: "Fribb".into() };
        assert_eq!(resolve("TV", &unsure, Some(&t), None).status, MapStatus::Uncertain);
        let ok = (pl(10, 1, 1), true, "S1E1".to_string());
        let r = resolve("TV", &unsure, Some(&t), Some(&ok));
        assert_eq!(r.status, MapStatus::Auto);
        assert_eq!(r.placement.unwrap().id, 10);
        let bad = (pl(10, 1, 1), false, "no".to_string());
        assert_eq!(resolve("TV", &unsure, Some(&t), Some(&bad)).status, MapStatus::Uncertain);
        assert_eq!(resolve("TV", &DateVerdict::NotFound, None, None).status, MapStatus::NotFound);
        assert_eq!(resolve("TV", &DateVerdict::NotFound, Some(&t), None).status, MapStatus::Uncertain);
    }
}
