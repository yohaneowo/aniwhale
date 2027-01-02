import { useCallback, useEffect, useRef, useState } from "react";
import { ExternalLinkIcon, RefreshCwIcon } from "lucide-react";
import { cn } from "cn";
import { HeroArt } from "@/components/hero";
import { Notice, PageHeader } from "@/components/page";
import { GenreRing, StyleRadar } from "@/components/taste";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Segmented, TEXT_TAB } from "@/components/ui/segmented";
import { NativeSelect } from "@/components/ui/select";
import { api, errorText } from "@/lib/api";
import type { AnimeStatistics } from "@/lib/member-types";
import { useNav } from "@/lib/nav";
import { useSending } from "@/lib/sending";
import { airedAsOfText, barHeights, boardNotice, compareText, episodesNote, openBar, pendingText, progressPercent, progressText, rangeDates, RANGES, refreshMessage, SCOPE_LABEL, stalledText, syncText, timeText } from "@/lib/stats";
import type { BoardFetch } from "@/lib/stats";
import type { Bar, DayRow, StatsRange, StatsScope, StatsView } from "@/lib/stats-types";
import { AXIS_LABEL, meansOf, ROLE_LABEL, styleTitle, useTaste } from "@/lib/taste";

const PANEL_KEY = "anime-desktop.stats-panel";
type Panel = "taste" | "board";

function storedPanel(): Panel {
  try {
    return window.localStorage.getItem(PANEL_KEY) === "board" ? "board" : "taste";
  } catch {
    return "taste";
  }
}

/**
 * 統計 (phase 3b, 方案一): the owner's Trakt history plus what the app keeps, computed in Rust
 * (crates/core/src/stats.rs); this page only shows it. The default range is 本季, the default
 * scope the mapped works on the shelf. Nothing here writes to Trakt.
 *
 * A website member also has 觀影風格, the website's own sums of everything ever watched, and sees it first.
 */
