import { useEffect, useSyncExternalStore } from "react";
import { theaterApi } from "@/lib/theater";
import type { TheaterIdentity } from "@/lib/theater-types";

// Review H4: the 放映廳's generation, as the backend publishes it. It moves on with every identity
// change (登出, another token or site, /me confirming someone else for the same token, another
// admin); it carries nothing secret. The page shows the 放映廳 only for a confirmed member and
// sends the generation with every command; everything it shows belongs to one generation.
let current: TheaterIdentity | null = null;
let asked = 0;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((l) => l());

export function theaterIdentity(): TheaterIdentity | null {
  return current;
}

/** Review 2 H4: `gen` is a confirmed member's generation, and the one now. */
export function isTheaterGenNow(gen: number | null | undefined): boolean {
  return gen !== null && gen !== undefined && current !== null && current.member && current.gen === gen;
}

/**
 * Review 2 H4: may the app act on this "it started" (show its toast, go to 正在播放)? Any play but
 * a 放映廳 one: yes. A 放映廳 play: only while the identity it was started for is still the one now —
 * a play answered after the member changed shows nothing of it (its resume point is the old
 * member's) and takes the new member nowhere.
 */
export function playStartedIsCurrent(r: { source: string; theater_gen?: number }): boolean {
  return r.source !== "theater" || isTheaterGenNow(r.theater_gen);
}

/** An identity read or published: an older generation than the one held is never taken back. */
export function takeTheaterIdentity(next: TheaterIdentity | null) {
  if (next && current && next.gen < current.gen) return;
  if (next?.gen === current?.gen && next?.member === current?.member) return;
  current = next;
  emit();
}

/**
 * The backend said the identity changed (`theater-identity`, the new generation): everything of
 * the one before goes at once (nothing shows until the new one is read), then it is read again.
 */
export function identityChanged(gen: number) {
  takeTheaterIdentity({ gen, member: false });
  void refreshTheaterIdentity();
}

/**
 * Read the identity again: at start, after the event, after a theater-identity-changed answer.
 * Review 3 L1: only the read asked last is taken, whether it succeeds or fails (an earlier one
 * answering later is dropped); a failed read makes the member unavailable but keeps the highest
 * generation known, so an older confirmed identity can never come back.
 */
export function refreshTheaterIdentity(): Promise<void> {
  const n = ++asked;
  return theaterApi.identity().then(
    (id) => {
      if (n === asked) takeTheaterIdentity(id);
    },
    () => {
      if (n === asked) takeTheaterIdentity(current ? { gen: current.gen, member: false } : null);
    },
  );
}

/** Review 3 A1: follow the identity (for what shows a 放映廳 generation's data outside the block). */
export function subscribeTheaterIdentity(l: () => void) {
  return subscribe(l);
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
}

/** The generation the 放映廳 shows for: a confirmed member's, or null (nothing of it shows). */
export function useTheaterGen(): number | null {
  const id = useSyncExternalStore(subscribe, theaterIdentity, theaterIdentity);
  useEffect(() => {
    void refreshTheaterIdentity();
  }, []);
  return id && id.member ? id.gen : null;
}

/** Tests: start again from nothing. */
export function resetTheaterIdentity() {
  current = null;
  asked = 0;
  emit();
}
