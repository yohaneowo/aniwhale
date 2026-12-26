//! Danmaku through the website's proxy (phase 2A fix 2, owner 2026-11-28):
//! the app holds no danmaku credentials of any kind. It asks
//! `POST /api/danmaku/match` and `GET /api/danmaku/comment/{episodeId}` on
//! yohaneowo.com (spec: the website repo's `docs/desktop-app-backend.md`
//! §2.4, §3.2) with the member's device token (`Authorization: Bearer`),
//! which the owner pastes in 設定 and which is kept in Windows Credential
//! Manager. Without a token, or while the proxy answers 503 `disabled` (no
//! source chosen yet), danmaku are 「彈幕未啟用」.
//!
//! What leaves the machine for one video: its file name (without folder and
//! extension), the MD5 of its first 16 MiB and its size. Never the video.
//!
//! Fix 3 (review R3-10): a device token belongs to one site — the
//! normalized scheme, host and port of the base it was pasted for
//! ([`token_key`]) — and is only ever sent there. Plain HTTP is allowed only
//! to this machine (127.0.0.1, [::1]) for a local test server. What the
//! proxy answers when it refuses is never passed on: the app keeps one of
//! its own fixed codes with its own words ([`SiteError`]), so nothing the
//! server (or the network) writes reaches the web view or SQLite.
//!
//! Fix 4 (R3-10, owner 2026-11-29): plain HTTP always uses a test token
//! kept apart (`site_test_token@<origin>`), whatever is or is not kept for
//! the website. A test token has its own form ([`valid_test_token`]:
//! `ydtest_…`), which no token the website issues (`ydt_…`) can have, so a
//! request over plain HTTP never carries anything but a test token.

use super::{Comment, DanmakuSource, MatchAnswer, MatchCandidate, MatchQuery, Mode, SourceStatus};
use crate::http::{Http, Method, Request, Response};
use crate::secrets::SecretStore;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::sync::Arc;

/// The website (the proxy is on its dev site until it goes live; 設定 →
/// 進階 can name another base, see [`base_or_default`]).
pub const DEFAULT_BASE: &str = "https://yohaneowo.com";
/// Setting: another base URL for the website (進階).
pub const S_SITE_BASE: &str = "site_base_url";
/// The Credential Manager entry the test versions kept one device token in,
/// for whatever site was set. Never read since fix 3 (removed by hand, docs/phase2a-fix5.md §1).
pub const LEGACY_TOKEN_KEY: &str = "site_device_token";
/// What a local test server's token starts with (fix 4).
pub const TEST_PREFIX: &str = "ydtest_";
pub const USER_AGENT: &str = concat!("anime-desktop/", env!("CARGO_PKG_VERSION"), " (Windows)");

/// What the app says when danmaku cannot be had at all right now.
pub const OFF: &str = "彈幕未啟用";

/// The proxy is off (503 `disabled`) or there is no device token: not an
/// error of this video, nothing is stored for it.
#[derive(Debug)]
pub struct Disabled(pub &'static str);

impl std::fmt::Display for Disabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{OFF}（{}）", self.0)
    }
}
impl std::error::Error for Disabled {}

pub fn is_disabled(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<Disabled>().is_some())
}

