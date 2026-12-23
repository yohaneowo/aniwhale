// Test data for the phase 2A views (used by the tests only).
import type { SourceCandidate, SourceList } from "@/lib/media-types";

export function cand(over: Partial<SourceCandidate> = {}): SourceCandidate {
  return {
    release: { site: "站A", title: "[LoliHouse] A - 05 [1080p]", torrent: "magnet:?xt=urn:btih:" + "1".repeat(40), info_hash: "1".repeat(40), size: 734003200, published: null, page: null },
    group: "LoliHouse",
    season: 0,
    episode: "05",
    episode_number: 5,
    resolution: 1080,
    langs: ["chs", "cht"],
    sub_kind: "soft",
    is_movie: false,
    is_batch: false,
    same_work: true,
    this_episode: true,
    score: 85,
    score_parts: [["偏好的字幕語言", 40]],
    auto_ok: true,
    notes: [],
    ...over,
  };
}

export function list(cs: SourceCandidate[], over: Partial<SourceList> = {}): SourceList {
  return { episode: 5, candidates: cs, auto_pick: null, auto_enabled: false, notes: [], ...over };
}
