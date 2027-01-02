import { formatTime } from "@/lib/format";
import { btLabel } from "@/lib/media";
import type { EpisodeMedia } from "@/lib/media-types";
import type { ResumeRow } from "@/lib/stats-types";
import type { EpisodeRow } from "@/lib/types";

/** One thing 播放 can start for an episode. */
export type Playable = {
  kind: "file" | "cache";
  id: number;
  /** where it is, for the tooltip: the file's path or the release's title */
  title: string;
  action: string;
  detail: string;
  /** false: an unfinished download while BT is off */
  ready: boolean;
  /** it goes on from where it was stopped */
  midway: boolean;
};

const inProgress = (f: EpisodeRow["files"][number]) => !!f.position_sec && f.percent !== null && f.percent < 95;

/** Where downloads were stopped, by download: the files of a folder carry this themselves, downloads do not. */
export type CacheResume = ReadonlyMap<number, ResumeRow>;
const NONE: CacheResume = new Map();

export function cacheResume(rows: ResumeRow[], workId: number): CacheResume {
  return new Map(rows.flatMap((r) => (r.work_id === workId && r.source.kind === "cache" ? [[r.source.item_id, r] as const] : [])));
}

/** What was stopped midway first; then files on this computer, finished downloads and unfinished ones. */
export function playables(e: EpisodeRow, m: EpisodeMedia | undefined, btEnabled: boolean, resume: CacheResume = NONE): Playable[] {
  const files = e.files.map(
    (f): Playable => ({ kind: "file", id: f.id, title: f.path, action: inProgress(f) ? `從 ${formatTime(f.position_sec)} 繼續` : "播放", detail: "本機檔案", ready: true, midway: inProgress(f) }),
  );
  const bt = [...(m?.bt ?? [])]
    .sort((a, b) => Number(b.finished) - Number(a.finished))
    .map((b): Playable => ({ kind: "cache", id: b.id, title: b.title, action: resume.has(b.id) ? `從 ${formatTime(resume.get(b.id)!.position_sec)} 繼續` : b.finished ? "播放" : "繼續播放", detail: b.state === "stopped" && b.percent ? `BT · 下載到 ${Math.floor(b.percent)}%` : btLabel(b), ready: b.finished || btEnabled, midway: resume.has(b.id) }));
  const goesOn = (p: Playable) => Number(p.midway && p.ready);
  return [...files, ...bt].sort((a, b) => goesOn(b) - goesOn(a));
}

/** The episode to go on with: one stopped midway, else the first not watched, else the first. */
export function nextEpisode(episodes: EpisodeRow[], resume: CacheResume = NONE): EpisodeRow | null {
  return episodes.find((e) => episodePercent(e, resume) > 0) ?? episodes.find((e) => !e.watched) ?? episodes[0] ?? null;
}

/** How far into the episode the owner is, in percent (0: not started, or watched). */
export function episodePercent(e: EpisodeRow, resume: CacheResume = NONE): number {
  if (e.watched) return 0;
  const downloads = [...resume.values()].filter((r) => r.episode === e.ep).map((r) => r.percent);
  return Math.max(0, ...e.files.filter(inProgress).map((f) => f.percent ?? 0), ...downloads);
}

export const CHUNK = 50;
/** Long series in pages of 50: "1–50", "51–100" (by what the episodes are numbered). */
export function episodeChunks(episodes: EpisodeRow[]): { value: number; label: string; items: EpisodeRow[] }[] {
  const out = [];
  for (let i = 0; i < episodes.length; i += CHUNK) {
    const items = episodes.slice(i, i + CHUNK);
    out.push({ value: i / CHUNK, label: `${items[0].ep}–${items[items.length - 1].ep}`, items });
  }
  return out;
}
