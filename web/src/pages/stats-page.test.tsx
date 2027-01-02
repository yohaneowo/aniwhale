import type { ReactElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { elements, mockReact, renderer, textOf, unmount } from "@/test/hooks";

vi.mock("react", () => mockReact());

import { setInvoker } from "@/lib/api";
import type { Dashboard, StatsRange, StatsRefresh, StatsScope, StatsView } from "@/lib/stats-types";
import { Notice } from "@/components/page";
import { StatsBoard, StatsPage } from "@/pages/stats";

// ---- the IPC stand-in: every dashboard and refresh answer is held until the test releases it
type HeldView = { range: StatsRange; scope: StatsScope; resolve: (v: StatsView) => void; reject: (e: unknown) => void };
type HeldRefresh = { force: boolean; resolve: (r: StatsRefresh) => void };
let dashboards: HeldView[] = [];
let refreshes: HeldRefresh[] = [];

const dashboard = (range: StatsRange, scope: StatsScope, distinct: number): Dashboard => ({
  range,
  scope,
  since: null,
  until: null,
  previous_label: null,
  sync: { state: "ok", fetched_at: "2026-11-29T13:30:00Z", items: 1, skipped: 0 },
  episodes: { distinct, rewatches: 0, movies: 0, previous: null },
  watching: 0,
  want: 0,
  finished: 0,
  finished_previous: null,
  pending_sync: 0,
  unmapped: 0,
  resume: [],
  bars: [],
  days: [],
  progress: [],
  stalled: [],
  ratings: { counts: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], total: 0, enough: false },
});
const view = (range: StatsRange, scope: StatsScope, distinct: number): StatsView => ({ dashboard: dashboard(range, scope, distinct), member: false, moviehub_url: "" });

const { render, settle } = renderer(() => StatsPage());
/** The board shown (what the numbers below the toolbar are of), or none. */
const board = (tree: ReactElement) => [...elements(tree)].find((e) => e.type === StatsBoard)?.props as { view: StatsView } | undefined;
/** The range tab that is selected in the toolbar. */
const selectedTab = (tree: ReactElement) => [...elements(tree)].find((e) => (e.props as { role?: string; "aria-selected"?: boolean }).role === "tab" && (e.props as { "aria-selected"?: boolean })["aria-selected"])?.props as { children: string } | undefined;
const click = (tree: ReactElement, label: string) => {
  const el = [...elements(tree)].find((e) => (e.props as { role?: string }).role === "tab" && (e.props as { children?: unknown }).children === label);
  if (!el) throw new Error(`no tab ${label}`);
  (el.props as { onClick: () => void }).onClick();
};
const stale = (tree: ReactElement) => [...elements(tree)].find((e) => (e.props as { "data-slot"?: string })["data-slot"] === "stale");
/** The 再試一次 button, if the page offers one. */
const retry = (tree: ReactElement) => [...elements(tree)].find((e) => typeof (e.props as { onClick?: unknown }).onClick === "function" && textOf(e) === "再試一次")?.props as { onClick: () => void } | undefined;
/** The board's `aria-busy` wrapper is set. */
const busy = (tree: ReactElement) => [...elements(tree)].some((e) => (e.props as { "aria-busy"?: boolean })["aria-busy"] === true);

beforeEach(() => {
  dashboards = [];
  refreshes = [];
  setInvoker(<T,>(cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "stats_dashboard") {
      return new Promise<T>((resolve, reject) => dashboards.push({ range: args?.range as StatsRange, scope: args?.scope as StatsScope, resolve: resolve as HeldView["resolve"], reject }));
    }
    if (cmd === "stats_refresh") return new Promise<T>((resolve) => refreshes.push({ force: args?.force as boolean, resolve: resolve as HeldRefresh["resolve"] }));
    if (cmd === "member_statistics") return Promise.resolve(null as T); // not a member: the board alone
    return Promise.reject(new Error(`unexpected command ${cmd}`));
  });
});
afterEach(() => {
  unmount();
  setInvoker(async () => Promise.reject(new Error("no invoker")));
});

async function showSeason() {
  render();
  await settle();
  // the first visit: the dashboard of the default selection (本季) and the background refresh
  expect(dashboards.map((d) => d.range)).toEqual(["season"]);
  expect(refreshes).toHaveLength(1);
  dashboards[0].resolve(view("season", "shelf", 30));
  const tree = await settle();
  expect(board(tree)?.view.dashboard.range).toBe("season");
  return tree;
}

