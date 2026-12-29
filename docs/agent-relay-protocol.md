# 节点 Agent、协调服务器与中继服务器协议设计

> 状态说明（M3 + M5 已实现）：节点身份/准入、协调信令、中继、QUIC 打洞/中继回退、节点间端到端加密、配额/限流与实时状态（M3）之上，M5 已落地共享弱状态抽象（SQLite 共享/内存/Redis/etcd）、实例与节点在场/待配对中继共享、区域/负载中继调度、配置热加载（含监听与 TLS 无中断重绑定）、排水/灰度与证书/票据轮换、OpenTelemetry/HTTP JSON 追踪、Prometheus 指标补齐、Docker/Compose/systemd/K8s 资产与节点故障切换；实现位于 `skein-network`、`skein-agent`、`skein-server`、`skein-daemon`，运维细节见 `deployment.md`。Redis/etcd 适配器已由进程内假服务单测覆盖，真实外部实例与 Docker/K8s 未在本环境实机验证。实现不得修改已固定的资源命名、版本化/能力协商、角色分离与端到端加密原则。

## 1. 角色分离

### 1.1 协调服务器（Coordination / Signaling）

职责：

- 节点注册、鉴权（短期注册令牌 → 节点证书）、证书签发/续期/吊销；
- 节点在线状态与地址交换（本地候选、反射地址、中继端点）；
- NAT 类型检测辅助（观察源地址、简单连通性探测协调）；
- 打洞失败时分配中继服务器与短期中继票据；
- 能力协商结果与网络配置下发（虚拟网段、MTU、路由策略、节点白名单）；
- 节点/租户配额策略与流控策略下发。

不负责：

- 不转发节点数据面字节；
- 不解析 SSH 或应用协议；
- 不持有节点私钥或端到端会话密钥。

当前实现（M3 + M5）：

- 持久状态位于 SQLite（`server.db`：`enrollment_tokens`、`nodes`、`network_groups`、`network_group_members`、`vip_allocations`、`server_audit`、`server_idempotency`、兼容旧版的 `node_usage`）；活动状态部分位于内存（本地在线节点、候选地址、事件订阅者），弱状态与月度配额通过 `WeakState` 共享（`server_instances`、`node_presence`、`pending_relays`、`relay_load`、`node_usage_periods`、`server_meta`）；
- `pending_relays` 与 `relay_idempotency` 带 TTL 清理；`relay_allocate` 使用串行分配锁并合并跨实例共享 `pending_relays`，避免两端同时申请时生成两个无法配对的会话；
- M5 中继调度合并本地 `relay`、静态 `relays` 目录与 `relay_load` 心跳，按“节点偏好 → 同区域 → 优先级 → 负载率 → 权重 → 稳定 relay_id”选择，并在 `RelayAllocation` 附带 `fallback_relay_urls`；
- 每个实例按 `shared_state.instance_heartbeat_s` 发布实例心跳；节点 `hello` 将在线状态写入 `node_presence`，跨实例 `peer.sync`/`relay.allocate` 在组可见性校验通过后可看到其他实例的同组在线节点与待配对中继；实例停止只清理自己持有的 presence；
- 小网分组：`network_groups` 属于 `network_id`，显式成员在 `network_group_members`，另有 `all_nodes=true` 的管理员显式全量组；未入组节点只上线等待，不自动 mesh；`hello`/`peer.sync`/`peer.update` 只返回与当前节点共享至少一个组的 peers；`relay.allocate` 拒绝跨组节点对。组变更在同一 SQLite 事务内向 `server_meta` 的 `network_group_version:<network_id>` 原子递增共享版本；`hello`/`peer.sync`/心跳返回的 `state_seq` 合并该共享版本，因此任一副本收到心跳都能让节点发现组变更并调用 `peer.sync`，同时清理跨组待配对中继并向本实例在线节点推送按组过滤的 `peer.update`。Agent 收到缩小的 peer 集合后先停止并删除移出 peer 的内部 VIP 路由，再清理节点/路径映射；
- 灰度准入（`rollout.canary` + `canary_traffic_percent`）按 `SHA-256(instance_id || ":" || node_id) % 100 < percent` 判定；未命中的 `register`/`hello` 返回 `unavailable` + `reason=canary_rollout` + 健康协调端点/中继目录，且 `register` 在消费令牌前拒绝；
- `skein-server init` 生成独立 Node CA 与 Admin CA、服务器/管理证书与 Ed25519 中继票据密钥。

后续（非 M5 已验证范围）：

- 通过 `WeakState` 的 Redis/etcd 适配器支持跨主机共享弱状态与月度配额；Redis 以 `{key_prefix}{instances|presence|pending_relays|relay_load}` Hash 保存 JSON 记录、以 `{key_prefix}node_usage` Hash 的 `HINCRBY` 原子累计用量，etcd 以 `{key_prefix}{collection}/{id}` 保存并经 v3 HTTP JSON gateway 读写（用量使用 `/v3/kv/txn` VERSION 比较的 CAS 更新）；SQLite 后端仍适用于单机多实例或支持 POSIX 锁的同区域共享卷；
- 由 DNS/全局负载均衡在协调端点间做地理路由；节点侧的候选端点故障切换与重连已实现。

### 1.2 中继服务器（Relay）

职责：

- 仅对两个已授权节点之间的流量做透明字节流转发；
- 校验由协调服务器签发的短期中继票据（绑定节点对、网络、会话、时长/流量配额与过期时间）；
- 节点主动出站连接中继（QUIC/UDP，失败回退 TLS/TCP）；中继**从不主动连接节点**；
- 按租户/节点执行带宽、并发会话数、会话时长、流量配额、连接速率限制；
- 记录会话级字节统计、配额使用与异常检测信号。

不负责：

- 不解析 SSH 或任何应用层协议；
- 不终结节点间端到端加密；
- 不存储业务数据或凭据；
- 不承担节点发现与地址交换。

当前实现（M3 + M5）：

- 中继外层使用 mTLS QUIC（ALPN `vela-relay/1`）并支持 TLS/TCP 回退；校验协调签发的短期票据，按 `relay_session_id` 将两端配成一对后透明双向转发；
- 配对后节点在转发的字节流内建立内层 TLS 1.3 mTLS（ALPN `vela-node-e2e/1`），中继不终止、不解析内层载荷；
- 每节点带宽令牌桶、并发会话数、会话时长/字节、UTC 自然月流量配额（`node_usage_periods`，多实例共享并同步）、每 IP/每节点连接速率限制、认证失败临时封禁与 allow/deny 名单；
- 中继通过 `relay_load` 发布容量/负载/权重/优先级/健康状态（排水时标记 `draining`）；协调服务器按区域与负载分配并在票据中绑定目标 `relay_id`/`relay_url`，节点失败时可按 `fallback_relay_urls` 与配置端点回退；
- 支持独立部署（`signaling_only`，不启动中继）、独立中继进程（`signaling_and_relay`，只对外发布 relay 端口）与合并部署（协调/中继/管理/指标/健康独立监听器）；
- TLS 证书/私钥、CA（含 `client_ca_previous_file`）、票据公钥（含 `ticket_public_key_previous_file`/`ticket.pub.prev`）与监听地址可在运行时热加载；旧 QUIC endpoint 保留到连接排空或宽限期结束。

