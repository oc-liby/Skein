# 总体架构与模块边界

## 1. 产品定位与运行形态

Skein 是**本地原生桌面 SSH 连接管理器 + 终端命令工具**，不是 Web 服务器产品：

- 桌面端常驻系统托盘，拥有原生窗口；关闭窗口默认隐藏到托盘，退出由托盘菜单显式触发。
- 核心能力由常驻 `skein-daemon` 提供，独占本地 SQLite、凭据保险库、SSH 引擎、终端/文件传输、虚拟局域网与转发数据面。
- 本地 CLI（`skein`）与 GUI 都只是 daemon 的客户端，通过**本地 IPC**访问同一套 RPC 与事件流。
- 外部 AI 工具和主流模型通过本地 CLI 使用产品；AI 不需要 GUI，不模拟点击，也不读取/修改 SQLite 文件。
- 目标机运行正规的 `skein-agent`（虚拟局域网节点程序），主动出站连接用户自行部署的协调/中继服务器。
- 协调/中继服务器是独立程序（`skein-server`），客户端不内置任何官方服务器地址；用户手动填写协调地址与可选中继地址。

不会出现两个并行控制面（例如 GUI 自己写库、CLI 另开一个 daemon）。所有资源状态变化都在 daemon 内发生，再通过事件总线实时广播给 GUI/CLI 订阅者。

## 2. 进程与信任边界

```text
┌──────────────────────────── 本机（同一用户会话） ────────────────────────────┐
│                                                                             │
│   ┌──────────────┐      本地 IPC（认证 + 版本协商）      ┌───────────────┐   │
│   │  skein-gui    │◄─────────────────────────────────────►│               │   │
│   │ Tauri + 托盘 │                                       │ skein-daemon   │   │
│   └──────────────┘                                       │               │   │
│                                                          │ ┌───────────┐ │   │
│   ┌──────────────┐      本地 IPC（JSON/NDJSON）          │ │ SQLite    │ │   │
│   │  skein CLI    │◄─────────────────────────────────────►│ │ 单实例锁  │ │   │
│   │（人类 / AI） │                                       │ │ 事件总线  │ │   │
│   └──────────────┘                                       │ │ 操作管理  │ │   │
│                                                          │ │ SSH 引擎  │ │   │
│   其他 AI 工具 ──► 调用 skein CLI ──► 本地 IPC             │ │ 凭据保险库│ │   │
│                                                          │ └───────────┘ │   │
│                                                          └───────┬───────┘   │
└──────────────────────────────────────────────────────────────────┼───────────┘
                                                                   │ 出站连接
                              ┌────────────────────────────────────┼─────────────┐
                              │ 用户自行部署的 Skein Server（支持多实例/多区域）▼ │
                              │  ┌─────────────────────┐   ┌──────────────────┐  │
                              │  │ Coordination (信令) │   │ Relay (透明转发) │  │
                              │  │ 注册/鉴权/地址交换  │   │ 主动出站连接模型 │  │
                              │  │ NAT 辅助/中继分配   │   │ 端到端密文透传   │  │
                              │  └─────────────────────┘   └──────────────────┘  │
                              └───────────────────────────────▲─────────────────┘
                                                              │ 主动出站
                                                    ┌─────────┴─────────┐
                                                    │   skein-agent      │
                                                    │ 目标机虚拟局域网节点│
                                                    └───────────────────┘
```

### 信任边界

| 边界 | 认证/隔离手段 | 说明 |
| --- | --- | --- |
| 本机/Windows GUI ↔ daemon | 私有目录 0700、令牌文件 0600、HMAC-SHA256 双向挑战、Unix peer UID 校验；WSL loopback TCP 额外校验绑定与对端均为 `127.0.0.1` | 默认只监听 Unix Socket / Windows Named Pipe；仅 WSL Linux daemon 可显式使用 `tcp://127.0.0.1:<port>`，不监听非回环接口 |
| daemon ↔ 节点/服务器 | TLS 1.3；匿名注册仅用于 `node.register` + 一次性短期令牌 + CSR/PoP，其余 RPC 与中继强制 mTLS 节点证书；Node CA 与 Admin CA 分离 | 已实现（单实例）；详见 `agent-relay-protocol.md` |
| 节点 ↔ 节点 | 直连 QUIC mTLS（`vela-data/1`）；中继路径叠加内层 TLS 1.3 mTLS（`vela-node-e2e/1`） | 中继只转发密文，不解析 SSH 或应用协议；集成测试断言中继看不到明文 |
| daemon ↔ 凭据保险库 | 进程内接口，主密钥保存在 OS Keychain | 秘密不经过 IPC，不出现在日志/审计/数据库明文字段 |
| CLI/AI ↔ 凭据 | 仅 `credential_ref` | 请求模型显式拒绝 `password`、`private_key` 等未知字段 |

## 3. Workspace 与依赖规则

```text
skein-types        （无运行时依赖：ID、错误、事件、RPC、操作、网络契约）
   ▲
   ├── skein-core       （领域校验、应用服务、仓储/凭据端口）
   │      ▲
   │      └── skein-store   （SQLite 迁移与事务性仓储实现）
   │              ▲
   ├── skein-ipc    │       （帧、握手、传输、客户端；只依赖 skein-types）
   │      ▲       │
   │      ├───────┴── skein-daemon  （装配 core + store + ipc，拥有 daemon 状态）
   │      │                 ▲
   │      ├── skein-cli      │
   │      ├── skein-gui      │
   │      └── skein-network  （Ed25519/CA/票据、协议帧、mTLS/QUIC、UDP mux、VIP、限流、TUN/Wintun）
   │             ▲
   │             ├── skein-agent / skein-server（不依赖 store/daemon）
   │             ├── skein-daemon（内嵌节点运行时与 SSH 虚拟 IP 解析）
   │             └── skein-cli（共享网络地址/参数校验）
```

依赖规则：

1. `skein-types` 不依赖任何运行时、数据库或传输库；所有跨进程/跨 crate 的共享数据结构放这里。
2. `skein-core` 只依赖 `skein-types` 与纯工具库，通过端口 trait（`HostRepository`、`OperationRepository`、`CredentialVault` 等）与存储/集成解耦。
3. `skein-store` 实现仓储端口；所有资源写操作在 SQLite 事务中同时完成业务写入、审计、事件 outbox 与幂等记录。
4. `skein-ipc` 不理解 SSH、主机业务或数据库，只处理本地传输、帧、握手、认证与 RPC 响应/事件通道。
5. `skein-daemon` 是唯一同时依赖 `core + store + ipc` 的进程，负责装配与生命周期管理。
6. `skein-cli`、`skein-gui` 只依赖 `skein-types + skein-ipc`（GUI 额外依赖 Tauri 以及桌面自更新所需的 Ed25519/SHA-256/HTTPS 原语），不依赖 `skein-store`（CLI 的 dev-dependency 仅用于集成测试启动 daemon）。
7. `skein-network` 承载跨 Agent/Server/daemon 共享的网络协议、密码学、传输与虚拟网卡抽象，只依赖 `skein-types` 与网络/加密库，不依赖 store/daemon。
8. `skein-agent` 与 `skein-server` 不依赖桌面 daemon 或 SQLite，保证目标机二进制轻量、可交叉编译；`skein-network` 统一协议与 TUN 实现，避免两套打洞/中继/网卡。

