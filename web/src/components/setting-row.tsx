import { useId } from "react";
import { ChevronRightIcon } from "lucide-react";
import { cn } from "cn";

/** A titled group of rows, like a page of the system's settings. */
export function SettingGroup({ title, note, children }: { title: string; note?: React.ReactNode; children: React.ReactNode }) {
  return (
    <section className="flex flex-col gap-2.5">
      <h2 className="text-base font-semibold">{title}</h2>
      <div className="flex flex-col divide-y border-y">{children}</div>
      {note && <div className="max-w-[72ch] text-xs text-muted-foreground">{note}</div>}
    </section>
  );
}

/** What a row is at the left, its control at the right. */
export function SettingRow({ label, note, tone, children }: { label: React.ReactNode; note?: React.ReactNode; tone?: "danger"; children?: React.ReactNode }) {
  return (
    <div className="flex flex-wrap items-center gap-x-6 gap-y-3 py-3.5">
      <div className="flex min-w-48 flex-1 flex-col gap-0.5">
        <span>{label}</span>
        {note && <span className={cn("max-w-[64ch] text-xs", tone === "danger" ? "text-destructive" : "text-muted-foreground")}>{note}</span>}
      </div>
      {children && <div className="flex flex-wrap items-center gap-2">{children}</div>}
    </div>
  );
}

/** A labelled field that takes the row's width. */
export function SettingField({ label, note, children }: { label: React.ReactNode; note?: React.ReactNode; children: (id: string) => React.ReactNode }) {
  const id = useId();
  return (
    <div className="flex flex-col gap-1.5 py-3.5">
      <label htmlFor={id}>{label}</label>
      {children(id)}
      {note && <span className="text-xs text-muted-foreground">{note}</span>}
    </div>
  );
}

/** What few people change, closed until asked for. */
export function Advanced({ label, open, children }: { label: string; open?: boolean; children: React.ReactNode }) {
  return (
    <details open={open} className="group">
      <summary className="flex w-fit items-center gap-1 rounded-md px-1 text-sm text-tint-text outline-none hover:underline focus-visible:ring-3 focus-visible:ring-ring/50">
        <ChevronRightIcon aria-hidden="true" className="size-4 transition-transform group-open:rotate-90" />
        {label}
      </summary>
      <div className="mt-4 flex flex-col gap-6">{children}</div>
    </details>
  );
}
