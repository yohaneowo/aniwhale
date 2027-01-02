// Shapes of the phase 3b 統計 commands (src-tauri/src/stats_cmds.rs, crates/core/src/stats.rs; serde field names).

export type StatsRange = "week" | "season" | "year" | "all";
export type StatsScope = "shelf" | "all_trakt";

export type Counter = {
  /** distinct episodes with a play in the range */
  distinct: number;
  /** plays in the range of an episode or movie seen before */
  rewatches: number;
  /** distinct movies with a play in the range */
  movies: number;
  /** the same count over the previous period (null for 全部) */
  previous: number | null;
};

export type Bar = { start: string; label: string; count: number; items: string[] };

/** a work watched on a day; work_id null: a Trakt play of something not on the shelf */
export type DayWork = { work_id: number | null; title: string; episodes: number };

/** One local day ("2026-12-20"); works: the one watched last comes first. */
export type DayRow = { date: string; episodes: number; works: DayWork[] };

export type ProgressRow = {
  work_id: number;
  title: string;
  watched: number;
  total: number | null;
  aired: number | null;
  /** 3b fix 1 (H8): aired episodes Trakt has no play of (a set difference) */
  behind: number | null;
  /** watched locally, not on Trakt yet, and the write rules can send it now */
  pending: number;
  /** 3b fix 1 (H5): watched locally, writable one day, but not on Trakt's episode list yet (waits for Trakt) */
  unlisted: number;
  /** false: no usable mapping; the numbers are local and in no total */
  counted: boolean;
  last_at: string | null;
  /** 3b fix 1 (H8): when the aired list was read from Trakt */
  aired_as_of: string | null;
};

export type StalledRow = { work_id: number; title: string; watched: number; total: number | null; days: number };

export type ResumeSource = { kind: "file"; file_id: number } | { kind: "cache"; item_id: number };

export type ResumeRow = {
  work_id: number | null;
  title: string;
  episode: number | null;
  position_sec: number;
  duration_sec: number | null;
  percent: number;
  updated_at: string;
  source: ResumeSource;
};

export type RatingsDist = { counts: number[]; total: number; enough: boolean };

export type SyncState = { state: "not_logged_in" | "never" | "ok"; fetched_at: string | null; items: number; skipped: number };

export type Dashboard = {
  range: StatsRange;
  scope: StatsScope;
  since: string | null;
  until: string | null;
  previous_label: string | null;
  sync: SyncState;
  episodes: Counter;
  watching: number;
  want: number;
  finished: number;
  finished_previous: number | null;
  pending_sync: number;
  unmapped: number;
  resume: ResumeRow[];
  bars: Bar[];
  /** the last 14 days up to today, whatever the range; oldest first */
  days: DayRow[];
  progress: ProgressRow[];
  stalled: StalledRow[];
  ratings: RatingsDist;
};

export type StatsView = { dashboard: Dashboard; member: boolean; moviehub_url: string };

export type StatsRefresh =
  | { outcome: "not_logged_in" }
  | { outcome: "throttled"; next_in_secs: number }
  | { outcome: "unchanged" }
  | { outcome: "updated"; history: number; ratings: number }
  /** 3b fix 1 (H1): the login changed while Trakt was being read; nothing was kept */
  | { outcome: "session_changed" };