export function StatsPage() {
  const [range, setRange] = useState<StatsRange>("season");
  const [scope, setScope] = useState<StatsScope>("shelf");
  const [view, setView] = useState<StatsView | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // the newest `stats_dashboard` request for the selection in the toolbar: on its way, failed (and why), or answered
  const [fetch, setFetch] = useState<BoardFetch>({ state: "loading" });
  const sending = useSending();
  const [panel, setPanel] = useState<Panel>(storedPanel);
  const { taste, busy: tasteBusy, reload } = useTaste();
  const pickPanel = (next: Panel) => {
    setPanel(next);
    try {
      window.localStorage.setItem(PANEL_KEY, next);
    } catch {
      /* private mode: the choice lasts until reload */
    }
  };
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

  // 3b fix 2 (review 2, H2): what the board below is of comes from one source — its own dashboard, whose
  // range and scope the backend echoed — never from the toolbar; the line above it (loading, failed,
  // a failed re-read) is derived from that against the selection, so numbers of another period are
  // named as such whatever happened to the request (before fix 2 a failed read dropped the mark and
  // left 本季's board under a selected 本週)
  const shown = view ? { range: view.dashboard.range, scope: view.dashboard.scope } : null;
  const notice = boardNotice(fetch, { range, scope }, shown);

  const site = taste?.statistics;
  const failed = taste?.error;
  const tabs = (site || failed) && (
    <Segmented
      label="統計"
      className="on-art"
      value={panel}
      onChange={pickPanel}
      items={[
        { value: "taste", label: "觀影風格" },
        { value: "board", label: "追番進度" },
      ]}
    />
  );
  const page = "flex flex-col gap-6 pt-[clamp(0rem,6vh,4rem)]";
  const art = view && <StatsArt days={view.dashboard.days} />;
  if (panel === "taste" && !taste) return <div className={page}>{art}</div>;
  if (panel === "taste" && tabs)
    return (
      <div className={page}>
        {art}
        <PageHeader title={site?.anime ? styleTitle(site.anime.style).title : "觀影風格"} note={site?.anime && <StyleNote style={site.anime.style} />}>
          <Button size="icon-sm" variant="ghost" aria-label="重整" disabled={tasteBusy} title="讀網站上最新的統計" onClick={reload}>
            <RefreshCwIcon className={cn(tasteBusy && "animate-spin")} />
          </Button>
          {tabs}
        </PageHeader>
        {failed && <Notice>{site ? `讀不到網站，先顯示上次的數字：${failed}` : `讀不到網站的統計：${failed}`}</Notice>}
        {site?.anime && <TasteBoard anime={site.anime} syncedAt={site.synced_at} />}
        {site && !site.anime && (
          <div className="flex flex-wrap items-center gap-x-6 gap-y-3 text-sm">
            <span className="text-muted-foreground">{site.synced_at ? "網站上還沒有動漫的觀看紀錄。" : "網站還在整理你的觀看紀錄，過一會再來看。"}</span>
            <WebsiteButton />
          </div>
        )}
      </div>
    );

  return (
    <div className={page}>
      {art}
      <PageHeader title="統計" note={view && <span className="min-h-7 text-xs text-muted-foreground">{syncText(view.dashboard.sync)}</span>}>
        {tabs}
      </PageHeader>
      <div className="flex flex-wrap items-center gap-3">
        <div role="tablist" aria-label="時間範圍" className="mr-4 inline-flex h-9 items-center gap-6">
          {RANGES.map((r) => (
            <button key={r.range} type="button" role="tab" aria-selected={range === r.range} className={TEXT_TAB} onClick={() => setRange(r.range)}>
              {r.label}
            </button>
          ))}
        </div>
        <NativeSelect aria-label="統計哪些作品" value={scope} onChange={(e) => setScope(e.target.value as StatsScope)}>
          {(["shelf", "all_trakt"] as const).map((v) => (
            <option key={v} value={v}>
              {SCOPE_LABEL[v]}
            </option>
          ))}
        </NativeSelect>
        <Button size="icon-sm" variant="ghost" aria-label="重整" disabled={busy || sending} title="問 Trakt 有沒有新的紀錄（只讀，不寫）" onClick={() => refresh(true)}>
          <RefreshCwIcon className={cn(busy && "animate-spin")} />
        </Button>
      </div>
      {msg && <Notice>{msg}</Notice>}
      {notice && (
        <div role="status" data-slot="stale" data-reason={notice.reason} className={cn("flex flex-wrap items-center gap-3 border-l-2 py-1 pl-4 text-xs", notice.reason === "failed" ? "border-destructive text-destructive" : "border-foreground/60 text-muted-foreground")}>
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
          <StatsBoard view={view} moviehub={!site?.anime} />
        </div>
      )}
    </div>
  );
}

/** The cover of what was watched last. */
function StatsArt({ days }: { days: DayRow[] }) {
  const last = [...days].reverse().flatMap((d) => d.works).find((w) => w.work_id !== null)?.work_id;
  const [covers, setCovers] = useState<ReadonlyMap<number, string>>(new Map());
  useEffect(() => {
    let active = true;
    api.shelf().then((v) => active && setCovers(new Map(v.map((it) => [it.work.id, it.work.image_url])))).catch(() => undefined);
    return () => {
      active = false;
    };
  }, []);
  return last == null ? null : <HeroArt work={{ id: last, image_url: covers.get(last) ?? "" }} className="h-[70dvh] min-h-[34rem] [--shade-most:42%] [--shade-none:92%]" />;
}

function StyleNote({ style }: { style: AnimeStatistics["style"] }) {
  const { top } = styleTitle(style);
  return top.length > 0 && <p className="min-h-7 text-base">最突出：{top.map((a) => AXIS_LABEL[a]).join("、")}</p>;
}

