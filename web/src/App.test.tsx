// Phase 3a fix 2 (review 2, H3): the App's own event and answer handling, driven in the order the
// review described. React is replaced by a stand-in that runs the component as a function (hooks
// kept in order, effects run after each render, a state change renders again), the Tauri event
// module by one that hands the listeners to the test, and the IPC by an invoker whose answers the
// test releases one by one. Nothing here needs a DOM; the children are read from the element tree.
import type { ReactElement, ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// ---- the React stand-in: hooks in order, effects after the render, dirty state renders again
type Slot = { value?: unknown; set?: (v: unknown) => void; deps?: unknown[]; cleanup?: (() => void) | undefined };
const slots: Slot[] = [];
let cursor = 0;
let dirty = false;
let effects: (() => void)[] = [];
const slot = () => (slots[cursor] ??= {}) && slots[cursor++];
const sameDeps = (a: unknown[] | undefined, b: unknown[] | undefined) => a !== undefined && b !== undefined && a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
vi.mock("react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react")>();
  const useMemo = <T,>(f: () => T, deps: unknown[]) => {
    const s = slot();
    if (!sameDeps(s.deps, deps)) {
      s.value = f();
      s.deps = deps;
    }
    return s.value as T;
  };
  return {
    ...actual,
    useState: (init: unknown) => {
      const s = slot();
      if (!("value" in s)) {
        s.value = typeof init === "function" ? init() : init;
        s.set = (v: unknown) => {
          const next = typeof v === "function" ? v(s.value) : v;
          if (!Object.is(next, s.value)) {
            s.value = next;
            dirty = true;
          }
        };
      }
      return [s.value, s.set];
    },
    useRef: (init: unknown) => {
      const s = slot();
      if (!("value" in s)) s.value = { current: init };
      return s.value;
    },
    useMemo,
    useCallback: (f: unknown, deps: unknown[]) => useMemo(() => f, deps),
    useEffect: (f: () => void | (() => void), deps?: unknown[]) => {
      const s = slot();
      if (deps === undefined || !sameDeps(s.deps, deps)) {
        s.deps = deps;
        effects.push(() => {
          s.cleanup?.();
          const c = f();
          s.cleanup = typeof c === "function" ? c : undefined;
        });
      }
    },
    // no provider in the tree: a context is its default value (the nav's: the 書架 page)
    useContext: (ctx: { _currentValue: unknown }) => ctx._currentValue,
    useSyncExternalStore: (_sub: unknown, get: () => unknown) => get(),
  };
});

// ---- the Tauri event module: listeners go to the test
const listeners = new Map<string, (event: { payload: unknown }) => void>();
let pendingListen: Promise<void> | undefined;
let failedListen: string | undefined;
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    if (name === failedListen) throw new Error("registration failed");
    listeners.set(name, handler);
    if (name === "now-playing") await pendingListen;
    return () => listeners.delete(name);
  },
}));

import { App } from "@/App";
import { MiniPlayer } from "@/components/mini-player";
import { api, setInvoker } from "@/lib/api";
import type { NowPlaying, NowSnapshot } from "@/lib/media-types";
import { isSending, setRemoteSending } from "@/lib/sending";
import type { AppStatus, PlaybackEnded } from "@/lib/types";
import { SettingsPage } from "@/pages/settings";

// ---- the IPC stand-in: every now_playing answer is held until the test releases it
type Held = { resolve: (s: NowSnapshot) => void };
let nowRequests: Held[] = [];
let calls: string[] = [];
let status: AppStatus;

function holdStatus() {
  let resolve!: (value: AppStatus) => void;
  const promise = new Promise<AppStatus>((done) => (resolve = done));
  const reads = vi.spyOn(api, "appStatus").mockReturnValueOnce(promise);
  return { resolve, reads };
}

const play = (id: number, title: string): NowPlaying => ({
  id,
  title,
  source: "cache",
  media_key: null,
  danmaku: "matched",
  danmaku_note: null,
  danmaku_loaded: true,
  offset: 0,
  shift: 0,
  enabled: true,
  shown: 0,
  work_id: 7,
  episode: id,
  paused: false,
  position: 10,
  duration: 1400,
  fullscreen: false,
});
const endedEvent = (play_id: number, version: number | null): PlaybackEnded => ({ play_id, version, file_id: 1, work_id: 7, episode: play_id, percent: 92, watched: true, prepared: null, note: null, error: null });
const snap = (version: number, now: NowPlaying | null): NowSnapshot => ({ version, now });

