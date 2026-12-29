# 里程碑、验收标准与风险

本文件把产品从阶段一骨架推进到成熟跨平台产品。每个里程碑都必须满足“代码、测试、文档、CLI 契约”同步，禁止把未实现能力描述为可用。

## M0 / 阶段一：正确骨架 + 第一条垂直链路（已完成）

### 交付

- Cargo workspace：`skein-types`、`skein-core`、`skein-store`、`skein-ipc`、`skein-daemon`、`skein-cli`、`skein-agent`、`skein-server`、`skein-gui`。
- 设计文档集（架构、IPC、CLI、凭据、数据模型、网络边界、Agent/中继协议、安全可观测性、平台兼容、参考项目、里程碑）。
- 本地 IPC：16 字节帧头、HMAC-SHA256 双向握手、版本协商、Unix Socket + Windows Named Pipe 代码路径、事件帧与多路复用客户端。
- 常驻 daemon：单实例锁、令牌文件 0600、SQLite 迁移与 WAL、审计/事件/幂等事务、异步操作管理与取消、优雅关闭。
- CLI：`health`、`version`、`host` CRUD/搜索/过滤/测试、`group` CRUD、`operation` get/list/wait/cancel、`events` 长连接、`batch`、dry-run、幂等键、结构化 JSON 与退出码。
- SQLite 持久化与迁移；重启持久化；未完成操作标记 `interrupted`。
- GUI：Tauri 2 壳（托盘、关闭到托盘、静态控制台接通 health/version，可编译，并在 Xvfb 无头环境真实启动渲染并验证 IPC 连接释放）。
- Agent/Server：配置校验、状态/计划输出、无内置官方服务器。

### 验收（已实际运行）

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --workspace --all-targets --target x86_64-pc-windows-gnu
cargo check -p skein-ipc -p skein-cli -p skein-agent -p skein-server --target x86_64-apple-darwin
```

测试覆盖：

- 契约类型 8 项、核心领域 5 项、IPC 16 项、存储集成 2 项、daemon 操作 2 项、CLI+daemon 端到端 4 项、Agent/Server 10 项（共 47 项）；
- 端到端测试真实启动 daemon 与独立 `skein` 子进程，覆盖 health/version、缺失 daemon、单实例锁、Socket 清理、主机/分组完整 CRUD、搜索转义、标签/分组过滤、分页、乐观锁、dry-run、幂等创建/更新/删除/冲突、异步探测/等待/列表/终态取消、事件订阅与过滤、批量成功/部分失败/stop_on_error/幂等重放、重启持久化。

### 已知限制（进入 M1/M2）

- `credential_ref` 仅格式校验，保险库与引用存在性校验未实现；
- Windows Named Pipe DACL 未硬化；
- 主机导入/导出、设置管理、审计查询 API 未实现；
- 事件仅实时流，无历史游标重放；
- SSH/PTY/SFTP、虚拟局域网、转发、服务器数据面与完整 GUI 页面未实现；
- GUI 已做无头启动与 health 渲染冒烟，但尚未在真实桌面环境完成托盘交互、窗口行为与完整页面验收。

## M1：本地控制面硬化与运维基础

> **当前状态（主体完成）**：控制面硬化（每连接 32 在途请求上限/排队背压/硬超时、Windows Named Pipe 显式仅当前用户 DACL + `PIPE_REJECT_REMOTE_CLIENTS`、Unix/Windows 令牌文件权限/ACL 校验）、事件游标重放与保留策略、审计查询/NDJSON 导出（递归脱敏）、设置管理、`skein diagnose --json` 已交付并通过 Linux 实测；Windows 10 原生已实测命名管道仅当前用户 SID DACL 与令牌文件受保护 ACL（跨用户拒绝访问自动化与数据库文件 ACL 仍待补）；三平台 CI 矩阵、`cargo audit` CI 步骤、许可证清单与 CycloneDX SBOM 在 M5 收尾（本地 `cargo audit` 因镜像网络受限未运行，见 M5）。daemon 系统服务安装器已于 M6 交付（Linux 实际验证；Windows WinSW 服务生命周期已于 2026-12-27 管理员验收通过，见 M6 与 `docs/operations/windows-acceptance.md` 第 15 节；macOS 为模板/脚本，未实机）。

### 交付

- Windows Named Pipe 显式 DACL（仅当前用户 SID）、`PIPE_REJECT_REMOTE_CLIENTS`、令牌文件 ACL 校验；
- 每连接在途请求上限/背压/超时与更大规模并发测试；
- 事件游标重放（`event.replay { after_seq }`）与保留策略；
- 审计查询 API/CLI（`audit.list` / `skein audit list`）与导出（NDJSON，自动脱敏）；
- 设置管理 RPC/CLI（`settings.get/set/list`，schema 校验、默认值、事件与审计）；
- daemon 即服务：systemd user/system、launchd、Windows Service 安装脚本与文档；
- CI 三平台矩阵（Linux 实测、Windows/macOS 编译+单测）、`cargo audit`、许可证清单、SBOM 初版；
- 诊断命令 `skein diagnose --json`（收集脱敏状态与日志摘要）。

### 验收

- Windows 上 `cargo test --workspace` 通过；原生实测运行中 daemon 管道 SDDL 仅含当前用户 SID 允许 ACE、令牌文件为受保护仅当前用户 ACL（跨用户拒绝连接自动化测试仍待后续）；
- 事件断线重连按 `seq` 无丢失（在保留窗口内）；
- 同一 daemon 下 100+ 并发/管道化请求稳定，无饥饿与资源泄漏；
- 设置变更产生事件与审计，重启后保持；
- Linux/macOS/Windows 服务安装/卸载/优雅停止可重复执行。

### 风险

- Windows DACL/服务与 Tauri 打包接口细节多 → 先做最小安全原型 + 自动化测试；
- 事件保留窗口设置不当导致重放缺失 → 快照 + 游标双路径，客户端能检测 `seq` 缺口并回退全量刷新。

## M2：SSH 核心、终端、文件传输与凭据保险库（进行中：阶段二/三/四已交付；虚拟 IP 解析由 M3 交付）

> **当前状态（阶段四 + M3 + M6 补强 + 本机 PTY）**：阶段二交付凭据保险库、`russh` 连接引擎、非交互 exec、远程 PTY、环形输出缓冲、编码转换、断线重连与真实 `sshd` 集成测试；阶段三交付 SFTP 流式传输（进度/取消/校验/续传）、ProxyJump 多跳与 SOCKS5/HTTP CONNECT 代理、主机导入/导出、设置管理、审计查询/导出、事件游标重放、控制面加固与 `skein diagnose --json`；阶段四交付 Vite + React + TypeScript + xterm.js 桌面 GUI、Tauri 共享 IPC/事件桥接、主机/凭据/多标签终端/SFTP/操作中心/设置与诊断页面、托盘单实例与窗口状态保持；M3 已交付 `network_node_id` → 节点当前虚拟 IP 的 SSH 目标解析；M6 已补齐 SSH 主机证书 CA 信任（`@cert-authority`/`@revoked`）与 daemon 崩溃后的会话恢复检查点；本机 PTY shell（`portable-pty 0.9.0`）已补齐并通过 Windows 原生端到端测试（Linux/macOS 共享 Unix 代码路径未原生运行）。凭据/DEK 轮换仍属后续范围。

### 阶段二已交付并验证

- 凭据保险库：OS Keychain 优先 + 0600 主密钥加密文件后备；每条凭据随机 DEK + XChaCha20-Poly1305 信封加密，AAD 绑定 `credential_ref`/类型；CLI 秘密仅从 stdin 单向写入，响应只含元数据；主机 `credential_ref` 存在性/类型校验；引用中删除返回 `conflict`。
- `russh` 0.66 连接引擎：密码、公钥（含带口令 OpenSSH 私钥 JSON 信封）、`ssh-agent`；known_hosts 校验（`strict`/`accept_new`/`insecure`，默认 TOFU）、SHA-256/SHA-512 主机密钥 pin、算法偏好、连接超时与 keepalive。
- `skein exec`：主机或已有会话目标；结构化 `ExecResult`（exit status、stdout/stderr、耗时、截断标记）；作为 `exec` operation 支持 `operation get/wait/cancel`、命令超时、取消和 stdout/stderr 共享 2 MiB 输出上限。
- `skein session open/list/get/read/send/resize/close`：远程 PTY；可配置环形输出缓冲（绝对字节 offset + 每会话 chunk seq）；UTF-8/GBK/GB18030/Big5/Shift_JIS/EUC-JP/Latin-1/Windows-1252 流式编解码并保持多字节边界。
- 断线检测与指数退避重连：可配置最大次数、初始/最大延迟；重连耗尽进入 `failed` 并可关闭；空闲 shell 主动退出不误触发重连。
- 实时事件：`session.status`、`session.resized` 持久化；`session.output` 分块合并、限流并显式标记 `ephemeral=true`，只走内存事件总线、不写入 SQLite，`seq` 使用高半区避免与持久事件冲突。
- 测试：真实 OpenSSH `sshd` 自包含集成测试（临时用户/端口/host key/client key，结束清理）、密码/公钥/加密私钥/Agent 认证、exec、异步取消/超时、输出截断、PTY IO/resize/多会话、GBK 与环形缓冲、重连、strict/TOFU/pin/密钥变更拒绝、事件与磁盘无明文断言；CLI 端到端驱动。

### 阶段三已交付并验证

- **SFTP**：`skein sftp put/get` 支持主机或已有会话目标；4 KiB–4 MiB 分块流、默认 512 MiB 上限（可配置至 64 GiB）、`sftp.progress` ephemeral 进度事件、`operation.cancel` 取消、SHA-256 完整性校验、可选限速、基于前缀校验的上传/下载断点续传；上传/下载先写 staging/`.skein-part`，校验后安装。
- **跳板与代理**：主机可配置有序 `jump_host_ids`（递归展开、环检测、删除引用保护）与 `proxy_url`/`proxy_credential_ref`（`socks5://` 含认证、`http://` 即 HTTP CONNECT 含 Basic 认证）；代理明文密码不得出现在 URL 中；支持敏感设置 `proxy.default_credential_ref`；代理/跳板主机的 `host.test_connection` 走真实 SSH 认证并返回 `route`/`authenticated`/`error_code`。
- **导入/导出**：版本化 `skein.hosts` JSON，包含分组、标签、全部连接参数、跳板与 `credential_ref`/`proxy_credential_ref`，不含任何秘密；未知字段（包括 `password`）拒绝；`host.import` 支持 dry-run、`fail|skip|overwrite|rename` 冲突策略、ID/名称映射、缺凭据警告与原子事务。
- **设置**：`settings get/set/list`、强 schema/范围校验、默认值、敏感项只接受 `credential_ref`/`null`、明文字段拒绝、`settings.updated` 事件、审计与重启持久化；`transfer.*`、`events.retention*`、`audit.retention_max_rows`、`diagnostics.log_tail_lines` 直接影响对应子系统。
- **审计与诊断**：`audit.list`/`audit.export` 支持按 method/resource/outcome/actor/request_id/时间过滤，导出 NDJSON 并在存储层递归脱敏（敏感字段名、PEM、URI 密码）；`skein diagnose --json` 返回脱敏版本、daemon、SQLite、凭据后端、事件保留与内存日志摘要。
- **事件重放**：`event.replay { after_seq, topics?, limit? }`、保留策略（默认 10000 行/168 小时，启动、设置变更、定时与回放前清理）、`resync_required` 缺口检测；`skein events --after-seq` 先订阅再回放并按 seq 去重，缺口以 `conflict` 退出并提示快照回退。
- **控制面加固**：每连接 32 个在途请求上限与 10 秒获取超时（超限返回 `rate_limited`）、排队背压、普通请求 150 秒硬超时、`operation.wait` 按等待时间 + 10 秒放宽；Windows 命名管道创建显式仅当前用户 DACL 并启用 `PIPE_REJECT_REMOTE_CLIENTS`；Unix `0600`/非符号链接与 Windows DACL 令牌校验；120 并发健康请求与 40 并发 `operation.wait` 背压测试。
- **测试**：真实 OpenSSH 集成覆盖 SFTP 二进制/空文件/取消/上传与下载续传/会话目标、两跳 ProxyJump + SFTP、本地认证 SOCKS5/HTTP CONNECT 代理；另有导入导出、设置/审计/诊断、事件重放/保留/缺口、并发控制面及 Windows 全工作区交叉编译验证。

