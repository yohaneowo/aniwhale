import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { updateSummary, type UpdateStatus } from "@/lib/update";

/// 設定 → 更新: the 自動更新 switch and 「檢查更新」.
export function UpdateCard({ s, locked, onAuto, onCheck }: { s: UpdateStatus; locked: boolean; onAuto: (on: boolean) => void; onCheck: () => void }) {
  return (
    <Card>
      <CardHeader>
        <CardTitle>更新</CardTitle>
        <CardDescription>
          啟動後會檢查有沒有新版本，有的話會跳出提示。更新檔都有簽章，簽章不對的不會安裝。正在寫入 Trakt 或正在播放時不會安裝，會等結束。
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <p>
          自動更新：<strong>{s.auto ? "開" : "關"}</strong>
        </p>
        <p className="text-muted-foreground">
          {s.auto
            ? "有新版本時在背景下載，下次關閉 app（或關閉時沒裝成、下次打開 app）時自動安裝，不用按。"
            : "有新版本時只跳出提示，要按「立即更新」才會下載安裝。"}
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" disabled={locked} onClick={() => onAuto(!s.auto)}>
            {s.auto ? "關閉自動更新" : "開啟自動更新"}
          </Button>
          <Button variant="outline" disabled={locked || !s.configured || s.checking} onClick={onCheck}>
            檢查更新
          </Button>
        </div>
        <p className="text-muted-foreground">
          目前版本 {s.current} · {updateSummary(s)}
        </p>
        {s.waiting && <p className="text-muted-foreground">{s.waiting}</p>}
      </CardContent>
    </Card>
  );
}
