import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { playbackMessage } from "@/lib/format";
import { playStartedMessage } from "@/lib/media";
import type { PlayStarted } from "@/lib/media-types";
import { isTheaterGenNow, subscribeTheaterIdentity, theaterIdentity } from "@/lib/theater-identity";
import type { PlaybackEnded } from "@/lib/types";

/**
 * Review 3 A1: the app's one-line notice under the header. One about a 放映廳 play (its start, its
 * end: the episode and how far the member watched) keeps the generation of the identity it is
 * about: it shows only while that generation is the one now, and goes as soon as it is not — the
 * next member never sees it. Any other notice (files, BT, cache, errors) is as before.
 */
export type Notice = { text: string; theaterGen?: number };

/** Shown now: not a 放映廳 one, or one of the generation now. */
export function noticeShown(n: Notice | null): boolean {
  return n !== null && (n.theaterGen === undefined || isTheaterGenNow(n.theaterGen));
}

/** The end of a play: its notice — none for a 放映廳 play of an identity that is not the one now. */
export function endedNotice(e: PlaybackEnded): Notice | null {
  const gen = e.theater_gen;
  if (gen === undefined || gen === null) return { text: playbackMessage(e) };
  return isTheaterGenNow(gen) ? { text: playbackMessage(e), theaterGen: gen } : null;
}

/** "It started": its notice — none for a 放映廳 play of an identity that is not the one now. */
export function startedNotice(r: PlayStarted): Notice | null {
  if (r.source !== "theater") return { text: playStartedMessage(r) };
  return r.theater_gen !== undefined && isTheaterGenNow(r.theater_gen) ? { text: playStartedMessage(r), theaterGen: r.theater_gen } : null;
}

/** The notice's text now, and its setter (a plain string is a notice of no identity). */
export function useNotice(): [string | null, (n: Notice | string | null) => void] {
  const [notice, setNotice] = useState<Notice | null>(null);
  // every identity change renders again: a notice of the generation before is gone at once
  useSyncExternalStore(subscribeTheaterIdentity, theaterIdentity, theaterIdentity);
  const shown = noticeShown(notice);
  useEffect(() => {
    if (notice && !shown) setNotice(null);
  }, [notice, shown]);
  const set = useCallback((n: Notice | string | null) => setNotice(typeof n === "string" ? { text: n } : n), []);
  return [shown && notice ? notice.text : null, set];
}
