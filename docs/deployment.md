# 自部署、运维与发布手册（M5）

本文档描述 Skein 自托管协调服务器（Coordination / Signaling）与中继服务器（Relay）的生产化部署、多实例/多区域、热加载、证书轮换、灰度升级、排水、备份恢复与可观测性。客户端不内置任何官方服务器地址；所有地址均由用户显式填写。

## 快速开始（零参数）

只有一台机器、想先把服务器跑起来时，直接执行：

```bash
skein-server quickstart
```

`install` 是等价别名（`skein-server install`）。不传任何参数时，程序会：

1. 按平台自动选择数据目录（系统目录不可写时回退到用户目录）：
   - Linux：`/var/lib/skein-server`，无写权限时 `~/.local/share/skein-server`；
   - Windows：`%ProgramData%\SkeinServer`，无写权限时 `%LOCALAPPDATA%\Skein\SkeinServer`；
   - macOS：`~/Library/Application Support/SkeinServer`。
2. 首次运行自动生成 Node CA、Admin CA、服务器/管理证书、中继票据密钥、`<data-dir>/server.json` 与 SQLite 数据库，并采用单实例最优默认值：
   - `role = signaling_and_relay`（协调 + 中继一体）；
   - 对外监听 `0.0.0.0:7443`（协调）与 `0.0.0.0:7444`（中继）；
   - 管理/健康/指标仅监听回环：`127.0.0.1:7445`、`127.0.0.1:8080`、`127.0.0.1:9100`；
   - TLS SAN 自动包含本机主机名、`localhost`、检测到的局域网 IPv4 以及 `skein.local` / `vela.local`；
   - 广告地址使用检测到的可达局域网 IPv4（优先物理网卡的私网地址，WSL/Hyper-V/Docker 等虚拟网卡降级；`quic://<ip>:7443` 与 `quic://<ip>:7444`），无可用 IPv4 时回退 `quic://127.0.0.1:...`。
3. 初始化完成后在前台运行，并打印协调/中继地址、数据目录、配置路径、服务证书 SHA-256 指纹与下一步命令；按 `Ctrl+C` 优雅停止。

常用可选开关（不传即使用上述默认值）：

```bash
skein-server quickstart --background                  # 后台运行；日志写入 <data-dir>/skein-server.log（Windows 不闪窗）
skein-server --json quickstart --background           # 机器可读 JSON 摘要（初始化信息、PID、日志、下一步）
skein-server quickstart --init-only                   # 只初始化/复用配置，不启动
skein-server quickstart --data-dir ./skein-data       # 覆盖数据目录
skein-server quickstart --public-host vpn.example.com --port 9443 --relay-port 9444
skein-server quickstart --listen 0.0.0.0:9443 --relay-listen 0.0.0.0:9444
skein-server quickstart --admin-listen 127.0.0.1:7445 --health-listen 127.0.0.1:8080 --metrics-listen 127.0.0.1:9100
skein-server quickstart --force                       # 仅此开关会重建配置/密钥；旧节点需重新注册
```

- **幂等**：已有有效 `server.json`、证书/密钥与数据库时，再次运行不会重建，会保留密钥、已注册节点与令牌并直接启动；如果目录里只有不完整或损坏的旧数据，会报 `conflict` 并提示使用 `--force`，不会静默覆盖。`--force` 会生成新的 CA/票据密钥，现有节点将失效。
- `--listen` 优先于 `--port`，`--relay-listen` 优先于 `--relay-port`；`--public-host` 同时用于广告地址和 TLS SAN。其余覆盖项（`--region`、`--network-id`、`--network-name`、`--cidr`、`--mtu`、`--metric`、`--server-name`、`--config-out`）与 `init` 语义一致。
- 默认对外监听 `0.0.0.0:7443/7444`，请在系统防火墙或云安全组放行对应 UDP（QUIC）与 TCP（TLS 回退）端口；管理、健康、指标端口默认仅本机回环可访问。
- `--json quickstart` 返回 `network_id`、`network_name`、`coordination_url`、`relay_url`、`ca_cert_file`、`admin_cert_file`、`admin_key_file`、`admin_ca_file`、`admin_listen`、日志路径/PID/就绪状态；GUI 一键部署据此生成服务器列表条目。
- **后台就绪与实例校验**：`quickstart --background` 在拉起子进程前预检协调/中继 UDP+TCP、health/admin/metrics TCP 端口；端口被占用时立即报错并提示先停止现有 `skein-server` 或更换端口，不会把旧实例的 `/readyz` 当作新实例就绪。`/readyz` 响应头携带 `X-Skein-Pid`，后台启动仅在该 PID 与子进程 `child.id()` 一致且子进程仍存活时返回 `ready=true`。
- **验证范围**：零参数解析、默认目录/配置/双 SAN/广告 URL、幂等与 `--force` 已由单元测试、Windows 本机 CLI 集成测试及前台/后台启动冒烟覆盖；**尚未在真实 Linux/macOS VPS、公网云主机或真实 NAT/防火墙环境中实机验证**。首次上线前请在目标环境检查局域网 IP 检测、端口放行与远程节点接入。进阶多实例、systemd/容器与外部弱状态部署见下文。

## 1. 角色与部署拓扑

| 角色 | `role` | 职责 | 对外端口 |
| --- | --- | --- | --- |
| 协调服务器 | `signaling_only` | 节点注册/鉴权、地址交换、在线存在性、短期中继票据签发、实例与中继目录、灰度准入 | `coordination.listen`（QUIC/UDP + TLS/TCP）、admin、metrics、health |
| 中继服务器 | `signaling_and_relay` | 独立中继数据面（透明字节转发、配额/限流、E2E 隧道承载）；同时包含信令监听，可只对外发布中继端口 | `relay.listen`（QUIC/UDP + TLS/TCP）以及可选的协调监听 |
| 合并模式 | `signaling_and_relay`（单实例便利模式） | 单进程同时承担协调与中继，适合开发/小规模部署；生产建议分离 | 443/7443、7444 等 |

关键不变量：

- 客户端与服务器分离；客户端只保存用户填写的服务器配置。
- 协调与中继使用独立监听器；中继只做透明字节转发，不解析 SSH/IP/应用协议；端到端加密在节点之间建立。
- 所有实例必须使用相同的 `network.network_id`、`network.cidr`、Node CA 与中继票据验签公钥。
- 虚拟局域网（机器互通）与 P2P 内网穿透（服务互通）仍由同一数据面复用，不创建第二张虚拟网卡或默认路由。

## 2. 配置与 CLI 概览

服务器配置为严格 JSON（`#[serde(deny_unknown_fields)]`），主要字段：

