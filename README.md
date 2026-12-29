# Skein

Skein 是一个本地原生的跨平台 SSH 连接管理器与终端工作台，采用 Rust 实现。产品以常驻守护进程（`skein-daemon`）为唯一状态与能力核心，同时提供：

- 桌面 GUI（Tauri 2 + 原生托盘与窗口）
- 供人类与外部 AI 工具调用的本地 CLI（`skein`）
- 目标机虚拟局域网节点程序（`skein-agent`）
- 用户自行部署的协调/中继服务器程序（`skein-server`）

> 2026-12-29 起产品由 Vela 更名为 Skein。命令、二进制、数据目录、环境变量前缀、服务/自启名与发布产物统一使用 skein 名称；首次以默认数据目录启动会自动复制迁移旧 Vela 数据并保留旧目录，显式目录内也会就地迁移 `vela.db`→`skein.db`；旧环境变量、导入/导出文档与备份归档仍提供兼容读取（详见 [docs/installation.md](docs/installation.md)、[docs/backup-restore.md](docs/backup-restore.md)）。

虚拟局域网与 P2P 内网穿透是产品加分能力，建立在虚拟局域网连通性之上，不抢 SSH 管理与终端操作的主叙事，也不重复创建虚拟网卡、路由或打洞/中继链路。

## 当前状态（M6 桌面产品收尾：完整桌面生命周期、崩溃恢复、打包与发布）

产品以成熟架构为基线推进，已在 M0 骨架、M1 运维基础、M2 SSH 核心链路、M3 虚拟局域网核心、M4 P2P 服务级端口转发、M5 协调/中继生产化与 M6 桌面产品收尾上打通主机管理、远程终端、文件传输、跳板/代理、虚拟局域网、服务/端口转发、多实例自部署服务器、本地 AI 控制面、桌面生命周期、打包发布与崩溃恢复：

已实现并真实测试：

