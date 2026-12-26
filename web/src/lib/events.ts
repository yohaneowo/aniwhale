import type { EventCallback, EventName, UnlistenFn } from "@tauri-apps/api/event";

type Subscribe = <T>(name: EventName, handler: EventCallback<T>) => void;

// React can clean up an effect before the import or any individual listen call finishes.
// Ignore events immediately and release each registration as soon as its handle is available.
export function listenWhileMounted(register: (on: Subscribe) => void) {
  let active = true;
  const handles: UnlistenFn[] = [];
  import("@tauri-apps/api/event")
    .then(({ listen }) => {
      if (!active) return;
      register(<T>(name: EventName, handler: EventCallback<T>) => {
        listen<T>(name, (event) => {
          if (active) handler(event);
        })
          .then((stop) => {
            if (active) handles.push(stop);
            else return stop();
          })
          .catch(() => undefined);
      });
    })
    .catch(() => undefined);
  return () => {
    active = false;
    for (const stop of handles) Promise.resolve().then(stop).catch(() => undefined);
  };
}
