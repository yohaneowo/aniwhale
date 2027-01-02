import { ChevronRightIcon, PlayIcon, RefreshCwIcon } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { btPlayBlocked, candidateFields, formatBytes, groupCandidates } from "@/lib/media";
import type { SourceCandidate, SourceList } from "@/lib/media-types";

/**
 * 選源 for one episode: the releases the user's own feeds list, with what the parser read from each
 * title. Nothing is downloaded until the owner presses play on one (and BT is on). Releases whose
 * names differ from the work are listed apart and are never merged or chosen automatically.
 */
export function SourcesPanel({
  list,
  btEnabled,
  locked,
  onPlay,
  onRefresh,
}: {
  list: SourceList;
  btEnabled: boolean;
  locked: boolean;
  onPlay: (c: SourceCandidate) => void;
  onRefresh: () => void;
}) {
  const { thisEpisode, sameWork, otherNames } = groupCandidates(list);
  const blocked = btPlayBlocked(btEnabled, locked);
  const failed = list.notes.filter((n) => n.error);
  const skipped = list.notes.reduce((sum, n) => sum + n.skipped, 0);
  // every feed leaves a note for every search
  const noFeeds = list.notes.length === 0;
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <div className="flex min-w-48 flex-1 flex-col">
          <h3 className="font-semibold">{list.episode ? `第 ${list.episode} 集的來源` : "來源"}</h3>
          <p className="text-xs text-muted-foreground">按「播放」才會用 BT 下載（上傳上限 100 KB/s，播完就停止做種）{" · "}自動選源：{list.auto_enabled ? "開" : "關"}</p>
        </div>
        {!btEnabled && <Badge variant="destructive">BT 沒有開啟</Badge>}
        <Button size="sm" variant="ghost" onClick={onRefresh}>
          <RefreshCwIcon /> 重新搜尋
        </Button>
      </div>
      {failed.map((n, i) => (
        <p key={i} className="text-xs text-destructive">
          {n.site} 搜尋「{n.query}」失敗：{n.error}
        </p>
      ))}
      {skipped > 0 && (
        <p className="text-xs text-warn">有 {skipped} 個結果沒列出：連結不是 magnet，也不在來源自己的網站上，app 不會去別的網站下載種子檔。</p>
      )}
      {noFeeds && <p>還沒有加來源。到「設定 → BT 與選源」加一個 RSS 或 Torznab 來源，再回來按「重新搜尋」。</p>}
      <Section title="這一集" items={thisEpisode} autoPick={list.auto_pick} blocked={blocked} onPlay={onPlay} empty="沒有找到這一集的單集發佈。" />
      {sameWork.length > 0 && <Section title="同一部作品的其他集或合集" items={sameWork} autoPick={null} blocked={blocked} onPlay={onPlay} collapsed />}
      {otherNames.length > 0 && (
        <Section
          title="名稱不同的作品（不會合併，也不會自動選）"
          items={otherNames}
          autoPick={null}
          blocked={blocked}
          onPlay={onPlay}
          collapsed
        />
      )}
    </div>
  );
}

function Section({
  title,
  items,
  autoPick,
  blocked,
  onPlay,
  empty,
  collapsed,
}: {
  title: string;
  items: [SourceCandidate, number][];
  autoPick: number | null;
  blocked: string | null;
  onPlay: (c: SourceCandidate) => void;
  empty?: string;
  collapsed?: boolean;
}) {
  const body =
    items.length === 0 ? (
      <p className="text-xs text-muted-foreground">{empty}</p>
    ) : (
      <ul className="flex flex-col divide-y">
        {items.map(([c, i]) => (
          <Row key={`${c.release.site}-${c.release.title}-${i}`} c={c} auto={autoPick === i} blocked={blocked} onPlay={onPlay} />
        ))}
      </ul>
    );
  if (collapsed) {
    return (
      <details className="group">
        <summary className="flex w-fit items-center gap-1 rounded-md text-tint-text outline-none hover:underline focus-visible:ring-3 focus-visible:ring-ring/50"><ChevronRightIcon aria-hidden="true" className="size-4 transition-transform group-open:rotate-90" />
          {title}（{items.length}）
        </summary>
        <div className="mt-1">{body}</div>
      </details>
    );
  }
  return (
    <div className="flex flex-col gap-1">
      <span className="text-muted-foreground">
        {title}（{items.length}）
      </span>
      {body}
    </div>
  );
}

function Row({ c, auto, blocked, onPlay }: { c: SourceCandidate; auto: boolean; blocked: string | null; onPlay: (c: SourceCandidate) => void }) {
  const f = candidateFields(c);
  return (
    <li className="flex items-center gap-4 py-3">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <span lang="zh-Hans" className="font-medium" title="字幕組">
            {f.group}
          </span>
          <span className="text-muted-foreground" title="集數、季、解析度、字幕">
            {[f.episode, c.season > 0 ? f.season : null, f.resolution, f.subs].filter(Boolean).join(" · ")}
          </span>
          {auto && <Badge variant="secondary">自動選源會選這個</Badge>}
        </span>
        <span className="truncate text-xs text-muted-foreground" title={c.release.title}>
          {c.release.title}
        </span>
        <span className="text-xs text-muted-foreground tabular-nums">
          {c.release.site}
          {c.release.size ? ` · ${formatBytes(c.release.size)}` : ""} ·{" "}
          <span title={c.score_parts.map(([k, v]) => `${k} ${v > 0 ? "+" : ""}${v}`).join("、")}>{c.score} 分</span>
        </span>
        {c.notes.length > 0 && <span className="text-xs text-warn">{c.notes.join("；")}</span>}
      </div>
      <Button size="sm" variant={c.this_episode ? "default" : "outline"} disabled={blocked !== null} title={blocked ?? "用 BT 邊下邊播"} onClick={() => onPlay(c)}>
        <PlayIcon className="fill-current" /> 播放
      </Button>
    </li>
  );
}
