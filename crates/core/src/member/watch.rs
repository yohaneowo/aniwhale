//! 觀看通知 (phase 3c): once the app's gate has written a play to Trakt
//! and Trakt answered 2xx, the server is told which episode (or film) it
//! was — for display and statistics only. The server never grants owo for
//! it (owo trusts only what the server itself saw, owner 2026-11-27), and
//! the app treats it the same way: a notification that fails changes
//! nothing about the Trakt write, which is already done.
//!
//! Rules of the queue ([`Queue`]):
//! * Events come from the write journal ([`events_for_plan`]): only
//!   `/sync/history` requests of a live session that Trakt answered 2xx
//!   (`outcome = sent`), one event per episode or film — and, since fix 1
//!   (review 1, H4), only the items **that very answer confirms**: the
//!   `added` count must be there and agree, and whatever Trakt lists under
//!   `not_found` is left out; an answer that cannot be read item by item
//!   gives nothing ([`accepted_episodes`], [`movie_accepted`]). The
//!   `eventId` is derived from the plan, the show and the episode, so a
//!   retry — or the same plan read twice — is the same event and the server
//!   keeps it once.
//! * Every event carries its [`Owner`] (fix 1, H3): the member `/me` named,
//!   the local Trakt account the write was made with (confirmed to be the
//!   one linked on the website), the site and the admin it goes to —
//!   decided by the caller from a snapshot taken **before the write
//!   started** (fix 2), not by a later thread. Right before each send the
//!   owner is compared with the identity confirmed now; an event of another
//!   identity (or of none) is **held**: kept apart, never sent, shown as
//!   held. Each send names the member and the Trakt uuid it is for
//!   (`expectedMemberId`, `traktUuid`, [`WatchEvent::body_for`]), so admin
//!   can refuse what is not the caller's.
//! * A round sends with one credential snapshot (the [`MemberClient`] it
//!   was given, fix 2 H3) and asks the caller before each send whether that
//!   snapshot is still the credential of record ([`Queue::flush_round`]'s
//!   `still_current`); once it is not (the token was saved anew, the
//!   identity changed), the rest of the round is held, not sent — with the
//!   old token nor with the new one.
//! * One round at a time (fix 3, review 3 High 1): a round holds the queue's
//!   **round lock** from start to end; a second caller (the owner pressing
//!   立刻重送 while the background thread sends, or the other way round)
//!   does not wait but is told the round is running
//!   ([`ROUND_RUNNING`]) — what is due goes with the round that runs. The
//!   queue's **state lock** is a leaf: taken only to read or change the list
//!   and write the file, never across the network and never across the
//!   caller's `still_current` (which takes the app's credentials lock). So
//!   the order is always round lock → credentials lock → state lock, and no
//!   thread holding a later one waits for an earlier one.
//! * Only when a member token is kept at the time of the write: without one
//!   nothing is queued (a token pasted later tells nothing about older
//!   writes).
//! * Each event is tried at once; a failure puts it back with a growing
//!   wait ([`backoff`]) and is tried again by the background thread. A
//!   refusal of the request's shape (422) drops it; a watch-limit (429
//!   `watchLimit`) waits an hour; a revoked token waits too (it may be
//!   pasted again). After [`MAX_ATTEMPTS`] tries or [`MAX_AGE_DAYS`] days
//!   the event is dropped; the queue holds at most [`MAX_QUEUE`] events,
//!   the oldest leaving first.
//! * The queue lives in one JSON file under the data folder (no database
//!   change). It holds ids, titles, times and the owner's ids — never the
//!   token, never anything the server wrote.

use super::{error_of, MemberClient, MemberError};
use crate::db::Db;
use crate::model::Kind;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAX_QUEUE: usize = 500;
pub const MAX_ATTEMPTS: u32 = 20;
pub const MAX_AGE_DAYS: i64 = 14;

/// One 觀看通知 as the server takes it (`WatchIn`, docs §2.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchEvent {
    pub event_id: String,
    /// "episode" or "movie"
    pub kind: String,
    pub trakt_id: Option<u64>,
    pub bangumi_id: Option<u64>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub title: Option<String>,
    /// RFC 3339 with its zone
    pub watched_at: String,
}

/// The app's own code of a round stopped because the credential it was
/// sending with is no longer the one of record (fix 2, H3).
pub const CREDENTIALS_CHANGED: &str = "member-credentials-changed";

/// The app's own code of a round that did not start because another round
/// of this queue was running (fix 3): nothing was tried, nothing changed;
/// the round running sends what is due.
pub const ROUND_RUNNING: &str = "member-round-running";

impl WatchEvent {
    /// The body sent as `owner`'s: the event's fields and whose it is —
    /// `expectedMemberId` (the member `/me` named when the write was made)
    /// and `traktUuid` (the Trakt account's fixed id), which admin checks
    /// against the token it receives (fix 2, H3).
    pub fn body_for(&self, owner: &Owner) -> Value {
        let mut b = self.body();
        if let Value::Object(m) = &mut b {
            m.insert("expectedMemberId".into(), json!(owner.member_id));
            m.insert("traktUuid".into(), json!(owner.trakt_account));
        }
        b
    }

    /// The event's own fields, exactly as the server documents them (an
    /// unknown field is a 422 there); [`WatchEvent::body_for`] adds whose it is.
    pub fn body(&self) -> Value {
        let mut b = serde_json::Map::new();
        b.insert("eventId".into(), json!(self.event_id));
        b.insert("kind".into(), json!(self.kind));
        if let Some(t) = self.trakt_id {
            b.insert("traktId".into(), json!(t));
        }
        if let Some(bgm) = self.bangumi_id.filter(|b| *b > 0) {
            b.insert("bangumiId".into(), json!(bgm));
        }
        if self.kind == "episode" {
            b.insert("season".into(), json!(self.season.unwrap_or(0)));
            b.insert("episode".into(), json!(self.episode.unwrap_or(0)));
        }
        if let Some(t) = self.title.as_deref().filter(|t| !t.is_empty()) {
            b.insert("title".into(), json!(t.chars().take(300).collect::<String>()));
        }
        b.insert("watchedAt".into(), json!(self.watched_at));
        Value::Object(b)
    }
}

/// Whose a notification is (fix 1, H3): decided when the write ended, kept
/// with the event, compared with the identity confirmed now before every
/// send. None of it is secret: ids and origins only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// the member (`/me`'s `memberId`)
    pub member_id: String,
    /// the local Trakt account the write was made with — its fixed id
    /// (`user.ids.uuid`), the one `/me` says is linked on the website (the
    /// "profile" the server will file it under); sent as `traktUuid`
    pub trakt_account: String,
    /// the site the token was pasted for (`scheme://host:port`)
    pub site_origin: String,
    /// where the notification goes (`scheme://host:port`)
    pub admin_origin: String,
}

/// `{recorded, duplicate}`: either way the server has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WatchAnswer {
    pub recorded: bool,
    pub duplicate: bool,
}

