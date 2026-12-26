//! Trakt client.
//!
//! * [`auth`]: PKCE login with a localhost redirect (same flow as bangumi2trakt
//!   `trakt.py`), token kept in Windows Credential Manager only.
//! * [`read`]: read-only calls (search, seasons, the owner's progress, ratings,
//!   watchlist).
//! * [`write`]: builds the exact request bodies for a plan; the only function
//!   that sends them is crate-private and called solely by [`crate::gate`].

pub mod auth;
pub mod read;
pub mod write;

use crate::http::{strip_query, Http, Method, Request, Response, StatusError};
use crate::secrets::SecretStore;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const API: &str = "https://api.trakt.tv";
pub const AUTHORIZE: &str = "https://trakt.tv/oauth/authorize";
pub const DEFAULT_REDIRECT: &str = "http://localhost:8765/callback";
/// anime-desktop's own Trakt API app, made for the desktop app alone (owner
/// 2026-11-28; redirect `http://localhost:8765/callback`): the owner only
/// presses "登入 Trakt". A Trakt client id is public (it goes in the
/// `trakt-api-key` header of every request); there is no client secret
/// anywhere in this program, login is PKCE. Settings → 進階 can replace it.
/// To switch apps, change this one line.
pub const BUILTIN_CLIENT_ID: &str = "FQbWqrEOrzByaslxo_wHeCCMuQoPqWEqIY78tXe5cqc";

/// Client ids no longer used (only their first characters are kept): the
/// round-7 built-in, whose Trakt app has no localhost redirect. A saved one
/// counts as nothing saved, so the built-in is used instead.
const RETIRED_CLIENT_ID_PREFIXES: &[&str] = &["o7sSe-6Q"];

/// The saved client id as the owner's own choice: "" when nothing (or a
/// retired id) is saved.
pub fn saved_client_id(saved: Option<&str>) -> &str {
    match saved.map(str::trim) {
        Some(s) if !RETIRED_CLIENT_ID_PREFIXES.iter().any(|p| s.starts_with(p)) => s,
        _ => "",
    }
}

/// The client id the app uses: a saved one wins (older settings keep
/// theirs), an empty, missing or retired one means the built-in.
pub fn client_id_or_builtin(saved: Option<&str>) -> String {
    match saved_client_id(saved) {
        "" => BUILTIN_CLIENT_ID.to_string(),
        s => s.to_string(),
    }
}

/// The redirect the app uses: a saved one wins, else [`DEFAULT_REDIRECT`].
pub fn redirect_or_default(saved: Option<&str>) -> String {
    match saved.map(str::trim) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => DEFAULT_REDIRECT.to_string(),
    }
}
pub const TOKEN_KEY: &str = "trakt-token";
pub const USER_AGENT: &str = concat!("anime-desktop/", env!("CARGO_PKG_VERSION"), " (Windows)");

/// How many times a GET is tried when Trakt keeps answering 429.
pub const GET_ATTEMPTS: u32 = 6;
/// POSTs (writes, token requests) keep the phase-1 rule: 3 attempts, the
/// Retry-After seconds (2 if none) capped at 30.
pub const POST_ATTEMPTS: u32 = 3;
/// One wait for a GET is never longer than this, whatever Retry-After says.
pub const MAX_GET_WAIT: Duration = Duration::from_secs(60);
/// The GET gap never grows beyond this after 429s.
pub const MAX_GET_GAP: Duration = Duration::from_secs(4);
/// Successful GETs in a row before the gap shrinks a step again.
pub const CALM_STEP: u32 = 40;

/// Request pacing, shared by every Trakt client the app makes (phase 1 read
/// test L2): a 429 makes every later GET wait out Retry-After (or a growing
/// back-off), and doubles the gap between GETs for the rest of the batch; it
/// shrinks back only after a run of successful GETs. POSTs keep their own
/// fixed gap.
pub struct Pacer {
    base_get: Duration,
    base_post: Duration,
    state: Mutex<PaceState>,
    sleep: Box<dyn Fn(Duration) + Send + Sync>,
}

