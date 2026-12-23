import { Button } from "@/components/ui/button";
import type { MemberQueue, Notify, WatchEvent } from "@/lib/member-types";

type Props = {
  queue: MemberQueue;
  /** whether notifications can be made now (fix 1, H3); null when not logged in */
  notify: Notify | null;
  note: string | null;
  busy: boolean;
  onFlush: () => void;
};

/** "Test (2020) S1E3" / "Film（電影）" */
export function watchLine(e: WatchEvent): string {
  const title = e.title ?? (e.trakt_id !== null ? `Trakt #${e.trakt_id}` : "（無標題）");
  if (e.kind === "movie") return `${title}（電影）`;
  return `${title} S${e.season ?? "?"}E${e.episode ?? "?"}`;
}

/**
 * 觀看通知: what the app told (or still has to tell) the server after writing Trakt. Display and
 * statistics only on the server; the Trakt write itself was done either way.
 */
export function MemberWatches({ queue, notify, note, busy, onFlush }: Props) {
  const ready = notify === "ready";
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-lg font-semibold">觀看通知</h2>
        <span className="text-xs text-muted-foreground">
          app 寫完 Trakt 後順便告訴伺服器看完哪一集；只用來在網站顯示和統計，不算 owo、不退幣。只有網站綁的 Trakt 和 app 登入的 Trakt 是同一個帳號時才會產生，而且只以當時登入的會員身分送出。
        </span>
      </div>
      {!ready && (
        <p role="status" className={notify === "unsupported" ? "text-sm text-muted-foreground" : "text-sm text-destructive"}>
          {note ?? "現在不送觀看通知"}
        </p>
      )}
      <p className="text-sm">
        待送出：<strong>{queue.pending} 筆</strong>
        {queue.held > 0 && <span className="text-muted-foreground">（另有 {queue.held} 筆是別的會員身分的，暫停不送）</span>}
        {queue.last_sent_at && <span className="text-muted-foreground">（上次送出 {new Date(queue.last_sent_at).toLocaleString()}）</span>}
      </p>
      {queue.last_error && (
        <p className="text-sm text-destructive">
          上次失敗：{queue.last_error}
          {queue.last_error_at ? `（${new Date(queue.last_error_at).toLocaleString()}）` : ""}。會自動重送：1、5、15 分鐘，1、6 小時，之後每天一次，最多 20 次或 14 天。
        </p>
      )}
      <div>
        <Button variant="outline" size="sm" disabled={busy || !ready || queue.pending === 0} onClick={onFlush}>
          立刻重送
        </Button>
      </div>
      {queue.items.length > 0 && (
        <ul className="flex flex-col gap-1 text-sm">
          {queue.items.map((it) => (
            <li key={it.event.event_id} className="flex flex-wrap gap-x-3 rounded-lg border px-3 py-1.5">
              <span className="font-medium">{watchLine(it.event)}</span>
              {it.held && <span className="text-destructive">暫停（別的會員身分的）</span>}
              <span className="text-muted-foreground">看完 {new Date(it.event.watched_at).toLocaleString()}</span>
              <span className="text-muted-foreground">
                試過 {it.attempts} 次{it.last_error ? `，上次 ${it.last_error}` : ""}，下次 {new Date(it.next_at).toLocaleString()}
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