/// `eventId`: 32 hex characters of a hash over what names the event. The
/// same write read twice is the same event.
pub fn event_id(account: &str, plan_id: i64, trakt_id: u64, season: Option<u32>, episode: Option<u32>, watched_at: &str) -> String {
    let d = Sha256::digest(format!("watch:{account}:{plan_id}:{trakt_id}:{}:{}:{watched_at}", season.map_or(-1, |s| s as i64), episode.map_or(-1, |e| e as i64)).as_bytes());
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// The episodes of one `/sync/history` request (one show, `shows[0]` with
/// `trakt_id`) that Trakt's answer confirms it took, as (season, episode,
/// watched_at): the `added.episodes` count must be there, whatever
/// `not_found` lists for this show is left out, and the count must agree
/// with what is left. `None` when that cannot be told item by item (no
/// answer, no count, a `not_found` entry that is not one of this request's
/// items, a count that does not add up): then nothing is confirmed (fix 1, H4).
pub fn accepted_episodes(trakt_id: u64, body: &Value, response: Option<&Value>, sent_at: &str) -> Option<Vec<(u32, u32, String)>> {
    let response = response?;
    let added = response["added"]["episodes"].as_u64()?;
    let mut sent: Vec<(u32, u32, String)> = vec![];
    for show in body["shows"].as_array().into_iter().flatten() {
        if show["ids"]["trakt"].as_u64() != Some(trakt_id) {
            continue;
        }
        for s in show["seasons"].as_array().into_iter().flatten() {
            let season = u32::try_from(s["number"].as_u64()?).ok()?;
            for e in s["episodes"].as_array().into_iter().flatten() {
                let episode = u32::try_from(e["number"].as_u64()?).ok()?;
                sent.push((season, episode, e["watched_at"].as_str().map(String::from).unwrap_or_else(|| sent_at.to_string())));
            }
        }
    }
    // what Trakt could not find, each entry attributed to one of the items sent (or to all of them)
    let nf = &response["not_found"];
    if !nf.is_null() && !nf.is_object() {
        return None;
    }
    let requested: BTreeSet<_> = sent.iter().map(|&(s, e, _)| (s, e)).collect();
    let mut excluded: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut whole_show = false;
    for show in nf["shows"].as_array().into_iter().flatten() {
        if show["ids"]["trakt"].as_u64() != Some(trakt_id) {
            return None;
        }
        match show["seasons"].as_array() {
            None => whole_show = true,
            Some(seasons) => {
                for s in seasons {
                    let season = u32::try_from(s["number"].as_u64()?).ok()?;
                    let mut in_season = requested.range((season, 0)..=(season, u32::MAX)).peekable();
                    in_season.peek()?;
                    match s["episodes"].as_array() {
                        None => excluded.extend(in_season.copied()),
                        Some(eps) => {
                            for e in eps {
                                let ep = u32::try_from(e["number"].as_u64()?).ok()?;
                                excluded.insert((season, ep));
                            }
                        }
                    }
                }
            }
        }
    }
    for e in nf["episodes"].as_array().into_iter().flatten() {
        let season = u32::try_from(e["season"].as_u64()?).ok()?;
        let episode = u32::try_from(e["number"].as_u64()?).ok()?;
        excluded.insert((season, episode));
    }
    if !excluded.is_subset(&requested) || nf["seasons"].as_array().is_some_and(|a| !a.is_empty()) || nf["movies"].as_array().is_some_and(|a| !a.is_empty()) {
        return None;
    }
    let confirmed: Vec<(u32, u32, String)> = if whole_show { vec![] } else { sent.into_iter().filter(|(s, e, _)| !excluded.contains(&(*s, *e))).collect() };
    if confirmed.len() as u64 != added {
        return None;
    }
    Some(confirmed)
}

/// Whether Trakt's answer to a one-film `/sync/history` request confirms
/// it took the film `trakt_id`: `added.movies` is 1 and `not_found` names
/// nothing of this request (fix 1, H4).
pub fn movie_accepted(trakt_id: u64, response: Option<&Value>) -> bool {
    let Some(response) = response else { return false };
    let Some(added) = response["added"]["movies"].as_u64() else { return false };
    let nf = &response["not_found"];
    if !nf.is_null() && !nf.is_object() {
        return false;
    }
    for m in nf["movies"].as_array().into_iter().flatten() {
        match m["ids"]["trakt"].as_u64() {
            Some(id) if id != trakt_id => {}
            _ => return false,
        }
    }
    for k in ["shows", "seasons", "episodes"] {
        if nf[k].as_array().is_some_and(|a| !a.is_empty()) {
            return false;
        }
    }
    added == 1
}

/// The events of one plan: what its live session sent to `/sync/history`
/// and Trakt confirmed it took, from the write journal and the answers in
/// it. Nothing for a dry run, a rejected request, one without an answer,
/// or one whose answer cannot be read item by item (fix 1, H4).
pub fn events_for_plan(db: &Db, plan_id: i64) -> Result<Vec<WatchEvent>> {
    let plan = store::get_plan(db, plan_id)?;
    let account = plan.account_id.clone().unwrap_or_default();
    let work = store::work(db, plan.work_id).ok();
    let bangumi_id = work.as_ref().and_then(|w| w.bgm_id).filter(|b| *b > 0).map(|b| b as u64);
    let title = {
        let t = plan.target.title.trim();
        let t = if t.is_empty() { work.as_ref().map(|w| if w.name_cn.is_empty() { w.name.clone() } else { w.name_cn.clone() }).unwrap_or_default() } else { t.to_string() };
        if t.is_empty() {
            None
        } else {
            Some(t)
        }
    };
    let trakt_id = plan.target.trakt_id;
    let mut out = vec![];
    for row in store::write_log(db, Some(plan_id))? {
        if row.mode != "live" || row.path != crate::trakt::write::SYNC_HISTORY || row.outcome.as_deref() != Some("sent") {
            continue;
        }
        match plan.target.kind {
            Kind::Show => {
                for (season, episode, watched_at) in accepted_episodes(trakt_id, &row.body, row.response.as_ref(), &row.at).unwrap_or_default() {
                    out.push(WatchEvent {
                        event_id: event_id(&account, plan_id, trakt_id, Some(season), Some(episode), &watched_at),
                        kind: "episode".into(),
                        trakt_id: Some(trakt_id),
                        bangumi_id,
                        season: Some(season),
                        episode: Some(episode),
                        title: title.clone(),
                        watched_at,
                    });
                }
            }
            Kind::Movie => {
                if !movie_accepted(trakt_id, row.response.as_ref()) {
                    continue;
                }
                for m in row.body["movies"].as_array().into_iter().flatten() {
                    if m["ids"]["trakt"].as_u64() != Some(trakt_id) {
                        continue;
                    }
                    let watched_at = m["watched_at"].as_str().map(String::from).unwrap_or_else(|| row.at.clone());
                    out.push(WatchEvent {
                        event_id: event_id(&account, plan_id, trakt_id, None, None, &watched_at),
                        kind: "movie".into(),
                        trakt_id: Some(trakt_id),
                        bangumi_id,
                        season: None,
                        episode: None,
                        title: title.clone(),
                        watched_at,
                    });
                }
            }
        }
    }
    out.dedup_by(|a, b| a.event_id == b.event_id);
    Ok(out)
}

/// An event waiting to be sent (or sent again).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub event: WatchEvent,
    /// whose it is (fix 1, H3); `None`: left by a version before fix 1,
    /// never sent (its owner is not known)
    #[serde(default)]
    pub owner: Option<Owner>,
    pub attempts: u32,
    /// RFC 3339: not before this
    pub next_at: String,
    pub created_at: String,
    /// the app's code of the last failure (never the server's words)
    pub last_error: Option<String>,
    /// not the identity confirmed now (or none is): kept apart, not sent
    #[serde(default)]
    pub held: bool,
}

/// How long to wait after the n-th failure (n from 1).
pub fn backoff(attempts: u32) -> Duration {
    match attempts {
        0 | 1 => Duration::minutes(1),
        2 => Duration::minutes(5),
        3 => Duration::minutes(15),
        4 => Duration::hours(1),
        5 => Duration::hours(6),
        _ => Duration::hours(24),
    }
}

/// What happened to one event when it was tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// try again at the given time
    Later(Duration),
    /// never again
    Drop,
    /// the server or the network is not answering anyone now: try again
    /// later and stop this round
    Stop(Duration),
}