- Cargo workspace 与模块划分：`types / core / store / ipc / daemon / cli / agent / server / gui`
- SQLite v10 持久化、校验和迁移器、WAL、主机与分组 CRUD、标签、搜索、乐观锁、SSH 算法/主机密钥/重连/代理/跳板配置，以及 M3 `network_configs`（v6 故障切换端点、v9 内嵌节点 `service_proxies_json`）、M4 `services`/`forwards`（目标策略、v8 目标绑定、监听配置、启停意图、状态/错误、版本与引用约束）、M6 `sessions` 会话崩溃恢复检查点与 v10 `forward_traffic_samples` 转发流量历史
- 本地 IPC：Unix Domain Socket / Windows Named Pipe，16 字节二进制帧头，HMAC-SHA256 双向认证与版本协商；WSL Linux daemon 可显式使用 `tcp://127.0.0.1:<port>` loopback TCP（仅绑定/接受 `127.0.0.1`，沿用同一 token 双向 HMAC）；Windows 命名管道显式仅当前用户 DACL + `PIPE_REJECT_REMOTE_CLIENTS`，Unix/Windows 令牌文件权限/ACL 校验（Windows 原生已实测管道 SDDL 仅当前用户 SID 与令牌受保护 ACL）
- 常驻 daemon：单实例锁、私有令牌文件（0600/当前用户 ACL）、优雅关闭、结构化日志、每连接 32 个在途请求上限、排队背压与请求硬超时、120+ 并发请求测试
- CLI 通过本地 IPC 连接 daemon（绝不直接访问数据库），输出结构化 JSON
- 远程主机 / WSL（2026-12-30，WSL Kali 实机闭环验证）：顶部菜单新增「远程主机」，自动发现 `wsl -l -v` 发行版、WSL 版本、运行状态与 Linux 客户端安装/运行状态；显式「启动 / 停止 / 连接 / 连接本机」可一键把随包 `linux/skein-daemon`、`linux/skein` 安装/更新到 WSL `~/.local/bin`（校验 x86_64 ELF），以 `--ipc tcp://127.0.0.1:<port>` 启动 detached daemon 并验证 token + HMAC 健康检查，GUI 退出默认不停止 Linux 端；停止按钮校验 `daemon.lock` PID 后发送 `SIGTERM` 释放进程；连接后整个 GUI 改由 WSL daemon 驱动（SSH/终端/文件/虚拟局域网/P2P/设置），切回本机不停止 WSL 端；支持双向共享 SSH 密钥与密码（临时口令加密的内存 bundle，不写日志/DB）、SSH 主机配置（保留凭证引用，overwrite 合并）与虚拟局域网服务器配置（`wslpath` 自动转换证书路径），可勾选“连接时自动同步”。Windows 打包脚本同步暂存四个 Linux sidecar 并纳入安装包资源与便携 zip `linux/`。
- 凭据保险库：OS Keychain 优先 + 加密文件后备（0600 主密钥）；逐凭据 DEK + XChaCha20-Poly1305 信封加密，AAD 绑定 `credential_ref`/类型；明文不进入 SQLite、日志、事件和响应
- 主机 `credential_ref`/`proxy_credential_ref` 存在性与类型校验；仍被引用（含跳板引用）时返回 `conflict`
- `russh` + `russh-sftp` 引擎：密码、公钥（含口令私钥 JSON 信封）、`ssh-agent`；TOFU/strict/insecure known_hosts、`@cert-authority`/`@revoked` 主机证书 CA 信任、通配符/hashed 主机模式、固定 pin、算法偏好、超时/keepalive；`ExecResult.route` 暴露 direct/proxy/jump 路径
- 跳板机与代理：ProxyJump 多跳链（递归展开、环检测、删除引用保护）、SOCKS5（用户名/密码）与 HTTP CONNECT（Basic）；代理密码仅经 `proxy_credential_ref` 引用保险库，支持敏感设置 `proxy.default_credential_ref`；代理/跳板连通性测试走真实 SSH 认证路径
- 非交互执行：`skein exec` 支持主机或会话目标，结构化退出状态/stdout/stderr/耗时/截断；异步 operation 支持 get/wait/cancel、超时与输出上限
- SFTP 文件传输与目录浏览：`skein sftp ls` 通过 `sftp.list` 返回规范化目录路径与结构化条目（类型/大小/权限文本/mtime、目录优先排序、条数上限/截断、超时与审计）；`skein sftp put/get` 支持主机或会话目标、流式分块、`sftp.progress` 事件、可取消 operation、大小上限、SHA-256 完整性校验、限速与基于前缀校验的断点续传
- 远程 PTY：`skein session open/list/get/read/send/resize/close`；绝对 offset 环形缓冲、多编码流式解码、断线检测与指数退避重连、重连耗尽进入 `failed`；daemon 被强杀重启后按原 `SessionId` 自动重连（不恢复旧 shell 进程/历史输出）
- 本机 PTY shell：`skein session open --local [--shell PATH] [--cwd DIR] [-- args...]`，由 daemon 以 `portable-pty 0.9.0` 启动本地 shell（Windows 默认 `powershell.exe -NoLogo`，Unix 默认 `$SHELL`/`/bin/sh`），复用 `session.*` 读取/发送/resize/关闭与事件/审计/幂等契约；Windows ConPTY 自动应答 `ESC[6n]`；不写崩溃恢复检查点、不暴露 SSH channel/SFTP、不读取主机凭据
- 实时事件与重放：`event.replay { after_seq, topics?, limit? }`、可配置保留策略、`skein events --after-seq` 先订阅再回放并按 seq 去重；缺口通过 `resync_required` 显式要求快照回退。`session.output`/`sftp.progress`/`forward.traffic` 为 ephemeral 事件；转发流量历史另由 `forward.traffic.history` 查询周期落库样本
- 主机导入/导出：版本化 `skein.hosts` JSON（分组、标签、全部连接参数、`credential_ref`/`proxy_credential_ref`，绝不含秘密），支持过滤、dry-run、`fail|skip|overwrite|rename` 冲突策略、ID/名称映射、跳板环校验与原子事务
- 设置管理：`settings get/set/list`，强 schema、默认值、敏感项只接受 `credential_ref` 或 `null`、拒绝明文秘密、变更事件与审计、重启持久化
- 审计与诊断：`audit list/export`（过滤、NDJSON、自动递归脱敏）；`skein diagnose --json` 输出脱敏的版本、daemon、SQLite、凭据后端、事件保留与最近日志摘要
- 测试：真实自包含 OpenSSH `sshd`（WSL Kali Linux 实测）覆盖密码/公钥/Agent、exec、SFTP 目录列表/二进制/空文件/取消/续传、两跳 ProxyJump、认证 SOCKS5/HTTP 代理、PTY/重连/主机密钥；Windows 原生覆盖 `sftp.list` 契约（dry-run/上限/超时/本机会话拒绝/审计）、目标侧代理 TCP/UDP 回环转发、本机 PTY 端到端（显式 `cmd.exe`/默认 PowerShell/输入/resize/关闭/事件/审计/幂等与 `exec/sftp` 拒绝）、服务目标绑定持久化与就绪单测；WSL Kali Linux 另外实测真实 TUN/netns 双节点 loopback 代理转发（直连/仅中继）；以及导入导出、设置/审计/诊断、事件重放、并发控制面与凭据无泄漏断言
- 桌面 GUI（阶段四）：Tauri 2 + Vite 8 + React 19 + TypeScript + xterm.js，全部本地打包、不依赖 CDN；构建产物由 `frontendDist`（`crates/skein-gui/frontend/dist`）加载
- GUI 本地桥接：共享长连接 RPC（只读方法可安全重连重试，写操作仅在带幂等键时重试）、独立事件长连接（订阅 + 游标 `event.replay` 补齐 + 缺口 resync 通知 + 退避重连）、统一错误模型与 daemon 离线提示
- GUI 服务器与部署改造（2026-12-30，基于 `56e3d93`，自动化验证）：虚拟局域网进入即显示多服务器列表（`network_servers` v12）与「新建服务器」/「从 SSH 主机一键部署」，连接只做 `network.test` + 节点目录读取（不自动入网/建 TUN）；节点目录支持多选组建小网与在线节点右键「尝试开启 P2P」，成功后可携预选节点进入「P2P 内网穿透」；「P2P 转发」全量改名「P2P 内网穿透」，Agent/P2P 结果「连接参数」只展示节点名、`node_id`、VIP、在线状态、P2P 路径与本机访问地址（不含协调/中继）；SSH 主机列表/详情提供「一键部署 Agent」（需先连接虚拟局域网服务器，多服务器可选，自动 token→单文件导出→SSH 启动→目录确认，Agent 自动获得引导参数无需手写地址；导出平台/路径按实际二进制文件头判定）与「一键部署中继服务器」（Linux ELF/架构校验→上传并 `quickstart --json --background` 端口预检与 `X-Skein-Pid` 实例校验→校验 PID 存活→0600 拉回 CA/Admin 文件→仅 `127.0.0.1` SSH Admin 隧道→Admin `node list` 实测→成功才保存服务器列表，失败关闭隧道并清理目录；删除服务器仅清理对应 `<data_dir>/servers/<id>/` 目录）；Windows 打包默认经 WSL 把 Linux `skein-agent`/`skein-server` 放入随包 `linux/`（gitignore，不入库）与便携 zip，GUI 自动定位并校验文件头，缺失时可手填路径；新增 `network.server.list/create/update/delete/deploy` RPC 与批处理/审计/秘密边界；真实 Linux VPS SSH 一键部署与打包后 GUI 实机点击仍待复验
- GUI 页面：应用顶部菜单栏仅保留 6 个一级入口（开始 / SSH 连接 / 虚拟局域网 / P2P 内网穿透 / 远程主机 / 设置；右侧显示守护进程状态、主题、语言与版本/IPC；默认启动进入 SSH 工作区并自动打开一个本机 shell 终端标签）——**开始**（连接 SSH / 组虚拟局域网 / P2P 内网穿透三张任务卡、守护进程/虚拟网卡/本机虚拟 IP/运行中转发精简状态、最近主机一键连接与空状态引导）、**SSH 连接**（默认工作区；顶部工具栏含标题、上次更新时间、本机 shell/管理/刷新/离线重连/新建 SSH 连接；左侧 SSH 主机列表支持搜索与筛选，分组/标签/导入导出/分组管理收进默认折叠的“管理”面板，主机行显示名称、`user@host:port`、状态点与选中高亮，“…”菜单与主机行右键菜单保留新建会话/编辑/复制地址/测试/一键部署 Agent/一键部署中继服务器/文件传输/删除（WebView 默认右键菜单被屏蔽）；右侧为多会话终端标签（复用 SessionsPage 与 TerminalView），单击主机行仅选中高亮，双击主机行或点「新建会话」按钮/菜单每次新建并激活一个终端标签（同一主机可开多个独立会话，已有标签可切换），启动时自动打开一个本机 shell 终端标签（已有存活本机会话则复用，仅首次连接尝试一次；自动打开期间显示加载态，失败时才提示并回落到空状态引导）；终端标签下方为默认折叠的文件浏览面板，展开后复用 FilesPage 的 SFTP 远端目录浏览与传输；“新建 SSH 连接”三步向导：地址支持粘贴 `user@host:port` 自动拆分 → 认证可选已有凭据/密码/私钥并测试连接 → 保存并打开终端；高级选项折叠含分组标签、跳板机、代理、虚拟 IP、编码、超时保活与主机密钥策略）、**虚拟局域网**（网卡/路由/服务器角色/节点/对端路径与指标/中继配额/路径事件、连接与自动/仅中继切换、注册令牌/安装命令/从 SSH 部署、目标侧 127.0.0.1 服务代理白名单）、**P2P 内网穿透**（默认一句话说明 + “新建内网穿透” + 三步极简表单：选目标节点 → 远程端口/常用 Web 8080·SSH 22·RDP 3389 → 自动建议空闲本机端口，一次“新建并启动”；精简列表显示映射、状态、直连/中继与流量、启停/复制/编辑/删除/空状态引导；默认折叠“高级”保留服务定义 CRUD、协议/绑定地址、`target_binding`、目标策略、实时连接/路径详情、流量历史、目标代理与事件/审计入口）、**远程主机**（当前守护进程/本机资源、WSL 自动发现与 Linux 客户端安装/运行状态、显式启动/停止/连接/切回本机、双向配置共享与连接时自动同步）与**设置**（默认仅呈现外观/语言/守护进程/开机自启，“高级 / 安全与维护”统一进入凭据保险库/操作中心/软件更新/诊断与版本，底层参数与诊断技术字段默认折叠）；多标签会话与 xterm.js 终端（输出订阅 + `session.read` 补偿、输入批处理、fit resize、编码/状态/重连展示）和 SFTP 远端目录浏览器与上传/下载（进入目录/上级/面包屑/路径/刷新/选文件下载/上传到当前目录、加载/空/错误态、演练预览、进度/取消/等待、SHA-256、续传、限速、历史）在 SSH 连接页右侧终端及底部文件浏览面板中使用；凭据保险库（密码/私钥/口令/代理密码掩码单向写入、元数据、引用检查、冲突保护删除）与操作中心（operation 列表/详情/等待/取消、事件流、审计筛选分页与 NDJSON 导出）并入设置页“高级 / 安全与维护”入口
- GUI 排版收敛（2026-12-30，按 #485）：保持主题配色与字体族不变，以统一 tokens 收敛字号（12/13/14/20）、字重（400/500）、行高（1.25/1.4/1.45）、32px 控件高度与 4/8/12/16/24 间距；抽出共享 `PageHeader` 统一六个一级页面的标题、副标题、上次更新时间与刷新，SSH 顶部工具栏使用同一组件；TSX 内联字号/字重清零，长主机名/路径/端点省略号并提供 `title`，中英文术语与按钮动词同步（守护进程/凭据/新建/测试连接等）；无头 Chrome 在 1440/1024/900/760 与浅/深主题下截图扫描无横向溢出、无错位重叠；前端 35 个文件 / 145 项测试、`npm run typecheck`、`npm run build` 通过；未打包、未合并、未推送、未实机
- GUI 体验：中/英切换、浅色/深色/跟随系统（浅色为浅灰蓝画布、白色圆角卡片、蓝色主强调与浅色终端）、单实例激活（二次启动显示已有窗口）、关闭到托盘、托盘状态与菜单（状态、显示窗口、启动守护进程、重新连接、开机自启、重置窗口位置、退出）、窗口尺寸/位置/最大化持久化（最小化不覆盖几何，屏外位置回退居中，托盘/单实例激活会还原并聚焦窗口）
- 桌面生命周期（M6）：GUI 检测 daemon/系统服务/可执行文件，离线时提供“启动守护进程”并自动重连；开机自启开关（Linux XDG autostart、macOS LaunchAgent、Windows HKCU Run）默认以 `--minimized` 进入托盘；提供 systemd user/system、launchd、WinSW 模板与 `install-daemon.sh`/`.ps1`；Windows 下 GUI 调用 `reg.exe`/`sc.exe` 探测与自启时使用 `CREATE_NO_WINDOW`，不弹出控制台窗口
- 前端测试：Vitest + Testing Library 共 **35 个文件 / 145 项**，覆盖格式化、主机表单/PATCH/校验、`user@host:port` 解析、三步向导步骤校验与保存、虚拟局域网向导与单文件 Agent 导出、P2P 内网穿透一键创建（选节点 + 常用端口 + 自动建议空闲本机端口 → 复用/创建服务 → 新建并启动）、启停/复制/空状态/高级折叠能力保留、设置默认常用项与“高级 / 安全与维护”入口/诊断详情折叠、顶部导航与旧 `skein.view` 兼容、默认 SSH 启动与自动本机 shell（复用/失败只尝试一次）、SSH 主机单击选中/双击与按钮/右键新建会话、同主机多会话标签、远程主机 WSL 发现/启停/连接/切回本机/连接时自动同步/双向共享、主机行右键菜单与默认右键屏蔽、主机状态推导、开始页/主机页空状态、终端 read 补偿、设置解析、事件归并、输出总线、UI/状态色、i18n、桌面控制 API 错误模型、本机会话目标、SFTP 目录导航、目标侧代理规格解析、浅色终端调色板与主题 token 对比度；Rust 可运行测试在 Windows 全 workspace 运行全绿（当前数量见本节末尾验证记录，`cfg(target_os = "linux")` 的 sshd/TUN/netns 集成测试按平台为空），并在 WSL Kali（root）补充跑通真实 OpenSSH `sftp.list`、真实 TUN/netns M4 loopback 代理、真实 WSL Linux daemon 发现/安装/启停/TCP HMAC 连接/路径转换/配置共享闭环
- 无头 GUI 冒烟（Linux Xvfb + D-Bus）：真实启动 daemon 与 GUI，验证 IPC 连接、CLI 写入后 GUI 实时同步、主机 CRUD 与连通性测试、凭据单向写入且数据库/保险库无明文、真实 `sshd` 终端交互与 resize、SFTP 512 KiB 上传及 SHA-256 校验、事件/审计展示、主题与语言切换、单实例与窗口状态保持
- **M3 节点身份与准入**：Ed25519 节点密钥、CSR + PoP、Node CA 与 Admin CA 分离、证书签发/续期/吊销；一次性短期注册令牌（SHA-256 哈希存储、原子消费、恒定时间比较、统一错误）；自建服务器由 `skein-server init` 生成 CA/证书/票据密钥，零参数起服可使用 `skein-server quickstart`
- **M3 协调服务器**：`skein-server` 的 `signaling_only` / `signaling_and_relay` 角色；QUIC 优先 + TLS/TCP 回退；注册后强制 mTLS；地址交换、`cone|unknown` 启发式 NAT 标注、能力/版本 `[1,1]` 协商、短期 Ed25519 中继票据、离线检测、吊销通知、独立 Admin CA 管理面
- **M3 中继与端到端加密**：节点主动出站连接中继，验签/配对后透明字节转发；节点间内层 TLS 1.3 mTLS（中继不可见明文，集成测试抓取密文断言）；每节点带宽/并发/时长/字节配额、连接限流、allow/deny、认证失败封禁；Prometheus `/metrics`、`/livez`、`/readyz` 与优雅排水
- **M3 节点运行时与路径状态**：候选地址收集与交换、同端口 UDP mux 打洞 + QUIC 直连、直连失败自动回退中继、中继→直连滞回升级、地址变化重协商、信令重连与证书续期；RTT/抖动/丢包/吞吐、直连地址、NAT、中继会话/配额、MTU/metric 状态
- **M3 虚拟网卡**：`VirtualInterface` 抽象；Linux TUN `/dev/net/tun` 真实测试（仅安装 `/32` 地址与虚拟网段路由，MTU/metric，退出清理，默认路由不变）；Windows Wintun 0.14.1 已打包/加载、路由冲突检查单测通过，2026-12-27 管理员验收通过单机 `Skein` 适配器、`/32` VIP、虚拟网段路由、`NlMtu=1380`/metric、默认路由不变与断开清理；Windows 跨机 Wintun 数据面仍未实机；macOS utun 代码路径通过交叉检查（未实机）；单活动网络
- **M3 实时事件与 CLI**：`network.node.state`、`network.path.changed` 持久化事件；`skein network status|connect|disconnect|token create`、`skein node list|enroll|deploy|install-command|revoke`、`skein vip list`；`network.connect`/`node.deploy` 异步 operation（wait/cancel）、`network.token.create` 禁止 batch、令牌/私钥不落 daemon 数据库/审计
- **M3 SSH 虚拟 IP 与部署入口**：SSH connect 时 `network_node_id` 解析为节点当前虚拟 IP；`skein node deploy` 经已知 SSH 主机（复用 M2 exec/SFTP）上传 Agent、校验 SHA-256、0600 临时令牌 enroll 后删除、支持 `systemd-user`/`systemd-system`/`user-process`/`files-only`；`install-command` 生成 Linux/macOS/Windows 正规安装命令，服务单元不含令牌
- **M3 集成测试**：真实 Linux TUN 内核 ICMP 往返、双节点直连不经中继、强制中继/密文抓取、中继→直连升级、路径事件、身份/续期/吊销/Admin 隔离、配额/限流/健康指标、真实 `sshd` 部署/取消/审计/无令牌残留、CLI 端到端与秘密卫生；M3 交付时全 workspace 116 项 Rust 测试通过（M4 后为 119 项）
- **M4 服务/端口转发**：`service` 定义目标（协议、目标虚拟 IP/端口、`TargetPolicy`），`forward` 注册本机监听（默认 `127.0.0.1`、并发/空闲限制、`allow_non_loopback` 显式确认、乐观锁）；SQLite v5 持久化、dry-run、幂等键、端口配置/OS 双重冲突检测、策略拒绝 `permission_denied`、端口冲突 `conflict` 与完整审计
- **M4 转发数据面与状态机**：`skein-core::forward` 实现 TCP/UDP 本机转发（每客户端 UDP 会话映射、空闲回收、流量统计、最近错误）；经虚拟网卡路由复用 M3 直连/中继路径，不创建第二张虚拟网卡、不改默认路由、不重复打洞/中继；`stopped/starting/active/degraded/failed` 状态机、对端离线/网络断开关闭监听、恢复后自动重启、路径切换保持监听且已有 TCP 连接随内核重传继续、运行中更新失败回滚
- **M4 实时事件与 CLI**：`service.created/updated/deleted`、`forward.created/updated/deleted/state` 持久事件，`forward.traffic` ephemeral 事件；`skein forward status` 索引快照与事件 `seq` 对齐；`skein service list|get|create|update|delete`、`skein forward list|get|create|update|delete|start|stop|status|history`、`skein network direct-mode auto|relay-only`；daemon 本地只读 `/metrics`（仅回环）
- **M4 直连与界面**：候选地址非回环优先并并发竞速 QUIC 握手，入站直连在 peer task 注册前进入有界 pending 队列；GUI 新增虚拟局域网与 P2P 内网穿透页面，状态/流量/路径与 CLI 实时一致
- **M4 集成测试**：宿主 TUN 节点 + 独立 netns/TUN 目标节点 + 本地 TCP/UDP echo 服务，验证直连与中继转发、长连接跨中继→直连升级、对端离线降级/恢复、虚拟局域网断开/重连恢复、策略/端口错误码与审计、事件序列、端口释放以及宿主/netns 无新增网卡与路由；Rust workspace 共 119 项测试通过
- **SFTP 远端目录浏览**：新增 `sftp.list`、CLI `sftp ls` 与 FilesPage 目录浏览器（进入目录/上级/面包屑/路径/刷新/选文件下载/上传到当前目录/加载/空/错误态），保留原有上传/下载校验、续传、进度与取消
- **目标节点侧 127.0.0.1 服务代理**：`skein-agent`/节点运行时按显式 `service_proxies` 白名单在 VIP 上对 TCP/UDP 转发到 `127.0.0.1`；`network connect`/`node deploy`/`node install-command`/GUI 网络页可写入白名单，内嵌节点配置由 schema v9 持久化并随 `auto_connect` 恢复；`NetworkStatus.service_proxies` 提供真实快照，监听/错误/停止通过 `service.proxy.state` 实时更新；`service.target_binding=loopback_proxy`（schema v8）由 CLI/GUI 展示并写审计，目标未声明 `service-proxy` 能力时 forward 保持 `degraded`；不新增网卡/路由/打洞/中继
- **M5 多实例与弱状态**：`WeakState` 抽象（SQLite 共享/内存）、`server_instances` / `node_presence` / `pending_relays` / `relay_load` / `server_meta` 共享表、实例心跳与节点在场同步、跨实例待配对中继、UTC 月周期配额（`node_usage_periods`）、区域/优先级/负载/权重中继调度与容量拒绝
- **M5 热加载与发布控制**：`rollout.hot_reload` 文件哈希监听 + SIGHUP + mTLS admin `reload`；limits/observability/rollout/relays/relay 容量/TLS 证书/票据密钥可热更；监听地址变化先绑定新监听再停止旧 accept（已有连接保持）；`/readyz` 就绪门控、`/status` JSON、排水拒绝新 register/hello/allocate 并广播 `server.draining`；灰度准入与 `rollout set-canary`（0 = 回滚）；`cert rotate --kind server|admin-server|ticket|ca` 与备份/双公钥过渡
- **M5 Agent 故障切换**：主/备协调端点与中继回退（`--failover-coordination-url`/`--failover-relay-url`，SQLite v6 持久化）、`server.draining` 即时迁移、灰度重定向不浪费一次性令牌、状态中反映当前活跃端点与候选端点
- **M5 可观测性与部署**：Prometheus 延迟直方图/RPC 错误码/信令/中继/会话/配额/灰度/重载指标；OTLP/HTTP JSON 追踪（默认关闭、采样、脱敏、队列丢弃计数）；Dockerfile/Compose/Prometheus/OTel collector、systemd 单元、K8s manifests（RWX PVC、init Job、多副本 StatefulSet、探针、`preStop` 排水、PDB、NetworkPolicy、ServiceMonitor）、`SKEIN_*` 环境覆盖
- **M5 工程与安全基线**：三平台 CI（Linux 全量测试+供应链检查+`cargo audit`；Windows/macOS 编译+跨平台单测）、`THIRD_PARTY_LICENSES.md`（622 个全平台第三方包，零未知）、CycloneDX 1.5 `sbom.cdx.json`、可重复生成脚本与 CI 一致性检查
- **M5 演练**：`deploy/scripts/fault-drill.sh` / `load-test.sh` 与 `skein-agent` 的 `m5_drill` example；本机实测滚动排水迁移 2–9 ms、主协调硬故障切换 139–166 ms、4 节点/6 条中继会话注入包全部送达、64 KiB 配额下持久化 55967–61862 字节并触发拒绝（详见 `docs/operations/benchmarks.md`）
- **M6 崩溃/重启恢复**：SQLite v7 `sessions` 检查点；`m6_recovery.rs` 真实 kill `skein-daemon` 后验证未完成 operation 标记 `interrupted`、活动会话按原 ID 重连并可继续输入、关闭会话不复活、锁/套接字清理；M4 集成测试验证 daemon 重启后网络 auto-connect 与活动转发自动恢复
- **M6 主机证书 CA**：`skein-core::ssh` 自实现 known_hosts 解析，支持 `@cert-authority`/`@revoked`、主机证书类型/主体/有效期/签名/critical options 校验，保留 `strict`/`accept_new`/`insecure` 与 pin 语义；新增 3 项单元测试
- **M6 桌面与系统服务**：`skein-gui` 探测/启动 daemon、托盘状态、开机自启；`deploy/systemd/*`、`deploy/launchd/*`、`deploy/windows/skein-daemon-service.xml`；脚本支持安装/卸载/状态/幂等与临时 unit 目录验证
- **M6 打包发布**：Tauri bundle 正式配置（Linux deb/rpm、Windows NSIS/MSI + WebView2 引导 + Wintun 安装、macOS dmg/pkg + LaunchAgent）；Linux `.deb`/`.tar.gz` 与 Windows NSIS/便携 zip 已实际构建、安装/运行验证；Windows MSI 已构建，2026-12-27 管理员验收通过干净 `perMachine` 安装到 `C:\Program Files\Skein`、WinSW 服务生命周期与 Wintun 单机实网卡（`SUMMARY: overall=PASS pass=28 fail=0 skip=0`）；Windows 产物未签名（Authenticode 需证书）；macOS 打包与签名/公证脚本及 `.github/workflows/release.yml` 已提供
- **M6 更新与供应链**：`skein.update.v1` 签署清单、Ed25519 校验器（`scripts/verify-update.py`）、SHA-256/校验和、默认关闭自动安装、无官方服务器、回滚文档；Wintun 下载固定 ZIP/DLL SHA-256
- **后续增强（本批）**：`skein-server` 新增 Redis/etcd `WeakState` 适配器与共享月度配额（HINCRBY/CAS、全往返超时、配置/回退/熔断与假服务单测，真实实例未实机）；协调 UDP 端口新增 STUN 风格 Binding 与多观测点 `open|cone|symmetric|unknown` NAT 判定，Agent 本端或对端候选地址变化执行 make-before-break 重协商（WSL `m3_tun` 通过运行时候选提供者测试钩子仅替换发起侧候选验证单侧变化，对端保持宿主接口枚举基线；断言双侧 `AddressUpdated`、不回落中继、ICMP 数据继续）并清理超时 binding，QUIC 启用 active migration 并通过 socket 重绑定单测（真实物理网卡/公网 NAT 未实机）；daemon 新增转发流量历史（v10、周期采样/查询/保留策略/CLI/GUI）与仅回环只读 Prometheus `/metrics`

