//! Phase 1 read test L3: the owner's Trakt token lives 7 days
//! (`expires_in` 604 800 s, seen 2026-11-28); from day 6 every signed-in
//! read first trades the refresh token for a new pair. These tests run that
//! against a simulated Trakt that behaves like the real token endpoint:
//! public PKCE client (no client secret), the refresh token rotates and the
//! old one stops working, signed-in reads need the current access token.

use anime_core::http::{json_response, Http, Method, Request, Response};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::trakt::auth::{Token, REFRESH_REFUSED};
use anime_core::trakt::{Trakt, TOKEN_KEY};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const DAY: i64 = 86_400;
const WEEK: i64 = 7 * DAY;
const REDIRECT: &str = "http://localhost:8765/callback";

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[derive(Default)]
struct State {
    access: String,
    refresh: String,
    generation: u32,
    /// answer the next token requests with these statuses first
    token_failures: Vec<u16>,
    log: Vec<Request>,
}

/// Simulated Trakt: `/oauth/token` and any signed-in GET.
struct FakeTrakt {
    st: Mutex<State>,
}

impl FakeTrakt {
    fn new(access: &str, refresh: &str) -> Arc<Self> {
        Arc::new(FakeTrakt { st: Mutex::new(State { access: access.into(), refresh: refresh.into(), ..State::default() }) })
    }
    fn requests(&self) -> Vec<Request> {
        self.st.lock().unwrap().log.clone()
    }
    fn token_posts(&self) -> Vec<Request> {
        self.requests().into_iter().filter(|r| r.method == Method::Post && r.url.ends_with("/oauth/token")).collect()
    }
    fn gets(&self) -> Vec<Request> {
        self.requests().into_iter().filter(|r| r.method == Method::Get).collect()
    }
    fn fail_next_token_requests(&self, statuses: &[u16]) {
        self.st.lock().unwrap().token_failures.extend_from_slice(statuses);
    }
}

fn bearer(r: &Request) -> Option<String> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("authorization")).map(|(_, v)| v.trim_start_matches("Bearer ").to_string())
}

impl Http for FakeTrakt {
    fn send(&self, req: &Request) -> Result<Response> {
        let mut st = self.st.lock().unwrap();
        st.log.push(req.clone());
        let path = req.url.trim_start_matches("https://api.trakt.tv");
        if req.method == Method::Post && path == "/oauth/token" {
            if !st.token_failures.is_empty() {
                let s = st.token_failures.remove(0);
                return Ok(json_response(s, json!({"error": "server_error"})));
            }
            let b = req.body.clone().unwrap_or(Value::Null);
            let ok = b["grant_type"] == "refresh_token"
                && b["refresh_token"] == st.refresh.as_str()
                && b["client_id"] == "cid"
                && b["redirect_uri"] == REDIRECT
                && b.get("client_secret").is_none();
            if !ok {
                return Ok(json_response(401, json!({"error": "invalid_grant", "error_description": "The provided authorization grant is invalid"})));
            }
            st.generation += 1;
            st.access = format!("AT-{}", st.generation);
            st.refresh = format!("RT-{}", st.generation);
            return Ok(json_response(
                200,
                json!({"access_token": st.access, "refresh_token": st.refresh, "created_at": now(), "expires_in": WEEK, "token_type": "bearer", "scope": "public"}),
            ));
        }
        if req.method == Method::Get {
            if bearer(req).as_deref() != Some(st.access.as_str()) {
                return Ok(json_response(401, json!({"error": "invalid_token"})));
            }
            return Ok(json_response(200, json!({"user": {"username": "me", "ids": {"slug": "me", "uuid": "uuid-me"}}})));
        }
        Ok(json_response(404, json!({})))
    }
}

fn stored(created_at: i64, access: &str, refresh: &str) -> Arc<MemoryStore> {
    let store = Arc::new(MemoryStore::default());
    let t = Token { access_token: access.into(), refresh_token: refresh.into(), created_at, expires_in: WEEK, token_type: "bearer".into(), scope: "public".into() };
    store.set(TOKEN_KEY, &serde_json::to_string(&t).unwrap()).unwrap();
    store
}

fn client(fake: &Arc<FakeTrakt>, store: &Arc<MemoryStore>) -> Trakt {
    Trakt::new(fake.clone(), store.clone(), "cid", REDIRECT).unpaced()
}

fn saved(store: &MemoryStore) -> Token {
    serde_json::from_str(&store.get(TOKEN_KEY).unwrap().unwrap()).unwrap()
}

