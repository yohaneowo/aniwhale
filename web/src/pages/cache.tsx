import { memo, useEffect, useState } from "react";
import { PlayIcon, Trash2Icon } from "lucide-react";
import { Notice } from "@/components/page";
import { Button } from "@/components/ui/button";
import { api, errorText } from "@/lib/api";
import { cacheDeletionMessage, formatBytes } from "@/lib/media";
import type { CacheRow, PlayStarted } from "@/lib/media-types";
import { useSending } from "@/lib/sending";

export function cacheState(r: CacheRow): string {
  if (r.running) return r.finished ? "播放中" : "播放中（BT 連線中）";
  if (r.finished) return "已下載完";
  if (r.item.state === "error") return `出錯：${r.item.error ?? ""}`;
  if (r.item.state === "complete") return "找不到下載的檔案";
  const len = r.item.file_len;
  if (len && r.item.have_bytes > 0) return `下載到 ${Math.floor((r.item.have_bytes / len) * 100)}%`;
  return "還沒下載";
}

export function CacheList({ rows, locked, onPlay, onDelete }: { rows: CacheRow[]; locked: boolean; onPlay: (id: number) => void; onDelete: (id: number) => void }) {
  if (rows.length === 0) return <p className="text-sm text-muted-foreground">沒有快取。用 BT 播過的集數會留在這裡。</p>;
  return (
    <ul className="flex flex-col divide-y border-y">
      {rows.map((r) => (
        <li key={r.item.id} className="flex items-center gap-4 py-3.5">
          <div className="flex min-w-0 flex-1 flex-col gap-0.5" title={r.item.file_name ?? r.item.title}>
            <span lang="zh-Hans" className="truncate font-medium">
              {r.work_name ?? r.item.file_name ?? r.item.title}
              {r.item.episode ? ` 第 ${r.item.episode} 集` : ""}
            </span>
            <span className={r.item.state === "error" ? "text-xs text-destructive" : "text-xs text-muted-foreground tabular-nums"}>
              {cacheState(r)} · {formatBytes(r.bytes)}
              {!r.finished && r.item.file_len ? ` / ${formatBytes(r.item.file_len)}` : ""}
            </span>
          </div>
          <Button size="sm" variant="outline" disabled={locked || r.running} onClick={() => onPlay(r.item.id)}>
            <PlayIcon className="fill-current" /> 播放
          </Button>
          <Button size="icon-sm" variant="ghost" aria-label="刪除" title="刪除檔案" disabled={locked || r.running} onClick={() => onDelete(r.item.id)}>
            <Trash2Icon />
          </Button>
        </li>
      ))}
    </ul>
  );
}

export const CachePage = memo(function CachePage({ onPlayStarted }: { onPlayStarted: (r: PlayStarted) => void }) {
  const [rows, setRows] = useState<CacheRow[] | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const sending = useSending();
  const [loadError, setLoadError] = useState<string | null>(null);
  const load = () => {
    setLoadError(null);
    api.cacheList().then(setRows).catch((e) => setLoadError(errorText(e)));
  };
  useEffect(load, []);
  const run = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setMsg(null);
    try {
      await f();
    } catch (e) {
      setMsg(errorText(e));
    } finally {
      setBusy(false);
      load();
    }
  };
  const total = (rows ?? []).reduce((s, r) => s + r.bytes, 0);
  return (
    <div className="flex flex-col gap-6">
      {rows !== null && rows.length > 0 && <p className="text-muted-foreground">共 {formatBytes(total)} · 播完就停止上傳，下載完的不用開 BT 也能播。</p>}
      {msg && <Notice>{msg}</Notice>}
          {loadError !== null ? (
            <div role="alert" className="flex items-center gap-3">
              讀不到快取：{loadError}
              <Button variant="outline" size="sm" onClick={load}>再試一次</Button>
            </div>
          ) : rows === null ? (
            <p className="text-sm text-muted-foreground">讀取中…</p>
          ) : (
            <CacheList
              rows={rows}
              locked={busy || sending}
              onPlay={(id) =>
                run(async () => {
                  const r = await api.cachePlay(id);
                  onPlayStarted(r);
                })
              }
              onDelete={(id) => {
                if (window.confirm("刪除這一集的快取檔案？"))
                  run(async () => {
                    const d = await api.cacheDelete(id);
                    setMsg(cacheDeletionMessage(d));
                  });
              }}
            />
          )}
    </div>
  );
});
