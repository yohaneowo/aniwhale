import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { NavProvider } from "@/lib/nav";
import type { Dashboard, StatsView } from "@/lib/stats-types";
import { Bars, RatingBars, StatsBoard } from "@/pages/stats";

const dashboard = (over: Partial<Dashboard> = {}): Dashboard => ({
  range: "season",
  scope: "shelf",
  since: "2026-09-30T16:00:00Z",
  until: "2026-12-31T16:00:00Z",
  previous_label: "上季",
  sync: { state: "ok", fetched_at: "2026-11-29T13:30:00Z", items: 120, skipped: 0 },
  episodes: { distinct: 42, rewatches: 3, movies: 1, previous: 34 },
  watching: 8,
  want: 15,
  finished: 3,
  finished_previous: 4,
  pending_sync: 3,
  unmapped: 2,
  resume: [{ work_id: 1, title: "作品A", episode: 7, position_sec: 750, duration_sec: 1420, percent: 52, updated_at: "", source: { kind: "file", file_id: 9 } }],
  bars: [
    { start: "2026-10-01", label: "10/1", count: 2, items: ["作品A 第 1 集", "作品A 第 2 集"] },
    { start: "2026-10-08", label: "10/8", count: 0, items: [] },
  ],
  days: [],
  progress: [
    { work_id: 1, title: "作品A", watched: 6, total: 12, aired: 8, behind: 2, pending: 1, unlisted: 0, counted: true, last_at: null, aired_as_of: "2026-11-20T06:05:00Z" },
    { work_id: 2, title: "作品B", watched: 8, total: 12, aired: 8, behind: 0, pending: 0, unlisted: 2, counted: true, last_at: null, aired_as_of: null },
    { work_id: 3, title: "作品C", watched: 2, total: 12, aired: null, behind: null, pending: 0, unlisted: 0, counted: false, last_at: null, aired_as_of: null },
  ],
  stalled: [{ work_id: 4, title: "作品D", watched: 5, total: 12, days: 20 }],
  ratings: { counts: [0, 0, 0, 0, 0, 0, 4, 6, 2, 0], total: 12, enough: true },
  ...over,
});

const render = (view: StatsView) =>
  renderToString(
    <NavProvider>
      <StatsBoard view={view} />
    </NavProvider>,
  ).replaceAll("<!-- -->", "");

describe("StatsBoard (phase 3b)", () => {
  it("shows the four cards, the bars, progress, stalled, ratings and the member button", () => {
    const html = render({ dashboard: dashboard(), member: true, moviehub_url: "https://yohaneowo.com/moviehub" });
    expect(html).toContain("看了 42 集");
    expect(html).toContain("比上季 +8");
    expect(html).toContain("含重看 3 次，另有電影 1 部");
    expect(html).toContain("在追 8 部");
    expect(html).toContain("想看 15 部");
    expect(html).toContain("追完 3 部");
    expect(html).toContain("比上季 −1");
    expect(html).toContain("還有 3 集待同步，2 部待對照");
    // resuming is on the home page only
    expect(html).not.toContain("繼續播放");
    expect(html).toContain("每週集數");
    expect(html).toContain("10/1：2 集");
    expect(html).toContain("6/12 · 落後 2 集 · 還有 1 集待同步");
    expect(html).toContain("8/12 · 跟上 · Trakt 還沒收錄 2 集");
    expect(html).toContain("從 Trakt 讀到的");
    expect(html).toContain("2/12 · 對照未定，不計入總數");
    expect(html).toContain("停在 5/12，20 天沒看");
    expect(html).toContain("評分分布");
    expect(html).toContain("8 分：6 筆");
    expect(html).toContain("開啟 MovieHub 看完整統計");
  });

  it("without a member token the button is not there; too few ratings say so; no plays, no bars", () => {
    const html = render({ dashboard: dashboard({ ratings: { counts: [0, 0, 0, 0, 0, 0, 0, 1, 0, 0], total: 1, enough: false }, bars: [], resume: [], stalled: [], sync: { state: "never", fetched_at: null, items: 0, skipped: 0 } }), member: false, moviehub_url: "" });
    expect(html).not.toContain("開啟 MovieHub");
    expect(html).toContain("網站會員");
    expect(html).toContain("資料還不夠（只有 1 筆評分）");
    expect(html).toContain("這段時間沒有觀看紀錄");
    expect(html).not.toContain("繼續播放");
    expect(html).toContain("沒有停滯的作品");
  });

  it("全部 has no comparison and says the range is everything", () => {
    const html = render({ dashboard: dashboard({ range: "all", since: null, until: null, previous_label: null, episodes: { distinct: 400, rewatches: 0, movies: 0, previous: null }, finished_previous: null }), member: false, moviehub_url: "" });
    expect(html).toContain("看了 400 集");
    expect(html).not.toContain("比上季");
    expect(html).toContain("從有紀錄開始");
    expect(html).toContain("每年集數");
  });

  it("a bar is a button with its count; an empty chart draws nothing", () => {
    const html = renderToString(<Bars bars={dashboard().bars} />);
    expect(html).toContain('aria-label="10/1：2 集"');
    expect(html).toContain('aria-label="10/8：0 集"');
    expect(renderToString(<Bars bars={[{ start: "x", label: "x", count: 0, items: [] }]} />)).toContain("這段時間沒有觀看紀錄");
    // nothing watched draws nothing
    const bar = (label: string, count: number) => ({ start: label, label, count, items: [] });
    expect(renderToString(<Bars bars={[bar("a", 2), bar("b", 0), bar("c", 1)]} />).match(/min-h-0\.5/g)).toHaveLength(2);
    expect(renderToString(<RatingBars counts={[0, 0, 0, 0, 0, 1, 3, 2, 0, 0]} />).match(/min-h-0\.5/g)).toHaveLength(3);
  });
});
