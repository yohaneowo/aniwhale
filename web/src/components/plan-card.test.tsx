import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { PlanCard } from "@/components/plan-card";
import type { PlanView } from "@/lib/types";

function view(status: PlanView["plan"]["status"], ops: PlanView["plan"]["ops"]): PlanView {
  return {
    work_name: "測試作品",
    bodies: [{ path: "/sync/history", body: { shows: [{ ids: { trakt: 42 } }] } }],
    plan: {
      id: 9,
      work_id: 1,
      created_at: "2026-11-27T00:00:00Z",
      status,
      target: { kind: "show", trakt_id: 42, title: "Test (2026)" },
      ops,
      notes: ["Bangumi 比 Trakt 這一季多 1 集：第 13–13 集當特典不寫（例外二）"],
      hash: "0123456789abcdef",
      result: null,
      decided_at: null,
    },
  };
}

const noop = () => undefined;

describe("PlanCard", () => {
  it("shows every write, the target and the notes", () => {
    const html = renderToString(<PlanCard view={view("pending", [{ op: "add_history", season: 1, episodes: [1, 2, 3] }])} liveWrite={false} onConfirm={noop} />);
    expect(html).toContain("測試作品");
    expect(html).toContain("Test (2026)");
    expect(html).toContain("觀看紀錄：第 1 季第 1–3 集");
    expect(html).toContain("例外二");
    expect(html).toContain("01234567");
  });

  it("the confirm button says dry run while live writing is off", () => {
    const html = renderToString(<PlanCard view={view("pending", [{ op: "add_watchlist", season: 1 }])} liveWrite={false} onConfirm={noop} />);
    expect(html).toContain("確認（試跑，不會送出）");
    expect(html).not.toContain("確認，寫入 Trakt");
  });

  it("warns when live writing is on", () => {
    const html = renderToString(<PlanCard view={view("pending", [{ op: "add_watchlist", season: 1 }])} liveWrite={true} onConfirm={noop} />);
    expect(html).toContain("確認，寫入 Trakt");
    expect(html).toContain("只能到 Trakt 網頁手動刪");
  });

  it("handled plans have no confirm button", () => {
    for (const s of ["written", "dry_run_confirmed", "stale", "superseded", "discarded"] as const) {
      const html = renderToString(<PlanCard view={view(s, [{ op: "add_watchlist", season: 1 }])} liveWrite={true} onConfirm={noop} />);
      expect(html).not.toContain("確認，寫入 Trakt");
    }
  });

  it("calls out rating removals", () => {
    const html = renderToString(<PlanCard view={view("pending", [{ op: "remove_season_rating", season: 1 }])} liveWrite={false} onConfirm={noop} />);
    expect(html).toContain("會刪除 Trakt 上的評分 1 項");
  });
});
