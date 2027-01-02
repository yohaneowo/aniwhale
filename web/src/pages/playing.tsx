import { useEffect, useMemo, useState } from "react";
import { MaximizeIcon, MinimizeIcon, SearchIcon, SquareIcon } from "lucide-react";
import { NowPlayingBar } from "@/components/now-playing";
import { SourcesPanel } from "@/components/sources-panel";
import { PageHeader } from "@/components/page";
import { Button } from "@/components/ui/button";
import { VideoArea } from "@/components/video-area";
import { api, errorText } from "@/lib/api";
import { formatTime } from "@/lib/format";
import { recheckMessage } from "@/lib/media";
import type { NowPlaying, NowSnapshot, PlayStarted, WorkMedia } from "@/lib/media-types";
import { useNav } from "@/lib/nav";
import { playStateLabel } from "@/lib/player-view";
import { useSending } from "@/lib/sending";
import { theaterIdentity } from "@/lib/theater-identity";
import { shownFor, sourcesLoader, type ShownSources } from "@/lib/sources-loader";

const SOURCE: Record<NowPlaying["source"], string> = { file: "本機檔", bt: "BT 邊下邊播", cache: "快取", theater: "放映廳" };

/**
 * 正在播放 (phase 3a): the video area (mpv draws into it: picture, its own control bar, the
 * danmaku), what plays, and the controls around it — danmaku offset and switch, 重新比對, 選源
 * for this episode, full screen, stop. Nothing here draws over the video.
 */
/** Review 3 M5: a danmaku control of a 放映廳 play goes with the identity's generation it was pressed at. */
function controlGen(now: NowPlaying): number | null {
  return now.source === "theater" ? (theaterIdentity()?.gen ?? null) : null;
}

export function PlayingPage({
  now,
  onNow,
  onToast,
  onPlayStarted,
}: {
  now: NowPlaying | null;
  /**
   * a control was asked and answers with the now-playing snapshot: the request, so the app applies
   * the answer in the backend's version order with every other (phase 3a fix 2 / 3b, H3)
   */
  onNow: (request: Promise<NowSnapshot>) => Promise<void>;
  onToast: (text: string) => void;
  onPlayStarted: (r: PlayStarted) => void;
}) {
  const { go } = useNav();
  const sending = useSending();
  if (!now) {
    return (
      <div className="flex flex-col items-start gap-5">
        <PageHeader title="正在播放" />
        <p className="text-muted-foreground">沒有正在播放的影片。</p>
        <Button onClick={() => go({ page: "home" })}>去首頁選一集</Button>
      </div>
    );
  }
  return (
    <div className="mx-auto flex w-full max-w-[calc((100vh-270px)*16/9)] min-w-[min(100%,36rem)] flex-col gap-5">
      <VideoArea className="aspect-video w-full rounded-lg" label={`正在播放：${now.title}`} />
      <div className="flex flex-wrap items-center gap-x-4 gap-y-3">
        <div className="flex min-w-48 flex-1 flex-col gap-0.5">
          <h1 lang="zh-Hans" className="text-xl font-semibold tracking-tight">
            {now.title}
          </h1>
          <p className="text-muted-foreground tabular-nums">
            {now.episode !== null && `第 ${now.episode} 集 · `}
            {SOURCE[now.source]} · <span data-slot="play-state">{playStateLabel(now, formatTime)}</span>
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {now.work_id !== null && (
            <Button size="sm" variant="ghost" onClick={() => go({ page: "work", workId: now.work_id! })}>
              作品頁
            </Button>
          )}
          <Button size="sm" variant="outline" title={now.fullscreen ? "離開全螢幕（播放器裡按 Esc 也可以）" : "全螢幕（播放器裡按 f 或雙擊也可以）"} onClick={() => api.playerFullscreen(!now.fullscreen).catch((e) => onToast(errorText(e)))}>
            {now.fullscreen ? <MinimizeIcon /> : <MaximizeIcon />}
            {now.fullscreen ? "離開全螢幕" : "全螢幕"}
          </Button>
          <Button size="sm" variant="outline" title="結束這次播放（會記住看到哪裡）" onClick={() => api.playerStop().catch((e) => onToast(errorText(e)))}>
            <SquareIcon className="fill-current" /> 停止播放
          </Button>
        </div>
      </div>
      <NowPlayingBar
        now={now}
        locked={sending}
        onOffset={(o) => onNow(api.danmakuSetOffset(now.id, controlGen(now), o)).catch((e) => onToast(errorText(e)))}
        onToggle={(on) => onNow(api.danmakuSetEnabled(now.id, controlGen(now), on)).catch((e) => onToast(errorText(e)))}
        onRecheck={(key) =>
          api
            .danmakuRecheck(key, now.work_id, now.episode)
            .then((r) => {
              onToast(recheckMessage(r));
              return onNow(api.nowPlaying());
            })
            .catch((e) => onToast(errorText(e)))
        }
      />
      {now.work_id !== null && now.episode !== null && <EpisodeSources workId={now.work_id} episode={now.episode} locked={sending} onToast={onToast} onPlayStarted={onPlayStarted} />}
    </div>
  );
}

/** 選源 for the episode that plays: the same panel as the work page, for this work and episode only (H11). */
function EpisodeSources({
  workId,
  episode,
  locked,
  onToast,
  onPlayStarted,
}: {
  workId: number;
  episode: number;
  locked: boolean;
  onToast: (text: string) => void;
  onPlayStarted: (r: PlayStarted) => void;
}) {
  const [open, setOpen] = useState(false);
  const [sources, setSources] = useState<ShownSources | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [media, setMedia] = useState<WorkMedia | null>(null);
  const loader = useMemo(() => sourcesLoader((w, ep, refresh) => api.findSources(w, ep, refresh), setSources, (e) => setMsg(e === null ? null : errorText(e))), []);
  useEffect(() => {
    loader.cancel();
    setOpen(false);
  }, [workId, episode, loader]);
  const toggle = () => {
    if (open) {
      loader.cancel();
      setOpen(false);
      return;
    }
    setOpen(true);
    loader.load(workId, episode);
    api.workMedia(workId).then(setMedia).catch(() => undefined);
  };
  const shown = shownFor(sources, workId, episode);
  return (
    <div className={open ? "flex flex-col gap-4 rounded-2xl bg-card p-5" : "flex flex-col"}>
      <Button size="sm" variant="outline" className="w-fit" aria-expanded={open} onClick={toggle}>
        <SearchIcon /> {open ? "收起來源" : `找第 ${episode} 集的來源`}
      </Button>
      {open &&
        (shown === null ? (
          <p className="text-muted-foreground">{msg ?? "搜尋你加的來源中…"}</p>
        ) : (
          <SourcesPanel
            list={shown.list}
            btEnabled={media?.bt_enabled ?? false}
            locked={locked}
            onRefresh={() => loader.load(workId, episode, true)}
            onPlay={(c) =>
              api
                .btPlay(shown.workId, shown.episode, c.release)
                .then((r) => {
                  onPlayStarted(r);
                  onToast(`換成用 BT 邊下邊播：${r.file_name}（播完就停止做種）`);
                })
                .catch((e) => onToast(errorText(e)))
            }
          />
        ))}
    </div>
  );
}
