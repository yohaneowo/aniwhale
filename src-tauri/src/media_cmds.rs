//! Phase 2A commands: source search (選源), playback (local files, BT, the
//! cache), the cache page, danmaku. Nothing here writes to Trakt (a watched
//! episode goes through the same event → reviewed diff as a local file),
//! and nothing secret goes to the web view.
//!
//! The rules (owner 2026-11-27 and 2026-11-28), enforced here, in
//! `anime_bt::control` and in `crate::plays`:
//! * one app at a time (`crate::single`);
//! * while Trakt is written to, the whole app is locked: every command here
//!   that starts a play, switches BT or danmaku, deletes from the cache,
//!   binds a source or a danmaku match holds the media admission (`admit!`,
//!   the write session's own lock) for as long as it does anything outside
//!   the database, so no write session can start in the middle of it and
//!   none of it starts while one runs (H08). The danmaku loader takes it too
//!   before it writes a file or touches the player;
//! * BT is used only when the owner switched it on (default off) and pressed
//!   play on one release; searching never downloads anything (H01);
//! * upload is capped at 100 KiB/s for everything together, where it is
//!   written to the network (H03, R2-H12);
//! * when the episode stops the torrent leaves the session at once, and the
//!   play is recorded once (H02, H06);
//! * a release is bound to an episode only after its torrent and the file
//!   for that episode were checked (H11);
//! * nothing in the cache is used while it holds a link of any kind (H04);
//!   cached files belong to their torrent and file, not to a link, and are
//!   never removed while anything plays from them (H07).

use crate::commands::{db, err, idle};
use crate::embed::ViewRect;
use crate::plays::{self, Active, Cause, Key, Starting, Taken};
use crate::state::{AppState, NowPlaying, NowSnapshot, S_MPV};
use anime_bt::{Engine, Meta, Permit, Source, TorrentFile};
use anime_core::danmaku::{self, ass::Style, site, DanmakuSource, MatchQuery, SourceStatus};
use anime_core::db::{is_busy, Db};
use anime_core::gate;
use anime_core::journal::PlayKind;
use anime_core::media::{self, BtItem, BtState, DanmakuRow, NewBtItem, PlaySource};
use anime_core::parse::Ep;
use anime_core::player::{self, PlayRequest, Progress, Session};
use anime_core::sources::{self, feeds, rss, score::ScoringTable, SourceList};
use anime_core::store;
use anyhow::{bail, Context};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::State;

type R<T> = Result<T, String>;

/// The media admission, held to the end of the command (H08): refused while
/// a write session runs, and no session starts until it is dropped.
macro_rules! admit {
    ($db:expr) => {
        gate::admit_media(&$db, ADMISSION_WAIT).map_err(err)?
    };
}

/// How long a media command waits for another one to finish.
const ADMISSION_WAIT: Duration = Duration::from_secs(5);
/// How long a magnet may take to find its metadata.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(90);
/// Search feeds are asked again after this long.
const SEARCH_TTL_MINUTES: i64 = 30;

static PLAY_SEQ: AtomicU64 = AtomicU64::new(1);

// ------------------------------------------------------------ settings

#[derive(Serialize)]
pub struct MediaSettings {
    bt_enabled: bool,
    auto_source: bool,
    /// the search feeds the user added (their keys never)
    source_feeds: Vec<FeedView>,
    danmaku_enabled: bool,
    danmaku_source: SourceStatus,
    /// the device token's first characters (`ydt_xxxx`), never the token
    device_token: Option<String>,
    /// the site saved now: the shown token is this site's
    site_base: String,
    /// the scoring table as saved (or the default), pretty JSON
    scoring: String,
    scoring_is_default: bool,
    danmaku_style: Style,
    cache_dir: String,
    cache_bytes: u64,
    upload_limit_bps: u32,
    bt_running: bool,
}

/// A search feed as 設定 shows it.
#[derive(Serialize)]
pub struct FeedView {
    #[serde(flatten)]
    feed: feeds::Feed,
    has_key: bool,
}

fn scoring_of(db: &Db) -> anyhow::Result<ScoringTable> {
    Ok(ScoringTable::load(db.setting(media::S_SOURCE_SCORING)?.as_deref()))
}

fn style_of(db: &Db) -> anyhow::Result<Style> {
    Ok(db.setting(media::S_DANMAKU_STYLE)?.and_then(|s| serde_json::from_str::<Style>(&s).ok()).unwrap_or_default().clamped())
}

#[tauri::command(async)]
pub fn media_settings(state: State<AppState>) -> R<MediaSettings> {
    let db = db!(state);
    let saved = db.setting(media::S_SOURCE_SCORING).map_err(err)?;
    let table = ScoringTable::load(saved.as_deref());
    let base = site::base_or_default(db.setting(site::S_SITE_BASE).map_err(err)?.as_deref());
    // the token of this site only (R3-10)
    let token = state.secrets.get(&site::token_key(&base)).map_err(err)?;
    Ok(MediaSettings {
        bt_enabled: media::bt_enabled(&db).map_err(err)?,
        auto_source: media::auto_source(&db).map_err(err)?,
        source_feeds: feeds::Feeds::load(&db, state.secrets.as_ref()).map_err(err)?.iter().map(|(f, k)| FeedView { feed: f.clone(), has_key: k.is_some() }).collect(),
        danmaku_enabled: media::danmaku_enabled(&db).map_err(err)?,
        danmaku_source: state.danmaku(&db).map_err(err)?.status(),
        device_token: token.as_deref().map(site::token_hint),
        site_base: base,
        scoring: serde_json::to_string_pretty(&table).map_err(|e| e.to_string())?,
        scoring_is_default: saved.is_none(),
        danmaku_style: style_of(&db).map_err(err)?,
        cache_dir: state.cache_root.to_string_lossy().to_string(),
        cache_bytes: media::dir_size(&state.cache_root),
        upload_limit_bps: anime_bt::APP_UPLOAD_LIMIT,
        bt_running: state.bt.running().is_some(),
    })
}

/// BT / automatic source choice / danmaku on or off. BT: the switch is saved
/// and applied in one step by the BT controller (H01); off takes each
/// playing torrent out (its stats read first), revokes every permit, closes
/// the engine and ends every BT play through the one end path (H06).
#[tauri::command(async)]
pub fn set_media_flag(state: State<AppState>, key: String, on: bool) -> R<MediaSettings> {
    let db = db!(state);
    let adm = admit!(db);
    idle!(db);
    if key == media::S_BT_ENABLED {
        state.bt.switch(on, || media::set_flag(&db, &key, on), || plays::stop_bt_seeding(&state)).map_err(err)?;
        if !on {
            plays::end_bt_plays(&state);
        }
    } else {
        media::set_flag(&db, &key, on).map_err(err)?;
    }
    if key == media::S_DANMAKU_ENABLED {
        apply_danmaku_switches(&state);
    }
    drop((db, adm));
    media_settings(state)
}

/// 設定 → 彈幕, one 儲存: the website base and the device token the
/// website issued, saved together. The token is bound to the base saved
/// with it (the one typed next to it), never to the one saved before. It is
/// kept in Windows Credential Manager, never in SQLite, never shown again,
/// and only for that site (its scheme, host and port, R3-10): another base
/// gets its own token, and a local test server takes only a test token (fix
/// 4). An empty base is the website (yohaneowo.com); an empty token keeps
/// what that site already has.
#[tauri::command(async)]
pub fn save_danmaku_site(state: State<AppState>, base: String, token: String) -> R<MediaSettings> {
    let db = db!(state);
    idle!(db);
    save_site(&state, &db, &base, &token)?;
    drop(db);
    media_settings(state)
}

/// [`save_danmaku_site`]: the base is checked, then the token checked and
/// kept for that base, and only then the base saved (a token refused saves
/// nothing). Under the credentials lock (phase 3c fix 2, H1): the token and
/// its new set id go in together, and no member request takes its snapshot
/// in between.
pub fn save_site(st: &AppState, db: &Db, base: &str, token: &str) -> R<()> {
    let _g = st.credentials();
    save_site_locked(st, db, base, token)
}

/// [`save_site`] for a caller already holding the credentials lock (the
/// member login, which binds the token in the same breath).
pub fn save_site_locked(st: &AppState, db: &Db, base: &str, token: &str) -> R<()> {
    let b = base.trim().trim_end_matches('/');
    if !b.is_empty() && site::base_or_default(Some(b)) != b {
        return Err("網址要是 https://…（本機測試可以用 http://127.0.0.1:…，要另外貼 ydtest_ 開頭的測試用 token）".into());
    }
    let to = if b.is_empty() { site::DEFAULT_BASE } else { b };
    site::validate_token(to, token).map_err(err)?;
    // phase 3d (§7.5): a new token, or another site, is another identity —
    // the theater's plays of the one before end, in this same hold
    let before = site::base_or_default(db.setting(site::S_SITE_BASE).map_err(err)?.as_deref());
    if !token.trim().is_empty() || before != to {
        crate::theater::retire_locked(st);
    }
    if !token.trim().is_empty() {
        site::store_token(st.secrets.as_ref(), to, token).map_err(err)?;
        // fix 1 (H3): a token saved anew gets a new id; whatever /me confirmed before was another token's.
        // fix 2 (H1): the binding of the old token goes too; a custom admin waits for the next login
        crate::member_cmds::on_token_saved(db, to).map_err(err)?;
    }
    if b.is_empty() {
        db.delete_setting(site::S_SITE_BASE).map_err(err)
    } else {
        db.set_setting(site::S_SITE_BASE, b).map_err(err)
    }
}

/// 移除 token: the token of the site saved now (the one 設定 shows it bound to).
#[tauri::command(async)]
pub fn remove_device_token(state: State<AppState>) -> R<MediaSettings> {
    let db = db!(state);
    idle!(db);
    let base = site::base_or_default(db.setting(site::S_SITE_BASE).map_err(err)?.as_deref());
    let revoked = {
        let _g = state.credentials();
        // a browser login's token is revoked on the site too, as 登出 does
        let token = crate::member_cmds::browser_token(&state, &db, &base).map_err(err)?;
        // phase 3d (§7.5): the token goes — the theater's plays of its member end
        crate::theater::retire_locked(&state);
        site::store_token(state.secrets.as_ref(), &base, "").map_err(err)?;
        // fix 1 (H1, H3): the binding and the identity went with the token; member mode is logged out too
        crate::member_cmds::on_token_removed(&db, &base).map_err(err)?;
        token
    };
    if let Some(token) = revoked {
        crate::member_cmds::revoke_later(&state, base, token);
    }
    drop(db);
    media_settings(state)
}

/// The scoring table the owner edited (empty = back to the default).
#[tauri::command(async)]
pub fn set_scoring(state: State<AppState>, json: String) -> R<()> {
    let db = db!(state);
    idle!(db);
    if json.trim().is_empty() {
        return db.delete_setting(media::S_SOURCE_SCORING).map_err(err);
    }
    let t = ScoringTable::from_json(&json).map_err(err)?;
    db.set_setting(media::S_SOURCE_SCORING, &serde_json::to_string(&t).map_err(|e| e.to_string())?).map_err(err)
}

