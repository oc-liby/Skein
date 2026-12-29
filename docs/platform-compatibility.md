# 跨平台兼容性与平台差异

## 1. 支持目标

| 平台 | 架构 | 目标版本 | 当前验证程度 |
| --- | --- | --- | --- |
| Linux | x86_64（后续 arm64） | 主流发行版（glibc 2.31+；WebKitGTK 4.1） | M6 阶段已在本机（Kali rolling / Rust 1.100.1）完整编译、测试（148 项 Rust + 26 项前端）、运行 daemon/CLI/GUI；M3 TUN、M4 双节点转发、M6 崩溃恢复、deb/tar 构建安装与 Xvfb GUI 冒烟通过。本机 PTY、浅色主题、SFTP 目录浏览、目标侧代理与 Redis/etcd 适配器增补后本轮在 Windows 原生重跑（201 项可运行 Rust + 53 项前端）；WSL Kali（root）已补跑真实 OpenSSH `sftp.list`、真实 TUN/netns M4 loopback 代理、`m3_tun` 单侧候选注入重协商（通过运行时候选提供者测试钩子仅替换发起侧候选，对端保持宿主枚举基线；断言已执行、非跳过）与 `shared_state` 超时/配额测试通过，Linux 全量回归未在本轮重跑 |
| macOS | Apple Silicon / Intel | macOS 13+ | `skein-network`/`skein-agent` 交叉检查通过；M6 提供 dmg/pkg、LaunchAgent、签名/公证脚本与 macOS CI；**未在 macOS 原生环境运行/安装/签名** |
| Windows | x64（后续 arm64） | Windows 10/11 | 已在 Windows 10 19045 x64 原生（非管理员 + 2026-12-27 管理员提权）验证：Rust 1.100.1 + MSVC 14.44 + Win11 SDK 10.0.22621 构建；`cargo fmt/test/clippy`（当前基线 201 项可运行 Rust 测试）与前端 16 个文件 / 53 项测试通过；`package-windows.ps1` 产出 NSIS/MSI/便携 zip；NSIS 安装/覆盖升级/卸载、GUI/托盘/关闭到托盘/单实例/`--minimized`/HKCU 自启、Named Pipe DACL 与令牌 ACL、本机 PTY shell（`portable-pty`/ConPTY，含默认 PowerShell 与显式 `cmd.exe`）、SFTP 目录列表契约/前端目录浏览、目标侧 127.0.0.1 代理引擎与服务绑定契约、`skein-agent`/`skein-server`/daemon（`--no-tun`）原生运行通过；2026-12-27 管理员验收通过单机 Wintun 网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期、MSI `perMachine` 安装/卸载（`SUMMARY: overall=PASS pass=28 fail=0 skip=0`，见 `docs/operations/windows-acceptance.md` 第 15 节）；WSL Kali（root）补充验证了真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理。**未验证**：Windows 真实 Wintun 跨机数据面/转发与跨机 loopback 代理、Authenticode 签名（需证书）；详见 `docs/operations/windows-acceptance.md` |

Linux 上已真实运行 daemon、CLI、SQLite、IPC、事件订阅、异步操作、真实 OpenSSH `sshd` 集成测试与远程 PTY/exec；Windows 原生已实测命名管道 DACL、令牌 ACL、本机 PTY 与桌面生命周期；macOS 仍只有交叉检查。跨平台代码通过条件编译模块实现（Unix Socket / Windows Named Pipe、Unix 权限 / Windows 令牌 ACL、OS Keychain 平台存储），但**不把未实际运行的目标称为已验证**。

## 2. 数据目录与 IPC 端点

路径由 `skein_ipc::AppPaths::resolve` 统一解析（daemon 与 CLI 共用）：

1. 显式 `--data-dir`；
2. 环境变量 `SKEIN_DATA_DIR`；
3. `directories::ProjectDirs::from("dev", "Skein", "Skein")` 的 `data_dir`。

> 兼容：旧 `VELA_DATA_DIR` / `VELA_IPC_ENDPOINT` 仍作为 deprecated 回退读取，`SKEIN_*` 始终优先；显式指定数据目录（`--data-dir` 或上述环境变量）不触发跨目录自动迁移，但若该目录内只有 `vela.db` 而无 `skein.db`，会就地迁移 `vela.db`（含 `-wal`/`-shm`）→ `skein.db` 并保留旧文件。其余运行时变量 `SKEIN_LOG`、`SKEIN_DAEMON_METRICS_LISTEN`、`SKEIN_DAEMON_BIN`、`SKEIN_VAULT_BACKEND`、`SKEIN_ENROLL_TOKEN` 同样优先读取新名并回退旧 `VELA_*`。

