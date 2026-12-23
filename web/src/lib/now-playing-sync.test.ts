import { describe, expect, it } from "vitest";
import { nowSync, type Snapshot } from "@/lib/now-playing-sync";

type N = { id: number; title: string };
const a: N = { id: 1, title: "A" };
const b: N = { id: 2, title: "B" };
const snap = (version: number, now: N | null): Snapshot<N> => ({ version, now });

function shown() {
  const log: (N | null)[] = [];
  const sync = nowSync<N>((n) => log.push(n));
  return { sync, log };
}

describe("nowSync (phase 3b, review 3 H3: snapshots applied in the backend's version order)", () => {
  it("review 3's order: the page sent request 1 then 2, the backend took 2 (A) before the switch and 1 (B) after — B stays", () => {
    const { sync, log } = shown();
    // A plays; the backend's record is at version 5
    expect(sync.apply(snap(5, a))).toBe(true);
    // request 1 and request 2 are sent; the backend answers request 2 first, with A at version 6 (a report came in)
    // ... then the switch to B (A cleared at 7, B begun at 8), then request 1 is answered with B at 8
    // the answers reach the page in the order 1 (B, v8) then 2 (A, v6): the frontend's send order would say 2 is newer
    expect(sync.apply(snap(8, b))).toBe(true);
    expect(sync.apply(snap(6, a))).toBe(false);
    expect(sync.current()).toBe(b);
    // then A's end (cleared at 7) arrives: not the play shown, and older than B — nothing cleared; the caller asks again
    expect(sync.ended(a.id, 7)).toBe(false);
    expect(sync.current()).toBe(b);
    expect(sync.version()).toBe(8);
    expect(sync.floor()).toBe(7);
    expect(sync.apply(snap(8, b))).toBe(false);
    expect(sync.apply(snap(9, b))).toBe(true);
    expect(log).toEqual([a, b, b]);
  });

  it("the end of the play shown clears it; snapshots up to the clearing are stale, and one naming an ended play is dropped however numbered", () => {
    const { sync, log } = shown();
    sync.apply(snap(3, a));
    expect(sync.ended(a.id, 4)).toBe(true);
    expect(sync.current()).toBeNull();
    // what is shown is still "the snapshot at 3, then cleared"; the clearing is the boundary
    expect(sync.version()).toBe(3);
    expect(sync.floor()).toBe(4);
    expect(sync.apply(snap(3, a))).toBe(false);
    expect(sync.apply(snap(4, null))).toBe(false);
    // taken after the end, the backend somehow still says A: dropped too
    expect(sync.apply(snap(5, a))).toBe(false);
    expect(sync.current()).toBeNull();
    // the newest record is applied
    expect(sync.apply(snap(6, b))).toBe(true);
    expect(log).toEqual([a, null, b]);
  });

  it("an older null (nothing plays) does not clear a newer play; follow() applies the answer by its version", async () => {
    const { sync } = shown();
    let answer!: (s: Snapshot<N>) => void;
    const pending = sync.follow(new Promise<Snapshot<N>>((r) => (answer = r)));
    expect(sync.apply(snap(4, b))).toBe(true);
    expect(sync.apply(snap(2, null))).toBe(false);
    answer(snap(3, a));
    expect(await pending).toBe(false);
    expect(sync.current()).toBe(b);
    expect(await sync.follow(Promise.resolve(snap(5, null)))).toBe(true);
    expect(sync.current()).toBeNull();
    // the same version is not newer
    expect(await sync.follow(Promise.resolve(snap(5, b)))).toBe(false);
  });

  it("an end for a play never shown changes nothing shown but still makes older snapshots stale; an end older than what is shown changes nothing", () => {
    const { sync, log } = shown();
    expect(sync.ended(5, 10)).toBe(false);
    expect(sync.apply(snap(9, a))).toBe(false);
    expect(sync.apply(snap(11, a))).toBe(true);
    // an end that happened before what is shown (a late event): the boundary does not go back
    expect(sync.ended(7, 2)).toBe(false);
    expect(sync.floor()).toBe(10);
    expect(sync.version()).toBe(11);
    expect(sync.current()).toBe(a);
    expect(log).toEqual([a]);
  });
});

