//! Review round 3 (`phase1-review3-2c89a24.md`): one test per High (3H1–3H8)
//! plus the Medium that loses a resume point (3M1). Every test uses only
//! APIs that also exist at 2c89a24, so the same file proves the failure
//! there (docs/fix-round3.md §3).

mod common;

use anime_core::http::{json_response, Http, Method, Request, Response};
use anime_core::mapping::{self, Candidate, DateVerdict, MatchLog, Subject, TableHint};
use anime_core::model::{Atom, EpisodeEvent, Kind, MapStatus, ShowOrigin};
use anime_core::player::Progress;
use anime_core::sync::{self, Prepared};
use anime_core::trakt::Trakt;
use anime_core::{gate, library, store};
use common::*;
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Prepare and live-confirm whatever the work needs now, if anything.
fn try_sync(w: &World, t: &Trakt, work: i64) {
    if let Prepared::Plan { plan } = sync::prepare_plan(&w.db, t, work).unwrap() {
        let _ = confirm_live(&w.db, t, &plan);
    }
}

/// Another local entry of the same Trakt episode, watched on another day.
fn same_episode_elsewhere(w: &World, bgm: i64, show: u64) -> i64 {
    let another = w.work(bgm, 12, "2020-01-06");
    w.map(another, show, 1, 1);
    store::add_event(&w.db, another, 1, EpisodeEvent::MarkWatched, Some("2020-10-21T10:00:00Z".into())).unwrap();
    another
}

fn held(w: &World, item: &str) -> Option<store::Hold> {
    store::holds(&w.db).unwrap().into_iter().find(|h| h.item == item)
}

// ------------------------------------------------------------------ 3H1

/// 3H1: Trakt stored S1E1 and answered; the hold could not be written right
/// after (SQLite failure, or the app died in between). The journal must not
/// be closed without it: the item is held and no second play is sent.
#[test]
fn h3_1_a_reply_whose_hold_was_not_saved_is_still_held() {
    let (w, work) = one_episode_world(701);
    live_on(&w.db);
    w.fake.st.lock().unwrap().reads_lag = true;
    let p = prepare(&w.db, &w.trakt, work);
    w.db.conn
        .execute_batch("CREATE TEMP TRIGGER inject_hold_failure BEFORE INSERT ON main.holds BEGIN SELECT RAISE(FAIL, 'injected'); END;")
        .unwrap();
    assert!(confirm_live(&w.db, &w.trakt, &p).is_err());
    assert_eq!(w.fake.plays(701, 1, 1).len(), 1, "Trakt stored the play");
    w.db.conn.execute_batch("DROP TRIGGER inject_hold_failure;").unwrap();
    // the next command (or the next start) sees what is left and recovers it
    assert!(!gate::sending(&w.db).unwrap());
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "interrupted");
    assert!(held(&w, "history:1:1").is_some(), "S1E1 is held: {:?}", store::holds(&w.db).unwrap());
    let another = same_episode_elsewhere(&w, 70001, 701);
    try_sync(&w, &w.trakt, another);
    assert_eq!(w.fake.plays(701, 1, 1).len(), 1, "no second play with another date: {:?}", w.fake.plays(701, 1, 1));
}