#[derive(Debug, Default)]
struct PaceState {
    last_get: Option<Instant>,
    last_post: Option<Instant>,
    /// current gap between GETs, never below `base_get`
    get_gap: Duration,
    /// successful GETs since the last 429
    calm: u32,
    /// no GET before this (Retry-After)
    not_before: Option<Instant>,
}

impl Default for Pacer {
    /// GETs: Trakt allows 1000 per 5 minutes; POSTs: 1 per second.
    fn default() -> Self {
        Pacer::new(Duration::from_millis(350), Duration::from_millis(1100))
    }
}

impl Pacer {
    pub fn new(base_get: Duration, base_post: Duration) -> Self {
        Pacer { base_get, base_post, state: Mutex::new(PaceState { get_gap: base_get, ..PaceState::default() }), sleep: Box::new(std::thread::sleep) }
    }

    /// No pacing at all (tests).
    pub fn unpaced() -> Self {
        Pacer::new(Duration::ZERO, Duration::ZERO)
    }

    /// Replace the sleep (tests record the waits instead of sleeping).
    pub fn with_sleep(mut self, sleep: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        self.sleep = Box::new(sleep);
        self
    }

    /// The gap between GETs right now.
    pub fn get_gap(&self) -> Duration {
        self.state.lock().unwrap().get_gap
    }

    /// Wait for this request's turn. Requests queue on the lock, so a
    /// Retry-After holds back every GET of the app, not only the one that
    /// got the 429. A GET whose turn is further away than [`MAX_GET_WAIT`]
    /// (Trakt asked for longer) is not sent: it fails at once with the time
    /// left, and the deadline keeps holding every later GET (review M03).
    fn wait(&self, get: bool) -> std::result::Result<(), Duration> {
        let mut st = self.state.lock().unwrap();
        let now = Instant::now();
        let (last, gap) = if get { (st.last_get, st.get_gap) } else { (st.last_post, self.base_post) };
        let mut wait = last.map(|t| gap.saturating_sub(now.saturating_duration_since(t))).unwrap_or_default();
        if get {
            if let Some(nb) = st.not_before {
                let left = nb.saturating_duration_since(now);
                if left > MAX_GET_WAIT {
                    return Err(left);
                }
                wait = wait.max(left);
            }
        }
        if !wait.is_zero() {
            (self.sleep)(wait);
        }
        let at = Instant::now();
        if get {
            st.last_get = Some(at);
            st.not_before = None;
        } else {
            st.last_post = Some(at);
        }
        Ok(())
    }

    /// A GET got 429 (the last try too): hold every GET back for what Trakt
    /// asked for (not cut short), keep a later deadline already set by an
    /// overlapping 429, and slow down.
    fn on_get_429(&self, wait: Duration) {
        let mut st = self.state.lock().unwrap();
        let until = Instant::now() + wait;
        st.not_before = Some(st.not_before.map_or(until, |nb| nb.max(until)));
        let floor = self.base_get.max(Duration::from_millis(500));
        st.get_gap = (st.get_gap * 2).max(floor).min(MAX_GET_GAP.max(self.base_get));
        st.calm = 0;
    }

    fn on_get_ok(&self) {
        let mut st = self.state.lock().unwrap();
        if st.get_gap <= self.base_get {
            return;
        }
        st.calm += 1;
        if st.calm >= CALM_STEP {
            st.get_gap = (st.get_gap * 3 / 4).max(self.base_get);
            st.calm = 0;
        }
    }
}

