// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "@/App";
import { api } from "@/lib/api";
import * as format from "@/lib/format";
import * as media from "@/lib/media";
import { list } from "@/lib/media-fixtures";
import type { NowPlaying, NowSnapshot } from "@/lib/media-types";
import { NavProvider, type Route } from "@/lib/nav";
import { planView } from "@/lib/plan-fixtures";
import { setRemoteSending } from "@/lib/sending";
import { theaterApi } from "@/lib/theater";
import { resetTheaterIdentity } from "@/lib/theater-identity";
import type { Settings } from "@/lib/types";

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
  if (page === "work") await act(async () => box.querySelector<HTMLButtonElement>('button[data-ep="2"]')!.click());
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

async function checkPagePolls(page: "cache" | "plans", selector: string) {
  // These run during render even when React can reuse the existing DOM.
  const render = page === "cache" ? vi.spyOn(media, "formatBytes") : vi.spyOn(format, "planCounts");
  let reply!: (snapshot: NowSnapshot) => void;
  const now = vi.spyOn(api, "nowPlaying")
    .mockResolvedValueOnce({ version: 1, now: playing })
    .mockImplementationOnce(() => new Promise((resolve) => { reply = resolve; }))
    .mockResolvedValueOnce({ version: 3, now: { ...playing, title: "Latest" } })
    .mockResolvedValue({ version: 5, now: null });
  await mount({ page });
  const action = box.querySelector<HTMLButtonElement>(selector)!;
  expect(action.disabled).toBe(true);
  expect(render).toHaveBeenCalled();
  render.mockClear();

  await advance(1500);
  expect(api.appStatus).toHaveBeenCalledTimes(2);
  expect(now).not.toHaveBeenCalled();
  expect(render).not.toHaveBeenCalled();

  await fire("now-playing", null);
  await advance(3000);
  await advance(3000);
  expect(now).toHaveBeenCalledTimes(3);
  expect(api.appStatus).toHaveBeenCalledTimes(6);
  await act(async () => reply({ version: 2, now: null }));
  expect(miniPlayer()?.textContent).toContain("Latest");
  expect(render).not.toHaveBeenCalled();

  vi.mocked(api.appStatus).mockRejectedValueOnce(new Error("busy")).mockResolvedValue({ ...locked, sending: false });
  await advance(1500);
  expect(action.disabled).toBe(true);
  await advance(1500);
  expect(action.disabled).toBe(false);
  expect(render).toHaveBeenCalled();

  await fire("playback-ended", { play_id: 1, version: 4, episode: 1, percent: 40, watched: false });
  expect(miniPlayer()).toBeNull();
  expect(action.isConnected).toBe(false);
}

it("skips cache rows during App polls and plays the selected item from the refreshed list", async () => {
  const rows = files.map((file) => ({
    item: {
      id: file.id, work_id: work.id, episode: file.episode, site: "", title: file.path, source_url: "", info_hash: null,
      file_index: 0, file_name: file.path, file_len: 1, dir: "", state: "complete" as const, have_bytes: 1, uploaded_bytes: 0,
      error: null, media_key: null, position_sec: null, duration_sec: null, percent: null, added_at: "", updated_at: "",
    },
    work_name: work.name, bytes: 1, running: false, finished: true,
  }));
  vi.spyOn(api, "cacheList").mockResolvedValueOnce([rows[0]]).mockResolvedValue(rows);
  await checkPagePolls("cache", "main li button");
  expect(api.cacheList).toHaveBeenCalledTimes(2);
  vi.spyOn(api, "cachePlay").mockResolvedValue({
    file_id: 0, item_id: 12, source: "cache", file_name: "2.mkv", resume_from: 75, already: false, raised: false,
  });
  vi.mocked(api.nowPlaying).mockResolvedValue({ version: 6, now: { ...playing, id: 2, title: "Second" } });
  await act(async () => box.querySelector<HTMLButtonElement>("main li:nth-child(2) button")!.click());
  expect(api.cachePlay).toHaveBeenCalledWith(12);
  expect(box.querySelector("main")?.textContent).toContain("Second");
});

it("skips plan cards during App polls and waits for fresh settings after playback ends", async () => {
  const settings: Settings = {
    live_write: false, show_rating_write: false, trakt_client_id: "", trakt_redirect_uri: "", trakt_default_redirect_uri: "", mpv_path: "",
  };
  let finish!: (value: Settings) => void;
  vi.spyOn(api, "settings")
    .mockResolvedValueOnce(settings)
    .mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }))
    .mockResolvedValue(settings);
  const pending = [planView({ id: 9 }), planView({ id: 10, hash: "selected" })];
  vi.spyOn(api, "plans").mockImplementation(async (statuses) => statuses.includes("pending") ? pending : []);
  vi.spyOn(api, "recentPlans").mockResolvedValue([]);
  vi.spyOn(api, "holds").mockResolvedValue([]);
  await checkPagePolls("plans", "[data-confirm]");
  expect(api.settings).toHaveBeenCalledTimes(2);
  const confirm = box.querySelector<HTMLButtonElement>('[data-plan-id="10"] [data-confirm]')!;
  expect(confirm.disabled).toBe(true);
  expect(confirm.dataset.confirm).toBe("unknown");
  await act(async () => finish(settings));
  expect(confirm.disabled).toBe(false);
  expect(confirm.dataset.confirm).toBe("dry_run");
  vi.spyOn(api, "confirmPlanDryRun").mockResolvedValue({ outcome: "dry_run", plan_id: 10, bodies: [] });
  const reads = vi.mocked(api.appStatus).mock.calls.length;
  await act(async () => confirm.click());
  expect(api.confirmPlanDryRun).toHaveBeenCalledWith(10, "selected");
  expect(api.appStatus).toHaveBeenCalledTimes(reads + 1);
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