describe("StatsPage (phase 3b fix 1, review 1 H2: late and out-of-order answers never replace the selection shown)", () => {
  it("the review's order: 本週 is selected and shown, then the first background refresh finishes 'updated' — the page re-reads 本週, not the 本季 it started with", async () => {
    let tree = await showSeason();
    // the owner switches to 本週 and its numbers arrive
    click(tree, "本週");
    tree = render();
    expect(dashboards).toHaveLength(2);
    expect(dashboards[1].range).toBe("week");
    // while 本週 loads the board still shows 本季 and the page says so
    expect(board(tree)?.view.dashboard.range).toBe("season");
    expect.soft(stale(tree), "the page did not mark the old numbers as the old selection's").toBeDefined();
    dashboards[1].resolve(view("week", "shelf", 3));
    tree = await settle();
    expect(board(tree)?.view.dashboard.range).toBe("week");
    expect(stale(tree)).toBeUndefined();
    // now the first refresh (started under 本季) says the snapshot changed: the re-read must be of 本週
    refreshes[0].resolve({ outcome: "updated", history: 120, ratings: 4 });
    tree = await settle();
    const after = dashboards.slice(2).map((d) => d.range);
    expect(after.length, "the refresh did not re-read").toBeGreaterThan(0);
    expect(after, "the refresh re-read the selection it started with, not the one shown").toEqual(after.map(() => "week"));
    // every outstanding answer comes back; whatever it says, the board is 本週's
    for (const d of dashboards.slice(2)) d.resolve(view(d.range, d.scope, 4));
    tree = await settle();
    expect(selectedTab(tree)?.children).toBe("本週");
    expect(board(tree)?.view.dashboard.range).toBe("week");
    expect(board(tree)?.view.dashboard.episodes.distinct).toBe(4);
  });

  it("two switches whose answers come back in reverse order: the newer selection's answer wins, the older one is dropped", async () => {
    let tree = await showSeason();
    // 今年, then 本週, quickly
    click(tree, "今年");
    tree = render();
    click(tree, "本週");
    tree = render();
    expect(dashboards.slice(1).map((d) => d.range)).toEqual(["year", "week"]);
    // 本週's answer arrives first, then 今年's late one
    dashboards[2].resolve(view("week", "shelf", 3));
    tree = await settle();
    expect(board(tree)?.view.dashboard.range).toBe("week");
    dashboards[1].resolve(view("year", "shelf", 200));
    tree = await settle();
    expect(board(tree)?.view.dashboard.range, "the late 今年 answer replaced 本週").toBe("week");
    expect(board(tree)?.view.dashboard.episodes.distinct).toBe(3);
    expect(selectedTab(tree)?.children).toBe("本週");
    // an answer that does not echo the selection is dropped even when it is the newest request's
    click(tree, "全部");
    tree = render();
    dashboards[3].resolve(view("week", "shelf", 99));
    tree = await settle();
    expect(board(tree)?.view.dashboard.episodes.distinct).toBe(3);
    expect(stale(tree)).toBeDefined();
  });

  it("a refresh that says the login changed (H1) shows why and re-reads the selection shown", async () => {
    await showSeason();
    refreshes[0].resolve({ outcome: "session_changed" });
    const tree = await settle();
    expect(dashboards.slice(1).map((d) => d.range)).toEqual(["season"]);
    const status = [...elements(tree)].find((e) => e.type === Notice && String((e.props as { children?: unknown }).children).includes("登入換了"));
    expect(status).toBeDefined();
  });
});

describe("StatsPage (phase 3b fix 2, review 2 H2: numbers of another selection are named as such whatever happened to the request)", () => {
  it("the review's order: 本季 is shown, 本週 is selected and its read fails — the board kept is named 本季's, the failure names 本週, and 再試一次 asks for 本週 again", async () => {
    let tree = await showSeason();
    click(tree, "本週");
    tree = render();
    expect(dashboards[1].range).toBe("week");
    // 本週's read fails (a passing SQLite read error)
    dashboards[1].reject(new Error("database is locked"));
    tree = await settle();
    expect(selectedTab(tree)?.children).toBe("本週");
    expect(busy(tree), "nothing is loading any more").toBe(false);
    const kept = board(tree);
    const notice = stale(tree);
    expect(notice, "本季's numbers sit under the selected 本週 with nothing saying whose they are").toBeDefined();
    const text = textOf(notice);
    expect(text).toContain("本週");
    expect(text).toContain("database is locked");
    if (kept) {
      expect(kept.view.dashboard.range, "a board kept after the failure is the old one").toBe("season");
      expect(text, "the kept board is not named as 本季's").toContain("本季");
    }
    // 再試一次 reads the selection in the toolbar, and its answer clears the notice
    const again = retry(tree);
    expect(again, "no way to try 本週 again").toBeDefined();
    again!.onClick();
    tree = await settle();
    expect(dashboards.map((d) => d.range)).toEqual(["season", "week", "week"]);
    expect(stale(tree) && textOf(stale(tree))).toContain("正在讀取本週");
    dashboards[2].resolve(view("week", "shelf", 3));
    tree = await settle();
    expect(board(tree)?.view.dashboard.range).toBe("week");
    expect(board(tree)?.view.dashboard.episodes.distinct).toBe(3);
    expect(stale(tree)).toBeUndefined();
  });

  it("the very first read fails: the error is shown with 再試一次, not 讀取中…", async () => {
    render();
    await settle();
    dashboards[0].reject(new Error("no database"));
    let tree = await settle();
    expect(board(tree)).toBeUndefined();
    expect(textOf(stale(tree))).toContain("本季");
    expect(textOf(stale(tree))).toContain("no database");
    expect(textOf(tree)).not.toContain("讀取中…");
    retry(tree)!.onClick();
    tree = await settle();
    dashboards[1].resolve(view("season", "shelf", 30));
    tree = await settle();
    expect(board(tree)?.view.dashboard.range).toBe("season");
    expect(stale(tree)).toBeUndefined();
  });

  it("a re-read of the same selection (after a background refresh) that fails keeps the numbers and says they are the last ones read", async () => {
    let tree = await showSeason();
    refreshes[0].resolve({ outcome: "updated", history: 120, ratings: 4 });
    tree = await settle();
    expect(dashboards.map((d) => d.range)).toEqual(["season", "season"]);
    expect(busy(tree), "the re-read is on its way").toBe(true);
    expect(stale(tree), "the board is the selection's own: nothing to mark while it re-reads").toBeUndefined();
    dashboards[1].reject(new Error("database is locked"));
    tree = await settle();
    expect(board(tree)?.view.dashboard.episodes.distinct).toBe(30);
    expect(busy(tree)).toBe(false);
    const text = textOf(stale(tree));
    expect(text).toContain("本季");
    expect(text).toContain("上次讀到");
    expect(text).toContain("database is locked");
  });
});
