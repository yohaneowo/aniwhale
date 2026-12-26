//! 放映廳 (phase 3d part 1, docs/phase3d-1-spec.md §6, §7.3): the app's
//! client of the **website's** theater API, `<site>/api/desktop/theater/*`.
//!
//! - One snapshot of the member's credential ([`TheaterClient`]): the site's
//!   device token as kept when the client was made, the member `/me`
//!   confirmed for it, the token set it was saved under. Nothing is read
//!   from the shared store afterwards (§7.5).
//! - The token goes to the configured site only: every URL is built from the
//!   site's origin and checked again before it leaves; plain http only to a
//!   local test server with a `ydtest_` token. Redirects are never followed:
//!   a 3xx is an error.
//! - A refusal is one of the app's fixed codes ([`TheaterError`]); nothing
//!   the server wrote is kept beyond the documented names and, for
//!   `confirmRequired`, the purchase it names.
//! - A plan (§6.3) is checked before it is used (§7.3.1); one wrong field
//!   and the whole answer is dropped without a trace. Its signed URL and
//!   media key stay in memory: no Debug output, error or serialization
//!   carries them.

use super::NotMember;
use crate::danmaku::site::{self, USER_AGENT};
use crate::http::{Http, Method, Request, Response};
use crate::secrets::SecretStore;
use anyhow::Result;
use rand::RngCore;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::sync::{Arc, OnceLock};

/// The website's theater routes, under its origin.
pub const API_PREFIX: &str = "/api/desktop/theater";
/// The edge every plan's media URL must name (built in, never a setting).
pub const EDGE_HOST: &str = "jellyfin.yohaneowo.com";

/// The media cookie a site's plans name (`yo_media_<site code>`, W
/// `edge-link.ts` `mediaCookieName`): the live site `p`, its test site `d`, a local
/// test server `l` (debug builds only, review M1: a release build has no
/// theater for a local test server). `None`: a site without a theater.
pub fn cookie_name_for(site_base: &str) -> Option<&'static str> {
    if site::is_local_test(site_base) {
        #[cfg(debug_assertions)]
        return Some("yo_media_l");
        #[cfg(not(debug_assertions))]
        return None;
    }
    match site::origin(site_base)?.as_str() {
        "https://yohaneowo.com:443" => Some("yo_media_p"),
        o if super::is_test_site(o) => Some("yo_media_d"),
        _ => None,
    }
}

/// The website's own 放映廳 page (D6: 到網站解鎖, 到網站處理): a series
/// (`kind` "Series", or an episode's series), a movie (`/library/<id>`), or
/// — no id — the 放映廳's front page. `id` is a checked 32-hex id.
pub fn site_page(site_base: &str, kind: &str, id: Option<&str>) -> String {
    let base = site_base.trim_end_matches('/');
    match id {
        Some(id) if kind.eq_ignore_ascii_case("series") => format!("{base}/theaterhub/series/{id}"),
        Some(id) => format!("{base}/theaterhub/library/{id}"),
        None => format!("{base}/theaterhub"),
    }
}

/// Whose rows `theater_links`, `theater_episode_links` and `theater_items`
/// are (§7.6): the first 16 hex characters of
/// `sha256(<site origin> + "\n" + <memberId>)`. Another member, or the same
/// id on another site, never reads them.
pub fn member_key(site_origin: &str, member_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(format!("{site_origin}\n{member_id}").as_bytes());
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

// ── errors ─────────────────────────────────────────────────────────────────────────────────────

/// The purchase a first play would mark watched (§2.9): what `lookup`
/// shows as `confirm`, and what a 409 `confirmRequired` names. Issue #52
/// (design v3 2.1): a purchase is its row (`holderId`), its number
/// (`purchaseNo`) and its time (`unlockedAt`), all three; the app hands them
/// back as they came, never derives one from another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Confirm {
    pub holder_id: String,
    pub unlocked_at: String,
    pub purchase_no: u32,
    /// always `charge`: a reminder is for a purchase a play marks watched
    pub class: String,
}

/// The largest purchase number the site takes (design v3 2.1: 1..2³¹−1).
pub const PURCHASE_NO_MAX: u32 = 2_147_483_647;

/// What a theater request failed with, as one of the app's own codes
/// (§6.4): only the status and, of the body, whether `error` is exactly one
/// of the names the API documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TheaterError {
    BadRequest,
    Unauthorized,
    Locked,
    IdentityMismatch,
    NotMember,
    LinkDiscord,
    Reauthorize,
    LinkTrakt,
    NotFound,
    UnknownPlan,
    TooManyPlans,
    RequestIdReused,
    PlanPending,
    ConvertFirst,
    NotListed,
    Unsupported,
    /// 409 `confirmRequired`: the purchase changed since `lookup`; ask again
    ConfirmRequired(Confirm),
    Retry,
    RevocationPending,
    PlanChanged,
    SyncPending,
    OpenWebsite,
    TooLarge,
    RateLimited,
    Upstream,
    Unavailable,
    Busy,
    NotConfigured,
    Disabled,
    /// a 404 that is not the API's `{error}`: the site has no theater routes yet
    NotDeployed,
    /// a 3xx: never followed
    Blocked,
    /// any other status
    Http,
    Network,
    /// an answer the app cannot read
    BadAnswer,
    /// a plan that failed a check of §7.3.1: dropped whole
    BadPlan,
}

impl TheaterError {
    pub fn code(&self) -> &'static str {
        use TheaterError::*;
        match self {
            BadRequest => "theater-bad-request",
            Unauthorized => "theater-unauthorized",
            Locked => "theater-locked",
            IdentityMismatch => "theater-identity-mismatch",
            NotMember => "theater-gate-not-member",
            LinkDiscord => "theater-link-discord",
            Reauthorize => "theater-reauthorize",
            LinkTrakt => "theater-link-trakt",
            NotFound => "theater-not-found",
            UnknownPlan => "theater-unknown-plan",
            TooManyPlans => "theater-too-many-plans",
            RequestIdReused => "theater-request-id-reused",
            PlanPending => "theater-plan-pending",
            ConvertFirst => "theater-convert-first",
            NotListed => "theater-not-listed",
            Unsupported => "theater-unsupported",
            ConfirmRequired(_) => "theater-confirm-required",
            Retry => "theater-retry",
            RevocationPending => "theater-revocation-pending",
            PlanChanged => "theater-plan-changed",
            SyncPending => "theater-sync-pending",
            OpenWebsite => "theater-open-website",
            TooLarge => "theater-too-large",
            RateLimited => "theater-rate-limited",
            Upstream => "theater-upstream",
            Unavailable => "theater-unavailable",
            Busy => "theater-busy",
            NotConfigured => "theater-not-configured",
            Disabled => "theater-disabled",
            NotDeployed => "theater-not-deployed",
            Blocked => "theater-blocked",
            Http => "theater-http",
            Network => "theater-network",
            BadAnswer => "theater-bad-answer",
            BadPlan => "theater-bad-plan",
        }
    }

    pub fn message(&self) -> &'static str {
        use TheaterError::*;
        match self {
            BadRequest => "網站說這個請求不對（app 版本可能太舊）",
            Unauthorized => "網站不接受這個裝置 token（被撤銷或貼錯了）：到 會員 頁重新登入",
            Locked => "這一集還沒解鎖：到網站解鎖",
            IdentityMismatch => "網站帳號和 app 確認的會員不同：到 會員 頁重新確認身分",
            NotMember => "這個帳號現在不能用放映廳：到網站查看會員資格",
            LinkDiscord => "要先在網站綁定 Discord",
            Reauthorize => "Discord 綁定要重新授權：到網站處理",
            LinkTrakt => "要先在網站連 Trakt 才能在 app 看",
            NotFound => "放映廳找不到這個項目",
            UnknownPlan => "這次播放的授權已經失效，請重新按播放",
            TooManyPlans => "同時在 app 看的已經有 2 份，先停掉一個",
            RequestIdReused => "這次播放的請求和先前的不一致，請重新按播放",
            PlanPending => "上一個播放請求還在處理，幾秒後再試",
            ConvertFirst => "請先在網站打開這部劇",
            NotListed => "這部片不在放映廳的片單上",
            Unsupported => "這個檔案請用網頁播放",
            ConfirmRequired(_) => "這一集的持有狀態變了，請再確認一次",
            Retry => "請再按一次播放",
            RevocationPending => "這部片的持有正在變更，稍後再試",
            PlanChanged => "這部片的持有狀態變了，請重新按播放",
            SyncPending => "放映廳正在整理這部片，請稍後再試",
            OpenWebsite => "放映廳的帳號要先在網站打開一次：到網站的放映廳",
            TooLarge => "請求太大（app 版本可能太舊）",
            RateLimited => "這一分鐘的請求太多，稍後再試",
            Upstream => "放映廳的上游回了錯誤，稍後再試",
            Unavailable => "網站暫時不能用，稍後再試",
            Busy => "網站正忙，幾秒後再試",
            NotConfigured => "網站的放映廳還沒設定好",
            Disabled => "網站的 app 放映廳目前關閉",
            NotDeployed => "網站還沒有放映廳接口",
            Blocked => "網站前面的登入牆擋住了 app 的請求：這個網址還沒對 app 開放",
            Http => "網站回了錯誤",
            Network => "連不上網站（網路或網站沒有回應）",
            BadAnswer => "網站回了看不懂的內容",
            BadPlan => "放映廳的回應不正確",
        }
    }

    /// Network trouble or a server that says "later": `renew` keeps trying
    /// these every 30 s until the grant lapses (§7.3.7).
    pub fn is_transient(&self) -> bool {
        matches!(self, TheaterError::Network | TheaterError::Unavailable | TheaterError::Busy | TheaterError::RateLimited | TheaterError::Upstream)
    }
}

impl std::fmt::Display for TheaterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.message(), self.code())
    }
}
impl std::error::Error for TheaterError {}

pub fn theater_error_of(e: &anyhow::Error) -> Option<TheaterError> {
    e.chain().find_map(|c| c.downcast_ref::<TheaterError>()).cloned()
}

