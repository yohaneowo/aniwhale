//! Review round 1 (GPT 6.2 Sol, `phase1-review1-eccb0db.md`): one test per
//! High finding, written from the reviewer's isolated repros (docs/fix-round1.md
//! has the eccb0db failures). Round 3 of fixes (docs/fix-round2.md) replaced
//! the interleaving machinery with one exclusive write session, so the H2–H4
//! tests now assert what the session guarantees instead: a switch-off, a
//! mapping change or a second confirmation during a session is refused, and
//! the owner's way to stop a send is "中止送出".

mod common;

use anime_core::db::{is_busy, Db};
use anime_core::gate::{self, Outcome};
use anime_core::http::Method;
use anime_core::mapping::{self, DateVerdict, MatchLog, Placement, Subject, TableHint};
use anime_core::model::{self, EpisodeEvent, Kind, MapStatus, WriteOp};
use anime_core::player::Progress;
use anime_core::store::{self, NewWork};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::Trakt;
use chrono::{TimeZone, Utc};
use common::*;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ------------------------------------------------------------------ H1

/// H1: a click on "確認（試跑）" is a dry run whatever the live setting says.
#[test]
fn h1_dry_run_confirm_never_posts_even_if_live_is_on() {
    let w = world();
    w.fake.add_show(10, vec![(1, weekly("2020-01-06", 12))]);
    let work = w.work(1, 12, "2020-01-06");
    w.map(work, 10, 1, 1);
    sync::record_progress(&w.db, work, 1, 93.0).unwrap();
    live_on(&w.db); // e.g. switched on while the page still showed the dry-run label
    let p = prepare(&w.db, &w.trakt, work);
    let before = w.http.requests().len();
    // the page showed "試跑": the owner's click is a dry-run confirmation
    let _ = gate::confirm_dry_run(&w.db, p.id, &p.hash);
    assert_eq!(w.posts().len(), 0, "a dry-run click must not POST");
    assert_eq!(w.http.requests().len(), before, "a dry run makes no request at all");
}

// ------------------------------------------------------------------ H2

/// H2a: live writing cannot be switched off while a session reads Trakt:
/// the switch is refused (the settings page never says "off" while the
/// confirmed plan is still being sent).
#[test]
fn h2_switching_live_off_during_a_session_is_refused() {
    let w = world();
    w.fake.add_show(20, vec![(1, weekly("2020-01-06", 12))]);
    let work = w.work(2, 12, "2020-01-06");
    w.map(work, 20, 1, 1);
    sync::record_progress(&w.db, work, 1, 93.0).unwrap();
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    let other = w.other();
    let refused: Arc<Mutex<Option<bool>>> = Arc::default();
    let r2 = refused.clone();
    w.fake.hook("/sync/ratings/shows", Method::Get, move || {
        *r2.lock().unwrap() = Some(gate::set_live_write(&other, false).is_err_and(|e| is_busy(&e)));
    });
    assert!(matches!(confirm_live(&w.db, &w.trakt, &p).unwrap(), Outcome::Written { .. }));
    assert_eq!(*refused.lock().unwrap(), Some(true), "the switch-off was refused while sending");
    assert!(gate::live_write_enabled(&w.db).unwrap());
    gate::set_live_write(&w.db, false).unwrap();
    assert!(!gate::live_write_enabled(&w.db).unwrap(), "after the session it can be switched off");
}

/// H2b: the owner presses "中止送出" between two POSTs: the second is not sent.
#[test]
fn h2_abort_between_two_posts_stops_the_second() {
    let w = world();
    w.fake.add_show(21, vec![(1, weekly("2020-01-06", 12))]);
    let work = w.work(3, 12, "2020-01-06");
    w.map(work, 21, 1, 1);
    sync::record_progress(&w.db, work, 1, 93.0).unwrap();
    rate(&w.db, work, Some(8));
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    assert!(p.ops.len() >= 2);
    let other = w.other();
    w.fake.hook("/sync/history", Method::Post, move || assert!(gate::abort(&other).unwrap()));
    let out = confirm_live(&w.db, &w.trakt, &p).unwrap();
    assert!(matches!(out, Outcome::Cancelled { .. }), "{out:?}");
    assert_eq!(w.posts().len(), 1, "only the request already on the wire went out");
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "cancelled");
    assert!(!gate::sending(&w.db).unwrap(), "the app is unlocked again");
}

