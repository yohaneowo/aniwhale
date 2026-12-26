// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { setInvoker } from "@/lib/api";
import { setRemoteSending } from "@/lib/sending";
import { LibraryPage } from "./library";

it("loads titles only, expands the focused picker and keeps assignments on a failed refresh", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const workIds = [5, null, 42];
  const calls: string[] = [];
  const writes: unknown[] = [];
  setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
    calls.push(cmd);
    if (cmd === "folders") {
      return workIds.map((work_id, i) => ({ folder: { id: i + 1, path: String(i), work_id }, files: [] })) as T;
    }
    if (cmd === "work_titles") {
      if (writes.length) throw new Error("title refresh failed");
      return [{ id: 9, name: "Second", name_cn: "第二部" }, { id: 5, name: "First", name_cn: "" }] as T;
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
    expect(calls).toEqual(["folders", "work_titles"]);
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
    expect(calls.slice(2)).toEqual(["set_folder_work", "folders", "work_titles"]);
    expect(box.textContent).not.toContain("title refresh failed");
    expect(document.activeElement).toBe(first);

    await act(async () => second.focus());
    expect(counts()).toEqual([2, 3, 1]);
    expect(first.selectedOptions[0].text).toBe("第二部");
    await act(async () => second.blur());
    expect(counts()).toEqual([2, 1, 1]);

    await act(async () => setRemoteSending(true));
    expect(selects.every((s) => s.disabled)).toBe(true);
    await act(async () => setRemoteSending(false));
    expect(selects.every((s) => !s.disabled)).toBe(true);

    await act(async () => first.focus());
    await act(async () => {
      first.value = "";
      first.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(writes[1]).toEqual({ folderId: 1, workId: null });
    expect(first.value).toBe("");
    expect(calls).not.toContain("shelf");
  } finally {
    await act(async () => root.unmount());
    box.remove();
    setRemoteSending(false);
    setInvoker(async () => Promise.reject(new Error("no invoker")));
    vi.unstubAllGlobals();
  }
});