## 4. 核心模块职责

### 4.1 `skein-types`

- 资源 ID：带前缀的 UUIDv7（`host_`、`grp_`、`op_`、`req_`、`evt_`、`ses_`、`sub_`、`aud_`、`cred_`、`net_`、`node_`、`vip_`、`fwd_`、`svc_`），JSON 反序列化严格校验前缀与十六进制长度。
- 统一错误码 `ErrorCode` 与结构化 `SkeinError { code, message, retryable, details, request_id }`；CLI 退出码映射固定。
- RPC 信封：`Request { id, method, params, dry_run, idempotency_key }`、`Response { id, ok, result, error, operation_id, meta }`。
- 资源模型：`Host`、`HostDraft`、`HostCreate`、`HostPatch`（区分字段缺省与显式 `null`，含代理/跳板字段）、`Group*`、`Operation*`、`EventEnvelope`/`EventReplayParams`/`EventReplayResult`、`Batch*`、`Health`、`VersionInfo`、`Credential*`、`Session*`、`ExecStartParams`/`ExecResult`、`SftpListParams`/`SftpListPreview`/`SftpListResult`/`SftpEntry`、`SftpPutParams`/`SftpGetParams`/`SftpTransferResult`/`SftpProgress`、`SettingItem`/`SettingsList`、`AuditQuery`/`AuditRecord`/`AuditList`、`HostExportDocument`/`HostImportParams`/`HostImportResult`、`Diagnosis`、`HostKeyPolicy`、`SshAlgorithmPreferences`、`LoopbackServiceProxy`、`ServiceTargetBinding`、`LoopbackProxyStatus`/`LoopbackProxyEvent`。
- 错误码覆盖 `permission_denied`（代理/SFTP/转发权限拒绝）与 `integrity_mismatch`（传输大小/SHA-256 校验不一致）。
- 网络与转发契约：`ServerEndpoints`、`AgentConfig`、`ServerRole`、`DirectMode`、`VirtualInterfaceState`、`PeerPathState`、`PathMetrics`、`RelayInfo`、`PathChangeEvent`、`NetworkStatus`（含 `direct_mode` 与 `seq`）、`TargetPolicy`、`ServiceSpec`/`ServiceCreate`/`ServicePatch`/`ServiceUpdate`、`ForwardSpec`/`ForwardCreate`/`ForwardPatch`/`ForwardUpdate`/`ForwardView`/`ForwardStats`/`ForwardStatusSnapshot`、`ForwardStateEvent`、`ForwardTrafficEvent` 等。

### 4.2 `skein-core`

- `HostService` / `GroupService`：校验、规范化、dry-run 预览、幂等预查、乐观锁校验与事件发布编排。
- 规范化规则：名称/主机名/用户名校验、主机名拒绝 URL/空白/控制字符、标签去重（大小写不敏感）、编码白名单、超时/keepalive/重连范围、主机密钥策略/pin 格式与 SSH 算法白名单。
- `canonical_json` + `request_hash`：对对象键递归排序后计算 SHA-256，用于幂等请求指纹。
- 端口定义：`HostRepository`、`GroupRepository`、`OperationRepository`、`HealthRepository`、`AuditRepository`、`EventPublisher`。
- `CredentialVault` 端口：对象安全接口，列出元数据/校验/写入/按引用回调使用/改标签/删除；没有对应 RPC 暴露秘密。`HostService` 通过该端口强制检查 `credential_ref` 存在与类型兼容。
- `encoding`：编码白名单、严格输入编码、流式输出解码与字符边界安全截断（UTF-8/GBK/GB18030/Big5/Shift_JIS/EUC-JP/Latin-1/Windows-1252）。
- `ring_buffer`：按绝对字节 offset 的有界会话输出环形缓冲。
- `forward`：TCP/UDP 本机转发引擎（`check_local_port_available`、`start_forward`、`RunningForward`）；TCP 按连接允许上限、空闲超时、建连超时并双向流式转发，UDP 为每个本机客户端维护独立出站套接字映射与空闲回收；计数器输出 `ForwardStats`，`RunningForward::stop` 优雅停止并释放监听端口。引擎不感知 TUN/路由，仅拨号目标虚拟 IP。
- `ssh`：`russh` 连接引擎、known_hosts/pin 校验、密码/私钥/Agent 认证、算法偏好、连接超时与 keepalive；提供独立 exec channel 执行器（取消/超时/输出上限）。
- `proxy`：解析并校验 SOCKS5/HTTP CONNECT URL（拒绝 URL 内明文密码），实现无认证/用户名密码 SOCKS5 与 Basic HTTP CONNECT 隧道，映射稳定错误码与 `stage` 细节。
- `sftp`：基于 `russh-sftp` 的目录读取（`sftp_list`：realpath 规范化、`.`/`..` 过滤、目录优先稳定排序、权限文本/mtime、上限/截断）、流式上传/下载、staging/`.skein-part` 安装、SHA-256 完整性校验、限速、取消检查、上传/下载前缀校验续传与大小上限。
- `settings` / `redaction`：设置 schema、默认值、范围与敏感引用校验；统一递归脱敏与文本脱敏（审计/诊断/日志复用）。
- 主机服务：校验 `proxy_url`/`proxy_credential_ref` 类型、跳板存在性/自引用/环，并阻止删除仍被 `jump_host_ids` 引用的主机。

### 4.3 `skein-store`

