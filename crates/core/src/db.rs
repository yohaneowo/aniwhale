//! Local SQLite store.
//!
//! Phase 2A fix 3 (owner 2026-11-28): one schema, version 1 ([`SCHEMA`]),
//! and a database made by this app carries its mark (`PRAGMA application_id`
//! = [`APP_ID`]). Nothing is ever migrated: a database a test version left
//! (none of them set the mark) is not opened as a database at all.
//!
//! Fix 4 (owner 2026-11-29): nothing is rebuilt either. At start-up
//! ([`open_at_start`]) this app's database is opened, or, when there is
//! nothing there at all, a new one is made. Anything else — a test
//! version's database, a newer one, a file that is not a database, `-wal` /
//! `-shm` files without their database, a play journal without its database
//! — stops the start and nothing is touched: no rename, no delete, no token
//! removed. The owner is told which files to move aside ([`NotThisVersion`]).
//!
//! Phase 3a (owner 2026-11-29): schema version 2 adds the `watch_time`
//! table (the seconds actually watched, for the statistics to come). The
//! one upgrade this app knows is 1 → 2 ([`upgrade_at_start`]), only for a
//! database this app made (its mark) at version 1: a copy of the database
//! is made first (`VACUUM INTO` the backup file next to it, checked), and
//! only then the table is added and the version set, in one transaction;
//! a backup that cannot be made stops the start and nothing changes. An
//! older app refuses a version-2 database as it always refused a newer
//! one; going back means putting the backup copy in the database's place.
//!
//! Phase 3a fix 1 (reviews H2 and M4): the backup is a *set* — the database
//! copy and a copy of the play journal folder from the same moment
//! ([`upgrade_at_start`]), so going back means putting both in place and
//! the version-1 app records what the journal held, once. And every work
//! carries a `uid` that is never reused; `watch_time` keeps that, not the
//! row id ([`UPGRADE_1_TO_2`]).
//!
//! Phase 3d part 1 (spec `docs/phase3d-1-spec.md` §7.6): schema version 3
//! only adds the three theater tables ([`UPGRADE_2_TO_3`]). The 1 → 2 step
//! writes [`V2`], never [`SCHEMA_VERSION`]; a start runs 1 → 2 → 3 at once,
//! each step with its own backup set and transaction. Going back is the
//! in-place downgrade ([`downgrade_to_v2`], the hidden start flag
//! `--db-downgrade-to-v2`), or the backup set as the last resort.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

/// This app's mark in the database header (`PRAGMA application_id`): "ADB1".
pub const APP_ID: i32 = 0x4144_4231;
/// Schema version 2 (phase 3a): what the 1 → 2 step writes (§7.6: a fixed
/// number, so a database upgraded from 1 is never marked 3 with only the
/// version-2 tables).
pub const V2: i64 = 2;
/// Schema version 3 (phase 3d part 1): the theater tables.
pub const V3: i64 = 3;
/// The schema version (`PRAGMA user_version`): 3 since phase 3d part 1. The
/// upgrades are 1 → 2 ([`UPGRADE_1_TO_2`]) and 2 → 3 ([`UPGRADE_2_TO_3`]).
pub const SCHEMA_VERSION: i64 = V3;

/// The name of the copy made before the 1 → 2 upgrade, next to the database.
pub const V1_BACKUP: &str = "anime-desktop.sqlite3.v1-backup.sqlite3";
/// The name of the copy made before the 2 → 3 upgrade, next to the database.
pub const V2_BACKUP: &str = "anime-desktop.sqlite3.v2-backup.sqlite3";
/// The name of the copy made before the downgrade to 2 (the way forward again).
pub const V3_BACKUP: &str = "anime-desktop.sqlite3.v3-backup.sqlite3";

/// Version 1 of the schema. It is what the test versions' nine migrations
/// had arrived at, written once and without what only an upgrade needed: no
/// `bt_items.play_token`, no `play_sessions.owner/percent`, no saved
/// progress or owner on `bt_plays` (progress lives in the play journal,
/// `crate::journal`).
pub const SCHEMA_V1: &str = r#"
CREATE TABLE works (
    id          INTEGER PRIMARY KEY,
    bgm_id      INTEGER UNIQUE,
    name        TEXT NOT NULL,
    name_cn     TEXT NOT NULL DEFAULT '',
    air_date    TEXT,
    platform    TEXT NOT NULL DEFAULT '',
    eps         INTEGER,
    image_url   TEXT NOT NULL DEFAULT '',
    shelf       TEXT CHECK (shelf IN ('want', 'watching', 'watched')),
    added_at    TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE TABLE mappings (
    work_id           INTEGER PRIMARY KEY REFERENCES works(id) ON DELETE CASCADE,
    status            TEXT NOT NULL CHECK (status IN ('auto', 'manual', 'uncertain', 'not_found', 'skip')),
    kind              TEXT CHECK (kind IN ('show', 'movie')),
    trakt_id          INTEGER,
    trakt_slug        TEXT NOT NULL DEFAULT '',
    trakt_title       TEXT NOT NULL DEFAULT '',
    season            INTEGER NOT NULL DEFAULT 1,
    episode_start     INTEGER NOT NULL DEFAULT 1,
    trakt_season_eps  INTEGER,
    trakt_aired_json  TEXT,
    airing            INTEGER NOT NULL DEFAULT 0,
    source            TEXT NOT NULL DEFAULT '',
    reasons_json      TEXT NOT NULL DEFAULT '[]',
    candidates_json   TEXT NOT NULL DEFAULT '[]',
    updated_at        TEXT NOT NULL,
    version           INTEGER NOT NULL DEFAULT 1,
    air_status        TEXT NOT NULL DEFAULT ''
);
CREATE TABLE folders (
    id        INTEGER PRIMARY KEY,
    path      TEXT NOT NULL UNIQUE,
    work_id   INTEGER REFERENCES works(id) ON DELETE SET NULL,
    added_at  TEXT NOT NULL
);
CREATE TABLE files (
    id          INTEGER PRIMARY KEY,
    folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    path        TEXT NOT NULL UNIQUE,
    size        INTEGER NOT NULL,
    episode     INTEGER,
    parsed_json TEXT NOT NULL DEFAULT '{}',
    seen_at     TEXT NOT NULL
);
CREATE TABLE playback (
    file_id       INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
    position_sec  REAL NOT NULL,
    duration_sec  REAL,
    percent       REAL,
    updated_at    TEXT NOT NULL
);
CREATE TABLE events (
    id        INTEGER PRIMARY KEY,
    work_id   INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    ep        INTEGER NOT NULL DEFAULT 1,
    event     TEXT NOT NULL,
    at        TEXT NOT NULL
);
CREATE INDEX events_work ON events(work_id, id);
CREATE TABLE write_plans (
    id               INTEGER PRIMARY KEY,
    work_id          INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    created_at       TEXT NOT NULL,
    status           TEXT NOT NULL CHECK (status IN ('pending', 'sending', 'dry_run_confirmed', 'written', 'partial', 'failed',
                                                     'discarded', 'stale', 'superseded', 'cancelled', 'interrupted')),
    target_json      TEXT NOT NULL,
    ops_json         TEXT NOT NULL,
    notes_json       TEXT NOT NULL,
    book_json        TEXT NOT NULL,
    hash             TEXT NOT NULL,
    result_json      TEXT,
    decided_at       TEXT,
    mapping_version  INTEGER,
    confirm_json     TEXT,
    account_id       TEXT,
    manual_json      TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX write_plans_status ON write_plans(status, id);
CREATE INDEX write_plans_work ON write_plans(work_id, id);
CREATE TABLE write_log (
    id            INTEGER PRIMARY KEY,
    plan_id       INTEGER NOT NULL REFERENCES write_plans(id) ON DELETE CASCADE,
    at            TEXT NOT NULL,
    mode          TEXT NOT NULL CHECK (mode IN ('dry_run', 'live')),
    method        TEXT NOT NULL,
    path          TEXT NOT NULL,
    body_json     TEXT NOT NULL,
    status        INTEGER,
    response_json TEXT,
    outcome       TEXT CHECK (outcome IN ('dry_run', 'sending', 'sent', 'rejected', 'unknown', 'cancelled')),
    atoms_json    TEXT,
    request_id    TEXT
);
CREATE UNIQUE INDEX write_log_request ON write_log(request_id);
CREATE TABLE settings (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);
CREATE TABLE cache (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,
    fetched_at  TEXT NOT NULL
);
CREATE TABLE write_session (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    plan_id     INTEGER NOT NULL,
    account_id  TEXT NOT NULL,
    started_at  TEXT NOT NULL,
    abort       INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE holds (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id  TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('show', 'movie')),
    trakt_id    INTEGER NOT NULL,
    item        TEXT NOT NULL,
    atom_json   TEXT NOT NULL,
    state       TEXT NOT NULL CHECK (state IN ('sent', 'unknown')),
    plan_id     INTEGER,
    work_id     INTEGER,
    created_at  TEXT NOT NULL,
    request_id  TEXT NOT NULL,
    UNIQUE (account_id, kind, trakt_id, item)
);
CREATE INDEX holds_request ON holds(request_id);
CREATE TABLE show_origins (
    account_id  TEXT NOT NULL,
    show_id     INTEGER NOT NULL,
    state       TEXT NOT NULL CHECK (state IN ('none', 'value', 'unverified')),
    value       INTEGER,
    recorded_at TEXT NOT NULL,
    pending     TEXT CHECK (pending IN ('overwrite', 'restore', 'old_overwrite', 'old_restore')),
    request_id  TEXT UNIQUE,
    CHECK ((pending IS NULL) = (request_id IS NULL)),
    CHECK (pending IS NULL OR state IN ('none', 'value')),
    PRIMARY KEY (account_id, show_id)
);
-- A season rating the app wrote was confirmed by a read-back and the show
-- rating has not caught up yet (ADR §3 mean); one row per confirmation.
CREATE TABLE show_rating_owed (
    account_id  TEXT NOT NULL,
    show_id     INTEGER NOT NULL,
    since       TEXT NOT NULL,
    mark        TEXT NOT NULL,
    PRIMARY KEY (account_id, show_id, mark)
);
CREATE TRIGGER rating_show_hold_settles_origin BEFORE DELETE ON holds
WHEN OLD.item = 'rating:show' AND EXISTS (
    SELECT 1 FROM show_origins o WHERE o.request_id = OLD.request_id AND o.account_id = OLD.account_id AND o.show_id = OLD.trakt_id)
BEGIN SELECT RAISE(ABORT, '整部評分的原分還在等這筆待對帳的結果，不能只刪待對帳'); END;
CREATE TRIGGER rating_show_hold_keeps_its_request BEFORE UPDATE ON holds
WHEN OLD.item = 'rating:show' AND EXISTS (
    SELECT 1 FROM show_origins o WHERE o.request_id = OLD.request_id AND o.account_id = OLD.account_id AND o.show_id = OLD.trakt_id)
BEGIN SELECT RAISE(ABORT, '整部評分的原分在等這筆待對帳的結果，這筆待對帳不能改'); END;
-- a local file's play: binds what mpv reports to this work, path and file
CREATE TABLE play_sessions (
    token       TEXT PRIMARY KEY,
    file_id     INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    work_id     INTEGER REFERENCES works(id) ON DELETE CASCADE,
    path        TEXT NOT NULL,
    size        INTEGER NOT NULL,
    mtime       TEXT NOT NULL,
    started_at  TEXT NOT NULL
);
-- BT cache items: one per release picked for one episode of one work
CREATE TABLE bt_items (
    id              INTEGER PRIMARY KEY,
    work_id         INTEGER REFERENCES works(id) ON DELETE SET NULL,
    episode         INTEGER,
    site            TEXT NOT NULL,
    title           TEXT NOT NULL,
    parsed_json     TEXT NOT NULL DEFAULT '{}',
    source_url      TEXT NOT NULL,
    info_hash       TEXT,
    file_index      INTEGER,
    file_name       TEXT,
    file_len        INTEGER,
    dir             TEXT NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('new', 'running', 'stopped', 'complete', 'error')),
    have_bytes      INTEGER NOT NULL DEFAULT 0,
    uploaded_bytes  INTEGER NOT NULL DEFAULT 0,
    error           TEXT,
    media_key       TEXT,
    position_sec    REAL,
    duration_sec    REAL,
    percent         REAL,
    added_at        TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE (source_url, work_id, episode)
);
CREATE INDEX bt_items_work ON bt_items(work_id, episode);
-- a BT or cache play: the lease on its item's files, and the work and
-- episode it started for
CREATE TABLE bt_plays (
    token         TEXT PRIMARY KEY,
    item_id       INTEGER NOT NULL,
    work_id       INTEGER,
    episode       INTEGER,
    source        TEXT NOT NULL CHECK (source IN ('bt', 'cache')),
    started_at    TEXT NOT NULL
);
CREATE INDEX bt_plays_item ON bt_plays(item_id);
CREATE TABLE cache_trash (
    id          INTEGER PRIMARY KEY,
    dir         TEXT NOT NULL,
    file        TEXT,
    file_index  INTEGER,
    added_at    TEXT NOT NULL
);
CREATE TABLE media_keys (
    path        TEXT PRIMARY KEY,
    size        INTEGER NOT NULL,
    mtime       TEXT NOT NULL,
    media_key   TEXT NOT NULL
);
CREATE TABLE danmaku (
    media_key        TEXT PRIMARY KEY,
    file_name        TEXT NOT NULL,
    source           TEXT NOT NULL,
    state            TEXT NOT NULL CHECK (state IN ('matched', 'confirm', 'none', 'error')),
    episode_id       TEXT,
    anime_title      TEXT NOT NULL DEFAULT '',
    episode_title    TEXT NOT NULL DEFAULT '',
    candidates_json  TEXT NOT NULL DEFAULT '[]',
    shift_sec        REAL NOT NULL DEFAULT 0,
    offset_sec       REAL NOT NULL DEFAULT 0,
    enabled          INTEGER NOT NULL DEFAULT 1,
    comment_count    INTEGER,
    error            TEXT,
    updated_at       TEXT NOT NULL
);
"#;

/// Version 1 → 2 (phase 3a): the seconds actually watched, one row per
/// play that watched anything (`crate::watch`). The work and episode are
/// the ones the play started for; no foreign key, so a row outlives a
/// removed work (the statistics still count it).
///
/// Phase 3a fix 1 (review M4): a work's row id is reused by SQLite — remove
/// the work with the highest id and the next work added gets that id — so a
/// `watch_time` row keyed by `works.id` would be counted for the wrong work
/// later. Every work therefore gets a `uid` that is never reused:
/// `bgm:<Bangumi id>` for a work from Bangumi (the same subject added again
/// keeps its history), `local:<random>` for a work without one. `watch_time`
/// keeps that `uid` ([`WORK_UID_SQL`]), never the row id. (The version-2
/// shape before this fix existed only in test databases of phase 3a; it is
/// refused by [`Db::open`], see [`OLD_V2_SHAPE`].)
pub const UPGRADE_1_TO_2: &str = r#"
ALTER TABLE works ADD COLUMN uid TEXT NOT NULL DEFAULT '';
UPDATE works SET uid = CASE WHEN bgm_id IS NOT NULL THEN 'bgm:' || bgm_id ELSE 'local:' || lower(hex(randomblob(8))) END;
CREATE UNIQUE INDEX works_uid ON works(uid);
CREATE TABLE watch_time (
    id            INTEGER PRIMARY KEY,
    kind          TEXT NOT NULL CHECK (kind IN ('file', 'bt', 'cache')),
    work_uid      TEXT,
    episode       INTEGER,
    file_id       INTEGER,
    item_id       INTEGER,
    started_at    TEXT NOT NULL,
    ended_at      TEXT NOT NULL,
    watched_sec   REAL NOT NULL,
    position_sec  REAL,
    duration_sec  REAL
);
CREATE INDEX watch_time_work ON watch_time(work_uid, episode);
"#;

/// Version 2 → 3 (phase 3d part 1, spec §7.6): only the three theater
/// tables. `member_key` is the first 16 hex characters of
/// sha256(site origin + "\n" + memberId), so one member never sees
/// another's links or resume points.
pub const UPGRADE_2_TO_3: &str = r#"
CREATE TABLE theater_links (
    member_key  TEXT NOT NULL,
    work_id     INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    item_id     TEXT NOT NULL,
    how         TEXT NOT NULL CHECK (how IN ('tmdb', 'manual')),
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (member_key, work_id)
);
CREATE TABLE theater_episode_links (
    member_key  TEXT NOT NULL,
    work_id     INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    episode     INTEGER NOT NULL,
    item_id     TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (member_key, work_id, episode)
);
CREATE TABLE theater_items (
    member_key    TEXT NOT NULL,
    item_id       TEXT NOT NULL,
    source_id     TEXT NOT NULL,
    work_id       INTEGER REFERENCES works(id) ON DELETE SET NULL,
    episode       INTEGER,
    title         TEXT NOT NULL,
    position_sec  REAL,
    duration_sec  REAL,
    job_uid       TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (member_key, item_id, source_id)
);
"#;

/// The tables version 3 adds, in the order the downgrade drops them.
pub const THEATER_TABLES: [&str; 3] = ["theater_items", "theater_episode_links", "theater_links"];

/// Review 2 M⑥: what version 3 keeps in version 2's own tables, by key
/// prefix; the downgrade clears it with the three tables.
/// - `cache`: a play's last position waiting to be written
///   ([`crate::member::theater_rows::PENDING_PREFIX`]);
/// - `settings`: the operation of a `plans` request (its id, the purchase);
/// - `danmaku` (`media_key`) and `cache` (`danmaku-sent:<media_key>`): a
///   放映廳 play's danmaku, keyed by the member and the item.
pub const V3_PENDING_POSITIONS: &str = "theater-resume-pending:";
pub const V3_PENDING_PLANS: &str = "theater_pending_plan";
pub const V3_DANMAKU: &str = "theater-";

/// The `uid` of a new work row, from its `bgm_id` (`?1`): `bgm:<id>` when
/// it has one, else `local:` and a random value. Used by every INSERT into
/// `works` ([`crate::store::upsert_work`]) and by the 1 → 2 upgrade for the
/// rows that are there.
pub const WORK_UID_SQL: &str = "COALESCE('bgm:' || ?1, 'local:' || lower(hex(randomblob(8))))";

/// What [`Db::open`] says of a version-2 database made before phase 3a fix
/// 1 (no `works.uid`): only test databases ever had that shape; they are
/// not opened and not changed.
pub const OLD_V2_SHAPE: &str = "資料庫是第 2 版，但是 3a 第 1 輪修正之前的形狀（沒有 works.uid；只有測試用的資料庫會這樣），不打開也不改它：請把它移走";

/// Every table a command may change. While a write session runs, a write to
/// any of them from another connection fails with [`BUSY`] (see
/// [`Db::set_session_guard`]); `cache` and `write_session` itself stay open.
const GUARDED: &[&str] = &[
    "works",
    "mappings",
    "folders",
    "files",
    "playback",
    "events",
    "write_plans",
    "write_log",
    "settings",
    "holds",
    "show_origins",
    "show_rating_owed",
    "play_sessions",
    "bt_items",
    "media_keys",
    "danmaku",
    "bt_plays",
    "cache_trash",
    "watch_time",
    "theater_links",
    "theater_episode_links",
    "theater_items",
];

/// What a refused command says while Trakt is being written to.
pub const BUSY: &str = "正在送出到 Trakt，請稍候（要停止請按「中止送出」）";

pub fn is_busy(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.to_string().contains(BUSY))
}

