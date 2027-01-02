import { useLayoutEffect, useState } from "react";
import { RefreshCwIcon } from "lucide-react";
import { cn } from "cn";
import { AirCard, useAddWork, weekdayOf } from "@/components/air-card";
import { PageHeader, SectionTitle } from "@/components/page";
import { Button } from "@/components/ui/button";
import { Segmented } from "@/components/ui/segmented";
import { api, errorText } from "@/lib/api";
import type { Calendar } from "@/lib/types";

/** 0 = the whole week */
const WEEK = 0;

// Bangumi's weekly airing calendar, read-only. Adding a work only creates a local shelf entry.
export function CalendarPage() {
  const [cal, setCal] = useState<Calendar | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(true);
  const [reload, setReload] = useState(0);
  const today = weekdayOf(new Date());
  const [day, setDay] = useState(today);
  const { added, failures, adding, add } = useAddWork();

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

  // a day Bangumi lists nothing for shows the whole week
  const picked = cal?.days.filter((d) => d.weekday === day && d.items.length > 0) ?? [];
  const days = picked.length > 0 ? picked : (cal?.days ?? []);
  const status = !cal
    ? null
    : busy
      ? "正在更新，顯示上次的資料"
      : error
        ? "更新失敗，顯示上次的資料"
        : cal.stale
          ? "連不上 Bangumi，顯示上次的資料"
          : null;
  return (
    <div className="flex flex-col gap-7">
      <PageHeader title="時間表" note={<span role="status" className="text-xs text-muted-foreground">{status ?? "資料來自 Bangumi"}</span>}>
        <Button variant="outline" size="icon" aria-label="重新整理" title={cal ? `重新整理（上次 ${new Date(cal.fetched_at).toLocaleString()}）` : "重新整理"} disabled={busy} onClick={refresh}>
          <RefreshCwIcon className={cn(busy && "animate-spin")} />
        </Button>
      </PageHeader>
      {cal && (
        <Segmented
          label="星期"
          value={picked.length > 0 ? day : WEEK}
          onChange={setDay}
          items={[...cal.days.map((d) => ({ value: d.weekday, label: d.weekday === today ? "今天" : d.label })), { value: WEEK, label: "整週" }]}
        />
      )}
      {error && <p className="text-destructive">{error}</p>}
      {!cal && !error && <p className="text-muted-foreground">讀取中…</p>}
      {days.map((d) => (
        <section key={d.weekday} className="flex flex-col gap-4">
          <SectionTitle>
            {d.label}
            <span className="ml-2 text-sm font-normal tracking-normal text-muted-foreground">{d.items.length} 部</span>
          </SectionTitle>
          <ul className="poster-grid">
            {d.items.map((it) => (
              <li key={it.id}>
                <AirCard item={it} added={added[it.id]} failure={failures[it.id]} adding={adding.has(it.id)} onAdd={add} />
              </li>
            ))}
          </ul>
        </section>
      ))}
    </div>
  );
}
