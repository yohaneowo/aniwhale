//! 放映廳 (phase 3d part 1, docs/phase3d-1-spec.md §7.1, §7.3, §7.4, §10.3)
//! through the app's own code: the website (admin `/me` and the theater API)
//! is a stand-in behind the app's HTTP transport, the edge is a stand-in
//! behind the proxy's upstream, mpv is the stand-in of `crate::testkit`.
//! Nothing leaves the machine.
//!
//! What is checked: outside member mode every command answers
//! `theater-not-member` and asks nothing; a play asks `plans` with the
//! owner's `ack` and the member, starts mpv on the local proxy's URL with
//! the preload limits, serves the edge's bytes with the media cookie, and
//! its end goes out with `played` while nothing of it is journaled or
//! written to SQLite but its resume row; pressed again it comes to the
//! front; `renew` repeats a report not taken and counts only the seconds
//! actually played; a refusal of `renew` stops the play with why; the
//! position of one play is where the next one starts; past the link's 6
//! hours `end` goes out before the note; no play starts while Trakt is
//! written to; a purchase to confirm is `theater-confirm-required` and
//! nothing starts.

use crate::media_cmds;
use crate::member_cmds;
use crate::plays;
use crate::state::AppState;
use crate::testkit::{self, wait};
use crate::theater::{self, AckArgs, HoldingArgs, PlayArgs, Timing, NOT_MEMBER, PRELOAD, SIX_HOURS_NOTE};
use anime_core::danmaku::site;
use anime_core::http::{json_response, Method, Recorder, Request, Response};
use anime_core::member::theater::{theater_error_of, TheaterError};
use anime_core::member::theater_proxy::{Upstream, UpstreamAnswer, UpstreamDown};
use anime_core::player;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
/// member B's token (phase 3d D5)
const TOKEN_B: &str = "ydt_BBBB456789abcdefghijklmnopqrstuvwxyzABCDEFG";
const DEV: &str = "https://dev.example.test";
const ADMIN: &str = "https://admin-dev.example.test/api/v1/bot/desktop";
const THEATER: &str = "https://dev.example.test/api/desktop/theater";
const ITEM: &str = "0123456789abcdef0123456789abcdef";
const SOURCE: &str = "fedcba9876543210fedcba9876543210";
const PLAN: &str = "aaaabbbbccccddddeeeeffff00001111";
/// 43 characters, as the website makes it
const KEY: &str = "abcdefghijABCDEFGHIJ0123456789-_abcdefghijk";
const MEDIA_URL: &str = "https://jellyfin.yohaneowo.com/Videos/0123456789abcdef0123456789abcdef/stream.mkv?Static=true&MediaSourceId=fedcba9876543210fedcba9876543210&ApiKey=SECRETAPIKEY&yo=SECRETLINK";
/// the video's size: a few pieces of the stand-in edge
const SIZE: usize = 5000;

fn envelope(data: Value) -> Response {
    json_response(200, json!({"code": 200, "msg": "ok", "success": true, "data": data}))
}

/// The website: admin's `/me` (member A) and the theater API, whose next
/// answers of `plans` and `renew` can be set.
struct Site {
    /// what `/me` answers (None: 404, not deployed: not confirmed)
    me: Mutex<Option<Value>>,
    plans_next: Mutex<Vec<Response>>,
    renew_next: Mutex<Vec<Response>>,
    link_expires_at: Mutex<String>,
    /// when `end` came
    ended_at: Mutex<Vec<Instant>>,
    /// D5: the next `plans` is held at the stand-in — it waits twice at the
    /// barrier (the test changes the identity in between) — then answered
    plans_hold: Mutex<Option<Arc<Barrier>>>,
    /// review H4: the next `search` is held the same way
    search_hold: Mutex<Option<Arc<Barrier>>>,
    /// review M3: the next `/me` is held the same way
    me_hold: Mutex<Option<Arc<Barrier>>>,
    /// review M6: the grant's end that `plans` and `renew` name, from now
    grant_in: Mutex<Duration>,
    /// review M6: how long `renew` takes to answer
    renew_delay: Mutex<Duration>,
    /// review M8: each plan its own id (Some: the next number)
    plan_seq: Mutex<Option<u64>>,
    /// review 2 H2: the danmaku proxy matches (false: 404, as before)
    danmaku_matches: Mutex<bool>,
    /// review 2 M3: `renew` answers this end every time (None: a new one)
    renew_same: Mutex<Option<String>>,
    /// review of 941c87ef: the item `GET /items/{id}` and `lookup` answer,
    /// by id (none: `items` is 404 and `lookup` has no matches)
    items: Mutex<Vec<Value>>,
    /// review of 9ef1222d: series details `GET /items/{id}` answers, by `series.id`
    series: Mutex<Vec<Value>>,
    /// review of 9ef1222d: the next `items` or `lookup` takes its answer
    /// now, then is held the same way as `plans_hold` (an earlier read answered late)
    read_hold: Mutex<Option<Arc<Barrier>>>,
}

/// The grant's end `secs` from now, as the website writes it.
fn grant_at(d: Duration) -> String {
    (chrono::Utc::now() + chrono::Duration::from_std(d).unwrap()).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Review 2 M2: a local test site and the first custom admin given to it.
const LOCAL_SITE: &str = "http://127.0.0.1:47811";
const LOCAL_ADMIN_1: &str = "http://127.0.0.1:47812";
const LOCAL_ADMIN_2: &str = "http://127.0.0.1:47813";
const LOCAL_TOKEN: &str = "ydtest_0123456789abcdefghijk";

/// A token admin refuses (401 at `/me`): review M3.
const TOKEN_REVOKED: &str = "ydt_RRRR456789abcdefghijklmnopqrstuvwxyzABCDEFG";

fn me_json(member_id: &str) -> Value {
    json!({"memberId": member_id, "displayName": member_id, "trakt": null, "device": {"id": "dev-1", "name": "x"}})
}

fn bearer(r: &Request) -> Option<String> {
    r.headers.iter().find(|(k, _)| k == "Authorization").and_then(|(_, v)| v.strip_prefix("Bearer ").map(str::to_string))
}

fn plan_json(link_expires_at: &str, member_id: &str, grant_expires_at: &str, plan_id: &str) -> Value {
    json!({"planId": plan_id, "memberId": member_id, "url": MEDIA_URL, "mediaKey": KEY, "cookieName": "yo_media_d",
           "size": SIZE, "container": "mkv", "runtimeSeconds": 1420.5, "grantExpiresAt": grant_expires_at,
           "linkExpiresAt": link_expires_at, "renewEverySeconds": 300, "charged": true})
}

impl Site {
    /// Who the request's token is: member B's token is always member B;
    /// the other is whoever `me` says (member A unless a test changed it).
    fn member_of(&self, r: &Request) -> Option<Value> {
        if bearer(r).as_deref() == Some(TOKEN_B) {
            return Some(me_json("member-b"));
        }
        self.me.lock().unwrap().clone()
    }

    fn answer(&self, r: &Request) -> Response {
        let member_id = self.member_of(r).and_then(|v| v["memberId"].as_str().map(String::from)).unwrap_or_default();
        // review 2 M2: the first custom admin of the local test site refuses the token, late
        if r.url.starts_with(LOCAL_ADMIN_1) && r.url.ends_with("/me") {
            let held = self.me_hold.lock().unwrap().take();
            if let Some(b) = held {
                b.wait();
                b.wait();
            }
            return json_response(401, json!({"code": 401, "msg": "Unauthorized", "success": false, "data": null}));
        }
        if let Some(path) = r.url.strip_prefix(ADMIN) {
            return match (r.method, path) {
                (Method::Get, "/me") if bearer(r).as_deref() == Some(TOKEN_REVOKED) => {
                    let held = self.me_hold.lock().unwrap().take();
                    if let Some(b) = held {
                        b.wait();
                        b.wait();
                    }
                    json_response(401, json!({"code": 401, "msg": "Unauthorized", "success": false, "data": null}))
                }
                (Method::Get, "/me") => match {
                    // who the token is when the request comes: a slow answer says so late
                    let who = self.member_of(r);
                    let held = self.me_hold.lock().unwrap().take();
                    if let Some(b) = held {
                        b.wait();
                        b.wait();
                    }
                    who
                } {
                    Some(v) => envelope(v),
                    None => json_response(404, json!({"code": 404, "msg": "Not Found", "success": false, "data": null})),
                },
                // review 3 A2: the calendar, named after whom the token is now
                (Method::Get, p) if p.starts_with("/calendar?") => {
                    let who = self.member_of(r).and_then(|v| v["memberId"].as_str().map(String::from)).unwrap_or_default();
                    envelope(json!({"items": [{"airsAt": "2026-12-12T12:00:00Z", "isAnime": true, "source": "tmdb", "showTitle": who}], "updatedAt": "2026-12-12T00:00:00Z"}))
                }
                (Method::Get, "/picks?kind=anime") => {
                    envelope(json!({"kind": "anime", "today": "2026-12-12", "quota": 5, "remainingToday": 4, "bonus": 13, "discordLinked": true, "todayPicks": [], "recent": []}))
                }
                _ => json_response(404, json!({"code": 404, "msg": "Not Found", "success": false, "data": null})),
            };
        }
        let Some(path) = r.url.strip_prefix(THEATER) else {
            // the danmaku proxy: a match when asked to (review 2 H2), else nothing there
            if *self.danmaku_matches.lock().unwrap() {
                if r.url.ends_with("/api/danmaku/match") {
                    return json_response(
                        200,
                        json!({"provider": "dandanplay", "isMatched": true, "matches": [{"episodeId": "123450003", "animeTitle": "某劇", "episodeTitle": "第 3 集", "shift": 0}]}),
                    );
                }
                if r.url.contains("/api/danmaku/comment/") {
                    return json_response(200, json!({"comments": [{"id": "1", "time": 1.0, "mode": "scroll", "color": 16777215, "text": "好"}]}));
                }
            }
            return json_response(404, json!({}));
        };
        let pop = |q: &Mutex<Vec<Response>>| {
            let mut q = q.lock().unwrap();
            if q.is_empty() {
                None
            } else {
                Some(q.remove(0))
            }
        };
        match (r.method, path) {
            (Method::Get, "/status") => json_response(200, json!({"memberId": member_id, "gate": "ready", "jellyfin": "ok"})),
            (Method::Get, p) if p.starts_with("/lookup?") || p.starts_with("/items/") => {
                let answer = if p.starts_with("/lookup?") {
                    json_response(200, json!({"matches": *self.items.lock().unwrap()}))
                } else {
                    let id = &p["/items/".len()..];
                    let item = self.items.lock().unwrap().iter().find(|v| v["id"] == json!(id)).cloned();
                    let series = self.series.lock().unwrap().iter().find(|v| v["series"]["id"] == json!(id)).cloned();
                    match (item, series) {
                        (Some(v), _) => json_response(200, json!({"item": v})),
                        (None, Some(v)) => json_response(200, v),
                        (None, None) => json_response(404, json!({"error": "notFound"})),
                    }
                };
                let held = self.read_hold.lock().unwrap().take();
                if let Some(b) = held {
                    b.wait(); // the read was answered (its answer taken)
                    b.wait(); // the test did its part
                }
                answer
            }
            (Method::Get, p) if p.starts_with("/search?") => {
                let held = self.search_hold.lock().unwrap().take();
                if let Some(b) = held {
                    b.wait(); // the search was asked
                    b.wait(); // the test changed the identity
                }
                json_response(200, json!({"items": [{"id": ITEM, "type": "Series", "name": format!("{member_id} 的結果"), "year": 2026}]}))
            }
            (_, "/plans") => {
                let held = self.plans_hold.lock().unwrap().take();
                if let Some(b) = held {
                    b.wait(); // the plan was asked for
                    b.wait(); // the test changed the identity
                }
                let plan_id = match self.plan_seq.lock().unwrap().as_mut() {
                    Some(n) => {
                        *n += 1;
                        format!("{:032x}", 0xbbbb_0000_0000_0000_0000_0000_0000_0000u128 + *n as u128)
                    }
                    None => PLAN.to_string(),
                };
                pop(&self.plans_next)
                    .unwrap_or_else(|| json_response(200, plan_json(&self.link_expires_at.lock().unwrap(), &member_id, &grant_at(*self.grant_in.lock().unwrap()), &plan_id)))
            }
            (_, p) if p.ends_with("/renew") => {
                let delay = *self.renew_delay.lock().unwrap();
                std::thread::sleep(delay);
                let same = self.renew_same.lock().unwrap().clone();
                pop(&self.renew_next).unwrap_or_else(|| json_response(200, json!({"grantExpiresAt": same.unwrap_or_else(|| grant_at(*self.grant_in.lock().unwrap()))})))
            }
            (_, p) if p.ends_with("/end") => {
                self.ended_at.lock().unwrap().push(Instant::now());
                json_response(204, Value::Null)
            }
            _ => json_response(404, json!({"error": "notFound"})),
        }
    }
}

/// The edge: the video's bytes, 206 with the exact range; or a refusal.
struct Edge {
    data: Vec<u8>,
    refuse: Mutex<Option<u16>>,
    /// (url, cookie, start, end) of every request
    asked: Mutex<Vec<(String, String, u64, u64)>>,
}

impl Edge {
    fn new() -> Arc<Edge> {
        Arc::new(Edge { data: (0..SIZE).map(|i| (i * 7 % 251) as u8).collect(), refuse: Mutex::new(None), asked: Mutex::default() })
    }
}

impl Upstream for Edge {
    fn get(&self, url: &str, cookie: &str, start: u64, end: u64) -> Result<UpstreamAnswer, UpstreamDown> {
        self.asked.lock().unwrap().push((url.into(), cookie.into(), start, end));
        if let Some(status) = *self.refuse.lock().unwrap() {
            return Ok(UpstreamAnswer { status, content_range: None, content_length: Some(0), body: Box::new(std::io::empty()) });
        }
        let body = self.data[start as usize..=end as usize].to_vec();
        Ok(UpstreamAnswer {
            status: 206,
            content_range: Some(format!("bytes {start}-{end}/{SIZE}")),
            content_length: Some(body.len() as u64),
            body: Box::new(std::io::Cursor::new(body)),
        })
    }
}

struct World {
    st: AppState,
    http: Arc<Recorder>,
    site: Arc<Site>,
    edge: Arc<Edge>,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    _tmp: tempfile::TempDir,
}

/// An app whose website is the dev site (the stand-in), its edge the
/// stand-in; not logged in.
fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let site = Arc::new(Site {
        me: Mutex::new(Some(me_json("member-a"))),
        plans_next: Mutex::default(),
        renew_next: Mutex::default(),
        link_expires_at: Mutex::new("2099-01-01T00:00:00Z".into()),
        ended_at: Mutex::default(),
        plans_hold: Mutex::default(),
        search_hold: Mutex::default(),
        me_hold: Mutex::default(),
        grant_in: Mutex::new(Duration::from_secs(15 * 60)),
        renew_delay: Mutex::default(),
        plan_seq: Mutex::default(),
        danmaku_matches: Mutex::default(),
        renew_same: Mutex::default(),
        items: Mutex::default(),
        series: Mutex::default(),
        read_hold: Mutex::default(),
    });
    let s2 = site.clone();
    let http = Arc::new(Recorder::new(move |r| s2.answer(r)));
    let st = testkit::app_with_http(tmp.path(), http.clone());
    st.db().unwrap().set_setting(site::S_SITE_BASE, DEV).unwrap();
    let edge = Edge::new();
    st.theater.set_upstream(edge.clone());
    let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let e = events.clone();
    st.set_events(move |name, payload| e.lock().unwrap().push((name.to_string(), payload)));
    World { st, http, site, edge, events, _tmp: tmp }
}

/// [`world`], logged in as member A (`/me` confirmed it).
fn member_world() -> World {
    let w = world();
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    w
}

fn theater_requests(w: &World, ends_with: &str) -> Vec<Request> {
    w.http.requests().into_iter().filter(|r| r.url.starts_with(THEATER) && r.url.ends_with(ends_with)).collect()
}

fn args(st: &AppState, ack: bool) -> PlayArgs {
    PlayArgs {
        gen: st.theater.gen(),
        item_id: ITEM.to_ascii_uppercase(),
        media_source_id: SOURCE.into(),
        ack: ack.then(|| ack_of("h-1", "2026-12-01T00:00:00Z", 1)),
        // the item is held by this purchase (review 2 M1)
        holding: Some(holding_of("h-1", "2026-12-01T00:00:00Z", Some(1))),
        read_id: None,
        title: "某劇 第 3 集".into(),
        work_id: None,
        episode: None,
    }
}

/// A press of an item the page was shown exactly as the press names it
/// (review of 941c87ef, level 1: a press goes on only as the page was shown
/// the item; the reading itself, from the site, is tested with `fix1_l1_`).
fn play_shown(st: &AppState, a: &PlayArgs) -> anyhow::Result<theater::TheaterStarted> {
    let mut a = a.clone();
    a.read_id = Some(theater::shown_as_pressed_for_test(st, &a));
    theater::play(st, &a)
}

/// Issue #52: the purchase the owner confirmed, all three fields.
fn ack_of(holder: &str, at: &str, n: u32) -> AckArgs {
    AckArgs { holder_id: holder.into(), unlocked_at: at.into(), purchase_no: n }
}

/// Issue #52: the purchase the item's lock names (its number may be absent).
fn holding_of(holder: &str, at: &str, n: Option<u32>) -> HoldingArgs {
    HoldingArgs { holder_id: holder.into(), unlocked_at: at.into(), purchase_no: n }
}

/// The holding a confirmed purchase is.
fn held(a: &AckArgs) -> HoldingArgs {
    holding_of(&a.holder_id, &a.unlocked_at, Some(a.purchase_no))
}

/// The stand-in mpv of the play shown now.
fn mpv_now(st: &AppState) -> testkit::FakeMpv {
    let pipe = st.now.lock().unwrap().as_ref().expect("a play is shown").pipe.clone();
    testkit::mpv_by_pipe(&pipe)
}

/// `GET` through the proxy (as mpv asks): the status line and the body,
/// or None when nothing listens there.
fn get(url: &str, range: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_at(rest.find('/').unwrap());
    let mut s = std::net::TcpStream::connect(host).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nRange: {range}\r\n\r\n").as_bytes()).ok()?;
    let mut out = vec![];
    let _ = s.read_to_end(&mut out);
    let split = out.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).unwrap_or(out.len());
    let head = String::from_utf8_lossy(&out[..split]).to_string();
    Some((head.lines().next().unwrap_or_default().to_string(), out[split..].to_vec()))
}

fn played(r: &Request) -> (u64, f64) {
    let p = &r.body.as_ref().unwrap()["played"];
    (p["seq"].as_u64().unwrap(), p["total"].as_f64().unwrap())
}

fn ended_notes(w: &World) -> Vec<String> {
    w.events.lock().unwrap().iter().filter(|(n, _)| n == "playback-ended").map(|(_, p)| p["note"].as_str().unwrap_or_default().to_string()).collect()
}

fn count(st: &AppState, table: &str) -> i64 {
    st.db().unwrap().conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

/// §7.1: not a member — not logged in, or logged in where `/me` could not
/// confirm who it is — every command answers `theater-not-member` and the
/// theater API is never asked.
#[test]
fn d4_outside_member_mode_every_command_is_not_member_and_asks_nothing() {
    let w = world();
    let check = |w: &World| {
        for e in [
            theater::status_of(&w.st, w.st.theater.gen()).unwrap_err(),
            theater::lookup_of(&w.st, w.st.theater.gen(), 1234, Some(1), Some(3)).unwrap_err(),
            theater::search_of(&w.st, w.st.theater.gen(), "x").unwrap_err(),
            theater::item_of(&w.st, w.st.theater.gen(), ITEM).unwrap_err(),
            format!("{:#}", play_shown(&w.st, &args(&w.st, true)).unwrap_err()),
        ] {
            assert!(e.contains(NOT_MEMBER), "{e}");
        }
        assert!(w.http.requests().iter().all(|r| !r.url.starts_with(THEATER)), "the theater is not asked");
        assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty());
        assert!(w.edge.asked.lock().unwrap().is_empty());
    };
    check(&w);
    // logged in, but admin has no `/me`: not confirmed
    *w.site.me.lock().unwrap() = None;
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    check(&w);
    // confirmed: the same commands go to the theater
    *w.site.me.lock().unwrap() = Some(me_json("member-a"));
    member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!(theater::status_of(&w.st, w.st.theater.gen()).unwrap().gate, "ready");
    assert_eq!(theater::search_of(&w.st, w.st.theater.gen(), "x").unwrap().len(), 1);
}

