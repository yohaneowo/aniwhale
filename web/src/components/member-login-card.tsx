import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import type { MemberStatus } from "@/lib/member-types";

const DEFAULT_SITE = "https://yohaneowo.com";

type Props = {
  status: MemberStatus;
  locked: boolean;
  /** base "" = yohaneowo.com */
  onLogin: (base: string, token: string, label: string) => void;
};

/**
 * 會員登入: the website's device token (settings page → 追番桌面軟體 → 發行), pasted once.
 * It is the same token 設定 → 彈幕 uses for the danmaku proxy: one token for the site.
 */
export function MemberLoginCard({ status: s, locked, onLogin }: Props) {
  const [base, setBase] = useState(s.site_base === DEFAULT_SITE ? "" : s.site_base);
  const [token, setToken] = useState("");
  const [label, setLabel] = useState("");
  useEffect(() => setBase(s.site_base === DEFAULT_SITE ? "" : s.site_base), [s.site_base]);
  const target = base.trim().replace(/\/+$/, "") || DEFAULT_SITE;
  const local = target.startsWith("http://");
  return (
    <Card>
      <CardHeader>
        <CardTitle>登入會員</CardTitle>
        <CardDescription>
          會員＝在 yohaneowo.com 登入過、而且綁定了 Trakt 的使用者。到網站的「設定 → 追番桌面軟體」發一把裝置 token，貼在這裡。token 只存在 Windows
          認證管理員，綁在上面的網站網址，只會送到那個網站和它的 admin；不會寫進任何檔案、log 或資料庫。
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <label className="flex flex-col gap-1">
          網站網址
          <Input className="w-96" value={base} onChange={(e) => setBase(e.target.value)} placeholder={`留空＝${DEFAULT_SITE}`} />
        </label>
        <label className="flex flex-col gap-1">
          {local ? "本機測試用的 token（ydtest_ 開頭）" : "網站發的裝置 token（ydt_ 開頭，47 個字元）"}
          <Input className="w-96" type="password" autoComplete="off" value={token} onChange={(e) => setToken(e.target.value)} placeholder={local ? "ydtest_…" : "ydt_…"} />
        </label>
        <label className="flex flex-col gap-1">
          這台裝置的名稱（只在這裡顯示，可留空）
          <Input className="w-96" value={label} onChange={(e) => setLabel(e.target.value)} placeholder="例如：我的電腦" />
        </label>
        <div className="flex items-center gap-2">
          <Button disabled={locked || token.trim() === ""} onClick={() => onLogin(base, token, label)}>
            登入會員
          </Button>
          <span className="text-muted-foreground">按下去會向 {target} 的 admin 問一次帳號資料（唯讀），確認 token 有效。</span>
        </div>
        {s.admin_base === null && (
          <p className="text-destructive">不知道 {s.site_base} 的 admin 網址：登入後到下方「進階」填上，不然會員功能用不了。</p>
        )}
        <p className="text-muted-foreground">
          這把 token 也就是「設定 → 彈幕」用的裝置 token：登入後彈幕也會跟著用它；登出會一起移除。在網站撤銷了 token，app 這裡要重新登入。
        </p>
      </CardContent>
    </Card>
  );
}
