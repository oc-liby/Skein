# 安装、启动与卸载

本文面向使用 Skein 的最终用户和管理员。服务器（协调/中继）部署不在本文范围，见 `docs/deployment.md`；CLI/AI 用法见 `docs/cli-ai-guide.md`；备份恢复见 `docs/backup-restore.md`。

## 1. 产品组成

| 文件 | 作用 |
| --- | --- |
| `skein-gui` | Tauri 原生桌面窗口、系统托盘、终端/SFTP/局域网/转发工作台 |
| `skein-daemon` | 常驻本地守护进程，独占 SQLite/凭据保险库/SSH 会话/事件总线 |
| `skein` | 本地 CLI，通过 Unix Socket / Windows Named Pipe 连接正在运行的 daemon |
| `skein-agent` | 目标机虚拟局域网节点程序（正规本地服务，主动出站连接用户自建服务器） |
| `skein-server` | 用户自行部署的协调/中继服务器程序（不含在客户端默认启动项中） |

重要原则：

- 客户端**不内置任何官方协调/中继服务器地址**，也不会自动连接公共服务器。
- GUI 和 CLI 都不直接访问 SQLite；它们共同连接同一个运行中的 `skein-daemon`。
- CLI 调用要求 daemon 已经在运行；在桌面端，GUI 会在 daemon 未启动时提示并提供“启动守护进程”。

## 2. Linux

### 2.1 支持环境

- x86_64 / aarch64，glibc 2.31+；
- 桌面依赖：WebKitGTK 4.1、GTK 3、librsvg、AppIndicator（具体包名随发行版略有差异，Debian/Ubuntu 见下）；
- 可选运行依赖：`openssh-client`（SSH 主机操作）、`iproute2`（TUN/虚拟网段路由）、`systemd`（用户/系统服务）；
- 虚拟局域网 TUN 需要 `/dev/net/tun` 与 `CAP_NET_ADMIN`（用户级桌面模式通常仅 SSH/SFTP/转发可用；需要 TUN 时使用系统服务或由管理员授权）。

### 2.2 安装 `.deb`

```bash
sudo apt-get update
sudo dpkg -i dist/linux/skein_0.1.0_amd64.deb
# 如提示缺少依赖：
sudo apt-get -f install
```

安装位置：

- `/usr/bin/skein-gui`、`/usr/bin/skein-daemon`、`/usr/bin/skein`、`/usr/bin/skein-agent`、`/usr/bin/skein-server`
- `/usr/share/applications/dev.skein.ssh-manager.desktop`
- `/usr/share/icons/hicolor/.../dev.skein.ssh-manager.png`
- `/usr/lib/systemd/user/skein-daemon.service`
- `/usr/lib/skein/install-daemon.sh`、`backup-data.py`、`verify-update.py`
- `/usr/share/doc/skein/`（README、第三方许可证、SBOM、docs）

### 2.3 启动方式

1. 从应用菜单启动 `Skein`，或执行 `skein-gui`；
2. 若 daemon 未运行，窗口顶部显示离线提示，点击 **启动守护进程**；GUI 会优先尝试已安装的服务，否则直接拉起 `skein-daemon`，随后自动重连；
3. 也可手动前台运行或交给 systemd 托管：

```bash
# 前台调试（数据目录可自定义）
skein-daemon --data-dir /tmp/skein-demo --log info
```

托盘菜单包含：连接状态、显示 Skein、启动守护进程、重新连接守护进程、开机自启、重置窗口位置、退出 Skein。关闭窗口默认隐藏到托盘，不退出 daemon；单实例激活、托盘左键或任务栏恢复会先取消最小化再显示并聚焦已有窗口。窗口最小化时不会覆盖上次保存的尺寸与位置，启动时若保存位置不在任一显示器工作区内会回退为居中显示。Windows 下 GUI 探测服务与读写自启项时隐藏控制台窗口，不闪烁黑框。

