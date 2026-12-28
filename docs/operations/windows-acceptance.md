# Windows 实机验收记录（2026-12-25，2026-12-27 管理员验收回填）

> 2026-12-29 起更名为 Skein；本文件保留当时 Vela 名称下的历史验收原文与结论。

本记录对应 Windows 10 实机上的构建环境补齐、基线验证、安装包产出与安装/生命周期验收。所有“已验证”项均在本机实际执行；2026-12-25 首轮因非管理员（Medium 完整性）未能执行的三项管理员验收，已于 2026-12-27 通过 UAC 提权完成并回填（见第 15 节），仍未实机的项继续明确列在阻塞项中，不写作已验证。

## 1. 环境

| 项目 | 实际值 |
| --- | --- |
| 操作系统 | Windows 10 专业版 10.0.19045 x64 |
| 会话权限 | `DESKTOP-I9VKNL5\liuws`，Administrators 组 deny-only，Medium 完整性（非管理员） |
| Rust | `rustc 1.100.1` / `cargo 1.100.1`，`stable-x86_64-pc-windows-msvc`（含 rustfmt、clippy） |
| MSVC | Visual Studio Build Tools 17.14 / MSVC 14.44.35207，安装于 `D:\VS2022` |
| Windows SDK | 10.0.22621.0，安装于 `C:\Program Files (x86)\Windows Kits\10` |
| Node / npm | Node.js 26.12.1 / npm 11.20.0 |
| Tauri CLI | `@tauri-apps/cli` 2.13.1 |
| WebView2 Runtime | 159.0.4402.78（HKLM WOW6432Node EdgeUpdate） |
| Wintun | 0.14.1；官方 ZIP SHA-256 `07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51`，`wintun/bin/amd64/wintun.dll` SHA-256 `e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce`，Authenticode 签名有效（WireGuard LLC） |

## 2. 构建环境补齐

- Rust 通过 `RUSTUP_DIST_SERVER=https://mirrors.ustc.edu.cn/rust-static` 安装到用户目录（官方源下载过慢）。
- VS Build Tools 通过 `vs_BuildTools.exe --layout` 下载 `Microsoft.VisualStudio.Component.VC.Tools.x86.x64` 与 `Microsoft.VisualStudio.Component.Windows11SDK.22621` 到 `D:\vs-layout`，再从布局离线安装到 `D:\VS2022`。
- Tauri 打包工具提前下载并按官方固定哈希校验后放入 `%LOCALAPPDATA%\tauri`：
  - NSIS 3.13：`NSIS.exe` SHA-1 `6D45D4E8CCF18FE1FDAC9164058F356102A2ECF2`；
  - `nsis_tauri_utils` 0.6.1：三个架构 DLL SHA-256 与 `tauri-bundler 2.11.1` 固定值一致；
  - WiX 3.14.1：`wix314-binaries.zip` SHA-256 `6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31`；
  - WebView2 引导器：`MicrosoftEdgeWebview2Setup.exe`（Microsoft 签名有效）。
- 该最小 VS 布局未注册 `Microsoft.VisualStudio.Component.VC.Redist.14.Latest`，但 `D:\VS2022\VC\Redist\MSVC` 已存在；`package-windows.ps1` 增加了基于 `vswhere` 的 `VCTOOLS_REDIST_DIR` 回退，使本机 `.\scripts\package-windows.ps1` 可直接完成 NSIS/MSI 打包。

## 3. 基线验证

以下命令均在 `C:\Users\liuws\Desktop\DSH\vela-task-1`、导入 `vcvars64.bat` 环境后执行：

```powershell
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm ci --prefix crates\vela-gui\frontend
npm test --prefix crates\vela-gui\frontend
npm run typecheck --prefix crates\vela-gui\frontend
npm run build --prefix crates\vela-gui\frontend
```

结果：

- `cargo fmt --all -- --check`：通过；
- `cargo test --workspace`：通过。Windows 下 `cfg(target_os = "linux")` 的真实 `sshd`、TUN/netns 集成测试为空，其余可运行测试共 **140 项**通过（在原有 131 项基础上新增 `vela-types` 会话契约 3 项、`vela-daemon` 本机上下文校验 3 项与 `vela-cli` 本机 PTY 端到端 3 项）；
- `cargo clippy --workspace --all-targets -- -D warnings`：通过；
- 前端：`npm ci` 通过；Vitest **11 个文件 / 32 项测试**通过（新增本机会话目标 2 项、浅色终端调色板 2 项、主题 token 对比度 2 项）；`typecheck` 与 `build`（Vite 8）通过（仅保留既有 >500 kB chunk 警告）。

## 4. 打包产物

