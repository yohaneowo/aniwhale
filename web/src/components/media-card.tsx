import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { SourceFeeds } from "@/components/source-feeds";
import { formatBytes } from "@/lib/media";
import type { DanmakuStyle, FeedKind, MediaSettings } from "@/lib/media-types";

type Flag = "bt_enabled" | "auto_source" | "danmaku_enabled";

/** The website (an empty base). */
const DEFAULT_SITE = "https://yohaneowo.com";

/** 設定 → BT 與選源, and 彈幕. */
export function MediaCards({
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
      <Card>
        <CardHeader>
          <CardTitle>BT 與選源</CardTitle>
          <CardDescription>
            BT 預設關閉。開啟後，只有你在作品頁的「找來源」按下某個發佈的「播放」才會下載那一集：邊下邊播，下載中上傳上限 {formatBytes(s.upload_limit_bps)}/s，播完（關掉 mpv）就停止做種，關閉 app 也會停。
          </CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          <p>
            BT：<strong className={s.bt_enabled ? "text-destructive" : undefined}>{s.bt_enabled ? "已開啟" : "關閉"}</strong>
            {s.bt_running && <span className="ml-2 text-muted-foreground">（現在有連線）</span>}
          </p>
          <div>
            <Button variant={s.bt_enabled ? "outline" : "default"} disabled={locked} onClick={() => onFlag("bt_enabled", !s.bt_enabled)}>
              {s.bt_enabled ? "關閉 BT（立刻停止所有下載和連線）" : "開啟 BT"}
            </Button>
          </div>
          <p className="text-muted-foreground">
            快取資料夾：<span className="font-mono">{s.cache_dir}</span>（{formatBytes(s.cache_bytes)}，到「快取」頁刪除）
          </p>
          <hr />
          <SourceFeeds feeds={s.source_feeds} locked={locked} onAdd={onAddFeed} onRemove={onRemoveFeed} />
          <hr />
          <p>
            自動選源：<strong>{s.auto_source ? "開" : "關（預設）"}</strong>
          </p>
          <p className="text-muted-foreground">
            關閉時作品頁只列出候選和解析出的欄位（字幕組、集數、解析度、字幕），由你手動選。盲選表填好、評分權重定下來之前建議保持關閉。開啟後也只會在「名稱完全相同、單集、字幕語言看得出來、分數明顯最高」時標出要自動選的那一個；名稱相近的作品一律不合併。
          </p>
          <div>
            <Button variant="outline" disabled={locked} onClick={() => onFlag("auto_source", !s.auto_source)}>
              {s.auto_source ? "關閉自動選源" : "開啟自動選源"}
            </Button>
          </div>
          <label className="flex flex-col gap-1">
            評分表（JSON，{s.scoring_is_default ? "目前是預設值" : "已修改"}）
            <textarea
              className="min-h-48 rounded-lg border bg-background p-2 font-mono text-xs"
              value={scoring}
              spellCheck={false}
              disabled={locked}
              onChange={(e) => setScoring(e.target.value)}
            />
          </label>
          <div className="flex gap-2">
            <Button variant="outline" disabled={locked || scoring === s.scoring} onClick={() => onSaveScoring(scoring)}>
              儲存評分表
            </Button>
            <Button variant="ghost" disabled={locked || s.scoring_is_default} onClick={() => onSaveScoring("")}>
              改回預設
            </Button>
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>彈幕</CardTitle>
          <CardDescription>
            播放時用影片的檔名、前 16MB 的 MD5 和檔案大小，透過網站的彈幕代理找這一集的彈幕（影片本身不會上傳；app 裡沒有任何彈幕來源的金鑰），轉成字幕交給 mpv 疊在畫面上。時間偏移和開關在播放時的上方列調整。
          </CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          <p>
            來源：<strong>{configured ? "網站的彈幕代理" : "彈幕未啟用"}</strong>
          </p>
          {!configured && s.danmaku_source.state === "not_configured" && <p className="text-muted-foreground">{s.danmaku_source.reason}。其他功能照常。</p>}
          <p>
            網站：<strong>{s.site_base}</strong>
          </p>
          <p>
            裝置 token：
            <strong>{s.device_token ? `${s.device_token}…（綁在 ${s.site_base}，已存在 Windows 認證管理員）` : `沒有（${s.site_base} 還沒有 token）`}</strong>
          </p>
          <p className="text-xs text-muted-foreground">
            {local
              ? `本機測試伺服器（http）只用另外存的測試用 token（ydtest_ 開頭），只會送到 ${s.site_base}；網站發的 ydt_ token 不會用 http 送出。`
              : `每個網站（網址的協定、主機、連接埠）各有自己的 token，只會送到 ${s.site_base}；本機測試的 http://127.0.0.1 要另外貼 ydtest_ 開頭的測試用 token。`}
          </p>
          <div className="flex flex-wrap items-end gap-2">
            <label className="flex flex-col gap-1">
              網站網址（留空 = {DEFAULT_SITE}）
              <Input className="w-96" value={base} onChange={(e) => setBase(e.target.value)} />
            </label>
            <label className="flex flex-col gap-1">
              {typedLocal ? "本機測試用的 token" : "網站「設定 → 追番桌面軟體」發的裝置 token"}
              <Input className="w-96" type="password" autoComplete="off" value={token} onChange={(e) => setToken(e.target.value)} placeholder={typedLocal ? "ydtest_…" : "ydt_…"} />
            </label>
            <Button
              variant="outline"
              disabled={locked || (!baseChanged && token.trim() === "")}
              onClick={() => {
                onSaveSite(base, token);
                setToken("");
              }}
            >
              儲存
            </Button>
            {s.device_token && (
              <Button variant="ghost" disabled={locked} onClick={onRemoveToken}>
                移除 token
              </Button>
            )}
          </div>
          <p className="text-xs text-muted-foreground">
            {token.trim() !== ""
              ? `按「儲存」：網址存成 ${target}，貼上的 token 綁在 ${target}。`
              : baseChanged
                ? `按「儲存」：網址改成 ${target}（沒貼 token：用 ${target} 之前存的 token，沒有的話要貼上）。`
                : "網址和 token 一起存：貼上的 token 會綁在上面這個網址。"}
          </p>
          <p>
            彈幕：<strong>{s.danmaku_enabled ? "顯示" : "關閉"}</strong>
          </p>
          <div>
            <Button variant="outline" disabled={locked} onClick={() => onFlag("danmaku_enabled", !s.danmaku_enabled)}>
              {s.danmaku_enabled ? "關閉彈幕" : "開啟彈幕"}
            </Button>
          </div>
          <div className="flex flex-wrap items-end gap-3">
            <label className="flex flex-col gap-1">
              字型大小
              <Input className="w-24" type="number" min={16} max={120} value={style.font_size} onChange={num("font_size")} />
            </label>
            <label className="flex flex-col gap-1">
              不透明度（0.1–1）
              <Input className="w-24" type="number" step={0.1} min={0.1} max={1} value={style.opacity} onChange={num("opacity")} />
            </label>
            <label className="flex flex-col gap-1">
              捲動秒數
              <Input className="w-24" type="number" min={3} max={20} value={style.scroll_secs} onChange={num("scroll_secs")} />
            </label>
            <label className="flex flex-col gap-1">
              佔用畫面（0.1–1）
              <Input className="w-24" type="number" step={0.05} min={0.1} max={1} value={style.area} onChange={num("area")} />
            </label>
            <Button variant="outline" disabled={locked} onClick={() => onSaveStyle(style)}>
              儲存樣式
            </Button>
          </div>
          <p className="text-xs text-muted-foreground">樣式下次播放時生效。</p>
        </CardContent>
      </Card>
    </>
  );
}
