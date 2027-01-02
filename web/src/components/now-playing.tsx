import { EyeIcon, EyeOffIcon, MinusIcon, PlusIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { DanmakuRecheckButton } from "@/components/danmaku-recheck";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { nowPlayingDanmaku, offsetLabel } from "@/lib/media";
import type { NowPlaying } from "@/lib/media-types";

/** Danmaku states the bar offers 重新比對 for (the video's row is there). */
const RECHECKABLE: NowPlaying["danmaku"][] = ["matched", "confirm", "none", "error"];

/**
 * The danmaku controls while mpv plays (time offset, on/off, 重新比對), on the 正在播放 page
 * (phase 3a; what plays is said above it). Changes reach mpv at once and are remembered for
 * this video.
 */
export function NowPlayingBar({
  now,
  locked,
  onOffset,
  onToggle,
  onRecheck,
}: {
  now: NowPlaying;
  locked: boolean;
  onOffset: (offset: number) => void;
  onToggle: (on: boolean) => void;
  onRecheck: (mediaKey: string) => void;
}) {
  const [text, setText] = useState(String(now.offset));
  useEffect(() => setText(String(now.offset)), [now.offset]);
  const adjustable = now.danmaku === "matched" && now.media_key !== null;
  const step = (d: number) => onOffset(Math.round((now.offset + d) * 10) / 10);
  return (
    <div className="flex w-full flex-wrap items-center gap-x-3 gap-y-2 rounded-2xl bg-card px-5 py-3" role="region" aria-label="彈幕控制">
      <span className="text-muted-foreground">{nowPlayingDanmaku(now)}</span>
      {now.media_key !== null && RECHECKABLE.includes(now.danmaku) && <DanmakuRecheckButton mediaKey={now.media_key} locked={locked} onRecheck={onRecheck} />}
      {adjustable && (
        <span className="ml-auto flex flex-wrap items-center gap-2">
          時間偏移
          <Button size="icon-xs" variant="outline" disabled={locked} aria-label="彈幕提早 0.5 秒" onClick={() => step(-0.5)}>
            <MinusIcon />
          </Button>
          <Input
            className="h-7 w-16 text-center tabular-nums"
            inputMode="decimal"
            aria-label="彈幕時間偏移（秒）"
            value={text}
            disabled={locked}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                const v = Number(text);
                if (Number.isFinite(v)) onOffset(v);
              }
            }}
          />
          <Button size="icon-xs" variant="outline" disabled={locked} aria-label="彈幕延後 0.5 秒" onClick={() => step(0.5)}>
            <PlusIcon />
          </Button>
          <span className="w-16 text-xs text-muted-foreground">{offsetLabel(now.offset)}</span>
          <Button size="xs" variant="outline" disabled={locked} onClick={() => onToggle(!now.enabled)}>
            {now.enabled ? <EyeOffIcon /> : <EyeIcon />}
            {now.enabled ? "關閉彈幕" : "顯示彈幕"}
          </Button>
        </span>
      )}
    </div>
  );
}
