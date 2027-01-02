//! Member mode (phase 3c) through the app's own code: the commands'
//! functions over an app whose HTTP transport is a stand-in for both Trakt
//! and admin (`anime_core::http::Recorder`). Nothing leaves the machine.

use crate::media_cmds;
use crate::member_cmds::{self, Notify, WriteSnapshot, QUEUE_FILE};
use crate::state::AppState;
use crate::testkit;
use anime_core::danmaku::{site, DanmakuSource};
use anime_core::db::Db;
use anime_core::gate;
use anime_core::http::{json_response, Method, Recorder, Request, Response};
use anime_core::member::watch::{Flush, WatchEvent, ROUND_RUNNING};
use anime_core::member::{self, DrawFilters, MemberError};
use anime_core::model::{Kind, MapStatus};
use anime_core::store::{self, MappingRow, NewWork};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::write::SYNC_HISTORY;
use anime_core::trakt::{API, TOKEN_KEY};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

const SHOW: u64 = 4242;
const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
/// another member's token
const TOKEN_B: &str = "ydt_BBBB456789abcdefghijklmnopqrstuvwxyzABCDEFG";
/// the show on member B's own calendar (3c-M5)
const CAL_B: &str = "B 的番";
const DEV: &str = "https://dev.example.test";
const ADMIN: &str = "https://admin-dev.example.test/api/v1/bot/desktop";

/// A tiny Trakt (12 aired episodes in S1, history writes applied) and a
/// tiny admin whose next answers can be set.
struct Fake {
    watched: Mutex<BTreeSet<u32>>,
    /// answers admin gives next, in order; empty: the usual success
    admin_next: Mutex<Vec<Response>>,
    /// episodes Trakt "cannot find": listed under not_found, not counted
    missing: Mutex<BTreeSet<u32>>,
    /// what `/me` answers (None: 404, not deployed)
    me: Mutex<Option<Value>>,
    /// fix 2 (the races): the first admin request whose URL contains the
    /// text is held at the stand-in — it waits twice at the barrier (the
    /// test does its swap in between) — then answered as usual
    hold: Mutex<Option<(String, Arc<Barrier>)>>,
    /// fix 3 (the stress test): every `/watches` takes this long to answer
    delay: Mutex<Option<Duration>>,
}

fn envelope(data: Value) -> Response {
    json_response(200, json!({"code": 200, "msg": "ok", "success": true, "data": data}))
}

fn refused(status: u16, msg: &str) -> Response {
    json_response(status, json!({"code": status, "msg": msg, "success": false, "data": null}))
}

/// `/me` for member A, whose website Trakt is the app's own account (owner, uuid-owner).
fn me_a() -> Value {
    json!({"memberId": "member-a", "displayName": "Yohane", "trakt": {"username": "owner", "slug": "owner", "uuid": "uuid-owner"}, "device": {"id": "dev-1", "name": "我的電腦"}})
}

/// `/me` for member B, whose website Trakt is the same account.
fn me_b() -> Value {
    json!({"memberId": "member-b", "displayName": "B", "trakt": {"username": "owner", "slug": "owner", "uuid": "uuid-owner"}, "device": {"id": "dev-2", "name": "x"}})
}

impl Fake {
    fn answer(&self, r: &Request) -> Response {
        // the website's own login routes
        if let Some(path) = r.url.strip_prefix(&format!("{DEV}/api/app-login/")) {
            return json_response(200, if path == "token" { json!({"token": TOKEN, "account": {"name": "Yohane", "avatar": null}}) } else { json!({}) });
        }
        // any admin origin (admin-dev, or a custom one of the H1 test) answers the desktop routes
        let desktop = if r.url.starts_with(API) { None } else { r.url.find(member::API_PREFIX).map(|i| &r.url[i + member::API_PREFIX.len()..]) };
        if let Some(path) = desktop {
            let held = {
                let mut h = self.hold.lock().unwrap();
                match h.as_ref() {
                    Some((text, _)) if r.url.contains(text.as_str()) => h.take().map(|(_, b)| b),
                    _ => None,
                }
            };
            if let Some(b) = held {
                b.wait(); // the request has left, with its token
                b.wait(); // the test's swap is done
            }
            if let Some(d) = *self.delay.lock().unwrap() {
                if path == "/watches" {
                    std::thread::sleep(d);
                }
            }
            if let Some(next) = {
                let mut n = self.admin_next.lock().unwrap();
                if n.is_empty() {
                    None
                } else {
                    Some(n.remove(0))
                }
            } {
                return next;
            }
            return match (r.method, path) {
                (Method::Get, "/me") => match self.me.lock().unwrap().clone() {
                    Some(v) => envelope(v),
                    None => refused(404, "Not Found"),
                },
                (Method::Post, "/watches") => envelope(json!({"recorded": true, "duplicate": false, "watch": {"id": "w1"}})),
                (Method::Get, "/picks?kind=anime") => {
                    envelope(json!({"kind": "anime", "today": "2026-11-29", "quota": 5, "remainingToday": 4, "bonus": 13, "discordLinked": true, "todayPicks": [], "recent": []}))
                }
                (Method::Post, "/picks/anime") => envelope(
                    json!({"pickId": "p-1", "title": "かぐや様", "remainingToday": 3, "bonusLeft": 13, "owoReward": 2, "mode": "sequel", "modeLabel": "续作", "reason": "因為"}),
                ),
                (Method::Get, "/picks/anime/progress") => envelope(json!({"stage": null, "at": null})),
                (Method::Get, "/statistics") => envelope(
                    json!({"syncedAt": "2027-01-02T03:04:05+00:00", "syncing": false, "anime": {"watched": if bearer(r).as_deref() == Some(TOKEN_B) { 7 } else { 386 }, "episodes": 4912, "rated": 0, "mean": null,
                        "distribution": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "compared": null, "genres": [], "style": {"bite": null, "fresh": 0, "volume": null, "depth": null, "diversity": 0}, "favourites": []}}),
                ),
                // 3c-M5: member B's own calendar is another show, so a window shown to the wrong member is seen
                (Method::Get, p) if p.starts_with("/calendar?") => {
                    let title = if bearer(r).as_deref() == Some(TOKEN_B) { CAL_B } else { "转生贵族" };
                    envelope(
                        json!({"items": [{"airsAt": "2026-11-29T14:30:00Z", "isAnime": true, "source": "anilist", "showTitle": title, "season": 1, "episode": 9}], "updatedAt": "2026-11-29T10:00:00Z"}),
                    )
                }
                _ => refused(404, "Not Found"),
            };
        }
        let path = r.url.trim_start_matches(API);
        if r.method == Method::Post {
            if path == SYNC_HISTORY {
                let mut n = 0;
                let mut not_found: Vec<Value> = vec![];
                for s in r.body.as_ref().unwrap()["shows"][0]["seasons"].as_array().unwrap() {
                    for e in s["episodes"].as_array().unwrap() {
                        let ep = e["number"].as_u64().unwrap() as u32;
                        if self.missing.lock().unwrap().contains(&ep) {
                            not_found.push(json!({"number": ep}));
                            continue;
                        }
                        self.watched.lock().unwrap().insert(ep);
                        n += 1;
                    }
                }
                let shows: Vec<Value> = if not_found.is_empty() { vec![] } else { vec![json!({"ids": {"trakt": SHOW}, "seasons": [{"number": 1, "episodes": not_found}]})] };
                return json_response(201, json!({"added": {"episodes": n, "movies": 0}, "not_found": {"shows": shows, "seasons": [], "episodes": [], "movies": []}}));
            }
            return json_response(201, json!({"added": {}}));
        }
        if path == "/users/settings" {
            return json_response(200, json!({"user": {"username": "owner", "ids": {"slug": "owner", "uuid": "uuid-owner"}}}));
        }
        if path.starts_with(&format!("/shows/{SHOW}/seasons")) {
            let eps: Vec<Value> = (1..=12).map(|e| json!({"number": e, "first_aired": format!("2020-01-{:02}T10:00:00.000Z", e)})).collect();
            return json_response(200, json!([{"number": 1, "episodes": eps}]));
        }
        if path.starts_with(&format!("{SYNC_HISTORY}/shows/{SHOW}")) {
            let items: Vec<Value> = self.watched.lock().unwrap().iter().map(|e| json!({"episode": {"season": 1, "number": e}})).collect();
            return json_response(200, json!(items));
        }
        json_response(200, json!([]))
    }
}

struct World {
    st: AppState,
    http: Arc<Recorder>,
    fake: Arc<Fake>,
    work: i64,
    _tmp: tempfile::TempDir,
}

/// An app logged in to Trakt (the stand-in), a work mapped to a show, the
/// dev site saved as the website (no member token yet).
fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake {
        watched: Mutex::new(BTreeSet::new()),
        admin_next: Mutex::new(vec![]),
        missing: Mutex::new(BTreeSet::new()),
        me: Mutex::new(Some(me_a())),
        hold: Mutex::new(None),
        delay: Mutex::new(None),
    });
    let f2 = fake.clone();
    let http = Arc::new(Recorder::new(move |r| f2.answer(r)));
    let st = testkit::app_with_http(tmp.path(), http.clone());
    let db = st.db().unwrap();
    let work = store::upsert_work(
        &db,
        &NewWork {
            bgm_id: Some(7),
            name: "テスト".into(),
            name_cn: "测试".into(),
            eps: Some(12),
            platform: "TV".into(),
            air_date: Some("2020-01-01".into()),
            ..Default::default()
        },
    )
    .unwrap();
    store::save_mapping(
        &db,
        work,
        &MappingRow {
            status: MapStatus::Auto,
            kind: Some(Kind::Show),
            trakt_id: Some(SHOW),
            trakt_slug: "test".into(),
            trakt_title: "Test (2020)".into(),
            season: 1,
            episode_start: 1,
            trakt_season_eps: None,
            trakt_aired: None,
            airing: false,
            source: "date".into(),
            reasons: vec![],
            candidates: json!({}),
            updated_at: String::new(),
            version: 0,
            air_status: String::new(),
        },
    )
    .unwrap();
    let tok = json!({"access_token": "AT", "refresh_token": "RT", "created_at": chrono::Utc::now().timestamp(), "expires_in": 7776000});
    st.secrets.set(TOKEN_KEY, &tok.to_string()).unwrap();
    store::set_account(&db, Some(("uuid-owner", "owner"))).unwrap();
    db.set_setting(site::S_SITE_BASE, DEV).unwrap();
    World { st, http, fake, work, _tmp: tmp }
}

fn admin_requests(w: &World) -> Vec<Request> {
    w.http.requests().into_iter().filter(|r| r.url.starts_with(ADMIN)).collect()
}

fn watches_sent(w: &World) -> Vec<Request> {
    admin_requests(w).into_iter().filter(|r| r.url.ends_with("/watches")).collect()
}

fn bearer(r: &Request) -> Option<String> {
    r.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.trim_start_matches("Bearer ").to_string())
}

fn login(w: &World, db: &Db) {
    member_cmds::login(&w.st, db, DEV, TOKEN, "我的電腦").unwrap();
}

