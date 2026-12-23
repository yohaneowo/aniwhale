//! Trakt write requests.
//!
//! [`bodies`] is pure: it turns a plan into the exact JSON bodies, which the
//! review screen shows and the dry run records. [`Trakt::post_sync`] is the only
//! code in the app that POSTs to Trakt's `/sync/*` endpoints; it is
//! crate-private and only [`crate::gate`] calls it (enforced by the
//! `no_other_write_paths` test in `tests/gate.rs`).
//!
//! Body shapes follow the Trakt API blueprint and match what yohaneowo-admin
//! sends (`trakt_write.py`, `anime_recommend.py`): season-level watchlist,
//! per-episode history with `watched_at`.

use super::{Trakt, API};
use crate::http::{Method, Request};
use crate::model::{Atom, Kind, WriteOp};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const SYNC_HISTORY: &str = "/sync/history";
pub const SYNC_RATINGS: &str = "/sync/ratings";
pub const SYNC_RATINGS_REMOVE: &str = "/sync/ratings/remove";
pub const SYNC_WATCHLIST: &str = "/sync/watchlist";
/// The only paths `post_sync` accepts.
pub const WRITE_PATHS: &[&str] = &[SYNC_HISTORY, SYNC_RATINGS, SYNC_RATINGS_REMOVE, SYNC_WATCHLIST];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub kind: Kind,
    pub trakt_id: u64,
    /// for display only
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Body {
    pub path: String,
    pub body: Value,
}

fn ids(t: &Target) -> Value {
    json!({"trakt": t.trakt_id})
}

/// The request bodies for one work's ops, in a fixed order.
pub fn bodies(t: &Target, ops: &[WriteOp]) -> Vec<Body> {
    parts(t, ops).into_iter().map(|(b, _)| b).collect()
}

/// Each request body with the items it carries (journal, reconcile holds).
pub fn parts(t: &Target, ops: &[WriteOp]) -> Vec<(Body, Vec<Atom>)> {
    let mut out = vec![];
    let key = if t.kind == Kind::Movie { "movies" } else { "shows" };
    let atoms_of = |pick: fn(&WriteOp) -> bool| -> Vec<Atom> { ops.iter().filter(|o| pick(o)).flat_map(|o| o.atoms()).collect() };

    // history: every episode in one request
    let mut seasons: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
    let mut movie_history: Option<Value> = None;
    for op in ops {
        match op {
            WriteOp::AddHistory { season, episodes, watched_at } => {
                for e in episodes {
                    let mut ep = Map::new();
                    ep.insert("number".into(), json!(e));
                    if let Some(w) = watched_at.get(e) {
                        ep.insert("watched_at".into(), json!(w));
                    }
                    seasons.entry(*season).or_default().push(Value::Object(ep));
                }
            }
            WriteOp::AddMovieHistory { watched_at } => {
                let mut m = Map::new();
                m.insert("ids".into(), ids(t));
                if let Some(w) = watched_at {
                    m.insert("watched_at".into(), json!(w));
                }
                movie_history = Some(Value::Object(m));
            }
            _ => {}
        }
    }
    if !seasons.is_empty() {
        let s: Vec<Value> = seasons.into_iter().map(|(n, eps)| json!({"number": n, "episodes": eps})).collect();
        out.push((
            Body { path: SYNC_HISTORY.into(), body: json!({"shows": [{"ids": ids(t), "seasons": s}]}) },
            atoms_of(|o| matches!(o, WriteOp::AddHistory { .. })),
        ));
    }
    if let Some(m) = movie_history {
        out.push((Body { path: SYNC_HISTORY.into(), body: json!({"movies": [m]}) }, atoms_of(|o| matches!(o, WriteOp::AddMovieHistory { .. }))));
    }

    // watchlist, then ratings: season/movie first, the show rating last (ADR §3 order)
    let one = |op: &WriteOp| -> Option<Body> {
        Some(match op {
            WriteOp::AddWatchlist { season } => {
                Body { path: SYNC_WATCHLIST.into(), body: json!({"shows": [{"ids": ids(t), "seasons": [{"number": season}]}]}) }
            }
            WriteOp::AddMovieWatchlist => Body { path: SYNC_WATCHLIST.into(), body: json!({"movies": [{"ids": ids(t)}]}) },
            WriteOp::SetSeasonRating { season, value } => Body {
                path: SYNC_RATINGS.into(),
                body: json!({"shows": [{"ids": ids(t), "seasons": [{"number": season, "rating": value}]}]}),
            },
            WriteOp::RemoveSeasonRating { season } => {
                Body { path: SYNC_RATINGS_REMOVE.into(), body: json!({"shows": [{"ids": ids(t), "seasons": [{"number": season}]}]}) }
            }
            WriteOp::SetMovieRating { value } => Body { path: SYNC_RATINGS.into(), body: json!({key: [{"ids": ids(t), "rating": value}]}) },
            WriteOp::RemoveMovieRating => Body { path: SYNC_RATINGS_REMOVE.into(), body: json!({key: [{"ids": ids(t)}]}) },
            WriteOp::SetShowRating { value } => Body { path: SYNC_RATINGS.into(), body: json!({"shows": [{"ids": ids(t), "rating": value}]}) },
            WriteOp::RemoveShowRating => Body { path: SYNC_RATINGS_REMOVE.into(), body: json!({"shows": [{"ids": ids(t)}]}) },
            WriteOp::AddHistory { .. } | WriteOp::AddMovieHistory { .. } => return None,
        })
    };
    let order = |op: &WriteOp| match op {
        WriteOp::AddWatchlist { .. } | WriteOp::AddMovieWatchlist => 0,
        WriteOp::SetShowRating { .. } | WriteOp::RemoveShowRating => 2,
        _ => 1,
    };
    for rank in 0..3 {
        for op in ops.iter().filter(|o| order(o) == rank) {
            if let Some(b) = one(op) {
                out.push((b, op.atoms()));
            }
        }
    }
    out
}

