//! Phase 3b fix 2: the review-2 High findings still open after fix 1 (H1, H5),
//! each as a test that fails on `2088bba` and passes with the fix
//! (docs/phase3b-report.md §10). An integration test over the public API
//! only, so the same file runs on the old commit. Everything runs against
//! stand-ins: a throw-away SQLite file, an in-memory credential store, a
//! recorded HTTP client. No network, no Credential Manager, no Trakt.
//!
//! The H1 tests drive the order the review described: a login or logout
//! that has already written the credential store but whose database row is
//! not committed yet (the app writes both inside one IMMEDIATE transaction;
//! here a second connection holds that transaction open for a moment), while
//! the statistics are at the step the review named.

use anime_core::db::Db;
use anime_core::http::{json_response, Method, Recorder, Request};
use anime_core::model::{Kind, MapStatus, Mapping};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::stats::*;
use anime_core::store::{self, Shelf};
use anime_core::trakt::{Trakt, TOKEN_KEY};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::json;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock, Weak};
use std::thread;
use std::time::Duration as StdDuration;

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

fn work(id: i64, title: &str, eps: Option<u32>, mapping: Mapped) -> ShelfWork {
    ShelfWork {
        id,
        title: title.into(),
        shelf: Some(Shelf::Watching),
        eps,
        mapping_status: Some(MapStatus::Manual),
        mapping: Some(mapping),
        local_watched: BTreeSet::new(),
        last_local_at: None,
    }
}

fn build(range: Range, s: &Snapshot, works: &[ShelfWork]) -> Dashboard {
    dashboard(range, Scope::Shelf, Inputs { snapshot: Some(s), works, resume: vec![], now: now(), logged_in: true })
}

// ------------------------------------------------------------ H5: 追完 and 停滯 share the cut

/// The review's example: 13 Bangumi episodes, a Trakt season of 12 (the
/// 13th is a special the write rules skip for good), the 12 watched on Trakt
/// three weeks ago, nothing since. 追完 counts it (fix 1); 停滯 must not list
/// it too — a finished work has nothing to be stalled from. The same work
/// with no cut (13 of 13 on Trakt's side, 12 watched) is still stalled: the
/// cut is the planner's, not "one short is fine".
#[test]
fn h5_a_work_the_cut_finishes_is_not_stalled() {
    let cut = Mapping {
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
    let no_cut = Mapping { trakt_id: 45, unit_eps: Some(13), trakt_season_eps: Some(13), trakt_aired: Some((1..=13).collect()), ..cut.clone() };
    let e = work(1, "E", Some(13), Mapped::of(&cut, None));
    let f = work(2, "F", Some(13), Mapped::of(&no_cut, None));
    let mut history: Vec<HistoryItem> = (1..=12).map(|n| ep(n as u64, 44, 1, n, &format!("2026-11-{:02}T12:00:00Z", n))).collect();
    history.extend((1..=12).map(|n| ep(100 + n as u64, 45, 1, n, &format!("2026-11-{:02}T12:00:00Z", n))));
    let d = build(Range::Season, &snapshot(history), &[e, f]);
    assert_eq!(d.finished, 1, "E is finished with its 12 writable episodes on Trakt");
    let pe = d.progress.iter().find(|p| p.title == "E").unwrap();
    assert_eq!((pe.watched, pe.total, pe.pending, pe.unlisted, pe.behind), (12, Some(13), 0, 0, Some(0)), "nothing is owed: {pe:?}");
    assert_eq!(d.stalled.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), vec!["F"], "a work that counts as 追完 is not 停滯 as well: {:?}", d.stalled);
    assert_eq!((d.stalled[0].watched, d.stalled[0].total), (12, Some(13)), "F really is one short");
}

// ------------------------------------------------------------ H1: a login or logout half written

fn token_json(access: &str, created_at: i64) -> String {
    json!({"access_token": access, "refresh_token": format!("R{access}"), "created_at": created_at, "expires_in": 7_776_000}).to_string()
}

/// A token good for 90 days.
fn fresh(access: &str) -> String {
    token_json(access, Utc::now().timestamp())
}

fn bearer(r: &Request) -> Option<String> {
    r.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.trim_start_matches("Bearer ").to_string())
}