/** Render the App until no state is dirty, running the effects each render; the element tree. */
function render(component: () => ReactElement = App): ReactElement {
  let tree!: ReactElement;
  let rounds = 0;
  do {
    if (++rounds > 50) throw new Error("the App never settles");
    dirty = false;
    cursor = 0;
    tree = component();
    const run = effects;
    effects = [];
    for (const e of run) e();
  } while (dirty);
  return tree;
}
/** Let pending promises (answers, the event module) settle, then render. */
async function settle(): Promise<ReactElement> {
  for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
  return render();
}
function* elements(node: ReactNode): Generator<ReactElement> {
  if (node === null || node === undefined || typeof node !== "object") return;
  if (Array.isArray(node)) {
    for (const n of node) yield* elements(n);
    return;
  }
  const el = node as ReactElement<{ children?: ReactNode }>;
  if (!("type" in el)) return;
  yield el;
  yield* elements(el.props.children);
}
/** The MiniPlayer the App shows (the 書架 page is open while something plays), or none. */
const miniPlayer = (tree: ReactElement) => [...elements(tree)].find((e) => e.type === MiniPlayer)?.props as { now: NowPlaying } | undefined;
const fire = (name: string, payload: unknown) => {
  const l = listeners.get(name);
  if (!l) throw new Error(`no listener for ${name}`);
  l({ payload });
};

beforeEach(() => {
  slots.length = 0;
  effects = [];
  nowRequests = [];
  calls = [];
  status = { live_write: false, pending_plans: 0, sending: false };
  listeners.clear();
  pendingListen = undefined;
  failedListen = undefined;
  setInvoker(<T,>(cmd: string) => {
    calls.push(cmd);
    if (cmd === "app_status") return Promise.resolve(status as T);
    if (cmd === "now_playing") return new Promise<T>((resolve) => nowRequests.push({ resolve: resolve as Held["resolve"] }));
    return Promise.reject(new Error(`unexpected command ${cmd}`));
  });
});
function unmount() {
  for (const s of slots) s.cleanup?.();
  slots.length = 0;
}
afterEach(() => {
  unmount();
  vi.useRealTimers();
  vi.restoreAllMocks();
  setRemoteSending(false);
  setInvoker(async () => Promise.reject(new Error("no invoker")));
});

it("keeps the remote lock through a failed poll and stops polling when the send ends", async () => {
  vi.useFakeTimers();
  status = { live_write: true, pending_plans: 2, sending: true };
  render();
  await vi.advanceTimersByTimeAsync(0);
  render();
  expect(isSending()).toBe(true);
  expect(calls).toEqual(["app_status"]);

  const reads = vi.spyOn(api, "appStatus").mockRejectedValueOnce(new Error("database busy"));
  await vi.advanceTimersByTimeAsync(1500);
  render();
  expect(reads).toHaveBeenCalledTimes(1);
  expect(isSending()).toBe(true);

  status = { ...status, sending: false };
  await vi.advanceTimersByTimeAsync(1500);
  render();
  expect(isSending()).toBe(false);
  await vi.advanceTimersByTimeAsync(1500);
  expect(reads).toHaveBeenCalledTimes(2);
  expect(calls).toEqual(["app_status", "app_status"]);
});

it("a slow idle reply cannot undo the remote lock or the pending count after playback ends", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  status = { live_write: true, pending_plans: 1, sending: true };
  render();
  await vi.dynamicImportSettled();
  render();
  const { resolve, reads } = holdStatus();
  await vi.advanceTimersByTimeAsync(1500);
  // The poll is still in flight when several events request fresh status.
  status = { ...status, pending_plans: 3 };
  for (let i = 1; i <= 3; i++) {
    fire("playback-ended", endedEvent(i, i));
    render();
  }
  await vi.advanceTimersByTimeAsync(6000);
  expect(reads).toHaveBeenCalledTimes(1);
  resolve({ live_write: false, pending_plans: 0, sending: false });
  const tree = await settle();
  expect(isSending()).toBe(true);
  const labels = [...elements(tree)].filter((e) => e.type === "span").map((e) => (e.props as { children: ReactNode }).children);
  expect(labels).toContain("Trakt 實寫：開");
  expect(labels).toContain(3);
  expect(reads).toHaveBeenCalledTimes(2);
});

