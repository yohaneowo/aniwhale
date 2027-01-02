import { cn } from "cn";
import { Poster, ProgressBar, WorkTitleText } from "@/components/page";
import { MAP_STATUS, workTitle } from "@/lib/format";
import type { ShelfMedia } from "@/lib/media-types";
import { type ProgressMap, watchedOf } from "@/lib/progress";
import type { ShelfItem } from "@/lib/types";

/** What can be played without searching: files here and finished downloads, then the unfinished ones and danmaku. */
export function shelfMediaLabels(files: number, m: ShelfMedia | undefined): string[] {
  const out: string[] = [];
  if (files > 0) out.push(`本機 ${files}`);
  if (!m) return out;
  if (m.cached) out.push(`快取 ${m.cached}`);
  if (m.bt > m.cached) out.push(`BT ${m.bt - m.cached}`);
  if (m.danmaku) out.push(`彈幕 ${m.danmaku}`);
  return out;
}

/** A work on the shelf: poster, title, the owner's score, how far it is, and the one thing that needs the owner, if any. */
export function WorkCard({ item, media, progress, onOpen }: { item: ShelfItem; media?: ShelfMedia; progress: ProgressMap; onOpen: (workId: number) => void }) {
  const { text, percent } = watchedOf(item, progress);
  const status = item.mapping_status ? MAP_STATUS[item.mapping_status] : null;
  const sources = shelfMediaLabels(item.files, media);
  const attention = item.pending_plan ? "待確認寫入" : status?.tone === "warn" ? status.label : null;
  const label = [workTitle(item.work), item.rating !== null ? `評分 ${item.rating} 分` : "還沒評分", text, ...sources, ...(status ? [status.label] : []), ...(item.pending_plan ? ["待確認寫入"] : [])].join(" ");
  return (
    <button
      type="button"
      aria-label={label}
      title={sources.length > 0 ? sources.join(" · ") : undefined}
      onClick={() => onOpen(item.work.id)}
      className="group flex w-full items-stretch gap-5 border-t pt-4.5 text-left outline-none transition-colors hover:border-foreground/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-6 focus-visible:ring-offset-background"
    >
      <Poster src={item.work.image_url} className="w-[61%] shrink-0" />
      <span className="flex min-w-0 flex-1 flex-col">
        {/* "… 第二季" breaks at its space; a title without one breaks anywhere, in even lines */}
        <WorkTitleText work={item.work} className={cn("line-clamp-4 text-base leading-[1.45] font-semibold text-balance", workTitle(item.work).includes(" ") && "break-keep wrap-anywhere")} />
        <span className="mt-auto flex flex-col gap-2.5 pt-3">
          {item.rating !== null ? <span className="num text-[2.625rem]">{item.rating}</span> : <span className="text-xs text-muted-foreground">還沒評分</span>}
          <span className="text-xs text-muted-foreground tabular-nums">{text}</span>
          {attention && <span className="text-xs text-warn">{attention}</span>}
          <ProgressBar percent={percent} />
        </span>
      </span>
    </button>
  );
}
