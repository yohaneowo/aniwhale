//! Runs labelled model fixtures: the planner's answer for each case, then a
//! second run on the simulated result (which must want nothing).
#![allow(dead_code)]

use anime_core::model::*;
use serde_json::{json, Value};

pub struct Case {
    pub id: Value,
    pub desc: String,
    pub mapping: Mapping,
    pub trakt: TraktState,
    pub bgm: Option<BgmState>,
    pub local: Vec<LocalEvent>,
    pub origin: ShowOrigin,
    pub expected: Option<Vec<WriteOp>>,
    pub expected_origin: Option<ShowOrigin>,
}

/// Fixture notation (unchanged since the prototype): `show_rating_origin`
/// absent = nothing recorded, null = "there was no show rating", n = n.
pub fn origin_from(v: Option<&Value>) -> ShowOrigin {
    match v.and_then(|b| b.get("show_rating_origin")) {
        None => ShowOrigin::Unknown,
        Some(o) => ShowOrigin::from_rating(o.as_u64().map(|n| n as u8)),
    }
}

pub fn opts(origin: ShowOrigin) -> Options {
    Options { write_show_rating: true, origin, show_rating_owed: false }
}

pub fn parse_case(c: &Value) -> Case {
    let mut m = json!({"status": "auto", "kind": "show", "trakt_id": 1000, "season": 1, "episode_start": 1,
                       "unit_eps": 12, "trakt_season_eps": 12});
    if let Some(over) = c.get("mapping").and_then(|v| v.as_object()) {
        for (k, v) in over {
            m[k] = v.clone();
        }
    }
    Case {
        id: c["id"].clone(),
        desc: c.get("desc").and_then(|d| d.as_str()).unwrap_or("").to_string(),
        mapping: serde_json::from_value(m).expect("mapping"),
        trakt: serde_json::from_value(c.get("trakt").cloned().unwrap_or(json!({}))).expect("trakt"),
        bgm: c.get("bgm").map(|b| serde_json::from_value(b.clone()).expect("bgm")),
        local: serde_json::from_value(c.get("local").cloned().unwrap_or(json!([]))).expect("local"),
        origin: origin_from(c.get("book")),
        expected: c.get("expected").map(|e| {
            let mut v: Vec<WriteOp> = serde_json::from_value(e.clone()).expect("expected");
            v.sort();
            v
        }),
        expected_origin: c.get("expected_book").map(|b| origin_from(Some(b))),
    }
}

pub fn load(path: &str) -> Vec<Case> {
    let text = std::fs::read_to_string(format!("{}/tests/fixtures/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    v["cases"].as_array().unwrap().iter().map(parse_case).collect()
}

pub struct Summary {
    pub cases: usize,
    pub matched: usize,
    pub run1_ops: usize,
    pub run2_ops: usize,
    pub mismatches: Vec<String>,
}

pub fn run(cases: &[Case]) -> Summary {
    let mut s = Summary { cases: cases.len(), matched: 0, run1_ops: 0, run2_ops: 0, mismatches: vec![] };
    for c in cases {
        let p1 = plan(&c.mapping, &c.trakt, c.bgm.as_ref(), &c.local, &opts(c.origin));
        s.run1_ops += p1.ops.len();
        // the origin the write session records once run 1 is written (ADR §3)
        let origin1 = origin_after(c.origin, &c.trakt, c.mapping.season, &p1.ops);
        let ok = c.expected.as_ref().is_some_and(|e| *e == p1.ops) && c.expected_origin.map_or(true, |o| o == origin1);
        if ok {
            s.matched += 1;
        } else {
            s.mismatches.push(format!(
                "#{} {}\n  expected {:?} origin {:?}\n  got      {:?} origin {:?}\n  notes {:?}",
                c.id, c.desc, c.expected, c.expected_origin, p1.ops, origin1, p1.notes
            ));
        }
        let t2 = apply(&c.trakt, &p1.ops);
        // an in-app season rating written in run 1 leaves the show rating owed
        // until it matches (R5; the app plans without Bangumi, so every season
        // rating it writes comes from an in-app rating)
        let rated_in_app = c.local.iter().any(|e| matches!(e.event, EpisodeEvent::Rate(_) | EpisodeEvent::Unrate));
        let owed = rated_in_app && p1.ops.iter().any(|o| matches!(o, WriteOp::SetSeasonRating { .. } | WriteOp::RemoveSeasonRating { .. }));
        let p2 = plan(&c.mapping, &t2, c.bgm.as_ref(), &c.local, &Options { show_rating_owed: owed, ..opts(origin1) });
        s.run2_ops += p2.ops.len();
        if !p2.ops.is_empty() {
            s.mismatches.push(format!("#{} second run still wants {:?}", c.id, p2.ops));
        }
    }
    s
}