pub struct Db {
    pub conn: Connection,
    /// OS file lock held by the process running a write session; tells a
    /// live session from one a crash left behind.
    lock_path: PathBuf,
}

/// 32 hex characters nobody can guess (an id for one saving of a token, fix 1 H3).
pub fn random_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ------------------------------------------------------------ the file at the database path

/// What is at the database path, from the file's own header (read as plain
/// bytes: a test version's file is never opened as a database, so nothing
/// in it changes, its `-wal` included).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// nothing there
    Missing,
    /// an empty file, or an SQLite file with no schema and no mark yet
    Blank,
    /// made by this app (its mark), this schema version
    Ours,
    /// made by this app, an older schema this app can upgrade (version 1 or 2)
    Upgradable(i64),
    /// made by this app, a newer schema: never touched
    Newer(i64),
    /// anything else: a test version's database (no mark), or not ours at all
    TestVersion,
}

/// Classify the file at `path` (see [`FileKind`]). The application id and
/// schema version are written when the database is made, in rollback-journal
/// mode, so the main file's header always has them.
pub fn file_kind(path: &Path) -> Result<FileKind> {
    use std::io::Read;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileKind::Missing),
        Err(e) => return Err(anyhow::Error::new(e).context(format!("讀不了資料庫 {}", path.display()))),
    };
    let mut head = vec![];
    f.by_ref().take(100).read_to_end(&mut head)?;
    // an empty main file with a -wal next to it is a database whose pages are
    // all in its wal (a test version cut off): not blank
    let wal = std::fs::metadata(with_suffix(path, "-wal")).is_ok_and(|m| m.len() > 0);
    if head.is_empty() {
        return Ok(if wal { FileKind::TestVersion } else { FileKind::Blank });
    }
    if head.len() < 100 || &head[..16] != b"SQLite format 3\0" {
        return Ok(FileKind::TestVersion);
    }
    let be = |at: usize| i32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let (user_version, app_id, schema_cookie) = (be(60) as i64, be(68), be(40));
    Ok(match app_id {
        APP_ID if user_version == SCHEMA_VERSION => FileKind::Ours,
        APP_ID if user_version > SCHEMA_VERSION => FileKind::Newer(user_version),
        APP_ID if user_version == 1 || user_version == V2 => FileKind::Upgradable(user_version),
        APP_ID => FileKind::TestVersion,
        0 if user_version == 0 && schema_cookie == 0 && !wal => FileKind::Blank,
        _ => FileKind::TestVersion,
    })
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", p.display()))
}

/// The files SQLite keeps next to a database.
const SIDECARS: &[&str] = &["-wal", "-shm", "-journal"];

/// The start does not go on: what is at the database path is not this
/// version's database (fix 4). Nothing was changed; the owner moves these
/// aside (or renames them) and starts again.
#[derive(Debug, Clone, PartialEq)]
pub struct NotThisVersion {
    /// a newer version's database (its schema version); `None`: a test
    /// version's, or not a database of this app at all
    pub newer: Option<i64>,
    /// what to move aside, the database first: every one of these that is
    /// there (the database, its `-wal`, `-shm`, `-journal`, the play journal folder)
    pub files: Vec<PathBuf>,
}

impl std::fmt::Display for NotThisVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let first = self.files.first().map(|p| p.display().to_string()).unwrap_or_default();
        match self.newer {
            Some(v) => write!(
                f,
                "偵測到較新版本（第 {v} 版）的資料庫，這一版（第 {SCHEMA_VERSION} 版）不能開它。請先把 {first} 移走或改名，再重新開啟（或改用較新版本的 anime-desktop）。"
            )?,
            None => write!(f, "偵測到開發測試版的資料庫，請先把 {first} 移走或改名，再重新開啟。")?,
        }
        if self.files.len() > 1 {
            write!(f, "\n\n同一個資料夾裡這些也要一起移走：")?;
            for p in &self.files[1..] {
                let folder = if p.is_dir() { "（資料夾）" } else { "" };
                write!(f, "\n  {}{folder}", p.display())?;
            }
        }
        write!(f, "\n\n這次什麼都沒有動：沒有改名、沒有刪除，Trakt 與裝置 token 也都沒有清除。")
    }
}
impl std::error::Error for NotThisVersion {}

fn entry_exists(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// What a new database must not be made next to: the database's own
/// files that are there, and a play journal folder with anything in it
/// (its plays belong to that database; given to a new one they would be
/// thrown away).
fn in_the_way(path: &Path, journal: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in std::iter::once(path.to_path_buf()).chain(SIDECARS.iter().map(|s| with_suffix(path, s))) {
        if entry_exists(&p)? {
            out.push(p);
        }
    }
    if entry_exists(journal)? && std::fs::read_dir(journal).with_context(|| format!("讀 {}", journal.display()))?.next().transpose()?.is_some() {
        out.push(journal.to_path_buf());
    }
    Ok(out)
}

/// Before anything at start-up: is the database at `path` this version's
/// (or is there nothing yet, so a new one can be made)? Reads file headers
/// and folder listings only — opens nothing as a database, writes nothing.
/// `journal`: the play journal folder that goes with the database.
pub fn check_at_start(path: &Path, journal: &Path) -> Result<()> {
    match file_kind(path)? {
        FileKind::Ours | FileKind::Upgradable(_) => Ok(()),
        FileKind::Newer(v) => Err(NotThisVersion { newer: Some(v), files: in_the_way(path, journal)? }.into()),
        FileKind::TestVersion => Err(NotThisVersion { newer: None, files: in_the_way(path, journal)? }.into()),
        // nothing of a database: only if nothing a database left is next to it
        FileKind::Missing | FileKind::Blank => {
            let files = in_the_way(path, journal)?;
            let only_blank = files.iter().all(|p| p == path);
            if only_blank {
                Ok(())
            } else {
                Err(NotThisVersion { newer: None, files }.into())
            }
        }
    }
}

/// At start-up (one app at a time, nothing else has the database open):
/// open this app's version-1 database, or make a new one where there is
/// nothing (fix 4). Anything else stops the start with [`NotThisVersion`]
/// and nothing touched ([`check_at_start`]).
pub fn open_at_start(path: &Path, journal: &Path) -> Result<Db> {
    check_at_start(path, journal)?;
    if let FileKind::Upgradable(v) = file_kind(path)? {
        upgrade_at_start(path, v, journal)?;
    }
    Db::open(path)
}

/// What the start says when the copy before the upgrade could not be made.
pub const BACKUP_FAILED: &str = "升級資料庫前的備份沒有成功，這次沒有升級、資料庫沒有改";

/// The copy of the play journal folder made with [`V1_BACKUP`] (phase 3a
/// fix 1, review H2): the journal folder's name with this suffix, next to
/// it (`plays` → `plays.v1-backup`).
pub const V1_JOURNAL_BACKUP_SUFFIX: &str = ".v1-backup";

/// Where the journal folder `journal` is copied before the upgrade.
pub fn v1_journal_backup(journal: &Path) -> PathBuf {
    with_suffix(journal, V1_JOURNAL_BACKUP_SUFFIX)
}

/// The journal copy made with [`V2_BACKUP`] (`plays` → `plays.v2-backup`).
pub const V2_JOURNAL_BACKUP_SUFFIX: &str = ".v2-backup";
/// The journal copy made with [`V3_BACKUP`] (`plays` → `plays.v3-backup`).
pub const V3_JOURNAL_BACKUP_SUFFIX: &str = ".v3-backup";

/// Where the journal folder is copied before the 2 → 3 upgrade.
pub fn v2_journal_backup(journal: &Path) -> PathBuf {
    with_suffix(journal, V2_JOURNAL_BACKUP_SUFFIX)
}

/// Where the journal folder is copied before the downgrade to 2.
pub fn v3_journal_backup(journal: &Path) -> PathBuf {
    with_suffix(journal, V3_JOURNAL_BACKUP_SUFFIX)
}

/// One upgrade step: the version it starts from and the one it writes (a
/// fixed number, never [`SCHEMA_VERSION`]: §7.6), its backup set's names,
/// and what it runs.
struct Step {
    from: i64,
    to: i64,
    backup: &'static str,
    journal_suffix: &'static str,
    sql: &'static str,
}

const STEPS: &[Step] = &[
    Step { from: 1, to: V2, backup: V1_BACKUP, journal_suffix: V1_JOURNAL_BACKUP_SUFFIX, sql: UPGRADE_1_TO_2 },
    Step { from: V2, to: V3, backup: V2_BACKUP, journal_suffix: V2_JOURNAL_BACKUP_SUFFIX, sql: UPGRADE_2_TO_3 },
];

/// Neither half of a backup set is there yet (an earlier attempt the owner
/// has not looked at is never overwritten). `failed`: what the stop says.
fn backup_free(backup: &Path, jbackup: &Path, failed: &str) -> Result<()> {
    for (what, p) in [("備份檔", backup), ("播放紀錄的備份資料夾", jbackup)] {
        if std::fs::symlink_metadata(p).is_ok() {
            bail!("{failed}：{what}已經存在（{}），請先把它移走或改名", p.display());
        }
    }
    Ok(())
}

/// The backup set of one moment (phase 3a fix 1, review H2; §7.6 for the
/// later ones): the database on `conn` (`VACUUM INTO` a temporary file next
/// to it, checked) and the journal folder (every file, checked byte for
/// byte), both under temporary names and renamed into place (the journal
/// first, then the database) only once both are checked. Anything that
/// cannot be made or checked, or either half already there, stops with
/// `failed` and nothing of the set is left.
fn backup_pair(conn: &Connection, backup: &Path, journal: &Path, jbackup: &Path, failed: &str) -> Result<()> {
    let tmp = with_suffix(backup, ".tmp");
    let jtmp = with_suffix(jbackup, ".tmp");
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_dir_all(&jtmp);
    backup_free(backup, jbackup, failed)?;
    let copied = (|| -> Result<()> {
        let dest = tmp.to_string_lossy().replace('\'', "''");
        conn.execute_batch(&format!("VACUUM INTO '{dest}'")).context("複製資料庫")?;
        check_copy(conn, &tmp).context("核對備份")?;
        copy_journal(journal, &jtmp).context("複製播放紀錄")?;
        check_journal_copy(journal, &jtmp).context("核對播放紀錄的備份")?;
        // both checked: into place, the journal first (a start that finds
        // only this one stops as "already there", so nothing is half done)
        std::fs::rename(&jtmp, jbackup).context("播放紀錄備份資料夾改名")?;
        if let Err(e) = std::fs::rename(&tmp, backup) {
            let _ = std::fs::remove_dir_all(jbackup);
            return Err(anyhow::Error::new(e).context("備份檔改名"));
        }
        Ok(())
    })();
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_dir_all(&jtmp);
        return Err(e.context(failed.to_string()));
    }
    Ok(())
}

