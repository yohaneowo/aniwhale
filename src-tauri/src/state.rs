use anime_bt::{Bt, Engine, EngineConfig};
use anime_core::danmaku::site::{self, SiteProxy};
use anime_core::db::{self as anime_db, Db};
use anime_core::http::{Http, UreqHttp};
use anime_core::journal::{Applied, Journal, Writer};
use anime_core::secrets::{CredentialManager, SecretStore};
use anime_core::tables::{self, Tables};
use anime_core::trakt::auth::LoginControl;
use anime_core::trakt::{self, Pacer, Trakt};
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// Credential Manager service name of the **normal data folder** for the
/// Trakt token and the website's device token. Fix 1 (review H2): no other
/// data folder ever uses it, see [`secret_service_for`].
pub const SECRET_SERVICE: &str = "anime-desktop";
/// ANIME_DESKTOP_SECRET_SERVICE (phase 3b): an explicit Credential Manager
/// service name, see [`secret_service_for`].
pub const SECRET_SERVICE_VAR: &str = "ANIME_DESKTOP_SECRET_SERVICE";

/// The Credential Manager service name of this run: [`secret_service_for`]
/// over `ANIME_DESKTOP_DATA_DIR` and `ANIME_DESKTOP_SECRET_SERVICE`.
pub fn secret_service() -> Result<String> {
    let explicit = std::env::var(SECRET_SERVICE_VAR).ok();
    secret_service_for(data_dir_override().as_deref(), explicit.as_deref())
}

/// One rule for member mode, danmaku and Trakt alike (they share the one
/// store; fix 1 H2, merging phase 3b's variable; fix 2 H2):
/// * no data folder override, no explicit name → [`SECRET_SERVICE`]
///   (the owner's entries);
/// * `ANIME_DESKTOP_SECRET_SERVICE` set (not blank) → an explicit **test**
///   store: the value normalized (trimmed, lower case — Windows compares
///   target names without case), restricted to `a-z 0-9 . -`, never the
///   normal folder's name, and always under
///   [`anime_core::secrets::TEST_SERVICE_PREFIX`]
///   ([`anime_core::secrets::explicit_service_name`]); a value outside the
///   rule refuses the start, whether or not a data folder is given;
/// * a data folder override and no explicit name → a name derived from the
///   folder's normalized absolute path
///   ([`anime_core::secrets::service_for_folder`]), never the normal one.
///
/// So a test version started with its own data folder, or with an explicit
/// name in whatever spelling, cannot read, replace or remove the owner's
/// entries, whatever site it is set to.
pub fn secret_service_for(data_dir_override: Option<&std::path::Path>, explicit: Option<&str>) -> Result<String> {
    if let Some(name) = anime_core::secrets::explicit_service_name(SECRET_SERVICE, explicit.unwrap_or_default())? {
        return Ok(name);
    }
    match data_dir_override {
        None => Ok(SECRET_SERVICE.to_string()),
        Some(dir) => Ok(anime_core::secrets::service_for_folder(SECRET_SERVICE, dir)),
    }
}

/// The database file and the play journal folder in the data folder.
pub const DB_FILE: &str = "anime-desktop.sqlite3";
pub const JOURNAL_DIR: &str = "plays";
/// The app's identifier (tauri.conf.json): its data folder is
/// `%APPDATA%\<identifier>`.
pub const IDENTIFIER: &str = "com.yohaneowo.anime-desktop";

/// ANIME_DESKTOP_DATA_DIR: a separate data folder (testing a new version
/// without touching the owner's database); unset = the normal one.
pub fn data_dir_override() -> Option<PathBuf> {
    std::env::var_os("ANIME_DESKTOP_DATA_DIR").filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// The data folder, before Tauri runs (the start-up check, fix 4): the
/// override, or `%APPDATA%\<identifier>` (where Tauri puts it).
pub fn data_dir_before_start() -> Option<PathBuf> {
    data_dir_override().or_else(|| std::env::var_os("APPDATA").filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join(IDENTIFIER)))
}

