import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MiniPlayer } from "@/components/mini-player";
import type { NowPlaying } from "@/lib/media-types";

const now: NowPlaying = {
  id: 1,
  title: "罗梅莉亚战记 第 5 集",
  source: "bt",
  media_key: null,
  danmaku: "loading",
  danmaku_note: null,
  danmaku_loaded: false,
  offset: 0,
  shift: 0,
  enabled: true,
  shown: 0,
  work_id: 7,
  episode: 5,
  paused: false,
  position: null,
  duration: null,
  fullscreen: false,
};

describe("MiniPlayer (phase 3a: another page is open while the video plays on)", () => {
  it("has the title, a way back to 正在播放, a stop button and the video area", () => {
    const html = renderToString(<MiniPlayer now={now} onOpen={() => undefined} onStop={() => undefined} />).replaceAll("<!-- -->", "");
    expect(html).toContain("罗梅莉亚战记 第 5 集");
    expect(html).toContain('aria-label="回到正在播放"');
    expect(html).toContain('aria-label="停止播放"');
    expect(html).toContain('data-slot="video-area"');
    expect(html).toContain('aria-label="正在播放（縮小）"');
  });
});
