//! A fake Trakt shared by the review test files.
//!
//! It keeps real state (history plays, ratings, hidden seasons, whose token
//! is whose) so a test can read back what was written. It can lag behind
//! (writes not yet visible to reads), answer POSTs with errors, lose a reply
//! after storing the write, and run a one-shot hook in the middle of a
//! request — which is how "another command ran while the write session was
//! reading Trakt" is reproduced. Every world uses a file database so a hook
//! can act through a second connection, as another Tauri command would.
#![allow(dead_code)]

use anime_core::db::Db;
use anime_core::gate::{self, Outcome};
use anime_core::http::{json_response, Http, Method, Recorder, Request, Response};
use anime_core::mapping::{self, Candidate, Catalog, Season};
use anime_core::model::{EpisodeEvent, Kind, MapStatus};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::store::{self, MappingRow, NewWork, StoredPlan};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::{Trakt, TOKEN_KEY};
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub type Hook = Box<dyn FnOnce() + Send>;

pub const OWNER: &str = "uuid-owner";

/// season -> [(episode, first_aired)]
pub type Seasons = BTreeMap<u32, Vec<(u32, Option<String>)>>;

#[derive(Default, Clone)]
pub struct State {
    pub shows: HashMap<u64, Seasons>,
    /// every play ever added: (show, season, episode, watched_at)
    pub history: Vec<(u64, u32, u32, Option<String>)>,
    /// plays added while reads lag: on Trakt, not yet in read-backs
    pub lagged: Vec<(u64, u32, u32, Option<String>)>,
    /// seasons hidden from the progress endpoint
    pub hidden: BTreeSet<(u64, u32)>,
    pub season_ratings: BTreeMap<(u64, u32), u8>,
    /// season ratings stored while ratings lag (not yet in read-backs)
    pub lagged_ratings: BTreeMap<(u64, u32), u8>,
    pub show_ratings: BTreeMap<u64, u8>,
    /// answer POST /sync/ratings for a show-level rating with this status
    pub fail_show_rating: Option<u16>,
    /// season ratings: answer 201 with `not_found.seasons` and store nothing
    pub season_not_found: bool,
    /// answer the next POSTs with these (status, Retry-After) before doing anything
    pub post_answers: Vec<(u16, Option<&'static str>)>,
    /// plays added by POST are not visible to reads yet (Trakt cache lag)
    pub reads_lag: bool,
    pub ratings_lag: bool,
    /// access token -> (user uuid, username)
    pub users: HashMap<String, (String, String)>,
}

#[derive(Default)]
pub struct Fake {
    pub st: Mutex<State>,
    /// (path prefix, method, hook): runs once, before the matching request is answered
    pub hooks: Mutex<Vec<(String, Method, Hook)>>,
}

pub fn weekly(first: &str, n: u32) -> Vec<(u32, Option<String>)> {
    let d0 = chrono::NaiveDate::parse_from_str(first, "%Y-%m-%d").unwrap();
    (0..n).map(|i| (i + 1, Some(format!("{}T10:00:00.000Z", d0 + chrono::Duration::days(7 * i as i64))))).collect()
}

impl Fake {
    pub fn add_show(&self, id: u64, seasons: Vec<(u32, Vec<(u32, Option<String>)>)>) {
        self.st.lock().unwrap().shows.insert(id, seasons.into_iter().collect());
    }

    pub fn hook(&self, prefix: &str, method: Method, f: impl FnOnce() + Send + 'static) {
        self.hooks.lock().unwrap().push((prefix.to_string(), method, Box::new(f)));
    }

    pub fn plays(&self, show: u64, season: u32, ep: u32) -> Vec<Option<String>> {
        let st = self.st.lock().unwrap();
        st.history.iter().chain(st.lagged.iter()).filter(|h| (h.0, h.1, h.2) == (show, season, ep)).map(|h| h.3.clone()).collect()
    }

    pub fn show_rating(&self, show: u64) -> Option<u8> {
        self.st.lock().unwrap().show_ratings.get(&show).copied()
    }

    pub fn season_rating(&self, show: u64, season: u32) -> Option<u8> {
        let st = self.st.lock().unwrap();
        st.season_ratings.get(&(show, season)).or(st.lagged_ratings.get(&(show, season))).copied()
    }

    /// Trakt's caches caught up: everything written is visible to reads.
    pub fn catch_up(&self) {
        let mut st = self.st.lock().unwrap();
        st.reads_lag = false;
        st.ratings_lag = false;
        let lagged = std::mem::take(&mut st.lagged);
        st.history.extend(lagged);
        let r = std::mem::take(&mut st.lagged_ratings);
        st.season_ratings.extend(r);
    }