| 平台 | 常见数据目录 | IPC 端点 | 备注 |
| --- | --- | --- | --- |
| Linux | `~/.local/share/skein` | `<data_dir>/run/daemon.sock` | 目录 `0700`，Socket/令牌/数据库 `0600`；路径 >100 字节报错 |
| macOS | `~/Library/Application Support/dev.Skein.Skein`（以 `directories` 为准） | `<data_dir>/run/daemon.sock` | 同一 Unix Socket 实现与权限模型 |
| Windows | `%APPDATA%\Skein\Skein\data`（以 `directories` 为准） | `\\.\pipe\skein-<data_dir SHA-256 前 16 hex>` | Named Pipe，`first_pipe_instance` + 显式当前用户 DACL + `PIPE_REJECT_REMOTE_CLIENTS`；无 Socket 文件 |

可用 `SKEIN_IPC_ENDPOINT` 或 `--ipc` 覆盖端点（例如测试使用短路径）。

首次以默认数据目录启动时，若新目录不存在或无 `skein.db` 且旧 Vela 默认目录存在，会复制迁移 `vela.db`（含 `-wal`/`-shm`）→ `skein.db`、`vault/` 与 `gui-window-state.json`；不迁移 `daemon.lock`/`run/ipc.token`，旧目录保留，迁移幂等且并发安全。显式数据目录（`--data-dir`、`SKEIN_DATA_DIR` 或旧 `VELA_DATA_DIR`）只执行同目录内 `vela.db`→`skein.db` 就地迁移，不会跨目录复制旧默认目录的 `vault/` 与窗口状态。

## 3. 功能与平台依赖矩阵