/// A watched episode, planned and written to Trakt live (the gate), as the
/// command does it: the snapshot whose notifications it will make is taken
/// before the write starts (fix 2, H3). Returns the plan and that snapshot.
fn write_episode_as(w: &World, db: &Db, ep: u32) -> (i64, Option<WriteSnapshot>) {
    assert!(sync::record_progress(db, w.work, ep, 93.0).unwrap());
    let trakt = w.st.trakt(db).unwrap();
    let plan = match sync::prepare_plan(db, &trakt, w.work).unwrap() {
        Prepared::Plan { plan } => plan,
        other => panic!("expected a plan, got {other:?}"),
    };
    db.set_setting(gate::LIVE_WRITE_SETTING, "true").unwrap();
    let snapshot = member_cmds::write_snapshot(&w.st, db).unwrap();
    match gate::confirm_live(db, &trakt, plan.id, &plan.hash).unwrap() {
        gate::Outcome::Written { .. } | gate::Outcome::Partial { .. } => {}
        other => panic!("expected written, got {other:?}"),
    }
    (plan.id, snapshot)
}

/// [`write_episode_as`]'s plan.
fn write_episode(w: &World, db: &Db, ep: u32) -> i64 {
    write_episode_as(w, db, ep).0
}

/// The command's step after the write: queue what Trakt confirmed, for the
/// identity confirmed now (the snapshot taken now; the tests of fix 1 do
/// not change it between the write and this).
fn queue_plan(w: &World, db: &Db, plan_id: i64) -> anyhow::Result<usize> {
    let snapshot = member_cmds::write_snapshot(&w.st, db)?;
    member_cmds::queue_plan(&w.st, db, plan_id, snapshot.as_ref())
}

/// What a login bound for the site: its admin origin and token set.
fn binding(db: &Db, origin: &str) -> Option<member::Binding> {
    db.setting(&member::bound_setting_key(origin)).unwrap().and_then(|s| member::Binding::parse(&s))
}

/// The member in the browser: presses 允許 on the page opened. `told` gets
/// where the app then sent the browser.
fn press_allow_and_tell(url: &str, told: std::sync::mpsc::Sender<String>) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let q: std::collections::HashMap<String, String> = tauri::Url::parse(url)?.query_pairs().into_owned().collect();
    std::thread::spawn(move || {
        let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{}", q["port"])).unwrap();
        write!(s, "GET /?code=yac_x&state={} HTTP/1.1\r\n\r\n", q["state"]).unwrap();
        let mut answer = String::new();
        let _ = s.read_to_string(&mut answer);
        let _ = told.send(answer);
    });
    Ok(())
}

fn press_allow(url: &str) -> anyhow::Result<()> {
    press_allow_and_tell(url, std::sync::mpsc::channel().0)
}

/// What was asked of the site's own login routes, once `n` came (a revoke is sent in the background).
fn site_login_requests(w: &World, n: usize) -> Vec<Request> {
    let start = std::time::Instant::now();
    loop {
        let r: Vec<Request> = w.http.requests().into_iter().filter(|r| r.url.starts_with(&format!("{DEV}/api/app-login/"))).collect();
        if r.len() >= n || start.elapsed() > Duration::from_secs(5) {
            return r;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 登入 in the browser: the token the site gave is kept, bound and
/// confirmed as a pasted one is; logging out revokes it on the site, with
/// that very token. A pasted token is only removed here.
#[test]
fn a_browser_login_is_kept_like_a_pasted_one_and_revoked_at_logout() {
    let w = world();
    let db = w.st.db().unwrap();
    let s = member_cmds::login_in_browser(&w.st, &db, DEV, " PC ", press_allow).unwrap();
    assert!(s.logged_in && !s.login_pending && s.error.is_none());
    assert_eq!((s.label.as_deref(), s.display_name.as_deref()), (Some("PC"), Some("Yohane")));
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap().as_deref(), Some(TOKEN));
    assert!(binding(&db, "https://dev.example.test:443").is_some());
    assert_eq!(site_login_requests(&w, 1).len(), 1, "the trade");
    assert!(!member_cmds::logout(&w.st, &db).unwrap().logged_in);
    let sent = site_login_requests(&w, 2);
    assert_eq!((sent.len(), sent[1].url.as_str(), bearer(&sent[1]).as_deref()), (2, "https://dev.example.test/api/app-login/sign-out", Some(TOKEN)));

    // the same site, pasted this time: the earlier browser login says nothing about it
    login(&w, &db);
    member_cmds::logout(&w.st, &db).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(site_login_requests(&w, 2).len(), 2, "a pasted token may be in use elsewhere");
}

/// A token that is not kept is revoked again: admin refuses it, the site
/// was changed meanwhile, or a write to Trakt began.
#[test]
fn a_browser_logins_token_that_is_not_kept_is_revoked() {
    let w = world();
    let db = w.st.db().unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(401, "invalidDesktopToken"));
    let (tx, told) = std::sync::mpsc::channel();
    assert!(member_cmds::login_in_browser(&w.st, &db, DEV, "", |url| press_allow_and_tell(url, tx)).is_err());
    let told = told.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(told.contains("done=failed"), "the browser does not say it worked: {told}");
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap(), None);
    assert_eq!(site_login_requests(&w, 2).len(), 2, "refused by admin: revoked");

    let other = w.st.db().unwrap();
    let e = member_cmds::login_in_browser(&w.st, &db, DEV, "", |url| {
        other.set_setting(site::S_SITE_BASE, "https://other.example")?;
        press_allow(url)
    })
    .unwrap_err();
    assert!(e.contains("改過了"), "{e}");
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap(), None);
    assert_eq!(site_login_requests(&w, 4).len(), 4);
    assert_eq!(db.setting(site::S_SITE_BASE).unwrap().as_deref(), Some("https://other.example"), "what was set stays");
}

#[test]
fn a_refused_browser_login_reports_a_token_that_could_not_be_removed() {
    use anime_core::secrets::{MemoryStore, SecretStore};
    struct CannotDelete(MemoryStore);
    impl SecretStore for CannotDelete {
        fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
            self.0.get(key)
        }
        fn set(&self, key: &str, value: &str) -> anyhow::Result<()> {
            self.0.set(key, value)
        }
        fn delete(&self, _: &str) -> anyhow::Result<()> {
            anyhow::bail!("deletion failed")
        }
        fn keys(&self) -> anyhow::Result<Vec<String>> {
            self.0.keys()
        }
    }

    let w = world();
    let tmp = tempfile::tempdir().unwrap();
    let st = AppState::with_http(tmp.path().to_path_buf(), testkit::offline, Arc::new(CannotDelete(MemoryStore::default())), w.http.clone()).unwrap();
    let db = st.db().unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(401, "invalidDesktopToken"));
    let (tx, told) = mpsc::channel();
    let e = member_cmds::login_in_browser(&st, &db, DEV, "", |url| press_allow_and_tell(url, tx)).unwrap_err();
    assert!(e.contains("member-unauthorized") && e.contains("仍有保存") && !e.contains(TOKEN), "{e}");
    assert!(told.recv_timeout(Duration::from_secs(5)).unwrap().contains("done=failed"));
    assert_eq!(st.secrets.get(&site::token_key(DEV)).unwrap().as_deref(), Some(TOKEN));
    assert_eq!(site_login_requests(&w, 1).len(), 1, "do not revoke a token still in use");
}

#[test]
fn a_status_check_discards_old_picks_when_another_member_logs_in() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let gate = Arc::new(Barrier::new(2));
    *w.fake.hold.lock().unwrap() = Some(("/picks?kind=anime".into(), gate.clone()));
    let st = w.st.clone();
    let check = std::thread::spawn(move || member_cmds::status_of(&st, &st.db().unwrap(), true));
    gate.wait();
    *w.fake.me.lock().unwrap() = Some(me_b());
    let b = member_cmds::login(&w.st, &db, DEV, TOKEN_B, "B").unwrap();
    gate.wait();
    let status = check.join().unwrap().unwrap();
    assert_eq!(status.token_set, b.token_set);
    assert_eq!(status.display_name.as_deref(), Some("B"));
    assert!(status.account.is_none(), "the first member's picks were discarded");
}

/// Another token saved for the same site while the browser was open is the
/// newer one: it stays, and the browser login's own is revoked.
#[test]
fn a_browser_login_does_not_replace_a_token_saved_meanwhile() {
    let w = world();
    let db = w.st.db().unwrap();
    let newer = "ydt_NEWER6789abcdefghijklmnopqrstuvwxyzABCDEFGH";
    let other = w.st.db().unwrap();
    let e = member_cmds::login_in_browser(&w.st, &db, DEV, "", |url| {
        media_cmds::save_site(&w.st, &other, DEV, newer).map_err(|e| anyhow::anyhow!(e))?;
        press_allow(url)
    })
    .unwrap_err();
    assert!(e.contains("改過了"), "{e}");
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap().as_deref(), Some(newer));
    let sent = site_login_requests(&w, 2);
    assert_eq!((sent[1].url.ends_with("/sign-out"), bearer(&sent[1]).as_deref()), (true, Some(TOKEN)));
    assert!(!w.st.member_login.pending());
}

/// Another site chosen in 設定 while admin is asked keeps the first site's
/// token, so that one is not revoked: it works when the site is chosen again.
#[test]
fn a_browser_login_survives_another_site_chosen_while_it_is_confirmed() {
    let w = world();
    let db = w.st.db().unwrap();
    let gate = Arc::new(Barrier::new(2));
    *w.fake.hold.lock().unwrap() = Some(("/me".into(), gate.clone()));
    let s = std::thread::scope(|scope| {
        let login = scope.spawn(|| member_cmds::login_in_browser(&w.st, &w.st.db().unwrap(), DEV, "", press_allow));
        gate.wait(); // admin is being asked
        assert!(w.st.member_login.pending());
        media_cmds::save_site(&w.st, &db, "https://other.example", "").unwrap();
        gate.wait();
        login.join().unwrap()
    });
    assert!(!s.unwrap().logged_in, "the other site has no login");
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap().as_deref(), Some(TOKEN));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(site_login_requests(&w, 1).len(), 1, "nothing revoked");
}

/// A browser login is known as one from the moment its token is in, before
/// admin has answered: an app closed right then still revokes it at logout.
/// Admin out of reach is no refusal: the token is kept.
#[test]
fn a_browser_login_is_marked_before_admin_is_asked() {
    let w = world();
    let db = w.st.db().unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(503, "unavailable"));
    let s = member_cmds::login_in_browser(&w.st, &db, DEV, "", press_allow).unwrap();
    assert!(s.logged_in && s.error.is_some());
    assert!(!member_cmds::logout(&w.st, &db).unwrap().logged_in);
    assert_eq!(site_login_requests(&w, 2).len(), 2, "revoked at logout");
}

