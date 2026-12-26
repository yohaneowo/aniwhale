import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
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

export function SettingsPage({ onChange }: { onChange: () => void }) {
  const [s, setS] = useState<Settings | null>(null);
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [trakt, setTrakt] = useState<TraktStatus | null>(null);
  const [mpv, setMpv] = useState("");
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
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

  // true: it went through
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
    if (!msg) return <p className="text-sm text-muted-foreground">讀取中…</p>;
    return (
      <div role="alert" className="flex items-center gap-3 text-sm">
        讀不到設定：{msg}
        <Button variant="outline" size="sm" onClick={() => { setMsg(null); load(); }}>再試一次</Button>
      </div>
    );
  }
  return (
    <div className="flex max-w-3xl flex-col gap-4">
      <h1 className="text-xl font-semibold">設定</h1>
      {msg && (
        <p role="status" className="rounded-lg border px-3 py-2 text-sm">
          {msg}
        </p>
      )}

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

      <Card>
        <CardHeader>
          <CardTitle>寫入 Trakt</CardTitle>
          <CardDescription>
            不管開不開，每一筆寫入都要你先在「待確認寫入」看過差異、按確認。關閉時按確認只會試跑（記下內容，不送出）。送出期間整個 app 鎖住，要停止請按上方的「中止送出」。
          </CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          <p>
            目前：<strong className={s.live_write ? "text-destructive" : undefined}>{s.live_write ? "實寫已開啟" : "實寫關閉（只試跑）"}</strong>
          </p>
          <div>
            {s.live_write ? (
              <Button
                variant="outline"
                disabled={locked}
                onClick={() => run(() => api.setLiveWrite(false), "已關閉實寫")}
              >
                關閉實寫
              </Button>
            ) : (
              <Button variant="destructive" disabled={locked} onClick={() => setAskLive(true)}>
                開啟實寫…
              </Button>
            )}
          </div>
          <p className="pt-2">
            整部評分：
            <strong>{s.show_rating_write ? "app 也會寫（季評分在 Trakt 讀回確認後才送）" : "不寫（預設）"}</strong>
          </p>
          <p className="text-muted-foreground">
            {s.show_rating_write
              ? "季評分改了以後，整部評分設成各季平均；只有這次送出的季評分都在 Trakt 讀回確認了才送，否則這次不送。"
              : "只寫季評分。整部評分的建議值（各季平均）列在差異裡，標「需要你到 Trakt 網站自己設定」。"}
          </p>
          <div>
            <Button variant="outline" disabled={locked} onClick={() => run(() => api.setShowRatingWrite(!s.show_rating_write), s.show_rating_write ? "整部評分改回不寫" : "整部評分改成由 app 寫")}>
              {s.show_rating_write ? "改回不寫整部評分" : "讓 app 寫整部評分"}
            </Button>
          </div>
        </CardContent>
      </Card>

      {media && (
        <MediaCards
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

      <Card>
        <CardHeader>
          <CardTitle>播放器</CardTitle>
          <CardDescription>mpv 預設在 app 內播放，無法嵌入時會開啟獨立視窗。留空會自動找 PATH 與常見安裝位置。</CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          <label className="flex flex-col gap-1">
            mpv.exe 位置
            <Input value={mpv} onChange={(e) => setMpv(e.target.value)} placeholder="C:\\Program Files\\mpv\\mpv.exe" />
          </label>
          <div className="flex items-center gap-2">
            <Button variant="outline" disabled={locked} onClick={() => run(() => api.setSetting("mpv_path", mpv), "已儲存")}>
              儲存
            </Button>
            <span className="text-muted-foreground">{info?.mpv_path ? `會用：${info.mpv_path}` : "找不到 mpv"}</span>
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>對照表</CardTitle>
          <CardDescription>
            Fribb/anime-lists 與 bangumi-data 只當作品對照的「候選」，跟播出日期配對不一致就交給你確認。執行時下載，不放進程式。
          </CardDescription>
        </CardHeader>
        <CardContent className="flex items-center gap-2 text-sm">
          <Button variant="outline" disabled={locked} onClick={() => run(() => api.refreshTables(), "對照表已更新")}>
            下載／更新對照表
          </Button>
          <span className="text-muted-foreground">{info?.tables_loaded ? "已載入" : "還沒下載"}</span>
        </CardContent>
      </Card>

      {update.s && (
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

      <p className="text-xs text-muted-foreground">
        資料位置：{info?.data_dir} · 版本 {info?.version}
      </p>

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
