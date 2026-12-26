//! A model checker for the show-rating origin (review round 6,
//! docs/fix-round3.md §12).
//!
//! It runs the real code — `sync::prepare_plan`, `gate::confirm_live`,
//! `gate::release_hold`, `gate::recover`, `store::resolve_holds`,
//! `sync::plan_for`, the real migrations — on an in-memory SQLite database
//! and a fake Trakt, and checks the invariants of §12.1 after every step:
//!
//! * every answer a show-rating or season-rating POST can get (clear 2xx,
//!   2xx that cannot be read or does not count the write, 4xx, 2xx with
//!   `not_found`, 5xx, no answer), each with Trakt having or not having
//!   stored the write;
//! * the power cut at any commit and at any POST (before it leaves, or
//!   after Trakt stored it and before the reply), then the app starts again
//!   (`gate::recover` on what was committed);
//! * databases left by versions 2, 3, 4 and 5, upgraded;
//! * read-backs taken earlier and handed in later, two previews each
//!   settling one season (a preview can stop between two holds);
//! * removing and re-adding a work; a stale window pressing
//!   "重新開放寫入" on a hold that is gone; the owner releasing a hold
//!   (honestly, `Sim::honest`); the owner changing the show rating, rating
//!   another season, or removing the app's season ratings on the website.
//!
//! The ghost (`Truth`) is what really happened on Trakt, which the app
//! cannot see: whether each request took effect, and the show rating Trakt
//! had before the app's first write that took effect (ADR §3).
//!
//! `exhaustive_*` visits every state reachable within a number of steps
//! (states are compared by a normalized fingerprint); `random_walks` runs
//! long seeded random sequences. Both also check, from the states they
//! reach, that a quiet completion (honest releases, clean syncs) settles
//! every hold and puts back the origin when every season rating is gone.
//! Sizes come from `ORIGIN_MODEL_DEPTH`, `ORIGIN_MODEL_LEGACY_DEPTH`,
//! `ORIGIN_MODEL_WALKS`, `ORIGIN_MODEL_WALK_LEN`, `ORIGIN_MODEL_SEED`.
//!
//! Assumptions (outside what any rule can guarantee, §12.1): the owner
//! releases a show-rating hold only when its request did not take effect
//! (A1), and other holds only when Trakt does not show the item; the owner
//! does not change the show rating on the website while an app request for
//! it is unresolved (A2). The owner's own show-rating values (5, 7, none)
//! differ from the means the app writes (8, 9, 10), so a failure shows
//! which value is whose.

mod common;

use anime_core::db::Db;
use anime_core::gate;
use anime_core::http::{json_response, Http, Method, Request, Response};
use anime_core::model::{EpisodeEvent, Kind, Mapping, TraktState};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::store::{self, BeforeRead, NewWork};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::write::Target;
use anime_core::trakt::{Trakt, TOKEN_KEY};
use common::{manual_row, token, weekly, Fake, State as FakeState, OWNER};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use rusqlite::{Connection, DatabaseName};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const SHOW: u64 = 900;
/// season of each work slot (S3 is rated only by the owner, on the website)
const SEASON: [u32; 2] = [1, 2];
const BGM: [i64; 2] = [901, 902];
/// commits a preview's apply can make (beyond: no cut, the same as applying)
const PREVIEW_POINTS: i64 = 4;

// ------------------------------------------------------------------ the power

/// Every commit and every POST is a point where the process can die. Armed
/// at `at`, the `at`-th point kills it: that commit and every later one is
/// rolled back, no later request leaves.
#[derive(Default)]
struct Power {
    at: AtomicI64,
    count: AtomicI64,
    dead: AtomicBool,
}

impl Power {
    fn arm(&self, at: i64) {
        self.count.store(0, SeqCst);
        self.at.store(at, SeqCst);
        self.dead.store(false, SeqCst);
    }
    fn disarm(&self) {
        self.arm(-1);
    }
    fn dead(&self) -> bool {
        self.dead.load(SeqCst)
    }
    fn points(&self) -> i64 {
        self.count.load(SeqCst)
    }
    /// true: the process is dead now
    fn point(&self) -> bool {
        if self.dead() {
            return true;
        }
        let n = self.count.fetch_add(1, SeqCst) + 1;
        if n == self.at.load(SeqCst) {
            self.dead.store(true, SeqCst);
            return true;
        }
        false
    }
}

// ------------------------------------------------------------------ Trakt answers

/// What happens to a POST. `*Applied`: Trakt stored it anyway.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Fate {
    /// 201, counted
    Ok,
    /// 422
    Reject,
    /// 201, the show listed under `not_found`
    NotFound,
    /// 503
    Gateway,
    GatewayApplied,
    /// no answer
    Timeout,
    TimeoutApplied,
    /// 201, cut off
    Cut,
    CutApplied,
    /// 201, counts 0 and lists nothing under `not_found`
    CountZero,
    /// 201, the count is not a number
    CountText,
}

impl Fate {
    fn applied(self) -> bool {
        matches!(self, Fate::Ok | Fate::GatewayApplied | Fate::TimeoutApplied | Fate::CutApplied)
    }
}

const SHOW_FATES: [Fate; 11] = [
    Fate::Ok,
    Fate::Reject,
    Fate::NotFound,
    Fate::Gateway,
    Fate::GatewayApplied,
    Fate::Timeout,
    Fate::TimeoutApplied,
    Fate::Cut,
    Fate::CutApplied,
    Fate::CountZero,
    Fate::CountText,
];
const SEASON_FATES: [Fate; 3] = [Fate::Ok, Fate::TimeoutApplied, Fate::Gateway];

/// What really happened to the show rating (the app cannot see this).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Truth {
    /// no write of the app is in effect
    Clean,
    /// a write of the app is in effect; this is what Trakt had before the
    /// first one (the origin, ADR §3)
    Dirty(Option<u8>),
    /// an older version wrote it and its database does not say what
    /// happened: the app must never restore it
    Unknowable,
}

#[derive(Clone, Debug)]
enum PostKind {
    Season,
    /// `restore`: sent when Trakt has no season rating left
    Show {
        restore: bool,
        value: Option<u8>,
        truth: Truth,
    },
    Other,
}

#[derive(Clone, Debug)]
struct Post {
    path: String,
    body: Value,
    applied: bool,
    kind: PostKind,
}

#[derive(Clone)]
struct NetState {
    show_fate: Option<Fate>,
    season_fate: Option<Fate>,
    posts: Vec<Post>,
    truth: Truth,
    /// R5's trigger, seen from outside: a read-back of the app confirmed a
    /// season-rating change it sent (ended its hold), and Trakt has not
    /// shown what R5 wants since
    owed: bool,
}

struct ModelNet {
    fake: Arc<Fake>,
    power: Arc<Power>,
    st: Mutex<NetState>,
}

fn seasons_on_trakt(st: &FakeState) -> BTreeSet<(u32, u8)> {
    st.season_ratings.iter().filter(|((s, n), _)| *s == SHOW && *n != 0).map(|((_, n), v)| (*n, *v)).collect()
}

