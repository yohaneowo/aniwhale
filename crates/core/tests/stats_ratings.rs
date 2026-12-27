//! Automatic statistics refresh when only Trakt ratings changed.

use anime_core::db::Db;
use anime_core::http::{json_response, Http, Method, Request, Response};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::stats::{load_snapshot, refresh, save_snapshot, Refresh, Snapshot, CHECK_INTERVAL};
use anime_core::store;
use anime_core::trakt::{Trakt, TOKEN_KEY};
use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const CHECK: &str = "/sync/last_activities";
const EPISODE_HISTORY: &str = "/sync/history/episodes";
const MOVIE_HISTORY: &str = "/sync/history/movies";
const SEASON_RATINGS: &str = "/sync/ratings/seasons";
const MOVIE_RATINGS: &str = "/sync/ratings/movies";
const FULL: [&str; 5] = [CHECK, EPISODE_HISTORY, MOVIE_HISTORY, SEASON_RATINGS, MOVIE_RATINGS];
const OLD: &str = "2026-10-10T00:00:00Z";
const NEW: &str = "2026-10-11T00:00:00Z";

fn activities(season: &str, movie: &str) -> Value {
    json!({"episodes":{"watched_at":OLD}, "movies":{"watched_at":OLD,"rated_at":movie}, "seasons":{"rated_at":season}})
}

struct Server {
    activities: Value,
    requests: Mutex<Vec<String>>,
    hook: Box<dyn Fn(&str) -> Result<()> + Send + Sync>,
}

