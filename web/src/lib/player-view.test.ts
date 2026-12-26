import { describe, expect, it } from "vitest";
import type { NowPlaying } from "@/lib/media-types";
import { playStateLabel, playerLayout, sameRect, viewRect, viewSequence } from "@/lib/player-view";
import { formatTime } from "@/lib/format";

const now = (over: Partial<NowPlaying> = {}): NowPlaying => ({
  id: 1,
  title: "A 第 5 集",
  source: "file",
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
  position: 65,
  duration: 1420,
  fullscreen: false,
  ...over,
});

describe("playerLayout (phase 3a: the player inside the app)", () => {
  it("shows the video big on 正在播放, small on every other page, whole-window in full screen, not at all when nothing plays", () => {
    expect(playerLayout(now(), "playing", false)).toBe("page");
    for (const page of ["shelf", "calendar", "library", "cache", "plans", "settings", "work"] as const) {
      expect(playerLayout(now(), page, false), page).toBe("mini");
    }
    expect(playerLayout(now(), "shelf", true)).toBe("fullscreen");
    expect(playerLayout(now(), "playing", true)).toBe("fullscreen");
    expect(playerLayout(null, "playing", false)).toBe("none");
    expect(playerLayout(null, "shelf", true)).toBe("none");
  });
});

describe("viewRect", () => {
  it("is the measured box to a tenth of a pixel, or nothing for an empty box", () => {
    expect(viewRect({ left: 16, top: 56.333, width: 1168, height: 657.04 })).toEqual({ x: 16, y: 56.3, w: 1168, h: 657 });
    expect(viewRect({ left: 0, top: 0, width: 0, height: 100 })).toBeNull();
    expect(viewRect({ left: 0, top: 0, width: 100, height: -1 })).toBeNull();
  });

  it("knows when nothing changed, and numbers requests upwards", () => {
    const a = { x: 1, y: 2, w: 3, h: 4 };
    expect(sameRect(a, { ...a })).toBe(true);
    expect(sameRect(a, { ...a, w: 5 })).toBe(false);
    expect(sameRect(null, null)).toBe(true);
    expect(sameRect(a, null)).toBe(false);
    const next = viewSequence(() => 0);
    expect([next(), next(), next()]).toEqual([1, 2, 3]);
  });

  it("starts a reloaded document after the last layout and hide from the old one", () => {
    const before = viewSequence(() => 1_800_000_000_000);
    before();
    const hide = before();
    const after = viewSequence(() => 1_800_000_000_001);
    expect(after()).toBeGreaterThan(hide);
    expect(Number.isSafeInteger(after())).toBe(true);
  });
});

describe("playStateLabel", () => {
  it("says playing or paused, with the position and length", () => {
    expect(playStateLabel(now(), formatTime)).toBe("播放中 1:05 / 23:40");
    expect(playStateLabel(now({ paused: true }), formatTime)).toBe("已暫停 1:05 / 23:40");
    expect(playStateLabel(now({ duration: null }), formatTime)).toBe("播放中 1:05");
    expect(playStateLabel(now({ position: null, duration: null }), formatTime)).toBe("播放中");
  });
});
