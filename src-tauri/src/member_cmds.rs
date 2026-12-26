//! Member mode's commands (phase 3c): login with the website's device
//! token, 追番日曆, 推薦 and 抽推薦 through admin's desktop API, and the
//! 觀看通知 queue that tells the server what the app wrote to Trakt.
//!
//! The token is the site's device token ([`anime_core::danmaku::site`]):
//! kept in Windows Credential Manager, bound to the site it was pasted for,
//! shown here only by its first characters. Nothing of it reaches the web
//! view, the database or a log. Everything here is read-only on the server
//! but 抽推薦 (the website's quota and owo rules) and 觀看通知 (display and
//! statistics only); none of it writes Trakt. Member mode failing — offline,
//! the server down, the token revoked — shows an error on the 會員 page and
//! nothing else in the app changes.
//!
//! Fix 1 (review 1, 2026-11-29):
//! * H1 — the admin a token goes to is a fixed pair for the website and its
//!   dev site; a custom admin is kept per site origin and gets the token
//!   only once a login bound it to that admin ([`anime_core::member`]).
//! * H3 — who the member is comes from `GET /me`, confirmed at login and at
//!   每 重新確認 and kept as an [`Identity`] with the id the token was saved
//!   under ([`member::token_set_key`]); the 會員 page shows the member's
//!   name. A 觀看通知 is made only when the Trakt the app wrote with is the
//!   one `/me` says is linked on the website, carries its [`Owner`], and is
//!   sent only while that very identity is the one confirmed. Whose a
//!   write's notifications are is decided the moment the write ended, in
//!   the command's own thread ([`after_live_write`]). An admin without
//!   `/me` yet (404): the page says so and nothing is queued.
//!
//! Fix 2 (review 2, 2026-11-29):
//! * H1 — one lock ([`AppState::credentials`]) around every write of a
//!   site's token with its set id and binding, and around every snapshot a
//!   request is built from ([`client_of`]): a [`MemberClient`] carries the
//!   token it was made with, never one read later. The binding names the
//!   token set it was made for ([`member::Binding`]); a token saved anew in
//!   設定 → 彈幕 drops the binding and the identity, so a custom admin gets
//!   nothing until the owner logs in again.
//! * H3 — the snapshot a live write's notifications are attributed to
//!   ([`WriteSnapshot`]: the member, the Trakt account, the token set) is
//!   taken **before the gate starts** and handed to [`after_live_write`];
//!   `/me` and every `POST /watches` of a round go out with one token set,
//!   and a round stops and holds the rest once that set (or the identity)
//!   is no longer the one of record ([`flush_now`]). The Trakt account linked
//!   on the website is matched by its fixed id (`trakt.uuid` of `/me`)
//!   alone; an admin without it ([`Notify::NoUuid`]) gets no notifications.
//!   Each event sent names its member and Trakt uuid (`expectedMemberId`,
//!   `traktUuid`).

use crate::media_cmds;
use crate::state::AppState;
use anime_core::danmaku::site;
use anime_core::db::Db;
use anime_core::gate;
use anime_core::member::watch::{self, Flush, Owner, Queue, QueueStatus};
use anime_core::member::{self, error_of, CalendarWindow, DrawFilters, MemberClient, MemberError, PickCard, PickProgress, PicksView};
use anime_core::store;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, State};

type R<T> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

macro_rules! db {
    ($s:expr) => {
        $s.db().map_err(err)?
    };
}

macro_rules! idle {
    ($db:expr) => {
        gate::ensure_idle(&$db).map_err(err)?
    };
}

/// The queue file under the data folder.
pub const QUEUE_FILE: &str = "member/watch-queue.json";
/// How often the background thread looks for due notifications.
const TICK: Duration = Duration::from_secs(60);
/// fix 3: the background sender found 立刻重送 running — look again this soon
/// (what that round did not cover, an event queued meanwhile, goes then)
const RETRY_SOON: Duration = Duration::from_secs(5);
/// 60 minutes, as the server caches its calendar.
const CALENDAR_TTL_MINUTES: i64 = 60;

/// Setting: `/me` answered 404 for this site's admin the last time it was
/// asked (`member_me_unsupported@<site origin>`): no identity, no notifications.
pub fn unsupported_key(site_origin: &str) -> String {
    format!("member_me_unsupported@{site_origin}")
}

/// The 觀看通知 queue and the thread that sends it (one per app).
pub struct Notifier {
    queue: Arc<Queue>,
    kick: Mutex<Option<Sender<()>>>,
    /// review 2 H5: `/me` requests sent so far — each takes the next number
    /// when it is sent; only the last one sent may write the identity
    me_sent: AtomicU64,
    /// fix 3 (tests only): hooks at the two points of the review's interleaving
    #[cfg(test)]
    pub probes: Mutex<Probes>,
}

