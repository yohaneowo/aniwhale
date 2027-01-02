import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { Advanced, SettingField, SettingGroup, SettingRow } from "@/components/setting-row";
import { SourceFeeds } from "@/components/source-feeds";
import { formatBytes } from "@/lib/media";
import type { DanmakuStyle, FeedKind, MediaSettings } from "@/lib/media-types";

type Flag = "bt_enabled" | "auto_source" | "danmaku_enabled";

/** The website (an empty base). */
const DEFAULT_SITE = "https://yohaneowo.com";

/** `section`: one of the two settings pages; both without it. */
export function MediaCards({
  section,
  s,
  locked,
  onFlag,
  onAddFeed,
  onRemoveFeed,
  onSaveScoring,
  onSaveStyle,
  onSaveSite,
  onRemoveToken,
}: {
  section?: "bt" | "danmaku";
  s: MediaSettings;
  locked: boolean;
  onFlag: (key: Flag, on: boolean) => void;
  /** true: saved (the form is emptied) */
  onAddFeed: (name: string, kind: FeedKind, url: string, key: string) => Promise<boolean>;
  onRemoveFeed: (id: string) => void;
  /** "" = back to the default table */
  onSaveScoring: (json: string) => void;
  onSaveStyle: (style: DanmakuStyle) => void;
  /** one 儲存: the base ("" = yohaneowo.com) and the token bound to it ("" = keep that site's) */
  onSaveSite: (base: string, token: string) => void;
  /** remove the token of the site saved now */
  onRemoveToken: () => void;
}) {
  const [scoring, setScoring] = useState(s.scoring);
  const [style, setStyle] = useState<DanmakuStyle>(s.danmaku_style);
  const [token, setToken] = useState("");
  const [base, setBase] = useState(s.site_base);
  useEffect(() => setBase(s.site_base), [s.site_base]);
  // fix 4 (R3-10): a local test server over plain http takes only a test token, kept apart
  const local = s.site_base.startsWith("http://");
  // the site 儲存 saves (and binds a pasted token to): what is typed now
  const target = base.trim().replace(/\/+$/, "") || DEFAULT_SITE;
  const baseChanged = target !== s.site_base;
  const typedLocal = target.startsWith("http://");
  useEffect(() => setScoring(s.scoring), [s.scoring]);
  const { font, font_size, opacity, scroll_secs, fixed_secs, area, outline } = s.danmaku_style;
  useEffect(() => {
    setStyle({ font, font_size, opacity, scroll_secs, fixed_secs, area, outline });
  }, [font, font_size, opacity, scroll_secs, fixed_secs, area, outline]);
  const configured = s.danmaku_source.state === "ready";
  const num = (k: keyof DanmakuStyle) => (e: React.ChangeEvent<HTMLInputElement>) => setStyle({ ...style, [k]: Number(e.target.value) });
  return (
    <>
      {section !== "danmaku" && (
        <>
          <SettingGroup
            title="BT"
            note={
              <>
                只有按下「播放」才會下載那一集。下載時上傳上限 {formatBytes(s.upload_limit_bps)}/s，播完（關掉播放器）就停止做種。
              </>
            }
          >
            <SettingRow label="使用 BT" note={s.bt_enabled ? "關閉會立刻停止所有下載和連線" : "關閉時只能播本機影片和下載完的快取"}>
              <Switch aria-label="使用 BT" checked={s.bt_enabled} disabled={locked} onCheckedChange={(on) => onFlag("bt_enabled", on)} />
            </SettingRow>
            <SettingRow label="快取" note={<span className="block truncate" title={s.cache_dir}>{s.cache_dir}</span>}>
              <span className="text-muted-foreground tabular-nums">{formatBytes(s.cache_bytes)}</span>
            </SettingRow>
          </SettingGroup>

          <SourceFeeds feeds={s.source_feeds} locked={locked} onAdd={onAddFeed} onRemove={onRemoveFeed} />

          <SettingGroup title="選源">
            <SettingRow label="自動選源" note="名稱完全相同、單集、看得出字幕語言，而且分數明顯最高時，標出建議的那一個。預設關閉。">
              <Switch aria-label="自動選源" checked={s.auto_source} disabled={locked} onCheckedChange={(on) => onFlag("auto_source", on)} />
            </SettingRow>
          </SettingGroup>
          <Advanced label="進階：評分表">
            <div className="flex flex-col gap-3">
              <label className="flex flex-col gap-1.5">
                評分表（JSON，{s.scoring_is_default ? "目前是預設值" : "已修改"}）
                <textarea
                  className="min-h-48 rounded-xl bg-input p-3 font-mono text-xs outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
                  value={scoring}
                  spellCheck={false}
                  disabled={locked}
                  onChange={(e) => setScoring(e.target.value)}
                />
              </label>
              <div className="flex gap-2">
                <Button variant="outline" size="sm" disabled={locked || scoring === s.scoring} onClick={() => onSaveScoring(scoring)}>
                  儲存評分表
                </Button>
                <Button variant="ghost" size="sm" disabled={locked || s.scoring_is_default} onClick={() => onSaveScoring("")}>
                  改回預設
                </Button>
              </div>
            </div>
          </Advanced>
        </>
      )}

      {section !== "bt" && (
        <>
          <SettingGroup title="彈幕" note="播放時用影片的檔名、大小和開頭 16 MB 的雜湊值找彈幕，影片本身不會上傳。">
            <SettingRow label="顯示彈幕" note={!configured && s.danmaku_source.state === "not_configured" ? s.danmaku_source.reason : `來源：${s.danmaku_source.state === "ready" ? s.danmaku_source.name : ""}`}>
              <Switch aria-label="顯示彈幕" checked={s.danmaku_enabled} disabled={locked} onCheckedChange={(on) => onFlag("danmaku_enabled", on)} />
            </SettingRow>
          </SettingGroup>

          <SettingGroup title="樣式" note="下次播放時生效。">
            {(
              [
                ["font_size", "字型大小", { min: 16, max: 120, step: 1 }],
                ["opacity", "不透明度", { min: 0.1, max: 1, step: 0.1 }],
                ["scroll_secs", "捲動秒數", { min: 3, max: 20, step: 1 }],
                ["area", "佔用畫面", { min: 0.1, max: 1, step: 0.05 }],
              ] as const
            ).map(([key, label, range]) => (
              <SettingRow key={key} label={label} note={`${range.min}–${range.max}`}>
                <Input className="w-24 text-right tabular-nums" type="number" aria-label={label} {...range} value={style[key]} onChange={num(key)} />
              </SettingRow>
            ))}
            <div className="flex justify-end py-3.5">
              <Button variant="outline" size="sm" disabled={locked} onClick={() => onSaveStyle(style)}>
                儲存樣式
              </Button>
            </div>
          </SettingGroup>

          <SettingGroup
            title="彈幕網站"
            note={
              local
                ? `本機測試伺服器（http）只用另外存的測試用 token（ydtest_ 開頭），只會送到 ${s.site_base}；網站發的 ydt_ token 不會用 http 送出。`
                : `每個網站各有自己的 token，只會送到 ${s.site_base}。本機測試的 http://127.0.0.1 要另外貼 ydtest_ 開頭的 token。`
            }
          >
            <SettingRow
              label={s.site_base}
              note={s.device_token ? `裝置 token ${s.device_token}…（綁在 ${s.site_base}，已存在 Windows 認證管理員）` : `沒有裝置 token（${s.site_base} 還沒有 token）`}
            >
              {s.device_token && (
                <Button variant="destructive" size="sm" disabled={locked} onClick={onRemoveToken}>
                  移除 token
                </Button>
              )}
            </SettingRow>
            <SettingField label="網站網址" note={`留空 = ${DEFAULT_SITE}`}>
              {(id) => <Input id={id} value={base} onChange={(e) => setBase(e.target.value)} />}
            </SettingField>
            <SettingField label={typedLocal ? "本機測試用的 token" : "裝置 token（在網站「設定 → 追番桌面軟體」取得）"}>
              {(id) => <Input id={id} type="password" autoComplete="off" value={token} onChange={(e) => setToken(e.target.value)} placeholder={typedLocal ? "ydtest_…" : "ydt_…"} />}
            </SettingField>
            <div className="flex flex-wrap items-center gap-3 py-3.5">
              <p className="min-w-48 flex-1 text-xs text-muted-foreground">
                {token.trim() !== ""
                  ? `按「儲存」：網址存成 ${target}，貼上的 token 綁在 ${target}。`
                  : baseChanged
                    ? `按「儲存」：網址改成 ${target}（沒貼 token：用 ${target} 之前存的 token，沒有的話要貼上）。`
                    : "網址和 token 一起存：貼上的 token 會綁在上面這個網址。"}
              </p>
              <Button
                variant="outline"
                size="sm"
                disabled={locked || (!baseChanged && token.trim() === "")}
                onClick={() => {
                  onSaveSite(base, token);
                  setToken("");
                }}
              >
                儲存
              </Button>
            </div>
          </SettingGroup>
        </>
      )}
    </>
  );
}
