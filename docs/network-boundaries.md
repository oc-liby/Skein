# 虚拟局域网与 P2P 内网穿透边界

## 1. 产品定位与不变量

虚拟局域网与 P2P 内网穿透是 Skein 的加分能力，服务于 SSH 管理与终端操作，不压过核心叙事，也不允许出现两套相互竞争的组网实现。

四条硬性不变量：

1. **只建一张虚拟网**：整个产品同时最多由一个网络运行时拥有虚拟网卡（Windows Wintun、Linux TUN、macOS utun）、虚拟网段与路由表项。
2. **虚拟局域网负责机器互通**：`network` / `node` / `virtual_ip` 命名空间拥有节点身份、虚拟 IP、底层 P2P/中继数据面与路径状态。
3. **P2P 内网穿透负责服务/端口互通**：`forward` / `service` / `local_port` 命名空间只把本机 `127.0.0.1` 端口映射到虚拟局域网内节点的服务端口，复用已有连通性，不重复打洞、不重复中继、不创建虚拟网卡或默认路由；直连成功后数据面不经过服务器，失败才回退中继。
4. **服务器由用户提供**：客户端不内置任何官方协调/中继服务器地址；用户可手动添加，或在 GUI 里从已有 SSH 主机一键部署 Linux `skein-server` 后自动保存。后续若增加官方服务器，只能是独立可选能力，不改变当前配置模型与协议。

> 当前状态（M4 + 后续增强）：机器互通（`network`/`node`/`virtual_ip`）与 `forward`/`service`/`local_port` 端口转发均已实现。转发层在本机回环端口监听（默认仅 `127.0.0.1`），实际连接通过已有虚拟网卡路由到目标虚拟 IP，直接复用 M3 的直连/中继路径，不创建第二张虚拟网卡、不修改默认路由、不重复打洞或中继。`service.target_binding=loopback_proxy` 允许目标服务仅监听目标机 `127.0.0.1:<port>`，由目标 Agent 在 `<VIP>:<remote-port>` 按显式 `service_proxies` 白名单做字节转发；仍经同一 VIP/TUN/对端路径，不形成第二套数据面。CLI（`skein service`/`skein forward`/`skein network direct-mode`）、daemon RPC/事件、GUI 虚拟局域网与转发页面均已完成；M3 的 TUN 实测覆盖 Linux，Windows Wintun 打包/加载、路由冲突检查与 2026-12-27 管理员单机网卡/IP/路由/MTU/metric/清理验收通过（28 PASS / 0 FAIL，见 `docs/operations/windows-acceptance.md` 第 15 节），Windows 真实 Wintun 跨机数据面/转发与 Windows 转发引擎实机路径仍未验证；macOS utun 为代码路径/交叉检查。客户端仍不内置任何官方服务器。

## 2. 资源命名空间

### 2.1 机器互通：`network` / `node` / `virtual_ip`

| 资源/概念 | ID 前缀 | 职责 |
| --- | --- | --- |
| `network` | `net_` | 一个虚拟局域网的配置：名称、虚拟网段 CIDR、MTU、接口 metric、所属服务器配置 |
| `node` | `node_` | 已入网机器/Agent：节点身份公钥指纹、在线状态、虚拟 IP、能力集、NAT 类型 |
| `virtual_ip` | `vip_` | 虚拟 IP 分配记录：network、node、address |
| 虚拟网卡 | — | 本地唯一网络接口，状态字段见 §4.1 |
| 对端路径 | — | 到每个对端节点的实时路径：直连 / 中继 / 不可达与指标 |

### 2.2 服务互通：`forward` / `service` / `local_port`

| 资源/概念 | ID 前缀 | 职责 |
| --- | --- | --- |
| `forward` | `fwd_` | 一条端口转发的绑定与生命周期：协议、本机地址/端口、关联 service、状态 |
| `service` | `svc_` | 目标节点上的服务定义：协议（TCP/UDP）、远端虚拟 IP、远端端口、目标绑定（`virtual_ip`/`loopback_proxy`）、目标策略 |
| `local_port` | 字段 | 本机监听端口，默认绑定 `127.0.0.1`，避免无意暴露到局域网 |

关键边界：

- `forward` **不拥有**虚拟网卡、不安装路由、不参与 NAT 打洞、不直接连接中继服务器。
- `forward` 打开本机监听端口后，通过虚拟局域网的目标虚拟 IP 发起连接；底层自动使用该对端节点当前路径（P2P 直连或中继）。
- 当对端路径从直连切到中继（或反向）时，peer 状态机关闭旧链路并立刻在新路径上重建，**同一 `outbound_rx` 队列持续存在**；转发层不重建监听、不要求用户重建 `forward`，已有连接由内核 TCP 重传/新链路继续承载，UDP 会话映射保持不变。
- `service` 是显式目标白名单：`forward` 只能引用已存在的 `service_id`。`TargetPolicy` 支持 `allowed_cidrs`（默认空 = 仅虚拟网段）、`denied_cidrs`、`allowed_ports`、`denied_ports`；拒绝规则优先。目标必须在虚拟网段内，且与 `node_id` 当前虚拟 IP 一致。
- 目标侧 `127.0.0.1` 服务只能通过目标 Agent 的显式 `service_proxies` 白名单暴露（每项 `{protocol, virtual_port, loopback_port, enabled}`，仅允许 `127.0.0.1` 目标，最多 32 项、重复协议+VIP 端口拒绝）：Agent 在 `<node_vip>:<virtual_port>` 监听并转发到 `127.0.0.1:<loopback_port>`（TCP/UDP，独立连接/会话上限与统计）。`service.target_binding=loopback_proxy` 是对该映射的服务级声明；`forward start` 要求目标节点声明 `service-proxy` 能力，否则进入 `degraded`（`target_service_proxy_unavailable`）。目标 Agent 关闭时监听随运行时停止，目标 Agent 进程退出不会修改系统默认路由或额外安装接口。
- `forward` 默认绑定 `127.0.0.1`；绑定非回环地址必须显式传 `allow_non_loopback=true`，成功与失败均写审计。端口冲突在数据库配置层和 OS bind 层双重检测。
- 每个转发支持 `max_connections`（TCP 并发连接 / UDP 客户端会话上限，1–4096）、`idle_timeout_ms`（1000–86400000）与 `connect_timeout_ms`（默认 10 秒）；统计 `connections_active/total/rejected`、`bytes_sent/received`、`datagrams_sent/received`、最近建连延迟与最近数据面错误。
- 状态机：`stopped`（用户停止）/`starting`/`active`（监听已绑定且网络、虚拟网卡、目标节点与路径均就绪）/`degraded`（网络在线但目标节点离线或路径不可达，监听已关闭，保留 `enabled=true` 以便自动恢复）/`failed`（网络断开、虚拟网卡不可用或本地启动失败，监听已关闭）。路径切换过程中短暂 `connecting` 有 10 秒宽容期，不拆掉活动监听。

