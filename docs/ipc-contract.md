# 本地 IPC 契约

本文档描述 `skein-daemon` 与本地客户端（`skein`、GUI、测试）之间的本地 IPC 契约。当前协议版本为 **1**，实现位于 `crates/skein-ipc` 和 `crates/skein-daemon/src/server.rs`。

## 1. 传输与端点

IPC 默认只允许本地端点；WSL 远程 daemon 模式额外允许显式配置 `tcp://127.0.0.1:<port>` **仅回环**端点，不监听任何非回环网络接口，认证与帧协议不变。TCP 模式 daemon 启动后把端点原子写入 `<data_dir>/run/wsl-ipc.endpoint` 并在退出时删除；客户端未显式指定端点时会读取该文件自动发现（见 1.4）。

### 1.1 Unix（Linux）

- 默认端点：`<data_dir>/run/daemon.sock`（Unix Domain Socket）。
- Socket 文件权限：`0600`；运行目录 `<data_dir>/run` 权限 `0700`。
- 路径长度上限：100 字节（低于 Linux/BSD `sockaddr_un` 上限，避免静默截断）；超出时返回 `invalid_request` 并提示缩短 `--data-dir` 或 `--ipc`。
- 服务端在完成握手前读取内核 `SO_PEERCRED`，要求对端 UID 等于 daemon 有效 UID；否则拒绝连接并记录 warning。
- daemon 持有单实例文件锁后才清理陈旧的 Socket 文件；正常退出时删除 Socket。

### 1.2 Windows

- 默认端点：`\\.\pipe\skein-<16 hex>`，后缀为 `<data_dir>` 规范化字符串的 SHA-256 前 8 字节（16 个十六进制字符）。
- 服务端使用显式仅当前用户 SID 的 DACL，并启用 `PIPE_REJECT_REMOTE_CLIENTS` 与 `first_pipe_instance(true)`；首个及后续管道实例均使用该安全属性。
- 每个连接完成后预先创建下一个管道实例；客户端使用 `ClientOptions::new().open(name)` 连接。
- 共享令牌 + HMAC 握手始终生效。
- **验证状态**：Windows 路径已通过 `x86_64-pc-windows-gnu` 全工作区交叉编译并包含 DACL/令牌 ACL 单测；Windows 10 原生已实测运行中 daemon 管道 SDDL 仅含当前用户 SID 允许 ACE、令牌文件为受保护 ACL 且仅当前用户 ACE。跨用户拒绝访问自动化测试、数据库文件 ACL 与跨平台完整运行时验证仍属后续项。

### 1.3 Loopback TCP（WSL Linux daemon）

- 端点格式：`tcp://127.0.0.1:<port>`；解析阶段拒绝 `0.0.0.0`、局域网 IP、`localhost` 主机名与端口 `0`。
- 仅绑定 IPv4 loopback `127.0.0.1`；`LocalListener` 会再次校验绑定/接受地址与对端地址均为 loopback，否则关闭连接或拒绝启动。
- 服务端不依赖 Unix UID 凭据（WSL 与 Windows 跨内核），但完整保留每数据目录 256 位随机 token 与双向 HMAC-SHA256 挑战/响应；错误 token 返回 `auth_failed`。
- WSL 引导由 Windows GUI 显式按钮/连接触发：Linux pid 文件校验为 `skein-daemon` 后 `SIGTERM` 停止；随包 Linux sidecar 缺失或版本不匹配时原子安装到 `~/.local/bin`；GUI 退出不会发送停止信号。

### 1.4 数据目录与端点解析

解析优先级：

1. 数据目录：`--data-dir` > 环境变量 `SKEIN_DATA_DIR` > 系统 `ProjectDirs`（qualifier=`dev`, organization=`Skein`, application=`Skein`）。
2. IPC 端点：`--ipc` > 环境变量 `SKEIN_IPC_ENDPOINT` > 发现文件 `<data_dir>/run/wsl-ipc.endpoint`（仅客户端解析且文件有效时）> 默认端点。daemon 自身不使用发现文件作为监听目标；TCP 模式 daemon 绑定后原子写入、退出时删除，非 TCP 启动会清理陈旧文件。

> 兼容：旧 `VELA_DATA_DIR`/`VELA_IPC_ENDPOINT` 仍作为 deprecated 回退。首次以默认目录启动且新目录无 `skein.db` 时，会从旧版本默认目录复制迁移 `vela.db`（含 WAL/SHM）→ `skein.db`、`vault/`、`gui-window-state.json`，不迁移 `daemon.lock` 与 `run/ipc.token`，旧目录保留。显式指定数据目录不跨目录迁移，但若该目录内只有 `vela.db` 而无 `skein.db`，会在同目录就地迁移 `vela.db`（含 WAL/SHM）→ `skein.db`（保留旧文件、不覆盖已有 `skein.db`、锁保护、幂等）。

数据目录内布局：

```text
<data_dir>/
├── skein.db               # SQLite 主库（WAL 模式）
├── daemon.lock           # 单实例文件锁（写入 PID）
└── run/
    ├── ipc.token         # 32 字节随机令牌的 64 位十六进制表示（0600）
    └── daemon.sock       # Unix IPC Socket（Windows 使用命名管道，无此文件）
```

相对路径会基于当前工作目录转为绝对路径；daemon 与 CLI 必须使用同一 `--data-dir`/环境变量才能匹配同一端点与令牌。

## 2. 帧格式

所有帧使用固定 16 字节头部 + 变长 JSON UTF-8 payload，整数采用**网络字节序（大端）**：

