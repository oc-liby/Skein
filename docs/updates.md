# 自动更新方案（可选、默认关闭）

## 1. 设计原则

- **默认关闭**：安装与运行不启用后台自动下载/静默安装；Tauri 配置 `bundle.createUpdaterArtifacts = false`；
- **不内置官方服务器**：客户端二进制不包含官方更新 URL、协调服务器或中继服务器地址；
- **用户选择来源**：更新源可以由用户指定为本地介质、企业内网 HTTPS、共享文件系统或公开发布页，产品不替用户选择；
- **签名验证**：更新清单必须使用 Ed25519 签名；清单中每个资产有 SHA-256 与大小；
- **用户确认**：只有用户显式触发并确认后，才允许下载/安装/重启；
- **可回滚**：保留上一版本安装包与升级前数据目录备份；数据库 schema 向前迁移、拒绝静默降级；
- **诚实边界**：当前版本交付**方案、清单格式、签名校验工具和发布流水线占位**；自动下载/安装 UI 未启用。用户可先用本地验证器校验，再通过发行包手动安装。

## 2. 更新清单格式（`vela.update.v1`）

`scripts/build-update-manifest.py` 生成：

```json
{
  "schema": "vela.update.v1",
  "version": "0.1.0",
  "min_version": "0.0.9",
  "channel": "stable",
  "published_at": "2026-12-24T00:00:00Z",
  "signature_required": true,
  "notes_url": "",
  "assets": [
    {
      "name": "vela-0.1.0-linux-x86_64.tar.gz",
      "platform": "linux",
      "arch": "x86_64",
      "kind": "tar.gz",
      "size": 12345678,
      "sha256": "…64 hex…",
      "url": "vela-0.1.0-linux-x86_64.tar.gz"
    }
  ],
  "rollback": {
    "strategy": "user_confirmed_previous_artifact",
    "keep_pre_install_backup": true,
    "database_backup_required": true
  }
}
```

约定：

- `url` 不含产品内置地址；`release.sh --base-url` 只用于用户自行指定的分发前缀；
- `signature_required` 必须为 `true` 才被验证器接受；
- `version` 必须高于当前版本；`min_version` 是允许直接升级的最低版本；
- 资产按平台/架构/类型匹配，验证器拒绝名称或哈希不一致的资产；
- 更新清单签名覆盖清单原始字节（不要把清单重新格式化后再验证签名字节）。

## 3. 签名与信任

使用 Ed25519：

```bash
# 离线/CI 保管私钥；只把公钥交给信任该渠道的用户
openssl genpkey -algorithm ED25519 -out update-signing-key.pem
openssl pkey -in update-signing-key.pem -pubout -out update-public-key.pem

# release.sh 在 VELA_UPDATE_SIGNING_KEY 存在时签名
VELA_UPDATE_SIGNING_KEY=/secure/update-signing-key.pem ./scripts/release.sh --skip-tests
```

生成文件：

```text
update-manifest.json
update-manifest.json.sig   # Ed25519 over raw manifest bytes
SHA256SUMS                 # 所有发布资产
SHA256SUMS.asc             # 可选 GPG 签名（VELA_GPG_KEY）
```

信任规则：

- 公钥必须通过独立可信渠道分发（用户自行配置/企业策略），不能仅从同一更新服务器下载公钥后自签自验；
- 轮换公钥时，新公钥需通过独立信任路径更新；旧清单/签名保留以便审计；
- 私钥不得签入仓库、安装包或客户端二进制。

## 4. 验证资产

```bash
python3 scripts/verify-update.py \
  --manifest update-manifest.json \
  --signature update-manifest.json.sig \
  --public-key update-public-key.pem \
  --asset vela-0.1.0-linux-x86_64.tar.gz \
  --current-version 0.0.9 \
  --platform linux --arch x86_64
```

验证器执行：

1. `openssl pkeyutl -verify -rawin` 验证 Ed25519 签名；
2. 检查 schema、`signature_required`、版本号严格更新、`min_version`；
3. 检查资产在清单中存在、大小一致、SHA-256 一致；
4. 任何一步失败均以非零退出，不自动继续安装。

额外保护：

- 下载使用 HTTPS 或本地介质；验证器不发起网络请求；
- `SHA256SUMS` 可用 `scripts/verify-release.sh` 校验；
- 在内存中完成清单/资产解析，禁止归档路径穿越。

## 5. 用户确认与安装流程

1. 用户显式选择更新源（本地文件/企业 HTTPS/发布页），手动或通过未来的可选 UI 获取清单、签名、公钥与资产；
2. 运行验证器（或 UI 调用同一验证库）并展示版本、变更、平台、签名状态与大小；
3. 用户确认后：
   - 停止 daemon；
   - 运行 `scripts/backup-data.py backup` 生成升级前备份；
   - 安装匹配平台的发行包（deb/MSI/NSIS/dmg/pkg/tar）；
   - 启动 daemon 并检查 `vela --json health`、`vela --json version`；
4. 如验证或启动失败，不替换数据库；如安装后异常，回滚流程见第 6 节。

不得实现：

- 静默下载后后台安装；
- 用 HTTP 明文分发清单/资产；
- 只验证 TLS 不验证清单签名；
- 从同一未验证响应同时取公钥并信任。

## 6. 回滚

回滚策略：**用户确认的上一版本安装包 + 升级前数据备份**。

1. 保留上一版本安装包与签名清单（至少一个版本）；
2. 升级前生成 `backup-data.py backup` 归档（含 SQLite 在线一致快照、vault、network 身份与 known_hosts）；
3. 若新版本启动失败，停止新 daemon，重新安装上一版本；若数据库已迁移到更高 schema，先恢复升级前备份，再启动旧版本（旧版本拒绝打开更高 schema，避免静默破坏）；
4. 回滚后验证：`vela --json health`、`vela --json version`、关键主机连通性测试、会话/转发状态；
5. 保留故障现场（日志、审计、诊断）以便后续分析。

回滚不是“自动降级”：

- 默认拒绝任何版本降级（Tauri `allowDowngrades=false` 与本方案一致）；
- 只有用户显式确认、签名清单匹配且数据库已恢复/兼容时才执行。

## 7. 当前实现边界

- 已实现：清单生成、Ed25519 签名验证器、SHA-256/大小/版本/平台检查、发布包校验和、发布流水线签名占位、回滚与备份文档、`createUpdaterArtifacts=false`。
- 未启用：后台自动检查更新、自动下载、图形化一键安装器、官方更新源。原因：当前阶段不内置官方服务器，且发行签名密钥由发布者/企业持有；在用户明确配置更新源与信任公钥后再启用可选 UI。
- 自动更新器启用前必须补齐：公钥信任管理 UI、下载完整性/断点/代理、安装器原子替换与失败回滚、跨平台签名包验证实机测试。
