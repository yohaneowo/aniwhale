import { Maximize2Icon, SquareIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { VideoArea } from "@/components/video-area";
import type { NowPlaying } from "@/lib/media-types";

/**
 * The video while another page is open (phase 3a): it keeps playing in a small box in the
 * lower-right corner, with a strip above it to go back to 正在播放 or stop. The box is the only
 * part the app's player window covers; the strip is the page's own.
 */
export function MiniPlayer({ now, onOpen, onStop }: { now: NowPlaying; onOpen: () => void; onStop: () => void }) {
  return (
    <div className="fixed right-4 bottom-4 z-50 flex w-80 flex-col overflow-hidden rounded-xl bg-popover shadow-[0_8px_40px_rgb(0_0_0/40%)] ring-1 ring-foreground/10" role="region" aria-label="正在播放（縮小）">
      <div className="flex h-10 items-center gap-1 pr-1.5 pl-3.5 text-xs">
        <button type="button" className="min-w-0 flex-1 truncate text-left font-medium hover:underline" title={`${now.title}：回到「正在播放」`} onClick={onOpen}>
          {now.title}
        </button>
        <Button size="icon-xs" variant="ghost" aria-label="回到正在播放" title="回到「正在播放」" onClick={onOpen}>
          <Maximize2Icon />
        </Button>
        <Button size="icon-xs" variant="ghost" aria-label="停止播放" title="停止播放（會記住看到哪裡）" onClick={onStop}>
          <SquareIcon className="fill-current" />
        </Button>
      </div>
      <VideoArea className="aspect-video w-full" label={`正在播放：${now.title}`} />
    </div>
  );
}