### 阶段四已交付并验证（桌面 GUI）

- **前端工程**：Vite 8 + React 19 + TypeScript + xterm.js，本地打包到 `crates/skein-gui/frontend/dist`，由 Tauri `frontendDist` 加载，不依赖 CDN；提供 `npm run build`、`npm run typecheck`、`npm test`（Vitest + Testing Library 共 24 项）。
- **Tauri 本地桥接**：共享长连接 RPC（只读方法可重连重试，写操作仅带幂等键重试）、独立事件长连接（订阅 + 游标 `event.replay` 补齐 + 缺口 resync 通知 + 退避重连）、统一 `SkeinError` 序列化与 daemon 离线重连提示。
- **页面与交互（阶段四当时；2026-12-29 批次 1 导航/页面重构见 M6 交付）**：总览；主机与分组（CRUD、分组/标签/搜索筛选、跳板/代理、主机密钥/算法/重连、连通性测试、JSON 导入导出）；凭据保险库（密码/私钥/口令/代理密码掩码单向写入、元数据、引用检查、冲突保护删除）；多标签会话与 xterm.js 终端（`session.output` 订阅 + `session.read` 补偿、输入批处理、fit resize、编码/状态/重连展示）；SFTP 上传/下载（演练预览、进度/取消/等待、SHA-256、续传、限速、历史）；操作中心（operation 列表/详情/等待/取消、事件流、审计筛选分页与 NDJSON 导出）；设置与诊断。
- **主题与国际化**：中/英切换、浅色/深色/跟随系统，全部本地资源。
- **托盘与窗口**：关闭到托盘、托盘菜单（显示/重新连接守护进程/重置窗口位置/退出）、单实例激活（二次启动显示已有窗口）、窗口尺寸/位置/最大化持久化；最小化不覆盖几何、屏外位置回退居中、恢复窗口时先取消最小化并聚焦；Windows 控制台子进程使用 `CREATE_NO_WINDOW`；导出 JSON/NDJSON 写入系统下载目录并避免覆盖。
- **测试与实机验证**：`skein-gui` 新增桥接、导出保存与窗口状态 Rust 单测 8 项（阶段四当时全 workspace 共 93 项，M3 后为 116 项）；前端 24 项单测；Linux Xvfb + D-Bus 下真实启动 daemon 与 GUI，验证 CLI→GUI 实时同步、主机 CRUD/连通性测试、凭据数据库/保险库无明文、真实 `sshd` 终端交互与 resize、SFTP 512 KiB 上传及 SHA-256 校验、事件/审计展示、主题/语言切换、单实例与窗口状态保持。

