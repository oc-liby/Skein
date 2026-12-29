# 需求逐条追踪表（M6）

本文把主人产品需求 1–10 节逐条映射到代码、测试、文档与明确限制。状态含义：

- **已实现并验证**：代码、测试、CLI 契约与文档同步，并在所列平台实际运行验证（默认 Linux x86_64；Windows 原生项见 `docs/operations/windows-acceptance.md`）。
- **已实现，平台验证受限**：代码与交叉编译/CI 覆盖存在，但未在对应原生桌面实机验收。
- **未实现/明确后续**：不伪装为已完成，列出原因和影响范围。

> 所有“已验证”结论均以本仓库当前环境和 CI 配置为准；Windows 原生已按 `docs/operations/windows-acceptance.md` 完成所列验证（含当前 Windows 全量 `cargo test --workspace` 45 个结果目标 / 201 项通过、本机 PTY shell、SFTP `sftp.list` 契约/前端目录浏览、目标侧代理引擎与服务绑定契约、凭据轮换与迁移、CA 自动双信任切换、更新器逻辑；本批新增 Redis/etcd 假服务（共享月度配额并发累加与 `request_timeout_ms` 全往返/队列超时）、NAT/迁移单测（含 WSL `m3_tun` 通过候选提供者测试钩子仅替换发起侧候选的单侧重协商：对端保持宿主枚举基线、双侧 `AddressUpdated`、不回落中继、ICMP 数据继续）、绑定探测超时清理、转发历史与 daemon `/metrics` 集成测试及前端设置测试；2026-12-30 顶部导航与默认本机 shell 调整后当前前端 34 个文件 / 135 项，仅自动化验证，尚未重新打包实机点击复验）；2026-12-27 管理员提权验收通过 Windows 单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期与 MSI `perMachine` 实际安装/卸载（`SUMMARY: overall=PASS pass=28 fail=0 skip=0`，见该文档第 15 节），WSL Kali（root）补充跑通真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理。Windows 真实 Wintun 跨机数据面/转发路径仍未实机验证；Authenticode 签名需证书；macOS 原生桌面、安装与 utun 尚未实机验证，详见 `docs/platform-compatibility.md` 与 `docs/operations/m6-acceptance.md`。

## 1. 产品定位

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 本地原生 SSH 连接管理器 + 终端工具 | 已实现并验证 | `crates/skein-gui`（Tauri 2 + React/xterm.js）、`crates/skein-daemon`、`crates/skein-cli`、`crates/skein-core`；真实 OpenSSH 集成测试 `crates/skein-cli/tests/m2_ssh.rs`、`m2_sftp.rs`；本机 PTY 测试 `m2_local_pty.rs`（Windows 原生） | 远程 PTY 与 `portable-pty` 本机 PTY 均已实现；本机 PTY 在 Linux/macOS 共享 Unix `openpty` 代码路径但未原生实测 |
| 常驻系统托盘、原生窗口 | 已实现并验证（Linux 无头；Windows 原生） | `crates/skein-gui/src/main.rs`：TrayIcon、托盘菜单（显示窗口、连接状态、启动守护进程、重连、开机自启、重置窗口、退出）、关闭到托盘、`--minimized`；单实例激活 `gui.lock`/`gui.activate`；`show_main_window()` 先 `unminimize()` 再 `show()`/`set_focus()`；`window_state.rs` 最小化时不覆盖几何，启动时校验保存位置在任一显示器工作区内，否则居中回退；Windows 控制台子进程（`reg.exe`/`sc.exe`）统一使用 `CREATE_NO_WINDOW`；Windows 修复 `fs2::try_lock_exclusive` 争用错误码识别 | Linux Xvfb 冒烟已验证启动/IPC/单实例；Windows 原生已验证窗口/`tray_icon_app`/关闭到托盘/单实例激活/`--minimized`/HKCU 自启；2026-12-28 窗口恢复/几何回退/无闪窗改为单测与代码审计验证，打包后 GUI 实机复验待做；托盘菜单点击与 macOS 待原生验收 |
| 跨平台（Windows/macOS/Linux） | 已实现，平台验证受限 | 三平台 CI 矩阵 `.github/workflows/ci.yml`；Linux 全量实测；Windows 原生构建/测试（历史基线 201 项可运行 Rust + 16 个文件 / 53 项前端；2026-12-30 顶部导航与默认本机 shell 调整后当前前端 34 个文件 / 135 项，批次 2/3/4 与布局调整仅自动化验证，尚未重新打包实机点击复验）/NSIS 生命周期/GUI/命名管道 ACL/本机 PTY/SFTP 目录列表契约/目标侧代理引擎与服务绑定契约/凭据轮换与迁移/CA 自动双信任切换/更新器逻辑/agent-server 运行已实测；2026-12-27 管理员验收通过单机 Wintun 网卡/IP/路由/清理、WinSW 服务生命周期与 MSI `perMachine` 安装/卸载（28 PASS/0 FAIL）；WSL Kali（root）补充跑通真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理；平台差异见 `docs/platform-compatibility.md` | Windows 真实 Wintun 跨机数据面/代理路径仍未实机验证；Authenticode 签名（需证书）未验证；macOS 原生安装、签名、公证未验证 |
| 虚拟局域网/P2P 为加分项，不压过 SSH 主叙事 | 已实现 | 应用顶部菜单栏主导航顺序：开始/SSH 连接/虚拟局域网/P2P 内网穿透/设置（默认启动进入 SSH 工作区并自动打开或复用本机 shell 标签；SSH 连接内顶部工具栏+左主机列表/右终端标签/底部默认折叠文件浏览，主机行支持右键菜单；凭据保险库与操作中心并入设置子页）；SSH 主链路独立于网络模块；资源命名边界见 `docs/network-boundaries.md` | 无 |
| 不内置官方服务器 | 已实现并验证 | 客户端无默认服务器地址；`crates/skein-server` 独立部署；`skein-server init` 支持 `signaling_only` / `signaling_and_relay`；测试断言 `example_config_is_valid_and_has_no_builtin_server_defaults` | 后续如需官方服务器需作为独立能力加入 |

## 2. 核心功能

### 2.1 主机/连接配置

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 增删改查 | 已实现并验证 | `skein-core::services`（`HostService`）、`skein-daemon::dispatcher`、`skein-store::hosts`、CLI `skein host *`、GUI `HostsPage`/`HostEditor`；集成测试 `crates/skein-cli/tests/vertical_slice.rs`、`crates/skein-store/tests/store_flow.rs` | 删除被跳板机引用的主机会返回 `conflict` |
| 分组 | 已实现并验证 | `groups` 表与 `GroupService`；CLI `skein group *`；GUI 分组侧栏与 `GroupDialog`；唯一性/排序/引用保护 | 删除分组时主机 `group_id` 置空 |
| 标签 | 已实现并验证 | `host_tags` 表、`HostDraft.tags`、搜索过滤、GUI 标签输入与展示 | 标签仅用于组织与过滤，不承载权限 |
| 搜索 | 已实现并验证 | `HostListQuery` 支持 search/group/tag；SQL `LIKE` 转义；`skein host list --search`；测试见 `vertical_slice.rs`、`store_flow.rs` | 搜索大小写不敏感；不做全文检索 |
| 导入导出 | 已实现并验证 | `HostExportDocument`（`skein.hosts` v1）覆盖分组、标签、凭据引用、`network_node_id`、代理、跳板、超时/keepalive/编码/主机密钥策略/算法/重连参数；`host.export`/`host.import` 支持 dry-run、冲突策略、干跑预览、坐标/跳板环校验；测试 `m2_control_plane.rs::host_export_import_*` | 不导出任何秘密，只导出 `credential_ref` |
| 连通性测试 | 已实现并验证 | `host.test_connection` 异步 operation，走真实 SSH 认证与代理/跳板路径，返回 `route`/`authenticated`/`error_code`；CLI `skein host test`；测试 `vertical_slice.rs`、`m2_proxy_jump.rs` | 不执行远程命令，只建立会话并断开 |
| SSH 主机证书 CA 信任 | 已实现并验证 | `crates/skein-core/src/ssh.rs` 自实现 known_hosts 解析：支持 `@cert-authority`、`@revoked`、通配符/hashed 主机模式、证书主体验证、有效期与签名校验；`host_key_policy=strict/accept_new/insecure` 与 pin 仍生效；单测 `validates_host_certificates_against_known_hosts_ca_entries`、`plain_key_verification_coexists_with_ca_entries`、`matches_wildcard_and_hashed_known_hosts_patterns` | 需在主机 `known_hosts_path` 或 `~/.ssh/known_hosts`/Skein known_hosts 写入 `@cert-authority` 行；`accept_new` 不会自动信任未配置 CA 的证书（安全默认） |
| 主机密钥策略与算法偏好 | 已实现并验证 | `strict`/`accept_new`/`insecure`、SHA-256/512 pin、KEX/cipher/MAC/host-key 算法偏好；测试 `m2_ssh.rs::disconnect_reconnect_and_host_key_policy_verification` | `insecure` 仅用于明确调试场景并在日志告警 |

### 2.2 会话、终端与命令

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 已打开 SSH 会话列表 | 已实现并验证 | `session.list`/`session.get`，CLI `skein session list`，GUI 会话页与 `SessionsPage`；`m2_ssh.rs` 验证多会话与关闭 | 会话记录持久化为检查点（SQLite v7），daemon 重启后自动重连同一 ID |
| 多标签、多主机、多会话 | 已实现并验证 | GUI `SessionsPage` 使用 `role=tablist/tab`、每会话独立 xterm.js 视图与输出 hub；CLI 支持并发多会话；测试 `m2_ssh.rs` 打开多个会话并分别读输出 | xterm.js 的可访问性/屏幕阅读器体验未做真实辅助技术验收 |
| 交互式终端 PTY | 已实现并验证 | `russh` 远程 PTY（`open_pty_channel`）与 `portable-pty` 本机 PTY（`SessionKind::Local`）；xterm.js、resize、编码、环形缓冲、`session.*` 事件、审计/幂等；测试 `pty_sessions_events_resize_encoding_ring_and_exec_on_session` 与 `m2_local_pty.rs` | 本机 PTY 会话不写 `sessions` 崩溃恢复检查点；本机 shell 继承 daemon OS 权限；Windows 原生实测，Linux/macOS 共享 Unix `openpty` 路径未原生实测 |
| 非交互执行命令 | 已实现并验证 | `exec.start` operation，`ExecResult`（退出码/信号/stdout/stderr/耗时/截断），支持 host 或 session 目标、超时、取消、2 MiB 输出上限；CLI `skein exec`；测试 `m2_ssh.rs` | 不从 stdin 流式喂入远程命令；命令参数按 CLI 规则拼接 |
| 读取会话输出 | 已实现并验证 | `session.read` 绝对字节 offset、`next_offset`/`oldest_offset`/`latest_offset`/`truncated`；环形缓冲与多编码边界；CLI/GUI | 输出不落盘；daemon 崩溃后历史输出不恢复，仅恢复会话连接 |
| 向会话发送输入 | 已实现并验证 | `session.send`，`MAX_SESSION_INPUT_BYTES` 限制、编码转换、actor 队列背压；CLI/GUI | 非连接状态返回明确错误 |
| 调整终端尺寸 | 已实现并验证 | `session.resize`，列/行/像素尺寸校验、PTY window-change、事件 `session.resized`、检查点更新；CLI/GUI fit | 非连接状态拒绝 |
| 会话状态、断线检测、重连 | 已实现并验证 | `SessionStatus` 状态机、keepalive、指数退避重连、耗尽后 `failed` 可关闭、事件 `session.status`；测试 `disconnect_reconnect_*`、`reconnect_exhaustion_*`；daemon 重启恢复见 `crates/skein-cli/tests/m6_recovery.rs` | 无法恢复崩溃前的远端 shell 进程；恢复的是同一会话 ID/参数的重新连接，历史输出不恢复 |
| 超时与编码设置 | 已实现并验证 | 主机 `connect_timeout_ms`、keepalive、exec/SFTP 超时；会话编码 UTF-8/GBK/GB18030/Big5/Shift_JIS/EUC-JP/Latin-1/Windows-1252；测试 `m2_ssh.rs`/`encoding.rs` | 编码为流式解码，不保留不可解码字节 |

