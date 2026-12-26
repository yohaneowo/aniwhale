import type {
  AppInfo,
  AppStatus,
  Calendar,
  Candidate,
  FolderView,
  HoldView,
  MappingRow,
  Outcome,
  PlanView,
  Prepared,
  ScanReport,
  Settings,
  ShelfItem,
  TraktStatus,
  Work,
  WorkDetail,
  WorkTitle,
  WriteLogRow,
} from "@/lib/types";
import type {
  PlayStarted,
  CacheDeletion,
  CacheRow,
  DanmakuRecheckRow,
  DanmakuStyle,
  FeedKind,
  MediaSettings,
  NowSnapshot,
  Release,
  ShelfMedia,
  SourceList,
  ViewRect,
  WorkMedia,
} from "@/lib/media-types";
import type { StatsRange, StatsRefresh, StatsScope, StatsView } from "@/lib/stats-types";
import type { UpdateAvailable, UpdateStatus } from "@/lib/update";

// Every call goes through one invoker so tests can replace it. The web view never talks to
// Trakt or Bangumi itself (the CSP only allows the Tauri IPC); Rust does all network calls.
export type Invoker = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

let invoker: Invoker = async <T,>(cmd: string, args?: Record<string, unknown>) => {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(cmd, args);
};

export function setInvoker(next: Invoker) {
  invoker = next;
}

function call<T>(cmd: string, args?: Record<string, unknown>) {
  return invoker<T>(cmd, args);
}

/** For command groups kept in their own module (phase 3c: lib/member.ts); the same invoker. */
export function invokeCommand<T>(cmd: string, args?: Record<string, unknown>) {
  return call<T>(cmd, args);
}