## 2. 身份与鉴权

### 2.1 节点身份（已实现）

- 每个节点首次启动生成 Ed25519 密钥对；节点目录 `<data_dir>/network/` 以 `0700` 创建，`node.key`/`node.crt`/`ca.crt`/`enrolled.json` 以 `0600` 原子写入（当前未接入 OS Keychain/TPM，属后续增强）。
- `node_id = "node_" + hex(SHA-256(public_key)[..16])`（32 位小写十六进制），与 `NodeId` 格式一致。
- `skein-server init` 生成两级 CA：Node CA（签发节点证书与协调/中继服务器证书）与 Admin CA（独立签发 Admin 服务端/客户端证书）。节点证书由 Node CA 签发，身份绑定 `node_id`，TTL 由 `rollout.cert_ttl_s` 控制（默认 86400 秒）。
- 节点在证书到期前 `cert_renew_before_s`（默认 3600 秒）通过 mTLS `cert.renew` 提交 CSR 与续期 PoP 签名完成续期，并原子替换本地证书；新信令连接使用新证书，已建立数据面 QUIC 的内层证书热轮换需重连（M5 优化）。
- 长期身份是节点密钥；**不**使用跨节点共享静态令牌作为常态鉴权。
- 管理面监听器只信任 Admin CA 签发的客户端证书；节点证书访问 Admin 端口被拒绝（集成测试覆盖）。管理 API 支持 `admin.group.create/list/update/delete`（仅 Admin CA 客户端）；`admin.node.list` 接受可选 `network_id` 并校验归属。节点目录（`network.server.nodes`）通过该管理面读取，不向普通节点暴露全量节点列表。

### 2.2 入网与短期令牌（已实现）

1. 管理员通过 `skein-server token create`、`skein network token create`（daemon 经 Admin mTLS 端点）或 Admin RPC 生成注册令牌；支持 `ttl_seconds`（1–3600，默认 600）、`tenant_id`、可选 `node_name` 与 `max_uses`。令牌明文只返回一次，服务器仅保存 `SHA-256` 哈希。
2. 节点生成 Ed25519 密钥对与 CSR，使用 TLS 1.3 建连协调服务器（注册阶段不要求客户端证书），发送 `node.register`：`enrollment_token`、`network_id`、`node_name`、`node_id`、Ed25519 公钥（base64url）、CSR PEM、PoP 签名（`POP_CONTEXT || token_hash || network_id || node_name`）、能力集与协议版本范围。
3. 协调服务器在单一事务中校验并消费令牌（过期、吊销、使用次数、网络/租户匹配），校验公钥派生的 `node_id` 与 PoP，分配虚拟 IP，签发节点证书并返回 `RegisterResponse`（`node_id`、`tenant_id`、`virtual_ip`、`network`、`node_cert_pem`、`ca_cert_pem`、`cert_not_after`、`server_role`、协商版本、能力交集、`refresh_after_s`）。令牌不存在/过期/已用/吊销统一返回同一错误，避免探测令牌状态。
4. 节点将证书/CA/注册信息原子写入本地 `network/` 目录；此后协调、事件与中继连接均使用 mTLS。注册使用匿名 TLS，注册成功后节点重新以 mTLS 建连并执行 `node.hello`。

协调服务器另提供无认证的只读元数据请求 `server.info`（空对象 `{}`），返回 `ServerInfoResponse { network_id, network_name, server_role, protocol_min, protocol_max, server_version }`。它仅用于客户端“测试并保存”与加入模式的网络 ID 自动发现，不包含节点、对端、令牌或凭据信息；其余所有协调请求仍需节点 mTLS 证书。
5. 协调服务器在每个认证 RPC 上复查节点吊销状态；吊销同时向在线节点推送 `node.revoked` 事件，节点进入失败状态并停止数据面。节点注册/上线后默认不自动与网络内其他节点建立 peer，需由管理员创建小网组或通过 `network.connect` 多选节点加入组。

安全要求（M3 已实现部分）：

- 注册令牌只在注册阶段有效，不能用于数据面；`node_usage`/`server_audit` 不保存令牌明文；
- 中继票据由协调服务器 Ed25519 私钥签发（`ticket.key`，公钥 `ticket.pub` 交给中继），有效期 `rollout.relay_ticket_ttl_s`（默认 60 秒），绑定网络、租户、`relay_id`/`relay_url`、`relay_session_id`、节点对、配额、带宽、时长与 nonce；
- 令牌哈希常量时间比较、一次性原子消费、每 IP 连接速率限制与认证失败临时封禁；
- 所有鉴权失败统一返回结构化错误并计数，防止令牌枚举时序侧信道；
- 吊销节点后拒绝续期与新的协调 RPC；已建立的中继会话在连接失效后不能以已吊销节点证书重建（中继同样校验节点证书与吊销状态）。

## 3. 传输层与协议协商

### 3.1 传输优先级

1. **QUIC over UDP**（首选，`quinn`）：多流复用、1-RTT 握手、内建拥塞控制；当前未启用 0-RTT；
2. **TLS 1.3 over TCP**（回退）：UDP 被封锁或 NAT 不允许时的控制面与中继数据面回退；
3. 禁止明文传输；所有远程连接使用 TLS 1.3，ALPN 按角色区分：
   - `vela-agent/1`：节点 ↔ 协调服务器；
   - `vela-relay/1`：节点 ↔ 中继外层 mTLS；
   - `vela-node-e2e/1`：中继路径上的节点间内层 mTLS 端到端隧道；
   - `vela-data/1`：节点间 QUIC 直连数据面；
   - `vela-admin/1`：运维管理面（独立 Admin CA）。

`coordination_url` 与 `relay_url` 完全由用户填写，使用 `quic://` 或 `https://`/`tcp://`；回退 TCP 时保持同一 TLS 证书与 ALPN 语义。非回环地址禁止 `http://` 明文（`skein-agent` 与 daemon 校验已实现），URL 不允许内嵌凭据。客户端不内置任何默认服务器地址。

### 3.2 握手与能力协商

