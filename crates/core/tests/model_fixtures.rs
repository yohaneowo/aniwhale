//! State machine + write rules on labelled fixtures.
//!
//! * conflicts.json: the prototype's 30 conflict fixtures (labels written before
//!   the planner ran); must still match 100 %.
//! * exceptions.json: the two owner-approved exceptions and the episode-list check.
//!
//! Every set is run twice: applying run 1 to a simulated Trakt must leave
//! nothing for run 2 (no duplicate plays), and no request is ever made.
//! The prototype's answers include the show rating, so the fixtures run with
//! the (optional, default off) show-rating write switched on; the default is
//! tested separately below.

mod model_cases;

use anime_core::model::*;
use model_cases::{load, opts, run};
use serde_json::json;

#[test]
fn prototype_30_conflict_fixtures() {
    let cases = load("model/conflicts.json");
    let s = run(&cases);
    assert_eq!(s.cases, 30);
    assert!(s.mismatches.is_empty(), "{}", s.mismatches.join("\n"));
    assert_eq!(s.matched, 30);
    assert_eq!(s.run2_ops, 0);
    println!("conflicts: {}/{} match, run1 ops {}, run2 ops {}", s.matched, s.cases, s.run1_ops, s.run2_ops);
}

#[test]
fn exception_fixtures() {
    let cases = load("model/exceptions.json");
    let mut ids: Vec<_> = cases.iter().map(|c| c.id.as_u64().unwrap()).collect();
    ids.sort_unstable();
    assert_eq!(ids, (101..=108).chain(201..=210).collect::<Vec<u64>>());
    let s = run(&cases);
    assert!(s.mismatches.is_empty(), "{}", s.mismatches.join("\n"));
    assert_eq!(s.matched, s.cases);
    println!("exceptions: {}/{} match, run1 ops {}, run2 ops {}", s.matched, s.cases, s.run1_ops, s.run2_ops);
}

#[test]
fn airing_rule_without_exception_one_would_block_new_shows() {
    // ADR row 3 as written: still airing → only watchlist. With E1 and a known
    // episode list the watched episode is written.
    let mut m: Mapping = serde_json::from_value(json!({"status": "auto", "kind": "show", "trakt_id": 1, "season": 1,
        "unit_eps": null, "trakt_season_eps": 3, "airing": true}))
    .unwrap();
    let local = vec![LocalEvent { ep: 1, event: EpisodeEvent::Progress(90.0), at: Some("2026-11-27T12:00:00Z".into()) }];
    assert!(plan(&m, &TraktState::default(), None, &local, &Options::default()).ops.is_empty());
    m.trakt_aired = Some([1, 2, 3].into_iter().collect());
    let p = plan(&m, &TraktState::default(), None, &local, &Options::default());
    assert_eq!(p.ops, vec![WriteOp::AddHistory { season: 1, episodes: vec![1], watched_at: [(1, "2026-11-27T12:00:00Z".to_string())].into_iter().collect() }]);
}

/// Owner decision 4 (2026-11-27): writing the show rating is optional and off
/// by default. Off, only the season rating is written and the show rating is
/// listed for the owner to set on the Trakt website.
#[test]
fn show_rating_is_only_suggested_by_default() {
    let m: Mapping = serde_json::from_value(json!({"status": "auto", "kind": "show", "trakt_id": 1, "season": 1, "unit_eps": 12, "trakt_season_eps": 12})).unwrap();
    let t = TraktState { watched: (1..=12).collect(), rating: Some(6), show_rating: Some(6), other_season_ratings: [(2, 7)].into_iter().collect(), ..Default::default() };
    let local = vec![LocalEvent { ep: 1, event: EpisodeEvent::Rate(9), at: None }];
    let p = plan(&m, &t, None, &local, &Options::default());
    assert_eq!(p.ops, vec![WriteOp::SetSeasonRating { season: 1, value: 9 }]);
    assert_eq!(p.manual.len(), 1);
    assert!(p.manual[0].contains("8 分") && p.manual[0].contains("需要你到 Trakt 網站自己設定"), "{:?}", p.manual);
    // switched on: the same case writes it (fixture #12)
    assert!(plan(&m, &t, None, &local, &opts(ShowOrigin::Unknown)).ops.contains(&WriteOp::SetShowRating { value: 8 }));
}

/// 2H9: air status unknown never uses exception E1, and the count must fit.
#[test]
fn unknown_air_status_is_not_exception_one() {
    let m: Mapping = serde_json::from_value(json!({"status": "manual", "kind": "show", "trakt_id": 1, "season": 1, "unit_eps": 26,
        "trakt_season_eps": 12, "trakt_aired": (1..=12).collect::<Vec<u32>>(), "air_unknown": true}))
    .unwrap();
    let local = vec![LocalEvent { ep: 1, event: EpisodeEvent::MarkWatched, at: None }];
    let p = plan(&m, &TraktState::default(), None, &local, &Options::default());
    assert!(p.ops.is_empty(), "26 episodes do not fit 12: {:?} {:?}", p.ops, p.notes);
    // the same mapping with evidence that it airs now: E1 writes the aired episode
    let airing = Mapping { air_unknown: false, airing: true, ..m };
    assert_eq!(plan(&airing, &TraktState::default(), None, &local, &Options::default()).ops.len(), 1);
}
