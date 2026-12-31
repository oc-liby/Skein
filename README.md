<div align="center">

<img src="docs/images/logo.png" alt="Skein" width="96">

# Skein

**本地优先的跨平台 SSH 管理器、终端工作台与虚拟局域网工具。**

[![Version](https://img.shields.io/badge/version-0.1.1-2563EB?style=flat-square)](CHANGELOG.md)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-3DA639?style=flat-square)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20WSL-4B5563?style=flat-square)
![Rust](https://img.shields.io/badge/Rust-1.92%2B-000000?style=flat-square&logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri-2-24C8DB?style=flat-square&logo=tauri&logoColor=white)

[主要功能](#主要功能) · [界面一览](#界面一览) · [下载](#下载) · [快速开始](#快速开始) · [系统架构](#系统架构) · [从源码构建](#从源码构建) · [测试与验证](#测试与验证) · [安全](#安全) · [当前限制](#当前限制) · [参与贡献](#参与贡献) · [许可证](#许可证) · [文档](docs/README.md)

</div>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.png">
    <img alt="Skein 桌面客户端总览" src="docs/images/hero-light.png" width="92%">
  </picture>
</p>

Skein 把 SSH 主机管理、多标签终端、SFTP 文件传输、凭据保险库、虚拟局域网和 P2P 内网穿透放进一个本地原生的桌面应用中。所有状态由常驻守护进程 `skein-daemon` 统一持有，桌面 GUI 与 CLI 通过经过认证的本地 IPC 共享同一套能力。

客户端不内置任何公共协调或中继服务器。SSH、终端、文件传输、凭据与桌面管理可独立使用；虚拟局域网与内网穿透能力由用户自行部署的 `skein-server` 和 `skein-agent` 提供。

## 主要功能

- **SSH 主机管理**：主机、分组、标签、搜索与导出导入；支持 `ProxyJump` 多跳、SOCKS5 / HTTP CONNECT 代理、算法偏好、连接超时、保活与自动重连。
- **主机身份校验**：支持 `strict`、`accept_new`、`insecure`、固定主机密钥指纹，以及 `known_hosts` 中的 `@cert-authority` / `@revoked` 主机证书校验。
- **终端工作台**：远程 SSH PTY 与本机 PTY 统一使用同一套会话接口；支持多标签、同主机多会话、xterm.js、输出环形缓冲、编码转换、窗口 resize、断线重连与 daemon 崩溃后的会话检查点恢复。
- **SFTP 文件传输**：远端目录浏览、上传与下载、流式分块、进度与取消、SHA-256 校验、限速、基于前缀校验的断点续传和传输历史。
- **凭据保险库**：OS Keychain 优先，不可用时回退到受保护的本地加密文件；每个凭据使用独立 DEK 与 XChaCha20-Poly1305 信封加密。数据库和响应只保存引用与元数据，秘密只从 stdin 单向写入。
- **虚拟局域网**：Ed25519 节点身份、Node CA / Admin CA 分离、一次性注册令牌、QUIC 直连优先、中继回退、节点间内层 TLS 1.3 端到端加密、NAT 探测、路径状态与延迟/抖动/吞吐指标。
- **P2P 内网穿透**：将本机回环端口映射到虚拟局域网内节点的服务端口，支持 TCP / UDP、目标地址与端口策略、目标节点 `127.0.0.1` 显式代理白名单、状态机自动恢复和流量历史。
- **远程主机与 WSL**：自动发现 WSL 发行版及其 Linux 客户端状态，可安装/更新随包的 Linux 客户端、启动或停止 WSL 端守护进程，并让 GUI 连接到 WSL 中的 `skein-daemon`。支持双向同步 SSH 密钥、桥接密码、SSH 主机配置与虚拟局域网服务器配置。
- **CLI 与 AI 操作面**：`skein` 提供结构化 JSON、统一错误码、资源 ID、异步 operation、事件订阅与游标重放、dry-run、幂等键、批量操作、审计导出与脱敏诊断，适合脚本与 AI 工具调用。
- **桌面集成**：Tauri 2 原生窗口与托盘、单实例激活、关闭到托盘、窗口位置与尺寸保持、开机自启、daemon 检测与一键启动、中英文切换、浅色/深色/跟随系统主题；前端资源全部本地打包，不依赖 CDN。
- **自部署协调与中继**：`skein-server` 支持单实例快速启动、多实例弱状态共享（SQLite / 内存 / Redis / etcd）、月周期配额、区域感知中继调度、热加载、灰度、排水、证书与票据轮换、Prometheus 指标与 OTLP/HTTP 追踪。

## 界面一览

截图使用当前界面与示例数据，覆盖浅色和深色主题。

<p align="center">
  <img src="docs/images/ssh-hosts.png" alt="Skein SSH 连接工作区：主机列表、终端标签与文件浏览面板" width="92%">
</p>

SSH 连接工作区把主机搜索、多会话终端和可折叠的 SFTP 文件浏览放在同一视图中。单击主机仅选中，双击或点击“新建会话”可为同一主机打开多个独立会话。

<p align="center">
  <img src="docs/images/virtual-lan.png" alt="Skein 虚拟局域网页面：多服务器列表与节点目录" width="92%">
</p>

<p align="center">
  <img src="docs/images/p2p-forward.png" alt="Skein P2P 内网穿透页面：三步创建与连接参数" width="92%">
</p>

虚拟局域网页面管理多台协调/中继服务器、节点目录与小网组；P2P 内网穿透页面将目标节点、远程端口和本机端口收敛为一屏操作，并展示直连/中继路径。

<p align="center">
  <img src="docs/images/remote-hosts.png" alt="Skein 远程主机页面：WSL 发行版发现与 Linux 客户端控制" width="92%">
</p>

<p align="center">
  <img src="docs/images/settings.png" alt="Skein 设置页面：主题、语言、守护进程与高级维护入口" width="92%">
</p>

## 下载

最新版本与平台文件请前往 [GitHub Releases](https://github.com/oc-liby/Skein/releases/latest)。当前 0.1.1 最终发布资产如下（具体大小以实际构建与 Release 页面为准）：

| 文件 | 类型 | 说明 |
| --- | --- | --- |
| `skein-server-0.1.1-linux-x86_64` | Linux 服务器端 | x86_64 musl 静态单文件，用于协调与中继服务器 |
| `skein-0.1.1-linux-x86_64` | Linux 客户端 CLI | x86_64 musl 静态单文件，连接本机 daemon |
| `skein-daemon-0.1.1-linux-x86_64` | Linux 客户端 daemon | x86_64 musl 静态单文件，常驻本地守护进程 |
| `skein-agent-0.1.1-linux-x86_64` | 节点 Agent（Linux） | x86_64 musl 静态单文件 |
| `skein-agent-0.1.1-windows-x86_64.exe` | 节点 Agent（Windows） | Windows x86_64 单文件，内置 Wintun |
| `Skein_0.1.1_windows-x86_64-setup.exe` | NSIS 安装程序 | 默认当前用户安装，可选择简体中文或英文 |
| `Skein_0.1.1_windows-x86_64_zh-CN.msi` | MSI（简体中文） | 机器级安装，适合受管设备 |
| `skein-0.1.1-windows-x86_64.zip` | 便携 ZIP | 解压即用，包含 Windows 可执行文件、运行资源与 Linux sidecar |
| `SHA256SUMS` | SHA-256 校验和 | 上述 8 个发布资产的校验和 |

当前 Windows 0.1.1 构建产物**未进行 Authenticode 签名**，首次运行时可能看到 SmartScreen 提示。发布页统一提供 `SHA256SUMS`，下载后请先校验文件完整性；Release 不附带其他文档、更新清单或安装包。

### Linux 静态单文件

Linux Release 仅提供上表四个 x86_64 musl 静态单文件二进制，不发布 `.deb`、`.tar.gz`、RPM、AppImage 或 Linux GUI 安装包。下载后赋可执行权限并安装到 `PATH`，例如：

```bash
chmod +x skein-daemon-0.1.1-linux-x86_64 skein-0.1.1-linux-x86_64 \
  skein-server-0.1.1-linux-x86_64 skein-agent-0.1.1-linux-x86_64
sudo install -m 0755 skein-daemon-0.1.1-linux-x86_64 /usr/local/bin/skein-daemon
sudo install -m 0755 skein-0.1.1-linux-x86_64 /usr/local/bin/skein
sudo install -m 0755 skein-server-0.1.1-linux-x86_64 /usr/local/bin/skein-server
sudo install -m 0755 skein-agent-0.1.1-linux-x86_64 /usr/local/bin/skein-agent
```

`scripts/package-linux.sh` 仅用于本机生成 `.deb` 与 `.tar.gz` 调试包，不进入 Release 资产。

## 快速开始

### 启动守护进程与桌面客户端

先构建前端与 Rust workspace：

```bash
npm ci --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend
cargo build --workspace
```

在终端 A 启动守护进程：

```bash
./target/debug/skein-daemon --data-dir /tmp/skein-demo
```

在终端 B 启动桌面客户端并连接同一数据目录：

```bash
SKEIN_DATA_DIR=/tmp/skein-demo ./target/debug/skein-gui
```

Windows 下对应可执行文件为 `target\debug\skein-daemon.exe` 与 `target\debug\skein-gui.exe`。首次启动还会创建相关配置、令牌文件与 SQLite 数据库。

### 使用 CLI

CLI 始终通过本地 IPC 操作运行中的守护进程，不直接访问数据库：

```bash
SKEIN="target/debug/skein --data-dir /tmp/skein-demo --json"

$SKEIN health
$SKEIN host list
$SKEIN credential list
$SKEIN diagnose --json
```

秘密类操作从 stdin 单向写入，不会通过命令行参数或 JSON 响应回显：

```bash
read -rsp "SSH password: " SKEIN_SECRET; echo
printf '%s' "$SKEIN_SECRET" | $SKEIN credential import --kind ssh-password --label "示例主机"
unset SKEIN_SECRET
```

完整的命令树、JSON 字段、错误码与 AI 调用建议见 [CLI 与 AI 操作指南](docs/cli-ai-guide.md) 和 [本地 CLI 契约](docs/cli-contract.md)。

### 自部署虚拟局域网

客户端不内置公共服务器。可用零参数快速启动在本机或服务器上创建一套协调 + 中继实例：

```bash
./target/debug/skein-server quickstart
# 或后台运行，日志写入数据目录
./target/debug/skein-server --json quickstart --background
```

随后在 GUI 的“虚拟局域网”页面新建服务器，或使用“从 SSH 主机一键部署”。进阶配置、证书轮换、多实例和 Kubernetes 清单见 [自部署与运维手册](docs/deployment.md)。

## 系统架构

```text
桌面 GUI / 本机 CLI
        │
        │ 本地 IPC：Unix Domain Socket / Windows Named Pipe
        │ WSL：显式回环 TCP + HMAC 双向认证
        ▼
  skein-daemon ── SQLite / 凭据保险库 / 事件与操作管理
        │
        ├── skein-core：SSH、PTY、SFTP、转发策略与领域逻辑
        └── skein-network：身份、证书、QUIC、中继、TUN/Wintun

  skein-agent  ── 目标节点入网、虚拟网卡与目标侧服务代理
  skein-server ── 自部署协调、中继、管理面、健康与指标
```

### Workspace 组件

| Crate | 职责 |
| --- | --- |
| `skein-types` | 资源 ID、错误码、RPC、事件、配置与共享数据契约 |
| `skein-core` | SSH / SFTP / PTY 核心、校验逻辑、转发引擎与领域服务 |
| `skein-store` | SQLite v12 迁移、WAL、事务、审计、事件、设置与仓储实现 |
| `skein-ipc` | 本地 IPC 帧格式、握手、HMAC 认证、Unix Socket 与 Windows Named Pipe |
| `skein-network` | 节点身份、Node CA / Admin CA、票据、QUIC/TLS、UDP mux、TUN / Wintun |
| `skein-daemon` | 常驻进程、RPC 分发、事件总线、operation 管理、凭据保险库与会话恢复 |
| `skein-cli` | 面向人类与 AI 的结构化本地 CLI（二进制名 `skein`） |
| `skein-agent` | 目标机节点程序：入网、信令故障切换、直连/中继、虚拟网卡与服务代理 |
| `skein-server` | 自部署协调 / 中继 / 管理 / 健康指标 / 热加载 / 灰度 / 凭证轮换服务器 |
| `skein-gui` | Tauri 2 桌面壳与 Vite + React + TypeScript + xterm.js 前端 |

更详细的进程拓扑、信任边界、数据流与错误恢复见 [总体架构](docs/architecture.md)、[本地 IPC 契约](docs/ipc-contract.md) 与 [节点中继协议](docs/agent-relay-protocol.md)。

## 从源码构建

### 环境要求

| 依赖 | 版本与用途 |
| --- | --- |
| Rust | 稳定工具链，workspace 最低支持 `rust-version = "1.92"` |
| Node.js / npm | Node.js 24 与 npm，构建和测试桌面前端 |
| Windows | Visual Studio 2022 / Build Tools（MSVC）、Windows SDK；WebView2 由安装程序引导安装 |
| Linux | `build-essential`、`pkg-config`、`libssl-dev`、`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`librsvg2-dev`、`libayatana-appindicator3-dev`、`libxdo-dev`；构建 Linux Release 时另需 `musl-tools` 与 `x86_64-unknown-linux-musl` 目标 |
| 打包工具 | Windows：Tauri CLI 2，可选 WSL 用于构建 Linux sidecar；`dpkg-deb`、`tar` 仅用于本地调试脚本 `scripts/package-linux.sh`（不进入 Release） |

### 构建与静态检查

```bash
# 前端依赖、构建与检查
npm ci --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend
npm run typecheck --prefix crates/skein-gui/frontend
npm test --prefix crates/skein-gui/frontend

# Rust workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
cargo test --workspace
```

### 生成发布包

GitHub Release 流水线定义在 `.github/workflows/release.yml`。Linux Release 由流水线构建四个 `x86_64-unknown-linux-musl` 静态单文件并重命名：

```bash
cargo build --release --locked --target x86_64-unknown-linux-musl \
  -p skein-agent -p skein-server -p skein-daemon -p skein-cli
```

本机 Windows 打包可运行：

```powershell
# Windows：NSIS、中文 MSI、便携 ZIP 与独立 Windows Agent
./scripts/package-windows.ps1
```

Windows 打包脚本会下载并校验固定哈希的 Wintun 运行库，并可通过 WSL 暂存 Linux sidecar。应用图标可从源图重新生成：

```bash
python3 scripts/generate-icons.py
```

## 仓库结构

```text
Skein/
├── crates/
│   ├── skein-types/       # 共享类型、RPC、事件与配置
│   ├── skein-core/        # SSH、SFTP、PTY、转发与领域逻辑
│   ├── skein-store/       # SQLite 迁移与仓储
│   ├── skein-ipc/         # 本地 IPC 协议与传输
│   ├── skein-network/     # QUIC、中继、证书与虚拟网卡
│   ├── skein-daemon/      # 常驻守护进程
│   ├── skein-cli/         # 结构化 CLI
│   ├── skein-agent/       # 目标机节点程序
│   ├── skein-server/      # 自部署协调与中继服务器
│   └── skein-gui/         # Tauri 2 桌面壳与 React 前端
├── deploy/                # systemd、WinSW、Docker、K8s 与 Windows 安装钩子
├── docs/                  # 架构、契约、安装、CLI、安全、部署与运维文档
├── scripts/               # 打包、安装、备份、更新验证、供应链与发布脚本
├── .github/               # CI、发布流水线与协作模板
├── Cargo.toml             # Rust workspace 与统一依赖
├── Cargo.lock             # 依赖锁定
├── THIRD_PARTY_LICENSES.md
└── sbom.cdx.json          # CycloneDX 1.5 SBOM
```

## 测试与验证

常用验证命令：

```bash
# 前端
npm test --prefix crates/skein-gui/frontend
npm run typecheck --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend

# Rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 第三方许可证清单与 SBOM 一致性
python3 scripts/generate-supply-chain.py --check
```

CI 在 Linux 上执行完整测试、静态检查、供应链校验与 `cargo audit`，并在 Windows 上执行前端检查、跨平台编译与可移植单测。真实 OpenSSH、TUN 与网络命名空间集成测试在 Linux 环境运行；不具备相应权限的测试会按测试设计跳过。

各平台差异、已实现能力与明确未验证项见 [跨平台兼容性](docs/platform-compatibility.md) 和 [安全与可观测性](docs/security-observability.md)。不要把脚本模板或 CI 配置等同于真实机器上的部署验收。

## 安全

- 控制面默认只绑定本机 IPC；Windows Named Pipe 限制为当前用户并拒绝远端客户端，令牌文件使用受保护的权限 / ACL；WSL 回环 TCP 模式仍使用双向 HMAC。
- 凭据明文不进入 SQLite、日志、事件和 RPC 响应；秘密只从 stdin 或受控文件读取，数据库只保存 `credential_ref` 与元数据。
- 支持 SSH 主机密钥策略、固定指纹、`known_hosts` 校验以及主机证书 CA / 吊销检查。
- 中继路径在节点之间叠加内层 TLS 1.3 端到端加密，中继只转发密文；节点注册令牌一次性使用，管理面使用独立 Admin CA 的 mTLS。
- 依赖锁定在 `Cargo.lock`；仓库提供 `THIRD_PARTY_LICENSES.md` 与 CycloneDX 1.5 `sbom.cdx.json`，CI 执行供应链一致性与 RustSec 审计。
- 安全漏洞请按 [SECURITY.md](SECURITY.md) 私下报告，不要在公开 Issue 中附上私钥、访问令牌、密码或未脱敏日志。

## 当前限制

1. Windows 单机 Wintun 网卡、路由与清理、MSI/NSIS 安装流程已验证，但 Windows 真实跨机 Wintun 数据面、跨机 `loopback_proxy` 与远程 Windows SSH 部署尚未完成实机验证。
2. 仅支持 Windows 与 Linux，不支持 macOS；发布流水线发布 Linux 四个 musl 静态单文件与 Windows GUI/Agent 资产。
3. Windows 0.1.1 构建产物当前未签名；Linux 发布为 x86_64 musl 静态单文件二进制，不提供 `.deb`、`.tar.gz`、RPM、AppImage 或 Linux GUI 安装包。
4. 项目不内置公共协调/中继服务器；使用虚拟局域网和内网穿透前需要自行部署或接入可信服务器。
5. 自动更新默认关闭，没有官方更新源；更新清单签名验证器与回滚流程可用，但不会自动下载安装。
6. Docker、Kubernetes、外部 Redis/etcd 实例和真实跨区域网络延迟尚未完成实机集群验收。
7. daemon 崩溃恢复会按原会话 ID 重建连接，但不会恢复原远端 shell 进程与历史输出；本机 PTY 会话不跨 daemon 重启恢复。
8. 远程 `node deploy` 面向 POSIX SSH 目标；Windows 的安装命令模板已提供，但自动部署入口尚未实现。

## 参与贡献

欢迎提交问题、文档修正与代码改进。开始前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)，并遵守以下约定：

- 不要提交真实主机地址、凭据、私钥、令牌、数据库、日志或构建产物。
- 修改协议、持久化迁移或安全边界时，请同时更新对应文档与测试。
- 关注测试与静态检查结果，避免把未验证的平台能力描述为已完成。
- 安全漏洞请通过 [SECURITY.md](SECURITY.md) 中的私下渠道报告。

问题反馈可使用 [Bug 报告模板](.github/ISSUE_TEMPLATE/bug_report.yml) 或 [功能建议模板](.github/ISSUE_TEMPLATE/feature_request.yml)。

## 许可证

Skein 采用 **MIT OR Apache-2.0** 双许可证发布，你可以任选其一使用：

- [MIT License](LICENSE-MIT)
- [Apache License 2.0](LICENSE-APACHE)

向本项目提交贡献即表示你同意以相同的双许可证授权。第三方依赖的来源与许可见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。Windows 打包版另含 Wintun 的许可证文件。

## 文档

- [文档索引](docs/README.md)
- [总体架构](docs/architecture.md)
- [安装、启动与卸载](docs/installation.md)
- [CLI 与 AI 操作指南](docs/cli-ai-guide.md)
- [虚拟局域网与 P2P 内网穿透边界](docs/network-boundaries.md)
- [自部署与运维手册](docs/deployment.md)
- [备份与恢复](docs/backup-restore.md)
- [故障排查](docs/troubleshooting.md)
- [更新日志](CHANGELOG.md)
