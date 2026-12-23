import type { MapStatus, MappingRow, Outcome, PlanStatus, PlaybackEnded, ScanReport, Shelf, ShelfItem, Work, WriteOp } from "@/lib/types";

export const SHELF_LABEL: Record<Shelf, string> = { watching: "在看", want: "想看", watched: "看過" };

export const MAP_STATUS: Record<MapStatus, { label: string; tone: "ok" | "warn" | "muted" }> = {
  auto: { label: "已對照（自動）", tone: "ok" },
  manual: { label: "已對照（手動確認）", tone: "ok" },
  uncertain: { label: "對照待確認", tone: "warn" },
  not_found: { label: "Trakt 找不到", tone: "muted" },
  skip: { label: "不同步", tone: "muted" },
};

export const PLAN_STATUS: Record<PlanStatus, string> = {
  pending: "待確認",
  sending: "送出中",
  dry_run_confirmed: "已確認（試跑，沒有送出）",
  written: "已寫入 Trakt",
  partial: "部分寫入",
  failed: "寫入失敗",
  discarded: "已丟掉",
  stale: "過期（狀態變了，沒送出）",
  superseded: "被新的差異取代",
  cancelled: "已中止（你按了中止送出，沒送完）",
  interrupted: "送出中斷（沒收到回覆，相關項目待對帳）",
};

export function workTitle(w: Pick<Work, "name" | "name_cn">) {
  return w.name_cn || w.name;
}

/** "1–3、5、7–8" */
export function episodeRanges(eps: number[]) {
  const sorted = [...new Set(eps)].sort((a, b) => a - b);
  const parts: string[] = [];
  let start = sorted[0];
  let prev = sorted[0];
  for (const e of sorted.slice(1).concat([Number.NaN])) {
    if (e === prev + 1) {
      prev = e;
      continue;
    }
    if (start !== undefined) parts.push(start === prev ? `${start}` : `${start}–${prev}`);
    start = e;
    prev = e;
  }
  return parts.join("、");
}

/** One human-readable line per write, in the owner's words. */
export function opLine(op: WriteOp, kind: "show" | "movie"): string {
  switch (op.op) {
    case "add_history":
      return `觀看紀錄：第 ${op.season} 季第 ${episodeRanges(op.episodes)} 集（${op.episodes.length} 集）`;
    case "add_movie_history":
      return "觀看紀錄：電影看過";
    case "add_watchlist":
      return `加入想看：第 ${op.season} 季`;
    case "add_movie_watchlist":
      return "加入想看：電影";
    case "set_season_rating":
      return `評分：第 ${op.season} 季 ${op.value} 分`;
    case "remove_season_rating":
      return `刪除評分：第 ${op.season} 季`;
    case "set_movie_rating":
      return `評分：電影 ${op.value} 分`;
    case "remove_movie_rating":
      return "刪除評分：電影";
    case "set_show_rating":
      return `整部評分：${op.value} 分（各季平均，ADR §3）`;
    case "remove_show_rating":
      return kind === "show" ? "刪除整部評分（還原成原本沒有）" : "刪除評分";
  }
}

/** Removing data on Trakt is worth a second look. */
export function isRemoval(op: WriteOp) {
  return op.op.startsWith("remove_");
}

export function planCounts(ops: WriteOp[]) {
  let episodes = 0;
  let other = 0;
  for (const op of ops) {
    if (op.op === "add_history") episodes += op.episodes.length;
    else other += 1;
  }
  return { episodes, other, removals: ops.filter(isRemoval).length };
}

export function outcomeMessage(o: Outcome): string {
  switch (o.outcome) {
    case "dry_run":
      return `試跑：實寫是關的，沒有送出任何東西。記下了 ${o.bodies.length} 個會送出的請求。`;
    case "nothing_to_send":
      return "Trakt 上已經有了，不用寫。";
    case "written":
      return `已寫入 Trakt（${o.results.length} 個請求）。`;
    case "partial":
      return `只寫入一部分：${o.error ?? "Trakt 有找不到的項目"}。請到 Trakt 網頁核對。`;
    case "cancelled":
      return o.results.length
        ? `已送出 ${o.results.length} 個請求後停止：${o.reason}`
        : `沒有送出任何東西：${o.reason}`;
  }
}

export function placementText(m: MappingRow | null) {
  if (!m || !m.trakt_id) return "還沒有對照";
  const title = m.trakt_title || `trakt ${m.trakt_id}`;
  if (m.kind === "movie") return `${title}（電影）`;
  return `${title} 第 ${m.season} 季，從第 ${m.episode_start} 集開始`;
}

export type ShelfGroups = Record<Shelf | "none", ShelfItem[]>;

export function groupShelf(items: ShelfItem[]): ShelfGroups {
  const g: ShelfGroups = { watching: [], want: [], watched: [], none: [] };
  for (const it of items) g[it.work.shelf ?? "none"].push(it);
  return g;
}

export function formatTime(sec: number | null) {
  if (sec === null || !Number.isFinite(sec)) return "";
  const s = Math.max(0, Math.floor(sec));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const mm = h ? String(m).padStart(2, "0") : String(m);
  return `${h ? `${h}:` : ""}${mm}:${String(r).padStart(2, "0")}`;
}

/** After a folder scan: sub-folders that could not be read keep their files. */
export function unreadableNote(unreadable: string[] | undefined) {
  return unreadable?.length ? `有 ${unreadable.length} 個子資料夾這次讀不到，裡面的檔案和續播點先保留。` : "";
}

/** After adding or re-scanning a folder (review 2M5: unreadable sub-folders are reported both times). */
export function scanMessage(r: ScanReport) {
  return `找到 ${r.files} 個影片檔，其中 ${r.with_episode} 個認出集數。${unreadableNote(r.unreadable)}`;
}

export function shortHash(hash: string) {
  return hash.slice(0, 8);
}

/** The banner after mpv closes. */
export function playbackMessage(e: PlaybackEnded): string {
  if (e.error) return `播放結束，但有錯誤：${e.error}`;
  const pct = e.percent === null ? "" : `${Math.round(e.percent)}%`;
  const ep = e.episode ? `第 ${e.episode} 集` : "這個檔案";
  if (e.note) return `${ep}看到 ${pct}：${e.note}。`;
  if (!e.watched) return `${ep}看到 ${pct}，下次從上次的位置繼續。`;
  const p = e.prepared;
  if (!p) return `${ep}看完（${pct}）。`;
  if (p.kind === "plan") return `${ep}看完（${pct}），已產生待確認的 Trakt 差異 #${p.plan.id}，到「待確認寫入」看過再確認。`;
  if (p.kind === "nothing_to_write") return `${ep}看完（${pct}），Trakt 上已經有了，不用寫。`;
  return `${ep}看完（${pct}），還不能產生 Trakt 差異：${p.reason}`;
}

