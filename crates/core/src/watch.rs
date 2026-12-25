//! Phase 3a (owner 2026-11-29): the seconds actually watched, kept per
//! play in `watch_time` (schema version 2) for the statistics to come
//! (phase 3b). Nothing shows them yet.
//!
//! What is counted is [`crate::player::Progress::watched_sec`]: the
//! position moving forward while mpv played — paused time and seeks add
//! nothing. It travels with the play's samples through the play journal
//! ([`crate::store::Sample::watched_sec`]) and lands here when the play's
//! end (or, after a crash, its last sample) is given to SQLite, inside the
//! same transaction as the resume point and the episode event, with the
//! work and episode the play started for. A play that watched nothing
//! leaves no row.
//!
//! Phase 3a fix 1 (review M4): the work is kept as its `uid`
//! ([`crate::store::Work::uid`], never reused: `bgm:<Bangumi id>`, or
//! `local:<random>` for a work without one), not as `works.id`, which
//! SQLite gives to a later work once the highest one is removed. The uid is
//! that of the work the play started for, read from `works` while the play's
//! session row still names it; a work that is gone by then, or an item that
//! was moved to another work meanwhile, leaves the row with no work (`NULL`)
//! rather than another work's.

use crate::db::{now, Db};
use crate::store::Sample;
use anyhow::Result;
use rusqlite::{params, OptionalExtension};

/// One play's watched time, as kept.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchRow {
    pub kind: String,
    /// the work's never-reused identity (`crate::store::Work::uid`); `None`:
    /// the play had no work, or its work was gone when the play was recorded
    pub work_uid: Option<String>,
    pub episode: Option<u32>,
    pub file_id: Option<i64>,
    pub item_id: Option<i64>,
    pub started_at: String,
    pub ended_at: String,
    pub watched_sec: f64,
    pub position_sec: Option<f64>,
    pub duration_sec: Option<f64>,
}

fn insert(db: &Db, r: &WatchRow) -> Result<()> {
    db.conn.execute(
        "INSERT INTO watch_time(kind, work_uid, episode, file_id, item_id, started_at, ended_at, watched_sec, position_sec, duration_sec)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![r.kind, r.work_uid, r.episode, r.file_id, r.item_id, r.started_at, r.ended_at, r.watched_sec, r.position_sec, r.duration_sec],
    )?;
    Ok(())
}

