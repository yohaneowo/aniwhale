import { useState } from "react";
import { AlertTriangleIcon, ChevronDownIcon, ChevronRightIcon } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { type ConfirmMode, confirmLabel, confirmMode } from "@/lib/confirm";
import { isRemoval, opLine, PLAN_STATUS, planCounts, shortHash } from "@/lib/format";
import { useSending } from "@/lib/sending";
import type { PlanView } from "@/lib/types";

// One write plan as the owner reviews it: the target on Trakt, every write in words, the exact
// request bodies, and the confirm button. Confirm sends the plan's hash, so what is confirmed is
// exactly what is shown here (the gate in Rust refuses anything else). The button sends the mode
// its label shows; while the live-write setting is unknown there is no confirm (review H1).
export function PlanCard({
  view,
  liveWrite,
  busy,
  onConfirm,
  onDiscard,
}: {
  view: PlanView;
  /** null = the setting is not loaded yet or could not be read */
  liveWrite: boolean | null;
  busy?: boolean;
  onConfirm?: (planId: number, hash: string, mode: ConfirmMode) => void;
  onDiscard?: (planId: number) => void;
}) {
  const { plan, work_name, bodies } = view;
  const [showBodies, setShowBodies] = useState(false);
  const counts = planCounts(plan.ops);
  const pending = plan.status === "pending";
  const mode = confirmMode(liveWrite);
  // nothing can be confirmed or thrown away while a write session runs
  const sending = useSending();
  const locked = !!busy || sending;
  return (
    <Card data-plan-id={plan.id}>
      <CardHeader>
        <CardTitle className="flex flex-wrap items-center gap-2">
          {work_name}
          <Badge variant={pending ? "default" : "secondary"}>{PLAN_STATUS[plan.status]}</Badge>
        </CardTitle>
        <CardDescription>
          寫到 Trakt：{plan.target.title}（{plan.target.kind === "movie" ? "電影" : "劇集"} #{plan.target.trakt_id}）· 差異 #{plan.id} ·{" "}
          <span className="font-mono">{shortHash(plan.hash)}</span>
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <ul className="flex flex-col gap-1" aria-label="要寫入的項目">
          {plan.ops.map((op, i) => (
            <li key={i} className={isRemoval(op) ? "text-destructive" : undefined}>
              {isRemoval(op) ? "－ " : "＋ "}
              {opLine(op, plan.target.kind)}
            </li>
          ))}
        </ul>
        {!!plan.manual?.length && (
          <ul className="flex flex-col gap-1 rounded-lg border border-dashed px-3 py-2" aria-label="需要你到 Trakt 網站自己設定">
            {plan.manual.map((m, i) => (
              <li key={i}>☐ {m}</li>
            ))}
          </ul>
        )}
        {plan.notes.length > 0 && (
          <ul className="flex flex-col gap-0.5 text-xs text-muted-foreground" aria-label="說明">
            {plan.notes.map((n, i) => (
              <li key={i}>・{n}</li>
            ))}
          </ul>
        )}
        {counts.removals > 0 && (
          <p className="flex items-center gap-1.5 text-xs text-destructive">
            <AlertTriangleIcon className="size-3.5" />
            {`這份差異會刪除 Trakt 上的評分 ${counts.removals} 項。`}
          </p>
        )}
        <button
          type="button"
          className="flex w-fit items-center gap-1 text-xs text-muted-foreground hover:text-foreground"
          onClick={() => setShowBodies((v) => !v)}
        >
          {showBodies ? <ChevronDownIcon className="size-3.5" /> : <ChevronRightIcon className="size-3.5" />}
          實際會送出的請求（{bodies.length}）
        </button>
        {showBodies && (
          <pre className="thin-scroll max-h-64 overflow-auto rounded-lg bg-muted p-3 font-mono text-xs">
            {bodies.map((b) => `POST ${b.path}\n${JSON.stringify(b.body, null, 2)}`).join("\n\n")}
          </pre>
        )}
        {pending && (onConfirm || onDiscard) && (
          <div className="flex flex-wrap items-center gap-2 pt-1">
            {onConfirm && (
              <Button disabled={locked || mode === null} data-confirm={mode ?? "unknown"} onClick={() => mode && onConfirm(plan.id, plan.hash, mode)}>
                {confirmLabel(liveWrite)}
              </Button>
            )}
            {onDiscard && (
              <Button variant="outline" disabled={locked} onClick={() => onDiscard(plan.id)}>
                丟掉
              </Button>
            )}
            <span className="text-xs text-muted-foreground">
              {liveWrite === null
                ? "還沒讀到「實寫」設定（或讀取失敗），重新整理後才能確認。"
                : liveWrite
                  ? "實寫已開啟：確認後會真的寫入，觀看紀錄只能到 Trakt 網頁手動刪。"
                  : "實寫關閉中：確認只會記錄請求內容。"}
            </span>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