- `region`、`role`、`data_dir`、`network`；
- `coordination.listen`、`coordination.tls`（`cert_file` / `key_file` / `client_ca_file` / 可选 `client_ca_previous_file`）；
- `relay`（本地中继配置，含 `relay_id`、`listen`、`advertise_url`、`max_sessions`、`ticket_public_key_file`、可选 `ticket_public_key_previous_file`、`region`、`weight`、`priority`）；
- `relays`（远端中继目录：`relay_id`、`region`、`url`、`max_sessions`、`weight`、`priority`、`enabled`）；
- `limits`（带宽、并发、会话时长、月度字节、连接速率、待配对会话、黑白名单）；
- `observability`（metrics/health 监听、日志格式、采样率、OTLP、是否输出按节点标签、`allow_non_loopback_management` 容器显式 opt-in）；
- `rollout`（排水超时、协议范围、admin 监听、热加载开关、证书/票据 TTL、`instance_id`、`advertise_coordination_url`、`canary`、`canary_traffic_percent`）；
- `shared_state`（`backend`: `sqlite`（默认）/ `memory` / `redis` / `etcd`，外部端点、`key_prefix`、`username`/`password_file`、`ca_file`、连接/请求超时、`on_unavailable`、实例心跳间隔与 TTL）。

完整示例：`skein-server example-config` 或 `skein/deploy/k8s/configmap.yaml`。

### 2.1 服务器运维子命令

```bash
skein-server --json check --config /etc/skein/server.json --check-files
skein-server --json init --data-dir /var/lib/skein-server --role signaling-and-relay \
  --listen 0.0.0.0:7443 --relay-listen 0.0.0.0:7444 \
  --server-name coord.example.com --server-name relay.example.com
skein-server --json run --config /etc/skein/server.json
skein-server --json status --config /etc/skein/server.json            # 离线状态
skein-server --json status --config /etc/skein/server.json --live     # 运行实例状态（mTLS admin）
skein-server --json reload --config /etc/skein/server.json            # 触发热加载
skein-server --json drain  --config /etc/skein/server.json --reason maintenance
skein-server --json resume --config /etc/skein/server.json
skein-server --json rollout status --config /etc/skein/server.json
skein-server --json rollout set-canary --config /etc/skein/server.json \
  --instance-id relay-1 --percent 10                                # 0 = 停止灰度/回滚
skein-server --json instances list --config /etc/skein/server.json
skein-server --json relays list --config /etc/skein/server.json
skein-server --json cert rotate --config /etc/skein/server.json --kind server
skein-server --json cert rotate --config /etc/skein/server.json --kind ticket
skein-server --json cert rotate --config /etc/skein/server.json --kind ca
skein-server --json cert ca-cutover begin --config /etc/skein/server.json --grace-seconds 300
skein-server --json cert ca-cutover status --config /etc/skein/server.json
```

`init` 的 `--role` 接受 `signaling-only` / `signaling-and-relay`（CLI 值使用 kebab-case；JSON 配置使用 `signaling_only` / `signaling_and_relay`）。管理面 CLI 默认从配置的 `rollout.admin_listen` 推导 mTLS admin URL，使用数据目录中的 `admin.crt` / `admin.key` / `admin-ca.crt`；可用 `--admin-url`、`--admin-cert`、`--admin-key`、`--admin-ca` 覆盖。

### 2.2 环境变量覆盖（容器 / StatefulSet）

配置文件是唯一真源；下列 `SKEIN_*` 变量仅在**运行时**覆盖对应字段，热加载后会再次应用，便于同一配置模板运行多副本：

| 变量 | 覆盖字段 |
| --- | --- |
| `SKEIN_INSTANCE_ID` | `rollout.instance_id` |
| `SKEIN_REGION` | `region` |
| `SKEIN_DATA_DIR` | `data_dir`（命令行 `--data-dir` 仍优先） |
| `SKEIN_COORDINATION_LISTEN` | `coordination.listen` |
| `SKEIN_COORDINATION_ADVERTISE_URL` | `rollout.advertise_coordination_url` |
| `SKEIN_ADMIN_LISTEN` | `rollout.admin_listen` |
| `SKEIN_METRICS_LISTEN` / `SKEIN_HEALTH_LISTEN` | `observability.*_listen` |
| `SKEIN_OTLP_ENDPOINT` / `SKEIN_OTLP_SERVICE_NAME` | OTLP 导出配置 |
| `SKEIN_HOT_RELOAD` | `rollout.hot_reload`（布尔值） |
| `SKEIN_CANARY` / `SKEIN_CANARY_PERCENT` | 灰度准入开关与比例（初始值；运行期优先使用共享 `rollout:*` 元数据） |
| `SKEIN_RELAY_ID` / `SKEIN_RELAY_LISTEN` / `SKEIN_RELAY_ADVERTISE_URL` / `SKEIN_RELAY_REGION` | 本地 `relay` 配置（仅 `signaling_and_relay` 实例） |

> 兼容：未设置对应 `SKEIN_*` 时仍回退读取旧 `VELA_*` 环境变量（deprecated）；`SKEIN_*` 始终优先。

## 3. 本机 / systemd 部署

1. 构建或安装 `skein-server` 到 `/usr/local/bin`。
2. 创建低权限用户与数据目录：

   ```bash
   sudo useradd --system --home /var/lib/skein-server --shell /usr/sbin/nologin skein
   sudo install -d -o skein -g skein -m 0700 /var/lib/skein-server
   sudo install -d -o root -g skein -m 0750 /etc/skein
   ```

3. 生成 CA、证书、票据密钥与配置（不要将私钥输出到终端/日志；文件权限应为 `0600`）：

   ```bash
   sudo -u skein env SKEIN_SERVER_BIN=/usr/local/bin/skein-server \
     deploy/scripts/gen-certs.sh --data-dir /var/lib/skein-server \
     --server-name coord.example.com --server-name relay.example.com
   ```

4. 将生成的配置安装到 `/etc/skein`（`server.json` 不含私钥内容，私钥仍留在 `0700` 数据目录内且 `0600`）：

   ```bash
   sudo install -o root -g skein -m 0640 /var/lib/skein-server/server.json /etc/skein/server.json
   ```

   单机模板使用 `/etc/skein/server.json`。分离部署时按实际地址、区域、中继目录与网络参数编辑 `/etc/skein/coordination.json` 与 `/etc/skein/relay.json`（同样 `root:skein 0640`）。协调实例配置 `role=signaling_only` 且不要配置 `relay`；中继实例配置 `role=signaling_and_relay` 与 `relay` 段，并设置 `relay.tls.client_ca_file`（强制 mTLS）。
5. 安装 systemd 单元并确保数据目录 `0700`、私钥 `0600`（`install -m 0600` 或 `chmod 0600 /var/lib/skein-server/*.key`）：

   - 单机加固模板：`deploy/linux/skein-server.service`（专用非 root 用户 `skein`、`UMask=0077`、`StateDirectoryMode=0700`、`NoNewPrivileges=true`、`CapabilityBoundingSet=`/`AmbientCapabilities=` 空能力集、`ProtectSystem=strict`、`ReadWritePaths=/var/lib/skein-server`、`PrivateTmp=true`、`PrivateDevices=true`、`ProtectKernel*`、`RestrictAddressFamilies`、`LockPersonality`）；
   - 协调/中继分离部署：`deploy/systemd/skein-server-coordination.service` 与 `deploy/systemd/skein-server-relay.service`（同样启用上述最小能力与文件系统加固）。

   ```bash
   sudo systemctl daemon-reload
   sudo systemctl enable --now skein-server        # 单机模板
   # 或分离部署：
   # sudo systemctl enable --now skein-server-coordination skein-server-relay
   sudo systemctl is-active skein-server
   sudo systemctl reload skein-server              # SIGHUP 触发热加载
   ```

