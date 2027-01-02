import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { CheckIcon, ChevronDownIcon, ChevronLeftIcon, FolderIcon, FolderPlusIcon, PlayIcon, SearchIcon } from "lucide-react";
import { cn } from "cn";
import { DanmakuRecheckButton } from "@/components/danmaku-recheck";
import { EpisodeGrid } from "@/components/episode-grid";
import { HeroArt, HeroTitle } from "@/components/hero";
import { Notice, SectionTitle, titleLang } from "@/components/page";
import { PlanCard } from "@/components/plan-card";
import { SourcesPanel } from "@/components/sources-panel";
import { TheaterBlock } from "@/components/theater-block";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Segmented } from "@/components/ui/segmented";
import { NativeSelect } from "@/components/ui/select";
import { api, errorText } from "@/lib/api";
import { confirmPlan } from "@/lib/confirm";
import { cacheResume, type CacheResume, nextEpisode, type Playable, playables } from "@/lib/episodes";
import { MAP_STATUS, outcomeMessage, placementText, SHELF_LABEL, unreadableNote, workTitle } from "@/lib/format";
import { danmakuLabel, recheckMessage } from "@/lib/media";
import type { DanmakuView, PlayStarted, WorkMedia } from "@/lib/media-types";
import { useNav } from "@/lib/nav";
import { useSending } from "@/lib/sending";
import { shownFor, sourcesLoader, type ShownSources } from "@/lib/sources-loader";
import { useTheaterGen } from "@/lib/theater-identity";
import type { Candidate, EpisodeRow, Shelf, WorkDetail } from "@/lib/types";

type Run = (f: () => Promise<unknown>, ok?: string) => Promise<boolean>;

/** A video whose danmaku had several candidates: the owner picks one. */
function DanmakuConfirm({ view, locked, onPick }: { view: DanmakuView | null; locked: boolean; onPick: (mediaKey: string, episodeId: string) => void }) {
  const [pick, setPick] = useState<string | null>(null);
  if (!view || view.state !== "confirm" || view.candidates.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-2 text-sm">
      選一個彈幕
      <NativeSelect aria-label="彈幕候選" className="max-w-md" value={pick ?? ""} onChange={(e) => setPick(e.target.value || null)}>
        <option value="">（選一個）</option>
        {view.candidates.map((c) => (
          <option key={c.episode_id} value={c.episode_id}>
            {c.anime_title} {c.episode_title}
          </option>
        ))}
      </NativeSelect>
      <Button size="sm" variant="outline" disabled={locked || pick === null} onClick={() => pick !== null && onPick(view.media_key, pick)}>
        用這個
      </Button>
    </div>
  );
}