### 2.3 CLI 命名（M3/M4 已实现）

与现有 `skein host`、`skein group`、`skein operation` 保持同一风格，网络与转发在 CLI 中**分开命名**：

```text
# M3 已实现（经本地 daemon 与统一 IPC）
skein network status|connect|disconnect|token create
skein node list|enroll|deploy|install-command|revoke
skein vip list

# M4 已实现
skein service list|get|create|update|delete
skein forward list|get|create|update|delete|start|stop|status
skein network direct-mode auto|relay-only
```

资源命名严格分开：`network/node/virtual_ip` 属于机器互通，`forward/service/local_port` 属于服务/端口互通。CLI、IPC、事件、GUI 与 SQLite 表均遵循同一命名空间。

## 3. 三种开源项目组合关系（概念层）

```text
┌──────────────────────────── 统一 Skein 产品 ────────────────────────────┐
│                                                                        │
│  SSH 连接管理器（核心）       虚拟局域网（加分）      P2P 内网穿透（加分） │
│  ┌──────────────────┐        ┌────────────────┐    ┌─────────────────┐ │
│  │ host / group     │        │ network        │    │ forward         │ │
│  │ session / PTY    │        │ node / vip     │◄───│ service         │ │
│  │ SFTP / exec      │        │ TUN/Wintun     │复用│ local_port      │ │
│  │ jump / proxy     │        │ 直连/中继路径  │    │ 仅端口映射      │ │
│  └────────┬─────────┘        └───────▲────────┘    └─────────────────┘ │
│           │                          │ 主动出站                          │
│           └────── 通过虚拟 IP 连接 ───┘                                 │
└───────────────────────────────────┬────────────────────────────────────┘
                                    │
                          ┌─────────▼─────────┐
                          │ 目标机 skein-agent │
                          │ 正规节点程序/服务 │
                          └───────────────────┘
```

三者共享同一个 Rust `core`/`types` 契约、同一个 daemon 状态机、同一个 GUI、同一个本地 CLI 与同一个事件流，但保持资源所有权清晰：

1. **SSH 连接管理器**：产品核心，`host` 配置可指定 `network_node_id` 与虚拟 IP，从而经由虚拟局域网访问目标机 SSH。
2. **虚拟局域网**：只负责让机器互相可达并提供真实路径状态，不感知 SSH 或具体应用协议。
3. **P2P 内网穿透**：把服务映射到本地端口，复用虚拟局域网数据面，不新增底层打洞/中继/TUN。
4. **目标机节点 Agent**：作为正规软件安装（服务/守护进程），主动出站加入网络，不要求目标机开放入站端口，不作为 C2 载荷或命令执行后门。

## 4. 实时状态模型（GUI 与 CLI 共同契约）

产品不能只显示“已连接”。所有网络状态通过 RPC 查询 + 事件订阅实时更新，并在 GUI 与 CLI 中暴露相同字段。

### 4.1 虚拟网卡状态 `VirtualInterfaceState`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `present` | bool | 虚拟网卡是否存在 |
| `interface_name` | string? | 接口名（如 `skein0`、`utun7`、Wintun 适配器名） |
| `up` | bool | 接口是否启用 |
| `local_virtual_ip` | string? | 本地虚拟 IP |
| `virtual_cidr` | string? | 虚拟网段（如 `10.88.0.0/24`） |
| `mtu` | u16? | MTU |
| `metric` | u32? | 接口 metric |
| `routes_installed` | bool | 虚拟网段路由是否已安装；不得劫持默认路由 |

