# 安全审查与发布检查清单

本文记录 Skein M6 的安全设计、已实现的防护、威胁模型、审查发现与明确未验证项。它同时作为发布前检查清单使用。

## 1. 资产与信任边界

| 资产 | 位置 | 保护目标 |
| --- | --- | --- |
| SSH 密码、私钥、口令、代理密码 | OS Keychain 或 0600 加密文件保险库 | 不进入 SQLite、日志、事件、审计、IPC 响应；只以 `credential_ref` 引用 |
| IPC token / 本地 socket/pipe / WSL loopback TCP | `<data-dir>/run/ipc.token`；默认 Unix socket / Windows Named Pipe；WSL daemon 显式 `tcp://127.0.0.1:<port>` | 默认仅当前 OS 用户可连接；loopback TCP 仅绑定 `127.0.0.1` 且继续使用 token 双向 HMAC，防止远程网络访问 |
| 节点私钥/证书/CA | `<data-dir>/network/`、目标机 `/etc/skein-agent` 等 | 0600/0700；CSR + PoP；CA 分离；证书吊销 |
| 服务器管理面与票据密钥 | 用户自建服务器数据目录 | 独立 Admin CA mTLS；私钥 0600；双公钥滚动过渡 |
| 网络小网组与 Admin 客户端凭据 | 服务器 `server.db`；调用方显式传入的 Admin 证书/私钥/CA 文件 | 组 CRUD 仅 Admin CA 客户端可调用；Admin 文件内容不进入 daemon DB/审计/事件/日志；普通节点证书被拒 |
| 本地数据库/事件/审计 | `<data-dir>/skein.db` | daemon 独占；WAL；迁移校验和；写操作事务化；审计脱敏 |
| 发布产物与更新清单 | 用户选择的发布渠道/本地介质 | SHA-256、Ed25519 清单签名、平台适配、用户确认；无内置官方服务器 |

信任边界：

1. 本机当前用户是本地控制面的信任主体；默认 IPC 不开放 TCP/HTTP 或网络接口，仅 Windows GUI 连接 WSL Linux daemon 时可显式启用 `tcp://127.0.0.1:<port>` 回环 TCP（仍要求 token 双向 HMAC）；
2. 中继服务器不可信：只转发密文字节，节点间内层 TLS 1.3 mTLS 端到端加密；
3. 协调服务器由用户自行部署并持有网络 CA；客户端只信任用户显式提供的 CA/证书；
4. 第三方更新源不可信：仅在清单 Ed25519 签名与资产 SHA-256 均校验通过、版本/平台匹配后，由用户确认安装。

## 2. 已实现的控制

### 2.1 本地控制面

- Unix Socket：数据目录/运行目录 0700，token 0600 且拒绝符号链接；Windows Named Pipe 显式仅当前用户 DACL + `PIPE_REJECT_REMOTE_CLIENTS`；WSL loopback TCP 拒绝非 `127.0.0.1` 端点/对端并保留 token 双向 HMAC；
- HMAC-SHA256 双向握手（挑战/响应），每数据目录 256-bit 随机 token；协议版本协商；
- 控制面背压：每连接 32 个在途请求、排队超时、150 秒硬超时、`operation.wait` 专用宽限；大载荷走分块流；
- 写操作走 SQLite immediate 事务，审计/事件/幂等结果同事务持久化；
- 访问令牌仅从文件读取，客户端不创建 token；token 权限异常直接拒绝。

### 2.2 凭据保险库

