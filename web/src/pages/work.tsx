import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeftIcon, CheckIcon, FolderPlusIcon, PlayIcon, SearchIcon } from "lucide-react";
import { PlanCard } from "@/components/plan-card";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { api, errorText } from "@/lib/api";
import { confirmPlan } from "@/lib/confirm";
import { formatTime, MAP_STATUS, outcomeMessage, placementText, SHELF_LABEL, unreadableNote, workTitle } from "@/lib/format";
import { useNav } from "@/lib/nav";
import { useSending } from "@/lib/sending";
import type { Candidate, EpisodeRow, Shelf, WorkDetail } from "@/lib/types";
import { SourcesPanel } from "@/components/sources-panel";
import { DanmakuRecheckButton } from "@/components/danmaku-recheck";
import { danmakuLabel, danmakuSourceLabel, episodeSources, recheckMessage } from "@/lib/media";
import type { DanmakuView, PlayStarted, WorkMedia } from "@/lib/media-types";
import { shownFor, sourcesLoader, type ShownSources } from "@/lib/sources-loader";
import { TheaterBlock } from "@/components/theater-block";
import { useTheaterGen } from "@/lib/theater-identity";

/** A video whose danmaku had several candidates: the owner picks one. */
function DanmakuConfirm({ view, locked, onPick }: { view: DanmakuView | null; locked: boolean; onPick: (mediaKey: string, episodeId: string) => void }) {
  const [pick, setPick] = useState<string | null>(null);
  if (!view || view.state !== "confirm" || view.candidates.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-2 pl-16 text-xs">
      彈幕候選
      <select className="h-7 rounded-lg border bg-background px-2" value={pick ?? ""} onChange={(e) => setPick(e.target.value || null)}>
        <option value="">（選一個）</option>
        {view.candidates.map((c) => (
          <option key={c.episode_id} value={c.episode_id}>
            {c.anime_title} {c.episode_title}
          </option>
        ))}
      </select>
      <Button size="xs" variant="outline" disabled={locked || pick === null} onClick={() => pick !== null && onPick(view.media_key, pick)}>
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
  // 選源 for one episode at a time; an answer is shown only for the work and
  // episode it was asked for, and only if it answers the latest request (H11)
  const [openEp, setOpenEp] = useState<number | null>(null);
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
  }, [workId]);
  useEffect(load, [load]);
  // another work: nothing still on the way belongs here
  useEffect(() => {
    loader.cancel();
    setOpenEp(null);
  }, [workId, loader]);

  const selectSources = useCallback((ep: number | null) => {
    setOpenEp(ep);
    if (ep === null) loader.cancel();
    else loader.load(workId, ep);
  }, [loader, workId]);

  const run = useCallback(async (f: () => Promise<unknown>, ok?: string) => {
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

  if (!d) return <p className="text-sm text-muted-foreground">{msg ?? "讀取中…"}</p>;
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

  return (
    <div className="flex flex-col gap-4">
      <button type="button" className="flex w-fit items-center gap-1 text-sm text-muted-foreground hover:text-foreground" onClick={back}>
        <ArrowLeftIcon className="size-4" /> 返回
      </button>
      <div className="flex gap-4">
        <div className="hidden aspect-[3/4] w-36 shrink-0 overflow-hidden rounded-lg border bg-muted sm:block">
          {w.image_url && <img src={w.image_url} alt="" className="size-full object-cover" />}
        </div>
        <div className="flex min-w-0 flex-1 flex-col gap-2">
          <h1 className="text-xl font-semibold">{workTitle(w)}</h1>
          {w.name_cn && <p className="text-sm text-muted-foreground">{w.name}</p>}
          <p className="text-sm text-muted-foreground">
            {[w.platform, w.air_date, w.eps ? `${w.eps} 集` : "集數未定", w.bgm_id ? `Bangumi #${w.bgm_id}` : ""].filter(Boolean).join(" · ")}
          </p>
          <div className="flex flex-wrap items-center gap-2 text-sm">
            書架
            {(["watching", "want", "watched"] as Shelf[]).map((s) => (
              <Button key={s} size="sm" variant={w.shelf === s ? "default" : "outline"} disabled={locked} onClick={() => run(() => api.setShelf(w.id, s))}>
                {SHELF_LABEL[s]}
              </Button>
            ))}
            <span className="ml-2">評分</span>
            <select
              className="h-7 rounded-lg border bg-background px-2"
              value={d.rating ?? ""}
              disabled={locked}
              onChange={(e) => run(() => api.rateWork(w.id, e.target.value ? Number(e.target.value) : null), "評分已記在本機；要寫到 Trakt 請產生差異。")}
            >
              <option value="">（沒有）</option>
              {[10, 9, 8, 7, 6, 5, 4, 3, 2, 1].map((n) => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
          </div>
          <div className="flex flex-wrap gap-2">
            <Button size="sm" disabled={locked} onClick={prepare}>
              產生 Trakt 差異（試跑）
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={locked}
              onClick={() => {
                if (!window.confirm("從書架移除這部作品？（本機紀錄會一起刪掉，Trakt 不受影響）")) return;
                run(() => api.removeWork(w.id)).then((removed) => {
                  if (removed) go({ page: "shelf" });
                });
              }}
            >
              從書架移除
            </Button>
          </div>
        </div>
      </div>
      {msg && (
        <p role="status" className="rounded-lg border px-3 py-2 text-sm">
          {msg}
        </p>
      )}

      {pendingPlans.map((v) => (
        <PlanCard
          key={v.plan.id}
          view={v}
          liveWrite={liveWrite}
          busy={busy}
          onConfirm={(id, hash, mode) => run(async () => outcomeMessage(await confirmPlan(mode, id, hash)))}
          onDiscard={(id) => run(() => api.discardPlan(id))}
        />
      ))}

      <MappingCard key={w.id} detail={d} busy={locked} run={run} />

      <Card>
        <CardHeader>
          <CardTitle>集數與本機檔案</CardTitle>
          <CardDescription>
            用 mpv 播放；看到 80% 以上算看完，會產生待確認的 Trakt 差異（不會自己寫）。
          </CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 text-sm">
          <div className="flex flex-wrap gap-2">
            <Button
              size="sm"
              variant="outline"
              disabled={locked}
              onClick={async () => {
                const path = await api.pickFolder().catch(() => null);
                if (path) run(async () => {
                  const r = await api.addFolder(path, w.id);
                  return `找到 ${r.files} 個影片檔，${r.with_episode} 個認出集數。${unreadableNote(r.unreadable)}`;
                });
              }}
            >
              <FolderPlusIcon /> 加入這部作品的資料夾
            </Button>
            {d.folders.map((f) => (
              <Badge key={f.id} variant="outline" className="font-mono">
                {f.path}
              </Badge>
            ))}
          </div>
          {d.episodes.length === 0 && <p className="text-muted-foreground">還沒有集數資料。</p>}
          {media && (
            <p className="text-xs text-muted-foreground">
              {media.bt_enabled ? "BT：已開啟" : "BT：關閉（設定 → BT 與選源；關閉時只能播本機檔和已下載完的快取）"} · {danmakuSourceLabel(media.danmaku_source)}
            </p>
          )}
          <ul className="flex flex-col divide-y">
            {d.episodes.map((e) => (
              <li key={e.ep} className="flex flex-col gap-1 py-1.5">
                <EpisodeControls
                  episode={e}
                  workId={w.id}
                  media={media}
                  busy={busy}
                  locked={locked}
                  open={openEp === e.ep}
                  onSelectSources={selectSources}
                  run={run}
                  onPlayStarted={onPlayStarted}
                />
                {openEp === e.ep &&
                  (() => {
                    const shown = shownFor(sources, w.id, e.ep);
                    return (
                      <div className="flex flex-col gap-2">
                        {theaterGen !== null && (
                          <TheaterBlock
                            gen={theaterGen}
                            workId={w.id}
                            episode={e.ep}
                            title={`${workTitle(w)} 第 ${e.ep} 集`}
                            rule={d.mapping && d.mapping.kind === "show" ? { season: d.mapping.season, episodeStart: d.mapping.episode_start } : null}
                            locked={locked}
                            onStarted={onPlayStarted}
                          />
                        )}
                        {shown === null ? (
                          <p className="text-xs text-muted-foreground">{sourcesMsg ?? "搜尋你加的來源中…"}</p>
                        ) : (
                          <SourcesPanel
                            list={shown.list}
                            btEnabled={media?.bt_enabled ?? false}
                            locked={locked}
                            onRefresh={() => loader.load(workId, shown.episode, true)}
                            onPlay={(c) =>
                              run(async () => {
                                // the episode this list was asked for, nothing else
                                const r = await api.btPlay(shown.workId, shown.episode, c.release);
                                onPlayStarted(r);
                                return `開始用 BT 邊下邊播：${r.file_name}（播完就停止做種）`;
                              })
                            }
                          />
                        )}
                      </div>
                    );
                  })()}
              </li>
            ))}
          </ul>
          {d.other_files.length > 0 && (
            <p className="text-xs text-muted-foreground">另有 {d.other_files.length} 個檔案認不出集數（到「本機影片」可以看）。</p>
          )}
        </CardContent>
      </Card>

      {pastPlans.length > 0 && (
        <section className="flex flex-col gap-2">
          <h2 className="font-medium">這部作品的寫入紀錄</h2>
          {pastPlans.map((v) => (
            <PlanCard key={v.plan.id} view={v} liveWrite={liveWrite} />
          ))}
        </section>
      )}
    </div>
  );
});

// Source requests change the panel below the controls. Only the toggled rows change their open state.
const EpisodeControls = memo(function EpisodeControls({
  episode: e, workId, media, busy, locked, open, onSelectSources, run, onPlayStarted,
}: {
  episode: EpisodeRow;
  workId: number;
  media: WorkMedia | null;
  busy: boolean;
  locked: boolean;
  open: boolean;
  onSelectSources: (ep: number | null) => void;
  run: (f: () => Promise<unknown>, ok?: string) => void;
  onPlayStarted: (r: PlayStarted) => void;
}) {
  const episodeMedia = media?.episodes[String(e.ep)];
  const view = episodeMedia?.danmaku ?? null;
  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <span className="w-16 shrink-0">第 {e.ep} 集</span>
        {e.watched ? (
          <Badge variant="secondary">
            <CheckIcon /> 看過
          </Badge>
        ) : (
          <Button size="xs" variant="ghost" disabled={locked} onClick={() => run(() => api.markWatched(workId, e.ep))}>
            標記看過
          </Button>
        )}
        {e.files.map((f) => (
          <Button
            key={f.id}
            size="xs"
            variant="outline"
            title={f.path}
            disabled={locked}
            onClick={() =>
              run(async () => {
                const r = await api.playFile(f.id);
                onPlayStarted(r);
              })
            }
          >
            <PlayIcon />
            {f.position_sec && f.percent !== null && f.percent < 95 ? `從 ${formatTime(f.position_sec)} 繼續` : "播放"}
          </Button>
        ))}
        {(episodeMedia?.bt ?? []).map((b) => (
          <Button
            key={`bt-${b.id}`}
            size="xs"
            variant="outline"
            title={b.title}
            disabled={locked || (!b.finished && !media?.bt_enabled)}
            onClick={() =>
              run(async () => {
                const r = await api.cachePlay(b.id);
                onPlayStarted(r);
              })
            }
          >
            <PlayIcon />
            {b.finished ? "播放快取" : "繼續（BT）"}
          </Button>
        ))}
        <Button size="xs" variant="ghost" disabled={busy} onClick={() => onSelectSources(open ? null : e.ep)}>
          <SearchIcon /> {open ? "收起來源" : "找來源"}
        </Button>
        <span className="flex flex-wrap gap-1">
          {episodeSources(e.files, episodeMedia).map((s, i) => (
            <Badge key={i} variant="outline">
              {s}
            </Badge>
          ))}
          <Badge variant="secondary">{danmakuLabel(view, media?.danmaku_source)}</Badge>
          {view && media?.danmaku_source.state === "ready" && (
            <DanmakuRecheckButton
              mediaKey={view.media_key}
              locked={locked}
              onRecheck={(k) => run(async () => recheckMessage(await api.danmakuRecheck(k, workId, e.ep)))}
            />
          )}
        </span>
      </div>
      <DanmakuConfirm view={view} locked={locked} onPick={(k, id) => run(() => api.danmakuPick(k, id), "已選定這一集的彈幕")} />
    </>
  );
});

function MappingCard({ detail, busy, run }: { detail: WorkDetail; busy: boolean; run: (f: () => Promise<unknown>, ok?: string) => void }) {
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

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex flex-wrap items-center gap-2">
          作品對照（Bangumi → Trakt）
          {status && <Badge variant={status.tone === "warn" ? "destructive" : "outline"}>{status.label}</Badge>}
        </CardTitle>
        <CardDescription>以播出日期配對為主，Fribb 對照表只當候選。有疑問一律要你確認，確認前不會寫入：兩者不一致、日期候選不只一個、對照表無法核實、集數對不上、播出狀態不明，以及 S0、OVA/WEB、分割季。</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <p>{placementText(m)}</p>
        {m?.reasons && m.reasons.length > 0 && (
          <ul className="text-xs text-muted-foreground">
            {m.reasons.map((r, i) => (
              <li key={i}>・{r}</li>
            ))}
          </ul>
        )}
        {m?.kind === "show" && m.trakt_season_eps !== null && (
          <p className="text-xs text-muted-foreground">
            Trakt 這一季 {m.trakt_season_eps} 集{m.airing ? `，還在播（已播 ${m.trakt_aired?.length ?? 0} 集）` : ""}
          </p>
        )}
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" disabled={busy} onClick={() => run(() => api.computeMapping(w.id, m?.status === "manual" || m?.status === "skip"), "對照已更新")}>
            {m ? "重新配對" : "自動配對"}
          </Button>
          {m && m.status === "uncertain" && m.trakt_id && (
            <Button size="sm" disabled={busy} onClick={() => run(() => api.confirmMapping(w.id, m.version), "已確認對照")}>
              這個對照沒錯，確認
            </Button>
          )}
          {m && m.status !== "skip" && (
            <Button size="sm" variant="ghost" disabled={busy} onClick={() => run(() => api.skipMapping(w.id), "這部作品不同步到 Trakt")}>
              不同步這部
            </Button>
          )}
        </div>
        <details className="text-sm">
          <summary className="cursor-pointer text-muted-foreground">手動指定 Trakt 條目</summary>
          <div className="mt-2 flex flex-col gap-2">
            <div className="flex gap-2">
              <Input value={query} onChange={(e) => {
                searchId.current++;
                setQuery(e.target.value);
                setResults(null);
                setSearchError(null);
              }} />
              <Button size="sm" variant="outline" disabled={busy || !query} onClick={search}>
                <SearchIcon /> 搜尋 Trakt
              </Button>
            </div>
            {searchError && <p role="alert" className="text-destructive">{searchError}</p>}
            <div className="flex items-center gap-2">
              季
              <Input className="w-20" type="number" min={0} value={season} onChange={(e) => setSeason(Number(e.target.value))} />
              從第幾集開始
              <Input className="w-20" type="number" min={1} value={start} onChange={(e) => setStart(Number(e.target.value))} />
            </div>
            <ul className="flex flex-col gap-1">
              {(results ?? m?.candidates.checked ?? []).map((c) => (
                <li key={`${c.kind}-${c.trakt_id}`} className="flex items-center gap-2">
                  <Button
                    size="xs"
                    disabled={busy}
                    onClick={() =>
                      run(
                        () => api.setManualMapping(w.id, c.kind, c.trakt_id, `${c.title}${c.year ? ` (${c.year})` : ""}`, season, start),
                        "已手動指定對照",
                      )
                    }
                  >
                    用這個
                  </Button>
                  <span>
                    {c.title} {c.year ? `(${c.year})` : ""} · {c.kind === "movie" ? "電影" : "劇集"} #{c.trakt_id}
                  </span>
                  {"why" in c && <span className="text-xs text-muted-foreground">{String((c as { why: string }).why)}</span>}
                </li>
              ))}
            </ul>
          </div>
        </details>
      </CardContent>
    </Card>
  );
}