/// A device token as the website issues it: `ydt_` and 43 base64url characters.
pub fn valid_token(t: &str) -> bool {
    t.len() == 47 && t.starts_with("ydt_") && t[4..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A local test server's token (fix 4, R3-10): `ydtest_` and 16 to 128
/// base64url characters. Never one the website issues: those are `ydt_`
/// and 43 characters ([`valid_token`]), and no string is both.
pub fn valid_test_token(t: &str) -> bool {
    let Some(rest) = t.strip_prefix(TEST_PREFIX) else { return false };
    (16..=128).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') && !valid_token(t)
}

/// What 設定 may show of a token: its first 8 characters (the website shows the same).
pub fn token_hint(t: &str) -> String {
    t.chars().take(8).collect()
}

/// A site the app may talk to: https with a host, or plain http to this
/// machine only (a local test server). `None` for anything else.
fn origin_of(base: &str) -> Option<(String, String, u16)> {
    let u = url::Url::parse(base.trim()).ok()?;
    if !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    let host = match u.host()? {
        url::Host::Domain(d) => d.to_ascii_lowercase(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => format!("[{ip}]"),
    };
    let loopback = matches!(u.host(), Some(url::Host::Ipv4(ip)) if ip == std::net::Ipv4Addr::LOCALHOST) || matches!(u.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    match u.scheme() {
        "https" => Some(("https".into(), host, u.port_or_known_default()?)),
        "http" if loopback => Some(("http".into(), host, u.port_or_known_default()?)),
        _ => None,
    }
}

/// The site a base names, normalized: `scheme://host:port` (lower case,
/// the port always written). The device token is kept per site (R3-10).
pub fn origin(base: &str) -> Option<String> {
    origin_of(base).map(|(s, h, p)| format!("{s}://{h}:{p}"))
}

/// A base that is nothing but an origin the app may talk to: no path (a
/// lone `/` is fine), no query, no fragment, no credentials (fix 1, H1: a
/// path or query pasted as a base is refused, never kept as one).
pub fn is_bare_origin(base: &str) -> bool {
    let Ok(u) = url::Url::parse(base.trim()) else { return false };
    origin_of(base).is_some() && matches!(u.path(), "" | "/") && u.query().is_none() && u.fragment().is_none()
}

/// A local test server (plain http to this machine).
pub fn is_local_test(base: &str) -> bool {
    origin_of(base).is_some_and(|(s, _, _)| s == "http")
}

/// The Credential Manager entry of the token for the site `base` names:
/// the website's device token (`site_device_token@https://…`), or for a
/// local test server over plain http its test token, kept apart
/// (`site_test_token@http://127.0.0.1:…`, fix 4).
pub fn token_key(base: &str) -> String {
    let kind = if is_local_test(base) { "site_test_token" } else { "site_device_token" };
    format!("{kind}@{}", origin(base).unwrap_or_else(|| "invalid".into()))
}

/// A token the site `base` may be sent: a test token for plain http (fix
/// 4), one the website issued for https.
pub fn fits(base: &str, t: &str) -> bool {
    if is_local_test(base) {
        valid_test_token(t)
    } else {
        valid_token(t)
    }
}

/// The base URL to use: the saved one if it names a site the app may talk
/// to (https, or http to 127.0.0.1 / [::1] for a local test server), else the website.
pub fn base_or_default(saved: Option<&str>) -> String {
    match saved.map(str::trim).filter(|s| !s.is_empty() && origin(s).is_some()) {
        Some(s) => s.trim_end_matches('/').to_string(),
        None => DEFAULT_BASE.to_string(),
    }
}

/// The MD5 of a file's first 16 MiB, as [`crate::danmaku::hash_file`] writes it.
fn is_md5(h: &str) -> bool {
    h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What a local test server refuses to be given.
pub const TEST_ONLY: &str = "本機測試伺服器（http）只用另外存的測試用 token（ydtest_ 開頭）：網站發的 ydt_ token 不會用 http 送出";

/// Validate before an identity change retires any active plays.
pub fn validate_token(base: &str, token: &str) -> Result<()> {
    anyhow::ensure!(origin(base).is_some(), "網址要是 https://…（本機測試可以用 http://127.0.0.1:…）");
    let t = token.trim();
    if t.is_empty() {
        return Ok(());
    }
    if is_local_test(base) {
        anyhow::ensure!(valid_test_token(t), "{TEST_ONLY}");
    } else {
        anyhow::ensure!(valid_token(t), "這不是網站發的裝置 token（應該是 ydt_ 開頭、共 47 個字元）");
    }
    Ok(())
}

/// Keep (or, empty, remove) the token for the site `base` names. Plain
/// http (a local test server) takes only a test token (fix 4, R3-10).
pub fn store_token(secrets: &dyn SecretStore, base: &str, token: &str) -> Result<()> {
    validate_token(base, token)?;
    let key = token_key(base);
    let t = token.trim();
    if t.is_empty() {
        return secrets.delete(&key);
    }
    secrets.set(&key, t)
}

pub struct SiteProxy {
    http: Arc<dyn Http>,
    secrets: Arc<dyn SecretStore>,
    base: String,
}

impl SiteProxy {
    pub fn new(http: Arc<dyn Http>, secrets: Arc<dyn SecretStore>, base: &str) -> SiteProxy {
        SiteProxy { http, secrets, base: base.trim_end_matches('/').to_string() }
    }

    /// This site's token (R3-10: never another site's). Plain http only to
    /// this machine, and only with the test token kept for it (fix 4).
    fn token(&self) -> Result<String> {
        if origin(&self.base).is_none() {
            return Err(Disabled("彈幕代理的網址不對（只接受 https，或本機測試的 http://127.0.0.1）").into());
        }
        match self.secrets.get(&token_key(&self.base))? {
            Some(t) if fits(&self.base, &t) => Ok(t),
            _ if is_local_test(&self.base) => {
                Err(Disabled("沒有本機測試用的 token：到 設定 → 彈幕 貼上 ydtest_ 開頭的測試用 token（網站發的 ydt_ token 不會用 http 送出）").into())
            }
            _ => Err(Disabled("沒有這個網站的裝置 token：到 設定 → 彈幕 貼上網站發的裝置 token").into()),
        }
    }

    fn headers(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![("Authorization".into(), format!("Bearer {}", self.token()?)), ("User-Agent".into(), USER_AGENT.into()), ("Accept".into(), "application/json".into())])
    }

    fn send(&self, req: &Request) -> Result<Value> {
        // the last check before anything leaves (fix 4): over plain http a
        // request goes only to this machine, with a test token or none
        if !origin_of(&req.url).is_some_and(|(scheme, _, _)| scheme == "https") {
            let bearer = req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Authorization")).map(|(_, v)| v.trim_start_matches("Bearer ").to_string());
            if !is_local_test(&req.url) || bearer.is_some_and(|t| !valid_test_token(&t)) {
                return Err(Disabled(TEST_ONLY).into());
            }
        }
        // the network's own error text (addresses, the library's words) stays here
        let resp = self.http.send(req).map_err(|_| SiteError::Network)?;
        if resp.ok() {
            return resp.json().map_err(|_| SiteError::BadAnswer.into());
        }
        Err(refusal(&resp))
    }
}

/// Why the proxy could not be used, as one of the app's own fixed codes
/// (R3-10): nothing the server or the network wrote is kept or shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteError {
    Unauthorized,
    RateLimited,
    Unavailable,
    Upstream,
    BadRequest,
    /// 404 and the like: the site has no danmaku proxy (not live there yet)
    NotFound,
    Http,
    Network,
    BadAnswer,
}

impl SiteError {
    pub fn code(self) -> &'static str {
        match self {
            SiteError::Unauthorized => "site-unauthorized",
            SiteError::RateLimited => "site-rate-limited",
            SiteError::Unavailable => "site-unavailable",
            SiteError::Upstream => "site-upstream",
            SiteError::BadRequest => "site-bad-request",
            SiteError::NotFound => "site-not-found",
            SiteError::Http => "site-http",
            SiteError::Network => "site-network",
            SiteError::BadAnswer => "site-bad-answer",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            SiteError::Unauthorized => "網站不接受這個裝置 token（被撤銷或貼錯了）：到 設定 → 彈幕 重新貼上",
            SiteError::RateLimited => "彈幕代理這一分鐘的次數用完了，稍後再試",
            SiteError::Unavailable => "網站的彈幕代理暫時不能用，稍後再試",
            SiteError::Upstream => "彈幕來源回了錯誤，稍後再試",
            SiteError::BadRequest => "彈幕代理說這個請求不對",
            SiteError::NotFound => "這個網站還沒有彈幕功能（可能還沒上線）：確認 設定 → 彈幕 的網站網址",
            SiteError::Http => "網站的彈幕代理回了錯誤",
            SiteError::Network => "連不上網站的彈幕代理（網路或網站沒有回應）",
            SiteError::BadAnswer => "網站的彈幕代理回了看不懂的內容",
        }
    }
}

impl std::fmt::Display for SiteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.message(), self.code())
    }
}
impl std::error::Error for SiteError {}