/// The items a request body carries (the inverse of [`parts`] for every
/// item that can be held): for a journal row an older version wrote
/// without its items (review 3H1).
pub fn atoms_of_body(path: &str, body: &Value) -> Vec<Atom> {
    let mut out = vec![];
    let rating = |v: &Value| v["rating"].as_u64().map(|r| r as u8);
    let num = |v: &Value| v["number"].as_u64().map(|n| n as u32);
    for m in body["movies"].as_array().into_iter().flatten() {
        match path {
            SYNC_HISTORY => out.push(Atom::MovieHistory { watched_at: m["watched_at"].as_str().map(String::from) }),
            SYNC_RATINGS => out.extend(rating(m).map(|value| Atom::MovieRating { value })),
            SYNC_RATINGS_REMOVE => out.push(Atom::RemoveMovieRating),
            _ => {}
        }
    }
    for s in body["shows"].as_array().into_iter().flatten() {
        let seasons = s["seasons"].as_array();
        match path {
            SYNC_HISTORY => {
                for se in seasons.into_iter().flatten() {
                    let Some(season) = num(se) else { continue };
                    for e in se["episodes"].as_array().into_iter().flatten() {
                        if let Some(episode) = num(e) {
                            out.push(Atom::HistoryEpisode { season, episode, watched_at: e["watched_at"].as_str().map(String::from) });
                        }
                    }
                }
            }
            SYNC_RATINGS => {
                for se in seasons.into_iter().flatten() {
                    if let (Some(season), Some(value)) = (num(se), rating(se)) {
                        out.push(Atom::SeasonRating { season, value });
                    }
                }
                out.extend(rating(s).map(|value| Atom::ShowRating { value }));
            }
            SYNC_RATINGS_REMOVE => match seasons {
                Some(ss) => out.extend(ss.iter().filter_map(num).map(|season| Atom::RemoveSeasonRating { season })),
                None => out.push(Atom::RemoveShowRating),
            },
            _ => {}
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostResult {
    pub path: String,
    pub status: u16,
    pub response: Value,
}

impl PostResult {
    /// Trakt lists items it could not find under `not_found`.
    pub fn not_found_count(&self) -> usize {
        self.response["not_found"]
            .as_object()
            .map(|m| m.values().filter_map(|v| v.as_array()).map(|a| a.len()).sum())
            .unwrap_or(0)
    }
}

impl Trakt {
    /// Send one write. Only the gate's write session calls this;
    /// `before_attempt` runs right before each attempt (429 retries too)
    /// leaves for the network: the owner's "中止送出".
    pub(crate) fn post_sync(&self, body: &Body, before_attempt: &dyn Fn() -> Result<()>) -> Result<PostResult> {
        anyhow::ensure!(WRITE_PATHS.contains(&body.path.as_str()), "refusing to POST to {}", body.path);
        let mut headers = self.headers(true)?;
        headers.push(("Content-Type".into(), "application/json".into()));
        let req = Request { method: Method::Post, url: format!("{API}{}", body.path), headers, body: Some(body.body.clone()) };
        let resp = self.send_paced(req, Some(before_attempt))?;
        let response = resp.json().unwrap_or(Value::Null);
        Ok(PostResult { path: body.path.clone(), status: resp.status, response })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_bodies() {
        let t = Target { kind: Kind::Show, trakt_id: 42, title: "X".into() };
        let ops = vec![
            WriteOp::AddHistory { season: 1, episodes: vec![3, 4], watched_at: BTreeMap::from([(3, "2026-11-27T10:00:00Z".into())]) },
            WriteOp::AddWatchlist { season: 1 },
            WriteOp::SetSeasonRating { season: 1, value: 9 },
            WriteOp::SetShowRating { value: 8 },
        ];
        let b = bodies(&t, &ops);
        assert_eq!(b.len(), 4);
        assert_eq!(b[0].path, "/sync/history");
        assert_eq!(
            b[0].body,
            json!({"shows": [{"ids": {"trakt": 42}, "seasons": [{"number": 1, "episodes": [
                {"number": 3, "watched_at": "2026-11-27T10:00:00Z"}, {"number": 4}]}]}]})
        );
        assert_eq!(b[1].body, json!({"shows": [{"ids": {"trakt": 42}, "seasons": [{"number": 1}]}]}));
        assert_eq!(b[2].body, json!({"shows": [{"ids": {"trakt": 42}, "seasons": [{"number": 1, "rating": 9}]}]}));
        assert_eq!(b[3].path, "/sync/ratings");
        assert_eq!(b[3].body, json!({"shows": [{"ids": {"trakt": 42}, "rating": 8}]}));
    }

    #[test]
    fn movie_bodies() {
        let t = Target { kind: Kind::Movie, trakt_id: 7, title: "M".into() };
        let b = bodies(&t, &[WriteOp::AddMovieHistory { watched_at: None }, WriteOp::RemoveMovieRating]);
        assert_eq!(b[0].body, json!({"movies": [{"ids": {"trakt": 7}}]}));
        assert_eq!(b[1].path, "/sync/ratings/remove");
        assert_eq!(b[1].body, json!({"movies": [{"ids": {"trakt": 7}}]}));
    }

    /// 3H1: a journal row without stored items still yields every held item.
    #[test]
    fn items_read_back_from_bodies() {
        let held = |a: &[Atom]| -> Vec<Atom> {
            let mut v: Vec<Atom> = a.iter().filter(|a| a.hold_key().is_some()).cloned().collect();
            v.sort();
            v
        };
        let show = Target { kind: Kind::Show, trakt_id: 42, title: "X".into() };
        let movie = Target { kind: Kind::Movie, trakt_id: 7, title: "M".into() };
        let cases = [
            (
                &show,
                vec![
                    WriteOp::AddHistory { season: 2, episodes: vec![3, 4], watched_at: BTreeMap::from([(3, "2026-11-27T10:00:00Z".into())]) },
                    WriteOp::AddWatchlist { season: 2 },
                    WriteOp::SetSeasonRating { season: 2, value: 9 },
                    WriteOp::SetShowRating { value: 8 },
                ],
            ),
            (&show, vec![WriteOp::RemoveSeasonRating { season: 1 }, WriteOp::RemoveShowRating]),
            (&movie, vec![WriteOp::AddMovieHistory { watched_at: Some("2026-11-27T10:00:00Z".into()) }, WriteOp::SetMovieRating { value: 6 }]),
            (&movie, vec![WriteOp::AddMovieWatchlist, WriteOp::RemoveMovieRating]),
        ];
        for (t, ops) in cases {
            for (b, items) in parts(t, &ops) {
                assert_eq!(held(&atoms_of_body(&b.path, &b.body)), held(&items), "{}", b.body);
            }
        }
    }

    #[test]
    fn not_found_counts() {
        let r = PostResult { path: "/sync/history".into(), status: 201, response: json!({"not_found": {"shows": [], "episodes": [{"x": 1}]}}) };
        assert_eq!(r.not_found_count(), 1);
    }
}
