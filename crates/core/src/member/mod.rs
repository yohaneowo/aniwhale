//! Member mode (phase 3c, owner 2026-11-29): a member is someone signed in
//! to yohaneowo.com with Trakt linked there. The website's settings page
//! issues a device token (`ydt_…`); pasted in the app it is the one
//! credential of member mode, kept in Windows Credential Manager under the
//! site's entry ([`crate::danmaku::site::token_key`]) — the same token the
//! danmaku proxy takes. Member mode adds to the normal mode and never takes
//! anything from it: without a token every page but 會員 works as before.
//!
//! What the app calls is admin's read-only desktop API (the website repo's
//! `docs/desktop-app-backend.md` §2.1, `module_bot/desktop/controller.py`):
//!
//! | call | path |
//! |---|---|
//! | 追番日曆 | `GET /api/v1/bot/desktop/calendar?start=&days=&lang=` |
//! | 推薦頁資料 | `GET /api/v1/bot/desktop/picks?kind=anime` |
//! | 抽一張 | `POST /api/v1/bot/desktop/picks/anime` (the website's daily quota and owo reward) |
//! | 抽卡進度 | `GET /api/v1/bot/desktop/picks/anime/progress` |
//! | 觀影統計 | `GET /api/v1/bot/desktop/statistics` ([`statistics`]) |
//! | 觀看通知 | `POST /api/v1/bot/desktop/watches` ([`watch`]) |
//!
//! None of these writes Trakt: the app writes Trakt itself through its gate,
//! and tells the server afterwards ([`watch`]), which the server keeps for
//! display and statistics only — never for owo.
//!
//! The rules of [`crate::danmaku::site`] hold here too: a token is sent only
//! to the admin that belongs to the site it was pasted for
//! ([`pairing_for`]), over https (plain http only to this machine, with a
//! test token); whatever the server or the network says when something goes
//! wrong is turned into one of the app's own fixed codes ([`MemberError`])
//! and nothing of it is kept or shown; every request has the transport's
//! timeouts (15 s to connect, 60 s in all).
//!
//! Fix 1 (review 1, H1): the website and its dev site have **fixed** pairs
//! of full origins (scheme, host and port) → admin; nothing saved can move
//! them. A site the app does not know takes a custom admin, kept **per site
//! origin** ([`admin_setting_key`]); its token is sent only once it was
//! **bound** to that very admin by a login ([`bound_setting_key`]): changing
//! the admin later leaves the token bound to the old one and nothing is sent
//! until the owner logs in again. Right before anything leaves, the
//! request's actual scheme, host and port are compared with the pair's.
//!
//! Fix 1 (H3): `GET /me` ([`MemberClient::me`]) says who the token belongs
//! to (the member, the Trakt account linked on the website, the device);
//! the app shows the member's name and lets the 觀看通知 go out only when
//! the Trakt the app itself writes to is that very account ([`watch`]).
//!
//! Fix 2 (review 2, H1): a [`MemberClient`] is a **snapshot** of one
//! credential: the token is read once, when the client is made, together
//! with the id that token was saved under ([`token_set_key`]) and the
//! binding ([`Binding`]) — and every request of the client carries that very
//! token, never one read later from the shared store. The binding of a
//! custom admin names the token set it was made for, so a token saved anew
//! (設定 → 彈幕) leaves the old binding void: nothing is sent until a login
//! binds the new token. The app takes the snapshot, and writes a token with
//! its set id and binding, under one lock.
//!
//! Fix 2 (H3): the Trakt account linked on the website is compared by its
//! **stable id** (`trakt.uuid` of `/me`, the `user.ids.uuid` the app reads
//! at its own Trakt login), never by a display name ([`Me::trakt_is`]); an
//! admin whose `/me` has no `uuid` yet gets no notifications. Every
//! 觀看通知 names the member and the Trakt uuid it is for
//! (`expectedMemberId`, `traktUuid`: [`watch::WatchEvent::body_for`]), so
//! admin can refuse one that is not the caller's.

pub mod login;
pub mod statistics;
pub mod theater;
pub mod theater_rows;
pub mod watch;

pub use aniwhale_mpv::proxy as theater_proxy;

use crate::danmaku::site::{self, USER_AGENT};
use crate::http::{Http, Method, Request, Response};
use crate::secrets::SecretStore;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

/// Setting of phase 3c (one admin for whatever site): never read since fix
/// 1 (removed when seen); the custom admin is kept per site origin now.
pub const S_ADMIN_BASE: &str = "member_admin_base_url";
/// Setting: what the owner called this device when pasting the token (display only).
pub const S_DEVICE_LABEL: &str = "member_device_label";

/// Setting: the custom admin of one site (`member_admin_base@<site origin>`),
/// only for a site without a fixed pair.
pub fn admin_setting_key(site_origin: &str) -> String {
    format!("member_admin_base@{site_origin}")
}
/// Setting: what a login bound (`member_admin_bound@<site origin>`, a
/// [`Binding`] as JSON); a custom admin sends nothing until the binding
/// names this admin **and** the token set kept now.
pub fn bound_setting_key(site_origin: &str) -> String {
    format!("member_admin_bound@{site_origin}")
}

/// What a login bound (fix 2, H1): the site's token — by the id it was saved
/// under ([`token_set_key`]) — to an admin origin. A token saved anew has
/// another set id, so the binding no longer fits it: the owner logs in
/// again. Ids only, never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// the admin, normalized (`scheme://host:port`)
    pub admin_origin: String,
    /// the token set the login saved (its random id)
    pub token_set: String,
}

impl Binding {
    /// The setting's value as a binding; a value of fix 1 (a bare admin
    /// origin, no token set) is no binding any more.
    pub fn parse(setting: &str) -> Option<Binding> {
        serde_json::from_str::<Binding>(setting).ok().filter(|b| !b.admin_origin.is_empty() && !b.token_set.is_empty())
    }

    pub fn to_setting(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}
/// Setting: the identity `/me` confirmed for the site's token
/// (`member_identity@<site origin>`, JSON; see the app's `member_cmds`).
pub fn identity_setting_key(site_origin: &str) -> String {
    format!("member_identity@{site_origin}")
}
/// Setting: a random id given to the site's token each time one is saved
/// (`site_token_set@<site origin>`); an identity confirmed for another id
/// is not this token's.
pub fn token_set_key(site_origin: &str) -> String {
    format!("site_token_set@{site_origin}")
}

/// admin's desktop routes, under its API root.
pub const API_PREFIX: &str = "/api/v1/bot/desktop";

/// The fixed pairs: a site's full origin → its admin. Nothing saved moves
/// these (fix 1, H1).
pub const FIXED_PAIRS: &[(&str, &str)] = &[("https://yohaneowo.com:443", "https://admin.yohaneowo.com"), ("https://www.yohaneowo.com:443", "https://admin.yohaneowo.com")];

/// The website's own test site and its admin (both bare https origins),
/// given when the app is built (`ANIWHALE_TEST_SITE`, `ANIWHALE_TEST_ADMIN`):
/// never written here. A build without them knows no test site; a debug
/// build has a stand-in no DNS answers for (`.test`). Unit tests always
/// use that stand-in, regardless of the build profile and environment.
pub fn test_pair() -> Option<(&'static str, &'static str)> {
    if cfg!(test) {
        return test_pair_of(None, None, true);
    }
    test_pair_of(option_env!("ANIWHALE_TEST_SITE"), option_env!("ANIWHALE_TEST_ADMIN"), cfg!(debug_assertions))
}

fn test_pair_of(site: Option<&'static str>, admin: Option<&'static str>, debug: bool) -> Option<(&'static str, &'static str)> {
    match (site, admin) {
        (Some(site), Some(admin)) if site::is_bare_origin(site) && site::is_bare_origin(admin) => Some((site, admin)),
        _ if debug => Some(("https://dev.example.test", "https://admin-dev.example.test")),
        _ => None,
    }
}

/// Is this site (its full origin) the test site of this build?
pub fn is_test_site(site_origin: &str) -> bool {
    test_pair().and_then(|(s, _)| site::origin(s)).is_some_and(|s| s == site_origin)
}

/// The admin a site's token is fixed to, if it is one of ours.
fn fixed_admin(site_origin: &str) -> Option<&'static str> {
    let ours = FIXED_PAIRS.iter().find(|(s, _)| *s == site_origin).map(|(_, admin)| *admin);
    ours.or_else(|| test_pair().filter(|_| is_test_site(site_origin)).map(|(_, admin)| admin))
}

/// Which admin a site's token may be sent to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    /// the site, normalized (`scheme://host:port`)
    pub site_origin: String,
    /// the admin, as a URL base (no path)
    pub admin_base: String,
    /// the admin, normalized (`scheme://host:port`): what every request is compared with
    pub admin_origin: String,
    /// one of [`FIXED_PAIRS`], this build's test site, or a local test server being its own admin:
    /// no setting changes it, no binding is needed
    pub fixed: bool,
}

