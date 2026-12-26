import { memo, useEffect, useMemo, useState } from "react";
import { FolderPlusIcon, PlayIcon, RefreshCwIcon, Trash2Icon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { api, errorText } from "@/lib/api";
import { formatTime, scanMessage, workTitle } from "@/lib/format";
import { useSending } from "@/lib/sending";
import type { PlayStarted } from "@/lib/media-types";
import type { FolderView, WorkTitle } from "@/lib/types";

type FolderWorkSelectProps = {
  titles: ReadonlyMap<number, string>;
  workId: number | null;
  disabled: boolean;
  onChange: (workId: number | null) => void;
};

function FolderWorkSelect({ titles, workId, disabled, onChange }: FolderWorkSelectProps) {
  // Focus precedes the native popup. Expand this row in place so it keeps keyboard focus.
  const [focused, setFocused] = useState(false);
  const value = workId !== null && titles.has(workId) ? workId : "";

  return (
    <select
      className="h-8 field-sizing-content rounded-lg border bg-background px-2"
      disabled={disabled}
      value={value}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
      onChange={(e) => onChange(e.target.value ? Number(e.target.value) : null)}
    >
      <option value="">（未指定）</option>
      {focused
        ? Array.from(titles, ([id, title]) => (
            <option key={id} value={id}>{title}</option>
          ))
        : value !== "" && <option value={value}>{titles.get(value)}</option>}
    </select>
  );
}

export const LibraryPage = memo(function LibraryPage({ onPlayStarted }: { onPlayStarted: (r: PlayStarted) => void }) {
  const [folders, setFolders] = useState<FolderView[] | null>(null);
  const [works, setWorks] = useState<WorkTitle[] | null>(null);
  const [shelfError, setShelfError] = useState<string | null>(null);
  const titles = useMemo(() => new Map(works?.map((work) => [work.id, workTitle(work)])), [works]);
  const [msg, setMsg] = useState<string | null>(null);
  // folders and playback cannot change while Trakt is being written to
  const sending = useSending();

  const load = () => {
    api.folders().then(setFolders).catch((e) => setMsg(errorText(e)));
    setShelfError(null);
    api.workTitles().then(setWorks).catch((e) => setShelfError(errorText(e)));
  };
  useEffect(load, []);

  const run = async (f: () => Promise<unknown>, ok?: string) => {
    setMsg(null);
    try {
      await f();
      if (ok) setMsg(ok);
      load();
    } catch (e) {
      setMsg(errorText(e));
    }
  };

  const addFolder = async () => {
    const path = await api.pickFolder().catch((e) => {
      setMsg(errorText(e));
      return null;
    });
    if (!path) return;
    run(async () => {
      const r = await api.addFolder(path, null);
      setMsg(`${scanMessage(r)}請在下面選它屬於哪部作品。`);
    });
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-center gap-3">
        <h1 className="text-xl font-semibold">本機影片</h1>
        <Button size="sm" className="ml-auto" disabled={sending} onClick={addFolder}>
          <FolderPlusIcon /> 加入資料夾
        </Button>
      </div>
      <p className="text-xs text-muted-foreground">一個資料夾對應書架上的一部作品；檔名用原型的解析器認集數。播放在上方的「正在播放」分頁裡（mpv 嵌在 app 視窗內），停止時記住看到哪裡。</p>
      {msg && <p className="text-sm">{msg}</p>}
      {works === null && shelfError !== null && (
        <div role="alert" className="flex items-center gap-3 text-sm">
          讀不到書架：{shelfError}
          <Button variant="outline" size="sm" onClick={load}>再試一次</Button>
        </div>
      )}
      {folders?.length === 0 && <p className="text-sm text-muted-foreground">還沒有資料夾。</p>}
      {folders?.map((fv) => (
        <Card key={fv.folder.id}>
          <CardHeader>
            <CardTitle className="flex flex-wrap items-center gap-2 text-sm">
              <span className="font-mono break-all">{fv.folder.path}</span>
            </CardTitle>
          </CardHeader>
          <CardContent className="flex flex-col gap-3 text-sm">
            <div className="flex flex-wrap items-center gap-2">
              <label className="flex items-center gap-2">
                屬於
                {works ? (
                  <FolderWorkSelect
                    titles={titles}
                    disabled={sending}
                    workId={fv.folder.work_id}
                    onChange={(workId) => run(() => api.setFolderWork(fv.folder.id, workId))}
                  />
                ) : shelfError === null ? "書架讀取中…" : "書架暫時無法使用"}
              </label>
              <Button size="sm" variant="outline" disabled={sending} onClick={() => run(async () => setMsg(`重新掃描完成。${scanMessage(await api.rescanFolder(fv.folder.id))}`))}>
                <RefreshCwIcon /> 重新掃描
              </Button>
              <Button size="sm" variant="ghost" disabled={sending} onClick={() => run(() => api.removeFolder(fv.folder.id), "已從清單移除（檔案沒有刪）")}>
                <Trash2Icon /> 從清單移除
              </Button>
            </div>
            <ul className="thin-scroll flex max-h-72 flex-col gap-1 overflow-auto">
              {fv.files.map((f) => (
                <li key={f.id} className="flex items-center gap-2">
                  <Button
                    size="icon-xs"
                    variant="outline"
                    aria-label="播放"
                    disabled={sending}
                    onClick={() =>
                      run(async () => {
                        const r = await api.playFile(f.id);
                        onPlayStarted(r);
                      })
                    }
                  >
                    <PlayIcon />
                  </Button>
                  <span className="w-14 shrink-0 text-muted-foreground">{f.episode ? `第 ${f.episode} 集` : "—"}</span>
                  <span className="min-w-0 flex-1 truncate" title={f.path}>
                    {f.path.split(/[\\/]/).pop()}
                  </span>
                  {f.position_sec !== null && (
                    <span className="shrink-0 text-xs text-muted-foreground">
                      {formatTime(f.position_sec)}
                      {f.percent !== null ? ` · ${Math.round(f.percent)}%` : ""}
                    </span>
                  )}
                </li>
              ))}
            </ul>
          </CardContent>
        </Card>
      ))}
    </div>
  );
});