- 基于 `rusqlite`（bundled SQLite）+ WAL；单连接由 `Mutex` 串行化，适合桌面单用户高可靠性场景。
- 校验和迁移：`schema_migrations` 记录版本、名称、SHA-256；迁移内容被篡改时拒绝启动。
- 查询能力：按名称/主机名/用户名/描述/分组名/标签搜索（转义 `%`、`_`、`\`）、分组过滤、多标签全匹配（大小写不敏感）、排序白名单、分页。
- 写事务：`BEGIN IMMEDIATE` 内完成实体写入、标签替换、审计、事件 outbox、幂等结果，提交后由服务层广播事件。
- 凭据元数据仓储：`credentials` 表 CRUD、按 `credential_ref` 查询主机引用；秘密不进入 SQLite。
- 运维仓储：`settings` 读写/schema/幂等/审计/事件；`event_log` 游标回放与保留清理；`audit_log` 过滤查询与存储层脱敏；数据库诊断统计；`host.import` 原子导入事务。
- 网络配置：迁移 `0004_network.sql` 新增单行 `network_configs`（`network_id`、`node_name`、协调/中继 URL、CA、接口/监听/直连模式、`enable_tun`、`auto_connect`）；**不保存**注册令牌或节点私钥，节点材料位于 `<data_dir>/network/` 文件（0600）。
- 转发持久化：迁移 `0005_forward.sql` 新增 `services`（目标、策略、revision、网络内唯一名称）与 `forwards`（服务引用、目标快照、监听地址/端口、`enabled`、`status`、并发/空闲限制、`allow_non_loopback`、`last_error_json`、revision、唯一名称与唯一协议/地址/端口索引）；迁移 `0008_service_target_binding.sql` 为两张表增加 `target_binding_json`（`virtual_ip` / `loopback_proxy` 默认值）；状态变化与 `forward.state` 事件在同一事务写入。
- 崩溃恢复：daemon 启动时把遗留 `queued`/`running` 操作标记为 `interrupted`。

### 4.4 `skein-ipc`

- 16 字节固定帧头 + JSON payload，最大 16 MiB；帧类型区分握手、请求、响应、事件、心跳与关闭。
- 握手：服务端挑战 → 客户端证明 → 服务端选择版本并反向证明；5 秒单帧超时。
- 传输：Unix Domain Socket（0600、同 UID 校验）与 Windows Named Pipe（`first_pipe_instance`、显式仅当前用户 DACL、`PIPE_REJECT_REMOTE_CLIENTS`）；WSL 远程 daemon 另支持显式 `tcp://127.0.0.1:<port>` IPv4 loopback TCP（解析/绑定/接受均拒绝非回环地址）；令牌文件在 Unix 校验 `0600`/普通文件，在 Windows 校验仅当前用户 DACL，loopback TCP 保持同一 token 双向 HMAC 握手。
- `IpcClient`：后台写任务 + 读任务 + 按 `correlation_id` 匹配的 pending 表 + `broadcast` 事件通道；支持同一连接多请求/响应乱序、事件与心跳。
- 路径解析：`--data-dir` > `SKEIN_DATA_DIR` > 系统 ProjectDirs；`--ipc` > `SKEIN_IPC_ENDPOINT` > 客户端读取 `run/wsl-ipc.endpoint`（有效时）> 默认端点；daemon 自身只使用显式/环境/默认端点，不会把旧发现文件当作监听目标。TCP 模式 daemon 绑定后原子写入发现文件并在退出时删除，非 TCP 启动会清理陈旧文件；旧 `VELA_DATA_DIR`/`VELA_IPC_ENDPOINT` 作为 deprecated 回退；默认目录首次启动自动跨目录迁移旧版本数据，显式目录内 `vela.db` 会就地迁移为 `skein.db`（见 [安装、启动与卸载](installation.md)）。

### 4.5 `skein-daemon`

- 启动顺序：创建私有目录 → 获取 `daemon.lock` 单实例锁 → 读取/创建 IPC 令牌 → 打开数据库并迁移 → 标记中断操作 → 清理陈旧 Socket（TCP 模式跳过）→ 绑定监听 → 启动接受循环。
- 连接生命周期：同 UID 校验 → 握手 → 每连接写任务、事件泵、请求任务集合（允许管道化/并发请求）→ 断连清理 → 关闭时 1 秒优雅排空后中止；每连接 32 在途请求信号量、10 秒获取超时（超限 `rate_limited`）、150 秒/等待宽限硬超时与出站队列背压。
- 事件总线：`tokio::sync::broadcast`；每连接维护独立主题过滤器，事件帧使用连接协商后的协议版本。
- `Vault`：OS Keychain 优先 + 加密文件后备；DEK 信封加密、AAD 绑定、原子 0600 写入、启动时清理孤儿密文；支持单条/全部 DEK 与版本化 KEK 轮换、后台按周期自动轮换，以及 Argon2id + XChaCha20-Poly1305 跨机加密迁移包。
- `SessionManager`：每会话 actor 管理 SSH 连接/远程 PTY（断线检测与指数退避重连）或本机 PTY（`portable-pty`/ConPTY，含 `ESC[6n]` 自动应答、子进程退出检测与终止）；两者共用有界环形输出缓冲、流式解码、20ms/16KiB 分块事件、resize、关闭与 daemon 关闭清理；仅 SSH 会话写 `sessions` 崩溃恢复检查点。
- 操作管理：持久化状态机、取消信号 `oneshot`、等待轮询（50 ms）、终态事件、重启中断标记；支持 `host.test_connection`（直连 TCP 或代理/跳板真实 SSH 探测）、`exec`、`sftp.put`、`sftp.get`、`network.connect`、`node.deploy`、`network.server.deploy`；`sftp.list` 为同步只读 RPC（`OperationManager::list_sftp`），复用主机/会话目标解析与总超时，不创建 operation。
- `NetworkManager`：持有 daemon 内嵌节点运行时（共享 `skein-network`）与单活动网络状态；管理 `network_configs`、`network_mesh_groups`（v11 本地小网提示，不含任何管理员凭据）、`network_servers`（v12 多服务器配置，仅保存 Admin 路径与托管 SSH 隧道元数据）、`<data_dir>/network/` 节点材料与 `<data_dir>/servers/<id>/` 部署拉回文件、自动重连（`auto_connect`）、`network.node.state`/`network.path.changed`/`service.proxy.state` 持久化事件转发、经 Admin mTLS 的令牌创建/节点吊销/节点目录/小网组 CRUD、本机 enroll、`node.install-command`、SSH/SFTP 节点部署与 `server_deploy` 中继部署入口。`network.server.deploy` 成功后通过 `start_local_admin_tunnel` 为远端 loopback Admin 建立仅绑定 `127.0.0.1` 的 SSH 本地转发，并在启动时尝试恢复；失败不写服务器表。实现 `NetworkNodeResolver`，在 SSH connect 时把 `network_node_id` 解析为节点当前虚拟 IP。`network.connect` 仅在用户显式发起时 enroll/建 TUN；携带 `selected_node_ids` 时经 Admin mTLS 校验节点目录并创建/更新含本机与所选节点的小网组。
- `ForwardManager`：管理 `services`/`forwards` 生命周期，串行化变更与 250ms 对账循环；对账网络运行态、虚拟网卡/路由、目标节点/VIP/TUN 能力（`loopback_proxy` 另要求 `service-proxy` 能力）、`target_binding` 与 peer 路径，驱动 `active/degraded/failed` 转换、自动重启监听、`forward.state` 持久事件、`forward.traffic` ephemeral 事件与周期流量历史快照（`forward_traffic_samples`，v10）；支持 dry-run、幂等、乐观锁、运行中更新回滚与 daemon 关闭清理。
- `skein-daemon::metrics`：仅回环只读 Prometheus `/metrics`（默认 `127.0.0.1:9187`，非业务 Web API）；在 `Dispatcher::dispatch` 记录 RPC 方法请求/错误/延迟，结合 IPC 连接、事件、操作与 `ForwardManager` 聚合统计渲染指标，`Health.metrics_listen` 暴露实际地址。
- RPC 分发：统一参数解析、dry-run、幂等预查与审计、批量顺序执行、错误审计；`event.replay`（先清理保留再分页回放）、`settings.*`、`audit.list/export`、`host.export/import`、`system.diagnose`、`network.*`（含 `network.set_direct_mode`、`network.server.list/create/update/delete/deploy/nodes`、`network.group.*`）、`service.*`、`forward.*`、`node.*`；`network.token.create`、`network.server.list/create/update/delete/deploy/nodes`、`network.group.*` 与 `credential.import` 被批量执行拒绝（避免携带秘密/本地路径或可变更远程状态进入批次），`network.server.create/update/delete`、`network.group.*` 也不参与幂等缓存。
- 可观测性：`tracing` 日志层与显式关键事件写入 512 条内存环形缓冲，`system.diagnose` 汇总脱敏 daemon/DB/vault/事件/日志摘要；启动/设置变更/事件重放前/60 秒维护任务清理事件与审计保留窗口。

