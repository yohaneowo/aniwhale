import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MediaCards } from "@/components/media-card";
import type { MediaSettings } from "@/lib/media-types";
import { cacheState, CacheList } from "@/pages/cache";
import { shelfMediaLabels } from "@/components/work-card";

const settings = (over: Partial<MediaSettings> = {}): MediaSettings => ({
  bt_enabled: false,
  auto_source: false,
  source_feeds: [],
  danmaku_enabled: true,
  danmaku_source: { state: "not_configured", reason: "彈幕未啟用（沒有裝置 token：到 設定 → 彈幕 貼上網站發的裝置 token）" },
  device_token: null,
  site_base: "https://yohaneowo.com",
  scoring: "{}",
  scoring_is_default: true,
  danmaku_style: { font: "Microsoft YaHei", font_size: 48, opacity: 0.8, scroll_secs: 8, fixed_secs: 4, area: 0.75, outline: 1.5 },
  cache_dir: "C:\\data\\bt-cache",
  cache_bytes: 0,
  upload_limit_bps: 102400,
  bt_running: false,
  ...over,
});
const noop = () => undefined;
const render = (s: MediaSettings) =>
  renderToString(<MediaCards s={s} locked={false} onFlag={noop} onAddFeed={async () => true} onRemoveFeed={noop} onSaveScoring={noop} onSaveStyle={noop} onSaveSite={noop} onRemoveToken={noop} />);

/** the opening tag of the switch with this name */
const toggle = (html: string, name: string) => html.match(/<[^>]*role="switch"[^>]*>/g)?.find((b) => b.includes(`aria-label="${name}"`)) ?? "";

describe("media settings", () => {
  it("BT and automatic choice are off by default and say what turning BT on does", () => {
    const html = render(settings());
    expect(toggle(html, "使用 BT")).toContain('aria-checked="false"');
    expect(toggle(html, "自動選源")).toContain('aria-checked="false"');
    expect(html).toContain("上傳上限 <!-- -->100 KB<!-- -->/s");
    expect(html).toContain("播完（關掉播放器）就停止做種");
  });

  it("turning BT off says it stops everything", () => {
    const html = render(settings({ bt_enabled: true }));
    expect(toggle(html, "使用 BT")).toContain('aria-checked="true"');
    expect(html).toContain("關閉會立刻停止所有下載和連線");
  });

  it("danmaku without a device token: 彈幕未啟用, the rest still works", () => {
    const html = render(settings());
    expect(html).toContain("彈幕未啟用（沒有裝置 token");
    expect(html).toContain("沒有裝置 token（https://yohaneowo.com 還沒有 token）");
    expect(html).toContain('type="password"');
    expect(html).not.toContain("彈彈play");
    expect(render(settings({ danmaku_source: { state: "ready", name: "網站的彈幕代理" } }))).toContain("來源：網站的彈幕代理");
  });

  it("a saved token is shown by its first characters only", () => {
    const html = render(settings({ device_token: "ydt_0123", danmaku_source: { state: "ready", name: "網站的彈幕代理" } }));
    expect(html).toContain("ydt_0123…（綁在 https://yohaneowo.com，已存在 Windows 認證管理員）");
    expect(html).toContain("只會送到 https://yohaneowo.com");
    expect(html).toContain("移除 token");
  });

  it("a local test server (http) asks for a test token kept apart, never the website's (fix 4, R3-10)", () => {
    const html = render(settings({ site_base: "http://127.0.0.1:3000" }));
    expect(html).toContain("只用另外存的測試用 token（ydtest_ 開頭）");
    expect(html).toContain("網站發的 ydt_ token 不會用 http 送出");
    expect(html).toContain('placeholder="ydtest_…"');
    expect(render(settings())).toContain('placeholder="ydt_…"');
  });

  // 2026-11-29: the token went to the website saved before, not to the dev site
  // typed next to it (儲存 token pressed without 儲存網址)
  it("one 儲存 saves the site and its token together; no separate save for the token or the site", () => {
    const html = render(settings({ site_base: "https://dev.example.test" }));
    const buttons = (html.match(/<button[^>]*>[^<]*<\/button>/g) ?? []).map((b) => b.replace(/<[^>]+>/g, ""));
    expect(buttons).not.toContain("儲存 token");
    expect(buttons).not.toContain("儲存網址");
    expect(buttons.filter((b) => b === "儲存")).toHaveLength(1);
    const save = html.indexOf(">儲存</button>");
    expect(html.indexOf('value="https://dev.example.test"')).toBeGreaterThan(-1);
    expect(html.indexOf('value="https://dev.example.test"')).toBeLessThan(save);
    expect(html.indexOf('type="password"')).toBeGreaterThanOrEqual(0);
    expect(html.indexOf('type="password"')).toBeLessThan(save);
    expect(html).toContain("網址和 token 一起存：貼上的 token 會綁在上面這個網址");
  });

  it("says which site the token is bound to", () => {
    const dev = render(settings({ site_base: "https://dev.example.test", device_token: "ydt_0123", danmaku_source: { state: "ready", name: "網站的彈幕代理" } }));
    expect(dev).toContain("ydt_0123…（綁在 https://dev.example.test，已存在 Windows 認證管理員）");
    expect(dev).toContain("只會送到 https://dev.example.test");
    const none = render(settings({ site_base: "https://dev.example.test" }));
    expect(none).toContain("沒有裝置 token（https://dev.example.test 還沒有 token）");
  });
});

