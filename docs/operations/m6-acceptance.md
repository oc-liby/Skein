# M6 验收记录（2026-12-24）

> Windows 原生实机验收（2026-12-25）另见 `docs/operations/windows-acceptance.md`；本文 Linux 验收记录保持不变。

## 1. 环境

- 主机：Linux x86_64（WSL2 内核 `6.18.58.1-microsoft-standard-WSL2`），Kali GNU/Linux Rolling；
- 工具链：Rust/Cargo 1.100.1、Node.js 24.22.2、npm 12.2.2、Python 3（Pillow/PyYAML 可用）、`dpkg-deb 1.23.12`、GNU tar 1.35、`systemd-analyze`、`sshd`/`useradd`/`ip netns` 可用；
- 环境限制：无 systemd PID 1（不能真实 `systemctl enable/start`）、无 rpmbuild/appimagetool、无 Apple/Windows 签名环境；Docker/K8s 未运行；
- 运行权限：root，`/dev/net/tun` 与 netns 可用，因此 M3 TUN 与 M4 双节点转发集成测试在本机实际执行（非跳过）。

## 2. 自动化测试与静态检查

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| Rust 格式 | `cargo fmt --all -- --check` | 通过 |
| Rust 严格静态检查 | `cargo clippy --workspace --all-targets -- -D warnings` | 通过 |
| Rust 全量测试 | `cargo test --workspace` | **148 项通过**（32 个测试二进制 + 8 个 doc-test 目标），0 失败 |
| 前端类型检查 | `npm run typecheck` | 通过 |
| 前端测试 | `npm test` | **26 项通过**（8 个测试文件） |
| 前端生产构建 | `npm run build` | 通过；JS 887.04 kB（gzip 236.52 kB）、CSS 47.61 kB（gzip 9.63 kB）；Vite 提示单 chunk >500 kB |
| 供应链一致性 | `python3 scripts/generate-supply-chain.py --check` | 通过；622 个第三方包、零未知许可证；CycloneDX 1.5 已更新 |
| Shell 脚本语法 | `bash -n scripts/*.sh deploy/scripts/*.sh` | 通过 |
| Python 脚本语法 | `python3 -m py_compile scripts/*.py` | 通过 |
| PowerShell 语法 | `pwsh` `[Parser]::ParseFile`（4 个 `.ps1`） | 通过 |
| Workflow YAML | PyYAML 解析 `ci.yml`/`release.yml` | 通过 |

测试分布（最终一次全量运行）：

- `skein-agent` 16、`skein-cli` 22、`skein-core` 29、`skein-daemon` 5、`skein-gui` 12、`skein-ipc` 16、`skein-network` 10、`skein-server` 23、`skein-store` 6、`skein-types` 9。

新增/关键覆盖：

- `m6_recovery.rs`：真实启动 `skein-daemon` 子进程、真实 `sshd` 会话、`SIGKILL` daemon、重启后验证未完成操作 `interrupted`、会话按原 ID 重连并可继续输入、关闭会话不复活、锁/套接字清理；
- `m4_forward.rs`：真实双 TUN + `ip netns` 转发、直连/中继切换、对端离线恢复、网络断开重连、无新增网卡/默认路由；
- `skein-core::ssh`：3 项主机证书 CA/吊销/通配符/hashed/pin 并存测试；
- `skein-store`：会话检查点持久化、resize 更新、主机删除级联清理；
- `skein-gui`：`start_daemon` 真实拉起 daemon 与 IPC 探测、桌面/LaunchAgent 转义、单实例、窗口/导出安全。

## 3. 崩溃恢复验收

执行 `cargo test -p skein-cli --test m6_recovery`（并在全量测试中再次运行）：

1. 启动 `skein-daemon` 子进程与真实 `sshd`，导入凭据并创建主机；
2. 打开远程 PTY 会话，发送 `before-crash` 并读取输出；
3. 启动异步 `exec`（`sleep 30 --no-wait`），获得 `operation_id`；
4. 直接 `SIGKILL` daemon 进程；CLI 立即返回 `unavailable`（退出码 6）；
5. 用同一数据目录重启 daemon：原 `operation_id` 状态变为 `interrupted`；原 `SessionId` 自动重连为 `connected`，`cols/rows` 保持 `100×30`；新输入 `after-restart` 可执行并读取；
6. `session close` 后再强杀并重启，已关闭会话不再出现；
7. 新 daemon 成功获取锁并清理陈旧 Unix socket，证明锁/端点清理正确。