### 4.6 `skein-cli`

- 薄客户端，只做参数解析、请求构造、JSON/人类输出渲染与退出码映射；绝不打开 SQLite。
- 全局参数：`--json`、`--data-dir`、`--ipc`、`--ipc-timeout-ms`（兼容旧名 `--timeout-ms`）、`--dry-run`、`--idempotency-key`。
- 支持从文件或 stdin 读取 JSON（`--file -`），方便 AI 与脚本调用。
- `skein events --json` 在 stdout 输出纯 NDJSON，stderr 输出订阅确认，便于程序等待就绪。
- SSH 与本地控制命令：`skein credential`、`skein status`、`skein session`、`skein exec`、`skein sftp ls/put/get`（`ls` 别名 `list`/`readdir`）、`skein host export/import`、`skein settings get/set/list`、`skein audit list/export`、`skein diagnose`、`skein events --after-seq`；秘密只从 stdin 单向写入，其余只读元数据或引用。
- 虚拟局域网命令：`skein network status|connect|disconnect|token create|nodes|group create|list|update|delete`、`skein node list|enroll|deploy|install-command|revoke`、`skein vip list`；注册令牌优先从文件/stdin 读取，`network.connect`/`node.deploy` 默认等待对应异步 operation，`--no-wait` 返回 `operation_id`；多选建网使用可重复 `--node-id` 与可选 `--group`，节点目录与小网组管理必须提供 Admin mTLS 证书/私钥/CA 文件。
- 服务与转发命令：`skein network direct-mode auto|relay-only`、`skein service list|get|create|update|delete`、`skein forward list|get|create|update|delete|start|stop|status`；支持 `--file -`、dry-run、幂等键、revision 自动读取与结构化错误码。

### 4.7 `skein-agent` / `skein-server`

- **`skein-network`（共享网络 crate）**：Ed25519 节点身份/CSR/PoP、Node CA/Admin CA/证书、一次性令牌哈希、Ed25519 中继票据；协议信封（含心跳 CA 轮换 ACK）、长度前缀 JSON 帧、数据帧、能力/版本协商；rustls/QUIC TLS 1.3 mTLS；同端口 UDP mux（打洞探测 + QUIC）；VIP 池/校验；令牌桶与连接限流/封禁；`VirtualInterface` 抽象与 Linux TUN、Windows Wintun 实现。
- **`skein-agent`**：库模块 `identity`（`<data_dir>/network/` 0600 材料）、`signaling`（QUIC 优先/TCP 回退、心跳、事件订阅、续期）、`relay_client`（外层 mTLS + 内层 E2E TLS）、`link`（IP/Ping/Pong 数据帧、探测/吞吐统计）、`net`（UDP mux、候选、打洞、入站直连）、`peer`（直连/中继路径状态机与滞回）、`runtime`（注册/重连/状态快照/路由代际校验）、`service_proxy`（显式 `service_proxies` 白名单在 `<VIP>:<virtual_port>` 监听 TCP/UDP 并转发到 `127.0.0.1:<loopback_port>`，含并发/会话上限与统计）、`install`（Linux systemd user/system、Windows 服务模板）；CLI 提供 `check/status/example-config/enroll/run/install-command`，`run`/`install-command` 支持重复 `--service-proxy`。节点主动出站，无入站端口要求。
- **`skein-server`**：`bootstrap`（Node CA、Admin CA、服务器/管理证书、票据密钥、配置与 SQLite 初始化、证书/票据轮换与备份）、`ca_cutover`（dual_trust/promoted/complete 状态机、rollover/previous CA、自动提升与清理）、`coordination`（QUIC + TLS/TCP、注册/hello/peer.sync/address_update/relay.allocate/release/cert.renew/heartbeat/goodbye/events、CA ACK 门禁、离线检测、吊销、灰度准入、区域中继调度、弱状态集成，以及按 `network_groups` 成员关系过滤 peer/中继可见性）、`relay`（mTLS、票据验签（主/旧双公钥）、配对、透明字节转发、月周期配额/限流/黑白名单、排水；月度用量经 `WeakState`）、`cluster`（`WeakState` SQLite 共享/内存后端与区域/负载调度器）、`shared_state`（Redis RESP2 / etcd v3 HTTP JSON 外部弱状态与月度配额适配器、全往返超时、熔断与不可用回退）、`telemetry`（默认关闭的 OTLP/HTTP JSON 导出与脱敏）、`admin`（独立 Admin CA 的 mTLS 管理面与 TLS 热加载：token/node/vip/group CRUD、reload、drain/resume、rollout、instances/relays）、`runtime`/`observability`（热加载控制与监听重绑定、CA 切换监控、实例心跳、健康/就绪/状态与 Prometheus）、CLI（`check`/`example-config`/`init`/`run`/`token`/`node`/`vip`/`status`/`reload`/`drain`/`resume`/`rollout`/`instances`/`relays`/`cert` 含 `ca-cutover`）。
### 4.8 `skein-gui`