/// A short Trakt: activities, two pages of episodes, no movies, no ratings.
/// `hook` sees every request's path before it is answered (and may block).
fn stand_in(hook: impl Fn(&str) + Send + std::marker::Sync + 'static) -> Arc<Recorder> {
    Arc::new(Recorder::new(move |r| {
        let path = r.url.trim_start_matches("https://api.trakt.tv").to_string();
        hook(&path);
        if path.starts_with("/sync/last_activities") {
            return json_response(200, json!({"episodes": {"watched_at": "a1"}}));
        }
        if path.starts_with("/sync/history/episodes") {
            let page2 = path.contains("page=2");
            let mut resp = json_response(
                200,
                json!([{"id": if page2 { 2 } else { 1 }, "watched_at": "2026-10-05T12:00:00Z", "type": "episode", "episode": {"season": 1, "number": if page2 { 2 } else { 1 }}, "show": {"title": "S", "ids": {"trakt": 42}}}]),
            );
            resp.headers.push(("X-Pagination-Page-Count".into(), "2".into()));
            return resp;
        }
        json_response(200, json!([]))
    }))
}

// rusqlite takes a function pointer. Each test runs its synchronous refresh
// and HTTP/store hooks on its own thread, with a separate writer connection.
thread_local! {
    static WRITER: Cell<Option<(mpsc::Sender<()>, thread::JoinHandle<()>)>> = const { Cell::new(None) };
}

fn open_reader(path: &Path) -> Db {
    let db = Db::open(path).unwrap();
    db.conn
        .busy_handler(Some(|_| {
            // Only the first collision is expected. Let the writer commit, then
            // retry once. Unexpected contention must fail rather than spin.
            let Some((release, writer)) = WRITER.take() else { return false };
            release.send(()).is_ok() && writer.join().is_ok()
        }))
        .unwrap();
    db
}

