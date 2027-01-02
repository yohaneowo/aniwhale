import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Advanced, SettingField, SettingGroup, SettingRow } from "@/components/setting-row";
import { Input } from "@/components/ui/input";
import type { Settings, TraktStatus } from "@/lib/types";

/** The Trakt app in use: the owner's own Client ID if one is saved, else the built-in one. */
export function usesOwnTraktApp(s: Pick<Settings, "trakt_client_id">): boolean {
  return s.trakt_client_id.trim() !== "";
}

type Props = {
  settings: Settings;
  status: TraktStatus | null;
  locked: boolean;
  /** this page started a login that is waiting for the browser */
  loggingIn: boolean;
  onLogin: () => void;
  onCancelLogin: () => void;
  onReopen: () => void;
  onLogout: () => void;
  /** empty strings mean: back to the built-in Client ID / the default redirect */
  onSave: (clientId: string, redirect: string) => void;
};

/**
 * Trakt login. By default nothing to fill in: the app has its own Trakt API app
 * built in (owner decision 2026-11-27). 進階 lets the owner use their own
 * Client ID and redirect; empty fields mean the built-in ones.
 */
export function TraktCard({ settings: s, status, locked, loggingIn, onLogin, onCancelLogin, onReopen, onLogout, onSave }: Props) {
  const [clientId, setClientId] = useState(s.trakt_client_id);
  const [redirect, setRedirect] = useState(s.trakt_redirect_uri);
  useEffect(() => {
    setClientId(s.trakt_client_id);
    setRedirect(s.trakt_redirect_uri);
  }, [s.trakt_client_id, s.trakt_redirect_uri]);
  const own = usesOwnTraktApp(s);
  const customised = own || s.trakt_redirect_uri.trim() !== "";
  // waiting for the browser: cancel and reopen stay usable even though the rest is locked
  const waiting = loggingIn || status?.login_pending === true;

  return (
    <>
      <SettingGroup title="Trakt 帳號" note="透過瀏覽器登入，登入資料只存在 Windows 認證管理員。">
        <SettingRow
          label={status?.logged_in ? `已登入${status.username ? `：${status.username}` : ""}` : "還沒登入"}
          tone={status?.error ? "danger" : undefined}
          note={status?.error ?? (own ? "用你自己的 Client ID" : "用內建的 Client ID")}
        >
          {waiting ? (
            <>
              <Button variant="outline" size="sm" onClick={onReopen}>
                重新打開授權頁
              </Button>
              <Button variant="destructive" size="sm" onClick={onCancelLogin}>
                取消登入
              </Button>
            </>
          ) : status?.logged_in ? (
            <Button variant="outline" size="sm" disabled={locked} onClick={onLogout}>
              登出
            </Button>
          ) : (
            <Button size="sm" disabled={locked} onClick={onLogin}>
              登入 Trakt（會打開瀏覽器）
            </Button>
          )}
        </SettingRow>
        {waiting && (
          <p role="status" className="py-3.5 text-muted-foreground">
            等待你在瀏覽器按允許…不小心關掉了就按「重新打開授權頁」。
          </p>
        )}
      </SettingGroup>

      <Advanced label="進階：改用自己的 Trakt app" open={customised}>
        <SettingGroup title="自己的 Trakt app" note="換 Client ID 會登出。Redirect URI 要和那個 Trakt app 的設定一樣；不要填 client secret。">
          <SettingField label="Client ID">{(id) => <Input id={id} value={clientId} onChange={(e) => setClientId(e.target.value)} placeholder="留空＝用內建的 Client ID" />}</SettingField>
          <SettingField label="Redirect URI">{(id) => <Input id={id} value={redirect} onChange={(e) => setRedirect(e.target.value)} placeholder={`留空＝${s.trakt_default_redirect_uri}`} />}</SettingField>
          <div className="flex flex-wrap justify-end gap-2 py-3.5">
            {customised && (
              <Button variant="ghost" size="sm" disabled={locked} onClick={() => onSave("", "")}>
                改回內建
              </Button>
            )}
            <Button variant="outline" size="sm" disabled={locked} onClick={() => onSave(clientId, redirect)}>
              儲存
            </Button>
          </div>
        </SettingGroup>
      </Advanced>
    </>
  );
}
