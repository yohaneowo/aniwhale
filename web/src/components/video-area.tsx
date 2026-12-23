import { useEffect, useRef } from "react";
import { cn } from "cn";
import { api } from "@/lib/api";
import type { ViewRect } from "@/lib/media-types";
import { sameRect, viewRect, viewSequence } from "@/lib/player-view";

// one counter for the whole page: whichever video area speaks last wins (lib/player-view.ts)
const nextSeq = viewSequence();

/**
 * The box the video shows in (phase 3a). mpv's window is not in the web view: the app places its
 * child window over this box, so this only tells the app where the box is — when it is laid out,
 * resized, scrolled, or when the window changes — and that it is gone when this unmounts.
 */
export function VideoArea({ className, label }: { className?: string; label?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let last: ViewRect | null | undefined;
    let raf = 0;
    const send = () => {
      raf = 0;
      const r = viewRect(el.getBoundingClientRect());
      if (last !== undefined && sameRect(last, r)) return;
      last = r;
      api.playerView(r, nextSeq()).catch(() => undefined);
    };
    const schedule = () => {
      if (!raf) raf = requestAnimationFrame(send);
    };
    send();
    const ro = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(schedule);
    ro?.observe(el);
    window.addEventListener("resize", schedule);
    window.addEventListener("scroll", schedule, true);
    // a layout change nothing above reports (fonts, a banner appearing): looked at now and then
    const timer = setInterval(schedule, 500);
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", schedule);
      window.removeEventListener("scroll", schedule, true);
      clearInterval(timer);
      if (raf) cancelAnimationFrame(raf);
      // gone from the page: the player's window hides (until another area speaks)
      api.playerView(null, nextSeq()).catch(() => undefined);
    };
  }, []);
  return (
    <div ref={ref} role="img" aria-label={label ?? "影片"} className={cn("bg-black", className)} data-slot="video-area">
      <span className="sr-only">{label ?? "影片"}</span>
    </div>
  );
}