pub const S_CLIENT_ID: &str = "trakt_client_id";
pub const S_REDIRECT: &str = "trakt_redirect_uri";
pub const S_MPV: &str = "mpv_path";

/// What plays in mpv right now (one player at a time is what the app
/// starts; the danmaku controls act on it).
#[derive(Debug, Clone, Serialize)]
pub struct NowPlaying {
    pub id: u64,
    pub title: String,
    /// "file" (a local file), "bt" (streamed while downloading), "cache" (a finished download),
    /// "theater" (phase 3d: 放映廳 through the local proxy)
    pub source: &'static str,
    #[serde(skip)]
    pub pipe: String,
    pub media_key: Option<String>,
    /// danmaku state for the panel: "loading", "matched", "confirm", "none", "error", "off", "unconfigured"
    pub danmaku: String,
    pub danmaku_note: Option<String>,
    pub danmaku_loaded: bool,
    /// the danmaku file, ready but not loaded (a switch is off, M04)
    #[serde(skip)]
    pub ass: Option<PathBuf>,
    #[serde(skip)]
    pub delay: f64,
    pub offset: f64,
    pub shift: f64,
    pub enabled: bool,
    pub shown: usize,
    /// the Bangumi id and episode this video was matched with (「重新比對」 asks with them too)
    #[serde(skip)]
    pub bangumi_episode: Option<(u64, u32)>,
    /// phase 3a: the work and episode played (the 正在播放 page links to the work, offers 選源)
    pub work_id: Option<i64>,
    pub episode: Option<u32>,
    /// phase 3a: what mpv reports now (the page's own state line)
    pub paused: bool,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    /// phase 3a: the app's window is full-screen for this video
    pub fullscreen: bool,
}

/// Phase 3b (3a review 3, H3): what plays now, with a version that grows on
/// every change made under the lock. The web view's requests are separate
/// IPC calls whose answers can come back in another order than the backend
/// made them; the order the page needs is the backend's, so every snapshot
/// (`None` too) carries the version it was taken at and the page drops any
/// older than what it shows. Every `&mut` access (`DerefMut`) counts as a
/// change: the version only ever grows.
#[derive(Default)]
pub struct NowSlot {
    version: u64,
    now: Option<NowPlaying>,
}

/// What the web view gets for "what plays now": the record (or none) and
/// the version it was taken at, both read under the one lock.
#[derive(Debug, Clone, Serialize)]
pub struct NowSnapshot {
    pub version: u64,
    pub now: Option<NowPlaying>,
}

impl NowSlot {
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The record and its version, together.
    pub fn snapshot(&self) -> NowSnapshot {
        NowSnapshot { version: self.version, now: self.now.clone() }
    }
}

impl std::ops::Deref for NowSlot {
    type Target = Option<NowPlaying>;
    fn deref(&self) -> &Option<NowPlaying> {
        &self.now
    }
}

impl std::ops::DerefMut for NowSlot {
    fn deref_mut(&mut self) -> &mut Option<NowPlaying> {
        self.version += 1;
        &mut self.now
    }
}

type Events = Box<dyn Fn(&str, serde_json::Value) + Send + Sync>;
/// How mpv is started (tests start a stand-in).
pub type Spawn = fn(&anime_core::player::PlayRequest) -> Result<anime_core::player::Session>;

/// The app's state. Cheap to clone (one shared inside): a play's
/// background threads hold a clone.
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

