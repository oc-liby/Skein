<p align="center">
  <img src="docs/images/logo.png" alt="Skein logo" width="96">
</p>

# Skein

Skein 是一个支持 Windows 与 Linux 的 SSH 管理器，提供虚拟局域网、P2P 打洞与内网穿透能力。仓库包含桌面客户端、本地 CLI、常驻守护进程、目标节点程序，以及可自行部署的协调/中继服务器。

本地控制面以 `skein-daemon` 为中心：GUI 与 CLI 通过本机 IPC 共用同一套 RPC、事件和资源状态，不直接访问 SQLite。网络面由用户自行部署 `skein-server`，目标机运行 `skein-agent`；客户端不内置公共服务器地址，SSH、终端、SFTP、凭据和桌面管理可以独立使用。

[系统架构](#系统架构) · [功能](#功能) · [下载与安装](#下载与安装) · [快速开始](#快速开始) · [界面](#界面) · [从源码构建](#从源码构建) · [当前限制](#当前限制) · [安全](#安全) · [文档](#文档) · [许可证](#许可证)

## 系统架构

```text
桌面 GUI / 本机 CLI
        │
        │ 本地 IPC：Unix Domain Socket / Windows Named Pipe
        │ WSL：回环 TCP（自动发现端点）+ 令牌 HMAC 双向认证
        ▼
  skein-daemon ── SQLite / 凭据保险库 / 事件总线 / operation
        │
        ├── skein-core：SSH、PTY、SFTP、转发策略与领域逻辑
        └── skein-network：身份、证书、QUIC、中继、TUN / Wintun

  skein-agent ── 主动出站连接 ──► skein-server
                                   协调 / 中继兜底 / 管理面 / 健康与指标
```

本地控制面采用常驻 daemon，而不是让 GUI 和 CLI 各自维护状态或直接写数据库。`skein-daemon` 持有单个 SQLite 数据库、凭据保险库、SSH/PTY/SFTP 会话、虚拟网络与转发状态，并通过事件总线向订阅者广播变更。WSL 场景使用回环 TCP IPC：daemon 把端点发布到 `<data_dir>/run/wsl-ipc.endpoint`，CLI 未显式指定时自动发现（也可用 `--ipc` 显式指定），认证方式不变。

网络面由用户自建服务器组成。`skein-agent` 主动出站注册并维持连接，节点之间优先尝试 QUIC 直连；直连失败时回退中继，中继路径仍有节点到节点的内层 TLS 1.3 加密。`skein-server` 负责协调、中继兜底、Admin mTLS 管理、健康检查、指标与配额。

| 组件 / 二进制 | 运行位置 | 职责 |
| --- | --- | --- |
| `skein-gui` | 本机桌面 | Tauri 2 窗口、系统托盘，以及终端、SFTP、虚拟局域网和转发界面 |
| `skein-daemon` | 本机 | 控制面守护进程，持有 SQLite、保险库、SSH/PTY/SFTP、虚拟网络与转发状态 |
| `skein` | 本机 CLI | 连接本机或 WSL daemon，输出人类可读文本、JSON 或 NDJSON |
| `skein-agent` | 目标机 | 节点身份、虚拟网卡、直连/中继状态机，以及目标侧 `127.0.0.1` 服务代理 |
| `skein-server` | 用户自部署服务器 | 节点协调、中继、配额、Admin mTLS 管理面、健康检查与指标 |

Workspace 划分为 10 个 crate：

| Crate | 职责 |
| --- | --- |
| `skein-types` | 资源 ID、错误码、RPC、事件、配置与网络契约 |
| `skein-core` | SSH、SFTP、PTY、代理/跳板、转发引擎与领域服务 |
| `skein-store` | SQLite v12 迁移、WAL、事务、审计、事件、设置与仓储实现 |
| `skein-ipc` | 本地 IPC 帧格式、握手、HMAC 认证、Unix Socket 与 Windows Named Pipe |
| `skein-network` | 节点身份、Node CA / Admin CA、票据、QUIC/TLS、UDP mux、TUN / Wintun |
| `skein-daemon` | 常驻进程、RPC 分发、事件总线、operation 管理、保险库与 SSH 会话恢复 |
| `skein-cli` | 本地 CLI（二进制名 `skein`），提供文本与结构化 JSON 输出 |
| `skein-agent` | 目标机节点程序：入网、直连/中继、虚拟网卡与服务代理 |
| `skein-server` | 自部署协调/中继服务器、管理面、可观测性与运维控制面 |
| `skein-gui` | Tauri 2 桌面壳与 Vite + React + TypeScript + xterm.js 前端 |

依赖方向上，GUI 与 CLI 通过 `skein-types` 和 `skein-ipc` 访问 daemon，GUI 另依赖 Tauri 与桌面更新所需加密原语。`skein-daemon` 是唯一同时装配 `skein-core`、`skein-store` 和 `skein-ipc` 的进程；`skein-agent` 与 `skein-server` 不依赖桌面 daemon 和 `skein-store`，其中 `skein-server` 使用独立的服务器状态存储。

更详细的进程拓扑、信任边界、数据流与恢复策略见 [总体架构](docs/architecture.md)，IPC 细节见 [本地 IPC 契约](docs/ipc-contract.md)，节点协议见 [节点、协调与中继协议](docs/agent-relay-protocol.md)。

## 功能

- SSH 与终端：主机、分组、标签、搜索与不含秘密的导入导出；支持 `ProxyJump` 多跳、SOCKS5 / HTTP CONNECT 代理、算法偏好、超时、保活与自动重连。远程 SSH PTY 和本机 PTY 使用同一套会话接口，支持多标签、同主机多会话、xterm.js、编码转换、输出环形缓冲、窗口 resize、断线重连和 SSH 会话检查点恢复。
- 主机身份校验：支持 `strict`、`accept_new`、`insecure`、固定主机密钥指纹，以及 `known_hosts` 中的 `@cert-authority` / `@revoked` 主机证书校验。
- SFTP：远端目录浏览、流式上传/下载、进度与取消、SHA-256 校验、限速、基于前缀校验的断点续传和传输历史。
- 凭据保险库：优先使用 OS Keychain，不可用时回退到受保护的本地加密文件；每条凭据使用独立 DEK 和 XChaCha20-Poly1305 信封加密。数据库、日志、事件与 RPC 响应只保存 `credential_ref` 和元数据，秘密仅从 stdin 单向写入。
- 虚拟局域网：Ed25519 节点身份、Node CA / Admin CA 分离、一次性注册令牌、P2P 打洞与 QUIC 直连优先、中继回退、节点间内层 TLS 1.3、NAT 探测、路径状态与延迟/抖动/吞吐指标。
- P2P 内网穿透：将本机回环端口映射到虚拟局域网节点的服务端口，支持 TCP / UDP、目标地址与端口策略、`target_binding`、目标节点 `127.0.0.1` 显式代理白名单、状态恢复和流量历史。
- 远程主机与 WSL（Windows）：自动发现 WSL 发行版，使用随包 Linux 客户端安装或更新 `skein-daemon` / `skein` 并控制启停；可在本机与 WSL daemon 间同步凭据、SSH 主机配置和服务器配置。
- CLI：`skein` 提供结构化 JSON、稳定错误码、资源 ID、异步 operation、事件订阅与游标重放、dry-run、幂等键、批量操作、审计导出与脱敏诊断，便于脚本和 AI 工具调用。
- 桌面集成：Tauri 2 窗口与托盘、单实例激活、关闭到托盘、窗口位置与尺寸保持、开机自启、daemon 检测与启动、中英文切换、浅色/深色/跟随系统主题；前端资源本地打包，不依赖 CDN。
- 自部署服务器：`skein-server` 支持单实例 `quickstart`、多实例弱状态共享（SQLite / 内存 / Redis / etcd）、月周期配额、区域感知中继调度、热加载、灰度、排水、证书与票据轮换、Prometheus 指标和 OTLP/HTTP 追踪。

## 下载与安装

最新版本见 [GitHub Releases](https://github.com/oc-liby/Skein/releases/latest)。当前版本为 `0.1.2`，Release 只包含以下 8 个构建产物和 `SHA256SUMS`：

| 文件 | 平台与用途 |
| --- | --- |
| `skein-server-0.1.2-linux-x86_64` | Linux x86_64 musl 静态单文件，协调/中继服务器 |
| `skein-0.1.2-linux-x86_64` | Linux x86_64 musl 静态单文件，客户端 CLI |
| `skein-daemon-0.1.2-linux-x86_64` | Linux x86_64 musl 静态单文件，客户端 daemon |
| `skein-agent-0.1.2-linux-x86_64` | Linux x86_64 musl 静态单文件，节点 Agent |
| `skein-agent-0.1.2-windows-x86_64.exe` | Windows x86_64 节点 Agent，内置 Wintun |
| `Skein_0.1.2_windows-x86_64-setup.exe` | Windows GUI NSIS 安装程序，默认当前用户安装，可选简体中文或英文 |
| `Skein_0.1.2_windows-x86_64_zh-CN.msi` | Windows GUI 简体中文 MSI，机器级安装，适合受管设备 |
| `skein-0.1.2-windows-x86_64.zip` | Windows GUI 便携 ZIP，包含 Windows 可执行文件、运行资源和 Linux sidecar |
| `SHA256SUMS` | 上述 8 个构建产物的 SHA-256 校验和 |

### Linux

Linux Release 只提供四个 x86_64 musl 静态单文件，不发布 `.deb`、`.tar.gz`、RPM、AppImage 或 Linux GUI 安装包。下载后按需安装：

```bash
chmod +x skein-daemon-0.1.2-linux-x86_64 skein-0.1.2-linux-x86_64 \
  skein-server-0.1.2-linux-x86_64 skein-agent-0.1.2-linux-x86_64
sudo install -m 0755 skein-daemon-0.1.2-linux-x86_64 /usr/local/bin/skein-daemon
sudo install -m 0755 skein-0.1.2-linux-x86_64 /usr/local/bin/skein
sudo install -m 0755 skein-server-0.1.2-linux-x86_64 /usr/local/bin/skein-server
sudo install -m 0755 skein-agent-0.1.2-linux-x86_64 /usr/local/bin/skein-agent
```

`scripts/package-linux.sh` 仅用于本机生成 `.deb` / `.tar.gz` 调试包，不进入 Release。systemd 用户/系统服务、数据目录、升级和卸载说明见 [安装、启动与卸载](docs/installation.md)。

### Windows

NSIS 安装程序默认按当前用户安装，MSI 为 `zh-CN` 机器级安装；便携 ZIP 解压后可直接运行。Windows 安装包和便携 ZIP 同时携带 `skein-daemon.exe`、`skein.exe`、`skein-agent.exe` 和 `linux/` sidecar。

当前 Windows `0.1.2` 构建产物未进行 Authenticode 签名，首次运行时可能出现 SmartScreen 提示。发布页统一提供 `SHA256SUMS`，下载后先校验文件完整性：

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

Windows 安装、自启、卸载和 WSL sidecar 说明见 [安装、启动与卸载](docs/installation.md)。

## 快速开始

以下步骤从源码运行。需要 Rust 1.92+ 与 Node.js 24；平台依赖见 [环境要求](#环境要求)。

先构建前端与 Rust workspace：

```bash
npm ci --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend
cargo build --workspace
```

启动 daemon 和桌面客户端：

```bash
# 终端 A
./target/debug/skein-daemon --data-dir /tmp/skein-demo

# 终端 B
SKEIN_DATA_DIR=/tmp/skein-demo ./target/debug/skein-gui
```

Windows 下可执行文件为 `target\debug\skein-daemon.exe` 与 `target\debug\skein-gui.exe`，可用 `$env:SKEIN_DATA_DIR = "C:\path\to\skein-demo"` 指向同一数据目录。

CLI 始终通过本地 IPC 操作运行中的 daemon：

```bash
SKEIN="target/debug/skein --data-dir /tmp/skein-demo --json"

$SKEIN health
$SKEIN host list
$SKEIN credential list
$SKEIN diagnose
```

秘密类操作只从 stdin 单向写入，不会通过命令行参数或 JSON 响应回显：

```bash
read -rsp "SSH password: " SKEIN_SECRET; echo
printf '%s' "$SKEIN_SECRET" | $SKEIN credential import \
  --kind ssh-password --label "示例主机"
unset SKEIN_SECRET
```

命令树、JSON 字段、错误码与 AI 调用建议见 [CLI 与 AI 操作指南](docs/cli-ai-guide.md) 和 [本地 CLI 契约](docs/cli-contract.md)。

### 自部署协调与中继

客户端不内置公共服务器。可用零参数快速启动在本机或服务器上创建一套协调 + 中继实例：

```bash
./target/debug/skein-server quickstart

# 后台运行，日志写入数据目录
./target/debug/skein-server --json quickstart --background
```

随后在 GUI 的“虚拟局域网”页面添加服务器，或从 SSH 主机执行部署。多实例、证书轮换、排水、区域调度、Compose 与 Kubernetes 清单见 [自部署与运维手册](docs/deployment.md)。

## 界面

截图使用当前界面和示例数据：

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.png">
    <img alt="Skein 桌面客户端总览" src="docs/images/hero-light.png" width="92%">
  </picture>
</p>

| SSH 连接与终端 | 虚拟局域网 |
| --- | --- |
| <img src="docs/images/ssh-hosts.png" alt="Skein SSH 连接工作区：主机列表、终端标签与文件浏览面板" width="100%"> | <img src="docs/images/virtual-lan.png" alt="Skein 虚拟局域网页面：多服务器列表与节点目录" width="100%"> |
| P2P 内网穿透 | 远程主机与 WSL |
| <img src="docs/images/p2p-forward.png" alt="Skein P2P 内网穿透页面：三步创建与连接参数" width="100%"> | <img src="docs/images/remote-hosts.png" alt="Skein 远程主机页面：WSL 发行版发现与 Linux 客户端控制" width="100%"> |

SSH 工作区包含主机搜索、多会话终端和可折叠的 SFTP 文件浏览面板；虚拟局域网与 P2P 页面管理服务器、节点目录、小网组和本机转发规则。

## 从源码构建

### 环境要求

| 依赖 | 要求 |
| --- | --- |
| Rust | 稳定工具链，workspace 最低支持 `rust-version = "1.92"`；Linux Release 构建另需 `musl-tools` 与 `x86_64-unknown-linux-musl` 目标 |
| Node.js / npm | Node.js 24 与 npm，用于构建和测试桌面前端 |
| Linux 构建依赖 | `build-essential`、`pkg-config`、`libssl-dev`、`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`librsvg2-dev`、`libayatana-appindicator3-dev`、`libxdo-dev`、`file` |
| Windows 构建依赖 | Visual Studio 2022 / Build Tools（MSVC）、Windows SDK、WebView2 Runtime；打包另需 Tauri CLI 2（`npm install -g @tauri-apps/cli@^2`） |
| 虚拟网卡 | Linux TUN 需要 `/dev/net/tun` 与 `CAP_NET_ADMIN`（或 root）；Windows 安装 Wintun 驱动/服务通常需要管理员权限 |
| 项目内打包脚本 | `dpkg-deb`、`tar` 仅用于本机调试脚本 `scripts/package-linux.sh`，不用于 Release；Windows 打包脚本默认下载并校验 Wintun 0.14.1，并可经 WSL 构建 Linux sidecar |

### 构建与检查

```bash
# 前端
npm ci --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend
npm run typecheck --prefix crates/skein-gui/frontend
npm test --prefix crates/skein-gui/frontend

# Rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
cargo test --workspace

# 第三方许可证与 SBOM 一致性
python3 scripts/generate-supply-chain.py --check
```

CI 在 Linux 上执行前端检查、脚本语法检查、`cargo fmt`、`cargo clippy`、workspace 测试、供应链一致性和 `cargo audit`；在 Windows 上执行前端检查、`cargo check --workspace --all-targets` 和可移植单测子集。真实 OpenSSH、TUN 与网络命名空间集成测试需要 Linux 权限和环境，不具备条件时会按测试设计跳过。平台差异和未验证项见 [跨平台兼容性](docs/platform-compatibility.md)。

### 生成发布包

GitHub Release 流水线定义在 `.github/workflows/release.yml`。Linux Release 构建四个 `x86_64-unknown-linux-musl` 静态单文件并重命名为 `linux-x86_64`：

```bash
cargo build --release --locked --target x86_64-unknown-linux-musl \
  -p skein-agent -p skein-server -p skein-daemon -p skein-cli
```

Windows 打包可运行：

```powershell
./scripts/package-windows.ps1
```

该脚本默认构建前端与 release 二进制、下载并校验 Wintun，并通过 WSL 构建四个 Linux sidecar；可用 `-WintunDll`、`-SkipLinuxSidecars`、`-SkipBuild` 调整（`-SkipWintun` 只能与 `-SkipBuild` 同用，否则会因 Agent 需要内嵌 Wintun 而报错）。应用图标可从源图重新生成：

```bash
python3 scripts/generate-icons.py
```

资产清单、签名、校验和生成与发布前验收步骤见 [发布与打包流程](docs/release-process.md)。

## 仓库结构

```text
Skein/
├── crates/                # 10 个 Rust crate：类型、核心、存储、IPC、网络、daemon、CLI、Agent、Server、GUI
├── deploy/                # systemd、WinSW、Docker、Kubernetes 与 Windows 安装钩子
├── docs/                  # 架构、契约、安装、部署、安全、运维文档与截图
├── scripts/               # 打包、安装、备份、更新验证、供应链与发布辅助脚本
├── .github/               # CI、发布流水线与协作模板
├── Cargo.toml             # Rust workspace 与统一依赖
├── Cargo.lock             # 依赖锁定
├── THIRD_PARTY_LICENSES.md
└── sbom.cdx.json          # CycloneDX 1.5 SBOM
```

## 当前限制

1. 仅支持 Windows 与 Linux，不支持 macOS。当前 Release 资产均为 x86_64：Linux 只发布四个 musl 静态单文件，不提供 `.deb`、`.tar.gz`、RPM、AppImage 或 Linux GUI 安装包；Windows 发布 GUI 安装包/便携包与独立 Agent。
2. Windows `0.1.2` 产物未进行 Authenticode 签名。真实跨机 Wintun 数据面/转发、跨机 `loopback_proxy` 和 WebView2 引导器真实下载安装尚未在实机验证；资产收敛后的中文 MSI 与独立 Agent 仍需在发布前复验。
3. 客户端不内置公共协调或中继服务器；使用虚拟局域网与 P2P 内网穿透前，需要自行部署或接入可信的 `skein-server`。
4. 自动更新默认关闭，没有官方更新源；签名清单验证与回滚流程可用，但不会自动下载安装。
5. 多实例弱状态的 Redis/etcd 适配器已用进程内假服务测试，真实 Redis/etcd 实例、Docker/Kubernetes 部署、真实跨区域网络延迟以及真实多物理网卡/公网 NAT 场景尚未完成集群级验收；跨主机持久状态（`server.db` 中的节点、VIP、令牌和审计）仍需共享数据层方案。
6. daemon 崩溃恢复只按原会话 ID 重建 SSH 会话，不恢复原远端 shell 进程与历史输出；本机 PTY 会话不写检查点，也不跨 daemon 重启恢复。
7. 远程 `node deploy` 当前只支持 POSIX SSH 目标，`--single-binary` 限定为 Linux → Linux；`node install-command` 可生成 Linux/Windows 模板，但远程 Windows SSH 部署尚未实现。真实 SSH Linux VPS 上的 Agent/服务器自动部署和打包后 GUI 点击仍待实机复验。
8. Linux 虚拟网卡需要 `/dev/net/tun` 与 `CAP_NET_ADMIN`（或 root）；Windows 安装 Wintun 驱动/服务通常需要管理员权限。系统服务与桌面用户的数据目录不同，混用时需要显式指向同一数据目录和端点。

## 安全

- 本地 IPC 默认使用 Unix Domain Socket 或 Windows Named Pipe，限制为同 UID / 当前用户；令牌文件受权限或 ACL 保护。WSL 回环 TCP 模式仍使用令牌与 HMAC 双向认证，并拒绝非回环地址。
- 凭据明文只通过 `credential import` 的 stdin 单向写入，不进入 SQLite、日志、事件、审计或 RPC 响应；RPC 和资源模型只传递 `credential_ref` 与元数据。
- SSH 主机密钥支持 `strict`、`accept_new`、`insecure`、固定指纹，以及 `known_hosts` 中的 `@cert-authority` / `@revoked` 证书校验。
- 节点间直连使用 QUIC mTLS；中继路径额外叠加节点到节点的内层 TLS 1.3 加密，中继只转发密文。节点注册令牌一次性使用，管理面使用独立 Admin CA 的 mTLS。
- 依赖锁定在 `Cargo.lock` 与前端 `package-lock.json`；仓库提供 `THIRD_PARTY_LICENSES.md` 与 CycloneDX 1.5 `sbom.cdx.json`，CI 检查供应链一致性并运行 `cargo audit`。
- 安全漏洞请按 [SECURITY.md](SECURITY.md) 私下报告，不要在公开 Issue 中附上私钥、访问令牌、密码或未脱敏日志。

更多威胁模型、审计、指标与发布检查项见 [安全与可观测性](docs/security-observability.md)。

## 参与贡献

开始前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。提交内容时请遵守以下约定：

- 不要提交真实主机地址、凭据、私钥、令牌、数据库、日志或构建产物。
- 修改协议、持久化迁移或安全边界时，同时更新对应文档与测试。
- 把未验证的平台能力明确标注为未验证，不以脚本模板或 CI 配置代替实机验收。
- 安全漏洞请按 [SECURITY.md](SECURITY.md) 中的私下渠道报告。

问题反馈可使用 [Bug 报告模板](.github/ISSUE_TEMPLATE/bug_report.yml) 或 [功能建议模板](.github/ISSUE_TEMPLATE/feature_request.yml)。

## 文档

- [文档索引](docs/README.md)
- [总体架构](docs/architecture.md)
- [安装、启动与卸载](docs/installation.md)
- [CLI 与 AI 操作指南](docs/cli-ai-guide.md)
- [本地 CLI 契约](docs/cli-contract.md)
- [虚拟局域网与 P2P 内网穿透边界](docs/network-boundaries.md)
- [自部署与运维手册](docs/deployment.md)
- [跨平台兼容性](docs/platform-compatibility.md)
- [安全与可观测性](docs/security-observability.md)
- [备份与恢复](docs/backup-restore.md)
- [故障排查](docs/troubleshooting.md)
- [发布与打包流程](docs/release-process.md)
- [更新日志](CHANGELOG.md)

## 许可证

Skein 采用 MIT OR Apache-2.0 双许可证发布，可任选其一使用：

- [MIT License](LICENSE-MIT)
- [Apache License 2.0](LICENSE-APACHE)

向本项目提交贡献即表示同意以相同的双许可证授权。第三方依赖的来源与许可见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。Windows 打包版另含 Wintun 的许可证文件。