/// Login: the token is kept for the dev site (as 設定 → 彈幕 keeps it),
/// bound to its admin, admin asked who it is and for the quota; the
/// member's name is shown, the token never appears in the status; logout
/// removes it, the identity and the queue.
#[test]
fn login_keeps_the_token_for_the_site_and_asks_admin_who_it_is() {
    let w = world();
    let db = w.st.db().unwrap();
    let before = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert!(!before.logged_in && before.account.is_none() && before.error.is_none() && before.display_name.is_none() && before.notify.is_none());
    assert_eq!(before.admin_base.as_deref(), Some("https://admin-dev.example.test"));
    assert!(before.admin_fixed && !before.admin_rebind);
    assert!(admin_requests(&w).is_empty(), "not logged in: admin is not asked");
    let s = member_cmds::login(&w.st, &db, DEV, TOKEN, "  我的電腦  ").unwrap();
    assert!(s.logged_in);
    assert_eq!(s.token_hint.as_deref(), Some("ydt_0123"));
    assert_eq!(s.label.as_deref(), Some("我的電腦"));
    assert_eq!(s.site_base, DEV);
    assert_eq!(s.display_name.as_deref(), Some("Yohane"), "fix 1 H3: the member's name from /me");
    assert_eq!((s.member_trakt.as_deref(), s.local_trakt.as_deref()), (Some("owner"), Some("owner")));
    assert_eq!(s.notify, Some(Notify::Ready));
    let acct = s.account.as_ref().expect("the picks view proves the token");
    assert_eq!((acct.quota, acct.remaining_today, acct.bonus), (5, 4, 13));
    assert!(s.error.is_none());
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap().as_deref(), Some(TOKEN), "the site's entry, the one 設定 → 彈幕 reads");
    let b = binding(&db, "https://dev.example.test:443").expect("bound to the site's admin");
    assert_eq!(b.admin_origin, "https://admin-dev.example.test:443");
    assert_eq!(Some(b.token_set.as_str()), db.setting(&member::token_set_key("https://dev.example.test:443")).unwrap().as_deref(), "fix 2: bound as the token set the login saved");
    let reqs = admin_requests(&w);
    assert_eq!(reqs.len(), 2, "/me, then the picks view");
    assert_eq!(reqs[0].url, format!("{ADMIN}/me"));
    assert_eq!(reqs[1].url, format!("{ADMIN}/picks?kind=anime"));
    assert!(reqs.iter().all(|r| bearer(r).as_deref() == Some(TOKEN)));
    let shown = serde_json::to_string(&s).unwrap();
    assert!(!shown.contains(TOKEN) && shown.contains("ydt_0123"), "the web view sees the hint only");
    let kept = db.setting(&member::identity_setting_key("https://dev.example.test:443")).unwrap().unwrap();
    assert!(kept.contains("member-a") && kept.contains("Yohane") && !kept.contains("ydt_"), "the identity is ids and names, never the token: {kept}");
    // the danmaku proxy of the same site is configured by the same token
    assert!(matches!(w.st.danmaku(&db).unwrap().status(), anime_core::danmaku::SourceStatus::Ready { .. }), "one token for danmaku and member mode");
    // logout
    let owner = member_cmds::current_owner(&w.st, &db).unwrap().unwrap();
    w.st.member
        .queue()
        .enqueue(
            vec![WatchEvent {
                event_id: "x".into(),
                kind: "movie".into(),
                trakt_id: Some(1),
                bangumi_id: None,
                season: None,
                episode: None,
                title: None,
                watched_at: "2026-11-29T00:00:00Z".into(),
            }],
            &owner,
        )
        .unwrap();
    let s = member_cmds::logout(&w.st, &db).unwrap();
    assert!(!s.logged_in && s.token_hint.is_none() && s.label.is_none() && s.display_name.is_none());
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap(), None);
    assert_eq!(s.queue.pending, 0, "the waiting notifications were this account's");
    assert!(db.setting(&member::identity_setting_key("https://dev.example.test:443")).unwrap().is_none(), "the identity went with the token");
    assert!(db.setting(&member::bound_setting_key("https://dev.example.test:443")).unwrap().is_none());
    assert_eq!(admin_requests(&w).len(), 2, "logout tells the server nothing (revoke on the website)");
}

/// A token admin refuses (401) is not kept: a wrong paste leaves nothing
/// behind, and the message says what to do.
#[test]
fn a_refused_token_is_not_kept() {
    let w = world();
    let db = w.st.db().unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(401, "invalidDesktopToken"));
    let e = member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap_err();
    assert!(e.contains("member-unauthorized") && e.contains("沒有保存"), "{e}");
    assert!(!e.contains(TOKEN) && !e.contains("invalidDesktopToken"));
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap(), None);
    assert!(!member_cmds::status_of(&w.st, &db, false).unwrap().logged_in);
    // a malformed token is refused before anything is sent
    let n = admin_requests(&w).len();
    assert!(member_cmds::login(&w.st, &db, DEV, "ydt_short", "x").is_err());
    assert!(member_cmds::login(&w.st, &db, DEV, "", "x").is_err());
    assert_eq!(admin_requests(&w).len(), n);
    // the server down at login: the token is kept (it may well be right), the error shown
    w.fake.admin_next.lock().unwrap().push(refused(503, "desktopUnavailable"));
    let s = member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    assert!(s.logged_in && s.account.is_none());
    assert_eq!(s.error_code.as_deref(), Some("member-unavailable"));
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap().as_deref(), Some(TOKEN));
    assert_eq!(s.notify, Some(Notify::Unconfirmed), "/me was not answered: not confirmed yet");
}

/// The owner watches episode 3, confirms the diff, the gate writes it to
/// Trakt: one 觀看通知 is queued — for the member confirmed now — with
/// exactly the documented fields (the show's Trakt id, the Bangumi id,
/// season and episode as sent to Trakt, the title, the watched time) and
/// sent; the server's answer takes it out of the queue.
#[test]
fn a_live_write_tells_the_server_which_episode_trakt_took() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let plan_id = write_episode(&w, &db, 3);
    assert_eq!(w.fake.watched.lock().unwrap().iter().copied().collect::<Vec<_>>(), vec![3], "Trakt has it");
    assert_eq!(queue_plan(&w, &db, plan_id).unwrap(), 1);
    assert_eq!(queue_plan(&w, &db, plan_id).unwrap(), 0, "the same plan again queues nothing new");
    let q = w.st.member.queue().status(member_cmds::current_owner(&w.st, &db).unwrap().as_ref());
    assert_eq!((q.pending, q.held), (1, 0));
    let ev = &q.items[0].event;
    assert_eq!((ev.kind.as_str(), ev.trakt_id, ev.bangumi_id, ev.season, ev.episode, ev.title.as_deref()), ("episode", Some(SHOW), Some(7), Some(1), Some(3), Some("Test (2020)")));
    let owner = q.items[0].owner.as_ref().expect("whose it is was decided when it was queued");
    assert_eq!(
        (owner.member_id.as_str(), owner.trakt_account.as_str(), owner.site_origin.as_str(), owner.admin_origin.as_str()),
        ("member-a", "uuid-owner", "https://dev.example.test:443", "https://admin-dev.example.test:443")
    );
    let r = member_cmds::flush_now(&w.st).unwrap();
    assert_eq!((r.sent, r.retried, r.dropped, r.held), (1, 0, 0, 0));
    assert_eq!(w.st.member.queue().len(), 0);
    let sent = watches_sent(&w);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, Method::Post);
    let body = sent[0].body.clone().unwrap();
    let mut keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        ["bangumiId", "episode", "eventId", "expectedMemberId", "kind", "season", "title", "traktId", "traktUuid", "watchedAt"],
        "nothing the server does not document (an unknown field is a 422); fix 2: whose it is"
    );
    assert_eq!((body["expectedMemberId"].as_str(), body["traktUuid"].as_str()), (Some("member-a"), Some("uuid-owner")));
    assert_eq!(body["traktId"], SHOW);
    assert_eq!(body["bangumiId"], 7);
    assert_eq!((body["season"].as_u64(), body["episode"].as_u64()), (Some(1), Some(3)));
    assert_eq!(body["eventId"].as_str().unwrap().len(), 32);
    assert!(chrono::DateTime::parse_from_rfc3339(body["watchedAt"].as_str().unwrap()).is_ok(), "a time with its zone");
    assert_eq!(bearer(&sent[0]).as_deref(), Some(TOKEN));
    // the queue file holds the events' facts and whose they are, never the token
    let file = std::fs::read_to_string(w.st.data_dir.join(QUEUE_FILE)).unwrap();
    assert!(!file.contains("ydt_"));
    // nothing more is sent when nothing is due
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    // the Trakt write itself was a normal one: the plan is written
    assert_eq!(store::get_plan(&db, plan_id).unwrap().status, "written");
}

/// The server failing changes nothing about the Trakt write: the
/// notification waits, is shown as waiting with the app's own code, and is
/// sent when the server answers again (a duplicate answer counts as taken).
#[test]
fn a_failed_notification_leaves_the_write_alone_and_is_sent_later() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let plan_id = write_episode(&w, &db, 5);
    assert_eq!(store::get_plan(&db, plan_id).unwrap().status, "written");
    queue_plan(&w, &db, plan_id).unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(503, "desktopUnavailable"));
    let r = member_cmds::flush_now(&w.st).unwrap();
    assert_eq!((r.sent, r.retried), (0, 1));
    assert_eq!(r.stopped_on.as_deref(), Some("member-unavailable"));
    let owner = member_cmds::current_owner(&w.st, &db).unwrap();
    let q = w.st.member.queue().status(owner.as_ref());
    assert_eq!(q.pending, 1);
    assert_eq!(q.last_error.as_deref(), Some("member-unavailable"));
    assert_eq!(q.items[0].attempts, 1);
    assert_eq!(store::get_plan(&db, plan_id).unwrap().status, "written", "the write is untouched");
    // not due yet: the tick sends nothing
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    // 立刻重送: the owner asks now; the server has it already (duplicate)
    w.fake.admin_next.lock().unwrap().push(envelope(json!({"recorded": false, "duplicate": true, "watch": null})));
    let r = member_cmds::flush_forced(&w.st, &db).unwrap();
    assert_eq!((r.sent, r.duplicates, r.retried), (0, 1, 0));
    assert_eq!(w.st.member.queue().len(), 0);
    assert!(w.st.member.queue().status(owner.as_ref()).last_error.is_none());
    // a refusal of the request's shape drops the event (sending it again would not help)
    let plan2 = write_episode(&w, &db, 6);
    queue_plan(&w, &db, plan2).unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(422, "invalidRequest"));
    let r = member_cmds::flush_now(&w.st).unwrap();
    assert_eq!((r.dropped, w.st.member.queue().len()), (1, 0));
    // a queue left by the last run is read at the next start
    let plan3 = write_episode(&w, &db, 7);
    queue_plan(&w, &db, plan3).unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(503, "desktopUnavailable"));
    member_cmds::flush_now(&w.st).unwrap();
    let again = testkit::app_with_http(&w.st.data_dir, w.http.clone());
    assert_eq!(again.member.queue().len(), 1, "read back from the file");
}

