# M5 实测记录：压测与故障演练

记录时间：2026-12-21  
环境：Linux x86_64（容器内），8 逻辑 CPU，本机回环网络，debug 构建  
工具：`crates/skein-agent/examples/m5_drill.rs`（`deploy/scripts/fault-drill.sh` 与 `load-test.sh` 的底层实现）  
Skein 版本：`0.1.0`

> 说明：以下为小规模、本机回环、debug 构建的可重复性验证结果，用于证明故障演练与配额/吞吐计数链路真实工作；**不能作为生产容量承诺**。生产基准请在目标硬件上用 release 构建与真实网络重新运行脚本并记录。

## 1. 执行的命令

首次快速验证使用 debug 构建并直接运行演练工具：

```bash
cargo build -p skein-agent --example m5_drill
target/debug/examples/m5_drill --scenario rolling  --timeout-s 15
target/debug/examples/m5_drill --scenario failover --timeout-s 15
target/debug/examples/m5_drill --scenario load  --node-pairs 2 --packets 16 --packet-bytes 4096 --timeout-s 15
target/debug/examples/m5_drill --scenario quota --packets 64 --packet-bytes 4096 --quota-kib 64 --timeout-s 15
```

脚本入口（可重复运行，默认 `PROFILE=release`）：

```bash
PROFILE=debug deploy/scripts/fault-drill.sh
PROFILE=debug deploy/scripts/load-test.sh
```

## 2. 故障演练结果（debug，loopback）

### 2.1 滚动升级 / 排水迁移（`rolling`）

拓扑：协调 A（`signaling_and_relay`，本地中继）+ 协调 B（`signaling_only`），共享 CA/SQLite；两节点配置主 A、备用 B，`DirectMode::RelayOnly`。

流程：两节点在 A 建立中继路径后调用 `set_draining(true)`；A 广播 `server.draining`，节点切换至 B；检查 A 的 `/readyz` 为 503 且恢复后为 200。

结果：

```json
{
  "drain_rejected_new_admissions": true,
  "migration_ms": 2,
  "nodes_connected_on_stable": 2,
  "ok": true,
  "resume_ready": true
}
```

说明：迁移时间为 in-process、同机回环测量，仅反映事件驱动迁移路径（非真实网络 RTT）。两节点在整个迁移过程中保持与协调 B 的 `Connected` 状态；中继数据面继续由 A 的 relay 提供服务直至 A 真正关闭（正常关闭时等待 `drain_timeout_s`）。

### 2.2 主协调实例硬故障（`failover`）

流程：节点连接主协调 A 后直接调用 `coordination.stop()` 模拟信令端点突然失效（无排水事件）；节点检测断线并从候选列表切换到备用 B。

结果：

```json
{
  "active_endpoint": "quic://127.0.0.1:34812",
  "ok": true,
  "switch_ms": 166
}
```

说明：切换耗时包含断线检测、指数退避与 QUIC 重连；本机回环为 166 ms。实际网络下受探测间隔、RTT 与退避参数影响，可通过 `ClientRuntimeConfig`（节点侧）调整。

## 3. 负载与配额结果（debug，loopback）

### 3.1 并发中继会话与注入流量（`load`）

参数：`node_pairs=2`（4 个节点，同网络全互联，因此建立 6 条节点间中继会话）、每对注入 16 个 4096 字节 IPv4 包，共 32 包 / 131072 字节 payload。

结果（一次运行快照）：

```json
{
  "active_sessions_at_start": 6,
  "elapsed_ms": 42,
  "node_pairs": 2,
  "nodes": 4,
  "ok": true,
  "packets_injected": 32,
  "packets_received": 32,
  "payload_bytes": 131072,
  "payload_mbps": 24.445522026185238,
  "relay_bytes_forwarded": 131872,
  "relay_mbps": 24.59472565183334
}
```

说明：`relay_bytes_forwarded` 包含端到端加密与帧开销（131872 > payload 131072）；吞吐数字受 debug 构建、CPU 调度和 42 ms 短测量窗口影响很大，仅用于验证计数链路与可重复性。

### 3.2 月度配额执行（`quota`）

参数：`per_node_max_monthly_bytes=65536`（64 KiB）；发送 256 个 4096 字节包尝试触发配额。

结果（一次运行快照）：

```json
{
  "attempted_packets": 256,
  "ok": true,
  "persisted_usage_bytes": 55967,
  "persisted_usage_peer_bytes": 2149,
  "quota_bytes": 65536,
  "quota_rejections": 1,
  "relay_bytes_forwarded": 58248,
  "relay_sessions_total": 2,
  "within_quota": true
}
```