/// H2: a 429 back-off is not a way around "中止送出".
#[test]
fn abort_during_a_429_back_off_stops_the_retry() {
    let (w, work) = one_episode_world(202);
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    w.fake.st.lock().unwrap().post_answers.push((429, Some("0")));
    let other = w.other();
    w.fake.hook("/sync/history", Method::Post, move || assert!(gate::abort(&other).unwrap()));
    let out = gate::confirm_live(&w.db, &w.trakt, p.id, &p.hash).unwrap();
    assert!(matches!(out, Outcome::Cancelled { .. }), "{out:?}");
    assert_eq!(w.posts().len(), 1, "the 429 attempt only, no retry");
    assert!(w.fake.plays(202, 1, 1).is_empty());
}

// ------------------------------------------------------------------ H3

/// H3: "不同步" pressed while the session re-reads the season is refused; the
/// confirmed plan is sent to the mapping the owner confirmed.
#[test]
fn h3_skip_during_a_session_is_refused() {
    let w = world();
    w.fake.add_show(30, vec![(1, weekly("2020-01-06", 12))]);
    let work = w.work(4, 12, "2020-01-06");
    w.map(work, 30, 1, 1);
    sync::record_progress(&w.db, work, 1, 93.0).unwrap();
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    let other = w.other();
    let refused: Arc<Mutex<Option<bool>>> = Arc::default();
    let r2 = refused.clone();
    w.fake.hook("/shows/30/seasons", Method::Get, move || {
        *r2.lock().unwrap() = Some(sync::skip_mapping(&other, work).is_err_and(|e| is_busy(&e)));
    });
    confirm_live(&w.db, &w.trakt, &p).unwrap();
    assert_eq!(*refused.lock().unwrap(), Some(true));
    assert_eq!(store::mapping(&w.db, work).unwrap().unwrap().status, MapStatus::Manual);
    assert_eq!(w.history_posts(), 1);
}

/// H3: a mapping change supersedes the work's pending diff.
#[test]
fn changing_the_mapping_voids_pending_diffs() {
    let (w, work) = one_episode_world(206);
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    sync::skip_mapping(&w.db, work).unwrap();
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "superseded");
    assert!(gate::confirm_live(&w.db, &w.trakt, p.id, &p.hash).is_err());
    assert_eq!(w.posts().len(), 0);
}

// ------------------------------------------------------------------ H4

/// H4: two local entries on the same Trakt episode. B is confirmed while A
/// is being sent: refused (one session at a time); confirmed after A, it
/// finds the play on Trakt and sends nothing.
#[test]
fn h4_overlapping_plans_on_one_trakt_episode_write_one_play() {
    let w = world();
    w.fake.add_show(40, vec![(1, weekly("2020-01-06", 12))]);
    let a = w.work(6, 12, "2020-01-06");
    let b = w.work(7, 12, "2020-01-06");
    w.map(a, 40, 1, 1);
    w.map(b, 40, 1, 1);
    store::add_event(&w.db, a, 1, EpisodeEvent::Progress(95.0), Some("2026-11-26T12:00:00Z".into())).unwrap();
    store::add_event(&w.db, b, 1, EpisodeEvent::Progress(95.0), Some("2026-11-27T12:00:00Z".into())).unwrap();
    live_on(&w.db);
    let pa = prepare(&w.db, &w.trakt, a);
    let pb = prepare(&w.db, &w.trakt, b);
    let (other, trakt_b, pb2) = (w.other(), w.client(), pb.clone());
    let during: Arc<Mutex<Option<String>>> = Arc::default();
    let d2 = during.clone();
    w.fake.hook("/sync/ratings/shows", Method::Get, move || {
        *d2.lock().unwrap() = Some(format!("{:?}", confirm_live(&other, &trakt_b, &pb2)));
    });
    confirm_live(&w.db, &w.trakt, &pa).unwrap();
    let during = during.lock().unwrap().clone().unwrap();
    assert!(during.contains("另一個") || during.contains("請稍候"), "{during}");
    assert_eq!(store::get_plan(&w.db, pb.id).unwrap().status, "pending", "B can still be confirmed");
    let out = confirm_live(&w.db, &w.trakt, &pb).unwrap();
    assert!(matches!(out, Outcome::NothingToSend { .. }), "{out:?}");
    assert_eq!(w.fake.plays(40, 1, 1).len(), 1, "plays on S1E1: {:?}", w.fake.plays(40, 1, 1));
    assert_eq!(w.history_posts(), 1);
}

/// H4 across processes: another app window holds the session lock.
#[test]
fn a_session_of_another_window_blocks_the_send() {
    let (w, work) = one_episode_world(201);
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(w.db.lock_path()).unwrap();
    lock.lock().unwrap(); // what the other window's session holds
    let err = gate::confirm_live(&w.db, &w.trakt, p.id, &p.hash).unwrap_err();
    assert!(format!("{err:#}").contains("另一個"), "{err:#}");
    assert_eq!(w.posts().len(), 0);
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "pending", "can be confirmed again later");
    drop(lock);
    gate::confirm_live(&w.db, &w.trakt, p.id, &p.hash).unwrap();
    assert_eq!(w.history_posts(), 1);
}