    pub fn answer(&self, r: &Request) -> Response {
        let path = r.url.trim_start_matches("https://api.trakt.tv").to_string();
        let hook = {
            let mut hooks = self.hooks.lock().unwrap();
            hooks.iter().position(|(p, m, _)| path.starts_with(p.as_str()) && *m == r.method).map(|i| hooks.remove(i).2)
        };
        if let Some(h) = hook {
            h();
        }
        let mut st = self.st.lock().unwrap();
        let p = path.split('?').next().unwrap().to_string();
        if r.method == Method::Post {
            if !st.post_answers.is_empty() {
                let (code, retry) = st.post_answers.remove(0);
                let mut resp = json_response(code, json!({"error": "fake"}));
                if let Some(ra) = retry {
                    resp.headers.push(("Retry-After".into(), ra.into()));
                }
                return resp;
            }
            let b = r.body.clone().unwrap_or(Value::Null);
            let shows = b["shows"].as_array().cloned().unwrap_or_default();
            // Trakt answers every sync POST with how many items it took, by
            // type, and what it could not find (review 6H5 checks the count)
            let (mut n_shows, mut n_seasons, mut n_episodes) = (0u64, 0u64, 0u64);
            match p.as_str() {
                "/sync/history" => {
                    for s in &shows {
                        let id = s["ids"]["trakt"].as_u64().unwrap();
                        for se in s["seasons"].as_array().into_iter().flatten() {
                            for e in se["episodes"].as_array().into_iter().flatten() {
                                let lag = st.reads_lag;
                                let target = if lag { &mut st.lagged } else { &mut st.history };
                                target.push((id, se["number"].as_u64().unwrap() as u32, e["number"].as_u64().unwrap() as u32, e["watched_at"].as_str().map(String::from)));
                                n_episodes += 1;
                            }
                        }
                    }
                }
                "/sync/ratings" => {
                    for s in &shows {
                        let id = s["ids"]["trakt"].as_u64().unwrap();
                        if let Some(v) = s["rating"].as_u64() {
                            if let Some(code) = st.fail_show_rating {
                                return json_response(code, json!({"error": "fake failure"}));
                            }
                            st.show_ratings.insert(id, v as u8);
                            n_shows += 1;
                        }
                        for se in s["seasons"].as_array().into_iter().flatten() {
                            let n = se["number"].as_u64().unwrap() as u32;
                            if st.season_not_found {
                                return json_response(
                                    201,
                                    json!({"added": {"movies": 0, "shows": 0, "seasons": 0, "episodes": 0},
                                           "not_found": {"movies": [], "shows": [], "seasons": [{"number": n}], "episodes": []}}),
                                );
                            }
                            let v = se["rating"].as_u64().unwrap() as u8;
                            if st.ratings_lag {
                                st.lagged_ratings.insert((id, n), v);
                            } else {
                                st.season_ratings.insert((id, n), v);
                            }
                            n_seasons += 1;
                        }
                    }
                }
                "/sync/ratings/remove" => {
                    for s in &shows {
                        let id = s["ids"]["trakt"].as_u64().unwrap();
                        match s["seasons"].as_array() {
                            Some(ss) => {
                                for se in ss {
                                    st.season_ratings.remove(&(id, se["number"].as_u64().unwrap() as u32));
                                    n_seasons += 1;
                                }
                            }
                            None => {
                                st.show_ratings.remove(&id);
                                n_shows += 1;
                            }
                        }
                    }
                }
                _ => {}
            }
            let counts = json!({"movies": 0, "shows": n_shows, "seasons": n_seasons, "episodes": n_episodes});
            let key = if p.ends_with("/remove") { "deleted" } else { "added" };
            return json_response(201, json!({key: counts, "not_found": {"shows": [], "seasons": [], "episodes": [], "movies": []}}));
        }
        // GET
        let parts: Vec<&str> = p.trim_start_matches('/').split('/').collect();
        match parts.as_slice() {
            ["users", "settings"] => {
                let token = r.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.trim_start_matches("Bearer ").to_string());
                match token.and_then(|t| st.users.get(&t).cloned()) {
                    Some((uuid, name)) => json_response(200, json!({"user": {"username": name, "ids": {"slug": name, "uuid": uuid}}})),
                    None => json_response(401, json!({"error": "invalid token"})),
                }
            }
            ["shows", id, "seasons"] => {
                let id: u64 = id.parse().unwrap();
                let v: Vec<Value> = st
                    .shows
                    .get(&id)
                    .map(|seasons| {
                        seasons
                            .iter()
                            .map(|(n, eps)| json!({"number": n, "episodes": eps.iter().map(|(e, a)| json!({"number": e, "first_aired": a})).collect::<Vec<_>>()}))
                            .collect()
                    })
                    .unwrap_or_default();
                json_response(200, json!(v))
            }
            ["shows", id] => {
                let id: u64 = id.parse().unwrap();
                json_response(200, json!({"ids": {"trakt": id}, "status": null}))
            }
            ["shows", id, "progress", "watched"] => {
                let id: u64 = id.parse().unwrap();
                let mut seasons: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
                for h in st.history.iter().filter(|h| h.0 == id && !st.hidden.contains(&(id, h.1))) {
                    seasons.entry(h.1).or_default().insert(h.2);
                }
                let v: Vec<Value> =
                    seasons.iter().map(|(n, eps)| json!({"number": n, "episodes": eps.iter().map(|e| json!({"number": e, "completed": true})).collect::<Vec<_>>()})).collect();
                json_response(200, json!({"seasons": v}))
            }
            ["sync", "history", "shows", id] => {
                let id: u64 = id.parse().unwrap();
                let v: Vec<Value> = st
                    .history
                    .iter()
                    .filter(|h| h.0 == id)
                    .map(|h| json!({"type": "episode", "watched_at": h.3, "episode": {"season": h.1, "number": h.2}, "show": {"ids": {"trakt": id}}}))
                    .collect();
                json_response(200, json!(v))
            }
            ["sync", "ratings", "seasons"] => {
                let v: Vec<Value> = st.season_ratings.iter().map(|((show, n), r)| json!({"rating": r, "show": {"ids": {"trakt": show}}, "season": {"number": n}})).collect();
                json_response(200, json!(v))
            }
            ["sync", "ratings", "shows"] => {
                let v: Vec<Value> = st.show_ratings.iter().map(|(show, r)| json!({"rating": r, "show": {"ids": {"trakt": show}}})).collect();
                json_response(200, json!(v))
            }
            _ => json_response(200, json!([])),
        }
    }
}

