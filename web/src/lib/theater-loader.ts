/** One episode's 放映廳 answer, with whose it is and what it was asked for. */
export type Shown<T> = { identity: string; workId: number; episode: number; value: T };

/** One load, asked for the identity it is shown for (review H4: the generation goes with each command). */
type Fetch<T> = (workId: number, episode: number, identity: string) => Promise<T>;

/**
 * 放映廳 requests of the work page (docs/phase3d-1-spec.md §7.2, as 3c-M8 for the 會員 page):
 * for one episode only the answer to the last request is shown, bound to the work and episode it
 * was asked for; when the identity (site, admin, token set) changes everything shown is cleared
 * and every answer still on its way for the one before is dropped — another member never sees
 * the last one's mapping, lock state or reminder.
 */
export function theaterLoader<T>(fetch: Fetch<T>, show: (s: Shown<T> | null) => void, fail: (error: unknown | null) => void) {
  let current = 0;
  let identity: string | null = null;
  return {
    /** The identity now (null: not a confirmed member). Another one clears everything. */
    setIdentity(next: string | null) {
      if (next === identity) return;
      identity = next;
      current++;
      show(null);
      fail(null);
    },
    load(workId: number, episode: number): number {
      const id = ++current;
      const who = identity;
      show(null);
      fail(null);
      if (who === null) return id;
      fetch(workId, episode, who).then(
        (value) => {
          if (id === current && who === identity) show({ identity: who, workId, episode, value });
        },
        (e: unknown) => {
          if (id === current && who === identity) fail(e);
        },
      );
      return id;
    },
    /** The panel closed or the page moved on: drop what is on the way. */
    cancel() {
      current++;
      show(null);
      fail(null);
    },
  };
}

/** What the block of `episode` of `workId` may show for `identity`: only an answer asked for exactly that. */
export function shownFor<T>(s: Shown<T> | null, identity: string | null, workId: number, episode: number): Shown<T> | null {
  return s && identity !== null && s.identity === identity && s.workId === workId && s.episode === episode ? s : null;
}