### 2.3 文件传输

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 远端 SFTP 目录浏览 | 已实现并验证（Linux 真实 OpenSSH + Windows 契约/前端） | `sftp.list` 同步 RPC（返回规范化路径、结构化 `SftpEntry[]`、权限文本、mtime、总数/截断、上限与总超时）、CLI `skein sftp ls`、GUI `FilesPage` 远端目录浏览器（导航/面包屑/上级/刷新/选文件下载/上传到当前目录/加载/空/错误态）；测试 `m2_sftp_list.rs`（Windows 通过，覆盖 dry-run/上限/超时/本机会话拒绝/方法能力与审计）、`m2_sftp.rs` 目录列表用例（WSL Kali Linux 真实 OpenSSH 通过，含排序/截断/会话目标/错误映射）、`skein-core/src/sftp.rs` 排序/权限单测、前端 `fileBrowser.test.ts` | 目录条目一次性加载后排序截断（依赖 `russh-sftp` `read_dir`）；不含目录递归/通配符传输 |
| 文件上传 | 已实现并验证 | `sftp.put` operation，分块流、进度事件、取消、大小上限、SHA-256 校验、限速、断点续传（`.skein-part`）；CLI/GUI `FilesPage`；测试 `m2_sftp.rs` | 无 |
| 文件下载 | 已实现并验证 | `sftp.get` operation，staging 文件、完整性校验、前缀校验续传、取消；测试 `m2_sftp.rs` | 无 |
| 会话目标 SFTP | 已实现并验证 | 复用已有会话的 SSH 连接打开 SFTP channel；测试 `m2_sftp.rs` | 需要会话处于 `connected` |

### 2.4 跳板、代理、虚拟 IP

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 跳板机 | 已实现并验证 | `jump_host_ids` 递归展开、环检测、引用保护；多跳真实 SSH 集成测试 `m2_proxy_jump.rs`（两跳 + SFTP） | 跳板主机必须有可认证凭据 |
| 代理 | 已实现并验证 | SOCKS5（含用户名/密码）、HTTP CONNECT（Basic）、`proxy_credential_ref`、代理明文密码禁止出现在 URL；本地 mock 代理测试 `m2_proxy_jump.rs` | 仅支持 `socks5://` 与 `http://`；不支持 proxy auto-config/PAC |
| 通过虚拟局域网 IP 连接 | 已实现并验证（Linux） | 主机 `network_node_id` 在连接时解析为节点当前虚拟 IP；`skein-core::ssh::apply_network_resolution` + `NetworkManager::resolve_node_ip`；测试 `resolves_network_node_target_to_current_virtual_ip`、`rejects_network_target_without_running_virtual_lan`；M3 真实 TUN/节点测试 | 节点离线/无 VIP 返回明确错误；Windows/macOS TUN 代码路径未实机 |

### 2.5 设置、日志、状态、审计

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 设置管理 | 已实现并验证 | `settings.get/set/list` 强 schema/范围/默认值/敏感引用校验；`settings.updated` 事件与审计；CLI `skein settings`、GUI 设置页；测试 `m2_control_plane.rs` | 目前设置键见 `docs/cli-contract.md`；无 GUI 主题/语言写入 daemon（属于前端本地偏好） |
| 日志 | 已实现并验证 | `tracing` 结构化日志、内存环形捕获、`diagnose` 脱敏日志摘要、launchd/systemd/服务日志接入；`skein diagnose --json` | 桌面直接启动 daemon 时写入 `data_dir/run/daemon-launch.log`（5 MiB 轮转）；不提供全局日志上传 |
| 状态 | 已实现并验证 | `system.health`、`system.version`、`forward.status`、`network.status`、`forward.traffic.history`、daemon 本地只读 `/metrics`、GUI 开始/诊断页 | 状态读取与业务能力均为本地 IPC，不开放业务 TCP/Web API；daemon 仅提供仅回环只读 Prometheus `/metrics`（默认 `127.0.0.1:9187`） |
| 审计 | 已实现并验证 | `audit.list`/`audit.export`（NDJSON、过滤、存储层递归脱敏）、写操作与失败请求记录；测试 `m2_control_plane.rs`、`store_flow.rs` | 审计保留行数可配置；不记录秘密 |

## 3. AI 操作接口

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 产品提供本地 CLI | 已实现并验证 | `crates/skein-cli`（`skein`），独立 bin，共享 `skein-core`/`skein-types`；`clap` + `serde_json` | CLI 不直接打开数据库 |
| CLI 调用时 daemon 必须在运行 | 已实现并验证 | 所有 RPC 必须通过 `IpcClient` 连接正在运行的 daemon；缺失 daemon 返回 `unavailable`（退出码 6）；测试 `vertical_slice.rs::health_version_missing_daemon_*` | CLI 本身不会隐式启动 daemon；GUI 提供一键启动 |
| CLI 连接运行实例，不直接操作数据库 | 已实现并验证 | `crates/skein-ipc` 本地 IPC（Unix Socket / Windows Named Pipe）与 HMAC-SHA256 握手；CLI 无 SQLite 依赖 | 无 |
| CLI 与 GUI 同一套能力 | 已实现并验证 | GUI `DaemonBridge` 与 CLI 使用同一 `skein-daemon` dispatcher/RPC；M3/M4/M5/M6 测试与 Xvfb 冒烟验证 CLI 写入触发 GUI 实时同步；Windows 原生验证 CLI 创建主机后 GUI 读取与事件同步 | 桌面生命周期控制（自启、启动 daemon）是 GUI 本机能力，不属于 daemon RPC |
| AI 操作后 GUI 实时同步 | 已实现并验证 | 事件总线 + `skein-gui` 事件长连接（订阅 + `event.replay` + 缺口 resync）；测试/冒烟见 `m4_forward.rs` 与平台兼容文档阶段四记录 | GUI 只读/写经 daemon；不模拟点击 |
| 结构化 JSON 输出 | 已实现并验证 | `skein --json` 统一 `{ok,result,error,operation_id,meta}`；所有资源有前缀 ID（`host_`/`ses_`/`op_`/`cred_`/`node_`/`svc_`/`fwd_` 等） | 人类模式为文本渲染，AI 应使用 `--json` |
| 统一错误码 | 已实现并验证 | `skein-types::error::ErrorCode`（含 `validation_failed`、`not_found`、`conflict`、`idempotency_conflict`、`unauthorized`、`auth_failed`、`permission_denied`、`timeout`、`cancelled`、`rate_limited`、`unavailable`、`host_key_unknown`、`host_key_mismatch`、`integrity_mismatch` 等）与稳定退出码；测试 `error.rs` | 错误结构见 `docs/cli-contract.md` |
| 异步 operation_id | 已实现并验证 | `exec.start`、`host.test_connection`、`sftp.put/get`、`network.connect`、`node.deploy` 返回 `operation_id`；持久化 `operations` 表；daemon 重启后未完成操作标记 `interrupted`；测试 `vertical_slice.rs`、`m6_recovery.rs` | 中断操作不可恢复执行；需重新提交 |
| 查询、等待、取消 | 已实现并验证 | `operation.get/list/wait/cancel`，CLI `skein operation *`；取消传播到 exec/SFTP/网络/部署；测试 `vertical_slice.rs`、`m2_sftp.rs`、`m6_recovery.rs` | 只对声明可取消的未终态操作有效；终态取消返回 `operation_not_cancellable` |
| 事件订阅 | 已实现并验证 | `event.subscribe/unsubscribe/replay`；`skein events` 长连接 NDJSON、`--after-seq`、topic 过滤、缺口 `resync_required`；事件清单见 `docs/event-replay.md`；转发流量历史由独立 `forward.traffic.history` 查询落库样本 | 输出/进度/实时流量事件（`forward.traffic`）仍为 ephemeral、不落盘、不可重放；历史样本不通过事件重放提供 |
| dry-run | 已实现并验证 | 全局 `--dry-run` 与请求级 `dry_run`；主机/分组/凭据/导入/网络/转发/部署/exec/SFTP 等预览；测试覆盖 | dry-run 不写库、不触发真实网络/SSH |
| 幂等键 | 已实现并验证 | 全局 `--idempotency-key`；写操作持久化幂等结果与请求哈希，冲突返回 `idempotency_conflict`；测试 `vertical_slice.rs`、`m2_control_plane.rs` | 幂等记录保留 24 小时；不同请求复用同键返回冲突 |
| 批量操作 | 已实现并验证 | `batch.execute` / `skein batch`，支持 `stop_on_error`、逐项 `dry_run`/幂等键、部分失败结果；测试 `vertical_slice.rs` | 敏感操作（如 `network.token.create`）禁止进入 batch |
| 长连接会话 | 已实现并验证 | `skein events` 长连接；PTY/exec/SFTP 操作复用长连接 SSH 会话；IPC 长连接多路复用 | CLI 单次命令默认短连接，事件订阅为长连接；无 WebSocket/HTTP |
| 覆盖全部产品能力 | 已实现并验证 | Host/Group/Credential/Session/Exec/SFTP/Settings/Audit/Diagnose/Network/Node/Service/Forward 均有 RPC 与 CLI；`system.version` 动态列出所有方法 | 桌面自启/托盘属于本机桌面壳，不在 daemon RPC；其状态由 GUI 读取 |
| 凭据不暴露，只传 credential_ref | 已实现并验证 | `credential.import` 只从 stdin 单向写保险库，响应仅元数据；主机/代理只存 `credential_ref`；内存/磁盘/日志无明文测试 `m2_credentials.rs`、`vault.rs`、`m2_ssh.rs` | AI 不应也无法读取秘密；不可用凭据返回 `credential_not_found` |