```text
Node                                     Coordinator
  │ ① TLS 1.3 匿名连接 (ALPN vela-agent/1)        │
  │  node.register{ enrollment_token, node_id,   │
  │                 public_key, csr_pem,         │
  │                 pop_signature, capabilities, │
  │                 protocol_min/max, candidates}│
  │─────────────────────────────────────────────►│
  │                                              │ 消费一次性令牌 + PoP
  │                                              │ 分配 VIP + 签发节点证书
  │  RegisterResponse{ node_id, virtual_ip,      │
  │                    network, node_cert_pem,   │
  │                    ca_cert_pem, server_role }│
  │◄─────────────────────────────────────────────│
  │ ② TLS 1.3 mTLS 连接 (节点证书)                │
  │  node.hello{ protocol_min/max, capabilities, │
  │              candidates, listen_port,        │
  │              preferred_relay_url? }          │
  │─────────────────────────────────────────────►│
  │  WelcomeResponse{ selected_protocol, network,│
  │                   self_node, peers[],        │
  │                   pending_relays[], state_seq│
  │                   relay, refresh_after_s }   │
  │◄─────────────────────────────────────────────│
  │ ③ 独立长连接 events.subscribe                │
  │  ◄── 全量 peer.update 快照 + 实时事件        │
```

- `protocol_min/max` 与 IPC 相同采用区间交集，选择最高公共版本；当前 Agent 协议范围 `[1, 1]`。
- `capabilities` 允许值：`ipv4`、`ipv6`、`quic`、`udp`、`tcp-fallback`、`tun`、`port-forward`、`service-proxy`、`hole-punch`；当前取客户端能力与服务器已知能力的交集，未知可选能力忽略。`service-proxy` 表示该节点启用了显式 `service_proxies` 白名单并可在自身 VIP 上代理 `127.0.0.1` TCP/UDP 服务。
- `PendingRelay`（未过期票据）随 `hello`/`peer.sync`/`heartbeat` 返回，支持节点断线后的租约/路径恢复。
- 协议消息统一封装 `ProtocolEnvelope`：

```json
{
  "protocol_version": 1,
  "message_id": "req_...",
  "idempotency_key": "optional",
  "type": "register|peer_update|path_event|relay_allocate|...",
  "sent_at": "2026-12-21T09:30:00.123Z",
  "body": {}
}
```

- **版本化与兼容**：新增字段必须可选并有默认值；枚举值新增不能改变旧值语义；不兼容变更提升协议主版本；协商失败返回 `protocol_unsupported`（同统一错误模型）。
- **帧格式**：控制面/注册流为 `u32 大端长度前缀 + JSON`（长度 1..=4 MiB；`relay.register` 上限 64 KiB）；节点间可靠数据面为 `u8 kind + u16 大端长度 + payload`（payload ≤ 65,535 字节；kind 为 IP 数据/Ping/Pong）。
- **已实现消息**：请求/响应 `server.info`、`node.register`、`node.hello`、`peer.sync`、`peer.address_update`、`relay.allocate`、`relay.release`、`cert.renew`、`node.heartbeat`、`node.goodbye`、`relay.register`、`events.subscribe`；服务端事件 `peer.update`、`relay.allocated`、`node.revoked`。管理面使用独立 mTLS 前缀 `admin.*`（token/node/vip/status/group 管理；其中 `admin.node.list` 可带 `network_id`，`admin.group.*` 需要 Admin CA 客户端）。
- **幂等与异步**：`relay.allocate` 支持 `idempotency_key` 与 TTL 缓存（同一节点重复投递返回同一分配）；`node.register` 由一次性令牌与节点记录保证不重复分配 VIP；`skein-daemon` 层的 `network.connect`、`node.deploy` 返回 `operation_id` 并支持查询/等待/取消，协议层握手/续期保持同步语义。
- **统一错误模型**：错误码与本地 IPC 同源（`invalid_request`、`auth_failed`、`not_found`、`conflict`、`timeout`、`rate_limited`、`unavailable`、`internal` 等），payload 为 `{code,message,retryable,details?,request_id?}`。
- **事件流与恢复（当前语义）**：协调服务器用内存事件订阅向节点推送 `peer.update`（携带协调 `state_seq`）、`relay.allocated`（中继分配通知）与 `node.revoked`（吊销通知）；`events.subscribe` 成功后先发送全量 `peer.update` 快照，再推送实时事件。协议层不承诺跨事件类型的全局单调 seq（`relay.allocated` 的 seq 为通知时间戳）；断线重连后节点重新执行 `node.hello` + `peer.sync`，以快照与 `state_seq` 为准；若请求的 `last_seq` 领先于服务器 `state_seq` 则返回 `resync_required=true`。当前协议层不保留长期历史事件窗口（历史重放由 daemon 持久事件日志 `event.replay` 提供），多实例/共享事件缓冲属 M5。

## 4. 连通建立、打洞与中继回退

### 4.1 候选地址与 NAT 检测

1. 节点采集本机 IPv4 接口与回环地址（`host` candidates），并通过同端口 UDP mux 绑定监听端口；协调服务器在 `node.register`、`node.hello`、`peer.address_update` 中观察源地址，生成 `srflx` 候选参与交换（`skein-agent` 与 `skein-server` 已实现）。
2. 协调服务器在同一 UDP 端口响应 STUN 风格 Binding 探测（`VELA-BIND/1 <nonce>` → `VELA-BOUND/1 <observed-addr> <nonce>`；nonce 8–64 字符、无认证、响应仅回显源地址并限制放大）。节点从共享数据 UDP 端口向已配置/学习到的多个协调端点并发探测，将 `NatObservation { observer, observed_addr }` 列表随 `node.hello` / `peer.address_update` 的 `nat_observations` 字段上报（字段可选，兼容旧客户端）。
3. 协调服务器把本端 QUIC 观察与上报观测（按 observer 去重；若本端观察已出现在上报中则不重复计数）合并分类：多观测点映射一致 → `cone`（与 host 完全一致时为 `open`），映射不一致 → `symmetric`；只有单观测点时保留启发式（host 精确匹配 → `open`，host IP 命中或端口保持 → `cone`，否则 `unknown`）。不依赖第三方 STUN 服务。
4. 协调服务器通过 `peer.update` / `peer.sync` 仅向同组节点（或存在显式全量组时的全部节点）交换候选地址、能力、观察地址与 NAT 类型；双方基于候选地址独立探测。未入组节点不收到其他节点候选，也不自动建立 peer。

### 4.2 打洞与直连

