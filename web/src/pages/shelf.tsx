import { type ComponentProps, memo, useEffect, useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { api, errorText } from "@/lib/api";
import { groupShelf, MAP_STATUS, SHELF_LABEL, workTitle } from "@/lib/format";
import { useNav } from "@/lib/nav";
import type { Shelf, ShelfItem } from "@/lib/types";
import type { ShelfMedia } from "@/lib/media-types";

const TABS: (Shelf | "none")[] = ["watching", "want", "watched", "none"];
// Measure the last six rows even at five columns so jumping to End doesn't reveal extra rows of badges.
const EAGER_TAIL = 30;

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

function shelfBadges(it: ShelfItem, media: ShelfMedia | undefined) {
  const badges: { label: string; variant: ComponentProps<typeof Badge>["variant"] }[] = [
    { label: `${it.watched}/${it.work.eps ?? "?"} 集`, variant: "secondary" },
  ];
  if (it.files > 0) badges.push({ label: `本機 ${it.files}`, variant: "outline" });
  for (const label of shelfMediaBadges(media)) badges.push({ label, variant: "outline" });
  const status = it.mapping_status ? MAP_STATUS[it.mapping_status] : null;
  if (status) badges.push({ label: status.label, variant: status.tone === "warn" ? "destructive" : "outline" });
  if (it.pending_plan) badges.push({ label: "待確認寫入", variant: "default" });
  return badges;
}

function ShelfGrid({ items, media }: { items: ShelfItem[]; media: Record<string, ShelfMedia> }) {
  const { go } = useNav();
  if (items.length === 0) return <p className="text-sm text-muted-foreground">這一格沒有作品。</p>;
  return (
    <ul className="grid grid-cols-2 gap-4 sm:grid-cols-3 lg:grid-cols-5">
      {items.map((it, index) => {
        const title = workTitle(it.work);
        const badges = shelfBadges(it, media[String(it.work.id)]);
        // Only defer badge layout. Keep the responsive cover and title in flow and
        // reserve one to three h-5 rows with gap-1 until the browser measures them.
        const badgeHeight =
          badges.length <= 2
            ? "[contain-intrinsic-block-size:auto_1.25rem]"
            : badges.length <= 5
              ? "[contain-intrinsic-block-size:auto_2.75rem]"
              : "[contain-intrinsic-block-size:auto_4.25rem] @min-[15rem]:[contain-intrinsic-block-size:auto_2.75rem]";
        return (
          <li key={it.work.id}>
            <button
              type="button"
              // Skipped badges may be absent from the browser's computed accessible name.
              aria-label={[title, ...badges.map((b) => b.label)].join(" ")}
              onClick={() => go({ page: "work", workId: it.work.id })}
              className="@container group flex w-full flex-col gap-2 text-left"
            >
              <div className="aspect-[3/4] w-full overflow-hidden rounded-lg border bg-muted">
                {it.work.image_url && (
                  <img src={it.work.image_url} alt="" loading="lazy" className="size-full object-cover transition-transform group-hover:scale-[1.02]" />
                )}
              </div>
              <span className="line-clamp-2 text-sm font-medium">{title}</span>
              <span className={`flex flex-wrap gap-1 ${index < items.length - EAGER_TAIL ? `[content-visibility:auto] ${badgeHeight}` : ""}`}>
                {badges.map(({ label, variant }) => (
                  <Badge key={label} variant={variant}>
                    {label}
                  </Badge>
                ))}
              </span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}