## 4. 虚拟局域网

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 目标机运行节点程序，主动连接协调/中继 | 已实现并验证（Linux；Windows 原生 `--no-tun`） | `crates/skein-agent`（Ed25519 身份、CSR/PoP、入网/续期/吊销、QUIC/TCP 回退、心跳、自动重连）；测试 `m3_identity.rs`、`m3_runtime.rs`、`m5_failover.rs`；Windows 原生验证 server init/run、agent 入网与 daemon 双节点 `--no-tun` 直连 QUIC | Windows 原生 `--no-tun` 已验证；2026-12-27 管理员验收已验证单机 Wintun 适配器/IP/路由/清理，Windows 跨机 TUN 数据面仍未实机；macOS Agent 未原生验证 |
| 本地节点加入同一服务器，组成虚拟局域网 | 已实现并验证 | daemon 内嵌 `skein-network` 节点；`skein network connect/status/disconnect`；M3 双节点真实 TUN/ICMP 测试 | 需要用户部署协调/中继服务器 |
| 自动组成虚拟局域网与虚拟 IP | 已实现并验证 | `network` 配置、协调服务器 VIP 分配、`network.node.state`、`skein vip list`；测试 `m3_runtime.rs`、`m3_network.rs` | 节点离线时 VIP 不可用；VIP 分配由协调服务器权威决定 |
| 本地虚拟网卡和虚拟网段路由 | 已实现并验证（Linux；Windows 单机 Wintun 2026-12-27 管理员验收通过） | Linux `/dev/net/tun`（`IFF_TUN|IFF_NO_PI`、`/32` 地址、虚拟网段路由、MTU/metric、退出清理、不改默认路由）；Windows Wintun 0.14.1 官方哈希打包与动态加载、路由冲突检查修复 + Windows 单测；2026-12-27 管理员实测 `Skein` 适配器/`/32` VIP/网段路由/`Set-NetIPInterface -NlMtuBytes`/metric/默认路由不变/断开清理；macOS utun 代码路径；测试 `m3_tun.rs` | Windows 单机适配器/IP/路由/MTU/metric/清理已实测；Windows 跨机 Wintun 数据面、macOS utun 未实机 |
| 浏览器等本地程序访问虚拟局域网服务 | 已实现（Linux） | TUN 模式安装主机路由；M3 真实内核 ICMP 与 TCP/UDP 转发测试 | 实际浏览器访问未自动化；依赖本机路由与目标服务监听 |
| SSH 管理器通过虚拟 IP 访问目标机 | 已实现并验证 | 主机 `network_node_id` → 节点当前 VIP 解析（见 2.4） | 同上 |
| 目标机无需开放入站端口 | 已实现并验证 | 节点主动出站连接协调/中继；NAT 出站打洞/中继；测试 `m3_runtime.rs` | 仍需允许出站 UDP/TCP；严格防火墙可能只允许中继 |
| 部署节点程序 / 安装 Agent / 注册令牌或安装命令 / 从已知 SSH 主机部署 | 已实现并验证（Linux；Windows 单文件/后台与导出契约已测） | **单二进制主路径**：`node.agent.export`（CLI `skein node agent-export`）把随包/显式 `skein-agent`/`skein-agent.exe` 复制到下载目录或指定目录并返回完整路径与含一次性令牌的启动命令（不生成 zip/config/script）；`skein-agent run` 支持无配置文件 CLI 参数、`--ca-pem-base64` 与 `--background`（logs/agent.log、agent.pid、`status`/`stop`，Windows 无控制台闪窗）；`node.deploy --single-binary`（GUI「从 SSH 主机一键部署」）只上传单个二进制并通过 SSH stdin 传令牌执行同一条后台命令。保留 `node.install-command` 跨平台服务模板与 `node.deploy` 默认配置/服务模式；`network.token.create` 生成一次性令牌，`network.test` 匿名 `server.info` 探测并发现网络 ID。测试：`network_wizard.rs`（`network.test`/`node.agent.export`/dry-run/幂等拒绝/token 不落盘）、`server_info.rs`、`background.rs`、Agent 参数/命令/后台 flags 单测、deploy/network 单测、前端向导测试 | 远程 Windows SSH 部署未实现（仅单文件复制 + 启动命令）；SSH `--single-binary` 实机跨机部署未在本批 Windows 环境复跑；安装命令/启动命令中的一次性令牌需由用户当作秘密处理 |
| AI 可通过 CLI 完成注册、部署、状态 | 已实现并验证 | `skein network status/test`、`skein node list/enroll/deploy/install-command/agent-export/revoke`、`skein-agent run/status/stop`；dry-run/幂等/operation wait/cancel | `network.token.create` 与 `node.agent.export` 的响应含一次性令牌，只返回一次、不写入数据库/审计/日志/事件且禁止幂等/batch |
| 客户端不内置服务器，用户填写服务器地址 | 已实现并验证 | `NetworkConnectParams` 无默认 URL；`server` 配置由用户填写；`node install-command` 使用用户提供地址；测试 `example_config_is_valid_and_has_no_builtin_server_defaults` | 无 |
| 客户端/服务端程序分离 | 已实现并验证 | 客户端 `skein-gui`/`skein-daemon`/`skein`/`skein-agent`；服务端 `skein-server` 独立 bin 与部署资产 | 无 |

## 5. P2P 内网穿透

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 虚拟局域网负责机器互通/P2P/中继，端口转发负责服务级 | 已实现并验证 | `docs/network-boundaries.md`；`network/node/virtual_ip` 与 `service/forward/local_port` 资源分离；M4 双节点转发测试 | 无 |
| 复用虚拟局域网连通性，不重复打洞/中继/网卡/路由 | 已实现并验证 | `ForwardManager` 直接绑定本机回环端口并通过 `NetworkManager` 的虚拟网段/已有路径连接；M4 测试断言启停前后宿主/netns 网卡与默认路由不变 | `loopback_proxy` 模式同样只经 VIP/TUN/既有直连或中继，不创建额外网卡/路由 |
| 目标节点侧 `127.0.0.1` 服务代理 | 已实现并验证（Linux 真实 TUN/netns + Windows 引擎/契约） | 目标 Agent `AgentConfig.service_proxies` 显式白名单（仅 `127.0.0.1`，最多 32 项、重复端口拒绝），在 `<VIP>:<virtual_port>` 对 TCP/UDP 做字节转发并统计/记录错误；`skein-agent`/`network connect`/`node deploy`/`node install-command`/GUI 网络页可配置 `--service-proxy tcp:8080=8080`；内嵌节点白名单经 schema v9 持久化并随 `auto_connect` 恢复，`NetworkStatus.service_proxies` 与 `skein network status` 返回实时快照；`service.target_binding=loopback_proxy` 在服务/转发持久化与 GUI/CLI 展示并写审计；目标声明 `service-proxy` 能力，`forward start` 缺失时 `degraded`（`target_service_proxy_unavailable`）；内嵌节点监听/错误/停止状态转成 `service.proxy.state` 事件，GUI 以快照初始化并结合事件更新；测试：`service_proxy.rs` 真实 TCP/UDP 回环转发与清理/状态事件单测（Windows 通过）、`m4_service_proxy_contract.rs`、`skein-agent/tests/cli.rs`、`service_target_binding.rs`、store v8→v9 迁移与往返、daemon 参数/能力单测、前端快照合并 vitest；`m4_forward.rs` 真实 TUN/netns 双节点场景在 WSL Kali 通过（直连/中继经 loopback 代理转发、能力/绑定/审计、无新增网卡路由） | Windows 真实 Wintun 跨机路径仍未实机验证；远程独立 Agent 的状态经日志/`run --json` 暴露，无反向状态通道（配置随部署/安装命令落地） |
| AI CLI 资源命名分开 | 已实现并验证 | `skein network/node/vip` 与 `skein service/forward` 独立子命令与 RPC；`ServiceId`/`ForwardId` 独立前缀；`system.version` 列出全部方法 | 无 |
| 打洞成功数据面不走服务器；失败回退中继 | 已实现并验证 | `skein-network` QUIC 直连优先、失败回退中继、中继→直连升级；M3/M4 真实双节点测试验证抓包密文与路径切换 | 真实对称 NAT/物理网卡切换未验证；NAT 类型为 `cone|unknown` 启发式 |
| 信令协调仍需要 | 已实现并验证 | 协调服务器负责地址交换、票据签发、在线状态；数据面路径事件/状态 | 无 |
| 与虚拟局域网不冲突 | 已实现并验证 | 同一 `NetworkManager`/TUN 单一实例；`forward` 不创建接口/默认路由；M4 断言无新增网卡/路由 | 无 |

