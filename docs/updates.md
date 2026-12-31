# 自动更新方案（可选、默认关闭）

## 1. 设计原则

- **默认关闭**：安装与运行不启用后台自动下载/静默安装；Tauri 配置 `bundle.createUpdaterArtifacts = false`；
- **不内置官方服务器**：客户端二进制不包含官方更新 URL、协调服务器或中继服务器地址；
- **用户选择来源**：更新源可以由用户指定为本地介质、企业内网 HTTPS、共享文件系统或公开发布页，产品不替用户选择；
- **签名验证**：更新清单必须使用 Ed25519 签名；清单中每个资产有 SHA-256 与大小；
- **用户确认**：只有用户显式触发并确认后，才允许下载/安装/重启；
- **可回滚**：保留上一版本安装包与升级前数据目录备份；数据库 schema 向前迁移、拒绝静默降级；
- **诚实边界**：GUI 已提供可选的更新配置/检查/下载/确认安装页面，但默认关闭、无内置官方服务器；所有动作由用户显式触发或仅做启动时检查。平台安装器由 UI 启动后走系统交互流程，真实 OS 级替换/回滚仍需在目标平台验收。

## 2. 更新清单格式（`skein.update.v1`）

> 兼容：新清单统一写 `skein.update.v1`；GUI 与 `scripts/verify-update.py` 读取时同时接受旧 `vela.update.v1`。

> Release 流水线默认只发布 8 个构建产物与 `SHA256SUMS`，不生成 `update-manifest.json`；以下清单用于用户自行维护的更新渠道，可用 `scripts/build-update-manifest.py` 手动生成。

`scripts/build-update-manifest.py` 生成：

```json
{
  "schema": "skein.update.v1",
  "version": "0.1.1",
  "min_version": "0.0.9",
  "channel": "stable",
  "published_at": "2026-12-24T00:00:00Z",
  "signature_required": true,
  "notes_url": "",
  "assets": [
    {
      "name": "Skein_0.1.1_windows-x86_64_zh-CN.msi",
      "platform": "windows",
      "arch": "x86_64",
      "kind": "msi",
      "size": 12345678,
      "sha256": "…64 hex…",
      "url": "Skein_0.1.1_windows-x86_64_zh-CN.msi"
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

- `url` 不含产品内置地址；`scripts/build-update-manifest.py --base-url` 只用于用户自行指定的分发前缀；
- `signature_required` 必须为 `true` 才被验证器接受；
- `version` 必须高于当前版本；`min_version` 是允许直接升级的最低版本；
- 资产按平台/架构/类型匹配，验证器拒绝名称或哈希不一致的资产；
- 更新清单签名覆盖清单原始字节（不要把清单重新格式化后再验证签名字节）。
- `scripts/build-update-manifest.py` 当前按常见扩展名分类资产：Linux Release 的无扩展名 musl 二进制不会被自动归类，Windows Agent 的 `.exe` 会被视为 `nsis`；自建更新目录只放 GUI 安装包，Linux 侧升级按安装文档手工替换二进制。

## 3. 签名与信任

使用 Ed25519：

```bash
# 离线保管私钥；只把公钥交给信任该渠道的用户
openssl genpkey -algorithm ED25519 -out update-signing-key.pem
openssl pkey -in update-signing-key.pem -pubout -out update-public-key.pem

# 自建更新渠道时手动生成清单并签名原始字节
mkdir -p dist/update-assets
cp -f dist/release/Skein_0.1.1_windows-x86_64_zh-CN.msi dist/update-assets/
python3 scripts/build-update-manifest.py \
  --version 0.1.1 \
  --release-dir dist/update-assets \
  --output dist/update-assets/update-manifest.json
openssl pkeyutl -sign -inkey /secure/update-signing-key.pem -rawin \
  -in dist/update-assets/update-manifest.json \
  -out dist/update-assets/update-manifest.json.sig