/// §7.3, §7.4: a play — `plans` with the ack and the member, mpv on the
/// proxy's URL with the preload limits, the edge's bytes through it with
/// the media cookie; pressed again it comes to the front; its end sends
/// `played` and writes nothing but its resume row.
#[test]
fn d4_a_play_goes_through_the_proxy_and_its_end_is_sent_and_never_journaled() {
    let w = member_world();
    let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert!(!s.already && s.charged && s.resume_from.is_none(), "{s:?}");
    let plans = theater_requests(&w, "/plans");
    assert_eq!(plans.len(), 1);
    // a POST (the gate scan keeps the word out of the app's own files)
    assert!(plans[0].method != Method::Get);
    let body = plans[0].body.clone().unwrap();
    assert_eq!(body["itemId"], ITEM, "the id as the API has it");
    assert_eq!(body["mediaSourceId"], SOURCE);
    assert_eq!(body["expectedMemberId"], "member-a");
    assert_eq!(body["ack"], json!({"holderId": "h-1", "unlockedAt": "2026-12-01T00:00:00Z", "purchaseNo": 1}));
    assert_eq!(body["requestId"].as_str().unwrap().len(), 36);
    let now = w.st.now.lock().unwrap().clone().unwrap();
    assert_eq!(now.source, "theater");
    let mpv = mpv_now(&w.st);
    assert!(mpv.file.starts_with("http://127.0.0.1:") && mpv.file.contains("/theater/"), "{}", mpv.file);
    assert!(!mpv.file.contains("SECRET") && !mpv.file.contains(KEY), "mpv never sees the link or the key");
    assert_eq!(mpv.extra_args, PRELOAD.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert!(mpv.contain);
    // the bytes, through the proxy, from the edge with the cookie
    let (status, bytes) = get(&mpv.file, "bytes=100-199").expect("the proxy listens");
    assert!(status.contains("206"), "{status}");
    assert_eq!(bytes, w.edge.data[100..200]);
    {
        let asked = w.edge.asked.lock().unwrap();
        assert!(!asked.is_empty());
        assert!(asked.iter().all(|(u, c, _, _)| u == MEDIA_URL && c == &format!("yo_media_d={KEY}")), "{asked:?}");
    }
    // pressed again: no second plan, the play comes to the front
    let again = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert!(again.already && again.play_id == s.play_id);
    assert_eq!(theater_requests(&w, "/plans").len(), 1);
    assert_eq!(w.st.theater.jobs().len(), 1);
    assert_eq!(w.st.theater.jobs()[0].plan_id(), PLAN);
    // stopped
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    wait("end was sent", 10.0, || theater_requests(&w, "/end").len() == 1);
    let end = &theater_requests(&w, "/end")[0];
    assert_eq!(end.url, format!("{THEATER}/plans/{PLAN}/end"));
    assert_eq!(end.body.as_ref().unwrap()["expectedMemberId"], "member-a");
    assert_eq!(played(end), (1, 0.0));
    assert!(w.st.theater.jobs().is_empty());
    assert!(get(&mpv.file, "bytes=0-9").is_none_or(|(s, _)| !s.contains("206")), "the proxy is closed");
    // nothing of it journaled or written but the resume row (§7.3.10)
    assert!(w.st.journal().all().is_empty());
    for t in ["play_sessions", "bt_plays", "watch_time", "playback"] {
        assert_eq!(count(&w.st, t), 0, "{t}");
    }
    assert_eq!(count(&w.st, "theater_items"), 1);
    assert!(w.http.requests().iter().all(|r| r.url.starts_with(ADMIN) || r.url.starts_with(DEV)), "nothing but the site");
}

/// §3.2, §7.3: `renew` sends `played`: a report the server did not take is
/// sent again unchanged, a new one has the next `seq`; `total` is the
/// seconds actually played (pause and seek add nothing).
#[test]
fn d4_renew_repeats_a_report_not_taken_and_counts_only_what_was_played() {
    let w = member_world();
    w.st.theater.set_timing(Timing {
        renew: Some(Duration::from_millis(1500)),
        retry: Duration::from_millis(200),
        resume: Duration::from_secs(60),
        grant: Duration::from_secs(60),
    });
    w.site.renew_next.lock().unwrap().push(json_response(503, json!({"error": "busy"})));
    play_shown(&w.st, &args(&w.st, false)).unwrap();
    assert!(theater_requests(&w, "/plans")[0].body.as_ref().unwrap().get("ack").is_none(), "no ack unless confirmed");
    let mpv = mpv_now(&w.st);
    let pos = |t: f64| mpv.say(&format!(r#"{{"event":"property-change","name":"time-pos","data":{t}}}"#));
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    pos(100.0);
    pos(100.5);
    pos(101.0); // 1.0
    mpv.say(r#"{"event":"property-change","name":"pause","data":true}"#);
    pos(101.0);
    mpv.say(r#"{"event":"property-change","name":"pause","data":false}"#);
    pos(101.5); // 1.5
                // a seek as mpv reports it: the target, then where it landed
    mpv.say(r#"{"event":"seek"}"#);
    pos(699.5); // a jump: nothing
    mpv.say(r#"{"event":"playback-restart"}"#);
    pos(700.0); // the landing: nothing
    pos(700.5); // 2.0
    pos(701.0); // 2.5
    wait("mpv's reports arrived", 5.0, || w.st.now.lock().unwrap().as_ref().is_some_and(|n| n.position == Some(701.0)));
    wait("three renewals", 10.0, || theater_requests(&w, "/renew").len() >= 3);
    assert!(w.st.theater.jobs()[0].renewals() >= 3, "the worker counted what it sent");
    let renews = theater_requests(&w, "/renew");
    assert!(renews.iter().all(|r| r.url == format!("{THEATER}/plans/{PLAN}/renew")));
    let p: Vec<(u64, f64)> = renews.iter().take(3).map(played).collect();
    assert_eq!(p, vec![(1, 2.5), (1, 2.5), (2, 2.5)], "503: the same report again; taken: the next");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("end was sent", 10.0, || theater_requests(&w, "/end").len() == 1);
    let (seq, total) = played(&theater_requests(&w, "/end")[0]);
    assert!(seq > 2 && (total - 2.5).abs() < 1e-6, "{seq} {total}");
}

/// §6.4, §7.3: a refusal of `renew` (the holding changed, Trakt unlinked)
/// stops the play with why; its `end` still goes out.
#[test]
fn d4_a_refused_renewal_stops_the_play_with_why() {
    for (answer, note) in [
        (json_response(409, json!({"error": "planChanged"})), "這部片的持有狀態變了，請重新按播放"),
        (json_response(403, json!({"error": "linkTrakt"})), "要先在網站連 Trakt 才能在 app 看"),
    ] {
        let w = member_world();
        w.st.theater.set_timing(Timing {
            renew: Some(Duration::from_millis(200)),
            retry: Duration::from_millis(100),
            resume: Duration::from_secs(60),
            grant: Duration::from_secs(60),
        });
        w.site.renew_next.lock().unwrap().push(answer);
        let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
        let mpv = mpv_now(&w.st);
        wait("the play ended", 10.0, || w.st.plays.all().is_empty());
        // asked by the stop, and again by the end's closing of the player (as for a BT play)
        assert!(mpv.quits.load(std::sync::atomic::Ordering::SeqCst) >= 1, "mpv was asked to quit");
        assert_ended_note(&w, id, note);
        wait("end was sent", 10.0, || theater_requests(&w, "/end").len() == 1);
        assert_eq!(theater_requests(&w, "/renew").len(), 1, "a refusal is not retried");
    }
}

/// §7.3.10: where one play stopped is where the next play of the item starts.
#[test]
fn d4_the_next_play_starts_where_the_last_one_stopped() {
    let w = member_world();
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let mpv = mpv_now(&w.st);
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":600.0}"#);
    wait("mpv's report arrived", 5.0, || w.st.now.lock().unwrap().as_ref().is_some_and(|n| n.position == Some(600.0)));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
    let expected = player::resume_position(Some(600.0), Some(1400.0), None);
    assert!(expected.is_some());
    assert_eq!(s.resume_from, expected);
    assert_eq!(mpv_now(&w.st).start, expected, "mpv starts there");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(count(&w.st, "theater_items"), 1, "one row per item and source");
}

#[test]
fn a_paused_duration_change_during_or_after_a_resume_write_is_saved() {
    let w = member_world();
    w.st.theater.set_timing(Timing { resume: Duration::from_millis(100), ..Timing::default() });
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.resume_write.lock().unwrap() = Some(b.clone());
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let job = w.st.theater.jobs()[0].clone();
    let mut sample = player::Progress::default();
    sample.position = Some(600.0);
    job.sample(&sample);
    b.wait(); // the write took the position before mpv knew the duration
    sample.duration = Some(1400.0);
    job.sample(&sample);
    b.wait();
    let db = w.st.db().unwrap();
    let duration = || db.conn.query_row("SELECT duration_sec FROM theater_items", [], |r| r.get::<_, Option<f64>>(0)).unwrap();
    wait("duration updated at the same position", 5.0, || duration() == Some(1400.0));
    sample.duration = Some(620.0);
    job.sample(&sample);
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(duration(), Some(620.0));
    assert_eq!(play_shown(&w.st, &args(&w.st, true)).unwrap().resume_from, None);
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// §7.3.8: past the signed link's 6 hours the edge refuses: `end` goes out
/// first, then the play stops with the note.
#[test]
fn d4_past_six_hours_end_goes_out_before_the_note() {
    let w = member_world();
    *w.site.link_expires_at.lock().unwrap() = "2026-01-01T00:00:00Z".into();
    let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
    let mpv = mpv_now(&w.st);
    *w.edge.refuse.lock().unwrap() = Some(403);
    let (status, _) = get(&mpv.file, "bytes=0-99").expect("the proxy listens");
    assert!(!status.contains("206"), "{status}");
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert_ended_note(&w, id, SIX_HOURS_NOTE);
    let ended = w.site.ended_at.lock().unwrap().clone();
    assert_eq!(ended.len(), 1, "end once");
    let quit = mpv.sent("\"quit\"");
    assert!(!quit.is_empty() && ended[0] <= quit[0], "end before the play was stopped");
}

/// §7.3.11: while Trakt is written to no play starts (nothing asked of the
/// theater either).
#[test]
fn d4_no_play_starts_while_trakt_is_written_to() {
    let w = member_world();
    // a write session (its row and its lock, as a real one holds them)
    let session = plays::tests::write_session(&w.st);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(session.lock_path()).unwrap();
    lock.lock().unwrap();
    let e = play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    assert_eq!(format!("{e:#}"), anime_core::db::BUSY);
    assert!(theater_requests(&w, "/plans").is_empty());
    assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty());
    plays::tests::end_session(&session);
    drop(lock);
    // the slot is free again: the next press plays
    assert!(!play_shown(&w.st, &args(&w.st, true)).unwrap().already);
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// §7.4: the holding changed since the reminder — `confirmRequired` with
/// the purchase to confirm; nothing starts.
#[test]
fn d4_a_purchase_to_confirm_starts_nothing() {
    let w = member_world();
    w.site
        .plans_next
        .lock()
        .unwrap()
        .push(json_response(409, json!({"error": "confirmRequired", "holderId": "h-2", "unlockedAt": "2026-12-02T00:00:00Z", "purchaseNo": 1, "class": "charge"})));
    let e = play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    match theater_error_of(&e) {
        Some(TheaterError::ConfirmRequired(c)) => assert_eq!((c.holder_id.as_str(), c.purchase_no, c.class.as_str()), ("h-2", 1, "charge")),
        other => panic!("{other:?} {e:#}"),
    }
    assert!(e.to_string().contains("theater-confirm-required") || format!("{e:#}").contains("theater-confirm-required"), "{e:#}");
    assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty());
    assert!(w.edge.asked.lock().unwrap().is_empty());
    assert!(theater_requests(&w, "/end").is_empty(), "no plan: nothing to end");
}

// ── D5: the identity changes (§7.5, §10.3) ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
enum Change {
    Logout,
    NewToken,
    AnotherSite,
    MeIsSomeoneElse,
}

/// The real entry point of each change.
fn change(w: &World, how: Change) {
    let db = w.st.db().unwrap();
    match how {
        Change::Logout => {
            member_cmds::logout(&w.st, &db).unwrap();
        }
        Change::NewToken => media_cmds::save_site(&w.st, &db, DEV, TOKEN_B).unwrap(),
        Change::AnotherSite => media_cmds::save_site(&w.st, &db, "https://yohaneowo.com", "").unwrap(),
        Change::MeIsSomeoneElse => {
            *w.site.me.lock().unwrap() = Some(me_json("member-c"));
            member_cmds::status_of(&w.st, &db, true).unwrap();
        }
    }
}

/// §7.5, §10.3: 登出, a new token, another site and `/me` confirming
/// someone else — each entry point returns within 5 s; the play stops (mpv
/// asked to quit and closed, not only the proxy); `end` goes out with the
/// old snapshot (member A's token and id), once.
#[test]
fn d5_every_identity_change_stops_the_play_and_ends_it_with_the_old_snapshot() {
    for how in [Change::Logout, Change::NewToken, Change::AnotherSite, Change::MeIsSomeoneElse] {
        let w = member_world();
        let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
        let mpv = mpv_now(&w.st);
        let url = mpv.file.clone();
        let gen = w.st.theater.gen();
        let t = Instant::now();
        change(&w, how);
        assert!(t.elapsed() < Duration::from_secs(5), "{how:?}: the entry point returned at once ({:?})", t.elapsed());
        assert!(w.st.theater.gen() > gen, "{how:?}");
        assert!(w.st.theater.jobs().is_empty(), "{how:?}");
        wait("the play stopped", 10.0, || w.st.plays.all().is_empty());
        assert!(mpv.quits.load(std::sync::atomic::Ordering::SeqCst) >= 1, "{how:?}: mpv was told to stop");
        assert_ended_note(&w, id, theater::IDENTITY_NOTE);
        wait("end was sent", 10.0, || theater_requests(&w, "/end").len() == 1);
        std::thread::sleep(Duration::from_millis(200));
        let ends = theater_requests(&w, "/end");
        assert_eq!(ends.len(), 1, "{how:?}: end once");
        assert_eq!(bearer(&ends[0]).as_deref(), Some(TOKEN), "{how:?}: the old snapshot's token");
        assert_eq!(ends[0].body.as_ref().unwrap()["expectedMemberId"], "member-a", "{how:?}");
        assert!(get(&url, "bytes=0-9").is_none_or(|(s, _)| !s.contains("206")), "{how:?}: the proxy is closed");
    }
}

/// §7.5, §7.3.9: 登出 lands between the plan and its registration — the
/// play is not registered, nothing starts, and its plan is ended with the
/// snapshot it was asked with.
#[test]
fn d5_a_logout_before_the_registration_registers_nothing_and_ends_the_plan() {
    let w = member_world();
    let b = Arc::new(Barrier::new(2));
    *w.site.plans_hold.lock().unwrap() = Some(b.clone());
    let (st, a) = (w.st.clone(), args(&w.st, true));
    let h = std::thread::spawn(move || play_shown(&st, &a).map_err(|e| format!("{e:#}")));
    b.wait(); // `plans` is at the website
    let db = w.st.db().unwrap();
    let t = Instant::now();
    member_cmds::logout(&w.st, &db).unwrap();
    assert!(t.elapsed() < Duration::from_secs(5), "logout does not wait for the play");
    b.wait(); // the plan is answered
    let e = h.join().unwrap().unwrap_err();
    assert!(e.contains(theater::IDENTITY_NOTE), "{e}");
    assert!(w.st.theater.jobs().is_empty() && w.st.plays.all().is_empty());
    assert!(w.edge.asked.lock().unwrap().is_empty(), "no proxy, nothing asked of the edge");
    wait("end was sent", 10.0, || theater_requests(&w, "/end").len() == 1);
    let end = &theater_requests(&w, "/end")[0];
    assert_eq!(bearer(end).as_deref(), Some(TOKEN));
    assert_eq!(end.body.as_ref().unwrap()["expectedMemberId"], "member-a");
    // and the slot is free: logged in again, it plays
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    assert!(!play_shown(&w.st, &args(&w.st, true)).unwrap().already);
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// §7.6, §10.3: the next member never sees the one before's resume point
/// (its own row starts empty; A's stays A's).
#[test]
fn d5_the_next_member_does_not_see_the_resume_point_of_the_one_before() {
    let w = member_world();
    let db = w.st.db().unwrap();
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let mpv = mpv_now(&w.st);
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":600.0}"#);
    wait("mpv's report arrived", 5.0, || w.st.now.lock().unwrap().as_ref().is_some_and(|n| n.position == Some(600.0)));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    // member B logs in with its own token
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert_eq!(s.resume_from, None, "B starts from the beginning");
    assert_eq!(mpv_now(&w.st).start, None);
    let plans = theater_requests(&w, "/plans");
    assert_eq!(plans.last().unwrap().body.as_ref().unwrap()["expectedMemberId"], "member-b");
    assert_eq!(bearer(plans.last().unwrap()).as_deref(), Some(TOKEN_B));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(count(&w.st, "theater_items"), 2, "one row per member");
    // A again: its own point is still there
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert_eq!(s.resume_from, player::resume_position(Some(600.0), Some(1400.0), None));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// §7.5, §10.3: 200 rounds of token swaps (each confirmed by `/me`) while
/// snapshots are taken and plays start and stop — no deadlock; every entry
/// point returns within 5 s; no snapshot falls between a generation change
/// and the credential change it goes with (one member per generation);
/// every plan asked for is ended once, with the token and the member it
/// was asked with. Review M8: it also has to have really played (at least
/// one play started, mpv and the proxy), and it begins with one controlled
/// interleaving (a token swap while `plans` is held at the website).
#[test]
fn d5_stress_identity_changes_against_snapshots_and_plays() {
    let w = member_world();
    *w.site.plan_seq.lock().unwrap() = Some(0);
    // the controlled interleaving: `plans` held, the token swapped, then answered
    {
        let b = Arc::new(Barrier::new(2));
        *w.site.plans_hold.lock().unwrap() = Some(b.clone());
        let (st, a) = (w.st.clone(), args(&w.st, true));
        let h = std::thread::spawn(move || play_shown(&st, &a).map_err(|e| format!("{e:#}")));
        b.wait();
        let db = w.st.db().unwrap();
        media_cmds::save_site(&w.st, &db, DEV, TOKEN_B).unwrap();
        member_cmds::status_of(&w.st, &db, true).unwrap();
        b.wait();
        assert!(h.join().unwrap().unwrap_err().contains(theater::IDENTITY_NOTE));
        assert!(w.st.plays.all().is_empty());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let st = w.st.clone();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worst = Arc::new(Mutex::new(Duration::ZERO));
    let seen: Arc<Mutex<std::collections::HashMap<u64, std::collections::BTreeSet<String>>>> = Arc::default();
    let plays_started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (d1, d2, d3) = (done.clone(), done.clone(), done.clone());
    let (s1, s2, s3) = (st.clone(), st.clone(), st.clone());
    let wst = worst.clone();
    let sn = seen.clone();
    let ps = plays_started.clone();
    std::thread::spawn(move || {
        let swapper = std::thread::spawn(move || {
            let db = s1.db().unwrap();
            for i in 0..200 {
                let t = Instant::now();
                media_cmds::save_site(&s1, &db, DEV, if i % 2 == 0 { TOKEN } else { TOKEN_B }).unwrap();
                member_cmds::status_of(&s1, &db, true).unwrap();
                let e = t.elapsed();
                {
                    let mut w = wst.lock().unwrap();
                    *w = (*w).max(e);
                }
                // now and then a little time for a play to get through
                if i % 20 == 10 {
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
            d1.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let snapper = std::thread::spawn(move || {
            let db = s2.db().unwrap();
            while !d2.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok(s) = theater::snapshot(&s2, &db) {
                    sn.lock().unwrap().entry(s.gen).or_default().insert(s.member_key.clone());
                }
            }
        });
        let player = std::thread::spawn(move || {
            while !d3.load(std::sync::atomic::Ordering::SeqCst) && ps.load(std::sync::atomic::Ordering::SeqCst) < 15 {
                if let Ok(s) = play_shown(&s3, &args(&s3, true)) {
                    if !s.already {
                        ps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    std::thread::sleep(Duration::from_millis(30));
                    media_cmds::player_stop_of(&s3);
                    let t = Instant::now();
                    while !s3.plays.all().is_empty() && t.elapsed() < Duration::from_secs(10) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        });
        swapper.join().unwrap();
        snapper.join().unwrap();
        player.join().unwrap();
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(180)).expect("no deadlock: 200 rounds finished");
    assert!(*worst.lock().unwrap() < Duration::from_secs(5), "each change returned within 5 s: {:?}", worst.lock().unwrap());
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty(), "snapshots were taken");
    for (gen, members) in seen.iter() {
        assert_eq!(members.len(), 1, "generation {gen}: one member only, {members:?}");
    }
    let started = plays_started.load(std::sync::atomic::Ordering::SeqCst);
    assert!(started > 0, "review M8: at least one play really started");
    wait("every play stopped", 20.0, || w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty());
    let plans = theater_requests(&w, "/plans");
    assert!(plans.len() > started, "the held plan and every started one were asked");
    wait("every plan ended", 20.0, || theater_requests(&w, "/end").len() >= plans.len());
    std::thread::sleep(Duration::from_millis(300));
    // each plan (its own id) ended exactly once, with the token and the member it was asked with
    let member_of = |request: &Request| match bearer(request).as_deref() {
        Some(TOKEN) => "member-a",
        Some(TOKEN_B) => "member-b",
        _ => panic!("missing or unrecognized bearer on {}", request.url),
    };
    let ends = theater_requests(&w, "/end");
    assert_eq!(ends.len(), plans.len(), "each plan ended exactly once");
    for (n, p) in plans.iter().enumerate() {
        let id = format!("{:032x}", 0xbbbb_0000_0000_0000_0000_0000_0000_0000u128 + n as u128 + 1);
        let mine: Vec<&Request> = ends.iter().filter(|e| e.url == format!("{THEATER}/plans/{id}/end")).collect();
        assert_eq!(mine.len(), 1, "plan {n} ended once");
        assert_eq!(bearer(mine[0]), bearer(p), "plan {n}: its own token");
        assert_eq!(p.body.as_ref().unwrap()["expectedMemberId"], member_of(p), "plan {n}: asked for its token's member");
        assert_eq!(mine[0].body.as_ref().unwrap()["expectedMemberId"], member_of(mine[0]), "plan {n}: ended for the same member");
    }
    println!("{{\"rounds\":200,\"generations\":{},\"plans\":{},\"plays\":{started}}}", seen.len(), plans.len());
}

// ── D6: the mapping commands (§7.1, §7.2, §10.3) ─────────────────────────────────────────────────

/// The work's mapping is the member's own: outside member mode the
/// commands answer `theater-not-member`; member A's mapping is not member
/// B's; a bad id is refused; the website page opened is the site's own.
#[test]
fn d6_the_mapping_is_the_members_own_and_needs_member_mode() {
    let w = world();
    let db = w.st.db().unwrap();
    let work = anime_core::store::upsert_work(&db, &anime_core::store::NewWork { bgm_id: Some(7), name: "x".into(), ..Default::default() }).unwrap();
    for e in [
        theater::mapping_of(&w.st, w.st.theater.gen(), work).unwrap_err(),
        theater::set_link_of(&w.st, w.st.theater.gen(), work, Some(ITEM)).unwrap_err(),
        theater::set_episode_of(&w.st, w.st.theater.gen(), work, 3, Some(ITEM)).unwrap_err(),
        theater::site_url_of(&w.st, w.st.theater.gen(), "Series", Some(ITEM)).unwrap_err(),
    ] {
        assert!(e.contains(NOT_MEMBER), "{e}");
    }
    assert!(w.http.requests().is_empty(), "nothing asked");
    // member A maps the work and picks episode 3 by hand
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    let m = theater::set_link_of(&w.st, w.st.theater.gen(), work, Some(&SOURCE.to_ascii_uppercase())).unwrap();
    assert_eq!((m.item_id.as_deref(), m.how.as_deref()), (Some(SOURCE), Some("manual")));
    let m = theater::set_episode_of(&w.st, w.st.theater.gen(), work, 3, Some(ITEM)).unwrap();
    assert_eq!(m.episodes.len(), 1);
    assert_eq!((m.episodes[0].episode, m.episodes[0].item_id.as_str()), (3, ITEM));
    assert!(theater::set_episode_of(&w.st, w.st.theater.gen(), work, 4, Some("../x")).is_err(), "a bad id is refused");
    assert_eq!(theater::site_url_of(&w.st, w.st.theater.gen(), "Series", Some(SOURCE)).unwrap(), format!("{DEV}/theaterhub/series/{SOURCE}"));
    assert_eq!(theater::site_url_of(&w.st, w.st.theater.gen(), "Movie", Some(ITEM)).unwrap(), format!("{DEV}/theaterhub/library/{ITEM}"));
    let theater_asked = |w: &World| w.http.requests().iter().filter(|r| r.url.starts_with(THEATER)).count();
    assert_eq!(theater_asked(&w), 0, "the mapping is local");
    // member B sees none of it, and its own mapping is its own
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    let m = theater::mapping_of(&w.st, w.st.theater.gen(), work).unwrap();
    assert!(m.item_id.is_none() && m.episodes.is_empty(), "{m:?}");
    theater::set_link_of(&w.st, w.st.theater.gen(), work, Some(ITEM)).unwrap();
    // back to A: A's mapping as A left it
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    let m = theater::mapping_of(&w.st, w.st.theater.gen(), work).unwrap();
    assert_eq!(m.item_id.as_deref(), Some(SOURCE));
    assert_eq!(m.episodes.len(), 1);
    // A drops the mapping: the hand-picked episodes go with it
    let m = theater::set_link_of(&w.st, w.st.theater.gen(), work, None).unwrap();
    assert!(m.item_id.is_none() && m.episodes.is_empty());
}

// ── §10.3 log scan ───────────────────────────────────────────────────────────────────────────────

/// §7.3.2, §10.3: after a play (plan, proxy, renew, a refusal, end) and an
/// identity change, nothing in the app's folder — the database and its
/// WAL, the logs, the journal, the danmaku files — holds the signed link's
/// `ApiKey` or `yo=`, a media cookie, a device token or the media key.
#[test]
fn d4_the_apps_folder_never_holds_the_link_the_cookie_the_token_or_the_key() {
    let w = member_world();
    w.st.theater.set_timing(Timing {
        renew: Some(Duration::from_millis(200)),
        retry: Duration::from_millis(100),
        resume: Duration::from_millis(100),
        grant: Duration::from_secs(60),
    });
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let mpv = mpv_now(&w.st);
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":30.0}"#);
    let _ = get(&mpv.file, "bytes=0-99");
    wait("a renewal", 10.0, || !theater_requests(&w, "/renew").is_empty());
    w.edge.refuse.lock().unwrap().replace(403);
    let _ = get(&mpv.file, "bytes=100-199");
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    wait("end was sent", 10.0, || theater_requests(&w, "/end").len() == 1);
    // another member, then logout
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    member_cmds::logout(&w.st, &db).unwrap();
    drop(db);
    // review M8: every folder and file is read, or the test fails
    let mut files = vec![];
    fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(d).unwrap_or_else(|e| panic!("{}: {e}", d.display())) {
            let p = e.unwrap_or_else(|e| panic!("{}: {e}", d.display())).path();
            if p.is_dir() {
                walk(&p, out)
            } else {
                out.push(p)
            }
        }
    }
    walk(w._tmp.path(), &mut files);
    assert!(files.iter().any(|f| f.to_string_lossy().ends_with(".db") || f.to_string_lossy().contains("sqlite")), "the database was scanned: {files:?}");
    // what is scanned holds what the play wrote: its resume row is in the database (or its WAL)
    let all: Vec<u8> = files.iter().flat_map(|f| std::fs::read(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()))).collect();
    assert!(String::from_utf8_lossy(&all).contains(ITEM), "the play's own row was among what was scanned");
    for f in &files {
        let bytes = std::fs::read(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let text = String::from_utf8_lossy(&bytes);
        for needle in ["ApiKey", "yo=", "yo_media", "ydt_", KEY, "SECRETLINK", "SECRETAPIKEY"] {
            assert!(!text.contains(needle), "{} holds {needle}", f.display());
        }
    }
}

// ── review 1: H1, H2, H4 — the generation (§7.5) ──────────────────────────────────────────────────

/// The app with a video area (the host records what it is asked).
fn with_host(w: &World) -> Arc<crate::embed::tests::Recorder> {
    let host = crate::embed::tests::Recorder::at(1.0);
    w.st.embed.attach(Box::new(host.clone()));
    host
}

fn events_named(w: &World, name: &str) -> usize {
    w.events.lock().unwrap().iter().filter(|(n, _)| n == name).count()
}

/// The `end`s sent with a token.
fn ends_with_token(w: &World, token: &str) -> usize {
    theater_requests(w, "/end").iter().filter(|r| bearer(r).as_deref() == Some(token)).count()
}

/// Review H1 (舊 Active 尚在): member A's play is retired but its stop has
/// not closed it yet — its play is still in the list. Member B presses the
/// same item and source: B is told the last play is still ending; A's play
/// is not brought to the front, B gets no play id of A's, nothing is asked.
/// Once A's play is gone, B's own press plays B's own plan.
#[test]
fn h1_an_old_members_play_still_ending_never_comes_back_for_the_next_member() {
    let w = member_world();
    let host = with_host(&w);
    let a = play_shown(&w.st, &args(&w.st, true)).unwrap();
    // the same member presses again: it comes to the front (L2: and says so)
    let again = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert!(again.already && again.raised && again.play_id == a.play_id, "{again:?}");
    let focused = *host.focused.lock().unwrap();
    let shown = events_named(&w, "show-now-playing");
    assert!(focused >= 1 && shown >= 1);
    // member B logs in; the stop of A's play is held before it does anything
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.retired_stop.lock().unwrap() = Some(b.clone());
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    b.wait();
    assert_eq!(w.st.plays.all().len(), 1, "A's play is still in the list");
    assert!(w.st.plays.all()[0].theater.is_some());
    let e = play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    assert_eq!(format!("{e:#}"), media_cmds::STILL_ENDING);
    assert_eq!(*host.focused.lock().unwrap(), focused, "nothing came to the front");
    assert_eq!(events_named(&w, "show-now-playing"), shown);
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "B's press asked nothing");
    b.wait();
    wait("A's play stopped", 10.0, || w.st.plays.all().is_empty());
    wait("A's end was sent", 10.0, || ends_with_token(&w, TOKEN) == 1);
    // B again: B's own plan, B's own play
    let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert!(!s.already && s.play_id != a.play_id, "{s:?}");
    let plans = theater_requests(&w, "/plans");
    assert_eq!(plans.len(), 2);
    assert_eq!(bearer(&plans[1]).as_deref(), Some(TOKEN_B));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("B's play stopped", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(ends_with_token(&w, TOKEN), 1, "A's end once");
}

/// Review H1 (登記後、spawn 前): a local file plays in the video area;
/// member A presses 線上看, and A's play is registered with its proxy up
/// when the identity changes (B logs in). A's start goes on: it must not
/// take the video area (the file's play is not closed) nor start mpv; it
/// fails with the identity note and its plan is ended once with A's own
/// snapshot.
#[test]
fn h1_a_play_retired_after_registration_takes_no_video_area_and_starts_no_mpv() {
    let w = member_world();
    let _host = with_host(&w);
    let db = w.st.db().unwrap();
    // the file that plays first (not the theater's: no identity of its own)
    let work = anime_core::store::upsert_work(&db, &anime_core::store::NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
    let path = w._tmp.path().join("[G] テスト - 05 [1080p].mkv");
    std::fs::write(&path, vec![9u8; 4096]).unwrap();
    let folder = anime_core::store::add_folder(&db, &w._tmp.path().to_string_lossy(), Some(work)).unwrap();
    let file = anime_core::store::upsert_file(&db, folder, &path.to_string_lossy(), 4096, Some(5), &json!({})).unwrap();
    let local = {
        let _adm = anime_core::gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        media_cmds::play_local(&w.st, &db, file).unwrap()
    };
    let local_id = w.st.now.lock().unwrap().as_ref().unwrap().id;
    let mpv_local = mpv_now(&w.st);
    assert!(!local.already());
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.before_switch.lock().unwrap() = Some(b.clone());
    let (st, a) = (w.st.clone(), args(&w.st, true));
    let h = std::thread::spawn(move || play_shown(&st, &a).map_err(|e| format!("{e:#}")));
    b.wait(); // A's play is registered, before the video area
    assert_eq!(w.st.theater.jobs().len(), 1);
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    b.wait(); // A's start goes on
    let e = h.join().unwrap().unwrap_err();
    assert!(e.contains(theater::IDENTITY_NOTE), "{e}");
    let plays = w.st.plays.all();
    assert_eq!(plays.len(), 1, "only the file's play");
    assert_eq!(plays[0].id, local_id);
    assert!(plays[0].theater.is_none());
    assert_eq!(w.st.now.lock().unwrap().as_ref().map(|n| n.id), Some(local_id), "the video area is the file's");
    assert_eq!(mpv_local.quits.load(std::sync::atomic::Ordering::SeqCst), 0, "the file's mpv was not asked to quit");
    assert!(ended_notes(&w).is_empty(), "no play ended: {:?}", ended_notes(&w));
    assert!(w.edge.asked.lock().unwrap().is_empty(), "nothing asked of the edge");
    wait("A's plan ended", 10.0, || ends_with_token(&w, TOKEN) == 1);
    let end = theater_requests(&w, "/end").into_iter().find(|r| bearer(r).as_deref() == Some(TOKEN)).unwrap();
    assert_eq!(end.body.as_ref().unwrap()["expectedMemberId"], "member-a");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the file's play stopped", 10.0, || w.st.plays.all().is_empty());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ends_with_token(&w, TOKEN), 1, "A's end once");
}

/// What the danmaku proxy of the website was asked, split by whom (two
/// redacted recorders, review H2): member A at the dev site, and anyone
/// else — another token, or another site. Only the path and the names of
/// the body's fields are kept, never a token.
fn danmaku_seen(w: &World) -> (Vec<String>, Vec<String>) {
    let (mut a, mut other) = (vec![], vec![]);
    for r in w.http.requests().into_iter().filter(|r| r.url.contains("/api/danmaku/")) {
        let path = r.url.split("/api/danmaku/").nth(1).unwrap_or_default().to_string();
        let mut fields: Vec<String> = r.body.as_ref().and_then(|b| b.as_object()).map(|o| o.keys().cloned().collect()).unwrap_or_default();
        fields.sort();
        let seen = format!("{path} {}", fields.join(","));
        if r.url.starts_with(DEV) && bearer(&r).as_deref() == Some(TOKEN) {
            a.push(seen);
        } else {
            other.push(seen);
        }
    }
    (a, other)
}

/// The danmaku key of the item for the member confirmed now (review 2 H2: the member's own).
fn danmaku_key_now(w: &World) -> String {
    let db = w.st.db().unwrap();
    theater::danmaku_key_of(&theater::snapshot(&w.st, &db).unwrap().member_key, ITEM, SIZE as u64)
}

/// Review H2: member A's play asks for its danmaku with A's own snapshot
/// (no file hash: name and size, §7.3.6). When the identity changes before
/// that request leaves — a new token, another site, `/me` someone else,
/// 登出 — nothing goes out at all: neither with the next member's token
/// nor to another site, and nothing of it is kept as the video's match.
#[test]
fn h2_a_plays_danmaku_never_goes_out_for_the_next_identity() {
    // control: no change — A's request, with A's token, to A's site
    let w = member_world();
    let a_key = danmaku_key_now(&w);
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    wait("A's danmaku request", 10.0, || !danmaku_seen(&w).0.is_empty());
    let (a, other) = danmaku_seen(&w);
    assert_eq!(a, vec!["match fileName,fileSize".to_string()], "name and size only");
    assert!(other.is_empty(), "{other:?}");
    wait("the danmaku state is known", 10.0, || w.st.now.lock().unwrap().as_ref().is_some_and(|n| n.danmaku != "loading"));
    // 重新比對 while A plays: with A's snapshot
    let db = w.st.db().unwrap();
    let _ = media_cmds::danmaku_recheck_of(&w.st, &db, &a_key, None, None);
    assert_eq!(danmaku_seen(&w).0.len(), 2, "the recheck went with A's snapshot");
    // another member: 重新比對 of A's video is refused, nothing is sent
    change(&w, Change::NewToken);
    let e = media_cmds::danmaku_recheck_of(&w.st, &db, &a_key, None, None).unwrap_err();
    assert!(e.contains("放映廳"), "{e}");
    let (a, other) = danmaku_seen(&w);
    assert_eq!(a.len(), 2);
    assert!(other.is_empty(), "nothing for the next identity: {other:?}");
    wait("A's play stopped", 10.0, || w.st.plays.all().is_empty());

    for how in [Change::NewToken, Change::AnotherSite, Change::MeIsSomeoneElse, Change::Logout] {
        let w = member_world();
        let a_key = danmaku_key_now(&w);
        let b = Arc::new(Barrier::new(2));
        *w.st.theater.holds.danmaku.lock().unwrap() = Some(b.clone());
        play_shown(&w.st, &args(&w.st, true)).unwrap();
        b.wait(); // A's danmaku request is about to leave
        change(&w, how);
        b.wait();
        wait("the play stopped", 10.0, || w.st.plays.all().is_empty());
        std::thread::sleep(Duration::from_millis(300));
        let (a, other) = danmaku_seen(&w);
        assert!(a.is_empty(), "{how:?}: nothing after the change, even with A's own token: {a:?}");
        assert!(other.is_empty(), "{how:?}: nothing for the next identity: {other:?}");
        let db = w.st.db().unwrap();
        assert!(anime_core::media::danmaku(&db, &a_key).unwrap().is_none(), "{how:?}: nothing kept as its match");
    }
}

/// Review H4: the page's generation. Every command sent with a generation
/// that is not the one now — after a new token, and after `/me` confirming
/// someone else for the same token — answers `theater-identity-changed`
/// and asks nothing; the change is published (`theater-identity`, the
/// generation only); a search on its way when the identity changes is
/// answered `theater-identity-changed`, its hits dropped.
#[test]
fn h4_a_command_of_another_generation_asks_nothing_and_a_late_answer_is_dropped() {
    let w = member_world();
    let db = w.st.db().unwrap();
    let id = theater::identity_of(&w.st).unwrap();
    assert!(id.member);
    let g0 = id.gen;
    assert_eq!(theater::search_of(&w.st, g0, "x").unwrap()[0].name, "member-a 的結果");
    let work = anime_core::store::upsert_work(&db, &anime_core::store::NewWork { bgm_id: Some(7), name: "x".into(), ..Default::default() }).unwrap();
    for how in [Change::MeIsSomeoneElse, Change::NewToken] {
        let before = theater::identity_of(&w.st).unwrap().gen;
        let published = events_named(&w, "theater-identity");
        change(&w, how);
        // the new token is confirmed by `/me` as the page's check does
        member_cmds::status_of(&w.st, &db, true).unwrap();
        let now = theater::identity_of(&w.st).unwrap();
        assert!(now.gen > before && now.member, "{how:?}: {now:?}");
        assert!(events_named(&w, "theater-identity") > published, "{how:?}: the change is published");
        let asked = w.http.requests().len();
        let links = count(&w.st, "theater_links");
        let mut old = args(&w.st, true);
        old.gen = before;
        for e in [
            theater::status_of(&w.st, before).unwrap_err(),
            theater::search_of(&w.st, before, "x").unwrap_err(),
            theater::item_of(&w.st, before, ITEM).unwrap_err(),
            theater::mapping_of(&w.st, before, work).unwrap_err(),
            theater::set_link_of(&w.st, before, work, Some(ITEM)).unwrap_err(),
            theater::set_episode_of(&w.st, before, work, 1, Some(ITEM)).unwrap_err(),
            theater::site_url_of(&w.st, before, "Series", Some(ITEM)).unwrap_err(),
            format!("{:#}", play_shown(&w.st, &old).unwrap_err()),
        ] {
            assert!(e.contains(theater::IDENTITY_CHANGED), "{how:?}: {e}");
        }
        assert_eq!(w.http.requests().len(), asked, "{how:?}: nothing asked");
        assert_eq!(count(&w.st, "theater_links"), links, "{how:?}: nothing written");
        assert!(w.st.plays.all().is_empty());
    }
    // a search on its way when `/me` confirms someone else for the same
    // token: its hits (the member before's) are dropped
    media_cmds::save_site(&w.st, &db, DEV, TOKEN).unwrap();
    member_cmds::status_of(&w.st, &db, true).unwrap();
    let g = theater::identity_of(&w.st).unwrap().gen;
    assert!(theater::search_of(&w.st, g, "x").is_ok());
    let b = Arc::new(Barrier::new(2));
    *w.site.search_hold.lock().unwrap() = Some(b.clone());
    let st = w.st.clone();
    let h = std::thread::spawn(move || theater::search_of(&st, g, "x"));
    b.wait();
    *w.site.me.lock().unwrap() = Some(me_json("member-d"));
    member_cmds::status_of(&w.st, &db, true).unwrap();
    b.wait();
    let e = h.join().unwrap().unwrap_err();
    assert!(e.contains(theater::IDENTITY_CHANGED), "{e}");
    // 登出: no member at all
    change(&w, Change::Logout);
    let id = theater::identity_of(&w.st).unwrap();
    assert!(!id.member);
    assert!(theater::search_of(&w.st, id.gen, "x").unwrap_err().contains(NOT_MEMBER));
}

// ── review 1: H3 — the last position ─────────────────────────────────────────────────────────────

fn kept_position(st: &AppState) -> Option<f64> {
    st.db().unwrap().conn.query_row("SELECT position_sec FROM theater_items", [], |r| r.get(0)).unwrap()
}

fn pending(st: &AppState) -> usize {
    anime_core::member::theater_rows::pending_count(&st.db().unwrap()).unwrap()
}

/// Review H3: 120 s is written; a Trakt write session starts; the owner
/// watches to 720 s and stops before the session ends. Every write is
/// refused (the Trakt guard stays): the end keeps 720 s on disk and says
/// so; once the session is over it is written by the play's own id, and
/// the next play starts there. When the app closes instead, it waits on
/// disk for the next start.
#[test]
fn h3_a_last_position_refused_during_a_trakt_write_is_written_after_it() {
    for exit in [false, true] {
        let w = member_world();
        w.st.theater.set_timing(Timing {
            renew: Some(Duration::from_secs(60)),
            retry: Duration::from_millis(200),
            resume: Duration::from_millis(100),
            grant: Duration::from_secs(60),
        });
        let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
        let mpv = mpv_now(&w.st);
        mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
        mpv.say(r#"{"event":"property-change","name":"time-pos","data":120.0}"#);
        wait("120 s written", 10.0, || kept_position(&w.st) == Some(120.0));
        // a write session (its row and its lock, as a real one holds them)
        let session = plays::tests::write_session(&w.st);
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(session.lock_path()).unwrap();
        lock.lock().unwrap();
        mpv.say(r#"{"event":"property-change","name":"time-pos","data":720.0}"#);
        wait("mpv's report arrived", 5.0, || w.st.now.lock().unwrap().as_ref().is_some_and(|n| n.position == Some(720.0)));
        std::thread::sleep(Duration::from_millis(300)); // periodic writes are refused meanwhile
        if exit {
            plays::end_all_at_exit(&w.st);
        } else {
            assert!(media_cmds::player_stop_of(&w.st));
        }
        wait("the play ended", 10.0, || w.st.plays.all().is_empty());
        if !exit {
            assert_ended_note(&w, id, theater::RESUME_PENDING_NOTE);
        }
        assert_eq!(kept_position(&w.st), Some(120.0), "the guard held: nothing written during the session");
        assert_eq!(pending(&w.st), 1, "720 s waits on disk");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(kept_position(&w.st), Some(120.0), "still nothing while the session runs");
        plays::tests::end_session(&session);
        drop(lock);
        if exit {
            // the next start
            theater::flush_pending_later(&w.st);
        }
        // written, then its entry goes (one after the other: both waited for)
        wait("720 s written after the session", 10.0, || kept_position(&w.st) == Some(720.0) && pending(&w.st) == 0);
        if !exit {
            let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
            assert_eq!(s.resume_from, player::resume_position(Some(720.0), Some(1400.0), None));
            assert!(media_cmds::player_stop_of(&w.st));
            wait("the play ended", 10.0, || w.st.plays.all().is_empty());
        }
    }
}

/// Review H3: a play whose resume row cannot be taken does not start (it
/// would have no right to write its position): nothing is started, its
/// plan is ended once.
#[test]
fn h3_a_play_whose_resume_row_cannot_be_taken_does_not_start() {
    let w = member_world();
    w.st.db().unwrap().conn.execute_batch("CREATE TRIGGER test_refuse BEFORE INSERT ON theater_items BEGIN SELECT RAISE(ABORT, 'refused'); END;").unwrap();
    let e = format!("{:#}", play_shown(&w.st, &args(&w.st, true)).unwrap_err());
    assert!(e.contains("續看位置讀不到"), "{e}");
    assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty());
    assert!(w.st.now.lock().unwrap().is_none(), "no mpv, nothing shown");
    assert!(w.edge.asked.lock().unwrap().is_empty());
    wait("its plan ended", 10.0, || theater_requests(&w, "/end").len() == 1);
}

// ── review 1: M2 — the operation's id ────────────────────────────────────────────────────────────

fn request_ids(w: &World) -> Vec<String> {
    theater_requests(w, "/plans").iter().map(|r| r.body.as_ref().unwrap()["requestId"].as_str().unwrap().to_string()).collect()
}

/// Review M2: the answer of `plans` is lost (504 at the gateway, the
/// network): the operation's id stays in the settings (nothing of the
/// stream in it), so the next press — or the next start, which reads the
/// same settings — asks with the same id; once answered it goes, and the
/// next play is a new operation. Another purchase confirmed, another item,
/// or a refusal: another id.
#[test]
fn m2_a_lost_plans_answer_is_asked_again_with_the_same_operation_id() {
    let w = member_world();
    let db = w.st.db().unwrap();
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    let e = play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    assert!(theater_error_of(&e).is_some_and(|t| t.is_transient()), "{e:#}");
    let first = request_ids(&w)[0].clone();
    assert_eq!(theater::pending_request_id(&db).as_deref(), Some(first.as_str()), "kept on disk");
    let kept = theater::pending_plans_raw(&db).join(
        "
",
    );
    assert!(!kept.is_empty());
    for secret in [TOKEN, KEY, "SECRET", "yo_media", "http"] {
        assert!(!kept.contains(secret), "{kept}");
    }
    // pressed again: the same operation
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert_eq!(request_ids(&w), vec![first.clone(), first.clone()]);
    assert_eq!(theater::pending_request_id(&db), None, "answered: not kept");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    // the next play is a new operation
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let ids = request_ids(&w);
    assert_ne!(ids[2], first);
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    // lost again, then another purchase is confirmed: another operation
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    let lost = request_ids(&w)[3].clone();
    let mut other = args(&w.st, true);
    other.ack = Some(ack_of("h-2", "2026-12-05T00:00:00Z", 1));
    other.holding = other.ack.as_ref().map(held);
    w.site
        .plans_next
        .lock()
        .unwrap()
        .push(json_response(409, json!({"error": "confirmRequired", "holderId": "h-3", "unlockedAt": "2026-12-06T00:00:00Z", "purchaseNo": 1, "class": "charge"})));
    play_shown(&w.st, &other).unwrap_err();
    let ids = request_ids(&w);
    assert_ne!(ids[4], lost, "another purchase, another operation");
    // a refusal is an answer: that operation goes; the lost one of the first
    // purchase is another operation and stays (review 2 M1: one per purchase)
    assert_eq!(theater::pending_request_id(&db).as_deref(), Some(lost.as_str()), "a refusal is an answer");
    // and another item is another operation too
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    let mut item2 = args(&w.st, true);
    item2.item_id = "abcdefabcdefabcdefabcdefabcdefab".into();
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &item2).unwrap_err();
    let ids = request_ids(&w);
    assert_ne!(ids[5], ids[6]);
}

// ── review 1: M3, M4 — late answers of an older credential; another admin ────────────────────────

/// Review M3: member A's `/me` (now 404) is on its way when member B logs
/// in and plays; then A's 404 comes back — it is not B's: B's identity
/// stays, B's play goes on, nothing moves. And a login whose token admin
/// refuses (401) comes back after another login saved its token: the later
/// token, its member and its play are left alone.
#[test]
fn m3_a_late_refusal_of_an_older_credential_stops_nothing_of_the_member_now() {
    let w = member_world();
    let db = w.st.db().unwrap();
    // A's /me answers 404 from now on, held at the stand-in
    *w.site.me.lock().unwrap() = None;
    let b = Arc::new(Barrier::new(2));
    *w.site.me_hold.lock().unwrap() = Some(b.clone());
    let st = w.st.clone();
    let h = std::thread::spawn(move || {
        let db = st.db().unwrap();
        member_cmds::status_of(&st, &db, true).map(|_| ())
    });
    b.wait();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let gen = w.st.theater.gen();
    b.wait();
    let _ = h.join().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.st.theater.gen(), gen, "A's late 404 moved nothing");
    assert!(theater::identity_of(&w.st).unwrap().member, "B is still confirmed");
    assert_eq!(w.st.plays.all().len(), 1, "B's play goes on");
    assert!(ended_notes(&w).is_empty(), "{:?}", ended_notes(&w));

    // a login with a token admin refuses, its 401 late: B's token stays
    let b = Arc::new(Barrier::new(2));
    *w.site.me_hold.lock().unwrap() = Some(b.clone());
    let st = w.st.clone();
    let h = std::thread::spawn(move || {
        let db = st.db().unwrap();
        member_cmds::login(&st, &db, DEV, TOKEN_REVOKED, "x").map(|_| ())
    });
    b.wait(); // the revoked token is saved, its /me on its way (B's play stopped: another token)
    wait("B's play stopped by the new token", 10.0, || w.st.plays.all().is_empty());
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let gen = w.st.theater.gen();
    b.wait();
    assert!(h.join().unwrap().is_err(), "the refused login says so");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.st.secrets.get(&site::token_key(DEV)).unwrap().as_deref(), Some(TOKEN_B), "B's token stays");
    assert_eq!(w.st.theater.gen(), gen);
    assert!(theater::identity_of(&w.st).unwrap().member);
    assert_eq!(w.st.plays.all().len(), 1, "B's play goes on");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Review M4: another custom admin (a local test site: the only kind that
/// can have one) moves the theater's generation on in the same hold and
/// publishes it — the plays of the identity before stop like for a new
/// token; the same admin again changes nothing.
#[test]
fn m4_another_admin_moves_the_generation_on() {
    const LOCAL: &str = "http://127.0.0.1:47801";
    const TEST_TOKEN: &str = "ydtest_0123456789abcdefghijk";
    let w = world();
    let db = w.st.db().unwrap();
    media_cmds::save_site(&w.st, &db, LOCAL, TEST_TOKEN).unwrap();
    let gen = w.st.theater.gen();
    let published = events_named(&w, "theater-identity");
    member_cmds::set_admin_base(&w.st, &db, "http://127.0.0.1:47802").unwrap();
    assert_eq!(w.st.theater.gen(), gen + 1);
    assert_eq!(events_named(&w, "theater-identity"), published + 1);
    member_cmds::set_admin_base(&w.st, &db, "http://127.0.0.1:47802").unwrap();
    assert_eq!(w.st.theater.gen(), gen + 1, "the same admin: nothing moves");
    member_cmds::set_admin_base(&w.st, &db, "").unwrap();
    assert_eq!(w.st.theater.gen(), gen + 2);
    // the fixed admin of the dev site cannot change: nothing moves
    media_cmds::save_site(&w.st, &db, DEV, TOKEN).unwrap();
    let gen = w.st.theater.gen();
    assert!(member_cmds::set_admin_base(&w.st, &db, "https://example.com").is_err());
    assert_eq!(w.st.theater.gen(), gen);
}

// ── review 1: M6 — the grant's end is the server's ──────────────────────────────────────────────

fn lapsed(w: &World) -> bool {
    ended_notes(w).iter().any(|n| n.contains(theater::RENEW_LAPSED_NOTE))
}

/// Review M6: the grant ends when the server says (`grantExpiresAt` of the
/// plan, then of each renewal), not 15 minutes from when an answer came:
/// with the server's grant short and renewals failing, the play stops when
/// that grant ends (not after the app's own 60 s); a renewal's new end
/// counts from its own time; a renewal that hangs is waited for only until
/// the grant ends.
#[test]
fn m6_the_grant_ends_when_the_server_says() {
    let fast = Timing { renew: Some(Duration::from_millis(300)), retry: Duration::from_millis(200), resume: Duration::from_secs(60), grant: Duration::from_secs(60) };
    // the plan's grant: 3 s; every renewal fails (busy)
    let w = member_world();
    w.st.theater.set_timing(fast);
    *w.site.grant_in.lock().unwrap() = Duration::from_secs(3);
    w.site.renew_next.lock().unwrap().extend((0..200).map(|_| json_response(503, json!({"error": "busy"}))));
    let t = Instant::now();
    let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
    wait("the play stopped when the grant ended", 15.0, || w.st.plays.all().is_empty());
    let took = t.elapsed();
    assert_ended_note(&w, id, theater::RENEW_LAPSED_NOTE);
    assert!(took >= Duration::from_millis(1500) && took < Duration::from_secs(8), "stopped near the server's end, not 60 s: {took:?}");
    assert!(theater_requests(&w, "/renew").len() >= 3, "retried while the grant had time");

    // The first renewal extends the two-second plan well beyond GRANT_STEP.
    // Script every answer before playback so the recorder cannot race the first success.
    let w = member_world();
    w.st.theater.set_timing(Timing { renew: Some(Duration::from_millis(500)), ..fast });
    *w.site.grant_in.lock().unwrap() = Duration::from_secs(2);
    let t = Instant::now();
    w.site.renew_next.lock().unwrap().push(json_response(200, json!({"grantExpiresAt": grant_at(Duration::from_secs(6))})));
    w.site.renew_next.lock().unwrap().extend((0..200).map(|_| json_response(503, json!({"error": "busy"}))));
    let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
    let mpv = mpv_now(&w.st);
    wait("the play stopped when the renewed grant ended", 15.0, || w.st.plays.all().is_empty());
    let took = mpv.sent("\"quit\"")[0].duration_since(t);
    assert_ended_note(&w, id, theater::RENEW_LAPSED_NOTE);
    assert!(took >= Duration::from_secs(4) && took < Duration::from_secs(8), "renewed grant ends at 6 s: {took:?}");
    assert!(theater_requests(&w, "/renew").len() >= 2, "retried after the extension");

    // a renewal that hangs past the grant's end: not waited for beyond it
    let w = member_world();
    w.st.theater.set_timing(Timing { renew: Some(Duration::from_millis(200)), ..fast });
    *w.site.grant_in.lock().unwrap() = Duration::from_secs(2);
    *w.site.renew_delay.lock().unwrap() = Duration::from_secs(8);
    let t = Instant::now();
    let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
    wait("the play stopped when the grant ended", 15.0, || w.st.plays.all().is_empty());
    assert_ended_note(&w, id, theater::RENEW_LAPSED_NOTE);
    assert!(t.elapsed() < Duration::from_secs(6), "not the 8 s of the hanging call: {:?}", t.elapsed());
    *w.site.renew_delay.lock().unwrap() = Duration::ZERO;
}

// ── review 2: one gate for every side effect ──────────────────────────────────────────────────

/// Review 2 H1 (spawn 已進入、尚未返回): member A's play passed every check
/// and its mpv is running, but `spawn` has not returned when member B logs
/// in (the retirement finds no player in the list yet). A's start goes on:
/// its player is never published — not in the list, not the 正在播放 record —
/// its mpv is closed, nothing of the play is answered, and its plan is
/// ended once with A's own snapshot.
#[test]
fn r2_h1_a_player_started_while_the_identity_changes_is_never_published() {
    let w = member_world();
    let _host = with_host(&w);
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.in_spawn.lock().unwrap() = Some(b.clone());
    let (st, a) = (w.st.clone(), args(&w.st, true));
    let h = std::thread::spawn(move || play_shown(&st, &a).map_err(|e| format!("{e:#}")));
    b.wait(); // A's mpv runs; spawn has not returned
    let job = w.st.theater.jobs().first().cloned().expect("A's play is registered");
    let mpv = testkit::mpv_for(&job.proxy_url());
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    assert!(w.st.plays.all().is_empty(), "the retirement found no player to stop");
    b.wait(); // A's spawn returns
    let e = h.join().unwrap().unwrap_err();
    assert!(e.contains(theater::IDENTITY_NOTE), "{e}");
    assert!(w.st.plays.all().is_empty(), "never in the list");
    assert!(w.st.now.lock().unwrap().as_ref().is_none(), "never the 正在播放 record");
    assert!(events_named(&w, "show-now-playing") == 0);
    assert_eq!(job.pipe_now().as_deref(), Some(mpv.pipe.as_str()));
    wait("A's mpv is closed", 10.0, || mpv.player.gone());
    wait("A's command pipe is gone", 5.0, || mpv.unregistered());
    wait("A's plan ended", 10.0, || ends_with_token(&w, TOKEN) == 1);
    let end = theater_requests(&w, "/end").into_iter().find(|r| bearer(r).as_deref() == Some(TOKEN)).unwrap();
    assert_eq!(end.body.as_ref().unwrap()["expectedMemberId"], "member-a");
    assert_eq!(theater_requests(&w, "/plans").len(), 1);
    assert!(w.st.theater.jobs().is_empty());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ends_with_token(&w, TOKEN), 1, "A's end once");
}

/// Review 2 H6: member A presses 線上看 while another media command holds
/// the admission; A's command took its snapshot and waits. Member B logs in;
/// the admission is released. A's `plans` never goes out (nothing is asked
/// of the website at all: no purchase can be marked watched for A), the id
/// made for this press is not kept, and nothing plays.
#[test]
fn r2_h6_a_plans_waiting_for_the_admission_is_never_sent_after_the_identity_changed() {
    let w = member_world();
    let db = w.st.db().unwrap();
    let adm = anime_core::gate::admit_media(&db, Duration::from_secs(5)).unwrap();
    let (st, a) = (w.st.clone(), args(&w.st, true));
    let h = std::thread::spawn(move || play_shown(&st, &a).map_err(|e| format!("{e:#}")));
    wait("A's play waits for the admission", 10.0, || w.st.theater.holds.at_admission.load(std::sync::atomic::Ordering::SeqCst));
    std::thread::sleep(Duration::from_millis(100));
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    drop(adm);
    let e = h.join().unwrap().unwrap_err();
    assert!(e.contains(theater::IDENTITY_CHANGED), "{e}");
    assert_eq!(theater_requests(&w, "/plans").len(), 0, "plans was never sent");
    assert!(theater_requests(&w, "").iter().all(|r| !r.url.contains("/plans")));
    assert_eq!(theater::pending_request_id(&db), None, "the id made for this press is not kept");
    assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty());
    // control: B's own press goes out, with B's token
    let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert!(!s.already);
    let plans = theater_requests(&w, "/plans");
    assert_eq!(plans.len(), 1);
    assert_eq!(bearer(&plans[0]).as_deref(), Some(TOKEN_B));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("B's play stopped", 10.0, || w.st.plays.all().is_empty());
}

/// The identity kept now for the dev site: its member id.
fn kept_member(st: &AppState) -> Option<String> {
    let v = st.db().unwrap().setting(&anime_core::member::identity_setting_key("https://dev.example.test:443")).unwrap()?;
    serde_json::from_str::<Value>(&v).ok()?["member_id"].as_str().map(String::from)
}

/// Review 2 H5 (同 token 的兩個 /me 反序完成): one token; its first `/me`
/// reads member A and is slow; the website now says member B, and a second
/// `/me` confirms B. Then the first answer (A) comes: it writes nothing —
/// B stays confirmed, the generation does not move, nothing is published,
/// B's play goes on.
#[test]
fn r2_h5_of_two_me_of_one_token_only_the_one_sent_last_writes() {
    let w = member_world();
    assert_eq!(kept_member(&w.st).as_deref(), Some("member-a"));
    let b = Arc::new(Barrier::new(2));
    *w.site.me_hold.lock().unwrap() = Some(b.clone());
    let st = w.st.clone();
    let first = std::thread::spawn(move || {
        let db = st.db().unwrap();
        member_cmds::status_of(&st, &db, true).map(|_| ())
    });
    b.wait(); // the first /me read member A and waits
    *w.site.me.lock().unwrap() = Some(me_json("member-b"));
    let db = w.st.db().unwrap();
    member_cmds::status_of(&w.st, &db, true).unwrap();
    assert_eq!(kept_member(&w.st).as_deref(), Some("member-b"), "the second /me confirmed B");
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let gen = w.st.theater.gen();
    let published = events_named(&w, "theater-identity");
    b.wait(); // A's answer, late
    first.join().unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(kept_member(&w.st).as_deref(), Some("member-b"), "A was not written back");
    assert_eq!(w.st.theater.gen(), gen, "nothing moved");
    assert_eq!(events_named(&w, "theater-identity"), published, "nothing published");
    assert_eq!(w.st.plays.all().len(), 1, "B's play goes on");
    assert!(ended_notes(&w).is_empty(), "{:?}", ended_notes(&w));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Review 2 M2: a local test site's login with a custom admin; that admin's
/// refusal (401) comes late, after the owner gave the site another admin
/// (the same token, the same token set). The refusal was the old admin's:
/// the token and its binding stay.
#[test]
fn r2_m2_a_late_refusal_of_an_older_admin_forgets_nothing() {
    let w = world();
    let db = w.st.db().unwrap();
    media_cmds::save_site(&w.st, &db, LOCAL_SITE, LOCAL_TOKEN).unwrap();
    member_cmds::set_admin_base(&w.st, &db, LOCAL_ADMIN_1).unwrap();
    let b = Arc::new(Barrier::new(2));
    *w.site.me_hold.lock().unwrap() = Some(b.clone());
    let st = w.st.clone();
    let h = std::thread::spawn(move || {
        let db = st.db().unwrap();
        member_cmds::login(&st, &db, LOCAL_SITE, LOCAL_TOKEN, "x").map(|_| ())
    });
    b.wait(); // the login's /me is on its way to the first admin
    member_cmds::set_admin_base(&w.st, &db, LOCAL_ADMIN_2).unwrap();
    let set = db.setting(&anime_core::member::token_set_key("http://127.0.0.1:47811")).unwrap();
    b.wait(); // the first admin's 401
    assert!(h.join().unwrap().is_err(), "the refused login says so");
    assert_eq!(w.st.secrets.get(&site::token_key(LOCAL_SITE)).unwrap().as_deref(), Some(LOCAL_TOKEN), "the token stays");
    assert_eq!(db.setting(&anime_core::member::token_set_key("http://127.0.0.1:47811")).unwrap(), set, "its set stays");
    assert!(db.setting(&anime_core::member::bound_setting_key("http://127.0.0.1:47811")).unwrap().is_some(), "its binding stays");
    // control: the admin that refused is the one now — the same late refusal forgets it
    member_cmds::set_admin_base(&w.st, &db, LOCAL_ADMIN_1).unwrap();
    assert!(member_cmds::login(&w.st, &db, LOCAL_SITE, LOCAL_TOKEN, "x").is_err());
    assert_eq!(w.st.secrets.get(&site::token_key(LOCAL_SITE)).unwrap().unwrap_or_default(), "", "forgotten");
}

/// Review 2 H3 (兩個 writer 的先後): the periodic writer took the 120 s not
/// yet written and is held before the database; the owner seeks to 720 s
/// and stops. The end's write comes after the periodic one — never before
/// it — so the position kept is 720 s, and the next play starts there.
#[test]
fn r2_h3_the_ends_position_is_the_last_one_written() {
    let w = member_world();
    w.st.theater.set_timing(Timing { renew: Some(Duration::from_secs(60)), retry: Duration::from_millis(200), resume: Duration::from_millis(100), grant: Duration::from_secs(60) });
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let mpv = mpv_now(&w.st);
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.resume_write.lock().unwrap() = Some(b.clone());
    mpv.say(r#"{"event":"property-change","name":"duration","data":1400.0}"#);
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":120.0}"#);
    b.wait(); // the periodic writer has 120 s and waits before the database
    let job = w.st.theater.jobs()[0].clone();
    mpv.say(r#"{"event":"property-change","name":"time-pos","data":720.0}"#);
    wait("mpv's report arrived", 5.0, || w.st.now.lock().unwrap().as_ref().is_some_and(|n| n.position == Some(720.0)));
    let st = w.st.clone();
    let stop = std::thread::spawn(move || media_cmds::player_stop_of(&st));
    // the end comes meanwhile: its write is next (it waits for the periodic one)
    wait("the play's end began", 10.0, || job.is_over());
    std::thread::sleep(Duration::from_millis(300));
    b.wait(); // the periodic write goes on
    assert!(stop.join().unwrap());
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(kept_position(&w.st), Some(720.0), "the end's position is the last written");
    assert_eq!(pending(&w.st), 0);
    let s = play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert_eq!(s.resume_from, player::resume_position(Some(720.0), Some(1400.0), None));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// The danmaku proxy's match requests: (token, fileName) of each.
fn danmaku_matches_asked(w: &World) -> Vec<(String, String)> {
    w.http
        .requests()
        .into_iter()
        .filter(|r| r.url.ends_with("/api/danmaku/match"))
        .map(|r| (bearer(&r).unwrap_or_default(), r.body.as_ref().and_then(|b| b["fileName"].as_str().map(String::from)).unwrap_or_default()))
        .collect()
}

/// Review 2 H2 (同一檔案、兩個會員、不同本機標題): member A plays the item
/// under A's own title and its danmaku are matched; member B (another
/// token) plays the same item and source — the same size — under another
/// title. B's danmaku are B's own: B's play asks the proxy itself (A's
/// match is not reused), and B's 重新比對 asks with B's title and token,
/// never A's. While B plays, A's video can neither be rechecked nor have a
/// candidate picked: refused before anything is sent or changed.
#[test]
fn r2_h2_two_members_danmaku_of_the_same_item_are_each_their_own() {
    let w = member_world();
    *w.site.danmaku_matches.lock().unwrap() = true;
    let db = w.st.db().unwrap();
    let a_key = danmaku_key_now(&w);
    let mut a = args(&w.st, true);
    a.title = "甲的作品 第 3 集".into();
    play_shown(&w.st, &a).unwrap();
    wait("A's danmaku matched", 10.0, || anime_core::media::danmaku(&db, &a_key).unwrap().is_some_and(|r| r.state == anime_core::media::DanmakuState::Matched));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("A's play stopped", 10.0, || w.st.plays.all().is_empty());
    let a_row = anime_core::media::danmaku(&db, &a_key).unwrap().unwrap();
    assert!(a_row.file_name.contains("甲"), "{}", a_row.file_name);
    // B: another token, the same item, source and size, another title
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    let b_key = danmaku_key_now(&w);
    assert_ne!(a_key, b_key);
    let mut bargs = args(&w.st, true);
    bargs.title = "乙的作品 第 3 集".into();
    play_shown(&w.st, &bargs).unwrap();
    wait("B's own match request", 10.0, || danmaku_matches_asked(&w).iter().any(|(t, _)| t == TOKEN_B));
    wait("B's danmaku known", 10.0, || anime_core::media::danmaku(&db, &b_key).unwrap().is_some());
    // 重新比對 of B's video: B's title, B's token
    let asked = danmaku_matches_asked(&w).len();
    media_cmds::danmaku_recheck_of(&w.st, &db, &b_key, None, None).unwrap();
    let all = danmaku_matches_asked(&w);
    assert_eq!(all.len(), asked + 1);
    let (token, name) = all.last().unwrap().clone();
    assert_eq!(token, TOKEN_B);
    assert!(name.contains("乙") && !name.contains("甲"), "{name}");
    assert!(all.iter().filter(|(t, _)| t == TOKEN_B).all(|(_, n)| !n.contains("甲")), "{all:?}");
    // A's video while B plays: refused, nothing sent, nothing changed
    let e = media_cmds::danmaku_recheck_of(&w.st, &db, &a_key, None, None).unwrap_err();
    assert!(e.contains("放映廳"), "{e}");
    let e = media_cmds::danmaku_pick_of(&w.st, &db, &a_key, "123450003").unwrap_err();
    assert!(e.contains("放映廳"), "{e}");
    assert_eq!(danmaku_matches_asked(&w).len(), asked + 1);
    let a_after = anime_core::media::danmaku(&db, &a_key).unwrap().unwrap();
    assert_eq!((a_after.updated_at.clone(), a_after.file_name.clone()), (a_row.updated_at.clone(), a_row.file_name.clone()), "A's row unchanged");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("B's play stopped", 10.0, || w.st.plays.all().is_empty());
}

/// Review 2 M1: the operation is the purchase's, not the reminder's. A
/// confirmed press whose answer is lost; after a restart the item is read
/// again and asks for no reminder (the website registered it), so the next
/// press has no `ack` — it is still the same operation: the same id, sent
/// with the `ack` it was first sent with. Two items lost in turn each keep
/// their own id. `planPending` keeps the id for the next press. A new token
/// of the same member is another operation.
#[test]
fn r2_m1_an_operation_is_its_purchases_whatever_the_reminder_says_now() {
    let w = member_world();
    let db = w.st.db().unwrap();
    let ack_of = |r: &Request| r.body.as_ref().unwrap().get("ack").cloned();
    // lost, then pressed again with no reminder (no ack): the same operation and its ack
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    let mut item2 = args(&w.st, true);
    item2.item_id = "abcdefabcdefabcdefabcdefabcdefab".into();
    item2.ack = Some(self::ack_of("h-9", "2026-12-02T00:00:00Z", 1));
    item2.holding = item2.ack.as_ref().map(held);
    play_shown(&w.st, &item2).unwrap_err();
    let ids = request_ids(&w);
    assert_ne!(ids[0], ids[1], "two items, two operations");
    assert_eq!(theater::pending_plans_raw(&db).len(), 2, "both kept: one does not replace the other");
    play_shown(&w.st, &args(&w.st, false)).unwrap();
    let plans = theater_requests(&w, "/plans");
    assert_eq!(request_ids(&w)[2], ids[0], "the first item's own operation");
    assert_eq!(ack_of(&plans[2]), ack_of(&plans[0]), "with the ack it was first sent with");
    assert!(ack_of(&plans[2]).is_some());
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(theater::pending_plans_raw(&db).len(), 1, "the second item's still waits");
    // the second item: still its own id
    play_shown(&w.st, &{
        let mut a = item2.clone();
        a.ack = None;
        a
    })
    .unwrap();
    assert_eq!(request_ids(&w)[3], ids[1]);
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert!(theater::pending_plans_raw(&db).is_empty());
    // planPending: the website still works on this id — kept, asked again with it
    w.site.plans_next.lock().unwrap().push(json_response(409, json!({"error": "planPending"})));
    let e = play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::PlanPending));
    let pending = request_ids(&w)[4].clone();
    assert_eq!(theater::pending_request_id(&db).as_deref(), Some(pending.as_str()));
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert_eq!(request_ids(&w)[5], pending);
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    // a new token of the same member: another operation
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &args(&w.st, true)).unwrap_err();
    let lost = request_ids(&w)[6].clone();
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    assert_ne!(request_ids(&w)[7], lost, "another token set, another operation");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Review 2 M3: every `renew` is answered 200 with the same end of the
/// grant (it does not move on). The app keeps that end and asks again only
/// after a wait — never at once, again and again, in the grant's last
/// second — and stops when the grant ends, with the note.
#[test]
fn r2_m3_a_renewal_that_does_not_move_the_grant_on_is_not_asked_again_at_once() {
    let w = member_world();
    w.st.theater.set_timing(Timing { renew: Some(Duration::from_millis(500)), retry: Duration::from_millis(200), resume: Duration::from_secs(60), grant: Duration::from_secs(60) });
    let end = grant_at(Duration::from_secs(3));
    *w.site.renew_same.lock().unwrap() = Some(end.clone());
    w.site.plans_next.lock().unwrap().push(json_response(200, plan_json("2099-01-01T00:00:00Z", "member-a", &end, PLAN)));
    let t = Instant::now();
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    wait("the grant ended", 10.0, || lapsed(&w));
    let took = t.elapsed();
    let renewals = theater_requests(&w, "/renew").len();
    assert!(took >= Duration::from_millis(1500) && took < Duration::from_secs(6), "{took:?}");
    assert!((2..=20).contains(&renewals), "{renewals} renewals");
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Review 2 M⑥: the app's own keys for a `plans` operation and a play's
/// danmaku are under the prefixes the downgrade clears.
#[test]
fn r2_m6_the_apps_theater_keys_are_under_the_prefixes_the_downgrade_clears() {
    assert!(theater::PENDING_PLAN_PREFIX.starts_with(anime_core::db::V3_PENDING_PLANS));
    assert!(theater::danmaku_key_of("0123456789abcdef", "bbbb", 1400).starts_with(anime_core::db::V3_DANMAKU));
    assert_eq!(anime_core::member::theater_rows::PENDING_PREFIX, anime_core::db::V3_PENDING_POSITIONS);
}

/// Review 2 L1: the retired plays' 3 s run from the retirement itself, and
/// their `end` senders go out before any stop. The stop thread is held past
/// the 3 s; once it runs, A's `end` (old snapshot) goes at once, while the
/// stops are still held.
#[test]
fn r2_l1_the_end_of_a_retired_play_is_sent_by_the_retirements_own_deadline_before_the_stops() {
    let w = member_world();
    let _host = with_host(&w);
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let (late, stops) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    *w.st.theater.holds.retired_stop.lock().unwrap() = Some(late.clone());
    *w.st.theater.holds.retired_stops.lock().unwrap() = Some(stops.clone());
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    late.wait();
    std::thread::sleep(Duration::from_millis(3300));
    late.wait(); // the stop thread runs, past the retirement's 3 s
    stops.wait(); // its senders are out; the stops are held
    let t = Instant::now();
    while ends_with_token(&w, TOKEN) == 0 && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ends_with_token(&w, TOKEN), 1, "A's end, before the stops and without another 3 s");
    assert_eq!(w.st.plays.all().len(), 1, "A's play is not stopped yet");
    stops.wait();
    wait("A's play stopped", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(ends_with_token(&w, TOKEN), 1, "A's end once");
}

/// Review 2 L2: the name a 放映廳 play's danmaku match sends is the play's
/// title as the page gave it (`<作品> 第 N 集`), whole — not cut as a file
/// name would be (a dot is no extension) — at the start and on 重新比對.
#[test]
fn r2_l2_a_theater_plays_danmaku_name_is_its_title_whole() {
    let w = member_world();
    *w.site.danmaku_matches.lock().unwrap() = true;
    let db = w.st.db().unwrap();
    let key = danmaku_key_now(&w);
    let mut a = args(&w.st, true);
    a.title = "Dr.STONE 第 5 集".into();
    play_shown(&w.st, &a).unwrap();
    wait("the match asked", 10.0, || !danmaku_matches_asked(&w).is_empty());
    assert_eq!(danmaku_matches_asked(&w)[0].1, "Dr.STONE 第 5 集");
    // (the stand-in answers 第 3 集: a candidate to confirm, kept under the title)
    wait("the row", 10.0, || anime_core::media::danmaku(&db, &key).unwrap().is_some_and(|r| r.file_name == "Dr.STONE 第 5 集"));
    let before = danmaku_matches_asked(&w).len();
    media_cmds::danmaku_recheck_of(&w.st, &db, &key, None, None).unwrap();
    let all = danmaku_matches_asked(&w);
    assert_eq!(all.len(), before + 1);
    assert_eq!(all[before].1, "Dr.STONE 第 5 集");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play stopped", 10.0, || w.st.plays.all().is_empty());
}

#[test]
fn renewal_waiting_to_send_cannot_outlive_the_grant() {
    let w = member_world();
    *w.site.grant_in.lock().unwrap() = Duration::from_secs(2);
    w.st.theater.set_timing(Timing { renew: Some(Duration::from_millis(200)), ..Timing::default() });
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.renew_thread.lock().unwrap() = Some(b.clone());
    let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
    let job = w.st.theater.jobs()[0].clone();
    b.wait();
    // The worker timed out. The player is still closing and has the same identity.
    wait("grant timed out", 5.0, || job.note().as_deref() == Some(theater::RENEW_LAPSED_NOTE));
    assert!(!job.is_over());
    b.wait();
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    assert_ended_note(&w, id, theater::RENEW_LAPSED_NOTE);
    assert_eq!(job.renewals(), 0);
    assert!(theater_requests(&w, "/renew").is_empty());
}

/// Review 2, side-effect table (renew): a renewal's thread is made, then
/// the identity changes before it sends: the renewal is never sent (it is
/// approved on its thread, right before the network); A's play stops and
/// its end goes once with A's snapshot.
#[test]
fn r2_a_renewal_whose_thread_starts_after_the_identity_changed_is_never_sent() {
    let w = member_world();
    let _host = with_host(&w);
    w.st.theater.set_timing(theater::Timing { renew: Some(Duration::from_millis(300)), ..theater::Timing::default() });
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.renew_thread.lock().unwrap() = Some(b.clone());
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    b.wait(); // the renewal's thread is made, before its send
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    b.wait();
    wait("A's play stopped", 10.0, || w.st.plays.all().is_empty());
    wait("A's end", 10.0, || ends_with_token(&w, TOKEN) == 1);
    assert_eq!(theater_requests(&w, "/renew").len(), 0, "no renewal went out");
}

/// Review 2, side-effect table (播放 again): the page is told to show the
/// play (show-now-playing) only in the gate; an identity change right
/// after it finds nothing more of A's play sent to the page.
#[test]
fn r2_pressed_again_the_page_is_told_to_show_the_play_only_while_it_is_the_members() {
    let w = member_world();
    let _host = with_host(&w);
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    let b = Arc::new(Barrier::new(2));
    *w.st.theater.holds.after_mine.lock().unwrap() = Some(b.clone());
    let (st, a) = (w.st.clone(), args(&w.st, true));
    let h = std::thread::spawn(move || play_shown(&st, &a).map(|s| s.already).map_err(|e| format!("{e:#}")));
    b.wait(); // found to be this member's: told in the gate
    let db = w.st.db().unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    let shown = events_named(&w, "show-now-playing");
    b.wait();
    assert_eq!(h.join().unwrap(), Ok(true));
    assert_eq!(events_named(&w, "show-now-playing"), shown, "nothing told after the identity changed");
    wait("A's play stopped", 10.0, || w.st.plays.all().is_empty());
}

/// Review 3 A2: two sites. Y (the dev site) has member A confirmed, A's
/// mapping and A's calendar kept; the website now says Y's token is member
/// B. X (a local test site) is current and its status check has taken its
/// client, not yet its `/me` number. The owner goes back to Y (its token
/// and its last confirmation kept) and checks again: Y's `/me` is on its way
/// when X's old check goes on. X's check, whose credential is no longer the
/// one of record, sends nothing and takes no number; Y's answer (B) is
/// written: the member, the calendar and the mapping are B's.
#[test]
fn r3_a2_an_old_check_of_another_site_never_voids_the_current_sites_confirmation() {
    let w = member_world();
    let db = w.st.db().unwrap();
    assert_eq!(kept_member(&w.st).as_deref(), Some("member-a"));
    // A's mapping and A's calendar, kept
    let work = anime_core::store::upsert_work(&db, &anime_core::store::NewWork { bgm_id: Some(7), name: "テスト".into(), ..Default::default() }).unwrap();
    theater::set_link_of(&w.st, w.st.theater.gen(), work, Some(ITEM)).unwrap();
    let cal = member_cmds::calendar_of(&w.st, &db, Some("2026-12-12".into()), Some(7), None, false).unwrap();
    assert_eq!(cal.window.items[0].show_title, "member-a");
    // X: the local test site, its own admin (no /me there: 404)
    media_cmds::save_site(&w.st, &db, LOCAL_SITE, LOCAL_TOKEN).unwrap();
    member_cmds::set_admin_base(&w.st, &db, LOCAL_ADMIN_2).unwrap();
    let _ = member_cmds::login(&w.st, &db, LOCAL_SITE, LOCAL_TOKEN, "x");
    // X's status check takes its client and stops before its /me number
    let x = Arc::new(Barrier::new(2));
    let x2 = x.clone();
    let once = Arc::new(AtomicBool::new(true));
    w.st.member.probes.lock().unwrap().before_me_number = Some(Arc::new(move || {
        if once.swap(false, Ordering::SeqCst) {
            x2.wait();
            x2.wait();
        }
    }));
    let st = w.st.clone();
    let xh = std::thread::spawn(move || {
        let db = st.db().unwrap();
        let _ = member_cmds::status_of(&st, &db, true);
    });
    x.wait();
    // back to Y (only the site: its token and last confirmation stay); Y's token is B's now
    media_cmds::save_site(&w.st, &db, DEV, "").unwrap();
    assert_eq!(kept_member(&w.st).as_deref(), Some("member-a"));
    *w.site.me.lock().unwrap() = Some(me_json("member-b"));
    let y = Arc::new(Barrier::new(2));
    *w.site.me_hold.lock().unwrap() = Some(y.clone());
    let st = w.st.clone();
    let yh = std::thread::spawn(move || {
        let db = st.db().unwrap();
        member_cmds::status_of(&st, &db, true).map(|_| ())
    });
    y.wait(); // Y's /me is on its way
    x.wait(); // X's old check goes on
    xh.join().unwrap();
    y.wait(); // Y's answer: B
    yh.join().unwrap().unwrap();
    assert_eq!(kept_member(&w.st).as_deref(), Some("member-b"), "Y's confirmation of B is written");
    let cal = member_cmds::calendar_of(&w.st, &db, Some("2026-12-12".into()), Some(7), None, false).unwrap();
    assert_eq!(cal.window.items[0].show_title, "member-b", "B's calendar, not A's kept one");
    let m = theater::mapping_of(&w.st, w.st.theater.gen(), work).unwrap();
    assert_eq!(m.item_id, None, "B's mapping, not A's");
}

/// The play leaves the list before the page receives its end event.
fn ended(w: &World, id: u64) -> Value {
    let mut event = None;
    wait(&format!("playback-ended for play {id}"), 10.0, || {
        event = w.events.lock().unwrap().iter().find(|(n, p)| n == "playback-ended" && p["play_id"].as_u64() == Some(id)).map(|(_, p)| p.clone());
        event.is_some()
    });
    event.unwrap()
}

fn assert_ended_note(w: &World, id: u64, note: &str) {
    let event = ended(w, id);
    assert!(event["note"].as_str().is_some_and(|text| text.contains(note)), "{event}");
}

/// Review 3 A1: a 放映廳 play's end names the generation it was played as —
/// its own, also when it comes after the member changed (the page then shows
/// nothing of it); a file's end names none (its notice is as before).
#[test]
fn r3_a1_a_theater_plays_end_names_its_generation_and_a_files_names_none() {
    let w = member_world();
    let _host = with_host(&w);
    let db = w.st.db().unwrap();
    // 正常結束: A's own generation, the one now
    let gen_a = w.st.theater.gen();
    let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
    assert!(media_cmds::player_stop_of(&w.st));
    wait("A's play ended", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(ended(&w, id)["theater_gen"], json!(gen_a));
    // 換會員→晚到的結束: A's play ends after B logged in — it still names A's generation
    let id = play_shown(&w.st, &args(&w.st, true)).unwrap().play_id;
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    assert_ne!(w.st.theater.gen(), gen_a);
    wait("A's play ended", 10.0, || w.st.plays.all().is_empty());
    assert_eq!(ended(&w, id)["theater_gen"], json!(gen_a));
    // a file: none
    let work = anime_core::store::upsert_work(&db, &anime_core::store::NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
    let path = w._tmp.path().join("[G] テスト - 05 [1080p].mkv");
    std::fs::write(&path, vec![9u8; 4096]).unwrap();
    let folder = anime_core::store::add_folder(&db, &w._tmp.path().to_string_lossy(), Some(work)).unwrap();
    let file = anime_core::store::upsert_file(&db, folder, &path.to_string_lossy(), 4096, Some(5), &json!({})).unwrap();
    {
        let _adm = anime_core::gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        media_cmds::play_local(&w.st, &db, file).unwrap();
    }
    let id = w.st.now.lock().unwrap().as_ref().unwrap().id;
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the file's play ended", 10.0, || w.st.plays.all().is_empty());
    let ev = ended(&w, id);
    assert!(ev["file_id"].as_i64().is_some_and(|f| f > 0) && ev["theater_gen"].is_null(), "{ev}");
}

/// Review 3 M1: with the app's own wait after an answer that does not move
/// the grant on (the floor of 5 s, the retry of 30 s; only the renew time is
/// made 1 s): a grant 3 s long whose renewals never move it on. The first
/// answer comes with 2 s left: the play stops by the grant's end — not after
/// the 5 s wait the next renewal would have had — and nothing is asked once
/// it has ended.
#[test]
fn r3_m1_a_grant_not_moved_on_stops_the_play_at_its_end_with_the_apps_own_timing() {
    let w = member_world();
    w.st.theater.set_timing(Timing { renew: Some(Duration::from_secs(1)), ..Timing::default() });
    let end = grant_at(Duration::from_secs(3));
    *w.site.renew_same.lock().unwrap() = Some(end.clone());
    w.site.plans_next.lock().unwrap().push(json_response(200, plan_json("2099-01-01T00:00:00Z", "member-a", &end, PLAN)));
    let t = Instant::now();
    play_shown(&w.st, &args(&w.st, true)).unwrap();
    wait("the grant ended", 10.0, || lapsed(&w));
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(1500) && took < Duration::from_millis(3800), "stopped at {took:?}, the grant ended at 3 s");
    let renewals = theater_requests(&w, "/renew").len();
    assert!((1..=2).contains(&renewals), "{renewals} renewals");
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(theater_requests(&w, "/renew").len(), renewals, "nothing asked after the end");
}

/// The danmaku row of the play shown now: its key and offset.
fn now_offset(w: &World) -> Option<(String, f64)> {
    let key = w.st.now.lock().unwrap().as_ref()?.media_key.clone()?;
    let row = anime_core::media::danmaku(&w.st.db().unwrap(), &key).unwrap()?;
    Some((key, row.offset_sec))
}

/// Review 3 M5: a danmaku control (offset, on/off) is for the play it was
/// pressed for. Its own play at its own generation: written to that play's
/// key. Another play's id (the one before, now ended): refused, nothing
/// written. Pressed while the media admission is held and the member
/// changes before it is let through: refused once the admission comes,
/// nothing written.
#[test]
fn r3_m5_a_danmaku_control_applies_only_to_the_play_and_identity_it_was_pressed_for() {
    let w = member_world();
    let _host = with_host(&w);
    *w.site.danmaku_matches.lock().unwrap() = true;
    let db = w.st.db().unwrap();
    let a = play_shown(&w.st, &args(&w.st, true)).unwrap();
    wait("A's danmaku row", 10.0, || now_offset(&w).is_some());
    let gen = w.st.theater.gen();
    media_cmds::danmaku_set_offset_of(&w.st, a.play_id, Some(gen), 2.0).unwrap();
    assert_eq!(now_offset(&w).unwrap().1, 2.0, "its own play: written");
    // another play's id: refused
    let e = media_cmds::danmaku_set_offset_of(&w.st, a.play_id + 1000, None, 5.0).unwrap_err();
    assert_eq!(e, media_cmds::CONTROL_PLAY_GONE);
    assert!(media_cmds::danmaku_set_enabled_of(&w.st, a.play_id + 1000, None, false).is_err());
    let (key, off) = now_offset(&w).unwrap();
    assert_eq!(off, 2.0);
    assert!(anime_core::media::danmaku(&db, &key).unwrap().unwrap().enabled);
    // a generation that is not the play's: refused
    assert!(media_cmds::danmaku_set_offset_of(&w.st, a.play_id, Some(gen + 1), 6.0).is_err());
    assert!(media_cmds::danmaku_set_offset_of(&w.st, a.play_id, None, 6.0).is_err());
    // pressed while the admission is held; B logs in before it comes
    let adm = anime_core::gate::admit_media(&db, Duration::from_secs(5)).unwrap();
    let st = w.st.clone();
    let retired = Arc::new(Barrier::new(2));
    *w.st.theater.holds.retired_stop.lock().unwrap() = Some(retired.clone());
    let (tx, arrived) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        // Prove this worker reached the occupied gate for A before changing identity.
        let busy = anime_core::gate::admit_media(&st.db().unwrap(), Duration::ZERO).err().expect("admission held");
        assert_eq!(busy.to_string(), anime_core::gate::MEDIA_BUSY);
        tx.send(()).unwrap();
        media_cmds::danmaku_set_offset_of(&st, a.play_id, Some(gen), 9.0).map(|_| ())
    });
    arrived.recv_timeout(Duration::from_secs(5)).unwrap();
    member_cmds::login(&w.st, &db, DEV, TOKEN_B, "x").unwrap();
    retired.wait();
    drop(adm);
    let result = h.join().unwrap();
    let row = anime_core::media::danmaku(&db, &key).unwrap().unwrap();
    assert_eq!(result.unwrap_err(), theater::IdentityChanged.to_string());
    assert_eq!(row.offset_sec, 2.0, "nothing written");
    retired.wait();
    wait("A's play stopped", 10.0, || w.st.plays.all().is_empty());
}

/// Review 3 L2: with 20 operations kept and a new one made in the same
/// second (the time kept is to the second), exactly 20 are left, the new one
/// among them — also when the new one's setting sorts first.
#[test]
fn r3_l2_at_most_twenty_operations_are_kept_whatever_the_order_in_one_second() {
    let w = world();
    let db = w.st.db().unwrap();
    let items: Vec<String> = (0..20).map(|i| format!("i{i:02}")).collect();
    // the new one's setting sorts first ("0" before "i")
    let (keys, new) = theater::keep_pending_plans_for_test(&db, &items, "0new").unwrap();
    assert!(new < keys[0]);
    assert_eq!(theater::pending_plans_raw(&db).len(), 20);
    assert!(db.setting(&new).unwrap().is_some(), "the new one is kept");
    assert!(db.setting(&keys[0]).unwrap().is_none(), "the oldest other went");
}

// ── issue #52: the purchase is holder, time and number ──────────────────────────────────────────

const T1: &str = "2026-12-14T08:56:18";

/// A press for purchase `n` of row `h-1` bought at [`T1`]: confirmed (`ack`) or not.
fn press_of(st: &AppState, n: u32, acked: bool) -> PlayArgs {
    let mut a = args(st, false);
    a.holding = Some(holding_of("h-1", T1, Some(n)));
    a.ack = acked.then(|| ack_of("h-1", T1, n));
    a
}

fn ack_sent(r: &Request) -> Option<Value> {
    r.body.as_ref().unwrap().get("ack").cloned()
}

/// Design v3 2.3 point 2, 4.3: the same row and the same second, purchase 1
/// then purchase 2 (abandoned and bought again in one second) — two
/// operations. Purchase 1's answer is lost and kept; purchase 2's press is
/// another operation, sent with its own number, never purchase 1's id or ack.
/// Purchase 1's own operation is still only purchase 1's.
#[test]
fn n52_the_same_row_in_the_same_second_is_two_purchases_two_operations() {
    let w = member_world();
    let db = w.st.db().unwrap();
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap_err();
    let first = request_ids(&w)[0].clone();
    let kept = theater::pending_settings_raw(&db);
    assert_eq!(kept.len(), 1);
    assert!(kept[0].0.ends_with(&format!("|h-1|{T1}|1")), "{}", kept[0].0);
    // purchase 2 confirmed: another operation, its own number
    play_shown(&w.st, &press_of(&w.st, 2, true)).unwrap();
    let plans = theater_requests(&w, "/plans");
    assert_ne!(request_ids(&w)[1], first, "never purchase 1's id");
    assert_eq!(ack_sent(&plans[1]), Some(json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 2})));
    assert_eq!(theater::pending_request_id(&db).as_deref(), Some(first.as_str()), "purchase 1's lost one is still its own");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    // purchase 2 again, no reminder now: a new operation (its own was answered), no ack at all
    play_shown(&w.st, &press_of(&w.st, 2, false)).unwrap();
    let plans = theater_requests(&w, "/plans");
    assert_ne!(request_ids(&w)[2], first);
    assert_eq!(ack_sent(&plans[2]), None, "purchase 1's kept ack is not purchase 2's");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    // purchase 1's operation, pressed for purchase 1: its id and its own ack (number 1)
    play_shown(&w.st, &press_of(&w.st, 1, false)).unwrap();
    let plans = theater_requests(&w, "/plans");
    assert_eq!(request_ids(&w)[3], first);
    assert_eq!(ack_sent(&plans[3]), Some(json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1})));
    assert!(theater::pending_settings_raw(&db).is_empty());
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Design v3 2.3 point 2: with an `ack`, the holding is the very purchase it
/// confirms (holder, time, number); numbers are in 1..=2³¹−1. Anything else
/// is `BadRequest`: nothing kept, nothing sent, nothing started.
#[test]
fn n52_an_ack_and_a_holding_of_another_purchase_are_refused_before_anything() {
    let w = member_world();
    let db = w.st.db().unwrap();
    let cases: Vec<(&str, Option<AckArgs>, Option<HoldingArgs>)> = vec![
        ("another number", Some(ack_of("h-1", T1, 1)), Some(holding_of("h-1", T1, Some(2)))),
        ("no number in the holding", Some(ack_of("h-1", T1, 1)), Some(holding_of("h-1", T1, None))),
        ("another holder", Some(ack_of("h-1", T1, 1)), Some(holding_of("h-2", T1, Some(1)))),
        ("another time", Some(ack_of("h-1", T1, 1)), Some(holding_of("h-1", "2026-12-14T08:56:19", Some(1)))),
        ("the same time written differently", Some(ack_of("h-1", T1, 1)), Some(holding_of("h-1", "2026-12-14T08:56:18+00:00", Some(1)))),
        ("ack number 0", Some(ack_of("h-1", T1, 0)), Some(holding_of("h-1", T1, Some(0)))),
        ("ack number 2147483648", Some(ack_of("h-1", T1, 2_147_483_648)), Some(holding_of("h-1", T1, Some(2_147_483_648)))),
        ("ack number 0, no holding", Some(ack_of("h-1", T1, 0)), None),
        ("holding number 0", None, Some(holding_of("h-1", T1, Some(0)))),
        ("holding number u32::MAX", None, Some(holding_of("h-1", T1, Some(u32::MAX)))),
    ];
    for (what, ack, holding) in cases {
        let mut a = args(&w.st, false);
        a.ack = ack;
        a.holding = holding;
        let e = play_shown(&w.st, &a).unwrap_err();
        assert_eq!(theater_error_of(&e), Some(TheaterError::BadRequest), "{what}: {e:#}");
        assert!(theater_requests(&w, "/plans").is_empty(), "{what}: nothing sent");
        assert!(theater::pending_settings_raw(&db).is_empty(), "{what}: nothing kept");
        assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty(), "{what}");
    }
    // review of 941c87ef, level 2 #1: an ack with no holding given is refused (the ack is never its own holding)
    let mut a = args(&w.st, false);
    a.ack = Some(ack_of("h-1", T1, 3));
    a.holding = None;
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    let e = play_shown(&w.st, &a).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::BadRequest), "{e:#}");
    assert!(theater_requests(&w, "/plans").is_empty(), "nothing sent");
    assert!(theater::pending_settings_raw(&db).is_empty(), "nothing kept");
    w.site.plans_next.lock().unwrap().clear();
    // a holding with no number and no ack (a settled item of a site before #52): a setting whose number part is empty
    let mut b = args(&w.st, false);
    b.ack = None;
    b.holding = Some(holding_of("h-7", T1, None));
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &b).unwrap_err();
    assert!(theater::pending_settings_raw(&db).iter().any(|(k, _)| k.ends_with(&format!("|h-7|{T1}|"))));
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "only the settled one went out");
}

/// Design v3 2.3 point 2, review v2 second level 2: the operations 0.1.1
/// kept — a setting with no number part (whatever its value), a value
/// whose ack has no number — and kept values that disagree with their own
/// setting go when the app starts and before any operation is read; every
/// other setting, a sound operation and a sound one with an empty number
/// part stay. After a restart they are still gone, and a press of the same
/// purchase is a new operation: 0.1.1's id and two-field ack are never sent.
#[test]
fn n52_operations_kept_by_0_1_1_go_at_the_next_start_and_nothing_else_does() {
    let w = member_world();
    let db = w.st.db().unwrap();
    // a sound operation of this member (its answer lost), to take the real setting from
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap_err();
    let lost = request_ids(&w)[0].clone();
    let (sound_key, sound_value) = theater::pending_settings_raw(&db).remove(0);
    let base = sound_key.strip_suffix(&format!("|h-1|{T1}|1")).unwrap().to_string();
    let v: Value = serde_json::from_str(&sound_value).unwrap();
    let with = |f: &dyn Fn(&mut Value)| {
        let mut x = v.clone();
        f(&mut x);
        x.to_string()
    };
    let old_id = "11111111-2222-4333-8444-555555555555";
    // 0.1.1: the setting has no number part; the ack has two fields
    let old_key = format!("{base}|h-1|{T1}");
    let old_value = with(&|x| {
        x["requestId"] = json!(old_id);
        x.as_object_mut().unwrap().remove("purchaseNo");
        x["ack"] = json!(["h-1", T1]);
    });
    // 0.1.1, no ack: the value reads in the new shape, but its setting has no number part
    let item2 = "abcdefabcdefabcdefabcdefabcdefab";
    let old_key2 = format!("{base}|h-1|{T1}").replace(ITEM, item2);
    let old_value2 = with(&|x| {
        x["itemId"] = json!(item2);
        x.as_object_mut().unwrap().remove("purchaseNo");
        x["ack"] = Value::Null;
    });
    // 0.1.1 with no holding: `…||` (the new one is `…|||`)
    let old_key3 = format!("{base}||").replace(ITEM, "cccccccccccccccccccccccccccccccc");
    let old_value3 = with(&|x| {
        x["itemId"] = json!("cccccccccccccccccccccccccccccccc");
        x["holderId"] = Value::Null;
        x["unlockedAt"] = Value::Null;
        x.as_object_mut().unwrap().remove("purchaseNo");
        x["ack"] = Value::Null;
    });
    // new shape, but the ack is another purchase than the setting's
    let item4 = "dddddddddddddddddddddddddddddddd";
    let bad_key = sound_key.replace(ITEM, item4);
    let bad_value = with(&|x| {
        x["itemId"] = json!(item4);
        x["ack"] = json!(["h-1", T1, 2]);
    });
    // new shape, the setting another number than the value
    let item5 = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let bad_key2 = format!("{base}|h-1|{T1}|2").replace(ITEM, item5);
    let bad_value2 = with(&|x| x["itemId"] = json!(item5));
    // not JSON at all
    let junk_key = format!("{base}|junk");
    // sound, with an empty number part (no number, no ack)
    let item6 = "ffffffffffffffffffffffffffffffff";
    let empty_key = format!("{base}|h-6|{T1}|").replace(ITEM, item6);
    let empty_value = with(&|x| {
        x["itemId"] = json!(item6);
        x["holderId"] = json!("h-6");
        x["purchaseNo"] = Value::Null;
        x["ack"] = Value::Null;
    });
    for (k, val) in [
        (&old_key, &old_value),
        (&old_key2, &old_value2),
        (&old_key3, &old_value3),
        (&bad_key, &bad_value),
        (&bad_key2, &bad_value2),
        (&junk_key, &"not json".to_string()),
        (&empty_key, &empty_value),
    ] {
        db.set_setting(k, val).unwrap();
    }
    // settings that are not the app's kept operations
    db.set_setting("theater_pending_planned_note", "keep").unwrap();
    db.set_setting("n52_unrelated", "keep").unwrap();
    let positions = format!("{}x", anime_core::member::theater_rows::PENDING_PREFIX);
    db.set_setting(&positions, "keep").unwrap();
    assert_eq!(theater::pending_settings_raw(&db).len(), 8);

    // the next start: what main.rs does before anything reads them
    let again = testkit::restart(&w.st, w.http.clone());
    again.theater.set_upstream(w.edge.clone());
    let db2 = again.db().unwrap();
    assert_eq!(theater::drop_unsound_pending_plans(&db2).unwrap(), 6);
    let mut left: Vec<String> = theater::pending_settings_raw(&db2).into_iter().map(|(k, _)| k).collect();
    left.sort();
    let mut want = vec![sound_key.clone(), empty_key.clone()];
    want.sort();
    assert_eq!(left, want);
    for k in ["theater_pending_planned_note", "n52_unrelated", positions.as_str()] {
        assert_eq!(db2.setting(k).unwrap().as_deref(), Some("keep"), "{k}");
    }
    assert_eq!(theater::drop_unsound_pending_plans(&db2).unwrap(), 0, "once gone, nothing more");

    // put 0.1.1's back (as if the cleanup had not run yet): the first read removes it all the same
    db2.set_setting(&old_key, &old_value).unwrap();
    // after the restart, the lost purchase-1 operation: its id and its number, no reminder needed now
    member_cmds::status_of(&again, &db2, true).unwrap();
    let mut p = press_of(&again, 1, false);
    p.gen = again.theater.gen();
    play_shown(&again, &p).unwrap();
    let plans = theater_requests(&w, "/plans");
    let last = plans.last().unwrap();
    assert_eq!(last.body.as_ref().unwrap()["requestId"], json!(lost), "the lost operation's own id");
    assert_eq!(ack_sent(last), Some(json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1})));
    assert!(plans.iter().all(|r| r.body.as_ref().unwrap()["requestId"] != json!(old_id)), "0.1.1's id is never sent");
    assert!(plans.iter().all(|r| ack_sent(r).is_none_or(|a| a.get("purchaseNo").is_some())), "no two-field ack is ever sent");
    assert_eq!(db2.setting(&old_key).unwrap(), None);
    assert!(media_cmds::player_stop_of(&again));
    wait("the play ended", 10.0, || again.plays.all().is_empty());
    // 0.1.1's operation of the same purchase never comes back: a press for it is a new operation
    db2.set_setting(&old_key, &old_value).unwrap();
    play_shown(&again, &{
        let mut p = press_of(&again, 1, true);
        p.gen = again.theater.gen();
        p
    })
    .unwrap();
    let plans = theater_requests(&w, "/plans");
    let last = plans.last().unwrap();
    assert_ne!(last.body.as_ref().unwrap()["requestId"], json!(old_id));
    assert_ne!(last.body.as_ref().unwrap()["requestId"], json!(lost));
    assert_eq!(db2.setting(&old_key).unwrap(), None);
    assert!(media_cmds::player_stop_of(&again));
    wait("the play ended", 10.0, || again.plays.all().is_empty());
}

/// Review v2 second level 2: a kept operation whose own fields do not make
/// its setting, or whose ack is not its holding, is never used — its id and
/// its ack are not sent; the press is a new operation with its own ack.
#[test]
fn n52_a_kept_operation_that_disagrees_with_itself_is_never_sent() {
    let w = member_world();
    let db = w.st.db().unwrap();
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap_err();
    let (key, value) = theater::pending_settings_raw(&db).remove(0);
    let lost = request_ids(&w)[0].clone();
    // the same setting, its ack changed to purchase 2
    let mut v: Value = serde_json::from_str(&value).unwrap();
    v["ack"] = json!(["h-1", T1, 2]);
    db.set_setting(&key, &v.to_string()).unwrap();
    play_shown(&w.st, &press_of(&w.st, 1, false)).unwrap();
    let plans = theater_requests(&w, "/plans");
    assert_ne!(plans[1].body.as_ref().unwrap()["requestId"], json!(lost));
    assert_eq!(ack_sent(&plans[1]), None, "the bad ack is not sent; this press confirmed nothing");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    // its holding changed to another time: the same
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap_err();
    let (key, value) = theater::pending_settings_raw(&db).remove(0);
    let lost = request_ids(&w)[2].clone();
    let mut v: Value = serde_json::from_str(&value).unwrap();
    v["unlockedAt"] = json!("2026-12-14T08:56:19");
    v["ack"] = json!(["h-1", "2026-12-14T08:56:19", 1]);
    db.set_setting(&key, &v.to_string()).unwrap();
    play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap();
    let plans = theater_requests(&w, "/plans");
    assert_ne!(plans[3].body.as_ref().unwrap()["requestId"], json!(lost));
    assert_eq!(ack_sent(&plans[3]), Some(json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1})));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Design v3 3.2, the app's side of the four cells it can run: 0.1.2 and a
/// site before #52 (the parsing is in anime-core's tests: a charge item is
/// blocked there and nothing is sent). Should a three-field ack reach such a
/// site, its strict schema answers 400: the operation is answered (not kept),
/// nothing starts. 0.1.2 and the new site: the confirmRequired it answers
/// names the number, read whole.
#[test]
fn n52_versions_a_site_before_52_refuses_the_three_field_ack_and_nothing_starts() {
    let w = member_world();
    let db = w.st.db().unwrap();
    w.site.plans_next.lock().unwrap().push(json_response(400, json!({"error": "badRequest"})));
    let e = play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::BadRequest));
    assert!(theater::pending_settings_raw(&db).is_empty(), "an answer: not kept");
    assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty());
    assert!(w.edge.asked.lock().unwrap().is_empty());
    // the new site: bought again in the same second — confirm purchase 2; nothing starts, nothing is sent again by itself
    w.site.plans_next.lock().unwrap().push(json_response(409, json!({"error": "confirmRequired", "holderId": "h-1", "unlockedAt": T1, "purchaseNo": 2, "class": "charge"})));
    let e = play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap_err();
    match theater_error_of(&e) {
        Some(TheaterError::ConfirmRequired(c)) => assert_eq!((c.holder_id.as_str(), c.unlocked_at.as_str(), c.purchase_no), ("h-1", T1, 2)),
        other => panic!("{other:?}"),
    }
    assert_eq!(theater_requests(&w, "/plans").len(), 2, "the 409 is not answered by sending purchase 2 by itself");
    assert!(theater::pending_settings_raw(&db).is_empty());
    assert!(w.st.plays.all().is_empty());
}

// ── review of 941c87ef, fix round 1 ─────────────────────────────────────────────────────────────

/// An item as the site sends it: the source [`SOURCE`], `lock` and `confirm` as given.
fn site_item(lock: Value, confirm: Value) -> Value {
    json!({"id": ITEM, "type": "Episode", "name": "第 3 集", "seriesName": "某劇", "season": 1, "episode": 3,
           "runtimeSeconds": 1420.5, "sources": [{"id": SOURCE, "container": "mkv", "label": "1080p", "size": SIZE}],
           "lock": lock, "appWatched": false, "confirm": confirm})
}

/// A lock of class `class` held by row `h-1` at [`T1`], purchase `n` (none: the field absent, a site before #52).
fn lock_of(class: &str, n: Option<u32>) -> Value {
    let mut l = json!({"locked": false, "class": class, "status": "active", "price": 50, "refund": 25, "holderId": "h-1", "unlockedAt": T1});
    if let Some(n) = n {
        l["purchaseNo"] = json!(n);
    }
    l
}

/// The press the page makes of `item` (W `playArgs`): the holding from its
/// lock, the ack from its reminder when the owner confirmed it.
fn press_as_page(st: &AppState, item: &anime_core::member::theater::Item, acked: bool) -> PlayArgs {
    let mut a = args(st, false);
    a.holding = match (&item.lock.holder_id, &item.lock.unlocked_at) {
        (Some(h), Some(t)) => Some(holding_of(h, t, item.lock.purchase_no)),
        _ => None,
    };
    a.ack = item.confirm.as_ref().filter(|_| acked).map(|c| ack_of(&c.holder_id, &c.unlocked_at, c.purchase_no));
    a.read_id = Some(item.read_id);
    a
}

/// The site answers `v` for [`ITEM`]; read it as the page does (`theater_item`), parsed by anime-core.
fn read_item(w: &World, v: Value) -> anime_core::member::theater::Item {
    *w.site.items.lock().unwrap() = vec![v];
    match theater::item_of(&w.st, w.st.theater.gen(), ITEM).unwrap() {
        anime_core::member::theater::Detail::Item { item } => item,
        other => panic!("{other:?}"),
    }
}

fn nothing_asked_kept_or_started(w: &World, what: &str) {
    let db = w.st.db().unwrap();
    assert!(theater_requests(w, "/plans").is_empty(), "{what}: no plans");
    assert!(theater::pending_settings_raw(&db).is_empty(), "{what}: nothing kept");
    assert!(w.st.plays.all().is_empty() && w.st.theater.jobs().is_empty(), "{what}: nothing started");
    assert!(w.edge.asked.lock().unwrap().is_empty(), "{what}: the edge asked nothing");
}

/// Review of 941c87ef, level 1: straight to the play command (theater_play
/// and `play` are one), an item the page could not play — a charge with no
/// number (a site before #52), a bad reminder, a reminder on another class,
/// a class this app does not know — is refused before any operation is
/// kept: no `plans`, nothing kept, nothing started, though the site would
/// take the plan with no ack. So is a press of another purchase, source or
/// reminder than the reading named, or of an item never read. Settled and
/// special items of the site before #52 and a registered charge with its
/// number still play.
#[test]
fn fix1_l1_a_direct_press_plays_only_what_the_page_could() {
    let w = member_world();
    // (what, the item the site sends, blocked as parsed, how the press differs from the page's)
    type Case = (&'static str, Value, bool, Box<dyn Fn(&mut PlayArgs)>);
    let refused: Vec<Case> = vec![
        ("a charge with no number (a site before #52), no reminder", site_item(lock_of("charge", None), Value::Null), true, Box::new(|_| {})),
        (
            "a charge with no number, its old reminder sent back",
            site_item(lock_of("charge", None), json!({"holderId": "h-1", "unlockedAt": T1, "class": "charge"})),
            true,
            Box::new(|a| {
                a.ack = None;
            }),
        ),
        (
            "a bad reminder (number 1.5), no ack",
            site_item(lock_of("charge", Some(1)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1.5, "class": "charge"})),
            true,
            Box::new(|_| {}),
        ),
        (
            "a bad reminder (number 1.5), an ack of number 1",
            site_item(lock_of("charge", Some(1)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1.5, "class": "charge"})),
            true,
            Box::new(|a| {
                a.ack = Some(ack_of("h-1", T1, 1));
            }),
        ),
        (
            "a reminder on a settled lock",
            site_item(lock_of("settled", Some(1)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1, "class": "charge"})),
            true,
            Box::new(|_| {}),
        ),
        (
            "a reminder of class settled",
            site_item(lock_of("charge", Some(1)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1, "class": "settled"})),
            true,
            Box::new(|a| {
                a.ack = Some(ack_of("h-1", T1, 1));
            }),
        ),
        (
            "a reminder of class ' charge'",
            site_item(lock_of("charge", Some(1)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1, "class": " charge"})),
            true,
            Box::new(|a| {
                a.ack = Some(ack_of("h-1", T1, 1));
            }),
        ),
        ("a class this app does not know", site_item(lock_of("brandNew", Some(1)), Value::Null), false, Box::new(|_| {})),
        // review of 9ef1222d, level 2 #1: the reading has a reminder, the press confirmed nothing
        (
            "a reminder read, no ack",
            site_item(lock_of("charge", Some(2)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 2, "class": "charge"})),
            false,
            Box::new(|a| {
                a.ack = None;
            }),
        ),
        // review of 9ef1222d, item 7: what the page's blockState does not play
        (
            "locked",
            site_item(json!({"locked": true, "class": "none", "status": "none", "price": 50, "refund": null, "holderId": null, "unlockedAt": null}), Value::Null),
            false,
            Box::new(|_| {}),
        ),
        ("moved", site_item(lock_of("moved", Some(1)), Value::Null), false, Box::new(|_| {})),
        ("legacyActive", site_item(lock_of("legacyActive", Some(1)), Value::Null), false, Box::new(|_| {})),
        (
            "no source",
            {
                let mut v = site_item(lock_of("settled", Some(1)), Value::Null);
                v["sources"] = json!([]);
                v
            },
            false,
            Box::new(|_| {}),
        ),
        (
            "another purchase than the one read (number 2 for 1)",
            site_item(lock_of("charge", Some(1)), Value::Null),
            false,
            Box::new(|a| {
                a.holding = Some(holding_of("h-1", T1, Some(2)));
            }),
        ),
        (
            "no number where the reading had one",
            site_item(lock_of("charge", Some(1)), Value::Null),
            false,
            Box::new(|a| {
                a.holding = Some(holding_of("h-1", T1, None));
            }),
        ),
        (
            "an ack the reading did not ask for",
            site_item(lock_of("charge", Some(1)), Value::Null),
            false,
            Box::new(|a| {
                a.ack = Some(ack_of("h-1", T1, 1));
            }),
        ),
        (
            "an ack of another number than the reminder",
            site_item(lock_of("charge", Some(2)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 2, "class": "charge"})),
            false,
            Box::new(|a| {
                a.holding = Some(holding_of("h-1", T1, Some(1)));
                a.ack = Some(ack_of("h-1", T1, 1));
            }),
        ),
        (
            "a source the item does not list",
            site_item(lock_of("settled", None), Value::Null),
            false,
            Box::new(|a| {
                a.media_source_id = "abababababababababababababababab".into();
            }),
        ),
    ];
    for (what, v, blocked, change) in refused {
        let item = read_item(&w, v);
        assert_eq!(item.blocked, blocked, "{what}: parsed by anime-core");
        let mut a = press_as_page(&w.st, &item, true);
        change(&mut a);
        let e = theater::play(&w.st, &a).err().unwrap_or_else(|| panic!("{what}: it played"));
        assert_eq!(theater_error_of(&e), Some(TheaterError::PlanChanged), "{what}: {e:#}");
        nothing_asked_kept_or_started(&w, what);
    }
    // read by lookup the same: a charge with no number is refused
    *w.site.items.lock().unwrap() = vec![site_item(lock_of("charge", None), Value::Null)];
    let items = theater::lookup_of(&w.st, w.st.theater.gen(), 1234, Some(1), Some(3)).unwrap();
    assert!(items[0].blocked);
    let e = theater::play(&w.st, &press_as_page(&w.st, &items[0], false)).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::PlanChanged), "{e:#}");
    nothing_asked_kept_or_started(&w, "lookup");

    // what plays: settled and special of a site before #52, a registered charge with its number, a confirmed reminder
    let plays: Vec<(&str, Value, Option<Value>)> = vec![
        ("settled, no number (a site before #52)", site_item(lock_of("settled", None), Value::Null), None),
        (
            "special, nothing held",
            site_item(json!({"locked": false, "class": "special", "status": "none", "price": null, "refund": null, "holderId": null, "unlockedAt": null}), Value::Null),
            None,
        ),
        ("a registered charge, number 1", site_item(lock_of("charge", Some(1)), Value::Null), None),
        (
            "a charge, its reminder confirmed",
            site_item(lock_of("charge", Some(2)), json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 2, "class": "charge"})),
            Some(json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 2})),
        ),
    ];
    for (i, (what, v, ack)) in plays.into_iter().enumerate() {
        let item = read_item(&w, v);
        assert!(!item.blocked, "{what}");
        theater::play(&w.st, &press_as_page(&w.st, &item, true)).unwrap_or_else(|e| panic!("{what}: {e:#}"));
        let plans = theater_requests(&w, "/plans");
        assert_eq!(plans.len(), i + 1, "{what}");
        assert_eq!(ack_sent(&plans[i]), ack, "{what}");
        assert!(media_cmds::player_stop_of(&w.st));
        wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    }
}