## 6. 实时状态

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| GUI 和 CLI 实时显示虚拟局域网状态 | 已实现并验证 | `network.status` 快照 + `network.node.state` / `network.path.changed` 事件；GUI `NetworkPage` 三步向导（服务器测试保存、单文件 Agent 导出/SSH 部署、连接与节点/网卡状态，进阶折叠）；CLI `skein network status/test`；M4 事件序列测试；前端 `NetworkPage.test.tsx` | 状态是快照+事件；GUI 使用事件驱动刷新 |
| 虚拟网卡状态、接口名、本地 VIP、虚拟网段、路由状态 | 已实现并验证 | `NetworkStatus.interface`/`virtual_cidr`/`local_node`/`route` 字段；Linux TUN 实测 | 具体字段见 `docs/cli-contract.md` / `skein-types/src/network.rs` |
| 节点在线状态、虚拟 IP、节点目录 | 已实现并验证 | 本地 `nodes[]`/`local_node`、`network.node.list`、`skein vip list`；服务端节点目录 `network.server.nodes`（Admin mTLS 调 `admin.node.list`，仅返回 node_id/name/online/VIP）与 `skein network nodes`；测试 `mesh_groups.rs`、`mesh_connect.rs` | 在线状态依赖协调服务器心跳/TTL；目录必须提供 Admin CA 客户端证书，普通节点被拒 |
| 小网分组与多选连接 | 已实现并验证 | `network_groups`/`network_group_members`（Admin mTLS CRUD，显式成员或 `all_nodes` 全量组）；`hello`/`peer.sync`/`peer.update` 按组过滤，`relay.allocate` 拒绝跨组；`network.connect --node-id ... [--group]` 仅在本机+所选节点间建组，仅显式 connect 时 enroll/建 TUN；组变更广播并清理 Agent peer/待配对中继；旧模式未入组只上线等待，`all_nodes` 保留旧式全网互通 | 真实多机公网/NAT 下的多选组网与 TUN 数据面未实机；本机回环/Admin mTLS/隔离/跨组中继拒绝与 CLI 端到端已测试 |
| 每对端路径：P2P 直连/中继/不可达 | 已实现并验证 | `PeerPathState.path`（`direct`/`relayed`/`unreachable` 等）、`reason`、`updated_at`；M3/M4 测试 | 无 |
| 当前服务器地址、服务器角色 | 已实现并验证 | `NetworkStatus.server`、`server_role`（`signaling_only`/`signaling_and_relay`） | 无 |
| 直连地址、候选地址、NAT 类型（可选） | 已实现（真实公网 NAT 未实机） | `direct_addr`/`candidate_addrs`/`nat_type`（`open|cone|symmetric|unknown`）；协调 UDP 端口 STUN 风格 Binding 端点；节点多观测点 `nat_observations` 上报；`classify_nat` 单测、`NodeNet::probe_binding` 单测与 `m3_runtime` 双节点测试（回环环境判定 `open`） | 真实公网对称 NAT/多物理网卡未实机；单观测点仍为端口保持/host 命中启发式 |
| 延迟、丢包、吞吐（可选） | 已实现 | `rtt_ms`/`jitter_ms`/`loss`/吞吐统计与 `forward.traffic`；M4/M5 指标 | 为路径探测/转发统计，不等同于全链路 QoS 测量 |
| 路径变化事件 | 已实现并验证 | `network.path.changed` 持久事件（直连建立、回退中继、升级直连、断开等），可订阅/重放；M3/M4 测试 | episodic 路径更新频繁时受事件限流影响 |
| 中继服务器信息、中继会话 ID、配额 | 已实现并验证 | `RelayInfo`、`relay_session_id`、`relay_quota`/`node_usage`；中继票据不出现在状态中；`m3_limits.rs` | 配额按节点/UTC 月周期；跨主机共享依赖 WeakState 后端 |
| MTU、接口 metric | 已实现 | `NetworkStatus.mtu`/`interface_metric`；Linux TUN 配置与测试；Windows `Set-NetIPInterface -NlMtuBytes` 与 `Get-NetIPInterface.NlMtu` 验收 | Linux 实测；Windows Wintun `NlMtu=1380`/metric=5300 已由 2026-12-27 管理员验收；macOS 未实机 |
| 路径状态动态更新、GUI/CLI 可订阅 | 已实现并验证 | `events.subscribe`/`skein events --topic network.*`；GUI 事件桥接；M3/M4 测试 | 无 |

## 7. 中继与协调服务器

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| 信令协调与数据中继分离 | 已实现并验证 | `skein-server` 的 `signaling_only` 与 `signaling_and_relay` 角色；独立监听器/进程/Compose/K8s 清单；配置校验 | 单进程合并模式仅便利开发/小规模 |
| 协调：注册、鉴权、地址交换、NAT 辅助、中继分配 | 已实现并验证 | `node.hello`/`peer.sync`/`peer.address_update`/`relay.allocate`/`relay.release`/`cert.renew`/`heartbeat`/`goodbye`/`events.subscribe`；测试 `m3_identity.rs`、`m3_runtime.rs`、`m5_operations.rs` | 无 |
| 协调：小网分组与节点目录管理员鉴权 | 已实现并验证 | `admin.group.create/list/update/delete`（仅 Admin CA mTLS 客户端，普通节点证书被拒）；`admin.node.list` 带 `network_id` 校验；`network.server.nodes` / `network.group.*` 经 daemon 调 Admin mTLS；单次 RPC 的路径不写 DB、审计/日志/事件不含 Admin 私钥或令牌；用户显式保存的 `network_servers` 仅保存本地路径；测试 `mesh_groups.rs`、`mesh_connect.rs`、`network_servers.rs` | 真实公网多机与外部攻击面未实机；证书/私钥/令牌内容永不入 DB，错误响应不包含私钥内容 |
| 中继透明字节流，不解析 SSH/应用协议 | 已实现并验证 | `crates/skein-server/src/relay.rs` 只转发 bytes；内层 TLS 1.3 mTLS 节点间加密；测试抓取密文断言 | 无法防流量分析（长度/时序）；中继不解析明文 |
| 节点主动出站连接中继 | 已实现并验证 | `relay_client` 主动连接；节点无需入站端口；测试 `m3_runtime.rs` | 仍需出站网络可达 |
| 端到端加密，中继不可见明文 | 已实现并验证 | `vela-node-e2e/1` 内层 TLS 1.3 mTLS，证书绑定 `node_id`；测试断言中继抓包不含明文 | 密钥/证书轮换需重连，未实现无中断数据面热轮换 |
| 节点身份证书/密钥/mTLS，非简单共享令牌 | 已实现并验证 | Ed25519 节点身份、Node CA/Admin CA 分离、CSR/PoP、证书签发/续期/吊销；匿名注册后认证 RPC 强制 mTLS；`cert ca-cutover` 自动双信任、节点 ACK 门禁、提升/清理及 TLS 热加载（`coordination.rs`、`ca_cutover.rs`、`admin.rs`、`runtime.rs`）；服务器 2 项 CA 切换测试与 agent 双信任重连测试通过 | 多实例不共享数据目录时需分发同一 rollover CA 文件并预生产演练 |
| 短期令牌鉴权、会话配对、弱状态/可水平扩展 | 已实现（真实外部实例待验证） | 一次性短期注册令牌（哈希存储、原子消费、恒定时间比较）；短期 Ed25519 中继票据；`WeakState` 抽象 + SQLite 共享/内存/Redis/etcd 实现；共享 `server_instances`/`node_presence`/`pending_relays`/`relay_load` 与月度用量（SQLite `node_usage_periods`、Redis `HINCRBY`/`HMGET`、etcd `/v3/kv/txn` VERSION CAS），relay 配额全部经 `WeakState`；Redis/etcd 由 `skein-server` 10 项单测与进程内 RESP2/HTTP JSON 假服务覆盖共享读写、TTL 过滤、prune、认证、熔断、`fail`/`memory` 回退、共享配额并发累加与 `request_timeout_ms` 全往返/队列超时 | 跨主机共享 SQLite 仅限同机/共享卷；Redis/etcd 尚未连接真实实例（本机/WSL 无对应服务，Docker/K8s 未实机），未在高延迟多区域验证 |
| 每节点/每租户带宽、并发、时长、流量配额 | 已实现并验证（真实外部实例待验证） | 带宽令牌桶、并发会话、会话时长/字节、节点累计与 UTC 月周期配额、租户维度；月度用量经 `WeakState` 共享（SQLite/内存/Redis/etcd），`on_unavailable=memory` 时回退本地 `server.db`；测试 `m3_limits.rs`、`m5_operations.rs`、`shared_state` 配额并发与回退单测 | 租户配额边界需按部署配置；真实 Redis/etcd 与跨主机高延迟未实机，降级窗口内跨实例配额一致性暂停 |
| 限流、防滥用、黑白名单、异常连接检测 | 已实现并验证 | 连接速率限制、认证失败封禁、allow/deny 名单、待配对会话上限、异常拒绝指标；测试 `m3_limits.rs` | 无 GeoIP/威胁情报；异常检测基于速率/失败/配额 |
| 完整可观测性：指标、日志、追踪、审计 | 已实现并验证（除实机外部栈） | 服务器 Prometheus `/metrics`（延迟直方图/错误/配额/路径/共享状态）与 `/livez`/`/readyz`（响应头 `X-Skein-Pid`）/`/status`；daemon 本地只读 `/metrics`（RPC 方法计数/错误/延迟直方图、幂等重放、IPC/事件/操作/转发聚合/历史样本数，仅回环，默认 `127.0.0.1:9187`）；JSON/文本日志、OTLP/HTTP JSON 追踪（默认关闭、采样、脱敏）、审计与配置热加载记录；测试 `m5_operations.rs`、`m6_observability.rs` | Docker/K8s 实际拉起未验证；OTLP 本机测试通过 mock collector，未验证真实后端；daemon `/metrics` 未接入完整 Prometheus 实机抓取栈，但真实 HTTP 响应/404/405/非回环拒绝已集成测试 |
| 配置热加载、健康检查、灰度、优雅下线 | 已实现并验证 | 文件哈希+SIGHUP+mTLS admin `reload`；先绑新监听再停旧；`/readyz` 503 排水；`server.draining` 迁移；`rollout set-canary`；`drain`/`resume`；证书/票据轮换；测试 `m5_operations.rs` | 生产真实负载均衡/K8s 长时间稳定性未验证 |
| 多区域、多实例、水平扩展 | 已实现（架构与资产），验证受限 | `relay` 目录、区域/优先级/负载/权重调度、实例心跳与节点在线同步、故障切换；`WeakState` 支持 Redis/etcd 外部共享弱状态与月度配额/不可用回退；Compose/K8s 多副本清单与 `--profile shared-state` 示例；M5 与适配器单测 | 真实 Redis/etcd 与 K8s 未实机；跨主机持久状态（`server.db`：节点/VIP/令牌/审计）仍需共享数据层方案，月度配额不再要求共享 `server.db` |
| 服务器程序与客户端分离，用户自行部署 | 已实现并验证 | `crates/skein-server` 独立 bin、`skein-server init/run/status/reload/drain/...`；`docs/deployment.md`；客户端无默认地址 | 无 |
| 协议版本化/能力协商/QUIC 优先 TCP 回退/连接恢复/地址重协商/断线重连/优雅关闭/幂等/异步 operation/统一错误/事件流 | 已实现并验证 | Agent/Server `[1,1]` 版本/能力协商，QUIC 优先 + TCP/TLS 回退，QUIC 同端口 UDP mux，心跳/重连/故障端点，优雅排水，幂等分配/操作状态与统一错误；新增本端或对端任一侧候选变化触发的 make-before-break 直连重协商、服务端 active QUIC migration（`transport.rs` socket 重绑定迁移单测）；测试 `m3_*`/`m5_*` 与 WSL `m3_tun` 单侧候选注入用例（运行时候选提供者测试钩子仅替换较小 `node_id` 侧候选，对端保持宿主枚举基线） | 真实 Wi-Fi/蜂窝/多物理网卡切换与公网 NAT 未实机验证 |

## 8. 三个开源项目组合关系

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| SSH 连接管理器为核心 | 已实现并验证 | `skein-core` + `skein-daemon` + `skein-gui` + `skein`；SSH/PTY/SFTP/跳板/代理为稳定主链路 | 无 |
| P2P 内网穿透复用虚拟局域网直连 | 已实现并验证 | `skein-core::forward` + `skein-daemon::forward`；M4 真实双节点测试 | 不重复实现底层打洞/中继 |
| 目标机节点 Agent 为正规程序 | 已实现并验证 | `skein-agent` 身份、出站连接、enroll/run/install-command/deploy；无隐蔽持久化/C2 语义；Windows 原生 `--no-tun` 运行已验证 | 远程 Windows SSH 部署未实现（仅安装命令模板）；Windows 单机 Wintun 需管理员权限且已通过验收，跨机 TUN 数据面仍未实机 |
| 统一 GUI、统一 CLI、统一状态 | 已实现并验证 | 单一 daemon/事件总线；GUI/CLI 共享 IPC 与状态；Xvfb 冒烟与端到端测试 | 桌面壳生命周期控制为本地补充能力，不在 daemon RPC |