/// Test probes (fix 3, review 3 High 1): called at the two points the
/// review's interleaving needs — in [`flush_now`] after the owner is taken
/// under the credentials lock and before the queue is asked `has_due`, and
/// in [`snapshot_is_current`] before the credentials lock is taken. Nothing
/// of this exists outside tests.
#[cfg(test)]
#[derive(Default)]
pub struct Probes {
    pub before_has_due: Option<Arc<dyn Fn() + Send + Sync>>,
    pub before_still_current: Option<Arc<dyn Fn() + Send + Sync>>,
    /// review 3 A2: in [`confirm_identity`], before its credential is checked and its number taken
    pub before_me_number: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Notifier {
    pub fn new(data_dir: &Path) -> Notifier {
        Notifier {
            queue: Arc::new(Queue::open(&data_dir.join(QUEUE_FILE))),
            kick: Mutex::new(None),
            me_sent: AtomicU64::new(0),
            #[cfg(test)]
            probes: Mutex::new(Probes::default()),
        }
    }

    #[cfg(test)]
    fn probe_before_has_due(&self) {
        let p = self.probes.lock().unwrap().before_has_due.clone();
        if let Some(p) = p {
            p();
        }
    }

    #[cfg(not(test))]
    #[inline]
    fn probe_before_has_due(&self) {}

    #[cfg(test)]
    fn probe_before_still_current(&self) {
        let p = self.probes.lock().unwrap().before_still_current.clone();
        if let Some(p) = p {
            p();
        }
    }

    #[cfg(not(test))]
    #[inline]
    fn probe_before_still_current(&self) {}

    #[cfg(test)]
    fn probe_before_me_number(&self) {
        let p = self.probes.lock().unwrap().before_me_number.clone();
        if let Some(p) = p {
            p();
        }
    }

    #[cfg(not(test))]
    #[inline]
    fn probe_before_me_number(&self) {}

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// Wake the thread now (a write just ended).
    pub fn kick(&self) {
        if let Some(k) = self.kick.lock().unwrap().as_ref() {
            let _ = k.send(());
        }
    }
}

// ------------------------------------------------------------ the site, its admin, its identity

/// The site saved now and its normalized origin.
pub(crate) fn site_of(db: &Db) -> anyhow::Result<(String, String)> {
    let base = site::base_or_default(db.setting(site::S_SITE_BASE)?.as_deref());
    let origin = site::origin(&base).unwrap_or_else(|| "invalid".into());
    Ok((base, origin))
}

/// The custom admin kept for this site (none for a fixed pair, where it is ignored anyway).
fn custom_admin(db: &Db, origin: &str) -> anyhow::Result<Option<String>> {
    Ok(db.setting(&member::admin_setting_key(origin))?.filter(|a| !a.trim().is_empty()))
}

/// The member client for the site saved now, or why there is none — over
/// one snapshot of the site's credential (the token, its set id, the
/// binding), taken under the credentials lock (fix 2, H1). Every request
/// of the client carries that token.
pub fn client_of(st: &AppState, db: &Db) -> anyhow::Result<MemberClient> {
    let _g = st.credentials();
    client_of_locked(st, db)
}

/// [`client_of`] for a caller already holding the credentials lock.
fn client_of_locked(st: &AppState, db: &Db) -> anyhow::Result<MemberClient> {
    let (base, origin) = site_of(db)?;
    let custom = custom_admin(db, &origin)?;
    let token_set = db.setting(&member::token_set_key(&origin))?;
    let bound = db.setting(&member::bound_setting_key(&origin))?.and_then(|s| member::Binding::parse(&s));
    MemberClient::new(st.http.clone(), st.secrets.as_ref(), &base, custom.as_deref())
        .map(|c| c.with_credential(token_set.as_deref(), bound))
        .ok_or_else(|| member::NotMember(format!("不知道 {base} 的 admin 網址：到 會員 → 進階 填上")).into())
}

/// Who `/me` said the site's token belongs to (fix 1, H3), kept as JSON in
/// the settings table. Ids and names only — never the token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub member_id: String,
    pub display_name: String,
    /// the Trakt linked on the website (its username, display only), if any
    pub member_trakt: Option<String>,
    /// the fixed id (`uuid`) of the Trakt linked on the website (fix 2, H3);
    /// None: none linked, or an admin that does not send it yet
    #[serde(default)]
    pub member_trakt_uuid: Option<String>,
    /// the local Trakt account (`trakt_account_id`, its uuid) that was found
    /// to be the one linked on the website — by uuid; None: none linked,
    /// another one, or no uuid to compare
    pub trakt_account: Option<String>,
    /// the id the token had when this was confirmed ([`member::token_set_key`])
    pub token_set: String,
    pub site_origin: String,
    /// the admin it was confirmed with
    pub admin_origin: String,
    pub device_name: Option<String>,
    pub confirmed_at: String,
}

fn identity_of(db: &Db, origin: &str) -> anyhow::Result<Option<Identity>> {
    Ok(db.setting(&member::identity_setting_key(origin))?.and_then(|j| serde_json::from_str(&j).ok()))
}

/// The identity goes, and with it every cached 追番日曆 window (3c-M5: the
/// calendar is the member's own; whoever logs in next starts without it).
fn forget_identity(db: &Db, origin: &str) -> anyhow::Result<()> {
    db.delete_setting(&member::identity_setting_key(origin))?;
    db.delete_setting(&unsupported_key(origin))?;
    db.cache_delete_prefix(CALENDAR_CACHE_PREFIX)?;
    Ok(())
}

/// Ask `/me` and keep what it says for this token (fix 1, H3) — for the
/// token set the client's snapshot was made with (fix 2): the identity is
/// kept only if that set is still the one of record when the answer comes
/// (under the credentials lock); a token saved meanwhile is nobody's until
/// `/me` is asked again. A 404 means this admin has no `/me` yet:
/// remembered as unsupported, nothing kept.
///
/// Review 2 H5: only the `/me` sent last writes — keeps, drops, or moves the
/// theater's generation on. One sent earlier whose answer comes later (the
/// same token, so the same site, admin and token set) writes nothing: the
/// website may have said someone else since.
///
/// Review 3 A2: a `/me` takes its number only while its credential (site,
/// admin, token set) is still the one of record, checked in the same hold
/// of the credentials lock; one whose credential changed since its client
/// was taken is not sent at all (it never takes the number from the
/// current credential's own `/me`). The send then follows with that client
/// and that number, and the write checks both again.
fn confirm_identity(st: &AppState, db: &Db, client: &MemberClient, origin: &str) -> anyhow::Result<Identity> {
    let token_set = client.token_set().unwrap_or_default().to_string();
    st.member.probe_before_me_number();
    let sent = {
        let _g = st.credentials();
        if !still_current_locked(st, db, client, origin)? {
            anyhow::bail!(ME_NOT_SENT);
        }
        st.member.me_sent.fetch_add(1, Ordering::SeqCst) + 1
    };
    let last = |st: &AppState| st.member.me_sent.load(Ordering::SeqCst) == sent;
    match client.me() {
        Ok(me) => {
            let _g = st.credentials();
            let local_id = store::account_id(db)?.unwrap_or_default();
            // fix 2 (H3): the same account by its fixed id alone, never by a name
            let same_account = !local_id.is_empty() && me.trakt_is(&local_id);
            let id = Identity {
                member_id: me.member_id,
                display_name: me.display_name,
                member_trakt: me.trakt.as_ref().map(|t| if t.username.is_empty() { t.slug.clone() } else { t.username.clone() }).filter(|n| !n.is_empty()),
                member_trakt_uuid: me.trakt.as_ref().map(|t| t.uuid.trim().to_string()).filter(|u| !u.is_empty()),
                trakt_account: if same_account { Some(local_id) } else { None },
                token_set,
                site_origin: origin.to_string(),
                admin_origin: client.pairing().admin_origin.clone(),
                device_name: me.device_name,
                confirmed_at: anime_core::db::now(),
            };
            // review M3: kept only for the credential it was asked with (the site, its admin, its token set);
            // review 2 H5: and only by the /me sent last
            if last(st) && still_current_locked(st, db, client, origin)? {
                // phase 3d (§7.5): `/me` confirms someone else — the theater's plays of the one before end.
                // Review H4: a first confirmation moves the generation on too (the page reads it anew)
                if !identity_of(db, origin)?.is_some_and(|before| same_member(&before, &id)) {
                    crate::theater::retire_locked(st);
                }
                db.set_setting(&member::identity_setting_key(origin), &serde_json::to_string(&id)?)?;
                db.delete_setting(&unsupported_key(origin))?;
            }
            Ok(id)
        }
        Err(e) => {
            if error_of(&e) == Some(MemberError::NotFound) {
                let _g = st.credentials();
                // review M3: a late 404 for a credential that is not the one saved now
                // (another token, admin or site since) drops nothing and stops nothing;
                // review 2 H5: nor one of a /me sent before another
                if last(st) && still_current_locked(st, db, client, origin)? {
                    // phase 3d (§7.5): nobody is confirmed any more — the theater's plays end
                    if identity_of(db, origin)?.is_some() {
                        crate::theater::retire_locked(st);
                    }
                    db.delete_setting(&member::identity_setting_key(origin))?;
                    db.set_setting(&unsupported_key(origin), "true")?;
                }
            }
            Err(e)
        }
    }
}