| 能力 | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Daemon 单实例锁（`fs2`） | 文件锁 | 文件锁 | 文件锁 |
| 本地 IPC 传输 | Unix Domain Socket | Unix Domain Socket | Named Pipe |
| IPC 对端身份 | `SO_PEERCRED` UID 比较 | `SO_PEERCRED` UID 比较 | 命名管道显式仅当前用户 DACL + `PIPE_REJECT_REMOTE_CLIENTS` + HMAC 握手；原生实测 SDDL 仅含当前用户 SID 允许 ACE |
| 令牌文件权限 | 0600（mode 检查、拒绝非普通文件/符号链接） | 同 Linux | 创建时应用仅当前用户 DACL（禁用继承）；读取时校验有效 DACL 仅当前用户允许 ACE 且为普通文件；原生实测 `AreAccessRulesProtected=True` 且仅当前用户 ACE |
| SFTP（M2 + 目录浏览） | `russh-sftp` 流式分块、校验、续传、进度、取消，Linux 实测；`sftp.list`/`skein sftp ls`/GUI 目录浏览器已实现，真实 OpenSSH 目录列表用例在 WSL Kali 通过 | 同实现（待 macOS 实测） | 同实现；Windows 原生通过 `sftp.list` 契约（dry-run/上限/超时/本机会话拒绝/审计）与前端导航单测；真实 sshd/SFTP 端到端按 Linux cfg |
| 代理/跳板（M2） | SOCKS5/HTTP CONNECT、两跳 ProxyJump，Linux 实测 | 同实现（待 macOS 实测） | 同实现（Windows 原生未做真实代理/跳板端到端） |
| GUI 渲染与前端 | WebKitGTK 4.1 + Vite/React/TS/xterm.js，Xvfb 实测 | WKWebView，同前端产物（待原生实测） | WebView2 原生实测：窗口渲染、daemon 连接、托盘、关闭到托盘、单实例激活、`--minimized`、自启 |
| 系统托盘与窗口 | libayatana-appindicator / StatusNotifier；托盘/关闭到托盘/单实例/窗口状态逻辑已实现，Xvfb 启动与窗口几何实测，真实托盘点击待桌面验收 | 菜单栏托盘，同实现（待实测） | 系统托盘原生实测：`tray_icon_app` 托盘窗口注册、关闭到托盘、单实例激活、`--minimized`；托盘菜单点击与多显示器未自动化 |
| 导出保存 | Tauri 后端写入系统下载目录，自动避免重名，Linux 实测 | 同实现（待实测） | 同实现（待实测） |
| 远程 PTY（M2） | `russh` `request_pty` + `request_shell`，Linux 实测 | 同实现（待 macOS 实测） | 同实现（Windows 原生未做真实 sshd PTY 端到端） |
| 本机 PTY shell | `portable-pty` Unix `openpty` 已实现（代码路径与契约测试；本轮未在 Linux 原生运行） | `portable-pty` 共享 Unix `openpty` 代码路径（未原生实测） | `portable-pty` ConPTY **已实现并原生实测**：默认 `powershell.exe -NoLogo`、显式 `cmd.exe`、input/read/resize/close、`ESC[6n` 自动应答、审计/幂等与事件通过 |
| 终端编码（M2） | 统一 Rust 编解码层（UTF-8/GBK/GB18030/Big5/Shift_JIS/EUC-JP/Latin-1/Windows-1252），Linux 实测 | 同实现 | 同实现；本机 PTY 默认 UTF-8 并继承统一流式编解码层（Windows 原生验证 ASCII/UTF-8 路径；GBK 控制台代码页交互未专项实测） |
| 凭据保险库（M2） | OS Secret Service 优先 + 0600 加密文件后备；无 D-Bus 后备已验证 | macOS Keychain 优先 + 0600 文件后备 | Windows Credential Manager 优先 + 0600 文件后备 |
| 虚拟网卡（M3） | TUN `/dev/net/tun` + `ip`，**已真实运行测试**（`/32` 地址、虚拟网段路由、MTU/metric、退出清理） | utun `com.apple.net.utun_control` + `/sbin/ifconfig`/`/sbin/route`，代码已实现并通过交叉检查；**未实机** | Wintun 0.14.1 已打包并可动态加载；路由冲突检查已修复并新增 Windows 单测；2026-12-27 管理员验收通过单机 `Skein` 适配器、`/32` VIP、虚拟网段路由、`NlMtu=1380`/metric=5300、默认路由不变与断开清理；**Windows 跨机 Wintun 数据面未实机** |
| TUN 权限 | `CAP_NET_ADMIN`/root | 管理员授权/网络扩展 | 管理员安装驱动/服务；2026-12-27 管理员验收已验证单机 Wintun 适配器/IP/路由/清理（`scripts/verify-windows-admin.ps1`）；跨机数据面待验证 |
| 节点 Agent / 服务器（M3） | `skein-agent`/`skein-server` 已真实运行测试（协调/中继/部署/配额） | `skein-network`/`skein-agent` 交叉检查通过，运行待实测 | `skein-server init/run`、健康/指标/令牌、`skein-agent` 入网、daemon 内嵌节点 `--no-tun` 双节点直连 QUIC 与 VIP 分配已在 Windows 原生验证；2026-12-27 管理员验收已验证单机 Wintun 网卡/IP/路由/清理，跨机 TUN 数据面待实机 |
| 目标侧 `127.0.0.1` 服务代理 | `m4_forward.rs` 真实 TUN/netns 双节点场景在 WSL Kali（root）通过，含直连/仅中继代理转发 | 同实现（未实测） | `skein-agent` TCP/UDP 回环转发引擎、配置校验/能力声明、`service.target_binding` 持久化/就绪与 CLI/GUI 契约在 Windows 原生测试通过；真实 Wintun 跨机代理仍未实机验证 |
| 系统服务（M6） | daemon：systemd user/system 模板 + `install-daemon.sh`（临时 unit 目录幂等与 `systemd-analyze verify` 已测）；Agent：`node.install-command`/`node.deploy` 支持 systemd user/system | daemon：LaunchAgent 模板 + `install-daemon.sh`（脚本已实现，未实机）；Agent：LaunchAgent 生成，远程部署未实现 | daemon：WinSW 模板 + `install-daemon.ps1`；`-DryRun` 渲染与 XML 校验通过；2026-12-27 管理员验收通过实际 `install/start/status/uninstall`（`skein-daemon-service.xml` 配置名修复，服务/进程/文件无残留）；Agent：`sc.exe` 安装命令模板，远程 SSH 部署未实现 |
| 安装包（M6） | Tauri bundle 配置 + `package-linux.sh`；**deb/tar.gz 已实际构建安装**；rpm spec/AppImage 入口存在但本机无工具未产出 | dmg/pkg 构建、sidecar、LaunchAgent、签名/公证脚本模板（未实机） | NSIS currentUser 已实际构建并验证安装/覆盖升级/卸载；MSI 已构建，2026-12-27 管理员验收通过干净 `perMachine` 安装到 `C:\Program Files\Skein` 与卸载（测试前后隔离/恢复旧 `HKCU\Software\Skein\Skein` 默认值）；便携 zip 已验证；WebView2 引导；Authenticode 签名未执行 |
| 桌面自启（M6） | XDG `~/.config/autostart/skein.desktop`，`--minimized`，路径转义单测通过 | `~/Library/LaunchAgents/dev.skein.ssh-manager.autostart.plist`，`--minimized`，XML 转义单测通过 | `HKCU\...\Run\Skein` = `"<exe>" --minimized`，原生实测写入/移除通过 |

## 4. 构建依赖与环境

### 4.1 通用

- Rust stable（`rust-toolchain.toml`；当前工具链 `rustc 1.100.1`）。
- Node.js 24 + npm（仅构建/测试 `crates/skein-gui/frontend` 前端需要；`frontend/dist` 被忽略，因此裸 `cargo build/check/test` 前需先执行 `npm run build`）。
- C 编译器与 `pkg-config`：`rusqlite` bundled 模式编译 SQLite。
- 首次构建会生成/使用 `Cargo.lock`；提交 `Cargo.lock` 保证可复现构建。

