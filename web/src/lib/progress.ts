import type { ProgressRow } from "@/lib/stats-types";
import type { ShelfItem } from "@/lib/types";

/** Progress rows of 「在看」 by work id (`stats_dashboard`). */
export type ProgressMap = ReadonlyMap<number, ProgressRow>;

export function progressMap(rows: ProgressRow[]): ProgressMap {
  return new Map(rows.map((r) => [r.work_id, r]));
}

/**
 * How far a work is, the same on every page. Trakt's count where the mapping is usable, because 落後 is
 * counted against it, plus what was watched here and is not on Trakt yet (the backend counts that in 落後,
 * so it is taken out again). Otherwise what this computer recorded.
 */
export function watchedOf(it: ShelfItem, progress: ProgressMap): { text: string; percent: number } {
  const p = progress.get(it.work.id);
  const counted = p?.counted ? p : null;
  const total = counted?.total ?? it.work.eps;
  const watched = counted ? counted.watched + counted.pending + counted.unlisted : it.watched;
  const parts = [`${watched}/${total ?? "?"} 集`];
  if (counted?.pending) parts.push(`${counted.pending} 集待同步`);
  const behind = counted?.behind ? Math.max(0, counted.behind - counted.pending) : 0;
  if (behind > 0) parts.push(`落後 ${behind} 集`);
  return { text: parts.join(" · "), percent: total ? Math.min(100, (watched / total) * 100) : 0 };
}