/// Hold the login/logout transaction after the credential change until
/// refresh actually tries to take the write lock. A timeout fails the
/// fixture if the reader never contends.
fn login_window(db_path: &Path, secrets: Arc<MemoryStore>, who: Option<(&'static str, &'static str, &'static str)>) {
    let (release, released) = mpsc::channel();
    let path: PathBuf = db_path.to_path_buf();
    let (open, opened) = mpsc::channel::<()>();
    let h = thread::spawn(move || {
        let db = Db::open(&path).unwrap();
        db.immediate(|| {
            match who {
                Some((id, name, access)) => {
                    store::set_account(&db, Some((id, name)))?;
                    secrets.set(TOKEN_KEY, &fresh(access))?;
                }
                None => {
                    store::set_account(&db, None)?;
                    secrets.delete(TOKEN_KEY)?;
                }
            }
            open.send(()).unwrap();
            released.recv_timeout(StdDuration::from_secs(10)).expect("no competing write");
            Ok(())
        })
        .unwrap();
    });
    opened.recv_timeout(StdDuration::from_secs(10)).expect("the login never opened its window");
    assert!(WRITER.replace(Some((release, h))).is_none());
}

/// Review 2's first trigger. A reads her history and season ratings; her
/// token crosses its renewal threshold before the last GET (the movie
/// ratings); B's login has saved B's token but not committed its row. The
/// last GET must still go out with A's token (the one the session opened
/// with), and the snapshot — read in A's login — must not be committed once
/// B's login lands: not under A (B's data would be hers), not under B.
#[test]
fn h1_a_token_switched_under_a_running_read_is_not_used_and_nothing_is_committed() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.sqlite3");
    let db = open_reader(&path);
    store::set_account(&db, Some(("u1", "a"))).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &fresh("A")).unwrap();
    let reader = Arc::new(OnceLock::<Weak<Trakt>>::new());
    let in_flight = reader.clone();
    let (login_secrets, login_path, opened) = (secrets.clone(), path.clone(), AtomicBool::new(false));
    let http = stand_in(move |path| {
        if path.starts_with("/sync/ratings/seasons") && !opened.swap(true, Ordering::SeqCst) {
            // Age the already-pinned token and the client's ordinary cache together.
            // An unpinned GET would now look in the store for a newer login.
            let client = in_flight.get().unwrap().upgrade().unwrap();
            let mut a = client.pinned_token().expect("the session pinned A at open");
            assert_eq!(a.access_token, "A");
            let now = Utc::now().timestamp();
            assert!(!a.needs_refresh(now));
            a.created_at = now - a.expires_in + 3600;
            assert!(a.needs_refresh(now));
            login_secrets.set(TOKEN_KEY, &serde_json::to_string(&a).unwrap()).unwrap();
            assert_eq!(client.reload_token().unwrap().as_ref(), Some(&a));
            client.pin_token(a);
            // Keep B's login uncommitted while the next GET is built.
            login_window(&login_path, login_secrets.clone(), Some(("u2", "b", "B")));
        }
    });
    let t = Arc::new(Trakt::new(http.clone(), secrets.clone(), "cid", "").unpaced());
    reader.set(Arc::downgrade(&t)).unwrap();
    let r = refresh(&db, &t, at("2026-11-29T13:00:00Z"), true).unwrap();
    let reqs = http.requests();
    let paths: Vec<&str> = reqs.iter().map(|r| r.url.trim_start_matches("https://api.trakt.tv")).collect();
    assert!(paths.last().is_some_and(|p| p.starts_with("/sync/ratings/movies")), "the batch reached the last GET: {paths:?}");
    let tokens: Vec<Option<String>> = reqs.iter().map(bearer).collect();
    assert!(tokens.iter().all(|t| t.as_deref() == Some("A")), "every GET of A's session carries A's token, B's never: {tokens:?}");
    assert_eq!(r, Refresh::SessionChanged, "B's login landed before the snapshot was committed");
    assert!(WRITER.take().is_none(), "the reader never waited for the login transaction");
    assert!(load_snapshot(&db, "u1").unwrap().is_none(), "no snapshot under A after B logged in");
    assert!(load_snapshot(&db, "u2").unwrap().is_none(), "A's data was not kept under B");
    assert_eq!((store::account_id(&db).unwrap().as_deref(), store::login_generation(&db).unwrap()), (Some("u2"), 2));
    assert_eq!(http.count(Method::Post), 0, "no token was renewed or revoked");
    // B's own read then works with B's token and is kept under B
    assert_eq!(refresh(&db, &t, at("2026-11-29T13:00:00Z"), true).unwrap(), Refresh::Updated { history: 2, ratings: 0 });
    assert!(http.requests().iter().skip(reqs.len()).all(|r| bearer(r).as_deref() == Some("B")));
    assert_eq!(load_snapshot(&db, "u2").unwrap().unwrap().account, "u2");
}

/// Review 2's second trigger: A logs out while the last GET is being
/// answered — the logout has deleted the token and its row is about to
/// commit. The last check passed before fix 2 and the snapshot was written
/// after the logout committed, under an account no longer logged in. The
/// check and the write are one transaction now.
#[test]
fn h1_a_logout_landing_between_the_last_check_and_the_snapshot_keeps_no_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.sqlite3");
    let db = open_reader(&path);
    store::set_account(&db, Some(("u1", "a"))).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &fresh("A")).unwrap();
    let (logout_secrets, logout_path, opened) = (secrets.clone(), path.clone(), AtomicBool::new(false));
    let http = stand_in(move |path| {
        if path.starts_with("/sync/ratings/movies") && !opened.swap(true, Ordering::SeqCst) {
            login_window(&logout_path, logout_secrets.clone(), None);
        }
    });
    let t = Trakt::new(http.clone(), secrets.clone(), "cid", "").unpaced();
    let r = refresh(&db, &t, at("2026-11-29T13:00:00Z"), true).unwrap();
    assert_eq!(r, Refresh::SessionChanged, "the logout landed before the snapshot was committed");
    assert!(WRITER.take().is_none(), "the reader never waited for the login transaction");
    assert!(store::account_id(&db).unwrap().is_none() && secrets.get(TOKEN_KEY).unwrap().is_none(), "A is logged out");
    assert!(load_snapshot(&db, "u1").unwrap().is_none(), "a snapshot was kept for an account that logged out");
    assert_eq!(http.count(Method::Post), 0);
}