- **候选与打洞**：发起方由 `node_id` 字典序较小的节点担任，向对端候选周期性发送带随机 nonce 的 UDP 打洞波次，并尝试 QUIC 直连（ALPN `vela-data/1`，节点证书 mTLS）；对端通过同一 UDP mux 接收探测并接受 QUIC 入站。打洞与 QUIC 复用同一 UDP 端口，不修改系统路由。
- **直连建立**：收到匹配 nonce 的 Pong 且 QUIC 双向流可打开后，数据面直接走节点间 QUIC，不经过协调/中继服务器；协调信令连接继续心跳与地址更新，以便网络变化时重新协商。
- **模式与滞回**：`DirectMode::Auto` 先尝试直连，超时/失败后回退中继；`DirectMode::RelayOnly` 强制中继。中继路径上每隔 `direct_retry_interval`（默认 8 秒）探测直连，连续 `direct_upgrade_threshold`（默认 2 次）成功才升级直连；直连路径上连续 `direct_downgrade_misses`（默认 3 次）未收到 Pong 则降级回中继。测试运行时使用 `ClientRuntimeConfig::fast_for_tests()` 缩短间隔与阈值。

### 4.3 中继回退

1. 打洞超时或失败 → 节点向协调服务器发送 `relay.allocate`；协调服务器先校验节点对共享小网组（跨组返回 `not_found`），再为同一节点对复用未过期的 pending 会话（`relay_allocate_lock` 串行化分配，避免两端各自生成不同会话），签发短期 Ed25519 票据（绑定节点对、会话 ID、配额、带宽、时长与 nonce），并把对端视图通过 `relay.allocated` 事件推送。
2. 两个节点分别**主动出站**连接中继（QUIC 优先，TLS/TCP 回退），提交 `relay.register`（票据、`relay_session_id`、节点对）；中继验签、校验网络/租户/allow-deny 与配额后按 `relay_session_id` 配对。
3. 配对后节点在转发的字节流内建立内层 TLS 1.3 mTLS 隧道（ALPN `vela-node-e2e/1`，校验对端节点证书与 `node_id`）；中继仅转发外层 mTLS 连接里的密文帧，不终止、不解析内层协议。
4. 中继只统计并执行配额/限流，不保存载荷；转发会话在票据/配额/时长/空闲超时或连接关闭时结束。集成测试通过 `test-support` 观察钩子抓取中继可见字节，断言其中不含节点间应用明文。
5. 若直连在后续探测中成功，节点关闭当前中继链路并切换到直连，发出 `relay_upgraded_to_direct`；旧会话结束时由中继释放活跃会话与计数。

### 4.4 连接恢复、地址变化与优雅关闭

- **地址变化与迁移**：Agent 每秒 `refresh_host_candidates`；变化时通过 `peer.address_update` 上报新候选和重探测的 NAT 观测，协调服务器重算 `observed_addr`/`nat_type` 并向其他节点广播 `peer.update`。本地 peer 任务在**本端候选变化或对端 `candidates_rx` 变化时均标记重协商**：直连路径下由 `node_id` 字典序较小侧发起新 QUIC 直连，较大侧在 Auto 模式接受该节点的入站新连接；新路径建立并切换成功（`address_updated`，完成后才关闭旧链路，make-before-break）后再释放旧链路；中继路径立即安排升级探测。QUIC 服务端启用 active path migration，NAT rebinding 由 QUIC 路径验证自动跟随；`skein-network` 单测验证同一 QUIC 连接在客户端 UDP socket 重绑定后继续传输；`m3_tun` 真实 TUN 测试通过运行时候选提供者测试钩子仅在发起侧（字典序较小 `node_id`）注入新候选、不修改宿主接口；对端保持 OS 接口枚举基线并断言本端候选未变、仅经信令收到新候选，随后双侧产生含 `renegotiated` 的 `AddressUpdated`、不回落中继且 ICMP 数据继续。真实 Wi-Fi/蜂窝/多物理网卡切换与公网对称 NAT 未实机验证。
- **断线重连**：信令连接断线后指数退避重连（带抖动），重连后重新 mTLS 鉴权、执行 `node.hello` / `peer.sync` 恢复在线状态与对端快照；心跳默认 5 秒，协调服务器在 `rollout.node_offline_timeout_s`（默认 30 秒）后标记节点离线并通知对端。
- **租约与恢复**：未过期的短期中继票据随 `hello`/`peer.sync`/`heartbeat` 返回，节点可复用票据恢复中继配对；不允许无认证 0-RTT 修改关键状态（当前也未启用 0-RTT）。
- **优雅关闭**：节点发送 `node.goodbye`（可选原因）并关闭中继/直连链路，本地清理虚拟网卡与虚拟网段路由；中继收到 `goodbye` 或连接关闭后释放会话。服务器排水时停止接受新会话并等待 `drain_timeout_s`，随后强制关闭剩余转发。
- **幂等**：`relay.allocate` 支持 `idempotency_key` + TTL 缓存；`relay.release` 重复调用返回成功；注册由一次性令牌保证不会重复使用。

## 5. 路由与数据面隔离

- 虚拟局域网数据面只路由虚拟网段 CIDR 内的流量；默认路由 0.0.0.0/0、::/0 不被修改。Linux 使用 `ip addr add <vip>/32` 与 `ip route add <cidr> dev <iface> metric <m>`；Windows 使用 PowerShell `New-NetIPAddress -PrefixLength 32` 与 `New-NetRoute -DestinationPrefix <cidr>`；macOS 使用 `ifconfig`/`route` 仅安装虚拟网段路由。创建前检查同 CIDR 是否已被其他接口占用，冲突返回 `conflict`/`unavailable`。
- 每个节点分配该虚拟网段内唯一虚拟 IP（协调服务器在事务中持久化分配；重复/非法地址被拒绝）；本机接口只配置该 `/32` 地址与虚拟网段路由。
- MTU 与接口 metric 由网络配置下发，节点上报实际生效值；分片/路径 MTU 发现由 QUIC 数据面处理。
- 同一时刻只允许一个活动网络运行时持有一张虚拟网卡；daemon `NetworkManager` 拒绝并发 `network.connect`（`conflict`），断开/退出时清理路由与接口。
- SSH 管理器的主机配置 `network_node_id` 在 connect 时解析为该节点当前虚拟 IP（`SshEngine::with_network_resolver`），再经本机虚拟网卡路由；节点离线或无虚拟 IP 时返回明确错误。
- 服务级转发（M4 已实现）只建立本机回环监听并访问目标虚拟 IP，复用现有虚拟网卡路由与节点直连/中继数据面，不修改节点间打洞/中继协议，也不新增虚拟网卡或默认路由。

## 6. 配额、限流与防滥用（M3/M5）

协调服务器与中继服务器执行（配置位于 `limits`，所有数值必须 > 0）：

