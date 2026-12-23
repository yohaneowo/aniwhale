import type { SourceList } from "@/lib/media-types";

/** A source list and the work and episode it was asked for. */
export type ShownSources = { workId: number; episode: number; list: SourceList };

type Fetch = (workId: number, episode: number, refresh: boolean) => Promise<SourceList>;

/**
 * 選源 requests for the work page (review H11). Every request gets a number; only the answer to
 * the latest one is shown, and it stays bound to the work and episode it was asked for. A slow
 * answer for episode 7 arriving after the owner opened episode 8 is dropped, so episode 8's panel
 * (and its play buttons, which record what is watched) never shows episode 7's releases.
 */
export function sourcesLoader(fetch: Fetch, show: (s: ShownSources | null) => void, fail: (error: unknown | null) => void) {
  let current = 0;
  return {
    load(workId: number, episode: number, refresh = false): number {
      const id = ++current;
      show(null);
      fail(null);
      fetch(workId, episode, refresh).then(
        (list) => {
          // a list made for another episode is never shown as this one
          if (id === current && (list.episode === null || list.episode === episode)) show({ workId, episode, list });
        },
        (e: unknown) => {
          if (id === current) fail(e);
        },
      );
      return id;
    },
    /** The panel closed or the page moved to another work: drop whatever is still on the way. */
    cancel() {
      current++;
      show(null);
    },
  };
}

/** What the panel of `episode` of `workId` may show: only a list asked for exactly that. */
export function shownFor(s: ShownSources | null, workId: number, episode: number): ShownSources | null {
  return s && s.workId === workId && s.episode === episode ? s : null;
}
