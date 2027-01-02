import { ChevronsUpDownIcon } from "lucide-react";
import { cn } from "cn";

/** The platform's own select in the app's look: its popup, keyboard and type-ahead stay native. */
export function NativeSelect({ className, children, ...props }: React.ComponentProps<"select">) {
  return (
    <span className={cn("relative inline-flex min-w-0 items-center", className)}>
      <select
        className="h-8 w-full min-w-0 appearance-none truncate rounded-full border border-transparent bg-secondary py-0 pr-8 pl-3.5 text-xs font-medium outline-none field-sizing-content focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:opacity-40 [&>option]:bg-popover [&>option]:text-popover-foreground"
        {...props}
      >
        {children}
      </select>
      <ChevronsUpDownIcon aria-hidden="true" className="pointer-events-none absolute right-2.5 size-3.5 text-muted-foreground" />
    </span>
  );
}
