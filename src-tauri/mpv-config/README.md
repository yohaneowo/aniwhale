# mpv-config

mpv 的設定資料夾，跟著 app 一起打包（安裝後在程式旁邊的 `mpv-config\`）。app 用
`--config-dir` 指到這裡啟動 mpv，所以 mpv 只讀這裡的設定，不讀使用者自己的 mpv 設定或
`portable_config`。

- `scripts/aniwhale.lua`：播放控制列（AniWhale 自己寫，AGPL-3.0，和 app 同一份授權）。
- `shaders/anime4k/`：Anime4K v4.0.1 的 GLSL shader（MIT，見同資料夾的 `LICENSE`），
  「超分辨率」用。只放「標準」與「高品質」兩段用到的 8 個檔案。
- `mpv.conf`、`input.conf`：關掉 mpv 自己的 OSC，鍵盤對應。
- 沒有字型檔：圖示是向量繪圖，文字用系統的 Microsoft JhengHei。
