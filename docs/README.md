# Skein 设计文档

本目录描述 Skein 的目标架构与当前落地契约。代码与文档保持同步：每一项标记“已实现”的能力都能在 workspace 中找到实现与测试；“计划中”的能力明确写出归属里程碑，不暗示已经可用。当前代码处于 **M6 桌面产品收尾（桌面生命周期、服务安装器、崩溃恢复、打包发布、签名更新方案与逐条需求追踪）+ M5 生产化 + M4 P2P 服务级端口转发 + M3 虚拟局域网核心 + M2 阶段三 + M1 运维基础 + 桌面 GUI**：SSH/远程 PTY/本机 PTY/SFTP（含远端目录浏览）、跳板/代理、主机证书 CA、虚拟局域网、服务/端口转发（含目标节点侧 `127.0.0.1` 显式代理）、GUI（含浅色主题配色整改）、单实例与多实例协调/中继、节点多端点故障切换、端到端加密中继、共享 SQLite/内存/Redis/etcd 弱状态与月度配额、区域感知中继调度、证书/票据轮换、OTLP/HTTP 追踪导出、Docker/Compose/systemd/launchd/WinSW/K8s 资产、Linux deb/tar.gz 实际构建与安装冒烟、Windows/macOS 打包签名模板均已落地。Windows 10 x64 原生已完成构建/测试、本机 PTY shell、SFTP 目录列表契约/前端目录浏览、目标侧代理引擎/服务绑定与 CLI/GUI、NSIS 安装/覆盖升级/卸载、便携 zip、GUI/托盘/单实例/自启、Named Pipe DACL/令牌 ACL 与 `skein-agent`/`skein-server`/daemon `--no-tun` 验证，并于 2026-12-27 管理员提权验收通过单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期、MSI `perMachine` 安装/卸载（28 PASS / 0 FAIL，见 `docs/operations/windows-acceptance.md` 第 15 节）；WSL Kali（root）已补充实测真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理。仍未实机验证的 Docker/K8s、`cargo audit`、Windows 真实 Wintun 跨机数据面/转发、Windows/macOS 签名公证、macOS 原生运行/安装、真实外部共享状态实例（Redis/etcd）与自动安装更新器在里程碑与验收文档中明确标注。

## 阅读路径

1. 先读 [architecture.md](architecture.md) 理解进程拓扑、crate 依赖与核心不变量。
2. 实现/接入本地控制面时读 [ipc-contract.md](ipc-contract.md) 与 [cli-contract.md](cli-contract.md)。
3. 实现/接入事件流与断线恢复时读 [event-replay.md](event-replay.md)。
4. 处理数据与凭据时读 [data-model.md](data-model.md) 与 [credential-model.md](credential-model.md)。
5. 做组网/穿透时读 [network-boundaries.md](network-boundaries.md) 与 [agent-relay-protocol.md](agent-relay-protocol.md)。
6. 发布或审计时读 [security-observability.md](security-observability.md)、[platform-compatibility.md](platform-compatibility.md)、[milestones.md](milestones.md)。
7. 需要了解与参考项目关系时读 [reference-projects.md](reference-projects.md)。
8. 部署、多实例/多区域、热加载、证书轮换、灰度排水、Compose/K8s 与误操作恢复读 [deployment.md](deployment.md)；实测压测/故障演练记录读 [operations/benchmarks.md](operations/benchmarks.md) 与仓库根目录的 `THIRD_PARTY_LICENSES.md` / `sbom.cdx.json`。
9. 安装/升级/卸载、桌面自启与系统服务读 [installation.md](installation.md)；CLI/AI 使用读 [cli-ai-guide.md](cli-ai-guide.md)；备份恢复读 [backup-restore.md](backup-restore.md)；故障排查读 [troubleshooting.md](troubleshooting.md)。
10. 发布与更新读 [release-process.md](release-process.md)、[updates.md](updates.md)、[security-review.md](security-review.md)；M6 实测与需求逐条核对读 [operations/m6-acceptance.md](operations/m6-acceptance.md)、[requirements-traceability.md](requirements-traceability.md)。

## 实现状态矩阵

