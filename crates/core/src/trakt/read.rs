//! Read-only Trakt calls. Nothing here changes anything on Trakt.

use super::{Guard, Pages, Trakt, MAX_PAGES};
use crate::mapping::{Candidate, Catalog, Episode, Season};
use crate::model::{Kind, Mapping, TraktState};
use anyhow::{bail, Result};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

/// Phase 3b fix 1 (H7): the first date window of a history too long for one
/// list, in days; halved while a window still has too many pages.
pub const HISTORY_WINDOW_DAYS: i64 = 90;
/// The widest window over empty stretches of the past.
pub const HISTORY_MAX_WINDOW_DAYS: i64 = 3650;
/// No play is looked for before this year.
pub const HISTORY_FLOOR_YEAR: i32 = 1900;

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn candidate(kind: Kind, obj: &Value) -> Option<Candidate> {
    Some(Candidate {
        kind,
        trakt_id: obj["ids"]["trakt"].as_u64()?,
        slug: obj["ids"]["slug"].as_str().unwrap_or("").to_string(),
        title: obj["title"].as_str().unwrap_or("").to_string(),
        year: obj["year"].as_i64().map(|y| y as i32),
    })
}

pub fn parse_search(v: &Value) -> Vec<Candidate> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| match r["type"].as_str()? {
                    "show" => candidate(Kind::Show, &r["show"]),
                    "movie" => candidate(Kind::Movie, &r["movie"]),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_seasons(v: &Value) -> Vec<Season> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(Season {
                        number: s["number"].as_u64()? as u32,
                        episodes: s["episodes"]
                            .as_array()
                            .map(|eps| {
                                eps.iter()
                                    .filter_map(|e| Some(Episode { number: e["number"].as_u64()? as u32, first_aired: e["first_aired"].as_str().map(String::from) }))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Trakt {
    pub fn search(&self, query: &str) -> Result<Vec<Candidate>> {
        Ok(parse_search(&self.get(&format!("/search/show,movie?query={}&extended=full&limit=10", enc(query)), false)?))
    }

    pub fn lookup_tmdb(&self, tmdb_id: u64, kind: Kind) -> Result<Vec<Candidate>> {
        Ok(parse_search(&self.get(&format!("/search/tmdb/{tmdb_id}?type={}&extended=full", kind.as_str()), false)?).into_iter().filter(|c| c.kind == kind).collect())
    }

    pub fn show_seasons(&self, show_id: u64) -> Result<Vec<Season>> {
        Ok(parse_seasons(&self.get(&format!("/shows/{show_id}/seasons?extended=full,episodes"), false)?))
    }

    /// The show's Trakt status ("returning series", "ended", "canceled", …).
    pub fn show_status(&self, show_id: u64) -> Result<Option<String>> {
        Ok(self.get(&format!("/shows/{show_id}?extended=full"), false)?["status"].as_str().map(String::from))
    }

    /// Every episode of one show the owner has a play of: (season, episode).
    /// Read from the full history (all pages, S0 included, episodes without an
    /// air date included), not from the progress endpoint, which leaves out
    /// hidden seasons and undated episodes (review H7).
    pub fn show_history(&self, show_id: u64) -> Result<BTreeSet<(u32, u32)>> {
        let mut out = BTreeSet::new();
        self.history_episodes(show_id, |s, n| {
            out.insert((s, n));
        })?;
        Ok(out)
    }

    fn history_episodes(&self, show_id: u64, mut record: impl FnMut(u32, u32)) -> Result<()> {
        // As with get_all, report page errors before malformed history entries.
        let mut malformed = false;
        self.list(&format!("/sync/history/shows/{show_id}"), |it| {
            let e = &it["episode"];
            match (e["season"].as_u64(), e["number"].as_u64()) {
                (Some(s), Some(n)) => record(s as u32, n as u32),
                _ => malformed = true,
            }
        })?;
        if malformed {
            bail!("Trakt 觀看紀錄有一筆看不懂（沒有季或集數），停止規劃");
        }
        Ok(())
    }

    /// The owner's watched episodes of one show as the progress endpoint shows
    /// them (for display only; the planner reads full history).
    pub fn show_progress(&self, show_id: u64) -> Result<BTreeSet<(u32, u32)>> {
        let v = self.get(&format!("/shows/{show_id}/progress/watched?hidden=false&specials=true&count_specials=false"), true)?;
        let mut out = BTreeSet::new();
        for s in v["seasons"].as_array().into_iter().flatten() {
            let sn = s["number"].as_u64().unwrap_or(0) as u32;
            for e in s["episodes"].as_array().into_iter().flatten() {
                if e["completed"].as_bool() == Some(true) {
                    out.insert((sn, e["number"].as_u64().unwrap_or(0) as u32));
                }
            }
        }
        Ok(out)
    }

    pub fn movie_watched(&self, movie_id: u64) -> Result<bool> {
        let v = self.get(&format!("/sync/history/movies/{movie_id}?limit=1"), true)?;
        let Value::Array(history) = v else { bail!("Trakt 電影觀看紀錄不是清單，停止規劃") };
        Ok(!history.is_empty())
    }

    /// A list endpoint, every page (the watchlist is paginated, review M1).
    fn list(&self, path: &str, mut visit: impl FnMut(&Value)) -> Result<()> {
        self.for_each_page(path, true, |rows| rows.iter().for_each(&mut visit))
    }

    // ---- phase 3b: what the statistics read (crate::stats), all GETs of the owner's own data

    /// `/sync/last_activities`: when the owner's history and ratings last
    /// changed. `guard` (and in every read below) runs before each request:
    /// the statistics stop as soon as the login changed (3b fix 1, H1).
    pub fn last_activities(&self, guard: Guard<'_>) -> Result<Value> {
        Ok(self.get_guarded("/sync/last_activities", true, guard)?.0)
    }

    /// Every episode play in the owner's history, however many (3b fix 1, H7).
    pub fn episode_history(&self, now: DateTime<Utc>, guard: Guard<'_>) -> Result<Vec<Value>> {
        self.history("episodes", now, guard)
    }

    /// Every movie play in the owner's history, however many.
    pub fn movie_history(&self, now: DateTime<Utc>, guard: Guard<'_>) -> Result<Vec<Value>> {
        self.history("movies", now, guard)
    }

    /// Phase 3b fix 1 (H7): the owner's whole history of `kind` ("episodes"
    /// or "movies"). One list when it fits in [`MAX_PAGES`] pages; otherwise
    /// Trakt's `start_at` / `end_at` cut it into date windows walking back
    /// from `now`: [`HISTORY_WINDOW_DAYS`] at first, halved while a window
    /// still has too many pages, doubled over empty stretches (up to
    /// [`HISTORY_MAX_WINDOW_DAYS`]). The walk ends once as many distinct
    /// plays as Trakt counted on the first page are in hand, or at
    /// [`HISTORY_FLOOR_YEAR`]. Plays are told apart by their history id, so
    /// a window boundary never counts one twice. Nothing is returned until
    /// everything was read.
    pub fn history(&self, kind: &str, now: DateTime<Utc>, guard: Guard<'_>) -> Result<Vec<Value>> {
        let total = match self.get_pages(&format!("/sync/history/{kind}"), true, guard, MAX_PAGES)? {
            Pages::Complete(items) => return Ok(items),
            Pages::TooMany { items, .. } => items,
        };
        let stamp = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%S.000Z").to_string();
        let floor = Utc.with_ymd_and_hms(HISTORY_FLOOR_YEAR, 1, 1, 0, 0, 0).unwrap();
        let (base, max) = (Duration::days(HISTORY_WINDOW_DAYS), Duration::days(HISTORY_MAX_WINDOW_DAYS));
        let mut out: Vec<Value> = vec![];
        let mut seen: HashSet<u64> = HashSet::new();
        // plays dated a little ahead of this clock (another device's) are in the first window
        let mut end = now + Duration::days(1);
        let mut window = base;
        while end > floor && total.is_none_or(|t| (seen.len() as u64) < t) {
            let start = end - window;
            match self.get_pages(&format!("/sync/history/{kind}?start_at={}&end_at={}", stamp(start), stamp(end)), true, guard, MAX_PAGES)? {
                Pages::TooMany { pages, .. } => {
                    if window <= Duration::days(1) {
                        bail!("Trakt 觀看紀錄一天內就有 {pages} 頁（超過 {MAX_PAGES} 頁），讀不完");
                    }
                    window = window / 2;
                }
                Pages::Complete(items) => {
                    let empty = items.is_empty();
                    for it in items {
                        match it["id"].as_u64() {
                            Some(id) if !seen.insert(id) => {} // the window boundary is inclusive on both sides
                            _ => out.push(it),
                        }
                    }
                    end = start;
                    window = if empty { (window * 2).min(max) } else { base };
                }
            }
        }
        Ok(out)
    }

    /// The owner's season ratings (all pages).
    pub fn season_ratings(&self, guard: Guard<'_>) -> Result<Vec<Value>> {
        match self.get_pages("/sync/ratings/seasons", true, guard, MAX_PAGES)? {
            Pages::Complete(items) => Ok(items),
            Pages::TooMany { pages, .. } => bail!("季評分有 {pages} 頁，超過上限 {MAX_PAGES}"),
        }
    }

    /// The owner's movie ratings (all pages).
    pub fn movie_ratings(&self, guard: Guard<'_>) -> Result<Vec<Value>> {
        match self.get_pages("/sync/ratings/movies", true, guard, MAX_PAGES)? {
            Pages::Complete(items) => Ok(items),
            Pages::TooMany { pages, .. } => bail!("電影評分有 {pages} 頁，超過上限 {MAX_PAGES}"),
        }
    }

    /// Everything the planner needs about one mapped work, read back from Trakt.
    pub fn trakt_state(&self, m: &Mapping) -> Result<TraktState> {
        let mut t = TraktState::default();
        let id = m.trakt_id;
        let is = |v: &Value, key: &str| v[key]["ids"]["trakt"].as_u64() == Some(id);
        // A movie or show uses the first matching row, even if its rating is missing.
        let mut matched = false;
        let mut first_rating = |r: &Value, key: &str, dest: &mut Option<u8>| {
            if !matched && is(r, key) {
                matched = true;
                *dest = r["rating"].as_u64().map(|v| v as u8);
            }
        };
        match m.kind {
            Kind::Movie => {
                if self.movie_watched(id)? {
                    t.watched.insert(1);
                }
                self.list("/sync/watchlist/movies", |r| t.watchlist |= is(r, "movie"))?;
                self.list("/sync/ratings/movies", |r| first_rating(r, "movie", &mut t.rating))?;
            }
            Kind::Show => {
                self.history_episodes(id, |s, n| {
                    if s == m.season {
                        t.watched.insert(n);
                    }
                })?;
                self.list("/sync/watchlist/shows", |r| t.watchlist |= is(r, "show"))?;
                self.list("/sync/watchlist/seasons", |r| {
                    t.watchlist |= is(r, "show") && r["season"]["number"].as_u64() == Some(m.season as u64);
                })?;
                self.list("/sync/ratings/seasons", |r| {
                    if is(r, "show") {
                        if let (Some(n), Some(v)) = (r["season"]["number"].as_u64(), r["rating"].as_u64()) {
                            t.other_season_ratings.insert(n as u32, v as u8);
                        }
                    }
                })?;
                t.rating = t.other_season_ratings.remove(&m.season);
                self.list("/sync/ratings/shows", |r| first_rating(r, "show", &mut t.show_rating))?;
            }
        }
        Ok(t)
    }
}

impl Catalog for Trakt {
    fn search(&self, query: &str) -> Result<Vec<Candidate>> {
        Trakt::search(self, query)
    }
    fn seasons(&self, show_id: u64) -> Result<Vec<Season>> {
        self.show_seasons(show_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Method, Recorder};
    use crate::model::MapStatus;
    use crate::trakt::logged_in_client as logged_in;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    #[test]
    fn movie_history_requires_an_array() {
        for (body, expected) in [(json!([]), Some(false)), (json!([{}]), Some(true)), (json!({}), None), (Value::Null, None)] {
            let t = logged_in(Arc::new(Recorder::new(move |_| json_response(200, body.clone()))));
            assert_eq!(t.movie_watched(42).ok(), expected);
        }
    }

    #[test]
    fn a_changed_page_count_cannot_make_a_partial_list_complete() {
        for later in ["2", "4"] {
            let t = logged_in(Arc::new(Recorder::new(move |req| {
                let mut resp = json_response(200, json!([]));
                let count = if req.url.contains("page=1&") { "3" } else { later };
                resp.headers.push(("X-Pagination-Page-Count".into(), count.into()));
                resp
            })));
            assert!(t.get_all("/list", false).is_err());
        }
    }

    #[test]
    fn trakt_state_for_a_show_is_read_only() {
        let http = Arc::new(Recorder::new(|r| {
            let path = r.url.trim_start_matches("https://api.trakt.tv");
            let body = if path.starts_with("/sync/history/shows/42") {
                json!([
                    {"episode": {"season": 1, "number": 1}},
                    {"episode": {"season": 2, "number": 1}}
                ])
            } else if path.starts_with("/sync/watchlist/shows") {
                json!([{"show": {"ids": {"trakt": 7}}}])
            } else if path.starts_with("/sync/watchlist/seasons") {
                json!([{"show": {"ids": {"trakt": 42}}, "season": {"number": 1}}])
            } else if path.starts_with("/sync/ratings/seasons") {
                json!([{"rating": 8, "show": {"ids": {"trakt": 42}}, "season": {"number": 1}},
                       {"rating": 6, "show": {"ids": {"trakt": 42}}, "season": {"number": 2}},
                       {"rating": 3, "show": {"ids": {"trakt": 9}}, "season": {"number": 1}}])
            } else if path.starts_with("/sync/ratings/shows") {
                json!([{"rating": 7, "show": {"ids": {"trakt": 42}}}])
            } else {
                json!([])
            };
            json_response(200, body)
        }));
        let t = logged_in(http.clone());
        let m = Mapping {
            status: MapStatus::Auto,
            kind: Kind::Show,
            trakt_id: 42,
            season: 1,
            episode_start: 1,
            unit_eps: Some(12),
            trakt_season_eps: Some(12),
            target_eps: None,
            trakt_aired: None,
            airing: false,
            air_unknown: false,
        };
        let s = t.trakt_state(&m).unwrap();
        assert_eq!(s.watched, BTreeSet::from([1]));
        assert!(s.watchlist);
        assert_eq!(s.rating, Some(8));
        assert_eq!(s.other_season_ratings, BTreeMap::from([(2, 6)]));
        assert_eq!(s.show_rating, Some(7));
        assert_eq!(http.count(Method::Post), 0);
        for r in http.requests() {
            assert!(r.headers.iter().any(|(k, v)| k == "trakt-api-key" && v == "cid"));
        }
    }

    /// M1: the watchlist is paginated; the show is only on the last page.
    #[test]
    fn watchlist_and_ratings_read_every_page() {
        let http = Arc::new(Recorder::new(|r| {
            let path = r.url.trim_start_matches("https://api.trakt.tv");
            let page2 = path.contains("page=2");
            let body = if path.starts_with("/sync/watchlist/seasons") {
                if page2 {
                    json!([{"show": {"ids": {"trakt": 42}}, "season": {"number": 1}}])
                } else {
                    json!([{"show": {"ids": {"trakt": 1}}, "season": {"number": 1}}])
                }
            } else {
                json!([])
            };
            let mut resp = json_response(200, body);
            if path.starts_with("/sync/watchlist/seasons") {
                resp.headers.push(("X-Pagination-Page-Count".into(), "2".into()));
            }
            resp
        }));
        let t = logged_in(http.clone());
        let m: Mapping = serde_json::from_value(json!({"status": "auto", "kind": "show", "trakt_id": 42, "season": 1})).unwrap();
        assert!(t.trakt_state(&m).unwrap().watchlist, "found on page 2");
        // a bad page count stops planning instead of reading half a list
        let bad = Arc::new(Recorder::new(|_| {
            let mut r = json_response(200, json!([]));
            r.headers.push(("X-Pagination-Page-Count".into(), "x".into()));
            r
        }));
        assert!(logged_in(bad).trakt_state(&m).is_err());
    }

    #[test]
    fn a_missing_middle_header_does_not_hide_the_last_page() {
        let http = Arc::new(Recorder::new(|r| {
            let page = match r.url.strip_prefix(super::super::API).unwrap() {
                "/list?page=1&limit=100" => 1,
                "/list?page=2&limit=100" => 2,
                "/list?page=3&limit=100" => 3,
                other => panic!("unexpected request {other}"),
            };
            let mut resp = json_response(200, json!([page]));
            if page == 1 {
                resp.headers.push(("X-Pagination-Page-Count".into(), "3".into()));
            }
            resp
        }));
        let t = logged_in(http);
        let expected = vec![json!(1), json!(2), json!(3)];
        assert_eq!(t.get_all("/list", false).unwrap(), expected);
        assert_eq!(t.get_pages("/list", false, None, 3).unwrap(), Pages::Complete(expected));
    }

    #[test]
    fn collecting_pages_preserves_order_and_reports_a_late_count_change() {
        let http = Arc::new(Recorder::new(|r| {
            assert!(!r.headers.iter().any(|(k, _)| k == "Authorization"));
            let mut resp = if r.url.ends_with("?sort=rank&page=1&limit=100") {
                json_response(200, json!([3, 1]))
            } else {
                assert!(r.url.ends_with("?sort=rank&page=2&limit=100"));
                json_response(200, json!([2]))
            };
            let pages = if r.url.contains("/growing?") && r.url.contains("page=2") { "3" } else { "2" };
            resp.headers.push(("X-Pagination-Page-Count".into(), pages.into()));
            resp.headers.push(("X-Pagination-Item-Count".into(), " 212 ".into()));
            resp
        }));
        let t = logged_in(http.clone());
        assert_eq!(t.get_all("/list?sort=rank", false).unwrap(), vec![json!(3), json!(1), json!(2)]);
        assert_eq!(t.get_pages("/growing?sort=rank", false, None, 2).unwrap(), Pages::TooMany { pages: 3, items: Some(212) });
        assert_eq!(http.count(Method::Get), 4);
    }

    #[test]
    fn paginated_state_keeps_first_show_rating_and_last_valid_season_ratings() {
        fn rows(path: &str, second: bool) -> Value {
            match (path, second) {
                ("/sync/history/shows/42", false) => json!([
                    {"episode":{"season":0,"number":3}}, {"episode":{"season":1,"number":1}}
                ]),
                ("/sync/history/shows/42", true) => json!([
                    {"episode":{"season":1,"number":1}}, {"episode":{"season":1,"number":2}}
                ]),
                ("/sync/watchlist/shows", false) => json!([{"show":{"ids":{"trakt":42}}}]),
                ("/sync/ratings/shows", _) => json!([{"show":{"ids":{"trakt":42}}, "rating":if second { 4 } else { 7 }}]),
                ("/sync/ratings/seasons", _) => json!([
                    {"show":{"ids":{"trakt":42}}, "season":{"number":1}, "rating":if second { 8 } else { 5 }},
                    {"show":{"ids":{"trakt":42}}, "season":{"number":2}, "rating":if second { 6 } else { 9 }},
                    {"show":{"ids":{"trakt":42}}, "season":{"number":1}, "rating":null}
                ]),
                _ => json!([]),
            }
        }

        let http = Arc::new(Recorder::new(|r| {
            let (path, query) = r.url.strip_prefix(super::super::API).unwrap().split_once('?').unwrap();
            let mut resp = json_response(200, rows(path, query == "page=2&limit=100"));
            resp.headers.push(("X-Pagination-Page-Count".into(), "2".into()));
            resp
        }));
        let t = logged_in(http.clone());
        let m: Mapping = serde_json::from_value(json!({"status":"auto","kind":"show","trakt_id":42,"season":1})).unwrap();
        let s = t.trakt_state(&m).unwrap();
        assert_eq!(http.count(Method::Get), 10);
        assert_eq!(s.watched, BTreeSet::from([1, 2]));
        assert!(s.watchlist);
        assert_eq!(s.show_rating, Some(7));
        assert_eq!(s.rating, Some(8));
        assert_eq!(s.other_season_ratings, BTreeMap::from([(2, 6)]));
        assert_eq!(t.show_history(42).unwrap(), BTreeSet::from([(0, 3), (1, 1), (1, 2)]));

        // Concatenating the same rows in wire order must produce exactly the same state.
        let single = logged_in(Arc::new(Recorder::new(|r| {
            let path = r.url.strip_prefix(super::super::API).unwrap().strip_suffix("?page=1&limit=100").unwrap();
            let mut all = rows(path, false);
            all.as_array_mut().unwrap().append(rows(path, true).as_array_mut().unwrap());
            json_response(200, all)
        })));
        assert_eq!(single.trakt_state(&m).unwrap(), s);
    }

    #[test]
    fn movie_first_match_without_rating_still_requires_a_valid_last_page() {
        let m: Mapping = serde_json::from_value(json!({"status":"auto","kind":"movie","trakt_id":42})).unwrap();
        for count in ["2", "invalid", "201"] {
            let http = Arc::new(Recorder::new(move |r| {
                if r.url.ends_with("/sync/history/movies/42?limit=1") {
                    return json_response(200, json!([{}]));
                }
                let second = r.url.contains("page=2");
                let mut resp = json_response(200, if second { json!([{"movie":{"ids":{"trakt":42}}, "rating":8}]) } else { json!([{"movie":{"ids":{"trakt":42}}}]) });
                let pages = if second && r.url.contains("/ratings/") { count } else { "2" };
                resp.headers.push(("X-Pagination-Page-Count".into(), pages.into()));
                resp
            }));
            let result = logged_in(http.clone()).trakt_state(&m);
            assert_eq!(http.count(Method::Get), 5);
            if count == "2" {
                let s = result.unwrap();
                assert!(s.watchlist);
                assert_eq!(s.watched, BTreeSet::from([1]));
                assert_eq!(s.rating, None);
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn bad_history_outside_mapped_season_still_checks_remaining_pages() {
        let m: Mapping = serde_json::from_value(json!({"status":"auto","kind":"show","trakt_id":42,"season":1})).unwrap();
        for last in [json!([]), json!({})] {
            let bad_page = !last.is_array();
            let http = Arc::new(Recorder::new(move |r| {
                let body = if r.url.contains("page=2") { last.clone() } else { json!([{"episode":{"season":2}}]) };
                let mut resp = json_response(200, body);
                resp.headers.push(("X-Pagination-Page-Count".into(), "2".into()));
                resp
            }));
            let err = logged_in(http.clone()).trakt_state(&m).unwrap_err();
            assert_eq!(http.count(Method::Get), 2);
            assert!(err.to_string().contains(if bad_page { "不是清單" } else { "觀看紀錄" }));
        }
    }

    #[test]
    fn parses_search_and_seasons() {
        let s = parse_search(&json!([
            {"type": "show", "show": {"title": "A", "year": 2020, "ids": {"trakt": 1, "slug": "a"}}},
            {"type": "movie", "movie": {"title": "B", "year": 2021, "ids": {"trakt": 2, "slug": "b"}}},
            {"type": "person", "person": {"ids": {"trakt": 3}}}
        ]));
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].kind, Kind::Movie);
        let seasons = parse_seasons(&json!([{"number": 1, "episodes": [{"number": 1, "first_aired": "2020-01-01T00:00:00.000Z"}]}]));
        assert_eq!(seasons[0].episodes[0].number, 1);
    }
}