| 控制项 | 说明 |
| --- | --- |
| 节点带宽 | 中继按 `per_node_bandwidth_bps` 为每节点维护令牌桶（burst = max(2×带宽, 64 KiB)）；超限等待配额恢复 |
| 并发会话数 | `per_node_max_sessions`（每节点）、`per_node_max_pending_sessions`（待配对）与 `relay.max_sessions`（实例）；超限返回 `rate_limited` + `retry_after_ms` |
| 会话时长 | `per_node_max_session_duration_s`；到期关闭会话并计入配额拒绝 |
| 流量配额 | `per_node_max_monthly_bytes` 同时作为会话字节上限与节点 UTC 自然月配额（`WeakState` 月度分桶：SQLite `node_usage_periods`、Redis `HINCRBY`、etcd CAS 事务）；会话每 500 ms/结束时经 `WeakState::add_node_usage` flush，并每秒 `get_node_usage` 同步其他实例已 flush 用量；耗尽返回 `rate_limited` + 到下一 UTC 月初的 `retry_after_ms`（封顶 31 天） |
| 连接速率 | `max_connections_per_ip_per_minute`：协调与中继各自按来源 IP 60 秒窗口限制；超限返回带 `retry_after_ms` 的 `rate_limited` |
| 黑白名单 | `allowlist`/`denylist` 精确匹配 `node_id`、`tenant_id` 或 `network_id`；denylist 优先，空 allowlist 表示全部允许；M5 支持热加载 |
| 异常检测 | 认证失败按来源 IP 计数（阈值 10 次），触发 60 秒临时封禁；拒绝次数计入指标 |
| 数据面保护 | 中继仅接受有效签名票据（当前与可选 previous 公钥）的主动出站连接；拒绝未配对、重复配对、排水期新会话与超配额会话；控制帧上限 4 MiB、数据帧 payload 上限 65,535 字节；中继不解析内层载荷 |

限流/配额拒绝统一返回 `rate_limited`（retryable=true）并带 `retry_after_ms`；黑名单/封禁返回 `auth_failed`（不可重试），不泄露内部策略细节。M5 已实现月周期滚动、每节点待配对上限与跨实例共享配额（SQLite 共享卷或 Redis/etcd 原子计数下按 flush/1 秒同步窗口近似一致，最终准确；`on_unavailable=memory` 降级时月度用量回退本地 `server.db`，跨实例一致性在降级窗口内暂停）。Redis/etcd 适配器由假服务单测覆盖，真实外部实例未实机验证；租户级精细策略表尚未拆分。

## 7. 可观测性

### 7.1 指标（已实现 Prometheus 端点，M3/M5）

`skein-server` 在 `observability.metrics_listen`（默认 `127.0.0.1:9100`）暴露 `/metrics`，当前指标：

- 协调：`skein_coordination_online_nodes`、`skein_coordination_registrations_total`、`skein_coordination_registration_failures_total`、`skein_coordination_auth_failures_total`、`skein_coordination_cert_renewals_total`、`skein_coordination_relay_allocations_total`、`skein_coordination_requests_total{method}`、`skein_coordination_request_duration_seconds{method}`（直方图）、`skein_coordination_rpc_errors_total{method,code}`、`skein_coordination_hello_total`、`skein_coordination_heartbeats_total`、`skein_coordination_peer_updates_total`、`skein_coordination_address_updates_total`、`skein_coordination_goodbye_total`、`skein_coordination_canary_rejections_total`、`skein_coordination_connections_active`、`skein_coordination_event_subscribers`；
- 中继：`skein_relay_active_sessions`、`skein_relay_pending_sessions`、`skein_relay_capacity_sessions`、`skein_relay_sessions_total`、`skein_relay_bytes_forwarded_total`、`skein_relay_session_bytes_total`、`skein_relay_quota_rejections_total`、`skein_relay_rate_limit_rejections_total`、`skein_relay_rejections_total{reason}`、`skein_relay_session_duration_seconds`（直方图）；可选 `skein_relay_node_usage_bytes{node_id}`（`observability.metrics_per_node_labels=true` 时开启，默认关闭避免高基数）；
- 实例：`skein_server_draining`、`skein_server_ready`、`skein_server_uptime_seconds`、`skein_server_config_generation`、`skein_server_config_reloads_total`、`skein_server_config_reload_failures_total`、`skein_server_canary_traffic_percent`、`skein_server_trace_dropped_spans_total`、`skein_server_build_info{region,role,instance_id,version}`。

节点/daemon 通过 `NetworkStatus` 与 `network.path.changed` 暴露每对端路径、直连地址、候选地址、NAT 类型、RTT/抖动/丢包/吞吐、中继服务器/会话 ID/配额与 MTU/metric；服务器侧通过 peer update/address update/中继分配/canary/拒绝原因等指标提供路径信号计数。中继指标包含每节点转发字节统计（内部 map，可通过可选标签或会话结束同步观测）。

### 7.2 日志、追踪与审计

- 日志：结构化日志（`observability.log_format = json|text`），记录 `instance_id`/region/组件、节点/会话/中继 ID、错误码、字节数与耗时；不记录载荷字节、令牌、私钥或请求正文。
- 追踪（M5）：`observability.otlp_endpoint`（默认 `null` 关闭）、`otlp_timeout_ms`、`otlp_service_name`、`otlp_ca_file` 控制 OTLP/HTTP JSON 导出（`POST <endpoint>/v1/traces`，批量 64 spans/1 秒）；`trace_sample_ratio` 控制采样。Span 覆盖协调方法、`relay.register`、`relay.session` 与 `config.reload`；敏感属性名丢弃，PEM/token 值替换为 `[redacted]`。HTTPS endpoint 必须配置 `otlp_ca_file`。
- 审计：协调服务器将注册、密钥续期、中继分配、节点吊销、token/VIP、`config.reload`（含 changed_fields/restart_required）、`instance.drain`/`resume`、`rollout.set` 写入 SQLite `server_audit`；daemon 将 `network.connect`、`network.disconnect`、`network.token.create`、`node.enroll`、`node.deploy`、`node.install_command`、`node.revoke` 写入 `audit_log`。审计详情不含令牌、私钥、密码或载荷。
- 健康检查：`observability.health_listen`（默认 `127.0.0.1:8080`）提供 `/livez`（存活）、`/readyz`（就绪；排水或未就绪返回 503）、`/status`（JSON 实例状态：region/role/instance_id/version/draining/ready/config_generation/uptime/online_nodes/active_relay_sessions）；`metrics_listen` 同样提供 `/status`。

## 8. 运维与发布能力

