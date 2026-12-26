import { setInvoker } from "@/lib/api";

type Call = { cmd: string; args?: Record<string, unknown> };

export function record(answer: unknown) {
  const calls: Call[] = [];
  setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args });
    return answer as T;
  });
  return calls;
}