尚未实现（已在里程碑中明确，不表述为已完成）：

- 凭据轮换/DEK 轮换/跨机加密迁移
- OS Keychain 的真实桌面环境端到端验证（无头环境使用加密文件后备并已验证）
- CA 自动双信任切换：`cert rotate --kind ca` 生成 rollover CA，但节点/服务器批量切换仍为文档化人工流程
- Docker / Kubernetes 实机验证：资产已交付并静态校验，但本开发环境无 Docker/K8s 运行时，未实际拉起集群验收
- 本机 `cargo audit` 结果：CI 已配置；本机受 crates.io 镜像 502/504 与 GitHub 下载超时限制未完成（见 `docs/operations/benchmarks.md`）
- 真实 Wi-Fi/蜂窝/多物理网卡切换、公网对称 NAT 与真实 Redis/etcd 实例尚未实机验证（对应代码/假服务/回环测试已通过）
- Windows 管理员项已于 2026-12-27 实测通过（Wintun 单机网卡/IP/路由/清理、WinSW 服务生命周期、MSI `perMachine` 安装/卸载，28 PASS / 0 FAIL / 0 SKIP，见 `docs/operations/windows-acceptance.md` 第 15 节）；仍未验证：Windows 真实 Wintun 跨机转发/跨机 loopback 代理、WebView2 引导安装、Authenticode 签名、远程 Windows SSH 部署（安装命令模板支持 Windows）与 macOS 原生桌面/安装/utun/签名公证
- Windows 10 原生（非管理员 + 2026-12-27 管理员）已实测：构建/测试（2026-12-27 打包基线 201 项可运行 Rust + 16 文件 / 53 项前端；2026-12-28 修复后自动化基线 207 项 + 16 文件 / 55 项；2026-12-29 批次 3 界面重构后自动化基线 207 项 + 27 文件 / 100 项，批次 2/3 仅自动化验证，尚未重新打包与实机点击复验）、SFTP 目录列表契约/前端目录浏览、目标侧 127.0.0.1 代理引擎与服务绑定契约、NSIS 安装/覆盖升级/卸载、便携 zip、GUI/托盘/单实例/自启、Named Pipe 与令牌 ACL、本机 PTY shell、`skein-agent`/`skein-server`/daemon `--no-tun`、MSI `perMachine`、WinSW 服务、Wintun 单机网卡/IP/路由/清理；WSL Kali Linux（root）已补充实测真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理；仍未实测：Windows 真实 Wintun 跨机转发、WebView2 引导安装、Authenticode 签名与 macOS 原生桌面/安装/utun/签名公证
- 本机 Linux 只实际构建并验证了 deb/tar.gz；RPM/AppImage 的配置与 CI 入口已提供，但本机无 `rpmbuild`/`appimagetool`，未实际产出
- 自动更新仅交付方案、签署清单与本地验证器；默认关闭、没有官方更新源，自动下载/安装 UI 未启用
- 进程崩溃后的会话恢复只重建 SSH/PTY 连接，不恢复远端 shell 进程与历史输出；本机 PTY 会话不写检查点、不跨 daemon 重启恢复