| 能力域 | 当前状态 | 代码位置 | 后续里程碑 |
| --- | --- | --- | --- |
| 资源 ID / 统一错误码 / RPC 模型 | 已实现 | `skein-types` | 随 API 版本演进 |
| 主机 CRUD、分组、标签、搜索、`credential_ref`、SSH 算法/主机密钥/重连配置 | 已实现，端到端测试 | `skein-core`、`skein-store`、`skein-daemon`、`skein-cli` | — |
| 主机导入/导出（JSON、dry-run、冲突策略、无秘密） | 已实现，CLI/daemon 集成测试 | `skein-types`、`skein-daemon`、`skein-store`、`skein-cli` | — |
| 跳板机 ProxyJump 多跳、SOCKS5/HTTP CONNECT 代理 | 已实现，真实两跳 sshd 与本地认证代理测试；M3 已交付 `network_node_id` → 节点当前虚拟 IP 解析；M6 已交付 known_hosts `@cert-authority`/`@revoked` 主机证书 CA 信任 | `skein-core`、`skein-daemon`、`skein-cli`、`skein-network` | 需管理员维护 CA 信任文件 |
| 乐观锁 revision | 已实现 | `skein-store`、`skein-cli` | — |
| 凭据保险库（OS Keychain 优先 + 信封加密文件后备）、元数据 CLI、引用校验 | 已实现，真实文件/无明文测试 | `skein-core`、`skein-store`、`skein-daemon`、`skein-cli` | 轮换/迁移、OS Keychain 桌面端实测（M2 后续） |
| dry-run / 幂等键 / 批量 | 已实现 | `skein-core`、`skein-store`、`skein-daemon`、`skein-cli` | 更大规模批量/跨资源事务（按需） |
| 异步 operation 查询/等待/取消 | 已实现（`host.test_connection`、`exec`、`sftp.put/get`、`network.connect`、`node.deploy`、`network.server.deploy`；含 dry-run/幂等/取消；转发启停为同步本地操作） | `skein-daemon`、`skein-store`、`skein-network` | 更多网络运维操作（M5） |
| 实时事件订阅与游标重放 | 已实现（host/group/operation/network.*/service.*/service.proxy.state/forward.created/updated/deleted/state/session/sftp.progress/settings.updated/host.imported；`forward.traffic` 为 ephemeral；`event.replay` + 保留策略 + 缺口检测） | `skein-types`、`skein-store`、`skein-daemon`、`skein-cli` | 归档/压缩（后续） |
| 本地 IPC 认证、版本协商与控制面硬化 | 已实现：Unix 实测；Windows 原生实测命名管道 DACL（仅当前用户 SID）+ `PIPE_REJECT_REMOTE_CLIENTS` + 令牌文件受保护 ACL，另有跨平台编译与单测；32 在途上限/背压/硬超时 | `skein-ipc`、`skein-daemon` | 跨用户拒绝访问自动化与数据库文件 ACL（后续，见 `docs/operations/windows-acceptance.md`） |
| SQLite v12 迁移、WAL、审计、事件日志、设置、网络/转发配置、会话检查点、转发流量历史 | 已实现（M3 `network_configs`；M4 `services`/`forwards`；M5 故障切换端点；M6 `sessions` 崩溃恢复检查点与 v10 `forward_traffic_samples`；v8 `target_binding_json`；v9 内嵌节点 `service_proxies` 白名单；v11 `network_mesh_groups`；v12 `network_servers` 多服务器配置与托管 SSH 隧道元数据；DB 仅保存路径，不含证书/私钥/令牌内容或输出） | `skein-store`、`skein-daemon` | 备份/恢复脚本已交付；daemon RPC 备份为后续 |
| 审计查询/导出与诊断 | 已实现（过滤、NDJSON、递归脱敏、`skein diagnose --json`） | `skein-core`、`skein-store`、`skein-daemon`、`skein-cli` | 诊断包导出（后续） |
| 常驻 daemon、单实例锁、优雅关闭 | 已实现 | `skein-daemon`、`scripts/install-daemon.sh`、`deploy/systemd/*`、`deploy/launchd/*`、`deploy/windows/*` | systemd user/system、launchd 与 WinSW 模板已交付；Windows 原生 ACL/NSIS/GUI 与 2026-12-27 管理员验收的 WinSW `install/start/status/uninstall` 已验；macOS 待原生验收 |
| Tauri 桌面 GUI（Vite/React/TS/xterm.js、托盘、单实例、窗口状态） | 已实现：本地 IPC 桥接、应用顶部菜单栏六入口导航（开始 / SSH 连接 / 虚拟局域网 / P2P 内网穿透 / 远程主机 / 设置；右侧守护进程状态/主题/语言/版本与 IPC；默认启动进入 SSH 工作区并自动打开或复用本机 shell 标签）、SSH 连接为顶部工具栏（本机 shell/管理/刷新/离线重连/新建）+左侧主机列表（“…”菜单与主机行右键菜单，屏蔽默认右键）+右侧终端标签+底部默认折叠文件浏览，凭据保险库与操作中心并入设置子页、三步新建 SSH 连接向导、主机行折叠管理面板/菜单一键部署 Agent/一键部署中继服务器、开始页任务卡/精简状态/最近主机一键连接、虚拟局域网服务器列表+节点目录多选小网+右键尝试 P2P、P2P 内网穿透连接参数（不含协调/中继）、远程主机 WSL 自动发现/启停/连接/切回本机与双向配置共享、SSH/本机终端/SFTP/事件/审计/设置/诊断、中英与浅深主题、窗口几何/单实例/Windows 控制台子进程隐藏、M6 daemon 检测/一键启动/自启/托盘状态；前端 35 个文件 / 145 项单测与构建通过 | `skein-gui` | Windows 原生窗口/托盘/NSIS、WinSW、MSI `perMachine` 与单机 Wintun 已验（2026-12-27）；2026-12-30 服务器列表/一键部署/内网穿透、SSH 工作区布局与顶部导航/本机 shell 启动调整仅自动化验证，未重新打包实机复验；真实 Linux VPS 一键部署 SSH 流程未实机；Windows Wintun 跨机路径待实机；macOS 原生桌面托盘与安装包未实测 |
| `russh` 引擎：密码/公钥/Agent、known_hosts、固定 pin、算法偏好、超时/keepalive | 已实现，真实 `sshd` 集成测试；M6 支持 `@cert-authority`/`@revoked` 主机证书 CA | `skein-core` | 证书主体/critical options 严格校验；CA 自动 cutover 仍为人工流程 |
| 非交互命令执行 `skein exec` | 已实现（主机或已有会话、异步 operation、等待/取消/超时/输出上限） | `skein-core`、`skein-daemon`、`skein-cli` | 输入流式传输（按需） |
| 远程 PTY 会话、输出环形缓冲、发送/读取/resize、编码转换、断线重连 | 已实现，真实 `sshd` 集成测试；M6 增加 SQLite v7 会话检查点与 daemon 崩溃后按原 ID 重连 | `skein-core`、`skein-daemon`、`skein-cli` | 远端 shell 进程/历史输出不恢复 |
| 本机 PTY shell（`portable-pty`） | 已实现：`kind=local`、可选 shell/args/cwd、20ms/16KiB 输出事件与环形缓冲、resize、关闭、审计/幂等、ConPTY `ESC[6n` 应答；Windows 10 原生端到端实测（含默认 PowerShell 与显式 `cmd.exe`） | `skein-daemon`、`skein-cli`、`skein-gui` | 本机会话不写 `sessions` 检查点；Linux/macOS 共享 Unix `openpty` 路径，未原生实测 |
| SFTP 目录浏览与上传/下载 | 已实现：`sftp.list` 结构化目录列表（排序/截断/权限文本/mtime/超时/审计/dry-run）、CLI `sftp ls`、GUI 目录浏览器；上传/下载保留流式分块、进度、取消、大小上限、SHA-256、限速、断点续传 | `skein-core`、`skein-daemon`、`skein-cli`、`skein-gui` | 目录递归/通配符传输（按需） |
| 虚拟局域网节点 / 身份 / 打洞 / 中继 / 状态事件 | 已实现：Ed25519/Node CA/Admin CA/一次性令牌、QUIC+TCP 回退、UDP mux 打洞、非回环优先并发候选竞速、直连↔中继滞回、E2E TLS 1.3（密文断言）、双节点真实集成测试与 GUI 网络页面；M5 增加多协调端点故障切换、`server.draining` 即时迁移、可选中继回退与灰度重定向 | `skein-network`、`skein-agent`、`skein-daemon`、`skein-types`、`skein-gui` | 真实物理网络切换、跨平台实机（后续） |
| 虚拟网卡（Linux TUN / Wintun / utun） | Linux TUN 已实现并真实测试（`/32` 地址、虚拟网段路由、MTU/metric、退出清理、默认路由不变）；Windows Wintun 0.14.1 已打包/加载、路由冲突检查单测通过，2026-12-27 管理员验收通过单机 `Skein` 适配器、`/32` VIP、网段路由、`NlMtu=1380`/metric、默认路由不变与断开清理；macOS utun 代码路径通过交叉检查 | `skein-network`、`scripts/fetch-wintun.ps1`、`scripts/verify-windows-admin.ps1` | Windows Wintun 跨机数据面/转发仍未实机；macOS utun 未实机 |
| 协调服务器与中继服务器数据面 | M5 已实现：mTLS、票据/配对、透明转发、配额/限流/黑白名单/封禁、Prometheus/健康/排水、Admin CA 管理面；多实例弱状态与月度配额（SQLite/内存/Redis/etcd）、区域/负载/权重中继调度、热加载（含 TLS 与监听地址无中断重绑定）、灰度准入与回滚、排水/恢复、证书与票据双公钥轮换、OTLP/HTTP JSON 追踪、Prometheus 延迟/错误/配额指标、Docker/Compose/systemd/K8s 资产与 `--profile shared-state` 示例；STUN 风格 Binding/多观测点 NAT 判定、单侧候选变化 make-before-break 重协商（WSL `m3_tun` 测试钩子注入验证）与 QUIC active migration | `skein-server`、`skein-network`、`skein-agent`、`deploy/` | 真实 Redis/etcd、Docker/K8s 实机验收与真实物理网卡/公网 NAT（后续） |
| 节点/中继服务器入网部署与 SSH 一键部署入口 | 已实现：`skein network/node/vip`、`skein-agent enroll/run/install-command`、经已知 SSH 主机部署 Agent（POSIX：systemd/user_process/files_only）与 `network.server.deploy` 中继服务器（Linux ELF/架构校验、上传/quickstart 端口预检与 `X-Skein-Pid`/PID 校验、拉回 CA/Admin 文件、仅回环 SSH Admin 隧道、Admin `node list` 实测后写列表、失败关闭隧道并清理目录；删除同步清理对应目录）、GUI 一键部署 Agent/中继服务器与安装命令模板；M5 增加 failover 端点 | `skein-daemon`、`skein-cli`、`skein-agent`、`skein-gui` | 远程 Windows SSH 部署与签名安装包（M6）；真实 Linux VPS SSH 一键部署实机待验收 |
| 供应链与工程基线 | 已实现：三平台 CI、`THIRD_PARTY_LICENSES.md`、CycloneDX 1.5 `sbom.cdx.json`、许可证/SBOM 可重复生成与检查、`cargo audit` CI、M6 发布流水线/校验和/Ed25519 更新清单验证器 | `.github/workflows/{ci,release}.yml`、`scripts/`、仓库根产物 | 本机 `cargo audit`、真实签名证书与 Docker/K8s 实机验证（受本环境网络/运行时限制） |
| P2P 内网穿透 | 已实现：`service`/`forward` CRUD、目标策略、`target_binding`（`virtual_ip`/`loopback_proxy`）、TCP/UDP 回环监听、端口冲突/并发/空闲超时、状态机与自动恢复、`forward.state`/`forward.traffic`、v10 流量历史（`forward.traffic.history`/`skein forward history`/GUI 面板）、CLI 与 GUI；活动规则展示不含协调/中继的连接参数；双节点真实直连/中继/切换/离线/重连验收通过 | `skein-core`、`skein-types`、`skein-store`、`skein-daemon`、`skein-cli`、`skein-gui` | 窗口/租户策略（后续） |
| 目标节点侧 `127.0.0.1` 服务代理 | 已实现：Agent 显式 `service_proxies` 白名单、VIP 端口 TCP/UDP 转发、`service-proxy` 能力声明、监听/错误/停止 `service.proxy.state` 事件、本机入网/部署/安装命令与 GUI 网络页配置，内嵌节点白名单 schema v9 持久化并提供 `NetworkStatus.service_proxies` 快照；Windows 引擎/契约/持久化测试通过，WSL Kali Linux 真实 TUN/netns 双节点用例通过 | `skein-agent`、`skein-types`、`skein-store`、`skein-daemon`、`skein-cli`、`skein-gui` | Windows 真实 Wintun 跨机路径仍未实机验证；独立远程 Agent 暂无反向状态通道 |

## 文档写作约定

- **已实现**：当前仓库有可运行实现，并有单元/集成/端到端测试。
- **契约已定型**：类型、错误码、资源命名或配置模型已落代码，运行时尚未实现。
- **计划中**：仅存在于设计文档，归属明确里程碑。
- 所有命令、路径、字段名与代码保持一致；涉及未实现能力时明确标注，不把目标设计表述成现状。
