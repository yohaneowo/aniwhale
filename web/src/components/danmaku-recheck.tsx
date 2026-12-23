import { RefreshCwIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { RECHECK_GAP_MS, recheckGate } from "@/lib/media";

// one for the whole page: the work page and the bar count the same video's presses together
const gate = recheckGate();

/**
 * 重新比對 (owner 2026-11-29): asks the website's danmaku proxy again for one video now, whatever
 * 「沒有」 or 「待確認」 is kept. Disabled while Trakt is written to; a video counts once per 10 s
 * (the button stays disabled that long, and the app refuses a second press too).
 */
export function DanmakuRecheckButton({ mediaKey, locked, onRecheck }: { mediaKey: string; locked: boolean; onRecheck: (mediaKey: string) => void }) {
  const [cooling, setCooling] = useState(false);
  useEffect(() => {
    if (!cooling) return;
    const t = setTimeout(() => setCooling(false), RECHECK_GAP_MS);
    return () => clearTimeout(t);
  }, [cooling]);
  return (
    <Button
      size="xs"
      variant="ghost"
      disabled={locked || cooling}
      title={cooling ? "剛剛比對過，10 秒後才能再按" : "不管之前的「找不到」或「待確認」，現在再問一次網站"}
      onClick={() => {
        if (!gate.take(mediaKey, Date.now())) return;
        setCooling(true);
        onRecheck(mediaKey);
      }}
    >
      <RefreshCwIcon />
      重新比對
    </Button>
  );
}