/// Review 3 A2: the answer of a `/me` check whose credential changed before it was sent.
pub const ME_NOT_SENT: &str = "會員的網站、管理端或 token 在這次確認送出前換了，沒有送出；重新整理會用現在的設定再確認";

/// Review M3: the credential `client` was made with is still the one saved
/// now — the same site, the same token set (a token saved since has another
/// one) and the same admin. The caller holds the credentials lock.
fn still_current_locked(st: &AppState, db: &Db, client: &MemberClient, origin: &str) -> anyhow::Result<bool> {
    let (_, origin_now) = site_of(db)?;
    if origin_now != origin {
        return Ok(false);
    }
    let set_now = db.setting(&member::token_set_key(origin))?.unwrap_or_default();
    if set_now.is_empty() || set_now != client.token_set().unwrap_or_default() {
        return Ok(false);
    }
    Ok(client_of_locked(st, db).is_ok_and(|now| now.pairing().admin_origin == client.pairing().admin_origin))
}

/// Why a 觀看通知 can or cannot be made right now (no network).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Notify {
    /// the identity is confirmed and its Trakt is the one the app writes with
    Ready,
    /// this admin has no `/me` yet
    Unsupported,
    /// not confirmed for this token and admin yet (press 重新確認)
    Unconfirmed,
    /// the website account has no Trakt linked
    NoTrakt,
    /// admin's `/me` did not send the fixed id of the Trakt linked on the
    /// website (an admin before fix 2): the accounts cannot be compared
    NoUuid,
    /// the Trakt linked on the website is not the one the app writes with
    TraktMismatch,
    /// a custom admin the token is not bound to (log in again)
    Rebind,
}

/// The identity confirmed now, if it is this token's, this admin's and its
/// Trakt is the one the app writes with: the [`Owner`] of what is queued
/// and sent now. Nothing here asks the network. Taken under the
/// credentials lock (fix 2).
pub fn current_owner(st: &AppState, db: &Db) -> anyhow::Result<Option<Owner>> {
    let _g = st.credentials();
    current_owner_locked(st, db)
}

fn current_owner_locked(st: &AppState, db: &Db) -> anyhow::Result<Option<Owner>> {
    Ok(notify_state_locked(st, db)?.and_then(|(n, id)| match (n, id) {
        (Notify::Ready, Some(id)) => {
            Some(Owner { member_id: id.member_id, trakt_account: id.trakt_account.unwrap_or_default(), site_origin: id.site_origin, admin_origin: id.admin_origin })
        }
        _ => None,
    }))
}

/// Whether the owner is a member of the website right now — phase 3b's 統計
/// page shows 「開啟 MovieHub 看完整統計」 only then (3b + 3c: before the
/// merge the page looked at the bare device token). A member: a token for
/// the site saved and, for a custom admin, bound to it, and `/me` confirmed
/// whom **this very** token belongs to with this admin ([`Identity`] of this
/// token set, admin and site). Not a member: no token; a token alone (pasted
/// in 設定 → 彈幕, or saved anew and not confirmed again); an admin without
/// `/me`; a custom admin the token is not bound to. Whether the Trakt linked
/// on the website is the app's does not matter here — that gates the 觀看通知
/// ([`Notify::Ready`]), not the membership. Nothing here asks the network;
/// the credentials lock is taken once and is released before this returns.
pub fn is_member(st: &AppState, db: &Db) -> anyhow::Result<bool> {
    let _g = st.credentials();
    Ok(confirmed_member_locked(st, db)?.is_some())
}

/// The identity `/me` confirmed for **this very** token (its token set,
/// this admin, this site) — [`is_member`]'s condition — or None. Whose a
/// cached 追番日曆 window is (3c-M5). The caller holds the credentials lock.
pub(crate) fn confirmed_member_locked(st: &AppState, db: &Db) -> anyhow::Result<Option<Identity>> {
    Ok(match notify_state_locked(st, db)? {
        Some((Notify::Ready | Notify::NoTrakt | Notify::NoUuid | Notify::TraktMismatch, Some(id))) => Some(id),
        _ => None,
    })
}

/// The same member, by the same token, with the same admin and site.
fn same_member(a: &Identity, b: &Identity) -> bool {
    a.member_id == b.member_id && a.token_set == b.token_set && a.admin_origin == b.admin_origin && a.site_origin == b.site_origin
}

/// [`Notify`] for the site saved now and the identity kept for it; None when not logged in.
fn notify_state_locked(st: &AppState, db: &Db) -> anyhow::Result<Option<(Notify, Option<Identity>)>> {
    let (_, origin) = site_of(db)?;
    let Ok(client) = client_of_locked(st, db) else { return Ok(None) };
    if client.has_site_token() && client.needs_rebind() {
        return Ok(Some((Notify::Rebind, None)));
    }
    if !client.has_token() {
        return Ok(None);
    }
    let Some(id) = identity_of(db, &origin)? else {
        let unsupported = db.flag(&unsupported_key(&origin))?;
        return Ok(Some((if unsupported { Notify::Unsupported } else { Notify::Unconfirmed }, None)));
    };
    // the identity is this very credential's: the token set the client's snapshot carries, this admin, this site
    if id.token_set != client.token_set().unwrap_or_default() || id.admin_origin != client.pairing().admin_origin || id.site_origin != origin {
        return Ok(Some((Notify::Unconfirmed, Some(id))));
    }
    if id.member_trakt.is_none() && id.member_trakt_uuid.is_none() {
        return Ok(Some((Notify::NoTrakt, Some(id))));
    }
    if id.member_trakt_uuid.is_none() {
        return Ok(Some((Notify::NoUuid, Some(id))));
    }
    let local = store::account_id(db)?.unwrap_or_default();
    match (&id.trakt_account, &id.member_trakt_uuid) {
        (Some(a), Some(u)) if !local.is_empty() && *a == local && *u == local => Ok(Some((Notify::Ready, Some(id)))),
        _ => Ok(Some((Notify::TraktMismatch, Some(id)))),
    }
}

fn notify_note(n: &Notify, id: Option<&Identity>, local_trakt: Option<&str>) -> String {
    match n {
        Notify::Ready => "觀看通知會送給網站（只用來顯示和統計）".into(),
        Notify::Unsupported => "伺服器尚未支援（admin 沒有 /me）：不送觀看通知，會員名稱也顯示不了".into(),
        Notify::Unconfirmed => "還沒向伺服器確認這把 token 是誰的：按「重新確認」；確認前不送觀看通知".into(),
        Notify::NoTrakt => "網站帳號沒有綁 Trakt：不送觀看通知".into(),
        Notify::NoUuid => "伺服器沒有回網站綁的 Trakt 帳號 ID（admin 版本太舊：/me 沒有 uuid），沒辦法確認是不是同一個帳號：不送觀看通知".into(),
        Notify::TraktMismatch => format!(
            "網站綁的 Trakt（{}）和 app 登入的 Trakt（{}）不是同一個帳號（以 Trakt 的帳號 ID 比對，名稱不算）：不送觀看通知",
            id.and_then(|i| i.member_trakt.as_deref()).unwrap_or("？"),
            local_trakt.filter(|l| !l.is_empty()).unwrap_or("沒登入")
        ),
        Notify::Rebind => member::REBIND.into(),
    }
}

