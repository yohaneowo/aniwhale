import { api } from "@/lib/api";
import { whileSending } from "@/lib/sending";

// What a confirm click does is decided here, by what the button says — never by the back end
// reading the setting at click time (review H1). Dry run and live are two separate commands; the
// dry-run command cannot send anything, and the live one refuses while live writing is off.
export type ConfirmMode = "dry_run" | "live";

/** `live`: the live-write setting as last loaded; null = not loaded yet or the read failed. */
export function confirmMode(live: boolean | null): ConfirmMode | null {
  if (live === null) return null;
  return live ? "live" : "dry_run";
}

export function confirmLabel(live: boolean | null): string {
  if (live === null) return "讀不到實寫設定，先不能確認";
  return live ? "確認，寫入 Trakt" : "確認（試跑，不會送出）";
}

// A live confirm is a write session: the page is locked until it returns.
export function confirmPlan(mode: ConfirmMode, planId: number, hash: string) {
  return mode === "live" ? whileSending(() => api.confirmPlanLive(planId, hash)) : api.confirmPlanDryRun(planId, hash);
}