## 快速开始

环境要求：Rust stable（当前工具链 `rustc 1.100.1`）、Node.js 24 + npm（构建/测试桌面前端需要）、Linux 需安装 WebKitGTK 4.1 / GTK3 / librsvg / AppIndicator 开发包。

```bash
cd skein

# 构建并测试前端（Tauri frontendDist 指向 crates/skein-gui/frontend/dist）
npm ci --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend
npm test --prefix crates/skein-gui/frontend

# 修改 crates/skein-gui/icons/icon.png 后重新生成各平台派生图标（需 Pillow）
python3 scripts/generate-icons.py  # Windows 可用 py -3 scripts/generate-icons.py

# 编译整个 workspace（含 Tauri GUI 壳）
cargo build --workspace

# 运行全部测试（单元 + 存储集成 + daemon/CLI 端到端）
cargo test --workspace

# 严格静态检查
cargo clippy --workspace --all-targets -- -D warnings

# Linux 正式打包（release 二进制 + .deb + .tar.gz + SHA256SUMS）
./scripts/package-linux.sh
# 本地安装并验证
sudo dpkg -i dist/linux/skein_0.1.0_amd64.deb
scripts/install-daemon.sh install --mode user --binary /usr/bin/skein-daemon
```

启动常驻 daemon（前台运行，可由 systemd / launchd / Windows Service 托管）：

