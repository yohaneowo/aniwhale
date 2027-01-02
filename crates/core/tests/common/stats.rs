use anime_core::http::{json_response, Recorder};
use anime_core::model::{Kind, MapStatus, Mapping};
use anime_core::stats::*;
use anime_core::store::Shelf;
use chrono::{DateTime, Utc};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;

pub fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().to_utc()
}

pub fn ep(id: u64, show: u64, season: u32, number: u32, when: &str) -> HistoryItem {
    HistoryItem { id, watched_at: at(when), key: ItemKey::Episode { show, season, number }, title: format!("show{show}") }
}

pub fn snapshot(history: Vec<HistoryItem>) -> Snapshot {
    Snapshot { account: "u1".into(), fetched_at: at("2026-11-29T13:00:00Z"), activities: Activities::default(), history, ratings: vec![], skipped: 0 }
}

pub fn work(id: i64, title: &str, shelf: Option<Shelf>, eps: Option<u32>, mapping: Option<Mapped>) -> ShelfWork {
    ShelfWork {
        id,
        title: title.into(),
        shelf,
        eps,
        mapping_status: mapping.as_ref().map(|_| MapStatus::Manual),
        mapping,
        local_watched: BTreeSet::new(),
        local_at: Default::default(),
        last_local_at: None,
    }
}

pub fn build(range: Range, s: &Snapshot, works: &[ShelfWork]) -> Dashboard {
    let now = DateTime::parse_from_rfc3339("2026-11-29T21:30:00+08:00").unwrap(); // Taipei
    dashboard(range, Scope::Shelf, Inputs { snapshot: Some(s), works, resume: vec![], now, logged_in: true })
}

pub fn mapping_with_special() -> Mapping {
    Mapping {
        status: MapStatus::Manual,
        kind: Kind::Show,
        trakt_id: 44,
        season: 1,
        episode_start: 1,
        unit_eps: Some(13),
        trakt_season_eps: Some(12),
        target_eps: None,
        trakt_aired: Some((1..=12).collect()),
        airing: false,
        air_unknown: false,
    }
}

/// A short Trakt: activities, two pages of episodes, no movies, no ratings.
/// `hook` sees every request's path before it is answered (and may block).
pub fn stand_in(episodes: [u32; 2], hook: impl Fn(&str) + Send + std::marker::Sync + 'static) -> Arc<Recorder> {
    Arc::new(Recorder::new(move |r| {
        let path = r.url.trim_start_matches("https://api.trakt.tv");
        hook(path);
        if path.starts_with("/sync/last_activities") {
            return json_response(200, json!({"episodes": {"watched_at": "a1"}}));
        }
        if path.starts_with("/sync/history/episodes") {
            let page = usize::from(path.contains("page=2"));
            let mut resp = json_response(
                200,
                json!([{"id": page + 1, "watched_at": "2026-10-05T12:00:00Z", "type": "episode", "episode": {"season": 1, "number": episodes[page]}, "show": {"title": "S", "ids": {"trakt": 42}}}]),
            );
            resp.headers.push(("X-Pagination-Page-Count".into(), "2".into()));
            return resp;
        }
        json_response(200, json!([]))
    }))
}
