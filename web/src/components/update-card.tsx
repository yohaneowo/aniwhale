import { SettingGroup, SettingRow } from "@/components/setting-row";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { updateSummary, type UpdateStatus } from "@/lib/update";

export function UpdateCard({ s, locked, onAuto, onCheck }: { s: UpdateStatus; locked: boolean; onAuto: (on: boolean) => void; onCheck: () => void }) {
  return (
    <SettingGroup title="更新" note="只安裝簽章正確的更新。正在播放或寫入 Trakt 時會等結束再裝。">
      <SettingRow label={`目前版本 ${s.current}`} note={[updateSummary(s), s.waiting].filter(Boolean).join(" · ")}>
        <Button variant="outline" size="sm" disabled={locked || !s.configured || s.checking} onClick={onCheck}>
          檢查更新
        </Button>
      </SettingRow>
      <SettingRow label="自動更新" note={s.auto ? "在背景下載，關閉 app 時安裝" : "有新版本時提示，按「立即更新」才下載"}>
        <Switch aria-label="自動更新" checked={s.auto} disabled={locked} onCheckedChange={onAuto} />
      </SettingRow>
    </SettingGroup>
  );
}