### 原 M2 后续项状态

- 经虚拟 IP 目标解析已由 M3 交付（`network_node_id` 在 connect 时解析为节点当前虚拟 IP）；
- 凭据轮换/DEK 轮换/跨机加密迁移；
- 本机 PTY shell 已补齐（`portable-pty`，Windows 原生实测；Linux/macOS 共享 Unix 路径未原生运行）；
- SSH 主机证书 CA 信任已由 M6 交付；
- 目录递归/通配符 SFTP 传输、服务端配额/限速策略（按需）；远端目录浏览已补齐（`sftp.list`/`skein sftp ls`/GUI 目录浏览器）。

### 交付

- `russh` 连接引擎：密码/公钥/代理认证、known_hosts 与主机密钥固定、算法偏好；
- `SessionId` 会话管理：多标签/多主机/多会话状态机、断线检测、指数退避重连、会话输出环形缓冲（带 offset/seq）；
- `portable-pty` 本机 PTY + 远程 PTY：交互终端、读取输出、发送输入、调整尺寸、关闭/退出（本机 shell 不暴露 SSH channel/SFTP，继承 daemon OS 权限）；
- 非交互命令执行：结构化结果（exit status、stdout/stderr、耗时），可作为异步操作；
- SFTP 上传/下载：流式分块、进度、取消、校验；operation 持久化与事件；
- 跳板机（ProxyJump 链）、SOCKS5/HTTP 代理、经虚拟 IP/节点目标（M3 已交付：`network_node_id` 解析为节点当前虚拟 IP，节点离线/无虚拟 IP 时返回明确错误）；
- 主机导入/导出（JSON，仅配置与 `credential_ref`，导出可移植性检查）；
- 凭据保险库：OS Keychain + 信封加密、引用计数、存在性校验、轮换/迁移；GUI 凭据管理页（阶段四已交付单向写入、引用检查与删除保护）；
- 设置管理、审计查询、事件重放 UI/CLI（阶段四 GUI 已交付设置、事件重放视图与审计筛选/导出）；
- 会话/终端/传输事件与 CLI 命令：
  `skein session list|attach|send|read|resize|close`、`skein exec`、`skein sftp put|get`。
- 终端与文件传输不经过单帧 16 MiB JSON 限制：采用分块流/独立流式 RPC。

### 验收

- 对本地 OpenSSH 测试服务器完成密码/密钥登录、多会话并发、交互式 PTY resize、命令执行、SFTP 往返校验；
- 断网/重启服务端后会话状态正确迁移，重连策略可配置且可停止；
- 跳板机与代理链路有集成测试（Docker/本地多实例）；
- 凭据明文不进入 SQLite/日志/IPC 响应：通过内存扫描与测试断言验证；
- AI 可通过 `skein --json` 完成主机配置→测试→会话→命令/文件操作全流程，GUI 实时同步。

### 风险

- 本阶段已验证 `russh 0.66` + `russh-sftp 4.0` 组合；若未来服务端扩展能力不足，保持 core 传输接口不变评估替代实现；
- 终端重放与内存占用 → 环形缓冲上限、按会话可配置、敏感输出不落盘；
- 编码转换/宽字符 → 使用成熟编码库（如 `encoding_rs`），状态化管理多字节边界。

## M3：虚拟局域网、节点 Agent 与路径状态（核心已交付；GUI 网络页面与 M5 生产化后续）

> **当前状态（阶段五 + 后续补记）**：本阶段已交付节点身份与准入、协调服务器、透明中继与端到端加密、节点 QUIC 打洞/中继路径状态机、Linux TUN 真实实现与 Windows/macOS 虚拟网卡代码路径、实时状态/事件、CLI 与从已知 SSH 主机部署节点。当时未实现的 M4 端口转发/GUI 网络页面与 M5 生产化（多实例/弱状态/热加载/灰度/OTel/部署资产）均已在后续 M4/M5 阶段交付。

### 已交付并验证

- **节点身份与准入**：Ed25519 节点密钥（`node_id = node_<SHA-256(pub)[..16]>`）、CSR + PoP（enroll/renew）、自建 Node CA 与 Admin CA 分离、节点/服务器/管理证书签发、证书续期与吊销；一次性短期注册令牌（SHA-256 哈希存储、原子消费、恒定时间比较、统一错误）。
- **协调服务器**：`skein-server` 支持 `signaling_only` 与 `signaling_and_relay` 独立角色；QUIC 优先 + TLS/TCP 回退；匿名 TLS 注册（令牌 + CSR + PoP）后所有认证 RPC 强制 mTLS；`node.hello` / `peer.sync` / `peer.address_update` / `relay.allocate` / `relay.release` / `cert.renew` / `node.heartbeat` / `node.goodbye` / `events.subscribe`；协议版本 `[1,1]` 与能力协商；候选地址交换、观察地址与 `cone|unknown` 启发式 NAT 标注；短期 Ed25519 签名中继票据；节点离线检测、吊销复查与 `node.revoked` 通知；独立 Admin CA 的管理面 mTLS 监听。
- **中继服务器**：节点主动出站连接（QUIC 优先/TCP 回退），校验协调票据与会话配对，透明字节转发不解析载荷；节点间叠加内层 TLS 1.3 mTLS（`vela-node-e2e/1`，证书身份绑定 `node_id`）实现端到端加密；每节点带宽令牌桶、并发会话数、会话时长/字节、节点累计字节配额；连接速率限制、认证失败封禁、allow/deny 名单；Prometheus `/metrics`、`/livez`/`/readyz` 与优雅排水。
- **节点运行时**：`skein-agent` 与 daemon 内嵌节点共享 `skein-network`；本地候选地址收集（回环/接口 IPv4）+ 协调观察地址；同端口 UDP mux 分流打洞探测与 QUIC；QUIC 直连、直连失败自动回退中继、`RelayOnly` 强制中继、中继路径周期探测与滞回升级直连；`peer.address_update` 触发候选更新事件；信令断线指数退避重连与心跳；证书到期前续期；RTT/抖动/丢包/吞吐路径指标。
- **虚拟网卡抽象 `VirtualInterface`**：Linux TUN（`/dev/net/tun`、`IFF_TUN|IFF_NO_PI`、`O_NONBLOCK`，`ip` 仅配置 `/32` 地址与虚拟网段路由、MTU/metric，退出清理且默认路由不变）；Windows Wintun（动态加载 `wintun.dll`、PowerShell 配置地址/MTU/metric/路由与冲突检查）；macOS utun（`com.apple.net.utun_control` + `ifconfig`/`route`）；同一时刻最多一个活动网络。
- **实时状态与事件**：`NetworkStatus`（服务器地址/角色、运行时状态、本地节点、虚拟网卡与路由、节点列表、对端路径、汇总、`seq`、最后错误）；`network.node.state` 与 `network.path.changed` 持久化到 `event_log` 并支持订阅/游标重放；中继票据不出现在状态中。
- **CLI/daemon**：`skein network status|connect|disconnect|token create`、`skein node list|enroll|deploy|install-command|revoke`、`skein vip list`；`network.connect` 与 `node.deploy` 为异步 operation（支持 get/wait/cancel、dry-run、幂等键；`network.token.create` 拒绝出现在 batch）；daemon SQLite 迁移 v4 持久化 `network_configs`（不含 token/私钥）；节点材料位于 `<data_dir>/network/`（`node.key`/`node.crt`/`ca.crt`/`enrolled.json`，0600/0700）。
- **节点部署入口**：`node.install-command` 生成正规 Agent 安装命令/服务单元/卸载命令（Linux systemd user/system、macOS LaunchAgent、Windows `sc.exe` 服务）；服务单元与配置不含 token，安装命令中的一次性 token 需按秘密处理；`node.deploy` 通过已知 SSH 主机复用 M2 exec/SFTP，校验二进制 SHA-256、上传配置/CA/一次性 token 文件（0600）、enroll 后删除 token、支持 `systemd_user|systemd_system|user_process|files_only`、可取消并写入审计。