/// Review of 941c87ef, level 1: a play already open comes to the front when
/// pressed again, as before — whatever the item reads as now.
#[test]
fn fix1_l1_pressed_again_an_open_play_only_comes_to_the_front() {
    let w = member_world();
    let item = read_item(&w, site_item(lock_of("settled", None), Value::Null));
    let a = press_as_page(&w.st, &item, false);
    theater::play(&w.st, &a).unwrap();
    // read anew it is a charge with no number now: the open play still only comes to the front
    read_item(&w, site_item(lock_of("charge", None), Value::Null));
    let again = theater::play(&w.st, &a).unwrap();
    assert!(again.already, "{again:?}");
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "nothing asked");
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Review of 941c87ef, level 1: when the reading stops being a basis — the
/// identity changed, it expired, the site answered `planChanged` or
/// `confirmRequired` for the item — a press asks the page to read it again
/// (`planChanged`) and nothing is sent; read again, it plays. Review of
/// 9ef1222d: a press with no read id is `BadRequest`; one naming a read
/// never made is `planChanged`.
#[test]
fn fix1_l1_a_reading_stops_being_a_basis() {
    let w = member_world();
    let db = w.st.db().unwrap();
    let v = site_item(lock_of("charge", Some(1)), Value::Null);
    // never read: no read id, then a read id never issued
    *w.site.items.lock().unwrap() = vec![v.clone()];
    let mut item = anime_core::member::theater::parse_item(&v).unwrap();
    let e = theater::play(&w.st, &press_as_page(&w.st, &item, false)).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::BadRequest), "no read id");
    nothing_asked_kept_or_started(&w, "no read id");
    item.read_id = 999;
    let e = theater::play(&w.st, &press_as_page(&w.st, &item, false)).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::PlanChanged));
    nothing_asked_kept_or_started(&w, "never read");
    // the identity changed (logged out and in again): the reading of the generation before is none
    let item = read_item(&w, v.clone());
    change(&w, Change::Logout);
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    let e = theater::play(&w.st, &press_as_page(&w.st, &item, false)).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::PlanChanged));
    nothing_asked_kept_or_started(&w, "another generation");
    // expired
    w.st.theater.set_reading_life(Duration::from_millis(50));
    let item = read_item(&w, v.clone());
    std::thread::sleep(Duration::from_millis(120));
    let e = theater::play(&w.st, &press_as_page(&w.st, &item, false)).unwrap_err();
    assert_eq!(theater_error_of(&e), Some(TheaterError::PlanChanged));
    nothing_asked_kept_or_started(&w, "expired");
    w.st.theater.set_reading_life(Duration::from_secs(3600));
    // the site answers planChanged, then confirmRequired: the same press again sends nothing until it is read again
    for answer in [json!({"error": "planChanged"}), json!({"error": "confirmRequired", "holderId": "h-1", "unlockedAt": T1, "purchaseNo": 2, "class": "charge"})] {
        let before = theater_requests(&w, "/plans").len();
        let item = read_item(&w, v.clone());
        w.site.plans_next.lock().unwrap().push(json_response(409, answer.clone()));
        theater::play(&w.st, &press_as_page(&w.st, &item, false)).unwrap_err();
        assert_eq!(theater_requests(&w, "/plans").len(), before + 1, "{answer}");
        let e = theater::play(&w.st, &press_as_page(&w.st, &item, false)).unwrap_err();
        assert_eq!(theater_error_of(&e), Some(TheaterError::PlanChanged), "{answer}");
        assert_eq!(theater_requests(&w, "/plans").len(), before + 1, "{answer}: nothing sent again");
        assert!(theater::pending_settings_raw(&db).is_empty());
    }
    // read again: it plays
    let item = read_item(&w, v);
    theater::play(&w.st, &press_as_page(&w.st, &item, false)).unwrap();
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Review of 941c87ef, level 2 #1: an ack needs its own whole holding —
/// omitted, null, an empty holder or time, no number, or another holder,
/// time or number: `BadRequest`, no request, nothing kept. The refusal comes
/// before the kept operations are cleaned: an unsound one left there is still
/// there (variant D3: the first check alone taken away makes this fail). An
/// item that needs no ack plays with its holding alone.
#[test]
fn fix1_l2_an_ack_needs_a_whole_holding_of_its_own() {
    let w = member_world();
    let db = w.st.db().unwrap();
    // an unsound kept operation (0.1.1's: no number part), to be cleaned at the next read
    let junk = format!("{}0123456789abcdef|t|{ITEM}|{SOURCE}|h-1|{T1}", theater::PENDING_PLAN_PREFIX);
    db.set_setting(&junk, "{}").unwrap();
    let ack1 = ack_of("h-1", T1, 1);
    // as the page's JSON: the holding left out, and null
    let json_args = |holding: Option<Value>| {
        let mut v = json!({"gen": w.st.theater.gen(), "itemId": ITEM, "mediaSourceId": SOURCE, "ack": {"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1}, "title": "某劇 第 3 集", "workId": null, "episode": null});
        if let Some(h) = holding {
            v["holding"] = h;
        }
        serde_json::from_value::<PlayArgs>(v).unwrap()
    };
    let mut cases: Vec<(&str, PlayArgs)> = vec![("holding left out", json_args(None)), ("holding null", json_args(Some(Value::Null)))];
    for (what, ack, holding) in [
        ("an empty holder", ack_of("", T1, 1), holding_of("", T1, Some(1))),
        ("an empty time", ack_of("h-1", "", 1), holding_of("h-1", "", Some(1))),
        ("no number in the holding", ack1.clone(), holding_of("h-1", T1, None)),
        ("another holder", ack1.clone(), holding_of("h-2", T1, Some(1))),
        ("another time", ack1.clone(), holding_of("h-1", "2026-12-14T08:56:19", Some(1))),
        ("another number", ack1.clone(), holding_of("h-1", T1, Some(2))),
    ] {
        let mut a = args(&w.st, false);
        a.ack = Some(ack);
        a.holding = Some(holding);
        cases.push((what, a));
    }
    for (what, a) in cases {
        assert!(a.ack.is_some(), "{what}");
        let e = play_shown(&w.st, &a).unwrap_err();
        assert_eq!(theater_error_of(&e), Some(TheaterError::BadRequest), "{what}: {e:#}");
        assert!(theater_requests(&w, "/plans").is_empty(), "{what}: nothing sent");
        let kept = theater::pending_settings_raw(&db);
        assert_eq!(kept, vec![(junk.clone(), "{}".to_string())], "{what}: nothing new kept, the unsound one not cleaned yet");
        assert!(w.st.plays.all().is_empty(), "{what}");
    }
    // no ack needed (registered, or settled with no number): it plays with its holding
    for (what, holding) in [("registered, number 1", holding_of("h-1", T1, Some(1))), ("settled, no number", holding_of("h-1", T1, None))] {
        let mut a = args(&w.st, false);
        a.ack = None;
        a.holding = Some(holding);
        play_shown(&w.st, &a).unwrap_or_else(|e| panic!("{what}: {e:#}"));
        assert_eq!(ack_sent(theater_requests(&w, "/plans").last().unwrap()), None, "{what}");
        assert!(media_cmds::player_stop_of(&w.st));
        wait("the play ended", 10.0, || w.st.plays.all().is_empty());
    }
    assert_eq!(db.setting(&junk).unwrap(), None, "cleaned by the press that went on");
}

/// Review of 941c87ef, level 3 #2: one operation pressed three times, its
/// answer lost each time — with no reminder, then confirmed (the ack is kept
/// with it before it is sent, the same id), then after a restart with no
/// reminder again: the same id, and the ack confirmed the second time.
#[test]
fn fix1_l3_an_ack_added_to_a_kept_operation_is_kept_with_it() {
    let w = member_world();
    let db = w.st.db().unwrap();
    let want = json!({"holderId": "h-1", "unlockedAt": T1, "purchaseNo": 1});
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &press_of(&w.st, 1, false)).unwrap_err();
    let id = request_ids(&w)[0].clone();
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&w.st, &press_of(&w.st, 1, true)).unwrap_err();
    let plans = theater_requests(&w, "/plans");
    assert_eq!(request_ids(&w)[1], id);
    assert_eq!(ack_sent(&plans[1]), Some(want.clone()));
    let kept: Value = serde_json::from_str(&theater::pending_settings_raw(&db)[0].1).unwrap();
    assert_eq!(kept["ack"], json!(["h-1", T1, 1]), "kept with it");
    assert_eq!(kept["requestId"], json!(id));
    // the next start
    let again = testkit::restart(&w.st, w.http.clone());
    again.theater.set_upstream(w.edge.clone());
    let db2 = again.db().unwrap();
    theater::drop_unsound_pending_plans(&db2).unwrap();
    member_cmds::status_of(&again, &db2, true).unwrap();
    w.site.plans_next.lock().unwrap().push(json_response(504, Value::Null));
    play_shown(&again, &press_of(&again, 1, false)).unwrap_err();
    let plans = theater_requests(&w, "/plans");
    assert_eq!(request_ids(&w)[2], id, "the same id");
    assert_eq!(ack_sent(&plans[2]), Some(want), "the ack confirmed the second time");
}

// ── review of 9ef1222d, fix round 2 ─────────────────────────────────────────────────────────────

/// The settled item of a site before #52 with the same source, holder and
/// time as [`lock_of`]'s charge with no number: the same press arguments.
fn old_site(class: &str) -> Value {
    site_item(lock_of(class, None), Value::Null)
}

/// The site answers `v` for [`ITEM`] (in `lookup` too); read it by `lookup`.
fn look_up(w: &World, v: Value) -> anime_core::member::theater::Item {
    *w.site.items.lock().unwrap() = vec![v];
    theater::lookup_of(&w.st, w.st.theater.gen(), 1234, Some(1), Some(3)).unwrap().remove(0)
}

fn refused_as_changed(w: &World, item: &anime_core::member::theater::Item, what: &str) {
    let a = press_as_page(&w.st, item, true);
    let e = theater::play(&w.st, &a).err().unwrap_or_else(|| panic!("{what}: it played"));
    assert_eq!(theater_error_of(&e), Some(TheaterError::PlanChanged), "{what}: {e:#}");
}

fn plays_then_stops(w: &World, item: &anime_core::member::theater::Item, what: &str) {
    theater::play(&w.st, &press_as_page(&w.st, item, true)).unwrap_or_else(|e| panic!("{what}: {e:#}"));
    assert!(media_cmds::player_stop_of(&w.st));
    wait("the play ended", 10.0, || w.st.plays.all().is_empty());
}

/// Review of 9ef1222d, level 1: two reads of one item answer copies whose
/// press arguments are the same but for the read — a charge with no number
/// (blocked) and a settled with no number (plays). Each press is its own
/// read's: only the newest read of the item goes on; an older one, whatever
/// it said, asks the page to read again; nothing is kept, sent or started.
/// Both orders, by `item` then `lookup` and the other way, and the same item
/// read twice by `item`. Every case goes through the real `item_of` and
/// `lookup_of`.
#[test]
fn fix2_l1_each_press_is_its_own_reads_and_only_the_newest_goes_on() {
    let w = member_world();
    // charge first (item), settled after (lookup)
    let charge = read_item(&w, old_site("charge"));
    assert!(charge.blocked);
    let settled = look_up(&w, old_site("settled"));
    assert!(!settled.blocked);
    let (a, b) = (press_as_page(&w.st, &charge, true), press_as_page(&w.st, &settled, true));
    assert!(a.holding == b.holding && a.media_source_id == b.media_source_id && a.ack.is_none() && b.ack.is_none(), "the same but for the read");
    refused_as_changed(&w, &charge, "the charge's press after the settled read");
    assert_ne!(a.read_id, b.read_id);
    nothing_asked_kept_or_started(&w, "the charge's press");
    plays_then_stops(&w, &settled, "the newest settled");
    assert_eq!(theater_requests(&w, "/plans").len(), 1);
    // settled first (item), charge after (lookup)
    let settled = read_item(&w, old_site("settled"));
    let charge = look_up(&w, old_site("charge"));
    refused_as_changed(&w, &settled, "the settled press after the charge read");
    refused_as_changed(&w, &charge, "the newest, blocked");
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "nothing more sent");
    assert!(w.st.plays.all().is_empty() && theater::pending_settings_raw(&w.st.db().unwrap()).is_empty());
    // the same item read twice by item
    let first = read_item(&w, old_site("settled"));
    let second = read_item(&w, old_site("settled"));
    refused_as_changed(&w, &first, "the first of two item reads");
    assert_eq!(theater_requests(&w, "/plans").len(), 1);
    plays_then_stops(&w, &second, "the second of two item reads");
    assert_eq!(theater_requests(&w, "/plans").len(), 2);
}

