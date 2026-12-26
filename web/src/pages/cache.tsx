import { useEffect, useState } from "react";
import { PlayIcon, Trash2Icon } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { api, errorText } from "@/lib/api";
import { cacheDeletionMessage, formatBytes } from "@/lib/media";
import type { CacheRow, PlayStarted } from "@/lib/media-types";
import { useSending } from "@/lib/sending";

/** One row's state, in words. */
export function cacheState(r: CacheRow): string {
  if (r.running) return r.finished ? "播放中" : "播放中（BT 連線中）";
  if (r.finished) return "已下載完";
  if (r.item.state === "error") return `出錯：${r.item.error ?? ""}`;
  const len = r.item.file_len;
  if (len && r.item.have_bytes > 0) return `下載到 ${Math.floor((r.item.have_bytes / len) * 100)}%（已停止，不做種）`;
  return "還沒下載";
}

export function CacheList({ rows, locked, onPlay, onDelete }: { rows: CacheRow[]; locked: boolean; onPlay: (id: number) => void; onDelete: (id: number) => void }) {
  if (rows.length === 0) return <p className="text-sm text-muted-foreground">沒有快取。用 BT 播過的集數會留在這裡。</p>;
  return (
    <ul className="flex flex-col divide-y text-sm">
      {rows.map((r) => (
        <li key={r.item.id} className="flex flex-col gap-1 py-2">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-medium">
              {r.work_name ?? "（沒有作品）"}
              {r.item.episode ? ` 第 ${r.item.episode} 集` : ""}
            </span>
            <Badge variant={r.finished ? "secondary" : "outline"}>{cacheState(r)}</Badge>
            <span className="text-muted-foreground">
              {formatBytes(r.bytes)}
              {r.item.file_len ? ` / ${formatBytes(r.item.file_len)}` : ""}
            </span>
            <span className="ml-auto flex gap-2">
              <Button size="xs" variant="outline" disabled={locked || r.running} onClick={() => onPlay(r.item.id)}>
                <PlayIcon /> 播放
              </Button>
              <Button size="xs" variant="ghost" disabled={locked || r.running} onClick={() => onDelete(r.item.id)}>
                <Trash2Icon /> 刪除
              </Button>
            </span>
          </div>
          <span className="break-all text-xs text-muted-foreground">{r.item.file_name ?? r.item.title}</span>
        </li>
      ))}
    </ul>
  );
}

export function CachePage({ onPlayStarted }: { onPlayStarted: (r: PlayStarted) => void }) {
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
  const run = async (f: () => Promise<unknown>, ok?: string) => {
    setBusy(true);
    setMsg(null);
    try {
      await f();
      if (ok) setMsg(ok);
    } catch (e) {
      setMsg(errorText(e));
    } finally {
      setBusy(false);
      load();
    }
  };
  const total = (rows ?? []).reduce((s, r) => s + r.bytes, 0);
  return (
    <div className="flex max-w-4xl flex-col gap-4">
      <h1 className="text-xl font-semibold">快取</h1>
      {msg && (
        <p role="status" className="rounded-lg border px-3 py-2 text-sm">
          {msg}
        </p>
      )}
      <Card>
        <CardHeader>
          <CardTitle>已下載的集數</CardTitle>
          <CardDescription>
            用 BT 播過的集數存在這裡（共 {formatBytes(total)}）。播完就停止做種，所以這裡的檔案不會再上傳；已下載完的可以直接播放，不需要開 BT。刪除會把檔案一起刪掉。
          </CardDescription>
        </CardHeader>
        <CardContent>
          {loadError !== null ? (
            <div role="alert" className="flex items-center gap-3 text-sm">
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
        </CardContent>
      </Card>
    </div>
  );
}
