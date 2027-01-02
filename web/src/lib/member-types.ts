// Shapes returned by the member commands (src-tauri/src/member_cmds.rs, anime-core member/).
// Everything here comes from admin's read-only desktop API through Rust; the token never does.

export type WatchEvent = {
  event_id: string;
  kind: "episode" | "movie";
  trakt_id: number | null;
  bangumi_id: number | null;
  season: number | null;
  episode: number | null;
  title: string | null;
  watched_at: string;
};

/** Whose a notification is (fix 1, H3): decided before the write started (fix 2); ids and origins only. */
export type WatchOwner = {
  member_id: string;
  /** the Trakt account's fixed id (uuid), sent to admin as traktUuid (fix 2, H3) */
  trakt_account: string;
  site_origin: string;
  admin_origin: string;
};

export type QueueItem = {
  event: WatchEvent;
  /** null: left by a version before fix 1, never sent */
  owner: WatchOwner | null;
  attempts: number;
  next_at: string;
  created_at: string;
  /** the app's own code of the last failure (member-network, …) */
  last_error: string | null;
  /** not the identity confirmed now: kept apart, not sent */
  held: boolean;
};

export type MemberQueue = {
  /** waiting to be sent (this identity's) */
  pending: number;
  /** kept apart: another identity's, or of none (fix 1, H3) */
  held: number;
  last_sent_at: string | null;
  last_error: string | null;
  last_error_at: string | null;
  items: QueueItem[];
};

export type Flush = { sent: number; duplicates: number; retried: number; dropped: number; held: number; stopped_on: string | null };

/**
 * Whether 觀看通知 can be made now, and why not (fix 1, H3; src-tauri member_cmds::Notify).
 * "no-uuid" (fix 2): admin's /me did not send the Trakt account's fixed id, so the accounts cannot be compared.
 */
export type Notify = "ready" | "unsupported" | "unconfirmed" | "no-trakt" | "no-uuid" | "trakt-mismatch" | "rebind";

export type PickItem = {
  pick_id: string;
  day: string | null;
  shown_at: string | null;
  mode: string | null;
  reason: string | null;
  action: string | null;
  rating: number | null;
  uses_bonus: boolean;
  title: string;
  original_title: string | null;
  year: number | null;
  poster: string | null;
  people: string[];
  genres: string[];
  url: string | null;
};

export type PicksView = {
  today: string | null;
  quota: number;
  remaining_today: number;
  bonus: number;
  discord_linked: boolean;
  today_picks: PickItem[];
  recent: PickItem[];
};

/**
 * Today's picks left (3c-M8): one value for the whole 會員 page — the header, the 額度 line and the
 * card all read it. `quota` (the day's total) is null when only a card has said anything yet.
 */
export type Quota = { quota: number | null; remaining_today: number; bonus: number };

export type DrawFilters = {
  genre?: string | null;
  decade?: number | null;
  format?: "TV" | "MOVIE" | "ONA" | null;
  length?: "short" | "cour2" | "long" | null;
  airing?: boolean;
  skip?: string | null;
};

export type PickCard = {
  pick_id: string;
  anilist_id: number | null;
  title: string;
  title_native: string | null;
  title_english: string | null;
  cover: string | null;
  year: number | null;
  format: string | null;
  episodes: number | null;
  season: string | null;
  score: number | null;
  genres: string[];
  studios: string[];
  description: string | null;
  links: [string, string][];
  mode: string | null;
  mode_label: string | null;
  reason: string | null;
  ai: boolean;
  used_bonus: boolean;
  remaining_today: number;
  bonus_left: number;
  owo_reward: number;
};

export type CalendarItem = {
  airs_at: string;
  is_anime: boolean;
  source: string;
  show_title: string;
  show_original_title: string | null;
  season: number | null;
  episode: number | null;
  episode_title: string | null;
  tmdb_id: number | null;
  anilist_id: number | null;
  poster: string | null;
  url: string | null;
};

export type MemberCalendar = {
  start: string;
  days: number;
  window: { items: CalendarItem[]; updated_at: string | null };
  fetched_at: string;
  stale: boolean;
  error: string | null;
};

/** The anime part of the website's 觀影統計, as admin adds it up (crates/core member/statistics.rs). */
export type AnimeStatistics = {
  /** series watched */
  watched: number;
  episodes: number;
  rated: number;
  mean: number | null;
  /** ratings 1 to 10 */
  distribution: number[];
  /** the series with both a rating and a score on Bangumi; above: rated higher than Bangumi */
  compared: { count: number; mine: number; bangumi: number; above: number } | null;
  /** biggest first, adding up to 1; AniList's English names, null is 其他 */
  genres: { name: string | null; share: number }[];
  /** 0 to 100; null when there is nothing to measure it with */
  style: Record<"bite" | "fresh" | "volume" | "depth" | "diversity", number | null>;
  favourites: { role: string; name: string; average: number; count: number }[];
};

export type MemberStatistics = {
  /** null: the website has not added anything up yet */
  synced_at: string | null;
  syncing: boolean;
  /** null: no anime on the account */
  anime: AnimeStatistics | null;
  /** older than an hour: worth asking again */
  stale: boolean;
  /** the website could not be asked; these are the numbers kept */
  error: string | null;
};

export type MemberStatus = {
  site_base: string;
  admin_base: string | null;
  /** a custom admin is saved for this site */
  admin_base_saved: boolean;
  /** the site's admin is fixed (the website, its dev site): 進階 cannot change it (fix 1, H1) */
  admin_fixed: boolean;
  /** the custom admin changed since the token was bound: log in again before anything is sent */
  admin_rebind: boolean;
  logged_in: boolean;
  /** a login is waiting for the browser */
  login_pending: boolean;
  /** the token's first characters, never the token */
  token_hint: string | null;
  /** the id the token was saved under (a new one per login; nothing of the token), null logged out (3c-M8) */
  token_set: string | null;
  label: string | null;
  local_test: boolean;
  /** the member's name on the website (/me), once confirmed (fix 1, H3) */
  display_name: string | null;
  /** the Trakt linked on the website (/me) */
  member_trakt: string | null;
  /** the Trakt the app itself is logged in to */
  local_trakt: string | null;
  /** null when not logged in */
  notify: Notify | null;
  notify_note: string | null;
  account: PicksView | null;
  error: string | null;
  error_code: string | null;
  queue: MemberQueue;
};