/// 設定 → BT 與選源 → 加入來源. The key, if there is one, goes to Windows
/// Credential Manager and is never read back to the window.
#[tauri::command(async)]
pub fn add_source_feed(state: State<AppState>, name: String, kind: feeds::Kind, url: String, key: String) -> R<MediaSettings> {
    let db = db!(state);
    idle!(db);
    feeds::add(&db, state.secrets.as_ref(), &name, kind, &url, &key).map_err(err)?;
    drop(db);
    media_settings(state)
}

/// 移除來源: its key goes with it. Releases already in the cache stay.
#[tauri::command(async)]
pub fn remove_source_feed(state: State<AppState>, id: String) -> R<MediaSettings> {
    let db = db!(state);
    idle!(db);
    feeds::remove(&db, state.secrets.as_ref(), &id).map_err(err)?;
    drop(db);
    media_settings(state)
}

/// 設定 → 彈幕 → 儲存 (phase 3 OSC: the danmaku of what plays now are
/// rendered again with it and loaded in place of the old ones, so the
/// player is touched: under the admission like every danmaku command).
#[tauri::command(async)]
pub fn set_danmaku_style(state: State<AppState>, style: Style) -> R<Style> {
    let db = db!(state);
    let _adm = admit!(db);
    idle!(db);
    apply_style(&state, &db, style).map_err(err)
}

/// Save the danmaku style — the one setting 設定 → 彈幕 and the bar's 彈幕設定
/// share — and, when the video playing now has matched danmaku, render its
/// ASS file again with it (from the comments kept, nothing is asked of the
/// proxy) and load that in place of the old track; the bar is told. Callers
/// hold the media admission.
pub fn apply_style(st: &AppState, db: &Db, style: Style) -> anyhow::Result<Style> {
    let s = style.clamped();
    db.set_setting(media::S_DANMAKU_STYLE, &serde_json::to_string(&s)?)?;
    let now = st.now.lock().unwrap().clone();
    if let Some(n) = now {
        if let Some(row) = n.media_key.as_deref().and_then(|k| media::danmaku(db, k).ok().flatten()) {
            if row.state == media::DanmakuState::Matched {
                let (src, q) = query_for(st, db, &row, n.bangumi_episode)?;
                let p = danmaku::prepare(db, src.as_ref(), &q, &s, &st.danmaku_dir())?;
                show_playing(st, db, &p)?;
            }
        }
        crate::osc::push_state(st, n.id);
    }
    Ok(s)
}

/// The bar's 彈幕設定 (phase 3 OSC): one value of the style changed —
/// `opacity`, `font_size`, `scroll_secs` or `area` — saved and applied like
/// 設定's own 儲存 ([`apply_style`]), under the admission.
pub fn set_style_value_of(st: &AppState, key: &str, value: &str) -> anyhow::Result<Style> {
    let db = st.db()?;
    let _adm = gate::admit_media(&db, ADMISSION_WAIT)?;
    let mut s = style_of(&db)?;
    let v: f64 = value.trim().parse().with_context(|| format!("不是數字：{value}"))?;
    match key {
        "opacity" => s.opacity = v,
        "font_size" => s.font_size = v.round().max(0.0) as u32,
        "scroll_secs" => s.scroll_secs = v,
        "area" => s.area = v,
        _ => bail!("不認得的彈幕設定：{key}"),
    }
    apply_style(st, &db, s)
}

// ------------------------------------------------------------ 選源

/// Search the user's feeds for one episode. Reads the feeds only (titles,
/// links); nothing is downloaded. Cached for 30 minutes. The answer names
/// the episode it was made for: the work page shows it only for that one
/// (H11).
#[tauri::command(async)]
pub fn find_sources(state: State<AppState>, work_id: i64, episode: Option<u32>, refresh: bool) -> R<SourceList> {
    let db = db!(state);
    let w = store::work(&db, work_id).map_err(err)?;
    let key = format!("{}{work_id}", feeds::CACHE_PREFIX);
    // what an older version's built-in sites found (review M1)
    let _ = db.cache_delete_prefix(feeds::OLD_CACHE_PREFIX);
    let cached = db
        .cache_get(&key)
        .map_err(err)?
        .filter(|(_, at)| chrono::DateTime::parse_from_rfc3339(at).is_ok_and(|t| chrono::Utc::now().signed_duration_since(t).num_minutes() < SEARCH_TTL_MINUTES));
    let (releases, notes): (Vec<rss::Release>, Vec<sources::SearchNote>) = match cached.filter(|_| !refresh).and_then(|(v, _)| serde_json::from_str(&v).ok()) {
        Some(x) => x,
        None => {
            let feeds = feeds::Feeds::load(&db, state.secrets.as_ref()).map_err(err)?;
            let x = sources::search_all(state.http.as_ref(), &feeds, &w);
            if x.1.iter().any(|n| n.error.is_none()) {
                let _ = feeds.keep_found(&db, &key, &serde_json::to_string(&x).map_err(|e| e.to_string())?);
            }
            x
        }
    };
    let table = scoring_of(&db).map_err(err)?;
    Ok(sources::build(&w, episode, releases, &table, media::auto_source(&db).map_err(err)?, notes))
}

// ------------------------------------------------------------ playing

#[derive(Serialize, Clone)]
pub struct PlayStarted {
    /// the local file (0 for BT and the cache)
    file_id: i64,
    /// the cache item (0 for a local file)
    item_id: i64,
    resume_from: Option<f64>,
    /// "file", "bt" (streamed while downloading) or "cache" (the finished file)
    source: &'static str,
    file_name: String,
    /// fix 5: it already played; nothing new started
    already: bool,
    /// fix 5: its mpv window was brought to the front
    raised: bool,
}

#[cfg(test)]
impl PlayStarted {
    pub fn source(&self) -> &'static str {
        self.source
    }
    pub fn already(&self) -> bool {
        self.already
    }
    pub fn raised(&self) -> bool {
        self.raised
    }
    pub fn item_id(&self) -> i64 {
        self.item_id
    }
}

/// What 播放 says when its last play of this is still ending (fix 5).
pub const STILL_ENDING: &str = "這一集的上一次播放還在收尾（正在存最後的進度），請過幾秒再按播放";

/// Start a play of `key` (fix 5): `Err` with what to answer when one of it
/// already plays — nothing new starts, its mpv window comes to the front.
fn start_play(st: &AppState, key: Key) -> Result<Starting<'_>, anyhow::Result<PlayStarted>> {
    st.plays.start(key).map_err(|t| match t {
        Taken::Playing(a) => Ok(PlayStarted {
            file_id: a.file_id.unwrap_or(0),
            item_id: a.item_id.unwrap_or(0),
            resume_from: None,
            source: match a.kind {
                PlayKind::File => "file",
                PlayKind::Bt => "bt",
                PlayKind::Cache => "cache",
                PlayKind::Theater => "theater",
            },
            file_name: String::new(),
            already: true,
            raised: a.raise(st),
        }),
        Taken::Busy => Err(anyhow::anyhow!(STILL_ENDING)),
        Taken::Updating => Err(anyhow::anyhow!(crate::updates::INSTALLING)),
    })
}

/// The cache item a release already is for this episode, if any (the same
/// row [`media::upsert_bt_item`] would give).
fn item_of_release(db: &Db, work_id: i64, episode: u32, release: &rss::Release) -> anyhow::Result<Option<i64>> {
    media::bt_item_id_for_release(db, &release.torrent, Some(work_id), Some(episode))
}

fn mpv_path(db: &Db) -> anyhow::Result<PathBuf> {
    player::find_mpv(db.setting(S_MPV)?.as_deref()).context("找不到 mpv.exe：請到設定頁指定 mpv 的位置（或把 mpv 加到 PATH）")
}

fn work_name(db: &Db, work_id: Option<i64>) -> Option<String> {
    work_id.and_then(|w| store::work(db, w).ok()).map(|w| if w.name_cn.is_empty() { w.name } else { w.name_cn })
}

fn title_of(db: &Db, item: &BtItem) -> String {
    match (work_name(db, item.work_id), item.episode) {
        (Some(n), Some(e)) => format!("{n} 第 {e} 集"),
        (Some(n), None) => n,
        _ => item.title.clone(),
    }
}

fn base_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

/// H11: a release (or the file chosen in it) whose own number says another
/// episode is never played as this one; the owner picks it from that
/// episode's list instead.
pub fn episode_mismatch(title: &str, episode: u32) -> Option<String> {
    match anime_core::parse::parse(title).ep {
        Ep::One(n) if n != episode => Some(format!("這個發佈是第 {n} 集，不是第 {episode} 集：不播放（不會記到錯的集數）。請到第 {n} 集找來源")),
        Ep::Range(a, b) if !(a..=b).contains(&episode) => Some(format!("這個合集是第 {a}～{b} 集，沒有第 {episode} 集：不播放")),
        _ => None,
    }
}

fn check_video_episode(path: &str, want: u32) -> anyhow::Result<()> {
    let name = base_name(path);
    if let Some(got) = anime_core::library::episode_of(name) {
        if want != got {
            bail!("這個影片是第 {got} 集，不是第 {want} 集：不播放（不會記到錯的集數）");
        }
    } else if let Some(why) = episode_mismatch(&danmaku::match_name(name), want) {
        bail!(why);
    }
    Ok(())
}

/// Which file of the torrent is the episode: the only video, or the video
/// whose name says this episode. A single video whose name says another
/// episode is not this one (H11).
fn pick_file(files: &[TorrentFile], episode: Option<u32>) -> anyhow::Result<TorrentFile> {
    let videos: Vec<&TorrentFile> = files.iter().filter(|f| anime_core::library::is_video(Path::new(&f.path))).collect();
    let name_ep = |f: &TorrentFile| anime_core::library::episode_of(base_name(&f.path));
    match videos.as_slice() {
        [] => bail!("這個種子裡沒有影片檔"),
        [one] => {
            if let Some(want) = episode {
                check_video_episode(&one.path, want)?;
            }
            Ok((*one).clone())
        }
        many => {
            let hits: Vec<&&TorrentFile> = many.iter().filter(|f| episode.is_some() && name_ep(f) == episode).collect();
            match hits.as_slice() {
                [one] => Ok((**one).clone()),
                _ => bail!("這個種子有 {} 個影片檔，認不出哪個是這一集：請選單集的版本", many.len()),
            }
        }
    }
}

/// A torrent kept from an earlier play (next to its folder), else the link.
fn torrent_source(st: &AppState, db: &Db, info_hash: Option<&str>, link: &str) -> anyhow::Result<Source> {
    let cache_root = st.cache_root.as_path();
    if let Some(saved) = info_hash.and_then(|h| media::saved_torrent_path(cache_root, h)) {
        if anime_core::fs_safe::check_tree(cache_root).is_ok() {
            if let Ok(b) = std::fs::read(&saved) {
                if rss::looks_like_torrent(&b) {
                    return Ok(Source::Torrent(b));
                }
            }
        }
    }
    if link.starts_with("magnet:?") {
        return Ok(Source::Magnet(link.to_string()));
    }
    Ok(match rss::download_torrent(&feeds::Feeds::load(db, st.secrets.as_ref())?, link)? {
        rss::Fetched::Torrent(b) => Source::Torrent(b),
        rss::Fetched::Magnet(m) => Source::Magnet(m),
    })
}

