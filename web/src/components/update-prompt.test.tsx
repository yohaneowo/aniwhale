import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { UpdateCard } from "@/components/update-card";
import { UpdatePromptBody } from "@/components/update-prompt";
import { downloadText, promptNote, shouldPrompt, updateSummary, type UpdateStatus } from "@/lib/update";

const status = (over: Partial<UpdateStatus> = {}): UpdateStatus => ({
  current: "0.1.0",
  configured: true,
  auto: true,
  checking: false,
  available: { version: "0.1.1", notes: "修正播放進度\n新增自動更新", date: "2026-11-29T00:00:00Z" },
  downloading: null,
  downloaded: false,
  error: null,
  waiting: null,
  ...over,
});
const html = (s: UpdateStatus, busy = false, msg: string | null = null) => renderToString(<UpdatePromptBody s={s} busy={busy} msg={msg} />).replaceAll("<!-- -->", "");

describe("update prompt", () => {
  it("shows the new version and its notes", () => {
    const h = html(status());
    expect(h).toContain("新版本 <strong>0.1.1</strong>（目前 0.1.0）");
    expect(h).toContain("修正播放進度\n新增自動更新");
  });

  it("opens for a newer version until 稍後 for that version", () => {
    expect(shouldPrompt(status(), null)).toBe(true);
    expect(shouldPrompt(status(), "0.1.1")).toBe(false);
    expect(shouldPrompt(status({ available: { version: "0.1.2", notes: null, date: null } }), "0.1.1")).toBe(true);
    expect(shouldPrompt(status({ available: null }), null)).toBe(false);
    expect(shouldPrompt(null, null)).toBe(false);
  });

  it("says when the update goes in, and why it waits", () => {
    expect(promptNote(status({ auto: true, downloaded: true }))).toContain("關閉 app 時會自動安裝");
    expect(promptNote(status({ auto: false }))).toContain("按「立即更新」會下載並安裝");
    expect(promptNote(status({ downloading: [5 * 1024 * 1024, 10 * 1024 * 1024] }))).toBe("下載中 50%（5.0 MB / 10.0 MB）");
    expect(html(status({ waiting: "正在播放：播放結束（關掉 mpv）才能安裝更新" }))).toContain("正在播放：播放結束");
    expect(html(status(), true)).toContain("正在下載並安裝更新");
  });

  it("without a newer version shows nothing", () => {
    expect(html(status({ available: null }))).toBe("");
  });
});

describe("設定 → 更新", () => {
  it("shows the switch and the state", () => {
    const h = renderToString(<UpdateCard s={status({ downloaded: true })} locked={false} onAuto={() => undefined} onCheck={() => undefined} />).replaceAll("<!-- -->", "");
    const auto = h.match(/<[^>]*role="switch"[^>]*>/)?.[0];
    expect(auto).toContain('aria-label="自動更新"');
    expect(auto).toContain('aria-checked="true"');
    expect(h).toContain("新版本 0.1.1 已下載好，關閉 app 時會自動安裝");
    expect(updateSummary(status({ available: null }))).toBe("已經是最新版本");
    expect(updateSummary(status({ configured: false }))).toContain("沒有設定更新網址");
    expect(updateSummary(status({ available: null, error: "檢查更新失敗：x" }))).toBe("檢查更新失敗：x");
    expect(downloadText([1024 * 1024, null])).toBe("下載中 1.0 MB");
  });
});
