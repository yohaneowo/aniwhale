//! Phase 2A bookkeeping: BT cache items, danmaku matches, file hashes and
//! the switches that control them. Nothing here is read by the Trakt planner;
//! a BT episode reaches Trakt only through the same episode event as a local
//! file ([`bt_end_play`] mirrors [`crate::store::end_play`]).

use crate::db::{now, Db};
use crate::fs_safe;
use crate::store::{fingerprint, metadata_fingerprint, PlayEnd};
use anyhow::{bail, Context, Result};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------ switches

/// BT on/off. Off unless the owner turned it on (owner 2026-11-27).
pub const S_BT_ENABLED: &str = "bt_enabled";
/// Automatic source choice. Off until the owner has filled the blind-choice form.
pub const S_AUTO_SOURCE: &str = "auto_source";
/// Danmaku shown (when a source is configured). On by default; per video it
/// can be switched off too.
pub const S_DANMAKU_ENABLED: &str = "danmaku_enabled";
/// The editable scoring table (JSON, see [`crate::sources::score`]).
pub const S_SOURCE_SCORING: &str = "source_scoring";
/// Danmaku look (JSON, see [`crate::danmaku::ass::Style`]).
pub const S_DANMAKU_STYLE: &str = "danmaku_style";

pub fn bt_enabled(db: &Db) -> Result<bool> {
    Ok(db.setting(S_BT_ENABLED)?.as_deref() == Some("true"))
}

pub fn auto_source(db: &Db) -> Result<bool> {
    Ok(db.setting(S_AUTO_SOURCE)?.as_deref() == Some("true"))
}

pub fn danmaku_enabled(db: &Db) -> Result<bool> {
    Ok(db.setting(S_DANMAKU_ENABLED)?.as_deref() != Some("false"))
}

pub fn set_flag(db: &Db, key: &str, on: bool) -> Result<()> {
    if ![S_BT_ENABLED, S_AUTO_SOURCE, S_DANMAKU_ENABLED].contains(&key) {
        bail!("不是開關：{key}");
    }
    db.set_setting(key, if on { "true" } else { "false" })
}

// ------------------------------------------------------------ BT items

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtState {
    /// picked, never started
    New,
    /// in the engine right now (downloading, or still connected while playing)
    Running,
    /// taken out of the engine (playback ended, app closed, BT switched off)
    Stopped,
    /// the whole file is on disk and checked
    Complete,
    Error,
}

