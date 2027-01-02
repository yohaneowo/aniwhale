import { Switch as SwitchPrimitive } from "@base-ui/react/switch";
import { cn } from "cn";

/** On is the foreground; `danger` (live Trakt writes) is red. */
export function Switch({ className, danger = false, ...props }: SwitchPrimitive.Root.Props & { danger?: boolean }) {
  return (
    <SwitchPrimitive.Root
      data-slot="switch"
      className={cn(
        "relative inline-flex h-[26px] w-11 shrink-0 items-center rounded-full bg-muted-foreground/35 p-0.5 transition-colors duration-200 outline-none focus-visible:ring-3 focus-visible:ring-ring/50 data-disabled:opacity-40",
        danger ? "data-checked:bg-[#ff3b30]" : "data-checked:bg-foreground",
        className,
      )}
      {...props}
    >
      <SwitchPrimitive.Thumb className={cn("size-[22px] rounded-full bg-white shadow-sm transition-[translate,background-color] duration-200 ease-[cubic-bezier(0.32,0.72,0,1)] data-checked:translate-x-[18px]", !danger && "data-checked:bg-background")} />
    </SwitchPrimitive.Root>
  );
}
