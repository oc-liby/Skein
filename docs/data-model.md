# 数据模型、SQLite schema 与事务

## 1. 存储概览

- 引擎：SQLite（`rusqlite`，bundled 编译，不依赖系统 SQLite 版本）。
- 数据库文件：`<data_dir>/skein.db`（Unix 权限 `0600`，目录 `0700`）。
- 连接配置：

```sql
PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA temp_store = MEMORY;
-- busy_timeout = 5000 ms（驱动层设置）
```

- 并发模型：daemon 内单连接由 `Mutex` 保护；写事务使用 `BEGIN IMMEDIATE` 串行化。桌面单用户场景优先保证一致性与可预测性，而不是多写并发吞吐。
- schema 当前版本：**12**（`PRAGMA user_version = 12`）。迁移 `0002_ssh_core.sql` 增加 SSH/重连配置，`0003_control_plane.sql` 增加代理/跳板列与运维查询索引，`0004_network.sql` 增加 M3 的 `network_configs`，`0005_forward.sql` 增加 M4 的 `services`/`forwards`，`0006_network_failover.sql` 为 `network_configs` 增加多实例故障切换端点列，`0007_sessions.sql` 增加 M6 的崩溃恢复会话检查点表 `sessions`，`0008_service_target_binding.sql` 为 `services`/`forwards` 增加 `target_binding_json`（默认 `{"mode":"virtual_ip"}`），`0009_network_service_proxies.sql` 为 `network_configs` 增加内嵌节点代理白名单 `service_proxies_json`（默认 `[]`），`0010_forward_traffic.sql` 增加 `forward_traffic_samples`，`0011_network_mesh_groups.sql` 新增本地 `network_mesh_groups` 表，`0012_network_servers.sql` 新增本地 `network_servers` 表（含托管 SSH Admin 隧道元数据）；均只新增表/列/索引（或删除时级联），不修改旧列语义。

## 2. 迁移机制

- 迁移文件位于 `crates/skein-store/migrations/`，通过 `include_str!` 编译进二进制，不依赖安装目录中的外部 SQL。
- `schema_migrations` 表：

```sql
CREATE TABLE schema_migrations (
    version INTEGER PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    checksum TEXT NOT NULL,
    applied_at TEXT NOT NULL
);
```

- 每个迁移包含 `version`、`name`、`sql`；执行前计算 SQL 文本的 SHA-256 并写入 `checksum`。
- 启动迁移流程：
  1. 按顺序检查已应用迁移的名称与校验和；任何不一致立即拒绝启动（防止旧二进制打开被修改的 schema）。
  2. 对未应用迁移：在事务中执行 SQL、写入 `schema_migrations`、更新 `PRAGMA user_version`、提交。
  3. 校验最终版本等于编译期 `CURRENT_SCHEMA_VERSION`。
- 迁移规则：已发布迁移**只增不改**；破坏性变更必须新建版本并在文档/发布说明中给出备份与回滚指引。
- 迁移 SQL 保持原文以兼容旧库：产品由 Vela 更名为 Skein 时，已发布迁移保留 `f5c12dc` 的原始字节（含 `-- Vela schema vN` 注释）与 LF 行尾，不随产品名调整；校验同时兼容旧 Windows 构建的 CRLF 行尾校验和，但历史迁移文件本身不得修改。

## 3. 当前 schema（v12）

### 3.1 `groups`