fn fate_of(e: &anyhow::Error, attempts: u32) -> Fate {
    if super::is_not_member(e) {
        // no token right now (logged out, or pasted for another site): wait for one
        return Fate::Stop(Duration::hours(1));
    }
    match error_of(e) {
        Some(MemberError::BadRequest) | Some(MemberError::NoProfile) | Some(MemberError::TraktRequired) => Fate::Drop,
        Some(MemberError::WatchLimit) => Fate::Stop(Duration::hours(1)),
        Some(MemberError::RateLimited) => Fate::Stop(Duration::minutes(2)),
        Some(MemberError::Unauthorized) => Fate::Stop(Duration::hours(1)),
        Some(MemberError::Busy) => Fate::Stop(Duration::seconds(30)),
        Some(MemberError::Network)
        | Some(MemberError::Unavailable)
        | Some(MemberError::Blocked)
        | Some(MemberError::Upstream)
        | Some(MemberError::NotFound)
        | Some(MemberError::Http) => Fate::Stop(backoff(attempts)),
        _ => Fate::Later(backoff(attempts)),
    }
}

/// What one round of sending did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Flush {
    pub sent: usize,
    pub duplicates: usize,
    pub retried: usize,
    pub dropped: usize,
    /// kept apart this round: not the identity confirmed now (fix 1, H3)
    pub held: usize,
    /// the code the round stopped on, if it did
    pub stopped_on: Option<String>,
}

/// What the 會員 page shows of the queue.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct QueueStatus {
    /// waiting to be sent (this identity's)
    pub pending: usize,
    /// kept apart: another identity's, or of none (fix 1, H3)
    pub held: usize,
    pub last_sent_at: Option<String>,
    /// the app's code of the last failure, and when
    pub last_error: Option<String>,
    pub last_error_at: Option<String>,
    pub items: Vec<Pending>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    items: Vec<Pending>,
    #[serde(default)]
    last_sent_at: Option<String>,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    last_error_at: Option<String>,
}

/// Whether `p` belongs to the identity confirmed now (none confirmed: nothing does).
fn owned_by(p: &Pending, current: Option<&Owner>) -> bool {
    matches!((p.owner.as_ref(), current), (Some(o), Some(c)) if o == c)
}

/// The queue of 觀看通知 not yet taken by the server, in one JSON file.
///
/// Two locks (fix 3): `round` is held by the one round sending at a time
/// ([`Queue::flush_round`], taken with `try_lock`, so never waited for);
/// `state` guards the list and is a leaf — held for in-memory changes and
/// the file write only, never across the network or a callback.
pub struct Queue {
    path: PathBuf,
    round: Mutex<()>,
    state: Mutex<Saved>,
}

impl Queue {
    /// The queue in `path` (read now; a missing or unreadable file is an empty queue).
    pub fn open(path: &Path) -> Queue {
        let state = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok()).unwrap_or_default();
        Queue { path: path.to_path_buf(), round: Mutex::new(()), state: Mutex::new(state) }
    }

    /// The state lock (a thread that panicked holding it leaves the list as it was).
    fn lock(&self) -> std::sync::MutexGuard<'_, Saved> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `f` over the list under the state lock, then the file written. No
    /// network, no callback inside.
    fn change<T>(&self, f: impl FnOnce(&mut Saved) -> T) -> Result<T> {
        let mut s = self.lock();
        let out = f(&mut s);
        self.save(&s)?;
        Ok(out)
    }

    /// `f` over the event `id` (if it is still there), under the state lock, then the file written.
    fn change_event(&self, id: &str, f: impl FnOnce(&mut Pending)) -> Result<()> {
        self.change(|s| {
            if let Some(p) = s.items.iter_mut().find(|p| p.event.event_id == id) {
                f(p);
            }
        })
    }

    /// A copy of the event `id` as it is now (None: gone meanwhile — 登出 cleared it).
    fn event(&self, id: &str) -> Option<Pending> {
        self.lock().items.iter().find(|p| p.event.event_id == id).cloned()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn save(&self, s: &Saved) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Put `owner`'s events in (an event already waiting is not added
    /// twice); the oldest leave once there are more than [`MAX_QUEUE`]. How
    /// many were new.
    pub fn enqueue(&self, events: Vec<WatchEvent>, owner: &Owner) -> Result<usize> {
        self.enqueue_at(events, owner, Utc::now())
    }

    /// [`Queue::enqueue`] as of `at` (due from then on).
    pub fn enqueue_at(&self, events: Vec<WatchEvent>, owner: &Owner, at: DateTime<Utc>) -> Result<usize> {
        let mut s = self.lock();
        let at = at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut added = 0;
        for e in events {
            if s.items.iter().any(|p| p.event.event_id == e.event_id) {
                continue;
            }
            s.items.push(Pending { event: e, owner: Some(owner.clone()), attempts: 0, next_at: at.clone(), created_at: at.clone(), last_error: None, held: false });
            added += 1;
        }
        if s.items.len() > MAX_QUEUE {
            let over = s.items.len() - MAX_QUEUE;
            s.items.drain(0..over);
        }
        self.save(&s)?;
        Ok(added)
    }

    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The queue as seen by the identity confirmed now (`current`): its
    /// events are pending, every other one held.
    pub fn status(&self, current: Option<&Owner>) -> QueueStatus {
        let s = self.lock();
        let items: Vec<Pending> = s.items.iter().map(|p| Pending { held: !owned_by(p, current), ..p.clone() }).collect();
        let held = items.iter().filter(|p| p.held).count();
        QueueStatus { pending: items.len() - held, held, last_sent_at: s.last_sent_at.clone(), last_error: s.last_error.clone(), last_error_at: s.last_error_at.clone(), items }
    }

    /// Whether anything of `current`'s is due at `at`.
    pub fn has_due(&self, current: Option<&Owner>, at: DateTime<Utc>) -> bool {
        self.lock().items.iter().any(|p| owned_by(p, current) && due(p, at))
    }

    /// One round: every event of `current`'s due at `at` is tried, in
    /// order; an event of another identity (or of none) is held, not
    /// tried. A failure that says the server is not answering anyone (the
    /// network, a 5xx, the token refused, a limit) stops the round; the rest
    /// wait for the next one. Events past their tries or age are dropped.
    pub fn flush(&self, client: &MemberClient, current: Option<&Owner>, at: DateTime<Utc>) -> Result<Flush> {
        self.flush_with(client, current, at, false)
    }

    /// [`Queue::flush`]; `force`: every event is due now (the owner pressed
    /// 立刻重送), the waits are ignored once.
    pub fn flush_with(&self, client: &MemberClient, current: Option<&Owner>, at: DateTime<Utc>, force: bool) -> Result<Flush> {
        self.flush_round(client, current, at, force, &|| true)
    }

    /// [`Queue::flush_with`] over one credential snapshot (`client`, fix 2
    /// H3): before each send `still_current` is asked whether that snapshot
    /// is still the credential of record (the same token set, the same
    /// identity confirmed); the first time it is not, this event and every
    /// one after it are **held** for this round — not tried, not counted as
    /// a try — and the round reports [`CREDENTIALS_CHANGED`].
    ///
    /// Fix 3 (review 3, High 1): one round at a time. The round lock is
    /// taken without waiting; when another round of this queue is running
    /// nothing is done and the report says so ([`ROUND_RUNNING`]). Within
    /// the round the state lock is taken and released per step: the list is
    /// walked under it once (what is dropped as too old, what is held as
    /// another identity's, which events are this identity's, in order); then
    /// per event it is taken to count the try, released before
    /// `still_current` and before the request, and taken again to apply the
    /// answer. An event that left the list meanwhile (登出) is skipped; an
    /// event enqueued meanwhile is not part of this round.
    pub fn flush_round(&self, client: &MemberClient, current: Option<&Owner>, at: DateTime<Utc>, force: bool, still_current: &dyn Fn() -> bool) -> Result<Flush> {
        let _round = match self.round.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(Flush { stopped_on: Some(ROUND_RUNNING.into()), ..Flush::default() }),
        };
        let mut report = Flush::default();
        let when = at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        // 1. under the state lock, no I/O: the too-old leave, another identity's are held, this identity's are listed in order
        let mine: Vec<String> = self.change(|s| {
            let mut mine = vec![];
            s.items.retain_mut(|p| {
                if too_old(p, at) {
                    report.dropped += 1;
                    return false;
                }
                if !owned_by(p, current) {
                    // another identity's (or whose is not known): kept apart, never sent as this one
                    p.held = true;
                    report.held += 1;
                } else {
                    p.held = false;
                    mine.push(p.event.event_id.clone());
                }
                true
            });
            mine
        })?;
        // 2. one event at a time; the state lock is free while the caller is asked and while the request is out
        let mut stopped: Option<Duration> = None;
        let mut changed = false;
        for id in mine {
            let Some(p) = self.event(&id) else { continue };
            let is_due = force || due(&p, at);
            if changed || (stopped.is_none() && is_due && !still_current()) {
                // the credential this round sends with is no longer the one of record: the rest is held
                if !changed {
                    changed = true;
                    report.stopped_on = Some(CREDENTIALS_CHANGED.into());
                }
                self.change_event(&id, |p| p.held = true)?;
                report.held += 1;
                continue;
            }
            if let Some(wait) = stopped {
                // not tried this round: the same wait as the one that stopped it
                if is_due {
                    let next = (at + wait).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    self.change_event(&id, |p| p.next_at = next)?;
                }
                continue;
            }
            if !is_due {
                continue;
            }
            if p.attempts >= MAX_ATTEMPTS {
                self.change(|s| s.items.retain(|q| q.event.event_id != id))?;
                report.dropped += 1;
                continue;
            }
            // the try is counted before the request leaves
            let attempts = p.attempts + 1;
            self.change_event(&id, |p| p.attempts = attempts)?;
            let owner = p.owner.clone().expect("owned_by: the owner is there");
            let answer = client.notify_watch(&p.event, &owner);
            // 3. the answer, applied under the state lock
            self.change(|s| match answer {
                Ok(a) => {
                    s.items.retain(|q| q.event.event_id != id);
                    if a.duplicate {
                        report.duplicates += 1;
                    } else {
                        report.sent += 1;
                    }
                    s.last_sent_at = Some(when.clone());
                    s.last_error = None;
                    s.last_error_at = None;
                }
                Err(e) => {
                    let code = error_of(&e).map(|m| m.code().to_string()).unwrap_or_else(|| "member-not-member".into());
                    s.last_error = Some(code.clone());
                    s.last_error_at = Some(when.clone());
                    let fate = fate_of(&e, attempts);
                    if let Fate::Stop(w) = fate {
                        report.stopped_on = Some(code.clone());
                        stopped = Some(w);
                    }
                    let wait = match fate {
                        Fate::Drop => None,
                        Fate::Later(w) | Fate::Stop(w) => (attempts < MAX_ATTEMPTS).then_some(w),
                    };
                    match wait {
                        None => {
                            s.items.retain(|q| q.event.event_id != id);
                            report.dropped += 1;
                        }
                        Some(w) => {
                            if let Some(p) = s.items.iter_mut().find(|q| q.event.event_id == id) {
                                p.last_error = Some(code);
                                p.next_at = (at + w).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                            }
                            report.retried += 1;
                        }
                    }
                }
            })?;
        }
        Ok(report)
    }

    /// Everything waiting is dropped (登出: the events were this account's).
    pub fn clear(&self) -> Result<()> {
        self.change(|s| {
            s.items.clear();
            s.last_error = None;
            s.last_error_at = None;
        })
    }
}

