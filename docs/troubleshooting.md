# 故障排查

## 1. 先收集诊断

```bash
skein --json health
skein --json version
skein --json diagnose
skein --json audit list --limit 20
```

`diagnose` 返回脱敏后的版本、daemon PID/uptime、SQLite 状态、事件保留、凭据后端和最近内存日志。若 daemon 本身无法连接：

```bash
systemctl --user status skein-daemon
journalctl --user -u skein-daemon -n 100 --no-pager
# 桌面直接拉起时：
tail -n 100 ~/.local/share/skein/run/daemon-launch.log
```

## 2. GUI 显示守护进程离线

1. 确认 GUI 与 daemon 使用同一数据目录/端点（`SKEIN_DATA_DIR`、`SKEIN_IPC_ENDPOINT`；旧 `VELA_*` 为 deprecated 回退）；
2. 在离线横幅点击 **启动守护进程**，或托盘菜单选择启动；
3. 检查系统服务：`systemctl --user is-active skein-daemon`、`launchctl print gui/$(id -u)/dev.skein.daemon`、`sc.exe query SkeinDaemon`；
4. 查看端口/socket：
   - Linux：`ls -l "$XDG_RUNTIME_DIR/skein" "$HOME/.local/share/skein/run"`（或数据目录 `run/daemon.sock`、`run/ipc.token`）；
   - Windows：named pipe 名称由数据目录 SHA-256 派生，位于 `\\.\pipe\skein-<16hex>`；
5. 若出现 `IPC socket ... is already in use`：确认没有残留 daemon 进程；daemon 单实例锁会阻止同目录双开。

### 从 Vela 升级后数据未迁移

- 默认数据目录：若新目录无 `skein.db` 且旧 Vela 默认目录存在，首次启动会自动跨目录复制 `vela.db`（含 `-wal`/`-shm`）→ `skein.db`、`vault/` 与 `gui-window-state.json`。
- 显式目录（`--data-dir`、`SKEIN_DATA_DIR` 或旧 `VELA_DATA_DIR`）：只在该目录内就地迁移 `vela.db`（含 `-wal`/`-shm`）→ `skein.db`，保留旧文件备份，不跨目录复制旧默认目录的 `vault/` 与 `gui-window-state.json`；若新目录已有 `skein.db` 则不覆盖。
- 若仍看不到数据，先确认 GUI/daemon 实际使用的是哪个数据目录（`SKEIN_DATA_DIR` 与 `--data-dir` 优先于默认目录）；显式目录不会跨目录复制旧默认目录的 `vault/` 与 `gui-window-state.json`。

### Unix socket 路径过长

Unix domain socket 路径通常限制约 108 字节。若报 `Unix socket path ... exceeds maximum`，缩短 `--data-dir`（如 `/tmp/skein`）或显式设置较短的 `--ipc` 路径。

### 令牌权限错误

daemon 要求 IPC token 为 0600 普通文件（非符号链接）；Windows 要求显式当前用户 DACL。修复：

```bash
chmod 0700 "$DATA_DIR" "$DATA_DIR/run"
chmod 0600 "$DATA_DIR/run/ipc.token"
```

若 token 损坏/缺失，停止 daemon 后删除 `run/ipc.token`，daemon 启动时会重新生成（CLI/GUI 会读取新 token）。

## 3. 服务安装/卸载

```bash
scripts/install-daemon.sh status --mode user
scripts/install-daemon.sh install --mode user --binary /usr/bin/skein-daemon
scripts/install-daemon.sh uninstall --mode user
```

- `--mode system` 需要 root 与专用 `skein` 用户，且客户端必须使用同一数据目录/端点；
- `--unit-dir DIR` 只写文件、不调用 systemctl/launchctl，适合离线审查；
- 脚本重复执行幂等；卸载不会删除用户数据。

## 4. SSH 连接失败

| 现象/错误码 | 检查项 |
| --- | --- |
| `auth_failed` | `credential_ref` 是否存在且类型匹配（`ssh_password` / `ssh_private_key` / `ssh_key_passphrase` / `ssh_agent`）；私钥是否带口令 |
| `host_key_unknown` | `strict` 策略下需先将主机密钥写入 `known_hosts`，或用 `host_key_pin` 固定 SHA-256 指纹；CA 证书需写 `@cert-authority` |
| `host_key_mismatch` | 主机密钥/证书变化、pin 不匹配、`@revoked` 命中、证书过期或主体不匹配；核对 `details.reason` |
| `timeout` | 主机不可达、防火墙、代理/跳板链超时；检查 `connect_timeout_ms` 与 `keepalive_*` |
| `permission_denied` | 远程命令/文件权限，或本机 TUN/端口绑定权限 |
| 跳板/代理错误 | `jump_host_ids` 顺序/循环、`proxy_url` 仅支持 `socks5://`/`http://`（不能内嵌明文密码，使用 `proxy_credential_ref`） |

