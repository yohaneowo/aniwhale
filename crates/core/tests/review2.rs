//! Review round 2 (GPT 6.2 Sol, `phase1-review2-adda081.md`): one test per
//! High finding (2H1–2H11) and the Mediums that could lose progress (2M1,
//! 2M3; 2M2 and 2M4 are in `store.rs` / `library.rs`). Each scenario is the
//! reviewer's repro asserting what must happen; the same scenarios written
//! against adda081's API fail there (docs/fix-round2.md §4 has the output).

mod common;

use anime_core::db::is_busy;
use anime_core::gate::{self, Outcome};
use anime_core::http::Method;
use anime_core::mapping::{self, DateVerdict, MatchLog, Subject, TableHint};
use anime_core::model::{EpisodeEvent, Kind, MapStatus, WriteOp};
use anime_core::secrets::SecretStore;
use anime_core::store::{self, NewWork, PlayEnd, Shelf};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::TOKEN_KEY;
use common::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn busy(r: anyhow::Result<()>) -> bool {
    r.is_err_and(|e| is_busy(&e))
}

// ------------------------------------------------------------------ 2H1

/// 2H1: while a write session sends, nothing else can change — not the live
/// switch, not a mapping, not the login, not the shelf, not playback — so
/// there is no window between the session's checks and its POSTs at all.
/// Each refusal says "正在送出，請稍候"; afterwards everything works again.
#[test]
fn h2_1_nothing_can_change_while_a_session_sends() {
    let (w, work) = one_episode_world(301);
    let other_work = w.work(3010, 12, "2020-01-06");
    w.map(other_work, 301, 1, 1);
    let video = w.dir.path().join("01.mkv");
    std::fs::write(&video, b"x").unwrap();
    let folder = store::add_folder(&w.db, &w.dir.path().to_string_lossy(), Some(work)).unwrap();
    let file = store::upsert_file(&w.db, folder, &video.to_string_lossy(), 1, Some(1), &serde_json::json!({})).unwrap();
    live_on(&w.db);
    rate(&w.db, other_work, Some(7));
    let other_plan = prepare(&w.db, &w.trakt, other_work);
    let p = prepare(&w.db, &w.trakt, work);

    let (other, trakt) = (w.other(), w.client());
    let refused: Arc<Mutex<Vec<(&'static str, bool)>>> = Arc::default();
    let r2 = refused.clone();
    let other_plan_id = other_plan.id;
    let hash = other_plan.hash.clone();
    w.fake.hook("/sync/history", Method::Post, move || {
        let d = &other;
        let checks: Vec<(&'static str, anyhow::Result<()>)> = vec![
            ("關閉實寫", gate::set_live_write(d, false)),
            ("整部評分設定", gate::set_show_rating_write(d, true)),
            ("其他設定", d.set_setting("trakt_client_id", "x")),
            ("對照：不同步", sync::skip_mapping(d, work).map(|_| ())),
            ("對照：手動指定", store::save_mapping(d, work, &manual_row(999, 1, 1))),
            ("登入換帳號", store::set_account(d, Some(("uuid-b", "b"))).map(|_| ())),
            ("登出", store::set_account(d, None).map(|_| ())),
            ("書架", store::set_shelf(d, work, Some(Shelf::Watched))),
            ("評分", store::add_event(d, work, 1, EpisodeEvent::Rate(3), None)),
            ("移除作品", store::delete_work(d, other_work)),
            ("播放", store::begin_play(d, file).map(|_| ())),
            ("產生差異", sync::prepare_plan(d, &trakt, other_work).map(|_| ())),
            ("試跑確認", gate::confirm_dry_run(d, other_plan_id, &hash).map(|_| ())),
            ("丟掉差異", gate::discard(d, other_plan_id)),
        ];
        *r2.lock().unwrap() = checks.into_iter().map(|(what, r)| (what, busy(r))).collect();
    });
    let out = confirm_live(&w.db, &w.trakt, &p).unwrap();
    assert!(matches!(out, Outcome::Written { .. }), "{out:?}");
    let refused = refused.lock().unwrap().clone();
    assert_eq!(refused.len(), 14);
    for (what, was_refused) in &refused {
        assert!(was_refused, "{what} was not refused during the session");
    }
    // nothing changed under the session, and it sent what was confirmed
    assert!(gate::live_write_enabled(&w.db).unwrap());
    assert_eq!(store::mapping(&w.db, work).unwrap().unwrap().trakt_id, Some(301));
    assert_eq!(store::account_id(&w.db).unwrap().as_deref(), Some(OWNER));
    assert_eq!(w.history_posts(), 1);
    assert_eq!(store::get_plan(&w.db, other_plan_id).unwrap().status, "pending");
    // the session is over: the app is unlocked
    assert!(!gate::sending(&w.db).unwrap());
    gate::set_live_write(&w.other(), false).unwrap();
    store::set_shelf(&w.other(), work, Some(Shelf::Watched)).unwrap();
}

// ------------------------------------------------------------------ 2H2

/// 2H2: a diff computed while logged in as A is never sent with B's token,
/// whether B's token simply replaced A's in Credential Manager or the owner
/// logged in again as B.
#[test]
fn h2_2_a_diff_for_account_a_is_never_sent_with_bs_login() {
    let (w, work) = one_episode_world(302);
    w.fake.st.lock().unwrap().users.insert("SECOND".into(), ("uuid-b".into(), "b".into()));
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    assert_eq!(p.account_id.as_deref(), Some(OWNER));
    // B's token is in Credential Manager now (settings still say A)
    w.secrets.set(TOKEN_KEY, &token("SECOND")).unwrap();
    let err = confirm_live(&w.db, &w.client(), &p).unwrap_err();
    assert!(format!("{err:#}").contains("不是產生這份差異的帳號"), "{err:#}");
    assert_eq!(w.posts().len(), 0, "nothing was sent to B");
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "stale");

    // a proper login as B: A's pending diffs are void at once
    w.secrets.set(TOKEN_KEY, &token("AT")).unwrap();
    let p = prepare(&w.db, &w.trakt, work);
    assert_eq!(store::set_account(&w.db, Some(("uuid-b", "b"))).unwrap(), 1);
    w.secrets.set(TOKEN_KEY, &token("SECOND")).unwrap();
    assert!(confirm_live(&w.db, &w.client(), &p).is_err());
    assert_eq!(w.posts().len(), 0);
    // B's own diff goes to B
    let pb = prepare(&w.db, &w.client(), work);
    assert_eq!(pb.account_id.as_deref(), Some("uuid-b"));
    confirm_live(&w.db, &w.client(), &pb).unwrap();
    assert!(w.posts()[0].headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer SECOND"));
}

// ------------------------------------------------------------------ 2H3

/// 2H3: Trakt stored the first play (Oct 1) but the reply was lost, and its
/// reads still lag. The session stops; S1E1 is on hold for this account; a
/// second local entry's play (Oct 2) is not written. Trakt ends with one play.
#[test]
fn h2_3_an_unanswered_play_is_not_written_with_another_date() {
    let w = world();
    rated_show(&w, 303, 1, None);
    let first = w.work(3031, 12, "2019-01-06");
    let second = w.work(3032, 12, "2019-01-06");
    w.map(first, 303, 1, 1);
    w.map(second, 303, 1, 1);
    store::add_event(&w.db, first, 1, EpisodeEvent::MarkWatched, Some("2026-10-01T10:00:00Z".into())).unwrap();
    store::add_event(&w.db, second, 1, EpisodeEvent::MarkWatched, Some("2026-10-02T10:00:00Z".into())).unwrap();
    live_on(&w.db);
    w.fake.st.lock().unwrap().reads_lag = true;
    w.net.lose.lock().unwrap().push("/sync/history".into());
    let p = prepare(&w.db, &w.trakt, first);
    assert!(matches!(confirm_live(&w.db, &w.trakt, &p).unwrap(), Outcome::Partial { .. }));
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "interrupted");
    let holds = store::holds(&w.db).unwrap();
    assert_eq!((holds.len(), holds[0].state.as_str(), holds[0].item.as_str()), (1, "unknown", "history:1:1"));

    // the other entry's diff: S1E1 waits for the reconcile
    match sync::prepare_plan(&w.db, &w.trakt, second).unwrap() {
        Prepared::NothingToWrite { notes } => assert!(notes.iter().any(|n| n.contains("待對帳")), "{notes:?}"),
        other => panic!("S1E1 must not be offered again: {other:?}"),
    }
    assert_eq!(w.history_posts(), 1);
    // Trakt catches up: the read-back confirms the play, the hold ends, nothing to write
    w.fake.catch_up();
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, second).unwrap(), Prepared::NothingToWrite { .. }));
    assert!(store::holds(&w.db).unwrap().is_empty());
    assert_eq!(w.fake.plays(303, 1, 1), vec![Some("2026-10-01T10:00:00Z".to_string())]);
}