| 能力 | M3/M5 状态与说明 |
| --- | --- |
| 配置热加载 | 已实现（M5）：`rollout.hot_reload` 文件哈希监听（1s）+ Unix SIGHUP + mTLS admin `reload`；limits/observability/rollout/relays/relay 容量/TLS 证书/票据密钥/shared 心跳可热更；监听地址变化先绑定新监听器再停止旧 accept（已有连接不中断）；无效/失败配置保留旧值并回滚；需重启字段在 `restart_required` 中报告 |
| 健康检查 | 已实现：`/livez` 200；`/readyz` 就绪 200、排水/未就绪 503；`/status` JSON 摘要 |
| 灰度升级 | 已实现（M5）：canary 准入（确定性哈希 + 消费令牌前拒绝并返回稳定端点列表）；`rollout set-canary` 共享运行期覆盖（0 = 回滚/停止灰度）；配合排水与编排器滚动；未实现自动指标评估/promote |
| 优雅下线 | 已实现：排水拒绝新 register/hello/relay.allocate 并返回替代端点，广播 `server.draining` 触发节点迁移；已有信令/心跳/续期/中继会话继续，等待活跃中继会话至 `drain_timeout_s` 后强制关闭；`resume` 恢复；`SIGTERM`/K8s `preStop` 触发 |
| 多区域/多实例 | 已实现（M5 + 外部适配器）：`WeakState` 抽象（SQLite 共享/内存/Redis/etcd）、实例目录与心跳、节点在场/待配对中继共享、区域/优先级/负载/权重中继调度、节点多协调端点故障切换与中继回退；Redis/etcd 适配器经假服务单测覆盖，真实外部实例与 Docker/K8s 未在本环境实机验证 |
| NAT 探测与连接迁移 | 已实现：STUN 风格 Binding 端点 + 多观测点 `open`/`cone`/`symmetric`/`unknown` 判定；候选地址变化上报与 peer make-before-break 重协商（`m3_tun` 以运行时候选提供者钩子仅替换发起侧候选验证单侧变化，对端保持宿主枚举基线）；QUIC active migration（socket 重绑定单测通过）；真实物理网卡/公网 NAT 未实测 |
| 证书与密钥轮换 | 已实现：`cert rotate --kind server|admin-server|ticket|ca` 与 `cert ca-cutover begin/status/promote/complete/rollback`；CA 双信任下发给节点、心跳触发自动续期、在线节点 ACK 门禁、自动提升/清理与协调/中继/管理面 TLS 热加载；单实例 + 真实 agent 端到端测试通过 |
| 发布与兼容 | 协议版本区间 `[1,1]` 与能力协商已实现；兼容性错误返回 `protocol_unsupported`；滚动升级由排水 + 多端点故障切换 + 灰度准入支持；部署资产见 `deploy/` 与 `docs/deployment.md` |

## 9. 服务器配置与命令契约（M3/M5 已实现）

配置模型位于 `crates/skein-server/src/config.rs`，`skein-server --config <file> check [--check-files]` 做完整校验并输出客观计划（`EffectiveServerPlan`）；`example-config` 输出可修改的示例（显式占位，不内置官方服务器地址）。

- `region`：区域标识（1–64 位 ASCII 字母数字、`-`、`_`）。
- `role`：`signaling_only` 或 `signaling_and_relay`，与 `relay` 配置必须一致。
- `data_dir`：可选的服务器数据目录覆盖（默认取配置文件所在目录）。
- `network`：`network_id`、`name`、`cidr`（IPv4 虚拟网段）、`mtu`（默认 1380）、`interface_metric`（默认 5300）。
- `coordination`：`listen`；`tls { cert_file, key_file, client_ca_file?, client_ca_previous_file? }`。TLS 层允许匿名连接以便执行 `node.register` 与只读 `server.info`，但除这两个请求外的所有 RPC 在应用层强制要求 mTLS 节点证书。
- `relay`（`signaling_and_relay` 必填）：`listen`、对外 `advertise_url`（`quic://`/`https://`，禁止内嵌凭据）、`relay_id`、`max_sessions`、`tls`（**强制要求 `client_ca_file` 进行节点 mTLS**，支持 `client_ca_previous_file`）、`ticket_public_key_file`、`ticket_public_key_previous_file`（双公钥过渡）、`region?`、`weight`、`priority`。
- `relays`（M5 可选数组）：远端中继目录项 `{ relay_id, region?, url, max_sessions, weight, priority, enabled }`，用于跨区域/多中继调度。
- `limits`：`per_node_bandwidth_bps`、`per_node_max_sessions`、`per_node_max_session_duration_s`、`per_node_max_monthly_bytes`、`max_connections_per_ip_per_minute`、`idle_timeout_s`、`per_node_max_pending_sessions`、`allowlist`、`denylist`。
- `observability`：`metrics_listen`、`health_listen`、`log_format`（`json`/`text`）、`trace_sample_ratio`、`audit_enabled`、`otlp_endpoint?`、`otlp_timeout_ms`、`otlp_service_name?`、`otlp_ca_file?`、`metrics_per_node_labels`、`allow_non_loopback_management`（默认 false；容器/K8s 内部显式 opt-in）。
- `rollout`：`drain_timeout_s`（1–3600）、`min_protocol_version`、`max_protocol_version`、`admin_listen`、`hot_reload`、`cert_ttl_s`、`relay_ticket_ttl_s`、`node_offline_timeout_s`、`instance_id?`、`advertise_coordination_url?`、`canary`、`canary_traffic_percent`。
- `shared_state`：`backend`（`sqlite`/`memory`/`redis`/`etcd`）、`url`、`key_prefix`、`username`、`password_file`、`ca_file`、`connect_timeout_ms`、`request_timeout_ms`、`on_unavailable`（`fail`/`memory`）、`instance_heartbeat_s`、`instance_ttl_s`（至少为心跳 2 倍）。

`skein-server init --data-dir <dir> [--config-out <file>] [--public-host <host>] ...` 生成：

- Node CA：`ca.crt`/`ca.key`（签发节点证书与协调/中继服务器证书）；
- Admin CA：`admin-ca.crt`/`admin-ca.key`；管理客户端证书 `admin.crt`/`admin.key`；管理服务端证书 `admin-server.crt`/`admin-server.key`；
- 服务器证书 `server.crt`/`server.key`；中继票据签名密钥 `ticket.key`/`ticket.pub`；
- `server.json`（配置）与 `server.db`（SQLite 状态）。

`skein-server --json quickstart --background --public-host <host>` 的报告包含 `network_id`、`network_name`、`coordination_url`/`relay_url`、`ca_cert_file`、`admin_cert_file`/`admin_key_file`/`admin_ca_file`、`admin_listen`、`pid`、`log_file` 与 `ready`，供 GUI `network.server.deploy` 校验、拉回文件并保存服务器列表；Admin/健康/指标仍只监听回环。

运行与运维子命令：

