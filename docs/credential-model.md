# 凭据模型与秘密隔离

## 1. 核心原则

1. **凭据引用与秘密分离**：主机配置、IPC、CLI JSON、审计、事件和日志中只出现 `credential_ref`，永不出现明文密码、私钥或口令。
2. **AI/CLI 只使用引用**：外部 AI 可以触发“使用某凭据建立 SSH 连接”，但不能读取秘密内容。`HostCreate`/`HostPatch` 使用 `#[serde(deny_unknown_fields)]`，任何 `password`、`private_key`、`passphrase` 等未知字段都会被拒绝为 `invalid_request`。
3. **秘密只在 daemon 内部流转**：从保险库到 SSH 引擎（M2）的内存路径不经过 IPC 返回通道；不存在“读取秘密”的 RPC。
4. **默认不导出**：主机/设置导出只含 `credential_ref` 与元数据，不包含秘密。需要迁移凭据时必须显式进行独立的加密凭据迁移流程（M2+）。
5. **拒绝明文降级**：OS Keychain 不可用时仅允许回退到**信封加密**的本地文件后备（`<data_dir>/vault/credentials.json` + 0600 主密钥文件），绝不回退到明文文件或 SQLite 明文列。

## 2. `credential_ref` 格式

- 形式：`cred_<32 位小写十六进制>`，底层为 UUIDv7（时间有序、随机性足够、便于日志关联）。
- 反序列化严格校验：前缀必须为 `cred_`，后接恰好 32 个十六进制字符；输入大写十六进制会规范化为小写。
- 示例：`cred_0193c5e0d4b27f3a8b1c5e9f6a2d4b70`。
- 引用本身不是秘密，可安全出现在主机配置、审计、日志与 AI 上下文中；但它是指向受保护秘密的**能力句柄**，应按敏感标识管理访问与审计。

当前状态（M2 阶段二）：

- `CredentialRef`、`CredentialKind`、`CredentialMetadata` 等契约位于 `skein-types::credential`。
- SQLite `credentials` 表保存元数据（`id`、`kind`、`label`、`fingerprint`、时间戳），不包含秘密字节。
- `skein-daemon::vault::Vault` 实现 `skein-core::credentials::CredentialVault`：OS Keychain 优先 + 加密文件后备、每条凭据独立 DEK + XChaCha20-Poly1305 信封加密。
- `HostService` 在创建/更新主机（包括 dry-run）时校验 `credential_ref` 存在且类型为 `ssh_password`/`ssh_private_key`；缺失返回 `credential_not_found`，类型不兼容返回 `validation_failed`。
- `skein credential status/list/get/import/update/delete` 提供元数据管理与单向秘密写入；不存在秘密读取 RPC。

## 3. 保险库实现架构

### 3.1 秘密种类

`CredentialKind`（已定型）：

- `ssh_password`：SSH 密码认证；
- `ssh_private_key`：OpenSSH/PEM 私钥；
- `ssh_key_passphrase`：私钥口令；
- `proxy_password`：SOCKS5/HTTP 代理密码；
- 后续可扩展：`ssh_certificate`（OpenSSH 用户证书）、`host_key_pin`（固定主机密钥指纹）。节点一次性注册令牌由 `skein-server` 在服务器侧以 SHA-256 哈希存储并原子消费（M3 已实现），不进入本地凭据保险库；中继票据为短期签名凭据，也不落本地凭据库。

### 3.2 元数据与秘密分离

SQLite `credentials` 表只保存：

| 字段 | 说明 |
| --- | --- |
| `id` | `credential_ref` |
| `kind` | 凭据种类 |
| `label` | 用户可读名称 |
| `fingerprint` | 公开指纹（如公钥 SHA-256、密钥算法摘要），用于核对与展示，不可逆推秘密 |
| `created_at` / `updated_at` | 审计时间 |

秘密载荷保存在 SQLite 之外的保险库：

**当前实现：OS Keychain 优先 + 加密文件后备（信封加密）**

- 每台机器/用户生成 256 位主密钥 `KEK`，优先存放于 OS 原生凭据存储：
  - Windows Credential Manager / DPAPI（用户作用域）
  - macOS Keychain
  - Linux Secret Service（zbus/Secret Service；无会话总线或不可用时走明确后备）
