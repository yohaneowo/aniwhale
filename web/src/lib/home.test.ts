import { describe, expect, it } from "vitest";
import { dayLabel, homeQueue, ratingMean, weekOf } from "@/lib/home";
import type { DayRow, ResumeRow } from "@/lib/stats-types";
import type { Shelf, ShelfItem } from "@/lib/types";

const item = (id: number, shelf: Shelf | null = "watching"): ShelfItem => ({
  work: { id, bgm_id: null, name: `W${id}`, name_cn: "", air_date: null, platform: "TV", eps: 12, image_url: "", shelf },
  mapping_status: null, files: 0, watched: 0, rating: null, pending_plan: false,
});
const stop = (work_id: number | null, episode: number, at: string): ResumeRow => ({
  work_id, title: "t", episode, position_sec: 1, duration_sec: 2, percent: 50, updated_at: at, source: { kind: "file", file_id: episode },
});
/** `counts` for the days that end at `last` */
const days = (last: string, counts: number[]): DayRow[] => {
  const [y, m, d] = last.split("-").map(Number);
  return counts.map((episodes, i) => {
    const day = new Date(y, m - 1, d - (counts.length - 1 - i));
    return { date: `${day.getFullYear()}-${String(day.getMonth() + 1).padStart(2, "0")}-${String(day.getDate()).padStart(2, "0")}`, episodes, works: [] };
  });
};

describe("homeQueue", () => {
  it("leads with the newest stop of each work, then loose files, then the rest of 在看", () => {
    const q = homeQueue([item(1), item(2), item(3), item(4, "want")], [stop(1, 3, "2026-01-01"), stop(null, 9, "2026-01-05"), stop(2, 5, "2026-01-03"), stop(2, 4, "2026-01-02")]);
    expect(q.map((e) => [e.key, e.resume?.episode ?? null])).toEqual([["work-2", 5], ["work-1", 3], ["file-9", 9], ["work-3", null]]);
  });
  it("is empty for an empty shelf, and stays short", () => {
    expect(homeQueue([], [])).toEqual([]);
    expect(homeQueue(Array.from({ length: 30 }, (_, i) => item(i + 1)), [])).toHaveLength(8);
  });
});

describe("weekOf", () => {
  const counts = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];
  it("splits at Monday", () => {
    // Saturday: six days of this week, and the seven before them
    expect(weekOf(days("2027-01-02", counts))).toEqual({ days: [9, 10, 11, 12, 13, 14, null], total: 69, last: 2 + 3 + 4 + 5 + 6 + 7 + 8 });
    // Sunday uses all 14, Monday starts again
    expect(weekOf(days("2027-01-03", counts))).toMatchObject({ total: 77, last: 28 });
    expect(weekOf(days("2027-01-04", counts))).toMatchObject({ days: [14, null, null, null, null, null, null], total: 14, last: 70 });
  });
  it("has nothing to say without days", () => {
    expect(weekOf([])).toEqual({ days: [null, null, null, null, null, null, null], total: 0, last: 0 });
  });
});

it("labels the first day and a new month in full, and today", () => {
  const row = days("2027-01-02", [0, 0, 0, 0]);
  expect(row.map((_, i) => dayLabel(row, i))).toEqual(["12/30", "31", "1/1", "今天"]);
});

it("gives a mean only when there are enough ratings", () => {
  expect(ratingMean({ counts: [0, 0, 0, 0, 0, 0, 1, 2, 0, 1], total: 4, enough: true })).toBe("8.3");
  expect(ratingMean({ counts: [0, 0, 0, 0, 0, 0, 0, 1, 0, 0], total: 1, enough: false })).toBeNull();
});