- Tauri 2 桌面壳：单窗口、系统托盘、托盘菜单（显示窗口/重新连接守护进程/重置窗口位置/退出）、关闭到托盘、基于私有目录锁与激活信号的单实例激活，以及 `gui-window-state.json` 窗口尺寸/位置/最大化持久化。
- 前端：Vite 8 + React 19 + TypeScript + xterm.js，构建产物位于 `crates/skein-gui/frontend/dist` 并由 Tauri `frontendDist` 本地加载（不依赖 CDN）；提供中/英切换与浅色/深色/跟随系统主题，以及 Vitest + Testing Library 单测。
- 桥接层：`skein-gui` 通过 Tauri command 暴露通用 `bridge_rpc`，使用共享长连接 `IpcClient` 调用同一套 daemon RPC（只读方法可安全重连重试，写方法仅在调用方提供幂等键时重试）；另有独立事件长连接执行 `event.subscribe` + `event.replay` 游标补齐、缺口 resync 通知和指数退避重连，事件经 `skein://event`、`skein://connection`、`skein://resync` 转发给前端。
- WSL 远程主机：`skein-gui::wsl` 在 Windows 上调用 `wsl.exe --exec` 自动发现 `wsl -l -v` 发行版与运行状态；仅对运行中的发行版探测 `~/.local/bin/skein-daemon`、版本、PID 与 `~/.local/share/skein/run/wsl-ipc.endpoint`。显式启动/连接时若不存在或版本不匹配，通过 stdin 原子安装随包 `linux/skein-daemon` 与 `linux/skein` 到 `~/.local/bin`，以 detached `nohup setsid` 启动 `--ipc tcp://127.0.0.1:<port> --metrics-listen off`，轮询 token 并验证 HMAC 健康检查；启动脚本与 TCP 模式 daemon 都发布同一发现文件，发行版内 `skein` CLI 不带 `--ipc` 也会读取该文件连接。GUI 退出不会停止 Linux daemon，只有“停止”读取并校验 `daemon.lock` PID 后 `SIGTERM`（超时 `SIGKILL`）。`DaemonBridge` 支持在 local 与 WSL target 间切换并隔离事件游标/缓存；`wsl_share` 通过现有 RPC 在两个 daemon 间同步凭证（临时口令加密的内存 bundle，不写日志/DB）、主机配置（保留凭证引用、overwrite 合并）与服务器配置（`wslpath` 转换证书路径），支持双向与连接前自动同步。
- 桌面自更新：`skein-gui::update` 是桌面壳本地能力（不进入 daemon 数据库），默认关闭、无内置服务器；用户显式配置本地/HTTPS 清单、Ed25519 公钥与 HTTPS CA 后，清单原始字节先验签再解析，资产下载到 `<data_dir>/updates/cache/<version>/` 并强制校验大小/SHA-256，安装必须显式确认且只启动白名单安装器（不走 shell）。
- 页面：应用顶部菜单栏一级导航固定为开始（SSH/虚拟局域网/P2P 内网穿透三张任务卡、精简状态与最近主机一键连接）、SSH 连接（默认工作区；顶部工具栏含本机 shell/管理/刷新/离线重连/新建与上次刷新时间；左侧 SSH 主机列表含搜索、筛选、默认折叠的分组/标签/导入导出管理面板与三步新建向导，主机行显示名称、`user@host:port`、状态点与选中高亮，“…”菜单与主机行右键菜单均保留新建会话/编辑/复制地址/测试/一键部署 Agent/一键部署中继服务器/文件传输/删除，应用内屏蔽 WebView 默认右键菜单；右侧多会话终端标签复用 SessionsPage/TerminalView，单击主机行仅选中高亮，双击主机行或点「新建会话」按钮/菜单每次新建并激活一个终端标签（同一主机可开多个独立会话，已有标签可切换），启动时自动打开一个本机 shell 标签（已有存活本机会话复用、仅首次连接尝试一次；自动打开期间显示加载态，失败时才回落空状态引导）；终端下方为默认折叠的文件浏览面板，展开后复用 FilesPage 的 SFTP 目录浏览与传输；顶部不显示一键部署 Agent 快捷按钮与虚拟局域网提示条）、虚拟局域网（进入即显示「服务器列表」+「添加服务器」/「从 SSH 主机一键部署」：可保存多条服务器，每行连接/断开、编辑、删除；「连接」= `network.test` + `network.server.nodes`/`network.group.list` 拉节点目录，**默认不 enroll/不建 TUN/不分配本机 IP**，记住当前已连接服务器；连接后显示节点目录含本机/未入网行，支持多选 1..256 个节点并经「确认组建小网」调用 `network.connect`；在线节点行右键菜单「尝试开启 P2P」对单节点组建小网/切换自动直连并展示 direct/relayed，成功后携带 `forward:node:<node_id>` 进入「P2P 内网穿透」并预选目标节点；保留节点组套用/删除、运行状态、虚拟网卡/路由、对端路径与指标、中继、路径事件、模式切换与 `service_proxies` 白名单；协调/中继地址仅用于 Agent 引导与服务器管理，在 Agent 部署/P2P 结果的「连接参数」中只展示节点名、`node_id`、VIP、在线状态、P2P 路径与本机访问地址）、P2P 内网穿透（极简表单与规则列表；活动规则展示「连接参数」不含协调/中继；高级保留服务定义/策略/目标绑定/流量历史/目标代理/事件审计）、远程主机（当前 daemon/本机 daemon 状态、WSL 自动发现列表与客户端安装/运行状态、显式启动/停止/连接/切回本机、GUI 退出保活提示、双向凭证/主机/服务器配置共享与连接时自动同步）与设置（默认仅外观/语言/守护进程/开机自启，凭据保险库/操作中心/软件更新/诊断与版本收进“高级 / 安全与维护”，底层参数与 API/协议/RPC 方法/能力集等诊断详情默认折叠）；顶部菜单栏右侧显示守护进程状态、主题、语言与版本/IPC；多标签终端与 xterm.js、SFTP 文件传输与远端目录浏览器在 SSH 连接页右侧与底部文件浏览面板中复用，凭据保险库与操作中心复用现有页面作为设置子页；前端只保存权威快照并应用 daemon 事件（含 `forward.traffic` 增量），重连或缺口时通过快照补拉恢复，不直接访问 SQLite。
- 与 CLI 共享同一 daemon 与事件源；导出 JSON/NDJSON 由后端命令 `save_export_file` 写入系统下载目录（不可用时回退到应用数据目录）、避免覆盖同名文件并返回实际路径。

## 5. 关键数据流

### 5.1 主机创建（带幂等与事件）

```text
skein CLI
  └─ IPC Request(host.create, params, idempotency_key)
       └─ daemon connection task
            └─ Dispatcher
                 ├─ 解析 HostCreate（deny_unknown_fields，拒绝 password/private_key）
                 ├─ 计算 request_hash = SHA256(method + 0x00 + canonical_json(params))
                 ├─ HostService：校验/规范化；校验 group 与 credential_ref 存在/类型；幂等预查
                 ├─ SqliteStore（BEGIN IMMEDIATE）
                 │    ├─ 再次检查幂等记录
                 │    ├─ INSERT hosts + host_tags
                 │    ├─ INSERT audit_log（success）
                 │    ├─ INSERT event_log（host.created，seq 自增）
                 │    └─ INSERT idempotency_records（结果 JSON，24h）
                 ├─ 提交事务
                 ├─ EventBus.publish(event)
                 └─ Response(ok, result=Host, meta, operation_id=None)
       ◄─ CLI 打印 JSON；其他订阅了 host.* 的 GUI/CLI 同时收到事件帧
```

### 5.2 异步连通性测试

```text
host.test_connection → OperationManager.start_test_connection
  ├─ 写入 operations(status=queued)
  ├─ 注册取消 oneshot，广播 operation.queued
  ├─ 返回 operation_id（响应先于任务完成）
  └─ 后台任务：
       ├─ status=running，广播 operation.updated
       ├─ 直连：TCP connect + timeout；代理/跳板：SshEngine.connect（含 route/认证）
       ├─ tokio::select!（探测 + timeout）与取消信号
       ├─ 终态：succeeded（result.reachable/authenticated/error_code）、cancelled、failed
       ├─ 更新 operations，广播 operation.completed/cancelled/failed
       └─ 移除取消句柄
```

