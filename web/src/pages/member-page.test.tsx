// 3c-M8 (phase 3c review 1; seen again in the 3b+3c acceptance run, 2026-12-12): the 會員 page's own
// request handling. On one screen, after a draw, the header said 5 left while the 額度 line and the
// card said 4; after 重新確認 and 換一張 the header said 4, the rest 3. Here: the three always say the
// same; logout or another identity drops the card, the lists, the quota and the calendar; answers
// that come back late never replace newer ones nor paint one identity's data on another.
// The stand-ins of stats-page.test.tsx: React replaced by one that runs the component as a function
// (hooks in order, effects after each render), the IPC by an invoker whose answers the test releases
// one by one. No DOM; the children are read from the element tree.
import type { ReactElement, ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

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
    useContext: (ctx: { _currentValue: unknown }) => ctx._currentValue,
    useSyncExternalStore: (_sub: unknown, get: () => unknown) => get(),
  };
});

import { MemberCalendarView } from "@/components/member-calendar";
import { MemberLoginCard } from "@/components/member-login-card";
import { MemberPicks } from "@/components/member-picks";
import { setInvoker } from "@/lib/api";
import type { MemberCalendar, MemberQueue, MemberStatus, PickCard, PicksView } from "@/lib/member-types";
import { MemberPage } from "@/pages/member";

// ---- the IPC stand-in: every answer is held until the test releases it
type Held = { cmd: string; args?: Record<string, unknown>; resolve: (v: unknown) => void; reject: (e: unknown) => void };
let held: Held[] = [];
/** The oldest request of this command still waiting (taken off the list). */
function take(cmd: string): Held {
  const i = held.findIndex((h) => h.cmd === cmd);
  if (i < 0) throw new Error(`no ${cmd} waiting; waiting: ${held.map((h) => h.cmd).join(", ") || "nothing"}`);
  return held.splice(i, 1)[0];
}
const waiting = (cmd: string) => held.filter((h) => h.cmd === cmd).length;

const queue = (): MemberQueue => ({ pending: 0, held: 0, last_sent_at: null, last_error: null, last_error_at: null, items: [] });
const picks = (remaining: number, over: Partial<PicksView> = {}): PicksView => ({ today: "2026-12-12", quota: 5, remaining_today: remaining, bonus: 13, discord_linked: true, today_picks: [], recent: [], ...over });
const signedIn = (set: string, remaining: number | null, over: Partial<MemberStatus> = {}): MemberStatus => ({
  site_base: "https://dev.example.test",
  admin_base: "https://admin-dev.example.test",
  admin_base_saved: false,
  admin_fixed: true,
  admin_rebind: false,
  login_pending: false,
  logged_in: true,
  token_hint: "ydt_0123",
  token_set: set,
  label: null,
  local_test: false,
  display_name: set === "set-a" ? "A" : "B",
  member_trakt: null,
  local_trakt: null,
  notify: "ready",
  notify_note: null,
  account: remaining === null ? null : picks(remaining),
  error: null,
  error_code: null,
  queue: queue(),
  ...over,
});
const signedOut = (): MemberStatus => ({ ...signedIn("x", null), logged_in: false, token_hint: null, token_set: null, display_name: null, notify: null });
const card = (id: string, remaining: number, title = `作品 ${id}`): PickCard => ({
  pick_id: id,
  anilist_id: null,
  title,
  title_native: null,
  title_english: null,
  cover: null,
  year: 2025,
  format: "TV",
  episodes: 12,
  season: null,
  score: null,
  genres: [],
  studios: [],
  description: null,
  links: [],
  mode: null,
  mode_label: null,
  reason: null,
  ai: false,
  used_bonus: false,
  remaining_today: remaining,
  bonus_left: 13,
  owo_reward: 0,
});
const calendar = (start: string, title: string): MemberCalendar => ({
  start,
  days: 7,
  window: { items: [{ airs_at: `${start}T14:30:00Z`, is_anime: true, source: "anilist", show_title: title, show_original_title: null, season: 1, episode: 1, episode_title: null, tmdb_id: null, anilist_id: null, poster: null, url: null }], updated_at: null },
  fetched_at: `${start}T10:00:00Z`,
  stale: false,
  error: null,
});