/** 觀影風格: the anime part of the website's 觀影統計, everything ever watched. */
export function TasteBoard({ anime, syncedAt }: { anime: AnimeStatistics; syncedAt: string | null }) {
  const means = meansOf(anime);
  const c = anime.compared;
  const above = c && Math.round((c.above / c.count) * 100);
  return (
    <div className="flex animate-in flex-col gap-8 duration-400 fade-in" data-slot="taste-board">
      <div className="flex flex-wrap gap-x-[clamp(2.5rem,5.5vw,6rem)] gap-y-8 pt-2">
        <Stat label={`看過 ${anime.watched} 部動漫`} value={anime.watched} unit="部動漫" />
        <Stat label={`${anime.episodes} 集次`} value={anime.episodes} unit="集次" />
        {means.mine && <Stat label={`均分 ${means.mine}${means.bangumi ? `，Bangumi ${means.bangumi}` : ""}`} value={means.mine} unit={means.bangumi ? `均分，Bangumi ${means.bangumi}` : "均分"} title={c ? `${c.count} 部在 Bangumi 也有分數的作品` : undefined} />}
        {c && <Stat label={`${above}% 評分高於 Bangumi`} value={`${above}%`} unit="評分高於 Bangumi" title={`${c.count} 部裡有 ${c.above} 部`} />}
      </div>
      <div className="grid gap-x-[clamp(2.5rem,4vw,4rem)] gap-y-10 lg:grid-cols-3">
        <Card>
          <CardHeader>
            <CardTitle>類型</CardTitle>
          </CardHeader>
          <CardContent>{anime.genres.length > 0 ? <GenreRing genres={anime.genres} className="mx-auto w-full max-w-[26rem]" /> : <p className="text-sm text-muted-foreground">還沒有類型資料。</p>}</CardContent>
        </Card>
        <Card>
          <CardHeader>
            <CardTitle>風格雷達</CardTitle>
          </CardHeader>
          <CardContent>
            <StyleRadar style={anime.style} className="mx-auto w-full max-w-[26rem]" />
          </CardContent>
        </Card>
        <div className="flex flex-col gap-8">
          <Card>
            <CardHeader>
              <CardTitle>評分分布</CardTitle>
            </CardHeader>
            <CardContent>{anime.rated > 0 ? <RatingBars counts={anime.distribution} /> : <p className="text-sm text-muted-foreground">還沒有評分。</p>}</CardContent>
          </Card>
          {anime.favourites.length > 0 && (
            <Card>
              <CardHeader>
                <CardTitle>偏愛的人和公司</CardTitle>
              </CardHeader>
              <CardContent>
                <ul className="flex flex-col gap-2 text-sm">
                  {anime.favourites.map((f) => (
                    <li key={f.role} className="grid grid-cols-[1fr_1fr_auto] items-baseline gap-4">
                      <span lang="ja" className="truncate" title={f.name}>
                        {f.name}
                      </span>
                      <span className="truncate text-muted-foreground">
                        {ROLE_LABEL[f.role] ?? ""}，{f.count} 部
                      </span>
                      <span className="num text-xl" title="你給這些作品的平均分">
                        {f.average.toFixed(1)}
                      </span>
                    </li>
                  ))}
                </ul>
              </CardContent>
            </Card>
          )}
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-x-6 gap-y-3 border-t pt-5 text-sm">
        <span className="text-muted-foreground">來自網站的觀影統計，只算動漫影集{syncedAt && `，${timeText(syncedAt)} 更新`}。</span>
        <WebsiteButton />
      </div>
    </div>
  );
}

function WebsiteButton() {
  return (
    <Button size="sm" variant="outline" onClick={() => api.statsOpenMoviehub().catch(() => undefined)}>
      <ExternalLinkIcon /> 在網站上看完整統計
    </Button>
  );
}

