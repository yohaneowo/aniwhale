-- The version-2 schema of anime-desktop's database, frozen (phase 3d part 1, spec 7.6 / 10.3):
-- SCHEMA_V1 followed by UPGRADE_1_TO_2 as they stood at the v2 release (5ea4692).
-- A database downgraded from version 3 must have exactly this sqlite_master. Do not edit.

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