describe("cache page", () => {
  const row = (over = {}, item = {}) => ({
    item: {
      id: 1, work_id: 1, episode: 3, site: "站A", title: "t", source_url: "magnet:?", info_hash: null, file_index: 0, file_name: "a.mkv",
      file_len: 1000, dir: "C:\\c\\x", state: "stopped" as const, have_bytes: 250, uploaded_bytes: 0, error: null, media_key: null,
      position_sec: null, duration_sec: null, percent: null, added_at: "", updated_at: "", ...item,
    },
    work_name: "A",
    bytes: 1000,
    running: false,
    finished: false,
    ...over,
  });
  it("labels", () => {
    expect(cacheState(row())).toBe("下載到 25%");
    expect(cacheState(row({}, { state: "complete", have_bytes: 1000 }))).toBe("找不到下載的檔案");
    expect(cacheState(row({ finished: true }))).toBe("已下載完");
    expect(cacheState(row({ finished: true, running: true }))).toBe("播放中");
    expect(cacheState(row({ running: true }))).toBe("播放中（BT 連線中）");
  });
  it("a playing item cannot be deleted", () => {
    const html = renderToString(<CacheList rows={[row({ running: true })]} locked={false} onPlay={noop} onDelete={noop} />);
    const del = html.slice(html.lastIndexOf("<button", html.indexOf("刪除")), html.indexOf("刪除"));
    expect(del).toContain('disabled=""');
  });
  it("while Trakt is written to, nothing in the cache can be played or deleted (fix 2, H08)", () => {
    const html = renderToString(<CacheList rows={[row({ finished: true })]} locked={true} onPlay={noop} onDelete={noop} />);
    const buttons = html.match(/<button[^>]*>/g) ?? [];
    expect(buttons.length).toBeGreaterThan(0);
    for (const b of buttons) expect(b).toContain('disabled=""');
  });
  it("while Trakt is written to, BT, danmaku and the token cannot be changed (fix 2, H08)", () => {
    const html = renderToString(
      <MediaCards s={settings({ device_token: "ydt_0123" })} locked={true} onFlag={noop} onAddFeed={async () => true} onRemoveFeed={noop} onSaveScoring={noop} onSaveStyle={noop} onSaveSite={noop} onRemoveToken={noop} />,
    );
    const buttons = html.match(/<button[^>]*>/g) ?? [];
    expect(buttons.length).toBeGreaterThan(4);
    for (const b of buttons) expect(b).toContain('disabled=""');
    for (const name of ["使用 BT", "自動選源", "顯示彈幕"]) expect(toggle(html, name)).toContain('aria-disabled="true"');
  });
  it("shelf badges", () => {
    expect(shelfMediaLabels(1, { cached: 2, bt: 3, danmaku: 4 })).toEqual(["本機 1", "快取 2", "BT 1", "彈幕 4"]);
    expect(shelfMediaLabels(0, undefined)).toEqual([]);
  });
});
