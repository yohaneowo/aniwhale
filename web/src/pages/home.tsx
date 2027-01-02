import { memo, useCallback, useEffect, useMemo, useState } from "react";
import { PlayIcon } from "lucide-react";
import { cn } from "cn";
import { HeroArt, HeroTitle } from "@/components/hero";
import { Notice, Poster, ProgressBar, titleLang } from "@/components/page";
import { StyleRadar } from "@/components/taste";
import { Button } from "@/components/ui/button";
import { Segmented } from "@/components/ui/segmented";
import { api, errorText } from "@/lib/api";
import { workTitle } from "@/lib/format";
import { dayLabel, homeQueue, ratingMean, weekOf } from "@/lib/home";
import type { PlayStarted } from "@/lib/media-types";
import { useNav } from "@/lib/nav";
import { type ProgressMap, progressMap, watchedOf } from "@/lib/progress";
import { remainingText, resumeTitle } from "@/lib/resume";
import { useSending } from "@/lib/sending";
import type { AnimeStatistics } from "@/lib/member-types";
import type { Dashboard, DayRow, ResumeRow } from "@/lib/stats-types";
import { AXIS_LABEL, meansOf, styleTitle, useTaste } from "@/lib/taste";
import type { ShelfItem } from "@/lib/types";

const NO_PROGRESS: ProgressMap = new Map();
const PANEL_KEY = "anime-desktop.home-panel";
type Panel = "overview" | "timeline";

function storedPanel(): Panel {
  try {
    return window.localStorage.getItem(PANEL_KEY) === "timeline" ? "timeline" : "overview";
  } catch {
    return "overview";
  }
}

/** 首頁: one work to go on with, large, and under it either what was watched in all or the last two weeks. */
export const HomePage = memo(function HomePage({ onPlayStarted }: { onPlayStarted: (r: PlayStarted) => void }) {
  const { go } = useNav();
  const sending = useSending();
  const [items, setItems] = useState<ShelfItem[] | null>(null);
  const [board, setBoard] = useState<Dashboard | null>(null);
  const [boardRead, setBoardRead] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);
  const [at, setAt] = useState(0);
  const [panel, setPanel] = useState<Panel>(storedPanel);
  const { taste } = useTaste();

  useEffect(() => {
    let active = true;
    const fail = (what: string) => (e: unknown) => {
      if (active) setMsg(`讀不到${what}：${errorText(e)}`);
    };
    api.shelf().then((v) => active && setItems(v), fail("書架"));
    api
      .statsDashboard("all", "all_trakt")
      .then((v) => active && setBoard(v.dashboard), fail("觀看紀錄"))
      .finally(() => active && setBoardRead(true));
    return () => {
      active = false;
    };
  }, []);

  const open = useCallback((workId: number) => go({ page: "work", workId }), [go]);
  const play = (r: ResumeRow) => {
    setMsg(null);
    const p = r.source.kind === "file" ? api.playFile(r.source.file_id) : api.cachePlay(r.source.item_id);
    p.then(onPlayStarted).catch((e) => setMsg(errorText(e)));
  };
  const pickPanel = (next: Panel) => {
    setPanel(next);
    try {
      window.localStorage.setItem(PANEL_KEY, next);
    } catch {
      /* private mode: the choice lasts until reload */
    }
  };

  const progress = useMemo(() => (board ? progressMap(board.progress) : NO_PROGRESS), [board]);
  // one list for both answers: a later one must not swap the picture under the reader
  const queue = useMemo(() => (items && boardRead ? homeQueue(items, board?.resume ?? []) : []), [items, board, boardRead]);

  if (!items || !boardRead) return msg ? <Notice>{msg}</Notice> : <p className="text-muted-foreground">讀取中…</p>;

  const entry = queue.length > 0 ? queue[at % queue.length] : null;
  const work = entry?.item?.work;
  const resume = entry?.resume;
  const watched = entry?.item ? watchedOf(entry.item, progress) : null;

  return (
    <div className="flex flex-1 flex-col">
      {/* as tall as the page, less the room the small player takes; the shade follows the panel, not the window */}
      <HeroArt work={work} className="bottom-(--below,0px) h-auto min-h-0 [--shade-full:3rem] [--shade-most:19rem] [--shade-none:38rem]" />
      {msg && <Notice>{msg}</Notice>}
      <div className="mt-auto flex flex-wrap items-end justify-between gap-x-10 gap-y-6 pt-10">
        {entry ? (
          <>
            <div key={entry.key} className="flex min-w-0 flex-1 animate-in flex-col gap-4 duration-500 fade-in slide-in-from-bottom-2">
              <HeroTitle lang={work ? titleLang(work) : "zh-Hans"}>{work ? workTitle(work) : resumeTitle(resume!)}</HeroTitle>
              <p className="text-base tabular-nums">{resume ? [resume.episode !== null ? `第 ${resume.episode} 集` : null, remainingText(resume)].filter(Boolean).join("，") : watched?.text}</p>
            </div>
            <div className="flex items-center gap-6">
              {queue.length > 1 && <TextButton onClick={() => setAt((at + 1) % queue.length)}>換一部</TextButton>}
              {work && resume && <TextButton onClick={() => open(work.id)}>全部集數</TextButton>}
              {resume ? (
                <Button size="lg" className="h-13 px-7" disabled={sending} onClick={() => play(resume)}>
                  <PlayIcon className="size-4! fill-current" /> 繼續看
                </Button>
              ) : (
                work && (
                  <Button size="lg" className="h-13 px-7" onClick={() => open(work.id)}>
                    選集數
                  </Button>
                )
              )}
            </div>
          </>
        ) : (
          <div className="flex flex-col items-start gap-5">
            <HeroTitle>從一部想看的作品開始</HeroTitle>
            <p className="text-base">把這一季的新番加進書架，或連結電腦裡的影片資料夾。</p>
            <div className="flex flex-wrap gap-3">
              <Button size="lg" onClick={() => go({ page: "calendar" })}>
                看時間表
              </Button>
              <Button size="lg" variant="outline" onClick={() => go({ page: "library" })}>
                加入資料夾
              </Button>
            </div>
          </div>
        )}
      </div>
      {board && (
        <section aria-label="觀看紀錄" className="mt-7 flex flex-col">
          <Segmented
            label="觀看紀錄"
            className="on-art ml-auto [&>button]:after:hidden"
            value={panel}
            onChange={pickPanel}
            items={[
              { value: "overview", label: "總覽" },
              { value: "timeline", label: "時間線" },
            ]}
          />
          <ProgressBar percent={resume?.percent ?? watched?.percent ?? 0} className="mt-1.5" />
          <div key={panel} className="min-h-[17.5rem] animate-in pt-7 duration-400 fade-in slide-in-from-bottom-2">
            {panel === "overview" ? taste && (taste.statistics?.anime ? <SiteOverview anime={taste.statistics.anime} error={taste.error} /> : <Overview board={board} items={items} />) : <Timeline board={board} items={items} onOpen={open} />}
          </div>
        </section>
      )}
    </div>
  );
});

