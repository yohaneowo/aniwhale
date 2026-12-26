//! Trakt OAuth: authorization code + PKCE with a localhost redirect, the flow
//! bangumi2trakt uses for apps without a client secret.
//!
//! The token lives in Windows Credential Manager ([`crate::secrets`]) and in
//! memory. It is never written to SQLite, a file, a log, or sent to the web view.

use super::{Trakt, API, AUTHORIZE, TOKEN_KEY};
use crate::http::{Method, Request};
use anyhow::{bail, Context, Result};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// How long [`LoginControl::cancel`] waits for the login to close its port.
pub const CANCEL_WAIT: Duration = Duration::from_secs(3);
/// The error a cancelled login ends with (the settings page shows it as a
/// plain notice, not as a failure).
pub const CANCELLED: &str = "已取消登入";
/// What a refused token refresh says (the owner has to log in again).
pub const REFRESH_REFUSED: &str = "Trakt 不接受換新 token，請到設定頁按「登出」再「登入 Trakt」";

/// One login attempt, shared by the command that waits for the browser and
/// whoever cancels it.
struct Shared {
    cancelled: AtomicBool,
    /// past cancelling: the login is being kept ([`LoginAttempt::settle`])
    settled: AtomicBool,
    /// true while the loopback port may be open
    listening: Mutex<bool>,
    closed: Condvar,
    /// this attempt's authorize page, for 「重新打開授權頁」
    url: Mutex<Option<String>>,
}

/// The login that is waiting for the browser, if any (owner request
/// 2026-11-28): it can be cancelled at once instead of waiting out
/// [`LOGIN_TIMEOUT`], and its authorize page can be opened again.
#[derive(Default)]
pub struct LoginControl {
    current: Mutex<Option<(u64, Arc<Shared>)>>,
    next: AtomicU64,
}

/// Held for the whole login command; dropping it ends the attempt.
pub struct LoginAttempt<'a> {
    ctl: &'a LoginControl,
    id: u64,
    shared: Arc<Shared>,
}

impl LoginControl {
    /// Start a new attempt. A login still waiting is cancelled first, so a
    /// new 「登入 Trakt」 always finds the port free. Err while one is being
    /// kept ([`LoginAttempt::settle`]): that one ends first.
    pub fn begin(&self) -> Result<LoginAttempt<'_>> {
        let mut current = loop {
            self.cancel();
            let current = self.current.lock().unwrap();
            match current.as_ref() {
                None => break current,
                Some((_, s)) if s.settled.load(Ordering::SeqCst) => bail!("上一次登入正在保存，請稍等一下再試"),
                // begun by someone else since the cancel: cancelled too
                Some(_) => {}
            }
        };
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let shared =
            Arc::new(Shared { cancelled: AtomicBool::new(false), settled: AtomicBool::new(false), listening: Mutex::new(false), closed: Condvar::new(), url: Mutex::new(None) });
        *current = Some((id, shared.clone()));
        Ok(LoginAttempt { ctl: self, id, shared })
    }

    /// Cancel the waiting login: its state and PKCE verifier are void (a code
    /// that still comes back is neither exchanged nor kept), and when this
    /// returns its loopback port is closed. False when no login was waiting,
    /// or it is being kept already.
    pub fn cancel(&self) -> bool {
        let shared = {
            let mut current = self.current.lock().unwrap();
            if current.as_ref().is_some_and(|(_, s)| s.settled.load(Ordering::SeqCst)) {
                return false;
            }
            let Some((_, shared)) = current.take() else { return false };
            shared
        };
        shared.cancelled.store(true, Ordering::SeqCst);
        let open = shared.listening.lock().unwrap();
        let _ = shared.closed.wait_timeout_while(open, CANCEL_WAIT, |listening| *listening).unwrap();
        true
    }

    pub fn pending(&self) -> bool {
        self.current.lock().unwrap().is_some()
    }

    /// The authorize page of the waiting login.
    pub fn authorize_url(&self) -> Option<String> {
        let g = self.current.lock().unwrap();
        g.as_ref().and_then(|(_, s)| s.url.lock().unwrap().clone())
    }
}

