//! Review round 6 (`phase1-verify3-0bdc29e.md`): the show-rating origin.
//! One fixed test per finding (H1, H5, new High 1–3). Each test uses only
//! APIs that also exist at 0bdc29e, so the same file shows which fail there
//! (docs/fix-round3.md §12). The model checker that looks for the next
//! counterexample is `origin_model.rs`.

mod common;

use anime_core::db::Db;
use anime_core::http::{json_response, Http, Method, Recorder, Request, Response};
use anime_core::model::{EpisodeEvent, Kind, ShowOrigin, TraktState, WriteOp};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::{Trakt, TOKEN_KEY};
use anime_core::{gate, store};
use common::*;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

// ------------------------------------------------------------------ helpers

/// What happens to the first POST that sets (or removes, `value` None) the
/// show rating.
#[derive(Clone, Copy)]
enum Act {
    /// Trakt answers this status and stores nothing
    Fail(u16),
    /// Trakt stores nothing and answers this status and body
    Body(u16, &'static str),
}

struct OnShowRating {
    fake: Arc<Fake>,
    value: Option<u64>,
    act: Act,
    once: AtomicBool,
}

impl Http for OnShowRating {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        let body = r.body.clone().unwrap_or_default();
        let show_level = r.method == Method::Post && body["shows"][0].get("seasons").is_none() && body["shows"].is_array();
        let hit = show_level
            && match self.value {
                Some(v) => r.url.ends_with("/sync/ratings") && body["shows"][0]["rating"].as_u64() == Some(v),
                None => r.url.ends_with("/sync/ratings/remove"),
            }
            && self.once.swap(false, Ordering::SeqCst);
        if !hit {
            return Ok(self.fake.answer(r));
        }
        match self.act {
            Act::Fail(code) => Ok(json_response(code, json!({"error": "fake"}))),
            Act::Body(code, b) => Ok(Response { status: code, headers: vec![], body: b.into() }),
        }
    }
}

fn on_show_rating(w: &World, value: u64, act: Act) -> Trakt {
    Trakt::new(Arc::new(OnShowRating { fake: w.fake.clone(), value: Some(value), act, once: AtomicBool::new(true) }), w.secrets.clone(), "cid", "").unpaced()
}

fn try_sync(db: &Db, t: &Trakt, work: i64) {
    if let Prepared::Plan { plan } = sync::prepare_plan(db, t, work).unwrap() {
        let _ = gate::confirm_live(db, t, plan.id, &plan.hash);
    }
}

fn show_hold(db: &Db, show: u64) -> Option<store::Hold> {
    store::holds(db).unwrap().into_iter().find(|h| h.item == "rating:show" && h.trakt_id == show)
}

fn release_show(db: &Db, show: u64) {
    let h = show_hold(db, show).unwrap_or_else(|| panic!("show {show} has a show-rating hold"));
    gate::release_hold(db, h.id).unwrap();
}

/// Every show-level rating the app sent (value; None = removed).
fn show_rating_writes(w: &World, show: u64) -> Vec<Option<u64>> {
    w.posts()
        .iter()
        .filter_map(|r| {
            let b = r.body.as_ref()?;
            let s = &b["shows"][0];
            (s["ids"]["trakt"].as_u64() == Some(show) && s.get("seasons").is_none()).then(|| if r.url.ends_with("/remove") { None } else { s["rating"].as_u64() })
        })
        .collect()
}

