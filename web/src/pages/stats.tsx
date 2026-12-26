import { useCallback, useEffect, useRef, useState } from "react";
import { ExternalLinkIcon, PlayIcon, RefreshCwIcon } from "lucide-react";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { api, errorText } from "@/lib/api";
import type { PlayStarted } from "@/lib/media-types";
import { useNav } from "@/lib/nav";
import { useSending } from "@/lib/sending";
import { airedAsOfText, barHeights, boardNotice, compareText, episodesNote, openBar, pendingText, progressPercent, progressText, rangeDates, RANGES, refreshMessage, resumeText, SCOPE_LABEL, stalledText, syncText } from "@/lib/stats";
import type { BoardFetch } from "@/lib/stats";
import type { Bar, Dashboard, StatsRange, StatsScope, StatsView } from "@/lib/stats-types";

/**
 * 統計 (phase 3b, 方案一): the owner's Trakt history plus what the app keeps, computed in Rust
 * (crates/core/src/stats.rs); this page only shows it. The default range is 本季, the default
 * scope the mapped works on the shelf. Nothing here writes to Trakt.
 */
export function StatsPage({ onPlayStarted }: { onPlayStarted: (r: PlayStarted) => void }) {
  const [range, setRange] = useState<StatsRange>("season");
  const [scope, setScope] = useState<StatsScope>("shelf");
  const [view, setView] = useState<StatsView | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // the newest `stats_dashboard` request for the selection in the toolbar: on its way, failed (and why), or answered
  const [fetch, setFetch] = useState<BoardFetch>({ state: "loading" });
  const sending = useSending();
  // 3b fix 1 (review 1, H2): the answers to `stats_dashboard` are separate IPC calls and can come back in
  // any order; a background refresh finishing late used to re-read the selection of the moment it started.
  // The selection the page shows lives in a ref every answer is checked against, each request carries a
  // sequence number and only the newest one's answer is applied, and the answer must echo the selection.
  const selected = useRef({ range, scope });
  selected.current = { range, scope };
  const seq = useRef(0);
  const load = useCallback(() => {
    const mine = ++seq.current;
    const asked = selected.current;
    setFetch({ state: "loading" });
    api
      .statsDashboard(asked.range, asked.scope)
      .then((v) => {
        // a newer request was sent since, or this answer is not of the selection shown now: dropped
        if (mine !== seq.current) return;
        if (v.dashboard.range !== selected.current.range || v.dashboard.scope !== selected.current.scope) return;
        setView(v);
        setFetch({ state: "ok" });
      })
      .catch((e) => {
        if (mine !== seq.current) return;
        setFetch({ state: "failed", error: errorText(e) });
      });
  }, []);
  useEffect(load, [load, range, scope]);
  // once per visit: ask Trakt whether anything changed (at most every 10 minutes; nothing is sent otherwise);
  // when the snapshot changed, the *current* selection is read again (`load` reads the refs)
  const refresh = useCallback(
    (force: boolean) => {
      setBusy(true);
      api
        .statsRefresh(force)
        .then((r) => {
          if (force || r.outcome === "updated" || r.outcome === "session_changed") setMsg(refreshMessage(r));
          if (r.outcome === "updated" || r.outcome === "session_changed") load();
        })
        .catch((e) => setMsg(`讀不到 Trakt，先顯示上次同步的數字：${errorText(e)}`))
        .finally(() => setBusy(false));
    },
    [load],
  );
  useEffect(() => refresh(false), [refresh]);

  const play = (r: Dashboard["resume"][number]) => {
    const p = r.source.kind === "file" ? api.playFile(r.source.file_id) : api.cachePlay(r.source.item_id);
    p.then(onPlayStarted).catch((e) => setMsg(errorText(e)));
  };

  // 3b fix 2 (review 2, H2): what the board below is of comes from one source — its own dashboard, whose
  // range and scope the backend echoed — never from the toolbar; the line above it (loading, failed,
  // a failed re-read) is derived from that against the selection, so numbers of another period are
  // named as such whatever happened to the request (before fix 2 a failed read dropped the mark and
  // left 本季's board under a selected 本週)
  const shown = view ? { range: view.dashboard.range, scope: view.dashboard.scope } : null;
  const notice = boardNotice(fetch, { range, scope }, shown);

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-3">
        <h1 className="text-xl font-semibold">統計</h1>
        <div role="tablist" aria-label="時間範圍" className="inline-flex h-8 items-center rounded-lg bg-muted p-[3px] text-sm">
          {RANGES.map((r) => (
            <button
              key={r.range}
              type="button"
              role="tab"
              aria-selected={range === r.range}
              className={cn("rounded-md px-2.5 leading-6 text-muted-foreground", range === r.range && "bg-background text-foreground shadow-sm")}
              onClick={() => setRange(r.range)}
            >
              {r.label}
            </button>
          ))}
        </div>
        <Button size="sm" variant="outline" title="切換統計哪些作品" onClick={() => setScope(scope === "shelf" ? "all_trakt" : "shelf")}>
          範圍：{SCOPE_LABEL[scope]}
        </Button>
        <span className="ml-auto flex items-center gap-2 text-xs text-muted-foreground">
          {view && syncText(view.dashboard.sync)}
          <Button size="xs" variant="outline" disabled={busy || sending} title="問 Trakt 有沒有新的紀錄（只讀，不寫）" onClick={() => refresh(true)}>
            <RefreshCwIcon className={cn(busy && "animate-spin")} /> 重整
          </Button>
        </span>
      </div>
      {msg && (
        <p role="status" className="rounded-lg border px-3 py-2 text-sm">
          {msg}
        </p>
      )}
      {notice && (
        <div role="status" data-slot="stale" data-reason={notice.reason} className={cn("flex flex-wrap items-center gap-2 rounded-lg border px-3 py-2 text-xs", notice.reason === "failed" ? "border-destructive text-destructive" : "border-dashed text-muted-foreground")}>
          <span>{notice.text}</span>
          {notice.retry && (
            <Button size="xs" variant="outline" onClick={load}>
              再試一次
            </Button>
          )}
        </div>
      )}
      {!view ? (
        fetch.state !== "failed" && <p className="text-sm text-muted-foreground">讀取中…</p>
      ) : (
        <div aria-busy={fetch.state === "loading" || undefined}>
          <StatsBoard view={view} locked={sending} onPlay={play} />
        </div>
      )}
    </div>
  );
}