/// H4: Trakt's read-back still lags after the first send; the hold knows.
#[test]
fn a_play_the_app_sent_is_not_sent_again_while_trakt_lags() {
    let w = world();
    w.fake.add_show(203, vec![(1, weekly("2020-01-06", 12))]);
    let a = w.work(31, 12, "2020-01-06");
    let b = w.work(32, 12, "2020-01-06");
    w.map(a, 203, 1, 1);
    w.map(b, 203, 1, 1);
    sync::record_progress(&w.db, a, 1, 93.0).unwrap();
    sync::record_progress(&w.db, b, 1, 93.0).unwrap();
    live_on(&w.db);
    w.fake.st.lock().unwrap().reads_lag = true;
    sync_now(&w, a);
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, b).unwrap(), Prepared::NothingToWrite { .. }));
    assert_eq!(w.fake.plays(203, 1, 1).len(), 1);
}

// ------------------------------------------------------------------ H5

/// H5: a split cour (Trakt S3E13–E22) must not write local ep 11 as S3E23.
#[test]
fn h5_local_episode_beyond_the_unit_is_not_written_to_the_next_part() {
    let m: model::Mapping = serde_json::from_value(json!({"status": "manual", "kind": "show", "trakt_id": 50, "season": 3,
        "episode_start": 13, "unit_eps": 10, "trakt_season_eps": 24, "trakt_aired": (1..=24).collect::<Vec<u32>>()}))
    .unwrap();
    let local = vec![model::LocalEvent { ep: 11, event: EpisodeEvent::Progress(100.0), at: None }];
    let p = model::plan(&m, &model::TraktState::default(), None, &local, &model::Options::default());
    let eps: Vec<u32> = p.ops.iter().filter_map(|o| if let WriteOp::AddHistory { episodes, .. } = o { Some(episodes.clone()) } else { None }).flatten().collect();
    assert!(!eps.contains(&23), "wrote S3E23: {:?}", p.ops);
    assert!(p.ops.is_empty(), "{:?}", p.ops);
}

// ------------------------------------------------------------------ H6

/// H6a: two different shows both premiere within ±3 days; the wrong one is first.
#[test]
fn h6_two_date_matches_go_to_a_person() {
    let s = Subject { name: "短い".into(), date: Some("2026-07-08".into()), platform: "TV".into(), eps: Some(12), ..Default::default() };
    let cat = Cat {
        search: HashMap::from([("短い".to_string(), vec![show(61, "Wrong"), show(62, "Right")])]),
        seasons: HashMap::from([(61, vec![season_of(1, weekly("2026-07-07", 12))]), (62, vec![season_of(1, weekly("2026-07-08", 12))])]),
    };
    let v = mapping::date_match(&cat, &s, &mut MatchLog::default()).unwrap();
    assert!(!matches!(v, DateVerdict::Auto { .. }), "two shows pass the date check: {v:?}");
}

/// H6b: the table's candidate is a movie for a TV subject.
#[test]
fn h6_table_candidate_of_the_wrong_kind_is_not_auto() {
    let unsure = DateVerdict::Uncertain {
        placement: Placement { kind: Kind::Show, id: 1, slug: String::new(), title: String::new(), season: Some(1), episode_start: Some(1) },
        reason: "r".into(),
    };
    let hint = TableHint { kind: Kind::Movie, id: 63, season: None, source: "Fribb".into() };
    let checked = (Placement { kind: Kind::Movie, id: 63, slug: String::new(), title: String::new(), season: None, episode_start: None }, true, "上映年份一致".to_string());
    let r = mapping::resolve("TV", &unsure, Some(&hint), Some(&checked));
    assert_ne!(r.status, MapStatus::Auto, "{r:?}");
}

