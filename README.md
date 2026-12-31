<p align="center"><img src="docs/assets/aniwhale-readme.jpg" alt="AniWhale 鯨番" width="256"></p>

# AniWhale 鯨番

Windows 的追番軟體：書架、新番時間表、播放、彈幕和 Trakt 同步放在同一個視窗。用 Rust、Tauri v2 和 React 寫成。

## 功能

- **書架與時間表**：資料來自 [Bangumi](https://bgm.tv)。
- **播放**：本機影片或 BT 邊下邊播，畫面由內建的 mpv 播放，記得上次看到哪裡，附 Anime4K 畫質增強。
- **自己加來源**：app 沒有內建任何片源。在設定頁加上你有權使用的搜尋 RSS，或 Jackett、Prowlarr 的 Torznab 網址，就能在作品頁找某一集。
- **Trakt**：看完一集或評分後，先列出要寫入的差異，由你確認才送出。
- **會員模式（可選）**：登入 [yohaneowo.com](https://yohaneowo.com) 後可以用網站的彈幕、推薦和放映廳。不登入也能使用其他功能。

## 使用前要知道的事

- **BT 預設關閉。** 打開後，只有你按下某個版本的「播放」才會下載。下載時會同時上傳，全部加起來最多 100 KiB/s，播完就停止做種。
- **寫入 Trakt 預設只試跑。** 在設定頁打開實際寫入之後，按確認才會真的送出。
- **種子檔只從你加的來源自己的網站下載。** 指向其他網站的結果不會列出。
- **登入資料存在 Windows 認證管理員**，見 [docs/credentials.md](docs/credentials.md)。

請只下載和觀看你有權使用的內容，並遵守當地法律和各網站的規則。

## 開發

需要 Rust（版本由 `rust-toolchain.toml` 決定）、Node 24＋pnpm、`cargo install tauri-cli --version 2.12.6 --locked`，播放時需要 mpv。

```sh
# 有些測試逐位元比對檔案，要用 LF 換行，所以 clone 時就關掉換行轉換
git clone -c core.autocrlf=false <這個 repo 的網址>
cd <資料夾>/web && pnpm install && pnpm test && pnpm typecheck && cd ..
cargo test --workspace
cd src-tauri && cargo tauri dev
```

| 位置 | 內容 |
|---|---|
| `crates/core` | 核心，不依賴 Tauri：資料庫、Trakt 讀寫、作品對照、發佈標題解析、來源搜尋、彈幕 |
| `crates/bt` | BT 下載與上傳上限 |
| `crates/mpv` | mpv 播放：行程與 IPC、app 視窗內的子視窗、本機串流代理、控制列檔案。Yohaneowo Studio 以固定 commit 引用同一份 |
| `src-tauri` | 桌面外殼：命令、播放視窗、更新、安裝程式 |
| `web` | 介面：React 19、Tailwind 4 |
| `third_party` | 修改過的 librqbit |

- 測試會在 Windows 認證管理員建立名稱以 `anime-desktop-test.` 開頭的項目並在結束時刪掉，不會讀寫 app 正式的登入資料。
- 有幾個測試量的是時間，電腦很忙時可能失敗，單獨重跑即可。
- 程式、資料夾和安裝檔的名稱目前仍是 `anime-desktop`。
- 註解裡提到的 `docs/phase*`、`docs/fix*` 等是沒有公開的開發紀錄。
- 打包與發布：[docs/releasing.md](docs/releasing.md)。

## 授權

[AGPL-3.0](LICENSE)。app 用到的其他軟體和它們的授權見 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)。
