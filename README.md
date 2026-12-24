# vpn-split

macOS VPN 分流工具，透過 [SwiftBar](https://swiftbar.app/) 或 CLI 管理。指定網域、IPv4 或網段走 VPN，其餘 IPv4 流量維持直連。

## 安裝

需要 macOS 11 以上，支援 Apple Silicon 與 Intel。選單列需另裝 SwiftBar；一般使用不需要 Rust 或 Xcode。測速另需 PATH 中的 curl 8.4.0 以上，較舊版本會在下載前停止，不影響其他功能。

```bash
curl -fsSL https://github.com/dennisyang101/vpn-split/releases/latest/download/install.sh | bash
```

此指令只安裝 CLI 與選單，不改路由。再次執行即可更新，既有設定會保留。

將 `~/.local/bin` 加入 `PATH`。SwiftBar 若要求插件目錄，選擇 `~/.config/swiftbar`；需要開機啟動時，將 SwiftBar 加入 macOS 登入項目。

要啟用分流，先連上 VPN，再檢查相容性並安裝分流服務（需 sudo）：

```bash
vpn-split routing-plan       # 確認支援後再執行下一行
vpn-split install --routing
vpn-split doctor
```

遠端操作時，請保留另一條復原連線。

## 使用

選單可編輯清單、切換模式、檢查連線與測速。「上次操作結果」可回看歷史結果，「進階資訊」提供技術輸出；歷史結果與清單儲存成功不代表目前路由已生效。

清單可匯入／匯出為 UTF-8 文字檔，一行一項、上限 1 MiB。匯入先預覽再合併去重，有無效項目就整批取消；匯出僅含清單項目，不含註解或 VPN 設定。

也可用 CLI：

```bash
vpn-split add example.org 192.0.2.10 198.51.100.0/24
vpn-split add '*.example.org'  # 所有層級的子網域，不含 example.org
vpn-split remove example.org
vpn-split list
vpn-split mode split          # 僅清單目標走 VPN
vpn-split mode full           # 全部走 VPN
vpn-split status
vpn-split speedtest direct    # 暖機後估計下載速度，每條路徑最高 250 MB
vpn-split speedtest vpn
vpn-split --help
```

測速使用 Cloudflare，每批連續下載最多四筆 10 MB，在批內重用連線；每批第一筆及重新建連的下載只作暖機。主要 Mbps 為有效總下載量除以首位元組後的總傳輸時間，不包含暖機、建連與首位元組等待，也不是線路峰值或多連線測速。目標至少 5 秒有效傳輸，整個測速最多 45 秒（含版本檢查、DNS 與前後路徑檢查），總量最高 250 MB（含暖機）。程式會強制終止逾時子程序；curl 8.4.0 以上可在未知回應長度時執行下載量限制。若流量預算不足以再開始一批，已有至少三筆、合計一秒的有效取樣才顯示「短下載平均」，不足則失敗。SwiftBar 顯示來源、下載量與有效時間；CLI／進階輸出另列每筆 DNS、TCP、TLS、首位元組等待、完整耗時與路徑資訊。路徑在每批前後驗證，無法保證偵測兩次檢查之間短暫改變又恢復的路由。

清單位於 `~/.config/vpn-split/hosts.txt`，可手動編輯，但請勿與匯入等操作同時存檔。預設在 VPN App 手動連線；需要選單控制時，可用 `vpn-split config scutil 'My VPN'` 設定 macOS VPN 服務，或使用自訂 hooks。

## 版本與更新（0.5.0 起）

選單的「版本與更新」子選單顯示實際 CLI 的版本、更新狀態、上次檢查時間、官方版本與手動下載連結，以及檢查、安裝與復原操作；找不到 CLI 或版本格式不明時顯示「版本未知」，不提供更新操作。渲染選單不會查詢 GitHub，也沒有自動輪詢或靜默安裝。

1. 點「檢查更新…」：背景查詢此專案的 GitHub 官方穩定 Release，顯示檢查時間、新版本／已最新／本機較新／錯誤狀態。重複點擊不會同時更新。
2. 點「安裝已選取的更新…」：先確認明確的版本，再下載該版本的固定資產；不重新解析 `latest`，不降版。開發／預發版本僅提供官方下載頁，未知版本不可更新。
3. 如已有分流服務，macOS 會要求原生管理員授權，並提醒短暫的路由中斷；取消第一次授權不變更安裝。安裝後由一般使用者獨立讀回，再要求第二次授權完成交易；取消第二次授權會保留完整備份與待復原狀態，不宣稱成功。不會暗中呼叫互動式 sudo，也不會新增原本不存在的分流服務、呼叫 VPN 連線／中斷或改寫設定。

CLI 對應為 `vpn-split update check`、`vpn-split update render`、`vpn-split update install`；檢查與安裝均在背景執行，結果留在選單。原本的「上次操作結果」不會被更新狀態覆蓋。

### 驗證與權限

下載限定官方 GitHub API／版本資產 HTTPS 路徑與 GitHub 的官方資產重新導向主機，限制時間、大小與解壓後大小。使用 Release 的 SHA-256 checksum 驗證封存檔，只接受單一 regular `vpn-split` 檔案；拒絕路徑穿越、符號連結、重複或特殊檔案，先驗證才執行版本檢查。Checksum 只能驗證相對於該 Release 的完整性，不是獨立的發行者簽章。

已有系統服務時，原生授權執行固定的 bootstrap：在 root 私有目錄獨立重新讀取、解析官方版本與資產身分，重新下載並比對相同 checksum，再執行 root 擁有且一般使用者不可改寫的控制程式。**不會以 root 執行使用者提供的 staging 路徑或使用者可改寫的 CLI。** 使用者 CLI／選單的檔案操作降為原使用者身分，檔案與所有祖先目錄必須有可信擁有者且不可供其他使用者寫入；符號連結、共用安裝目錄或不一致的 helper／plist 會拒絕更新。自訂 bin 目錄沿用 `VPN_SPLIT_BIN_DIR`，SwiftBar 目錄沿用既有偏好設定，必須由該實際安裝的 CLI 發起更新。

### 中斷與復原

CLI、內嵌選單與既有 helper 以同一交易更新；保留既有 plist 與 launchd 已載入／已停止的狀態。成功前讀回所有元件內容、CLI／helper 版本及服務狀態。停止、寫入、重啟或交易內驗證失敗會嘗試還原全部元件；一般使用者的最終讀回失敗時，系統交易保留完整備份供明確授權復原。日誌與備份只在獨立讀回通過後才刪除；root 擁有的控制程式還會比對交易身分、已安裝內容與服務狀態，拒絕過期的完成確認。不完整的 rollback 不會回報成功。

中斷或結果未確認時，點「復原中斷的更新…」或執行 `vpn-split update recover`。復原只還原日誌中的原安裝，不下載新版本。系統交易的復原仍需原生管理員授權，但不需網路；root 擁有的固定復原控制程式不保留授權憑證。確認有待復原的交易時，新的版本檢查會停止，以免用「已最新」掩蓋不一致的安裝。

使用者交易備份在實際 CLI 所在目錄的 `.vpn-split-update`，與安裝鎖同一範圍，不隨設定目錄改變；設定目錄的 `.update` 只存檢查結果與背景工作狀態。系統交易在 `/Library/PrivilegedHelperTools/.vpn-split-update/transaction`，旁邊保留 root 擁有的復原控制程式。系統待復原標記位於 `/Library/PrivilegedHelperTools/.vpn-split-update-pending`。不要手動刪除這些日誌或備份。磁碟損壞、備份毀損、權限改變或無法確認的 launchd 狀態可能需要人工修復；程式會保留資料並顯示失敗。原生授權取消或安裝後讀回失敗時，會保守要求再次確認／復原，而不是宣稱成功。開發測試以隔離路徑與替代系統邊界驗證，不能取代真實已安裝服務的人工驗證。

## 限制

- 分流只支援保有直連預設路由、以同一個 point-to-point `utun` 建立互補 `/1` 路由的 IPv4 VPN。WARP 等外部管理模式僅提供診斷，不能切換分流或匯入清單。
- 依 IP 分流，共用 IP／CDN 的其他網站也可能走 VPN。萬用網域依賴系統 DNS，瀏覽器 DoH 或快取可能繞過偵測，首次連線也可能暫時直連。
- 不管理 IPv6，不是防洩漏工具。診斷會連線至測速站與受測網站。
- VPN 測速需有通往 `speed.cloudflare.com` 的 VPN 路由；舊清單缺少時請手動加入。路徑驗證失敗會停止，不會退回直連。
- 多個 VPN／路由工具可能衝突；遇到問題先斷開 VPN，再移除分流服務，不要直接刪除狀態檔。

## 移除

```bash
vpn-split uninstall           # 移除 CLI 與選單，保留設定
vpn-split uninstall --routing # 先停用並復原路由，再移除工具
```

## 開發

需要 rustup、Python 3 與 Homebrew：

```bash
rustup toolchain install --no-self-update
brew install shellcheck actionlint
python3 -m venv .venv
source .venv/bin/activate
python3 -m pip install -r requirements-dev.txt
make check  # 完整測試與 lint，本機與 CI 共用
make dist   # macOS universal binary、checksum 與安裝腳本
```

發布時同步更新 `Cargo.toml` 與 `Cargo.lock` 的版本，再推送 `vX.Y.Z` tag，由 GitHub Actions 測試、打包並建立 Release。