```text
 0                   1                   2                   3
 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                          MAGIC "VELA"                         |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|         VERSION (u16)         |  KIND (u8)    |  FLAGS (u8)   |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                     CORRELATION_ID (u32)                      |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                      PAYLOAD_LENGTH (u32)                     |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                     JSON PAYLOAD (UTF-8)                      |
|                            ...                                |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

- `MAGIC`：固定 `VELA`。
- `VERSION`：当前仅接受 `1`；不匹配返回 `protocol_unsupported`（details 包含支持版本列表）。
- `KIND`：

| 值 | 名称 | 方向 | 说明 |
| --- | --- | --- | --- |
| `0x01` | `Challenge` | Server → Client | 服务端挑战（协议范围、服务端 nonce、认证方案、实例信息） |
| `0x02` | `ClientHello` | Client → Server | 客户端协议范围、nonce、客户端名、HMAC 证明 |
| `0x03` | `ServerHello` | Server → Client | 选中协议版本、session_id、服务端 nonce、HMAC 证明 |
| `0x10` | `Request` | Client → Server | RPC 请求（payload 为 `Request`） |
| `0x11` | `Response` | Server → Client | RPC 响应（payload 为 `Response`） |
| `0x20` | `Event` | Server → Client | 事件推送（payload 为 `EventEnvelope`），`correlation_id=0` |
| `0x30` | `Ping` | 双向 | 心跳，payload 原样回显 |
| `0x31` | `Pong` | 双向 | 心跳应答 |
| `0x7F` | `Goodbye` | 双向 | 关闭原因（payload 可为 `SkeinError`） |

- `FLAGS`：保留，必须为 `0`；非 0 返回 `protocol_unsupported`。
- `CORRELATION_ID`：握手帧为 `0`；请求/响应对使用客户端生成的非零 `u32`（从 1 递增，跳过 0）；事件帧为 `0`。
- `PAYLOAD_LENGTH`：最大 `16 MiB`（`16_777_216`）；超限返回 `invalid_request` 并关闭连接。大文件/长输出必须走后续流式分块 API，而非放大单帧。
- JSON 解析失败返回 `invalid_request`；握手期间的协议/认证错误通过 `Goodbye` 帧携带 `SkeinError` 返回后关闭。

## 3. 认证握手

### 3.1 令牌

- 每个数据目录生成一个 32 字节（256 位）随机令牌，存储在 `<data_dir>/run/ipc.token`，内容为 64 位小写十六进制 + 换行。
- Unix 上 daemon 以 `0600` 原子创建（临时文件 + rename）；读取令牌时若发现组/其他用户权限位（`mode & 0o077 != 0`）则拒绝，错误码 `auth_failed`。
- Windows 上临时令牌文件在创建后应用显式仅当前用户 SID 的 DACL（`PROTECTED_DACL_SECURITY_INFORMATION`），rename 安装时保留 ACL；读取时校验文件不是符号链接/特殊文件，且有效 DACL 只包含当前用户的允许 ACE（拒绝继承自其他主体或 Everyone/Users 的权限），否则返回 `auth_failed`。
- Windows 命名管道用显式仅当前用户 SID 的 DACL 创建，并启用 `PIPE_REJECT_REMOTE_CLIENTS`；`first_pipe_instance(true)` 仍用于单实例检测。
- 客户端永不创建令牌；缺失时返回 `unavailable`，提示先启动 daemon。
- 令牌只在本机文件与握手 HMAC 中使用，**不在任何 RPC 参数中出现，不写日志**。

### 3.2 流程

```text
Client                                      Server
   │                                            │
   │  connect(endpoint)                         │
   │───────────────────────────────────────────►│ 校验 peer UID（Unix）
   │                                            │ 生成 server_nonce(32B)
   │  Frame(Challenge)                          │
   │◄───────────────────────────────────────────│ {protocol_min=1, protocol_max=1,
   │                                            │  server_nonce, auth_scheme="hmac-sha256-v1",
   │                                            │  server:{product,version,...}}
   │ 校验 scheme/版本重叠，生成 client_nonce    │
   │ 计算 client_proof                          │
   │  Frame(ClientHello)                        │
   │───────────────────────────────────────────►│ 校验版本重叠、client_name（1..=128）、
   │                                            │ client_nonce → 常量时间校验 client_proof
   │                                            │ 生成 session_id（ses_<uuidv7>）
   │  Frame(ServerHello)                        │ 计算 server_proof
   │◄───────────────────────────────────────────│ {protocol_version, session_id,
   │ 校验协议版本、server_nonce 未变            │  server_nonce, proof, server_version}
   │ 常量时间校验 server_proof                  │
   │                                            │
   │ ═════════ 已认证长连接，后续为 Request/Response/Event ═════════
