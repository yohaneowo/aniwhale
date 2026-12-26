//! Bangumi, read-only: the weekly airing calendar and public subject info.
//!
//! User-Agent per https://github.com/bangumi/api/blob/master/docs-raw/user%20agent.md :
//! developer id + app name, plus a version because the app is distributed.
//! No Bangumi token is used; nothing is ever written to Bangumi.

use crate::db::Db;
use crate::http::{Http, Method, Request};
use crate::store::NewWork;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex, OnceLock, Weak};

pub const API: &str = "https://api.bgm.tv";
pub const USER_AGENT: &str = concat!("yohaneowo/anime-desktop/", env!("CARGO_PKG_VERSION"), " (Windows)");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalendarItem {
    pub id: u64,
    pub name: String,
    pub name_cn: String,
    pub air_date: Option<String>,
    pub image: String,
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalendarDay {
    /// 1 = Monday … 7 = Sunday (Bangumi's numbering)
    pub weekday: u32,
    pub label: String,
    pub items: Vec<CalendarItem>,
}

fn get(http: &dyn Http, path: &str) -> Result<Value> {
    let req = Request {
        method: Method::Get,
        url: format!("{API}{path}"),
        headers: vec![("User-Agent".into(), USER_AGENT.into()), ("Accept".into(), "application/json".into())],
        body: None,
    };
    let resp = http.send(&req)?;
    if !resp.ok() {
        bail!("Bangumi GET {path} → HTTP {}", resp.status);
    }
    resp.json().with_context(|| format!("Bangumi {path}"))
}

fn image_of(v: &Value) -> String {
    let i = &v["images"];
    for k in ["common", "medium", "large", "small"] {
        if let Some(s) = i[k].as_str().filter(|s| !s.is_empty()) {
            return s.replacen("http://", "https://", 1);
        }
    }
    String::new()
}

pub fn parse_calendar(v: &Value) -> Vec<CalendarDay> {
    let mut days: Vec<CalendarDay> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| CalendarDay {
            weekday: d["weekday"]["id"].as_u64().unwrap_or(0) as u32,
            label: d["weekday"]["cn"].as_str().unwrap_or("").to_string(),
            items: d["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|it| {
                    Some(CalendarItem {
                        id: it["id"].as_u64()?,
                        name: it["name"].as_str().unwrap_or("").to_string(),
                        name_cn: it["name_cn"].as_str().unwrap_or("").to_string(),
                        air_date: it["air_date"].as_str().filter(|s| !s.is_empty()).map(String::from),
                        image: image_of(it),
                        score: it["rating"]["score"].as_f64(),
                    })
                })
                .collect(),
        })
        .collect();
    days.sort_by_key(|d| d.weekday);
    days
}

/// `GET /calendar`: this season's airing anime by weekday.
pub fn calendar(http: &dyn Http) -> Result<Vec<CalendarDay>> {
    let days = get(http, "/calendar")?;
    if !days.is_array() {
        bail!("Bangumi /calendar 回應不是陣列");
    }
    Ok(parse_calendar(&days))
}

const CALENDAR_KEY: &str = "bangumi_calendar";
const CALENDAR_TTL_HOURS: i64 = 6;