impl LoginAttempt<'_> {
    pub fn cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::SeqCst)
    }

    /// Err([`CANCELLED`]) once the attempt was cancelled.
    pub fn check(&self) -> Result<()> {
        if self.cancelled() {
            bail!(CANCELLED);
        }
        Ok(())
    }

    /// From here on the login can't be cancelled (it still counts as pending
    /// until the attempt is dropped); Err([`CANCELLED`]) when it was before.
    pub fn settle(&self) -> Result<()> {
        let current = self.ctl.current.lock().unwrap();
        if !current.as_ref().is_some_and(|(id, _)| *id == self.id) {
            bail!(CANCELLED);
        }
        self.shared.settled.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Wait on the loopback address `addr` for the browser to come back to
    /// `path` with this attempt's `state`: `page` makes the page to open from
    /// the port listened on (`addr` may ask for any free one, port 0), `open`
    /// opens it. The port is closed when this returns; the connection the
    /// browser waits on comes back with its answer, still to be answered.
    /// The website's login ([`crate::member::login`]).
    pub(crate) fn browser_answer(
        &self,
        addr: &str,
        path: &str,
        state: &str,
        timeout: Duration,
        page: impl FnOnce(u16) -> String,
        open: impl FnOnce(&str) -> Result<()>,
    ) -> Result<(TcpStream, Callback)> {
        // marked before the cancel check, so a cancel either stops the bind
        // or waits for the port to close again
        self.set_listening(true);
        let waited = (|| {
            self.check()?;
            let listener = TcpListener::bind(addr).with_context(|| format!("無法監聽 {addr}"))?;
            let url = page(listener.local_addr()?.port());
            *self.shared.url.lock().unwrap() = Some(url.clone());
            open(&url)?;
            wait_for_answer(&listener, path, state, timeout, &|| self.cancelled())
        })();
        *self.shared.url.lock().unwrap() = None;
        self.set_listening(false); // the listener was dropped with the closure
        waited
    }

    fn set_listening(&self, on: bool) {
        *self.shared.listening.lock().unwrap() = on;
        if !on {
            self.shared.closed.notify_all();
        }
    }
}

impl Drop for LoginAttempt<'_> {
    fn drop(&mut self) {
        *self.shared.url.lock().unwrap() = None;
        self.set_listening(false);
        let mut g = self.ctl.current.lock().unwrap();
        if g.as_ref().is_some_and(|(id, _)| *id == self.id) {
            *g = None;
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: String,
    pub created_at: i64,
    pub expires_in: i64,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub scope: String,
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token").field("access_token", &"***").field("refresh_token", &"***").field("created_at", &self.created_at).field("expires_in", &self.expires_in).finish()
    }
}

