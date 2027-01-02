//! Phase 3b (owner 2026-11-29, 方案一): the statistics dashboard, computed
//! here from the owner's Trakt history plus what the app keeps locally.
//!
//! What is counted and how (the rules; every one has a test below):
//! * **Trakt is the record.** Episodes and movies come from the owner's
//!   Trakt history (the episode and movie history lists), kept in the `cache` table as one
//!   snapshot per account ([`Snapshot`]) and refreshed only when Trakt's
//!   `last_activities` say something changed, at most once per
//!   [`CHECK_INTERVAL`] unless the owner presses 重整 ([`refresh`]). Read
//!   only: nothing here ever writes to Trakt.
//! * **The time range** ([`Range`]) is 本週 / 本季 (the anime quarter:
//!   January, April, July, October) / 今年 / 全部, bounded in the owner's own
//!   time zone and compared with Trakt's UTC `watched_at`; the previous
//!   period of the same shape gives the "比上季" numbers.
//! * **The scope** ([`Scope`]): the mapped works on the shelf (default), or
//!   the whole Trakt history. The shelf scope maps a Trakt (show, season,
//!   number) back to the work's Bangumi episode through its mapping.
//! * **看了 N 集** is the number of *distinct* episodes with a play in the
//!   range; **重看** counts the plays in the range of an episode (or movie)
//!   that had an earlier play anywhere in the history. Movies are counted
//!   apart from episodes.
//! * **待同步**: an episode the app recorded as watched (its local events)
//!   that Trakt's history does not have yet (its diff waits in 待確認寫入,
//!   or was never written) is *not* in any number; it is shown as "還有 N 集
//!   待同步" instead.
//! * **追番進度** is for the works on the 在看 shelf: watched (per Trakt) over
//!   the episode count, how many aired episodes are not watched yet, and the
//!   pending ones; a work without a usable mapping is listed as 對照未定 and
//!   left out of the totals.
//! * **停滯**: a 在看 work with no play (Trakt or local) for [`STALL_DAYS`].
//! * **續播**: the local resume points between [`RESUME_MIN_PERCENT`] and the
//!   watched threshold, newest first (local files and cached episodes).
//! * **評分分布**: the owner's Trakt season ratings (the app writes season
//!   ratings) and movie ratings, by `rated_at` in the range; fewer than
//!   [`RATINGS_ENOUGH`] is "資料還不夠".
//! * Hours are **not** shown (`watch_time` is kept by phase 3a; this page
//!   does not read it yet — owner decision).

use crate::db::Db;
use crate::model::{next_state, Air, EpisodeState, Kind, MapStatus, WATCHED_THRESHOLD};
use crate::store::{self, Shelf};
use crate::trakt::{Guard, Trakt};
use anyhow::{bail, Result};
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A 在看 work with no play for this long is stalled.
pub const STALL_DAYS: i64 = 14;
/// A resume point below this is not worth a card (the play barely started).
pub const RESUME_MIN_PERCENT: f64 = 5.0;
/// Fewer ratings than this in the range: the distribution says "資料還不夠".
pub const RATINGS_ENOUGH: usize = 3;
/// Trakt's `last_activities` are asked at most this often when the page
/// opens (重整 asks at once).
pub const CHECK_INTERVAL: Duration = Duration::minutes(10);
/// How many resume cards at most.
pub const RESUME_LIMIT: usize = 5;
/// How many episode labels one bar keeps for its details.
pub const BAR_DETAIL_LIMIT: usize = 40;
/// how many days the home page's timeline shows
pub const TIMELINE_DAYS: i64 = 14;

// ------------------------------------------------------------ the time range

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Range {
    Week,
    Season,
    Year,
    All,
}

impl Range {
    pub fn parse(s: &str) -> Option<Range> {
        match s {
            "week" => Some(Range::Week),
            "season" => Some(Range::Season),
            "year" => Some(Range::Year),
            "all" => Some(Range::All),
            _ => None,
        }
    }

    /// The period's first day (in the owner's zone) and the first day after it.
    fn days(self, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
        match self {
            Range::Week => {
                let start = today - Duration::days(today.weekday().num_days_from_monday() as i64);
                Some((start, start + Duration::days(7)))
            }
            Range::Season => {
                let start = quarter_start(today);
                Some((start, add_months(start, 3)))
            }
            Range::Year => {
                let start = NaiveDate::from_ymd_opt(today.year(), 1, 1)?;
                Some((start, NaiveDate::from_ymd_opt(today.year() + 1, 1, 1)?))
            }
            Range::All => None,
        }
    }

    /// `[since, until)` in UTC for `now` in the owner's zone; `None` for 全部.
    pub fn bounds<Tz: TimeZone>(self, now: DateTime<Tz>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let (a, b) = self.days(now.date_naive())?;
        let zone = now.timezone();
        Some((at_midnight(a, &zone)?, at_midnight(b, &zone)?))
    }

    /// The period of the same shape right before this one; `None` for 全部.
    pub fn previous<Tz: TimeZone>(self, now: DateTime<Tz>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let (a, _) = self.days(now.date_naive())?;
        let start = match self {
            Range::Week => a - Duration::days(7),
            Range::Season => add_months(a, -3),
            Range::Year => NaiveDate::from_ymd_opt(a.year() - 1, 1, 1)?,
            Range::All => return None,
        };
        let zone = now.timezone();
        Some((at_midnight(start, &zone)?, at_midnight(a, &zone)?))
    }

    /// "上週" / "上季" / "去年" (nothing for 全部).
    pub fn previous_label(self) -> Option<&'static str> {
        match self {
            Range::Week => Some("上週"),
            Range::Season => Some("上季"),
            Range::Year => Some("去年"),
            Range::All => None,
        }
    }
}

fn quarter_start(d: NaiveDate) -> NaiveDate {
    let m = (d.month0() / 3) * 3 + 1;
    NaiveDate::from_ymd_opt(d.year(), m, 1).unwrap()
}

fn add_months(d: NaiveDate, n: i32) -> NaiveDate {
    let total = d.year() * 12 + d.month0() as i32 + n;
    NaiveDate::from_ymd_opt(total.div_euclid(12), (total.rem_euclid(12) + 1) as u32, 1).unwrap()
}

/// Midnight of `d` in the owner's zone, as UTC.
fn at_midnight(d: NaiveDate, zone: &impl TimeZone) -> Option<DateTime<Utc>> {
    let local = d.and_hms_opt(0, 0, 0).unwrap();
    // A clock change can repeat midnight or skip it entirely. Use the
    // first occurrence, advancing through a gap (even a skipped date).
    (0..=24 * 60).find_map(|minute| {
        let time = local.checked_add_signed(Duration::minutes(minute))?;
        zone.from_local_datetime(&time).earliest().map(|t| t.to_utc())
    })
}

fn within(t: DateTime<Utc>, bounds: Option<(DateTime<Utc>, DateTime<Utc>)>) -> bool {
    match bounds {
        None => true,
        Some((a, b)) => a <= t && t < b,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// the mapped works on the shelf (default)
    Shelf,
    /// everything in the owner's Trakt history
    AllTrakt,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "shelf" => Some(Scope::Shelf),
            "all_trakt" => Some(Scope::AllTrakt),
            _ => None,
        }
    }
}

// ------------------------------------------------------------ the Trakt snapshot

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemKey {
    Episode { show: u64, season: u32, number: u32 },
    Movie { movie: u64 },
}

/// One play in the owner's Trakt history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryItem {
    /// Trakt's history id (unique per play)
    pub id: u64,
    pub watched_at: DateTime<Utc>,
    pub key: ItemKey,
    /// the show's or the movie's title
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RatingKey {
    Season { show: u64, season: u32 },
    Movie { movie: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RatingItem {
    pub key: RatingKey,
    pub rating: u8,
    pub rated_at: DateTime<Utc>,
    pub title: String,
}

/// What `/sync/last_activities` said last time: a change in any of these
/// means the history or the ratings are read again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activities {
    pub episodes_watched_at: Option<String>,
    pub movies_watched_at: Option<String>,
    pub seasons_rated_at: Option<String>,
    pub movies_rated_at: Option<String>,
}

/// The owner's Trakt history and ratings as last read, one per account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub account: String,
    pub fetched_at: DateTime<Utc>,
    pub activities: Activities,
    pub history: Vec<HistoryItem>,
    pub ratings: Vec<RatingItem>,
    /// history entries that could not be read (no ids, no date): left out
    pub skipped: u32,
}

pub fn parse_activities(v: &Value) -> Activities {
    let s = |a: &str, b: &str| v[a][b].as_str().map(String::from);
    Activities {
        episodes_watched_at: s("episodes", "watched_at"),
        movies_watched_at: s("movies", "watched_at"),
        seasons_rated_at: s("seasons", "rated_at"),
        movies_rated_at: s("movies", "rated_at"),
    }
}

fn date(v: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|t| t.to_utc())
}

/// Every readable entry of `/sync/history`, and how many were not.
pub fn parse_history(items: &[Value]) -> (Vec<HistoryItem>, u32) {
    let mut out = vec![];
    let mut skipped = 0;
    for it in items {
        let parsed = (|| {
            let id = it["id"].as_u64()?;
            let watched_at = date(&it["watched_at"])?;
            let (key, title) = match it["type"].as_str()? {
                "episode" => (
                    ItemKey::Episode {
                        show: it["show"]["ids"]["trakt"].as_u64()?,
                        season: it["episode"]["season"].as_u64()? as u32,
                        number: it["episode"]["number"].as_u64()? as u32,
                    },
                    it["show"]["title"].as_str().unwrap_or("").to_string(),
                ),
                "movie" => (ItemKey::Movie { movie: it["movie"]["ids"]["trakt"].as_u64()? }, it["movie"]["title"].as_str().unwrap_or("").to_string()),
                _ => return None,
            };
            Some(HistoryItem { id, watched_at, key, title })
        })();
        match parsed {
            Some(h) => out.push(h),
            None => skipped += 1,
        }
    }
    (out, skipped)
}

/// `/sync/ratings/seasons` or `/sync/ratings/movies`.
pub fn parse_ratings(items: &[Value], kind: Kind) -> Vec<RatingItem> {
    items
        .iter()
        .filter_map(|it| {
            let rating = it["rating"].as_u64()? as u8;
            let rated_at = date(&it["rated_at"])?;
            let (key, title) = match kind {
                Kind::Show => (
                    RatingKey::Season { show: it["show"]["ids"]["trakt"].as_u64()?, season: it["season"]["number"].as_u64()? as u32 },
                    it["show"]["title"].as_str().unwrap_or("").to_string(),
                ),
                Kind::Movie => (RatingKey::Movie { movie: it["movie"]["ids"]["trakt"].as_u64()? }, it["movie"]["title"].as_str().unwrap_or("").to_string()),
            };
            Some(RatingItem { key, rating, rated_at, title })
        })
        .collect()
}

fn snapshot_key(account: &str) -> String {
    format!("stats_trakt:{account}")
}

fn checked_key(account: &str) -> String {
    format!("stats_trakt_checked:{account}")
}