### 4.2 节点与路径状态 `PeerPathState`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `network_id` | `NetworkId` | 所属网络 |
| `node_id` | `NodeId` | 对端节点 |
| `virtual_ip` | string? | 对端虚拟 IP |
| `online` | bool | 节点是否在线 |
| `path` | `PathKind` | `connecting` / `direct` / `relayed` / `unreachable` |
| `transport` | `TransportProtocol?` | `quic` / `udp` / `tcp` / `unknown` |
| `direct_addr` | string? | 直连时对端地址（IP:port） |
| `candidate_addrs` | string[] | 交换得到的候选地址（本地/反射/中继提示） |
| `nat_type` | string? | NAT 类型：`open`（观察地址与 host 候选完全一致）/ `cone`（多观测点映射一致，或单观测点端口保持/host IP 命中）/ `symmetric`（多观测点映射不一致）/ `unknown`；由协调服务器综合本端 QUIC 观察与节点上报的多观测点 STUN 风格绑定结果判定 |
| `metrics` | `PathMetrics` | 可选延迟 `rtt_ms`、抖动 `jitter_ms`、丢包 `packet_loss_pct`、吞吐 `throughput_tx_bps/rx_bps` |
| `relay` | `RelayInfo?` | `server`（用户填写地址）、`relay_session_id`、`quota_used_bytes`、`quota_limit_bytes` |
| `updated_at` | timestamp | 最近状态更新时间 |

此外网络级状态必须包含：

- 当前服务器：用户填写的协调地址（`coordination_url`）与可选中继地址（`relay_url`）；
- 服务器角色：`signaling_only`（仅信令）或 `signaling_and_relay`（信令+中继）；
- 本地节点在线状态、虚拟 IP、接口名/网段/路由与 MTU/metric；
- 当前网络/节点路径汇总（直连数量、中继数量、不可达数量、连接中数量）。
- 内嵌节点的目标侧代理快照：`NetworkStatus.service_proxies` 返回 `LoopbackProxyStatus[]`（状态、连接/流量计数与 `last_error`）；独立 Agent 当前不回传 daemon。
- 快照 `seq`：与 daemon 持久事件 `event_log.seq` 对齐，用于和 `network.*` 实时事件衔接或在重连后执行 `event.replay` 补齐。

### 4.3 路径变化事件

`PathChangeEvent` 类型已定型，以下主题在 M3 已启用并持久化到 `event_log`（`EventEnvelope.seq` 单调递增，可由 `skein events --after-seq`/`event.replay` 重放）：

- `network.path.changed`：payload 为 `PathChangeEvent`，包含 `network_id`、`node_id`、`change`、`previous`、`current`、`detail?`、`occurred_at`。
- `network.node.state`：payload 为 `NodeStateEvent`，包含节点快照与 `change`（上线/离线/虚拟 IP 变化等）。
- `forward.created/updated/deleted`：转发配置生命周期事件，payload 为 `ForwardSpec` 或 `DeleteResult`。
- `forward.state`：转发运行状态变化，payload 为 `ForwardStateEvent`（`forward_id`、`service_id`、`node_id`、`previous`、`status`、`reason?`、`last_error?`、`occurred_at`）。
- `forward.traffic`：ephemeral 流量事件（不落盘，高半区 seq），payload 为 `ForwardTrafficEvent`（含 `path` 与 `ForwardStats`），每秒仅在统计变化时推送。
- `forward.traffic.history`：只读查询 RPC（非事件）；返回 `ForwardTrafficHistory`（按 `sampled_at` 升序的最近样本、`retention`、`truncated`），数据来自 daemon 按 `forward.traffic_sample_interval_s` 周期落库的 `forward_traffic_samples`（停止/降级/删除前补写末笔）。CLI `skein forward history`、GUI 转发页“流量历史”面板与 AI 均可查询；保留策略为 `forward.traffic_retention_max_rows`/`forward.traffic_retention_max_age_hours`。
- `service.created/updated/deleted`：服务定义与目标策略变更事件。
- `service.proxy.state`：内嵌节点目标侧代理的监听/错误/停止快照；高频错误事件按 100ms 窗口节流合并，恢复为 `listening` 与停止 `stopped` 会发布终态事件。

`PathChangeKind`：

| 值 | 含义 |
| --- | --- |
| `direct_established` | P2P 直连建立 |
| `direct_failed_fallback_relay` | 打洞/直连失败，切换到中继 |
| `relay_upgraded_to_direct` | 条件改善，从中继升级为直连 |
| `address_updated` | 本端或对端候选地址变化并完成重协商 |
| `disconnected` | 对端离线或路径断开 |
| `reconnecting` | 正在重连/重新探测路径 |

事件带单调递增 `seq`；`NetworkStatus.seq` 返回当前 daemon 事件序号，订阅者断线重连后先取全量状态快照，再以 `seq` 衔接实时事件（保留窗口内用 `event.replay` 补齐，缺口按 `resync_required` 回退全量快照）。路径选择带滞回：中继下连续成功探测才升级直连，直连连续丢失经过阈值才回落中继。

### 4.4 GUI 与 CLI 展示要求