## 9. 技术选型

| 要求 | 状态 | 实现与证据 | 限制/说明 |
| --- | --- | --- | --- |
| Rust | 已实现 | workspace edition 2024，Rust 1.92+（当前 1.100.1） | 无 |
| GUI：Tauri + Rust，前端 React/Vue/Svelte | 已实现并验证（Linux；Windows 原生） | Tauri 2.13 + React 19 + TypeScript + Vite 8；`crates/skein-gui`；Windows WebView2 原生实测窗口/托盘/单实例/自启 | Windows 原生 WebView2 已验证；macOS 原生桌面验收待做 |
| 核心逻辑共享 crate | 已实现 | `skein-types`/`skein-core`/`skein-network`/`skein-store`/`skein-ipc` 被 daemon/CLI/GUI/agent/server 共享 | 无 |
| 本地 CLI 独立 bin，共享 core | 已实现 | `crates/skein-cli` 产出 `skein`；无 SQLite 直连 | 无 |
| 目标机 Agent Rust 编译各平台 | 已实现并验证（Linux；Windows 原生 `--no-tun`） | `crates/skein-agent`；`.github/workflows/ci.yml` Windows/macOS 编译与单测；Windows 原生运行 `--no-tun` 已实测 | Windows Wintun 模式需管理员；单机网卡/IP/路由/清理已通过 2026-12-27 管理员验收，跨机数据面未实机；macOS 原生运行未验证 |
| SSH：优先 russh | 已实现并验证 | `russh 0.66.2` + `russh-sftp 4.0`；真实 OpenSSH 集成测试 | 无 |
| 终端：portable-pty | **已实现并验证（Windows 原生；Linux/macOS 共享 Unix 代码路径未原生实测）** | 依赖 `portable-pty 0.9.0`（`Cargo.toml`/`Cargo.lock`）；`crates/skein-types/src/session.rs` 新增 `SessionKind::{Ssh,Local}`、`host_id: Option<HostId>`、`shell/args/cwd`；`crates/skein-daemon/src/sessions.rs` 实现 `open_local`/本机 actor（ConPTY `ESC[6n` 应答、输出环形缓冲、20ms/16KiB 事件、输入/resize/关闭/自然退出）；CLI `--local [--shell] [--cwd] [-- args...]` 与 GUI 打开会话对话框/会话页；测试 `crates/skein-cli/tests/m2_local_pty.rs` 3 项（Windows 原生通过：显式 `cmd.exe`、默认 PowerShell、输入/resize/退出、审计/幂等/事件、参数校验与 `exec/sftp` 拒绝）、`skein-types` 3 项与 `skein-daemon` 3 项单测 | 本机 shell 以 daemon 运行账户权限执行，不经过 SSH、不读取主机凭据；不写 `sessions` 检查点，不跨 daemon 重启恢复；`exec --session`/`sftp --session` 对本地 shell 返回 `invalid_request`；Linux/macOS 尚未在原生环境运行本轮改动 |
| CLI：clap + serde_json | 已实现 | `clap 4.6`、`serde_json 1.0` | 无 |
| 存储：SQLite/rusqlite + serde | 已实现 | `rusqlite 0.44` bundled、WAL、校验和迁移 v1–v9、serde JSON 字段；`skein-store` | 无 |
| 本地 IPC：Unix Socket / Windows Named Pipe | 已实现并验证 | `skein-ipc`；Unix socket 路径长度/权限/陈旧清理；Windows Named Pipe 当前用户 DACL + `PIPE_REJECT_REMOTE_CLIENTS`；Windows 原生运行时验证 daemon 管道仅当前用户 DACL（SDDL `D:(A;;0x12019f;;;S-1-5-21-...-1001)`）与令牌文件受保护 ACL | 数据库文件 ACL 仍依赖用户数据目录 ACL，未额外校验 |
| 虚拟网卡：Wintun / Linux/macOS TUN/TAP | 已实现（Linux 实测；Windows Wintun 打包/加载、单机适配器/IP/路由/清理已通过 2026-12-27 管理员验收） | `skein-network/src/tun/{linux,windows,macos}.rs`；Linux `/dev/net/tun` 真实测试；Windows 动态加载 Wintun 0.14.1、官方哈希与包内路径修正、`Set-NetIPInterface -NlMtuBytes`、路由冲突检查修复与单测；2026-12-27 管理员验收实测适配器/`/32` VIP/虚拟网段路由/MTU/metric/默认路由不变/断开清理；macOS utun；不修改默认路由 | Windows 跨机 Wintun 数据面/转发仍未实机；macOS utun 未实机 |
| P2P/中继优先复用成熟实现，core 统一管理 | 设计取舍已落地，验证受限 | 研究参考 `Gullix` 与 `ligolo-ng`（`docs/reference-projects.md`）；为避免协议/虚拟网卡/配额/中继边界不匹配，在 `skein-network` 中实现统一协议与数据面，由 `skein-core`/daemon 管理 | 未直接嵌入 Gullix/ligolo-ng；不是“从零重复造轮子”的细节原因见参考项目文档；若要求强制复用第三方运行时，需要重新评估协议与许可证 |

## 10. 输出要求

| 要求 | 状态 | 实现与证据 |
| --- | --- | --- |
| 按成熟产品标准设计，不按最小可用版本 | 已实现 | 完整架构、统一错误模型、幂等/审计/脱敏、证书/mTLS、配额/限流、可观测性、部署资产、崩溃恢复、跨平台打包/签名模板与需求追踪表 |
| 不设计成 Web 服务器产品 | 已实现并验证 | 控制面仅本地 IPC，无监听 TCP HTTP API；所有 CLI/GUI 经 Unix Socket/Named Pipe；`health` 证明 daemon 不开放网络端口 |
| AI 接口是本地 CLI，不模拟点击 GUI | 已实现并验证 | `skein` 直接调用 daemon RPC；无 UI 自动化；GUI/CLI 同源能力 |
| 节点部署不是 C2 载荷 | 已实现并验证 | `skein-agent` 是正规节点/服务程序，安装命令与 systemd/launchd/WinSW 模板公开透明；无隐藏嵌套/回连 C2 行为 |
| 不重复设计两套打洞/中继/虚拟网卡 | 已实现并验证 | 只有 `skein-network`/`NetworkManager` 一套数据面；`forward` 复用其路径；M4 断言无第二张网卡/路由 |
| 明确区分机器互通与端口/服务互通 | 已实现并验证 | `docs/network-boundaries.md`、资源命名分离、GUI 独立页面、CLI 独立子命令 |
| 跨平台、安全、审计、可观测性、实时状态、AI 可操作性 | 已实现（平台验证范围见上） | 见第 2–9 节；安全审查见 `docs/security-review.md`；可观测性见 `docs/security-observability.md` |

## M6 对照发现与补齐记录

本轮 M6 逐条核对后直接补齐：