/// The snapshot kept for `account`, if any.
pub fn load_snapshot(db: &Db, account: &str) -> Result<Option<Snapshot>> {
    match db.cache_get(&snapshot_key(account))? {
        Some((v, _)) => Ok(serde_json::from_str(&v).ok()),
        None => Ok(None),
    }
}

pub fn save_snapshot(db: &Db, s: &Snapshot) -> Result<()> {
    db.cache_put(&snapshot_key(&s.account), &serde_json::to_string(s)?)
}

/// What a refresh did.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Refresh {
    NotLoggedIn,
    /// Trakt was asked less than [`CHECK_INTERVAL`] ago; nothing sent
    Throttled {
        next_in_secs: i64,
    },
    /// `last_activities` show nothing new since the snapshot
    Unchanged,
    Updated {
        history: usize,
        ratings: usize,
    },
    /// the login changed (another account, a logout, a new login) while
    /// Trakt was being read: nothing of what was read is kept (3b fix 1, H1)
    SessionChanged,
}

/// One batch of account reads belongs to one login. Login and logout update
/// the credentials, account and generation under the database's IMMEDIATE
/// write lock. [`Session::open`] renews outside that lock, then reads all three
/// together under it and pins the token on the client for the entire batch,
/// even if it crosses the renewal threshold.
///
/// Statistics requests check the session before each request. [`Session::write`]
/// checks the login and saves the results in the same IMMEDIATE transaction,
/// so a login change cannot slip between the check and the write.
pub struct Session {
    pub account: String,
    pub generation: i64,
    /// the token every request of this session sends (pinned on the client)
    token: crate::trakt::auth::Token,
}

/// The error a session check raises; [`refresh`] turns it into
/// [`Refresh::SessionChanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionChanged;

impl std::fmt::Display for SessionChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Trakt 登入在讀取途中換了（登出、換帳號或重新登入），這次讀到的不算")
    }
}

impl std::error::Error for SessionChanged {}

impl Session {
    /// The session of the account logged in now, with its token pinned on
    /// the client; `None` when nobody is logged in. Fails with
    /// [`SessionChanged`] when the token found beside the login is one that
    /// is about to expire (another login replaced it under the renewal; the
    /// next read opens cleanly).
    pub fn open(db: &Db, trakt: &Trakt) -> Result<Option<Session>> {
        // 1. outside the lock: the stored token, renewed when it is close to expiry (a network call,
        //    never made while holding the database's write lock)
        if trakt.reload_token()?.is_none() {
            return Ok(None);
        }
        trakt.valid_token()?;
        // 2. inside the lock a login or logout writes under: the account id, the generation and the
        //    token, read together — no login can be half written while this transaction holds
        let opened = db.immediate(|| Ok((store::account_id(db)?, store::login_generation(db)?, trakt.reload_token()?)))?;
        let (Some(account), generation, Some(token)) = opened else { return Ok(None) };
        if token.needs_refresh(Utc::now().timestamp()) {
            // the token beside the login is not the one just renewed: the login moved under the renewal
            bail!(SessionChanged);
        }
        trakt.pin_token(token.clone());
        Ok(Some(Session { account, generation, token }))
    }

    /// Still the same login? ([`SessionChanged`] otherwise.)
    pub fn check(&self, db: &Db) -> Result<()> {
        if store::account_id(db)?.as_deref() != Some(self.account.as_str()) || store::login_generation(db)? != self.generation {
            bail!(SessionChanged);
        }
        Ok(())
    }

    /// Commit the write only if the login still matches, holding the lock through commit.
    pub fn write<T>(&self, db: &Db, write: impl FnOnce() -> Result<T>) -> Result<T> {
        db.immediate(|| {
            self.check(db)?;
            write()
        })
    }

    /// The access token this session sends (tests: which token the batch used).
    pub fn access_token(&self) -> &str {
        &self.token.access_token
    }
}

/// When the activities were last asked for `account` (the row's value: the
/// caller's clock, so tests can move it).
fn last_check(db: &Db, account: &str) -> Result<Option<DateTime<Utc>>> {
    Ok(db.cache_get(&checked_key(account))?.and_then(|(at, _)| DateTime::parse_from_rfc3339(&at).ok().map(|t| t.to_utc())))
}

/// Like the unchanged path, this assumes Trakt changes the corresponding
/// watched_at on every history edit (including removals and backdated plays).
/// Require identical watch clocks and a strict advance for every rating
/// clock that changed. Compare instants, since offsets can differ.
fn can_reuse_history(old: &Snapshot, activities: &Activities, now: DateTime<Utc>) -> bool {
    let previous = &old.activities;
    if old.skipped != 0
        || old.history.is_empty()
        || old.fetched_at > now
        || previous.episodes_watched_at != activities.episodes_watched_at
        || previous.movies_watched_at != activities.movies_watched_at
    {
        return false;
    }
    let clock = |s: &Option<String>| DateTime::parse_from_rfc3339(s.as_deref()?).ok().map(|t| t.to_utc());
    let (Some(episodes), Some(movies)) = (clock(&previous.episodes_watched_at), clock(&previous.movies_watched_at)) else {
        return false;
    };
    if episodes > old.fetched_at || movies > old.fetched_at {
        return false;
    }
    let mut advanced = false;
    for (before, after) in [(&previous.seasons_rated_at, &activities.seasons_rated_at), (&previous.movies_rated_at, &activities.movies_rated_at)] {
        let (Some(from), Some(to)) = (clock(before), clock(after)) else { return false };
        if from > old.fetched_at || to > now || (before != after && to <= from) {
            return false;
        }
        advanced |= to > from;
    }
    // A repeated play id can indicate a page shifted during the original read.
    let mut ids = HashSet::with_capacity(old.history.len());
    advanced
        && old.history.iter().all(|play| {
            play.id != 0
                && ids.insert(play.id)
                && match play.key {
                    ItemKey::Episode { show, .. } => show != 0 && play.watched_at <= episodes,
                    ItemKey::Movie { movie } => movie != 0 && play.watched_at <= movies,
                }
        })
}

/// Ask Trakt whether anything changed. Refresh both ratings lists on any
/// change, reusing history only for an automatic ratings-only refresh.
/// `force`: 重整 bypasses the interval and reloads all lists on change. Reads
/// only: one GET for `last_activities`, then the paginated lists; nothing is
/// written to Trakt. Only the `cache` table is written (it stays open while
/// Trakt is being written to).
pub fn refresh(db: &Db, trakt: &Trakt, now: DateTime<Utc>, force: bool) -> Result<Refresh> {
    match refresh_in_session(db, trakt, now, force) {
        // 3b fix 1 (H1): the login moved under the read; nothing was kept
        Err(e) if e.is::<SessionChanged>() => Ok(Refresh::SessionChanged),
        r => r,
    }
}

fn refresh_in_session(db: &Db, trakt: &Trakt, now: DateTime<Utc>, force: bool) -> Result<Refresh> {
    let Some(session) = Session::open(db, trakt)? else { return Ok(Refresh::NotLoggedIn) };
    let account = session.account.clone();
    if !force {
        if let Some(at) = last_check(db, &account)? {
            let next = at + CHECK_INTERVAL;
            if next > now {
                return Ok(Refresh::Throttled { next_in_secs: (next - now).num_seconds().max(1) });
            }
        }
    }
    // every request of this read first makes sure the login is still this session's (H1)
    let check = || session.check(db);
    let guard: Guard<'_> = Some(&check);
    let activities = parse_activities(&trakt.last_activities(guard)?);
    // the check is recorded whatever comes next: a list Trakt refuses (429) is not asked again at once;
    // checked and written in one transaction (H1)
    session.write(db, || db.cache_put(&checked_key(&account), &now.to_rfc3339()))?;
    let old = load_snapshot(db, &account)?.filter(|s| s.account == account);
    if old.as_ref().is_some_and(|o| o.activities == activities) {
        return Ok(Refresh::Unchanged);
    }
    let (history, skipped) = match old {
        Some(s) if !force && can_reuse_history(&s, &activities, now) => (s.history, s.skipped),
        _ => {
            // H7: by date windows when one list is too many pages
            let mut items = trakt.episode_history(now, guard)?;
            items.extend(trakt.movie_history(now, guard)?);
            parse_history(&items)
        }
    };
    let mut ratings = parse_ratings(&trakt.season_ratings(guard)?, Kind::Show);
    ratings.extend(parse_ratings(&trakt.movie_ratings(guard)?, Kind::Movie));
    let s = Snapshot { account, fetched_at: now, activities, history, ratings, skipped };
    // the snapshot is committed only in the login it was read in: the check and the write are one
    // transaction, so no login or logout can land between them (H1)
    session.write(db, || save_snapshot(db, &s))?;
    Ok(Refresh::Updated { history: s.history.len(), ratings: s.ratings.len() })
}

// ------------------------------------------------------------ the shelf

/// A work's usable mapping (status auto or manual, a Trakt id).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mapped {
    pub kind: Kind,
    pub trakt_id: u64,
    pub season: u32,
    pub episode_start: u32,
    /// Trakt episode numbers of the season that have aired (None: not read)
    pub aired: Option<BTreeSet<u32>>,
    /// 3b fix 1 (H5): the write rules' cut of the unit ([`crate::model::Mapping::unit_cut`]):
    /// only Bangumi episodes `1..=keep` can ever reach Trakt (None: no cut)
    pub keep: Option<u32>,
    /// H5: false when the planner refuses the whole unit (it does not fit the Trakt season)
    pub writable: bool,
    /// H5: the unit is finished on Trakt (an episode Trakt's list does not
    /// have is then not expected to appear; while airing it will)
    pub finished_air: bool,
    /// H8: when the aired list was last read from Trakt (the mapping row's stamp)
    pub aired_as_of: Option<String>,
}

impl Mapped {
    /// From the planner's view of a mapping (the one the writes use).
    pub fn of(m: &crate::model::Mapping, aired_as_of: Option<String>) -> Mapped {
        let cut = m.unit_cut();
        Mapped {
            kind: m.kind,
            trakt_id: m.trakt_id,
            season: m.season,
            episode_start: m.episode_start.max(1),
            aired: m.trakt_aired.clone(),
            keep: cut.keep,
            writable: cut.refused.is_none(),
            finished_air: m.air() == Air::Finished,
            aired_as_of,
        }
    }

    /// The Bangumi episode of a Trakt play of this mapping's show and season
    /// (1 for a movie); `None` if the play is of something else or outside
    /// the unit (`eps` episodes from `episode_start`).
    pub fn episode_of(&self, key: &ItemKey, eps: Option<u32>) -> Option<u32> {
        match (self.kind, key) {
            (Kind::Movie, ItemKey::Movie { movie }) if *movie == self.trakt_id => Some(1),
            (Kind::Show, ItemKey::Episode { show, season, number }) if *show == self.trakt_id && *season == self.season => self.bangumi_episode(*number, eps),
            _ => None,
        }
    }

    fn bangumi_episode(&self, trakt_number: u32, eps: Option<u32>) -> Option<u32> {
        let ep = trakt_number.checked_sub(self.episode_start.max(1) - 1)?;
        if ep == 0 || eps.is_some_and(|n| ep > n) {
            return None;
        }
        Some(ep)
    }

