import { describe, expect, it } from "vitest";
import { shownFor, theaterLoader, type Shown } from "@/lib/theater-loader";

/** A request whose answer the test hands over when it wants. */
function deferred() {
  const pending: { workId: number; ep: number; resolve: (v: string) => void; reject: (e: unknown) => void }[] = [];
  const fetch = (workId: number, ep: number) =>
    new Promise<string>((resolve, reject) => {
      pending.push({ workId, ep, resolve, reject });
    });
  return { fetch, pending };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

describe("theaterLoader (§7.2, 3c-M8)", () => {
  it("the last request of an episode wins; a late answer is dropped", async () => {
    const { fetch, pending } = deferred();
    let shown: Shown<string> | null = null;
    const l = theaterLoader(fetch, (s) => (shown = s), () => undefined);
    l.setIdentity("site|admin|set-A");
    l.load(1, 7);
    l.load(1, 8);
    pending[1].resolve("ep8");
    await flush();
    pending[0].resolve("ep7");
    await flush();
    expect(shown!.value).toBe("ep8");
    expect(shownFor(shown, "site|admin|set-A", 1, 8)?.value).toBe("ep8");
    expect(shownFor(shown, "site|admin|set-A", 1, 7)).toBeNull();
  });

  it("another identity clears what is shown and drops what is on the way, errors too", async () => {
    const { fetch, pending } = deferred();
    let shown: Shown<string> | null = null;
    let error: unknown = null;
    const l = theaterLoader(fetch, (s) => (shown = s), (e) => (error = e));
    l.setIdentity("A");
    l.load(1, 3);
    pending[0].resolve("A's ep3");
    await flush();
    expect(shown!.value).toBe("A's ep3");
    l.load(1, 4);
    l.setIdentity("B");
    expect(shown).toBeNull();
    pending[1].resolve("A's ep4");
    await flush();
    expect(shown).toBeNull();
    l.load(1, 4);
    l.setIdentity("C");
    pending[2].reject("A's error");
    await flush();
    expect(error).toBeNull();
    // what B was shown is never C's
    l.setIdentity("B");
    l.load(1, 4);
    pending[3].resolve("B's ep4");
    await flush();
    expect(shownFor(shown, "C", 1, 4)).toBeNull();
    expect(shownFor(shown, "B", 1, 4)?.value).toBe("B's ep4");
  });

  it("not a member: nothing is asked", async () => {
    const { fetch, pending } = deferred();
    let shown: Shown<string> | null = null;
    const l = theaterLoader(fetch, (s) => (shown = s), () => undefined);
    l.setIdentity(null);
    l.load(1, 1);
    await flush();
    expect(pending.length).toBe(0);
    expect(shown).toBeNull();
    expect(shownFor(shown, null, 1, 1)).toBeNull();
  });

  it("closing the panel drops what is on the way", async () => {
    const { fetch, pending } = deferred();
    let shown: Shown<string> | null = null;
    const l = theaterLoader(fetch, (s) => (shown = s), () => undefined);
    l.setIdentity("A");
    l.load(1, 1);
    l.cancel();
    pending[0].resolve("late");
    await flush();
    expect(shown).toBeNull();
  });
});
