# 登入資料存在哪裡、怎麼刪

AniWhale 把登入取得的 token，以及你填在 API key 欄位的 key，存在 **Windows 認證管理員**，不寫進檔案或資料庫。畫面上不會顯示完整的 token；會員頁和設定頁只顯示裝置 token 的前八個字元，供你辨認是哪一把。解除安裝不會刪掉它們。

加搜尋來源時，網址會存進資料庫並顯示出來，所以不要把 API key 或 token 留在網址裡：用 `{apikey}` 代替，key 填在另一格，才會存進認證管理員。app 會擋下看起來像 key 的網址，但不一定都認得出來，加入前請自己看一遍。從網站下載的種子檔會留在快取裡，有些網站會在種子檔裡放你個人的 tracker 網址，分享種子檔前請注意。

| 認證管理員裡的名稱 | 是什麼 |
|---|---|
| `trakt-token.anime-desktop` | Trakt 登入 |
| `site_device_token@https://yohaneowo.com:443.anime-desktop` | 網站的裝置 token（會員功能和彈幕）；換了網站網址時，`@` 後面是那個網址 |
| `source_feed_key@<編號>.anime-desktop` | 你加的搜尋來源的 API key；在設定頁移除來源時會一起刪掉 |
| `site_device_token.anime-desktop` | 很舊的版本留下的，現在不用 |
| `site_test_token@http://127.0.0.1:3000.anime-desktop`、`site_device_token@http://127.0.0.1:3000.anime-desktop` | 只有開發時連本機測試伺服器才會有 |

## 在 app 裡刪

- Trakt：設定 → Trakt → 登出。
- 網站：會員 → 登出。用瀏覽器登入的，網站上的那台裝置會一起撤銷；離線時登出、或 token 是自己貼上的，要到網站的帳號設定撤銷。只想清掉這台電腦的，用設定 → 彈幕 → 移除裝置 token。
- 搜尋來源：設定 → BT 與選源 → 移除。

## 手動刪

先關掉 app。開啟「控制台 → 使用者帳戶 → 認證管理員 → Windows 認證」，在「一般認證」裡找上表的名稱，點開後按「移除」。

也可以用命令列。`cmdkey /list` 會列出所有認證；沒有的項目會回報找不到，不影響其他項目：

```
cmdkey /delete:"trakt-token.anime-desktop"
cmdkey /delete:"site_device_token.anime-desktop"
cmdkey /delete:"site_device_token@https://yohaneowo.com:443.anime-desktop"
cmdkey /delete:"site_test_token@http://127.0.0.1:3000.anime-desktop"
cmdkey /delete:"site_device_token@http://127.0.0.1:3000.anime-desktop"
```

書架、播放紀錄和還沒送出的 Trakt 寫入在 `%APPDATA%\com.yohaneowo.anime-desktop`，刪登入資料不影響它們。