/// The upgrades (phase 3a 1 → 2; phase 3d part 1 2 → 3, §7.6), at start-up
/// only (one app at a time, nothing else has the database open, nothing
/// writes the journal): from `from` up to [`SCHEMA_VERSION`] at once, each
/// step on its own ([`upgrade_step`]). A step that stops leaves the
/// database at the version before it, as it was.
pub fn upgrade_at_start(path: &Path, from: i64, journal: &Path) -> Result<()> {
    if !STEPS.iter().any(|s| s.from == from) {
        bail!("不知道怎麼把第 {from} 版資料庫升到第 {SCHEMA_VERSION} 版");
    }
    for s in STEPS.iter().filter(|s| s.from >= from) {
        upgrade_step(path, s, journal)?;
    }
    Ok(())
}

fn require_work_uid(conn: &Connection) -> Result<()> {
    let works = conn.prepare("SELECT * FROM works LIMIT 0")?;
    if works.column_index("uid").is_err() {
        bail!(OLD_V2_SHAPE);
    }
    Ok(())
}

/// One step. First the backup, a set of two things from the same moment
/// ([`backup_pair`]): a copy of the database (`VACUUM INTO` a temporary
/// file next to it, checked: `integrity_check`, the same mark and version,
/// the same number of rows in every table) and a copy of the play journal
/// folder (every file, checked byte for byte) — phase 3a fix 1 (review
/// H2): a play the older app could not finish (a crash while playing, a
/// Trakt write session at its end) has its last progress only in the
/// journal; the upgrade then gives that journal to the newer database and
/// removes it, so a rollback to the database copy alone would lose it,
/// while the journal copy lets the older app record it once. Both copies
/// are made under temporary names and renamed into place (the journal
/// first, then the database: [`v1_journal_backup`] and [`V1_BACKUP`] for
/// 1 → 2, [`v2_journal_backup`] and [`V2_BACKUP`] for 2 → 3) only once both
/// are checked; a copy that cannot be made or checked, or either backup
/// already there (from an earlier attempt that the owner has not looked
/// at), stops the start with [`BACKUP_FAILED`], nothing of the backup is
/// left and the database is as it was. Then, in rollback-journal mode (so
/// the new version lands in the main file's header) and one EXCLUSIVE
/// transaction: the step's tables and its own version (`to`, a fixed
/// number). A second start finds the version and does nothing.
fn upgrade_step(path: &Path, s: &Step, journal: &Path) -> Result<()> {
    let backup = path.with_file_name(s.backup);
    let jbackup = with_suffix(journal, s.journal_suffix);
    backup_free(&backup, &jbackup, BACKUP_FAILED)?;
    let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    if s.from == V2 {
        require_work_uid(&conn)?;
    }
    backup_pair(&conn, &backup, journal, &jbackup, BACKUP_FAILED)?;
    // the upgrade itself, in rollback-journal mode: the header of the main
    // file says the new version as soon as this commits (no WAL to checkpoint)
    conn.execute_batch("PRAGMA journal_mode = DELETE;").context("升級資料庫")?;
    conn.execute_batch("BEGIN EXCLUSIVE")?;
    let done = (|| -> Result<()> {
        let (app, v): (i32, i64) = (conn.query_row("PRAGMA application_id", [], |r| r.get(0))?, conn.query_row("PRAGMA user_version", [], |r| r.get(0))?);
        if (app, v) != (APP_ID, s.from) {
            bail!("資料庫不是第 {} 版了（{v}）", s.from);
        }
        conn.execute_batch(s.sql)?;
        conn.pragma_update(None, "user_version", s.to)?;
        Ok(())
    })();
    match done {
        Ok(()) => conn.execute_batch("COMMIT").context("升級資料庫")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e.context("升級資料庫失敗，資料庫沒有改"));
        }
    }
    Ok(())
}

/// What the downgrade says when its v3 copy could not be made.
pub const DOWNGRADE_BACKUP_FAILED: &str = "降版前的第 3 版複本沒有做成，這次沒有降版、資料庫沒有改";

/// Where an older `*.v2-backup` set goes when the downgrade finds one
/// (§7.6 step 5): `db-backups/<UTC time>/` next to the database.
pub const DB_BACKUPS_DIR: &str = "db-backups";

/// Review 2 M④: the moves of the downgrade's step 5, written down (and
/// flushed) before the first one, in `db-backups/`; gone once both halves
/// are moved, or put back. A run cut off between the moves (power loss)
/// leaves it, and the next run knows from it where each half was and went.
pub const MOVE_PLAN: &str = "downgrade-moving.json";

fn write_move_plan(plan: &Path, moves: &[(PathBuf, PathBuf)]) -> Result<()> {
    let v: Vec<[String; 2]> = moves.iter().map(|(f, t)| [f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()]).collect();
    let mut f = std::fs::File::create(plan).with_context(|| format!("寫 {}", plan.display()))?;
    std::io::Write::write_all(&mut f, serde_json::to_string(&v)?.as_bytes())?;
    f.sync_all()?;
    Ok(())
}

/// Where each half of the v2 set is now: in place, where it was moved, or
/// neither.
fn halves_now(moves: &[(PathBuf, PathBuf)]) -> String {
    let places: Vec<String> = moves
        .iter()
        .map(|(from, to)| {
            let at = if std::fs::symlink_metadata(from).is_ok() {
                from.display().to_string()
            } else if std::fs::symlink_metadata(to).is_ok() {
                to.display().to_string()
            } else {
                format!("找不到（應該在 {} 或 {}）", from.display(), to.display())
            };
            format!("{}：{at}", from.file_name().unwrap_or_default().to_string_lossy())
        })
        .collect();
    places.join("；")
}

/// Review 2 M④: a downgrade cut off in step 5 left its plan ([`MOVE_PLAN`]).
/// The database is still version 3 (step 6 never ran). Each half moved goes
/// back where it was; then the plan goes. If one cannot, nothing else is
/// done: the plan stays and the error says where each half is. The copy that
/// run made (step 4: whole and checked) is kept: if it is there the run
/// stops and names it — the database may have changed since, so it is the
/// owner's to move away.
fn undo_cut_move(plan: &Path, backup: &Path, jbackup: &Path) -> Result<()> {
    if !entry_exists(plan)? {
        return Ok(());
    }
    let text = std::fs::read_to_string(plan).with_context(|| format!("讀 {}", plan.display()))?;
    let Ok(moves) = serde_json::from_str::<Vec<[String; 2]>>(&text) else {
        // cut off while it was written: no move had started
        std::fs::remove_file(plan).with_context(|| format!("刪 {}", plan.display()))?;
        return Ok(());
    };
    let moves: Vec<(PathBuf, PathBuf)> = moves.into_iter().map(|[f, t]| (PathBuf::from(f), PathBuf::from(t))).collect();
    let mut restore = Vec::new();
    for (from, to) in &moves {
        match (entry_exists(from)?, entry_exists(to)?) {
            (true, false) => {}
            (false, true) => restore.push((from, to)),
            _ => bail!("上一次降版中斷，無法確認 v2 備份的位置：{}、{}。保留中斷紀錄 {}", from.display(), to.display(), plan.display()),
        }
    }
    for (from, to) in restore {
        if let Err(e) = std::fs::rename(to, from) {
            bail!(
                "上一次降版在移動較舊的 v2 備份時中斷，沒辦法把 {} 放回 {}（{e}），沒有降版，資料庫還是第 3 版。v2 備份的兩件現在在 {}；中斷的紀錄 {} 留著，下次降版會再放一次",
                to.display(),
                from.display(),
                halves_now(&moves),
                plan.display()
            );
        }
    }
    for (_, to) in &moves {
        if let Some(d) = to.parent() {
            let _ = std::fs::remove_dir(d);
        }
    }
    std::fs::remove_file(plan).with_context(|| format!("刪 {}", plan.display()))?;
    if std::fs::symlink_metadata(backup).is_ok() || std::fs::symlink_metadata(jbackup).is_ok() {
        bail!(
            "上一次降版在移動較舊的 v2 備份時中斷：v2 備份已經放回原處（{}），沒有降版，資料庫還是第 3 版。那一次做的第 3 版複本還在：{}、{}（資料夾）；資料庫之後可能又變了，確定不需要這份複本後把它移走或改名，再降版一次",
            halves_now(&moves),
            backup.display(),
            jbackup.display()
        );
    }
    Ok(())
}

/// What [`downgrade_to_v2`] did; its text is what the start prints.
#[derive(Debug, Clone, PartialEq)]
pub struct Downgraded {
    /// rows of `theater_links`, `theater_episode_links`, `theater_items` that are gone
    pub links: i64,
    pub episode_links: i64,
    pub items: i64,
    /// the version-3 copy (database and journal folder): the way forward again
    pub backup: PathBuf,
    pub journal_backup: PathBuf,
    /// where an older `*.v2-backup` set was moved, if there was one
    pub moved_v2_backup: Option<PathBuf>,
    /// review 2 M⑥: version 3's entries in version 2's own tables, gone too:
    /// last positions waiting, `plans` operations, danmaku rows of 放映廳 plays
    pub pending_positions: i64,
    pub pending_plans: i64,
    pub theater_danmaku: i64,
}

impl std::fmt::Display for Downgraded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "資料庫已降回第 2 版。失去的只有放映廳的資料：作品對照 {} 列、逐集指定 {} 列、續看位置 {} 列，還有等著寫進去的續看位置 {} 筆、未決的購買請求 {} 筆、放映廳播放的彈幕 {} 列；播放紀錄、觀看時間與播放日誌都沒有動。\n\n第 3 版的複本（要回到第 3 版時用）：\n  {}\n  {}（資料夾）",
            self.links,
            self.episode_links,
            self.items,
            self.pending_positions,
            self.pending_plans,
            self.theater_danmaku,
            self.backup.display(),
            self.journal_backup.display()
        )?;
        if let Some(m) = &self.moved_v2_backup {
            write!(f, "\n\n原本的第 2 版備份已經移到：\n  {}", m.display())?;
        }
        Ok(())
    }
}

/// Every schema object: type, name, table and SQL, sorted (the root pages
/// are left out: they differ between files with the same schema).
fn schema_of(conn: &Connection) -> Result<Vec<(String, String, String, Option<String>)>> {
    let mut st = conn.prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The version-3 schema as this app makes it: version 1, then each step.
fn v3_schema() -> Result<Vec<(String, String, String, Option<String>)>> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(SCHEMA_V1)?;
    c.execute_batch(UPGRADE_1_TO_2)?;
    c.execute_batch(UPGRADE_2_TO_3)?;
    schema_of(&c)
}

/// The in-place downgrade from 3 to 2 (§7.6; the hidden start flag
/// `--db-downgrade-to-v2`, run before the start's upgrade). The caller
/// holds the single-instance lock (step 1). Then:
///
/// 2. the checks, nothing changed when one fails: this app's mark, exactly
///    version 3, the three theater tables there, every other object as
///    version 3 defines it (`sqlite_master`);
/// 3. `wal_checkpoint(TRUNCATE)`, then rollback-journal mode, so the main
///    file's header is the final state;
/// 4. the version-3 copy, database and journal folder (`*.v3-backup`), made
///    as the upgrade's ([`backup_pair`]);
/// 5. an older `*.v2-backup` set is moved (never removed) into
///    `db-backups/<UTC time>/`, so a later upgrade can make its own;
/// 6. one EXCLUSIVE transaction: the three tables dropped, version 3's
///    entries in version 2's own tables cleared (review 2 M⑥,
///    [`V3_PENDING_POSITIONS`] …), version 2;
/// 7. what was lost and where the copy is ([`Downgraded`]).
pub fn downgrade_to_v2(path: &Path, journal: &Path) -> Result<Downgraded> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        bail!("找不到資料庫 {}，沒有降版", path.display());
    }
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).with_context(|| format!("open {}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // 2. the checks
    let (app, v): (i32, i64) = (conn.query_row("PRAGMA application_id", [], |r| r.get(0))?, conn.query_row("PRAGMA user_version", [], |r| r.get(0))?);
    if app != APP_ID {
        bail!("這不是這個 app 的資料庫，沒有降版：{}", path.display());
    }
    if v != V3 {
        bail!("資料庫是第 {v} 版，不是第 3 版，沒有降版");
    }
    let have = schema_of(&conn)?;
    for t in THEATER_TABLES {
        if !have.iter().any(|(ty, name, _, _)| ty == "table" && name == t) {
            bail!("資料庫沒有 {t} 這張表，不是這個 app 做的第 3 版，沒有降版");
        }
    }
    if have != v3_schema()? {
        bail!("資料庫的結構和第 3 版的定義不同，沒有降版");
    }
    let backup = path.with_file_name(V3_BACKUP);
    let jbackup = v3_journal_backup(journal);
    let plan = path.with_file_name(DB_BACKUPS_DIR).join(MOVE_PLAN);
    undo_cut_move(&plan, &backup, &jbackup)?;
    backup_free(&backup, &jbackup, DOWNGRADE_BACKUP_FAILED)?;
    // 3. everything into the main file, rollback-journal mode
    let (busy, _, _): (i64, i64, i64) = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    if busy != 0 {
        bail!("資料庫還有別的程式開著（WAL 沒辦法寫回主檔），沒有降版");
    }
    let mode: String = conn.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
    if mode != "delete" {
        bail!("資料庫沒辦法切回 rollback-journal 模式（{mode}），沒有降版");
    }
    // 4. the version-3 copy
    backup_pair(&conn, &backup, journal, &jbackup, DOWNGRADE_BACKUP_FAILED)?;
    // 5. an older version-2 set out of the way, kept
    let (v2, jv2) = (path.with_file_name(V2_BACKUP), v2_journal_backup(journal));
    let found: Vec<&PathBuf> = [&v2, &jv2].into_iter().filter(|p| std::fs::symlink_metadata(p).is_ok()).collect();
    let moved_v2_backup = if found.is_empty() {
        None
    } else {
        let root = path.with_file_name(DB_BACKUPS_DIR);
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let mut dir = root.join(&stamp);
        let mut n = 1;
        while std::fs::symlink_metadata(&dir).is_ok() {
            n += 1;
            dir = root.join(format!("{stamp}-{n}"));
        }
        std::fs::create_dir_all(&dir).with_context(|| format!("建立 {}", dir.display()))?;
        let moves: Vec<(PathBuf, PathBuf)> = found.iter().map(|p| ((*p).clone(), dir.join(p.file_name().unwrap_or_default()))).collect();
        // review 2 M④: written down first, so a run cut off between the moves is known
        if let Err(e) = write_move_plan(&plan, &moves) {
            let _ = std::fs::remove_file(&plan);
            let _ = std::fs::remove_file(&backup);
            let _ = std::fs::remove_dir_all(&jbackup);
            let _ = std::fs::remove_dir(&dir);
            return Err(e.context("沒有降版，資料庫還是第 3 版"));
        }
        let mut moved: Vec<&(PathBuf, PathBuf)> = vec![];
        for m in &moves {
            if let Err(e) = std::fs::rename(&m.0, &m.1) {
                // review M7: the pair is not left split — what was moved goes
                // back, and where each half is now is said. Review 2 M④: only
                // once every half is back do this run's v3 copy and the plan go
                // (the database is untouched, still version 3, so the downgrade
                // can simply run again); otherwise both stay
                let back = moved.iter().rev().all(|(from, to)| std::fs::rename(to, from).is_ok());
                if back {
                    let _ = std::fs::remove_dir(&dir);
                    let _ = std::fs::remove_file(&plan);
                    let _ = std::fs::remove_file(&backup);
                    let _ = std::fs::remove_dir_all(&jbackup);
                    bail!("把 {} 移到 {} 失敗（{e}），沒有降版，資料庫還是第 3 版。較舊的 v2 備份現在在 {}", m.0.display(), m.1.display(), halves_now(&moves));
                }
                bail!(
                    "把 {} 移到 {} 失敗（{e}），移過去的那件也放不回去，沒有降版，資料庫還是第 3 版。較舊的 v2 備份現在在 {}；這次的第 3 版複本留著（{}、{}），中斷的紀錄 {} 也留著，下次降版會先把 v2 備份放回原處",
                    m.0.display(),
                    m.1.display(),
                    halves_now(&moves),
                    backup.display(),
                    jbackup.display(),
                    plan.display()
                );
            }
            moved.push(m);
        }
        std::fs::remove_file(&plan).with_context(|| format!("刪 {}", plan.display()))?;
        Some(dir)
    };
    // 6. the tables gone, version 2, in one transaction
    let count = |t: &str| -> Result<i64> { Ok(conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))?) };
    conn.execute_batch("BEGIN EXCLUSIVE")?;
    let done = (|| -> Result<(i64, i64, i64, i64, i64, i64)> {
        let (app, v): (i32, i64) = (conn.query_row("PRAGMA application_id", [], |r| r.get(0))?, conn.query_row("PRAGMA user_version", [], |r| r.get(0))?);
        if (app, v) != (APP_ID, V3) {
            bail!("資料庫不是第 3 版了（{v}）");
        }
        let counts = (count("theater_links")?, count("theater_episode_links")?, count("theater_items")?);
        for t in THEATER_TABLES {
            conn.execute_batch(&format!("DROP TABLE {t}"))?;
        }
        // review 2 M⑥: version 3's entries in version 2's own tables
        let gone = |sql: &str, prefix: &str| -> Result<i64> { Ok(conn.execute(sql, [prefix])? as i64) };
        let positions = gone("DELETE FROM cache WHERE substr(key, 1, length(?1)) = ?1", V3_PENDING_POSITIONS)?;
        let plans = gone("DELETE FROM settings WHERE substr(key, 1, length(?1)) = ?1", V3_PENDING_PLANS)?;
        let danmaku = gone("DELETE FROM danmaku WHERE substr(media_key, 1, length(?1)) = ?1", V3_DANMAKU)?;
        gone("DELETE FROM cache WHERE substr(key, 1, length(?1)) = ?1", &format!("danmaku-sent:{V3_DANMAKU}"))?;
        conn.pragma_update(None, "user_version", V2)?;
        Ok((counts.0, counts.1, counts.2, positions, plans, danmaku))
    })();
    let (links, episode_links, items, pending_positions, pending_plans, theater_danmaku) = match done {
        Ok(c) => {
            conn.execute_batch("COMMIT").context("降版")?;
            c
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e.context("降版失敗，資料庫還是第 3 版"));
        }
    };
    // 7. what was lost
    Ok(Downgraded { links, episode_links, items, backup, journal_backup: jbackup, moved_v2_backup, pending_positions, pending_plans, theater_danmaku })
}