// ------------------------------------------------------------ the sender

/// Start the background thread: every [`TICK`] (or when kicked) due
/// notifications are sent. Nothing runs while a write session is on (the
/// app is locked then) or without a token.
pub fn start(st: AppState) {
    let (tx, rx) = mpsc::channel();
    *st.member.kick.lock().unwrap() = Some(tx);
    std::thread::Builder::new().name("member-watches".into()).spawn(move || run(st, rx)).expect("spawn member thread");
}

fn run(st: AppState, rx: Receiver<()>) {
    let mut wait = TICK;
    loop {
        match rx.recv_timeout(wait) {
            Err(RecvTimeoutError::Disconnected) => return,
            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
        }
        // drain further kicks that arrived meanwhile
        while rx.try_recv().is_ok() {}
        wait = match flush_now(&st) {
            Ok(f) if f.stopped_on.as_deref() == Some(watch::ROUND_RUNNING) => RETRY_SOON,
            _ => TICK,
        };
    }
}

/// One round of sending, now. Nothing when nothing of the confirmed
/// identity's is due, when the app is writing to Trakt, or when there is
/// no member token. Events of another identity are held (fix 1, H3). The
/// client and the owner are one snapshot (fix 2): taken together under the
/// credentials lock, and checked against the record before each send.
///
/// Locks (fix 3): the credentials lock, and under it the queue's state
/// lock for `has_due` — the one allowed order (credentials → queue state).
/// Both are released before the round starts; a round running already
/// (立刻重送) is reported as such and left alone.
pub fn flush_now(st: &AppState) -> anyhow::Result<Flush> {
    let q = st.member.queue();
    let now = chrono::Utc::now();
    let db = st.db()?;
    let (client, owner) = {
        let _g = st.credentials();
        let owner = current_owner_locked(st, &db)?;
        st.member.probe_before_has_due();
        if !q.has_due(owner.as_ref(), now) {
            return Ok(Flush::default());
        }
        (client_of_locked(st, &db)?, owner)
    };
    if gate::sending(&db)? {
        return Ok(Flush::default());
    }
    if !client.has_token() {
        return Ok(Flush::default());
    }
    drop(db);
    flush_as(st, &client, owner.as_ref(), now, false)
}

/// One round over the snapshot `client` and `owner` were taken as (fix 2,
/// H3): before each send the record is read again under the credentials
/// lock — the same token set kept for the site, the same identity confirmed
/// — and once it differs the rest of the round is held, sent neither with
/// the old token nor with the new one.
fn flush_as(st: &AppState, client: &MemberClient, owner: Option<&Owner>, at: chrono::DateTime<chrono::Utc>, force: bool) -> anyhow::Result<Flush> {
    let still_current = || snapshot_is_current(st, client, owner);
    st.member.queue().flush_round(client, owner, at, force, &still_current)
}

/// Whether `client`'s credential snapshot and `owner` are still what is kept
/// now (no network; a database that cannot be opened counts as changed).
/// Called by the round with the queue's state lock **free** (fix 3): it
/// takes the credentials lock, which may never be waited for under the
/// queue's.
fn snapshot_is_current(st: &AppState, client: &MemberClient, owner: Option<&Owner>) -> bool {
    let Ok(db) = st.db() else { return false };
    st.member.probe_before_still_current();
    let _g = st.credentials();
    let Ok((_, origin)) = site_of(&db) else { return false };
    let set_now = db.setting(&member::token_set_key(&origin)).ok().flatten();
    set_now.as_deref() == client.token_set() && current_owner_locked(st, &db).ok().flatten().as_ref() == owner
}

/// What a live write's notifications are attributed to (fix 2, H3): the
/// identity confirmed and the token set kept when the write **started**,
/// taken as one under the credentials lock, carried through the write and
/// handed to [`after_live_write`]. None: not a member right now (nothing
/// will be queued for this write, whatever happens meanwhile).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteSnapshot {
    pub owner: Owner,
    /// the id the site's token was saved under at that moment
    pub token_set: String,
}

/// [`WriteSnapshot`] now, before a live write starts.
pub fn write_snapshot(st: &AppState, db: &Db) -> anyhow::Result<Option<WriteSnapshot>> {
    let _g = st.credentials();
    let (_, origin) = site_of(db)?;
    let Some(owner) = current_owner_locked(st, db)? else { return Ok(None) };
    let token_set = db.setting(&member::token_set_key(&origin))?.unwrap_or_default();
    Ok(Some(WriteSnapshot { owner, token_set }))
}

/// After a live write of `plan_id` ended, in the command's own thread
/// before it returns (fix 1, H3): the episodes Trakt confirmed are queued
/// for the owner of `snapshot` — taken before the write started (fix 2) —
/// and the sender woken. Never fails the write: errors stay with the queue.
pub fn after_live_write(st: &AppState, db: &Db, plan_id: i64, snapshot: Option<WriteSnapshot>) {
    let _ = queue_plan(st, db, plan_id, snapshot.as_ref());
    st.member.kick();
}

/// [`after_live_write`]'s work: how many events were queued. Nothing
/// without a snapshot, or when the plan was written with another Trakt
/// account than the snapshot's member's.
pub fn queue_plan(st: &AppState, db: &Db, plan_id: i64, snapshot: Option<&WriteSnapshot>) -> anyhow::Result<usize> {
    let Some(snapshot) = snapshot else { return Ok(0) };
    let plan = store::get_plan(db, plan_id)?;
    if plan.account_id.as_deref() != Some(snapshot.owner.trakt_account.as_str()) {
        // written with another Trakt account than the member's: not the member's watch
        return Ok(0);
    }
    let events = watch::events_for_plan(db, plan_id)?;
    st.member.queue().enqueue(events, &snapshot.owner)
}

// ------------------------------------------------------------ status, login, logout

#[derive(Debug, Serialize)]
pub struct MemberStatus {
    /// the site the token belongs to (設定 → 彈幕 shares it)
    pub site_base: String,
    /// where member requests go (None: not known for this site)
    pub admin_base: Option<String>,
    /// a custom admin is saved for this site
    pub admin_base_saved: bool,
    /// the site has a fixed admin (the website, its dev site, a local test server): 進階 cannot change it
    pub admin_fixed: bool,
    /// the custom admin changed since the token was bound: log in again before anything is sent (fix 1, H1)
    pub admin_rebind: bool,
    /// a token for this site is kept
    pub logged_in: bool,
    /// a login is waiting for the browser
    pub login_pending: bool,
    /// the token's first characters (`ydt_xxxx`), never the token
    pub token_hint: Option<String>,
    /// 3c-M8: the id the site's token was saved under ([`member::token_set_key`];
    /// a random id, nothing of the token), None when not logged in. A new
    /// one with every login or token saved anew: the 會員 page drops what it
    /// shows of another one.
    pub token_set: Option<String>,
    /// what the owner called this device when logging in
    pub label: Option<String>,
    pub local_test: bool,
    /// the member's name on the website (`/me`), once confirmed
    pub display_name: Option<String>,
    /// the Trakt linked on the website (`/me`), once confirmed
    pub member_trakt: Option<String>,
    /// the Trakt the app itself is logged in to
    pub local_trakt: Option<String>,
    /// whether 觀看通知 can be made now, and why not (fix 1, H3); None when not logged in
    pub notify: Option<Notify>,
    pub notify_note: Option<String>,
    /// `check`: the account's picks view (proves the token works), or the error
    pub account: Option<PicksView>,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub queue: QueueStatus,
}

