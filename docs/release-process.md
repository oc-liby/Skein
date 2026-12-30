# 发布与打包流程

## 1. 版本与产物

- 版本唯一来源：`Cargo.toml` 的 `[workspace.package].version`；`crates/skein-gui/tauri.conf.json` 的 `version` 与其保持一致；
- 发布说明：`docs/releases/v<version>.md`，打包时复制为 `RELEASE_NOTES.md`；
- 产物命名：
  - Linux：`skein_<version>_<deb-arch>.deb`、`skein-<version>-linux-<arch>.tar.gz`；
  - Windows：NSIS `.exe`、MSI `.msi`、`skein-<version>-windows-x64.zip`；
  - macOS：`skein-<version>-macos-<arch>.dmg`、`skein-<version>-macos-<arch>.pkg`（本机脚本保留；0.1.1 暂不发布）；
- 每个发布目录生成 `SHA256SUMS`、`update-manifest.json`（可选 `.sig`）、`sbom.cdx.json`、`THIRD_PARTY_LICENSES.md`、`README.md`、`RELEASE_NOTES.md`。

## 2. 变更前供应链检查

修改依赖后必须更新并验证：

```bash
python3 scripts/generate-supply-chain.py          # 重新生成 SBOM 与许可证清单
python3 scripts/generate-supply-chain.py --check  # CI/发布门禁
```

`THIRD_PARTY_LICENSES.md` 必须零未知许可证；`sbom.cdx.json` 为 CycloneDX 1.5。CI 另运行 `cargo audit`。

## 3. 本机 Linux 构建与打包

```bash
npm ci --prefix crates/skein-gui/frontend
./scripts/package-linux.sh
```

脚本执行：

1. 构建前端；
2. `cargo build --release --locked -p skein-gui -p skein-daemon -p skein-cli -p skein-agent -p skein-server`；
3. 组装 Debian 根目录：`/usr/bin` 五个二进制、desktop 文件、图标、systemd user unit、安装/备份/验证工具、README/SBOM/许可证/docs；
4. `dpkg-deb --root-owner-group --build` 产出 `.deb`；
5. 组装便携 `tar.gz`；
6. 生成 `dist/linux/SHA256SUMS`。

手动安装验证：

```bash
dpkg-deb --info dist/linux/skein_0.1.1_amd64.deb
dpkg-deb --contents dist/linux/skein_0.1.1_amd64.deb | head
sudo dpkg -i dist/linux/skein_0.1.1_amd64.deb
skein-daemon --version
# GUI 不提供 --help；用 xvfb-run 启动并确认 IPC/托盘初始化
xvfb-run -a timeout 8s skein-gui || true
```

实际安装与启动结果应在发布前按本文流程重新记录，并对未通过项在发布说明中明示。

## 4. Windows 打包

前置：

- Windows 10/11 x64；
- Rust stable（MSVC）、Node.js 24、`tauri` CLI v2（`npm install -g @tauri-apps/cli@^2`）；
- 可选：Windows SDK（`signtool.exe`）与代码签名证书。

```powershell
# 自动下载并 SHA-256 校验 Wintun 0.14.1
.\scripts\package-windows.ps1

# 默认经 WSL Kali 构建并随包四个 Linux sidecar（预构建时需同时传入四个路径）
.\scripts\stage-linux-sidecars.ps1
.\scripts\stage-linux-sidecars.ps1 `
  -AgentBinary C:\path\skein-agent -ServerBinary C:\path\skein-server `
  -DaemonBinary C:\path\skein-daemon -CliBinary C:\path\skein

# 自备 Wintun / 离线
.\scripts\package-windows.ps1 -WintunDll C:\deps\wintun.dll

# 签名（环境变量 SKEIN_WINDOWS_CERT_THUMBPRINT）
$env:SKEIN_WINDOWS_CERT_THUMBPRINT = "<thumbprint>"
.\scripts\package-windows.ps1
```

脚本流程：

1. 构建前端与 release 二进制；默认调用 `stage-linux-sidecars.ps1` 经 WSL 构建 `x86_64-unknown-linux-musl` 的 `skein-agent`/`skein-server`/`skein-daemon`/`skein` 到 gitignore 的 `crates/skein-gui/tauri-resources/linux/`，同时传入四个预构建路径时跳过 WSL（`-SkipLinuxSidecars` 可跳过）；
2. 将 `skein-daemon.exe`、`skein.exe` 以 Tauri sidecar 形式暂存（目标 triple 后缀），GUI 可在同目录发现 daemon/CLI；
3. 通过 `fetch-wintun.ps1` 固定校验 Wintun ZIP 与 `wintun/bin/amd64/wintun.dll` 的 SHA-256；以 Tauri resource 映射放到安装目录资源根（可执行文件同目录），`LoadLibraryW("wintun.dll")` 可命中；
4. 以 Tauri resource 映射把 `linux/skein-agent`、`linux/skein-server`、`linux/skein-daemon`、`linux/skein` 放入安装资源并在便携 zip 复制 `linux/` 目录；
5. `cargo/tauri build --config <override> --bundles nsis,msi`：
   - NSIS：`currentUser`、中英语言选择、WebView2 `downloadBootstrapper`（静默）、`deploy/windows/nsis-hooks.nsh`；
   - MSI：WiX `en-US`/`zh-CN`，`allowDowngrades=false`；
6. 可选 `scripts/sign-windows.ps1` 签名并 `signtool verify`；
7. 生成便携 zip 与 `dist/windows/SHA256SUMS.txt`。