/// The network: records every request (through the recorder), and can lose
/// the reply of a POST after Trakt stored it.
pub struct Net {
    pub rec: Arc<Recorder>,
    /// path suffixes whose next POST reply is lost
    pub lose: Mutex<Vec<String>>,
}

impl Http for Net {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        let resp = self.rec.send(r)?;
        let mut lose = self.lose.lock().unwrap();
        if r.method == Method::Post {
            if let Some(i) = lose.iter().position(|p| r.url.ends_with(p.as_str())) {
                lose.remove(i);
                anyhow::bail!("connection reset (fake: reply lost after Trakt stored the write)");
            }
        }
        Ok(resp)
    }
}

pub struct World {
    pub dir: tempfile::TempDir,
    pub path: PathBuf,
    pub db: Db,
    pub http: Arc<Recorder>,
    pub net: Arc<Net>,
    pub fake: Arc<Fake>,
    pub secrets: Arc<MemoryStore>,
    pub trakt: Trakt,
}

pub fn token(access: &str) -> String {
    json!({"access_token": access, "refresh_token": "RT", "created_at": Utc::now().timestamp(), "expires_in": 7776000}).to_string()
}

/// Logged in as the owner (token "AT", user `OWNER`).
pub fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.sqlite3");
    let db = Db::open(&path).unwrap();
    store::set_account(&db, Some((OWNER, "owner"))).unwrap();
    world_with_db(dir, path, db)
}

pub fn world_with_db(dir: tempfile::TempDir, path: PathBuf, db: Db) -> World {
    let fake = Arc::new(Fake::default());
    fake.st.lock().unwrap().users.insert("AT".into(), (OWNER.into(), "owner".into()));
    let f2 = fake.clone();
    let http = Arc::new(Recorder::new(move |r| f2.answer(r)));
    let net = Arc::new(Net { rec: http.clone(), lose: Mutex::new(vec![]) });
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &token("AT")).unwrap();
    let trakt = Trakt::new(net.clone(), secrets.clone(), "cid", "").unpaced();
    World { dir, path, db, http, net, fake, secrets, trakt }
}