pub fn status_of(st: &AppState, db: &Db, check: bool) -> anyhow::Result<MemberStatus> {
    let mut credentials = st.credentials();
    if db.setting(member::S_ADMIN_BASE)?.is_some() {
        // phase 3c's one admin for whatever site: never read since fix 1
        db.delete_setting(member::S_ADMIN_BASE)?;
    }
    let (base, origin) = site_of(db)?;
    let custom = custom_admin(db, &origin)?;
    let pairing = member::pairing_for(&base, custom.as_deref());
    // the snapshot (fix 2): the client's token is the one shown; a site without a known admin has no client, its token is read for display only
    let client = client_of_locked(st, db).ok();
    let token_hint = match &client {
        Some(c) => c.token_hint(),
        None => st.secrets.get(&site::token_key(&base))?.filter(|t| site::fits(&base, t)).as_deref().map(site::token_hint),
    };
    let token_set = match &client {
        Some(c) => c.token_set().map(str::to_string),
        None => db.setting(&member::token_set_key(&origin))?,
    }
    .filter(|_| token_hint.is_some());
    let mut s = MemberStatus {
        site_base: base.clone(),
        admin_base: pairing.as_ref().map(|p| p.admin_base.clone()),
        admin_base_saved: custom.is_some(),
        admin_fixed: pairing.as_ref().is_some_and(|p| p.fixed),
        admin_rebind: token_hint.is_some() && client.as_ref().is_some_and(|c| c.needs_rebind()),
        logged_in: token_hint.is_some(),
        login_pending: st.member_login.pending(),
        token_hint,
        token_set,
        label: db.setting(member::S_DEVICE_LABEL)?.filter(|l| !l.trim().is_empty()),
        local_test: site::is_local_test(&base),
        display_name: None,
        member_trakt: None,
        local_trakt: store::account_name(db)?,
        notify: None,
        notify_note: None,
        account: None,
        error: None,
        error_code: None,
        queue: QueueStatus::default(),
    };
    if check && s.logged_in && !s.admin_rebind {
        if let Some(c) = client.as_ref() {
            drop(credentials);
            // who the token belongs to first (fix 1, H3); an admin without /me is not an error of the token
            let mut confirmed = None;
            match confirm_identity(st, db, c, &origin) {
                Ok(id) => confirmed = Some(id),
                Err(e) if error_of(&e) == Some(MemberError::NotFound) => {}
                Err(e) => {
                    s.error_code = error_of(&e).map(|m| m.code().to_string());
                    s.error = Some(err(e));
                }
            }
            if s.error.is_none() {
                match c.picks() {
                    Ok(v) => s.account = Some(v),
                    Err(e) => {
                        s.error_code = error_of(&e).map(|m| m.code().to_string());
                        s.error = Some(err(e));
                    }
                }
            }
            credentials = st.credentials();
            // Never attach an old account or error to another site's or login's queue.
            let changed = site_of(db)?.0 != base || custom_admin(db, &origin)? != custom || !still_current_locked(st, db, c, &origin)?;
            let current = identity_of(db, &origin)?;
            if changed || confirmed.is_some_and(|id| !current.is_some_and(|now| same_member(&id, &now))) {
                if s.error_code.as_deref() == Some(MemberError::Unauthorized.code()) {
                    anyhow::bail!("{}；登入資料已變更，未移除目前的 token", s.error.unwrap_or_default());
                }
                drop(credentials);
                return status_of(st, db, false);
            }
            s.local_trakt = store::account_name(db)?;
        }
    }
    if let Some((n, id)) = notify_state_locked(st, db)? {
        s.display_name = id.as_ref().map(|i| i.display_name.clone());
        s.member_trakt = id.as_ref().and_then(|i| i.member_trakt.clone());
        s.notify_note = Some(notify_note(&n, id.as_ref(), s.local_trakt.as_deref()));
        s.notify = Some(n);
    }
    s.queue = st.member.queue().status(current_owner_locked(st, db)?.as_ref());
    drop(credentials);
    Ok(s)
}

/// The 會員 page's state. `check`: ask admin who the token belongs to
/// (`/me`) and for the picks view (read-only) to show the token works.
#[tauri::command(async)]
pub fn member_status(state: State<AppState>, check: bool) -> R<MemberStatus> {
    let db = db!(state);
    status_of(&state, &db, check).map_err(err)
}

/// 登入: the site and its device token are saved as 設定 → 彈幕 does
/// (`media_cmds::save_site`: the token bound to that site, in Credential
/// Manager), the token bound to the site's admin (fix 1, H1), the label
/// kept, then admin is asked who it is (`/me`) and for the picks view
/// (read-only). A token admin refuses is removed again, so a wrong paste
/// leaves nothing behind.
#[tauri::command(async)]
pub fn member_login(state: State<AppState>, base: String, token: String, label: String) -> R<MemberStatus> {
    let db = db!(state);
    idle!(db);
    login(&state, &db, &base, &token, &label)
}

/// [`member_login`]'s work.
pub fn login(st: &AppState, db: &Db, base: &str, token: &str, label: &str) -> R<MemberStatus> {
    if token.trim().is_empty() {
        return Err("要貼上網站「設定 → 追番桌面軟體」發的裝置 token".into());
    }
    let saved = {
        // one lock (fix 2, H1): the token, its new set id and the binding of that set to this site's admin go in together
        let _g = st.credentials();
        save_login_locked(st, db, base, token)?
    };
    confirm_login(st, db, &saved, label)
}

/// What a login saved: the site, the token's set id and the admin it was
/// bound to (review M3, review 2 M2: a refusal cleans up only that very
/// credential).
struct SavedLogin {
    base: String,
    token_set: String,
    admin_origin: String,
}

/// The token, its new set id and its binding to the site's admin. The caller
/// holds the credentials lock.
fn save_login_locked(st: &AppState, db: &Db, base: &str, token: &str) -> R<SavedLogin> {
    media_cmds::save_site_locked(st, db, base, token)?;
    let (base, origin) = site_of(db).map_err(err)?;
    let token_set = db.setting(&member::token_set_key(&origin)).map_err(err)?.unwrap_or_default();
    let mut admin_origin = String::new();
    if let Some(p) = member::pairing_for(&base, custom_admin(db, &origin).map_err(err)?.as_deref()) {
        admin_origin = p.admin_origin.clone();
        let b = member::Binding { admin_origin: p.admin_origin, token_set: token_set.clone() };
        db.set_setting(&member::bound_setting_key(&origin), &b.to_setting()).map_err(err)?;
    }
    Ok(SavedLogin { base, token_set, admin_origin })
}

