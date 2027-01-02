// Lucian UX/UI Prompt #219 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#219
// The same circular-reveal switch as yohaneowo.com (components/mode-toggle.tsx there).
import { flushSync } from "react-dom";
import { MoonIcon, SunIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useTheme } from "@/lib/theme";

const REVEAL_MS = 700;
const REVEAL_EASING = "cubic-bezier(.65,0,.35,1)";

// Animations on the view-transition pseudo-elements outlive the transition; one left filled at its
// end applies to the next transition's snapshot, so they are cancelled before and after.
function cancelRevealAnimations() {
  for (const animation of document.getAnimations()) {
    const effect = animation.effect;
    if (effect instanceof KeyframeEffect && effect.pseudoElement?.startsWith("::view-transition")) {
      animation.cancel();
    }
  }
}

export function ModeToggle() {
  const { theme, setTheme } = useTheme();

  function toggle(event: React.MouseEvent<HTMLButtonElement>) {
    const next = theme === "dark" ? "light" : "dark";
    const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (typeof document.startViewTransition !== "function" || reduce) {
      setTheme(next);
      return;
    }
    cancelRevealAnimations();
    const box = event.currentTarget.getBoundingClientRect();
    const x = box.left + box.width / 2;
    const y = box.top + box.height / 2;
    const radius = Math.hypot(Math.max(x, window.innerWidth - x), Math.max(y, window.innerHeight - y));
    const root = document.documentElement;
    const expand = next === "dark";
    root.dataset.themeReveal = expand ? "expand" : "shrink";
    const transition = document.startViewTransition(() => {
      flushSync(() => setTheme(next));
      root.dataset.themeTurn = "";
    });
    transition.ready
      .then(() => {
        const circle = [`circle(0px at ${x}px ${y}px)`, `circle(${radius}px at ${x}px ${y}px)`];
        root.animate(
          { clipPath: expand ? circle : [...circle].reverse() },
          {
            duration: REVEAL_MS,
            easing: REVEAL_EASING,
            fill: "forwards",
            pseudoElement: expand ? "::view-transition-new(root)" : "::view-transition-old(root)",
          },
        );
      })
      .catch(() => undefined);
    transition.finished.finally(() => {
      cancelRevealAnimations();
      delete root.dataset.themeReveal;
      delete root.dataset.themeTurn;
    });
  }

  return (
    <Button variant="ghost" size="icon-sm" aria-label="切換深色／淺色" onClick={toggle} className="theme-toggle">
      <SunIcon className="dark:hidden" />
      <MoonIcon className="hidden dark:block" />
    </Button>
  );
}
