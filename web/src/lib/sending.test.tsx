// Owner decision 2026-11-27: while Trakt is being written to, the app is locked. The back end
// refuses every change; the page greys out the controls and offers "中止送出".
import { renderToString } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { PlanCard } from "@/components/plan-card";
import { SendingBanner } from "@/components/sending-banner";
import { api, setInvoker } from "@/lib/api";
import { confirmPlan } from "@/lib/confirm";
import { isSending, setRemoteSending } from "@/lib/sending";
import type { PlanView } from "@/lib/types";

function view(manual: string[] = []): PlanView {
  return {
    work_name: "測試作品",
    bodies: [],
    plan: {
      id: 9,
      work_id: 1,
      created_at: "2026-11-27T00:00:00Z",
      status: "pending",
      target: { kind: "show", trakt_id: 42, title: "Test" },
      ops: [{ op: "set_season_rating", season: 1, value: 9 }],
      notes: [],
      manual,
      hash: "0123456789abcdef",
      result: null,
      decided_at: null,
    },
  };
}

afterEach(() => {
  setRemoteSending(false);
  setInvoker(async () => Promise.reject(new Error("no invoker")));
});

describe("the app is locked while sending", () => {
  it("a pending diff can be neither confirmed nor thrown away", () => {
    setRemoteSending(true);
    const html = renderToString(<PlanCard view={view()} liveWrite={true} onConfirm={() => undefined} onDiscard={() => undefined} />);
    const buttons = html.match(/<button[^>]*>/g) ?? [];
    const actions = buttons.filter((b) => b.includes("data-confirm") || b.includes("outline"));
    expect(actions.length).toBeGreaterThanOrEqual(2);
    for (const b of actions) expect(b).toContain('disabled=""');
  });

  it("not sending: the confirm button works again", () => {
    const html = renderToString(<PlanCard view={view()} liveWrite={true} onConfirm={() => undefined} />);
    expect(html).toMatch(/<button(?![^>]*disabled="")[^>]*data-confirm="live"/);
  });

  it("the banner says so and offers 中止送出", () => {
    expect(renderToString(<SendingBanner />)).toBe("");
    setRemoteSending(true);
    const html = renderToString(<SendingBanner />);
    expect(html).toContain("正在送出到 Trakt，請稍候");
    expect(html).toContain("中止送出");
  });

  it("a live confirm locks the page until Trakt answered", async () => {
    let during = false;
    setInvoker(async <T,>() => {
      during = isSending();
      return { outcome: "written", plan_id: 9, results: [] } as T;
    });
    await confirmPlan("live", 9, "h");
    expect(during).toBe(true);
    expect(isSending()).toBe(false);
  });

  it("中止送出 and 重新開放寫入 have their own commands", async () => {
    const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
    setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
      calls.push({ cmd, args });
      return true as T;
    });
    await api.abortSend();
    await api.releaseHold(5);
    expect(calls).toEqual([{ cmd: "abort_send", args: undefined }, { cmd: "release_hold", args: { id: 5 } }]);
  });
});

describe("show rating off (default)", () => {
  it("the suggested show rating is listed as something to set on the website", () => {
    const html = renderToString(<PlanCard view={view(["整部評分建議：8 分（各季平均）——需要你到 Trakt 網站自己設定"])} liveWrite={false} />);
    expect(html).toContain("需要你到 Trakt 網站自己設定");
    expect(html).toContain("8 分（各季平均）");
  });
});

describe("mapping confirmation (2H8)", () => {
  it("sends the version of the mapping the page shows", async () => {
    const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
    setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
      calls.push({ cmd, args });
      return undefined as T;
    });
    await api.confirmMapping(3, 7);
    expect(calls).toEqual([{ cmd: "confirm_mapping", args: { workId: 3, version: 7 } }]);
  });
});