`operation.wait` 最多等待 300 秒，超时返回 `timeout`（retryable=true，details 含当前 operation 快照）。`operation.cancel` 对运行中操作发取消信号并等待最多 1 秒返回最新状态；对已结束的非取消操作返回 `operation_not_cancellable`；对已取消操作幂等返回。

### 5.3 事件订阅

```text
skein events --json --topic "host.*"
  └─ IpcClient.subscribe_events()：先注册本地 broadcast 订阅，再发送 event.subscribe
       └─ daemon 更新该连接的 SubscriptionState 并返回 subscription_id
            └─ 事件泵按主题过滤 EventBus 事件，发送 FrameKind::Event
                 └─ CLI stdout 每行一个 EventEnvelope JSON（NDJSON）
```

持久事件序号来源于 `event_log.seq`（SQLite AUTOINCREMENT），daemon 重启后继续递增。`event.replay { after_seq, topics?, limit? }` 按页回放持久事件，并在 `resync_required` 时通知客户端回退快照；`skein events --after-seq` 先订阅实时流、再回放并按 seq 去重，缺口/滞后时自动从保留窗口补齐，超出保留窗口以 `conflict` 结束。详见 `event-replay.md`。

### 5.4 SSH 会话与 exec

```text
session.open
  └─ Dispatcher → SessionManager.open
       ├─ HostService 校验过的 Host + Vault 按 credential_ref 取密（仅内存）
       ├─ SshEngine.connect：host key 校验 → 认证 → keepalive
       ├─ open_pty_channel(request_pty + request_shell)
       ├─ 启动 per-session actor：ChannelReadHalf/WriteHalf、RingBuffer、StreamDecoder
       └─ 返回 Session 快照；session.status 持久化事件广播

session.output（实时）
  └─ actor 收到 Data → append 原始字节到环形缓冲
       ├─ 20ms/16KiB 合并、每轮最多 4 块、严格字符边界 → ephemeral session.output 事件（不落盘）
       └─ session.read 可按绝对 offset 重新读取环形缓冲

exec.start
  └─ OperationManager 创建持久化 operation(kind=exec)
       ├─ --host：SshEngine.connect → open_channel → execute_channel → disconnect
       └─ --session：SessionManager.open_channel 复用连接（不影响 PTY shell）
            ├─ 捕获 stdout/stderr（共享上限，超限继续排空并标记 truncated）
            ├─ 取消/超时发送信号并关闭 channel
            └─ 结果写入 operations.result_json + operation.* 事件
```

### 5.5 SFTP、代理/跳板与导入导出

```text
sftp.list（同步）
  └─ Dispatcher 校验参数/目标 → OperationManager.list_sftp（总超时）
       ├─ host/session 目标解析 → connect / open_sftp_channel
       ├─ SftpSession.realpath 规范化 → metadata 校验目录 → read_dir
       ├─ 过滤 `.`/`..`、转换类型/权限文本/mtime/uid/gid → 目录优先排序 → 截断
       └─ SftpListResult（total/returned/max_entries/truncated）+ 审计；dry-run 只校验并返回预览

sftp.put/get
  └─ Dispatcher 校验参数/目标/大小上限 → OperationManager.start_sftp_*
       ├─ host 目标：SshEngine.connect（可选 proxy/jump 链）→ open_sftp_channel
       ├─ session 目标：SessionManager.open_sftp_channel 复用连接
       ├─ russh-sftp SftpSession 流式分块（4 KiB–4 MiB）→ staging/`.skein-part`
       ├─ 进度回调：更新 operations.progress + ephemeral sftp.progress 事件（约 100ms/1% 节流）
       ├─ 校验（size 或回读 SHA-256）→ 原子安装；取消/失败清理或保留续传 sidecar
       └─ 终态 result=SftpTransferResult + operation.* 事件

ProxyJump
  └─ SshEngine.resolve_chain：递归展开 jump_host_ids、环检测、仅首跳允许 proxy_url
       ├─ 直连/代理建立首跳 transport → connect_stream + 认证
       └─ 后续跳：上一跳 channel_open_direct_tcpip → connect_stream + 认证；route 记录 hop

host.import
  └─ 严格解析 skein.hosts 文档（兼容旧 vela.hosts） → 凭据引用检查 → 分组/跳板 ID 与名称映射 → 合并图环检测
       ├─ dry-run：返回 HostImportPreview（无写入）
       └─ 实际：BEGIN IMMEDIATE 内写分组/主机/标签/事件/审计/幂等结果，整体回滚或提交
```

## 6. 产品能力架构（目标态）

### 6.1 SSH 与终端

已实现：

- `russh` 0.66 负责 SSH 传输、认证、通道与会话；密码、公钥（含带口令私钥 JSON 信封）、`ssh-agent` 认证；known_hosts（TOFU/strict/insecure）与主机密钥 pin；算法偏好、连接超时与 keepalive。
- 远程 PTY：`request_pty` + `request_shell`，`SessionId` 管理多会话，状态机 `created → connecting → authenticating → connected → reconnecting → closed/failed`。
- 本机 PTY：`portable-pty` 在 daemon 内创建本地 PTY 并启动 shell（`SessionKind::Local`，可选 shell/args/cwd，默认 Windows `powershell.exe -NoLogo`、Unix `$SHELL` 或 `/bin/sh`），复用同一 `session.*` 事件/读取/发送/resize/关闭契约；Windows ConPTY 自动应答 `ESC[6n`；本机会话不写检查点、不重连、不暴露 SSH channel/SFTP，shell 继承 daemon OS 权限。
- 终端输出按事件流推送（分块限流、绝对 offset + 每会话 seq），支持 `session read/send/resize/close`；输出环形缓冲可配置上限；`session.output` 为 ephemeral 事件不落盘。
- 非交互 exec 使用独立 SSH channel，返回结构化 `exit_status/stdout/stderr/duration_ms/truncation`，作为异步 operation 支持 wait/cancel/timeout/输出上限。
- 断线检测（通道关闭/keepalive）与指数退避重连；重连耗尽进入 `failed`；用户主动退出 shell 不重连。
- 编码转换支持 `utf-8`、`gbk`、`gb18030`、`big5`、`shift_jis`、`euc-jp`、`latin1`、`windows-1252`，流式解码保持多字节边界。
- 凭据保险库：OS Keychain 优先 + 加密文件后备；CLI 单向 stdin 注册，RPC 无秘密读取。
- SFTP：`russh-sftp` 远端目录浏览（`sftp.list`/`skein sftp ls`/FilesPage 目录浏览器）与流式上传/下载、大小上限、SHA-256 校验、限速、可取消 operation、上传/下载断点续传与进度事件。
- 跳板与代理：ProxyJump 多跳链（递归/环检测/删除引用保护）、认证 SOCKS5 与 HTTP CONNECT；代理密码只经 `proxy_credential_ref`（或敏感设置 `proxy.default_credential_ref`）引用保险库。
- 运维面：主机导入/导出（无秘密、dry-run、冲突策略、原子事务）、设置管理、审计查询/NDJSON 脱敏导出、事件游标重放/保留策略、`system.diagnose` 脱敏诊断。

