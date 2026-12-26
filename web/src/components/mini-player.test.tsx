import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { now as makeNow } from "@/lib/media-fixtures";
import { MiniPlayer } from "@/components/mini-player";

const now = makeNow({ title: "罗梅莉亚战记 第 5 集", media_key: null, danmaku: "loading", danmaku_loaded: false, shown: 0 });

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