/// H6c: Fribb has a candidate but its TMDB id does not translate to Trakt.
#[test]
fn h6_untranslatable_table_candidate_goes_to_a_person() {
    let w = world();
    w.fake.add_show(64, vec![(1, weekly("2026-07-08", 12))]);
    let work = store::upsert_work(
        &w.db,
        &NewWork { bgm_id: Some(9001), name: "テスト作品".into(), eps: Some(12), platform: "TV".into(), air_date: Some("2026-07-08".into()), ..Default::default() },
    )
    .unwrap();
    let tables = anime_core::tables::Tables::from_json(
        &json!({"items": [{"sites": [{"site": "bangumi", "id": "9001"}, {"site": "anidb", "id": "77"}]}]}),
        &json!([{"anidb_id": 77, "themoviedb_id": {"tv": 555}, "season": {"tmdb": 1}}]),
    );
    // search finds show 64 (date matches); /search/tmdb/555 answers [] (fake default)
    let http = Arc::new(anime_core::http::Recorder::new({
        let f = w.fake.clone();
        move |r| {
            if r.url.contains("/search/show,movie") {
                return anime_core::http::json_response(200, json!([{"type": "show", "show": {"title": "Test", "year": 2026, "ids": {"trakt": 64, "slug": "t"}}}]));
            }
            f.answer(r)
        }
    }));
    let trakt = Trakt::new(http, w.secrets.clone(), "cid", "").unpaced();
    let row = sync::compute_mapping(&w.db, &trakt, &tables, work, false).unwrap();
    assert_ne!(row.status, MapStatus::Auto, "{:?}", row.reasons);
}

// ------------------------------------------------------------------ H7

/// H7: S1E1 is in Trakt's history but the season is hidden from progress.
#[test]
fn h7_hidden_season_history_counts_as_watched() {
    let w = world();
    w.fake.add_show(70, vec![(1, weekly("2020-01-06", 12))]);
    {
        let mut st = w.fake.st.lock().unwrap();
        st.history.push((70, 1, 1, Some("2026-10-01T12:00:00Z".into())));
        st.hidden.insert((70, 1));
    }
    let m: model::Mapping = serde_json::from_value(json!({"status": "manual", "kind": "show", "trakt_id": 70, "season": 1, "unit_eps": 12, "trakt_season_eps": 12})).unwrap();
    let t = w.trakt.trakt_state(&m).unwrap();
    assert!(t.watched.contains(&1), "{:?}", t.watched);
}

// ------------------------------------------------------------------ H8–H10 ratings (show-rating write switched on)

/// H8: no show rating before the app's first overwrite; removing the only
/// season rating must remove the show rating again (through SQLite).
#[test]
fn h8_no_original_show_rating_survives_sqlite_and_is_restored() {
    let w = world();
    rated_show(&w, 80, 1, None);
    let work = w.work(80, 12, "2019-01-06");
    w.map(work, 80, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, work, Some(8));
    sync_now(&w, work);
    assert_eq!(w.fake.show_rating(80), Some(8));
    rate(&w.db, work, None);
    sync_now(&w, work);
    assert_eq!(w.fake.show_rating(80), None, "Trakt had no show rating before the app");
}

/// H9: two Bangumi entries are two seasons of one Trakt show.
#[test]
fn h9_show_origin_is_shared_by_every_entry_of_the_show() {
    let w = world();
    rated_show(&w, 90, 2, Some(5));
    let s1 = w.work(91, 12, "2019-01-06");
    let s2 = w.work(92, 12, "2020-01-06");
    w.map(s1, 90, 1, 1);
    w.map(s2, 90, 2, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, s1, Some(8));
    sync_now(&w, s1);
    rate(&w.db, s2, Some(10));
    sync_now(&w, s2);
    assert_eq!(w.fake.show_rating(90), Some(9));
    rate(&w.db, s1, None);
    sync_now(&w, s1);
    rate(&w.db, s2, None);
    sync_now(&w, s2);
    assert_eq!(w.fake.show_rating(90), Some(5), "the show rating from before the app was 5");
}

/// H10a: the show rating changed on Trakt between preview and confirm.
#[test]
fn h10_origin_is_the_value_read_at_confirm_time() {
    let w = world();
    rated_show(&w, 100, 1, Some(5));
    let work = w.work(100, 12, "2019-01-06");
    w.map(work, 100, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, work, Some(8));
    let p = prepare(&w.db, &w.trakt, work);
    w.fake.st.lock().unwrap().show_ratings.insert(100, 9); // owner edited it on the website
    confirm_live(&w.db, &w.trakt, &p).unwrap();
    assert_eq!(w.fake.show_rating(100), Some(8));
    rate(&w.db, work, None);
    sync_now(&w, work);
    assert_eq!(w.fake.show_rating(100), Some(9), "9 is what the app overwrote");
}

