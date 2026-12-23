import { createContext, useCallback, useContext, useEffect, useMemo, useState } from "react";

// Light and dark like the main site (class on <html>, dark by default). The main site uses
// next-themes, whose no-flash script is inline; this site forbids inline scripts, so index.html
// starts with class="dark" and this switches it once the stored choice is read.
export type Theme = "dark" | "light";
const KEY = "anime-desktop.theme";

function storedTheme(): Theme {
  try {
    return window.localStorage.getItem(KEY) === "light" ? "light" : "dark";
  } catch {
    return "dark";
  }
}

function apply(theme: Theme) {
  document.documentElement.classList.toggle("dark", theme === "dark");
}

const ThemeContext = createContext<{ theme: Theme; setTheme: (theme: Theme) => void }>({
  theme: "dark",
  setTheme: () => undefined,
});

export function ThemeProvider({ children }: { children: React.ReactNode }) {
  const [theme, setThemeState] = useState<Theme>(() => {
    const initial = storedTheme();
    apply(initial);
    return initial;
  });

  useEffect(() => apply(theme), [theme]);

  const setTheme = useCallback((next: Theme) => {
    apply(next);
    setThemeState(next);
    try {
      window.localStorage.setItem(KEY, next);
    } catch {
      /* private mode: the choice lasts until reload */
    }
  }, []);

  const value = useMemo(() => ({ theme, setTheme }), [theme, setTheme]);
  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}

export function useTheme() {
  return useContext(ThemeContext);
}
