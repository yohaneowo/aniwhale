//! Review round 4 (`phase1-verify-230cae4.md`, "本次改動引入的 High"): the
//! show-rating origin. The two new Highs (h4_1, h4_2) and the paths that end
//! a show-rating hold — a read-back, the owner's "重新開放寫入", the
//! reconcile after a restart — each settle the origin the hold waits on
//! (`anime_core::origin`, docs/fix-round3.md §10). Every test uses only APIs
//! that also exist at 230cae4, so the same file shows which fail there.

mod common;

use anime_core::db::Db;
use anime_core::http::{json_response, Http, Method, Request, Response};
use anime_core::model::ShowOrigin;
use anime_core::sync::{self, Prepared};
use anime_core::trakt::Trakt;
use anime_core::{gate, store};
use common::*;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// What happens to the first POST that sets the show rating to the value.
#[derive(Clone, Copy)]
enum Act {
    /// Trakt answers this status and stores nothing
    Fail(u16),
    /// Trakt stores it, then the reply is lost
    LoseReply,
    /// Trakt stores it and answers; right after, the owner rates
    /// (season, value) of the same show in another Trakt client
    ThenRateSeason(u32, u8),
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
            Act::ThenRateSeason(season, v) => {
                let resp = self.fake.answer(r);
                let show = body["shows"][0]["ids"]["trakt"].as_u64().unwrap();
                self.fake.st.lock().unwrap().season_ratings.insert((show, season), v);
                Ok(resp)
            }
        }
    }
}

fn on_show_rating(w: &World, value: u64, act: Act) -> Trakt {
    Trakt::new(Arc::new(OnShowRating { fake: w.fake.clone(), value, act, once: AtomicBool::new(true) }), w.secrets.clone(), "cid", "").unpaced()
}

/// Prepare and live-confirm whatever the work needs now, if anything.
fn try_sync(db: &Db, t: &Trakt, work: i64) {
    if let Prepared::Plan { plan } = sync::prepare_plan(db, t, work).unwrap() {
        let _ = confirm_live(db, t, &plan);
    }
}

fn show_hold(db: &Db) -> Option<store::Hold> {
    store::holds(db).unwrap().into_iter().find(|h| h.item == "rating:show")
}

/// The owner checked Trakt, found the show rating is not there, and pressed
/// "重新開放寫入" on it (if it is on the list).
fn release_show(db: &Db) {
    if let Some(h) = show_hold(db) {
        gate::release_hold(db, h.id).unwrap();
    }
}

/// A one-season show rated 5 on Trakt, mapped and with both writes on.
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

// ------------------------------------------------------------------ new High 1

/// New High 1: the first overwrite 5 → 8 gets a 503 and Trakt did not apply
/// it. The owner checks Trakt, presses "重新開放寫入", then sets 7 on the
/// website. The staged 5 was never overwritten by the app: it must go with
/// the hold, so the real first overwrite records 7 and the restore puts 7
/// back.
#[test]
fn h4_1_a_5xx_first_overwrite_released_by_the_owner_leaves_no_origin() {
    let (w, work) = show_rated_5(801, 1);
    let t = on_show_rating(&w, 8, Act::Fail(503));
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &t, work);
    assert_eq!((w.fake.season_rating(801, 1), w.fake.show_rating(801)), (Some(8), Some(5)), "the 503 was not applied");
    assert_eq!(show_hold(&w.db).map(|h| h.state).as_deref(), Some("unknown"), "a 5xx is no answer (3H2)");
    release_show(&w.db);
    assert_eq!(store::show_origin(&w.db, OWNER, 801).unwrap(), ShowOrigin::Unknown, "released: the overwrite did not happen, nothing to restore");
    next_round_restores_7(&w, &w.db, work, 801);
}

// ------------------------------------------------------------------ new High 2

/// New High 2: the restore 8 → 5 is answered 201. Before the read-back the
/// owner rates S2 in another Trakt client, so the read-back shows a season
/// rating. The restore still did its job: the origin goes, whatever else
/// the read-back shows.
#[test]
fn h4_2_a_restore_read_back_with_a_new_season_rating_forgets_the_origin() {
    let (w, work) = show_rated_5(802, 2);
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(802), Some(8));
    let t = on_show_rating(&w, 5, Act::ThenRateSeason(2, 6));
    rate(&w.db, work, None);
    try_sync(&w.db, &t, work);
    assert_eq!(w.fake.show_rating(802), Some(5), "Trakt stored the restore");
    assert!(show_hold(&w.db).is_none(), "the read-back showed the restore");
    assert_eq!(store::show_origin(&w.db, OWNER, 802).unwrap(), ShowOrigin::Unknown, "restored: no origin left");
    w.fake.st.lock().unwrap().season_ratings.remove(&(802, 2)); // the owner takes S2 back on the website
    next_round_restores_7(&w, &w.db, work, 802);
}