/// 2H3, the other way round: Trakt never got it. The owner checks the
/// website and releases the hold; then the play is offered again.
#[test]
fn h2_3_the_owner_can_release_a_hold() {
    let (w, work) = one_episode_world(313);
    live_on(&w.db);
    w.net.lose.lock().unwrap().push("/sync/history".into());
    let p = prepare(&w.db, &w.trakt, work);
    confirm_live(&w.db, &w.trakt, &p).unwrap();
    w.fake.st.lock().unwrap().history.clear(); // it did not arrive after all
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, work).unwrap(), Prepared::NothingToWrite { .. }));
    let h = store::holds(&w.db).unwrap();
    gate::release_hold(&w.db, h[0].id).unwrap();
    let again = prepare(&w.db, &w.trakt, work);
    assert!(matches!(&again.ops[..], [WriteOp::AddHistory { episodes, .. }] if episodes == &vec![1]));
}

// ------------------------------------------------------------------ 2H4

/// 2H4: the season rating POST answers 201 but Trakt did not find the
/// season. The show rating must not be sent from it, and nothing left behind
/// may later turn into a show rating for another entry of the show.
#[test]
fn h2_4_a_season_rating_trakt_did_not_take_never_leads_to_a_show_rating() {
    let w = world();
    rated_show(&w, 304, 2, Some(5));
    w.fake.st.lock().unwrap().season_ratings.insert((304, 2), 6);
    let s1 = w.work(3041, 12, "2019-01-06");
    let s2 = w.work(3042, 12, "2020-01-06");
    w.map(s1, 304, 1, 1);
    w.map(s2, 304, 2, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    rate(&w.db, s1, Some(10));
    w.fake.st.lock().unwrap().season_not_found = true;
    let p = prepare(&w.db, &w.trakt, s1);
    assert!(p.ops.contains(&WriteOp::SetShowRating { value: 8 }));
    assert!(matches!(confirm_live(&w.db, &w.trakt, &p).unwrap(), Outcome::Partial { .. }));
    assert_eq!(w.show_rating_posts(), 0, "no show rating without the season rating on Trakt");
    assert_eq!((w.fake.season_rating(304, 1), w.fake.show_rating(304)), (None, Some(5)));

    // second repro: the session is stopped before anything went out; the other
    // entry of the same show must not get a show rating from it
    w.fake.st.lock().unwrap().season_not_found = false;
    for h in store::holds(&w.db).unwrap() {
        gate::release_hold(&w.db, h.id).unwrap();
    }
    let p = prepare(&w.db, &w.trakt, s1);
    let other = w.other();
    w.fake.hook("/sync/ratings/shows", Method::Get, move || assert!(gate::abort(&other).unwrap()));
    assert!(matches!(confirm_live(&w.db, &w.trakt, &p).unwrap(), Outcome::Cancelled { .. }));
    match sync::prepare_plan(&w.db, &w.trakt, s2).unwrap() {
        Prepared::Plan { plan } => panic!("nothing was written, nothing is owed: {:?}", plan.ops),
        _ => {}
    }
    assert_eq!(w.show_rating_posts(), 0);
    assert_eq!(w.fake.show_rating(304), Some(5));
}

// ------------------------------------------------------------------ 2H5

/// 2H5: S1 8 was accepted but Trakt's rating reads lag. Then S2 is rated 10.
/// The mean must never be taken from a read that misses S1: no show rating
/// until S1 shows up; then 9.
#[test]
fn h2_5_a_season_rating_not_yet_visible_holds_back_the_show_rating() {
    let w = world();
    rated_show(&w, 305, 2, Some(5));
    let s1 = w.work(3051, 12, "2019-01-06");
    let s2 = w.work(3052, 12, "2020-01-06");
    w.map(s1, 305, 1, 1);
    w.map(s2, 305, 2, 1);
    live_on(&w.db);
    show_rating_on(&w.db);
    w.fake.st.lock().unwrap().ratings_lag = true;
    rate(&w.db, s1, Some(8));
    sync_now(&w, s1);
    rate(&w.db, s2, Some(10));
    let p = prepare(&w.db, &w.trakt, s2);
    assert!(!p.ops.iter().any(|o| matches!(o, WriteOp::SetShowRating { .. })), "{:?}", p.ops);
    confirm_live(&w.db, &w.trakt, &p).unwrap();
    assert_eq!(w.show_rating_posts(), 0, "never 8 or 10 from a read that misses a season");
    assert_eq!(w.fake.show_rating(305), Some(5));
    w.fake.catch_up();
    sync_now(&w, s2);
    assert_eq!(w.fake.show_rating(305), Some(9));
}

// ------------------------------------------------------------------ 2H6

// ------------------------------------------------------------------ 2H7

/// 2H7: two different shows both premiere around the date (ambiguous); the
/// table names the second one. The table does not pick between them.
#[test]
fn h2_7_the_table_never_settles_an_ambiguous_date_match() {
    let s = Subject { name: "短い".into(), date: Some("2026-07-08".into()), platform: "TV".into(), eps: Some(12), ..Default::default() };
    let right = show(62, "Right");
    let cat = Cat {
        search: HashMap::from([("短い".to_string(), vec![show(61, "Wrong"), right.clone()])]),
        seasons: HashMap::from([(61, vec![season_of(1, weekly("2026-07-07", 12))]), (62, vec![season_of(1, weekly("2026-07-08", 12))])]),
    };
    let v = mapping::date_match(&cat, &s, &mut MatchLog::default()).unwrap();
    let h = TableHint { kind: Kind::Show, id: 62, season: Some(1), source: "Fribb".into() };
    let checked = mapping::check(&cat, &right, s.date.as_deref().and_then(mapping::parse_date), s.eps, true).unwrap().unwrap();
    let r = mapping::resolve("TV", &v, Some(&h), Some(&checked));
    assert_eq!(r.status, MapStatus::Uncertain, "{:?}", r.reasons);
}

/// 2H7: one show, two regular seasons premiering the same day.
#[test]
fn h2_7_two_seasons_on_the_same_date_go_to_a_person() {
    let s = Subject { name: "短い".into(), date: Some("2026-07-08".into()), platform: "TV".into(), eps: Some(12), ..Default::default() };
    let cat = Cat {
        search: HashMap::from([("短い".to_string(), vec![show(62, "Right")])]),
        seasons: HashMap::from([(62, vec![season_of(2, weekly("2026-07-08", 12)), season_of(1, weekly("2026-07-08", 12))])]),
    };
    let v = mapping::date_match(&cat, &s, &mut MatchLog::default()).unwrap();
    assert!(!matches!(v, DateVerdict::Auto { .. }), "{v:?}");
}

// ------------------------------------------------------------------ 2H8

/// 2H8: the work page showed uncertain mapping A; meanwhile it was
/// recomputed to uncertain B. "這個對照沒錯，確認" on the old page is a
/// confirmation of A: refused, B is not approved.
#[test]
fn h2_8_a_confirmation_is_for_the_mapping_that_was_shown() {
    let w = world();
    let work = w.work(308, 12, "2019-01-06");
    rated_show(&w, 3082, 1, None);
    w.map(work, 3081, 1, 1);
    let shown = store::set_mapping_status(&w.db, work, MapStatus::Uncertain, None).unwrap();
    w.map(work, 3082, 1, 1);
    store::set_mapping_status(&w.db, work, MapStatus::Uncertain, None).unwrap();
    let err = sync::confirm_mapping(&w.db, work, shown.version).unwrap_err();
    assert!(format!("{err:#}").contains("改過了"), "{err:#}");
    assert_eq!(store::mapping(&w.db, work).unwrap().unwrap().status, MapStatus::Uncertain);
    store::add_event(&w.db, work, 1, EpisodeEvent::MarkWatched, None).unwrap();
    live_on(&w.db);
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, work).unwrap(), Prepared::NoPlan { .. }));
    assert!(w.fake.plays(3082, 1, 1).is_empty());
    // confirming what is shown now works
    let now = store::mapping(&w.db, work).unwrap().unwrap();
    assert_eq!(sync::confirm_mapping(&w.db, work, now.version).unwrap().status, MapStatus::Manual);
}