// 3b fix 1 (review 1, H6): every interleaving of A's end and B's start, in every order the page can
// see them. The backend's two shapes:
//   (1) the normal switch: A cleared at 7 (the end carries 7), B begun at 8;
//   (2) the race `remove(A) → begin(B) → end_now(A)`: B begun at 8 while A's record was still there, A's
//       end then clears nothing and carries null (before fix 1 it carried 8, B's version, and B's own
//       snapshot at 8 was dropped as "not newer than the end").
// In every cell B is shown at the end, and B's snapshot at 8 is applied when it arrives.
describe("nowSync (phase 3b fix 1, H6: the end event and the next play's snapshot, every order)", () => {
  const cases: { name: string; steps: ((s: ReturnType<typeof nowSync<N>>) => void)[]; expectCleared: boolean[] }[] = [
    {
      name: "(1) end(A, 7) then B@8",
      steps: [(s) => expect(s.ended(a.id, 7)).toBe(true), (s) => expect(s.apply(snap(8, b))).toBe(true)],
      expectCleared: [true],
    },
    {
      name: "(1) B@8 then end(A, 7)",
      steps: [(s) => expect(s.apply(snap(8, b))).toBe(true), (s) => expect(s.ended(a.id, 7)).toBe(false)],
      expectCleared: [false],
    },
    {
      name: "(1) null@7 then end(A, 7) then B@8",
      steps: [(s) => expect(s.apply(snap(7, null))).toBe(true), (s) => expect(s.ended(a.id, 7)).toBe(false), (s) => expect(s.apply(snap(8, b))).toBe(true)],
      expectCleared: [false],
    },
    {
      name: "(2) end(A, null) then B@8",
      steps: [(s) => expect(s.ended(a.id, null)).toBe(true), (s) => expect(s.apply(snap(8, b))).toBe(true)],
      expectCleared: [true],
    },
    {
      name: "(2) B@8 then end(A, null)",
      steps: [(s) => expect(s.apply(snap(8, b))).toBe(true), (s) => expect(s.ended(a.id, null)).toBe(false)],
      expectCleared: [false],
    },
    {
      name: "(2) A@6 (late) then end(A, null) then B@8 then A@6 again",
      steps: [(s) => expect(s.apply(snap(6, a))).toBe(true), (s) => expect(s.ended(a.id, null)).toBe(true), (s) => expect(s.apply(snap(8, b))).toBe(true), (s) => expect(s.apply(snap(6, a))).toBe(false)],
      expectCleared: [true],
    },
    {
      name: "(1) end(A, 7) then A@6 (late) then B@8",
      steps: [(s) => expect(s.ended(a.id, 7)).toBe(true), (s) => expect(s.apply(snap(6, a))).toBe(false), (s) => expect(s.apply(snap(8, b))).toBe(true)],
      expectCleared: [true],
    },
    {
      // cannot happen with the fixed backend (a clearing is its own version; an end that cleared nothing has none):
      // the cell the bug lived in, kept so the rule is stated — an end at B's own version is treated as a clearing
      // *before* B's snapshot can be applied, so the caller's re-read (B@9 or later) is what brings B back
      name: "(old backend) end(A, 8) then B@8 then the re-read B@9",
      steps: [(s) => expect(s.ended(a.id, 8)).toBe(true), (s) => expect(s.apply(snap(8, b))).toBe(false), (s) => expect(s.apply(snap(9, b))).toBe(true)],
      expectCleared: [true],
    },
  ];
  for (const c of cases) {
    it(c.name, () => {
      const { sync, log } = shown();
      expect(sync.apply(snap(5, a))).toBe(true);
      for (const step of c.steps) step(sync);
      expect(sync.current(), "B is shown at the end").toBe(b);
      expect(log[log.length - 1]).toBe(b);
      expect(log.includes(null)).toBe(c.expectCleared[0] || c.name.includes("null@7"));
    });
  }

  it("an end that cleared nothing never moves the boundary, and a later null from the backend at B's own version is the one that clears B", () => {
    const { sync } = shown();
    sync.apply(snap(5, a));
    expect(sync.ended(a.id, null)).toBe(true);
    expect(sync.floor()).toBe(0);
    expect(sync.version()).toBe(5);
    expect(sync.apply(snap(8, b))).toBe(true);
    // B ends normally: cleared at 9
    expect(sync.ended(b.id, 9)).toBe(true);
    expect(sync.floor()).toBe(9);
    expect(sync.apply(snap(9, null))).toBe(false);
    expect(sync.apply(snap(8, b))).toBe(false);
    expect(sync.current()).toBeNull();
  });
});