/** The dashboard itself (what the tests render). `moviehub`: point to the website's page below it. */
export function StatsBoard({ view, moviehub = true }: { view: StatsView; moviehub?: boolean }) {
  const d = view.dashboard;
  const { go } = useNav();
  const rangeLabel = RANGES.find((r) => r.range === d.range)?.label ?? "";
  return (
    <div className="flex flex-col gap-12" data-slot="stats-board">
      <p className="-mb-6 text-xs text-foreground/70">
        {rangeLabel}（{rangeDates(d.since, d.until)}）· {SCOPE_LABEL[d.scope]} · 以 Trakt 的觀看紀錄為準，還沒寫進去的另外標示
      </p>

      <div className="flex flex-wrap gap-x-[clamp(2.5rem,5.5vw,6rem)] gap-y-8">
        <Stat label={`看了 ${d.episodes.distinct} 集`} value={d.episodes.distinct} unit="集" sub={[compareText(d.episodes.distinct, d.episodes.previous, d.previous_label), episodesNote(d.episodes.rewatches, d.episodes.movies)]} />
        <Stat label={`在追 ${d.watching} 部`} value={d.watching} unit="部在追" sub={[`想看 ${d.want} 部`]} />
        <Stat label={`追完 ${d.finished} 部`} value={d.finished} unit="部追完" sub={[compareText(d.finished, d.finished_previous, d.previous_label)]} />
        {d.pending_sync > 0 ? (
          <Stat label={pendingText(d.pending_sync, d.unmapped)} value={d.pending_sync} unit="集待同步" sub={["到「待確認寫入」處理", d.unmapped > 0 ? `${d.unmapped} 部待對照，到作品頁完成` : null]} />
        ) : d.unmapped > 0 ? (
          <Stat label={pendingText(0, d.unmapped)} value={d.unmapped} unit="部待對照" sub={["到作品頁完成對照"]} />
        ) : null}
      </div>

      <Card>
        <CardHeader>
          <CardTitle>{d.range === "week" ? "每天集數" : d.range === "season" ? "每週集數" : d.range === "year" ? "每月集數" : "每年集數"}</CardTitle>
          <CardDescription>重看也算一次，點長條看明細</CardDescription>
        </CardHeader>
        <CardContent>
          <Bars key={`${d.range}:${d.scope}`} bars={d.bars} />
        </CardContent>
      </Card>

      <div className="grid gap-x-[clamp(2.5rem,5vw,5rem)] gap-y-12 lg:grid-cols-2">
        <Card>
          <CardHeader>
            <CardTitle>追番進度</CardTitle>
          </CardHeader>
          <CardContent>
            {d.progress.length === 0 ? (
              <p className="text-sm text-muted-foreground">「在看」的書架上沒有作品。</p>
            ) : (
              <ul className="flex flex-col gap-4 text-sm">
                {d.progress.map((p) => {
                  const pct = progressPercent(p);
                  return (
                    <li key={p.work_id} className="flex flex-col gap-2">
                      <div className="flex items-center gap-2">
                        <button type="button" className="min-w-0 flex-1 truncate text-left font-medium outline-none hover:underline focus-visible:ring-3 focus-visible:ring-ring/50" onClick={() => go({ page: "work", workId: p.work_id })}>
                          {p.title}
                        </button>
                        <span className={cn("text-xs", p.counted ? "text-muted-foreground" : "text-warn")} title={airedAsOfText(p) ?? undefined}>
                          {progressText(p)}
                        </span>
                      </div>
                      <div className="flex h-0.5 w-full bg-foreground/15" aria-hidden="true">
                        <div className={cn("h-full", p.counted ? "bg-tint" : "bg-muted-foreground/40")} style={{ width: `${pct.watched}%` }} />
                        {pct.pending > 0 && <div className="h-full bg-tint/45" style={{ width: `${pct.pending}%` }} title="待同步" />}
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </CardContent>
        </Card>

        <div className="flex flex-col gap-12">
          <Card>
            <CardHeader>
              <CardTitle>停滯中</CardTitle>
              <CardDescription>超過 14 天沒看</CardDescription>
            </CardHeader>
            <CardContent>
              {d.stalled.length === 0 ? (
                <p className="text-sm text-muted-foreground">沒有停滯的作品。</p>
              ) : (
                <ul className="flex flex-col divide-y text-sm">
                  {d.stalled.map((s) => (
                    <li key={s.work_id} className="flex items-center gap-2 py-1.5">
                      <button type="button" className="min-w-0 flex-1 truncate text-left font-medium outline-none hover:underline focus-visible:ring-3 focus-visible:ring-ring/50" onClick={() => go({ page: "work", workId: s.work_id })}>
                        {s.title}
                      </button>
                      <span className="text-xs text-muted-foreground">{stalledText(s)}</span>
                    </li>
                  ))}
                </ul>
              )}
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>評分分布</CardTitle>
            </CardHeader>
            <CardContent>
              {d.ratings.enough ? <RatingBars counts={d.ratings.counts} /> : <p className="text-sm text-muted-foreground">資料還不夠{d.ratings.total > 0 ? `（只有 ${d.ratings.total} 筆評分）` : ""}。</p>}
            </CardContent>
          </Card>
        </div>
      </div>

      {moviehub && <Card>
        <CardContent className="flex flex-wrap items-center gap-x-6 gap-y-3">
          <span className="text-muted-foreground">口味分析、風格雷達和影人統計在 MovieHub 網站上。</span>
          {view.member ? (
            <Button size="sm" variant="outline" onClick={() => api.statsOpenMoviehub().catch(() => undefined)} title={view.moviehub_url}>
              <ExternalLinkIcon /> 開啟 MovieHub 看完整統計
            </Button>
          ) : (
            <Button size="sm" variant="outline" onClick={() => go({ page: "member" })}>
              登入網站會員後可開啟
            </Button>
          )}
        </CardContent>
      </Card>}
    </div>
  );
}

/** A large figure; `label` says it in one go for screen readers. */
function Stat({ label, value, unit, sub = [], title }: { label: string; value: number | string; unit: string; sub?: (string | null)[]; title?: string }) {
  return (
    <div data-slot="stat" title={title} className="flex flex-col gap-3">
      <p>
        <span className="sr-only">{label}</span>
        <span aria-hidden="true" className="flex items-baseline gap-2.5">
          <span className="num text-[clamp(3rem,4.9vw,5.25rem)]">{typeof value === "number" ? value.toLocaleString("en-US") : value}</span>
          <span>{unit}</span>
        </span>
      </p>
      <p className="flex flex-col text-xs text-foreground/70">
        {sub.filter((l) => !!l).map((l) => (
          <span key={l}>{l}</span>
        ))}
      </p>
    </div>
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
      <div className="flex h-44 items-end gap-[clamp(0.125rem,0.7vw,0.75rem)]" role="list">
        {bars.map((b, i) => (
          <button
            key={b.start}
            type="button"
            role="listitem"
            className="group flex h-full min-w-0 flex-1 flex-col items-center justify-end gap-2 outline-none focus-visible:ring-2 focus-visible:ring-ring/60"
            title={`${b.label}：${b.count} 集`}
            aria-label={`${b.label}：${b.count} 集`}
            aria-expanded={open === i}
            onClick={() => setOpen(open === i ? null : i)}
          >
            <span className="text-xs leading-none text-foreground tabular-nums opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100 group-aria-expanded:opacity-100">{b.count || "0"}</span>
            <span className="flex min-h-0 w-full flex-1 items-end justify-center"><span className={cn("w-full max-w-2 transition-colors", b.count > 0 && "min-h-0.5", open === i ? "bg-tint" : "bg-tint/45 group-hover:bg-tint")} style={{ height: `${Math.max(heights[i], b.count ? 4 : 0)}%` }} /></span>
            <span className={cn("w-full truncate text-center text-xs leading-none text-muted-foreground", bars.length > 16 && i % 2 === 1 && "invisible")}>{b.label}</span>
          </button>
        ))}
      </div>
      {detail && (
        <div className="border-t pt-4 text-xs" data-slot="bar-details">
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
    <div className="flex h-36 items-end gap-1" role="list" aria-label="評分分布">
      {counts.map((c, i) => (
        <div key={i} role="listitem" className="flex h-full flex-1 flex-col items-center justify-end gap-1" title={`${i + 1} 分：${c} 筆`}>
          <span className="text-xs leading-none text-muted-foreground">{c || ""}</span>
          <span className={cn("w-2", c > 0 && "min-h-0.5", c === max ? "bg-tint" : "bg-tint/45")} style={{ height: `${Math.round((c / max) * 100)}%` }} />
          <span className="text-xs leading-none text-muted-foreground">{i + 1}</span>
        </div>
      ))}
    </div>
  );
}
