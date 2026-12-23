// Shapes returned by the 放映廳 commands (src-tauri/src/theater.rs, anime-core member/theater.rs;
// docs/phase3d-1-spec.md §6.3). Nothing here carries the signed link or the media key: they never
// leave Rust.

export type TheaterStatus = {
  memberId: string;
  /** ready, notMember, linkDiscord, reauthorize, linkTrakt, notConfigured */
  gate: string;
  /** ok, openWebsite */
  jellyfin: string;
};

export type TheaterSource = { id: string; container: string; label: string; size: number };

/** charge, settled, special, legacySettled, legacyActive, moved, none, unknown */
export type LockClass = string;

export type TheaterLock = {
  locked: boolean;
  class: LockClass;
  status: string;
  price: number | null;
  refund: number | null;
  holderId: string | null;
  unlockedAt: string | null;
  /** issue #52: the purchase's number (null: no holding, or a site before #52) */
  purchaseNo: number | null;
};

/**
 * The purchase a first play in the app marks watched (§2.9); null: no reminder for this one.
 * Issue #52: a purchase is all three of holder, time and number, handed back as they came.
 */
export type TheaterConfirm = { holderId: string; unlockedAt: string; purchaseNo: number; class: string };

export type TheaterItem = {
  id: string;
  /** Episode or Movie */
  type: string;
  name: string;
  seriesName: string | null;
  season: number | null;
  episode: number | null;
  runtimeSeconds: number | null;
  sources: TheaterSource[];
  lock: TheaterLock;
  appWatched: boolean;
  confirm: TheaterConfirm | null;
  /**
   * Issue #52: its purchase does not read whole (a reminder that is not a valid charge one or names
   * another purchase than its lock, a charge without a number…): shown, never played — pressed, it
   * shows an error and nothing is sent.
   */
  blocked: boolean;
  /**
   * Review of 9ef1222d, level 1: the app's own read this copy came from (never the site's); 播放
   * hands it back, and only the newest read of the item plays.
   */
  readId: number;
};

export type SearchHit = { id: string; type: string; name: string; year: number | null; tmdbId: number | null };

export type TheaterSeason = { id: string; number: number | null; episodes: TheaterItem[] };

export type TheaterDetail =
  | { shape: "series"; seriesId: string; seriesName: string; seasons: TheaterSeason[] }
  | { shape: "item"; item: TheaterItem };

export type TheaterMapping = {
  itemId: string | null;
  how: string | null;
  episodes: { episode: number; itemId: string }[];
};

/** `already`: it played already, nothing new started; `raised`: and its window came to the front (L2). */
export type TheaterStarted = { playId: number; resumeFrom: number | null; charged: boolean; already: boolean; raised: boolean };

/** The theater's generation (review H4): it moves on with every identity change; nothing secret. */
export type TheaterIdentity = { gen: number; member: boolean };

export type PlayArgs = {
  /** the generation the page showed the item at */
  gen: number;
  itemId: string;
  mediaSourceId: string;
  /** the purchase confirmed in the reminder: all three fields (issue #52) */
  ack: { holderId: string; unlockedAt: string; purchaseNo: number } | null;
  /** review 2 M1: the purchase the item is held by (its lock), whether or not a reminder is needed */
  holding: { holderId: string; unlockedAt: string; purchaseNo: number | null } | null;
  /** review of 9ef1222d, level 1: the read the item was shown from (`TheaterItem.readId`) */
  readId: number;
  title: string;
  workId: number | null;
  episode: number | null;
};
