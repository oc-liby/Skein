# 安全、审计与可观测性

## 1. 安全目标与信任模型

### 1.1 资产

- SSH 凭据（密码、私钥、口令、代理密码）；
- 主机配置、分组、标签与未来会话/终端数据；
- 本地 IPC 令牌与数据库；
- 节点身份私钥、节点证书、中继票据；
- 审计日志与事件日志的完整性。

### 1.2 信任假设

- 运行同一 OS 用户/会话的本机进程可以调用 CLI 与访问用户数据目录；产品通过权限位、HMAC 令牌、Unix peer UID 与审计约束“其他用户/错误的本地进程”，而非防御已被完全控制的同用户恶意软件。
- 外部 AI 工具被视为**不受信任的调用方**：只能使用 `skein` CLI 暴露的能力与 `credential_ref`，不能读取秘密或绕过 daemon 访问存储。
- 协调/中继服务器由用户自行部署；客户端不默认信任任何官方或第三方服务器。
- 中继服务器被设计为“诚实但好奇”也不可见明文：节点间端到端加密，中继只转发密文。

## 2. 威胁与对策

| 威胁 | 影响 | 当前（M0–M6） | 后续/限制 |
| --- | --- | --- | --- |
| 同机其他用户/远程网络连接 IPC | 越权操作产品 | Unix Socket/令牌 `0600`、目录 `0700`、`SO_PEERCRED` UID 校验、HMAC 双向认证；Windows 命名管道/令牌显式仅当前用户 DACL + 拒绝远程管道客户端；WSL 仅允许显式 `tcp://127.0.0.1:<port>` 回环 TCP、拒绝非回环对端并保留 HMAC 双向认证；Windows 原生已实测管道仅当前用户 DACL 与令牌文件受保护 ACL（见 `docs/operations/windows-acceptance.md`） | 跨用户拒绝访问自动化测试与数据库文件 ACL（后续） |
| 本地进程冒充 daemon | 骗取令牌或伪造响应 | 服务端反向 HMAC 证明（覆盖 nonce/session_id/版本） | 保持 |
| 重放旧握手/旧请求 | 未授权操作 | 每次连接新 nonce + 会话绑定；幂等键 24h；协调短期 Ed25519 票据绑定节点对/会话/配额/nonce；未启用 0-RTT | 多实例共享幂等/票据状态（M5） |
| 明文秘密进入日志/LLM | 凭据泄露 | Host 请求 `deny_unknown_fields`；CLI 无秘密参数；`credential.import` 仅 stdin 单向写入且响应/审计/事件/日志无明文；审计只记元数据 | 持续回归测试（已覆盖密码/私钥/口令） |
| SQL 注入 | 数据库泄露/破坏 | 全部参数化查询；排序字段白名单；LIKE 通配符转义 | 保持 |
| 超大帧/畸形 JSON 耗尽资源 | DoS/崩溃 | 16 MiB 帧上限；严格帧头/长度校验；握手 5s 超时；每连接 32 个在途请求上限、排队背压、10s 获取超时与 150s/等待宽限硬超时；出站队列上限 256 | 保持并压测 |
| 幂等键冲突/误用 | 重复创建或错误复用结果 | 指纹包含 method + canonical params；冲突返回 `idempotency_conflict`；单资源写与幂等记录同事务 | 批量并发优化（M2） |
| 并发覆盖配置 | 数据丢失 | 所有主机/分组带 `revision` 乐观锁；冲突返回当前版本 | 保持 |
| 供应商/参考项目许可证污染 | 法律风险 | 仅借鉴设计，不复制 GPL/AGPL 源码；全部 Rust 原创实现；生成 `THIRD_PARTY_LICENSES.md` 与 CycloneDX 1.5 `sbom.cdx.json` 并纳入 CI 一致性检查 | 发布签名依赖发布者证书/密钥（脚本与 CI 占位已交付） |
| 中继窃听/篡改 | 会话泄露 | 已实现并测试：外层 mTLS + 节点间内层 TLS 1.3 mTLS（`vela-node-e2e/1`）；中继只转发密文，集成测试抓取中继可见字节断言不含明文；中继校验节点证书、吊销与票据 | 加强审计/多区域（M5） |
| 中继滥用/放大 | 带宽消耗/被当作代理跳板 | 短期票据、节点主动出站、每节点带宽/并发/时长/UTC 月字节配额、每节点待配对上限、连接限流、allow/deny、认证失败封禁；中继不解析载荷；M5 经 `WeakState` 按月共享用量并在会话中定期 flush/同步（SQLite `node_usage_periods`；Redis `HINCRBY`/`HMGET`；etcd CAS 事务；`memory` 回退时本地 `server.db`）；弱状态与月度配额支持 Redis/etcd（`password_file` 读凭据、支持 `rediss`/`https` + `ca_file`） | 全局异常检测（后续）；真实 Redis/etcd 与跨区域部署未实机验证 |
| 恶意注册令牌爆破 | 未授权节点入网 | 一次性短期令牌、SHA-256 哈希存储、原子消费、恒定时间比较、统一错误、每 IP 连接限流与认证失败封禁、审计；令牌不进入数据面；灰度/排水拒绝发生在消费令牌前 | 分布式限流/告警（后续） |
| 协调 UDP 绑定端点被用于放大/探测 | 反射流量 | 绑定端点只处理 `VELA-BIND/1 <nonce>`（nonce 8–64 字符可见 ASCII），响应仅回显观察到的源地址与 nonce，无状态、不写日志/存储；最小请求/响应比约 1:2，且协调 UDP 端口同时承载 QUIC 连接限流 | 无独立按 IP 限流（后续可复用连接限流器） |
| 节点私钥/证书泄露或滥用 | 节点身份被冒用 | Ed25519 私钥 0600/目录 0700、原子写；Node CA 与 Admin CA 分离（节点证书无法访问 Admin 面）；每次 RPC 与中继连接复查吊销；`node.revoked` 事件；M5 支持 `cert rotate` 与票据双公钥过渡 | OS Keychain/TPM 保护（后续） |
| 管理面越权 | 任意建节点/吊销/分配 VIP/热加载/灰度/排水 | Admin 监听使用独立 Admin CA 的 mTLS 客户端证书；管理操作只在自部署服务器显式配置的端口开放；daemon/CLI 不内置官方管理端点；M5 新增 reload/drain/resume/rollout/instances/relays 均经同一 mTLS Admin 面并写审计；暂不支持按管理员角色细分权限 | 最小权限/RBAC 与审计告警增强（后续） |
| 依赖供应链 | 后门/漏洞 | `Cargo.lock` 锁定、最小依赖、Clippy `-D warnings`；可重复生成的全平台许可证清单与 CycloneDX SBOM；CI 运行 `cargo audit` 并检查供应链文件一致性；M6 增加 `SHA256SUMS`、更新清单 Ed25519 签名验证器与 Wintun 固定哈希下载 | Windows/macOS 真实签名证书与 `cargo audit` 实跑依赖 CI/发行环境 |
| 明文凭据落盘 | 本地泄露 | OS Keychain 优先 + 0600 主密钥信封加密文件后备（XChaCha20-Poly1305，AAD 绑定 ref/kind）；SQLite 仅元数据；禁止明文降级 | 保持；轮换/迁移（M2 后续） |
| 本地转发端口暴露 | 局域网/公网访问本机服务 | `forward` 默认仅绑定 `127.0.0.1`；绑定非回环地址必须显式 `allow_non_loopback=true` 并写审计；目标服务必须显式定义为 `service` 且通过 CIDR/端口策略；无通配目标策略 | 端口访问确认 UI 细化与按用户范围限制（后续） |
| 转发被当作任意代理跳板 | 绕过网络边界访问目标内网 | 目标必须位于虚拟网段且与 `node_id` 当前 VIP 一致；`allowed_cidrs`/`denied_cidrs`/`allowed_ports`/`denied_ports` 校验；策略拒绝返回 `permission_denied` 并审计；`loopback_proxy` 仅允许目标 Agent 显式 `service_proxies` 白名单中的 `127.0.0.1` 端口（不能填写任意目标地址，最多 32 项），且目标须声明 `service-proxy` 能力 | 每租户/每节点服务 ACL 与 M5 策略分发 |
| 目标侧 loopback 代理被滥用 | 目标 Agent 成为任意本地端口转发器 | 白名单只能由目标机配置/部署（`service_proxies`，仅 `127.0.0.1:<port>`），不提供远程动态开放接口；每个代理限制并发 128、仅绑定节点 VIP（不绑定 `0.0.0.0`/宿主 LAN），停止/退出释放监听；修改服务目标绑定与服务创建写审计，内嵌节点监听/错误/停止发布 `service.proxy.state` | 独立远程 Agent 暂无反向控制通道，事件仅日志/`run --json` 可见；后续可加受 mTLS 保护的控制 RPC |
| SSH 主机证书伪造/过期/吊销未处理 | 中间人/冒用主机 | M6 在 `skein-core::ssh` 自实现 known_hosts 解析：`@cert-authority` 签名与有效期校验、主体匹配、critical options 拒绝、`@revoked`（叶子或 CA）检查、通配符与 hashed 主机匹配；未配置 CA 时 `strict`/`accept_new` 拒绝主机证书 | 需管理员保护 `known_hosts` 中的 CA 信任条目 |
| 桌面自启写入恶意路径 | 劫持启动项 | 自启仅写当前用户配置（`~/.config/autostart`、`~/Library/LaunchAgents`、HKCU Run），执行路径为当前 `skein-gui`，参数固定 `--minimized`；路径按 XDG/XML/Windows 规则转义；不提升权限；Windows HKCU Run 写入与移除已实机验证（`docs/operations/windows-acceptance.md`） | macOS LaunchAgent 原生写入与卸载清理需实机验收 |
| 本机 PTY shell 继承高权限 | 以 daemon 身份执行任意命令 | 本机 shell 只由已认证本地 IPC 的 `session.open kind=local` 创建，不经过 SSH、不读取主机凭据；默认用户态 daemon 仅具当前用户权限，GUI 对话框与文档明确提示系统服务/管理员 daemon 会继承高权限 | 以管理员或 `LocalSystem` 运行 daemon 时本机 shell 即高权限；需用户显式选择系统服务模式 |