function TextButton(props: React.ComponentProps<"button">) {
  return <button type="button" className="on-art rounded-sm py-2 text-sm whitespace-nowrap outline-none hover:underline hover:underline-offset-8 focus-visible:ring-2 focus-visible:ring-ring/60" {...props} />;
}

/** Trakt's count when there is one, else what this computer recorded. */
function totals(board: Dashboard, items: ShelfItem[]) {
  const trakt = board.sync.state === "ok";
  return {
    episodes: trakt ? board.episodes.distinct : items.reduce((n, it) => n + it.watched, 0),
    source: trakt ? "Trakt 上的全部紀錄" : "這台電腦的紀錄",
    finished: items.filter((it) => it.work.shelf === "watched").length,
  };
}

const WEEKDAYS = ["一", "二", "三", "四", "五", "六", "日"];

/** The member's 觀影統計 from the website: everything ever watched, not only what the app knows. */
function SiteOverview({ anime, error }: { anime: AnimeStatistics; error: string | null }) {
  const means = meansOf(anime);
  const { title, top } = styleTitle(anime.style);
  return (
    <div className="grid animate-in grid-cols-[1fr_1.3fr_1.3fr] gap-[clamp(2rem,5.5vw,6rem)] duration-400 fade-in">
      <div className="flex flex-col">
        <h2 className="text-xs text-muted-foreground">看過的動漫</h2>
        <p className="mt-5 flex items-baseline gap-3">
          <span className="num -ml-0.5 text-[clamp(3rem,4.9vw,5.25rem)]">{anime.watched.toLocaleString("en-US")}</span>
          <span className="text-base">部</span>
        </p>
        <p className="mt-4 text-muted-foreground">共 {anime.episodes.toLocaleString("en-US")} 集次</p>
        {error && (
          <p role="status" className="mt-2 text-xs" title={error}>
            讀不到網站，這是上次的數字
          </p>
        )}
      </div>
      <div className="flex flex-col">
        <div className="flex items-baseline justify-between gap-4 text-xs">
          <h2 className="text-muted-foreground">你的評分</h2>
          {means.mine && (
            <span title={anime.compared ? `${anime.compared.count} 部在 Bangumi 也有分數的作品` : undefined}>
              均分 {means.mine}
              {means.bangumi && <span className="ml-3 text-muted-foreground">Bangumi {means.bangumi}</span>}
            </span>
          )}
        </div>
        {anime.rated > 0 ? <RatingColumns className="mt-5" counts={anime.distribution} /> : <p className="mt-6 text-muted-foreground">還沒有評分。</p>}
      </div>
      <div className="flex items-start gap-6">
        <div className="flex flex-1 flex-col">
          <h2 className="text-xs text-muted-foreground">觀影風格</h2>
          <p className="mt-5 text-[clamp(1.5rem,2vw,2.125rem)] leading-[1.3] font-[700] whitespace-nowrap">
            {/* every one is two words, the first of two characters */}
            {title.slice(0, 2)}
            <br />
            {title.slice(2)}
          </p>
          {top.length > 0 && (
            <p className="mt-3 text-muted-foreground">
              最突出：
              {top.map((a, i) => (
                <span key={a} className="inline-block">
                  {AXIS_LABEL[a]}
                  {i < top.length - 1 && "、"}
                </span>
              ))}
            </p>
          )}
        </div>
        <StyleRadar style={anime.style} className="-mt-1 w-[clamp(11rem,16vw,17rem)] shrink-0" labels="text-[21px] xl:text-[16px]" />
      </div>
    </div>
  );
}

