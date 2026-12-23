//! Review round 5 (`phase1-verify2-96038bb.md`): the show-rating origin.
//! Every state change of an origin belongs to one request (account + Trakt
//! show + request id); only that request's answer, its read-back or the
//! owner's release of its own hold may move it. Origins and holds left by an
//! older version are rebuilt from what their journal proves, the rest is
//! marked 無法核實 for the owner (docs/fix-round3.md §11).
//!
//! `old_*` tests start from a database file made by the real migrations of
//! version 2, 3 or 4, with rows as that version wrote them. Every test uses
//! only APIs that also exist at 96038bb, so the same file shows which fail
//! there.

mod common;

use anime_core::db::Db;
use anime_core::http::{json_response, Http, Method, Request, Response};
use anime_core::model::ShowOrigin;
use anime_core::secrets::MemoryStore;
use anime_core::sync::{self, Prepared};
use anime_core::trakt::Trakt;
use anime_core::{gate, store};
use common::*;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

// ------------------------------------------------------------------ helpers

/// What happens to the first POST that sets the show rating to the value.
#[derive(Clone, Copy)]
enum Act {
    /// Trakt answers this status and stores nothing
    Fail(u16),
    /// Trakt stores it, then the reply is lost
    LoseReply,
    /// a 201 whose body cannot be read (cut off); Trakt stored nothing
    Unreadable201,
}

struct OnShowRating {
    fake: Arc<Fake>,
    value: u64,
    act: Act,
    once: AtomicBool,
}