/// A local file's play (its `play_sessions` row still there): the seconds
/// watched, with the work (its uid) and episode the session started for.
/// Called by the end of the play, before the session row goes. Nothing for
/// a play that watched nothing.
pub fn record_file_play(db: &Db, token: &str, s: &Sample) -> Result<()> {
    #[allow(clippy::neg_cmp_op_on_partial_ord)] // not a number counts as nothing watched
    if !(s.watched_sec > 0.0) {
        return Ok(());
    }
    let row: Option<(i64, Option<String>, String, Option<u32>)> = db
        .conn
        .query_row(
            "SELECT s.file_id, w.uid, s.started_at, f.episode FROM play_sessions s LEFT JOIN files f ON f.id = s.file_id LEFT JOIN works w ON w.id = s.work_id WHERE s.token = ?1",
            [token],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((file_id, work_uid, started_at, episode)) = row else { return Ok(()) };
    insert(
        db,
        &WatchRow {
            kind: "file".into(),
            work_uid,
            episode,
            file_id: Some(file_id),
            item_id: None,
            started_at,
            ended_at: now(),
            watched_sec: s.watched_sec,
            position_sec: s.position,
            duration_sec: s.duration,
        },
    )
}

/// A BT or cache play (its `bt_plays` row still there): the same, with
/// the item, and the work and episode the play started for. The work's uid
/// is taken only while the item still belongs to that work (an item moved
/// to another work meanwhile leaves the row with no work).
pub fn record_bt_play(db: &Db, token: &str, s: &Sample) -> Result<()> {
    #[allow(clippy::neg_cmp_op_on_partial_ord)] // not a number counts as nothing watched
    if !(s.watched_sec > 0.0) {
        return Ok(());
    }
    let row: Option<(i64, Option<String>, Option<u32>, String, String)> = db
        .conn
        .query_row(
            "SELECT p.item_id,
                    (SELECT w.uid FROM works w JOIN bt_items i ON i.id = p.item_id WHERE w.id = p.work_id AND i.work_id = p.work_id),
                    p.episode, p.source, p.started_at
             FROM bt_plays p WHERE p.token = ?1",
            [token],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((item_id, work_uid, episode, source, started_at)) = row else { return Ok(()) };
    insert(
        db,
        &WatchRow {
            kind: source,
            work_uid,
            episode,
            file_id: None,
            item_id: Some(item_id),
            started_at,
            ended_at: now(),
            watched_sec: s.watched_sec,
            position_sec: s.position,
            duration_sec: s.duration,
        },
    )
}

/// Every row, oldest first (tests, and the statistics to come).
pub fn rows(db: &Db) -> Result<Vec<WatchRow>> {
    let mut st = db.conn.prepare("SELECT kind, work_uid, episode, file_id, item_id, started_at, ended_at, watched_sec, position_sec, duration_sec FROM watch_time ORDER BY id")?;
    let out = st
        .query_map([], |r| {
            Ok(WatchRow {
                kind: r.get(0)?,
                work_uid: r.get(1)?,
                episode: r.get(2)?,
                file_id: r.get(3)?,
                item_id: r.get(4)?,
                started_at: r.get(5)?,
                ended_at: r.get(6)?,
                watched_sec: r.get(7)?,
                position_sec: r.get(8)?,
                duration_sec: r.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

/// Seconds watched of one episode of a work (by its uid), over every play.
pub fn total(db: &Db, work_uid: &str, episode: u32) -> Result<f64> {
    Ok(db.conn.query_row("SELECT COALESCE(SUM(watched_sec), 0) FROM watch_time WHERE work_uid = ?1 AND episode = ?2", params![work_uid, episode], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{self, NewBtItem, PlaySource};
    use crate::store::{self, NewWork};

    fn sample(watched: f64) -> Sample {
        Sample { position: Some(700.0), duration: Some(1400.0), percent: Some(50.0), watched_sec: watched }
    }

    /// A work with one local episode file (episode 4) in `dir`.
    fn work_with_a_file(db: &Db, dir: &std::path::Path, bgm_id: Option<i64>) -> (i64, i64) {
        let w = store::upsert_work(db, &NewWork { bgm_id, name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("[G] テスト - 04.mkv");
        std::fs::write(&path, vec![1u8; 2048]).unwrap();
        let folder = store::add_folder(db, &dir.to_string_lossy(), Some(w)).unwrap();
        let file = store::upsert_file(db, folder, &path.to_string_lossy(), 2048, Some(4), &serde_json::json!({})).unwrap();
        (w, file)
    }

    /// A local file's play leaves one row with its work (uid) and episode;
    /// one that watched nothing leaves none; the totals add up over plays.
    #[test]
    fn a_file_plays_seconds_are_kept_with_its_work_and_episode() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("t.sqlite3")).unwrap();
        let (w, file) = work_with_a_file(&db, &tmp.path().join("lib"), Some(7));
        let uid = store::work(&db, w).unwrap().uid;
        assert_eq!(uid, "bgm:7");
        // a play that watched 2.5 s, ended the way the app ends it
        let play = store::begin_play(&db, file).unwrap();
        store::end_play_with(&db, &play.token, &sample(2.5)).unwrap();
        let r = rows(&db).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!((r[0].kind.as_str(), r[0].work_uid.as_deref(), r[0].episode, r[0].file_id, r[0].item_id), ("file", Some("bgm:7"), Some(4), Some(file), None));
        assert!((r[0].watched_sec - 2.5).abs() < 1e-9);
        assert_eq!((r[0].position_sec, r[0].duration_sec), (Some(700.0), Some(1400.0)));
        // nothing watched (paused all along, or a crash before any report): no row
        let play = store::begin_play(&db, file).unwrap();
        store::end_play_with(&db, &play.token, &sample(0.0)).unwrap();
        assert_eq!(rows(&db).unwrap().len(), 1);
        // another play adds up
        let play = store::begin_play(&db, file).unwrap();
        store::end_play_with(&db, &play.token, &sample(100.0)).unwrap();
        assert!((total(&db, &uid, 4).unwrap() - 102.5).abs() < 1e-9);
        assert_eq!(total(&db, &uid, 5).unwrap(), 0.0);
        // the session row is gone with the end, as before
        let left: i64 = db.conn.query_row("SELECT COUNT(*) FROM play_sessions", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    /// A BT or cache play leaves a row with its item, source kind and the
    /// work's uid; an item moved to another work meanwhile leaves no work.
    #[test]
    fn a_bt_or_cache_plays_seconds_are_kept_with_its_item() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("t.sqlite3")).unwrap();
        let root = tmp.path().join("bt-cache");
        let w = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        let it = media::upsert_bt_item(
            &db,
            &root,
            &NewBtItem {
                work_id: Some(w),
                episode: Some(3),
                site: "feed".into(),
                title: "[G] テスト - 03".into(),
                parsed: serde_json::json!({}),
                source_url: "u".into(),
                info_hash: None,
            },
        )
        .unwrap();
        let token = media::bt_begin_play(&db, &it, PlaySource::Cache).unwrap();
        media::bt_end_play_with(&db, &token, &sample(42.0)).unwrap();
        let token = media::bt_begin_play(&db, &it, PlaySource::Bt).unwrap();
        media::bt_end_play_with(&db, &token, &sample(8.0)).unwrap();
        let r = rows(&db).unwrap();
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!((r[0].kind.as_str(), r[0].item_id, r[0].work_uid.as_deref(), r[0].episode, r[0].file_id), ("cache", Some(it.id), Some("bgm:7"), Some(3), None));
        assert_eq!((r[1].kind.as_str(), r[1].watched_sec), ("bt", 8.0));
        assert!((total(&db, "bgm:7", 3).unwrap() - 50.0).abs() < 1e-9);
        // the item is moved to another work during the play: the seconds are kept, with no work
        let token = media::bt_begin_play(&db, &it, PlaySource::Cache).unwrap();
        let other = store::upsert_work(&db, &NewWork { bgm_id: Some(8), name: "別の".into(), eps: Some(12), ..Default::default() }).unwrap();
        db.conn.execute("UPDATE bt_items SET work_id = ?2 WHERE id = ?1", params![it.id, other]).unwrap();
        media::bt_end_play_with(&db, &token, &sample(5.0)).unwrap();
        let r = rows(&db).unwrap();
        assert_eq!((r.len(), r[2].work_uid.as_deref(), r[2].watched_sec), (3, None, 5.0), "{r:?}");
        assert!((total(&db, "bgm:7", 3).unwrap() - 50.0).abs() < 1e-9, "not the old work's");
        assert_eq!(total(&db, "bgm:8", 3).unwrap(), 0.0, "not the new work's either");
    }

    /// Phase 3a fix 1 (review M4): the work that gets a removed work's row
    /// id never gets its seconds. Work A (Bangumi 7) is played and removed;
    /// work B (local) is added and gets A's id from SQLite — B has no seconds,
    /// A's stay under A's uid. Bangumi 7 added again is the same work (its
    /// uid, its history); a local work removed and added again is a new one.
    #[test]
    fn m4_a_removed_works_seconds_never_go_to_the_work_that_gets_its_id() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("t.sqlite3")).unwrap();
        let (a, file) = work_with_a_file(&db, &tmp.path().join("lib"), Some(7));
        let play = store::begin_play(&db, file).unwrap();
        store::end_play_with(&db, &play.token, &sample(2.5)).unwrap();
        let a_uid = store::work(&db, a).unwrap().uid;
        assert!((total(&db, &a_uid, 4).unwrap() - 2.5).abs() < 1e-9);
        // A removed (its folder and file go with it); B added: SQLite hands it A's id
        store::remove_folder(&db, store::folders(&db).unwrap()[0].id).unwrap();
        store::delete_work(&db, a).unwrap();
        let b = store::upsert_work(&db, &NewWork { bgm_id: None, name: "本機作品".into(), ..Default::default() }).unwrap();
        assert_eq!(b, a, "the id is reused (what made the old rows wrong)");
        let b_uid = store::work(&db, b).unwrap().uid;
        assert!(b_uid.starts_with("local:") && b_uid.len() > "local:".len(), "{b_uid}");
        assert_ne!(b_uid, a_uid);
        assert_eq!(total(&db, &b_uid, 4).unwrap(), 0.0, "B never watched anything");
        assert!((total(&db, &a_uid, 4).unwrap() - 2.5).abs() < 1e-9, "A's seconds stay A's");
        assert_eq!(rows(&db).unwrap()[0].work_uid.as_deref(), Some("bgm:7"));
        // Bangumi 7 added again: the same work, its history with it
        let a2 = store::upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        assert_ne!(a2, a);
        assert_eq!(store::work(&db, a2).unwrap().uid, "bgm:7");
        assert!((total(&db, "bgm:7", 4).unwrap() - 2.5).abs() < 1e-9);
        // a local work removed and added again is another work (a new uid)
        store::delete_work(&db, b).unwrap();
        let b2 = store::upsert_work(&db, &NewWork { bgm_id: None, name: "本機作品".into(), ..Default::default() }).unwrap();
        assert_ne!(store::work(&db, b2).unwrap().uid, b_uid);
        // two uids never collide (the index says so)
        let dup = db.conn.execute("UPDATE works SET uid = ?2 WHERE id = ?1", params![b2, "bgm:7"]);
        assert!(dup.is_err(), "works.uid is unique");
    }
}