/// Not a member (no token): a live write queues nothing and asks admin
/// nothing; every normal feature works as before.
#[test]
fn without_a_token_nothing_is_queued_or_sent() {
    let w = world();
    let db = w.st.db().unwrap();
    let plan_id = write_episode(&w, &db, 2);
    assert_eq!(store::get_plan(&db, plan_id).unwrap().status, "written");
    assert_eq!(queue_plan(&w, &db, plan_id).unwrap(), 0);
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    assert!(admin_requests(&w).is_empty());
    assert!(w.st.member.queue().is_empty());
    let e = member_cmds::calendar_of(&w.st, &db, None, None, None, false).unwrap_err();
    assert!(e.contains("還沒登入會員"), "{e}");
    assert!(member::is_not_member(&member_cmds::client_of(&w.st, &db).unwrap().picks().unwrap_err()));
    assert!(admin_requests(&w).is_empty(), "still nothing sent");
    // a site without a known admin: said so, nothing sent
    db.set_setting(site::S_SITE_BASE, "https://other.example").unwrap();
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!(s.admin_base, None);
    assert!(!s.admin_fixed);
    let e = member_cmds::calendar_of(&w.st, &db, None, None, None, false).unwrap_err();
    assert!(e.contains("admin 網址"), "{e}");
    // 進階 names it
    assert!(member_cmds::set_admin_base(&w.st, &db, "http://127.0.0.1:1").is_err(), "https site, http admin: refused");
    let s = member_cmds::set_admin_base(&w.st, &db, "https://admin.other.example/").unwrap();
    assert_eq!(s.admin_base.as_deref(), Some("https://admin.other.example"));
    assert!(s.admin_base_saved);
    let s = member_cmds::set_admin_base(&w.st, &db, "").unwrap();
    assert!(!s.admin_base_saved && s.admin_base.is_none());
}

/// The calendar: asked for the window, cached an hour; offline, the cached
/// window is shown as stale with the app's own error code.
#[test]
fn the_calendar_is_cached_and_shown_stale_offline() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let c = member_cmds::calendar_of(&w.st, &db, Some("2026-11-29".into()), Some(7), None, false).unwrap();
    assert_eq!(c.window.items.len(), 1);
    assert_eq!(c.window.items[0].show_title, "转生贵族");
    assert!(!c.stale && c.error.is_none());
    let asked = || admin_requests(&w).iter().filter(|r| r.url.contains("/calendar?")).count();
    assert_eq!(asked(), 1);
    assert!(admin_requests(&w).last().unwrap().url.ends_with("/calendar?start=2026-11-29&days=7&lang=zh"));
    // again: from the cache
    member_cmds::calendar_of(&w.st, &db, Some("2026-11-29".into()), Some(7), None, false).unwrap();
    assert_eq!(asked(), 1);
    // refresh while the server is down: the cached window, stale, with the error
    w.fake.admin_next.lock().unwrap().push(Response { status: 502, headers: vec![], body: "<html>bad gateway hunter2</html>".into() });
    let c = member_cmds::calendar_of(&w.st, &db, Some("2026-11-29".into()), Some(7), None, true).unwrap();
    assert!(c.stale);
    assert_eq!(c.window.items.len(), 1);
    let e = c.error.unwrap();
    assert!(e.contains("member-upstream") && !e.contains("hunter2"), "{e}");
    // another window, server down, nothing cached: the error alone
    w.fake.admin_next.lock().unwrap().push(refused(503, "desktopBusy"));
    let e = member_cmds::calendar_of(&w.st, &db, Some("2026-12-06".into()), Some(7), None, false).unwrap_err();
    assert!(e.contains("member-busy") && e.contains("幾秒後再試"), "{e}");
    // Cloudflare Access in front of admin
    w.fake.admin_next.lock().unwrap().push(Response { status: 302, headers: vec![("Location".into(), "https://team.cloudflareaccess.com/x".into())], body: String::new() });
    let e = member_cmds::calendar_of(&w.st, &db, Some("2026-12-13".into()), Some(7), None, false).unwrap_err();
    assert!(e.contains("member-blocked") && e.contains("Cloudflare Access"), "{e}");
    // a bad date never leaves
    let n = asked();
    assert!(member_cmds::calendar_of(&w.st, &db, Some("yesterday".into()), Some(7), None, false).is_err());
    assert_eq!(asked(), n);
}

/// 抽推薦: the draw is one request with the filters; the card shows what it
/// spent and the owo granted; the day's quota used up is one clear message;
/// a draw already running is said so.
#[test]
fn a_draw_spends_the_shared_quota_and_the_limit_is_one_clear_message() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let client = member_cmds::client_of(&w.st, &db).unwrap();
    let card = client.draw(&DrawFilters { genre: Some("Comedy".into()), ..Default::default() }).unwrap();
    assert_eq!((card.pick_id.as_str(), card.remaining_today, card.owo_reward), ("p-1", 3, 2));
    let draws: Vec<Request> = admin_requests(&w).into_iter().filter(|r| r.url.ends_with("/picks/anime")).collect();
    assert_eq!(draws.len(), 1);
    assert_eq!(draws[0].body.clone().unwrap(), json!({"genre": "Comedy"}));
    w.fake.admin_next.lock().unwrap().push(refused(429, "dailyLimit"));
    let e = client.draw(&DrawFilters::default()).unwrap_err();
    assert_eq!(member::error_of(&e), Some(MemberError::DailyLimit));
    assert!(format!("{e:#}").contains("今天的推薦額度用完了"));
    w.fake.admin_next.lock().unwrap().push(refused(409, "pickInProgress"));
    assert_eq!(member::error_of(&client.draw(&DrawFilters::default()).unwrap_err()), Some(MemberError::PickInProgress));
    w.fake.admin_next.lock().unwrap().push(refused(404, "nothingToPick"));
    assert_eq!(member::error_of(&client.draw(&DrawFilters::default()).unwrap_err()), Some(MemberError::NothingToPick));
    // the token revoked meanwhile: said so, the token stays until the owner logs out or in again
    w.fake.admin_next.lock().unwrap().push(refused(401, "invalidDesktopToken"));
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert!(s.logged_in);
    assert_eq!(s.error_code.as_deref(), Some("member-unauthorized"));
    assert!(s.error.unwrap().contains("重新登入"));
}

/// Nothing member mode does writes Trakt: every request to Trakt in these
/// flows is the gate's own history write; admin is never asked to write.
#[test]
fn member_mode_never_writes_trakt() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let client = member_cmds::client_of(&w.st, &db).unwrap();
    client.picks().unwrap();
    client.calendar("2026-11-29", 7, "zh").unwrap();
    client.draw(&DrawFilters::default()).unwrap();
    client.progress().unwrap();
    client.me().unwrap();
    let trakt_posts = w.http.requests().into_iter().filter(|r| r.url.starts_with(API) && r.method == Method::Post).count();
    assert_eq!(trakt_posts, 0);
    for r in admin_requests(&w) {
        assert!(!r.url.contains("watchlist") && !r.url.contains("watched") && !r.url.contains("history") && !r.url.contains("ratings"));
    }
}

// ------------------------------------------------------------------ fix 1 (review 1)

/// Fix 1, H1: logged in to the dev site, the owner (or anyone at the
/// keyboard) puts another https origin in 進階: refused, the token keeps
/// going to admin-dev only. An unknown site takes a custom admin, but its
/// token goes there only once a login bound it; the admin changed again
/// gets nothing until the next login. A path pasted as a base is refused.
#[test]
fn fix1_h1_a_custom_admin_never_gets_the_sites_token_unbound() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    for evil in ["https://evil.example", "https://admin-dev.example.test:8443", "https://admin.yohaneowo.com"] {
        let e = member_cmds::set_admin_base(&w.st, &db, evil).unwrap_err();
        assert!(e.contains("固定"), "{e}");
    }
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert!(s.admin_fixed && !s.admin_base_saved && !s.admin_rebind);
    assert_eq!(s.admin_base.as_deref(), Some("https://admin-dev.example.test"));
    // even a setting written some other way moves nothing
    let before = w.http.requests().len();
    db.set_setting(&member::admin_setting_key("https://dev.example.test:443"), "https://evil.example").unwrap();
    db.set_setting(member::S_ADMIN_BASE, "https://evil.example").unwrap();
    member_cmds::status_of(&w.st, &db, true).unwrap();
    member_cmds::flush_now(&w.st).unwrap();
    let requests = w.http.requests();
    assert!(requests[before..].iter().all(|r| r.url.starts_with("https://admin-dev.example.test/")), "unexpected destination after changing settings: {:?}", &requests[before..]);
    assert!(w.http.requests().iter().all(|r| !r.url.contains("evil")), "nothing went to the other origin");
    assert!(db.setting(member::S_ADMIN_BASE).unwrap().is_none(), "phase 3c's one setting is gone");
    member_cmds::logout(&w.st, &db).unwrap();

    // an unknown site: its custom admin, bound by the login
    let other = "https://other.example";
    let other_origin = "https://other.example:443";
    let admin_a = "https://admin-a.example";
    let admin_b = "https://admin-b.example";
    db.set_setting(site::S_SITE_BASE, other).unwrap();
    for bad in [format!("{admin_a}/api/v1/bot/desktop"), format!("{admin_a}/?x=1"), format!("{admin_a}#f"), "http://admin-a.example".into()] {
        let e = member_cmds::set_admin_base(&w.st, &db, &bad).unwrap_err();
        assert!(e.contains("網址"), "{bad}: {e}");
    }
    let s = member_cmds::set_admin_base(&w.st, &db, admin_a).unwrap();
    assert!(s.admin_base_saved && !s.admin_fixed && !s.admin_rebind, "no token yet: nothing to rebind");
    assert_eq!(db.setting(&member::admin_setting_key(other_origin)).unwrap().as_deref(), Some(admin_a), "kept for this site's origin");
    // the stand-in answers every origin: the login goes to admin-a, binds the token there
    let before = w.http.requests().len();
    let s = member_cmds::login(&w.st, &db, other, TOKEN, "x").unwrap();
    assert!(s.logged_in && !s.admin_rebind);
    assert_eq!(binding(&db, other_origin).map(|b| b.admin_origin).as_deref(), Some("https://admin-a.example:443"));
    let after_login: Vec<Request> = w.http.requests()[before..].to_vec();
    assert!(!after_login.is_empty() && after_login.iter().all(|r| r.url.starts_with("https://admin-a.example/")), "{after_login:?}");
    // the admin changed: the token stays bound to admin-a, nothing goes to admin-b
    let s = member_cmds::set_admin_base(&w.st, &db, admin_b).unwrap();
    assert!(s.admin_rebind, "the page says to log in again");
    assert_eq!(s.notify, Some(Notify::Rebind));
    let n = w.http.requests().len();
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert!(s.account.is_none() && s.admin_rebind);
    let e = member_cmds::calendar_of(&w.st, &db, Some("2026-11-29".into()), Some(7), None, true).unwrap_err();
    assert!(e.contains("重新登入"), "{e}");
    assert!(member_cmds::client_of(&w.st, &db).unwrap().picks().is_err());
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    assert_eq!(w.http.requests().len(), n, "nothing left for admin-b");
    // the owner logs in again (pastes the token): bound to admin-b, requests go there
    let s = member_cmds::login(&w.st, &db, other, TOKEN, "x").unwrap();
    assert!(!s.admin_rebind && s.account.is_some());
    assert_eq!(binding(&db, other_origin).map(|b| b.admin_origin).as_deref(), Some("https://admin-b.example:443"));
    assert!(w.http.requests()[n..].iter().all(|r| r.url.starts_with("https://admin-b.example/")));
    // 設定 → 彈幕 removing the token removes the binding too
    db.set_setting(site::S_SITE_BASE, other).unwrap();
    site::store_token(w.st.secrets.as_ref(), other, "").unwrap();
    member_cmds::on_token_removed(&db, other).unwrap();
    assert!(db.setting(&member::bound_setting_key(other_origin)).unwrap().is_none());
}