限制：原远端 shell 进程和崩溃前输出缓冲无法恢复；恢复的是连接与 PTY 参数（新缓冲 offset 从 0 开始）。

M4 集成测试同时覆盖 **daemon 优雅重启后的网络/转发恢复**：在双 TUN/netns 场景中保持 `--auto-connect`，调用 `RunningDaemon::shutdown()` 后重新启动 daemon，等待 `network.status` 恢复 `connected` + 虚拟接口/路由，等待原 `forward` 恢复 `active`，并再次通过本地端口完成 TCP echo。该回归发现并修复了优雅关闭路径错误清除 `auto_connect` 的问题（用户显式 `network disconnect` 仍按语义清除自动连接）。

## 4. Linux 打包与安装验收

执行 `./scripts/package-linux.sh`（release LTO 构建）：

- 产物：`dist/linux/skein_0.1.0_amd64.deb`（约 12 MiB）、`dist/linux/skein-0.1.0-linux-x86_64.tar.gz`（约 18 MiB）、`dist/linux/SHA256SUMS`；
- 包内包含五个 release 二进制、desktop 文件、32/128 图标、systemd user unit、`install-daemon.sh`、`backup-data.py`、`verify-update.py`、README/许可证/SBOM/docs；
- `sha256sum -c SHA256SUMS`：通过；
- `dpkg -i` 实际安装成功（依赖通过系统提供关系满足）；安装后 `skein-*` 版本均报告 `0.1.0`；
- `systemd-analyze verify /usr/lib/systemd/user/skein-daemon.service`：通过（修正了 `ProtectHome=read-write` 非法值）；system unit 模板静态检查无报错；
- tar.gz 解压后二进制可执行并输出正确版本；
- 安装后 daemon + CLI：`health` 返回 `schema_version=7`、`status=ok`、新能力 `host.certificate_ca`/`session.recovery`；`version` 列出 69 个 RPC 方法；`diagnose` 返回脱敏数据。
- `dpkg -r skein` 卸载成功，`/usr/bin/skein-daemon` 被移除；用户数据目录不由包管理器删除。

## 5. GUI 与生命周期验收

安装后的 `skein-gui` 在 `xvfb-run` + `dbus-run-session` + WebKit 无头环境变量下：

- 成功创建标题为 `Skein SSH Manager` 的窗口（窗口出现约 1007 ms）；
- `gui.lock` 存在；daemon `active_connections` 从 1 增至 3（GUI RPC + 事件连接），确认 GUI 实际连接 daemon；
- 第二次启动 GUI 在 5 秒超时内退出（单实例激活），X 窗口数量仍为 1；
- daemon stderr 未出现状态探测导致的 `IPC handshake failed`（探测使用完整 IPC 握手）；
- 退出 GUI/daemon 后无残留进程；`systemd-analyze` 与脚本在临时 unit 目录重复安装/卸载幂等（两次安装文件 SHA-256 相同）。

注：真实桌面托盘交互、键盘点击“启动守护进程”、开机登录后的 `--minimized` 行为仍需在真实桌面会话验证；`start_daemon` 的进程拉起与 IPC 可达性由 Rust 单测实际验证。

## 6. 备份、更新与发布脚本验收

- `backup-data.py`：合成数据目录（SQLite v9 + vault + network + `run/token` + `node.lock`）→ backup → inspect → restore：
  - `skein.db` 内容与 `user_version=9` 保留；
  - `vault/` 文件哈希一致；
  - `run/ipc.token` 与 `node.lock` 未进入归档；
  - 恢复后无运行态文件污染；`inspect` 校验哈希与 SQLite integrity。
- 更新清单：`build-update-manifest.py` 生成两个 Linux 资产；OpenSSL Ed25519 签名；`verify-update.py` 对正确版本/资产生效，篡改资产被拒绝；
- `scripts/install-daemon.sh` 在 `--unit-dir` 下重复 install/status/uninstall（user/system 两种模式）通过；
- `scripts/release.sh` 与 `.github/workflows/release.yml` 作为发布入口已通过语法/配置检查；本机只执行 Linux 打包路径，Windows/macOS/真实签名需 CI/发行环境。

## 7. 性能与资源观测