// ------------------------------------------------------------------ 2H9

/// 2H9: a 2019 work with 26 Bangumi episodes on a Trakt season of 12 that
/// aired years ago, not marked ended. Air status unknown: never exception E1,
/// the counts do not fit, nothing is written; an automatic mapping goes to
/// the owner.
#[test]
fn h2_9_an_old_show_whose_counts_do_not_fit_is_not_written() {
    let w = world();
    let work = w.work(309, 26, "2019-01-06");
    rated_show(&w, 309, 1, None);
    w.map(work, 309, 1, 1);
    store::add_event(&w.db, work, 1, EpisodeEvent::MarkWatched, None).unwrap();
    live_on(&w.db);
    match sync::prepare_plan(&w.db, &w.trakt, work).unwrap() {
        Prepared::Plan { plan } => panic!("wrote {:?}", plan.ops),
        other => assert!(format!("{other:?}").contains("放不進"), "{other:?}"),
    }
    assert_eq!(store::mapping(&w.db, work).unwrap().unwrap().air_status, "unknown");
    // the same mapping found automatically: demoted, the owner has to look
    let mut row = manual_row(309, 1, 1);
    row.status = MapStatus::Auto;
    store::save_mapping(&w.db, work, &row).unwrap();
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, work).unwrap(), Prepared::NoPlan { .. }));
    let m = store::mapping(&w.db, work).unwrap().unwrap();
    assert_eq!(m.status, MapStatus::Uncertain);
    assert!(m.reasons.iter().any(|r| r.contains("播出狀態不明")) && m.reasons.iter().any(|r| r.contains("集數對不上")), "{:?}", m.reasons);
    assert_eq!(w.posts().len(), 0);
}

