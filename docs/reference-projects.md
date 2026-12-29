# 参考项目分析与复用取舍

工作目录中的 `Gullix` 与 `ligolo-ng` 作为**只读参考**，不修改其代码，也不直接复制其源码。

## 1. 观察到的参考项目概况

### 1.1 Gullix

基于仓库 README 与 `docs/ARCHITECTURE.md` 的公开描述：

- **技术栈**：Go 网络核心 + Flutter 桌面/Android 客户端 + 终端 TUI；许可证 AGPL-3.0。
- **身份**：每台设备独立 Ed25519 密钥；区分设备公钥、设备私钥、本机 IPC PassKey、账号激活 Key、设备 token、账号服务主密钥六类材料，私钥不出本机。
- **连接**：双方授权（白名单）后建立连接；QUIC 直连，或通过共同灯塔按公钥发现与引导；灯塔可配置为支持中继；架构文档指出当前核心并不默认提供“通用自动中继兜底”，取决于部署的灯塔服务与策略。
- **本地控制面**：Flutter/TUI 通过 TLS gRPC + 本机 PassKey 连接独立网络核心（回环监听，客户端验证核心证书），本地控制通道与节点间协议分离。
- **虚拟组网**：双方启用 TUN 后协商虚拟 IPv4；发布/映射 TCP/UDP 服务；家庭内网 VPN；有 `relaypolicy`、`tun`、`jetty_nat`、`jetty_grpc` 等模块划分。
- **灯塔调度**：记录候选节点成功率、连续失败、延迟与波动；健康连接切换有滞回（连续成功 + 改善阈值），候选池上限探测，体现防抖动的成熟设计。
- **运维/发布**：多平台发布流程、TUN 权限说明、节点部署脚本、Linux systemd/Docker 方式。

值得借鉴：

1. 多种身份材料职责分离（设备身份、本地控制凭据、账号/注册凭据、服务器主密钥不可混用）。
2. 本地控制面与节点/网络协议彻底分离；本地控制通道有独立认证与证书校验。
3. 地址发现/候选评分的滞回策略，直接适用于 Skein 的路径选择（直连↔中继）。
4. 独立可部署的发现/中继服务与明确的部署/权限文档。
5. 显式的服务发布目标黑名单与设备准入模型，可作为未来转发策略参考。

不直接复用的原因：

- 语言不同（Go vs Skein 的 Rust），直接嵌入需要跨语言进程/IPC 与额外生命周期管理，违背“core 统一管理能力”的目标。
- AGPL-3.0 对分发/网络服务有源码提供义务；直接复制代码会带来许可证与产品分发风险。
- Gullix 含账号服务/激活与 Flutter 客户端等与 Skein 定位不同的产品结构；Skein 明确“无内置官方服务器、用户自填地址”，且以 Rust/Tauri 为核心。
- 架构文档明确其当前并非通用自动中继兜底；Skein 需求要求打洞失败自动回退中继，必须自行设计与实现。

### 1.2 ligolo-ng

基于仓库 README、目录结构与命令/包划分：

- **技术栈**：Go；许可证 GPL-3.0。
- **架构**：`cmd/agent`（目标侧）与 `cmd/proxy`（控制端/中继端）分离；`pkg/protocol` 自定义编码，`pkg/relay`、`pkg/controller`、`pkg/tlsutils`、`pkg/proxy` 等模块。
- **连接方式**：Agent 主动反向连接控制端（reverse TCP/TLS），无需 Agent 入站端口；支持 reverse/bind 与多隧道、多路复用、断线自动恢复监听/隧道、daemon 模式、配置与自动绑定（autoroute/auto-bind）。
- **数据面**：控制端使用 TUN 接口 + gVisor 用户态网络栈（Agent 无需 root），将 TCP/UDP/ICMP 流量映射到远端 `connect()`/socket，支持 Windows/Linux/macOS/BSD 自动路由。
- **安全现状**：TLS 证书管理有 Let's Encrypt/自签支持；README 的 Todo 仍列出 mTLS，说明该版本并非开箱满足 Skein 的“证书/mTLS + 短期令牌”要求。

值得借鉴：

1. Agent 主动出站连接、无需目标机开放入站端口的部署模型。
2. 控制端/代理端 daemon 化、多隧道复用与网络恢复思路。
3. 目标机无特权运行的思路（但 Skein 虚拟局域网要求完整虚拟 IP 互通与目标机 TUN，需按 Skein 边界重新评估）。
4. 自动路由/接口清理与跨平台权限提示的工程经验。

不直接复用的原因：