export const api = {
  appStatus: () => call<AppStatus>("app_status"),
  appInfo: () => call<AppInfo>("app_info"),
  // fix 4: removes every Credential Manager entry of the app (Trakt, device and test tokens); returns how many
  settings: () => call<Settings>("settings_get"),
  setSetting: (key: "trakt_client_id" | "trakt_redirect_uri" | "mpv_path", value: string) => call<void>("settings_set", { key, value }),
  setLiveWrite: (enabled: boolean) => call<boolean>("set_live_write", { enabled }),
  setShowRatingWrite: (enabled: boolean) => call<boolean>("set_show_rating_write", { enabled }),
  traktStatus: (check = false) => call<TraktStatus>("trakt_status", { check }),
  traktLogin: () => call<TraktStatus>("trakt_login"),
  // stop the waiting login now (port closed, its state void) / open its trakt.tv page again
  traktLoginCancel: () => call<boolean>("trakt_login_cancel"),
  traktLoginReopen: () => call<boolean>("trakt_login_reopen"),
  traktLogout: () => call<void>("trakt_logout"),
  calendar: (mode: "load" | "revalidate" | "refresh") => call<Calendar>("calendar", { mode }),
  addWork: (bgmId: number, shelf: string | null) => call<Work>("add_work", { bgmId, shelf }),
  shelf: () => call<ShelfItem[]>("shelf"),
  workDetail: (id: number) => call<WorkDetail>("work_detail", { id }),
  setShelf: (id: number, shelf: string | null) => call<void>("set_shelf", { id, shelf }),
  removeWork: (id: number) => call<void>("remove_work", { id }),
  rateWork: (id: number, rating: number | null) => call<void>("rate_work", { id, rating }),
  markWatched: (id: number, ep: number) => call<void>("mark_watched", { id, ep }),
  pickFolder: () => call<string | null>("pick_folder"),
  addFolder: (path: string, workId: number | null) => call<ScanReport>("add_folder", { path, workId }),
  folders: () => call<FolderView[]>("folders"),
  workTitles: () => call<WorkTitle[]>("work_titles"),
  rescanFolder: (folderId: number) => call<ScanReport>("rescan_folder", { folderId }),
  setFolderWork: (folderId: number, workId: number | null) => call<void>("set_folder_work", { folderId, workId }),
  removeFolder: (folderId: number) => call<void>("remove_folder", { folderId }),
  playFile: (fileId: number) => call<PlayStarted>("play_file", { fileId }),
  computeMapping: (workId: number, force: boolean) => call<MappingRow>("compute_mapping", { workId, force }),
  traktSearch: (query: string) => call<Candidate[]>("trakt_search", { query }),
  setManualMapping: (workId: number, kind: string, traktId: number, title: string, season: number, episodeStart: number) =>
    call<MappingRow>("set_manual_mapping", { workId, kind, traktId, title, season, episodeStart }),
  // the mapping the page shows (its version): a confirmation never approves a newer one (review 2H8)
  confirmMapping: (workId: number, version: number) => call<void>("confirm_mapping", { workId, version }),
  skipMapping: (workId: number) => call<void>("skip_mapping", { workId }),
  refreshTables: () => call<boolean>("refresh_tables"),
  preparePlan: (workId: number) => call<Prepared>("prepare_plan", { workId }),
  plans: (statuses: string[]) => call<PlanView[]>("plans", { statuses }),
  recentPlans: () =>
    call<PlanView[]>("plans", {
      statuses: ["dry_run_confirmed", "written", "partial", "failed", "stale", "discarded", "cancelled"],
      historyLimit: 20,
    }),
  // The owner confirms the plan they were shown: its id and the hash of exactly what it would send.
  // Two commands, one per button (see lib/confirm.ts): the dry-run one never sends anything.
  confirmPlanDryRun: (planId: number, hash: string) => call<Outcome>("confirm_plan_dry_run", { planId, hash }),
  confirmPlanLive: (planId: number, hash: string) => call<Outcome>("confirm_plan_live", { planId, hash }),
  // the only command that reaches a running write session
  abortSend: () => call<boolean>("abort_send"),
  discardPlan: (planId: number) => call<void>("discard_plan", { planId }),
  holds: () => call<HoldView[]>("holds"),
  releaseHold: (id: number) => call<void>("release_hold", { id }),
  writeLog: (planId: number | null) => call<WriteLogRow[]>("write_log", { planId }),

  // ---- phase 2A: BT, 選源, cache, danmaku (none of these writes to Trakt)
  mediaSettings: () => call<MediaSettings>("media_settings"),
  // bt_enabled is off until the owner turns it on; turning it off stops BT at once
  setMediaFlag: (key: "bt_enabled" | "auto_source" | "danmaku_enabled", on: boolean) => call<MediaSettings>("set_media_flag", { key, on }),
  // 設定 → 彈幕, one 儲存: the website base and its device token together; the token is bound to this base
  // (kept in Windows Credential Manager); "" base = yohaneowo.com, "" token = keep the one that site has
  saveDanmakuSite: (base: string, token: string) => call<MediaSettings>("save_danmaku_site", { base, token }),
  // removes the token of the site saved now
  removeDeviceToken: () => call<MediaSettings>("remove_device_token"),
  setScoring: (json: string) => call<void>("set_scoring", { json }),
  setDanmakuStyle: (style: DanmakuStyle) => call<DanmakuStyle>("set_danmaku_style", { style }),
  // 設定 → BT 與選源: the search feeds; a key goes to Windows Credential Manager and is never read back
  addSourceFeed: (name: string, kind: FeedKind, url: string, key: string) => call<MediaSettings>("add_source_feed", { name, kind, url, key }),
  removeSourceFeed: (id: string) => call<MediaSettings>("remove_source_feed", { id }),
  // reads the user's search feeds only; nothing is downloaded
  findSources: (workId: number, episode: number | null, refresh = false) => call<SourceList>("find_sources", { workId, episode, refresh }),
  btPlay: (workId: number, episode: number, release: Release) => call<PlayStarted>("bt_play", { workId, episode, release }),
  cachePlay: (itemId: number) => call<PlayStarted>("cache_play", { itemId }),
  cacheList: () => call<CacheRow[]>("cache_list"),
  cacheDelete: (itemId: number) => call<CacheDeletion>("cache_delete", { itemId }),
  // phase 3b (review 3, H3): what plays, with the backend's version (lib/now-playing-sync.ts applies it in order)
  nowPlaying: () => call<NowSnapshot>("now_playing"),
  // review 3 M5: for the play shown when pressed (`id`; a 放映廳 play: the identity's generation then too)
  danmakuSetOffset: (id: number, theaterGen: number | null, offset: number) => call<NowSnapshot>("danmaku_set_offset", { id, theaterGen, offset }),
  danmakuSetEnabled: (id: number, theaterGen: number | null, on: boolean) => call<NowSnapshot>("danmaku_set_enabled", { id, theaterGen, on }),
  danmakuPick: (mediaKey: string, episodeId: string) => call<unknown>("danmaku_pick", { mediaKey, episodeId }),
  // 重新比對: asks the website's proxy now for this video, whatever 「沒有」/「待確認」 is kept (refused while
  // Trakt is written to; once per video in 10 s). workId/episode: the work page's episode (null in the bar)
  danmakuRecheck: (mediaKey: string, workId: number | null, episode: number | null) =>
    call<DanmakuRecheckRow | null>("danmaku_recheck", { mediaKey, workId, episode }),
  workMedia: (workId: number) => call<WorkMedia>("work_media", { workId }),
  shelfMedia: () => call<Record<string, ShelfMedia>>("shelf_media"),
  // ---- phase 3a: the player inside the app's window
  // where the page's video area is (null: none on the page, the player's window hides); seq orders the requests
  playerView: (rect: ViewRect | null, seq: number) => call<boolean>("player_view", { rect, seq }),
  // 停止播放: mpv quits, the play ends as when mpv was closed (progress recorded)
  playerStop: () => call<boolean>("player_stop"),
  // the app's window full-screen for the video (mpv's own fullscreen property follows)
  playerFullscreen: (on: boolean) => call<boolean>("player_fullscreen", { on }),
  // ---- phase 3b: 統計 (computed in Rust from the Trakt snapshot and the local database; reads only)
  statsDashboard: (range: StatsRange, scope: StatsScope) => call<StatsView>("stats_dashboard", { range, scope }),
  // asks Trakt whether anything changed (at most every 10 minutes unless forced) and reads the history again if so; never writes
  statsRefresh: (force: boolean) => call<StatsRefresh>("stats_refresh", { force }),
  // the member's button: MovieHub on the website, in the browser
  statsOpenMoviehub: () => call<boolean>("stats_open_moviehub"),
  // updates: Rust downloads, checks the signature and installs (never while Trakt is written to or something plays)
  updateStatus: () => call<UpdateStatus>("update_status"),
  updateCheck: () => call<UpdateAvailable | null>("update_check"),
  // on success the app closes and the new version opens
  updateInstall: () => call<void>("update_install"),
  setAutoUpdate: (enabled: boolean) => call<boolean>("set_auto_update", { enabled }),
};

export function errorText(e: unknown) {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return JSON.stringify(e);
}
