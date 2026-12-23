// Phase 3b: words and small numbers for the 統計 page (the numbers themselves come from Rust).
import { formatTime } from "@/lib/format";
import type { Bar, ProgressRow, ResumeRow, StalledRow, StatsRange, StatsRefresh, StatsScope, SyncState } from "@/lib/stats-types";

export const RANGES: { range: StatsRange; label: string }[] = [
  { range: "week", label: "本週" },
  { range: "season", label: "本季" },
  { range: "year", label: "今年" },
  { range: "all", label: "全部" },
];

export const SCOPE_LABEL: Record<StatsScope, string> = { shelf: "書架上已對照的番", all_trakt: "全部 Trakt 歷史" };

/** "比上季 +8" / "比上季 −1" / "和上季一樣"; nothing for 全部. */
export function compareText(current: number, previous: number | null, label: string | null): string | null {
  if (previous === null || label === null) return null;
  const d = current - previous;
  if (d === 0) return `和${label}一樣`;
  return `比${label} ${d > 0 ? "+" : "−"}${Math.abs(d)}`;
}

/** The small print beside 看了 N 集. */
export function episodesNote(rewatches: number, movies: number): string {
  const parts: string[] = [];
  if (rewatches > 0) parts.push(`含重看 ${rewatches} 次`);
  if (movies > 0) parts.push(`另有電影 ${movies} 部`);
  return parts.join("，");
}

/** A bar's height in percent of the tallest (an empty chart draws nothing). */
export function barHeights(bars: Bar[]): number[] {
  const max = Math.max(0, ...bars.map((b) => b.count));
  return bars.map((b) => (max === 0 ? 0 : Math.round((b.count / max) * 100)));
}

/**
 * The bar whose details are open, if it still exists: the range changed under an open bar (13 weekly
 * bars, then one yearly bar) and the old index pointed past the end — which took the whole page down
 * on the real machine (the first 3b run).
 */
export function openBar(bars: Bar[], open: number | null): Bar | undefined {
  return open === null ? undefined : bars[open];
}

/** "3/12 · 落後 2 集 · 還有 1 集待同步 · Trakt 還沒收錄 1 集" */
export function progressText(p: ProgressRow): string {
  const parts = [`${p.watched}/${p.total ?? "?"}`];
  if (!p.counted) parts.push("對照未定，不計入總數");
  else if (p.behind !== null) parts.push(p.behind > 0 ? `落後 ${p.behind} 集` : "跟上");
  if (p.pending > 0) parts.push(`還有 ${p.pending} 集待同步`);
  // 3b fix 1 (H5): an airing work's episode Trakt has not listed yet waits for Trakt, not for 待確認寫入
  if (p.unlisted > 0) parts.push(`Trakt 還沒收錄 ${p.unlisted} 集`);
  return parts.join(" · ");
}

/** 3b fix 1 (H8): how old the aired list behind 落後 is — "已播集數是 11/20 14:05 讀到的" (null when unknown). */
export function airedAsOfText(p: ProgressRow): string | null {
  if (!p.aired_as_of || p.aired === null) return null;
  const at = new Date(p.aired_as_of);
  if (Number.isNaN(at.getTime())) return null;
  return `已播 ${p.aired} 集是 ${at.getMonth() + 1}/${at.getDate()} ${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")} 從 Trakt 讀到的`;
}

/** The progress bar's fill, 0–100 (what Trakt has; pending episodes are drawn apart). */
export function progressPercent(p: ProgressRow): { watched: number; pending: number } {
  if (!p.total) return { watched: 0, pending: 0 };
  const pct = (n: number) => Math.min(100, Math.round((n / p.total!) * 100));
  const watched = pct(p.watched);
  return { watched, pending: Math.max(0, pct(p.watched + p.pending) - watched) };
}

export function stalledText(s: StalledRow): string {
  return `停在 ${s.watched}/${s.total ?? "?"}，${s.days} 天沒看`;
}

export function resumeText(r: ResumeRow): string {
  const ep = r.episode !== null ? `第 ${r.episode} 集` : "";
  const at = `停在 ${formatTime(r.position_sec)}${r.duration_sec ? ` / ${formatTime(r.duration_sec)}` : ""}`;
  return [r.title, ep, at].filter(Boolean).join(" ");
}