- GPL-3.0 与产品许可证/分发策略冲突风险；Skein 保持原创 Rust 实现。
- 定位偏渗透测试隧道工具，与 Skein“正规虚拟局域网节点 Agent/服务”的产品定位冲突，不能作为目标机 Agent 或 C2 形态。
- 其 gVisor 用户态栈是“服务/端口级转发”的实现方式；Skein 要求虚拟局域网（机器互通、虚拟 IP、唯一虚拟网卡）优先，P2P 内网穿透复用虚拟局域网，不能引入第二套 TUN/路由/网络栈。
- mTLS、短期票据、每节点/租户配额、热加载与水平扩展等生产服务器要求不在其当前范围内。

## 2. 许可证与代码复用立场

| 项目 | 许可证 | Skein 的使用方式 |
| --- | --- | --- |
| Gullix | AGPL-3.0 | 只读架构与产品思路参考；不复制源码、不链接、不内嵌 |
| ligolo-ng | GPL-3.0 | 只读部署/连接模型参考；不复制源码、不链接、不内嵌 |
| Skein 原创代码 | 由项目所有者在发布时决定许可证 | 全部 Rust 原创实现；依赖库逐项核对许可证 |

若未来考虑直接复用任何第三方代码或 crate，必须：

1. 核对许可证与分发义务（MIT/Apache-2.0/BSD 可接受；GPL/AGPL 需专门法律评估）；
2. 以库/隔离进程形式接入，不破坏统一 core 状态；
3. 明确接口所有权（虚拟网卡、路由、事件流只能有一个所有者）；
4. 记录在依赖清单/SBOM 与 THIRD_PARTY_NOTICES（发布前）。

## 3. Skein 技术选型与组件取舍

| 领域 | 选择 | 当前状态 | 说明与备选 |
| --- | --- | --- | --- |
| 语言/核心 | Rust + 共享 `skein-core`/`skein-types` | 已实现 | 单二进制性能、内存安全、跨平台交叉编译 |
| GUI | Tauri 2 + 原生托盘 + Vite/React/TypeScript/xterm.js 前端 | 已实现（阶段四） | 前端本地打包且不依赖 CDN，Node 仅构建期使用；避免 Electron 体积 |
| 本地 CLI | `clap` + `serde_json` | 已实现 | 结构化 JSON、统一错误码与退出码 |
| 本地 IPC | 自有帧协议 + Tokio + Unix Socket / Windows Named Pipe | 已实现 | 认证、版本协商、多路复用；不开放 TCP |
| 存储 | `rusqlite`（bundled SQLite）+ WAL + 校验和迁移 | 已实现 | 单用户本地可靠性；事务覆盖写入/审计/事件/幂等 |
| SSH/SFTP | `russh` 0.66（含 `russh::keys`）+ `russh-sftp` 4.0 | 已实现连接/认证/exec/ProxyJump/SFTP | 密码/公钥（含口令私钥）/Agent、算法偏好、超时/keepalive、真实 sshd 测试；ProxyJump 多跳与 SFTP 流式传输/校验/续传已实现；SSH 主机证书 CA（`@cert-authority`/`@revoked`）已由 M6 交付 |
| 终端 | 远程 PTY（`russh` `request_pty`）；本机 `portable-pty` | 远程 PTY 与本机 PTY 均已实现 | 远程 PTY resize/编码/环形缓冲/重连已测试；本机 PTY 使用 `portable-pty 0.9.0`，Windows ConPTY 原生实测（含 `ESC[6n]` 应答），Linux/macOS 共享 Unix 路径未原生实测 |
| 加密/身份 | 凭据保险库（XChaCha20-Poly1305 + OS Keychain/0600 后备）；节点 Ed25519 + Node CA/Admin CA + TLS 1.3/mTLS；短期 Ed25519 中继票据 | 凭据保险库与节点身份/证书/令牌/票据均已实现（M3 单实例） | 纯 Rust 原语；凭据信封加密、CSR/PoP、X.509、mTLS 与令牌哈希均有测试；OS Keychain/TPM 保护与数据面证书热轮换待后续 |
| 传输 | `quinn`（QUIC）优先，TLS/TCP 回退 | 已实现（协调、中继外层、节点间直连；同端口 UDP mux 分流打洞与 QUIC） | QUIC 提供多流与拥塞控制；中继节点主动出站；0-RTT/连接迁移未启用 |
| 虚拟网卡 | Windows Wintun；Linux TUN；macOS utun | Linux TUN 已实现并真实测试；Windows Wintun 0.14.1 打包/加载、路由冲突检查与 2026-12-27 管理员单机网卡/IP/路由/清理验收通过（非管理员下创建网卡返回 error 5）；Windows 跨机 Wintun 数据面未实机；macOS utun 代码路径通过交叉检查、未实机 | 参考成熟实现的权限与清理模型，但由 `skein-network` 单一 `VirtualInterface` 抽象持有，不引入第二套控制面 |
| P2P/中继 | 优先复用成熟库/实现，经 core 统一管理 | `quinn` + rustls + 自研信令/透明中继已实现；M5 增加多实例弱状态共享、区域调度、热加载/灰度/证书轮换；弱状态与月度配额支持 SQLite/内存/Redis/etcd，含 `fail`/`memory` 回退、熔断与本地 `server.db` 用量回退 | 复用成熟 QUIC/TLS 库而非重造密码学；中继透明转发 + 内层 E2E；真实 Redis/etcd 实例与跨区域部署待实机验证 |
| 可观测性 | `tracing` + `tracing-subscriber`（JSON/text）+ 脱敏诊断快照 + 服务器 Prometheus/健康端点 + 可选 OTLP | 已实现：daemon 诊断摘要与仅回环只读 `/metrics`（RPC 延迟/错误/幂等/转发聚合/历史样本数）；`skein-server` `/metrics`/`/livez`/`/readyz`/`/status`、延迟直方图/RPC 错误/配额/路径/共享状态指标、OTLP/HTTP JSON（默认关闭、脱敏） | 多节点/多实例指标聚合在后续接入 |