/// New High 2, second route: the restore was answered 201 but the app could
/// not write down that the origin is done (SQLite refused, or the app died
/// between two writes). The hold must not end without the origin: both stay
/// until a read-back shows the restore, then both go in one transaction.
#[test]
fn h4_2_a_restore_whose_origin_could_not_be_forgotten_keeps_its_hold() {
    let (w, work) = show_rated_5(803, 1);
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &w.trakt, work);
    rate(&w.db, work, None);
    let p = prepare(&w.db, &w.trakt, work);
    w.db.conn
        .execute_batch("CREATE TEMP TRIGGER keep_origin BEFORE DELETE ON main.show_origins BEGIN SELECT RAISE(FAIL, 'injected'); END;")
        .unwrap();
    let _ = confirm_live(&w.db, &w.trakt, &p);
    w.db.conn.execute_batch("DROP TRIGGER keep_origin;").unwrap();
    assert_eq!(w.fake.show_rating(803), Some(5), "Trakt stored the restore");
    assert!(!gate::sending(&w.db).unwrap());
    let _ = sync::prepare_plan(&w.db, &w.trakt, work).unwrap(); // the next diff reads Trakt back
    assert!(show_hold(&w.db).is_none());
    assert_eq!(store::show_origin(&w.db, OWNER, 803).unwrap(), ShowOrigin::Unknown, "the read-back ended the hold and the origin together");
    next_round_restores_7(&w, &w.db, work, 803);
}

// ------------------------------------------------------------------ every way a show-rating hold ends

/// The verify report's 3H3 remainder: a refused first overwrite closed its
/// journal entry, then failed to withdraw the staged 5. Closing the entry
/// and withdrawing are one transaction now: the failure leaves the request
/// unanswered (held), and the owner's release withdraws the 5.
#[test]
fn h4_s_a_refused_first_overwrite_is_withdrawn_with_its_journal_entry() {
    let (w, work) = show_rated_5(804, 1);
    let t = on_show_rating(&w, 8, Act::Fail(422));
    rate(&w.db, work, Some(8));
    let p = prepare(&w.db, &t, work);
    w.db.conn
        .execute_batch("CREATE TEMP TRIGGER keep_origin BEFORE DELETE ON main.show_origins BEGIN SELECT RAISE(FAIL, 'injected'); END;")
        .unwrap();
    let _ = confirm_live(&w.db, &t, &p);
    w.db.conn.execute_batch("DROP TRIGGER keep_origin;").unwrap();
    assert_eq!(w.fake.show_rating(804), Some(5), "Trakt refused it");
    release_show(&w.db);
    next_round_restores_7(&w, &w.db, work, 804);
}

/// The reconcile after a restart: the app died while the first overwrite
/// (not applied by Trakt) was out, before it could write down any answer.
/// At the next start the request is held with its staged origin; the
/// owner's release withdraws both.
#[test]
fn h4_s_a_first_overwrite_cut_by_a_crash_is_settled_after_the_restart() {
    let (w, work) = show_rated_5(805, 1);
    let t = on_show_rating(&w, 8, Act::Fail(503));
    rate(&w.db, work, Some(8));
    let p = prepare(&w.db, &t, work);
    // nothing about this request can be written down any more: as if the app died
    w.db.conn
        .execute_batch(
            "CREATE TEMP TRIGGER dies BEFORE UPDATE OF outcome ON main.write_log
             WHEN NEW.path = '/sync/ratings' AND NEW.body_json NOT LIKE '%seasons%'
             BEGIN SELECT RAISE(FAIL, 'injected'); END;",
        )
        .unwrap();
    assert!(confirm_live(&w.db, &t, &p).is_err());
    // the next start: a new connection, recovery first (state.rs)
    let db = Db::open(&w.path).unwrap();
    gate::recover(&db).unwrap();
    assert_eq!(show_hold(&db).map(|h| h.state).as_deref(), Some("unknown"), "the unanswered request is held");
    release_show(&db);
    assert_eq!(store::show_origin(&db, OWNER, 805).unwrap(), ShowOrigin::Unknown);
    next_round_restores_7(&w, &db, work, 805);
}

/// A first overwrite whose reply was lost; Trakt stored it. A later
/// read-back shows 8: the staged 5 is confirmed, and the restore puts 5 back.
#[test]
fn h4_s_an_unanswered_first_overwrite_shown_by_a_read_back_is_confirmed() {
    let (w, work) = show_rated_5(806, 1);
    let t = on_show_rating(&w, 8, Act::LoseReply);
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &t, work);
    assert_eq!(w.fake.show_rating(806), Some(8), "Trakt stored it");
    assert_eq!(show_hold(&w.db).map(|h| h.state).as_deref(), Some("unknown"));
    let _ = sync::prepare_plan(&w.db, &w.trakt, work).unwrap(); // the read-back
    assert!(show_hold(&w.db).is_none());
    assert_eq!(store::show_origin(&w.db, OWNER, 806).unwrap(), ShowOrigin::Value(5));
    rate(&w.db, work, None);
    try_sync(&w.db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(806), Some(5));
    assert_eq!(store::show_origin(&w.db, OWNER, 806).unwrap(), ShowOrigin::Unknown);
}

/// A restore that got a 503 (Trakt did not apply it). The owner releases it:
/// the restore did not happen, the origin stays, and the restore is offered
/// again and goes through.
#[test]
fn h4_s_an_unanswered_restore_released_by_the_owner_keeps_the_origin() {
    let (w, work) = show_rated_5(807, 1);
    rate(&w.db, work, Some(8));
    try_sync(&w.db, &w.trakt, work);
    let t = on_show_rating(&w, 5, Act::Fail(503));
    rate(&w.db, work, None);
    try_sync(&w.db, &t, work);
    assert_eq!(w.fake.show_rating(807), Some(8), "the 503 was not applied");
    assert_eq!(show_hold(&w.db).map(|h| h.state).as_deref(), Some("unknown"));
    release_show(&w.db);
    assert_eq!(store::show_origin(&w.db, OWNER, 807).unwrap(), ShowOrigin::Value(5), "not restored: kept");
    try_sync(&w.db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(807), Some(5));
    assert_eq!(store::show_origin(&w.db, OWNER, 807).unwrap(), ShowOrigin::Unknown);
}
