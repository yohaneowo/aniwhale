import { useCallback, useRef, useState } from "react";
import { CheckIcon, PlusIcon, StarIcon } from "lucide-react";
import { Poster, WorkTitleText } from "@/components/page";
import { Button } from "@/components/ui/button";
import { api, errorText } from "@/lib/api";
import { useSending } from "@/lib/sending";
import type { CalendarItem } from "@/lib/types";

/** Adding an airing work to the shelf; it only creates a local entry. */
export function useAddWork() {
  const [added, setAdded] = useState<Record<number, string>>({});
  const [failures, setFailures] = useState<Record<number, string>>({});
  // one answer per work: both buttons wait for the first press
  const running = useRef(new Set<number>());
  const [adding, setAdding] = useState<ReadonlySet<number>>(new Set());
  const add = useCallback(async (it: CalendarItem, shelf: "want" | "watching") => {
    if (running.current.has(it.id)) return;
    running.current.add(it.id);
    setAdding(new Set(running.current));
    setFailures((a) => ({ ...a, [it.id]: "" }));
    try {
      await api.addWork(it.id, shelf);
      setAdded((a) => ({ ...a, [it.id]: shelf === "want" ? "已加入想看" : "已加入在看" }));
    } catch (e) {
      setFailures((a) => ({ ...a, [it.id]: errorText(e) }));
    } finally {
      running.current.delete(it.id);
      setAdding(new Set(running.current));
    }
  }, []);
  return { added, failures, adding, add };
}

/** Bangumi's weekday of a date: 1 = Monday. */
export const weekdayOf = (d: Date) => ((d.getDay() + 6) % 7) + 1;

/** "1/11 開播" for a work that has not started; nothing once it airs. */
export function startsNote(airDate: string | null, today = new Date()): string | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(airDate ?? "");
  if (!m) return null;
  const day = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
  return day > today ? `${day.getMonth() + 1}/${day.getDate()} 開播` : null;
}

export function AirCard({ item, added, failure, adding, onAdd }: { item: CalendarItem; added?: string; failure?: string; adding?: boolean; onAdd: (it: CalendarItem, shelf: "want" | "watching") => void }) {
  // the shelf cannot change while Trakt is being written to
  const sending = useSending();
  const starts = startsNote(item.air_date);
  return (
    <div className="group flex flex-col gap-2">
      <Poster src={item.image}>
        {!added && (
          <span aria-hidden="true" className="pointer-events-none absolute top-2 right-2 grid size-6 place-items-center rounded-full bg-black/55 text-white transition-opacity duration-150 group-focus-within:opacity-0 group-hover:opacity-0 [@media(hover:none)]:hidden">
            <PlusIcon className="size-3.5" />
          </span>
        )}
        {!added && (
          <span className="absolute inset-x-0 bottom-0 flex gap-1.5 bg-linear-to-t from-black/75 to-transparent p-2.5 pt-12 opacity-0 transition-opacity duration-150 group-focus-within:opacity-100 group-hover:opacity-100 [@media(hover:none)]:opacity-100">
            {(["want", "watching"] as const).map((shelf) => (
              <Button key={shelf} size="xs" className="flex-1 bg-white/90 text-black hover:bg-white" disabled={sending || adding} onClick={() => onAdd(item, shelf)}>
                {shelf === "want" ? "想看" : "在看"}
              </Button>
            ))}
          </span>
        )}
      </Poster>
      <WorkTitleText work={item} className="line-clamp-2 text-sm font-medium" />
      <span className="-mt-1 flex flex-wrap items-center gap-x-2 text-xs text-muted-foreground">
        {item.score ? (
          <span className="inline-flex items-center gap-1 tabular-nums">
            <StarIcon aria-hidden="true" className="size-3 fill-current" />
            {item.score.toFixed(1)}
          </span>
        ) : null}
        {starts && <span>{starts}</span>}
        {added && (
          <span className="inline-flex items-center gap-1 text-foreground">
            <CheckIcon aria-hidden="true" className="size-3.5" />
            {added}
          </span>
        )}
      </span>
      {failure && (
        <span role="alert" className="text-xs text-destructive">
          {failure}
        </span>
      )}
    </div>
  );
}