fn due(p: &Pending, at: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(&p.next_at).map(|t| t.with_timezone(&Utc) <= at).unwrap_or(true)
}

fn too_old(p: &Pending, at: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(&p.created_at).map(|t| at.signed_duration_since(t.with_timezone(&Utc)) > Duration::days(MAX_AGE_DAYS)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::danmaku::site;
    use crate::http::{json_response, Recorder, Response};
    use crate::model::{Kind, MapStatus, WriteOp};
    use crate::secrets::MemoryStore;
    use crate::store::{MappingRow, NewWork};
    use crate::trakt::write::{parts, Target};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex as StdMutex};

    const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
    const DEV: &str = "https://dev.example.test";

    fn ev(id: &str) -> WatchEvent {
        WatchEvent {
            event_id: id.into(),
            kind: "episode".into(),
            trakt_id: Some(4242),
            bangumi_id: Some(7),
            season: Some(1),
            episode: Some(3),
            title: Some("テスト".into()),
            watched_at: "2026-11-29T10:00:00Z".into(),
        }
    }

    /// The identity of these tests: member m-1 writing with the Trakt account uuid-owner to dev's admin.
    fn owner() -> Owner {
        Owner {
            member_id: "m-1".into(),
            trakt_account: "uuid-owner".into(),
            site_origin: "https://dev.example.test:443".into(),
            admin_origin: "https://admin-dev.example.test:443".into(),
        }
    }

    fn client(http: Arc<Recorder>) -> MemberClient {
        let s = MemoryStore::default();
        site::store_token(&s, DEV, TOKEN).unwrap();
        MemberClient::new(http, &s, DEV, None).unwrap()
    }

    fn ok(recorded: bool) -> Response {
        json_response(200, json!({"success": true, "data": {"recorded": recorded, "duplicate": !recorded, "watch": null}}))
    }

    fn refused(status: u16, msg: &str) -> Response {
        json_response(status, json!({"success": false, "msg": msg, "data": null}))
    }

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn the_body_is_exactly_what_the_server_documents() {
        let b = ev("abcdefgh").body();
        assert_eq!(
            b,
            json!({"eventId": "abcdefgh", "kind": "episode", "traktId": 4242, "bangumiId": 7, "season": 1, "episode": 3, "title": "テスト", "watchedAt": "2026-11-29T10:00:00Z"})
        );
        let m = WatchEvent { kind: "movie".into(), season: None, episode: None, bangumi_id: None, title: None, ..ev("x") }.body();
        assert_eq!(m, json!({"eventId": "x", "kind": "movie", "traktId": 4242, "watchedAt": "2026-11-29T10:00:00Z"}), "a movie has no season, no episode; nothing empty is sent");
        // fix 2, H3: what is sent names whose it is — the member and the Trakt account's fixed id
        let sent = ev("abcdefgh").body_for(&owner());
        assert_eq!(
            sent,
            json!({"eventId": "abcdefgh", "kind": "episode", "traktId": 4242, "bangumiId": 7, "season": 1, "episode": 3, "title": "テスト", "watchedAt": "2026-11-29T10:00:00Z", "expectedMemberId": "m-1", "traktUuid": "uuid-owner"})
        );
        let id = event_id("acct", 3, 4242, Some(1), Some(3), "2026-11-29T10:00:00Z");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(id, event_id("acct", 3, 4242, Some(1), Some(3), "2026-11-29T10:00:00Z"), "the same event, the same id");
        assert_ne!(id, event_id("acct", 4, 4242, Some(1), Some(3), "2026-11-29T10:00:00Z"), "another plan: another event");
    }

    fn show_body(eps: &[u32]) -> Value {
        let e: Vec<Value> = eps.iter().map(|n| json!({"number": n})).collect();
        json!({"shows": [{"ids": {"trakt": 4242}, "seasons": [{"number": 1, "episodes": e}]}]})
    }

    /// Fix 1, H4: only what Trakt's answer confirms item by item counts.
    /// A full success needs its count; a partial one gives the items not
    /// under `not_found`; nothing when the show was not found, when the
    /// count is missing or does not add up, or when `not_found` names
    /// something that is not one of this request's items.
    #[test]
    fn fix1_h4_only_the_items_trakts_answer_confirms_are_accepted() {
        let body = show_body(&[1, 2, 3]);
        let full = json!({"added": {"episodes": 3}, "not_found": {"shows": [], "seasons": [], "episodes": [], "movies": []}});
        let eps = |v: Option<Vec<(u32, u32, String)>>| v.map(|v| v.into_iter().map(|(_, e, _)| e).collect::<Vec<_>>());
        assert_eq!(eps(accepted_episodes(4242, &body, Some(&full), "2026-11-29T10:00:00Z")), Some(vec![1, 2, 3]));
        assert_eq!(eps(accepted_episodes(4242, &body, Some(&json!({"added": {"episodes": 3}})), "t")), Some(vec![1, 2, 3]), "no not_found at all: the count alone confirms");
        // mixed: episode 2 not found, two added
        let mixed = json!({"added": {"episodes": 2}, "not_found": {"shows": [{"ids": {"trakt": 4242}, "seasons": [{"number": 1, "episodes": [{"number": 2}]}]}], "seasons": [], "episodes": [], "movies": []}});
        assert_eq!(eps(accepted_episodes(4242, &body, Some(&mixed), "t")), Some(vec![1, 3]));
        let mixed_flat = json!({"added": {"episodes": 1}, "not_found": {"episodes": [{"season": 1, "number": 1}, {"season": 1, "number": 2}]}});
        assert_eq!(eps(accepted_episodes(4242, &body, Some(&mixed_flat), "t")), Some(vec![3]), "episodes listed flat with season and number");
        // the whole show not found
        let none = json!({"added": {"episodes": 0}, "not_found": {"shows": [{"ids": {"trakt": 4242}}], "seasons": [], "episodes": [], "movies": []}});
        assert_eq!(eps(accepted_episodes(4242, &body, Some(&none), "t")), Some(vec![]));
        // cannot be told: no answer, no count, an unreadable not_found, a count that does not add up
        assert_eq!(accepted_episodes(4242, &body, None, "t"), None, "no answer");
        assert_eq!(accepted_episodes(4242, &body, Some(&json!({"added": {}})), "t"), None, "no count");
        assert_eq!(accepted_episodes(4242, &body, Some(&json!({"added": {"movies": 1}})), "t"), None, "a count of something else");
        assert_eq!(accepted_episodes(4242, &body, Some(&json!({"added": {"episodes": 2}})), "t"), None, "two added of three, nothing says which");
        assert_eq!(
            accepted_episodes(
                4242,
                &body,
                Some(&json!({"added": {"episodes": 3}, "not_found": {"shows": [{"ids": {"trakt": 4242}, "seasons": [{"number": 1, "episodes": [{"number": 2}]}]}]}})),
                "t"
            ),
            None,
            "one not found but all three counted: does not add up"
        );
        assert_eq!(
            accepted_episodes(4242, &body, Some(&json!({"added": {"episodes": 2}, "not_found": {"episodes": [{"ids": {"trakt": 1}}]}})), "t"),
            None,
            "an entry that is not one of ours"
        );
        assert_eq!(accepted_episodes(4242, &body, Some(&json!({"added": {"episodes": 2}, "not_found": {"shows": [{"ids": {"trakt": 9}}]}})), "t"), None, "another show");
        assert_eq!(accepted_episodes(4242, &body, Some(&json!({"added": {"episodes": 3}, "not_found": "weird"})), "t"), None);
        // a movie: the one film counted, not listed under not_found
        assert!(movie_accepted(99, Some(&json!({"added": {"movies": 1}, "not_found": {"movies": [], "shows": [], "seasons": [], "episodes": []}}))));
        assert!(movie_accepted(99, Some(&json!({"added": {"movies": 1}}))));
        assert!(!movie_accepted(99, Some(&json!({"added": {"movies": 0}, "not_found": {"movies": [{"ids": {"trakt": 99}}]}}))), "not found");
        assert!(!movie_accepted(99, Some(&json!({"added": {"movies": 1}, "not_found": {"movies": [{"ids": {"imdb": "tt1"}}]}}))), "an entry without a Trakt id: cannot be told");
        assert!(!movie_accepted(99, Some(&json!({"added": {}}))), "no count");
        assert!(!movie_accepted(99, Some(&json!({"added": {"episodes": 1}}))), "a count of something else");
        assert!(!movie_accepted(99, None), "no answer");
    }

    #[test]
    fn foreign_not_found_items_invalidate_an_otherwise_matching_count() {
        let body = show_body(&[1, 2, 3]);
        for missing in [
            json!({"episodes": [{"season": 1, "number": 2}, {"season": 1, "number": 99}]}),
            json!({"episodes": [{"season": 1, "number": 4294967298u64}]}),
            json!({"shows": [{"ids": {"trakt": 4242}, "seasons": [{"number": 1, "episodes": [{"number": 2}, {"number": 99}]}]}]}),
            json!({"shows": [{"ids": {"trakt": 4242}, "seasons": [{"number": 1, "episodes": [{"number": 2}]}, {"number": 99}]}]}),
        ] {
            let answer = json!({"added": {"episodes": 2}, "not_found": missing});
            assert_eq!(accepted_episodes(4242, &body, Some(&answer), "t"), None, "{answer}");
        }
        let season = json!({"added": {"episodes": 0}, "not_found": {"shows": [{"ids": {"trakt": 4242}, "seasons": [{"number": 1}]}]}});
        assert_eq!(accepted_episodes(4242, &body, Some(&season), "t"), Some(vec![]));
    }

    /// Events come from the journal: only live `/sync/history` requests
    /// Trakt took and confirmed; a dry run, a rejected request, a watchlist
    /// write, an unanswered one and one with a partial answer give only
    /// what is confirmed (fix 1, H4).
    #[test]
    fn events_come_from_the_history_requests_trakt_took() {
        let db = Db::open_in_memory().unwrap();
        let work = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), name_cn: "测试".into(), eps: Some(12), ..Default::default() }).unwrap();
        store::save_mapping(
            &db,
            work,
            &MappingRow {
                status: MapStatus::Auto,
                kind: Some(Kind::Show),
                trakt_id: Some(4242),
                trakt_slug: "t".into(),
                trakt_title: "Test".into(),
                season: 1,
                episode_start: 1,
                trakt_season_eps: None,
                trakt_aired: None,
                airing: false,
                source: "date".into(),
                reasons: vec![],
                candidates: json!({}),
                updated_at: String::new(),
                version: 0,
                air_status: String::new(),
            },
        )
        .unwrap();
        store::set_account(&db, Some(("uuid-owner", "owner"))).unwrap();
        let version = store::mapping(&db, work).unwrap().unwrap().version;
        let target = Target { kind: Kind::Show, trakt_id: 4242, title: "Test (2020)".into() };
        let ops = vec![
            WriteOp::AddHistory { season: 1, episodes: vec![1, 2, 3], watched_at: BTreeMap::from([(2, "2026-11-28T12:00:00Z".to_string())]) },
            WriteOp::AddWatchlist { season: 1 },
        ];
        let plan = crate::model::Plan { ops: ops.clone(), ..Default::default() };
        let plan_id = store::insert_plan(&db, work, &target, &plan, version, "uuid-owner").unwrap();
        // a dry run first: nothing
        store::log_dry_run(&db, plan_id, "/sync/history", &show_body(&[9])).unwrap();
        assert!(events_for_plan(&db, plan_id).unwrap().is_empty());
        // the live session: history sent (three episodes counted), watchlist sent, another history rejected, one unanswered
        for (b, items) in parts(&target, &ops) {
            let id = store::journal_begin(&db, plan_id, &b.path, &b.body, &items).unwrap();
            store::journal_end(
                &db,
                id,
                "sent",
                Some(201),
                Some(&json!({"added": {"episodes": 3, "movies": 0}, "not_found": {"shows": [], "seasons": [], "episodes": [], "movies": []}})),
            )
            .unwrap();
        }
        let rejected = store::journal_begin(&db, plan_id, "/sync/history", &show_body(&[7]), &[]).unwrap();
        store::journal_end(&db, rejected, "rejected", Some(422), None).unwrap();
        store::journal_begin(&db, plan_id, "/sync/history", &show_body(&[8]), &[]).unwrap();
        let events = events_for_plan(&db, plan_id).unwrap();
        assert_eq!(events.len(), 3);
        let eps: Vec<u32> = events.iter().map(|e| e.episode.unwrap()).collect();
        assert_eq!(eps, vec![1, 2, 3]);
        assert_eq!(events[1].watched_at, "2026-11-28T12:00:00Z", "the watched_at sent to Trakt");
        assert!(events[0].watched_at.ends_with('Z') && events[0].watched_at != events[1].watched_at, "none sent: the time of the request");
        for e in &events {
            assert_eq!((e.kind.as_str(), e.trakt_id, e.bangumi_id, e.season, e.title.as_deref()), ("episode", Some(4242), Some(7), Some(1), Some("Test (2020)")));
            assert_eq!(e.event_id.len(), 32);
        }
        assert_eq!(events_for_plan(&db, plan_id).unwrap(), events, "read twice: the same events");
        // fix 1, H4: a 2xx whose answer lists episode 5 under not_found gives episode 4 only; one whose
        // answer has no count gives nothing; one with no answer kept gives nothing
        let plan2 = store::insert_plan(
            &db,
            work,
            &target,
            &crate::model::Plan { ops: vec![WriteOp::AddHistory { season: 1, episodes: vec![4, 5], watched_at: BTreeMap::new() }], ..Default::default() },
            version,
            "uuid-owner",
        )
        .unwrap();
        let id = store::journal_begin(&db, plan2, "/sync/history", &show_body(&[4, 5]), &[]).unwrap();
        store::journal_end(&db, id, "sent", Some(201), Some(&json!({"added": {"episodes": 1}, "not_found": {"shows": [{"ids": {"trakt": 4242}, "seasons": [{"number": 1, "episodes": [{"number": 5}]}]}], "seasons": [], "episodes": [], "movies": []}}))).unwrap();
        let id = store::journal_begin(&db, plan2, "/sync/history", &show_body(&[6]), &[]).unwrap();
        store::journal_end(&db, id, "sent", Some(201), Some(&json!({"added": {}}))).unwrap();
        let id = store::journal_begin(&db, plan2, "/sync/history", &show_body(&[10]), &[]).unwrap();
        store::journal_end(&db, id, "sent", Some(201), None).unwrap();
        let partial = events_for_plan(&db, plan2).unwrap();
        assert_eq!(partial.iter().map(|e| e.episode.unwrap()).collect::<Vec<_>>(), vec![4], "episode 5 was not found, 6 and 10 were not confirmed");
        // a movie: counted and confirmed
        let film = store::upsert_work(&db, &NewWork { bgm_id: None, name: "Film".into(), eps: Some(1), ..Default::default() }).unwrap();
        store::save_mapping(
            &db,
            film,
            &MappingRow {
                status: MapStatus::Auto,
                kind: Some(Kind::Movie),
                trakt_id: Some(99),
                trakt_slug: "f".into(),
                trakt_title: "Film".into(),
                season: 1,
                episode_start: 1,
                trakt_season_eps: None,
                trakt_aired: None,
                airing: false,
                source: "date".into(),
                reasons: vec![],
                candidates: json!({}),
                updated_at: String::new(),
                version: 0,
                air_status: String::new(),
            },
        )
        .unwrap();
        let fversion = store::mapping(&db, film).unwrap().unwrap().version;
        let ft = Target { kind: Kind::Movie, trakt_id: 99, title: String::new() };
        let fops = vec![WriteOp::AddMovieHistory { watched_at: Some("2026-11-27T00:00:00Z".into()) }];
        let fid = store::insert_plan(&db, film, &ft, &crate::model::Plan { ops: fops.clone(), ..Default::default() }, fversion, "uuid-owner").unwrap();
        for (b, items) in parts(&ft, &fops) {
            let id = store::journal_begin(&db, fid, &b.path, &b.body, &items).unwrap();
            store::journal_end(
                &db,
                id,
                "sent",
                Some(201),
                Some(&json!({"added": {"movies": 1, "episodes": 0}, "not_found": {"movies": [], "shows": [], "seasons": [], "episodes": []}})),
            )
            .unwrap();
        }
        let f = events_for_plan(&db, fid).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].kind.as_str(), f[0].trakt_id, f[0].season, f[0].episode, f[0].bangumi_id, f[0].title.as_deref()), ("movie", Some(99), None, None, None, Some("Film")));
        // the film not found (a 2xx all the same): nothing
        let fid2 = store::insert_plan(&db, film, &ft, &crate::model::Plan { ops: fops.clone(), ..Default::default() }, fversion, "uuid-owner").unwrap();
        for (b, items) in parts(&ft, &fops) {
            let id = store::journal_begin(&db, fid2, &b.path, &b.body, &items).unwrap();
            store::journal_end(
                &db,
                id,
                "sent",
                Some(201),
                Some(&json!({"added": {"movies": 0}, "not_found": {"movies": [{"ids": {"trakt": 99}}], "shows": [], "seasons": [], "episodes": []}})),
            )
            .unwrap();
        }
        assert!(events_for_plan(&db, fid2).unwrap().is_empty());
    }

    #[test]
    fn the_queue_retries_an_unacknowledged_watch() {
        for data in [json!({}), json!({"recorded": false, "duplicate": false})] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("q.json");
            let q = Queue::open(&path);
            let o = owner();
            let t0 = t("2026-11-29T10:00:00Z");
            q.enqueue_at(vec![ev("a")], &o, t0).unwrap();
            let http = Arc::new(Recorder::new(move |_| json_response(200, json!({"success": true, "data": data}))));
            let r = q.flush(&client(http.clone()), Some(&o), t0).unwrap();
            assert_eq!(r, Flush { retried: 1, ..Flush::default() });
            let q = Queue::open(&path);
            let status = q.status(Some(&o));
            assert_eq!(status.pending, 1);
            assert_eq!(status.last_error.as_deref(), Some("member-bad-answer"));
            assert_eq!(status.last_sent_at, None);
            let retry = Arc::new(Recorder::new(|_| ok(false)));
            let r = q.flush(&client(retry.clone()), Some(&o), t0 + Duration::minutes(1)).unwrap();
            assert_eq!(r, Flush { duplicates: 1, ..Flush::default() });
            assert_eq!(http.requests()[0].body, retry.requests()[0].body);
            assert!(q.is_empty());
        }
    }

    /// Sending: a 2xx (recorded or duplicate) takes the event out; a network
    /// failure keeps it with a wait and stops the round; 422 drops it; the
    /// watch limit waits an hour; the token refused waits an hour; the
    /// twentieth failure drops it. The file never holds the token.
    #[test]
    fn the_queue_retries_with_a_growing_wait_and_gives_up_in_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member").join("watch-queue.json");
        let q = Queue::open(&path);
        let o = owner();
        let me = Some(&o);
        let t0 = t("2026-11-29T10:00:00Z");
        assert_eq!(q.enqueue_at(vec![ev("a"), ev("b"), ev("a")], &o, t0).unwrap(), 2, "the same event is not queued twice");
        assert_eq!(q.enqueue_at(vec![ev("b"), ev("c")], &o, t0).unwrap(), 1);
        assert_eq!(q.len(), 3);
        let answers: Arc<StdMutex<Vec<Response>>> = Arc::new(StdMutex::new(vec![]));
        let a2 = answers.clone();
        let http = Arc::new(Recorder::new(move |_| {
            let mut a = a2.lock().unwrap();
            if a.is_empty() {
                ok(true)
            } else {
                a.remove(0)
            }
        }));
        let c = client(http.clone());
        // the network is down: the first is tried and fails; the round stops; all three wait a minute
        struct Down;
        impl crate::http::Http for Down {
            fn send(&self, _: &crate::http::Request) -> Result<Response> {
                anyhow::bail!("Connection refused")
            }
        }
        let down = {
            let s = MemoryStore::default();
            site::store_token(&s, DEV, TOKEN).unwrap();
            MemberClient::new(Arc::new(Down), &s, DEV, None).unwrap()
        };
        let r = q.flush(&down, me, t0).unwrap();
        assert_eq!(r, Flush { sent: 0, duplicates: 0, retried: 1, dropped: 0, held: 0, stopped_on: Some("member-network".into()) });
        let st = q.status(me);
        assert_eq!((st.pending, st.held), (3, 0));
        assert_eq!(st.last_error.as_deref(), Some("member-network"));
        assert!(st.items.iter().all(|p| p.next_at == "2026-11-29T10:01:00Z"), "{:?}", st.items);
        assert_eq!(st.items[0].attempts, 1);
        assert_eq!(st.items[1].attempts, 0, "not tried this round");
        assert!(!q.has_due(me, t0 + Duration::seconds(30)));
        assert!(q.has_due(me, t0 + Duration::minutes(1)));
        // nothing due: nothing sent
        assert_eq!(q.flush(&c, me, t0 + Duration::seconds(30)).unwrap(), Flush::default());
        assert!(http.requests().is_empty());
        // a minute later: a recorded, b a duplicate (both done), c refused as malformed (dropped)
        *answers.lock().unwrap() = vec![ok(true), ok(false), refused(422, "invalidRequest")];
        let r = q.flush(&c, me, t0 + Duration::minutes(1)).unwrap();
        assert_eq!(r, Flush { sent: 1, duplicates: 1, retried: 0, dropped: 1, held: 0, stopped_on: None });
        assert!(q.is_empty());
        let reqs = http.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].url, "https://admin-dev.example.test/api/v1/bot/desktop/watches");
        assert_eq!(reqs[0].method, crate::http::Method::Post);
        assert_eq!(reqs[0].body.clone().unwrap()["eventId"], "a");
        assert_eq!(q.status(me).last_sent_at.as_deref(), Some("2026-11-29T10:01:00Z"));
        // the watch limit: an hour; the token refused: an hour; busy: 30 s; a 5xx: the growing wait
        for (answer, code, wait) in [
            (refused(429, "watchLimit"), "member-watch-limit", Duration::hours(1)),
            (refused(401, "invalidDesktopToken"), "member-unauthorized", Duration::hours(1)),
            (refused(503, "desktopBusy"), "member-busy", Duration::seconds(30)),
            (refused(429, "tooManyRequests"), "member-rate-limited", Duration::minutes(2)),
        ] {
            let q = Queue::open(&dir.path().join(format!("{code}.json")));
            q.enqueue_at(vec![ev("d")], &o, t0).unwrap();
            *answers.lock().unwrap() = vec![answer];
            let r = q.flush(&c, me, t0).unwrap();
            assert_eq!(r.stopped_on.as_deref(), Some(code));
            assert_eq!(q.status(me).items[0].next_at, (t0 + wait).to_rfc3339_opts(chrono::SecondsFormat::Secs, true), "{code}");
        }
        // a 500 again and again: the waits grow, the twentieth try drops it
        let q = Queue::open(&dir.path().join("grow.json"));
        q.enqueue_at(vec![ev("e")], &o, t0).unwrap();
        let mut at = t0;
        let mut waits = vec![];
        for n in 1..=MAX_ATTEMPTS {
            *answers.lock().unwrap() = vec![refused(500, "boom")];
            let r = q.flush(&c, me, at).unwrap();
            if n < MAX_ATTEMPTS {
                assert_eq!(r.retried, 1, "try {n}");
                let next = t(&q.status(me).items[0].next_at);
                waits.push(next.signed_duration_since(at));
                at = next;
            } else {
                assert_eq!((r.retried, r.dropped), (0, 1), "the last try drops it");
                assert!(q.is_empty());
            }
        }
        assert_eq!(&waits[..6], &[Duration::minutes(1), Duration::minutes(5), Duration::minutes(15), Duration::hours(1), Duration::hours(6), Duration::hours(24)]);
        assert!(waits[6..].iter().all(|w| *w == Duration::hours(24)));
        // too old: dropped without being tried
        let q = Queue::open(&dir.path().join("old.json"));
        q.enqueue(vec![ev("f")], &o).unwrap();
        let n = http.requests().len();
        let far = Utc::now() + Duration::days(MAX_AGE_DAYS + 1);
        assert_eq!(q.flush(&c, me, far).unwrap().dropped, 1);
        assert_eq!(http.requests().len(), n);
        // the cap: the oldest leave
        let q = Queue::open(&dir.path().join("cap.json"));
        q.enqueue((0..MAX_QUEUE + 5).map(|i| ev(&format!("e{i}"))).collect(), &o).unwrap();
        assert_eq!(q.len(), MAX_QUEUE);
        assert_eq!(q.status(me).items[0].event.event_id, "e5");
        // the file: read back by a new Queue, and nothing secret in it
        let text = std::fs::read_to_string(dir.path().join("cap.json")).unwrap();
        assert!(!text.contains("ydt_") && !text.contains("Bearer"));
        assert_eq!(Queue::open(&dir.path().join("cap.json")).len(), MAX_QUEUE);
        q.clear().unwrap();
        assert!(Queue::open(&dir.path().join("cap.json")).is_empty());
        // a broken file is an empty queue
        std::fs::write(dir.path().join("broken.json"), b"{not json").unwrap();
        assert!(Queue::open(&dir.path().join("broken.json")).is_empty());
    }

    /// Without a member token the events wait and nothing is sent (the
    /// token may be pasted later); the Trakt write they belong to is done
    /// regardless.
    #[test]
    fn without_a_token_nothing_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(&dir.path().join("q.json"));
        let o = owner();
        let t0 = t("2026-11-29T10:00:00Z");
        q.enqueue_at(vec![ev("a")], &o, t0).unwrap();
        let http = Arc::new(Recorder::new(|_| ok(true)));
        let c = MemberClient::new(http.clone(), &MemoryStore::default(), DEV, None).unwrap();
        let r = q.flush(&c, Some(&o), t0).unwrap();
        assert_eq!(r.retried, 1);
        assert_eq!(r.stopped_on.as_deref(), Some("member-not-member"));
        assert!(http.requests().is_empty());
        assert_eq!(q.len(), 1);
    }

    /// Fix 1, H3: an event is sent only as the identity it was queued for.
    /// Another member's token (or no confirmed identity, or an event left
    /// by a version that kept no owner) holds it: nothing goes out, it is
    /// shown as held, and it is sent once that very identity is back.
    #[test]
    fn fix1_h3_an_event_of_another_identity_is_held_and_never_sent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.json");
        let q = Queue::open(&path);
        let a = owner();
        let b = Owner { member_id: "m-2".into(), ..owner() };
        let other_trakt = Owner { trakt_account: "uuid-someone".into(), ..owner() };
        let other_admin = Owner { admin_origin: "https://admin.other.example:443".into(), ..owner() };
        let t0 = t("2026-11-29T10:00:00Z");
        q.enqueue_at(vec![ev("a1"), ev("a2")], &a, t0).unwrap();
        let http = Arc::new(Recorder::new(|_| ok(true)));
        let c = client(http.clone());
        // member B logged in meanwhile: A's events are held, nothing is sent with B's token
        for (who, why) in [(Some(&b), "another member"), (None, "no identity confirmed"), (Some(&other_trakt), "another Trakt account"), (Some(&other_admin), "another admin")] {
            let r = q.flush_with(&c, who, t0, true).unwrap();
            assert_eq!(r, Flush { held: 2, ..Flush::default() }, "{why}");
            assert!(http.requests().is_empty(), "{why}: nothing left");
            let st = q.status(who);
            assert_eq!((st.pending, st.held), (0, 2), "{why}");
            assert!(st.items.iter().all(|p| p.held && p.attempts == 0), "{why}");
        }
        // the file says whose they are, and nothing secret
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"member_id\": \"m-1\"") && text.contains("uuid-owner") && !text.contains("ydt_"));
        // an event left by a version before fix 1 (no owner): held for good
        let mut saved: Value = serde_json::from_str(&text).unwrap();
        saved["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"event": ev("old").body_as_saved(), "attempts": 0, "next_at": "2026-11-29T10:00:00Z", "created_at": "2026-11-29T10:00:00Z", "last_error": null}));
        std::fs::write(&path, saved.to_string()).unwrap();
        let q = Queue::open(&path);
        assert_eq!(q.len(), 3);
        // A is back: A's two go out, the ownerless one stays held
        let r = q.flush_with(&c, Some(&a), t0, true).unwrap();
        assert_eq!(r, Flush { sent: 2, held: 1, ..Flush::default() });
        assert_eq!(http.requests().len(), 2);
        let st = q.status(Some(&a));
        assert_eq!((st.pending, st.held), (0, 1));
        assert_eq!(st.items[0].event.event_id, "old");
        assert!(st.items[0].owner.is_none() && st.items[0].held);
        // logout drops everything, held or not
        q.clear().unwrap();
        assert!(q.is_empty());
    }

    /// Fix 2, H3: a round sends with one credential snapshot and asks
    /// before each send whether it is still the one of record. The order is
    /// controlled: the stand-in flips the record while it answers the first
    /// event (the token was saved anew meanwhile); the second and third are
    /// then held — not tried, not sent with the old token nor with a new
    /// one — and the round says why. Every send carries `expectedMemberId`
    /// and `traktUuid`. Once the record is back, they go.
    #[test]
    fn fix2_h3_a_round_stops_and_holds_the_rest_once_its_credential_is_no_longer_the_one_of_record() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(&dir.path().join("q.json"));
        let o = owner();
        let t0 = t("2026-11-29T10:00:00Z");
        q.enqueue_at(vec![ev("a"), ev("b"), ev("c")], &o, t0).unwrap();
        // the record: the token set the identity was confirmed for; the stand-in changes it while answering the first event
        let record = Arc::new(StdMutex::new("set-1".to_string()));
        let r2 = record.clone();
        let http = Arc::new(Recorder::new(move |_| {
            *r2.lock().unwrap() = "set-2".into();
            ok(true)
        }));
        let c = client(http.clone());
        let snapshot = "set-1".to_string();
        let still = || *record.lock().unwrap() == snapshot;
        let r = q.flush_round(&c, Some(&o), t0, true, &still).unwrap();
        assert_eq!(r, Flush { sent: 1, held: 2, stopped_on: Some(CREDENTIALS_CHANGED.into()), ..Flush::default() });
        let reqs = http.requests();
        assert_eq!(reqs.len(), 1, "only the first event left; the rest was held, with no token at all");
        let body = reqs[0].body.clone().unwrap();
        assert_eq!((body["eventId"].as_str(), body["expectedMemberId"].as_str(), body["traktUuid"].as_str()), (Some("a"), Some("m-1"), Some("uuid-owner")));
        let st = q.status(Some(&o));
        assert_eq!(st.items.len(), 2);
        assert!(st.items.iter().all(|p| p.attempts == 0 && p.next_at == "2026-11-29T10:00:00Z"), "not tried, no wait added: {:?}", st.items);
        assert!(st.items.iter().all(|p| !p.held), "to the identity confirmed now they are its own again (the status is per view)");
        // the record is back to the snapshot's: the rest goes out
        *record.lock().unwrap() = "set-1".into();
        let http2 = Arc::new(Recorder::new(|_| ok(true)));
        let c2 = client(http2.clone());
        let r = q.flush_round(&c2, Some(&o), t0, true, &|| true).unwrap();
        assert_eq!(r, Flush { sent: 2, ..Flush::default() });
        assert_eq!(http2.requests().iter().map(|r| r.body.clone().unwrap()["eventId"].as_str().unwrap().to_string()).collect::<Vec<_>>(), vec!["b", "c"]);
        assert!(http2.requests().iter().all(|r| r.body.as_ref().unwrap()["expectedMemberId"] == "m-1" && r.body.as_ref().unwrap()["traktUuid"] == "uuid-owner"));
        assert!(q.is_empty());
        // the record already gone before the round: nothing is tried at all
        q.enqueue_at(vec![ev("d")], &o, t0).unwrap();
        let http3 = Arc::new(Recorder::new(|_| ok(true)));
        let r = q.flush_round(&client(http3.clone()), Some(&o), t0, true, &|| false).unwrap();
        assert_eq!(r, Flush { held: 1, stopped_on: Some(CREDENTIALS_CHANGED.into()), ..Flush::default() });
        assert!(http3.requests().is_empty());
        assert_eq!(q.len(), 1);
    }

    /// Fix 3 (review 3, High 1): one round at a time, and the queue is not
    /// locked while a request is out. The stand-in holds the first answer
    /// until the test lets it go; meanwhile a second round is told the round
    /// is running (nothing tried, nothing changed), the queue still answers
    /// `status` and takes a new event at once, and `still_current` — which
    /// in the app takes the credentials lock — runs with the state lock
    /// free (here it takes that very lock itself). Once the answer comes the
    /// round finishes; the event enqueued meanwhile waits for the next round.
    /// Every wait has a timeout: a regression fails, it does not hang.
    #[test]
    fn fix3_one_round_at_a_time_and_the_queue_stays_free_while_a_request_is_out() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        let within = std::time::Duration::from_secs(10);
        let dir = tempfile::tempdir().unwrap();
        let q = Arc::new(Queue::open(&dir.path().join("q.json")));
        let o = owner();
        let t0 = t("2026-11-29T10:00:00Z");
        q.enqueue_at(vec![ev("a"), ev("b")], &o, t0).unwrap();
        // the stand-in: the first request says it left, then waits to be let go
        let (left_tx, left) = mpsc::channel::<()>();
        let (go_tx, go) = mpsc::channel::<()>();
        let go = StdMutex::new(go);
        let first = AtomicBool::new(true);
        let http = Arc::new(Recorder::new(move |_| {
            if first.swap(false, Ordering::SeqCst) {
                left_tx.send(()).unwrap();
                go.lock().unwrap().recv_timeout(within).expect("the held request should have been released");
            }
            ok(true)
        }));
        let c = client(http.clone());
        let (done_tx, done) = mpsc::channel();
        let (q2, o2) = (q.clone(), o.clone());
        std::thread::spawn(move || {
            // still_current as the app has it takes another lock; the queue's own state lock stands in for it
            let still = || q2.len() > 0;
            done_tx.send(q2.flush_round(&c, Some(&o2), t0, true, &still)).unwrap();
        });
        left.recv_timeout(within).expect("the first request should have left");
        // another round now: told the round is running, nothing tried
        let http2 = Arc::new(Recorder::new(|_| ok(true)));
        let r = q.flush_round(&client(http2.clone()), Some(&o), t0, true, &|| true).unwrap();
        assert_eq!(r, Flush { stopped_on: Some(ROUND_RUNNING.into()), ..Flush::default() });
        assert!(http2.requests().is_empty());
        // the queue answers while the request is out: a is being tried (counted), b untouched; a new event goes in
        let st = q.status(Some(&o));
        assert_eq!(st.items.iter().map(|p| (p.event.event_id.as_str(), p.attempts)).collect::<Vec<_>>(), vec![("a", 1), ("b", 0)]);
        assert_eq!(q.enqueue_at(vec![ev("c")], &o, t0).unwrap(), 1);
        // let the answer come: the round finishes a and b; c was not part of it
        go_tx.send(()).unwrap();
        let r = done.recv_timeout(within).expect("the round should have ended").unwrap();
        assert_eq!(r, Flush { sent: 2, ..Flush::default() });
        assert_eq!(http.requests().iter().map(|r| r.body.clone().unwrap()["eventId"].as_str().unwrap().to_string()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(q.status(Some(&o)).items.iter().map(|p| p.event.event_id.clone()).collect::<Vec<_>>(), vec!["c"]);
        // the next round takes c
        let r = q.flush_round(&client(http2.clone()), Some(&o), t0, true, &|| true).unwrap();
        assert_eq!(r, Flush { sent: 1, ..Flush::default() });
        assert!(q.is_empty());
    }

    impl WatchEvent {
        /// The event as the queue file keeps it (snake_case fields).
        fn body_as_saved(&self) -> Value {
            serde_json::to_value(self).unwrap()
        }
    }
}