/** The dashboard itself (what the tests render). */
export function StatsBoard({ view, locked, onPlay }: { view: StatsView; locked: boolean; onPlay: (r: Dashboard["resume"][number]) => void }) {
  const d = view.dashboard;
  const { go } = useNav();
  const rangeLabel = RANGES.find((r) => r.range === d.range)?.label ?? "";
  return (
    <div className="flex flex-col gap-4" data-slot="stats-board">
      <p className="text-xs text-muted-foreground">
        {rangeLabel}（{rangeDates(d.since, d.until)}）· {SCOPE_LABEL[d.scope]} · 以 Trakt 的觀看紀錄為準，還沒寫進 Trakt 的集數不算、另外標示；時數這一版不顯示
      </p>

      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <Stat label={`看了 ${d.episodes.distinct} 集`} sub={[compareText(d.episodes.distinct, d.episodes.previous, d.previous_label), episodesNote(d.episodes.rewatches, d.episodes.movies)]} />
        <Stat label={`在追 ${d.watching} 部`} sub={[`想看 ${d.want} 部`]} />
        <Stat label={`追完 ${d.finished} 部`} sub={[compareText(d.finished, d.finished_previous, d.previous_label)]} />
        <Stat label={pendingText(d.pending_sync, d.unmapped)} sub={[d.pending_sync > 0 ? "到「待確認寫入」處理" : null, d.unmapped > 0 ? "到作品頁完成對照" : null]} tone={d.pending_sync + d.unmapped > 0 ? "warn" : "ok"} />
      </div>

      {d.resume.length > 0 && (
        <Card size="sm">
          <CardHeader>
            <CardTitle>繼續播放</CardTitle>
            <CardDescription>看到一半的，接著看（本機的續播點）</CardDescription>
          </CardHeader>
          <CardContent>
            <ul className="flex flex-col divide-y text-sm">
              {d.resume.map((r, i) => (
                <li key={i} className="flex flex-wrap items-center gap-2 py-2">
                  <span className="min-w-0 flex-1 truncate">{resumeText(r)}</span>
                  <Badge variant="outline">{Math.round(r.percent)}%</Badge>
                  <Button size="xs" variant="outline" disabled={locked} onClick={() => onPlay(r)}>
                    <PlayIcon /> 繼續播放
                  </Button>
                </li>
              ))}
            </ul>
          </CardContent>
        </Card>
      )}

      <Card size="sm">
        <CardHeader>
          <CardTitle>{d.range === "week" ? "每天集數" : d.range === "season" ? "每週集數" : d.range === "year" ? "每月集數" : "每年集數"}</CardTitle>
          <CardDescription>每一根是那段時間的播放次數（重看也算一次）；點一根看明細</CardDescription>
        </CardHeader>
        <CardContent>
          <Bars key={`${d.range}:${d.scope}`} bars={d.bars} />
        </CardContent>
      </Card>

      <div className="grid gap-4 lg:grid-cols-2">
        <Card size="sm">
          <CardHeader>
            <CardTitle>追番進度</CardTitle>
            <CardDescription>在看的作品：Trakt 上看到哪、落後幾集；對照未定的不計入總數</CardDescription>
          </CardHeader>
          <CardContent>
            {d.progress.length === 0 ? (
              <p className="text-sm text-muted-foreground">「在看」的書架上沒有作品。</p>
            ) : (
              <ul className="flex flex-col gap-2 text-sm">
                {d.progress.map((p) => {
                  const pct = progressPercent(p);
                  return (
                    <li key={p.work_id} className="flex flex-col gap-1">
                      <div className="flex items-center gap-2">
                        <button type="button" className="min-w-0 flex-1 truncate text-left font-medium hover:underline" onClick={() => go({ page: "work", workId: p.work_id })}>
                          {p.title}
                        </button>
                        <span className={cn("text-xs", p.counted ? "text-muted-foreground" : "text-destructive")} title={airedAsOfText(p) ?? undefined}>
                          {progressText(p)}
                        </span>
                      </div>
                      <div className="flex h-1.5 w-full gap-px overflow-hidden rounded-full bg-muted" aria-hidden="true">
                        <div className={cn("h-full rounded-full", p.counted ? "bg-primary" : "bg-muted-foreground/40")} style={{ width: `${pct.watched}%` }} />
                        {pct.pending > 0 && <div className="h-full rounded-full bg-primary/40 [background-image:repeating-linear-gradient(45deg,transparent,transparent_2px,var(--background)_2px,var(--background)_4px)]" style={{ width: `${pct.pending}%` }} title="待同步" />}
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </CardContent>
        </Card>

        <div className="flex flex-col gap-4">
          <Card size="sm">
            <CardHeader>
              <CardTitle>停滯中</CardTitle>
              <CardDescription>在看、但超過 14 天沒動的作品：續追，或移到別的書架</CardDescription>
            </CardHeader>
            <CardContent>
              {d.stalled.length === 0 ? (
                <p className="text-sm text-muted-foreground">沒有停滯的作品。</p>
              ) : (
                <ul className="flex flex-col divide-y text-sm">
                  {d.stalled.map((s) => (
                    <li key={s.work_id} className="flex items-center gap-2 py-1.5">
                      <button type="button" className="min-w-0 flex-1 truncate text-left font-medium hover:underline" onClick={() => go({ page: "work", workId: s.work_id })}>
                        {s.title}
                      </button>
                      <span className="text-xs text-muted-foreground">{stalledText(s)}</span>
                    </li>
                  ))}
                </ul>
              )}
            </CardContent>
          </Card>

          <Card size="sm">
            <CardHeader>
              <CardTitle>評分分布</CardTitle>
              <CardDescription>這段時間在 Trakt 給的季評分和電影評分</CardDescription>
            </CardHeader>
            <CardContent>
              {d.ratings.enough ? <RatingBars counts={d.ratings.counts} /> : <p className="text-sm text-muted-foreground">資料還不夠{d.ratings.total > 0 ? `（只有 ${d.ratings.total} 筆評分）` : ""}。</p>}
            </CardContent>
          </Card>
        </div>
      </div>

      <Card size="sm">
        <CardContent className="flex flex-wrap items-center gap-3 text-sm">
          <span className="text-muted-foreground">口味分析、風格雷達、類型與影人、大眾分數在 MovieHub（網站）上，app 不重算。</span>
          {view.member ? (
            <Button size="sm" variant="outline" onClick={() => api.statsOpenMoviehub().catch(() => undefined)} title={view.moviehub_url}>
              <ExternalLinkIcon /> 開啟 MovieHub 看完整統計
            </Button>
          ) : (
            <span className="text-xs text-muted-foreground">網站會員（設定裡存了裝置 token）才有這顆按鈕。</span>
          )}
        </CardContent>
      </Card>
    </div>
  );
}

function Stat({ label, sub, tone = "ok" }: { label: string; sub: (string | null)[]; tone?: "ok" | "warn" }) {
  const lines = sub.filter((s): s is string => !!s);
  return (
    <Card size="sm" data-slot="stat">
      <CardContent className="flex flex-col gap-0.5">
        <span className={cn("text-lg font-semibold", tone === "warn" && "text-destructive")}>{label}</span>
        {lines.map((l) => (
          <span key={l} className="text-xs text-muted-foreground">
            {l}
          </span>
        ))}
      </CardContent>
    </Card>
  );
}

/** One series, so one hue (the app's primary); a bar opens the plays it holds. */
export function Bars({ bars }: { bars: Bar[] }) {
  const [open, setOpen] = useState<number | null>(null);
  const heights = barHeights(bars);
  // the bar whose details are open, if the bars still have it (the range may have changed under it)
  const detail = openBar(bars, open);
  if (bars.length === 0 || bars.every((b) => b.count === 0)) return <p className="text-sm text-muted-foreground">這段時間沒有觀看紀錄。</p>;
  return (
    <div className="flex flex-col gap-2">
      <div className="flex h-28 items-end gap-0.5" role="list">
        {bars.map((b, i) => (
          <button
            key={b.start}
            type="button"
            role="listitem"
            className="group flex h-full flex-1 flex-col items-center justify-end gap-1"
            title={`${b.label}：${b.count} 集`}
            aria-label={`${b.label}：${b.count} 集`}
            aria-expanded={open === i}
            onClick={() => setOpen(open === i ? null : i)}
          >
            <span className="text-[10px] leading-none text-muted-foreground opacity-0 group-hover:opacity-100 group-aria-expanded:opacity-100">{b.count || ""}</span>
            <span className={cn("w-full rounded-t-[4px] bg-primary transition-colors", open === i ? "bg-primary" : "bg-primary/80 group-hover:bg-primary")} style={{ height: `${Math.max(heights[i], b.count ? 4 : 0)}%` }} />
            <span className={cn("w-full truncate text-center text-[10px] leading-none text-muted-foreground", bars.length > 16 && i % 2 === 1 && "invisible")}>{b.label}</span>
          </button>
        ))}
      </div>
      {detail && (
        <div className="rounded-lg border bg-muted/50 px-3 py-2 text-xs" data-slot="bar-details">
          <p className="font-medium">
            {detail.label}：{detail.count} 集
          </p>
          {detail.items.length > 0 ? (
            <ul className="mt-1 columns-2 gap-4 text-muted-foreground sm:columns-3">
              {detail.items.map((it, i) => (
                <li key={i} className="truncate">
                  {it}
                </li>
              ))}
            </ul>
          ) : (
            <p className="text-muted-foreground">這段時間沒看。</p>
          )}
          {detail.count > detail.items.length && <p className="mt-1 text-muted-foreground">只列前 {detail.items.length} 集。</p>}
        </div>
      )}
    </div>
  );
}

/** Ratings 1–10, one hue; the count sits over each bar. */
export function RatingBars({ counts }: { counts: number[] }) {
  const max = Math.max(1, ...counts);
  return (
    <div className="flex h-24 items-end gap-1" role="list" aria-label="評分分布">
      {counts.map((c, i) => (
        <div key={i} role="listitem" className="flex h-full flex-1 flex-col items-center justify-end gap-1" title={`${i + 1} 分：${c} 筆`}>
          <span className="text-[10px] leading-none text-muted-foreground">{c || ""}</span>
          <span className="w-full rounded-t-[4px] bg-primary/80" style={{ height: `${Math.round((c / max) * 100)}%` }} />
          <span className="text-[10px] leading-none text-muted-foreground">{i + 1}</span>
        </div>
      ))}
    </div>
  );
}