```bash
./target/debug/skein-daemon --data-dir /tmp/skein-demo
```

在另一个终端通过 CLI 操作正在运行的 daemon：

```bash
SKEIN="target/debug/skein --data-dir /tmp/skein-demo --json"

$SKEIN health
$SKEIN group create --name Edge --description "边缘节点"

# 秘密只从 stdin 单向写入，返回 metadata（含 credential_ref），不回显明文
read -rsp "SSH password: " SKEIN_SECRET; echo
printf '%s' "$SKEIN_SECRET" | $SKEIN credential import \
  --kind ssh-password --label "Prod deploy"
unset SKEIN_SECRET

$SKEIN host create --name "Prod Web" --hostname 127.0.0.1 --port 22 \
  --username deploy --tag prod --tag web --credential-ref cred_<id_from_import>
$SKEIN host list --search web
$SKEIN host test host_<id> --wait
$SKEIN exec --host host_<id> --command "uname -a; printf 'oops' >&2; exit 3"
$SKEIN sftp put --host host_<id> ./artifact.bin /tmp/artifact.bin --verify sha256
$SKEIN sftp get --host host_<id> /tmp/artifact.bin ./artifact.downloaded --verify sha256
$SKEIN session open host_<id> --cols 120 --rows 36
$SKEIN session send ses_<id> --data "printf 'hello\n'\n"
$SKEIN session read ses_<id> --max-bytes 65536
$SKEIN session resize ses_<id> --cols 140 --rows 40

# 本机 PTY shell（无需主机；Windows 默认 PowerShell，Unix 默认 $SHELL 或 /bin/sh）
$SKEIN session open --local --cols 120 --rows 36
$SKEIN session send ses_<id> --data "echo local-ok\n"
$SKEIN session read ses_<id> --max-bytes 65536
$SKEIN session resize ses_<id> --cols 140 --rows 40
$SKEIN session close ses_<id>

$SKEIN events --topic "host.*"
$SKEIN events --after-seq 120 --limit 50

# 主机导入/导出（不含秘密）
$SKEIN host export --output hosts.json
$SKEIN --dry-run host import hosts.json --conflict-policy skip

# 设置、审计与诊断
$SKEIN settings list
$SKEIN settings set transfer.chunk_size_bytes 65536
$SKEIN audit list --method settings.set
$SKEIN audit export --method settings.set --output audit.ndjson
$SKEIN diagnose --json
```

