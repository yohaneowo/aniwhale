import { useEffect, useState } from "react";
import { InfoIcon, MessageSquareTextIcon, MonitorPlayIcon, RefreshCcwDotIcon, RssIcon } from "lucide-react";
import { cn } from "cn";
import { Notice, PageHeader } from "@/components/page";
import { SettingField, SettingGroup, SettingRow } from "@/components/setting-row";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { TraktCard } from "@/components/trakt-card";
import { api, errorText } from "@/lib/api";
import { useSending } from "@/lib/sending";
import type { AppInfo, Settings, TraktStatus } from "@/lib/types";
import { MediaCards } from "@/components/media-card";
import type { MediaSettings } from "@/lib/media-types";
import { useUpdateStatus } from "@/components/update-prompt";
import { UpdateCard } from "@/components/update-card";

const PAGES = [
  { id: "trakt", label: "Trakt", icon: RefreshCcwDotIcon },
  { id: "bt", label: "BT 與選源", icon: RssIcon },
  { id: "danmaku", label: "彈幕", icon: MessageSquareTextIcon },
  { id: "player", label: "播放器", icon: MonitorPlayIcon },
  { id: "about", label: "更新與關於", icon: InfoIcon },
] as const;
type SettingsTab = (typeof PAGES)[number]["id"];