fn show_rated_5(id: u64, seasons: u32) -> (World, i64) {
    let w = world();
    rated_show(&w, id, seasons, Some(5));
    let work = w.work(id as i64, 12, "2019-01-06");
    w.map(work, id, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    (w, work)
}

/// The next round after an origin was withdrawn: the owner sets 7 on the
/// website, rates S1 9 in the app (the app's first real overwrite), then
/// removes it. The restore must put back 7.
fn next_round_restores_7(w: &World, work: i64, show: u64) {
    w.fake.st.lock().unwrap().show_ratings.insert(show, 7);
    rate(&w.db, work, Some(9));
    try_sync(&w.db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(show), Some(9), "this round's first overwrite");
    rate(&w.db, work, None);
    try_sync(&w.db, &w.trakt, work);
    assert_eq!(w.fake.show_rating(show), Some(7), "7 was there right before this round's first overwrite");
}

/// A database of this version with `rows` in it (fix 3: there is no older
/// version to upgrade from; a test version's file is moved aside).
fn database_with(rows: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("anime-desktop.sqlite3");
    Db::open(&path).unwrap().conn.execute_batch(rows).unwrap();
    (dir, path)
}

/// The app opens that file and recovers what the last run left
/// (`state.rs` at start-up). Logged in as the owner.
fn started(dir: tempfile::TempDir, path: PathBuf) -> World {
    let db = Db::open(&path).unwrap();
    gate::recover(&db).unwrap();
    let fake = Arc::new(Fake::default());
    fake.st.lock().unwrap().users.insert("AT".into(), (OWNER.into(), "owner".into()));
    let f2 = fake.clone();
    let http = Arc::new(Recorder::new(move |r| f2.answer(r)));
    let net = Arc::new(Net { rec: http.clone(), lose: Mutex::new(vec![]) });
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(TOKEN_KEY, &token("AT")).unwrap();
    let trakt = Trakt::new(net.clone(), secrets.clone(), "cid", "").unpaced();
    World { dir, path, db, http, net, fake, secrets, trakt }
}

fn ev(e: EpisodeEvent) -> String {
    store::event_to_str(&e).replace('\'', "''")
}

/// Logged in as the owner, live writing and the show rating on, work 1
/// mapped to S1 of `show`, with these in-app ratings in order.
fn old_base(show: u64, ratings: &[u8]) -> String {
    let mut s = format!(
        "INSERT INTO settings(key, value) VALUES ('trakt_account_id', '{OWNER}'), ('trakt_account_name', 'owner'),
             ('trakt_live_write', 'true'), ('trakt_write_show_rating', 'true');
         INSERT INTO works(id, bgm_id, name, air_date, platform, eps, added_at, updated_at)
             VALUES (1, {show}, '作品{show}', '2019-01-06', 'TV', 12, '2026-11-20T10:00:00Z', '2026-11-20T10:00:00Z');
         INSERT INTO mappings(work_id, status, kind, trakt_id, trakt_title, season, episode_start, source, updated_at)
             VALUES (1, 'manual', 'show', {show}, 'show {show}', 1, 1, 'manual', '2026-11-20T10:00:00Z');"
    );
    for (i, r) in ratings.iter().enumerate() {
        s += &format!("INSERT INTO events(work_id, ep, event, at) VALUES (1, 1, '{}', '2026-11-2{}T10:00:00Z');", ev(EpisodeEvent::Rate(*r)), i);
    }
    s
}

// ------------------------------------------------------------------ H1

// ------------------------------------------------------------------ H5

/// H5: the restore 8 → 5 was not applied, and the 201 that came back does
/// not count the show: a count that is not a number, or 0 with nothing
/// listed as not found. Only a reply that counts this one show as taken
/// says the request was applied; these say nothing. The origin keeps
/// waiting (還原中), the read-back still shows 8, the owner releases it and
/// the restore is offered again.
#[test]
fn h5_a_2xx_whose_count_does_not_show_the_write_keeps_the_restore_waiting() {
    // the restore of 5 is a set (`added`), not a removal
    for (i, body) in [r#"{"added":{"shows":"?"},"not_found":{"shows":[]}}"#, r#"{"added":{"shows":0},"not_found":{"shows":[]}}"#].into_iter().enumerate() {
        let show = 951 + i as u64;
        let (w, work) = show_rated_5(show, 1);
        rate(&w.db, work, Some(8));
        try_sync(&w.db, &w.trakt, work);
        assert_eq!((w.fake.show_rating(show), store::show_origin(&w.db, OWNER, show).unwrap()), (Some(8), ShowOrigin::Value(5)));
        rate(&w.db, work, None);
        let t = on_show_rating(&w, 5, Act::Body(201, body));
        try_sync(&w.db, &t, work);
        assert_eq!(w.fake.show_rating(show), Some(8), "Trakt stored nothing");
        assert!(show_hold(&w.db, show).is_some(), "case {i}: held until a read-back or the owner");
        assert_eq!(store::show_origin(&w.db, OWNER, show).unwrap(), ShowOrigin::Value(5), "case {i}: the origin is not forgotten");
        release_show(&w.db, show);
        try_sync(&w.db, &w.trakt, work);
        assert_eq!(w.fake.show_rating(show), Some(5), "case {i}: offered again and written");
        assert_eq!(store::show_origin(&w.db, OWNER, show).unwrap(), ShowOrigin::Unknown);
    }
}

/// H5, the first overwrite 5 → 8: not applied, answered 201 with a count of
/// 0 and nothing under `not_found`. That does not confirm the staged 5; the
/// owner's release withdraws it, and the next round records afresh.
#[test]
fn h5_a_2xx_that_counts_nothing_does_not_confirm_a_first_overwrite() {
    let (w, work) = show_rated_5(953, 1);
    rate(&w.db, work, Some(8));
    let t = on_show_rating(&w, 8, Act::Body(201, r#"{"added":{"movies":0,"shows":0,"seasons":0,"episodes":0},"not_found":{"movies":[],"shows":[],"seasons":[],"episodes":[]}}"#));
    try_sync(&w.db, &t, work);
    assert_eq!(w.fake.show_rating(953), Some(5), "Trakt stored nothing");
    release_show(&w.db, 953);
    assert_eq!(store::show_origin(&w.db, OWNER, 953).unwrap(), ShowOrigin::Unknown, "released: withdrawn");
    next_round_restores_7(&w, work, 953);
}

// ------------------------------------------------------------------ new High 1

// ------------------------------------------------------------------ new High 2

/// An origin 5 of this account already 無法核實 (as `origin::repair` leaves
/// one whose request can never be settled).
fn unverified_5(show: u64) -> World {
    let (dir, path) = database_with(&format!(
        "{}INSERT INTO show_origins(account_id, show_id, state, value, recorded_at) VALUES ('{OWNER}', {show}, 'unverified', 5, '2026-11-21T10:00:02Z');",
        old_base(show, &[])
    ));
    let w = started(dir, path);
    rated_show(&w, show, 1, Some(7));
    w
}

/// New High 2: the app's next overwrite 7 → 9 is refused (422), or gets a
/// 503 that the owner checks and releases. Trakt was never overwritten by
/// it: the 無法核實 5 the owner is meant to check must still be there.
#[test]
fn new_high_2_an_overwrite_that_did_not_happen_keeps_the_unverified_origin() {
    for (show, act) in [(971, Act::Fail(422)), (972, Act::Fail(503))] {
        let w = unverified_5(show);
        rate(&w.db, 1, Some(9));
        try_sync(&w.db, &on_show_rating(&w, 9, act), 1);
        assert_eq!(w.fake.show_rating(show), Some(7), "show {show}: not applied");
        if show_hold(&w.db, show).is_some() {
            release_show(&w.db, show);
        }
        assert_eq!(store::show_origin(&w.db, OWNER, show).unwrap(), ShowOrigin::Unverified(Some(5)), "show {show}: the 5 is kept");
    }
}

/// New High 2, the other half: even an overwrite that was applied does not
/// replace the 無法核實 5 with what Trakt had before it (7 may be the app's
/// own earlier write, new High 1). The 5 stays until the owner acts.
#[test]
fn new_high_2_an_applied_overwrite_does_not_replace_the_unverified_origin() {
    let w = unverified_5(973);
    rate(&w.db, 1, Some(9));
    try_sync(&w.db, &w.trakt, 1);
    assert_eq!(w.fake.show_rating(973), Some(9));
    assert_eq!(store::show_origin(&w.db, OWNER, 973).unwrap(), ShowOrigin::Unverified(Some(5)));
    rate(&w.db, 1, None);
    try_sync(&w.db, &w.trakt, 1);
    assert_eq!(w.fake.show_rating(973), Some(9), "not restored automatically");
    assert!(!show_rating_writes(&w, 973).contains(&Some(7)));
}

// ------------------------------------------------------------------ new High 3

/// New High 3, as the report ran it. The origin 5 is confirmed and Trakt's
/// show rating is the app's mean 8. Both seasons were rated 8 by the app and
/// both removals are held (S2's hold is the older one); on Trakt both are
/// gone. Window A previews S1's work with a read that still shows S2 = 8;
/// window B previews the same work with a newer read that shows neither.
/// Both took their `before_read` while both holds were there.
///
/// 1. B settles S2 (the show rating now owes the mean, R5) and pauses
///    between its two hold transactions;
/// 2. A settles S1, and since its old read shows S2 = 8 with the show at 8,
///    concludes the debt is paid;
/// 3. B goes on: S1 is gone.
///
/// The work B added after A's read (S2 is gone, so the show rating owes the
/// restore) must survive: the next preview offers the restore of 5.
#[test]
fn new_high_3_an_older_read_back_cannot_end_the_work_a_newer_one_added() {
    let (w, a) = show_rated_5(981, 2);
    let b = w.work(982, 12, "2020-01-06");
    w.map(b, 981, 2, 1);
    rate(&w.db, a, Some(8));
    try_sync(&w.db, &w.trakt, a);
    rate(&w.db, b, Some(8));
    try_sync(&w.db, &w.trakt, b);
    assert_eq!(w.fake.show_rating(981), Some(8));
    assert_eq!(store::show_origin(&w.db, OWNER, 981).unwrap(), ShowOrigin::Value(5));
    // both removals were sent; their results were not read back yet
    rate(&w.db, a, None);
    rate(&w.db, b, None);
    let t_show = anime_core::trakt::write::Target { kind: Kind::Show, trakt_id: 981, title: "show 981".into() };
    use anime_core::model::Atom;
    store::add_hold(&w.db, OWNER, &t_show, &Atom::RemoveSeasonRating { season: 2 }, "unknown", 90, b, "r-s2").unwrap();
    store::add_hold(&w.db, OWNER, &t_show, &Atom::RemoveSeasonRating { season: 1 }, "sent", 91, a, "r-s1").unwrap();
    {
        let mut st = w.fake.st.lock().unwrap();
        st.season_ratings.remove(&(981, 1));
        st.season_ratings.remove(&(981, 2));
    }
    let row = store::mapping(&w.db, a).unwrap().unwrap();
    let m = store::model_mapping(&store::work(&w.db, a).unwrap(), &row).unwrap();
    let before_a = store::before_read(&w.db, OWNER, Kind::Show, 981).unwrap();
    let mut before_b = store::before_read(&w.db, OWNER, Kind::Show, 981).unwrap();
    assert_eq!(before_a.holds.len(), 2);
    let read_a = TraktState { show_rating: Some(8), rating: None, other_season_ratings: [(2, 8)].into(), ..Default::default() };
    let read_b = TraktState { show_rating: Some(8), rating: None, ..Default::default() };
    // 1. B settles S2 only, then pauses
    let all_b = std::mem::take(&mut before_b.holds);
    before_b.holds = all_b.iter().filter(|h| h.item == "rating:2").cloned().collect();
    assert_eq!(store::resolve_holds(&w.db, OWNER, &m, &read_b, &before_b).unwrap(), 1);
    // 2. A, with its older read
    let _ = sync::plan_for(&w.db, OWNER, a, &m, &read_a, &before_a).unwrap();
    // 3. B goes on with S1
    before_b.holds = all_b.iter().filter(|h| h.item == "rating:1").cloned().collect();
    let plan_b = sync::plan_for(&w.db, OWNER, a, &m, &read_b, &before_b).unwrap();
    assert!(plan_b.ops.contains(&WriteOp::SetShowRating { value: 5 }), "B's own plan offers the restore: {plan_b:?}");
    // any later preview still knows the show rating owes the restore
    match sync::prepare_plan(&w.db, &w.trakt, a).unwrap() {
        Prepared::Plan { plan } => assert!(plan.ops.contains(&WriteOp::SetShowRating { value: 5 }), "{:?}", plan.ops),
        other => panic!("the restore of 5 must still be offered, got {other:?}"),
    }
    try_sync(&w.db, &w.trakt, a);
    assert_eq!(w.fake.show_rating(981), Some(5));
}

// ------------------------------------------------------------------ found by the model checker

/// Found by `origin_model.rs` (not in the report). S2's rating 8 is
/// written and read back, so the show rating owes the mean (R5); the
/// show-rating request is refused (422), Trakt keeps 5. Then the owner
/// previews S1's work. S1 is still airing, so the planner does not rate it
/// and skips R5 — and at 0bdc29e that empty plan ended the debt: S2's mean
/// was never written. The debt ends only when the read shows R5 is done.
#[test]
fn model_a_preview_of_a_unit_the_planner_does_not_rate_keeps_the_debt() {
    let w = world();
    let fake = &w.fake;
    let premiere = (chrono::Utc::now().date_naive() - chrono::Duration::weeks(4)).to_string();
    fake.add_show(991, vec![(1, weekly(&premiere, 12)), (2, weekly("2020-01-06", 12))]);
    fake.st.lock().unwrap().show_ratings.insert(991, 5);
    let s1 = w.work(9911, 12, &premiere);
    w.map(s1, 991, 1, 1);
    let s2 = w.work(9912, 12, "2020-01-06");
    w.map(s2, 991, 2, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, s2, Some(8));
    try_sync(&w.db, &on_show_rating(&w, 8, Act::Fail(422)), s2);
    assert_eq!((fake.season_rating(991, 2), fake.show_rating(991)), (Some(8), Some(5)), "S2 written, the mean refused");
    assert!(store::show_rating_owed(&w.db, OWNER, 991).unwrap());
    // S1's work: still airing, nothing to write
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, s1).unwrap(), Prepared::NothingToWrite { .. }));
    assert!(store::show_rating_owed(&w.db, OWNER, 991).unwrap(), "S1's empty plan says nothing about the show rating");
    match sync::prepare_plan(&w.db, &w.trakt, s2).unwrap() {
        Prepared::Plan { plan } => assert!(plan.ops.contains(&WriteOp::SetShowRating { value: 8 }), "{:?}", plan.ops),
        other => panic!("the mean is still owed, got {other:?}"),
    }
    try_sync(&w.db, &w.trakt, s2);
    assert_eq!(fake.show_rating(991), Some(8));
    let _ = sync::prepare_plan(&w.db, &w.trakt, s1).unwrap(); // a later read shows it
    assert!(!store::show_rating_owed(&w.db, OWNER, 991).unwrap(), "paid");
}

