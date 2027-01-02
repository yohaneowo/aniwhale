import { useCallback, useEffect, useRef, useState } from "react";
import { errorText } from "@/lib/api";
import { memberApi } from "@/lib/member";
import type { AnimeStatistics, MemberStatistics } from "@/lib/member-types";

/** The radar's axes, clockwise from the top, as on the website (moviehub/stats.ts). */
export const AXES = ["bite", "fresh", "volume", "depth", "diversity"] as const;
export type Axis = (typeof AXES)[number];
export const AXIS_LABEL: Record<Axis, string> = { bite: "毒舌", fresh: "探索", volume: "數量", depth: "深度", diversity: "多樣性" };
/** What an axis measures, for its tooltip. */
export const AXIS_NOTE: Record<Axis, string> = {
  bite: "平均比 Bangumi 低 1 分就是滿分",
  fresh: "首播一年內看的比例",
  volume: "看過的部數不少於網站上多少人",
  depth: "已播出的集數平均看了多少",
  diversity: "看過的類型分布得多平均",
};

/** By the two axes, in the alphabet's order. */
const TITLES: Record<string, string> = {
  "bite+fresh": "辛辣首映客",
  "bite+diversity": "挑剔雜食家",
  "bite+depth": "嚴苛作者派",
  "bite+volume": "毒舌老饕",
  "diversity+fresh": "新片探險家",
  "depth+fresh": "導演追隨者",
  "fresh+volume": "院線常客",
  "depth+diversity": "系統收藏家",
  "diversity+volume": "片海漫遊者",
  "depth+volume": "影史考據派",
};

/** What the website calls this style, and the two axes that stand out (none when nothing does). */
export function styleTitle(style: AnimeStatistics["style"]): { title: string; top: Axis[] } {
  const ranked = [...AXES].sort((a, b) => (style[b] ?? -1) - (style[a] ?? -1)).slice(0, 2);
  if (ranked.every((a) => (style[a] ?? 0) <= 0)) return { title: "均衡影迷", top: [] };
  return { title: TITLES[[...ranked].sort().join("+")], top: ranked.filter((a) => (style[a] ?? 0) > 0) };
}

const GENRES: Record<string, string> = {
  Action: "動作",
  Adventure: "冒險",
  Comedy: "喜劇",
  Drama: "劇情",
  Ecchi: "輕色情",
  Fantasy: "奇幻",
  Hentai: "成人",
  Horror: "恐怖",
  "Mahou Shoujo": "魔法少女",
  Mecha: "機戰",
  Music: "音樂",
  Mystery: "懸疑",
  Psychological: "心理",
  Romance: "戀愛",
  "Sci-Fi": "科幻",
  "Slice of Life": "日常",
  Sports: "運動",
  Supernatural: "超自然",
  Thriller: "驚悚",
};

/** The biggest genres by name, the rest together as 其他; whole percents that add up to 100. */
export function genreSlices(genres: AnimeStatistics["genres"], most = 6): { label: string; percent: number }[] {
  if (genres.length === 0) return [];
  const named = genres.filter((g) => g.name !== null).slice(0, most);
  const rest = 1 - named.reduce((n, g) => n + g.share, 0);
  const rows = named.map((g) => ({ label: GENRES[g.name!] ?? g.name!, exact: g.share * 100 }));
  if (rest > 0.0005) rows.push({ label: "其他", exact: rest * 100 });
  const slices = rows.map((r) => ({ label: r.label, percent: Math.floor(r.exact) }));
  // the whole points lost by rounding down go to those that lost most
  const order = rows.map((r, i) => ({ i, lost: r.exact - Math.floor(r.exact) })).sort((a, b) => b.lost - a.lost);
  const left = 100 - slices.reduce((n, s) => n + s.percent, 0);
  for (const { i } of order.slice(0, left)) slices[i].percent++;
  return slices.filter((s) => s.percent > 0);
}

/** A line of 13px text and a little air. */
const LINE = 16;

/**
 * Where the names of a ring's slices go: beside the middle of each slice, `r` from the centre. Names of thin
 * neighbours would lie on each other, so on each side they are moved apart along the ring.
 */
export function ringLabels(percents: number[], r: number): { x: number; y: number; anchor: "start" | "middle" | "end" }[] {
  let from = 0;
  const spots = percents.map((p) => {
    const turn = ((from + p / 2) / 100) * 2 * Math.PI;
    from += p;
    return { x: Math.sin(turn) * r, y: -Math.cos(turn) * r, side: turn <= Math.PI ? 1 : -1 };
  });
  for (const side of [1, -1]) {
    const column = spots.filter((s) => s.side === side).sort((a, b) => a.y - b.y);
    const at = column.map((s) => s.y);
    for (let i = 1; i < at.length; i++) at[i] = Math.max(at[i], at[i - 1] + LINE);
    for (let i = at.length - 1, most = r; i >= 0; most = at[i] - LINE, i--) at[i] = Math.min(at[i], most);
    column.forEach((s, i) => {
      if (at[i] === s.y) return;
      s.y = at[i];
      s.x = side * Math.sqrt(Math.max(0, r * r - s.y * s.y));
    });
  }
  return spots.map((s) => {
    const alone = spots.every((o) => o === s || Math.abs(o.y - s.y) >= LINE);
    if (Math.abs(s.x) < 12 && alone) return { x: s.x, y: s.y, anchor: "middle" };
    // two at the very top or bottom, one on each side: a gap between them
    return { x: s.side * Math.max(5, Math.abs(s.x)), y: s.y, anchor: s.side > 0 ? "start" : "end" };
  });
}

export const ROLE_LABEL: Record<string, string> = { studio: "動畫製作", director: "監督", original: "原作", music: "音樂", chiefAnimationDirector: "總作畫監督" };

/** The member's mean and Bangumi's, of the same works where they can be compared. */
export function meansOf(a: AnimeStatistics): { mine: string | null; bangumi: string | null } {
  const mine = a.compared?.mine ?? a.mean;
  return { mine: mine === null ? null : mine.toFixed(1), bangumi: a.compared ? a.compared.bangumi.toFixed(1) : null };
}

/** null: nobody signed in, or the site has none of it. */
export type Taste = { statistics: MemberStatistics | null; error: string | null };

/** How long a page waits for the website before it shows the app's own numbers. */
const PATIENCE_MS = 600;

/**
 * The website's 觀影統計: what is kept at once, then asked again when that is older than an hour.
 * undefined: not known yet. `reload` asks the website now.
 */
export function useTaste(): { taste: Taste | undefined; busy: boolean; reload: () => void } {
  const [taste, setTaste] = useState<Taste>();
  const [busy, setBusy] = useState(false);
  const run = useRef(0);
  const ask = useCallback((refresh: boolean) => {
    const mine = ++run.current;
    const answer = (statistics: MemberStatistics | null, error: string | null) => {
      if (mine === run.current) setTaste({ statistics, error });
    };
    setBusy(true);
    void (async () => {
      try {
        let found = await memberApi.statistics(refresh);
        answer(found, found?.error ?? null);
        if (!refresh && found?.stale) {
          found = await memberApi.statistics(true);
          answer(found, found?.error ?? null);
        }
      } catch (e) {
        answer(null, errorText(e));
      }
      if (mine === run.current) setBusy(false);
    })();
  }, []);
  useEffect(() => {
    ask(false);
    const timer = setTimeout(() => setTaste((t) => t ?? { statistics: null, error: null }), PATIENCE_MS);
    return () => {
      run.current++;
      clearTimeout(timer);
    };
  }, [ask]);
  return { taste, busy, reload: useCallback(() => ask(true), [ask]) };
}