/// The refusal as the app's own code (§6.4).
fn refusal(resp: &Response) -> TheaterError {
    use TheaterError::*;
    if (300..400).contains(&resp.status) {
        return Blocked;
    }
    if matches!(resp.status, 502 | 504) {
        return Upstream;
    }
    let body = resp.json().ok().filter(Value::is_object);
    let name = body.as_ref().and_then(|v| v["error"].as_str().map(String::from));
    let Some(name) = name else {
        return match resp.status {
            401 => Unauthorized,
            404 | 405 => NotDeployed,
            429 => RateLimited,
            503 => Unavailable,
            _ => Http,
        };
    };
    match (resp.status, name.as_str()) {
        (400, "badRequest") => BadRequest,
        (401, _) => Unauthorized,
        (402, "locked") => Locked,
        (403, "identityMismatch") => IdentityMismatch,
        (403, "notMember") => NotMember,
        (403, "linkDiscord") => LinkDiscord,
        (403, "reauthorize") => Reauthorize,
        (403, "linkTrakt") => LinkTrakt,
        (404, "notFound") => NotFound,
        (404, "unknownPlan") => UnknownPlan,
        (409, "tooManyPlans") => TooManyPlans,
        (409, "requestIdReused") => RequestIdReused,
        (409, "planPending") => PlanPending,
        (409, "convertFirst") => ConvertFirst,
        (409, "notListed") => NotListed,
        (409, "unsupported") => Unsupported,
        (409, "confirmRequired") => match body.as_ref().and_then(confirm_of) {
            Some(c) => ConfirmRequired(c),
            None => BadAnswer,
        },
        (409, "retry") => Retry,
        (409, "revocationPending") => RevocationPending,
        (409, "planChanged") => PlanChanged,
        (409, "syncPending") => SyncPending,
        (409, "openWebsite") => OpenWebsite,
        (413, "tooLarge") => TooLarge,
        (429, _) => RateLimited,
        (503, "busy") => Busy,
        (503, "notConfigured") => NotConfigured,
        (503, "disabled") => Disabled,
        (503, _) => Unavailable,
        (400, _) => BadRequest,
        (413, _) => TooLarge,
        (404, _) => NotFound,
        _ => Http,
    }
}

// ── what the API answers ───────────────────────────────────────────────────────────────────────

/// `GET /status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub member_id: String,
    /// ready, notMember, linkDiscord, reauthorize, linkTrakt, notConfigured
    pub gate: String,
    /// ok, openWebsite
    pub jellyfin: String,
}

const GATES: &[&str] = &["ready", "notMember", "linkDiscord", "reauthorize", "linkTrakt", "notConfigured"];
const CLASSES: &[&str] = &["charge", "settled", "special", "legacySettled", "legacyActive", "moved", "none"];

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub id: String,
    pub container: String,
    pub label: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lock {
    pub locked: bool,
    /// one of [`CLASSES`], or `unknown` for a name this app does not know (nothing plays)
    pub class: String,
    pub status: String,
    pub price: Option<u32>,
    pub refund: Option<u32>,
    pub holder_id: Option<String>,
    pub unlocked_at: Option<String>,
    /// issue #52: the purchase's number; `None` when there is no holding, or
    /// from a site before #52 (which a charge item never plays with)
    pub purchase_no: Option<u32>,
}

/// An episode or a movie (§6.3 Item).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    /// Episode or Movie
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub series_name: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub runtime_seconds: Option<f64>,
    pub sources: Vec<Source>,
    pub lock: Lock,
    pub app_watched: bool,
    pub confirm: Option<Confirm>,
    /// Issue #52 (design v3 2.3 point 1): the item is kept in the list but
    /// nothing is asked for it — pressed, it shows an error. Set when its
    /// `confirm` is not a valid charge reminder, or disagrees with its
    /// `lock`, or its lock is a charge without a whole purchase (holder,
    /// time, number), reminder or not; or a field it has is not readable.
    pub blocked: bool,
    /// Review of 9ef1222d, level 1: which of the app's own reads this copy
    /// came from — set by the app when it answers the page (0 here: no read
    /// of the app). Never sent to the site; the page hands it back with 播放.
    pub read_id: u64,
}

/// `GET /search` hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub id: String,
    /// Series or Movie
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub year: Option<u32>,
    pub tmdb_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Season {
    pub id: String,
    pub number: Option<u32>,
    pub episodes: Vec<Item>,
}

/// `GET /items/{id}`: a series with its seasons, or one item.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "shape", rename_all = "camelCase")]
pub enum Detail {
    #[serde(rename_all = "camelCase")]
    Series {
        series_id: String,
        series_name: String,
        seasons: Vec<Season>,
    },
    Item {
        item: Item,
    },
}

/// A plan (`POST /plans`), checked (§7.3.1). The signed URL and the media
/// key are in memory only: [`std::fmt::Debug`] hides them, nothing
/// serializes them.
#[derive(Clone, PartialEq)]
pub struct Plan {
    pub plan_id: String,
    pub member_id: String,
    url: String,
    media_key: String,
    pub cookie_name: String,
    pub size: u64,
    pub container: String,
    pub runtime_seconds: Option<f64>,
    pub grant_expires_at: String,
    pub link_expires_at: String,
    pub renew_every_seconds: u64,
    pub charged: bool,
}

impl Plan {
    /// The signed media URL (carries `ApiKey` and `yo`): for the local proxy only.
    pub fn url(&self) -> &str {
        &self.url
    }
    /// The `Cookie` header the proxy sends the edge.
    pub fn cookie(&self) -> String {
        format!("{}={}", self.cookie_name, self.media_key)
    }
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("plan_id", &self.plan_id)
            .field("member_id", &self.member_id)
            .field("url", &"***")
            .field("media_key", &"***")
            .field("cookie_name", &self.cookie_name)
            .field("size", &self.size)
            .field("container", &self.container)
            .field("charged", &self.charged)
            .finish_non_exhaustive()
    }
}

/// The purchase the owner confirmed in the dialog of §2.9 (`ack`): all
/// three of its fields, as the reminder named them (issue #52).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    pub holder_id: String,
    pub unlocked_at: String,
    pub purchase_no: u32,
}

/// The watermark `renew` and `end` carry (§3.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Played {
    pub seq: u64,
    pub total: f64,
}

impl Played {
    fn body(&self) -> Value {
        json!({"seq": self.seq, "total": self.total})
    }
}

// ── field checks ───────────────────────────────────────────────────────────────────────────────

fn hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn id_of(v: &Value) -> Option<String> {
    v.as_str().filter(|s| hex32(s)).map(str::to_ascii_lowercase)
}

fn text(v: &Value, max: usize) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)).map(String::from)
}

fn u32_of(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn seconds(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite() && *x >= 0.0)
}

/// A purchase number (issue #52, design v3 2.3): a JSON integer in
/// 1..=[`PURCHASE_NO_MAX`]. Not `u32` alone: it takes 0 and 2³¹ and more.
pub fn purchase_no_of(v: &Value) -> Option<u32> {
    v.as_u64().filter(|n| (1..=u64::from(PURCHASE_NO_MAX)).contains(n)).and_then(|n| u32::try_from(n).ok())
}

/// The purchase's row id and time as the site sent them: the app compares
/// and hands them back, never parses them (§2.9). `unlockedAt` is not trimmed
/// or reformatted (design v3 2.1: compared as the string it is).
fn purchase_text(v: &Value, max: usize) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty() && s.trim() == *s && s.chars().count() <= max && !s.chars().any(char::is_control)).map(String::from)
}

/// A valid charge reminder (issue #52; review v2 second level 2): holder,
/// time, number and the class `charge`, all present and readable. Anything
/// else is `None`; no field has a default.
fn confirm_of(v: &Value) -> Option<Confirm> {
    let holder_id = purchase_text(&v["holderId"], 64)?;
    let unlocked_at = purchase_text(&v["unlockedAt"], 40)?;
    let purchase_no = purchase_no_of(&v["purchaseNo"])?;
    // review of 941c87ef, level 3 #1: the class as it came, never trimmed
    let class = v["class"].as_str().filter(|c| *c == "charge")?.to_string();
    Some(Confirm { holder_id, unlocked_at, purchase_no, class })
}

fn parse_source(v: &Value) -> Option<Source> {
    Some(Source {
        id: id_of(&v["id"])?,
        container: text(&v["container"], 16).unwrap_or_default(),
        label: text(&v["label"], 100).unwrap_or_default(),
        size: v["size"].as_u64().filter(|n| *n > 0)?,
    })
}

/// A lock, and whether a purchase field it has is there but unreadable
/// (issue #52: a bad value is not taken as "none").
fn parse_lock(v: &Value) -> (Lock, bool) {
    // review of 941c87ef, level 3 #1: one of the names as it came, never trimmed
    let class = v["class"].as_str().filter(|c| CLASSES.contains(c)).map_or_else(|| "unknown".into(), String::from);
    let holder_id = purchase_text(&v["holderId"], 64);
    let unlocked_at = purchase_text(&v["unlockedAt"], 40);
    let purchase_no = purchase_no_of(&v["purchaseNo"]);
    // absent and null are "none"; anything else must read
    let bad = (!v["holderId"].is_null() && holder_id.is_none()) || (!v["unlockedAt"].is_null() && unlocked_at.is_none()) || (!v["purchaseNo"].is_null() && purchase_no.is_none());
    let lock = Lock {
        locked: v["locked"].as_bool().unwrap_or(true),
        class,
        status: text(&v["status"], 20).unwrap_or_else(|| "none".into()),
        price: u32_of(&v["price"]),
        refund: u32_of(&v["refund"]),
        holder_id,
        unlocked_at,
        purchase_no,
    };
    (lock, bad)
}

/// The item's reminder, and whether it cannot be played (issue #52, design
/// v3 2.3 point 1, review v2 second level 2). `confirm` absent or `null`: no
/// reminder. Anything else must be a valid charge reminder naming exactly the
/// lock's purchase (holder, time, number) on a charge lock. Apart from the
/// reminder, a charge lock must name a whole purchase — a site before #52
/// gives no number, and may give no reminder for a purchase bought again in
/// the same second (design v3 3.2): such an item does not play.
fn confirm_and_blocked(v: &Value, lock: &Lock, lock_bad: bool) -> (Option<Confirm>, bool) {
    let charge = lock.class == "charge";
    let whole = lock.holder_id.is_some() && lock.unlocked_at.is_some() && lock.purchase_no.is_some();
    let mut blocked = lock_bad || (charge && !whole);
    let confirm = if v.is_null() {
        None
    } else {
        match confirm_of(v) {
            Some(c)
                if charge
                    && lock.holder_id.as_deref() == Some(c.holder_id.as_str())
                    && lock.unlocked_at.as_deref() == Some(c.unlocked_at.as_str())
                    && lock.purchase_no == Some(c.purchase_no) =>
            {
                Some(c)
            }
            _ => {
                blocked = true;
                None
            }
        }
    };
    (confirm, blocked)
}