执行 `.\scripts\package-windows.ps1`（PowerShell 7 中导入 `vcvars64` 环境）退出码 0，`dist\windows\` 产出：

| 产物 | 大小（约） | 说明 |
| --- | --- | --- |
| `Vela_0.1.0_x64-setup.exe` | 7.11 MiB | Tauri NSIS，`installMode=currentUser` |
| `Vela_0.1.0_x64_en-US.msi` | 10.16 MiB | Tauri WiX MSI，`InstallScope=perMachine` |
| `Vela_0.1.0_x64_zh-CN.msi` | 10.15 MiB | 同上，中文语言包 |
| `vela-0.1.0-windows-x64.zip` | 16.20 MiB | 便携版：5 个 exe、`wintun.dll`、许可证、脚本、deploy 模板与 docs（含本轮更新后的 `docs/operations/windows-acceptance.md`） |
| `SHA256SUMS.txt` | — | 四个产物的 SHA-256，全部校验通过 |

`VELA_WINDOWS_CERT_THUMBPRINT` 未配置，脚本按预期警告并跳过 Authenticode 签名，因此本次产物未签名。

## 5. NSIS 安装、生命周期与卸载

> 环境备注：本任务工作区目录带有沙箱 ACL `Everyone: Deny DeleteSubdirectoriesAndFiles`。NSIS 安装器若直接从该工作区路径运行会返回 exit=2（即使最小 NSIS 探针也一样）；将同一安装器复制到普通目录（如 `D:\vela-install-test\`）后安装/卸载正常。这是工作区沙箱限制，不是安装包缺陷。以下验收均从 `D:\vela-install-test\` 执行。

- **安装**：`Vela_0.1.0_x64-setup.exe /S` 退出码 0（currentUser）。安装至 `%LOCALAPPDATA%\Vela`，包含 `vela-gui.exe`、`vela-daemon.exe`、`vela.exe`、`wintun.dll`、`wintun-LICENSE.txt`、`uninstall.exe`；创建开始菜单 `Vela.lnk`、桌面 `Vela.lnk` 与 `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Vela`（DisplayVersion `0.1.0`）。
- **GUI 启动与渲染**：启动安装后的 `vela-gui.exe`（开启 WebView2 远程调试），出现可见窗口 `Vela SSH Manager`；页面加载 `http://tauri.localhost/`，离线态显示数据目录 `%APPDATA%\Vela\Vela\data`、端点 `\\.\pipe\vela-972f278160d5a50a` 与“启动守护进程”按钮。
- **GUI 启动 daemon 与连接**：通过页面真实按钮点击“启动守护进程”，`vela-daemon.exe` 以安装目录路径启动；随后安装后的 `vela.exe --json health` 返回 `status=ok`、`schema_version=7`、53 项 capabilities，GUI 显示 daemon 在线、PID、`IPC 1–1`、活动 IPC 连接 2、凭据后端 `os_keychain` 可用。
- **托盘与关闭到托盘**：枚举 GUI 进程窗口可见主窗口 `Tauri Window`（可见）与 `tray_icon_app`（隐藏，Tauri 托盘注册窗口）。向主窗口发送 `WM_CLOSE` 后主窗口变为隐藏，GUI 进程与 daemon 继续存活，托盘窗口仍在。
- **单实例激活**：关闭到托盘后启动第二实例，第二实例 exit=0，仅保留一个 `vela-gui` 进程；主窗口重新可见，`gui.activate` 更新为 `activate:<pid>:<nanos>`。
- **`--minimized`**：以 `vela-gui.exe --minimized` 启动时主窗口与托盘窗口均隐藏，GUI 与 daemon 存活；再启动第二实例后退出码 0，主窗口被激活显示。
- **开机自启**：GUI 命令 `autostart_set(enabled=true)` 写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Vela`，值为 `"C:\Users\liuws\AppData\Local\Vela\vela-gui.exe" --minimized`；`autostart_set(enabled=false)` 删除该值。
- **命名管道 DACL**：对运行中 daemon 的管道 `\\.\pipe\vela-972f278160d5a50a` 用 `CreateFileW` + `GetSecurityInfo(SE_KERNEL_OBJECT)` 查询，SDDL 为 `D:(A;;0x12019f;;;S-1-5-21-2482107046-953068915-3310415373-1001)`：仅当前用户 SID 有一条允许 ACE，无其他主体；`create_pipe_server` 同时启用 `PIPE_REJECT_REMOTE_CLIENTS`（`vela-ipc` 单测覆盖）。
- **令牌文件 ACL**：`%APPDATA%\Vela\Vela\data\run\ipc.token` 的 `AreAccessRulesProtected=True`，仅一条非继承 ACE：`DESKTOP-I9VKNL5\liuws FullControl`。
- **覆盖升级/重装**：在旧安装上通过 CLI 创建主机 `upgrade-probe`，停止旧 daemon 后运行新安装器 `/S`，退出码 0；安装后的 daemon 与 GUI 仍显示 `upgrade-probe`（主机数 1）、Schema v7（该次验收时的版本；当前已迁移至 v9）、事件游标 1，`%APPDATA%\Vela\Vela\data\vela.db` 保留。
- **卸载**：`%LOCALAPPDATA%\Vela\uninstall.exe /S` 退出码 0；安装目录、卸载注册表项、开始菜单与桌面快捷方式均移除；`%APPDATA%\Vela\Vela\data` 保留（含 `vela.db`、`run/ipc.token`、`gui-window-state.json` 等）。

## 6. MSI 与便携包

- **MSI 载荷验证**：`msiexec /a Vela_0.1.0_x64_en-US.msi /qn TARGETDIR=...` 退出码 0，解出 `PFiles\Vela\{vela-gui.exe, vela-daemon.exe, vela.exe, wintun.dll, wintun-LICENSE.txt}`。
- **MSI 实际安装（2026-12-27 管理员实测通过）**：MSI 配置为 `InstallScope="perMachine"`。首轮非管理员执行 `msiexec /i ... /qn` 返回 1603；但管理员验收发现 Tauri WiX 模板的 `RegistrySearch` 会读取 `HKCU\Software\Vela\Vela` 默认值，若机器上曾安装过 NSIS（留下 `=%LOCALAPPDATA%\Vela`），MSI 即使 `ALLUSERS=1` 也会沿用该值安装到用户目录。验收脚本现于测试前备份并临时移除该 HKCU 键、测试后恢复；隔离后实测安装到 `C:\Program Files\Vela`，HKLM 卸载项为 `Vela@0.1.0@C:\Program Files\Vela\`，载荷齐全，卸载后目录与卸载项无残留，原 HKCU 默认值已恢复。详见第 15 节。
- **管理员一键验收**：已于 2026-12-27 01:02–01:04 以管理员身份运行 `scripts\verify-windows-admin.ps1` 并通过（28 PASS / 0 FAIL / 0 SKIP，临时目录自动清理），详见第 15 节。
- **便携 zip**：解压到 `D:\vela-portable-test`，`vela-daemon.exe` 启动后 `vela.exe --json health` 返回 `ok`/`0.1.0`；包含完整 5 个 exe、`wintun.dll`、许可证、脚本、deploy 模板与 docs。

## 7. Wintun 与命名管道/服务边界

- **Wintun 运行时实际结果**：非管理员下对便携 daemon 执行未带 `--no-tun` 的 `vela network connect`，操作在 Wintun 创建阶段失败（`WintunCreateAdapter` 返回 `GetLastError=5`，需要管理员权限）；daemon 保持健康，`network status` 为 `disconnected`、`virtual_interface.present=false`，系统无残留 Vela 网卡/IP/路由。直接以 `wintun.dll` P/Invoke 调用 `WintunCreateAdapter` 同样返回 error 5。
- **已修复的 Wintun 路由检查缺陷**：Windows PowerShell 5.1 中 `Get-NetRoute -DestinationPrefix <cidr>` 在无匹配路由时抛 `CimJobException`，即使 `-ErrorAction SilentlyContinue` 也会令 `powershell.exe` 退出码为 1 且 stderr 为空，导致连接在创建网卡前就失败。已改为枚举 IPv4 路由后过滤目标网段、显式 `exit 0`，并在子进程移除继承的 `PSModulePath`；新增 `tun::windows::tests::route_conflict_check_succeeds_when_no_route_exists` 在 Windows 通过。
- **管理员实测（2026-12-27 通过）**：提权会话中通过本地协调服务器 + 便携 daemon 建立网络；`Vela` 适配器（`Vela Tunnel`，Up）、`10.233.0.1/32` 虚拟 IP、`10.233.0.0/24` 路由（metric 5300）、IP 接口 MTU 1380 与 metric 5300 均生效；默认路由前后不变；`network disconnect` 后适配器/IP/路由全部清理，停止 daemon 后全局无残留。Win10 19045 的 `Set-NetAdapter` 无 `-MtuSize` 参数，已改用 `Set-NetIPInterface -AddressFamily IPv4 -NlMtuBytes <mtu>`；PowerShell 输出统一 UTF-8 并对非 UTF-8 输出做 UTF-16LE/GBK 兜底解码，修复中文错误信息乱码。验收脚本以 `Get-NetIPInterface.NlMtu` 校验 MTU（`Get-NetAdapter.MtuSize` 在 Wintun 适配器上显示 65535，不代表 IP 接口 MTU）。详见第 15 节。
- **管理员一键验收**：`scripts\verify-windows-admin.ps1` 的 Wintun 部分已于 2026-12-27 通过，详见第 15 节。
- **仍未实机验证**：Windows 上真实**跨机** Wintun 数据面/转发与目标节点侧 `loopback_proxy` 跨机路径（本次只验证了单机适配器/IP/路由/清理与本地协调连接）。

## 8. `vela-agent` / `vela-server` / daemon 在 Windows 上的运行

使用 Windows 原生 release 二进制在本机 `127.0.0.1` 完成：

- `vela-server init --network-id net_00000000000000000000000000000001 --cidr 10.88.0.0/24 --listen 127.0.0.1:17443 --relay-listen 127.0.0.1:17444 --admin-listen 127.0.0.1:17445 --health-listen 127.0.0.1:18080 --metrics-listen 127.0.0.1:19100` 退出码 0，生成 CA/服务器/管理员证书、票据密钥、配置与 SQLite；
- `vela-server run --config ...` 启动成功；`/livez`=`ok`、`/readyz`=`ready`、`/status` `ready=true`、`/metrics` 可读，`vela-server token create` 成功；
- `vela-agent run --no-tun --ca-file server\ca.crt --token-file ...` 在 Windows 入网成功，`node_a90f58decffdfd85946d9b9110e2627a` 获得 VIP `10.88.0.1`，服务器 `node list`/`vip list` 与 `/status`（`online_nodes=1`）一致；
- daemon 使用第二个令牌执行 `vela network connect --no-tun ...` 成功，`win-daemon`（`node_89297445e3bb98a81e164aa2cb487927`）获得 VIP `10.88.0.2`；`vela network status` 显示 `online_nodes=2`、对端 `win-agent` 路径 `direct/quic`、RTT 约 1.57 ms，`vela vip list` 列出两个节点；
- `vela network disconnect` 后 `runtime=disconnected`、`peers=[]`、`online_nodes=0`。

上述为 `--no-tun` 模式下的真实 Windows 运行时验证；真实 Wintun 单机网卡/IP/路由/清理已于 2026-12-27 通过管理员验收（见第 15 节），跨机虚拟局域网数据面仍待 Windows 实机验证。

## 9. WinSW 服务模板

- `deploy/windows/vela-daemon-service.xml` 配置 `VelaDaemon`、`LocalSystem`、`Automatic`、失败重启、按大小轮转日志与 10 秒停止超时；
- `scripts/install-daemon.ps1 -Action install -DryRun` 完成占位符替换，生成的 XML 可被解析且无 `@@...@@` 残留，字符路径与日志目录正确；
- `scripts/install-daemon.ps1 -Action status` 调用 `sc.exe query VelaDaemon`，未安装服务时返回服务不存在；
- **管理员实测（2026-12-27 通过）**：WinSW v2.15.0 NET462（自动下载并校验 SHA-256）实际执行 `install` → 生成 `vela-daemon-service.xml` → 服务 `Running`、daemon 进程/`vela.db`/`run/ipc.token` 就绪 → `status` 返回 `Started`（exit 0）→ `uninstall` 移除服务、进程、`vela-daemon-service.exe` 与 `vela-daemon-service.xml`，无残留。修复了脚本写入 `vela-daemon-service.exe.xml` 导致 WinSW 找不到配置（exit -1）的问题：现改用 `[System.IO.Path]::ChangeExtension($ServiceExe, ".xml")`，卸载时一并删除 exe/xml 并做重试与残留校验。详见第 15 节。
- **管理员一键验收**：`scripts\verify-windows-admin.ps1` 的 WinSW 部分已于 2026-12-27 通过，详见第 15 节。

## 10. 本次验收发现并修复的问题

| 问题 | 修复 |
| --- | --- |
| `scripts/fetch-wintun.ps1` 固定哈希与官方 0.14.1 不符，且包内路径误写为 `amd64\wintun.dll` | 更新为官网 ZIP SHA-256、DLL SHA-256 与 `wintun\bin\amd64\wintun.dll`、`wintun\LICENSE.txt`（并同步文档） |
| `package-windows.ps1` 将 `nsis,msi` 作为 PowerShell 数组传给 Tauri，Tauri 收到 `"nsis msi"` | 改为单字符串 `"nsis,msi"`；override 跳过重复的 `beforeBuildCommand`；增加 `VCTOOLS_REDIST_DIR` 自动回退 |
| 从 PowerShell 7 调用 Windows PowerShell 5.1 时 `PSModulePath` 丢失 `Get-FileHash` | 打包脚本改为在 PowerShell 7 导入 `vcvars64` 后直接运行；Wintun PowerShell 子进程移除继承的 `PSModulePath` |
| Windows `fs2::try_lock_exclusive` 争用返回 `ERROR_LOCK_VIOLATION(33)`（`Uncategorized`），GUI 单实例只匹配 `WouldBlock`，第二实例误入 Tauri 初始化并崩溃 | 改为与 `fs2::lock_contended_error()` 比较，并新增真实双句柄锁竞争单测 |
| Wintun 路由冲突检查对无匹配路由抛 `CimJobException`，导致干净的 Windows 上 Wintun 连接在创建网卡前失败 | 改为枚举 IPv4 路由后过滤，显式 `exit 0`，新增 Windows 单测 |
| `vela-cli` 秘密扫描在 Windows 上读取被 daemon 独占的 `daemon.lock` 触发 os error 33 | 测试辅助跳过运行时锁文件（`daemon.lock`/`node.lock`/`gui.lock`），保留数据文件扫描 |
| `vela-ipc` 显式端点测试在 Windows 上仍断言 Unix `Path` | 测试按平台分别断言 `NamedPipe`/`Path` |
| Windows 专属 clippy：`WindowsTun::read_packet` `never_loop`、`GENERIC_READ|GENERIC_WRITE as u32` 冗余强转、`daemon_control.rs` 未使用路径/辅助函数 | 移除无意义循环与强转；按平台限定未使用辅助函数 |

## 11. 仍未验证/阻塞项

1. **管理员三项已于 2026-12-27 实测通过**：真实 Wintun 单机网卡/IP/路由/MTU/metric/清理、WinSW 服务生命周期、MSI `perMachine` 安装/卸载均由管理员提权运行 `scripts\verify-windows-admin.ps1` 通过（28 PASS / 0 FAIL / 0 SKIP，见第 15 节）。仍待验证：Windows 上真实**跨机** Wintun 数据面/转发与目标节点侧 `loopback_proxy` 跨机路径。
2. **需签名证书**：Authenticode 签名与发布流水线真实签名产物（当前为未签名构建）。
3. **未实现/未验证的跨平台项**：远程 Windows SSH 节点部署（目前仅安装命令模板）；macOS 原生 GUI/安装/utun/签名公证；Docker/K8s 实际拉起、真实 OTLP 后端、`cargo audit` 真实扫描、长时间稳定性。
4. **功能缺口（交接文档 B）**：远端 SFTP 目录浏览与目标节点侧 `127.0.0.1` 服务代理已在后续分支补齐（Windows 上 `sftp.list` 契约/前端导航、Agent TCP/UDP 回环代理引擎、`target_binding` 持久化与 CLI/GUI 契约测试通过；WSL Kali Linux（root）已补充实测真实 OpenSSH SFTP 目录列表与真实 TUN/netns 双节点 loopback 代理；Windows 真实 Wintun 跨机代理路径仍未实机验证）。其余仍待补齐：凭据/DEK 自动轮换与跨机迁移、Redis/etcd 共享状态适配器、CA 自动双信任切换、自动更新下载/安装 UI、真实对称 NAT 探测/物理网卡迁移、转发历史流量持久化与 daemon Prometheus `/metrics`、屏幕阅读器可访问性验收。本机 PTY shell（`portable-pty`）已补齐并在 Windows 原生实测，见第 13 节。

## 12. 管理员提权验收脚本（`scripts\verify-windows-admin.ps1`）

脚本位于 `scripts\verify-windows-admin.ps1`，用于在真实提权会话中一次完成三类管理员验收（Wintun 实网卡、MSI `perMachine`、WinSW 服务），并把逐项结果、残留检查与命令输出写入日志。**2026-12-27 已在管理员提权会话中实际执行并通过：`SUMMARY: overall=PASS pass=28 fail=0 skip=0`，日志写入 `dist\windows\windows-admin-verification.log`，临时目录自动清理（详见第 15 节）。**

### 运行方式

在仓库根目录以管理员身份打开 PowerShell（Windows PowerShell 5.1 或 PowerShell 7 均可）：

```powershell
Set-Location <仓库根目录>
.\scripts\verify-windows-admin.ps1
```

可选参数：

- `-DistDir <DIR>`：安装包目录，默认 `dist\windows`；
- `-WinswPath <EXE>`：自带已校验的 WinSW v2；未提供时脚本自动下载官方 WinSW v2.15.0 `WinSW.NET462.exe` 并校验固定 SHA-256（`ebe20e08107b2bb0b27125d22aee432018b1a55f33fb2f4d9acc678328d0515b`），要求 .NET Framework 4.6.2+；
- `-LogPath <FILE>`：日志路径，默认 `dist\windows\windows-admin-verification.log`；
- `-SkipWintun` / `-SkipMsi` / `-SkipWinsw`：跳过对应项（结果记为 `SKIP`，整体为 `INCOMPLETE`）；
- `-KeepTemp`：通过时也保留临时目录 `C:\ProgramData\VelaAdminVerify\<timestamp>`（失败时自动保留用于排查）。

### 覆盖项

1. **管理员检查**：`IsAdmin=False` 时写入 `FAIL` 日志后立即以退出码 2 退出，不创建临时目录、不触碰网卡/MSI/服务。该保护路径已在当前非管理员会话中用 PowerShell 7 与 Windows PowerShell 5.1 实际验证。
2. **Wintun 实网卡**：解压便携 zip → 启动本地 `vela-server`（`10.233.0.0/24`、MTU 1380、metric 5300）与便携 daemon → `vela network connect` → 检查 `Vela` 适配器、`10.233.0.*` 地址、`10.233.0.0/24` 路由、IP 接口 `NlMtu`（`Set-NetIPInterface -NlMtuBytes`）与 metric、默认路由不变（前后快照对比）→ `network disconnect` → 检查适配器/IP/路由无残留；停止 daemon 后再做全局残留检查。
3. **MSI `perMachine`**：先备份并临时移除可能被 Tauri WiX `RegistrySearch` 读取的 `HKCU\Software\Vela\Vela` 默认值，再对 `Vela_*_x64_en-US.msi` 执行 `msiexec /i ... /qn /norestart`，检查 `C:\Program Files\Vela` 载荷文件与 HKLM 卸载注册表项；随后 `msiexec /x ... /qn /norestart`，检查安装目录与机器级卸载项清理，最后恢复并校验原 HKCU 默认值。
4. **WinSW 服务**：使用临时 `install/data/log` 目录调用 `scripts\install-daemon.ps1 -Action install`，检查 `vela-daemon-service.xml` 文件名、`VelaDaemon` 服务状态、`vela-daemon.exe` 进程、`vela.db` 与 `run/ipc.token`，并执行 `-Action status`；随后 `-Action uninstall` 并检查服务、进程、`vela-daemon-service.exe` 与 `.xml` 无残留。

### 输出与结论回填

- 日志默认写入 `dist\windows\windows-admin-verification.log`，每项输出 `RESULT <Item>: PASS|FAIL|SKIP <detail>`，末尾输出 `SUMMARY: overall=PASS|FAIL|INCOMPLETE` 与逐项表格；
- 进程退出码：`PASS` 为 0，`FAIL`/`INCOMPLETE` 为 1，非管理员保护为 2；
- 脚本只读取 `dist\windows` 下已有产物；运行前需先执行 `.\scripts\package-windows.ps1` 并确保系统没有同名 `Vela` 网卡/路由、`C:\Program Files\Vela`、机器级 Vela MSI 或 `VelaDaemon` 服务；
- **回填情况**：管理员实测结果已于第 15 节完整回填，包括首次 10 PASS / 4 FAIL 及各修复项、最终 28 PASS / 0 FAIL / 0 SKIP 的关键 `RESULT` 与残留复核。脚本还修复了 PowerShell 5.1 下 `reg.exe` 成功消息被误判、以及 LocalSystem 生成的仅 SYSTEM 可访问 `ipc.token` 导致临时目录清理不彻底的问题；临时目录删除失败会明确记 `TempCleanup FAIL`，不再假报已清理。

## 13. 本机 PTY shell 与浅色主题（本轮增补）

### 本机 PTY shell

`portable-pty 0.9.0` 本机 PTY 已在 Windows 原生实现并实测：

- 类型与契约：`SessionKind = ssh | local`，本机会话 `host_id` 为空、`shell` 为主机侧 shell、`credential_ref`/`host_key_fingerprint` 为空；`session.open` 支持 `kind=local`、`shell?`、`args?`、`cwd?`，不写 `sessions` 崩溃恢复检查点（本机会话为临时会话，不跨 daemon 重启恢复）；
- 默认 shell：Windows 为 `powershell.exe -NoLogo`；Unix 为 `$SHELL` 或 `/bin/sh`；显式 `shell` 时不再追加默认参数；`cwd` 必须为已存在目录；编码默认 `utf-8`，输入/输出继承统一流式编解码层；
- 生命周期：PTY 读取线程经有界输出队列喂给 daemon actor，复用 20ms/16KiB `session.output` ephemeral 事件、绝对 offset 环形缓冲、`session.status`/`session.resized` 持久事件、`session.send`/`session.read`/`session.resize`/`session.close`；自然退出进入 `closed`（`reason=shell_exit`），用户关闭 kill 子进程并移除会话；`exec --session` 与 `sftp --session` 对本地 shell 返回 `invalid_request`；
- ConPTY 适配：自动应答并剥离 `ESC[6n` 光标位置查询（回复 `ESC[1;1R`），使 CLI/无终端客户端也能正常启动本机 shell；
- 权限说明：本机 shell 由 daemon 以其 OS 账户权限直接执行，不经过 SSH、不读取主机凭据；仍受本地 IPC 认证保护。GUI 以当前用户启动 daemon 时为本用户权限；若 daemon 以管理员或 LocalSystem 服务运行，本机 shell 将继承该高权限，文档与 GUI 对话框均已明确提示；
- 实测结果：`cargo test -p vela-cli --test m2_local_pty` 在 Windows 原生 3 项全部通过，覆盖无主机环境显式 `cmd.exe /C echo ...`、幂等重放、审计（`details.kind=local`、`host_id` 为空、`shell` 记录）、`session.output`/`session.status`/`session.resized` 事件、交互输入与 `100x30` resize、默认 PowerShell、参数校验与 `exec/sftp` 拒绝；
- GUI：打开会话对话框支持“SSH 主机 / 本机终端”切换、可选 shell 与 cwd、权限提示，会话标签/信息栏/关闭确认显示 `local:<shell>`，不将本机会话伪装成 SSH 主机；
- 范围说明：Linux/macOS 共享 `portable-pty` Unix `openpty` 代码路径，本轮仅在 Windows 原生实测；macOS/Linux 原生运行待对应平台验证。

### 浅色主题配色

- `tokens.css` 浅色主题改为完整浅色方案：侧边栏、顶栏、卡片、边框、输入框、悬停与选中态全部使用浅色 token；深色主题保持原配色；
- 新增 `--sidebar-*`、`--brand-mark-*`、`--status-*`、`--accent-border*`、`--badge-*-border`、`--inline-*-border`、`--tab-shadow`/`--segment-shadow`/`--progress-shimmer` 等主题 token，`app.css` 中不再残留硬编码深色值（仅危险按钮白字保留）；
- `TerminalView` 浅色调色板抽为 `utils/terminalTheme.ts` 并调整为白底深字+协调强调色；深色终端配色不变；
- 自动化：Vitest 新增终端调色板 2 项与主题 token 对比度 2 项测试（浅色侧边栏亮度/对比度、浅色强调色/次级文字 ≥ 4.5:1、双主题 token 完整性），前端合计 **11 个文件 / 32 项测试**通过，`typecheck` 与 `build` 通过；Windows 原生 GUI 浅色窗口视觉截图未单独验收。

### GUI 交互与浅色主题重做（2026-12-28，未实机复验）

- Windows 下 `vela-gui` 调用的 `reg.exe`/`sc.exe` 统一经隐藏控制台 helper 设置 `CREATE_NO_WINDOW`，覆盖服务探测、启动服务、自启查询/写入/删除；更新安装器启动保留安装器自身窗口；daemon 直接拉起仍使用独立后台进程标志；
- `window_state.rs` 在最小化时跳过几何捕获，保留最小化前尺寸/位置；`apply()` 校验保存位置在任一显示器工作区内有足够可见区域，否则调用居中回退；`show_main_window()` 顺序改为 `unminimize()` → `show()` → `set_focus()`；
- 浅色主题重做为浅灰蓝画布（`#f4f6fa`）、白色圆角卡片与轻阴影、蓝色主强调（`#3f5fe0`）、深灰正文（`#1f2329`）/柔和次级灰（`#646a73`）、浅色 pill 徽标与浅色终端（`#f9fbff`），深色主题不变；
- 本轮自动化校验：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（207 项可运行测试通过；Linux 专属测试在 Windows 为空）与前端 `npm test`（16 个文件 / 55 项）、`npm run typecheck`、`npm run build` 全部通过；**未运行** `scripts\package-windows.ps1` / `scripts\verify-windows-admin.ps1`，也**未在打包后的 Windows GUI 上实机复验**托盘/任务栏点击、闪窗与浅色视觉；第 15 节 28 PASS / 0 FAIL 结论保持不变，不由此轮替代。

## 14. 后续功能增补（2026-12-26）

本分支补齐远端 SFTP 目录浏览与目标节点侧 `127.0.0.1` 服务代理；管理员三项验证状态在 2026-12-27 后续更新，见第 15 节：

- **SFTP 目录浏览**：新增 `sftp.list` 同步 RPC、核心规范化/排序/截断/超时、CLI `vela sftp ls`、FilesPage 远端目录浏览器；Windows 原生运行 `cargo test -p vela-cli --test m2_sftp_list`（1 项通过，覆盖 dry-run/上限/超时/本机会话拒绝/方法与能力/审计），前端 `npm test` 覆盖目录导航纯逻辑（13 文件 / 40 项通过）。
- **目标节点侧 `127.0.0.1` 代理**：Agent 显式 `service_proxies` 白名单、TCP/UDP VIP 监听转发与统计、`service-proxy` 能力、`service.target_binding`（schema v8；当前最新 schema v9）、Forward 快照/就绪检查、`service.proxy.state` 事件与 CLI/GUI 配置；Windows 原生运行 `cargo test -p vela-agent service_proxy`（真实 TCP/UDP 回环转发与清理通过）、`cargo test -p vela-store --test service_target_binding`、`cargo test -p vela-cli --test m4_service_proxy_contract`、`cargo test -p vela-agent --test cli` 与 `cargo test -p vela-daemon forward::tests` 均通过。
- **WSL Kali Linux（root）补充实测**：离线复用本地 Cargo 缓存运行 `m2_sftp` 目录列表用例（真实 OpenSSH，1 项通过）与 `m4_forward` 真实双节点 TUN/netns 用例（1 项通过，含目标服务仅监听 `127.0.0.1`、目标 Agent 在 VIP 端口代理、直连与仅中继路径转发、`service-proxy` 能力/`target_binding`/审计及无新增网卡/路由断言）。
- **状态更新（2026-12-27）**：Windows 真实 Wintun 单机网卡/IP/路由/清理、WinSW 服务生命周期、MSI `perMachine` 实际安装已由管理员验收通过（见第 15 节）；仍保持未验证：Windows 真实 Wintun 跨机 loopback 代理路径、Authenticode 签名等。

## 15. 管理员验收（2026-12-27，10 PASS / 4 FAIL → 28 PASS / 0 FAIL）

### 环境与产物

- 环境：Windows 10 专业版 10.0.19045 x64，UAC 提权（`IsAdmin=True`），Windows PowerShell 5.1；
  运行命令：`powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\verify-windows-admin.ps1`。
- 重新打包：修复后用 `.\scripts\package-windows.ps1` 重新产出 `dist\windows\` 下 NSIS、MSI（en-US/zh-CN）与便携 zip（2026-12-27 00:45–00:58，exit 0）；`SHA256SUMS.txt` 四项校验通过。便携 zip 与 MSI 提取的 `vela-daemon.exe` SHA-256 均为 `e06afda8947ac9e37b265a9387fa716b8d1ac7038addf39735a59c29fea923eb`，与 `target\release\vela-daemon.exe` 一致；便携 zip 内 `scripts\install-daemon.ps1` 已包含 `ChangeExtension($ServiceExe, ".xml")` 修复。未配置证书，产物未签名。
- 本轮基线：`cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo test --workspace` 通过（161 项）；`cargo test -p vela-network --lib` 15 项通过（含新增 4 项 Wintun 脚本/编码测试）；前端 `npm ci`、`npm test`（14 文件 / 45 项）、`npm run typecheck`、`npm run build` 通过。
- 构建环境备注：本任务的 Codex 工作区带沙箱 ACL，Cargo build script 子进程写系统 `%TEMP%` 会 `PermissionDenied`（使 `cl.exe` 加载 `c1.dll` 时报 D8050）；将 `TMP`/`TEMP` 指向工作区内 `target\tmp` 后全部构建与打包通过。这是工作区沙箱限制，不是产品或安装包问题。

### 首次管理员运行：10 PASS / 4 FAIL

2026-12-27 00:24 首次管理员运行结果为 `SUMMARY: overall=FAIL pass=10 fail=4 skip=0`（日志见主工作树 `C:\Users\liuws\Desktop\DSH\vela\dist\windows\windows-admin-verification.log` 与本次工作树归档副本 `dist\windows\windows-admin-verification-initial-10pass-4fail.log`；验收临时目录在最终通过后已全部清理）：

- PASS（10 项）：`AdministratorCheck`、`WintunServerInit`、`WintunServerStart`、`WintunResidualAfterStop`、`MsiInstall`、`MsiUninstall`、`MsiResidual`、`GlobalWintunResidual`、`GlobalMsiResidual`、`GlobalServiceResidual`。
- FAIL（4 项）与根因：
  1. `WintunConnect`：Win10 19045 的 `Set-NetAdapter` 无 `-MtuSize` 参数（`NamedParameterNotFound`）；同时 PowerShell 5.1 的中文错误输出为 GBK，`from_utf8_lossy` 解码成乱码。
  2. `MsiFiles` 与 `MsiRegistry`：MSI 已配置 `ALLUSERS=1` 且 `InstallScope=perMachine`，但 Tauri WiX 模板的 `RegistrySearch` 读到了旧 NSIS 留下的 `HKCU\Software\Vela\Vela` 默认值 `%LOCALAPPDATA%\Vela`，把 `INSTALLDIR` 覆盖为用户目录，文件与卸载项都不在 `C:\Program Files\Vela`。
  3. `WinSWException`：WinSW v2 要求配置文件与 exe 同名同目录（`vela-daemon-service.xml`），脚本写成 `vela-daemon-service.exe.xml`，WinSW 报找不到配置并退出 -1。

### 修复内容

1. **Wintun MTU 与输出编码**（`crates/vela-network/src/tun/windows.rs`）：
   - `configure_interface` 改用 `Set-NetIPInterface -InterfaceAlias '<name>' -AddressFamily IPv4 -NlMtuBytes <mtu>`；
   - PowerShell 脚本开头设置 `[Console]::OutputEncoding = UTF8` 与 `$OutputEncoding = UTF8`；Rust 侧对 stdout/stderr 先按 UTF-8 解码，失败时按 UTF-16LE BOM / GBK 兜底；权限错误识别补充中文“拒绝访问/管理员”；
   - 新增 4 项单测：Win10 的 `Set-NetIPInterface` 命令生成与旧命令排除、UTF-8 前导、UTF-8/GBK 兜底解码、实际 PowerShell 中文错误输出；
   - 验收脚本的 `WintunMtuMetric` 改读 `Get-NetIPInterface.NlMtu`（`Get-NetAdapter.MtuSize` 在 Wintun 适配器上返回 65535，不代表 IP 接口 MTU）。
2. **WinSW 配置文件名与卸载清理**（`scripts/install-daemon.ps1`）：
   - 使用 `$ServiceConfig = [System.IO.Path]::ChangeExtension($ServiceExe, ".xml")` 写/删 `vela-daemon-service.xml`；
   - `uninstall` 一并删除 `.exe` 与 `.xml`（重试并在仍残留时报错），`status` 透传退出码；
   - 验收脚本新增 `WinSWConfig`、`WinSWStatus` 检查，并把卸载后的 exe/xml 纳入 `WinSWResidual`。
3. **MSI perMachine 验收与 RegistrySearch 说明**（`scripts/verify-windows-admin.ps1`）：
   - 测试前用 `reg.exe export` 备份 `HKCU\Software\Vela\Vela` 并临时移除，测试后用 `reg.exe import` 恢复并校验默认值；在隔离状态下验证安装到 `C:\Program Files\Vela`、HKLM 卸载项 `Vela@0.1.0@C:\Program Files\Vela\`、卸载后目录/卸载项无残留；
   - **行为记录**：Tauri WiX MSI 会沿用已有 `HKCU\Software\Vela\Vela` 默认值；机器上存在旧 NSIS 安装时，MSI 可能安装到 `%LOCALAPPDATA%\Vela`，这是安装器模板的 RegistrySearch 行为，不是管理员权限或 ProductCode 问题。需要验证干净 perMachine 路径时应使用本脚本的注册表隔离流程（或先移除该 HKCU 键）。
4. **验收脚本健壮性**（重跑过程中发现并修复）：
   - Windows PowerShell 5.1 下 `reg.exe import` 的成功消息“操作成功完成。”经 `2>&1` 合并会被误判为终止性错误，导致第一次修复重跑停在 `GlobalException`（18 PASS / 1 FAIL）；改用 `Start-Process` 重定向到文件后读取退出码与输出，恢复逻辑放入 `try/catch` 不中断后续 WinSW 检查。
   - WinSW 以 `LocalSystem` 运行时生成的 `run\ipc.token` 为仅 SYSTEM 可访问的保护 ACL，PowerShell `Remove-Item` 会留下该文件（第二次修复重跑 28 PASS / 1 FAIL `TempCleanup`）；清理改为 .NET `File.Delete`/`Directory.Delete` 枚举删除，并在删除后校验目录不存在；失败时明确记 `TempCleanup FAIL`，不再假报清理成功。

### 最终重跑：28 PASS / 0 FAIL / 0 SKIP

2026-12-27 01:02:55 以管理员身份运行 `.\scripts\verify-windows-admin.ps1`（日志 `dist\windows\windows-admin-verification.log`，临时目录 `C:\ProgramData\VelaAdminVerify\20261227-010257`），退出码 0：

- Wintun：
  - `RESULT WintunConnect: PASS runtime=connected`
  - `RESULT WintunAdapter: PASS name=Vela desc=Vela Tunnel status=Up`
  - `RESULT WintunAddress: PASS ips=10.233.0.1/32`
  - `RESULT WintunRoute: PASS prefix=10.233.0.0/24 if=Vela metric=5300`
  - `RESULT WintunMtuMetric: PASS mtu=1380 adapterMtu=65535 ifaceMetric=5300 routeMetric=5300`
  - `RESULT WintunDefaultRoute: PASS before=[以太网|192.168.1.1|0] during=[以太网|192.168.1.1|0]`
  - `RESULT WintunDisconnect: PASS exit=0`
  - `RESULT WintunCleanup: PASS adapterLeft=False ipLeft=False routeLeft=False`
  - `RESULT WintunDefaultRouteAfterCleanup: PASS`、`RESULT WintunResidualAfterStop: PASS adapter=False ip=False route=False`
- MSI：
  - `backed up and temporarily removed HKCU:\Software\Vela\Vela (default=C:\Users\liuws\AppData\Local\Vela)`
  - `RESULT MsiInstall: PASS exit=0`、`RESULT MsiFiles: PASS all payload files present under C:\Program Files\Vela`、`RESULT MsiRegistry: PASS entries=Vela@0.1.0@C:\Program Files\Vela\`
  - `RESULT MsiUninstall: PASS exit=0`、`RESULT MsiResidual: PASS installDirExists=False machineUninstallEntries=False`
  - `restored HKCU:\Software\Vela\Vela (default=C:\Users\liuws\AppData\Local\Vela)`
- WinSW：
  - `downloaded and verified WinSW v2.15.0 NET462`（固定 SHA-256 `ebe20e08107b2bb0b27125d22aee432018b1a55f33fb2f4d9acc678328d0515b` 校验通过）
  - `RESULT WinSWInstall: PASS`、`RESULT WinSWConfig: PASS config=...\winsw\install\vela-daemon-service.xml`、`RESULT WinSWServiceRunning: PASS status=Running`、`RESULT WinSWDaemonStarted: PASS processCount=1 db=True token=True`、`RESULT WinSWStatus: PASS exit=0: Started`
  - `RESULT WinSWUninstall: PASS exit=0`、`RESULT WinSWResidual: PASS serviceExists=False daemonProcessCount=0 leftoverFiles=`
- 全局残留：
  - `RESULT GlobalWintunResidual: PASS adapter=False ip=False route=False`
  - `RESULT GlobalMsiResidual: PASS programFiles=False entries=False`
  - `RESULT GlobalServiceResidual: PASS service=False daemonProcesses=0`
  - `SUMMARY: overall=PASS pass=28 fail=0 skip=0`
  - `temp_root=C:\ProgramData\VelaAdminVerify\20261227-010257 cleaned on PASS`
- 验收后手工复核：`HKCU\Software\Vela\Vela` 恢复为 `C:\Users\liuws\AppData\Local\Vela`；无 `Vela` 适配器、无 `10.233.0.*` IP/路由、无 `C:\Program Files\Vela`、无 `HKLM\Software\Vela` 与机器级卸载项、无 `VelaDaemon` 服务或 `vela-daemon.exe` 进程、无公共桌面/开始菜单快捷方式；`C:\ProgramData\VelaAdminVerify` 下目录数为 0（旧失败尝试目录已清理）。

### 仍保持未验证

- Windows 真实**跨机** Wintun 数据面/转发、目标节点侧 `loopback_proxy` 跨机路径（本次管理员验收只验证单机适配器/IP/路由/清理与本地协调连接，没有第二台 Windows 节点与跨机转发流量）；
- Windows Authenticode 签名（无证书）、WebView2 引导器真实下载安装（本机已预装 WebView2）；
- macOS 原生安装/utun/签名公证、Docker/K8s 实际拉起、真实 OTLP 后端、`cargo audit` 本机扫描、OS Keychain 真实桌面验收、远程 Windows SSH 部署，以及凭据/DEK 自动轮换与迁移、外部共享状态适配器、CA 自动 cutover、自动更新下载/安装 UI 等剩余功能缺口。
