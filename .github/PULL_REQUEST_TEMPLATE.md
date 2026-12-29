## 修改内容

请简要说明改了什么以及为什么。

## 验证

- [ ] 前端：`npm test --prefix crates/skein-gui/frontend`
- [ ] 前端：`npm run typecheck --prefix crates/skein-gui/frontend`
- [ ] 前端：`npm run build --prefix crates/skein-gui/frontend`
- [ ] Rust：`cargo fmt --all -- --check`
- [ ] Rust：`cargo clippy --workspace --all-targets -- -D warnings`
- [ ] Rust：`cargo test --workspace`
- [ ] 文档或截图已同步更新（如适用）

## 平台与兼容性

- [ ] 已说明实际验证的操作系统、架构与运行环境
- [ ] 涉及协议、数据库迁移、配置或错误码时，已说明兼容性与升级影响
- [ ] 新功能未在全部平台验证时，已在文档中如实标注

## 安全与隐私

- [ ] 不包含真实凭据、私钥、令牌、主机地址、数据库、日志或机器相关路径
- [ ] 未在公开 PR 中披露未修复的安全漏洞；漏洞已按 `SECURITY.md` 私下报告