/// How long a 429 asks to wait: `Retry-After` in seconds or as an HTTP
/// date, else the `until` of Trakt's `X-Ratelimit` header.
pub fn retry_after(resp: &Response, now: chrono::DateTime<chrono::Utc>) -> Option<Duration> {
    if let Some(v) = resp.header("Retry-After").map(str::trim) {
        if let Ok(s) = v.parse::<f64>() {
            if s.is_finite() && s >= 0.0 {
                return Some(Duration::from_secs_f64(s.min(86_400.0)));
            }
        }
        if let Ok(t) = chrono::DateTime::parse_from_rfc2822(v) {
            return Some((t.with_timezone(&chrono::Utc) - now).to_std().unwrap_or_default());
        }
    }
    let v: Value = serde_json::from_str(resp.header("X-Ratelimit")?).ok()?;
    let until = chrono::DateTime::parse_from_rfc3339(v["until"].as_str()?).ok()?;
    Some((until.with_timezone(&chrono::Utc) - now).to_std().unwrap_or_default())
}

/// The wait before GET attempt `attempt + 1` after a 429: what Trakt asked
/// for, else 2, 4, 8 … seconds; at least 1 s, at most [`MAX_GET_WAIT`].
pub fn get_backoff(asked: Option<Duration>, attempt: u32) -> Duration {
    get_deadline(asked, attempt).min(MAX_GET_WAIT)
}

/// How long every GET is held back after a 429: what Trakt asked for (a
/// day at most), else the back-off; at least 1 s. Never cut short (M03).
pub fn get_deadline(asked: Option<Duration>, attempt: u32) -> Duration {
    let fallback = Duration::from_secs(2u64.saturating_pow(attempt + 1));
    asked.unwrap_or(fallback).max(Duration::from_secs(1))
}

pub struct Trakt {
    pub http: Arc<dyn Http>,
    pub secrets: Arc<dyn SecretStore>,
    pub client_id: String,
    pub redirect_uri: String,
    pacer: Arc<Pacer>,
    token: Mutex<Option<auth::Token>>,
    /// Phase 3b fix 2 (H1): once a read session pins the token it opened
    /// with ([`Trakt::pin_token`]), every authorised request of this client
    /// sends that token and nothing here reads the credential store again
    /// (a renewal or another login there belongs to someone else's turn).
    pinned: Mutex<Option<auth::Token>>,
}

impl Trakt {
    pub fn new(http: Arc<dyn Http>, secrets: Arc<dyn SecretStore>, client_id: &str, redirect_uri: &str) -> Self {
        Trakt {
            http,
            secrets,
            client_id: client_id.trim().to_string(),
            redirect_uri: if redirect_uri.is_empty() { DEFAULT_REDIRECT.into() } else { redirect_uri.to_string() },
            pacer: Arc::new(Pacer::default()),
            token: Mutex::new(None),
            pinned: Mutex::new(None),
        }
    }

    /// For tests: no pacing.
    pub fn unpaced(self) -> Self {
        self.with_pacer(Arc::new(Pacer::unpaced()))
    }

    /// Share one pacer between the clients of the app (each command makes
    /// its own client; the slow-down after a 429 must outlive it).
    pub fn with_pacer(mut self, pacer: Arc<Pacer>) -> Self {
        self.pacer = pacer;
        self
    }

    pub fn pacer(&self) -> &Arc<Pacer> {
        &self.pacer
    }

