# 本地 CLI 契约

`skein` 是 Skein 的本地命令工具，同时服务于人类用户与外部 AI 工具。它**不直接读写 SQLite**、不管理 daemon 生命周期，也不通过模拟 GUI 操作产品；每次调用都连接已运行的 `skein-daemon`（本地 Unix Socket 或 Windows Named Pipe）。

## 1. 全局参数

```text
skein [GLOBAL OPTIONS] <COMMAND> [ARGS]
```

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--json` | 关闭 | stdout 输出结构化 JSON（错误也输出 JSON）；`events` 下为 NDJSON |
| `--data-dir <DIR>` | 环境 `SKEIN_DATA_DIR` / OS 默认目录 | 定位 daemon 端点与 IPC 令牌 |
| `--ipc <ENDPOINT>` | 环境 `SKEIN_IPC_ENDPOINT` / 默认端点 | 覆盖本地 IPC 端点 |
| `--ipc-timeout-ms <MS>` | `30000` | 单次本地 IPC 请求超时，范围 1–600000；旧名 `--timeout-ms` 在全局位置（以及除 `network test` 外的子命令后）仍兼容；`operation.wait` 会自动放宽到等待时间 + 5 秒。远端命令超时是独立的 `exec --exec-timeout-ms`。`network test --timeout-ms` 保留为该子命令的协调探测超时，若在它后面指定 IPC 超时请用 `--ipc-timeout-ms` |
| `--dry-run` | 关闭 | 写操作只校验并返回预览，不持久化、不消耗幂等键 |
| `--idempotency-key <KEY>` | 无 | 1–128 个可打印 ASCII 字符（无空白）；只允许写方法 |

> 兼容：`--data-dir`/`--ipc` 未传时，环境变量优先读 `SKEIN_DATA_DIR`/`SKEIN_IPC_ENDPOINT`，并回退 deprecated 的 `VELA_DATA_DIR`/`VELA_IPC_ENDPOINT`；显式数据目录不触发跨目录自动迁移，但该目录内只有 `vela.db` 而无 `skein.db` 时会就地迁移 `vela.db`→`skein.db`（保留旧文件）。其余相关旧变量 `VELA_ENROLL_TOKEN` 也作为 deprecated 回退。

全局参数可放在子命令前或后。连接失败、参数解析失败或本地校验失败时：

- `--json` 模式 stdout 输出：

```json
{
  "ok": false,
  "error": {
    "code": "unavailable",
    "message": "cannot connect to Skein daemon ...",
    "retryable": true
  }
}
```

- 普通模式把 `error[<code>]: <message>` 输出到 stderr。
- 退出码遵循 §6 的统一映射。

daemon 返回的 RPC 失败响应在 `--json` 下按标准 `Response` 信封输出（含 `id`、`error`、`meta`）。

## 2. 命令树

### 2.1 系统

```bash
skein health
skein status
skein version
```

- `health`：查询 daemon 健康状态（版本、PID、uptime、协议版本、存储 schema、IPC 连接数、event seq、运行中操作数、能力集），并在 `--json` 的 `result.endpoint` 与人类输出中显示本次客户端实际解析到的 IPC endpoint（含自动发现的 `tcp://127.0.0.1:<port>`）。
- `status`：一条命令汇总实际 IPC endpoint、daemon 健康状态、`hosts_total`、`sessions_total` 与 `sessions_connected`。`--json` 仍使用标准 Response 信封，健康字段与计数都位于 `result`。
- `version`：查询产品版本、API 版本、IPC/Agent 协议范围、可用 RPC 方法列表和功能能力集。

### 2.2 主机配置

```bash
skein host list [--search TEXT] [--group GROUP_ID] [--tag TAG]... \
               [--limit N] [--offset N] \
               [--sort name|hostname|created_at|updated_at] [--desc]
skein host get <HOST_ID>
skein host create (--name ... --hostname ... --username ... | --file PATH|-)
skein host update <HOST_ID> [PATCH FLAGS | --file PATH|-] [--revision N]
skein host delete <HOST_ID> [--revision N]
skein host test <HOST_ID> [--wait] [--wait-timeout-ms MS]
skein host export [--output PATH|-] [--host HOST_REF]... [--group GROUP_ID] [--tag TAG]...
skein host import <PATH|-> [--conflict-policy fail|skip|overwrite|rename] \
                 [--allow-missing-credentials]
```

别名：`list=ls`，`get=show`，`create=add`，`delete=rm`。

所有 `--host` 主机选择参数（`exec`、`sftp ls/put/get`、`host export --host`，以及内部使用 `host_id` 的 session/node 请求）都先走统一主机引用解析：先精确识别 `host_<32 hex>` ID；否则按不区分大小写的精确 `name`、`hostname` 或 `tag` 匹配。显式 `tag:<tag>` 只匹配标签。单个引用命中多个主机时返回 `conflict`（退出码 5），`details.candidates` 列出候选 ID/name/hostname/tags，并提示改用主机 ID。`host get/update/delete/test` 等直接接受资源 ID 的既有参数保持原语义。

#### `host list`

