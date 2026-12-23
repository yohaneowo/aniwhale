// Test fixtures of the 放映廳 (docs/phase3d-1-spec.md §6.3 shapes); no real ids.
import type { TheaterDetail, TheaterItem } from "@/lib/theater-types";

export function item(over: Partial<TheaterItem> = {}, lock: Partial<TheaterItem["lock"]> = {}): TheaterItem {
  return {
    id: "0123456789abcdef0123456789abcd03",
    type: "Episode",
    name: "第 3 集",
    seriesName: "某劇",
    season: 1,
    episode: 3,
    runtimeSeconds: 1420,
    sources: [{ id: "fedcba9876543210fedcba9876543210", container: "mkv", label: "1080p HEVC", size: 123456789 }],
    lock: { locked: false, class: "charge", status: "active", price: 50, refund: 12, holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 1, ...lock },
    appWatched: false,
    confirm: { holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 1, class: "charge" },
    blocked: false,
    readId: 1,
    ...over,
  };
}

export function series(): TheaterDetail {
  const ep = (season: number, n: number) => item({ id: `0123456789abcdef0123456789ab${season}${String(n).padStart(3, "0")}`.slice(0, 32), season, episode: n, name: `第 ${n} 集` });
  return {
    shape: "series",
    seriesId: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    seriesName: "某劇",
    seasons: [
      { id: "s1", number: 1, episodes: [1, 2, 3, 4, 5].map((n) => ep(1, n)) },
      { id: "s2", number: 2, episodes: [13, 14, 15].map((n) => ep(2, n)) },
    ],
  };
}