- 后备：`<data_dir>/vault/master.key` 保存 256 位 `KEK`（Unix 强制 `0600`，目录 `0700`；读取时拒绝组/其他权限）。轮换后改为版本化文件 `<data_dir>/vault/master.key.<16 hex kek_id>`，`credentials.json` 记录当前 `kek_id`；新密钥文件先落盘、再原子替换密文文件，最后清理旧密钥，崩溃时可确定恢复点。`SKEIN_VAULT_BACKEND=file|os_keychain|auto` 可显式选择（`auto` 默认；旧 `VELA_VAULT_BACKEND` 为 deprecated 回退）。
- OS Keychain 服务名为 `dev.skein.Skein`；若从 Vela 升级且新服务名下无条目，会回退读取旧 `dev.vela.Vela` 并回写新服务名，保证既有保险库主密钥可用。
- 密文文件记录 `key_backend`。已有 vault 的 `auto` 模式沿用原后端；显式切换到另一后端会返回 `conflict` 而不是静默重加密/生成新密钥，防止既有凭据不可解密。
- 每个凭据生成随机 256 位数据密钥 `DEK`；秘密用 **XChaCha20-Poly1305**（192 位随机 nonce）加密：
  - 秘密 AAD：`"vela-credential-v1\0" + credential_ref + "\0" + kind`；
  - DEK 用 KEK 以 XChaCha20-Poly1305 封装，AAD：`"vela-credential-dek-v1\0" + credential_ref + "\0" + kind`；
  - 密文、nonce、封装 DEK 以原子替换方式写入 `<data_dir>/vault/credentials.json`（0600），该文件不含明文。
- 解锁流程：取 `KEK`（Keychain 或 0600 文件）→ 解封单条 `DEK` → 解密单个秘密到 `Zeroizing<Vec<u8>>` → 内存回调交给 SSH 引擎，用后清零。
- SQLite 备份即使泄露也不包含明文；复制 `skein.db` 不能恢复秘密。复制整个数据目录时加密文件与后备主密钥同为受保护资产。
- 指纹：私钥为公钥 `SHA256:` 指纹（来自解析后的公钥）；密码类为 `HMAC-SHA256(KEK, "vela-credential-fingerprint-v1\0" + ref + "\0" + kind + "\0" + secret)` 截断 16 字节的 `hmac-sha256:<hex>`，不暴露可离线验证的明文哈希。

> 兼容说明：`vela-credential-*` AAD/指纹域是 v1 密文格式的一部分；改名后继续沿用这些常量，以保证已有 `credentials.json` 密文可直接解密。新凭据包使用 `skein.credentials.v1`，读取端同时兼容旧 `vela.credentials.v1`。

**禁止**：SQLite 明文列、`~/.ssh/config` 自动解析改写、环境变量明文密码、日志/调试打印秘密。

### 3.3 内存与生命周期

- 解密后的秘密只存在于短生命周期缓冲（`Zeroizing<Vec<u8>>` 或等价包装），使用后立即清零。
- 不把秘密复制到 `String` 或可被日志宏格式化的结构；整体认证对象实现自定义 `Debug`，仅打印 `credential_ref` 与类型。
- SSH 引擎完成认证握手后尽快释放秘密；重连时重新按引用获取（用户可设置会话级缓存策略，默认不长期缓存密码）。
- 进程崩溃转储/交换分区属于平台层风险：生产构建启用最小权限、禁止明文落盘，M6 评估 `mlock`/凭据缓存超时与崩溃转储限制。

### 3.4 写入与删除

- 秘密写入入口为 `skein credential import` 的 stdin 单向读取（或未来 GUI 原生输入）；不带 `--password`/`--private-key` 参数，不把秘密放入 argv/环境变量，也不提供秘密读取 RPC。该入口面向用户本机注册，AI 不应调用。
- 写入时先校验格式与长度，生成 `credential_ref` 与公开指纹，再写保险库与元数据；任何一步失败必须回滚，不得留下“元数据存在但秘密缺失”或相反状态（语义上以保险库写入成功后再提交元数据；失败时清理临时项）。
- 删除凭据前检查引用：任意主机的 `credential_ref` 或 `proxy_credential_ref` 引用都会阻止删除（返回 `conflict`，`details.references` 列出主机 ID）；设置 `proxy.default_credential_ref` 引用也会阻止删除（`details.settings` 列出设置键）。秘密内容仍无读取接口；轮换使用 `credential.rotate`（不改变 `credential_ref`），标签修改仍使用 `credential.update`。
- 启动时清理“保险库有秘密但 SQLite 无元数据”的孤儿项；当前若元数据存在但密文缺失，读取秘密返回明确 `internal` 错误，不做静默降级。