/// One item; `None` (left out) when its id or type is not one the app can
/// use. An item whose purchase does not read is kept, `blocked` (a list
/// never drops it silently).
pub fn parse_item(v: &Value) -> Option<Item> {
    let kind = text(&v["type"], 16).filter(|t| t == "Episode" || t == "Movie")?;
    let id = id_of(&v["id"])?;
    let (lock, lock_bad) = parse_lock(&v["lock"]);
    let (confirm, blocked) = confirm_and_blocked(&v["confirm"], &lock, lock_bad);
    Some(Item {
        id,
        kind,
        name: text(&v["name"], 300).unwrap_or_default(),
        series_name: text(&v["seriesName"], 300),
        season: u32_of(&v["season"]),
        episode: u32_of(&v["episode"]),
        runtime_seconds: seconds(&v["runtimeSeconds"]),
        sources: v["sources"].as_array().map(|a| a.iter().take(20).filter_map(parse_source).collect()).unwrap_or_default(),
        lock,
        app_watched: v["appWatched"].as_bool().unwrap_or(false),
        confirm,
        blocked,
        read_id: 0,
    })
}

fn items_of(v: &Value, max: usize) -> Vec<Item> {
    v.as_array().map(|a| a.iter().take(max).filter_map(parse_item).collect()).unwrap_or_default()
}

pub fn parse_detail(v: &Value) -> Result<Detail> {
    if v["item"].is_object() {
        return Ok(Detail::Item { item: parse_item(&v["item"]).ok_or(TheaterError::BadAnswer)? });
    }
    let seasons = v["seasons"].as_array().ok_or(TheaterError::BadAnswer)?;
    Ok(Detail::Series {
        series_id: id_of(&v["series"]["id"]).unwrap_or_default(),
        series_name: text(&v["series"]["name"], 300).unwrap_or_default(),
        seasons: seasons.iter().take(100).filter_map(|s| Some(Season { id: id_of(&s["id"])?, number: u32_of(&s["number"]), episodes: items_of(&s["episodes"], 500) })).collect(),
    })
}

/// The edge's file route (W `edge-link.ts` `ROUTES` "file"): the only path a
/// plan may hand the app.
fn file_route(path: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"(?i)^/videos/(?:[0-9a-f]{32}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})/stream(?:\.[0-9a-z]{1,8})?$").unwrap())
        .is_match(path)
}

/// The media URL check of §7.3.1: https to the built-in edge, port 443, no
/// credentials, the file route. For a local test site (plain http to
/// 127.0.0.1 with a `ydtest_` token) the stand-in's own media origin
/// instead, [`local_test_media_ok`] — in debug builds only (review M1): a
/// release build takes the edge and nothing else.
fn media_url_ok(url: &str, local_test_site: bool) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() || !file_route(u.path()) {
        return false;
    }
    if local_test_site {
        return local_test_media_ok(&u);
    }
    u.scheme() == "https" && u.host_str() == Some(EDGE_HOST) && u.port_or_known_default() == Some(443)
}

/// The one media origin a local test site's plans may name (debug builds):
/// `http://127.0.0.1:<port>`, the stand-in edge on this machine — no other
/// host, no name, no IPv6, no port 0.
#[cfg(debug_assertions)]
fn local_test_media_ok(u: &url::Url) -> bool {
    u.scheme() == "http" && matches!(u.host(), Some(url::Host::Ipv4(ip)) if ip == std::net::Ipv4Addr::LOCALHOST) && u.port().is_some_and(|p| p != 0)
}

/// Release builds: a local test site's plan names no media the app takes.
#[cfg(not(debug_assertions))]
fn local_test_media_ok(_: &url::Url) -> bool {
    false
}

