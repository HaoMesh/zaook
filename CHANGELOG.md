# 更新日志

版本号规则：当前处于 `0.1.x` 开发阶段，版本号从 `0.1.0` 起步；之后每个任务/迭代只递增第三位（`0.1.1`、`0.1.2`……），不主动升到 `0.2.0` 及以上。

## 0.1.2 — 仓库整理与版本统一

- **版本统一**：`Cargo.toml` / `Cargo.lock` / `crates/zaook-web/nsh.json` / `README.md` / `docs/` 全部对齐到 `0.1.2`；修正 `nsh.json` 版本仍停留在 `0.1.0` 的偏差。
- **仓库整理**：清理文档中残留的旧版本号（`0.0.7` / `0.0.24` / `0.5.2` / `1.0.6` / `0.0.54`）；README 数据库迁移版本由 9 更正为 12，并补全 `architecture.md` 与 `ui-spec.md` 文档索引；`crates/zaook-web/README.md` 由 NSH 模板改为项目说明；原生入口窗口标题与 `app_id` 对齐为 `zaook` / `com.zaook.panel`。

## 0.1.1 — 全新安装默认启用全部内置应用

- **默认启用**：全新安装（模块状态为空）时默认启用核心模块与全部内置应用（`monitor` / `ops` / `files` / `terminal` / `network` / `docker` / `website` / `certificate` / `database` / `mail` / `ssh` / `firewall` / `syslog`），仅示例模块 `sample` 保持默认停用；各内置应用的 `default_enabled` 统一为 `true`，`ModuleRegistry::new` 全新安装分支改为按 `descriptor.core || descriptor.default_enabled` 初始化。
- **文档**：README、应用中心设计、性能基线中「新装仅启用核心」的描述同步为默认启用全部内置应用。
- **测试**：更新内置应用默认状态与模块门禁相关用例（先停用再验证 `module_disabled` 拦截）；后端 325 项通过（1 项 `ops_batch_actions_validate_details_and_port_routes` 为依赖系统权限的环境相关用例，非 root 下 `nice` PID 1 返回 403）。

## 0.1.0 — 初始版本

- **核心底座**：模块化单机服务器运维面板；后端 Rust（tokio + axum + rusqlite），前端 NSH 0.11.1 纯 Rust WASM，前端资源经 `rust-embed` 内嵌为单二进制交付。核心模块包含概览、认证（Argon2、TOTP、多用户 RBAC、会话管理）、审计日志与系统设置；首次启动通过引导创建管理员。
- **应用中心**：内置面板应用（`panel.*`）、系统软件（`sys.*`，APT + systemd 配方）、Docker 应用（`docker.*`，含双模应用）与第三方插件（`plugin.*`）统一目录；Plan → Apply 计划执行、后台任务、幂等键与审计；内置应用按需启用与场景预设。
- **系统运维**：系统监控（实时指标、历史趋势、阈值告警与 9 类通知渠道）、进程 / 端口 / 服务 / 计划任务、文件管理、Web 终端、网络管理、Docker 管理。
- **服务模块**：网站管理（Nginx 站点）、证书管理（TLS 扫描与自签）、数据库管理（MySQL / PostgreSQL / SQLite）、邮局管理（Postfix / Dovecot 虚拟域名与邮箱）、防火墙管理（UFW / firewalld）、SSH 管理（sshd_config 校验回滚与授权公钥）、系统日志（journald 与 /var/log 查询）。
- **界面**：固定顶栏、顶部工作区标签栏（分屏 / 底部终端）、桌面实验模式、明暗主题、zh-CN 文案。
- **开发环境**：后端为 debug 构建时，登录页在任意访问地址显示开发凭据提示与「一键登录」（默认账号 `admin` / `passw0rd!`）；release 构建仅在本地主机名（`127.0.0.1` / `localhost`）下显示。