GUI 顶部菜单栏六个一级入口为 **开始 / SSH 连接 / 虚拟局域网 / P2P 内网穿透 / 远程主机 / 设置**（右侧显示守护进程状态、主题、语言与版本/IPC）；默认启动进入 SSH 连接页并自动打开一个本机 shell 终端标签（已有存活本机会话则复用，仅首次连接尝试一次；自动打开期间显示加载态，失败时才提示并回落到空态），不再以开始页作为默认落地页。SSH 连接页为顶部工具栏（本机 shell/管理/刷新/离线重连/新建与上次更新时间）+ 左侧 SSH 主机列表 + 右侧多会话终端标签，终端下方为默认折叠的文件浏览面板（展开后复用 SFTP 目录浏览）；单击主机行仅选中高亮，双击主机行或点“新建会话”按钮/菜单每次新建并激活一个终端标签（同一主机可开多个独立会话，已有标签可切换），顶部不显示一键部署 Agent 与虚拟局域网提示条，部署入口保留在主机行“…”菜单/详情与主机行右键菜单（应用内屏蔽 WebView 默认右键菜单）；点“新建 SSH 连接”可粘贴 `user@host:port` 自动拆分并完成三步向导（地址 → 认证并测试连接 → 保存并打开终端），分组、标签、导入导出与跳板/代理等高级项收在折叠区；主机行菜单/详情提供「一键部署 Agent」（需先在虚拟局域网连接服务器并加载节点目录，多服务器可选目标服务器）与「一键部署中继服务器」。虚拟局域网页进入即显示「服务器列表」与「新建服务器」/「从 SSH 主机一键部署」：服务器行可连接/断开、编辑、删除；“连接”只测试连通性并读取节点目录，不 enroll、不建 TUN、不分配本机 IP；连接后显示在线节点目录，支持多选节点组建小网，在线节点右键「尝试开启 P2P」并在成功后携带预选节点进入 P2P 内网穿透页；Agent/P2P 结果的「连接参数」不含协调/中继地址。P2P 内网穿透页默认是“选目标节点 → 选常用/填远程端口 → 自动建议空闲本机端口 → 新建并启动”的三步表单与规则列表，活动规则展示节点名、`node_id`、VIP、在线状态、P2P 路径与本机访问地址；服务定义、协议/绑定地址、`target_binding`、目标策略、实时连接/路径详情、流量历史、目标代理与事件审计收在默认折叠的“高级”区。远程主机页自动发现 WSL 发行版并显示 Linux 客户端安装/运行状态，提供显式启动/停止/连接/切回本机与双向配置共享。设置页默认只显示外观、语言、守护进程与开机自启；“高级 / 安全与维护”统一进入凭据保险库、操作中心、软件更新与诊断版本，底层参数和诊断详情默认折叠。

### 2.3.1 本地只读指标与转发流量历史

- `skein-daemon` 默认在 `127.0.0.1:9187` 启动 Prometheus 文本端点 `GET /metrics`；`--metrics-listen 127.0.0.1:<port>` 或 `SKEIN_DAEMON_METRICS_LISTEN` 可覆盖，`off`/`none` 禁用。监听地址必须是回环地址（非回环配置被拒绝）；端口占用时只记录 warning 并禁用指标监听，不影响 daemon 核心。实际地址写入 `skein health` / `system.health` 的 `metrics_listen`。端点只提供 `GET /metrics`，不提供业务 Web API。
- 指标覆盖 RPC 方法请求数/错误码/延迟直方图、幂等重放、IPC 连接、事件 seq/订阅者、运行中操作、转发连接/字节/数据报聚合与历史样本数；README 与 `docs/security-observability.md` 列出完整指标名。
- 内网穿透流量历史由 daemon 周期落库：`forward.traffic_sample_interval_s`（默认 10 秒）控制采样间隔，`forward.traffic_retention_max_rows`（默认 50000）与 `forward.traffic_retention_max_age_hours`（默认 168，0 关闭年龄清理）控制保留；`skein forward history [FORWARD_ID] [--since RFC3339] [--until RFC3339] [--limit N]`、GUI P2P 内网穿透页“高级 → 流量历史”或 `forward.traffic.history` RPC 查询。实时流量仍以 `forward.traffic` 事件与 `forward status` 为准。

### 2.4 用户级 systemd 服务（推荐桌面用户）

```bash
# 安装单元并立即启用
scripts/install-daemon.sh install --mode user --binary /usr/bin/skein-daemon

# 可选：登录前/注销后保持用户服务
loginctl enable-linger "$USER"

# 状态/禁用
systemctl --user status skein-daemon
scripts/install-daemon.sh status --mode user
scripts/install-daemon.sh uninstall --mode user
```

用户级服务不提升权限；它适合 SSH 管理、会话、SFTP、P2P 内网穿透与 CLI/AI 控制。若需要创建 TUN 虚拟网卡，使用系统服务或为 `skein-daemon` 配置受控的 `CAP_NET_ADMIN`。

