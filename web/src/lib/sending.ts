import { useSyncExternalStore } from "react";

// Owner decision (2026-11-27): while Trakt is being written to, the whole app is locked. The back
// end refuses every change during a write session; the page also greys out those controls.
// `local`: a live confirm from this window is in flight; `remote`: app_status says a write session
// runs (in this window or another one).
let local = 0;
let remote = false;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((l) => l());

export function isSending() {
  return local > 0 || remote;
}

export function setRemoteSending(v: boolean) {
  if (remote !== v) {
    remote = v;
    emit();
  }
}

export async function whileSending<T>(f: () => Promise<T>): Promise<T> {
  local += 1;
  emit();
  try {
    return await f();
  } finally {
    local -= 1;
    emit();
  }
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
}

export function useSending() {
  return useSyncExternalStore(subscribe, isSending, isSending);
}
