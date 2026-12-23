// Phase 3a fix 2 (review 2, H3), phase 3b (review 3, H3), phase 3b fix 1 (review 1, H6): one place
// through which every change to "what plays now" goes.
//
// The page learns what plays from answers to `now_playing` (and to the controls that answer with
// the same record) and from `playback-ended` events. Those answers are separate IPC calls and can
// come back in another order than they were sent — and, as review 3 showed, the backend can also
// *take* the snapshots in another order than the page sent the requests (each command runs on its
// own thread and reads the record when it gets the lock). So the order the page sent its requests
// in says nothing about which answer is newer.
//
// The backend keeps a version that grows with every change of the record (made under the record's
// lock) and every snapshot — a `null` one too — carries the version it was taken at (`NowSnapshot`).
//
// 3b fix 1 (H6) — the state rule, kept apart in two numbers:
//   * `applied`: the version of the snapshot actually shown (0 before any).
//   * `floor`: the end-event boundary — the highest version at which a `playback-ended` event said the
//     record was cleared. An end carries that version only when it really cleared the record; an end
//     that cleared nothing (the next play's record was already in place: `remove(A) → begin(B) →
//     end_now(A)`) carries `null`, so an end never borrows the next play's version.
//   A snapshot is applied iff its version is above *both* numbers and it does not name an ended
//   play. An end event clears the video iff it names the play shown; it never raises `applied`
//   (the next play's snapshot at any version above `applied` and `floor` is still applied), and it
//   raises `floor` only to the version it cleared at. The whole table of interleavings is in
//   now-playing-sync.test.ts and docs/phase3b-report.md §8 (H6).

export type Snapshot<N> = { version: number; now: N | null };

export type NowSync<N extends { id: number }> = {
  /** what the page shows now */
  current(): N | null;
  /** the backend version of the snapshot shown (0 before anything was applied) */
  version(): number;
  /** the end-event boundary: the highest version at which an end cleared the record (0 before any) */
  floor(): number;
  /** a snapshot; true if it was applied (false: not newer than what is shown or than the last clearing, or an ended play — dropped) */
  apply(snapshot: Snapshot<N>): boolean;
  /** `request` was sent: its answer is applied if newer. Resolves to whether it was applied. */
  follow(request: Promise<Snapshot<N>>): Promise<boolean>;
  /**
   * a `playback-ended` event for `playId`, cleared at backend `version` (`null`: this end cleared nothing,
   * another play's record was already in place): true if that is the play shown (it is cleared); either
   * way the caller asks for the newest record (`follow`)
   */
  ended(playId: number, version: number | null): boolean;
};

/** How many ended play ids are remembered (plays are numbered upwards; the memory is only for late answers). */
const ENDED_REMEMBERED = 64;

/**
 * The one apply path for the current play (see above). `onChange` is called with the new record
 * (or `null`) each time what is shown changes.
 */
export function nowSync<N extends { id: number }>(onChange: (now: N | null) => void): NowSync<N> {
  let applied = 0;
  let floor = 0;
  let current: N | null = null;
  const ended: number[] = [];
  const set = (n: N | null) => {
    current = n;
    onChange(n);
  };
  const sync: NowSync<N> = {
    current: () => current,
    version: () => applied,
    floor: () => floor,
    apply(snapshot) {
      // taken before what is shown: stale
      if (snapshot.version <= applied) return false;
      // taken before (or at) a clearing an end event reported: stale
      if (snapshot.version <= floor) return false;
      // an answer naming a play that already ended: stale however it is numbered
      if (snapshot.now !== null && ended.includes(snapshot.now.id)) return false;
      applied = snapshot.version;
      set(snapshot.now);
      return true;
    },
    follow(request) {
      return request.then((s) => sync.apply(s));
    },
    ended(playId, version) {
      if (!ended.includes(playId)) {
        ended.push(playId);
        if (ended.length > ENDED_REMEMBERED) ended.shift();
      }
      // only a clearing is a boundary; an end that cleared nothing moves no version
      if (version !== null) floor = Math.max(floor, version);
      if (current !== null && current.id === playId) {
        // the play shown ended: whether its end cleared the record or found the next play's there
        set(null);
        return true;
      }
      return false;
    },
  };
  return sync;
}