### 2.5 系统级 systemd 服务（可选）

系统服务以专用 `skein` 用户运行，数据目录为 `/var/lib/skein`，需要 root 创建用户：

```bash
sudo useradd --system --home /var/lib/skein --shell /usr/sbin/nologin skein
sudo install -d -o skein -g skein -m 0750 /var/lib/skein
sudo scripts/install-daemon.sh install --mode system --binary /usr/bin/skein-daemon
```

系统服务启用 `AmbientCapabilities=CAP_NET_ADMIN`、`ProtectSystem=strict`、`ProtectHome=true`、`ReadWritePaths=/var/lib/skein`，适合常驻主机/无桌面场景。

> 注意：系统服务与桌面登录用户的数据目录不同。若使用系统服务，CLI/GUI 客户端也必须指向同一数据目录/端点（例如设置 `SKEIN_DATA_DIR=/var/lib/skein`）并具备访问权限；普通单用户桌面应优先使用用户级服务或 GUI 直接启动。

### 2.6 便携压缩包

```bash
tar -xzf skein-0.1.0-linux-x86_64.tar.gz
sudo install -m 0755 skein-0.1.0-linux-x86_64/bin/* /usr/local/bin/
sudo install -m 0644 skein-0.1.0-linux-x86_64/share/applications/dev.skein.ssh-manager.desktop \
  /usr/share/applications/
sudo install -m 0644 skein-0.1.0-linux-x86_64/share/icons/hicolor/128x128/apps/dev.skein.ssh-manager.png \
  /usr/share/icons/hicolor/128x128/apps/
scripts/install-daemon.sh install --mode user --binary /usr/local/bin/skein-daemon
```

`scripts/install-daemon.sh` 支持 `--unit-dir DIR`、`--dry-run`、`--no-start`，便于审核或离线部署；重复执行安装是幂等的。

### 2.7 开机自启（GUI）

GUI 设置页的 **桌面生命周期** 卡片或托盘菜单可切换“登录时自动启动 Skein”。Linux 写入：

```text
$XDG_CONFIG_HOME/autostart/skein.desktop（默认 ~/.config/autostart/skein.desktop）
```

启动参数带 `--minimized`，登录后在系统托盘启动而不弹出主窗口。该开关只管理 GUI 自启；daemon 的开机启动由 systemd 服务决定（二者可独立使用）。

## 3. Windows

### 3.1 安装包

发布流水线产出 NSIS（`.exe`）与 MSI（`.msi`）安装包，以及便携 `.zip`：

- NSIS/MSI 配置位于 `crates/skein-gui/tauri.conf.json` 与 `scripts/package-windows.ps1`；
- WebView2 使用 `downloadBootstrapper` 引导（需要联网；本机已预装 WebView2 159.0.4402.78，安装器会跳过引导步骤，离线/无 WebView2 环境的引导安装未实机验证）；
- Tauri sidecar 会把 `skein-daemon.exe` 与 `skein.exe` 安装到应用目录；GUI 在应用同目录查找 daemon；
- Wintun：`scripts/fetch-wintun.ps1` 下载官方 Wintun 0.14.1、固定校验 ZIP 与 `wintun/bin/amd64/wintun.dll` 的 SHA-256，打包脚本把 `wintun.dll` 和许可证作为资源放在资源根目录（即安装后 `skein-gui.exe` 同目录），因此 `LoadLibraryW("wintun.dll")` 可直接加载；`deploy/windows/nsis-hooks.nsh` 也兼容复制 `resources\wintun.dll`。
- Linux 随包 sidecar：打包脚本默认调用 `scripts\stage-linux-sidecars.ps1`，经 WSL（默认 `kali`）构建 `x86_64-unknown-linux-musl` 的 `skein-agent`、`skein-server`、`skein-daemon` 与 `skein` 到 `crates\skein-gui\tauri-resources\linux\`（已 gitignore，不提交二进制）；安装包资源映射为 `linux/skein-agent`、`linux/skein-server`、`linux/skein-daemon`、`linux/skein`，便携 zip 也包含 `linux/` 目录。Windows GUI 一键部署 Linux SSH 主机时无需手填路径：daemon 会从显式路径/`SKEIN_AGENT_BIN`/`SKEIN_SERVER_BIN`、可执行文件同目录、`linux/`、`bin/`、`resources/` 与 `PATH` 自动定位并校验 ELF 文件头；缺失时明确报错，可在高级选项手动填写路径。「远程主机」连接 WSL 发行版时使用同目录 `linux/skein-daemon` 与 `linux/skein` 自动安装/更新到 `~/.local/bin`，并以 `--ipc tcp://127.0.0.1:<port>` 启动；GUI 退出不停止该进程，需手动“停止”。也可先单独运行 `scripts\stage-linux-sidecars.ps1`，或传入 `-AgentBinary`/`-ServerBinary`/`-DaemonBinary`/`-CliBinary` 使用预构建二进制；`-SkipLinuxSidecars` 可跳过该步骤。

