# 更新日志

版本号规则：当前处于 `0.1.x` 开发阶段，版本号从 `0.1.0` 起步；之后每个任务/迭代只递增第三位（`0.1.1`、`0.1.2`……），不主动升到 `0.2.0` 及以上。

## 0.1.3 — 2026-12-30

- **P4 证书与告警**：内置 ACME（HTTP-01 / DNS-01、Cloudflare / Webhook、自动续签与账户密钥加密）；告警静默时段、每日发送上限、历史采样导出（CSV/JSON）与采样周期/保留天数配置。
- **P4 防火墙与访问**：Docker 映射端口卫士（独立 `inet zaook_docker_guard` 表）、原生 nftables 自管规则（`inet zaook_filter`）、Fail2ban 可视化管理、GeoIP 地区访问控制（`inet zaook_geoip`）；面板安全入口、IPv4/IPv6 白名单、可信代理与 `reset-access` 恢复命令。
- **P4 权限与认证**：用户资源作用域（网站/容器/数据库/服务/文件路径，`read`/`manage`）并在路由与列表强制执行；OIDC（PKCE）与 LDAP 外部认证，密钥经 `SecretStore` 加密。
- **P5 安全与稳定性**：数据库实例密码、TOTP 密钥、告警渠道 SMTP 密码/Webhook URL 与旧版通知配置 token/URL 均采用 AES-256-GCM 加密存储并自动迁移旧明文；审计脱敏覆盖凭据、口令短语、签名与 Bearer；Agent 子进程隔离（环境清洗、RLIMIT 资源上限、独立进程组终止）；WebSocket 自定义角色/API Key 权限修复；数据库迁移事务、备份恢复与回滚快照回归；1 核 60 秒长稳压测常驻内存约 51 MB。
- **P4 作用域补齐**：Docker 镜像/网络/卷/Compose 项目列表按资源过滤，Compose 文件读写、差异、回滚与创建按项目作用域校验，镜像/网络/卷删除按具体资源 ID 校验。
- **P5/P6 兼容性与交付**：提供在 Debian 12 基线环境构建的可移植发布二进制，验证 Debian 12/13、Ubuntu 24.04 运行；统一页面布局、主题/窄屏适配、四步首次引导、在线/离线安装升级脚本与使用/部署文档同步。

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