export const WorkPage = memo(function WorkPage({
  workId,
  liveWrite,
  onPlayStarted,
  onChange,
}: {
  workId: number;
  /** null = not known (app info not loaded): the confirm button stays disabled */
  liveWrite: boolean | null;
  onPlayStarted: (r: PlayStarted) => void;
  onChange: () => void;
}) {
  const { back, go } = useNav();
  const [d, setD] = useState<WorkDetail | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // nothing on this page can change while Trakt is being written to
  const sending = useSending();
  const locked = busy || sending;

  const [media, setMedia] = useState<WorkMedia | null>(null);
  const [resume, setResume] = useState<CacheResume>(new Map());
  // 選源 for one episode at a time; an answer is shown only for the work and
  // episode it was asked for, and only if it answers the latest request (H11)
  const [openEp, setOpenEp] = useState<number | null>(null);
  // the episode picked in the grid; null = the one to go on with
  const [pickedEp, setPickedEp] = useState<number | null>(null);
  const [sources, setSources] = useState<ShownSources | null>(null);
  const [sourcesMsg, setSourcesMsg] = useState<string | null>(null);
  const loader = useMemo(
    () => sourcesLoader((w, ep, refresh) => api.findSources(w, ep, refresh), setSources, (e) => setSourcesMsg(e === null ? null : errorText(e))),
    [],
  );

  // phase 3d: 放映廳 only for a member whose identity /me confirmed (§7.1). Review H4: the backend's
  // generation (read locally, followed on every identity change), not a key the page derives
  const theaterGen = useTheaterGen();

  const load = useCallback(() => {
    api.workDetail(workId).then(setD).catch((e) => setMsg(errorText(e)));
    api.workMedia(workId).then(setMedia).catch(() => undefined);
    api.statsDashboard("season", "shelf").then((v) => setResume(cacheResume(v.dashboard.resume, workId))).catch(() => undefined);
  }, [workId]);
  useEffect(load, [load]);
  // another work: nothing still on the way belongs here
  useEffect(() => {
    loader.cancel();
    setOpenEp(null);
    setPickedEp(null);
  }, [workId, loader]);

  const selectSources = useCallback((ep: number | null) => {
    setOpenEp(ep);
    if (ep === null) loader.cancel();
    else {
      setPickedEp(ep);
      loader.load(workId, ep);
    }
  }, [loader, workId]);
  const selectEpisode = useCallback((ep: number) => {
    setPickedEp(ep);
    setOpenEp((open) => {
      if (open !== null && open !== ep) loader.cancel();
      return open === ep ? open : null;
    });
  }, [loader]);

  const run: Run = useCallback(async (f, ok) => {
    setBusy(true);
    setMsg(null);
    try {
      const r = await f();
      if (typeof r === "string") setMsg(r);
      else if (ok) setMsg(ok);
      return true;
    } catch (e) {
      setMsg(errorText(e));
      return false;
    } finally {
      setBusy(false);
      load();
      onChange();
    }
  }, [load, onChange]);

  const play = useCallback(
    (p: Playable) => run(async () => onPlayStarted(await (p.kind === "file" ? api.playFile(p.id) : api.cachePlay(p.id)))),
    [run, onPlayStarted],
  );

  if (!d) return <p className="text-muted-foreground">{msg ?? "讀取中…"}</p>;
  const w = d.work;
  const prepare = () =>
    run(async () => {
      const p = await api.preparePlan(w.id);
      if (p.kind === "plan") return `已產生差異 #${p.plan.id}，在下面看過再確認。`;
      if (p.kind === "nothing_to_write") return `Trakt 上已經有了，不用寫。${p.notes.join(" ")}`;
      return p.reason;
    });
  const pastPlans = d.plans.filter((p) => p.plan.status !== "pending");
  const pendingPlans = d.plans.filter((p) => p.plan.status === "pending");

  const next = nextEpisode(d.episodes, resume);
  const selected = d.episodes.find((e) => e.ep === pickedEp) ?? next;
  const nextPlay = next ? playables(next, media?.episodes[String(next.ep)], media?.bt_enabled ?? false, resume).find((p) => p.ready) : undefined;
  const facts = [w.platform, w.air_date?.slice(0, 4), w.eps ? `${w.eps} 集` : "集數未定"].filter(Boolean).join(" · ");
  const shown = selected && openEp === selected.ep ? shownFor(sources, w.id, selected.ep) : null;

  const seen = d.episodes.filter((e) => e.watched).length;

  return (
    <div className="flex flex-col gap-10">
      <HeroArt work={w} className="[--shade-most:40%] [--shade-none:74%]" />
      <header className="flex flex-col">
        <Button variant="ghost" size="sm" className="-ml-3 w-fit" onClick={back}>
          <ChevronLeftIcon /> 返回
        </Button>
        <div className="flex flex-wrap items-end justify-between gap-x-12 gap-y-8 pt-[clamp(1.5rem,17vh,11rem)]">
          <div className="flex min-w-0 flex-1 basis-[34rem] flex-col">
            <HeroTitle lang={titleLang(w)}>{workTitle(w)}</HeroTitle>
            {w.name_cn && w.name !== w.name_cn && (
              <p lang="ja" className="mt-3 max-w-[44rem] text-foreground/75">
                {w.name}
              </p>
            )}
            <p className="mt-2 text-base text-foreground/75 tabular-nums">{facts}</p>
            <div className="mt-8 flex flex-wrap items-center gap-x-8 gap-y-4">
              {next && (
                <Button size="lg" className="h-13 px-7" disabled={nextPlay ? locked : busy} onClick={() => (nextPlay ? void play(nextPlay) : selectSources(next.ep))}>
                  {nextPlay ? <PlayIcon className="size-4! fill-current" /> : <SearchIcon />}
                  {nextPlay ? `${nextPlay.action} · 第 ${next.ep} 集` : `找第 ${next.ep} 集的來源`}
                </Button>
              )}
              <Segmented
                label="書架"
                value={w.shelf ?? ("" as Shelf)}
                disabled={locked}
                items={(["watching", "want", "watched"] as Shelf[]).map((s) => ({ value: s, label: SHELF_LABEL[s] }))}
                onChange={(s) => void run(() => api.setShelf(w.id, s))}
              />
              {/* the native select lies over the figure: its popup and keyboard stay the platform's */}
              <label className="group relative flex items-center gap-2.5 rounded-sm has-focus-visible:ring-2 has-focus-visible:ring-ring/60 has-focus-visible:ring-offset-4 has-focus-visible:ring-offset-background has-disabled:opacity-50">
                <span className="text-sm text-muted-foreground group-hover:text-foreground">{d.rating === null ? "還沒評分" : "你的評分"}</span>
                {d.rating !== null && <span className="num text-[2.5rem]">{d.rating}</span>}
                <select
                  aria-label="評分"
                  className="absolute inset-0 size-full opacity-0 [&>option]:bg-popover [&>option]:text-popover-foreground"
                  value={d.rating ?? ""}
                  disabled={locked}
                  onChange={(e) => void run(() => api.rateWork(w.id, e.target.value ? Number(e.target.value) : null), "評分已記在這台電腦，還沒寫到 Trakt。")}
                >
                  <option value="">還沒評分</option>
                  {[10, 9, 8, 7, 6, 5, 4, 3, 2, 1].map((n) => (
                    <option key={n} value={n}>
                      {n} 分
                    </option>
                  ))}
                </select>
              </label>
            </div>
          </div>
        </div>
      </header>
      {msg && <Notice>{msg}</Notice>}

      {pendingPlans.map((v) => (
        <PlanCard
          key={v.plan.id}
          view={v}
          liveWrite={liveWrite}
          busy={busy}
          onConfirm={(id, hash, mode) => void run(async () => outcomeMessage(await confirmPlan(mode, id, hash)))}
          onDiscard={(id) => void run(() => api.discardPlan(id))}
        />
      ))}

      <section className="flex flex-col gap-5">
        <SectionTitle>{seen > 0 ? `看過 ${seen} 集` : "集數"}</SectionTitle>
        {d.episodes.length === 0 && <p className="text-muted-foreground">還沒有集數資料。</p>}
        {selected && d.episodes.length > 1 && <EpisodeGrid episodes={d.episodes} media={media} resume={resume} selected={selected.ep} onSelect={selectEpisode} />}
        {selected && (
          <div data-slot="episode" className="mt-3 flex flex-col gap-5 border-t pt-6">
            <EpisodeControls
              key={selected.ep}
              episode={selected}
              workId={w.id}
              media={media}
              resume={resume}
              busy={busy}
              locked={locked}
              open={openEp === selected.ep}
              onSelectSources={selectSources}
              run={run}
              onPlay={play}
            />
            {openEp === selected.ep && (
              <div className="flex flex-col gap-3 border-t pt-5">
                {theaterGen !== null && (
                  <TheaterBlock
                    gen={theaterGen}
                    workId={w.id}
                    episode={selected.ep}
                    title={`${workTitle(w)} 第 ${selected.ep} 集`}
                    rule={d.mapping && d.mapping.kind === "show" ? { season: d.mapping.season, episodeStart: d.mapping.episode_start } : null}
                    locked={locked}
                    onStarted={onPlayStarted}
                  />
                )}
                {shown === null ? (
                  <p className="text-muted-foreground">{sourcesMsg ?? "搜尋你加的來源中…"}</p>
                ) : (
                  <SourcesPanel
                    list={shown.list}
                    btEnabled={media?.bt_enabled ?? false}
                    locked={locked}
                    onRefresh={() => loader.load(workId, shown.episode, true)}
                    onPlay={(c) =>
                      void run(async () => {
                        // the episode this list was asked for, nothing else
                        const r = await api.btPlay(shown.workId, shown.episode, c.release);
                        onPlayStarted(r);
                        return `開始用 BT 邊下邊播：${r.file_name}（播完就停止做種）`;
                      })
                    }
                  />
                )}
              </div>
            )}
          </div>
        )}
      </section>

      <div className="grid items-start gap-x-[clamp(2.5rem,5vw,5rem)] gap-y-10 min-[1180px]:grid-cols-2">
      <MappingCard key={w.id} detail={d} busy={locked} run={run} onPrepare={prepare} />

      <section className="flex flex-col gap-5 border-t pt-6">
        <SectionTitle>檔案</SectionTitle>
        {d.folders.length > 0 && (
          <ul className="-mt-2 flex flex-col divide-y">
            {d.folders.map((f) => (
              <li key={f.id} className="flex items-center gap-3 py-3">
                <FolderIcon aria-hidden="true" className="size-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 truncate" title={f.path}>
                  {f.path}
                </span>
              </li>
            ))}
          </ul>
        )}
        {d.other_files.length > 0 && <p className="text-xs text-muted-foreground">另有 {d.other_files.length} 個檔案認不出集數，在「書架 → 本機資料夾」可以看。</p>}
        <div className="flex flex-wrap gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={locked}
            onClick={async () => {
              const path = await api.pickFolder().catch(() => null);
              if (path)
                void run(async () => {
                  const r = await api.addFolder(path, w.id);
                  return `找到 ${r.files} 個影片檔，${r.with_episode} 個認出集數。${unreadableNote(r.unreadable)}`;
                });
            }}
          >
            <FolderPlusIcon /> 連結資料夾
          </Button>
        </div>
      </section>

      </div>

      {pastPlans.length > 0 && (
        <details className="group flex flex-col">
          <summary className="flex w-fit items-center gap-1.5 rounded-md text-muted-foreground outline-none hover:text-foreground focus-visible:ring-3 focus-visible:ring-ring/50">
            <ChevronDownIcon aria-hidden="true" className="size-4 -rotate-90 transition-transform group-open:rotate-0" />
            寫入紀錄（{pastPlans.length}）
          </summary>
          <div className="mt-4 flex flex-col gap-3">
            {pastPlans.map((v) => (
              <PlanCard key={v.plan.id} view={v} liveWrite={liveWrite} />
            ))}
          </div>
        </details>
      )}

      <Button
        size="sm"
        variant="ghost"
        className="-ml-3 w-fit text-destructive hover:text-destructive"
        disabled={locked}
        onClick={() => {
          if (!window.confirm("從書架移除這部作品？（本機紀錄會一起刪掉，Trakt 不受影響）")) return;
          void run(() => api.removeWork(w.id)).then((removed) => {
            if (removed) go({ page: "shelf" });
          });
        }}
      >
        從書架移除
      </Button>
    </div>
  );
});