/// The admin that belongs to a site. A fixed pair first (`custom` is
/// ignored for it); a local test server is its own admin unless a custom
/// one (another local test server) is given; any other site takes only
/// its custom admin, which must be a bare https origin. `None`: not known.
pub fn pairing_for(site_base: &str, custom: Option<&str>) -> Option<Pairing> {
    let site_origin = site::origin(site_base)?;
    if let Some(admin) = fixed_admin(&site_origin) {
        return Some(Pairing { site_origin, admin_base: admin.to_string(), admin_origin: site::origin(admin)?, fixed: true });
    }
    let local = site::is_local_test(site_base);
    let custom = custom.map(str::trim).filter(|s| !s.is_empty() && site::is_bare_origin(s)).filter(|s| site::is_local_test(s) == local);
    match custom {
        Some(c) => Some(Pairing { site_origin, admin_base: c.trim_end_matches('/').to_string(), admin_origin: site::origin(c)?, fixed: false }),
        None if local => Some(Pairing { site_origin: site_origin.clone(), admin_base: site_base.trim().trim_end_matches('/').to_string(), admin_origin: site_origin, fixed: true }),
        None => None,
    }
}

/// [`pairing_for`]'s admin base.
pub fn admin_base_for(site_base: &str, custom: Option<&str>) -> Option<String> {
    pairing_for(site_base, custom).map(|p| p.admin_base)
}

/// Why member mode could not be used right now (no token, or no admin for
/// this site): not an error of the server, nothing was sent.
#[derive(Debug)]
pub struct NotMember(pub String);

impl std::fmt::Display for NotMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for NotMember {}

pub fn is_not_member(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<NotMember>().is_some())
}

/// What a request failed with, as one of the app's own fixed codes: nothing
/// the server or the network wrote is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberError {
    /// 401: the token is missing, unknown, revoked or malformed
    Unauthorized,
    /// 403 traktRequired: the account's Trakt is not usable on the website
    TraktRequired,
    /// 404 noProfile: the account has no movie profile
    NoProfile,
    /// 429 dailyLimit: today's picks are used up
    DailyLimit,
    /// 404 nothingToPick
    NothingToPick,
    /// 409 pickInProgress: a draw is running (Discord, the website or here)
    PickInProgress,
    /// 503 pickTimeout
    PickTimeout,
    /// 429 tooManyRequests (per token per minute)
    RateLimited,
    /// 429 watchLimit: today's 500 notifications are used up
    WatchLimit,
    /// 503 desktopBusy: try again shortly
    Busy,
    /// 502 traktTokenRejected: Trakt refused the website's token
    TraktRejected,
    /// 502/504 and the like
    Upstream,
    /// 503: admin or its database is down
    Unavailable,
    /// a 3xx: something in front of admin (Cloudflare Access) asks for a browser login
    Blocked,
    /// 400/422: admin refused the request's shape
    BadRequest,
    /// 404/405/410 without a known name: this admin has no desktop API (not live there yet)
    NotFound,
    /// any other status
    Http,
    Network,
    BadAnswer,
}

impl MemberError {
    pub fn code(self) -> &'static str {
        match self {
            MemberError::Unauthorized => "member-unauthorized",
            MemberError::TraktRequired => "member-trakt-required",
            MemberError::NoProfile => "member-no-profile",
            MemberError::DailyLimit => "member-daily-limit",
            MemberError::NothingToPick => "member-nothing-to-pick",
            MemberError::PickInProgress => "member-pick-in-progress",
            MemberError::PickTimeout => "member-pick-timeout",
            MemberError::RateLimited => "member-rate-limited",
            MemberError::WatchLimit => "member-watch-limit",
            MemberError::Busy => "member-busy",
            MemberError::TraktRejected => "member-trakt-rejected",
            MemberError::Upstream => "member-upstream",
            MemberError::Unavailable => "member-unavailable",
            MemberError::Blocked => "member-blocked",
            MemberError::BadRequest => "member-bad-request",
            MemberError::NotFound => "member-not-found",
            MemberError::Http => "member-http",
            MemberError::Network => "member-network",
            MemberError::BadAnswer => "member-bad-answer",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            MemberError::Unauthorized => "網站不接受這個裝置 token（被撤銷或貼錯了）：到 會員 頁重新登入",
            MemberError::TraktRequired => "網站帳號的 Trakt 還沒連好（或要重新授權）：先到網站設定頁處理",
            MemberError::NoProfile => "這個網站帳號還沒有觀影檔案：先在網站用過 MovieHub 再試",
            MemberError::DailyLimit => "今天的推薦額度用完了（網站、Discord 和 app 共用），明天台北時間 0 點之後再抽",
            MemberError::NothingToPick => "沒有符合條件的推薦，換個條件再抽",
            MemberError::PickInProgress => "同一個帳號正在抽（網站、Discord 或這裡），等它抽完再抽",
            MemberError::PickTimeout => "這次抽太久了，伺服器放棄了，稍後再抽一次",
            MemberError::RateLimited => "這一分鐘的請求太多，稍後再試",
            MemberError::WatchLimit => "今天的觀看通知已達上限，明天再送",
            MemberError::Busy => "伺服器正忙，幾秒後再試",
            MemberError::TraktRejected => "Trakt 不接受網站帳號的 token：到網站重新連 Trakt",
            MemberError::Upstream => "伺服器上游回了錯誤，稍後再試",
            MemberError::Unavailable => "伺服器暫時不能用，稍後再試",
            MemberError::Blocked => "伺服器前面的登入牆（Cloudflare Access）擋住了 app 的請求：這個網址還沒對 app 開放",
            MemberError::BadRequest => "伺服器說這個請求不對（app 版本可能太舊）",
            MemberError::NotFound => "這個網址沒有桌面 app 的接口（可能還沒上線）：確認 會員 → 進階 的 admin 網址",
            MemberError::Http => "伺服器回了錯誤",
            MemberError::Network => "連不上伺服器（網路或伺服器沒有回應）",
            MemberError::BadAnswer => "伺服器回了看不懂的內容",
        }
    }

    /// Asking again later may work: the server, the network or a limit said
    /// so, not the request itself.
    pub fn is_temporary(self) -> bool {
        !matches!(self, MemberError::BadRequest | MemberError::NothingToPick | MemberError::NoProfile | MemberError::TraktRequired)
    }
}

impl std::fmt::Display for MemberError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.message(), self.code())
    }
}
impl std::error::Error for MemberError {}

pub fn error_of(e: &anyhow::Error) -> Option<MemberError> {
    e.chain().find_map(|c| c.downcast_ref::<MemberError>()).copied()
}

/// admin's refusal as the app's own code: only the status and, of the
/// body, whether `msg` is exactly one of the names the API documents.
fn refusal(resp: &Response) -> MemberError {
    let msg = resp.json().ok().and_then(|v| v["msg"].as_str().map(String::from)).unwrap_or_default();
    let named = |want: &str| msg == want;
    match resp.status {
        301 | 302 | 303 | 307 | 308 => MemberError::Blocked,
        401 => MemberError::Unauthorized,
        403 if named("traktRequired") => MemberError::TraktRequired,
        403 => MemberError::Unauthorized,
        404 if named("noProfile") => MemberError::NoProfile,
        404 if named("nothingToPick") => MemberError::NothingToPick,
        404 | 405 | 410 => MemberError::NotFound,
        409 if named("pickInProgress") => MemberError::PickInProgress,
        429 if named("dailyLimit") => MemberError::DailyLimit,
        429 if named("watchLimit") => MemberError::WatchLimit,
        429 => MemberError::RateLimited,
        400 | 409 | 413 | 422 => MemberError::BadRequest,
        502 if named("traktTokenRejected") => MemberError::TraktRejected,
        502 | 504 => MemberError::Upstream,
        503 if named("desktopBusy") => MemberError::Busy,
        503 if named("pickTimeout") => MemberError::PickTimeout,
        503 => MemberError::Unavailable,
        _ => MemberError::Http,
    }
}

/// The app's view of admin's desktop API for one site — over one snapshot
/// of its credential (fix 2, H1): the token read when the client was made,
/// the id it was saved under, the binding. Nothing is read from the shared
/// store afterwards; a token saved later is another client's.
pub struct MemberClient {
    http: Arc<dyn Http>,
    /// the site the token was pasted for (its Credential Manager entry)
    site_base: String,
    /// the admin the requests go to
    pairing: Pairing,
    /// the token kept for the site when this client was made, if one fits
    /// the site (the website's `ydt_` for https, a `ydtest_` test token for
    /// a local test server)
    token: Option<String>,
    /// the id that token was saved under ([`token_set_key`]), as the app
    /// read it under the same lock
    token_set: Option<String>,
    /// what a login bound (fix 1 H1, fix 2: with its token set); a custom
    /// pair sends nothing unless it names this admin and this token set
    bound: Option<Binding>,
}