/// The owner pressed play on one release (from 選源) for one episode.
#[tauri::command(async)]
pub fn bt_play(state: State<AppState>, work_id: i64, episode: u32, release: rss::Release) -> R<PlayStarted> {
    let db = db!(state);
    let _adm = admit!(db);
    idle!(db);
    play_release(&state, &db, work_id, episode, &release).map_err(err)
}

/// [`bt_play`] under its admission. The release is checked, its torrent
/// read and the file for the episode chosen before anything is bound (H11):
/// a release that turns out not to have the episode changes nothing.
pub fn play_release(st: &AppState, db: &Db, work_id: i64, episode: u32, release: &rss::Release) -> anyhow::Result<PlayStarted> {
    if let Some(why) = episode_mismatch(&release.title, episode) {
        bail!(why);
    }
    // only a link a feed gave: a magnet, or one on the site of a feed saved now
    if !rss::link_ok(&feeds::Feeds::load(db, st.secrets.as_ref())?, &release.torrent) {
        bail!("這個連結不是 magnet，也不在你加的來源的網站上：不播放");
    }
    // fix 5: one play of a source at a time (pressed again: its window to the front)
    let starting = match item_of_release(db, work_id, episode, release)? {
        Some(id) => match start_play(st, Key::Item(id)) {
            Ok(s) => Some(s),
            Err(r) => return r,
        },
        None => None,
    };
    let mpv = mpv_path(db)?;
    // the switch as stored now, read inside the BT controller (H01)
    let permit = st.bt.admit(|| media::bt_enabled(db))?;
    let hint = release.info_hash.clone().or_else(|| rss::info_hash_of(&release.torrent)).filter(|h| media::is_info_hash(h));
    let src = torrent_source(st, db, hint.as_deref(), &release.torrent)?;
    // reading the file list is cut off if BT is switched off meanwhile
    let meta = permit.engine().inspect(&src, &[], INSPECT_TIMEOUT)?;
    if hint.as_deref().is_some_and(|h| !h.eq_ignore_ascii_case(&meta.info_hash)) {
        bail!("下載到的種子和列表上的不是同一個，不播放");
    }
    let file = pick_file(&meta.files, Some(episode))?;
    // checked: now the release is this episode's item, with this file
    let item = db.immediate(|| {
        let parsed = serde_json::to_value(anime_core::parse::parse(&release.title)).unwrap_or_default();
        let new = NewBtItem {
            work_id: Some(work_id),
            episode: Some(episode),
            site: release.site.clone(),
            title: release.title.clone(),
            parsed,
            source_url: release.torrent.clone(),
            info_hash: Some(meta.info_hash.clone()),
        };
        let it = media::upsert_bt_item(db, &st.cache_root, &new)?;
        let dir = media::item_dir(&st.cache_root, Some(&meta.info_hash));
        media::set_bt_file(db, it.id, &meta.info_hash, &dir, file.index, &file.path, file.len)?;
        media::bt_item(db, it.id)
    })?;
    let _starting = match starting {
        Some(s) => s,
        None => match start_play(st, Key::Item(item.id)) {
            Ok(s) => s,
            Err(r) => return r,
        },
    };
    start_bt(st, db, mpv, permit, item, meta, file)
}

/// Play a cached item: the finished file straight from disk (BT not needed,
/// nothing is shared); an unfinished one resumes over BT (only if BT is on).
#[tauri::command(async)]
pub fn cache_play(state: State<AppState>, item_id: i64) -> R<PlayStarted> {
    let db = db!(state);
    let _adm = admit!(db);
    idle!(db);
    play_cache_item(&state, &db, item_id).map_err(err)
}

/// [`cache_play`] under its admission (so no deletion comes in between).
pub fn play_cache_item(st: &AppState, db: &Db, item_id: i64) -> anyhow::Result<PlayStarted> {
    // fix 5: one play of a source at a time (pressed again: its window to the front)
    let _starting = match start_play(st, Key::Item(item_id)) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let item = media::bt_item(db, item_id)?;
    // H11: what is stored is this episode's file
    if let (Some(ep), Some(name)) = (item.episode, item.file_name.as_deref()) {
        check_video_episode(name, ep)?;
    }
    let mpv = mpv_path(db)?;
    if let Some(path) = finished_file(&st.cache_root, &item) {
        return play_cached(st, db, mpv, item, path);
    }
    let permit = st.bt.admit(|| media::bt_enabled(db)).map_err(|e| e.context("這一集還沒下載完，要開 BT 才能繼續"))?;
    let hash = item.info_hash.clone().filter(|h| media::is_info_hash(h)).context("這個快取項目還沒有種子資料，請從「找來源」重新播放")?;
    let src = torrent_source(st, db, Some(&hash), &item.source_url)?;
    let meta = permit.engine().inspect(&src, &[], INSPECT_TIMEOUT)?;
    if !hash.eq_ignore_ascii_case(&meta.info_hash) {
        bail!("下載到的種子和快取記的不是同一個，不播放");
    }
    let file = meta.files.iter().find(|f| Some(f.index) == item.file_index && Some(&f.path) == item.file_name.as_ref()).cloned().context("種子裡的檔案和快取記的不一樣，不播放")?;
    start_bt(st, db, mpv, permit, item, meta, file)
}

/// The item's file when it is completely on disk, inside the cache (H04).
pub(crate) fn finished_file(cache_root: &Path, item: &BtItem) -> Option<PathBuf> {
    // cached_file checks the entire cache tree. Only finished items need that walk.
    if !item.complete() {
        return None;
    }
    let p = media::cached_file(cache_root, item).ok()?;
    let md = std::fs::symlink_metadata(&p).ok()?;
    (md.is_file() && Some(md.len()) == item.file_len).then_some(p)
}

#[test]
fn finished_file_requires_completion_and_rechecks_the_file() -> anyhow::Result<()> {
    let cache = tempfile::tempdir()?;
    let root = cache.path();
    let dir = root.join("torrent");
    std::fs::create_dir(&dir)?;
    let path = dir.join("video.mkv");
    std::fs::write(&path, b"ab")?;

    let db = Db::open_in_memory()?;
    db.conn.execute(
        "INSERT INTO bt_items(site, title, source_url, dir, state, added_at, updated_at, file_name, file_len, have_bytes)
         VALUES ('site', 'title', 'url', ?1, 'stopped', 'now', 'now', 'video.mkv', 2, 2)",
        [dir.to_string_lossy().as_ref()],
    )?;
    let mut item = media::bt_item(&db, db.conn.last_insert_rowid())?;
    assert_eq!(finished_file(root, &item), None);
    item.state = BtState::Complete;
    item.have_bytes = 1;
    assert_eq!(finished_file(root, &item), None);
    item.have_bytes = 2;
    assert_eq!(finished_file(root, &item).as_ref(), Some(&path));

    std::fs::write(&path, b"a")?;
    assert_eq!(finished_file(root, &item), None);
    std::fs::remove_file(&path)?;
    assert_eq!(finished_file(root, &item), None);
    Ok(())
}

/// What 播放 says when the torrent of the new play is still in the BT
/// session after everything else was ended (phase 3a fix 1, H1).
pub const TORRENT_STILL_THERE: &str = "這個種子還在 BT session 裡（另一個播放還在用它，或上一個播放的種子沒有離開），這次不播放";

fn play_request(st: &AppState, mpv: PathBuf, file: PathBuf, url: Option<String>, start: Option<f64>, title: &str) -> PlayRequest {
    PlayRequest { mpv, file, url, start, title: title.to_owned(), extra_args: vec![], contain: true, wid: st.embed.wid(), config_dir: crate::osc::config_dir() }
}

/// Under admission, take the validated item's lease before switching.
/// Remove the old torrent before adding this one. Otherwise the engine
/// could reuse another episode's file selection and invalidate the new
/// URL when that play ends. The seeding guard stops a failed start.
fn start_bt(st: &AppState, db: &Db, mpv: PathBuf, permit: Permit<Engine>, item: BtItem, meta: Meta, file: TorrentFile) -> anyhow::Result<PlayStarted> {
    let dir = PathBuf::from(&item.dir);
    anime_core::fs_safe::inside(&st.cache_root, &dir)?;
    anime_core::fs_safe::check_tree(&st.cache_root)?;
    anime_core::fs_safe::make_dirs(&dir)?;
    let _ = media::save_torrent(&st.cache_root, &meta.info_hash, &meta.torrent_bytes);
    let token = media::bt_begin_play(db, &item, PlaySource::Bt)?;
    let cancel = |e: anyhow::Error| {
        let _ = media::bt_cancel_play(db, &token);
        e
    };
    // phase 3a: one video area — whatever else plays ends first, before this
    // torrent is added (H1: it may be the one the other play streams from)
    switch_away(st, Key::Item(item.id)).map_err(cancel)?;
    // and its torrent is seen to be out of the session (without a host the
    // other play goes on: then this one is refused rather than given a
    // torrent whose file selection is another episode's)
    if permit.engine().find(&meta.info_hash).is_some() {
        return Err(cancel(anyhow::anyhow!(TORRENT_STILL_THERE)));
    }
    let tid = st.bt.step(&permit, |e| e.add(&meta, &dir, file.index, &[])).map_err(cancel)?;
    // from here on the torrent stops when this guard goes, whatever happens
    let guard = st.bt.seeding_guard(&permit, tid);
    let url = permit.engine().stream_url(tid, file.index).map_err(cancel)?;
    let start = player::resume_position(item.position_sec, item.duration_sec, item.percent);
    let title = title_of(db, &item);
    // the player ends with the app, a crash included (R3-07)
    let req = play_request(st, mpv, PathBuf::new(), Some(url), start, &title);
    let session = st.spawn_player(&req).map_err(cancel)?;
    // Leave the previous state and error intact until startup succeeds.
    let started = if session.player.contained() {
        media::set_bt_state(db, item.id, BtState::Running, None)
    } else {
        Err(anyhow::anyhow!("播放器沒有放進 job object（不會跟著 app 一起結束），這次不播放"))
    };
    if let Err(e) = started {
        // the lease goes only once no process of it is left (R3-07); else at the next start
        return Err(if session.player.close(Duration::ZERO) { cancel(e) } else { e });
    }
    let id = next_play_id();
    let mut a = Active::new(id, token, PlayKind::Bt, session.pipe.clone()).with_seeding(guard).with_player(session.player.clone());
    a.item_id = Some(item.id);
    a.work_id = item.work_id;
    a.episode = item.episode;
    let active = st.plays.add(a);
    begin_now(st, id, &title, "bt", &session.pipe, item.work_id, item.episode);
    let file_name = base_name(&file.path).to_string();
    let engine = permit.engine().clone();
    start_danmaku(
        st.clone(),
        id,
        DanmakuInput::Bt { engine: engine.clone(), torrent: tid, file: file.index, name: file_name.clone(), size: file.len, item_id: item.id },
        bangumi_episode(db, item.work_id, item.episode),
    );
    let s = st.clone();
    std::thread::spawn(move || follow_bt(s, active, session, engine, tid));
    Ok(PlayStarted { file_id: 0, item_id: item.id, resume_from: start, source: "bt", file_name, already: false, raised: false })
}

