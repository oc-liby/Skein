# 版本记录

## 0.1.2

- 修复 Linux CI 的 `m2_ssh` 测试临时用户竞态（`support/mod.rs`）。
- 发布资产命名统一为 `linux-x86_64` / `windows-x86_64`，同步更新发布脚本与安装、更新文档。
- 刷新 SBOM（`sbom.cdx.json`），清理 `skein-gui`、`skein-network` 的依赖 warning。
- 重写 README：前置架构说明，修正产品定位为 SSH 管理器、虚拟局域网、P2P 打洞与内网穿透，并减少模板化表述。
- CI 对纯文档改动跳过重型任务，并正确处理新建分支首次 push 的 merge-base 判定。
- CLI 自动发现 daemon 发布的 TCP IPC 端点（`run/wsl-ipc.endpoint`）；修复 `exec` 在远端命令转入后台后仍等待至超时的问题；补全 `settings` 等子命令帮助。
- `--host`/`--hosts` 统一支持主机 ID、name、hostname、tag 与 `tag:<tag>`，歧义时列出候选并提示改用 ID；新增 `skein status`，`health`/`status` 显示实际 IPC endpoint。
- `exec` 新增 `--detach`（兼容 `--no-wait`）、`-q/--quiet`（别名 `--raw`）、`--shell-escape` 与 `--hosts` 批量执行；同步等待按远端退出状态/operation 错误返回非零退出码，新增 `operation logs` 与 `operation kill` 别名。
- `--ipc-timeout-ms` 作为 `--timeout-ms` 的推荐名（旧名保留），帮助区分 `--exec-timeout-ms`/`--wait-timeout-ms` 与默认值；常用子命令补充示例，子命令拼写错误显示 did-you-mean 候选。
- `session read` 新增 `--strip-ansi`，保持 `next_offset` JSON 字段并在人类模式 stderr 提示；`sftp put/get --recursive` 支持目录递归并保留空目录。
- `settings get` 增加 `show` 别名；`network status` 默认输出文本摘要；`audit list` 不再截断时间戳。
- 安全：修复 `sftp get --recursive` 的路径穿越漏洞。

## 0.1.1

- 修复 Release 自动打包流程，补全 Linux sidecar 与 Windows 安装包发布。
- 修复更新清单中的 Windows 安装器分类。
- 修复 Linux CI 的 clippy 告警。
- 移除未验证的 macOS 支持，本版仅支持并发布 Windows 与 Linux。

## 0.1.0

首个公开版本，完成本地优先的 SSH 工作台、虚拟局域网与 P2P 内网穿透基础能力。

### SSH、终端与文件传输

- 主机、分组、标签、搜索、导入导出与乐观锁；支持 `ProxyJump`、SOCKS5 / HTTP CONNECT 代理、主机密钥策略、固定指纹与算法偏好。
- 远程 SSH PTY 与本机 PTY 统一会话接口，支持多标签、多会话、断线重连、输出缓冲、编码转换与窗口 resize。
- SFTP 目录浏览、流式上传下载、进度与取消、SHA-256 校验、限速、断点续传与传输历史。
- SQLite v12 持久化、校验和迁移、WAL、事件日志、审计、设置、会话检查点与转发流量历史。

### 凭据与安全

- OS Keychain 优先、加密文件后备的凭据保险库；逐凭据 DEK 与 XChaCha20-Poly1305 信封加密。
- 秘密只从 stdin 或受控文件单向写入，不进入 SQLite、日志、事件与 RPC 响应。
- 本地 IPC 双向 HMAC 认证、版本协商、请求限流与超时；Windows Named Pipe 当前用户 DACL、令牌文件受保护 ACL。
- SSH `known_hosts`、`@cert-authority` / `@revoked` 主机证书校验与固定主机密钥指纹。

### 虚拟局域网与 P2P 内网穿透

- Ed25519 节点身份、Node CA / Admin CA 分离、一次性注册令牌、QUIC 直连、TLS/TCP 回退与端到端加密中继。
- Linux TUN 与 Windows Wintun 虚拟网卡实现；路径状态、NAT 探测、延迟/抖动/吞吐指标与事件重放。
- `skein-server` 支持单实例快速启动、多实例弱状态共享（SQLite / 内存 / Redis / etcd）、月周期配额、区域感知中继调度、热加载、灰度、排水、证书/票据轮换、Prometheus 指标与 OTLP 追踪。
- 服务与端口转发复用既有虚拟局域网数据面，支持 TCP / UDP、目标策略、目标节点 `127.0.0.1` 显式代理白名单、自动恢复与流量历史。

### 桌面、远程主机与 CLI

- Tauri 2 桌面客户端：原生窗口与托盘、单实例、关闭到托盘、窗口状态保持、开机自启、守护进程检测与一键启动、中文/English、浅色/深色/跟随系统。
- 远程主机页面自动发现 WSL 发行版，安装或更新随包 Linux 客户端，连接 WSL 中的守护进程，并共享 SSH 主机、密钥、密码与虚拟局域网服务器配置。
- `skein` CLI 提供结构化 JSON、统一错误码、异步 operation、dry-run、幂等键、批量操作、事件订阅与重放、审计导出、诊断与供应链检查工具。
- 可选、默认关闭的 `skein.update.v1` 更新清单与 Ed25519 签名验证器。

### 打包与仓库

- Linux：`scripts/package-linux.sh` 生成 `.deb`、`.tar.gz` 与 `SHA256SUMS`。
- Windows：NSIS、MSI 与便携 ZIP；包含 WebView2 引导、Wintun 运行库与 Linux sidecar。
- 仅支持 Windows 与 Linux，不支持 macOS。
- Windows 与 Linux 双平台 CI、发布流水线、第三方许可证清单、CycloneDX 1.5 SBOM 与 RustSec 审计检查。
- 仓库采用 MIT OR Apache-2.0 双许可证。