impl World {
    pub fn work(&self, bgm: i64, eps: u32, air: &str) -> i64 {
        store::upsert_work(
            &self.db,
            &NewWork { bgm_id: Some(bgm), name: format!("作品{bgm}"), eps: Some(eps), platform: "TV".into(), air_date: Some(air.into()), ..Default::default() },
        )
        .unwrap()
    }
    pub fn map(&self, work: i64, show: u64, season: u32, start: u32) {
        store::save_mapping(&self.db, work, &manual_row(show, season, start)).unwrap();
    }
    pub fn posts(&self) -> Vec<Request> {
        self.http.requests().into_iter().filter(|r| r.method == Method::Post).collect()
    }
    pub fn history_posts(&self) -> usize {
        self.posts().iter().filter(|r| r.url.ends_with("/sync/history")).count()
    }
    /// POSTs that set or remove a show-level (not season) rating
    pub fn show_rating_posts(&self) -> usize {
        self.posts().iter().filter(|r| r.url.contains("/sync/ratings") && r.body.as_ref().is_some_and(|b| b["shows"][0].get("seasons").is_none())).count()
    }
    /// another Tauri command: its own connection
    pub fn other(&self) -> Db {
        Db::open(&self.path).unwrap()
    }
    /// another Trakt client on the same fake network and Credential Manager
    pub fn client(&self) -> Trakt {
        Trakt::new(self.net.clone(), self.secrets.clone(), "cid", "").unpaced()
    }
}

pub fn manual_row(show: u64, season: u32, start: u32) -> MappingRow {
    MappingRow {
        status: MapStatus::Manual,
        kind: Some(Kind::Show),
        trakt_id: Some(show),
        trakt_slug: String::new(),
        trakt_title: format!("show {show}"),
        season,
        episode_start: start,
        trakt_season_eps: None,
        trakt_aired: None,
        airing: false,
        source: "manual".into(),
        reasons: vec![],
        candidates: json!({}),
        updated_at: String::new(),
        version: 0,
        air_status: String::new(),
    }
}

pub fn prepare(db: &Db, trakt: &Trakt, work: i64) -> StoredPlan {
    match sync::prepare_plan(db, trakt, work).unwrap() {
        Prepared::Plan { plan } => plan,
        other => panic!("expected a plan, got {other:?}"),
    }
}

/// Live confirm of the plan the owner was shown.
pub fn confirm_live(db: &Db, trakt: &Trakt, p: &StoredPlan) -> anyhow::Result<Outcome> {
    gate::confirm_live(db, trakt, p.id, &p.hash)
}

pub fn live_on(db: &Db) {
    gate::set_live_write(db, true).unwrap();
}

/// The optional show-rating write (off by default).
pub fn show_rating_on(db: &Db) {
    gate::set_show_rating_write(db, true).unwrap();
}

pub fn rate(db: &Db, work: i64, r: Option<u8>) {
    store::add_event(db, work, 1, r.map_or(EpisodeEvent::Unrate, EpisodeEvent::Rate), None).unwrap();
}

/// Prepare and live-confirm whatever the work needs now; panics if nothing.
pub fn sync_now(w: &World, work: i64) -> Outcome {
    let p = prepare(&w.db, &w.trakt, work);
    confirm_live(&w.db, &w.trakt, &p).unwrap()
}

pub fn one_episode_world(show: u64) -> (World, i64) {
    let w = world();
    w.fake.add_show(show, vec![(1, weekly("2020-01-06", 12))]);
    let work = w.work(show as i64, 12, "2020-01-06");
    w.map(work, show, 1, 1);
    sync::record_progress(&w.db, work, 1, 93.0).unwrap();
    (w, work)
}

/// A finished show with `seasons` seasons of 12 weekly episodes.
pub fn rated_show(w: &World, id: u64, seasons: u32, show_rating: Option<u8>) {
    let s = (1..=seasons).map(|n| (n, weekly(&format!("{}-01-06", 2018 + n), 12))).collect();
    w.fake.add_show(id, s);
    if let Some(r) = show_rating {
        w.fake.st.lock().unwrap().show_ratings.insert(id, r);
    }
}