/// Trakt answering the token request slowly (the refresh is in flight).
struct Slow {
    fake: Arc<FakeTrakt>,
    started: mpsc::Sender<mpsc::Sender<()>>,
}
impl Http for Slow {
    fn send(&self, req: &Request) -> Result<Response> {
        if req.url.ends_with("/oauth/token") {
            let (release, wait) = mpsc::channel();
            self.started.send(release)?;
            wait.recv_timeout(Duration::from_secs(10))?;
        }
        self.fake.send(req)
    }
}

/// M02 (fix 2): the owner logs out while a refresh's answer is still on its
/// way. The logout waits for it, then removes the token: the late answer
/// never puts the login back.
#[test]
fn m02_a_late_refresh_does_not_undo_a_logout() {
    let fake = FakeTrakt::new("AT-0", "RT-0");
    let store = stored(now() - 6 * DAY - 3600, "AT-0", "RT-0");
    let (started, in_flight) = mpsc::channel();
    let slow = Arc::new(Slow { fake: fake.clone(), started });
    let reader = Trakt::new(slow.clone(), store.clone(), "cid", REDIRECT).unpaced();
    let settings = Trakt::new(slow, store.clone(), "cid", REDIRECT).unpaced();
    let (logging_out, started_logout) = mpsc::channel();
    std::thread::scope(|s| {
        let r = s.spawn(|| reader.get("/users/settings", true));
        let release = in_flight.recv_timeout(Duration::from_secs(10)).expect("refresh never started");
        let logout = s.spawn(|| {
            logging_out.send(()).unwrap();
            settings.logout()
        });
        started_logout.recv_timeout(Duration::from_secs(10)).expect("logout never started");
        release.send(()).unwrap();
        r.join().unwrap().expect("the signed-in read used the renewed token");
        logout.join().unwrap().unwrap();
    });
    assert_eq!(fake.token_posts().len(), 1);
    assert_eq!(fake.st.lock().unwrap().generation, 1);
    let revoke = fake.requests().into_iter().find(|r| r.url.ends_with("/oauth/revoke")).expect("logout revoked the renewed token");
    assert_eq!(revoke.body.unwrap()["token"], "AT-1");
    assert!(store.get(TOKEN_KEY).unwrap().is_none(), "logged out stays logged out");
    assert!(!settings.logged_in());
}

/// M02: two commands (two clients, one Credential Manager) read at the same
/// time on day 6. One refreshes; the other uses the new token instead of
/// spending the old refresh token, which Trakt would refuse (and the owner
/// would be told to log in again).
#[test]
fn m02_two_clients_refreshing_at_once_refresh_once() {
    let fake = FakeTrakt::new("AT-0", "RT-0");
    let store = stored(now() - 6 * DAY - 3600, "AT-0", "RT-0");
    let clients: Vec<Trakt> = (0..4).map(|_| client(&fake, &store)).collect();
    // every client has read the old token before any refresh
    for c in &clients {
        assert_eq!(c.stored_token().unwrap().unwrap().refresh_token, "RT-0");
    }
    let results: Vec<_> = std::thread::scope(|s| {
        let hs: Vec<_> = clients.iter().map(|c| s.spawn(move || c.get("/users/settings", true))).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for r in &results {
        assert!(r.is_ok(), "{:#}", r.as_ref().unwrap_err());
    }
    assert_eq!(fake.token_posts().len(), 1, "one refresh for all of them");
    assert_eq!(saved(&store).refresh_token, "RT-1");
    assert!(fake.gets().iter().all(|g| bearer(g).as_deref() == Some("AT-1")), "every read used the new token");
}

#[test]
fn days_one_to_five_use_the_token_as_it_is() {
    for days in [0, 1, 3, 5] {
        let fake = FakeTrakt::new("AT-0", "RT-0");
        let store = stored(now() - days * DAY, "AT-0", "RT-0");
        let t = client(&fake, &store);
        t.whoami().unwrap();
        assert!(fake.token_posts().is_empty(), "day {days}: no refresh");
        assert_eq!(bearer(&fake.gets()[0]).as_deref(), Some("AT-0"));
    }
}

#[test]
fn from_day_six_one_refresh_then_the_new_token_is_used_and_kept() {
    let fake = FakeTrakt::new("AT-0", "RT-0");
    // 6 days and an hour old: less than a day left
    let store = stored(now() - 6 * DAY - 3600, "AT-0", "RT-0");
    let t = client(&fake, &store);
    let who = t.whoami().unwrap();
    assert_eq!(who.name, "me");
    let posts = fake.token_posts();
    assert_eq!(posts.len(), 1, "exactly one token request");
    let body = posts[0].body.clone().unwrap();
    assert_eq!(body["grant_type"], "refresh_token");
    assert_eq!(body["refresh_token"], "RT-0");
    assert_eq!(body["client_id"], "cid");
    assert_eq!(body["redirect_uri"], REDIRECT);
    assert!(body.get("client_secret").is_none(), "a PKCE app has no secret anywhere");
    // the read went out with the new token, which is what is stored now
    assert_eq!(bearer(&fake.gets()[0]).as_deref(), Some("AT-1"));
    let kept = saved(&store);
    assert_eq!((kept.access_token.as_str(), kept.refresh_token.as_str(), kept.expires_in), ("AT-1", "RT-1", WEEK));
    assert!(!kept.needs_refresh(now()), "the new one is good for days");
    // more reads: no more refreshes
    t.whoami().unwrap();
    t.get("/sync/watchlist/shows?page=1&limit=100", true).unwrap();
    assert_eq!(fake.token_posts().len(), 1);
    // the order on the wire: the refresh before any signed-in read
    let reqs = fake.requests();
    assert_eq!(reqs[0].method, Method::Post);
    assert!(reqs[1..].iter().all(|r| r.method == Method::Get));
}

#[test]
fn an_expired_token_is_refreshed_too() {
    let fake = FakeTrakt::new("AT-0", "RT-0");
    let store = stored(now() - 10 * DAY, "AT-0", "RT-0");
    client(&fake, &store).whoami().unwrap();
    assert_eq!(fake.token_posts().len(), 1);
    assert_eq!(saved(&store).access_token, "AT-1");
}

/// The refresh token rotates: after a restart the app must use the new one
/// (Trakt refuses the old one).
#[test]
fn the_rotated_refresh_token_is_the_one_used_next_week() {
    let fake = FakeTrakt::new("AT-0", "RT-0");
    let store = stored(now() - 6 * DAY - 60, "AT-0", "RT-0");
    client(&fake, &store).whoami().unwrap();
    // a week later, a new app start (a new client, the same Credential Manager)
    let mut t = saved(&store);
    t.created_at -= 6 * DAY + 60;
    store.set(TOKEN_KEY, &serde_json::to_string(&t).unwrap()).unwrap();
    client(&fake, &store).whoami().unwrap();
    let posts = fake.token_posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1].body.as_ref().unwrap()["refresh_token"], "RT-1");
    assert_eq!(saved(&store).refresh_token, "RT-2");
}