## 3. 本地 IPC 安全

- 默认端点只允许本地 Unix Socket / Windows Named Pipe；WSL Linux daemon 可显式使用仅绑定 `127.0.0.1` 的 loopback TCP，daemon 不监听任何非回环网络接口。
- Unix：
  - 数据目录 `0700`，`run/` `0700`，`daemon.sock` 与 `ipc.token` `0600`；
  - 接受连接前校验 `SO_PEERCRED` UID == daemon 有效 UID；
  - 客户端读取令牌时若发现 `mode & 0o077 != 0` 拒绝连接（`auth_failed`）。
- 认证：
  - 32 字节随机令牌，握手时必须完成双向 HMAC-SHA256 证明（客户端证明 + 服务端证明）；
  - nonce 32 字节随机、每次连接独立；`session_id` 绑定连接；常量时间校验；
  - 认证失败的 `Goodbye` 只携带通用错误，不泄露期望证明。
- 协议：
  - 帧魔数/版本/类型/flags/长度严格校验，未知值拒绝；
  - JSON 反序列化对公共请求模型启用 `deny_unknown_fields`，防止未定义字段被误当成能力；
  - 错误响应统一 `SkeinError`，不返回 SQL、路径细节以外的内部状态（数据库错误仅给通用描述）。
- Windows：
  - `first_pipe_instance(true)` 防同目录双 daemon；
  - 命名管道使用显式仅当前用户 SID 的 DACL，并设置 `PIPE_REJECT_REMOTE_CLIENTS`；首次与后续实例均使用该安全属性；
  - 令牌文件创建时应用仅当前用户 DACL（禁用继承），读取时校验有效 DACL 只含当前用户允许 ACE，拒绝符号链接/特殊文件；Unix 上对应校验 `mode & 0o077 == 0` 且必须为普通文件；
  - Windows 原生运行时已实测：运行中 daemon 管道 SDDL 仅含当前用户 SID 允许 ACE，令牌文件 `AreAccessRulesProtected=True` 且仅当前用户 ACE；全工作区亦通过交叉编译与单测。跨用户拒绝访问自动化测试与数据库文件 ACL 仍未实现（见 `docs/operations/windows-acceptance.md`）。

