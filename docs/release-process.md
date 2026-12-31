# 发布与打包流程

## 1. 版本与最终资产

- 版本唯一来源：`Cargo.toml` 的 `[workspace.package].version`；`crates/skein-gui/tauri.conf.json` 的 `version` 与其保持一致；
- 平台范围：仅支持 Linux 与 Windows，不支持 macOS；
- GitHub Release 只发布固定清单中的 8 个构建产物与 1 个校验和文件，不发布其他附件：

  | 文件 | 平台与用途 |
  | --- | --- |
  | `skein-server-<version>-linux-x86_64` | Linux x86_64 musl 静态单文件服务器端 |
  | `skein-<version>-linux-x86_64` | Linux x86_64 musl 静态单文件客户端 CLI |
  | `skein-daemon-<version>-linux-x86_64` | Linux x86_64 musl 静态单文件客户端 daemon |
  | `skein-agent-<version>-linux-x86_64` | Linux x86_64 musl 静态单文件节点 Agent |
  | `skein-agent-<version>-windows-x86_64.exe` | Windows x86_64 节点 Agent |
  | `Skein_<version>_windows-x86_64-setup.exe` | Windows GUI NSIS 安装程序 |
  | `Skein_<version>_windows-x86_64_zh-CN.msi` | Windows GUI 简体中文 MSI 安装程序 |
  | `skein-<version>-windows-x86_64.zip` | Windows GUI 便携 ZIP |
  | `SHA256SUMS` | 上述 8 个资产的 SHA-256 校验和 |

- 不发布 `.deb`、`.tar.gz`、`en-US.msi`、`README.md`、`sbom.cdx.json`、`THIRD_PARTY_LICENSES.md`、`RELEASE_NOTES.md`、`update-manifest.json`（及其签名）或 `SHA256SUMS.asc`；
- Release 说明由 GitHub 自动生成，不作为附件上传；
- 仓库仍维护 `THIRD_PARTY_LICENSES.md` 与 `sbom.cdx.json` 供 CI 和源码审计使用，但不放入 Release 资产。

## 2. 变更前供应链检查

修改依赖后必须更新并验证：

```bash
python3 scripts/generate-supply-chain.py          # 重新生成 SBOM 与许可证清单
python3 scripts/generate-supply-chain.py --check  # CI/发布门禁
```

`THIRD_PARTY_LICENSES.md` 必须零未知许可证；`sbom.cdx.json` 为 CycloneDX 1.5。CI 另运行 `cargo audit`。这些检查不改变 Release 的最终资产清单。

## 3. Linux 发布构建

Release 流水线在 Linux 上完成前端与 Rust 检查后，使用 musl 目标构建四个 x86_64 静态单文件二进制：

```bash
VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' Cargo.toml)"
cargo build --release --locked --target x86_64-unknown-linux-musl \
  -p skein-agent -p skein-server -p skein-daemon -p skein-cli
mkdir -p dist/linux dist/linux-sidecars
install -m 0755 target/x86_64-unknown-linux-musl/release/skein-server \
  "dist/linux/skein-server-${VERSION}-linux-x86_64"
install -m 0755 target/x86_64-unknown-linux-musl/release/skein \
  "dist/linux/skein-${VERSION}-linux-x86_64"
install -m 0755 target/x86_64-unknown-linux-musl/release/skein-daemon \
  "dist/linux/skein-daemon-${VERSION}-linux-x86_64"
install -m 0755 target/x86_64-unknown-linux-musl/release/skein-agent \
  "dist/linux/skein-agent-${VERSION}-linux-x86_64"
```

原始文件名的四个二进制同时复制到 `dist/linux-sidecars/`，供 Windows 打包作为随包 Linux sidecar 使用：

```bash
for binary in skein-agent skein-server skein-daemon skein; do
  install -m 0755 "target/x86_64-unknown-linux-musl/release/${binary}" \
    "dist/linux-sidecars/${binary}"
done
```

发布前应实际运行四个二进制，确认可执行、版本输出正确，并完成最小启动/健康检查（例如 `skein --json health`）。`scripts/package-linux.sh` 仅保留用于本机生成 `.deb` 与 `.tar.gz` 调试包，不进入 Release 流水线，也不是 Release 资产来源。

## 4. Windows 打包

前置：

- Windows 10/11 x64；
- Rust stable（MSVC）、Node.js 24、`tauri` CLI v2（`npm install -g @tauri-apps/cli@^2`）；
- 可选：Windows SDK（`signtool.exe`）与代码签名证书。