### 4.2 Linux（Tauri 2）

本环境已验证以下系统包（Debian/Kali 系）：

```bash
sudo apt-get install -y build-essential pkg-config libssl-dev \
  libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev \
  libayatana-appindicator3-dev libxdo-dev file
```

- 无显示器环境可用 `dbus-run-session -- xvfb-run -a -s "-screen 0 1280x900x24 +extension GLX +render -noreset"` 做 GUI 启动冒烟测试；容器/root 下 WebKit 需要 `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1` 与 `WEBKIT_DISABLE_DMABUF_RENDERER=1`（仅测试环境；否则可能出现空白窗口）。
- 前端构建/测试：`npm ci --prefix crates/skein-gui/frontend && npm run build --prefix crates/skein-gui/frontend && npm test --prefix crates/skein-gui/frontend`；Vite 产物由 Tauri `frontendDist` 嵌入，不依赖 CDN。
- 托盘功能依赖桌面环境的 StatusNotifier/AppIndicator 支持；缺失时窗口仍可运行，托盘显示取决于桌面环境。
- M3 Linux TUN 需要 `/dev/net/tun` 与 `CAP_NET_ADMIN`（或 root）；本环境以 root 真实创建 TUN 并完成双节点内核 ICMP 往返与路由清理测试。生产部署建议专用用户 + capability。

### 4.3 macOS

- Xcode Command Line Tools；Tauri 使用系统 WKWebView。
- 目标 `x86_64-apple-darwin` 的 `skein-network`（含 utun 代码路径）与 `skein-agent` 编译检查已通过。本 Linux 环境缺少 Apple SDK，`ring` 的 C 依赖使用主机 ABI 编译并仅做 `cargo check`：

```bash
CC_x86_64_apple_darwin=clang AR_x86_64_apple_darwin=ar \
RANLIB_x86_64_apple_darwin=ranlib \
CFLAGS_x86_64_apple_darwin='--target=x86_64-linux-gnu' \
cargo check -p skein-network -p skein-agent -p skein-core -p skein-store \
  -p skein-daemon -p skein-cli --target x86_64-apple-darwin
```

- 该结果只证明 Rust 类型与 utun 条件编译路径通过，不代表 macOS 运行时/路由权限已验证；`aarch64-apple-darwin`、完整 workspace 与 utun 实机测试应在 macOS CI/原生环境补充。
- 系统托盘使用菜单栏图标；应用打包需签名与公证（M6）。
- utun 创建与路由修改需要管理员权限；长期方案评估 Network Extension（需要 Apple entitlement），阶段一不承诺 MAS 分发。

### 4.4 Windows

- Rust MSVC 工具链（推荐 `x86_64-pc-windows-msvc`）+ Visual Studio Build Tools（C++）；Tauri 2 使用系统 WebView2 Runtime（Windows 11 预装，Windows 10 需引导安装）。
- 当前已在 Windows 10 19045 x64 原生（非管理员 + 2026-12-27 管理员提权）完成：Rust 1.100.1 + MSVC 14.44 + Windows 11 SDK 10.0.22621 + Node 26.12.1；`cargo fmt/test/clippy`（201 项可运行 Rust 测试）、前端 16 个文件 / 53 项测试与 Vite 构建、`scripts/package-windows.ps1`（NSIS/MSI/便携 zip）全部通过（详见 `docs/operations/windows-acceptance.md`）。
- 已验证：NSIS currentUser 安装/覆盖升级/卸载、便携 zip、安装后 GUI 启动/一键启动 daemon/已运行 daemon 自动连接、托盘窗口注册与关闭到托盘、单实例激活、`--minimized`、HKCU 自启、Named Pipe 仅当前用户 DACL 与令牌文件受保护 ACL、本机 PTY shell（`portable-pty`/ConPTY）、`skein-server`/`skein-agent`/daemon `--no-tun` 双节点直连 QUIC 与 VIP 分配；2026-12-27 管理员提权验收通过真实 Wintun 单机网卡/IP/路由/MTU/metric/清理、WinSW `install/start/status/uninstall`、MSI `perMachine` 安装/卸载（28 PASS / 0 FAIL / 0 SKIP）。
- 2026-12-30 GUI 批次补充：Windows 打包脚本默认经 WSL 构建并随包携带 `linux/skein-agent` 与 `linux/skein-server`（`crates/skein-gui/tauri-resources/` 已 gitignore，不入库），便携 zip 含 `linux/`；Windows GUI 一键部署 Linux SSH 主机时自动定位并校验 ELF/PE/Mach-O 文件头，缺失时明确报错并可手填路径。导出平台判定、Linux 二进制自动定位、部署前置与多服务器选择已有自动化测试；**未重新打包并做实机 GUI 点击复验**。
- 仍待完成：
  1. Windows 真实 Wintun 跨机数据面/转发与目标侧 `loopback_proxy` 跨机路径（本次只验证单机适配器/IP/路由/清理与本地协调连接）；
  2. 数据库文件 ACL 的额外运行时校验（当前依赖用户数据目录 ACL）；
  3. 远程 Windows SSH 节点部署（目前仅安装命令模板）与 Authenticode 签名产物。

