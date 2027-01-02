import { memo, useEffect, useMemo, useState } from "react";
import { FolderPlusIcon, PlayIcon, RefreshCwIcon, XIcon } from "lucide-react";
import { Notice, ProgressBar } from "@/components/page";
import { Button } from "@/components/ui/button";
import { NativeSelect } from "@/components/ui/select";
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
    <NativeSelect
      aria-label="屬於哪部作品"
      className="max-w-80"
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
    </NativeSelect>
  );
}

/** Long folders start with this many files. */
const FIRST = 12;
const baseName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;
const stem = (path: string) => baseName(path).replace(/\.[a-z0-9]{2,4}$/i, "");

export const LibraryPage = memo(function LibraryPage({ onPlayStarted }: { onPlayStarted: (r: PlayStarted) => void }) {
  const [folders, setFolders] = useState<FolderView[] | null>(null);
  const [works, setWorks] = useState<WorkTitle[] | null>(null);
  const [shelfError, setShelfError] = useState<string | null>(null);
  const titles = useMemo(() => new Map(works?.map((work) => [work.id, workTitle(work)])), [works]);
  const [msg, setMsg] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<ReadonlySet<number>>(new Set());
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
    <div className="flex flex-col gap-6">
      <div className="flex flex-wrap items-center gap-3">
        <p className="text-muted-foreground">一個資料夾對應一部作品，集數會自動辨認。</p>
        <Button size="sm" className="ml-auto" disabled={sending} onClick={addFolder}>
          <FolderPlusIcon /> 加入資料夾
        </Button>
      </div>
      {msg && <Notice>{msg}</Notice>}
      {works === null && shelfError !== null && (
        <div role="alert" className="flex items-center gap-3">
          讀不到書架：{shelfError}
          <Button variant="outline" size="sm" onClick={load}>再試一次</Button>
        </div>
      )}
      {folders?.length === 0 && <p className="py-6 text-muted-foreground">還沒有資料夾。</p>}
      {folders?.map((fv) => {
        const all = expanded.has(fv.folder.id) || fv.files.length <= FIRST + 3;
        return (
          <section key={fv.folder.id} className="flex flex-col border-t">
            <div className="flex flex-wrap items-center gap-x-4 gap-y-3 py-5">
              <div className="flex min-w-48 flex-1 flex-col">
                <h2 lang="zh-Hans" className="truncate text-base font-semibold">{baseName(fv.folder.path)}</h2>
                <p className="truncate text-xs text-muted-foreground" title={fv.folder.path}>
                  {fv.files.length} 個影片 · {fv.folder.path}
                </p>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                {works ? (
                  <FolderWorkSelect
                    titles={titles}
                    disabled={sending}
                    workId={fv.folder.work_id}
                    onChange={(workId) => run(() => api.setFolderWork(fv.folder.id, workId))}
                  />
                ) : (
                  <span className="text-xs text-muted-foreground">{shelfError === null ? "書架讀取中…" : "書架暫時無法使用"}</span>
                )}
                <Button size="icon-sm" variant="ghost" aria-label="重新掃描" title="重新掃描" disabled={sending} onClick={() => run(async () => setMsg(`重新掃描完成。${scanMessage(await api.rescanFolder(fv.folder.id))}`))}>
                  <RefreshCwIcon />
                </Button>
                <Button size="icon-sm" variant="ghost" aria-label="從清單移除" title="從清單移除（不會刪檔案）" disabled={sending} onClick={() => run(() => api.removeFolder(fv.folder.id), "已從清單移除（檔案沒有刪）")}>
                  <XIcon />
                </Button>
              </div>
            </div>
            {fv.files.length > 0 && (
              <ul className="-mx-3 flex flex-col pb-2">
                {(all ? fv.files : fv.files.slice(0, FIRST)).map((f) => (
                  <li key={f.id}>
                    <button
                      type="button"
                      title={f.path}
                      disabled={sending}
                      onClick={() =>
                        run(async () => {
                          const r = await api.playFile(f.id);
                          onPlayStarted(r);
                        })
                      }
                      className="group flex w-full items-center gap-4 rounded-xl px-3 py-2 text-left outline-none transition-colors hover:bg-accent focus-visible:ring-3 focus-visible:ring-ring/50 disabled:opacity-40"
                    >
                      <PlayIcon aria-hidden="true" className="size-4 shrink-0 fill-current text-muted-foreground group-hover:text-foreground" />
                      <span className="sr-only">播放</span>
                      <span className="w-14 shrink-0 text-muted-foreground tabular-nums">{f.episode ? `第 ${f.episode} 集` : "—"}</span>
                      <span lang="zh-Hans" className="min-w-0 flex-1 truncate">
                        {stem(f.path)}
                      </span>
                      {f.position_sec !== null && (
                        <span className="flex w-40 shrink-0 items-center gap-3 text-xs text-muted-foreground tabular-nums">
                          {f.percent !== null && <ProgressBar percent={f.percent} className="flex-1" />}
                          {formatTime(f.position_sec)}
                        </span>
                      )}
                    </button>
                  </li>
                ))}
                {!all && (
                  <li>
                    <Button variant="ghost" size="sm" className="ml-9 text-tint-text" onClick={() => setExpanded((e) => new Set(e).add(fv.folder.id))}>
                      顯示全部 {fv.files.length} 個
                    </Button>
                  </li>
                )}
              </ul>
            )}
          </section>
        );
      })}
    </div>
  );
});
