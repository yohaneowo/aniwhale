import { describe, expect, it } from "vitest";
import { airedAsOfText, barHeights, boardNotice, compareText, episodesNote, openBar, pendingText, progressPercent, progressText, rangeDates, refreshMessage, resumeText, stalledText, syncText } from "@/lib/stats";
import type { ProgressRow } from "@/lib/stats-types";

const row = (over: Partial<ProgressRow> = {}): ProgressRow => ({ work_id: 1, title: "A", watched: 3, total: 12, aired: 5, behind: 2, pending: 0, unlisted: 0, counted: true, last_at: null, aired_as_of: null, ...over });

describe("stats words (phase 3b)", () => {
  it("compares with the previous period, or not at all for 全部", () => {
    expect(compareText(42, 34, "上季")).toBe("比上季 +8");
    expect(compareText(3, 4, "上季")).toBe("比上季 −1");
    expect(compareText(3, 3, "上週")).toBe("和上週一樣");
    expect(compareText(3, null, null)).toBeNull();
  });

  it("rewatches and movies are small print beside the main number", () => {
    expect(episodesNote(0, 0)).toBe("");
    expect(episodesNote(2, 0)).toBe("含重看 2 次");
    expect(episodesNote(2, 1)).toBe("含重看 2 次，另有電影 1 部");
  });

  it("bars scale to the tallest; an empty chart has no height", () => {
    const bar = (count: number) => ({ start: "", label: "", count, items: [] });
    expect(barHeights([bar(2), bar(4), bar(0)])).toEqual([50, 100, 0]);
    expect(barHeights([bar(0), bar(0)])).toEqual([0, 0]);
  });

  it("an open bar that no longer exists (the range changed) is nothing, not a crash", () => {
    const bar = (count: number) => ({ start: "", label: "", count, items: [] });
    expect(openBar([bar(1), bar(2)], 1)?.count).toBe(2);
    expect(openBar([bar(1)], 1)).toBeUndefined();
    expect(openBar([bar(1)], null)).toBeUndefined();
  });

  it("progress rows say how far, how far behind, and what waits", () => {
    expect(progressText(row())).toBe("3/12 · 落後 2 集");
    expect(progressText(row({ behind: 0, pending: 1 }))).toBe("3/12 · 跟上 · 還有 1 集待同步");
    expect(progressText(row({ counted: false, aired: null, behind: null }))).toBe("3/12 · 對照未定，不計入總數");
    expect(progressText(row({ total: null, aired: null, behind: null }))).toBe("3/?");
    // 3b fix 1 (H5): an episode Trakt has not listed yet waits for Trakt, apart from 待同步
    expect(progressText(row({ behind: 0, pending: 1, unlisted: 2 }))).toBe("3/12 · 跟上 · 還有 1 集待同步 · Trakt 還沒收錄 2 集");
    // 3b fix 1 (H8): the page can say how old the aired list is
    expect(airedAsOfText(row({ aired_as_of: new Date(2026, 10, 20, 6, 5).toISOString() }))).toMatch(/^已播 5 集是 11\/20 \d\d:\d\d 從 Trakt 讀到的$/);
    expect(airedAsOfText(row())).toBeNull();
    expect(airedAsOfText(row({ aired: null, aired_as_of: new Date(2026, 10, 20, 6, 5).toISOString() }))).toBeNull();
    expect(progressPercent(row({ pending: 3 }))).toEqual({ watched: 25, pending: 25 });
    expect(progressPercent(row({ total: null }))).toEqual({ watched: 0, pending: 0 });
  });

  it("stalled, resume, pending and sync lines", () => {
    expect(stalledText({ work_id: 1, title: "D", watched: 5, total: 12, days: 20 })).toBe("停在 5/12，20 天沒看");
    expect(resumeText({ work_id: 1, title: "A", episode: 7, position_sec: 750, duration_sec: 1420, percent: 52, updated_at: "", source: { kind: "file", file_id: 1 } })).toBe("A 第 7 集 停在 12:30 / 23:40");
    expect(resumeText({ work_id: null, title: "x.mkv", episode: null, position_sec: 30, duration_sec: null, percent: 10, updated_at: "", source: { kind: "cache", item_id: 1 } })).toBe("x.mkv 停在 0:30");
    expect(pendingText(3, 2)).toBe("還有 3 集待同步，2 部待對照");
    expect(pendingText(0, 0)).toBe("都同步了");
    expect(syncText({ state: "not_logged_in", fetched_at: null, items: 0, skipped: 0 })).toContain("還沒登入 Trakt");
    expect(syncText({ state: "never", fetched_at: null, items: 0, skipped: 0 })).toContain("連線後可讀取");
    const ok = syncText({ state: "ok", fetched_at: "2026-11-29T13:30:00Z", items: 120, skipped: 1 });
    expect(ok).toMatch(/^同步於 \d+\/\d+ \d\d:\d\d（120 筆紀錄，1 筆看不懂、沒算）$/);
    expect(refreshMessage({ outcome: "throttled", next_in_secs: 300 })).toBe("剛問過 Trakt，5 分鐘後再問");
    expect(refreshMessage({ outcome: "updated", history: 2, ratings: 1 })).toBe("已從 Trakt 讀到 2 筆觀看紀錄、1 筆評分");
    expect(refreshMessage({ outcome: "unchanged" })).toBe("Trakt 上沒有新的紀錄");
    expect(refreshMessage({ outcome: "session_changed" })).toContain("登入換了");
    expect(rangeDates(null, null)).toBe("從有紀錄開始");
    expect(rangeDates("2026-09-30T16:00:00Z", "2026-12-31T16:00:00Z")).toMatch(/^\d+\/\d+ – \d+\/\d+$/);
  });
});

