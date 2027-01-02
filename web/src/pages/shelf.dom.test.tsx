// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { api } from "@/lib/api";
import * as format from "@/lib/format";
import type { ShelfMedia } from "@/lib/media-types";
import * as nav from "@/lib/nav";
import type { ShelfItem } from "@/lib/types";
import { ShelfPage } from "./shelf";

it("skips grid work on parent refreshes but applies late badges, navigation and playback-end reloads", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const item: ShelfItem = {
    work: { id: 7, bgm_id: null, name: "First", name_cn: "", air_date: null, platform: "TV", eps: 12, image_url: "", shelf: "watching" },
    mapping_status: "uncertain",
    files: 1,
    watched: 0,
    rating: null,
    pending_plan: true,
  };
  const go = vi.fn();
  vi.spyOn(nav, "useNav").mockReturnValue({ route: { page: "shelf" }, go, back: vi.fn() });
  const title = vi.spyOn(format, "workTitle");
  const items = Array.from({ length: 50 }, (_, i) => ({
    ...item,
    work: { ...item.work, id: 7 + i, name: i === 0 ? "First" : `Work ${i + 1}` },
  }));
  const shelf = vi.spyOn(api, "shelf").mockResolvedValueOnce(items).mockResolvedValue([{ ...item, watched: 1 }]);
  let loadMedia!: (media: Record<string, ShelfMedia>) => void;
  const media = new Promise<Record<string, ShelfMedia>>((resolve) => (loadMedia = resolve));
  vi.spyOn(api, "shelfMedia").mockReturnValueOnce(media).mockResolvedValue({});

  const box = document.body.appendChild(document.createElement("div"));
  const root = createRoot(box);
  // App keeps the same key during mini-player updates and increments it on playback-ended.
  const render = (tick: number) => act(async () => root.render(<ShelfPage key={tick} />));
  try {
    await render(0);
    expect(box.textContent).toContain("First");
    const buttons = box.querySelectorAll<HTMLButtonElement>("li button");
    expect(buttons).toHaveLength(items.length);
    const button = buttons[0];
    button.focus();
    expect(button.getAttribute("aria-label")).toBe("First 還沒評分 0/12 集 本機 1 對照待確認 待確認寫入");
    expect(title).toHaveBeenCalled();
    title.mockClear();
    await render(0);
    expect(title).not.toHaveBeenCalled();

    await act(async () => loadMedia({ 7: { cached: 2, bt: 3, danmaku: 4 } }));
    expect(document.activeElement).toBe(button);
    expect(button.title).toBe("本機 1 · 快取 2 · BT 1 · 彈幕 4");
    expect(button.getAttribute("aria-label")).toBe("First 還沒評分 0/12 集 本機 1 快取 2 BT 1 彈幕 4 對照待確認 待確認寫入");
    await act(async () => button.click());
    expect(go).toHaveBeenCalledWith({ page: "work", workId: 7 });

    await render(1);
    expect(shelf).toHaveBeenCalledTimes(2);
    expect(box.textContent).toContain("1/12 集");
    expect(box.querySelector("li button")!.getAttribute("title")).toBe("本機 1");
  } finally {
    await act(async () => root.unmount());
    box.remove();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});

it("after a retry the first try's late answers no longer count", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const work = { id: 7, bgm_id: null, name: "First", name_cn: "", air_date: null, platform: "TV", eps: 12, image_url: "", shelf: "watching" as const };
  vi.spyOn(nav, "useNav").mockReturnValue({ route: { page: "shelf" }, go: vi.fn(), back: vi.fn() });
  vi.spyOn(api, "shelf").mockRejectedValueOnce("offline").mockResolvedValue([{ work, mapping_status: null, files: 0, watched: 0, rating: 8, pending_plan: false }]);
  let late!: (media: Record<string, ShelfMedia>) => void;
  vi.spyOn(api, "shelfMedia")
    .mockReturnValueOnce(new Promise((resolve) => (late = resolve)))
    .mockResolvedValue({ 7: { cached: 2, bt: 2, danmaku: 0 } });
  vi.spyOn(api, "statsDashboard").mockRejectedValue("none");
  const box = document.body.appendChild(document.createElement("div"));
  const root = createRoot(box);
  try {
    await act(async () => root.render(<ShelfPage />));
    await act(async () => box.querySelector("button")!.click());
    const label = () => box.querySelector("li button")!.getAttribute("aria-label");
    expect(label()).toBe("First 評分 8 分 0/12 集 快取 2");
    await act(async () => late({ 7: { cached: 1, bt: 1, danmaku: 0 } }));
    expect(label()).toBe("First 評分 8 分 0/12 集 快取 2");
  } finally {
    await act(async () => root.unmount());
    box.remove();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