能力状态与后续增强：

- 凭据轮换/DEK/KEK 自动轮换与跨机加密迁移已实现：支持单条/全部 DEK 与 KEK 轮换、版本化 KEK、后台周期轮换、Argon2id + XChaCha20-Poly1305 迁移包及 CLI/GUI/审计（详见 `credential-model.md`）；限制为真实 OS Keychain 桌面端轮换验收、在线钥匙托管与按租户策略编排尚未实现。
- SSH 主机证书 CA 信任校验已实现：支持 known_hosts `@cert-authority`/`@revoked`、主体/有效期/签名/critical options 校验；未配置可信 CA 时返回 `host_key_unknown`。

### 6.2 虚拟局域网

- 共享 `skein-network` 提供节点身份/CA/票据、协议帧、mTLS/QUIC、UDP mux、VIP 池、限流与 `VirtualInterface`；`skein-agent`（目标机）与 daemon 内嵌节点（本机）运行同一状态机。
- 节点主动出站连接用户自部署协调服务器；候选地址交换后尝试 UDP 打洞/QUIC 直连，失败自动回退中继；中继路径内再建立节点间 E2E TLS 1.3 mTLS，中继仅转发密文。
- 节点上线不等于自动入网：协调服务器默认不返回其他节点（未入组节点只上线等待）；节点只有与同组节点（或管理员显式创建的 `all_nodes` 全量组）才在 `hello`/`peer.sync` 中互见并建立 peer。服务端 `relay.allocate` 同样校验同组关系，跨组请求被拒；`network.connect` 可一次选择 1..N 个节点组成一张小网，组管理仅 Admin CA mTLS 客户端可调用。
- 协调服务器只做控制面与中继兜底，不参与虚拟局域网数据面；P2P 打洞成功后节点间直连流量不经过服务器。Agent 单二进制主动出站，NAT 后无公网 IP 也可上线；协调/中继端口只要求 7443/7444 UDP+TCP，admin/health/metrics 默认仅回环。
- daemon 通过 `NetworkManager` 保证单活动网络；`<data_dir>/network/` 保存节点身份/证书（0600）；`network_configs` 只保存连接参数；`SshEngine` 在 connect 时把 `network_node_id` 解析为当前虚拟 IP。
- 状态与事件：`NetworkStatus` 快照 + `network.node.state` / `network.path.changed` 持久事件；`skein network`/`skein node`/`skein vip` 提供 AI CLI；`skein node deploy` 经 SSH/SFTP 部署正规 Agent。
- Linux TUN 已实测（`/dev/net/tun`、`/32` 地址、虚拟网段路由、MTU/metric、退出清理）；Windows Wintun 0.14.1 已打包/加载并通过路由冲突检查单测，管理员权限下的单机 `Skein` 适配器、`/32` VIP、虚拟网段路由、`NlMtu=1380`/metric、默认路由不变与断开清理验证通过；Windows 真实 Wintun 跨机数据面/转发未实机。GUI 网络页面已实现，并实时展示接口/路由、服务器角色、节点、对端路径/指标/中继会话与路径变化事件。详见 [虚拟局域网与 P2P 内网穿透边界](network-boundaries.md)。

### 6.3 P2P 内网穿透

- `skein-core::forward` 实现本地 TCP/UDP 监听与统计；`ForwardManager` 负责 SQLite 持久化（`services`/`forwards` v5 + v8 `target_binding_json`）、目标策略/端口冲突/乐观锁/dry-run/幂等与状态机。
- 本机回环端口连接由 OS 虚拟网段路由送入虚拟局域网的虚拟网卡与 peer 链路（直连 QUIC 或中继 E2E TLS），**不创建第二张虚拟网卡、不改默认路由、不重复打洞/中继**。对端路径切换时监听不重建；已建立 TCP 连接依赖内核重传与同一 peer 出站队列继续传输，UDP 会话映射保持不变。
- 目标节点必须在线、声明 `tun` 能力且 VIP 与目标一致；`target_binding=loopback_proxy` 还要求目标声明 `service-proxy` 能力（否则 `degraded`/`target_service_proxy_unavailable`），由目标 Agent 的显式 `service_proxies` 白名单在 VIP 端口代理到 `127.0.0.1`，仍复用既有 TUN/直连/中继，不新增网卡/路由。离线/不可达时转发进入 `degraded` 并关闭监听，网络断开进入 `failed`，恢复后按 `enabled=true` 自动重启。目标策略拒绝返回 `permission_denied`，端口冲突返回 `conflict`，均写审计。
- 事件：`service.*`、`forward.created/updated/deleted/state` 持久化，`forward.traffic` ephemeral；`forward.status` 提供带 `seq` 的快照与流量/路径。GUI 转发页与 CLI 共用同一 RPC/事件源，实时一致。详见 `network-boundaries.md` 与 `cli-contract.md`。

### 6.4 协调与中继服务器

- 协调服务（`signaling_only` 或 `signaling_and_relay`）：Node CA 注册/续期/吊销、Admin CA 独立管理面、节点在线与地址交换、`cone|unknown` 启发式 NAT 标注、短期 Ed25519 中继票据、离线检测与事件流；协调与中继使用 QUIC 优先 + TLS/TCP 回退。
- 小网分组（admin mTLS）：`network_groups` 按 `network_id` 归属并记录显式成员或 `all_nodes=true` 全量组；`hello`/`peer.sync`/事件快照按组过滤，未入组节点只上线等待，显式全量组保留旧式全网互通。组变更在同一事务内递增共享 `network_group_version`（存于 `server_meta`），各协调实例的 `state_seq` 合并该版本，保证实例 A 改组后节点心跳到实例 B 也能触发 `peer.sync` 收敛；Agent 移出 peer 时先删除内部 VIP 路由再清理映射。`admin.group.create/list/update/delete` 与 `admin.node.list` 仅 Admin CA 客户端可调用，普通节点证书无法通过 admin TLS 校验。
- 中继服务：节点主动出站连接，验签后按会话配对并透明转发；每节点带宽/并发/时长/UTC 月字节配额、连接限流、allow/deny、认证失败封禁；Prometheus `/metrics`、`/livez`/`/readyz`/`/status` 与优雅排水。
- 多实例与生产化：`WeakState`（SQLite 共享/内存/Redis/etcd）承载实例目录、节点在场、待配对中继、中继负载、月度用量/配额与灰度元数据；外部后端支持 `fail` / `memory` 回退（`memory` 时月度用量回退本地 `server.db`）、熔断与共享状态指标；协调服务器按区域/优先级/负载/权重选择中继，并在同一 UDP 端口提供 STUN 风格绑定探测以支持多观测点 NAT 判定（`open`/`cone`/`symmetric`/`unknown`）；协调与中继支持配置热加载（含监听地址与 TLS 无中断重绑定）、排水/恢复、灰度准入与回滚、证书/票据轮换、OTLP 追踪（默认关闭、脱敏）；节点支持多协调端点故障切换与中继回退、本端或对端候选变化触发的 make-before-break 重协商（通过运行时候选提供者测试钩子验证）与 QUIC active path migration。部署资产与运维手册见 [自部署与运维手册](deployment.md)。
- 当前已知边界：Redis/etcd 适配器（含共享月度配额与全往返超时）已实现并由假服务单测覆盖，真实实例、Docker/K8s 与跨区域高延迟未实机验证；跨主机持久状态（`server.db`：节点/VIP/令牌/审计）仍需共享数据层方案，月度配额不再要求共享 `server.db`。详见 [节点中继协议](agent-relay-protocol.md)。