/// The label of a login just saved, and what admin says to it. Err when admin
/// refuses the token: it is removed again.
fn confirm_login(st: &AppState, db: &Db, saved: &SavedLogin, label: &str) -> R<MemberStatus> {
    let label: String = label.trim().chars().take(40).collect();
    if label.is_empty() {
        db.delete_setting(member::S_DEVICE_LABEL).map_err(err)?;
    } else {
        db.set_setting(member::S_DEVICE_LABEL, &label).map_err(err)?;
    }
    let s = status_of(st, db, true).map_err(err)?;
    if s.error_code.as_deref() == Some(MemberError::Unauthorized.code()) {
        // review M3: only the token this login saved, if it is still the one saved now
        // (a later login or another site meanwhile is left alone, its plays too)
        let detail = match forget_site_token_if(st, db, saved) {
            Ok(true) => "這把 token 沒有保存",
            Ok(false) => "登入資料已變更，未移除目前的 token",
            Err(_) => {
                let _g = st.credentials();
                match st.secrets.get(&site::token_key(&saved.base)) {
                    Ok(Some(_)) => "移除失敗，這個網站仍有保存的 token，請再試一次登出",
                    Ok(None) => "token 已移除，但未能清除全部登入資料，請再試一次登出",
                    Err(_) => "移除失敗，無法確認 token 是否仍有保存，請再試一次登出",
                }
            }
        };
        return Err(format!("{}；{detail}", s.error.unwrap_or_default()));
    }
    Ok(s)
}

/// 登入會員 in the browser ([`member::login`]): the website's own page is
/// opened, the member presses 允許 there, and the device token it gives is
/// kept as a pasted one is ([`login`]).
#[tauri::command(async)]
pub fn member_login_browser(app: AppHandle, state: State<AppState>, base: String, label: String) -> R<MemberStatus> {
    use tauri_plugin_opener::OpenerExt;
    let db = db!(state);
    idle!(db);
    login_in_browser(&state, &db, &base, &label, |url| app.opener().open_url(url, None::<&str>).map_err(|e| anyhow::anyhow!("打不開瀏覽器：{e}")))
}

/// The site and the logins a browser login found when it began: the site
/// saved, its token set, and that of the site logged in to. Another one by
/// the time the browser comes back was saved later, in 設定, and stays.
type LoginsSeen = (String, Option<String>, Option<String>);

fn logins_seen(db: &Db, to: &str) -> anyhow::Result<LoginsSeen> {
    let (base, origin) = site_of(db)?;
    let there = member::token_set_key(&site::origin(to).unwrap_or_default());
    Ok((base, db.setting(&member::token_set_key(&origin))?, db.setting(&there)?))
}

/// A browser login's token goes in, unless another login did since `seen`;
/// marked as a browser login's in the same hold, so that logging out revokes
/// it. Err: it is not kept.
fn save_browser_login(st: &AppState, db: &Db, base: &str, to: &str, token: &str, seen: &LoginsSeen) -> R<SavedLogin> {
    let _g = st.credentials();
    if logins_seen(db, to).map_err(err)? != *seen {
        return Err(LOGIN_CHANGED.into());
    }
    let origin = site::origin(to).unwrap_or_default();
    let saved = save_login_locked(st, db, base, token).and_then(|s| db.set_setting(&member::login::browser_login_key(&origin), &s.token_set).map_err(err).map(|()| s));
    if saved.is_err() && matches!(st.secrets.get(&site::token_key(to)), Ok(Some(t)) if t == token) {
        // half saved: out again
        let _ = site::store_token(st.secrets.as_ref(), to, "");
        let _ = on_token_removed(db, to);
    }
    saved
}

const LOGIN_CHANGED: &str = "登入途中網站網址或登入資料改過了，這次登入沒有保存，請再登入一次";

/// [`member_login_browser`]'s work. A token that ends up not kept is
/// revoked again: cancelled, the app busy writing by then, the site or its
/// token changed in 設定 meanwhile, or refused.
pub fn login_in_browser(st: &AppState, db: &Db, base: &str, label: &str, open: impl FnOnce(&str) -> anyhow::Result<()>) -> R<MemberStatus> {
    let typed = base.trim().trim_end_matches('/');
    let to = if typed.is_empty() { site::DEFAULT_BASE } else { typed };
    let device = Some(label.trim().to_string()).filter(|l| !l.is_empty()).or_else(|| std::env::var("COMPUTERNAME").ok()).unwrap_or_default();
    let seen = {
        let _g = st.credentials();
        logins_seen(db, to).map_err(err)?
    };
    // ends a login still waiting; 「取消登入」 ends this one
    let attempt = st.member_login.begin().map_err(err)?;
    // A refusal must reach the browser even when removing the token failed.
    let keep = |token: &str| {
        let kept = (|| {
            idle!(db);
            let saved = save_browser_login(st, db, base, to, token, &seen)?;
            // takes the token out again when admin refuses it
            let status = confirm_login(st, db, &saved, label)?;
            if !login_still_saved(st, db, &saved) {
                return Err(LOGIN_CHANGED.to_string());
            }
            Ok(status)
        })();
        kept.map_err(|e: String| {
            // A later login may even have saved the same token under a new set id.
            let _g = st.credentials();
            if matches!(st.secrets.get(&site::token_key(to)), Ok(current) if current.as_deref() != Some(token)) {
                revoke_later(st, to.to_string(), token.to_string());
            }
            anyhow::anyhow!(e)
        })
    };
    let mut s = member::login::sign_in(st.http.as_ref(), to, &device, &attempt, open, keep).map_err(err)?;
    if site_of(db).map_err(err)?.0 != s.site_base {
        // another site was chosen while admin was asked: the page shows that one
        s = status_of(st, db, true).map_err(err)?;
    }
    s.login_pending = false; // over with this answer
    Ok(s)
}

/// Whether the token of the login saved is still the one kept for its site,
/// also when another site was chosen since (its token stays for when it is
/// chosen again). What can't be read counts as still there: a token in use is
/// not revoked on a guess.
fn login_still_saved(st: &AppState, db: &Db, saved: &SavedLogin) -> bool {
    let _g = st.credentials();
    let origin = site::origin(&saved.base).unwrap_or_default();
    db.setting(&member::token_set_key(&origin)).map_or(true, |set| set.as_deref() == Some(saved.token_set.as_str()))
}

/// The token of `base` when a browser login gave it: whoever removes it has
/// the site revoke it ([`revoke_later`]). The caller holds the credentials
/// lock.
pub fn browser_token(st: &AppState, db: &Db, base: &str) -> anyhow::Result<Option<String>> {
    let origin = site::origin(base).unwrap_or_default();
    let set = db.setting(&member::token_set_key(&origin))?;
    if set.is_none() || set != db.setting(&member::login::browser_login_key(&origin))? {
        return Ok(None);
    }
    st.secrets.get(&site::token_key(base))
}

