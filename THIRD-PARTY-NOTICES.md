# 其他軟體的授權

AniWhale 本身是 AGPL-3.0。下面是隨 app 一起散布、或複製進這個 repo 的其他軟體。

| 軟體 | 授權 | 怎麼用 |
|---|---|---|
| [mpv](https://mpv.io) | GPL-2.0-or-later（完整建置可能含 GPL-3.0 元件） | 安裝包裡的獨立程式 `mpv\mpv.exe`，沒有修改，授權全文在旁邊的 `LICENSE.GPL`。由 `tools/mpv` 編出來，用哪一版、從哪裡下載寫在 `.github/workflows/release.yml`；每一版安裝檔的發布頁會寫明對應原始碼的下載位置。這個 repo 裡沒有 mpv |
| [Anime4K](https://github.com/bloc97/Anime4K) v4.0.1 | MIT | `src-tauri/mpv-config/shaders/anime4k`，授權全文在同一個資料夾 |
| [librqbit](https://github.com/ikatson/rqbit) 9.1.0 | Apache-2.0 | `third_party/librqbit-9.1.0`，**有修改**，改了什麼寫在該資料夾的 `ANIME-DESKTOP-PATCH.md` |
| [Tauri](https://tauri.app) 的 NSIS 安裝程式樣板 | MIT 或 Apache-2.0 | `src-tauri/nsis/installer.nsi`，有修改 |
| Microsoft Edge WebView2 bootstrapper | Microsoft 的散布條款 | 打包時從微軟下載並驗證簽章後放進安裝包，不在這個 repo 裡 |
| [shadcn/ui](https://ui.shadcn.com) | MIT | `web/src/components/ui`、`web/src/shadcn/variants.css` |
| Rust 與 npm 套件 | 多為 MIT、Apache-2.0、BSD、ISC、MPL-2.0 | 完整清單和授權全文在 [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt)，安裝包裡也有一份 |

MPL-2.0 的套件（`cssparser`、`selectors`、`dtoa-short`、`option-ext` 等）沒有修改，原始碼在 crates.io。

作品資料來自 [Bangumi](https://bgm.tv) 和 [Trakt](https://trakt.tv)；作品對照使用 [bangumi-data](https://github.com/bangumi-data/bangumi-data)（CC BY 4.0）。
