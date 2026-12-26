//! Bangumi, read-only: the weekly airing calendar and public subject info.
//!
//! User-Agent per https://github.com/bangumi/api/blob/master/docs-raw/user%20agent.md :
//! developer id + app name, plus a version because the app is distributed.
//! No Bangumi token is used; nothing is ever written to Bangumi.

use crate::http::{Http, Method, Request};
use crate::store::NewWork;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    use super::*;
    use crate::http::{json_response, Recorder};
    use serde_json::json;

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