## 4. 凭据与日志脱敏

- 详见 `credential-model.md`：秘密只存在 OS Keychain 或 0600 主密钥信封加密文件（`<data_dir>/vault/`），主机/事件/审计只含 `credential_ref`。
- 主机请求模型拒绝未知秘密字段；`skein credential import` 只从 stdin 单向读写入口接收秘密，响应仅元数据；不存在秘密读取 RPC。
- 代理凭据同样只通过 `proxy_credential_ref` 引用保险库；代理 URL 拒绝 `user:pass@` 明文密码；敏感设置 `proxy.default_credential_ref` 只存引用。
- 主机导入文档使用严格 `deny_unknown_fields`（包括嵌套主机对象），含 `password`/`private_key` 等字段直接拒绝；导入导出只含配置与 `credential_ref`。
- 审计查询/NDJSON 导出在存储层对 `details_json` 递归脱敏；`skein diagnose` 与内存日志环形缓冲在写入前调用统一脱敏（敏感字段名、PEM 私钥块、URI 密码、`key=value` 片段），路径中的主目录替换为 `~`。
- 已通过真实 sshd 集成测试扫描日志响应、事件与数据目录文件，断言密码、私钥内容、口令不会以明文出现。
- 注册令牌与节点身份卫生（M3）：
  - `skein-server` 只保存令牌 SHA-256 哈希并原子消费；`skein network token create` 的明文令牌只出现在单次响应中，不写 daemon 数据库、审计或日志，且禁止进入 `batch`;
  - `network_configs` 不保存令牌/节点私钥；节点材料 `<data_dir>/network/{node.key,node.crt,ca.crt,enrolled.json}` 为 `0600`（目录 `0700`），`enrolled.json` 不含令牌；
  - `node.deploy` 将一次性令牌写入本地与远端临时文件（0600），enroll 后立即删除；审计只记主机、节点名、服务模式、二进制 SHA-256/大小与路径；
  - 中继/协调日志不记录票据、令牌、私钥或转发载荷；中继只观察密文，测试通过观察钩子验证无应用明文。