### 验收（Linux 实际运行）

- `skein-network` 单测 10 项；双节点真实协调 + 中继 + 两个 Agent 验证：直连路径数据不经过中继、强制中继/自动回退、中继抓取密文不含明文、中继→直连升级、路径切换事件、中继无数据；
- 真实 Linux TUN：接口/`/32` 地址/虚拟网段路由/MTU/metric、内核 ICMP 往返、候选地址更新事件、退出清理、默认路由不变；
- 身份/准入：一次性 token 语义、证书续期、吊销后拒绝注册与 RPC、管理面拒绝节点证书；
- 配额与可观测性：字节/并发/连接限流、健康与 Prometheus 端点、状态无票据；真实 `sshd` + SFTP 的节点部署/启动/在线/取消/审计/无 token 残留；CLI 经 daemon 的完整生命周期、事件、审计与秘密卫生；
- 全 workspace 共 116 项 Rust 测试通过（Linux，M3 当时）；Windows `x86_64-pc-windows-gnu` 全 workspace `--all-targets` 检查通过；macOS `x86_64-apple-darwin` 的 `skein-network` + `skein-agent` 检查通过（utun 代码路径，C 依赖以主机 ABI 编译）。该条为 M3 当时记录；后续 Windows 10 原生已实测构建/测试（当前 140 项可运行 Rust）、NSIS/便携包、GUI 生命周期、Named Pipe/令牌 ACL、本机 PTY 与 `--no-tun` agent/server/daemon，见 `docs/operations/windows-acceptance.md`；macOS 仍未实机运行。

### 已知限制与后续（历史记录；M4/M5 已交付补记）

- 虚拟局域网当前仅虚拟 IPv4；NAT 类型为基于观察地址的 `cone`/`unknown` 启发式，不是完整 NAT 行为探测；QUIC 连接迁移与 0-RTT 未验证/未启用，地址变化通过重新交换候选与重连恢复。
- 协调与中继当时为单实例 SQLite 弱状态；共享弱状态/多区域/热加载/灰度/OTel/Docker/K8s 资产已在 M5 交付（外部共享状态适配器在 M5 时未实现，后续批次已补齐 Redis/etcd 适配器、共享月度配额与全往返超时并由假服务单测覆盖，真实外部实例与 Docker/K8s 未实机）。
- 当时每节点流量配额按节点累计、无月周期；M5 已增加 UTC 月周期滚动与共享配额，后续批次已支持 Redis/etcd 共享配额（真实外部实例未实机）。
- 证书续期后新信令连接使用新证书；已建立数据面 QUIC 的内层证书轮换需重连，未实现无中断热轮换。
- M3 当时 Windows/macOS 虚拟网卡与部署路径仅交叉编译通过；后续 Windows Wintun 打包/加载、路由冲突检查与单机网卡/IP/路由/MTU/metric/清理已于 2026-12-27 管理员验收通过（Windows 跨机 Wintun 数据面仍待实机验证）、Windows `skein-agent`/`skein-server`/daemon `--no-tun` 已原生运行；macOS 仍未实机。`node.deploy` 面向 POSIX SSH 目标（systemd/user_process/files_only），远程 Windows SSH 部署尚未实现（安装命令模板支持 Windows）。
- M4 已在后续阶段交付端口/服务转发、`skein forward`/`skein service` 与 GUI 虚拟局域网/转发页面；M3 遗留的 M4 项不再阻塞。
- 真实 Wi-Fi/蜂窝网络切换未在物理网卡上验证；候选地址更新与重协商由 `m3_tun` 集成测试覆盖（通过运行时候选提供者测试钩子仅替换发起侧候选，对端保持宿主接口枚举基线，不依赖修改真实网卡）。

## M4：P2P 服务级/端口转发（已交付）

> **当前状态（M4）**：已交付 `service`/`forward` CRUD、SQLite v5 持久化、TCP/UDP 回环转发引擎、目标策略、端口冲突检测、并发/空闲超时、`forward.state`/`forward.traffic` 事件、daemon RPC、`skein service`/`skein forward`/`skein network direct-mode`、GUI 虚拟局域网与转发页面，以及真实双节点（独立网络命名空间、双 TUN）端到端验收。M5 生产化、M6 桌面生命周期与打包发布方案已在后续章节交付（Linux 实测；Windows 原生已实测构建/测试、NSIS、GUI、Named Pipe/令牌 ACL、本机 PTY、`--no-tun` 以及 2026-12-27 管理员验收的 Wintun 单机网卡/IP/路由/清理、WinSW 服务与 MSI `perMachine`；Windows Wintun 跨机转发仍待实机验证；macOS 未原生验证）。

### 交付