/// Starts a read of [`ITEM`] (by `item`, or `lookup`) whose answer is taken
/// now and held until the barrier's second wait: an earlier read answered late.
fn held_read(w: &World, by_lookup: bool) -> (Arc<Barrier>, std::thread::JoinHandle<Result<anime_core::member::theater::Item, String>>) {
    let b = Arc::new(Barrier::new(2));
    *w.site.read_hold.lock().unwrap() = Some(b.clone());
    let st = w.st.clone();
    let gen = w.st.theater.gen();
    let t = std::thread::spawn(move || {
        if by_lookup {
            theater::lookup_of(&st, gen, 1234, Some(1), Some(3)).map(|mut v| v.remove(0))
        } else {
            theater::item_of(&st, gen, ITEM).map(|d| match d {
                anime_core::member::theater::Detail::Item { item } => item,
                other => panic!("{other:?}"),
            })
        }
    });
    b.wait(); // answered, held
    (b, t)
}

/// Review of 9ef1222d, level 1: a read sent earlier but answered later never
/// takes the place of a newer one — by `item` and by `lookup` — nor comes
/// back as a basis after the site answered 409 for the item; an answer of the
/// generation before is never one. Its press, and the newer one when that
/// cannot play, are refused with nothing kept, sent or started; a read sent
/// after them plays.
#[test]
fn fix2_l1_an_earlier_read_answered_late_is_never_the_basis() {
    let w = member_world();
    let db = w.st.db().unwrap();
    for by_lookup in [false, true] {
        // the earlier read says settled; the newer says charge with no number (blocked); the earlier's answer comes last
        *w.site.items.lock().unwrap() = vec![old_site("settled")];
        let (b, t) = held_read(&w, by_lookup);
        let newer = read_item(&w, old_site("charge"));
        assert!(newer.blocked);
        b.wait();
        let late = t.join().unwrap().unwrap();
        assert!(!late.blocked);
        refused_as_changed(&w, &late, "the late settled");
        assert!(late.read_id < newer.read_id);
        refused_as_changed(&w, &newer, "the newer, blocked");
        nothing_asked_kept_or_started(&w, "late answer");
    }
    // around a 409: an earlier read held, a newer read pressed and answered planChanged, then the earlier's answer
    *w.site.items.lock().unwrap() = vec![old_site("settled")];
    let (b, t) = held_read(&w, false);
    let newer = read_item(&w, old_site("settled"));
    w.site.plans_next.lock().unwrap().push(json_response(409, json!({"error": "planChanged"})));
    refused_as_changed(&w, &newer, "answered planChanged");
    assert_eq!(theater_requests(&w, "/plans").len(), 1);
    b.wait();
    let late = t.join().unwrap().unwrap();
    refused_as_changed(&w, &late, "sent before the 409, answered after it");
    refused_as_changed(&w, &newer, "the read the 409 was about");
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "nothing more sent");
    assert!(theater::pending_settings_raw(&db).is_empty() && w.st.plays.all().is_empty());
    // a read sent after the 409 plays
    let after = read_item(&w, old_site("settled"));
    plays_then_stops(&w, &after, "read after the 409");
    // the generation before: its read answered after the new identity's own read
    *w.site.items.lock().unwrap() = vec![old_site("settled")];
    let (b, t) = held_read(&w, false);
    change(&w, Change::Logout);
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    let now = read_item(&w, old_site("charge"));
    b.wait();
    assert!(t.join().unwrap().is_err(), "dropped: the identity changed");
    refused_as_changed(&w, &now, "blocked, the generation before kept nothing over it");
    assert_eq!(theater_requests(&w, "/plans").len(), 2);
    plays_then_stops(&w, &read_item(&w, old_site("settled")), "a new read of this generation");
}

