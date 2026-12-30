# 跨平台兼容性与平台差异

Skein 通过条件编译适配 Unix Socket / Windows Named Pipe、Unix 权限 / Windows 令牌 ACL 与各平台虚拟网卡实现。未在目标平台实际运行验证的能力会明确标注，不把交叉编译或 CI 配置表述为实机验收。

## 1. 支持目标

| 平台 | 架构 | 目标版本 | 当前验证范围 |
| --- | --- | --- | --- |
| Linux | x86_64 | 主流发行版（glibc 2.31+；WebKitGTK 4.1） | 完整编译与测试、daemon / CLI / GUI（Xvfb）、OpenSSH PTY / exec / SFTP、真实 TUN、双节点直连与中继、loopback 服务代理、deb / tar.gz 构建安装 |
| Windows | x64 | Windows 10 / 11 | 原生编译与测试、NSIS / MSI / 便携 ZIP、GUI / 托盘 / 单实例 / 自启、Named Pipe DACL 与令牌 ACL、本机 PTY、`skein-agent` / `skein-server`、`--no-tun`、单机 Wintun 网卡 / IP / 路由 / MTU / metric / 清理、WinSW 服务 |
| macOS | Apple Silicon / Intel | macOS 13+ | 提供 app / DMG / pkg、LaunchAgent、签名与公证脚本及 CI 入口；**0.1.1 暂不提供 macOS 安装包**；Rust 网络与 Agent 代码路径经过交叉编译检查，**尚未在 macOS 原生环境运行或安装** |
| WSL | x86_64 Linux | Windows 10 / 11 的 WSL 2 | 已验证 Linux daemon 安装与启动、回环 TCP IPC、GUI 连接 WSL 守护进程、WSL 内 OpenSSH SFTP 与双节点转发 |

Windows 仍未在真实机器验证的重点项：跨机 Wintun 数据面 / 转发、跨机 `loopback_proxy`、WebView2 引导器真实下载安装以及 Authenticode 签名。macOS 仍未验证：原生安装、托盘、utun、Keychain、签名与公证；0.1.1 暂不发布 macOS 安装包。

## 2. 数据目录与 IPC 端点

数据目录与端点由 `skein_ipc::AppPaths::resolve` 统一解析，优先级如下：

1. 显式 `--data-dir`；
2. 环境变量 `SKEIN_DATA_DIR`；
3. 平台 `ProjectDirs` 数据目录（`dev.Skein.Skein`）。

| 平台 | 常见数据目录 | 默认 IPC 端点 | 权限与备注 |
| --- | --- | --- | --- |
| Linux | `~/.local/share/skein` | `<data_dir>/run/daemon.sock` | 数据目录 `0700`，Socket / 令牌 / 数据库 `0600`；Unix Socket 路径过长时会提示改用 `--ipc` |
| macOS | `~/Library/Application Support/dev.Skein.Skein` | `<data_dir>/run/daemon.sock` | 与 Linux 共用 Unix Socket 实现与权限模型 |
| Windows | `%APPDATA%\Skein\Skein\data` | `\\.\pipe\skein-<data_dir SHA-256 前 16 hex>` | Named Pipe 使用当前用户 DACL 与 `PIPE_REJECT_REMOTE_CLIENTS`；无 Socket 文件 |

可用 `--ipc` 或 `SKEIN_IPC_ENDPOINT` 覆盖端点。WSL 中的 Linux daemon 可显式使用 `tcp://127.0.0.1:<port>`，仅绑定回环地址，并继续使用令牌与 HMAC 双向认证。

兼容说明：旧数据目录变量 `VELA_DATA_DIR` / `VELA_IPC_ENDPOINT` 与其他旧环境变量名仍作为 deprecated 回退读取，`SKEIN_*` 始终优先。默认数据目录迁移与显式目录内 `vela.db` → `skein.db` 就地迁移均保留旧文件、使用进程间锁并保持幂等。

## 3. 功能与平台依赖