```bash
skein-server --json init --data-dir /var/lib/skein-server --public-host skein.example.com
skein-server --json run --config /var/lib/skein-server/server.json
skein-server --json token create --config /var/lib/skein-server/server.json --ttl-seconds 600
skein-server --json token list --config /var/lib/skein-server/server.json
skein-server --json token revoke --config /var/lib/skein-server/server.json --token-id <id>
skein-server --json node list --config /var/lib/skein-server/server.json
skein-server --json node revoke --config /var/lib/skein-server/server.json --node-id <node_id>
skein-server --json vip list --config /var/lib/skein-server/server.json
skein-server --json status --config /var/lib/skein-server/server.json
skein-server --json status --config /var/lib/skein-server/server.json --live
skein-server --json reload --config /var/lib/skein-server/server.json
skein-server --json drain  --config /var/lib/skein-server/server.json --reason maintenance
skein-server --json resume --config /var/lib/skein-server/server.json
skein-server --json rollout status --config /var/lib/skein-server/server.json
skein-server --json rollout set-canary --config /var/lib/skein-server/server.json \
  --instance-id <instance_id> --percent 10
skein-server --json instances list --config /var/lib/skein-server/server.json
skein-server --json relays list --config /var/lib/skein-server/server.json
skein-server --json cert rotate --config /var/lib/skein-server/server.json --kind server
skein-server --json cert rotate --config /var/lib/skein-server/server.json --kind ticket
```

`skein-server` 不提供默认公共服务器；用户必须显式配置本机/自部署地址。管理监听仅用于运维（token/node/vip/group 管理、reload/drain/rollout/instances/relays 查询），不是面向 AI 的 Web API；AI 经本地 daemon/CLI 调用。管理面使用独立 Admin CA 的 mTLS，默认仅绑定 127.0.0.1（容器/K8s 需显式 `observability.allow_non_loopback_management=true`）。M5 支持 `SKEIN_*` 环境变量覆盖实例 ID、监听地址、广告地址与中继 ID 等（旧 `VELA_*` 为 deprecated 回退；见 `docs/deployment.md` §2.2）。未显式配置 `data_dir` 时默认使用 `skein-server-data`；若旧 `vela-server-data` 存在且新目录不存在，则沿用旧目录。

## 10. Agent 配置与部署契约（M3/M5 已实现）

`AgentConfig`（`skein-types::network`）字段：

- `server.coordination_url`（必填）、`server.relay_url`（可选）、`server.failover_coordination_urls[]`（可选）与 `server.failover_relay_urls[]`（可选）：完全由用户填写；客户端无内置默认服务器。Agent 运行期还会从 `hello`/`peer.sync`/`heartbeat`/`server.draining` 学习其他健康协调端点与中继目录；
- `network_id`、`node_name`、可选 `data_dir`、`capabilities[]`、`ca_file`、`interface_name`、`listen_port`、`direct_mode`（`auto`/`relay_only`）、可选 `service_proxies[]`（每项 `{protocol: "tcp"|"udp", virtual_port, loopback_port, enabled?}`，仅允许把目标机 `127.0.0.1:<loopback_port>` 经 `<VIP>:<virtual_port>` 暴露，最多 32 项且协议+VIP 端口唯一）。

`skein-agent` 子命令：

- `check --config <file>`：校验节点名、能力令牌、URL 方案（禁止内嵌凭据；非回环地址禁止明文 `http://`）、地址/端口/直连模式；
- `status [--config <file> | --data-dir <dir>] [--json]`：输出持久化的节点快照（`node_id`、虚拟 IP、网络、证书到期时间；未运行时为离线快照）以及后台进程 `running`/`pid`、默认日志路径与入网状态；无配置文件时按 `--data-dir` 或平台默认数据目录查询；
- `example-config`：显式示例占位，不包含内置服务器；
- `enroll --config <file> [--token | --token-file <path> | --token-stdin] [--ca-file] [--data-dir] [--no-tun]`：生成/载入 Ed25519 密钥、提交一次性令牌完成注册并写入证书；
- `run [--config <file>] [--server <url> --network-id <id> --node-name <name>] [--relay <url>] [--failover-coordination-url <url>]... [--failover-relay-url <url>]... [--token | --token-file | --token-stdin] [--ca-file <pem> | --ca-pem-base64 <base64>] [--data-dir] [--no-tun] [--relay-only] [--interface-name] [--listen-port] [--service-proxy ...]... [--background]`：入网并运行节点数据面；`--config` 可选，可直接用 CLI 参数实现“单二进制 + 一条启动命令”；未注册时可携带令牌首次自动 enroll，已入网节点可省略令牌。`--ca-pem-base64` 是标准/URL-safe base64 编码的 PEM CA，用于不落地额外 CA 文件的单文件命令。`--background` 在 Unix 以 `setsid` 脱离终端、Windows 使用 `DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` 启动子进程；父进程立即返回 JSON/文本（含 `pid`、`log_file`、`pid_file`），子进程把 stdout/stderr 追加到 `<data-dir>/logs/agent.log`（Unix 0600），PID 写 `<data-dir>/agent.pid`，Windows 清除标准句柄继承标志以避免占用调用方管道。Windows 构建把经过校验的 Wintun 0.14.1 DLL（带固定内嵌标记）编入二进制，首次启用 TUN 时释放到 `<data-dir>/runtime/wintun-<sha256前16位>.dll` 并以绝对路径 `LoadLibraryW` 加载；release 缺少 `wintun.dll` 时构建直接失败，未内嵌的 debug 构建无法导出 Windows 单文件；
- `stop [--data-dir <dir>] [--config <file>] [--timeout-ms 10000] [--json]`：向 `<data-dir>/agent.stop` 写入停止请求并等待后台进程清理虚拟网卡/退出（超时后强制终止），清理 `agent.pid` 与停止文件；
- `install-command --coordination-url ... --network-id ... --node-name ... --token ... --ca-file ... [--relay-url ...] [--platform linux|macos|windows] [--agent-binary skein-agent] [--service-mode system|user] [--service-proxy tcp:8080=8080]...`：生成正规 Agent 安装命令、服务单元/plist/Windows 服务命令与卸载命令；`service_proxies` 写入生成的 `config.json`，`skein-agent run` 也支持同名参数覆盖。

`skein-agent` 的 tracing 日志由 `RUST_LOG` 控制（默认 `info`，例如 `RUST_LOG=debug skein-agent run ...`；PowerShell 可用 `$env:RUST_LOG="debug"`），并固定写入 stderr。`--json` 模式不会把日志混入 stdout：stdout 只保留该子命令约定的输出，`run --json` 仅输出连接/启动摘要 JSON，诊断日志继续走 stderr，便于脚本管道解析。

