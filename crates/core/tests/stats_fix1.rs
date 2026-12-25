//! Phase 3b fix 1: the review-1 High findings of the statistics, each as a
//! test that fails on `093c338` and passes with the fix (docs/phase3b-report.md
//! §8). An integration test: it only needs the public API. Everything runs against stand-ins: no network, no credential store.

use anime_core::db::Db;
use anime_core::http::{json_response, Method, Recorder, Request, Response};
use anime_core::model::{Kind, MapStatus, Mapping, UnitCut};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::stats::*;
use anime_core::store::{self, Shelf};
use anime_core::trakt::{Trakt, TOKEN_KEY};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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

fn snapshot(history: Vec<HistoryItem>) -> Snapshot {
    Snapshot { account: "u1".into(), fetched_at: at("2026-11-29T13:00:00Z"), activities: Activities::default(), history, ratings: vec![], skipped: 0 }
}

/// A finished season, no cut: the planner would write every episode of the unit.
fn mapped(trakt_id: u64, season: u32, episode_start: u32, aired: Option<Vec<u32>>) -> Mapped {
    Mapped { kind: Kind::Show, trakt_id, season, episode_start, aired: aired.map(|a| a.into_iter().collect()), keep: None, writable: true, finished_air: true, aired_as_of: None }
}

fn work(id: i64, title: &str, shelf: Option<Shelf>, eps: Option<u32>, mapping: Option<Mapped>) -> ShelfWork {
    ShelfWork { id, title: title.into(), shelf, eps, mapping_status: mapping.as_ref().map(|_| MapStatus::Manual), mapping, local_watched: BTreeSet::new(), last_local_at: None }
}

fn build(range: Range, s: &Snapshot, works: &[ShelfWork]) -> Dashboard {
    dashboard(range, Scope::Shelf, Inputs { snapshot: Some(s), works, resume: vec![], now: now(), logged_in: true })
}

fn token(access: &str) -> String {
    json!({"access_token": access, "refresh_token": format!("R{access}"), "created_at": Utc::now().timestamp(), "expires_in": 7776000}).to_string()
}

// ------------------------------------------------------------ H3: Trakt sends the history newest first

/// Trakt lists the history newest first. 追完 goes by the *earliest* play of
/// every episode (a rewatch this season of a work finished last season does
/// not finish it again), while the order of the progress list and 停滯 go by
/// the *latest* play (a rewatch yesterday is activity).
#[test]
fn h3_newest_first_history_finishes_by_the_earliest_play_and_stalls_by_the_latest() {
    let a = work(1, "A", Some(Shelf::Watched), Some(2), Some(mapped(42, 1, 1, None)));
    let b = work(2, "B", Some(Shelf::Watching), Some(12), Some(mapped(43, 1, 1, None)));
    let c = work(3, "C", Some(Shelf::Watching), Some(12), Some(mapped(44, 1, 1, None)));
    // newest first, as Trakt answers
    let s = snapshot(vec![
        ep(6, 43, 1, 3, "2026-11-28T12:00:00Z"), // B rewatched episode 3 yesterday
        ep(5, 44, 1, 1, "2026-11-20T12:00:00Z"), // C's only play
        ep(4, 42, 1, 2, "2026-10-09T00:00:00Z"), // A: episode 2 again, this season (a rewatch)
        ep(3, 43, 1, 3, "2026-10-01T12:00:00Z"), // B: episode 3 first seen 59 days ago
        ep(2, 42, 1, 2, "2026-08-01T00:00:00Z"), // A finished last season
        ep(1, 42, 1, 1, "2026-07-01T00:00:00Z"),
    ]);
    let d = build(Range::Season, &s, &[a, b, c]);
    assert_eq!((d.finished, d.finished_previous), (0, Some(1)), "A was finished last season; the rewatch does not finish it again");
    assert_eq!(d.episodes.rewatches, 2, "A's episode 2 and B's episode 3 were seen before");
    assert!(d.stalled.is_empty(), "B played yesterday: {:?}", d.stalled);
    assert_eq!(d.progress.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), vec!["B", "C"], "newest activity first");
    assert_eq!(d.progress[0].last_at, Some(at("2026-11-28T12:00:00Z")));
    // the same history oldest first gives the same answers
    let mut oldest_first = s.clone();
    oldest_first.history.reverse();
    let d2 = build(
        Range::Season,
        &oldest_first,
        &[
            work(1, "A", Some(Shelf::Watched), Some(2), Some(mapped(42, 1, 1, None))),
            work(2, "B", Some(Shelf::Watching), Some(12), Some(mapped(43, 1, 1, None))),
            work(3, "C", Some(Shelf::Watching), Some(12), Some(mapped(44, 1, 1, None))),
        ],
    );
    assert_eq!((d2.finished, d2.finished_previous, d2.stalled.len(), d2.progress[0].title.as_str()), (0, Some(1), 0, "B"));
}