/// What the owner must do before a custom admin gets the token.
pub const REBIND: &str = "token 還沒綁到這個 admin（admin 網址換了，或 token 換了）：到 會員 頁重新登入（再貼一次 token）才會送到這個 admin";

impl MemberClient {
    /// For the site `site_base` and its admin (`custom_admin`: the custom
    /// one kept for this site, ignored for a fixed pair), over the token
    /// `secrets` holds for the site **now** (read once, here). `None` when
    /// the site has no known admin. The app takes this snapshot under its
    /// credentials lock, together with [`MemberClient::with_credential`]'s
    /// values.
    pub fn new(http: Arc<dyn Http>, secrets: &dyn SecretStore, site_base: &str, custom_admin: Option<&str>) -> Option<MemberClient> {
        let pairing = pairing_for(site_base, custom_admin)?;
        let site_base = site_base.trim_end_matches('/').to_string();
        let token = secrets.get(&site::token_key(&site_base)).ok().flatten().filter(|t| site::fits(&site_base, t));
        Some(MemberClient { http, site_base, pairing, token, token_set: None, bound: None })
    }

    /// The rest of the snapshot: the id the token kept now was saved under
    /// (the setting of [`token_set_key`]) and what a login bound (the
    /// setting of [`bound_setting_key`]).
    pub fn with_credential(mut self, token_set: Option<&str>, bound: Option<Binding>) -> MemberClient {
        self.token_set = token_set.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        self.bound = bound;
        self
    }

    pub fn admin_base(&self) -> &str {
        &self.pairing.admin_base
    }

    pub fn pairing(&self) -> &Pairing {
        &self.pairing
    }

    /// The id the snapshot's token was saved under (the credential version
    /// every request of this client is made with).
    pub fn token_set(&self) -> Option<&str> {
        self.token_set.as_deref()
    }

    /// The snapshot's token by its first characters (display), never the token.
    pub fn token_hint(&self) -> Option<String> {
        self.token.as_deref().map(site::token_hint)
    }

    /// A token fitting the site is in the snapshot (bound or not).
    pub fn has_site_token(&self) -> bool {
        self.token.is_some()
    }

    /// A custom pair whose token is not bound to this admin — bound to
    /// another one, to none, or bound as another token set (the token was
    /// saved anew since): the owner has to log in again before anything
    /// goes there.
    pub fn needs_rebind(&self) -> bool {
        if self.pairing.fixed {
            return false;
        }
        match (&self.bound, &self.token_set) {
            (Some(b), Some(set)) => !(b.admin_origin == self.pairing.admin_origin && b.token_set == *set),
            _ => true,
        }
    }

    /// The snapshot's token, if one fits this site and is bound to this admin.
    pub fn token(&self) -> Result<String> {
        if site::origin(&self.site_base).is_none() {
            return Err(NotMember("網站網址不對（只接受 https，或本機測試的 http://127.0.0.1）".into()).into());
        }
        let t = match &self.token {
            Some(t) => t.clone(),
            None if site::is_local_test(&self.site_base) => return Err(NotMember("沒有本機測試用的 token（ydtest_ 開頭）".into()).into()),
            None => return Err(NotMember("還沒登入會員：到 會員 頁貼上網站發的裝置 token".into()).into()),
        };
        if self.needs_rebind() {
            return Err(NotMember(REBIND.into()).into());
        }
        Ok(t)
    }

    /// Whether a token for this site is kept and may go to this admin (nothing is sent).
    pub fn has_token(&self) -> bool {
        self.token().is_ok()
    }

    fn headers(&self, json_body: bool) -> Result<Vec<(String, String)>> {
        let mut h = vec![("Authorization".into(), format!("Bearer {}", self.token()?)), ("User-Agent".into(), USER_AGENT.into()), ("Accept".into(), "application/json".into())];
        if json_body {
            h.push(("Content-Type".into(), "application/json".into()));
        }
        Ok(h)
    }

    /// One request to admin; the envelope `{success, data}` opened. The
    /// last checks before anything leaves: the URL's actual scheme, host
    /// and port are the pair's admin (fix 1, H1), and over plain http this
    /// machine only, with a test token or none (as the danmaku proxy does).
    fn send(&self, method: Method, path_and_query: &str, body: Option<Value>) -> Result<Value> {
        let url = format!("{}{API_PREFIX}{path_and_query}", self.pairing.admin_base);
        let req = Request { method, url, headers: self.headers(body.is_some())?, body };
        if site::origin(&req.url).as_deref() != Some(self.pairing.admin_origin.as_str()) {
            return Err(NotMember("請求的網址不是這個網站配對的 admin，沒有送出".into()).into());
        }
        if !self.pairing.admin_origin.starts_with("https://") {
            let bearer = req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Authorization")).map(|(_, v)| v.trim_start_matches("Bearer ").to_string());
            if !site::is_local_test(&req.url) || bearer.is_some_and(|t| !site::valid_test_token(&t)) {
                return Err(NotMember(site::TEST_ONLY.into()).into());
            }
        }
        // the network's own error text (addresses, the library's words) stays here
        let resp = self.http.send(&req).map_err(|_| MemberError::Network)?;
        if !resp.ok() {
            return Err(refusal(&resp).into());
        }
        let v = resp.json().map_err(|_| MemberError::BadAnswer)?;
        if v["success"].as_bool() == Some(false) {
            return Err(MemberError::BadAnswer.into());
        }
        match v.get("data") {
            Some(d) => Ok(d.clone()),
            None => Err(MemberError::BadAnswer.into()),
        }
    }

    /// Who the token belongs to (`GET /me`, fix 1 H3): the member, the Trakt
    /// account linked on the website, the device. A 404 without a name is
    /// [`MemberError::NotFound`]: this admin has no `/me` yet.
    pub fn me(&self) -> Result<Me> {
        let d = self.send(Method::Get, "/me", None)?;
        parse_me(&d)
    }

    /// 追番日曆: `days` 1..=31 from `start` (a date, `YYYY-MM-DD`), `lang` zh or en.
    pub fn calendar(&self, start: &str, days: u32, lang: &str) -> Result<CalendarWindow> {
        anyhow::ensure!(valid_date(start), "日期要是 YYYY-MM-DD");
        let days = days.clamp(1, 31);
        let lang = if lang == "en" { "en" } else { "zh" };
        let d = self.send(Method::Get, &format!("/calendar?start={start}&days={days}&lang={lang}"), None)?;
        Ok(parse_calendar(&d))
    }

    /// 觀影統計: what the website added up of the member's anime (read only).
    pub fn statistics(&self) -> Result<statistics::Statistics> {
        Ok(statistics::parse(&self.send(Method::Get, "/statistics", None)?)?)
    }

    /// The anime 推薦 page's data (read only).
    pub fn picks(&self) -> Result<PicksView> {
        let d = self.send(Method::Get, "/picks?kind=anime", None)?;
        Ok(parse_picks(&d))
    }

    /// 抽一張: spends one of the day's shared picks, may grant the day's owo
    /// reward (the website's rules; the app only shows what it got).
    pub fn draw(&self, f: &DrawFilters) -> Result<PickCard> {
        let d = self.send(Method::Post, "/picks/anime", Some(f.body()))?;
        parse_card(&d)
    }

    /// Which stage a running draw is at (`stage` None when none runs).
    pub fn progress(&self) -> Result<PickProgress> {
        let d = self.send(Method::Get, "/picks/anime/progress", None)?;
        Ok(PickProgress { stage: short(&d["stage"], 32), at: short(&d["at"], 40) })
    }

    /// 觀看通知 (display and statistics only, never owo): the event as
    /// `owner`'s — the body names the member and the Trakt uuid it is for
    /// (fix 2, H3), which admin checks against the token's.
    pub fn notify_watch(&self, w: &watch::WatchEvent, owner: &watch::Owner) -> Result<watch::WatchAnswer> {
        let d = self.send(Method::Post, "/watches", Some(w.body_for(owner)))?;
        let answer = watch::WatchAnswer { recorded: d["recorded"].as_bool().unwrap_or(false), duplicate: d["duplicate"].as_bool().unwrap_or(false) };
        if !answer.recorded && !answer.duplicate {
            return Err(MemberError::BadAnswer.into());
        }
        Ok(answer)
    }
}

/// `GET /me`: `{memberId, displayName, trakt: {username, slug, uuid} | null, device: {id, name}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Me {
    pub member_id: String,
    pub display_name: String,
    /// the Trakt account linked on the website, if any
    pub trakt: Option<MeTrakt>,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
}

/// The Trakt account linked on the website. `username` and `slug` are for
/// display only (Trakt lets the account change them, fix 2 H3); `uuid` is
/// Trakt's fixed id of the account (`user.ids.uuid`), empty when admin did
/// not send one (an admin before fix 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeTrakt {
    pub username: String,
    pub slug: String,
    #[serde(default)]
    pub uuid: String,
}