systemd 单元停止超时大于默认 `drain_timeout_s`。单机服务器默认只对外监听 `0.0.0.0:7443`/`0.0.0.0:7444`（UDP+TCP）；`rollout.admin_listen`（7445）、`observability.health_listen`（8080）、`observability.metrics_listen`（9100）必须保持 `127.0.0.1`。仅容器/K8s 在私有容器网络内需要监听全接口时，才显式设置 `observability.allow_non_loopback_management=true`（此时必须通过宿主端口仅绑定回环、NetworkPolicy/安全组确保 7445/8080/9100 不暴露公网）。

### 3.1 启动后验证连接与公网安全检查

以下流程用于单机/VPS 首次上线与变更后复验。示例假设协调 `7443`、中继 `7444`、admin `7445`、health `8080`、metrics `9100`，公网地址为 `<PUBLIC_IP>`，CA 为 `/etc/skein/ca.crt`，网络 ID 为 `<NET_ID>`。

1. **服务存活与本地健康**（在服务器本机执行）：

   ```bash
   systemctl is-active skein-server                       # 期望 active
   curl -fsS http://127.0.0.1:8080/livez                  # 期望 ok
   curl -fsS http://127.0.0.1:8080/readyz                 # 期望 ready；排水时 503
   sudo -u skein /usr/local/bin/skein-server --json \
     status --config /etc/skein/server.json --live        # 期望 ready=true，admin mTLS 正常
   ```

2. **公网端点与延迟**（在另一台已运行 `skein-daemon` 的外网客户端执行）：

   ```bash
   skein --json network test \
     --coordination-url quic://<PUBLIC_IP>:7443 \
     --relay-url quic://<PUBLIC_IP>:7444 \
     --ca-file /path/to/ca.crt --network-id <NET_ID>
   ```

   期望 `ok=true`、`network_id` 匹配且返回 `latency_ms`；QUIC 成功即证明 `7443/UDP` 可达，`network test` 的 TCP/TLS 回退路径可另用 `--coordination-url https://<PUBLIC_IP>:7443` 或防火墙放行 `7443/TCP` 验证。中继 `7444` 需在防火墙/云安全组同时放行 UDP 与 TCP（中继可达性在节点连接/申请票据时验证）。

3. **节点上线列表**：

   ```bash
   # 服务器本机（离线读 server.db，需同一用户权限）
   sudo -u skein /usr/local/bin/skein-server --json node list \
     --config /etc/skein/server.json

   # 或经客户端 daemon 的 Admin mTLS 节点目录（Admin 文件仅本机可读；远程访问请走 SSH 本地转发）
   skein --json network nodes \
     --server-url https://127.0.0.1:7445 \
     --admin-cert-file /path/admin.crt --admin-key-file /path/admin.key \
     --admin-ca-file /path/admin-ca.crt --network-id <NET_ID>
   ```

   期望已部署节点 `online=true` 并显示 `node_id`、`node_name`、`virtual_ip`；普通节点证书访问 `network nodes`/admin 端口必须失败。

4. **小网连接与路径/TUN 验证**（客户端执行；仅在显式 connect 时 enroll/建 TUN）：

   ```bash
   skein --json network connect \
     --network-id <NET_ID> --node-name <THIS_NODE> \
     --coordination-url quic://<PUBLIC_IP>:7443 \
     --relay-url quic://<PUBLIC_IP>:7444 \
     --ca-file /path/to/ca.crt --token-stdin \
     --node-id <NODE_B> --node-id <NODE_C> --group office \
     --server-url https://127.0.0.1:7445 \
     --admin-cert-file /path/admin.crt --admin-key-file /path/admin.key \
     --admin-ca-file /path/admin-ca.crt
   skein --json network status
   ```

   期望 `mesh_group.name="office"` 且成员恰为本机 + 所选节点；`peers[]` 仅包含所选节点，`path` 为 `direct`（P2P 打洞成功）或 `relayed`（回退中继），TUN 启用时 `virtual_interface.present=true`；未选节点执行 `skein network status` 时 `peers` 为空或仅含其自己所在组成员。Admin 可在需要旧式全网互通时显式创建全量组：

   ```bash
   skein --json network group create --name legacy-all --all-nodes \
     --server-url https://127.0.0.1:7445 \
     --admin-cert-file /path/admin.crt --admin-key-file /path/admin.key \
     --admin-ca-file /path/admin-ca.crt --network-id <NET_ID>
   ```

5. **公网暴露面检查**（服务器与外部主机）：

   ```bash
   # 服务器本机：7445/8080/9100 只应绑定 127.0.0.1，7443/7444 对外
   sudo ss -lntup | grep -E ':(7443|7444|7445|8080|9100)\b'
   # 外部主机：管理/健康/指标必须超时或被拒绝
   nc -vz -w 3 <PUBLIC_IP> 7445
   nc -vz -w 3 <PUBLIC_IP> 8080
   nc -vz -w 3 <PUBLIC_IP> 9100
   ```

   期望外部对 7445/8080/9100 均不可达；防火墙/云安全组入站只放行 7443、7444 的 **UDP+TCP**。若使用容器/K8s 的 `allow_non_loopback_management=true`，还必须确认宿主端口仅绑定 127.0.0.1 或集群 NetworkPolicy 仅允许监控/运维命名空间访问，并同样从公网验证 7445/8080/9100 不可达。

6. **直连建立后停协调端口，数据面应继续**：

   - 先在双方 `skein network status` 确认对端 `path="direct"`（或至少 `direct_peers >= 1`）。
   - 在服务器临时停止协调服务或封禁 7443（如 `sudo systemctl stop skein-server-coordination`；单机模板可临时 `iptables`/`nft` 丢弃 7443 TCP/UDP，注意不要断开管理连接）。
   - 随后继续通过虚拟 IP 执行 ping/SSH/转发测试：已建立的直连 QUIC 数据面与节点间 E2E 隧道不经过协调/中继，应在协调不可达期间继续传输；`network.status` 可能显示 `reconnecting`，这是信令重连状态，不代表已有直连中断。
   - 验证后恢复协调服务/防火墙规则。注意：中继兜底路径的**新票据分配/重新配对**依赖协调服务器；协调停机期间只能保证已建立的数据面继续，不保证新建连接或重新打洞。

**验证边界（如实标注）**：上述命令与配置已通过自动化配置校验、回环多节点集成测试（组隔离、多选互见、跨组 `relay.allocate` 拒绝、直连/中继与 Admin 鉴权）和静态文档检查；**真实公网 VPS、真实 NAT 后无公网 IP 上线、外部 7445/8080/9100 网络不可达与停协调端口后的跨机直连持续性尚未在本机环境中实机验证**，首次上线必须按本节在目标网络逐项执行并记录结果。

### 3.2 GUI 一键部署中继服务器与 Agent