/// Fix 1, H3: a notification is sent only as the member it was made for.
/// Member A's write is queued while the server is down; A's token is
/// replaced by B's (設定 → 彈幕, or a new login) and B confirmed: A's event
/// is held, B's token never carries it; A back: sent. A write made while
/// the token is not confirmed, or whose Trakt is not the website's, makes
/// no notification at all — decided when the write ends.
#[test]
fn fix1_h3_a_notification_is_sent_only_as_the_member_it_was_made_for() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let plan_a = write_episode(&w, &db, 3);
    assert_eq!(queue_plan(&w, &db, plan_a).unwrap(), 1);
    w.fake.admin_next.lock().unwrap().push(refused(503, "desktopUnavailable"));
    assert_eq!(member_cmds::flush_now(&w.st).unwrap().retried, 1);
    assert!(watches_sent(&w).iter().all(|r| bearer(r).as_deref() == Some(TOKEN)));
    // member B's token takes the site's entry (as 設定 → 彈幕 does), B is who /me now names
    media_cmds::save_site(&w.st, &db, DEV, TOKEN_B).unwrap();
    *w.fake.me.lock().unwrap() = Some(me_b());
    let s = member_cmds::status_of(&w.st, &db, false).unwrap();
    assert_eq!(s.notify, Some(Notify::Unconfirmed), "a token saved anew is nobody's until /me is asked");
    assert_eq!(s.display_name, None, "fix 2: the old token's identity went with it");
    assert_eq!((s.queue.pending, s.queue.held), (0, 1), "A's event is held meanwhile");
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!((s.display_name.as_deref(), s.notify.as_ref()), (Some("B"), Some(&Notify::Ready)));
    assert_eq!((s.queue.pending, s.queue.held), (0, 1), "still A's, still held");
    let owner_b = member_cmds::current_owner(&w.st, &db).unwrap();
    assert_eq!(owner_b.as_ref().map(|o| o.member_id.as_str()), Some("member-b"));
    let r = member_cmds::flush_forced(&w.st, &db).unwrap();
    assert_eq!(r, anime_core::member::watch::Flush { held: 1, ..Default::default() });
    assert!(watches_sent(&w).iter().all(|r| bearer(r).as_deref() == Some(TOKEN)), "B's token never carried A's event");
    // B's own write is B's
    let plan_b = write_episode(&w, &db, 4);
    assert_eq!(queue_plan(&w, &db, plan_b).unwrap(), 1);
    let r = member_cmds::flush_forced(&w.st, &db).unwrap();
    assert_eq!((r.sent, r.held), (1, 1));
    let last = watches_sent(&w).last().unwrap().clone();
    assert_eq!((bearer(&last).as_deref(), last.body.as_ref().unwrap()["episode"].as_u64()), (Some(TOKEN_B), Some(4)));
    assert_eq!(last.body.as_ref().unwrap()["expectedMemberId"], "member-b");
    // A is back (A's token, /me names A): A's event goes out as A (立刻重送: its wait is not over yet)
    *w.fake.me.lock().unwrap() = Some(me_a());
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    let s = member_cmds::status_of(&w.st, &db, false).unwrap();
    assert_eq!((s.queue.pending, s.queue.held), (1, 0), "A's own again");
    let r = member_cmds::flush_forced(&w.st, &db).unwrap();
    assert_eq!((r.sent, r.held), (1, 0));
    let last = watches_sent(&w).last().unwrap().clone();
    assert_eq!((bearer(&last).as_deref(), last.body.as_ref().unwrap()["episode"].as_u64()), (Some(TOKEN), Some(3)));
    assert_eq!(last.body.as_ref().unwrap()["expectedMemberId"], "member-a");
    assert!(w.st.member.queue().is_empty());

    // the website's Trakt is not the app's: no notification is made, the page says so
    *w.fake.me.lock().unwrap() =
        Some(json!({"memberId": "member-a", "displayName": "Yohane", "trakt": {"username": "someone-else", "slug": "someone-else", "uuid": "uuid-someone"}, "device": null}));
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!(s.notify, Some(Notify::TraktMismatch));
    let note = s.notify_note.unwrap();
    assert!(note.contains("someone-else") && note.contains("owner") && note.contains("不送"), "{note}");
    assert_eq!(s.display_name.as_deref(), Some("Yohane"), "the name is still shown");
    let plan = write_episode(&w, &db, 5);
    assert_eq!(queue_plan(&w, &db, plan).unwrap(), 0, "decided at the write: not the member's Trakt");
    assert!(w.st.member.queue().is_empty());
    assert_eq!(store::get_plan(&db, plan).unwrap().status, "written", "the Trakt write itself is untouched");
    // no Trakt linked on the website at all
    *w.fake.me.lock().unwrap() = Some(json!({"memberId": "member-a", "displayName": "Yohane", "trakt": null}));
    assert_eq!(member_cmds::status_of(&w.st, &db, true).unwrap().notify, Some(Notify::NoTrakt));
    assert_eq!(queue_plan(&w, &db, write_episode(&w, &db, 6)).unwrap(), 0);
    // the app's own Trakt account changed after the identity was confirmed: not the member's Trakt any more
    *w.fake.me.lock().unwrap() = Some(me_a());
    assert_eq!(member_cmds::status_of(&w.st, &db, true).unwrap().notify, Some(Notify::Ready));
    store::set_account(&db, Some(("uuid-other", "other"))).unwrap();
    assert_eq!(member_cmds::status_of(&w.st, &db, false).unwrap().notify, Some(Notify::TraktMismatch));
    assert!(member_cmds::current_owner(&w.st, &db).unwrap().is_none());
}

// ------------------------------------------------------------------ fix 2 (review 2)

/// Fix 2, H1: a custom admin's binding is of one token set. The token saved
/// anew in 設定 → 彈幕 (the same site) is not bound: the page asks for a
/// new login, nothing — calendar, picks, the queue — goes to the admin
/// with the new token until the owner logs in again, which binds it.
#[test]
fn fix2_h1_a_token_saved_anew_in_danmaku_settings_voids_the_custom_admins_binding() {
    let w = world();
    let db = w.st.db().unwrap();
    let other = "https://other.example";
    let other_origin = "https://other.example:443";
    db.set_setting(site::S_SITE_BASE, other).unwrap();
    member_cmds::set_admin_base(&w.st, &db, "https://admin-a.example").unwrap();
    let s = member_cmds::login(&w.st, &db, other, TOKEN, "x").unwrap();
    assert!(s.logged_in && !s.admin_rebind && s.account.is_some());
    let bound_a = binding(&db, other_origin).unwrap();
    assert_eq!(bound_a.admin_origin, "https://admin-a.example:443");
    let plan = write_episode(&w, &db, 3);
    assert_eq!(queue_plan(&w, &db, plan).unwrap(), 1);
    w.fake.admin_next.lock().unwrap().push(refused(503, "desktopUnavailable"));
    assert_eq!(member_cmds::flush_now(&w.st).unwrap().retried, 1);
    let to_a = |w: &World| w.http.requests().into_iter().filter(|r| r.url.starts_with("https://admin-a.example/")).collect::<Vec<_>>();
    assert!(to_a(&w).iter().all(|r| bearer(r).as_deref() == Some(TOKEN)));
    let n = to_a(&w).len();
    // 設定 → 彈幕 saves another token for the same site
    media_cmds::save_site(&w.st, &db, other, TOKEN_B).unwrap();
    assert_eq!(binding(&db, other_origin), None, "the binding was the old token's");
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert!(s.logged_in && s.admin_rebind, "the page says to log in again");
    assert_eq!(s.notify, Some(Notify::Rebind));
    assert!(s.account.is_none() && s.display_name.is_none(), "nothing asked, the old identity gone");
    let e = member_cmds::calendar_of(&w.st, &db, Some("2026-11-29".into()), Some(7), None, true).unwrap_err();
    assert!(e.contains("重新登入"), "{e}");
    assert!(member::is_not_member(&member_cmds::client_of(&w.st, &db).unwrap().picks().unwrap_err()));
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    assert_eq!(member_cmds::flush_forced(&w.st, &db).unwrap().sent, 0);
    assert_eq!(to_a(&w).len(), n, "nothing left for admin-a with the new token");
    assert!(w.http.requests().iter().all(|r| bearer(r).as_deref() != Some(TOKEN_B)), "B's token went nowhere");
    // the owner logs in again (pastes the token): bound as the new token set, requests go
    let s = member_cmds::login(&w.st, &db, other, TOKEN_B, "x").unwrap();
    assert!(!s.admin_rebind && s.account.is_some());
    let bound_b = binding(&db, other_origin).unwrap();
    assert_eq!(bound_b.admin_origin, "https://admin-a.example:443");
    assert_ne!(bound_b.token_set, bound_a.token_set, "another token set");
    assert_eq!(Some(bound_b.token_set.as_str()), db.setting(&member::token_set_key(other_origin)).unwrap().as_deref());
    assert!(to_a(&w)[n..].iter().all(|r| bearer(r).as_deref() == Some(TOKEN_B)));
    // the old binding written back some other way does not fit the new token set
    db.set_setting(&member::bound_setting_key(other_origin), &bound_a.to_setting()).unwrap();
    let s = member_cmds::status_of(&w.st, &db, false).unwrap();
    assert!(s.admin_rebind);
    // a binding of fix 1's form (a bare origin) is no binding
    db.set_setting(&member::bound_setting_key(other_origin), "https://admin-a.example:443").unwrap();
    assert!(member_cmds::status_of(&w.st, &db, false).unwrap().admin_rebind);
}

/// Fix 2, H1 (the race, two threads): a member request is in flight with
/// the token it was made with; meanwhile the owner saves another token for
/// the site, changes the admin and logs in (binding the new token to the
/// new admin). The request in flight and the next request of the same
/// client carry the **old** token to the **old** admin, never the new token
/// — a client is a snapshot, nothing is read from the shared store later.
#[test]
fn fix2_h1_race_a_request_in_flight_never_picks_up_a_token_saved_meanwhile() {
    let w = world();
    let db = w.st.db().unwrap();
    let other = "https://other.example";
    db.set_setting(site::S_SITE_BASE, other).unwrap();
    member_cmds::set_admin_base(&w.st, &db, "https://admin-a.example").unwrap();
    member_cmds::login(&w.st, &db, other, TOKEN, "x").unwrap();
    let before = w.http.requests().len();
    // the first /picks of the old client is held at the stand-in
    let gate = Arc::new(Barrier::new(2));
    *w.fake.hold.lock().unwrap() = Some(("/picks?kind=anime".into(), gate.clone()));
    let st = w.st.clone();
    let worker = std::thread::spawn(move || {
        let db = st.db().unwrap();
        let client = member_cmds::client_of(&st, &db).unwrap();
        drop(db);
        client.picks().unwrap();
        // the same client, after the swap: the calendar
        client.calendar("2026-11-29", 7, "zh").unwrap();
    });
    gate.wait(); // the request has left with its token
                 // the swap: another token for the site (設定 → 彈幕), another admin, a login binding the new token there
    media_cmds::save_site(&w.st, &db, other, TOKEN_B).unwrap();
    member_cmds::set_admin_base(&w.st, &db, "https://admin-b.example").unwrap();
    let s = member_cmds::login(&w.st, &db, other, TOKEN_B, "x").unwrap();
    assert!(s.account.is_some() && !s.admin_rebind);
    gate.wait(); // let the old client go on
    worker.join().unwrap();
    let after: Vec<Request> = w.http.requests()[before..].to_vec();
    let to_a: Vec<&Request> = after.iter().filter(|r| r.url.starts_with("https://admin-a.example/")).collect();
    let to_b: Vec<&Request> = after.iter().filter(|r| r.url.starts_with("https://admin-b.example/")).collect();
    assert_eq!(to_a.len(), 2, "the picks held and the calendar after it: {after:?}");
    assert!(to_a.iter().all(|r| bearer(r).as_deref() == Some(TOKEN)), "the old client carries the token it was made with: {to_a:?}");
    assert!(to_a.iter().any(|r| r.url.contains("/calendar?")));
    assert!(!to_b.is_empty() && to_b.iter().all(|r| bearer(r).as_deref() == Some(TOKEN_B)), "the new token goes to the new admin only: {to_b:?}");
}

