// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "@/App";
import { api } from "@/lib/api";
import * as format from "@/lib/format";
import { list } from "@/lib/media-fixtures";
import type { NowPlaying } from "@/lib/media-types";
import { NavProvider, type Route } from "@/lib/nav";
import { setRemoteSending } from "@/lib/sending";
import { theaterApi } from "@/lib/theater";
import { resetTheaterIdentity } from "@/lib/theater-identity";

const listeners = new Map<string, (event: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return () => listeners.delete(name);
  },
}));

const work = { id: 7, bgm_id: null, name: "Show", name_cn: "", air_date: null, platform: "TV", eps: 2, image_url: "", shelf: null };
const files = [1, 2].map((episode) => ({
  id: episode + 10, folder_id: 1, path: `${episode}.mkv`, episode, size: 1, position_sec: 75, duration_sec: 900, percent: 8,
}));
const playing: NowPlaying = {
  id: 1, title: "First", source: "file", work_id: 7, episode: 1, paused: false, position: 0, duration: 900, fullscreen: false,
  media_key: null, danmaku: "loading", danmaku_loaded: false, danmaku_note: null, offset: 0, shift: 0, enabled: true, shown: 0,
};
const locked = { live_write: false, sending: true, pending_plans: 1 };
let box: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("scrollTo", vi.fn());
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  box = document.body.appendChild(document.createElement("div"));
  root = createRoot(box);
  vi.spyOn(api, "updateStatus").mockRejectedValue(new Error("offline"));
  vi.spyOn(api, "playerView").mockResolvedValue(true);
  vi.spyOn(api, "appStatus").mockImplementation(async () => ({ ...locked }));
  vi.spyOn(api, "folders").mockResolvedValue([{ folder: { id: 1, path: "Shows", work_id: 7 }, work_name: work.name, files }]);
  vi.spyOn(api, "workTitles").mockResolvedValue([work]);
  vi.spyOn(api, "workDetail").mockResolvedValue({
    work, folders: [], mapping: null, other_files: [], rating: null,
    episodes: files.map((file) => ({ ep: file.episode, watched: false, files: [file] })),
    plans: [{
      work_name: work.name, bodies: [],
      plan: {
        id: 1, work_id: 7, status: "pending", created_at: "", decided_at: null, result: null, hash: "test",
        target: { kind: "show", title: work.name, trakt_id: 7 }, ops: [], notes: [],
      },
    }],
  });
  vi.spyOn(api, "workMedia").mockResolvedValue({ episodes: {}, bt_enabled: false, danmaku_source: { state: "not_configured", reason: "off" } });
  vi.spyOn(theaterApi, "identity").mockResolvedValue({ gen: 1, member: false });
});

afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  listeners.clear();
  setRemoteSending(false);
  resetTheaterIdentity();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function mount(initial: Route) {
  await act(async () => root.render(<NavProvider initial={initial}><App /></NavProvider>));
  await vi.dynamicImportSettled();
}
const fire = (name: string, payload: unknown) => act(async () => listeners.get(name)!({ payload }));
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const miniPlayer = () => box.querySelector('[aria-label="正在播放（縮小）"]');

it.each(["library", "work"] as const)("keeps %s rows out of App polls and plays the selected file after unlock", async (page) => {
  // These formatters run in the page itself, even when the episode controls can skip rendering.
  const render = vi.spyOn(format, page === "library" ? "formatTime" : "workTitle");
  let version = 0;
  const now = vi.spyOn(api, "nowPlaying").mockImplementation(async () => ({
    version: ++version, now: { ...playing, position: version * 3 },
  }));
  await mount(page === "library" ? { page } : { page, workId: 7 });
  const play = box.querySelector<HTMLButtonElement>(page === "library" ? "main li:nth-child(2) button" : 'button[title="2.mkv"]')!;
  expect(play.disabled).toBe(true);
  expect(render).toHaveBeenCalled();
  render.mockClear();

  await fire("now-playing", null);
  expect(miniPlayer()?.textContent).toContain("First");
  for (let i = 0; i < 3; i++) await advance(3000);
  expect(now).toHaveBeenCalledTimes(4);
  expect(api.appStatus).toHaveBeenCalledTimes(7);
  expect(render).not.toHaveBeenCalled();

  vi.mocked(api.appStatus).mockRejectedValueOnce(new Error("busy")).mockResolvedValue({ ...locked, sending: false });
  await advance(1500);
  expect(play.disabled).toBe(true);
  await advance(1500);
  expect(play.disabled).toBe(false);
  expect(render).toHaveBeenCalled();

  vi.spyOn(api, "playFile").mockResolvedValue({ file_id: 12, item_id: 0, source: "file", file_name: "2.mkv", resume_from: 75, already: false, raised: false });
  now.mockResolvedValue({ version: version + 1, now: { ...playing, id: 2, title: "Second", episode: 2 } });
  await act(async () => play.click());
  expect(api.playFile).toHaveBeenCalledWith(12);
  expect(box.querySelector('[role="status"]')?.textContent).toContain("1:15");
  expect(box.querySelector("main")?.textContent).toContain("Second");
  expect(miniPlayer()).toBeNull();
});

it("updates work confirmation and theater access in place, then reloads the work on playback end", async () => {
  vi.spyOn(api, "nowPlaying").mockResolvedValue({ version: 1, now: playing });
  vi.spyOn(api, "findSources").mockResolvedValue(list([], { episode: 1 }));
  vi.spyOn(theaterApi, "status").mockResolvedValue({ memberId: "m", gate: "ready", jellyfin: "ok" });
  vi.spyOn(theaterApi, "mapping").mockResolvedValue({ itemId: null, how: null, episodes: [] });
  await mount({ page: "work", workId: 7 });
  await fire("now-playing", null);
  const confirm = box.querySelector<HTMLButtonElement>("[data-confirm]")!;
  expect(confirm.dataset.confirm).toBe("dry_run");
  vi.mocked(api.appStatus).mockResolvedValue({ ...locked, live_write: true });
  await advance(1500);
  expect(confirm.dataset.confirm).toBe("live");
  expect(confirm.disabled).toBe(true);

  const find = [...box.querySelectorAll("button")].find((button) => button.textContent.includes("找來源"))!;
  await act(async () => find.click());
  vi.mocked(theaterApi.identity).mockResolvedValue({ gen: 2, member: true });
  await fire("theater-identity", 2);
  expect(box.querySelector("[data-theater-block]")).not.toBeNull();
  vi.mocked(theaterApi.identity).mockResolvedValue({ gen: 3, member: false });
  await fire("theater-identity", 3);
  expect(box.querySelector("[data-theater-block]")).toBeNull();
  expect(api.workDetail).toHaveBeenCalledTimes(1);

  vi.mocked(api.nowPlaying).mockResolvedValue({ version: 3, now: null });
  await fire("playback-ended", { play_id: 1, version: 2, episode: 1, percent: 40, watched: false });
  expect(api.workDetail).toHaveBeenCalledTimes(2);
  expect(find.isConnected).toBe(false);
  expect(miniPlayer()).toBeNull();
  expect(box.querySelector('[role="status"]')?.textContent).toContain("40%");
});