- **资源与管理面**：`ServiceSpec` 定义 `network_id`、`node_id`、协议、目标虚拟 IP/端口与 `TargetPolicy`（`allowed_cidrs`/`denied_cidrs`/`allowed_ports`/`denied_ports`）；`ForwardSpec` 引用服务并固化目标快照，含 `bind_address`（默认 `127.0.0.1`）、`local_port`、`enabled`、`status`、`max_connections`、`idle_timeout_ms`、`allow_non_loopback`、`last_error` 与乐观锁 `revision`。SQLite 迁移 v5 新增 `services`、`forwards` 表、唯一索引（网络内名称、协议+地址+端口）与引用约束。
- **数据面（`skein-core::forward`）**：回环 TCP 监听逐连接拨号到目标虚拟 IP，双向流式转发；UDP 为每个本机客户端创建独立出站套接字映射并回收空闲会话；支持连接/会话上限、空闲超时、建连超时、字节/数据报统计与最近错误。目标地址经 OS 虚拟网卡路由进入 M3 的 L3 peer 链路（直连 QUIC 或中继内层 TLS E2E），**不创建新 TUN、不改默认路由、不重新打洞或中继**。
- **路径与生命周期**：250ms 对账循环跟踪网络运行态、虚拟网卡/路由、目标节点在线/VIP/TUN 能力与 peer 路径；`active` 仅在监听就绪且路径可用时保持；对端离线/路径不可达进入 `degraded` 并关闭监听，网络断开/虚拟网卡不可用/启动失败进入 `failed`；`enabled=true` 的目标在恢复后自动重启监听。direct↔relay 切换期间保留监听并利用同一 peer 出站队列与内核 TCP 重传，已建立的转发连接可继续通信。
- **策略与错误**：只能转发已定义的 `service`；目标必须位于虚拟网段且与节点 VIP 一致；拒绝/允许 CIDR 与端口规则在创建/更新时校验，违反返回 `permission_denied`（`details.reason=target_address_denied|target_address_not_allowed|target_port_denied|target_port_not_allowed|target_outside_virtual_network`）。端口冲突返回 `conflict`（`local_port_conflict`/`local_port_in_use`）；非回环绑定必须显式 `allow_non_loopback=true`。所有成功/失败（含策略拒绝与端口冲突）写入脱敏审计。
- **事件与可观测性**：持久事件 `service.created/updated/deleted`、`service.proxy.state`、`forward.created/updated/deleted`、`forward.state`；ephemeral `forward.traffic`（按需每秒推送，高半区 seq，不落盘）。`forward.status` 返回带 `seq` 的 `ForwardStatusSnapshot`（含当前路径与流量），`forward.list/get` 提供同源视图。日志只记录 ID、地址/端口、状态、字节数与错误码，不记录载荷。
- **CLI / daemon / GUI**：新增 `service.list/get/create/update/delete`、`forward.list/get/create/update/delete/start/stop/status`、`network.set_direct_mode` RPC 与 `skein service`、`skein forward`、`skein network direct-mode`；支持 dry-run、幂等键、revision、结构化错误码与批量执行。GUI 新增网络页（网卡/路由/服务器/节点/对端路径与指标/中继/路径事件、连接与模式切换）与转发页（服务/转发 CRUD、启停、实时状态/流量/事件），并在网络页提供注册令牌、安装命令与从 SSH 主机部署 Agent 三个入口。
- **连通性加固**：修复多候选直连超时问题——候选地址非回环优先，并在单个超时窗口内并发竞速 QUIC 握手；虚拟网段地址（TUN/虚拟 IP）从 underlay 候选与对端候选中双向过滤，避免升级直连时经虚拟网卡/中继链路递归连通自身；入站直连早于 peer task 注册时进入有上限的 pending 队列，注册后立即交付，避免启动期直连竞态。

### 验收

- **真实双节点（Linux）**：协调+中继服务器、daemon 内嵌节点（宿主 netns，TUN A）与目标节点（独立 `ip netns`，TUN B）组成 `/30` 虚拟网段；目标节点仅运行 Agent 与绑定到目标虚拟 IP 的 TCP/UDP echo 服务（无 SSH、无公网入站）。本地 `127.0.0.1:<local_port>` 在直连和仅中继模式下均可达目标服务。
- **路径切换与自动恢复**：`network direct-mode relay-only` 后转发保持 `active` 且路径变为 `relayed`，中继指标确认数据经过中继；切回 `auto` 后恢复直连，切换前建立的长连接在升级后继续完成 echo，新连接同样可用；停止目标节点后转发进入 `degraded` 且关闭监听，重启目标节点后自动恢复 `active`；断开虚拟局域网进入 `failed` 并释放端口，重连后自动恢复。
- **安全与策略错误码**：目标地址被拒绝/不在允许列表、端口被拒绝分别返回 `permission_denied`（退出码 4）与稳定 `details.reason`；显式非回环绑定需 `--allow-non-loopback`；端口冲突返回 `conflict`（退出码 5）；未定义 `service` 返回 `not_found`；成功与失败均可在 `audit list` 中查到。
- **资源不变量**：转发启动前后宿主与 netns 的 `ip -o link show`、主机主路由表与默认路由完全一致，证明未新增第二张虚拟网卡或任何路由；删除/停止释放端口；服务被转发引用时删除返回 `conflict`。
- **事件与可观测性**：`skein events --topic "forward.*" --topic "service.*"` 观察到 `service.created`、`forward.created/updated/deleted` 与 `forward.state` 的 `active/degraded/failed/stopped` 全序列；`forward.status.seq` 与事件日志一致；审计输出不含注册令牌。
- **工程校验**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 通过；前端 `npm run typecheck`、`npm test`（25 项）、`npm run build` 通过。
- **跨平台代码检查（M4 当时）**：`x86_64-pc-windows-gnu` 全 workspace `--all-targets` 检查通过；`x86_64-apple-darwin` 的 `skein-network`/`skein-agent`/`skein-core`/`skein-store`/`skein-daemon`/`skein-cli` 检查通过；Windows/macOS 转发与虚拟网卡当时未实机运行（后续 Windows 已完成本机 PTY/NSIS/GUI/`--no-tun` 实测与 2026-12-27 管理员 Wintun 单机网卡/IP/路由/清理验收；Windows 真实 Wintun 跨机转发仍待实机，macOS 未实机）。

### 风险

- 转发依赖本地虚拟网卡存在并安装虚拟网段路由；`--no-tun` 节点不能作为转发监听端或目标端（目标节点须声明 `tun` 能力）。Linux 已实机验证；Windows/macOS 复用同一 Tokio 转发引擎与既有 Wintun/utun 路径，但尚未实机验证。
- 目标服务默认监听目标虚拟 IP（或 `0.0.0.0` 且由防火墙限制）；后续增强已支持目标节点侧显式 `service_proxies` 白名单代理（`service.target_binding=loopback_proxy`），由目标 Agent 在 VIP 端口转发到 `127.0.0.1`，仍复用既有 TUN/直连/中继，不新增网卡/路由。代理引擎 TCP/UDP 回环转发与 CLI/daemon 契约在 Windows 测试通过；Linux 真实 TUN/netns 场景在 WSL Kali 通过；Windows 单机 Wintun 适配器/IP/路由/清理已通过 2026-12-27 管理员验收，Windows 真实 Wintun 跨机路径仍未实机验证。
- 路径切换期间已建立 TCP 连接依赖内核重传与同队列续传；若网络中断超过 TCP 超时或切换期间队列溢出，应用连接仍可能断开并需要客户端重连，但转发本身无需重建。
- UDP 保活/过期采用每客户端会话表与 500ms 回收周期，不提供应用层重传；队列上限与空闲超时需按实际服务调优。
- 当前为单活动网络，转发配置绑定一个 `network_id`/`node_id`；多网络聚合与按租户配额不在本阶段。
- 转发流量统计为进程内原子计数，不持久化历史流量；daemon 重启后从零累计，仅配置、启停意图与最近状态/错误持久化。

## M5：生产级协调服务器与中继服务器（已交付，含明确未验证项）

> **当前状态**：在 M3 的单实例协调/中继数据面、mTLS、Node CA/Admin CA、一次性令牌、短期票据、配额/限流/黑白名单、基础指标、健康检查与排水之上，M5 已交付共享弱状态抽象与 SQLite 共享实现、区域感知中继调度、实例与节点在线弱状态、UTC 月周期配额、配置热加载（含监听地址与 TLS 证书无中断重绑定）、实例排水/恢复、灰度准入与回滚控制、证书/票据/CA 滚动轮换、Prometheus 延迟/错误/配额/路径信号指标、OTLP/HTTP JSON 追踪导出（默认关闭、脱敏）、节点多协调端点故障切换与中继回退、Docker/Compose/systemd/K8s 资产、压测/故障演练脚本、三平台 CI 与许可证/SBOM/审计基线；后续批次已补齐 Redis/etcd 外部适配器（共享弱状态与月度配额、全往返超时、假服务单测覆盖）。未在本环境实机验证的 Docker/K8s、`cargo audit`、Windows/macOS 原生运行与真实外部共享状态实例在验收与已知限制中明确标注。