### 3.5 轮换与迁移

以下能力已实现：

- **DEK 轮换**：`credential rotate [CRED_ID]` 轮换单条或全部凭据 DEK；解密后以新随机 DEK 重新加密，`credential_ref` 不变。支持 `--dry-run` 与幂等键。
- **KEK 轮换**：`credential rotate --kek` 生成新 KEK，逐个解封旧 DEK 后用新 KEK 重新封装（秘密密文不变，但会验证可用性并更新密码类 HMAC 指纹）。通过 `master.key.<kek_id>` 或版本化 Keychain account 实现“先写新密钥、再切密文文件、最后删旧密钥”；SQLite 指纹提交失败会回滚密文文件。
- **自动轮换**：设置 `vault.dek_rotate_interval_days`（默认 30 天）与 `vault.kek_rotate_interval_days`（默认 90 天）；设 `0` 关闭对应自动轮换。daemon 后台维护循环按周期执行到期轮换，写结构化日志，并以 actor=`daemon`、method=`credential.rotate`、`details.trigger=scheduled` 写入成功/失败审计记录（仅数量、引用与错误码，不含秘密）。
- **跨机加密迁移**：`credential export` 生成 `skein.credentials.v1` 加密包（导入兼容旧 `vela.credentials.v1`），使用用户口令 + Argon2id（64 MiB、t=3、p=1）派生 256 位密钥，再以 XChaCha20-Poly1305 加密；包内包含 KDF 参数、随机 salt/nonce、`item_count`、密文与 SHA-256 校验值，包外仅出现 `source_ref` 于密文中。口令至少 12 字符，仅从 stdin 或 `--passphrase-file` 读取，不进入 argv。默认拒绝空导出且明文超 12 MiB 限制。
- **导入语义**：`credential import-bundle` 校验 schema/KDF 上限/SHA-256/AEAD；`preserve_refs=true`（默认）保留原 `credential_ref`，目标已存在同引用返回 `conflict`；`--no-preserve-refs` 生成新引用并在结果中返回 `source_ref -> imported_ref` 映射。支持 `--dry-run` 校验与预览、幂等键重放（重放返回首次元数据/映射，不重复导入）；写入使用一次 vault 文件替换 + SQLite 批量事务，失败回滚 vault 文件；仍禁止进入 batch。
- 所有轮换/迁移操作写入审计（仅元数据、引用与数量，不写秘密或迁移口令）；`credential.export` / `credential.import_bundle` 禁止进入 batch。

## 4. 与 AI/CLI 的交互边界

### 4.1 AI 可以做什么

- 读取主机配置，获取其中的 `credential_ref`；
- 在创建/更新主机时引用已存在的 `credential_ref`；
- 触发使用该引用的连接、命令、文件传输或连通性测试（M2+），前提是用户已授权并受策略约束；
- 查看凭据元数据（`label`、`kind`、`fingerprint`）与保险库状态：`skein credential list/get/status`。

### 4.2 AI 不能做什么

- 调用 `credential import` 提交密码、私钥、口令或任意秘密字段（该入口面向用户本机登录）；
- 读取秘密字节、导出秘密、通过错误信息/日志/事件侧信道获取秘密；
- 绕过 daemon 直接访问 SQLite 或保险库文件；
- 把 `credential_ref` 当作可跨机器猜测或重用的全局秘密（它是本数据目录/本机作用域标识）。

### 4.3 授权与审计

- 使用 `credential_ref` 建立 SSH 会话属于敏感动作：`session.open` 审计记录 actor、方法、目标主机、会话 ID/类型、结果与请求 ID，但不记录秘密；主机凭据只以 `credential_ref` 形式出现在配置与元数据中。
- 未来可增加“AI 会话策略”：要求显式用户确认、限制可用凭据范围或时间段；该策略属于 daemon 内部授权层，不由 AI 自证。

