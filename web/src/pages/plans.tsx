import { memo, useEffect, useRef, useState } from "react";
import { Notice, PageHeader, SectionTitle } from "@/components/page";
import { PlanCard } from "@/components/plan-card";
import { Button } from "@/components/ui/button";
import { api, errorText } from "@/lib/api";
import { type ConfirmMode, confirmPlan } from "@/lib/confirm";
import { outcomeMessage } from "@/lib/format";
import { useSending } from "@/lib/sending";
import type { HoldView, PlanView } from "@/lib/types";

// Every Trakt write waits here until the owner confirms it.
export const PlansPage = memo(function PlansPage({ onChange }: { onChange: () => void }) {
  const [pending, setPending] = useState<PlanView[] | null>(null);
  const [open, setOpen] = useState<PlanView[]>([]);
  const [history, setHistory] = useState<PlanView[]>([]);
  const [holds, setHolds] = useState<HoldView[]>([]);
  const sending = useSending();
  // null until the setting is read; stays null if the read fails (no confirm then)
  const [live, setLive] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);

  const [errors, setErrors] = useState<Record<string, string>>({});
  const loadId = useRef(0);
  const load = () => {
    const id = ++loadId.current;
    setErrors({});
    setLive(null);
    setPending(null);
    setOpen([]);
    setHolds([]);
    setHistory([]);
    function read<T>(label: string, request: Promise<T>, apply: (value: T) => void) {
      request.then(
        (value) => {
          if (id === loadId.current) apply(value);
        },
        (e) => {
          if (id === loadId.current) setErrors((prev) => ({ ...prev, [label]: errorText(e) }));
        },
      );
    }
    read("待確認差異", api.plans(["pending"]), setPending);
    read("未結案的寫入", api.plans(["sending", "interrupted"]), setOpen);
    read("待對帳", api.holds(), setHolds);
    read("最近處理過的", api.recentPlans(), setHistory);
    read("「實寫」設定", api.settings(), (s) => setLive(s.live_write));
  };
  useEffect(load, []);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    try {
      await action();
    } catch (e) {
      setMsg(errorText(e));
    } finally {
      setBusy(false);
      load();
      onChange();
    }
  };
  const confirm = (planId: number, hash: string, mode: ConfirmMode) =>
    run(async () => {
      setMsg(null);
      setMsg(outcomeMessage(await confirmPlan(mode, planId, hash)));
    });
  // An interrupted send: read Trakt back and offer what is still missing as a new diff.
  const recheck = (workId: number) =>
    run(async () => {
      setMsg(null);
      const p = await api.preparePlan(workId);
      if (p.kind === "plan") setMsg(`已重新對帳，Trakt 還缺的項目在新的差異 #${p.plan.id}，看過再確認。`);
      else if (p.kind === "nothing_to_write") setMsg("已重新對帳：Trakt 上都有了，不用再寫。");
      else setMsg(p.reason);
    });
  // The owner checked the Trakt website and the item is not there: it may be written again.
  const release = async (h: HoldView) => {
    if (!window.confirm(`確定 Trakt 上沒有「${h.item}」？重新開放後，下次產生差異會再寫一次。`)) return;
    return run(async () => {
      await api.releaseHold(h.hold.id);
      setMsg(`已重新開放：${h.item}。到作品頁產生差異，看過再確認。`);
    });
  };
  const discard = (planId: number) => run(() => api.discardPlan(planId));

  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        title="待確認寫入"
        note={
          <p className={live ? "text-destructive" : "text-muted-foreground"}>
            {live === null
              ? "「實寫」設定" in errors ? "確認按鈕先停用。" : "正在讀「實寫」設定…"
              : live
                ? "實寫已開啟：按確認就會寫入 Trakt。"
                : "實寫關閉中：按確認只做試跑，不會送出。"}
          </p>
        }
      />
      {Object.keys(errors).length > 0 && (
        <div role="alert" className="text-sm text-destructive">
          {Object.entries(errors).map(([label, error]) => <p key={label}>讀不到{label}：{error}</p>)}
          <Button variant="outline" size="sm" disabled={busy} onClick={load}>再試一次</Button>
        </div>
      )}
      {msg && <Notice>{msg}</Notice>}
      {open.length > 0 && (
        <section className="flex flex-col gap-4" aria-label="未結案">
          <SectionTitle>未結案的寫入</SectionTitle>
          <p className="max-w-[72ch] text-xs text-muted-foreground">
            「送出中」是正在送；「送出中斷」是上次 app 在送出途中關閉或出錯，已送出的請求結果不明。按「重新對帳」會重新讀 Trakt，還缺的項目變成新的差異等你確認。
          </p>
          {open.map((v) => (
            <div key={v.plan.id} className="flex flex-col gap-2">
              <PlanCard view={v} liveWrite={live} />
              {v.plan.status === "interrupted" && (
                <Button className="w-fit" variant="outline" disabled={busy || sending} onClick={() => recheck(v.plan.work_id)}>
                  重新對帳（產生新差異）
                </Button>
              )}
            </div>
          ))}
        </section>
      )}
      {holds.length > 0 && (
        <section className="flex flex-col gap-4" aria-label="待對帳">
          <SectionTitle>待對帳（{holds.length}）</SectionTitle>
          <p className="max-w-[72ch] text-xs text-muted-foreground">
            這些項目送出後沒收到 Trakt 的明確回覆，或 Trakt 讀回還看不到。在讀回確認之前，app 不會再寫它們；每次產生差異都會自動核對。你在 Trakt 網站確認「沒有這筆」時，可以按「重新開放寫入」。
          </p>
          <ul className="flex flex-col divide-y border-y">
            {holds.map((h) => (
              <li key={h.hold.id} className="flex flex-wrap items-center gap-3 py-3.5">
                <span className="flex-1">
                  {h.work_name ? `${h.work_name}：` : ""}
                  {h.item}（{h.hold.state === "unknown" ? "沒有收到回覆" : "已送出，Trakt 讀回還看不到"}，{h.hold.created_at}）
                </span>
                <Button size="sm" variant="outline" disabled={busy || sending} onClick={() => release(h)}>
                  重新開放寫入
                </Button>
              </li>
            ))}
          </ul>
        </section>
      )}
      {pending === null && !("待確認差異" in errors) && <p className="text-sm text-muted-foreground">讀取中…</p>}
      {pending?.length === 0 && <p className="py-6 text-muted-foreground">沒有待確認的差異。看完一集或評分後，要寫的內容會先出現在這裡。</p>}
      {pending?.map((v) => (
        <PlanCard key={v.plan.id} view={v} liveWrite={live} busy={busy} onConfirm={confirm} onDiscard={discard} />
      ))}
      {history.length > 0 && (
        <>
          <SectionTitle className="pt-4">最近處理過的</SectionTitle>
          {history.map((v) => (
            <PlanCard key={v.plan.id} view={v} liveWrite={live} />
          ))}
        </>
      )}
    </div>
  );
});
