//! Review H08: a media command (BT starting a download, cache files being
//! removed) and a Trakt write session share one lock, the session's own
//! (`gate::admit_media`). Two connections on one file, as two Tauri commands
//! would use; the fake Trakt of the gate tests.

mod common;

use anime_core::db::{is_busy, BUSY};
use anime_core::gate::{self, MEDIA_BUSY};
use anime_core::media::{self, NewBtItem};
use anime_core::store;
use common::*;
use std::path::Path;
use std::time::Duration;

/// While a media command holds the admission (here: between its check and
/// its side effect), "確認，寫入 Trakt" sends nothing; once it is done the
/// same confirmation goes through.
#[test]
fn h08_no_write_session_starts_while_a_media_command_runs() {
    let (w, work) = one_episode_world(301);
    live_on(&w.db);
    let p = prepare(&w.db, &w.trakt, work);
    let other = w.other();
    let admission = gate::admit_media(&other, Duration::ZERO).unwrap();
    let e = gate::confirm_live(&w.db, &w.trakt, p.id, &p.hash).unwrap_err();
    assert!(format!("{e:#}").contains("另一個"), "{e:#}");
    assert_eq!(w.posts().len(), 0, "nothing sent");
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "pending", "can be confirmed again");
    // the media command's own writes all land (no session started under it)
    let it = media::upsert_bt_item(
        &other,
        &w.dir.path().join("bt-cache"),
        &NewBtItem {
            work_id: Some(work),
            episode: Some(1),
            site: "feed".into(),
            title: "[G] x - 01".into(),
            parsed: serde_json::json!({}),
            source_url: "u".into(),
            info_hash: None,
        },
    )
    .unwrap();
    media::delete_cache_item(&other, w.dir.path(), it.id).unwrap();
    drop(admission);
    gate::confirm_live(&w.db, &w.trakt, p.id, &p.hash).unwrap();
    assert_eq!(w.history_posts(), 1);
}

/// While a write session runs (another window holds its lock and row), no
/// media command is admitted.
#[test]
fn h08_no_media_command_starts_while_a_write_session_runs() {
    let (w, work) = one_episode_world(302);
    let p = prepare(&w.db, &w.trakt, work);
    let busy = w.other();
    busy.set_session_guard(false).unwrap();
    assert!(store::claim_plan(&busy, p.id).unwrap());
    busy.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, ?1, ?2, 'n')", rusqlite::params![p.id, OWNER]).unwrap();
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(w.db.lock_path()).unwrap();
    lock.lock().unwrap();
    let e = gate::admit_media(&w.db, Duration::from_millis(200)).err().expect("refused");
    assert!(is_busy(&e), "{e:#}");
    assert_eq!(e.to_string(), BUSY);
    // the session ends: admitted
    busy.conn.execute("DELETE FROM write_session", []).unwrap();
    drop(lock);
    gate::admit_media(&w.db, Duration::ZERO).unwrap();
}

/// Two media commands: the second waits for the first, then gives up with
/// a plain message.
#[test]
fn h08_a_media_command_waits_for_another_one() {
    let (w, _) = one_episode_world(303);
    let first = gate::admit_media(&w.db, Duration::ZERO).unwrap();
    let e = gate::admit_media(&w.other(), Duration::from_millis(150)).err().expect("waits, then refused");
    assert_eq!(e.to_string(), MEDIA_BUSY);
    drop(first);
    gate::admit_media(&w.other(), Duration::ZERO).unwrap();
}

/// A session row a crash left (nobody holds the lock) is recovered by the
/// admission like by any other command: its plan becomes `interrupted`.
#[test]
fn h08_a_session_a_crash_left_does_not_block_media_commands() {
    let (w, work) = one_episode_world(304);
    let p = prepare(&w.db, &w.trakt, work);
    let dead = w.other();
    dead.set_session_guard(false).unwrap();
    assert!(store::claim_plan(&dead, p.id).unwrap());
    dead.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, ?1, ?2, 'n')", rusqlite::params![p.id, OWNER]).unwrap();
    drop(dead);
    let _a = gate::admit_media(&w.db, Duration::ZERO).unwrap();
    assert!(!gate::sending(&w.db).unwrap());
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "interrupted");
    let _ = Path::new("");
}