// The selected episode: play it, mark it, find a source. A source search changes only the panel below.
const EpisodeControls = memo(function EpisodeControls({
  episode: e, workId, media, resume, busy, locked, open, onSelectSources, run, onPlay,
}: {
  episode: EpisodeRow;
  workId: number;
  media: WorkMedia | null;
  resume: CacheResume;
  busy: boolean;
  locked: boolean;
  open: boolean;
  onSelectSources: (ep: number | null) => void;
  run: Run;
  onPlay: (p: Playable) => void;
}) {
  const episodeMedia = media?.episodes[String(e.ep)];
  const view = episodeMedia?.danmaku ?? null;
  const [first, ...others] = playables(e, episodeMedia, media?.bt_enabled ?? false, resume);
  const danmaku = media?.danmaku_source.state === "ready" || view ? danmakuLabel(view, media?.danmaku_source) : null;
  const state = [first ? first.detail : "還沒有影片", first && !first.ready ? "BT 已關閉，到設定開啟後才能繼續" : null, danmaku].filter(Boolean).join(" · ");
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-3">
        <div className="flex min-w-0 flex-1 flex-col">
          <h3 className="text-base font-semibold">第 {e.ep} 集</h3>
          <p className="text-xs text-muted-foreground">{state}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {view && media?.danmaku_source.state === "ready" && (
            <DanmakuRecheckButton mediaKey={view.media_key} locked={locked} onRecheck={(k) => void run(async () => recheckMessage(await api.danmakuRecheck(k, workId, e.ep)))} />
          )}
          {e.watched ? (
            <span className="inline-flex items-center gap-1.5 px-2 text-xs text-muted-foreground">
              <CheckIcon aria-hidden="true" className="size-4" /> 看過
            </span>
          ) : (
            <Button size="sm" variant="ghost" disabled={locked} onClick={() => void run(() => api.markWatched(workId, e.ep))}>
              <CheckIcon /> 標記看過
            </Button>
          )}
          <Button size="sm" variant="outline" disabled={busy} aria-expanded={open} onClick={() => onSelectSources(open ? null : e.ep)}>
            <SearchIcon /> {open ? "收起來源" : "找來源"}
          </Button>
          {first && (
            <Button size="sm" title={first.title} disabled={locked || !first.ready} onClick={() => onPlay(first)}>
              <PlayIcon className="fill-current" /> {first.action}
            </Button>
          )}
        </div>
      </div>
      {others.length > 0 && (
        <ul aria-label="這一集的其他檔案" className="flex flex-col divide-y border-t">
          {others.map((p) => (
            <li key={`${p.kind}-${p.id}`} className="flex items-center gap-3 pt-2.5 pb-2.5 last:pb-0">
              <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground" title={p.title}>
                {p.kind === "file" ? p.title.split(/[\\/]/).pop() : p.title} · {p.detail}
              </span>
              <Button size="xs" variant="outline" title={p.title} disabled={locked || !p.ready} onClick={() => onPlay(p)}>
                <PlayIcon className="fill-current" /> {p.action}
              </Button>
            </li>
          ))}
        </ul>
      )}
      <DanmakuConfirm view={view} locked={locked} onPick={(k, id) => void run(() => api.danmakuPick(k, id), "已選定這一集的彈幕")} />
    </>
  );
});