it("Settings still reads full app details independently of header status", async () => {
  setInvoker(async <T,>(cmd: string) => {
    calls.push(cmd);
    if (cmd === "settings_get") return { mpv_path: "" } as T;
    if (cmd === "app_info") return { data_dir: "test-folder", version: "test-version" } as T;
    throw new Error("unavailable");
  });
  const settings = () => SettingsPage({ onChange: () => undefined });
  render(settings);
  await vi.dynamicImportSettled();
  const tree = render(settings);
  expect(calls).toContain("app_info");
  expect(calls).not.toContain("app_status");
  const paragraphs = [...elements(tree)].filter((e) => e.type === "p").map((e) => (e.props as { children: ReactNode }).children);
  expect(paragraphs).toContainEqual(expect.arrayContaining(["test-folder", "test-version"]));
});

it("a late status from an unmounted App cannot unlock its replacement", async () => {
  const { resolve } = holdStatus();
  render();
  unmount();
  status = { ...status, sending: true };
  render();
  await settle();
  expect(isSending()).toBe(true);
  resolve({ ...status, sending: false });
  await settle();
  expect(isSending()).toBe(true);
});

describe("App event subscriptions", () => {
  it("skips registration if the effect ends before the event module loads", async () => {
    render();
    unmount();
    await vi.dynamicImportSettled();
    expect(listeners.size).toBe(0);
  });

  it("ignores events after cleanup and releases late listeners even if a sibling failed", async () => {
    let finish!: () => void;
    pendingListen = new Promise<void>((resolve) => (finish = resolve));
    failedListen = "show-mini";
    render();
    await vi.dynamicImportSettled();
    fire("now-playing", null);
    expect(nowRequests).toHaveLength(1);
    unmount();
    fire("now-playing", null);
    expect(nowRequests).toHaveLength(1);
    finish();
    await vi.dynamicImportSettled();
    expect(listeners.size).toBe(0);
  });
});