impl Token {
    pub fn expires_at(&self) -> i64 {
        self.created_at + self.expires_in
    }
    /// Refresh a day early, like bangumi2trakt.
    pub fn needs_refresh(&self, now: i64) -> bool {
        now > self.expires_at() - 86_400
    }
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn random_token(n: usize) -> String {
    let mut buf = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    b64url(&buf)
}

/// (verifier, S256 challenge)
pub fn pkce_pair() -> (String, String) {
    pkce_of(random_token(64))
}

/// `verifier` with its S256 challenge.
pub(crate) fn pkce_of(verifier: String) -> (String, String) {
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub fn authorize_url(client_id: &str, redirect_uri: &str, state: &str, challenge: &str) -> String {
    let mut u = url::Url::parse(AUTHORIZE).unwrap();
    u.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256");
    u.to_string()
}

/// Where to listen for the redirect: only loopback http redirects are accepted.
pub fn callback_addr(redirect_uri: &str) -> Result<(String, String)> {
    let u = url::Url::parse(redirect_uri).context("redirect uri")?;
    let host = u.host_str().unwrap_or("");
    if u.scheme() != "http" || !(host == "localhost" || host == "127.0.0.1") {
        bail!("redirect uri 必須是 http://localhost:<port>/... 或 http://127.0.0.1:<port>/...");
    }
    let port = u.port().unwrap_or(80);
    Ok((format!("127.0.0.1:{port}"), u.path().to_string()))
}

pub enum Callback {
    Code(String),
    Error(String),
}

fn parse_callback(request_line: &str, path: &str, state: &str) -> Option<Callback> {
    // "GET /callback?code=..&state=.. HTTP/1.1"
    let target = request_line.split_whitespace().nth(1)?;
    let u = url::Url::parse(&format!("http://localhost{target}")).ok()?;
    if u.path() != path {
        return None; // favicon and other stray requests
    }
    let q: std::collections::HashMap<String, String> = u.query_pairs().into_owned().collect();
    // A callback that does not carry this login's state belongs to an older
    // login tab (or to someone else): ignore it and keep waiting, whether it
    // is a code or a denial (review M8).
    if q.get("state").map(String::as_str) != Some(state) {
        return None;
    }
    if let Some(e) = q.get("error") {
        return Some(Callback::Error(e.clone()));
    }
    let code = q.get("code")?;
    Some(Callback::Code(code.clone()))
}

fn reply(mut s: TcpStream, msg: &str) {
    let body = format!("<!doctype html><meta charset=utf-8><title>anime-desktop</title><p>{msg}</p>");
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
}

/// Wait for the browser to come back to the loopback redirect, until the
/// timeout or until `cancelled` says stop.
pub fn wait_for_code(listener: &TcpListener, path: &str, state: &str, timeout: Duration, cancelled: &dyn Fn() -> bool) -> Result<String> {
    match wait_for_answer(listener, path, state, timeout, cancelled)? {
        (s, Callback::Code(code)) => {
            reply(s, "授權完成，可以關掉這個分頁回到 anime-desktop。");
            Ok(code)
        }
        (s, Callback::Error(e)) => {
            reply(s, "授權失敗，請回到 anime-desktop。");
            bail!("Trakt 授權失敗：{e}")
        }
    }
}

/// [`wait_for_code`]'s wait: the answer and the connection it came on.
fn wait_for_answer(listener: &TcpListener, path: &str, state: &str, timeout: Duration, cancelled: &dyn Fn() -> bool) -> Result<(TcpStream, Callback)> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cancelled() {
            bail!(CANCELLED);
        }
        match listener.accept() {
            Ok((mut s, _)) => {
                s.set_nonblocking(false)?;
                // A browser may preconnect or split its request across packets.
                // Bound this connection without delaying cancellation until the full deadline.
                s.set_read_timeout(Some(Duration::from_millis(100)))?;
                let until = deadline.min(Instant::now() + Duration::from_secs(5));
                let mut buf = [0u8; 8192];
                let mut n = 0;
                let answer = loop {
                    if cancelled() {
                        bail!(CANCELLED);
                    }
                    if n == buf.len() || Instant::now() >= until {
                        break None;
                    }
                    match s.read(&mut buf[n..]) {
                        Ok(0) => break None,
                        Ok(count) => {
                            if let Some(end) = buf[n..n + count].iter().position(|&b| b == b'\n') {
                                break parse_callback(String::from_utf8_lossy(&buf[..n + end]).trim_end(), path, state);
                            }
                            n += count;
                        }
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => continue,
                        Err(_) => break None,
                    }
                };
                match answer {
                    None => reply(s, ""),
                    Some(answer) => return Ok((s, answer)),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.into()),
        }
    }
    bail!("登入逾時（5 分鐘），請重新登入")
}

/// One token refresh at a time in this app (M02); logging out and keeping
/// a new login take the same turn (fix 2), so a refresh whose answer comes
/// late can never put back a token the owner logged out of or replace a
/// new login. One app at a time (fix 2): no other process refreshes.
static REFRESH_TURN: Mutex<()> = Mutex::new(());

impl Trakt {
    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    pub fn stored_token(&self) -> Result<Option<Token>> {
        if let Some(t) = self.token.lock().unwrap().clone() {
            return Ok(Some(t));
        }
        let Some(raw) = self.secrets.get(TOKEN_KEY)? else { return Ok(None) };
        let t: Token = serde_json::from_str(&raw).context("Credential Manager 裡的 Trakt token 格式不對")?;
        *self.token.lock().unwrap() = Some(t.clone());
        Ok(Some(t))
    }