    pub(crate) fn headers(&self, auth: bool) -> Result<Vec<(String, String)>> {
        if self.client_id.is_empty() {
            bail!("還沒有設定 Trakt client id（設定頁）");
        }
        let mut h = vec![
            ("trakt-api-version".to_string(), "2".to_string()),
            ("trakt-api-key".to_string(), self.client_id.clone()),
            ("User-Agent".to_string(), USER_AGENT.to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ];
        if auth {
            // a pinned token is the session's (H1); otherwise the stored one, renewed when close to expiry
            let pinned = self.pinned.lock().unwrap().clone();
            let tok = match pinned {
                Some(t) => t,
                None => self.valid_token()?,
            };
            h.push(("Authorization".to_string(), format!("Bearer {}", tok.access_token)));
        }
        Ok(h)
    }

    /// Send with pacing and 429 retries. `guard` runs right before every
    /// attempt goes to the network, after the pacing wait and after a 429
    /// back-off too: if it fails, nothing more is sent.
    ///
    /// GETs: up to [`GET_ATTEMPTS`], each waiting what Trakt asked for (or a
    /// growing back-off), and the whole app's GETs slow down (L2). POSTs:
    /// the phase-1 rule, unchanged.
    pub(crate) fn send_paced(&self, req: Request, guard: Option<&dyn Fn() -> Result<()>>) -> Result<Response> {
        let get = req.method == Method::Get;
        let attempts = if get { GET_ATTEMPTS } else { POST_ATTEMPTS };
        for attempt in 0..attempts {
            if let Err(left) = self.pacer.wait(get) {
                // Trakt asked to wait longer than a command can: not sent now (M03)
                let e: anyhow::Error = StatusError::new(req.method, &req.url, 429).into();
                return Err(e.context(format!("Trakt 要求 {} 秒後再查，這次先不查", left.as_secs().max(1))));
            }
            if let Some(g) = guard {
                g()?;
            }
            let resp = self.http.send(&req)?;
            if resp.status != 429 {
                if get && resp.ok() {
                    self.pacer.on_get_ok();
                }
                return Ok(resp);
            }
            if get {
                // every 429, the last one too, holds back every GET of the
                // app for as long as Trakt asked (M03); the next
                // pacer.wait() sleeps it out or gives up at once
                self.pacer.on_get_429(get_deadline(retry_after(&resp, chrono::Utc::now()), attempt));
            }
            if attempt + 1 == attempts {
                return Ok(resp);
            }
            if !get {
                let wait = resp.header("Retry-After").and_then(|v| v.parse::<u64>().ok()).unwrap_or(2).min(30);
                (self.pacer.sleep)(Duration::from_secs(wait));
            }
        }
        unreachable!()
    }

    /// Read-only GET. `auth` = send the owner's token.
    pub fn get(&self, path_and_query: &str, auth: bool) -> Result<Value> {
        Ok(self.get_with_headers(path_and_query, auth)?.0)
    }

    pub fn get_with_headers(&self, path_and_query: &str, auth: bool) -> Result<(Value, Response)> {
        self.get_guarded(path_and_query, auth, None)
    }

    /// [`Trakt::get_with_headers`] with a `guard` that runs right before the
    /// request goes to the network (after the pacing wait, after a 429
    /// back-off): if it fails nothing is sent. Phase 3b fix 1 (H1): the
    /// statistics' long reads stop as soon as the login is another one.
    pub fn get_guarded(&self, path_and_query: &str, auth: bool, guard: Guard<'_>) -> Result<(Value, Response)> {
        let url = format!("{API}{path_and_query}");
        let req = Request { method: Method::Get, url: url.clone(), headers: self.headers(auth)?, body: None };
        let resp = self.send_paced(req, guard)?;
        if resp.status == 401 {
            bail!("Trakt 回 401：登入失效，請到設定頁重新登入");
        }
        if !resp.ok() {
            // same message as before; the status stays readable (L1)
            return Err(StatusError::new(Method::Get, &url, resp.status).into());
        }
        let v = resp.json().with_context(|| format!("GET {} JSON", strip_query(&url)))?;
        Ok((v, resp))
    }

    /// Every page of a paginated endpoint. Anything but a JSON array, a bad
    /// page count or more pages than the cap is an error: a partial list
    /// would make the planner think something is missing (review M1/H7).
    pub fn get_all(&self, path: &str, auth: bool) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        self.for_each_page(path, auth, |rows| items.extend(rows))?;
        Ok(items)
    }

    /// Planner reads must validate every page, even after a match.
    fn for_each_page(&self, path: &str, auth: bool, visit: impl FnMut(Vec<Value>)) -> Result<()> {
        if let Some(PageLimit { pages, .. }) = self.visit_pages(path, auth, None, MAX_PAGES, visit)? {
            bail!("GET {} 有 {pages} 頁，超過上限 {MAX_PAGES}，停止規劃", strip_query(path));
        }
        Ok(())
    }

