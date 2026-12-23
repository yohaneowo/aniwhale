// @vitest-environment jsdom
// Review H4: the work page's 放映廳 block in a real DOM (jsdom), as the work page mounts it — the
// generation from the backend, followed on every identity change; every command carries it and
// an answer is used only while that generation is shown.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { TheaterBlock } from "@/components/theater-block";
import { setInvoker } from "@/lib/api";
import { identityChanged, playStartedIsCurrent, refreshTheaterIdentity, resetTheaterIdentity, useTheaterGen } from "@/lib/theater-identity";
import { playStartedMessage } from "@/lib/media";
import type { PlayStarted } from "@/lib/media-types";
import { series } from "@/lib/theater-fixtures";
import type { PlayArgs, SearchHit, TheaterItem, TheaterMapping } from "@/lib/theater-types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const MAPPED: TheaterMapping = { itemId: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", how: "manual", episodes: [] };
const UNMAPPED: TheaterMapping = { itemId: null, how: null, episodes: [] };

/**
 * The backend as the page sees it: the generation now, whose data it is, and what each command was
 * sent with. `episode`: changes the episode the block shows (S1E3) as the next reads give it.
 */
type Server = { gen: number; member: boolean; refund: number; mapping: TheaterMapping; episode?: (i: TheaterItem) => void; itemFails?: boolean };
let server: Server;
let calls: { cmd: string; gen: unknown }[];
let searches: { gen: unknown; resolve: (hits: SearchHit[]) => void }[];
let plays: { gen: unknown; args: PlayArgs; resolve: (r: unknown) => void; reject: (e: unknown) => void }[];
/** the app's reads of the episode, numbered as the backend numbers them (review of 9ef1222d, level 1) */
let readIds: number;

function backend() {
  setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
    const gen = (args?.args as { gen?: number } | undefined)?.gen ?? args?.gen;
    calls.push({ cmd, gen });
    switch (cmd) {
      case "theater_identity":
        return { gen: server.gen, member: server.member } as T;
      case "theater_status":
        return { memberId: `m${server.gen}`, gate: "ready", jellyfin: "ok" } as T;
      case "theater_mapping":
        return server.mapping as T;
      case "theater_item": {
        if (server.itemFails) throw "連不上網站（網路或網站沒有回應）（theater-network）";
        const d = series();
        readIds += 1;
        for (const s of d.shape === "series" ? d.seasons : []) for (const e of s.episodes) e.readId = readIds;
        if (d.shape === "series") {
          d.seasons[0].episodes[2].lock.refund = server.refund;
          server.episode?.(d.seasons[0].episodes[2]);
        }
        return d as T;
      }
      case "theater_search":
        return new Promise<T>((resolve) => searches.push({ gen, resolve: (h) => resolve(h as T) }));
      case "theater_play":
        return new Promise<T>((resolve, reject) => plays.push({ gen, args: args?.args as PlayArgs, resolve: (r) => resolve(r as T), reject }));
      default:
        throw new Error(`unexpected ${cmd}`);
    }
  });
}

/** The work page's way of showing the block: only for a confirmed member's generation. */
function Page({ onStarted = () => undefined, episode = 3 }: { onStarted?: (r: PlayStarted) => void; episode?: number }) {
  const gen = useTheaterGen();
  return gen === null ? null : <TheaterBlock gen={gen} workId={1} episode={episode} title="某劇 第 3 集" rule={{ season: 1, episodeStart: 1 }} locked={false} onStarted={onStarted} />;
}

let root: Root;
let box: HTMLDivElement;
const flush = () => act(async () => new Promise((r) => setTimeout(r, 0)));
const text = () => box.textContent ?? "";
const button = (label: string) => [...box.querySelectorAll("button")].find((b) => b.textContent?.includes(label))!;

beforeEach(async () => {
  resetTheaterIdentity();
  server = { gen: 1, member: true, refund: 12, mapping: MAPPED };
  calls = [];
  searches = [];
  plays = [];
  readIds = 0;
  backend();
  box = document.createElement("div");
  document.body.appendChild(box);
  root = createRoot(box);
  await act(async () => root.render(<Page />));
  await flush();
  await flush();
});

afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  setInvoker(async () => Promise.reject(new Error("no invoker")));
});

