import { expect, it } from "vitest";
import type { AnimeStatistics } from "@/lib/member-types";
import { AXES, genreSlices, meansOf, ringLabels, styleTitle } from "@/lib/taste";

const style = (over: Partial<AnimeStatistics["style"]> = {}) => ({ bite: 0, fresh: 0, volume: 0, depth: 0, diversity: 0, ...over });

it("names every pair of axes, whichever is higher", () => {
  const titles = new Set<string>();
  for (const a of AXES) {
    for (const b of AXES) {
      if (a === b) continue;
      const found = styleTitle(style({ [a]: 90, [b]: 80 }));
      expect(found.title, `${a} ${b}`).toBeTruthy();
      expect(found.top).toEqual([a, b]);
      expect(styleTitle(style({ [a]: 80, [b]: 90 })).title).toBe(found.title);
      titles.add(found.title);
    }
  }
  expect(titles.size).toBe(10);
  expect(styleTitle(style({ volume: 90, diversity: 80 })).title).toBe("片海漫遊者");
});

it("nothing stands out when nothing is measured; one axis alone is named alone", () => {
  expect(styleTitle(style({ bite: null, volume: null }))).toEqual({ title: "均衡影迷", top: [] });
  // equal axes: in the website's order
  expect(styleTitle(style({ depth: 50, bite: null }))).toEqual({ title: "導演追隨者", top: ["depth"] });
});

it("the genres shown add up to 100 and the rest is 其他", () => {
  const genres = [
    { name: "Fantasy", share: 0.335 },
    { name: "Slice of Life", share: 0.335 },
    { name: "Iyashikei", share: 0.28 },
    { name: null, share: 0.05 },
  ];
  const slices = genreSlices(genres);
  expect(slices.map((s) => s.label)).toEqual(["奇幻", "日常", "Iyashikei", "其他"]);
  expect(slices.reduce((n, s) => n + s.percent, 0)).toBe(100);
  expect(genreSlices(genres, 1).map((s) => s.percent).reduce((a, b) => a + b)).toBe(100);
  expect(genreSlices([])).toEqual([]);
  expect(genreSlices([{ name: "Action", share: 1 }])).toEqual([{ label: "動作", percent: 100 }]);
});

it("keeps the names around the ring apart, however thin the slices", () => {
  const wide = 90; // 「魔法少女 24%」, the longest
  const shares = [[98, 1, 1], [100], [50, 50], [24, 19, 16, 14, 12, 9, 6], [1, 1, 1, 1, 1, 1, 94], [49, 1, 1, 49], [47, 47, 2, 1, 1, 1, 1], [45, 44, 7, 1, 1, 1, 1], [40, 3, 2, 2, 2, 2, 49]];
  for (const percents of shares) {
    const boxes = ringLabels(percents, 110).map(({ x, y, anchor }) => ({ y, left: anchor === "start" ? x : anchor === "end" ? x - wide : x - wide / 2 }));
    boxes.forEach((a, i) => {
      expect(Math.abs(a.y), `${percents}`).toBeLessThanOrEqual(110.001);
      for (const b of boxes.slice(i + 1)) expect(Math.abs(a.y - b.y) > 15.9 || Math.abs(a.left - b.left) >= wide, `${percents}`).toBe(true);
    });
  }
  const [only] = ringLabels([100], 110);
  expect(only.anchor).toBe("middle");
});

it("compares the means over the same works", () => {
  const anime = { mean: 7.44, compared: { count: 3, mine: 6.8, bangumi: 7.12, above: 1 } } as AnimeStatistics;
  expect(meansOf(anime)).toEqual({ mine: "6.8", bangumi: "7.1" });
  expect(meansOf({ ...anime, compared: null })).toEqual({ mine: "7.4", bangumi: null });
  expect(meansOf({ ...anime, compared: null, mean: null })).toEqual({ mine: null, bangumi: null });
});
