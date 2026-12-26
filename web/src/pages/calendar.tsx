import { useLayoutEffect, useState } from "react";
import { RefreshCwIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { api, errorText } from "@/lib/api";
import { workTitle } from "@/lib/format";
import { useSending } from "@/lib/sending";
import type { Calendar, CalendarItem } from "@/lib/types";

// Bangumi's weekly airing calendar, read-only. Adding a work only creates a local shelf entry.
export function CalendarPage() {
  const [cal, setCal] = useState<Calendar | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(true);
  const [reload, setReload] = useState(0);
  const [added, setAdded] = useState<Record<number, string>>({});
  const [failures, setFailures] = useState<Record<number, string>>({});
  // the shelf cannot change while Trakt is being written to
  const sending = useSending();

  // Invalidate pending answers synchronously on unmount, before they can start another IPC.
  useLayoutEffect(() => {
    let active = true;
    // Skip the discarded mount in Strict Mode, including its initial IPC.
    queueMicrotask(async () => {
      if (!active) return;
      try {
        const first = await api.calendar(reload ? "refresh" : "load");
        if (!active) return;
        setCal(first);
        if (!reload && first.stale) {
          const updated = await api.calendar("revalidate");
          if (active) setCal(updated);
        }
      } catch (e) {
        if (active) setError(errorText(e));
      } finally {
        if (active) setBusy(false);
      }
    });
    return () => {
      active = false;
    };
  }, [reload]);

  const refresh = () => {
    setBusy(true);
    setError(null);
    setReload((n) => n + 1);
  };

  const add = async (it: CalendarItem, shelf: "want" | "watching") => {
    setFailures((a) => ({ ...a, [it.id]: "" }));
    try {
      await api.addWork(it.id, shelf);
      setAdded((a) => ({ ...a, [it.id]: shelf === "want" ? "已加入想看" : "已加入在看" }));
    } catch (e) {
      setFailures((a) => ({ ...a, [it.id]: errorText(e) }));
    }
  };

  const today = ((new Date().getDay() + 6) % 7) + 1; // Bangumi: 1 = Monday
  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-center gap-3">
        <h1 className="text-xl font-semibold">新番時間表</h1>
        <span role="status" className="text-xs text-muted-foreground">
          來源 Bangumi（唯讀）{cal && ` · ${new Date(cal.fetched_at).toLocaleString()}`}
          {cal && busy && " · 正在更新，顯示上次的資料"}
          {cal && error && " · 更新失敗，顯示上次的資料"}
          {cal?.stale && !busy && !error && " · 連不上 Bangumi，顯示上次的資料"}
        </span>
        <Button variant="outline" size="sm" className="ml-auto" disabled={busy} onClick={refresh}>
          <RefreshCwIcon /> 重新整理
        </Button>
      </div>
      {error && <p className="text-sm text-destructive">{error}</p>}
      {!cal && !error && <p className="text-sm text-muted-foreground">讀取中…</p>}
      {cal?.days.map((d) => (
        <section key={d.weekday} className="flex flex-col gap-2">
          <h2 className={d.weekday === today ? "font-semibold" : "font-medium text-muted-foreground"}>
            {d.label}
            {d.weekday === today && "（今天）"} <span className="text-xs text-muted-foreground">{d.items.length} 部</span>
          </h2>
          <ul className="grid grid-cols-2 gap-3 sm:grid-cols-4 lg:grid-cols-6">
            {d.items.map((it) => (
              <li key={it.id} className="flex flex-col gap-1.5 text-sm">
                <div className="aspect-[3/4] overflow-hidden rounded-lg border bg-muted">
                  {it.image && <img src={it.image} alt="" loading="lazy" className="size-full object-cover" />}
                </div>
                <span className="line-clamp-2 font-medium">{workTitle(it)}</span>
                <span className="text-xs text-muted-foreground">
                  {it.air_date ?? ""}
                  {it.score ? ` · ${it.score.toFixed(1)}` : ""}
                </span>
                {failures[it.id] && <span role="alert" className="text-xs text-destructive">{failures[it.id]}</span>}
                {added[it.id] ? (
                  <span className="text-xs text-muted-foreground">{added[it.id]}</span>
                ) : (
                  <span className="flex gap-1">
                    <Button size="xs" variant="outline" disabled={sending} onClick={() => add(it, "want")}>
                      想看
                    </Button>
                    <Button size="xs" variant="outline" disabled={sending} onClick={() => add(it, "watching")}>
                      在看
                    </Button>
                  </span>
                )}
              </li>
            ))}
          </ul>
        </section>
      ))}
    </div>
  );
}