impl Me {
    /// Whether the Trakt the app writes to (its id as
    /// [`crate::trakt::Trakt::whoami`] gives it: `user.ids.uuid`) is the one
    /// linked on the website — by the stable uuid alone (fix 2, H3): a name
    /// can be set to anyone's, a uuid cannot. Without a uuid from admin,
    /// never.
    pub fn trakt_is(&self, local_id: &str) -> bool {
        let Some(t) = &self.trakt else { return false };
        let uuid = t.uuid.trim();
        !uuid.is_empty() && !local_id.trim().is_empty() && local_id.trim() == uuid
    }

    /// admin sent the stable id of the Trakt linked on the website.
    pub fn trakt_has_uuid(&self) -> bool {
        self.trakt.as_ref().is_some_and(|t| !t.uuid.trim().is_empty())
    }
}

/// `memberId` and `displayName` are required; without them the answer is not an identity.
pub fn parse_me(d: &Value) -> Result<Me> {
    let member_id = short(&d["memberId"], 64).ok_or(MemberError::BadAnswer)?;
    let display_name = short(&d["displayName"], 100).unwrap_or_else(|| "會員".into());
    let trakt = d["trakt"].as_object().and_then(|_| {
        let t = &d["trakt"];
        let username = short(&t["username"], 100).unwrap_or_default();
        let slug = short(&t["slug"], 100).unwrap_or_default();
        let uuid = short(&t["uuid"], 64).unwrap_or_default();
        if username.is_empty() && slug.is_empty() && uuid.is_empty() {
            None
        } else {
            Some(MeTrakt { username, slug, uuid })
        }
    });
    Ok(Me { member_id, display_name, trakt, device_id: short(&d["device"]["id"], 64), device_name: short(&d["device"]["name"], 100) })
}

fn valid_date(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// A string field, cut to `max` characters (the web view shows it).
fn short(v: &Value, max: usize) -> Option<String> {
    v.as_str().map(|s| s.chars().take(max).collect::<String>()).filter(|s| !s.is_empty())
}

/// A URL field the web view may use: https only.
fn https_url(v: &Value) -> Option<String> {
    short(v, 512).filter(|u| u.starts_with("https://"))
}

fn u32_of(v: &Value) -> Option<u32> {
    v.as_u64().filter(|n| *n <= u32::MAX as u64).map(|n| n as u32)
}

fn strings(v: &Value, max_items: usize, max_len: usize) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| short(x, max_len)).take(max_items).collect()
}

// ------------------------------------------------------------ 追番日曆

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalendarItem {
    /// RFC 3339, UTC
    pub airs_at: String,
    pub is_anime: bool,
    /// "anilist" or "trakt"
    pub source: String,
    pub show_title: String,
    pub show_original_title: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub episode_title: Option<String>,
    pub tmdb_id: Option<u64>,
    pub anilist_id: Option<u64>,
    pub poster: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalendarWindow {
    pub items: Vec<CalendarItem>,
    pub updated_at: Option<String>,
}

/// `{items: [{airsAt, isAnime, source, showTitle, …}], updatedAt}`.
pub fn parse_calendar(d: &Value) -> CalendarWindow {
    let items = d["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|it| {
            Some(CalendarItem {
                airs_at: short(&it["airsAt"], 40)?,
                is_anime: it["isAnime"].as_bool().unwrap_or(false),
                source: short(&it["source"], 16).unwrap_or_default(),
                show_title: short(&it["showTitle"], 300).unwrap_or_default(),
                show_original_title: short(&it["showOriginalTitle"], 300),
                season: u32_of(&it["season"]),
                episode: u32_of(&it["episode"]),
                episode_title: short(&it["episodeTitle"], 300),
                tmdb_id: it["tmdbId"].as_u64(),
                anilist_id: it["anilistId"].as_u64(),
                poster: https_url(&it["poster"]),
                url: https_url(&it["url"]),
            })
        })
        .take(2000)
        .collect();
    CalendarWindow { items, updated_at: short(&d["updatedAt"], 40) }
}

// ------------------------------------------------------------ 推薦

/// One pick as the 推薦 page lists it (today's and the last 30 days).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickItem {
    pub pick_id: String,
    pub day: Option<String>,
    pub shown_at: Option<String>,
    pub mode: Option<String>,
    pub reason: Option<String>,
    /// None (undecided), skip, watchlist, watched, watched_existing, rated
    pub action: Option<String>,
    pub rating: Option<u32>,
    pub uses_bonus: bool,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u32>,
    pub poster: Option<String>,
    pub people: Vec<String>,
    pub genres: Vec<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PicksView {
    /// Taipei's date
    pub today: Option<String>,
    pub quota: u32,
    pub remaining_today: u32,
    /// bonus picks left (used once the day's quota is spent)
    pub bonus: u32,
    pub discord_linked: bool,
    pub today_picks: Vec<PickItem>,
    pub recent: Vec<PickItem>,
}

fn parse_pick_item(p: &Value) -> Option<PickItem> {
    Some(PickItem {
        pick_id: short(&p["pickId"], 36)?,
        day: short(&p["day"], 10),
        shown_at: short(&p["shownAt"], 40),
        mode: short(&p["mode"], 16),
        reason: short(&p["reason"], 500),
        action: short(&p["action"], 20),
        rating: u32_of(&p["rating"]),
        uses_bonus: p["usesBonus"].as_bool().unwrap_or(false),
        title: short(&p["title"], 300).unwrap_or_default(),
        original_title: short(&p["originalTitle"], 300),
        year: u32_of(&p["year"]),
        poster: https_url(&p["poster"]),
        people: strings(&p["people"], 3, 100),
        genres: strings(&p["genres"], 5, 40),
        url: https_url(&p["url"]),
    })
}

/// `{kind, today, quota, remainingToday, bonus, discordLinked, todayPicks, recent}`.
pub fn parse_picks(d: &Value) -> PicksView {
    let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(parse_pick_item).take(100).collect();
    PicksView {
        today: short(&d["today"], 10),
        quota: u32_of(&d["quota"]).unwrap_or(0),
        remaining_today: u32_of(&d["remainingToday"]).unwrap_or(0),
        bonus: u32_of(&d["bonus"]).unwrap_or(0),
        discord_linked: d["discordLinked"].as_bool().unwrap_or(false),
        today_picks: list(&d["todayPicks"]),
        recent: list(&d["recent"]),
    }
}

/// What 抽一張 asks for (the website's `AnimePickIn`); `None` = any.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DrawFilters {
    /// one of AniList's genres, English
    pub genre: Option<String>,
    /// 1960, 1970, …
    pub decade: Option<u32>,
    /// TV, MOVIE, ONA
    pub format: Option<String>,
    /// short, cour2, long
    pub length: Option<String>,
    /// only this season's airing anime
    #[serde(default)]
    pub airing: bool,
    /// the pick to skip (換一張)
    pub skip: Option<String>,
}

impl DrawFilters {
    /// The request body: only the fields given (admin refuses unknown ones;
    /// the values are checked there too, so nothing is guessed here).
    pub fn body(&self) -> Value {
        let mut b = serde_json::Map::new();
        if let Some(g) = self.genre.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            b.insert("genre".into(), json!(g.chars().take(32).collect::<String>()));
        }
        if let Some(d) = self.decade {
            b.insert("decade".into(), json!(d));
        }
        if let Some(f) = self.format.as_deref().filter(|f| ["TV", "MOVIE", "ONA"].contains(f)) {
            b.insert("format".into(), json!(f));
        }
        if let Some(l) = self.length.as_deref().filter(|l| ["short", "cour2", "long"].contains(l)) {
            b.insert("length".into(), json!(l));
        }
        if self.airing {
            b.insert("airing".into(), json!(true));
        }
        if let Some(s) = self.skip.as_deref().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 36) {
            b.insert("skip".into(), json!(s));
        }
        Value::Object(b)
    }
}

/// The card 抽一張 answers with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickCard {
    pub pick_id: String,
    pub anilist_id: Option<u64>,
    pub title: String,
    pub title_native: Option<String>,
    pub title_english: Option<String>,
    pub cover: Option<String>,
    pub year: Option<u32>,
    pub format: Option<String>,
    pub episodes: Option<u32>,
    pub season: Option<String>,
    /// AniList's score out of 10
    pub score: Option<f64>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub description: Option<String>,
    pub links: Vec<(String, String)>,
    pub mode: Option<String>,
    pub mode_label: Option<String>,
    pub reason: Option<String>,
    pub ai: bool,
    pub used_bonus: bool,
    pub remaining_today: u32,
    pub bonus_left: u32,
    /// whole owo this pick granted (0: already granted today, or none)
    pub owo_reward: i64,
}