- OS Keychain 优先；不可用时使用 0600 主密钥文件后备（无头环境已实测）；
- 每条凭据随机 DEK，使用 XChaCha20-Poly1305 信封加密；AAD 绑定 `credential_ref` 与类型，防止密文跨条目重放；
- KEK/DEK 支持手工与周期自动轮换；KEK 版本化落盘并先写新密钥后切密文文件；迁移包使用 Argon2id（64 MiB、t=3）+ XChaCha20-Poly1305，含 SHA-256 校验，口令只走 stdin/文件且不进入 argv、日志或审计；
- CLI 秘密只从 stdin 单向写入，`CredentialMetadata` 不含秘密；`Debug` 输出脱敏；
- 主机/设置只保存 `credential_ref`，引用存在性与类型校验；被引用凭据删除返回 `conflict`；
- 内存/磁盘/日志/IPC 无明文测试覆盖（`vault.rs`、`m2_credentials.rs`、`m2_ssh.rs`）。

### 2.3 SSH 安全

- `strict` / `accept_new`（TOFU）/ `insecure` 三策略；SHA-256/SHA-512 pin；
- known_hosts 支持 `@cert-authority`、`@revoked`、通配符与 HMAC-SHA1 hashed 主机模式；
- 主机证书：host 类型、主体匹配、有效期、CA 签名、critical options 拒绝、吊销检查；
- 主机密钥冲突/变更、pin 不匹配、证书无效返回统一 `host_key_mismatch`/`host_key_unknown` 并给出原因；
- 算法偏好校验，拒绝未知算法名；默认保持 OpenSSH strict KEX 扩展；
- 跳板链环检测与引用保护；代理 URL 禁止明文密码；认证失败不回显秘密。

### 2.4 节点、中继与协调服务器

- 节点身份 Ed25519，CSR + Proof-of-Possession；Node CA 与 Admin CA 分离；证书续期/吊销；
- 一次性短期注册令牌：哈希存储、原子消费、恒定时间比较、统一错误；令牌不落 SQLite/审计；
- 认证后所有节点 RPC 强制 mTLS（仅 `node.register` 与只读网络元数据 `server.info` 允许匿名）；管理面独立 Admin CA mTLS；
- 小网分组默认隔离：`network_groups`/`network_group_members` 属于单个 `network_id`，未入组节点只上线等待，不返回其他节点；`hello`/`peer.sync`/`peer.update` 只返回同组 peer，`relay.allocate` 校验同组关系并拒绝跨组；`all_nodes=true` 全量组仅管理员显式创建，保留旧式全网互通；组变更在同一事务递增共享 `network_group_version`，各实例心跳/同步序号合并该版本，保证多副本下组变更收敛；变更清理跨组待配对中继并广播 `peer.update`，Agent 先删除移出 peer 的内部 VIP 路由再清理连接/状态，避免残留路由把流量送往旧 peer；
- 小网组管理/节点目录仅 Admin mTLS：`admin.group.create/list/update/delete` 与带 `network_id` 校验的 `admin.node.list` 仅接受 Admin CA 客户端证书且 CN 必须为 `skein-admin`/`vela-admin`，普通节点证书在 TLS 握手阶段即被拒；daemon `network.server.nodes`/`network.group.*` 的单次请求路径不落库、不进入批次/幂等缓存，审计不记录 Admin 文件路径或内容；用户显式保存的 `network_servers` 配置只保存 `admin_*_file`/`ca_file` 本地路径，证书/私钥/令牌内容不进 DB/审计/事件/日志；
- 公网暴露面最小化：单机配置/quickstart 强制 admin/health/metrics 仅绑定 127.0.0.1（非回环需显式 `observability.allow_non_loopback_management=true` 仅用于私有容器网络），默认只对外监听 7443/7444 UDP+TCP；`deploy/linux/skein-server.service` 与 `deploy/systemd/skein-server*.service` 使用专用非 root `skein`、`UMask=0077`、`StateDirectoryMode=0700`、`NoNewPrivileges=true`、`ProtectSystem=strict`、`ReadWritePaths=/var/lib/skein-server`、`PrivateTmp=true`、`CapabilityBoundingSet=`/`AmbientCapabilities=` 空能力集与 `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`；
- 中继只透明转发字节；节点间内层 TLS 1.3 mTLS（`vela-node-e2e/1`）绑定 `node_id`；测试抓包断言密文；
- 中继票据 Ed25519 短期自验证并绑定 `relay_id`/`relay_url`，支持双公钥过渡；
- Node CA/Admin CA 支持自动双信任切换：宽限期下发双 CA 包、心跳通知续期，所有已注册未吊销节点（含离线节点）确认信任包与签发 CA 后才自动提升；离线节点会阻塞自动推进直到上线确认或被吊销（紧急可人工 `promote`/`complete`）；提升后重签协调/中继/管理证书并热加载，二次宽限确认后清理旧 CA；双信任期可回滚；
- 配额/限流：带宽令牌桶、并发会话、会话时长/字节、节点累计与 UTC 月周期配额、连接速率、认证失败封禁、allow/deny；
- 服务器 `/metrics`、`/livez`、`/readyz`、`/status` 与 daemon 仅回环只读 `/metrics`（仅 `GET /metrics`，默认 `127.0.0.1:9187`，非回环拒绝）；`/readyz` 响应头 `X-Skein-Pid` 标识实例，`quickstart --background` 预检端口并以子进程 PID 校验就绪与存活；OTLP 脱敏追踪；日志/审计不记录秘密或载荷；外部弱状态（Redis/etcd）凭据只从 `password_file` 读取，`rediss`/`https` 要求 CA，URL 禁止内嵌凭据；
- 配置热加载先校验后生效；非法配置不影响运行态；TLS 证书/密钥热切换只影响新连接。

