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
