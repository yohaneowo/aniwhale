// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { api } from "@/lib/api";
import * as episodesLib from "@/lib/episodes";
import { cand, list } from "@/lib/media-fixtures";
import type { PlayStarted, SourceList, WorkMedia } from "@/lib/media-types";
import { setRemoteSending } from "@/lib/sending";
import * as identity from "@/lib/theater-identity";
import { WorkPage } from "./work";

it("skips the episode tiles during searches and keeps late results and actions on the right episode", async () => {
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
  const badges = vi.spyOn(episodesLib, "playables");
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
    const tile = (ep: number) => box.querySelector<HTMLButtonElement>(`button[data-ep="${ep}"]`)!;
    const panel = () => box.querySelector<HTMLElement>('[data-slot="episode"]')!;
    const search = () => [...panel().querySelectorAll("button")].find((b) => b.textContent.includes("找來源") || b.textContent.includes("收起"))!;
    expect(box.querySelectorAll("button[data-ep]")).toHaveLength(3);
    expect([...box.querySelectorAll("button")].filter((b) => b.textContent.includes("找來源"))).toHaveLength(1);

    await act(async () => tile(4).click());
    expect(panel().textContent).toContain("第 4 集");
    const first = search();
    badges.mockClear();
    first.focus();
    await act(async () => first.click());
    expect(document.activeElement).toBe(first);
    expect(panel().textContent).toContain("搜尋你加的來源中");
    // the tiles are not worked out again: only the selected episode, and the next one for the big button
    expect(badges.mock.calls.map(([e]) => e.ep)).not.toContain(5);

    await act(async () => tile(5).click());
    expect(panel().textContent).not.toContain("搜尋你加的來源中");
    await act(async () => search().click());
    expect(panel().textContent).toContain("Disconnected");
    await act(async () => search().click());
    await act(async () => search().click());
    expect(find.mock.calls).toEqual([[7, 4, false], [7, 5, false], [7, 5, false]]);
    // episode 4's answer comes back late: episode 5 keeps its own
    await act(async () => finishFirst(list([], { episode: 4 })));
    expect(panel().textContent).toContain("第 5 集");
    expect(panel().textContent).toContain(candidate.release.title);

    const sourcePlay = () => panel().querySelector<HTMLButtonElement>("ul button")!;
    expect(sourcePlay().disabled).toBe(true);
    await act(async () => loadMedia({ episodes: {}, bt_enabled: true, danmaku_source: { state: "not_configured", reason: "off" } }));
    // without a danmaku source the panel does not nag about it
    expect(panel().textContent).not.toContain("彈幕");
    expect(sourcePlay().disabled).toBe(false);
    await act(async () => setRemoteSending(true));
    expect(panel().querySelector<HTMLButtonElement>('button[title="5.mkv"]')!.disabled).toBe(true);
    expect(sourcePlay().disabled).toBe(true);
    expect(search().disabled).toBe(false);
    await act(async () => setRemoteSending(false));
    const onPlay = vi.fn();
    await render(onPlay);
    await act(async () => sourcePlay().click());
    expect(play).toHaveBeenCalledWith(7, 5, candidate.release);
    expect(onPlay).toHaveBeenCalledWith(started);
    await act(async () => tile(4).click());
    await act(async () => panel().querySelector<HTMLButtonElement>('button[title="4.mkv"]')!.click());
    expect(playFile).toHaveBeenCalledWith(14);
    expect(onPlay).toHaveBeenCalledWith(local);
  } finally {
    await act(async () => root.unmount());
    box.remove();
    setRemoteSending(false);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});

it("a danmaku picked for one episode is not offered for the next", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.spyOn(identity, "useTheaterGen").mockReturnValue(null);
  vi.spyOn(api, "workDetail").mockResolvedValue({
    work: { id: 7, bgm_id: null, name: "Show", name_cn: "", air_date: null, platform: "TV", eps: 2, image_url: "", shelf: "watching" },
    episodes: [1, 2].map((ep) => ({ ep, watched: false, files: [] })), folders: [], mapping: null, plans: [], other_files: [], rating: null,
  });
  const danmaku = (ep: number) => ({
    bt: [],
    danmaku: { media_key: `k${ep}`, state: "confirm" as const, count: null, enabled: true, offset: 0, title: "", candidates: [{ episode_id: `c${ep}`, anime_title: "Show", episode_title: `${ep}`, shift: 0 }] },
  });
  vi.spyOn(api, "workMedia").mockResolvedValue({ episodes: { 1: danmaku(1), 2: danmaku(2) }, bt_enabled: true, danmaku_source: { state: "not_configured", reason: "off" } });
  const box = document.body.appendChild(document.createElement("div"));
  const root = createRoot(box);
  try {
    await act(async () => root.render(<WorkPage workId={7} liveWrite={false} onChange={vi.fn()} onPlayStarted={vi.fn()} />));
    const use = () => [...box.querySelectorAll("button")].find((b) => b.textContent === "用這個")!;
    const select = box.querySelector<HTMLSelectElement>('select[aria-label="彈幕候選"]')!;
    await act(async () => {
      select.value = "c1";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(use().disabled).toBe(false);
    await act(async () => box.querySelector<HTMLButtonElement>('button[data-ep="2"]')!.click());
    expect(use().disabled).toBe(true);
  } finally {
    await act(async () => root.unmount());
    box.remove();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