## 5. 文件权限与安全差异

- Unix：`AppPaths::ensure_directories` 将数据目录与 `run/` 设为 `0700`；Socket 与令牌设为 `0600`；读取令牌时拒绝组/其他用户权限位；`SO_PEERCRED` 校验同 UID。
- Windows：命名管道创建时以当前用户 SID 构造显式 DACL（仅允许当前用户 `GENERIC_READ|GENERIC_WRITE`），启用 `PIPE_REJECT_REMOTE_CLIENTS`；令牌文件在创建 temp 阶段应用仅当前用户 DACL 并禁用继承，读取时枚举有效 ACL 的允许 ACE，拒绝符号链接/特殊文件或包含其他主体的权限。已在 Windows 原生运行时验证：daemon 管道 SDDL 为 `D:(A;;0x12019f;;;S-1-5-21-2482107046-953068915-3310415373-1001)`（仅当前用户），令牌文件 `AreAccessRulesProtected=True` 且仅当前用户 ACE；数据库文件 ACL 仍依赖用户数据目录 ACL，未额外校验。
- macOS 与 Linux 共享 Unix 传输代码与权限模型。

## 6. 平台相关行为差异（设计决策）

1. **路径长度**：Unix Socket 路径限制在 100 字节内；长用户名/深目录可能触发错误，提示使用 `--ipc` 短路径。
2. **换行与终端**：协议与 JSON 统一 `\n`；Windows 本机 PTY 使用 ConPTY，daemon 自动应答并剥离 ConPTY 启动时的 `ESC[6n` 光标位置查询（回复 `ESC[1;1R`），避免 CLI/无终端客户端卡住；远程 SSH PTY 与 Linux/macOS 本机 PTY 共享同一会话契约。
3. **信号与关闭**：Unix 监听 `Ctrl-C` 与 `SIGTERM`；Windows 监听 `Ctrl-C` 并通过服务控制管理器（M6）触发优雅关闭。
4. **命名管道**：管道名由数据目录绝对路径哈希派生，避免不同数据目录冲突；`first_pipe_instance` 防双 daemon。
5. **GUI 托盘**：Linux 依赖桌面状态栏扩展；若托盘不可用，可通过单实例再次启动显示窗口，或使用托盘/设置中的退出；开机自启默认 `--minimized`，可在设置页关闭。
6. **编码**：主机/会话编码由统一 Rust 编解码层按连接配置处理，不假设系统区域设置；`session read` 保证字符边界，`session send` 拒绝不可映射字符。
7. **TUN 路由**：三个平台都只添加虚拟网段路由，不修改默认路由；Linux 实测使用 `ip addr add <vip>/32` + `ip route add <cidr> dev <iface> metric <m>`，Windows 代码使用 `New-NetIPAddress -PrefixLength 32` + `New-NetRoute`，macOS 代码使用 `ifconfig`/`route`。Windows metric 与 Linux metric 语义不同，配置层保留统一整数并映射到平台接口；Windows Wintun 路由冲突检查已修复并加入单测，真实网卡/IP/路由/清理因当前会话无管理员权限未实机验证；macOS 未实机。
8. **本地转发**：`skein-core::forward` 使用 Tokio 跨平台 TCP/UDP 套接字，默认仅绑定 `127.0.0.1`；实际拨号目标虚拟 IP 依赖 OS 虚拟网卡路由。Linux 已通过双 TUN/netns 真实端到端验证；Windows/macOS 复用同一转发引擎与 Wintun/utun 路由，但转发路径尚未实机验证，且要求本地与目标节点均启用虚拟网卡（目标节点声明 `tun` 能力）。

## 7. 验证矩阵（M0–M6 实际执行）

历史 M4 记录（Linux Kali rolling x86_64，Rust 1.100.1）与 M5 当前记录：

```bash
# M4 本次实际执行
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --workspace --all-targets --target x86_64-pc-windows-gnu
CC_x86_64_apple_darwin=clang AR_x86_64_apple_darwin=ar \
RANLIB_x86_64_apple_darwin=ranlib \
CFLAGS_x86_64_apple_darwin='--target=x86_64-linux-gnu' \
cargo check -p skein-network -p skein-agent --target x86_64-apple-darwin

# 本次已重跑（含 M4 网络/转发页面与单测）
npm ci --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend
npm test --prefix crates/skein-gui/frontend
# 无头 GUI 冒烟：启动 daemon 后运行 skein-gui 并截图（见 §4.2 环境变量）
```

