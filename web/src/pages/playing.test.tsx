import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { NowPlaying } from "@/lib/media-types";
import { NavProvider } from "@/lib/nav";
import { PlayingPage } from "@/pages/playing";

const now = (over: Partial<NowPlaying> = {}): NowPlaying => ({
  id: 1,
  title: "罗梅莉亚战记 第 5 集",
  source: "cache",
  media_key: "abc:1",
  danmaku: "matched",
  danmaku_note: null,
  danmaku_loaded: true,
  offset: 0,
  shift: 0,
  enabled: true,
  shown: 300,
  work_id: 7,
  episode: 5,
  paused: false,
  position: 65,
  duration: 1420,
  fullscreen: false,
  ...over,
});
const noop = () => undefined;
const asyncNoop = async () => undefined;
const render = (n: NowPlaying | null) =>
  renderToString(
    <NavProvider>
      <PlayingPage now={n} onNow={asyncNoop} onToast={noop} onPlayStarted={noop} />
    </NavProvider>,
  ).replaceAll("<!-- -->", "");

describe("PlayingPage (phase 3a)", () => {
  it("with nothing playing says so and where to press play", () => {
    const html = render(null);
    expect(html).toContain("沒有正在播放的影片");
    expect(html).not.toContain('data-slot="video-area"');
  });

  it("shows the video area, what plays, its state and the controls around it", () => {
    const html = render(now());
    expect(html).toContain('data-slot="video-area"');
    expect(html).toContain("罗梅莉亚战记 第 5 集");
    expect(html).toContain("快取");
    expect(html).toContain("第 5 集");
    expect(html).toContain("播放中 1:05 / 23:40");
    expect(html).toContain("作品頁");
    expect(html).toContain("全螢幕");
    expect(html).toContain("停止播放");
    // the danmaku controls (the former bar) are here now
    expect(html).toContain("彈幕：顯示中（300 條）");
    expect(html).toContain("時間偏移");
    expect(html).toContain("重新比對");
    // 選源 for this episode
    expect(html).toContain("找第 5 集的來源");
  });

  it("in full screen offers to leave it; without a work offers neither the work page nor 選源", () => {
    expect(render(now({ fullscreen: true }))).toContain("離開全螢幕");
    const html = render(now({ work_id: null, episode: null, source: "file", title: "video.mkv" }));
    expect(html).toContain("本機檔");
    expect(html).toContain("video.mkv");
    expect(html).not.toContain("作品頁");
    expect(html).not.toContain("的來源");
    expect(html).not.toContain("第 5 集");
  });

  it("paused shows as paused", () => {
    expect(render(now({ paused: true }))).toContain("已暫停 1:05 / 23:40");
  });
});
