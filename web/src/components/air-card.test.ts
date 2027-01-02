import { expect, it } from "vitest";
import { startsNote } from "@/components/air-card";
import { filterShelf } from "@/pages/shelf";

// a Saturday
const today = new Date(2027, 0, 2, 9);

it("only a later day counts as not started", () => {
  expect(startsNote("2027-01-02", today)).toBeNull();
  expect(startsNote("2027-01-09", today)).toBe("1/9 開播");
  expect(startsNote(null, today)).toBeNull();
  expect(startsNote("2027", today)).toBeNull();
});

it("the shelf search looks in both titles, without case", () => {
  const work = (id: number, name: string, name_cn: string) => ({ work: { id, bgm_id: null, name, name_cn, air_date: null, platform: "TV", eps: 12, image_url: "", shelf: "want" as const }, mapping_status: null, files: 0, watched: 0, rating: null, pending_plan: false });
  const items = [work(1, "ロメリア戦記", "罗梅莉亚战记"), work(2, "Frieren", "芙莉莲")];
  const ids = (q: string) => filterShelf(items, q).map((i) => i.work.id);
  expect(ids(" 战记 ")).toEqual([1]);
  expect(ids("FRIE")).toEqual([2]);
  expect(ids("")).toEqual([1, 2]);
  expect(ids("x")).toEqual([]);
});