- **一键部署中继服务器**：在虚拟局域网页的「服务器列表 → 添加服务器 → 从 SSH 主机一键部署」（也可从 SSH 主机卡片菜单/详情进入）选择已有 SSH 主机；`public_host` 默认取该主机地址且可编辑。daemon 校验 Linux `skein-server` ELF 与目标 `uname -s`/`uname -m` 架构一致后，上传到远端 `~/.local/bin/skein-server` 并执行 `skein-server --json quickstart --background --public-host <host>`（可指定数据目录/端口/`--force`）。quickstart 返回后校验后台 PID 存活，拉回 `ca.crt`/`admin.crt`/`admin.key`/`admin-ca.crt` 到本机 `<data_dir>/servers/<server_id>/`（Unix `0600`），为远端仅回环的 Admin 端口建立仅监听 `127.0.0.1` 的 SSH 本地隧道，并用拉回的 Admin 证书执行一次 `node list` mTLS 校验，确认命中的是本次新实例后再把服务器配置写入本地 `network_servers` 表；写入前任一步失败都会关闭隧道、清理 `<data_dir>/servers/<server_id>/` 且不写服务器列表。删除服务器条目时同时关闭对应隧道并仅删除该 `<data_dir>/servers/<server_id>/` 目录。`admin_key`/token 内容不进 DB、日志或审计，服务器公网只暴露 7443/7444，7445/8080/9100 保持远端回环。
- **一键部署 Agent**：SSH 主机列表/详情提供「一键部署 Agent」，但必须先在虚拟局域网连接服务器并加载节点目录；未检测到真实可用服务器时入口禁用并提示「请先在虚拟局域网连接服务器」，打开对话框或切换服务器时还会以 `network.test` + `network.server.nodes`（带 CA、`network_id` 与 Admin 参数）再次校验，加载中或失败时禁用提交，过期 localStorage 记录不会视为连接成功。多服务器时选择目标已连接服务器，流程自动完成 `network.token.create` → `node.agent.export`（单文件）→ `node.deploy`（SSH 单文件启动）→ 目录确认；「覆盖远端已有 Agent」勾选常显在主表单。Agent 是单二进制节点程序，用户无需手写服务器地址或配置文件：协调/中继地址、CA、`network_id` 与一次性令牌由流程作为启动参数传给 Agent，首次启动自动注册、领取证书与虚拟 IP 并本地持久化身份。一键部署中继服务器的「覆盖远端已安装的服务器」勾选同样常显在主表单。
- **Windows 自动定位 Linux Agent/Server 与随包资源**：`scripts/package-windows.ps1` 默认调用 `scripts/stage-linux-sidecars.ps1`，经 WSL（默认 `kali`）构建 `x86_64-unknown-linux-musl` 的 `skein-agent`/`skein-server` 到 `crates/skein-gui/tauri-resources/linux/`（目录已 gitignore，二进制不入库），并作为 Tauri `linux/skein-agent`、`linux/skein-server` 资源与便携 zip 的 `linux/` 目录一并发布；`-SkipLinuxSidecars` 可显式跳过。运行时 daemon 按目标平台查找：显式路径 / `SKEIN_AGENT_BIN`（或 `SKEIN_SERVER_BIN`）→ 可执行文件同目录、`linux/`、`bin/`、`resources/`（macOS 含 `Resources`/`Helpers`）→ `PATH`，并校验 ELF/PE/Mach-O 文件头；未找到匹配目标平台的二进制时明确报错，GUI 高级选项仍可手动填写路径。`node.agent.export` 的 `platform`、默认数据目录、日志与停止提示均按实际二进制文件头判定（Windows 宿主导出 Linux ELF 时按 Linux 返回），Wintun 内嵌校验仅用于 Windows 二进制；GUI 一键部署 Agent 自动传入 `platform=linux`。
- **连接参数口径**：Agent 部署与 P2P 成功结果展示节点名、`node_id`、虚拟 IP（上线后）、在线状态、P2P 路径（`direct`/`relayed`）和本机访问地址（如 `127.0.0.1:<port>`）；**不把协调/中继地址列为连接参数**，它们仅作为 Agent 入网引导信息放在折叠的「部署详情/引导参数」中。服务器一键部署结果则展示服务器返回的协调/中继地址、`network_id`、CA/Admin 文件路径与 SSH 隧道 Admin URL，用于保存和立即连接该服务器。

## 4. 多实例与多区域

### 4.1 弱状态后端

协调与中继通过 `WeakState` 抽象共享弱状态，支持以下后端：

- `sqlite`（默认）：使用与节点注册/VIP 分配相同的 SQLite 数据库（WAL + busy timeout），适合单机多实例或同区域共享卷；
- `memory`：仅单实例/测试使用，进程退出即丢失；
- `redis`：使用 `redis://` 或 `rediss://` 端点，把弱状态写入 `{key_prefix}instances`、`{key_prefix}presence`、`{key_prefix}pending_relays`、`{key_prefix}relay_load` 四个 Hash（字段为记录 ID，值为 JSON），并用 `{key_prefix}node_usage` Hash 的 `{node_id}:{period}:in|out` 字段通过 `HINCRBY` 原子累计月度配额；
- `etcd`：使用 etcd v3 HTTP/JSON gateway（`http://` 或 `https://`，默认端口 2379），键为 `{key_prefix}{collection}/{id}`，列表走前缀 range；月度用量键为 `{key_prefix}node_usage/{node_id}/{period}`，通过 `/v3/kv/txn`（VERSION 比较）原子更新。

弱状态包含：

- `server_instances`：实例注册、角色、region、canary、负载与心跳；
- `node_presence`：节点在线状态与 TTL（节点 migrates 后由新实例覆盖）；
- `pending_relays`：跨实例待配对中继会话、票据与备用中继；
- `relay_load`：中继实例容量、当前会话数、权重/优先级与健康状态；
- `node_usage_periods`：按 UTC 自然月分桶的节点流量配额；
- `server_meta`：运行期灰度覆盖（`rollout:<instance_id>`）。

票据本身是短期 Ed25519 自验证令牌，不依赖协调实例内存；节点可连接任意健康协调实例并通过 `peer.sync` 恢复状态。外部后端存储的是与 SQLite 相同的在线状态、待配对中继、实例目录与**月度用量/配额计数**（relay 的 `node_usage_counter`/`SessionMeter::flush`/`sync_shared_usage` 全部经 `WeakState`，不再直接读写各自 `server.db`）；节点注册、VIP、令牌哈希与审计仍在各实例共享的 `server.db` 中。跨主机部署时，多实例仍需共享相同的 CA/票据密钥与节点持久状态（或通过共享卷/集中式数据库方案），不能只共享弱状态。

**外部后端配置与凭据**：

