//! Wide pictures for the pages with a hero: a work's fan art on Trakt,
//! downloaded once and kept in the data folder (Trakt asks apps not to link
//! to its pictures, and the web view may not reach Trakt).
//!
//! Only decoration: a work whose Trakt entry is in doubt gets no picture
//! rather than another show's, and nothing found here becomes a mapping.

use crate::bangumi::USER_AGENT;
use crate::db::Db;
use crate::http::{Method, Request};
use crate::mapping::{date_match, DateVerdict, MatchLog};
use crate::model::{Kind, MapStatus};
use crate::store::{self, Work};
use crate::sync::subject_of;
use crate::trakt::Trakt;
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// Under the data folder.
pub const DIR: &str = "art";
const KEY: &str = "wide_art:";
const MAX_BYTES: u64 = 6 * 1024 * 1024;
/// A picture may be replaced by a better one; a new show may get its first one within days.
const KEEP_DAYS: i64 = 30;
const RETRY_DAYS: i64 = 2;

type Entry = (Kind, u64);

/// What is known about a work's picture (the `cache` table).
#[derive(Debug, Serialize, Deserialize)]
struct Known {
    /// the Trakt entry it was looked up with
    entry: Option<Entry>,
    /// the mapping gave the entry, not a search of our own
    mapped: bool,
    found: bool,
}

/// The entry the owner or the matching settled on. One in doubt does not count.
fn mapped(db: &Db, work_id: i64) -> Result<Option<Entry>> {
    let row = store::mapping(db, work_id)?.filter(|m| matches!(m.status, MapStatus::Auto | MapStatus::Manual));
    Ok(row.and_then(|m| m.kind.zip(m.trakt_id)))
}

fn path_of(dir: &Path, (kind, id): Entry) -> PathBuf {
    dir.join(format!("{}-{id}", kind.as_str()))
}

fn mime(b: &[u8]) -> Option<&'static str> {
    match b {
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        _ => None,
    }
}

/// A picture that arrived to its end and can be drawn. The end is looked at first: the formats say how
/// long they are, or how they end, and a decoder may fill up a missing rest with grey.
fn whole(b: &[u8]) -> bool {
    let ends = match mime(b) {
        Some("image/webp") => b.len() > 20 && b.len() as u64 >= u64::from(u32::from_le_bytes([b[4], b[5], b[6], b[7]])) + 8,
        Some("image/jpeg") => b.ends_with(&[0xff, 0xd9]),
        Some("image/png") => b.ends_with(b"IEND\xae\x42\x60\x82"),
        _ => false,
    };
    ends && image::load_from_memory(b).is_ok()
}

fn read(dir: &Path, entry: Entry) -> Option<String> {
    let bytes = fs::read(path_of(dir, entry)).ok()?;
    Some(format!("data:{};base64,{}", mime(&bytes)?, STANDARD.encode(&bytes)))
}

/// What is kept for the work, and whether it is time to ask again. No network.
/// `None`: nothing is known, or the mapping is another one now (or none, or in doubt).
fn kept(db: &Db, dir: &Path, work: &Work, now: DateTime<Utc>) -> Result<Option<(Option<String>, bool)>> {
    let Some((value, at)) = db.cache_get(&format!("{KEY}{}", work.uid))? else { return Ok(None) };
    let Ok(known) = serde_json::from_str::<Known>(&value) else { return Ok(None) };
    let same = match mapped(db, work.id)? {
        Some(m) => known.entry == Some(m),
        None => !known.mapped,
    };
    if !same {
        return Ok(None);
    }
    let picture = known.entry.filter(|_| known.found).and_then(|e| read(dir, e));
    if known.found && picture.is_none() {
        return Ok(None); // the file is gone
    }
    let days = if known.found { KEEP_DAYS } else { RETRY_DAYS };
    let old = DateTime::parse_from_rfc3339(&at).map_or(true, |t| now.signed_duration_since(t) >= Duration::days(days));
    Ok(Some((picture, old)))
}

/// The picture kept for a work as a `data:` address. No network.
pub fn saved(db: &Db, dir: &Path, work_id: i64) -> Result<Option<String>> {
    Ok(kept(db, dir, &store::work(db, work_id)?, Utc::now())?.and_then(|(picture, _)| picture))
}