/// 3H1: an unanswered request journalled by the previous version (no items,
/// no account stored) is held from its request body until the owner looks.
#[test]
fn h3_1_an_unanswered_request_of_an_older_version_is_held_from_its_body() {
    let (w, work) = one_episode_world(713);
    let p = prepare(&w.db, &w.trakt, work);
    store::claim_plan(&w.db, p.id).unwrap();
    let body = json!({"shows": [{"ids": {"trakt": 713}, "seasons": [{"number": 1, "episodes": [{"number": 1, "watched_at": "2020-01-06T10:00:00Z"}]}]}]});
    let a = Atom::HistoryEpisode { season: 1, episode: 1, watched_at: Some("2020-01-06T10:00:00Z".into()) };
    let id = store::journal_begin(&w.db, p.id, "/sync/history", &body, &[a]).unwrap();
    // what a version-2 database looks like after the upgrade
    w.db.conn.execute("UPDATE write_log SET atoms_json = NULL WHERE id = ?1", [id]).unwrap();
    w.db.conn.execute("UPDATE write_plans SET account_id = NULL WHERE id = ?1", [p.id]).unwrap();
    assert_eq!(gate::recover(&w.db).unwrap(), 1);
    let h = held(&w, "history:1:1").unwrap_or_else(|| panic!("S1E1 is held: {:?}", store::holds(&w.db).unwrap()));
    assert_eq!((h.kind, h.trakt_id), (Kind::Show, 713));
    live_on(&w.db);
    let another = same_episode_elsewhere(&w, 71301, 713);
    try_sync(&w, &w.trakt, another);
    assert!(w.fake.plays(713, 1, 1).is_empty(), "nothing is written before the owner looks");
    // the owner checked Trakt: released, it can be written
    gate::release_hold(&w.db, h.id).unwrap();
    try_sync(&w, &w.trakt, another);
    assert_eq!(w.fake.plays(713, 1, 1).len(), 1);
}

// ------------------------------------------------------------------ 3H2

/// Trakt stores the write, then a gateway answers 502.
struct Gateway502 {
    fake: Arc<Fake>,
    first: AtomicBool,
}
impl Http for Gateway502 {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        let response = self.fake.answer(r);
        if r.method == Method::Post && r.url.ends_with("/sync/history") && self.first.swap(false, Ordering::SeqCst) {
            return Ok(json_response(502, json!({})));
        }
        Ok(response)
    }
}

/// 3H2 (simulated): a 502 does not show Trakt did not store the play. It
/// is "unknown": the session stops, S1E1 is held, no second date is sent.
#[test]
fn h3_2_a_gateway_error_after_trakt_stored_the_play_is_held() {
    let (w, work) = one_episode_world(702);
    live_on(&w.db);
    w.fake.st.lock().unwrap().reads_lag = true;
    let t = Trakt::new(Arc::new(Gateway502 { fake: w.fake.clone(), first: AtomicBool::new(true) }), w.secrets.clone(), "cid", "").unpaced();
    let p = prepare(&w.db, &t, work);
    let _ = confirm_live(&w.db, &t, &p);
    assert_eq!(store::write_log(&w.db, Some(p.id)).unwrap()[0].outcome.as_deref(), Some("unknown"));
    assert_eq!(held(&w, "history:1:1").map(|h| h.state).as_deref(), Some("unknown"));
    let another = same_episode_elsewhere(&w, 70002, 702);
    try_sync(&w, &t, another);
    assert_eq!(w.fake.plays(702, 1, 1).len(), 1, "no second play: {:?}", w.fake.plays(702, 1, 1));
}

// ------------------------------------------------------------------ 3H3

/// Answers one show-rating POST (`/sync/ratings` without seasons) of
/// `value` with 201 and the show under `not_found`, storing nothing.
struct RefuseShowRating {
    fake: Arc<Fake>,
    show: u64,
    value: u64,
    once: AtomicBool,
}
impl Http for RefuseShowRating {
    fn send(&self, r: &Request) -> anyhow::Result<Response> {
        let show_rating = r.body.as_ref().and_then(|b| b["shows"][0]["rating"].as_u64());
        if r.method == Method::Post && r.url.ends_with("/sync/ratings") && show_rating == Some(self.value) && self.once.swap(false, Ordering::SeqCst) {
            return Ok(json_response(201, json!({"added": {"shows": 0}, "not_found": {"shows": [{"ids": {"trakt": self.show}}]}})));
        }
        Ok(self.fake.answer(r))
    }
}

fn refusing(w: &World, show: u64, value: u64) -> Trakt {
    Trakt::new(Arc::new(RefuseShowRating { fake: w.fake.clone(), show, value, once: AtomicBool::new(true) }), w.secrets.clone(), "cid", "").unpaced()
}