impl Http for ModelNet {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        if self.power.dead() {
            anyhow::bail!("the app is not running");
        }
        if r.method == Method::Get {
            return Ok(self.fake.answer(r));
        }
        let body = r.body.clone().unwrap_or(Value::Null);
        let s0 = &body["shows"][0];
        let season_level = s0.get("seasons").is_some();
        let is_rating = r.url.contains("/sync/ratings") && s0.is_object();
        let fate = {
            let mut st = self.st.lock().unwrap();
            match (is_rating, season_level) {
                (true, true) => st.season_fate.take(),
                (true, false) => st.show_fate.take(),
                _ => None,
            }
            .unwrap_or(Fate::Ok)
        };
        if self.power.point() {
            anyhow::bail!("power cut before the request left");
        }
        let (pre_show, empty) = {
            let st = self.fake.st.lock().unwrap();
            (st.show_ratings.get(&SHOW).copied(), seasons_on_trakt(&st).is_empty())
        };
        let resp = fate.applied().then(|| self.fake.answer(r));
        {
            let mut st = self.st.lock().unwrap();
            let kind = match (is_rating, season_level) {
                (true, false) => {
                    let value = if r.url.ends_with("/remove") { None } else { s0["rating"].as_u64().map(|v| v as u8) };
                    let truth = st.truth;
                    if fate.applied() {
                        if empty {
                            if st.truth != Truth::Unknowable {
                                st.truth = Truth::Clean;
                            }
                        } else if st.truth == Truth::Clean {
                            st.truth = Truth::Dirty(pre_show);
                        }
                    }
                    PostKind::Show { restore: empty, value, truth }
                }
                (true, true) => PostKind::Season,
                _ => PostKind::Other,
            };
            st.posts.push(Post { path: r.url.trim_start_matches("https://api.trakt.tv").into(), body: body.clone(), applied: fate.applied(), kind });
        }
        if self.power.point() {
            anyhow::bail!("power cut before the reply came");
        }
        let key = if r.url.ends_with("/remove") { "deleted" } else { "added" };
        let nf = json!({"movies": [], "shows": [], "seasons": [], "episodes": []});
        let raw = |b: String| Ok(Response { status: 201, headers: vec![], body: b });
        match fate {
            Fate::Ok => Ok(resp.unwrap()),
            Fate::Reject => Ok(json_response(422, json!({"error": "refused"}))),
            Fate::NotFound => Ok(json_response(
                201,
                json!({key: {"movies": 0, "shows": 0, "seasons": 0, "episodes": 0},
                       "not_found": {"movies": [], "shows": [{"ids": {"trakt": SHOW}}], "seasons": [], "episodes": []}}),
            )),
            Fate::Gateway | Fate::GatewayApplied => Ok(json_response(503, json!({"error": "gateway"}))),
            Fate::Timeout | Fate::TimeoutApplied => anyhow::bail!("timed out"),
            Fate::Cut | Fate::CutApplied => raw(r#"{"added":{"shows":1},"not_found":{"shows":["#.into()),
            Fate::CountZero => raw(json!({key: {"movies": 0, "shows": 0, "seasons": 0, "episodes": 0}, "not_found": nf}).to_string()),
            Fate::CountText => raw(json!({key: {"shows": "?"}, "not_found": {"shows": []}}).to_string()),
        }
    }
}

// ------------------------------------------------------------------ databases

fn snapshot(c: &Connection) -> Vec<u8> {
    assert!(c.is_autocommit());
    c.serialize(DatabaseName::Main).unwrap().to_vec()
}

fn load(c: &mut Connection, bytes: &[u8]) {
    // SAFETY: the buffer is allocated by sqlite3_malloc64, as deserialize requires
    unsafe {
        let p = NonNull::new(rusqlite::ffi::sqlite3_malloc64(bytes.len() as u64).cast::<u8>()).expect("allocate SQLite snapshot");
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.as_ptr(), bytes.len());
        let data = rusqlite::serialize::OwnedData::from_raw_nonnull(p, bytes.len());
        c.deserialize(DatabaseName::Main, data, false).unwrap();
    }
}

fn connection_from(bytes: &[u8]) -> Connection {
    let mut c = Connection::open_in_memory().unwrap();
    load(&mut c, bytes);
    c
}

/// The app (re)starts on `bytes` (what was committed): a new connection,
/// nothing of the old process survives. One connection is all the model
/// has, so the session guard (TEMP triggers that refuse writes from *other*
/// connections while a session runs) is not set up here: `confirm_live`
/// still switches it off and on as it always does.
fn attach(db: &mut Db, bytes: &[u8], power: &Arc<Power>) {
    let c = connection_from(bytes);
    c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;").unwrap();
    let p = power.clone();
    c.commit_hook(Some(move || p.point()));
    db.conn = c;
}