/// The answer kept, if it need not be asked again yet. No network.
pub fn current(db: &Db, dir: &Path, work_id: i64, now: DateTime<Utc>) -> Result<Option<Option<String>>> {
    Ok(kept(db, dir, &store::work(db, work_id)?, now)?.filter(|(_, old)| !old).map(|(picture, _)| picture))
}

/// [`saved`], asking Trakt when nothing is known or what is known is old.
/// An old picture stays when Trakt does not answer.
pub fn wide(db: &Db, trakt: &Trakt, dir: &Path, work_id: i64, now: DateTime<Utc>) -> Result<Option<String>> {
    let work = store::work(db, work_id)?;
    let old = match kept(db, dir, &work, now)? {
        Some((picture, false)) => return Ok(picture),
        Some((picture, true)) => picture,
        None => None,
    };
    match fetch(db, trakt, dir, &work) {
        Ok(picture) => Ok(picture),
        Err(_) if old.is_some() => Ok(old),
        Err(e) => Err(e),
    }
}

fn fetch(db: &Db, trakt: &Trakt, dir: &Path, work: &Work) -> Result<Option<String>> {
    let mapping = mapped(db, work.id)?;
    let entry = match mapping {
        Some(e) => Some(e),
        None => {
            let mut log = MatchLog::default();
            let verdict = date_match(trakt, &subject_of(work), &mut log)?;
            if log.incomplete() {
                bail!("{}", log.incomplete_reason());
            }
            match verdict {
                DateVerdict::Auto { placement, .. } | DateVerdict::MovieYear { placement, .. } => Some((placement.kind, placement.id)),
                _ => None,
            }
        }
    };
    let mut picture = None;
    if let Some(e) = entry {
        if let Some(bytes) = download(trakt, e)? {
            fs::create_dir_all(dir)?;
            let (path, part) = (path_of(dir, e), path_of(dir, e).with_extension("part"));
            fs::write(&part, bytes)?;
            fs::rename(&part, &path)?;
            picture = read(dir, e);
        }
    }
    let known = Known { entry, mapped: mapping.is_some(), found: picture.is_some() };
    db.cache_put(&format!("{KEY}{}", work.uid), &serde_json::to_string(&known)?)?;
    Ok(picture)
}

/// Trakt gives addresses without a scheme, in the middle one of its three sizes.
fn address(v: &Value) -> Option<String> {
    let u = url::Url::parse(&format!("https://{}", v["images"]["fanart"][0].as_str()?)).ok()?;
    (u.host_str()?.ends_with(".trakt.tv") && u.port().is_none() && u.username().is_empty()).then(|| u.to_string())
}

