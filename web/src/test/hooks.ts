import type { ReactElement, ReactNode } from "react";
import { vi } from "vitest";

// Render one component per suite. Keep hook slots in call order and run effects after each pass.
type Slot = { value?: unknown; set?: (v: unknown) => void; deps?: unknown[]; cleanup?: (() => void) | undefined };
const slots: Slot[] = [];
let cursor = 0;
let dirty = false;
let effects: (() => void)[] = [];
const slot = () => (slots[cursor++] ??= {});
const sameDeps = (a: unknown[] | undefined, b: unknown[] | undefined) => a !== undefined && b !== undefined && a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
export async function mockReact() {
  const actual = await vi.importActual<typeof import("react")>("react");
  const useMemo = <T,>(f: () => T, deps: unknown[]) => {
    const s = slot();
    if (!sameDeps(s.deps, deps)) {
      s.value = f();
      s.deps = deps;
    }
    return s.value as T;
  };
  return {
    ...actual,
    useState: (init: unknown) => {
      const s = slot();
      if (!("value" in s)) {
        s.value = typeof init === "function" ? init() : init;
        s.set = (v: unknown) => {
          const next = typeof v === "function" ? v(s.value) : v;
          if (!Object.is(next, s.value)) {
            s.value = next;
            dirty = true;
          }
        };
      }
      return [s.value, s.set];
    },
    useRef: (init: unknown) => {
      const s = slot();
      if (!("value" in s)) s.value = { current: init };
      return s.value;
    },
    useMemo,
    useCallback: (f: unknown, deps: unknown[]) => useMemo(() => f, deps),
    useEffect: (f: () => void | (() => void), deps?: unknown[]) => {
      const s = slot();
      if (!sameDeps(s.deps, deps)) {
        s.deps = deps;
        effects.push(() => {
          s.cleanup?.();
          const c = f();
          s.cleanup = typeof c === "function" ? c : undefined;
        });
      }
    },
    useContext: (ctx: { _currentValue: unknown }) => ctx._currentValue,
    useSyncExternalStore: (_sub: unknown, get: () => unknown) => get(),
  };
}

export function unmount() {
  for (const s of slots) s.cleanup?.();
  slots.length = 0;
  effects = [];
}

export function renderChild(component: () => ReactElement) {
  cursor = slots.length;
  return component();
}

export function renderer(component: () => ReactElement) {
  function render(): ReactElement {
    let tree!: ReactElement;
    let rounds = 0;
    do {
      if (++rounds > 50) throw new Error("the page never settles");
      dirty = false;
      cursor = 0;
      tree = component();
      const run = effects;
      effects = [];
      for (const e of run) e();
    } while (dirty);
    return tree;
  }
  async function settle(): Promise<ReactElement> {
    for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
    return render();
  }
  return { render, settle };
}

export function* elements(node: ReactNode): Generator<ReactElement> {
  if (node === null || node === undefined || typeof node !== "object") return;
  if (Array.isArray(node)) {
    for (const n of node) yield* elements(n);
    return;
  }
  const el = node as ReactElement<{ children?: ReactNode }>;
  if (!("type" in el)) return;
  yield el;
  yield* elements(el.props.children);
}
/** Every string in an element's subtree, joined. */
export function textOf(node: ReactNode): string {
  if (node === null || node === undefined || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  const el = node as ReactElement<{ children?: ReactNode }>;
  return "props" in el ? textOf(el.props.children) : "";
}
