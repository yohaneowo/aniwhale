import { cn } from "cn";

export type Segment<T extends string | number> = { value: T; label: React.ReactNode };

/** A word that is chosen or not; the chosen one is underlined. */
export const TEXT_TAB =
  "relative h-full shrink-0 rounded-sm text-sm whitespace-nowrap text-muted-foreground transition-colors outline-none after:absolute after:inset-x-0 after:bottom-0.5 after:h-[1.5px] after:bg-current after:opacity-0 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/60 focus-visible:ring-inset disabled:opacity-40 aria-pressed:text-foreground aria-pressed:after:opacity-100 aria-selected:text-foreground aria-selected:after:opacity-100 aria-[current=page]:text-foreground aria-[current=page]:after:opacity-100";

/** One choice out of a few, all visible. */
export function Segmented<T extends string | number>({
  label,
  value,
  items,
  disabled,
  onChange,
  className,
}: {
  label: string;
  value: T;
  items: Segment<T>[];
  disabled?: boolean;
  onChange: (value: T) => void;
  className?: string;
}) {
  return (
    <div role="group" aria-label={label} className={cn("inline-flex h-9 w-fit max-w-full items-center gap-6 overflow-x-auto px-0.5 [scrollbar-width:none]", className)}>
      {items.map((it) => (
        <button
          key={it.value}
          type="button"
          aria-pressed={value === it.value}
          disabled={disabled}
          onClick={() => onChange(it.value)}
          className={TEXT_TAB}
        >
          {it.label}
        </button>
      ))}
    </div>
  );
}