### 2.5 桌面、更新与供应链

- GUI 与 CLI 只经本地 IPC 操作 daemon；不直接访问数据库；
- GUI 服务器列表「连接」只做 `network.test` 与节点目录读取，默认不 enroll、不建 TUN、不分配本机 IP；只有用户确认组建小网或右键在线节点尝试 P2P 后才调用带 `selected_node_ids`/`network_group` 的 `network.connect`。`network_servers` 只保存用户显式保存的 Admin/CA **文件路径**与托管 SSH 隧道元数据，不保存任何证书/私钥/令牌内容；路径不写 localStorage、事件、审计或日志。`network.server.deploy` 将拉回的 `ca.crt`/`admin.crt`/`admin.key`/`admin-ca.crt` 以 Unix `0600` 存入 `<data_dir>/servers/<server_id>/`，仅为远端 loopback Admin 建立监听 `127.0.0.1` 的 SSH 本地隧道，校验 quickstart PID 存活并用下载的 Admin 证书执行一次 `node list` 实测后才写服务器列表；任一步失败关闭隧道、清理 `<data_dir>/servers/<server_id>/` 且不写列表，删除服务器同步关闭隧道并仅删除对应目录；Agent 部署自动传递引导参数，返回的「连接参数」不包含协调/中继地址或令牌；
- 托盘退出/关闭到托盘、单实例锁、窗口状态校验；一键启动 daemon 不提升权限、不执行任意 shell；
- 自启文件只写入当前用户的 XDG/LaunchAgents/HKCU Run，参数固定 `--minimized`；路径按平台规则转义；Windows HKCU Run 写入/移除已在原生环境实测；
- 本机 PTY shell 仅在已认证本地 IPC 下通过 `session.open kind=local` 创建，以 daemon 当前 OS 账户权限运行，不经过 SSH、不读取主机凭据（`credential_ref` 为空）；GUI 对话框与文档明确提示：管理员/`LocalSystem` daemon 会让本机 shell 继承高权限；
- 更新清单版本化（`skein.update.v1`），要求 Ed25519 签名；资产按 SHA-256/大小校验；默认不启用自动安装、无官方服务器、不静默安装；
- GUI 更新器默认关闭；只有用户显式配置本地/HTTPS 清单、Ed25519 公钥（HTTPS 还需显式 CA 包）后才可检查；检查先验证清单原始字节签名再解析；下载写 `.part` 并校验大小/SHA-256；安装必须显式确认，从缓存重新验签与校验哈希后只启动白名单安装器，不经过 shell、不静默执行；
- 发布流水线：`cargo fmt/clippy/test`、前端 typecheck/test/build、SBOM（CycloneDX 1.5）、第三方许可证清单、`cargo audit` CI、校验和与可选签名；
- 安装包与包内文档不包含签名私钥或明文凭据；Wintun 下载脚本固定官方 ZIP 与 DLL 的 SHA-256。

