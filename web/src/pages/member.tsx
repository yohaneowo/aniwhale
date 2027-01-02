import { ChevronRightIcon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Notice, PageHeader } from "@/components/page";
import { TEXT_TAB } from "@/components/ui/segmented";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { MemberCalendarView } from "@/components/member-calendar";
import { MemberLoginCard } from "@/components/member-login-card";
import { MemberPicks } from "@/components/member-picks";
import { MemberWatches } from "@/components/member-watches";
import { errorText } from "@/lib/api";
import { flushLine, identityKey, localDate, memberApi, quotaOfCard, quotaOfView, shiftDate } from "@/lib/member";
import type { DrawFilters, MemberCalendar, MemberStatus, PickCard, PicksView, Quota } from "@/lib/member-types";
import { useSending } from "@/lib/sending";

type Tab = "calendar" | "picks" | "watches";

/** "已登入 https://yohaneowo.com 會員 Yohane · 裝置 ydt_0123…（我的電腦）" (the name from /me, fix 1 H3) */
export function signedInLine(s: Pick<MemberStatus, "site_base" | "token_hint" | "label" | "display_name">): string {
  const name = s.display_name ? ` ${s.display_name}` : "";
  const device = s.token_hint ? ` · 裝置 ${s.token_hint}…${s.label ? `（${s.label}）` : ""}` : "";
  return `已登入 ${s.site_base} 會員${name}${device}`;
}

export function loginDone(s: Pick<MemberStatus, "logged_in" | "error">): string {
  if (!s.logged_in) return "登入資料已存給登入時的網站，但網站網址途中改過了";
  return s.error ? `登入資料已保存，但現在問不到伺服器：${s.error}` : "登入成功";
}

/** The one line under the signed-in line when 觀看通知 cannot be made (fix 1, H3); null when they can. */
export function notifyLine(s: Pick<MemberStatus, "notify" | "notify_note">): string | null {
  if (!s.notify || s.notify === "ready") return null;
  return s.notify_note ?? s.notify;
}

/**
 * 會員 (phase 3c): member mode on top of the normal app. Without a token, the login card; with
 * one, the website's calendar, recommendations and the 觀看通知 queue. Nothing here writes Trakt.
 *
 * 3c-M8 (review 1): one quota for the whole page — the header, the 額度 line and the card read
 * `quota`, set from whichever answer was asked last (a draw's card, the picks view, 重新確認), so
 * the three always say the same. Whose the data is follows the status ([`identityKey`]): another
 * identity (logout, another login, another site or admin) drops the card, the lists, the quota and
 * the calendar, and every answer still on its way for the one before (`gen`). Of two answers of the
 * same kind only the one asked last is shown (`*Seq`, `ticket`).
 */
