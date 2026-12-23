//! The app's own 放映廳 rows (docs/phase3d-1-spec.md §7.3.10, §7.6): the
//! resume position of each (member, item, source). Rows are the member's
//! (`member_key`, [`super::theater::member_key`]); another member never
//! reads them.
//!
//! A row is written by one play only (review M-5): the play that started
//! last takes it over (`job_uid`) in one transaction, keeping the position;
//! every later write names its play and changes nothing once another one
//! took the row, so a late write or end of an older play never lands.

use crate::db::Db;
use anyhow::Result;

/// Take the row of (member, item, source) for play `job_uid`: inserted, or
/// its `job_uid` replaced (work, episode and title refreshed, the position
/// kept). Returns the position and duration kept.
///
/// Review 2 H3: in the same transaction, first, the row's own last
/// positions still waiting ([`keep_pending`]) are written by their plays
/// (by `job_uid`, as [`apply_pending`] does) and their entries go. If that
/// cannot be done the take fails — the row stays the play's before, so its
/// waiting position can still land; it is never lost by a take.
#[allow(clippy::too_many_arguments)]
pub fn take_resume_row(db: &Db, member_key: &str, item_id: &str, source_id: &str, job_uid: &str, work_id: Option<i64>, episode: Option<u32>, title: &str) -> Result<(Option<f64>, Option<f64>)> {
    db.immediate(|| {
        let mut q = db.conn.prepare(
            "SELECT key, value FROM cache WHERE substr(key, 1, length(?1)) = ?1
               AND json_extract(value, '$.memberKey') = ?2 AND json_extract(value, '$.itemId') = ?3 AND json_extract(value, '$.sourceId') = ?4
             ORDER BY fetched_at",
        )?;
        let waiting: Vec<(String, String)> = q.query_map(rusqlite::params![PENDING_PREFIX, member_key, item_id, source_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        drop(q);
        for (key, value) in waiting {
            let v: serde_json::Value = serde_json::from_str(&value).unwrap_or_default();
            if let Some(uid) = v["jobUid"].as_str().filter(|u| !u.is_empty()) {
                db.conn.execute(
                    "UPDATE theater_items SET position_sec = ?1, duration_sec = ?2, updated_at = ?3
                      WHERE member_key = ?4 AND item_id = ?5 AND source_id = ?6 AND job_uid = ?7",
                    rusqlite::params![v["position"].as_f64(), v["duration"].as_f64(), crate::db::now(), member_key, item_id, source_id, uid],
                )?;
            }
            db.conn.execute("DELETE FROM cache WHERE key = ?1", [&key])?;
        }
        Ok(db.conn.query_row(
            "INSERT INTO theater_items (member_key, item_id, source_id, work_id, episode, title, position_sec, duration_sec, job_uid, updated_at)
             VALUES (?1, ?2, ?3, (SELECT id FROM works WHERE id = ?4), ?5, ?6, NULL, NULL, ?7, ?8)
             ON CONFLICT (member_key, item_id, source_id) DO UPDATE SET
               job_uid = excluded.job_uid, work_id = excluded.work_id, episode = excluded.episode,
               title = excluded.title, updated_at = excluded.updated_at
             RETURNING position_sec, duration_sec",
            rusqlite::params![member_key, item_id, source_id, work_id, episode, title, job_uid, crate::db::now()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })
}

/// Write the position of play `job_uid` (one short transaction). False:
/// another play took the row (nothing written).
pub fn write_resume(db: &Db, member_key: &str, item_id: &str, source_id: &str, job_uid: &str, position: Option<f64>, duration: Option<f64>) -> Result<bool> {
    db.immediate(|| {
        let n = db.conn.execute(
            "UPDATE theater_items SET position_sec = ?1, duration_sec = ?2, updated_at = ?3
              WHERE member_key = ?4 AND item_id = ?5 AND source_id = ?6 AND job_uid = ?7",
            rusqlite::params![position, duration, crate::db::now(), member_key, item_id, source_id, job_uid],
        )?;
        Ok(n == 1)
    })
}

// ── a last position the database refused (review H3) ──────────────────────────────────────────

/// Where a play's last position waits when the database refused it (a Trakt
/// write session guards `theater_items`): the `cache` table, which a write
/// session leaves open, one entry per play (`<prefix><job_uid>`).
pub const PENDING_PREFIX: &str = crate::db::V3_PENDING_POSITIONS;

/// Review 2 M⑥: the entries one try reads at most.
pub const PENDING_BATCH: usize = 100;

/// Keep play `job_uid`'s last position until it can be written
/// ([`apply_pending`]); a later one of the same play replaces it. Nothing
/// secret: the member's key, the ids, the position.
#[allow(clippy::too_many_arguments)]
pub fn keep_pending(db: &Db, member_key: &str, item_id: &str, source_id: &str, job_uid: &str, position: Option<f64>, duration: Option<f64>) -> Result<()> {
    let v = serde_json::json!({"memberKey": member_key, "itemId": item_id, "sourceId": source_id, "jobUid": job_uid, "position": position, "duration": duration});
    db.cache_put(&format!("{PENDING_PREFIX}{job_uid}"), &v.to_string())
}

/// How many last positions wait.
pub fn pending_count(db: &Db) -> Result<usize> {
    Ok(pending_stats(db)?.count)
}

/// Review 2 M⑥: what waits, for a diagnosis — how many, and since when (the
/// time the oldest was kept). Nothing of a member, an item or a position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStats {
    pub count: usize,
    pub oldest: Option<String>,
}

impl std::fmt::Display for PendingStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "放映廳還有 {} 個續看位置沒寫進資料庫（最早的在 {} 留下）；它們留著，下次啟動或下次播放放映廳時再寫", self.count, self.oldest.as_deref().unwrap_or("?"))
    }
}

pub fn pending_stats(db: &Db) -> Result<PendingStats> {
    let (n, oldest): (i64, Option<String>) =
        db.conn.query_row("SELECT COUNT(*), MIN(fetched_at) FROM cache WHERE substr(key, 1, length(?1)) = ?1", [PENDING_PREFIX], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(PendingStats { count: n as usize, oldest })
}

/// Write the waiting last positions of one batch from the start: see
/// [`apply_pending_after`]. Returns how many are left in all.
pub fn apply_pending(db: &Db) -> Result<usize> {
    Ok(apply_pending_after(db, "")?.0)
}

/// Write the waiting last positions, at most [`PENDING_BATCH`] of them, the
/// ones whose key comes after `after` (review 2 M⑥: an entry that keeps
/// failing does not keep the others from their turn), each by its own play
/// (its `job_uid`: a row another play took since is left alone, as for any
/// late write) — then the entry goes. One the database still refuses stays
/// for the next try; none is dropped for its age. Returns how many are left
/// in all, and where the next try starts ("" once this one reached the end).
pub fn apply_pending_after(db: &Db, after: &str) -> Result<(usize, String)> {
    let mut st = db.conn.prepare("SELECT key, value FROM cache WHERE substr(key, 1, length(?1)) = ?1 AND key > ?2 ORDER BY key LIMIT ?3")?;
    let waiting: Vec<(String, String)> =
        st.query_map(rusqlite::params![PENDING_PREFIX, after, PENDING_BATCH as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    drop(st);
    let next = if waiting.len() < PENDING_BATCH { String::new() } else { waiting.last().map(|w| w.0.clone()).unwrap_or_default() };
    for (key, value) in waiting {
        let v: serde_json::Value = serde_json::from_str(&value).unwrap_or_default();
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let (member_key, item_id, source_id, uid) = (s("memberKey"), s("itemId"), s("sourceId"), s("jobUid"));
        let done = if member_key.is_empty() || item_id.is_empty() || source_id.is_empty() || uid.is_empty() {
            true // not one of ours: dropped
        } else {
            match write_resume(db, &member_key, &item_id, &source_id, &uid, v["position"].as_f64(), v["duration"].as_f64()) {
                Ok(_) => true,
                Err(_) => false,
            }
        };
        if done {
            db.conn.execute("DELETE FROM cache WHERE key = ?1", [&key])?;
        }
    }
    Ok((pending_count(db)?, next))
}

/// The member's kept position of an item and source.
pub fn resume_of(db: &Db, member_key: &str, item_id: &str, source_id: &str) -> Result<Option<(Option<f64>, Option<f64>)>> {
    use rusqlite::OptionalExtension;
    Ok(db
        .conn
        .query_row(
            "SELECT position_sec, duration_sec FROM theater_items WHERE member_key = ?1 AND item_id = ?2 AND source_id = ?3",
            rusqlite::params![member_key, item_id, source_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

// ── the work ↔ 放映廳 mapping (§7.2, D6): manual first ──────────────────────────────────────────

/// A work's mapping to a 放映廳 series or movie, the member's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub item_id: String,
    /// `manual` (the owner picked it) or `tmdb` (preselected by the TMDB id)
    pub how: String,
}

pub fn link_of(db: &Db, member_key: &str, work_id: i64) -> Result<Option<Link>> {
    use rusqlite::OptionalExtension;
    Ok(db
        .conn
        .query_row(
            "SELECT item_id, how FROM theater_links WHERE member_key = ?1 AND work_id = ?2",
            rusqlite::params![member_key, work_id],
            |r| Ok(Link { item_id: r.get(0)?, how: r.get(1)? }),
        )
        .optional()?)
}

/// Map the work to a series or movie (`how`: manual or tmdb), or — `None` —
/// drop the mapping and every episode picked under it. Another series means
/// the episodes picked under the old one are dropped too.
pub fn set_link(db: &Db, member_key: &str, work_id: i64, item: Option<(&str, &str)>) -> Result<()> {
    db.immediate(|| {
        let before = link_of(db, member_key, work_id)?;
        if before.as_ref().map(|l| l.item_id.as_str()) != item.map(|(id, _)| id) {
            db.conn.execute("DELETE FROM theater_episode_links WHERE member_key = ?1 AND work_id = ?2", rusqlite::params![member_key, work_id])?;
        }
        match item {
            Some((id, how)) => db.conn.execute(
                "INSERT INTO theater_links (member_key, work_id, item_id, how, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (member_key, work_id) DO UPDATE SET item_id = excluded.item_id, how = excluded.how, updated_at = excluded.updated_at",
                rusqlite::params![member_key, work_id, id, how, crate::db::now()],
            )?,
            None => db.conn.execute("DELETE FROM theater_links WHERE member_key = ?1 AND work_id = ?2", rusqlite::params![member_key, work_id])?,
        };
        Ok(())
    })
}

/// The episodes picked by hand: (app episode, 放映廳 item).
pub fn episode_links(db: &Db, member_key: &str, work_id: i64) -> Result<Vec<(u32, String)>> {
    let mut q = db.conn.prepare("SELECT episode, item_id FROM theater_episode_links WHERE member_key = ?1 AND work_id = ?2 ORDER BY episode")?;
    let rows = q.query_map(rusqlite::params![member_key, work_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Pick the 放映廳 item of one app episode by hand, or — `None` — go back to the rule.
pub fn set_episode_link(db: &Db, member_key: &str, work_id: i64, episode: u32, item_id: Option<&str>) -> Result<()> {
    match item_id {
        Some(id) => db.conn.execute(
            "INSERT INTO theater_episode_links (member_key, work_id, episode, item_id, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (member_key, work_id, episode) DO UPDATE SET item_id = excluded.item_id, updated_at = excluded.updated_at",
            rusqlite::params![member_key, work_id, episode, id, crate::db::now()],
        )?,
        None => db.conn.execute(
            "DELETE FROM theater_episode_links WHERE member_key = ?1 AND work_id = ?2 AND episode = ?3",
            rusqlite::params![member_key, work_id, episode],
        )?,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str = "0123456789abcdef";
    const ITEM: &str = "0123456789abcdef0123456789abcdef";
    const SRC: &str = "fedcba9876543210fedcba9876543210";

    fn db() -> ((), Db) {
        ((), Db::open_in_memory().unwrap())
    }

    /// Review M-5: a new play takes the row over and keeps the position; the
    /// old play's writes — before or after the new play's first sample —
    /// never land; the new play's writes and its end do.
    #[test]
    fn d4_a_new_play_takes_the_row_and_an_old_plays_late_writes_never_land() {
        let (_d, db) = db();
        assert_eq!(take_resume_row(&db, M, ITEM, SRC, "job-a", None, Some(3), "第 3 集").unwrap(), (None, None));
        assert!(write_resume(&db, M, ITEM, SRC, "job-a", Some(600.0), Some(1400.0)).unwrap());
        // B starts: the position A left is kept
        assert_eq!(take_resume_row(&db, M, ITEM, SRC, "job-b", None, Some(3), "第 3 集").unwrap(), (Some(600.0), Some(1400.0)));
        // A's late sample, before B's first one
        assert!(!write_resume(&db, M, ITEM, SRC, "job-a", Some(900.0), Some(1400.0)).unwrap());
        assert_eq!(resume_of(&db, M, ITEM, SRC).unwrap(), Some((Some(600.0), Some(1400.0))));
        assert!(write_resume(&db, M, ITEM, SRC, "job-b", Some(610.0), Some(1400.0)).unwrap());
        // A's end, after B's first sample
        assert!(!write_resume(&db, M, ITEM, SRC, "job-a", Some(1300.0), Some(1400.0)).unwrap());
        assert_eq!(resume_of(&db, M, ITEM, SRC).unwrap(), Some((Some(610.0), Some(1400.0))));
        // B's end
        assert!(write_resume(&db, M, ITEM, SRC, "job-b", Some(700.0), Some(1400.0)).unwrap());
        assert_eq!(resume_of(&db, M, ITEM, SRC).unwrap(), Some((Some(700.0), Some(1400.0))));
        // another member, another source: other rows
        assert_eq!(resume_of(&db, "ffffffffffffffff", ITEM, SRC).unwrap(), None);
        assert_eq!(resume_of(&db, M, ITEM, ITEM).unwrap(), None);
    }

    /// §7.2, §7.6: the mapping is the member's own; another series drops the
    /// episodes picked under the old one; removing the work removes its mapping.
    #[test]
    fn d6_the_mapping_is_the_members_own_and_follows_its_series() {
        let (_d, db) = db();
        let w = crate::store::upsert_work(&db, &crate::store::NewWork { bgm_id: Some(7), name: "x".into(), ..Default::default() }).unwrap();
        set_link(&db, M, w, Some((ITEM, "manual"))).unwrap();
        set_episode_link(&db, M, w, 3, Some(SRC)).unwrap();
        set_episode_link(&db, M, w, 1, Some(ITEM)).unwrap();
        assert_eq!(link_of(&db, M, w).unwrap(), Some(Link { item_id: ITEM.into(), how: "manual".into() }));
        assert_eq!(episode_links(&db, M, w).unwrap(), vec![(1, ITEM.to_string()), (3, SRC.to_string())]);
        // another member sees nothing of it
        assert_eq!(link_of(&db, "ffffffffffffffff", w).unwrap(), None);
        assert!(episode_links(&db, "ffffffffffffffff", w).unwrap().is_empty());
        // back to the rule for one episode
        set_episode_link(&db, M, w, 1, None).unwrap();
        assert_eq!(episode_links(&db, M, w).unwrap(), vec![(3, SRC.to_string())]);
        // the same series again keeps the picks; another one drops them
        set_link(&db, M, w, Some((ITEM, "manual"))).unwrap();
        assert_eq!(episode_links(&db, M, w).unwrap().len(), 1);
        set_link(&db, M, w, Some((SRC, "manual"))).unwrap();
        assert!(episode_links(&db, M, w).unwrap().is_empty());
        set_episode_link(&db, M, w, 2, Some(ITEM)).unwrap();
        set_link(&db, M, w, None).unwrap();
        assert_eq!(link_of(&db, M, w).unwrap(), None);
        assert!(episode_links(&db, M, w).unwrap().is_empty());
        // the work goes: its mapping goes with it
        set_link(&db, M, w, Some((ITEM, "manual"))).unwrap();
        set_episode_link(&db, M, w, 2, Some(ITEM)).unwrap();
        crate::store::delete_work(&db, w).unwrap();
        let n: i64 = db.conn.query_row("SELECT (SELECT COUNT(*) FROM theater_links) + (SELECT COUNT(*) FROM theater_episode_links)", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    /// Review H3: a last position the database refused waits in the cache
    /// and is written by its own play once it can be; a row another play
    /// took since is left alone; written once, the entry goes.
    #[test]
    fn h3_a_refused_last_position_waits_and_is_written_by_its_own_play() {
        let (_d, db) = db();
        take_resume_row(&db, M, ITEM, SRC, "job-a", None, None, "x").unwrap();
        write_resume(&db, M, ITEM, SRC, "job-a", Some(120.0), Some(1400.0)).unwrap();
        keep_pending(&db, M, ITEM, SRC, "job-a", Some(700.0), Some(1400.0)).unwrap();
        keep_pending(&db, M, ITEM, SRC, "job-a", Some(720.0), Some(1400.0)).unwrap();
        assert_eq!(pending_count(&db).unwrap(), 1, "one per play: the later one");
        assert_eq!(apply_pending(&db).unwrap(), 0);
        assert_eq!(resume_of(&db, M, ITEM, SRC).unwrap(), Some((Some(720.0), Some(1400.0))));
        assert_eq!(pending_count(&db).unwrap(), 0);
        // another play took the row before the old play's last position was
        // kept: that position does not land (review 2 H3: one kept before the
        // take lands first, in the take — r2_h3_a_row_is_taken_only_after_…)
        take_resume_row(&db, M, ITEM, SRC, "job-b", None, None, "x").unwrap();
        keep_pending(&db, M, ITEM, SRC, "job-a", Some(30.0), Some(1400.0)).unwrap();
        assert_eq!(apply_pending(&db).unwrap(), 0);
        assert_eq!(resume_of(&db, M, ITEM, SRC).unwrap(), Some((Some(720.0), Some(1400.0))));
        assert_eq!(pending_count(&db).unwrap(), 0);
    }

    /// Review 2 H3: the old play's last position waits (the database refused
    /// it). A new play takes the row only once that position is written, in
    /// the same transaction: while it cannot be written the take fails and
    /// the row stays the old play's (its waiting position can still land);
    /// then the take writes it first and starts from it. A waiting position
    /// of another row is not touched.
    #[test]
    fn r2_h3_a_row_is_taken_only_after_its_waiting_position_is_written() {
        let (_d, db) = db();
        take_resume_row(&db, M, ITEM, SRC, "job-a", None, None, "x").unwrap();
        write_resume(&db, M, ITEM, SRC, "job-a", Some(120.0), Some(1400.0)).unwrap();
        keep_pending(&db, M, ITEM, SRC, "job-a", Some(720.0), Some(1400.0)).unwrap();
        keep_pending(&db, M, ITEM, ITEM, "job-x", Some(30.0), Some(1400.0)).unwrap();
        db.conn.execute_batch("CREATE TRIGGER test_refuse BEFORE UPDATE OF position_sec ON theater_items BEGIN SELECT RAISE(ABORT, 'refused'); END;").unwrap();
        assert!(take_resume_row(&db, M, ITEM, SRC, "job-b", None, None, "x").is_err(), "not taken while its position cannot land");
        let uid: String = db.conn.query_row("SELECT job_uid FROM theater_items WHERE source_id = ?1", [SRC], |r| r.get(0)).unwrap();
        assert_eq!(uid, "job-a", "the row stays the old play's");
        assert_eq!(pending_count(&db).unwrap(), 2, "nothing is lost");
        db.conn.execute_batch("DROP TRIGGER test_refuse;").unwrap();
        assert_eq!(take_resume_row(&db, M, ITEM, SRC, "job-b", None, None, "x").unwrap(), (Some(720.0), Some(1400.0)), "written first, then taken");
        assert_eq!(pending_count(&db).unwrap(), 1, "the other row's waits for its flusher");
    }

    /// Review 2 M⑥: waiting positions are read a batch at a time, going
    /// round, so entries that keep failing do not keep another from its
    /// turn; none is dropped for its age; what waits can be told (how many,
    /// since when) without a member, an item or a position.
    #[test]
    fn r2_m6_waiting_positions_go_round_a_batch_at_a_time_and_are_told() {
        let (_d, db) = db();
        let stuck = PENDING_BATCH + 50;
        for i in 0..stuck {
            let item = format!("stuck{i:03}");
            take_resume_row(&db, M, &item, SRC, &format!("a-{i:03}"), None, None, "x").unwrap();
            keep_pending(&db, M, &item, SRC, &format!("a-{i:03}"), Some(10.0), Some(1400.0)).unwrap();
        }
        take_resume_row(&db, M, ITEM, SRC, "z-good", None, None, "x").unwrap();
        keep_pending(&db, M, ITEM, SRC, "z-good", Some(720.0), Some(1400.0)).unwrap();
        db.conn.execute_batch("CREATE TRIGGER test_refuse BEFORE UPDATE OF position_sec ON theater_items WHEN OLD.item_id LIKE 'stuck%' BEGIN SELECT RAISE(ABORT, 'refused'); END;").unwrap();
        // the first batch: only entries that fail
        let (left, next) = apply_pending_after(&db, "").unwrap();
        assert_eq!(left, stuck + 1);
        assert_eq!(next, format!("{PENDING_PREFIX}a-{:03}", PENDING_BATCH - 1));
        assert_eq!(resume_of(&db, M, ITEM, SRC).unwrap(), Some((None, None)), "not reached yet");
        // the next one reaches it
        let (left, next) = apply_pending_after(&db, &next).unwrap();
        assert_eq!((left, next.as_str()), (stuck, ""), "round again from the start");
        assert_eq!(resume_of(&db, M, ITEM, SRC).unwrap(), Some((Some(720.0), Some(1400.0))));
        // the stuck ones stay, and can be told
        let stats = pending_stats(&db).unwrap();
        assert_eq!(stats.count, stuck);
        assert!(stats.oldest.is_some());
        let told = stats.to_string();
        assert!(told.contains(&stuck.to_string()) && !told.contains(M) && !told.contains("stuck") && !told.contains(SRC), "{told}");
        assert_eq!(apply_pending(&db).unwrap(), stuck, "none dropped");
    }

    /// A work id the app does not have (removed meanwhile) is no work: the row is still kept.
    #[test]
    fn d4_an_unknown_work_is_kept_as_none() {
        let (_d, db) = db();
        take_resume_row(&db, M, ITEM, SRC, "job-a", Some(999), Some(1), "x").unwrap();
        let w: Option<i64> = db.conn.query_row("SELECT work_id FROM theater_items", [], |r| r.get(0)).unwrap();
        assert_eq!(w, None);
    }
}
