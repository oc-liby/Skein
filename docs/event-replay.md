# 事件重放、保留策略与快照回退

本文定义 Skein 本地 IPC 事件流的游标语义、断线重连恢复方式与快照回退策略。实现位于 `skein-store::events`、`skein-daemon` 的 `event.replay` 分发逻辑，以及 `skein events --after-seq`。

## 1. 事件分类

- **持久事件**：写入 SQLite `event_log`，`EventEnvelope.seq` 为 `event_log.seq`（自增主键，重启后单调延续），`ephemeral` 省略或为 `false`。包括 `host.*`、`group.*`、`operation.*`、`network.node.state`、`network.path.changed`、`service.created/updated/deleted`、`service.proxy.state`（内嵌节点目标侧代理监听/错误/停止快照）、`forward.created/updated/deleted/state`、`session.status`、`session.resized`、`settings.updated`、`host.imported`；SFTP 传输的持久状态通过 `operation.*` 与 `operations` 表表达。
- **临时事件**：仅通过内存事件总线实时推送，不写入 `event_log`，`ephemeral=true`，`seq` 使用高半区（`>= 2^63`），不参与游标排序。当前为 `session.output`（payload 带会话内 `seq`/`offset`/`bytes`）、`sftp.progress`（payload 带 `operation_id`、`transferred_bytes`、`total_bytes`、`percent`）与 `forward.traffic`（payload 带 `forward_id`、当前 `path`、`ForwardStats`）。
- 临时事件不重放：`session.output` 的恢复依靠 `session.read` 读取环形缓冲；`sftp.progress` 只作进度提示，最终状态以 `operation.get/wait` 为准；`forward.traffic` 只作实时统计增量，最终状态与累计值以 `forward.status`/`forward.get` 为准；需要历史趋势时查询 `forward.traffic.history`（来自 daemon 周期落库的 `forward_traffic_samples`，不是事件重放）。

## 2. 游标与无缺口语义

客户端维护 `cursor` = **已处理的最大持久事件 `seq`**。初始连接使用 `after_seq=0`；重连时使用上次成功处理的 `seq`。

`event.replay` 请求：

```json
{
  "after_seq": 120,
  "topics": ["host.*", "operation.*"],
  "limit": 1000
}
```

返回：

```json
{
  "events": [ /* seq 严格递增，且 seq > after_seq */ ],
  "requested_after_seq": 120,
  "latest_seq": 260,
  "oldest_available_seq": 42,
  "next_after_seq": 220,
  "has_more": true,
  "resync_required": false
}
```

- `events` 只包含 `seq > after_seq` 且匹配 `topics` 的持久事件；`topics` 为空表示全部，支持精确主题与尾部 `*` 前缀。
- `limit` 默认 1000，范围 1–5000；`has_more=true` 时用 `next_after_seq` 继续翻页，直到 `has_more=false`。
- **订阅先于回放**：客户端必须先建立实时订阅（`event.subscribe`），再调用 `event.replay`。这样回放窗口之后产生的事件已进入连接缓冲，不会落在“回放完成”与“开始监听”之间。
- **去重**：回放完成后，实时流中 `seq <= cursor` 的持久事件应跳过；临时事件始终按到达顺序处理。
- **过滤订阅的 seq 间隙**：当 `topics` 非空时，seq 不连续是正常的（其他主题也占用全局 seq）。只有 `topics` 为空、且收到 `seq > cursor + 1` 的持久事件时，客户端才应主动回放补齐。

参考 `skein events --after-seq <N>` 的实现顺序：

1. 发送 `event.subscribe`，注册实时缓冲；
2. 循环调用 `event.replay` 直到 `has_more=false`，按 `seq` 去重输出；
3. 处理缓冲及后续实时事件；若缓冲 `Lagged` 或全主题流出现 seq 缺口，则从 `cursor` 再次 `event.replay` 补齐；
4. 达到 `--limit` 或 Ctrl-C 时退出。

## 3. 保留策略与缺口检测

保留策略由设置控制：

| 设置键 | 默认值 | 范围 | 说明 |
| --- | --- | --- | --- |
| `events.retention_max_rows` | `10000` | 100–10000000 | 持久事件最大行数，超出删除最旧行 |
| `events.retention_max_age_hours` | `168` | 0–87600 | 最大保留时长；0 表示不按时间清理 |

清理触发点：daemon 启动、`settings.set` 修改事件保留项、`event.replay` 读取前、daemon 每 60 秒维护任务。清理只删除 `event_log` 旧行，不重置 `AUTOINCREMENT`，因此 `seq` 继续单调增长。

`resync_required` 判定：