/** How the work is matched on Trakt: one line, opened by itself only when it needs the owner. */
function MappingCard({ detail, busy, run, onPrepare }: { detail: WorkDetail; busy: boolean; run: Run; onPrepare: () => void }) {
  const w = detail.work;
  const m = detail.mapping;
  const [query, setQuery] = useState(w.name);
  const [results, setResults] = useState<Candidate[] | null>(null);
  const searchId = useRef(0);
  const [searchError, setSearchError] = useState<string | null>(null);
  const search = async () => {
    const id = ++searchId.current;
    setSearchError(null);
    setResults(null);
    try {
      const matches = await api.traktSearch(query);
      if (id === searchId.current) setResults(matches);
    } catch (e) {
      if (id === searchId.current) setSearchError(errorText(e));
    }
  };
  const [season, setSeason] = useState(m?.season ?? 1);
  const [start, setStart] = useState(m?.episode_start ?? 1);
  const status = m ? MAP_STATUS[m.status] : null;
  const settled = m?.status === "auto" || m?.status === "manual" || m?.status === "skip";
  const [toggled, setToggled] = useState<boolean | null>(null);
  const open = toggled ?? !settled;

  return (
    <section className="flex flex-col gap-5 border-t pt-6">
      <SectionTitle>Trakt</SectionTitle>
      <div className="flex flex-col">
        <div className="flex flex-wrap items-center gap-x-4 gap-y-3">
          <div className="flex min-w-0 flex-1 flex-col">
            <p className="truncate">{placementText(m)}</p>
            <p className={cn("text-xs", status?.tone === "warn" ? "text-warn" : "text-muted-foreground")}>{status?.label ?? "自動配對後才能同步"}</p>
          </div>
          <Button size="sm" variant="ghost" aria-expanded={open} onClick={() => setToggled(!open)}>
            {open ? "收起" : "調整對照"}
            <ChevronDownIcon className={cn("transition-transform", open && "rotate-180")} />
          </Button>
          <Button size="sm" variant="outline" disabled={busy} onClick={onPrepare}>
            檢查要寫入的項目
          </Button>
        </div>
        {open && (
          <div className="mt-5 flex flex-col gap-5 border-t pt-5">
            <div className="flex flex-col gap-1 text-xs text-muted-foreground">
              <p>自動對照到 Trakt；有疑問時會先請你確認，確認前不會寫入。</p>
              {m?.reasons?.map((r, i) => <p key={i}>{r}</p>)}
              {m?.kind === "show" && m.trakt_season_eps !== null && (
                <p>
                  Trakt 這一季 {m.trakt_season_eps} 集{m.airing ? `，還在播（已播 ${m.trakt_aired?.length ?? 0} 集）` : ""}
                </p>
              )}
            </div>
            <div className="flex flex-wrap gap-2">
              {m && m.status === "uncertain" && m.trakt_id && (
                <Button size="sm" disabled={busy} onClick={() => void run(() => api.confirmMapping(w.id, m.version), "已確認對照")}>
                  這個對照沒錯
                </Button>
              )}
              <Button size="sm" variant="outline" disabled={busy} onClick={() => void run(() => api.computeMapping(w.id, m?.status === "manual" || m?.status === "skip"), "對照已更新")}>
                {m ? "重新配對" : "自動配對"}
              </Button>
              {m && m.status !== "skip" && (
                <Button size="sm" variant="ghost" disabled={busy} onClick={() => void run(() => api.skipMapping(w.id), "這部作品不同步到 Trakt")}>
                  不同步這部
                </Button>
              )}
            </div>
            <div className="flex flex-col gap-3">
              <h3 className="font-semibold">手動指定</h3>
              <div className="flex flex-wrap items-end gap-3">
                <label className="flex min-w-56 flex-1 flex-col gap-1 text-xs text-muted-foreground">
                  Trakt 上的名稱
                  <Input
                    className="text-foreground"
                    value={query}
                    onChange={(e) => {
                      searchId.current++;
                      setQuery(e.target.value);
                      setResults(null);
                      setSearchError(null);
                    }}
                  />
                </label>
                <label className="flex w-20 flex-col gap-1 text-xs text-muted-foreground">
                  第幾季
                  <Input className="text-foreground" type="number" min={0} value={season} onChange={(e) => setSeason(Number(e.target.value))} />
                </label>
                <label className="flex w-24 flex-col gap-1 text-xs text-muted-foreground">
                  從第幾集起
                  <Input className="text-foreground" type="number" min={1} value={start} onChange={(e) => setStart(Number(e.target.value))} />
                </label>
                <Button variant="outline" disabled={busy || !query} onClick={search}>
                  <SearchIcon /> 搜尋 Trakt
                </Button>
              </div>
              {searchError && (
                <p role="alert" className="text-destructive">
                  {searchError}
                </p>
              )}
              <ul className="flex flex-col divide-y">
                {(results ?? m?.candidates.checked ?? []).map((c) => (
                  <li key={`${c.kind}-${c.trakt_id}`} className="flex items-center gap-3 py-2.5">
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span>
                        {c.title} {c.year ? `(${c.year})` : ""}
                      </span>
                      <span className="text-xs text-muted-foreground">
                        {c.kind === "movie" ? "電影" : "劇集"} #{c.trakt_id}
                        {"why" in c && ` · ${String((c as { why: string }).why)}`}
                      </span>
                    </span>
                    <Button
                      size="xs"
                      variant="outline"
                      disabled={busy}
                      onClick={() => void run(() => api.setManualMapping(w.id, c.kind, c.trakt_id, `${c.title}${c.year ? ` (${c.year})` : ""}`, season, start), "已手動指定對照")}
                    >
                      用這個
                    </Button>
                  </li>
                ))}
              </ul>
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
