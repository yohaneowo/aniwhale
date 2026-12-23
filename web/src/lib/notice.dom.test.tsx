// @vitest-environment jsdom
// Review 3 A1: the app's one-line notice (the end or start of a play) in a real DOM (jsdom). One
// about a 放映廳 play is the member's watching data (the episode, how far): it shows only while the
// identity it is about is the one now, and goes at once when the identity changes. Files, BT and
// cache keep theirs as before.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { setInvoker } from "@/lib/api";
import type { PlayStarted } from "@/lib/media-types";
import { endedNotice, startedNotice, useNotice, type Notice } from "@/lib/notice";
import { identityChanged, refreshTheaterIdentity, resetTheaterIdentity } from "@/lib/theater-identity";
import type { PlaybackEnded } from "@/lib/types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let server: { gen: number; member: boolean };
let set: (n: Notice | string | null) => void = () => undefined;

/** The App's notice line, as App shows it. */
function Line() {
  const [text, setText] = useNotice();
  set = setText;
  return <p role="status">{text ?? ""}</p>;
}

const ended = (over: Partial<PlaybackEnded>): PlaybackEnded => ({
  play_id: 7,
  version: 3,
  file_id: 0,
  work_id: 1,
  episode: 3,
  percent: 40,
  watched: false,
  prepared: null,
  note: null,
  error: null,
  ...over,
});

let root: Root;
let box: HTMLDivElement;
const flush = () => act(async () => new Promise((r) => setTimeout(r, 0)));
const shown = () => box.textContent ?? "";

beforeEach(async () => {
  resetTheaterIdentity();
  server = { gen: 5, member: true };
  setInvoker(async <T,>(cmd: string) => {
    if (cmd !== "theater_identity") throw new Error(`unexpected ${cmd}`);
    return { gen: server.gen, member: server.member } as T;
  });
  await refreshTheaterIdentity();
  box = document.createElement("div");
  document.body.appendChild(box);
  root = createRoot(box);
  await act(async () => root.render(<Line />));
});

afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  setInvoker(async () => Promise.reject(new Error("no invoker")));
});

describe("a 放映廳 play's notice goes with its identity (review 3 A1)", () => {
  it("正常結束→換會員: A's end shows while A is the member; once B is, it is gone and does not come back", async () => {
    const n = endedNotice(ended({ theater_gen: 5 }));
    expect(n).not.toBeNull();
    await act(async () => set(n));
    expect(shown()).toContain("第 3 集看到 40%");
    server = { gen: 6, member: true };
    await act(async () => identityChanged(6));
    expect(shown()).toBe("");
    await flush();
    await flush();
    expect(shown()).toBe("");
  });

  it("換會員→晚到的結束: A's end that comes after B is the member shows nothing of it", async () => {
    server = { gen: 6, member: true };
    await act(async () => identityChanged(6));
    await flush();
    expect(endedNotice(ended({ theater_gen: 5 }))).toBeNull();
    // what shows stays as it was (here nothing): App takes no notice from it
    expect(shown()).toBe("");
  });

  it("A's start (its resume time) goes the same way", async () => {
    const r: PlayStarted = { file_id: 0, item_id: 0, resume_from: 754, source: "theater", file_name: "某劇 第 3 集", already: false, raised: false, theater_gen: 5 };
    await act(async () => set(startedNotice(r)));
    expect(shown()).not.toBe("");
    await act(async () => identityChanged(6));
    expect(shown()).toBe("");
    expect(startedNotice(r)).toBeNull();
  });

  it("a file's end (and any other notice) is as before: shown, and kept through an identity change", async () => {
    const n = endedNotice(ended({ file_id: 9, theater_gen: null }));
    await act(async () => set(n));
    expect(shown()).toContain("第 3 集看到 40%");
    server = { gen: 6, member: true };
    await act(async () => identityChanged(6));
    await flush();
    expect(shown()).toContain("第 3 集看到 40%");
    await act(async () => set("另一則提示"));
    await act(async () => identityChanged(7));
    expect(shown()).toBe("另一則提示");
    const file: PlayStarted = { file_id: 9, item_id: 0, resume_from: null, source: "file", file_name: "x.mkv", already: false, raised: false };
    expect(startedNotice(file)).not.toBeNull();
  });
});
