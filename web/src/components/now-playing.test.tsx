import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { NowPlayingBar } from "@/components/now-playing";
import type { NowPlaying } from "@/lib/media-types";

const now = (over: Partial<NowPlaying> = {}): NowPlaying => ({
  id: 1,
  title: "罗梅莉亚战记 第 5 集",
  source: "bt",
  media_key: "abc:1",
  danmaku: "matched",
  danmaku_note: null,
  danmaku_loaded: true,
  offset: 1.5,
  shift: 0,
  enabled: true,
  shown: 300,
  work_id: 7,
  episode: 5,
  paused: false,
  position: 300,
  duration: 1420,
  fullscreen: false,
  ...over,
});
const noop = () => undefined;
const render = (n: NowPlaying, locked = false) =>
  renderToString(<NowPlayingBar now={n} locked={locked} onOffset={noop} onToggle={noop} onRecheck={noop} />).replaceAll("<!-- -->", "");
const recheck = (html: string) => html.match(/<button[^>]*>(?:(?!<\/button>).)*重新比對<\/button>/)?.[0] ?? null;

describe("NowPlayingBar", () => {
  it("offers the time offset and the switch for loaded danmaku", () => {
    const html = render(now());
    expect(html).toContain("彈幕：顯示中（300 條）");
    expect(html).toContain('aria-label="彈幕提早 0.5 秒"');
    expect(html).toContain('aria-label="彈幕延後 0.5 秒"');
    expect(html).toContain("+1.5 秒");
    expect(html).toContain("關閉彈幕");
    expect(render(now({ enabled: false }))).toContain("顯示彈幕");
  });

  it("without a source it says 彈幕未啟用 and offers nothing", () => {
    const html = render(now({ danmaku: "unconfigured", media_key: null, danmaku_loaded: false }));
    expect(html).toContain("彈幕未啟用");
    expect(html).not.toContain("時間偏移");
  });

  it("offers 重新比對 for a video with a danmaku row, also when nothing was found (owner 2026-11-29)", () => {
    for (const danmaku of ["none", "confirm", "matched", "error"] as const) {
      const b = recheck(render(now({ danmaku, danmaku_loaded: danmaku === "matched" })));
      expect(b, danmaku).not.toBeNull();
      expect(b).not.toContain('disabled=""');
    }
    expect(recheck(render(now({ danmaku: "loading", media_key: null, danmaku_loaded: false })))).toBeNull();
    expect(recheck(render(now({ danmaku: "unconfigured", media_key: null, danmaku_loaded: false })))).toBeNull();
    // locked while Trakt is written to
    expect(recheck(render(now({ danmaku: "none", danmaku_loaded: false }), true))).toContain('disabled=""');
  });

  it("controls are locked while Trakt is being written to", () => {
    for (const locked of [true, false]) {
      const controls = render(now(), locked).match(/<button\b[^>]*>.*?<\/button>|<input\b[^>]*>/g) ?? [];
      for (const label of ["重新比對", "彈幕提早 0.5 秒", "彈幕時間偏移（秒）", "彈幕延後 0.5 秒", "關閉彈幕"]) {
        const control = controls.find((s) => s.includes(label));
        expect(control, label).toBeDefined();
        expect(control?.includes('disabled=""'), label).toBe(locked);
      }
    }
  });
});