说明：节点 A（发送方）持久化用量 55967 字节，小于 65536 字节配额；`quota_rejections=1` 表示会话/注册触发配额拒绝；随后节点自动重连被注册阶段配额检查拒绝（`relay_sessions_total=2` 为首次会话 + 重连失败前状态）。配额按 UTC 自然月分桶并在共享 SQLite 的 `node_usage_periods` 持久化；多实例共享同一数据库时会话每 500 ms/结束时 flush 用量并同步其他实例已 flush 的用量。

## 4. 自动化测试覆盖（Linux 实测）

本阶段新增并通过的自动化测试：

- `skein-server` 单元测试：配置校验、区域中继调度（同区域优先/负载/容量拒绝）、SQLite 弱状态共享（presence/pending relay）、Prometheus 渲染、OTLP 批处理脱敏与本地 collector 导出、变更分类；
- `skein-server` 集成测试 `tests/m5_operations.rs`：热加载限流/黑白名单与 `network.mtu` 等需重启项、无效配置回滚、服务端证书与票据密钥轮换、监听地址热重绑并保持已有连接、排水/恢复/灰度管理、运行实例上的 CLI `status --live`/`reload`/`drain`/`rollout`/`instances`/`relays`/`cert rotate`；
- `skein-agent` 集成测试 `tests/m5_failover.rs`：两协调实例的排水迁移与硬故障切换、灰度实例把新节点重定向到稳定实例、配置远端 relay 目录并按区域实际经远端中继建立数据面；
- 既有 M2/M3/M4 测试（SSH/PTY/SFTP、配额/限流、TUN、转发、CLI/GUI 后端）全部保留；
- 前端测试：`npm test` 与 `npm run build`（见 `crates/skein-gui/frontend`，在 `platform-compatibility.md` 记录）。

## 5. 未验证项与后续基准建议

### 4.1 脚本入口最终复跑（2026-12-21，PROFILE=debug）

在最终代码状态下通过脚本入口重新执行（`fault-drill.sh` / `load-test.sh`，默认参数 `node_pairs=2, packets=64, packet_bytes=4096, quota_kib=64`）：

- `rolling`：`ok=true`，`migration_ms=9`，`nodes_connected_on_stable=2`，`resume_ready=true`；
- `failover`：`ok=true`，`switch_ms=139`；
- `load`：`ok=true`，2 对节点（4 节点）共 128 个 4096 字节注入包全部接收，`payload_mbps≈61.3`（debug/loopback）；
- `quota`：`ok=true`，`persisted_usage_bytes=61862`（< 65536），`quota_rejections=1`，`within_quota=true`。

同上，这些数值会随调度/机器负载变化，仅用于证明脚本可重复运行与执行链路正确。

## 5. 未验证项与后续基准建议

1. **Docker / Kubernetes 实机**：本环境无 Docker/Kubernetes，未实际拉起 Compose 或 K8s 清单；仅做了 YAML/JSON 静态校验与脚本语法校验。
2. **`cargo audit`**：已写入 CI；本地执行时 crates.io 镜像（rsproxy）连续返回 502/504，GitHub Release 的预编译 `cargo-audit` 下载超时，故未在本机得到真实扫描结果。请在 CI 或可联网环境运行 `cargo audit` 并归档输出。
3. **Release / 真实网络吞吐**：未在本环境进行 release 构建的大流量基准；建议在目标机器上运行：

   ```bash
   NODE_PAIRS=8 PACKETS=2000 PACKET_BYTES=8192 deploy/scripts/load-test.sh
   ```

   并同时用 Prometheus 记录 `skein_relay_bytes_forwarded_total`、`skein_relay_active_sessions`、`skein_coordination_request_duration_seconds` 与 CPU/带宽上限。
4. **跨区域共享状态**：SQLite 共享仅验证了同机多实例（单文件、多连接）。跨主机/多区域需引入外部 `WeakState` 适配器后再做故障与延迟测试。
5. **真实桌面（Windows/macOS）**：以上为 Linux M6 压测记录；Windows 10 原生已完成构建/测试、NSIS/GUI、Named Pipe/令牌 ACL、本机 PTY 与 `--no-tun` agent/server/daemon 验收，并于 2026-12-27 管理员验收通过单机 Wintun 网卡/IP/路由/清理、WinSW 服务与 MSI `perMachine`（28 PASS / 0 FAIL，见 `docs/operations/windows-acceptance.md` 第 15 节）；Windows 真实 Wintun 跨机转发仍未实机；macOS 未原生运行；本轮未在 Windows/macOS 重新做 release 大流量基准。