#[test]
fn a_refused_refresh_asks_to_log_in_again_and_sends_nothing_else() {
    // Trakt no longer knows this refresh token (revoked, or used elsewhere)
    let fake = FakeTrakt::new("AT-9", "RT-9");
    let store = stored(now() - 6 * DAY - 3600, "AT-0", "RT-0");
    let t = client(&fake, &store);
    let e = t.whoami().unwrap_err();
    let msg = format!("{e:#}");
    assert!(msg.contains(REFRESH_REFUSED), "{msg}");
    assert!(msg.contains("HTTP 401"), "{msg}");
    assert!(!msg.contains("RT-0") && !msg.contains("AT-0"), "no token in the message: {msg}");
    assert!(fake.gets().is_empty(), "no signed-in read with a stale token");
    assert_eq!(fake.requests().len(), 1);
    // nothing was overwritten: the owner can still log out cleanly
    assert_eq!(saved(&store).refresh_token, "RT-0");
}

#[test]
fn a_refresh_trakt_cannot_answer_keeps_the_old_token_and_works_later() {
    let fake = FakeTrakt::new("AT-0", "RT-0");
    fake.fail_next_token_requests(&[503]);
    let store = stored(now() - 6 * DAY - 3600, "AT-0", "RT-0");
    let t = client(&fake, &store);
    let e = t.whoami().unwrap_err();
    assert!(format!("{e:#}").contains("HTTP 503"));
    assert!(!format!("{e:#}").contains(REFRESH_REFUSED), "not the owner's fault: no re-login asked");
    assert!(fake.gets().is_empty());
    assert_eq!(saved(&store).access_token, "AT-0", "kept until a new one is in hand");
    // next time it works
    t.whoami().unwrap();
    assert_eq!(fake.token_posts().len(), 2);
    assert_eq!(saved(&store).access_token, "AT-1");
}

/// The new tokens go to Credential Manager only: not in any request's
/// Debug output (what a log would print).
#[test]
fn refreshed_tokens_never_show_in_debug_output() {
    let fake = FakeTrakt::new("AT-0", "RT-0");
    let store = stored(now() - 6 * DAY - 3600, "AT-0", "RT-0");
    let t = client(&fake, &store);
    t.whoami().unwrap();
    for r in fake.requests() {
        let s = format!("{r:?}");
        for secret in ["AT-0", "RT-0", "AT-1", "RT-1"] {
            assert!(!s.contains(secret), "{secret} in {s}");
        }
    }
    assert!(!format!("{:?}", saved(&store)).contains("AT-1"));
}
