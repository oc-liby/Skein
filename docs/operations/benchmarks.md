# 压测与故障演练记录

记录环境：2026-12-21，Linux x86_64 容器，8 逻辑 CPU，本机回环网络，debug 构建，Skein `0.1.0`。

> 以下为小规模、本机回环、debug 构建的可重复性结果，用于验证事件迁移、故障切换、配额与吞吐计数链路真实工作；不能作为生产容量承诺。生产容量请在目标硬件上用 release 构建与真实网络重新测量。

## 1. 运行入口

```bash
# 故障切换 / 排水迁移 / 配额等场景
PROFILE=debug deploy/scripts/fault-drill.sh

# 多节点中继负载
PROFILE=debug deploy/scripts/load-test.sh

# release 构建与更大规模负载
NODE_PAIRS=8 PACKETS=2000 PACKET_BYTES=8192 deploy/scripts/load-test.sh
```

脚本默认使用 release profile；调试时可显式设置 `PROFILE=debug`。

## 2. 故障演练

### 2.1 滚动升级与排水迁移

拓扑为协调 A（协调 + 中继）与协调 B（仅协调），共享 CA 与 SQLite，两节点配置主 A、备用 B 并强制中继模式。

流程：两节点在 A 建立中继路径后触发排水，A 广播 `server.draining`，节点迁移到 B；A 的 `/readyz` 在排水期间返回 503，恢复后返回 200。

结果：

- 新准入在排水期间被拒绝；
- 迁移耗时约 2–9 ms（同机回环、进程内测量）；
- 两节点保持与稳定实例的连接；
- 中继数据面在 A 真正关闭前继续服务，正常关闭时等待 `drain_timeout_s`。

### 2.2 主协调实例硬故障

节点连接主协调 A 后直接停止 A，模拟无排水事件的信令端点故障；节点检测断线并从候选列表切换到备用 B。

结果：本机回环切换耗时约 139–166 ms，包含断线检测、指数退避与 QUIC 重连。真实网络下耗时受探测间隔、RTT 与退避参数影响，可通过节点侧运行时配置调整。

## 3. 负载与配额

### 3.1 并发中继会话

参数：2 对节点（4 个节点，同网络全互联，共 6 条节点间中继会话），每对注入 16 个 4096 字节 IPv4 包，共 32 包 / 131072 字节 payload。

一次运行结果：

```json
{
  "active_sessions_at_start": 6,
  "elapsed_ms": 42,
  "nodes": 4,
  "ok": true,
  "packets_injected": 32,
  "packets_received": 32,
  "payload_bytes": 131072,
  "payload_mbps": 24.45,
  "relay_bytes_forwarded": 131872,
  "relay_mbps": 24.59
}
```

脚本入口最终复跑时 128 个 4096 字节包全部送达，debug/loopback 吞吐约 61.3 Mbps。`relay_bytes_forwarded` 包含端到端加密与帧开销，因此大于 payload；吞吐数字受 debug 构建、CPU 调度和短测量窗口影响较大。

### 3.2 月度配额

参数：每节点月配额 64 KiB，发送 256 个 4096 字节包尝试触发配额。

一次运行结果：

```json
{
  "attempted_packets": 256,
  "ok": true,
  "persisted_usage_bytes": 55967,
  "persisted_usage_peer_bytes": 2149,
  "quota_bytes": 65536,
  "quota_rejections": 1,
  "relay_bytes_forwarded": 58248,
  "within_quota": true
}
```

脚本入口最终复跑时持久化用量为 61862 字节（小于 65536），并触发一次配额拒绝。配额按 UTC 自然月分桶并持久化在共享 SQLite 的 `node_usage_periods`；多实例共享同一数据库时会话定期 flush 用量并同步其他实例已 flush 的用量。

## 4. 自动化测试覆盖

- `skein-server`：配置校验、区域中继调度（同区域优先、负载与容量拒绝）、SQLite 弱状态共享、Prometheus 渲染、OTLP 批处理脱敏与本地 collector 导出、热加载与回滚、服务端证书/票据轮换、监听地址热重绑、排水/恢复/灰度与 CLI 运维命令。
- `skein-agent`：双协调实例排水迁移与硬故障切换、灰度重定向、远端 relay 目录与区域中继数据面、月度配额与连接恢复。
- 既有 SSH / PTY / SFTP、TUN、双节点转发、CLI 与 GUI 后端测试。
- 前端测试与构建：`npm test`、`npm run typecheck`、`npm run build`。

## 5. 未验证项与后续建议

1. Docker 与 Kubernetes：当前仅对清单、配置与脚本做静态校验，未在真实集群拉起。
2. `cargo audit`：已接入 CI；本地环境可能受镜像网络限制，发布前应在可联网环境运行并归档结果。
3. Release 与真实网络吞吐：建议在目标机器上用 release 构建运行脚本，同时记录 `skein_relay_bytes_forwarded_total`、`skein_relay_active_sessions`、`skein_coordination_request_duration_seconds` 与 CPU / 带宽使用。
4. 跨区域弱状态：当前仅验证同机多实例共享 SQLite；跨主机需使用外部 Redis / etcd 适配器并补充延迟与故障测试。
5. Windows / macOS：尚未在真实桌面环境重复 release 大流量基准；Windows 跨机 Wintun 数据面与 macOS 原生运行也未完成实机验证。