后台模式日志固定写入 `<data-dir>/logs/agent.log`（Windows 默认数据目录为 `C:\\ProgramData\\Skein\\Agent`，Linux 为 `~/.local/share/skein-agent`，macOS 为 `~/Library/Application Support/Skein/Agent`）。Windows 下 Wintun 从内嵌 blob 释放到 `<data-dir>/runtime`，不要求 exe 同目录存在 DLL；Agent 背景启动、Wintun PowerShell 配置/清理与 GUI/daemon 的外部控制台子进程一律带 `CREATE_NO_WINDOW`，不闪任何控制台窗口。

M5 故障切换行为：

- `enroll`/首次注册按 `coordination_urls()`（主 + failover）顺序尝试；`unavailable`（排水/灰度）/连接失败切换下一个端点，`auth_failed` 立即失败；`node.register` 的灰度/排水拒绝发生在消费令牌前，令牌不浪费；
- 信令断线后按候选列表轮询重连；成功连接的端点会更新 `NetworkStatus.server`（当前 `coordination_url` + failover 列表）与 `EnrolledState.coordination_url`；
- 收到 `server.draining` 事件时把当前端点在候选列表中降级并立即重连，不等待心跳超时；长期断线仍使用带抖动的指数退避；
- `relay.allocate` 响应包含 `relay_url`、`fallback_relay_urls` 与 `region`；Agent 按“偏好（若配置）→ 分配主中继 → 备用中继 → 配置的 failover/目录端点”依次尝试建立端到端中继连接。

令牌解析顺序：`--token` > `--token-file` > `--token-stdin` > 环境变量 `SKEIN_ENROLL_TOKEN`（旧 `VELA_ENROLL_TOKEN` 为 deprecated 回退）。优先使用文件/stdin/受控环境变量，避免令牌出现在 shell 历史或进程参数中；令牌不写入 `config.json`、服务单元或 `enrolled.json`，使用后即由服务器标记消费。

节点本地文件（daemon 内嵌节点位于 `<daemon_data_dir>/network/`，独立 Agent 位于 `data_dir`）：

- `node.key`（0600）/`node.crt`/`ca.crt`/`enrolled.json`（含 `node_id`、网络、VIP、证书到期时间，不含 token）/`node.lock`；目录 `0700`；
- `skein-daemon` 的 SQLite `network_configs`（v6）只保存连接参数（URL、故障切换 URL 数组、`network_id`、`node_name`、CA、接口名、监听端口、`direct_mode`、`enable_tun`、`auto_connect`），不保存令牌或节点私钥（私钥在 `network/` 文件，0600）。

从已知 SSH 主机部署（`skein node deploy` / daemon `node.deploy`）：

1. 默认模式复用 M2 SSH/SFTP 连接与 `credential_ref`，上传 `skein-agent` 二进制、配置、CA 与一次性 token 文件（本地/远端临时目录均 0600）；
2. 校验远端二进制 SHA-256 与配置，执行 `skein-agent enroll --config ... --token-file ...`，随后删除远端 token 文件；
3. 按 `service_mode` 安装并启动：`systemd_user`、`systemd_system`、`user_process`（无 systemd 主机的分离进程）或 `files_only`；
4. 作为异步 operation 返回 `operation_id`，支持等待/取消；审计只记录主机、节点名、服务模式、二进制 SHA-256/大小与路径，不记录 token 或私钥。

单二进制模式（`node.deploy` 的 `single_binary=true`，CLI `--single-binary`）：

1. 仅支持 **Linux 宿主/Linux Agent → Linux 目标**：请求阶段按 ELF/PE/Mach-O 文件头校验待上传二进制必须是 Linux ELF，Windows PE/macOS Mach-O 在发起 SSH 前即 `validation_failed`；连接后执行远端 `uname -s`，目标非 `Linux` 时明确失败（目标架构也需匹配）；只上传单个 `skein-agent` 到目标路径（`/usr/local/bin/skein-agent` 或 `~/.local/bin/skein-agent`），不写 config.json、ca.crt 或令牌文件，不生成 systemd/LaunchAgent 脚本；
2. 校验远端 SHA-256 后通过 SSH stdin 传入一次性令牌并执行 `skein-agent run --token-stdin --server ... --network-id ... --node-name ... --ca-pem-base64 ... --data-dir ... --background`（系统级模式经 `sudo -n`），令牌不出现在远端命令行、文件或审计中；
3. 等待后检查 `<data_dir>/agent.pid` 存活并返回 `NodeDeployResult { single_binary: true, started, ... }`（`remote_config_path`/`remote_ca_path` 为空串）；`files_only` 仅上传校验、不启动进程，明确返回 `started=false`，GUI 保留启动命令与令牌并提示“已上传（尚未启动）”；
4. Windows/macOS 目标不要使用单文件 SSH 一键部署；请复制对应平台的单文件 Agent 到目标机运行启动命令，或使用跨平台安装命令。

当前 `node.deploy` 仅支持 POSIX SSH 目标（Linux systemd/user_process/files_only），其中 `--single-binary` 进一步限定为 Linux → Linux 且校验二进制/目标平台一致；`install-command` 模板支持 Linux/macOS/Windows，但远程 Windows SSH 部署尚未实现（M5/M6）。

## 11. 阶段划分

| 里程碑 | 范围 |
| --- | --- |
| M0（已完成） | 共享类型、资源命名、Agent/Server 配置校验与状态骨架 |
| M1（主体完成） | 控制面硬化、事件重放、审计/设置/诊断；三平台 CI、许可证/SBOM/审计步骤在 M5 收尾；daemon 服务安装器已在 M6 交付（systemd/launchd/WinSW 模板与脚本） |
| M2（阶段二/三/四已交付） | 凭据保险库、SSH/PTY/exec/SFTP、代理/跳板、导入导出、GUI；`network_node_id` 经 M3 解析为虚拟 IP |
| M3（核心已交付，本文件 §9–§10 为实现的单实例协议） | 节点密钥/注册/证书、协调信令、QUIC 打洞、直连↔中继切换、端到端加密、Linux TUN 实测与 Wintun/utun 代码路径、实时状态/事件、CLI 部署入口 |
| M4（已实现） | `service`/`forward` CRUD、目标策略、TCP/UDP 本机回环转发、状态机与自动恢复、实时状态/流量事件、CLI 与 GUI 页面；复用 M3 数据面与路径，不扩展节点间打洞/中继协议 |
| M5（已交付，含未验证项） | 多实例/弱状态共享（SQLite/内存/Redis/etcd）、区域中继调度、节点故障切换、月周期配额、热加载（含监听/TLS 热切）、排水/灰度/证书轮换、Prometheus/OTLP、Docker/Compose/systemd/K8s 资产、演练脚本与三平台 CI/供应链基线；真实 Redis/etcd、Docker/K8s 实机与本机 `cargo audit` 待补验 |