启动桌面 GUI（若 daemon 未运行，可在离线横幅点击“启动守护进程”；也可预先启动同一 `SKEIN_DATA_DIR` 的 daemon）：

```bash
SKEIN_DATA_DIR=/tmp/skein-demo ./target/debug/skein-gui
```

GUI 不直接访问 SQLite，所有读写都通过本地 IPC 转交给守护进程；关闭窗口默认隐藏到托盘，托盘菜单可显示窗口、查看连接状态、启动守护进程、立即重连守护进程、切换开机自启、重置窗口位置或退出；再次启动 GUI 会激活已有实例并还原、聚焦已有窗口而不是打开第二个窗口。最小化事件不会覆盖已保存的窗口几何；启动时若保存的位置不在任一显示器工作区内则回退居中。顶部菜单栏六个一级入口为开始 / SSH 连接 / 虚拟局域网 / P2P 内网穿透 / 远程主机 / 设置，右侧显示守护进程状态、主题、语言与版本/IPC；默认启动进入 SSH 连接工作区并自动打开一个本机 shell 终端标签（仅首次连接尝试一次，已有存活本机会话则复用，失败时才提示），不再以开始页作为默认落地页；SSH 连接页为顶部工具栏（本机 shell/管理/刷新/离线重连/新建与上次更新时间）+ 左侧 SSH 主机列表 + 右侧多会话终端标签布局：主机行显示名称、`user@host:port`、状态点与选中高亮，单击主机行仅选中高亮，双击主机行或点“新建会话”按钮/菜单每次在右侧新建并激活一个终端标签（同一主机可开多个独立会话，已有标签可切换），主机行“更多操作”与主机行右键菜单均保留新建会话/编辑/复制地址/测试/一键部署 Agent/一键部署中继服务器/文件传输/删除（应用内屏蔽 WebView 默认右键菜单；顶部不再显示一键部署 Agent 与虚拟局域网提示条）；终端标签下方为默认折叠的文件浏览面板，展开后复用 SFTP 目录浏览、上传下载与传输历史；点“新建 SSH 连接”粘贴 `user@host:port` 即可自动拆分并走完地址 → 认证（可选已有凭据/密码/私钥并测试连接）→ 保存并打开终端，分组、标签、导入导出与跳板/代理等高级配置收在默认折叠区；P2P 内网穿透页默认提供目标节点 → 常用/自定义远程端口 → 自动建议空闲本机端口的三步表单，一次“新建并启动”（底层按需复用/创建 service 并调用 forward create/start），列表显示映射、状态、直连/中继与流量，并支持启停、复制本机地址、编辑和删除；服务定义、策略、协议/绑定地址、`target_binding`、实时详情、流量历史、目标代理与事件审计收进默认折叠的“高级”区；设置页默认只显示外观/语言/守护进程/开机自启，“高级 / 安全与维护”统一进入凭据保险库/操作中心/软件更新/诊断与版本，底层参数与诊断详情默认折叠。终端支持 SSH 主机与本机 shell 切换（本机 shell 由守护进程运行账户执行并显示权限提示）；浅色主题采用浅灰蓝画布（`#f4f6fa`）、白色圆角卡片、蓝色主强调（`#3f5fe0`）、深灰正文与柔和次级灰、浅色 pill 徽标和浅色终端，深色与跟随系统保持不变。文件传输支持远端 SFTP 目录浏览、选文件下载与上传到当前目录；导出 JSON/NDJSON 由 Tauri 后端写入系统下载目录（不可用时回退到应用数据目录）、自动避免覆盖同名文件，并在提示中返回实际落盘路径。批次 2/3/4 与本次顶部导航/默认本机 shell 调整仅完成自动化验证，尚未在打包后的 Windows GUI 上实机点击复验。

