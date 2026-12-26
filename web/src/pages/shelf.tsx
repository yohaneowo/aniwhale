import { memo, useEffect, useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { api, errorText } from "@/lib/api";
import { groupShelf, MAP_STATUS, SHELF_LABEL, workTitle } from "@/lib/format";
import { useNav } from "@/lib/nav";
import type { Shelf, ShelfItem } from "@/lib/types";
import type { ShelfMedia } from "@/lib/media-types";

const TABS: (Shelf | "none")[] = ["watching", "want", "watched", "none"];

export const ShelfPage = memo(function ShelfPage() {
  const [items, setItems] = useState<ShelfItem[] | null>(null);
  const [media, setMedia] = useState<Record<string, ShelfMedia>>({});
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    api.shelf().then(setItems).catch((e) => setError(errorText(e)));
    api.shelfMedia().then(setMedia).catch(() => undefined);
  }, []);
  if (error) return <p className="text-sm text-destructive">{error}</p>;
  if (!items) return <p className="text-sm text-muted-foreground">讀取中…</p>;
  const groups = groupShelf(items);
  return (
    <div className="flex flex-col gap-4">
      <h1 className="text-xl font-semibold">書架</h1>
      {items.length === 0 && (
        <p className="text-sm text-muted-foreground">書架是空的。到「新番時間表」把作品加進來，或在「本機影片」加入資料夾。</p>
      )}
      <Tabs defaultValue="watching">
        <TabsList>
          {TABS.map((t) => (
            <TabsTrigger key={t} value={t}>
              {t === "none" ? "未分類" : SHELF_LABEL[t]} <span className="ml-1 text-muted-foreground">{groups[t].length}</span>
            </TabsTrigger>
          ))}
        </TabsList>
        {TABS.map((t) => (
          <TabsContent key={t} value={t} className="pt-3">
            <ShelfGrid items={groups[t]} media={media} />
          </TabsContent>
        ))}
      </Tabs>
    </div>
  );
});

/** Sources and danmaku of a work on the shelf, as badges. */
export function shelfMediaBadges(m: ShelfMedia | undefined): string[] {
  if (!m) return [];
  const out: string[] = [];
  if (m.cached) out.push(`快取 ${m.cached}`);
  if (m.bt > m.cached) out.push(`BT ${m.bt - m.cached}`);
  if (m.danmaku) out.push(`彈幕 ${m.danmaku}`);
  return out;
}

function ShelfGrid({ items, media }: { items: ShelfItem[]; media: Record<string, ShelfMedia> }) {
  const { go } = useNav();
  if (items.length === 0) return <p className="text-sm text-muted-foreground">這一格沒有作品。</p>;
  return (
    <ul className="grid grid-cols-2 gap-4 sm:grid-cols-3 lg:grid-cols-5">
      {items.map((it) => {
        const status = it.mapping_status ? MAP_STATUS[it.mapping_status] : null;
        return (
          <li key={it.work.id}>
            <button type="button" onClick={() => go({ page: "work", workId: it.work.id })} className="group flex w-full flex-col gap-2 text-left">
              <div className="aspect-[3/4] w-full overflow-hidden rounded-lg border bg-muted">
                {it.work.image_url && (
                  <img src={it.work.image_url} alt="" loading="lazy" className="size-full object-cover transition-transform group-hover:scale-[1.02]" />
                )}
              </div>
              <span className="line-clamp-2 text-sm font-medium">{workTitle(it.work)}</span>
              <span className="flex flex-wrap gap-1">
                <Badge variant="secondary">
                  {it.watched}/{it.work.eps ?? "?"} 集
                </Badge>
                {it.files > 0 && <Badge variant="outline">本機 {it.files}</Badge>}
                {shelfMediaBadges(media[String(it.work.id)]).map((b) => (
                  <Badge key={b} variant="outline">
                    {b}
                  </Badge>
                ))}
                {status && <Badge variant={status.tone === "warn" ? "destructive" : "outline"}>{status.label}</Badge>}
                {it.pending_plan && <Badge>待確認寫入</Badge>}
              </span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}