```powershell
# 自动下载并 SHA-256 校验 Wintun 0.14.1
.\scripts\package-windows.ps1

# 默认经 WSL Kali 构建并随包四个 Linux sidecar
.\scripts\stage-linux-sidecars.ps1

# 预构建时需同时传入四个路径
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
2. 将 `skein-daemon.exe`、`skein.exe`、`skein-agent.exe` 以 Tauri sidecar 形式暂存（目标 triple 后缀），GUI 可在同目录发现 daemon/CLI；
3. 通过 `fetch-wintun.ps1` 固定校验 Wintun ZIP 与 `wintun/bin/amd64/wintun.dll` 的 SHA-256；打包脚本确认 Windows Agent 含内嵌 Wintun 标记，并把 `wintun.dll` 与许可证作为 Tauri resource 放入安装目录资源根；
4. 以 Tauri resource 映射把 `linux/skein-agent`、`linux/skein-server`、`linux/skein-daemon`、`linux/skein` 放入安装资源并在便携 zip 复制 `linux/` 目录；
5. `tauri build --config <override> --bundles "nsis,msi"`：
   - NSIS：`currentUser`、中英语言选择、WebView2 `downloadBootstrapper`（静默）、`deploy/windows/nsis-hooks.nsh`；
   - MSI：WiX 仅配置 `zh-CN`，`allowDowngrades=false`，不再生成 `en-US.msi`；
6. 可选 `scripts/sign-windows.ps1` 签名并 `signtool verify`，签名目标包括 GUI 安装器与独立 Windows Agent；
7. 复制便携 zip、NSIS 安装器、中文 MSI，并把 `target\release\skein-agent.exe` 复制为 `skein-agent-<version>-windows-x86_64.exe`；本地同时生成 `dist/windows/SHA256SUMS.txt` 供手工校验；
8. Release 工作流只上传 `Skein_*_windows-x86_64-setup.exe`、`Skein_*_windows-x86_64_zh-CN.msi`、`skein-*-windows-x86_64.zip` 与 `skein-agent-*-windows-x86_64.exe` 四项，本地的 `SHA256SUMS.txt` 不进入 Release；最终发布由 publish job 统一生成 `SHA256SUMS`。

Windows 原生验证记录覆盖 NSIS currentUser 安装/覆盖升级/卸载、MSI `perMachine` 安装/卸载、便携 zip、WebView2 已预装时跳过引导、Named Pipe/令牌 ACL、GUI 生命周期、本机 PTY shell、SFTP 目录列表、目标侧代理引擎与服务绑定，以及单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期。本次资产收敛后的中文 MSI 与独立 Windows Agent 需在发布前重新打包并复跑 `scripts/verify-windows-admin.ps1`；仍未在 Windows 实机验证：Wintun 跨机数据面/代理路径、WebView2 引导器真实下载安装以及 Authenticode 验签（无签名证书）。

## 5. macOS（不支持）

Skein 仅支持 Linux 与 Windows，不支持 macOS；不再提供 macOS 打包、签名或公证脚本。

## 6. GitHub Actions 发布流水线

- `.github/workflows/ci.yml`：Linux/Windows 测试与编译、脚本语法、前端 typecheck、供应链检查、`cargo audit`；
- `.github/workflows/release.yml`：tag `v*` 或手工触发；
  - `linux` job：执行前端/Rust 检查与供应链检查，构建四个 `x86_64-unknown-linux-musl` 二进制；重命名后作为 `release-linux` artifact 上传，同时把原始文件名副本作为 `linux-sidecars` artifact 上传；
  - `windows` job：下载 `linux-sidecars`，以四个预编译路径调用 `package-windows.ps1`（不依赖 WSL），可选导入 Windows PFX；仅上传 setup.exe、中文 MSI、便携 zip 与 Windows Agent 四项 `release-windows` artifact；
  - `publish` job：下载两个 artifact，按固定文件名校验并汇总到 `dist/release/`，生成只覆盖这 8 个文件的 `SHA256SUMS`，上传 `release-bundle` artifact 并创建或更新 GitHub Release。发布使用 GitHub 自动生成的说明，不生成或上传更新清单、GPG 签名、SBOM、许可证、README、deb、tar.gz 或英文 MSI。

签名 Secret 仅保留 Windows 代码签名占位（未配置时产物明确未签名）：

```text
WINDOWS_CERT_PFX_BASE64 / WINDOWS_CERT_PASSWORD
```

> 更新清单（`update-manifest.json` 及签名）仍是产品内可选更新功能的独立工具链，但不再由 Release 流水线生成，也不作为 Release 资产发布。`scripts/release.sh` 是本地 Linux 开发辅助脚本，同样不作为 GitHub Release 的资产来源。

## 7. 发布前验收

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`（Linux root/TUN 环境全量运行）
4. `npm run typecheck && npm test && npm run build`
5. `python3 scripts/generate-supply-chain.py --check`
6. 所有 `scripts/*.sh` 的 `bash -n`、`scripts/*.py` 的 `py_compile`、PowerShell 解析
7. `scripts/install-daemon.sh --unit-dir` 幂等与 `systemd-analyze verify`
8. 验证 Linux 四个 musl 二进制可执行、版本与最小启动/健康检查；Windows 打包后确认只产生 setup.exe、中文 MSI、便携 zip 与 Windows Agent；
9. 发布目录中执行 `sha256sum -c SHA256SUMS`，并确认目录内恰好是 8 个构建产物加 `SHA256SUMS`，无旧资产残留；
10. 签名密钥/证书未混入产物；可选 Windows 代码签名验签通过。

未通过或有条件通过的项目必须在发布说明中明示。