说明：顶部菜单当前为 6 个一级入口（开始 / SSH 连接 / 虚拟局域网 / P2P 内网穿透 / 远程主机 / 设置）；「远程主机」自动发现 WSL 发行版并显示 Linux 客户端安装/运行状态，提供显式启动/停止/连接/切回本机与双向配置共享，GUI 退出默认不关闭 Linux 端。

本批验证：`cargo test --workspace` 329 passed / 2 ignored（两项真实 WSL Kali 集成测试已单独 `--ignored` 运行通过）、`cargo clippy --workspace --all-targets -- -D warnings` 通过、前端 35 个文件 / 142 项通过、`npm run typecheck` 与 `npm run build` 通过。

桌面生命周期、系统服务与打包说明见 `docs/installation.md`、`docs/release-process.md`；CLI/AI 用法见 `docs/cli-ai-guide.md`；崩溃恢复与验收记录见 `docs/operations/m6-acceptance.md`。

校验 Agent / Server 配置：

```bash
./target/debug/skein-agent example-config > /tmp/agent.json
./target/debug/skein-agent --json check --config /tmp/agent.json

./target/debug/skein-server example-config > /tmp/server.json
./target/debug/skein-server --json check --config /tmp/server.json
```

小白快速起服（零参数自动选数据目录、生成 CA/证书/票据密钥/配置并前台启动；重复运行幂等，只有 `--force` 才重建）：

```bash
./target/debug/skein-server quickstart
# 或后台运行（日志写入 <data-dir>/skein-server.log，Windows 不闪窗）
./target/debug/skein-server --json quickstart --background
```

默认采用 `signaling_and_relay` 单实例一体配置（协调 `0.0.0.0:7443`、中继 `0.0.0.0:7444`，管理/健康/指标仅 `127.0.0.1`），TLS SAN 自动包含主机名、`localhost`、局域网 IPv4 与 `skein.local`/`vela.local`。默认目录与进阶覆盖项见 [docs/deployment.md](docs/deployment.md) 的「快速开始（零参数）」。该流程已通过本机自动化测试与前台/后台启动冒烟，**尚未在真实 VPS 上实机验证**。

自部署协调/中继服务器并接入本地节点（客户端不内置任何官方服务器；下面为显式配置/进阶流程）：

```bash
# 1) 生成 Node CA、Admin CA、服务器/管理证书、中继票据密钥与配置；
#    输出中包含 network.network_id、ca_cert_file 等路径
./target/debug/skein-server --json init \
  --data-dir /tmp/skein-server-data --public-host 127.0.0.1

# 2) 在另一个终端启动协调 + 中继 + 管理 + 健康/指标监听
./target/debug/skein-server run --config /tmp/skein-server-data/server.json

# 3) 创建一次性短期注册令牌（--json 响应 result.token 只返回一次）
./target/debug/skein-server --json token create \
  --config /tmp/skein-server-data/server.json --ttl-seconds 600

# 4) 将令牌写入仅当前用户可读的 0600 文件，然后连接 daemon 内嵌节点
chmod 600 /tmp/skein-enroll.token
$SKEIN network connect \
  --network-id net_<init 输出中的 network_id> \
  --node-name local-laptop \
  --coordination-url quic://127.0.0.1:7443 \
  --relay-url quic://127.0.0.1:7444 \
  --ca-file /tmp/skein-server-data/ca.crt \
  --token-file /tmp/skein-enroll.token \
  --auto-connect

# 5) 查询实时状态/节点/虚拟 IP，并订阅网络事件
$SKEIN network status
$SKEIN node list
$SKEIN vip list
$SKEIN events --topic "network.*"

# 6) 通过已知 SSH 主机部署正规节点 Agent（复用 host 的 credential_ref 与 SFTP）
$SKEIN node deploy --host-id host_<id> \
  --network-id net_<network_id> --node-name edge-1 \
  --coordination-url quic://127.0.0.1:7443 \
  --relay-url quic://127.0.0.1:7444 \
  --ca-file /tmp/skein-server-data/ca.crt \
  --agent-binary target/debug/skein-agent \
  --token-file /tmp/skein-enroll-2.token \
  --service-mode user-process

# 7) 主机绑定节点后，SSH connect 自动把 network_node_id 解析为当前虚拟 IP
$SKEIN host create --name edge-1 --hostname edge-1 --username deploy \
  --network-node node_<id>

# 8) 定义目标服务并创建/启动本机转发（复用虚拟局域网路径）
$SKEIN service create --network-id net_<network_id> --name edge-ssh \
  --node-id node_<id> --protocol tcp \
  --remote-virtual-ip 10.88.0.2 --remote-port 22
$SKEIN forward create --name edge-ssh-local \
  --service-id svc_<id> --local-port 2222
$SKEIN forward start fwd_<id>
$SKEIN forward status fwd_<id>
$SKEIN events --topic "forward.*" --topic "service.*"
```

独立 Agent 支持 `skein-agent enroll/run/status/install-command`；`node install-command` 可生成 Linux systemd、macOS LaunchAgent 与 Windows `sc.exe` 安装命令。令牌是一次性且短期的，服务单元与配置文件不含令牌。

M5 多实例、热加载、证书轮换与演练（详见 `docs/deployment.md`）：

```bash
# 生成协调 A/B + 中继 A/B 的共享 CA/SQLite 配置（用于 deploy/docker/compose.yaml）
deploy/scripts/bootstrap-cluster.sh

# 运行实例运维（默认使用配置中的 admin mTLS 端点与数据目录证书）
./target/debug/skein-server --json status --config /tmp/skein-server-data/server.json --live
./target/debug/skein-server --json reload --config /tmp/skein-server-data/server.json
./target/debug/skein-server --json drain  --config /tmp/skein-server-data/server.json --reason upgrade
./target/debug/skein-server --json resume --config /tmp/skein-server-data/server.json
./target/debug/skein-server --json rollout set-canary --config /tmp/skein-server-data/server.json \
  --instance-id <instance_id> --percent 10       # percent=0 即停止灰度/回滚
./target/debug/skein-server --json instances list --config /tmp/skein-server-data/server.json
./target/debug/skein-server --json relays list --config /tmp/skein-server-data/server.json

# 证书/票据轮换（自动备份到 <data_dir>/backups/；ticket 保留 ticket.pub.prev 双公钥窗口）
deploy/scripts/rotate-certs.sh --config /tmp/skein-server-data/server.json --kind server --reload
deploy/scripts/rotate-certs.sh --config /tmp/skein-server-data/server.json --kind ticket --reload

# 故障演练与压测（默认 release，可用 PROFILE=debug 快速运行）
PROFILE=debug deploy/scripts/fault-drill.sh
PROFILE=debug deploy/scripts/load-test.sh

# 供应链产物生成/校验（零未知许可证时返回 0）
python3 scripts/generate-supply-chain.py
python3 scripts/generate-supply-chain.py --check
```