### 交付

- [x] 独立二进制/模式：Coordination（`signaling_only`）与 Relay（`signaling_and_relay`）分离部署；合并模式仅作便利；
- [x] 完整 mTLS、Node CA/Admin CA 分离、证书续期/吊销、一次性短期注册令牌、短期自验证中继票据；M5 增加票据双公钥过渡与证书滚动；
- [x] 配额/限流/黑白名单/异常检测与封禁：M5 增加 UTC 自然月周期配额（`node_usage_periods`）、跨实例用量 flush/同步、每节点待配对会话上限与带 `retry_after_ms` 的统一拒绝；后续批次已把月度配额读写统一经 `WeakState`（SQLite/内存/Redis/etcd，假服务单测覆盖）；
- [x] 多区域、多实例与水平扩展：`WeakState` 抽象（SQLite 共享/内存）、实例注册与心跳、节点在场共享、跨实例待配对中继、区域/优先级/负载/权重中继调度、中继目录（静态 + 动态心跳）与容量拒绝；后续批次增加 Redis/etcd 外部适配器与共享月度配额；
- [x] 节点故障切换：Agent 支持主/备协调端点与中继回退；`hello`/`peer.sync`/`heartbeat`/`server.draining` 下发健康实例与中继目录；实例停止只清理自己的 presence；
- [x] 配置热加载：`rollout.hot_reload` 文件哈希监听、Unix SIGHUP、mTLS admin `reload`；可热更 limits/observability/rollout/relays/relay 容量/TLS 证书/票据密钥/shared 心跳；监听地址变化时先绑定新监听器再停止旧 accept（已有连接保持）；非法配置/应用失败保留旧配置并回滚；`restart_required` 明确列出不可热更项；
- [x] 健康/就绪检查：`/livez`、`/readyz`（排水/未就绪 503）、`/status` JSON（M5）；
- [x] 灰度升级与回滚：确定性哈希 canary 准入（在消费注册令牌前拒绝并返回稳定实例列表）、`rollout set-canary`（共享运行期覆盖，0 = 回滚/停止灰度）、兼容协议范围协商；支持配合排水与编排器滚动升级/回滚；
- [x] 优雅排水：排水即 `/readyz` 503，拒绝新 register/hello/relay.allocate 并返回替代端点，广播 `server.draining` 节点即时迁移；已有信令、心跳、续期与中继会话继续，`drain_timeout_s` 后强制关闭；`resume` 恢复；K8s `preStop` 集成；
- [x] 证书与密钥轮换：`skein-server cert rotate --kind server|admin-server|ticket|ca`，备份到 `<data_dir>/backups/rotate-*`；服务器证书/票据密钥支持热加载与双公钥窗口；`cert ca-cutover begin/status/promote/complete/rollback` 自动执行 Node/Admin CA 双信任下发、节点 ACK 门禁、提升重签与二次宽限清理，管理面 TLS 支持热替换；
- [x] 可观测性：Prometheus 补齐 RPC 延迟直方图、按方法/错误码计数、信令/中继/会话/配额/拒绝原因/灰度/配置重载/构建信息等指标；OTLP/HTTP JSON 追踪导出（默认关闭、内置零外部 SDK、采样、批量 flush、严格属性脱敏）；结构化日志与审计含 `instance_id`/region/耗时/字节/错误码；
- [x] 部署资产：`deploy/docker/Dockerfile`、`compose.yaml`、Prometheus/OTel collector 配置、systemd 单元（协调/中继/合并）、K8s 清单（RWX PVC、init Job、ConfigMap、多副本 StatefulSet、探针、`preStop` 排水、Service/PDB/NetworkPolicy/ServiceMonitor）、CA/证书生成与轮换脚本；
- [x] 压测与故障演练：`deploy/scripts/load-test.sh`、`fault-drill.sh` 与 `crates/skein-agent/examples/m5_drill.rs`（rolling/failover/load/quota），实测记录见 `docs/operations/benchmarks.md`；
- [x] 工程与安全基线：Linux 全量测试 + `cargo fmt`/`clippy -D warnings`；Windows/macOS CI 编译+跨平台单测；CI `cargo audit`；`scripts/generate-supply-chain.py` 生成可重复的 `THIRD_PARTY_LICENSES.md` 与 CycloneDX 1.5 `sbom.cdx.json`（622 个跨平台第三方包，零未知许可证）；
- [x] 文档同步：`docs/deployment.md`、`docs/operations/benchmarks.md`、协议/安全可观测性/数据模型/平台兼容/里程碑/README 更新。

### 验收

已实际运行（Linux x86_64，2026-12-21）：

- `cargo test --workspace` 全部通过：共 39 个测试二进制、139 项 Rust 测试（含新增 `skein-server/tests/m5_operations.rs` 5 项、`skein-agent/tests/m5_failover.rs` 5 项与 `skein-server` 单元测试）；
- 热加载：可热更 limits/denylist/rollout/relay 容量生效；`network.mtu` 等需重启项被忽略并报告；非法 JSON 被拒绝且 generation 不变；监听地址重绑定后新端口可连、旧端口停止接受、既有连接保持；服务器证书/票据密钥轮换热加载成功；
- 排水/灰度：`drain` 后 `/readyz=503`、`resume` 后 200；`rollout set-canary` 持久化并影响准入；节点收到 `server.draining` 后迁移到稳定实例（本机演练 2 ms）；主协调硬故障后节点自动切换（本机 166 ms）；
- 多实例中继：配置远端中继目录后，协调服务器为节点签发指向该中继的票据，节点实际经远端中继建立 E2E 中继路径；
- 配额：64 KiB 配额下注入 256 个 4096 字节包，触发 `relay_quota_rejections=1`，持久化月度用量 55967 字节 < 65536 字节，`within_quota=true`；月度分桶、跨实例 flush 与上限检查由单元/集成测试覆盖；
- 负载小样本：4 节点/6 条全互联中继会话、32×4096 字节注入包全部送达，debug/loopback 首轮约 24.5 Mbps；最终代码状态经脚本复跑 128×4096 字节全部送达、约 61.3 Mbps，滚动排水 9 ms、故障切换 139 ms（仅验证计数链路，不代表生产容量；见 `docs/operations/benchmarks.md`）；
- OTLP：本地 mock collector 收到 `POST /v1/traces` 与 OTLP JSON；敏感属性名被丢弃、PEM/token 值替换为 `[redacted]`；默认关闭时不产生外部连接；
- 供应链：`python3 scripts/generate-supply-chain.py --check` 通过；许可证 622 包零未知；SBOM 632 组件（含 10 个 first-party workspace crate）；
- 部署资产：shell 脚本 `bash -n`、K8s/Compose YAML 与 ConfigMap JSON 静态校验通过；通配符 SAN 证书初始化通过。

未在本环境实际验证（不得表述为已验证）：

- Docker 镜像构建/Compose 启动（环境无 Docker）；
- Kubernetes 实际 apply/滚动升级/探针/PDB 行为（环境无 kubectl/集群）；
- `cargo audit` 真实 advisory 扫描（CI 已集成；本机 crates.io 镜像 502/504 且 GitHub 预编译包下载超时）；
- Windows/macOS 原生运行时（历史 M5 Linux 记录；Windows 非管理员范围后续已原生验证，见 `docs/operations/windows-acceptance.md`；macOS 仍未原生验证）；
- 跨主机/跨区域共享 SQLite（未实现跨主机共享）与外部 `WeakState` 适配器的真实实例（适配器已实现并由进程内假服务覆盖共享读写、共享月度配额、全往返超时与回退，本机/WSL 无 Redis/etcd 与 Docker/K8s 运行时，真实实例未实机）；
- 真实公网带宽/丢包/大规模节点基准（仅本机 loopback 小样本）。