结果：

- 全 workspace Linux `fmt`、严格 `clippy -D warnings` 与 **119 项 Rust 测试**全部通过；前端 **25 项 Vitest/Testing Library 测试**、`npm run typecheck` 与 `npm run build` 通过；
- Rust 构成：`skein-types` 9、`skein-core` 26（含 M4 TCP/UDP 转发引擎 2 项）、`skein-ipc` 16、`skein-store` 4、`skein-daemon` 5、`skein-network` 10（Ed25519/CA/票据/令牌/VIP/限流/TUN 解析）、`skein-gui` 8、`skein-agent` 11（3 单元 + CLI + 5 类 M3 集成）、`skein-server` 9（配置/存储/CLI）、`skein-cli` 21（含 M3 网络生命周期与 M4 双节点转发端到端）；
- 真实 OpenSSH 集成测试（自包含临时用户/端口/host key/client key）覆盖密码/公钥/Agent、exec、PTY/resize/多编码/重连/主机密钥策略，以及 SFTP 二进制/空文件/取消/上传下载续传/会话目标、两跳 ProxyJump + SFTP、认证 SOCKS5/HTTP CONNECT 代理与代理连通性测试；
- 运维集成测试覆盖设置 schema/敏感项/事件/审计/重启、主机导入导出 dry-run/四种冲突策略/秘密字段拒绝、审计过滤与 NDJSON、`diagnose`、事件回放/保留/缺口、120 并发健康请求与 40 并发 `operation.wait` 背压；
- M3 真实网络集成测试（`crates/skein-agent/tests/m3_*.rs`、`crates/skein-cli/tests/m3_network.rs`）：双节点直连不经中继、强制中继与端到端密文（中继观察者抓取字节断言无明文）、中继→直连升级与滞回、路径变化事件、真实 Linux TUN 内核 ICMP 往返/候选地址更新/路由清理/默认路由不变、一次性令牌/续期/吊销/Admin CA 隔离、字节与并发配额/连接限流/健康与 Prometheus、真实 `sshd` + SFTP 节点部署/取消/审计/无令牌残留、CLI 经 daemon 的网络生命周期与秘密卫生；
- M4 真实双节点转发集成测试（`crates/skein-cli/tests/m4_forward.rs`）：宿主节点（TUN）+ 独立 `ip netns` 目标节点（TUN）+ 本地 TCP/UDP echo 服务，验证直连与仅中继路径下 `127.0.0.1:<local_port>` 转发、长连接跨中继→直连升级、对端离线 `degraded` 与自动恢复、虚拟局域网断开 `failed` 与重连恢复、策略拒绝/端口冲突错误码、显式非回环确认与审计、服务引用保护、指数快照 `seq`、事件全序列、端口释放，以及转发启停前后宿主/netns 网卡与默认路由不变；
- Windows 目标上完整 workspace（含 daemon/store/CLI/GUI、`russh`、`russh-sftp`、Windows ACL FFI、`keyring` Windows 后端、Wintun 代码路径）历史 M4 阶段曾通过交叉编译；**后续已在 Windows 10 原生实机运行，见本文末尾“Windows 原生实测补充（2026-12-25）”与 `docs/operations/windows-acceptance.md`**；
- macOS 目标上 `skein-network`（含 utun 代码路径）、`skein-agent`、`skein-core`、`skein-store`、`skein-daemon` 与 `skein-cli` 交叉检查通过（按 §4.3 环境变量用主机 ABI 编译 C 依赖）；`skein-gui` 的 Apple SDK 依赖、Keychain/utun/转发路径的原生运行未在本环境验证，需在 macOS CI/原生环境补充；
- 阶段四 GUI 在 Linux Xvfb + D-Bus 下真实启动 daemon 与 GUI，验证 health/version、CLI 写入后 GUI 实时同步（host/group 事件）、主机 CRUD 与连通性测试、凭据掩码单向导入且 SQLite/保险库无明文、真实 `sshd` 多标签终端交互与 fit resize、SFTP 512 KiB 上传与 SHA-256 校验、操作/事件/审计展示、主题与语言切换、单实例激活信号与窗口状态；M4 新增虚拟局域网与 P2P 内网穿透页面通过类型检查、25 项前端单测与生产构建，并复用同一事件/RPC 桥接；未在真实托盘桌面环境做 M4 页面鼠标点击/多显示器验证。该条为历史 Linux 记录；Windows 原生 GUI 生命周期后续已实测（见文末），macOS 原生桌面仍未运行；
- 远端 SFTP 目录浏览已实现（`sftp.list`/`skein sftp ls`/GUI 目录浏览器；Windows 契约、核心排序/权限单测与前端导航测试通过；WSL Kali Linux 真实 OpenSSH 目录列表集成测试通过）；导出 JSON/NDJSON 由 `save_export_file` 写入系统下载目录（不可用时回退到应用数据目录）、避免同名覆盖并在 UI 返回实际路径，Linux 已验证写入逻辑，Windows/macOS 待原生实测。

