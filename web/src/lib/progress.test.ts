import { expect, it } from "vitest";
import { progressMap, watchedOf } from "@/lib/progress";
import type { ProgressRow } from "@/lib/stats-types";
import type { ShelfItem } from "@/lib/types";

const item: ShelfItem = {
  work: { id: 7, bgm_id: null, name: "A", name_cn: "", air_date: null, platform: "TV", eps: 12, image_url: "", shelf: "watching" },
  mapping_status: "auto", files: 0, watched: 1, rating: null, pending_plan: false,
};
const row = (over: Partial<ProgressRow>): ProgressRow => ({
  work_id: 7, title: "A", watched: 2, total: 12, aired: 6, behind: 4, pending: 0, unlisted: 0, counted: true, last_at: null, aired_as_of: null, ...over,
});

it("uses Trakt's count with 落後 when the mapping is usable, the local one otherwise", () => {
  expect(watchedOf(item, progressMap([])).text).toBe("1/12 集");
  expect(watchedOf(item, progressMap([row({})])).text).toBe("2/12 集 · 落後 4 集");
  expect(watchedOf(item, progressMap([row({ counted: false, behind: null, watched: 5 })])).text).toBe("1/12 集");
  expect(watchedOf({ ...item, work: { ...item.work, eps: null } }, progressMap([]))).toEqual({ text: "1/? 集", percent: 0 });
});

it("never says you are behind on episodes watched here and not written yet", () => {
  expect(watchedOf(item, progressMap([row({ watched: 0, aired: 3, behind: 3, pending: 3 })]))).toEqual({ text: "3/12 集 · 3 集待同步", percent: 25 });
  expect(watchedOf(item, progressMap([row({ pending: 2, unlisted: 1 })])).text).toBe("5/12 集 · 2 集待同步 · 落後 2 集");
});