## 3. 威胁模型与缓解

| 威胁 | 缓解 | 残余风险 |
| --- | --- | --- |
| 本机其他用户连接 daemon | Unix 0700/0600、token HMAC；Windows 显式 DACL + 拒绝远程客户端 | 拥有当前用户会话/调试权限的攻击者可访问进程内存（OS 层问题） |
| 恶意本地程序读取秘密 | 秘密只在 daemon 内存短暂出现；IPC 只传引用；不写 SQLite/日志/事件 | 内存转储/root 权限不在本产品防护范围 |
| 本机 shell 权限继承 | 本机 PTY 由 daemon OS 身份启动、不接触主机凭据、仅经认证 IPC 开放；普通用户态 daemon 仅具当前用户权限 | 以管理员或 `LocalSystem` 服务运行 daemon 时，本机 shell 同样高权限 |
| 中间人攻击 SSH | known_hosts/pin/CA + `strict` 默认推荐 | 用户显式选 `insecure` 会降级 |
| 中继窃听/篡改 | 节点间内层 TLS 1.3 mTLS + 证书身份绑定 | 流量分析（长度/时序）无法完全消除 |
| 未授权节点入网 | 一次性短期令牌 + CSR/PoP + CA 签发 + 吊销 + mTLS | 令牌在安装命令中短暂出现，需按秘密处理 |
| 未选节点窥探/连接小网组内节点 | 服务端按 `network_groups` 过滤 `hello`/`peer.sync`/`peer.update` 与 pending relay，`relay.allocate` 校验同组；组/节点目录仅 Admin mTLS；Agent 收到移出组的新视图后停止并清理 peer | 已建立的 P2P 直连数据面不经过服务器，组变更依赖 `peer.update`/心跳在数秒内收敛；已存在于对端本地的历史数据无法由服务器即时擦除 |
| 管理员接口/健康/指标公网暴露 | 配置校验强制回环；容器/K8s 需显式 opt-in 且宿主端口/NetworkPolicy 限制；Admin 服务仅接受独立 Admin CA 客户端证书 | 用户显式开启 `allow_non_loopback_management` 或错误放行防火墙时仍可能暴露；需按部署清单检查外部 7445/8080/9100 不可达 |
| Admin 私钥/口令泄漏到本地持久化或日志 | 单次 RPC 只在内存按路径读取；`network_servers` 仅保存用户显式配置的本地路径；拉回的 Admin 文件以 0600 独立存放；内容不写入 `network_configs`/`network_mesh_groups`/`network_servers`/审计/事件/操作结果/日志；测试扫描 daemon 数据目录与审计输出 | OS 级内存转储/root 权限不在防护范围；SQLite 中的本地路径仍属敏感元数据，需保护数据目录 |
| 中继滥用/资源耗尽 | 配额、并发/时长/流量、速率限制、失败封禁、allow/deny | 跨主机共享 SQLite 之外的分布式限流未实现 |
| 更新包替换/降级 | Ed25519 清单签名 + SHA-256 + 版本/min_version 检查 + 用户确认 | 自动安装器未启用；用户需自行保护信任公钥和分发渠道 |
| 依赖供应链漏洞 | SBOM/许可证基线、CI `cargo audit`、固定 Cargo.lock | 本机 `cargo audit` 受网络限制未运行；需以 CI/发行环境结果为准 |
| 主机证书配置错误 | 未配置 CA 时不信任证书；`accept_new` 不自动信任证书；吊销/主体/有效期校验 | `@cert-authority` 文件本身需由管理员保护 |
| 数据库损坏/崩溃中断 | 单写者、WAL、迁移校验、发送前检查点、优雅关闭、恢复命令 | 无法恢复崩溃前的远端 shell 进程/内存输出 |