impl Http for Server {
    fn send(&self, req: &Request) -> Result<Response> {
        assert_eq!(req.method, Method::Get);
        assert!(req.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer A"));
        let path = req.url.strip_prefix("https://api.trakt.tv").unwrap().split('?').next().unwrap();
        self.requests.lock().unwrap().push(path.into());
        (self.hook)(path)?;
        let body = match path {
            CHECK => self.activities.clone(),
            EPISODE_HISTORY => json!([{"id":1,"type":"episode","watched_at":OLD,"show":{"ids":{"trakt":42}},"episode":{"season":1,"number":2}}]),
            MOVIE_HISTORY => json!([{"id":2,"type":"movie","watched_at":OLD,"movie":{"ids":{"trakt":9}}}]),
            SEASON_RATINGS => json!([{"rating":if self.activities["seasons"]["rated_at"] == OLD { 5 } else { 8 },
                "rated_at":self.activities["seasons"]["rated_at"],"show":{"ids":{"trakt":42}},"season":{"number":1}}]),
            MOVIE_RATINGS if self.activities["movies"]["rated_at"] == OLD => json!([{"rating":7,"rated_at":OLD,"movie":{"ids":{"trakt":9}}}]),
            MOVIE_RATINGS => json!([]), // removed rating
            _ => panic!("unexpected GET {path}"),
        };
        Ok(json_response(200, body))
    }
}

fn client(activities: Value, hook: impl Fn(&str) -> Result<()> + Send + Sync + 'static) -> (Trakt, Arc<Server>) {
    let http = Arc::new(Server { activities, requests: Mutex::default(), hook: Box::new(hook) });
    let secrets = Arc::new(MemoryStore::default());
    let token = json!({"access_token":"A","refresh_token":"R","created_at":Utc::now().timestamp(),"expires_in":7776000});
    secrets.set(TOKEN_KEY, &token.to_string()).unwrap();
    (Trakt::new(http.clone(), secrets, "cid", "").unpaced(), http)
}

fn seed(db: &Db) -> Snapshot {
    store::set_account(db, Some(("u1", "a"))).unwrap();
    let (t, http) = client(activities(OLD, OLD), |_| Ok(()));
    let now = "2026-10-10T23:55:00Z".parse::<DateTime<Utc>>().unwrap();
    assert_eq!(refresh(db, &t, now, false).unwrap(), Refresh::Updated { history: 2, ratings: 2 });
    assert_eq!(*http.requests.lock().unwrap(), FULL);
    load_snapshot(db, "u1").unwrap().unwrap()
}

#[test]
fn automatic_rating_changes_match_a_full_reload_after_the_interval() {
    for (season, movie, ratings) in [(NEW, OLD, 2), (OLD, NEW, 1), (NEW, NEW, 1)] {
        let db = Db::open_in_memory().unwrap();
        let old = seed(&db);
        let now = old.fetched_at + CHECK_INTERVAL;
        let (t, http) = client(activities(season, movie), |_| Ok(()));
        assert_eq!(refresh(&db, &t, now - Duration::seconds(1), false).unwrap(), Refresh::Throttled { next_in_secs: 1 });
        let updated = Refresh::Updated { history: 2, ratings };
        assert_eq!(refresh(&db, &t, now, false).unwrap(), updated);
        assert_eq!(*http.requests.lock().unwrap(), [CHECK, SEASON_RATINGS, MOVIE_RATINGS]);
        let actual = load_snapshot(&db, "u1").unwrap().unwrap();
        assert_eq!(actual.history, old.history);
        assert_eq!(actual.fetched_at, now);
        assert_eq!(refresh(&db, &t, now, true).unwrap(), Refresh::Unchanged);
        assert_eq!(*http.requests.lock().unwrap(), [CHECK, SEASON_RATINGS, MOVIE_RATINGS, CHECK]);

        save_snapshot(&db, &old).unwrap();
        http.requests.lock().unwrap().clear();
        assert_eq!(refresh(&db, &t, now, true).unwrap(), updated);
        assert_eq!(*http.requests.lock().unwrap(), FULL);
        assert_eq!(load_snapshot(&db, "u1").unwrap().unwrap(), actual);
    }
}

#[test]
fn uncertain_activity_or_snapshot_reloads_both_histories() {
    let db = Db::open_in_memory().unwrap();
    let old = seed(&db);
    let mut now = old.fetched_at;
    let mut check = |change: fn(&mut Snapshot, &mut Value)| {
        let mut cached = old.clone();
        let mut next = activities(NEW, OLD);
        change(&mut cached, &mut next);
        db.cache_put("stats_trakt:u1", &serde_json::to_string(&cached).unwrap()).unwrap();
        let (t, http) = client(next, |_| Ok(()));
        now += CHECK_INTERVAL;
        assert!(matches!(refresh(&db, &t, now, false).unwrap(), Refresh::Updated { history: 2, .. }));
        assert_eq!(*http.requests.lock().unwrap(), FULL);
        let saved = load_snapshot(&db, "u1").unwrap().unwrap();
        assert_eq!(saved.account, "u1");
        assert_eq!(saved.history, old.history);
        assert_eq!(saved.skipped, 0);
    };
    check(|s, _| s.account = "u2".into());
    check(|s, _| s.skipped = 1);
    check(|s, _| s.history.clear());
    check(|s, _| s.history[1].id = s.history[0].id);
    check(|s, _| s.history[0].watched_at = NEW.parse().unwrap());
    check(|s, _| s.fetched_at += Duration::days(1));
    check(|_, a| a["episodes"]["watched_at"] = json!(NEW));
    check(|_, a| a["movies"]["watched_at"] = json!(NEW));
    check(|s, a| {
        s.activities.movies_watched_at = None;
        a["movies"]["watched_at"] = Value::Null;
    });
    check(|s, a| {
        s.activities.episodes_watched_at = Some("bad".into());
        a["episodes"]["watched_at"] = json!("bad");
    });
    check(|s, _| s.activities.seasons_rated_at = None);
    check(|s, _| s.activities.movies_rated_at = Some("bad".into()));
    check(|_, a| a["movies"]["rated_at"] = Value::Null);
    check(|_, a| a["seasons"]["rated_at"] = json!("bad"));
    check(|_, a| a["seasons"]["rated_at"] = json!("2026-10-10T01:00:00+01:00"));
    check(|_, a| a["movies"]["rated_at"] = json!("2026-10-10T01:00:00+02:00"));
    check(|_, a| a["seasons"]["rated_at"] = json!("2027-01-01T00:00:00Z"));
}

#[test]
fn disconnect_during_movie_ratings_keeps_the_previous_snapshot_and_throttle() {
    let db = Db::open_in_memory().unwrap();
    let old = seed(&db);
    let (t, http) = client(activities(NEW, NEW), |path| {
        if path == MOVIE_RATINGS {
            bail!("disconnected");
        }
        Ok(())
    });
    let now = old.fetched_at + CHECK_INTERVAL;
    assert!(refresh(&db, &t, now, false).unwrap_err().to_string().contains("disconnected"));
    assert_eq!(load_snapshot(&db, "u1").unwrap().unwrap(), old);
    assert!(matches!(refresh(&db, &t, now, false).unwrap(), Refresh::Throttled { .. }));
    assert_eq!(*http.requests.lock().unwrap(), [CHECK, SEASON_RATINGS, MOVIE_RATINGS]);
}

#[test]
fn login_change_stops_the_next_ratings_get_or_the_final_commit() {
    for (during, account, count) in [(SEASON_RATINGS, "u2", 2), (MOVIE_RATINGS, "u1", 3)] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("stats.sqlite3");
        let db = Db::open(&path).unwrap();
        let old = seed(&db);
        let other = Mutex::new(Db::open(&path).unwrap());
        let (t, http) = client(activities(NEW, OLD), move |path| {
            if path == during {
                store::set_account(&other.lock().unwrap(), Some((account, "new login")))?;
            }
            Ok(())
        });
        assert_eq!(refresh(&db, &t, old.fetched_at + CHECK_INTERVAL, false).unwrap(), Refresh::SessionChanged);
        assert_eq!(*http.requests.lock().unwrap(), [CHECK, SEASON_RATINGS, MOVIE_RATINGS][..count]);
        assert_eq!(load_snapshot(&db, "u1").unwrap().unwrap(), old);
        assert!(load_snapshot(&db, "u2").unwrap().is_none());
    }
}