    /// Forget the token kept in memory and read the stored one again (phase
    /// 3b fix 1, H1): a read session binds itself to the token the store holds
    /// *now*, with the account id and login generation read beside it, not to
    /// one this client read before an earlier login ended.
    pub fn reload_token(&self) -> Result<Option<Token>> {
        *self.token.lock().unwrap() = None;
        self.stored_token()
    }

    fn save_token(&self, t: &Token) -> Result<()> {
        self.secrets.set(TOKEN_KEY, &serde_json::to_string(t)?)?;
        *self.token.lock().unwrap() = Some(t.clone());
        Ok(())
    }

    /// Phase 3b fix 2 (H1): from now on every authorised request of this
    /// client sends `t`, whatever the credential store comes to hold: a read
    /// session uses the one token it opened with for the whole batch and
    /// never reads the shared store again half-way (a renewal or another
    /// login written there meanwhile is not this session's). The token a
    /// session opens with is good for at least a day, longer than any read.
    pub fn pin_token(&self, t: Token) {
        *self.pinned.lock().unwrap() = Some(t);
    }

    /// The token pinned by [`Trakt::pin_token`], if any.
    pub fn pinned_token(&self) -> Option<Token> {
        self.pinned.lock().unwrap().clone()
    }

    pub fn logged_in(&self) -> bool {
        matches!(self.stored_token(), Ok(Some(_)))
    }

    /// A token that is valid for at least a day, refreshing it if needed.
    ///
    /// Review M02: every command has its own client, and a refresh token
    /// works once. Refreshes are taken one at a time in this app, and the
    /// one whose turn it is reads the stored token again first: if another
    /// client refreshed meanwhile, that token is used and nothing is sent.
    pub fn valid_token(&self) -> Result<Token> {
        let Some(mut t) = self.stored_token()? else { bail!("還沒有登入 Trakt（設定頁）") };
        if !t.needs_refresh(Self::now()) {
            return Ok(t);
        }
        let _turn = REFRESH_TURN.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(raw) = self.secrets.get(TOKEN_KEY)? {
            if let Ok(now_stored) = serde_json::from_str::<Token>(&raw) {
                *self.token.lock().unwrap() = Some(now_stored.clone());
                if !now_stored.needs_refresh(Self::now()) {
                    return Ok(now_stored);
                }
                t = now_stored;
            }
        }
        // A public (PKCE) client: no client secret, exactly like the login.
        // The old token stays stored until the new one is in hand, so a
        // failed refresh changes nothing (phase 1 read test L3).
        let fresh = self
            .token_request(json!({
                "refresh_token": t.refresh_token,
                "client_id": self.client_id,
                "redirect_uri": self.redirect_uri,
                "grant_type": "refresh_token",
            }))
            .map_err(|e| match crate::http::status_of(&e) {
                Some(400 | 401 | 403) => e.context(REFRESH_REFUSED),
                _ => e,
            })?;
        self.save_token(&fresh)?;
        Ok(fresh)
    }

    fn token_request(&self, body: serde_json::Value) -> Result<Token> {
        let req = Request {
            method: Method::Post,
            url: format!("{API}/oauth/token"),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("User-Agent".into(), super::USER_AGENT.into()),
                ("trakt-api-version".into(), "2".into()),
                ("trakt-api-key".into(), self.client_id.clone()),
            ],
            body: Some(body),
        };
        let resp = self.http.send(&req)?;
        if !resp.ok() {
            // the body (it may echo what was sent) is never put in the message
            let status: anyhow::Error = crate::http::StatusError::new(Method::Post, &req.url, resp.status).into();
            return Err(status.context(format!("換取 Trakt token 失敗：HTTP {}", resp.status)));
        }
        let t: Token = serde_json::from_str(&resp.body).context("Trakt token 回應格式不對")?;
        Ok(t)
    }

    /// Trade the code for a token. It is kept in memory only, so the caller
    /// can ask Trakt whose it is before anything is stored (review 2H2).
    pub fn exchange_code(&self, code: &str, verifier: &str) -> Result<Token> {
        let t = self.token_request(json!({
            "code": code,
            "client_id": self.client_id,
            "redirect_uri": self.redirect_uri,
            "grant_type": "authorization_code",
            "code_verifier": verifier,
        }))?;
        *self.token.lock().unwrap() = Some(t.clone());
        Ok(t)
    }

