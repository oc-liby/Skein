# Windows 实机验收记录（2026-12-25）

本记录对应 Windows 10 实机上的构建环境补齐、基线验证、安装包产出与安装/生命周期验收。所有“已验证”项均在本机实际执行；因当前会话为非管理员（Medium 完整性）而无法执行的项明确列在阻塞项中，不写作已验证。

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
- `cargo test --workspace`：通过。Windows 下 `cfg(target_os = "linux")` 的真实 `sshd`、TUN/netns 集成测试为空，其余可运行测试共 **131 项**通过（含新增的 GUI 单实例锁竞争测试与 Wintun 路由检查测试）；
- `cargo clippy --workspace --all-targets -- -D warnings`：通过；
- 前端：`npm ci` 通过；Vitest **8 个文件 / 26 项测试**通过；`typecheck` 与 `build`（Vite 8）通过（仅保留既有 >500 kB chunk 警告）。

## 4. 打包产物

执行 `.\scripts\package-windows.ps1`（PowerShell 7 中导入 `vcvars64` 环境）退出码 0，`dist\windows\` 产出：

| 产物 | 大小（约） | 说明 |
| --- | --- | --- |
| `Vela_0.1.0_x64-setup.exe` | 7.06 MiB | Tauri NSIS，`installMode=currentUser` |
| `Vela_0.1.0_x64_en-US.msi` | 10.07 MiB | Tauri WiX MSI，`InstallScope=perMachine` |
| `Vela_0.1.0_x64_zh-CN.msi` | 10.06 MiB | 同上，中文语言包 |
| `vela-0.1.0-windows-x64.zip` | 16.08 MiB | 便携版：5 个 exe、`wintun.dll`、许可证、脚本、deploy 模板与 docs |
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
- **覆盖升级/重装**：在旧安装上通过 CLI 创建主机 `upgrade-probe`，停止旧 daemon 后运行新安装器 `/S`，退出码 0；安装后的 daemon 与 GUI 仍显示 `upgrade-probe`（主机数 1）、Schema v7、事件游标 1，`%APPDATA%\Vela\Vela\data\vela.db` 保留。
- **卸载**：`%LOCALAPPDATA%\Vela\uninstall.exe /S` 退出码 0；安装目录、卸载注册表项、开始菜单与桌面快捷方式均移除；`%APPDATA%\Vela\Vela\data` 保留（含 `vela.db`、`run/ipc.token`、`gui-window-state.json` 等）。

## 6. MSI 与便携包

- **MSI 载荷验证**：`msiexec /a Vela_0.1.0_x64_en-US.msi /qn TARGETDIR=...` 退出码 0，解出 `PFiles\Vela\{vela-gui.exe, vela-daemon.exe, vela.exe, wintun.dll, wintun-LICENSE.txt}`。
- **MSI 实际安装**：MSI 配置为 `InstallScope="perMachine"`（Program Files）。当前非管理员会话执行 `msiexec /i ... /qn` 返回 1603，`C:\Program Files\Vela` 未创建；实际 MSI 安装/卸载需管理员权限，留待提权或 CI 验证。
- **便携 zip**：解压到 `D:\vela-portable-test`，`vela-daemon.exe` 启动后 `vela.exe --json health` 返回 `ok`/`0.1.0`；包含完整 5 个 exe、`wintun.dll`、许可证、脚本、deploy 模板与 docs。

## 7. Wintun 与命名管道/服务边界

- **Wintun 运行时实际结果**：非管理员下对便携 daemon 执行未带 `--no-tun` 的 `vela network connect`，操作在 Wintun 创建阶段失败（`WintunCreateAdapter` 返回 `GetLastError=5`，需要管理员权限）；daemon 保持健康，`network status` 为 `disconnected`、`virtual_interface.present=false`，系统无残留 Vela 网卡/IP/路由。直接以 `wintun.dll` P/Invoke 调用 `WintunCreateAdapter` 同样返回 error 5。
- **已修复的 Wintun 路由检查缺陷**：Windows PowerShell 5.1 中 `Get-NetRoute -DestinationPrefix <cidr>` 在无匹配路由时抛 `CimJobException`，即使 `-ErrorAction SilentlyContinue` 也会令 `powershell.exe` 退出码为 1 且 stderr 为空，导致连接在创建网卡前就失败。已改为枚举 IPv4 路由后过滤目标网段、显式 `exit 0`，并在子进程移除继承的 `PSModulePath`；新增 `tun::windows::tests::route_conflict_check_succeeds_when_no_route_exists` 在 Windows 通过。
- **未验证（需管理员）**：真实 Wintun 适配器创建、`10.88.0.0/24`/32 虚拟 IP 与路由安装、MTU/metric、退出清理（网卡/路由/IP 无残留）、真实虚拟网卡上的跨节点转发与流量。当前会话为 Medium 完整性且无可用提权通道，未声称这些步骤已实机通过。

## 8. `vela-agent` / `vela-server` / daemon 在 Windows 上的运行

使用 Windows 原生 release 二进制在本机 `127.0.0.1` 完成：

- `vela-server init --network-id net_00000000000000000000000000000001 --cidr 10.88.0.0/24 --listen 127.0.0.1:17443 --relay-listen 127.0.0.1:17444 --admin-listen 127.0.0.1:17445 --health-listen 127.0.0.1:18080 --metrics-listen 127.0.0.1:19100` 退出码 0，生成 CA/服务器/管理员证书、票据密钥、配置与 SQLite；
- `vela-server run --config ...` 启动成功；`/livez`=`ok`、`/readyz`=`ready`、`/status` `ready=true`、`/metrics` 可读，`vela-server token create` 成功；
- `vela-agent run --no-tun --ca-file server\ca.crt --token-file ...` 在 Windows 入网成功，`node_a90f58decffdfd85946d9b9110e2627a` 获得 VIP `10.88.0.1`，服务器 `node list`/`vip list` 与 `/status`（`online_nodes=1`）一致；
- daemon 使用第二个令牌执行 `vela network connect --no-tun ...` 成功，`win-daemon`（`node_89297445e3bb98a81e164aa2cb487927`）获得 VIP `10.88.0.2`；`vela network status` 显示 `online_nodes=2`、对端 `win-agent` 路径 `direct/quic`、RTT 约 1.57 ms，`vela vip list` 列出两个节点；
- `vela network disconnect` 后 `runtime=disconnected`、`peers=[]`、`online_nodes=0`。

上述为 `--no-tun` 模式下的真实 Windows 运行时验证；包含 TUN 的完整虚拟局域网数据面仍需管理员权限。

## 9. WinSW 服务模板

- `deploy/windows/vela-daemon-service.xml` 配置 `VelaDaemon`、`LocalSystem`、`Automatic`、失败重启、按大小轮转日志与 10 秒停止超时；
- `scripts/install-daemon.ps1 -Action install -DryRun` 完成占位符替换，生成的 XML 可被解析且无 `@@...@@` 残留，字符路径与日志目录正确；
- `scripts/install-daemon.ps1 -Action status` 调用 `sc.exe query VelaDaemon`，未安装服务时返回服务不存在；
- **未验证（需管理员）**：实际 `install`/`start`/`stop`/`uninstall` 服务生命周期、服务账户 `LocalSystem` 下 Wintun 权限与数据目录访问。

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

1. **需管理员权限**：真实 Wintun 网卡/IP/虚拟网段路由/MTU/metric/清理与 TUN 模式跨节点通信；WinSW 服务实际安装/启动/停止/卸载；MSI `perMachine` 实际安装/卸载。
2. **需签名证书**：Authenticode 签名与发布流水线真实签名产物（当前为未签名构建）。
3. **未实现/未验证的跨平台项**：远程 Windows SSH 节点部署（目前仅安装命令模板）；macOS 原生 GUI/安装/utun/签名公证；Docker/K8s 实际拉起、真实 OTLP 后端、`cargo audit` 真实扫描、长时间稳定性。
4. **功能缺口（交接文档 B）**：本机 PTY shell（`portable-pty`）、远端 SFTP 目录浏览、目标节点侧 `127.0.0.1` 服务代理、凭据/DEK 自动轮换与跨机迁移、Redis/etcd 共享状态适配器、CA 自动双信任切换、自动更新下载/安装 UI、真实对称 NAT 探测/物理网卡迁移、转发历史流量持久化与 daemon Prometheus `/metrics`、屏幕阅读器可访问性验收。