- GUI：已实现「虚拟局域网」与「P2P 内网穿透」页面。虚拟局域网页进入即显示「服务器列表」+「添加服务器」/「从 SSH 主机一键部署」：可保存多条服务器配置（`name`、协调/中继/failover 地址、`ca_file`、`network_id/network_name`、`admin_url` 与 `admin_cert/key/ca_file` 路径），每行支持连接/断开、编辑、删除；**只保存凭据路径，不保存证书/私钥/令牌内容**（路径不进入 localStorage/审计/事件/日志）。服务器行「连接」= `network.test` + `network.server.nodes`/`network.group.list` 拉节点目录，**不 enroll、不建 TUN、不分配本机 IP**，并记住当前/已连接服务器；连接后显示节点目录（含本机/未入网行）与节点名/`node_id`/VIP/在线状态，支持多选 1..256 个节点并在点击「确认组建小网」后才以 `selected_node_ids`/`network_group` 调用 `network.connect`；在线节点行右键菜单「尝试开启 P2P」会对单节点组建小网（或切回自动直连）并展示 `direct`/`relayed`，成功后携带 `forward:node:<node_id>` 进入「P2P 内网穿透」并预选目标节点；保留组套用/删除、运行状态、VIP、网卡/路由、对端路径与指标、中继配额、路径事件、模式切换、`service_proxies` 白名单与节点为空时的部署引导。SSH 连接页的主机卡片菜单/详情提供「一键部署 Agent」与「一键部署中继服务器」：前者要求先在虚拟局域网连接服务器，可多选已连接服务器，自动执行 `network.token.create` → `node.agent.export` → `node.deploy`（单文件 SSH 启动）并查询节点目录，用户无需手写服务器地址；失败不改变服务器列表。后者选择 SSH 主机与可编辑 `public_host`，上传 Linux `skein-server` 并执行 `quickstart --json --background`（启动前端口预检、就绪 PID 实例校验），校验后台 PID 存活并拉回 CA/Admin 文件到 `<data_dir>/servers/<id>/`、建立仅 `127.0.0.1` 的 SSH Admin 隧道，再用下载的 Admin 证书执行一次 `node list` mTLS 校验，确认命中的是本次新实例后才保存到服务器列表，可立即连接；失败关闭隧道、清理 `<data_dir>/servers/<id>/` 且不写列表。删除服务器时同时关闭隧道并仅删除对应 `<data_dir>/servers/<id>/` 目录。Agent 部署与 P2P 结果的「连接参数」只展示节点名、`node_id`、VIP、在线状态、P2P 路径与本机访问地址（如 `127.0.0.1:port`），协调/中继地址仅放在折叠的「部署详情/引导参数」。P2P 内网穿透页提供 127.0.0.1 端口 → 节点服务端口三步表单、规则列表、活动规则「连接参数」与服务定义/策略/目标绑定/流量历史/事件流；CLI 操作通过共享事件与轮询在 GUI 中实时同步。
- CLI（已实现）：`skein network status --json`、`skein network nodes --json`、`skein network group create|list|update|delete`、`skein node list --json`、`skein vip list --json`、`skein service ...`、`skein forward ...`、`skein events --topic "network.*|forward.*|service.*"` 提供完整字段；AI 可订阅路径、转发状态与流量事件，不依赖解析人类文案。
- 禁止只返回布尔“已连接”；不可用字段必须为 `null`/缺省并在 UI 标注“不可用”，不能填假值。

## 5. 入网与连通模型

### 5.1 节点加入

1. 用户在自部署协调服务器创建网络/租户并生成**短期、一次性注册令牌**（或安装命令）。
2. 目标机获得单个 `skein-agent`/`skein-agent.exe` 二进制（单文件交付，无需 ZIP、配置文件或安装脚本）并在后台运行：生成本机 Ed25519 密钥对，私钥只保存在本机受保护目录；用注册令牌通过 TLS 1.3 出站连接协调服务器，提交节点公钥与能力集，换取节点证书/短期会话凭据。GUI「一键部署 Agent」会自动从已连接服务器取得协调/中继地址、CA、`network_id` 与一次性令牌并作为启动参数传给单文件 Agent，用户无需手写服务器地址或配置；Agent 首次启动即注册并领取证书与虚拟 IP，本地持久化身份，之后自动重连。单文件启动命令可携带 `--server`/`--network-id`/`--node-name`/`--token`/`--ca-pem-base64` 与 `--background`；后台日志位于 `<data-dir>/logs/agent.log`，`skein-agent status`/`stop` 查询与停止。
3. 本地机器上的 daemon（内嵌节点运行时）用同样流程加入同一网络。
4. 协调服务器完成地址交换后，双方节点尝试 QUIC/UDP 打洞；成功后数据面直连，打洞失败则分配中继。
5. 目标机无需开放任何入站端口，也无需手动配置防火墙/端口映射。

### 5.1.1 小网分组与多选连接（默认不自动 mesh）

- **默认只上线等待**：节点注册/`hello` 只表示在线，不会自动加入某张网。服务端 `hello`/`peer.sync`/事件快照按 `network_groups` 成员过滤；未入组节点（除非存在显式全量组）看到 0 个 peer，只保持协调连接等待用户选择。
- **多选组成一张小网**：`network.connect` 支持可重复 `--node-id`（1..N，最多 256 个节点含本机）与可选 `--group <name>`。仅在用户显式发起 connect 时才 enroll/建 TUN；daemon 先通过 Admin mTLS 获取节点目录，再创建/更新成员恰为“本机 + 所选节点”的小网组；未选节点不参与、收不到该组 peer。`--group` 未指定时使用成员集合派生的稳定名称 `mesh-<12hex>`。
- **隔离边界**：只有共享至少一个组的节点在 `hello`/`peer.sync` 互见并建 peer；`relay.allocate` 同样拒绝跨组请求。组管理 API 仅 Admin CA mTLS 客户端可调用（普通节点证书和访客被拒）；节点目录 `network.server.nodes` 也必须提供 Admin 证书/私钥/CA，返回精简字段（`node_id`/`node_name`/`online`/`virtual_ip`）。管理员可用 `all_nodes=true` 显式创建全量组以保留旧式全网互通；组变更会广播 `peer.update`，Agent 会停止并清理已不在组内的 peer 连接与路径状态。
- **旧模式兼容**：旧 `network.connect`（不带 `--node-id`/`--group`）参数继续可用，配置与旧数据库自动迁移（schema v11 新增 `network_mesh_groups`，v12 新增 `network_servers`），只是不再隐式加入全网；若节点原本已在管理员创建的全量组或普通组中，仍按服务端成员关系互见。需要旧式“所有节点互通”时由管理员显式创建 `all-nodes` 组。
- **管理面与秘密**：Admin 证书/私钥/口令内容只在单次 RPC 调用期间按路径读取，或由 `network.server.deploy` 以 0600 文件拉回 `<data_dir>/servers/<server_id>/`，绝不写入 daemon DB、审计、事件或日志。用户显式保存的 `network_servers` 配置仅保存 `admin_*_file`/`ca_file` 本地路径；`network.server.list/create/update/delete/deploy`、`network.server.nodes`、`network.group.*` 均被批处理拒绝，审计只记录网络/组元数据、数量或二进制大小/哈希，不记录 Admin 路径/内容。`network.server.deploy` 为远端 loopback Admin 建立的 SSH 隧道仅绑定本机 `127.0.0.1`，远端 Admin 仍只监听远端回环。`quickstart --background` 启动前预检端口并以 `X-Skein-Pid` 核对就绪实例；`network.server.delete` 只删除对应 `<data_dir>/servers/<server_id>/` 目录。服务端默认只暴露 7443（协调）与 7444（中继）的 UDP+TCP；admin 7445、health 8080、metrics 9100 默认仅绑定 127.0.0.1（容器/K8s 需显式 `observability.allow_non_loopback_management=true` 且只在私有容器网络暴露）。

