import { useState } from "react";
import { Button } from "@/components/ui/button";
import { api, errorText } from "@/lib/api";
import { useSending } from "@/lib/sending";

// Shown while a write session runs. "中止送出" is the only thing that reaches it: what has not been
// handed to the network yet is not sent; a request already going out cannot be called back.
export function SendingBanner() {
  return useSending() ? <ActiveSend /> : null;
}

function ActiveSend() {
  const [msg, setMsg] = useState<string | null>(null);
  const abort = () =>
    api
      .abortSend()
      .then((ok) => setMsg(ok ? "已要求中止：還沒送出的不會再送；正在送的那一筆可能已經送出，結果會列在「待確認寫入」。" : "送出已經結束了。"))
      .catch((e) => setMsg(errorText(e)));
  return (
    <div role="alert" className="mt-5 flex w-full flex-wrap items-center gap-3 rounded-2xl bg-destructive/12 px-4 py-3">
      <p className="flex-1 text-sm">
        正在送出到 Trakt，請稍候。送出期間不能改設定、實寫開關、作品對照、登入、書架或播放。{msg && ` ${msg}`}
      </p>
      <Button variant="destructive" size="sm" onClick={abort}>
        中止送出
      </Button>
    </div>
  );
}
