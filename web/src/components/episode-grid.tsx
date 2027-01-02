import { memo, useRef, useState } from "react";
import { cn } from "cn";
import { Segmented } from "@/components/ui/segmented";
import { type CacheResume, CHUNK, episodeChunks, episodePercent, playables } from "@/lib/episodes";
import type { WorkMedia } from "@/lib/media-types";
import type { EpisodeRow } from "@/lib/types";

/**
 * Every episode as a number under a line (Bangumi gives no episode titles here): watched, how far, and whether
 * it can be played now. One is selected and its details are below. One tab stop; the arrow keys move inside.
 */
export const EpisodeGrid = memo(function EpisodeGrid({ episodes, media, resume, selected, onSelect }: { episodes: EpisodeRow[]; media: WorkMedia | null; resume: CacheResume; selected: number; onSelect: (ep: number) => void }) {
  const list = useRef<HTMLUListElement>(null);
  const chunks = episodeChunks(episodes);
  const index = Math.max(0, episodes.findIndex((e) => e.ep === selected));
  const [picked, setPicked] = useState<{ chunk: number; selected: number } | null>(null);
  // a page turned by hand lasts until another episode is selected
  const chunk = picked && picked.selected === selected && picked.chunk < chunks.length ? picked.chunk : Math.floor(index / CHUNK);
  const shown = chunks[chunk]?.items ?? [];
  const tabStop = shown.some((e) => e.ep === selected) ? selected : shown[0]?.ep;

  const onKeyDown = (ev: React.KeyboardEvent) => {
    const tiles = [...(list.current?.querySelectorAll<HTMLButtonElement>("button") ?? [])];
    const at = tiles.indexOf(document.activeElement as HTMLButtonElement);
    if (at < 0) return;
    const columns = Math.max(1, tiles.filter((t) => t.offsetTop === tiles[0].offsetTop).length);
    const step: Record<string, number> = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -columns, ArrowDown: columns, Home: -at, End: tiles.length - 1 - at };
    if (!(ev.key in step)) return;
    ev.preventDefault();
    const next = tiles[at + step[ev.key]];
    if (!next) return;
    next.focus();
    onSelect(Number(next.dataset.ep));
  };

  return (
    <div className="flex flex-col gap-4">
      {chunks.length > 1 && <Segmented label="集數範圍" value={chunk} items={chunks} onChange={(c) => setPicked({ chunk: c, selected })} />}
      <ul ref={list} aria-label="集數" onKeyDown={onKeyDown} className="grid grid-cols-[repeat(auto-fill,minmax(5.5rem,1fr))] gap-x-4.5 gap-y-5">
        {shown.map((e) => {
          const ready = playables(e, media?.episodes[String(e.ep)], media?.bt_enabled ?? false, resume).some((p) => p.ready);
          const percent = episodePercent(e, resume);
          const active = e.ep === selected;
          return (
            <li key={e.ep}>
              <button
                type="button"
                data-ep={e.ep}
                tabIndex={e.ep === tabStop ? 0 : -1}
                aria-pressed={active}
                aria-label={[`第 ${e.ep} 集`, e.watched ? "看過" : percent > 0 ? `看到 ${Math.round(percent)}%` : null, ready ? "可以播放" : null].filter(Boolean).join("，")}
                onClick={() => onSelect(e.ep)}
                className={cn(
                  "group relative flex h-[4.25rem] w-full items-start justify-between border-t pt-2.5 text-left outline-none transition-colors hover:border-foreground/70 focus-visible:ring-2 focus-visible:ring-ring/60",
                  active && "border-foreground",
                )}
              >
                {percent > 0 && <span aria-hidden="true" className="absolute -top-px left-0 h-[3px] bg-foreground" style={{ width: `${percent}%` }} />}
                <span className={cn("num text-[2rem] transition-colors group-hover:text-foreground", active ? "text-foreground" : e.watched ? "text-foreground/40" : ready || percent > 0 ? "text-foreground" : "text-foreground/65")}>{e.ep}</span>
                <span aria-hidden="true" className="pt-1.5 text-xs text-muted-foreground">
                  {e.watched ? "看過" : ready ? "可看" : ""}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
});