### 5.2 部署入口

- 生成注册令牌/安装命令：`skein-server token create`、`skein network token create`（daemon 经 Admin mTLS 端点）与 `skein node install-command`；安装命令模板覆盖 Linux systemd（system/user）、macOS LaunchAgent 与 Windows 服务（`sc.exe`），服务单元与配置不含令牌。
- 单文件导出：`node.agent.export`（CLI `skein node agent-export`，别名 `agent-bundle`）按目标平台（可选 `platform`，显式路径/`SKEIN_AGENT_BIN` → 可执行文件同目录、`linux/`、`bin/`、`resources/` → `PATH`）找到随包/显式 `skein-agent`，校验 ELF/PE/Mach-O 文件头后复制单个二进制到用户默认下载目录（绝对路径）并可返回完整启动命令；导出结果的 `platform`、默认数据目录、日志/停止提示与文件名均按实际二进制文件头判定（Windows 宿主导出 Linux ELF 时按 Linux 返回），不生成 zip/config/script，启动命令中一次性令牌仅本次返回、不落库/审计/日志/事件且不参与幂等缓存；`--dry-run` 只校验路径/SHA-256/大小并返回不含令牌的预览。**Windows 自包含**：release 构建在存在 Wintun 0.14.1 时把带固定标记 `SKEIN-WINTUN-EMBEDDED-V1` 的 DLL 字节内嵌进二进制（缺少 DLL 时 release 构建直接失败），首次启用 TUN 释放到 `<data-dir>/runtime/wintun-<sha256前16位>.dll` 并以绝对路径 `LoadLibraryW` 加载，不依赖 exe 同目录 DLL；仅对 Windows PE 导出前扫描待导出二进制必须含该内嵌容器（否则 `validation_failed`，不写文件），Linux/macOS ELF/Mach-O 不受此校验影响。`skein network test`（daemon `network.test`）通过匿名 `server.info` 验证服务器可达性并返回网络 ID/名称，供「测试并保存」与加入模式自动发现。
- 本机入网：`skein network connect --network-id ... --node-name ... --coordination-url ... [--relay-url ...] --ca-file ... --token-file ... [--service-proxy tcp:8080=8080]...`（daemon 内嵌节点）；多选建小网追加 `--node-id <id>... [--group <name>] --server-url https://<admin>:7445 --admin-cert-file ... --admin-key-file ... --admin-ca-file ...`。也支持 `skein network nodes` 查询服务端节点目录与 `skein network group create|list|update|delete` 显式管理组（含 `--all-nodes` 全量组）；或独立运行 `skein-agent enroll` / `skein-agent run`。
- 从已知 SSH 主机部署：`skein node deploy --host-id <host_id> ...` 复用 M2 SSH/SFTP 与 `credential_ref`。默认模式上传 Agent、配置、CA 与一次性令牌文件（0600），校验二进制 SHA-256，完成 enroll 后删除令牌，按 `systemd-user|systemd-system|user-process|files-only` 安装/启动；`--single-binary` 模式只上传单个 `skein-agent` 并通过 SSH stdin 传令牌，执行同一条 `run --token-stdin ... --background` 命令，不在远端落配置/脚本/令牌文件，不依赖解包。**跨平台约束**：单文件 SSH 部署仅支持 Linux 宿主/Linux Agent → Linux 目标；请求阶段按 ELF/PE/Mach-O 文件头校验二进制必须为 Linux ELF，异构二进制（如 Windows PE）直接 `validation_failed`；连接后执行远端 `uname -s`，非 Linux 目标明确失败；目标架构也需匹配。`files_only` 只上传校验并返回 `started=false`，不启动进程；其余模式返回 `started=true`。整个过程返回异步 `operation_id`，可查询/等待/取消并写审计，审计不含令牌/秘密。
- 一键部署中继服务器：daemon `network.server.deploy`（GUI 虚拟局域网页「添加服务器 → 从 SSH 主机一键部署」及 SSH 主机菜单/详情入口）选择已有 SSH 主机与可编辑 `public_host`（默认取主机地址），校验并上传 Linux ELF 架构匹配的 `skein-server` 到 `~/.local/bin/skein-server`，执行 `skein-server --json quickstart --background --public-host <host>`（可选 `network_name`/`remote_data_dir`/端口/`--force`；启动前端口预检，`/readyz` 以 `X-Skein-Pid` 校验实例），解析协调/中继 URL、`network_id`、CA/Admin 文件与 PID/日志，校验后台 PID 存活；校验远端路径后把 `ca.crt`/`admin.crt`/`admin.key`/`admin-ca.crt` 拉回 `<data_dir>/servers/<server_id>/`（Unix 0600），对远端 `127.0.0.1:<admin_port>` 建立仅本机回环 SSH 隧道，并用拉回的 Admin 证书执行一次 `node list` mTLS 校验，确认新实例在线后才写入 `network_servers` 并返回连接参数；失败关闭隧道、清理 `<data_dir>/servers/<server_id>/` 且不写服务器列表。Windows/macOS 或架构不符的二进制会在请求阶段明确报 `validation_failed`，非 Linux 目标在连接后明确失败。`network.server.deploy` 可取消/等待并支持幂等；审计只记主机、名称、公网地址、网络名、端口、二进制大小/架构/哈希，不含 Admin 私钥/令牌/文件内容。
- 后台运行与无闪窗：`skein-agent run` 的 `--config` 可选，支持直接 CLI 参数；`--background` 在 Unix 以 `setsid` 脱离终端、在 Windows 使用 `DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`，父进程立即返回并把 stdio 重定向到 `<data-dir>/logs/agent.log`，PID 写 `<data-dir>/agent.pid`；`skein-agent status`/`stop` 可无配置文件按 `--data-dir` 查询/停止（`stop` 写 `agent.stop` 优雅退出，超时后强制终止）。Windows 单文件 Agent 内嵌 Wintun 并在首次启用 TUN 时释放到 `<data-dir>/runtime/wintun-<hash>.dll` 后以绝对路径加载，无需同目录 DLL。所有 Windows 外部控制台子进程（Agent 背景启动、Wintun PowerShell 配置/清理、GUI 打开的 `explorer.exe`/更新安装器、GUI 拉起 daemon 的 `reg.exe`/`sc.exe`）统一使用 `CREATE_NO_WINDOW`，不闪黑色控制台窗口。
- 部署/安装/本机入网命令可通过可重复的 `--service-proxy <tcp|udp>:<VIP_PORT>=<LOOPBACK_PORT>` 配置目标侧白名单（`network connect`、`node deploy`、`node install-command` 与 GUI 网络页连接/安装/部署表单均支持；`skein-agent run` 也可用同名参数覆盖配置）。`validate_agent_config` 校验白名单，启用项要求 TUN；启用白名单且启用 TUN 时 Agent 自动声明 `service-proxy` 能力，并把监听/错误/停止状态写入日志与内嵌节点事件流（`service.proxy.state`）。内嵌节点的白名单保存到 `network_configs.service_proxies_json`（v9）并在 `auto_connect` 恢复；实时快照通过 `NetworkStatus.service_proxies`/`skein network status` 暴露，GUI 以快照初始化并结合事件更新。
- 当前 `node.deploy` 仅针对 POSIX SSH 目标；远程 Windows SSH 部署尚未实现。正式签名安装包配置/脚本已在 M6 交付（Linux deb/tar 已实际构建验证；Windows NSIS currentUser 已构建并实测安装/覆盖升级/卸载，MSI 已构建并于 2026-12-27 管理员验收通过干净 `perMachine` 安装/卸载，WinSW 服务与 Wintun 单机实网卡同步通过，28 PASS / 0 FAIL；Windows 真实 Wintun 跨机数据面/转发仍未实机；macOS dmg/pkg 为模板/CI，未在原生环境验证）。`install-command` 输出的命令文本含一次性短期令牌，应按秘密处理并避免落入 shell 历史，优先使用 `--token-file`/`--token-stdin` 或 `node.deploy` 的临时文件路径。M5 起 `network connect`/`node enroll`/`node deploy`/`install-command` 支持 `--failover-coordination-url` / `--failover-relay-url`，由 Agent 保存并用于实例故障切换。
- Windows 安装包与 macOS `.app` 的 Tauri `externalBin` 现在包含 `skein-agent`（与 `skein-daemon`/`skein` 同目录），Linux 包把 `skein-agent` 安装到 `/usr/bin`，因此 daemon 可直接定位随包单文件 Agent 供导出；便携包继续包含 `skein-agent.exe`。Windows 打包额外通过 `scripts/stage-linux-sidecars.ps1` 经 WSL 构建 x86_64-musl 的 `skein-agent`/`skein-server`，映射为 Tauri 资源 `linux/skein-agent`、`linux/skein-server` 并复制到便携 zip 的 `linux/`（`crates/skein-gui/tauri-resources/` 已 gitignore，二进制不入库）；Windows GUI 一键部署 Linux SSH 主机时按目标平台自动定位并校验文件头，缺失时明确报错并允许高级选项手填路径。
- AI 可通过 CLI 发起注册、部署、状态查询（不接触秘密，只引用 `credential_ref` 与一次性注册令牌）；
- Agent 的定位是正规虚拟局域网节点程序：显式安装、可审计、可卸载、最小权限运行，不提供隐蔽持久化、反弹 shell 或 C2 载荷生成能力。

