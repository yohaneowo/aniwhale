// Shapes returned by the Rust commands (src-tauri/src/commands.rs, serde field names).

export type Shelf = "want" | "watching" | "watched";
export type MapStatus = "auto" | "manual" | "uncertain" | "not_found" | "skip";
export type Kind = "show" | "movie";

export type Work = {
  id: number;
  bgm_id: number | null;
  name: string;
  name_cn: string;
  air_date: string | null;
  platform: string;
  eps: number | null;
  image_url: string;
  shelf: Shelf | null;
};

export type ShelfItem = {
  work: Work;
  mapping_status: MapStatus | null;
  files: number;
  watched: number;
  /** the latest in-app rating */
  rating: number | null;
  pending_plan: boolean;
};

export type FileRow = {
  id: number;
  folder_id: number;
  path: string;
  size: number;
  episode: number | null;
  position_sec: number | null;
  duration_sec: number | null;
  percent: number | null;
};

export type Folder = { id: number; path: string; work_id: number | null };

export type MappingRow = {
  status: MapStatus;
  kind: Kind | null;
  trakt_id: number | null;
  trakt_slug: string;
  trakt_title: string;
  season: number;
  episode_start: number;
  trakt_season_eps: number | null;
  trakt_aired: number[] | null;
  airing: boolean;
  air_status: "" | "airing" | "finished" | "unknown";
  version: number;
  source: string;
  reasons: string[];
  candidates: {
    queries?: string[];
    checked?: { kind: Kind; trakt_id: number; slug: string; title: string; year: number | null; why: string }[];
    table?: { kind: Kind; id: number; season: number | null; source: string } | null;
  };
  updated_at: string;
};

export type WriteOp =
  | { op: "add_history"; season: number; episodes: number[]; watched_at?: [number, string][] }
  | { op: "add_movie_history"; watched_at?: string }
  | { op: "add_watchlist"; season: number }
  | { op: "add_movie_watchlist" }
  | { op: "set_season_rating"; season: number; value: number }
  | { op: "remove_season_rating"; season: number }
  | { op: "set_movie_rating"; value: number }
  | { op: "remove_movie_rating" }
  | { op: "set_show_rating"; value: number }
  | { op: "remove_show_rating" };

export type PlanStatus =
  | "pending"
  | "sending"
  | "dry_run_confirmed"
  | "written"
  | "partial"
  | "failed"
  | "discarded"
  | "stale"
  | "superseded"
  | "cancelled"
  | "interrupted";

export type StoredPlan = {
  id: number;
  work_id: number;
  created_at: string;
  status: PlanStatus;
  target: { kind: Kind; trakt_id: number; title: string };
  ops: WriteOp[];
  notes: string[];
  /** what the owner has to set on the Trakt website (the show rating while writing it is off) */
  manual?: string[];
  hash: string;
  result: unknown;
  decided_at: string | null;
  mapping_version?: number | null;
  confirm?: unknown;
  account_id?: string | null;
};

export type Body = { path: string; body: unknown };
export type PlanView = { plan: StoredPlan; work_name: string; bodies: Body[] };

export type Prepared =
  | { kind: "plan"; plan: StoredPlan }
  | { kind: "nothing_to_write"; notes: string[] }
  | { kind: "no_plan"; reason: string };

export type Outcome =
  | { outcome: "dry_run"; plan_id: number; bodies: Body[] }
  | { outcome: "nothing_to_send"; plan_id: number }
  | { outcome: "written"; plan_id: number; results: { path: string; status: number; response: unknown }[] }
  | { outcome: "partial"; plan_id: number; results: { path: string; status: number; response: unknown }[]; error: string | null }
  | { outcome: "cancelled"; plan_id: number; results: { path: string; status: number; response: unknown }[]; reason: string };

export type EpisodeRow = { ep: number; watched: boolean; files: FileRow[] };

export type WorkDetail = {
  work: Work;
  mapping: MappingRow | null;
  episodes: EpisodeRow[];
  other_files: FileRow[];
  folders: Folder[];
  rating: number | null;
  plans: PlanView[];
};

export type CalendarItem = { id: number; name: string; name_cn: string; air_date: string | null; image: string; score: number | null };
export type CalendarDay = { weekday: number; label: string; items: CalendarItem[] };
export type Calendar = { fetched_at: string; days: CalendarDay[]; stale: boolean };

export type AppInfo = {
  version: string;
  data_dir: string;
  live_write: boolean;
  trakt_client_id_set: boolean;
  trakt_logged_in: boolean;
  mpv_path: string | null;
  tables_loaded: boolean;
  pending_plans: number;
  /** a write session runs (any window): the app is locked */
  sending: boolean;
  interrupted_plans: number;
  holds: number;
  show_rating_write: boolean;
  trakt_account: string | null;
};

export type AppStatus = Pick<AppInfo, "live_write" | "pending_plans" | "sending">;

export type Settings = {
  /** the owner's own Client ID (設定 → 進階); empty = the built-in one */
  trakt_client_id: string;
  /** the owner's own redirect (設定 → 進階); empty = the default one */
  trakt_redirect_uri: string;
  trakt_default_redirect_uri: string;
  mpv_path: string;
  live_write: boolean;
  show_rating_write: boolean;
};
export type TraktStatus = {
  client_id_set: boolean;
  logged_in: boolean;
  username: string | null;
  error: string | null;
  /** a login is waiting for the browser */
  login_pending: boolean;
};
export type Candidate = { kind: Kind; trakt_id: number; slug: string; title: string; year: number | null };
export type ScanReport = { folder_id: number; files: number; with_episode: number; removed: number; unreadable: string[] };
export type WorkTitle = Pick<Work, "id" | "name" | "name_cn">;
export type FolderView = { folder: Folder; work_name: string | null; files: FileRow[] };
export type WriteLogRow = {
  plan_id: number;
  at: string;
  mode: "dry_run" | "live";
  path: string;
  body: unknown;
  status: number | null;
  outcome: "dry_run" | "sending" | "sent" | "rejected" | "unknown" | "cancelled" | null;
};

export type PlaybackEnded = {
  /** phase 3a fix 1 (H3): which play ended (the `id` of NowPlaying); only the play shown clears the video area */
  play_id: number;
  /**
   * phase 3b (review 3, H3): the now-playing version at which this play's record was cleared; older snapshots are
   * stale. 3b fix 1 (H6): null when this end cleared nothing (the next play's record was already in place) — an end
   * never carries another play's version.
   */
  version: number | null;
  file_id: number;
  work_id: number | null;
  episode: number | null;
  percent: number | null;
  watched: boolean;
  prepared: Prepared | null;
  /** why nothing was recorded (no episode number, not the same work or file any more) */
  note: string | null;
  error: string | null;
  /** review 3 A1: a 放映廳 play — the generation of the identity it was played as (null: a file, BT or cache) */
  theater_gen?: number | null;
};

export type Atom = { atom: string; season?: number; episode?: number; value?: number; watched_at?: string | null };

export type HoldView = {
  hold: {
    id: number;
    account_id: string;
    kind: Kind;
    trakt_id: number;
    item: string;
    atom: Atom;
    state: "sent" | "unknown";
    plan_id: number | null;
    work_id: number | null;
    created_at: string;
  };
  item: string;
  work_name: string | null;
};