    /// [`Trakt::get_all`] that tells the caller when the list has more than
    /// `cap` pages instead of failing (after the first page alone), with
    /// `guard` run before every request (phase 3b fix 1, H7 / H1): the
    /// statistics then read the history by date windows.
    pub fn get_pages(&self, path: &str, auth: bool, guard: Guard<'_>, cap: u32) -> Result<Pages> {
        let mut items = Vec::new();
        match self.visit_pages(path, auth, guard, cap, |rows| items.extend(rows))? {
            Some(PageLimit { pages, items }) => Ok(Pages::TooMany { pages, items }),
            None => Ok(Pages::Complete(items)),
        }
    }

    /// Discard any partial result if a later page fails or exceeds the cap.
    fn visit_pages(&self, path: &str, auth: bool, guard: Guard<'_>, cap: u32, mut visit: impl FnMut(Vec<Value>)) -> Result<Option<PageLimit>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut page = 1;
        let mut expected = None;
        loop {
            let (v, resp) = self.get_guarded(&format!("{path}{sep}page={page}&limit=100"), auth, guard)?;
            let Value::Array(rows) = v else { bail!("GET {} 第 {page} 頁不是清單，停止規劃", strip_query(path)) };
            let pages: u32 = match resp.header("X-Pagination-Page-Count") {
                // A missing count cannot shorten a list the server already advertised.
                None => expected.unwrap_or(1),
                Some(p) => p.trim().parse().with_context(|| format!("GET {} 的頁數看不懂：{p}", strip_query(path)))?,
            };
            if pages > cap {
                let count = resp.header("X-Pagination-Item-Count").and_then(|c| c.trim().parse().ok());
                return Ok(Some(PageLimit { pages, items: count }));
            }
            if expected.is_some_and(|n| n != pages) {
                bail!("GET {} 第 {page} 頁的總頁數已變更，請重新讀取", strip_query(path));
            }
            expected = Some(pages);
            visit(rows);
            if page >= pages {
                return Ok(None);
            }
            page += 1;
        }
    }
}

struct PageLimit {
    pages: u32,
    items: Option<u64>,
}

/// How many pages one list may have ([`Trakt::get_all`]).
pub const MAX_PAGES: u32 = 200;

/// A check run right before a request goes out ([`Trakt::get_guarded`]).
pub type Guard<'a> = Option<&'a dyn Fn() -> Result<()>>;

/// What [`Trakt::get_pages`] read.
#[derive(Debug, Clone, PartialEq)]
pub enum Pages {
    Complete(Vec<Value>),
    /// more pages than the cap: nothing kept; Trakt's page count and, if it
    /// said, its item count
    TooMany {
        pages: u32,
        items: Option<u64>,
    },
}

#[cfg(test)]
pub(crate) fn logged_in_client(http: Arc<crate::http::Recorder>) -> Trakt {
    let store = Arc::new(crate::secrets::MemoryStore::default());
    let token = serde_json::json!({"access_token": "AT", "refresh_token": "RT", "created_at": chrono::Utc::now().timestamp(), "expires_in": 7776000});
    store.set(TOKEN_KEY, &token.to_string()).unwrap();
    Trakt::new(http, store, "cid", "").unpaced()
}

/// Phase 1 read test L2: a 429 is waited out as Trakt asks, and the app's
/// GETs slow down for the rest of the batch.
#[cfg(test)]
mod pacing_tests {
    use super::*;
    use crate::http::{json_response, status_of, Recorder};
    use crate::secrets::MemoryStore;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn recorded_pacer(base_get_ms: u64) -> (Arc<Pacer>, Arc<Mutex<Vec<Duration>>>) {
        let waits = Arc::new(Mutex::new(vec![]));
        let w = waits.clone();
        let p = Pacer::new(Duration::from_millis(base_get_ms), Duration::from_millis(1100)).with_sleep(move |d| w.lock().unwrap().push(d));
        (Arc::new(p), waits)
    }

