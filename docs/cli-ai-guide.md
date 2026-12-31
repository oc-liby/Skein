# CLI 与 AI 操作指南

`skein` 是 Skein 的本地 CLI，也是外部 AI/自动化工具操作产品的唯一支持接口。它不会模拟 GUI 点击，也不会直接访问 SQLite；每次调用都通过本地 Unix Socket / Windows Named Pipe（WSL 场景可显式使用 `tcp://127.0.0.1:<port>` loopback TCP）连接**正在运行**的 `skein-daemon`，与 GUI 使用同一套 RPC 与事件流。

更完整的协议字段定义见 `docs/cli-contract.md`、`docs/ipc-contract.md` 和 `docs/event-replay.md`。

## 1. 前置条件

```bash
# 桌面端：启动 Skein 或点击“启动守护进程”
# 服务端/无头：systemctl --user start skein-daemon

skein --json health
skein --json version
```

如果 daemon 未运行：

- CLI 返回结构化错误 `{ "ok": false, "error": { "code": "unavailable", ... } }`；
- 退出码为 `6`；
- CLI 不会在后台偷偷启动 daemon（避免多个实例/数据目录歧义）。GUI 负责提供一键启动与状态提示。

## 2. 全局选项

```text
skein [--json] [--data-dir DIR] [--ipc ENDPOINT] [--ipc-timeout-ms N]
     [--dry-run] [--idempotency-key KEY] <command>
```

| 选项 | 说明 |
| --- | --- |
| `--json` | 输出结构化 JSON；错误也输出 JSON |
| `--data-dir` | 指定数据目录（与 GUI/daemon 保持一致） |
| `--ipc` | 指定 Unix socket 路径、Windows 命名管道名，或 WSL 使用的 `tcp://127.0.0.1:<port>` 回环端点；省略时客户端优先读取数据目录 `run/wsl-ipc.endpoint` 中 daemon 发布的端点，否则使用平台默认端点 |
| `--ipc-timeout-ms` | 单次本地 IPC 请求超时（默认 30000 ms；兼容旧名 `--timeout-ms`）。远端执行超时请用 `exec --exec-timeout-ms`；`network test --timeout-ms` 是该子命令独立的探测超时 |
| `--dry-run` | 只校验/预览，不持久化，不触发真实网络/SSH |
| `--idempotency-key` | 写操作幂等键（1–128 个安全 ASCII 字符；24 小时内同键同请求重放，不同请求返回 `idempotency_conflict`） |

## 3. JSON 输出与错误模型

成功响应：

```json
{
  "ok": true,
  "result": { "...": "资源、分页或操作对象" },
  "meta": {
    "server_version": "0.1.1",
    "protocol_version": 1,
    "duration_ms": 2,
    "dry_run": false,
    "idempotent_replay": false
  }
}
```

异步操作响应额外包含 `operation_id`：

```json
{
  "ok": true,
  "result": { "id": "op_...", "status": "running", "...": "..." },
  "operation_id": "op_...",
  "meta": { "...": "..." }
}
```

错误响应：

```json
{
  "ok": false,
  "error": {
    "code": "conflict",
    "message": "requested output offset 418 is beyond the latest offset 343",
    "retryable": false,
    "details": { "latest_offset": 343, "oldest_offset": 0 },
    "request_id": "req_..."
  },
  "meta": { "...": "..." }
}
```

自动化应分支于 `error.code` 与 `error.retryable`，不要匹配人类可读的 `message`。

### 3.1 错误码与退出码

| 错误码 | 退出码 | 典型场景 |
| --- | --- | --- |
| `invalid_request` / `method_not_found` / `validation_failed` | 2 | 参数、schema、URL/端口、时间/范围非法 |
| `not_found` / `credential_not_found` | 3 | 资源或 `credential_ref` 不存在 |
| `unauthorized` / `auth_failed` / `permission_denied` / `host_key_unknown` / `host_key_mismatch` | 4 | IPC 认证、SSH 认证/主机密钥、策略/文件权限拒绝 |
| `conflict` / `idempotency_conflict` / `operation_not_cancellable` / `integrity_mismatch` | 5 | 乐观锁、引用/名称/端口冲突、幂等键冲突、校验失败、已终态取消 |
| `unavailable` | 6 | daemon 离线、端点不可达、能力暂不可用（可按 `retryable` 重试） |
| `timeout` | 7 | 操作/网络/等待超时（可重试，注意幂等） |
| `cancelled` | 8 | 请求或操作被取消 |
| `rate_limited` | 9 | 背压/限流/配额耗尽（通常带 `details.retry_after_ms`） |
| `protocol_unsupported` | 10 | IPC/Agent/Server 协议版本不匹配 |
| `internal` | 1 | 内部错误（附 `request_id`，便于审计/诊断） |