### M5 本机实测补充（2026-12-21，Linux x86_64 容器，Rust 1.100.1）

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p skein-agent --example m5_drill
PROFILE=debug deploy/scripts/fault-drill.sh
PROFILE=debug deploy/scripts/load-test.sh
python3 scripts/generate-supply-chain.py --check
# K8s/Compose YAML 与 ConfigMap JSON 静态解析、deploy/scripts/*.sh bash -n
```

结果：

- M5 新增 `skein-server` 单元/集成测试（配置校验、中继调度、弱状态、指标/OTLP 脱敏、热加载/监听重绑/证书轮换/排水/CLI）与 `skein-agent` 故障切换/灰度/远端中继集成测试均通过；全 workspace 共 39 个测试二进制、139 项 Rust 测试全部通过，既有 M2–M4 测试保留通过；
- 脚本入口最终复跑（debug/loopback）：滚动排水迁移 9 ms、主协调硬故障切换 139 ms、4 节点/6 条中继会话下 128 个 4096 字节注入包全部送达（约 61.3 Mbps）、64 KiB 配额下持久化用量 61862 字节且触发拒绝；详见 `docs/operations/benchmarks.md`；
- 部署资产：`deploy/docker/Dockerfile`、`compose.yaml`、`deploy/systemd/*`、`deploy/k8s/*` 与脚本通过 `bash -n` 及 YAML/JSON 静态校验；通配符 SAN 证书初始化通过；`SKEIN_*` 环境覆盖与 `status --live` 冒烟通过；
- 未在本环境验证（历史 M5 Linux 记录）：Docker 镜像构建/运行、K8s 实际部署/滚动更新、`cargo audit` 真实扫描（CI 已集成；本机镜像网络受限）、Windows/macOS 原生运行（Windows 后续见文末原生补充）、真实网络/大带宽基准；
- 交叉编译说明：本环境 M5 阶段未重新安装 Windows/macOS Rust targets；跨平台编译门禁由 `.github/workflows/ci.yml` 的 `windows-latest` / `macos-14` 矩阵承担（历史 M4 记录曾通过交叉编译）。

### M6 本机实测补充（2026-12-24，Linux x86_64）

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm run typecheck --prefix crates/skein-gui/frontend
npm test --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend
python3 scripts/generate-supply-chain.py --check
./scripts/package-linux.sh
sha256sum -c dist/linux/SHA256SUMS
sudo dpkg -i dist/linux/skein_0.1.0_amd64.deb
systemd-analyze verify /usr/lib/systemd/user/skein-daemon.service
```

结果：

- Rust 全量 **148 项**（32 个测试二进制 + 8 个 doc-test 目标）、前端 **26 项**、fmt/clippy、SBOM/许可证一致性全部通过（均为 M6 Linux 阶段计数；本机 PTY 与浅色主题增补后本轮在 Windows 原生重跑，Linux 未重跑）；真实 `sshd`、TUN、netns/M4 双节点转发（含 daemon 重启后网络/转发恢复）与 M6 daemon 强杀恢复测试均在 Linux 实际执行；
- Linux `deb` 与 `tar.gz` 实际生成、`sha256sum -c` 通过、`dpkg -i` 安装成功；安装后 `skein-daemon`/`skein`/`skein-agent`/`skein-server` 均报告 `0.1.0`，`health` 显示 schema v7（该次 M6 Linux 验收时的版本；当前已迁移至 v9）与 `host.certificate_ca`/`session.recovery` 能力；
- GUI 在 Xvfb + D-Bus 下启动：窗口标题 `Skein SSH Manager`、`gui.lock` 存在、daemon `active_connections=3`、第二次启动退出且窗口数仍为 1、daemon 日志无探测握手失败；窗口出现约 1007 ms；daemon 启动 55–62 ms、空闲 RSS 12.3–12.4 MiB；
- 服务脚本在 `--unit-dir` 下 user/system 重复安装幂等、状态/卸载通过；`systemd-analyze verify` 通过；
- 备份/恢复、Ed25519 更新清单签名/篡改拒绝、`start_daemon` 真实拉起 daemon 测试通过；
- **未验证（历史 M6 Linux 记录）**：当时 Windows/macOS 原生安装与 GUI、Wintun/utun、Windows ACL 等均未验证；其中 Windows 原生构建、NSIS/便携包、GUI 生命周期、Named Pipe/令牌 ACL 与本机 PTY 后续已由文末 Windows 原生补充验证，仍未验证项以 Windows 补充与 `docs/operations/windows-acceptance.md` 为准；macOS、真实签名/公证、RPM/AppImage、Docker/K8s、`cargo audit` 本机扫描仍未验证。

详见 `docs/operations/m6-acceptance.md`。

### Windows 原生实测补充（2026-12-25，Windows 10 19045 x64，非管理员）

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm ci --prefix crates\skein-gui\frontend
npm test --prefix crates\skein-gui\frontend
npm run typecheck --prefix crates\skein-gui\frontend
npm run build --prefix crates\skein-gui\frontend
.\scripts\package-windows.ps1
```

结果：

- 2026-12-25 基线：`cargo fmt`/`cargo clippy -D warnings`/`cargo test --workspace` 全部通过（Windows 下可运行 Rust 测试 **140 项**）；前端 **11 个文件 / 32 项测试**、类型检查与构建通过；2026-12-27 管理员验收轮基线更新为 **161 项可运行 Rust 测试 + 14 个文件 / 45 项前端测试**；2026-12-27 功能批次收尾基线更新为 **201 项可运行 Rust 测试 + 16 个文件 / 53 项前端测试**；2026-12-29 GUI 批次 1 重构后前端自动化基线更新为 **22 个文件 / 78 项前端测试**（未重新打包实机复验）；
- `scripts\package-windows.ps1` 产出 NSIS（7.11 MiB）、en-US/zh-CN MSI（约 10.15–10.16 MiB）与便携 zip（16.20 MiB），`SHA256SUMS.txt` 全量校验通过；未配置签名证书，产物未签名；
- NSIS 安装/覆盖升级/卸载、GUI 启动与一键启动 daemon、托盘窗口注册与关闭到托盘、单实例激活、`--minimized`、HKCU 自启、Named Pipe DACL（仅当前用户）与令牌 ACL 均在本机实测通过；
- 本机 PTY shell（`portable-pty`/ConPTY）Windows 原生 3 项端到端测试通过：无主机开显式 `cmd.exe`、默认 `powershell.exe -NoLogo`、交互输入/`session.read`/`100x30` resize/退出关闭、幂等重放、审计、`session.output`/`session.status`/`session.resized` 事件、`exec/sftp --session` 拒绝；
- `skein-server init/run`、`/livez`/`/readyz`/`/status`/`/metrics`、`skein-agent` 入网、daemon `network connect --no-tun` 双节点直连 QUIC 与 VIP 分配/断开在 Windows 原生通过；
- 2026-12-27 管理员验收已通过真实 Wintun 单机网卡/IP/路由/清理、WinSW 服务生命周期、MSI `perMachine` 实际安装/卸载（`SUMMARY: overall=PASS pass=28 fail=0 skip=0`，见 `docs/operations/windows-acceptance.md` 第 15 节）；仍未验证：Windows 真实 Wintun 跨机数据面/转发与跨机 loopback 代理、Authenticode 签名（需证书）、WebView2 引导器真实下载安装（本机已预装）。Linux 真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理已在 WSL Kali 补充验证通过。完整证据见 `docs/operations/windows-acceptance.md` 与 `docs/requirements-traceability.md`。

## 8. CI 计划

仓库提供：

- `.github/workflows/ci.yml`：
  - Linux：Node 24 `npm ci`/`test`/`typecheck`/`build`、`bash -n`/Python/PowerShell 脚本校验、fmt、clippy、**root 下 `cargo test --workspace`**（结束后归还 target 权限）、`cargo fetch --locked`、供应链 `--check`、上传 SBOM/许可证、`cargo audit`；
  - Windows：Node 24 typecheck/build、`cargo check --workspace --all-targets`、跨平台单测、Tauri 编译；
  - macOS：Node 24 typecheck/build、`cargo check --workspace --all-targets`、跨平台单测；
- `.github/workflows/release.yml`：
  - 三平台分别执行前端/Rust 检查与打包（Linux deb/tar、Windows NSIS/MSI + Wintun、macOS app/dmg/pkg + LaunchAgent）；
  - 可选导入 Windows PFX、Apple P12、Ed25519 更新签名私钥、GPG 私钥（未配置时明确保持未签名）；
  - publish job 汇总产物、生成 `update-manifest.json` 与 `SHA256SUMS`、上传 `release-bundle` 并创建草稿/正式 Release。

CI 配置本身需在托管 Runner 上实际跑通后再更新对应平台验证状态；Windows 已完成非管理员原生验收与 2026-12-27 管理员提权验收（见文末与 `docs/operations/windows-acceptance.md` 第 15 节），macOS 仍未原生验证。本机 Linux 的打包/安装/GUI 冒烟不能替代 Windows/macOS 原生验证；Windows 管理员三项已按 `scripts\verify-windows-admin.ps1` 的提权日志回填，仍待实机的是 Windows 跨机 Wintun 数据面/转发等。