    /// Answers the first `n` requests with 429 (+ `retry_after` if given), then 200.
    fn limited(n: usize, retry_after: Option<&'static str>) -> Arc<Recorder> {
        let seen = AtomicUsize::new(0);
        Arc::new(Recorder::new(move |_| {
            if seen.fetch_add(1, Ordering::SeqCst) < n {
                let mut r = json_response(429, json!({}));
                if let Some(ra) = retry_after {
                    r.headers.push(("Retry-After".into(), ra.into()));
                }
                r
            } else {
                json_response(200, json!([]))
            }
        }))
    }

    fn client(http: Arc<Recorder>, pacer: Arc<Pacer>) -> Trakt {
        Trakt::new(http, Arc::new(MemoryStore::default()), "cid", "").with_pacer(pacer)
    }

    fn near(d: Duration, secs: f64) -> bool {
        (d.as_secs_f64() - secs).abs() < 0.25
    }

    #[test]
    fn a_429_is_waited_out_as_retry_after_says_and_the_batch_slows_down() {
        let (pacer, waits) = recorded_pacer(350);
        let http = limited(2, Some("7"));
        let t = client(http.clone(), pacer.clone());
        t.get("/search/show,movie?query=a", false).unwrap();
        assert_eq!(http.requests().len(), 3, "two 429s, then the answer");
        let w = waits.lock().unwrap().clone();
        assert_eq!(w.iter().filter(|d| near(**d, 7.0)).count(), 2, "Retry-After 7 s, twice: {w:?}");
        assert!(pacer.get_gap() >= Duration::from_millis(1400), "350 ms → 700 → 1400 after two 429s: {:?}", pacer.get_gap());
        // the next GET of the batch keeps the wider gap
        waits.lock().unwrap().clear();
        t.get("/shows/1?extended=full", false).unwrap();
        let w = waits.lock().unwrap().clone();
        assert!(w.iter().any(|d| *d > Duration::from_millis(1000)), "slower than the 350 ms base: {w:?}");
    }

    #[test]
    fn failed_gets_do_not_relax_rate_limits() {
        let (pacer, _) = recorded_pacer(350);
        pacer.on_get_429(Duration::ZERO);
        let slow = pacer.get_gap();
        let t = client(Arc::new(Recorder::new(|_| json_response(503, json!({})))), pacer.clone());
        for _ in 0..CALM_STEP {
            assert!(t.get("/x", false).is_err());
        }
        assert_eq!(pacer.get_gap(), slow);
    }

    #[test]
    fn the_gap_comes_back_down_after_a_calm_run() {
        let (pacer, _) = recorded_pacer(350);
        let t = client(limited(1, Some("1")), pacer.clone());
        t.get("/x", false).unwrap();
        let slow = pacer.get_gap();
        assert!(slow > Duration::from_millis(350));
        for _ in 0..CALM_STEP * 8 {
            t.get("/x", false).unwrap();
        }
        assert_eq!(pacer.get_gap(), Duration::from_millis(350), "back to the base, never below");
    }

    #[test]
    fn without_retry_after_the_back_off_grows_and_then_it_gives_up() {
        let (pacer, waits) = recorded_pacer(0);
        let http = limited(usize::MAX, None);
        let t = client(http.clone(), pacer);
        let e = t.get("/x", false).unwrap_err();
        assert_eq!(status_of(&e), Some(429), "a typed 429, so the mapping can skip it (L1)");
        assert_eq!(http.requests().len() as u32, GET_ATTEMPTS);
        let w = waits.lock().unwrap().clone();
        for secs in [2.0, 4.0, 8.0, 16.0, 32.0] {
            assert!(w.iter().any(|d| near(*d, secs)), "waited {secs} s: {w:?}");
        }
        assert!(w.iter().all(|d| *d <= MAX_GET_WAIT));
    }