    /// Keep the login: the token goes to Credential Manager.
    pub fn keep_token(&self, t: &Token) -> Result<()> {
        let _turn = REFRESH_TURN.lock().unwrap_or_else(|p| p.into_inner());
        self.save_token(t)
    }

    /// Drop a token that was not kept (and ask Trakt to revoke it).
    pub fn forget_token(&self, t: &Token) {
        *self.token.lock().unwrap() = None;
        self.revoke(t);
    }

    /// Full login: listen on the loopback redirect, let `open` show the
    /// authorize page in the system browser, exchange the code. The token is
    /// not stored yet: see [`Trakt::keep_token`].
    ///
    /// The port is closed when this returns. Cancelling `attempt` stops the
    /// wait; this attempt's state and verifier live only in this call, so a
    /// later callback carrying them is never accepted.
    pub fn login(&self, attempt: &LoginAttempt, open: impl FnOnce(&str) -> Result<()>) -> Result<Token> {
        self.login_within(attempt, LOGIN_TIMEOUT, open)
    }

    fn login_within(&self, attempt: &LoginAttempt, timeout: Duration, open: impl FnOnce(&str) -> Result<()>) -> Result<Token> {
        if self.client_id.is_empty() {
            bail!("請先在設定頁填 Trakt client id");
        }
        let (addr, path) = callback_addr(&self.redirect_uri)?;
        // marked before the cancel check, so a cancel either stops the bind
        // or waits for the port to close again
        attempt.set_listening(true);
        let waited = (|| -> Result<(String, String)> {
            attempt.check()?;
            let listener = TcpListener::bind(&addr).with_context(|| format!("無法監聽 {addr}（換個 port 並同步改 Trakt app 的 redirect uri）"))?;
            let (verifier, challenge) = pkce_pair();
            let state = random_token(16);
            let url = authorize_url(&self.client_id, &self.redirect_uri, &state, &challenge);
            *attempt.shared.url.lock().unwrap() = Some(url.clone());
            open(&url)?;
            let code = wait_for_code(&listener, &path, &state, timeout, &|| attempt.cancelled())?;
            Ok((code, verifier))
        })();
        *attempt.shared.url.lock().unwrap() = None;
        attempt.set_listening(false); // the listener was dropped with the closure
        let (code, verifier) = waited?;
        // a code that came back as the owner cancelled is not used
        attempt.check()?;
        let t = self.exchange_code(&code, &verifier)?;
        if attempt.cancelled() {
            self.forget_token(&t);
            bail!(CANCELLED);
        }
        Ok(t)
    }

    fn revoke(&self, t: &Token) {
        let req = Request {
            method: Method::Post,
            url: format!("{API}/oauth/revoke"),
            headers: vec![("Content-Type".into(), "application/json".into()), ("User-Agent".into(), super::USER_AGENT.into())],
            body: Some(json!({"token": t.access_token, "client_id": self.client_id})),
        };
        let _ = self.http.send(&req);
    }

    /// Forget the token locally and ask Trakt to revoke it (best effort).
    pub fn logout(&self) -> Result<()> {
        let _turn = REFRESH_TURN.lock().unwrap_or_else(|p| p.into_inner());
        *self.token.lock().unwrap() = None;
        if let Ok(Some(t)) = self.stored_token() {
            self.revoke(&t);
        }
        *self.token.lock().unwrap() = None;
        self.secrets.delete(TOKEN_KEY)
    }