主机密钥错误不要直接改成 `insecure`；先核对指纹，再更新 `known_hosts` 或 pin。

### SSH 主机证书排查

在 `known_hosts_path`（或 `~/.ssh/known_hosts` / Skein `data_dir/known_hosts`）添加：

```text
@cert-authority *.example.com ssh-ed25519 AAAA...
```

要求：

- 证书类型必须是 host certificate（不是 user certificate）；
- 证书主体包含当前主机（空主体视为全主机，谨慎使用）；
- 证书有效期覆盖当前时间，签名由匹配的 CA 校验；
- 不支持的 critical options 会被拒绝；
- 需要吊销时添加 `@revoked <host-pattern> <key>`（可吊销叶子密钥或 CA 密钥）。

## 5. 会话与终端

- **coalesce/乱码**：确认 `encoding` 为服务器实际编码（如 `gbk`）；流式解码边界不会拆多字节字符；
- **`requested output offset ... beyond latest`**：会话输出缓冲在 daemon 重启/新会话后会从 0 开始；崩溃恢复只重建连接，不恢复旧输出；重新从 `offset=0` 读取或使用事件流；
- **会话一直 `reconnecting`**：检查主机 `reconnect_*` 参数、网络与远端 sshd；重连耗尽会进入 `failed`，可 `session close` 后重开；
- **daemon 重启后会话恢复失败**：仅 SSH 会话写检查点；原远端 shell 进程已随旧 SSH 连接终止，新 daemon 会尽量用同一会话 ID 重新建立 PTY。若主机/网络暂时不可用，该会话会显示 `failed`，需要重新打开；本机 PTY 会话（`kind=local`）不写检查点、不跨 daemon 重启恢复，需要重新执行 `session open --local`；
- **本机 PTY 无法启动或立即关闭**：检查 `--shell` 路径是否可执行、`--cwd` 是否为已存在目录；Windows 默认 `powershell.exe -NoLogo`，Unix 默认 `$SHELL` 或 `/bin/sh`；`exec --session`/`sftp --session` 指向本机会话会返回 `invalid_request`，这是预期边界；本机 shell 以 daemon 运行账户权限执行，若 daemon 是管理员/系统服务请确认权限预期；
- **执行/传输超时**：使用 `operation get` 查看 `error`；带幂等键重新提交写操作。

## 6. SFTP 传输

- 上传/下载先写 staging / `.skein-part`，校验后原子安装；中断后可带 `--resume` 续传；
- `integrity_mismatch`：本地/远端文件变化或传输损坏，重新传并检查校验模式；
- 大文件受 `transfer.max_file_bytes` 与 CLI `--max-bytes` 限制，可在设置中调大（最高 64 GiB）；
- 远端目录浏览：CLI 使用 `skein sftp ls (--host|--session) [PATH] [--max-entries N] [--list-timeout-ms MS]`，GUI 文件页使用远端目录卡片；若 `truncated=true` 可提高 `--max-entries`（上限 5000），超时用 `--list-timeout-ms`（100–300000ms）调整；目标会话须处于 `connected`，本机 shell 会话不支持 SFTP（`invalid_request`）。

## 7. 虚拟局域网与转发