/** "同步於 11/29 21:30" and the like. */
export function syncText(s: SyncState): string {
  if (s.state === "not_logged_in") return "還沒登入 Trakt：登入後可讀取觀看紀錄（下面只有本機的進度）";
  if (s.state === "never") return "還沒讀過 Trakt 的觀看紀錄：連線後可讀取";
  const at = s.fetched_at ? new Date(s.fetched_at) : null;
  const when = at && !Number.isNaN(at.getTime()) ? `${at.getMonth() + 1}/${at.getDate()} ${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}` : "";
  const skipped = s.skipped > 0 ? `，${s.skipped} 筆看不懂、沒算` : "";
  return `同步於 ${when}（${s.items} 筆紀錄${skipped}）`;
}

/** A range and a scope: what a dashboard is of, or what the toolbar selects. */
export type Selection = { range: StatsRange; scope: StatsScope };

/** The newest `stats_dashboard` request for the selection in the toolbar. */
export type BoardFetch = { state: "loading" } | { state: "failed"; error: string } | { state: "ok" };

export function rangeLabel(r: StatsRange): string {
  return RANGES.find((x) => x.range === r)?.label ?? r;
}

export function selectionText(s: Selection): string {
  return `${rangeLabel(s.range)}（${SCOPE_LABEL[s.scope]}）`;
}

/**
 * 3b fix 2 (review 2, H2): the one place that decides what is said above the board. `shown` is what the
 * board below is of — its own dashboard's range and scope, as the backend echoed them — or null while
 * there is no board; `selected` is the toolbar. Whatever happened to the request (on its way, failed,
 * answered, a re-read of the same selection), numbers of another selection than the toolbar's are
 * always named as that selection's, and a failure names the selection it failed for.
 */
export function boardNotice(fetch: BoardFetch, selected: Selection, shown: Selection | null): { text: string; reason: "loading" | "failed"; retry: boolean } | null {
  const other = shown !== null && (shown.range !== selected.range || shown.scope !== selected.scope);
  const sel = selectionText(selected);
  if (fetch.state === "failed") {
    if (shown === null) return { text: `讀不到${sel}的數字：${fetch.error}`, reason: "failed", retry: true };
    if (other) return { text: `讀不到${sel}的數字（${fetch.error}）。下面仍是${selectionText(shown)}的數字，不是${rangeLabel(selected.range)}的`, reason: "failed", retry: true };
    return { text: `重新讀取${sel}失敗（${fetch.error}）。下面是上次讀到的${sel}數字`, reason: "failed", retry: true };
  }
  // loading, or answered for another selection (the read of this one is about to start): the board is another selection's
  if (other) return { text: `正在讀取${sel}…下面仍是${selectionText(shown)}的數字`, reason: "loading", retry: false };
  return null;
}

/** What 重整 says it did. */
export function refreshMessage(r: StatsRefresh): string {
  switch (r.outcome) {
    case "not_logged_in":
      return "還沒登入 Trakt";
    case "throttled":
      return `剛問過 Trakt，${Math.ceil(r.next_in_secs / 60)} 分鐘後再問`;
    case "unchanged":
      return "Trakt 上沒有新的紀錄";
    case "updated":
      return `已從 Trakt 讀到 ${r.history} 筆觀看紀錄、${r.ratings} 筆評分`;
    case "session_changed":
      return "讀取途中 Trakt 的登入換了（登出、換帳號或重新登入），這次讀到的不算；重新讀取中";
  }
}

/** The 待同步 / 待對照 card's line. */
export function pendingText(pendingSync: number, unmapped: number): string {
  const parts: string[] = [];
  if (pendingSync > 0) parts.push(`還有 ${pendingSync} 集待同步`);
  if (unmapped > 0) parts.push(`${unmapped} 部待對照`);
  return parts.length ? parts.join("，") : "都同步了";
}

/** The range's dates, "10/1 – 12/31". */
export function rangeDates(since: string | null, until: string | null): string {
  if (!since || !until) return "從有紀錄開始";
  const a = new Date(since);
  const b = new Date(new Date(until).getTime() - 1);
  if (Number.isNaN(a.getTime()) || Number.isNaN(b.getTime())) return "";
  const f = (d: Date) => `${d.getMonth() + 1}/${d.getDate()}`;
  return `${f(a)} – ${f(b)}`;
}
