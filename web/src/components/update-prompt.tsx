import { useCallback, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { api, errorText } from "@/lib/api";
import { listenWhileMounted } from "@/lib/events";
import { promptNote, shouldPrompt, type UpdateStatus } from "@/lib/update";

/// What the prompt shows (kept apart so it can be rendered in tests).
export function UpdatePromptBody({ s, busy, msg }: { s: UpdateStatus; busy: boolean; msg: string | null }) {
  const a = s.available;
  if (!a) return null;
  return (
    <div className="flex flex-col gap-3 text-sm">
      <p>
        新版本 <strong>{a.version}</strong>（目前 {s.current}）
      </p>
      {a.notes && <div className="max-h-56 overflow-y-auto rounded-xl bg-secondary px-4 py-3 whitespace-pre-wrap">{a.notes}</div>}
      <p className="text-muted-foreground">{busy ? "正在下載並安裝更新，app 馬上會關閉…" : promptNote(s)}</p>
      {(msg ?? s.waiting) && (
        <p role="alert" className="rounded-xl bg-destructive/12 px-4 py-3 text-destructive">
          {msg ?? s.waiting}
        </p>
      )}
    </div>
  );
}

/// Follows the update state (event `update-status`); a newer version opens the prompt.
export function useUpdateStatus() {
  const [s, setS] = useState<UpdateStatus | null>(null);
  const refresh = useCallback(() => {
    api
      .updateStatus()
      .then(setS)
      .catch(() => undefined);
  }, []);
  useEffect(() => {
    refresh();
    return listenWhileMounted((on) => on<UpdateStatus>("update-status", (e) => setS(e.payload)));
  }, [refresh]);
  return { s, refresh };
}

export function UpdatePrompt() {
  const { s } = useUpdateStatus();
  // 「稍後」: not asked again for this version until the next start
  const [later, setLater] = useState<string | null>(null);
  if (!s?.available || !shouldPrompt(s, later)) return null;
  const version = s.available.version;
  return <OfferDialog key={version} s={s} postpone={() => setLater(version)} />;
}

function OfferDialog({ s, postpone }: { s: UpdateStatus; postpone: () => void }) {
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);
  const now = () => {
    setBusy(true);
    setMsg(null);
    // on success the app closes; an answer means it did not install now
    api
      .updateInstall()
      .catch((e) => setMsg(errorText(e)))
      .finally(() => setBusy(false));
  };
  return (
    <Dialog open onOpenChange={(open) => !open && !busy && postpone()}>
      <DialogContent showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>有新版本</DialogTitle>
          <DialogDescription>鯨番有新版本可以更新。</DialogDescription>
        </DialogHeader>
        <UpdatePromptBody s={s} busy={busy} msg={msg} />
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={postpone}>
            稍後
          </Button>
          <Button disabled={busy} onClick={now}>
            {busy ? "更新中…" : "立即更新"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
