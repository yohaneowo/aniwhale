import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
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
    <Card>
      <CardHeader>
        <CardTitle>Trakt</CardTitle>
        <CardDescription>
          按「登入 Trakt」，在瀏覽器的 trakt.tv 頁面按允許就好，不用填任何東西（PKCE，跟 bangumi2trakt 一樣）。token 只存在 Windows
          認證管理員，不會寫進任何檔案。
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <div className="flex flex-wrap items-center gap-2">
          {waiting ? (
            <>
              <Button variant="outline" onClick={onReopen}>
                重新打開授權頁
              </Button>
              <Button variant="destructive" onClick={onCancelLogin}>
                取消登入
              </Button>
            </>
          ) : status?.logged_in ? (
            <Button variant="outline" disabled={locked} onClick={onLogout}>
              登出
            </Button>
          ) : (
            <Button disabled={locked} onClick={onLogin}>
              登入 Trakt（會打開瀏覽器）
            </Button>
          )}
        </div>
        {waiting && (
          <p role="status">
            等待你在瀏覽器按允許…不小心關掉了就按「重新打開授權頁」；不想登入了按「取消登入」，可以馬上重新登入。
          </p>
        )}
        <p className="text-muted-foreground">
          {status?.logged_in ? `已登入${status.username ? `：${status.username}` : ""}` : "還沒登入"}
          {status?.error && `（${status.error}）`}
          {" · "}
          {own ? "用你自己的 Client ID" : "用內建的 Client ID"}
        </p>

        <details open={customised} className="rounded-lg border px-3 py-2">
          <summary className="cursor-pointer text-muted-foreground">進階：改用自己的 Trakt app</summary>
          <div className="mt-3 flex flex-col gap-3">
            <p className="text-muted-foreground">
              留空就用內建的。換 Client ID 會登出（token 屬於發它的 app）；Redirect URI 要和你那個 Trakt app 設定的一樣。不用也不要填 client secret。
            </p>
            <label className="flex flex-col gap-1">
              Client ID
              <Input value={clientId} onChange={(e) => setClientId(e.target.value)} placeholder="留空＝用內建的 Client ID" />
            </label>
            <label className="flex flex-col gap-1">
              Redirect URI
              <Input value={redirect} onChange={(e) => setRedirect(e.target.value)} placeholder={`留空＝${s.trakt_default_redirect_uri}`} />
            </label>
            <div className="flex flex-wrap gap-2">
              <Button variant="outline" disabled={locked} onClick={() => onSave(clientId, redirect)}>
                儲存
              </Button>
              {customised && (
                <Button variant="outline" disabled={locked} onClick={() => onSave("", "")}>
                  改回內建
                </Button>
              )}
            </div>
          </div>
        </details>
      </CardContent>
    </Card>
  );
}