fn play_cached(st: &AppState, db: &Db, mpv: PathBuf, item: BtItem, path: PathBuf) -> anyhow::Result<PlayStarted> {
    // the lease: only on the item just read and checked (H07)
    let token = media::bt_begin_play(db, &item, PlaySource::Cache)?;
    let start = player::resume_position(item.position_sec, item.duration_sec, item.percent);
    let title = title_of(db, &item);
    // the player ends with the app, a crash included: never a player on a cached file without its lease (R3-07)
    let req = play_request(st, mpv, path.clone(), None, start, &title);
    // phase 3a: one video area — whatever else plays ends first
    switch_away(st, Key::Item(item.id)).inspect_err(|_| {
        let _ = media::bt_cancel_play(db, &token);
    })?;
    let session = st.spawn_player(&req).inspect_err(|_| {
        let _ = media::bt_cancel_play(db, &token);
    })?;
    if !session.player.contained() {
        // the lease goes only once no process of it is left (R3-07); else at the next start
        if session.player.close(Duration::ZERO) {
            let _ = media::bt_cancel_play(db, &token);
        }
        bail!("播放器沒有放進 job object（不會跟著 app 一起結束），這次不播放");
    }
    let id = next_play_id();
    let mut a = Active::new(id, token, PlayKind::Cache, session.pipe.clone()).with_player(session.player.clone());
    a.item_id = Some(item.id);
    a.work_id = item.work_id;
    a.episode = item.episode;
    let active = st.plays.add(a);
    begin_now(st, id, &title, "cache", &session.pipe, item.work_id, item.episode);
    start_danmaku(st.clone(), id, DanmakuInput::Cached { path: path.clone(), item_id: item.id }, bangumi_episode(db, item.work_id, item.episode));
    let s = st.clone();
    std::thread::spawn(move || follow_play(s, active, session));
    let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    Ok(PlayStarted { file_id: 0, item_id: item.id, resume_from: start, source: "cache", file_name, already: false, raised: false })
}

/// A local file (the library), under the caller's admission.
pub fn play_local(st: &AppState, db: &Db, file_id: i64) -> anyhow::Result<PlayStarted> {
    // fix 5: one play of a file at a time (pressed again: its window to the front)
    let _starting = match start_play(st, Key::File(file_id)) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mpv = mpv_path(db)?;
    // what comes back is bound to this work, path and file (review 2H11)
    let play = store::begin_play(db, file_id)?;
    let file = play.file.clone();
    let title = match (work_name(db, play.work_id), file.episode) {
        (Some(n), Some(e)) => format!("{n} 第 {e} 集"),
        (Some(n), None) => n,
        _ => base_name(&file.path).to_string(),
    };
    let start = player::resume_position(file.position_sec, file.duration_sec, file.percent);
    // phase 3a: inside the app's window, and in the app's job object like every player (it has no window of its own to stay open in)
    let req = play_request(st, mpv, PathBuf::from(&file.path), None, start, &title);
    // one video area — whatever else plays ends first
    switch_away(st, Key::File(file_id)).inspect_err(|_| {
        let _ = store::end_play(db, &play.token, None);
    })?;
    let session = st.spawn_player(&req).inspect_err(|_| {
        // never started: the session row goes without recording anything
        let _ = store::end_play(db, &play.token, None);
    })?;
    let id = next_play_id();
    let mut a = Active::new(id, play.token, PlayKind::File, session.pipe.clone()).with_player(session.player.clone());
    a.file_id = Some(file_id);
    a.work_id = play.work_id;
    a.episode = file.episode;
    let active = st.plays.add(a);
    begin_now(st, id, &title, "file", &session.pipe, play.work_id, file.episode);
    start_danmaku(st.clone(), id, DanmakuInput::File(PathBuf::from(&file.path)), bangumi_episode(db, play.work_id, file.episode));
    let s = st.clone();
    std::thread::spawn(move || follow_play(s, active, session));
    Ok(PlayStarted { file_id, item_id: 0, resume_from: start, source: "file", file_name: base_name(&file.path).to_string(), already: false, raised: false })
}

/// Follow mpv until the started file is over, then end the play (one path
/// for every kind of play). What mpv reports is kept in memory on every
/// change and handed to the journal writer every few seconds: this thread
/// never waits for the disk (R3-02). The IPC connection may also break
/// while mpv still runs: a cache player is then closed — its whole job —
/// before its lease can go ([`plays::end`], R3-07).
pub fn follow_play(st: AppState, a: Arc<Active>, session: Session) {
    // phase 3 OSC: what the control bar asks for comes down the same
    // connection; checked and queued for this play's one worker (fix 1, H1)
    let (bar, result) = follow_messages(&st, &a, &session);
    // the play is over: the bar closes first (fix 2, review 2 H1: under the
    // queue's lock, so its worker cannot miss it), the play ends, and then
    // the worker is seen to be gone (its request in hand may be the switch
    // that waits for this very end, so not before)
    bar.close();
    if let Some(ev) = plays::end(&st, &a, Cause::Player(result)) {
        st.emit("playback-ended", ev);
    }
    bar.end(crate::osc::WORKER_END_WAIT);
}

fn follow_messages(st: &AppState, a: &Active, session: &Session) -> (crate::osc::Bar, anyhow::Result<Progress>) {
    let bar = crate::osc::Bar::new(st, a.id);
    let result = player::follow_messages(
        session,
        Duration::ZERO,
        |p| {
            a.sample(st, p);
            on_progress(st, a.id, p);
        },
        |m| {
            bar.on_message(m);
        },
    );
    (bar, result)
}