```

所有握手帧的头部 `VERSION` 固定为 `1`（握手帧格式版本）；协商后的 `protocol_version` 在 `ServerHello` 中携带，后续业务帧使用协商版本。当前双方仅实现版本 1。握手单帧读写超时为 5 秒；服务端对整个握手另有 8 秒总超时。

### 3.3 HMAC-SHA256 证明

认证方案标识：`hmac-sha256-v1`。

- 随机数：32 字节 `OsRng`，编码为 64 位小写十六进制字符串（`server_nonce` / `client_nonce`）。
- 证明输出：HMAC-SHA256 的 32 字节结果，编码为 64 位小写十六进制字符串。

客户端证明消息（`\0` 表示单字节 0x00，版本号为 u16 大端）：

```text
"vela-ipc-v1/client\0" ||
server_nonce_hex || "\0" ||
client_nonce_hex || "\0" ||
client_name || "\0" ||
client_protocol_min_be16 || "\0" ||
client_protocol_max_be16
```

服务端证明消息：

```text
"vela-ipc-v1/server\0" ||
client_nonce_hex || "\0" ||
server_nonce_hex || "\0" ||
session_id || "\0" ||
selected_protocol_version_be16
```

- 客户端发送 `ClientHello` 前必须确知服务端拥有令牌；服务端返回 `ServerHello` 前必须证明自己也拥有令牌，防止本地冒充服务端。
- 服务端使用 HMAC 库的 `verify_slice`（常量时间）校验；校验失败返回 `auth_failed` 并发送 `Goodbye`。
- 每次连接生成独立的双方 nonce 与 `session_id`，旧握手帧不可重放为新会话。
- 本地 IPC 通道不额外加密（同一内核/用户上下文）；认证与完整性保护的是“对端身份 + 会话绑定”，而非网络机密性。真正跨网络的数据由节点协议端到端加密保护。

### 3.4 版本协商

双方各自声明 `[min, max]`；选择 `high = min(client_max, server_max)`，仅当 `max(client_min, server_min) <= high` 时成功。当前双方范围均为 `[1, 1]`。无交集时服务端以 `protocol_unsupported` 拒绝，`details` 包含双方范围。

## 4. RPC 消息

业务帧 payload 为 JSON 编码的 `Request` / `Response`（定义于 `skein-types::rpc`）。

### 4.1 `Request`

```json
{
  "id": "req_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
  "method": "host.create",
  "params": { "name": "Prod Web", "hostname": "10.0.0.10", "username": "deploy" },
  "dry_run": false,
  "idempotency_key": "cli:create-prod-web-1"
}
```

- `id`：客户端生成的 `RequestId`，用于请求级追踪与审计。
- `method`：见 §6。
- `params`：方法专属对象；`null` 等价于空对象（仅适用于所有字段可默认的方法）。
- `dry_run`：只读方法忽略；写方法预览结果且不落库、不消耗幂等键。
- `idempotency_key`：可选，1–128 个可打印 ASCII 字符（无空白）；只允许写方法，读取方法携带时返回 `invalid_request`。

### 4.2 `Response`

```json
{
  "id": "req_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
  "ok": true,
  "result": { "id": "host_0193...", "name": "Prod Web", "revision": 1 },
  "operation_id": null,
  "meta": {
    "server_version": "0.1.2",
    "protocol_version": 1,
    "duration_ms": 2,
    "dry_run": false,
    "idempotent_replay": false
  }
}
```

失败响应：

```json
{
  "id": "req_...",
  "ok": false,
  "error": {
    "code": "not_found",
    "message": "host host_... not found",
    "retryable": false,
    "request_id": "req_..."
  },
  "meta": {
    "server_version": "0.1.2",
    "protocol_version": 1,
    "duration_ms": 1,
    "dry_run": false,
    "idempotent_replay": false
  }
}
```

- `operation_id`：异步操作发起类方法在顶层携带；`result` 同时包含完整 `Operation` 对象。
- `meta.idempotent_replay=true` 表示本次返回的是幂等记录中的先前结果（不会重复执行、不会重复发事件）。
- `error.request_id` 与请求 `id` 一致（服务端补齐）。

### 4.3 多路复用、并发与背压

- 客户端可在同一连接上并发发送多个请求；服务端为每个连接维护请求任务集合，响应可能乱序返回，客户端按 `correlation_id` 匹配。
- 同一连接上的事件帧与响应帧可能交错；`event.subscribe` 后事件可能紧接在响应前后到达。持久事件按 `seq` 排序；ephemeral 事件（`session.output`、`sftp.progress`）用高半区 `seq` 避免冲突，按 payload 内字段排序/提示。
- **每连接在途请求上限**为 32。达到上限时读取循环在信号量上等待（对客户端形成 TCP/Named Pipe 背压）；若 10 秒内仍无空闲槽位，服务端对当前请求返回 `rate_limited`（`retryable=true`）并继续处理后续帧，不关闭连接。
- **请求超时**：普通请求在服务端有 150 秒硬超时；`operation.wait` 按请求 `timeout_ms`（上限 300 秒）+ 10 秒宽限计算硬超时。超时返回 `timeout`（`retryable=true`）；异步 operation 本身不会因等待请求超时而被取消。
- 每连接响应/事件出站队列容量 256；队列满时请求任务与事件泵等待（背压），不会无界缓存。事件广播容量 2048；订阅者过慢时客户端会收到 `Lagged`（见 §5）。
- 请求处理不阻塞读取循环，因此长时间 `operation.wait` 不会阻塞同连接的其他在飞请求；但在途请求达到 32 时新请求会按上述背压语义等待。

## 5. 事件流

- `event.subscribe` 参数：`{ "topics": ["host.*", "operation.completed"] }`；空数组表示全部主题。
- 匹配规则：精确主题，或以 `*` 结尾的前缀匹配（如 `host.*`）。
- 每个连接同时只保留一个活动订阅；再次订阅会替换旧订阅并返回新 `subscription_id`；`event.unsubscribe` 清除订阅。
- 事件帧 payload：

```json
{
  "seq": 42,
  "id": "evt_0193...",
  "ts": "2026-12-21T09:30:00.123Z",
  "topic": "host.updated",
  "resource_id": "host_0193...",
  "request_id": "req_0193...",
  "payload": { "...": "资源或操作快照" }
}
```

- `seq` 来自 `event_log` 自增主键，daemon 重启后单调延续。
- 事件总线容量 2048；订阅者处理过慢导致滞后时，服务端记录 `Lagged` warning，客户端可能丢失中间事件，应先通过 RPC 重新读取当前状态。
- 当前主题：`host.created/updated/deleted`、`group.*`、`operation.*`、`network.node.state`、`network.path.changed`、`service.created/updated/deleted`、`service.proxy.state`、`forward.created/updated/deleted/state/traffic`、`session.status/resized/output`、`sftp.progress`、`settings.updated`、`host.imported`。
- 网络事件 payload：`network.node.state` 为 `NodeStateEvent`，`network.path.changed` 为 `PathChangeEvent`；两者持久化到 `event_log`（可 `event.replay`），`NetworkStatus.seq` 与当前事件序号对齐。中继票据绝不出现在事件或状态快照中。
- 转发/服务事件 payload：`service.created/updated` 为 `ServiceSpec`（含 `target_binding`），`service.deleted`、`forward.deleted` 为 `DeleteResult`；`forward.created/updated` 为 `ForwardSpec`（含 `target_binding`）；`forward.state` 为 `ForwardStateEvent`（`forward_id`、`service_id`、`node_id`、`previous?`、`status`、`reason?`、`last_error?`、`occurred_at`）；`forward.traffic` 为 `ForwardTrafficEvent`（`forward_id`、`service_id`、`node_id`、`path?`、`stats`、`occurred_at`）。`service.proxy.state` 为 `LoopbackProxyEvent`（`network_id`、`node_id`、`status: LoopbackProxyStatus`、`occurred_at`），由 daemon 内嵌节点运行时的目标侧代理监听/错误/停止状态转发产生；高频错误以 100ms 窗口节流合并，恢复为 `listening` 时再次发布；`LoopbackProxyStatus` 含协议、`bind_address`、`virtual_port`、`loopback_port`、`state`、连接/字节/数据报计数与可选 `last_error`。除 `forward.traffic` 外全部持久化，`ForwardStatusSnapshot.seq` 与当前事件序号对齐。
- `session.output`、`sftp.progress` 与 `forward.traffic` 是**临时事件**：`EventEnvelope.ephemeral=true`，不写入 `event_log`；其 `seq` 使用高半区（`1<<63` 起的 daemon 本地单调计数）。`session.output` payload 中 `session_id`、`seq`、`offset`、`bytes`、`encoding`、`data` 提供每会话输出排序；服务端按约 20ms/16 KiB 分块合并并限制每轮最多 4 块，若本地事件待发缓冲溢出丢弃了部分原始字节，下一块会带 `gap_bytes`（客户端应回退 `session.read` 从环形缓冲补齐）。`sftp.progress` payload 仅含 `operation_id`、方向、路径、字节数、`total_bytes` 与 `percent`，最终状态以 `operation.*`/`operations` 为准。`forward.traffic` 约每秒在统计变化时推送一次，最终状态以 `forward.status`/`forward.get` 为准。
- 持久事件以 `event_log.seq` 全局排序且 `ephemeral` 省略为 `false`。
- **事件游标重放**：`event.replay` 参数 `{ after_seq, topics?, limit? }`（`limit` 默认 1000、最大 5000），返回 `EventReplayResult { events, requested_after_seq, latest_seq, oldest_available_seq, next_after_seq, has_more, resync_required }`。`events` 严格按 seq 升序且 `seq > after_seq`；`has_more=true` 时用 `next_after_seq` 翻页。
- **转发流量历史**：`forward.traffic` 实时事件保持 ephemeral；daemon 另将运行中转发的累计 `ForwardStats` 快照按 `forward.traffic_sample_interval_s`（默认 10s）写入 `forward_traffic_samples`（停止/降级/删除前补写末笔），通过 `forward.traffic.history` 只读查询（`ForwardTrafficSample` 含 `forward_id`/`service_id`/`node_id`/`path?`/`stats`/`sampled_at`，响应含 `retention` 与 `truncated`）。保留策略由 `forward.traffic_retention_max_rows`（默认 50000）与 `forward.traffic_retention_max_age_hours`（默认 168，0 关闭）控制，daemon 启动、设置变更、60 秒维护任务触发清理；不写 `event_log`，不改变事件 `seq`。
- **保留策略**：设置 `events.retention_max_rows`（默认 10000）与 `events.retention_max_age_hours`（默认 168，0 表示不按时间清理）；daemon 在启动、设置变更、事件回放前及 60 秒维护任务中清理。清理不重置 `AUTOINCREMENT`，seq 继续单调增长。
- **缺口与重连**：`after_seq` 早于当前保留窗口或领先于数据库时，`resync_required=true`。客户端应先 `event.subscribe` 再 `event.replay`，按 seq 去重后衔接实时流；`resync_required=true` 时不得把回放当作完整历史，必须按 [event-replay.md](event-replay.md) 执行“订阅 + 快照 + 游标”回退。

## 6. RPC 方法

| 方法 | 参数 | 结果 | 幂等键 | dry-run | 说明 |
| --- | --- | --- | --- | --- | --- |
| `system.health` | `{}` | `Health` | 不支持 | 忽略 | daemon 版本、PID、uptime、存储、连接数、event seq、运行中操作数、能力集（含 `forward.traffic.history`/`metrics` 与 `network*`/`node.*` 能力）及可选 `metrics_listen`（本地只读 `/metrics` 实际监听地址） |
| `system.version` | `{}` | `VersionInfo` | 不支持 | 忽略 | 产品/API/IPC/Agent 协议范围、方法列表、features |
| `system.diagnose` | `{}` | `Diagnosis` | 不支持 | 忽略 | 脱敏版本、daemon、SQLite、凭据后端、事件保留/游标与内存日志摘要 |
| `host.list` | `HostListQuery` | `Page<Host>` | 不支持 | 忽略 | 搜索、分组、多标签、分页、排序 |
| `host.get` | `{id}` | `Host` | 不支持 | 忽略 | 不存在返回 `not_found` |
| `host.create` | `HostCreate` | `Host` | 支持 | 支持 | 创建主机；支持 `proxy_url`/`proxy_credential_ref`/`jump_host_ids`；拒绝未知字段（含明文秘密字段） |
| `host.update` | `HostUpdate { id, expected_revision, patch }` | `Host` | 支持 | 支持 | PATCH 语义；显式 `null` 清空可空字段；校验代理/跳板、存在性与环；revision 冲突返回 `conflict` |
| `host.delete` | `HostDeleteParams { id, expected_revision? }` | `DeleteResult` | 支持 | 支持 | 可带乐观锁 revision；仍被作为跳板引用时返回 `conflict` + `details.references` |
| `host.test_connection` | `{id}` | `Operation`（顶层 `operation_id`） | 支持 | 支持 | 直连主机做 TCP 探测；代理/跳板主机做真实 SSH 连接/认证，结果含 `route`/`authenticated`/`error_code` |
| `host.export` | `HostExportParams { host_ids?, group_id?, tags? }` | `HostExportDocument` | 不支持 | 忽略 | 导出版本化 `skein.hosts` v1 JSON；只含配置与 credential_ref，不含秘密 |
| `host.import` | `HostImportParams { document, conflict_policy?, allow_missing_credentials? }` | `HostImportPreview`（dry-run）或 `HostImportResult` | 支持 | 支持 | 严格校验文档（未知字段拒绝，兼容读取旧 `vela.hosts`）；`fail`/`skip`/`overwrite`/`rename`；原子事务；跳板/分组映射与环校验 |
| `group.list` | `{}` | `GroupList` | 不支持 | 忽略 | 按 sort_order、名称排序，带 host_count |
| `group.get` | `{id}` | `Group` | 不支持 | 忽略 | — |
| `group.create` | `GroupCreate` | `Group` | 支持 | 支持 | 名称大小写不敏感唯一 |
| `group.update` | `GroupUpdate` | `Group` | 支持 | 支持 | PATCH 语义，乐观锁 revision |
| `group.delete` | `GroupDeleteParams` | `DeleteResult` | 支持 | 支持 | 关联主机自动变为未分组（FK `ON DELETE SET NULL`） |
| `operation.get` | `{id}` | `Operation` | 不支持 | 忽略 | — |
| `operation.list` | `OperationListQuery` | `OperationList` | 不支持 | 忽略 | 可按状态过滤，按创建时间倒序 |
| `operation.wait` | `OperationWaitParams { id, timeout_ms? }` | `Operation` | 不支持 | 忽略 | 默认 30s，最大 300s；超时返回 `timeout` + operation 快照 |
| `operation.cancel` | `{id}` | `Operation` | 支持 | 支持（预览不放状态） | 运行中发取消；已取消幂等；已结束非取消返回 `operation_not_cancellable` |
| `event.subscribe` | `EventSubscribe { topics }` | `EventSubscribeResult` | 不支持 | 忽略 | 连接级实时事件订阅 |
| `event.unsubscribe` | `{}` | `{ "unsubscribed": bool }` | 不支持 | 忽略 | — |
| `event.replay` | `EventReplayParams { after_seq, topics?, limit? }` | `EventReplayResult` | 不支持 | 忽略 | 回放 `seq > after_seq` 的持久事件；分页、保留边界与 `resync_required` 缺口检测（见 §5 与 event-replay.md） |
| `batch.execute` | `BatchRequest` 或 BatchItem 数组 | `BatchResult` | 支持（顶层 + 子项） | 支持 | 顺序执行，单项错误不使响应 `ok=false`；退出码由 CLI 按首个失败项决定 |
| `credential.status` | `{}` | `CredentialStatus` | 不支持 | 忽略 | 当前保险库后端（`os_keychain`/`encrypted_file`）与可用性 |
| `credential.list` | `{}` | `CredentialList` | 不支持 | 忽略 | 仅元数据，无秘密 |
| `credential.get` | `{id}` | `CredentialMetadata` | 不支持 | 忽略 | 不存在返回 `credential_not_found` |
| `credential.import` | `CredentialImportParams { kind,label,secret }` | `CredentialMetadata` | 不支持 | 支持（只预览元数据） | 秘密单向写入；响应/事件/日志/SQLite 无明文；禁止出现在 batch |
| `credential.update` | `{id,label}` | `CredentialMetadata` | 支持 | 支持 | 仅更新标签 |
| `credential.delete` | `{id}` | `DeleteResult` | 支持 | 支持 | 仍被主机引用时返回 `conflict` + `details.references` |
| `credential.rotate` | `{id?, rotate_kek?}` | `CredentialRotateResult { rotated_deks, rotated_kek, rotated_ids, dry_run }` | 支持 | 支持 | 指定 `id` 轮换单条 DEK；省略 `id` 轮换全部 DEK；`rotate_kek=true` 轮换 KEK 并重封装 DEK（不可与 `id` 同用）；支持幂等键 |
| `credential.export` | `{ids?, passphrase}` | `CredentialBundle`（`skein.credentials.v1`） | 不支持 | 支持（只返回数量/ID 预览） | 口令至少 12 字符；响应仅为密文包；禁止出现在 batch；成功/失败写审计且不记录口令 |
| `credential.import_bundle` | `{bundle, passphrase, preserve_refs?}` | `CredentialBundleImportResult { imported, mappings, dry_run }` | 支持 | 支持（AEAD 校验并返回预览） | 校验 Argon2id 参数、SHA-256 与 AEAD（兼容旧 `vela.credentials.v1` 包）；保留引用冲突返回 `conflict`；写入前可演练；同幂等键重放返回首次导入结果；禁止出现在 batch |
| `session.open` | `SessionOpenParams { kind?, host_id?, shell?, args?, cwd?, cols, rows, term, encoding?, output_buffer_bytes, pixel_width?, pixel_height? }` | `Session` | 支持 | 支持（返回 `created` 预览，不建连/不启动进程） | `kind=ssh`（默认）需 `host_id` 并同步连接打开远程 PTY；`kind=local` 由 daemon 启动本机 PTY shell（`host_id` 必须省略，`shell/args/cwd` 仅本地允许）；本机会话不写 `sessions` 检查点 |
| `session.list` | `{}` | `SessionList` | 不支持 | 忽略 | 活动/重连/失败会话快照 |
| `session.get` | `{id}` | `Session` | 不支持 | 忽略 | 不存在返回 `not_found` |
| `session.read` | `SessionReadParams { id,offset?,max_bytes? }` | `SessionReadResult` | 不支持 | 忽略 | 从环形缓冲按字节 offset 读取并解码；offset 过期返回 `conflict` |
| `session.send` | `{id,data}` | `SessionSendResult` | 不支持 | 支持（校验编码不发送） | 严格编码后写入 PTY；审计只记字节数 |
| `session.resize` | `{id,cols,rows,pixel_width?,pixel_height?}` | `Session` | 支持 | 支持 | SSH 发送 window-change；本机 PTY 调用 ConPTY/PTY resize；返回快照并发布 `session.resized` |
| `session.close` | `{id}` | `Session` | 支持 | 支持（返回当前快照） | 关闭 SSH shell/连接或终止本机 shell 进程、发 `session.status` 并移除活动会话 |
| `exec.start` | `ExecStartParams` | `Operation`（顶层 `operation_id`） | 支持 | 支持（`ExecPreview`） | 主机或会话目标异步执行；支持超时/取消/共享 2 MiB 输出上限 |
| `sftp.put` | `SftpPutParams { host_id?/session_id?, local_path, remote_path, max_bytes?, chunk_size_bytes?, verify?, resume?, overwrite?, rate_limit_bps? }` | `Operation`（顶层 `operation_id`） | 支持 | 支持（`SftpTransferPreview`） | 流式上传；分块、限速、大小上限、校验、断点续传、取消、进度事件 |
| `sftp.get` | `SftpGetParams { host_id?/session_id?, remote_path, local_path, max_bytes?, chunk_size_bytes?, verify?, resume?, overwrite?, rate_limit_bps? }` | `Operation`（顶层 `operation_id`） | 支持 | 支持（`SftpTransferPreview`） | 流式下载；能力同 `sftp.put` |
| `sftp.list` | `SftpListParams { host_id?/session_id?, path?, max_entries?, timeout_ms? }` | `SftpListResult` | 不支持 | 支持（`SftpListPreview`） | 同步目录浏览；目标主机或已连接 SSH 会话；返回规范化路径与结构化 `SftpEntry[]`（名称/类型/大小/权限/mtime/uid/gid）；过滤 `.`/`..`、目录优先排序、上限 1–5000（默认 500）与截断标记；总超时默认 15000ms；成功/dry-run/失败写审计 |
| `settings.list` | `{}` | `SettingsList` | 不支持 | 忽略 | 返回 schema 项、当前值/默认值、敏感标记与描述 |
| `settings.get` | `{key}` | `SettingItem` | 不支持 | 忽略 | 未持久化时返回默认值（`is_default=true`）；未知 key 返回 `not_found` |
| `settings.set` | `{key,value}` | `SettingItem` | 支持 | 支持 | schema/范围校验；拒绝明文秘密字段；敏感项只接受 credential_ref/null；写审计与 `settings.updated` 事件 |
| `audit.list` | `AuditQuery` | `AuditList` | 不支持 | 忽略 | 过滤、分页查询审计；返回前递归脱敏 details |
| `audit.export` | `AuditQuery` | `AuditList`（供 CLI 逐行输出 NDJSON） | 不支持 | 忽略 | 与 `audit.list` 相同的过滤与脱敏；未给 `limit` 时默认 1000 条/页 |
| `network.status` | `{}` | `NetworkStatus` | 不支持 | 忽略 | 实时虚拟局域网快照：服务器地址/角色、`direct_mode`、运行时、本地节点、虚拟网卡/路由、节点、`mesh_group`（本地最近小网提示）、对端路径/指标/中继配额、内嵌节点 `service_proxies` 代理状态、`seq` |
| `network.connect` | `NetworkConnectParams`（可选 `service_proxies`、`selected_node_ids`、`network_group`、`server_url` 与 Admin 证书/私钥/CA 文件路径） | `Operation`（顶层 `operation_id`） | 支持 | 支持（预览含 `requires_enrollment`/`service_proxies`/`selected_node_ids`/`requires_mesh_group`；不 enroll、不消费令牌、不写组） | 异步连接本地内嵌节点；仅显式调用时 enroll/建 TUN；校验 URL/令牌/CA/代理白名单；启用代理时要求 TUN；`selected_node_ids` 非空时必须带 Admin mTLS 文件，先查节点目录再 upsert 成员恰为“本机+所选节点”的小网组（`mesh-<12hex>` 自动命名或 `network_group`）；未选节点不参与；旧模式（不带选择）仅上线等待；Admin 路径/内容不落 DB/审计/事件/日志 |
| `network.disconnect` | `{}` | `NetworkStatus` | 不支持 | 支持（返回当前快照 + `dry_run`） | 停止节点、清理虚拟网卡/路由并清除 `auto_connect` |
| `network.set_direct_mode` | `NetworkDirectModeParams { mode: "auto"\|"relay_only" }` | `NetworkStatus` | 支持 | 支持（返回当前快照 + `dry_run`/`requested_direct_mode`） | 切换并持久化本地 peer 路径策略；`relay_only` 关闭直连并强制中继，`auto` 允许探测/升级直连 |
| `network.test` | `NetworkTestParams`（`coordination_url`、可选 `relay_url`/failover/`ca_file`/`ca_cert_pem`/`network_id`/`timeout_ms` 1000–30000） | `NetworkTestResult` | 不支持 | 支持（仅校验 URL/CA/超时，不访问网络） | 匿名连接协调服务器调用 `server.info`，验证可达性、协议兼容并返回 `network_id`/`network_name`/角色/版本/延迟；支持主备端点轮询，`network_id` 不匹配返回 `validation_failed`；中继地址仅校验语法 |
| `network.node.list` | `NodeListQuery` | `NetworkNodeList` | 不支持 | 忽略 | 本地节点与已知对端（离线时返回持久化快照） |
| `network.server.list` | `{}` | `NetworkServerList { items: NetworkServer[] }` | 不支持 | 忽略（只读） | 返回保存在本机 SQLite 的协调服务器配置（含 `admin_*_file` 本地路径，不含任何证书/私钥/令牌内容）；路径不进审计/事件/日志；禁止进入 `batch`；只读重试安全 |
| `network.server.create` | `NetworkServerCreateParams`（`name`、`coordination_url`、可选 `relay_url`/failover/`ca_file`/`network_id`/`network_name`/`admin_url`/`admin_cert_file`/`admin_key_file`/`admin_ca_file`） | `NetworkServer` | 不支持 | 支持（预览不含 Admin 路径） | 校验名称/URL/端口与管理字段全有或全无（Admin 仅允许 `https://`）；只保存本地文件路径，不读取/保存证书内容；不接受 `batch`/幂等键；审计只记名称、URL、网络与 `admin_configured` |
| `network.server.update` | `NetworkServerUpdateParams`（`id` + 同创建字段） | `NetworkServer` | 不支持 | 支持（预览不含 Admin 路径） | 全量替换可编辑字段，保留 `created_at` 与托管 SSH 隧道元数据；不存在返回 `not_found`；不接受 `batch`/幂等键；审计不记录 Admin 路径/内容 |
| `network.server.delete` | `NetworkServerIdParams { id }` | `NetworkServerDeleteResult { id, deleted }` | 不支持 | 支持（预览） | 删除本地配置并关闭对应托管 SSH 管理隧道，同时仅删除 `<data_dir>/servers/<server_id>/` 目录；不存在返回 `not_found`；不接受 `batch`/幂等键 |
| `network.server.deploy` | `NetworkServerDeployParams { host_id, name, public_host, network_name?, server_binary_path?, remote_data_dir?, port?, relay_port?, force?, wait?, wait_timeout_ms? }` | `Operation`（顶层 `operation_id`） | 支持 | 支持（校验 Linux ELF 平台/架构并返回大小、SHA-256、架构预览，不连 SSH） | 通过已有 SSH 主机上传 Linux `skein-server` 到 `~/.local/bin/skein-server`，校验远端 Linux/架构/二进制 SHA-256，执行 `--json quickstart --background --public-host ...`（启动前端口预检、`/readyz` 按 `X-Skein-Pid` 校验实例），将 CA/Admin 证书与私钥拉回 `<data_dir>/servers/<server_id>/`（Unix 0600），为远端 loopback Admin 建立仅监听 `127.0.0.1` 的 SSH 本地隧道；校验 quickstart 后台 PID 存活并用拉回的 Admin 证书执行一次 `node list` mTLS 校验，全部成功后写入 `network_servers` 并返回 `NetworkServerDeployResult`（含服务器连接参数）；任一步失败关闭隧道、清理 `<data_dir>/servers/<server_id>/` 且不写服务器列表；证书/私钥/令牌内容不入 DB/审计/日志/事件；审计只记主机、名称、公网地址、网络名、端口、二进制大小/架构/哈希；支持异步取消/幂等（结果仅含路径与元数据） |
| `network.server.nodes` | `NetworkServerNodesParams { server_url, admin_cert_file, admin_key_file, admin_ca_file, network_id }` | `NetworkServerNodeList { network_id, items: [{ node_id, node_name, online, virtual_ip? }] }` | 不支持 | 忽略（只读） | 经 Admin mTLS 调用服务端 `admin.node.list`（带 `network_id` 校验）；普通节点证书/错误网络被拒；禁止进入 `batch`；审计仅记网络与数量，不记录 Admin 文件路径或内容 |
| `network.group.create` | `NetworkGroupCreateParams`（Admin 连接 + `network_id`、`name`、`node_ids`、`all_nodes`） | `NetworkGroup` | 不支持 | 支持（仅校验并返回预览，不调用远程写接口） | 经 Admin mTLS 调用 `admin.group.create`；成员必须属于该网络；`all_nodes=true` 为显式全量组且不得同时列成员；名称大小写不敏感唯一；禁止 `batch`/幂等缓存 |
| `network.group.list` | `NetworkGroupListParams`（Admin 连接 + `network_id`） | `NetworkGroupList { items: NetworkGroup[] }` | 不支持 | 忽略（只读） | 经 Admin mTLS 调用 `admin.group.list`；返回组 ID/名称/成员/all_nodes/revision/时间 |
| `network.group.update` | `NetworkGroupUpdateParams`（Admin 连接 + `group_id`、可选 `name`/`node_ids`/`all_nodes`/`expected_revision`） | `NetworkGroup` | 不支持 | 支持（仅预览） | 经 Admin mTLS 调用 `admin.group.update`；乐观锁 revision；成员变化后服务端清理跨组待配对中继并广播 `peer.update`；禁止 `batch`/幂等缓存 |
| `network.group.delete` | `NetworkGroupDeleteParams`（Admin 连接 + `group_id`、可选 `expected_revision`） | `NetworkGroupDeleteResult { group_id, deleted }` | 不支持 | 支持（仅预览） | 经 Admin mTLS 调用 `admin.group.delete`；删除后成员恢复未入组等待；禁止 `batch`/幂等缓存 |
| `network.token.create` | `NetworkTokenCreateParams` | `NetworkTokenCreateResult` | 不支持 | 支持（预览不含 token） | 经 Admin mTLS 端点创建一次性短期令牌；禁止出现在 `batch`；响应含 token，不落库/审计/日志 |
| `network.vip.list` | `{}` | `VirtualIpList` | 不支持 | 忽略 | 当前网络已知节点及其虚拟 IP |
| `node.enroll` | `NodeEnrollParams` | `NodeEnrollResult` | 不支持 | 支持 | 本机一次性入网（不启动数据面）；写入 `network/` 材料（0600） |
| `node.deploy` | `NodeDeployParams`（可选 `ca_cert_pem` 或 `ca_file`、`single_binary`、`service_proxies` 等） | `Operation`（顶层 `operation_id`） | 支持 | 支持（预览含二进制大小、SHA-256 与 `single_binary`；单二进制额外校验 Linux ELF） | 通过已知 SSH 主机 SFTP 部署并启动 Agent；默认上传二进制/配置/CA/令牌文件，`single_binary=true` 时仅支持 Linux 宿主/Linux Agent → Linux 目标：请求校验 ELF 文件头、连接后校验远端 `uname -s=Linux`，只上传二进制并通过 SSH stdin 传令牌执行 `run --token-stdin ... --background`，`files_only` 时 `started=false`（仅上传）；异步、可取消、审计无令牌 |
| `node.install_command` | `NodeInstallCommandParams`（含可选 `service_proxies`） | `NodeInstallCommandResult` | 不支持 | 支持 | 生成正规 Agent 安装命令/服务单元/卸载命令（Linux/Windows 模板）；白名单写入生成配置 |
| `node.agent.export` | `NodeAgentExportParams`（令牌、端点、可选 CA/`agent_binary_path`/`platform`/`output_dir`/`service_proxies`） | `NodeAgentExportResult` | 不支持 | 支持（预览含目标路径/大小/SHA-256，不含令牌与命令） | 导出单个 `skein-agent`/`skein-agent.exe` 到指定绝对目录或默认下载目录并返回含一次性令牌的 `start_command`；不生成 zip/config/script；可选 `platform`（`linux`/`windows`）指定目标平台查找顺序（显式路径/环境变量 → 可执行文件同目录、`linux/`、`bin/`、`resources/` → `PATH`），但返回的 `platform`、默认数据目录、日志/停止提示与 `file_name` 始终按实际二进制文件头判定（ELF/PE）；Wintun 内嵌校验仅对 Windows 二进制执行（缺失则 `validation_failed`，不得产出无用单文件）；响应含令牌，**不接受幂等键、禁止进入 batch**，不写 DB/审计/日志/事件；单文件后台运行与日志/停止提示随结果返回 |
| `node.revoke` | `NodeRevokeParams` | `NodeRevokeResult` | 支持 | 支持 | 经 Admin mTLS 吊销节点；吊销后拒绝续期/新连接并通知在线节点 |
| `service.list` | `{}` | `ServiceList` | 不支持 | 忽略 | 列出服务定义（按名称、ID 排序） |
| `service.get` | `ServiceIdParams { id }` | `ServiceSpec` | 不支持 | 忽略 | 不存在返回 `not_found` |
| `service.create` | `ServiceCreate`（含可选 `target_binding`，默认 `virtual_ip`） | `ServiceSpec` | 支持 | 支持（预览含生成 ID 与 revision） | 校验网络/节点/VIP/目标策略与 `loopback_proxy.loopback_port`；名称在 network 内唯一；策略拒绝返回 `permission_denied` |
| `service.update` | `ServiceUpdate { id, expected_revision, patch }` | `ServiceSpec` | 支持 | 支持 | PATCH 语义；乐观锁 revision；已有 forward 保留目标快照 |
| `service.delete` | `ServiceDeleteParams { id, expected_revision? }` | `DeleteResult` | 支持 | 支持 | 仍被 forward 引用时返回 `conflict`（`details.reason=service_in_use`、`details.references`） |
| `forward.list` | `{}` | `ForwardList` | 不支持 | 忽略 | 返回带实时 `stats`/`peer_path` 的 `ForwardView` 列表 |
| `forward.get` | `ForwardIdParams { id }` | `ForwardView` | 不支持 | 忽略 | 不存在返回 `not_found` |
| `forward.create` | `ForwardCreate` | `ForwardView` | 支持 | 支持 | 持久化停止态转发并复制 service 的 `target_binding` 快照；默认 `127.0.0.1`；检查名称/端口配置冲突与 OS 端口占用；非回环绑定需 `allow_non_loopback=true` |
| `forward.update` | `ForwardUpdate { id, expected_revision, patch }` | `ForwardView` | 支持 | 支持 | 运行中更新会原子重启监听，失败回滚旧监听；目标/限制变化均会重建数据面 |
| `forward.delete` | `ForwardDeleteParams { id, expected_revision? }` | `DeleteResult` | 支持 | 支持 | 停止监听并删除持久配置 |
| `forward.start` | `ForwardIdParams { id }` | `ForwardView` | 支持 | 支持 | 要求网络/虚拟网卡/目标节点 TUN 能力/路径就绪；`loopback_proxy` 还要求目标节点声明 `service-proxy` 能力；绑定本地端口并进入 `active`；不推进 revision |
| `forward.stop` | `ForwardIdParams { id }` | `ForwardView` | 支持 | 支持 | 停止并释放本地端口，置 `enabled=false`、`status=stopped`；不推进 revision |
| `forward.status` | `ForwardStatusParams { id? }` | `ForwardStatusSnapshot { id?, items, seq, updated_at }` | 不支持 | 忽略 | 全量或单条转发状态/统计/路径快照，`seq` 对齐事件日志 |
| `forward.traffic.history` | `ForwardTrafficHistoryParams { forward_id?, since?, until?, limit? }` | `ForwardTrafficHistory { forward_id?, items: ForwardTrafficSample[], retention, truncated }` | 不支持 | 忽略 | 查询持久化的周期流量样本（默认最近 200 条、最大 5000，按时间升序返回）；`since`/`until` 为 RFC3339 闭区间；`limit` 越界或 `since > until` 返回 `validation_failed`；历史在转发删除后仍按保留策略保留 |