- 结构化日志（`tracing`）原则：
  - 记录 `connection_id`、`session_id`、`client`、`error.code`、`operation_id`、`topic`、计数与耗时；
  - 不记录令牌、HMAC 证明、请求完整 params、秘密、终端输入/输出、SSH 载荷或文件内容；
  - SSH 连接/认证/重连/PTY/本机 PTY/exec 日志只记录 session_id、session kind/shell、operation_id、主机/节点 ID、字节数、耗时、offset/seq 与错误码；不记录终端输入/输出；
  - 本机 PTY shell 以 daemon 运行账户权限启动本地 shell，不接触主机凭据（`credential_ref`/`host_key_fingerprint` 为空）；`session.open` 审计只记录 `kind`、`shell`、`cols`/`rows`（SSH 另记 `host_id`），不记录环境变量或终端内容；
  - `session.output` 是 ephemeral 内存事件，不写入 `event_log`；`session.send` 审计只记录字节数；非交互 `exec` 的 stdout/stderr 仅按显式上限（默认 1 MiB、最大 2 MiB）保存在 `operations.result_json` 供 `operation get/wait` 读取，不进入审计详情或 tracing。
  - 错误消息在进入日志前经过统一格式化；未来对外部输入（主机名/备注）做控制字符清理以防止日志注入（阶段一校验拒绝控制字符）。
- 审计日志（`audit_log`）只含方法、资源、actor、结果、错误码、请求 ID、幂等键与极简 details。

## 5. 审计模型

### 5.1 当前记录范围

| 操作 | 审计 outcome | 写入位置 |
| --- | --- | --- |
| 主机/分组成功写操作 | `success` | 与业务写入同一 SQLite 事务 |
| 幂等命中 | `replayed` | 分发层（响应前） |
| dry-run 写操作 | `dry_run` | 分发层（响应前） |
| 写操作失败 | `failure` + `error_code` | 分发层（外层捕获） |
| 批量（顶层） | `success` / `replayed` / `dry_run` + 汇总 | 分发层 |
| `host.test_connection`/`exec.start` 启动、`operation.cancel` | `success` / `dry_run` / `replayed` | 分发层（exec 仅记 command_bytes/目标，不记命令正文） |
| `sftp.put`/`sftp.get` 启动 | `success` / `dry_run` / `replayed` | 分发层（只记方向/大小上限/分块/校验/续传，不记文件内容） |
| `host.import` | `success` / `dry_run` / `replayed` | 导入事务写成功审计；dry-run/重放/失败由分发层补记（只记数量/冲突/Warning 计数） |
| `settings.set` | `success` / `dry_run` / `replayed` | 设置事务写成功审计；敏感项只记 key 与 credential_ref |
| 凭据导入/改标签/删除 | `success` / `dry_run` / `replayed` | 分发层（导入只记 kind/fingerprint；秘密不入审计） |
| 会话 open/send/resize/close | `success` / `dry_run` / `replayed` | 分发层（open 记 `kind`/`shell`/`host_id`/`cols`/`rows`；本机 `host_id` 为空；send 只记字节数，不记终端输入） |
| `network.connect`/`network.disconnect` | `success` / `dry_run` / `replayed` | 分发层（只记 network_id/node_name/URL/模式/是否需注册，不记令牌） |
| `network.token.create` | `success` / `dry_run` | 分发层（只记 token_id/network/tenant/expires/max_uses，不含 token 明文） |
| `network.set_direct_mode` | `success` / `dry_run` / `replayed` | 分发层（只记 direct_mode） |
| `network.server.list/create/update/delete` | `success` / `dry_run` / `replayed` / `failure` | 分发层（只记 id/名称/URL/网络/`admin_configured`/deleted；不记 `admin_*_file` 路径或证书内容；list 只读不写审计） |
| `network.server.deploy` 启动 | `success` / `dry_run` | 分发层（主机 ID、服务器名、公网地址、网络名、端口、`force`、二进制大小/架构/SHA-256；不记 Admin 密钥/令牌/文件内容） |
| `sftp.list` | `success` / `dry_run` / `failure` | 分发层（记目标 host/session、路径、返回/总条数、是否截断、上限/超时；不记文件内容） |
| `service.create/update/delete` | `success` / `dry_run` / `replayed` | 分发层（记 service_id/名称/节点/协议/目标 VIP/端口与 `target_binding`；更新记录 patch；策略拒绝在失败审计中记录 `error_code=permission_denied`） |
| `forward.create/update/delete/start/stop` | `success` / `dry_run` / `replayed` | 分发层（记 forward_id/service_id、监听地址/端口、并发/空闲限制、`allow_non_loopback`、状态；不记载荷；端口冲突/策略拒绝在失败审计中记录稳定 error_code） |
| `node.enroll` | `success` / `dry_run` | 分发层（resource_id 为 node_id，details 只记 network_id/virtual_ip，不记令牌/私钥） |
| `node.deploy` 启动 | `success` / `dry_run` / `replayed` | 分发层（主机、节点名、服务模式、二进制大小/SHA-256、`service_proxies` 白名单；不含令牌/密码） |
| `node.install_command`/`node.revoke` | `success` / `dry_run` / `replayed` | 分发层（安装命令审计记 platform/node_name/二进制路径/`service_proxies`；吊销记 node_id/revoked_at） |
| 操作执行过程 | 通过 `operations` 表与 `operation.*` 事件记录 | OperationManager |

