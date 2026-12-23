import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { SourcesPanel } from "@/components/sources-panel";
import { cand, list } from "@/lib/media-fixtures";
import type { SourceList } from "@/lib/media-types";

const noop = () => undefined;
const render = (l: SourceList, btEnabled: boolean, locked = false) =>
  renderToString(<SourcesPanel list={l} btEnabled={btEnabled} locked={locked} onPlay={noop} onRefresh={noop} />).replaceAll("<!-- -->", "");

/** opening tags of every play button */
const playButtons = (html: string) => html.split("<button").filter((b) => b.includes("播放</button>") || b.includes("播放<"));

describe("SourcesPanel", () => {
  it("lists the parsed fields and nothing plays while BT is off", () => {
    const html = render(list([cand()]), false);
    expect(html).toContain("LoliHouse");
    expect(html).toContain("第 05 集");
    expect(html).toContain("1080p");
    expect(html).toContain("簡中／繁中（內封）");
    expect(html).toContain("BT 沒有開啟");
    expect(html).toContain("自動選源：關（手動選）");
    const buttons = playButtons(html);
    expect(buttons.length).toBe(1);
    expect(buttons[0]).toContain('disabled=""');
    expect(buttons[0]).toContain("到「設定 → BT 與選源」打開");
  });

  it("with BT on the owner can press play", () => {
    const buttons = playButtons(render(list([cand()]), true));
    expect(buttons[0]).not.toContain('disabled=""');
  });

  it("similar names are listed apart, never merged", () => {
    const html = render(list([cand(), cand({ same_work: false, this_episode: false, notes: ["片名和這部作品的名稱不完全相同：不合併，也不會自動選"] })]), true);
    expect(html).toContain("名稱不同的作品（不會合併，也不會自動選）（1）");
    expect(html).toContain("這一集（1）");
  });

  it("marks the release automatic choice would take, only when it is on", () => {
    expect(render(list([cand()], { auto_enabled: true, auto_pick: 0 }), true)).toContain("自動選源會選這個");
    expect(render(list([cand()], { auto_enabled: false, auto_pick: null }), true)).not.toContain("自動選源會選這個");
  });

  it("says when a site failed and when nothing was found", () => {
    const html = render(list([], { notes: [{ site: "站A", query: "A", found: 0, skipped: 0, error: "HTTP 503" }] }), true);
    expect(html).toContain("站A 搜尋「A」失敗：HTTP 503");
    expect(html).not.toContain("還沒有加來源");
    expect(html).toContain("沒有找到這一集的單集發佈");
  });

  it("says to add a feed when there is none, and how many results it may not use", () => {
    expect(render(list([], { notes: [] }), true)).toContain("還沒有加來源");
    expect(render(list([], { notes: [{ site: "站A", query: "A", found: 1, skipped: 2, error: null }] }), true)).toContain("有 2 個結果沒列出");
  });
});