    /// H5: how many of the unit's `eps` episodes the write rules can ever
    /// put on Trakt (the rest are specials or beyond the target): what 追完
    /// needs on Trakt. None while the count is unknown.
    pub fn unit_len(&self, eps: Option<u32>) -> Option<u32> {
        let n = eps?;
        Some(match self.keep {
            Some(k) => n.min(k),
            None => n,
        })
    }

    /// H5: whether local Bangumi episode `e` can ever be written to Trakt.
    pub fn can_ever_write(&self, e: u32, eps: Option<u32>) -> bool {
        self.writable_number(e, eps).is_some()
    }

    fn writable_number(&self, e: u32, eps: Option<u32>) -> Option<u32> {
        if !self.writable || e == 0 || eps.is_some_and(|n| e > n) || self.keep.is_some_and(|k| e > k) {
            return None;
        }
        if self.kind == Kind::Movie {
            return Some(1);
        }
        self.episode_start.max(1).checked_add(e - 1)
    }

    /// H5: whether the planner would write Bangumi episode `e` today (the
    /// same test as [`crate::model::plan`]: Trakt lists it as aired, or the
    /// list was never read and the unit is finished). False for an episode
    /// Trakt has not listed yet: it waits for Trakt, not for 待確認寫入.
    pub fn can_write_now(&self, e: u32, eps: Option<u32>) -> bool {
        let Some(trakt_number) = self.writable_number(e, eps) else { return false };
        if self.kind == Kind::Movie {
            return true;
        }
        match &self.aired {
            Some(aired) => aired.contains(&trakt_number),
            None => self.finished_air,
        }
    }

    /// H8: the unit's episodes (Bangumi numbers) that have aired on Trakt
    /// (None: not known); the ones 落後 is counted from.
    pub fn aired_episodes(&self, eps: Option<u32>) -> Option<BTreeSet<u32>> {
        if self.kind == Kind::Movie {
            return Some([1].into_iter().collect());
        }
        Some(self.aired.as_ref()?.iter().filter_map(|n| self.bangumi_episode(*n, eps)).collect())
    }

    /// How many of the unit's episodes have aired on Trakt (None: not known).
    pub fn aired_count(&self, eps: Option<u32>) -> Option<u32> {
        Some(self.aired_episodes(eps)?.len() as u32)
    }

    fn rating_key(&self) -> RatingKey {
        match self.kind {
            Kind::Movie => RatingKey::Movie { movie: self.trakt_id },
            Kind::Show => RatingKey::Season { show: self.trakt_id, season: self.season },
        }
    }

    pub fn rates(&self, key: &RatingKey) -> bool {
        self.rating_key() == *key
    }
}

/// A work on the shelf as the statistics see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShelfWork {
    pub id: i64,
    pub title: String,
    pub shelf: Option<Shelf>,
    /// the unit's episode count (Bangumi); a movie has 1
    pub eps: Option<u32>,
    pub mapping: Option<Mapped>,
    pub mapping_status: Option<MapStatus>,
    /// episodes the app recorded as watched (local events)
    pub local_watched: BTreeSet<u32>,
    /// when each of them was first recorded as watched
    pub local_at: BTreeMap<u32, DateTime<Utc>>,
    /// the newest local progress or mark event
    pub last_local_at: Option<DateTime<Utc>>,
}

impl ShelfWork {
    /// 不同步 (owner's choice): left out quietly, never "待對照"
    fn skipped(&self) -> bool {
        self.mapping_status == Some(MapStatus::Skip)
    }
}

/// Every work on the shelf with what the statistics need.
pub fn shelf_works(db: &Db) -> Result<Vec<ShelfWork>> {
    let mut out = vec![];
    for w in store::works(db)? {
        let row = store::mapping(db, w.id)?;
        let mapping_status = row.as_ref().map(|m| m.status);
        // the planner's own view of the mapping, so the statistics follow the same cut (H5)
        let mapping =
            row.as_ref().filter(|m| m.status.can_write()).and_then(|m| Some(Mapped::of(&store::model_mapping(&w, m)?, Some(m.updated_at.clone()).filter(|s| !s.is_empty()))));
        let movie = crate::mapping::MOVIE_PLATFORMS.contains(&w.platform.as_str()) || mapping.as_ref().is_some_and(|m| m.kind == Kind::Movie);
        let eps = if movie { Some(1) } else { w.eps };
        let local_watched = store::watched_episodes(db, w.id)?;
        let events = store::events(db, w.id)?;
        let time = |e: &crate::model::LocalEvent| e.at.as_deref().and_then(|a| DateTime::parse_from_rfc3339(a).ok()).map(|t| t.to_utc());
        let mut local_at = BTreeMap::new();
        for e in &events {
            if next_state(EpisodeState::None, e.event) == EpisodeState::Watched {
                if let Some(t) = time(e) {
                    local_at.entry(e.ep).or_insert(t);
                }
            }
        }
        let last_local_at = events.iter().filter(|e| matches!(e.event, crate::model::EpisodeEvent::Progress(_) | crate::model::EpisodeEvent::MarkWatched)).filter_map(time).max();
        out.push(ShelfWork {
            id: w.id,
            title: if w.name_cn.is_empty() { w.name.clone() } else { w.name_cn.clone() },
            shelf: w.shelf,
            eps,
            mapping,
            mapping_status,
            local_watched,
            local_at,
            last_local_at,
        });
    }
    Ok(out)
}