describe("boardNotice (phase 3b fix 2, review 2 H2): what is said above the board comes from what the board is of", () => {
  const week = { range: "week", scope: "shelf" } as const;
  const season = { range: "season", scope: "shelf" } as const;
  const allTrakt = { range: "week", scope: "all_trakt" } as const;
  it("says nothing when the board is the selection's and nothing failed", () => {
    expect(boardNotice({ state: "ok" }, week, week)).toBeNull();
    expect(boardNotice({ state: "loading" }, week, week)).toBeNull();
    expect(boardNotice({ state: "loading" }, week, null)).toBeNull();
  });
  it("names the board's own selection while another one loads — also in the moment before the read starts", () => {
    expect(boardNotice({ state: "loading" }, week, season)?.text).toBe("正在讀取本週（書架上已對照的番）…下面仍是本季（書架上已對照的番）的數字");
    expect(boardNotice({ state: "ok" }, week, season)?.reason).toBe("loading");
    expect(boardNotice({ state: "loading" }, allTrakt, week)?.text).toContain("全部 Trakt 歷史");
  });
  it("a failure names the selection it failed for and, when a board of another selection stays, whose it is", () => {
    const n = boardNotice({ state: "failed", error: "database is locked" }, week, season);
    expect(boardNotice({ state: "failed", error: "x" }, allTrakt, week)?.text).toBe("讀不到本週（全部 Trakt 歷史）的數字（x）。下面仍是本週（書架上已對照的番）的數字");
    expect(n?.text).toBe("讀不到本週（書架上已對照的番）的數字（database is locked）。下面仍是本季（書架上已對照的番）的數字");
    expect(n?.retry).toBe(true);
    expect(boardNotice({ state: "failed", error: "x" }, week, null)?.text).toBe("讀不到本週（書架上已對照的番）的數字：x");
    expect(boardNotice({ state: "failed", error: "x" }, week, week)?.text).toBe("重新讀取本週（書架上已對照的番）失敗（x）。下面是上次讀到的本週（書架上已對照的番）數字");
  });
});