| 能力 | Linux | macOS | Windows |
| --- | --- | --- | --- |
| daemon 单实例锁 | 文件锁 | 文件锁 | 文件锁 |
| 本地 IPC 传输 | Unix Domain Socket | Unix Domain Socket | Named Pipe |
| IPC 对端身份与权限 | `SO_PEERCRED` UID 校验、`0600` / `0700` | 同 Linux | 当前用户 SID DACL、`PIPE_REJECT_REMOTE_CLIENTS`、HMAC 握手 |
| 令牌文件权限 | `0600`，拒绝非普通文件 / 符号链接 | 同 Linux | 仅当前用户 DACL（禁用继承），读取时重新校验 ACE |
| SSH 与远程 PTY | 已用真实 OpenSSH 验证 | 同一实现，待原生验证 | 同一实现；未做真实 sshd PTY 端到端 |
| 本机 PTY shell | Unix `openpty` 代码路径 | Unix `openpty` 代码路径，待原生验证 | ConPTY 已原生验证：默认 PowerShell、显式 `cmd.exe`、resize、关闭、审计与事件 |
| SFTP 与目录浏览 | 流式分块、校验、续传、目录列表均已验证 | 同一实现，待原生验证 | 目录列表契约、前端目录浏览与代理转发单测通过；真实 sshd / SFTP 端到端未做 |
| 代理与跳板 | SOCKS5 / HTTP CONNECT、多跳 ProxyJump 已验证 | 同一实现，待原生验证 | 同一实现，未做真实代理 / 跳板端到端 |
| 凭据保险库 | OS Secret Service 优先 + 0600 加密文件后备 | macOS Keychain 优先 + 0600 文件后备 | Credential Manager 优先 + 0600 文件后备 |
| 终端编码 | UTF-8、GBK、GB18030、Big5、Shift_JIS、EUC-JP、Latin-1、Windows-1252 | 同一实现 | 同一实现；本机 PTY 默认 UTF-8 |
| 虚拟网卡 | TUN `/dev/net/tun`，真实测试通过 | utun 代码路径与交叉检查，未实机 | Wintun 0.14.1 动态加载；单机适配器 / IP / 路由 / MTU / metric / 清理已验证，跨机数据面未实机 |
| 虚拟网卡权限 | `CAP_NET_ADMIN` 或 root | 管理员授权（后续可评估 Network Extension） | 安装 Wintun 驱动 / 服务通常需要管理员；服务模式应遵循最小权限 |
| Agent / Server | 协调、中继、部署、配额均已验证 | 代码路径交叉检查，运行待验证 | `skein-server init/run`、健康 / 指标 / 令牌、`skein-agent` 入网、内嵌节点 `--no-tun` 双节点直连已验证 |
| 目标侧 `127.0.0.1` 代理 | 真实 TUN / netns 双节点场景已验证 | 同一实现，待原生验证 | TCP / UDP 回环转发单测与契约通过；真实 Wintun 跨机代理未实机 |
| 系统服务 | systemd user / system 模板与 `install-daemon.sh` | LaunchAgent 模板与脚本，未实机 | WinSW 模板与 `install-daemon.ps1`；服务安装 / 启动 / 状态 / 卸载已验证 |
| 安装包 | `package-linux.sh` 生成 deb 与 tar.gz；RPM / AppImage 仅模板 | app / DMG / pkg 与签名公证脚本模板，未实机 | NSIS currentUser、MSI perMachine、便携 ZIP 已构建并验证；当前未签名 |
| 桌面自启 | XDG autostart | LaunchAgent | `HKCU\...\Run\Skein`，已验证 |
| GUI 与托盘 | WebKitGTK + AppIndicator / StatusNotifier | WKWebView + 菜单栏托盘，待原生验证 | WebView2 + 系统托盘；窗口、单实例、关闭到托盘、`--minimized` 已验证 |

## 4. 构建依赖

### 通用

- Rust 稳定工具链；workspace 最低支持 `rust-version = "1.92"`。
- Node.js 24 与 npm，用于构建和测试 `crates/skein-gui/frontend`。
- C 编译器与 `pkg-config`：`rusqlite` 以 bundled 模式编译 SQLite。
- `Cargo.lock` 与前端 `package-lock.json` 均纳入版本管理，保证可复现构建。

### Linux

```bash
sudo apt-get install -y build-essential pkg-config libssl-dev \
  libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev \
  libayatana-appindicator3-dev libxdo-dev file
```

- 无显示器环境可用 `xvfb-run` 启动 GUI 冒烟测试；容器或 root 下 WebKit 可能需要 `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1` 与 `WEBKIT_DISABLE_DMABUF_RENDERER=1`，仅建议用于测试。
- TUN 需要 `/dev/net/tun` 与 `CAP_NET_ADMIN`（或 root）；生产环境建议使用专用用户与 capability。