```powershell
.\scripts\package-windows.ps1
# 离线/自备 Wintun：
.\scripts\package-windows.ps1 -WintunDll C:\path\to\wintun.dll
# 或明确跳过 Wintun（仅 SSH/SFTP/转发，无虚拟局域网 TUN）：
.\scripts\package-windows.ps1 -SkipWintun
# 仅重新打包已有 Linux sidecar（先运行 staging 脚本）：
.\scripts\package-windows.ps1 -SkipBuild
# 明确不携带 Linux sidecar（Windows 端一键部署 Linux 时改用手动路径）：
.\scripts\package-windows.ps1 -SkipLinuxSidecars
```

已在 Windows 10 x64 原生（非管理员 + 2026-12-27 管理员提权）验证：NSIS currentUser 安装/覆盖升级/卸载、便携 zip、安装后 GUI 启动/托盘/关闭到托盘/单实例/`--minimized`、HKCU 自启、Named Pipe 与令牌 ACL、本机 PTY shell（`portable-pty`/ConPTY，含默认 PowerShell 与显式 `cmd.exe`）；`skein-agent`/`skein-server`/daemon `--no-tun` 原生运行通过；2026-12-27 管理员验收通过 MSI `perMachine` 安装/卸载、WinSW 服务生命周期与真实 Wintun 单机网卡/IP/路由/MTU/metric/清理（28 PASS / 0 FAIL / 0 SKIP，见 `docs/operations/windows-acceptance.md` 第 15 节）。注意：MSI 的 Tauri WiX `RegistrySearch` 会读取 `HKCU\Software\Skein\Skein` 默认值，若曾安装旧 NSIS，MSI 可能沿用 `%LOCALAPPDATA%\Skein`；需要干净 perMachine 安装时应先移除该键，`scripts\verify-windows-admin.ps1` 会自动备份并在测试后恢复。Windows 真实 Wintun 跨机数据面/转发仍未实机验证；Authenticode 签名需配置证书。

### 3.2 启动与自启

1. 启动 Skein；若 daemon 未运行，在离线横幅点击 **启动守护进程**；
2. 设置页“桌面生命周期”或托盘菜单可切换“登录时自动启动 Skein”；
3. Windows 自启写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Skein`，值为 `"<skein-gui.exe>" --minimized`。

本机终端：GUI 会话页的“打开会话”支持切换到“本机终端”，由 daemon 在运行它的 Windows 账户下启动本地 PTY shell（默认 `powershell.exe -NoLogo`，可指定 shell 与已存在工作目录），不经过 SSH、不读取主机凭据。以当前用户启动 daemon 时为本用户权限；若 daemon 由管理员或 `LocalSystem` 服务运行，本机终端会继承该高权限，请仅在明确需要时使用系统服务模式。

### 3.3 可选 Windows Service（WinSW）

单用户桌面推荐 GUI 自启/托盘；如需要无登录常驻服务，可用 WinSW 模板：

```powershell
$env:WINSW_EXE = "C:\tools\WinSW-x64.exe"  # 验证过哈希的 WinSW v2
.\scripts\install-daemon.ps1 -Action install `
  -SkeinDaemonPath "C:\Program Files\Skein\skein-daemon.exe" `
  -DataDir "C:\ProgramData\Skein\Daemon" `
  -LogDir "C:\ProgramData\Skein\Logs"
```

模板 `deploy/windows/skein-daemon-service.xml` 配置自动启动、失败重启、日志轮转和 `LocalSystem` 账户。服务数据目录与当前桌面用户默认数据目录不同；客户端需要显式设置同一 `SKEIN_DATA_DIR` 和端点，或优先使用用户级自启。

