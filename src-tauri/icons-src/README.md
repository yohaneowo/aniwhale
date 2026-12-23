# app 圖示的母版

`src-tauri/icons/` 裡的檔都是從這裡的兩張母版用 `tools/make_icons.py` 產生的。建置只用已提交的圖示，不需要 Pillow，也不需要原圖。

| 母版 | 內容 | 用在 |
|---|---|---|
| `app-icon-large.png`（1024×1024，RGB） | 整張圖：光環、角色、彎月、鯨尾 | 64、128、256、512 |
| `app-icon-small.png`（512×512，RGB） | 只有頭（含兩側鯨鰭，尖端略裁），不含字 | 16、24、32、48 |

原圖是 `aniwhale-app-icon-2048.jpg`（2048×2048，不含字，SHA-256 `765657f7b6fa9f2e4b85a8ff07719dce6ecadab1f365c3a8e3fa6d41ea5cea0b`），不在倉庫裡。裁切框是原圖上的像素座標（左、上、右、下）：

- 大母版：`(133, 80, 1933, 1880)`，1800×1800，以光環為中心，鯨尾與彎月都在框內。用 Lanczos 縮到 1024。
- 小母版：`(660, 330, 1350, 1020)`，690×690，頭頂呆毛到下巴，兩側鯨鰭的尖端略裁掉。用 Lanczos 縮到 512。

## 產生的檔

每個檔都是母版用 Lanczos 縮到目標尺寸，再切成圓角方塊（四角透明，深藍底保留）。圓角半徑是邊長的 18.75%（256 px 時 48 px）；遮罩先畫 8 倍大再縮小，邊緣有反鋸齒。

| 檔 | 尺寸 | 母版 |
|---|---|---|
| `icons/32x32.png` | 32 | 小 |
| `icons/64x64.png` | 64 | 大 |
| `icons/128x128.png` | 128 | 大 |
| `icons/128x128@2x.png` | 256 | 大 |
| `icons/icon.png` | 512 | 大 |
| `icons/icon.ico` | 16、24、32、48、64、256 層，每層 32 位元 RGBA PNG | 16–48 小，64、256 大 |

為什麼小尺寸用頭：32 px 以下整張圖只剩一團藍色，五官與鯨尾都看不出來；頭像有白色眼罩與膚色，在淺色與深色工作列上都認得出來。鯨尾是藍色疊在深藍上，16 px 時對比不夠。48 px 是 200% 縮放時工作列圖示的尺寸，整張圖在這個尺寸裡臉只有 3 px 左右，所以也用頭。64 px 以上整張圖看得清楚，和安裝後檔案總管裡的大圖示一致。

實測（2026-12-22，Windows 11，縮放 100%、125%、150%、200%）：標題列、執行中的工作列和安裝程式視窗都是頭，桌面捷徑是整張圖，開始功能表的搜尋清單是頭、右側大圖是整張圖。Tauri 在每種縮放都載入 32 px 那層當視窗圖示；試過改成依縮放選 16–48 px 的層，150% 和 200% 並排看不出差別，所以沒有另外寫程式。

為什麼用圓角方塊不去背：原圖是有壓縮雜訊的 JPG，角色外圈有光暈、背景有星雲漸層。照底色去背後，在淺色底上光暈變成一圈灰白霧，邊角留下雜訊點。

## 重做

在倉庫根目錄用 PowerShell 跑（暫存環境每次新建，最後只刪這一個資料夾）：

```powershell
$venv = Join-Path $env:TEMP "icons-venv-$([guid]::NewGuid())"
python -m venv $venv
& "$venv\Scripts\python" -m pip install Pillow==13.0.0

# 母版沒變：只跑這行
& "$venv\Scripts\python" tools\make_icons.py build

# 原圖換了才需要：先重裁母版，再跑上面的 build
& "$venv\Scripts\python" tools\make_icons.py masters "D:\原圖\aniwhale-app-icon-2048.jpg"
# README 的圖（有 aniwhale 字樣的那張原圖）換了才需要
& "$venv\Scripts\python" tools\make_icons.py readme "D:\原圖\aniwhale-project-icon-2048.jpg"

Remove-Item -Recurse -Force $venv
```

用 Pillow 13.0.0 產生，同一版 Pillow 重跑的輸出逐位元相同。`cargo tauri icon` 只能從一張圖產生全部尺寸，不能讓小尺寸用另一張母版，所以這裡沒有用它。

README 的圖是 `docs/assets/aniwhale-readme.jpg`：有字的那張原圖（SHA-256 `aff0a8dfe8fc3638c3fce606dd44f8ba644e17842161a736284ca63b9849b7c0`）縮到 512×512，JPEG 品質 85，README 裡以 256 寬顯示。
