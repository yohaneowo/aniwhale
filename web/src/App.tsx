import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { SettingsIcon, UserRoundIcon, XIcon } from "lucide-react";
import { cn } from "cn";
import { ModeToggle } from "@/components/mode-toggle";
import { PageHeader } from "@/components/page";
import { SendingBanner } from "@/components/sending-banner";
import { Button } from "@/components/ui/button";
import { Segmented } from "@/components/ui/segmented";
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
import { identityChanged, playStartedIsCurrent } from "@/lib/theater-identity";
import { nowSync } from "@/lib/now-playing-sync";
import { playerLayout } from "@/lib/player-view";
import { HomePage } from "@/pages/home";
import { LibraryPage } from "@/pages/library";
import { MemberPage } from "@/pages/member";
import { PlansPage } from "@/pages/plans";
import { PlayingPage } from "@/pages/playing";
import { SettingsPage } from "@/pages/settings";
import { ShelfPage } from "@/pages/shelf";
import { StatsPage } from "@/pages/stats";
import { WorkPage } from "@/pages/work";

const NAV: { page: Page; label: string }[] = [
  { page: "home", label: "首頁" },
  { page: "shelf", label: "書架" },
  { page: "calendar", label: "時間表" },
  { page: "stats", label: "統計" },
];
/** The bar tells where you are by brightness alone; underlines are for the choices within a page. */
const NAV_ITEM = "h-full shrink-0 rounded-sm text-sm whitespace-nowrap text-foreground/65 outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/60 aria-[current=page]:text-foreground";
/** Dark in either theme: a picture fills them (globals.css, [data-immersive]). */
const IMMERSIVE: ReadonlySet<Page> = new Set<Page>(["home", "work", "stats"]);

/** What you own, in three views: the shelf, folders on this computer, finished and partial downloads. */
const LIBRARY = [
  { value: "shelf", label: "作品" },
  { value: "library", label: "本機資料夾" },
  { value: "cache", label: "已下載" },
] as const;
const inLibrary = (page: Page): page is (typeof LIBRARY)[number]["value"] => LIBRARY.some((l) => l.value === page);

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
    go({ page: "playing" });
  }, [setToast, refreshNow, go]);

  const page = route.page;
  const layout = playerLayout(now, page, fullscreen);
  // full screen: the video area is the whole window and nothing else is on the page
  if (layout === "fullscreen" && now) {
    return <VideoArea className="fixed inset-0 z-[100]" label={`正在播放（全螢幕）：${now.title}`} />;
  }
  const open = (to: Page) => go({ page: to });
  const immersive = IMMERSIVE.has(page);
  const current = (to: Page) => page === to || (to === "shelf" && (inLibrary(page) || page === "work"));
  return (
    <div data-immersive={immersive || undefined} className={cn("relative isolate flex min-h-dvh w-screen flex-1 flex-col overflow-x-clip bg-background text-foreground", immersive && "dark", layout === "mini" && "[--below:14.5rem]")}>
      <header className={cn("app-bar gutter sticky top-0 z-40 flex h-[4.75rem] shrink-0 items-center gap-x-6", immersive && "on-art")}>
        <span className="mr-[clamp(0rem,1.6vw,1.75rem)] text-base font-semibold tracking-[0.08em]">鯨番</span>
        <nav aria-label="主選單" className="flex h-9 items-center gap-[clamp(1rem,2.25vw,2.5rem)]">
          {NAV.map((e) => (
            <button key={e.page} type="button" aria-current={current(e.page) ? "page" : undefined} onClick={() => open(e.page)} className={NAV_ITEM}>
              {e.label}
            </button>
          ))}
          {/* phase 3a: the video plays inside the app's window; listed while something plays */}
          {now && (
            <button type="button" aria-current={page === "playing" ? "page" : undefined} onClick={() => open("playing")} className={NAV_ITEM}>
              正在播放
            </button>
          )}
        </nav>
        {/* every Trakt write waits in 待確認寫入: always in sight, with whether live writing is on */}
        <nav aria-label="帳號與同步" className="ml-auto flex h-9 items-center gap-5 text-sm">
          <button type="button" aria-current={page === "plans" ? "page" : undefined} onClick={() => open("plans")} className={cn(NAV_ITEM, !!info?.pending_plans && "text-foreground")}>
            待確認寫入{!!info?.pending_plans && <span className="ml-1.5 tabular-nums">{info.pending_plans}</span>}
          </button>
          {info && (
            <button type="button" title="到設定改" onClick={() => open("settings")} className={cn(NAV_ITEM, info.live_write && "font-medium text-destructive hover:text-destructive")}>
              <span>{info.live_write ? "Trakt 實寫：開" : "Trakt 實寫：關"}</span>
            </button>
          )}
          <span className="flex items-center gap-1">
            {(
              [
                // phase 3c: member mode (yohaneowo.com), on top of everything above
                ["member", "會員", UserRoundIcon],
                ["settings", "設定", SettingsIcon],
              ] as const
            ).map(([to, label, Icon]) => (
              <Button key={to} variant="ghost" size="icon" aria-label={label} title={label} aria-current={page === to ? "page" : undefined} className="aria-[current=page]:text-foreground" onClick={() => open(to)}>
                <Icon className="size-[18px]" />
              </Button>
            ))}
            {!immersive && <ModeToggle />}
          </span>
        </nav>
      </header>
      <div className="gutter flex w-full flex-1 flex-col">
        <SendingBanner />
        <UpdatePrompt />
        {layout === "mini" && now && <MiniPlayer now={now} onOpen={() => go({ page: "playing" })} onStop={() => api.playerStop().catch((e) => setToast(String(e)))} />}
        {toast && (
          <div className="mt-3 flex w-full items-center gap-2 border-l-2 border-foreground/60 pl-4">
            <p role="status" className="flex-1 text-sm">
              {toast}
            </p>
            <Button variant="ghost" size="icon-sm" aria-label="關閉" onClick={() => setToast(null)}>
              <XIcon />
            </Button>
          </div>
        )}
        <main className={cn("flex w-full flex-1 flex-col pt-8", layout === "mini" ? "pb-64" : page === "home" ? "pb-6" : "pb-16")}>
          {inLibrary(page) && (
            <div className="mb-9">
              <PageHeader title="書架">
                <Segmented label="書架的內容" value={page} items={[...LIBRARY]} onChange={open} />
              </PageHeader>
            </div>
          )}
          {page === "home" && <HomePage key={tick} onPlayStarted={onPlayStarted} />}
          {page === "shelf" && <ShelfPage key={tick} />}
          {page === "calendar" && <CalendarPage />}
          {page === "library" && <LibraryPage onPlayStarted={onPlayStarted} />}
          {page === "cache" && <CachePage key={tick} onPlayStarted={onPlayStarted} />}
          {page === "playing" && <PlayingPage now={now} onNow={onNow} onToast={setToast} onPlayStarted={onPlayStarted} />}
          {page === "stats" && <StatsPage />}
          {page === "plans" && <PlansPage key={tick} onChange={refreshInfo} />}
          {page === "member" && <MemberPage />}
          {page === "settings" && <SettingsPage onChange={refreshInfo} />}
          {page === "work" && route.workId !== undefined && (
            <WorkPage key={`${route.workId}-${tick}`} workId={route.workId} liveWrite={info ? info.live_write : null} onPlayStarted={onPlayStarted} onChange={refreshInfo} />
          )}
        </main>
      </div>
    </div>
  );
}