// ------------------------------------------------------------ H4: two works whose mappings overlap

/// Two works on the shelf confirmed to the same season with overlapping
/// ranges (A: count unknown, from Trakt episode 1; B: from episode 13). A
/// play of episode 13 is both A's 13th and B's 1st: each work's progress and
/// 待同步 see it, whichever is listed first; the account-level count is one
/// episode.
#[test]
fn h4_a_play_shared_by_overlapping_mappings_reaches_every_work() {
    let a = work(1, "A", Some(Shelf::Watching), None, Some(mapped(42, 1, 1, None)));
    let mut b = work(2, "B", Some(Shelf::Watching), Some(12), Some(mapped(42, 1, 13, Some((13..=24).collect()))));
    b.local_watched = [1].into_iter().collect();
    let s = snapshot(vec![ep(1, 42, 1, 13, "2026-10-05T12:00:00Z")]);
    for works in [vec![a.clone(), b.clone()], vec![b.clone(), a.clone()]] {
        let d = build(Range::Season, &s, &works);
        let pa = d.progress.iter().find(|p| p.title == "A").unwrap();
        let pb = d.progress.iter().find(|p| p.title == "B").unwrap();
        assert_eq!((pa.watched, pb.watched), (1, 1), "both works have the play: {:?}", d.progress);
        assert_eq!((pb.pending, d.pending_sync), (0, 0), "B's local episode 1 is on Trakt as episode 13");
        assert_eq!(pb.behind, Some(11));
        assert_eq!(d.episodes.distinct, 1, "one Trakt episode, counted once");
        assert_eq!(d.bars.iter().map(|b| b.count).sum::<u32>(), 1, "one play in the bars");
    }
}

// ------------------------------------------------------------ H5: the write rules' cut

/// The planner's cut of a unit, shared with the statistics.
#[test]
fn h5_the_unit_cut_is_the_planners() {
    let m = |unit_eps: Option<u32>, trakt_season_eps: Option<u32>, target_eps: Option<u32>, airing: bool, air_unknown: bool| Mapping {
        status: MapStatus::Manual,
        kind: Kind::Show,
        trakt_id: 44,
        season: 1,
        episode_start: 1,
        unit_eps,
        trakt_season_eps,
        target_eps,
        trakt_aired: None,
        airing,
        air_unknown,
    };
    // E2: Bangumi 13, Trakt 12 → episode 13 is a special
    let cut = m(Some(13), Some(12), None, false, false).unit_cut();
    assert_eq!(cut.keep, Some(12));
    assert_eq!(cut.e2.map(|e| (e.extra, e.keep, e.unit)), Some((1, 12, 13)));
    assert!(cut.refused.is_none() && cut.writable(12) && !cut.writable(13));
    // the target cuts too
    let cut = m(Some(12), Some(12), Some(10), false, false).unit_cut();
    assert_eq!((cut.keep, cut.target), (Some(10), Some((10, 12))));
    // too many extras: the unit is refused
    let cut = m(Some(16), Some(12), None, false, false).unit_cut();
    assert!(cut.refused.is_some() && !cut.writable(1));
    // no Trakt count: refused; airing: no cut at all; a movie: no cut
    assert!(m(Some(12), None, None, false, false).unit_cut().refused.is_some());
    assert_eq!(m(Some(13), Some(12), None, true, false).unit_cut(), UnitCut::default());
    assert_eq!(Mapping { kind: Kind::Movie, ..m(None, None, None, false, false) }.unit_cut(), UnitCut::default());
}