fn media_key_ok(k: &str) -> bool {
    k.len() == 43 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A plan as the app may use it, or `BadPlan` (the answer is dropped: no
/// field of it goes anywhere).
fn parse_plan(v: &Value, member_id: &str, cookie_name: &str, local_test_site: bool) -> Result<Plan, TheaterError> {
    let bad = || TheaterError::BadPlan;
    if v["memberId"].as_str() != Some(member_id) {
        return Err(bad());
    }
    let url = v["url"].as_str().filter(|u| u.len() <= 4096 && media_url_ok(u, local_test_site)).ok_or_else(bad)?;
    if v["cookieName"].as_str() != Some(cookie_name) {
        return Err(bad());
    }
    let media_key = v["mediaKey"].as_str().filter(|k| media_key_ok(k)).ok_or_else(bad)?;
    Ok(Plan {
        plan_id: id_of(&v["planId"]).ok_or_else(bad)?,
        member_id: member_id.into(),
        url: url.into(),
        media_key: media_key.into(),
        cookie_name: cookie_name.into(),
        size: v["size"].as_u64().filter(|n| *n > 0).ok_or_else(bad)?,
        container: text(&v["container"], 16).unwrap_or_default(),
        runtime_seconds: seconds(&v["runtimeSeconds"]),
        grant_expires_at: text(&v["grantExpiresAt"], 40).unwrap_or_default(),
        link_expires_at: text(&v["linkExpiresAt"], 40).unwrap_or_default(),
        renew_every_seconds: v["renewEverySeconds"].as_u64().filter(|n| (60..=600).contains(n)).unwrap_or(300),
        charged: v["charged"].as_bool().unwrap_or(false),
    })
}

/// A fresh `requestId` (a random UUID, version 4).
pub fn new_request_id() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn query_value(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

// ── the client ─────────────────────────────────────────────────────────────────────────────────

/// The website's theater API over one snapshot of the member's credential.
pub struct TheaterClient {
    http: Arc<dyn Http>,
    site_base: String,
    site_origin: String,
    cookie_name: &'static str,
    token: String,
    member_id: String,
    token_set: Option<String>,
}

impl std::fmt::Debug for TheaterClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TheaterClient").field("site_origin", &self.site_origin).field("member_id", &self.member_id).finish_non_exhaustive()
    }
}

impl TheaterClient {
    /// For the site `site_base` and the member `/me` confirmed for its token
    /// (`member_id`, under the token set `token_set`), over the token
    /// `secrets` holds for the site **now** (read once). The app takes this
    /// snapshot under its credentials lock (§7.5). A site without a theater,
    /// no token that fits the site, or no member: [`NotMember`], nothing is sent.
    pub fn new(http: Arc<dyn Http>, secrets: &dyn SecretStore, site_base: &str, member_id: &str, token_set: Option<&str>) -> Result<TheaterClient> {
        let site_base = site_base.trim().trim_end_matches('/').to_string();
        let site_origin = site::origin(&site_base).ok_or_else(|| NotMember("網站網址不對（只接受 https，或本機測試的 http://127.0.0.1）".into()))?;
        let cookie_name = cookie_name_for(&site_base).ok_or_else(|| NotMember("這個網站沒有放映廳".into()))?;
        let token = secrets
            .get(&site::token_key(&site_base))
            .ok()
            .flatten()
            .filter(|t| site::fits(&site_base, t))
            .ok_or_else(|| NotMember("還沒登入會員：到 會員 頁貼上網站發的裝置 token".into()))?;
        let member_id = member_id.trim();
        anyhow::ensure!(!member_id.is_empty() && member_id.len() <= 64, NotMember("會員身分還沒確認".into()));
        Ok(TheaterClient {
            http,
            site_base,
            site_origin,
            cookie_name,
            token,
            member_id: member_id.into(),
            token_set: token_set.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        })
    }

    pub fn member_id(&self) -> &str {
        &self.member_id
    }
    pub fn site_origin(&self) -> &str {
        &self.site_origin
    }
    pub fn token_set(&self) -> Option<&str> {
        self.token_set.as_deref()
    }
    /// The site this snapshot was taken for (review deviation 12: pages of
    /// the website are built from it, never from the site saved later).
    pub fn site_base(&self) -> &str {
        &self.site_base
    }

    /// The website's danmaku proxy over this snapshot's own site and token
    /// (review H2): a theater play's match and comments are asked with the
    /// credential its plan was asked with, never with one saved later. The
    /// token stays inside (a store of its own, in memory, with that one entry).
    pub fn danmaku_source(&self) -> site::SiteProxy {
        let one = crate::secrets::MemoryStore::default();
        let _ = crate::secrets::SecretStore::set(&one, &site::token_key(&self.site_base), &self.token);
        site::SiteProxy::new(self.http.clone(), Arc::new(one), &self.site_base)
    }

    /// One request to the site. The last checks before anything leaves: the
    /// URL's scheme, host and port are the site's; plain http to this
    /// machine only, with a test token. Answers a 2xx's JSON (`Null` for an
    /// empty body).
    fn send(&self, method: Method, path_and_query: &str, body: Option<Value>) -> Result<Value> {
        let url = format!("{}{API_PREFIX}{path_and_query}", self.site_base);
        if site::origin(&url).as_deref() != Some(self.site_origin.as_str()) {
            return Err(NotMember("請求的網址不是設定的網站，沒有送出".into()).into());
        }
        if !url.starts_with("https://") && !(site::is_local_test(&url) && site::valid_test_token(&self.token)) {
            return Err(NotMember(site::TEST_ONLY.into()).into());
        }
        let mut headers = vec![
            ("Authorization".to_string(), format!("Bearer {}", self.token)),
            ("User-Agent".to_string(), USER_AGENT.to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ];
        if body.is_some() {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        let req = Request { method, url, headers, body };
        // the network's own words (addresses, the library's text) stay here
        let resp = self.http.send(&req).map_err(|_| TheaterError::Network)?;
        if !resp.ok() {
            return Err(refusal(&resp).into());
        }
        resp.json().map_err(|_| TheaterError::BadAnswer.into())
    }

    /// `GET /status`. An answer for another member is [`TheaterError::IdentityMismatch`].
    pub fn status(&self) -> Result<Status> {
        let v = self.send(Method::Get, "/status", None)?;
        let member_id = v["memberId"].as_str().ok_or(TheaterError::BadAnswer)?;
        if member_id != self.member_id {
            return Err(TheaterError::IdentityMismatch.into());
        }
        let gate = v["gate"].as_str().filter(|g| GATES.contains(g)).ok_or(TheaterError::BadAnswer)?;
        let jellyfin = v["jellyfin"].as_str().filter(|j| *j == "ok" || *j == "openWebsite").ok_or(TheaterError::BadAnswer)?;
        Ok(Status { member_id: member_id.into(), gate: gate.into(), jellyfin: jellyfin.into() })
    }

    /// `GET /lookup?type=show&tmdbId=&season=&episode=`.
    pub fn lookup_show(&self, tmdb_id: u64, season: u32, episode: u32) -> Result<Vec<Item>> {
        let v = self.send(Method::Get, &format!("/lookup?type=show&tmdbId={tmdb_id}&season={season}&episode={episode}"), None)?;
        Ok(items_of(&v["matches"], 50))
    }

    /// `GET /lookup?type=movie&tmdbId=`.
    pub fn lookup_movie(&self, tmdb_id: u64) -> Result<Vec<Item>> {
        let v = self.send(Method::Get, &format!("/lookup?type=movie&tmdbId={tmdb_id}"), None)?;
        Ok(items_of(&v["matches"], 50))
    }

    /// `GET /search?q=` (1–100 characters).
    pub fn search(&self, q: &str) -> Result<Vec<SearchHit>> {
        let q = q.trim();
        anyhow::ensure!((1..=100).contains(&q.chars().count()), "搜尋的字要 1 到 100 個字");
        let v = self.send(Method::Get, &format!("/search?q={}", query_value(q)), None)?;
        let hits = v["items"].as_array().ok_or(TheaterError::BadAnswer)?;
        Ok(hits
            .iter()
            .take(20)
            .filter_map(|h| {
                Some(SearchHit {
                    id: id_of(&h["id"])?,
                    kind: text(&h["type"], 16).filter(|t| t == "Series" || t == "Movie")?,
                    name: text(&h["name"], 300).unwrap_or_default(),
                    year: u32_of(&h["year"]),
                    tmdb_id: h["tmdbId"].as_u64(),
                })
            })
            .collect())
    }

    /// `GET /items/{id}`.
    pub fn item(&self, id: &str) -> Result<Detail> {
        anyhow::ensure!(hex32(id), TheaterError::BadRequest);
        let v = self.send(Method::Get, &format!("/items/{}", id.to_ascii_lowercase()), None)?;
        parse_detail(&v)
    }

    /// `POST /plans`: a checked [`Plan`], or the refusal (a 409
    /// `confirmRequired` is [`TheaterError::ConfirmRequired`]).
    pub fn plan(&self, request_id: &str, item_id: &str, media_source_id: &str, ack: Option<&Ack>) -> Result<Plan> {
        anyhow::ensure!(hex32(item_id) && hex32(media_source_id) && !request_id.is_empty() && request_id.len() <= 64, TheaterError::BadRequest);
        let mut body = Map::new();
        body.insert("requestId".into(), json!(request_id));
        body.insert("itemId".into(), json!(item_id.to_ascii_lowercase()));
        body.insert("mediaSourceId".into(), json!(media_source_id.to_ascii_lowercase()));
        body.insert("expectedMemberId".into(), json!(self.member_id));
        if let Some(a) = ack {
            anyhow::ensure!((1..=PURCHASE_NO_MAX).contains(&a.purchase_no), TheaterError::BadRequest);
            body.insert("ack".into(), json!({"holderId": a.holder_id, "unlockedAt": a.unlocked_at, "purchaseNo": a.purchase_no}));
        }
        let v = self.send(Method::Post, "/plans", Some(Value::Object(body)))?;
        Ok(parse_plan(&v, &self.member_id, self.cookie_name, site::is_local_test(&self.site_base))?)
    }

    /// `POST /plans/{id}/renew`: the grant's new end.
    pub fn renew(&self, plan_id: &str, played: Option<Played>) -> Result<String> {
        anyhow::ensure!(hex32(plan_id), TheaterError::BadRequest);
        let mut body = json!({"expectedMemberId": self.member_id});
        if let Some(p) = played {
            body["played"] = p.body();
        }
        let v = self.send(Method::Post, &format!("/plans/{plan_id}/renew"), Some(body))?;
        Ok(text(&v["grantExpiresAt"], 40).ok_or(TheaterError::BadAnswer)?)
    }

    /// `POST /plans/{id}/end` (204; best effort for the caller).
    pub fn end(&self, plan_id: &str, played: Option<Played>) -> Result<()> {
        anyhow::ensure!(hex32(plan_id), TheaterError::BadRequest);
        let mut body = json!({"expectedMemberId": self.member_id});
        if let Some(p) = played {
            body["played"] = p.body();
        }
        self.send(Method::Post, &format!("/plans/{plan_id}/end"), Some(body))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Recorder};
    use crate::secrets::MemoryStore;

    const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
    const TEST: &str = "ydtest_0123456789abcdefghijk";
    const DEV: &str = "https://dev.example.test";
    const LIVE: &str = "https://yohaneowo.com";
    const LOCAL: &str = "http://127.0.0.1:47801";
    const MEMBER: &str = "u-123";
    const ITEM: &str = "0123456789abcdef0123456789abcdef";
    const SOURCE: &str = "fedcba9876543210fedcba9876543210";
    const PLAN: &str = "aaaabbbbccccddddeeeeffff00001111";
    const KEY: &str = "abcdefghijABCDEFGHIJ0123456789-_abcdefghij";
    const URL: &str = "https://jellyfin.yohaneowo.com/Videos/0123456789abcdef0123456789abcdef/stream.mkv?Static=true&MediaSourceId=fedcba9876543210fedcba9876543210&ApiKey=SECRETAPIKEY&yo=SECRETLINK";

    fn store(base: &str, token: &str) -> MemoryStore {
        let s = MemoryStore::default();
        site::store_token(&s, base, token).unwrap();
        s
    }

    fn client_for(http: Arc<Recorder>, base: &str, token: &str) -> TheaterClient {
        TheaterClient::new(http, &store(base, token), base, MEMBER, Some("set-1")).unwrap()
    }

    fn client(http: Arc<Recorder>) -> TheaterClient {
        client_for(http, DEV, TOKEN)
    }

    fn plan_json() -> Value {
        json!({"planId": PLAN, "memberId": MEMBER, "url": URL, "mediaKey": format!("{KEY}k"), "cookieName": "yo_media_d",
               "size": 123456789u64, "container": "mkv", "runtimeSeconds": 1420.5, "grantExpiresAt": "2026-12-12T10:15:00Z",
               "linkExpiresAt": "2026-12-12T16:00:00Z", "renewEverySeconds": 300, "charged": true})
    }

    fn item_json(id: &str) -> Value {
        json!({"id": id, "type": "Episode", "name": "第 3 集", "seriesName": "某劇", "season": 1, "episode": 3, "runtimeSeconds": 1420.5,
               "sources": [{"id": SOURCE, "container": "mkv", "label": "1080p HEVC", "size": 123456789u64}],
               "lock": {"locked": false, "class": "charge", "status": "active", "price": 50, "refund": 12, "holderId": "h-1", "unlockedAt": "2026-12-01T00:00:00Z", "purchaseNo": 1},
               "appWatched": false, "confirm": {"holderId": "h-1", "unlockedAt": "2026-12-01T00:00:00Z", "purchaseNo": 1, "class": "charge"}})
    }

    fn header<'a>(r: &'a Request, name: &str) -> Option<&'a str> {
        r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn err_of(r: Result<impl std::fmt::Debug>) -> TheaterError {
        theater_error_of(&r.unwrap_err()).expect("a TheaterError")
    }

    #[test]
    fn d2_the_media_key_fixture_is_43_characters() {
        assert_eq!(format!("{KEY}k").len(), 43);
        assert!(media_key_ok(&format!("{KEY}k")));
    }

    /// D6: the website's pages the app opens in the browser.
    #[test]
    fn d6_site_pages() {
        assert_eq!(site_page("https://yohaneowo.com/", "Series", Some(ITEM)), format!("https://yohaneowo.com/theaterhub/series/{ITEM}"));
        assert_eq!(site_page(DEV, "Movie", Some(ITEM)), format!("{DEV}/theaterhub/library/{ITEM}"));
        assert_eq!(site_page(DEV, "", None), format!("{DEV}/theaterhub"));
    }

    /// §7.6: 16 hex characters, one per member and site.
    #[test]
    fn d4_member_key_is_16_hex_per_member_and_site() {
        let a = member_key("https://dev.example.test:443", "member-a");
        assert!(a.len() == 16 && a.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{a}");
        assert_eq!(a, member_key("https://dev.example.test:443", "member-a"));
        assert_ne!(a, member_key("https://dev.example.test:443", "member-b"));
        assert_ne!(a, member_key("https://yohaneowo.com:443", "member-a"));
    }

    #[test]
    fn d2_requests_have_the_documented_shape() {
        let http = Arc::new(Recorder::new(|r| {
            if r.url.ends_with("/status") {
                json_response(200, json!({"memberId": MEMBER, "gate": "ready", "jellyfin": "ok"}))
            } else if r.url.contains("/plans/") && r.url.ends_with("/end") {
                json_response(204, Value::Null)
            } else if r.url.contains("/renew") {
                json_response(200, json!({"grantExpiresAt": "2026-12-12T10:30:00Z"}))
            } else if r.url.ends_with("/plans") {
                json_response(200, plan_json())
            } else if r.url.contains("/search") {
                json_response(200, json!({"items": []}))
            } else if r.url.contains("/items/") {
                json_response(200, json!({"item": item_json(ITEM)}))
            } else {
                json_response(200, json!({"matches": []}))
            }
        }));
        let c = client(http.clone());
        assert_eq!(c.status().unwrap(), Status { member_id: MEMBER.into(), gate: "ready".into(), jellyfin: "ok".into() });
        c.lookup_show(1234, 1, 3).unwrap();
        c.lookup_movie(99).unwrap();
        c.search("進擊 的&巨人").unwrap();
        c.item(&ITEM.to_ascii_uppercase()).unwrap();
        c.plan("req-1", ITEM, SOURCE, None).unwrap();
        c.plan("req-2", ITEM, SOURCE, Some(&Ack { holder_id: "h-1".into(), unlocked_at: "2026-12-01T00:00:00Z".into(), purchase_no: 2 })).unwrap();
        assert_eq!(c.renew(PLAN, Some(Played { seq: 3, total: 612.5 })).unwrap(), "2026-12-12T10:30:00Z");
        c.renew(PLAN, None).unwrap();
        c.end(PLAN, Some(Played { seq: 4, total: 700.0 })).unwrap();

        let reqs = http.requests();
        let base = "https://dev.example.test/api/desktop/theater";
        let urls: Vec<&str> = reqs.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                format!("{base}/status"),
                format!("{base}/lookup?type=show&tmdbId=1234&season=1&episode=3"),
                format!("{base}/lookup?type=movie&tmdbId=99"),
                format!("{base}/search?q=%E9%80%B2%E6%93%8A+%E7%9A%84%26%E5%B7%A8%E4%BA%BA"),
                format!("{base}/items/{ITEM}"),
                format!("{base}/plans"),
                format!("{base}/plans"),
                format!("{base}/plans/{PLAN}/renew"),
                format!("{base}/plans/{PLAN}/renew"),
                format!("{base}/plans/{PLAN}/end"),
            ]
        );
        for r in &reqs {
            assert_eq!(header(r, "Authorization"), Some(format!("Bearer {TOKEN}").as_str()));
            assert_eq!(header(r, "User-Agent"), Some(USER_AGENT));
            assert_eq!(header(r, "Accept"), Some("application/json"));
            assert_eq!(header(r, "Content-Type").is_some(), r.body.is_some());
        }
        let gets: Vec<_> = reqs[..5].iter().map(|r| (r.method, r.body.is_none())).collect();
        assert!(gets.iter().all(|&(m, none)| m == Method::Get && none));
        assert_eq!(reqs[5].body, Some(json!({"requestId": "req-1", "itemId": ITEM, "mediaSourceId": SOURCE, "expectedMemberId": MEMBER})));
        assert_eq!(
            reqs[6].body,
            Some(json!({"requestId": "req-2", "itemId": ITEM, "mediaSourceId": SOURCE, "expectedMemberId": MEMBER,
                        "ack": {"holderId": "h-1", "unlockedAt": "2026-12-01T00:00:00Z", "purchaseNo": 2}}))
        );
        assert_eq!(reqs[7].body, Some(json!({"expectedMemberId": MEMBER, "played": {"seq": 3, "total": 612.5}})));
        assert_eq!(reqs[8].body, Some(json!({"expectedMemberId": MEMBER})));
        assert_eq!(reqs[9].body, Some(json!({"expectedMemberId": MEMBER, "played": {"seq": 4, "total": 700.0}})));
        assert!(reqs[5..].iter().all(|r| r.method == Method::Post));
    }

    #[test]
    fn d2_bad_ids_are_refused_before_anything_is_sent() {
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({}))));
        let c = client(http.clone());
        assert_eq!(err_of(c.item("../status")), TheaterError::BadRequest);
        assert_eq!(err_of(c.plan("r", "x", SOURCE, None)), TheaterError::BadRequest);
        assert_eq!(err_of(c.plan("r", ITEM, &format!("{SOURCE}0"), None)), TheaterError::BadRequest);
        assert_eq!(err_of(c.renew("../../x", None)), TheaterError::BadRequest);
        assert_eq!(err_of(c.end("zz", None)), TheaterError::BadRequest);
        // issue #52: an ack's number outside 1..=2³¹−1 is never sent
        for n in [0, PURCHASE_NO_MAX + 1, u32::MAX] {
            assert_eq!(err_of(c.plan("r", ITEM, SOURCE, Some(&Ack { holder_id: "h-1".into(), unlocked_at: "t".into(), purchase_no: n }))), TheaterError::BadRequest);
        }
        assert!(c.search("").is_err());
        assert!(c.search(&"字".repeat(101)).is_err());
        assert_eq!(http.requests().len(), 0);
    }

    #[test]
    fn d2_the_token_goes_to_the_configured_site_only() {
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({"memberId": MEMBER, "gate": "ready", "jellyfin": "ok"}))));
        // the live site and dev each get their own token, at their own origin
        client_for(http.clone(), LIVE, TOKEN).status().unwrap();
        assert!(http.requests()[0].url.starts_with("https://yohaneowo.com/api/desktop/theater/"));

        // a site without a theater, a token kept for another site, no member: nothing is made, nothing sent
        let s = store("https://example.com", TOKEN);
        assert!(crate::member::is_not_member(&TheaterClient::new(http.clone(), &s, "https://example.com", MEMBER, None).unwrap_err()));
        let s = store(LIVE, TOKEN);
        assert!(crate::member::is_not_member(&TheaterClient::new(http.clone(), &s, DEV, MEMBER, None).unwrap_err()));
        let s = store(DEV, TOKEN);
        assert!(crate::member::is_not_member(&TheaterClient::new(http.clone(), &s, DEV, " ", None).unwrap_err()));
        assert!(TheaterClient::new(http.clone(), &s, "http://dev.example.test", MEMBER, None).is_err());
        assert_eq!(http.requests().len(), 1);

        // plain http: this machine, with a test token only — debug builds only (review M1)
        if cfg!(debug_assertions) {
            let local = client_for(http.clone(), LOCAL, TEST);
            local.status().unwrap();
            let r = http.requests().pop().unwrap();
            assert_eq!(r.url, "http://127.0.0.1:47801/api/desktop/theater/status");
            assert_eq!(header(&r, "Authorization"), Some(format!("Bearer {TEST}").as_str()));
        } else {
            assert!(TheaterClient::new(http.clone(), &store(LOCAL, TEST), LOCAL, MEMBER, None).is_err());
        }
        // a website token is never kept for a local test site, so none can be sent there
        let s = MemoryStore::default();
        s.set(&site::token_key(LOCAL), TOKEN).unwrap();
        assert!(TheaterClient::new(http.clone(), &s, LOCAL, MEMBER, None).is_err());
        assert_eq!(http.requests().len(), if cfg!(debug_assertions) { 2 } else { 1 });
    }

    /// Review M1: the local test site's media origin and cookie exist in
    /// debug builds (tests, `tauri dev`) only. A release build (no debug
    /// assertions, as the workspace's release profile is: gate.rs checks it)
    /// has no theater for a local test server and takes no media URL but the
    /// edge's. `cargo test --release` runs this with the release answer.
    #[test]
    fn m1_the_local_test_media_exception_is_in_debug_builds_only() {
        let local_media = url::Url::parse("http://127.0.0.1:47802/Videos/0123456789abcdef0123456789abcdef/stream").unwrap();
        assert_eq!(local_test_media_ok(&local_media), cfg!(debug_assertions));
        assert_eq!(media_url_ok(local_media.as_str(), true), cfg!(debug_assertions));
        assert_eq!(cookie_name_for(LOCAL), cfg!(debug_assertions).then_some("yo_media_l"));
        assert_eq!(TheaterClient::new(Arc::new(Recorder::new(|_| json_response(200, json!({})))), &store(LOCAL, TEST), LOCAL, MEMBER, None).is_ok(), cfg!(debug_assertions));
        // the edge is the edge in either build; a local site never takes it
        assert!(media_url_ok(URL, false));
        assert!(!media_url_ok(URL, true));
    }

    #[test]
    fn d2_redirects_are_errors_and_never_followed() {
        for status in [301, 302, 303, 307, 308] {
            let http = Arc::new(Recorder::new(move |_| Response {
                status,
                headers: vec![("Location".into(), "https://evil.example/api/desktop/theater/status".into())],
                body: String::new(),
            }));
            let c = client(http.clone());
            assert_eq!(err_of(c.status()), TheaterError::Blocked);
            assert_eq!(err_of(c.plan("r", ITEM, SOURCE, None)), TheaterError::Blocked);
            assert_eq!(http.requests().len(), 2, "one request each, the Location is not visited");
            assert!(http.requests().iter().all(|r| r.url.starts_with("https://dev.example.test/")));
        }
    }

    #[test]
    fn d2_every_wrong_plan_field_drops_the_whole_answer() {
        let mut cases: Vec<(&str, Value)> = vec![
            ("memberId", json!("u-999")),
            ("memberId", Value::Null),
            ("url", json!(URL.replace("https://", "http://"))),
            ("url", json!(URL.replace("jellyfin.yohaneowo.com", "jellyfin.yohaneowo.com.evil.example"))),
            ("url", json!(URL.replace("jellyfin.yohaneowo.com", "other.yohaneowo.com"))),
            ("url", json!(URL.replace("jellyfin.yohaneowo.com", "user:pw@jellyfin.yohaneowo.com"))),
            ("url", json!(URL.replace("jellyfin.yohaneowo.com", "jellyfin.yohaneowo.com:8443"))),
            ("url", json!(URL.replace("/stream.mkv", "/master.m3u8"))),
            ("url", json!(URL.replace("/Videos/", "/Items/"))),
            ("url", json!(URL.replace("/stream.mkv", "/stream.mkv/../../System/Info"))),
            ("url", json!(format!("{URL}#frag"))),
            ("url", json!("http://127.0.0.1:9/Videos/0123456789abcdef0123456789abcdef/stream")),
            ("url", Value::Null),
            ("cookieName", json!("yo_media_p")),
            ("cookieName", json!("yo_media_l")),
            ("cookieName", Value::Null),
            ("mediaKey", json!(KEY)),
            ("mediaKey", json!(format!("{KEY}k=").replace("k=", "+"))),
            ("mediaKey", json!(format!("{KEY}kk"))),
            ("mediaKey", Value::Null),
            ("planId", json!("not-an-id")),
            ("size", json!(0)),
            ("size", json!(-5)),
        ];
        cases.push(("size", Value::Null));
        for (field, value) in cases {
            let mut body = plan_json();
            body[field] = value.clone();
            let answer = body.clone();
            let http = Arc::new(Recorder::new(move |_| json_response(200, answer.clone())));
            let e = client(http).plan("r", ITEM, SOURCE, None).unwrap_err();
            assert_eq!(theater_error_of(&e), Some(TheaterError::BadPlan), "{field} = {value}");
            // nothing of the answer travels with the error
            let shown = format!("{e} {e:?} {e:#}");
            for secret in ["SECRETAPIKEY", "SECRETLINK", KEY, "jellyfin", "u-999"] {
                assert!(!shown.contains(secret), "{field}: {shown}");
            }
        }
        // the right one passes; an explicit :443 is the same edge
        let mut ok = plan_json();
        ok["url"] = json!(URL.replace("jellyfin.yohaneowo.com", "jellyfin.yohaneowo.com:443"));
        let answer = ok.clone();
        let http = Arc::new(Recorder::new(move |_| json_response(200, answer.clone())));
        let p = client(http).plan("r", ITEM, SOURCE, None).unwrap();
        assert_eq!((p.plan_id.as_str(), p.size, p.charged, p.renew_every_seconds), (PLAN, 123456789, true, 300));
        assert_eq!(p.cookie(), format!("yo_media_d={KEY}k"));
    }

    #[test]
    fn d2_cookie_names_follow_the_site() {
        assert_eq!(cookie_name_for(LIVE), Some("yo_media_p"));
        assert_eq!(cookie_name_for("https://yohaneowo.com/"), Some("yo_media_p"));
        assert_eq!(cookie_name_for(DEV), Some("yo_media_d"));
        assert_eq!(cookie_name_for(LOCAL), cfg!(debug_assertions).then_some("yo_media_l"));
        assert_eq!(cookie_name_for("https://yohaneowo.com.evil.example"), None);
        assert_eq!(cookie_name_for("https://yohaneowo.com:8443"), None);

        let mut live = plan_json();
        live["cookieName"] = json!("yo_media_p");
        let answer = live.clone();
        let http = Arc::new(Recorder::new(move |_| json_response(200, answer.clone())));
        assert!(client_for(http.clone(), LIVE, TOKEN).plan("r", ITEM, SOURCE, None).is_ok());
        assert_eq!(err_of(client(http).plan("r", ITEM, SOURCE, None)), TheaterError::BadPlan);
    }

    #[test]
    #[cfg(debug_assertions)]
    fn d2_a_local_test_site_takes_only_its_own_stand_in_media_url() {
        let mut local = plan_json();
        local["cookieName"] = json!("yo_media_l");
        local["url"] = json!("http://127.0.0.1:47802/Videos/0123456789abcdef0123456789abcdef/stream?Static=true&yo=x");
        let answer = local.clone();
        let http = Arc::new(Recorder::new(move |_| json_response(200, answer.clone())));
        let p = client_for(http, LOCAL, TEST).plan("r", ITEM, SOURCE, None).unwrap();
        assert!(p.url().starts_with("http://127.0.0.1:47802/"));

        for url in [
            URL,
            "http://localhost:47802/Videos/0123456789abcdef0123456789abcdef/stream",
            "http://[::1]:47802/Videos/0123456789abcdef0123456789abcdef/stream",
            "http://192.168.1.2:47802/Videos/0123456789abcdef0123456789abcdef/stream",
        ] {
            let mut b = local.clone();
            b["url"] = json!(url);
            let http = Arc::new(Recorder::new(move |_| json_response(200, b.clone())));
            assert_eq!(err_of(client_for(http, LOCAL, TEST).plan("r", ITEM, SOURCE, None)), TheaterError::BadPlan, "{url}");
        }
    }

    #[test]
    fn d2_a_plan_never_prints_its_url_or_key() {
        let answer = plan_json();
        let http = Arc::new(Recorder::new(move |_| json_response(200, answer.clone())));
        let p = client(http).plan("r", ITEM, SOURCE, None).unwrap();
        let shown = format!("{p:?} {p:#?}");
        for secret in ["SECRETAPIKEY", "SECRETLINK", KEY, "Videos"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains(PLAN));
        assert!(!format!("{:?}", client(Arc::new(Recorder::new(|_| json_response(200, json!({})))))).contains(TOKEN));
    }

    #[test]
    fn d2_refusals_map_to_fixed_codes() {
        let cases: Vec<(u16, Value, TheaterError)> = vec![
            (400, json!({"error": "badRequest"}), TheaterError::BadRequest),
            (401, json!({"error": "unauthorized"}), TheaterError::Unauthorized),
            (402, json!({"error": "locked"}), TheaterError::Locked),
            (403, json!({"error": "identityMismatch"}), TheaterError::IdentityMismatch),
            (403, json!({"error": "notMember"}), TheaterError::NotMember),
            (403, json!({"error": "linkDiscord"}), TheaterError::LinkDiscord),
            (403, json!({"error": "reauthorize"}), TheaterError::Reauthorize),
            (403, json!({"error": "linkTrakt"}), TheaterError::LinkTrakt),
            (404, json!({"error": "notFound"}), TheaterError::NotFound),
            (404, json!({"error": "unknownPlan"}), TheaterError::UnknownPlan),
            (409, json!({"error": "tooManyPlans"}), TheaterError::TooManyPlans),
            (409, json!({"error": "requestIdReused"}), TheaterError::RequestIdReused),
            (409, json!({"error": "planPending"}), TheaterError::PlanPending),
            (409, json!({"error": "convertFirst"}), TheaterError::ConvertFirst),
            (409, json!({"error": "notListed"}), TheaterError::NotListed),
            (409, json!({"error": "unsupported"}), TheaterError::Unsupported),
            (409, json!({"error": "retry"}), TheaterError::Retry),
            (409, json!({"error": "revocationPending"}), TheaterError::RevocationPending),
            (409, json!({"error": "planChanged"}), TheaterError::PlanChanged),
            (409, json!({"error": "syncPending"}), TheaterError::SyncPending),
            (409, json!({"error": "openWebsite"}), TheaterError::OpenWebsite),
            (413, json!({"error": "tooLarge"}), TheaterError::TooLarge),
            (429, json!({"error": "tooManyRequests"}), TheaterError::RateLimited),
            (502, json!({"error": "upstream"}), TheaterError::Upstream),
            (502, json!({"error": "badGateway"}), TheaterError::Upstream),
            (504, json!({"error": "gatewayTimeout"}), TheaterError::Upstream),
            (504, Value::Null, TheaterError::Upstream),
            (503, json!({"error": "unavailable"}), TheaterError::Unavailable),
            (503, json!({"error": "busy"}), TheaterError::Busy),
            (503, json!({"error": "notConfigured"}), TheaterError::NotConfigured),
            (503, json!({"error": "disabled"}), TheaterError::Disabled),
            // a name the API does not document, or one at the wrong status: the status decides
            (409, json!({"error": "somethingNew"}), TheaterError::Http),
            (403, json!({"error": "locked"}), TheaterError::Http),
            (503, json!({"error": "<script>"}), TheaterError::Unavailable),
            // 409 confirmRequired without the purchase it names: unreadable
            (409, json!({"error": "confirmRequired"}), TheaterError::BadAnswer),
            // issue #52: … or without its number, or a number out of range, or not a charge
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "class": "charge"}), TheaterError::BadAnswer),
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 0, "class": "charge"}), TheaterError::BadAnswer),
            (
                409,
                json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 2147483648u64, "class": "charge"}),
                TheaterError::BadAnswer,
            ),
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 1.5, "class": "charge"}), TheaterError::BadAnswer),
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": "2", "class": "charge"}), TheaterError::BadAnswer),
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 2}), TheaterError::BadAnswer),
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 2, "class": "settled"}), TheaterError::BadAnswer),
            // review of 941c87ef, level 3 #1: the class as it came, one space more on either side is not charge
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 2, "class": " charge"}), TheaterError::BadAnswer),
            (409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 2, "class": "charge "}), TheaterError::BadAnswer),
            (500, json!({"error": "boom"}), TheaterError::Http),
        ];
        for (status, body, want) in cases {
            let b = body.clone();
            let http = Arc::new(Recorder::new(move |_| json_response(status, b.clone())));
            let e = client(http).plan("r", ITEM, SOURCE, None).unwrap_err();
            let got = theater_error_of(&e).unwrap();
            assert_eq!(got, want, "{status} {body}");
            assert!(e.to_string().contains(want.code()));
            assert!(!e.to_string().contains("<script>"));
        }
        // not the API's {error}: the route is not there yet (Next.js 404), or a plain error page
        let page = |status: u16| move |_: &Request| Response { status, headers: vec![], body: "<!DOCTYPE html><html>404</html>".into() };
        assert_eq!(err_of(client(Arc::new(Recorder::new(page(404)))).status()), TheaterError::NotDeployed);
        assert_eq!(err_of(client(Arc::new(Recorder::new(page(503)))).status()), TheaterError::Unavailable);
        assert_eq!(err_of(client(Arc::new(Recorder::new(page(401)))).status()), TheaterError::Unauthorized);
        assert_eq!(err_of(client(Arc::new(Recorder::new(page(500)))).status()), TheaterError::Http);
        assert_eq!(err_of(client(Arc::new(Recorder::new(page(200)))).status()), TheaterError::BadAnswer);
        // the network's own words stay out
        struct Down;
        impl Http for Down {
            fn send(&self, _: &Request) -> Result<Response> {
                anyhow::bail!("connect 10.0.0.5:443 refused")
            }
        }
        let c = TheaterClient::new(Arc::new(Down), &store(DEV, TOKEN), DEV, MEMBER, None).unwrap();
        let e = c.status().unwrap_err();
        assert_eq!(theater_error_of(&e), Some(TheaterError::Network));
        assert!(!format!("{e:#}").contains("10.0.0.5"));
        assert!(TheaterError::Network.is_transient() && TheaterError::Unavailable.is_transient() && !TheaterError::PlanChanged.is_transient());
        assert!(TheaterError::Upstream.is_transient());
    }

    #[test]
    fn d2_confirm_required_is_theater_confirm_required_with_its_purchase() {
        let http = Arc::new(Recorder::new(|_| {
            json_response(409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 2, "class": "charge"}))
        }));
        let e = client(http).plan("r", ITEM, SOURCE, Some(&Ack { holder_id: "h-1".into(), unlocked_at: "x".into(), purchase_no: 1 })).unwrap_err();
        let got = theater_error_of(&e).unwrap();
        assert_eq!(got.code(), "theater-confirm-required");
        assert_eq!(got, TheaterError::ConfirmRequired(Confirm { holder_id: "h-2".into(), unlocked_at: "2026-12-10T00:00:00Z".into(), purchase_no: 2, class: "charge".into() }));
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            json!({"kind": "confirm_required", "holderId": "h-2", "unlockedAt": "2026-12-10T00:00:00Z", "purchaseNo": 2, "class": "charge"})
        );
    }

    #[test]
    fn d2_status_for_another_member_is_an_identity_mismatch() {
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({"memberId": "u-999", "gate": "ready", "jellyfin": "ok"}))));
        assert_eq!(err_of(client(http).status()), TheaterError::IdentityMismatch);
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({"memberId": MEMBER, "gate": "maybe", "jellyfin": "ok"}))));
        assert_eq!(err_of(client(http).status()), TheaterError::BadAnswer);
        let http = Arc::new(Recorder::new(|_| json_response(200, json!({"memberId": MEMBER, "gate": "linkDiscord", "jellyfin": "openWebsite"}))));
        let s = client(http).status().unwrap();
        assert_eq!((s.gate.as_str(), s.jellyfin.as_str()), ("linkDiscord", "openWebsite"));
    }

    #[test]
    fn d2_items_are_read_strictly() {
        let good = parse_item(&item_json(ITEM)).unwrap();
        assert_eq!(good.lock.class, "charge");
        assert_eq!(good.sources[0].size, 123456789);
        assert_eq!(good.confirm.as_ref().unwrap().holder_id, "h-1");
        assert!(parse_item(&item_json("../x")).is_none());
        let mut series = item_json(ITEM);
        series["type"] = json!("Series");
        assert!(parse_item(&series).is_none());
        let mut odd = item_json(&ITEM.to_ascii_uppercase());
        odd["lock"]["class"] = json!("brandNew");
        odd["confirm"] = Value::Null;
        odd["sources"] = json!([{"id": "x", "size": 1}, {"id": SOURCE, "size": 0}, {"id": SOURCE, "size": 5}]);
        let odd = parse_item(&odd).unwrap();
        assert_eq!(odd.id, ITEM);
        assert_eq!(odd.lock.class, "unknown");
        assert_eq!(odd.confirm, None);
        assert_eq!(odd.sources.len(), 1);
        // a missing lock never reads as unlocked
        let mut bare = item_json(ITEM);
        bare.as_object_mut().unwrap().remove("lock");
        assert!(parse_item(&bare).unwrap().lock.locked);

        let d = parse_detail(&json!({"series": {"id": ITEM, "name": "某劇"}, "seasons": [{"id": SOURCE, "number": 1, "episodes": [item_json(ITEM), item_json("bad")]}]})).unwrap();
        match d {
            Detail::Series { series_name, seasons, .. } => {
                assert_eq!(series_name, "某劇");
                assert_eq!(seasons[0].episodes.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse_detail(&json!({"item": item_json(ITEM)})).unwrap(), Detail::Item { .. }));
        assert!(parse_detail(&json!({"item": item_json("bad")})).is_err());
        assert!(parse_detail(&json!({})).is_err());
        let shown = serde_json::to_value(parse_item(&item_json(ITEM)).unwrap()).unwrap();
        assert_eq!(shown["type"], "Episode");
        assert_eq!(shown["appWatched"], false);
        assert_eq!(shown["lock"]["holderId"], "h-1");
        assert_eq!(shown["lock"]["purchaseNo"], 1);
        assert_eq!(shown["confirm"]["purchaseNo"], 1);
        assert_eq!(shown["blocked"], false);
    }

    /// Issue #52 (design v3 2.3 point 1): 1..=2³¹−1, a JSON integer.
    #[test]
    fn n52_purchase_numbers_are_whole_numbers_in_range() {
        for (v, want) in [(json!(1), Some(1)), (json!(2147483647u64), Some(PURCHASE_NO_MAX)), (json!(37), Some(37))] {
            assert_eq!(purchase_no_of(&v), want, "{v}");
        }
        for v in [json!(0), json!(-1), json!(2147483648u64), json!(4294967296u64), json!(1.5), json!(1.0), json!("1"), Value::Null, json!(true), json!([1]), json!({"n": 1})] {
            assert_eq!(purchase_no_of(&v), None, "{v}");
        }
    }

    /// An item with `lock` and `confirm` changed by `f`.
    fn item_with(f: impl FnOnce(&mut Value)) -> Value {
        let mut v = item_json(ITEM);
        f(&mut v);
        v
    }

    /// Issue #52, review v2 second level 2: what the item's purchase must
    /// look like to play — each bad shape is `blocked`, never dropped and
    /// never playable; read as one item, in a lookup list and in a season.
    fn n52_bad_shapes() -> Vec<(&'static str, Value)> {
        let set = |path: &'static [&'static str], value: Value| {
            item_with(move |v| {
                let mut at = &mut *v;
                for k in &path[..path.len() - 1] {
                    at = &mut at[*k];
                }
                at[path[path.len() - 1]] = value;
            })
        };
        let drop_field = |obj: &'static str, field: &'static str| {
            item_with(move |v| {
                v[obj].as_object_mut().unwrap().remove(field);
            })
        };
        vec![
            ("confirm without purchaseNo", drop_field("confirm", "purchaseNo")),
            ("confirm purchaseNo 0", set(&["confirm", "purchaseNo"], json!(0))),
            ("confirm purchaseNo 2147483648", set(&["confirm", "purchaseNo"], json!(2147483648u64))),
            ("confirm purchaseNo 1.5", set(&["confirm", "purchaseNo"], json!(1.5))),
            ("confirm purchaseNo string", set(&["confirm", "purchaseNo"], json!("1"))),
            ("confirm purchaseNo null", set(&["confirm", "purchaseNo"], Value::Null)),
            ("confirm without class", drop_field("confirm", "class")),
            ("confirm class settled", set(&["confirm", "class"], json!("settled"))),
            ("confirm class unknown", set(&["confirm", "class"], json!("brandNew"))),
            // review of 941c87ef, level 3 #1: the class as it came, never trimmed (one side one space more)
            ("confirm class ' charge'", set(&["confirm", "class"], json!(" charge"))),
            ("confirm class 'charge '", set(&["confirm", "class"], json!("charge "))),
            ("lock class 'charge ' with its reminder", set(&["lock", "class"], json!("charge "))),
            ("lock class ' charge' with its reminder", set(&["lock", "class"], json!(" charge"))),
            ("confirm without holderId", drop_field("confirm", "holderId")),
            ("confirm without unlockedAt", drop_field("confirm", "unlockedAt")),
            ("confirm a string", set(&["confirm"], json!("h-1"))),
            ("confirm a number", set(&["confirm"], json!(1))),
            ("confirm an array", set(&["confirm"], json!([]))),
            ("confirm true", set(&["confirm"], json!(true))),
            ("confirm an empty object", set(&["confirm"], json!({}))),
            ("confirm another holder", set(&["confirm", "holderId"], json!("h-2"))),
            ("confirm another time", set(&["confirm", "unlockedAt"], json!("2026-12-01T00:00:01Z"))),
            ("confirm another number", set(&["confirm", "purchaseNo"], json!(2))),
            ("confirm the same time written differently", set(&["confirm", "unlockedAt"], json!("2026-12-01T00:00:00+00:00"))),
            ("confirm on a settled lock", set(&["lock", "class"], json!("settled"))),
            ("confirm on a special lock", set(&["lock", "class"], json!("special"))),
            // a site before #52: the lock has no number (reminder or not: the same second's old registration may give none)
            (
                "charge lock without purchaseNo, no reminder",
                item_with(|v| {
                    v["lock"].as_object_mut().unwrap().remove("purchaseNo");
                    v["confirm"] = Value::Null;
                }),
            ),
            (
                "charge lock without purchaseNo, an old reminder",
                item_with(|v| {
                    v["lock"].as_object_mut().unwrap().remove("purchaseNo");
                    v["confirm"].as_object_mut().unwrap().remove("purchaseNo");
                }),
            ),
            (
                "charge lock purchaseNo null, no reminder",
                item_with(|v| {
                    v["lock"]["purchaseNo"] = Value::Null;
                    v["confirm"] = Value::Null;
                }),
            ),
            (
                "charge lock purchaseNo 0, no reminder",
                item_with(|v| {
                    v["lock"]["purchaseNo"] = json!(0);
                    v["confirm"] = Value::Null;
                }),
            ),
            (
                "charge lock without holderId, no reminder",
                item_with(|v| {
                    v["lock"].as_object_mut().unwrap().remove("holderId");
                    v["confirm"] = Value::Null;
                }),
            ),
            (
                "charge lock without unlockedAt, no reminder",
                item_with(|v| {
                    v["lock"]["unlockedAt"] = Value::Null;
                    v["confirm"] = Value::Null;
                }),
            ),
            (
                "charge lock purchaseNo 2147483648, matching reminder",
                item_with(|v| {
                    v["lock"]["purchaseNo"] = json!(2147483648u64);
                    v["confirm"]["purchaseNo"] = json!(2147483648u64);
                }),
            ),
            // a settled lock plays without a reminder, but a number that is there must read
            (
                "settled lock purchaseNo a string",
                item_with(|v| {
                    v["lock"]["class"] = json!("settled");
                    v["lock"]["purchaseNo"] = json!("x");
                    v["confirm"] = Value::Null;
                }),
            ),
            (
                "settled lock holderId a number",
                item_with(|v| {
                    v["lock"]["class"] = json!("settled");
                    v["lock"]["holderId"] = json!(5);
                    v["confirm"] = Value::Null;
                }),
            ),
        ]
    }

    /// The shapes that do play (or are not the app's to stop).
    fn n52_good_shapes() -> Vec<(&'static str, Value, bool)> {
        vec![
            ("charge with its reminder", item_json(ITEM), true),
            ("charge already registered", item_with(|v| v["confirm"] = Value::Null), false),
            (
                "charge already registered, confirm absent",
                item_with(|v| {
                    v.as_object_mut().unwrap().remove("confirm");
                }),
                false,
            ),
            (
                "charge at purchase 2147483647",
                item_with(|v| {
                    v["lock"]["purchaseNo"] = json!(2147483647u64);
                    v["confirm"]["purchaseNo"] = json!(2147483647u64);
                }),
                true,
            ),
            (
                "settled from a site before #52",
                item_with(|v| {
                    v["lock"]["class"] = json!("settled");
                    v["lock"].as_object_mut().unwrap().remove("purchaseNo");
                    v["confirm"] = Value::Null;
                }),
                false,
            ),
            (
                "settled with no number",
                item_with(|v| {
                    v["lock"]["class"] = json!("settled");
                    v["lock"]["purchaseNo"] = Value::Null;
                    v["confirm"] = Value::Null;
                }),
                false,
            ),
            (
                "special with no holding",
                item_with(|v| {
                    v["lock"] =
                        json!({"locked": false, "class": "special", "status": "none", "price": null, "refund": null, "holderId": null, "unlockedAt": null, "purchaseNo": null});
                    v["confirm"] = Value::Null;
                }),
                false,
            ),
            (
                "locked, nothing held",
                item_with(|v| {
                    v["lock"] = json!({"locked": true, "class": "none", "status": "none", "price": 50, "refund": null, "holderId": null, "unlockedAt": null, "purchaseNo": null});
                    v["confirm"] = Value::Null;
                }),
                false,
            ),
        ]
    }

    #[test]
    fn n52_a_bad_purchase_blocks_the_item_and_keeps_it() {
        for (what, v) in n52_bad_shapes() {
            let item = parse_item(&v).unwrap_or_else(|| panic!("{what}: dropped"));
            assert!(item.blocked, "{what}");
            assert_eq!(item.confirm, None, "{what}: no reminder to confirm");
            // read as one item: the same, not left out
            match parse_detail(&json!({"item": v})).unwrap() {
                Detail::Item { item } => assert!(item.blocked, "{what}"),
                other => panic!("{what}: {other:?}"),
            }
        }
        for (what, v, reminder) in n52_good_shapes() {
            let item = parse_item(&v).unwrap_or_else(|| panic!("{what}: dropped"));
            assert!(!item.blocked, "{what}");
            assert_eq!(item.confirm.is_some(), reminder, "{what}");
        }
        // the time is the site's string, as it came (not trimmed, not reformatted)
        let odd_time = item_with(|v| {
            v["lock"]["unlockedAt"] = json!("2026-12-14T08:56:18");
            v["confirm"]["unlockedAt"] = json!("2026-12-14T08:56:18");
        });
        let item = parse_item(&odd_time).unwrap();
        assert!(!item.blocked);
        assert_eq!(item.confirm.unwrap().unlocked_at, "2026-12-14T08:56:18");
        let padded = item_with(|v| {
            v["lock"]["unlockedAt"] = json!(" 2026-12-01T00:00:00Z");
            v["confirm"]["unlockedAt"] = json!(" 2026-12-01T00:00:00Z");
        });
        assert!(parse_item(&padded).unwrap().blocked);
    }

    #[test]
    fn n52_lists_keep_blocked_items_in_place() {
        let bad = n52_bad_shapes();
        let good = n52_good_shapes();
        // a lookup list: every one comes back, in order, each blocked or not as above
        let matches: Vec<Value> = bad.iter().map(|(_, v)| v.clone()).chain(good.iter().map(|(_, v, _)| v.clone())).collect();
        let answer = json!({"matches": matches});
        let http = Arc::new(Recorder::new(move |_| json_response(200, answer.clone())));
        let got = client(http).lookup_show(1, 1, 3).unwrap();
        assert_eq!(got.len(), bad.len() + good.len());
        for (i, it) in got.iter().enumerate() {
            let (what, want) = if i < bad.len() { (bad[i].0, true) } else { (good[i - bad.len()].0, false) };
            assert_eq!(it.blocked, want, "{what}");
        }
        // a season of a series
        let episodes: Vec<Value> = bad.iter().map(|(_, v)| v.clone()).collect();
        match parse_detail(&json!({"series": {"id": ITEM, "name": "某劇"}, "seasons": [{"id": SOURCE, "number": 1, "episodes": episodes}]})).unwrap() {
            Detail::Series { seasons, .. } => {
                assert_eq!(seasons[0].episodes.len(), bad.len());
                assert!(seasons[0].episodes.iter().all(|e| e.blocked && e.confirm.is_none()));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Design v3 3.2, 0.1.2's two cells: a site before #52 (no number
    /// anywhere; a strict two-field `ack`) and the new site (three fields).
    /// Old site: every charge item is blocked — with a reminder, or without
    /// one (the same second's old registration) — so nothing is asked; the
    /// settled and special ones play. Should a three-field ack reach it, its
    /// strict schema answers 400. New site: charge items play after the
    /// reminder, their ack carries the number.
    #[test]
    fn n52_versions_0_1_2_against_a_site_before_52_and_the_new_site() {
        let lock = |class: &str, n: Option<u32>| {
            let mut l = json!({"locked": false, "class": class, "status": "active", "price": 50, "refund": 12, "holderId": "h-1", "unlockedAt": "2026-12-14T08:56:18"});
            if let Some(n) = n {
                l["purchaseNo"] = json!(n);
            }
            l
        };
        let item = |id: &str, lock: Value, confirm: Value| {
            let mut v = item_json(id);
            v["lock"] = lock;
            v["confirm"] = confirm;
            v
        };
        let old_confirm = json!({"holderId": "h-1", "unlockedAt": "2026-12-14T08:56:18", "class": "charge"});
        let new_confirm = json!({"holderId": "h-1", "unlockedAt": "2026-12-14T08:56:18", "purchaseNo": 2, "class": "charge"});
        // a strict site: `ack` must have exactly these keys, or 400 (planBodySchema)
        let site = |keys: &'static [&'static str], answer: Value| {
            Arc::new(Recorder::new(move |r| {
                if r.url.ends_with("/plans") {
                    let ack = r.body.as_ref().and_then(|b| b.get("ack").cloned());
                    let fits = ack.as_ref().is_none_or(|a| {
                        let mut have: Vec<&str> = a.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
                        have.sort_unstable();
                        let mut want = keys.to_vec();
                        want.sort_unstable();
                        have == want
                    });
                    return if fits { json_response(200, plan_json()) } else { json_response(400, json!({"error": "badRequest"})) };
                }
                json_response(200, answer.clone())
            }))
        };
        let ids = ["0123456789abcdef0123456789abcd01", "0123456789abcdef0123456789abcd02", "0123456789abcdef0123456789abcd03", "0123456789abcdef0123456789abcd04"];
        // a site before #52
        let old = json!({"matches": [
            item(ids[0], lock("charge", None), old_confirm.clone()),
            item(ids[1], lock("charge", None), Value::Null),
            item(ids[2], lock("settled", None), Value::Null),
            item(ids[3], json!({"locked": false, "class": "special", "status": "none", "price": null, "refund": null, "holderId": null, "unlockedAt": null}), Value::Null),
        ]});
        let http = site(&["holderId", "unlockedAt"], old);
        let c = client(http.clone());
        let got: Vec<(bool, bool)> = c.lookup_show(1, 1, 1).unwrap().iter().map(|i| (i.blocked, i.confirm.is_some())).collect();
        assert_eq!(got, vec![(true, false), (true, false), (false, false), (false, false)]);
        // no ack (settled): plays; a three-field ack reaching it: 400
        assert!(c.plan("r1", ids[2], SOURCE, None).is_ok());
        assert_eq!(
            err_of(c.plan("r2", ids[0], SOURCE, Some(&Ack { holder_id: "h-1".into(), unlocked_at: "2026-12-14T08:56:18".into(), purchase_no: 1 }))),
            TheaterError::BadRequest
        );
        // the new site
        let new = json!({"matches": [
            item(ids[0], lock("charge", Some(2)), new_confirm.clone()),
            item(ids[1], lock("charge", Some(2)), Value::Null),
            item(ids[2], lock("settled", Some(1)), Value::Null),
            item(ids[3], lock("settled", None), Value::Null),
        ]});
        let http = site(&["holderId", "purchaseNo", "unlockedAt"], new);
        let c = client(http.clone());
        let items = c.lookup_show(1, 1, 1).unwrap();
        let got: Vec<(bool, bool)> = items.iter().map(|i| (i.blocked, i.confirm.is_some())).collect();
        assert_eq!(got, vec![(false, true), (false, false), (false, false), (false, false)]);
        let confirm = items[0].confirm.clone().unwrap();
        let ack = Ack { holder_id: confirm.holder_id, unlocked_at: confirm.unlocked_at, purchase_no: confirm.purchase_no };
        assert!(c.plan("r3", ids[0], SOURCE, Some(&ack)).is_ok());
        let sent = http.requests().into_iter().rfind(|r| r.url.ends_with("/plans")).unwrap();
        assert_eq!(sent.body.unwrap()["ack"], json!({"holderId": "h-1", "unlockedAt": "2026-12-14T08:56:18", "purchaseNo": 2}));
    }

    #[test]
    fn d2_search_hits_are_series_or_movies() {
        let http = Arc::new(Recorder::new(|_| {
            json_response(
                200,
                json!({"items": [
                    {"id": ITEM, "type": "Series", "name": "某劇", "year": 2024, "tmdbId": 1234},
                    {"id": SOURCE, "type": "Movie", "name": "某片", "year": null, "tmdbId": null},
                    {"id": "bad", "type": "Series", "name": "x"},
                    {"id": PLAN, "type": "Episode", "name": "y"}
                ]}),
            )
        }));
        let hits = client(http).search("某").unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0], SearchHit { id: ITEM.into(), kind: "Series".into(), name: "某劇".into(), year: Some(2024), tmdb_id: Some(1234) });
        assert_eq!(hits[1].tmdb_id, None);
    }

    #[test]
    fn d2_request_ids_are_random_uuids() {
        let a = new_request_id();
        let b = new_request_id();
        assert_ne!(a, b);
        let re = regex::Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$").unwrap();
        assert!(re.is_match(&a) && re.is_match(&b), "{a}");
    }
}
