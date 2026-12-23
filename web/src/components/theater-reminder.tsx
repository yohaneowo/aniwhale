import { useEffect, useRef } from "react";
import { buttonVariants } from "@/components/ui/button";
import { reminderKey, reminderText } from "@/lib/theater";

/**
 * The reminder before a 放映廳 play marks a purchase watched (docs/phase3d-1-spec.md §2.9, §7.4).
 * The focus starts on 取消; 播放並記帳 is not the default button: Enter (unless the focus is on
 * 播放並記帳) and Esc cancel; only a click, or Tab to 播放並記帳 and Space/Enter, confirms.
 * Cancelling sends nothing.
 *
 * Review M5: a modal. Tab and Shift+Tab go round its two buttons and never leave it; the focus
 * cannot go to the page behind it (anything there that takes the focus gives it back to 取消);
 * when it closes, the focus goes back where it was before it opened (線上看).
 */
export function TheaterReminder({ movie, onCancel, onConfirm }: { movie: boolean; onCancel: () => void; onConfirm: () => void }) {
  const t = reminderText(movie);
  const dialogRef = useRef<HTMLDivElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const confirmRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    cancelRef.current?.focus();
    // the page behind: whatever takes the focus there gives it back
    const keep = (e: FocusEvent) => {
      const d = dialogRef.current;
      if (d && e.target instanceof Node && !d.contains(e.target)) cancelRef.current?.focus();
    };
    document.addEventListener("focusin", keep);
    return () => {
      document.removeEventListener("focusin", keep);
      if (before && before.isConnected) before.focus();
    };
  }, []);
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/30">
      <div
        ref={dialogRef}
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="theater-reminder-title"
        className="flex w-full max-w-md flex-col gap-3 rounded-xl bg-popover p-4 text-sm text-popover-foreground ring-1 ring-foreground/10"
        onKeyDown={(e) => {
          if (e.key === "Tab") {
            // round the two buttons, both ways
            e.preventDefault();
            const onConfirmButton = document.activeElement === confirmRef.current;
            const onCancelButton = document.activeElement === cancelRef.current;
            const next = e.shiftKey ? (onCancelButton ? confirmRef : cancelRef) : onConfirmButton || !onCancelButton ? cancelRef : confirmRef;
            next.current?.focus();
            return;
          }
          if (reminderKey(e.key, e.target === confirmRef.current) === "cancel") {
            e.preventDefault();
            e.stopPropagation();
            onCancel();
          }
        }}
      >
        <h2 id="theater-reminder-title" className="font-semibold">
          {t.title}
        </h2>
        {t.lines.map((l, i) => (
          <p key={i}>{l}</p>
        ))}
        <div className="flex justify-end gap-2">
          <button ref={cancelRef} type="button" data-initial-focus="" className={buttonVariants({ variant: "default", size: "sm" })} onClick={onCancel}>
            {t.cancel}
          </button>
          <button ref={confirmRef} type="button" data-confirm="" className={buttonVariants({ variant: "outline", size: "sm" })} onClick={onConfirm}>
            {t.confirm}
          </button>
        </div>
      </div>
    </div>
  );
}
