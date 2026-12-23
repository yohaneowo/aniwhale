// Review 3 L1: the 放映廳 identity store never goes back to an older generation — not after a
// failed read, not when an earlier read answers after a later one.
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { setInvoker } from "@/lib/api";
import { identityChanged, isTheaterGenNow, refreshTheaterIdentity, resetTheaterIdentity, theaterIdentity } from "@/lib/theater-identity";
import type { TheaterIdentity } from "@/lib/theater-types";

let reads: { resolve: (v: TheaterIdentity) => void; reject: (e: Error) => void }[];

beforeEach(() => {
  resetTheaterIdentity();
  reads = [];
  setInvoker(<T,>(cmd: string) => {
    if (cmd !== "theater_identity") return Promise.reject(new Error(`unexpected ${cmd}`));
    return new Promise<T>((resolve, reject) => reads.push({ resolve: (v) => resolve(v as T), reject }));
  });
});

afterEach(() => setInvoker(async () => Promise.reject(new Error("no invoker"))));

describe("the identity store keeps its floor (review 3 L1)", () => {
  it("a later read fails, an earlier one answers late with the confirmed member before: the floor holds", async () => {
    const first = refreshTheaterIdentity();
    reads[0].resolve({ gen: 5, member: true });
    await first;
    expect(isTheaterGenNow(5)).toBe(true);
    // a read is on its way (the backend still says 5 when it answers, late)
    const early = refreshTheaterIdentity();
    // the identity changes: generation 6, read again — and that read fails
    identityChanged(6);
    const late = reads.length - 1;
    reads[late].reject(new Error("ipc"));
    await new Promise((r) => setTimeout(r, 0));
    expect(theaterIdentity()).toEqual({ gen: 6, member: false });
    // the earlier read answers now, with the member of generation 5
    reads[1].resolve({ gen: 5, member: true });
    await early;
    expect(theaterIdentity()).toEqual({ gen: 6, member: false });
    expect(isTheaterGenNow(5)).toBe(false);
  });

  it("an earlier read of the same generation answering after a later failed one is dropped", async () => {
    const a = refreshTheaterIdentity();
    reads[0].resolve({ gen: 6, member: false });
    await a;
    const early = refreshTheaterIdentity();
    const later = refreshTheaterIdentity();
    reads[2].reject(new Error("ipc"));
    await later;
    reads[1].resolve({ gen: 6, member: true });
    await early;
    expect(theaterIdentity()).toEqual({ gen: 6, member: false });
  });
});
