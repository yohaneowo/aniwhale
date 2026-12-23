import { createContext, useCallback, useContext, useMemo, useState } from "react";

// In-app navigation (the web view has no address bar): a page name plus an optional work id.
// phase 3a: "playing" is the 正在播放 page (the video area; the player is inside the app)
// phase 3b: "stats" is the 統計 page; phase 3c: "member" is the 會員 page (yohaneowo.com member mode)
export type Page = "shelf" | "calendar" | "library" | "cache" | "playing" | "stats" | "plans" | "member" | "settings" | "work";
export type Route = { page: Page; workId?: number };

type NavValue = { route: Route; go: (route: Route) => void; back: () => void };

const NavContext = createContext<NavValue>({ route: { page: "shelf" }, go: () => undefined, back: () => undefined });

export function NavProvider({ children, initial }: { children: React.ReactNode; initial?: Route }) {
  const [stack, setStack] = useState<Route[]>([initial ?? { page: "shelf" }]);
  const go = useCallback((route: Route) => {
    setStack((s) => [...s.slice(-20), route]);
    window.scrollTo?.(0, 0);
  }, []);
  const back = useCallback(() => setStack((s) => (s.length > 1 ? s.slice(0, -1) : s)), []);
  const value = useMemo(() => ({ route: stack[stack.length - 1], go, back }), [stack, go, back]);
  return <NavContext.Provider value={value}>{children}</NavContext.Provider>;
}

export function useNav() {
  return useContext(NavContext);
}