/// A series detail of `n` episodes (ids from `first`), each [`lock_of`]'s settled, in seasons of 500.
fn series_of(id: &str, first: u128, n: u128) -> Value {
    let eps: Vec<Value> = (first..first + n)
        .map(|i| {
            let mut v = site_item(lock_of("settled", None), Value::Null);
            v["id"] = json!(format!("{i:032x}"));
            v
        })
        .collect();
    let seasons: Vec<Value> = eps.chunks(500).enumerate().map(|(k, c)| json!({"id": format!("{:032x}", 0xabc0_0000u128 + k as u128), "number": k + 1, "episodes": c})).collect();
    json!({"series": {"id": id, "name": "某劇"}, "seasons": seasons})
}

/// Review of 9ef1222d, level 3 #1: at most 60,000 items are kept, exactly —
/// two reads kept in the same instant are cut in the order they were kept;
/// an id twice in one answer is one item; an item that went is refused until
/// it is read again, then plays.
#[test]
fn fix2_l3_at_most_sixty_thousand_items_are_kept_exactly() {
    let w = member_world();
    let gen = w.st.theater.gen();
    let one = read_item(&w, old_site("settled"));
    let (s1, s2) = ("11111111111111111111111111111111", "22222222222222222222222222222222");
    // two series, 30,001 episodes each, the second with one id twice
    let mut b = series_of(s2, 0x2000_0000, 30_001);
    let dup = b["seasons"][0]["episodes"][0].clone();
    b["seasons"][1]["episodes"].as_array_mut().unwrap().push(dup);
    *w.site.series.lock().unwrap() = vec![series_of(s1, 0x1000_0000, 30_001), b];
    theater::item_of(&w.st, gen, s1).unwrap();
    theater::item_of(&w.st, gen, s2).unwrap();
    assert_eq!(w.st.theater.readings_kept(), 60_000);
    refused_as_changed(&w, &one, "went past the cap");
    nothing_asked_kept_or_started(&w, "past the cap");
    plays_then_stops(&w, &read_item(&w, old_site("settled")), "read again");
    assert_eq!(w.st.theater.readings_kept(), 60_000);
}