## 5. 威胁模型与对策

| 威胁 | 对策 |
| --- | --- |
| 同机其他用户读取配置/令牌/数据库 | 数据目录 `0700`、令牌/Socket/数据库 `0600`、Unix peer UID 校验、IPC HMAC；Windows 命名管道使用仅当前用户 SID DACL、令牌文件使用受保护仅当前用户 ACL（Windows 原生实测），数据库文件 ACL 仍依赖数据目录 ACL（后续补齐） |
| AI/日志/崩溃报告泄露秘密 | 请求模型拒绝秘密字段；LLM 上下文中只出现 `credential_ref`；日志默认不打印参数与秘密；审计只记元数据 |
| 数据库备份泄露秘密 | 秘密信封加密，`KEK` 优先在 OS Keychain、后备 0600 文件；明文秘密永不入库 |
| 密文跨凭据挪用 | AEAD AAD 绑定 `credential_ref` 与 `kind` |
| 重放旧会话/旧请求 | IPC 每次连接新 nonce + 会话绑定；HTTP/节点协议使用短期令牌与连接级密钥；幂等键 24h TTL |
| 凭据引用被误删导致连接失败 | 删除前引用计数检查；运行中会话持有已解析引用并审计 |
| OS Keychain 不可用 | `auto` 回退到 0600 主密钥 + 信封加密文件并记录状态；显式 `SKEIN_VAULT_BACKEND=os_keychain`（旧 `VELA_VAULT_BACKEND` 为 deprecated 回退）时返回 `unavailable`，绝不降级为明文 |
| 内存转储/交换泄露 | 短生命周期 `Zeroizing`、尽快释放、生产环境限制转储与评估 `mlock` |
| 主机密钥伪造（MITM） | 已实现 known_hosts 校验（默认 TOFU）+ `host_key_pin` + strict/insecure 策略；M6 已实现 `@cert-authority`/`@revoked` 主机证书 CA 校验（主体/有效期/CA 签名/critical options） |

## 6. 接口与代码映射

| 位置 | 当前内容 | 后续 |
| --- | --- | --- |
| `skein-types::ids::CredentialRef` | 严格格式与序列化 | 保持兼容 |
| `skein-types::model::{HostCreate,HostPatch,Host}` | 仅 `credential_ref` 字段；拒绝未知秘密字段 | 无秘密字段 |
| `skein-store::credentials` | `credentials` 元数据表 CRUD、主机引用查询 | 保留 |
| `skein-daemon::vault::Vault` | OS Keychain 优先 + 信封加密文件后备、AAD 绑定、原子写入、0600 校验、DEK/KEK 轮换、自动到期轮换、Argon2id 加密迁移包 | 真实 OS Keychain 轮换桌面实测 |
| `skein-core::HostService` | 校验 `credential_ref` 存在与 `ssh_password`/`ssh_private_key` 类型兼容 | 代理凭据类型在代理功能落地时启用 |
| `skein-cli` | `credential status/list/get/import/update/delete/rotate/export/import-bundle`；秘密与迁移口令只从 stdin 或文件写入，输出仅元数据/密文包 | 保持无秘密读取 |
| `skein-gui` | 凭据管理页：掩码单向导入、元数据列表、引用检查、标签修改、冲突保护删除、DEK/KEK 轮换、加密迁移包导出/演练/导入 | 不提供秘密读取 |

## 7. 当前已知限制

1. OS Keychain 路径已实现并在 Linux 无 D-Bus 环境下走加密文件后备；真实桌面 Keychain/Secret Service 尚未在 CI 桌面环境端到端验证。
2. DEK/KEK 手工与自动轮换、跨机加密迁移已在加密文件后端通过单测与 CLI 端到端测试；真实 OS Keychain 后端的版本化账号轮换尚未在桌面环境实测。迁移包是一次性口令文件，不提供在线钥匙托管或自动合并同引用冲突。
3. 加密文件后备的主密钥位于同一数据目录的 0600 文件；它抵御数据库/单文件泄露与普通权限隔离，但不抵御已完全控制同用户文件系统的攻击者。
4. 私有内存清零覆盖 daemon 的明文缓冲与认证对象；IPC 请求 `Value` 的临时副本由常规分配器回收，生产强化可进一步引入受限分配器/`mlock`。