/// Have the site revoke `token`, without anyone waiting for it: offline, it
/// stays on the website's list of devices, where it can be revoked too.
pub fn revoke_later(st: &AppState, base: String, token: String) {
    let http = st.http.clone();
    std::thread::spawn(move || {
        let _ = member::login::sign_out(http.as_ref(), &base, &token);
    });
}

/// 「取消登入」: stop waiting for the browser now; the login's port is
/// closed on return.
#[tauri::command(async)]
pub fn member_login_cancel(state: State<AppState>) -> R<bool> {
    Ok(state.member_login.cancel())
}

/// 「重新打開登入頁」: the waiting login's page again, for a tab that was
/// closed. False when no login is waiting.
#[tauri::command(async)]
pub fn member_login_reopen(app: AppHandle, state: State<AppState>) -> R<bool> {
    use tauri_plugin_opener::OpenerExt;
    let Some(url) = state.member_login.authorize_url() else { return Ok(false) };
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("打不開瀏覽器：{e}"))?;
    Ok(true)
}

/// [`forget_site_token_locked`], only while the site saved now is `base`, its
/// token set is still `token_set` (review M3: a late refusal of an older
/// login) and its admin is still `admin_origin`, the one that refused
/// (review 2 M2: a custom admin changed meanwhile — the refusal was the old
/// admin's). Returns whether it was forgotten.
fn forget_site_token_if(st: &AppState, db: &Db, saved: &SavedLogin) -> anyhow::Result<bool> {
    let SavedLogin { base, token_set, admin_origin } = saved;
    let _g = st.credentials();
    let (base_now, origin) = site_of(db)?;
    let set_now = db.setting(&member::token_set_key(&origin))?.unwrap_or_default();
    if base_now != *base || set_now.is_empty() || set_now != *token_set {
        return Ok(false);
    }
    let admin_now = member::pairing_for(&base_now, custom_admin(db, &origin)?.as_deref()).map(|p| p.admin_origin).unwrap_or_default();
    if admin_now != *admin_origin {
        return Ok(false);
    }
    crate::theater::retire_locked(st);
    forget_site_token_locked(st, db, base)?;
    Ok(true)
}

/// The site's token and everything that went with it: the binding, the
/// identity, the token-set id, the label (登出, a refused login). The caller
/// holds `credentials`.
fn forget_site_token_locked(st: &AppState, db: &Db, base: &str) -> anyhow::Result<()> {
    site::store_token(st.secrets.as_ref(), base, "")?;
    on_token_removed(db, base)?;
    db.delete_setting(member::S_DEVICE_LABEL)
}

/// What goes when a site's token is removed, by whatever page (fix 1, H1
/// and H3). The caller holds the credentials lock.
pub fn on_token_removed(db: &Db, base: &str) -> anyhow::Result<()> {
    let origin = site::origin(base).unwrap_or_else(|| "invalid".into());
    db.delete_setting(&member::bound_setting_key(&origin))?;
    db.delete_setting(&member::login::browser_login_key(&origin))?;
    db.delete_setting(&member::token_set_key(&origin))?;
    forget_identity(db, &origin)
}

/// What goes when a site's token is saved anew, by whatever page (fix 1
/// H3, fix 2 H1): a new token-set id; the binding and the identity of the
/// old token are dropped — the new token is nobody's until `/me` is asked
/// again, and a custom admin gets it only once a login binds it. The
/// caller holds the credentials lock.
pub fn on_token_saved(db: &Db, base: &str) -> anyhow::Result<()> {
    let origin = site::origin(base).unwrap_or_else(|| "invalid".into());
    db.set_setting(&member::token_set_key(&origin), &anime_core::db::random_id())?;
    db.delete_setting(&member::bound_setting_key(&origin))?;
    forget_identity(db, &origin)
}

/// 登出: the token of the site saved now is removed from Credential
/// Manager, the identity, the label and the waiting 觀看通知 are dropped.
/// 設定 → 彈幕 loses the same token: it is one token. One a browser login
/// gave is revoked on the website too; a pasted one is not (it may be in use
/// on another computer): the website's settings page revokes it.
#[tauri::command(async)]
pub fn member_logout(state: State<AppState>) -> R<MemberStatus> {
    let db = db!(state);
    idle!(db);
    logout(&state, &db)
}

/// [`member_logout`]'s work.
pub fn logout(st: &AppState, db: &Db) -> R<MemberStatus> {
    let (base, _) = site_of(db).map_err(err)?;
    let revoked = {
        let _g = st.credentials();
        let token = browser_token(st, db, &base).map_err(err)?;
        // phase 3d (§7.5): the theater's plays of this identity end, in the same hold
        crate::theater::retire_locked(st);
        forget_site_token_locked(st, db, &base).map_err(err)?;
        token
    };
    if let Some(token) = revoked {
        revoke_later(st, base.clone(), token);
    }
    st.member.queue().clear().map_err(err)?;
    status_of(st, db, false).map_err(err)
}

/// 進階: a custom admin for the site saved now ("" = none), only for a
/// site without a fixed pair (fix 1, H1). The token stays bound to the
/// admin it was logged in with: after a change nothing is sent until the
/// owner logs in again.
#[tauri::command(async)]
pub fn member_set_admin_base(state: State<AppState>, base: String) -> R<MemberStatus> {
    let db = db!(state);
    idle!(db);
    set_admin_base(&state, &db, &base)
}

/// [`member_set_admin_base`]'s work. Review M4: under the credentials lock;
/// an admin that changes moves the theater's generation on in the same hold
/// (its plays stop, the page reads the identity again), as a new token does.
pub fn set_admin_base(st: &AppState, db: &Db, base: &str) -> R<MemberStatus> {
    set_admin_base_locked(st, db, base)?;
    status_of(st, db, false).map_err(err)
}

fn set_admin_base_locked(st: &AppState, db: &Db, base: &str) -> R<()> {
    let _g = st.credentials();
    let (site_base, origin) = site_of(db).map_err(err)?;
    // the website and its dev site: fixed, nothing is kept for them (a local test server may name another local one)
    if let Some(p) = member::pairing_for(&site_base, None).filter(|p| p.fixed && !site::is_local_test(&site_base)) {
        return Err(format!("{site_base} 的 admin 固定是 {}，不能改", p.admin_base));
    }
    let b = base.trim().trim_end_matches('/').to_string();
    let before = custom_admin(db, &origin).map_err(err)?.unwrap_or_default();
    if b.is_empty() {
        db.delete_setting(&member::admin_setting_key(&origin)).map_err(err)?;
    } else {
        if !site::is_bare_origin(&b) {
            return Err("admin 網址只能是網址本身，https://主機[:埠]（本機測試可以用 http://127.0.0.1:埠），不帶路徑、查詢或 #".into());
        }
        if site::is_local_test(&b) != site::is_local_test(&site_base) {
            return Err("admin 網址和網站網址要同一種：都是 https，或都是本機測試的 http://127.0.0.1".into());
        }
        db.set_setting(&member::admin_setting_key(&origin), &b).map_err(err)?;
    }
    if before != b {
        crate::theater::retire_locked(st);
    }
    Ok(())
}

