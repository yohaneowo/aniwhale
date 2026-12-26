import type { PlanView } from "@/lib/types";

export function planView(
  plan: Partial<PlanView["plan"]>,
  bodies: PlanView["bodies"] = [],
): PlanView {
  return {
    work_name: "測試作品",
    bodies,
    plan: {
      id: 9,
      work_id: 1,
      created_at: "2026-11-27T00:00:00Z",
      status: "pending",
      target: { kind: "show", trakt_id: 42, title: "Test" },
      ops: [],
      notes: [],
      hash: "0123456789abcdef",
      result: null,
      decided_at: null,
      ...plan,
    },
  };
}
