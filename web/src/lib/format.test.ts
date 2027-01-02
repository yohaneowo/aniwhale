import { describe, expect, it } from "vitest";
import {
  episodeRanges,
  formatTime,
  groupShelf,
  isRemoval,
  opLine,
  outcomeMessage,
  placementText,
  planCounts,
  playbackMessage,
  scanMessage,
} from "@/lib/format";
import type { MappingRow, ShelfItem, StoredPlan, WriteOp } from "@/lib/types";

describe("episodeRanges", () => {
  it("collapses runs", () => {
    expect(episodeRanges([1, 2, 3, 5, 7, 8])).toBe("1–3、5、7–8");
    expect(episodeRanges([4])).toBe("4");
    expect(episodeRanges([3, 1, 2, 2])).toBe("1–3");
    expect(episodeRanges([])).toBe("");
  });
});

describe("opLine", () => {
  const all: WriteOp[] = [
    { op: "add_history", season: 1, episodes: [13, 14, 15] },
    { op: "add_movie_history" },
    { op: "add_watchlist", season: 2 },
    { op: "add_movie_watchlist" },
    { op: "set_season_rating", season: 1, value: 9 },
    { op: "remove_season_rating", season: 1 },
    { op: "set_movie_rating", value: 7 },
    { op: "remove_movie_rating" },
    { op: "set_show_rating", value: 8 },
    { op: "remove_show_rating" },
  ];
  it("describes every op in words", () => {
    for (const op of all) expect(opLine(op, "show").length).toBeGreaterThan(3);
    expect(opLine(all[0], "show")).toBe("觀看紀錄：第 1 季第 13–15 集（3 集）");
    expect(opLine(all[8], "show")).toContain("各季平均");
  });
  it("flags removals", () => {
    expect(all.filter(isRemoval).map((o) => o.op)).toEqual(["remove_season_rating", "remove_movie_rating", "remove_show_rating"]);
    expect(planCounts(all)).toEqual({ episodes: 3, other: 9, removals: 3 });
  });
});

describe("outcomeMessage", () => {
  it("says plainly that a dry run sent nothing", () => {
    expect(outcomeMessage({ outcome: "dry_run", plan_id: 1, bodies: [{ path: "/sync/history", body: {} }] })).toContain("沒有送出");
    expect(outcomeMessage({ outcome: "written", plan_id: 1, results: [{ path: "/sync/history", status: 201, response: {} }] })).toContain("已寫入");
    expect(outcomeMessage({ outcome: "partial", plan_id: 1, results: [], error: null })).toContain("核對");
  });
});

describe("scanMessage (2M5)", () => {
  it("reports unreadable sub-folders after a re-scan too", () => {
    const r = { folder_id: 1, files: 3, with_episode: 2, removed: 0, unreadable: [] as string[] };
    expect(scanMessage(r)).toBe("找到 3 個影片檔，其中 2 個認出集數。");
    expect(scanMessage({ ...r, unreadable: ["D:\\nas\\s2"] })).toContain("有 1 個子資料夾這次讀不到");
  });
});

describe("groupShelf", () => {
  const item = (id: number, shelf: ShelfItem["work"]["shelf"]): ShelfItem => ({
    work: { id, bgm_id: id, name: `w${id}`, name_cn: "", air_date: null, platform: "TV", eps: 12, image_url: "", shelf },
    mapping_status: null,
    files: 0,
    watched: 0,
    rating: null,
    pending_plan: false,
  });
  it("puts every work in exactly one shelf", () => {
    const g = groupShelf([item(1, "watching"), item(2, "want"), item(3, "watched"), item(4, null), item(5, "watching")]);
    expect(g.watching.map((i) => i.work.id)).toEqual([1, 5]);
    expect(g.want).toHaveLength(1);
    expect(g.watched).toHaveLength(1);
    expect(g.none).toHaveLength(1);
  });
});

describe("formatTime / placementText", () => {
  it("formats", () => {
    expect(formatTime(65)).toBe("1:05");
    expect(formatTime(3725)).toBe("1:02:05");
    expect(formatTime(null)).toBe("");
  });
  it("describes the Trakt target", () => {
    const m = { trakt_id: 9, trakt_title: "X (2020)", kind: "show", season: 1, episode_start: 13 } as MappingRow;
    expect(placementText(m)).toBe("X (2020) 第 1 季，從第 13 集開始");
    expect(placementText(null)).toBe("還沒有對照");
  });
});

describe("playbackMessage", () => {
  const plan = { id: 7 } as StoredPlan;
  it("tells what happens after mpv closes", () => {
    const base = { play_id: 1, version: 1, file_id: 1, work_id: 1, episode: 3, error: null, note: null };
    expect(playbackMessage({ ...base, percent: 40, watched: false, prepared: null })).toContain("繼續");
    expect(playbackMessage({ ...base, percent: 95, watched: true, prepared: { kind: "plan", plan } })).toContain("待確認的 Trakt 差異 #7");
    expect(playbackMessage({ ...base, percent: 95, watched: true, prepared: { kind: "no_plan", reason: "還沒登入 Trakt" } })).toContain("還沒登入");
    expect(playbackMessage({ ...base, percent: null, watched: false, prepared: null, error: "boom" })).toContain("boom");
    // 2H10 / 2H11: nothing recorded, and the owner is told why
    expect(playbackMessage({ ...base, percent: 100, watched: false, prepared: null, note: "檔名認不出集數，不當成看過正片（只記續播位置）" })).toContain("認不出集數");
  });
});