- `after_seq < oldest_available_seq - 1`：游标之前的持久事件已被保留策略清理，存在不可恢复缺口；
- `after_seq > latest_seq`：客户端游标领先于当前数据库（例如数据库被恢复/重建），必须按新实例重新同步；
- 数据库为空且 `after_seq > 0`：同上，返回 `resync_required=true`；
- `after_seq` 位于当前保留窗口内：`resync_required=false`，回放可无缺口衔接实时流。

host/group/operation/settings 等重放 payload 与实时事件完全一致，不含秘密；审计/诊断细节的脱敏在各自路径完成。

## 4. 断线重连流程

客户端（CLI/AI 调用方或 GUI）在每次成功处理持久事件后记录 `seq`。daemon 重启或 IPC 断开后：

1. 重新连接同一 daemon（同一 `data_dir` / 端点与令牌）；
2. 先 `event.subscribe` 注册实时流；
3. 调用 `event.replay { after_seq: last_seq, topics, limit }` 直到 `has_more=false`；
4. 若 `resync_required=false`，输出回放事件并继续实时流，实现保留窗口内的**无缺口恢复**；
5. 若 `resync_required=true`，**不得**把不完整回放当作完整历史；必须执行下一节的快照回退，并将游标重置到新快照边界。

`skein events --after-seq` 在检测到 `resync_required=true` 时以 `conflict`（退出码 5，`details.resync_required=true`）结束，提示调用方执行快照重同步，而不是静默继续并漏事件。

## 5. 快照与回退策略

当 `resync_required=true` 或临时事件/环形缓冲已丢失时，使用“订阅 + 快照 + 游标”三阶段恢复：

1. **建立实时订阅**：调用 `event.subscribe`（按需要过滤主题），开始在客户端缓冲实时事件；同时放弃旧的 `last_seq`。
2. **记录快照边界**：调用 `system.health` 读取当前 `event_seq`（或调用 `event.replay { after_seq: 0, limit: 1 }` 读取 `latest_seq`），记为 `snapshot_seq`。
3. **读取权威快照**：按资源域调用查询 API 刷新全量状态：
   - 主机/分组：`host.list`（分页）、`group.list`；
   - 会话：`session.list`（终端输出用 `session.read` 从 `offset` 重建）；
   - 操作/文件传输：`operation.list` + 未终态 `operation.get/wait`；
   - 设置：`settings.list`；
   - 网络：`network.status`（其 `seq` 即当前事件序号）、`network.node.list`、`network.vip.list`；`network.token.create`/`node.deploy` 等管理动作不从此快照恢复。
   - 转发/服务：`forward.status`（其 `seq` 即当前事件序号，返回 `ForwardStatusSnapshot`）、`forward.list`/`forward.get`、`service.list`/`service.get`；`forward.traffic` 不重放，见 §5.1。
4. **追平事件**：用 `event.replay { after_seq: snapshot_seq, topics }` 补齐快照期间产生的事件；同时消费第 1 步缓冲的实时事件，按 `seq <= 已应用最大 seq` 去重。由于快照可能已包含某些事件的效果，事件应用应幂等（以资源 ID 更新或直接以最新快照覆盖）。
5. **切回实时模式**：游标推进到 `max(snapshot_seq, 已处理最大 seq)`，之后按正常实时/重连流程处理。

如果第 4 步再次返回 `resync_required=true`（保留窗口在快照过程中被清理，极端高写入场景），重复第 1–4 步；若持续追赶失败，提升事件保留阈值或降低写入速率。快照永远优先于不完整事件历史。

### 5.1 单一资源域回退

对于仅影响单一资源域的缺口（例如 `session.output` 缓冲溢出），可缩小回退范围：

- `session.output`：丢弃缺失的实时块，调用 `session.read` 从最近 `oldest_offset` 读取当前环形缓冲，并从返回的 `next_offset` 继续；
- `sftp.progress`：丢弃进度事件，调用 `operation.get` 获取当前进度与终态；
- `forward.traffic`：丢弃流量增量，调用 `forward.status`/`forward.get` 重新获取当前连接数、字节/数据报计数与最近错误；
- `host.*`/`group.*`/`settings.updated`：重新拉取对应资源或列表；`settings.list` 是权威快照。

## 6. 限制

- 单页 `event.replay` 最多 5000 条；超出时用 `has_more`/`next_after_seq` 分页。
- 临时事件不持久化、不重放，且可能因订阅者滞后而丢弃；不得用临时事件推导最终状态。
- `seq` 是数据库级单调序号；不要假设不同主题之间连续。
- 事件保留阈值过低会提高 `resync_required` 概率；客户端必须实现快照回退，而不是假定事件永久可重放。