pub struct Inner {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub http: Arc<dyn Http>,
    pub calendar: anime_core::bangumi::CalendarLoader,
    /// one wide picture is looked up at a time: a second page asking for the same one finds it on the disk
    pub art: Mutex<()>,
    pub secrets: Arc<dyn SecretStore>,
    /// the Trakt login waiting for the browser, if any
    pub login: LoginControl,
    /// the 會員 login waiting for the browser, if any (its own port and page)
    pub member_login: LoginControl,
    /// one pace for every Trakt client of the app: a 429 slows them all (L2)
    pub pacer: Arc<Pacer>,
    tables: Mutex<Option<Arc<Tables>>>,
    /// BT: no engine until the owner switched BT on and pressed play
    pub bt: Bt<Engine>,
    /// every play this app started, and the one way each ends
    pub plays: crate::plays::Plays,
    /// the one writer of the play journal (what mpv reports while a play
    /// runs; fix 2: never SQLite while playing; fix 3: never the IPC thread)
    pub writer: Writer,
    /// plays the last run left (a crash), ended at this start
    pub recovered: Mutex<Vec<Applied>>,
    pub cache_root: PathBuf,
    /// what plays now, versioned (phase 3b, review H3: `NowSlot`)
    pub now: Mutex<NowSlot>,
    /// 「重新比對」: once per video in 10 s
    pub rechecks: anime_core::danmaku::RecheckGate,
    /// phase 3a: the player inside the app's window (its host, the view, full screen)
    pub embed: crate::embed::Embed,
    /// phase 3 OSC fix 2: the control bar's workers alive now (none once a play ended)
    pub bar_workers: crate::osc::Workers,
    /// phase 3c: the 觀看通知 queue and its sender (member mode)
    pub member: crate::member_cmds::Notifier,
    /// phase 3c fix 2 (H1, H3): the one lock of a site's credentials —
    /// held while a token is written together with its set id and binding,
    /// and while the snapshot a member request uses (token, set id, binding,
    /// identity) is taken, so a request never sees half a change. Never
    /// held across the network.
    credentials: Mutex<()>,
    /// phase 3d: the 放映廳 plays and their generation (a leaf lock, taken
    /// after `credentials` when both are, docs/phase3bc.md §4)
    pub theater: Arc<crate::theater::TheaterState>,
    events: OnceLock<Events>,
    spawn: OnceLock<Spawn>,
}

impl AppState {
    /// The app's state over `data_dir`. Only one app runs at a time
    /// (`crate::single`), so every play session and journal entry found here
    /// was left by the last run: they are ended now, once.
    pub fn new(data_dir: PathBuf) -> Result<AppState> {
        // fix 1 (H2): the service name follows the data folder; another folder never gets the owner's
        let service = secret_service()?;
        Self::with(data_dir, EngineConfig::app, Arc::new(CredentialManager::new(&service)))
    }

    /// [`AppState::new`] with another engine set-up and secret store (tests: no network).
    pub fn with(data_dir: PathBuf, engine: fn(PathBuf) -> EngineConfig, secrets: Arc<dyn SecretStore>) -> Result<AppState> {
        Self::with_http(data_dir, engine, secrets, Arc::new(UreqHttp::default()))
    }

    /// [`AppState::with`] with its own HTTP transport too (tests: a stand-in
    /// for Bangumi and Trakt that answers slowly or not at all).
    pub fn with_http(data_dir: PathBuf, engine: fn(PathBuf) -> EngineConfig, secrets: Arc<dyn SecretStore>, http: Arc<dyn Http>) -> Result<AppState> {
        let db_path = data_dir.join(DB_FILE);
        let journal = Journal::new(data_dir.join(JOURNAL_DIR));
        // fix 4 (owner 2026-11-29): no upgrade and no rebuild. Anything at
        // the database path that is not this version's database stops the
        // start before anything is touched (nothing renamed or removed, no
        // token cleared); the owner moves it aside (`db::NotThisVersion`)
        let db = anime_db::open_at_start(&db_path, journal.dir())?;
        // a send that died with the last run: its plan becomes `interrupted`,
        // unanswered items go on hold, the app is unlocked (M6, 2M1)
        anime_core::gate::recover(&db)?;
        // Recovery isolates malformed records and ends only those sessions
        // without progress. I/O and database failures must remain retryable.
        let recovered = anime_core::journal::recover(&db, &journal).context("復原上次播放紀錄失敗，請檢查資料夾和資料庫是否可讀寫後重試")?;
        let writer = Writer::start(journal);
        let cache_root = data_dir.join("bt-cache");
        // cache files whose removal failed last time (H08)
        if let Ok(_adm) = anime_core::gate::admit_media(&db, std::time::Duration::ZERO) {
            let _ = anime_core::media::empty_trash(&db, &cache_root);
        }
        let root = cache_root.clone();
        let member = crate::member_cmds::Notifier::new(&data_dir);
        Ok(AppState(Arc::new(Inner {
            data_dir,
            db_path,
            http,
            calendar: Default::default(),
            art: Default::default(),
            secrets,
            login: LoginControl::default(),
            member_login: LoginControl::default(),
            pacer: Arc::new(Pacer::default()),
            tables: Mutex::new(None),
            bt: Bt::new(move || Engine::start(engine(root.clone()))),
            plays: Default::default(),
            writer,
            recovered: Mutex::new(recovered),
            cache_root,
            now: Mutex::new(NowSlot::default()),
            rechecks: Default::default(),
            embed: Default::default(),
            bar_workers: Default::default(),
            member,
            credentials: Mutex::new(()),
            theater: Default::default(),
            events: OnceLock::new(),
            spawn: OnceLock::new(),
        })))
    }