### 5.3 SSH 经由虚拟局域网

- 主机配置可设置 `network_node_id`，connect 时解析该节点的当前虚拟 IP；
- SSH 引擎把虚拟 IP 当作目标地址，经本机虚拟网卡路由；
- 直连或中继对 SSH 层透明；SSH 连接保持端到端加密，虚拟局域网本身再有节点间加密，中继只看到密文。

## 6. 平台实现要点

| 平台 | 虚拟网卡 | 权限/路由 | 验证状态与备注 |
| --- | --- | --- | --- |
| Windows | Wintun | 安装 Wintun 驱动/服务通常需要管理员；通过服务安装器授予最小权限 | 代码路径已实现（动态加载 Wintun 0.14.1 + PowerShell `New-NetIPAddress`/`New-NetRoute`/`Set-NetIPInterface -NlMtuBytes`/metric）；官方哈希打包、动态加载与路由冲突检查已修复并单测；2026-12-27 管理员验收通过单机适配器/IP/路由/MTU/metric/清理与默认路由不变（28 PASS / 0 FAIL）；**Windows 跨机 Wintun 数据面/转发仍未实机** |
| Linux | TUN (`/dev/net/tun`) | 需要 `CAP_NET_ADMIN` 或 root；可用 systemd 能力约束 | **已实测**：真实 TUN 创建、`/32` 地址、虚拟网段路由、MTU/metric、内核 ICMP 往返、退出清理与默认路由不变；`m4_forward.rs` 的目标 loopback 代理真实 TUN/netns 双节点场景已在 WSL Kali（root）通过，含直连/仅中继转发、能力/绑定/审计与无新增网卡路由 |
| macOS | utun | 需要管理员授权（未来可评估 Network Extension） | 代码路径已实现（`com.apple.net.utun_control` + `ifconfig`/`route`），`x86_64-apple-darwin` 交叉检查通过；**未在 macOS 实机运行** |

