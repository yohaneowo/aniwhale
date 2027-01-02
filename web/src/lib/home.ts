import type { DayRow, RatingsDist, ResumeRow } from "@/lib/stats-types";
import type { ShelfItem } from "@/lib/types";

/** One thing the home page can show large: a stopped episode, or a work on 「在看」. */
export type HomeEntry = { key: string; item: ShelfItem | null; resume: ResumeRow | null };

const QUEUE = 8;

/**
 * What 「換一部」 goes through: works stopped midway, newest first, one entry a work; then files that belong
 * to no work; then the other works on 「在看」.
 */
export function homeQueue(items: ShelfItem[], resume: ResumeRow[]): HomeEntry[] {
  const byId = new Map(items.map((it) => [it.work.id, it]));
  const seen = new Set<number>();
  const works: HomeEntry[] = [];
  const loose: HomeEntry[] = [];
  for (const r of [...resume].sort((a, b) => b.updated_at.localeCompare(a.updated_at))) {
    const item = r.work_id === null ? undefined : byId.get(r.work_id);
    if (!item) loose.push({ key: `${r.source.kind}-${r.source.kind === "file" ? r.source.file_id : r.source.item_id}`, item: null, resume: r });
    else if (!seen.has(item.work.id)) {
      seen.add(item.work.id);
      works.push({ key: `work-${item.work.id}`, item, resume: r });
    }
  }
  const rest = items.filter((it) => it.work.shelf === "watching" && !seen.has(it.work.id)).map((item): HomeEntry => ({ key: `work-${item.work.id}`, item, resume: null }));
  return [...works, ...loose, ...rest].slice(0, QUEUE);
}

export function parseDay(iso: string): Date {
  const [y, m, d] = iso.split("-").map(Number);
  return new Date(y, m - 1, d);
}

/** This week (Monday to Sunday; null = still to come) and last week, out of the last 14 days. */
export function weekOf(days: DayRow[]): { days: (number | null)[]; total: number; last: number } {
  if (days.length === 0) return { days: Array<null>(7).fill(null), total: 0, last: 0 };
  const passed = ((parseDay(days[days.length - 1].date).getDay() + 6) % 7) + 1;
  const sum = (rows: DayRow[]) => rows.reduce((n, d) => n + d.episodes, 0);
  const week = days.slice(-passed);
  return {
    days: Array.from({ length: 7 }, (_, i) => week[i]?.episodes ?? null),
    total: sum(week),
    last: sum(days.slice(0, -passed).slice(-7)),
  };
}

/** "12/20" for the first day shown and the first of a month, else "21"; the last one is today. */
export function dayLabel(days: DayRow[], i: number): string {
  if (i === days.length - 1) return "今天";
  const d = parseDay(days[i].date);
  return i === 0 || d.getDate() === 1 ? `${d.getMonth() + 1}/${d.getDate()}` : String(d.getDate());
}

/** The mean of the ratings, "7.4"; null while there are too few to say. */
export function ratingMean(r: RatingsDist): string | null {
  if (!r.enough || r.total === 0) return null;
  return (r.counts.reduce((sum, c, i) => sum + c * (i + 1), 0) / r.total).toFixed(1);
}