服务器侧（`skein-server` SQLite `server_audit`）记录 `node.register`、`cert.renew`、`relay.allocate`、`node.revoke`、`token.*`、`vip.*`、`config.reload`（含 `changed_fields`/`restart_required` 与结果）、`instance.drain`/`resume`、`rollout.set` 等，只保存节点/网络/租户/票据/实例 ID 与结果，不保存令牌、私钥、票据或载荷；中继不写业务审计载荷。

服务器 OTLP 追踪（M5，默认关闭）：仅记录结构化 span 元数据（method、transport、node_id、session_id、relay_id、duration_ms、bytes、错误码）；`TraceSpan::attr` 丢弃敏感属性名，PEM 私钥块、`skein_enroll_*`、`password=`/`token=` 形式的值替换为 `[redacted]`；单元测试使用本地 mock collector 断言导出 JSON 不含秘密。

审计失败采用“最佳努力”：业务事务中的审计失败会导致业务回滚；分发层的附加审计（重放/dry-run/失败）失败只记录服务端 warning，不影响已提交结果。后续评估将全部审计纳入可靠 outbox。

### 5.2 审计查询与导出（已实现）

- RPC/CLI：`audit.list` / `skein audit list`，支持 `--method`、`--resource-type`、`--resource-id`、`--outcome`、`--actor`、`--request-id`、`--since`、`--until`、分页与结构化 JSON。
- `audit.export` / `skein audit export` 输出严格 NDJSON；CLI 固定 `until` 快照边界分页读取，`--output` 使用临时文件 + 原子重命名。
- 所有查询/导出记录在存储层递归脱敏：敏感字段替换为 `"[REDACTED]"`，PEM 私钥与 URI 密码/敏感 `key=value` 片段被清洗；`credential_ref`/`idempotency_key` 保留。
- 审计保留由设置 `audit.retention_max_rows`（默认 50000）控制，设置变更与 daemon 60 秒维护任务触发清理；尚未实现压缩归档/哈希链。

## 6. 可观测性实现与规划

### 6.1 已实现（M0–M4）

- **结构化日志**：`skein-daemon --log-format json|text --log <filter>`，基于 `tracing`/`tracing-subscriber`；启动、握手失败、连接认证/断开、事件滞后、操作错误均记录结构化字段。
- **健康检查**：`system.health`（CLI `skein health --json`、GUI 控制台）返回：
  - 状态（`ok`/`degraded`）、版本、API 版本、协议版本；
  - PID、uptime、存储 `ok` 与 schema 版本；
  - 活跃 IPC 连接数、event seq、运行中操作数、能力集（含 `credentials`/`sessions`/`pty`/`ssh`/`exec`/`sftp`/`sftp.list`/`proxy`/`proxy_jump`/`settings`/`audit`/`event.replay`/`diagnose`/`network`/`network.connect`/`network.disconnect`/`network.status`/`network.set_direct_mode`/`network.node.list`/`network.server`/`network.server.crud`/`network.server.deploy`/`network.server.nodes`/`network.group`/`network.token.create`/`network.vip.list`/`node.enroll`/`node.deploy`/`node.install_command`/`node.revoke`/`service`/`forward`/`forward.start`/`forward.stop`/`forward.status`/`forward.traffic.history`/`forward.events`/`metrics`）与可选 `metrics_listen`。
  - 会话快照：`kind`（`ssh`/`local`）、本机会话 `shell`、`status`、PTY 尺寸、编码、环形缓冲 offset/丢弃字节、输出 chunk seq、重连次数、最后错误、主机密钥指纹。