// ------------------------------------------------------------ resume points

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResumeSource {
    File { file_id: i64 },
    Cache { item_id: i64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumeRow {
    pub work_id: Option<i64>,
    pub title: String,
    pub episode: Option<u32>,
    pub position_sec: f64,
    pub duration_sec: Option<f64>,
    pub percent: f64,
    pub updated_at: String,
    pub source: ResumeSource,
}

fn resume_row(r: &rusqlite::Row<'_>, source: impl FnOnce(i64) -> ResumeSource) -> rusqlite::Result<ResumeRow> {
    let name: Option<String> = r.get(7)?;
    let name_cn: Option<String> = r.get(8)?;
    let path: String = r.get(9)?;
    Ok(ResumeRow {
        work_id: r.get(6)?,
        title: title_of(name, name_cn, &path),
        episode: r.get(5)?,
        position_sec: r.get(1)?,
        duration_sec: r.get(2)?,
        percent: r.get(3)?,
        updated_at: r.get(4)?,
        source: source(r.get(0)?),
    })
}

/// The plays stopped part-way (between [`RESUME_MIN_PERCENT`] and the
/// watched threshold), newest first, one per work and episode, at most
/// `limit`: local files and cached episodes.
pub fn resume_points(db: &Db, limit: usize) -> Result<Vec<ResumeRow>> {
    let mut rows: Vec<ResumeRow> = vec![];
    let mut st = db.conn.prepare(
        "SELECT p.file_id, p.position_sec, p.duration_sec, p.percent, p.updated_at, f.episode, fo.work_id, w.name, w.name_cn, f.path
         FROM playback p JOIN files f ON f.id = p.file_id JOIN folders fo ON fo.id = f.folder_id LEFT JOIN works w ON w.id = fo.work_id
         WHERE p.percent IS NOT NULL AND p.percent >= ?1 AND p.percent < ?2",
    )?;
    let files = st.query_map(params![RESUME_MIN_PERCENT, WATCHED_THRESHOLD as f64], |r| resume_row(r, |file_id| ResumeSource::File { file_id }))?;
    rows.extend(files.collect::<rusqlite::Result<Vec<_>>>()?);
    let mut st = db.conn.prepare(
        "SELECT i.id, i.position_sec, i.duration_sec, i.percent, i.updated_at, i.episode, i.work_id, w.name, w.name_cn, COALESCE(i.file_name, i.title)
         FROM bt_items i LEFT JOIN works w ON w.id = i.work_id
         WHERE i.percent IS NOT NULL AND i.percent >= ?1 AND i.percent < ?2 AND i.position_sec IS NOT NULL",
    )?;
    let items = st.query_map(params![RESUME_MIN_PERCENT, WATCHED_THRESHOLD as f64], |r| resume_row(r, |item_id| ResumeSource::Cache { item_id }))?;
    rows.extend(items.collect::<rusqlite::Result<Vec<_>>>()?);
    rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let mut seen = HashSet::new();
    rows.retain(|r| match (r.work_id, r.episode) {
        (Some(w), Some(e)) => seen.insert((w, e)),
        _ => true,
    });
    rows.truncate(limit);
    Ok(rows)
}

fn title_of(name: Option<String>, name_cn: Option<String>, path: &str) -> String {
    match (name_cn.filter(|s| !s.is_empty()), name.filter(|s| !s.is_empty())) {
        (Some(cn), _) => cn,
        (None, Some(n)) => n,
        (None, None) => std::path::Path::new(path).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string()),
    }
}

// ------------------------------------------------------------ the dashboard

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Counter {
    /// distinct episodes with a play in the range
    pub distinct: u32,
    /// plays in the range of an episode or movie seen before
    pub rewatches: u32,
    /// distinct movies with a play in the range
    pub movies: u32,
    /// the same count over the previous period (None for 全部)
    pub previous: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bar {
    /// the bucket's first day (local), ISO date
    pub start: String,
    pub label: String,
    pub count: u32,
    /// up to [`BAR_DETAIL_LIMIT`] "title S1E3" lines, newest last
    pub items: Vec<String>,
}

/// A work watched on a day, and how many of its episodes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayWork {
    /// None: a Trakt play of something not on the shelf
    pub work_id: Option<i64>,
    pub title: String,
    pub episodes: u32,
}

/// One local day of the home page's timeline.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayRow {
    /// ISO date
    pub date: String,
    pub episodes: u32,
    /// the one watched last comes first
    pub works: Vec<DayWork>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProgressRow {
    pub work_id: i64,
    pub title: String,
    /// distinct episodes Trakt has (local-only ones for an unmapped work)
    pub watched: u32,
    pub total: Option<u32>,
    pub aired: Option<u32>,
    /// H8: aired episodes Trakt has no play of (the set difference, not a subtraction of counts)
    pub behind: Option<u32>,
    /// watched locally, not on Trakt yet, and the write rules can send it now
    pub pending: u32,
    /// H5: watched locally and writable one day, but Trakt's episode list
    /// does not have it yet (an airing season): waits for Trakt, not for 待確認寫入
    pub unlisted: u32,
    /// false: no usable mapping, the numbers are local and not in any total
    pub counted: bool,
    pub last_at: Option<DateTime<Utc>>,
    /// H8: when the aired list was read from Trakt (the page can say how old 落後 is)
    pub aired_as_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StalledRow {
    pub work_id: i64,
    pub title: String,
    pub watched: u32,
    pub total: Option<u32>,
    pub days: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ratings {
    /// how many ratings of 1 … 10 (index 0 is a rating of 1)
    pub counts: [u32; 10],
    pub total: u32,
    pub enough: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sync {
    /// "not_logged_in" | "never" | "ok"
    pub state: &'static str,
    pub fetched_at: Option<DateTime<Utc>>,
    /// history entries in the snapshot
    pub items: u32,
    pub skipped: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Dashboard {
    pub range: Range,
    pub scope: Scope,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub previous_label: Option<&'static str>,
    pub sync: Sync,
    pub episodes: Counter,
    /// works on the 在看 / 想看 shelves
    pub watching: u32,
    pub want: u32,
    /// mapped works whose last episode was first watched in the range
    pub finished: u32,
    pub finished_previous: Option<u32>,
    /// episodes watched locally and not on Trakt yet (mapped works)
    pub pending_sync: u32,
    /// 在看 works without a usable mapping (not 不同步)
    pub unmapped: u32,
    pub resume: Vec<ResumeRow>,
    pub bars: Vec<Bar>,
    /// the last [`TIMELINE_DAYS`] days up to today, whatever the range; oldest first
    pub days: Vec<DayRow>,
    pub progress: Vec<ProgressRow>,
    pub stalled: Vec<StalledRow>,
    pub ratings: Ratings,
}

/// Everything the dashboard is computed from.
pub struct Inputs<'a, Tz: TimeZone = FixedOffset> {
    pub snapshot: Option<&'a Snapshot>,
    pub works: &'a [ShelfWork],
    pub resume: Vec<ResumeRow>,
    pub now: DateTime<Tz>,
    pub logged_in: bool,
}

/// What a Trakt play of a mapped work maps to.
struct Hit {
    work: usize,
    episode: u32,
}

/// A rating identifies exactly the movie or season to search for a play.
/// Keep overlapping mappings in shelf order: all get progress, the first match labels the bar.
fn work_index(works: &[ShelfWork]) -> HashMap<RatingKey, Vec<usize>> {
    let mut index: HashMap<_, Vec<_>> = HashMap::new();
    for (i, w) in works.iter().enumerate() {
        if let Some(m) = &w.mapping {
            index.entry(m.rating_key()).or_default().push(i);
        }
    }
    index
}

fn hits(works: &[ShelfWork], index: &HashMap<RatingKey, Vec<usize>>, key: &ItemKey) -> Vec<Hit> {
    let target = match *key {
        ItemKey::Movie { movie } => RatingKey::Movie { movie },
        ItemKey::Episode { show, season, .. } => RatingKey::Season { show, season },
    };
    index
        .get(&target)
        .into_iter()
        .flatten()
        .filter_map(|&i| {
            let w = &works[i];
            w.mapping.as_ref()?.episode_of(key, w.eps).map(|episode| Hit { work: i, episode })
        })
        .collect()
}

pub fn dashboard<Tz: TimeZone>(range: Range, scope: Scope, inp: Inputs<'_, Tz>) -> Dashboard {
    let now_utc = inp.now.to_utc();
    let bounds = range.bounds(inp.now.clone());
    let previous = range.previous(inp.now.clone());
    let history = inp.snapshot.map(|s| s.history.as_slice()).unwrap_or_default();
    let index = work_index(inp.works);

    // the plays in scope, oldest first (ties by id), with the works and episodes a shelf play is of
    let mut plays: Vec<(&HistoryItem, Vec<Hit>)> = history
        .iter()
        .filter_map(|h| {
            let hits = hits(inp.works, &index, &h.key);
            match scope {
                Scope::Shelf if hits.is_empty() => None,
                _ => Some((h, hits)),
            }
        })
        .collect();
    plays.sort_by_key(|(h, _)| (h.watched_at, h.id));

    // counts over a period
    let count = |b: Option<(DateTime<Utc>, DateTime<Utc>)>| -> Counter {
        let mut seen: HashSet<&ItemKey> = HashSet::new();
        let mut episodes = HashSet::new();
        let mut movies = HashSet::new();
        let mut rewatches = 0;
        for (h, _) in &plays {
            let first = seen.insert(&h.key);
            if !within(h.watched_at, b) {
                continue;
            }
            if !first {
                rewatches += 1;
            }
            match h.key {
                ItemKey::Episode { .. } => episodes.insert(&h.key),
                ItemKey::Movie { .. } => movies.insert(&h.key),
            };
        }
        Counter { distinct: episodes.len() as u32, rewatches, movies: movies.len() as u32, previous: None }
    };
    let mut episodes = count(bounds);
    episodes.previous = previous.map(|p| count(Some(p)).distinct);

    // Both scopes retain every matched play, even outside the requested range.
    // Oldest first gives the first play of each episode and the last activity of every matching work.
    let mut first_play: Vec<BTreeMap<u32, DateTime<Utc>>> = vec![BTreeMap::new(); inp.works.len()];
    let mut last_play: Vec<Option<DateTime<Utc>>> = vec![None; inp.works.len()];
    for (h, hits) in &plays {
        for x in hits {
            first_play[x.work].entry(x.episode).or_insert(h.watched_at);
            last_play[x.work] = Some(h.watched_at);
        }
    }
    // 追完: every episode the write rules can ever put on Trakt (H5: specials cut by E2 or the
    // target are not waited for) has a play, the last of them first seen in the range
    let finished_at = |i: usize| -> Option<DateTime<Utc>> {
        let w = &inp.works[i];
        let n = w.mapping.as_ref()?.unit_len(w.eps)?;
        (1..=n).map(|e| first_play[i].get(&e).copied()).collect::<Option<Vec<_>>>()?.into_iter().max()
    };
    let finished_in = |b: Option<(DateTime<Utc>, DateTime<Utc>)>| (0..inp.works.len()).filter(|i| finished_at(*i).is_some_and(|t| within(t, b))).count() as u32;

    let mut pending_sync = 0;
    let mut progress = vec![];
    let mut stalled = vec![];
    for (i, w) in inp.works.iter().enumerate() {
        let on_trakt: BTreeSet<u32> = first_play[i].keys().copied().collect();
        // 待同步 (H5): watched locally, not on Trakt, and the write rules would send it today; one Trakt
        // has not listed yet waits for Trakt (unlisted); a special the rules skip for good is nowhere
        let (pending, unlisted) = match &w.mapping {
            Some(m) => {
                let local_only = w.local_watched.difference(&on_trakt);
                let (now, later): (Vec<&u32>, Vec<&u32>) = local_only.filter(|e| m.can_ever_write(**e, w.eps)).partition(|e| m.can_write_now(**e, w.eps));
                (now.len() as u32, later.len() as u32)
            }
            None => (0, 0),
        };
        pending_sync += pending;
        if w.shelf != Some(Shelf::Watching) {
            continue;
        }
        let last_at = [last_play[i], w.last_local_at].into_iter().flatten().max();
        let counted = w.mapping.is_some();
        let watched = if counted { on_trakt.len() as u32 } else { w.local_watched.len() as u32 };
        // 落後 (H8): the aired episodes Trakt has no play of — a set difference, so a play of an
        // episode outside the aired list (the list is older than the play) never hides an unwatched one
        let aired_set = w.mapping.as_ref().and_then(|m| m.aired_episodes(w.eps));
        let aired = aired_set.as_ref().map(|a| a.len() as u32);
        let behind = aired_set.as_ref().map(|a| a.difference(&on_trakt).count() as u32);
        progress.push(ProgressRow {
            work_id: w.id,
            title: w.title.clone(),
            watched,
            total: w.eps,
            aired,
            behind,
            pending,
            unlisted,
            counted,
            last_at,
            aired_as_of: w.mapping.as_ref().and_then(|m| m.aired_as_of.clone()),
        });
        // 停滯 (3b fix 2, H5): a work that counts as 追完 — every episode the write rules can ever put on
        // Trakt has a play, the planner's cut (`Mapping::unit_cut`), the same rule as `finished_at` —
        // is done, whatever its raw Bangumi count says (13 episodes whose Trakt season has 12: done
        // at 12); a work without a usable mapping goes by its local count
        let done = match &w.mapping {
            Some(_) => finished_at(i).is_some(),
            None => w.eps.is_some_and(|n| watched >= n),
        };
        if let Some(t) = last_at {
            let days = (now_utc - t).num_days();
            if !done && days >= STALL_DAYS {
                stalled.push(StalledRow { work_id: w.id, title: w.title.clone(), watched, total: w.eps, days });
            }
        }
    }
    progress.sort_by(|a, b| b.last_at.cmp(&a.last_at).then_with(|| a.title.cmp(&b.title)));
    stalled.sort_by(|a, b| b.days.cmp(&a.days).then_with(|| a.title.cmp(&b.title)));

    // the bars: the plays in the range, bucketed in the owner's zone
    let labelled: Vec<(DateTime<Utc>, String)> = plays
        .iter()
        .filter(|(h, _)| within(h.watched_at, bounds))
        .map(|(h, x)| {
            // a play two works share (H4) is labelled by the first of them; it is one play in the bar
            let label = match (&h.key, x.first()) {
                (_, Some(x)) if inp.works[x.work].mapping.as_ref().is_some_and(|m| m.kind == Kind::Movie) => format!("{}（電影）", inp.works[x.work].title),
                (_, Some(x)) => format!("{} 第 {} 集", inp.works[x.work].title, x.episode),
                (ItemKey::Episode { season, number, .. }, None) => format!("{} S{season}E{number}", h.title),
                (ItemKey::Movie { .. }, None) => format!("{}（電影）", h.title),
            };
            (h.watched_at, label)
        })
        .collect();
    // the timeline: Trakt's plays, plus what was watched here and is not on Trakt yet
    let mut watched: Vec<Watched> = plays
        .iter()
        .map(|(h, x)| match x.first() {
            Some(x) => Watched { at: h.watched_at, work_id: Some(inp.works[x.work].id), title: &inp.works[x.work].title, item: Ok(x.episode) },
            None => Watched { at: h.watched_at, work_id: None, title: &h.title, item: Err(&h.key) },
        })
        .collect();
    for (i, w) in inp.works.iter().enumerate() {
        watched.extend(w.local_at.iter().filter(|(e, _)| !first_play[i].contains_key(e)).map(|(e, t)| Watched { at: *t, work_id: Some(w.id), title: &w.title, item: Ok(*e) }));
    }
    let days = days(inp.now.clone(), watched);
    let bars = bars(range, inp.now, &labelled);

    // the ratings in scope and in the range
    let mut counts = [0u32; 10];
    for r in inp.snapshot.map(|s| s.ratings.as_slice()).unwrap_or_default() {
        let in_scope = match scope {
            Scope::AllTrakt => true,
            Scope::Shelf => index.contains_key(&r.key),
        };
        if in_scope && within(r.rated_at, bounds) && (1..=10).contains(&r.rating) {
            counts[r.rating as usize - 1] += 1;
        }
    }
    let total: u32 = counts.iter().sum();

    Dashboard {
        range,
        scope,
        since: bounds.map(|b| b.0),
        until: bounds.map(|b| b.1),
        previous_label: range.previous_label(),
        sync: Sync {
            state: if !inp.logged_in {
                "not_logged_in"
            } else if inp.snapshot.is_none() {
                "never"
            } else {
                "ok"
            },
            fetched_at: inp.snapshot.map(|s| s.fetched_at),
            items: history.len() as u32,
            skipped: inp.snapshot.map(|s| s.skipped).unwrap_or(0),
        },
        episodes,
        watching: inp.works.iter().filter(|w| w.shelf == Some(Shelf::Watching)).count() as u32,
        want: inp.works.iter().filter(|w| w.shelf == Some(Shelf::Want)).count() as u32,
        finished: finished_in(bounds),
        finished_previous: previous.map(|p| finished_in(Some(p))),
        pending_sync,
        unmapped: inp.works.iter().filter(|w| w.shelf == Some(Shelf::Watching) && w.mapping.is_none() && !w.skipped()).count() as u32,
        resume: inp.resume,
        bars,
        days,
        progress,
        stalled,
        ratings: Ratings { counts, total, enough: total as usize >= RATINGS_ENOUGH },
    }
}

/// One episode (or movie) watched, for the timeline.
struct Watched<'a> {
    at: DateTime<Utc>,
    work_id: Option<i64>,
    title: &'a str,
    /// the work's own episode, or what Trakt calls it when it is not on the shelf
    item: Result<u32, &'a ItemKey>,
}

/// Whose episode it is: two works off the shelf may share a title.
#[derive(PartialEq)]
enum Whose {
    Work(Option<i64>),
    Show(u64),
    Movie(u64),
}

impl Watched<'_> {
    fn whose(&self) -> Whose {
        match self.item {
            Ok(_) => Whose::Work(self.work_id),
            Err(ItemKey::Episode { show, .. }) => Whose::Show(*show),
            Err(ItemKey::Movie { movie }) => Whose::Movie(*movie),
        }
    }
}

/// The last [`TIMELINE_DAYS`] local days, empty ones too. An episode counts
/// once a day, however often it was played.
fn days<Tz: TimeZone>(now: DateTime<Tz>, watched: Vec<Watched<'_>>) -> Vec<DayRow> {
    let first = now.date_naive() - Duration::days(TIMELINE_DAYS - 1);
    let zone = now.timezone();
    let mut by_day: Vec<Vec<Watched<'_>>> = (0..TIMELINE_DAYS).map(|_| vec![]).collect();
    for w in watched {
        let day = (w.at.with_timezone(&zone).date_naive() - first).num_days();
        if let Some(list) = usize::try_from(day).ok().and_then(|i| by_day.get_mut(i)) {
            list.push(w);
        }
    }
    by_day
        .into_iter()
        .zip(0..)
        .map(|(mut list, i)| {
            list.sort_by_key(|w| std::cmp::Reverse(w.at));
            let mut seen = HashSet::new();
            let mut works: Vec<(Whose, DayWork)> = vec![];
            for w in &list {
                if !seen.insert((w.work_id, w.item)) {
                    continue;
                }
                match works.iter_mut().find(|(whose, _)| *whose == w.whose()) {
                    Some((_, x)) => x.episodes += 1,
                    None => works.push((w.whose(), DayWork { work_id: w.work_id, title: w.title.to_string(), episodes: 1 })),
                }
            }
            DayRow { date: (first + Duration::days(i)).to_string(), episodes: seen.len() as u32, works: works.into_iter().map(|(_, w)| w).collect() }
        })
        .collect()
}

/// Bucket boundaries of a range, in the owner's zone: days of the week,
/// weeks of the season, months of the year, years of everything (from the
/// first play to now). Every bucket is listed, empty ones too.
pub fn bars<Tz: TimeZone>(range: Range, now: DateTime<Tz>, plays: &[(DateTime<Utc>, String)]) -> Vec<Bar> {
    let today = now.date_naive();
    let zone = now.timezone();
    let (starts, label): (Vec<NaiveDate>, fn(NaiveDate) -> String) = match range {
        Range::Week => {
            let (a, _) = range.days(today).unwrap();
            ((0..7).map(|d| a + Duration::days(d)).collect(), |d| format!("{}/{}", d.month(), d.day()))
        }
        Range::Season => {
            let (a, b) = range.days(today).unwrap();
            let mut v = vec![];
            let mut d = a;
            while d < b {
                v.push(d);
                d += Duration::days(7);
            }
            (v, |d| format!("{}/{}", d.month(), d.day()))
        }
        Range::Year => ((0..12).map(|m| NaiveDate::from_ymd_opt(today.year(), m + 1, 1).unwrap()).collect(), |d| format!("{} 月", d.month())),
        Range::All => {
            let first = plays.iter().map(|(t, _)| t.with_timezone(&zone).year()).min().unwrap_or(today.year());
            ((first..=today.year()).map(|y| NaiveDate::from_ymd_opt(y, 1, 1).unwrap()).collect(), |d| format!("{}", d.year()))
        }
    };
    let mut out: Vec<Bar> = starts.iter().map(|d| Bar { start: d.to_string(), label: label(*d), count: 0, items: vec![] }).collect();
    let mut sorted: Vec<&(DateTime<Utc>, String)> = plays.iter().collect();
    sorted.sort_by_key(|(t, _)| *t);
    for (t, name) in sorted {
        let local = t.with_timezone(&zone).date_naive();
        // the last bucket starting on or before the play's day
        let Some(i) = starts.iter().rposition(|s| *s <= local) else { continue };
        out[i].count += 1;
        if out[i].items.len() < BAR_DETAIL_LIMIT {
            out[i].items.push(name.clone());
        }
    }
    out
}

/// The website's statistics page for the member button. Whether the owner
/// is a member — and so sees the button — is member mode's call (phase 3c:
/// logged in and `/me` confirmed whose the token is; the app crate's
/// `member_cmds::is_member`), not a bare token's.
pub fn moviehub_url(site_base: &str) -> String {
    format!("{}/moviehub", site_base.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Method, Recorder};
    use crate::store::{MappingRow, NewWork};
    use crate::trakt::logged_in_client;
    use serde_json::json;
    use std::sync::Arc;

    /// Taipei time (the owner's zone, UTC+8).
    fn tpe() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().to_utc()
    }

    /// 2026-11-29 21:30 Taipei.
    fn now() -> DateTime<FixedOffset> {
        at("2026-11-29T13:30:00Z").with_timezone(&tpe())
    }

    fn ep(id: u64, show: u64, season: u32, number: u32, when: &str) -> HistoryItem {
        HistoryItem { id, watched_at: at(when), key: ItemKey::Episode { show, season, number }, title: format!("show{show}") }
    }

    fn movie(id: u64, movie: u64, when: &str) -> HistoryItem {
        HistoryItem { id, watched_at: at(when), key: ItemKey::Movie { movie }, title: format!("movie{movie}") }
    }

    fn snapshot(history: Vec<HistoryItem>, ratings: Vec<RatingItem>) -> Snapshot {
        Snapshot { account: "u1".into(), fetched_at: at("2026-11-29T13:00:00Z"), activities: Activities::default(), history, ratings, skipped: 0 }
    }

    /// A finished season with no cut (the planner would write every episode of the unit).
    fn mapped(trakt_id: u64, season: u32, episode_start: u32, aired: Option<Vec<u32>>) -> Mapped {
        Mapped {
            kind: Kind::Show,
            trakt_id,
            season,
            episode_start,
            aired: aired.map(|a| a.into_iter().collect()),
            keep: None,
            writable: true,
            finished_air: true,
            aired_as_of: None,
        }
    }

    #[test]
    fn episode_offsets_are_checked_in_both_directions() {
        let m = mapped(42, 1, u32::MAX, Some(vec![1, u32::MAX]));
        assert_eq!(m.bangumi_episode(u32::MAX, None), Some(1));
        assert_eq!(m.bangumi_episode(1, None), None);
        assert!(m.can_write_now(1, None));
        assert!(!m.can_ever_write(3, None));
        assert!(!m.can_write_now(3, None));
    }

    fn mapped_movie(trakt_id: u64) -> Mapped {
        Mapped { kind: Kind::Movie, trakt_id, season: 1, episode_start: 1, aired: None, keep: None, writable: true, finished_air: true, aired_as_of: None }
    }

    fn work(id: i64, title: &str, shelf: Option<Shelf>, eps: Option<u32>, mapping: Option<Mapped>) -> ShelfWork {
        ShelfWork {
            id,
            title: title.into(),
            shelf,
            eps,
            mapping_status: mapping.as_ref().map(|_| MapStatus::Auto),
            mapping,
            local_watched: BTreeSet::new(),
            local_at: BTreeMap::new(),
            last_local_at: None,
        }
    }

    fn build(range: Range, scope: Scope, s: Option<&Snapshot>, works: &[ShelfWork]) -> Dashboard {
        dashboard(range, scope, Inputs { snapshot: s, works, resume: vec![], now: now(), logged_in: true })
    }

    // ---- the range

    #[test]
    fn winter_boundaries_and_plays_use_winter_time_even_in_summer() {
        use chrono::{LocalResult, NaiveDateTime};

        // A deterministic seasonal offset, independent of the host zone.
        #[derive(Clone)]
        struct Seasonal;
        impl TimeZone for Seasonal {
            type Offset = FixedOffset;
            fn from_offset(_: &FixedOffset) -> Self {
                Self
            }
            fn offset_from_local_date(&self, d: &NaiveDate) -> LocalResult<FixedOffset> {
                LocalResult::Single(self.offset_from_utc_date(d))
            }
            fn offset_from_local_datetime(&self, t: &NaiveDateTime) -> LocalResult<FixedOffset> {
                self.offset_from_local_date(&t.date())
            }
            fn offset_from_utc_date(&self, d: &NaiveDate) -> FixedOffset {
                FixedOffset::west_opt(if (4..=10).contains(&d.month()) { 4 * 3600 } else { 5 * 3600 }).unwrap()
            }
            fn offset_from_utc_datetime(&self, t: &NaiveDateTime) -> FixedOffset {
                self.offset_from_utc_date(&t.date())
            }
        }
        let summer = at("2026-07-15T12:00:00Z").with_timezone(&Seasonal);
        let boundary = at("2026-01-01T05:00:00Z");
        assert_eq!(Range::Year.bounds(summer).unwrap().0, boundary);
        assert_eq!(Range::Year.previous(summer).unwrap().1, boundary);
        let plays = [(at("2026-01-01T04:30:00Z"), "A".into()), (boundary, "B".into())];
        let years = bars(Range::All, summer, &plays);
        assert_eq!(years[0].start, "2025-01-01");
        assert_eq!(years[0].count, 1);
        assert_eq!(years[1].count, 1);
    }

    /// 本季 is the anime quarter in the owner's zone: October 1 00:00 Taipei
    /// is 2026-09-30T16:00Z; a play one second before is last season's.
    #[test]
    fn the_season_is_the_quarter_in_the_owners_zone() {
        let (a, b) = Range::Season.bounds(now()).unwrap();
        assert_eq!(a, at("2026-09-30T16:00:00Z"));
        assert_eq!(b, at("2026-12-31T16:00:00Z"));
        let (pa, pb) = Range::Season.previous(now()).unwrap();
        assert_eq!((pa, pb), (at("2026-06-30T16:00:00Z"), a));
        // the week starts on Monday (2026-11-29 is a Sunday), the year on January 1
        assert_eq!(Range::Week.bounds(now()).unwrap(), (at("2026-11-22T16:00:00Z"), at("2026-11-29T16:00:00Z")));
        assert_eq!(Range::Year.bounds(now()).unwrap(), (at("2025-12-31T16:00:00Z"), at("2026-12-31T16:00:00Z")));
        assert_eq!(Range::Year.previous(now()).unwrap(), (at("2024-12-31T16:00:00Z"), at("2025-12-31T16:00:00Z")));
        assert_eq!(Range::All.bounds(now()), None);
        assert_eq!(Range::All.previous(now()), None);
        // a January date: the quarter and the previous one cross the year
        let jan = at("2026-01-15T00:00:00Z").with_timezone(&tpe());
        assert_eq!(Range::Season.bounds(jan).unwrap(), (at("2025-12-31T16:00:00Z"), at("2026-03-31T16:00:00Z")));
        assert_eq!(Range::Season.previous(jan).unwrap(), (at("2025-09-30T16:00:00Z"), at("2025-12-31T16:00:00Z")));
        // plays at the boundary
        let w = work(1, "A", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 1, None)));
        let s = snapshot(
            vec![
                ep(1, 42, 1, 1, "2026-09-30T15:59:59Z"),
                ep(2, 42, 1, 2, "2026-09-30T16:00:00Z"),
                ep(3, 42, 1, 3, "2026-12-31T15:59:59Z"),
                ep(4, 42, 1, 4, "2026-12-31T16:00:00Z"),
            ],
            vec![],
        );
        let d = build(Range::Season, Scope::Shelf, Some(&s), &[w]);
        assert_eq!(d.episodes.distinct, 2, "episodes 2 and 3 are this season's");
        assert_eq!(d.episodes.previous, Some(1), "episode 1 is last season's");
        assert_eq!((d.since, d.until), (Some(at("2026-09-30T16:00:00Z")), Some(at("2026-12-31T16:00:00Z"))));
        assert_eq!(d.previous_label, Some("上季"));
    }

    // ---- the counters

    /// The main number is distinct episodes; a rewatch is counted beside it;
    /// movies are apart; the previous period compares.
    #[test]
    fn distinct_episodes_with_rewatches_beside_and_movies_apart() {
        let w = work(1, "A", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 1, None)));
        let mut m = work(2, "M", Some(Shelf::Watched), Some(1), Some(mapped_movie(9)));
        m.mapping_status = Some(MapStatus::Manual);
        let s = snapshot(
            vec![
                ep(1, 42, 1, 1, "2026-10-05T12:00:00Z"),
                ep(2, 42, 1, 1, "2026-10-06T12:00:00Z"), // a rewatch of episode 1
                ep(3, 42, 1, 2, "2026-10-07T12:00:00Z"),
                ep(4, 42, 1, 2, "2026-08-01T12:00:00Z"), // episode 2 was first seen last season: the October play is a rewatch
                movie(5, 9, "2026-10-08T12:00:00Z"),
                movie(6, 9, "2026-11-08T12:00:00Z"),
                ep(7, 42, 1, 3, "2026-07-10T12:00:00Z"), // last season
            ],
            vec![],
        );
        let d = build(Range::Season, Scope::Shelf, Some(&s), &[w, m]);
        assert_eq!(d.episodes, Counter { distinct: 2, rewatches: 3, movies: 1, previous: Some(2) });
        // the bars hold every play of the range (rewatches too), week by week
        assert_eq!(d.bars.iter().map(|b| b.count).sum::<u32>(), 5, "the five plays of the season, rewatches included");
        assert_eq!(d.bars.len(), 14, "the quarter's weeks (Oct 1 to Dec 31, from each Thursday)");
        assert_eq!(d.bars[0].label, "10/1");
        assert_eq!(d.bars[0].items, vec!["A 第 1 集", "A 第 1 集", "A 第 2 集"]);
        assert_eq!(d.bars[1].items, vec!["M（電影）"], "a mapped movie is labelled as one");
        assert_eq!((d.bars[5].label.as_str(), d.bars[5].items.as_slice()), ("11/5", &["M（電影）".to_string()][..]));
    }

    /// The timeline is the last 14 local days whatever the range: a Trakt play and the local record of
    /// the same episode count once, one not on Trakt yet counts too, and a rewatch on a day adds nothing.
    #[test]
    fn the_timeline_joins_trakt_and_local_records_by_local_day() {
        let mut a = work(1, "A", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 1, None)));
        a.local_at = BTreeMap::from([(2, at("2026-11-20T02:00:00Z")), (3, at("2026-11-27T16:30:00Z"))]);
        let b = work(2, "B", Some(Shelf::Watching), Some(12), Some(mapped(50, 1, 1, None)));
        let s = snapshot(
            vec![
                ep(1, 42, 1, 2, "2026-11-27T15:59:00Z"), // 23:59 on the 27th in Taipei; on Trakt, so the local record of episode 2 is not used
                ep(2, 42, 1, 2, "2026-11-27T12:00:00Z"), // the same day again
                ep(3, 50, 1, 1, "2026-11-27T17:00:00Z"), // the 28th, after A's episode 3
                ep(4, 77, 1, 1, "2026-11-28T01:00:00Z"), // not on the shelf
                ep(5, 42, 1, 1, "2026-10-01T12:00:00Z"), // long ago
            ],
            vec![],
        );
        let d = build(Range::All, Scope::Shelf, Some(&s), &[a.clone(), b.clone()]);
        assert_eq!(d.days.len(), 14);
        assert_eq!(d.days[13].date, now().date_naive().to_string(), "today is last");
        let day = |d: &Dashboard, date: &str| d.days.iter().find(|x| x.date == date).cloned().unwrap();
        let of = |id, title: &str, episodes| DayWork { work_id: id, title: title.into(), episodes };
        assert_eq!(day(&d, "2026-11-20").episodes, 0);
        assert_eq!(day(&d, "2026-11-27"), DayRow { date: "2026-11-27".into(), episodes: 1, works: vec![of(Some(1), "A", 1)] });
        assert_eq!(day(&d, "2026-11-28"), DayRow { date: "2026-11-28".into(), episodes: 2, works: vec![of(Some(2), "B", 1), of(Some(1), "A", 1)] });
        let all = build(Range::Week, Scope::AllTrakt, Some(&s), &[a, b]);
        assert_eq!(day(&all, "2026-11-28").episodes, 3, "the whole history has the other show too");
        assert_eq!(day(&all, "2026-11-28").works[0].work_id, None);
    }

    /// Off the shelf only Trakt's id tells works apart: a remake has the same title.
    #[test]
    fn the_timeline_keeps_works_with_one_title_apart() {
        let plays = vec![movie(1, 9, "2026-11-28T01:00:00Z"), movie(2, 10, "2026-11-28T02:00:00Z"), ep(3, 9, 1, 1, "2026-11-28T03:00:00Z"), ep(4, 9, 1, 2, "2026-11-28T04:00:00Z")];
        let plays = plays.into_iter().map(|p| HistoryItem { title: "Same".into(), ..p }).collect();
        let d = build(Range::Week, Scope::AllTrakt, Some(&snapshot(plays, vec![])), &[]);
        let day = d.days.iter().find(|x| x.date == "2026-11-28").unwrap();
        assert_eq!(day.episodes, 4);
        assert_eq!(day.works.iter().map(|w| w.episodes).collect::<Vec<_>>(), [2, 1, 1]);
    }

    /// 全部 Trakt 歷史 counts plays of shows not on the shelf too; the shelf
    /// scope leaves them out; a Trakt play outside the unit (another season,
    /// an episode before `episode_start`) is not the work's.
    #[test]
    fn the_scope_switches_between_the_shelf_and_the_whole_history() {
        // season 2 of show 42 from Trakt episode 13 is this work's unit (12 episodes)
        let w = work(1, "A2", Some(Shelf::Watching), Some(12), Some(mapped(42, 2, 13, None)));
        let s = snapshot(
            vec![
                ep(1, 42, 2, 13, "2026-10-05T12:00:00Z"), // the work's episode 1
                ep(2, 42, 2, 12, "2026-10-05T12:00:00Z"), // before the unit: not the work's
                ep(3, 42, 2, 25, "2026-10-05T12:00:00Z"), // after the unit
                ep(4, 42, 1, 3, "2026-10-05T12:00:00Z"),  // another season
                ep(5, 77, 1, 1, "2026-10-06T12:00:00Z"),  // another show, not on the shelf
                movie(6, 5, "2026-10-06T12:00:00Z"),
            ],
            vec![],
        );
        let shelf = build(Range::Season, Scope::Shelf, Some(&s), std::slice::from_ref(&w));
        assert_eq!((shelf.episodes.distinct, shelf.episodes.movies), (1, 0));
        assert_eq!(shelf.bars.iter().flat_map(|b| b.items.clone()).collect::<Vec<_>>(), vec!["A2 第 1 集"]);
        let all = build(Range::Season, Scope::AllTrakt, Some(&s), std::slice::from_ref(&w));
        assert_eq!((all.episodes.distinct, all.episodes.movies), (5, 1));
        let items: Vec<String> = all.bars.iter().flat_map(|b| b.items.clone()).collect();
        assert!(
            items.contains(&"A2 第 1 集".to_string())
                && items.contains(&"show42 S2E12".to_string())
                && items.contains(&"show77 S1E1".to_string())
                && items.contains(&"movie5（電影）".to_string()),
            "{items:?}"
        );
        assert_eq!(all.progress.len(), 1, "progress stays the shelf's in both scopes");
        assert_eq!(all.progress[0].watched, 1);
    }

    #[test]
    fn overlapping_units_share_progress_and_count_each_play_and_rating_once() {
        let works = [
            work(1, "Earlier", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 1, None))),
            work(3, "Offset", Some(Shelf::Watching), Some(1), Some(mapped(42, 1, 13, None))),
            work(2, "Whole", Some(Shelf::Watching), None, Some(mapped(42, 1, 1, None))),
            work(4, "Film", Some(Shelf::Watching), Some(1), Some(mapped_movie(42))),
        ];
        let t = "2026-11-29T12:00:00Z";
        let rating = |key| RatingItem { key, rating: 8, rated_at: at(t), title: String::new() };
        let s = snapshot(
            vec![movie(2, 42, t), ep(1, 42, 1, 13, t)],
            vec![rating(RatingKey::Season { show: 42, season: 1 }), rating(RatingKey::Season { show: 42, season: 2 }), rating(RatingKey::Movie { movie: 42 })],
        );
        let d = build(Range::All, Scope::Shelf, Some(&s), &works);
        assert_eq!(d.bars[0].items, ["Offset 第 1 集", "Film（電影）"]);
        assert_eq!(d.finished, 2);
        assert_eq!(d.ratings.total, 2);
        assert_eq!(d.progress.iter().map(|p| (p.work_id, p.watched)).collect::<Vec<_>>(), [(4, 1), (3, 1), (2, 1), (1, 0)]);
    }

    // ---- 待同步

    /// An episode the app recorded as watched but Trakt does not have is in
    /// no number: it is the 待同步 count (overall and on the work's row).
    #[test]
    fn locally_watched_episodes_not_on_trakt_are_pending_and_not_counted() {
        let mut w = work(1, "A", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 1, Some((1..=6).collect()))));
        w.local_watched = [1, 2, 3, 4].into_iter().collect();
        w.last_local_at = Some(at("2026-11-28T12:00:00Z"));
        let s = snapshot(vec![ep(1, 42, 1, 1, "2026-10-05T12:00:00Z"), ep(2, 42, 1, 2, "2026-10-06T12:00:00Z")], vec![]);
        let d = build(Range::Season, Scope::Shelf, Some(&s), &[w.clone()]);
        assert_eq!(d.episodes.distinct, 2, "only what Trakt has");
        assert_eq!(d.pending_sync, 2, "episodes 3 and 4 wait");
        let p = &d.progress[0];
        assert_eq!((p.watched, p.total, p.aired, p.behind, p.pending, p.counted), (2, Some(12), Some(6), Some(4), 2, true));
        assert_eq!(p.last_at, Some(at("2026-11-28T12:00:00Z")), "the local mark is the newest activity");
        // once Trakt has them (the diff was written and the history read again) nothing waits
        let s2 = snapshot(
            vec![
                ep(1, 42, 1, 1, "2026-10-05T12:00:00Z"),
                ep(2, 42, 1, 2, "2026-10-06T12:00:00Z"),
                ep(3, 42, 1, 3, "2026-11-28T12:00:00Z"),
                ep(4, 42, 1, 4, "2026-11-28T12:30:00Z"),
            ],
            vec![],
        );
        let d2 = build(Range::Season, Scope::Shelf, Some(&s2), &[w]);
        assert_eq!((d2.episodes.distinct, d2.pending_sync, d2.progress[0].pending, d2.progress[0].behind), (4, 0, 0, Some(2)));
    }

    // ---- progress, 對照未定, finished, stalled

    /// A 在看 work without a usable mapping is listed with its local numbers
    /// and `counted: false`, counted as 待對照; 不同步 is not nagged about.
    #[test]
    fn unmapped_works_are_listed_but_not_counted() {
        let mut u = work(1, "U", Some(Shelf::Watching), Some(12), None);
        u.mapping_status = Some(MapStatus::Uncertain);
        u.local_watched = [1, 2, 3].into_iter().collect();
        let mut skip = work(2, "S", Some(Shelf::Watching), None, None);
        skip.mapping_status = Some(MapStatus::Skip);
        let none = work(3, "N", Some(Shelf::Watching), Some(10), None);
        let want = work(4, "W", Some(Shelf::Want), Some(10), None);
        let d = build(Range::Season, Scope::Shelf, Some(&snapshot(vec![], vec![])), &[u, skip, none, want]);
        assert_eq!(d.unmapped, 2, "U and N; S is 不同步");
        assert_eq!((d.watching, d.want), (3, 1));
        let u = d.progress.iter().find(|p| p.title == "U").unwrap();
        assert_eq!((u.watched, u.counted, u.pending, u.aired), (3, false, 0, None));
        assert_eq!(d.episodes.distinct, 0, "local-only numbers reach no total");
        assert_eq!(d.pending_sync, 0, "an unmapped work has nothing it could sync");
    }

    /// 追完: every episode of a mapped work first watched, the last of them
    /// in the range; the previous period compares.
    #[test]
    fn finished_works_are_those_whose_last_episode_was_first_watched_in_the_range() {
        let a = work(1, "A", Some(Shelf::Watched), Some(2), Some(mapped(42, 1, 1, None)));
        let b = work(2, "B", Some(Shelf::Watched), Some(2), Some(mapped(43, 1, 1, None)));
        let c = work(3, "C", Some(Shelf::Watching), Some(3), Some(mapped(44, 1, 1, None)));
        let s = snapshot(
            vec![
                ep(1, 42, 1, 1, "2026-10-01T00:00:00Z"),
                ep(2, 42, 1, 2, "2026-10-02T00:00:00Z"), // A finished this season
                ep(3, 43, 1, 1, "2026-07-01T00:00:00Z"),
                ep(4, 43, 1, 2, "2026-08-01T00:00:00Z"), // B finished last season
                ep(5, 43, 1, 2, "2026-10-09T00:00:00Z"), // a rewatch does not finish B again
                ep(6, 44, 1, 1, "2026-10-01T00:00:00Z"),
                ep(7, 44, 1, 2, "2026-10-01T00:00:00Z"), // C: 2 of 3
            ],
            vec![],
        );
        let d = build(Range::Season, Scope::Shelf, Some(&s), &[a, b, c]);
        assert_eq!((d.finished, d.finished_previous), (1, Some(1)));
        let all = build(Range::All, Scope::Shelf, Some(&s), &[]);
        assert_eq!((all.finished, all.finished_previous, all.previous_label), (0, None, None));
    }

    /// 停滯: a 在看 work with no play for 14 days, not finished; one never
    /// played is not listed (nothing to be stalled from).
    #[test]
    fn stalled_works_have_no_play_for_two_weeks() {
        let a = work(1, "A", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 1, None)));
        let b = work(2, "B", Some(Shelf::Watching), Some(12), Some(mapped(43, 1, 1, None)));
        let mut c = work(3, "C", Some(Shelf::Watching), Some(2), Some(mapped(44, 1, 1, None)));
        c.local_watched = [1, 2].into_iter().collect();
        let never = work(4, "N", Some(Shelf::Watching), Some(12), Some(mapped(45, 1, 1, None)));
        let s = snapshot(
            vec![
                ep(1, 42, 1, 5, "2026-11-01T12:00:00Z"), // 28 days ago
                ep(2, 43, 1, 1, "2026-11-20T12:00:00Z"), // 9 days ago
                ep(3, 44, 1, 1, "2026-10-01T12:00:00Z"),
                ep(4, 44, 1, 2, "2026-10-02T12:00:00Z"), // finished long ago: not stalled
            ],
            vec![],
        );
        let d = build(Range::Season, Scope::Shelf, Some(&s), &[a, b, c, never]);
        assert_eq!(d.stalled.len(), 1, "{:?}", d.stalled);
        assert_eq!((d.stalled[0].title.as_str(), d.stalled[0].watched, d.stalled[0].total, d.stalled[0].days), ("A", 1, Some(12), 28));
        // the progress list is newest activity first, never-played last
        assert_eq!(d.progress.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), vec!["B", "A", "C", "N"]);
    }

    // ---- ratings

    /// Season and movie ratings of the scope, by `rated_at` in the range;
    /// fewer than 3 is "資料還不夠".
    #[test]
    fn ratings_distribution_by_rated_at_in_scope() {
        let w = work(1, "A", Some(Shelf::Watched), Some(12), Some(mapped(42, 1, 1, None)));
        let r = |show: u64, season: u32, rating: u8, when: &str| RatingItem { key: RatingKey::Season { show, season }, rating, rated_at: at(when), title: "x".into() };
        let s = snapshot(
            vec![],
            vec![
                r(42, 1, 8, "2026-10-10T00:00:00Z"),
                r(42, 2, 7, "2026-10-10T00:00:00Z"), // another season of the show: not this work's
                r(99, 1, 9, "2026-10-11T00:00:00Z"), // not on the shelf
                r(42, 1, 6, "2026-07-01T00:00:00Z"), // last season (Trakt lists one rating per season; two here only to test the range)
                RatingItem { key: RatingKey::Movie { movie: 5 }, rating: 10, rated_at: at("2026-10-12T00:00:00Z"), title: "m".into() },
            ],
        );
        let shelf = build(Range::Season, Scope::Shelf, Some(&s), std::slice::from_ref(&w));
        assert_eq!((shelf.ratings.total, shelf.ratings.enough), (1, false));
        assert_eq!(shelf.ratings.counts[7], 1);
        let all = build(Range::Season, Scope::AllTrakt, Some(&s), std::slice::from_ref(&w));
        assert_eq!((all.ratings.total, all.ratings.enough), (4, true));
        assert_eq!((all.ratings.counts[6], all.ratings.counts[7], all.ratings.counts[8], all.ratings.counts[9]), (1, 1, 1, 1));
        let every = build(Range::All, Scope::AllTrakt, Some(&s), &[]);
        assert_eq!(every.ratings.total, 5);
    }

    // ---- nothing

    /// No snapshot yet (never synced), or not logged in: zeros, the state
    /// says why, the shelf's local numbers still show.
    #[test]
    fn without_data_the_numbers_are_zero_and_the_state_says_why() {
        let mut w = work(1, "A", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 1, None)));
        w.local_watched = [1].into_iter().collect();
        let d = build(Range::Season, Scope::Shelf, None, std::slice::from_ref(&w));
        assert_eq!(d.sync.state, "never");
        assert_eq!(d.episodes, Counter { distinct: 0, rewatches: 0, movies: 0, previous: Some(0) });
        assert_eq!((d.finished, d.pending_sync, d.stalled.len(), d.ratings.total), (0, 1, 0, 0));
        assert_eq!(d.bars.iter().map(|b| b.count).sum::<u32>(), 0);
        assert_eq!(d.progress[0].watched, 0, "Trakt has nothing; the local episode waits");
        let out = dashboard(Range::Season, Scope::Shelf, Inputs { snapshot: None, works: &[w], resume: vec![], now: now(), logged_in: false });
        assert_eq!(out.sync.state, "not_logged_in");
        let empty = build(Range::All, Scope::AllTrakt, Some(&snapshot(vec![], vec![])), &[]);
        assert_eq!(empty.sync.state, "ok");
        assert_eq!(empty.bars.len(), 1, "全部 with no play: this year's bar alone");
        assert_eq!(empty.bars[0].label, "2026");
    }

    // ---- bars

    #[test]
    fn bars_are_bucketed_in_the_owners_zone() {
        // 2026-11-29 23:30 Taipei is 15:30Z on the 29th; 2026-11-30 00:30 Taipei is 16:30Z on the 29th: the next day's bar
        let plays = vec![(at("2026-11-29T15:30:00Z"), "a".to_string()), (at("2026-11-29T16:30:00Z"), "b".to_string())];
        let late = at("2026-11-30T01:00:00Z").with_timezone(&tpe()); // Monday Nov 30, 09:00 Taipei
        let week = bars(Range::Week, late, &plays);
        assert_eq!(week.len(), 7);
        assert_eq!(week[0].label, "11/30");
        assert_eq!(week[0].count, 1, "b is Monday's; a is last week's and in no bar");
        let year = bars(Range::Year, now(), &plays);
        assert_eq!(year.len(), 12);
        assert_eq!((year[10].label.as_str(), year[10].count), ("11 月", 2));
        let all = bars(Range::All, now(), &[(at("2024-03-01T00:00:00Z"), "old".into())]);
        assert_eq!(all.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), vec!["2024", "2025", "2026"]);
        assert_eq!(all[0].count, 1);
    }

    // ---- parsing Trakt

    #[test]
    fn trakt_history_and_ratings_are_parsed_and_odd_entries_skipped() {
        let (h, skipped) = parse_history(&[
            json!({"id": 1, "watched_at": "2026-10-05T12:00:00.000Z", "action": "watch", "type": "episode", "episode": {"season": 1, "number": 3, "title": "t"}, "show": {"title": "Show", "ids": {"trakt": 42}}}),
            json!({"id": 2, "watched_at": "2026-10-06T12:00:00.000Z", "type": "movie", "movie": {"title": "Film", "ids": {"trakt": 9}}}),
            json!({"id": 3, "watched_at": "2026-10-06T12:00:00.000Z", "type": "episode", "episode": {"season": 1}, "show": {"ids": {"trakt": 42}}}),
            json!({"id": 4, "watched_at": "not a date", "type": "movie", "movie": {"ids": {"trakt": 9}}}),
            json!({"id": 5, "watched_at": "2026-10-06T12:00:00.000Z", "type": "season"}),
        ]);
        assert_eq!(h.len(), 2);
        assert_eq!(skipped, 3);
        assert_eq!(h[0], HistoryItem { id: 1, watched_at: at("2026-10-05T12:00:00Z"), key: ItemKey::Episode { show: 42, season: 1, number: 3 }, title: "Show".into() });
        assert_eq!(h[1].key, ItemKey::Movie { movie: 9 });
        let r = parse_ratings(&[json!({"rating": 8, "rated_at": "2026-10-05T12:00:00Z", "show": {"title": "S", "ids": {"trakt": 42}}, "season": {"number": 2}})], Kind::Show);
        assert_eq!(r[0], RatingItem { key: RatingKey::Season { show: 42, season: 2 }, rating: 8, rated_at: at("2026-10-05T12:00:00Z"), title: "S".into() });
        let m = parse_ratings(&[json!({"rating": 7, "rated_at": "2026-10-05T12:00:00Z", "movie": {"title": "M", "ids": {"trakt": 9}}})], Kind::Movie);
        assert_eq!(m[0].key, RatingKey::Movie { movie: 9 });
        let a = parse_activities(&json!({"episodes": {"watched_at": "e"}, "movies": {"watched_at": "m", "rated_at": "mr"}, "seasons": {"rated_at": "sr"}}));
        assert_eq!(
            a,
            Activities { episodes_watched_at: Some("e".into()), movies_watched_at: Some("m".into()), seasons_rated_at: Some("sr".into()), movies_rated_at: Some("mr".into()) }
        );
        // the snapshot survives the cache (JSON) unchanged
        let s = snapshot(h, r);
        let back: Snapshot = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    // ---- refresh: cache, throttle, read-only

    /// A stand-in Trakt: `last_activities` as given, two pages of history,
    /// the ratings lists; counts the requests.
    fn stand_in(acts: Arc<std::sync::Mutex<String>>) -> Arc<Recorder> {
        Arc::new(Recorder::new(move |r| {
            let path = r.url.trim_start_matches("https://api.trakt.tv");
            if path.starts_with("/sync/last_activities") {
                let a = acts.lock().unwrap().clone();
                return json_response(200, json!({"episodes": {"watched_at": a}, "movies": {"watched_at": "m"}, "seasons": {"rated_at": "s"}}));
            }
            if path.starts_with("/sync/history/episodes") {
                // two pages of episodes
                let page2 = path.contains("page=2");
                let body = if page2 {
                    json!([{"id": 3, "watched_at": "2026-10-07T12:00:00Z", "type": "episode", "episode": {"season": 1, "number": 2}, "show": {"title": "S", "ids": {"trakt": 42}}}])
                } else {
                    json!([{"id": 1, "watched_at": "2026-10-05T12:00:00Z", "type": "episode", "episode": {"season": 1, "number": 1}, "show": {"title": "S", "ids": {"trakt": 42}}}])
                };
                let mut resp = json_response(200, body);
                resp.headers.push(("X-Pagination-Page-Count".into(), "2".into()));
                return resp;
            }
            if path.starts_with("/sync/history/movies") {
                return json_response(200, json!([{"id": 2, "watched_at": "2026-10-06T12:00:00Z", "type": "movie", "movie": {"title": "F", "ids": {"trakt": 9}}}]));
            }
            if path.starts_with("/sync/ratings/seasons") {
                return json_response(200, json!([{"rating": 8, "rated_at": "2026-10-05T12:00:00Z", "show": {"ids": {"trakt": 42}}, "season": {"number": 1}}]));
            }
            json_response(200, json!([]))
        }))
    }

    #[test]
    fn refresh_reads_once_caches_and_throttles_and_never_writes() {
        let db = Db::open_in_memory().unwrap();
        let acts = Arc::new(std::sync::Mutex::new("a1".to_string()));
        let http = stand_in(acts.clone());
        let t = logged_in_client(http.clone());
        let now = at("2026-11-29T13:00:00Z");
        // not logged in to an account: nothing asked
        assert_eq!(refresh(&db, &t, now, false).unwrap(), Refresh::NotLoggedIn);
        assert_eq!(http.requests().len(), 0);
        store::set_account(&db, Some(("u1", "someone"))).unwrap();
        // the first read: activities, two episode pages, the movies, two ratings lists
        assert_eq!(refresh(&db, &t, now, false).unwrap(), Refresh::Updated { history: 3, ratings: 1 });
        assert_eq!(http.requests().len(), 6, "{:?}", http.requests().iter().map(|r| r.url.clone()).collect::<Vec<_>>());
        let s = load_snapshot(&db, "u1").unwrap().unwrap();
        assert_eq!((s.history.len(), s.ratings.len(), s.fetched_at, s.account.as_str()), (3, 1, now, "u1"));
        assert_eq!(s.history.iter().filter(|h| matches!(h.key, ItemKey::Movie { .. })).count(), 1);
        // opening the page again within the interval: nothing sent (the check is recorded)
        assert_eq!(refresh(&db, &t, now + Duration::minutes(5), false).unwrap(), Refresh::Throttled { next_in_secs: 300 });
        assert_eq!(http.requests().len(), 6);
        // 重整: the activities are asked; nothing changed → the lists are not
        assert_eq!(refresh(&db, &t, now + Duration::minutes(5), true).unwrap(), Refresh::Unchanged);
        assert_eq!(http.requests().len(), 7);
        // after the interval, something changed on Trakt: read again
        *acts.lock().unwrap() = "a2".into();
        assert_eq!(refresh(&db, &t, now + Duration::minutes(14), false).unwrap(), Refresh::Throttled { next_in_secs: 60 }, "the 重整 check counts too");
        assert_eq!(refresh(&db, &t, now + Duration::minutes(20), false).unwrap(), Refresh::Updated { history: 3, ratings: 1 });
        assert_eq!(http.requests().len(), 13);
        assert_eq!(load_snapshot(&db, "u1").unwrap().unwrap().fetched_at, now + Duration::minutes(20));
        // read only, every request with the owner's token
        assert_eq!(http.count(Method::Post), 0);
        assert!(http.requests().iter().all(|r| r.method == Method::Get && r.headers.iter().any(|(k, _)| k == "Authorization")));
        // another account's snapshot is another row
        assert!(load_snapshot(&db, "u2").unwrap().is_none());
    }

    // ---- the shelf and the resume points from the database

    #[test]
    fn shelf_works_and_resume_points_come_from_the_database() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("t.sqlite3")).unwrap();
        let w = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), name_cn: "測試".into(), eps: Some(12), ..Default::default() }).unwrap();
        store::set_shelf(&db, w, Some(Shelf::Watching)).unwrap();
        let m: MappingRow = serde_json::from_value(json!({"status": "auto", "kind": "show", "trakt_id": 42, "trakt_slug": "", "trakt_title": "T", "season": 1, "episode_start": 1, "trakt_season_eps": 12, "trakt_aired": [1, 2, 3], "airing": true, "source": "", "reasons": [], "candidates": {}, "updated_at": "", "version": 1, "air_status": "airing"})).unwrap();
        store::save_mapping(&db, w, &m).unwrap();
        crate::sync::record_progress(&db, w, 1, 95.0).unwrap();
        crate::sync::record_progress(&db, w, 2, 30.0).unwrap(); // not watched
        let dir = tmp.path().join("lib");
        std::fs::create_dir_all(&dir).unwrap();
        let folder = store::add_folder(&db, &dir.to_string_lossy(), Some(w)).unwrap();
        let file = |n: u32| {
            let path = dir.join(format!("[G] T - 0{n}.mkv"));
            std::fs::write(&path, vec![1u8; 10]).unwrap();
            store::upsert_file(&db, folder, &path.to_string_lossy(), 10, Some(n), &json!({})).unwrap()
        };
        let (f2, f3, f4) = (file(2), file(3), file(4));
        for (f, pos, pct) in [(f2, 400.0, 30.0), (f3, 10.0, 1.0), (f4, 1300.0, 92.0)] {
            let p = store::begin_play(&db, f).unwrap();
            store::save_play_progress(&db, &p.token, pos, Some(1400.0), Some(pct)).unwrap();
            store::end_play(&db, &p.token, Some(pct)).unwrap();
        }
        let works = shelf_works(&db).unwrap();
        assert_eq!(works.len(), 1);
        let sw = &works[0];
        assert_eq!((sw.title.as_str(), sw.shelf, sw.eps, sw.mapping_status), ("測試", Some(Shelf::Watching), Some(12), Some(MapStatus::Auto)));
        let m = sw.mapping.as_ref().unwrap();
        assert_eq!((m.kind, m.trakt_id, m.season, m.episode_start, m.aired.clone()), (Kind::Show, 42, 1, 1, Some([1, 2, 3].into_iter().collect())));
        assert_eq!((m.keep, m.writable, m.finished_air), (None, true, false), "an airing season: no cut, not finished");
        assert!(m.aired_as_of.is_some(), "the mapping row's stamp says how old the aired list is (H8)");
        assert_eq!(sw.local_watched, [1, 4].into_iter().collect(), "95 % and 92 % are watched; 30 % and 1 % are not");
        assert!(sw.last_local_at.is_some());
        // the resume points: episode 2 at 30 % only (1 % is below the floor, 92 % is watched)
        let r = resume_points(&db, RESUME_LIMIT).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(
            (r[0].work_id, r[0].title.as_str(), r[0].episode, r[0].position_sec, r[0].percent, &r[0].source),
            (Some(w), "測試", Some(2), 400.0, 30.0, &ResumeSource::File { file_id: f2 })
        );
        // the dashboard from these: episode 1 waits for 待確認寫入; episode 4 is not on Trakt's list yet (aired 1–3), so it waits for Trakt (H5)
        let d = dashboard(Range::Season, Scope::Shelf, Inputs { snapshot: None, works: &works, resume: r, now: now(), logged_in: true });
        assert_eq!((d.pending_sync, d.progress[0].pending, d.progress[0].unlisted, d.progress[0].aired, d.resume.len()), (1, 1, 1, Some(3), 1));
    }

    #[test]
    fn moviehub_url_is_the_sites_page() {
        assert_eq!(moviehub_url("https://yohaneowo.com/"), "https://yohaneowo.com/moviehub");
        assert_eq!(moviehub_url("https://dev.example.test"), "https://dev.example.test/moviehub");
    }
}