fn follow_bt(st: AppState, a: Arc<Active>, session: Session, engine: Arc<Engine>, tid: usize) {
    // download progress for the cache page (best effort, its own thread)
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let (poll_st, token) = (st.clone(), a.token.clone());
    let poller = std::thread::spawn(move || {
        while !d.load(Ordering::SeqCst) {
            if let (Some(s), Ok(db)) = (engine.stats(tid), poll_st.db()) {
                let _ = media::set_play_progress(&db, &token, s.have_bytes, s.uploaded_bytes);
            }
            for _ in 0..20 {
                if d.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });
    let (bar, result) = follow_messages(&st, &a, &session);
    // the bar closes first (fix 2, review 2 H1), its worker is seen gone last
    bar.close();
    // the started file is over: no more seeding, before anything else (H02),
    // then the player closed (its whole job, R3-07) and the final progress (R3-02)
    let _ = a.stop_seeding();
    done.store(true, Ordering::SeqCst);
    if let Some(ev) = plays::end(&st, &a, Cause::Player(result)) {
        st.emit("playback-ended", ev);
    }
    let _ = poller.join();
    bar.end(crate::osc::WORKER_END_WAIT);
}

// ------------------------------------------------------------ the cache page

#[derive(Serialize)]
pub struct CacheRow {
    item: BtItem,
    work_name: Option<String>,
    /// bytes on disk
    bytes: u64,
    /// playing or downloading right now
    running: bool,
    finished: bool,
}

// Episodes from one torrent can share a directory. Take one size reading per
// exact directory string for this list, then refresh it on the next request.
fn cache_dir_sizes() -> impl FnMut(&str) -> u64 {
    let mut sizes = BTreeMap::new();
    move |dir| *sizes.entry(dir.to_owned()).or_insert_with(|| media::dir_size(Path::new(dir)))
}

#[tauri::command(async)]
pub fn cache_list(state: State<AppState>) -> R<Vec<CacheRow>> {
    let db = db!(state);
    let playing: Vec<i64> = state.plays.all().iter().filter_map(|a| a.item_id).collect();
    cache_rows(&db, &state.cache_root, &playing).map_err(err)
}

fn cache_rows(db: &Db, root: &Path, playing: &[i64]) -> anyhow::Result<Vec<CacheRow>> {
    let mut out: Vec<CacheRow> = vec![];
    let mut dir_size = cache_dir_sizes();
    // Reuse the previous episode's lookup (including a missing name) without
    // keeping a second copy of every title for works that appear only once.
    let mut last_row = HashMap::<i64, usize>::new();
    for row in media::bt_display(root, media::bt_items(db)?) {
        let item = &row.item;
        let work_name = match item.work_id.and_then(|id| last_row.insert(id, out.len())) {
            Some(i) => out[i].work_name.clone(),
            None => work_name(db, item.work_id),
        };
        out.push(CacheRow { bytes: dir_size(&item.dir), running: playing.contains(&item.id), finished: row.finished(), work_name, item: row.item });
    }
    Ok(out)
}

/// Delete a cached episode. Under the media admission (H08): the item is
/// forgotten and what only it used is queued for removal in one
/// transaction, then removed; files another item still uses stay, and
/// nothing is deleted while anything plays from them (H07).
#[tauri::command(async)]
pub fn cache_delete(state: State<AppState>, item_id: i64) -> R<media::CacheDeletion> {
    let db = db!(state);
    let _adm = admit!(db);
    idle!(db);
    // plays that ended while a send ran hold no lease any more
    plays::apply_pending(&state);
    anime_core::fs_safe::make_dirs(&state.cache_root).map_err(err)?;
    media::delete_cache_item(&db, &state.cache_root, item_id).map_err(err)
}

// ------------------------------------------------------------ danmaku

pub enum DanmakuInput {
    File(PathBuf),
    /// the finished file of a cached item: its key is also the item's
    /// (`bt_items.media_key`), which the work page and the shelf read
    Cached {
        path: PathBuf,
        item_id: i64,
    },
    Bt {
        engine: Arc<Engine>,
        torrent: usize,
        file: usize,
        name: String,
        size: u64,
        item_id: i64,
    },
    /// phase 3d: a 放映廳 video — no file here to hash (§7.3.6): matched by
    /// its name and the work's Bangumi episode; kept as `theater-<item>:<size>`.
    /// Review H2: asked through the play's own source (its snapshot's site
    /// and token, only while it is current), never the site saved now
    /// review 2 H2: `hash` is the member's and the item's ([`crate::theater::danmaku_hash_of`])
    Theater {
        name: String,
        hash: String,
        size: u64,
        src: Arc<dyn danmaku::DanmakuSource>,
    },
}

/// The source and the match request for a video known by its row (review 2
/// H2): a theater video — only while this member's play of it is current,
/// with that play's own snapshot, name, size and episode (never what the
/// row kept); any other video — the site saved now and what its row kept
/// (`bangumi_episode`: the episode to ask with, if known).
fn query_for(st: &AppState, db: &Db, row: &DanmakuRow, bangumi_episode: Option<(u64, u32)>) -> anyhow::Result<(Arc<dyn danmaku::DanmakuSource>, MatchQuery)> {
    if is_theater_key(&row.media_key) {
        let p = crate::theater::danmaku_play_for(st, &row.media_key)?;
        // review 2 L2: the play's title (`<作品> 第 N 集`), not a file name: sent as it is
        let q = MatchQuery { file_name: p.name, file_hash: p.hash, file_size: p.size, duration: 0, bangumi_episode: self::bangumi_episode(db, p.work_id, p.episode) };
        return Ok((p.src, q));
    }
    Ok((Arc::new(st.danmaku(db)?), stored_query(row, bangumi_episode)))
}

fn is_theater_key(media_key: &str) -> bool {
    media_key.starts_with("theater-")
}

pub fn begin_now(st: &AppState, id: u64, title: &str, source: &'static str, pipe: &str, work_id: Option<i64>, episode: Option<u32>) {
    let mut g = st.now.lock().unwrap();
    **g = Some(NowPlaying {
        id,
        title: title.to_string(),
        source,
        pipe: pipe.to_string(),
        media_key: None,
        danmaku: "loading".into(),
        danmaku_note: None,
        danmaku_loaded: false,
        ass: None,
        delay: 0.0,
        offset: 0.0,
        shift: 0.0,
        enabled: true,
        shown: 0,
        bangumi_episode: None,
        work_id,
        episode,
        paused: false,
        position: None,
        duration: None,
        fullscreen: st.embed.is_fullscreen(),
    });
}

/// The record of play `id` is cleared, if it is the record: the version of
/// that clearing is returned (phase 3b, review H3) and the `playback-ended`
/// event carries it, so the page knows every snapshot older than this end
/// is stale. If another play's record is in place (3b fix 1, H6: B began
/// before A's end got here) nothing is cleared and `None` is returned — the
/// end then carries no version at all, never the next play's: a version
/// in an end event is always one at which the record was `None`.
pub fn end_now(st: &AppState, id: u64) -> Option<u64> {
    let mut g = st.now.lock().unwrap();
    if !g.as_ref().is_some_and(|n| n.id == id) {
        return None;
    }
    **g = None;
    let version = g.version();
    // Keep the reset ordered with begin_now, which reads the window state.
    if st.embed.set_fullscreen(false) {
        st.emit("player-fullscreen", false);
    }
    Some(version)
}

/// Phase 3a: what mpv reports while play `id` runs, for the 正在播放 page
/// (paused, position), and mpv's `fullscreen` property: the app's window
/// follows it (mpv's own full screen cannot cover anything when embedded).
fn on_progress(st: &AppState, id: u64, p: &Progress) {
    st.with_now(id, |n| {
        n.paused = p.paused;
        n.position = p.position;
        n.duration = p.duration;
        if let Some(fs) = p.fullscreen {
            n.fullscreen = fs;
            if st.embed.set_fullscreen(fs) {
                st.emit("player-fullscreen", fs);
            }
        }
    });
}

/// Phase 3a: one video area. Before a play of `key` starts, every other
/// play ends: its mpv is asked to quit, the thread following it ends it
/// like any other end (its last progress recorded, its torrent out of the
/// session), and this waits for that; one that does not end in time is
/// ended here. Fails only if a player could not be closed at all.
pub(crate) fn switch_away(st: &AppState, key: Key) -> anyhow::Result<()> {
    switch_away_while(st, key, &|| true).map(|_| ())
}

/// [`switch_away`] for a start that can be called off (phase 3d, review
/// H1: a 放映廳 play whose identity changed): `go` is asked before each
/// other play is closed; false — nothing more is closed, `Ok(false)`.
pub(crate) fn switch_away_while(st: &AppState, key: Key, go: &dyn Fn() -> bool) -> anyhow::Result<bool> {
    // no host (it could not be made, or a test without a window): every
    // player has a window of its own, as before, and nothing ends
    if !st.embed.attached() {
        return Ok(go());
    }
    for a in st.plays.all().into_iter().filter(|a| a.key() != Some(key)) {
        if !go() {
            return Ok(false);
        }
        let _ = a.stop_seeding();
        if !a.close_player(plays::CLOSE_WAIT) {
            bail!("上一個播放的播放器關不掉，這次不播放");
        }
        if !a.wait_finished(Duration::from_secs(10)) {
            if let Some(ev) = plays::end_with(st, &a, Cause::Switched) {
                st.emit("playback-ended", ev);
            }
        }
    }
    Ok(go())
}

/// Phase 3a: the page says where its video area is (CSS pixels of the web
/// view; `None` = no video area on the page): the player's host window is
/// placed there, or hidden. `seq` numbers the page's requests (they run as
/// separate commands): an older one never undoes a newer one.
#[tauri::command(async)]
pub fn player_view(state: State<AppState>, rect: Option<ViewRect>, seq: u64) -> R<bool> {
    Ok(state.embed.set_view(rect, seq))
}

/// Phase 3a: 停止播放 — mpv is asked to quit; the play then ends the way it
/// does when mpv is closed (its last progress recorded, its torrent out of
/// the session). Nothing is written here, so nothing to refuse while Trakt
/// is written to (the end waits in the journal as it always did). Returns
/// whether anything played.
#[tauri::command(async)]
pub fn player_stop(state: State<AppState>) -> R<bool> {
    Ok(player_stop_of(&state))
}

/// [`player_stop`].
pub fn player_stop_of(st: &AppState) -> bool {
    let plays = st.plays.all();
    for a in &plays {
        a.quit();
    }
    !plays.is_empty()
}

/// Phase 3a: the page's full-screen button. While something plays, mpv's
/// own `fullscreen` property is set (and the app's window follows it, like
/// for mpv's OSC button and `f`); the window is switched here as well, so
/// it happens at once.
#[tauri::command(async)]
pub fn player_fullscreen(state: State<AppState>, on: bool) -> R<bool> {
    Ok(player_fullscreen_of(&state, on))
}

/// [`player_fullscreen`].
pub fn player_fullscreen_of(st: &AppState, on: bool) -> bool {
    fullscreen_with(st, on, |pipe| {
        let _ = player::ipc_command(pipe, serde_json::json!(["set_property", "fullscreen", on]), Duration::from_millis(500));
    })
}

fn fullscreen_with(st: &AppState, on: bool, send: impl FnOnce(&str)) -> bool {
    let current = st.now.lock().unwrap().as_ref().map(|n| (n.id, n.pipe.clone()));
    if let Some((id, pipe)) = current {
        send(&pipe);
        // IPC can outlive this play. Only its own window may follow the reply.
        st.with_now(id, |n| {
            n.fullscreen = on;
            if st.embed.set_fullscreen(on) {
                st.emit("player-fullscreen", on);
            }
        });
    }
    st.embed.is_fullscreen()
}

pub fn next_play_id() -> u64 {
    PLAY_SEQ.fetch_add(1, Ordering::SeqCst)
}

fn still_playing(st: &AppState, id: u64) -> bool {
    st.now.lock().unwrap().as_ref().is_some_and(|n| n.id == id)
}

/// The media admission for background work of play `id`: waits while a
/// write session runs (the play started before it) or another media command
/// holds it; `None` once the play is over.
fn admission_for(st: &AppState, id: u64) -> Option<gate::MediaAdmission> {
    for _ in 0..7200 {
        if !still_playing(st, id) {
            return None;
        }
        match st.db().and_then(|db| gate::admit_media(&db, Duration::from_secs(1))) {
            Ok(a) => return Some(a),
            Err(e) if is_busy(&e) => std::thread::sleep(Duration::from_secs(1)),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    None
}

/// The Bangumi subject id of the work and the episode number, when both
/// are known (never guessed): asked of the danmaku proxy with the file.
pub fn bangumi_episode(db: &Db, work_id: Option<i64>, episode: Option<u32>) -> Option<(u64, u32)> {
    let bgm = store::work(db, work_id?).ok()?.bgm_id.filter(|b| *b > 0)?;
    Some((bgm as u64, episode?))
}

/// In the background, once mpv runs: hash the video (first 16 MiB), ask the
/// website's proxy for its danmaku (network only), then — under the media
/// admission — write the ASS file and load it into mpv as the secondary
/// subtitle, only while both danmaku switches are on (M04).
pub fn start_danmaku(st: AppState, id: u64, input: DanmakuInput, bangumi_episode: Option<(u64, u32)>) {
    std::thread::spawn(move || {
        let set = |f: &dyn Fn(&mut NowPlaying)| st.with_now(id, |n| f(n));
        set(&|n| n.bangumi_episode = bangumi_episode);
        let r = (|| -> anyhow::Result<Option<danmaku::Prepared>> {
            let db = st.db()?;
            let src: Arc<dyn danmaku::DanmakuSource> = match &input {
                DanmakuInput::Theater { src, .. } => src.clone(),
                _ => Arc::new(st.danmaku(&db)?),
            };
            if let SourceStatus::NotConfigured { reason } = src.status() {
                set(&|n| {
                    n.danmaku = "unconfigured".into();
                    n.danmaku_note = Some(reason.clone());
                });
                return Ok(None);
            }
            let file = |p: &Path| -> anyhow::Result<(String, u64, String)> {
                let path = p.to_string_lossy().to_string();
                let size = std::fs::metadata(p)?.len();
                let hash = match media::cached_media_key(&db, &path)?.and_then(|k| k.split(':').next().map(String::from)) {
                    Some(h) => h,
                    None => {
                        let (h, _) = danmaku::hash_file(p)?;
                        let _ = media::save_media_key(&db, &path, &media::media_key(&h, size));
                        h
                    }
                };
                Ok((hash, size, p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()))
            };
            let (hash, size, name) = match &input {
                DanmakuInput::File(p) => file(p)?,
                DanmakuInput::Cached { path, item_id } => {
                    let (h, size, name) = file(path)?;
                    // the item's own key too: the work page and the shelf read it there
                    let _ = media::set_bt_media_key(&db, *item_id, &media::media_key(&h, size));
                    (h, size, name)
                }
                DanmakuInput::Bt { engine, torrent, file, name, size, item_id } => {
                    let h = engine.danmaku_hash(*torrent, *file, Duration::from_secs(300))?;
                    let _ = media::set_bt_media_key(&db, *item_id, &media::media_key(&h, *size));
                    (h, *size, name.clone())
                }
                // not an MD5: the proxy is sent no fileHash (site.rs)
                DanmakuInput::Theater { name, hash, size, .. } => (hash.clone(), *size, name.clone()),
            };
            // review 2 L2: a 放映廳 play's name is its title, not a file name (no folder or
            // extension to take off: `Dr.STONE 第 5 集` stays whole)
            let file_name = if matches!(input, DanmakuInput::Theater { .. }) { name } else { danmaku::match_name(&name) };
            let q = MatchQuery { file_name, file_hash: hash, file_size: size, duration: 0, bangumi_episode };
            danmaku::prepare(&db, src.as_ref(), &q, &style_of(&db)?, &st.danmaku_dir()).map(Some)
        })();
        match r {
            Ok(None) => {}
            Ok(Some(p)) => {
                // the file changes only under the admission (H08)
                let Some(adm) = admission_for(&st, id) else { return };
                let written = danmaku::write_ass(&p);
                set(&|n| {
                    n.media_key = Some(p.media_key.clone());
                    n.danmaku = p.state.as_str().into();
                    n.danmaku_note = p.note.clone();
                    n.enabled = p.enabled;
                    n.shown = p.shown;
                    n.delay = p.delay;
                    n.ass = written.as_ref().ok().and_then(|_| p.ass.clone());
                    if let Err(e) = &written {
                        n.danmaku_note = Some(err(anyhow::anyhow!("{e:#}")));
                    }
                    n.offset = p.offset;
                    n.shift = p.shift;
                });
                drop(adm);
                // the player: under its own admission, after mpv opened the file (R3-08)
                load_if_on(&st, id);
            }
            Err(e) if site::is_disabled(&e) => set(&|n| {
                n.danmaku = "unconfigured".into();
                n.danmaku_note = Some(e.to_string());
            }),
            Err(e) => set(&|n| {
                n.danmaku = "error".into();
                n.danmaku_note = Some(err(anyhow::anyhow!("{e:#}")));
            }),
        }
        st.emit("now-playing", ());
        // phase 3 OSC: the bar shows whether there are danmaku to switch
        crate::osc::push_state(&st, id);
    });
}

/// Review M04: danmaku are added to mpv only while the global switch (read
/// now) and the video's own switch are both on, and only if play `id` still
/// plays; the switch commands use the same lock. A switch-off during the
/// download or the conversion means they are never added at all.
///
/// Review R3-08: every caller runs this in the background (the loader, a
/// switch turned on, a candidate picked), and the player is changed only
/// under the media admission taken here, after mpv has opened the file: a
/// Trakt write session that started meanwhile is waited for, and everything
/// is checked again under the admission before anything reaches mpv.
pub fn load_if_on(st: &AppState, id: u64) {
    let pipe = match st.now.lock().unwrap().as_ref() {
        Some(n) if n.id == id && !n.danmaku_loaded && n.ass.is_some() => n.pipe.clone(),
        _ => return,
    };
    // the stream may take a while to open (not under any lock or admission)
    if player::wait_loaded(&pipe, Duration::from_secs(90)).is_err() {
        return;
    }
    // now the admission (a write session may have started while mpv opened
    // the file: waited for; the play is over: nothing)
    let Some(_adm) = admission_for(st, id) else { return };
    let global = st.db().ok().and_then(|db| media::danmaku_enabled(&db).ok()).unwrap_or(false);
    let (ass, delay) = {
        let g = st.now.lock().unwrap();
        let Some(n) = g.as_ref().filter(|n| n.id == id && !n.danmaku_loaded && global && n.enabled) else { return };
        let Some(ass) = n.ass.clone() else { return };
        (ass, n.delay)
    };
    let result = player::danmaku_load_ready(&pipe, &ass, delay, true);
    st.with_now(id, |n| match result {
        Ok(_) => n.danmaku_loaded = true,
        Err(e) => n.danmaku_note = Some(err(e)),
    });
    // phase 3 OSC: the bar shows them as loaded
    crate::osc::push_state(st, id);
}

/// After a switch changed: hide or show what is loaded, or load what is
/// ready (under the now-playing lock, like the loader).
fn apply_danmaku_switches(st: &AppState) {
    let global = st.db().ok().and_then(|db| media::danmaku_enabled(&db).ok()).unwrap_or(false);
    let load = {
        let g = st.now.lock().unwrap();
        match g.as_ref() {
            Some(n) if n.danmaku_loaded => {
                let _ = player::danmaku_set_visible(&n.pipe, global && n.enabled);
                None
            }
            Some(n) if global && n.enabled && n.ass.is_some() => Some(n.id),
            _ => None,
        }
    };
    if let Some(id) = load {
        let s = st.clone();
        std::thread::spawn(move || load_if_on(&s, id));
    }
    // phase 3 OSC: the bar shows the switch (the lock is let go first: the push takes it)
    let id = st.now.lock().unwrap().as_ref().map(|n| n.id);
    if let Some(id) = id {
        crate::osc::push_state(st, id);
    }
}

/// What plays now, with the version it was read at (phase 3b, review H3:
/// the page applies snapshots in version order, not in the order it asked).
#[tauri::command(async)]
pub fn now_playing(state: State<AppState>) -> R<NowSnapshot> {
    Ok(state.now.lock().unwrap().snapshot())
}

#[tauri::command(async)]
pub fn danmaku_status(state: State<AppState>) -> R<SourceStatus> {
    let db = db!(state);
    Ok(state.danmaku(&db).map_err(err)?.status())
}

/// Review 3 M5: the answer to a danmaku control whose play is no longer the one shown.
pub const CONTROL_PLAY_GONE: &str = "按下時的那次播放已經結束，這次沒有套用";

/// The owner's time offset for what plays now (seconds; positive = later).
/// Review 3 M5: for play `id`, the one the page showed when it was pressed
/// (a 放映廳 play: at `theater_gen` too); written to that play's own key.
#[tauri::command(async)]
pub fn danmaku_set_offset(state: State<AppState>, id: u64, theater_gen: Option<u64>, offset: f64) -> R<NowSnapshot> {
    danmaku_set_offset_of(&state, id, theater_gen, offset)
}

pub fn danmaku_set_offset_of(state: &AppState, id: u64, theater_gen: Option<u64>, offset: f64) -> R<NowSnapshot> {
    let db = db!(state);
    let _adm = admit!(db);
    idle!(db);
    // review 3 M5: approved once the admission is held
    crate::theater::approve_control(state, id, theater_gen).map_err(err)?;
    let mut g = state.now.lock().unwrap();
    let n = g.as_mut().filter(|n| n.id == id).ok_or(CONTROL_PLAY_GONE)?;
    let key = n.media_key.clone().ok_or("這個影片還沒有彈幕資料")?;
    let o = media::set_danmaku_offset(&db, &key, offset).map_err(err)?;
    n.offset = o;
    n.delay = player::danmaku_delay(n.shift, o);
    if n.danmaku_loaded {
        player::danmaku_set_delay(&n.pipe, n.delay).map_err(err)?;
    }
    // the answer is the snapshot after the change, under the same lock (H3)
    Ok(g.snapshot())
}

/// The bar's danmaku switch and the `d` key (phase 3 OSC): the video's own
/// switch flipped, under the admission like the page's switch
/// ([`danmaku_set_enabled`]); only for play `id`, which must still play.
pub fn danmaku_toggle_of(st: &AppState, id: u64) -> anyhow::Result<()> {
    let db = st.db()?;
    let _adm = gate::admit_media(&db, ADMISSION_WAIT)?;
    {
        let mut g = st.now.lock().unwrap();
        let n = g.as_mut().filter(|n| n.id == id).context("這次播放已經結束")?;
        let key = n.media_key.clone().context("這部影片還沒有彈幕資料")?;
        let on = !n.enabled;
        media::set_danmaku_enabled(&db, &key, on)?;
        n.enabled = on;
    }
    apply_danmaku_switches(st);
    st.emit("now-playing", ());
    Ok(())
}

/// Danmaku on/off for what plays now (remembered for this video).
/// Review 3 M5: for play `id` (and a 放映廳 play's `theater_gen`), as
/// [`danmaku_set_offset`].
#[tauri::command(async)]
pub fn danmaku_set_enabled(state: State<AppState>, id: u64, theater_gen: Option<u64>, on: bool) -> R<NowSnapshot> {
    danmaku_set_enabled_of(&state, id, theater_gen, on)
}

pub fn danmaku_set_enabled_of(state: &AppState, id: u64, theater_gen: Option<u64>, on: bool) -> R<NowSnapshot> {
    let db = db!(state);
    let _adm = admit!(db);
    idle!(db);
    crate::theater::approve_control(state, id, theater_gen).map_err(err)?;
    {
        let mut g = state.now.lock().unwrap();
        let n = g.as_mut().filter(|n| n.id == id).ok_or(CONTROL_PLAY_GONE)?;
        let key = n.media_key.clone().ok_or("這個影片還沒有彈幕資料")?;
        media::set_danmaku_enabled(&db, &key, on).map_err(err)?;
        n.enabled = on;
    }
    apply_danmaku_switches(state);
    // the snapshot as it is now (H3: the page orders it by version, like any other)
    let s = state.now.lock().unwrap().snapshot();
    if s.now.is_none() {
        return Err("沒有正在播放的影片".into());
    }
    Ok(s)
}

/// The owner picked one of the candidates (state 「待確認」). If that video
/// plays now, its danmaku load at once (both switches permitting).
#[tauri::command(async)]
pub fn danmaku_pick(state: State<AppState>, media_key: String, episode_id: String) -> R<Option<DanmakuRow>> {
    let db = db!(state);
    danmaku_pick_of(&state, &db, &media_key, &episode_id)
}

pub fn danmaku_pick_of(state: &AppState, db: &Db, media_key: &str, episode_id: &str) -> R<Option<DanmakuRow>> {
    let _adm = admit!(db);
    idle!(db);

    // review 2 H2: a theater video's candidate is picked only by the member
    // whose play of it is current — checked before anything is changed
    if is_theater_key(media_key) {
        crate::theater::danmaku_play_for(state, media_key).map_err(|e| e.to_string())?;
    }
    danmaku::pick(db, media_key, episode_id).map_err(err)?;
    if state.now.lock().unwrap().as_ref().is_some_and(|n| n.media_key.as_deref() == Some(media_key)) {
        let row = media::danmaku(db, media_key).map_err(err)?.ok_or("沒有彈幕資料")?;
        // matched already (picked): the proxy is not asked again
        let (src, q) = query_for(state, db, &row, None).map_err(err)?;
        let p = danmaku::prepare(db, src.as_ref(), &q, &style_of(db).map_err(err)?, &state.danmaku_dir()).map_err(err)?;
        show_playing(state, db, &p).map_err(err)?;
    }
    media::danmaku(db, media_key).map_err(err)
}

/// The match request for a video known by its row (its key is the hash and the size).
fn stored_query(row: &DanmakuRow, bangumi_episode: Option<(u64, u32)>) -> MatchQuery {
    let (hash, size) = row.media_key.split_once(':').map(|(h, s)| (h.to_string(), s.parse().unwrap_or(0))).unwrap_or_default();
    MatchQuery { file_name: row.file_name.clone(), file_hash: hash, file_size: size, duration: 0, bangumi_episode }
}

/// What [`danmaku::prepare`] found for the video that plays now (if it still
/// plays): the panel says so, and matched danmaku load at once (both
/// switches permitting). Callers hold the media admission.
fn show_playing(state: &AppState, db: &Db, p: &danmaku::Prepared) -> anyhow::Result<()> {
    let Some(n) = state.now.lock().unwrap().clone().filter(|n| n.media_key.as_deref() == Some(p.media_key.as_str())) else { return Ok(()) };
    let row = media::danmaku(db, &p.media_key)?;
    danmaku::write_ass(p)?;
    state.with_now(n.id, |x| {
        x.danmaku = p.state.as_str().into();
        x.danmaku_note = p.note.clone();
        x.enabled = p.enabled;
        x.delay = p.delay;
        x.shown = p.shown;
        if let Some(r) = &row {
            x.shift = r.shift_sec;
            x.offset = r.offset_sec;
        }
        if p.ass.is_some() {
            x.danmaku_loaded = false;
            x.ass = p.ass.clone();
        } else {
            // no match any more: what mpv shows is hidden, nothing loads
            if x.danmaku_loaded {
                let _ = player::danmaku_set_visible(&x.pipe, false);
            }
            x.danmaku_loaded = false;
            x.ass = None;
        }
    });
    if p.ass.is_some() {
        let s = state.clone();
        std::thread::spawn(move || load_if_on(&s, n.id));
    }
    state.emit("now-playing", ());
    crate::osc::push_state(state, n.id);
    Ok(())
}

/// 「重新比對」 (owner 2026-11-29): ask the website's proxy now for one
/// video, whatever 「沒有」 or 「待確認」 is kept (`danmaku::Ask::Now`). Held
/// under the media admission like every danmaku command, so it is refused
/// while Trakt is written to and no write session starts during it. One
/// video counts once per 10 s (`danmaku::RecheckGate`). It asks with the
/// work's Bangumi id and the episode: the work page's episode (when its
/// work has an id), else what the playing video was asked with, else what
/// the last request carried. A recheck that fails keeps what was there.
#[tauri::command(async)]
pub fn danmaku_recheck(state: State<AppState>, media_key: String, work_id: Option<i64>, episode: Option<u32>) -> R<Option<DanmakuRow>> {
    let db = db!(state);
    danmaku_recheck_of(&state, &db, &media_key, work_id, episode)
}

pub fn danmaku_recheck_of(state: &AppState, db: &Db, media_key: &str, work_id: Option<i64>, episode: Option<u32>) -> R<Option<DanmakuRow>> {
    let _adm = admit!(db);
    idle!(db);

    let row = media::danmaku(db, media_key).map_err(err)?.ok_or("這個影片還沒有彈幕資料（先播放一次）")?;
    let playing = state.now.lock().unwrap().as_ref().filter(|n| n.media_key.as_deref() == Some(media_key)).and_then(|n| n.bangumi_episode);
    let last = danmaku::last_sent(db, media_key).map_err(err)?.and_then(|s| Some((s.bangumi_id?, s.episode?)));
    let bgm = work_id.and_then(|w| bangumi_episode(db, Some(w), episode)).or(playing).or(last);
    // review 2 H2: a theater video — its current play's own source and request
    let (src, q) = query_for(state, db, &row, bgm).map_err(|e| e.to_string())?;
    if let SourceStatus::NotConfigured { reason } = src.status() {
        return Err(reason);
    }
    state.rechecks.take(media_key, std::time::Instant::now()).map_err(|s| format!("剛剛才重新比對過這個影片，{s} 秒後再試"))?;
    let p = danmaku::prepare_with(db, src.as_ref(), &q, &style_of(db).map_err(err)?, &state.danmaku_dir(), danmaku::Ask::Now).map_err(|e| {
        if site::is_disabled(&e) {
            e.to_string()
        } else {
            err(e)
        }
    })?;
    show_playing(state, db, &p).map_err(err)?;
    media::danmaku(db, media_key).map_err(err)
}

// ------------------------------------------------------------ per-episode view (work page, shelf)

#[derive(Serialize, Default)]
pub struct EpisodeMedia {
    /// BT items for this episode (downloading, stopped, finished)
    bt: Vec<BtView>,
    /// danmaku of this episode's local files or cached items, if matched before
    danmaku: Option<DanmakuView>,
}

#[derive(Serialize)]
pub struct BtView {
    id: i64,
    title: String,
    state: BtState,
    finished: bool,
    percent: Option<f64>,
    have_bytes: u64,
    file_len: Option<u64>,
}

#[derive(Serialize, Clone)]
pub struct DanmakuView {
    media_key: String,
    state: String,
    count: Option<u32>,
    enabled: bool,
    offset: f64,
    title: String,
    candidates: serde_json::Value,
}

fn danmaku_view(r: DanmakuRow) -> DanmakuView {
    DanmakuView {
        media_key: r.media_key,
        state: r.state.as_str().into(),
        count: r.comment_count,
        enabled: r.enabled,
        offset: r.offset_sec,
        title: [r.anime_title, r.episode_title].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "),
        candidates: r.candidates,
    }
}

#[derive(Serialize)]
pub struct WorkMedia {
    episodes: BTreeMap<u32, EpisodeMedia>,
    bt_enabled: bool,
    danmaku_source: SourceStatus,
}

#[tauri::command(async)]
pub fn work_media(state: State<AppState>, work_id: i64) -> R<WorkMedia> {
    let db = db!(state);
    work_media_of(&state, &db, work_id).map_err(err)
}

/// [`work_media`].
pub fn work_media_of(state: &AppState, db: &Db, work_id: i64) -> anyhow::Result<WorkMedia> {
    let mut episodes: BTreeMap<u32, EpisodeMedia> = BTreeMap::new();
    let items = media::bt_items_of_work(db, work_id)?.into_iter().filter(|it| it.episode.is_some());
    for row in media::bt_display(&state.cache_root, items) {
        let it = &row.item;
        let Some(ep) = it.episode else { continue };
        let e = episodes.entry(ep).or_default();
        if e.danmaku.is_none() {
            if let Some(k) = row.media_key(db)? {
                e.danmaku = media::danmaku(db, &k)?.map(danmaku_view);
            }
        }
        let pct = it.file_len.filter(|l| *l > 0).map(|l| (it.have_bytes as f64 / l as f64 * 100.0).min(100.0));
        e.bt.push(BtView { id: it.id, title: it.title.clone(), state: it.state, finished: row.finished(), percent: pct, have_bytes: it.have_bytes, file_len: it.file_len });
    }
    for (ep, path) in media::local_danmaku_paths_of_work(db, work_id)? {
        let e = episodes.entry(ep).or_default();
        let Some(path) = path else { continue };
        if e.danmaku.is_none() {
            if let Some(k) = media::cached_media_key(db, &path)? {
                e.danmaku = media::danmaku(db, &k)?.map(danmaku_view);
            }
        }
    }
    Ok(WorkMedia { episodes, bt_enabled: media::bt_enabled(db)?, danmaku_source: state.danmaku(db)?.status() })
}

#[derive(Serialize, Default)]
pub struct ShelfMedia {
    /// episodes with a finished download
    cached: usize,
    /// episodes with any BT item
    bt: usize,
    /// episodes with matched danmaku
    danmaku: usize,
}

#[tauri::command(async)]
pub fn shelf_media(state: State<AppState>) -> R<BTreeMap<i64, ShelfMedia>> {
    let db = db!(state);
    shelf_media_of(&state, &db).map_err(err)
}

/// [`shelf_media`].
pub fn shelf_media_of(state: &AppState, db: &Db) -> anyhow::Result<BTreeMap<i64, ShelfMedia>> {
    #[derive(Default)]
    struct Episode {
        bt: bool,
        cached: bool,
        danmaku: bool,
    }

    let mut seen: BTreeMap<(i64, u32), Episode> = BTreeMap::new();
    let items = media::shelf_bt_items(db)?;
    for (w, ep, matched) in items.incomplete {
        let e = seen.entry((w, ep)).or_default();
        e.bt = true;
        e.danmaku |= matched;
    }
    let items = items.complete.into_iter().filter(|it| it.work_id.is_some() && it.episode.is_some());
    for row in media::bt_display(&state.cache_root, items) {
        let it = &row.item;
        let (Some(w), Some(ep)) = (it.work_id, it.episode) else { continue };
        let e = seen.entry((w, ep)).or_default();
        e.bt = true;
        e.cached |= row.finished();
        e.danmaku |= row.media_key(db).ok().flatten().and_then(|k| media::danmaku(db, &k).ok().flatten()).is_some_and(|r| r.state == media::DanmakuState::Matched);
    }
    for episode in media::local_danmaku_episodes(db)? {
        seen.entry(episode).or_default().danmaku = true;
    }
    let mut out: BTreeMap<i64, ShelfMedia> = BTreeMap::new();
    for ((w, _), e) in seen {
        let s = out.entry(w).or_default();
        s.bt += e.bt as usize;
        s.cached += e.cached as usize;
        s.danmaku += e.danmaku as usize;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_list_reuses_names_by_work_only_within_one_request() -> anyhow::Result<()> {
        let db = Db::open_in_memory()?;
        let root = tempfile::tempdir()?;
        let dir = root.path().join("shared");
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join("video.mkv"), b"123")?;
        db.conn.execute_batch(
            "INSERT INTO works(id,uid,name,name_cn,added_at,updated_at) VALUES
             (1,'local:1','Same','Translated','n','n'), (2,'local:2','Same','','n','n'),
             (3,'local:3','Broken','','n','n');
             UPDATE works SET platform = CAST(X'FF' AS TEXT) WHERE id = 3;",
        )?;
        for (id, work, updated) in [(1, Some(1), "b"), (2, Some(2), "b"), (3, Some(1), "c"), (4, None, "a"), (5, Some(3), "a")] {
            db.conn.execute(
                "INSERT INTO bt_items(id,work_id,site,title,source_url,dir,state,added_at,updated_at,file_name,file_len,have_bytes)
                 VALUES(?1,?2,'feed','Release','url'||?1,?3,'complete','n',?4,'video.mkv',3,3)",
                (id, work, dir.to_str().unwrap(), updated),
            )?;
        }
        let rows = cache_rows(&db, root.path(), &[1])?;
        let names: Vec<_> = rows.iter().map(|r| (r.item.id, r.work_name.as_deref(), r.running)).collect();
        assert_eq!(names, [(3, Some("Translated"), false), (2, Some("Same"), false), (1, Some("Translated"), true), (5, None, false), (4, None, false)]);
        assert!(rows.iter().all(|r| r.bytes == 3 && r.finished));

        db.conn.execute("UPDATE works SET name_cn = 'New' WHERE id = 1", [])?;
        let next = cache_rows(&db, root.path(), &[])?;
        assert_eq!(next[0].work_name.as_deref(), Some("New"));
        assert_eq!(next[2].work_name.as_deref(), Some("New"));
        Ok(())
    }

    #[test]
    fn cache_list_reuses_sizes_only_for_the_same_directory_and_request() {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join("shared");
        let other = root.path().join("other");
        std::fs::create_dir(&shared).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(shared.join("ep1"), b"123").unwrap();
        std::fs::write(other.join("ep1"), b"12").unwrap();

        let mut size = cache_dir_sizes();
        assert_eq!(size(shared.to_str().unwrap()), 3);
        std::fs::write(shared.join("ep2"), b"4567").unwrap();
        assert_eq!(size(other.to_str().unwrap()), 2);
        assert_eq!(size(root.path().join("missing").to_str().unwrap()), 0);
        assert_eq!(size(shared.to_str().unwrap()), 3);
        assert_eq!(size(shared.join(".").to_str().unwrap()), 7);

        let mut next = cache_dir_sizes();
        assert_eq!(next(shared.to_str().unwrap()), 7);
    }

    fn f(index: usize, path: &str) -> TorrentFile {
        TorrentFile { index, path: path.into(), len: 1 }
    }

    #[test]
    fn rejected_token_does_not_retire_the_current_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        let token = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
        save_site(&st, &db, site::DEFAULT_BASE, token).unwrap();
        let generation = st.theater.gen();
        begin_now(&st, 1, "A", "theater", "", None, None);
        assert!(save_site(&st, &db, site::DEFAULT_BASE, "ydt_short").is_err());
        assert_eq!(st.theater.gen(), generation);
        assert!(still_playing(&st, 1));
        assert_eq!(st.secrets.get(&site::token_key(site::DEFAULT_BASE)).unwrap().as_deref(), Some(token));
    }

    #[test]
    fn late_fullscreen_reports_do_not_change_the_window_or_emit_events() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let (tx, rx) = std::sync::mpsc::channel();
        st.set_events(move |name, value| {
            if name == "player-fullscreen" {
                tx.send(value).unwrap();
            }
        });
        begin_now(&st, 1, "A", "file", "pipe-A", None, None);
        assert!(!fullscreen_with(&st, true, |pipe| {
            assert_eq!(pipe, "pipe-A");
            begin_now(&st, 2, "B", "file", "", None, None);
        }));
        assert!(!st.now.lock().unwrap().as_ref().unwrap().fullscreen);
        let mut p = Progress::default();
        p.fullscreen = Some(true);
        on_progress(&st, 1, &p);
        assert!(!st.embed.is_fullscreen());
        assert!(rx.try_recv().is_err());
        on_progress(&st, 2, &p);
        assert!(st.embed.is_fullscreen());
        assert_eq!(rx.try_recv().unwrap(), true);
        assert!(st.now.lock().unwrap().as_ref().unwrap().fullscreen);
    }

    #[test]
    fn a_source_setup_error_finishes_loading_and_notifies_the_page() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        db.conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES (?1, CAST(X'FF' AS TEXT))", [site::S_SITE_BASE]).unwrap();
        assert!(st.danmaku(&db).is_err());
        let (tx, rx) = std::sync::mpsc::channel();
        st.set_events(move |name, _| {
            if name == "now-playing" {
                tx.send(()).unwrap();
            }
        });
        begin_now(&st, 1, "A", "file", "", None, None);
        start_danmaku(st.clone(), 1, DanmakuInput::File(PathBuf::new()), None);
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let now = st.now.lock().unwrap().snapshot().now.unwrap();
        assert_eq!(now.danmaku, "error");
        assert!(now.danmaku_note.is_some());
    }

    #[test]
    fn shelf_bt_keeps_non_null_bindings_and_propagates_invalid_episodes() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        db.conn
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO bt_items(work_id, episode, site, title, source_url, dir, state, added_at, updated_at) VALUES
                 (NULL, 1, 'feed', 'A', 'a', 'dir', 'complete', 'n', 'n'),
                 (42, NULL, 'feed', 'B', 'b', 'dir', 'new', 'n', 'n'),
                 (43, 2, 'feed', 'C', 'c', 'dir', 'stopped', 'n', 'n');
                 PRAGMA foreign_keys = ON;",
            )
            .unwrap();
        let tx = db.conn.unchecked_transaction().unwrap();
        let shelf = shelf_media_of(&st, &db).unwrap();
        assert_eq!(shelf.len(), 1);
        assert_eq!(shelf[&43].bt, 1);
        tx.execute("UPDATE bt_items SET episode = 'bad' WHERE work_id = 43", []).unwrap();
        assert!(shelf_media_of(&st, &db).is_err());
    }

    #[test]
    fn shelf_bt_badges_merge_releases_with_checked_files_and_local_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        let w = test_work(&db);
        let (_, legacy) = crate::testkit::cached(&st, &db, w, 1, crate::testkit::HASH_A);
        let (missing, path) = crate::testkit::cached(&st, &db, w, 2, crate::testkit::HASH_A);
        std::fs::remove_file(path).unwrap();
        media::save_media_key(&db, &legacy.to_string_lossy(), "match").unwrap();
        media::set_bt_media_key(&db, missing, "match").unwrap();
        for (ep, url, key) in [(1, "a", "pending"), (3, "b", "match"), (3, "c", "missing"), (4, "d", "bad"), (5, "e", "pending"), (6, "f", "missing")] {
            let item = test_item(&st, &db, w, ep, url);
            media::set_bt_media_key(&db, item.id, key).unwrap();
        }
        for (key, state) in [("match", media::DanmakuState::Matched), ("bad", media::DanmakuState::Matched), ("pending", media::DanmakuState::Confirm)] {
            media::save_danmaku_match(&db, key, "video", "site", state, None, &serde_json::json!([]), None).unwrap();
        }
        media::set_danmaku_enabled(&db, "match", false).unwrap();
        db.conn.execute_batch("UPDATE danmaku SET offset_sec = 'bad' WHERE media_key = 'bad'; UPDATE danmaku SET candidates_json = '{' WHERE media_key = 'match'").unwrap();
        let counts = || {
            let shelf = shelf_media_of(&st, &db).unwrap();
            let s = &shelf[&w];
            (s.bt, s.cached, s.danmaku)
        };
        assert_eq!(counts(), (6, 1, 3));
        db.conn.execute("UPDATE media_keys SET mtime = '0'", []).unwrap();
        assert_eq!(counts(), (6, 1, 2));

        let folder = store::add_folder(&db, "show", Some(w)).unwrap();
        for (name, ep) in [("overlap", 3), ("local", 4), ("alternate", 4)] {
            let file = tmp.path().join(name);
            std::fs::write(&file, b"A").unwrap();
            let path = file.to_string_lossy();
            store::upsert_file(&db, folder, &path, 1, Some(ep), &serde_json::json!({})).unwrap();
            media::save_media_key(&db, &path, "match").unwrap();
        }
        assert_eq!(counts(), (6, 1, 3));
    }

    fn test_work(db: &Db) -> i64 {
        store::upsert_work(db, &store::NewWork { bgm_id: Some(7), name: "A".into(), eps: Some(12), ..Default::default() }).unwrap()
    }

    fn test_item(st: &AppState, db: &Db, work: i64, ep: u32, link: &str) -> BtItem {
        let new = NewBtItem {
            work_id: Some(work),
            episode: Some(ep),
            title: "A".into(),
            site: "feed".into(),
            parsed: serde_json::json!({}),
            source_url: link.into(),
            info_hash: rss::info_hash_of(link),
        };
        media::upsert_bt_item(db, &st.cache_root, &new).unwrap()
    }

    #[test]
    fn cached_range_is_checked_before_playback() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        let item = test_item(&st, &db, test_work(&db), 8, "a");
        media::set_bt_file(&db, item.id, "02767050e0be2fd4db9a2ad6c12416ac806ed6ed", Path::new(&item.dir), 0, "Show [01-06].mkv", 10).unwrap();
        let error = play_cache_item(&st, &db, item.id).err().unwrap();
        assert!(error.to_string().contains("沒有第 8 集"), "{error:#}");
    }

    #[test]
    fn shelf_counts_distinct_episodes_and_keeps_local_matches_separate() {
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        let w = test_work(&db);
        for (ep, url) in [(1, "a"), (1, "b"), (2, "c")] {
            test_item(&st, &db, w, ep, url);
        }
        let file = tmp.path().join("03.mkv");
        std::fs::write(&file, b"A").unwrap();
        let folder = store::add_folder(&db, &tmp.path().to_string_lossy(), Some(w)).unwrap();
        store::upsert_file(&db, folder, &file.to_string_lossy(), 1, Some(3), &serde_json::json!({})).unwrap();
        media::save_media_key(&db, &file.to_string_lossy(), "a:1").unwrap();
        media::save_danmaku_match(&db, "a:1", "A", "site", media::DanmakuState::Matched, Some(("3", "A", "", 0.0)), &serde_json::json!([]), None).unwrap();
        let shelf = shelf_media_of(&st, &db).unwrap();
        assert_eq!((shelf[&w].bt, shelf[&w].cached, shelf[&w].danmaku), (2, 0, 1));
    }

    #[test]
    fn failed_bt_start_keeps_the_previous_state_and_releases_the_lease() {
        let tmp = tempfile::tempdir().unwrap();
        let st = AppState::with(tmp.path().to_owned(), crate::testkit::offline, Arc::new(anime_core::secrets::MemoryStore::default())).unwrap();
        st.set_spawner(|_| bail!("mpv startup failed"));
        let db = st.db().unwrap();
        db.set_setting(S_MPV, &std::env::current_exe().unwrap().to_string_lossy()).unwrap();
        media::set_flag(&db, media::S_BT_ENABLED, true).unwrap();
        let name = "[G] A - 03 [1080p].mkv";
        let src = tmp.path().join("src");
        let bytes = crate::testkit::made_up_torrent(&src, name, &[("", 300 * 1024)]);
        let hash = librqbit::torrent_from_bytes(&bytes).unwrap().info_hash.as_string();
        media::save_torrent(&st.cache_root, &hash, &bytes).unwrap();
        let item = test_item(&st, &db, test_work(&db), 3, &format!("magnet:?xt=urn:btih:{hash}"));
        let dir = Path::new(&item.dir);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::copy(src.join(name), dir.join(name)).unwrap();
        media::set_bt_file(&db, item.id, &hash, dir, 0, name, 300 * 1024).unwrap();
        media::set_bt_state(&db, item.id, BtState::Error, Some("previous")).unwrap();
        let _adm = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
        let failure = play_cache_item(&st, &db, item.id).err().unwrap();
        assert_eq!(failure.to_string(), "mpv startup failed");
        let row = media::bt_item(&db, item.id).unwrap();
        assert_eq!((row.state, row.error.as_deref()), (BtState::Error, Some("previous")));
        assert_eq!(db.conn.query_row("SELECT COUNT(*) FROM bt_plays", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn the_episode_file_of_a_torrent() {
        // one video (and extras): that one
        let one = vec![f(0, "Show/[G] Show - 05 [1080p].mkv"), f(1, "Show/readme.txt")];
        assert_eq!(pick_file(&one, Some(5)).unwrap().index, 0);
        // a batch: the file whose name says the episode
        let batch = vec![f(0, "S/[G] S - 04 [1080p].mkv"), f(1, "S/[G] S - 05 [1080p].mkv"), f(2, "S/[G] S - 06 [1080p].mkv")];
        assert_eq!(pick_file(&batch, Some(5)).unwrap().index, 1);
        assert!(pick_file(&batch, Some(9)).is_err(), "not there: ask for a single-episode release");
        assert!(pick_file(&batch, None).is_err());
        assert!(pick_file(&[f(0, "a.txt")], Some(1)).is_err(), "no video");
    }

    /// H11: a release whose own number says another episode, a batch
    /// without the episode, or a single video named for another episode is
    /// never played as this one.
    #[test]
    fn h11_a_release_of_another_episode_is_not_played_as_this_one() {
        assert!(episode_mismatch("[LoliHouse] Show - 07 [WebRip 1080p HEVC-10bit AAC]", 8).is_some());
        assert!(episode_mismatch("[LoliHouse] Show - 08 [WebRip 1080p HEVC-10bit AAC]", 8).is_none());
        assert!(episode_mismatch("[G] Show [01-12][1080p]", 8).is_none(), "a batch with the episode");
        assert!(episode_mismatch("[G] Show [01-06][1080p]", 8).is_some(), "a batch without it");
        assert!(episode_mismatch("[G] Show [1080p]", 8).is_none(), "no number: the file decides");
        let one = vec![f(0, "Show/[G] Show - 07 [1080p].mkv")];
        assert!(pick_file(&one, Some(8)).is_err(), "the only video is episode 7");
        assert_eq!(pick_file(&one, Some(7)).unwrap().index, 0);
        let unnamed = vec![f(0, "Show/video.mkv")];
        let range = vec![f(0, "Show/Show [01-06].mkv")];
        assert!(pick_file(&range, Some(8)).is_err());
        assert!(pick_file(&range, Some(6)).is_ok());
        assert_eq!(pick_file(&unnamed, Some(8)).unwrap().index, 0, "a name without a number is taken");
    }
}
