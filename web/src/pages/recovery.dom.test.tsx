// @vitest-environment jsdom
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DanmakuRecheckButton } from "@/components/danmaku-recheck";
import { SendingBanner } from "@/components/sending-banner";
import { setInvoker } from "@/lib/api";
import { RECHECK_GAP_MS } from "@/lib/media";
import { setRemoteSending } from "@/lib/sending";
import { CachePage } from "./cache";
import { CalendarPage } from "./calendar";
import { LibraryPage } from "./library";
import { PlansPage } from "./plans";
import { SettingsPage } from "./settings";
import { WorkPage } from "./work";

const go = vi.fn();
vi.mock("@/lib/nav", () => ({ useNav: () => ({ go, back: vi.fn() }) }));
vi.mock("@/lib/events", () => ({ listenWhileMounted: () => () => {} }));

let box: HTMLDivElement;
let root: Root;
const noop = () => {};
const show = (children: ReactNode) => act(async () => root.render(children));
const button = (label: string) => {
  const match = [...box.querySelectorAll("button")].find((b) => b.textContent?.trim() === label);
  if (!match) throw new Error(`Missing button ${label}`);
  return match;
};
const click = (label: string) => act(async () => button(label).click());

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  box = document.body.appendChild(document.createElement("div"));
  root = createRoot(box);
});

afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  setRemoteSending(false);
  setInvoker(async () => Promise.reject(new Error("no invoker")));
  vi.useRealTimers();
  vi.unstubAllGlobals();
  go.mockClear();
});

it("shows failures for every plan section and allows retry without claiming to be loading", async () => {
  setInvoker(async () => { throw new Error("offline"); });
  await show(<PlansPage onChange={noop} />);
  for (const label of ["「實寫」設定", "待確認差異", "未結案的寫入", "待對帳", "最近處理過的"]) {
    expect(box.textContent).toContain(`讀不到${label}：offline`);
  }
  expect(box.textContent).not.toMatch(/讀取中|正在讀|沒有待確認/);
  setInvoker(async <T,>(cmd: string) => (cmd === "settings_get" ? { live_write: false } : []) as T);
  await click("再試一次");
  expect(box.textContent).toContain("沒有待確認的差異");
  expect(box.textContent).toContain("實寫關閉中");
  expect(box.querySelector("[role=alert]")).toBeNull();
});

it("renders failed initial settings and cache reads with an actionable retry", async () => {
  setInvoker(async () => { throw new Error("offline"); });
  for (const page of [<SettingsPage onChange={noop} />, <CachePage onPlayStarted={noop} />]) {
    await show(page);
    expect(box.querySelector("[role=alert]")?.textContent).toContain("offline");
    expect(button("再試一次").disabled).toBe(false);
    expect(box.textContent).not.toContain("讀取中");
  }
});

it("does not present an assigned folder as unassigned when the shelf read fails", async () => {
  setInvoker(async <T,>(cmd: string) => {
    if (cmd === "folders") return [{ folder: { id: 1, path: "A", work_id: 4 }, files: [] }] as T;
    throw new Error("offline");
  });
  await show(<LibraryPage onPlayStarted={noop} />);
  expect(box.textContent).toContain("讀不到書架");
  expect(box.querySelector("select")).toBeNull();
});

it("allows retrying a failed calendar add on either shelf", async () => {
  let attempts = 0;
  setInvoker(async <T,>(cmd: string) => {
    if (cmd === "calendar") return { days: [{ weekday: 1, items: [{ id: 7, name: "A" }] }] } as T;
    if (cmd === "add_work" && ++attempts === 1) throw new Error("offline");
    return null as T;
  });
  await show(<CalendarPage />);
  await click("想看");
  expect(box.textContent).toContain("offline");
  await click("在看");
  expect(box.textContent).toContain("已加入在看");
  expect(box.textContent).not.toContain("offline");
});

it("keeps automatic matches available after a failed Trakt search", async () => {
  const checked = [{ trakt_id: 12, kind: "movie", title: "automatic match" }];
  setInvoker(async <T,>(cmd: string) => {
    if (cmd === "work_detail") return { work: { id: 1, name: "A" }, mapping: { status: "uncertain", candidates: { checked } }, plans: [], folders: [], episodes: [], other_files: [] } as T;
    if (cmd === "trakt_search") throw new Error("search offline");
    return null as T;
  });
  await show(<WorkPage workId={1} liveWrite={false} onPlayStarted={noop} onChange={noop} />);
  await click("搜尋 Trakt");
  expect(box.textContent).toContain("search offline");
  expect(box.textContent).toContain("automatic match");
});

it("ignores reversed search replies and stays on the work after a failed removal", async () => {
  const searches: ((results: unknown[]) => void)[] = [];
  vi.stubGlobal("confirm", () => true);
  setInvoker(async <T,>(cmd: string) => {
    if (cmd === "work_detail") return { work: { id: 1, name: "A" }, mapping: null, plans: [], folders: [], episodes: [], other_files: [] } as T;
    if (cmd === "trakt_search") return new Promise<T>((resolve) => searches.push((results) => resolve(results as T)));
    if (cmd === "remove_work") throw new Error("cannot remove");
    return null as T;
  });
  await show(<WorkPage workId={1} liveWrite={false} onPlayStarted={noop} onChange={noop} />);
  await click("搜尋 Trakt");
  await click("搜尋 Trakt");
  await act(async () => searches[1]([{ trakt_id: 2, kind: "movie", title: "latest" }]));
  await act(async () => searches[0]([{ trakt_id: 1, kind: "movie", title: "obsolete" }]));
  expect(box.textContent).toContain("latest");
  expect(box.textContent).not.toContain("obsolete");
  await click("從書架移除");
  expect(box.textContent).toContain("cannot remove");
  expect(go).not.toHaveBeenCalled();
});

it("drops an abort result that arrives during the next send", async () => {
  let finish!: () => void;
  const abort = new Promise<boolean>((resolve) => { finish = () => resolve(true); });
  setInvoker(async <T,>() => (await abort) as T);
  setRemoteSending(true);
  await show(<SendingBanner />);
  await click("中止送出");
  await act(async () => setRemoteSending(false));
  await act(async () => setRemoteSending(true));
  await act(async () => finish());
  expect(box.textContent).toContain("正在送出");
  expect(box.textContent).not.toContain("已要求中止");
});

it("remembers the cooldown across mounts and only for the same media key", async () => {
  vi.useFakeTimers();
  const recheck = (mediaKey: string) => <DanmakuRecheckButton mediaKey={mediaKey} locked={false} onRecheck={noop} />;
  await show(recheck("A"));
  await click("重新比對");
  await show(recheck("B"));
  expect(button("重新比對").disabled).toBe(false);
  await show(null);
  await show(recheck("A"));
  expect(button("重新比對").disabled).toBe(true);
  await act(async () => { vi.advanceTimersByTime(RECHECK_GAP_MS); });
  expect(button("重新比對").disabled).toBe(false);
});