/// A finished work with 13 Bangumi episodes whose Trakt season has 12: the
/// write rules skip episode 13 as a special for good, so it is never 待同步
/// and the work is 追完 with 12 on Trakt. An airing work's locally watched
/// episode that Trakt has not listed yet waits for Trakt (unlisted), not
/// for 待確認寫入. A local file numbered past the unit is nowhere.
#[test]
fn h5_specials_the_write_rules_skip_are_not_pending_and_do_not_block_finishing() {
    let e2 = Mapping {
        status: MapStatus::Manual,
        kind: Kind::Show,
        trakt_id: 44,
        season: 1,
        episode_start: 1,
        unit_eps: Some(13),
        trakt_season_eps: Some(12),
        target_eps: None,
        trakt_aired: Some((1..=12).collect()),
        airing: false,
        air_unknown: false,
    };
    let mut e = work(1, "E", Some(Shelf::Watching), Some(13), Some(Mapped::of(&e2, None)));
    e.local_watched = (1..=14).collect(); // 13 is the special, 14 a stray file
    let airing = Mapping {
        status: MapStatus::Auto,
        kind: Kind::Show,
        trakt_id: 45,
        season: 1,
        episode_start: 1,
        unit_eps: Some(12),
        trakt_season_eps: Some(12),
        target_eps: None,
        trakt_aired: Some((1..=5).collect()),
        airing: true,
        air_unknown: false,
    };
    let mut f = work(2, "F", Some(Shelf::Watching), Some(12), Some(Mapped::of(&airing, None)));
    f.local_watched = (1..=6).collect();
    let mut history: Vec<HistoryItem> = (1..=12).map(|n| ep(n as u64, 44, 1, n, &format!("2026-10-{:02}T12:00:00Z", n))).collect();
    history.extend((1..=4).map(|n| ep(100 + n as u64, 45, 1, n, &format!("2026-11-{:02}T12:00:00Z", n))));
    let d = build(Range::Season, &snapshot(history), &[e, f]);
    let pe = d.progress.iter().find(|p| p.title == "E").unwrap();
    assert_eq!((pe.pending, pe.unlisted, pe.watched, pe.total), (0, 0, 12, Some(13)), "the special and the stray file wait for nothing: {pe:?}");
    assert_eq!(d.finished, 1, "E is finished with its 12 writable episodes on Trakt");
    let pf = d.progress.iter().find(|p| p.title == "F").unwrap();
    assert_eq!((pf.pending, pf.unlisted, pf.behind), (1, 1, Some(1)), "episode 5 can be written now, episode 6 is not on Trakt's list yet: {pf:?}");
    assert_eq!(d.pending_sync, 1, "only what 待確認寫入 can send");
}

// ------------------------------------------------------------ H8: 落後 is a set difference

/// The aired list says 1–3; Trakt has plays of 1 and 4 (the aired list is
/// older than the play of 4). 落後 is |aired − watched| = 2, not 3 − 2 = 1;
/// with plays of 4, 5, 6 only it is 3, not "跟上".
#[test]
fn h8_behind_is_the_aired_episodes_without_a_play() {
    let mut m = mapped(42, 1, 1, Some(vec![1, 2, 3]));
    m.aired_as_of = Some("2026-11-20T00:00:00Z".into());
    let w = work(1, "A", Some(Shelf::Watching), Some(12), Some(m));
    let d = build(Range::Season, &snapshot(vec![ep(1, 42, 1, 1, "2026-10-05T12:00:00Z"), ep(2, 42, 1, 4, "2026-11-25T12:00:00Z")]), std::slice::from_ref(&w));
    let p = &d.progress[0];
    assert_eq!((p.watched, p.aired, p.behind), (2, Some(3), Some(2)), "{p:?}");
    assert_eq!(p.aired_as_of.as_deref(), Some("2026-11-20T00:00:00Z"), "the page can say how old the aired list is");
    let d = build(Range::Season, &snapshot((4..=6).map(|n| ep(n as u64, 42, 1, n, "2026-11-25T12:00:00Z")).collect()), &[w]);
    assert_eq!(d.progress[0].behind, Some(3), "none of the aired episodes was watched");
}

// ------------------------------------------------------------ H1: the read belongs to one login

fn trakt(http: Arc<Recorder>, secrets: Arc<dyn SecretStore>) -> Trakt {
    Trakt::new(http, secrets, "cid", "").unpaced()
}

/// A short Trakt: activities, one page of episodes, nothing else.
fn small_trakt(on_request: impl Fn(&Request) + Send + std::marker::Sync + 'static) -> Arc<Recorder> {
    Arc::new(Recorder::new(move |r| {
        on_request(r);
        let path = r.url.trim_start_matches("https://api.trakt.tv");
        if path.starts_with("/sync/last_activities") {
            return json_response(200, json!({"episodes": {"watched_at": "a1"}}));
        }
        if path.starts_with("/sync/history/episodes") {
            let page2 = path.contains("page=2");
            let mut resp = json_response(
                200,
                json!([{"id": if page2 { 2 } else { 1 }, "watched_at": "2026-10-05T12:00:00Z", "type": "episode", "episode": {"season": 1, "number": 1}, "show": {"title": "S", "ids": {"trakt": 42}}}]),
            );
            resp.headers.push(("X-Pagination-Page-Count".into(), "2".into()));
            return resp;
        }
        json_response(200, json!([]))
    }))
}