function RatingColumns({ counts, className }: { counts: number[]; className?: string }) {
  const top = Math.max(1, ...counts);
  return <Columns className={className} height="6.5rem" items={counts.map((c, i) => ({ label: String(i + 1), title: `${i + 1} 分：${c} 筆`, percent: (c / top) * 100, strong: c === top }))} />;
}

function Overview({ board, items }: { board: Dashboard; items: ShelfItem[] }) {
  const { episodes, source, finished } = totals(board, items);
  const mean = ratingMean(board.ratings);
  const week = weekOf(board.days);
  const most = Math.max(1, ...week.days.map((n) => n ?? 0));
  const today = week.days.filter((n) => n !== null).length - 1;
  const diff = week.total - week.last;
  return (
    <div className="grid grid-cols-[1fr_1.3fr_1fr] gap-[clamp(2rem,5.5vw,6rem)]">
      <div className="flex flex-col">
        <h2 className="text-xs text-muted-foreground">看過的集數</h2>
        <p className="mt-5 flex items-baseline gap-3">
          <span className="num -ml-0.5 text-[clamp(3rem,4.9vw,5.25rem)]">{episodes.toLocaleString("en-US")}</span>
          <span className="text-base">集</span>
        </p>
        <p className="mt-4 text-balance text-muted-foreground">
          {source}
          {finished > 0 && `，追完 ${finished} 部`}
        </p>
      </div>
      <div className="flex flex-col">
        <div className="flex items-baseline justify-between text-xs">
          <h2 className="text-muted-foreground">你的評分</h2>
          {mean && <span>均分 {mean}</span>}
        </div>
        {mean ? (
          <RatingColumns className="mt-5" counts={board.ratings.counts} />
        ) : (
          <p className="mt-6 text-muted-foreground">評分還不夠多{board.ratings.total > 0 && `（${board.ratings.total} 筆）`}，滿了就會畫出分布。</p>
        )}
      </div>
      <div className="flex flex-col">
        <h2 className="text-xs text-muted-foreground">這週</h2>
        <div className="mt-5 flex items-end gap-8">
          <div className="flex flex-col gap-3">
            <p className="flex items-baseline gap-2.5">
              <span className="num text-[clamp(2.25rem,3.2vw,3.375rem)]">{week.total}</span>
              <span>集</span>
            </p>
            <p className="whitespace-nowrap text-muted-foreground">{diff === 0 ? "和上週一樣" : `比上週${diff > 0 ? "多" : "少"} ${Math.abs(diff)} 集`}</p>
          </div>
          <Columns className="min-w-0 flex-1" height="6.5rem" items={week.days.map((n, i) => ({ label: WEEKDAYS[i], title: `週${WEEKDAYS[i]}：${n === null ? "還沒到" : `${n} 集`}`, percent: ((n ?? 0) / most) * 100, strong: i === today }))} />
        </div>
      </div>
    </div>
  );
}