function render(): ReactElement {
  let tree!: ReactElement;
  let rounds = 0;
  do {
    if (++rounds > 50) throw new Error("the page never settles");
    dirty = false;
    cursor = 0;
    tree = MemberPage();
    const run = effects;
    effects = [];
    for (const e of run) e();
  } while (dirty);
  return tree;
}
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
/** Every string in an element's subtree, joined. */
function textOf(node: ReactNode): string {
  if (node === null || node === undefined || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  const el = node as ReactElement<{ children?: ReactNode }>;
  return "props" in el ? textOf(el.props.children) : "";
}
/** The button (a page button, a tab) with this text; its onClick. */
function click(tree: ReactElement, label: string) {
  const el = [...elements(tree)].find((e) => typeof (e.props as { onClick?: unknown }).onClick === "function" && textOf(e).trim() === label);
  if (!el) throw new Error(`no button ${label}`);
  (el.props as { onClick: () => void }).onClick();
}
type PicksProps = Parameters<typeof MemberPicks>[0];
const picksProps = (tree: ReactElement) => [...elements(tree)].find((e) => e.type === MemberPicks)?.props as PicksProps | undefined;
const calendarProps = (tree: ReactElement) => [...elements(tree)].find((e) => e.type === MemberCalendarView)?.props as Parameters<typeof MemberCalendarView>[0] | undefined;
const loginProps = (tree: ReactElement) => [...elements(tree)].find((e) => e.type === MemberLoginCard)?.props as Parameters<typeof MemberLoginCard>[0] | undefined;
/** The picks tab as drawn (its own hooks get slots of their own, after the page's). */
function picksText(tree: ReactElement): string {
  const p = picksProps(tree);
  if (!p) throw new Error("the picks tab is not shown");
  cursor = slots.length;
  return textOf(MemberPicks(p));
}
const num = (text: string, re: RegExp) => {
  const m = text.match(re);
  return m ? Number(m[1]) : null;
};
/** What the screen says is left today, at each of the three places: the header, the 額度 line, the card. */
function shown(tree: ReactElement) {
  const header = num(textOf(tree), /推薦今天還剩 (\d+) 次/);
  const text = picksText(tree);
  return { header, line: num(text, /額度：今天 \d+ 次，還剩 (\d+) 次/), card: num(text, /· 今天還剩 (\d+) 次，加送/) };
}

beforeEach(() => {
  slots.length = 0;
  effects = [];
  held = [];
  setInvoker(<T,>(cmd: string, args?: Record<string, unknown>) => new Promise<T>((resolve, reject) => held.push({ cmd, args, resolve: resolve as (v: unknown) => void, reject })));
});
afterEach(() => {
  for (const s of slots) s.cleanup?.();
  setInvoker(async () => Promise.reject(new Error("no invoker")));
});

/** The page opened as A (the status check says 5 left), the calendar answered, the picks tab open with its view. */
async function openAsA(remaining = 5): Promise<ReactElement> {
  render();
  await settle();
  take("member_status").resolve(signedIn("set-a", remaining));
  let tree = await settle();
  take("member_calendar").resolve(calendar("2026-12-12", "A 的番"));
  tree = await settle();
  click(tree, "推薦");
  tree = await settle();
  // the status brought the view: no second read
  expect(waiting("member_picks")).toBe(0);
  return tree;
}

describe("MemberPage (3c-M8): one quota on one screen", () => {
  it("finishing a calendar request cannot unlock a draw still in flight", async () => {
    let tree = await openAsA();
    picksProps(tree)!.onDraw({});
    const draw = take("member_draw");
    click(tree, "追番日曆");
    tree = await settle();
    take("member_calendar").resolve(calendar("2026-12-12", "A 的番"));
    tree = await settle();
    click(tree, "推薦");
    tree = await settle();
    expect(picksProps(tree)!.busy).toBe(true);
    draw.resolve(card("first", 4));
    await settle();
    take("member_picks").resolve(picks(4));
    expect(picksProps(await settle())!.busy).toBe(false);
  });

  it("a failed week change leaves the next button anchored to the visible week", async () => {
    let tree = await openAsA();
    click(tree, "追番日曆");
    await settle();
    take("member_calendar").resolve(calendar("2026-12-12", "A 的番"));
    tree = await settle();
    calendarProps(tree)!.onShift(7);
    await settle();
    const next = take("member_calendar");
    expect(next.args?.start).toBe("2026-12-19");
    next.reject(new Error("offline"));
    tree = await settle();
    expect(calendarProps(tree)!.error).toBe("offline");
    expect(calendarProps(tree)!.cal?.start).toBe("2026-12-12");
    calendarProps(tree)!.onShift(7);
    await settle();
    expect(take("member_calendar").args?.start).toBe("2026-12-19");
  });

  it("the acceptance run's order: draw, 重新確認, 換一張 — header, 額度 line and card say the same after every step", async () => {
    let tree = await openAsA(5);
    expect(shown(tree)).toEqual({ header: 5, line: 5, card: null });
    // 抽一張: the card says 4 left; the header and the 額度 line say 4 at once, before the lists come back
    picksProps(tree)!.onDraw({});
    tree = await settle();
    take("member_draw").resolve(card("p-1", 4));
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 4, line: 4, card: 4 });
    take("member_picks").resolve(picks(4));
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 4, line: 4, card: 4 });
    // 重新確認
    click(tree, "重新確認");
    tree = await settle();
    take("member_status").resolve(signedIn("set-a", 4));
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 4, line: 4, card: 4 });
    // 換一張: 3 everywhere as soon as the card comes, and still after the lists
    picksProps(tree)!.onDraw({ skip: picksProps(tree)!.card!.pick_id }); // 換一張（跳過這張）
    tree = await settle();
    const swap = take("member_draw");
    expect(swap.args?.filters).toMatchObject({ skip: "p-1" });
    swap.resolve(card("p-2", 3));
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 3, line: 3, card: 3 });
    take("member_picks").resolve(picks(3));
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 3, line: 3, card: 3 });
  });

  it("the lists' read after a draw fails: the card's numbers are still the quota everywhere", async () => {
    let tree = await openAsA(5);
    picksProps(tree)!.onDraw({});
    tree = await settle();
    take("member_draw").resolve(card("p-1", 4));
    tree = await settle();
    take("member_picks").reject(new Error("member-network"));
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 4, line: 4, card: 4 });
    expect(picksProps(tree)!.error).toContain("member-network");
  });
});