    /// Where events for the web view go (set once the window exists).
    pub fn set_events(&self, f: impl Fn(&str, serde_json::Value) + Send + Sync + 'static) {
        let _ = self.events.set(Box::new(f));
    }

    /// Start mpv for a play.
    pub fn spawn_player(&self, req: &anime_core::player::PlayRequest) -> Result<anime_core::player::Session> {
        let session = (self.spawn.get().copied().unwrap_or(anime_core::player::spawn))(req);
        // tests (review 2 H1): a theater play's mpv runs, its spawn has not returned
        #[cfg(test)]
        if req.url.is_some() {
            crate::theater::hold_in_spawn(self);
        }
        session
    }

    #[cfg(test)]
    pub fn set_spawner(&self, f: Spawn) {
        let _ = self.spawn.set(f);
    }

    pub fn emit(&self, event: &str, payload: impl Serialize) {
        if let Some(f) = self.events.get() {
            f(event, serde_json::to_value(payload).unwrap_or_default());
        }
    }
}

impl Inner {
    /// One connection per command (SQLite WAL), so a slow Trakt call in one
    /// command never blocks the rest of the UI.
    pub fn db(&self) -> Result<Db> {
        Db::open(&self.db_path)
    }

    /// The credentials lock (phase 3c fix 2): every write of a site's token,
    /// set id or binding, and every snapshot a member request is built from,
    /// happens under it. Not reentrant: take it once per operation.
    pub fn credentials(&self) -> std::sync::MutexGuard<'_, ()> {
        self.credentials.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The play journal (written by [`Inner::writer`] only).
    pub fn journal(&self) -> &Journal {
        self.writer.journal()
    }

    pub fn trakt(&self, db: &Db) -> Result<Trakt> {
        // a Client ID / redirect saved in 設定 → 進階 wins; none → the built-in app
        let client_id = trakt::client_id_or_builtin(db.setting(S_CLIENT_ID)?.as_deref());
        let redirect = trakt::redirect_or_default(db.setting(S_REDIRECT)?.as_deref());
        Ok(Trakt::new(self.http.clone(), self.secrets.clone(), &client_id, &redirect).with_pacer(self.pacer.clone()))
    }

    /// Danmaku come from the website's proxy, with the device token the owner
    /// pasted (fix 2: no credentials in the app).
    pub fn danmaku(&self, db: &Db) -> Result<SiteProxy> {
        let base = site::base_or_default(db.setting(site::S_SITE_BASE)?.as_deref());
        Ok(SiteProxy::new(self.http.clone(), self.secrets.clone(), &base))
    }

    pub fn tables_dir(&self) -> PathBuf {
        self.data_dir.join("tables")
    }

    pub fn danmaku_dir(&self) -> PathBuf {
        self.data_dir.join("danmaku")
    }

    pub fn tables(&self) -> Result<Arc<Tables>> {
        let mut g = self.tables.lock().unwrap();
        if let Some(t) = g.as_ref() {
            return Ok(t.clone());
        }
        let t = Arc::new(tables::load(&self.tables_dir())?);
        if !t.is_empty() {
            *g = Some(t.clone());
        }
        Ok(t)
    }

