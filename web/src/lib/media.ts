import type {
  BtView,
  CacheDeletion,
  DanmakuPanelState,
  DanmakuRecheckRow,
  DanmakuSourceStatus,
  DanmakuView,
  EpisodeMedia,
  NowPlaying,
  PlayStarted,
  SourceCandidate,
  SourceList,
} from "@/lib/media-types";
import type { FileRow } from "@/lib/types";
import { formatTime } from "@/lib/format";

// What 播放 says (phase 2A fix 5: pressed again for what already plays, no new mpv opens).
export function playStartedMessage(r: PlayStarted): string {
  if (r.already) return r.raised ? "這一集已經在播放：已切到「正在播放」。" : "這一集已經在播放（沒有再開一個播放器）。";
  return r.resume_from ? `開始播放（在「正在播放」分頁），從 ${formatTime(r.resume_from)} 繼續。` : "開始播放（在「正在播放」分頁）。";
}

export function formatBytes(n: number | null | undefined): string {
  if (n === null || n === undefined) return "?";
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

const LANG: Record<string, string> = { chs: "簡中", cht: "繁中", zh: "中文", jpn: "日文", eng: "英文", none: "無字幕" };

export function langsLabel(langs: string[]): string {
  if (langs.length === 0) return "不明";
  return langs.map((l) => LANG[l] ?? l).join("／");
}

/** What the parser read from a release title, as one line. */
export function candidateFields(c: SourceCandidate): { group: string; episode: string; season: string; resolution: string; subs: string } {
  return {
    group: c.group ?? "（不明）",
    episode: c.is_batch ? `合集 ${c.episode}` : c.episode ? `第 ${c.episode} 集` : c.is_movie ? "劇場版" : "不明",
    season: c.season ? `第 ${c.season} 季` : "—",
    resolution: c.resolution ? `${c.resolution}p` : "不明",
    subs: `${langsLabel(c.langs)}${c.sub_kind === "soft" ? "（內封）" : c.sub_kind === "hard" ? "（內嵌）" : ""}`,
  };
}

/** The three groups the work page shows; a similar name is never merged into this work. */
export function groupCandidates(list: SourceList) {
  const thisEpisode: [SourceCandidate, number][] = [];
  const sameWork: [SourceCandidate, number][] = [];
  const otherNames: [SourceCandidate, number][] = [];
  list.candidates.forEach((c, i) => {
    if (c.this_episode) thisEpisode.push([c, i]);
    else if (c.same_work) sameWork.push([c, i]);
    else otherNames.push([c, i]);
  });
  return { thisEpisode, sameWork, otherNames };
}

export function danmakuSourceLabel(s: DanmakuSourceStatus | null | undefined): string {
  if (!s) return "";
  return s.state === "ready" ? `彈幕來源：${s.name}` : "彈幕未啟用";
}

const PANEL: Record<DanmakuPanelState, string> = {
  loading: "彈幕：讀取中…",
  matched: "彈幕：已載入",
  confirm: "彈幕：待確認（有幾個候選）",
  none: "彈幕：找不到這個檔案",
  error: "彈幕：出錯了",
  off: "彈幕：已關閉（設定）",
  unconfigured: "彈幕未啟用",
};

export function nowPlayingDanmaku(n: NowPlaying): string {
  if (n.danmaku === "matched") {
    if (!n.danmaku_loaded) return `彈幕：找到了，但沒載入${n.danmaku_note ? `（${n.danmaku_note}）` : ""}`;
    return `${n.enabled ? "彈幕：顯示中" : "彈幕：已隱藏"}（${n.shown} 條）`;
  }
  return PANEL[n.danmaku] + (n.danmaku_note && n.danmaku !== "unconfigured" ? `：${n.danmaku_note}` : "");
}

/** 重新比對 is counted once per video in this long (the app refuses a second press too). */
export const RECHECK_GAP_MS = 10_000;

/**
 * Which videos were re-matched when: `take` says whether a press at `now` counts (and counts it);
 * a second press for the same video within `gapMs` does not.
 */
export function recheckGate(gapMs = RECHECK_GAP_MS) {
  const deadlines = new Map<string, number>();
  const cooling = (key: string, now: number) => now < (deadlines.get(key) ?? -Infinity);
  return {
    cooling,
    take(key: string, now: number): boolean {
      if (cooling(key, now)) return false;
      for (const [k, until] of deadlines) if (until <= now) deadlines.delete(k);
      deadlines.set(key, now + gapMs);
      return true;
    },
  };
}

/** What 重新比對 found. */
export function recheckMessage(r: DanmakuRecheckRow | null): string {
  switch (r?.state) {
    case "matched":
      return "重新比對：找到彈幕了";
    case "confirm":
      return "重新比對：有幾個候選，請選一個";
    case "none":
      return "重新比對：網站還是找不到這個檔案";
    default:
      return "重新比對：出錯了";
  }
}

/** "+1.5 秒" / "-0.5 秒" / "0 秒" */
export function offsetLabel(o: number): string {
  const r = Math.round(o * 10) / 10;
  if (r === 0) return "0 秒";
  return `${r > 0 ? "+" : ""}${r} 秒`;
}

export function btLabel(b: BtView): string {
  if (b.finished) return "快取（已下載）";
  if (b.state === "running") return `BT 下載中 ${b.percent === null ? "" : `${Math.floor(b.percent)}%`}`.trim();
  if (b.state === "error") return "BT 出錯";
  if (b.percent && b.percent > 0) return `BT 未完成 ${Math.floor(b.percent)}%`;
  return "BT（還沒開始）";
}

export function danmakuLabel(d: DanmakuView | null, source: DanmakuSourceStatus | null | undefined): string {
  if (source?.state === "not_configured") return "彈幕未啟用";
  if (!d) return "彈幕：還沒匹配（播放時自動找）";
  if (d.state === "matched") return `彈幕：${d.count ?? "?"} 條${d.enabled ? "" : "（已關閉）"}${d.offset ? `，偏移 ${offsetLabel(d.offset)}` : ""}`;
  if (d.state === "confirm") return "彈幕：待確認";
  if (d.state === "none") return "彈幕：找不到";
  return "彈幕：出錯";
}

/** Every source of one episode, for the badges: local files, BT items, cache. */
export function episodeSources(files: FileRow[], m: EpisodeMedia | undefined): string[] {
  const out: string[] = [];
  if (files.length) out.push(files.length > 1 ? `本機檔 ×${files.length}` : "本機檔");
  for (const b of m?.bt ?? []) out.push(btLabel(b));
  return out;
}

/** Why the BT play button is disabled (null = it is not). */
export function btPlayBlocked(btEnabled: boolean, locked: boolean): string | null {
  if (!btEnabled) return "BT 沒有開啟：到「設定 → BT 與選源」打開（預設關閉）";
  if (locked) return "正在送出到 Trakt，請稍候";
  return null;
}

/** The message after deleting a cached episode (H07). */
export function cacheDeletionMessage(d: CacheDeletion): string {
  if (d.shared) return "已刪除這一集；同一個種子的檔案還有別的項目在用，留著。";
  if (d.pending > 0) return "已刪除這一集；有檔案正被別的程式開著，之後會再刪。";
  return "已刪除";
}
