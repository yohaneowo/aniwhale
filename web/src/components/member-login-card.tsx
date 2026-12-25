import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import type { MemberStatus } from "@/lib/member-types";

const DEFAULT_SITE = "https://yohaneowo.com";

type Props = {
  status: MemberStatus;
  locked: boolean;
  /** this page started a login that is waiting for the browser */
  loggingIn: boolean;
  /** base "" = yohaneowo.com, label "" = the computer's name */
  onLogin: (base: string, label: string) => void;
  onCancelLogin: () => void;
  onReopen: () => void;
  /** 進階: a device token issued on the website, pasted */
  onPaste: (base: string, token: string, label: string) => void;
};

/**
 * 會員登入: the website opens in the browser, the member presses 允許, and the app is signed in.
 * 進階 keeps the site's address and the pasted device token (設定 → 彈幕 uses the same token).
 */
export function MemberLoginCard({ status: s, locked, loggingIn, onLogin, onCancelLogin, onReopen, onPaste }: Props) {
  const [base, setBase] = useState(s.site_base === DEFAULT_SITE ? "" : s.site_base);
  const [token, setToken] = useState("");
  const [label, setLabel] = useState("");
  useEffect(() => setBase(s.site_base === DEFAULT_SITE ? "" : s.site_base), [s.site_base]);
  const target = base.trim().replace(/\/+$/, "") || DEFAULT_SITE;
  const local = target.startsWith("http://");
  // waiting for the browser: cancel and reopen stay usable even though the rest is locked
  const waiting = loggingIn || s.login_pending;
  return (
    <Card>
      <CardHeader>
        <CardTitle>登入會員</CardTitle>
        <CardDescription>
          按「登入」會在瀏覽器打開網站，用你的網站帳號按「允許」就完成了。帳號要先在網站連接 Trakt。app 不會看到你的密碼；登入資料只存在 Windows
          認證管理員。
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <div className="flex flex-wrap items-center gap-2">
          {waiting ? (
            <>
              <Button variant="outline" onClick={onReopen}>
                重新打開登入頁
              </Button>
              <Button variant="destructive" onClick={onCancelLogin}>
                取消登入
              </Button>
            </>
          ) : (
            <Button disabled={locked} onClick={() => onLogin(base, label)}>
              登入（會打開瀏覽器）
            </Button>
          )}
          {target !== DEFAULT_SITE && <span className="text-muted-foreground">網站：{target}</span>}
        </div>
        {waiting && (
          <p role="status">等待你在瀏覽器按「允許」…不小心關掉了就按「重新打開登入頁」；不想登入了按「取消登入」。</p>
        )}
        {s.admin_base === null && (
          <p className="text-destructive">不知道 {s.site_base} 的 admin 網址：登入後到下方「進階」填上，不然會員功能用不了。</p>
        )}
        <details open={s.site_base !== DEFAULT_SITE} className="rounded-lg border px-3 py-2">
          <summary className="cursor-pointer text-muted-foreground">進階：換網站、改裝置名稱、手動貼 token</summary>
          <div className="mt-3 flex flex-col gap-3">
            <label className="flex flex-col gap-1">
              網站網址
              <Input className="w-96" value={base} onChange={(e) => setBase(e.target.value)} placeholder={`留空＝${DEFAULT_SITE}`} />
            </label>
            <label className="flex flex-col gap-1">
              這台裝置的名稱（會顯示在網站的裝置清單）
              <Input className="w-96" maxLength={40} value={label} onChange={(e) => setLabel(e.target.value)} placeholder="留空＝這台電腦的名稱" />
            </label>
            <p className="text-muted-foreground">
              瀏覽器登入用不了時，也可以到網站的「設定 → 追番桌面軟體」發一把裝置 token 貼在這裡。它只會送到上面的網站和它的 admin；「設定 → 彈幕」用的也是這一把。
            </p>
            <label className="flex flex-col gap-1">
              {local ? "本機測試用的 token（ydtest_ 開頭）" : "網站發的裝置 token（ydt_ 開頭，47 個字元）"}
              <Input className="w-96" type="password" autoComplete="off" value={token} onChange={(e) => setToken(e.target.value)} placeholder={local ? "ydtest_…" : "ydt_…"} />
            </label>
            <div>
              <Button variant="outline" disabled={locked || waiting || token.trim() === ""} onClick={() => onPaste(base, token, label)}>
                用 token 登入
              </Button>
            </div>
          </div>
        </details>
      </CardContent>
    </Card>
  );
}
