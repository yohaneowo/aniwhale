// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "@/lib/api";
import { memberApi } from "@/lib/member";
import type { AnimeStatistics, MemberStatistics } from "@/lib/member-types";
import * as nav from "@/lib/nav";
import type { Dashboard } from "@/lib/stats-types";
import { HomePage } from "./home";
import { StatsPage } from "./stats";

const anime: AnimeStatistics = {
  watched: 386,
  episodes: 4912,
  rated: 200,
  mean: 6.9,
  distribution: [0, 0, 1, 3, 9, 50, 80, 45, 10, 2],
  compared: { count: 190, mine: 6.8, bangumi: 7.1, above: 72 },
  genres: [{ name: "Fantasy", share: 0.7 }, { name: null, share: 0.3 }],
  style: { bite: 30, fresh: 65, volume: 90, depth: null, diversity: 85 },
  favourites: [{ role: "studio", name: "マッドハウス", average: 8.94, count: 11 }],
};
const found = (over: Partial<MemberStatistics> = {}): MemberStatistics => ({ synced_at: "2027-01-02T03:04:05Z", syncing: false, anime, stale: false, error: null, ...over });
const dashboard: Dashboard = {
  range: "season", scope: "shelf", since: null, until: null, previous_label: null,
  sync: { state: "ok", fetched_at: null, items: 1, skipped: 0 },
  episodes: { distinct: 1234, rewatches: 0, movies: 0, previous: null },
  watching: 2, want: 0, finished: 0, finished_previous: null, pending_sync: 0, unmapped: 0,
  resume: [], bars: [], days: [], progress: [], stalled: [],
  ratings: { counts: [0, 0, 0, 0, 0, 0, 0, 1, 0, 0], total: 1, enough: false },
};

let box: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  window.localStorage.clear();
  vi.spyOn(nav, "useNav").mockReturnValue({ route: { page: "home" }, go: vi.fn(), back: vi.fn() });
  vi.spyOn(api, "shelf").mockResolvedValue([]);
  vi.spyOn(api, "statsDashboard").mockImplementation(async (range, scope) => ({ dashboard: { ...dashboard, range, scope }, member: true, moviehub_url: "" }));
  vi.spyOn(api, "statsRefresh").mockResolvedValue({ outcome: "unchanged" } as never);
  box = document.body.appendChild(document.createElement("div"));
  root = createRoot(box);
});
afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
const mount = (page: React.ReactNode) => act(async () => root.render(page));
const title = () => box.querySelector("h1")?.textContent;
const click = (label: string) => act(async () => [...box.querySelectorAll("button")].find((b) => (b.getAttribute("aria-label") ?? b.textContent) === label)!.click());

it("統計 opens with a member's style and remembers 追番進度", async () => {
  vi.spyOn(memberApi, "statistics").mockResolvedValue(found());
  await mount(<StatsPage />);
  expect(title()).toBe("片海漫遊者");
  for (const text of ["最突出：數量、多樣性", "看過 386 部動漫", "4912 集次", "均分 6.8，Bangumi 7.1", "38% 評分高於 Bangumi", "マッドハウス", "動畫製作，11 部", "8.9"]) expect(box.textContent, text).toContain(text);
  expect(box.querySelector('[aria-label="類型：奇幻 70%、其他 30%"]')).not.toBeNull();
  expect(box.querySelector('[aria-label="風格雷達：毒舌 30、探索 65、數量 90、深度 —、多樣性 85"]')).not.toBeNull();
  await click("追番進度");
  expect(title()).toBe("統計");
  expect(box.textContent).not.toContain("MovieHub");
  await act(async () => root.unmount());
  root = createRoot(box);
  await mount(<StatsPage />);
  expect(title()).toBe("統計");
});

it("old numbers show at once and are asked for again; a failure keeps them and says so", async () => {
  const ask = vi.spyOn(memberApi, "statistics").mockImplementation(async (refresh) => (refresh ? found({ anime: { ...anime, watched: 387 } }) : found({ stale: true })));
  await mount(<StatsPage />);
  expect(ask.mock.calls).toEqual([[false], [true]]);
  expect(box.textContent).toContain("看過 387 部動漫");
  ask.mockResolvedValue(found({ stale: true, error: "連不上伺服器" }));
  await click("重整");
  expect(box.textContent).toContain("讀不到網站，先顯示上次的數字：連不上伺服器");
  expect(box.textContent).toContain("看過 386 部動漫");
  ask.mockRejectedValue("網站壞了");
  await click("重整");
  expect(box.textContent).toContain("讀不到網站的統計：網站壞了");
});

it("without the website's numbers 統計 is the board alone; before the first sync it says so", async () => {
  const ask = vi.spyOn(memberApi, "statistics").mockResolvedValue(null);
  await mount(<StatsPage />);
  expect(title()).toBe("統計");
  expect(box.textContent).not.toContain("觀影風格");
  ask.mockResolvedValue(found({ anime: null, synced_at: null, syncing: true }));
  await act(async () => root.unmount());
  root = createRoot(box);
  await mount(<StatsPage />);
  expect(box.textContent).toContain("網站還在整理你的觀看紀錄");
  expect(box.textContent).toContain("在網站上看完整統計");
  await click("追番進度");
  expect(box.textContent).toContain("MovieHub");
});

it("the home page says so when its numbers are the last ones it got", async () => {
  vi.spyOn(memberApi, "statistics").mockResolvedValue(found({ stale: true, error: "連不上伺服器" }));
  await mount(<HomePage onPlayStarted={vi.fn()} />);
  expect(box.textContent).toContain("看過的動漫386部");
  expect(box.textContent).toContain("讀不到網站，這是上次的數字");
});

it("the home page shows the website's totals, and the app's own while the website is slow", async () => {
  vi.useFakeTimers();
  let answer = (_: MemberStatistics | null) => {};
  vi.spyOn(memberApi, "statistics").mockReturnValue(new Promise((resolve) => (answer = resolve)));
  await mount(<HomePage onPlayStarted={vi.fn()} />);
  expect(box.textContent).not.toContain("看過的集數");
  await act(async () => vi.advanceTimersByTime(600));
  expect(box.textContent).toContain("看過的集數");
  await act(async () => answer(found()));
  expect(box.textContent).not.toContain("讀不到網站");
  for (const text of ["看過的動漫386部", "共 4,912 集次", "均分 6.8Bangumi 7.1", "片海漫遊者"]) expect(box.textContent, text).toContain(text);
  expect(box.textContent).not.toContain("看過的集數");
});