/// The draw's answer: the card with `pickId`, `mode`, `reason`,
/// `remainingToday`, `bonusLeft`, `owoReward`.
pub fn parse_card(d: &Value) -> Result<PickCard> {
    let Some(pick_id) = short(&d["pickId"], 36) else { return Err(MemberError::BadAnswer.into()) };
    let studios = d["studios"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| match s {
            Value::String(_) => short(s, 100),
            _ => short(&s["name"], 100),
        })
        .take(4)
        .collect();
    let links = d["links"].as_object().into_iter().flatten().filter_map(|(k, v)| https_url(v).map(|u| (k.chars().take(16).collect(), u))).take(6).collect();
    Ok(PickCard {
        pick_id,
        anilist_id: d["anilistId"].as_u64(),
        title: short(&d["title"], 300).unwrap_or_default(),
        title_native: short(&d["titleNative"], 300),
        title_english: short(&d["titleEnglish"], 300),
        cover: https_url(&d["cover"]),
        year: u32_of(&d["year"]),
        format: short(&d["format"], 16),
        episodes: u32_of(&d["episodes"]),
        season: short(&d["season"], 16),
        score: d["score"].as_f64().filter(|s| s.is_finite()),
        genres: strings(&d["genres"], 8, 40),
        studios,
        description: short(&d["description"], 2000),
        links,
        mode: short(&d["mode"], 16),
        mode_label: short(&d["modeLabel"], 16),
        reason: short(&d["reason"], 500),
        ai: d["ai"].as_bool().unwrap_or(false),
        used_bonus: d["usedBonus"].as_bool().unwrap_or(false),
        remaining_today: u32_of(&d["remainingToday"]).unwrap_or(0),
        bonus_left: u32_of(&d["bonusLeft"]).unwrap_or(0),
        owo_reward: d["owoReward"].as_i64().unwrap_or(0),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickProgress {
    pub stage: Option<String>,
    pub at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Recorder};
    use crate::secrets::MemoryStore;

    const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
    /// another member's token
    const TOKEN_B: &str = "ydt_BBBB456789abcdefghijklmnopqrstuvwxyzABCDEFG";
    const TEST: &str = "ydtest_0123456789abcdefghijk";
    const DEV: &str = "https://dev.example.test";

    fn client(http: Arc<Recorder>, token: Option<&str>) -> MemberClient {
        let s = Arc::new(MemoryStore::default());
        if let Some(t) = token {
            site::store_token(s.as_ref(), DEV, t).unwrap();
        }
        MemberClient::new(http, s.as_ref(), DEV, None).unwrap()
    }

    /// A binding as a login writes it: this admin, this token set.
    fn bound(admin_origin: &str, set: &str) -> Option<Binding> {
        Some(Binding { admin_origin: admin_origin.into(), token_set: set.into() })
    }

    fn envelope(data: Value) -> Response {
        json_response(200, json!({"code": 200, "msg": "ok", "success": true, "data": data}))
    }

    fn refused(status: u16, msg: &str) -> Response {
        json_response(status, json!({"code": status, "msg": msg, "success": false, "data": null}))
    }

    #[test]
    fn a_released_build_knows_no_test_site() {
        assert_eq!(test_pair_of(None, None, false), None);
        assert_eq!(test_pair_of(Some("https://a.example"), None, false), None);
        assert_eq!(test_pair_of(Some("http://a.example"), Some("https://b.example"), false), None);
        assert_eq!(test_pair_of(Some("https://a.example"), Some("https://b.example"), false), Some(("https://a.example", "https://b.example")));
        assert_eq!(test_pair_of(Some("https://a.example"), Some("https://b.example"), true), Some(("https://a.example", "https://b.example")));
        assert_eq!(test_pair(), Some((DEV, "https://admin-dev.example.test")));
    }

    #[test]
    fn the_admin_of_a_site() {
        assert_eq!(admin_base_for("https://yohaneowo.com", None).as_deref(), Some("https://admin.yohaneowo.com"));
        assert_eq!(admin_base_for("https://YoHaneOwo.com/", None).as_deref(), Some("https://admin.yohaneowo.com"));
        assert_eq!(admin_base_for("https://dev.example.test", None).as_deref(), Some("https://admin-dev.example.test"));
        assert_eq!(admin_base_for("http://127.0.0.1:3000", None).as_deref(), Some("http://127.0.0.1:3000"), "a local test server is its own admin");
        assert_eq!(admin_base_for("https://other.example", None), None, "not known: nothing is guessed");
        assert_eq!(admin_base_for("https://other.example", Some("https://admin.other.example/")).as_deref(), Some("https://admin.other.example"), "進階 names it");
        assert_eq!(
            admin_base_for("https://yohaneowo.com", Some("http://evil.example")).as_deref(),
            Some("https://admin.yohaneowo.com"),
            "a saved base the app may not talk to is ignored"
        );
        assert_eq!(admin_base_for("http://evil.example", None), None);
        assert!(MemberClient::new(Arc::new(Recorder::new(|_| json_response(200, json!({})))), &MemoryStore::default(), "https://other.example", None).is_none());
        // fix 1, H1: the pairs of the website and its dev site are fixed, whatever is saved
        assert_eq!(
            admin_base_for("https://yohaneowo.com", Some("https://evil.example")).as_deref(),
            Some("https://admin.yohaneowo.com"),
            "a custom admin never moves a fixed pair"
        );
        assert_eq!(
            admin_base_for("https://dev.example.test", Some("https://admin.yohaneowo.com")).as_deref(),
            Some("https://admin-dev.example.test"),
            "not even to the other known admin"
        );
        assert_eq!(admin_base_for("https://yohaneowo.com:8443", None), None, "another port is another site, not known");
        let p = pairing_for("https://dev.example.test/", None).unwrap();
        assert_eq!(
            p,
            Pairing {
                site_origin: "https://dev.example.test:443".into(),
                admin_base: "https://admin-dev.example.test".into(),
                admin_origin: "https://admin-dev.example.test:443".into(),
                fixed: true
            }
        );
        assert!(pairing_for("http://127.0.0.1:3000", None).unwrap().fixed, "a local test server as its own admin needs no binding");
        let custom = pairing_for("https://other.example", Some("https://admin.other.example:8443/")).unwrap();
        assert_eq!((custom.admin_base.as_str(), custom.admin_origin.as_str(), custom.fixed), ("https://admin.other.example:8443", "https://admin.other.example:8443", false));
        assert!(!pairing_for("http://127.0.0.1:3000", Some("http://127.0.0.1:4000")).unwrap().fixed, "another local test server: custom, to be bound");
        // only a bare origin is an admin base: a path, a query or a fragment is not one
        for bad in [
            "https://admin.other.example/api/v1",
            "https://admin.other.example/?x=1",
            "https://admin.other.example/#f",
            "https://u:p@admin.other.example",
            "http://admin.other.example",
            "ftp://admin.other.example",
        ] {
            assert_eq!(admin_base_for("https://other.example", Some(bad)), None, "{bad}");
        }
        assert_eq!(
            admin_base_for("http://127.0.0.1:3000", Some("https://admin.other.example")).as_deref(),
            Some("http://127.0.0.1:3000"),
            "a local test site takes only a local test admin: an https one is ignored, it stays its own"
        );
    }

    #[test]
    fn bound_custom_admin_accepts_uppercase_https() {
        let http = Arc::new(Recorder::new(|_| envelope(json!({}))));
        let secrets = MemoryStore::default();
        let site = "https://other.example";
        site::store_token(&secrets, site, TOKEN).unwrap();
        let client = MemberClient::new(http.clone(), &secrets, site, Some("HTTPS://admin.other.example"))
            .unwrap()
            .with_credential(Some("set-1"), bound("https://admin.other.example:443", "set-1"));
        client.progress().unwrap();
        assert_eq!(http.requests().len(), 1);
        assert_eq!(site::origin(&http.requests()[0].url).as_deref(), Some("https://admin.other.example:443"));
    }

    #[test]
    fn fix1_h1_a_custom_admin_gets_the_token_only_once_bound_to_it() {
        let http = Arc::new(Recorder::new(|_| envelope(json!({"stage": null, "at": null}))));
        let secrets = Arc::new(MemoryStore::default());
        let site = "https://other.example";
        site::store_token(secrets.as_ref(), site, TOKEN).unwrap();
        let admin_a = Some("https://admin-a.example");
        // saved but not bound: nothing goes
        let c = MemberClient::new(http.clone(), secrets.as_ref(), site, admin_a).unwrap().with_credential(Some("set-1"), None);
        assert!(c.needs_rebind() && !c.has_token());
        let e = c.progress().unwrap_err();
        assert!(is_not_member(&e) && format!("{e:#}").contains("重新登入"), "{e:#}");
        assert!(http.requests().is_empty());
        // bound to another admin: nothing goes
        let c = MemberClient::new(http.clone(), secrets.as_ref(), site, admin_a).unwrap().with_credential(Some("set-1"), bound("https://admin-b.example:443", "set-1"));
        assert!(c.needs_rebind() && c.progress().is_err() && http.requests().is_empty());
        // fix 2: bound to this admin, but as another token set (the token was saved anew since): nothing goes
        let c = MemberClient::new(http.clone(), secrets.as_ref(), site, admin_a).unwrap().with_credential(Some("set-2"), bound("https://admin-a.example:443", "set-1"));
        assert!(c.needs_rebind() && c.progress().is_err() && http.requests().is_empty(), "another token set: the binding is void");
        let c = MemberClient::new(http.clone(), secrets.as_ref(), site, admin_a).unwrap().with_credential(None, bound("https://admin-a.example:443", "set-1"));
        assert!(c.needs_rebind() && c.progress().is_err() && http.requests().is_empty(), "no token set known: not bound");
        // bound to this one, as this token set (as a login does): sent there, and only there
        let c = MemberClient::new(http.clone(), secrets.as_ref(), site, admin_a).unwrap().with_credential(Some("set-1"), bound("https://admin-a.example:443", "set-1"));
        assert!(!c.needs_rebind() && c.has_token());
        c.progress().unwrap();
        assert_eq!(http.requests().len(), 1);
        assert_eq!(http.requests()[0].url, "https://admin-a.example/api/v1/bot/desktop/picks/anime/progress");
        // the admin changed in 進階 (same binding): nothing goes until a new login binds it
        let moved = MemberClient::new(http.clone(), secrets.as_ref(), site, Some("https://admin-b.example"))
            .unwrap()
            .with_credential(Some("set-1"), bound("https://admin-a.example:443", "set-1"));
        assert!(moved.needs_rebind());
        assert!(is_not_member(&moved.progress().unwrap_err()));
        let same_host_other_port = MemberClient::new(http.clone(), secrets.as_ref(), site, Some("https://admin-a.example:8443"))
            .unwrap()
            .with_credential(Some("set-1"), bound("https://admin-a.example:443", "set-1"));
        assert!(same_host_other_port.needs_rebind(), "the port is part of the pair");
        assert!(is_not_member(&same_host_other_port.progress().unwrap_err()));
        assert_eq!(http.requests().len(), 1, "nothing more left");
        // a fixed pair ignores every custom admin and needs no binding
        let fixed = MemberClient::new(http.clone(), secrets.as_ref(), site, None);
        assert!(fixed.is_none(), "an unknown site without a custom admin has none");
        site::store_token(secrets.as_ref(), DEV, TOKEN).unwrap();
        let dev = MemberClient::new(http.clone(), secrets.as_ref(), DEV, Some("https://evil.example")).unwrap();
        assert!(!dev.needs_rebind());
        dev.progress().unwrap();
        assert_eq!(http.requests().last().unwrap().url, "https://admin-dev.example.test/api/v1/bot/desktop/picks/anime/progress");
        // the last check: a pair whose admin base does not resolve to its admin origin sends nothing
        let tampered = MemberClient {
            http: http.clone(),
            site_base: DEV.into(),
            pairing: Pairing {
                site_origin: "https://dev.example.test:443".into(),
                admin_base: "https://evil.example".into(),
                admin_origin: "https://admin-dev.example.test:443".into(),
                fixed: true,
            },
            token: Some(TOKEN.into()),
            token_set: None,
            bound: None,
        };
        let n = http.requests().len();
        assert!(is_not_member(&tampered.progress().unwrap_err()));
        assert_eq!(http.requests().len(), n);
        // the setting's forms: fix 2's JSON is a binding, fix 1's bare origin is not one any more
        let b = Binding { admin_origin: "https://admin-a.example:443".into(), token_set: "set-1".into() };
        assert_eq!(Binding::parse(&b.to_setting()), Some(b));
        assert_eq!(Binding::parse("https://admin-a.example:443"), None);
        assert_eq!(Binding::parse(r#"{"admin_origin": "https://admin-a.example:443", "token_set": ""}"#), None);
    }

    #[test]
    fn fix2_h1_a_client_sends_the_token_it_was_made_with_never_one_saved_later() {
        use std::sync::{mpsc, Mutex};
        let within = std::time::Duration::from_secs(10);
        let site = "https://other.example";
        let secrets = Arc::new(MemoryStore::default());
        site::store_token(secrets.as_ref(), site, TOKEN).unwrap();
        // Hold the old client's first request across the credential swap, then check its next request.
        let (left_tx, left) = mpsc::channel();
        let (swapped_tx, swapped) = mpsc::channel();
        let first = Mutex::new(Some(swapped));
        let http = Arc::new(Recorder::new(move |_| {
            let wait = first.lock().unwrap().take();
            if let Some(swapped) = wait {
                left_tx.send(()).unwrap();
                swapped.recv_timeout(within).expect("the credential swap should have finished");
            }
            envelope(json!({"stage": null, "at": null}))
        }));
        // the old client: A's token, bound to admin-a as set-1 (what a login wrote)
        let old = MemberClient::new(http.clone(), secrets.as_ref(), site, Some("https://admin-a.example"))
            .unwrap()
            .with_credential(Some("set-1"), bound("https://admin-a.example:443", "set-1"));
        assert!(!old.needs_rebind());
        let worker = std::thread::spawn(move || {
            old.progress().unwrap();
            // the second request of the same client, after the swap
            old.progress().unwrap();
            old
        });
        left.recv_timeout(within).expect("the first request should have left");
        // meanwhile: 設定 → 彈幕 saves B's token for the same site; a login binds it (set-2) to admin-b
        site::store_token(secrets.as_ref(), site, TOKEN_B).unwrap();
        let new = MemberClient::new(http.clone(), secrets.as_ref(), site, Some("https://admin-b.example"))
            .unwrap()
            .with_credential(Some("set-2"), bound("https://admin-b.example:443", "set-2"));
        swapped_tx.send(()).unwrap();
        let old = worker.join().unwrap();
        let reqs = http.requests();
        assert_eq!(reqs.len(), 2);
        for r in &reqs {
            assert_eq!(r.url, "https://admin-a.example/api/v1/bot/desktop/picks/anime/progress");
            let bearer = r.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.clone()).unwrap();
            assert_eq!(bearer, format!("Bearer {TOKEN}"), "the old client carries the token it was made with, never B's");
        }
        assert_eq!(old.token().unwrap(), TOKEN, "the snapshot is unchanged by the store");
        assert_eq!(old.token_hint().as_deref(), Some("ydt_0123"));
        // the new client is B's, bound to admin-b; the old binding (set-1) does not fit B's token set
        assert_eq!(new.token().unwrap(), TOKEN_B);
        let stale_binding = MemberClient::new(http.clone(), secrets.as_ref(), site, Some("https://admin-a.example"))
            .unwrap()
            .with_credential(Some("set-2"), bound("https://admin-a.example:443", "set-1"));
        assert!(stale_binding.needs_rebind() && is_not_member(&stale_binding.progress().unwrap_err()), "B's token is not bound to admin-a: a login has to bind it");
        assert_eq!(http.requests().len(), 2, "nothing of B's went to admin-a");
    }

    #[test]
    fn fix1_h3_me_names_the_member_and_the_trakt_linked_on_the_website() {
        let http = Arc::new(Recorder::new(|_| {
            envelope(
                json!({"memberId": "m-1", "displayName": "Yohane", "trakt": {"username": "Owner", "slug": "owner", "uuid": "uuid-owner"}, "device": {"id": "d-1", "name": "我的電腦"}}),
            )
        }));
        let c = client(http.clone(), Some(TOKEN));
        let me = c.me().unwrap();
        assert_eq!(
            me,
            Me {
                member_id: "m-1".into(),
                display_name: "Yohane".into(),
                trakt: Some(MeTrakt { username: "Owner".into(), slug: "owner".into(), uuid: "uuid-owner".into() }),
                device_id: Some("d-1".into()),
                device_name: Some("我的電腦".into())
            }
        );
        assert_eq!(http.requests()[0].url, "https://admin-dev.example.test/api/v1/bot/desktop/me");
        assert_eq!(http.requests()[0].method, Method::Get);
        assert!(me.trakt_is("uuid-owner"), "the same uuid");
        assert!(me.trakt_has_uuid());
        assert!(!me.trakt_is("uuid-x"), "another Trakt account");
        assert!(!me.trakt_is(""));
        assert!(!me.trakt_is("slug:owner"), "a local id without a uuid (Trakt sent none) is never the same: only the uuid counts");
        // fix 2, H3: a display name set to the local account's name proves nothing
        let impostor = parse_me(&json!({"memberId": "m-9", "displayName": "X", "trakt": {"username": "owner", "slug": "owner", "uuid": "uuid-someone"}})).unwrap();
        assert!(!impostor.trakt_is("uuid-owner"), "the same name, another uuid: another account");
        let no_uuid = parse_me(&json!({"memberId": "m-1", "displayName": "Yohane", "trakt": {"username": "owner", "slug": "owner"}})).unwrap();
        assert!(no_uuid.trakt.is_some() && !no_uuid.trakt_has_uuid() && !no_uuid.trakt_is("uuid-owner"), "an admin before fix 2 (no uuid): never the same, whatever the name");
        let uuid_only = parse_me(&json!({"memberId": "m-1", "trakt": {"uuid": "uuid-owner"}})).unwrap();
        assert!(uuid_only.trakt_is("uuid-owner"), "the uuid alone is enough");
        let unlinked = parse_me(&json!({"memberId": "m-2", "displayName": "B", "trakt": null})).unwrap();
        assert!(unlinked.trakt.is_none() && !unlinked.trakt_is("uuid-owner") && !unlinked.trakt_has_uuid(), "no Trakt linked: never the same");
        assert_eq!(error_of(&parse_me(&json!({"displayName": "no id"})).unwrap_err()), Some(MemberError::BadAnswer));
        assert_eq!(parse_me(&json!({"memberId": "m-3"})).unwrap().display_name, "會員", "no name: a plain word");
        // not deployed yet: a plain 404
        let old = client(Arc::new(Recorder::new(|_| refused(404, "Not Found"))), Some(TOKEN));
        assert_eq!(error_of(&old.me().unwrap_err()), Some(MemberError::NotFound));
    }

    /// Without a token nothing is asked; the token of one site goes to that
    /// site's admin only; a local test server takes only its test token.
    #[test]
    fn the_token_goes_only_to_its_sites_admin() {
        let http = Arc::new(Recorder::new(|_| envelope(json!({"stage": null, "at": null}))));
        let none = client(http.clone(), None);
        assert!(!none.has_token());
        assert!(is_not_member(&none.progress().unwrap_err()));
        assert!(http.requests().is_empty(), "nothing sent without a token");
        let c = client(http.clone(), Some(TOKEN));
        c.progress().unwrap();
        let r = http.requests()[0].clone();
        assert_eq!(r.url, "https://admin-dev.example.test/api/v1/bot/desktop/picks/anime/progress");
        assert!(r.headers.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {TOKEN}")));
        assert!(!format!("{r:?}").contains(TOKEN), "Debug output hides the token");
        // the same secrets, another site: its own token or none
        let secrets = Arc::new(MemoryStore::default());
        site::store_token(secrets.as_ref(), DEV, TOKEN).unwrap();
        let prod = MemberClient::new(http.clone(), secrets.as_ref(), "https://yohaneowo.com", None).unwrap();
        assert!(is_not_member(&prod.progress().unwrap_err()));
        let local = MemberClient::new(http.clone(), secrets.as_ref(), "http://127.0.0.1:3000", None).unwrap();
        assert!(is_not_member(&local.progress().unwrap_err()));
        assert_eq!(http.requests().len(), 1);
        // a local test server with its test token: plain http to this machine (fix 2: a client made after the token was kept)
        site::store_token(secrets.as_ref(), "http://127.0.0.1:3000", TEST).unwrap();
        assert!(is_not_member(&local.progress().unwrap_err()), "fix 2: a client made before the token was kept never reads it later");
        let local = MemberClient::new(http.clone(), secrets.as_ref(), "http://127.0.0.1:3000", None).unwrap();
        local.progress().unwrap();
        let last = http.requests().last().unwrap().clone();
        assert_eq!(last.url, "http://127.0.0.1:3000/api/v1/bot/desktop/picks/anime/progress");
        assert!(last.headers.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {TEST}")));
        // the website's token put under the local entry some other way is not sent
        secrets.set(&site::token_key("http://127.0.0.1:3000"), TOKEN).unwrap();
        let n = http.requests().len();
        let local = MemberClient::new(http.clone(), secrets.as_ref(), "http://127.0.0.1:3000", None).unwrap();
        assert!(is_not_member(&local.progress().unwrap_err()));
        assert_eq!(http.requests().len(), n);
        // the last check: a request built for plain http to another machine never leaves
        let c2 = MemberClient {
            http: http.clone(),
            site_base: "http://127.0.0.1:3000".into(),
            pairing: Pairing {
                site_origin: "http://127.0.0.1:3000".into(),
                admin_base: "http://192.168.1.9:3000".into(),
                admin_origin: "http://192.168.1.9:3000".into(),
                fixed: true,
            },
            token: Some(TEST.into()),
            token_set: None,
            bound: None,
        };
        assert!(is_not_member(&c2.progress().unwrap_err()));
        assert_eq!(http.requests().len(), n);
    }

    /// Each read: its method, path and query; the answer's envelope opened
    /// and the fields the pages show.
    #[test]
    fn calendar_picks_and_progress() {
        let http = Arc::new(Recorder::new(|r| {
            if r.url.contains("/calendar?") {
                envelope(json!({"items": [
                    {"airsAt": "2026-11-29T14:30:00Z", "isAnime": true, "source": "anilist", "showTitle": "转生贵族", "showOriginalTitle": "転生貴族", "season": 1, "episode": 9, "episodeTitle": "第9话", "tmdbId": 123, "anilistId": 456, "poster": "https://image.tmdb.org/t/p/w780/x.jpg", "url": "https://anilist.co/anime/456"},
                    {"airsAt": "2026-11-30T01:00:00Z", "isAnime": false, "source": "trakt", "showTitle": "Show", "season": 2, "episode": 1, "poster": "http://evil.example/x.jpg", "url": "javascript:alert(1)"},
                    {"showTitle": "no airsAt: dropped"}
                ], "updatedAt": "2026-11-29T10:00:00Z"}))
            } else if r.url.ends_with("/picks?kind=anime") {
                envelope(json!({"kind": "anime", "today": "2026-11-29", "quota": 5, "remainingToday": 4, "bonus": 13, "discordLinked": true,
                    "todayPicks": [{"pickId": "p1", "day": "2026-11-29", "shownAt": "2026-11-29T10:00:00", "mode": "sequel", "reason": "续作", "action": null, "rating": null, "usesBonus": false, "title": "かぐや様", "originalTitle": null, "year": 2022, "poster": "https://s4.anilist.co/x.jpg", "people": ["A-1 Pictures"], "genres": ["Comedy", "Romance"], "url": "https://bgm.tv/subject/1"}],
                    "recent": [{"pickId": "p1", "title": "かぐや様"}, {"title": "no id: dropped"}]}))
            } else {
                envelope(json!({"stage": "pools", "at": "2026-11-29T10:00:05"}))
            }
        }));
        let c = client(http.clone(), Some(TOKEN));
        let cal = c.calendar("2026-11-29", 7, "zh").unwrap();
        assert_eq!(cal.items.len(), 2, "an item without airsAt is dropped");
        assert_eq!(cal.items[0].show_title, "转生贵族");
        assert_eq!((cal.items[0].season, cal.items[0].episode), (Some(1), Some(9)));
        assert_eq!(cal.items[0].poster.as_deref(), Some("https://image.tmdb.org/t/p/w780/x.jpg"));
        assert_eq!(cal.items[1].poster, None, "only https");
        assert_eq!(cal.items[1].url, None, "only https");
        assert_eq!(cal.updated_at.as_deref(), Some("2026-11-29T10:00:00Z"));
        let v = c.picks().unwrap();
        assert_eq!((v.quota, v.remaining_today, v.bonus, v.discord_linked), (5, 4, 13, true));
        assert_eq!(v.today_picks.len(), 1);
        assert_eq!(v.today_picks[0].genres, vec!["Comedy", "Romance"]);
        assert_eq!(v.recent.len(), 1);
        let p = c.progress().unwrap();
        assert_eq!(p.stage.as_deref(), Some("pools"));
        let reqs = http.requests();
        assert_eq!(reqs[0].url, "https://admin-dev.example.test/api/v1/bot/desktop/calendar?start=2026-11-29&days=7&lang=zh");
        assert_eq!(reqs[0].method, Method::Get);
        assert!(reqs[0].body.is_none());
        assert_eq!(reqs[1].url, "https://admin-dev.example.test/api/v1/bot/desktop/picks?kind=anime");
        assert_eq!(reqs[2].url, "https://admin-dev.example.test/api/v1/bot/desktop/picks/anime/progress");
        for r in &reqs {
            assert!(r.headers.iter().any(|(k, v)| k == "User-Agent" && v.starts_with("anime-desktop/")));
        }
        // the query is checked before anything leaves
        assert!(c.calendar("not a date", 7, "zh").is_err());
        c.calendar("2026-11-29", 99, "fr").unwrap();
        assert!(http.requests().last().unwrap().url.ends_with("/calendar?start=2026-11-29&days=31&lang=zh"));
    }

    #[test]
    fn statistics_are_read_as_admin_adds_them_up() {
        let body = json!({"syncedAt": "2027-01-02T03:04:05+00:00", "syncing": false, "anime": {
            "watched": 386, "episodes": 4912, "rated": 200, "mean": 6.83, "distribution": [0, 0, 1, 3, 9, 50, 80, 45, 10, 2],
            "compared": {"count": 190, "mine": 6.8, "bangumi": 7.1, "above": 72},
            "genres": [{"name": "Fantasy", "share": 0.9}, {"name": null, "share": 0.1}],
            "style": {"bite": 30, "fresh": 65, "volume": null, "depth": 78, "diversity": 85},
            "favourites": [{"role": "studio", "name": "長".repeat(300), "average": 8.9, "count": 11}]}});
        let answer = |v: Value| client(Arc::new(Recorder::new(move |_| envelope(v.clone()))), Some(TOKEN)).statistics();
        let s = answer(body.clone()).unwrap();
        assert_eq!(s.synced_at.as_deref(), Some("2027-01-02T03:04:05+00:00"));
        let a = s.anime.clone().unwrap();
        assert_eq!((a.watched, a.episodes, a.compared.as_ref().unwrap().above), (386, 4912, 72));
        assert_eq!((a.genres[1].name.as_deref(), a.style.volume, a.style.depth), (None, None, Some(78)));
        assert_eq!(a.favourites[0].name.chars().count(), 100);
        // what the cache keeps is read back the same
        assert_eq!(serde_json::from_str::<statistics::Statistics>(&serde_json::to_string(&s).unwrap()).unwrap(), s);
        // nothing added up yet
        assert_eq!(answer(json!({"syncedAt": null, "syncing": true, "anime": null})).unwrap(), statistics::Statistics { synced_at: None, syncing: true, anime: None });
        // not the shape agreed on
        let mut short = body;
        short["anime"]["distribution"] = json!([1, 2]);
        for bad in [short, json!({}), json!([])] {
            assert_eq!(error_of(&answer(bad).unwrap_err()), Some(MemberError::BadAnswer));
        }
    }

    /// 抽一張: the body carries only the filters given, the answer is the
    /// card with what it spent and granted.
    #[test]
    fn a_draw_sends_its_filters_and_reads_the_card() {
        let http = Arc::new(Recorder::new(|_| {
            envelope(
                json!({"anilistId": 101921, "title": "かぐや様は告らせたい", "titleNative": "かぐや様は告らせたい", "cover": "https://s4.anilist.co/file/x.jpg", "year": 2022, "format": "MOVIE", "episodes": 1, "season": "WINTER", "score": 8.6,
                "genres": ["Comedy", "Romance"], "studios": [{"id": 1, "name": "A-1 Pictures"}], "links": {"anilist": "https://anilist.co/anime/101921", "bangumi": "https://bgm.tv/subject/1", "bad": "http://x"},
                "description": "desc", "pickId": "pick-1", "mode": "sequel", "modeLabel": "续作", "reason": "因為…", "ai": true, "usedBonus": false, "remainingToday": 3, "bonusLeft": 13, "owoReward": 2, "owoRewardItems": [{"kind": "bot", "amount": 2}]}),
            )
        }));
        let c = client(http.clone(), Some(TOKEN));
        let card = c.draw(&DrawFilters { genre: Some("Comedy".into()), airing: true, skip: Some("old-pick".into()), format: Some("BAD".into()), ..Default::default() }).unwrap();
        assert_eq!((card.pick_id.as_str(), card.remaining_today, card.bonus_left, card.owo_reward), ("pick-1", 3, 13, 2));
        assert_eq!(card.studios, vec!["A-1 Pictures"]);
        assert_eq!(card.links.len(), 2, "only https links");
        assert!(card.ai);
        let r = http.requests()[0].clone();
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.url, "https://admin-dev.example.test/api/v1/bot/desktop/picks/anime");
        assert_eq!(r.body.unwrap(), json!({"genre": "Comedy", "airing": true, "skip": "old-pick"}), "a format that is not one of the three is not sent");
        assert!(r.headers.iter().any(|(k, v)| k == "Content-Type" && v == "application/json"));
        c.draw(&DrawFilters::default()).unwrap();
        assert_eq!(http.requests()[1].body.clone().unwrap(), json!({}), "no filters: an empty object");
        // an answer without a pick id is not a card
        let bad = client(Arc::new(Recorder::new(|_| envelope(json!({"title": "x"})))), Some(TOKEN));
        assert_eq!(error_of(&bad.draw(&DrawFilters::default()).unwrap_err()), Some(MemberError::BadAnswer));
    }

    /// Every refusal is one of the app's fixed codes with its own words:
    /// the status and the documented error name decide, nothing else of the
    /// body (or of the network) is kept or shown.
    #[test]
    fn refusals_are_the_apps_fixed_codes() {
        let junk = "Bearer ydt_secret <script>alert(1)</script> db password hunter2";
        let cases = [
            (401, "invalidDesktopToken", MemberError::Unauthorized),
            (403, "traktRequired", MemberError::TraktRequired),
            (404, "noProfile", MemberError::NoProfile),
            (404, "nothingToPick", MemberError::NothingToPick),
            (404, junk, MemberError::NotFound),
            (409, "pickInProgress", MemberError::PickInProgress),
            (429, "dailyLimit", MemberError::DailyLimit),
            (429, "watchLimit", MemberError::WatchLimit),
            (429, "tooManyRequests", MemberError::RateLimited),
            (422, "invalidRequest", MemberError::BadRequest),
            (502, "traktTokenRejected", MemberError::TraktRejected),
            (502, junk, MemberError::Upstream),
            (503, "desktopBusy", MemberError::Busy),
            (503, "pickTimeout", MemberError::PickTimeout),
            (503, "desktopUnavailable", MemberError::Unavailable),
            (500, junk, MemberError::Http),
        ];
        for (status, msg, want) in cases {
            let body = json!({"code": status, "msg": msg, "success": false, "data": {"echo": junk}});
            let http = Arc::new(Recorder::new(move |_| json_response(status, body.clone())));
            let e = client(http, Some(TOKEN)).picks().unwrap_err();
            assert_eq!(error_of(&e), Some(want), "{status} {msg}");
            let s = format!("{e:#}");
            assert!(s.contains(want.code()), "{s}");
            for bad in ["ydt_", "script", "hunter2", "invalidDesktopToken", "db password"] {
                assert!(!s.contains(bad), "nothing the server writes back is shown: {s}");
            }
        }
        // Cloudflare Access in front of admin: a redirect to its login page
        let http = Arc::new(Recorder::new(|_| Response {
            status: 302,
            headers: vec![("Location".into(), "https://team.cloudflareaccess.com/cdn-cgi/access/login/x".into())],
            body: String::new(),
        }));
        let e = client(http, Some(TOKEN)).picks().unwrap_err();
        assert_eq!(error_of(&e), Some(MemberError::Blocked));
        assert!(format!("{e:#}").contains("Cloudflare Access") && !format!("{e:#}").contains("cloudflareaccess.com"));
        // a 2xx that is not the envelope, and `success: false`
        for body in [format!("<html>{junk}</html>"), json!({"success": false, "msg": junk}).to_string(), json!({"success": true}).to_string()] {
            let http = Arc::new(Recorder::new(move |_| Response { status: 200, headers: vec![], body: body.clone() }));
            let e = client(http, Some(TOKEN)).picks().unwrap_err();
            assert_eq!(error_of(&e), Some(MemberError::BadAnswer));
            assert!(!format!("{e:#}").contains("hunter2"));
        }
        // the network failing with its own text
        struct Down;
        impl Http for Down {
            fn send(&self, _: &Request) -> Result<Response> {
                anyhow::bail!("GET https://admin-dev.example.test/x: Connection refused (10.0.0.7:443) hunter2")
            }
        }
        let s = MemoryStore::default();
        site::store_token(&s, DEV, TOKEN).unwrap();
        let e = MemberClient::new(Arc::new(Down), &s, DEV, None).unwrap().picks().unwrap_err();
        assert_eq!(error_of(&e), Some(MemberError::Network));
        let s = format!("{e:#}");
        assert!(!s.contains("10.0.0.7") && !s.contains("hunter2") && s.contains("member-network"), "{s}");
        assert!(MemberError::Network.is_temporary() && MemberError::DailyLimit.is_temporary() && !MemberError::BadRequest.is_temporary());
    }

    /// The real transport to a port on this machine nobody listens on:
    /// refused at once, as the app's own code, with a test token over plain
    /// http (what the stand-in servers of the app's tests use).
    #[test]
    fn the_real_transport_refused_is_a_network_error_without_its_text() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let base = format!("http://127.0.0.1:{port}");
        let s = MemoryStore::default();
        site::store_token(&s, &base, TEST).unwrap();
        let c = MemberClient::new(Arc::new(crate::http::UreqHttp::default()), &s, &base, None).unwrap();
        let e = c.progress().unwrap_err();
        assert_eq!(error_of(&e), Some(MemberError::Network));
        let s = format!("{e:#}");
        assert!(!s.contains("127.0.0.1") && !s.contains("refused"), "{s}");
    }
}