### macOS

- Xcode Command Line Tools、Rust 稳定工具链与 Node.js 24。
- Tauri 使用系统 WKWebView；utun 创建与路由修改需要管理员权限。
- 正式分发需要 Developer ID 签名与公证；仓库提供本机脚本与 CI 检查，但当前未在原生环境完成验证，0.1.1 暂不提供 macOS 安装包。

### Windows

- Rust MSVC 工具链（`x86_64-pc-windows-msvc`）与 Visual Studio Build Tools（C++）。
- Tauri 2 使用系统 WebView2 Runtime；Windows 10 缺省时由安装程序引导安装。
- Windows 打包脚本会下载并校验固定哈希的 Wintun 运行库，并默认通过 WSL 构建随包 Linux sidecar；也可显式跳过或传入预构建路径。

## 5. 文件权限与安全差异

- Unix：`AppPaths::ensure_directories` 将数据目录与 `run/` 设为 `0700`，Socket 与令牌设为 `0600`；读取令牌时拒绝组 / 其他用户权限位，并通过 `SO_PEERCRED` 校验同 UID。
- Windows：Named Pipe 创建时构造仅当前用户的显式 DACL，并设置 `PIPE_REJECT_REMOTE_CLIENTS`；令牌文件在创建时禁用继承并仅授予当前用户，读取时重新检查所有允许 ACE。数据库文件 ACL 依赖用户数据目录本身，当前未额外枚举校验。
- macOS 与 Linux 共享 Unix 传输代码与权限模型。
- 所有平台都默认要求本地 IPC 认证；WSL 回环 TCP 仅在显式配置后启用，并拒绝非回环对端。

## 6. 平台行为差异

1. **路径长度**：Unix Socket 路径存在长度上限；长用户名或较深目录可改用 `--ipc` 指定短路径。
2. **换行与 ConPTY**：协议与 JSON 统一使用 `\n`；Windows 本机 PTY 使用 ConPTY，daemon 会处理启动时的 `ESC[6n` 光标位置查询，避免无终端客户端卡住。
3. **信号与关闭**：Unix 处理 `Ctrl-C` 与 `SIGTERM`；Windows 处理 `Ctrl-C`，WinSW 服务模式通过服务控制管理器触发优雅关闭。
4. **命名管道**：管道名由数据目录绝对路径哈希派生，避免不同数据目录冲突；`first_pipe_instance` 防止同目录双 daemon。
5. **托盘**：Linux 依赖桌面环境的 StatusNotifier / AppIndicator 支持；托盘不可用时可再次启动 GUI 激活已有实例。
6. **终端编码**：编码由统一 Rust 层处理，不依赖系统区域设置；`session read` 保证字符边界，`session send` 拒绝不可映射字符。
7. **虚拟网卡路由**：各平台只添加虚拟网段路由，不修改默认路由。Linux 使用 `ip addr` / `ip route`，Windows 使用 Wintun + PowerShell 网络命令，macOS 使用 `ifconfig` / `route`。
8. **本地转发**：`skein-core::forward` 使用 Tokio 跨平台 TCP / UDP 套接字，默认只监听 `127.0.0.1`；实际拨号目标虚拟 IP 依赖虚拟网卡路由，要求本地与目标节点均启用虚拟网卡。

## 7. 验证范围与 CI

本地验证命令：

```bash
npm test --prefix crates/skein-gui/frontend
npm run typecheck --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/generate-supply-chain.py --check
```

CI 配置：

- `.github/workflows/ci.yml`：Linux 执行前端检查、脚本语法检查、fmt、clippy、全量测试、供应链一致性与 `cargo audit`；Windows / macOS（`macos-15`）执行前端检查、跨平台编译与可移植单测。
- `.github/workflows/release.yml`：Linux/Windows 构建与打包（0.1.1 暂不发布 macOS），可选导入 Windows 签名证书、Ed25519 更新签名密钥与 GPG 密钥，汇总产物、生成 `update-manifest.json` 与 `SHA256SUMS` 后创建 Release。

真实 OpenSSH、TUN 与网络命名空间测试依赖 Linux 权限与环境；缺少条件时按测试设计跳过。CI 配置与脚本模板不能替代真实机器上的平台验收。