export function MemberPage() {
  const [status, setStatus] = useState<MemberStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [tab, setTab] = useState<Tab>("calendar");
  const [msg, setMsg] = useState<string | null>(null);
  const [operations, setOperations] = useState(0);
  const busy = operations > 0;
  const [loggingIn, setLoggingIn] = useState(false);
  const [cal, setCal] = useState<MemberCalendar | null>(null);
  const [calError, setCalError] = useState<string | null>(null);
  const start = useRef(localDate(new Date()));
  const [view, setView] = useState<PicksView | null>(null);
  const [quota, setQuota] = useState<Quota | null>(null);
  const [card, setCard] = useState<PickCard | null>(null);
  const [picksError, setPicksError] = useState<string | null>(null);
  const [adminBase, setAdminBase] = useState("");
  // nothing here changes while Trakt is being written to (the app is locked)
  const sending = useSending();
  const locked = busy || sending;

  // 3c-M8: whose the data shown is, and which answers may still change it
  const identity = useRef<string | null | undefined>(undefined);
  const gen = useRef(0); // one more each time the identity changes: answers asked before are dropped
  const statusSeq = useRef(0); // the status asked last (重新確認, login, logout, 進階)
  const calSeq = useRef(0); // the calendar window asked last
  const picksSeq = useRef(0); // the picks view asked last
  const tickets = useRef(0); // every request that can say the quota or the lists, in the order asked
  const viewAt = useRef(0); // the ticket of the lists shown
  const quotaAt = useRef(0); // the ticket of the quota shown

  /** The quota of an answer, unless one asked later is shown already. */
  const takeQuota = useCallback((next: (before: Quota | null) => Quota, ticket: number) => {
    if (ticket <= quotaAt.current) return;
    quotaAt.current = ticket;
    setQuota(next);
  }, []);
  /** A picks view: its lists and its quota, each unless one asked later is shown already. */
  const takeView = useCallback(
    (v: PicksView, ticket: number) => {
      if (ticket > viewAt.current) {
        viewAt.current = ticket;
        setView(v);
      }
      takeQuota(() => quotaOfView(v), ticket);
    },
    [takeQuota],
  );
  /** A status: another identity drops everything shown of the one before first. */
  const takeStatus = useCallback(
    (s: MemberStatus, ticket: number) => {
      const key = identityKey(s);
      if (key !== identity.current) {
        identity.current = key;
        gen.current += 1;
        // 3c-M9 (phase 3d D7): tickets are compared within one identity only — the one before's
        // last lists must not make this identity's first quota (asked earlier) look stale
        quotaAt.current = 0;
        viewAt.current = 0;
        setCard(null);
        setView(null);
        setQuota(null);
        setCal(null);
        setCalError(null);
        setPicksError(null);
      }
      setStatus(s);
      setAdminBase(s.admin_base_saved ? (s.admin_base ?? "") : "");
      if (s.account) takeView(s.account, ticket);
    },
    [takeView],
  );
  /** A command that answers with the status; only the one asked last is shown. */
  const statusCall = useCallback(
    async (call: () => Promise<MemberStatus>) => {
      const n = ++statusSeq.current;
      const ticket = ++tickets.current;
      const s = await call();
      if (n === statusSeq.current) takeStatus(s, ticket);
      return s;
    },
    [takeStatus],
  );

  const loadStatus = useCallback(
    (check: boolean) => {
      setLoading(true);
      const n = statusSeq.current + 1;
      statusCall(() => memberApi.status(check))
        .catch((e) => {
          if (n === statusSeq.current) setMsg(errorText(e));
        })
        .finally(() => setLoading(false));
    },
    [statusCall],
  );
  useEffect(() => loadStatus(true), [loadStatus]);

  // a login begun before this page was opened again: its answer went to the page of then, so follow it to its end
  const loginElsewhere = !loggingIn && status?.login_pending === true;
  useEffect(() => {
    if (!loginElsewhere) return;
    let over = false;
    const stop = () => {
      over = true;
      clearInterval(t);
    };
    const t = setInterval(() => {
      memberApi.status(false).then(
        (s) => {
          if (over || s.login_pending) return;
          stop();
          // shown at once, so that a full check that fails does not leave the page waiting
          void statusCall(async () => s).then(() => loadStatus(true));
        },
        () => undefined, // asked again
      );
    }, 2000);
    return stop;
  }, [loginElsewhere, statusCall, loadStatus]);

  const loadCalendar = useCallback((from: string, refresh: boolean) => {
    const n = ++calSeq.current;
    const g = gen.current;
    const current = () => n === calSeq.current && g === gen.current;
    setOperations((n) => n + 1);
    setCalError(null);
    memberApi
      .calendar(from, 7, refresh)
      .then((c) => {
        if (!current()) return;
        start.current = c.start;
        setCal(c);
      })
      .catch((e) => {
        if (current()) setCalError(errorText(e));
      })
      .finally(() => setOperations((n) => n - 1));
  }, []);
  /** The picks view, asked now: its answer is dropped if another identity is shown by then. */
  const askPicks = useCallback(() => {
    const n = ++picksSeq.current;
    const g = gen.current;
    const ticket = ++tickets.current;
    return memberApi.picks().then(
      (v) => {
        if (g === gen.current) takeView(v, ticket);
      },
      (e) => {
        if (n === picksSeq.current && g === gen.current) throw e;
      },
    );
  }, [takeView]);
  const loadPicks = useCallback(() => {
    setOperations((n) => n + 1);
    setPicksError(null);
    askPicks()
      .catch((e) => setPicksError(errorText(e)))
      .finally(() => setOperations((n) => n - 1));
  }, [askPicks]);
  const loadQueue = useCallback(() => {
    const g = gen.current;
    memberApi
      .watchQueue()
      .then((q) => {
        if (g === gen.current) setStatus((s) => (s ? { ...s, queue: q } : s));
      })
      .catch(() => undefined);
  }, []);

  // each tab loads its data when first shown (and the calendar when its window moves), and again for another identity
  const loggedIn = status?.logged_in === true && status.admin_base !== null;
  const who = status ? identityKey(status) : null;
  useEffect(() => {
    if (loggedIn && tab === "calendar") loadCalendar(start.current, false);
  }, [loggedIn, tab, who, loadCalendar]);
  useEffect(() => {
    if (loggedIn && tab === "picks" && !view) loadPicks();
  }, [loggedIn, tab, view, who, loadPicks]);
  useEffect(() => {
    if (loggedIn && tab === "watches") loadQueue();
  }, [loggedIn, tab, who, loadQueue]);
  // the queue moves in the background: follow it while shown
  useEffect(() => {
    if (!loggedIn || tab !== "watches") return;
    const t = setInterval(loadQueue, 5000);
    return () => clearInterval(t);
  }, [loggedIn, tab, loadQueue]);

  const run = async (f: () => Promise<unknown>, ok?: string) => {
    setOperations((n) => n + 1);
    setMsg(null);
    try {
      const r = await f();
      if (typeof r === "string") setMsg(r);
      else if (ok) setMsg(ok);
    } catch (e) {
      setMsg(errorText(e));
    } finally {
      setOperations((n) => n - 1);
    }
  };

  // 3c-M8: the card's numbers are the quota at once (the header and the 額度 line with it); the lists follow
  const draw = (filters: DrawFilters) => {
    const g = gen.current;
    const ticket = ++tickets.current;
    setOperations((n) => n + 1);
    setPicksError(null);
    memberApi
      .draw(filters)
      .then((c) => {
        if (g !== gen.current) return;
        setCard(c);
        takeQuota((before) => quotaOfCard(c, before), ticket);
        return askPicks();
      })
      .catch((e) => {
        if (g === gen.current) setPicksError(errorText(e));
      })
      .finally(() => setOperations((n) => n - 1));
  };

  if (!status) return <p className="text-sm text-muted-foreground">{loading ? "讀取中…" : msg ?? "讀不到會員狀態"}</p>;

  return (
    <div className="flex flex-col gap-6">
      <PageHeader title="會員" note={<p className="text-muted-foreground">用 yohaneowo.com 的追番日曆和推薦。這裡不會寫 Trakt。</p>} />
      {msg && <Notice>{msg}</Notice>}
      {!status.logged_in && (
        <MemberLoginCard
          status={status}
          locked={locked}
          loggingIn={loggingIn}
          onLogin={(base, label) =>
            run(async () => {
              setLoggingIn(true);
              try {
                return loginDone(await statusCall(() => memberApi.loginBrowser(base, label)));
              } catch (e) {
                loadStatus(false); // the site or its token may have changed meanwhile
                throw e;
              } finally {
                setLoggingIn(false);
              }
            })
          }
          onCancelLogin={() =>
            // a login begun here answers by itself, cancelled or (too late to cancel) kept
            void memberApi.loginCancel().then(
              () => {
                if (!loggingIn) loadStatus(false);
              },
              (e) => setMsg(errorText(e)),
            )
          }
          onReopen={() => void memberApi.loginReopen().catch((e) => setMsg(errorText(e)))}
          onPaste={(base, token, label) => run(async () => loginDone(await statusCall(() => memberApi.login(base, token, label))))}
        />
      )}
      {status.logged_in && (
        <>
          <div className="flex flex-wrap items-center gap-3 rounded-2xl bg-card px-5 py-3.5">
            <span>{signedInLine(status)}</span>
            {quota && <span className="text-muted-foreground">· 推薦今天還剩 {quota.remaining_today} 次</span>}
            {status.error && <span className="text-destructive">· {status.error}</span>}
            <span className="ml-auto flex gap-2">
              <Button variant="outline" size="sm" disabled={locked} onClick={() => loadStatus(true)}>
                重新確認
              </Button>
              <Button variant="outline" size="sm" disabled={locked} onClick={() => run(async () => void (await statusCall(memberApi.logout)), "已登出")}>
                登出
              </Button>
            </span>
          </div>
          {notifyLine(status) && (
            <p role="status" className={status.notify === "unsupported" ? "text-sm text-muted-foreground" : "text-sm text-destructive"}>
              {notifyLine(status)}
            </p>
          )}
          {status.admin_base === null ? (
            <p className="text-sm text-destructive">不知道 {status.site_base} 的 admin 網址：到下方「進階」填上。</p>
          ) : (
            <>
              <nav className="inline-flex h-9 w-fit items-center gap-6" aria-label="會員功能">
                {(
                  [
                    ["calendar", "追番日曆"],
                    ["picks", "推薦"],
                    ["watches", `觀看通知${status.queue.pending ? `（${status.queue.pending}）` : ""}`],
                  ] as [Tab, string][]
                ).map(([t, label]) => (
                  <button
                    key={t}
                    type="button"
                    aria-current={tab === t ? "page" : undefined}
                    className={TEXT_TAB}
                    onClick={() => setTab(t)}
                  >
                    {label}
                  </button>
                ))}
              </nav>
              {tab === "calendar" && (
                <MemberCalendarView
                  cal={cal}
                  error={calError}
                  busy={busy}
                  onLoad={loadCalendar}
                  onShift={(days) => loadCalendar(shiftDate(start.current, days), false)}
                />
              )}
              {tab === "picks" && <MemberPicks view={view} quota={quota} card={card} error={picksError} busy={busy} sending={sending} onDraw={draw} onRefresh={loadPicks} />}
              {tab === "watches" && (
                <MemberWatches
                  queue={status.queue}
                  notify={status.notify}
                  note={status.notify_note}
                  busy={locked}
                  onFlush={() =>
                    run(async () => {
                      const r = await memberApi.flushWatches();
                      loadQueue();
                      return flushLine(r);
                    })
                  }
                />
              )}
            </>
          )}
        </>
      )}
      <details className="group max-w-[760px]">
        <summary className="flex w-fit items-center gap-1 rounded-md px-1 text-tint-text outline-none hover:underline focus-visible:ring-3 focus-visible:ring-ring/50"><ChevronRightIcon aria-hidden="true" className="size-4 transition-transform group-open:rotate-90" />進階：admin 網址</summary>
        <div className="mt-4 flex flex-col gap-3 rounded-2xl bg-card p-5">
          <p className="text-muted-foreground">
            會員功能打的是網站的 admin。yohaneowo.com → admin.yohaneowo.com 是固定的，改不了；本機測試 http://127.0.0.1 → 同一個網址。別的網站要在這裡填（只填網址本身，不帶路徑）。目前：
            <strong> {status.admin_base ?? "不知道"}</strong>
          </p>
          {status.admin_fixed && !status.local_test ? (
            <p className="text-muted-foreground">{status.site_base} 的 admin 是固定的，token 只會送到 {status.admin_base}。</p>
          ) : (
            <>
              <div className="flex items-center gap-2">
                <Input className="max-w-md" value={adminBase} onChange={(e) => setAdminBase(e.target.value)} placeholder="留空＝照上面的對應" />
                <Button variant="outline" size="sm" disabled={locked} onClick={() => run(async () => void (await statusCall(() => memberApi.setAdminBase(adminBase))), "已儲存")}>
                  儲存
                </Button>
              </div>
              <p className="text-muted-foreground">換了 admin 之後，已存的 token 仍綁在原來的 admin：要重新登入（再貼一次 token）才會送到新的 admin。</p>
              {status.admin_rebind && <p className="text-destructive">admin 網址換了，token 還綁在原來的 admin：現在什麼都不會送，請重新登入。</p>}
            </>
          )}
        </div>
      </details>
    </div>
  );
}