export function SettingsPage({ onChange }: { onChange: () => void }) {
  const [s, setS] = useState<Settings | null>(null);
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [trakt, setTrakt] = useState<TraktStatus | null>(null);
  const [mpv, setMpv] = useState("");
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [page, setPage] = useState<SettingsTab>("trakt");
  const [loggingIn, setLoggingIn] = useState(false);
  const [askLive, setAskLive] = useState(false);
  const [media, setMedia] = useState<MediaSettings | null>(null);
  // settings, the live switch and the login cannot change while Trakt is being written to
  const sending = useSending();
  const locked = busy || sending;
  const update = useUpdateStatus();

  const load = () => {
    api
      .settings()
      .then((v) => {
        setS(v);
        setMpv(v.mpv_path);
      })
      .catch((e) => setMsg(errorText(e)));
    api.appInfo().then(setInfo).catch(() => undefined);
    api.traktStatus(true).then(setTrakt).catch(() => undefined);
    api.mediaSettings().then(setMedia).catch(() => undefined);
  };
  useEffect(load, []);

  const run = async (f: () => Promise<unknown>, ok?: string) => {
    setBusy(true);
    setMsg(null);
    try {
      const r = await f();
      if (typeof r === "string") setMsg(r);
      else if (ok) setMsg(ok);
      return true;
    } catch (e) {
      setMsg(errorText(e));
      return false;
    } finally {
      setBusy(false);
      load();
      onChange();
    }
  };

  if (!s) {
    if (!msg) return <p className="text-muted-foreground">讀取中…</p>;
    return (
      <div role="alert" className="flex items-center gap-3 text-sm">
        讀不到設定：{msg}
        <Button variant="outline" size="sm" onClick={() => { setMsg(null); load(); }}>再試一次</Button>
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-8">
      <PageHeader title="設定" />
      <div className="flex items-start gap-10 max-[1180px]:flex-col max-[1180px]:gap-6">
        <nav aria-label="設定分類" className="sticky top-24 flex w-48 shrink-0 flex-col gap-0.5 max-[1180px]:static max-[1180px]:w-full max-[1180px]:flex-row max-[1180px]:flex-wrap">
          {PAGES.map((p) => (
            <button
              key={p.id}
              type="button"
              aria-current={page === p.id ? "page" : undefined}
              onClick={() => {
                setMsg(null);
                setPage(p.id);
              }}
              className={cn(
                "flex h-9 items-center gap-3 rounded-sm text-left text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/60 max-[1180px]:mr-6",
                page === p.id && "font-medium text-foreground",
              )}
            >
              <p.icon aria-hidden="true" className="size-4 shrink-0" />
              {p.label}
            </button>
          ))}
        </nav>
        <div className="flex w-full max-w-[760px] min-w-0 flex-col gap-8">
          {msg && <Notice>{msg}</Notice>}

          {page === "trakt" && (
            <>
          <TraktCard
            settings={s}
            status={trakt}
            locked={locked}
            loggingIn={loggingIn}
            onLogin={() => {
              setLoggingIn(true);
              // a cancelled login ends with 「已取消登入」, shown as the message
              run(() => api.traktLogin(), "登入成功").finally(() => setLoggingIn(false));
            }}
            onCancelLogin={() =>
              api
                .traktLoginCancel()
                .catch((e) => setMsg(errorText(e)))
                .finally(load)
            }
            onReopen={() => api.traktLoginReopen().catch((e) => setMsg(errorText(e)))}
            onLogout={() => run(() => api.traktLogout(), "已登出")}
            onSave={(clientId, redirect) =>
              run(async () => {
                await api.setSetting("trakt_client_id", clientId);
                await api.setSetting("trakt_redirect_uri", redirect);
              }, clientId.trim() || redirect.trim() ? "已儲存" : "已改回內建的 Trakt app")
            }
          />

              <SettingGroup title="寫入 Trakt" note="每一筆寫入都要你先看過差異、按確認。送出期間整個 app 會鎖住，可以隨時按「中止送出」。">
                <SettingRow label="真的寫入 Trakt" tone={s.live_write ? "danger" : undefined} note={s.live_write ? "實寫已開啟：按確認就會寫進 Trakt" : "實寫關閉：按確認只會試跑，不會送出"}>
                  <Switch danger aria-label="真的寫入 Trakt" checked={s.live_write} disabled={locked} onCheckedChange={(on) => (on ? setAskLive(true) : void run(() => api.setLiveWrite(false), "已關閉實寫"))} />
                </SettingRow>
                <SettingRow label="同時寫整部評分" note={s.show_rating_write ? "季評分在 Trakt 讀回確認後，把整部評分設成各季平均" : "只寫季評分；整部評分的建議值會列在差異裡，由你到 Trakt 網站設定"}>
                  <Switch
                    aria-label="同時寫整部評分"
                    checked={s.show_rating_write}
                    disabled={locked}
                    onCheckedChange={(on) => void run(() => api.setShowRatingWrite(on), on ? "整部評分改成由 app 寫" : "整部評分改回不寫")}
                  />
                </SettingRow>
              </SettingGroup>

              <SettingGroup title="作品對照">
                <SettingRow label="對照表" note={info?.tables_loaded ? "已載入，用來找 Trakt 上的候選作品" : "還沒下載；下載後配對會更準"}>
                  <Button variant="outline" size="sm" disabled={locked} onClick={() => run(() => api.refreshTables(), "對照表已更新")}>
                    {info?.tables_loaded ? "更新" : "下載"}
                  </Button>
                </SettingRow>
              </SettingGroup>
            </>
          )}

          {media && (page === "bt" || page === "danmaku") && (
            <MediaCards
              section={page}
              s={media}
              locked={locked}
              onFlag={(key, on) =>
                run(
                  () => api.setMediaFlag(key, on),
                  key === "bt_enabled" ? (on ? "BT 已開啟（只有按播放才會下載）" : "BT 已關閉：所有下載和連線已停止") : "已儲存",
                )
              }
              onAddFeed={(name, kind, url, key) => run(() => api.addSourceFeed(name, kind, url, key), "來源已加入")}
              onRemoveFeed={(id) => run(() => api.removeSourceFeed(id), "來源已移除（它的 API key 也刪了）")}
              onSaveScoring={(json) => run(() => api.setScoring(json), json ? "評分表已儲存" : "評分表已改回預設")}
              onSaveStyle={(style) => run(() => api.setDanmakuStyle(style), "彈幕樣式已儲存")}
              onSaveSite={(b, t) => run(() => api.saveDanmakuSite(b, t), t.trim() ? "網站網址和裝置 token 已儲存（token 綁在這個網址，存在 Windows 認證管理員）" : "網站網址已儲存")}
              onRemoveToken={() => run(() => api.removeDeviceToken(), "裝置 token 已移除")}
            />
          )}

          {page === "player" && (
            <SettingGroup title="播放器" note="留空會自動尋找。影片預設在 app 內播放，無法嵌入時會開獨立視窗。">
              <SettingField label="mpv.exe 位置" note={info?.mpv_path ? `會用：${info.mpv_path}` : "找不到 mpv"}>
                {(id) => <Input id={id} value={mpv} onChange={(e) => setMpv(e.target.value)} placeholder="C:\\Program Files\\mpv\\mpv.exe" />}
              </SettingField>
              <div className="flex justify-end py-3.5">
                <Button variant="outline" size="sm" disabled={locked || mpv === s.mpv_path} onClick={() => run(() => api.setSetting("mpv_path", mpv), "已儲存")}>
                  儲存
                </Button>
              </div>
            </SettingGroup>
          )}

          {page === "about" && update.s && (
            <UpdateCard
              s={update.s}
              locked={locked}
              onAuto={(on) => run(() => api.setAutoUpdate(on), on ? "自動更新已開啟" : "自動更新已關閉").finally(update.refresh)}
              onCheck={() =>
                run(async () => {
                  const a = await api.updateCheck();
                  return a ? `有新版本 ${a.version}` : "已經是最新版本";
                }).finally(update.refresh)
              }
            />
          )}

          <p className={cn("px-1 text-xs break-all text-muted-foreground", page !== "about" && "hidden")}>
            資料位置：{info?.data_dir} · 版本 {info?.version}
          </p>
        </div>
      </div>

      <Dialog open={askLive} onOpenChange={setAskLive}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>開啟 Trakt 實寫？</DialogTitle>
            <DialogDescription>
              開啟後，你在「待確認寫入」按確認的差異會真的寫進 Trakt。Trakt 的觀看紀錄只能到網頁上手動刪，請先用試跑看過幾次差異再開。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setAskLive(false)}>
              先不要
            </Button>
            <Button
              variant="destructive"
              onClick={() => {
                setAskLive(false);
                run(() => api.setLiveWrite(true), "已開啟實寫");
              }}
            >
              我了解，開啟
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