describe("the 放映廳 block follows the backend's generation (review H4)", () => {
  it("同 token、不同會員: A's holding, refund and reminder go at once; B's are read with B's generation", async () => {
    expect(text()).toContain("現在棄坑可拿回 12 owo");
    // A opens the reminder of a purchase
    await act(async () => button("線上看").click());
    expect(document.querySelector('[role="alertdialog"]')).not.toBeNull();
    // /me confirms B for the same token: the backend moves the generation on and publishes it
    server = { ...server, gen: 2, refund: 30 };
    const mark = calls.length;
    await act(async () => identityChanged(2));
    expect(text()).not.toContain("12 owo");
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    await flush();
    await flush();
    expect(text()).toContain("現在棄坑可拿回 30 owo");
    expect(text()).not.toContain("12 owo");
    // every command after the change was sent with B's generation
    const after = calls.slice(mark).filter((c) => c.cmd !== "theater_identity");
    for (const c of after) expect(c.gen).toBe(2);
    expect(after.map((c) => c.cmd)).toEqual(expect.arrayContaining(["theater_status", "theater_mapping", "theater_item"]));
  });

  it("未完成的搜尋: A's hits that come back after the change are never shown", async () => {
    server = { ...server, gen: 2, mapping: UNMAPPED };
    await act(async () => identityChanged(2));
    await flush();
    await flush();
    expect(text()).toContain("還沒對照到放映廳");
    const input = box.querySelector("input")!;
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    await act(async () => {
      set.call(input, "某劇");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => button("搜尋").click());
    expect(searches.length).toBe(1);
    expect(searches[0].gen).toBe(2);
    // another member now (generation 3), read while the block stays on the page (no event came:
    // the block itself must drop the late answer), then the search of generation 2 is answered
    server.gen = 3;
    await act(async () => refreshTheaterIdentity());
    await flush();
    expect(box.querySelector("input")).not.toBeNull();
    await act(async () => searches[0].resolve([{ id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", type: "Series", name: "上一位會員的結果", year: 2026, tmdbId: null }]));
    await flush();
    expect(text()).not.toContain("上一位會員的結果");
    expect([...box.querySelectorAll("button")].some((b) => b.textContent?.trim() === "選這部")).toBe(false);
    expect(text()).toContain("還沒對照到放映廳");
  });

  it("an answer theater-identity-changed shows no error and reads the identity again", async () => {
    const before = calls.filter((c) => c.cmd === "theater_identity").length;
    server.gen = 2;
    setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
      calls.push({ cmd, gen: args?.gen });
      if (cmd === "theater_identity") return { gen: server.gen, member: true } as T;
      if (cmd === "theater_search") throw "會員身分換了，放映廳的內容要重新讀取（theater-identity-changed）";
      if (cmd === "theater_status") return { memberId: "m2", gate: "ready", jellyfin: "ok" } as T;
      if (cmd === "theater_mapping") return UNMAPPED as T;
      throw new Error(cmd);
    });
    await act(async () => button("更改對照").click());
    const input = box.querySelector("input")!;
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    await act(async () => {
      set.call(input, "x");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => button("搜尋").click());
    await flush();
    await flush();
    expect(text()).not.toContain("theater-identity-changed");
    expect(calls.filter((c) => c.cmd === "theater_identity").length).toBeGreaterThan(before);
    // generation 2 is shown now: its own mapping (not A's)
    expect(text()).toContain("還沒對照到放映廳");
    expect(text()).not.toContain("12 owo");
  });

  it("not a confirmed member: nothing of the block, nothing asked but the identity", async () => {
    await act(async () => root.unmount());
    resetTheaterIdentity();
    calls = [];
    server.member = false;
    root = createRoot(box);
    await act(async () => root.render(<Page />));
    await flush();
    expect(box.innerHTML).toBe("");
    expect(calls.map((c) => c.cmd)).toEqual(["theater_identity"]);
  });

  it("卸載後才 resolve 的播放成功: the page is not called back — no navigation, no toast, no resume time of A's", async () => {
    // the page as App.tsx makes it: the toast and 正在播放 only for a play of the identity now
    const called: PlayStarted[] = [];
    const toasts: string[] = [];
    const navigated: string[] = [];
    const app = (r: PlayStarted) => {
      called.push(r);
      if (!playStartedIsCurrent(r)) return;
      toasts.push(playStartedMessage(r));
      navigated.push("playing");
    };
    await act(async () => root.render(<Page onStarted={app} />));
    await flush();
    // A confirms the reminder: the play is on its way
    await act(async () => button("線上看").click());
    await act(async () => button("播放並記帳").click());
    expect(plays.length).toBe(1);
    expect(plays[0].gen).toBe(1);
    // the identity changes: the page takes the block away at once
    server = { ...server, gen: 2, member: true };
    await act(async () => identityChanged(2));
    // A's play is answered now, with A's resume point
    await act(async () => plays[0].resolve({ playId: 9, resumeFrom: 600, charged: true, already: false, raised: false }));
    await flush();
    await flush();
    expect(called).toEqual([]);
    expect(toasts).toEqual([]);
    expect(navigated).toEqual([]);
    expect(document.body.textContent).not.toContain("10:00");
    // and App's own check: a 放映廳 play of generation 1 is nothing of the identity now (2)
    expect(playStartedIsCurrent({ source: "theater", theater_gen: 1 })).toBe(false);
    expect(playStartedIsCurrent({ source: "theater", theater_gen: 2 })).toBe(true);
    expect(playStartedIsCurrent({ source: "file" })).toBe(true);
  });

  it("issue #52: a blocked episode is shown with its error; 線上看 sends nothing and opens no reminder", async () => {
    server.episode = (i) => {
      i.blocked = true;
      i.confirm = null;
      i.lock.purchaseNo = null;
    };
    await act(async () => root.render(<Page key="blocked" />));
    await flush();
    await flush();
    expect(box.querySelector("[data-theater-blocked]")).not.toBeNull();
    expect(text()).toContain("購買資料不完整");
    expect(text()).not.toContain("現在棄坑可拿回");
    await act(async () => button("線上看").click());
    await flush();
    expect(plays.length).toBe(0);
    expect(calls.some((c) => c.cmd === "theater_play")).toBe(false);
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(box.querySelector(".text-destructive")?.textContent).toContain("購買資料不完整");
  });

  it("issue #52 (design v3 2.6): confirmRequired reads the episode anew and asks again; the 409's purchase is never sent by itself", async () => {
    await act(async () => button("線上看").click());
    await act(async () => button("播放並記帳").click());
    expect(plays.length).toBe(1);
    expect(plays[0].args.ack).toEqual({ holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 1 });
    // bought again in the same second: the next read names purchase 2
    server.episode = (i) => {
      i.lock.purchaseNo = 2;
      i.confirm = { holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 2, class: "charge" };
    };
    const reads = calls.filter((c) => c.cmd === "theater_item").length;
    await act(async () => plays[0].reject("這一集的持有狀態變了，請再確認一次（theater-confirm-required）"));
    await flush();
    await flush();
    expect(calls.filter((c) => c.cmd === "theater_item").length).toBeGreaterThan(reads);
    // the reminder again, and nothing sent until the owner presses 播放並記帳
    expect(document.querySelector('[role="alertdialog"]')).not.toBeNull();
    expect(plays.length).toBe(1);
    await act(async () => button("播放並記帳").click());
    expect(plays.length).toBe(2);
    expect(plays[1].args.ack).toEqual({ holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 2 });
    expect(plays[1].args.holding).toEqual({ holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 2 });
  });

  it("issue #52: confirmRequired, then the episode read anew is blocked: its error, no reminder, nothing sent", async () => {
    await act(async () => button("線上看").click());
    await act(async () => button("播放並記帳").click());
    server.episode = (i) => {
      i.blocked = true;
      i.confirm = null;
    };
    await act(async () => plays[0].reject("這一集的持有狀態變了，請再確認一次（theater-confirm-required）"));
    await flush();
    await flush();
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(text()).toContain("購買資料不完整");
    await act(async () => button("線上看").click());
    expect(plays.length).toBe(1);
  });

  // review of 941c87ef, level 2 #2: planChanged to the plan reads the episode anew; nothing is sent by itself
  const PLAN_CHANGED_ANSWER = "這部片的持有狀態變了，請重新按播放（theater-plan-changed）";
  const H1 = { holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z" };
  const confirmPurchase1 = async () => {
    await act(async () => button("線上看").click());
    await act(async () => button("播放並記帳").click());
    expect(plays.length).toBe(1);
    expect(plays[0].args.ack).toEqual({ ...H1, purchaseNo: 1 });
  };
  const answerPlanChanged = async () => {
    const reads = calls.filter((c) => c.cmd === "theater_item").length;
    await act(async () => plays[0].reject(PLAN_CHANGED_ANSWER));
    await flush();
    await flush();
    return calls.filter((c) => c.cmd === "theater_item").length - reads;
  };

  it("review of 941c87ef: planChanged reads anew; the owner presses again and the new purchase goes, with no ack", async () => {
    await confirmPurchase1();
    // the same row and second, purchase 2 now, already registered (no reminder)
    server.episode = (i) => {
      i.lock.purchaseNo = 2;
      i.confirm = null;
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(plays.length).toBe(1);
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(text()).toContain("請再按一次播放");
    await act(async () => button("線上看").click());
    expect(plays.length).toBe(2);
    expect(plays[1].args.holding).toEqual({ ...H1, purchaseNo: 2 });
    expect(plays[1].args.ack).toBeNull();
  });

  it("review of 941c87ef: planChanged, read anew settled with the same number: pressed again, no ack", async () => {
    await confirmPurchase1();
    server.episode = (i) => {
      i.lock.class = "settled";
      i.lock.refund = null;
      i.confirm = null;
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(plays.length).toBe(1);
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    await act(async () => button("線上看").click());
    expect(plays.length).toBe(2);
    expect(plays[1].args.holding).toEqual({ ...H1, purchaseNo: 1 });
    expect(plays[1].args.ack).toBeNull();
  });

  it("review of 941c87ef: planChanged, read anew still to confirm: the reminder again, sent only when the owner confirms", async () => {
    await confirmPurchase1();
    server.episode = (i) => {
      i.lock.purchaseNo = 2;
      i.confirm = { ...H1, purchaseNo: 2, class: "charge" };
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(document.querySelector('[role="alertdialog"]')).not.toBeNull();
    expect(plays.length).toBe(1);
    await act(async () => button("播放並記帳").click());
    expect(plays.length).toBe(2);
    expect(plays[1].args.ack).toEqual({ ...H1, purchaseNo: 2 });
    expect(plays[1].args.holding).toEqual({ ...H1, purchaseNo: 2 });
  });

  it("review of 941c87ef: planChanged, the read anew fails: nothing of the old episode or its reminder can be pressed", async () => {
    await confirmPurchase1();
    server.itemFails = true;
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(button("線上看")).toBeUndefined();
    expect(button("播放並記帳")).toBeUndefined();
    expect(text()).toContain("theater-network");
    expect(plays.length).toBe(1);
  });

  // review of 9ef1222d, level 2 #2: after a reread the source is one of the new read's
  const SRC = (id: string) => ({ id: id.repeat(32), container: "mkv", label: `版本 ${id}`, size: 1000 });
  const pickVersion = async (id: string) => {
    const sel = box.querySelector("select")!;
    await act(async () => {
      sel.value = id.repeat(32);
      sel.dispatchEvent(new Event("change", { bubbles: true }));
    });
  };
  const withSources = async (ids: string[]) => {
    server.episode = (i) => {
      i.sources = ids.map(SRC);
    };
    await act(async () => root.render(<Page key={ids.join("")} />));
    await flush();
    await flush();
  };

  it("review of 9ef1222d, level 1: every press carries the read it was shown from — after a reread, the new one", async () => {
    await confirmPurchase1();
    expect(plays[0].args.readId).toBe(readIds);
    const first = plays[0].args.readId;
    server.episode = (i) => {
      i.lock.purchaseNo = 2;
      i.confirm = null;
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    await act(async () => button("線上看").click());
    expect(plays.length).toBe(2);
    expect(plays[1].args.readId).toBe(readIds);
    expect(plays[1].args.readId).toBeGreaterThan(first);
  });

  it("review of 9ef1222d, level 2 #2: the version picked is gone after the reread: no reminder; the owner sees the list, and only a version of it goes", async () => {
    await withSources(["a", "b"]);
    await pickVersion("b");
    await confirmPurchase1();
    expect(plays[0].args.mediaSourceId).toBe("b".repeat(32));
    server.episode = (i) => {
      i.sources = ["a", "c"].map(SRC);
      i.lock.purchaseNo = 2;
      i.confirm = { ...H1, purchaseNo: 2, class: "charge" };
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(text()).toContain("你選的版本已不在清單裡");
    expect(text()).not.toContain("請再按一次播放：");
    expect(box.querySelector("select")!.value).toBe("a".repeat(32));
    expect(plays.length).toBe(1);
    // pressed again: the reminder of the version shown, and only that one goes
    await act(async () => button("線上看").click());
    expect(plays.length).toBe(1);
    await act(async () => button("播放並記帳").click());
    expect(plays.length).toBe(2);
    expect(plays[1].args.mediaSourceId).toBe("a".repeat(32));
    expect(plays[1].args.ack).toEqual({ ...H1, purchaseNo: 2 });
  });

  it("review of 9ef1222d, level 2 #2: the version picked is still there, listed in another order: the reminder names it", async () => {
    await withSources(["a", "b"]);
    await pickVersion("b");
    await confirmPurchase1();
    server.episode = (i) => {
      i.sources = ["b", "a"].map(SRC);
      i.lock.purchaseNo = 2;
      i.confirm = { ...H1, purchaseNo: 2, class: "charge" };
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(document.querySelector('[role="alertdialog"]')).not.toBeNull();
    expect(plays.length).toBe(1);
    await act(async () => button("播放並記帳").click());
    expect(plays.length).toBe(2);
    expect(plays[1].args.mediaSourceId).toBe("b".repeat(32));
  });

  it("review of 9ef1222d, level 2 #2: the version first shown is gone and none was picked: the reminder names the one shown now", async () => {
    await withSources(["a", "b"]);
    await confirmPurchase1();
    expect(plays[0].args.mediaSourceId).toBe("a".repeat(32));
    server.episode = (i) => {
      i.sources = ["c", "b"].map(SRC);
      i.lock.purchaseNo = 2;
      i.confirm = { ...H1, purchaseNo: 2, class: "charge" };
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(document.querySelector('[role="alertdialog"]')).not.toBeNull();
    expect(box.querySelector("select")!.value).toBe("c".repeat(32));
    await act(async () => button("播放並記帳").click());
    expect(plays[1].args.mediaSourceId).toBe("c".repeat(32));
  });

  // review of 9ef1222d, level 2 #2 and level 3 #2: read anew, it cannot play — no reminder and no
  // 「請再按一次播放」, only what the block says; nothing goes, by itself or pressed
  const cannotPlay: [string, (i: TheaterItem) => void, string | null, string | null][] = [
    ["no source", (i) => void (i.sources = []), "這個檔案請用網頁播放", null],
    ["locked", (i) => void Object.assign(i.lock, { locked: true, class: "none", status: "none", refund: null, holderId: null, unlockedAt: null, purchaseNo: null }), "現價", "到網站解鎖"],
    ["moved", (i) => void (i.lock.class = "moved"), "放映廳正在整理這部片", null],
    ["legacyActive", (i) => void (i.lock.class = "legacyActive"), "請先在網站打開這部劇", null],
    ["a class this app does not know", (i) => void (i.lock.class = "unknown"), "這個檔案請用網頁播放", null],
    ["missing", (i) => void (i.episode = 99), "這一集在放映廳找不到", null],
  ];
  for (const [what, change, says, other] of cannotPlay) {
    it(`review of 9ef1222d, level 3 #2: planChanged, read anew ${what}: no reminder, no 請再按一次播放`, async () => {
      await confirmPurchase1();
      server.episode = (i) => {
        i.confirm = what === "no source" ? { ...H1, purchaseNo: 2, class: "charge" } : null;
        i.lock.purchaseNo = 2;
        change(i);
      };
      expect(await answerPlanChanged()).toBeGreaterThan(0);
      expect(document.querySelector('[role="alertdialog"]')).toBeNull();
      expect(text()).not.toContain("請再按一次播放");
      expect(text()).toContain(says);
      expect(button("線上看")).toBeUndefined();
      expect(button("播放並記帳")).toBeUndefined();
      if (other) expect(button(other)).toBeDefined();
      expect(plays.length).toBe(1);
    });
  }

  it("review of 9ef1222d, level 3 #2: planChanged, another item in the episode's place now: nothing said of the one pressed", async () => {
    await confirmPurchase1();
    server.episode = (i) => {
      i.id = "ffffffffffffffffffffffffffffffff";
      i.lock.purchaseNo = 2;
      i.confirm = null;
    };
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(text()).not.toContain("請再按一次播放");
    expect(plays.length).toBe(1);
  });

  it("review of 9ef1222d, level 3 #2: the reread fails, then another episode is shown: nothing of the one pressed is asked again", async () => {
    await confirmPurchase1();
    server.itemFails = true;
    expect(await answerPlanChanged()).toBeGreaterThan(0);
    expect(text()).toContain("theater-network");
    server.itemFails = false;
    await act(async () => root.render(<Page episode={4} />));
    await flush();
    await flush();
    expect(text()).toContain("第 4 集");
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(text()).not.toContain("請再按一次播放");
    expect(plays.length).toBe(1);
  });

  it("an answer that comes after the identity changed is dropped even while the block is still on the page", async () => {
    const called: PlayStarted[] = [];
    await act(async () => root.render(<Page onStarted={(r) => called.push(r)} />));
    await flush();
    await act(async () => button("線上看").click());
    await act(async () => button("播放並記帳").click());
    // the store moves on (another member) but the page has not re-rendered the block yet
    server = { ...server, gen: 2 };
    await act(async () => {
      identityChanged(2);
      plays[0].resolve({ playId: 9, resumeFrom: 600, charged: true, already: false, raised: false });
    });
    await flush();
    expect(called).toEqual([]);
  });
});
