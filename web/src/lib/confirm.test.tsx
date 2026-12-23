// Review round 1, H1: the confirm button may only do what its label says. While the live-write
// setting is unknown (not loaded yet, or the read failed) there is no confirm at all; a dry-run
// click goes to the dry-run command, which cannot send anything whatever the setting is now.
import { renderToString } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { PlanCard } from "@/components/plan-card";
import { api, setInvoker } from "@/lib/api";
import { confirmLabel, confirmPlan } from "@/lib/confirm";
import type { PlanView } from "@/lib/types";

function view(): PlanView {
  return {
    work_name: "測試作品",
    bodies: [{ path: "/sync/history", body: {} }],
    plan: {
      id: 9,
      work_id: 1,
      created_at: "2026-11-27T00:00:00Z",
      status: "pending",
      target: { kind: "show", trakt_id: 42, title: "Test" },
      ops: [{ op: "add_history", season: 1, episodes: [1] }],
      notes: [],
      hash: "0123456789abcdef",
      result: null,
      decided_at: null,
    },
  };
}

function record() {
  const calls: string[] = [];
  setInvoker(async <T,>(cmd: string) => {
    calls.push(cmd);
    return { outcome: "dry_run", plan_id: 9, bodies: [] } as T;
  });
  return calls;
}

afterEach(() => setInvoker(async () => Promise.reject(new Error("no invoker"))));

describe("confirm (H1)", () => {
  it("settings not loaded yet or failed to load: the confirm button is disabled", () => {
    const html = renderToString(<PlanCard view={view()} liveWrite={null} onConfirm={() => undefined} />);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*data-confirm="unknown"/);
    expect(html).not.toContain("確認（試跑，不會送出）");
    expect(html).not.toContain("確認，寫入 Trakt");
  });

  it("the dry-run button calls the dry-run command, never the live one", async () => {
    const calls = record();
    await confirmPlan("dry_run", 9, "h");
    expect(calls).toEqual(["confirm_plan_dry_run"]);
  });

  it("the live button calls the live command", async () => {
    const calls = record();
    await confirmPlan("live", 9, "h");
    expect(calls).toEqual(["confirm_plan_live"]);
  });

  it("there is no confirm call that lets the back end pick the mode", () => {
    expect("confirmPlan" in api).toBe(false);
  });

  it("labels follow the mode that will be sent", () => {
    expect(confirmLabel(null)).toContain("讀不到");
    expect(confirmLabel(false)).toBe("確認（試跑，不會送出）");
    expect(confirmLabel(true)).toBe("確認，寫入 Trakt");
  });
});
