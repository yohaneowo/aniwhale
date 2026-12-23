import { useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { FeedKind, SourceFeed } from "@/lib/media-types";

const KIND_LABEL: Record<FeedKind, string> = { rss: "RSS", torznab: "Torznab" };

/**
 * 設定 → BT 與選源 → 搜尋來源. The app comes with no source: the user adds the search feeds they may
 * use. A key is typed here once, kept in Windows Credential Manager and never shown again.
 */
export function SourceFeeds({
  feeds,
  locked,
  onAdd,
  onRemove,
}: {
  feeds: SourceFeed[];
  locked: boolean;
  /** true: saved */
  onAdd: (name: string, kind: FeedKind, url: string, key: string) => Promise<boolean>;
  onRemove: (id: string) => void;
}) {
  const [name, setName] = useState("");
  const [kind, setKind] = useState<FeedKind>("rss");
  const [url, setUrl] = useState("");
  const [key, setKey] = useState("");
  const needsKey = kind === "torznab" || url.includes("{apikey}");
  const add = async () => {
    if (!(await onAdd(name, kind, url, needsKey ? key : ""))) return;
    setName("");
    setUrl("");
    setKey("");
  };
  return (
    <div className="flex flex-col gap-2">
      <p>
        搜尋來源：<strong>{feeds.length === 0 ? "還沒有加" : `${feeds.length} 個`}</strong>
      </p>
      <p className="text-muted-foreground">
        app 沒有內建任何來源，要搜尋哪些網站由你自己加。種子檔只會從來源自己的網站下載。請只加你有權使用的來源。
      </p>
      {feeds.length > 0 && (
        <ul className="flex flex-col divide-y rounded-lg border">
          {feeds.map((f) => (
            <li key={f.id} className="flex flex-wrap items-center gap-2 px-3 py-2">
              <span className="font-medium">{f.name}</span>
              <Badge variant="outline">{KIND_LABEL[f.kind]}</Badge>
              {f.has_key && <Badge variant="secondary">有 API key</Badge>}
              <span className="min-w-0 flex-1 break-all font-mono text-xs text-muted-foreground">{f.url}</span>
              <Button size="xs" variant="outline" disabled={locked} aria-label={`移除來源 ${f.name}`} onClick={() => onRemove(f.id)}>
                移除
              </Button>
            </li>
          ))}
        </ul>
      )}
      <form
        className="flex flex-col gap-2 rounded-lg border p-3"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <div className="flex gap-2" role="group" aria-label="來源種類">
          {(["rss", "torznab"] as const).map((k) => (
            <Button key={k} type="button" size="sm" variant={kind === k ? "default" : "outline"} aria-pressed={kind === k} disabled={locked} onClick={() => setKind(k)}>
              {KIND_LABEL[k]}
            </Button>
          ))}
        </div>
        <label className="flex flex-col gap-1">
          名稱
          <Input value={name} maxLength={40} onChange={(e) => setName(e.target.value)} />
        </label>
        <label className="flex flex-col gap-1">
          網址
          <Input
            value={url}
            spellCheck={false}
            onChange={(e) => setUrl(e.target.value)}
            placeholder={kind === "rss" ? "https://example.com/rss?q={query}" : "http://127.0.0.1:9117/api/v2.0/indexers/…/results/torznab"}
          />
        </label>
        <p className="text-xs text-muted-foreground">
          {kind === "rss"
            ? "填網站的搜尋 RSS，把搜尋文字的位置寫成 {query}。網址要帶 API key 時，把 key 的位置寫成 {apikey}。"
            : "填 Jackett 或 Prowlarr 給的 Torznab 網址，不要帶 ? 後面的參數。"}
          網址會存在資料庫並顯示在這裡，帶有私人 key 或 token 的網址不要整串貼上；app 會擋下看起來像 key 的部分，但不一定都認得出來。網址要是 https；這台電腦或家裡區域網路的位址可以用 http。
        </p>
        {needsKey && (
          <label className="flex flex-col gap-1">
            API key（存在 Windows 認證管理員，之後不會再顯示）
            <Input type="password" value={key} autoComplete="off" onChange={(e) => setKey(e.target.value)} />
          </label>
        )}
        <div>
          <Button type="submit" variant="outline" disabled={locked || !name.trim() || !url.trim()}>
            加入來源
          </Button>
        </div>
      </form>
    </div>
  );
}