```sql
CREATE TABLE groups (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    description TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

- `id` 为 `grp_<uuidv7>`。
- 分组名不区分 ASCII 大小写唯一，重名映射为 `conflict`。
- `revision` 用于乐观锁；每次更新 +1。

### 3.2 `hosts`

```sql
CREATE TABLE hosts (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    hostname TEXT NOT NULL,
    port INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    username TEXT NOT NULL,
    description TEXT,
    group_id TEXT REFERENCES groups(id) ON DELETE SET NULL,
    credential_ref TEXT,
    network_node_id TEXT,
    connect_timeout_ms INTEGER NOT NULL DEFAULT 10000
        CHECK (connect_timeout_ms BETWEEN 500 AND 120000),
    keepalive_interval_s INTEGER NOT NULL DEFAULT 30
        CHECK (keepalive_interval_s = 0 OR keepalive_interval_s BETWEEN 5 AND 3600),
    keepalive_max_misses INTEGER NOT NULL DEFAULT 3
        CHECK (keepalive_max_misses BETWEEN 1 AND 20),
    encoding TEXT NOT NULL DEFAULT 'utf-8',
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

- 索引：`name COLLATE NOCASE`、`hostname COLLATE NOCASE`、`group_id`、`updated_at`。
- 删除分组时 `group_id` 自动置 NULL（`ON DELETE SET NULL`）。
- 主机配置**没有**密码/私钥/口令列；只有 `credential_ref` 与可选 `network_node_id`（用于未来虚拟局域网节点目标）。
- `revision` 乐观锁：更新条件 `WHERE id=? AND revision=?`；0 行时区分 `not_found` 与 `conflict`，冲突 details 含 `expected_revision` 与 `current_revision`。
- v2（`0002_ssh_core.sql`）为主机新增：

```sql
host_key_policy TEXT NOT NULL DEFAULT 'accept_new'
    CHECK (host_key_policy IN ('strict', 'accept_new', 'insecure'));
known_hosts_path TEXT;
host_key_pin TEXT;
ssh_preferences_json TEXT NOT NULL DEFAULT '{}';
reconnect_enabled INTEGER NOT NULL DEFAULT 1;
reconnect_max_attempts INTEGER NOT NULL DEFAULT 5;       -- 1..100
reconnect_initial_delay_ms INTEGER NOT NULL DEFAULT 500;  -- 50..60000
reconnect_max_delay_ms INTEGER NOT NULL DEFAULT 30000;    -- 50..300000
```

- `ssh_preferences_json` 保存 `SshAlgorithmPreferences`（`kex/ciphers/macs/host_key_algorithms`），空列表表示安全默认；不保存任何秘密。
- 主机索引新增 `idx_hosts_credential_ref`（部分索引）与 `idx_credentials_kind`。
- v3（`0003_control_plane.sql`）为主机新增：

```sql
ALTER TABLE hosts ADD COLUMN proxy_url TEXT;
ALTER TABLE hosts ADD COLUMN proxy_credential_ref TEXT;
ALTER TABLE hosts ADD COLUMN jump_host_ids_json TEXT NOT NULL DEFAULT '[]';
CREATE INDEX idx_hosts_proxy_credential_ref ON hosts(proxy_credential_ref)
    WHERE proxy_credential_ref IS NOT NULL;
```

- `proxy_url` 只保存代理 URL（`socks5://[user@]host:port` 或 `http://[user@]host:port`），禁止明文密码；`proxy_credential_ref` 指向保险库中的 `proxy_password` 凭据。
- `jump_host_ids_json` 保存有序 `HostId` JSON 数组；跳板引用由服务层校验存在性、自引用与环，数据库不设外键。删除仍被其他主机 `jump_host_ids_json` 引用的主机返回 `conflict`（`json_each` 查询）。
- 导入/导出为版本化 `skein.hosts` JSON 文档，不新增表；`host.import` 在单个 `BEGIN IMMEDIATE` 事务内完成分组/主机写入、标签替换、事件与审计，详见 §4.4。

### 3.3 `host_tags`

```sql
CREATE TABLE host_tags (
    host_id TEXT NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    tag TEXT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (host_id, tag)
);
CREATE INDEX idx_host_tags_tag ON host_tags(tag COLLATE NOCASE);
```

- 标签随主机创建/更新整体替换（delete + insert），`position` 保持用户输入顺序。
- 唯一键按大小写敏感存储，但领域层在规范化时按大小写不敏感去重，保留首次出现的拼写。
- 标签过滤使用 `tag = ? COLLATE NOCASE`；搜索使用转义后的 `LIKE ... ESCAPE '\'`。

### 3.4 `credentials`（元数据，M2 阶段二已启用）

```sql
CREATE TABLE credentials (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    label TEXT NOT NULL,
    fingerprint TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

- 仅元数据；秘密由 `skein-daemon::vault` 使用 OS Keychain 优先 + 0600 主密钥信封加密文件保存（详见 `credential-model.md`）。
- 删除前查询 `hosts.credential_ref` 引用；仍被引用返回 `conflict`，不提供级联删除。
- 保险库密文位于 `<data_dir>/vault/credentials.json`（0600，JSON 信封），不属于 SQLite 备份范围；备份/迁移时必须单独保护。

### 3.5 `operations`

```sql
CREATE TABLE operations (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL CHECK (
        status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')
    ),
    resource_id TEXT,
    progress REAL,
    message TEXT,
    result_json TEXT,
    error_json TEXT,
    request_id TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT
);
CREATE INDEX idx_operations_status ON operations(status);
CREATE INDEX idx_operations_created_at ON operations(created_at);
```

- 状态机：

```text
queued ──► running ──► succeeded
   │          ├──────► failed
   │          └──────► cancelled
   └──────────► cancelled
         （进程异常退出后启动恢复：queued/running → interrupted）
```

- 启动恢复：daemon 打开数据库后执行 `mark_interrupted_operations()`，将上轮遗留的 `queued`/`running` 标记为 `interrupted` 并补 `finished_at`；客户端不会看到永远挂起的旧操作。
- `result_json` 与 `error_json` 互为补充：`host.test_connection` 探测完成即 `succeeded`，可达性在 `result_json.reachable`；`failed` 保留给内部/引擎级失败。
- `exec` 操作：终态 `succeeded` 时 `result_json` 为 `ExecResult`（stdout/stderr 合计上限默认 1 MiB、最大 2 MiB；超限标记 `truncated`）；超时/认证/连接失败为 `failed`，取消为 `cancelled`。命令正文不写入 `operations`、`event_log` 或审计，仅 stdout/stderr 作为结果返回。
- `sftp.put`/`sftp.get` 操作：进度写入 `operations.progress`，终态 `result_json` 为 `SftpTransferResult`（字节数、续传量、SHA-256、校验模式、分块大小与耗时）；传输内容不写入 `operations`、`event_log` 或审计。daemon 重启时未完成的传输与 exec 一样标记为 `interrupted`。
- 列出操作按 `created_at DESC, id DESC`，支持按状态过滤与分页（limit 1–200）。

### 3.6 `idempotency_records`

```sql
CREATE TABLE idempotency_records (
    key TEXT PRIMARY KEY NOT NULL,
    method TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    response_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
CREATE INDEX idx_idempotency_expires_at ON idempotency_records(expires_at);
```

- `key` 全局唯一；`method` + `request_hash` 必须与当前请求一致，否则返回 `idempotency_conflict`。
- TTL 24 小时；访问到过期记录时在同一连接/事务内删除后继续执行新请求。
- `request_hash = SHA-256(method || 0x00 || canonical_json(params))`；规范化递归排序对象键、保持数组顺序，不包含 `request_id`、`dry_run`、`idempotency_key` 与传输字段。
- 读方法携带幂等键在分发层直接拒绝（`invalid_request`）。

### 3.7 `event_log`

```sql
CREATE TABLE event_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    ts TEXT NOT NULL,
    topic TEXT NOT NULL,
    resource_id TEXT,
    request_id TEXT,
    payload_json TEXT NOT NULL
);
CREATE INDEX idx_event_log_topic_seq ON event_log(topic, seq);
CREATE INDEX idx_event_log_ts ON event_log(ts);
```

- `seq` 为 `AUTOINCREMENT` 单调递增，是 GUI/CLI 事件排序与 `event.replay` 游标重放的基础；保留策略只删旧行，不重置序列。
- 当前持久事件主题：`host.created/updated/deleted`、`host.imported`、`group.created/updated/deleted`、`operation.queued/updated/completed/failed/cancelled`、`network.node.state`、`network.path.changed`、`service.created/updated/deleted`、`service.proxy.state`、`forward.created/updated/deleted/state`、`session.status`、`session.resized`、`settings.updated`。
- `network.node.state` 与 `network.path.changed` 的 payload 分别为 `NodeStateEvent` 与 `PathChangeEvent`；`NetworkStatus.seq` 取当前 `event_log` 最大序号，供快照与事件衔接。
- `forward.state` payload 为 `ForwardStateEvent`；`ForwardStatusSnapshot.seq` 取当前 `event_log` 最大序号，与网络快照采用同一套“快照 + 游标”语义。
- `session.output`、`sftp.progress` 与 `forward.traffic` 为 **ephemeral** 事件，不写入 `event_log`；其 `EventEnvelope.seq` 使用 daemon 本地高半区（`>= 2^63`）计数。`session.output` payload 内每会话 `seq`/`offset` 提供有序性；`sftp.progress` 用 `operation_id` 关联异步操作；`forward.traffic` 携带 `forward_id`、当前 `path` 与 `ForwardStats`，约每秒按变化推送。
- 事件 payload 是资源或操作的 JSON 快照/摘要，不包含秘密。
- 保留策略由 `settings` 控制：`events.retention_max_rows`（默认 10000）与 `events.retention_max_age_hours`（默认 168，0 表示不按时间清理）。daemon 启动、设置变更、`event.replay` 前以及 60 秒维护任务会清理旧事件。
- `event.replay` 的缺口判定依赖当前最小/最大 `seq`：游标早于保留窗口或领先于最大 `seq` 时返回 `resync_required=true`；语义与快照回退见 `event-replay.md`。

### 3.8 `audit_log`

```sql
CREATE TABLE audit_log (
    id TEXT PRIMARY KEY NOT NULL,
    ts TEXT NOT NULL,
    request_id TEXT,
    actor TEXT NOT NULL,
    method TEXT NOT NULL,
    resource_type TEXT,
    resource_id TEXT,
    outcome TEXT NOT NULL,
    error_code TEXT,
    idempotency_key TEXT,
    details_json TEXT
);
CREATE INDEX idx_audit_log_ts ON audit_log(ts);
CREATE INDEX idx_audit_log_request ON audit_log(request_id);
CREATE INDEX idx_audit_log_method ON audit_log(method);
CREATE INDEX idx_audit_log_outcome ON audit_log(outcome);
CREATE INDEX idx_audit_log_resource ON audit_log(resource_type, resource_id);
```

- `outcome`：`success`、`failure`、`replayed`、`dry_run`。
- `actor`：握手协商的客户端名称（如 `skein-cli/0.1.0`、`skein-gui/0.1.0`）；daemon 日志同时记录连接 ID 与对端标识。
- 不记录请求 `params`、秘密、令牌或完整错误消息；失败详情仅含 `retryable`，避免敏感数据进入审计。
- `audit.list`/`audit.export` 返回前在存储层对 `details_json` 做递归脱敏：敏感字段名替换为 `[REDACTED]`，并清洗 PEM 私钥、URI 密码与敏感 `key=value` 片段。
- 写入时机：
  - 成功写操作：与业务变更在**同一事务**中写入（主机/分组 CRUD）。
  - 幂等重放、dry-run：分发层在返回前记录 `replayed`/`dry_run`（最佳努力；审计写入失败记录 warning，不影响已经提交的业务结果）。
  - 失败：分发层记录 `failure` 与 `error_code`（不含参数）；事务失败时业务回滚，失败审计独立写入。
  - 操作启动/取消：分发层记录 `operation` 资源审计；操作状态变化另有事件日志。
  - 导入：`host.import` 在业务事务中写入一条成功审计；分组/主机写入及 `host.imported` 汇总事件同事务提交。
  - 设置：`settings.set` 在业务事务中写入成功审计与 `settings.updated` 事件；dry-run/重放/失败由分发层补记。
- 审计查询支持 method/resource/outcome/actor/request_id/since/until 过滤与分页；导出 NDJSON 时 CLI 固定 `until` 快照边界并分页读取。
- 保留策略 `audit.retention_max_rows`（默认 50000）在设置变更与 60 秒维护任务中按最旧记录清理。

### 3.9 `settings`

```sql
CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

- 当前已启用 `settings.get/set/list`；未持久化的键返回 schema 默认值且 `is_default=true`。存储前经 `skein-core::settings::validate_setting_value` 校验类型、范围与敏感规则；任意敏感字段名（`password`/`secret`/`token`/`private_key`/`passphrase` 等）直接拒绝。
- 当前 schema 键：

| 键 | 默认 | 约束 | 作用 |
| --- | --- | --- | --- |
| `transfer.max_file_bytes` | `536870912` | 1–68719476736 | SFTP 默认大小上限 |
| `transfer.chunk_size_bytes` | `32768` | 4096–4194304 | SFTP 默认分块大小 |
| `transfer.verify_mode` | `"size"` | `"size"`/`"sha256"` | SFTP 默认校验模式 |
| `events.retention_max_rows` | `10000` | 100–10000000 | 持久事件最大行数 |
| `events.retention_max_age_hours` | `168` | 0–87600 | 事件最大保留时长（0=不按时间） |
| `audit.retention_max_rows` | `50000` | 100–10000000 | 审计最大行数 |
| `forward.traffic_retention_max_rows` | `50000` | 100–10000000 | 转发流量历史最大行数 |
| `forward.traffic_retention_max_age_hours` | `168` | 0–87600 | 转发流量历史最大保留时长（0=不按时间） |
| `forward.traffic_sample_interval_s` | `10` | 1–3600 | 转发流量样本最小落库间隔（秒） |
| `diagnostics.log_tail_lines` | `200` | 10–5000 | 诊断日志摘要条数 |
| `proxy.default_credential_ref` | `null` | 敏感：`null` 或 `proxy_password` credential_ref | 未显式配置代理密码时的默认引用 |

- 每次成功写入生成 `settings.updated` 持久事件（payload 含 `key`、`value`、`previous_value`、`item`），并在同一事务写入审计与幂等记录；`proxy.default_credential_ref` 只保存引用，不保存密码。

### 3.10 `network_configs`（M3 新增）

```sql
CREATE TABLE network_configs (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    network_id TEXT NOT NULL,
    node_name TEXT NOT NULL,
    coordination_url TEXT NOT NULL,
    relay_url TEXT,
    failover_coordination_urls_json TEXT NOT NULL DEFAULT '[]',
    failover_relay_urls_json TEXT NOT NULL DEFAULT '[]',
    ca_file TEXT,
    ca_cert_pem TEXT,
    interface_name TEXT,
    listen_port INTEGER,
    direct_mode TEXT NOT NULL,
    enable_tun INTEGER NOT NULL,
    auto_connect INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    service_proxies_json TEXT NOT NULL DEFAULT '[]'
);
```

- 单行表（`id = 1`）保存本地 daemon 的当前虚拟局域网连接配置；`network.connect` 成功准备后写入，`network.disconnect` 清除 `auto_connect`。
- 迁移 v6 新增 `failover_coordination_urls_json` / `failover_relay_urls_json`，保存用户显式配置的多实例/多区域备用端点（字符串数组 JSON）；不接受凭据或令牌。
- 迁移 v9 新增 `service_proxies_json`，保存 daemon 内嵌节点的显式 `LoopbackServiceProxy[]` 白名单；`auto_connect` 恢复连接时一并传回 Agent 运行时，启用项要求 TUN。`NetworkStatus.service_proxies` 是运行时快照，不从此表伪造。
- **不保存**注册令牌、节点私钥、密码或中继票据；`relay_url` 可为空（用户可仅配置协调服务器）。`ca_cert_pem` 仅在用户显式提供 PEM 时保存，对应 CA 文件内容也写入 `<data_dir>/network/ca.crt`。
- 节点身份与注册结果保存在文件系统：`<data_dir>/network/{node.key,node.crt,ca.crt,enrolled.json,node.lock}`（目录 `0700`，私钥/证书/状态 `0600`）；`enrolled.json` 只含 `node_id`、网络与 VIP、证书到期时间，不含令牌。
- 自部署 `skein-server` 的节点/租户/VIP/令牌哈希/审计位于服务器自己的 SQLite（默认 `<server_data_dir>/server.db`），与本地 daemon 的 `skein.db` 及本机节点私钥完全分离；实例目录、节点在场、待配对中继、中继负载与月度配额/用量属于 `WeakState`，在 `sqlite` 后端落同一 `server.db`，在 `redis`/`etcd` 后端存于外部共享存储。服务器表见 §3.13。

`network.set_direct_mode` 更新 `network_configs.direct_mode`；运行中节点的 `NetworkStatus.direct_mode` 取自内存 watch 值并同步落库，重启后保持。

### 3.10.1 `network_mesh_groups`（v11 新增）

```sql
CREATE TABLE network_mesh_groups (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    network_id TEXT NOT NULL,
    group_id TEXT NOT NULL,
    group_name TEXT NOT NULL,
    node_ids_json TEXT NOT NULL DEFAULT '[]',
    all_nodes INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);
```

- 单行表（`id = 1`）只记录本机最近一次通过 `network.connect` 选择的小网组名、成员与 `all_nodes` 标志，用于 `NetworkStatus.mesh_group` 展示与 `auto_connect` 恢复时的本地提示；服务端 `network_groups` 仍是成员关系的权威来源。
- 本表**不保存** Admin 证书/私钥、口令、私钥口令或注册令牌；Admin TLS 内容只在单次 RPC 调用期间从调用方提供的文件路径读取，不写入数据库、审计、事件或日志。用户显式保存的服务器配置仅在 `network_servers` 表中保存 `admin_*_file` 本地路径（仍不保存文件内容）。
- `0011` 迁移由 `skein-store` 固定 SHA-256 校验；`0001`–`0010` 保持已发布字节不变。

### 3.10.2 `network_servers`（v12 新增）

```sql
CREATE TABLE network_servers (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    coordination_url TEXT NOT NULL,
    relay_url TEXT,
    failover_coordination_urls_json TEXT NOT NULL DEFAULT '[]',
    failover_relay_urls_json TEXT NOT NULL DEFAULT '[]',
    ca_file TEXT,
    network_id TEXT,
    network_name TEXT,
    admin_url TEXT,
    admin_cert_file TEXT,
    admin_key_file TEXT,
    admin_ca_file TEXT,
    ssh_host_id TEXT,
    admin_remote_host TEXT,
    admin_remote_port INTEGER,
    tunnel_local_port INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

- 保存用户在 GUI 中添加的多条协调服务器配置；`network.server.list/create/update/delete` 读写本表。`admin_*_file`/`ca_file` 只保存本地文件路径，证书、私钥、口令与令牌**内容**不进入本表；凭据路径不出现在审计/事件/日志或 localStorage。
- `ssh_host_id`/`admin_remote_host`/`admin_remote_port`/`tunnel_local_port` 只在 `network.server.deploy` 一键部署成功后写入，用于 daemon 启动时重新建立仅监听 `127.0.0.1` 的 SSH 本地 Admin 隧道并更新 `admin_url`；手工添加的服务器这些列为 `NULL`。
- 一键部署拉回的 `ca.crt`/`admin.crt`/`admin.key`/`admin-ca.crt` 位于 `<data_dir>/servers/<server_id>/`（Unix 目录 `0700`、文件 `0600`），DB 只保存路径；`network.server.deploy` 失败不写入本表。
- `0012` 迁移校验和固定为 `0fba55c1145ce88974757b8f51d9494979a6ed3ab92da395429960d17dba3cf6`；`0001`–`0011` 字节不变。

### 3.11 `services`（M4 新增）

```sql
CREATE TABLE services (
    id TEXT PRIMARY KEY NOT NULL,
    network_id TEXT NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE,
    node_id TEXT NOT NULL,
    protocol TEXT NOT NULL CHECK (protocol IN ('tcp', 'udp')),
    remote_virtual_ip TEXT NOT NULL,
    remote_port INTEGER NOT NULL CHECK (remote_port BETWEEN 1 AND 65535),
    policy_json TEXT NOT NULL,
    target_binding_json TEXT NOT NULL DEFAULT '{"mode":"virtual_ip"}',
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX idx_services_network_name
    ON services(network_id, name COLLATE NOCASE);
```

- `policy_json` 序列化 `TargetPolicy { allowed_cidrs, denied_cidrs, allowed_ports, denied_ports }`；CIDR canonical 化、端口排序去重后保存。
- `target_binding_json`（v8）序列化 `ServiceTargetBinding`：`{"mode":"virtual_ip"}` 或 `{"mode":"loopback_proxy","loopback_port":8080}`；后者由目标 Agent 的显式 `service_proxies` 白名单把 `127.0.0.1` 服务暴露到 VIP，数据面仍走现有 TUN/对端路径。
- `revision` 仅随用户可见配置更新递增；`service.update` 使用乐观锁（`WHERE id=? AND revision=?`），冲突返回 `conflict` 及 `current_revision`。
- 服务创建/更新与 `service.created/updated` 事件在事务内提交；`service.delete` 受 `forwards.service_id` 外键 `ON DELETE RESTRICT` 保护，并在事件表中记录 `service.deleted`。

### 3.12 `forwards`（M4 新增）

```sql
CREATE TABLE forwards (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE,
    service_id TEXT NOT NULL REFERENCES services(id) ON DELETE RESTRICT,
    network_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    protocol TEXT NOT NULL CHECK (protocol IN ('tcp', 'udp')),
    bind_address TEXT NOT NULL,
    local_port INTEGER NOT NULL CHECK (local_port BETWEEN 1 AND 65535),
    remote_virtual_ip TEXT NOT NULL,
    remote_port INTEGER NOT NULL CHECK (remote_port BETWEEN 1 AND 65535),
    target_binding_json TEXT NOT NULL DEFAULT '{"mode":"virtual_ip"}',
    enabled INTEGER NOT NULL,
    status TEXT NOT NULL,
    max_connections INTEGER NOT NULL,
    idle_timeout_ms INTEGER NOT NULL,
    allow_non_loopback INTEGER NOT NULL,
    last_error_json TEXT,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX idx_forwards_network_name
    ON forwards(network_id, name COLLATE NOCASE);
CREATE UNIQUE INDEX idx_forwards_bind_unique
    ON forwards(protocol, bind_address, local_port);
CREATE INDEX idx_forwards_service_id ON forwards(service_id);
CREATE INDEX idx_forwards_node_id ON forwards(node_id);
CREATE INDEX idx_forwards_enabled ON forwards(enabled);
```

- `remote_virtual_ip`/`remote_port`/`target_binding_json`/`node_id`/`protocol` 是创建/更新时从 `service` 复制的目标快照；服务后续修改不改变既有转发，删除仍被引用的服务返回 `conflict`。
- `bind_address` 规范化为 IP 文本；非回环绑定要求 `allow_non_loopback=1` 并写入审计。配置层先检查同协议/同端口的地址重叠（含 `0.0.0.0`/`::` 通配），运行前再做 OS bind 检查。
- `enabled` 是期望运行态（重启恢复依据），`status` 是最近物化状态（`stopped`/`starting`/`active`/`degraded`/`failed`），`last_error_json` 序列化 `SkeinError`（含稳定错误码与 `details.reason`）。
- `revision` 只随用户修改配置递增（create=1，update+1）；`forward.start/stop` 与后台对账只更新 `enabled/status/last_error/updated_at`，不推进 revision，避免运行时变化造成客户端乐观锁冲突。
- 运行态变化与 `forward.state` 事件在同一 `BEGIN IMMEDIATE` 事务中写入；`forward.traffic` 仍为内存 ephemeral 实时事件，不写 `event_log`。

### 3.12.1 `forward_traffic_samples`（v10 新增）

```sql
CREATE TABLE forward_traffic_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    forward_id TEXT NOT NULL,
    service_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    sampled_at TEXT NOT NULL,
    path TEXT,
    connections_active INTEGER NOT NULL,
    connections_total INTEGER NOT NULL,
    connections_rejected INTEGER NOT NULL,
    bytes_sent INTEGER NOT NULL,
    bytes_received INTEGER NOT NULL,
    datagrams_sent INTEGER NOT NULL,
    datagrams_received INTEGER NOT NULL,
    last_connect_latency_ms REAL,
    last_error TEXT
);
CREATE INDEX idx_forward_traffic_samples_forward_time
    ON forward_traffic_samples(forward_id, sampled_at DESC);
CREATE INDEX idx_forward_traffic_samples_time
    ON forward_traffic_samples(sampled_at);
```

- 样本是`ForwardStats`的累计快照（非逐包/逐秒明细）：daemon 对运行中的每个转发按 `forward.traffic_sample_interval_s`（默认 10 秒）在统计变化时写入；转发被停止/删除/进入降级前会补写最后一笔样本。`path` 记录采样时的对端路径（停止时未知为 `NULL`）。
- 历史表不带外键：转发/服务被删除后历史仍按保留策略保留，`forward_id`/`service_id`/`node_id` 仅作为查询与展示标签。
- `forward_traffic_samples` 不通过事件流实时推送；查询由 `forward.traffic.history` RPC 提供（按 `sampled_at` 倒序取最近 `limit` 条后按时间升序返回，`truncated` 标记是否还有更早记录）。保留策略由 `forward.traffic_retention_max_rows`（默认 50000）与 `forward.traffic_retention_max_age_hours`（默认 168，0 关闭年龄清理）控制；daemon 启动、设置变更与 60 秒维护任务触发清理。

### 3.13 服务器 SQLite（`skein-server`，M3/M5）

`<server_data_dir>/server.db` 与本地 `skein.db` 完全独立，使用同一 bundled SQLite 引擎与 WAL/busy-timeout 配置，包含：

| 表 | 说明 |
| --- | --- |
| `enrollment_tokens` | 一次性短期注册令牌哈希、租户、节点名、使用次数、过期与吊销 |
| `nodes` | 节点身份、证书、VIP、能力、吊销状态 |
| `network_groups` | 网络小网组（`network_id` + `name` 唯一、`all_nodes` 显式全量标志、乐观锁 `revision`） |
| `network_group_members` | 小网组成员（`group_id` + `node_id` 主键，删除组时级联清理） |
| `vip_allocations` | 网络内 VIP 唯一分配 |
| `server_audit` | 服务器侧审计（注册、续期、中继分配、吊销、token/VIP、配置热加载、排水、灰度），不含令牌/私钥/票据 |
| `server_idempotency` | 中继分配幂等缓存（带 TTL） |
| `node_usage` | 兼容旧版的节点累计用量（M5 新逻辑不再依赖） |
| `node_usage_periods` | SQLite `WeakState` 后端的按 UTC 自然月分桶节点流量（`node_id + period` 主键），供多实例共享配额与滚动；`redis`/`etcd` 后端以原子 `HINCRBY`/CAS 事务保存同一计数，relay 统一经 `WeakState` 访问 |
| `server_instances` | M5：实例目录（region、role、version、advertise URL、canary、状态、容量/负载、心跳） |
| `node_presence` | M5：节点在线弱状态与 TTL；迁移到新实例时覆盖，实例停止只清理自己的记录 |
| `pending_relays` | M5：跨实例共享的待配对中继会话、票据与备用中继 URL（带过期时间） |
| `relay_load` | M5：中继实例心跳（relay_id/region/url/max_sessions/active_sessions/weight/priority/status） |
| `server_meta` | M5：共享运行期元数据（`rollout:<instance_id>` 灰度覆盖；`network_group_version:<network_id>` 由组 CRUD 事务原子递增，供多实例心跳/peer.sync 收敛） |

`server_instances`/`node_presence`/`pending_relays`/`relay_load`/`node_usage_periods` 由 `WeakState` 承载：前四类为可重建弱状态，月度用量在 `sqlite` 后端的 `node_usage_periods` 表或外部 `redis`/`etcd` 的原子计数中维护，`relay` 的注册检查、`SessionMeter::flush` 与 `sync_shared_usage` 均只调用 `WeakState`；`on_unavailable=memory` 时月度用量回退到本地 `server.db` 的 `node_usage_periods`，降级窗口内跨实例配额一致性暂停且恢复后不自动合并。`nodes`/`vip_allocations`/`enrollment_tokens`/`server_audit` 仍是需要跨实例共享 `server.db`（或统一数据目录）的持久状态。多实例共享同一 SQLite 文件时要求支持 POSIX 锁的共享卷；跨主机弱状态与配额使用已实现的 Redis/etcd 适配器，真实外部实例与跨区域部署尚未实机验证。

### 3.14 `sessions`（M6 新增）

```sql
CREATE TABLE sessions (
    id TEXT PRIMARY KEY NOT NULL,
    host_id TEXT NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    term TEXT NOT NULL,
    cols INTEGER NOT NULL CHECK (cols BETWEEN 1 AND 1000),
    rows INTEGER NOT NULL CHECK (rows BETWEEN 1 AND 1000),
    pixel_width INTEGER NOT NULL DEFAULT 0,
    pixel_height INTEGER NOT NULL DEFAULT 0,
    encoding TEXT NOT NULL,
    output_buffer_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

- 仅保存会话重连所需的非秘密元数据；**不保存**终端输出、输入内容、主机密钥或凭据；
- daemon 启动时先快照启动瞬间的检查点，再在后台按原 `SessionId` 重连；启动后新开的会话不会被误认为崩溃残留；
- 会话关闭、shell 正常退出、重连耗尽或恢复失败时删除检查点；daemon 被强杀时检查点保留，用于下次启动恢复；
- `host_id` 外键 `ON DELETE CASCADE`：主机删除时其会话检查点一并清理；
- `session resize` 同步更新 `cols/rows/pixel_*` 与 `updated_at`；
- 历史输出不落盘；恢复后的会话环形缓冲从 offset 0 重新开始。

## 4. 写事务边界

### 4.1 主机/分组 CRUD

每次写操作使用 `BEGIN IMMEDIATE`，同一事务内完成：

1. 若带幂等键：查询 `idempotency_records`（校验 method/hash、过期清理）；命中时提交空事务并返回缓存结果（`replayed=true`）。
2. 执行实体写入（`INSERT/UPDATE/DELETE`）与 `host_tags` 替换。
3. 读取完整实体（含分组名、标签）作为响应与事件 payload。
4. 写入 `audit_log`（`success`，含 request_id、actor、method、resource、idempotency_key）。
5. 写入 `event_log` 并得到 `seq`。
6. 若带幂等键：写入 `idempotency_records`（结果 JSON、24h 过期时间）。
7. 提交。

提交成功后才广播内存事件；如果进程在提交后、广播前崩溃，事件仍持久化在 `event_log`，实时订阅者可通过后续查询/重放恢复。

### 4.2 防止并发的幂等竞态

- 服务层在进入写事务前先做一次幂等预查，使“资源已删除后仍能重放删除结果”“分组已删除后仍能重放创建结果”等场景返回原结果而不是先遇到 `not_found`。
- 存储层在 `BEGIN IMMEDIATE` 事务开始后**再次**检查幂等键，防止并发同 key 请求都通过预查。
- `BEGIN IMMEDIATE` 使写事务串行化；第二个事务会看到第一个事务提交的幂等记录。

### 4.3 操作与批量

- `host.test_connection` / `operation.cancel`：操作状态更新与幂等记录分属两个短事务（操作创建/取消在前，幂等结果保存在后）。崩溃窗口内同 key 重试可能重复发起探测或取消；取消本身天然幂等，探测只产生网络连接与状态更新，不影响持久配置。此取舍换取操作任务与幂等记录的简单、无长事务阻塞。
- `batch.execute`：
  - 子项在各自单资源事务中执行；子项级别幂等完全原子。
  - 批量顶层幂等记录在全部子项完成后写入；批量不承诺跨资源原子回滚，`stop_on_error` 只控制是否继续后续子项。
  - 顶层幂等键不能与子项幂等键复用同一个值，否则后续保存会返回 `idempotency_conflict`；调用方应使用不同命名空间（如 `batch-run-1` 与 `batch-host-1`）。

### 4.4 主机导入与设置写入

- `host.import` 先在内存中完成文档校验、冲突策略解析、分组合并、跳板 ID/名称映射与合并图环检测，再进入单个 `BEGIN IMMEDIATE` 事务：
  1. 幂等预查（若 key 命中直接返回缓存结果，不执行任何写入）；
  2. 创建/更新分组并写 `group.created`/`group.updated` 事件；
  3. 创建/更新主机、替换标签，并写 `host.created`/`host.updated` 事件；
  4. 写入一条 `host.import` 成功审计与 `host.imported` 汇总事件；
  5. 保存幂等结果并提交。任一步失败整体回滚，不产生部分导入。
- 覆盖已存在主机/分组时使用计划阶段读取的 `revision` 作为 `WHERE` 条件；并发修改导致 0 行更新时返回 `conflict` 并回滚。
- `settings.set` 在单个 `BEGIN IMMEDIATE` 事务中读取旧值、写入新值、写审计、`settings.updated` 事件与幂等记录，提交后再触发对应保留策略清理（清理使用独立事务，避免持锁重入）。

## 5. 查询实现细节

### 5.1 搜索

- 搜索模式对输入中的 `\`、`%`、`_` 进行转义，SQL 使用 `LIKE ? ESCAPE '\'`。
- 匹配列：`hosts.name`、`hosts.hostname`、`hosts.username`、`hosts.description`、分组名、标签（`EXISTS` 子查询）。
- 标签过滤可多个（AND 语义）；值使用 `COLLATE NOCASE`。
- 排序字段白名单映射为固定 SQL 片段，绝不拼接用户输入；方向仅 `ASC`/`DESC`；追加 `h.id ASC` 保证分页稳定性。
- 总数查询与分页查询使用同一 `WHERE` 与参数，保证 `total` 与 `items` 一致。

### 5.2 时间与 JSON

- 所有时间戳统一存储为 UTC RFC3339 毫秒精度（`2026-12-21T09:30:00.123Z`），读取时解析为 `DateTime<Utc>`，损坏数据返回 `internal` 而非 panic。
- `operations.result_json/error_json`、`event_log.payload_json`、`audit_log.details_json`、`settings.value_json` 使用 JSON 文本；序列化/反序列化错误映射为结构化 `internal` 错误。
- ID、凭据引用、分组 ID 等从数据库读取时重新校验前缀与格式，防止手工修改数据库导致未定义行为。

## 6. 备份、恢复与演进

- 推荐备份工具：`python3 scripts/backup-data.py backup --data-dir <dir> --output <file>.tar.gz`，使用 SQLite Online Backup API 生成 WAL 一致快照，并打包 `vault/`、`network/` 与 `known_hosts`；恢复使用 `restore`（停 daemon、校验清单/哈希/SQLite integrity、先备份现有数据）。详见 `docs/backup-restore.md`。
- 手动离线备份：停止 daemon（释放锁并完成 WAL 检查点）后复制 `skein.db` 与上述目录；或使用 `sqlite3 skein.db ".backup '/path/backup.db'"`。不要只复制 `skein.db` 而忽略 `-wal`/`-shm` 文件。
- `skein backup`/`skein restore` 作为 daemon RPC 尚未实现（当前由离线脚本提供同等一致性快照/恢复能力；事件重放具备游标与保留策略，但不替代物理备份）。
- 升级：新 daemon 启动时自动应用更高版本迁移；旧 daemon 遇到更高 `user_version` 与未知迁移校验失败，拒绝启动而不是破坏数据。
- 降级：不自动回滚 schema；需要恢复升级前备份。发布说明必须声明 schema 版本变更。
- 数据目录内除 `skein.db` 外还有 `run/ipc.token`（可重新生成）与 `daemon.lock`（运行时文件），备份时无需保留。
- 凭据密文位于 `<data_dir>/vault/credentials.json` 与后备主密钥文件（均为 0600），备份 `skein.db` 不包含秘密；完整备份/迁移数据目录时必须同时保护这些文件与系统 Keychain 条目。
- 虚拟局域网节点材料位于 `<data_dir>/network/`（`node.key`/`node.crt`/`ca.crt`/`enrolled.json`，0600）。`node.key` 是节点长期身份，迁移/备份数据目录时必须一并保护；`skein-server` 的 `ca.key`、`admin-ca.key`、`admin.key`、`ticket.key` 同样属于高敏感材料，需独立备份与 0600 权限。

## 7. 当前 schema 限制与后续规划

| 领域 | 当前 | 后续计划 |
| --- | --- | --- |
| 主机 | CRUD、分组、标签、编码/超时/keepalive/重连、SSH 算法偏好、主机密钥策略/pin、`@cert-authority`/`@revoked` 主机证书 CA、credential_ref、network_node_id、ProxyJump 链、SOCKS5/HTTP 代理、JSON 导入/导出 | `@cert-authority` 通过 known_hosts 管理，无独立主机 CA 列；本机 PTY 会话不关联主机记录 |
| 会话/终端 | 运行时输出缓冲在内存；SSH 会话写 `sessions` 检查点（v7）支持 daemon 重启后按原 ID 重连；本机 PTY 会话（`kind=local`）为临时会话、仅存内存；`session.status`/`session.resized` 落库 | 会话输出不落盘；本机 PTY 会话不写检查点、不跨 daemon 重启恢复；本机会话无 `credential_ref`/`host_key_fingerprint` |
| 凭据 | 元数据表已启用、信封加密保险库、引用存在性校验、单向 CLI 导入、DEK/KEK 手工与周期轮换、Argon2id 加密迁移包 | 真实 OS Keychain 轮换桌面端实测 |
| 设置 | schema/默认值/校验、敏感项引用、`settings.updated` 事件、审计、重启持久化 | 备份/导出与更多运行时开关 |
| 事件 | 实时流 + 持久日志 + ephemeral `session.output`/`sftp.progress`/`forward.traffic` + `event.replay` + 保留策略 + 缺口检测；含 `network.*`/`service.*`/`forward.*`；转发流量另以 `forward_traffic_samples` 周期落库并可查询 | 归档/压缩与哈希链（后续） |
| 操作 | `host.test_connection`、`exec`、`sftp.put`、`sftp.get`、`network.connect`、`node.deploy`、`network.server.deploy` | 更多网络运维操作（M5） |
| 网络/转发 | `network_configs`（v9 含故障切换端点与 `service_proxies_json`）+ `network_mesh_groups`（v11 本地小网提示）+ `network_servers`（v12 多服务器配置与托管 SSH Admin 隧道元数据）+ `<data_dir>/network/` 节点材料 + `<data_dir>/servers/<id>/` 部署拉回的 CA/Admin 文件路径；`services`/`forwards`（v5 + v8 `target_binding_json`）持久化目标策略、回环代理绑定快照、监听配置、启停意图、状态/错误与乐观锁；`forward_traffic_samples`（v10）保存周期流量历史；服务器节点/VIP/令牌/审计/小网组在 `server.db`，弱状态与月度配额经 `WeakState`（SQLite/内存/Redis/etcd，Redis/etcd 由假服务单测覆盖）存储 | 多网络聚合；真实外部弱状态实例、真实物理网卡/公网 NAT 与跨区域验证 |
| 审计 | 写操作、dry-run、重放、失败、操作启动/取消、导入/设置、`network.*`/`node.*`（不含令牌/私钥）；过滤查询、NDJSON 导出、递归脱敏、行数保留 | 压缩归档与哈希链（后续） |

所有新增表通过新迁移版本加入；不修改现有列的类型或含义。跨进程/跨语言消费者始终通过 RPC/CLI 契约访问，不依赖数据库内部布局。