- `--search` 在 `name`、`hostname`、`username`、`description`、分组名与标签中做不区分 ASCII 大小写的子串匹配；SQL 通配符 `%`、`_`、`\` 会被转义为字面量。
- `--group` 按 `GroupId` 过滤；`--tag` 可重复，表示“同时具有全部标签”（标签匹配不区分大小写）。
- `--limit` 1–200（默认 50），`--offset` 0–1000000。
- 排序字段白名单；默认按 `name` 升序，附加 `id` 作为稳定次序。
- 返回 `Page<Host> { items, total, limit, offset }`。

#### `host create`

字段参数（除 `--file` 外不能混用）：

```text
--name <NAME> --hostname <HOST> [--port 22] --username <USER>
[--description <TEXT>] [--group <GROUP_ID>]
[--tag <TAG>]... [--credential-ref <CRED_ID>]
[--network-node <NODE_ID>]
[--proxy-url socks5://[user@]host:port | http://[user@]host:port]
[--proxy-credential-ref <CRED_ID>]
[--jump-host <HOST_ID>]...
[--connect-timeout-ms <MS>] [--keepalive-interval-s <S>]
[--keepalive-max-misses <N>] [--encoding <ENC>]
[--host-key-policy strict|accept_new|insecure]
[--known-hosts <PATH>] [--host-key-pin <SHA256:...|SHA512:...>]
[--ssh-kex <ALGO>]... [--ssh-cipher <ALGO>]...
[--ssh-mac <ALGO>]... [--ssh-host-key <ALGO>]...
[--no-reconnect] [--reconnect-max-attempts <N>]
[--reconnect-initial-delay-ms <MS>] [--reconnect-max-delay-ms <MS>]
```

- `--file` 读取 `HostCreate` JSON（`-` 表示 stdin），并拒绝未知字段（包括 `password`、`private_key`）。
- 校验规则：名称 1–128 字符；主机名 1–253 字符，不能是 URL、不能含空白/控制字符/斜杠；用户名 1–64 字符无空白；端口 1–65535；描述 ≤1024；标签最多 32 个、每个 1–32 字符且大小写不敏感去重；`connect_timeout_ms` 500–120000；`keepalive_interval_s` 为 0 或 5–3600；`keepalive_max_misses` 1–20；`encoding` 见 §2.10。
- `credential_ref` 只能使用 `cred_<32 hex>` 形式，且必须已在保险库中作为 `ssh_password` 或 `ssh_private_key` 存在；否则分别返回 `credential_not_found` 或 `validation_failed`。CLI 不提供密码/私钥输入参数。
- `--proxy-url` 支持 `socks5://[username@]host[:port]`（默认 1080）与 `http://[username@]host[:port]`（HTTP CONNECT，默认 8080）；URL 中禁止明文密码（包括 `user:pass@`），必须是 `proxy_credential_ref` 并在保险库中作为 `proxy_password` 存在。若 URL 带用户名但未设置 `proxy_credential_ref`，连接时回退读取敏感设置 `proxy.default_credential_ref`。
- `--jump-host` 可重复，最多 16 跳且不得重复；按给定顺序连接，并递归展开每个跳板主机自己的 `jump_host_ids`。配置跳板链时不能同时配置 `proxy_url`（代理只能配置在链首跳板主机上）；服务层检测自跳转与环，仍被用作跳板的主机不可删除（`conflict` + `details.references`）。
- `--host-key-policy` 默认 `accept_new`（TOFU：首次连接写入 known_hosts，后续密钥变化拒绝）；`strict` 要求已有 known_hosts 项或匹配 pin；`insecure` 仅跳过未知密钥记录，pin 或 known_hosts 冲突仍会拒绝。
- `--known-hosts` 为空时读取 Skein 管理的 `<data_dir>/known_hosts` 与用户 `~/.ssh/known_hosts`，TOFU 只写入 Skein 管理文件；显式指定时只使用该文件（`~/` 会展开，相对路径在 daemon 启动时转为绝对路径）。已有父目录权限不会被修改。
- known_hosts 支持标准 `@cert-authority` 与 `@revoked` 标记（通配符、`[host]:port` 与 HMAC-SHA1 hashed 主机模式）。服务器出示 SSH 主机证书时：
  - 证书必须是 host certificate、主体匹配目标主机（空主体视为全主机）、无未识别的 critical options、处于有效期内，并由匹配主机的 `@cert-authority` 公钥签名；叶子公钥或 CA 公钥被 `@revoked` 命中会直接拒绝；
  - 未配置可信 CA 时，`strict` 与 `accept_new` 返回 `host_key_unknown`（`details.reason=host_certificate_untrusted_ca`），不会自动学习主机证书；`insecure` 仅跳过信任校验并记录告警；
  - `host_key_pin` 对主机证书按叶子公钥指纹校验；证书过期、签名不符或主体不匹配返回 `host_key_mismatch`。
- `--host-key-pin` 接受 OpenSSH `SHA256:`/`SHA512:` 指纹；pin 匹配可在 `strict` 下作为独立信任锚，但与 known_hosts 冲突时仍拒绝。
- `--ssh-kex/--ssh-cipher/--ssh-mac/--ssh-host-key` 可重复，顺序即偏好顺序；只接受当前 `russh` 编译支持的算法，拒绝 `none`、`clear` 与未知名称。空列表使用安全默认值。
- 重连默认开启：尝试次数 1–100（默认 5），初始延迟 50–60000 ms（默认 500），最大延迟 50–300000 ms（默认 30000）且不小于初始延迟。

#### `host update`

PATCH 语义：未指定字段保持不变，显式清空参数把可空字段置为空。

```text
--name --hostname --port --username
--description <TEXT> | --clear-description
--group <GROUP_ID> | --clear-group
--tag <TAG>... | --clear-tags
--credential-ref <CRED_ID> | --clear-credential
--network-node <NODE_ID> | --clear-network-node
--proxy-url <URL> | --clear-proxy-url
--proxy-credential-ref <CRED_ID> | --clear-proxy-credential
--jump-host <HOST_ID>... | --clear-jump-hosts
--connect-timeout-ms --keepalive-interval-s --keepalive-max-misses --encoding
--host-key-policy <POLICY>
--known-hosts <PATH> | --clear-known-hosts
--host-key-pin <FINGERPRINT> | --clear-host-key-pin
--ssh-kex <ALGO>... --ssh-cipher <ALGO>... --ssh-mac <ALGO>... --ssh-host-key <ALGO>...
--reconnect | --no-reconnect
--reconnect-max-attempts <N> --reconnect-initial-delay-ms <MS> --reconnect-max-delay-ms <MS>
--file <PATH|->           # HostPatch JSON 对象，不能与字段参数混用
--revision <N>            # 显式乐观锁版本
```

- 不提供 `--revision` 时，CLI 先调用 `host.get` 取当前 `revision` 再提交更新；并发修改会在 daemon 返回 `conflict`（退出码 5，details 含 `current_revision`）。
- 不带 `--file` 且未指定任何 patch 字段时，CLI 在本地返回 `validation_failed`（退出码 2）。
- `--tag` 会整体替换标签集合；`--clear-tags` 置为空集合。`--ssh-*` 只要出现任一参数，就会整体替换 `ssh_algorithms` 对象（未给出的列表保持空/默认）。
- **幂等重试提示**：更新带 `--idempotency-key` 且可能重试时，应显式传入 `--revision <N>`，不要依赖自动读取。否则第一次更新会推进 revision，第二次 CLI 自动读取到新 revision，请求参数指纹变化，daemon 会将其视为不同请求并返回 `idempotency_conflict`。

#### `host delete`

- 可选 `--revision` 校验乐观锁。
- 删除成功返回 `{ "id": "host_...", "deleted": true }`。
- 同 `--idempotency-key` 重试即使资源已删除也返回缓存结果（`meta.idempotent_replay=true`）；不带幂等键重复删除返回 `not_found`。

#### `host test`

- 发起异步连通性测试，返回 `Operation` 与顶层 `operation_id`；初始状态通常为 `queued`。
- 普通直连主机执行 TCP 可达性探测（不做 SSH 认证）；配置了 `proxy_url` 或 `jump_host_ids` 的主机执行真实 SSH 连接/认证并返回 `route`、`authenticated`、`host_key_fingerprint` 或稳定 `error_code`。
- `--wait`：拿到 `operation_id` 后调用 `operation.wait`，输出最终 `Operation` 结果。
- `--wait-timeout-ms`：默认 30000，最大 300000。
- 探测完成即操作成功（`succeeded`），即使目标不可达/认证失败；`result.reachable=false` 表达不可达，`result.error_code` 给出 `unavailable`/`auth_failed`/`host_key_mismatch`/`timeout` 等稳定错误码，`timed_out=true` 表示超时。

#### `host export`

- 导出格式 `skein.hosts` v1 JSON：`format`、`version`、`exported_at`、`groups[]`、`hosts[]`；主机包含全部连接参数、分组、标签、`jump_host_ids`/`jump_host_names`、`credential_ref`、`proxy_credential_ref`，**绝不包含任何秘密**。
- `--host` 可重复，接受主机 ID、name、hostname、tag 或 `tag:<tag>`，导出指定主机；否则可用 `--group`、`--tag` 过滤，按分页读取全部匹配主机。
- `--output PATH|-` 写原始 JSON 文档到文件（临时文件 + 原子重命名）或 stdout；不指定时按普通响应渲染（`--json` 输出标准 Response 信封）。

#### `host import`

- 输入必须是严格校验的 `skein.hosts` v1 文档（兼容读取旧 `vela.hosts` v1）；未知字段（包括 `password`、`private_key` 等秘密字段）直接拒绝为 `invalid_request`。
- 默认 `--conflict-policy fail`：存在任何分组/主机冲突时整体拒绝（`conflict`，`details.conflicts` 列出明细），不产生部分写入。
- `--conflict-policy skip|overwrite|rename`：跳过已有项、覆盖已有项（通过乐观锁 revision 防护并发修改）或重命名后创建（` (imported)`、` (imported 2)`…）。
- 导入在一个 SQLite 事务中写入分组/主机、标签、`host.created`/`host.updated`/`group.created`/`group.updated` 与 `host.imported` 汇总事件；`--dry-run` 只做完整校验并返回 `HostImportPreview`（含 `would_fail`、冲突、待创建/更新/跳过/重命名清单与 warnings）。
- 凭据引用默认要求存在且类型正确（缺失返回 `credential_not_found`）；`--allow-missing-credentials` 保留引用并返回 `credential_missing` 警告，便于跨机迁移后补凭据。
- 跳板引用优先按文档 ID 映射，其次按 `jump_host_names` 解析；导入后校验合并图无环。

### 2.3 分组

```bash
skein group list
skein group get <GROUP_ID>
skein group create --name <NAME> [--description TEXT] [--order N]
skein group update <GROUP_ID> [--name ...] [--description ...|--clear-description] \
                  [--order N] [--revision N]
skein group delete <GROUP_ID> [--revision N]
```

- 分组名称大小写不敏感唯一；重名返回 `conflict`（退出码 5）。
- `group list` 返回 `GroupList { items }`，包含 `host_count`。
- 删除分组会把其下主机的 `group_id` 置空（不删除主机）；`group.deleted` 事件 payload 含 `ungrouped_hosts` 数量。

### 2.4 异步操作

```bash
skein operation get <OPERATION_ID>
skein operation list [--status queued|running|succeeded|failed|cancelled|interrupted] \
                    [--limit N] [--offset N]
skein operation wait <OPERATION_ID> [--wait-timeout-ms MS]
skein operation cancel <OPERATION_ID>   # 别名：kill
skein operation logs <OPERATION_ID>
```

- `operation get/list` 返回持久化操作状态（`Operation` / `OperationList`）。
- `operation wait` 默认等待 30000 ms，范围 1–300000 ms；终态返回 `Operation`；超时返回 `timeout` 错误（退出码 7，`retryable=true`，`details.operation` 为最新快照）。
- `operation cancel`（别名 `kill`）：
  - 运行中/排队中：发送取消信号，等待最多 1 秒返回最新状态（通常为 `cancelled`）。
  - 已取消：幂等返回当前 `Operation`。
  - 已成功/失败/中断：返回 `operation_not_cancellable`（退出码 5）。
  - `--dry-run`：只读取当前操作状态，不发送取消信号。
- `operation logs` 仅接受 `kind=exec` 的操作：完成后把捕获的 `stdout` 原样写到 stdout、`stderr` 原样写到 stderr，不追加元信息；运行中调用只提示输出在完成后才可获取（不流式输出）。`--json` 返回与 `operation get` 相同的标准 Response（完整 `Operation`，输出位于 `result.result.stdout/stderr`）。非 exec 操作返回 `validation_failed`；失败/取消/中断且没有结果时输出对应错误到 stderr 并返回该错误码。
- 当前异步操作类型：`host.test_connection`（直连 TCP 或代理/跳板 SSH 探测）、`exec`、`sftp.put`、`sftp.get`、`network.connect`、`node.deploy`；转发启停为同步本地操作，不创建异步 operation。

### 2.5 事件订阅

```bash
skein events [--topic PATTERN]... [--after-seq N] [--limit N]
```

- 不指定 `--topic` 表示订阅全部；`--topic` 可重复，支持精确主题与尾部 `*` 前缀（如 `host.*`）。
- 总是先建立实时订阅再输出；指定 `--after-seq N` 时先调用 `event.replay` 回放 `seq > N` 的持久事件（分页至 `has_more=false`），按 seq 去重后再处理实时事件；`--limit N` 在输出 N 个事件后以 0 退出（0/省略表示不限制）。
- stderr 输出订阅确认：`Subscribed <sub_id> (topics: ...)`，便于调用方判断订阅已建立。
- `--json`：stdout 只输出 **NDJSON**，每行一个 `EventEnvelope` JSON；不输出其他文本。事件字段见 `ipc-contract.md` §5。
- 普通模式：每行 `[seq] topic resource_id <payload JSON>`。
- Ctrl-C 退出码 0；daemon 关闭导致事件流断开时返回 `unavailable`（退出码 6）。
- 已启用主题：`host.*`、`group.*`、`operation.*`、`network.node.state`、`network.path.changed`、`service.created/updated/deleted`、`service.proxy.state`、`forward.created/updated/deleted/state/traffic`、`session.status`、`session.resized`、`session.output`、`sftp.progress`、`settings.updated`、`host.imported`。
- 持久事件（`host.*`、`group.*`、`operation.*`、`network.node.state`、`network.path.changed`、`service.*`、`forward.created/updated/deleted/state`、`session.status`、`session.resized`、`settings.updated`、`host.imported`）写入 `event_log` 并可由 `event.replay` 重放；`session.output`、`sftp.progress` 与 `forward.traffic` 带 `"ephemeral": true`，只实时推送、不写入事件日志，其 `seq` 使用高半区（`>= 2^63`）。`session.output` 的 payload 内 `seq`/`offset`/`bytes` 提供每会话输出排序，缓冲缺口时回退 `session.read`；`sftp.progress` 只作提示，最终状态以 `operation get/wait` 为准；`forward.traffic` 每秒仅在统计变化时推送，最终状态以 `forward status` / `forward get` 为准；需要历史趋势时调用 `forward.traffic.history`（独立落库样本，不写入事件日志）。
- 网络事件 payload：`network.node.state` 为 `NodeStateEvent`（`network_id`、`node`、`change`、`occurred_at`），`network.path.changed` 为 `PathChangeEvent`（`network_id`、`node_id`、`change`、`previous`、`current`、`detail?`、`occurred_at`）。先调用 `skein network status` 取全量快照（含 `seq`），再以 `skein events --topic "network.*"` 订阅；重连时用 `--after-seq` 补齐保留窗口内事件，缺口按 `resync_required` 回退快照。
- 转发事件 payload：`forward.state` 为 `ForwardStateEvent`（`forward_id`、`service_id`、`node_id`、`previous?`、`status`、`reason?`、`last_error?`、`occurred_at`）；`forward.traffic` 为 `ForwardTrafficEvent`（`forward_id`、`service_id`、`node_id`、`path?`、`stats`、`occurred_at`）。先取 `skein forward status` 快照（含 `seq`），再订阅 `--topic "forward.*" --topic "service.*"`，按 seq 无缝衔接。
- 游标缺口：若回放返回 `resync_required=true`（游标早于保留窗口或领先于数据库），或全主题实时流/事件订阅 `Lagged` 后无法从保留窗口补齐，CLI 以 `conflict`（退出码 5，`details.resync_required=true`）退出，并提示调用方按 `docs/event-replay.md` 执行快照重同步；在保留窗口内则自动回放补齐实现无缺口衔接。
- `sftp.progress` payload：`operation_id`、`direction`、`local_path`、`remote_path`、`transferred_bytes`、`total_bytes`、`percent`（写入/下载路径不含秘密）。

### 2.6 批量执行

```bash
skein batch --file <PATH|-> [--stop-on-error]
```

- 输入可以是：
  - JSON 数组：`[{ "method": "...", "params": {...}, "dry_run": false, "idempotency_key": "..." }, ...]`
  - JSON 对象：`{ "operations": [...], "stop_on_error": false }`
- CLI 的 `--stop-on-error` 与文件内 `stop_on_error=true` 取或；顶层 `--dry-run` 会传播到每个子项。
- 约束：1–100 个子项；禁止嵌套 `batch.execute`、`event.subscribe`、`event.unsubscribe`（连接级/递归方法），并禁止包含明文秘密的 `credential.import`（秘密导入必须走独立 stdin 入口）。
- 子项按顺序执行；默认遇到失败继续执行后续子项；`stop_on_error=true` 时在首个失败处停止。
- 返回 `BatchResult { items, succeeded, failed, stopped_early }`；单个子项失败不会让顶层 `ok` 变为 `false`。
- **退出码**：若顶层响应失败，使用错误码；若顶层成功但有失败子项，退出码取**首个失败子项的 error.code**；全部成功为 0。
- **幂等**：顶层 `--idempotency-key` 保存整个批量结果，重试时返回 `meta.idempotent_replay=true`；每个子项可带自己的 `idempotency_key` 在其单资源事务中生效。顶层记录在子项完成后写入，不提供跨资源原子回滚。

### 2.7 凭据管理

```bash
skein credential status
skein credential list
skein credential get <CRED_ID>
skein credential import --kind ssh-password|ssh-private-key|ssh-key-passphrase|proxy-password \
                       --label <LABEL> [--raw]   # 秘密从 stdin 单向读入
skein credential update <CRED_ID> --label <LABEL>
skein credential delete <CRED_ID>
skein credential rotate [CRED_ID] [--kek] [--dry-run]
skein credential export [--id <CRED_ID>...] [--output <FILE>] [--passphrase-file <FILE>]
skein credential import-bundle <BUNDLE_JSON_FILE> [--passphrase-file <FILE>] [--no-preserve-refs] [--dry-run]
```

- 秘密**只能**经 `credential import` 的 stdin 单向写入 daemon；不支持 `--password`/`--private-key` 参数，不接受把秘密放入 argv、环境变量或 batch。默认去掉 stdin 末尾一个换行（`\r\n`/`\n`），`--raw` 保留原样。
- `skein credential import/list/get/update/status` 的响应、日志、事件、审计和 SQLite 仅包含元数据（`credential_ref`、类型、标签、不可逆指纹、时间戳）；秘密不会出现在响应或任何落盘明文中。
- `ssh_private_key` 输入可以是未加密 OpenSSH/PEM 私钥文本，或 JSON 信封 `{"private_key":"...","passphrase":"..."}`；导入时即校验可解析性，错误信息不回显秘密。
- 指纹：私钥为公钥 `SHA256:` 指纹；密码类使用保险库主密钥的 `hmac-sha256:` 截断值。
- `credential delete` 在仍被主机引用时返回 `conflict`（退出码 5，`details.references` 列出主机 ID）；先解除引用或删除主机再删除。
- `credential.import`、`credential.export` 不支持幂等键且禁止进入 batch；`credential.import-bundle` 支持幂等键但禁止进入 batch；`credential.update/delete/rotate/import-bundle` 支持幂等键。`credential.import --dry-run` 只做校验与指纹预览；`credential.rotate`/`import-bundle` 的 dry-run 不写保险库/元数据；`credential.export --dry-run --output` 只输出数量/ID 预览，不创建文件。
- `credential rotate` 默认轮换全部 DEK，指定 ID 只轮换该条；`--kek` 轮换保险库主密钥并重封装全部 DEK，不能与 ID 同用。
- `credential export` 从 stdin（或 `--passphrase-file`）读取至少 12 字符的迁移口令，输出 `skein.credentials.v1` Argon2id + XChaCha20-Poly1305 密文包（导入兼容旧 `vela.credentials.v1`）；`--output` 写文件，省略时把密文包作为结果输出。`credential import-bundle` 默认保留原 `credential_ref`，目标冲突返回 `conflict`；`--no-preserve-refs` 生成新引用并返回映射。默认口令输入为 stdin，因此 bundle 使用 `-` 时必须配合 `--passphrase-file`。
- `skein credential status` 返回当前保险库后端（`os_keychain` 或 `encrypted_file`）、可用性与说明。

### 2.8 会话、远程 PTY 与本机 PTY

```bash
skein session open <HOST_REF> [--cols 80] [--rows 24] [--term xterm-256color] \
                  [--encoding ENC] [--buffer-bytes 262144] \
                  [--pixel-width N] [--pixel-height N]
skein session open --local [--shell PATH] [--cwd DIR] [-- ...ARGS] \
                  [--cols 80] [--rows 24] [--term xterm-256color] \
                  [--encoding ENC] [--buffer-bytes 262144] \
                  [--pixel-width N] [--pixel-height N]
skein session list
skein session get <SESSION_ID>
skein session read <SESSION_ID> [--offset N] [--max-bytes N] [--strip-ansi]
skein session send <SESSION_ID> (--data TEXT | --file PATH|-)
skein session resize <SESSION_ID> --cols N --rows N [--pixel-width N] [--pixel-height N]
skein session close <SESSION_ID>
```

别名：`list=ls`，`get=show`，`close=rm`。

- `session open <HOST_REF>`：同步建立 SSH 连接、认证、请求远程 PTY 与 shell，成功后返回 `Session`（`kind=ssh`、`status=connected`）；SSH 会话不接受 `--shell/--cwd/-- args`。
- `session open --local`：由 daemon 在本机创建 PTY 并启动本地 shell，不需要配置主机；`--host_id` 与 `--local` 互斥。`--shell` 为空时采用平台默认（Windows `powershell.exe -NoLogo`，Unix `$SHELL` 或 `/bin/sh`）；`--cwd` 必须是已存在目录；`-- args...` 原样作为 shell 参数；编码未指定时默认 `utf-8`。本机 shell 以 daemon 运行账户的 OS 权限执行，不经过 SSH、不读取主机凭据。SSH 与本地 shell 均支持 `--dry-run`（返回 `status=created` 预览且不建连/不启动进程）与 `--idempotency-key`（会话仍存在时返回当前快照并标记 `meta.idempotent_replay=true`，已关闭则重新打开并更新记录）。
- `Session` 快照包含 `id`、`kind`（`ssh`/`local`）、`host_id`（本机会话省略）、主机或本地 shell 信息（`host_name`/`hostname`/`port`/`username`/`shell`）、状态（`created/connecting/authenticating/connected/reconnecting/closed/failed`）、编码、`term`、`cols/rows`、`output_buffer_bytes`、`output_start_offset`、`output_end_offset`、`output_buffered_bytes`、`output_dropped_bytes`、`output_seq`、重连次数、时间戳、`last_error`、`host_key_fingerprint` 与 `credential_ref`（不含秘密；本机会话的 `credential_ref`/`host_key_fingerprint` 为空）。
- 输出环形缓冲按 **绝对字节 offset** 管理（从 0 递增），容量 4096–16777216 字节（默认 262144）。`session read` 不传 `--offset` 时从最旧保留字节读取；`--max-bytes` 1–1048576（默认 65536）。若请求 offset 已早于保留窗口，返回 `conflict`（退出码 5，`details.oldest_offset/latest_offset`）。
- `session read` 返回解码后的 `data`、实际消费字节 `bytes`、`next_offset`（保证落在字符边界）、`oldest_offset/latest_offset` 与 `truncated`（仍有更晚输出未返回）。调用方按 `next_offset` 轮询即可连续读取。人类模式 stdout 仍只输出 `data`，并把 `next_offset: N` 写到 stderr；JSON 中 `next_offset` 始终是结果字段。
- `--strip-ansi` 在 CLI 侧移除返回 `data` 中的 ANSI/VT 控制序列（CSI、OSC、DCS、8-bit CSI 等）；`next_offset` 与缓冲窗口仍按原始字节流计算，不因清理而改变，`bytes` 更新为清理后 UTF-8 字节数。`--json` 同样返回清理后的 `data`。
- `session send` 将 UTF-8 文本严格编码为会话编码（1 MiB 上限）；不可映射字符返回 `validation_failed`，不会静默替换。审计与事件只记录字节数，不记录输入内容。`session send` 不支持幂等键。
- `session resize` 更新远程或本机 PTY 尺寸并返回快照（`cols/rows` 1–1000，像素尺寸 ≤100000）；`session close` 关闭远程连接或终止本机 shell 进程、发送 `session.status` 关闭事件并移除活动会话。本机 shell 自然退出（`exit` 或命令结束）进入 `closed`（`reason=shell_exit`）。
- 断线检测（仅 SSH）：SSH 通道关闭或 keepalive 耗尽后自动进入 `reconnecting`，按 host 配置做指数退避重连并重新请求相同尺寸 PTY；成功发 `session.status`（`reason=reconnected`），耗尽最大次数进入 `failed`。用户主动 `exit` shell（收到退出状态且连接仍存活）按正常关闭处理，不自动重连。本机会话不重连，子进程退出即关闭。
- **daemon 崩溃恢复（v7，仅 SSH）**：运行中的 SSH 会话元数据保存为 `sessions` 检查点（不保存输出/输入/秘密）；本机 PTY 会话为临时会话，不写检查点、不跨 daemon 重启恢复。daemon 重启后，对启动瞬间存在的 SSH 检查点按原 `SessionId` 重新连接并请求相同 PTY 尺寸/编码/缓冲配置：先发 `session.status`（`reason=daemon_restart`，`status=reconnecting`），成功后发 `reason=reconnected`；连接失败则留下 `failed` 会话快照（可 `session close`）并清理检查点。原远端 shell 进程与历史输出不会恢复，新会话从输出 offset 0 开始；启动后新开的会话不会被重启恢复任务二次打开。

### 2.9 非交互命令执行

```bash
skein exec (--host <HOST_REF> | --session <SESSION_ID> | --hosts <HOST_REF>...) \
          (--command "<CMD>" | [--shell-escape] -- <CMD ARGS...>) \
          [--exec-timeout-ms MS] [--max-output-bytes N] [--encoding ENC] \
          [--detach|--no-wait] [--quiet|--raw] [--wait-timeout-ms MS]
```

- `--host` 使用统一主机引用解析（ID/name/hostname/tag/`tag:<tag>`），每次新建独立 SSH 连接并在结束时断开；`--session` 复用已有会话的 SSH 连接打开新 channel，不影响 PTY shell。`--hosts` 可重复，按引用解析并去重后对多个主机执行同一命令；显式 `tag:<tag>` 会展开为全部匹配主机，普通引用仍要求唯一匹配。
- `--session` 目标必须为 `kind=ssh` 的已连接会话；对本机 shell 会话返回 `invalid_request`（本机 shell 不提供 SSH channel）。
- `--command` 原样作为 SSH exec 命令发送；`-- <args...>` 默认同样按单个空格 **verbatim** 连接（不做 shell 转义，兼容由调用方自行构造完整命令片段）。`--shell-escape` 仅作用于 `-- <args...>`，对每个参数做 POSIX shell 单引号转义；不适用于 `--command`，也不适用于 PowerShell/cmd 远端。两者命令来源互斥且必须提供其一。
- `exec.start` 立即返回 `Operation` 与顶层 `operation_id`（kind=`exec`）。默认 CLI 随后调用 `operation.wait` 并返回终态 `Operation`；`--detach`（兼容旧名 `--no-wait`）立即返回 queued/running 的 `Operation`，可由调用方 `operation get/wait/logs/kill` 查询、等待、取输出或终止。
- 超时分为两层：全局 `--ipc-timeout-ms`（兼容 `--timeout-ms`，默认 30000 ms）只限制本地 IPC 请求；`--exec-timeout-ms` 是远端命令超时（默认无超时，范围 1–86400000 ms），超时后发送 `SIGKILL` 并关闭 channel，operation 进入 `failed`，`error.code=timeout`。`--wait-timeout-ms` 只限制同步等待（默认 30000，最大 300000 ms）。外部 `operation kill/cancel` 会发送 `SIGTERM` 并标记 `cancelled`。
- `--quiet`（别名 `--raw`）只把远端 `stdout` 原样写到 stdout、远端 `stderr` 原样写到 stderr，不打印 Operation/Status/字节数元信息，也不追加换行；与 `--json`、`--dry-run`、`--detach/--no-wait`、`--hosts` 互斥并返回 `validation_failed`。
- `--max-output-bytes`：1024–2097152（默认 1048576），是 stdout 与 stderr **合计**的捕获上限；超限后继续排空远程输出但不再缓存，结果中设置 `stdout_truncated`/`stderr_truncated`/`truncated` 并保留实际流字节数 `stdout_bytes`/`stderr_bytes`。
- 结构化结果位于 `Operation.result`（`ExecResult`）：`host_id`/`session_id` 之一、`exit_status`、`signal`、`stdout`、`stderr`、字节数、截断标记、`duration_ms`、`encoding`。`operation logs` 在完成后按需读出捕获的 stdout/stderr（不是实时流）。
- **同步退出码**：等待到终态时，`operation.status=succeeded` 且 `exit_status` 为 0–255 时 CLI 以该值退出（`0` 成功；`>255` 统一映射为 1）；因信号结束且无 `exit_status` 时退出 1。`failed` 使用 `error.code` 的既有退出码（例如 timeout=7、auth_failed=4、unavailable=6）；`cancelled=8`、`interrupted=6`。`--detach`/`--no-wait` 以及 `--dry-run` 不等待终态，照常退出 0。`--json` 仍输出完整标准 Response，进程退出码与人类模式一致；`--quiet` 同样遵循上述退出码。
- `--hosts` 批量 exec 默认先启动全部主机 operation，再等待各自终态；人类输出按 `Host: <ref> (<host_id>)` 分组，`--json` 的 `result` 为 `{ok, results[]}`，每项包含 `host_ref`、`host_id`、`ok`、`operation_id`、`exit_code`、`operation`（或 `preview`/`error`）。批量模式退出码取首个非零主机退出码；`--idempotency-key` 与 `--quiet/--raw` 不支持批量模式。

### 2.10 编码白名单

`utf-8`（`utf8` 自动规范化为 `utf-8`）、`gbk`、`gb18030`、`big5`、`shift_jis`、`euc-jp`、`latin1`、`windows-1252`。

- 输入（`session send`）严格编码，不可映射字符报错；输出（`session read` / `session.output` 事件）流式解码，正确处理跨 chunk 的多字节字符。
- `latin1` 按 ISO-8859-1 一对一映射；其余编码由 `encoding_rs` 实现。`session read` 的 `next_offset` 不会切断多字节字符。

### 2.11 SFTP 文件传输

```bash
skein sftp ls (--host <HOST_REF> | --session <SESSION_ID>) [REMOTE_PATH] \
             [--max-entries N] [--list-timeout-ms MS]
skein sftp put (--host <HOST_REF> | --session <SESSION_ID>) <LOCAL_PATH> <REMOTE_PATH> \
              [--max-bytes N] [--chunk-bytes N] [--verify size|sha256] [--resume] \
              [--no-overwrite] [--rate-limit-bps N] [--recursive] \
              [--no-wait] [--wait-timeout-ms MS]
skein sftp get (--host <HOST_REF> | --session <SESSION_ID>) <REMOTE_PATH> <LOCAL_PATH> \
              [--max-bytes N] [--chunk-bytes N] [--verify size|sha256] [--resume] \
              [--no-overwrite] [--rate-limit-bps N] [--recursive] \
              [--no-wait] [--wait-timeout-ms MS]
```

- `sftp ls`（别名 `list`/`readdir`）是同步只读 RPC `sftp.list`：默认路径为登录主目录（`.`），返回服务端 `realpath` 规范化后的绝对 `path`、结构化 `entries`（`name`、`type=file|directory|symlink|other`、`path`、`size?`、`permissions?`、`permissions_text?`、`mtime?`、`uid?`、`gid?`）、`total_entries`、`returned_entries`、`max_entries` 与 `truncated`。条目按“目录优先、名称大小写不敏感升序”稳定排序，并过滤 `.`/`..`。
- `sftp ls` 目标规则与 put/get 相同（`--host` 或 `--session` 之一；本机 shell 会话返回 `invalid_request`）；默认上限 500、最大 5000；`--list-timeout-ms` 控制本次列目录总超时（100–300000 ms，默认 15000 ms；与全局 IPC `--ipc-timeout-ms` 分开，显式设置时 CLI 自动为本地 IPC 调用额外留 5 秒宽限）。超限返回 `truncated=true` 且保留精确 `total_entries`；目录不存在映射 `not_found`、非目录/权限/协议错误分别映射既有错误码，超时映射 `timeout`。成功、dry-run 与失败均写入 `sftp.list` 审计（`resource_id` 为目标主机/会话，details 含路径、返回条数、是否截断与上限，不含文件内容）。
- `sftp ls --dry-run` 只校验目标、路径、上限与超时并返回 `SftpListPreview`（含 `dry_run=true`），不连接远端；`--json` 直接输出结构化响应。
- 目标必须是 `--host` 或 `--session` 之一；`--host` 新建独立 SSH 连接并打开 SFTP 子系统；`--session` 复用已有 SSH 会话连接，不影响 PTY shell。目标会话必须处于 `connected`；本机 shell 会话（`kind=local`）返回 `invalid_request`。
- 传输是流式分块的，不使用单个 IPC 大帧：`--chunk-bytes` 4096–4194304（默认读取设置 `transfer.chunk_size_bytes`，初始 32768）；`--max-bytes` 1–68719476736（默认读取 `transfer.max_file_bytes`，初始 536870912）；`--rate-limit-bps` 1024–10737418240。
- `--verify size|sha256`：默认读取 `transfer.verify_mode`（初始 `size`）。`size` 校验目标字节数；`sha256` 在传输期间计算 SHA-256 并在完成后重新读取目标文件比对，任何不一致返回 `integrity_mismatch`。
- **staging 与原子性**：非续传上传写 `<REMOTE>.skein-tmp-<pid>-<nonce>`，下载写 `<LOCAL>.skein-tmp-<pid>-<nonce>`，校验成功后安装到目标；取消或失败时清理临时文件。`--no-overwrite`（即 `overwrite=false`，默认允许覆盖）在目标已存在时返回 `conflict`。
- **断点续传**：`--resume` 使用固定 sidecar `<REMOTE>.skein-part` / `<LOCAL>.skein-part`；若 sidecar 已存在，先对源与 sidecar 的已有前缀重新计算 SHA-256 并比对，前缀不一致返回 `conflict`；取消时保留 sidecar，下次续传成功后安装并删除 sidecar。`--resume` 与 `--no-overwrite` 可组合，最终安装前仍检查目标冲突。
- 传输作为异步 operation（kind=`sftp.put`/`sftp.get`）运行，返回顶层 `operation_id`；默认等待终态，`--no-wait` 立即返回。`operation cancel` 可中断传输并清理/保留 staging 文件；`operation wait` 超时只影响等待请求，不自动取消传输。
- 传输期间发布 `sftp.progress` ephemeral 事件，并周期性更新 `operations.progress`；完成事件的 `Operation.result` 为 `SftpTransferResult`：
  `direction`、`host_id`/`session_id`、`local_path`、`remote_path`、`file_bytes`、`resumed_bytes`、`transferred_bytes`、`sha256`、`verified_by`、`chunk_size_bytes`、`duration_ms`、`completed_at`。
- `--dry-run` 只校验参数、目标与本地文件/目录（上传还返回 `local_size_bytes`），不连接远端、不创建 operation；`--idempotency-key` 将首次返回的 `Operation` 句柄缓存为幂等结果。
- `--recursive` 用于目录传输：`put` 遍历本地目录并映射到远端根目录，`get` 遍历远端目录并映射到本地根目录，已有目录合并；保留空目录，不跟随本地或远端符号链接/特殊文件（遇到时返回 `validation_failed`）。`get` 在本地映射前要求远端 entry 名是单一普通路径组件（拒绝空、`.`/`..`、`/`、`\`、`:`、NUL），并校验目标路径仍位于本次本地根目录内，防止恶意 SFTP 服务端路径穿越。上传按相对路径调用 `sftp.mkdir` 幂等创建远端目录（daemon 新 RPC，可重复调用），再逐文件启动 `sftp.put`/`sftp.get` operation 并等待完成；`--max-bytes`、`--verify`、`--resume`、`--no-overwrite`、`--rate-limit-bps` 按文件生效，`--wait-timeout-ms` 作用于每个文件。递归模式不支持 `--dry-run`、`--no-wait`、`--idempotency-key`。`--json` 的标准 Response `result` 包含 `direction`、`local_root`、`remote_root`、`files`、`directories`、`transferred_bytes` 与逐文件 `results[]`；人类模式按文件列出并在末尾汇总。
- 传输失败/取消时 operation 终态为 `failed`/`cancelled`；`skein sftp` 默认等待后返回 `ok=true` 的终态 `Operation`（退出码 0），自动化必须检查 `result.status` 与 `result.error`。参数或本地文件校验失败在启动阶段直接返回错误码。

### 2.12 设置管理

```bash
skein settings list
skein settings get <KEY>   # 别名：show
skein settings set <KEY> (<VALUE_JSON> | --file <PATH|->)
```

- `settings list` 返回所有 schema 项的 `{key,value,default_value,is_default,sensitive,description,updated_at}`；`settings get` 对未持久化项返回默认值且 `is_default=true`，未知 key 返回 `not_found`。
- `VALUE_JSON` 必须是合法 JSON 标量/对象（例如 `65536`、`"sha256"`、`true`、`null`）；`--file -` 从 stdin 读取。
- 当前 schema：

| 键 | 默认 | 约束 |
| --- | --- | --- |
| `transfer.max_file_bytes` | `536870912` | 1–68719476736 |
| `transfer.chunk_size_bytes` | `32768` | 4096–4194304 |
| `transfer.verify_mode` | `"size"` | `"size"` 或 `"sha256"` |
| `events.retention_max_rows` | `10000` | 100–10000000 |
| `events.retention_max_age_hours` | `168` | 0–87600（0 表示不按时间清理） |
| `audit.retention_max_rows` | `50000` | 100–10000000 |
| `forward.traffic_retention_max_rows` | `50000` | 100–10000000 |
| `forward.traffic_retention_max_age_hours` | `168` | 0–87600（0 表示不按时间清理） |
| `forward.traffic_sample_interval_s` | `10` | 1–3600 |
| `diagnostics.log_tail_lines` | `200` | 10–5000 |
| `proxy.default_credential_ref` | `null` | 敏感项：只接受 `null` 或 `cred_<32 hex>`，且必须引用 `proxy_password` 凭据 |
| `vault.dek_rotate_interval_days` | `30` | 0–3650；0 关闭凭据 DEK 自动轮换 |
| `vault.kek_rotate_interval_days` | `90` | 0–3650；0 关闭保险库 KEK 自动轮换 |

- 任意设置值中出现 `password`/`secret`/`token`/`private_key`/`passphrase` 等敏感字段时以 `validation_failed` 拒绝；敏感设置只保存 `credential_ref`，秘密必须经 `skein credential import` 写入保险库。
- 成功写入产生 `settings.updated` 持久事件（payload 含 `key`、`value`、`previous_value`、`item`），并写入审计；`settings.set` 支持 `--dry-run` 与 `--idempotency-key`；重启后保持。
- 设置变更立即影响对应行为：`transfer.*` 作为 SFTP 默认值（请求显式参数优先）；`events.retention*`/`audit.retention_max_rows`/`forward.traffic_retention_*` 在 daemon 启动、设置变更与 60 秒维护任务（事件回放前亦会清理事件）触发清理；`forward.traffic_sample_interval_s` 控制转发流量历史最小采样间隔；`diagnostics.log_tail_lines` 控制诊断日志摘要条数。

### 2.13 审计查询与导出

```bash
skein audit list [--method M] [--resource-type T] [--resource-id ID] \
                [--outcome success|failure|replayed|dry-run] [--actor A] \
                [--request-id REQ_ID] [--since RFC3339] [--until RFC3339] \
                [--limit N] [--offset N]
skein audit export [同上过滤项] [--output <PATH|->] [--limit N]
```

- `audit list` 默认 `limit=50`，范围 1–5000，按 `ts DESC, id DESC` 返回 `AuditList { items,total,limit,offset }`；`--request-id` 必须是合法 `req_<32 hex>`，`--since/--until` 必须是 RFC3339 且 `since <= until`。
- `audit export` 以 1000 条/页循环读取并在无显式 `--until` 时固定为导出开始时刻，避免并发新审计导致分页漂移；输出为 **严格 NDJSON**（每行一条 `AuditRecord`），`--output` 写临时文件后原子安装，`--limit` 限制总导出条数（默认全部）。
- 所有返回与导出记录都经过 `skein-core::redaction`：递归将敏感字段（`password`/`secret`/`token`/`private_key`/`passphrase`/`authorization`/`cookie`/`api_key` 及 `_password`/`_secret` 等后缀）替换为 `"[REDACTED]"`，并清洗 PEM 私钥块与 `scheme://user:password@` URI；`credential_ref`、`idempotency_key` 等非秘密标识保留。
- 导出文件权限由创建时 umask/Windows 目录 ACL 约束；导出操作本身不记录秘密。

### 2.14 诊断

```bash
skein diagnose [--json]
```

- 调用 `system.diagnose`，返回 `Diagnosis`：产品/版本/协议范围、daemon（PID/uptime/连接数/运行操作数/脱敏端点）、数据库（脱敏路径、schema、journal、外键、大小与表计数）、凭据后端（backend/available/description，不含凭据内容）、事件（latest/oldest/retained/保留策略/subscribers）、能力集与最近脱敏日志摘要。
- 路径中的用户主目录前缀替换为 `~`；最近日志来自 daemon 内存环形缓冲（最多 512 条），写入前经过统一文本脱敏（包含 PEM、URI 密码与 `password=`/`token=` 等片段）。
- `skein diagnose --json` 输出标准 `Response` 信封；诊断不读取或输出凭据密文、令牌或秘密。

### 2.15 虚拟局域网与节点

```bash
skein network status
skein network direct-mode auto|relay-only
skein network test --coordination-url <URL> [--relay-url <URL>] \
  [--failover-coordination-url <URL>]... [--failover-relay-url <URL>]... \
  [--ca-file <PEM>] [--network-id <NET_ID>] [--timeout-ms MS]
skein network connect --network-id <NET_ID> --node-name <NAME> \
  --coordination-url <URL> [--relay-url <URL>] [--ca-file <PEM>] \
  [--failover-coordination-url <URL>]... [--failover-relay-url <URL>]... \
  [--token <TOKEN> | --token-file <PATH> | --token-stdin] \
  [--interface-name <IF>] [--listen-port <PORT>] [--relay-only] [--no-tun] \
  [--service-proxy <tcp|udp>:<VIP_PORT>=<LOOPBACK_PORT>]... \
  [--node-id <NODE_ID>]... [--group <NAME>] \
  [--server-url <ADMIN_URL> --admin-cert-file <PEM> \
   --admin-key-file <PEM> --admin-ca-file <PEM>] \
  [--auto-connect] [--no-wait] [--wait-timeout-ms MS]
skein network disconnect
skein network nodes --server-url <ADMIN_URL> --admin-cert-file <PEM> \
  --admin-key-file <PEM> --admin-ca-file <PEM> --network-id <NET_ID>
skein network group create --server-url <ADMIN_URL> --admin-cert-file <PEM> \
  --admin-key-file <PEM> --admin-ca-file <PEM> --network-id <NET_ID> \
  --name <NAME> [--node-id <NODE_ID>]... [--all-nodes]
skein network group list --server-url <ADMIN_URL> --admin-cert-file <PEM> \
  --admin-key-file <PEM> --admin-ca-file <PEM> --network-id <NET_ID>
skein network group update <GROUP_ID> --server-url <ADMIN_URL> \
  --admin-cert-file <PEM> --admin-key-file <PEM> --admin-ca-file <PEM> \
  --network-id <NET_ID> [--name <NAME>] [--node-id <NODE_ID>]... \
  [--clear-nodes] [--all-nodes | --explicit-nodes] [--revision N]
skein network group delete <GROUP_ID> --server-url <ADMIN_URL> \
  --admin-cert-file <PEM> --admin-key-file <PEM> --admin-ca-file <PEM> \
  --network-id <NET_ID> [--revision N]
skein network token create --admin-url <URL> --admin-cert-file <PEM> \
  --admin-key-file <PEM> --admin-ca-file <PEM> --network-id <NET_ID> \
  [--tenant-id default] [--node-name <NAME>] [--ttl-seconds 600]

skein node list
skein node enroll --network-id <NET_ID> --node-name <NAME> \
  --coordination-url <URL> [--ca-file <PEM>] \
  [--failover-coordination-url <URL>]... \
  [--token <TOKEN> | --token-file <PATH> | --token-stdin]
skein node deploy --host-id <HOST_REF> --network-id <NET_ID> --node-name <NAME> \
  --coordination-url <URL> [--relay-url <URL>] --ca-file <PEM> \
  [--failover-coordination-url <URL>]... [--failover-relay-url <URL>]... \
  --agent-binary <PATH> [--token <TOKEN> | --token-file <PATH> | --token-stdin] \
  [--service-mode systemd-user|systemd-system|user-process|files-only] \
  [--remote-bin-dir <DIR>] [--relay-only] [--no-tun] [--force-install] \
  [--single-binary] \
  [--no-wait] [--wait-timeout-ms 60000]
skein node install-command --network-id <NET_ID> --node-name <NAME> \
  --coordination-url <URL> [--relay-url <URL>] [--ca-file <PEM>] --token <TOKEN> \
  [--failover-coordination-url <URL>]... [--failover-relay-url <URL>]... \
  [--platform linux|windows] [--agent-binary skein-agent]
skein node agent-export --network-id <NET_ID> --node-name <NAME> \
  --coordination-url <URL> [--relay-url <URL>] --ca-file <PEM> \
  [--token <TOKEN> | --token-file <PATH> | --token-stdin] \
  [--failover-coordination-url <URL>]... [--failover-relay-url <URL>]... \
  [--agent-binary <PATH>] [--output-dir <DIR>] [--relay-only] [--no-tun] \
  [--service-proxy <tcp|udp>:<VIP_PORT>=<LOOPBACK_PORT>]...
skein node revoke --admin-url <URL> --admin-cert-file <PEM> \
  --admin-key-file <PEM> --admin-ca-file <PEM> --node-id <NODE_ID>

skein vip list
```

- `network status`：`--json` 返回完整 `NetworkStatus` 实时快照，包含当前服务器地址/角色、故障切换端点列表（`server.failover_coordination_urls`/`failover_relay_urls`，当前活跃端点位于 `coordination_url`）、`direct_mode`（`auto`/`relay_only`）、运行时状态（`disconnected`/`enrolling`/`connecting`/`connected`/`reconnecting`/`failed`）、本地节点、虚拟网卡与路由（`virtual_interface.present` 表示 TUN/Wintun 是否就绪）、节点列表、`mesh_group`（最近一次小网组名/成员/all_nodes）、每个对端路径（`connecting`/`direct`/`relayed`/`unreachable`）与指标、中继会话/配额（不含票据）、内嵌节点 `service_proxies`（状态、计数与 `last_error`）、汇总与事件 `seq`。默认人类输出契约要求为文本摘要（`Network:`、`runtime:`、`seq:`、`Local node:`、`Virtual interface:`、`Summary:` 与逐 peer 路径行），不得退化为原始 JSON。
- `network direct-mode auto|relay-only`：同步切换本地 peer 路径策略并持久化到 `network_configs`，返回更新后的 `NetworkStatus`；`relay-only` 强制中继并关闭直连，`auto` 允许重新探测/升级直连。支持 `--dry-run`（返回当前快照 + `dry_run=true`、`requested_direct_mode`）。不接受幂等键。
- `network test`：通过匿名 TLS/QUIC 探测协调服务器的 `server.info`（公开网络 ID、网络名称、服务器角色与协议范围），返回 `NetworkTestResult`（`ok`、实际命中的 `coordination_url`、`network_id`/`network_name`、角色、版本、协议范围、延迟与备注）。支持主/备用协调端点与 `--ca-file`（或使用已保存的本地 CA）；`--network-id` 可选，用于核验服务器归属。`--timeout-ms` 是本子命令的探测超时，与全局 `--ipc-timeout-ms` 独立。中继地址只做语法校验，实际中继可达性在连接时验证；支持 `--dry-run`（仅校验 URL/CA/超时并返回预览，不访问网络）。
- `network connect`：对应异步操作 `network.connect`；默认等待至终态并输出最终 `Operation`（`result` 为 `NetworkStatus`），`--no-wait` 立即输出 `Operation` 句柄供 `operation wait/get/cancel` 使用。只有调用该命令才 enroll/创建 TUN（GUI/CLI 默认只保存服务器配置，不会自动建虚拟局域网）。可重复的 `--service-proxy <tcp|udp>:<VIP_PORT>=<LOOPBACK_PORT>` 为 daemon 内嵌节点配置显式目标侧白名单，启用项要求 TUN，并持久化到 `network_configs.service_proxies_json`（schema v9）；`--auto-connect` 使 daemon 重启后自动重连并恢复故障切换端点及该白名单。`--no-tun` 仅供诊断/测试，`--relay-only` 强制中继。`--failover-coordination-url` / `--failover-relay-url` 可重复传入，按主端点优先、备用端点顺序轮询；连接成功、排水事件或 `hello`/`peer.sync` 下发的目录会自动补充候选端点。支持 `--dry-run` 与 `--idempotency-key`。
- `network connect` 多选小网：可重复 `--node-id`（1..N，最多 256 个节点含本机）选择参与节点，`--group` 可选（未指定时由本机+所选节点派生稳定名 `mesh-<12hex>`）。携带选择时必须同时提供 `--server-url` 与 Admin mTLS 的 `--admin-cert-file`/`--admin-key-file`/`--admin-ca-file`；daemon 先经 admin `node.list` 校验节点存在，再创建/更新成员恰好为“本机+所选节点”的组，随后启动数据面。未选节点不参与、收不到该组 peer；Admin 文件只用于本次 RPC，不写入 DB/审计/事件/日志。旧模式（不传 `--node-id`/`--group`）完全兼容，只上线等待，不隐式加入全网；需要旧式全网互通时由管理员显式创建 `--all-nodes` 组。`--dry-run` 不 enroll、不消费令牌、不调用 admin group 写入。
- `network nodes`（别名 `server-nodes`）：经 daemon 的 `network.server.nodes` 使用 Admin mTLS 调用服务端 `admin.node.list`，返回 `NetworkServerNodeList { network_id, items[] }`，每项仅含 `node_id`、`node_name`、`online`、`virtual_ip`（按在线优先/名称排序）；普通节点证书或错误 `network_id` 被拒绝。
- `network group create|list|update|delete`：经 daemon 的 `network.group.*` 调用服务端 Admin mTLS `admin.group.*`；组按 `network_id` 隔离，名称大小写不敏感唯一，`--node-id` 为显式成员，`--all-nodes` 创建/切换管理员显式全量组（保留旧式全网互通），更新使用 `--revision` 乐观锁与 `--clear-nodes`/`--explicit-nodes`。组管理仅 Admin CA 客户端可调用，普通节点/访客被拒；变更后服务端清理跨组待配对中继并向在线节点广播 `peer.update`，Agent 断开已移出组的 peer。支持 `--dry-run`（不调用远程 admin 写接口），不支持幂等键与 `batch`。
- GUI 与 CLI 共用同一套 daemon RPC：GUI 服务器步骤只测试连通性并读取节点目录（`network.server.nodes` 与 `network.group.list`），默认不 enroll、不建 TUN、不分配本机 IP；用户在连接步骤多选 1..256 个节点（含本机）并点击确认后，才以 `selected_node_ids`/`network_group` 调用 `network.connect`。`skein network nodes`/`group` 是同一流程的脚本入口。
- 服务器配置列表与一键部署（`network.server.list/create/update/delete/deploy`）当前由 daemon RPC / GUI 提供，本批次不新增 CLI 子命令。`network.server.deploy` 通过已有 SSH 主机上传 Linux `skein-server` 并执行 `quickstart --json --background`，成功后自动保存服务器配置并返回连接参数；`skein network nodes` 可直接使用其返回的 Admin 文件路径与本地 SSH 隧道 Admin URL。
- `network disconnect`：同步停止本地节点、清理虚拟网卡/路由并清除 `auto_connect`，返回 `NetworkStatus`；支持 `--dry-run`，不接受幂等键。
- `network token create`：daemon 通过自部署服务器的 Admin mTLS 端点创建一次性短期令牌，返回 `NetworkTokenCreateResult { token_id, token, network_id, tenant_id, expires_at, max_uses }`。`token` 只在本次响应出现，不写 daemon 数据库/审计/日志；该方法不能出现在 `batch` 中（`invalid_request`）。`--token` 参数会进入 argv，调用方应优先使用 `--token-file` 或 `--token-stdin`。
- `node list`：返回 `NetworkNodeList`（本地节点 + 已知对端）；离线时仍返回已入网节点的本地快照。`vip list` 返回 `VirtualIpList`。
- `node enroll`：在本地完成一次性入网（不启动数据面），材料写入 `<data_dir>/network/`（`node.key` 0600、`node.crt`、`ca.crt`、`enrolled.json`）；支持 `--failover-coordination-url` 与 `--dry-run`。入网遇到排水/灰度 `unavailable` 时自动尝试下一个端点且不浪费一次性令牌。
- `node deploy`：对应异步操作 `node.deploy`（默认等待，`--no-wait` 返回句柄），复用 `host_id` 的 SSH/SFTP 连接。默认模式上传 `skein-agent`、配置、CA 与一次性令牌文件（0600），校验远端 SHA-256、enroll 后删除令牌，并按 `service-mode` 安装/启动；`--single-binary` 模式只上传单个 `skein-agent` 并通过 SSH stdin 传入一次性令牌，执行与 `node agent-export` 相同的 `run --token-stdin ... --background` 启动命令，不在远端落配置文件/脚本/令牌文件，结果 `single_binary=true` 且 `remote_config_path`/`remote_ca_path` 为空串。**平台约束**：单文件 SSH 部署目前仅支持 Linux 主机导出的 Linux Agent 部署到 Linux 目标；发起请求前按 ELF/PE 文件头校验待上传二进制必须为 Linux ELF（Windows PE 会以 `validation_failed` 明确拒绝，绝不把异构二进制上传并按 Linux 命令执行），连接后还会执行远端 `uname -s`，目标不是 Linux 时明确失败并提示使用匹配平台或跨平台安装命令；目标架构也需一致。`--service-mode files_only` 在单二进制模式下只上传并校验，结果 `started=false`（不启动 Agent）；其余模式在后台启动并返回 `started=true`。默认模式可携带 `--failover-coordination-url` / `--failover-relay-url` 及可重复 `--service-proxy <tcp|udp>:<VIP_PORT>=<LOOPBACK_PORT>`；`--single-binary` 同样写入启动参数。`service_proxies` 非空且启用 TUN 时 Agent 自动声明 `service-proxy` 能力。结果为 `NodeDeployResult`（远端二进制/配置/CA 路径、`binary_sha256`、`binary_bytes`、`installed`、`started`、`service_unit_path`、`single_binary`）。`--service-mode` 默认 `user-process`；支持 `--dry-run`（完整校验 CA/二进制及单二进制平台并计算本地 SHA-256，不建立连接）与 `--idempotency-key`。
- `node install-command`：同步生成正规 Agent 安装命令、服务单元/Windows 服务命令与卸载命令（`NodeInstallCommandResult`）；同一 `--service-proxy` 参数会写入生成的 `config.json` 的 `service_proxies` 白名单。服务单元与配置不含令牌，安装命令文本含一次性短期令牌，应按秘密处理。支持 `--dry-run`，不接受幂等键。
- `node agent-export`（别名 `agent-bundle`）：同步导出**单文件** Agent 并返回 `NodeAgentExportResult`。daemon 复用部署资产定位规则（显式 `--agent-binary` > `SKEIN_AGENT_BIN` > 与 daemon 同目录/`bin` > `PATH`），把单个 `skein-agent`（Windows 为 `skein-agent.exe`）复制到 `--output-dir`（必须为绝对路径）或默认用户下载目录；默认文件名为 `skein-agent.exe`/`skein-agent`，同名同内容复用，冲突时使用 `-2` 等后缀。Windows 导出前扫描待导出二进制必须含内嵌 `wintun.dll` 容器标记（标记后紧跟 `MZ`），未内嵌（例如未先运行 `scripts/fetch-wintun.ps1` 的 debug 构建）时以 `validation_failed` 明确拒绝且不写文件，避免产出不能启用虚拟局域网的“单文件”。返回文件路径、目录、大小、SHA-256、平台、实际解析到的 `ca_file`（用于 `node deploy --single-binary` 或后续连接）、`start_command`（含 `--server`、`--network-id`、`--node-name`、`--token`、`--ca-pem-base64`、可选 failover/`--data-dir`/`--no-tun`/`--relay-only`/`--service-proxy` 与 `--background`）、默认数据目录、日志与停止提示。不生成 ZIP、配置文件或安装脚本；`start_command` 是一次性令牌的唯一返回位置，**不写 DB/审计/日志/事件**、不接受幂等键且禁止进入 `batch`。支持 `--dry-run`（仅校验并返回目标路径/大小/SHA-256 预览，不复制文件、不返回令牌/命令）。
- `node revoke`：daemon 经 Admin mTLS 吊销节点，返回 `NodeRevokeResult { node_id, revoked, revoked_at }`；支持 `--dry-run` 与 `--idempotency-key`。
- 管理员凭据卫生：`--admin-key-file` 只指向本地文件，daemon 在单次调用中读取，不把文件内容、口令或证书文本写入 SQLite、审计、事件、操作结果或日志；审计仅保留 `network_id`/组名/成员数量/节点数量等非敏感元数据。
- 令牌解析顺序：`--token` > `--token-file` > `--token-stdin`；独立 `skein-agent` 额外支持环境变量 `SKEIN_ENROLL_TOKEN`（旧 `VELA_ENROLL_TOKEN` 为 deprecated 回退）。令牌是一次性且短期的，注册成功后即失效；daemon 不保存令牌明文，操作/幂等缓存仅保存请求指纹与响应。
- 单二进制 Agent 与后台运行（独立 `skein-agent`，无需配置文件）：
  ```bash
  # Linux：单文件 + 一条启动命令；默认数据目录 ~/.local/share/skein-agent
  ./skein-agent run --server quic://coord.example:7443 \
    --network-id net_... --node-name office-pc --token skein_enroll_... \
    --ca-pem-base64 <BASE64_CA_PEM> --background
  # Windows（PowerShell；"--background" 使用 DETACHED_PROCESS | CREATE_NO_WINDOW）
  skein-agent.exe run --server quic://coord.example:7443 --network-id net_... --node-name office-pc --token skein_enroll_... --ca-pem-base64 <BASE64_CA_PEM> --background
  ```
  `run` 的 `--config` 变为可选；无配置文件时用 `--server`/`--relay`/`--network-id`/`--node-name`/`--ca-file` 或 `--ca-pem-base64` 及可选 failover/接口/服务代理参数直接运行，已入网节点可省略 `--token`。Windows 构建在存在 `wintun.dll`（`SKEIN_WINTUN_DLL` 或 `crates/skein-gui/tauri-resources/wintun.dll`）时把 Wintun 0.14.1 与固定标记一起内嵌到二进制；release 构建缺少 DLL 会直接构建失败。首次启用 TUN 时释放到 `<data-dir>/runtime/wintun-<sha256前16位>.dll` 并以绝对路径 `LoadLibraryW` 加载，**不要求 exe 同目录有 wintun.dll**；debug 未嵌入时仅保留 sibling/搜索路径开发回退，且仅 Windows PE 单文件导出会被拒绝（Linux ELF 在 Windows 宿主导出按实际文件头判定为 `linux`，不做 Wintun 校验）。`--background` 的父进程立即返回（JSON：`event=background_started`、`pid`、`data_dir`、`log_file`、`pid_file`），子进程脱离控制台并把日志追加到 `<data-dir>/logs/agent.log`（Windows 默认 `C:\\ProgramData\\Skein\\Agent`，Linux 为上述默认目录），PID 写 `<data-dir>/agent.pid`；`skein-agent status [--config <file>|--data-dir <DIR>] [--json]` 查询运行/入网状态，`skein-agent stop [--data-dir <DIR>] [--timeout-ms 10000] [--json]` 通过 `<data-dir>/agent.stop` 优雅停止并在超时后强制结束；Windows 后台/前台子进程及 TUN PowerShell 配置全部使用 `CREATE_NO_WINDOW`（后台额外使用 `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`），不会闪控制台窗口。

### 2.16 P2P 服务转发

```bash
skein service list
skein service get <SERVICE_ID>
skein service create [--file <PATH|->] \
  --network-id <NET_ID> --name <NAME> --node-id <NODE_ID> \
  --protocol tcp|udp --remote-virtual-ip <IP> --remote-port <PORT> \
  [--loopback-port <TARGET_127_0_0_1_PORT>] \
  [--allowed-cidr <CIDR>]... [--denied-cidr <CIDR>]... \
  [--allowed-port <PORT>]... [--denied-port <PORT>]...
skein service update <SERVICE_ID> [--file <PATH|->] \
  [--name <NAME>] [--node-id <NODE_ID>] [--protocol tcp|udp] \
  [--remote-virtual-ip <IP>] [--remote-port <PORT>] \
  [--loopback-port <TARGET_127_0_0_1_PORT> | --virtual-ip-target] \
  [--allowed-cidr <CIDR>]... [--denied-cidr <CIDR>]... \
  [--allowed-port <PORT>]... [--denied-port <PORT>]... \
  [--revision N]
skein service delete <SERVICE_ID> [--revision N]

skein forward list
skein forward get <FORWARD_ID>
skein forward create [--file <PATH|->] \
  --name <NAME> --service-id <SERVICE_ID> --local-port <PORT> \
  [--bind-address 127.0.0.1] [--max-connections 128] \
  [--idle-timeout-ms 300000] [--allow-non-loopback]
skein forward update <FORWARD_ID> [--file <PATH|->] \
  [--name <NAME>] [--service-id <SERVICE_ID>] [--bind-address <IP>] \
  [--local-port <PORT>] [--max-connections N] [--idle-timeout-ms MS] \
  [--allow-non-loopback] [--revision N]
skein forward delete <FORWARD_ID> [--revision N]
skein forward start <FORWARD_ID>
skein forward stop <FORWARD_ID>
skein forward status [FORWARD_ID]
skein forward history [FORWARD_ID] [--since <RFC3339>] [--until <RFC3339>] [--limit <N>]
```

- 命名空间严格分离：`service` 定义目标（`svc_`，`network_id`、`node_id`、协议、目标虚拟 IP/端口与 `TargetPolicy`）；`forward` 定义本机监听（`fwd_`，`service_id`、`bind_address`、`local_port`、`enabled`、`status`、`max_connections`、`idle_timeout_ms`、`allow_non_loopback`、`revision`）。`forward` 创建/更新时复制 service 的目标快照，之后 service 修改不影响已存在 forward；仍被引用时删除 service 返回 `conflict`（`details.reason=service_in_use`、`details.references` 列出 forward ID）。
- 目标绑定 `target_binding` 默认 `{"mode":"virtual_ip"}`（目标服务监听 VIP 或受控 `0.0.0.0`）；`--loopback-port <PORT>` 设置 `{"mode":"loopback_proxy","loopback_port":<PORT>}`，表示目标服务只监听目标机 `127.0.0.1:<PORT>`，由目标 Agent 在 `<VIP>:<remote-port>` 显式代理并转发；`--virtual-ip-target` 切回默认模式。`ForwardSpec` 同步保存 `target_binding` 快照；`forward start` 对 `loopback_proxy` 额外要求目标节点声明 `service-proxy` 能力，否则返回 `unavailable`（`details.reason=target_service_proxy_unavailable`）。数据面仍连接 VIP，不新增网卡、路由、打洞或中继。
- `service create/update` 完整校验目标：`remote_virtual_ip` 必须是虚拟网段内 IPv4，与 `node_id` 当前虚拟 IP 一致且不能是本地节点；`TargetPolicy.allowed_cidrs` 为空表示默认仅虚拟网段，`denied_*` 优先于 `allowed_*`。地址或端口被策略拒绝返回 `permission_denied`（退出码 4），`details.reason` 为 `target_address_denied`、`target_address_not_allowed`、`target_port_denied`、`target_port_not_allowed` 或 `target_outside_virtual_network`。名称在 network 内大小写不敏感唯一（`conflict`）。
- `forward create` 仅创建并持久化停止态配置，不自动启动；默认 `bind_address=127.0.0.1`。`--bind-address` 为非回环地址时必须同时传 `--allow-non-loopback`，否则返回 `validation_failed`（`details.reason=non_loopback_bind_requires_confirmation`）；显式允许的绑定会写入审计。创建时先检查 SQLite 配置冲突（`details.reason=local_port_conflict`、`existing_forward_id`），再检查 OS 端口占用（`details.reason=local_port_in_use`），均返回 `conflict`（退出码 5）。
- `forward start` 仅在网络已连接、本地虚拟网卡存在且虚拟网段路由已安装、目标节点在线且声明 `tun` 能力（`loopback_proxy` 还须声明 `service-proxy`）、目标虚拟 IP 匹配、peer 路径为 `direct` 或 `relayed` 时绑定监听并进入 `active`；否则返回 `unavailable`（`details.reason=network_not_connected|virtual_interface_unavailable|target_peer_offline|target_tun_unavailable|target_service_proxy_unavailable|peer_path_connecting` 等）且保持 `stopped`。`forward stop` 释放本地端口并设置 `enabled=false`；start/stop 不推进配置 `revision`。
- `forward update` 支持修改名称、所属 service、监听地址/端口、并发/空闲限制与回环确认；运行中更新会原子重启本地监听，新配置绑定失败时恢复旧监听并返回错误，数据库保持旧定义。`--revision` 缺省时 CLI 自动读取当前 revision；并发修改返回 `conflict`（含 `current_revision`）。
- `forward list` 返回 `ForwardList { items: ForwardView[] }`；`forward get` 返回 `ForwardView`；`forward status [ID]` 返回 `ForwardStatusSnapshot { id?, items, seq, updated_at }`，`seq` 与 `event_log` 对齐。`ForwardView` 在 `ForwardSpec` 字段基础上展开 `stats`（`connections_active/total/rejected`、`bytes_sent/received`、`datagrams_sent/received`、`last_connect_latency_ms?`、`last_error?`）与 `peer_path?`。
- `forward history [FORWARD_ID]` 调用 `forward.traffic.history`，返回 `ForwardTrafficHistory { forward_id?, items, retention{max_rows,max_age_hours,sample_interval_s}, truncated }`；`items` 为 `ForwardTrafficSample[]`（`forward_id`、`service_id`、`node_id`、`path?`、`stats`、`sampled_at`），按 `sampled_at` 升序返回最近 `limit`（默认 200、最大 5000）条匹配样本，`truncated=true` 表示还有更早记录。`--since`/`--until` 为 RFC3339 闭区间过滤。历史由 daemon 对运行中转发按 `forward.traffic_sample_interval_s` 周期落库（停止/降级/删除前补写最后一笔）；`forward.traffic` 事件仍是实时 ephemeral 流。
- 状态机与自动恢复：`stopped`/`starting`/`active`/`degraded`/`failed`。对端离线或路径不可达时 `active -> degraded` 并关闭监听；网络断开/虚拟网卡不可用/启动失败进入 `failed` 并关闭监听。`enabled=true` 的转发在路径或网络恢复后自动重新绑定；direct↔relay 切换保留监听、不要求重建，已有 TCP 连接依赖内核重传继续（若中断超过 TCP 超时需客户端重连）。
- dry-run 与幂等：`service.create/update/delete`、`forward.create/update/delete/start/stop` 支持 `--dry-run`（返回完整校验后的预览，不写库/不绑定端口/不发事件）和 `--idempotency-key`（同 key 同请求返回 `meta.idempotent_replay=true`）。`--file -` 从 stdin 读取 JSON 对象；未知字段由 daemon 拒绝（`invalid_request`）。

## 3. 结构化输出

### 3.1 RPC 成功/失败响应（`--json`）

与 `ipc-contract.md` §4.2 一致。自动化应判断：

1. 进程退出码；
2. stdout JSON 的 `ok`；
3. 失败时读取 `error.code`（稳定）与 `error.retryable`（是否安全重试）；
4. 写操作重试时检查 `meta.idempotent_replay`；
5. 不根据 `error.message` 文本做分支判断。

### 3.2 异步操作结果

`host.test_connection`、`exec.start`、`sftp.put/get`、`network.connect`、`node.deploy` 与 `operation.*` 的 `result` 是 `Operation`：

```json
{
  "id": "op_0193...",
  "kind": "host.test_connection",
  "status": "succeeded",
  "resource_id": "host_0193...",
  "progress": 1.0,
  "message": "reachable",
  "result": { "reachable": true, "target": "10.0.0.10:22", "latency_ms": 8 },
  "created_at": "2026-12-21T09:30:00.000Z",
  "started_at": "2026-12-21T09:30:00.010Z",
  "finished_at": "2026-12-21T09:30:00.018Z"
}
```

`exec` 完成后的 `Operation.result` 为 `ExecResult`：

```json
{
  "host_id": "host_0193...",
  "exit_status": 7,
  "stdout": "out",
  "stderr": "err",
  "stdout_bytes": 3,
  "stderr_bytes": 3,
  "stdout_truncated": false,
  "stderr_truncated": false,
  "truncated": false,
  "duration_ms": 42,
  "encoding": "utf-8",
  "route": ["direct", "jump:host_0193..."]
}
```

`route` 仅在非空时出现，按连接顺序列出 `direct`、`proxy:socks5`、`proxy:http_connect` 与 `jump:<HOST_ID>`；`--session` 目标复用会话连接时不保证包含 route。

代理/跳板主机的 `host.test_connection` 结果示例：

```json
{
  "reachable": true,
  "authenticated": true,
  "target": "127.0.0.1:22",
  "host_id": "host_0193...",
  "latency_ms": 12,
  "route": ["direct", "jump:host_0193..."],
  "host_key_fingerprint": "SHA256:..."
}
```

若连接/认证失败，operation 仍为 `succeeded`，`result.reachable=false`、`result.authenticated=false`，并带 `error_code`、`error`、`timed_out`、`retryable`、`details` 供自动化判断；失败不会伪装为 `route`。

`sftp.put/get` 完成后的 `Operation.result` 为 `SftpTransferResult`：

```json
{
  "direction": "put",
  "host_id": "host_0193...",
  "local_path": "/tmp/artifact.bin",
  "remote_path": "/tmp/artifact.bin",
  "file_bytes": 1048576,
  "resumed_bytes": 0,
  "transferred_bytes": 1048576,
  "sha256": "9f86d081884c7d659a2feaa0c55ad015...",
  "verified_by": "sha256",
  "chunk_size_bytes": 32768,
  "duration_ms": 183,
  "completed_at": "2026-12-21T09:30:00.000Z"
}
```

`sftp.progress` ephemeral 事件示例：

```json
{
  "operation_id": "op_0193...",
  "direction": "put",
  "host_id": "host_0193...",
  "local_path": "/tmp/artifact.bin",
  "remote_path": "/tmp/artifact.bin",
  "transferred_bytes": 524288,
  "total_bytes": 1048576,
  "percent": 50.0
}
```

`session.output` 事件 payload：

```json
{
  "session_id": "ses_0193...",
  "seq": 12,
  "offset": 4096,
  "bytes": 512,
  "encoding": "utf-8",
  "data": "decoded terminal output chunk"
}
```

若服务端为控制事件速率丢弃了部分待发块，下一个事件会附加 `gap_bytes` 表示跳过字节数；客户端可据 `offset`/`gap_bytes` 回退 `session read` 补齐。

### 3.3 人类可读模式

默认不带 `--json` 时：

- `host list`、`group list`、`operation list` 输出对齐的表格；
- `host get/create/update`、`group get/create/update`、`operation get/wait/cancel/kill/logs` 输出关键字段；`exec` 操作额外分行显示 exit status、耗时与 stdout/stderr；`exec --quiet/--raw` 仅转发远端 stdout/stderr；多 host exec 按 `Host: <ref> (<host_id>)` 分组；
- `health` 与 `status` 文本显示实际 `Endpoint:`；`status` 末尾显示 `Hosts:` 与 `Sessions:` 计数；`audit list` 的时间戳列按完整 RFC3339 宽度自适应，不截断；
- `credential` 输出元数据（不输出秘密）；`session list` 输出目标（SSH `user@host:port` 或本机 `local:<shell>`）/状态/PTY/输出 offset 表，`session get/open/resize/close` 显示 `Kind`、SSH `Host` 或本机 `Shell`；`session read` 原样输出解码文本并把 `next_offset:` 写到 stderr；
- `network status` 输出文本摘要；`network status/list`、`node list`、`vip list` 输出节点/路径/虚拟网卡摘要表；`node install-command` 分行输出安装命令、服务定义与卸载命令；`network token create`、`node agent-export` 与 `node deploy` 仅输出必要结果且不打印私钥；`node agent-export` 的启动命令含一次性令牌，只应输出到调用方本次响应；
- 错误写 stderr，退出码与 JSON 模式一致；
- 不输出 ANSI 转义序列，便于重定向与日志采集。

## 4. 文件与 stdin 输入

- `--file -` 从 stdin 读取完整 JSON；其他路径按本地文件读取。
- 读取/JSON 解析错误在本地返回 `invalid_request`（退出码 2），不连接 daemon。
- `host create --file` 要求 JSON 对象（`HostCreate`）；`host update --file` 要求 JSON 对象（`HostPatch`，不含 `id`/`expected_revision`）；`batch --file` 要求数组或含 `operations` 的对象。
- `credential import` 只从 stdin 读取秘密，不提供 `--password`/`--private-key` 或秘密文件路径参数；推荐交互输入或从权限 0600 的私有管道重定向。不要通过 argv/env 传递明文秘密。
- `session send --file -` 从 stdin 读取 UTF-8 终端输入（**不**按 JSON 解析）；`--file PATH` 读取本地 UTF-8 文本。

## 5. 幂等与 dry-run 语义

### 5.1 幂等键

- 作用域：单个 daemon 数据目录的全局命名空间；不同方法共用同一表，同一 key 用于不同方法会返回 `idempotency_conflict`。
- 指纹：`SHA-256(method || 0x00 || canonical_json(params))`；对象键递归排序，数组顺序敏感；不包含 `request_id`、`dry_run` 与 `idempotency_key` 本身。
- TTL：24 小时；过期记录在下一次访问时清理。
- 相同 key + 相同 method + 相同指纹：返回首次结果，`meta.idempotent_replay=true`，不重复写库、不重复发事件。
- 相同 key + 不同指纹：`idempotency_conflict`（退出码 5）。
- 支持幂等键的方法：`host.create/update/delete/test_connection`、`group.create/update/delete`、`operation.cancel`、`batch.execute`、`credential.update/delete/rotate/import_bundle`、`session.open/resize/close`、`exec.start`、`network.connect`、`network.set_direct_mode`、`network.server.deploy`、`service.create/update/delete`、`forward.create/update/delete/start/stop`、`node.deploy`、`node.revoke`。只读方法、`credential.import`（避免保存秘密派生哈希）、`credential.export`（迁移口令/密文包）、`network.token.create`（令牌秘密）、`network.server.list/create/update/delete`、`network.server.nodes`、`network.group.create/update/delete`（携带本地/Admin 凭据路径或可变更远程状态，且不进入幂等缓存/`batch`）、`node.enroll`、`network.disconnect`、`node.install_command` 与 `session.send`（终端输入副作用）会拒绝幂等键（`invalid_request`）。
- 复用 `host.test_connection` / `exec.start` 的幂等键时返回首次创建的 `Operation` 句柄快照（`meta.idempotent_replay=true`），其状态可能仍是 `queued`；调用方应继续 `operation get/wait`。`skein exec --wait` 会把起始请求的重放标记透传到最终响应。
- 只对**成功完成**的请求保存结果；校验失败不会占用 key（可修正参数后重试，但同一 key 若先成功再改参数即为冲突）。

### 5.2 dry-run

- 写操作：完整执行参数解析与领域校验，生成预览（`host.create` 生成预览 ID，`host.update` 预览 `revision+1`，删除/取消只确认可执行），不写数据库、不发事件、不读写幂等记录。
- `host.test_connection --dry-run`：不创建操作，返回预览目标与超时。
- `exec --dry-run`：校验目标、命令长度、超时与输出上限，返回不含命令正文的 `ExecPreview`（`command_bytes`、编码等）。
- `credential.import --dry-run`：校验秘密格式并返回预览元数据/指纹，不写 vault/SQLite、不发事件。`session open/send/resize/close --dry-run` 返回对应预览或当前快照，不连接/不发送输入。
- `credential.rotate --dry-run`：解密/重加密校验但不写 vault/元数据；`credential.export --dry-run` 返回将导出的数量/ID 而不读取秘密；`credential.import-bundle --dry-run` 校验并解密包、返回映射/元数据预览但不写库。
- 网络/节点：`network test`、`network connect`、`network disconnect`、`network token create`、`node enroll`、`node deploy`、`node install-command`、`node agent-export`、`node revoke` 均支持 `--dry-run`，只做参数/本地文件校验并返回预览（`network connect` 含 `requires_enrollment`，`node deploy` 含二进制大小与 SHA-256，`node agent-export` 含目标路径/大小/SHA-256 且不含令牌与启动命令，`network test` 仅校验 URL/CA/超时），不启动运行时、不访问网络、不复制文件、不写操作/审计成功记录。
- 转发：`service create/update/delete`、`forward create/update/delete/start/stop` 与 `network direct-mode` 支持 `--dry-run`；返回将持久化的 `ServiceSpec` / `ForwardView` 预览（含生成 ID 与 revision）或当前 `NetworkStatus` 附加 `dry_run=true`，不写库、不绑定本地端口、不改变监听、不发事件/幂等记录。
- 读取方法：`dry_run` 只体现在 `meta.dry_run=true`，不改变行为。

## 6. 退出码

| 退出码 | 错误码类别 |
| --- | --- |
| 0 | 成功（含 batch 全部子项成功） |
| 1 | `internal` |
| 2 | `invalid_request`、`method_not_found`、`validation_failed`（以及 batch 首个失败子项为这些码） |
| 3 | `not_found`、`credential_not_found` |
| 4 | `unauthorized`、`auth_failed`、`permission_denied`、`host_key_unknown`、`host_key_mismatch` |
| 5 | `conflict`、`idempotency_conflict`、`operation_not_cancellable`、`integrity_mismatch` |
| 6 | `unavailable`（daemon 未运行/连接断开） |
| 7 | `timeout` |
| 8 | `cancelled` |
| 9 | `rate_limited` |
| 10 | `protocol_unsupported` |

## 7. AI 调用建议

1. 启动或确认 daemon 已运行（GUI 托盘或系统服务）；AI 调用 `skein --json health` 确认可用。
2. 优先使用 `--json` 与 `--idempotency-key`；根据退出码和 `error.code` 分支。
3. 长任务使用异步 operation：发起 → 得到 `operation_id` → 使用 `operation wait` 或订阅 `operation.*` 事件 → 必要时 `operation cancel`。
4. 需要实时同步或等待网络路径变化时，使用 `skein --json events --topic "..."` 长连接，读取 NDJSON。
5. 修改多个资源时使用 `skein batch --file -`，为每个写子项提供独立幂等键。
6. AI 只使用已存在的 `credential_ref`；不得调用 `credential import` 注入明文秘密（该入口面向用户本机单向注册）。
7. 对可能因自动读取 revision 而变化的更新重试，显式传入 `--revision`，避免幂等指纹变化。
8. 长命令使用 `skein exec --no-wait` 获取 `operation_id`，再 `operation wait/cancel`；终端交互使用 `skein session open` + `session send/read/resize/close`，实时同步可订阅 `session.*` 事件。

## 8. 兼容性规则

- 命令名、全局参数、JSON 字段、错误码与退出码属于公开契约；不兼容变更需提升 API 版本并在 `system.version` 中体现。
- 新增可选响应字段、新命令、新事件主题、新错误码（未改变既有码含义）属于向后兼容变更。
- 人类可读输出格式可能优化，自动化必须使用 `--json`。
- CLI 与 daemon 版本可以不同，只要 IPC 协议范围有交集；服务端在每次响应 `meta` 中返回自身版本与协议版本。
