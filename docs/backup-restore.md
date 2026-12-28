# 备份与恢复

## 1. 工具

`scripts/backup-data.py` 使用 Python 标准库：

- SQLite Online Backup API 生成 WAL 一致的 `skein.db` 快照；
- 打包 `vault/`（信封加密凭据与文件后备主密钥）、`network/`（节点私钥/证书/CA/入网状态）与 `known_hosts`；
- 明确排除 `run/`（IPC token/socket）、`daemon.lock`、`gui.lock`、`gui.activate`、WAL/SHM 文件及终端输出缓冲；
- 为每个文件生成 SHA-256 清单，恢复前验证归档路径、大小、哈希与 SQLite `integrity_check`；
- 恢复前自动备份现有数据目录（如已存在数据库），避免误操作导致不可逆覆盖。
- 兼容旧 Vela 归档：读取/恢复同时接受 `vela-backup/`、`vela.backup.v1` 与 `data/vela.db`，恢复后统一写入 `skein.db`；新归档使用 `skein-backup/`、`skein.backup.v1` 与 `skein.db`。

脚本位于 Linux 包 `/usr/lib/skein/backup-data.py`、源码 `scripts/backup-data.py`；需要 Python 3.10+（Windows 可选安装 Python，或参照第 5 节手动离线备份）。

## 2. 创建备份

先确认数据目录（默认路径见 `docs/installation.md`）：

```bash
skein --json diagnose | jq -r .result.database.path
```

未显式传 `--data-dir` 时，若新默认目录不存在且旧 Vela 默认目录存在，脚本会使用旧目录。

```bash
python3 scripts/backup-data.py backup \
  --data-dir "$HOME/.local/share/skein" \
  --output "$HOME/skein-backup-$(date +%Y%m%d).tar.gz"
```

输出 JSON 包含归档路径、SHA-256、大小、schema 版本与文件数。建议把归档放在受控目录并限制权限（脚本默认 0600）。

## 3. 检查与恢复

```bash
# 校验归档并查看清单（只读，不修改数据目录）
python3 scripts/backup-data.py inspect --archive skein-backup.tar.gz

# 停止 daemon 后恢复（默认拒绝覆盖现有 skein.db）
systemctl --user stop skein-daemon
python3 scripts/backup-data.py restore \
  --archive skein-backup.tar.gz \
  --data-dir "$HOME/.local/share/skein" \
  --force

# 重启并验证
systemctl --user start skein-daemon
skein --json health
skein --json session list
```

`restore` 的守卫行为：

- 若 Unix IPC socket 可连接，拒绝恢复（避免在线覆盖数据库）；
- 若目标 `skein.db`（或旧 `vela.db`）已存在且未传 `--force`，拒绝覆盖；
- 恢复前在数据目录旁生成 `<data-dir-name>-pre-restore-<UTC>.tar.gz`；
- 归档中若出现绝对路径、`..`、符号链接/硬链接/设备文件会直接拒绝；
- 恢复后会保留原有 `run/ipc.token`（若存在），否则 daemon 启动时重新生成；`run/` 中的 socket/锁会被 daemon 自行清理/重建。

Windows 恢复前必须先退出 GUI 托盘、停止 `SkeinDaemon` 服务并确认无 `skein-daemon` 进程；`restore` 脚本无法在所有 Windows 配置下可靠探测命名管道，因此要求人工停服。

## 4. 凭据与 OS Keychain

保险库有两种后端：

- `encrypted_file`：主密钥位于 `<data-dir>/vault/master.key`（0600），会随备份归档；
- `os_keychain`：主密钥在 OS Keychain 中，**不会**进入备份归档。换机/重建系统后，仅恢复 `credentials.json` 无法解密凭据；需要按组织流程导出/迁移钥匙串条目，或在新环境重新导入凭据并更新主机 `credential_ref`。

备份归档含节点私钥和加密凭据，属于高敏感文件：请加密存储、限制访问，不要把归档提交到代码库。

## 5. 手动离线备份（任意平台）

在完全停止 daemon 后，可复制以下内容：

1. `skein.db`（旧 Vela 目录中为 `vela.db`）以及同目录的 `skein.db-wal`/`skein.db-shm`（旧目录为 `vela.db-wal`/`vela.db-shm`），如果存在；在线复制可能不一致，优先使用脚本；
2. `vault/` 整个目录；
3. `network/` 整个目录（排除 `node.lock`）；
4. `known_hosts`；
5. 记录产品版本与数据库 `PRAGMA user_version`。

不要复制 `run/`、`daemon.lock`、`gui.lock` 或 socket 文件。

## 6. 数据库版本兼容

- 当前 schema 版本为 **v9**（v7 新增会话检查点 `sessions` 表，v8 新增目标绑定，v9 新增内嵌节点 `network_configs.service_proxies_json`）；
- 备份清单记录 `schema_version`；
- 旧版本客户端不应打开更高 schema 的数据库（daemon 会拒绝启动并报告不匹配）；
- 恢复较旧备份后启动新 daemon 会自动执行校验和迁移；回滚二进制前应先恢复与旧版本匹配的备份。

## 7. 演练验证

本仓库已执行：

```text
合成数据目录（SQLite v9 + vault + network + run/token）→ backup → inspect → restore
验证：数据库行/user_version 保留、vault 文件一致、run/token 与 node.lock 未进入归档。
```

真实设备上的 daemon 崩溃后恢复另由 `crates/skein-cli/tests/m6_recovery.rs` 验证（操作标记 `interrupted`、会话按原 ID 重连、锁/套接字清理、关闭会话不复活）。