    /// Whose token this is (`GET /users/settings`): Trakt's stable user id
    /// (`ids.uuid`; the slug only if Trakt sends no uuid) and the name shown.
    pub fn whoami(&self) -> Result<TraktUser> {
        let v = self.get("/users/settings", true)?;
        let u = &v["user"];
        let id = match (u["ids"]["uuid"].as_str(), u["ids"]["slug"].as_str()) {
            (Some(id), _) if !id.is_empty() => id.to_string(),
            (_, Some(slug)) if !slug.is_empty() => format!("slug:{slug}"),
            _ => bail!("Trakt 沒有回傳使用者 ID（/users/settings）"),
        };
        let name = u["username"].as_str().filter(|n| !n.is_empty()).or(u["ids"]["slug"].as_str()).unwrap_or("").to_string();
        Ok(TraktUser { id, name })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktUser {
    pub id: String,
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Recorder};
    use crate::secrets::{MemoryStore, SecretStore};
    use std::sync::Arc;

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let (v, c) = pkce_pair();
        assert!(v.len() >= 43);
        assert_eq!(c, b64url(&Sha256::digest(v.as_bytes())));
        // RFC 7636 appendix B vector
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(b64url(&Sha256::digest(v.as_bytes())), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn authorize_url_carries_pkce_and_state() {
        let u = authorize_url("cid", "http://localhost:8765/callback", "st", "ch");
        assert!(u.starts_with("https://trakt.tv/oauth/authorize?"));
        for part in ["response_type=code", "client_id=cid", "state=st", "code_challenge=ch", "code_challenge_method=S256", "redirect_uri=http%3A%2F%2Flocalhost%3A8765%2Fcallback"]
        {
            assert!(u.contains(part), "{part} in {u}");
        }
    }

    #[test]
    fn only_loopback_redirects() {
        assert_eq!(callback_addr("http://localhost:8765/callback").unwrap(), ("127.0.0.1:8765".into(), "/callback".into()));
        assert!(callback_addr("https://example.com/cb").is_err());
        assert!(callback_addr("http://192.168.0.2:8765/cb").is_err());
    }

    #[test]
    fn callback_checks_state_and_path() {
        assert!(parse_callback("GET /favicon.ico HTTP/1.1", "/callback", "s").is_none());
        assert!(matches!(parse_callback("GET /callback?code=c&state=s HTTP/1.1", "/callback", "s"), Some(Callback::Code(c)) if c == "c"));
        assert!(parse_callback("GET /callback?code=c&state=x HTTP/1.1", "/callback", "s").is_none(), "an old tab's code is ignored");
        assert!(matches!(parse_callback("GET /callback?error=access_denied&state=s HTTP/1.1", "/callback", "s"), Some(Callback::Error(_))));
        assert!(parse_callback("GET /callback?error=access_denied&state=old HTTP/1.1", "/callback", "s").is_none(), "an old tab's denial is ignored");
        assert!(parse_callback("GET /callback?error=access_denied HTTP/1.1", "/callback", "s").is_none());
    }

    /// M8: the old tab's "deny" arrives first, this login's code after it.
    #[test]
    fn stale_denial_does_not_end_the_current_login() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for target in ["/callback?error=access_denied&state=old", "/callback?code=good&state=st"] {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(s, "GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
                let mut buf = String::new();
                let _ = s.read_to_string(&mut buf);
            }
        });
        let code = wait_for_code(&listener, "/callback", "st", Duration::from_secs(10), &|| false).unwrap();
        h.join().unwrap();
        assert_eq!(code, "good");
    }

    #[test]
    fn loopback_server_returns_code() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(b"GET /favicon.ico HTTP/1.1\r\n\r\n").unwrap();
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(b"GET /callback?code=abc&sta").unwrap();
            std::thread::sleep(Duration::from_millis(150));
            s.write_all(b"te=st HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        });
        let code = wait_for_code(&listener, "/callback", "st", Duration::from_secs(10), &|| false).unwrap();
        assert_eq!(code, "abc");
        assert!(h.join().unwrap().contains("授權完成"));
    }

    // ---------------------------------------------- cancelling a login (2026-11-28)

    /// A free loopback port and the redirect on it.
    fn free_redirect() -> (u16, String) {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        (port, format!("http://localhost:{port}/callback"))
    }

