import type { ResumeRow } from "@/lib/stats-types";

/** A resume row's name; a loose file's title is its file name, shown without the extension. */
export function resumeTitle(r: ResumeRow): string {
  return r.work_id === null ? r.title.replace(/\.(mkv|mp4|m4v|avi|webm|mov|ts|m2ts|flv|wmv)$/i, "") : r.title;
}

/** "還有 19 分鐘" */
export function remainingText(r: ResumeRow): string | null {
  if (!r.duration_sec) return null;
  const min = Math.ceil((r.duration_sec - r.position_sec) / 60);
  return min > 0 ? `還有 ${min} 分鐘` : null;
}
