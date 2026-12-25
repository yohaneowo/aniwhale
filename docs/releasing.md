# 打包與發布

## 打包

需要：Rust（版本由 `rust-toolchain.toml` 決定）、Node 24＋pnpm、`cargo install tauri-cli --version 2.12.6 --locked`、一份 Windows 版 mpv（資料夾裡要有 `mpv.exe` 和 `LICENSE.GPL`，少一個就停）。要散布安裝檔就用 `release.yml` 寫的那一份，它附有完整原始碼（[tools/mpv](../tools/mpv/README.md)）。

```powershell
cd web; pnpm install; cd ..
$env:RELEASE_REPO = "<owner>/<repo>"      # 放安裝檔的 GitHub repo
$env:MPV_DIR = "<mpv 的資料夾>"
$env:TAURI_SIGNING_PRIVATE_KEY = "…"      # 更新簽章的私鑰和密碼
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "…"
powershell -ExecutionPolicy Bypass -File tools\build.ps1 -Out target\release-out
```

同一個 Windows 工作階段內，跨資料夾執行的 `tools/build.ps1` 會依序建置。等到前一個建置完成後才檢查可用記憶體，預設至少需要 2 GB（`-MinFreeGB`），Cargo 預設同時跑 2 個工作（`-Jobs`）。直接執行的 Cargo 命令不會排隊，請避免同時在其他工作目錄做完整編譯。

會得到 `setup.exe`、它的更新簽章 `setup.exe.sig` 和 `latest.json`。`tools/build.ps1` 開頭的註解列出所有參數。

- 自己 fork 後要發布更新，先用 `cargo tauri signer generate` 產生自己的金鑰，把公鑰換進 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。
- 沒有給 `RELEASE_REPO`（或 `UPDATE_URL`）的版本不會檢查更新。
- 直接跑 `cargo tauri build` 不會產生安裝包：安裝程式只收 `build.ps1` 驗證過簽章的 WebView2 bootstrapper。
- 相依套件有變動時，重跑 `python -I tools/third_party_licenses.py`，更新 `THIRD-PARTY-LICENSES.txt`。

## 發布前，在 GitHub 上設定一次

`.github/workflows/release.yml` 只替受保護的 `main` 上的程式簽章。下面的保護要自己到 repo 的設定頁打開：

1. **Settings → Rules → Rulesets → New branch ruleset**：Enforcement status 選 Active，Target branches 選 Include default branch，勾 Restrict deletions 和 Block force pushes。
2. **New tag ruleset**：Target tags 填 `v*`，勾 Restrict creations、Restrict updates、Restrict deletions、Block force pushes；Bypass list 只加 Repository admin。
3. **Settings → Environments → New environment**，名稱 `release`：
   - 勾 Required reviewers，加上負責發布的人。
   - Deployment branches and tags 選 Selected branches and tags，加一條 Tag 規則 `v*`。
   - 把 `TAURI_SIGNING_PRIVATE_KEY` 和 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 加成這個 environment 的 environment secret。不要加成 repository secret，否則不用核准就拿得到。
4. **Settings → Actions → General → Workflow permissions** 選 Read repository contents。

## 每次發布

1. 改 `Cargo.toml` 的 `[workspace.package] version`，`Cargo.lock` 一起提交。
2. 寫 `docs/release-notes/<版本>.md`，內容會顯示在更新提示裡。
3. 跑 `cargo test --workspace`，以及 `web` 裡的 `pnpm test`、`pnpm typecheck`。
4. 推上 `main`，在那個 commit 打標籤 `v<版本>` 並推上去。標籤和版本號不同，或 commit 不在 `main` 上，workflow 會停。
5. 到 Actions 頁核准 `release`，完成後確認 Release 裡有 `setup.exe`、`setup.exe.sig`、`latest.json`。

更新網址編在每一版 app 裡。要換 repo 時，先在舊位置發一版指向新位置的更新。