// ------------------------------------------------------------------ 2H10

/// 2H10: a movie folder with `Movie - 01.mkv` and `Trailer.mkv`. Playing the
/// trailer to the end records nothing: a video without an episode number is
/// never the feature (owner decision 6).
#[test]
fn h2_10_a_video_without_a_number_is_never_the_feature() {
    let w = world();
    let work = store::upsert_work(&w.db, &NewWork { bgm_id: Some(310), name: "Movie".into(), platform: "剧场版".into(), ..Default::default() }).unwrap();
    store::save_mapping(&w.db, work, &anime_core::store::MappingRow { kind: Some(Kind::Movie), ..manual_row(310, 1, 1) }).unwrap();
    let folder = store::add_folder(&w.db, &w.dir.path().to_string_lossy(), Some(work)).unwrap();
    let mut ids = vec![];
    for name in ["Movie - 01.mkv", "Trailer.mkv"] {
        let path = w.dir.path().join(name);
        std::fs::write(&path, b"x").unwrap();
        ids.push(store::upsert_file(&w.db, folder, &path.to_string_lossy(), 1, anime_core::library::episode_of(name), &serde_json::json!({})).unwrap());
    }
    let play = store::begin_play(&w.db, ids[1]).unwrap();
    assert!(matches!(store::end_play(&w.db, &play.token, Some(100.0)).unwrap(), PlayEnd::NotRecorded { .. }));
    assert!(store::events(&w.db, work).unwrap().is_empty(), "the trailer is not the movie");
    live_on(&w.db);
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, work).unwrap(), Prepared::NothingToWrite { .. }));
    assert_eq!(w.posts().len(), 0);
    // the numbered file is the movie
    let play = store::begin_play(&w.db, ids[0]).unwrap();
    assert!(matches!(store::end_play(&w.db, &play.token, Some(100.0)).unwrap(), PlayEnd::Recorded { episode: 1, watched: true, .. }));
}