#[derive(Clone, Debug, Serialize)]
pub struct Calendar {
    pub fetched_at: String,
    pub days: Vec<CalendarDay>,
    pub stale: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CalendarLoad {
    /// Return any usable saved list immediately, fetching only on a miss.
    Load,
    /// Another window may already have refreshed the expired list.
    Revalidate,
    /// Explicit reload, even inside the TTL.
    Refresh,
}

type CalendarRequest = OnceLock<Result<Calendar, String>>;

/// One per app data directory. Only overlapping callers share a GET and cache write.
#[derive(Default)]
pub struct CalendarLoader {
    pending: Mutex<Weak<CalendarRequest>>,
}

impl CalendarLoader {
    pub fn load(&self, db: &Db, http: &dyn Http, mode: CalendarLoad) -> Result<Calendar, String> {
        let request = {
            let mut pending = self.pending.lock().unwrap();
            pending.upgrade().filter(|r| r.get().is_none()).unwrap_or_else(|| {
                let request = Arc::new(CalendarRequest::new());
                *pending = Arc::downgrade(&request);
                request
            })
        };
        let cached = db.cache_get(CALENDAR_KEY).map_err(|e| e.to_string())?.and_then(|(value, fetched_at)| {
            let at = chrono::DateTime::parse_from_rfc3339(&fetched_at).ok()?;
            let stale = chrono::Utc::now().signed_duration_since(at).num_hours() >= CALENDAR_TTL_HOURS;
            Some(Calendar { fetched_at, days: serde_json::from_str(&value).ok()?, stale })
        });
        match cached {
            Some(saved) if matches!(mode, CalendarLoad::Load) || (!saved.stale && matches!(mode, CalendarLoad::Revalidate)) => Ok(saved),
            fallback => request.get_or_init(|| fetch_calendar(db, http, fallback)).clone(),
        }
    }
}

fn fetch_calendar(db: &Db, http: &dyn Http, saved: Option<Calendar>) -> Result<Calendar, String> {
    match calendar(http) {
        Ok(days) => {
            db.cache_put(CALENDAR_KEY, &serde_json::to_string(&days).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            Ok(Calendar { fetched_at: crate::db::now(), days, stale: false })
        }
        Err(e) => saved.map(|cal| Calendar { stale: true, ..cal }).ok_or_else(|| format!("{e:#}")),
    }
}

pub fn parse_subject(v: &Value) -> Result<NewWork> {
    let id = v["id"].as_i64().context("subject id")?;
    let eps = v["eps"].as_u64().filter(|e| *e > 0).or_else(|| v["total_episodes"].as_u64().filter(|e| *e > 0)).map(|e| e as u32);
    Ok(NewWork {
        bgm_id: Some(id),
        name: v["name"].as_str().unwrap_or("").to_string(),
        name_cn: v["name_cn"].as_str().unwrap_or("").to_string(),
        air_date: v["date"].as_str().filter(|s| !s.is_empty()).map(String::from),
        platform: v["platform"].as_str().unwrap_or("").to_string(),
        eps,
        image_url: image_of(v),
    })
}

/// `GET /v0/subjects/{id}` (public, no token).
pub fn subject(http: &dyn Http, id: u64) -> Result<NewWork> {
    parse_subject(&get(http, &format!("/v0/subjects/{id}"))?)
}

#[cfg(test)]
mod tests {
    use super::CalendarLoad::{Load, Refresh, Revalidate};
    use super::*;
    use crate::http::{json_response, Recorder};
    use serde_json::json;

    fn save_calendar(db: &Db, age_minutes: i64) {
        db.cache_put(CALENDAR_KEY, r#"[{"weekday":1,"label":"saved","items":[]}]"#).unwrap();
        let at = chrono::Utc::now() - chrono::Duration::minutes(age_minutes);
        db.conn.execute("UPDATE cache SET fetched_at = ?1", [at.to_rfc3339()]).unwrap();
    }

    #[test]
    fn calendar_six_hour_boundary_and_explicit_reload() {
        let loader = CalendarLoader::default();
        let http = Recorder::new(|_| json_response(200, json!([{"weekday":{"id":1,"cn":"new"}}])));
        let db = Db::open_in_memory().unwrap();
        save_calendar(&db, 359);
        assert!(!loader.load(&db, &http, Load).unwrap().stale);
        assert_eq!(http.count(Method::Get), 0);
        save_calendar(&db, 360);
        let saved = loader.load(&db, &http, Load).unwrap();
        assert!(saved.stale);
        assert_eq!(saved.days[0].label, "saved");
        assert_eq!(http.count(Method::Get), 0);
        let updated = loader.load(&db, &http, Revalidate).unwrap();
        assert!(!updated.stale);
        assert_eq!(updated.days[0].label, "new");
        assert_eq!(loader.load(&db, &http, Revalidate).unwrap().days, updated.days);
        assert_eq!(http.count(Method::Get), 1);
        loader.load(&db, &http, Refresh).unwrap();
        assert_eq!(http.count(Method::Get), 2);
    }

    #[test]
    fn calendar_miss_or_bad_cache_fetches_once_and_does_not_mask_errors() {
        for value in [None, Some("bad json"), Some("[{}]")] {
            let db = Db::open_in_memory().unwrap();
            if let Some(value) = value {
                db.cache_put(CALENDAR_KEY, value).unwrap();
            }
            let loader = CalendarLoader::default();
            let offline = Recorder::new(|_| json_response(503, json!({})));
            assert!(loader.load(&db, &offline, Load).unwrap_err().contains("503"));
            assert_eq!(offline.count(Method::Get), 1);
            let http = Recorder::new(|_| json_response(200, json!([{"weekday":{"id":1,"cn":"new"}}])));
            assert!(!loader.load(&db, &http, Load).unwrap().stale);
            assert_eq!(loader.load(&db, &http, Load).unwrap().days[0].label, "new");
            assert_eq!(http.count(Method::Get), 1);
        }
    }

    #[test]
    fn calendar_reads_do_not_wait_for_a_slow_get_and_overlapping_reloads_share_its_failure() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let loader = CalendarLoader::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calendar.db");
        let db = Db::open(&path).unwrap();
        save_calendar(&db, 361);
        let saved = db.cache_get(CALENDAR_KEY).unwrap();
        let (started, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let timeout = Duration::from_secs(10);
        let http = Recorder::new(move |_| {
            started.send(()).unwrap();
            blocked.lock().unwrap().recv_timeout(timeout).unwrap();
            json_response(503, json!({}))
        });
        std::thread::scope(|scope| {
            let first = scope.spawn(|| loader.load(&Db::open(&path).unwrap(), &http, Revalidate).unwrap());
            waiting.recv_timeout(timeout).unwrap();
            let preview = loader.load(&db, &http, Load).unwrap();
            assert!(preview.stale);
            let second = scope.spawn(|| loader.load(&Db::open(&path).unwrap(), &http, Refresh).unwrap());
            let start = Instant::now();
            while loader.pending.lock().unwrap().strong_count() < 2 {
                assert!(start.elapsed() < timeout);
                std::thread::yield_now();
            }
            release.send(()).unwrap();
            for result in [first.join().unwrap(), second.join().unwrap()] {
                assert!(result.stale);
                assert_eq!(result.fetched_at, preview.fetched_at);
                assert_eq!(result.days, preview.days);
            }
        });
        assert_eq!(http.count(Method::Get), 1);
        assert_eq!(db.cache_get(CALENDAR_KEY).unwrap(), saved);
    }

    #[test]
    fn user_agent_has_developer_app_and_version() {
        assert!(USER_AGENT.starts_with("yohaneowo/anime-desktop/"));
        assert!(USER_AGENT.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn calendar_rejects_invalid_envelopes_but_accepts_an_empty_week() {
        for body in ["", "null", r#"{"error":"unavailable"}"#] {
            let http = Recorder::new(move |_| {
                let mut response = json_response(200, Value::Null);
                response.body = body.into();
                response
            });
            assert!(calendar(&http).is_err());
        }
        assert!(calendar(&Recorder::new(|_| json_response(200, json!([])))).unwrap().is_empty());
    }

    #[test]
    fn calendar_request_and_parse() {
        let http = Recorder::new(|_| {
            json_response(
                200,
                json!([
                    {"weekday": {"en": "Sun", "cn": "星期日", "id": 7}, "items": [
                        {"id": 1, "name": "B", "name_cn": "乙", "air_date": "2026-10-05", "images": {"common": "http://lain.bgm.tv/c.jpg"}, "rating": {"score": 7.1}}]},
                    {"weekday": {"en": "Mon", "cn": "星期一", "id": 1}, "items": [
                        {"id": 2, "name": "A", "name_cn": "", "air_date": "", "images": null}]}
                ]),
            )
        });
        let days = calendar(&http).unwrap();
        assert_eq!(days[0].weekday, 1);
        assert_eq!(days[1].items[0].image, "https://lain.bgm.tv/c.jpg");
        assert_eq!(days[0].items[0].air_date, None);
        let r = &http.requests()[0];
        assert_eq!(r.url, "https://api.bgm.tv/calendar");
        assert!(r.headers.iter().any(|(k, v)| k == "User-Agent" && v == USER_AGENT));
        assert!(!r.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    }

    #[test]
    fn subject_parse() {
        let w = parse_subject(&json!({"id": 5, "name": "N", "name_cn": "名", "date": "2026-10-01", "platform": "TV", "eps": 0, "total_episodes": 12})).unwrap();
        assert_eq!(w.eps, Some(12));
        assert_eq!(w.platform, "TV");
    }
}