/** One hue; the one that matters is white. */
function Columns({ items, height, className }: { items: { label: string; title: string; percent: number; strong: boolean }[]; height: string; className?: string }) {
  return (
    <ul className={cn("flex items-end gap-2", className)}>
      {items.map((it) => (
        <li key={it.label} title={it.title} className={cn("flex min-w-0 flex-1 flex-col items-center gap-2.5 text-xs", it.strong ? "text-foreground" : "text-muted-foreground")}>
          <span className="sr-only">{it.title}</span>
          <span aria-hidden="true" className="flex w-full items-end justify-center" style={{ height }}>
            <span className={cn("w-1.5", it.percent > 0 && "min-h-0.5", it.strong ? "bg-foreground" : "bg-foreground/35")} style={{ height: `${it.percent}%` }} />
          </span>
          <span aria-hidden="true" className="leading-none tabular-nums">
            {it.label}
          </span>
        </li>
      ))}
    </ul>
  );
}

/** The last 14 days, today at the right: what was watched on each, and how much. */
function Timeline({ board, items, onOpen }: { board: Dashboard; items: ShelfItem[]; onOpen: (workId: number) => void }) {
  const covers = useMemo(() => new Map(items.map((it) => [it.work.id, it.work.image_url])), [items]);
  const week = weekOf(board.days);
  const { episodes, finished } = totals(board, items);
  return (
    <div className="flex flex-col gap-7">
      <ol className="grid grid-flow-col auto-cols-fr">
        {board.days.map((d, i) => (
          <li key={d.date} className={cn("flex min-w-0 flex-col items-center", i === board.days.length - 1 ? "text-foreground" : "text-muted-foreground")}>
            <DayPosters day={d} covers={covers} onOpen={onOpen} />
            <span aria-hidden="true" className="relative mt-4 flex h-2 w-full items-center justify-center before:absolute before:inset-x-0 before:h-px before:bg-foreground/25">
              <span className={cn("relative", d.episodes > 0 ? "size-2 rounded-full bg-foreground" : "h-1.5 w-px bg-foreground/50")} />
            </span>
            <span className="mt-3.5 text-xs tabular-nums">{dayLabel(board.days, i)}</span>
            <span className={cn("text-xs text-foreground tabular-nums", d.episodes === 0 && "invisible")}>{d.episodes} 集</span>
          </li>
        ))}
      </ol>
      <dl className="flex flex-wrap items-baseline gap-x-14 gap-y-3">
        <Figure value={week.total} label="集，這週" />
        <Figure value={week.last} label="集，上週" />
        <span className="flex-1" />
        {finished > 0 && <Figure value={finished} label="部追完" />}
        <Figure value={episodes} label="集看過" />
      </dl>
    </div>
  );
}

function Figure({ value, label }: { value: number; label: string }) {
  return (
    <div className="flex flex-row-reverse items-baseline gap-2.5">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="num text-[clamp(2rem,2.8vw,3rem)]">{value.toLocaleString("en-US")}</dd>
    </div>
  );
}

/** The work watched last in front, another one behind it; the tooltip names them all. */
function DayPosters({ day, covers, onOpen }: { day: DayRow; covers: ReadonlyMap<number, string>; onOpen: (workId: number) => void }) {
  const title = day.works.map((w) => `${w.title} ${w.episodes} 集`).join("\n");
  const shown = day.works.slice(0, 2);
  return (
    <span className="relative flex h-[6.25rem] w-full max-w-[4.25rem] items-end px-px" title={title || undefined}>
      {shown.map((w, i) => {
        const place = i === 0 ? "relative z-10" : "absolute bottom-1.5 left-[24%] z-0 opacity-45 hover:z-20 hover:opacity-100";
        const poster = covers.has(w.work_id ?? -1) ? (
          <Poster src={covers.get(w.work_id!)} className="rounded-[3px]" />
        ) : (
          <span lang="zh-Hans" className="line-clamp-4 flex aspect-[3/4] w-full overflow-hidden rounded-[3px] bg-muted p-1.5 text-xs leading-tight text-muted-foreground">
            {w.title}
          </span>
        );
        return w.work_id !== null && covers.has(w.work_id) ? (
          <button
            key={w.work_id}
            type="button"
            aria-label={`${w.title} ${w.episodes} 集`}
            onClick={() => onOpen(w.work_id!)}
            className={cn("w-full rounded-[3px] outline-none transition-[translate,opacity] duration-200 hover:-translate-y-1 focus-visible:z-20 focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-ring", place)}
          >
            {poster}
          </button>
        ) : (
          <span key={`other-${i}`} className={cn("w-full", place)}>
            {poster}
          </span>
        );
      })}
    </span>
  );
}