/// The proxy's refusals as the app's own words: only the status and
/// whether the body says `disabled` are looked at.
fn refusal(resp: &Response) -> anyhow::Error {
    let disabled = resp.json().ok().is_some_and(|v| v["error"].as_str() == Some("disabled"));
    let e = match resp.status {
        503 if disabled => return Disabled("網站還沒選好彈幕來源").into(),
        401 | 403 => SiteError::Unauthorized,
        429 => SiteError::RateLimited,
        503 => SiteError::Unavailable,
        502 | 504 => SiteError::Upstream,
        400 | 413 | 422 => SiteError::BadRequest,
        404 | 405 | 410 => SiteError::NotFound,
        _ => SiteError::Http,
    };
    e.into()
}

/// `{provider, isMatched, matches: [{episodeId, animeTitle, episodeTitle, shift}]}`.
pub fn parse_match(v: &Value) -> Result<MatchAnswer> {
    let Some(matches) = v["matches"].as_array() else { bail!("彈幕代理的回應沒有 matches") };
    let candidates = matches
        .iter()
        .filter_map(|m| {
            let id = match &m["episodeId"] {
                Value::String(s) if !s.is_empty() && s.len() <= 64 => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => return None,
            };
            Some(MatchCandidate {
                episode_id: id,
                anime_title: m["animeTitle"].as_str().unwrap_or("").to_string(),
                episode_title: m["episodeTitle"].as_str().unwrap_or("").to_string(),
                shift: m["shift"].as_f64().filter(|s| s.is_finite()).unwrap_or(0.0),
            })
        })
        .collect();
    Ok(MatchAnswer {
        is_matched: v["isMatched"].as_bool().unwrap_or(false),
        candidates,
        provider: v["provider"].as_str().filter(|p| p.len() <= 32 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).map(String::from),
    })
}

/// `{comments: [{id, time, mode: scroll|top|bottom, color, text}]}`.
pub fn parse_comments(v: &Value) -> Vec<Comment> {
    let mut out: Vec<Comment> = v["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let time = c["time"].as_f64().filter(|t| t.is_finite() && *t >= 0.0)?;
            let text = c["text"].as_str().filter(|t| !t.trim().is_empty())?.to_string();
            let mode = match c["mode"].as_str() {
                Some("top") => Mode::Top,
                Some("bottom") => Mode::Bottom,
                _ => Mode::Scroll,
            };
            let color = c["color"].as_u64().unwrap_or(0xffffff) as u32 & 0xffffff;
            Some(Comment { time, mode, color, text })
        })
        .collect();
    out.sort_by(|a, b| a.time.total_cmp(&b.time));
    out
}