同一时刻只允许一个网络运行时管理虚拟网卡：daemon `NetworkManager` 拒绝并发 `network.connect`（`conflict`），并在断开/退出时清理接口与路由；如果未来支持多网络，必须做接口复用/路由聚合设计，禁止简单叠加多个 TUN。当前实现为单活动网络。

## 7. 失败、重连与冲突

- 协调服务器不可达：M5 节点按主端点 + `failover_coordination_urls`（含 `hello`/`peer.sync`/`heartbeat`/`server.draining` 动态学习到的健康实例）依次尝试，遇到 `unavailable`（排水/灰度）立即降级当前端点并切换；全部不可达时进入带抖动的指数退避重连；已有直连/中继数据面在连接存活期间继续工作；CLI 状态显示 `reconnecting`/最后错误与候选端点。
- 打洞失败：自动分配中继并发出 `direct_failed_fallback_relay`；随后后台周期性探测直连，成功则发 `relay_upgraded_to_direct`。
- 中继不可达/配额耗尽：协调服务器签发的 `RelayAllocation` 携带 `fallback_relay_urls`；节点按分配主中继 → 备用中继 → 配置的 failover/目录端点依次尝试，全部失败后重新申请分配；配额耗尽返回 `rate_limited` + `retry_after_ms`；已建立直连不受影响；SSH 会话按重连策略处理。
- 本地 IP/端口变化：协调服务器 UDP 端口同时提供无认证的 STUN 风格 Binding 端点（`VELA-BIND/1 <nonce>` → `VELA-BOUND/1 <observed> <nonce>`，nonce 8–64 字符可见字符以限制放大），节点从共享数据 UDP 端口向已发现的多个协调端点并发探测，并将带 observer 标签的 `nat_observations` 随 `node.hello` / `peer.address_update` 上报；服务器据此区分 endpoint-independent（`cone`）与地址/端口相关映射（`symmetric`），旧客户端缺少该字段时回退单观测点启发式。
- 网卡切换/地址重协商：Agent 每秒检查本机接口候选，变化时立即通知本地 peer 任务并向服务器发送 `peer.address_update`（含新候选与新观测）；`PeerMachine` 对**本端或对端任一侧**候选变化都进入重协商：字典序较小侧发起新直连（`connect_direct_once`），较大侧在 Auto 模式接受该节点的入站新 QUIC 连接；新链路建立并切换成功（双向 `AddressUpdated` 且 `detail` 含 `renegotiated`）后才关闭旧链路（make-before-break），中继路径则立即触发升级探测。整个过程不重建转发监听、不丢 `outbound_rx` 队列。QUIC 服务端显式启用 active path migration（`ServerConfig::migration(true)`），NAT rebinding 由 QUIC 路径验证跟随；`skein-network` 单测验证客户端 UDP socket `rebind_abstract` 后既有 QUIC 连接继续传输。`m3_tun` 真实 TUN 用例通过运行时候选提供者测试钩子仅替换发起侧（较小 `node_id`）的候选列表（不修改宿主接口）；对端保持 OS 接口枚举基线并断言本端候选未变、仅经信令收到新候选，随后验证双侧 `AddressUpdated`（含 `renegotiated`）、未回退中继、ICMP 数据继续。
- 验证边界：绑定探测、NAT 分类、socket 重绑定迁移、双节点直连/中继/升级路径已在 Windows 单机回环与 WSL Kali 真实 TUN 环境实测；单侧候选变化重协商由 WSL Kali `m3_tun` 通过候选提供者测试钩子注入验证（断言已执行、非跳过；未修改真实网卡）；真实 Wi-Fi/蜂窝/多物理网卡切换与真实公网对称 NAT 未实机验证。
- 直连候选：多个候选地址（srflx、host 非回环、回环）按非回环优先排序，并在 `direct_timeout` 内**并发竞速** QUIC 握手，避免单个不可达候选耗尽超时；本端虚拟网段内的地址（TUN/Wintun/utun 虚拟 IP）从 underlay 候选中排除，收到对端候选时也做同样过滤，防止经由虚拟网卡/当前中继链路递归连接自身。握手早于 peer task 注册时，入站连接进入每对端最多 4 条的 pending 队列，注册后立即投递。
- 转发端口冲突：`forward` 创建时先检查配置表（同协议/端口与通配地址重叠）再检查 OS bind；分别返回 `conflict` + `details.reason=local_port_conflict` 或 `local_port_in_use`。外部端口被占用/转发启动失败不会触发新的打洞/中继。
- 目标策略拒绝：目标不在虚拟网段、被 `denied_cidrs/denied_ports` 命中、或未命中 `allowed_cidrs/allowed_ports` 时返回 `permission_denied`（退出码 4），`details.reason` 为稳定原因码，并写失败审计。
- 运行中更新：修改绑定端口、协议、关联服务或目标/限制时，先停止旧监听、尝试绑定新配置；失败时回滚并恢复旧监听，数据库保持旧定义。运行状态启停不推进配置 `revision`。
- 异常退出/重启：daemon 关闭时主动停止全部转发监听；进程异常退出由内核释放套接字。重启后 `enabled=true` 的转发在 daemon 启动与虚拟局域网重连后由 250ms 对账循环自动恢复；`enabled` 与最近状态/错误持久化在 SQLite；累计流量历史按采样间隔周期落库（`forward_traffic_samples`，v10），不记录逐包/逐字节载荷，daemon 异常退出最多丢失最后一个采样窗口内的样本。
- 卸载/退出：停止节点运行时、删除虚拟网段路由、关闭虚拟网卡、释放节点会话；Linux TUN 退出清理已由集成测试验证；Windows Wintun 清理路径已实现并通过 2026-12-27 管理员验收（断开与停止 daemon 后适配器/IP/路由无残留）；macOS 清理路径仅交叉检查。

