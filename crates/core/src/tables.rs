//! Mapping tables used only as *candidates* (owner decision): Fribb/anime-lists
//! reached through bangumi-data's AniDB id, and bangumi-data's own TMDB field.
//!
//! Neither file is shipped: Fribb has no licence, so both are downloaded at run
//! time into the app's cache folder (ADR-2026-10-19 §1). bangumi-data is
//! CC-BY-4.0 (https://github.com/bangumi-data/bangumi-data).

use crate::http::{Http, Method, Request};
use crate::model::Kind;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const BANGUMI_DATA_URL: &str = "https://cdn.jsdelivr.net/npm/bangumi-data@0.3/dist/data.json";
pub const FRIBB_URL: &str = "https://raw.githubusercontent.com/Fribb/anime-lists/master/anime-list-full.json";

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbHint {
    pub kind: Kind,
    pub tmdb_id: u64,
    pub season: Option<u32>,
    pub source: &'static str,
}

#[derive(Default)]
pub struct Tables {
    /// bangumi id → (anidb id, bangumi-data tmdb field)
    bd: HashMap<u64, (Option<u64>, Option<String>)>,
    /// anidb id → (tmdb tv | movie, tmdb season)
    fribb: HashMap<u64, (Option<u64>, Option<u64>, Option<u32>)>,
}

impl Tables {
    pub fn is_empty(&self) -> bool {
        self.bd.is_empty()
    }

    pub fn from_json(bangumi_data: &Value, fribb: &Value) -> Tables {
        let mut t = Tables::default();
        t.index_bangumi(bangumi_data);
        t.index_fribb(fribb);
        t
    }

    fn index_bangumi(&mut self, bangumi_data: &Value) {
        for it in bangumi_data["items"].as_array().into_iter().flatten() {
            let mut bgm = None;
            let mut anidb = None;
            let mut tmdb = None;
            for s in it["sites"].as_array().into_iter().flatten() {
                let id = s["id"].as_str();
                match s["site"].as_str() {
                    Some("bangumi") if bgm.is_none() => bgm = id.and_then(|i| i.parse().ok()),
                    Some("anidb") if anidb.is_none() => anidb = id.and_then(|i| i.parse().ok()),
                    Some("tmdb") if tmdb.is_none() => tmdb = id,
                    _ => {}
                }
            }
            if let Some(b) = bgm {
                self.bd.insert(b, (anidb, tmdb.map(String::from)));
            }
        }
    }

    fn index_fribb(&mut self, fribb: &Value) {
        for x in fribb.as_array().into_iter().flatten() {
            let Some(a) = x["anidb_id"].as_u64() else { continue };
            if self.fribb.contains_key(&a) {
                continue; // first row wins, like the prototype
            }
            let tm = &x["themoviedb_id"];
            let tv = tm["tv"].as_u64();
            let movie = match &tm["movie"] {
                Value::Number(n) => n.as_u64(),
                Value::Array(v) if v.len() == 1 => v[0].as_u64(),
                _ => None,
            };
            let season = x["season"]["tmdb"].as_u64().map(|s| s as u32);
            self.fribb.insert(a, (tv, movie, season));
        }
    }

    /// Candidates for one Bangumi subject: Fribb first, then bangumi-data's TMDB field.
    pub fn hints(&self, bgm_id: u64) -> Vec<TmdbHint> {
        let mut out = vec![];
        let Some((anidb, tmdb)) = self.bd.get(&bgm_id) else { return out };
        if let Some((tv, movie, season)) = anidb.and_then(|a| self.fribb.get(&a)) {
            if let Some(m) = movie {
                out.push(TmdbHint { kind: Kind::Movie, tmdb_id: *m, season: None, source: "Fribb" });
            } else if let Some(tv) = tv {
                out.push(TmdbHint { kind: Kind::Show, tmdb_id: *tv, season: *season, source: "Fribb" });
            }
        }
        if let Some(s) = tmdb {
            let parts: Vec<&str> = s.split('/').collect();
            match parts.as_slice() {
                ["movie", id, ..] => {
                    if let Ok(id) = id.parse() {
                        out.push(TmdbHint { kind: Kind::Movie, tmdb_id: id, season: None, source: "bangumi-data" });
                    }
                }
                ["tv", id, rest @ ..] => {
                    if let Ok(id) = id.parse() {
                        let season = match rest {
                            ["season", n, ..] => n.parse().ok(),
                            _ => None,
                        };
                        out.push(TmdbHint { kind: Kind::Show, tmdb_id: id, season, source: "bangumi-data" });
                    }
                }
                _ => {}
            }
        }
        out
    }
}