fn release(w: &World, item: &str) {
    let h = held(w, item).unwrap_or_else(|| panic!("{item} is held: {:?}", store::holds(&w.db).unwrap()));
    gate::release_hold(&w.db, h.id).unwrap();
}

/// 3H3: the first overwrite 5 → 8 was refused (201 + not_found). 5 is no
/// origin: the owner then sets 7 on the website, the app's real first
/// overwrite records 7, and removing the season rating restores 7.
#[test]
fn h3_3_a_refused_first_overwrite_leaves_no_origin() {
    let w = world();
    rated_show(&w, 703, 1, Some(5));
    let work = w.work(703, 12, "2019-01-06");
    w.map(work, 703, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    let t = refusing(&w, 703, 8);
    rate(&w.db, work, Some(8));
    let p = prepare(&w.db, &t, work);
    let _ = confirm_live(&w.db, &t, &p);
    assert_eq!(w.fake.show_rating(703), Some(5), "Trakt refused it");
    release(&w, "rating:show");
    w.fake.st.lock().unwrap().show_ratings.insert(703, 7);
    try_sync(&w, &t, work);
    assert_eq!(w.fake.show_rating(703), Some(8));
    rate(&w.db, work, None);
    try_sync(&w, &t, work);
    assert_eq!(w.fake.show_rating(703), Some(7), "7 was there before the first real overwrite");
}

/// 3H3: the restore 8 → 5 was refused (201 + not_found): the origin is
/// kept, and once the owner releases the item the restore goes through.
#[test]
fn h3_3_a_refused_restore_keeps_the_origin() {
    let w = world();
    rated_show(&w, 704, 1, Some(5));
    let work = w.work(704, 12, "2019-01-06");
    w.map(work, 704, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    let t = refusing(&w, 704, 5);
    rate(&w.db, work, Some(8));
    try_sync(&w, &t, work);
    assert_eq!(w.fake.show_rating(704), Some(8));
    rate(&w.db, work, None);
    try_sync(&w, &t, work);
    assert_eq!(w.fake.show_rating(704), Some(8), "Trakt refused the restore");
    assert_eq!(store::show_origin(&w.db, OWNER, 704).unwrap(), ShowOrigin::Value(5), "the origin is kept");
    release(&w, "rating:show");
    try_sync(&w, &t, work);
    assert_eq!(w.fake.show_rating(704), Some(5));
    assert_eq!(store::show_origin(&w.db, OWNER, 704).unwrap(), ShowOrigin::Unknown, "restored and read back: forgotten");
}

/// 3H3: the reply of the restore was lost; a later read-back shows it. The
/// origin is forgotten then, so the next first overwrite records what
/// Trakt has at that time (6), not the stale 5.
#[test]
fn h3_3_a_restore_confirmed_by_a_later_read_back_forgets_the_origin() {
    let w = world();
    rated_show(&w, 706, 1, Some(5));
    let work = w.work(706, 12, "2019-01-06");
    w.map(work, 706, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, work, Some(8));
    try_sync(&w, &w.trakt, work);
    assert_eq!(w.fake.show_rating(706), Some(8));
    rate(&w.db, work, None);
    w.net.lose.lock().unwrap().push("/sync/ratings".into()); // the restore's reply
    try_sync(&w, &w.trakt, work);
    assert_eq!(w.fake.show_rating(706), Some(5), "Trakt stored the restore");
    assert!(held(&w, "rating:show").is_some());
    // the next diff reads Trakt back: the hold is resolved
    let _ = sync::prepare_plan(&w.db, &w.trakt, work).unwrap();
    assert!(held(&w, "rating:show").is_none());
    w.fake.st.lock().unwrap().show_ratings.insert(706, 6); // the owner, on the website
    rate(&w.db, work, Some(9));
    try_sync(&w, &w.trakt, work);
    assert_eq!(w.fake.show_rating(706), Some(9));
    rate(&w.db, work, None);
    try_sync(&w, &w.trakt, work);
    assert_eq!(w.fake.show_rating(706), Some(6), "6 was there before this overwrite");
}

/// 3H3: the origin is saved with the journal entry of its request. If that
/// entry cannot be written, nothing was sent and no origin is left behind.
#[test]
fn h3_3_an_origin_is_only_kept_with_its_journal_entry() {
    let w = world();
    rated_show(&w, 705, 1, Some(5));
    let work = w.work(705, 12, "2019-01-06");
    w.map(work, 705, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, work, Some(8));
    let p = prepare(&w.db, &w.trakt, work);
    w.db.conn
        .execute_batch(
            "CREATE TEMP TRIGGER no_show_journal BEFORE INSERT ON main.write_log
             WHEN NEW.path = '/sync/ratings' AND NEW.body_json NOT LIKE '%seasons%'
             BEGIN SELECT RAISE(FAIL, 'injected'); END;",
        )
        .unwrap();
    assert!(confirm_live(&w.db, &w.trakt, &p).is_err());
    w.db.conn.execute_batch("DROP TRIGGER no_show_journal;").unwrap();
    assert_eq!(w.fake.show_rating(705), Some(5), "the show rating was never sent");
    assert!(!gate::sending(&w.db).unwrap());
    w.fake.st.lock().unwrap().show_ratings.insert(705, 7);
    try_sync(&w, &w.trakt, work);
    assert_eq!(w.fake.show_rating(705), Some(8));
    rate(&w.db, work, None);
    try_sync(&w, &w.trakt, work);
    assert_eq!(w.fake.show_rating(705), Some(7), "7 was there before the first real overwrite");
}

// ------------------------------------------------------------------ 3H4

/// 3H4: A has two regular seasons premiering on the date, B one. The
/// question "which season of A, or B?" goes to a person, B is not auto.
#[test]
fn h3_4_a_work_with_two_fitting_seasons_keeps_another_work_from_auto() {
    let s = Subject { name: "X".into(), date: Some("2026-07-08".into()), platform: "TV".into(), eps: Some(12), ..Default::default() };
    let cat = Cat {
        search: HashMap::from([("X".into(), vec![show(61, "Two seasons"), show(62, "Other")])]),
        seasons: HashMap::from([
            (61, vec![season_of(1, weekly("2026-07-08", 12)), season_of(2, weekly("2026-07-08", 12))]),
            (62, vec![season_of(1, weekly("2026-07-08", 12))]),
        ]),
    };
    let date = mapping::date_match(&cat, &s, &mut MatchLog::default()).unwrap();
    assert!(!matches!(date, DateVerdict::Auto { .. }), "{date:?}");
    assert_eq!(mapping::resolve("TV", &date, None, None).status, MapStatus::Uncertain);
    // the table cannot pick either
    let hint = TableHint { kind: Kind::Show, id: 62, season: Some(1), source: "Fribb".into() };
    assert_eq!(mapping::resolve("TV", &date, Some(&hint), None).status, MapStatus::Uncertain);
}

/// 3H4: the 45-day fallback (same episode count) keeps every season that
/// fits, too: two of them are a question, not the closer one.
#[test]
fn h3_4_two_seasons_fitting_the_45_day_window_go_to_a_person() {
    let s = Subject { name: "Y".into(), date: Some("2026-07-08".into()), platform: "TV".into(), eps: Some(12), ..Default::default() };
    let cat = Cat {
        search: HashMap::from([("Y".into(), vec![show(63, "Two near seasons")])]),
        // no episode within ±3 days; both start within 45 days with 12 episodes
        seasons: HashMap::from([(63, vec![season_of(1, weekly("2026-07-20", 12)), season_of(2, weekly("2026-08-12", 12))])]),
    };
    let date = mapping::date_match(&cat, &s, &mut MatchLog::default()).unwrap();
    assert!(!matches!(date, DateVerdict::Auto { .. }), "{date:?}");
    assert_eq!(mapping::resolve("TV", &date, None, None).status, MapStatus::Uncertain);
}

// ------------------------------------------------------------------ 3H5

/// 3H5: the search found one movie of the year (A, 61); Fribb points to
/// another movie of the same year (B, 62). A person picks; only a table
/// that names A itself makes it automatic.
#[test]
fn h3_5_a_table_never_swaps_the_one_movie_of_the_year() {
    let movie = |id| Candidate { kind: Kind::Movie, trakt_id: id, slug: id.to_string(), title: format!("Film {id}"), year: Some(2026) };
    let s = Subject { name: "X".into(), date: Some("2026-07-08".into()), platform: "剧场版".into(), ..Default::default() };
    let cat = Cat { search: HashMap::from([("X".into(), vec![movie(61)])]), seasons: HashMap::new() };
    let date = mapping::date_match(&cat, &s, &mut MatchLog::default()).unwrap();
    let sdate = s.date.as_deref().and_then(mapping::parse_date);
    let b = mapping::check(&cat, &movie(62), sdate, None, false).unwrap().unwrap();
    let to_b = TableHint { kind: Kind::Movie, id: 62, season: None, source: "Fribb".into() };
    let r = mapping::resolve(&s.platform, &date, Some(&to_b), Some(&b));
    assert_eq!(r.status, MapStatus::Uncertain, "{r:?}");
    let a = mapping::check(&cat, &movie(61), sdate, None, false).unwrap().unwrap();
    let to_a = TableHint { kind: Kind::Movie, id: 61, season: None, source: "Fribb".into() };
    let r = mapping::resolve(&s.platform, &date, Some(&to_a), Some(&a));
    assert_eq!((r.status, r.placement.map(|p| p.id)), (MapStatus::Auto, Some(61)));
}

// ------------------------------------------------------------------ 3H6

/// 3H6: an old page still shows A's mapping; A is removed and B added in
/// another window (SQLite hands B A's id). A's button cannot confirm B.
#[test]
fn h3_6_a_page_of_a_removed_work_cannot_confirm_the_new_one() {
    let w = world();
    let a = w.work(7001, 12, "2019-01-06");
    let save = |work, id| store::save_mapping(&w.db, work, &store::MappingRow { status: MapStatus::Uncertain, ..manual_row(id, 1, 1) }).unwrap();
    save(a, 7001);
    let shown = store::mapping(&w.db, a).unwrap().unwrap();
    store::delete_work(&w.other(), a).unwrap();
    let b = w.work(7002, 12, "2019-01-06");
    assert_eq!(a, b, "SQLite hands the id on");
    save(b, 7002);
    assert!(sync::confirm_mapping(&w.db, a, shown.version).is_err(), "A's page must not confirm B");
    assert_eq!(store::mapping(&w.db, b).unwrap().unwrap().status, MapStatus::Uncertain);
    rated_show(&w, 7002, 1, None);
    sync::record_progress(&w.db, b, 1, 95.0).unwrap();
    live_on(&w.db);
    try_sync(&w, &w.trakt, b);
    assert!(w.fake.plays(7002, 1, 1).is_empty(), "nothing written for B");
}

// ------------------------------------------------------------------ 3H7

/// 3H7 (simulated): a 2019 show, 26 episodes on Bangumi, 12 on Trakt; the
/// last one has an unreadable date. That is no evidence it airs later:
/// the status stays unknown and nothing is written.
#[test]
fn h3_7_an_unreadable_air_date_is_not_a_future_one() {
    for bad in ["unknown", "", "2019-03-24"] {
        let w = world();
        let work = w.work(709, 26, "2019-01-06");
        let mut dates = weekly("2019-01-06", 12);
        dates[11].1 = Some(bad.into());
        w.fake.add_show(709, vec![(1, dates)]);
        store::save_mapping(&w.db, work, &store::MappingRow { status: MapStatus::Auto, ..manual_row(709, 1, 1) }).unwrap();
        store::add_event(&w.db, work, 1, EpisodeEvent::MarkWatched, None).unwrap();
        live_on(&w.db);
        try_sync(&w, &w.trakt, work);
        let m = store::mapping(&w.db, work).unwrap().unwrap();
        assert_ne!(m.air_status, "airing", "first_aired {bad:?}");
        assert_ne!(m.status, MapStatus::Auto, "first_aired {bad:?}: the counts do not fit, a person looks");
        assert!(w.fake.plays(709, 1, 1).is_empty(), "first_aired {bad:?}: nothing written");
    }
}

// ------------------------------------------------------------------ 3H8

/// 3H8: S1E2 plays to 8 %, another file is dropped on the mpv window and
/// played to the end. Only the 8 % belong to S1E2.
#[test]
fn h3_8_another_file_in_the_mpv_window_is_not_the_started_episode() {
    let (w, work) = one_episode_world(711);
    let folder = store::add_folder(&w.db, &w.dir.path().to_string_lossy(), Some(work)).unwrap();
    let video = w.dir.path().join("02.mkv");
    std::fs::write(&video, b"x").unwrap();
    let file = store::upsert_file(&w.db, folder, &video.to_string_lossy(), 1, Some(2), &json!({})).unwrap();
    let play = store::begin_play(&w.db, file).unwrap();
    let mut p = Progress::default();
    for v in [
        json!({"event": "start-file", "playlist_entry_id": 1}),
        json!({"event": "property-change", "name": "percent-pos", "data": 8}),
        json!({"event": "end-file", "reason": "stop", "playlist_entry_id": 1}),
        json!({"event": "start-file", "playlist_entry_id": 2}),
        json!({"event": "property-change", "name": "path", "data": "other.mkv"}),
        json!({"event": "property-change", "name": "percent-pos", "data": 100}),
        json!({"event": "end-file", "reason": "eof", "playlist_entry_id": 2}),
    ] {
        p.apply_line(&v.to_string());
    }
    let end = store::end_play(&w.db, &play.token, p.watched_percent()).unwrap();
    assert!(!matches!(end, store::PlayEnd::Recorded { watched: true, .. }), "{end:?}");
    live_on(&w.db);
    try_sync(&w, &w.trakt, work);
    assert!(w.fake.plays(711, 1, 2).is_empty(), "S1E2 is not watched");
}

// ------------------------------------------------------------------ 3M1

/// 3M1: a slow scan read the folder; meanwhile the folder was removed, its
/// file replaced, the same path added again (same id), scanned and played
/// to 60 %. The old scan must not delete the new file and its resume point.
#[test]
fn h3_m1_an_old_scan_keeps_what_a_newer_one_found() {
    let w = world();
    let root = w.dir.path();
    let root_name = root.to_string_lossy();
    let folder = store::add_folder(&w.db, &root_name, None).unwrap();
    let old = root.join("01.mkv");
    let new = root.join("02.mkv");
    std::fs::write(&old, b"old").unwrap();
    let other = w.other();
    let lister = |_: &std::path::Path| {
        if old.exists() {
            store::remove_folder(&other, folder).unwrap();
            std::fs::remove_file(&old).unwrap();
            std::fs::write(&new, b"new").unwrap();
            let again = store::add_folder(&other, &root_name, None).unwrap();
            assert_eq!(folder, again, "SQLite hands the id on");
            library::scan(&other, again).unwrap();
            let id = store::files_of_folder(&other, again).unwrap()[0].id;
            let p = store::begin_play(&other, id).unwrap();
            store::save_play_progress(&other, &p.token, 90.0, Some(150.0), Some(60.0)).unwrap();
        }
        Ok(vec![library::Entry { path: old.clone(), is_dir: false, is_file: true }])
    };
    let _ = library::scan_with(&w.db, folder, &lister);
    let files = store::files_of_folder(&other, folder).unwrap();
    let kept = files.iter().find(|f| f.path == new.to_string_lossy());
    assert_eq!(kept.and_then(|f| f.percent), Some(60.0), "{files:?}");
    assert!(!files.iter().any(|f| f.path == old.to_string_lossy()), "a file gone from disk is not added back: {files:?}");
}