1. **SSH 主机证书 CA 信任**：原先显式返回 `host_certificate_unsupported`；现支持 `@cert-authority`/`@revoked`、通配符/hashed 主机、证书主体/有效期/签名校验，保持 `strict`/`accept_new`/`insecure` 与 pin 语义。
2. **daemon 崩溃/重启恢复**：新增 SQLite v7 `sessions` 检查点（不含输出和秘密）；daemon 启动时对启动时存在的检查点按原 `SessionId` 重连，正常关闭/失败/关闭会话时清理检查点；`m6_recovery.rs` 真实 kill 进程验证；修复优雅关闭误清除 `auto_connect`，M4 真实双节点测试验证 daemon 重启后网络/路由与活动转发自动恢复。
3. **桌面生命周期**：GUI 检测 daemon/系统服务并提供一键启动；开机自启（Linux XDG autostart、macOS LaunchAgent、Windows HKCU Run）与托盘状态/菜单同步；`--minimized` 托盘启动；Windows 原生实测窗口/托盘窗口/关闭到托盘/单实例/`--minimized`/HKCU 自启。
4. **系统服务与打包**：systemd user/system、launchd、WinSW 模板；daemon 安装/卸载/状态脚本；Tauri bundle 配置；Linux deb/tar.gz 实际构建；Windows NSIS/便携 zip 实际构建并验证 currentUser 安装/覆盖升级/卸载；2026-12-27 管理员验收通过 MSI `perMachine` 安装/卸载、WinSW 服务生命周期与 Wintun 单机实网卡（28 PASS/0 FAIL，见 `docs/operations/windows-acceptance.md` 第 15 节）；Windows/macOS 打包与签名/公证模板；发布/校验和/SBOM 流水线。
5. **更新与发布安全**：默认关闭、无官方服务器；`skein.update.v1` 清单、Ed25519 签名校验、SHA-256、用户确认/回滚策略；`bundle.createUpdaterArtifacts=false`。
6. **文档与验收**：安装/CLI-AI/备份恢复/故障排查/安全审查/更新/发布/M6 验收文档与逐条追踪表。
7. **本机 PTY shell（portable-pty）**：已补齐 `SessionKind::Local`、CLI/GUI/daemon 全链路与 Windows 原生实测；详见第 9 节 `终端：portable-pty` 行。
8. **浅色主题配色**：2026-12-28 重做浅色方案：`tokens.css` 使用浅灰蓝画布（`#f4f6fa`）、白色圆角卡片、蓝色主强调（`#3f5fe0`）、深灰正文（`#1f2329`）与柔和次级灰（`#646a73`）、浅色 pill 徽标；`app.css` 补齐侧栏/顶栏/卡片/按钮/输入/表格/徽标/弹窗/终端细节；终端浅色调色板在 `terminalTheme.ts` 中改为浅色底 `#f9fbff` 与高对比 ANSI 色；深色主题保持不变。`themeTokens.test.ts`/`terminalTheme.test.ts` 覆盖画布亮度、蓝色强调、徽标叠加对比度与全部 ANSI 色对比度（≥ 4.5:1）；本次仅自动化验证，打包后 GUI 视觉实机复验待做。
9. **远端 SFTP 目录浏览**：补齐 `sftp.list` RPC、核心规范化/排序/截断/超时、CLI `sftp ls`、FilesPage 真实目录导航（加载/空/错误态、面包屑、上传到当前目录、选文件下载），以及跨平台契约测试与前端导航单测；Linux 真实 OpenSSH 目录列表集成用例在 WSL Kali 通过。
10. **目标节点侧 `127.0.0.1` 服务代理**：补齐 Agent 显式 `service_proxies` 白名单与 TCP/UDP VIP 监听代理、`service-proxy` 能力声明、`service.target_binding`（schema v8）、Forward 快照/就绪校验、`service.proxy.state`（监听/错误/停止，高频事件 100ms 合并）、CLI/GUI 配置与状态展示、审计及跨平台单测/契约测试；schema v9 补齐内嵌节点白名单持久化、`auto_connect` 恢复与 `NetworkStatus.service_proxies` 快照，GUI 以快照初始化并合并实时事件；Linux 真实 TUN/netns 双节点场景在 WSL Kali 通过；Windows 真实 Wintun 跨机路径仍未实机验证。
11. **凭据/DEK 轮换与跨机加密迁移**：补齐 `credential.rotate`（单条/全部 DEK 与 KEK 重封装）、`vault.dek_rotate_interval_days`/`vault.kek_rotate_interval_days` 设置与 daemon 后台到期轮换、版本化 KEK 文件/Keychain 账号、`skein.credentials.v1` Argon2id + XChaCha20-Poly1305 加密迁移包、`credential.export`/`credential.import_bundle`（口令/文件输入、引用保留或重映射、演练预览、冲突保护）、CLI/GUI 交互、审计与秘密卫生测试；`skein-daemon` 4 项保险库单测及 `m2_credentials` CLI 跨数据目录端到端测试通过。
12. **CA 自动双信任切换**：新增 `skein-server::ca_cutover` 状态机与 `cert ca-cutover begin|status|promote|complete|rollback`；注册/续期下发规范化双 CA 包，心跳携带信任包与客户端证书哈希并触发自动续期；服务器等待所有已注册未吊销节点（含离线节点）ACK 后自动提升 Node CA/Admin CA、重签协调/中继/管理证书并热加载，二次宽限后自动清理 previous CA；离线未确认节点阻塞自动推进并保留旧 CA，直到上线确认、吊销或人工强制；管理面 TLS 支持热替换。`m5_operations` 3 项（自动提升/清理、双信任回滚、离线节点门禁）、`ca_cutover` 外部 CA 包单测及 `m3_runtime` 真实 agent 双信任续签/重连测试通过。
13. **自动更新下载/安装 UI**：新增 `skein-gui::update` 与“设置 → 软件更新”页；默认关闭、无官方服务器，用户显式配置本地/HTTPS 清单、Ed25519 公钥与 HTTPS CA；清单原始字节先验签再解析，资产流式下载为 `.part` 后校验大小/SHA-256 并缓存，安装前从缓存重新验签/验哈希并要求显式确认；平台安装器白名单启动且不经过 shell。Rust 4 项单测与前端配置校验单测覆盖默认关闭、HTTP 拒绝、篡改拒绝、确认门禁与手动 ZIP 路径；真实 HTTPS/安装器实机未验收。
14. **外部共享状态适配器（Redis/etcd）**：`SharedStateConfig` 扩展 `url`/`key_prefix`/`username`/`password_file`/`ca_file`/连接与请求超时/`on_unavailable`；新增 Redis RESP2 与 etcd v3 HTTP/JSON 最小客户端，`WeakState` 共享实例目录、节点在场、待配对中继、中继负载与月度流量配额（Redis `{key_prefix}node_usage` Hash `HINCRBY`/`HMGET`、etcd `{key_prefix}node_usage/{node_id}/{period}` 经 `/v3/kv/txn` VERSION CAS，relay 的 `node_usage_counter`/`SessionMeter::flush`/`sync_shared_usage` 全部经 `WeakState`）；`request_timeout_ms` 覆盖有界通道排队、连接与读写全往返，超时丢弃连接；`on_unavailable=fail` 返回 `unavailable` + `details.reason=shared_state_unavailable` 并熔断，`memory` 降级到实例内存（月度用量回退本地 `server.db` 的 `node_usage_periods`）并在 2 秒后重试外部后端；新增 `/metrics` 共享状态指标与 `/status.shared_state`，配置变更按重启项处理。`skein-server` 10 项定向单测以进程内假服务覆盖共享读写、TTL/prune、AUTH/Basic 认证、熔断与回退、共享配额并发原子累加、全往返/队列超时；真实 Redis/etcd 实例、Docker/K8s 未实机验证。
15. **STUN 风格 NAT 探测与网卡切换/QUIC 迁移**：协调服务器 UDP 端口复用 `UdpMuxSocket` 处理 `VELA-BIND/1`/`VELA-BOUND/1` 绑定探测；节点从共享数据端口向多协调端点并发探测并上报带 observer 标签的 `nat_observations`；`classify_nat` 升级为 `open`/`cone`/`symmetric`/`unknown`（多观测点映射一致/不一致，单观测点保留启发式，旧客户端兼容）；Agent 本机候选变化时通知 peer 任务、重探测 NAT 并上报 `peer.address_update`；`PeerMachine` 对本端或对端任一侧候选变化执行 make-before-break 直连重协商（字典序较小 `node_id` 发起，较大侧在 Auto 模式接受入站新连接，新链路成功后才关闭旧链路），绑定探测超时/失败清理 binding；QUIC 服务端显式开启 active migration。测试：`skein-network` binding/socket 重绑定迁移单测、`skein-agent` NodeNet 绑定探测/超时清理/过期裁剪单测、`skein-server` `classify_nat` 5 项单测、`m3_runtime` 双节点直连/中继/升级与 NAT 判定断言、WSL `m3_tun` 真实 TUN 单侧候选注入重协商（通过 `#[doc(hidden)]` 候选提供者测试钩子仅替换发起侧候选、不修改宿主接口；对端保持 OS 接口枚举基线并断言本端候选未变、仅经信令收到新候选；双侧 `AddressUpdated`、不回落中继、ICMP 数据继续；断言已执行、非跳过）。**真实 Wi-Fi/蜂窝/多物理网卡切换与公网对称 NAT 未实机验证。**
16. **转发流量历史持久化与 daemon 本地 Prometheus `/metrics`**：schema v10 新增 `forward_traffic_samples`；daemon 对运行中转发按 `forward.traffic_sample_interval_s`（默认 10s，1–3600）在统计变化时写入累计 `ForwardStats` 快照，停止/降级/删除/shutdown 前补写末笔；新增 `forward.traffic.history` RPC（`ForwardTrafficHistoryParams`/`ForwardTrafficHistory`，默认最近 200、最大 5000，`truncated`、`retention`）、`skein forward history` CLI、GUI 转发页“流量历史”面板（筛选/刷新/保留策略/截断提示）与 3 项设置键；`forward.traffic_retention_max_rows`（默认 50000）/`max_age_hours`（默认 168）在 daemon 启动、设置变更与 60 秒维护任务清理。daemon 新增仅回环只读 `/metrics`（默认 `127.0.0.1:9187`，`--metrics-listen`/`SKEIN_DAEMON_METRICS_LISTEN`，`off`/`none` 禁用；非回环配置 `validation_failed`，端口占用 warning 降级），指标含 RPC 方法计数/错误/延迟直方图、幂等重放、IPC/事件/操作/转发聚合/历史样本数；实际监听地址写入 `Health.metrics_listen`；仅响应 `GET /metrics`，不提供业务 Web API。测试：`skein-store` forward_traffic 2 项、`skein-daemon` 指标渲染单测、`skein-cli` `m6_observability` 2 项（真实 daemon `/metrics`、404/405、非回环拒绝、RPC/CLI 历史契约）、前端设置单测；`m4_forward` 追加 WSL 真实转发流量历史落库断言（本批 WSL 收尾批次执行）。
17. **GUI 批次 1 界面重构（2026-12-29）**：侧栏收敛为 5 个一级入口（开始/SSH 连接/虚拟局域网/P2P 内网穿透/设置，设置置底）；原 sessions/files 改为 SSH 连接页二级分区（主机/终端会话/文件传输），操作中心与凭据保险库并入设置页子页并复用现有组件；开始页重做为 3 张任务卡（连接 SSH/组虚拟局域网/P2P 内网穿透）、精简状态（daemon/虚拟网卡/本机虚拟 IP/运行中转发）与最近主机一键连接/空状态引导；SSH 连接页改为主机卡片（名称/`user@host:port`/状态/连接主按钮/编辑、复制地址、测试、文件传输、删除更多菜单），分组、标签、导入导出与分组管理收进默认折叠的“管理”面板；“新建 SSH 连接”三步向导支持粘贴 `user@host:port` 自动拆分、已有凭据/密码/私钥（含私钥口令 envelope）与测试连接（测试前保存主机）、保存并打开终端，高级选项（分组标签、跳板机、代理、经虚拟 IP、编码、超时保活、主机密钥策略）默认折叠；旧 `skein.view` 存储值自动映射到新视图。新增 `navigation`/`hostWizard`/`hostStatus` 单测与开始页/主机页/向导组件测试。
18. **GUI 批次 2 虚拟局域网 3 步向导 + 单文件 Agent（2026-12-29）**：`NetworkPage` 默认只显示三步向导并保留默认折叠的进阶诊断/跨平台安装命令：①服务器模式区分管理员/加入，核心只填协调与中继地址，通过 `network.test`（匿名 `server.info`）测试并保存非敏感草稿，CA/网络 ID/租户/管理员证书/多端点与故障切换放入高级折叠，管理员可生成一次性令牌；②「生成 Agent 单文件」调用 `node.agent.export` 返回单个 `skein-agent[.exe]` 完整路径、大小/SHA-256、含一次性令牌的启动命令、日志与停止提示，提供打开文件夹（GUI `open_in_folder`）、复制启动命令与从 SSH 主机一键部署（`node.deploy --single-binary`，只上传二进制并经 stdin 传令牌）；③连接/断开本机、显示 VIP/网卡/路由与节点列表（在线/离线、名称、VIP、路径），空节点给出生成/部署引导。`skein-agent run` 支持无配置文件单二进制参数与 `--background`（Unix `setsid`/Windows `DETACHED_PROCESS | CREATE_NO_WINDOW`，日志 `logs/agent.log`、PID `agent.pid`、`status`/`stop`），修复 Wintun PowerShell 与 GUI `explorer.exe`/更新安装器未隐藏窗口问题；Windows/macOS 打包 `externalBin` 纳入 `skein-agent`。测试：`skein-agent` 后台模块/CLI 参数/系统命令单测、`server_info.rs`、`background.rs`、`network_wizard.rs`、deploy/network 单测、前端 `networkWizard.test.ts`（5 项）与 `NetworkPage.test.tsx`（5 项）；前端 24 个文件 / 88 项通过，Rust/前端全量结果见最终提交报告。本次仅自动化验证；未重新打包实机复验 Windows 托盘/向导视觉与跨机 SSH/TUN 数据面。
19. **GUI 批次 3 P2P 内网穿透一屏化与设置收拢（2026-12-29）**：`ForwardPage` 默认只显示一句话说明与“新建转发”三步表单（目标节点下拉带名称/VIP/在线状态、常用 Web 8080/SSH 22/RDP 3389 或自填远程端口、自动建议空闲本机端口并显示 `127.0.0.1:端口`），一次“创建并开启”按需复用/创建 `service` 后调用既有 `forward.create`/`forward.start` RPC（不改协议/后端 RPC/迁移 SQL）；精简列表显示映射、状态徽标、运行中直连/中继路径与流量摘要，支持启停、复制本机地址、编辑、确认删除与“创建第一个转发”空状态引导；服务定义 CRUD、协议/绑定地址、`target_binding`（`virtual_ip`/`loopback_proxy`）、目标策略、实时连接/路径详情、流量历史、目标代理、事件与审计跳转全部保留在默认折叠的“高级”标签区。设置页默认只呈现外观主题、界面语言、守护进程状态与开机自启；凭据保险库、操作中心、软件更新、诊断与版本统一收进“高级 / 安全与维护”，底层参数默认折叠；诊断页仅展示运行概况，API/协议范围/RPC 方法/能力集/完整 JSON 收进默认折叠的“诊断详情”；中英文文案与浅深主题同步。测试：新增 `forwardWizard.test.ts`（3 项）、`ForwardPage.test.tsx`（5 项）、`SettingsPage.test.tsx`（3 项），覆盖简易创建并开启、服务复用、启停、复制、空状态、高级折叠能力保留、设置默认视图、高级入口跳转、诊断详情折叠与子页返回。本次仅自动化验证（`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；前端 `npm test` 27 个文件 / 100 项、`npm run typecheck`、`npm run build`），未打包、未做实机 GUI 点击验证、未改动 `docs/operations/windows-acceptance.md` 的 28 PASS。
20. **虚拟局域网小网分组、节点目录与公网安全（2026-12-29）**：服务端新增 `network_groups`/`network_group_members`（只新增 server.db 表，不改既有表）与 `admin.group.create/list/update/delete`；Admin mTLS 独立 Admin CA，仅 `skein-admin`/`vela-admin` 客户端可调用，普通节点证书访问被拒。协调 `hello`/`peer.sync`/`peer.update` 按组过滤，未入组节点只上线等待；`relay.allocate` 校验同组；`all_nodes=true` 显式全量组保留旧式全网互通；组变更递增序号、清理跨组待配对中继并让 Agent 停止/清理移出 peer。daemon 新增 `network.server.nodes`（Admin mTLS 调 `admin.node.list`，仅返回 node_id/name/online/VIP）、`network.group.*`、多选 `network.connect`（`selected_node_ids` 1..N + 可选 `network_group`+ Admin 文件，仅用户确认 connect 时 enroll/建 TUN，本地仅存 `network_mesh_groups` 不含凭据；schema v11 由 `0011_network_mesh_groups.sql` 新增，0001–0010 校验和不变）；CLI 新增 `skein network nodes`、`skein network group create/list/update/delete` 与 `network connect --node-id/--group/--server-url/--admin-*`，旧模式兼容。公网安全：`observability.allow_non_loopback_management` 默认 false，配置校验强制 admin/health/metrics 仅回环（容器/K8s 清单显式 opt-in，单机 `gen-certs.sh`/bootstrap 初始化与 systemd 模板使用回环与 0700/0600、最小能力集、`CapabilityBoundingSet=`、`UMask=0077`、`NoNewPrivileges`、`ProtectSystem=strict`、`PrivateTmp`、`ReadWritePaths=/var/lib/skein-server`）；`docs/deployment.md` 增加启动后验证与公网安全检查步骤。测试：`skein-store` 迁移 checksum/本地小网表、`skein-server` 组隔离/全量组/配置回环校验、`skein-agent` `mesh_groups.rs`（4 节点组隔离、多选、跨组 relay 拒绝、普通节点访问 admin 被拒）、`skein-cli` `mesh_connect.rs`（节点目录、组 CRUD、多选连接、dry-run 不消费令牌、admin 私钥/令牌不泄漏），并适配旧双节点测试显式启用全量组。**真实公网主机、真实 NAT 后出网、Windows 跨机 TUN 数据面与外部 7445/8080/9100 网络不可达未实机，仅自动化与静态文档验证。**
21. **小网返修（2026-12-30，基于 `3fae2cd`）**：①多副本组状态收敛：组 CRUD 在同一 SQLite `BEGIN IMMEDIATE` 事务内原子递增 `server_meta` 的 `network_group_version:<network_id>`；`hello`/`peer.sync`/心跳的 `state_seq = 本地事件 seq + 共享组版本`，实例 A 管理面改组、节点仅连接实例 B 时，B 的心跳也能触发节点 `peer.sync` 并收敛新增/移出组后的 peer 集合（测试 `mesh_group_versions_converge_across_instances`，含跨连接版本计数断言）。②Agent 移出 peer 路由清理：`PeerControl` 持久记录 `virtual_ip`，`retain_peers` 在 `apply_peer_nodes` 删除映射前先停止 peer 并通过 control 删除内部路由；移出组后 `inject_packet` 返回 `not_found`，无残留路由（测试 `mesh_groups_isolate_peers_and_require_admin_mtls` 与多实例用例）。③GUI 多选小网与默认不入网：`NetworkPage` 服务器步骤只调用 `network.test` 与 `network.server.nodes`（及 `network.group.list`）并明确提示不 enroll/不建 TUN/不分配本机 IP；连接步骤展示节点目录（本机固定自动包含），多选 1..256 节点（最多 255 个远端 + 本机），只有点击“确认组建小网”才以 `selected_node_ids`/`network_group` 与 Admin 文件调用 `network.connect`；支持套用/删除服务器小网组、展示已选/已入组节点与 direct/relayed 路径、`断开小网`；`bridge_rpc` 将 `network.server.nodes`/`network.group.list`/网络状态加入只读重试白名单，`daemon.ts`/`types.ts`/`methods.ts` 接通 `network.server.nodes`、`network.group.*`、`network.connect`；Admin 私钥/口令仅组件内存/单次 RPC，不写 localStorage/DB/事件/日志。测试：前端 `networkWizard.test.ts`、`NetworkPage.test.tsx` 覆盖仅查目录不入网、组列表套用/删除、多选确认组网、成员路径与断开小网；`npm run typecheck`、`npm test`（27 文件 / 106 项）、`npm run build` 通过。
22. **服务器列表、P2P 内网穿透与一键部署 Agent/中继服务器（2026-12-30，基于 `56e3d93`）**：按最终口径（#383/#386/#392）实现：
    - **服务器配置**：schema v12 新增 `network_servers`（仅路径、无证书内容；含托管 SSH Admin 隧道元数据，0001–0011 校验和不变）；新增 `network.server.list/create/update/delete` RPC、dry-run/审计/批处理拒绝与能力声明；GUI 虚拟局域网进入即显示服务器列表+添加服务器/从 SSH 主机一键部署，每行连接/断开、编辑、删除；连接只做 `network.test` + 节点目录读取（不 enroll/不建 TUN/不分配本机 IP），记住当前与已连接服务器；凭据路径不写 localStorage/审计/事件/日志；删除服务器时关闭托管隧道并仅删除对应 `<data_dir>/servers/<id>/` 目录。
    - **节点与小网/P2P**：连接后显示节点目录（含本机未入网行）与节点名/ID/VIP/在线状态；保留多选节点组建小网（`network.connect selected_node_ids`）；在线节点行右键菜单「尝试开启 P2P」（离线禁用）对单节点组建小网/切回自动直连并轮询显示 `direct`/`relayed`，成功后进入「P2P 内网穿透」并预选节点；「P2P 内网穿透」在导航/标题/概览/中英文案/文档统一改名「P2P 内网穿透」；连接参数按 #386 改为节点名、`node_id`、VIP、在线状态、P2P 路径与本机访问地址，不含协调/中继地址（仅 Agent 折叠部署详情保留）。
    - **一键部署 Agent**：SSH 主机列表/详情新增入口，须先连接虚拟局域网服务器（未连接或真实连通校验失败时禁用并提示「请先在虚拟局域网连接服务器」），多服务器可选目标已连接服务器；打开对话框或切换服务器时以 `network.test` + `network.server.nodes`（带 CA、`network_id` 与 Admin 参数）校验真实连通性，加载中/失败禁用提交，过期 localStorage 记录不视为连接成功；「覆盖远端已有 Agent」与中继服务器「覆盖远端已安装的服务器」勾选均常显在主表单。一键完成 `network.token.create` → `node.agent.export`（GUI 传 `platform=linux`）→ `node.deploy`（单文件 SSH 启动）→ 目录确认；Agent 自动收到服务端引导参数，无需手写服务器地址/配置文件；成功结果展示连接参数且不显示令牌；本机/远端失败不写服务器列表。`node.agent.export` 按实际二进制文件头判定 `platform`、默认数据目录、日志/停止提示与 `file_name`（Windows 宿主导出 Linux ELF 时返回 Linux），Wintun 内嵌校验仅对 Windows 二进制执行；daemon 定位 Agent/Server 时按目标平台查找 `linux/`、`bin/`、`resources/` 与 `PATH` 并校验文件头，自动查找失败时 GUI 明确报错并支持在高级选项手填路径。
    - **一键部署中继服务器**：虚拟局域网页与 SSH 主机操作均提供入口；选择 SSH 主机与可编辑 `public_host`，校验 Linux ELF/目标架构后上传安装 `skein-server` 并执行 `--json quickstart --background`（启动前端口预检，`/readyz` 按 `X-Skein-Pid` 校验实例），校验后台 PID 存活，拉回 CA/Admin 文件到 `<data_dir>/servers/<id>/`（0600）、建立仅 `127.0.0.1` 的 SSH Admin 隧道，并用下载的 Admin 证书执行 `node list` mTLS 校验，全部成功后写入服务器列表并返回连接参数/可立即连接；任一步失败关闭隧道、清理 `<data_dir>/servers/<id>/` 且不写列表；删除服务器同步清理对应目录；Admin 私钥/令牌内容不入 DB/日志/审计（仅本地 0600 文件与路径）。
    - **Windows 随包 Linux sidecar**：`scripts/stage-linux-sidecars.ps1` 经 WSL 构建/复制 `x86_64-unknown-linux-musl` 的 `skein-agent`/`skein-server` 到 gitignore 的 `crates/skein-gui/tauri-resources/linux/`；`scripts/package-windows.ps1` 默认完成 staging，写入 Tauri `bundle.resources`（`linux/skein-agent`、`linux/skein-server`）并复制到便携 zip 的 `linux/`，`-SkipLinuxSidecars` 可显式跳过。
    - **测试与文档**：新增 `network_servers` 迁移/CRUD/隧道/部署 dry-run/批处理与秘密卫生 IPC 测试、`server_deploy` ELF/架构/quickstart 解析与 `linux/` 自动定位单测、quickstart 端口占用/`X-Skein-Pid` 身份与子进程存活校验、Admin 校验失败不写列表并关闭隧道/清理目录、删除仅清理目标目录测试、`network.rs` 文件头平台判定/目标平台不匹配单测、`deploy.rs` 自动定位与文件头校验单测、前端 `networkServers`/`NetworkPage`/`ForwardPage`/`DeployAgentDialog`（含自动定位失败后手填路径重试）/`DeployServerDialog`/`HostsPage` 测试；同步 ipc/cli/data-model/architecture/network-boundaries/security/deployment/installation/README 文档。**真实 Linux VPS 的 SSH 上传/quickstart/文件拉回/隧道恢复与 Windows 打包后 GUI 实机点击未在本环境验证，仅自动化与回环/IPC dry-run 覆盖。**

23. **GUI SSH 工作区布局调整（2026-12-30，基于 `b20c96e`）**：按 #445/#447/#453/#455 只改布局、不改主题风格配色：移除 SSH 连接页旧“主机 / 终端会话 / 文件传输”二级 tab 与顶部「一键部署 Agent」快捷按钮及「请先在虚拟局域网连接服务器」提示条（部署入口保留在主机行「…」菜单与 HostDetail）；顶部改为菜单栏（标题、上次刷新时间、管理、刷新、离线重连、新建 SSH 连接）；左侧为竖向 SSH 主机列表（搜索/筛选、默认折叠的管理面板、主机行名称/`user@host:port`/状态点/选中高亮、连接/编辑/复制地址/测试/一键部署 Agent/一键部署中继服务器/文件传输/删除菜单、新建按钮）；右侧终端标签复用 `SessionsPage`/`TerminalView`，点主机行或连接按钮通过 store `activeSessionId` 打开/切换对应会话标签；终端下方为默认折叠的文件浏览面板，展开后复用 `FilesPage` 的 SFTP 目录浏览与传输，旧 `sessions/files` 本地存储值统一收敛到 SSH 工作区。新 CSS 仅使用现有 `tokens.css` 变量，覆盖 1120/900/760 窄宽无横向溢出。测试：更新 `navigation`/`HostsPage` 测试并新增 `App`/`SessionsPage`/`FilesPage` 测试；`npm test`（33 文件 / 128 项）、`npm run typecheck`、`npm run build` 通过；仅自动化验证，未重新打包、未做实机 GUI 点击复验、未改动 `docs/operations/windows-acceptance.md` 的 28 PASS。

24. **GUI 顶部导航、默认本机 shell 与主机右键菜单（2026-12-30）**：按 #474/#476/#478/#480/#482 移除左侧栏，应用顶部菜单栏横排 5 个一级入口（开始/SSH 连接/虚拟局域网/P2P 内网穿透/设置），右侧放置守护进程状态、主题、语言与版本/IPC；默认启动固定进入 SSH 工作区并自动打开一个本机 shell 标签（`kind=local`，120x32、utf-8、262144 输出缓冲；首次连接只尝试一次，已有存活本机会话则复用；自动打开期间显示加载态，失败时才提示并回落到空态）；SSH 顶部工具栏含本机 shell/管理/刷新/离线重连/新建与上次刷新时间；主机行右键弹出与“…”相同的上下文菜单，应用内 `contextmenu` 统一 `preventDefault` 屏蔽 WebView 默认菜单；不改变主题 tokens/配色，不改迁移 SQL 与 `docs/operations/windows-acceptance.md` 的 28 PASS。测试：更新 `App`/`HostsPage`/`SessionsPage`/`navigation`/`sessionTarget` 并新增 `store.test.tsx` 覆盖默认工作区、自动打开/复用/失败只一次；`npm test`（34 文件 / 135 项）、`npm run typecheck`、`npm run build` 通过；仅自动化验证，未重新打包与实机点击复验。

25. **远程主机 / WSL Linux 客户端（2026-12-30，基于 `21581ef`）**：按 #421/#458/#462/#465/#470/#485，在顶部菜单新增「远程主机」，Windows GUI 通过 `wsl.exe --exec` 自动发现 `wsl -l -v` 发行版（名称/WSL 版本/运行状态/默认标记），仅对运行中的发行版探测 `~/.local/bin/skein-daemon` 版本、PID、`~/.local/share/skein/run/wsl-ipc.endpoint` 与客户端运行态；提供本机 daemon 状态与「连接本机」、各发行版 Linux 客户端状态及显式「启动/停止/连接」，停止只终止校验过的 `skein-daemon` PID 并移除端点文件，GUI 退出不发停止信号。连接/启动在缺失或版本不匹配时校验 x86_64 ELF 并从随包 `linux/skein-daemon`、`linux/skein` 原子安装/更新到 WSL `~/.local/bin`，以 `nohup setsid` + `--ipc tcp://127.0.0.1:<port> --metrics-listen off` 启动 detached daemon，轮询 token + HMAC 健康检查；随后 `DaemonBridge` 切换 target 并隔离事件游标/缓存，使 SSH/终端/文件/虚拟局域网/P2P/设置全部由 WSL daemon 驱动；切换回本机不停止 WSL 端。IPC 新增仅允许 `tcp://127.0.0.1:<port>` 的 loopback TCP 传输（解析/绑定/接受均校验 IPv4 loopback，沿用双向 HMAC token，拒绝非回环地址）；打包脚本把四个 Linux sidecar 纳入安装包 `linux/` 与便携 zip。配置共享按勾选同步 SSH 密钥/密码（临时口令加密的内存 bundle，保留 refs，不写日志/DB）、SSH 主机（overwrite 合并、保留凭证引用）与虚拟局域网服务器配置（`wslpath` 双向转换证书路径），支持双向与连接时自动同步；`RemoteHostsPage` 优化文字层级、卡片间距、状态徽标、操作列与窄屏排版，沿用现有主题 token。验证：`cargo test --workspace` 329 passed / 2 ignored（`skein-ipc` 30 项含 TCP loopback HMAC/错误 token/拒绝非回环；`skein-gui` 33 项常规单测 + 两个默认忽略的真实 WSL Kali 闭环测试发现→安装→启动→TCP HMAC→Bridge RPC→路径转换→停止、本机临时 daemon 凭据+主机同步到 WSL daemon，均已单独 `--ignored` 运行通过）、`cargo clippy --workspace --all-targets -- -D warnings`、前端 35 个文件 / 142 项（含 `RemoteHostsPage`）、`npm run typecheck`、`npm run build` 通过；未重新打包 Windows 安装包，未在打包后的 GUI 中实机点击复验。