## 4. 资源 ID 与引用

- 资源 ID 有稳定前缀：`host_`、`grp_`、`cred_`、`ses_`、`op_`、`svc_`、`fwd_`、`node_`、`net_` 等；
- 凭据只通过 `credential_ref` 引用；AI 永远只传引用，不传明文密码/私钥；
- 秘密写入使用 stdin 单向导入：

```bash
printf '%s' "$SSH_KEY" | skein --json credential import \
  --kind ssh-private-key --label "Prod key" --raw
# 输出只含 id/kind/label/fingerprint/created_at/updated_at，不回显秘密
```

## 5. 异步操作

长任务以 `operation_id` 返回并持久化：

```bash
op=$(skein --json --idempotency-key probe-1 host test host_xxx | jq -r .operation_id)
skein --json operation get "$op"
skein --json operation wait "$op" --wait-timeout-ms 30000
skein --json operation list --status running --limit 20
skein --json operation logs "$op"      # 仅 exec；完成后读取捕获的 stdout/stderr
skein --json operation kill "$op"      # cancel 的别名；仅未终态、可取消操作
```

状态：`queued` → `running` → `succeeded | failed | cancelled | interrupted`。daemon 崩溃/强杀并重启后，未完成操作会标记为 `interrupted`；AI 应重新提交而不是等待旧操作。

## 6. 事件订阅与实时同步

```bash
# 实时订阅（NDJSON 长连接；无过滤即全部事件）
skein --json events --topic "session.*" --topic "network.path.changed"

# 从游标补齐后转实时流（先订阅再回放，按 seq 去重）
skein --json events --after-seq 1234 --limit 100
```

- 持久事件有单调 `seq`，可 `event.replay` 补历史；缺口返回 `resync_required`，客户端应回退全量快照；
- 临时事件（`session.output`、`sftp.progress`、`forward.traffic`）`ephemeral=true`，不写入 SQLite，`seq` 使用高位区；
- GUI 使用相同的事件流与游标重放，所以 CLI/AI 改动会在 GUI 中实时出现；
- 对网络路径使用 `network.path.changed` / `network.node.state`，不要只轮询“是否连接”。

## 7. dry-run、幂等与批处理

```bash
# 预览创建，不写库
skein --json --dry-run host create --name Staging --hostname 10.0.0.9 --username deploy

# 幂等创建：网络抖动重试同一请求不会产生重复主机
skein --json --idempotency-key create-prod-web host create ...

# 批处理：file 为 BatchItem 数组，或 { "operations": [...], "stop_on_error": true }
skein --json batch execute --file batch.json --stop-on-error
```

批量项可各自带 `dry_run`/`idempotency_key`。禁止批处理的能力（例如生成注册令牌）会显式返回验证错误，避免敏感输出落到批处理结果中。

## 8. 核心操作示例

### 8.1 配置、连通性测试与导入导出

```bash
skein --json host list --search prod --tag web --group grp_xxx
skein --json host create --name "Prod Web" --hostname 10.0.0.10 --port 22 \
  --username deploy --credential-ref cred_xxx --host-key-policy strict
skein --json host test host_xxx --wait

skein --json host export --host host_xxx --output hosts.json
# --host / --hosts 也接受精确 name、hostname、tag 或显式 tag:vps
skein --json exec --host "VPS 43.161.223.60" --command "uname -a"
skein --json host export --host tag:vps --output vps-hosts.json
skein --json --dry-run host import hosts.json
skein --json host import hosts.json --conflict-policy rename
```