// ------------------------------------------------------------------ 2H11

/// 2H11: mpv plays work A's episode 1; A is removed and B added — SQLite
/// gives B A's id. When the old player ends, nothing is recorded for B. The
/// same for a folder bound to another work, or a file replaced, mid-play.
#[test]
fn h2_11_a_finished_player_never_records_into_another_work() {
    let w = world();
    rated_show(&w, 311, 1, None);
    let a = w.work(3111, 12, "2019-01-06");
    let video = w.dir.path().join("01.mkv");
    std::fs::write(&video, b"x").unwrap();
    let file_of = |work: i64| {
        let folder = store::add_folder(&w.db, &w.dir.path().to_string_lossy(), Some(work)).unwrap();
        store::set_folder_work(&w.db, folder, Some(work)).unwrap();
        store::upsert_file(&w.db, folder, &video.to_string_lossy(), 1, Some(1), &serde_json::json!({})).unwrap()
    };
    let f = file_of(a);
    let play = store::begin_play(&w.db, f).unwrap();
    store::delete_work(&w.db, a).unwrap();
    let b = w.work(3112, 12, "2019-01-06");
    assert_eq!(b, a, "SQLite handed the id on");
    w.map(b, 311, 1, 1);
    file_of(b);
    assert!(matches!(store::end_play(&w.db, &play.token, Some(100.0)).unwrap(), PlayEnd::Discarded { .. }));
    assert!(store::events(&w.db, b).unwrap().is_empty());
    live_on(&w.db);
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, b).unwrap(), Prepared::NothingToWrite { .. }));
    assert!(w.fake.plays(311, 1, 1).is_empty());

    // the folder is bound to another work while mpv plays
    let f = store::files_of_work(&w.db, b).unwrap()[0].id;
    let play = store::begin_play(&w.db, f).unwrap();
    let c = w.work(3113, 12, "2019-01-06");
    store::set_folder_work(&w.db, store::file(&w.db, f).unwrap().folder_id, Some(c)).unwrap();
    assert!(matches!(store::end_play(&w.db, &play.token, Some(100.0)).unwrap(), PlayEnd::Discarded { .. }));
    // the file is replaced while mpv plays
    let play = store::begin_play(&w.db, f).unwrap();
    std::fs::write(&video, b"a different, longer file").unwrap();
    assert!(matches!(store::end_play(&w.db, &play.token, Some(100.0)).unwrap(), PlayEnd::Discarded { .. }));
    assert!(store::events(&w.db, c).unwrap().is_empty());
}