- **结构化诊断**：`system.diagnose` / `skein diagnose --json` 返回脱敏版本、daemon、SQLite（schema/journal/大小/表计数）、凭据后端状态、事件保留边界与最近 512 条脱敏日志；日志捕获同时覆盖 `tracing` layer（daemon 进程）与关键控制面显式记录。
- **桌面生命周期诊断（M6）**：`skein-gui` 的 `daemon_control_status` 报告 daemon 是否运行、系统服务安装/活跃状态、可执行文件路径、启动方式与登录自启状态；daemon 启动时逐个记录会话检查点恢复成功/失败原因。
- **资源与操作状态**：持久化 `operations` 表、`event_log`、`audit_log`；operation 完整生命周期可查询与订阅。
- **请求关联**：`RequestId`、`OperationId`、`Event.seq`、`session_id`、`connection_id` 贯穿 RPC、审计、事件与日志。
- **M3 网络状态与事件**：`NetworkStatus` 暴露虚拟网卡/接口/本地 VIP/网段/路由、服务器地址与角色、节点在线与 VIP、本地 `mesh_group`（小网组名/成员/all_nodes 提示）、每个对端路径（直连/中继/不可达）、直连地址/候选/NAT 类型、RTT/抖动/丢包/吞吐、中继服务器/会话 ID/配额、MTU/metric、汇总与 `seq`；`network.node.state`/`network.path.changed` 持久化到 `event_log` 并支持 `event.replay`。状态与事件绝不包含中继票据、Admin 私钥或令牌。
- **M4 转发状态与事件**：`ForwardView` 暴露监听地址/端口、目标节点/VIP/端口、当前 `peer_path`、`ForwardStats`（活动/累计/拒绝连接、字节/数据报、建连延迟、最近数据面错误）与最近状态/错误；`forward.state`/`service.*` 持久化到 `event_log`，`forward.traffic` 为 ephemeral 高半区事件；`forward.status.seq` 与事件日志对齐。日志仅记录 ID/地址/状态/字节数/错误码，不记录转发载荷。
- **转发流量历史**：daemon 每 250ms 对账并对运行中转发按 `forward.traffic_sample_interval_s`（默认 10s）记录累计 `ForwardStats` 快照到 `forward_traffic_samples`（v10；停止/降级/删除前补写末笔）；`forward.traffic.history` 只读查询（`since/until/limit`，默认 200/最大 5000），CLI `skein forward history` 与 GUI 转发页“流量历史”面板使用；保留由 `forward.traffic_retention_max_rows`（默认 50000）与 `forward.traffic_retention_max_age_hours`（默认 168）控制，启动/设置变更/60 秒维护清理。样本只含 ID、路径枚举、计数与可选数据面错误文本，不记录载荷内容。
- **服务器指标与健康（M3/M5）**：`skein-server` 在 `observability.metrics_listen`（默认 `127.0.0.1:9100`）暴露 `/metrics`，包含：
  - 协调：`skein_coordination_online_nodes`、`registrations_total`、`registration_failures_total`、`auth_failures_total`、`cert_renewals_total`、`relay_allocations_total`、`hello_total`、`heartbeats_total`、`peer_updates_total`、`address_updates_total`、`goodbye_total`、`canary_rejections_total`、`connections_active`、`event_subscribers`、`requests_total{method}`、`request_duration_seconds{method}`（直方图）、`rpc_errors_total{method,code}`；
  - 中继：`skein_relay_active_sessions`、`pending_sessions`、`capacity_sessions`、`sessions_total`、`bytes_forwarded_total`、`session_bytes_total`、`quota_rejections_total`、`rate_limit_rejections_total`、`rejections_total{reason}`、`session_duration_seconds`（直方图）；可选 `skein_relay_node_usage_bytes{node_id}`（`observability.metrics_per_node_labels=true` 才输出，默认关闭）；
  - 实例：`skein_server_build_info{region,role,instance_id,version}`、`uptime_seconds`、`draining`、`ready`、`config_generation`、`config_reloads_total`、`config_reload_failures_total`、`canary_traffic_percent`、`trace_dropped_spans_total`。
  - 弱状态：`skein_server_shared_state_up`、`skein_server_shared_state_degraded`、`skein_server_shared_state_errors_total`；`/status` 新增 `shared_state: {backend, up, degraded, errors_total}`。外部后端凭据只从 `shared_state.password_file` 读取，不进入日志、状态或指标；键内容（含短期中继票据）不导出到指标标签。
  - `health_listen`（默认 `127.0.0.1:8080`）提供 `/livez`、`/readyz`（排水或未就绪返回 503）与 `/status`（JSON 实例状态）；`metrics_listen` 也提供 `/status`。
  - `health_listen`、`metrics_listen` 与 `rollout.admin_listen` 默认并在配置校验中强制为回环地址（`127.0.0.1`/`::1`）；仅容器/K8s 配置显式设置 `observability.allow_non_loopback_management=true` 时才允许容器内部全接口监听，宿主端口/NetworkPolicy 必须阻止公网访问 7445/8080/9100。
  - 协调/中继结构化日志记录 `instance_id`、region、错误码、节点/会话 ID、字节数与耗时，不记录载荷、令牌、Admin 私钥或组管理/服务器部署请求中的 Admin 文件路径/内容。daemon 的 `network.server.deploy` 日志只记录主机 ID/服务器元数据/二进制大小与哈希/错误码，不打印 downloaded 文件内容或 SSH 私钥。