### 风险

- 弱状态一致性、共享 SQLite 锁竞争与重连风暴 → TTL/幂等缓存、抖动退避、容量预留；跨机高并发使用 Redis/etcd 外部共享状态适配器（真实外部实例未实机）；
- 中继带宽成本与滥用 → 短期票据/月配额/限流/黑白名单；多实例共享 SQLite 或 Redis/etcd 的配额同步存在 flush/1 秒同步窗口，更大规模接入真实外部存储后仍需验证并进一步缩小同步窗口；
- 证书/密钥管理 → 备份/双公钥/自动双 CA 双信任切换已实现并由服务器/agent 集成测试覆盖；多实例共享同一 rollover 文件仍建议预生产演练；
- 配置热加载与监听重绑定 → 新监听绑定失败会回滚并保留旧配置；已通过单元/集成测试，但尚未在真实 K8s Service/负载均衡环境下做长时间稳定性验证。

## M6：完整桌面产品、打包与发布

> **当前状态（已交付；Windows 原生与管理员路径已验，签名/Wintun 跨机路径待验证）**：桌面生命周期（daemon 检测/一键启动/托盘状态/开机自启）、系统服务脚本与模板、SQLite v7 会话崩溃恢复、SSH 主机证书 CA 信任、本机 PTY shell（`portable-pty`）、浅色主题配色整改、Tauri bundle 配置、Linux deb/tar.gz 实际构建与安装冒烟、Windows/macOS 打包与签名/公证模板、发布/校验和/更新验证流水线、用户文档与需求追踪表均已落地。Linux M6 实测；Windows 10 x64 原生（非管理员）已验证构建/测试（2026-12-27 历史基线 201 项可运行 Rust + 16 个文件 / 53 项前端；2026-12-30 顶部导航与默认本机 shell 调整后当前前端 34 个文件 / 135 项，批次 2/3/4 与本次布局调整尚未重新打包与实机点击复验）、NSIS 安装/覆盖升级/卸载、便携 zip、GUI/托盘/关闭到托盘/单实例/`--minimized`/HKCU 自启、Named Pipe 与令牌 ACL、本机 PTY shell、`skein-agent`/`skein-server`/daemon `--no-tun` 运行；2026-12-27 管理员提权验收通过真实 Wintun 单机网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期、MSI `perMachine` 安装/卸载（28 PASS / 0 FAIL，见 `docs/operations/windows-acceptance.md` 第 15 节）。仍未验证：Windows 真实 Wintun 跨机转发/loopback 代理路径、WebView2 引导安装、Authenticode 签名与 macOS 原生安装/utun/签名公证。

### 交付

- [x] 完整 GUI：主机/分组、凭据、多标签会话、SFTP、操作中心、审计/日志、设置、主题与中英文、虚拟局域网/转发页面；
- [x] GUI 界面重构批次 1（2026-12-29，仅自动化验证，未重新打包实机复验）：侧栏收敛为 5 个一级入口（开始/SSH 连接/虚拟局域网/P2P 内网穿透/设置）；开始页 3 张任务卡 + 精简状态 + 最近主机一键连接/空状态；SSH 连接页主机卡片、默认折叠的管理面板与 `user@host:port` 自动拆分三步向导（认证/测试连接/保存并打开终端、高级选项折叠）；终端会话与文件传输作为 SSH 连接二级分区，凭据保险库与操作中心并入设置子页；前端测试 22 个文件 / 78 项通过；
- [x] GUI 界面重构批次 2（2026-12-29，仅自动化验证，未重新打包实机复验）：虚拟局域网页改为 3 步向导（服务器测试/保存、单文件 Agent 导出/打开文件夹/复制启动命令/SSH 部署、连接与节点状态），CA/网络 ID/租户/多端点与诊断等进阶项默认折叠；`skein-agent` 支持无配置文件单二进制运行与 `--background`；前端新增向导/Agent 测试；
- [x] GUI 界面重构批次 3（2026-12-29，仅自动化验证，未重新打包与实机点击复验）：P2P 内网穿透默认一句话说明 + “新建转发”三步极简表单（目标节点、常用 Web 8080/SSH 22/RDP 3389 或自填远程端口、自动建议空闲本机端口）→ 一次“创建并开启”（按需复用/创建 service 后调用既有 forward create/start）；精简列表显示映射、状态、直连/中继、流量、启停/复制/编辑/删除与空状态引导；服务定义 CRUD、协议/绑定地址、`target_binding`、目标策略、实时详情、流量历史、目标代理与事件/审计入口保留在默认折叠的“高级”区。设置页默认仅呈现外观/语言/守护进程/开机自启，凭据保险库/操作中心/软件更新/诊断与版本收进“高级 / 安全与维护”，底层参数与“诊断详情”默认折叠；中英文与浅深主题同步；前端测试 27 个文件 / 100 项通过；
- [x] GUI 批次 4 服务器列表、P2P 内网穿透与一键部署（2026-12-30，基于 `56e3d93`，仅自动化验证）：虚拟局域网进入即显示多服务器列表（`network_servers` v12，增删改查 RPC）与添加/从 SSH 主机一键部署；连接只做 `network.test` + 节点目录读取（不自动入网/建 TUN），记住当前/已连接服务器；节点目录支持多选组建小网与在线节点右键「尝试开启 P2P」，展示 direct/relayed 并可携带预选节点进入「P2P 内网穿透」；「P2P 转发」全量改名「P2P 内网穿透」，Agent/P2P 连接参数不含协调/中继（节点名/`node_id`/VIP/在线/P2P 路径/本机地址）；SSH 主机列表/详情一键部署 Agent（需先连接服务器，多服务器可选，自动 token→单文件导出→SSH 启动→目录确认，无需手写服务器地址）与一键部署中继服务器（Linux ELF/架构校验→上传/quickstart→0600 拉回 CA/Admin→仅回环 SSH Admin 隧道→成功后写列表，失败不写）；`skein-server --json quickstart` 增加 `network_name`；新增 `network.server.list/create/update/delete/deploy` RPC 与 `network_servers` 的 SSH Admin 隧道元数据列；同步 ipc/cli/data-model/architecture/network-boundaries/security/deployment/installation/README 文档；真实 Linux VPS SSH 一键部署与 Windows 打包后 GUI 实机点击待复验；
- [x] GUI SSH 工作区布局调整（2026-12-30，基于 `b20c96e`，仅自动化验证，未重新打包与实机点击复验）：只调整 SSH 连接页布局、不改主题与配色；顶部菜单栏（管理/刷新/离线重连/新建/上次刷新）、左侧 SSH 主机列表（搜索、筛选、折叠管理面板、主机行状态点/选中高亮与菜单）、右侧多会话终端标签、终端下方默认折叠的文件浏览面板（展开复用 FilesPage）；移除顶部「一键部署 Agent」按钮与虚拟局域网提示条，部署入口保留在主机行菜单/详情；旧 sessions/files 子页存储收敛到 SSH 工作区；浅深色与 1120/900/760 窄宽使用现有 tokens；前端测试 33 个文件 / 128 项通过；
- [x] GUI 顶部导航与默认本机 shell（2026-12-30，仅自动化验证，未重新打包与实机点击复验）：移除左侧栏，改为应用顶部菜单栏横排 5 个一级入口（开始/SSH 连接/虚拟局域网/P2P 内网穿透/设置），右侧保留守护进程状态、主题、语言与版本/IPC；默认启动固定进入 SSH 工作区并自动打开一个本机 shell 标签（首次连接尝试一次；已有存活本机会话则复用；自动打开期间显示加载态，失败时才提示并回落到空态）；SSH 顶部工具栏新增「本机 shell」新开入口；主机行支持右键弹出与“…”一致的自定义上下文菜单并应用内屏蔽 WebView 默认右键菜单；浅深色与 1120/980/760 窄宽沿用现有 tokens；测试：更新 `App`/`HostsPage`/`SessionsPage`/`navigation`/`sessionTarget` 并新增 `store` 启动测试，`npm test`（34 文件 / 135 项）、`npm run typecheck`、`npm run build` 通过；未改主题配色、未改迁移 SQL、未改 `docs/operations/windows-acceptance.md` 的 28 PASS；
- [x] 桌面生命周期：单实例激活、关闭到托盘、托盘状态/菜单（显示、启动守护进程、重连、自启、重置窗口、退出）、GUI 检测 daemon/服务并一键启动/自动重连；
- [x] 开机自启：Linux XDG autostart、macOS LaunchAgent、Windows HKCU Run；`--minimized` 进入托盘；
- [x] 系统服务：`deploy/systemd/skein-daemon-{user,system}.service`、`deploy/launchd/dev.skein.daemon.plist`、`deploy/windows/skein-daemon-service.xml`；`scripts/install-daemon.sh`、`.ps1` 支持 install/uninstall/status/幂等；
- [x] 崩溃/重启恢复：SQLite v7 `sessions` 检查点；daemon 重启后 operation `interrupted`、会话按原 ID 重连、关闭会话不复活、锁/套接字清理；真实 kill 测试 `m6_recovery.rs`；M4 真实双节点测试验证 daemon 重启后网络 auto-connect、虚拟接口/路由与原转发恢复 active；
- [x] SSH 主机证书 CA 信任：`@cert-authority`/`@revoked`、host 证书主体/有效期/签名/critical options 校验；单测覆盖；
- [x] Linux 打包：Tauri bundle 配置 + `scripts/package-linux.sh` 产出 `.deb` 与 `.tar.gz`，包含 desktop/icon/systemd/docs/脚本；本机安装与启动冒烟；
- [x] Windows 打包与原生验证：NSIS/MSI 配置、WebView2 `downloadBootstrapper`、sidecar、Wintun 固定哈希下载与资源安装、NSIS hooks、Authenticode 签名脚本；`scripts/package-windows.ps1` 实际产出 NSIS/MSI/便携 zip；NSIS currentUser 安装/覆盖升级/卸载、便携 zip、Wintun 单机网卡/IP/路由/清理、MSI `perMachine` 与 WinSW 生命周期均已原生实测（管理员三项 2026-12-27 通过，28 PASS / 0 FAIL）；
- [x] macOS 打包模板：app/dmg/pkg、sidecar、LaunchAgent、Developer ID 签名与 notarytool/stapler 脚本；
- [x] 更新方案与 UI：`skein.update.v1` 签署清单、Ed25519 验证器、SHA-256/大小/版本/min_version 校验、本地/HTTPS 用户自选源、流式缓存下载、显式确认安装器白名单启动、默认关闭、无官方服务器；真实安装器执行仍待目标平台验收；
- [x] 发布流水线：`scripts/release.sh`、`scripts/verify-release.sh`、`scripts/generate-supply-chain.py`、`.github/workflows/release.yml`（校验和、SBOM、许可证、签名占位）；
- [x] 用户文档：`docs/installation.md`、`cli-ai-guide.md`、`backup-restore.md`、`troubleshooting.md`、`security-review.md`、`updates.md`、`release-process.md`、`requirements-traceability.md`、`operations/m6-acceptance.md`、`releases/v0.1.0.md`。