## 仓库结构

```text
skein/
├── Cargo.toml                     # workspace 与统一依赖
├── Cargo.lock                     # 锁定依赖（SBOM/许可证清单来源）
├── THIRD_PARTY_LICENSES.md        # 自动生成的全平台第三方许可证清单
├── sbom.cdx.json                  # 自动生成的 CycloneDX 1.5 SBOM
├── crates/
│   ├── skein-types/                # ID、错误码、事件、RPC、操作、网络契约
│   ├── skein-core/                 # 领域校验、应用服务、SSH/SFTP、凭据端口、TCP/UDP 转发引擎
│   ├── skein-store/                # SQLite v10 迁移与事务性仓储实现（含 failover/service/forward/sessions/network proxies/forward traffic history）
│   ├── skein-ipc/                  # 本地 IPC 帧、握手、传输、客户端
│   ├── skein-network/              # 节点身份/CA/票据、协议、QUIC/TLS、UDP mux、TUN/Wintun/utun
│   ├── skein-daemon/               # 常驻进程、事件总线、操作管理、RPC 分发
│   ├── skein-cli/                  # `skein` 结构化物 CLI
│   ├── skein-agent/                # 目标机节点 Agent（入网、信令故障切换、打洞/中继、虚拟网卡、安装命令、m5_drill example）
│   ├── skein-server/               # 自部署协调/中继/管理/健康指标/热加载/灰度/弱状态服务器
│   └── skein-gui/                  # Tauri 2 桌面壳 + Vite/React/TS/xterm.js 前端
├── deploy/                        # Docker/Compose、systemd、launchd、Windows WinSW/NSIS、K8s、证书与演练脚本
├── scripts/                       # 供应链、打包（Linux/Windows/macOS）、安装 daemon、备份恢复、更新校验与发布
├── .github/workflows/ci.yml       # Linux/Windows/macOS CI 矩阵、audit、供应链检查
├── .github/workflows/release.yml  # 三平台发布、校验和、签名占位与草稿 Release
└── docs/                          # 架构、契约、安全、部署运维、实测与里程碑
```

## 文档索引

- [docs/README.md](docs/README.md)：文档导航与实现状态矩阵
- [docs/architecture.md](docs/architecture.md)：总体架构与模块边界
- [docs/ipc-contract.md](docs/ipc-contract.md)：本地 IPC 认证、帧格式与版本协商
- [docs/cli-contract.md](docs/cli-contract.md)：CLI/JSON/错误码/异步操作契约
- [docs/event-replay.md](docs/event-replay.md)：事件游标重放、缺口检测与快照/回退策略
- [docs/credential-model.md](docs/credential-model.md)：凭据模型与秘密隔离
- [docs/data-model.md](docs/data-model.md)：SQLite schema、事务、幂等与审计
- [docs/network-boundaries.md](docs/network-boundaries.md)：虚拟局域网与 P2P 内网穿透边界
- [docs/agent-relay-protocol.md](docs/agent-relay-protocol.md)：节点、协调与中继协议设计
- [docs/security-observability.md](docs/security-observability.md)：安全与可观测性
- [docs/platform-compatibility.md](docs/platform-compatibility.md)：跨平台差异与兼容性
- [docs/deployment.md](docs/deployment.md)：自部署、多实例/多区域、热加载、证书轮换、排水/灰度、Compose/K8s 与已知限制
- [docs/operations/benchmarks.md](docs/operations/benchmarks.md)：M5 压测/故障演练实测记录与未验证项
- [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) / [sbom.cdx.json](sbom.cdx.json)：全平台依赖许可证清单与 CycloneDX 1.5 SBOM
- [docs/reference-projects.md](docs/reference-projects.md)：Gullix / ligolo-ng 分析与取舍
- [docs/milestones.md](docs/milestones.md)：里程碑、验收标准与风险
- [docs/requirements-traceability.md](docs/requirements-traceability.md)：主人需求 1–10 节逐条追踪与限制
- [docs/installation.md](docs/installation.md)：安装、启动、自启、系统服务、升级与卸载
- [docs/cli-ai-guide.md](docs/cli-ai-guide.md)：CLI/AI 调用、JSON、错误码、operation、事件、dry-run、幂等与批量
- [docs/backup-restore.md](docs/backup-restore.md)：在线一致备份、恢复与回滚
- [docs/troubleshooting.md](docs/troubleshooting.md)：故障排查
- [docs/security-review.md](docs/security-review.md)：安全审查与发布检查清单
- [docs/updates.md](docs/updates.md)：可选、默认关闭的签名更新方案与回滚
- [docs/release-process.md](docs/release-process.md)：打包、签名/公证、发布流水线与验收
- [docs/operations/m6-acceptance.md](docs/operations/m6-acceptance.md)：M6 实测、性能/可访问性与未验证项
- [docs/releases/v0.1.0.md](docs/releases/v0.1.0.md)：M6 发布说明

## 设计原则

1. 本地优先、非 Web 服务器：控制面默认只绑定本地 IPC（Unix Socket / Windows Named Pipe）；WSL Linux daemon 仅可显式启用 `tcp://127.0.0.1:<port>` 回环 IPC，不开放非回环 TCP/HTTP API。
2. 单一事实来源：数据库由 daemon 独占；GUI 与 CLI 通过同一套 IPC 能力操作，不绕过 daemon。
3. AI 是一等用户：所有能力都有结构化 CLI 契约，使用资源 ID、统一错误码、`operation_id`、事件流、dry-run、幂等键与批量。
4. 凭据默认不可见：AI/CLI 只传 `credential_ref`，明文密码/私钥永不跨越 IPC。
5. 一次只建一张虚拟网：`network/node/virtual_ip` 拥有虚拟网卡与路由；`forward/service/local_port` 复用其数据面。
6. 诚实状态：未实现的运行时能力在文档与 CLI 中明确标注阶段，不伪造“已连接”或“已实现”。
7. 可演进协议：IPC、Agent 与 Server 协议从第一天就带版本号、能力协商、错误模型与事件流。