fn download(trakt: &Trakt, (kind, id): Entry) -> Result<Option<Vec<u8>>> {
    let path = match kind {
        Kind::Show => "shows",
        Kind::Movie => "movies",
    };
    let Some(medium) = address(&trakt.get(&format!("/{path}/{id}?extended=images"), false)?) else { return Ok(None) };
    let full = medium.replacen("/medium/", "/full/", 1);
    let mut last = None;
    for url in if full == medium { vec![medium] } else { vec![full, medium] } {
        let req = Request { method: Method::Get, url, headers: vec![("User-Agent".into(), USER_AGENT.into())], body: None };
        match trakt.http.bytes(&req, MAX_BYTES) {
            Ok((200, b)) if whole(&b) => return Ok(Some(b)),
            Ok((200, _)) => last = Some(anyhow::anyhow!("下載的圖片不完整或已損壞")),
            Ok((status, _)) => last = Some(anyhow::anyhow!("下載圖片失敗：HTTP {status}")),
            Err(e) => last = Some(e),
        }
    }
    Err(last.context("沒有圖片網址")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Http;
    use crate::secrets::MemoryStore;
    use crate::store::{MappingRow, NewWork};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    type Answer = (u16, Vec<u8>);

    /// One white pixel.
    fn picture() -> Vec<u8> {
        STANDARD.decode("UklGRiIAAABXRUJQVlA4IBYAAAAwAQCdASoBAAEADsD+JaQAA3AAAAAA").unwrap()
    }

    fn json_of(v: Value) -> Answer {
        (200, v.to_string().into_bytes())
    }

    /// Like `http::Recorder`, for bodies that are not text.
    struct Net {
        log: Mutex<Vec<Request>>,
        answer: Box<dyn Fn(&Request) -> Answer + Send + Sync>,
    }

    impl Net {
        fn requests(&self) -> Vec<Request> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Http for Net {
        fn send(&self, req: &Request) -> Result<crate::http::Response> {
            let (status, body) = self.bytes(req, MAX_BYTES)?;
            Ok(crate::http::Response { status, headers: vec![], body: String::from_utf8(body)? })
        }
        fn bytes(&self, req: &Request, _: u64) -> Result<Answer> {
            self.log.lock().unwrap().push(req.clone());
            Ok((self.answer)(req))
        }
    }

    fn fixture(answer: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> (Db, i64, Arc<Net>, Trakt) {
        let db = Db::open_in_memory().unwrap();
        let work = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), ..Default::default() }).unwrap();
        let http = Arc::new(Net { log: Default::default(), answer: Box::new(answer) });
        let trakt = Trakt::new(http.clone(), Arc::new(MemoryStore::default()), "cid", "").unpaced();
        (db, work, http, trakt)
    }

    fn map(db: &Db, work: i64, status: MapStatus, id: u64) {
        let row: MappingRow = serde_json::from_value(json!({
            "status": status, "kind": "show", "trakt_id": id, "trakt_slug": "", "trakt_title": "", "season": 1, "episode_start": 1,
            "trakt_season_eps": null, "trakt_aired": null, "airing": false, "source": "", "reasons": [], "candidates": null, "updated_at": ""
        }))
        .unwrap();
        store::save_mapping(db, work, &row).unwrap();
    }

    fn trakt_says(r: &Request) -> Answer {
        match r.url.as_str() {
            "https://api.trakt.tv/shows/5?extended=images" => json_of(json!({"images": {"fanart": ["media.trakt.tv/shows/5/medium/fanart.webp"]}})),
            "https://api.trakt.tv/shows/6?extended=images" => json_of(json!({"images": {"fanart": []}})),
            "https://media.trakt.tv/shows/5/full/fanart.webp" => (200, picture()),
            u if u.starts_with("https://api.trakt.tv/search/") => json_of(json!([])),
            _ => (404, vec![]),
        }
    }

    #[test]
    fn a_picture_is_downloaded_once_and_again_after_a_month() {
        let dir = tempfile::tempdir().unwrap();
        let (db, work, http, trakt) = fixture(trakt_says);
        map(&db, work, MapStatus::Auto, 5);
        assert_eq!(saved(&db, dir.path(), work).unwrap(), None);
        assert_eq!(current(&db, dir.path(), work, Utc::now()).unwrap(), None);
        let now = Utc::now();
        let first = wide(&db, &trakt, dir.path(), work, now).unwrap().unwrap();
        assert_eq!(first, format!("data:image/webp;base64,{}", STANDARD.encode(picture())));
        assert_eq!(http.requests().len(), 2);
        assert!(!http.requests()[1].headers.iter().any(|(k, _)| k.starts_with("trakt")), "the picture host gets no key");
        assert_eq!(wide(&db, &trakt, dir.path(), work, now).unwrap().as_ref(), Some(&first));
        assert_eq!(saved(&db, dir.path(), work).unwrap().as_ref(), Some(&first));
        assert_eq!(current(&db, dir.path(), work, now).unwrap(), Some(Some(first)));
        assert_eq!(current(&db, dir.path(), work, now + Duration::days(KEEP_DAYS + 1)).unwrap(), None);
        assert_eq!(http.requests().len(), 2, "from the disk");
        wide(&db, &trakt, dir.path(), work, now + Duration::days(KEEP_DAYS + 1)).unwrap();
        assert_eq!(http.requests().len(), 4);
        fs::remove_file(path_of(dir.path(), (Kind::Show, 5))).unwrap();
        assert!(wide(&db, &trakt, dir.path(), work, now).unwrap().is_some(), "a deleted file comes back");
    }

    #[test]
    fn another_mapping_gets_its_own_answer_and_none_is_remembered_too() {
        let dir = tempfile::tempdir().unwrap();
        let (db, work, http, trakt) = fixture(trakt_says);
        map(&db, work, MapStatus::Auto, 5);
        assert!(wide(&db, &trakt, dir.path(), work, Utc::now()).unwrap().is_some());
        map(&db, work, MapStatus::Manual, 6);
        assert_eq!(saved(&db, dir.path(), work).unwrap(), None, "never the other show's");
        assert_eq!(wide(&db, &trakt, dir.path(), work, Utc::now()).unwrap(), None);
        let asked = http.requests().len();
        assert_eq!(wide(&db, &trakt, dir.path(), work, Utc::now()).unwrap(), None);
        assert_eq!(http.requests().len(), asked);
    }

    #[test]
    fn a_mapping_that_falls_into_doubt_takes_its_picture_along() {
        let dir = tempfile::tempdir().unwrap();
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = down.clone();
        let (db, work, _, trakt) = fixture(move |r| if flag.load(std::sync::atomic::Ordering::SeqCst) { (500, vec![]) } else { trakt_says(r) });
        map(&db, work, MapStatus::Auto, 5);
        assert!(wide(&db, &trakt, dir.path(), work, Utc::now()).unwrap().is_some());
        map(&db, work, MapStatus::Uncertain, 5);
        assert_eq!(saved(&db, dir.path(), work).unwrap(), None);
        down.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(wide(&db, &trakt, dir.path(), work, Utc::now()).is_err(), "not the old one when Trakt is down either");
        down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(wide(&db, &trakt, dir.path(), work, Utc::now()).unwrap(), None);
        assert_eq!(current(&db, dir.path(), work, Utc::now()).unwrap(), Some(None), "the answer of our own search is kept");
    }

    #[test]
    fn a_cut_off_damaged_or_foreign_body_is_no_picture() {
        assert!(whole(&picture()));
        for format in [image::ImageFormat::Jpeg, image::ImageFormat::Png] {
            let mut file = std::io::Cursor::new(vec![]);
            image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([x as u8 * 4, y as u8 * 4, 90])).write_to(&mut file, format).unwrap();
            let file = file.into_inner();
            assert!(whole(&file), "{format:?}");
            for cut in [3, 20, file.len() / 2, file.len() - 1] {
                assert!(!whole(&file[..cut]), "{format:?} {cut}");
            }
        }
        // the right head and end, nothing to draw between them
        let mut hollow = picture();
        hollow[20..].fill(0);
        for bad in [&hollow[..], &picture()[..41], b"\xff\xd8\xff..\xff\xd9", b"\x89PNG....IEND\xae\x42\x60\x82", b"<html>", b""] {
            assert!(!whole(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_mapping_in_doubt_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let (db, work, http, trakt) = fixture(trakt_says);
        map(&db, work, MapStatus::Uncertain, 5);
        assert_eq!(wide(&db, &trakt, dir.path(), work, Utc::now()).unwrap(), None);
        assert!(http.requests().iter().all(|r| !r.url.contains("/shows/5")));
        assert_eq!(store::mapping(&db, work).unwrap().unwrap().status, MapStatus::Uncertain, "the mapping stays as it was");
    }

    #[test]
    fn the_middle_size_stands_in_and_an_old_picture_outlives_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = down.clone();
        let (db, work, _, trakt) = fixture(move |r| match r.url.as_str() {
            _ if flag.load(std::sync::atomic::Ordering::SeqCst) => (500, vec![]),
            "https://media.trakt.tv/shows/5/full/fanart.webp" => (200, picture()[..30].to_vec()),
            "https://media.trakt.tv/shows/5/medium/fanart.webp" => (200, picture()),
            _ => trakt_says(r),
        });
        map(&db, work, MapStatus::Auto, 5);
        assert_eq!(wide(&db, &trakt, dir.path(), work, Utc::now()).unwrap().unwrap(), format!("data:image/webp;base64,{}", STANDARD.encode(picture())));
        down.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(wide(&db, &trakt, dir.path(), work, Utc::now() + Duration::days(KEEP_DAYS + 1)).unwrap().is_some());
    }

    #[test]
    fn only_trakts_own_hosts_are_asked() {
        let at = |s: &str| address(&json!({"images": {"fanart": [s]}}));
        assert_eq!(at("media.trakt.tv/a.webp").as_deref(), Some("https://media.trakt.tv/a.webp"));
        for bad in ["evil.example/a.webp", "eviltrakt.tv/a", "media.trakt.tv@evil.example/a", "media.trakt.tv:8080/a", "x@media.trakt.tv/a", ""] {
            assert_eq!(at(bad), None, "{bad}");
        }
        assert_eq!(address(&json!({})), None);
    }
}