**GUI 接入（Tauri `bridge_rpc`）**：桌面壳通过通用 Tauri 命令 `bridge_rpc` 转发上述 daemon RPC，并在 `daemonApi` 中暴露 `network.server.list/create/update/delete/deploy`、`network.server.nodes`、`network.group.list/create/update/delete`、`network.connect`、`network.disconnect` 等封装。虚拟局域网页进入即显示服务器列表与「添加服务器」/「从 SSH 主机一键部署」；服务器行「连接」只调用 `network.test`、`network.server.nodes` 与 `network.group.list`（读取节点目录），**不会自动调用 `network.connect`、不 enroll、不创建 TUN、不分配本机 IP**；只有用户确认组建小网或右键在线节点「尝试开启 P2P」时才发送带 `selected_node_ids`/`network_group` 及 Admin 文件的 `network.connect`。SSH 管理的主机列表/详情通过 `network.token.create` → `node.agent.export`（`platform=linux`）→ `node.deploy`（`single_binary=true`）一键部署节点并传入全部引导参数，用户无需手工填写服务器地址；Windows 打包默认携带 `linux/skein-agent`、`linux/skein-server` 资源，GUI 自动定位随包 Linux 二进制，缺失时明确报错并允许在高级选项手填路径；节点部署结果显示的「连接参数」只含节点名、`node_id`、虚拟 IP、在线状态、P2P 路径与本机访问地址，协调/中继地址仅置于折叠的「部署详情与引导参数」。`network.server.deploy` 仅在 quickstart 端口预检/PID 身份与存活校验、隧道后 Admin `node list` 实测全部通过后才保存服务器列表，失败关闭隧道、清理 `<data_dir>/servers/<server_id>/` 且不写入；删除服务器同步关闭隧道并仅清理对应目录；其返回的服务器连接参数（协调/中继、network_id、CA/Admin 文件路径、SSH 隧道 Admin URL）用于新建条目并可立即连接。Admin 证书/私钥/CA 的**文件路径**仅随用户显式保存的 `network_servers` 配置存入本机 SQLite，**内容**永不进入 DB；路径不写入 localStorage、事件、审计或日志；单次 `network.server.nodes`/`network.group.*`/`network.connect` 的 Admin 路径不落库。`network.server.list`、`network.server.nodes` 与 `network.group.list` 是只读重试安全方法；`network.server.create/update/delete/deploy`、`network.connect` 与 `network.group.create/update/delete` 不是。