- **daemon 本地 Prometheus `/metrics`（只读）**：`skein-daemon --metrics-listen`（默认 `127.0.0.1:9187`，`off`/`none` 禁用，或 `SKEIN_DAEMON_METRICS_LISTEN`）在**仅回环地址**启动只读 HTTP 监听（非回环配置以 `validation_failed` 拒绝；端口被占用时记录 warning 并禁用监听，不影响 daemon 核心；仅响应 `GET /metrics`，其它路径 404、其它方法 405，不提供业务 Web API）。实际监听地址写入 `system.health.metrics_listen`。指标包括：`skein_daemon_build_info{version}`、`skein_daemon_uptime_seconds`、`skein_daemon_schema_version`、`skein_daemon_ipc_connections_active`、`skein_daemon_event_seq`、`skein_daemon_event_subscribers`、`skein_daemon_operations_running`、`skein_daemon_forward_*`（连接/拒绝/字节/数据报聚合与历史样本数）、`skein_daemon_rpc_requests_total`/`skein_daemon_rpc_errors_total`/`skein_daemon_idempotent_replays_total`，以及按方法的 `skein_daemon_rpc_method_requests_total{method}`、`skein_daemon_rpc_request_duration_seconds{method}`（直方图）、`skein_daemon_rpc_method_errors_total{method,code}`。方法标签只使用 `methods::ALL` 白名单，未知方法归一为 `unknown`（防止高基数）；不包含密钥、路径、参数或载荷。
- **指标埋点位置**：IPC 连接数、事件 seq、运行中操作数同时通过 `system.health` 与 daemon `/metrics` 暴露；daemon RPC 计数/延迟/错误在 `Dispatcher::dispatch` 统一记录。

### 6.2 规划（M6 后续）

| 领域 | 指标/追踪 |
| --- | --- |
| daemon | RPC 方法延迟直方图与错误码计数、SQLite 事务耗时、幂等命中/冲突、事件广播滞后、连接/请求堆积 |
| SSH/PTY/本机 PTY | `session` 快照（含 `kind`/`shell`）与 `session.status`/`session.output`/`session.resized` 暴露状态、重连次数、offset/seq；`ExecResult.route` 暴露 direct/proxy/jump 路径；Prometheus 指标在后续接入 |
| 文件传输 | `operation.progress` + `sftp.progress` 暴露字节数/百分比/方向/操作 ID；`SftpTransferResult` 暴露 SHA-256、续传量、校验模式与耗时；Prometheus 指标在后续接入 |
| 网络/中继/转发 | M3 单实例指标 + M4 `ForwardView`/`forward.traffic`/`forward.traffic.history` + M5 服务器 RPC 延迟/错误码/信令/中继/会话/配额/拒绝原因/灰度/配置重载指标与 OTLP 导出均已实现；daemon 本地只读 `/metrics` 已接入（RPC 延迟/错误/转发聚合/历史样本数）；后续补充每租户精细带宽/流量与服务级聚合 |
| 追踪 | M5 已实现服务器侧 OTLP/HTTP JSON span（协调方法、`relay.register`、`relay.session`、`config.reload`，默认关闭、敏感属性脱敏）；本地 IPC → 服务 → 事务 → 事件的 daemon 本地 span 与跨节点载荷级追踪不采集（隐私优先） |
| 诊断 | `skein diagnose --json` 已实现脱敏摘要；后续支持导出压缩诊断包给维护者 |

### 6.3 日志与指标安全

- 指标标签禁止包含高基数/敏感值（主机名、凭据引用、路径、令牌）；使用内部 ID 或哈希。
- 按节点中继用量标签默认关闭（`metrics_per_node_labels=false`），仅在运维明确接受基数成本时开启；region/role/relay_id 为受控小基数标签。
- 追踪属性不包含命令内容、终端输出、文件路径（如用户要求）或秘密。
- OTLP 导出默认关闭；启用后仅向用户显式配置的 collector 发送结构化 span（`POST <endpoint>/v1/traces`），不发送载荷/令牌/票据/私钥；属性值含 PEM、`skein_enroll_`、`password=`、`token=` 时替换为 `[redacted]`。
- 服务器指标/健康端口默认绑定 `127.0.0.1` 或内网管理地址，由部署者显式配置暴露范围。
- 外部共享状态后端（Redis/etcd）不得在 `shared_state.url` 中内嵌凭据；密码文件与 CA 文件路径由配置显式指定，启动时读取，不记录密码哈希或内容；`rediss://`/`https://` 必须配置 `ca_file`。多套集群共用同一存储时必须使用独立 `shared_state.key_prefix`，避免读取/覆盖其他集群的在线状态、月度配额与待配对中继票据。
- 中继转发路径不记录载荷内容；`skein-server` 的 `test-support` 观察钩子只用于测试断言密文，不进入发布构建。协调/中继日志不记录注册令牌、中继票据、节点私钥或端到端明文。