/// A credential store that, the first time the token is read, becomes the
/// store of another login: B logged in (and the database says so) between
/// the account id and the token — the review's first scenario. (Fix 2 reads
/// the token together with the account id and the generation under the
/// login's lock: B's completed login is then simply the login the session
/// opens in.)
struct SwitchingStore {
    inner: MemoryStore,
    db_path: std::path::PathBuf,
    switched: AtomicBool,
}

impl SecretStore for SwitchingStore {
    fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
        if key == TOKEN_KEY && !self.switched.swap(true, Ordering::SeqCst) {
            let db = Db::open(&self.db_path)?;
            store::set_account(&db, Some(("u2", "b")))?;
            self.inner.set(TOKEN_KEY, &token("B"))?;
        }
        self.inner.get(key)
    }
    fn set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.inner.set(key, value)
    }
    fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.inner.delete(key)
    }
    fn keys(&self) -> anyhow::Result<Vec<String>> {
        self.inner.keys()
    }
}

#[test]
fn h1_an_account_switch_between_the_account_id_and_the_token_sends_nothing_and_keeps_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.sqlite3");
    let db = Db::open(&path).unwrap();
    store::set_account(&db, Some(("u1", "a"))).unwrap();
    let secrets = SwitchingStore { inner: MemoryStore::default(), db_path: path.clone(), switched: AtomicBool::new(false) };
    secrets.inner.set(TOKEN_KEY, &token("A")).unwrap();
    let http = small_trakt(|_| ());
    let t = trakt(http.clone(), Arc::new(secrets));
    // B's login was complete (row and token) before the session took its one consistent look: the
    // session is B's (3b fix 2) — fix 1 saw A's row first and stopped with SessionChanged; either way
    // nothing of B's is asked for or kept under A
    let r = refresh(&db, &t, at("2026-11-29T13:00:00Z"), true).unwrap();
    assert!(load_snapshot(&db, "u1").unwrap().is_none(), "no snapshot of B's data under A");
    assert_eq!(store::login_generation(&db).unwrap(), 2, "B is logged in now");
    assert_eq!(r, Refresh::Updated { history: 2, ratings: 0 }, "the read opened in B's login");
    assert!(http.requests().iter().all(|r| r.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer B")), "every request was B's own");
    assert_eq!(load_snapshot(&db, "u2").unwrap().unwrap().history.len(), 2);
}

/// The login moves while the pages are being read (after page 1 of the
/// episodes): page 2 is not asked, the snapshot is not committed under A,
/// and the check time already written does not hide the next read.
#[test]
fn h1_an_account_switch_between_two_pages_stops_the_read_and_commits_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.sqlite3");
    let db = Db::open(&path).unwrap();
    store::set_account(&db, Some(("u1", "a"))).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &token("A")).unwrap();
    let other = Mutex::new(Db::open(&path).unwrap());
    let flip_secrets = secrets.clone();
    let flipped = AtomicBool::new(false);
    let http = small_trakt(move |r| {
        if r.url.contains("/sync/history/episodes") && r.url.contains("page=1") && !flipped.swap(true, Ordering::SeqCst) {
            // B logs in while A's history is being read: the token and the account are B's now
            store::set_account(&other.lock().unwrap(), Some(("u2", "b"))).unwrap();
            flip_secrets.set(TOKEN_KEY, &token("B")).unwrap();
        }
    });
    let t = trakt(http.clone(), secrets);
    let now = at("2026-11-29T13:00:00Z");
    assert_eq!(refresh(&db, &t, now, true).unwrap(), Refresh::SessionChanged);
    let urls: Vec<String> = http.requests().iter().map(|r| r.url.clone()).collect();
    assert_eq!(urls.len(), 2, "activities and page 1 only: {urls:?}");
    assert!(!urls.iter().any(|u| u.contains("page=2")), "page 2 was asked after the login changed: {urls:?}");
    assert!(load_snapshot(&db, "u1").unwrap().is_none(), "nothing committed for A");
    assert!(load_snapshot(&db, "u2").unwrap().is_none());
    // the next read is B's; a same-generation read is not throttled by A's check
    assert_eq!(refresh(&db, &t, now + Duration::seconds(1), false).unwrap(), Refresh::Updated { history: 2, ratings: 0 });
    assert_eq!(load_snapshot(&db, "u2").unwrap().unwrap().account, "u2");
    assert!(http.requests().iter().skip(2).all(|r| r.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer B")), "every request after the switch is B's own");
    assert_eq!(http.count(Method::Post), 0);
}

// ------------------------------------------------------------ H7: more than 20,000 plays

/// A stand-in Trakt whose history has `plays` (newest first), paginated as
/// Trakt does, honouring `start_at` / `end_at`, with the page and item
/// count headers.
fn long_trakt(plays: Vec<(DateTime<Utc>, Value)>) -> Arc<Recorder> {
    Arc::new(Recorder::new(move |r| {
        let path = r.url.trim_start_matches("https://api.trakt.tv");
        if path.starts_with("/sync/last_activities") {
            return json_response(200, json!({"episodes": {"watched_at": "e1"}}));
        }
        if path.starts_with("/sync/history/episodes") {
            let q: std::collections::HashMap<String, String> = url::Url::parse(&r.url).unwrap().query_pairs().into_owned().collect();
            let page: usize = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
            let limit: usize = q.get("limit").and_then(|p| p.parse().ok()).unwrap_or(10);
            let bound = |k: &str| q.get(k).map(|s| DateTime::parse_from_rfc3339(s).unwrap_or_else(|_| panic!("bad {k}: {s}")).to_utc());
            let (start, end) = (bound("start_at"), bound("end_at"));
            let hits: Vec<&Value> = plays.iter().filter(|(t, _)| start.is_none_or(|s| *t >= s) && end.is_none_or(|e| *t <= e)).map(|(_, v)| v).collect();
            let pages = hits.len().div_ceil(limit).max(1);
            let body: Vec<Value> = hits.iter().skip((page - 1) * limit).take(limit).map(|v| (*v).clone()).collect();
            let mut resp: Response = json_response(200, Value::Array(body));
            resp.headers.push(("X-Pagination-Page-Count".into(), pages.to_string()));
            resp.headers.push(("X-Pagination-Item-Count".into(), hits.len().to_string()));
            return resp;
        }
        json_response(200, json!([]))
    }))
}

/// 20,150 episode plays: 20,000 in ten days (more than 200 pages even in a
/// 90-day window) and 150 spread over the three years before. Trakt reports
/// 202 pages for the whole list; the read goes by date windows, halving the
/// one that is still too long, and commits one complete snapshot with every
/// play once.
#[test]
fn h7_a_history_over_twenty_thousand_plays_is_read_by_date_windows_and_committed_whole() {
    let now = at("2026-11-29T13:00:00Z");
    let mut plays: Vec<(DateTime<Utc>, Value)> = vec![];
    let mut id = 0u64;
    let mut push = |t: DateTime<Utc>, plays: &mut Vec<(DateTime<Utc>, Value)>| {
        id += 1;
        plays.push((t, json!({"id": id, "watched_at": t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true), "type": "episode", "episode": {"season": 1, "number": (id % 12 + 1)}, "show": {"title": "S", "ids": {"trakt": 42}}})));
    };
    for i in 0..20_000i64 {
        push(now - Duration::minutes(i), &mut plays); // the last ~14 days, 20,000 plays
    }
    for i in 0..150i64 {
        push(now - Duration::days(30 + i * 7), &mut plays); // three years back, one a week
    }
    plays.sort_by(|a, b| b.0.cmp(&a.0)); // newest first, as Trakt answers
    let total = plays.len();
    let http = long_trakt(plays);
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &token("A")).unwrap();
    let t = trakt(http.clone(), secrets);
    let db = Db::open_in_memory().unwrap();
    store::set_account(&db, Some(("u1", "a"))).unwrap();
    assert_eq!(refresh(&db, &t, now, true).unwrap(), Refresh::Updated { history: total, ratings: 0 });
    let s = load_snapshot(&db, "u1").unwrap().unwrap();
    assert_eq!(s.history.len(), total);
    let ids: BTreeSet<u64> = s.history.iter().map(|h| h.id).collect();
    assert_eq!(ids.len(), total, "every play once, none twice at a window boundary");
    let reqs = http.requests();
    assert!(reqs.iter().all(|r| r.method == Method::Get));
    // 202 pages of plays plus the probe and a handful of window probes: well under twice the pages
    assert!(reqs.len() < 2 * (total / 100 + 2), "{} requests", reqs.len());
    assert!(reqs.iter().any(|r| r.url.contains("start_at=")), "the history was read by date windows");
    // the whole-list probe stopped after its first page
    assert_eq!(reqs.iter().filter(|r| r.url.contains("/sync/history/episodes") && !r.url.contains("start_at=")).count(), 1);
}