/// Fix 2, H3 (the race, two threads): A's three events are being sent;
/// while the first is at the server, the owner saves B's token for the site
/// (設定 → 彈幕). The round stops: the two left are held, tried neither
/// with A's old token nor with B's — not even after B is confirmed; they go
/// out only once A is back, each naming A and the Trakt uuid.
#[test]
fn fix2_h3_race_a_token_swapped_mid_round_holds_the_rest_and_never_carries_them() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    assert!(sync::record_progress(&db, w.work, 3, 93.0).unwrap());
    assert!(sync::record_progress(&db, w.work, 4, 93.0).unwrap());
    let (plan, snapshot) = write_episode_as(&w, &db, 5);
    assert_eq!(snapshot.as_ref().map(|s| s.owner.member_id.as_str()), Some("member-a"));
    assert_eq!(member_cmds::queue_plan(&w.st, &db, plan, snapshot.as_ref()).unwrap(), 3);
    // the first POST /watches is held at the stand-in
    let gate = Arc::new(Barrier::new(2));
    *w.fake.hold.lock().unwrap() = Some(("/watches".into(), gate.clone()));
    let st = w.st.clone();
    let worker = std::thread::spawn(move || member_cmds::flush_now(&st).unwrap());
    gate.wait(); // the first event has left with A's token
                 // the swap, while the round runs: B's token takes the site's entry (設定 → 彈幕 touches no queue)
    media_cmds::save_site(&w.st, &db, DEV, TOKEN_B).unwrap();
    *w.fake.me.lock().unwrap() = Some(me_b());
    gate.wait(); // let the round go on
    let r = worker.join().unwrap();
    assert_eq!((r.sent, r.held, r.retried, r.stopped_on.as_deref()), (1, 2, 0, Some(anime_core::member::watch::CREDENTIALS_CHANGED)), "{r:?}");
    let sent = watches_sent(&w);
    assert_eq!(sent.len(), 1, "the one in flight only");
    assert_eq!(bearer(&sent[0]).as_deref(), Some(TOKEN));
    assert_eq!((sent[0].body.as_ref().unwrap()["episode"].as_u64(), sent[0].body.as_ref().unwrap()["expectedMemberId"].as_str()), (Some(3), Some("member-a")));
    // B confirmed afterwards: the two left are A's, untried, held
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!((s.display_name.as_deref(), s.notify.as_ref()), (Some("B"), Some(&Notify::Ready)));
    assert_eq!((s.queue.pending, s.queue.held), (0, 2));
    assert!(s.queue.items.iter().all(|p| p.attempts == 0 && p.owner.as_ref().map(|o| o.member_id.as_str()) == Some("member-a")));
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    assert_eq!(member_cmds::flush_forced(&w.st, &db).unwrap().held, 2);
    assert_eq!(watches_sent(&w).len(), 1, "nothing went with B's token");
    // A is back: the two go out as A
    *w.fake.me.lock().unwrap() = Some(me_a());
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    let r = member_cmds::flush_forced(&w.st, &db).unwrap();
    assert_eq!((r.sent, r.held), (2, 0));
    let sent = watches_sent(&w);
    assert_eq!(sent.len(), 3);
    for r in &sent[1..] {
        assert_eq!(bearer(r).as_deref(), Some(TOKEN));
        let b = r.body.as_ref().unwrap();
        assert_eq!((b["expectedMemberId"].as_str(), b["traktUuid"].as_str()), (Some("member-a"), Some("uuid-owner")));
    }
    assert_eq!(sent[1..].iter().map(|r| r.body.as_ref().unwrap()["episode"].as_u64().unwrap()).collect::<Vec<_>>(), vec![4, 5]);
}

/// Fix 2, H3: whose a write's notifications are is fixed before the write
/// starts. A is confirmed when the write begins; by the time it ends B
/// (same Trakt account) is confirmed: the events are A's — held while B is
/// confirmed, never B's.
#[test]
fn fix2_h3_the_snapshot_is_taken_before_the_write_starts() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    assert!(sync::record_progress(&db, w.work, 3, 93.0).unwrap());
    let trakt = w.st.trakt(&db).unwrap();
    let plan = match sync::prepare_plan(&db, &trakt, w.work).unwrap() {
        Prepared::Plan { plan } => plan,
        other => panic!("{other:?}"),
    };
    db.set_setting(gate::LIVE_WRITE_SETTING, "true").unwrap();
    // as the command does: the snapshot first
    let snapshot = member_cmds::write_snapshot(&w.st, &db).unwrap().expect("A is confirmed");
    assert_eq!(snapshot.owner.member_id, "member-a");
    // while Trakt is written (here: between the snapshot and the gate), the token becomes B's and B is confirmed
    media_cmds::save_site(&w.st, &db, DEV, TOKEN_B).unwrap();
    *w.fake.me.lock().unwrap() = Some(me_b());
    assert_eq!(member_cmds::status_of(&w.st, &db, true).unwrap().notify, Some(Notify::Ready));
    assert_eq!(member_cmds::current_owner(&w.st, &db).unwrap().unwrap().member_id, "member-b");
    assert!(matches!(gate::confirm_live(&db, &trakt, plan.id, &plan.hash).unwrap(), gate::Outcome::Written { .. }));
    member_cmds::after_live_write(&w.st, &db, plan.id, Some(snapshot));
    let s = member_cmds::status_of(&w.st, &db, false).unwrap();
    assert_eq!((s.queue.pending, s.queue.held), (0, 1), "A's, held while B is confirmed");
    assert_eq!(s.queue.items[0].owner.as_ref().unwrap().member_id, "member-a");
    assert_eq!(member_cmds::flush_forced(&w.st, &db).unwrap().held, 1);
    assert!(watches_sent(&w).is_empty(), "B's token never carried it");
    // no snapshot (not a member when the write started): nothing is queued, whoever is confirmed now
    let plan2 = write_episode(&w, &db, 4);
    assert_eq!(member_cmds::queue_plan(&w.st, &db, plan2, None).unwrap(), 0);
}

/// Fix 2, H3: the Trakt linked on the website and the app's own are the same
/// account only by Trakt's fixed id (uuid). A website Trakt whose display
/// name is the local account's name but whose uuid is another's is another
/// account; an admin whose `/me` sends no uuid cannot be compared (said so,
/// nothing queued); a uuid match with another name is the same account.
#[test]
fn fix2_h3_the_trakt_account_is_matched_by_uuid_never_by_name() {
    let w = world();
    let db = w.st.db().unwrap();
    // the impostor: "owner" by name, another uuid
    *w.fake.me.lock().unwrap() = Some(json!({"memberId": "member-a", "displayName": "Yohane", "trakt": {"username": "owner", "slug": "owner", "uuid": "uuid-someone"}}));
    let s = member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    assert_eq!(s.notify, Some(Notify::TraktMismatch), "the same name proves nothing");
    assert!(s.notify_note.as_deref().unwrap().contains("帳號 ID"), "{:?}", s.notify_note);
    assert_eq!(queue_plan(&w, &db, write_episode(&w, &db, 3)).unwrap(), 0);
    assert!(member_cmds::current_owner(&w.st, &db).unwrap().is_none());
    // an admin before fix 2: no uuid
    *w.fake.me.lock().unwrap() = Some(json!({"memberId": "member-a", "displayName": "Yohane", "trakt": {"username": "owner", "slug": "owner"}}));
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!(s.notify, Some(Notify::NoUuid));
    assert!(s.notify_note.as_deref().unwrap().contains("uuid"), "{:?}", s.notify_note);
    assert_eq!((s.display_name.as_deref(), s.member_trakt.as_deref()), (Some("Yohane"), Some("owner")), "the name is still shown");
    assert_eq!(queue_plan(&w, &db, write_episode(&w, &db, 4)).unwrap(), 0);
    assert!(member_cmds::current_owner(&w.st, &db).unwrap().is_none());
    assert!(w.st.member.queue().is_empty() && watches_sent(&w).is_empty());
    // the same uuid under another display name: the same account
    *w.fake.me.lock().unwrap() =
        Some(json!({"memberId": "member-a", "displayName": "Yohane", "trakt": {"username": "Renamed On Trakt", "slug": "renamed-on-trakt", "uuid": "uuid-owner"}}));
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!(s.notify, Some(Notify::Ready));
    assert_eq!(s.member_trakt.as_deref(), Some("Renamed On Trakt"));
    let plan = write_episode(&w, &db, 5);
    assert_eq!(queue_plan(&w, &db, plan).unwrap(), 1);
    assert_eq!(member_cmds::flush_now(&w.st).unwrap().sent, 1);
    let sent = watches_sent(&w);
    assert_eq!(sent.len(), 1);
    let b = sent[0].body.as_ref().unwrap();
    assert_eq!((b["expectedMemberId"].as_str(), b["traktUuid"].as_str(), b["episode"].as_u64()), (Some("member-a"), Some("uuid-owner"), Some(5)));
    // the identity file keeps the uuid, never the token
    let kept = db.setting(&member::identity_setting_key("https://dev.example.test:443")).unwrap().unwrap();
    assert!(kept.contains("\"member_trakt_uuid\":\"uuid-owner\"") && !kept.contains("ydt_"), "{kept}");
}

/// Fix 1, H3: an admin without `/me` (404): the page says the server does
/// not support it yet, the member's name cannot be shown, nothing is queued
/// or sent; the calendar and the picks still work.
#[test]
fn fix1_h3_without_me_on_the_server_nothing_is_queued() {
    let w = world();
    let db = w.st.db().unwrap();
    *w.fake.me.lock().unwrap() = None;
    let s = member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    assert!(s.logged_in && s.account.is_some() && s.error.is_none(), "a missing /me is not an error of the token");
    assert_eq!(s.notify, Some(Notify::Unsupported));
    assert!(s.notify_note.as_deref().unwrap().contains("伺服器尚未支援"), "{:?}", s.notify_note);
    assert!(s.display_name.is_none());
    let plan = write_episode(&w, &db, 3);
    assert_eq!(queue_plan(&w, &db, plan).unwrap(), 0);
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Default::default());
    assert!(w.st.member.queue().is_empty() && watches_sent(&w).is_empty());
    assert_eq!(member_cmds::calendar_of(&w.st, &db, Some("2026-11-29".into()), Some(7), None, false).unwrap().window.items.len(), 1, "the calendar still works");
    // /me deployed later: the next 重新確認 picks it up
    *w.fake.me.lock().unwrap() = Some(me_a());
    let s = member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!((s.notify, s.display_name.as_deref()), (Some(Notify::Ready), Some("Yohane")));
    assert_eq!(queue_plan(&w, &db, write_episode(&w, &db, 4)).unwrap(), 1);
}

