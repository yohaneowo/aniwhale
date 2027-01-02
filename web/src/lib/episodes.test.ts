import { expect, it } from "vitest";
import { cacheResume, episodeChunks, episodePercent, nextEpisode, playables } from "@/lib/episodes";
import type { BtView } from "@/lib/media-types";
import type { ResumeRow } from "@/lib/stats-types";
import type { EpisodeRow, FileRow } from "@/lib/types";

const file = (over: Partial<FileRow> = {}): FileRow => ({ id: 1, folder_id: 1, path: "1.mkv", size: 1, episode: 1, position_sec: null, duration_sec: null, percent: null, ...over });
const ep = (n: number, over: Partial<EpisodeRow> = {}): EpisodeRow => ({ ep: n, watched: false, files: [], ...over });
const bt = (over: Partial<BtView> = {}): BtView => ({ id: 9, title: "release", state: "stopped", finished: false, percent: 40, have_bytes: 4, file_len: 10, ...over });
const midway = { files: [file({ position_sec: 324, percent: 23 })] };

it("goes on with the episode stopped midway, then the first not watched, then the first", () => {
  expect(nextEpisode([ep(1), ep(2, midway)])?.ep).toBe(2);
  expect(nextEpisode([ep(1, { watched: true }), ep(2), ep(3)])?.ep).toBe(2);
  expect(nextEpisode([ep(1, { watched: true }), ep(2, { watched: true })])?.ep).toBe(1);
  expect(nextEpisode([ep(1, { ...midway, watched: true }), ep(2)])?.ep).toBe(2);
  expect(nextEpisode([])).toBeNull();
});

it("offers local files, then finished downloads, and holds unfinished ones back while BT is off", () => {
  const list = playables(ep(1, midway), { bt: [bt(), bt({ id: 10, finished: true })], danmaku: null }, false);
  expect(list.map((p) => [p.kind, p.id, p.action, p.ready])).toEqual([
    ["file", 1, "從 5:24 繼續", true],
    ["cache", 10, "播放", true],
    ["cache", 9, "繼續播放", false],
  ]);
  expect(playables(ep(1), { bt: [bt()], danmaku: null }, true)[0].ready).toBe(true);
  expect(playables(ep(1, { files: [file({ position_sec: 1400, percent: 97 })] }), undefined, false)[0].action).toBe("播放");
});

it("splits long series and measures unwatched progress only", () => {
  expect(episodeChunks(Array.from({ length: 120 }, (_, i) => ep(i + 1))).map((c) => c.label)).toEqual(["1–50", "51–100", "101–120"]);
  expect(episodePercent(ep(1, midway))).toBe(23);
  expect(episodePercent(ep(1, { ...midway, watched: true }))).toBe(0);
});

it("a download goes on where it was stopped, like a local file", () => {
  const row = (over: Partial<ResumeRow>): ResumeRow => ({ work_id: 7, title: "A", episode: 2, position_sec: 324, duration_sec: 1420, percent: 23, updated_at: "", source: { kind: "cache", item_id: 9 }, ...over });
  const resume = cacheResume([row({}), row({ work_id: 8, source: { kind: "cache", item_id: 10 } }), row({ source: { kind: "file", file_id: 11 } })], 7);
  expect([...resume.keys()]).toEqual([9]);
  expect(playables(ep(2), { bt: [bt({ finished: true })], danmaku: null }, false, resume)[0].action).toBe("從 5:24 繼續");
  // the download stopped midway goes before a file that was never started
  const both = playables(ep(2, { files: [file()] }), { bt: [bt({ finished: true })], danmaku: null }, false, resume);
  expect(both.map((p) => [p.kind, p.midway])).toEqual([["cache", true], ["file", false]]);
  // but not while it cannot be played
  expect(playables(ep(2, { files: [file()] }), { bt: [bt()], danmaku: null }, false, resume)[0].kind).toBe("file");
  expect(nextEpisode([ep(1), ep(2)], resume)?.ep).toBe(2);
  expect(episodePercent(ep(2), resume)).toBe(23);
  expect(episodePercent(ep(2, { watched: true }), resume)).toBe(0);
});