| 现象 | 排查 |
| --- | --- |
| `permission_denied` / TUN 创建失败 | 需要 `/dev/net/tun` 与 `CAP_NET_ADMIN`；Linux 用户服务通常无此权限，改用系统服务或管理员授权；Windows 确认 `wintun.dll` 在应用目录，并以管理员身份运行（非管理员下 `WintunCreateAdapter` 返回 error 5；提权验收用 `scripts\verify-windows-admin.ps1`）；macOS 检查 utun 权限 |
| 节点离线/无 VIP | 检查协调地址、CA、注册令牌是否被使用/过期；`skein network status` 的 `last_error`；`skein node list` |
| 路径一直 `relayed` | 候选地址/NAT/防火墙阻断 UDP；查看 `candidate_addrs` 与 `direct_addr`；`skein network direct-mode auto` 重试直连 |
| 路径 `unreachable` | 对端节点/中继不可达；检查用户自建服务器健康与中继配额 |
| 中继 `rate_limited` | 带宽/并发/会话时长/月流量配额或黑白名单；查看服务器 `/metrics` 与 `/status` |
| 转发端口冲突 | `forward.status` / `conflict`；检查本机端口与现有 forward；更新/删除冲突项 |
| 策略拒绝 | `service` 的 allowed/denied CIDR/端口；deny 优先；非回环绑定需要显式 `allow_non_loopback` 与审计 |
| 目标 `127.0.0.1` 服务不可访问 | 先确认目标 Agent 配置了显式白名单（`skein-agent run --service-proxy tcp:8080=8080`、`node deploy/install-command --service-proxy ...` 或 GUI 网络页），重启后 `skein node list` 应出现 `service-proxy` 能力；再以 `skein service create ... --loopback-port 8080` 声明 `loopback_proxy` 并启动 `forward`。若 forward 仍 `degraded` 且 `details.reason=target_service_proxy_unavailable`，说明目标未声明能力或白名单未启用；检查目标 `127.0.0.1:8080` 服务、VIP 监听端口冲突与 Agent 日志。 |
| `skein forward history` 为空 | 历史只记录运行中转发按 `forward.traffic_sample_interval_s`（默认 10s）产生且统计变化的样本；确认转发处于运行/曾有流量、已等待采样间隔，并用 `forward status` 核对累计计数；查看 `skein settings get forward.traffic_sample_interval_s` 与保留策略。 |
| 本地 `/metrics` 不可访问 | 查看 `skein --json health` 的 `metrics_listen`（默认 `127.0.0.1:9187`，`off`/`none` 禁用）；端口被占用时 daemon 日志有 warning 且不阻塞核心；非回环 `--metrics-listen` 会被拒绝；端点仅支持 `GET /metrics`（其它路径 404、其它方法 405）。 |
| Agent 日志/`--json` 输出 | 用 `RUST_LOG=debug`（PowerShell：`$env:RUST_LOG="debug"`）开启 `skein-agent` 日志；日志只写 stderr，`--json` 的 stdout 仅输出子命令约定的 JSON（`run --json` 为启动摘要），重定向时可分别保存。内嵌节点代理状态可在 `skein network status` 的 `service_proxies` 或 `service.proxy.state` 事件中查看；独立 Agent 当前不回传 daemon。 |

## 8. 事件、设置与审计

- `events` 断线后使用 `--after-seq` 从游标继续；若返回 `resync_required`，重新拉全量快照；
- 事件保留行数/小时数在设置中调整；ephemeral 输出事件不可重放；
- 设置值被拒绝：查看 `validation_failed` 详情；敏感设置只接受 `credential_ref` 或 `null`，不要传明文；
- 审计查询无结果：确认过滤条件与时间范围（RFC3339），并检查 `audit.retention_max_rows`。
- 转发历史样本被清理：检查 `forward.traffic_retention_max_rows`（默认 50000）与 `forward.traffic_retention_max_age_hours`（默认 168，0 关闭年龄清理）。

## 9. 数据库与升级

- 启动报 migration checksum mismatch：数据库由不兼容构建创建；恢复匹配备份，不要手工改 `schema_migrations`；
- schema version 不匹配：使用与数据库版本匹配的二进制，或先恢复旧备份再升级；
- 数据库损坏：停止 daemon，保留现场，`python3 scripts/backup-data.py inspect` 验证最近备份，再执行 `restore --force`。

## 10. 打包与更新

- `cargo tauri` 不存在：`npm install -g @tauri-apps/cli@^2` 或 `cargo install tauri-cli`；
- Windows Wintun 下载失败：检查网络，或使用 `-WintunDll` 指定已校验的官方 DLL；
- 苹果签名/公证失败：确认 `APPLE_SIGNING_IDENTITY`、`APPLE_INSTALLER_IDENTITY`、`APPLE_NOTARY_PROFILE`（或 `APPLE_ID`/`APPLE_TEAM_ID`/`APPLE_APP_PASSWORD`）并检查 Keychain 中证书；
- 更新校验失败：确认 `update-manifest.json.sig` 使用与本地信任公钥匹配的 Ed25519 私钥签发，资产名/大小/SHA-256 与清单一致，且版本高于当前且满足 `min_version`；
- 从不把 `insecure` 主机密钥策略、禁用签名或 `--allow-missing-credentials` 当作生产默认。