### 8.2 会话与终端

```bash
ses=$(skein --json session open host_xxx --cols 120 --rows 36 | jq -r .result.id)
skein --json session list
skein --json session send "$ses" --data "uname -a\n"
skein --json session read "$ses" --offset 0 --max-bytes 65536 --strip-ansi
skein --json session resize "$ses" --cols 160 --rows 44
skein --json session close "$ses"

# 本机 PTY shell（无需 host_id；Windows 默认 powershell.exe -NoLogo，Unix 默认 $SHELL 或 /bin/sh）
local_ses=$(skein --json session open --local --cols 120 --rows 36 | jq -r .result.id)
skein --json session list
skein --json session send "$local_ses" --data "echo local-ok\n"
skein --json session read "$local_ses" --offset 0 --max-bytes 65536
skein --json session resize "$local_ses" --cols 160 --rows 44
skein --json session close "$local_ses"

# 指定本机 shell、已存在工作目录与 shell 参数（参数放在 `--` 后）
skein --json session open --local --shell cmd.exe --cwd C:\work -- /C "echo local-ok"
```

本机会话 `kind=local`、`host_id` 为空、`shell` 记录实际 shell，不暴露主机凭据（`credential_ref` 为空），不写 `sessions` 崩溃恢复检查点；以 daemon 运行账户权限执行，管理员/系统服务 daemon 会继承高权限。`session send` 的换行按平台约定：Windows ConPTY 通常用 `\r\n`，Unix PTY 用 `\n`。本机会话不支持 `exec --session` 与 `sftp --session`（返回 `invalid_request`）。

### 8.3 非交互命令

```bash
skein --json exec --host host_xxx --command "systemctl is-active nginx"
skein --json exec --session "$ses" --command "df -h /"
skein exec --host "VPS 43.161.223.60" --command "printf out; printf err >&2" --quiet
skein exec --host ubuntu --shell-escape -- printf '%s\n' 'hello world'
skein --json exec --host ubuntu --detach --command "sleep 60"
skein --json exec --hosts tag:vps --command "uptime"
```

返回 `exit_status`、`signal`、`stdout`、`stderr`、`duration_ms`、`truncated`、`route` 等字段。同步 exec 的进程退出码会透传远端 0–255 退出状态，operation `failed/cancelled` 使用错误码约定（timeout=7、cancelled=8 等）；`--detach`/`--no-wait` 立即返回 0。`--quiet`/`--raw` 只输出远端 stdout/stderr，且不能和 `--json`、`--detach`、`--dry-run`、`--hosts` 同用；多 host 模式按 `Host: <ref> (<host_id>)` 分组（`--json` 为 `result.results[]`）。`-- <args...>` 默认保持 verbatim，只有 `--shell-escape` 才做 POSIX 单引号转义。
`--session` 目标必须是 `kind=ssh` 的已连接会话；本机 PTY 会话请直接在 shell 内执行命令，不要传给 `exec`/`sftp`。

### 8.4 SFTP

```bash
skein --json sftp ls --host host_xxx /var/log --max-entries 200 --list-timeout-ms 15000
skein --json sftp put --host host_xxx ./artifact.tar.gz /tmp/artifact.tar.gz \
  --verify sha256 --resume
skein --json sftp get --session "$ses" /var/log/app.log ./app.log --verify sha256
skein --json sftp put --host ubuntu --recursive ./dist /srv/app
skein --json sftp get --host ubuntu --recursive /srv/app ./downloads
```

`sftp ls` 返回规范化绝对路径与结构化 `entries`（`name`/`type`/`path`/`size`/`permissions`/`permissions_text`/`mtime` 等）、`total_entries`、`returned_entries`、`max_entries` 与 `truncated`；目录优先排序并过滤 `.`/`..`。`--max-entries` 上限 5000，`--list-timeout-ms` 控制本次列目录超时（默认 15000ms，与服务端总超时一致）；`--dry-run` 仅校验目标/路径/参数，不连接远端。`--recursive` 上传/下载目录并保留空目录，按相对路径映射根目录，不跟随 symlink；它逐文件使用现有 SFTP operation，因此不支持 `--dry-run`、`--no-wait`、`--idempotency-key`。

