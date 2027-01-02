import { useEffect, useState } from "react";
import { api } from "@/lib/api";

/** The pictures shown last, to have them at once; each is a few hundred kilobytes, and the backend keeps them all. */
const KEEP = 8;
const seen = new Map<number, string>();

/** A work's wide picture: undefined until the backend answered, null when there is none. */
export function useWideArt(workId: number | null): string | null | undefined {
  const [answer, setAnswer] = useState<{ id: number; url: string | null } | null>(null);
  useEffect(() => {
    if (workId === null) return;
    let active = true;
    // asked each time: the work may be matched with another show now
    api.workArt(workId).then(
      (url) => {
        seen.delete(workId);
        if (url) seen.set(workId, url);
        if (seen.size > KEEP) seen.delete(seen.keys().next().value!);
        if (active) setAnswer({ id: workId, url });
      },
      // only a decoration: the cover stays, and the next visit asks again. The backend keeps an old
      // picture by itself as long as it is still the right one.
      () => {
        seen.delete(workId);
        if (active) setAnswer({ id: workId, url: null });
      },
    );
    return () => {
      active = false;
    };
  }, [workId]);
  if (workId === null) return null;
  return answer?.id === workId ? answer.url : seen.get(workId);
}