| 指标 | 观测值 | 说明 |
| --- | --- | --- |
| daemon 启动到 IPC health 可用 | 55–62 ms（3 次） | 冷启动、空数据目录、Linux WSL2 |
| daemon 空闲 RSS | 12.3–12.4 MiB | 无 SSH/网络会话 |
| GUI 窗口出现（Xvfb） | 约 1007 ms | 含 WebKit 初始化与 daemon 连接 |
| 前端产物 | JS 887.04 kB / gzip 236.52 kB；CSS 47.61 kB / gzip 9.63 kB | Vite 警告单 chunk >500 kB；建议后续路由级 code-splitting |
| 发布包 | deb 约 12 MiB；tar.gz 约 18 MiB | release + LTO |
| 测试规模 | Rust 148 项 / 前端 26 项 | 含真实 sshd/TUN/netns 集成 |

未做量化验收：大规模主机列表（>10k）、长连接 24h 稳定性、多显示器/高 DPI、真实物理 Wi-Fi/蜂窝切换。M5 已有服务器压测数据见 `docs/operations/benchmarks.md`。

## 8. 可访问性记录

已具备/已检查：

- 主要导航、按钮、表单项使用语义化原生元素与可见标签；`nav aria-label`、当前导航状态、按钮 `title`/`aria-label`；
- 多标签会话使用 `role="tablist"` / `role="tab"` / `aria-selected`；
- 对话框使用 `role="dialog"`、`aria-modal="true"`、`aria-labelledby` 指向标题，打开时聚焦对话框，Escape/遮罩关闭；
- 连接离线横幅 `role="alert"`；Toast 容器 `aria-live="polite"`、单项 `role="status"`；
- 统一 `:focus-visible` 样式；主题 token 在深/浅色下提供文本/边框/危险/成功状态对比；
- 新增 `@media (prefers-reduced-motion: reduce)`，将动画/过渡降至近零；
- 桌面生命周期开关使用原生 checkbox + 关联文本。

未完成/未验证：

- 未运行 axe/Pa11y 等自动可访问性扫描；
- 未用真实屏幕阅读器（Orca/VoiceOver/NVDA）做完整流程验收；
- 未验证 200% 缩放、高对比模式、全键盘焦点陷阱/焦点返回；
- xterm.js 终端内容对屏幕阅读器的可访问性未专门验收（终端输出不经 DOM 语义化）。

## 9. 未验证/未交付项（诚实声明）

1. Windows 原生（见 `docs/operations/windows-acceptance.md`）：NSIS 安装/覆盖升级/卸载、便携 zip、GUI/托盘/关闭到托盘/单实例/`--minimized`/HKCU 自启、Named Pipe 运行时 ACL、令牌文件 ACL、本机 PTY shell（`portable-pty`/ConPTY）、`skein-agent`/`skein-server`/daemon `--no-tun` 已实机验证（当前基线 161 项可运行 Rust + 14 个文件 / 45 项前端测试）；2026-12-27 管理员验收通过单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期、MSI `perMachine` 实际安装/卸载（28 PASS / 0 FAIL / 0 SKIP，见该文档第 15 节）；仍未验证：Windows 真实 Wintun 跨机数据面/转发与跨机 loopback 代理、WebView2 引导器真实安装（本机已预装 WebView2）、Authenticode 签名；
2. macOS 原生 dmg/pkg、LaunchAgent、utun、Developer ID 签名与 notarization 未实机（仅脚本/模板与 YAML 校验）；
3. `cargo audit` 本机未完成真实扫描（CI 已配置；受镜像/网络限制）；
4. Docker/K8s 部署资产未在真实运行时拉起；
5. 跨主机外部共享状态适配器（Redis/etcd）未实现；共享 SQLite 仅单机/共享卷范围；
6. OS Keychain 后端未在真实桌面端到端验证（使用加密文件后备实测）；
7. 凭据/DEK 轮换仍未实现；远端 SFTP 目录浏览与目标端 `127.0.0.1` 代理已在后续分支补齐（Windows 契约/引擎/前端验证通过；WSL Kali Linux 真实 OpenSSH 目录列表与真实 TUN/netns 双节点 loopback 代理通过）；本机 PTY shell 已补齐并在 Windows 原生实测（Linux/macOS 共享 Unix `openpty` 路径未原生运行）；
8. RPM 与 AppImage 未在本机实际产出（配置/模板存在，缺少 rpmbuild/appimagetool）；
9. 自动更新只交付签署清单与验证器，自动下载/安装 UI 未启用；
10. 真实物理网络切换、对称 NAT 精确探测、Wi-Fi/蜂窝 QUIC 迁移未验证。
