import { invokeCommand as call } from "@/lib/api";
import type { DrawFilters, Flush, MemberCalendar, MemberQueue, MemberStatus, PickCard, PickProgress, PicksView, Quota } from "@/lib/member-types";

// Member mode (phase 3c). None of these commands writes Trakt: member_draw spends one of the
// website's shared daily picks (admin's rules, may grant owo there); member_login keeps the
// device token in Windows Credential Manager (Rust side) and asks admin once, read-only.
export const memberApi = {
  /** check: ask admin (read-only) whether the token works and show the account's quota */
  status: (check = false) => call<MemberStatus>("member_status", { check }),
  // base "" = yohaneowo.com; the token is bound to that site (the same token 設定 → 彈幕 uses)
  login: (base: string, token: string, label: string) => call<MemberStatus>("member_login", { base, token, label }),
  // the website's page in the browser, 允許 there; answers once the browser came back. label "" = the computer's name
  loginBrowser: (base: string, label: string) => call<MemberStatus>("member_login_browser", { base, label }),
  loginCancel: () => call<boolean>("member_login_cancel"),
  loginReopen: () => call<boolean>("member_login_reopen"),
  // a token a browser login gave is revoked on the website too, a pasted one only removed from this computer
  logout: () => call<MemberStatus>("member_logout"),
  setAdminBase: (base: string) => call<MemberStatus>("member_set_admin_base", { base }),
  calendar: (start: string | null, days: number, refresh = false) => call<MemberCalendar>("member_calendar", { start, days, lang: "zh", refresh }),
  picks: () => call<PicksView>("member_picks"),
  draw: (filters: DrawFilters) => call<PickCard>("member_draw", { filters }),
  pickProgress: () => call<PickProgress>("member_pick_progress"),
  watchQueue: () => call<MemberQueue>("member_watch_queue"),
  // 立刻重送: one round now, the waits ignored once
  flushWatches: () => call<Flush>("member_flush_watches"),
};

/**
 * Whose the 會員 page's data is (3c-M8): the site, its admin and the token set the token was saved
 * under (a new one per login; nothing of the token). null when logged out. When it changes, the page
 * drops the card, the lists, the quota and the calendar of the one before and every answer still on
 * its way for it.
 */
export function identityKey(s: Pick<MemberStatus, "logged_in" | "site_base" | "admin_base" | "token_set" | "token_hint">): string | null {
  if (!s.logged_in) return null;
  return `${s.site_base}|${s.admin_base ?? ""}|${s.token_set ?? `hint:${s.token_hint ?? ""}`}`;
}

/** The quota as the picks view says it. */
export function quotaOfView(v: Pick<PicksView, "quota" | "remaining_today" | "bonus">): Quota {
  return { quota: v.quota, remaining_today: v.remaining_today, bonus: v.bonus };
}

/** The quota after a draw, as its card says it (the day's total is not on the card: kept from before). */
export function quotaOfCard(c: Pick<PickCard, "remaining_today" | "bonus_left">, before: Quota | null): Quota {
  return { quota: before?.quota ?? null, remaining_today: c.remaining_today, bonus: c.bonus_left };
}

/** The round did not start: another round of the queue (the background sender) is sending (fix 3). */
export const ROUND_RUNNING = "member-round-running";

/** What 立刻重送 reports, in one line. */
export function flushLine(r: Flush): string {
  if (r.stopped_on === ROUND_RUNNING) {
    return "正在送：背景那一輪還沒結束，這次沒有另外送；等它送完再按一次";
  }
  return `重送：送出 ${r.sent} 筆，伺服器已有 ${r.duplicates} 筆，待重送 ${r.retried} 筆，放棄 ${r.dropped} 筆${r.held ? `，${r.held} 筆是別的身分的、暫停` : ""}${r.stopped_on ? `（停在 ${r.stopped_on}）` : ""}`;
}

/** The app's own error codes end the message in brackets: "…（member-daily-limit）". */
export function memberErrorCode(message: string): string | null {
  const m = message.match(/（(member-[a-z-]+)）/);
  return m ? m[1] : null;
}

/** AniList's genres (the draw's `genre` filter), English as the API takes them. */
export const GENRES = [
  "Action",
  "Adventure",
  "Comedy",
  "Drama",
  "Ecchi",
  "Fantasy",
  "Horror",
  "Mahou Shoujo",
  "Mecha",
  "Music",
  "Mystery",
  "Psychological",
  "Romance",
  "Sci-Fi",
  "Slice of Life",
  "Sports",
  "Supernatural",
  "Thriller",
] as const;

export const DECADES = [1960, 1970, 1980, 1990, 2000, 2010, 2020] as const;

/** `YYYY-MM-DD` of a local date. */
export function localDate(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

/** The date `days` after `start` (`YYYY-MM-DD`, local). */
export function shiftDate(start: string, days: number): string {
  const [y, m, d] = start.split("-").map(Number);
  const t = new Date(y, m - 1, d);
  t.setDate(t.getDate() + days);
  return localDate(t);
}