/// Review of 9ef1222d, order table (a gap found walking it this round): the
/// newest read of an item, or the floor a 409 left, that the cap or the life
/// took away does not let a read sent before it back as the basis when its
/// answer comes later. Refused with nothing kept, sent or started; a read
/// sent after plays.
#[test]
fn fix2_order_what_was_trimmed_away_lets_no_earlier_read_back() {
    let w = member_world();
    w.st.theater.set_readings_at_most(2);
    let gen = w.st.theater.gen();
    let other = "33333333333333333333333333333333";
    *w.site.series.lock().unwrap() = vec![series_of(other, 0x3000_0000, 2)];
    // the newer read pushed out by the cap
    *w.site.items.lock().unwrap() = vec![old_site("settled")];
    let (b, t) = held_read(&w, false);
    let newer = read_item(&w, old_site("charge"));
    assert!(newer.blocked);
    theater::item_of(&w.st, gen, other).unwrap();
    b.wait();
    let late = t.join().unwrap().unwrap();
    refused_as_changed(&w, &late, "the newer read went by the cap");
    nothing_asked_kept_or_started(&w, "the newer read went by the cap");
    // the floor of a 409 pushed out by the cap
    *w.site.items.lock().unwrap() = vec![old_site("settled")];
    let (b, t) = held_read(&w, false);
    let pressed = read_item(&w, old_site("settled"));
    w.site.plans_next.lock().unwrap().push(json_response(409, json!({"error": "planChanged"})));
    refused_as_changed(&w, &pressed, "answered planChanged");
    theater::item_of(&w.st, gen, other).unwrap();
    b.wait();
    let late = t.join().unwrap().unwrap();
    refused_as_changed(&w, &late, "sent before the 409, answered after its floor went");
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "nothing more sent");
    // the newer read gone by its life
    w.st.theater.set_reading_life(Duration::from_millis(300));
    *w.site.items.lock().unwrap() = vec![old_site("settled")];
    let (b, t) = held_read(&w, false);
    let newer = read_item(&w, old_site("charge"));
    assert!(newer.blocked);
    std::thread::sleep(Duration::from_millis(400));
    theater::item_of(&w.st, gen, other).unwrap();
    b.wait();
    let late = t.join().unwrap().unwrap();
    refused_as_changed(&w, &late, "the newer read went by its life");
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "nothing more sent");
    assert!(theater::pending_settings_raw(&w.st.db().unwrap()).is_empty() && w.st.plays.all().is_empty());
    w.st.theater.set_reading_life(Duration::from_secs(3600));
    plays_then_stops(&w, &read_item(&w, old_site("settled")), "a read sent after");
}