/// 3b + 3c: the 統計 page's 「開啟 MovieHub」 follows member mode, not the
/// bare token. No token: no. A token pasted in 設定 → 彈幕 alone: no (nobody
/// confirmed). A login whose admin has no `/me`: no. A login `/me`
/// confirmed: yes — also when the website's Trakt is not the app's (that
/// gates the notifications only). A token saved anew: no until confirmed
/// again; logged in again: yes. Logout: no. The view asks no network.
#[test]
fn merge_3bc_the_stats_pages_member_button_follows_the_confirmed_member() {
    use crate::stats_cmds;
    use anime_core::stats::{Range, Scope};
    let w = world();
    let db = w.st.db().unwrap();
    let member = |db: &Db| stats_cmds::stats_view_of(&w.st, db, Range::Season, Scope::Shelf).unwrap().member;
    assert!(!member(&db), "no token");
    assert!(!member_cmds::is_member(&w.st, &db).unwrap());
    // a token pasted in 設定 → 彈幕: logged in, nobody confirmed
    media_cmds::save_site(&w.st, &db, DEV, TOKEN).unwrap();
    let s = member_cmds::status_of(&w.st, &db, false).unwrap();
    assert!(s.logged_in && s.notify == Some(Notify::Unconfirmed), "{:?}", s.notify);
    assert!(!member(&db), "a token alone is not a member");
    // a login against an admin without /me
    *w.fake.me.lock().unwrap() = None;
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    assert_eq!(member_cmds::status_of(&w.st, &db, false).unwrap().notify, Some(Notify::Unsupported));
    assert!(!member(&db), "an admin without /me confirms nobody");
    // /me deployed: 重新確認 confirms whose the token is
    *w.fake.me.lock().unwrap() = Some(me_a());
    assert_eq!(member_cmds::status_of(&w.st, &db, true).unwrap().notify, Some(Notify::Ready));
    assert!(member(&db), "confirmed: a member");
    // the website's Trakt is not the app's: still a member of the website
    store::set_account(&db, Some(("uuid-someone-else", "someone"))).unwrap();
    assert_eq!(member_cmds::status_of(&w.st, &db, false).unwrap().notify, Some(Notify::TraktMismatch));
    assert!(member(&db), "the Trakt mismatch gates the notifications, not the membership");
    store::set_account(&db, Some(("uuid-owner", "owner"))).unwrap();
    // a token saved anew in 設定 → 彈幕 is nobody's until /me is asked again
    media_cmds::save_site(&w.st, &db, DEV, TOKEN_B).unwrap();
    assert_eq!(member_cmds::status_of(&w.st, &db, false).unwrap().notify, Some(Notify::Unconfirmed));
    assert!(!member(&db), "a new token, not confirmed");
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    assert!(member(&db));
    // the view asks nothing over the network for this
    let n = w.http.requests().len();
    assert!(member(&db));
    assert_eq!(w.http.requests().len(), n, "no request for the member flag");
    // logout
    member_cmds::logout(&w.st, &db).unwrap();
    assert!(!member(&db), "logged out");
    let v = stats_cmds::stats_view_of(&w.st, &db, Range::Season, Scope::Shelf).unwrap();
    assert_eq!(v.moviehub_url, format!("{DEV}/moviehub"));
}

/// Fix 1, H4: the gate sends episodes 8 and 9, Trakt answers 201 with
/// episode 9 under `not_found` (one added): only episode 8 is told to the
/// server; the write itself is what the gate says it is.
#[test]
fn fix1_h4_an_episode_trakt_could_not_find_is_not_told() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    w.fake.missing.lock().unwrap().insert(9);
    assert!(sync::record_progress(&db, w.work, 8, 93.0).unwrap());
    let plan_id = write_episode(&w, &db, 9);
    assert_eq!(w.fake.watched.lock().unwrap().iter().copied().collect::<Vec<_>>(), vec![8], "Trakt took 8 only");
    let log: Vec<_> = store::write_log(&db, Some(plan_id)).unwrap().into_iter().filter(|r| r.path == SYNC_HISTORY).collect();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].outcome.as_deref(), Some("sent"), "the gate's own verdict for a 2xx");
    assert_eq!(log[0].response.as_ref().unwrap()["added"]["episodes"], 1);
    assert_eq!(queue_plan(&w, &db, plan_id).unwrap(), 1, "one event, not two");
    let q = w.st.member.queue().status(member_cmds::current_owner(&w.st, &db).unwrap().as_ref());
    assert_eq!(q.items[0].event.episode, Some(8));
    assert_eq!(member_cmds::flush_now(&w.st).unwrap().sent, 1);
    let sent = watches_sent(&w);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body.as_ref().unwrap()["episode"], 8);
    // everything not found: nothing told
    w.fake.missing.lock().unwrap().extend([10, 11]);
    assert!(sync::record_progress(&db, w.work, 10, 93.0).unwrap());
    let plan2 = write_episode(&w, &db, 11);
    assert_eq!(queue_plan(&w, &db, plan2).unwrap(), 0);
    assert_eq!(watches_sent(&w).len(), 1);
}

// ------------------------------------------------------------ fix 3 (review 3, High 1): the two senders

/// How long a thread may take before the test calls it stuck. Generous: a
/// loaded machine, debug build; a deadlock never ends, so any bound finds it.
const STUCK_AFTER: Duration = Duration::from_secs(30);

/// `f` on its own thread; the result comes through the receiver (the test
/// waits with a timeout, never `join`s a thread that may never end).
fn on_a_thread<T: Send + 'static>(name: &str, f: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .unwrap();
    rx
}

/// Fix 3 (review 3, High 1): the owner presses 立刻重送 while the background
/// sender wakes. On 6250873 the manual round held the queue lock while it
/// asked whether its credential was still the one of record (the
/// credentials lock), and the background round held the credentials lock
/// while it asked the queue what was due (the queue lock): both waited for
/// ever. The two probes put each thread exactly there — the manual round at
/// its first `still_current`, the background round between the owner and
/// `has_due` — and one barrier lets them go on together. The test fails by
/// timeout rather than hanging. Fixed: the manual round holds no queue lock
/// while it asks, so it waits for the credentials lock and gets it; the
/// background round finds the round lock taken and says so; the three
/// events go out once each, with A's token.
#[test]
fn fix3_h1_race_a_manual_resend_and_the_background_sender_never_lock_each_other() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    assert!(sync::record_progress(&db, w.work, 3, 93.0).unwrap());
    assert!(sync::record_progress(&db, w.work, 4, 93.0).unwrap());
    let (plan, snapshot) = write_episode_as(&w, &db, 5);
    assert_eq!(member_cmds::queue_plan(&w.st, &db, plan, snapshot.as_ref()).unwrap(), 3);
    // the interleaving: both at the review's spot (b1); the manual round does not go on past its second
    // event before the background round has returned (b2), so what the background round saw is fixed
    let b1 = Arc::new(Barrier::new(2));
    let b2 = Arc::new(Barrier::new(2));
    let (at_spot_tx, at_spot) = mpsc::channel::<()>();
    {
        let mut p = w.st.member.probes.lock().unwrap();
        let (b, once) = (b1.clone(), Arc::new(AtomicBool::new(false)));
        p.before_has_due = Some(Arc::new(move || {
            if !once.swap(true, Ordering::SeqCst) {
                b.wait();
            }
        }));
        let (b1c, b2c, n) = (b1.clone(), b2.clone(), Arc::new(AtomicUsize::new(0)));
        p.before_still_current = Some(Arc::new(move || match n.fetch_add(1, Ordering::SeqCst) {
            0 => {
                at_spot_tx.send(()).unwrap();
                b1c.wait();
            }
            1 => {
                b2c.wait();
            }
            _ => {}
        }));
    }
    // 1. the owner presses 立刻重送: the snapshot is taken, the round starts, the first event asks still_current
    let st = w.st.clone();
    let manual = on_a_thread("manual", move || {
        let db = st.db().unwrap();
        member_cmds::flush_forced(&st, &db).unwrap()
    });
    at_spot.recv_timeout(STUCK_AFTER).expect("the manual round should reach its first still_current");
    // 2. the background sender wakes: owner under the credentials lock, then has_due
    let st = w.st.clone();
    let background = on_a_thread("background", move || {
        let r = member_cmds::flush_now(&st).unwrap();
        b2.wait();
        r
    });
    let bg = background.recv_timeout(STUCK_AFTER).expect("deadlock: the background round (credentials lock, then the queue) never returned");
    let man = manual.recv_timeout(STUCK_AFTER).expect("deadlock: the manual round (the queue, then the credentials lock) never returned");
    assert_eq!(bg, Flush { stopped_on: Some(ROUND_RUNNING.into()), ..Flush::default() }, "the background round found the manual round running and did nothing");
    assert_eq!(man, Flush { sent: 3, ..Flush::default() }, "the manual round sent everything");
    let sent = watches_sent(&w);
    assert_eq!(sent.iter().map(|r| r.body.as_ref().unwrap()["episode"].as_u64().unwrap()).collect::<Vec<_>>(), vec![3, 4, 5], "each once, in order");
    assert!(sent.iter().all(|r| bearer(r).as_deref() == Some(TOKEN)));
    assert!(w.st.member.queue().is_empty());
    assert_eq!(member_cmds::flush_now(&w.st).unwrap(), Flush::default(), "nothing left");
}

/// Fix 3: 立刻重送 and the background sender fired many times at once, by
/// six threads over a slow stand-in. Every round ends within the bound,
/// every event is sent exactly once (the round lock: no two rounds try the
/// same event), the rounds that found another one running say so and
/// change nothing, and the queue is empty at the end.
#[test]
fn fix3_h1_stress_many_manual_and_background_rounds_at_once_send_every_event_once() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let owner = member_cmds::current_owner(&w.st, &db).unwrap().expect("A is confirmed");
    const EVENTS: u32 = 30;
    let events: Vec<WatchEvent> = (1..=EVENTS)
        .map(|i| WatchEvent {
            event_id: format!("stress-{i}"),
            kind: "episode".into(),
            trakt_id: Some(SHOW),
            bangumi_id: Some(7),
            season: Some(1),
            episode: Some(i),
            title: Some("テスト".into()),
            watched_at: "2026-11-29T10:00:00+08:00".into(),
        })
        .collect();
    assert_eq!(w.st.member.queue().enqueue(events, &owner).unwrap(), EVENTS as usize);
    *w.fake.delay.lock().unwrap() = Some(Duration::from_millis(2));
    // 3 manual + 3 background threads, 25 rounds each, fired as fast as they come back
    let mut waits = vec![];
    for i in 0..6 {
        let st = w.st.clone();
        let manual = i % 2 == 0;
        waits.push(on_a_thread(if manual { "manual" } else { "background" }, move || {
            let db = st.db().unwrap();
            (0..25)
                .map(|_| {
                    let r = if manual { member_cmds::flush_forced(&st, &db) } else { member_cmds::flush_now(&st) };
                    std::thread::yield_now();
                    r.unwrap()
                })
                .collect::<Vec<Flush>>()
        }));
    }
    let mut rounds: Vec<Flush> = vec![];
    for (i, rx) in waits.into_iter().enumerate() {
        rounds.extend(rx.recv_timeout(STUCK_AFTER).unwrap_or_else(|_| panic!("thread {i} never finished its rounds")));
    }
    assert_eq!(rounds.len(), 150);
    let sent: usize = rounds.iter().map(|r| r.sent).sum();
    let told_running = rounds.iter().filter(|r| r.stopped_on.as_deref() == Some(ROUND_RUNNING)).count();
    assert_eq!(sent, EVENTS as usize, "every event sent, once: {rounds:?}");
    assert!(rounds.iter().all(|r| r.duplicates == 0 && r.retried == 0 && r.dropped == 0 && r.held == 0), "{rounds:?}");
    assert!(rounds.iter().all(|r| r.stopped_on.is_none() || r.stopped_on.as_deref() == Some(ROUND_RUNNING)), "{rounds:?}");
    assert!(told_running >= 1, "with six senders at once some must have found a round running: {rounds:?}");
    assert!(
        rounds.iter().filter(|r| r.stopped_on.as_deref() == Some(ROUND_RUNNING)).all(|r| *r == Flush { stopped_on: r.stopped_on.clone(), ..Flush::default() }),
        "a round told to wait changes nothing"
    );
    let posted = watches_sent(&w);
    let ids: BTreeSet<String> = posted.iter().map(|r| r.body.as_ref().unwrap()["eventId"].as_str().unwrap().to_string()).collect();
    assert_eq!((posted.len(), ids.len()), (EVENTS as usize, EVENTS as usize), "no event left twice");
    assert!(posted.iter().all(|r| bearer(r).as_deref() == Some(TOKEN)));
    assert!(w.st.member.queue().is_empty());
}