- `shared_state.url` 必填，必须显式带 scheme，且不得在 URL 中内嵌 `user:pass@`；账号写入 `shared_state.username`，密码只从 `shared_state.password_file` 读取（启动时读取，不写入日志/状态/指标）。
- `rediss://` 与 `https://` 必须配置 `shared_state.ca_file`（PEM 证书包），使用 TLS 1.2/1.3。
- `shared_state.key_prefix` 默认 `skein/shared/`，多套集群共用同一 Redis/etcd 时必须使用不同前缀。从 Vela 滚动升级时旧实例使用 `vela/shared/`；若需混部共享弱状态，可临时显式设置 `shared_state.key_prefix: "vela/shared/"`，全部升级后再改回 `skein/shared/`。
- `shared_state.request_timeout_ms` 是单次弱状态操作的**全往返预算**：覆盖有界通道排队（满队列时 `try_send` 截止感知重试，不在计时器之外阻塞）、连接/握手、请求写入与响应读取；`connect_timeout_ms` 只作为其中连接阶段的子预算，实际总耗时仍受 `request_timeout_ms` 限制。每个外部适配器使用独立工作线程与有界通道，不会在异步运行时内死锁阻塞；超时后丢弃连接，避免半读响应污染后续请求。
- API 采用自实现的最小协议客户端（Redis RESP2 的 `AUTH/SELECT/PING/HGET/HSET/HDEL/HGETALL/HINCRBY/HMGET`；etcd `/v3/kv/put|range|deleterange|txn`），没有引入额外 Redis/etcd 依赖。

**不可用语义与回退**：

- `on_unavailable = "fail"`（默认）：启动时外部后端不可达则 `skein-server run` 以 `unavailable` 失败退出；运行中失联时相关弱状态读写（含配额查询/flush）返回 `unavailable`，`details.reason = "shared_state_unavailable"`、`details.backend = "redis|etcd"`、`details.degraded = false`，并进入 2 秒熔断退避（避免每次请求都等待超时）。不静默切换本地存储，避免多实例状态分裂。
- `on_unavailable = "memory"`：启动时不可达仍可启动，普通弱状态降级到实例本地内存，**月度用量/配额读写降级到本地 `server.db` 的 `node_usage_periods` 表**（持久化本地回退），并在 2 秒后重试外部后端；运行中失联同样降级。降级期间 `/metrics` 的 `skein_server_shared_state_degraded` 为 1、`skein_server_shared_state_up` 为 0、`skein_server_shared_state_errors_total` 递增，`/status` 的 `shared_state` 显示 `degraded: true` 与后端名；外部恢复后自动切回，但降级窗口内写入本地内存/本地 SQLite 的记录不会自动合并回外部后端（跨实例一致性与全局配额在降级窗口内暂停：配额由各实例本地计量，外部恢复后以外部计数为准，需运维知悉可能短暂少计）。
- 每次外部操作失败都计入 `skein_server_shared_state_errors_total`；`/metrics` 与 `/status` 不暴露密码、URL 凭据或记录内容。

示例配置见 `deploy/examples/shared-state-redis.coordination.json`、`deploy/examples/shared-state-etcd.coordination.json`；Compose 可用 `--profile shared-state` 启动本地 Redis（`127.0.0.1:16379`）或 etcd（`127.0.0.1:12379`）。

**部署边界（重要）**：

- 单机多实例或共享卷（NFS/CephFS 等支持 POSIX 锁的 RWX 卷）可直接共享同一 SQLite 文件（同区域小规模）。
- 跨主机/跨区域使用 Redis/etcd 共享弱状态与月度配额；但仍建议各区域实例共享同一套节点持久状态（`server.db` 或统一的数据目录方案），否则 node 注册/VIP/令牌哈希/审计仍不跨实例一致。月度配额计数不再要求共享 `server.db`；SQLite 持久状态（节点/VIP/审计）尚未远程化，跨主机大面积部署仍需评估数据层方案。
- 验证范围：Redis/etcd 适配器已用进程内 RESP2/HTTP JSON 假服务覆盖共享读写、TTL 过滤、prune、AUTH/Basic 认证、熔断、`fail`/`memory` 两种不可用策略、`HINCRBY`/CAS 事务月度用量并发原子性、`request_timeout_ms` 全往返与队列超时、`fetch_max` 跨实例同步；**尚未连接真实 Redis/etcd 实例验证**（本机与 WSL 未安装对应服务），Compose 的 `shared-state` profile 也未实机拉起。

### 4.2 区域感知中继调度

协调服务器把本地 `relay`（若存在）、`relays` 静态目录与 `relay_load` 心跳合并为候选集，选择顺序：

1. 节点 `hello` / `relay.allocate` 中携带的 `preferred_relay_url`（若健康且未满载）；
2. 与协调实例相同 `region`；
3. `priority` 数值更小；
4. 负载率 `(active_sessions + 1) / max_sessions` 更低；
5. `weight` 更大；
6. `relay_id` 稳定排序。

票据绑定选中的 `relay_id`/`relay_url`，并在 `RelayAllocation` 中附带 `fallback_relay_urls`。所有中继满载时返回 `rate_limited`（带 `retry_after_ms`）；无任何中继且为 `signaling_only` 时返回 `unavailable`（`details.reason = signaling_only`）。

### 4.3 实例与节点故障切换

- 每个实例通过 `rollout.advertise_coordination_url` 在目录中公布自身；节点配置写入主协调端点与 `failover_coordination_urls`，并在 `hello` / `peer.sync` / `heartbeat` / `server.draining` 事件中动态学习其他健康实例地址。
- 节点断线重连按候选列表顺序尝试，遇到 `unavailable`（排水/灰度重定向）或连接失败时立即切换到下一个端点；连接成功后更新 `NetworkStatus.server` 与 `EnrolledState.coordination_url`。
- 中继连接失败时依次尝试分配到的 `relay_url`、`fallback_relay_urls` 与配置的 `failover_relay_urls`；全部失败后重新向协调服务器申请分配。
- 实例关闭/节点离线时只清理本实例持有的 `node_presence`，不会误删已迁移到其他实例的节点状态。

## 5. Docker 与 Compose

构建镜像（仓库根目录）：

```bash
docker build -f deploy/docker/Dockerfile -t skein-server:local .
```

Dockerfile 使用多阶段构建，运行镜像为 `debian:bookworm-slim`，非 root 用户 `10001:10001`，包含 `curl` 健康检查。默认 Rust 构建镜像为 `rust:1.100-bookworm`，可通过 `--build-arg RUST_VERSION=1.92-bookworm` 调整。

生成本机多实例集群配置（协调 A/B + 中继 A/B，共享 CA/SQLite）：

```bash
deploy/scripts/bootstrap-cluster.sh
# 如需域名 advertise：
deploy/scripts/bootstrap-cluster.sh --mode domain --domain skein.example.com
```

脚本写入 `deploy/docker/data`（挂载为容器内 `/var/lib/skein-server`）和 `deploy/docker/config` 下四份配置。默认 `loopback` 模式使用本机映射端口：

| 实例 | 协调/信令 | 中继 | Admin | Metrics | Health |
| --- | --- | --- | --- | --- | --- |
| coord-a | 127.0.0.1:17443 | — | 17445 | 19101 | 18081 |
| coord-b | 127.0.0.1:27443 | — | 27445 | 29101 | 28081 |
| relay-a | （容器内 7443，不发布） | 127.0.0.1:17444 | — | 19102 | 18082 |
| relay-b | （容器内 7443，不发布） | 127.0.0.1:27444 | — | 29102 | 28082 |

启动与观测：