describe("MemberPage (3c-M8): logout and another identity drop what the one before left", () => {
  it("logout clears the card, the lists, the quota and the calendar; B logging in sees none of A's", async () => {
    let tree = await openAsA(5);
    picksProps(tree)!.onDraw({});
    tree = await settle();
    take("member_draw").resolve(card("p-1", 4, "A 抽到的"));
    tree = await settle();
    take("member_picks").resolve(picks(4, { today_picks: [{ pick_id: "p-1", day: "2026-12-12", shown_at: null, mode: null, reason: null, action: null, rating: null, uses_bonus: false, title: "A 抽到的", original_title: null, year: null, poster: null, people: [], genres: [], url: null }] }));
    tree = await settle();
    expect(picksText(tree)).toContain("A 抽到的");
    // 登出
    click(tree, "登出");
    tree = await settle();
    take("member_logout").resolve(signedOut());
    tree = await settle();
    expect(picksProps(tree)).toBeUndefined();
    expect(textOf(tree)).not.toContain("推薦今天還剩");
    expect(loginProps(tree)).toBeDefined();
    // B logs in (the tab is still 推薦): B's quota, no card, no lists of A's
    loginProps(tree)!.onLogin("", "x");
    tree = await settle();
    expect(loginProps(tree)!.loggingIn, "cancel and reopen are offered while the browser is open").toBe(true);
    take("member_login_browser").resolve(signedIn("set-b", 2));
    tree = await settle();
    const p = picksProps(tree)!;
    expect(p.card, "A's card after B logged in").toBeNull();
    expect(p.view?.today_picks ?? []).toEqual([]);
    expect(shown(tree)).toEqual({ header: 2, line: 2, card: null });
    expect(picksText(tree)).not.toContain("A 抽到的");
    // the calendar tab: nothing of A's while B's window loads
    click(tree, "追番日曆");
    tree = await settle();
    expect(calendarProps(tree)!.cal, "A's calendar after B logged in").toBeNull();
    take("member_calendar").resolve(calendar("2026-12-12", "B 的番"));
    tree = await settle();
    expect(calendarProps(tree)!.cal?.window.items[0].show_title).toBe("B 的番");
  });

  it("a login begun before the page was opened again is followed to its end", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      render();
      await settle();
      take("member_status").resolve({ ...signedOut(), login_pending: true });
      let tree = await settle();
      expect(loginProps(tree)!.loggingIn).toBe(false);
      vi.advanceTimersByTime(2000);
      take("member_status").resolve({ ...signedOut(), login_pending: true });
      tree = await settle();
      expect(waiting("member_status"), "still waiting: nothing else is asked").toBe(0);
      vi.advanceTimersByTime(2000);
      take("member_status").resolve(signedIn("set-b", null));
      tree = await settle();
      expect(loginProps(tree), "shown before the full check answers").toBeUndefined();
      // a slow full check is asked once
      vi.advanceTimersByTime(10000);
      expect(waiting("member_status")).toBe(1);
      const check = take("member_status");
      expect(check.args).toEqual({ check: true });
      check.resolve(signedIn("set-b", 2));
      tree = await settle();
      expect(loginProps(tree)).toBeUndefined();
      expect(textOf(tree)).toContain("推薦今天還剩 2 次");
      vi.advanceTimersByTime(10000);
      expect(waiting("member_status"), "over: no longer followed").toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("取消登入 too late (the login is being kept): its own answer is still the one shown", async () => {
    render();
    await settle();
    take("member_status").resolve(signedOut());
    let tree = await settle();
    loginProps(tree)!.onLogin("", "x");
    tree = await settle();
    loginProps(tree)!.onCancelLogin();
    take("member_login_cancel").resolve(false);
    tree = await settle();
    expect(waiting("member_status")).toBe(0);
    take("member_login_browser").reject(new Error("這把 token 沒有保存"));
    tree = await settle();
    take("member_status").resolve(signedOut());
    tree = await settle();
    expect(loginProps(tree)!.loggingIn).toBe(false);
    expect(textOf(tree)).toContain("沒有保存");
  });

  it("another token found by 重新確認 (saved in 設定 → 彈幕 meanwhile) is another identity: the same drop", async () => {
    let tree = await openAsA(5);
    picksProps(tree)!.onDraw({});
    tree = await settle();
    take("member_draw").resolve(card("p-1", 4));
    tree = await settle();
    take("member_picks").resolve(picks(4));
    tree = await settle();
    click(tree, "重新確認");
    tree = await settle();
    take("member_status").resolve(signedIn("set-b", 1));
    tree = await settle();
    expect(picksProps(tree)!.card).toBeNull();
    expect(shown(tree)).toEqual({ header: 1, line: 1, card: null });
  });
});

describe("MemberPage (3c-M8): answers that come back late are dropped", () => {
  it("A's draw answered after the status says B: neither the card nor its quota is shown for B", async () => {
    let tree = await openAsA(5);
    // 重新確認 is on its way (it does not lock the page) when the owner presses 抽一張
    click(tree, "重新確認");
    tree = await settle();
    picksProps(tree)!.onDraw({});
    tree = await settle();
    const draw = take("member_draw");
    take("member_status").resolve(signedIn("set-b", 2));
    tree = await settle();
    draw.resolve(card("p-a", 4, "A 抽到的"));
    tree = await settle();
    expect(waiting("member_picks"), "nothing asked for A's lists").toBe(0);
    expect(picksProps(tree)!.card).toBeNull();
    expect(shown(tree)).toEqual({ header: 2, line: 2, card: null });
  });

  it("a 重新確認 answered after the logout does not log A back in on the screen", async () => {
    let tree = await openAsA(5);
    click(tree, "重新確認");
    tree = await settle();
    click(tree, "登出");
    tree = await settle();
    take("member_logout").resolve(signedOut());
    tree = await settle();
    take("member_status").resolve(signedIn("set-a", 5));
    tree = await settle();
    expect(loginProps(tree), "the late status of A replaced the logout").toBeDefined();
    expect(textOf(tree)).not.toContain("推薦今天還剩");
  });

  it("the calendar: an older window answered last is dropped; A's window answered after B logged in is dropped", async () => {
    render();
    await settle();
    take("member_status").resolve(signedIn("set-a", 5));
    let tree = await settle();
    const first = take("member_calendar");
    // next week, before this week's answer
    calendarProps(tree)!.onShift(7);
    tree = await settle();
    const second = take("member_calendar");
    expect(second.args?.start).not.toBe(first.args?.start);
    second.resolve(calendar(String(second.args?.start), "下週"));
    tree = await settle();
    first.resolve(calendar(String(first.args?.start), "這週"));
    tree = await settle();
    expect(calendarProps(tree)!.cal?.window.items[0].show_title, "the older window replaced the newer").toBe("下週");
    // a refresh of A's window is on its way when the status says B (pressed here although the refresh greys the button: the order is what matters)
    calendarProps(tree)!.onLoad(String(second.args?.start), true);
    tree = await settle();
    const late = take("member_calendar");
    click(tree, "重新確認");
    tree = await settle();
    take("member_status").resolve(signedIn("set-b", 2));
    tree = await settle();
    late.resolve(calendar(String(second.args?.start), "A 的番"));
    tree = await settle();
    const cal = calendarProps(tree)!.cal;
    expect(cal?.window.items[0].show_title ?? null, "A's window on B's screen").not.toBe("A 的番");
  });

  it("A's 觀看通知 queue answered after B is shown is dropped", async () => {
    render();
    await settle();
    take("member_status").resolve(signedIn("set-a", 5));
    let tree = await settle();
    take("member_calendar").resolve(calendar("2026-12-12", "A 的番"));
    tree = await settle();
    click(tree, "觀看通知");
    tree = await settle();
    const late = take("member_watch_queue");
    click(tree, "重新確認");
    tree = await settle();
    take("member_status").resolve(signedIn("set-b", 2));
    tree = await settle();
    late.resolve({ ...queue(), pending: 7 });
    tree = await settle();
    expect(textOf(tree)).not.toContain("觀看通知（7）");
  });
});

describe("MemberPage (3c-M9, phase 3d D7): a new identity's first quota is not judged by the one before's tickets", () => {
  // The acceptance run's stand-in case (_accept-3bc/log2/round2.test.tsx, "round2:"): 重新確認 is asked
  // (ticket 1), then A's lists are read again (ticket 2) and answer; the status answers last with
  // another token set and its quota. Before the fix its ticket (1) was below the lists' (2) and the
  // quota was dropped: the header showed no 推薦今天還剩.
  it("round2: refreshed membership keeps its quota after the prior picks view answered", async () => {
    let tree = await openAsA(3);
    click(tree, "重新確認");
    tree = await settle();
    const status = take("member_status");
    picksProps(tree)!.onRefresh();
    tree = await settle();
    const picksRead = take("member_picks");
    click(tree, "觀看通知");
    tree = await settle();
    picksRead.resolve(picks(3));
    tree = await settle();
    status.resolve(signedIn("replacement-set", 2));
    tree = await settle();
    expect(textOf(tree)).toContain("登出");
    expect(textOf(tree)).toContain("推薦今天還剩 2 次");
    expect(waiting("member_picks")).toBe(0);
    click(tree, "推薦");
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 2, line: 2, card: null });
  });

  it("within one identity a later answer still wins, and an answer of the identity before stays dropped", async () => {
    let tree = await openAsA(5);
    // two reads of A's lists; the later one answers first
    picksProps(tree)!.onRefresh();
    tree = await settle();
    const first = take("member_picks");
    picksProps(tree)!.onRefresh();
    tree = await settle();
    const second = take("member_picks");
    second.resolve(picks(3));
    tree = await settle();
    first.resolve(picks(4));
    tree = await settle();
    expect(shown(tree).header).toBe(3);
    // A's read asked before B shows up answers after: dropped
    picksProps(tree)!.onRefresh();
    tree = await settle();
    const late = take("member_picks");
    click(tree, "重新確認");
    tree = await settle();
    take("member_status").resolve(signedIn("set-b", 1));
    tree = await settle();
    late.resolve(picks(4));
    tree = await settle();
    expect(shown(tree)).toEqual({ header: 1, line: 1, card: null });
  });
});