/// H10b: the season rating went through, Trakt refused the show rating
/// POST. (Since review 3H2 a 5xx is not a refusal — a gateway can send it
/// after Trakt stored the write — so the refusal here is a 4xx; a 5xx puts
/// the item on hold, see `review3.rs::h3_2_*`.)
#[test]
fn h10_failed_show_rating_comes_back_as_a_new_diff() {
    let w = world();
    rated_show(&w, 110, 1, Some(3));
    let work = w.work(110, 12, "2019-01-06");
    w.map(work, 110, 1, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, work, Some(8));
    w.fake.st.lock().unwrap().fail_show_rating = Some(422);
    let p = prepare(&w.db, &w.trakt, work);
    let _ = confirm_live(&w.db, &w.trakt, &p);
    w.fake.st.lock().unwrap().fail_show_rating = None;
    assert_eq!(w.fake.show_rating(110), Some(3));
    match sync::prepare_plan(&w.db, &w.trakt, work).unwrap() {
        Prepared::Plan { plan } => assert!(plan.ops.contains(&WriteOp::SetShowRating { value: 8 }), "{:?}", plan.ops),
        other => panic!("the unfinished show rating must be offered again, got {other:?}"),
    }
}

// ------------------------------------------------------------------ H11

/// H11: a show delayed from January to June; Trakt lists E12 without a date.
#[test]
fn h11_delayed_show_without_last_episode_evidence_is_not_finished() {
    let now = Utc.with_ymd_and_hms(2026, 6, 20, 0, 0, 0).unwrap();
    let mut eps = weekly("2026-01-05", 11);
    eps.push((12, None));
    let s = season_of(1, eps);
    let f = sync::season_facts(&[s], None, 1, 1, Some(12), now);
    assert_ne!(f.status, sync::AirStatus::Finished, "no evidence that E12 aired: {f:?}");
}

// ------------------------------------------------------------------ H12

/// H12: mpv said EOF but never reported a position.
#[test]
fn h12_eof_without_progress_is_not_watched() {
    let mut p = Progress::default();
    p.apply_line(r#"{"event":"end-file","reason":"eof"}"#);
    assert_eq!(p.watched_percent(), None);
}

// ------------------------------------------------------------------ executor (beyond the review repros)

/// H1 back end: the live command refuses while live writing is off.
#[test]
fn live_confirm_with_live_off_sends_nothing_and_keeps_the_plan() {
    let (w, work) = one_episode_world(200);
    let p = prepare(&w.db, &w.trakt, work);
    let before = w.http.requests().len();
    assert!(gate::confirm_live(&w.db, &w.trakt, p.id, &p.hash).is_err());
    assert_eq!(w.http.requests().len(), before, "not even a read-back");
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "pending");
}

/// M6: the app died after a POST went out, before the answer was recorded.
#[test]
fn a_send_that_died_half_way_is_recovered_as_interrupted() {
    let (w, work) = one_episode_world(204);
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    // what a crash right after the request left behind: the session row, the
    // claimed plan and the journal entry; the process (and its lock) is gone
    {
        let dead = w.other();
        dead.set_session_guard(false).unwrap();
        assert!(store::claim_plan(&dead, p.id).unwrap());
        dead.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, ?1, ?2, 'n')", rusqlite::params![p.id, OWNER]).unwrap();
        let parts = anime_core::trakt::write::parts(&p.target, &p.ops);
        store::journal_begin(&dead, p.id, &parts[0].0.path, &parts[0].0.body, &parts[0].1).unwrap();
    }
    assert_eq!(gate::recover(&Db::open(&w.path).unwrap()).unwrap(), 1);
    let plan = store::get_plan(&w.db, p.id).unwrap();
    assert_eq!(plan.status, "interrupted");
    assert_eq!(store::plans(&w.db, &["interrupted"], 10).unwrap().len(), 1, "listed for the owner");
    assert_eq!(store::write_log(&w.db, Some(p.id)).unwrap()[0].outcome.as_deref(), Some("unknown"));
    // re-checking against Trakt: still missing there, but on hold, not offered again
    match sync::prepare_plan(&w.db, &w.trakt, work).unwrap() {
        Prepared::NothingToWrite { notes } => assert!(notes.iter().any(|n| n.contains("待對帳")), "{notes:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(w.posts().len(), 0);
}

/// M6: recovery leaves a send of another live process alone.
#[test]
fn recovery_skips_while_another_process_is_sending() {
    let (w, work) = one_episode_world(205);
    let p = prepare(&w.db, &w.trakt, work);
    let busy = w.other();
    busy.set_session_guard(false).unwrap();
    assert!(store::claim_plan(&busy, p.id).unwrap());
    busy.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, ?1, ?2, 'n')", rusqlite::params![p.id, OWNER]).unwrap();
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(w.db.lock_path()).unwrap();
    lock.lock().unwrap();
    assert_eq!(gate::recover(&w.db).unwrap(), 0);
    assert!(gate::sending(&w.db).unwrap());
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "sending");
}