// ------------------------------------------------------------ 追番日曆

#[derive(Debug, Serialize)]
pub struct MemberCalendar {
    pub start: String,
    pub days: u32,
    pub window: CalendarWindow,
    pub fetched_at: String,
    /// shown from the cache because admin could not be asked
    pub stale: bool,
    pub error: Option<String>,
}

/// Every cached 追番日曆 window's key starts with this; all of them go when
/// the site's token is removed or saved anew ([`forget_identity`], 3c-M5).
/// Keys of the versions before 3c-M5 (admin, date, days, language — nobody's
/// in particular) start with it too and go with them; they are never read.
const CALENDAR_CACHE_PREFIX: &str = "member_calendar:";

/// 3c-M5: a window is cached per member — the one `/me` confirmed for the
/// token — and per admin, never only per admin.
fn cache_key(member: &Identity, start: &str, days: u32, lang: &str) -> String {
    format!("{CALENDAR_CACHE_PREFIX}member={}|admin={}|site={}:{start}:{days}:{lang}", member.member_id, member.admin_origin, member.site_origin)
}

/// The window from `start` (`YYYY-MM-DD`, default today) for `days`
/// (default 7). Cached an hour in the database's cache table (as the
/// server caches); `refresh` asks anyway. Offline, the cached window is
/// shown with `stale` and the error.
///
/// 3c-M5: the cache is the confirmed member's own ([`cache_key`]). Without a
/// member `/me` confirmed for this very token (no token, a token nobody
/// confirmed, an admin without `/me`) no cached window is read or kept —
/// the window comes from admin or not at all. A window that comes back
/// after the token changed (logout, another login) is not kept.
#[tauri::command(async)]
pub fn member_calendar(state: State<AppState>, start: Option<String>, days: Option<u32>, lang: Option<String>, refresh: bool) -> R<MemberCalendar> {
    let db = db!(state);
    calendar_of(&state, &db, start, days, lang, refresh)
}

/// [`member_calendar`]'s work.
pub fn calendar_of(st: &AppState, db: &Db, start: Option<String>, days: Option<u32>, lang: Option<String>, refresh: bool) -> R<MemberCalendar> {
    // one snapshot (fix 2) under the credentials lock: the client and whose its token is (3c-M5)
    let (client, member) = {
        let _g = st.credentials();
        (client_of_locked(st, db).map_err(err)?, confirmed_member_locked(st, db).map_err(err)?)
    };
    let start = start.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());
    let days = days.unwrap_or(7).clamp(1, 31);
    let lang = lang.filter(|l| l == "en").unwrap_or_else(|| "zh".into());
    let key = member.as_ref().map(|m| cache_key(m, &start, days, &lang));
    let cached = match &key {
        Some(k) => db.cache_get(k).map_err(err)?,
        None => None,
    };
    let fresh_enough = cached
        .as_ref()
        .is_some_and(|(_, at)| chrono::DateTime::parse_from_rfc3339(at).is_ok_and(|t| chrono::Utc::now().signed_duration_since(t).num_minutes() < CALENDAR_TTL_MINUTES));
    if !refresh && fresh_enough {
        let (v, at) = cached.unwrap();
        let window = serde_json::from_str(&v).map_err(|e| e.to_string())?;
        return Ok(MemberCalendar { start, days, window, fetched_at: at, stale: false, error: None });
    }
    match client.calendar(&start, days, &lang) {
        Ok(window) => {
            if let (Some(k), Some(m)) = (&key, &member) {
                // kept only while that member's token is still the one of record (a logout or another login meanwhile: not kept)
                let _g = st.credentials();
                if confirmed_member_locked(st, db).map_err(err)?.is_some_and(|now| same_member(&now, m)) {
                    db.cache_put(k, &serde_json::to_string(&window).map_err(|e| e.to_string())?).map_err(err)?;
                }
            }
            Ok(MemberCalendar { start, days, window, fetched_at: anime_core::db::now(), stale: false, error: None })
        }
        Err(e) => match cached {
            Some((v, at)) => Ok(MemberCalendar { start, days, window: serde_json::from_str(&v).map_err(|e| e.to_string())?, fetched_at: at, stale: true, error: Some(err(e)) }),
            None => Err(err(e)),
        },
    }
}

// ------------------------------------------------------------ 推薦

#[tauri::command(async)]
pub fn member_picks(state: State<AppState>) -> R<PicksView> {
    let db = db!(state);
    client_of(&state, &db).map_err(err)?.picks().map_err(err)
}

/// 抽一張: spends one of today's shared picks (the website's quota) and
/// may grant the day's owo reward — the server decides, the app shows it.
/// Refused while a write session runs (the app is locked then).
#[tauri::command(async)]
pub fn member_draw(state: State<AppState>, filters: DrawFilters) -> R<PickCard> {
    let db = db!(state);
    idle!(db);
    client_of(&state, &db).map_err(err)?.draw(&filters).map_err(err)
}

#[tauri::command(async)]
pub fn member_pick_progress(state: State<AppState>) -> R<PickProgress> {
    let db = db!(state);
    client_of(&state, &db).map_err(err)?.progress().map_err(err)
}

// ------------------------------------------------------------ 觀看通知

/// The queue as the identity confirmed now sees it: its events pending,
/// every other one held (fix 1, H3).
#[tauri::command(async)]
pub fn member_watch_queue(state: State<AppState>) -> R<QueueStatus> {
    let db = db!(state);
    let owner = current_owner(&state, &db).map_err(err)?;
    Ok(state.member.queue().status(owner.as_ref()))
}

/// 立刻重送: one round now, whatever the waits say (the owner asked). Only
/// the confirmed identity's events; the rest stay held. While the background
/// round is sending (fix 3) nothing is done and the report says so
/// (`member-round-running`): that round sends what is due.
#[tauri::command(async)]
pub fn member_flush_watches(state: State<AppState>) -> R<Flush> {
    let db = db!(state);
    idle!(db);
    let (client, owner) = {
        let _g = state.credentials();
        (client_of_locked(&state, &db).map_err(err)?, current_owner_locked(&state, &db).map_err(err)?)
    };
    drop(db);
    flush_as(&state, &client, owner.as_ref(), chrono::Utc::now(), true).map_err(err)
}

/// [`member_flush_watches`]'s work (tests): one forced round over one snapshot.
#[cfg(test)]
pub fn flush_forced(st: &AppState, db: &Db) -> anyhow::Result<Flush> {
    let (client, owner) = {
        let _g = st.credentials();
        (client_of_locked(st, db)?, current_owner_locked(st, db)?)
    };
    flush_as(st, &client, owner.as_ref(), chrono::Utc::now(), true)
}