```bash
docker compose -f deploy/docker/compose.yaml build
docker compose -f deploy/docker/compose.yaml up -d
docker compose -f deploy/docker/compose.yaml --profile observability up -d
```

Compose 内 `otel-collector` 暴露 OTLP/HTTP（4318）与 Prometheus exporter（8889），`prometheus` 抓取四个实例的 `/metrics`（9090）。默认配置关闭 OTLP；需要时在对应实例设置 `SKEIN_OTLP_ENDPOINT=http://otel-collector:4318`（或写入 `observability.otlp_endpoint`）。

容器内进程为让 Docker 端口映射/同网络 Prometheus 可达，`deploy/scripts/bootstrap-cluster.sh` 生成的配置显式设置 `observability.allow_non_loopback_management=true`，同时 `deploy/docker/compose.yaml` 将所有宿主端口映射限定在 `127.0.0.1`。这是本地多实例示例；生产部署不要让 7445/8080/9100 映射到公网接口，并保持外部防火墙 default-deny。

停止与升级：`docker compose stop coord-a` 会发送 SIGTERM，`stop_grace_period: 330s` 大于默认 `drain_timeout_s=300`，实例会先进入排水（`/readyz` 503、通知节点迁移）再等待中继会话结束。

## 6. Kubernetes

清单位于 `deploy/k8s/`：

- `namespace.yaml`、`pvc.yaml`（`skein-data`，默认 ReadWriteMany）；
- `init-job.yaml`：一次性引导 Job（生成 CA/证书/票据密钥/DB，证书 SAN 含 headless Service 通配符）；
- `configmap.yaml`：`coordinator.json` 与 `relay.json` 模板；
- `coordination-statefulset.yaml`（2 副本）与 `relay-statefulset.yaml`（2 副本）：`RollingUpdate`、`startup/readiness/liveness` 探针、`preStop` 调 `skein-server drain`、`terminationGracePeriodSeconds: 330`、只读根文件系统、`drop ALL`、资源请求/限制；
- `services.yaml`（headless + ClusterIP）、`pdb.yaml`、`networkpolicy.yaml`、`servicemonitor.yaml`（可选 Prometheus Operator）、`kustomization.yaml`。

部署步骤：

```bash
# 1. 构建并推送镜像到你的 registry，并替换清单中的 skein-server:local
# 2. 按实际环境修改 pvc.yaml 的 StorageClass、configmap.yaml 的 network_id/cidr/limits
kubectl apply -f deploy/k8s/namespace.yaml
kubectl apply -f deploy/k8s/pvc.yaml
kubectl apply -f deploy/k8s/init-job.yaml
kubectl -n skein-system wait --for=condition=complete job/skein-bootstrap --timeout=180s
kubectl apply -k deploy/k8s
# 可选：kubectl apply -f deploy/k8s/servicemonitor.yaml
```

说明与限制：

- StatefulSet 名称固定为 `coordination` / `relay`，headless Service DNS 形如 `relay-0.skein-relay-headless.skein-system.svc.cluster.local`；`SKEIN_RELAY_ID=$(POD_NAME)`、`SKEIN_INSTANCE_ID=$(POD_NAME)` 与 `SKEIN_RELAY_ADVERTISE_URL` 使多副本拥有唯一 ID 与地址。`coordinator.json` 的静态 `relays` 与示例中的 `relay-0/1` 对应；新增 relay 副本后如果共享 SQLite，`relay_load` 心跳会自动发现新实例（也可同步更新 ConfigMap）。
- 外部真实客户端需要可路由的中继/协调地址：将 `SKEIN_RELAY_ADVERTISE_URL`、`SKEIN_COORDINATION_ADVERTISE_URL` 改为外部 DNS/LoadBalancer/NodePort 地址，并按需把 `skein-relay` / `skein-coordination` Service 改为 `LoadBalancer` 或使用 L4 入口。示例中的 ClusterIP 仅适合集群内冒烟。
- 当前 `networkpolicies` 允许集群内任意来源访问 `7443/7444`、以及任意命名空间访问 `8080/9100`；生产环境应收紧为节点出口 IP 与监控命名空间。
- K8s ConfigMap 为 Pod 内监听显式设置 `observability.allow_non_loopback_management=true`（Service 探针/ServiceMonitor 需要访问 Pod IP）；这仅限集群内部。不要通过 LoadBalancer/NodePort 暴露 7445/9100/8080，并按上述 NetworkPolicy 收紧来源；从集群外验证这些端口不可达。
- 多区域部署建议按区域使用独立 StatefulSet（覆盖 `SKEIN_REGION` / `SKEIN_RELAY_REGION`）与独立共享存储；跨区域共享一个 SQLite 文件不适合高延迟链路。
- 本仓库的开发环境没有 Docker/Kubernetes 运行时，因此上述清单做了 YAML/JSON 静态校验，但**未在本环境实际拉起 Docker 或 K8s 集群验证**。

## 7. 配置热加载

配置项及生效方式：

- **可热更**：`limits.*`、`observability.*`（除 `log_format`）、`rollout.canary*` / `drain_timeout_s` / `cert_ttl_s` / `relay_ticket_ttl_s` / `node_offline_timeout_s` / `hot_reload`、`relays.*`、`relay.max_sessions` / `weight` / `priority` / `region` / `advertise_url`、`coordination.listen`、`relay.listen`、`shared_state.instance_heartbeat_s` / `instance_ttl_s`，以及磁盘上的证书/私钥/CA/票据密钥文件（重新读取并热切换）。
- **需重启**：`role`、`data_dir`、`network.*`、`rollout.admin_listen`、`rollout.instance_id`、`shared_state.backend` / `url` / `key_prefix` / `username` / `password_file` / `ca_file` / `connect_timeout_ms` / `request_timeout_ms` / `on_unavailable`、`observability.log_format`。这些字段变化会被报告在 `restart_required` 中，运行时保留旧值，其余可热更字段仍会生效。外部后端密码/CA 文件内容变更同样需重启（启动时读取）。

触发方式：

1. `rollout.hot_reload = true` 时后台每秒比较配置文件哈希；
2. Unix `SIGHUP`（`systemctl reload` 或 `kill -HUP`）；
3. `skein-server reload --config <file>`（通过 mTLS admin 面触发）。

行为保证：

- 先完整校验新配置；非法 JSON/字段不会影响运行中的配置，返回 `reloaded=false` 与 `rejected_reason`，并记录审计/指标。
- 监听地址变化时先绑定新 QUIC/TCP 监听器，成功后停止旧 accept 循环；旧 QUIC endpoint 会保留到已有连接关闭或超过 `drain_timeout_s`，已有连接不中断。TCP 旧监听立即停止接受新连接，已接受连接继续。
- TLS 证书更新使用 `Endpoint::set_server_config`（仅影响新连接）与 TCP acceptor 槽热替换；已有 TLS 会话不受影响。
- 热加载成功后 `skein_server_config_generation` 递增；审计记录 `config.reload`（含 `changed_fields`、`restart_required`）。

## 8. 证书与密钥轮换

脚本：`deploy/scripts/gen-certs.sh`（初始化）、`deploy/scripts/rotate-certs.sh`（轮换并可选 reload）。