/// What happens to the first POST that sets the show rating to the value.
#[derive(Clone, Copy)]
pub enum Act {
    /// Trakt answers this status and stores nothing
    Fail(u16),
    /// Trakt stores it, then the reply is lost
    LoseReply,
    /// a 201 whose body cannot be read (cut off); Trakt stored nothing
    Unreadable201,
    /// Respond without storing anything.
    Body(u16, &'static str),
    /// The owner rates a season after this write, before read-back.
    ThenRateSeason(u32, u8),
}

struct OnShowRating {
    fake: Arc<Fake>,
    value: u64,
    act: Act,
    once: AtomicBool,
}

impl Http for OnShowRating {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        let body = r.body.as_ref().unwrap_or(&Value::Null);
        let hit = r.method == Method::Post
            && r.url.ends_with("/sync/ratings")
            && body["shows"][0].get("seasons").is_none()
            && body["shows"][0]["rating"].as_u64() == Some(self.value)
            && self.once.swap(false, Ordering::SeqCst);
        if !hit {
            return Ok(self.fake.answer(r));
        }
        match self.act {
            Act::Fail(code) => Ok(json_response(code, json!({"error": "fake"}))),
            Act::LoseReply => {
                self.fake.answer(r);
                anyhow::bail!("connection reset (fake: reply lost after Trakt stored the write)")
            }
            Act::Unreadable201 => Ok(Response { status: 201, headers: vec![], body: r#"{"not_found":{"shows":["#.into() }),
            Act::Body(code, b) => Ok(Response { status: code, headers: vec![], body: b.into() }),
            Act::ThenRateSeason(season, v) => {
                let resp = self.fake.answer(r);
                let show = body["shows"][0]["ids"]["trakt"].as_u64().unwrap();
                self.fake.st.lock().unwrap().season_ratings.insert((show, season), v);
                Ok(resp)
            }
        }
    }
}

pub fn show_rating_client(fake: &Arc<Fake>, secrets: &Arc<MemoryStore>, value: u64, act: Act) -> Trakt {
    Trakt::new(Arc::new(OnShowRating { fake: fake.clone(), value, act, once: AtomicBool::new(true) }), secrets.clone(), "cid", "").unpaced()
}

pub fn on_show_rating(w: &World, value: u64, act: Act) -> Trakt {
    show_rating_client(&w.fake, &w.secrets, value, act)
}

/// Prepare and live-confirm whatever the work needs now, if anything.
pub fn try_sync(db: &Db, t: &Trakt, work: i64) {
    if let Prepared::Plan { plan } = sync::prepare_plan(db, t, work).unwrap() {
        let _ = confirm_live(db, t, &plan);
    }
}

pub fn show_hold(db: &Db, show: u64) -> Option<store::Hold> {
    store::holds(db).unwrap().into_iter().find(|h| h.item == "rating:show" && h.trakt_id == show)
}

/// The owner checked Trakt, found the show rating is not there, and pressed
/// "重新開放寫入" on it.
pub fn release_show(db: &Db, show: u64) {
    let h = show_hold(db, show).unwrap_or_else(|| panic!("show {show} has a show-rating hold"));
    gate::release_hold(db, h.id).unwrap();
}

pub fn show_rated_5(id: u64, seasons: u32) -> (World, i64) {
    mapped_rated_show(id, seasons, 5)
}

pub fn mapped_rated_show(id: u64, seasons: u32, rating: u8) -> (World, i64) {
    let w = world();
    rated_show(&w, id, seasons, Some(rating));
    let work = w.work(id as i64, 12, "2019-01-06");
    w.map(work, id, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    (w, work)
}

/// The next round: the owner sets 7 on the website, rates S1 9 in the app
/// (the app's first real overwrite this round), then removes it. The
/// restore must put back 7.
pub fn next_round_restores_7(w: &World, db: &Db, work: i64, show: u64) {
    w.fake.st.lock().unwrap().show_ratings.insert(show, 7);
    rate(db, work, Some(9));
    try_sync(db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(show), Some(9), "this round's first overwrite");
    rate(db, work, None);
    try_sync(db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(show), Some(7), "7 was there right before this round's first overwrite");
}

pub struct Cat {
    pub search: HashMap<String, Vec<Candidate>>,
    pub seasons: HashMap<u64, Vec<Season>>,
}
impl Catalog for Cat {
    fn search(&self, q: &str) -> anyhow::Result<Vec<Candidate>> {
        Ok(self.search.get(q).cloned().unwrap_or_default())
    }
    fn seasons(&self, id: u64) -> anyhow::Result<Vec<Season>> {
        Ok(self.seasons.get(&id).cloned().unwrap_or_default())
    }
}

pub fn season_of(n: u32, eps: Vec<(u32, Option<String>)>) -> Season {
    Season { number: n, episodes: eps.into_iter().map(|(e, a)| mapping::Episode { number: e, first_aired: a }).collect() }
}

pub fn show(id: u64, title: &str) -> Candidate {
    Candidate { kind: Kind::Show, trakt_id: id, slug: String::new(), title: title.into(), year: Some(2026) }
}
