// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "@/lib/api";
import * as nav from "@/lib/nav";
import type { Dashboard, ResumeRow } from "@/lib/stats-types";
import type { ShelfItem } from "@/lib/types";
import { HomePage } from "./home";

const item = (id: number, name: string): ShelfItem => ({
  work: { id, bgm_id: null, name, name_cn: "", air_date: null, platform: "TV", eps: 12, image_url: `https://lain.bgm.tv/${id}.jpg`, shelf: "watching" },
  mapping_status: null, files: 1, watched: 3, rating: null, pending_plan: false,
});
const resume: ResumeRow = { work_id: 1, title: "First", episode: 4, position_sec: 300, duration_sec: 1440, percent: 21, updated_at: "2027-01-02T00:00:00Z", source: { kind: "file", file_id: 44 } };
const days = Array.from({ length: 14 }, (_, i) => ({
  date: `2027-01-${String(i + 1).padStart(2, "0")}`,
  episodes: i === 13 ? 2 : 0,
  works: i === 13 ? [{ work_id: 2, title: "Second", episodes: 1 }, { work_id: null, title: "Elsewhere", episodes: 1 }] : [],
}));
const board = (over: Partial<Dashboard> = {}): Dashboard => ({
  range: "all", scope: "all_trakt", since: null, until: null, previous_label: null,
  sync: { state: "ok", fetched_at: null, items: 1, skipped: 0 },
  episodes: { distinct: 1234, rewatches: 0, movies: 0, previous: null },
  watching: 2, want: 0, finished: 0, finished_previous: null, pending_sync: 0, unmapped: 0,
  resume: [resume], bars: [], days, progress: [], stalled: [],
  ratings: { counts: [0, 0, 0, 0, 0, 0, 0, 1, 0, 0], total: 1, enough: false },
  ...over,
});

let box: HTMLDivElement;
let root: Root;
const go = vi.fn();
const started = vi.fn();

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  window.localStorage.clear();
  go.mockClear();
  vi.spyOn(nav, "useNav").mockReturnValue({ route: { page: "home" }, go, back: vi.fn() });
  box = document.body.appendChild(document.createElement("div"));
  root = createRoot(box);
});
afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
const mount = () => act(async () => root.render(<HomePage onPlayStarted={started} />));
const button = (text: string) => [...box.querySelectorAll("button")].find((b) => b.textContent.trim() === text);
const click = (text: string) => act(async () => button(text)!.click());

it("goes on with the newest stop, and 換一部 turns to the next work and back", async () => {
  vi.spyOn(api, "shelf").mockResolvedValue([item(2, "Second"), item(1, "First")]);
  vi.spyOn(api, "statsDashboard").mockResolvedValue({ dashboard: board(), member: false, moviehub_url: "" });
  const file = { file_id: 44, item_id: 0, source: "file" as const, file_name: "4.mkv", resume_from: 300, already: false, raised: false };
  const play = vi.spyOn(api, "playFile").mockResolvedValue(file);
  await mount();
  expect(box.querySelector("h1")?.textContent).toBe("First");
  expect(box.textContent).toContain("第 4 集，還有 19 分鐘");
  await click("繼續看");
  expect(play).toHaveBeenCalledWith(44);
  expect(started).toHaveBeenCalledWith(file);

  await click("換一部");
  expect(box.querySelector("h1")?.textContent).toBe("Second");
  expect(box.textContent).toContain("3/12 集");
  expect(button("繼續看")).toBeUndefined();
  await click("選集數");
  expect(go).toHaveBeenCalledWith({ page: "work", workId: 2 });
  await click("換一部");
  expect(box.querySelector("h1")?.textContent).toBe("First");
});

it("shows the totals, says when there are too few ratings, and remembers 時間線", async () => {
  vi.spyOn(api, "shelf").mockResolvedValue([item(1, "First"), item(2, "Second")]);
  vi.spyOn(api, "statsDashboard").mockResolvedValue({ dashboard: board(), member: false, moviehub_url: "" });
  await mount();
  expect(box.textContent).toContain("1,234");
  expect(box.textContent).toContain("Trakt 上的全部紀錄");
  expect(box.textContent).toContain("評分還不夠多（1 筆）");
  await click("時間線");
  expect(box.querySelectorAll("ol > li")).toHaveLength(14);
  const last = box.querySelector("ol > li:last-child")!;
  expect(last.textContent).toContain("今天2 集");
  // what is not on the shelf has no page to open
  expect(last.querySelectorAll("button")).toHaveLength(1);
  await act(async () => last.querySelector("button")!.click());
  expect(go).toHaveBeenCalledWith({ page: "work", workId: 2 });
  await act(async () => root.unmount());
  root = createRoot(box);
  await mount();
  expect(box.querySelectorAll("ol > li")).toHaveLength(14);
});

it("counts this computer's records without Trakt, and still offers the shelf when the statistics fail", async () => {
  vi.spyOn(api, "shelf").mockResolvedValue([item(1, "First"), item(2, "Second")]);
  const read = vi.spyOn(api, "statsDashboard").mockResolvedValue({ dashboard: board({ sync: { state: "not_logged_in", fetched_at: null, items: 0, skipped: 0 } }), member: false, moviehub_url: "" });
  await mount();
  expect(box.textContent).toContain("這台電腦的紀錄");
  expect(box.querySelector("h2 + p")?.textContent).toBe("6集");
  await act(async () => root.unmount());
  root = createRoot(box);
  read.mockRejectedValue(new Error("locked"));
  await mount();
  expect(box.textContent).toContain("讀不到觀看紀錄：locked");
  expect(box.querySelector("h1")?.textContent).toBe("First");
});

it("an empty shelf leads to the calendar", async () => {
  vi.spyOn(api, "shelf").mockResolvedValue([]);
  vi.spyOn(api, "statsDashboard").mockResolvedValue({ dashboard: board({ resume: [] }), member: false, moviehub_url: "" });
  await mount();
  await click("看時間表");
  expect(go).toHaveBeenCalledWith({ page: "calendar" });
});
