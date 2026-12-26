// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { api } from "@/lib/api";
import * as media from "@/lib/media";
import { cand, list } from "@/lib/media-fixtures";
import type { PlayStarted, SourceList, WorkMedia } from "@/lib/media-types";
import { setRemoteSending } from "@/lib/sending";
import * as identity from "@/lib/theater-identity";
import { WorkPage } from "./work";

it("skips unrelated episode controls during searches and keeps late results and actions on the right row", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.spyOn(identity, "useTheaterGen").mockReturnValue(null);
  const episodes = [3, 4, 5].map((ep) => ({
    ep, watched: false,
    files: [{ id: ep + 10, folder_id: 1, path: `${ep}.mkv`, size: 1, episode: ep, position_sec: null, duration_sec: null, percent: null }],
  }));
  vi.spyOn(api, "workDetail").mockResolvedValue({
    work: { id: 7, bgm_id: null, name: "Show", name_cn: "", air_date: null, platform: "TV", eps: 5, image_url: "", shelf: "watching" },
    episodes, folders: [], mapping: null, plans: [], other_files: [], rating: null,
  });
  let loadMedia!: (m: WorkMedia) => void;
  vi.spyOn(api, "workMedia").mockReturnValue(new Promise((resolve) => (loadMedia = resolve)));
  const badges = vi.spyOn(media, "episodeSources");
  let finishFirst!: (s: SourceList) => void;
  const candidate = cand();
  const find = vi.spyOn(api, "findSources")
    .mockReturnValueOnce(new Promise((resolve) => (finishFirst = resolve)))
    .mockRejectedValueOnce(new Error("Disconnected"))
    .mockResolvedValue(list([candidate]));
  const started: PlayStarted = { file_id: 1, item_id: 2, resume_from: null, source: "bt", file_name: "5.mkv", already: false, raised: false };
  const play = vi.spyOn(api, "btPlay").mockResolvedValue(started);
  const local = { ...started, file_id: 14, source: "file" as const, file_name: "4.mkv" };
  const playFile = vi.spyOn(api, "playFile").mockResolvedValue(local);
  const box = document.body.appendChild(document.createElement("div"));
  const root = createRoot(box);
  const change = vi.fn();
  const render = (onPlayStarted: (r: PlayStarted) => void) =>
    act(async () => root.render(<WorkPage workId={7} liveWrite={false} onChange={change} onPlayStarted={onPlayStarted} />));
  try {
    await render(vi.fn());
    const buttons = [...box.querySelectorAll("button")].filter((b) => b.textContent.includes("找來源"));
    expect(buttons).toHaveLength(3);
    const [, first, next] = buttons;
    badges.mockClear();
    first.focus();
    await act(async () => first.click());
    expect(document.activeElement).toBe(first);
    expect(first.closest("li")!.textContent).toContain("搜尋你加的來源中");
    expect(badges.mock.calls.map(([files]) => files[0].episode)).toEqual([4]);

    await act(async () => next.click());
    expect(first.textContent).toContain("找來源");
    expect(next.closest("li")!.textContent).toContain("Disconnected");
    await act(async () => next.click());
    await act(async () => next.click());
    expect(find.mock.calls).toEqual([[7, 4, false], [7, 5, false], [7, 5, false]]);
    await act(async () => finishFirst(list([], { episode: 4 })));
    expect(next.closest("li")!.textContent).toContain(candidate.release.title);

    const sourcePlay = next.closest("li")!.querySelector<HTMLButtonElement>(":scope ul button")!;
    const localPlay = first.closest("li")!.querySelector<HTMLButtonElement>('button[title="4.mkv"]')!;
    expect(sourcePlay.disabled).toBe(true);
    await act(async () => loadMedia({ episodes: {}, bt_enabled: true, danmaku_source: { state: "not_configured", reason: "off" } }));
    expect(first.closest("li")!.textContent).toContain("彈幕未啟用");
    expect(sourcePlay.disabled).toBe(false);
    await act(async () => setRemoteSending(true));
    expect(localPlay.disabled).toBe(true);
    expect(sourcePlay.disabled).toBe(true);
    expect(next.disabled).toBe(false);
    await act(async () => setRemoteSending(false));
    const onPlay = vi.fn();
    await render(onPlay);
    await act(async () => localPlay.click());
    expect(playFile).toHaveBeenCalledWith(14);
    expect(onPlay).toHaveBeenCalledWith(local);
    await act(async () => sourcePlay.click());
    expect(play).toHaveBeenCalledWith(7, 5, candidate.release);
    expect(onPlay).toHaveBeenCalledWith(started);
  } finally {
    await act(async () => root.unmount());
    box.remove();
    setRemoteSending(false);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