## 7. 安全发布检查清单

- [x] `cargo fmt --all -- --check`（M5 Linux 通过）
- [x] `cargo clippy --workspace --all-targets -- -D warnings`（M5 Linux 通过）
- [x] `cargo test --workspace`（M6 Linux 全量运行；包含 M6 崩溃恢复、SSH CA 单测、M4 双节点与既有 M2–M5 集成测试；最终计数见 `docs/operations/m6-acceptance.md`）
- [x] 跨平台检查：CI 配置 Linux 全量测试 + Windows/macOS `cargo check --workspace --all-targets` 与跨平台单测；本机 Linux 已实测；Windows 10 x64 原生已完成构建/测试（当前基线 201 项可运行测试 + 16 个文件 / 53 项前端）、SFTP 目录列表/代理引擎契约、NSIS/便携包、GUI 生命周期、Named Pipe/令牌 ACL、本机 PTY shell 与 `--no-tun` agent/server/daemon 运行；2026-12-27 管理员验收通过单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务与 MSI `perMachine`（28 PASS / 0 FAIL，`docs/operations/windows-acceptance.md` 第 15 节）；WSL Kali（root）补充跑通真实 OpenSSH `sftp.list` 与真实 TUN/netns 双节点 loopback 代理；Windows 真实 Wintun 跨机数据面/转发、macOS 原生运行仍未实机验证
- [x] 许可证与 SBOM：`THIRD_PARTY_LICENSES.md`（622 个跨平台第三方包，零未知）与 `sbom.cdx.json`（CycloneDX 1.5）已生成，CI 执行 `--check` 与 artifact 上传
- [ ] `cargo audit`：CI 已集成；**本机因 rsproxy 502/504 与 GitHub 下载超时未完成真实审计**，须在 CI/可联网环境确认
- [x] 发布校验和/更新清单签名验证器：`scripts/release.sh`、`scripts/verify-update.py`、`scripts/verify-release.sh`；Ed25519 签名/篡改拒绝已本地测试；实际证书签名由发布环境 Secret 注入
- [x] 默认数据目录权限、令牌/数据库/Socket 权限回归测试
- [x] 凭据脱敏与未知字段拒绝回归测试
- [x] 无内置官方服务器地址（代码扫描 + 配置校验；`example-config` 仅显式占位）
- [x] M3 网络：一次性令牌/哈希存储/原子消费/统一错误、Admin CA 与 Node CA 隔离、吊销复查、中继端到端密文（抓包断言无明文）、状态无票据、daemon 数据库/审计无令牌与私钥
- [x] Windows Named Pipe 显式 DACL、`PIPE_REJECT_REMOTE_CLIENTS` 与令牌 ACL 实现、交叉编译、单测与原生运行时验证（仅当前用户 SID / 受保护令牌 ACL）
- [x] M5 服务器：排水/灰度拒绝不消费令牌、监听重绑定保持既有连接、热加载失败回滚、OTLP 脱敏（mock collector 断言）、中继 E2E 密文与配额月度边界回归
- [x] M6 桌面/服务：daemon 一键启动检测、托盘状态、自启路径转义、systemd/launchd/WinSW 模板与幂等安装脚本、Tauri bundle 配置、Linux deb/tar 构建与安装冒烟
- [x] M6 崩溃恢复：真实 kill daemon 后 operation 标记 `interrupted`、会话按原 ID 重连、关闭会话不复活、锁/套接字清理
- [ ] Windows 跨用户拒绝访问自动化测试、数据库文件 ACL 与 macOS 权限模型验证（M1 收尾/M6）

## 8. 隐私与遥测

- 当前**没有遥测、崩溃上报或自动网络请求**；除用户显式配置的 SSH 目标、连通性测试目标、用户自行填写的协调/中继服务器以及显式启用的 OTLP collector 外，不主动连接外部网络。客户端不内置官方服务器。
- OTLP 默认关闭（`otlp_endpoint: null`），不启用时不启动后台导出任务、不创建连接；启用时仅向用户显式配置的 endpoint 发送脱敏 span。
- 连通性测试（`host.test_connection`）由本机用户/AI 显式发起：直连主机只做 TCP 探测并立即关闭；配置了代理或跳板的主机按配置建立 SSH 连接并完成认证后断开，用于验证代理/跳板链路。目标地址属于用户配置数据。
- 后续若提供可选的官方服务或遥测，必须默认关闭、独立授权、清楚说明数据范围，且不影响用户自部署模式。
