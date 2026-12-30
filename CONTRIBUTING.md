# 贡献指南

Skein 采用单一 Cargo workspace 组织 Rust 后端、网络核心、CLI、Agent、Server 与 Tauri 桌面客户端。参与开发前请先完整克隆仓库，保留目录与相对路径。

## 开发环境

| 依赖 | 说明 |
| --- | --- |
| Rust | 稳定工具链；workspace 最低支持 `rust-version = "1.92"` |
| Node.js / npm | Node.js 24 与 npm，用于构建和测试桌面前端 |
| Windows | Visual Studio 2022 / Build Tools（MSVC）与 Windows SDK |
| Linux | `build-essential`、`pkg-config`、`libssl-dev`、`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`librsvg2-dev`、`libayatana-appindicator3-dev`、`libxdo-dev` |
| 打包 | Linux 需要 `dpkg-deb` 与 `tar`；Windows 打包需要 Tauri CLI 2 |

Skein 仅支持 Windows 与 Linux，不支持 macOS。

首次安装前端依赖：

```bash
npm ci --prefix crates/skein-gui/frontend
```

## 本地运行

构建前端与 Rust workspace：

```bash
npm run build --prefix crates/skein-gui/frontend
cargo build --workspace
```

分别启动守护进程与桌面客户端：

```bash
./target/debug/skein-daemon --data-dir /tmp/skein-dev
SKEIN_DATA_DIR=/tmp/skein-dev ./target/debug/skein-gui
```

也可以在另一个终端中通过 CLI 操作同一守护进程：

```bash
target/debug/skein --data-dir /tmp/skein-dev --json health
```

Windows 下可执行文件位于 `target\debug\`，并使用对应的 `.exe` 扩展名。测试数据应放在系统临时目录或用户数据目录，不要提交到仓库。

## 修改与验证

提交前按改动范围运行相关检查：

```bash
# 前端
npm test --prefix crates/skein-gui/frontend
npm run typecheck --prefix crates/skein-gui/frontend
npm run build --prefix crates/skein-gui/frontend

# Rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

注意以下约束：

- 修改协议、持久化迁移、凭据模型、权限边界或平台行为时，同步更新对应文档与测试。
- 已发布的 SQLite 迁移文件具有固定校验和，不要修改其字节内容；确需调整时请先讨论兼容与升级方案。
- 不要提交真实主机地址、SSH 私钥、密码、访问令牌、数据库、日志、采集数据、构建产物或机器相关路径。
- 前端的用户可见文案应同时更新中文与英文，并保持键盘可达性与浅色/深色主题对比度。
- 新功能若只在自动化测试或单一平台验证过，请在文档中如实写明验证范围。
- 提交信息请说明改了什么以及为什么；一项独立修改尽量对应一个聚焦的提交。

## 提交问题与 Pull Request

- Bug 报告使用仓库的 [Bug 报告模板](.github/ISSUE_TEMPLATE/bug_report.yml)，并尽量提供版本、操作系统、复现步骤与脱敏日志。
- 功能建议使用 [功能建议模板](.github/ISSUE_TEMPLATE/feature_request.yml)。
- Pull Request 请按 [模板](.github/PULL_REQUEST_TEMPLATE.md) 填写修改内容、验证命令和平台范围。
- 涉及安全漏洞时不要创建公开 Issue，请按 [SECURITY.md](SECURITY.md) 提交私密报告。

## 许可证

Skein 采用 **MIT OR Apache-2.0** 双许可证。除非你明确声明不同，提交到本仓库的贡献将按相同的双许可证授权。