    pub fn reset_tables(&self) {
        *self.tables.lock().unwrap() = None;
    }

    /// Update the now-playing record if it is still play `id`.
    pub fn with_now(&self, id: u64, f: impl FnOnce(&mut NowPlaying)) {
        let mut g = self.now.lock().unwrap();
        // 3b fix 1 (H6): a report of a play that is not the record (a late one, an ended one)
        // changes nothing, so it is no version either — `as_mut` would count it as a change
        if !g.as_ref().is_some_and(|n| n.id == id) {
            return;
        }
        if let Some(n) = g.as_mut() {
            f(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_progress_does_not_block_startup() {
        use anime_core::journal::{Entry, PlayKind};
        use anime_core::secrets::MemoryStore;
        let tmp = tempfile::tempdir().unwrap();
        let open = || AppState::with(tmp.path().to_path_buf(), crate::testkit::offline, Arc::new(MemoryStore::default())).unwrap();
        let st = open();
        st.db().unwrap().conn.execute("INSERT INTO bt_plays(token,item_id,source,started_at) VALUES ('broken',1,'cache','now'),('valid',2,'bt','now')", []).unwrap();
        let plays = st.journal().dir().to_path_buf();
        st.journal()
            .write(&Entry {
                token: "valid".into(),
                kind: PlayKind::Bt,
                sample: anime_core::store::Sample { percent: Some(42.0), ..Default::default() },
                ended: false,
                item: None,
                until_restart: false,
            })
            .unwrap();
        std::fs::write(plays.join("broken.json"), b"{").unwrap();
        drop(st);
        let st = open();
        assert_eq!(std::fs::read(plays.join("broken.json.bad")).unwrap(), b"{");
        assert_eq!(st.db().unwrap().conn.query_row("SELECT count(*) FROM bt_plays", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        {
            let plays = st.recovered.lock().unwrap();
            assert_eq!(plays.len(), 2);
            assert!(plays.iter().any(|p| p.token == "valid" && p.percent == Some(42.0)));
            assert!(plays.iter().any(|p| p.token == "broken" && p.percent.is_none()));
        }
        drop(st);
        assert!(open().recovered.lock().unwrap().is_empty());
    }

    /// Fix 1, H2: only the normal data folder uses the normal service name.
    /// Another data folder gets its own (from its normalized path, or the
    /// explicit `ANIME_DESKTOP_SECRET_SERVICE`), and can never be given
    /// the normal one.
    #[test]
    fn fix1_h2_another_data_folder_never_uses_the_owners_credential_entries() {
        let dir = PathBuf::from(r"C:\Users\x\AppData\Local\Temp\test-data");
        assert_eq!(secret_service_for(None, None).unwrap(), "anime-desktop");
        let derived = secret_service_for(Some(&dir), None).unwrap();
        assert_ne!(derived, SECRET_SERVICE);
        assert!(derived.starts_with("anime-desktop."), "{derived}");
        assert_eq!(secret_service_for(Some(&PathBuf::from(r"c:/users/X/appdata/local/temp/TEST-DATA/")), None).unwrap(), derived, "the same folder however written");
        assert_ne!(secret_service_for(Some(&PathBuf::from(r"C:\Users\x\AppData\Local\Temp\test-data-2")), None).unwrap(), derived);
        // phase 3b's variable: an explicit name, with or without a data folder override — since fix 2 (H2) always a test store
        assert_eq!(secret_service_for(Some(&dir), Some("anime-desktop.test")).unwrap(), "anime-desktop-test.anime-desktop.test");
        assert_eq!(secret_service_for(None, Some("anime-desktop.test")).unwrap(), "anime-desktop-test.anime-desktop.test");
        assert_eq!(secret_service_for(Some(&dir), Some("  ")).unwrap(), derived, "blank: as unset");
        // never the owner's entries from another folder, not even asked for
        let e = secret_service_for(Some(&dir), Some(SECRET_SERVICE)).unwrap_err().to_string();
        assert!(e.contains("ANIME_DESKTOP_SECRET_SERVICE") && e.contains("anime-desktop"), "{e}");
        // every store of the app is the one `AppState` holds: member mode, danmaku and Trakt read the same object
        let tmp = tempfile::tempdir().unwrap();
        let st = crate::testkit::app(tmp.path());
        let db = st.db().unwrap();
        let probe = Arc::as_ptr(&st.secrets) as *const u8;
        st.secrets.set(anime_core::trakt::TOKEN_KEY, "{}").unwrap();
        assert!(st.trakt(&db).is_ok());
        assert!(st.danmaku(&db).is_ok());
        assert_eq!(Arc::as_ptr(&st.secrets) as *const u8, probe);
    }

    /// Fix 2, review 2 H2: Windows compares a credential's target name
    /// without regard to case, so the explicit name is compared normalized:
    /// no spelling of the normal folder's name reaches the owner's entries
    /// (refused by name), and whatever is accepted is under the test
    /// namespace, so it is never `anime-desktop` nor a folder's derived
    /// `anime-desktop.<hex>` — with or without a data folder override.
    #[test]
    fn fix2_h2_no_spelling_of_the_explicit_name_reaches_the_owners_entries() {
        let dir = PathBuf::from(r"C:\Users\x\AppData\Local\Temp\test-data");
        let derived = secret_service_for(Some(&dir), None).unwrap();
        for same in ["ANIME-DESKTOP", "Anime-Desktop", "anime-Desktop", " ANIME-DESKTOP ", "aNiMe-DeSkToP"] {
            for folder in [Some(dir.as_path()), None] {
                let e = secret_service_for(folder, Some(same)).unwrap_err();
                assert!(e.to_string().contains("正式資料夾"), "{same} with folder {folder:?}: {e}");
            }
        }
        // whatever is accepted is a test store, never the normal name nor a folder's derived name (whatever its case)
        for value in ["my-test", "MY-TEST", "anime-desktop.test", "ANIME-DESKTOP.1a2b3c4d5e6f7a8b", &derived.to_ascii_uppercase(), &derived] {
            for folder in [Some(dir.as_path()), None] {
                let name = secret_service_for(folder, Some(value)).unwrap();
                assert!(name.starts_with(anime_core::secrets::TEST_SERVICE_PREFIX), "{value}: {name}");
                assert!(!name.eq_ignore_ascii_case(SECRET_SERVICE) && !name.eq_ignore_ascii_case(&derived), "{value}: {name}");
                assert_eq!(name, name.to_ascii_lowercase(), "{value}: normalized");
            }
        }
        assert_eq!(secret_service_for(None, Some("MY-TEST")).unwrap(), secret_service_for(None, Some("my-test")).unwrap(), "one store however the case is written");
        // outside the character set: the start is refused, nothing is guessed
        for bad in ["anime desktop", "anime_desktop", "ａnime-desktop", "x/y", "anime-desktop\u{200b}"] {
            assert!(secret_service_for(Some(&dir), Some(bad)).is_err(), "{bad:?}");
            assert!(secret_service_for(None, Some(bad)).is_err(), "{bad:?}");
        }
        // unset (or blank): the normal rule
        assert_eq!(secret_service_for(None, None).unwrap(), SECRET_SERVICE);
        assert_eq!(secret_service_for(None, Some(" ")).unwrap(), SECRET_SERVICE);
        assert_eq!(secret_service_for(Some(&dir), Some("")).unwrap(), derived);
    }

    /// The start-up check (fix 4) looks where Tauri keeps the data: the
    /// identifier is the one in tauri.conf.json.
    #[test]
    fn fix4_the_check_before_start_looks_in_the_apps_data_folder() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"].as_str(), Some(IDENTIFIER));
        if std::env::var_os("ANIME_DESKTOP_DATA_DIR").is_none() {
            let appdata = PathBuf::from(std::env::var_os("APPDATA").unwrap());
            assert_eq!(data_dir_before_start(), Some(appdata.join(IDENTIFIER)));
        }
    }
}
