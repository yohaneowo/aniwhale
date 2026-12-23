import { ChevronLeftIcon, ChevronRightIcon, RefreshCwIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { localDate } from "@/lib/member";
import type { CalendarItem, MemberCalendar } from "@/lib/member-types";

type Props = {
  cal: MemberCalendar | null;
  error: string | null;
  busy: boolean;
  /** start `YYYY-MM-DD`; refresh asks admin even when the hour's cache is fresh */
  onLoad: (start: string, refresh: boolean) => void;
  onShift: (days: number) => void;
};

/** `{date: items}` by the local day the episode airs, in order. */
export function groupByDay(items: CalendarItem[]): { day: string; items: CalendarItem[] }[] {
  const out: { day: string; items: CalendarItem[] }[] = [];
  for (const it of [...items].sort((a, b) => a.airs_at.localeCompare(b.airs_at))) {
    const d = new Date(it.airs_at);
    const day = Number.isNaN(d.getTime()) ? it.airs_at.slice(0, 10) : localDate(d);
    const last = out[out.length - 1];
    if (last && last.day === day) last.items.push(it);
    else out.push({ day, items: [it] });
  }
  return out;
}

/** "S1E9" (what is known of it). */
export function episodeLabel(it: Pick<CalendarItem, "season" | "episode">): string {
  const s = it.season !== null ? `S${it.season}` : "";
  const e = it.episode !== null ? `E${it.episode}` : "";
  return s + e;
}

function timeOf(airs_at: string): string {
  const d = new Date(airs_at);
  return Number.isNaN(d.getTime()) ? airs_at : d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

const WEEKDAY = ["日", "一", "二", "三", "四", "五", "六"];

function dayLabel(day: string): string {
  const [y, m, d] = day.split("-").map(Number);
  const t = new Date(y, m - 1, d);
  const today = localDate(new Date()) === day ? "（今天）" : "";
  return `${m}/${d} 週${WEEKDAY[t.getDay()] ?? ""}${today}`;
}

/** 追番日曆: the member's Trakt calendar as the website shows it (read-only, from admin). */
export function MemberCalendarView({ cal, error, busy, onLoad, onShift }: Props) {
  const days = cal ? groupByDay(cal.window.items) : [];
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-lg font-semibold">追番日曆</h2>
        <span className="text-xs text-muted-foreground">
          你在網站綁的 Trakt 帳號接下來要播的集數（來源 Trakt，動畫以 AniList 校正播出時間；唯讀，一小時內快取）
          {cal && ` · ${new Date(cal.fetched_at).toLocaleString()}`}
        </span>
        <span className="ml-auto flex items-center gap-1">
          <Button variant="outline" size="sm" disabled={busy} onClick={() => onShift(-7)} aria-label="前 7 天">
            <ChevronLeftIcon /> 前 7 天
          </Button>
          <Button variant="outline" size="sm" disabled={busy} onClick={() => onShift(7)} aria-label="後 7 天">
            後 7 天 <ChevronRightIcon />
          </Button>
          <Button variant="outline" size="sm" disabled={busy || !cal} onClick={() => cal && onLoad(cal.start, true)}>
            <RefreshCwIcon /> 重新整理
          </Button>
        </span>
      </div>
      {cal && (
        <p className="text-sm text-muted-foreground">
          {cal.start} 起 {cal.days} 天
          {cal.stale && <span className="text-destructive">，連不上伺服器，顯示上次的資料{cal.error ? `：${cal.error}` : ""}</span>}
        </p>
      )}
      {error && <p className="text-sm text-destructive">{error}</p>}
      {!cal && !error && <p className="text-sm text-muted-foreground">讀取中…</p>}
      {cal && days.length === 0 && <p className="text-sm text-muted-foreground">這幾天沒有要播的集數。</p>}
      {days.map((d) => (
        <section key={d.day} className="flex flex-col gap-2">
          <h3 className="font-medium">
            {dayLabel(d.day)} <span className="text-xs text-muted-foreground">{d.items.length} 集</span>
          </h3>
          <ul className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
            {d.items.map((it, i) => (
              <li key={`${it.airs_at}-${it.show_title}-${i}`} className="flex gap-3 rounded-lg border p-2 text-sm">
                <div className="h-20 w-14 shrink-0 overflow-hidden rounded bg-muted">
                  {it.poster && <img src={it.poster} alt="" loading="lazy" className="size-full object-cover" />}
                </div>
                <div className="flex min-w-0 flex-col gap-0.5">
                  <span className="truncate font-medium" title={it.show_original_title ?? it.show_title}>
                    {it.show_title}
                  </span>
                  <span className="text-muted-foreground">
                    {timeOf(it.airs_at)} · {episodeLabel(it)}
                    {it.episode_title ? ` ${it.episode_title}` : ""}
                  </span>
                  <span className="text-xs text-muted-foreground">
                    {it.is_anime ? "動畫" : "影集"} · 時間來源 {it.source === "anilist" ? "AniList" : "Trakt"}
                  </span>
                </div>
              </li>
            ))}
          </ul>
        </section>
      ))}
    </div>
  );
}