/// An episode id in a URL path (the proxy's ids are short; anything else is escaped).
fn path_segment(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl DanmakuSource for SiteProxy {
    fn id(&self) -> &'static str {
        "site"
    }

    fn status(&self) -> SourceStatus {
        match self.token() {
            Ok(_) => SourceStatus::Ready { name: "網站的彈幕代理".into() },
            Err(e) => SourceStatus::NotConfigured { reason: e.to_string() },
        }
    }

    fn match_file(&self, q: &MatchQuery) -> Result<MatchAnswer> {
        let mut headers = self.headers()?;
        headers.push(("Content-Type".into(), "application/json".into()));
        let name: String = q.file_name.chars().take(512).collect();
        // exactly these: name, hash, size (and the length when known, and
        // the work's Bangumi id with the episode number when both are known).
        // Phase 3d: a 放映廳 video has no file here to hash (§7.3.6): its
        // query carries no MD5, and then no fileHash is sent (the proxy
        // matches by name and the Bangumi episode)
        let mut body = json!({ "fileName": name, "fileSize": q.file_size });
        if is_md5(&q.file_hash) {
            body["fileHash"] = json!(q.file_hash);
        }
        if q.duration > 0 {
            body["videoDuration"] = json!(q.duration.min(86_400));
        }
        if let Some((bangumi_id, episode)) = q.bangumi_sent() {
            body["bangumiId"] = json!(bangumi_id);
            body["episode"] = json!(episode);
        }
        let req = Request { method: Method::Post, url: format!("{}/api/danmaku/match", self.base), headers, body: Some(body) };
        parse_match(&self.send(&req)?)
    }

    fn comments(&self, episode_id: &str) -> Result<Vec<Comment>> {
        self.comments_for(episode_id, None)
    }

    fn comments_for(&self, episode_id: &str, provider: Option<&str>) -> Result<Vec<Comment>> {
        if episode_id.is_empty() || episode_id.len() > 64 {
            bail!("彈幕集數代號不對");
        }
        let url = format!("{}/api/danmaku/comment/{}?convert=none", self.base, path_segment(episode_id));
        let req = Request { method: Method::Get, url, headers: self.headers()?, body: None };
        let reply = self.send(&req)?;
        if let (Some(expected), Some(actual)) = (provider, reply["provider"].as_str()) {
            if expected != actual {
                return Err(super::ProviderChanged.into());
            }
        }
        anyhow::ensure!(reply["comments"].is_array(), SiteError::BadAnswer);
        Ok(parse_comments(&reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Recorder};
    use crate::secrets::MemoryStore;

    const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";

    const BASE: &str = "https://dev.example.test/";

    fn proxy(http: Arc<Recorder>, token: Option<&str>) -> SiteProxy {
        let s = Arc::new(MemoryStore::default());
        if let Some(t) = token {
            store_token(s.as_ref(), BASE, t).unwrap();
        }
        SiteProxy::new(http, s, BASE)
    }

    fn q() -> MatchQuery {
        MatchQuery { file_name: "[G] A - 01 [1080p]".into(), file_hash: "0123456789abcdef0123456789abcdef".into(), file_size: 734_003_200, duration: 0, bangumi_episode: None }
    }

    #[test]
    fn uppercase_https_uses_the_same_site_token() {
        let secrets = Arc::new(MemoryStore::default());
        store_token(secrets.as_ref(), BASE, TOKEN).unwrap();
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({"matches": []}))));
        SiteProxy::new(http.clone(), secrets, "HTTPS://dev.example.test").match_file(&q()).unwrap();
        assert_eq!(http.requests().len(), 1);
    }

    #[test]
    fn malformed_comments_do_not_poison_the_cache() {
        let db = crate::db::Db::open_in_memory().unwrap();
        for reply in [Value::Null, json!({}), json!({"comments": null}), json!({"comments": {}})] {
            let p = proxy(Arc::new(Recorder::new(move |_| json_response(200, reply.clone()))), Some(TOKEN));
            let e = super::super::comments_cached(&db, &p, "site:a", "1").unwrap_err();
            assert_eq!(e.downcast_ref::<SiteError>(), Some(&SiteError::BadAnswer));
            assert!(db.cache_get("danmaku:site:a:1").unwrap().is_none());
        }
        let p = proxy(Arc::new(Recorder::new(|_| json_response(200, json!({"comments": []})))), Some(TOKEN));
        assert!(super::super::comments_cached(&db, &p, "site:a", "1").unwrap().is_empty());
        assert!(db.cache_get("danmaku:site:a:1").unwrap().is_some());
    }

    #[test]
    fn a_provider_change_rematches_before_caching_comments() {
        use crate::media::{self, DanmakuState};
        let db = crate::db::Db::open_in_memory().unwrap();
        let key = media::media_key(&q().file_hash, q().file_size);
        media::save_danmaku_match(&db, &key, "A", "site:a", DanmakuState::Matched, Some(("1", "A", "", 0.0)), &json!([]), None).unwrap();
        let http = Arc::new(Recorder::new(|req| {
            if req.url.ends_with("/match") {
                json_response(200, json!({"provider":"b","isMatched":true,"matches":[{"episodeId":"2"}]}))
            } else {
                json_response(200, json!({"provider":"b","comments":[]}))
            }
        }));
        let p = proxy(http.clone(), Some(TOKEN));
        crate::danmaku::prepare(&db, &p, &q(), &Default::default(), std::path::Path::new(".")).unwrap();
        assert_eq!(http.requests().len(), 3);
        assert!(db.cache_get("danmaku:site:a:1").unwrap().is_none());
        assert!(db.cache_get("danmaku:site:b:2").unwrap().is_some());
        assert_eq!(media::danmaku(&db, &key).unwrap().unwrap().source, "site:b");
    }

    #[test]
    fn tokens_and_bases() {
        assert!(valid_token(TOKEN));
        assert!(!valid_token("ydt_short"));
        assert!(!valid_token(&TOKEN.replace("ydt_", "xyz_")));
        assert!(!valid_token(&format!("{}!", &TOKEN[..46])));
        assert_eq!(token_hint(TOKEN), "ydt_0123");
        assert_eq!(base_or_default(None), DEFAULT_BASE);
        assert_eq!(base_or_default(Some("https://dev.example.test/")), "https://dev.example.test");
        assert_eq!(base_or_default(Some("http://127.0.0.1:3000")), "http://127.0.0.1:3000");
        assert_eq!(base_or_default(Some("http://evil.example")), DEFAULT_BASE, "plain http only for a local test server");
        assert_eq!(base_or_default(Some("http://localhost:3000")), DEFAULT_BASE, "a name can point anywhere: only the loopback address");
        assert_eq!(base_or_default(Some("http://[::1]:3000")), "http://[::1]:3000");
        assert_eq!(base_or_default(Some("file:///C:/x")), DEFAULT_BASE);
        assert_eq!(base_or_default(Some("https://user:pw@yohaneowo.com")), DEFAULT_BASE);
    }

    /// R3-10: a device token belongs to the scheme, host and port of the
    /// site it was pasted for. Another site — the dev site, a local test
    /// server, the same host on another port — has its own (or none): the
    /// website's token is never sent to it, and a local test server's token
    /// can never be the website's.
    #[test]
    fn r3_10_a_device_token_goes_only_to_its_own_site() {
        assert_eq!(origin("https://YoHaneOwo.com/").as_deref(), Some("https://yohaneowo.com:443"));
        assert_eq!(origin("https://yohaneowo.com:443/x").as_deref(), Some("https://yohaneowo.com:443"));
        assert_eq!(origin("http://127.0.0.1:3000").as_deref(), Some("http://127.0.0.1:3000"));
        assert_eq!(origin("http://192.168.1.2:3000"), None, "plain http to another machine: never");
        assert_ne!(token_key("https://yohaneowo.com"), token_key("https://dev.example.test"));
        assert_ne!(token_key("https://yohaneowo.com"), token_key("https://yohaneowo.com:8443"));
        assert_ne!(token_key("https://yohaneowo.com"), token_key("http://127.0.0.1:443"));
        assert_eq!(token_key("https://yohaneowo.com"), token_key("HTTPS://yohaneowo.com:443/"));
        let secrets = Arc::new(MemoryStore::default());
        store_token(secrets.as_ref(), DEFAULT_BASE, TOKEN).unwrap();
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({"isMatched": false, "matches": []}))));
        // the website: its token
        SiteProxy::new(http.clone(), secrets.clone(), DEFAULT_BASE).match_file(&q()).unwrap();
        assert!(http.requests()[0].headers.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {TOKEN}")));
        // the dev site and a local test server: nothing sent without their own token
        for other in ["https://dev.example.test", "http://127.0.0.1:3000", "https://yohaneowo.com:8443"] {
            let p = SiteProxy::new(http.clone(), secrets.clone(), other);
            assert!(matches!(p.status(), SourceStatus::NotConfigured { .. }), "{other}");
            assert!(is_disabled(&p.match_file(&q()).unwrap_err()), "{other}");
        }
        assert_eq!(http.requests().len(), 1, "the website's token went nowhere else");
        // a local test server cannot be given the website's token
        let e = store_token(secrets.as_ref(), "http://127.0.0.1:3000", TOKEN).unwrap_err();
        assert!(e.to_string().contains("測試用"), "{e}");
        let test_token = "ydtest_TESTTESTTESTTESTTESTTESTTESTTESTTESTTEST";
        store_token(secrets.as_ref(), "http://127.0.0.1:3000", test_token).unwrap();
        SiteProxy::new(http.clone(), secrets.clone(), "http://127.0.0.1:3000").match_file(&q()).unwrap();
        let last = http.requests().last().unwrap().clone();
        assert!(last.url.starts_with("http://127.0.0.1:3000/"));
        assert!(last.headers.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {test_token}")));
        // a token put there some other way is not sent either
        secrets.set(&token_key("http://127.0.0.1:3000"), TOKEN).unwrap();
        assert!(is_disabled(&SiteProxy::new(http.clone(), secrets.clone(), "http://127.0.0.1:3000").match_file(&q()).unwrap_err()));
        assert_eq!(http.requests().len(), 2);
    }

    const TEST: &str = "ydtest_0123456789abcdefghijk";

    /// Fix 4 (R3-10): a test token and a token the website issues can never
    /// be the same string: `ydtest_…` (16 to 128 more) and `ydt_` with 43.
    #[test]
    fn fix4_r3_10_a_test_token_is_never_a_websites_token() {
        assert!(valid_test_token(TEST));
        assert!(!valid_token(TEST));
        assert!(!valid_test_token(TOKEN));
        assert!(!valid_test_token("ydtest_short"), "at least 16 after the prefix");
        assert!(!valid_test_token(&format!("ydtest_{}", "a".repeat(129))));
        assert!(!valid_test_token("ydtest_0123456789abcdef!"));
        assert!(!valid_test_token("ydt_test_0123456789abcdefghijk"), "the website's prefix is not a test token");
        // every string of the website's form has '_' where a test token has 'e'
        for t in [TOKEN.to_string(), format!("ydt_{}", "e".repeat(43)), format!("ydt_test_{}", "x".repeat(38))] {
            assert!(valid_token(&t) && !valid_test_token(&t), "{t}");
        }
    }

    /// Fix 4 (R3-10): plain http always uses the test token kept apart
    /// (`site_test_token@…`), whatever the website's entry holds or not;
    /// https never takes a test token; and the last check before anything
    /// leaves refuses plain http carrying anything but a test token.
    #[test]
    fn fix4_r3_10_plain_http_uses_only_the_test_token_kept_apart() {
        assert_eq!(token_key("http://127.0.0.1:3000"), "site_test_token@http://127.0.0.1:3000");
        assert_eq!(token_key("http://[::1]:3000/"), "site_test_token@http://[::1]:3000");
        assert_eq!(token_key(DEFAULT_BASE), "site_device_token@https://yohaneowo.com:443");
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({"isMatched": false, "matches": []}))));
        for website in [None, Some(TOKEN)] {
            let secrets = Arc::new(MemoryStore::default());
            if let Some(t) = website {
                store_token(secrets.as_ref(), DEFAULT_BASE, t).unwrap();
            }
            let local = SiteProxy::new(http.clone(), secrets.clone(), "http://127.0.0.1:3000");
            assert!(matches!(local.status(), SourceStatus::NotConfigured { reason } if reason.contains("ydtest_")), "no test token yet: off");
            let before = http.requests().len();
            assert!(is_disabled(&local.match_file(&q()).unwrap_err()));
            assert_eq!(http.requests().len(), before, "nothing sent without a test token");
            store_token(secrets.as_ref(), "http://127.0.0.1:3000", TEST).unwrap();
            assert_eq!(secrets.get("site_test_token@http://127.0.0.1:3000").unwrap().as_deref(), Some(TEST), "kept apart");
            local.match_file(&q()).unwrap();
            let last = http.requests().last().unwrap().clone();
            assert!(last.url.starts_with("http://127.0.0.1:3000/") && last.headers.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {TEST}")));
            // the website's entry is never read for http, and a test token is never sent to https
            let e = store_token(secrets.as_ref(), DEFAULT_BASE, TEST).unwrap_err();
            assert!(e.to_string().contains("ydt_"), "{e}");
            if website.is_none() {
                secrets.set(&token_key(DEFAULT_BASE), TEST).unwrap();
                let n = http.requests().len();
                assert!(is_disabled(&SiteProxy::new(http.clone(), secrets.clone(), DEFAULT_BASE).match_file(&q()).unwrap_err()));
                assert_eq!(http.requests().len(), n);
            }
        }
        // the last check: whatever a request was built with, plain http goes
        // to this machine only, with a test token or none
        let secrets = Arc::new(MemoryStore::default());
        let p = SiteProxy::new(http.clone(), secrets, "http://127.0.0.1:3000");
        let n = http.requests().len();
        for (url, bearer) in [
            ("http://127.0.0.1:3000/api/danmaku/match", Some(TOKEN)),
            ("http://127.0.0.1:3000/x", Some("anything")),
            ("http://evil.example/api", Some(TEST)),
            ("http://192.168.1.2/api", None),
        ] {
            let headers = bearer.map(|b| vec![("Authorization".to_string(), format!("Bearer {b}"))]).unwrap_or_default();
            let e = p.send(&Request { method: Method::Get, url: url.into(), headers, body: None }).unwrap_err();
            assert!(is_disabled(&e), "{url}: {e:#}");
        }
        assert_eq!(http.requests().len(), n, "none of them left");
        p.send(&Request { method: Method::Get, url: "http://127.0.0.1:3000/ok".into(), headers: vec![("Authorization".into(), format!("Bearer {TEST}"))], body: None }).unwrap();
        assert_eq!(http.requests().len(), n + 1);
    }

    /// No device token: 「彈幕未啟用」 and nothing is sent anywhere.
    #[test]
    fn without_a_token_nothing_is_asked() {
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({}))));
        let p = proxy(http.clone(), None);
        assert!(matches!(p.status(), SourceStatus::NotConfigured { reason } if reason.contains(OFF)));
        let e = p.match_file(&q()).unwrap_err();
        assert!(is_disabled(&e), "{e:#}");
        assert!(p.comments("1").is_err());
        assert!(http.requests().is_empty());
    }

    /// The requests: the two endpoints, the device token as Bearer, only the
    /// three facts about the video; the answers in the proxy's shape.
    #[test]
    fn match_and_comments_through_the_proxy() {
        let http = Arc::new(Recorder::new(|r| {
            if r.url.ends_with("/api/danmaku/match") {
                json_response(
                    200,
                    json!({"provider": "dandanplay", "isMatched": true, "matches": [{"episodeId": "123450001", "animeTitle": "A", "episodeTitle": "第1话", "shift": -1.5}], "cached": false}),
                )
            } else {
                json_response(
                    200,
                    json!({"provider": "dandanplay", "count": 3, "comments": [
                    {"id": "1", "time": 12.5, "mode": "scroll", "color": 16711680, "text": "red"},
                    {"id": "2", "time": 3.0, "mode": "top", "color": 16777215, "text": "top"},
                    {"id": "3", "time": 4.0, "mode": "bottom", "color": 255, "text": " "}
                ], "cached": true}),
                )
            }
        }));
        let p = proxy(http.clone(), Some(TOKEN));
        assert!(matches!(p.status(), SourceStatus::Ready { .. }));
        let a = p.match_file(&q()).unwrap();
        assert!(a.is_matched);
        assert_eq!(a.provider.as_deref(), Some("dandanplay"));
        assert_eq!((a.candidates[0].episode_id.as_str(), a.candidates[0].shift), ("123450001", -1.5));
        let c = p.comments(&a.candidates[0].episode_id).unwrap();
        assert_eq!(c.len(), 2, "an empty text is dropped");
        assert_eq!((c[0].time, c[0].mode), (3.0, Mode::Top));
        assert_eq!((c[1].mode, c[1].color), (Mode::Scroll, 0xff0000));
        let reqs = http.requests();
        assert_eq!(reqs[0].url, "https://dev.example.test/api/danmaku/match");
        assert_eq!(reqs[0].method, Method::Post);
        let body = reqs[0].body.as_ref().unwrap().as_object().unwrap();
        let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["fileHash", "fileName", "fileSize"], "nothing else about the video");
        assert_eq!(reqs[1].url, "https://dev.example.test/api/danmaku/comment/123450001?convert=none");
        for r in &reqs {
            assert!(r.headers.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {TOKEN}")));
            assert!(!format!("{r:?}").contains(TOKEN), "the token never shows in Debug output: {r:?}");
        }
        // an id with odd characters stays one path segment
        let _ = p.comments("a/b?c");
        assert!(http.requests().last().unwrap().url.ends_with("/comment/a%2Fb%3Fc?convert=none"));
    }

    /// 503 `disabled` (no source chosen on the website yet): 「彈幕未啟用」,
    /// not an error of the video. Other refusals, a broken answer and the
    /// network failing are one of the app's fixed codes with its own words
    /// (R3-10): nothing the server sends back, nothing of the network's
    /// error text.
    #[test]
    fn r3_10_refusals_are_the_apps_fixed_codes() {
        let junk = "Bearer ydt_secret <script>alert(1)</script> upstream said: db password hunter2";
        for (status, code, want) in [
            (503, "disabled", OFF),
            (401, "unauthorized", "site-unauthorized"),
            (429, "tooManyRequests", "site-rate-limited"),
            (503, junk, "site-unavailable"),
            (502, junk, "site-upstream"),
            (400, junk, "site-bad-request"),
            (500, junk, "site-http"),
        ] {
            let body = json!({"error": code, "message": junk, "echo": "Bearer ydt_secret"});
            let http = Arc::new(Recorder::new(move |_| json_response(status, body.clone())));
            let e = proxy(http, Some(TOKEN)).match_file(&q()).unwrap_err();
            let s = format!("{e:#}");
            assert!(s.contains(want), "{status} {code}: {s}");
            for bad in ["ydt_", "script", "hunter2", "upstream said"] {
                assert!(!s.contains(bad), "nothing the server writes back is shown: {s}");
            }
            assert_eq!(is_disabled(&e), code == "disabled", "{status} {code}");
        }
        // a 2xx that is not JSON, and the network failing with its own text
        let http = Arc::new(Recorder::new(move |_| crate::http::Response { status: 200, headers: vec![], body: format!("<html>{junk}</html>") }));
        let s = format!("{:#}", proxy(http, Some(TOKEN)).match_file(&q()).unwrap_err());
        assert!(s.contains("site-bad-answer") && !s.contains("hunter2"), "{s}");
        struct Down;
        impl Http for Down {
            fn send(&self, _: &Request) -> Result<Response> {
                anyhow::bail!("POST https://dev.example.test/api/danmaku/match: Connection refused (10.0.0.7:443) hunter2")
            }
        }
        let s = SiteProxy::new(
            Arc::new(Down),
            {
                let m = Arc::new(MemoryStore::default());
                store_token(m.as_ref(), BASE, TOKEN).unwrap();
                m
            },
            BASE,
        )
        .match_file(&q())
        .map(|_| ())
        .unwrap_err();
        let s = format!("{s:#}");
        assert!(s.contains("site-network") && !s.contains("10.0.0.7") && !s.contains("hunter2"), "{s}");
    }

    /// The website before its danmaku proxy is live there (the owner's
    /// production site, 2026-11-29): 404 and the like say so in words the
    /// owner understands, not 「回了錯誤」, and nothing the server wrote.
    #[test]
    fn a_site_without_the_danmaku_proxy_says_so() {
        let junk = "<html>Not Found hunter2</html>";
        for status in [404, 405, 410] {
            let http = Arc::new(Recorder::new(move |_| crate::http::Response { status, headers: vec![], body: junk.into() }));
            let p = proxy(http, Some(TOKEN));
            for e in [p.match_file(&q()).unwrap_err(), p.comments("123").unwrap_err()] {
                let s = format!("{e:#}");
                assert!(s.contains("這個網站還沒有彈幕功能（可能還沒上線）"), "{status}: {s}");
                assert!(s.contains("site-not-found") && !s.contains("hunter2") && !s.contains("Not Found"), "{status}: {s}");
                assert!(!is_disabled(&e), "an error of the site, not 彈幕未啟用");
            }
        }
    }

    /// Owner 2026-11-29: with the work's Bangumi subject id and the episode
    /// number known, both go with the match (to this site's proxy only);
    /// unknown (or a Bangumi id of 0), only the file's three fields.
    #[test]
    fn the_bangumi_id_and_the_episode_go_with_the_match_when_known() {
        let ok = json!({"isMatched": false, "matches": []});
        let http = Arc::new(Recorder::new(move |_| json_response(200, ok.clone())));
        let p = proxy(http.clone(), Some(TOKEN));
        p.match_file(&MatchQuery { bangumi_episode: Some((400602, 5)), ..q() }).unwrap();
        p.match_file(&q()).unwrap();
        p.match_file(&MatchQuery { bangumi_episode: Some((0, 5)), ..q() }).unwrap();
        let reqs = http.requests();
        let body = |i: usize| reqs[i].body.clone().unwrap();
        let keys = |i: usize| {
            let mut k: Vec<String> = body(i).as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(keys(0), ["bangumiId", "episode", "fileHash", "fileName", "fileSize"]);
        assert_eq!(body(0)["bangumiId"], 400602);
        assert_eq!(body(0)["episode"], 5);
        assert_eq!(keys(1), ["fileHash", "fileName", "fileSize"], "not known: not sent");
        assert_eq!(keys(2), ["fileHash", "fileName", "fileSize"], "no Bangumi id: not sent");
        for r in &reqs {
            assert_eq!(r.url, "https://dev.example.test/api/danmaku/match", "only this site's proxy");
        }
    }

    /// Phase 3d (§7.3.6): a 放映廳 video has no file here to hash — its
    /// query's hash is not an MD5, and no fileHash is sent at all.
    #[test]
    fn d4_a_theater_query_sends_no_file_hash() {
        let ok = json!({"isMatched": false, "matches": []});
        let http = Arc::new(Recorder::new(move |_| json_response(200, ok.clone())));
        let p = proxy(http.clone(), Some(TOKEN));
        p.match_file(&MatchQuery { file_hash: "theater-0123456789abcdef0123456789abcdef".into(), bangumi_episode: Some((400602, 5)), ..q() }).unwrap();
        let body = http.requests()[0].body.clone().unwrap();
        let mut keys: Vec<String> = body.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["bangumiId", "episode", "fileName", "fileSize"]);
    }
}
