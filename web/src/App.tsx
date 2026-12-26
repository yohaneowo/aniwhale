import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { BarChart3Icon, BookMarkedIcon, CalendarDaysIcon, DownloadIcon, FolderOpenIcon, PlayIcon, SendIcon, SettingsIcon, UserRoundIcon, XIcon } from "lucide-react";
import { cn } from "cn";
import { ModeToggle } from "@/components/mode-toggle";
import { SendingBanner } from "@/components/sending-banner";
import { UpdatePrompt } from "@/components/update-prompt";
import { api } from "@/lib/api";
import { listenWhileMounted } from "@/lib/events";
import { type Page, useNav } from "@/lib/nav";
import { setRemoteSending, useSending } from "@/lib/sending";
import type { AppStatus, PlaybackEnded } from "@/lib/types";
import { CachePage } from "@/pages/cache";
import { CalendarPage } from "@/pages/calendar";
import { MiniPlayer } from "@/components/mini-player";
import { VideoArea } from "@/components/video-area";
import { endedNotice, startedNotice, useNotice } from "@/lib/notice";
import type { NowPlaying, NowSnapshot, PlayStarted } from "@/lib/media-types";
import { playStartedIsCurrent } from "@/lib/theater-identity";
import { nowSync } from "@/lib/now-playing-sync";
import { playerLayout } from "@/lib/player-view";
import { LibraryPage } from "@/pages/library";
import { MemberPage } from "@/pages/member";
import { PlansPage } from "@/pages/plans";
import { PlayingPage } from "@/pages/playing";
import { SettingsPage } from "@/pages/settings";
import { ShelfPage } from "@/pages/shelf";
import { StatsPage } from "@/pages/stats";
import { WorkPage } from "@/pages/work";
import { identityChanged } from "@/lib/theater-identity";

const NAV: { page: Page; label: string; icon: typeof BookMarkedIcon }[] = [
  { page: "shelf", label: "書架", icon: BookMarkedIcon },
  { page: "calendar", label: "新番時間表", icon: CalendarDaysIcon },
  { page: "library", label: "本機影片", icon: FolderOpenIcon },
  { page: "cache", label: "快取", icon: DownloadIcon },
  // phase 3a: the video plays here, inside the app's window
  { page: "playing", label: "正在播放", icon: PlayIcon },
  // phase 3b: the statistics dashboard
  { page: "stats", label: "統計", icon: BarChart3Icon },
  { page: "plans", label: "待確認寫入", icon: SendIcon },
  // phase 3c: member mode (yohaneowo.com), on top of everything above
  { page: "member", label: "會員", icon: UserRoundIcon },
  { page: "settings", label: "設定", icon: SettingsIcon },
];