/// The files of the journal folder (none when there is no folder): name and
/// path, files only, sorted by name.
fn journal_files(dir: &Path) -> Result<Vec<(std::ffi::OsString, PathBuf)>> {
    let mut out = vec![];
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(anyhow::Error::new(e).context(format!("讀 {}", dir.display()))),
    };
    for e in rd {
        let e = e?;
        let ty = e.file_type()?;
        if ty.is_symlink() {
            bail!("播放紀錄不能備份連結：{}", e.path().display());
        }
        if ty.is_file() {
            out.push((e.file_name(), e.path()));
        }
    }
    out.sort();
    Ok(out)
}

/// Copy every file of the journal folder `journal` into the new folder `to`
/// (made here; an empty folder when there is no journal), each flushed to
/// disk.
fn copy_journal(journal: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir(to).with_context(|| format!("建立 {}", to.display()))?;
    for (name, from) in journal_files(journal)? {
        let bytes = std::fs::read(&from).with_context(|| format!("讀 {}", from.display()))?;
        let dest = to.join(&name);
        let mut f = std::fs::File::create(&dest).with_context(|| format!("建立 {}", dest.display()))?;
        std::io::Write::write_all(&mut f, &bytes)?;
        f.sync_all()?;
    }
    Ok(())
}

/// The copy at `copy` holds exactly the files of `journal`, byte for byte.
fn check_journal_copy(journal: &Path, copy: &Path) -> Result<()> {
    let (a, b) = (journal_files(journal)?, journal_files(copy)?);
    let names = |v: &[(std::ffi::OsString, PathBuf)]| v.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
    if names(&a) != names(&b) {
        bail!("備份資料夾的檔案和播放紀錄的不同（{} 對 {} 個）", b.len(), a.len());
    }
    for ((name, x), (_, y)) in a.iter().zip(&b) {
        if std::fs::read(x)? != std::fs::read(y)? {
            bail!("備份的 {} 和播放紀錄的不同", name.to_string_lossy());
        }
    }
    Ok(())
}