### 8.1 服务端 / 管理证书

```bash
deploy/scripts/rotate-certs.sh --config /etc/skein/server.json --kind server --reload
```

- 使用现有 Node CA 重签 `server.crt`/`server.key`，保留现有 SAN，可追加 `--server-name`；旧文件备份到 `<data_dir>/backups/rotate-<UTC>/`。
- `--reload` 调用 `skein-server reload`，协调与中继的新连接立即使用新证书；旧连接继续。
- 回滚：停止/排水实例 → 从备份目录复制回原文件 → 启动/重载。
- `--kind admin-server` 重签管理面证书；运行中执行 `skein-server reload`（或热加载）时，协调、中继与管理面 TLS acceptor 均会刷新，仅影响新连接，已有连接继续。`cert rotate` 本身只写入文件，需要随后 reload（或由 CA 切换监控自动触发热加载）。

### 8.2 中继票据密钥（零中断双公钥）

```bash
deploy/scripts/rotate-certs.sh --config /etc/skein/server.json --kind ticket --reload
```

- 生成新 Ed25519 密钥，旧公钥写入 `ticket.pub.prev`，旧文件备份。
- 中继实例在 `ticket_public_key_file` 之外自动加载 `ticket_public_key_previous_file`（未配置时默认检查数据目录的 `ticket.pub.prev`），因此过渡窗口内新旧票据均可验证。
- 过渡窗口至少覆盖 `rollout.relay_ticket_ttl_s`；确认所有实例已重载后，可删除 `ticket.pub.prev` 并重启/重载。

### 8.3 CA 滚动（Node CA / Admin CA）

`cert ca-cutover begin` 自动编排 Node CA 与 Admin CA 的“双信任 → 提升 → 清理”：

1. **双信任期（`dual_trust`）**：生成或复用 `ca-rollover.crt/key` 与 `admin-ca-rollover.crt/key`，写入 `ca-cutover.json`；运行中的协调/中继 TLS 自动同时信任新旧节点 CA，管理面同时信任新旧 Admin CA。节点注册/续期响应返回规范化拼接的“旧 + 新”CA 包；心跳返回 `ca_rotation_required=true`，agent 自动续期并原子保存双 CA 包。服务端仍用当前 CA 签发节点证书与承载服务端证书，因此本阶段可安全 `rollback`。
2. **自动提升（`promoted`）**：宽限期到且所有已注册、未吊销节点（含离线节点）都确认双 CA 信任与现有签发 CA 后，自动备份旧 CA 为 `ca-previous.*`/`admin-ca-previous.*`，将 rollover 提升为 active，以新 Node CA 重签协调/中继服务器证书、以新 Admin CA 重签管理服务端与 `admin.crt/key`（保留 SAN/CN），生成新的 `admin-server` TLS。协调/中继/管理监听器由运行时监控任务自动热加载，不需要手工改配置。离线节点会阻塞自动提升直到重新上线确认或被吊销；紧急情况可由运维显式执行 `promote` 强制推进。
3. **自动清理（`complete`）**：再经过一个宽限期且所有已注册、未吊销节点（含离线节点）确认已用新 CA 重新签发客户端证书后，移除 previous/rollover 文件；之后只信任 active CA。节点心跳/续期自动完成，无需逐个手动重启；未确认节点会继续阻塞清理并保留旧 CA，直到上线确认、吊销或运维强制 `complete`。
4. 运维命令：`cert ca-cutover status` 查看阶段、时间与 CA SHA-256；`promote`/`complete` 可提前推进；`rollback` 仅在 `dual_trust` 阶段允许，撤销 rollover 并保留原 active CA。`rollout.admin_listen` 的 TLS 随配置热加载刷新。
5. 多实例部署必须共享同一数据目录/状态文件，或由运维把一个实例生成的 rollover CA 文件分发到各实例后再执行 `begin`，确保所有实例使用同一对 rollover CA；当前自动化端到端测试覆盖单实例与真实节点，多实例仍需预生产演练。

## 9. 灰度升级、排水与回滚

### 9.1 排水

- `skein-server drain --config <file> [--reason ...]` 或 `SIGTERM`（正常关闭）触发：
  - `/readyz` 立即返回 `503`（`draining`）；
  - 拒绝新的 `node.register`、`node.hello`、`relay.allocate`（返回 `unavailable`，`details` 带 `reason=draining`、`retry_after_ms`、`coordination_urls`、`relay_directory`；不消耗注册令牌）；
  - 向所有在线事件订阅节点广播 `server.draining`，节点立即切换到其他健康协调端点；
  - 已有信令连接、心跳、证书续期与在途中继会话保持；`relay.drain` 等待在途中继会话完成至 `drain_timeout_s`，超时强制关闭。
- `skein-server resume` 取消排水并把 `/readyz` 恢复为 `200`。
- Kubernetes `preStop` 调用 `skein-server drain --admin-url https://127.0.0.1:7445`，随后 `SIGTERM` 由 `terminationGracePeriodSeconds` 覆盖排水窗口。

### 9.2 灰度准入与回滚

- 实例可设置 `rollout.canary = true` 与 `rollout.canary_traffic_percent = 0..100`（或启动 env `SKEIN_CANARY` / `SKEIN_CANARY_PERCENT`）。
- 准入使用确定性哈希 `SHA-256(instance_id || ":" || node_id) % 100 < percent`：未命中的节点在 `register`/`hello` 阶段收到 `unavailable` + `reason=canary_rollout` + 健康稳定实例列表；`register` 在消费一次性令牌**之前**拒绝，因此令牌不会浪费。
- 运行期调整：`skein-server rollout set-canary --instance-id <id> --percent <0-100>`（写入共享 `server_meta` 的 `rollout:<id>`，所有实例心跳会读取）。`--percent 0` 等效回滚/停止灰度准入。
- 配合镜像/配置版本回滚（K8s `kubectl rollout undo statefulset/relay`、Compose 切回旧镜像 tag）：先 `drain` 新实例，等待节点迁移，再替换/回滚实例；新旧版本协议兼容由 `rollout.min_protocol_version` / `max_protocol_version` 协商保护。
- 当前未实现自动“金丝雀指标评估 → 自动 promote/rollback”；需运维或外部发布系统根据 Prometheus 指标（`skein_coordination_canary_rejections_total`、错误率、延迟直方图）决策。

## 10. 可观测性

### 10.1 健康与状态

`observability.health_listen`：

- `GET /livez` → `200 ok`（进程存活）；
- `GET /readyz` → `200 ready`；排水或未就绪 → `503 draining/not ready`；响应头 `X-Skein-Pid` 标识当前服务进程，供后台 `quickstart` 核验实例身份；
- `GET /status` → JSON（region、role、instance_id、version、draining、ready、config_generation、uptime、online_nodes、active_relay_sessions）。

`observability.metrics_listen`：`/metrics`（Prometheus 文本）、`/livez`、`/status`。

`observability.health_listen`、`observability.metrics_listen` 与 `rollout.admin_listen` 默认且在校验中要求绑定回环（`127.0.0.1`/`::1`）；仅当显式设置 `observability.allow_non_loopback_management=true`（容器/K8s 内部）时才允许非回环地址。单机/公网入口通常只暴露协调 `7443` 与中继 `7444`（UDP+TCP）。

