/** A request whose answer the test hands over when it wants. */
export function deferred<T>() {
  const pending: { workId: number; ep: number; resolve: (v: T) => void; reject: (e: unknown) => void }[] = [];
  const fetch = (workId: number, ep: number) =>
    new Promise<T>((resolve, reject) => {
      pending.push({ workId, ep, resolve, reject });
    });
  return { fetch, pending };
}

export const flush = () => new Promise((r) => setTimeout(r, 0));
