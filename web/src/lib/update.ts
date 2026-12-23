// App updates (src-tauri/src/updates.rs): what the prompt and 設定 show. The web view never
// downloads or installs anything itself; Rust checks the signature and holds the update back
// while Trakt is being written to or something plays.

export interface UpdateAvailable {
  version: string;
  notes: string | null;
  date: string | null;
}

export interface UpdateStatus {
  current: string;
  /// a real update URL is set in this build
  configured: boolean;
  /// 自動更新
  auto: boolean;
  checking: boolean;
  available: UpdateAvailable | null;
  /// bytes downloaded / the whole size, while downloading
  downloading: [number, number | null] | null;
  /// downloaded and checked: installed when the app closes
  downloaded: boolean;
  error: string | null;
  /// why the last install waited
  waiting: string | null;
}

/// Show the prompt: a newer version, and not put off with 「稍後」 for this version in this run.
export function shouldPrompt(s: UpdateStatus | null, later: string | null): boolean {
  return !!s?.available && s.available.version !== later;
}

function mb(n: number) {
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function downloadText(d: [number, number | null] | null): string | null {
  if (!d) return null;
  const [got, total] = d;
  if (total && total > 0) return `下載中 ${Math.min(100, Math.round((got / total) * 100))}%（${mb(got)} / ${mb(total)}）`;
  return `下載中 ${mb(got)}`;
}

/// One line for 設定 → 更新.
export function updateSummary(s: UpdateStatus): string {
  if (!s.configured) return "這一版沒有設定更新網址，不會檢查更新";
  if (s.checking) return "正在檢查更新…";
  const dl = downloadText(s.downloading);
  if (s.available) {
    if (dl) return `新版本 ${s.available.version}：${dl}`;
    if (s.downloaded) return `新版本 ${s.available.version} 已下載好，關閉 app 時會自動安裝`;
    return `有新版本 ${s.available.version}`;
  }
  if (s.error) return s.error;
  return "已經是最新版本";
}

/// What the prompt says under the notes about when the update goes in.
export function promptNote(s: UpdateStatus): string {
  const dl = downloadText(s.downloading);
  if (dl) return dl;
  if (s.auto && s.downloaded) return "已在背景下載好：按「稍後」的話，關閉 app 時會自動安裝。";
  if (s.auto) return "自動更新開著：會在背景下載，關閉 app 時自動安裝。";
  return "按「立即更新」會下載並安裝，app 會關閉，裝好後自動重新打開。";
}