/// Found by `origin_model.rs` (read-back interleavings). The origin 5 is
/// confirmed, S1 8 and S2 9 are on Trakt with the show at their mean 9.
/// Both are removed in the app; both removals get a 503 and are held. The
/// owner removes S1 on the website; a preview reads Trakt (S1 gone, S2
/// still 9, show 9 — the mean of what is left) and, at 0bdc29e and a176fcb,
/// ends the debt although S2's removal is still held. Then the owner
/// removes S2 on the website too and releases its hold: nothing reads back
/// a change of the app any more, so the restore of 5 would never come.
/// While a rating of the show is held, the debt stays.
#[test]
fn model_a_debt_stays_while_a_season_rating_is_held() {
    let (w, a) = show_rated_5(992, 2);
    let b = w.work(9922, 12, "2020-01-06");
    w.map(b, 992, 2, 1);
    rate(&w.db, a, Some(8));
    try_sync(&w.db, &w.trakt, a);
    rate(&w.db, b, Some(9));
    try_sync(&w.db, &w.trakt, b);
    assert_eq!((w.fake.show_rating(992), store::show_origin(&w.db, OWNER, 992).unwrap()), (Some(9), ShowOrigin::Value(5)));
    rate(&w.db, a, None);
    rate(&w.db, b, None);
    for work in [a, b] {
        w.fake.st.lock().unwrap().post_answers.push((503, None)); // the removal is not taken
        try_sync(&w.db, &w.trakt, work);
    }
    assert_eq!(store::holds(&w.db).unwrap().len(), 2, "both removals are held");
    w.fake.st.lock().unwrap().season_ratings.remove(&(992, 1)); // the owner, on the website
    let _ = sync::prepare_plan(&w.db, &w.trakt, a).unwrap(); // reads S1 gone, S2 9, show 9
    assert!(store::show_rating_owed(&w.db, OWNER, 992).unwrap(), "S2's removal is still held: the debt stays");
    w.fake.st.lock().unwrap().season_ratings.remove(&(992, 2)); // the owner again
    let held = store::holds(&w.db).unwrap().into_iter().find(|h| h.item == "rating:2").expect("S2 is held");
    gate::release_hold(&w.db, held.id).unwrap(); // not on Trakt: released
    match sync::prepare_plan(&w.db, &w.trakt, a).unwrap() {
        Prepared::Plan { plan } => assert!(plan.ops.contains(&WriteOp::SetShowRating { value: 5 }), "{:?}", plan.ops),
        other => panic!("every season rating is gone: the restore of 5 is owed, got {other:?}"),
    }
    try_sync(&w.db, &w.trakt, a);
    assert_eq!(w.fake.show_rating(992), Some(5));
}