/// Review 2's independent re-check: the race needs no renewal. B's login
/// has saved B's token and not committed its row when A's read opens: the
/// account id and generation read are A's, the token read beside them is
/// B's, and a second look at the row still says A. The three must be read
/// under the lock the login writes under: the session then waits for the
/// login and opens as B's — reads with B's token, keeps under B — and A
/// gets nothing of B's.
#[test]
fn h1_a_session_opening_while_a_login_is_half_written_waits_and_opens_as_the_new_login() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.sqlite3");
    let db = open_reader(&path);
    store::set_account(&db, Some(("u1", "a"))).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &fresh("A")).unwrap();

    /// The first time the token is read, B's login is half written.
    struct HalfLogin {
        inner: Arc<MemoryStore>,
        db_path: PathBuf,
        switched: AtomicBool,
    }
    impl SecretStore for HalfLogin {
        fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
            if key == TOKEN_KEY && !self.switched.swap(true, Ordering::SeqCst) {
                login_window(&self.db_path, self.inner.clone(), Some(("u2", "b", "B")));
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
    let http = stand_in(|_| ());
    let t = Trakt::new(http.clone(), Arc::new(HalfLogin { inner: secrets.clone(), db_path: path.clone(), switched: AtomicBool::new(false) }), "cid", "").unpaced();
    let r = refresh(&db, &t, at("2026-11-29T13:00:00Z"), true).unwrap();
    assert!(WRITER.take().is_none(), "the reader never waited for the login transaction");
    assert_eq!((store::account_id(&db).unwrap().as_deref(), store::login_generation(&db).unwrap()), (Some("u2"), 2), "B is logged in");
    assert!(load_snapshot(&db, "u1").unwrap().is_none(), "B's data under A");
    assert_eq!(
        r,
        Refresh::Updated { history: 2, ratings: 0 },
        "the session waited for B's login and read as B (2088bba: it opened as A holding B's token, wrote A's check time once B's login had committed, and only then noticed)"
    );
    let tokens: Vec<Option<String>> = http.requests().iter().map(bearer).collect();
    assert!(tokens.iter().all(|t| t.as_deref() == Some("B")), "a read kept under B was made with B's token: {tokens:?}");
    assert_eq!(load_snapshot(&db, "u2").unwrap().unwrap().history.len(), 2);
}

/// The check time is a write too: a logout landing right after the
/// activities GET must not record A's check — A logging in again a moment
/// later would be told to wait ten minutes for a read that never happened.
#[test]
fn h1_a_logout_landing_as_the_check_time_is_written_records_no_check() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.sqlite3");
    let db = open_reader(&path);
    store::set_account(&db, Some(("u1", "a"))).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &fresh("A")).unwrap();
    let (logout_secrets, logout_path, opened) = (secrets.clone(), path.clone(), AtomicBool::new(false));
    let http = stand_in(move |path| {
        if path.starts_with("/sync/last_activities") && !opened.swap(true, Ordering::SeqCst) {
            login_window(&logout_path, logout_secrets.clone(), None);
        }
    });
    let t = Trakt::new(http.clone(), secrets.clone(), "cid", "").unpaced();
    let now = at("2026-11-29T13:00:00Z");
    assert_eq!(refresh(&db, &t, now, true).unwrap(), Refresh::SessionChanged);
    assert!(WRITER.take().is_none(), "the reader never waited for the login transaction");
    assert!(load_snapshot(&db, "u1").unwrap().is_none());
    // A logs in again a second later (a new generation) and the page's background check is not forced
    db.immediate(|| {
        store::set_account(&db, Some(("u1", "a")))?;
        secrets.set(TOKEN_KEY, &fresh("A2"))
    })
    .unwrap();
    let t2 = Trakt::new(http.clone(), secrets.clone(), "cid", "").unpaced();
    assert_eq!(
        refresh(&db, &t2, now + Duration::seconds(1), false).unwrap(),
        Refresh::Updated { history: 2, ratings: 0 },
        "A's check from the read the logout voided throttles her new login"
    );
    assert_eq!(load_snapshot(&db, "u1").unwrap().unwrap().account, "u1");
}
