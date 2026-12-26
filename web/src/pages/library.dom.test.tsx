// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { setInvoker } from "@/lib/api";
import { LibraryPage } from "./library";

it("keeps only the focused folder's full shelf and preserves its assignment on blur", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const workIds = [5, null, 42];
  const writes: unknown[] = [];
  setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "folders") {
      return workIds.map((work_id, i) => ({ folder: { id: i + 1, path: String(i), work_id }, files: [] })) as T;
    }
    if (cmd === "shelf") {
      return [{ work: { id: 9, name_cn: "第二部" } }, { work: { id: 5, name: "First" } }] as T;
    }
    if (cmd === "set_folder_work") {
      writes.push(args);
      workIds[Number(args?.folderId) - 1] = args?.workId as number | null;
      return undefined as T;
    }
    throw new Error(cmd);
  });

  const box = document.body.appendChild(document.createElement("div"));
  const root = createRoot(box);
  try {
    await act(async () => root.render(<LibraryPage onPlayStarted={() => {}} />));
    const selects = [...box.querySelectorAll("select")];
    const counts = () => selects.map((s) => s.options.length);
    const [first, second] = selects;
    expect(counts()).toEqual([2, 1, 1]);
    expect(selects.map((s) => s.value)).toEqual(["5", "", ""]);

    await act(async () => first.focus());
    expect([...first.options].map((o) => o.text)).toEqual(["（未指定）", "第二部", "First"]);
    expect(first.value).toBe("5");
    await act(async () => {
      first.value = "9";
      first.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(writes).toEqual([{ folderId: 1, workId: 9 }]);
    expect(document.activeElement).toBe(first);

    await act(async () => second.focus());
    expect(counts()).toEqual([2, 3, 1]);
    expect(first.selectedOptions[0].text).toBe("第二部");
    await act(async () => second.blur());
    expect(counts()).toEqual([2, 1, 1]);
  } finally {
    await act(async () => root.unmount());
    box.remove();
    setInvoker(async () => Promise.reject(new Error("no invoker")));
    vi.unstubAllGlobals();
  }
});