WinSW 模板与 `scripts\install-daemon.ps1 -DryRun` 的渲染/XML 校验已通过；2026-12-27 管理员验收已实际验证 `install/start/status/uninstall`，配置文件名修正为 `skein-daemon-service.xml`，服务、进程与 exe/xml 卸载后无残留；详见 `docs/operations/windows-acceptance.md` 第 15 节。需要复跑时，请以管理员身份运行 `.\scripts\verify-windows-admin.ps1`。

> `LocalSystem` 服务拥有高权限：若以该服务运行 daemon，GUI/CLI 本机终端也会以 `LocalSystem` 执行；同时服务数据目录/命名管道位于 `SYSTEM` 身份下，普通用户客户端需显式配置可访问的同一数据目录/端点或优先使用用户级启动。

### 3.4 卸载

通过“设置 → 应用”卸载 NSIS/MSI；卸载保留 `%APPDATA%\Skein\Skein\data` 与用户保险库。NSIS 静默卸载已在 Windows 实测（安装目录、注册表项与快捷方式清理，数据目录保留）；MSI 为 `perMachine`，2026-12-27 管理员验收已实际执行安装、卸载与残留检查，`C:\Program Files\Skein` 与机器级卸载项均清理且无残留。需要彻底清理时，在确认备份后删除该目录及 `C:\ProgramData\Skein\Daemon`。

## 4. macOS

### 4.1 打包产物

- `skein-<version>-macos-<arch>.dmg`：包含 `Skein.app` 与 `/Applications` 链接；
- `skein-<version>-macos-<arch>.pkg`：安装 `Skein.app`、`/usr/local/bin/{skein,skein-daemon,skein-agent,skein-server}` 与 `/Library/LaunchAgents/dev.skein.daemon.plist`；
- 构建与签名/公证模板：`scripts/package-macos.sh`、`scripts/sign-macos.sh`。

```bash
npm install -g @tauri-apps/cli@^2
APPLE_SIGNING_IDENTITY="Developer ID Application: ..." \
APPLE_INSTALLER_IDENTITY="Developer ID Installer: ..." \
APPLE_NOTARY_PROFILE="skein-notary" \
./scripts/package-macos.sh
```

未配置 Apple Developer ID 时脚本会生成未签名产物并明确给出 warning；设置 `REQUIRE_SIGNING=1` 可让缺失签名直接失败。

### 4.2 安装与启动

- 方式 A（DMG）：打开 DMG，将 `Skein` 拖入 Applications，启动 `Skein.app`；
- 方式 B（PKG）：`sudo installer -pkg skein-0.1.0-macos-arm64.pkg -target /`。PKG 安装 LaunchAgent，登录时自动启动本地 daemon（使用 `/usr/local/bin/skein-daemon`）；
- GUI 会优先连接已运行 daemon；未启动时可在离线横幅一键启动。

### 4.3 LaunchAgent 与自启

- daemon LaunchAgent：`deploy/launchd/dev.skein.daemon.plist`（`RunAtLoad`、异常退出重启、`ProcessType=Background`）；
- GUI 登录自启：设置页/托盘开关写入 `~/Library/LaunchAgents/dev.skein.ssh-manager.autostart.plist`，参数 `--minimized`，下次登录生效；
- 可用 `launchctl print gui/$(id -u)/dev.skein.daemon` 查看服务；在真实 macOS 上需完成 `codesign`/`notarytool` 验证。

### 4.4 卸载

```bash
launchctl bootout "gui/$(id -u)/dev.skein.daemon" 2>/dev/null || true
sudo rm -f /Library/LaunchAgents/dev.skein.daemon.plist
sudo rm -rf /Applications/Skein.app
sudo rm -f /usr/local/bin/{skein,skein-daemon,skein-agent,skein-server}
rm -rf "$HOME/Library/Application Support/dev.Skein.Skein"
```

删除数据目录前请先备份；OS Keychain 中的保险库主密钥不会随数据目录删除。

## 5. 数据目录

| 平台 | 默认数据目录（`AppPaths`） |
| --- | --- |
| Linux | `$XDG_DATA_HOME/skein` 或 `~/.local/share/skein` |
| macOS | `~/Library/Application Support/dev.Skein.Skein` |
| Windows | `%APPDATA%\Skein\Skein\data` |