## 4. 审查发现与处置

| 发现 | 处置 |
| --- | --- |
| 原实现直接拒绝所有 SSH 主机证书 | M6 已实现 `@cert-authority`/`@revoked`、主体/有效期/签名/critical options 校验，并补单测 |
| 原实现 daemon 重启后会话丢失 | M6 新增 SQLite v7 `sessions` 检查点与启动恢复；修复“启动后新会话被错误二次恢复”竞态，并加真实崩溃测试 |
| GUI 离线时只能手动重连 | M6 增加 daemon/服务检测、一键启动、自动重连、托盘状态；自启仅写当前用户配置 |
| 原实现无服务安装器/正式 bundle | M6 增加 systemd/launchd/WinSW 模板、`install-daemon.sh`/`.ps1`、Tauri bundle 配置与 Linux 包；Windows NSIS/便携 zip 实际构建并验证安装/覆盖升级/卸载；2026-12-27 管理员验收通过 MSI `perMachine` 实际安装/卸载、WinSW 服务生命周期与 Wintun 单机实网卡（28 PASS / 0 FAIL，见 `docs/operations/windows-acceptance.md` 第 15 节）；macOS 打包脚本/CI 模板 |
| 返修前多副本组版本仅在单实例内存、Agent 移出 peer 漏删路由、GUI 无多选小网入口 | 组版本改为 store 共享事务递增并合并心跳/同步序号；Agent `PeerControl` 记录 VIP，先删路由再清明细/映射；GUI 服务器步骤仅查目录、连接步骤确认后才多选组网并展示 direct/relayed 与断开小网；新增多实例/路由/前端回归测试 |
| 原实现无本机 PTY shell | 已用 `portable-pty 0.9.0` 补齐 `SessionKind::Local`、daemon 本机 actor、CLI `--local`、GUI 本机终端与 Windows ConPTY `ESC[6n]` 应答；Windows 原生 3 项端到端测试覆盖输入/输出/resize/关闭/事件/审计/幂等与 exec/SFTP 拒绝 |
| 原实现无远端 SFTP 目录浏览 | 新增 `sftp.list` 同步只读 RPC、CLI `sftp ls` 与 GUI FilesPage 目录浏览器；条目过滤 `.`/`..`、目录优先稳定排序、上限/截断、总超时与审计，dry-run 不连接远端；Windows 跨平台契约与前端导航测试通过，Linux OpenSSH 集成用例按既有 cfg 保留 |
| 原服务器配置仅内存/草稿且无 GUI 一键部署服务器/Agent | 新增 `network_servers`（v12）保存多服务器配置；服务器行连接只查目录不建网；节点右键尝试 P2P 与多选小网；SSH 主机菜单/详情一键部署 Agent（自动 token→单文件导出→SSH 启动→目录确认，连接参数不含协调/中继）与中继服务器（Linux ELF/架构校验→上传/quickstart 端口预检与 `X-Skein-Pid`/PID 存活校验→0600 拉回 CA/Admin→仅回环 SSH 隧道→Admin `node list` 实测→成功后写列表）；失败关闭隧道、清理目录且不写服务器列表；删除服务器仅清理对应 `<data_dir>/servers/<server_id>/` 目录；Admin 内容不入 DB/日志/审计 |
| 原实现目标服务需监听 VIP/0.0.0.0 | 新增目标 Agent 显式 `service_proxies` 白名单（仅 `127.0.0.1`、最多 32 项、重复协议+端口拒绝），在 VIP 端口做 TCP/UDP 转发；`service.target_binding=loopback_proxy` 由 schema v8 持久化、审计与 GUI/CLI 展示，schema v9 持久化内嵌节点白名单并由 `NetworkStatus.service_proxies` 提供运行态快照；目标未声明 `service-proxy` 时 forward 保持 `degraded`；不新增网卡/路由/打洞/中继 |
| 原实现无发布签名/更新校验 | M6 增加 `skein.update.v1` 清单、Ed25519 验证器、SHA-256、校验和与签名占位；默认关闭自动安装 |
| 原实现缺少更新下载/安装 UI | 新增 `skein-gui::update` 与“设置 → 软件更新”页：默认关闭、无内置服务器，支持本地/HTTPS 清单、用户 Ed25519 公钥与 CA、验签后解析、流式下载缓存、大小/SHA-256 复核、显式确认与平台安装器白名单启动；Rust 单测通过，真实 HTTPS/安装器执行留待目标平台验收 |
| 原实现无凭据/DEK 轮换与跨机迁移 | 新增 `credential.rotate`（单条/全部 DEK、KEK 重封装）、周期自动轮换设置与后台维护、`skein.credentials.v1` Argon2id/XChaCha20-Poly1305 加密迁移包、引用保留/重新映射与演练/审计；加密文件后端单测及 CLI 跨数据目录端到端测试通过 |
| 原实现默认整网自动互见、缺少多选小网与节点目录 | 新增网络小网组（管理员显式全量组保留旧模式）、Admin mTLS 组 CRUD、daemon `network.server.nodes`/`network.group.*`、多选 `network.connect`（仅确认时 enroll/建 TUN）、跨组 relay 拒绝与 Agent peer 清理；未入组节点只上线等待；旧模式参数/旧库兼容 |
| 原实现管理/健康/指标可被显式绑到公网、systemd 模板缺少能力收紧 | 配置校验要求默认回环（容器显式 opt-in）；单机 `gen-certs.sh`/bootstrap 初始化改回环；新增 `deploy/linux/skein-server.service` 并加固 `deploy/systemd/skein-server*.service`；文档增加启动后验证与公网不可达检查 |
| `TestSshServer`/M4 TUN 测试在非特权 CI 无法运行 | M4 测试在无 root/TUN 时明确跳过；Linux CI 以 root 运行全量集成并归还 target 权限；非 Linux 平台不启用 Linux 专用测试 |

