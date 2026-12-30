# Skein 文档

本目录收录 Skein 的架构、协议、安装、使用、部署、安全与运维文档。文档中的“已实现”表示仓库内存在对应代码与验证；“尚未验证”或“限制”会明确标注，不把模板、脚本或 CI 配置等同于实机验收。

## 使用与安装

- [安装、启动与卸载](installation.md)：各平台安装方式、数据目录、系统服务、自启、升级与卸载。
- [CLI 与 AI 操作指南](cli-ai-guide.md)：命令行快速上手、JSON、资源 ID、错误码、operation、事件、dry-run 与幂等。
- [本地 CLI 契约](cli-contract.md)：完整命令树、输入输出、退出码与调用约束。
- [备份与恢复](backup-restore.md)：在线备份、校验、恢复与回滚。
- [故障排查](troubleshooting.md)：守护进程、服务、SSH、终端、SFTP 与网络问题排查。
- [更新方案](updates.md)：可选、默认关闭的签名更新清单与回滚流程。

## 架构与契约

- [总体架构](architecture.md)：进程拓扑、模块边界、数据流与不变量。
- [本地 IPC 契约](ipc-contract.md)：Socket / Named Pipe、帧格式、双向认证、事件与方法列表。
- [事件重放与恢复](event-replay.md)：事件分类、游标、保留策略、缺口检测与快照回退。
- [数据模型](data-model.md)：SQLite schema、迁移机制、事务与幂等约束。
- [凭据模型](credential-model.md)：保险库架构、`credential_ref`、秘密隔离与威胁模型。

## 网络与远程访问

- [虚拟局域网与 P2P 内网穿透边界](network-boundaries.md)：网卡、路由、服务转发与目标节点代理的职责边界。
- [节点、协调与中继协议](agent-relay-protocol.md)：节点身份、准入、QUIC、打洞、中继、端到端加密与配额。
- [跨平台兼容性](platform-compatibility.md)：Windows 与 Linux 的支持范围与已/未验证项（不支持 macOS）。

## 部署、安全与发布

- [自部署与运维手册](deployment.md)：单实例快速启动、多实例弱状态、Redis/etcd、热加载、灰度、排水、证书轮换、Compose 与 K8s。
- [安全与可观测性](security-observability.md)：威胁模型、IPC 安全、凭据脱敏、审计、Prometheus、OTLP 与发布检查清单。
- [压力与故障演练记录](operations/benchmarks.md)：本地回环环境下的中继、故障切换与配额结果，以及未验证项。
- [发布与打包流程](release-process.md)：Linux / Windows 最终 Release 资产清单、打包与 `SHA256SUMS`（不支持 macOS）。
- [第三方许可证](../THIRD_PARTY_LICENSES.md) 与 [CycloneDX SBOM](../sbom.cdx.json)。

## 仓库级文件

- [贡献指南](../CONTRIBUTING.md)
- [安全政策](../SECURITY.md)
- [更新日志](../CHANGELOG.md)
- [MIT License](../LICENSE-MIT)
- [Apache License 2.0](../LICENSE-APACHE)