    /// M03: a Retry-After longer than a command can wait is not cut short:
    /// this query is given up at once (a typed 429, so the mapping treats it
    /// like a query Trakt did not answer), and every later GET of the app is
    /// held back too, without being sent.
    #[test]
    fn m03_a_long_retry_after_is_kept_not_cut_short() {
        let (pacer, waits) = recorded_pacer(0);
        let http = limited(1, Some("3600"));
        let e = client(http.clone(), pacer.clone()).get("/x", false).unwrap_err();
        assert_eq!(status_of(&e), Some(429), "{e:#}");
        assert!(crate::http::is_temporary(&e));
        assert_eq!(http.requests().len(), 1, "not asked again before the hour is up");
        assert!(waits.lock().unwrap().iter().all(|d| *d <= MAX_GET_WAIT), "no command sleeps an hour");
        let other = limited(0, None);
        assert!(client(other.clone(), pacer).get("/y", false).is_err());
        assert_eq!(other.requests().len(), 0, "another client waits for the same deadline");
    }

    /// M03: the 429 of the last try still holds back the next query (the
    /// mapping moves on to its next search term).
    #[test]
    fn m03_the_last_429_still_holds_back_the_next_query() {
        let (pacer, waits) = recorded_pacer(0);
        let e = client(limited(usize::MAX, Some("40")), pacer.clone()).get("/x", false).unwrap_err();
        assert_eq!(status_of(&e), Some(429));
        waits.lock().unwrap().clear();
        client(limited(0, None), pacer).get("/next-term", false).unwrap();
        assert!(waits.lock().unwrap().iter().any(|d| near(*d, 40.0)), "{:?}", waits.lock().unwrap());
    }

    /// M03: two 429s answered close together: the shorter deadline does not
    /// replace the longer one.
    #[test]
    fn m03_overlapping_429s_keep_the_later_deadline() {
        let (pacer, waits) = recorded_pacer(0);
        pacer.on_get_429(Duration::from_secs(50));
        pacer.on_get_429(Duration::from_secs(5));
        client(limited(0, None), pacer).get("/x", false).unwrap();
        assert!(waits.lock().unwrap().iter().any(|d| near(*d, 50.0)), "{:?}", waits.lock().unwrap());
    }

    #[test]
    fn one_pacer_holds_back_every_client_of_the_app() {
        let (pacer, waits) = recorded_pacer(0);
        let first = client(limited(1, Some("5")), pacer.clone());
        let second = client(limited(0, None), pacer.clone());
        // the 429 retry of `first` waits; then `second`, a new client, is slowed too
        first.get("/x", false).unwrap();
        waits.lock().unwrap().clear();
        second.get("/y", false).unwrap();
        second.get("/y", false).unwrap();
        assert!(waits.lock().unwrap().iter().any(|d| *d >= Duration::from_millis(400)), "the slower gap carries over");
    }