可通过 `SKEIN_DATA_DIR` 或 `skein --data-dir <dir>`/`skein-daemon --data-dir <dir>` 覆盖。运行时环境变量以 `SKEIN_*` 为主；旧 `VELA_DATA_DIR`、`VELA_IPC_ENDPOINT`、`VELA_LOG`、`VELA_DAEMON_METRICS_LISTEN`、`VELA_DAEMON_BIN`、`VELA_VAULT_BACKEND`、`VELA_ENROLL_TOKEN` 仍作为 deprecated 回退读取（见 `docs/platform-compatibility.md`）。数据目录包含：

- `skein.db`（SQLite WAL，配置/操作/事件/审计/SSH 会话检查点；本机 PTY 会话为临时会话，不写检查点）
- `vault/`（信封加密的凭据与 0600 后备主密钥；若使用 OS Keychain 则主密钥在系统钥匙串）
- `network/`（节点私钥/证书/CA/入网状态）
- `known_hosts`（Skein 管理的 TOFU 主机密钥）
- `run/ipc.token`、`run/daemon.sock`（Unix；Windows 为每数据目录派生的命名管道）

**从 Vela 升级的自动迁移**：首次以默认数据目录启动时，若新目录不存在或无 `skein.db`，且旧 Vela 默认目录（Linux `~/.local/share/vela`、macOS `~/Library/Application Support/dev.Vela.Vela`、Windows `%APPDATA%\Vela\Vela\data`）存在，会在进程间锁保护下复制迁移 `vela.db`（含 `-wal`/`-shm`）→ `skein.db`、`vault/` 与 `gui-window-state.json`；不复制 `daemon.lock` 与 `run/ipc.token`，旧目录原样保留作备份。显式传入 `--data-dir`、设置 `SKEIN_DATA_DIR` 或旧 `VELA_DATA_DIR` 时不会跨目录复制旧默认目录；但若所指目录内只有 `vela.db` 而无 `skein.db`，会在该目录内就地迁移 `vela.db`（含 `-wal`/`-shm`）→ `skein.db` 并保留旧文件备份（不覆盖已有 `skein.db`，锁保护、幂等）。

## 6. 升级

1. 先备份：`python3 scripts/backup-data.py backup --data-dir <dir> --output <file>.tar.gz`；
2. 停止 daemon（`systemctl --user stop skein-daemon` 或托盘退出/系统服务停止；从 Vela 升级时先停止旧的 `vela-daemon`/`VelaDaemon` 服务）；
3. 安装新包（deb/MSI/NSIS/dmg/pkg 或替换二进制）；
4. 启动 daemon；daemon 会执行校验和迁移（当前 schema v9），并按上一节规则完成默认数据目录的跨目录迁移，或显式数据目录内 `vela.db`→`skein.db` 的就地迁移。若数据库 schema 高于二进制支持版本，启动会拒绝并报告，避免静默降级；
5. 验证 `skein --json health`、`skein --json version` 与事件序号。

安装包升级不会自动迁移 OS Keychain 主密钥或外部服务器；若从 Vela 升级，`skein-daemon` 在找不到新 Keychain 服务名 `dev.skein.Skein` 时会回退读取旧 `dev.vela.Vela` 条目并回写新服务名。跨机迁移请按 `docs/backup-restore.md` 处理。

## 7. 验证记录

本机已验证项、产物哈希与未验证项见 `docs/operations/m6-acceptance.md`、`docs/platform-compatibility.md` 与 `docs/operations/windows-acceptance.md`：Windows 已完成非管理员范围与 2026-12-27 管理员提权范围的构建/测试（2026-12-27 基线 201 项可运行 Rust 测试 + 16 个文件 / 53 项前端测试；2026-12-30 顶部导航与默认本机 shell 调整后当前前端 34 个文件 / 135 项；批次 2/3/4 与本次布局调整仅自动化验证，尚未重新打包与实机点击复验）、SFTP 目录列表契约/前端目录浏览、目标侧代理引擎与服务绑定契约、NSIS 安装/覆盖升级/卸载、便携 zip、GUI 生命周期、Named Pipe/令牌 ACL、本机 PTY 与 `--no-tun` agent/server/daemon 实测，以及管理员验收的单机 Wintun 网卡/IP/路由/清理、WinSW 服务生命周期与 MSI `perMachine` 安装/卸载（28 PASS / 0 FAIL / 0 SKIP）；WSL Kali（root）补充跑通真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理；Windows 真实 Wintun 跨机数据面/转发、Windows Authenticode 签名、macOS 原生安装/utun/签名公证仍未验证。不要把 CI 配置或脚本模板当作实机验证结果。