```

生成文件：

```text
update-manifest.json
update-manifest.json.sig   # Ed25519 over raw manifest bytes
SHA256SUMS                 # Release 默认提供，只覆盖 8 个构建产物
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
  --asset Skein_0.1.1_windows-x86_64_zh-CN.msi \
  --current-version 0.0.9 \
  --platform windows --arch x86_64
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

1. 用户在 GUI“设置 → 软件更新”中显式启用并填写：清单来源（本地路径/`file://`/`https://`，拒绝明文 HTTP）、可选签名来源（默认 `<清单>.sig`）、Ed25519 公钥 PEM 文件路径、HTTPS CA 证书包路径；可勾选“启动时仅检查一次”，默认不勾选。开启后由 AppStore 初始化阶段的单次 guard 在应用启动时执行一次（不依赖打开设置页、不重复执行），设置页只展示结果。
2. 点击“检查更新”后，Rust 桌面后端先取原始清单与 64 字节 Ed25519 签名，以用户公钥验证原始字节，再解析并校验 `schema=skein.update.v1`、`signature_required=true`、语义版本严格更新、`min_version`、平台/架构资产匹配与 `notes_url`；UI 展示版本、资产、签名状态、公钥指纹、大小与 SHA-256。
3. 点击“下载并校验”后，资产以临时 `.part` 文件写入 `<data_dir>/updates/cache/<version>/`，流式校验精确字节数与 SHA-256，成功后原子改名为资产文件并保存已签名清单/签名快照；再次下载会复用并重新校验已有缓存。
4. 点击“安装更新…”会弹出明确确认对话框；确认后后端从缓存重新读取清单/签名并再次验签，重新校验资产哈希，确认 `version`/`asset_name` 与已签名清单一致后才启动安装器：
   - Windows：`.msi` 启动 `msiexec.exe /i <path>`；NSIS `.exe` 直接启动安装器；ZIP 标记为手动安装；
   - Linux：当前 Release 的无扩展名 musl 二进制不在自动安装白名单内，保留缓存并提示手动替换/安装；如自建清单提供 `.deb`/`.rpm` 可经 `pkexec dpkg -i` / `pkexec rpm -Uvh`，`tar.gz`/AppImage/ZIP 保留缓存并提示手动安装；
   - 不使用 shell，不静默安装，不删除旧版本缓存以便回滚。
5. 安装前请停止/保存工作并按 `docs/backup-restore.md` 生成数据备份；若安装后启动失败，使用保留的上一版本安装包与备份恢复（见第 6 节）。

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
4. 回滚后验证：`skein --json health`、`skein --json version`、关键主机连通性测试、会话/转发状态；
5. 保留故障现场（日志、审计、诊断）以便后续分析。

回滚不是“自动降级”：

- 默认拒绝任何版本降级（Tauri `allowDowngrades=false` 与本方案一致）；
- 只有用户显式确认、签名清单匹配且数据库已恢复/兼容时才执行。

## 7. 当前实现边界

- 已实现：清单生成与 OpenSSL 验证脚本、`skein-gui::update` Rust 验证/下载/缓存/确认安装逻辑、设置页“软件更新”Tab（配置、检查、下载校验、确认安装、错误/结果展示）、本地/HTTPS 源、用户 CA、Ed25519 公钥指纹展示、大小/SHA-256 强制校验、安装器命令白名单、保留缓存与 `last-install.json`、`createUpdaterArtifacts=false`。
- Release 流水线不生成更新清单，默认发布资产只有 8 个构建产物与 `SHA256SUMS`；更新清单与签名由用户自建渠道按需生成和分发。
- 默认关闭且不内置官方服务器；没有后台自动下载或静默安装。启动检查也仅在用户显式启用并勾选后只读拉取清单，不下载资产。
- 单元测试覆盖：默认关闭、HTTP 拒绝、版本比较/资产选择、签名/清单篡改拒绝、本地包下载缓存、确认门禁、缓存篡改拒绝、安装器命令不放 shell 与 ZIP 手动路径。HTTPS 真实证书链、真实 MSI/NSIS/DEB/RPM 安装器执行、OS 级回滚与代理/断点续传尚未在目标平台实机验收，不得宣称已验证。