impl Http for OnShowRating {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        let body = r.body.clone().unwrap_or_default();
        let hit = r.method == Method::Post
            && r.url.ends_with("/sync/ratings")
            && body["shows"][0].get("seasons").is_none()
            && body["shows"][0]["rating"].as_u64() == Some(self.value)
            && self.once.swap(false, Ordering::SeqCst);
        if !hit {
            return Ok(self.fake.answer(r));
        }
        match self.act {
            Act::Fail(code) => Ok(json_response(code, json!({"error": "fake"}))),
            Act::LoseReply => {
                self.fake.answer(r);
                anyhow::bail!("connection reset (fake: reply lost after Trakt stored the write)")
            }
            Act::Unreadable201 => Ok(Response { status: 201, headers: vec![], body: r#"{"not_found":{"shows":["#.into() }),
        }
    }
}

fn client(fake: &Arc<Fake>, secrets: &Arc<MemoryStore>, value: u64, act: Act) -> Trakt {
    Trakt::new(Arc::new(OnShowRating { fake: fake.clone(), value, act, once: AtomicBool::new(true) }), secrets.clone(), "cid", "").unpaced()
}

fn on_show_rating(w: &World, value: u64, act: Act) -> Trakt {
    client(&w.fake, &w.secrets, value, act)
}

/// Prepare and live-confirm whatever the work needs now, if anything.
fn try_sync(db: &Db, t: &Trakt, work: i64) {
    if let Prepared::Plan { plan } = sync::prepare_plan(db, t, work).unwrap() {
        let _ = gate::confirm_live(db, t, plan.id, &plan.hash);
    }
}

fn show_hold(db: &Db, show: u64) -> Option<store::Hold> {
    store::holds(db).unwrap().into_iter().find(|h| h.item == "rating:show" && h.trakt_id == show)
}

/// The owner checked Trakt, found the show rating is not there, and pressed
/// "重新開放寫入" on it.
fn release_show(db: &Db, show: u64) {
    let h = show_hold(db, show).unwrap_or_else(|| panic!("show {show} has a show-rating hold"));
    gate::release_hold(db, h.id).unwrap();
}

/// A one-season (or more) show rated 5 on Trakt, mapped, both writes on.
fn show_rated_5(id: u64, seasons: u32) -> (World, i64) {
    let w = world();
    rated_show(&w, id, seasons, Some(5));
    let work = w.work(id as i64, 12, "2019-01-06");
    w.map(work, id, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    (w, work)
}

/// The next round: the owner sets 7 on the website, rates S1 9 in the app
/// (the app's first real overwrite this round), then removes it. The
/// restore must put back 7.
fn next_round_restores_7(w: &World, db: &Db, work: i64, show: u64) {
    w.fake.st.lock().unwrap().show_ratings.insert(show, 7);
    rate(db, work, Some(9));
    try_sync(db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(show), Some(9), "this round's first overwrite");
    rate(db, work, None);
    try_sync(db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(show), Some(7), "7 was there right before this round's first overwrite");
}

// ------------------------------------------------------------------ the 2 Highs of round 4, across the upgrade

// ------------------------------------------------------------------ H1

// ------------------------------------------------------------------ H2

/// H2: work A's first overwrite 5 → 8 got a 503 (Trakt stored nothing), then
/// A is removed from the library (its plans and journal go). Work B's
/// requests are answered 201 — with the journal ids A's had. None of them is
/// A's request: A's staged 5 keeps waiting, and the owner's release
/// withdraws it.
#[test]
fn h2_another_works_answer_does_not_settle_a_removed_works_origin() {
    let (w, a) = show_rated_5(871, 1);
    let t = on_show_rating(&w, 8, Act::Fail(503));
    rate(&w.db, a, Some(8));
    try_sync(&w.db, &t, a);
    assert_eq!(w.fake.show_rating(871), Some(5), "the 503 was not applied");
    store::delete_work(&w.db, a).unwrap();
    w.fake.add_show(872, vec![(1, weekly("2020-01-06", 12))]);
    let b = w.work(872, 12, "2020-01-06");
    w.map(b, 872, 1, 1);
    sync::record_progress(&w.db, b, 1, 93.0).unwrap();
    rate(&w.db, b, Some(6));
    try_sync(&w.db, &w.trakt, b);
    assert_eq!(w.fake.plays(872, 1, 1).len(), 1, "B's requests were answered");
    release_show(&w.db, 871);
    assert_eq!(store::show_origin(&w.db, OWNER, 871).unwrap(), ShowOrigin::Unknown, "released: the 5 was never A's confirmed origin");
    let a2 = w.work(871, 12, "2019-01-06"); // the owner adds A back
    w.map(a2, 871, 1, 1);
    next_round_restores_7(&w, &w.db, a2, 871);
}

// ------------------------------------------------------------------ H3

/// H3: window one still lists A's show-rating hold. Window two releases A,
/// then sends B's first overwrite 7 → 9: Trakt stores it, the reply is lost,
/// B is held. Window one presses its stale button: it must be refused, and
/// B's hold and staged 7 must stay.
#[test]
fn h3_a_stale_window_cannot_release_another_shows_hold() {
    let (w, a) = show_rated_5(881, 1);
    rated_show(&w, 882, 1, Some(7));
    let b = w.work(882, 12, "2019-01-06");
    w.map(b, 882, 1, 1);
    rate(&w.db, a, Some(8));
    try_sync(&w.db, &on_show_rating(&w, 8, Act::Fail(503)), a);
    let stale = show_hold(&w.db, 881).expect("A is held").id; // what window one shows
    let two = w.other();
    gate::release_hold(&two, stale).unwrap();
    rate(&two, b, Some(9));
    try_sync(&two, &on_show_rating(&w, 9, Act::LoseReply), b);
    assert_eq!(w.fake.show_rating(882), Some(9), "Trakt stored B's overwrite");
    assert!(show_hold(&w.db, 882).is_some(), "B is held");
    assert!(gate::release_hold(&w.db, stale).is_err(), "window one's hold is gone: the stale button must be refused");
    assert!(show_hold(&w.db, 882).is_some(), "B's hold stays");
    assert_eq!(store::show_origin(&w.db, OWNER, 882).unwrap(), ShowOrigin::Value(7), "B's staged 7 stays");
    let _ = sync::prepare_plan(&w.db, &w.trakt, b).unwrap(); // the read-back shows 9
    assert!(show_hold(&w.db, 882).is_none());
    rate(&w.db, b, None);
    try_sync(&w.db, &w.trakt, b);
    assert_eq!(w.fake.show_rating(882), Some(7), "B's origin was kept");
}

// ------------------------------------------------------------------ H4

/// Answers a request, then runs the hook once after the GET of the show
/// ratings (the last read of `trakt_state`): whoever reads through this
/// client holds a read-back taken before the hook ran.
struct AfterShowRatings {
    fake: Arc<Fake>,
    hook: Mutex<Option<Hook>>,
}
impl Http for AfterShowRatings {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        let resp = self.fake.answer(r);
        if r.method == Method::Get && r.url.contains("/sync/ratings/shows") {
            if let Some(h) = self.hook.lock().unwrap().take() {
                h();
            }
        }
        Ok(resp)
    }
}

/// H4: window one's diff reads Trakt (the owner had briefly set the show to
/// 5 on the website). Then, before window one goes on, the owner sets it
/// back to 8 and window two sends the removal of the last season rating and
/// the restore 8 → 5, which gets a 503 (Trakt stays 8). Window one's
/// read-back was taken before that restore was sent: it must not settle it,
/// even though it shows a 5.
#[test]
fn h4_a_read_back_taken_before_a_restore_does_not_settle_it() {
    let (w, work) = show_rated_5(891, 1);
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &w.trakt, work);
    assert_eq!((w.fake.show_rating(891), store::show_origin(&w.db, OWNER, 891).unwrap()), (Some(8), ShowOrigin::Value(5)));
    w.fake.st.lock().unwrap().show_ratings.insert(891, 5); // the owner, on the website, for a moment
    rate(&w.db, work, None);
    let (fake, secrets, path) = (w.fake.clone(), w.secrets.clone(), w.path.clone());
    let window_two: Hook = Box::new(move || {
        fake.st.lock().unwrap().show_ratings.insert(891, 8);
        let db = Db::open(&path).unwrap();
        let t = client(&fake, &secrets, 5, Act::Fail(503));
        try_sync(&db, &t, work);
    });
    let one = Trakt::new(Arc::new(AfterShowRatings { fake: w.fake.clone(), hook: Mutex::new(Some(window_two)) }), w.secrets.clone(), "cid", "").unpaced();
    let _ = sync::prepare_plan(&w.db, &one, work);
    assert_eq!(w.fake.show_rating(891), Some(8), "the restore was not applied");
    assert!(show_hold(&w.db, 891).is_some(), "the restore is still held");
    assert_eq!(store::show_origin(&w.db, OWNER, 891).unwrap(), ShowOrigin::Value(5), "the origin still waits for its restore");
    release_show(&w.db, 891); // the owner checks Trakt: 8
    try_sync(&w.db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(891), Some(5), "offered again and written");
    assert_eq!(store::show_origin(&w.db, OWNER, 891).unwrap(), ShowOrigin::Unknown);
}