export function App() {
  const { route, go } = useNav();
  const [info, setInfo] = useState<AppStatus | null>(null);
  // review 3 A1: a 放映廳 play's notice goes with the identity it is about
  const [toast, setToast] = useNotice();
  const [tick, setTick] = useState(0);
  const [now, setNow] = useState<NowPlaying | null>(null);
  // phase 3a fix 2 (review 2, H3), phase 3b (review 3, H3): every change to what plays goes through this
  // one path, which applies snapshots in the backend's version order and drops a stale one (lib/now-playing-sync.ts)
  const sync = useMemo(() => nowSync<NowPlaying>(setNow), []);
  // phase 3a: the window is full-screen for the video (mpv's fullscreen property, followed by the app)
  const [fullscreen, setFullscreen] = useState(false);
  const refreshNow = useCallback(() => {
    sync.follow(api.nowPlaying()).catch(() => undefined);
  }, [sync]);
  // a control answered with the record (the 正在播放 page): applied in order like any other answer
  const onNow = useCallback((request: Promise<NowSnapshot>) => sync.follow(request).then(() => undefined), [sync]);

  const sending = useSending();
  // IPC reads can run and return out of order. Allow one read at a time and
  // follow changes during that read with one fresh snapshot. Timer ticks can wait.
  const readStatus = useRef<((poll?: boolean) => void) | null>(null);
  useEffect(() => {
    let busy = false;
    let again = false;
    const read = async (poll = false) => {
      if (busy) {
        if (!poll) again = true;
        return;
      }
      busy = true;
      do {
        again = false;
        const status = await api.appStatus().catch(() => null);
        if (readStatus.current !== read) return;
        // A superseded or failed read must never release the remote lock.
        if (status && (!again || status.sending)) {
          setInfo(status);
          setRemoteSending(status.sending);
        }
      } while (again);
      busy = false;
    };
    readStatus.current = read;
    return () => {
      readStatus.current = null;
    };
  }, []);

  const refreshInfo = useCallback(() => {
    readStatus.current?.();
  }, []);
  useEffect(refreshInfo, [refreshInfo, route, tick]);
  // while a write session runs (here or in another window), follow it until it ends
  useEffect(() => {
    if (!sending) return;
    const t = setInterval(() => readStatus.current?.(true), 1500);
    return () => clearInterval(t);
  }, [sending]);

  useEffect(() => {
    return listenWhileMounted((listen) => {
      listen<PlaybackEnded>("playback-ended", (event) => {
        // review 3 A1: a 放映廳 play's end of an identity that is not the one now shows nothing of it
        const n = endedNotice(event.payload);
        if (n) setToast(n);
        setTick((t) => t + 1);
        // phase 3a fix 1 (H3): only the end of the play shown clears the video area; the late end of
        // an earlier play (its Trakt diff preview took long) leaves the one playing now alone.
        // fix 2 / phase 3b: the end is a point in the backend's version order (every snapshot older
        // than it is dropped) and always asks for the newest record, whichever play it named
        if (sync.ended(event.payload.play_id, event.payload.version)) setFullscreen(false);
        refreshNow();
      });
      // the danmaku state of what plays changed (loaded, picked, failed)
      listen("now-playing", () => refreshNow());
      // phase 3a: the app's window went full-screen for the video (or back): the video area follows
      listen<boolean>("player-fullscreen", (event) => {
        setFullscreen(event.payload);
        if (event.payload) go({ page: "playing" });
        refreshNow();
      });
      // phase 3d (review H4): the 放映廳's identity changed: everything of the one before goes
      listen<number>("theater-identity", (event) => identityChanged(event.payload));
      // phase 3a: 播放 pressed again for what plays: the page is 正在播放
      listen("show-now-playing", () => {
        go({ page: "playing" });
        refreshNow();
      });
      // phase 3 OSC: 小窗 on the control bar: the shelf, with the video in the corner box
      listen("show-mini", () => {
        go({ page: "shelf" });
        refreshNow();
      });
    });
  }, [sync, refreshNow, go]);
  // phase 3a: Esc in the page leaves full screen (Esc in mpv does too)
  useEffect(() => {
    if (!fullscreen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") api.playerFullscreen(false).catch(() => undefined);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [fullscreen]);
  // while something plays, follow it (mpv may be closed from its own window)
  useEffect(() => {
    if (!now) return;
    const t = setInterval(refreshNow, 3000);
    return () => clearInterval(t);
  }, [now, refreshNow]);

  // Library and work can skip rendering when only the mini player's snapshot changes.
  const onPlayStarted = useCallback((r: PlayStarted) => {
    // review 2 H4: a 放映廳 play answered after the identity changed: nothing of it is shown
    if (!playStartedIsCurrent(r)) {
      refreshNow();
      return;
    }
    setToast(startedNotice(r));
    refreshNow();
    // phase 3a: the video is on the 正在播放 page
    go({ page: "playing" });
  }, [setToast, refreshNow, go]);

  const page = route.page;
  const layout = playerLayout(now, page, fullscreen);
  // full screen: the video area is the whole window and nothing else is on the page
  if (layout === "fullscreen" && now) {
    return <VideoArea className="fixed inset-0 z-[100]" label={`正在播放（全螢幕）：${now.title}`} />;
  }
  return (
    <>
      <header className="sticky top-0 z-40 border-b bg-background/80 backdrop-blur">
        <div className="mx-auto flex h-14 w-full max-w-6xl items-center gap-5 px-4">
          <button type="button" className="shrink-0 font-semibold" onClick={() => go({ page: "shelf" })}>
            anime-desktop
          </button>
          <nav className="flex min-w-0 items-center gap-4 overflow-x-auto text-sm whitespace-nowrap text-muted-foreground">
            {NAV.map((item) => {
              const active = page === item.page || (item.page === "shelf" && page === "work");
              return (
                <button
                  type="button"
                  key={item.page}
                  aria-current={active ? "page" : undefined}
                  onClick={() => go({ page: item.page })}
                  className={cn("flex items-center gap-1.5 transition-colors hover:text-foreground", active && "text-foreground")}
                >
                  <item.icon className="size-4 shrink-0" />
                  {item.label}
                  {item.page === "plans" && !!info?.pending_plans && (
                    <span className="rounded-full bg-primary px-1.5 text-[10px] leading-4 text-primary-foreground">{info.pending_plans}</span>
                  )}
                  {item.page === "playing" && now && <span className="size-1.5 rounded-full bg-primary" aria-label="播放中" />}
                </button>
              );
            })}
          </nav>
          <div className="ml-auto flex shrink-0 items-center gap-2">
            {info && (
              <span
                className={cn("rounded-full border px-2 text-[11px] leading-5", info.live_write ? "border-destructive text-destructive" : "text-muted-foreground")}
                title="設定頁可以改"
              >
                {info.live_write ? "Trakt 實寫：開" : "Trakt 實寫：關（試跑）"}
              </span>
            )}
            <ModeToggle />
          </div>
        </div>
      </header>
      <SendingBanner />
      <UpdatePrompt />
      {layout === "mini" && now && <MiniPlayer now={now} onOpen={() => go({ page: "playing" })} onStop={() => api.playerStop().catch((e) => setToast(String(e)))} />}
      {toast && (
        <div className="mx-auto mt-3 flex w-full max-w-6xl items-start gap-2 px-4">
          <p role="status" className="flex-1 rounded-lg border bg-muted px-3 py-2 text-sm">
            {toast}
          </p>
          <button type="button" aria-label="關閉" className="mt-2 text-muted-foreground" onClick={() => setToast(null)}>
            <XIcon className="size-4" />
          </button>
        </div>
      )}
      <main className="mx-auto flex w-full max-w-6xl flex-1 flex-col px-4 py-6">
        {page === "shelf" && <ShelfPage key={tick} />}
        {page === "calendar" && <CalendarPage />}
        {page === "library" && <LibraryPage onPlayStarted={onPlayStarted} />}
        {page === "cache" && <CachePage key={tick} onPlayStarted={onPlayStarted} />}
        {page === "playing" && <PlayingPage now={now} onNow={onNow} onToast={setToast} onPlayStarted={onPlayStarted} />}
        {page === "stats" && <StatsPage onPlayStarted={onPlayStarted} />}
        {page === "plans" && <PlansPage key={tick} onChange={refreshInfo} />}
        {page === "member" && <MemberPage />}
        {page === "settings" && <SettingsPage onChange={refreshInfo} />}
        {page === "work" && route.workId !== undefined && (
          <WorkPage key={`${route.workId}-${tick}`} workId={route.workId} liveWrite={info ? info.live_write : null} onPlayStarted={onPlayStarted} onChange={refreshInfo} />
        )}
      </main>
    </>
  );
}