    fn state_of(url: &str) -> String {
        url::Url::parse(url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned()
    }

    /// The browser coming back: Ok(reply) or Err when nothing listens.
    fn callback(port: u16, code: &str, state: &str) -> std::io::Result<String> {
        let mut s = TcpStream::connect(("127.0.0.1", port))?;
        write!(s, "GET /callback?code={code}&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        Ok(out)
    }

    fn token_server() -> Arc<Recorder> {
        Arc::new(Recorder::new(|_| json_response(200, serde_json::to_value(token(chrono::Utc::now().timestamp())).unwrap())))
    }

    /// Run a login on another thread; returns the authorize url it opened.
    fn start<'s>(s: &'s std::thread::Scope<'s, '_>, t: &'s Trakt, ctl: &'s LoginControl) -> (String, std::thread::ScopedJoinHandle<'s, Result<Token>>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let h = s.spawn(move || {
            let attempt = ctl.begin().unwrap();
            t.login_within(&attempt, Duration::from_secs(20), |url| {
                tx.send(url.to_string()).unwrap();
                Ok(())
            })
        });
        let url = rx.recv_timeout(Duration::from_secs(5)).expect("authorize page opened");
        (url, h)
    }

    #[test]
    fn saving_and_cancelling_a_login_are_mutually_exclusive() {
        let ctl = LoginControl::default();
        let old = ctl.begin().unwrap();
        assert!(ctl.cancel());
        let current = ctl.begin().unwrap();
        assert!(old.settle().is_err());
        current.settle().unwrap();
        assert!(!ctl.cancel());
    }

    #[test]
    fn cancel_closes_the_port_at_once_and_voids_the_login() {
        let (port, redirect) = free_redirect();
        let http = token_server();
        let store = Arc::new(MemoryStore::default());
        let t = Trakt::new(http.clone(), store.clone(), "cid", &redirect).unpaced();
        let ctl = LoginControl::default();
        std::thread::scope(|s| {
            let (url, h) = start(s, &t, &ctl);
            assert!(ctl.pending());
            assert_eq!(ctl.authorize_url().as_deref(), Some(url.as_str()), "the page can be opened again");
            let pending = TcpStream::connect(("127.0.0.1", port)).unwrap();
            std::thread::sleep(Duration::from_millis(150));
            let asked = Instant::now();
            assert!(ctl.cancel());
            drop(pending);
            assert!(asked.elapsed() < Duration::from_secs(1), "cancel does not wait out the timeout");
            // the port is free the moment cancel returns
            drop(TcpListener::bind(("127.0.0.1", port)).expect("port released"));
            let e = h.join().unwrap().unwrap_err();
            assert_eq!(e.to_string(), CANCELLED);
            assert!(!ctl.pending());
            assert_eq!(ctl.authorize_url(), None);
            // the old tab's callback finds nobody listening
            assert!(callback(port, "late", &state_of(&url)).is_err());
        });
        assert!(http.requests().is_empty(), "no code was exchanged");
        assert_eq!(store.get(TOKEN_KEY).unwrap(), None);
        assert!(!ctl.cancel(), "nothing left to cancel");
    }

    #[test]
    fn after_cancel_a_new_login_works_and_the_old_callback_is_ignored() {
        let (port, redirect) = free_redirect();
        let http = token_server();
        let t = Trakt::new(http.clone(), Arc::new(MemoryStore::default()), "cid", &redirect).unpaced();
        let ctl = LoginControl::default();
        std::thread::scope(|s| {
            let (old_url, old) = start(s, &t, &ctl);
            assert!(ctl.cancel());
            assert!(old.join().unwrap().is_err());
            // 「登入 Trakt」 right away: a new port, state and verifier
            let (new_url, new) = start(s, &t, &ctl);
            let (old_state, new_state) = (state_of(&old_url), state_of(&new_url));
            assert_ne!(old_state, new_state);
            assert_ne!(old_url, new_url, "a new PKCE challenge too");
            // the cancelled login's code comes back late: ignored, still waiting
            let reply = callback(port, "late", &old_state).unwrap();
            assert!(!reply.contains("授權完成"));
            assert!(ctl.pending());
            assert!(callback(port, "fresh", &new_state).unwrap().contains("授權完成"));
            new.join().unwrap().expect("the new login completes");
        });
        let reqs = http.requests();
        assert_eq!(reqs.len(), 1, "only the new code is exchanged");
        assert_eq!(reqs[0].body.as_ref().unwrap()["code"], "fresh");
    }

    #[test]
    fn a_new_login_cancels_the_waiting_one() {
        let (_, redirect) = free_redirect();
        let t = Trakt::new(token_server(), Arc::new(MemoryStore::default()), "cid", &redirect).unpaced();
        let ctl = LoginControl::default();
        std::thread::scope(|s| {
            let (_, first) = start(s, &t, &ctl);
            // the second attempt would fail to bind if the first kept the port
            let (_, second) = start(s, &t, &ctl);
            assert_eq!(first.join().unwrap().unwrap_err().to_string(), CANCELLED);
            assert!(ctl.cancel());
            assert!(second.join().unwrap().is_err());
        });
    }

    /// Cancel pressed while the code is being exchanged: the token is
    /// dropped (and revoked), never handed on to be kept.
    #[test]
    fn a_code_exchanged_as_cancel_is_pressed_is_not_used() {
        let (port, redirect) = free_redirect();
        let ctl = Arc::new(LoginControl::default());
        let c = ctl.clone();
        let http = Arc::new(Recorder::new(move |r| {
            if r.url.ends_with("/oauth/token") {
                c.cancel();
            }
            json_response(200, serde_json::to_value(token(chrono::Utc::now().timestamp())).unwrap())
        }));
        let t = Trakt::new(http.clone(), Arc::new(MemoryStore::default()), "cid", &redirect).unpaced();
        std::thread::scope(|s| {
            let (url, h) = start(s, &t, &ctl);
            callback(port, "c", &state_of(&url)).unwrap();
            assert_eq!(h.join().unwrap().unwrap_err().to_string(), CANCELLED);
        });
        assert!(t.stored_token().unwrap().is_none());
        assert!(http.requests().iter().any(|r| r.url.ends_with("/oauth/revoke")));
    }

    fn token(created_at: i64) -> Token {
        Token { access_token: "AT".into(), refresh_token: "RT".into(), created_at, expires_in: 7_776_000, token_type: "bearer".into(), scope: "public".into() }
    }

    #[test]
    fn token_goes_to_secret_store_only_and_debug_hides_it() {
        let http = Arc::new(Recorder::new(|_| json_response(200, serde_json::to_value(token(chrono::Utc::now().timestamp())).unwrap())));
        let store = Arc::new(MemoryStore::default());
        let t = Trakt::new(http.clone(), store.clone(), "cid", "").unpaced();
        let tok = t.exchange_code("the-code", "the-verifier").unwrap();
        assert!(format!("{tok:?}").contains("***"));
        assert!(!format!("{tok:?}").contains("AT"));
        assert_eq!(store.get(TOKEN_KEY).unwrap(), None, "not kept before the account is known");
        t.keep_token(&tok).unwrap();
        assert!(store.get(TOKEN_KEY).unwrap().unwrap().contains("\"access_token\":\"AT\""));
        let reqs = http.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].url, "https://api.trakt.tv/oauth/token");
        assert_eq!(reqs[0].body.as_ref().unwrap()["code_verifier"], "the-verifier");
        assert!(!format!("{:?}", reqs[0]).contains("the-verifier"));
    }

    #[test]
    fn refresh_when_close_to_expiry() {
        let fresh = token(chrono::Utc::now().timestamp());
        let body = serde_json::to_value(&fresh).unwrap();
        let http = Arc::new(Recorder::new(move |_| json_response(200, body.clone())));
        let store = Arc::new(MemoryStore::default());
        let mut old = token(0);
        old.refresh_token = "OLD-RT".into();
        store.set(TOKEN_KEY, &serde_json::to_string(&old).unwrap()).unwrap();
        let t = Trakt::new(http.clone(), store.clone(), "cid", "").unpaced();
        let got = t.valid_token().unwrap();
        assert_eq!(got.created_at, fresh.created_at);
        let reqs = http.requests();
        assert_eq!(reqs[0].body.as_ref().unwrap()["grant_type"], "refresh_token");
        assert_eq!(reqs[0].body.as_ref().unwrap()["refresh_token"], "OLD-RT");
    }

    #[test]
    fn logout_removes_token() {
        let http = Arc::new(Recorder::new(|_| json_response(200, serde_json::json!({}))));
        let store = Arc::new(MemoryStore::default());
        store.set(TOKEN_KEY, &serde_json::to_string(&token(chrono::Utc::now().timestamp())).unwrap()).unwrap();
        let t = Trakt::new(http, store.clone(), "cid", "").unpaced();
        assert!(t.logged_in());
        t.logout().unwrap();
        assert!(!t.logged_in());
        assert_eq!(store.get(TOKEN_KEY).unwrap(), None);
    }
}
