import { describe, expect, it } from "vitest";
import {
  btLabel,
  btPlayBlocked,
  cacheDeletionMessage,
  candidateFields,
  danmakuLabel,
  danmakuSourceLabel,
  episodeSources,
  formatBytes,
  groupCandidates,
  nowPlayingDanmaku,
  offsetLabel,
  playStartedMessage,
  RECHECK_GAP_MS,
  recheckGate,
  recheckMessage,
} from "@/lib/media";
import type { NowPlaying, PlayStarted } from "@/lib/media-types";
import { cand, list } from "@/lib/media-fixtures";

const now = (over: Partial<NowPlaying> = {}): NowPlaying => ({
  id: 1,
  title: "A 第 5 集",
  source: "bt",
  media_key: "abc:1",
  danmaku: "matched",
  danmaku_note: null,
  danmaku_loaded: true,
  offset: 0,
  shift: 0,
  enabled: true,
  shown: 120,
  work_id: 7,
  episode: 5,
  paused: false,
  position: null,
  duration: null,
  fullscreen: false,
  ...over,
});

describe("media helpers", () => {
  it("formats sizes", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(102400)).toBe("100 KB");
    expect(formatBytes(734003200)).toBe("700 MB");
    expect(formatBytes(null)).toBe("?");
  });

  it("shows what the parser read: group, episode, resolution, subtitles", () => {
    const f = candidateFields(cand());
    expect(f).toEqual({ group: "LoliHouse", episode: "第 05 集", season: "—", resolution: "1080p", subs: "簡中／繁中（內封）" });
    expect(candidateFields(cand({ is_batch: true, episode: "01-12" })).episode).toBe("合集 01-12");
    expect(candidateFields(cand({ group: null, resolution: null, langs: [] }))).toMatchObject({ group: "（不明）", resolution: "不明", subs: "不明（內封）" });
  });

  it("keeps similar names apart from this work", () => {
    const g = groupCandidates(list([cand(), cand({ this_episode: false, episode: "04" }), cand({ same_work: false, this_episode: false })]));
    expect(g.thisEpisode.map(([, i]) => i)).toEqual([0]);
    expect(g.sameWork.map(([, i]) => i)).toEqual([1]);
    expect(g.otherNames.map(([, i]) => i)).toEqual([2]);
  });

  it("danmaku labels: 彈幕未啟用 without a device token or while the proxy is off", () => {
    const off = { state: "not_configured" as const, reason: "沒有注入" };
    const ready = { state: "ready" as const, name: "網站的彈幕代理" };
    expect(danmakuSourceLabel(off)).toBe("彈幕未啟用");
    expect(danmakuSourceLabel(ready)).toBe("彈幕來源：網站的彈幕代理");
    expect(danmakuLabel(null, off)).toBe("彈幕未啟用");
    expect(danmakuLabel(null, ready)).toContain("還沒匹配");
    const view = { media_key: "k", state: "matched" as const, count: 321, enabled: false, offset: 1.5, title: "", candidates: [] };
    expect(danmakuLabel(view, ready)).toBe("彈幕：321 條（已關閉），偏移 +1.5 秒");
    expect(danmakuLabel({ ...view, state: "confirm" }, ready)).toBe("彈幕：待確認");
    expect(nowPlayingDanmaku(now())).toBe("彈幕：顯示中（120 條）");
    expect(nowPlayingDanmaku(now({ enabled: false }))).toBe("彈幕：已隱藏（120 條）");
    expect(nowPlayingDanmaku(now({ danmaku: "unconfigured", danmaku_note: "x" }))).toBe("彈幕未啟用");
    expect(nowPlayingDanmaku(now({ danmaku: "error", danmaku_note: "403" }))).toBe("彈幕：出錯了：403");
  });

  it("offsets", () => {
    expect(offsetLabel(0)).toBe("0 秒");
    expect(offsetLabel(1.25)).toBe("+1.3 秒");
    expect(offsetLabel(-0.5)).toBe("-0.5 秒");
  });

  it("every source of an episode: local file, BT, cache", () => {
    const file = { id: 1, folder_id: 1, path: "a.mkv", size: 1, episode: 5, position_sec: null, duration_sec: null, percent: null };
    const bt = (over = {}) => ({ id: 1, title: "t", state: "stopped" as const, finished: false, percent: 40.7, have_bytes: 1, file_len: 2, ...over });
    expect(episodeSources([file], { bt: [bt({ finished: true })], danmaku: null })).toEqual(["本機檔", "快取（已下載）"]);
    expect(episodeSources([], { bt: [bt({ state: "running", percent: 12.9 })], danmaku: null })).toEqual(["BT 下載中 12%"]);
    expect(btLabel(bt())).toBe("BT 未完成 40%");
    expect(btLabel(bt({ percent: null }))).toBe("BT（還沒開始）");
    expect(episodeSources([file, file], undefined)).toEqual(["本機檔 ×2"]);
  });

  it("BT play is blocked while BT is off (the default)", () => {
    expect(btPlayBlocked(false, false)).toContain("BT 沒有開啟");
    expect(btPlayBlocked(true, true)).toContain("送出");
    expect(btPlayBlocked(true, false)).toBeNull();
  });

  it("says when a delete kept files another item uses (H07)", () => {
    expect(cacheDeletionMessage({ removed: 0, shared: true, pending: 0 })).toContain("別的項目在用");
    expect(cacheDeletionMessage({ removed: 0, shared: false, pending: 1 })).toContain("之後會再刪");
    expect(cacheDeletionMessage({ removed: 1, shared: false, pending: 0 })).toBe("已刪除");
  });
});

describe("playStartedMessage (phase 2A fix 5)", () => {
  const r = (over: Partial<PlayStarted> = {}): PlayStarted => ({ file_id: 1, item_id: 0, resume_from: null, source: "file", file_name: "a.mkv", already: false, raised: false, ...over });
  it("says a new play started, and where it resumes", () => {
    expect(playStartedMessage(r())).toBe("開始播放（在「正在播放」分頁）。");
    expect(playStartedMessage(r({ resume_from: 75 }))).toBe("開始播放（在「正在播放」分頁），從 1:15 繼續。");
  });
  it("says it already plays and no new player opened (phase 3a: the page switches to 正在播放)", () => {
    expect(playStartedMessage(r({ already: true, raised: true }))).toBe("這一集已經在播放：已切到「正在播放」。");
    expect(playStartedMessage(r({ already: true, raised: false }))).toBe("這一集已經在播放（沒有再開一個播放器）。");
  });
});

describe("重新比對 (owner 2026-11-29)", () => {
  it("counts a video once in 10 s", () => {
    expect(RECHECK_GAP_MS).toBe(10_000);
    const g = recheckGate();
    expect(g.take("a", 1_000)).toBe(true);
    expect(g.take("a", 1_300)).toBe(false);
    expect(g.take("a", 10_999)).toBe(false);
    expect(g.take("b", 2_000)).toBe(true);
    expect(g.take("a", 11_000)).toBe(true);
    expect(g.take("a", 12_000)).toBe(false);
  });

  it("says what it found", () => {
    expect(recheckMessage({ media_key: "k", state: "matched" })).toBe("重新比對：找到彈幕了");
    expect(recheckMessage({ media_key: "k", state: "confirm" })).toContain("候選");
    expect(recheckMessage({ media_key: "k", state: "none" })).toBe("重新比對：網站還是找不到這個檔案");
    expect(recheckMessage(null)).toBe("重新比對：出錯了");
  });
});