// ------------------------------------------------------------------ Mediums

/// 2M1: the app crashed mid-send and is started again at once: the session
/// is recovered right away (its OS lock died with the process), not after a
/// lease runs out.
#[test]
fn h2_m1_a_crash_is_recovered_at_once() {
    let (w, work) = one_episode_world(321);
    let p = prepare(&w.db, &w.trakt, work);
    {
        let dead = w.other();
        dead.set_session_guard(false).unwrap();
        assert!(store::claim_plan(&dead, p.id).unwrap());
        dead.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, ?1, ?2, 'n')", rusqlite::params![p.id, OWNER]).unwrap();
    }
    assert!(busy(store::set_shelf(&w.db, work, Some(Shelf::Want))), "the stale row still locks a write that skips the check");
    // the next command (or the next start) finds the lock free and recovers
    assert!(!gate::sending(&w.db).unwrap());
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "interrupted");
    store::set_shelf(&w.db, work, Some(Shelf::Want)).unwrap();
}

/// 2M3: the owner deletes a play on the Trakt website after the app wrote
/// it. The app's own send is no evidence any more: it can be offered again.
#[test]
fn h2_m3_a_play_deleted_on_trakt_can_be_written_again() {
    let (w, work) = one_episode_world(323);
    live_on(&w.db);
    sync_now(&w, work);
    assert_eq!(w.fake.plays(323, 1, 1).len(), 1);
    assert!(store::holds(&w.db).unwrap().is_empty(), "the read-back after the send confirmed it");
    w.fake.st.lock().unwrap().history.clear();
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, work).unwrap(), Prepared::Plan { .. }));
}