/// Review of 9ef1222d, order table: a read sent while a press is out, whose
/// answer comes after that press's 409, is no basis (the site's answer may be
/// from before or after the change: read again); and a read of the identity
/// before that comes back before any read of the new one is no basis at the
/// new generation. Nothing kept, sent or started; a read sent after plays.
#[test]
fn fix2_order_a_read_out_during_a_409_or_an_identity_change_is_no_basis() {
    let w = member_world();
    let db = w.st.db().unwrap();
    // read B; read C sent (held); B pressed, answered 409; C's answer comes
    let b_item = read_item(&w, old_site("settled"));
    *w.site.items.lock().unwrap() = vec![old_site("settled")];
    let (b, t) = held_read(&w, false);
    w.site.plans_next.lock().unwrap().push(json_response(409, json!({"error": "planChanged"})));
    refused_as_changed(&w, &b_item, "answered planChanged");
    b.wait();
    let c_item = t.join().unwrap().unwrap();
    refused_as_changed(&w, &c_item, "sent while the press was out, answered after its 409");
    assert!(c_item.read_id > b_item.read_id);
    assert_eq!(theater_requests(&w, "/plans").len(), 1, "nothing more sent");
    assert!(theater::pending_settings_raw(&db).is_empty() && w.st.plays.all().is_empty());
    let after = read_item(&w, old_site("settled"));
    plays_then_stops(&w, &after, "read after the 409");
    // a read of the identity before, answered after the change and before any read of the new one
    *w.site.items.lock().unwrap() = vec![old_site("settled")];
    let (b, t) = held_read(&w, false);
    change(&w, Change::Logout);
    member_cmds::login(&w.st, &db, DEV, TOKEN, "x").unwrap();
    b.wait();
    assert!(t.join().unwrap().is_err(), "dropped: the identity changed");
    // its id: the read sent next after `after`
    let stale = anime_core::member::theater::Item { read_id: after.read_id + 1, ..after.clone() };
    refused_as_changed(&w, &stale, "the identity before's read, pressed at the new generation");
    assert_eq!(theater_requests(&w, "/plans").len(), 2, "nothing more sent");
    plays_then_stops(&w, &read_item(&w, old_site("settled")), "a read of the new identity");
}