### 6.1 错误码

| 错误码 | 含义 | 可重试（默认） | CLI 退出码 |
| --- | --- | --- | --- |
| `invalid_request` | JSON/参数结构/方法不支持该选项 | 否 | 2 |
| `method_not_found` | 未知 RPC 方法 | 否 | 2 |
| `validation_failed` | 字段校验失败 | 否 | 2 |
| `unauthorized` | 未授权（预留） | 否 | 4 |
| `auth_failed` | IPC 令牌/证明/UID 校验失败，或 SSH 认证失败 | 否 | 4 |
| `permission_denied` | 代理/跳板/远程 SFTP 权限拒绝，本地 bind 权限不足，或转发目标策略拒绝（`details.reason=target_*`） | 否 | 4 |
| `host_key_unknown` | `strict` 策略下主机密钥不在 known_hosts/无 pin，或使用了尚未支持的 SSH 主机证书 | 否 | 4 |
| `host_key_mismatch` | 主机密钥与 known_hosts/pin 冲突 | 否 | 4 |
| `integrity_mismatch` | SFTP 传输后大小或 SHA-256 校验不一致 | 否 | 5 |
| `protocol_unsupported` | 帧版本/握手版本/认证方案不兼容 | 否 | 10 |
| `not_found` | 资源或操作不存在 | 否 | 3 |
| `conflict` | 版本冲突/单实例冲突/名称冲突/服务被引用/本机转发端口冲突（`details.reason=local_port_conflict\|local_port_in_use\|service_name_conflict\|service_in_use\|forward_name_conflict`） | 否 | 5 |
| `idempotency_conflict` | 幂等键被不同请求复用 | 否 | 5 |
| `credential_not_found` | 凭据引用不存在 | 否 | 3 |
| `operation_not_cancellable` | 操作已处于不可取消终态 | 否 | 5 |
| `timeout` | 请求或等待超时 | 是 | 7 |
| `cancelled` | 操作被取消 | 否 | 8 |
| `rate_limited` | 限流：IPC 在途上限、协调/中继连接限流、中继配额/并发/时长；`details` 可含 `retry_after_ms` | 是 | 9 |
| `unavailable` | daemon 未运行、连接断开、临时 I/O 错误，或转发启动时网络/虚拟网卡/对端路径未就绪（`details.reason=network_not_connected\|virtual_interface_unavailable\|target_peer_offline\|target_tun_unavailable\|target_service_proxy_unavailable\|peer_path_connecting` 等） | 是 | 6 |
| `internal` | 内部错误（数据库、序列化等） | 否 | 1 |

