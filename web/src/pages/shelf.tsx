import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { SearchIcon } from "lucide-react";
import { Ambient } from "@/components/hero";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Segmented } from "@/components/ui/segmented";
import { WorkCard } from "@/components/work-card";
import { api, errorText } from "@/lib/api";
import { groupShelf, SHELF_LABEL } from "@/lib/format";
import type { ShelfMedia } from "@/lib/media-types";
import { useNav } from "@/lib/nav";
import { type ProgressMap, progressMap } from "@/lib/progress";
import type { Shelf, ShelfItem } from "@/lib/types";

type Tab = Shelf | "none";
const TABS: Tab[] = ["watching", "want", "watched", "none"];

/** Works whose Chinese or original title has the text. */
export function filterShelf(items: ShelfItem[], query: string): ShelfItem[] {
  const q = query.trim().toLowerCase();
  if (!q) return items;
  return items.filter((it) => it.work.name.toLowerCase().includes(q) || it.work.name_cn.toLowerCase().includes(q));
}

export const ShelfPage = memo(function ShelfPage() {
  const { go } = useNav();
  const [items, setItems] = useState<ShelfItem[] | null>(null);
  const [media, setMedia] = useState<Record<string, ShelfMedia>>({});
  const [progress, setProgress] = useState<ProgressMap>(new Map());
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<Tab>("watching");
  const [query, setQuery] = useState("");
  // after 再試一次 the slower answers of the first try no longer count
  const round = useRef(0);
  const load = () => {
    const mine = ++round.current;
    const latest = <T,>(use: (v: T) => void) => (v: T) => {
      if (mine === round.current) use(v);
    };
    setError(null);
    api.shelf().then(latest(setItems), latest((e: unknown) => setError(errorText(e))));
    api.shelfMedia().then(latest(setMedia), () => undefined);
    api.statsDashboard("season", "shelf").then(latest((v) => setProgress(progressMap(v.dashboard.progress))), () => undefined);
  };
  useEffect(load, []);
  const open = useCallback((workId: number) => go({ page: "work", workId }), [go]);
  const searching = query.trim() !== "";
  const groups = useMemo(() => groupShelf(items ?? []), [items]);
  const shown = useMemo(() => (searching ? filterShelf(items ?? [], query) : groups[tab]), [searching, items, query, groups, tab]);

  if (error)
    return (
      <div role="alert" className="flex items-center gap-3">
        讀不到書架：{error}
        <Button variant="outline" size="sm" onClick={load}>再試一次</Button>
      </div>
    );
  if (!items) return <p className="text-muted-foreground">讀取中…</p>;
  if (items.length === 0)
    return (
      <div className="flex flex-col items-start gap-4 py-10">
        <p className="text-xl font-semibold">書架還是空的</p>
        <Button onClick={() => go({ page: "calendar" })}>看這一季的新番</Button>
      </div>
    );
  return (
    <div className="flex flex-col gap-9">
      <Ambient src={shown.find((it) => it.work.image_url)?.work.image_url} />
      <div className="flex flex-wrap items-center gap-x-8 gap-y-3">
        <Segmented
          label="書架分類"
          value={searching ? ("" as Tab) : tab}
          onChange={(t) => {
            setQuery("");
            setTab(t);
          }}
          items={TABS.map((t) => ({
            value: t,
            label: (
              <>
                {t === "none" ? "未分類" : SHELF_LABEL[t]} <span className="ml-0.5 tabular-nums">{groups[t].length}</span>
              </>
            ),
          }))}
        />
        <label className="relative ml-auto w-64 max-w-full">
          <SearchIcon aria-hidden="true" className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input type="search" aria-label="搜尋書架" placeholder="搜尋書架" className="rounded-none border-0 border-b border-border bg-transparent pl-9 focus-visible:border-foreground focus-visible:ring-0" value={query} onChange={(e) => setQuery(e.target.value)} />
        </label>
      </div>
      {shown.length === 0 ? (
        <p className="py-6 text-muted-foreground">{searching ? `書架上沒有「${query.trim()}」。` : "這裡還沒有作品。"}</p>
      ) : (
        <ul className="shelf-grid">
          {shown.map((it) => (
            <li key={it.work.id}>
              <WorkCard item={it} media={media[String(it.work.id)]} progress={progress} onOpen={open} />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
});