## 7. 错误处理与恢复策略

- 客户端可见错误统一为 `SkeinError`；`code` 稳定，`message` 可读，`retryable` 指导自动重试，`details` 提供结构化上下文（如当前 revision、operation 快照、配置错误列表）。
- 数据库内部错误映射为 `internal`，不泄露 SQL 参数或秘密；不把原始 SQLite 错误直接暴露给自动化调用者作为判断依据。
- 写操作成功但事件广播失败不会导致请求失败：事件已持久化在 `event_log`，可通过 `event.replay` 与保留窗口恢复；实时订阅者滞后时收到 `Lagged`，按 `event-replay.md` 回放或快照回退。
- 连接中断：`IpcClient` 将所有 pending 请求以 `unavailable`（retryable=true）失败，后续请求快速失败；CLI 退出码为 6，调用方可重新执行（写操作配合幂等键），事件流客户端携带最后 `seq` 重新连接并调用 `event.replay`。
- daemon 异常重启：未完成 operation 标记为 `interrupted`；SQLite WAL 保证已提交事务持久化；客户端应查询 operation 状态而不是假定成功。
- 幂等与崩溃：
  - 单资源 CRUD：写实体、审计、事件、幂等记录在同一事务中提交，不存在“写成功但幂等未记录”的窗口。
  - `host.test_connection` 与 `operation.cancel`：幂等记录在操作/取消完成后写入，属于独立小事务；极端崩溃窗口内同 key 重试可能重复发起一次探测/取消（取消本身天然幂等）。此取舍已记录在 `data-model.md`。
  - `batch.execute`：顶层幂等结果在全部子项完成后写入；子项各自幂等键在各自事务内生效；批量不承诺跨资源原子回滚。
- 网络信令断线：节点以指数退避重连协调服务器，重连后 `node.hello` + `peer.sync` 拉取全量对端快照；直连/中继链路在连接存活期间继续工作；心跳超时由服务器标记离线并通知对端。
- 路径失败：打洞失败自动回退中继并记录 `direct_failed_fallback_relay`；直连连续丢失降级回中继，中继周期探测成功则升级直连；中继断开/配额耗尽后路径进入 `unreachable`/重试，SSH 会话按重连策略处理。
- 节点吊销/证书：吊销后协调与中继拒绝新连接/新票据，协调向在线节点推送 `node.revoked`，节点停止数据面并进入 `failed`；证书到期前自动续期失败会重试并记录错误。
- 虚拟网卡/路由：创建前检查同 CIDR 路由与单活动网络占用，冲突返回 `conflict`；接口/路由安装失败立即清理；进程正常退出/断开时删除虚拟网段路由并关闭接口（Linux 实测）。
- 节点部署失败/取消：清理远端 staging 与临时 token 文件，operation 标记 `failed`/`cancelled`，审计只保留非敏感元数据。

## 8. 扩展性原则

- **协议演进**：IPC 帧头含版本字段；握手协商版本范围；JSON payload 允许新增带默认值的可选字段；删除/改名需升 API 版本。Agent/Server 协议同样携带 `min/max protocol` 与 capabilities。
- **能力发现**：`system.version` 返回支持的方法列表与功能能力集；客户端按能力降级而不是硬编码版本号。
- **事件扩展**：主题命名 `<domain>.<action>`，新增主题不破坏旧订阅者；支持精确匹配与尾部 `*` 前缀匹配。
- **存储演进**：迁移按版本顺序执行并校验 SHA-256；只增不改历史迁移；破坏性迁移要求先备份并提升 schema 版本。
- **传输扩展**：`skein-ipc` 把帧编解码、握手与平台传输分离（Unix Socket / Windows Named Pipe + 命名管道 DACL 与令牌 ACL；WSL 可显式启用 loopback TCP）；未来加入 QUIC 本地传输不需要改 RPC 层。
- **网络扩展**：`ServerEndpoints` 完全由用户填写；未来如需内置官方服务器，应作为独立可选配置/能力加入，不改变现有“用户自填”默认行为与协议结构。

## 9. 关键架构决策

| 决策 | 选择 | 理由 |
| --- | --- | --- |
| 控制面形态 | 常驻 daemon + 本地 IPC（非 HTTP） | 满足托盘常驻、AI CLI 与 GUI 共享状态；不把桌面产品变成 Web 服务 |
| 存储 | SQLite WAL + 单连接串行写 | 本地单用户可靠性高、迁移简单、事务可覆盖审计/事件/幂等 |
| IPC 帧 | 16 字节二进制头 + JSON | 固定头便于版本/限长/多路复用；JSON 便于调试与跨语言 AI 工具 |
| IPC 认证 | 256 位共享令牌 + 双向 HMAC 挑战 | 防止同机其他用户/误连进程；避免明文令牌随请求传输 |
| ID | 前缀 + UUIDv7 | 时间排序、跨资源防误用、便于日志与 AI 引用 |
| 写并发 | 乐观锁 revision + `BEGIN IMMEDIATE` | 防止 GUI/CLI 并发覆盖；冲突可结构化提示 |
| 网络层 | 虚拟局域网统一数据面，转发层复用 | 避免双 TUN/双路由/双打洞与中继冲突 |
| 节点身份 | Ed25519 + Node CA 签发 X.509 + 一次性短期令牌 | 长期身份为本机私钥，短期令牌只用于准入；Admin CA 独立隔离管理面 |
| 端到端加密 | 外层 mTLS/QUIC + 中继路径内层 TLS 1.3 mTLS | 复用 rustls/quinn 成熟实现；中继只做透明字节转发，测试断言不可见明文 |
| 虚拟网卡所有权 | `VirtualInterface` 抽象 + daemon 单活动网络 | Linux TUN 实测；Windows Wintun 打包/加载/路由检查与 2026-12-27 管理员单机网卡/IP/路由/MTU/metric/清理验收通过；Windows 跨机 Wintun 数据面未实机；禁止多 TUN/默认路由劫持 |
| 服务器状态 | SQLite 持久状态 + `WeakState` 共享弱状态与月度配额（默认共享 SQLite，可选内存/Redis/etcd）+ 本地内存活动表 | 先保证身份、E2E、配额与可观测性正确；已实现多实例弱状态与配额共享、Redis/etcd 外部适配器（含共享配额/全往返超时，假服务验证）、热加载、灰度与区域调度；真实外部实例待验证 |
| 参考项目 | 只借鉴架构，不复制 GPL/AGPL 源码 | 许可兼容与 Rust 统一技术栈 |