## 7. 限制与关闭语义

- 单个 IPC 帧上限 16 MiB；单请求 JSON 解析失败或超限会返回错误并关闭连接（帧边界已不可信）。
- 大输出/大文件不突破单帧限制：`exec` 捕获的 stdout+stderr 合计上限最大 2 MiB；`session.read` 单次最多 1 MiB；`session.output` 事件按 16 KiB 原始块合并限流；`session.send` 编码后输入上限 1 MiB；SFTP 按 4 KiB–4 MiB 分块流式读写，不把文件内容放入单个 IPC 帧。
- `event.replay` 每页最多 5000 条；`audit.list/export` 每页最多 5000 条；`batch.execute` 最多 100 项；每连接最多 32 个在途请求，满额时排队等待最多 10 秒后返回 `rate_limited`（不关闭连接）。
- `network.connect`、`node.deploy` 与 `network.server.deploy` 以 operation 形式运行，不占用长请求；`network.token.create`、`network.server.list/create/update/delete/deploy`、`network.server.nodes`、`network.group.create/update/delete`、`node.agent.export`、`credential.import`、`event.subscribe/unsubscribe` 与嵌套 `batch.execute` 被 `batch.execute` 拒绝（前者携带秘密、本地路径或可变更远程/服务器状态，后者为连接级或嵌套方法）。`node.agent.export`、`network.token.create`、`network.server.create/update/delete` 与 `network.group.*` 不接受 `idempotency_key`；`network.server.deploy` 支持幂等缓存，但缓存仅保存异步 `Operation`（结果为服务器元数据与文件路径，不含证书/私钥/令牌内容）。
- 本地转发监听仅在 daemon 进程内持有；单条转发并发上限 1–4096（UDP 为客户端会话数），空闲超时 1 秒–24 小时，建连超时 10 秒；daemon 退出/端口释放由内核回收套接字。转发数据面不承载 IPC 帧，不受 16 MiB JSON 限制。
- 普通请求服务端硬超时 150 秒；`operation.wait` 按等待超时 + 10 秒宽限；出站响应/事件队列上限 256，满时背压等待。
- 客户端发送 `Goodbye` 或关闭连接后，服务端中止该连接的在途请求任务并清理事件订阅。
- daemon 收到 SIGINT/SIGTERM：停止接受新连接，通知连接任务退出，最多等待 1 秒优雅排空，然后中止剩余任务、关闭监听、删除 Socket、释放单实例锁。
- 客户端断开期间产生的事件不会推送到旧连接；重连后可调用 `event.replay` 按 `after_seq` 补齐保留窗口内事件，缺口时按 `resync_required` 回退资源快照。