impl BtState {
    pub fn as_str(self) -> &'static str {
        match self {
            BtState::New => "new",
            BtState::Running => "running",
            BtState::Stopped => "stopped",
            BtState::Complete => "complete",
            BtState::Error => "error",
        }
    }
    pub fn parse(s: &str) -> Option<BtState> {
        Some(match s {
            "new" => BtState::New,
            "running" => BtState::Running,
            "stopped" => BtState::Stopped,
            "complete" => BtState::Complete,
            "error" => BtState::Error,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BtItem {
    pub id: i64,
    pub work_id: Option<i64>,
    pub episode: Option<u32>,
    pub site: String,
    pub title: String,
    pub parsed: serde_json::Value,
    pub source_url: String,
    pub info_hash: Option<String>,
    pub file_index: Option<usize>,
    pub file_name: Option<String>,
    pub file_len: Option<u64>,
    /// the torrent's folder (inside the cache root)
    pub dir: String,
    pub state: BtState,
    pub have_bytes: u64,
    pub uploaded_bytes: u64,
    pub error: Option<String>,
    pub media_key: Option<String>,
    pub position_sec: Option<f64>,
    pub duration_sec: Option<f64>,
    pub percent: Option<f64>,
    pub added_at: String,
    pub updated_at: String,
}

impl BtItem {
    /// Where the chosen file lands on disk (once known).
    pub fn file_path(&self) -> Option<PathBuf> {
        self.file_name.as_ref().map(|n| Path::new(&self.dir).join(n))
    }
    /// The whole file is there and the engine said so.
    pub fn complete(&self) -> bool {
        self.state == BtState::Complete && self.file_len.is_some_and(|l| l > 0 && self.have_bytes >= l)
    }
}

fn bt_row(r: &Row) -> rusqlite::Result<BtItem> {
    let state: String = r.get("state")?;
    let parsed: String = r.get("parsed_json")?;
    Ok(BtItem {
        id: r.get("id")?,
        work_id: r.get("work_id")?,
        episode: r.get::<_, Option<i64>>("episode")?.map(|e| e as u32),
        site: r.get("site")?,
        title: r.get("title")?,
        parsed: serde_json::from_str(&parsed).unwrap_or(serde_json::Value::Null),
        source_url: r.get("source_url")?,
        info_hash: r.get("info_hash")?,
        file_index: r.get::<_, Option<i64>>("file_index")?.map(|i| i as usize),
        file_name: r.get("file_name")?,
        file_len: r.get::<_, Option<i64>>("file_len")?.map(|l| l as u64),
        dir: r.get("dir")?,
        state: BtState::parse(&state).unwrap_or(BtState::Error),
        have_bytes: r.get::<_, i64>("have_bytes")? as u64,
        uploaded_bytes: r.get::<_, i64>("uploaded_bytes")? as u64,
        error: r.get("error")?,
        media_key: r.get("media_key")?,
        position_sec: r.get("position_sec")?,
        duration_sec: r.get("duration_sec")?,
        percent: r.get("percent")?,
        added_at: r.get("added_at")?,
        updated_at: r.get("updated_at")?,
    })
}

/// What the owner picked: one release for one episode of one work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewBtItem {
    pub work_id: Option<i64>,
    pub episode: Option<u32>,
    pub site: String,
    pub title: String,
    pub parsed: serde_json::Value,
    pub source_url: String,
    pub info_hash: Option<String>,
}

/// The folder of a release inside the cache root: by info hash when known
/// (the same release is one folder whoever picked it), else a fresh name.
pub fn item_dir(cache_root: &Path, info_hash: Option<&str>) -> PathBuf {
    match info_hash.filter(|h| is_info_hash(h)) {
        Some(h) => cache_root.join(h.to_ascii_lowercase()),
        None => cache_root.join(format!("pending-{}", crate::trakt::auth::random_token(6).replace(['-', '_'], "x"))),
    }
}

pub fn is_info_hash(h: &str) -> bool {
    h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit())
}

/// Find the row that [`upsert_bt_item`] would reuse, even when work or episode is NULL.
pub fn bt_item_id_for_release(db: &Db, source_url: &str, work_id: Option<i64>, episode: Option<u32>) -> Result<Option<i64>> {
    let sql = "SELECT id FROM bt_items WHERE source_url = ?1 AND work_id IS ?2 AND episode IS ?3";
    Ok(db.conn.query_row(sql, params![source_url, work_id, episode], |r| r.get(0)).optional()?)
}

/// Insert (or find) the item for a release picked for one episode of one
/// work. An item is never rebound to another episode or work (review H11,
/// migration 9): the same link picked for another episode (a batch) is
/// another item, with its own file and progress. The app calls this only
/// once the release, its torrent and the file for the episode were checked.
pub fn upsert_bt_item(db: &Db, cache_root: &Path, n: &NewBtItem) -> Result<BtItem> {
    let dir = item_dir(cache_root, n.info_hash.as_deref());
    let t = now();
    db.immediate(|| {
        let id = match bt_item_id_for_release(db, &n.source_url, n.work_id, n.episode)? {
            Some(id) => {
                db.conn.execute("UPDATE bt_items SET title = ?2, parsed_json = ?3, updated_at = ?4 WHERE id = ?1", params![id, n.title, n.parsed.to_string(), t])?;
                id
            }
            None => {
                db.conn.execute(
                    "INSERT INTO bt_items(work_id, episode, site, title, parsed_json, source_url, info_hash, dir, state, added_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'new', ?9, ?9)",
                    params![
                        n.work_id,
                        n.episode,
                        n.site,
                        n.title,
                        n.parsed.to_string(),
                        n.source_url,
                        n.info_hash.as_ref().map(|h| h.to_ascii_lowercase()),
                        dir.to_string_lossy(),
                        t
                    ],
                )?;
                db.conn.last_insert_rowid()
            }
        };
        bt_item(db, id)
    })
}

pub fn bt_item(db: &Db, id: i64) -> Result<BtItem> {
    db.conn.query_row("SELECT * FROM bt_items WHERE id = ?1", [id], bt_row).with_context(|| format!("快取項目 {id} 不存在"))
}

pub fn bt_items(db: &Db) -> Result<Vec<BtItem>> {
    let mut st = db.conn.prepare("SELECT * FROM bt_items ORDER BY updated_at DESC, id DESC")?;
    let rows = st.query_map([], bt_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub struct ShelfBtItems {
    /// Still require the full cache check in [`bt_display`].
    pub complete: Vec<BtItem>,
    /// (work, episode, matched danmaku) for each other release.
    pub incomplete: Vec<(i64, u32, bool)>,
}

pub fn shelf_bt_items(db: &Db) -> Result<ShelfBtItems> {
    // A download finishing between the two reads must not disappear from the shelf.
    let tx = db.conn.is_autocommit().then(|| db.conn.unchecked_transaction()).transpose()?;
    let complete = db.conn.prepare("SELECT * FROM bt_items WHERE state = 'complete'")?.query_map([], bt_row)?.collect::<rusqlite::Result<_>>()?;
    let mut incomplete = Vec::new();
    {
        // Unfinished releases can only match by their own key. Keep the BT
        // column names distinct so danmaku_row validates the entire match.
        let mut st = db.conn.prepare(
            "SELECT b.work_id, b.episode, b.media_key AS item_key, d.*
             FROM bt_items b LEFT JOIN danmaku d ON d.media_key = b.media_key AND d.state = 'matched'
             WHERE b.state <> 'complete'",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let work: Option<i64> = r.get(0)?;
            let episode: Option<i64> = r.get(1)?;
            let key: Option<String> = r.get(2)?;
            if let (Some(w), Some(ep)) = (work, episode) {
                incomplete.push((w, ep as u32, key.is_some() && danmaku_row(r).is_ok()));
            }
        }
    }
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(ShelfBtItems { complete, incomplete })
}

pub fn bt_items_of_work(db: &Db, work_id: i64) -> Result<Vec<BtItem>> {
    let mut st = db.conn.prepare("SELECT * FROM bt_items WHERE work_id = ?1 ORDER BY episode, id")?;
    let rows = st.query_map([work_id], bt_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn bt_items_for_episode(db: &Db, work_id: i64, episode: u32) -> Result<Vec<BtItem>> {
    let mut st = db.conn.prepare("SELECT * FROM bt_items WHERE work_id = ?1 AND episode = ?2 ORDER BY id")?;
    let rows = st.query_map(params![work_id, episode], bt_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The engine resolved the torrent and the file to play. Another file than
/// the one stored (not expected for one link and episode, but checked): its
/// download and resume point start over.
pub fn set_bt_file(db: &Db, id: i64, info_hash: &str, dir: &Path, file_index: usize, file_name: &str, file_len: u64) -> Result<()> {
    let same = "(file_index IS ?4 AND file_name IS ?5 AND info_hash IS ?2)";
    db.conn.execute(
        &format!(
            "UPDATE bt_items SET
               have_bytes = CASE WHEN {same} THEN have_bytes ELSE 0 END,
               state = CASE WHEN {same} THEN state ELSE 'new' END,
               position_sec = CASE WHEN {same} THEN position_sec END,
               duration_sec = CASE WHEN {same} THEN duration_sec END,
               percent = CASE WHEN {same} THEN percent END,
               media_key = CASE WHEN {same} THEN media_key END,
               info_hash = ?2, dir = ?3, file_index = ?4, file_name = ?5, file_len = ?6, updated_at = ?7
             WHERE id = ?1"
        ),
        params![id, info_hash.to_ascii_lowercase(), dir.to_string_lossy(), file_index as i64, file_name, file_len as i64, now()],
    )?;
    Ok(())
}

/// Where a torrent's own file is kept: next to its folder, never inside it
/// (a torrent can name any file in its folder, not this one; review H04).
pub fn saved_torrent_path(cache_root: &Path, info_hash: &str) -> Option<PathBuf> {
    is_info_hash(info_hash).then(|| cache_root.join(format!("{}.torrent", info_hash.to_ascii_lowercase())))
}

/// Keep a torrent's file for later plays (no network needed then): only
/// while the cache and the way to it hold no link (R3-04), written under a
/// fresh name (that must not exist) and renamed to a name nothing has yet;
/// one that is already there is kept.
pub fn save_torrent(cache_root: &Path, info_hash: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let to = saved_torrent_path(cache_root, info_hash).context("不是 info hash")?;
    fs_safe::check_tree(cache_root)?;
    fs_safe::make_dirs(cache_root)?;
    if std::fs::symlink_metadata(&to).is_ok() {
        return Ok(());
    }
    let tmp = cache_root.join(format!("{}.torrent.tmp-{}", info_hash.to_ascii_lowercase(), crate::trakt::auth::random_token(6).replace(['-', '_'], "x")));
    let written = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| f.write_all(bytes)).and_then(|_| std::fs::rename(&tmp, &to));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(written?)
}

pub fn set_bt_state(db: &Db, id: i64, state: BtState, error: Option<&str>) -> Result<()> {
    db.conn.execute("UPDATE bt_items SET state = ?2, error = ?3, updated_at = ?4 WHERE id = ?1", params![id, state.as_str(), error, now()])?;
    Ok(())
}

/// Download progress from the engine (best effort; skipped while sending).
pub fn set_bt_progress(db: &Db, id: i64, have: u64, uploaded: u64) -> Result<()> {
    db.conn.execute("UPDATE bt_items SET have_bytes = ?2, uploaded_bytes = MAX(uploaded_bytes, ?3) WHERE id = ?1", params![id, have as i64, uploaded as i64])?;
    Ok(())
}

/// A delayed poll may arrive after the journal has finalized the download,
/// or even after another play has acquired the same item.
pub fn set_play_progress(db: &Db, token: &str, have: u64, uploaded: u64) -> Result<()> {
    db.conn.execute(
        "UPDATE bt_items SET have_bytes = ?2, uploaded_bytes = MAX(uploaded_bytes, ?3)
         WHERE id = (SELECT item_id FROM bt_plays WHERE token = ?1) AND state = 'running'",
        params![token, have as i64, uploaded as i64],
    )?;
    Ok(())
}

pub fn set_bt_media_key(db: &Db, id: i64, key: &str) -> Result<()> {
    db.conn.execute("UPDATE bt_items SET media_key = ?2 WHERE id = ?1", params![id, key])?;
    Ok(())
}

/// Items left `running` by the last run: nothing runs at start-up (one app
/// at a time, phase 2A fix 2).
pub fn bt_recover(db: &Db) -> Result<usize> {
    Ok(db.conn.execute("UPDATE bt_items SET state = 'stopped' WHERE state = 'running'", [])?)
}

/// A folder of the cache as stored: strictly inside the root.
fn cache_dir(cache_root: &Path, dir: &Path) -> Result<()> {
    fs_safe::inside(cache_root, dir).with_context(|| format!("{} 不在快取資料夾裡", dir.display()))?;
    if dir == cache_root {
        bail!("不是一個種子的資料夾：{}", dir.display());
    }
    Ok(())
}

/// Delete a cache folder (and its saved torrent next to it), only if it is
/// inside the cache root and the cache holds no link (H04).
pub fn remove_cache_dir(cache_root: &Path, dir: &Path) -> Result<()> {
    cache_dir(cache_root, dir)?;
    fs_safe::check_tree(cache_root)?;
    if let Some(t) = dir.file_name().and_then(|n| saved_torrent_path(cache_root, &n.to_string_lossy())) {
        removal_result(&t, std::fs::remove_file(&t))?;
    }
    removal_result(dir, std::fs::remove_dir_all(dir))
}

fn removal_result(path: &Path, result: std::io::Result<()>) -> Result<()> {
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result.with_context(|| format!("刪不掉 {}", path.display())),
    }
}

/// Delete one file of a cache folder (`rel` as stored, checked).
pub fn remove_cache_file(cache_root: &Path, dir: &Path, rel: &str) -> Result<()> {
    cache_dir(cache_root, dir)?;
    let p = fs_safe::join_checked(dir, rel)?;
    fs_safe::check_tree(cache_root)?;
    match std::fs::symlink_metadata(&p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(m) if !m.is_file() => bail!("{} 不是檔案，不刪", p.display()),
        Ok(_) => removal_result(&p, std::fs::remove_file(&p)),
    }
}

/// The finished file of an item, checked: its name is a plain relative
/// path, its folder is inside the cache root, and the cache holds no link
/// at any level (H04).
pub fn cached_file(cache_root: &Path, item: &BtItem) -> Result<PathBuf> {
    let p = cache_file_path(cache_root, item)?;
    fs_safe::check_tree(cache_root)?;
    Ok(p)
}

fn cache_file_path(cache_root: &Path, item: &BtItem) -> Result<PathBuf> {
    let name = item.file_name.as_deref().context("這一集還沒有檔案")?;
    let dir = Path::new(&item.dir);
    cache_dir(cache_root, dir)?;
    fs_safe::join_checked(dir, name)
}

/// A single display request's observations. Never authorizes opening a file.
pub struct BtDisplay {
    pub item: BtItem,
    file: Option<(PathBuf, Metadata)>,
}

impl BtDisplay {
    pub fn finished(&self) -> bool {
        self.file.is_some()
    }

    /// Older plays only wrote media_keys. Look up the exact stored path and
    /// fingerprint without touching the file again after the tree check.
    pub fn media_key(&self, db: &Db) -> Result<Option<String>> {
        if let Some(key) = &self.item.media_key {
            return Ok(Some(key.clone()));
        }
        let Some((path, md)) = &self.file else { return Ok(None) };
        key_for_metadata(db, &path.to_string_lossy(), md)
    }
}

fn display_path(root: &Path, item: &BtItem) -> Option<PathBuf> {
    if !item.complete() {
        return None;
    }
    let path = cache_file_path(root, item).ok()?;
    // Reject Windows aliases such as trailing dots in a stored folder too.
    for part in Path::new(&item.dir).strip_prefix(root).ok()?.iter() {
        fs_safe::check_component(part.to_str()?).ok()?;
    }
    Some(path)
}

/// Collect only requested regular files, but validate every entry (H04).
fn display_files<'a>(root: &Path, paths: impl Iterator<Item = &'a PathBuf>) -> HashMap<PathBuf, Metadata> {
    let mut wanted: HashMap<_, _> = paths.map(|p| (p.clone(), None)).collect();
    if wanted.is_empty() {
        return HashMap::new();
    }
    #[cfg(windows)]
    let folded = |p: &Path| PathBuf::from(p.to_string_lossy().to_uppercase());
    #[cfg(windows)]
    let mut possible: HashMap<_, _> = wanted.keys().map(|p| (folded(p), false)).collect();
    let checked = fs_safe::check_tree_files(root, |p, md| {
        if let Some(slot) = wanted.get_mut(p) {
            *slot = Some(md);
        }
        #[cfg(windows)]
        if let Some(seen) = possible.get_mut(&folded(p)) {
            *seen = true;
        }
    });
    if checked.is_err() {
        return HashMap::new();
    }
    // A case variant can refer to a different file on a case-sensitive
    // volume. Only the original spelling with a fresh full check may count.
    #[cfg(windows)]
    for (path, md) in &mut wanted {
        if md.is_none() && possible[&folded(path)] {
            if fs_safe::check_tree(root).is_err() {
                return HashMap::new();
            }
            *md = std::fs::symlink_metadata(path).ok().filter(Metadata::is_file);
        }
    }
    wanted.into_iter().filter_map(|(path, md)| Some((path, md?))).collect()
}

pub fn bt_display(root: &Path, items: impl IntoIterator<Item = BtItem>) -> impl Iterator<Item = BtDisplay> {
    let rows: Vec<_> = items.into_iter().map(|item| (display_path(root, &item), item)).collect();
    let files = display_files(root, rows.iter().filter_map(|(path, _)| path.as_ref()));
    rows.into_iter().map(move |(path, item)| {
        let file = path.and_then(|p| {
            let md = files.get(&p)?;
            (Some(md.len()) == item.file_len).then(|| (p, md.clone()))
        });
        BtDisplay { item, file }
    })
}

// ------------------------------------------------------------ deleting from the cache (H07, H08)

/// What a delete did.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CacheDeletion {
    /// files or folders removed from disk now
    pub removed: usize,
    /// the files stay: another item (the same torrent from another link, or
    /// another episode of it) still uses them
    pub shared: bool,
    /// removals that failed and will be tried again
    pub pending: usize,
}

/// Something plays (or downloads) from this folder now: a live play session
/// of any item in it.
fn leased(db: &Db, dir: &str) -> Result<bool> {
    Ok(db.conn.query_row("SELECT 1 FROM bt_plays p JOIN bt_items i ON i.id = p.item_id WHERE i.dir = ?1 LIMIT 1", [dir], |_| Ok(())).optional()?.is_some())
}

/// Forget a cached item. The files on disk belong to a torrent (its folder,
/// one per info hash) and a file in it (the index), not to a link: they are
/// removed only when no other item uses them, and never while anything
/// plays from that folder (H07). The item is forgotten and what to remove
/// is written to `cache_trash` in one transaction, then removed; a removal
/// that fails is tried again later (H08). Call it while holding the media
/// admission ([`crate::gate::admit_media`]).
pub fn delete_cache_item(db: &Db, cache_root: &Path, id: i64) -> Result<CacheDeletion> {
    let item = bt_item(db, id)?;
    fs_safe::check_tree(cache_root)?;
    let shared = db.immediate(|| {
        if leased(db, &item.dir)? {
            bail!("這一集（或同一個種子的另一個來源）正在播放：先關掉播放器");
        }
        let others: Vec<Option<i64>> =
            db.conn.prepare("SELECT file_index FROM bt_items WHERE dir = ?1 AND id <> ?2")?.query_map(params![item.dir, id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let shared = if others.is_empty() {
            db.conn.execute("INSERT INTO cache_trash(dir, file, file_index, added_at) VALUES (?1, NULL, NULL, ?2)", params![item.dir, now()])?;
            false
        } else {
            match (item.file_index, item.file_name.as_deref()) {
                (Some(fi), Some(name)) if !others.contains(&Some(fi as i64)) => {
                    db.conn.execute("INSERT INTO cache_trash(dir, file, file_index, added_at) VALUES (?1, ?2, ?3, ?4)", params![item.dir, name, fi as i64, now()])?;
                }
                _ => {}
            }
            true
        };
        db.conn.execute("DELETE FROM bt_items WHERE id = ?1", [id])?;
        Ok(shared)
    })?;
    let (removed, pending) = empty_trash(db, cache_root)?;
    Ok(CacheDeletion { removed, shared, pending })
}

/// Remove what `cache_trash` lists, unless an item uses it again (picked
/// again since) or something plays from the folder. Returns (removed, still
/// pending). Call it while holding the media admission.
pub fn empty_trash(db: &Db, cache_root: &Path) -> Result<(usize, usize)> {
    let rows: Vec<(i64, String, Option<String>, Option<i64>)> = db
        .conn
        .prepare("SELECT id, dir, file, file_index FROM cache_trash ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (mut removed, mut pending) = (0, 0);
    for (tid, dir, file, fi) in rows {
        let used: bool = match fi {
            None => db.conn.query_row("SELECT 1 FROM bt_items WHERE dir = ?1 LIMIT 1", [&dir], |_| Ok(())).optional()?.is_some(),
            Some(fi) => db.conn.query_row("SELECT 1 FROM bt_items WHERE dir = ?1 AND file_index = ?2 LIMIT 1", params![dir, fi], |_| Ok(())).optional()?.is_some(),
        };
        if used {
            // someone's files again: nothing to remove
            db.conn.execute("DELETE FROM cache_trash WHERE id = ?1", [tid])?;
            continue;
        }
        if leased(db, &dir)? {
            pending += 1;
            continue;
        }
        let r = match &file {
            None => remove_cache_dir(cache_root, Path::new(&dir)),
            Some(f) => remove_cache_file(cache_root, Path::new(&dir), f),
        };
        match r {
            Ok(()) => {
                db.conn.execute("DELETE FROM cache_trash WHERE id = ?1", [tid])?;
                removed += 1;
            }
            Err(_) => pending += 1,
        }
    }
    Ok((removed, pending))
}

/// Bytes a cache folder takes on disk (what the cache page shows).
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(_) => e.metadata().map(|m| m.len()).unwrap_or(0),
            Err(_) => 0,
        })
        .sum()
}

// ------------------------------------------------------------ BT play sessions (H06)

/// Where a BT item plays from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaySource {
    /// streamed while downloading
    Bt,
    /// the finished file from disk
    Cache,
}

impl PlaySource {
    pub fn as_str(self) -> &'static str {
        match self {
            PlaySource::Bt => "bt",
            PlaySource::Cache => "cache",
        }
    }
}

/// The same item as the one the caller read: the same row, link, torrent,
/// file, work and episode (review H07: SQLite gives a deleted row's id to
/// the next new row when it was the highest).
fn same_item(a: &BtItem, b: &BtItem) -> bool {
    (a.id, &a.source_url, &a.info_hash, &a.dir, a.file_index, &a.file_name, a.work_id, a.episode)
        == (b.id, &b.source_url, &b.info_hash, &b.dir, b.file_index, &b.file_name, b.work_id, b.episode)
}

/// Start playing an item the caller read (and whose file it checked). The
/// session row binds what mpv reports back to this item and the work and
/// episode it has now. It is also the lease that keeps the item's files
/// from being deleted (H07); it is made only if the row still is the item
/// the caller read, so the file played and the lease are the same item's.
pub fn bt_begin_play(db: &Db, expect: &BtItem, source: PlaySource) -> Result<String> {
    let token = crate::trakt::auth::random_token(12);
    db.immediate(|| {
        if !bt_item(db, expect.id).ok().is_some_and(|i| same_item(&i, expect)) {
            bail!("這個快取項目在開始播放前被改了或刪了，沒有播放；請重新整理再按一次");
        }
        db.conn.execute(
            "INSERT INTO bt_plays(token, item_id, work_id, episode, source, started_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![token, expect.id, expect.work_id, expect.episode, source.as_str(), now()],
        )?;
        Ok(())
    })?;
    Ok(token)
}

/// A BT play's download as it ended: the cache page's bytes and state
/// (complete, or stopped). Before [`bt_end_play_with`], in its transaction.
pub fn bt_item_end(db: &Db, token: &str, e: &crate::journal::ItemEnd) -> Result<()> {
    db.conn.execute(
        "UPDATE bt_items SET have_bytes = COALESCE(?2, have_bytes), uploaded_bytes = MAX(uploaded_bytes, COALESCE(?3, 0)), state = ?4, updated_at = ?5
         WHERE id = (SELECT item_id FROM bt_plays WHERE token = ?1)",
        params![token, e.have_bytes.map(|b| b as i64), e.uploaded_bytes.map(|b| b as i64), if e.complete { "complete" } else { "stopped" }, now()],
    )?;
    Ok(())
}

/// [`bt_end_play`] with the play's last sample (from the play journal): the
/// item's resume point and the episode event in one transaction.
pub fn bt_end_play_with(db: &Db, token: &str, s: &crate::store::Sample) -> Result<PlayEnd> {
    db.immediate(|| {
        if let Some(pos) = s.position {
            db.conn.execute(
                "UPDATE bt_items SET position_sec = ?2, duration_sec = COALESCE(?3, duration_sec), percent = COALESCE(?4, percent)
                 WHERE id = (SELECT item_id FROM bt_plays WHERE token = ?1)",
                params![token, pos, s.duration, s.percent],
            )?;
        }
        // phase 3a: the seconds watched, while the play row still says what played
        crate::watch::record_bt_play(db, token, s)?;
        bt_end_play(db, token, s.percent)
    })
}

/// A play session ends (mpv closed, the started file is over, BT switched
/// off, the app closes, or the recovery after a crash). `percent` is the
/// final progress if known (from the play journal).
/// Counts only for the work and episode the item had when the play
/// started; same thresholds as a local file. One transaction, once per
/// session: a second end of the same session records nothing.
pub fn bt_end_play(db: &Db, token: &str, percent: Option<f64>) -> Result<PlayEnd> {
    db.immediate(|| {
        let row: Option<(i64, Option<i64>, Option<i64>)> =
            db.conn.query_row("SELECT item_id, work_id, episode FROM bt_plays WHERE token = ?1", [token], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let discard = |why: &str| Ok(PlayEnd::Discarded { reason: format!("{why}，這次播放不記錄") });
        let Some((item_id, work_id, episode)) = row else { return discard("這次播放已經結束了") };
        db.conn.execute("DELETE FROM bt_plays WHERE token = ?1", [token])?;
        let now_row: Option<(Option<i64>, Option<i64>)> =
            db.conn.query_row("SELECT work_id, episode FROM bt_items WHERE id = ?1", [item_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some(now_binding) = now_row else { return discard("播放途中快取項目被刪除了") };
        if now_binding != (work_id, episode) {
            return discard("播放途中這個來源改成了別的作品或集數");
        }
        let Some(work_id) = work_id else { return Ok(PlayEnd::NotRecorded { reason: "這個來源沒有指定作品".into() }) };
        let Some(ep) = episode.map(|e| e as u32) else { return Ok(PlayEnd::NotRecorded { reason: "這個來源沒有指定集數".into() }) };
        let Some(pct) = percent.filter(|p| *p >= crate::model::MIN_PROGRESS as f64) else {
            return Ok(PlayEnd::NotRecorded { reason: "進度不明或太少".into() });
        };
        let watched = crate::sync::record_progress(db, work_id, ep, pct)?;
        Ok(PlayEnd::Recorded { work_id, episode: ep, watched })
    })
}

/// A play that never started (mpv did not open, BT was switched off before
/// the torrent was added): its session row goes, nothing is recorded.
pub fn bt_cancel_play(db: &Db, token: &str) -> Result<()> {
    db.conn.execute("DELETE FROM bt_plays WHERE token = ?1", [token])?;
    Ok(())
}

// ------------------------------------------------------------ file hashes

/// The danmaku key of a file: dandanplay's hash (MD5 of the first 16 MiB)
/// and the size. Cached per path while size and modification time agree.
pub fn cached_media_key(db: &Db, path: &str) -> Result<Option<String>> {
    let Ok(md) = std::fs::metadata(path) else { return Ok(None) };
    key_for_metadata(db, path, &md)
}

fn key_for_metadata(db: &Db, path: &str, md: &Metadata) -> Result<Option<String>> {
    let Some((size, mtime)) = metadata_fingerprint(md) else { return Ok(None) };
    Ok(db.conn.query_row("SELECT media_key FROM media_keys WHERE path = ?1 AND size = ?2 AND mtime = ?3", params![path, size, mtime], |r| r.get(0)).optional()?)
}

pub fn save_media_key(db: &Db, path: &str, key: &str) -> Result<()> {
    let Some((size, mtime)) = fingerprint(path) else { return Ok(()) };
    db.conn.execute(
        "INSERT INTO media_keys(path, size, mtime, media_key) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, media_key = excluded.media_key",
        params![path, size, mtime, key],
    )?;
    Ok(())
}

pub fn media_key(hash: &str, size: u64) -> String {
    format!("{}:{size}", hash.to_ascii_lowercase())
}

// ------------------------------------------------------------ danmaku rows

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DanmakuState {
    /// one episode, loaded without asking (or the owner picked it)
    Matched,
    /// candidates wait for the owner
    Confirm,
    /// the source knows nothing about this file
    None,
    Error,
}

impl DanmakuState {
    pub fn as_str(self) -> &'static str {
        match self {
            DanmakuState::Matched => "matched",
            DanmakuState::Confirm => "confirm",
            DanmakuState::None => "none",
            DanmakuState::Error => "error",
        }
    }
    fn parse(s: &str) -> DanmakuState {
        match s {
            "matched" => DanmakuState::Matched,
            "confirm" => DanmakuState::Confirm,
            "none" => DanmakuState::None,
            _ => DanmakuState::Error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DanmakuRow {
    pub media_key: String,
    pub file_name: String,
    pub source: String,
    pub state: DanmakuState,
    pub episode_id: Option<String>,
    pub anime_title: String,
    pub episode_title: String,
    pub candidates: serde_json::Value,
    /// the source's own suggested shift (seconds; positive = later)
    pub shift_sec: f64,
    /// the owner's adjustment on top (seconds; positive = later)
    pub offset_sec: f64,
    pub enabled: bool,
    pub comment_count: Option<u32>,
    pub error: Option<String>,
    pub updated_at: String,
}

fn danmaku_row(r: &Row) -> rusqlite::Result<DanmakuRow> {
    let state: String = r.get("state")?;
    let c: String = r.get("candidates_json")?;
    Ok(DanmakuRow {
        media_key: r.get("media_key")?,
        file_name: r.get("file_name")?,
        source: r.get("source")?,
        state: DanmakuState::parse(&state),
        episode_id: r.get("episode_id")?,
        anime_title: r.get("anime_title")?,
        episode_title: r.get("episode_title")?,
        candidates: serde_json::from_str(&c).unwrap_or(serde_json::Value::Null),
        shift_sec: r.get("shift_sec")?,
        offset_sec: r.get("offset_sec")?,
        enabled: r.get::<_, i64>("enabled")? != 0,
        comment_count: r.get::<_, Option<i64>>("comment_count")?.map(|n| n as u32),
        error: r.get("error")?,
        updated_at: r.get("updated_at")?,
    })
}

pub fn danmaku(db: &Db, key: &str) -> Result<Option<DanmakuRow>> {
    Ok(db.conn.query_row("SELECT * FROM danmaku WHERE media_key = ?1", [key], danmaku_row).optional()?)
}

/// Keep every numbered file in work-page order, but only return paths worth
/// checking with [`cached_media_key`]. Finish the read before any filesystem I/O.
pub fn local_danmaku_paths_of_work(db: &Db, work_id: i64) -> Result<Vec<(u32, Option<String>)>> {
    let mut st = db.conn.prepare(
        "SELECT f.episode, f.path, k.path IS NOT NULL
         FROM files f JOIN folders d ON d.id = f.folder_id
         LEFT JOIN media_keys k ON k.path = f.path
         WHERE d.work_id = ?1 AND f.episode IS NOT NULL
         ORDER BY f.episode, f.path",
    )?;
    let rows = st.query_map([work_id], |r| {
        let episode = r.get::<_, i64>(0)? as u32;
        let path: String = r.get(1)?;
        Ok((episode, r.get::<_, bool>(2)?.then_some(path)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// One (work, episode) per local file whose matched danmaku still belongs to it.
pub fn local_danmaku_episodes(db: &Db) -> Result<Vec<(i64, u32)>> {
    // Finish the read before touching the filesystem. The scanner's files.size
    // can predate the play, so compare against the key's own fingerprint.
    let mut candidates = Vec::new();
    {
        let mut st = db.conn.prepare(
            "SELECT w.id, f.episode, f.path, k.size, k.mtime, d.*
             FROM media_keys k JOIN files f ON f.path = k.path
             JOIN folders s ON s.id = f.folder_id JOIN works w ON w.id = s.work_id
             JOIN danmaku d ON d.media_key = k.media_key
             WHERE f.episode IS NOT NULL AND d.state = 'matched'",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let episode = (r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u32);
            let path: String = r.get(2)?;
            // As on the shelf's BT path, an unreadable key or match is a miss.
            let (Ok(size), Ok(mtime)) = (r.get::<_, i64>(3), r.get::<_, String>(4)) else { continue };
            if danmaku_row(r).is_ok() {
                candidates.push((episode, path, (size, mtime)));
            }
        }
    }
    Ok(candidates.into_iter().filter_map(|(episode, path, expected)| (fingerprint(&path) == Some(expected)).then_some(episode)).collect())
}

/// Store what the source said about a file. The owner's offset and on/off
/// switch survive a new match of the same file.
pub fn save_danmaku_match(
    db: &Db,
    key: &str,
    file_name: &str,
    source: &str,
    state: DanmakuState,
    episode: Option<(&str, &str, &str, f64)>,
    candidates: &serde_json::Value,
    error: Option<&str>,
) -> Result<()> {
    let (episode_id, anime, ep_title, shift) = match episode {
        Some((id, a, e, s)) => (Some(id), a, e, s),
        None => (None, "", "", 0.0),
    };
    db.conn.execute(
        "INSERT INTO danmaku(media_key, file_name, source, state, episode_id, anime_title, episode_title, candidates_json, shift_sec, error, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(media_key) DO UPDATE SET file_name = excluded.file_name, source = excluded.source, state = excluded.state,
           comment_count = CASE WHEN source = excluded.source AND episode_id IS excluded.episode_id THEN comment_count END,
           episode_id = excluded.episode_id, anime_title = excluded.anime_title, episode_title = excluded.episode_title,
           candidates_json = excluded.candidates_json, shift_sec = excluded.shift_sec, error = excluded.error, updated_at = excluded.updated_at",
        params![key, file_name, source, state.as_str(), episode_id, anime, ep_title, candidates.to_string(), shift, error, now()],
    )?;
    Ok(())
}

pub fn set_danmaku_count(db: &Db, key: &str, n: u32) -> Result<()> {
    db.conn.execute("UPDATE danmaku SET comment_count = ?2 WHERE media_key = ?1", params![key, n as i64])?;
    Ok(())
}

/// A match can change while its comments are being fetched.
pub(crate) fn set_matched_count(db: &Db, key: &str, source: &str, episode: &str, n: u32) -> Result<()> {
    db.conn.execute("UPDATE danmaku SET comment_count = ?4 WHERE media_key = ?1 AND source = ?2 AND episode_id = ?3", params![key, source, episode, n])?;
    Ok(())
}

/// The owner's time offset for one video (seconds, ±600 at most).
pub fn set_danmaku_offset(db: &Db, key: &str, offset: f64) -> Result<f64> {
    if !offset.is_finite() {
        bail!("偏移要是數字");
    }
    let o = (offset.clamp(-600.0, 600.0) * 10.0).round() / 10.0;
    let n = db.conn.execute("UPDATE danmaku SET offset_sec = ?2 WHERE media_key = ?1", params![key, o])?;
    if n != 1 {
        bail!("這個影片還沒有彈幕資料");
    }
    Ok(o)
}

pub fn set_danmaku_enabled(db: &Db, key: &str, on: bool) -> Result<()> {
    let n = db.conn.execute("UPDATE danmaku SET enabled = ?2 WHERE media_key = ?1", params![key, on as i64])?;
    if n != 1 {
        bail!("這個影片還沒有彈幕資料");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{set_account, upsert_work, watched_episodes, NewWork};

    fn db_with_work() -> (Db, i64) {
        let db = Db::open_in_memory().unwrap();
        let id = upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        set_account(&db, Some(("uuid", "me"))).unwrap();
        (db, id)
    }

    fn release(work: Option<i64>, ep: u32, url: &str, hash: Option<&str>) -> NewBtItem {
        NewBtItem {
            work_id: work,
            episode: Some(ep),
            site: "feed".into(),
            title: format!("[G] テスト - {ep:02} [1080p]"),
            parsed: serde_json::json!({}),
            source_url: url.into(),
            info_hash: hash.map(String::from),
        }
    }

    #[test]
    fn release_lookup_matches_the_exact_link_work_and_episode() {
        let (db, w) = db_with_work();
        let other = upsert_work(&db, &NewWork { bgm_id: Some(8), name: "Other".into(), ..Default::default() }).unwrap();
        let root = Path::new("C:/cache");
        let url = "https://x/batch.torrent";
        let keys = [
            (url, Some(w), Some(1)),
            ("https://x/Batch.torrent", Some(w), Some(1)),
            (url, Some(other), Some(1)),
            (url, Some(w), Some(2)),
            (url, None, Some(1)),
            (url, Some(w), Some(0)),
            (url, Some(w), None),
            (url, None, None),
        ];
        let mut items = Vec::new();
        for (link, work, episode) in keys {
            assert_eq!(bt_item_id_for_release(&db, link, work, episode).unwrap(), None);
            let new = NewBtItem { episode, ..release(work, episode.unwrap_or_default(), link, None) };
            let id = upsert_bt_item(&db, root, &new).unwrap().id;
            items.push((new, id));
        }
        for (new, id) in items {
            assert_eq!(bt_item_id_for_release(&db, &new.source_url, new.work_id, new.episode).unwrap(), Some(id));
            assert_eq!(upsert_bt_item(&db, root, &new).unwrap().id, id);
        }
        assert_eq!(bt_item_id_for_release(&db, url, Some(other), Some(2)).unwrap(), None);
    }

    #[test]
    fn release_lookup_skips_unrelated_cache_metadata() {
        let (db, w) = db_with_work();
        let item = upsert_bt_item(&db, Path::new("C:/cache"), &release(Some(w), 1, "target", None)).unwrap();
        // A full cache read would fail on the unrelated row with invalid UTF-8.
        db.conn
            .execute(
                "WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i + 1 FROM nums WHERE i < 5000)
                 INSERT INTO bt_items(work_id, episode, site, title, parsed_json, source_url, dir, state, added_at, updated_at)
                 SELECT ?1, 1, 'feed', 'other', CASE WHEN i = 1 THEN CAST(X'FF' AS TEXT) ELSE '{}' END,
                        'other-' || i, 'cache', 'new', 't', 't' FROM nums",
                [w],
            )
            .unwrap();
        assert_eq!(bt_item_id_for_release(&db, "target", Some(w), Some(1)).unwrap(), Some(item.id));
        assert_eq!(bt_item_id_for_release(&db, "missing", Some(w), Some(1)).unwrap(), None);
    }

    #[test]
    fn switches_default_to_off_except_danmaku() {
        let db = Db::open_in_memory().unwrap();
        assert!(!bt_enabled(&db).unwrap(), "BT stays off until the owner turns it on");
        assert!(!auto_source(&db).unwrap(), "automatic source choice stays off");
        assert!(danmaku_enabled(&db).unwrap());
        set_flag(&db, S_BT_ENABLED, true).unwrap();
        assert!(bt_enabled(&db).unwrap());
        set_flag(&db, S_BT_ENABLED, false).unwrap();
        assert!(!bt_enabled(&db).unwrap());
        assert!(set_flag(&db, "trakt_live_write", true).is_err(), "not a way around the live-write switch");
    }

    #[test]
    fn items_live_in_the_cache_root_by_info_hash() {
        let (db, w) = db_with_work();
        let root = Path::new(r"C:\cache");
        let h = "02767050E0BE2FD4DB9A2AD6C12416AC806ED6ED";
        let a = upsert_bt_item(&db, root, &release(Some(w), 1, "magnet:?xt=urn:btih:x", Some(h))).unwrap();
        assert_eq!(a.state, BtState::New);
        assert_eq!(PathBuf::from(&a.dir), root.join(h.to_ascii_lowercase()));
        // the same release picked for the same episode again: the same item
        assert_eq!(upsert_bt_item(&db, root, &release(Some(w), 1, "magnet:?xt=urn:btih:x", Some(h))).unwrap().id, a.id);
        // H11: picked for another episode (a batch): another item, never a rebind
        let b = upsert_bt_item(&db, root, &release(Some(w), 2, "magnet:?xt=urn:btih:x", Some(h))).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!((bt_item(&db, a.id).unwrap().episode, b.episode), (Some(1), Some(2)));
        assert_eq!(a.dir, b.dir, "one torrent, one folder");
        assert_eq!(bt_items_of_work(&db, w).unwrap().len(), 2);
        // a release without a known hash gets a fresh folder, still under the root
        let c = upsert_bt_item(&db, root, &release(Some(w), 3, "https://x/y.torrent", None)).unwrap();
        assert!(PathBuf::from(&c.dir).starts_with(root));
        assert_ne!(c.dir, b.dir);
    }

    fn sample(pos: f64, pct: f64) -> crate::store::Sample {
        crate::store::Sample { position: Some(pos), duration: Some(1400.0), percent: Some(pct), watched_sec: 0.0 }
    }

    #[test]
    fn a_bt_play_counts_like_a_local_file() {
        let (db, w) = db_with_work();
        let it = upsert_bt_item(&db, Path::new("C:/c"), &release(Some(w), 3, "u", None)).unwrap();
        let tok = bt_begin_play(&db, &it, PlaySource::Bt).unwrap();
        match bt_end_play_with(&db, &tok, &sample(1200.0, 85.0)).unwrap() {
            PlayEnd::Recorded { work_id, episode, watched } => assert_eq!((work_id, episode, watched), (w, 3, true)),
            e => panic!("{e:?}"),
        }
        assert!(watched_episodes(&db, w).unwrap().contains(&3));
        assert_eq!(bt_item(&db, it.id).unwrap().position_sec, Some(1200.0), "where the next play resumes");
        // the token is spent: the same end again records nothing, moves nothing
        assert!(matches!(bt_end_play_with(&db, &tok, &sample(10.0, 90.0)).unwrap(), PlayEnd::Discarded { .. }));
        assert_eq!(bt_item(&db, it.id).unwrap().position_sec, Some(1200.0));
        // too little progress, or no work: nothing
        let tok = bt_begin_play(&db, &it, PlaySource::Bt).unwrap();
        assert!(matches!(bt_end_play(&db, &tok, Some(0.5)).unwrap(), PlayEnd::NotRecorded { .. }));
        let orphan = upsert_bt_item(&db, Path::new("C:/c"), &release(None, 1, "v", None)).unwrap();
        let tok = bt_begin_play(&db, &orphan, PlaySource::Bt).unwrap();
        assert!(matches!(bt_end_play(&db, &tok, Some(99.0)).unwrap(), PlayEnd::NotRecorded { .. }));
    }

    /// H07: a cache play leases the item it read. If that row was deleted
    /// and its id given to another item in between (SQLite reuses the highest
    /// id), no lease is made: the file being played and the lease are always
    /// the same item's.
    #[test]
    fn h07_a_lease_is_only_for_the_item_that_was_read() {
        let (db, w) = db_with_work();
        let root = Path::new("C:/c");
        let a = upsert_bt_item(&db, root, &release(Some(w), 3, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed", Some(H))).unwrap();
        set_bt_file(&db, a.id, H, Path::new(&a.dir), 0, "ep03.mkv", 5).unwrap();
        let read = bt_item(&db, a.id).unwrap();
        // the row goes; another release takes its id
        db.conn.execute("DELETE FROM bt_items WHERE id = ?1", [a.id]).unwrap();
        let b = upsert_bt_item(&db, root, &release(Some(w), 4, "magnet:?xt=urn:btih:1111111111111111111111111111111111111111", Some("1111111111111111111111111111111111111111")))
            .unwrap();
        assert_eq!(b.id, a.id, "SQLite gave the id again");
        let e = bt_begin_play(&db, &read, PlaySource::Cache).unwrap_err();
        assert!(e.to_string().contains("被改了或刪了"), "{e:#}");
        let n: i64 = db.conn.query_row("SELECT COUNT(*) FROM bt_plays", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "no lease on the other item's folder");
        // the item as it is now can be played
        assert!(bt_begin_play(&db, &bt_item(&db, b.id).unwrap(), PlaySource::Cache).is_ok());
    }

    /// The write lock (owner 2026-11-27) covers the new tables too.
    #[test]
    fn nothing_changes_while_a_write_session_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sqlite3");
        let session = Db::open(&path).unwrap();
        let db = Db::open(&path).unwrap();
        let w = upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), ..Default::default() }).unwrap();
        let it = upsert_bt_item(&db, Path::new("C:/c"), &release(Some(w), 1, "u", None)).unwrap();
        let tok = bt_begin_play(&db, &it, PlaySource::Bt).unwrap();
        let idle_item = upsert_bt_item(&db, dir.path(), &release(Some(w), 3, "x", None)).unwrap();
        save_danmaku_match(&db, "k", "f", "dandanplay", DanmakuState::Matched, None, &serde_json::json!([]), None).unwrap();
        session.set_session_guard(false).unwrap();
        session.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, 1, 'a', 'n')", []).unwrap();
        for e in [
            set_bt_state(&db, it.id, BtState::Running, None).unwrap_err(),
            set_flag(&db, S_BT_ENABLED, true).unwrap_err(),
            set_danmaku_offset(&db, "k", 1.0).unwrap_err(),
            upsert_bt_item(&db, Path::new("C:/c"), &release(Some(w), 2, "v", None)).unwrap_err(),
            bt_begin_play(&db, &it, PlaySource::Bt).unwrap_err(),
            bt_end_play_with(&db, &tok, &sample(1300.0, 90.0)).unwrap_err(),
            delete_cache_item(&db, dir.path(), idle_item.id).unwrap_err(),
        ] {
            assert!(crate::db::is_busy(&e), "{e:#}");
        }
        session.conn.execute("DELETE FROM write_session", []).unwrap();
        set_bt_state(&db, it.id, BtState::Running, None).unwrap();
        assert!(matches!(bt_end_play_with(&db, &tok, &sample(1300.0, 90.0)).unwrap(), PlayEnd::Recorded { .. }), "the end waited, nothing lost");
    }

    fn cache_world() -> (tempfile::TempDir, Db, i64, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("c.sqlite3")).unwrap();
        let w = upsert_work(&db, &NewWork { bgm_id: Some(7), name: "テスト".into(), eps: Some(12), ..Default::default() }).unwrap();
        let root = tmp.path().join("bt-cache");
        std::fs::create_dir_all(&root).unwrap();
        (tmp, db, w, root)
    }

    /// An item whose torrent resolved to `file` (index `fi`) in its folder.
    fn cached(db: &Db, root: &Path, w: i64, ep: u32, url: &str, hash: &str, fi: usize, file: &str) -> BtItem {
        let it = upsert_bt_item(db, root, &release(Some(w), ep, url, Some(hash))).unwrap();
        let dir = PathBuf::from(&it.dir);
        let p = dir.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"video").unwrap();
        set_bt_file(db, it.id, hash, &dir, fi, file, 5).unwrap();
        bt_item(db, it.id).unwrap()
    }

    const H: &str = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";

    #[test]
    fn a_late_poll_cannot_overwrite_the_next_play() {
        let (_tmp, db, w, root) = cache_world();
        let item = cached(&db, &root, w, 1, "a", H, 0, "a.mkv");
        let old = bt_begin_play(&db, &item, PlaySource::Bt).unwrap();
        set_bt_state(&db, item.id, BtState::Running, None).unwrap();
        set_play_progress(&db, &old, 3, 4).unwrap();
        assert_eq!(bt_item(&db, item.id).unwrap().have_bytes, 3);
        bt_cancel_play(&db, &old).unwrap();
        let next = bt_begin_play(&db, &item, PlaySource::Bt).unwrap();
        set_play_progress(&db, &next, 5, 6).unwrap();
        set_play_progress(&db, &old, 2, 9).unwrap();
        let row = bt_item(&db, item.id).unwrap();
        assert_eq!((row.have_bytes, row.uploaded_bytes), (5, 6));
    }

    #[test]
    fn a_sibling_lease_only_defers_file_removal() {
        let (_tmp, db, w, root) = cache_world();
        let item = cached(&db, &root, w, 2, "b", H, 1, "b.mkv");
        let file = Path::new(&item.dir).join("a.mkv");
        std::fs::write(&file, b"a").unwrap();
        db.conn.execute("INSERT INTO cache_trash(dir, file, file_index, added_at) VALUES (?1, 'a.mkv', 0, 'n')", [&item.dir]).unwrap();
        let token = bt_begin_play(&db, &item, PlaySource::Cache).unwrap();
        assert_eq!(empty_trash(&db, &root).unwrap(), (0, 1));
        assert!(file.exists());
        bt_cancel_play(&db, &token).unwrap();
        assert_eq!(empty_trash(&db, &root).unwrap(), (1, 0));
        assert!(!file.exists());
        assert!(item.file_path().unwrap().exists());
    }

    #[test]
    fn a_failed_torrent_unlink_keeps_the_retry() {
        let (_tmp, db, w, root) = cache_world();
        let item = cached(&db, &root, w, 1, "a", H, 0, "a.mkv");
        let torrent = saved_torrent_path(&root, H).unwrap();
        std::fs::create_dir(&torrent).unwrap();
        assert_eq!(delete_cache_item(&db, &root, item.id).unwrap().pending, 1);
        std::fs::remove_dir(&torrent).unwrap();
        std::fs::write(&torrent, b"torrent").unwrap();
        assert_eq!(empty_trash(&db, &root).unwrap(), (1, 0));
        assert!(!torrent.exists() && !Path::new(&item.dir).exists());
    }

    #[test]
    fn bt_display_shares_only_the_file_observation_and_refreshes_next_request() -> Result<()> {
        let (_tmp, db, w, root) = cache_world();
        let mut item = cached(&db, &root, w, 1, "url", H, 0, "Show/video.mkv");
        item.state = BtState::Complete;
        item.have_bytes = 5;
        let path = cached_file(&root, &item)?;
        save_media_key(&db, path.to_str().unwrap(), "old")?;
        std::fs::write(root.join("unrequested"), b"video")?;
        assert_eq!(display_files(&root, [&path, &path].into_iter()).len(), 1);
        let mut stopped = item.clone();
        stopped.state = BtState::Stopped;
        stopped.media_key = Some("direct".into());
        let mut short = item.clone();
        short.have_bytes = 4;
        let mut wrong = item.clone();
        wrong.file_len = Some(4);
        let rows: Vec<_> = bt_display(&root, [item.clone(), stopped, short, wrong, item.clone()]).collect();
        assert_eq!(rows.iter().map(BtDisplay::finished).collect::<Vec<_>>(), [true, false, false, false, true]);
        assert_eq!(rows[1].media_key(&db)?.as_deref(), Some("direct"));
        assert_eq!(rows[3].media_key(&db)?, None);

        let refresh = || bt_display(&root, [item.clone()]).next().unwrap();
        std::fs::File::options().write(true).open(&path)?.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100))?;
        assert_eq!(rows[0].media_key(&db)?.as_deref(), Some("old"));
        assert!(refresh().finished());
        assert_eq!(refresh().media_key(&db)?, None);
        std::fs::write(&path, b"tiny")?;
        assert!(!refresh().finished());
        std::fs::remove_file(&path)?;
        assert!(!refresh().finished());
        std::fs::create_dir(&path)?;
        assert!(!refresh().finished());
        Ok(())
    }

    #[test]
    fn bt_display_refuses_bad_paths_and_links_anywhere() -> Result<()> {
        let (tmp, db, w, root) = cache_world();
        let mut item = cached(&db, &root, w, 1, "url", H, 0, "video.mkv");
        item.state = BtState::Complete;
        item.have_bytes = 5;
        let outside = tmp.path().join("video.mkv");
        std::fs::write(&outside, b"video")?;
        for bad in ["../video.mkv", r"C:video.mkv", "video.mkv:stream", "video.mkv.", "NUL", "a//b", outside.to_str().unwrap()] {
            let mut other = item.clone();
            other.file_name = Some(bad.into());
            assert!(display_path(&root, &other).is_none(), "{bad}");
        }
        for dir in [root.clone(), tmp.path().to_owned(), root.join(".."), root.join("alias."), root.join("NUL")] {
            let mut other = item.clone();
            other.dir = dir.to_string_lossy().into_owned();
            assert!(display_path(&root, &other).is_none(), "{dir:?}");
        }
        let refresh = || bt_display(&root, [item.clone()]).next().unwrap();
        save_media_key(&db, cached_file(&root, &item)?.to_str().unwrap(), "old")?;
        let link = root.join("unrelated");
        std::fs::hard_link(&outside, &link)?;
        assert!(!refresh().finished());
        assert_eq!(refresh().media_key(&db)?, None);
        std::fs::remove_file(&link)?;
        let other = tmp.path().join("other");
        std::fs::create_dir(&other)?;
        assert!(fs_safe::tests::junction(&link, &other));
        assert!(!refresh().finished());
        #[cfg(windows)]
        std::fs::remove_dir(&link)?;
        #[cfg(not(windows))]
        std::fs::remove_file(&link)?;
        assert!(refresh().finished());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn bt_display_windows_case_follows_the_filesystem_but_keys_are_exact() -> Result<()> {
        let (_tmp, db, w, root) = cache_world();
        let mut item = cached(&db, &root, w, 1, "url", H, 0, "Video.mkv");
        item.state = BtState::Complete;
        item.have_bytes = 5;
        save_media_key(&db, cached_file(&root, &item)?.to_str().unwrap(), "original")?;
        item.file_name = Some("VIDEO.MKV".into());
        let path = cached_file(&root, &item)?;
        let row = bt_display(&root, [item]).next().unwrap();
        assert_eq!(row.finished(), path.is_file());
        assert_eq!(row.media_key(&db)?, None);
        if path.is_file() {
            save_media_key(&db, path.to_str().unwrap(), "variant")?;
            assert_eq!(row.media_key(&db)?.as_deref(), Some("variant"));
        }
        Ok(())
    }

    /// H07: the same torrent from two links is one folder. Deleting one item
    /// keeps the files the other still shows; deleting the last one removes them.
    #[test]
    fn h07_two_links_of_one_torrent_share_its_files() {
        let (_tmp, db, w, root) = cache_world();
        let a = cached(&db, &root, w, 5, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed", H, 0, "ep05.mkv");
        let b = cached(&db, &root, w, 5, "https://feed.example/Download/x/02767050e0be2fd4db9a2ad6c12416ac806ed6ed.torrent", H, 0, "ep05.mkv");
        assert_eq!(a.dir, b.dir);
        let file = Path::new(&b.dir).join("ep05.mkv");
        let r = delete_cache_item(&db, &root, a.id).unwrap();
        assert!(r.shared);
        assert!(file.exists(), "the other link's episode is still there");
        assert_eq!(cached_file(&root, &bt_item(&db, b.id).unwrap()).unwrap(), file);
        assert!(bt_item(&db, a.id).is_err());
        let r = delete_cache_item(&db, &root, b.id).unwrap();
        assert_eq!((r.shared, r.removed, r.pending), (false, 1, 0));
        assert!(!Path::new(&b.dir).exists(), "the last one takes the folder");
    }

    /// H07: one torrent, two episodes (a batch): deleting one episode removes
    /// its own file only.
    #[test]
    fn h07_two_episodes_of_one_torrent_keep_each_others_file() {
        let (_tmp, db, w, root) = cache_world();
        let e4 = cached(&db, &root, w, 4, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed&e=4", H, 0, "S/ep04.mkv");
        let e5 = cached(&db, &root, w, 5, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed&e=5", H, 1, "S/ep05.mkv");
        delete_cache_item(&db, &root, e4.id).unwrap();
        assert!(!Path::new(&e4.dir).join("S/ep04.mkv").exists(), "its own file is removed");
        assert!(Path::new(&e5.dir).join("S/ep05.mkv").exists(), "the other episode stays");
        delete_cache_item(&db, &root, e5.id).unwrap();
        assert!(!Path::new(&e5.dir).exists());
    }

    /// H07: nothing is deleted while anything plays from the folder — a
    /// finished episode playing from the cache included — and the play
    /// still records its end afterwards.
    #[test]
    fn h07_a_playing_cache_file_is_not_deleted() {
        let (_tmp, db, w, root) = cache_world();
        set_account(&db, Some(("uuid", "me"))).unwrap();
        let a = cached(&db, &root, w, 5, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed", H, 0, "ep05.mkv");
        set_bt_state(&db, a.id, BtState::Complete, None).unwrap();
        let b = cached(&db, &root, w, 5, "https://feed.example/Download/x/02767050e0be2fd4db9a2ad6c12416ac806ed6ed.torrent", H, 0, "ep05.mkv");
        let tok = bt_begin_play(&db, &bt_item(&db, a.id).unwrap(), PlaySource::Cache).unwrap();
        for id in [a.id, b.id] {
            let e = delete_cache_item(&db, &root, id).unwrap_err();
            assert!(format!("{e:#}").contains("正在播放"), "{e:#}");
        }
        assert!(Path::new(&a.dir).join("ep05.mkv").exists());
        assert!(matches!(bt_end_play(&db, &tok, Some(92.0)).unwrap(), PlayEnd::Recorded { episode: 5, watched: true, .. }));
        delete_cache_item(&db, &root, a.id).unwrap();
        delete_cache_item(&db, &root, b.id).unwrap();
        assert!(!Path::new(&a.dir).exists());
    }

    /// H08: what to remove is written with the item's removal; a file that
    /// cannot be removed now (Windows keeps it while it is open) is removed
    /// on a later try, and a folder picked again meanwhile is left alone.
    #[test]
    fn h08_a_removal_that_failed_is_finished_later() {
        let (_tmp, db, w, root) = cache_world();
        let a = cached(&db, &root, w, 5, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed", H, 0, "ep05.mkv");
        let file = Path::new(&a.dir).join("ep05.mkv");
        {
            // an open handle without delete sharing: removal fails on Windows
            #[cfg(windows)]
            let _held = {
                use std::os::windows::fs::OpenOptionsExt;
                std::fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap()
            };
            let r = delete_cache_item(&db, &root, a.id).unwrap();
            assert!(bt_item(&db, a.id).is_err(), "the item is gone in any case");
            #[cfg(windows)]
            assert_eq!(r.pending, 1, "{r:?}");
            let _ = r;
        }
        let (_, pending) = empty_trash(&db, &root).unwrap();
        assert_eq!(pending, 0, "the later try removes it");
        assert!(!Path::new(&a.dir).exists());
        // a folder queued for removal and picked again before the retry stays
        let b = cached(&db, &root, w, 6, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed&x=1", H, 0, "ep06.mkv");
        db.conn.execute("INSERT INTO cache_trash(dir, file, file_index, added_at) VALUES (?1, NULL, NULL, 'n')", [&b.dir]).unwrap();
        empty_trash(&db, &root).unwrap();
        assert!(Path::new(&b.dir).join("ep06.mkv").exists());
        let n: i64 = db.conn.query_row("SELECT COUNT(*) FROM cache_trash", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    /// H04: a stored file name with a drive prefix, a folder outside the
    /// cache, or a link anywhere in the cache: the file is not played.
    #[test]
    fn h04_a_cached_file_outside_the_cache_is_refused() {
        let (tmp, db, w, root) = cache_world();
        let a = cached(&db, &root, w, 5, "magnet:?xt=urn:btih:02767050e0be2fd4db9a2ad6c12416ac806ed6ed", H, 0, "ep05.mkv");
        assert!(cached_file(&root, &a).is_ok());
        for bad in ["C:evil.mkv", "../c.sqlite3", r"..\c.sqlite3", "C:/Windows/win.ini"] {
            let mut x = a.clone();
            x.file_name = Some(bad.into());
            assert!(cached_file(&root, &x).is_err(), "{bad}");
        }
        let mut x = a.clone();
        x.dir = tmp.path().to_string_lossy().to_string();
        x.file_name = Some("c.sqlite3".into());
        assert!(cached_file(&root, &x).is_err(), "a folder outside the cache");
        // a junction somewhere else in the cache: nothing in it is used
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(crate::fs_safe::tests::junction(&Path::new(&a.dir).join("sub"), &outside));
        assert!(cached_file(&root, &a).is_err());
        assert!(delete_cache_item(&db, &root, a.id).is_err(), "refused before anything is forgotten");
        assert!(bt_item(&db, a.id).is_ok());
        assert!(outside.exists());
    }

    #[test]
    fn danmaku_offset_and_switch_survive_a_new_match() {
        let db = Db::open_in_memory().unwrap();
        let k = media_key("ABC", 10);
        assert_eq!(k, "abc:10");
        assert!(set_danmaku_offset(&db, &k, 1.0).is_err(), "nothing to adjust yet");
        save_danmaku_match(&db, &k, "f", "site:x", DanmakuState::Matched, Some(("1", "A", "第1话", -1.5)), &serde_json::json!([]), None).unwrap();
        assert_eq!(set_danmaku_offset(&db, &k, 2.345).unwrap(), 2.3);
        assert_eq!(set_danmaku_offset(&db, &k, 9999.0).unwrap(), 600.0, "clamped");
        set_danmaku_offset(&db, &k, -0.5).unwrap();
        set_danmaku_enabled(&db, &k, false).unwrap();
        set_danmaku_count(&db, &k, 42).unwrap();
        save_danmaku_match(&db, &k, "f", "site:x", DanmakuState::Matched, Some(("ep-2", "A", "第2话", 0.0)), &serde_json::json!([]), None).unwrap();
        let r = danmaku(&db, &k).unwrap().unwrap();
        assert_eq!(r.comment_count, None);
        set_danmaku_count(&db, &k, 7).unwrap();
        for (source, expected) in [("site:x", Some(7)), ("site:y", None)] {
            save_danmaku_match(&db, &k, "f", source, DanmakuState::Matched, Some(("ep-2", "A", "第2话", 0.0)), &serde_json::json!([]), None).unwrap();
            assert_eq!(danmaku(&db, &k).unwrap().unwrap().comment_count, expected);
        }
        assert_eq!((r.episode_id.as_deref(), r.offset_sec, r.enabled), (Some("ep-2"), -0.5, false));
    }

    #[test]
    fn cache_dirs_outside_the_root_are_never_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cache");
        let inside = root.join("abc");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(inside.join("a.mkv"), b"xx").unwrap();
        let outside = tmp.path().join("other");
        std::fs::create_dir_all(&outside).unwrap();
        assert_eq!(dir_size(&inside), 2);
        assert!(remove_cache_dir(&root, &outside).is_err());
        assert!(outside.exists());
        assert!(remove_cache_dir(&root, &root).is_err(), "never the root itself");
        assert!(remove_cache_dir(&root, &root.join("..").join("other")).is_err());
        remove_cache_dir(&root, &inside).unwrap();
        assert!(!inside.exists());
        remove_cache_dir(&root, &inside).unwrap(); // already gone: fine
    }

    #[test]
    fn local_danmaku_paths_keep_unkeyed_slots_without_returning_their_paths() -> Result<()> {
        use crate::store::{add_folder, upsert_file};
        let (db, w) = db_with_work();
        let other = upsert_work(&db, &NewWork { name: "other".into(), ..Default::default() })?;
        let a = add_folder(&db, "a", Some(w))?;
        let b = add_folder(&db, "b", Some(w))?;
        let c = add_folder(&db, "c", Some(other))?;
        for (folder, path, ep) in [(b, "b/2", Some(2)), (a, "a/2", Some(2)), (a, "a/1", Some(1)), (a, "a/extra", None), (c, "c/3", Some(3))] {
            upsert_file(&db, folder, path, 1, ep, &serde_json::json!({}))?;
        }
        db.conn.execute("INSERT INTO media_keys(path, size, mtime, media_key) SELECT path, 1, '0', 'key' FROM files WHERE path != 'a/1'", [])?;
        assert_eq!(local_danmaku_paths_of_work(&db, w)?, [(1, None), (2, Some("a/2".into())), (2, Some("b/2".into()))]);
        db.conn.execute("UPDATE files SET episode = 'bad' WHERE path = 'a/1'", [])?;
        assert!(local_danmaku_paths_of_work(&db, w).is_err());
        db.conn.execute("UPDATE files SET episode = 1, path = CAST(X'FF' AS TEXT) WHERE path = 'a/1'", [])?;
        assert!(local_danmaku_paths_of_work(&db, w).is_err());
        Ok(())
    }

    #[test]
    fn media_keys_follow_the_file() {
        let db = Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("a.mkv");
        std::fs::write(&f, b"one").unwrap();
        let p = f.to_string_lossy().to_string();
        assert_eq!(cached_media_key(&db, &p).unwrap(), None);
        save_media_key(&db, &p, "k1").unwrap();
        assert_eq!(cached_media_key(&db, &p).unwrap().as_deref(), Some("k1"));
        std::fs::write(&f, b"changed!").unwrap();
        assert_eq!(cached_media_key(&db, &p).unwrap(), None, "a changed file is hashed again");
    }
}