26. **SSH 主机列表单击选中与同主机多会话标签（2026-12-30，基于 `7bf6b22`）**：按 #509，SSH 主机列表单击主机行仅选中高亮、不发起连接；双击主机行、主机行「新建会话」按钮或「…」/右键菜单「新建会话」每次新建并激活一个独立终端会话标签（store `openHostSession` 不再查找/复用同主机已有会话，`session.open` 每次使用新的幂等键）；已有会话标签仍可正常切换，同一主机可同时打开多个独立 xterm 视图；同步主机行/菜单/空态中英文文案（`hosts.newSession`、`sessions.emptyBody` 等）与 README/architecture/installation 文档；不改迁移 SQL、主题配色与 `docs/operations/windows-acceptance.md` 的 28 PASS。测试：更新 `HostsPage.test.tsx`（单击不连接且选中、双击/按钮/右键菜单新建会话、标签切换）、`SessionsPage.test.tsx`（同主机多会话独立渲染与切换、空态文案）、`store.test.tsx`（同主机连续两次连接不复用已有会话、两次 `session.open` 独立幂等键）；`npm test`（35 文件 / 145 项）、`npm run typecheck`、`npm run build` 通过；仅自动化验证，未重新打包、未实机点击复验。

27. **GUI 文字排版、页头与顶部栏收敛（2026-12-30，按 #485，基于 `ac8fa84`）**：保持主题配色与字体族不变，在 `tokens.css` 增加字号（12/13/14/20）、行高（1.25/1.4/1.45）、字重（400/500）、32px 控件高度与 4/8/12/16/24 间距令牌；`app.css` 全部字号/字重/行高改用令牌，卡片/表单/区块间距按 4px 网格收敛；新增共享 `PageHeader` 统一开始/SSH 连接/虚拟局域网/P2P 内网穿透/远程主机/设置的标题、副标题、上次更新时间与刷新，SSH 工具栏复用同一组件并保持「本机 shell / 管理 / 刷新 / 新建 SSH 连接」顺序，移除页面内重复标题与刷新，网络/远程/设置子页刷新联动数据重载；TSX 内联字号与字重清零，长主机名/路径/端点/备注添加省略号与 `title`；中英文同步统一“守护进程/凭据/新建/测试连接”等术语与按钮动词，精简空态/提示文案；顶部菜单栏在 1440/1024/900/760 无换行溢出、导航不横向滚动，760 下 SSH 主机行操作竖排、信息栏隐藏次要字段、虚拟局域网/操作中心表格隐藏次要列。验证：无头 Chrome 1440/1024/900/760 × 浅/深主题截图扫描全部一级页面无横向溢出，另覆盖设置子页、SSH 文件浏览与新建连接弹窗；`npm test`（35 文件 / 145 项）、`npm run typecheck`、`npm run build` 通过；未改迁移 0001–0012 与 `docs/operations/windows-acceptance.md` 的 28 PASS，未打包、未合并、未推送、未实机。

仍未补齐或明确受限：

- **外部共享状态适配器实机验证**：Redis/etcd 适配器、共享月度配额、`request_timeout_ms` 全往返与 `fail`/`memory` 回退已由进程内假服务单测覆盖；真实 Redis/etcd、TLS 认证链路、多区域网络延迟与 Docker/K8s 实机尚未验证。
- **Docker/K8s 实机验证、macOS 原生桌面/TUN/服务、Windows 真实 Wintun 跨机数据面/转发、Authenticode 签名、`cargo audit` 本机扫描**：资产/配置/CI 已交付；Windows 原生已完成项（含 2026-12-27 管理员验收的单机 Wintun、WinSW 与 MSI `perMachine`）见 `docs/operations/windows-acceptance.md`；跨机 Wintun 转发、Authenticode、macOS、Docker/K8s 与本机 `cargo audit` 等仍保持未验证，不能声称已全部实机通过。
- **更新器实机验收**：签名清单、验证器、可选 GUI 下载/确认安装 UI 已交付，默认关闭且不内置官方服务器；真实 HTTPS 证书链、各平台安装器执行与 OS 级回滚尚未在目标平台实机验收。