/// Review of 9ef1222d, decision table: one answer that names an item twice
/// with copies that differ (here a charge with no number, then a settled) is
/// no basis for either copy — not "the last one wins". Refused, nothing
/// kept, sent or started; read again whole, it plays.
#[test]
fn fix2_l1_two_differing_copies_of_an_item_in_one_answer_play_neither() {
    let w = member_world();
    let gen = w.st.theater.gen();
    let sid = "44444444444444444444444444444444";
    // the stand-in's plan names ITEM: the episode is ITEM
    let mut d = series_of(sid, 0x4000_0000, 1);
    d["seasons"][0]["episodes"][0]["id"] = json!(ITEM);
    let mut charge = d["seasons"][0]["episodes"][0].clone();
    charge["lock"] = lock_of("charge", None);
    let settled = std::mem::replace(&mut d["seasons"][0]["episodes"][0], charge);
    d["seasons"].as_array_mut().unwrap().push(json!({"id": "55555555555555555555555555555555", "number": 2, "episodes": [settled]}));
    *w.site.series.lock().unwrap() = vec![d];
    let anime_core::member::theater::Detail::Series { seasons, .. } = theater::item_of(&w.st, gen, sid).unwrap() else { panic!("a series") };
    let (first, second) = (&seasons[0].episodes[0], &seasons[1].episodes[0]);
    assert_eq!(first.id, second.id);
    assert!(first.blocked && !second.blocked);
    refused_as_changed(&w, second, "the settled copy");
    refused_as_changed(&w, first, "the charge copy");
    nothing_asked_kept_or_started(&w, "two copies");
    // read again with one copy: it plays
    let mut one = series_of(sid, 0x4000_0000, 1);
    one["seasons"][0]["episodes"][0]["lock"] = lock_of("settled", None);
    one["seasons"][0]["episodes"][0]["id"] = json!(ITEM);
    *w.site.series.lock().unwrap() = vec![one];
    let anime_core::member::theater::Detail::Series { seasons, .. } = theater::item_of(&w.st, gen, sid).unwrap() else { panic!("a series") };
    plays_then_stops(&w, &seasons[0].episodes[0], "read again, one copy");
}