`skein status` 一条命令查看实际 IPC endpoint、daemon 健康、host 与 session 数量；`skein health` 也会显示实际 endpoint。`network status` 默认输出文本摘要，`--json` 返回完整快照；`audit list` 时间戳列不截断。

### 8.5 虚拟局域网与节点

```bash
skein --json network connect \
  --network-id net_xxx --node-name ops-laptop \
  --coordination-url quic://coord.example.com:7443 \
  --relay-url quic://relay.example.com:7444 \
  --enrollment-token "$ONE_TIME_TOKEN" \
  --ca-file ./ca.crt --auto-connect

skein --json network status
skein --json node list
skein --json vip list
skein --json node deploy --host-id host_xxx --agent-binary ./skein-agent \
  --network-id net_xxx --node-name edge-01 --coordination-url ... \
  --enrollment-token "$ONE_TIME_TOKEN" --ca-file ./ca.crt \
  --service-mode systemd-user
```

`network connect` 与 `node deploy` 是异步操作，可用 `operation wait/cancel`。正式 Agent 安装命令与卸载命令由 `skein node install-command` 生成，不以 C2 载荷形式设计。

### 8.6 P2P 服务/端口转发

```bash
skein --json service create --network-id net_xxx --name postgres \
  --node-id node_xxx --protocol tcp --remote-virtual-ip 10.88.0.7 \
  --remote-port 5432
# 目标服务仅监听 127.0.0.1:5432 时，目标 Agent 需先配置显式白名单：
# skein-agent run --config agent.json --service-proxy tcp:5432=5432
skein --json service create --network-id net_xxx --name postgres-loopback \
  --node-id node_xxx --protocol tcp --remote-virtual-ip 10.88.0.7 \
  --remote-port 5432 --loopback-port 5432
skein --json forward create --name local-pg \
  --service-id svc_xxx --bind-address 127.0.0.1 --local-port 15432
skein --json forward start fwd_xxx
skein --json forward status
skein --json forward history --limit 60
```

`service` 定义目标服务，`forward` 定义本机监听端口；两者复用虚拟局域网路径，不创建第二张网卡/默认路由。`--loopback-port` 设置 `target_binding={"mode":"loopback_proxy","loopback_port":5432}`，目标 Agent 须声明 `service-proxy` 能力（`skein node list` 可见），否则 `forward start` 返回 `target_service_proxy_unavailable`。

### 8.7 设置、审计、诊断与备份

```bash
skein --json settings list
skein --json settings set transfer.verify_mode '"sha256"'
skein --json audit list --method host.create --outcome success
skein --json audit export --output audit.ndjson
skein --json diagnose
python3 scripts/backup-data.py backup --data-dir <dir> --output backup.tar.gz
```

## 9. 给 AI 的调用建议

1. **先探测**：`skein --json health` → `skein --json version`，检查 `capabilities` 与方法列表，不要假设未声明能力。
2. **幂等**：所有写操作带稳定 `--idempotency-key`；遇到 `unavailable`/`timeout` 且 `retryable=true` 时用同一键重试。
3. **异步**：凡是返回 `operation_id`，优先 `operation wait` 或订阅事件，不要高频短轮询。
4. **凭据**：只使用 `credential_ref`；需要新建凭据时由受信任调用方通过 stdin 导入，AI 不保存明文。
5. **事件**：长任务订阅具体 topic；处理 `resync_required` 时重新拉取权威快照；输出流按 `offset` 断点读取。
6. **危险操作**：非回环绑定、覆盖导入、删除、设备/转发变更先 `--dry-run`，再结合 `--json` 的 `details`/审计确认。
7. **不要**依赖 GUI 点击、屏幕坐标、本地 SQLite 文件或未声明的内部路径。
8. **平台**：Linux 已完整验证；Windows 已验证 CLI、会话（含本机 PTY）、GUI、NSIS/MSI、命名管道权限与 Wintun 单机网卡流程，真实跨机 Wintun 数据面仍待实机验证；Skein 仅支持 Windows 与 Linux，不支持 macOS。详见 [跨平台兼容性](platform-compatibility.md)。