## 5. 未验证/未实现项（不得对外声称已通过）

1. Windows 原生已验证命名管道 DACL（仅当前用户 SID）、令牌受保护 ACL、NSIS currentUser 安装/覆盖升级/卸载、便携 zip、GUI 生命周期、本机 PTY shell、`skein-agent`/`skein-server`/daemon `--no-tun` 运行，以及 2026-12-27 管理员验收的单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期、MSI `perMachine` 安装/卸载（28 PASS / 0 FAIL）；仍未验证：Windows 真实 Wintun 跨机数据面/转发与跨机 loopback 代理、WebView2 引导安装（本机已预装）、跨用户拒绝访问（需多用户/管理员）、数据库文件 ACL 与 Authenticode 签名（见 `docs/operations/windows-acceptance.md`）；
2. macOS 原生 utun、LaunchAgent、dmg/pkg、Developer ID 签名与公证未在本机实测（脚本与 CI 模板已提供）；
3. 真实 OS Keychain 桌面环境端到端验证与版本化账号 KEK 轮换（无头环境使用加密文件后备）；
4. DEK/KEK 轮换与跨机加密迁移已完成代码、文档与加密文件后端端到端测试；未声称在真实 OS Keychain 桌面环境完成轮换验收；
5. 真实外部共享状态实例（Redis/etcd；适配器、共享月度配额、全往返超时与 `fail`/`memory` 回退已由进程内假服务单测覆盖）与跨主机高并发多实例；
6. Docker/K8s 实际拉起与滚动升级；
7. 本机 `cargo audit` 真实扫描（CI 已配置，本地网络受限）；
8. 真实对称 NAT、Wi-Fi/蜂窝切换与 QUIC 连接迁移；
9. 目标端 `127.0.0.1` 服务代理：Windows 上 TCP/UDP 回环转发引擎、配置校验、持久化与 CLI/GUI 契约已测试；Linux 真实 TUN/netns 双节点场景已在 WSL Kali 通过；Windows 单机 Wintun 已通过 2026-12-27 管理员验收，真实 Windows Wintun 跨机路径仍未实机验证；
10. 远端 SFTP 目录浏览：Windows 上 `sftp.list` 契约、超时/截断/审计与前端目录导航已测试；真实 OpenSSH 目录列表集成用例已在 WSL Kali Linux 通过。
11. 自动更新 UI：Rust 验签/本地下载/缓存/确认门禁/安装器命令白名单单测通过；真实 HTTPS 证书链、MSI/NSIS/DEB/RPM/PKG 安装器实际启动、OS 级替换与回滚未在目标平台实机验收。
12. 虚拟局域网小网分组与公网安全：4 节点组隔离、多选组互见、显式全量组、跨组 `relay.allocate` 拒绝、普通节点访问 Admin 被拒、CLI 节点目录/组管理/多选连接与 Admin 私钥/令牌不泄漏已由 `skein-agent`/`skein-cli` 集成测试在回环环境验证；**真实公网主机、真实 NAT 后无公网 IP 上线、真实跨机 Windows TUN 多选数据面、外部 7445/8080/9100 网络不可达与“直连建立后停协调端口数据面继续”尚未实机验证**，部署文档给出操作步骤与如实标注。
13. 容器/K8s 的 `allow_non_loopback_management=true` 仅更新静态清单与配置校验，Docker/K8s 实际拉起、宿主端口/NetworkPolicy 隔离与 Prometheus 抓取仍未实机验证。
14. 一键部署中继服务器与 SSH Admin 隧道：Linux ELF/架构校验、quickstart JSON 解析、端口占用预检与 PID 身份/存活校验、远端文件路径白名单、隧道后 Admin `node list` 校验失败不写列表并关闭隧道/清理目录、删除只清理目标目录、Admin 内容不入 DB/审计与前端连接参数展示已由单元/前端/IPC dry-run 测试覆盖；**真实 Linux VPS 的二进制上传、quickstart 后台启动、四文件拉回、SSH 本地隧道与 daemon 重启恢复尚未在真实 SSH 主机实机验证**，首次上线需按部署文档复验。