fn download(http: &dyn Http, url: &str, dest: &Path) -> Result<()> {
    let req = Request { method: Method::Get, url: url.into(), headers: vec![("User-Agent".into(), crate::bangumi::USER_AGENT.into())], body: None };
    let resp = http.send(&req)?;
    if !resp.ok() {
        bail!("下載 {url} 失敗：HTTP {}", resp.status);
    }
    serde_json::from_str::<Value>(&resp.body).with_context(|| format!("{url} 不是 JSON"))?;
    let tmp = dest.with_extension("part");
    std::fs::write(&tmp, &resp.body)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

pub fn cache_paths(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("bangumi-data.json"), dir.join("anime-list-full.json"))
}

/// Download both tables into `dir` (overwriting older copies).
pub fn refresh(http: &dyn Http, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let (bd, fr) = cache_paths(dir);
    download(http, BANGUMI_DATA_URL, &bd)?;
    download(http, FRIBB_URL, &fr)?;
    Ok(())
}

/// Load the cached tables; empty if they were never downloaded.
pub fn load(dir: &Path) -> Result<Tables> {
    let (bd, fr) = cache_paths(dir);
    if !bd.exists() || !fr.exists() {
        return Ok(Tables::default());
    }
    fn read_json(path: &Path) -> Result<Value> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }
    // Drop each JSON tree after indexing it, before reading the next file.
    let mut t = Tables::default();
    t.index_bangumi(&read_json(&bd)?);
    t.index_fribb(&read_json(&fr)?);
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hints_bridge_through_anidb() {
        let bd = json!({"items": [
            {"sites": [{"site": "bangumi", "id": "100"}, {"site": "anidb", "id": "5"}, {"site": "tmdb", "id": "tv/77/season/2"}]},
            {"sites": [{"site": "bangumi", "id": "200"}, {"site": "tmdb", "id": "movie/9"}]}
        ]});
        let fr = json!([
            {"anidb_id": 5, "themoviedb_id": {"tv": 77}, "season": {"tmdb": 2}},
            {"anidb_id": 5, "themoviedb_id": {"tv": 1}}
        ]);
        let t = Tables::from_json(&bd, &fr);
        assert_eq!(
            t.hints(100),
            vec![TmdbHint { kind: Kind::Show, tmdb_id: 77, season: Some(2), source: "Fribb" }, TmdbHint { kind: Kind::Show, tmdb_id: 77, season: Some(2), source: "bangumi-data" },]
        );
        assert_eq!(t.hints(200), vec![TmdbHint { kind: Kind::Movie, tmdb_id: 9, season: None, source: "bangumi-data" }]);
        assert!(t.hints(300).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let (bd_path, fr_path) = cache_paths(dir.path());
        std::fs::write(bd_path, bd.to_string()).unwrap();
        std::fs::write(fr_path, fr.to_string()).unwrap();
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.bd, t.bd);
        assert_eq!(loaded.fribb, t.fribb);
    }

    #[test]
    fn incomplete_cache_is_empty_but_invalid_json_in_a_complete_cache_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (bd, fr) = cache_paths(dir.path());
        std::fs::write(&bd, "{").unwrap();
        assert!(load(dir.path()).unwrap().is_empty());
        std::fs::write(&fr, "[]").unwrap();
        assert!(load(dir.path()).is_err());
        std::fs::write(&bd, r#"{"items":[]}"#).unwrap();
        std::fs::write(&fr, "[").unwrap();
        assert!(load(dir.path()).is_err());
    }
}
