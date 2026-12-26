use super::*;
use anime_core::tables;
use serde_json::json;
use std::fs::{self, File};

fn fixture() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::testkit::app(dir.path());
    (dir, state)
}

fn start_send(state: &AppState) -> File {
    let db = state.db().unwrap();
    gate::set_live_write(&db, true).unwrap();
    let lock = File::create(db.lock_path()).unwrap();
    lock.try_lock().unwrap();
    db.conn
        .execute_batch(
            "INSERT INTO works(id, name, added_at, updated_at) VALUES (1, 'test', 'n', 'n');
             INSERT INTO write_plans(id, work_id, created_at, status, target_json, ops_json, notes_json, book_json, hash)
             VALUES (1, 1, 'n', 'sending', '{}', '[]', '[]', '{}', 'a'),
                    (2, 1, 'n', 'pending', '{}', '[]', '[]', '{}', 'b');
             INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, 1, 'test', 'n');",
        )
        .unwrap();
    lock
}

#[test]
fn status_tracks_another_window_and_recovers_abandoned_sends() {
    let (_dir, state) = fixture();
    let status = || serde_json::to_value(read_app_status(&state).unwrap()).unwrap();
    assert_eq!(status(), json!({"live_write": false, "pending_plans": 0, "sending": false}));
    let lock = start_send(&state);
    assert_eq!(status(), json!({"live_write": true, "pending_plans": 1, "sending": true}));
    assert!(gate::ensure_idle(&state.db().unwrap()).is_err());
    drop(lock);
    assert_eq!(status(), json!({"live_write": true, "pending_plans": 1, "sending": false}));
    assert_eq!(store::count_plans(&state.db().unwrap(), "interrupted").unwrap(), 1);
    let info = read_app_info(&state).unwrap();
    assert_eq!(info.interrupted_plans, 1);
    assert_eq!(status(), json!({"live_write": info.live_write, "pending_plans": info.pending_plans, "sending": info.sending}));
}

#[test]
fn only_full_info_loads_the_mapping_cache() {
    let (_dir, state) = fixture();
    fs::create_dir_all(state.tables_dir()).unwrap();
    let (bd, fr) = tables::cache_paths(&state.tables_dir());
    fs::write(&bd, "invalid").unwrap();
    fs::write(fr, "[]").unwrap();
    assert!(read_app_status(&state).is_ok());
    assert!(read_app_info(&state).is_err());
    fs::write(bd, r#"{"items":[{"sites":[{"site":"bangumi","id":"1"}]}]}"#).unwrap();
    assert!(read_app_info(&state).unwrap().tables_loaded);
}

#[test]
fn header_poll_does_not_decode_holds() {
    let (_dir, state) = fixture();
    state
        .db()
        .unwrap()
        .conn
        .execute_batch(
            "INSERT INTO holds(account_id, kind, trakt_id, item, atom_json, state, created_at, request_id)
             VALUES ('test', 'show', 1, 'history:1:1', 'invalid', 'unknown', 'n', 'test');",
        )
        .unwrap();
    let _lock = start_send(&state);
    assert!(read_app_status(&state).unwrap().sending);
    assert!(read_app_info(&state).is_err());
}

mod bench;