### 10.2 Prometheus 指标

在 M3 指标基础上 M5 新增/扩展：

- 协调：`skein_coordination_requests_total{method}`、`skein_coordination_request_duration_seconds`（直方图）、`skein_coordination_rpc_errors_total{method,code}`、`hello_total`、`heartbeats_total`、`peer_updates_total`、`address_updates_total`、`goodbye_total`、`canary_rejections_total`、`connections_active`、`event_subscribers`；
- 中继：`skein_relay_pending_sessions`、`skein_relay_capacity_sessions`、`skein_relay_rejections_total{reason}`、`skein_relay_session_duration_seconds`（直方图）、`skein_relay_session_bytes_total`、`skein_relay_quota_rejections_total`、`skein_relay_rate_limit_rejections_total`；可选 `skein_relay_node_usage_bytes{node_id}`（仅 `observability.metrics_per_node_labels=true`，默认关闭防止高基数）；
- 实例：`skein_server_build_info{region,role,instance_id,version}`、`skein_server_uptime_seconds`、`skein_server_draining`、`skein_server_ready`、`skein_server_config_generation`、`skein_server_config_reloads_total`、`skein_server_config_reload_failures_total`、`skein_server_canary_traffic_percent`、`skein_server_trace_dropped_spans_total`。

所有指标都带 `region`、`role` 标签（保持既有指标名兼容）。

### 10.3 OpenTelemetry（可选，默认关闭）

配置（默认 `otlp_endpoint: null`，不建立任何外部连接、不引入外部 SDK 依赖）：

```json
{
  "observability": {
    "otlp_endpoint": "http://otel-collector:4318",
    "otlp_timeout_ms": 3000,
    "otlp_service_name": "skein-server",
    "otlp_ca_file": null,
    "trace_sample_ratio": 0.05
  }
}
```

- 内置 OTLP/HTTP JSON 导出器（`POST <endpoint>/v1/traces`），批量 64 spans / 1 秒刷新，队列满时丢弃并增加 `skein_server_trace_dropped_spans_total`。
- HTTPS endpoint 需 `otlp_ca_file` 指向信任 CA（否则启动/重载拒绝配置）；OTLP/gRPC 未实现，请使用 collector 的 HTTP receiver（默认 4318）。
- Span 覆盖：`coordination.<method>`（method、transport、node_id、duration_ms、结果 code）、`relay.register`、`relay.session`（session_id、relay_id、node_a/b、duration_ms、session_bytes）、`config.reload`。不记录请求体、载荷字节、令牌、票据或私钥；敏感属性名会被丢弃，值中的 PEM/`skein_enroll_`/`password=`/`token=` 会替换为 `[redacted]`。
- 采样由 `trace_sample_ratio` 控制；OTLP 关闭时 `TraceRecorder` 为无操作，不产生后台任务。

### 10.4 日志与审计

- 结构化日志字段：组件上下文、`instance_id`、`node`、`relay_id`、`session`、`code`、`remote`、耗时/字节；日志不输出载荷、令牌、私钥或完整请求体。
- 审计（`server_audit`）：`node.register`、`cert.renew`、`relay.allocate`、`node.revoke`、`token.*`、`vip.*`、`config.reload`（success/failure + `changed_fields`/`restart_required`）、`instance.drain`/`resume`、`rollout.set`；不记录令牌/私钥/票据。

## 11. 备份与恢复

需要备份的内容（`<data_dir>`）：

- `server.db`（含 WAL/SHM 时先停实例或使用 SQLite 在线备份）：节点、令牌哈希、VIP、月度用量、实例目录、弱状态、审计；
- `ca.crt`/`ca.key`、`admin-ca.crt`/`admin-ca.key`、`server.crt`/`server.key`、`admin-server.*`、`admin.crt`/`admin.key`、`ticket.pub`/`ticket.key`（及 `.prev`）、`server.json`。

恢复步骤：停止所有实例 → 恢复文件并确保私钥 `0600` → `skein-server check --config <file> --check-files` → 启动一个协调实例 → 启动其余实例与中继 → `skein-server --json instances list` / `status --live` 验证。

## 12. 压测与故障演练

可重复运行脚本（默认 release；`PROFILE=debug` 可快速本地验证）：

```bash
deploy/scripts/fault-drill.sh > /tmp/skein-fault-drill.json
deploy/scripts/load-test.sh   > /tmp/skein-load.json
```

底层工具 `crates/skein-agent/examples/m5_drill.rs` 支持：

- `rolling`：两协调实例 + 两节点；触发排水，等待全部节点迁移并校验 `/readyz`；
- `failover`：两协调实例 + 节点；直接停止主协调信令端点，等待切换到备用；
- `load`：多对节点并发建立中继会话，通过 `RunningNode::inject_packet` 注入真实 IPv4 包并统计 payload/relay 吞吐；
- `quota`：小配额下注入流量，校验 `relay_quota_rejections`、持久化月度用量与配额边界。

实测记录与参数见 `docs/operations/benchmarks.md`。

## 13. 已知限制与未验证项

- **跨主机多区域共享弱状态**：`WeakState` 已支持 SQLite、内存、Redis、etcd；SQLite 与 Redis/etcd 适配器均通过单测/假服务验证，真实 Redis/etcd、Docker/K8s 与跨区域网络延迟下的长时间稳定性未实机验证。
- **多副本 relay 的唯一 relay_id**：每个 relay 实例必须使用唯一 `relay_id` 与可达的 `advertise_url`；K8s 示例通过 StatefulSet pod 名与 env 覆盖实现，Compose 通过独立配置文件实现。
- **Docker / Kubernetes 实机验证**：当前构建环境没有 Docker/Kubernetes，仅完成 YAML/JSON 静态校验与脚本语法校验；首次上线前请按本文档在预生产集群验证。
- **CA 自动切换的多实例分发**：自动双信任/提升/清理与节点确认已在单实例 + 真实 agent 端到端测试通过；多实例若不共享数据目录，仍需人工保证 rollover CA 文件与状态一致。
- **OTLP**：仅支持 OTLP/HTTP JSON，不支持 gRPC；HTTPS 需自备 CA 文件。
- **cargo audit**：CI 已集成 `cargo audit`；本次本地环境因 crates.io 镜像（rsproxy）返回 502/504 且 GitHub Release 下载超时，未能在本机完成真实 advisory 扫描（详见 `docs/operations/benchmarks.md` 的“未验证项”）。
- **Windows / macOS 运行时**：CI 配置执行跨平台 `cargo check` 与单测；Windows 10 原生非管理员已验证 `skein-server init/run`、健康/指标/令牌、`skein-agent` 入网与 daemon `--no-tun` 双节点直连（`docs/operations/windows-acceptance.md`），但服务器多实例故障切换尚未在 Windows/macOS 原生环境验证；macOS 整体未原生验证。
- **大规模/真实公网带宽基准**：本地 loopback 小样本结果不代表生产容量；请在目标硬件与网络环境用 `load-test.sh` 重新测量。
