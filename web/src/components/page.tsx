import { FilmIcon } from "lucide-react";
import { cn } from "cn";
import { workTitle } from "@/lib/format";
import type { Work } from "@/lib/types";

/** A page's large title, with its actions at the right. */
export function PageHeader({ title, note, children }: { title: string; note?: React.ReactNode; children?: React.ReactNode }) {
  return (
    <div className="flex flex-wrap items-end gap-x-8 gap-y-4">
      <div className="flex min-w-0 flex-col gap-1">
        <h1 className="text-[clamp(2rem,3vw,3.25rem)] leading-[1.2] font-[700]">{title}</h1>
        {note}
      </div>
      {children && <div className="ml-auto flex flex-wrap items-center gap-2 pb-2">{children}</div>}
    </div>
  );
}

export function SectionTitle({ className, ...props }: React.ComponentProps<"h2">) {
  return <h2 className={cn("text-base font-semibold", className)} {...props} />;
}

/** What an action answered. */
export function Notice({ children }: { children: React.ReactNode }) {
  return (
    <p role="status" className="border-l-2 border-foreground/60 py-1 pl-4 text-sm">
      {children}
    </p>
  );
}

/**
 * Bangumi's Chinese names are Simplified, the original ones Japanese: each needs its own font. A work
 * without a Chinese name may be a Chinese one; a Japanese font has no 战 or 记 and would mix two faces.
 */
export function titleLang(w: Pick<Work, "name" | "name_cn">) {
  return w.name_cn || (/\p{Script=Han}/u.test(w.name) && !/[\p{Script=Hiragana}\p{Script=Katakana}]/u.test(w.name)) ? "zh-Hans" : "ja";
}

export function WorkTitleText({ work, className }: { work: Pick<Work, "name" | "name_cn">; className?: string }) {
  return (
    <span lang={titleLang(work)} className={className}>
      {workTitle(work)}
    </span>
  );
}

export function Poster({ src, className, children }: { src: string | null | undefined; className?: string; children?: React.ReactNode }) {
  return (
    <div className={cn("relative aspect-[3/4] w-full overflow-hidden rounded-[5px] bg-muted", className)}>
      <FilmIcon aria-hidden="true" className="absolute top-1/2 left-1/2 size-7 -translate-1/2 text-muted-foreground/40" />
      {src && <img src={src} alt="" loading="lazy" className="relative size-full object-cover" />}
      {children}
    </div>
  );
}

export function ProgressBar({ percent, className }: { percent: number; className?: string }) {
  return (
    <div aria-hidden="true" className={cn("h-px w-full bg-foreground/25", className)}>
      <div className="h-0.5 -translate-y-px bg-foreground transition-[width] duration-500" style={{ width: `${Math.min(100, Math.max(0, percent))}%` }} />
    </div>
  );
}