Windows 原生已验证：`.\scripts\package-windows.ps1` 产出 NSIS/MSI/便携 zip 与 SHA256SUMS、NSIS currentUser 安装/覆盖升级/卸载、便携 zip、WebView2 已预装时跳过引导、Named Pipe/令牌 ACL、GUI 生命周期、本机 PTY shell、SFTP 目录列表、目标侧代理引擎与服务绑定，以及单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期与 MSI `perMachine` 安装/卸载。仍未在 Windows 实机验证：Wintun 跨机数据面/代理路径、WebView2 引导器真实下载安装以及 Authenticode 验签（无签名证书）。

## 5. macOS 打包

> 当前 0.1.1 不发布 macOS 安装包：GitHub Release 流水线不含 macOS job，`macos-15` CI 仅做编译与测试健康检查；以下本机打包与签名/公证脚本保留，待原生验证完成后再恢复发布。

前置：

- macOS 13+、Xcode Command Line Tools、Rust stable、Node.js 24、`tauri` CLI v2。

```bash
npm install -g @tauri-apps/cli@^2
./scripts/package-macos.sh

# 签名/公证（可选但生产必须）
APPLE_SIGNING_IDENTITY="Developer ID Application: ..." \
APPLE_INSTALLER_IDENTITY="Developer ID Installer: ..." \
APPLE_NOTARY_PROFILE="skein-notary" \
./scripts/package-macos.sh
```

脚本流程：

1. 构建前端与 release 二进制；
2. 暂存 `skein-daemon`、`skein` sidecar；
3. `tauri build --bundles app` 生成签名前 `.app`（内含 sidecar）；
4. 可用时 `scripts/sign-macos.sh` 执行 `codesign --options runtime --timestamp`；
5. `hdiutil` 生成 DMG（签名后的 app + Applications 链接）；
6. `pkgbuild` 生成 PKG：`/Applications/Skein.app`、`/usr/local/bin/{skein,skein-daemon,skein-agent,skein-server}`、`/Library/LaunchAgents/dev.skein.daemon.plist`、文档；
7. 可用时签名/公证 DMG 与 PKG；
8. 生成 `dist/macos/SHA256SUMS`。

注意：`scripts/sign-macos.sh` 在缺少签名身份时会明确警告并跳过；`REQUIRE_SIGNING=1` 可强制失败。真实 Apple Developer ID 签名与 notarization 未在本机验证。

## 6. 一键发布与 CI

本机/CI 均可运行：

```bash
./scripts/release.sh                 # 测试 + 当前平台打包 + 校验和 + 更新清单
./scripts/release.sh --skip-tests    # 已跑过测试时
SKEIN_UPDATE_SIGNING_KEY=/secure/key.pem ./scripts/release.sh --skip-tests
```

GitHub Actions：

- `.github/workflows/ci.yml`：Linux/Windows/macOS（`macos-15`）测试与编译、脚本语法、前端 typecheck、供应链检查、`cargo audit`；
- `.github/workflows/release.yml`：tag `v*` 或手工触发；当前 0.1.1 仅构建/测试/打包并发布 Linux 与 Windows（macOS 暂不发布，workflow 不含 macOS job）；`linux` job 额外构建 `x86_64-unknown-linux-musl` 的四个 sidecar 作为 `linux-sidecars` artifact，`windows` job 下载后以四个预编译路径调用 `package-windows.ps1`（不依赖 WSL）；可选导入 Windows PFX；publish job 仅汇总 `release-linux`/`release-windows` artifact、生成 `update-manifest.json`、可选 Ed25519/GPG 签名、上传 artifact 并创建 Release（手工触发是否 draft 由 `draft` 输入控制；缺少 `docs/releases/v<version>.md` 时由 GitHub 自动生成发布说明）。

签名 Secret 占位（仅在仓库 Secrets 配置后生效；未配置时产物明确未签名）：

```text
WINDOWS_CERT_PFX_BASE64 / WINDOWS_CERT_PASSWORD
SKEIN_UPDATE_SIGNING_KEY_PEM
SKEIN_GPG_PRIVATE_KEY / SKEIN_GPG_KEY_ID
```

> 当前 0.1.1 发布流水线不读取 macOS 签名证书；本机 macOS 打包脚本使用 `APPLE_SIGNING_IDENTITY`、`APPLE_INSTALLER_IDENTITY`、`APPLE_NOTARY_PROFILE`（或 `APPLE_ID`/`APPLE_TEAM_ID`/`APPLE_APP_PASSWORD`）环境变量。

> GitHub Actions 与发布脚本中的签名相关变量使用 `SKEIN_*` 命名；发布前需在仓库 Secrets 配置对应名称，旧 `VELA_*` 变量不再被流水线读取。

## 7. 发布前验收

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`（Linux root/TUN 环境全量运行）
4. `npm run typecheck && npm test && npm run build`
5. `python3 scripts/generate-supply-chain.py --check`
6. 所有 `scripts/*.sh` 的 `bash -n`、`scripts/*.py` 的 `py_compile`、PowerShell 解析
7. `scripts/install-daemon.sh --unit-dir` 幂等与 `systemd-analyze verify`
8. Linux deb/tar 构建、安装、启动、`skein health`、GUI Xvfb 冒烟
9. `verify-update.py` 正/负向测试（签名通过、篡改资产拒绝）
10. 签名密钥/证书未混入产物；更新清单与 `SHA256SUMS` 校验通过

未通过或有条件通过的项目必须在发布说明中明示。