### 3.1 为什么优先自研节点/中继协议而不是打包 ligolo-ng/Gullix

1. **统一 core**：Skein 要求 GUI/CLI/AI/Agent/Server 共享资源 ID、错误码、事件、操作与审计；外部 Go 程序的资源模型无法直接复用同一契约。
2. **单一虚拟网卡/路由所有权**：打包现成工具会引入第二套 TUN/路由/打洞/中继，违反明确需求。
3. **安全基线**：Skein 要求 mTLS/证书身份、短期令牌、配额/限流/防滥用、可观测性、热加载、灰度与优雅下线；参考项目并非按此基线完整提供。
4. **许可与定位**：避免 AGPL/GPL 代码污染，并确保目标机 Agent 定位为正规节点程序而非渗透测试载荷。

### 3.2 可借鉴的架构模式映射

| 模式 | 来源启发 | Skein 落点 |
| --- | --- | --- |
| 本地控制通道与数据协议分离 | Gullix / ligolo-ng | `skein-ipc`（本机） vs `agent-relay-protocol`（远程） |
| 多身份材料分离 | Gullix | IPC 令牌、主机 `credential_ref`、节点密钥/证书、短期注册/中继票据 |
| 候选评分与滞回切换 | Gullix 灯塔调度 | M3 已落地：直连↔中继滞回、候选地址更新、中继周期探测升级直连 |
| 无入站 Agent + 自动路由/恢复 | ligolo-ng | M3 已落地：目标机 `skein-agent` 主动出站；Linux TUN 路由清理与信令重连测试；Windows 原生 `--no-tun` 已实测，单机 Wintun 已通过 2026-12-27 管理员验收（跨机 TUN 数据面待实机），macOS 交叉检查 |
| daemon 模式与远程控制面分离 | ligolo-ng | `skein-daemon` 与 `skein-server` 的运维模式 |
| 服务级映射/黑名单 | Gullix 转发策略 / ligolo 多隧道 | M4 `forward/service` 目标策略、端口绑定与状态 |

## 4. 复用取舍结论

- 保持 Skein 为 Rust 原创统一实现；Gullix 与 ligolo-ng 继续只读参考，不修改、不引入构建依赖。
- M3 已吸收两者优点并落地单实例协议：多身份材料分离（Node CA/Admin CA/令牌/票据）、无入站主动连接、候选滞回、单活动 TUN/路由自动清理、中继透明转发与内层 E2E 密文。
- 当前已补齐 M4 服务级转发复用、M5 多实例/弱状态共享/月度配额共享/热加载/灰度/OpenTelemetry/部署资产、Redis/etcd 外部弱状态适配器与 M6 桌面生命周期/打包发布方案（Linux deb/tar 已实测；Windows 10 原生已实测构建/测试、NSIS 生命周期、便携 zip、GUI 生命周期、Named Pipe/令牌 ACL、本机 PTY 与 `--no-tun` agent/server/daemon，并于 2026-12-27 管理员验收通过真实 Wintun 单机网卡/IP/路由/清理、WinSW 服务与 MSI `perMachine`，28 PASS / 0 FAIL；Windows 真实 Wintun 跨机数据面/转发未实机；macOS 仅模板/CI 与交叉检查，未原生验证）；仍需后续关注 OS Keychain/TPM 保护、真实 Redis/etcd 外部实例与多区域延迟、真实物理网卡切换/公网 NAT、跨平台实机运行与真实签名/公证。
- 后续重新评估开源组件时，以“是否减少自研风险、是否保持单一数据面、许可证是否兼容、是否可观测与可治理”为决策标准，并记录 ADR。
