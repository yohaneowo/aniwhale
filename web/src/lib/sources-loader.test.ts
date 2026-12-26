import { describe, expect, it } from "vitest";
import { list } from "@/lib/media-fixtures";
import type { SourceList } from "@/lib/media-types";
import { shownFor, sourcesLoader, type ShownSources } from "@/lib/sources-loader";

/** A request whose answer the test hands over when it wants. */
function deferred() {
  const pending: { workId: number; ep: number; resolve: (l: SourceList) => void; reject: (e: unknown) => void }[] = [];
  const fetch = (workId: number, ep: number) =>
    new Promise<SourceList>((resolve, reject) => {
      pending.push({ workId, ep, resolve, reject });
    });
  return { fetch, pending };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

describe("sourcesLoader (H11)", () => {
  it("a late answer for episode 7 never shows in episode 8's panel", async () => {
    const { fetch, pending } = deferred();
    let shown: ShownSources | null = null;
    const loader = sourcesLoader(fetch, (s) => (shown = s), () => undefined);
    loader.load(1, 7);
    loader.load(1, 8);
    // episode 8 answers first, then the slow episode 7
    pending[1].resolve(list([], { episode: 8 }));
    await flush();
    pending[0].resolve(list([], { episode: 7 }));
    await flush();
    expect(shown).not.toBeNull();
    expect(shown!.episode).toBe(8);
    expect(shown!.list.episode).toBe(8);
    expect(shownFor(shown, 1, 8)?.episode).toBe(8);
    expect(shownFor(shown, 1, 7)).toBeNull();
  });

  it("drops an older episode’s response while the newer request is still pending", async () => {
    const { fetch, pending } = deferred();
    let shown: ShownSources | null = null;
    const loader = sourcesLoader(fetch, (s) => (shown = s), () => undefined);
    loader.load(1, 7);
    loader.load(1, 8);
    pending[0].resolve(list([], { episode: 7 }));
    await flush();
    expect(shown).toBeNull();
    pending[1].resolve(list([], { episode: 8 }));
    await flush();
    expect(shown!.episode).toBe(8);
  });

  it("a list made for another episode is never shown as this one", async () => {
    const { fetch, pending } = deferred();
    let shown: ShownSources | null = null;
    const loader = sourcesLoader(fetch, (s) => (shown = s), () => undefined);
    loader.load(1, 8);
    pending[0].resolve(list([], { episode: 7 }));
    await flush();
    expect(shown).toBeNull();
  });

  it("closing the panel or leaving the work drops what is on the way, errors too", async () => {
    const { fetch, pending } = deferred();
    let shown: ShownSources | null = null;
    let error: unknown = null;
    const loader = sourcesLoader(fetch, (s) => (shown = s), (e) => (error = e));
    loader.load(1, 8);
    loader.load(1, 9);
    loader.cancel();
    pending[0].resolve(list([], { episode: 8 }));
    pending[1].reject("HTTP 503");
    await flush();
    expect(shown).toBeNull();
    expect(error).toBeNull();
    // another work's panel never shows this work's list
    loader.load(2, 8);
    pending[2].resolve(list([], { episode: 8 }));
    await flush();
    expect(shownFor(shown, 1, 8)).toBeNull();
    expect(shownFor(shown, 2, 8)?.workId).toBe(2);
  });
});