## 8. 安全注意事项

- 不要把 `skein.db`、`ipc.token` 或 Socket 放在其他用户可读写的位置；Unix 上目录 `0700`、Socket 与令牌 `0600`；Windows 上命名管道与令牌使用显式仅当前用户 DACL，命名管道启用 `PIPE_REJECT_REMOTE_CLIENTS`。
- 不要通过环境变量传递明文秘密；`SKEIN_DATA_DIR`/`SKEIN_IPC_ENDPOINT` 只包含路径/端点。
- `credential_ref` 之外的秘密字段会被 `deny_unknown_fields` 拒绝；不要为了绕过模型而在 `params` 中塞入额外字段。
- `host.import` 的导出行同样使用 `deny_unknown_fields`；包含 `password`/`private_key` 等未知字段的导入文档直接拒绝。代理 URL 中不得带明文密码（`user:pass@`），只允许用户名 + `proxy_credential_ref`。
- `settings.set` 拒绝任意敏感字段名（`password`/`secret`/`token`/`private_key`/`passphrase` 等）；敏感设置（如 `proxy.default_credential_ref`）只能存储 `credential_ref` 或 `null`。`settings.updated` 事件与审计只含该引用，不含秘密。
- `credential.import` 与迁移包口令是仅有的秘密/口令单向入口：秘密仅在请求内单向传给 daemon 保险库，响应只含元数据或密文包；不得记录、回显、写入审计详情或事件。`batch.execute` 明确拒绝 `credential.import`、`credential.export`、`credential.import_bundle`。
- 网络注册令牌、Admin 私钥与 `credential.import` 同级敏感：`network.token.create` 响应包含一次性令牌但不落库、不写审计/日志且禁止进入 batch；`node.agent.export` 仅在一次性响应的 `start_command` 中携带令牌，不落库/审计/日志/事件、不缓存幂等结果且禁止进入 batch；`network.connect`/`node.enroll`/`node.deploy` 的审计与幂等缓存不保存令牌明文；`network.connect`/`network.server.nodes`/`network.group.*` 的审计、事件、DB 与日志不保存 Admin 私钥/口令内容，也不记录 `admin_*_file` 路径。`network.server.create/update` 仅将用户显式填写的 `admin_*_file` **路径**保存到本机 `network_servers` 表（不保存内容）；`network.server.deploy` 拉回的 CA/Admin 证书/私钥内容仅以 0600 文件保存在 `<data_dir>/servers/<server_id>/`（Unix），DB/审计/事件/日志只出现路径或元数据，绝不出现文件内容；`network.server.deploy` 的 SSH 管理隧道只绑定 `127.0.0.1`，远端 Admin 仍仅监听远端回环。`node.deploy --single-binary` 通过 SSH stdin 传令牌而非远端命令行或文件；节点私钥只以 0600 存于 `<data_dir>/network/node.key`。
- 终端输入（`session.send`）与输出（`session.read`/`session.output`）不进入审计详情；`session.output` 为 ephemeral 事件，不持久化到 SQLite。运维日志只记录 session_id、字节数、offset、seq 与错误码。
- `audit.list`/`audit.export` 返回的 `details` 在存储层递归脱敏（敏感字段、PEM、URI 密码、`key=value` 敏感片段），且 `skein diagnose` 与内存日志同样经过脱敏；`sftp.progress` 与 `operation.*` 不包含文件内容或凭据。
- 本地 IPC 仅用于本机同用户进程；远程管理能力只能通过节点/服务器协议或 SSH 连接提供。
- 发现令牌权限异常时不要自动放宽，应修复权限或重新初始化数据目录。