/// The copy at `copy` is whole and the same as the database on `conn`:
/// `integrity_check` ok, the same mark and version, every table with the
/// same number of rows.
fn check_copy(conn: &Connection, copy: &Path) -> Result<()> {
    let c = Connection::open_with_flags(copy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let ok: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if ok != "ok" {
        bail!("備份檔的完整性檢查：{ok}");
    }
    let mark = |x: &Connection| -> Result<(i32, i64)> { Ok((x.query_row("PRAGMA application_id", [], |r| r.get(0))?, x.query_row("PRAGMA user_version", [], |r| r.get(0))?)) };
    if mark(&c)? != mark(conn)? {
        bail!("備份檔的版本標記和資料庫不同");
    }
    let tables: Vec<String> = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for t in tables {
        let count = |x: &Connection| -> Result<i64> { Ok(x.query_row(&format!("SELECT COUNT(*) FROM \"{t}\""), [], |r| r.get(0))?) };
        let (a, b) = (count(conn)?, count(&c)?);
        if a != b {
            bail!("備份檔的 {t} 有 {b} 筆，資料庫有 {a} 筆");
        }
    }
    Ok(())
}

impl Db {
    /// Open this app's database (made fresh if the path holds nothing yet).
    /// Anything else — a test version's file, a newer schema — is refused
    /// and left as it is.
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        match file_kind(path)? {
            FileKind::Ours | FileKind::Missing | FileKind::Blank => {}
            FileKind::Upgradable(v) => bail!("資料庫是第 {v} 版，還沒升到第 {SCHEMA_VERSION} 版（升級只在 app 啟動時做）"),
            FileKind::Newer(v) => bail!("資料庫是較新的第 {v} 版（這個 app 是第 {SCHEMA_VERSION} 版），不打開"),
            FileKind::TestVersion => bail!("這不是這一版的資料庫（開發測試版留下的？），不打開也不改它：{}", path.display()),
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::init(conn, with_suffix(path, ".write-lock"))
    }

    pub fn open_in_memory() -> Result<Db> {
        let tag = crate::trakt::auth::random_token(6);
        let lock = std::env::temp_dir().join(format!("anime-desktop-mem-{}-{tag}.write-lock", std::process::id()));
        Self::init(Connection::open_in_memory()?, lock)
    }

    /// Make the schema if the file is blank (in rollback-journal mode, so the
    /// mark lands in the main file), check the mark, then switch to WAL.
    fn init(conn: Connection, lock_path: PathBuf) -> Result<Db> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        let mark = |c: &Connection| -> Result<(i32, i64)> { Ok((c.query_row("PRAGMA application_id", [], |r| r.get(0))?, c.query_row("PRAGMA user_version", [], |r| r.get(0))?)) };
        if mark(&conn)? == (0, 0) {
            conn.execute_batch("BEGIN EXCLUSIVE")?;
            let made = (|| -> Result<()> {
                let tables: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))?;
                if mark(&conn)? == (0, 0) && tables == 0 {
                    conn.execute_batch(SCHEMA_V1).context("建立資料庫")?;
                    conn.execute_batch(UPGRADE_1_TO_2).context("建立資料庫")?;
                    conn.execute_batch(UPGRADE_2_TO_3).context("建立資料庫")?;
                    conn.pragma_update(None, "application_id", APP_ID)?;
                    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
                }
                Ok(())
            })();
            match made {
                Ok(()) => conn.execute_batch("COMMIT")?,
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(e);
                }
            }
        }
        match mark(&conn)? {
            (APP_ID, SCHEMA_VERSION) => {}
            (APP_ID, v) if v > SCHEMA_VERSION => bail!("資料庫是較新的第 {v} 版（這個 app 是第 {SCHEMA_VERSION} 版），不打開"),
            (APP_ID, v) if v >= 1 => bail!("資料庫是第 {v} 版，還沒升到第 {SCHEMA_VERSION} 版（升級只在 app 啟動時做）"),
            _ => bail!("這不是這個 app 的資料庫，不打開也不改它"),
        }
        require_work_uid(&conn)?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        let db = Db { conn, lock_path };
        db.set_session_guard(true)?;
        Ok(db)
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// The owner's rule (2026-11-27): while a write session runs, nothing else
    /// may change. Every connection gets TEMP triggers that refuse a write to
    /// the guarded tables while a `write_session` row exists, so no command
    /// can slip a change in between the session's checks and its POSTs. Only
    /// the session's own connection switches them off.
    pub fn set_session_guard(&self, on: bool) -> Result<()> {
        let mut sql = String::new();
        for t in GUARDED {
            for op in ["INSERT", "UPDATE", "DELETE"] {
                let name = format!("busy_{t}_{}", op.to_ascii_lowercase());
                if on {
                    sql.push_str(&format!(
                        "CREATE TEMP TRIGGER IF NOT EXISTS {name} BEFORE {op} ON main.{t} \
                         WHEN EXISTS (SELECT 1 FROM main.write_session) BEGIN SELECT RAISE(ABORT, '{BUSY}'); END;"
                    ));
                } else {
                    sql.push_str(&format!("DROP TRIGGER IF EXISTS temp.{name};"));
                }
            }
        }
        self.conn.execute_batch(&sql)?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Run `f` in an IMMEDIATE transaction (takes the write lock up front, so a
    /// read-then-write inside is atomic across connections and processes).
    /// Inside a transaction already, `f` simply joins it.
    pub fn immediate<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f();
        }
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)?;
        let value = f()?;
        tx.commit()?;
        Ok(value)
    }

    // ------------------------------------------------------------ settings

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute("INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![key, value])?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn flag(&self, key: &str) -> Result<bool> {
        Ok(self.setting(key)?.as_deref() == Some("true"))
    }

    // ------------------------------------------------------------ cache

    pub fn cache_get(&self, key: &str) -> Result<Option<(String, String)>> {
        Ok(self.conn.query_row("SELECT value, fetched_at FROM cache WHERE key = ?1", [key], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    pub fn cache_put(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO cache(key, value, fetched_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, fetched_at = excluded.fetched_at",
            params![key, value, now()],
        )?;
        Ok(())
    }

    /// Drop every cache entry whose key starts with `prefix` (compared as
    /// text, no wildcards); returns how many went.
    pub fn cache_delete_prefix(&self, prefix: &str) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM cache WHERE substr(key, 1, length(?1)) = ?1", [prefix])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(db: &Db) -> Vec<String> {
        db.conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }

    #[test]
    fn failed_commit_leaves_the_connection_ready_for_a_new_transaction() -> Result<()> {
        let db = Db::open_in_memory()?;
        let failed = db.immediate(|| {
            db.conn.execute_batch("PRAGMA defer_foreign_keys = ON")?;
            db.conn.execute("INSERT INTO events(work_id, ep, event, at) VALUES(99,1,'watched','now')", [])?;
            Ok(())
        });
        assert!(failed.is_err());
        assert!(db.conn.is_autocommit());
        assert_eq!(db.conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0))?, 0);
        db.immediate(|| db.set_setting("after_rollback", "ok"))
    }

    #[test]
    fn invalid_journal_path_prevents_database_creation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("db");
        let journal = dir.path().join("plays");
        std::fs::write(&journal, b"existing data")?;
        assert!(open_at_start(&db, &journal).is_err());
        assert!(!db.exists());
        assert_eq!(std::fs::read(journal)?, b"existing data");
        Ok(())
    }

    #[test]
    fn unsupported_v2_stays_v2_without_backups() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let conn = Connection::open(&path)?;
        conn.execute_batch("CREATE TABLE works(id INTEGER PRIMARY KEY)")?;
        conn.pragma_update(None, "application_id", APP_ID)?;
        conn.pragma_update(None, "user_version", V2)?;
        drop(conn);
        let before = std::fs::read(&path)?;
        let error = open_at_start(&path, &dir.path().join("plays")).err().expect("must refuse obsolete v2");
        assert_eq!(error.to_string(), OLD_V2_SHAPE);
        assert_eq!(std::fs::read(&path)?, before);
        assert!(!dir.path().join(V2_BACKUP).exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn journal_backup_refuses_linked_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source");
        std::fs::write(&source, b"{}")?;
        std::os::unix::fs::symlink(source, dir.path().join("play.json"))?;
        assert!(journal_files(dir.path()).is_err());
        Ok(())
    }

    #[test]
    fn ambiguous_interrupted_move_keeps_the_entire_recovery_plan() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let plan = dir.join(MOVE_PLAN);
        let moves = [(dir.join("db"), dir.join("db.old")), (dir.join("plays"), dir.join("plays.old"))];
        write_move_plan(&plan, &moves)?;
        std::fs::write(&moves[0].1, b"original")?;
        for both in [false, true] {
            if both {
                std::fs::create_dir(&moves[1].0)?;
                std::fs::create_dir(&moves[1].1)?;
            }
            assert!(undo_cut_move(&plan, &dir.join("v3"), &dir.join("plays.v3")).is_err());
            assert!(plan.exists());
            assert!(!moves[0].0.exists());
            assert_eq!(std::fs::read(&moves[0].1)?, b"original");
        }
        Ok(())
    }

    /// One schema, marked as this app's, version 3 (phase 3d part 1); opening again changes nothing.
    #[test]
    fn a_new_database_is_version_3_of_this_app() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.schema_version().unwrap(), 3);
        let app: i32 = db.conn.query_row("PRAGMA application_id", [], |r| r.get(0)).unwrap();
        assert_eq!(app, APP_ID);
        for t in [
            "works",
            "mappings",
            "folders",
            "files",
            "playback",
            "events",
            "write_plans",
            "write_log",
            "settings",
            "cache",
            "write_session",
            "holds",
            "play_sessions",
            "show_origins",
            "show_rating_owed",
            "bt_items",
            "bt_plays",
            "cache_trash",
            "media_keys",
            "danmaku",
            "watch_time",
            "theater_links",
            "theater_episode_links",
            "theater_items",
        ] {
            assert!(tables(&db).contains(&t.to_string()), "missing table {t}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite3");
        {
            let db = Db::open(&path).unwrap();
            db.set_setting("k", "v").unwrap();
        }
        assert_eq!(file_kind(&path).unwrap(), FileKind::Ours, "the mark is in the main file's header");
        let db = Db::open(&path).unwrap();
        assert_eq!(db.setting("k").unwrap().as_deref(), Some("v"));
        let mode: String = db.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
    }

    /// A file this app did not make (a test version's, any version; or not
    /// a database) and a newer schema are refused by `Db::open` and left
    /// byte for byte as they were.
    #[test]
    fn a_file_this_app_did_not_make_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let test = dir.path().join("test.sqlite3");
        {
            let c = Connection::open(&test).unwrap();
            c.execute_batch("CREATE TABLE works(id INTEGER PRIMARY KEY); PRAGMA user_version = 9;").unwrap();
        }
        let newer = dir.path().join("newer.sqlite3");
        {
            let c = Connection::open(&newer).unwrap();
            c.execute_batch(&format!("CREATE TABLE x(a); PRAGMA application_id = {APP_ID}; PRAGMA user_version = 4;")).unwrap();
        }
        let junk = dir.path().join("junk.sqlite3");
        std::fs::write(&junk, b"not a database at all").unwrap();
        assert_eq!(file_kind(&test).unwrap(), FileKind::TestVersion);
        assert_eq!(file_kind(&newer).unwrap(), FileKind::Newer(4));
        assert_eq!(file_kind(&junk).unwrap(), FileKind::TestVersion);
        assert_eq!(file_kind(&dir.path().join("none")).unwrap(), FileKind::Missing);
        for p in [&test, &newer, &junk] {
            let before = std::fs::read(p).unwrap();
            assert!(Db::open(p).is_err(), "{}", p.display());
            assert_eq!(std::fs::read(p).unwrap(), before, "{} unchanged", p.display());
        }
        // and the start does not touch it either (fix 4)
        let e = open_at_start(&newer, &dir.path().join("plays")).err().expect("refused");
        assert_eq!(e.downcast_ref::<NotThisVersion>().map(|n| n.newer), Some(Some(4)), "{e:#}");
        assert!(newer.exists());
    }

    /// A version-1 database of this app with rows in it, as the owner has
    /// one (made from the version-1 schema, its mark, in WAL mode like the
    /// app leaves it).
    fn version_1_database(path: &Path) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(SCHEMA_V1).unwrap();
        c.pragma_update(None, "application_id", APP_ID).unwrap();
        c.pragma_update(None, "user_version", 1).unwrap();
        c.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        c.execute("INSERT INTO works(bgm_id, name, name_cn, air_date, platform, eps, image_url, shelf, added_at, updated_at) VALUES (7, 'テスト', '測試', NULL, 'TV', 12, '', 'watching', 'n', 'n')", []).unwrap();
        c.execute("INSERT INTO settings(key, value) VALUES ('k', 'v')", []).unwrap();
        c.execute("INSERT INTO cache(key, value, fetched_at) VALUES ('c', 'x', 'n')", []).unwrap();
    }

    fn mark_of(path: &Path) -> (i32, i64) {
        let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        (c.query_row("PRAGMA application_id", [], |r| r.get(0)).unwrap(), c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap())
    }

    fn count(path: &Path, table: &str) -> i64 {
        let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    /// Phase 3a: the start upgrades this app's version-1 database to 2 —
    /// after a copy next to it that is whole and the same — keeping every
    /// row; the copy is still version 1; a second start finds version 2 and
    /// makes no second copy. `Db::open` alone (not the start) refuses a
    /// version-1 database and upgrades nothing.
    #[test]
    fn p3a_a_version_1_database_is_upgraded_at_start_after_a_checked_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_1_database(&path);
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(1));
        assert!(check_at_start(&path, &plays).is_ok(), "a database this app can upgrade is not in the way");
        // not at start-up: refused, nothing done
        let e = Db::open(&path).err().expect("refused");
        assert!(e.to_string().contains("還沒升到第 3 版"), "{e:#}");
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(1));
        let backup = path.with_file_name(V1_BACKUP);
        assert!(!backup.exists());
        // the start: copy, check, upgrade
        let db = open_at_start(&path, &plays).unwrap();
        assert_eq!(db.schema_version().unwrap(), 3);
        assert!(tables(&db).contains(&"watch_time".to_string()));
        assert_eq!(db.setting("k").unwrap().as_deref(), Some("v"));
        let works: i64 = db.conn.query_row("SELECT COUNT(*) FROM works", [], |r| r.get(0)).unwrap();
        assert_eq!(works, 1, "every row kept");
        let mode: String = db.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal", "back in WAL mode for the app");
        drop(db);
        assert_eq!(file_kind(&path).unwrap(), FileKind::Ours, "the main file's header says version 3");
        assert!(!with_suffix(&backup, ".tmp").exists(), "no temporary copy left");
        assert_eq!(mark_of(&backup), (APP_ID, 1), "the copy is the version-1 database");
        assert_eq!((count(&backup, "works"), count(&backup, "settings"), count(&backup, "cache")), (1, 1, 1));
        let c = Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let ok: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(ok, "ok");
        let has: i64 = c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'watch_time'", [], |r| r.get(0)).unwrap();
        assert_eq!(has, 0, "the copy has no new table");
        drop(c);
        // the copy's bytes stay: a second start finds version 3 and copies nothing
        let bytes = std::fs::read(&backup).unwrap();
        let modified = std::fs::metadata(&backup).unwrap().modified().unwrap();
        let again = open_at_start(&path, &plays).unwrap();
        assert_eq!(again.schema_version().unwrap(), 3);
        drop(again);
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&backup).unwrap().modified().unwrap(), modified);
        // the old app (version 1 only) would see a newer database: that message names the file to move aside
        let n = NotThisVersion { newer: Some(2), files: vec![path.clone()] };
        assert!(n.to_string().contains("較新版本（第 2 版）"));
    }

    /// Phase 3a: when the copy cannot be made (nothing can be written where
    /// it goes), or a copy is already there, the start stops and the
    /// database is as it was — still version 1, byte for byte; no
    /// temporary file left. A later start with the way clear upgrades.
    #[test]
    fn p3a_no_upgrade_without_its_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_1_database(&path);
        // a checkpoint, so the bytes compared are the whole database
        Connection::open(&path).unwrap().execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let before = std::fs::read(&path).unwrap();
        let backup = path.with_file_name(V1_BACKUP);
        // 1. the copy cannot be written: a folder sits where its temporary file goes
        std::fs::create_dir_all(with_suffix(&backup, ".tmp")).unwrap();
        std::fs::write(with_suffix(&backup, ".tmp").join("keep"), b"x").unwrap();
        let e = open_at_start(&path, &plays).err().expect("the start stops");
        assert!(format!("{e:#}").contains(BACKUP_FAILED), "{e:#}");
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(1), "still version 1");
        assert_eq!(std::fs::read(&path).unwrap(), before, "byte for byte as it was");
        assert!(!backup.exists(), "no backup claimed");
        std::fs::remove_dir_all(with_suffix(&backup, ".tmp")).unwrap();
        // 2. a copy is already there (an earlier attempt): not overwritten, the start stops
        std::fs::write(&backup, b"an earlier copy the owner has not looked at").unwrap();
        let e = open_at_start(&path, &plays).err().expect("the start stops");
        assert!(format!("{e:#}").contains(BACKUP_FAILED) && format!("{e:#}").contains("備份檔已經存在"), "{e:#}");
        assert_eq!(std::fs::read(&backup).unwrap(), b"an earlier copy the owner has not looked at");
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(1));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!with_suffix(&backup, ".tmp").exists());
        // 3. the way is clear: upgraded
        std::fs::remove_file(&backup).unwrap();
        let db = open_at_start(&path, &plays).unwrap();
        assert_eq!(db.schema_version().unwrap(), 3);
        assert_eq!(mark_of(&backup), (APP_ID, 1));
    }

    /// Phase 3a: a database that is not this app's, or newer than 2, is
    /// still refused exactly as before — never "upgraded".
    #[test]
    fn p3a_only_this_apps_version_1_is_upgraded() {
        let tmp = tempfile::tempdir().unwrap();
        let plays = tmp.path().join("plays");
        // a test version's database at version 1 (no mark)
        let unmarked = tmp.path().join("unmarked.sqlite3");
        Connection::open(&unmarked).unwrap().execute_batch("CREATE TABLE works(id INTEGER PRIMARY KEY); PRAGMA user_version = 1;").unwrap();
        // this app's mark with a version it never had
        let odd = tmp.path().join("odd.sqlite3");
        Connection::open(&odd).unwrap().execute_batch(&format!("CREATE TABLE x(a); PRAGMA application_id = {APP_ID}; PRAGMA user_version = 0;")).unwrap();
        // newer than this app
        let newer = tmp.path().join("newer.sqlite3");
        Connection::open(&newer).unwrap().execute_batch(&format!("CREATE TABLE x(a); PRAGMA application_id = {APP_ID}; PRAGMA user_version = 4;")).unwrap();
        for (p, newer_v) in [(&unmarked, None), (&odd, None), (&newer, Some(4))] {
            let before = std::fs::read(p).unwrap();
            let e = open_at_start(p, &plays).err().unwrap_or_else(|| panic!("{} was opened", p.display()));
            let n = e.downcast_ref::<NotThisVersion>().unwrap_or_else(|| panic!("{e:#}"));
            assert_eq!(n.newer, newer_v, "{}", p.display());
            assert_eq!(std::fs::read(p).unwrap(), before, "{} unchanged", p.display());
            assert!(!p.with_file_name(V1_BACKUP).exists(), "no copy of {}", p.display());
        }
        assert!(upgrade_at_start(&newer, 4, &plays).is_err(), "no upgrade from anything but 1 and 2");
    }

    /// Every file and folder under `dir`: its path, its bytes (`None`: a
    /// folder) and when it was last written.
    fn snapshot(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>, std::time::SystemTime)> {
        let mut out = vec![];
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let md = std::fs::symlink_metadata(e.path()).unwrap();
                if md.is_dir() {
                    todo.push(e.path());
                    out.push((e.path(), None, md.modified().unwrap()));
                } else {
                    out.push((e.path(), Some(std::fs::read(e.path()).unwrap()), md.modified().unwrap()));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// A test version's database in WAL mode as a crash left it at `path`:
    /// rows only in its `-wal`, its `-shm` next to it (copied from `src`
    /// while the test version had it open).
    fn crashed_test_version(src: &Path, path: &Path) {
        std::fs::create_dir_all(src).unwrap();
        let from = src.join("anime-desktop.sqlite3");
        let old = Connection::open(&from).unwrap();
        old.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0; CREATE TABLE works(id INTEGER PRIMARY KEY, name TEXT); PRAGMA user_version = 8;").unwrap();
        old.execute("INSERT INTO works(name) VALUES ('only in the wal')", []).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for s in ["", "-wal", "-shm"] {
            std::fs::copy(with_suffix(&from, s), with_suffix(path, s)).unwrap();
        }
    }

    /// Fix 4 (owner 2026-11-29): no rebuild. Whatever is at the database
    /// path that is not this version's database — a test version's (open,
    /// or as a crash left it with its `-wal` and `-shm`), a newer one, this
    /// app's mark at another version, a file that is not a database,
    /// `-wal` / `-shm` without their database, a play journal without its
    /// database — the start stops and every file and folder stays exactly
    /// as it was (bytes and times); the owner is told the full path of each
    /// thing to move aside.
    #[test]
    fn fix4_nothing_is_touched_whatever_is_there() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let case = |name: &str| tmp.path().join(name).join("anime-desktop.sqlite3");
        // a test version as a crash left it: database, -wal, -shm, and its play journal
        let crashed = case("crashed");
        crashed_test_version(&src.path().join("a"), &crashed);
        let plays = crashed.parent().unwrap().join("plays");
        std::fs::create_dir_all(&plays).unwrap();
        std::fs::write(plays.join("v8play.json"), b"{\"token\":\"v8play\"}").unwrap();
        // a test version still open
        let open = case("open");
        std::fs::create_dir_all(open.parent().unwrap()).unwrap();
        let still_open = Connection::open(&open).unwrap();
        still_open.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE works(id INTEGER PRIMARY KEY); PRAGMA user_version = 8; BEGIN; SELECT * FROM works;").unwrap();
        // a newer version's
        let newer = case("newer");
        std::fs::create_dir_all(newer.parent().unwrap()).unwrap();
        Connection::open(&newer).unwrap().execute_batch(&format!("CREATE TABLE x(a); PRAGMA application_id = {APP_ID}; PRAGMA user_version = 4;")).unwrap();
        // this app's mark at another version (not version 1)
        let marked0 = case("marked0");
        std::fs::create_dir_all(marked0.parent().unwrap()).unwrap();
        Connection::open(&marked0).unwrap().execute_batch(&format!("CREATE TABLE x(a); PRAGMA application_id = {APP_ID};")).unwrap();
        // not a database
        let junk = case("junk");
        std::fs::create_dir_all(junk.parent().unwrap()).unwrap();
        std::fs::write(&junk, b"not a database at all").unwrap();
        // the database moved away, its -wal and -shm left behind
        let orphans = case("orphans");
        crashed_test_version(&src.path().join("b"), &orphans);
        std::fs::remove_file(&orphans).unwrap();
        // an empty database file with a -shm of something else
        let blank = case("blank");
        std::fs::create_dir_all(blank.parent().unwrap()).unwrap();
        std::fs::write(&blank, b"").unwrap();
        std::fs::write(with_suffix(&blank, "-shm"), vec![7u8; 32768]).unwrap();
        // no database, but a play journal of one
        let journal_only = case("journal-only");
        std::fs::create_dir_all(journal_only.parent().unwrap().join("plays")).unwrap();
        std::fs::write(journal_only.parent().unwrap().join("plays").join("t.json"), b"{}").unwrap();
        let s = |p: &Path, x: &str| with_suffix(p, x);
        let j = |p: &Path| p.parent().unwrap().join("plays");
        for (path, newer_v, files) in [
            (&crashed, None, vec![crashed.clone(), s(&crashed, "-wal"), s(&crashed, "-shm"), j(&crashed)]),
            (&open, None, vec![open.clone(), s(&open, "-wal"), s(&open, "-shm")]),
            (&newer, Some(4), vec![newer.clone()]),
            (&marked0, None, vec![marked0.clone()]),
            (&junk, None, vec![junk.clone()]),
            (&orphans, None, vec![s(&orphans, "-wal"), s(&orphans, "-shm")]),
            (&blank, None, vec![blank.clone(), s(&blank, "-shm")]),
            (&journal_only, None, vec![j(&journal_only)]),
        ] {
            let before = snapshot(tmp.path());
            for _ in 0..2 {
                let e = open_at_start(path, &j(path)).err().unwrap_or_else(|| panic!("{} was opened", path.display()));
                let n = e.downcast_ref::<NotThisVersion>().unwrap_or_else(|| panic!("{e:#}"));
                assert_eq!((n.newer, &n.files), (newer_v, &files), "{}", path.display());
                let text = n.to_string();
                assert!(text.contains(&format!("請先把 {} 移走或改名，再重新開啟", files[0].display())), "{text}");
                for f in &files[1..] {
                    assert!(text.contains(&f.display().to_string()), "{text}");
                }
                if newer_v.is_none() {
                    assert!(text.starts_with("偵測到開發測試版的資料庫，請先把 "), "{text}");
                }
                assert!(text.contains("這次什麼都沒有動"), "{text}");
                assert!(check_at_start(path, &j(path)).is_err());
            }
            assert_eq!(snapshot(tmp.path()), before, "{}: nothing renamed, removed, made or written", path.display());
        }
        // the test version's database is still its own: the rows of its wal are there
        drop(still_open);
        let b = Connection::open(&crashed).unwrap();
        let name: String = b.query_row("SELECT name FROM works", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "only in the wal");
    }

    /// A new database is made only where there is nothing (no database file
    /// or an empty one, nothing next to it, no play journal with anything in
    /// it); this app's own database is opened as it is.
    #[test]
    fn fix4_a_new_database_only_where_there_is_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        let db = open_at_start(&path, &plays).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
        db.set_setting("k", "v").unwrap();
        // this app's database, open (its -wal, -shm next to it), and a journal folder with a play
        std::fs::create_dir_all(&plays).unwrap();
        std::fs::write(plays.join("t.json"), b"{}").unwrap();
        assert!(with_suffix(&path, "-wal").exists());
        let again = open_at_start(&path, &plays).unwrap();
        assert_eq!(again.setting("k").unwrap().as_deref(), Some("v"));
        drop((db, again));
        // an empty file, nothing next to it: the database is made in it
        let blank = tmp.path().join("blank").join("anime-desktop.sqlite3");
        std::fs::create_dir_all(blank.parent().unwrap()).unwrap();
        std::fs::write(&blank, b"").unwrap();
        std::fs::create_dir_all(blank.parent().unwrap().join("plays")).unwrap();
        assert_eq!(open_at_start(&blank, &blank.parent().unwrap().join("plays")).unwrap().schema_version().unwrap(), SCHEMA_VERSION);
    }

    /// The owner's lock: while a write session row exists, another connection
    /// cannot change anything; the session's own connection (guard off) can.
    #[test]
    fn a_write_session_refuses_writes_from_other_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sqlite3");
        let session = Db::open(&path).unwrap();
        let other = Db::open(&path).unwrap();
        other.set_setting("k", "before").unwrap();
        session.set_session_guard(false).unwrap();
        session.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, 1, 'a', 'n')", []).unwrap();
        let e = other.set_setting("k", "during").unwrap_err();
        assert!(is_busy(&e), "a write from another connection is refused");
        assert!(other.immediate(|| other.set_setting("k", "during")).is_err());
        assert_eq!(other.setting("k").unwrap().as_deref(), Some("before"), "reads still work");
        other.cache_put("calendar", "x").unwrap(); // the cache is not guarded
        session.set_setting("k", "session").unwrap();
        session.conn.execute("DELETE FROM write_session", []).unwrap();
        other.set_setting("k", "after").unwrap();
        assert_eq!(other.setting("k").unwrap().as_deref(), Some("after"));
    }

    #[test]
    fn plan_status_is_constrained() {
        let db = Db::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO works(name, added_at, updated_at) VALUES ('x', 'n', 'n')", []).unwrap();
        let bad = db.conn.execute(
            "INSERT INTO write_plans(work_id, created_at, status, target_json, ops_json, notes_json, book_json, hash)
             VALUES (1, 'n', 'sent_anyway', '{}', '[]', '[]', '{}', 'h')",
            [],
        );
        assert!(bad.is_err());
    }

    /// What a version-1 app left: a work with a folder and an episode file
    /// on disk (`dir`), a play of that file cut off by a crash — its
    /// `play_sessions` row (token `tok1`), and its last progress (85.7 %)
    /// only in the play journal — plus a temporary file a cut-off write left.
    fn version_1_with_a_play_in_the_journal(path: &Path, plays: &Path, dir: &Path) -> crate::journal::Entry {
        version_1_database(path);
        std::fs::create_dir_all(dir).unwrap();
        let file = dir.join("ep04.mkv");
        std::fs::write(&file, vec![4u8; 10]).unwrap();
        let md = std::fs::metadata(&file).unwrap();
        let mtime = md.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos().to_string();
        let c = Connection::open(path).unwrap();
        c.execute("INSERT INTO folders(id, path, work_id, added_at) VALUES (1, ?1, 1, 'n')", [dir.to_string_lossy()]).unwrap();
        c.execute("INSERT INTO files(id, folder_id, path, size, episode, parsed_json, seen_at) VALUES (5, 1, ?1, 10, 4, '{}', 'n')", [file.to_string_lossy()]).unwrap();
        c.execute(
            "INSERT INTO play_sessions(token, file_id, work_id, path, size, mtime, started_at) VALUES ('tok1', 5, 1, ?1, 10, ?2, 'n')",
            params![file.to_string_lossy(), mtime],
        )
        .unwrap();
        let entry = crate::journal::Entry {
            token: "tok1".into(),
            kind: crate::journal::PlayKind::File,
            sample: crate::store::Sample { position: Some(1200.0), duration: Some(1400.0), percent: Some(85.7), watched_sec: 0.0 },
            ended: false,
            item: None,
            until_restart: false,
        };
        crate::journal::Journal::new(plays).write(&entry).unwrap();
        std::fs::write(plays.join("tok9.tmp"), b"{\"tok").unwrap();
        entry
    }

    /// Every file of a folder: name and bytes, sorted (an absent folder: none).
    fn files_of(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_file())
            .map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap()))
            .collect();
        out.sort();
        out
    }

    /// Phase 3a fix 1 (review H2): the backup made before the upgrade is the
    /// database *and* the play journal from the same moment. A version-1
    /// play cut off by a crash has its last progress only in the journal;
    /// the upgrade gives it to the version-2 database and removes it from
    /// the journal. Going back the way the report says — the version-2
    /// database, its sidecars and the journal folder moved away, the two
    /// copies put in their place — hands the version-1 app its database as
    /// it was, with the journal entry still to record: it is recorded once
    /// there, as it was once in the version-2 database.
    #[test]
    fn p3a_fix1_h2_the_backup_is_the_database_and_its_journal_together() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        let entry = version_1_with_a_play_in_the_journal(&path, &plays, &tmp.path().join("lib"));
        let journal_before = files_of(&plays);
        assert_eq!(journal_before.len(), 2, "the entry and the cut-off temporary file");
        // the start: the backup set, the upgrade, then the journal is given to the version-2 database (what `AppState` does next)
        let db = open_at_start(&path, &plays).unwrap();
        let journal = crate::journal::Journal::new(&plays);
        let recovered = crate::journal::recover(&db, &journal).unwrap();
        assert!(
            matches!(recovered.as_slice(), [a] if a.token == "tok1" && matches!(a.end, crate::store::PlayEnd::Recorded { work_id: 1, episode: 4, watched: true })),
            "{recovered:?}"
        );
        let count = |c: &Connection, t: &str| -> i64 { c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap() };
        assert_eq!((count(&db.conn, "events"), count(&db.conn, "play_sessions")), (1, 0), "recorded once in version 2");
        assert!(journal.all().is_empty() && files_of(&plays).is_empty(), "the journal was given and removed");
        drop(db);
        // the backup set: the database as it was, and the journal as it was, nothing half done
        let backup = path.with_file_name(V1_BACKUP);
        let jbackup = v1_journal_backup(&plays);
        assert_eq!(jbackup, tmp.path().join("plays.v1-backup"));
        assert_eq!(files_of(&jbackup), journal_before, "the journal copy is the journal, byte for byte");
        assert!(!with_suffix(&backup, ".tmp").exists() && !with_suffix(&jbackup, ".tmp").exists());
        {
            let b = Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            assert_eq!(mark_of(&backup), (APP_ID, 1));
            assert_eq!((count(&b, "events"), count(&b, "play_sessions")), (0, 1), "the copy still has the open session, no event");
        }
        // going back (docs/phase3a-report.md §4): the version-2 database, its sidecars and the journal folder away, the copies in their place
        let aside = tmp.path().join("v2-moved-aside");
        std::fs::create_dir_all(&aside).unwrap();
        std::fs::rename(&path, aside.join("anime-desktop.sqlite3")).unwrap();
        for s in SIDECARS {
            let p = with_suffix(&path, s);
            if p.exists() {
                std::fs::rename(&p, aside.join(format!("anime-desktop.sqlite3{s}"))).unwrap();
            }
        }
        std::fs::rename(&plays, aside.join("plays")).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        std::fs::rename(&jbackup, &plays).unwrap();
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(1), "a version-1 database again");
        assert_eq!(journal.all(), vec![entry.clone()], "the version-1 app finds the play still to record");
        let v1 = Connection::open(&path).unwrap();
        assert_eq!((count(&v1, "events"), count(&v1, "play_sessions")), (0, 1));
        // the version-1 app's recovery, stood in for here (version 1 has no `watch_time`; its end of a file play is the resume point,
        // the episode event and the session row gone, in one transaction — `store::end_play_with` without the watch row)
        v1.execute_batch(&format!(
            "BEGIN; INSERT INTO playback(file_id, position_sec, duration_sec, percent, updated_at) VALUES (5, 1200.0, 1400.0, 85.7, 'n');
             INSERT INTO events(work_id, ep, event, at) VALUES (1, 4, '{}', 'n'); DELETE FROM play_sessions WHERE token = 'tok1'; COMMIT;",
            crate::store::event_to_str(&crate::model::EpisodeEvent::Progress(85.7))
        ))
        .unwrap();
        journal.remove("tok1");
        assert_eq!((count(&v1, "events"), count(&v1, "play_sessions")), (1, 0), "recorded once in version 1 too");
        assert!(journal.all().is_empty());
        // and the version-2 database moved aside still has its own one record (the owner can take either)
        let v2 = Connection::open(aside.join("anime-desktop.sqlite3")).unwrap();
        assert_eq!(count(&v2, "events"), 1);
    }

    /// Phase 3a fix 1 (review H2): no upgrade without the journal copy. When
    /// the journal copy cannot be made, or a journal backup is already there,
    /// the start stops, the database is byte for byte as it was, and neither
    /// half of the backup is left claimed (nothing half done). With the way
    /// clear, both copies are made, the journal copy with the entry.
    #[test]
    fn p3a_fix1_h2_no_upgrade_without_the_journal_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        let entry = version_1_with_a_play_in_the_journal(&path, &plays, &tmp.path().join("lib"));
        Connection::open(&path).unwrap().execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let before = std::fs::read(&path).unwrap();
        let journal_before = files_of(&plays);
        let backup = path.with_file_name(V1_BACKUP);
        let jbackup = v1_journal_backup(&plays);
        let nothing_claimed = |why: &str| {
            assert!(!backup.exists() && !with_suffix(&backup, ".tmp").exists(), "{why}: no database copy claimed");
            assert!(!jbackup.exists() && !with_suffix(&jbackup, ".tmp").exists(), "{why}: no journal copy claimed");
            assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(1), "{why}: still version 1");
            assert_eq!(std::fs::read(&path).unwrap(), before, "{why}: byte for byte as it was");
            assert_eq!(files_of(&plays), journal_before, "{why}: the journal untouched");
        };
        // 1. the journal copy cannot be made: a file sits where its temporary folder goes
        std::fs::write(with_suffix(&jbackup, ".tmp"), b"in the way").unwrap();
        let e = open_at_start(&path, &plays).err().expect("the start stops");
        assert!(format!("{e:#}").contains(BACKUP_FAILED) && format!("{e:#}").contains("複製播放紀錄"), "{e:#}");
        std::fs::remove_file(with_suffix(&jbackup, ".tmp")).unwrap();
        nothing_claimed("journal copy impossible");
        // 2. a journal backup is already there (an earlier attempt the owner has not looked at): not overwritten, the start stops
        std::fs::create_dir_all(&jbackup).unwrap();
        std::fs::write(jbackup.join("old.json"), b"{}").unwrap();
        let e = open_at_start(&path, &plays).err().expect("the start stops");
        assert!(format!("{e:#}").contains(BACKUP_FAILED) && format!("{e:#}").contains("播放紀錄的備份資料夾已經存在"), "{e:#}");
        assert_eq!(files_of(&jbackup), vec![("old.json".to_string(), b"{}".to_vec())], "not overwritten");
        assert!(!backup.exists() && !with_suffix(&backup, ".tmp").exists(), "no database copy claimed");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_dir_all(&jbackup).unwrap();
        nothing_claimed("journal backup already there");
        // 3. the way is clear: both copies, from the same moment
        let db = open_at_start(&path, &plays).unwrap();
        assert_eq!(db.schema_version().unwrap(), 3);
        assert_eq!(mark_of(&backup), (APP_ID, 1));
        assert_eq!(files_of(&jbackup), journal_before);
        assert_eq!(crate::journal::Journal::new(&jbackup).all(), vec![entry]);
        assert!(!with_suffix(&backup, ".tmp").exists() && !with_suffix(&jbackup, ".tmp").exists());
    }

    /// 3c-M5: dropping cache entries by prefix takes exactly those, `%` and `_` in the prefix are plain text.
    #[test]
    fn cache_delete_prefix_takes_only_that_prefix() {
        let db = Db::open_in_memory().unwrap();
        for k in ["member_calendar:a:1", "member_calendar:b:2", "member_calendarX", "calendar", "a%b_c:1", "aXbYc:1"] {
            db.cache_put(k, "v").unwrap();
        }
        assert_eq!(db.cache_delete_prefix("member_calendar:").unwrap(), 2);
        assert_eq!(db.cache_delete_prefix("a%b_c:").unwrap(), 1);
        for (k, kept) in [("member_calendar:a:1", false), ("member_calendar:b:2", false), ("member_calendarX", true), ("calendar", true), ("a%b_c:1", false), ("aXbYc:1", true)] {
            assert_eq!(db.cache_get(k).unwrap().is_some(), kept, "{k}");
        }
    }
    // ------------------------------------------------------------ phase 3d part 1, D1: schema version 3 (spec §7.6, §10.3)

    /// The version-2 schema, frozen in the fixture (what the v2 release made).
    const SCHEMA_V2_FIXTURE: &str = include_str!("../tests/fixtures/schema-v2.sql");

    /// A version-2 database of this app as the owner has one: made from the
    /// frozen version-2 DDL, its mark, WAL mode, rows in several tables.
    fn version_2_database(path: &Path) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(SCHEMA_V2_FIXTURE).unwrap();
        c.pragma_update(None, "application_id", APP_ID).unwrap();
        c.pragma_update(None, "user_version", 2).unwrap();
        c.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        c.execute("INSERT INTO works(bgm_id, name, name_cn, air_date, platform, eps, image_url, shelf, added_at, updated_at, uid) VALUES (7, 'テスト', '測試', NULL, 'TV', 12, '', 'watching', 'n', 'n', 'bgm:7')", []).unwrap();
        c.execute("INSERT INTO works(bgm_id, name, added_at, updated_at, uid) VALUES (NULL, 'ローカル', 'n', 'n', 'local:00ff')", []).unwrap();
        c.execute("INSERT INTO settings(key, value) VALUES ('k', 'v')", []).unwrap();
        c.execute("INSERT INTO cache(key, value, fetched_at) VALUES ('c', 'x', 'n')", []).unwrap();
        c.execute("INSERT INTO watch_time(kind, work_uid, episode, started_at, ended_at, watched_sec) VALUES ('file', 'bgm:7', 3, 'a', 'b', 600.5)", []).unwrap();
        c.execute("INSERT INTO events(work_id, ep, event, at) VALUES (1, 3, 'watched', 'n')", []).unwrap();
    }

    /// Every row of every table (the theater tables left out), in order: what "unchanged" means.
    fn every_row(path: &Path) -> Vec<(String, Vec<Vec<rusqlite::types::Value>>)> {
        let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let names: Vec<String> = c
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'theater_%' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        names
            .into_iter()
            .map(|t| {
                let mut st = c.prepare(&format!("SELECT * FROM \"{t}\" ORDER BY rowid")).or_else(|_| c.prepare(&format!("SELECT * FROM \"{t}\""))).unwrap();
                let n = st.column_count();
                let rows = st.query_map([], |r| (0..n).map(|i| r.get::<_, rusqlite::types::Value>(i)).collect::<rusqlite::Result<Vec<_>>>()).unwrap().map(|r| r.unwrap()).collect();
                (t, rows)
            })
            .collect()
    }

    fn schema_at(path: &Path) -> Vec<(String, String, String, Option<String>)> {
        schema_of(&Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()).unwrap()
    }

    fn has_table(path: &Path, t: &str) -> bool {
        let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", [t], |r| r.get::<_, i64>(0)).unwrap() == 1
    }

    /// D1 / §7.6: from version 1 the start goes 1 → 2 → 3 at once, each step
    /// with its own backup set. The 1 → 2 step writes 2, not 3 (review M6):
    /// the copy made before 2 → 3 is that intermediate database, version 2
    /// with `watch_time` and no theater table.
    #[test]
    fn d1_from_version_1_the_start_goes_to_3_and_the_middle_step_writes_2() {
        assert_eq!((V2, V3, SCHEMA_VERSION), (2, 3, 3));
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_1_database(&path);
        let db = open_at_start(&path, &plays).unwrap();
        assert_eq!(db.schema_version().unwrap(), 3);
        for t in THEATER_TABLES {
            assert!(tables(&db).contains(&t.to_string()), "{t}");
        }
        drop(db);
        assert_eq!(file_kind(&path).unwrap(), FileKind::Ours);
        let (b1, b2) = (path.with_file_name(V1_BACKUP), path.with_file_name(V2_BACKUP));
        assert_eq!(mark_of(&b1), (APP_ID, 1));
        assert_eq!(mark_of(&b2), (APP_ID, 2), "the 1 → 2 step wrote 2");
        assert!(has_table(&b2, "watch_time") && !has_table(&b2, "theater_links"), "the intermediate is version 2's shape");
        assert!(v1_journal_backup(&plays).is_dir() && v2_journal_backup(&plays).is_dir(), "each step its own journal copy");
        assert_eq!(count(&b2, "works"), 1);
    }

    /// D1 / §7.6: the upgrade from 2 keeps every row of every table as it was,
    /// adds the three tables, and its backup set is the version-2 database
    /// (checked) with the journal folder; a second start does nothing more.
    #[test]
    fn d1_from_version_2_every_row_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_2_database(&path);
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(2));
        assert!(Db::open(&path).err().expect("not at start-up").to_string().contains("資料庫是第 2 版，還沒升到第 3 版"));
        let rows_before = every_row(&path);
        assert!(rows_before.iter().map(|(_, r)| r.len()).sum::<usize>() >= 6);
        let db = open_at_start(&path, &plays).unwrap();
        assert_eq!(db.schema_version().unwrap(), 3);
        assert_eq!(db.conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0)).unwrap(), "wal");
        drop(db);
        assert_eq!(every_row(&path), rows_before, "every table, every row, as it was");
        for t in THEATER_TABLES {
            assert!(has_table(&path, t), "{t}");
        }
        assert_eq!(schema_at(&path), v3_schema().unwrap(), "exactly version 3 as this app makes it");
        let backup = path.with_file_name(V2_BACKUP);
        assert_eq!(mark_of(&backup), (APP_ID, 2));
        assert_eq!(every_row(&backup), rows_before, "the copy is the version-2 database");
        assert!(!path.with_file_name(V1_BACKUP).exists(), "no 1 → 2 step for a version-2 database");
        let bytes = std::fs::read(&backup).unwrap();
        drop(open_at_start(&path, &plays).unwrap());
        assert_eq!(std::fs::read(&backup).unwrap(), bytes, "a second start copies nothing");
    }

    /// D1 / §7.6: no 2 → 3 without its backup set. The database copy cannot be
    /// made, the journal copy cannot be made, or either half is already
    /// there: the start stops, the database is byte for byte version 2,
    /// nothing of the set is claimed. With the way clear it upgrades.
    #[test]
    fn d1_no_2_to_3_without_both_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_2_database(&path);
        std::fs::create_dir_all(&plays).unwrap();
        std::fs::write(plays.join("t.json"), b"{\"token\":\"t\"}").unwrap();
        Connection::open(&path).unwrap().execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let before = std::fs::read(&path).unwrap();
        let (backup, jbackup) = (path.with_file_name(V2_BACKUP), v2_journal_backup(&plays));
        let as_it_was = |why: &str| {
            assert!(!backup.exists() && !with_suffix(&backup, ".tmp").exists(), "{why}: no database copy claimed");
            assert!(!with_suffix(&jbackup, ".tmp").exists(), "{why}: no temporary journal copy left");
            assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(2), "{why}: still version 2");
            assert_eq!(std::fs::read(&path).unwrap(), before, "{why}: byte for byte");
        };
        // the database copy cannot be written
        std::fs::create_dir_all(with_suffix(&backup, ".tmp")).unwrap();
        std::fs::write(with_suffix(&backup, ".tmp").join("keep"), b"x").unwrap();
        let e = open_at_start(&path, &plays).err().expect("stops");
        assert!(format!("{e:#}").contains(BACKUP_FAILED), "{e:#}");
        std::fs::remove_dir_all(with_suffix(&backup, ".tmp")).unwrap();
        assert!(!jbackup.exists());
        as_it_was("database copy impossible");
        // the journal copy cannot be made
        std::fs::write(with_suffix(&jbackup, ".tmp"), b"in the way").unwrap();
        let e = open_at_start(&path, &plays).err().expect("stops");
        assert!(format!("{e:#}").contains(BACKUP_FAILED) && format!("{e:#}").contains("複製播放紀錄"), "{e:#}");
        std::fs::remove_file(with_suffix(&jbackup, ".tmp")).unwrap();
        assert!(!jbackup.exists());
        as_it_was("journal copy impossible");
        // a copy already there (either half)
        std::fs::write(&backup, b"earlier").unwrap();
        let e = open_at_start(&path, &plays).err().expect("stops");
        assert!(format!("{e:#}").contains("備份檔已經存在"), "{e:#}");
        assert_eq!(std::fs::read(&backup).unwrap(), b"earlier", "not overwritten");
        std::fs::remove_file(&backup).unwrap();
        std::fs::create_dir_all(&jbackup).unwrap();
        let e = open_at_start(&path, &plays).err().expect("stops");
        assert!(format!("{e:#}").contains("播放紀錄的備份資料夾已經存在"), "{e:#}");
        std::fs::remove_dir_all(&jbackup).unwrap();
        as_it_was("a backup already there");
        // the way clear
        assert_eq!(open_at_start(&path, &plays).unwrap().schema_version().unwrap(), 3);
        assert_eq!(files_of(&jbackup), vec![("t.json".to_string(), b"{\"token\":\"t\"}".to_vec())]);
    }

    /// D1 / §10.3: a version-2 database with a play still in the journal is
    /// upgraded; the version-3 app records the play and empties the journal.
    /// Putting the backup set back gives the version-2 app its database and
    /// the play, still to record.
    #[test]
    fn d1_a_pending_journal_entry_survives_restoring_the_v2_set() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        let dir = tmp.path().join("lib");
        // version 1 with a play in the journal, made version 2 the way the
        // phase-3a start does it (its own step), the journal left as it was
        let entry = version_1_with_a_play_in_the_journal(&path, &plays, &dir);
        upgrade_step(&path, &STEPS[0], &plays).unwrap();
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(2));
        let journal_before = files_of(&plays);
        // the version-3 start, then the journal given to it
        let db = open_at_start(&path, &plays).unwrap();
        let journal = crate::journal::Journal::new(&plays);
        let recovered = crate::journal::recover(&db, &journal).unwrap();
        assert_eq!(recovered.len(), 1, "{recovered:?}");
        assert!(journal.all().is_empty());
        drop(db);
        // the set put back (database, its sidecars and the journal away; the copies in place)
        let (backup, jbackup) = (path.with_file_name(V2_BACKUP), v2_journal_backup(&plays));
        assert_eq!(files_of(&jbackup), journal_before);
        let aside = tmp.path().join("v3-aside");
        std::fs::create_dir_all(&aside).unwrap();
        std::fs::rename(&path, aside.join("db")).unwrap();
        for s in SIDECARS {
            let _ = std::fs::rename(with_suffix(&path, s), aside.join(format!("db{s}")));
        }
        std::fs::rename(&plays, aside.join("plays")).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        std::fs::rename(&jbackup, &plays).unwrap();
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(2), "a version-2 database again");
        assert_eq!(journal.all(), vec![entry], "the play is still to record");
        let c = Connection::open(&path).unwrap();
        let open: i64 = c.query_row("SELECT COUNT(*) FROM play_sessions WHERE token = 'tok1'", [], |r| r.get(0)).unwrap();
        assert_eq!(open, 1, "and its session row with it");
    }

    /// A version-3 database with theater rows and other rows, as the app leaves it.
    fn version_3_database(path: &Path, plays: &Path) {
        let db = open_at_start(path, plays).unwrap();
        db.conn.execute("INSERT INTO works(bgm_id, name, added_at, updated_at, uid) VALUES (7, 'テスト', 'n', 'n', 'bgm:7')", []).unwrap();
        db.set_setting("k", "v").unwrap();
        db.conn.execute("INSERT INTO theater_links VALUES ('0123456789abcdef', 1, 'aaaa', 'manual', 'n')", []).unwrap();
        db.conn.execute("INSERT INTO theater_episode_links VALUES ('0123456789abcdef', 1, 3, 'bbbb', 'n')", []).unwrap();
        db.conn.execute("INSERT INTO theater_episode_links VALUES ('0123456789abcdef', 1, 4, 'cccc', 'n')", []).unwrap();
        db.conn.execute("INSERT INTO theater_items VALUES ('0123456789abcdef', 'bbbb', 'ssss', 1, 3, 'E3', 120.0, 1400.0, 'job1', 'n')", []).unwrap();
    }

    /// D1 / §7.6: the downgrade. The schema afterwards is exactly the one the
    /// frozen version-2 DDL makes, version 2, this app's mark, the other rows
    /// as they were; the version-3 copy (database and journal) is there; what
    /// was lost is counted. In WAL mode, with rows only in the `-wal`.
    #[test]
    fn d1_downgrade_gives_exactly_version_2_and_keeps_a_v3_copy() {
        let tmp = tempfile::tempdir().unwrap();
        // made in one folder and copied while open, so rows are only in the -wal (as a crash left it)
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let from = src.join("anime-desktop.sqlite3");
        version_3_database(&from, &src.join("plays"));
        let held = Connection::open(&from).unwrap();
        held.execute_batch("PRAGMA wal_autocheckpoint = 0;").unwrap();
        held.execute("INSERT INTO settings(key, value) VALUES ('only-in-wal', 'yes')", []).unwrap();
        let dir = tmp.path().join("data");
        std::fs::create_dir_all(dir.join("plays")).unwrap();
        std::fs::write(dir.join("plays").join("t.json"), b"{}").unwrap();
        let path = dir.join("anime-desktop.sqlite3");
        for s in ["", "-wal", "-shm"] {
            std::fs::copy(with_suffix(&from, s), with_suffix(&path, s)).unwrap();
        }
        drop(held);
        assert!(std::fs::metadata(with_suffix(&path, "-wal")).unwrap().len() > 0, "rows in the -wal");
        let rows_before = every_row(&path);
        let plays = dir.join("plays");
        let d = downgrade_to_v2(&path, &plays).unwrap();
        assert_eq!((d.links, d.episode_links, d.items), (1, 2, 1));
        assert_eq!(d.backup, dir.join(V3_BACKUP));
        assert_eq!(d.journal_backup, dir.join("plays.v3-backup"));
        assert!(d.moved_v2_backup.is_none());
        let text = d.to_string();
        assert!(text.contains("作品對照 1 列、逐集指定 2 列、續看位置 1 列") && text.contains(&d.backup.display().to_string()), "{text}");
        // the header is the final state: version 2 in rollback-journal mode, nothing left in a -wal
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(2));
        assert!(!with_suffix(&path, "-wal").exists() || std::fs::metadata(with_suffix(&path, "-wal")).unwrap().len() == 0);
        assert_eq!(mark_of(&path), (APP_ID, 2));
        // exactly the version-2 DDL's schema
        let fixture = Connection::open_in_memory().unwrap();
        fixture.execute_batch(SCHEMA_V2_FIXTURE).unwrap();
        assert_eq!(schema_at(&path), schema_of(&fixture).unwrap(), "sqlite_master as the frozen version-2 DDL makes it");
        assert_eq!(every_row(&path), rows_before, "every other row kept, the -wal's included");
        assert!(every_row(&path).iter().any(|(t, r)| t == "settings" && r.len() == 2));
        // the version-3 copy: whole, version 3, with the theater rows; the journal copy byte for byte
        assert_eq!(mark_of(&d.backup), (APP_ID, 3));
        assert_eq!(count(&d.backup, "theater_episode_links"), 2);
        assert_eq!(files_of(&d.journal_backup), files_of(&plays));
        // a version-2 app opens it (its own check: the version-2 mark; stood in for by the header)
        assert_eq!(file_kind(&path).unwrap(), FileKind::Upgradable(V2));
    }

    /// Review 2 M⑥: version 3's entries in version 2's own tables — last
    /// positions waiting, `plans` operations (the round-1 key too), danmaku
    /// rows of 放映廳 plays and their sent marks — go in the downgrade's
    /// transaction, after the copy (which still has them) and counted; the
    /// rest of those tables stays.
    #[test]
    fn r2_m6_the_downgrade_clears_version_3s_entries_in_version_2s_tables() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        std::fs::create_dir_all(&dir).unwrap();
        let (path, plays) = (dir.join("anime-desktop.sqlite3"), dir.join("plays"));
        version_3_database(&path, &plays);
        {
            let db = Db::open(&path).unwrap();
            for k in ["theater-resume-pending:job1", "theater-resume-pending:job2", "danmaku-sent:theater-0123456789abcdef-bbbb:1400", "danmaku-sent:abcd:1400", "calendar"] {
                db.cache_put(k, "{}").unwrap();
            }
            for k in ["theater_pending_plan:0123456789abcdef|t|bbbb|ssss||", "theater_pending_plan", "member_admin_base_url"] {
                db.set_setting(k, "{}").unwrap();
            }
            for k in ["theater-0123456789abcdef-bbbb:1400", "abcd:1400"] {
                db.conn.execute("INSERT INTO danmaku(media_key, file_name, source, state, updated_at) VALUES (?1, 'f', 'dandanplay', 'none', 'n')", [k]).unwrap();
            }
        }
        let d = downgrade_to_v2(&path, &plays).unwrap();
        assert_eq!((d.pending_positions, d.pending_plans, d.theater_danmaku), (2, 2, 1));
        let text = d.to_string();
        assert!(text.contains("等著寫進去的續看位置 2 筆、未決的購買請求 2 筆、放映廳播放的彈幕 1 列"), "{text}");
        let keys = |p: &Path, sql: &str| -> Vec<String> {
            let c = Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let mut q = c.prepare(sql).unwrap();
            q.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(keys(&path, "SELECT key FROM cache ORDER BY key"), vec!["calendar", "danmaku-sent:abcd:1400"]);
        assert_eq!(keys(&path, "SELECT key FROM settings ORDER BY key"), vec!["k", "member_admin_base_url"]);
        assert_eq!(keys(&path, "SELECT media_key FROM danmaku"), vec!["abcd:1400"]);
        // the version-3 copy still has them: the way forward keeps them
        assert_eq!(keys(&d.backup, "SELECT key FROM cache WHERE key LIKE 'theater-resume-pending:%'").len(), 2);
        assert_eq!(keys(&d.backup, "SELECT key FROM settings WHERE key LIKE 'theater_pending_plan%'").len(), 2);
        assert_eq!(keys(&d.backup, "SELECT media_key FROM danmaku").len(), 2);
    }

    /// D1 / §7.6 step 2: the downgrade refuses, changing nothing, anything but
    /// this app's exact version 3: version 2, version 4, another mark, a
    /// missing theater table, another table's shape. No copy is made.
    #[test]
    fn d1_downgrade_refuses_anything_but_this_apps_version_3() {
        let tmp = tempfile::tempdir().unwrap();
        let case = |name: &str| -> (PathBuf, PathBuf) {
            let d = tmp.path().join(name);
            std::fs::create_dir_all(&d).unwrap();
            (d.join("anime-desktop.sqlite3"), d.join("plays"))
        };
        let (v2, v2p) = case("v2");
        version_2_database(&v2);
        let (v4, v4p) = case("v4");
        Connection::open(&v4).unwrap().execute_batch(&format!("CREATE TABLE x(a); PRAGMA application_id = {APP_ID}; PRAGMA user_version = 4;")).unwrap();
        let (other, otherp) = case("other");
        version_3_database(&other, &otherp);
        Connection::open(&other).unwrap().execute_batch("PRAGMA application_id = 7;").unwrap();
        let (missing, missingp) = case("missing");
        version_3_database(&missing, &missingp);
        Connection::open(&missing).unwrap().execute_batch("DROP TABLE theater_items;").unwrap();
        let (shape, shapep) = case("shape");
        version_3_database(&shape, &shapep);
        Connection::open(&shape).unwrap().execute_batch("CREATE TABLE extra(a);").unwrap();
        let (altered, alteredp) = case("altered");
        version_3_database(&altered, &alteredp);
        Connection::open(&altered).unwrap().execute_batch("CREATE INDEX settings_v ON settings(value);").unwrap();
        let (none, nonep) = case("none");
        for (path, plays, says) in [
            (&v2, &v2p, "第 2 版，不是第 3 版"),
            (&v4, &v4p, "第 4 版，不是第 3 版"),
            (&other, &otherp, "不是這個 app 的資料庫"),
            (&missing, &missingp, "沒有 theater_items"),
            (&shape, &shapep, "結構和第 3 版的定義不同"),
            (&altered, &alteredp, "結構和第 3 版的定義不同"),
            (&none, &nonep, "找不到資料庫"),
        ] {
            if path.exists() {
                Connection::open(path).unwrap().execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
            }
            let before = std::fs::read(path).ok();
            let mark = before.as_ref().map(|_| mark_of(path));
            let e = downgrade_to_v2(path, plays).err().unwrap_or_else(|| panic!("{} was downgraded", path.display()));
            assert!(format!("{e:#}").contains(says), "{}: {e:#}", path.display());
            assert_eq!(std::fs::read(path).ok(), before, "{}: byte for byte", path.display());
            if let Some(m) = mark {
                assert_eq!(mark_of(path), m);
            }
            assert!(!path.with_file_name(V3_BACKUP).exists() && !v3_journal_backup(plays).exists(), "{}: no copy", path.display());
        }
        assert!(!tmp.path().join("none").join("anime-desktop.sqlite3").exists(), "nothing made where there was nothing");
    }

    /// Review M7: the older v2 set cannot be moved whole (its journal half
    /// is held open by another program): the half that was moved comes
    /// back, nothing is downgraded, the error says where both halves are,
    /// this run's v3 copy is gone — and once the folder is free the
    /// downgrade simply runs again.
    #[cfg(windows)]
    #[test]
    fn m7_a_v2_set_that_cannot_move_whole_stays_together() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_2_database(&path);
        drop(open_at_start(&path, &plays).unwrap());
        let (v2, jv2) = (path.with_file_name(V2_BACKUP), v2_journal_backup(&plays));
        let first_v2 = std::fs::read(&v2).unwrap();
        // another program holds a file of the journal half open (no sharing)
        let held = jv2.join("held-open");
        std::fs::write(&held, b"x").unwrap();
        let h = std::fs::OpenOptions::new().read(true).share_mode(0).open(&held).unwrap();
        let e = format!("{:#}", downgrade_to_v2(&path, &plays).err().expect("stops"));
        assert!(e.contains("沒有降版") && e.contains(&v2.display().to_string()) && e.contains(&jv2.display().to_string()), "{e}");
        assert_eq!(std::fs::read(&v2).unwrap(), first_v2, "the moved half came back");
        assert!(jv2.is_dir());
        assert_eq!(mark_of(&path), (APP_ID, 3), "still version 3");
        assert!(!path.with_file_name(V3_BACKUP).exists() && !v3_journal_backup(&plays).exists(), "this run's v3 copy is gone");
        let backups = tmp.path().join(DB_BACKUPS_DIR);
        assert!(std::fs::read_dir(&backups).map(|d| d.count()).unwrap_or(0) == 0, "no half left in db-backups");
        // free again: it runs
        drop(h);
        let d = downgrade_to_v2(&path, &plays).unwrap();
        let moved = d.moved_v2_backup.clone().unwrap();
        assert_eq!(std::fs::read(moved.join(V2_BACKUP)).unwrap(), first_v2);
        assert!(moved.join("plays.v2-backup").join("held-open").exists());
        assert_eq!(mark_of(&path), (APP_ID, 2));
    }

    /// Review 2 M④: a downgrade cut off between the two moves of step 5
    /// (power loss): its plan is there, the database half moved, the journal
    /// half not, its v3 copy made. The next run puts the half back, drops
    /// the plan and the empty folder, keeps that run's copy and stops naming
    /// it and both halves; once the copy is moved away the downgrade runs and
    /// moves the pair whole.
    #[test]
    fn r2_m4_a_downgrade_cut_off_between_the_moves_is_put_right_by_the_next_run() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_2_database(&path);
        drop(open_at_start(&path, &plays).unwrap());
        let (v2, jv2) = (path.with_file_name(V2_BACKUP), v2_journal_backup(&plays));
        let first_v2 = std::fs::read(&v2).unwrap();
        // the run cut off: its v3 copy, its plan, one half moved
        let (backup, jbackup) = (path.with_file_name(V3_BACKUP), v3_journal_backup(&plays));
        std::fs::copy(&path, &backup).unwrap();
        std::fs::create_dir_all(&jbackup).unwrap();
        let root = tmp.path().join(DB_BACKUPS_DIR);
        let dir = root.join("20261212T000000Z");
        std::fs::create_dir_all(&dir).unwrap();
        let plan = root.join(MOVE_PLAN);
        let moves = vec![(v2.clone(), dir.join(V2_BACKUP)), (jv2.clone(), dir.join(jv2.file_name().unwrap()))];
        write_move_plan(&plan, &moves).unwrap();
        std::fs::rename(&v2, &moves[0].1).unwrap();
        let e = format!("{:#}", downgrade_to_v2(&path, &plays).err().expect("stops"));
        assert!(e.contains("中斷") && e.contains(&backup.display().to_string()) && e.contains(&v2.display().to_string()) && e.contains(&jv2.display().to_string()), "{e}");
        assert_eq!(std::fs::read(&v2).unwrap(), first_v2, "the half is back");
        assert!(jv2.is_dir());
        assert!(!plan.exists() && !dir.exists(), "the plan and the empty folder are gone");
        assert!(backup.exists() && jbackup.exists(), "that run's copy is kept");
        assert_eq!(mark_of(&path), (APP_ID, 3), "still version 3");
        // the copy moved away: it runs, the pair moved whole
        std::fs::remove_file(&backup).unwrap();
        std::fs::remove_dir_all(&jbackup).unwrap();
        let d = downgrade_to_v2(&path, &plays).unwrap();
        let moved = d.moved_v2_backup.clone().unwrap();
        assert_eq!(std::fs::read(moved.join(V2_BACKUP)).unwrap(), first_v2);
        assert!(moved.join(jv2.file_name().unwrap()).is_dir());
        assert!(!plan.exists(), "no plan left after a whole move");
        assert_eq!(mark_of(&path), (APP_ID, 2));
    }

    /// D1 / §7.6 step 5 and §10.3: upgrade, downgrade, upgrade again. The
    /// downgrade moves the older `*.v2-backup` set (both halves, kept) into
    /// `db-backups/<UTC time>/`, so the second upgrade makes its own set and
    /// succeeds; the version-3 copy stays. A v3 copy already there stops the
    /// downgrade before anything changes.
    #[test]
    fn d1_downgrade_then_upgrade_again() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        let plays = tmp.path().join("plays");
        version_2_database(&path);
        let rows = every_row(&path);
        drop(open_at_start(&path, &plays).unwrap());
        let first_v2 = std::fs::read(path.with_file_name(V2_BACKUP)).unwrap();
        let d = downgrade_to_v2(&path, &plays).unwrap();
        let moved = d.moved_v2_backup.clone().expect("the older v2 set was moved");
        assert_eq!(moved.parent().unwrap(), tmp.path().join(DB_BACKUPS_DIR));
        assert_eq!(std::fs::read(moved.join(V2_BACKUP)).unwrap(), first_v2, "kept, not removed");
        assert!(moved.join("plays.v2-backup").is_dir());
        assert!(!path.with_file_name(V2_BACKUP).exists() && !v2_journal_backup(&plays).exists());
        assert!(d.to_string().contains(&moved.display().to_string()));
        assert_eq!(every_row(&path), rows);
        // upgraded again: a new v2 set, version 3, rows kept
        let db = open_at_start(&path, &plays).unwrap();
        assert_eq!(db.schema_version().unwrap(), 3);
        drop(db);
        assert_eq!(mark_of(&path.with_file_name(V2_BACKUP)), (APP_ID, 2));
        assert_eq!(every_row(&path), rows);
        assert!(d.backup.exists(), "the v3 copy stays");
        // a second downgrade finds the v3 copy there: stops, nothing changed
        Connection::open(&path).unwrap().execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let before = std::fs::read(&path).unwrap();
        let e = downgrade_to_v2(&path, &plays).err().expect("stops");
        assert!(format!("{e:#}").contains(DOWNGRADE_BACKUP_FAILED) && format!("{e:#}").contains("備份檔已經存在"), "{e:#}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(mark_of(&path), (APP_ID, 3));
        assert!(path.with_file_name(V2_BACKUP).exists(), "the new v2 set not moved either");
    }

    /// D1: version 4 is refused at the start and by `Db::open`, never upgraded or downgraded.
    #[test]
    fn d1_version_4_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("anime-desktop.sqlite3");
        Connection::open(&path).unwrap().execute_batch(&format!("CREATE TABLE x(a); PRAGMA application_id = {APP_ID}; PRAGMA user_version = 4;")).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(file_kind(&path).unwrap(), FileKind::Newer(4));
        let e = open_at_start(&path, &tmp.path().join("plays")).err().expect("refused");
        assert_eq!(e.downcast_ref::<NotThisVersion>().map(|n| n.newer), Some(Some(4)));
        assert!(e.to_string().contains("這一版（第 3 版）不能開它"), "{e}");
        assert!(Db::open(&path).is_err());
        assert!(upgrade_at_start(&path, 4, &tmp.path().join("plays")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// D1: the theater tables are guarded like every table a command may
    /// change; their keys and checks hold; removing a work removes its links
    /// and leaves its resume points without a work.
    #[test]
    fn d1_theater_tables_are_guarded_and_keyed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sqlite3");
        let session = Db::open(&path).unwrap();
        let other = Db::open(&path).unwrap();
        other.conn.execute("INSERT INTO works(name, added_at, updated_at, uid) VALUES ('x', 'n', 'n', 'local:1')", []).unwrap();
        session.set_session_guard(false).unwrap();
        session.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, 1, 'a', 'n')", []).unwrap();
        for sql in [
            "INSERT INTO theater_links VALUES ('m', 1, 'i', 'manual', 'n')",
            "INSERT INTO theater_episode_links VALUES ('m', 1, 1, 'i', 'n')",
            "INSERT INTO theater_items VALUES ('m', 'i', 's', 1, 1, 't', 1.0, 2.0, 'j', 'n')",
        ] {
            let e = other.conn.execute(sql, []).map_err(anyhow::Error::from).unwrap_err();
            assert!(is_busy(&e), "{sql}");
        }
        session.conn.execute("DELETE FROM write_session", []).unwrap();
        let c = &other.conn;
        c.execute("INSERT INTO theater_links VALUES ('m', 1, 'i', 'manual', 'n')", []).unwrap();
        assert!(c.execute("INSERT INTO theater_links VALUES ('m2', 1, 'i', 'guess', 'n')", []).is_err(), "how is tmdb or manual");
        assert!(c.execute("INSERT INTO theater_links VALUES ('m', 1, 'j', 'tmdb', 'n')", []).is_err(), "one link per member and work");
        c.execute("INSERT INTO theater_links VALUES ('m2', 1, 'j', 'tmdb', 'n')", []).unwrap();
        c.execute("INSERT INTO theater_episode_links VALUES ('m', 1, 1, 'i', 'n')", []).unwrap();
        c.execute("INSERT INTO theater_items VALUES ('m', 'i', 's', 1, 1, 't', 1.0, 2.0, 'j', 'n')", []).unwrap();
        assert!(c.execute("INSERT INTO theater_items(member_key, item_id, source_id, title, updated_at) VALUES ('m', 'i2', 's', 't', 'n')", []).is_err(), "job_uid is required");
        c.execute("DELETE FROM works WHERE id = 1", []).unwrap();
        let n = |t: &str| -> i64 { c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap() };
        assert_eq!((n("theater_links"), n("theater_episode_links"), n("theater_items")), (0, 0, 1));
        let w: Option<i64> = c.query_row("SELECT work_id FROM theater_items", [], |r| r.get(0)).unwrap();
        assert_eq!(w, None, "the resume point stays, without its work");
    }
}