/// The calendar of the week asked, `refresh` as given.
fn week(w: &World, db: &Db, refresh: bool) -> Result<member_cmds::MemberCalendar, String> {
    member_cmds::calendar_of(&w.st, db, Some("2026-11-29".into()), Some(7), None, refresh)
}

/// admin down for the next request
fn admin_down(w: &World) {
    w.fake.admin_next.lock().unwrap().push(Response { status: 502, headers: vec![], body: "<html>bad gateway</html>".into() });
}

/// 3c-M5 (review 1): the calendar cache is the confirmed member's own. A
/// logs in and loads the week; B logs in on the same computer, same admin:
/// with admin down B gets an error, never A's window; B's own window is
/// cached and shown stale offline to B (the same member offline still sees
/// their own). Even a token whose `/me` now names another member (same
/// token set, nothing forgotten) does not read the first member's window:
/// the key has the member. The status names the token set (3c-M8), a new
/// one per login, none logged out.
#[test]
fn m5_two_members_never_see_each_others_cached_calendar() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let a_set = member_cmds::status_of(&w.st, &db, false).unwrap().token_set;
    assert!(a_set.is_some());
    let a = week(&w, &db, false).unwrap();
    assert_eq!(a.window.items[0].show_title, "转生贵族");
    // A offline: A's own window, stale (the behavior kept)
    admin_down(&w);
    let c = week(&w, &db, true).unwrap();
    assert!(c.stale && c.window.items[0].show_title == "转生贵族");
    // B logs in (another token, /me says member B)
    *w.fake.me.lock().unwrap() = Some(me_b());
    let s = member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    assert_eq!(s.display_name.as_deref(), Some("B"));
    assert!(s.token_set.is_some() && s.token_set != a_set, "a new token set: {:?} / {a_set:?}", s.token_set);
    admin_down(&w);
    let e = week(&w, &db, false).expect_err("B, admin down: an error, never A's cached window");
    assert!(e.contains("member-upstream"), "{e}");
    // B's own window, then B offline: B's, stale
    assert_eq!(week(&w, &db, false).unwrap().window.items[0].show_title, CAL_B);
    admin_down(&w);
    let c = week(&w, &db, true).unwrap();
    assert!(c.stale && c.window.items[0].show_title == CAL_B, "{:?}", c.window.items);
    // the same token, /me now says member A: B's window is not A's (the key has the member, nothing was forgotten)
    *w.fake.me.lock().unwrap() = Some(me_a());
    member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!(member_cmds::status_of(&w.st, &db, false).unwrap().display_name.as_deref(), Some("Yohane"));
    admin_down(&w);
    assert!(week(&w, &db, false).is_err(), "another member by the same token: B's cached window is not shown");
}

/// 3c-M5: after logout no IPC call returns a cached window — not with
/// admin down, not without a token, not with a token pasted in 設定 → 彈幕
/// that nobody confirmed, and not for an admin without `/me` (nobody to
/// own a cache: the window comes live or not at all).
#[test]
fn m5_after_logout_the_calendar_ipc_returns_no_cached_window() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    week(&w, &db, false).unwrap();
    let asked = || admin_requests(&w).iter().filter(|r| r.url.contains("/calendar?")).count();
    let n = asked();
    let s = member_cmds::logout(&w.st, &db).unwrap();
    assert!(!s.logged_in && s.token_set.is_none());
    let e = week(&w, &db, false).expect_err("logged out: no window");
    assert!(e.contains("還沒登入會員"), "{e}");
    assert_eq!(asked(), n, "nothing sent without a token");
    // the same token pasted in 設定 → 彈幕: nobody confirmed it — nothing cached is read, admin down is an error
    media_cmds::save_site(&w.st, &db, DEV, TOKEN).unwrap();
    assert_eq!(member_cmds::status_of(&w.st, &db, false).unwrap().notify, Some(Notify::Unconfirmed));
    admin_down(&w);
    assert!(week(&w, &db, false).is_err(), "an unconfirmed token reads no cache");
    // a live window for an unconfirmed token is shown but not kept
    assert_eq!(week(&w, &db, false).unwrap().window.items.len(), 1);
    admin_down(&w);
    assert!(week(&w, &db, true).is_err(), "not kept for nobody");
    // an admin without /me: same
    *w.fake.me.lock().unwrap() = None;
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    assert_eq!(member_cmds::status_of(&w.st, &db, false).unwrap().notify, Some(Notify::Unsupported));
    assert_eq!(week(&w, &db, false).unwrap().window.items.len(), 1, "the calendar still works live");
    admin_down(&w);
    assert!(week(&w, &db, true).is_err(), "nobody confirmed: nothing cached");
    // confirmed again: cached, and logout drops it from the database too
    *w.fake.me.lock().unwrap() = Some(me_a());
    member_cmds::status_of(&w.st, &db, true).unwrap();
    week(&w, &db, false).unwrap();
    assert!(week(&w, &db, false).is_ok_and(|c| !c.stale), "cached");
    member_cmds::logout(&w.st, &db).unwrap();
    assert_eq!(db.cache_delete_prefix("member_calendar:").unwrap(), 0, "logout left no calendar in the cache table");
    // a version before the fix left a window under the old key (admin, date, days, language): never read
    login(&w, &db);
    db.cache_put("member_calendar:https://admin-dev.example.test:2026-11-29:7:zh", r#"{"items":[],"updated_at":null}"#).unwrap();
    admin_down(&w);
    assert!(week(&w, &db, false).is_err(), "the old key is nobody's: not shown");
}

/// 觀影統計: the kept numbers are answered at once and only to the member
/// they are of; an old admin, a stranger and a logout have none.
#[test]
fn the_websites_statistics_are_kept_for_their_member_only() {
    let w = world();
    let db = w.st.db().unwrap();
    let read = |refresh| member_cmds::statistics_of(&w.st, &db, refresh);
    let watched = |refresh| read(refresh).unwrap().map(|s| (s.statistics.anime.unwrap().watched, s.stale, s.error.is_some()));
    let asked = || admin_requests(&w).iter().filter(|r| r.url.ends_with("/statistics")).count();
    assert_eq!(watched(true), None, "not logged in");
    assert_eq!(asked(), 0);
    login(&w, &db);
    assert_eq!(watched(false), Some((386, false, false)));
    assert_eq!(watched(false), Some((386, false, false)));
    assert_eq!(asked(), 1, "the second from the cache");
    // an hour later: at once, marked; asked only when told to
    rusqlite::Connection::open(w._tmp.path().join(crate::state::DB_FILE))
        .unwrap()
        .execute("UPDATE cache SET fetched_at = '2026-01-01T00:00:00Z' WHERE key LIKE 'member_statistics:%'", [])
        .unwrap();
    assert_eq!(watched(false), Some((386, true, false)));
    assert_eq!(asked(), 1);
    admin_down(&w);
    assert_eq!(watched(true), Some((386, true, true)), "admin down: the numbers kept, and why");
    assert_eq!(watched(true), Some((386, false, false)));
    // an admin without the route: the app's own numbers; another port of the same site keeps its own
    let key: String = rusqlite::Connection::open(w._tmp.path().join(crate::state::DB_FILE))
        .unwrap()
        .query_row("SELECT key FROM cache WHERE key LIKE 'member_statistics:%'", [], |r| r.get(0))
        .unwrap();
    let other = format!("{key}:8443");
    db.cache_put(&other, "{}").unwrap();
    w.fake.admin_next.lock().unwrap().push(refused(404, "Not Found"));
    assert_eq!(watched(true), None);
    assert!(db.cache_get(&key).unwrap().is_none());
    assert!(db.cache_get(&other).unwrap().is_some());
    let before = asked();
    assert_eq!(watched(false), Some((386, false, false)));
    assert_eq!(asked(), before + 1, "nothing was left to answer from");
    // B never sees A's
    *w.fake.me.lock().unwrap() = Some(me_b());
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    admin_down(&w);
    assert!(read(false).is_err(), "nothing kept for B, admin down");
    assert_eq!(watched(false), Some((7, false, false)));
    member_cmds::logout(&w.st, &db).unwrap();
    assert_eq!(watched(false), None);
    assert_eq!(db.cache_delete_prefix("member_statistics:").unwrap(), 0, "logout left none in the cache table");
}

/// 3c-M5 (two threads): A's calendar request is at admin when the owner
/// logs out and B logs in. A gets the answer, but it must never reach
/// the calendar cache or appear in B's offline view.
#[test]
fn m5_race_a_window_that_comes_back_after_logout_is_not_kept() {
    let w = world();
    let db = w.st.db().unwrap();
    login(&w, &db);
    let gate = Arc::new(Barrier::new(2));
    *w.fake.hold.lock().unwrap() = Some(("/calendar?".into(), gate.clone()));
    let st = w.st.clone();
    let worker = on_a_thread("calendar", move || {
        let db = st.db().unwrap();
        member_cmds::calendar_of(&st, &db, Some("2026-11-29".into()), Some(7), None, true)
    });
    gate.wait(); // A's request has left
    member_cmds::logout(&w.st, &db).unwrap();
    *w.fake.me.lock().unwrap() = Some(me_b());
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    gate.wait();
    let c = worker.recv_timeout(STUCK_AFTER).expect("the calendar request never returned").unwrap();
    assert_eq!(c.window.items[0].show_title, "转生贵族", "A's request, A's answer");
    assert_eq!(db.cache_delete_prefix("member_calendar:").unwrap(), 0, "A's late reply was cached after logout");
    admin_down(&w);
    assert!(week(&w, &db, false).is_err(), "B: A's late window was not kept");
}
