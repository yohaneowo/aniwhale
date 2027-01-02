import { useState } from "react";
import { Advanced, SettingGroup, SettingRow } from "@/components/setting-row";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Segmented } from "@/components/ui/segmented";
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
    <>
      <SettingGroup title="搜尋來源" note="app 沒有內建任何來源，由你自己加。種子檔只會從來源自己的網站下載。請只加你有權使用的來源。">
        {feeds.length === 0 && <SettingRow label={<span className="text-muted-foreground">還沒有加</span>} />}
        {feeds.map((f) => (
          <SettingRow
            key={f.id}
            label={f.name}
            note={
              <span className="break-all">
                {KIND_LABEL[f.kind]}
                {f.has_key && " · 有 API key"} · {f.url}
              </span>
            }
          >
            <Button size="sm" variant="destructive" disabled={locked} aria-label={`移除來源 ${f.name}`} onClick={() => onRemove(f.id)}>
              移除
            </Button>
          </SettingRow>
        ))}
      </SettingGroup>
      <Advanced label="加入來源…" open={feeds.length === 0}>
      <form
        className="flex flex-col gap-4 rounded-2xl bg-card p-5"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <Segmented label="來源種類" value={kind} disabled={locked} items={(["rss", "torznab"] as const).map((k) => ({ value: k, label: KIND_LABEL[k] }))} onChange={setKind} />
        <label className="flex flex-col gap-1.5">
          名稱
          <Input value={name} maxLength={40} onChange={(e) => setName(e.target.value)} />
        </label>
        <label className="flex flex-col gap-1.5">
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
            ? "填搜尋 RSS，搜尋文字寫成 {query}，API key 寫成 {apikey}。"
            : "填 Jackett 或 Prowlarr 的 Torznab 網址，不帶 ? 後面的參數。"}
          網址會明文保存，不要把私人 key 或 token 貼在裡面。外部網站要用 https。
        </p>
        {needsKey && (
          <label className="flex flex-col gap-1.5">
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
      </Advanced>
    </>
  );
}