## 8. 交付状态与后续里程碑

| 能力 | 状态 | 归属 |
| --- | --- | --- |
| `network/node/virtual_ip/forward/service` 类型与资源命名 | 已定型 | M0 |
| Agent/Server 配置模型与校验（显式服务器、角色、TLS、配额） | 已实现 | M0 |
| 节点身份/注册/证书、QUIC 打洞、直连↔中继切换、端到端加密 | 已实现（单实例），Linux 集成测试通过；STUN 风格多观测点 NAT 判定与 UDP socket 重绑定 QUIC 迁移单测通过 | M3 |
| 虚拟网卡/路由/MTU/metric、真实路径指标与事件 | Linux TUN 已实现并实测；Windows Wintun 打包/加载/路由检查与 2026-12-27 管理员单机适配器/IP/路由/MTU/metric/清理验收通过（跨机数据面未实机）；macOS 代码路径通过交叉检查、未实机 | M3 |
| CLI（`skein network/node/vip`）与 daemon 内嵌节点、SSH 部署入口 | 已实现并集成测试 | M3 |
| 服务级/端口级转发（复用虚拟局域网） | 已实现：TCP/UDP 回环监听、策略、冲突检测、并发/超时、统计、自动恢复 | M4 |
| 目标节点侧 `127.0.0.1` 服务代理 | 已实现：Agent 显式 `service_proxies` 白名单、TCP/UDP VIP 监听转发、能力声明、监听/错误/停止 `service.proxy.state` 事件、`service.target_binding` 配置/状态/审计与 GUI/CLI 入口；内嵌节点白名单 v9 持久化并纳入 `NetworkStatus.service_proxies` 快照；代理引擎 TCP/UDP 回环转发单测在 Windows 通过；Linux 真实 TUN/netns 双节点场景在 WSL Kali（root）通过 | 后续增强（Windows 真实 Wintun 跨机路径仍未实机验证；独立 Agent 暂无反向状态通道） |
| 协调/中继数据面、mTLS、票据配对、透明转发、配额/限流/黑白名单、健康/指标/排水 | 已实现（M3 单实例；M5 月周期配额、指标补齐、热加载/监听重绑/证书轮换/灰度/OTLP） | M3/M5 |
| 横向扩展/多区域、共享弱状态与月度配额（`WeakState` SQLite/内存/Redis/etcd）、区域中继调度、节点多端点故障切换与中继回退 | 已实现并集成测试；Redis/etcd 适配器（含共享配额/全往返超时）经进程内假服务单测覆盖，真实外部实例、Docker/K8s 尚未实机 | M5（后续补验） |
| NAT 探测/网卡切换与 QUIC 迁移 | 已实现：多观测点 STUN 风格 Binding、`open`/`cone`/`symmetric`/`unknown` 判定、候选地址变化 make-before-break 重协商（含 WSL `m3_tun` 候选提供者钩子单侧注入验证）、QUIC active migration；回环/单机测试通过；真实多物理网卡/公网 NAT 未实机 | 后续增强 |
| GUI 服务器列表、节点目录多选小网/右键 P2P、P2P 内网穿透、一键部署 Agent 与中继服务器 | 已实现（自动化测试；真实 SSH Linux VPS 上传/quickstart/隧道与 Windows 打包后 GUI 实机待复验） | M4/后续批次 |
| Windows/macOS 虚拟网卡、转发引擎与原生部署运行 | Windows 已完成 NSIS/GUI/Named Pipe/令牌 ACL/本机 PTY/agent-server `--no-tun` 实机验证，以及 2026-12-27 管理员验收的单机 Wintun 网卡/IP/路由/清理、WinSW 服务与 MSI `perMachine`（28 PASS / 0 FAIL，见 `docs/operations/windows-acceptance.md` 第 15 节）；Windows 真实 Wintun 跨机数据面/转发仍未实机；macOS 原生运行待原生环境 | M6 实机验证 |