### 验收

- [x] Linux：`.deb` 安装、`systemd-analyze verify`、daemon/CLI health/version/diagnose、Xvfb + D-Bus GUI 窗口与 IPC 连接冒烟；tar.gz 内容/二进制版本校验；`sha256sum -c`；
- [x] 崩溃恢复：真实 daemon 子进程 kill/restart 测试通过；操作 `interrupted`、会话重连、关闭不复活、锁清理；
- [x] 全量 Rust 测试、严格 Clippy、fmt、前端 typecheck/test/build、SBOM/许可证一致性（最终结果见 `docs/operations/m6-acceptance.md`）；
- [x] Windows 10 原生（非管理员）：140 项可运行 Rust 测试 + 32 项前端测试、NSIS 生命周期、便携 zip、GUI 生命周期、Named Pipe/令牌 ACL、本机 PTY shell（`m2_local_pty.rs`）与 `--no-tun` agent/server/daemon；
- [x] 更新清单 Ed25519 签名验证与篡改资产拒绝测试；
- [x] 用户文档覆盖安装、服务器自部署、节点部署、CLI/AI、备份恢复、故障排查、安全审查、更新与发布；
- [x] Windows 管理员项（真实 Wintun 单机网卡/IP/路由/清理、WinSW 服务生命周期、MSI `perMachine` 实际安装）——2026-12-27 管理员提权验收通过（`SUMMARY: overall=PASS pass=28 fail=0 skip=0`，见 `docs/operations/windows-acceptance.md` 第 15 节）；Windows 真实 Wintun 跨机转发路径仍待实机验证；
- [ ] Windows Authenticode 签名/公证、macOS 原生桌面安装/运行/utun/签名公证（需要在对应 Runner/真机执行后勾选）；
- [ ] 全新系统完整“安装→托盘→自启→升级→卸载”在三个平台的原生桌面实机验收（Linux 已做安装/启动/卸载路径与脚本幂等，完整桌面登录自启需真实桌面会话）；
- [ ] `cargo audit` 真实扫描（CI 已配置；本机网络受限未运行）。

## 贯穿各阶段的 Definition of Done

1. 功能实现落在正确 crate，未破坏依赖规则与资源命名边界。
2. 单元/集成/端到端测试覆盖正常路径、错误码、幂等/dry-run（若适用）与安全边界。
3. `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 通过。
4. 文档与 CLI `system.version` 能力声明同步；未实现能力明确标注里程碑。
5. 新增日志/事件/审计字段不泄露秘密与载荷；错误码符合统一模型。
6. 跨平台差异有明确实现或文档说明，不把未验证平台写成已验证。
7. 关键架构决策更新到对应设计文档或 ADR。

## 明确非目标

- 不把产品改造成 Web 服务器或默认开放 HTTP/TCP 控制 API；
- 不做模拟 GUI 点击的 AI 接口；
- 不把节点 Agent 设计成 C2 载荷或隐蔽后门；
- 不并行维护两套打洞/中继/虚拟网卡/默认路由实现；
- 不混淆“机器互通（虚拟局域网）”与“服务/端口互通（P2P 内网穿透）”；
- 不在客户端内置官方协调/中继服务器默认地址；
- 不以“最小可用 demo”为借口跳过错误码、幂等、审计、安全与可观测性。
