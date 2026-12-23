// Shapes of the phase 2A commands (src-tauri/src/media_cmds.rs, serde field names).

/** A search feed the user added (its API key is never sent here). */
export type FeedKind = "rss" | "torznab";
export type SourceFeed = { id: string; name: string; kind: FeedKind; url: string; has_key: boolean };

export type Release = {
  /** the feed's name */
  site: string;
  title: string;
  /** a magnet link or a link on the feed's own site */
  torrent: string;
  info_hash: string | null;
  size: number | null;
  published: string | null;
  page: string | null;
};

export type SourceCandidate = {
  release: Release;
  group: string | null;
  season: number;
  episode: string;
  episode_number: number | null;
  resolution: number | null;
  langs: string[];
  sub_kind: "soft" | "hard" | null;
  is_movie: boolean;
  is_batch: boolean;
  same_work: boolean;
  this_episode: boolean;
  score: number;
  score_parts: [string, number][];
  auto_ok: boolean;
  notes: string[];
};

export type SearchNote = { site: string; query: string; found: number; skipped: number; error: string | null };

export type SourceList = {
  episode: number | null;
  candidates: SourceCandidate[];
  auto_pick: number | null;
  auto_enabled: boolean;
  notes: SearchNote[];
};

export type DanmakuSourceStatus = { state: "ready"; name: string } | { state: "not_configured"; reason: string };

export type DanmakuStyle = {
  font: string;
  font_size: number;
  opacity: number;
  scroll_secs: number;
  fixed_secs: number;
  area: number;
  outline: number;
};

export type MediaSettings = {
  bt_enabled: boolean;
  auto_source: boolean;
  source_feeds: SourceFeed[];
  danmaku_enabled: boolean;
  danmaku_source: DanmakuSourceStatus;
  /** the device token's first characters (ydt_xxxx), never the token */
  device_token: string | null;
  site_base: string;
  scoring: string;
  scoring_is_default: boolean;
  danmaku_style: DanmakuStyle;
  cache_dir: string;
  cache_bytes: number;
  upload_limit_bps: number;
  bt_running: boolean;
};

export type BtState = "new" | "running" | "stopped" | "complete" | "error";

/** What deleting a cached episode did (H07): files another item still uses stay. */
export type CacheDeletion = { removed: number; shared: boolean; pending: number };

export type BtItem = {
  id: number;
  work_id: number | null;
  episode: number | null;
  site: string;
  title: string;
  source_url: string;
  info_hash: string | null;
  file_index: number | null;
  file_name: string | null;
  file_len: number | null;
  dir: string;
  state: BtState;
  have_bytes: number;
  uploaded_bytes: number;
  error: string | null;
  media_key: string | null;
  position_sec: number | null;
  duration_sec: number | null;
  percent: number | null;
  added_at: string;
  updated_at: string;
};

export type CacheRow = { item: BtItem; work_name: string | null; bytes: number; running: boolean; finished: boolean };

export type DanmakuPanelState = "loading" | "matched" | "confirm" | "none" | "error" | "off" | "unconfigured";

export type NowPlaying = {
  id: number;
  title: string;
  // phase 3d: "theater" — 放映廳 through the local proxy
  source: "file" | "bt" | "cache" | "theater";
  media_key: string | null;
  danmaku: DanmakuPanelState;
  danmaku_note: string | null;
  danmaku_loaded: boolean;
  offset: number;
  shift: number;
  enabled: boolean;
  shown: number;
  // phase 3a: the work and episode (the 正在播放 page links to the work, offers 選源), what mpv
  // reports, and whether the app's window is full-screen for the video
  work_id: number | null;
  episode: number | null;
  paused: boolean;
  position: number | null;
  duration: number | null;
  fullscreen: boolean;
};

/**
 * Phase 3b (3a review 3, H3): what plays now with the backend's version of the record (grows with
 * every change under the record's lock); the page applies snapshots in version order.
 */
export type NowSnapshot = { version: number; now: NowPlaying | null };

/** Phase 3a: where the page shows the video, in CSS pixels of the web view (the player's host window is placed there). */
export type ViewRect = { x: number; y: number; w: number; h: number };

export type BtView = {
  id: number;
  title: string;
  state: BtState;
  finished: boolean;
  percent: number | null;
  have_bytes: number;
  file_len: number | null;
};

export type DanmakuCandidate = { episode_id: string; anime_title: string; episode_title: string; shift: number };

export type DanmakuView = {
  media_key: string;
  state: "matched" | "confirm" | "none" | "error";
  count: number | null;
  enabled: boolean;
  offset: number;
  title: string;
  candidates: DanmakuCandidate[];
};

/** The danmaku row 重新比對 leaves (only what the page reads). */
export type DanmakuRecheckRow = { media_key: string; state: DanmakuView["state"] };

export type EpisodeMedia = { bt: BtView[]; danmaku: DanmakuView | null };

export type WorkMedia = { episodes: Record<string, EpisodeMedia>; bt_enabled: boolean; danmaku_source: DanmakuSourceStatus };

export type ShelfMedia = { cached: number; bt: number; danmaku: number };

export type PlayStarted = {
  file_id: number;
  item_id: number;
  resume_from: number | null;
  source: "file" | "bt" | "cache" | "theater";
  file_name: string;
  // phase 2A fix 5: it already played (nothing new started); its mpv window was brought to the front
  already: boolean;
  raised: boolean;
  // review 2 H4: a 放映廳 play — the generation of the identity it was started for
  theater_gen?: number;
};