// ------------------------------------------------------------------ H5

/// H5: the restore 8 → 5 is answered 201 with a body that cannot be read;
/// Trakt stored nothing. That is no answer: the origin keeps waiting, the
/// read-back does not show 5, the owner releases it, and the restore is
/// offered again.
#[test]
fn h5_an_unreadable_2xx_keeps_the_restore_waiting() {
    let (w, work) = show_rated_5(895, 1);
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &w.trakt, work);
    rate(&w.db, work, None);
    try_sync(&w.db, &on_show_rating(&w, 5, Act::Unreadable201), work);
    assert_eq!(w.fake.show_rating(895), Some(8), "Trakt stored nothing");
    assert!(show_hold(&w.db, 895).is_some(), "held until a read-back or the owner");
    assert_eq!(store::show_origin(&w.db, OWNER, 895).unwrap(), ShowOrigin::Value(5), "the origin is not forgotten on an unreadable answer");
    release_show(&w.db, 895);
    assert_eq!(store::show_origin(&w.db, OWNER, 895).unwrap(), ShowOrigin::Value(5));
    try_sync(&w.db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(895), Some(5));
    assert_eq!(store::show_origin(&w.db, OWNER, 895).unwrap(), ShowOrigin::Unknown);
}

/// H5, the first overwrite: 5 → 8 answered 201 with an unreadable body,
/// Trakt stored nothing. The staged 5 is not confirmed by it; the owner's
/// release withdraws it.
#[test]
fn h5_an_unreadable_2xx_does_not_confirm_a_first_overwrite() {
    let (w, work) = show_rated_5(896, 1);
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &on_show_rating(&w, 8, Act::Unreadable201), work);
    assert_eq!(w.fake.show_rating(896), Some(5), "Trakt stored nothing");
    release_show(&w.db, 896);
    assert_eq!(store::show_origin(&w.db, OWNER, 896).unwrap(), ShowOrigin::Unknown, "released: withdrawn");
    next_round_restores_7(&w, &w.db, work, 896);
}