    #[test]
    fn retry_after_forms() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-28T10:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let with = |k: &str, v: &str| Response { status: 429, headers: vec![(k.into(), v.into())], body: String::new() };
        assert_eq!(retry_after(&with("Retry-After", "12"), now), Some(Duration::from_secs(12)));
        assert_eq!(retry_after(&with("retry-after", " 1.5 "), now), Some(Duration::from_millis(1500)));
        assert_eq!(retry_after(&with("Retry-After", "Sat, 28 Nov 2026 10:00:30 GMT"), now), Some(Duration::from_secs(30)));
        assert_eq!(retry_after(&with("Retry-After", "Sat, 28 Nov 2026 09:00:00 GMT"), now), Some(Duration::ZERO), "in the past");
        let x = r#"{"name":"UNAUTHED_API_GET_LIMIT","period":300,"limit":1000,"remaining":0,"until":"2026-11-28T10:00:45Z"}"#;
        assert_eq!(retry_after(&with("X-Ratelimit", x), now), Some(Duration::from_secs(45)));
        assert_eq!(retry_after(&with("Retry-After", "soon"), now), None);
        assert_eq!(get_backoff(None, 0), Duration::from_secs(2));
        assert_eq!(get_backoff(Some(Duration::ZERO), 0), Duration::from_secs(1), "at least a second");
    }

    /// Writes keep the phase-1 rule: three attempts, Retry-After capped at 30 s.
    #[test]
    fn post_retries_are_unchanged() {
        let (pacer, waits) = recorded_pacer(0);
        let http = limited(usize::MAX, Some("90"));
        let t = client(http.clone(), pacer);
        let req = Request { method: Method::Post, url: format!("{API}/sync/history"), headers: vec![], body: Some(json!({})) };
        let resp = t.send_paced(req, None).unwrap();
        assert_eq!(resp.status, 429);
        assert_eq!(http.requests().len() as u32, POST_ATTEMPTS);
        let w = waits.lock().unwrap().clone();
        assert_eq!(w.iter().filter(|d| **d == Duration::from_secs(30)).count(), 2, "{w:?}");
    }
}

#[cfg(test)]
mod builtin_tests {
    use super::*;

    #[test]
    fn builtin_client_id_is_used_when_nothing_is_saved() {
        assert_eq!(client_id_or_builtin(None), BUILTIN_CLIENT_ID);
        assert_eq!(client_id_or_builtin(Some("")), BUILTIN_CLIENT_ID);
        assert_eq!(client_id_or_builtin(Some("   ")), BUILTIN_CLIENT_ID);
        assert_eq!(redirect_or_default(None), DEFAULT_REDIRECT);
        assert_eq!(redirect_or_default(Some(" ")), DEFAULT_REDIRECT);
    }

    #[test]
    fn a_saved_client_id_and_redirect_win() {
        assert_eq!(client_id_or_builtin(Some(" mine ")), "mine");
        assert_eq!(saved_client_id(Some(" mine ")), "mine");
        assert_eq!(redirect_or_default(Some("http://127.0.0.1:9000/cb")), "http://127.0.0.1:9000/cb");
    }

    /// Owner 2026-11-28: the round-7 Client ID is not used any more, even
    /// when it was saved under 進階.
    #[test]
    fn the_retired_client_id_is_never_used() {
        assert!(BUILTIN_CLIENT_ID.starts_with("FQbW"));
        for p in RETIRED_CLIENT_ID_PREFIXES {
            assert!(!BUILTIN_CLIENT_ID.starts_with(p));
            let saved = format!("{p}xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
            assert_eq!(client_id_or_builtin(Some(&saved)), BUILTIN_CLIENT_ID);
            assert_eq!(saved_client_id(Some(&format!(" {saved} "))), "");
        }
        assert_eq!(saved_client_id(None), "");
    }

    #[test]
    fn builtin_values_look_right() {
        // the Client ID shown on the anime-desktop Trakt app page (base64url, 43 chars)
        assert_eq!(BUILTIN_CLIENT_ID.len(), 43);
        assert!(BUILTIN_CLIENT_ID.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        // same redirect as the Trakt app and bangumi2trakt
        assert_eq!(DEFAULT_REDIRECT, "http://localhost:8765/callback");
        auth::callback_addr(DEFAULT_REDIRECT).unwrap();
    }

    #[test]
    fn requests_carry_the_builtin_client_id() {
        let t = Trakt::new(
            Arc::new(crate::http::Recorder::new(|_| crate::http::json_response(200, serde_json::json!({})))),
            Arc::new(crate::secrets::MemoryStore::default()),
            &client_id_or_builtin(None),
            "",
        );
        let h = t.headers(false).unwrap();
        assert!(h.contains(&("trakt-api-key".to_string(), BUILTIN_CLIENT_ID.to_string())));
        assert_eq!(t.redirect_uri, DEFAULT_REDIRECT);
    }
}
