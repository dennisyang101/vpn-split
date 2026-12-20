# vpn-split

macOS 選單列與 CLI 工具。讓指定網域、IPv4 或網段走 VPN，其餘 IPv4 流量走原本網路。支援清單編輯、VPN 控制、出口 IP、延遲與下載測速，不綁定特定 VPN 品牌。

## 安裝

需要 macOS 11 以上（Apple Silicon 或 Intel）；選單列另需安裝 [SwiftBar](https://swiftbar.app/)。不需要 Xcode、Python 或 Rust。

```bash
# 只安裝 CLI 與選單，不改路由
curl -fsSL https://github.com/dennisyang101/vpn-split/releases/latest/download/install.sh | bash
# 同時啟用分流服務，需要 sudo
curl -fsSL https://github.com/dennisyang101/vpn-split/releases/latest/download/install.sh | bash -s -- --routing
```

安裝程式會下載 universal binary、核對 sha256，再執行 `vpn-split install`。指定版本：在 `bash` 前加 `VPN_SPLIT_VERSION=v0.3.1`。已安裝時可直接執行 `vpn-split install [--routing]` 重新安裝。

從舊版（Bash 版）升級：直接執行上面的指令。`--routing` 會先停止舊服務、以新版復原既有路由狀態，並移除舊的 DNS helper。

CLI 位於 `~/.local/bin/vpn-split`，請將 `~/.local/bin` 加入 `PATH`。SwiftBar 沿用既有插件目錄，未設定時請選擇 `~/.config/swiftbar`。重複安裝即為更新，保留 `~/.config/vpn-split/` 的設定。

若要重開機後自動顯示選單列，請在 macOS「系統設定 → 一般 → 登入項目與延伸功能」的「登入時開啟」加入 SwiftBar。完成後重新啟動 Mac 並登入，vpn-split 選單才會出現在上方選單列。

啟用分流前先連上 VPN，再用 `vpn-split routing-plan` 檢查支援狀態。遠端操作請保留獨立復原連線；安裝完成後用 `vpn-split doctor` 確認實際套用結果。

## 設定 VPN 控制

預設在 VPN 客戶端手動連線。若要從工具控制連線，選擇其中一種方式：

```bash
vpn-split config manual                                     # 手動，預設
vpn-split config scutil 'My VPN'                            # macOS VPN 服務
vpn-split config hooks /path/to/connect /path/to/disconnect  # 自訂可執行腳本
```

macOS 服務名稱可用 `scutil --nc list` 查詢。Hook 不接收參數，只以一般使用者執行；工具不保存 VPN 密碼。設定後可用 `vpn-split connect` 與 `vpn-split disconnect`，但控制命令成功不等於分流已套用。

## 使用

```bash
vpn-split add example.org 192.0.2.10 198.51.100.0/24
vpn-split add '*.example.org'   # 所有子網域，需加引號避免 shell 展開
vpn-split remove example.org
vpn-split list
vpn-split mode split       # 清單目標走 VPN
vpn-split mode full        # 恢復 VPN 原本的全隧道路由
vpn-split status           # 出口 IP、延遲與各網站路徑
vpn-split check example.org
vpn-split health
vpn-split speedtest direct # 直連介面下載 10 MB
vpn-split speedtest vpn    # VPN utun 介面下載 10 MB（須有有效連線）
```

分流模式下執行 VPN 測速時，測速站 `speed.cloudflare.com` 已包含在新安裝的預設清單中。若使用舊版或自訂清單而缺少該項目，可手動加入：

```bash
vpn-split add speed.cloudflare.com
```

等分流服務套用路由後，再執行 `vpn-split speedtest vpn`。只有 VPN 已連線還不夠，隧道也必須有通往測速站的路由；缺少路由時，程式會停止並提示加入清單，不會自動新增網域、修改路由或退回直連。不帶參數的 `vpn-split speedtest` 預設測直連。

兩種測速各自固定下載 10 MB，計算單次下載的平均速度，不代表線路峰值。測速會明確綁定選定介面；直連測速只接受唯一、可確認的非 VPN 預設介面，VPN 測速只接受有效的 utun 隧道，驗證失敗不會改走其他路徑。curl proxy 環境變數與 `.curlrc` 不會套用；DNS 仍使用系統解析器，因此這不是 DNS 綁定或防洩漏功能。測速不修改路由或 VPN 設定。

也可從選單列操作，或直接編輯 `~/.config/vpn-split/hosts.txt`，一行一項，可加註解。一般網域不會自動包含子網域；要讓整個後綴走 VPN，請加入 `*.example.org`。

### 選單操作與結果

SwiftBar 的測速、連線檢查與 VPN 控制在背景執行，不會開啟終端機。完成時會顯示易讀的原生結果框（30 秒後自動關閉）；選單頂端的「最近操作」保留結果與距今時間，也會顯示執行中狀態。結果只代表測試當時狀態，超過 5 分鐘會提醒重新檢查。執行中不會重複啟動其他選單工作。

測速仍固定下載 10 MB，顯示平均下載速度；網站檢查會逐站顯示可連線、連線失敗或回應異常。一般工作最多等待 45 秒，整份清單檢查最多 120 秒。逾時或操作中斷不代表設定已還原，請重新整理確認實際狀態。模式儲存與 VPN 控制要求送出，也不代表路由已套用或 VPN 已連線。

移除項目需先確認。需要排查問題時，可主動開啟「進階資訊 → 查看上次操作的技術輸出…」，以文字編輯器查看原始結果。最近一次結果與輸出保存在設定目錄的 `.ui/`，僅供本機使用者讀取；下一次操作會覆蓋，不上傳清單。CLI 原有輸出與操作方式不變。更新時需同時更新 CLI 與 SwiftBar 插件。

### 匯入與匯出清單

從 SwiftBar 選擇「匯出清單…」，以原生儲存框選擇備份位置；已有檔案時需確認覆蓋。備份是 UTF-8 文字，一行一項，只包含正規化且去重的網域、萬用網域、IPv4 與 CIDR，不包含註解、VPN 設定、路由或學到的 IP。

選擇「匯入清單…」開啟文字檔，確認新增與重複數量後合併。網址會轉為網域，接受空行、`#` 註解、UTF-8 BOM 與 Windows 換行；既有項目與註解保留，不提供整份取代。有無效項目時顯示行號，整批不寫入；每份清單及合併後上限為 1 MiB。取消不更動資料或上次操作結果。

確認期間若既有清單已變更，會要求重新匯入，避免覆蓋其他操作。匯入與 CLI 新增／移除共用清單鎖；使用文字編輯器直接改檔不會取得此鎖，請避免同時存檔。輸出檔不可放在設定或執行資料夾內，也不可為符號連結。外部 VPN App 管理路由時只提供匯出，不能匯入。匯入完成只代表清單已更新，不代表路由已套用。

### 萬用網域

`*.example.org` 涵蓋任意層級的子網域（`a.example.org`、`a.b.example.org`），不含 `example.org` 本身。子網域無法事先列舉，所以分流服務會：

1. 寫入 `/etc/resolver/example.org`，把該後綴的 DNS 查詢導向本機轉送器（`127.0.0.1:53535`）
2. 轉送器向 DNS 查詢（優先用 VPN 為該網域設定的 DNS，否則用系統預設），記下回應中的 IPv4；已有其他路由的 IP 會略過
3. 分流模式下，新 IP 會等路由改走 VPN 後才回應，最多等 3 秒。逾時或該 IP 被略過時仍會回應，此時第一個連線可能走直連

若新主機第一次連線慢約 2 秒，多半是 VPN 推送的 DNS（`scutil --dns` 的 resolver #1）只能經隧道連線，請把該 IPv4 加入清單。DNS 轉送器與路由在同一個 process：先加路由，再回應 DNS。學到的 IP 保留到重開機；移除萬用項目後即不再走 VPN。分流服務停止時會移除它建立的 `/etc/resolver` 檔案，既有的同名檔案不會被覆寫。

新安裝的 `hosts.txt` 預設包含 `speed.cloudflare.com`（測速）與 `api.ipify.org`（VPN 出口 IP 診斷），可直接使用相關功能。重裝不會改動既有清單；若舊版或自訂清單缺少診斷網域，可手動加入 `vpn-split add api.ipify.org`。只有確認該測試連線走 VPN 才採用結果。診斷會連線至 Cloudflare、清單中的 ipify 與受測網站，不會上傳整份清單。

## 限制

- 路由管理只支援 IPv4 point-to-point `utun`，且 VPN 建立同一介面的兩條互補 `/1` 路由，並保有非 VPN 的 default 路由。不代表所有 VPN 客戶端都相容。
- WARP 等其他路由形式可提供唯讀狀態與 VPN 測速：測速站的所有 IPv4 必須一致走同一個啟用且具有 IPv4 的 `utun`。不會只憑介面存在或 VPN App 顯示連線就判定。其路由仍由 VPN App 管理，不提供分流切換；若測速站未走隧道或路徑不一致，無法據此辨識 VPN。
- 分流依 DNS 解析後的 IP 設定路由，共用 IP 的網站可能一起走 VPN，DNS 更新也可能影響既有連線。萬用網域若指向 CDN（如 CloudFront），學到的 IP 也會讓同 CDN 的其他網站走 VPN。
- 萬用網域只攔截經系統解析器的查詢；瀏覽器自建 DNS（DoH）或自身快取的舊結果不會觸發加路由。
- 不管理 IPv6；除了萬用網域的 `/etc/resolver` 檔案外，不改 DNS 設定，不是防洩漏工具。VPN 專用 DNS 若需經隧道存取，請將其 IPv4 加入清單。
- 多 VPN 或其他路由工具可能造成衝突。修改前會記錄復原資訊；遇到衝突請先斷開 VPN，再移除分流服務，不要直接刪除 state。

## 移除與開發

```bash
vpn-split uninstall           # 移除 CLI 與選單，保留設定
vpn-split uninstall --routing # 先停用並復原路由，再移除工具
make check                    # 開發驗證：Rust、Python、shell 與 workflows
make dist                     # 產生 dist/ 下的 universal binary、checksum 與 install.sh
```

開發環境需先安裝 rustup、Python 3 與 Homebrew，再於 repo 根目錄執行：

```bash
rustup toolchain install --no-self-update # 讀取 rust-toolchain.toml（含 rustfmt/Clippy）
brew install shellcheck actionlint
python3 -m venv .venv
source .venv/bin/activate
python3 -m pip install -r requirements-dev.txt
make check
```

Rust 固定 1.96.1，Ruff 固定 0.17.8；本機與 CI 共用 `make check`。ShellCheck、Actionlint 沿用 Homebrew 當下配方，版本仍浮動；CI 的 `macos-latest`、Python 3.13 修補版與 Actions 主版本標籤也未完全固定。`Cargo.toml` 的 `rust-version = "1.85"` 不變，不代表已測試 MSRV。

若使用 rust-analyzer，另執行 `rustup component add rust-analyzer rust-src`。首次先連網執行 `CARGO_NET_OFFLINE=false rustup run 1.96.1 rust-analyzer diagnostics .`，準備標準庫分析依賴後，才能以 `CARGO_NET_OFFLINE=true` 重跑；這個不穩定 CLI 不列為 CI gate，也不等同 editor/LSP 驗證。

### 測試入口

| 命令 | 範圍 |
|---|---|
| `make check` | 本機與 CI 的完整入口，依序執行 `lint` 與 `test` |
| `make lint` | Rustfmt、Clippy、shell 語法與 ShellCheck、Ruff、兩個 workflows 的 Actionlint |
| `make test` | Rust 單元測試、建置 CLI，再執行 Python 黑箱測試 |

### 發布

發布：更新 `Cargo.toml` 的 `version`，推送 `vX.Y.Z` tag（預發布用 `vX.Y.Z-rc1`），GitHub Actions 會測試並把 `dist/` 上傳到 Releases。
