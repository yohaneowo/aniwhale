import type { NowPlaying, ViewRect } from "@/lib/media-types";
import type { Page } from "@/lib/nav";

// Phase 3a: the player is inside the app's window. mpv draws into a child window the app places
// over the page's video area, so the page only decides where that area is: on the 正在播放 page
// it is the big video box; on any other page, while something plays, it is a small box in the
// lower-right corner (the video keeps playing); in full screen it is the whole window; with
// nothing playing there is none.

export type PlayerLayout = "page" | "mini" | "fullscreen" | "none";

/**
 * Where the video shows for this page and state. Full screen wins (the window is full-screen
 * for the video); otherwise the 正在播放 page shows it big, every other page small.
 */
export function playerLayout(now: NowPlaying | null, page: Page, fullscreen: boolean): PlayerLayout {
  if (!now) return "none";
  if (fullscreen) return "fullscreen";
  return page === "playing" ? "page" : "mini";
}

/** A measured box (getBoundingClientRect) as the rect sent to the app, to a tenth of a CSS pixel. */
export function viewRect(r: { left: number; top: number; width: number; height: number }): ViewRect | null {
  if (!(r.width > 0 && r.height > 0)) return null;
  const t = (v: number) => Math.round(v * 10) / 10;
  return { x: t(r.left), y: t(r.top), w: t(r.width), h: t(r.height) };
}

/** The same rect as last time (nothing to send). */
export function sameRect(a: ViewRect | null, b: ViewRect | null): boolean {
  if (a === null || b === null) return a === b;
  return a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;
}

/**
 * The page's requests to place the player run as separate commands and may arrive out of order,
 * so each carries a number; the app ignores one older than the last it applied.
 */
export function viewSequence(clock = () => performance.timeOrigin + performance.now()) {
  // Rust keeps the last sequence across WebView reloads. Use the same time base across
  // documents, with a counter for measurements in the same clock tick.
  let seq = 0;
  return () => (seq = Math.max(seq + 1, Math.floor(clock() * 1000)));
}

/** What the state line under the video says. */
export function playStateLabel(now: NowPlaying, fmt: (sec: number | null) => string): string {
  const pos = now.position === null ? "" : fmt(now.position);
  const dur = now.duration === null ? "" : fmt(now.duration);
  const time = pos && dur ? `${pos} / ${dur}` : pos;
  const state = now.paused ? "已暫停" : "播放中";
  return time ? `${state} ${time}` : state;
}