describe("App: what plays now, with answers out of order (phase 3a fix 2, review 2 H3; phase 3b, review 3 H3)", () => {
  it("B shown first, then A's old snapshot and A's end arrive late: B stays, and the end asks for the newest record", async () => {
    render();
    await settle();
    expect(listeners.has("playback-ended") && listeners.has("now-playing")).toBe(true);

    // play A: the danmaku state changed → the App asks what plays (request 1) and shows A (backend version 5)
    fire("now-playing", null);
    render();
    expect(nowRequests).toHaveLength(1);
    nowRequests[0].resolve(snap(5, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(1);

    // a second read of A (request 2) is delayed on its way back
    fire("now-playing", null);
    render();
    expect(nowRequests).toHaveLength(2);

    // the switch to B (A cleared at 7, B begun at 8): its own read (request 3) answers first; the page shows B
    fire("now-playing", null);
    render();
    expect(nowRequests).toHaveLength(3);
    nowRequests[2].resolve(snap(8, play(2, "B 第 2 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(2);

    // now request 2's old answer arrives: it says A (taken at 6), but B is newer — it must be dropped
    nowRequests[1].resolve(snap(6, play(1, "A 第 1 集")));
    const afterStale = miniPlayer(await settle());
    // (soft: the test goes on to the end event, so one run shows every step of the review's order)
    expect.soft(afterStale?.now.id, "the stale snapshot of A replaced B").toBe(2);

    // then A's playback-ended arrives: the play shown is B, so B stays, and the App asks once more
    const asked = nowRequests.length;
    fire("playback-ended", endedEvent(1, 7));
    const afterEnd = miniPlayer(await settle());
    expect.soft(afterEnd, "A's late end hid B's video area (no mini player)").toBeDefined();
    expect.soft(afterEnd?.now.id).toBe(2);
    expect(nowRequests.length, "the end did not ask for the newest record").toBe(asked + 1);
    // the backend still says B: that answer keeps B
    nowRequests[asked].resolve(snap(8, play(2, "B 第 2 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(2);
    expect(calls.filter((c) => c === "now_playing")).toHaveLength(asked + 1);
  });

  // review 3 (phase 3b): the page's send order and the backend's capture order are reversed —
  // request 1 was sent first but the backend took its snapshot last (after the switch), request 2
  // was sent later but captured first (A, before the switch); request 1's answer arrives first
  it("review 3: request 1 sent first but captured after the switch (B), request 2 sent later but captured before it (A); A's answer and end arrive last — B stays", async () => {
    render();
    await settle();
    // A plays (version 5)
    fire("now-playing", null);
    render();
    nowRequests[0].resolve(snap(5, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(1);
    // request 1 (the 3-second poll) and request 2 (a danmaku event) are sent, in that order
    fire("now-playing", null);
    render();
    fire("now-playing", null);
    render();
    expect(nowRequests).toHaveLength(3);
    // the backend: request 2 takes A at version 6; then A is cleared (7) and B begins (8); request 1 takes B at 8.
    // request 1's answer (B, v8) is delivered first — with the old frontend numbering, request 2 (sent later) would have won
    nowRequests[1].resolve(snap(8, play(2, "B 第 2 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(2);
    nowRequests[2].resolve(snap(6, play(1, "A 第 1 集")));
    expect.soft(miniPlayer(await settle())?.now.id, "the snapshot of A, sent later but taken earlier, replaced B").toBe(2);
    // A's end (cleared at 7) arrives last: B is newer than the end, so nothing is cleared; the App asks again
    const asked = nowRequests.length;
    fire("playback-ended", endedEvent(1, 7));
    const after = miniPlayer(await settle());
    expect.soft(after?.now.id, "A's end cleared B").toBe(2);
    expect(nowRequests.length).toBe(asked + 1);
    nowRequests[asked].resolve(snap(9, play(2, "B 第 2 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(2);
  });

  // 3b fix 1 (review 1, H6): A ended by itself while B started; B's record was in place before A's end reached
  // the record (`remove(A) → begin(B) → end_now(A)`), so A's end cleared nothing and carries no version (null).
  // Before fix 1 the end borrowed B's version (8) and B's own answer at 8 was dropped as "not newer than the end":
  // the video area and the mini player vanished until the backend's next version.
  it("H6: A's end that cleared nothing (version null) arrives first, then B's snapshot at B's own version: B shows", async () => {
    render();
    await settle();
    fire("now-playing", null);
    render();
    nowRequests[0].resolve(snap(5, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(1);
    // A's end: it names the play shown, so the area clears; the App asks for the newest record
    const asked = nowRequests.length;
    fire("playback-ended", endedEvent(1, null));
    expect(miniPlayer(await settle())).toBeUndefined();
    expect(nowRequests.length).toBe(asked + 1);
    // the answer is B at 8 — the version B began at (A's end moved no version)
    nowRequests[asked].resolve(snap(8, play(2, "B 第 2 集")));
    expect(miniPlayer(await settle())?.now.id, "B's snapshot at B's own version was dropped").toBe(2);
  });

  it("H6: B's snapshot at 8 arrives first, then A's end that cleared nothing: B stays, and a late A at 6 is dropped", async () => {
    render();
    await settle();
    fire("now-playing", null);
    render();
    nowRequests[0].resolve(snap(5, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(1);
    fire("now-playing", null);
    render();
    fire("now-playing", null);
    render();
    expect(nowRequests).toHaveLength(3);
    nowRequests[1].resolve(snap(8, play(2, "B 第 2 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(2);
    const asked = nowRequests.length;
    fire("playback-ended", endedEvent(1, null));
    expect(miniPlayer(await settle())?.now.id, "A's end cleared B").toBe(2);
    expect(nowRequests.length).toBe(asked + 1);
    nowRequests[2].resolve(snap(6, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id, "a late A replaced B").toBe(2);
    nowRequests[asked].resolve(snap(8, play(2, "B 第 2 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(2);
  });

  // phase 3 OSC: 小窗 on mpv's control bar: the app says so, the App leaves the 正在播放 page (the
  // corner box shows on the shelf) and reads the record again
  it("小窗 from the control bar is listened for and asks for the record again", async () => {
    render();
    await settle();
    expect(listeners.has("show-mini")).toBe(true);
    fire("now-playing", null);
    render();
    nowRequests[0].resolve(snap(1, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(1);
    const asked = nowRequests.length;
    fire("show-mini", 1);
    await settle();
    expect(nowRequests.length).toBe(asked + 1);
    nowRequests[asked].resolve(snap(2, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(1);
  });

  it("the end of the play shown clears the video at once; an answer for that play arriving later does not bring it back", async () => {
    render();
    await settle();
    fire("now-playing", null);
    render();
    nowRequests[0].resolve(snap(5, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle())?.now.id).toBe(1);
    // a read of A is in flight when A ends (cleared at 6)
    fire("now-playing", null);
    render();
    fire("playback-ended", endedEvent(1, 6));
    expect(miniPlayer(await settle()), "the end of the play shown did not clear it").toBeUndefined();
    // the end asked again; the old read answers A (taken at 5: stale), the new one answers nothing (6)
    expect(nowRequests).toHaveLength(3);
    nowRequests[1].resolve(snap(5, play(1, "A 第 1 集")));
    expect(miniPlayer(await settle()), "a stale answer brought the ended play back").toBeUndefined();
    nowRequests[2].resolve(snap(6, null));
    expect(miniPlayer(await settle())).toBeUndefined();
  });
});
