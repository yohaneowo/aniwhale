import { useState } from "react";
import { cn } from "cn";
import { useWideArt } from "@/lib/wide-art";

/** Bangumi's cover as uploaded: the shelf keeps the address of a copy 400 pixels wide, too small for a hero. */
export const fullCover = (url: string) => url.replace(/^(https:\/\/lain\.bgm\.tv)\/r\/\d+\//, "$1/");

const SHADE =
  "bg-[linear-gradient(color-mix(in_srgb,var(--background)_60%,transparent),transparent_18%),linear-gradient(to_top,var(--background)_var(--shade-full,4%),color-mix(in_srgb,var(--background)_78%,transparent)_var(--shade-most,34%),transparent_var(--shade-none,66%)),linear-gradient(90deg,color-mix(in_srgb,var(--background)_55%,transparent),transparent_60%)]";

/** A wide picture lies under the words too, whatever is on it: darker at the left and below, and under the bar, where the live-write state has to stay readable. */
const WIDE_SHADE =
  "bg-[linear-gradient(90deg,color-mix(in_srgb,var(--background)_80%,transparent),color-mix(in_srgb,var(--background)_52%,transparent)_28%,transparent_62%),linear-gradient(to_top,color-mix(in_srgb,var(--background)_72%,transparent)_var(--shade-most,34%),transparent_var(--shade-none,66%)),linear-gradient(color-mix(in_srgb,var(--background)_78%,transparent),color-mix(in_srgb,var(--background)_58%,transparent)_3.5rem,transparent_9rem)]";

/** The picture behind a page, under everything else of it: the work's wide one, or its cover melted into its own colours. */
export function HeroArt({ work, className }: { work: { id: number; image_url: string } | null | undefined; className?: string }) {
  const found = useWideArt(work?.id ?? null);
  // a file that cannot be drawn is as good as none
  const [broken, setBroken] = useState<string | null>(null);
  const wide = found && found === broken ? null : found;
  const src = work?.image_url;
  if (!work || (!src && !wide)) return null;
  return (
    <div key={work.id} aria-hidden="true" data-slot="hero" className={cn("pointer-events-none absolute inset-x-0 top-0 -z-10 h-dvh min-h-[40rem] animate-in overflow-hidden duration-700 fade-in", className)}>
      {src && <img src={src} alt="" className="absolute inset-0 size-full scale-125 object-cover opacity-55 blur-3xl" />}
      {/* a wide picture from the disk is there within moments: the cover waits, so that it does not flash up before or under it */}
      {src && (
        <div className={cn("hero-cover absolute top-0 right-0 h-[86%] w-[56%]", wide !== null && "animate-in delay-500 duration-500 fill-mode-backwards fade-in")}>
          <div className="relative size-full">
            {/* the small one is there at once; the full one lies over it when it arrives, or never */}
            {[...new Set([src, fullCover(src)])].map((url) => (
              <img key={url} src={url} alt="" className="absolute inset-0 size-full object-cover object-[50%_34%]" />
            ))}
          </div>
        </div>
      )}
      {wide && (
        <div data-slot="wide-art" className="absolute inset-0 animate-in duration-500 fade-in">
          <img src={wide} alt="" className="size-full object-cover object-[50%_25%]" onError={() => setBroken(wide)} />
          <div className={cn("absolute inset-0", WIDE_SHADE)} />
        </div>
      )}
      <div className={cn("absolute inset-0", SHADE)} />
    </div>
  );
}

/** A quiet wash of a cover's colours, for pages without a hero (dark only). */
export function Ambient({ src }: { src: string | null | undefined }) {
  if (!src) return null;
  return (
    <div aria-hidden="true" className="pointer-events-none fixed inset-0 -z-10 hidden overflow-hidden dark:block">
      <img src={src} alt="" className="size-full scale-150 object-cover opacity-[0.16] blur-[100px]" />
    </div>
  );
}

/** A large bold title; long ones are set smaller so that they stay within two or three lines. */
export function HeroTitle({ lang, children }: { lang?: string; children: string }) {
  const long = [...children].length;
  return (
    <h1
      lang={lang}
      className={cn(
        "line-clamp-4 max-w-[min(100%,58rem,55vw)] leading-[1.2] font-[700] text-balance",
        long <= 10 ? "text-[clamp(2.125rem,3.7vw,4rem)]" : long <= 20 ? "text-[clamp(1.875rem,3vw,3.25rem)]" : "text-[clamp(1.625rem,2.7vw,3rem)]",
      )}
    >
      {children}
    </h1>
  );
}