thread_local! {
    /// in-memory databases to reuse (opening one runs every migration)
    static SHELLS: std::cell::RefCell<Vec<Db>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn shell() -> Db {
    SHELLS.with(|s| s.borrow_mut().pop()).unwrap_or_else(|| Db::open_in_memory().unwrap())
}

// ------------------------------------------------------------------ the world

#[derive(Clone, Debug)]
struct Req {
    applied: bool,
}

/// Everything of a state but the previews in flight (a preview's
/// `BeforeRead` cannot be copied): what the model restores instead of
/// replaying the path to it.
#[derive(Clone)]
struct Snap {
    db: Vec<u8>,
    fake: FakeState,
    net: NetState,
    works: [Option<i64>; 2],
    /// latest in-app rating event: None = never rated, Some(None) = unrated
    local: [Option<Option<u8>>; 2],
    requests: HashMap<String, Req>,
    seen: Vec<i64>,
    legacy: bool,
    trace: Vec<String>,
}

/// A start state.
struct Root {
    snap: Snap,
}

struct Preview {
    work: i64,
    m: Mapping,
    version: i64,
    // Keep the remaining holds separate so the fingerprint can normalize
    // their identities without losing BeforeRead's private debt marks.
    remaining: Vec<store::Hold>,
    before: BeforeRead,
    t: TraktState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Action {
    Rate(usize, Option<u8>),
    /// prepare and live-confirm; the first show-rating and the first
    /// season-rating POST get these answers
    Sync(usize, Fate, Fate),
    /// the same with clean answers, the power cut at point k
    Crash(usize, i64),
    /// a window confirms the diff it showed earlier
    ConfirmPending(usize),
    OwnerShow(Option<u8>),
    OwnerS3(Option<u8>),
    /// the owner removes the app's rating of season 1 or 2 on the website
    /// (another Trakt client): a removal the app sent and did not see yet
    /// can show up on Trakt later this way, too
    OwnerUnrate(u32),
    /// the owner releases the i-th hold (one whose request did not take effect)
    Release(usize),
    /// a stale window releases the i-th hold id it showed that is gone
    StaleRelease(usize),
    Delete(usize),
    ReAdd(usize),
    /// a preview reads Trakt (its `before_read` and the read itself)
    PreviewRead(usize),
    /// that preview settles the next of the holds it read for, then pauses
    PreviewSettleOne(usize),
    /// that preview goes on: plan (settling the rest) and save the diff
    PreviewApply(usize),
    /// the same, the power cut at point k
    PreviewCrash(usize, i64),
}

struct Sim {
    db: std::mem::ManuallyDrop<Db>,
    power: Arc<Power>,
    net: Arc<ModelNet>,
    fake: Arc<Fake>,
    trakt: Trakt,
    works: [Option<i64>; 2],
    local: [Option<Option<u8>>; 2],
    requests: HashMap<String, Req>,
    previews: Vec<Preview>,
    /// hold ids some window has shown
    seen: Vec<i64>,
    legacy: bool,
    trace: Vec<String>,
}

/// A database row of the origin: (account, show, state, value, pending, request id).
type OriginRow = (String, i64, String, Option<i64>, Option<String>, Option<String>);
/// (id, account, item, atom, state, request id)
type HoldRow = (i64, String, String, String, String, String);

#[derive(Clone, Debug, PartialEq)]
struct Obs {
    origins: Vec<OriginRow>,
    holds: Vec<HoldRow>,
    marks: Vec<String>,
    sending_logs: i64,
    sessions: i64,
    sending_plans: i64,
    pending_plans: Vec<(i64, String)>,
}

impl Drop for Sim {
    fn drop(&mut self) {
        // SAFETY: `db` is not used after this
        let db = unsafe { std::mem::ManuallyDrop::take(&mut self.db) };
        SHELLS.with(|s| s.borrow_mut().push(db));
    }
}

impl Sim {
    fn new(snap: &Snap) -> Sim {
        let mut db = shell();
        let power = Arc::new(Power::default());
        power.disarm();
        attach(&mut db, &snap.db, &power);
        let fake = Arc::new(Fake::default());
        *fake.st.lock().unwrap() = snap.fake.clone();
        let net = Arc::new(ModelNet { fake: fake.clone(), power: power.clone(), st: Mutex::new(snap.net.clone()) });
        let secrets = Arc::new(MemoryStore::default());
        secrets.set(TOKEN_KEY, &token("AT")).unwrap();
        let trakt = Trakt::new(net.clone(), secrets, "cid", "").unpaced();
        Sim {
            db: std::mem::ManuallyDrop::new(db),
            power,
            net,
            fake,
            trakt,
            works: snap.works,
            local: snap.local,
            requests: snap.requests.clone(),
            previews: vec![],
            seen: snap.seen.clone(),
            legacy: snap.legacy,
            trace: snap.trace.clone(),
        }
    }

    /// None while a preview is in flight.
    fn snap(&self) -> Option<Snap> {
        if !self.previews.is_empty() {
            return None;
        }
        Some(Snap {
            db: snapshot(&self.db.conn),
            fake: self.fake.st.lock().unwrap().clone(),
            net: self.net.st.lock().unwrap().clone(),
            works: self.works,
            local: self.local,
            requests: self.requests.clone(),
            seen: self.seen.clone(),
            legacy: self.legacy,
            trace: self.trace.clone(),
        })
    }

    fn truth(&self) -> Truth {
        self.net.st.lock().unwrap().truth
    }

    fn trakt_show(&self) -> Option<u8> {
        self.fake.show_rating(SHOW)
    }

    fn obs(&self) -> Obs {
        let c = &self.db.conn;
        let origins = c
            .prepare("SELECT account_id, show_id, state, value, pending, request_id FROM show_origins ORDER BY account_id, show_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let holds = c
            .prepare("SELECT id, account_id, item, atom_json, state, request_id FROM holds ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let marks = c.prepare("SELECT COALESCE(mark, '-') FROM show_rating_owed ORDER BY rowid").unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        let one = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
        let pending_plans = c
            .prepare("SELECT work_id, ops_json FROM write_plans WHERE status = 'pending' ORDER BY work_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        Obs {
            origins,
            holds,
            marks,
            sending_logs: one("SELECT COUNT(*) FROM write_log WHERE outcome = 'sending'"),
            sessions: one("SELECT COUNT(*) FROM write_session"),
            sending_plans: one("SELECT COUNT(*) FROM write_plans WHERE status = 'sending'"),
            pending_plans,
        }
    }

    fn slot_of(&self, work: i64) -> Option<usize> {
        self.works.iter().position(|w| *w == Some(work))
    }

    /// A stable picture of everything that decides what happens next: ids
    /// that are random (request ids, marks) are numbered by first sight.
    fn fingerprint(&self) -> String {
        let o = self.obs();
        let applied = |r: &str| self.requests.get(r).map(|q| q.applied);
        let holds: Vec<String> = o.holds.iter().map(|h| format!("{}:{}:{}:{}:{}:{:?}", h.1, h.2, h.3, h.4, h.5, applied(&h.5))).collect();
        let ids: Vec<i64> = o.holds.iter().map(|h| h.0).collect();
        let seen: Vec<String> = self.seen.iter().map(|s| ids.iter().position(|i| i == s).map_or("gone".to_string(), |p| p.to_string())).collect();
        let origins: Vec<String> = o.origins.iter().map(|r| format!("{}:{}:{}:{:?}:{:?}:{:?}:{:?}", r.0, r.1, r.2, r.3, r.4, r.5, r.5.as_deref().and_then(applied))).collect();
        let plans: Vec<String> = o.pending_plans.iter().map(|p| format!("{:?}:{}", self.slot_of(p.0), p.1)).collect();
        let previews: Vec<String> = self
            .previews
            .iter()
            .map(|p| {
                let remaining: Vec<_> = p
                    .remaining
                    .iter()
                    .map(|h| {
                        let current = ids.iter().position(|id| *id == h.id);
                        (current, &h.account_id, h.kind, h.trakt_id, &h.item, &h.atom, &h.state, &h.request_id)
                    })
                    .collect();
                format!("{:?}:{}:{:?}:{:?}:{:?}", self.slot_of(p.work), p.version == self.version(p.work), remaining, p.before, p.t)
            })
            .collect();
        let st = self.fake.st.lock().unwrap();
        let net = self.net.st.lock().unwrap();
        let raw = format!(
            "{}|O{:?}|H{:?}|D{:?}|L{:?}|W{:?}|P{:?}|T{:?}{:?}|G{:?}{}|V{:?}|S{:?}",
            self.legacy,
            origins,
            holds,
            o.marks,
            self.local,
            self.works.map(|w| w.is_some()),
            plans,
            seasons_on_trakt(&st),
            st.show_ratings.get(&SHOW),
            net.truth,
            net.owed,
            previews,
            seen
        );
        normalize(&raw)
    }

    fn version(&self, work: i64) -> i64 {
        store::mapping_version(&self.db, work).ok().flatten().unwrap_or(-1)
    }

    fn mapping(&self, work: i64) -> Option<(Mapping, i64)> {
        let w = store::work(&self.db, work).ok()?;
        let row = store::mapping(&self.db, work).ok()??;
        Some((store::model_mapping(&w, &row)?, row.version))
    }

    /// Every action that can happen next.
    fn enabled(&mut self, crash_points: bool) -> Vec<Action> {
        let mut v = vec![];
        let o = self.obs();
        for slot in 0..2 {
            let Some(work) = self.works[slot] else {
                v.push(Action::ReAdd(slot));
                continue;
            };
            let values: &[Option<u8>] = if slot == 0 { &[Some(8), Some(9), None] } else { &[Some(9), None] };
            for r in values {
                let cur = self.local[slot];
                if cur != Some(*r) && !(cur.is_none() && r.is_none()) {
                    v.push(Action::Rate(slot, *r));
                }
            }
            // every answer for each POST the sync sends (the others never
            // reach Trakt, so their answers do not matter)
            let (points, show, season) = self.probe(Action::Sync(slot, Fate::Ok, Fate::Ok));
            let shows: &[Fate] = if show { &SHOW_FATES } else { &[Fate::Ok] };
            let seasons: &[Fate] = if season { &SEASON_FATES } else { &[Fate::Ok] };
            for f in shows {
                for g in seasons {
                    v.push(Action::Sync(slot, *f, *g));
                }
            }
            if crash_points {
                for k in 1..=points {
                    v.push(Action::Crash(slot, k));
                }
            }
            if o.pending_plans.iter().any(|p| p.0 == work) {
                v.push(Action::ConfirmPending(slot));
            }
            v.push(Action::Delete(slot));
            if self.previews.len() < 2 {
                v.push(Action::PreviewRead(slot));
            }
        }
        let show_held = o.holds.iter().any(|h| h.2 == "rating:show");
        for s in [Some(5), Some(7), None] {
            if !show_held && self.trakt_show() != s {
                v.push(Action::OwnerShow(s));
            }
        }
        let s3 = self.fake.st.lock().unwrap().season_ratings.get(&(SHOW, 3)).copied();
        for s in [Some(10), None] {
            if s3 != s {
                v.push(Action::OwnerS3(s));
            }
        }
        v.extend(self.owner_unrates());
        for (i, h) in o.holds.iter().enumerate() {
            if self.honest(h) {
                v.push(Action::Release(i));
            }
        }
        for (i, id) in self.gone_ids(&o).iter().enumerate() {
            let _ = id;
            v.push(Action::StaleRelease(i));
        }
        for i in 0..self.previews.len() {
            if !self.previews[i].remaining.is_empty() {
                v.push(Action::PreviewSettleOne(i));
            }
            v.push(Action::PreviewApply(i));
            if crash_points {
                // settling each hold, ending the debt, saving the diff
                for k in 1..=PREVIEW_POINTS {
                    v.push(Action::PreviewCrash(i, k));
                }
            }
        }
        v
    }

    fn owner_unrates(&self) -> Vec<Action> {
        let st = self.fake.st.lock().unwrap();
        SEASON.iter().filter(|n| st.season_ratings.contains_key(&(SHOW, **n))).map(|n| Action::OwnerUnrate(*n)).collect()
    }

    /// The read-back alphabet: two previews reading, settling hold by hold
    /// and applying in every order, the owner removing season ratings on
    /// the website in between, and clean syncs (a write session's own
    /// read-backs) in between.
    fn enabled_reads(&mut self) -> Vec<Action> {
        let mut v = vec![];
        for slot in 0..2 {
            if self.works[slot].is_some() {
                if self.previews.len() < 2 {
                    v.push(Action::PreviewRead(slot));
                }
                v.push(Action::Sync(slot, Fate::Ok, Fate::Ok));
            }
        }
        for i in 0..self.previews.len() {
            if !self.previews[i].remaining.is_empty() {
                v.push(Action::PreviewSettleOne(i));
            }
            v.push(Action::PreviewApply(i));
        }
        v.extend(self.owner_unrates());
        v
    }

    /// When the owner may press "重新開放寫入": the page says to, when Trakt
    /// does not have the item. For the show rating (its origin rides on
    /// the request) only when the request did not take effect (A1; A2 keeps
    /// the owner off the show rating while it is held, so the two agree).
    /// For anything else, when Trakt does not show it now — also after the
    /// owner removed on the website what the app's request had written.
    /// A hold under no account (an older version's) is released always.
    fn honest(&self, h: &HoldRow) -> bool {
        if h.1.is_empty() {
            return true;
        }
        let not_applied = self.requests.get(&h.5).is_some_and(|r| !r.applied);
        if h.2 == "rating:show" {
            return not_applied;
        }
        not_applied || !self.visible(&h.3)
    }

    /// Does Trakt show what this held atom writes?
    fn visible(&self, atom: &str) -> bool {
        let st = self.fake.st.lock().unwrap();
        match serde_json::from_str::<anime_core::model::Atom>(atom) {
            Ok(anime_core::model::Atom::SeasonRating { season, value }) => st.season_ratings.get(&(SHOW, season)) == Some(&value),
            Ok(anime_core::model::Atom::RemoveSeasonRating { season }) => !st.season_ratings.contains_key(&(SHOW, season)),
            Ok(anime_core::model::Atom::ShowRating { value }) => st.show_ratings.get(&SHOW) == Some(&value),
            Ok(anime_core::model::Atom::RemoveShowRating) => !st.show_ratings.contains_key(&SHOW),
            _ => true,
        }
    }

    fn gone_ids(&self, o: &Obs) -> Vec<i64> {
        self.seen.iter().copied().filter(|s| !o.holds.iter().any(|h| h.0 == *s)).collect()
    }

    /// Run `a` on a copy: how many power-cut points it passes, and whether
    /// it sends a show-rating and a season-rating POST.
    fn probe(&mut self, a: Action) -> (i64, bool, bool) {
        let bytes = snapshot(&self.db.conn);
        let fake = self.fake.st.lock().unwrap().clone();
        let net = self.net.st.lock().unwrap().clone();
        self.power.arm(-1);
        let _ = self.run(a);
        let n = self.power.points();
        let posts = std::mem::take(&mut self.net.st.lock().unwrap().posts);
        // put everything back
        attach(&mut self.db, &bytes, &self.power);
        *self.fake.st.lock().unwrap() = fake;
        *self.net.st.lock().unwrap() = net;
        self.power.disarm();
        let show = posts.iter().any(|p| matches!(p.kind, PostKind::Show { .. }));
        let season = posts.iter().any(|p| matches!(p.kind, PostKind::Season));
        (n, show, season)
    }

    fn sync(&self, slot: usize) {
        let Some(work) = self.works[slot] else { return };
        let prepared = sync::prepare_plan(&self.db, &self.trakt, work);
        let debug = std::env::var("ORIGIN_MODEL_DEBUG").is_ok();
        if debug {
            eprintln!("  prepare {slot}: {prepared:?}");
        }
        if let Ok(Prepared::Plan { plan }) = prepared {
            let r = gate::confirm_live(&self.db, &self.trakt, plan.id, &plan.hash);
            if debug {
                eprintln!("  confirm {slot}: {r:?}");
            }
        }
    }

    /// Perform `a` (no checks). Returns an error message for a refusal the
    /// model requires (a stale release that went through).
    fn run(&mut self, a: Action) -> Result<(), String> {
        // Only releases need the full database observation here. In particular,
        // probing a sync need not read every hold, origin, mark and pending plan.
        match a {
            Action::Rate(slot, r) => {
                let e = r.map_or(EpisodeEvent::Unrate, EpisodeEvent::Rate);
                store::add_event(&self.db, self.works[slot].unwrap(), 1, e, None).unwrap();
                self.local[slot] = Some(r);
            }
            Action::Sync(slot, f, g) => {
                {
                    let mut st = self.net.st.lock().unwrap();
                    st.show_fate = Some(f);
                    st.season_fate = Some(g);
                }
                self.sync(slot);
                let mut st = self.net.st.lock().unwrap();
                st.show_fate = None;
                st.season_fate = None;
            }
            Action::Crash(slot, _) => self.sync(slot),
            Action::ConfirmPending(slot) => {
                let work = self.works[slot].unwrap();
                if let Some(p) = store::plans(&self.db, &["pending"], 100).unwrap().into_iter().find(|p| p.work_id == work) {
                    let _ = gate::confirm_live(&self.db, &self.trakt, p.id, &p.hash);
                }
            }
            Action::OwnerShow(s) => {
                let mut st = self.fake.st.lock().unwrap();
                match s {
                    Some(v) => st.show_ratings.insert(SHOW, v),
                    None => st.show_ratings.remove(&SHOW),
                };
            }
            Action::OwnerS3(s) => {
                let mut st = self.fake.st.lock().unwrap();
                match s {
                    Some(v) => st.season_ratings.insert((SHOW, 3), v),
                    None => st.season_ratings.remove(&(SHOW, 3)),
                };
            }
            Action::OwnerUnrate(n) => {
                self.fake.st.lock().unwrap().season_ratings.remove(&(SHOW, n));
            }
            Action::Release(i) => {
                gate::release_hold(&self.db, self.obs().holds[i].0).map_err(|e| format!("the owner's release was refused: {e:#}"))?;
            }
            Action::StaleRelease(i) => {
                let id = self.gone_ids(&self.obs())[i];
                if gate::release_hold(&self.db, id).is_ok() {
                    return Err(format!("a stale window released hold {id}, which is gone"));
                }
            }
            Action::Delete(slot) => {
                store::delete_work(&self.db, self.works[slot].unwrap()).unwrap();
                self.works[slot] = None;
                self.local[slot] = None;
            }
            Action::ReAdd(slot) => {
                let id = add_work(&self.db, slot);
                self.works[slot] = Some(id);
                self.local[slot] = None;
            }
            Action::PreviewRead(slot) => {
                let work = self.works[slot].unwrap();
                if let Some((m, version)) = self.mapping(work) {
                    let mut before = store::before_read(&self.db, OWNER, Kind::Show, SHOW).unwrap();
                    if let Ok(t) = self.trakt.trakt_state(&m) {
                        let remaining = std::mem::take(&mut before.holds);
                        self.previews.push(Preview { work, m, version, remaining, before, t });
                    }
                }
            }
            Action::PreviewSettleOne(i) => {
                let p = &mut self.previews[i];
                p.before.holds.push(p.remaining.remove(0));
                let _ = store::resolve_holds(&self.db, OWNER, &p.m, &p.t, &p.before);
                p.before.holds.clear();
            }
            Action::PreviewApply(i) | Action::PreviewCrash(i, _) => {
                let mut p = self.previews.remove(i);
                p.before.holds = p.remaining;
                if let Ok(plan) = sync::plan_for(&self.db, OWNER, p.work, &p.m, &p.t, &p.before) {
                    if !plan.ops.is_empty() {
                        let target = Target { kind: Kind::Show, trakt_id: SHOW, title: "show".into() };
                        let _ = store::insert_plan(&self.db, p.work, &target, &plan, p.version, OWNER);
                    }
                }
            }
        }
        Ok(())
    }

    /// Perform `a` and check every invariant.
    fn step(&mut self, a: Action) -> Result<(), String> {
        self.trace.push(format!("{a:?}"));
        let before = self.obs();
        let truth_before = self.truth();
        self.net.st.lock().unwrap().posts.clear();
        let cut = match a {
            Action::Crash(_, k) | Action::PreviewCrash(_, k) => k,
            _ => -1,
        };
        self.power.arm(cut);
        let r = self.run(a);
        let died = self.power.dead();
        self.power.disarm();
        if !self.db.conn.is_autocommit() {
            let _ = self.db.conn.execute_batch("ROLLBACK");
        }
        let posts = std::mem::take(&mut self.net.st.lock().unwrap().posts);
        let new_seasons = self.absorb(&posts);
        // a season-rating request of this step that Trakt answered clearly
        // and whose hold is already gone: the session's own read-back
        // confirmed it (R5's trigger)
        let confirmed_now = new_seasons.iter().any(|rid| {
            let sent: bool = self.db.conn.query_row("SELECT outcome = 'sent' FROM write_log WHERE request_id = ?1", [rid], |r| r.get(0)).unwrap_or(false);
            let held: bool = self.db.conn.query_row("SELECT EXISTS (SELECT 1 FROM holds WHERE request_id = ?1)", [rid], |r| r.get(0)).unwrap_or(false);
            sent && !held
        });
        if died {
            // every window dies with the process; the app starts again on
            // what was committed (state.rs: Db::open, then gate::recover)
            self.previews.clear();
            self.seen.clear();
            let bytes = snapshot(&self.db.conn);
            attach(&mut self.db, &bytes, &self.power);
            gate::recover(&self.db).map_err(|e| format!("start-up recovery failed: {e:#}"))?;
            self.trace.push("(power cut; the app started again)".into());
        }
        r?;
        let after = self.obs();
        // every window may show the holds of now; a window keeps showing
        // (at most) the two newest ones that are gone
        let cur: Vec<i64> = after.holds.iter().map(|h| h.0).collect();
        for id in &cur {
            if !self.seen.contains(id) {
                self.seen.push(*id);
            }
        }
        let mut gone = self.gone_ids(&after);
        gone.sort_unstable_by(|a, b| b.cmp(a));
        gone.truncate(2);
        self.seen.retain(|s| cur.contains(s) || gone.contains(s));
        // a season-rating hold a read-back ended (not the owner's release),
        // or one confirmed within this step: the app now counts that change
        // as its own, so R5 owes the show rating its mean or the restore —
        // even when it was the owner who made it on the website (new High 3)
        let settled = !matches!(a, Action::Release(_) | Action::StaleRelease(_))
            && before.holds.iter().any(|h| h.2.starts_with("rating:") && h.2 != "rating:show" && !after.holds.iter().any(|x| x.1 == h.1 && x.2 == h.2));
        if settled || confirmed_now {
            self.net.st.lock().unwrap().owed = true;
        }
        self.settle_owed();
        self.check(&before, &after, &posts, truth_before)
    }

    /// Pair the journal entries written during the step with the POSTs that
    /// left, in order: a request whose POST never left did not take effect.
    /// Returns the season-rating requests journalled in this step.
    fn absorb(&mut self, posts: &[Post]) -> Vec<String> {
        let rows: Vec<(String, String, String)> = self
            .db
            .conn
            .prepare("SELECT request_id, path, body_json FROM write_log WHERE mode = 'live' AND request_id IS NOT NULL ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let mut next = 0;
        let mut seasons = vec![];
        for (rid, path, body) in rows {
            if self.requests.contains_key(&rid) {
                continue;
            }
            let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            if path.starts_with("/sync/ratings") && body["shows"][0].get("seasons").is_some() {
                seasons.push(rid.clone());
            }
            let applied = match posts.get(next) {
                Some(p) if p.path == path && p.body == body => {
                    next += 1;
                    p.applied
                }
                _ => false,
            };
            self.requests.insert(rid, Req { applied });
        }
        seasons
    }

    fn check(&self, before: &Obs, after: &Obs, posts: &[Post], truth_before: Truth) -> Result<(), String> {
        let _ = truth_before;
        let truth = self.truth();
        // I5: after every step (and after a restart) nothing is left half done
        if after.sessions != 0 || after.sending_logs != 0 || after.sending_plans != 0 {
            return Err(format!("left half done: session {} sending {} plans {}", after.sessions, after.sending_logs, after.sending_plans));
        }
        // I2: 無法核實 is never changed nor removed
        for u in before.origins.iter().filter(|r| r.2 == "unverified") {
            if !after.origins.iter().any(|r| r.0 == u.0 && r.1 == u.1 && r.2 == "unverified" && r.3 == u.3 && r.4.is_none()) {
                return Err(format!("the 無法核實 origin {u:?} was changed or removed: {:?}", after.origins));
            }
        }
        let mine = |o: &Obs| o.origins.iter().find(|r| r.0 == OWNER && r.1 == SHOW as i64).cloned();
        let now = mine(after);
        let value = |r: &OriginRow| if r.2 == "none" { None } else { r.3.map(|v| v as u8) };
        // I1: an origin the app may restore is the one Trakt really had
        match truth {
            Truth::Unknowable => {
                if let Some(r) = &now {
                    if r.2 != "unverified" {
                        return Err(format!("an older version's origin became restorable: {r:?}"));
                    }
                }
            }
            _ => match &now {
                None if truth != Truth::Clean => return Err(format!("no origin, but the app's write is on Trakt (origin {truth:?})")),
                None => {}
                Some(r) if r.2 == "unverified" => return Err(format!("this version made an origin 無法核實: {r:?} ({truth:?})")),
                Some(r) => {
                    let v = value(r);
                    match (r.4.as_deref(), r.5.as_deref()) {
                        (None, None) => {
                            if truth != Truth::Dirty(v) {
                                return Err(format!("confirmed origin {v:?}, but Trakt's origin is {truth:?}"));
                            }
                        }
                        (Some(p), Some(rid)) => {
                            let Some(q) = self.requests.get(rid) else { return Err(format!("the origin waits on a request nobody sent: {r:?}")) };
                            let ok = match (p, q.applied) {
                                ("overwrite", true) => truth == Truth::Dirty(v),
                                ("overwrite", false) => truth == Truth::Clean && self.trakt_show() == v,
                                ("restore", true) => truth == Truth::Clean,
                                ("restore", false) => truth == Truth::Dirty(v),
                                _ => false,
                            };
                            if !ok {
                                return Err(format!("origin {r:?} (request took effect: {}), but Trakt's origin is {truth:?}", q.applied));
                            }
                        }
                        _ => return Err(format!("malformed origin {r:?}")),
                    }
                }
            },
        }
        // I3: a waiting origin belongs to one request, and that request is held
        if let Some(rid) = now.as_ref().and_then(|r| r.5.clone()) {
            let n = after.holds.iter().filter(|h| h.1 == OWNER && h.2 == "rating:show" && h.5 == rid).count();
            if n != 1 {
                return Err(format!("the origin waits on {rid}, which has {n} holds: {:?}", after.holds));
            }
        }
        // I3: only its own request's outcome moves a waiting origin
        if let Some(b) = mine(before) {
            if let Some(rid) = &b.5 {
                if now.as_ref() != Some(&b) && after.holds.iter().any(|h| &h.5 == rid) {
                    return Err(format!("the origin {b:?} moved to {now:?} while its request is still held"));
                }
            }
        }
        // I1 at the moment of sending: a restore puts back Trakt's origin
        for p in posts {
            if let PostKind::Show { restore: true, value, truth } = &p.kind {
                if *truth != Truth::Dirty(*value) {
                    return Err(format!("restored {value:?}, but Trakt's origin is {truth:?}"));
                }
            }
        }
        Ok(())
    }

    /// What R5 wants the show rating to be now: the mean of the season
    /// ratings on Trakt, or with none left the origin (None: nothing to do).
    fn r5_target(&self) -> Option<Option<u8>> {
        let seasons = seasons_on_trakt(&self.fake.st.lock().unwrap());
        if seasons.is_empty() {
            return match self.truth() {
                Truth::Dirty(o) => Some(o),
                _ => None,
            };
        }
        let sum: u32 = seasons.iter().map(|(_, v)| *v as u32).sum();
        let n = seasons.len() as u32;
        Some(Some(((2 * sum + n) / (2 * n)) as u8))
    }

    /// The app may end its R5 debt whenever Trakt shows what R5 wants: so
    /// does the ghost.
    fn settle_owed(&self) {
        let target = self.r5_target();
        let show = self.trakt_show();
        let mut st = self.net.st.lock().unwrap();
        if st.owed && target.is_none_or(|t| t == show) {
            st.owed = false;
        }
    }

    /// Quiet from here on: windows re-add what was removed, the owner
    /// releases what did not take effect, every work syncs cleanly. Then
    /// nothing is held and the show rating is what R5 wants.
    fn complete(&mut self) -> Result<(), String> {
        self.trace.push("— quiet completion —".into());
        for slot in 0..2 {
            if self.works[slot].is_none() {
                self.step(Action::ReAdd(slot))?;
            }
        }
        while !self.previews.is_empty() {
            self.step(Action::PreviewApply(0))?;
        }
        for _ in 0..3 {
            loop {
                let o = self.obs();
                let Some(i) = o.holds.iter().position(|h| self.honest(h)) else { break };
                self.step(Action::Release(i))?;
            }
            for slot in 0..2 {
                self.step(Action::Sync(slot, Fate::Ok, Fate::Ok))?;
            }
        }
        let o = self.obs();
        if !o.holds.is_empty() {
            return Err(format!("still held after a quiet completion: {:?}", o.holds));
        }
        let owed = self.net.st.lock().unwrap().owed;
        if owed {
            return Err(format!("the show rating is {:?} after a quiet completion; R5 wants {:?} (Trakt's origin {:?})", self.trakt_show(), self.r5_target(), self.truth()));
        }
        Ok(())
    }
}

fn normalize(s: &str) -> String {
    static ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"[0-9a-f]{32}").unwrap());
    let mut seen: HashMap<String, usize> = HashMap::new();
    ID.replace_all(s, |c: &regex::Captures| {
        let n = seen.len();
        format!("#{}", *seen.entry(c[0].to_string()).or_insert(n))
    })
    .into_owned()
}

fn add_work(db: &Db, slot: usize) -> i64 {
    let w = NewWork {
        bgm_id: Some(BGM[slot]),
        name: format!("作品{}", BGM[slot]),
        eps: Some(12),
        platform: "TV".into(),
        air_date: Some(format!("{}-01-06", 2018 + SEASON[slot])),
        ..Default::default()
    };
    let id = store::upsert_work(db, &w).unwrap();
    store::save_mapping(db, id, &manual_row(SHOW, SEASON[slot], 1)).unwrap();
    id
}

fn fake_trakt(show: Option<u8>, seasons: &[(u32, u8)]) -> FakeState {
    let fake = Fake::default();
    fake.add_show(SHOW, (1..=3).map(|n| (n, weekly(&format!("{}-01-06", 2018 + n), 12))).collect());
    let mut st = fake.st.lock().unwrap().clone();
    st.users.insert("AT".into(), (OWNER.into(), "owner".into()));
    if let Some(v) = show {
        st.show_ratings.insert(SHOW, v);
    }
    for (n, v) in seasons {
        st.season_ratings.insert((SHOW, *n), *v);
    }
    st
}

/// A fresh database of this version: logged in, live writing and the show
/// rating on, both works mapped, nothing rated in the app.
fn native_root(show: Option<u8>) -> Root {
    let db = Db::open_in_memory().unwrap();
    store::set_account(&db, Some((OWNER, "owner"))).unwrap();
    gate::set_live_write(&db, true).unwrap();
    gate::set_show_rating_write(&db, true).unwrap();
    let works = [Some(add_work(&db, 0)), Some(add_work(&db, 1))];
    Root {
        snap: Snap {
            db: snapshot(&db.conn),
            fake: fake_trakt(show, &[]),
            net: NetState { show_fate: None, season_fate: None, posts: vec![], truth: Truth::Clean, owed: false },
            works,
            local: [None, None],
            requests: HashMap::new(),
            seen: vec![],
            legacy: false,
            trace: vec![format!("this version, Trakt's show rating {show:?}")],
        },
    }
}

// ------------------------------------------------------------------ older versions

// ------------------------------------------------------------------ drivers

fn env(key: &str, default: usize) -> usize {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn replay(root: &Root, path: &[Action]) -> Sim {
    let mut s = Sim::new(&root.snap);
    for a in path {
        s.step(*a).unwrap_or_else(|e| panic!("replay diverged at {a:?}: {e}\n{}", s.trace.join("\n  ")));
    }
    s
}

#[derive(Default, Debug)]
struct Stats {
    roots: usize,
    states: usize,
    transitions: usize,
    completions: usize,
    /// ORIGIN_MODEL_COLLECT=1: counterexamples are collected (first trace of
    /// each kind) instead of stopping at the first
    #[allow(dead_code)]
    counterexamples: usize,
}

// The kinds of counterexample seen (collect mode): message without its
// values → (count, first message, first trace).
thread_local! { static FOUND: std::cell::RefCell<Vec<(String, usize, String, String)>> = const { std::cell::RefCell::new(Vec::new()) }; }

fn collecting() -> bool {
    std::env::var("ORIGIN_MODEL_COLLECT").is_ok()
}

/// A counterexample: stop (the default), or note it and go on.
fn fail(s: &Sim, e: String, stats: &mut Stats) {
    if !collecting() {
        panic!("COUNTEREXAMPLE: {e}\n  {}", s.trace.join("\n  "));
    }
    stats.counterexamples += 1;
    let kind: String = e.chars().filter(|c| !c.is_ascii_digit()).collect::<String>().split(':').next().unwrap_or("").to_string();
    let kind = kind.split('(').next().unwrap_or("").trim().to_string();
    FOUND.with(|f| {
        let mut f = f.borrow_mut();
        match f.iter_mut().find(|x| x.0 == kind) {
            Some(x) => x.1 += 1,
            None => f.push((kind, 1, e, s.trace.join("\n    "))),
        }
    });
}

/// Collect mode: print every kind found, then fail if there was any.
fn report_found(what: &str) {
    let f = FOUND.with(|f| std::mem::take(&mut *f.borrow_mut()));
    for (_, n, e, trace) in f.iter() {
        println!("[{what}] {n} × {e}\n    {trace}");
    }
    assert!(f.is_empty(), "{what}: {} kinds of counterexample", f.len());
}

/// Every state reachable from `root` in at most `depth` steps. A state is
/// restored from its snapshot, or (a preview in flight) replayed.
fn exhaustive(root: &Root, depth: usize, crash_points: bool, stats: &mut Stats) {
    explore(root, depth, stats, &mut |s: &mut Sim| s.enabled(crash_points));
}

fn explore(root: &Root, depth: usize, stats: &mut Stats, alphabet: &mut dyn FnMut(&mut Sim) -> Vec<Action>) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut stack: Vec<(Vec<Action>, Option<Snap>)> = vec![(vec![], Some(root.snap.clone()))];
    seen.insert(Sim::new(&root.snap).fingerprint(), 0);
    stats.roots += 1;
    while let Some((path, snap)) = stack.pop() {
        let at = || match &snap {
            Some(s) => Sim::new(s),
            None => replay(root, &path),
        };
        stats.states += 1;
        // from every state: a quiet completion settles everything
        let mut s = at();
        if let Err(e) = s.complete() {
            fail(&s, e, stats);
        }
        stats.completions += 1;
        if path.len() == depth {
            continue;
        }
        let actions = alphabet(&mut at());
        for a in actions {
            let mut s = at();
            if let Err(e) = s.step(a) {
                fail(&s, e, stats);
                continue;
            }
            stats.transitions += 1;
            let fp = s.fingerprint();
            let d = path.len() + 1;
            if seen.get(&fp).is_none_or(|&old| old > d) {
                seen.insert(fp, d);
                let mut p = path.clone();
                p.push(a);
                stack.push((p, s.snap()));
            }
        }
    }
}

fn walk(root: &Root, seed: u64, len: usize, stats: &mut Stats) {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut s = Sim::new(&root.snap);
    s.trace.push(format!("(seed {seed})"));
    for _ in 0..len {
        let actions = s.enabled(rng.gen_bool(0.3));
        let a = actions[rng.gen_range(0..actions.len())];
        if let Err(e) = s.step(a) {
            fail(&s, e, stats);
            return;
        }
        stats.transitions += 1;
    }
    if let Err(e) = s.complete() {
        fail(&s, e, stats);
    }
    stats.completions += 1;
}

fn native_roots() -> Vec<Root> {
    vec![native_root(Some(5)), native_root(None)]
}

/// The start of new High 3: the origin 5 is confirmed, the app rated S1 8
/// and S2 9 (Trakt's show rating is their mean 9), then removed both; both
/// removals were sent without a clear answer, in either order: the first
/// not taken (else the second sync's read-back settles it), the second
/// taken or not. From here two previews, the owner (whose own removal is
/// how the first one can "show up" later) and syncs interleave.
fn read_back_roots() -> Vec<Root> {
    let mut out = vec![];
    let base = [Action::Rate(0, Some(8)), Action::Sync(0, Fate::Ok, Fate::Ok), Action::Rate(1, Some(9)), Action::Sync(1, Fate::Ok, Fate::Ok)];
    for first in [0usize, 1] {
        for f_first in [Fate::Gateway] {
            for f_second in [Fate::Gateway, Fate::TimeoutApplied] {
                let mut s = Sim::new(&native_root(Some(5)).snap);
                let mut steps = base.to_vec();
                steps.extend([Action::Rate(0, None), Action::Rate(1, None), Action::Sync(first, Fate::Ok, f_first), Action::Sync(1 - first, Fate::Ok, f_second)]);
                for a in &steps {
                    s.step(*a).unwrap_or_else(|e| panic!("building a read-back root: {e}\n{}", s.trace.join("\n  ")));
                }
                assert_eq!(s.obs().holds.len(), 2, "both removals are held: {:?}", s.trace);
                out.push(Root { snap: s.snap().unwrap() });
            }
        }
    }
    out
}

/// New High 3's family: from `read_back_roots`, every order of two
/// previews (read, settle one hold, settle the next, apply), clean syncs
/// and the owner's removals, up to `ORIGIN_MODEL_READ_DEPTH` steps
/// (default 4; new High 3 needs 6).
#[test]
fn exhaustive_read_backs() {
    let depth = env("ORIGIN_MODEL_READ_DEPTH", 4);
    let t = Instant::now();
    let mut stats = Stats::default();
    for root in read_back_roots() {
        explore(&root, depth, &mut stats, &mut |s: &mut Sim| s.enabled_reads());
    }
    println!("exhaustive_read_backs depth {depth}: {stats:?} in {:.1?}", t.elapsed());
    report_found("exhaustive_read_backs");
}

/// From a fresh database of this version: every combination of the events
/// above, in every order, up to `ORIGIN_MODEL_DEPTH` steps (default 2),
/// with the power cut at every point of every sync.
#[test]
fn exhaustive_this_version() {
    let depth = env("ORIGIN_MODEL_DEPTH", 2);
    let t = Instant::now();
    let mut stats = Stats::default();
    for root in native_roots() {
        exhaustive(&root, depth, true, &mut stats);
    }
    println!("exhaustive_this_version depth {depth}: {stats:?} in {:.1?}", t.elapsed());
    report_found("exhaustive_this_version");
}

/// Long seeded random sequences from every start state.
#[test]
fn random_walks() {
    let walks = env("ORIGIN_MODEL_WALKS", 60);
    let len = env("ORIGIN_MODEL_WALK_LEN", 20);
    let seed0 = env("ORIGIN_MODEL_SEED", 1) as u64;
    let roots: Vec<Root> = native_roots();
    let t = Instant::now();
    let mut stats = Stats { roots: roots.len(), ..Default::default() };
    for i in 0..walks {
        let root = &roots[i % roots.len()];
        walk(root, seed0 + i as u64, len, &mut stats);
    }
    println!("random_walks {walks} × {len} (seed {seed0}): {stats:?} in {:.1?}", t.elapsed());
    report_found("random_walks");
}

#[test]
fn preview_fingerprint_tracks_current_holds_without_row_metadata() {
    let mut s = Sim::new(&read_back_roots()[0].snap);
    s.step(Action::PreviewRead(0)).unwrap();
    let current = s.fingerprint();
    let hold = &mut s.previews[0].remaining[0];
    hold.created_at = "a different second".into();
    hold.plan_id = Some(999);
    hold.work_id = Some(999);
    assert_eq!(current, s.fingerprint());

    s.previews[0].remaining[0].id = -1;
    let stale = s.fingerprint();
    assert_ne!(current, stale);
    s.previews[0].remaining[0].id = -2;
    assert_eq!(stale, s.fingerprint());
    s.previews[0].remaining[0].request_id = "another request".into();
    assert_ne!(stale, s.fingerprint());
}

#[test]
fn an_applied_wrong_mean_does_not_settle_a_carried_debt() {
    let mut s = Sim::new(&native_root(Some(5)).snap);
    s.step(Action::Rate(0, Some(8))).unwrap();
    s.step(Action::Sync(0, Fate::Reject, Fate::Ok)).unwrap();
    assert!(s.net.st.lock().unwrap().owed);
    assert_eq!(s.r5_target(), Some(Some(8)));
    // Plant a wrong show write, with no new season confirmation to re-open the debt.
    for rating in [9_u8, 8] {
        let response = s
            .net
            .send(&Request {
                method: Method::Post,
                url: "https://api.trakt.tv/sync/ratings".into(),
                headers: vec![],
                body: Some(json!({"shows": [{"ids": {"trakt": SHOW}, "rating": rating}]})),
            })
            .unwrap();
        assert_eq!(response.status, 201);
        assert_eq!(s.trakt_show(), Some(rating));
        s.settle_owed();
        assert_eq!(s.net.st.lock().unwrap().owed, rating != 8);
    }
}

/// The model is only worth something if it would catch a wrong move: these
/// sequences must be caught (each is a counterexample on 0bdc29e or a
/// planted mistake).
#[test]
fn the_checker_itself_catches_a_wrong_origin() {
    // a confirmed origin that is not Trakt's: plant it and expect I1 to object
    let root = native_root(Some(5));
    let mut s = Sim::new(&root.snap);
    s.step(Action::Rate(0, Some(8))).unwrap();
    s.step(Action::Sync(0, Fate::Ok, Fate::Ok)).unwrap();
    s.db.conn.execute("UPDATE show_origins SET value = 7", []).unwrap();
    let before = s.obs();
    assert!(s.check(&before, &s.obs(), &[], Truth::Clean).is_err(), "a wrong confirmed value is caught");
    // a restore that is not Trakt's origin
    let p = Post { path: "/sync/ratings".into(), body: Value::Null, applied: true, kind: PostKind::Show { restore: true, value: Some(8), truth: Truth::Dirty(Some(5)) } };
    s.db.conn.execute("UPDATE show_origins SET value = 5", []).unwrap();
    assert!(s.check(&before, &s.obs(), &[p], Truth::Clean).is_err(), "a wrong restore is caught");
    // an unverified origin that disappears
    s.db.conn.execute("INSERT INTO show_origins(account_id, show_id, state, value, recorded_at) VALUES ('', 901, 'unverified', 4, 'n')", []).unwrap();
    let with = s.obs();
    s.db.conn.execute("DELETE FROM show_origins WHERE account_id = ''", []).unwrap();
    assert!(s.check(&with, &s.obs(), &[], Truth::Clean).is_err(), "a lost 無法核實 origin is caught");
}