## 6. 发布前检查清单

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`（Linux 特权集成需 root/TUN；其他平台按 CI 矩阵）
- [ ] 前端 `npm run typecheck && npm test && npm run build`
- [ ] `python3 scripts/generate-supply-chain.py --check`
- [ ] CI `cargo audit` 通过（或记录有依据的忽略项）
- [ ] Linux `.deb`/`.tar.gz` 构建、安装、启动冒烟与 `SHA256SUMS` 校验
- [ ] Windows 原生已完成（非管理员范围，本轮 150 项可运行 Rust + 40 项前端测试）；macOS 在对应原生 Runner 构建；可选签名/公证；无证书时产物明确标注未签名
- [ ] 更新清单经 Ed25519 签名，发布目录 `SHA256SUMS` 经校验；无私钥进入产物
- [ ] 未把未验证平台写入“已实测”
- [ ] 变更未引入明文秘密/日志泄漏；新增字段经过脱敏检查
- [ ] 文档与 `system.version` 方法/能力声明同步
- [ ] 单机服务器 `rollout.admin_listen`/`observability.health_listen`/`observability.metrics_listen` 均为 127.0.0.1，外网仅 7443/7444 UDP+TCP 可达，外部 7445/8080/9100 不可达
- [ ] systemd 加固模板启用专用非 root、`NoNewPrivileges=true`、`ProtectSystem=strict`、`ReadWritePaths=/var/lib/skein-server`、`PrivateTmp=true`、空能力集，数据目录 0700、密钥 0600
- [ ] 小网分组验证：未入组节点只上线等待；仅同组节点互见/建 peer；跨组 `relay.allocate` 被拒；Admin 全量组显式启用
