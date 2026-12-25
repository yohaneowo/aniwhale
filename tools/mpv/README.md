# 安裝包裡的 mpv

安裝包附一個獨立的 `mpv\mpv.exe`。mpv 是 GPL，散布執行檔就要一併提供同一版的完整原始碼，包括編在裡面的 FFmpeg 和其他函式庫。官方的 Windows 版沒有附這些，所以這裡自己編：

- `.github/workflows/mpv.yml` 在 GitHub 的 Windows 機器上，用 mpv 官方的 `ci/build-win32.ps1` 編指定的版本。
- `build.ps1` 只關掉 app 用不到的 Vulkan 和 subrandr，並把 C++ 執行階段編進 mpv.exe（電腦不用另外裝 Visual C++）；mpv 和函式庫的程式碼沒有修改。
- 編完把當時抓到的整棵原始碼一起打包，每個專案的 commit 寫在 `SOURCES.txt`。

## 換版本

1. 改 `.github/workflows/mpv.yml` 裡的 `VERSION`、`COMMIT`；同一版重編就把 `REVISION` 加一。開 PR 會試編一次，不發布。
2. 合併後到 Actions 手動執行 `mpv`。它會建立標籤為 `mpv-<版本>-<修訂>` 的 prerelease，放執行檔、原始碼和 SHA-256。
3. 把 `.github/workflows/release.yml` 的 `MPV_URL`、`MPV_SHA256`、`MPV_SOURCE_URL` 換成新的。

那個 release 要一直留著：只要有一版安裝檔用到它，就要能下載到原始碼。它是 prerelease，不會被 app 當成更新。

## 從原始碼包重編

解開後，在 Visual Studio 開發者環境（有 clang、NASM、Python 和 meson）執行根目錄的 `ci/build-win32.ps1`。`aniwhale/` 裡有這個資料夾和 workflow 的副本。
