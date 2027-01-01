# zaook

模块化单机服务器运维面板。将 zaook 安装在一台 Linux 服务器上即可通过浏览器管理整台机器：核心是轻量底座，其上以「应用中心」统一管理内置面板应用、系统软件（APT + systemd）、Docker 应用与第三方插件。

## 项目状态

当前版本 **`0.1.3`**（见 `Cargo.toml`）。支持 Debian 12/13 与 Ubuntu 24.04，目标环境为 1C1G 低配 VPS；后端 Rust（tokio + axum + rusqlite），前端 NSH 0.12.0 纯 Rust WASM，前端资源经 `rust-embed` 内嵌为单二进制交付。历史实测见 [性能与稳定性基线](docs/performance.md)。

## 功能一览

### 应用中心（统一入口）

- **三类应用 + 插件**：内置面板应用（`panel.*`）、系统软件（`sys.*`，受控 APT 配方 + systemd）、Docker 应用（`docker.*`，含与系统配方共存的双模应用）与第三方插件（`plugin.*`）统一在同一目录，支持搜索、分类与部署方式筛选。
- **Plan → Apply**：内置应用启停、系统软件安装与容器部署等操作先生成执行计划，确认后提交后台任务并记录步骤与审计信息。
- **模块开关**：文件管理和系统运维属于不可停用的核心。新装时 `agents` 和 `sample` 默认关闭，其余内置模块默认启用。可通过场景预设调整可选应用。
- **系统软件配方**：Nginx、Caddy、Redis、MariaDB、PostgreSQL、Fail2ban、Docker Engine；`apt-get install --no-install-recommends` + `systemctl enable --now`，卸载保留配置与数据。
- **Docker 应用模板**：Uptime Kuma、ntfy、Gitea、FreshRSS、MySQL 及双模的 Nginx / Caddy / Redis / MariaDB / PostgreSQL；固定镜像 tag、默认仅绑定 `127.0.0.1`、实例目录持久化、内存上限与 `io.zaook.*` 归属标签。
- **第三方插件运行时**：`manifest.toml` + 独立子进程 + stdin/stdout JSON-RPC（`health` / `ui` / `action`），能力白名单默认拒绝；插件 UI 由宿主按声明式 Schema 渲染，不注入插件前端代码。参见 [插件规范](docs/plugin-spec.md)。
- **目录视觉**：应用卡片使用内置真实品牌图标，并移除风险等级标签以保持列表简洁清晰。

### 系统监控与告警

- CPU / 内存 / 磁盘 / 网络实时指标（WebSocket 推送）与 60 点趋势图
- GPU 只读监控通过 `nvidia-smi` 或 `rocm-smi` 按设备展示利用率、显存用量、温度和功耗。
- 历史区间查询（1h / 6h / 24h）、每核心频率与历史帧快照（含当时最忙进程）
- 阈值告警与持续越限规则（CPU / 内存 / 磁盘），支持恢复通知与重复间隔
- 9 类告警通知渠道：Webhook、Telegram、钉钉、飞书、企业微信、ntfy、Gotify、Bark、Server 酱
- 告警通知事件历史与测试发送

### 进程、端口与系统运维

- 进程列表、批量终止 / 强杀、搜索与排序；进程详情（命令行、环境变量、FD、线程、Maps / Smaps 摘要）
- renice（−20..19）与 CPU 亲和核心设置
- 端口监听与连接明细、按连接断开、文件被占用进程查询
- systemd 服务列表、启停 / 重启 / 重载、journald 日志、Unit 在线编辑（备份与回滚）
- Crontab 可视化与原文编辑、校验与启停

### 文件管理与磁盘分析

- 双栏 / Miller 列式文件浏览、每目录列宽记忆、照片墙与 Quick Look
- 标签页、拖拽移动、全局搜索、批量重命名、右键复制路径
- 在线文本编辑器（Ctrl+S 保存）与 SHA-256 冲突保护
- 暂存架批量复制 / 移动 / 打包 / 删除
- 磁盘空间扫描、Treemap 交互与清理建议（可释放空间）
- 扫描清理先移入同盘隔离区，支持恢复与过期清除。普通文件删除仍为永久删除。

### 网页终端

- 多标签 / 左右分屏 PTY 终端，支持广播输入与 Docker 容器终端
- 经典工作区支持多标签拖动排序与左右分屏；从「系统 → 终端」打开终端页
- 命令历史模糊过滤、代码片段、录制与回放
- 终端设置（字号 12–20px、回滚缓冲 1000–20000 行、光标闪烁）并本地持久化
- 查找历史、可读性抽屉（关键词计数与匹配行、URL / IP / 压缩包提取）、大输出分批写入保护

### 网络与防火墙

- 接口、路由表、连接列表与实时流量
- firewalld 区域切换、服务管理、端口 / 富规则 / 服务规则增删与区域作用域
- UFW 状态查看与规则管理
- 原生 nftables 自管入站规则、Docker 映射端口卫士（按宿主机端口与来源网段限制 Docker 网桥 DNAT 转发，均为运行时规则）
- Fail2ban Jail 状态查看、封禁/解封/重载（受防误锁保护）；基于独立 `inet zaook_geoip` 表的 GeoIP 地区访问控制与网段库导入

### Docker 管理

- 容器按 Compose 项目分组与生命周期控制、实时日志流、进入容器终端
- 镜像 / 网络 / 数据卷管理与清理
- Compose 文件在线编辑（YAML 校验、Diff 预览、历史备份回滚）

### 多用户与安全

- 三种内置角色：`admin`（管理员）、`operator`（运维）、`viewer`（只读），服务端统一路由权限矩阵与 WebSocket 权限校验
- TOTP 两步验证（RFC 6238，6 位 / 30 秒），登录二次校验、设置页开启与关闭
- 用户管理（创建、角色调整、重置密码、删除），防自降级 / 自删除 / 删除最后管理员
- Argon2 密码哈希、登录限流、CSRF 校验、会话管理与会话踢出
- 面板安全入口和 IPv4 / IPv6 白名单，保存时校验当前来源；反代部署请先设置 [可信代理](docs/deployment.md#45-security)，误锁可用 `reset-access` 恢复
- 非管理员用户资源作用域（网站/容器/数据库/服务/文件路径，按类型限制 `read` / `manage`）
- 数据库实例密码与 TOTP 密钥加密存储；Agent 子进程清洗面板环境并施加 CPU/内存/文件大小/句柄上限，超时与中断终止整个进程组
- 外部认证：OIDC（PKCE + 一次性 state）与 LDAP（纯 Rust LDAPv3，含连接测试），密钥加密存储且不回显
- 审计日志覆盖登录、用户、设置、应用、进程、服务、计划任务、模块、Docker、通知等操作并脱敏

### 运维体验

- 后台任务中心：磁盘扫描、备份、上传、打包解压、镜像拉取、应用部署等统一展示进度 / 取消 / 清理；重启后保留中断记录并释放未完成占用
- 文件管理：普通删除进入本地回收站（可恢复、设保留期限、独立确认永久清理，跨设备文件以复制校验方式安全移入）；上传显示真实字节进度、支持取消与同名覆盖二次确认
- 首次上线检查清单：概览页核验 HTTPS、首次备份、通知渠道和应用场景，进度持久化，可暂隐后重新打开
- 系统日志：按时间范围（近 15 分 / 1 小时 / 24 小时）、systemd 单元、级别与关键词查询；终端短时断线自动重连，超时回收
- 全局命令面板（Ctrl/⌘+K）与 Toast 提示
- 默认经典侧栏面板；保留实验性 WebOS 桌面模式（顶栏账户菜单中的「桌面实验模式」显式开启）
- 浅色 / 深色 / 跟随系统主题；全局简约统一的紧凑界面风格

### 网站、数据与安全服务模块

- **应用与数据**：网站管理、证书管理（自签、ACME HTTP-01 / DNS-01，支持 Cloudflare 与 Webhook DNS 凭据）、数据库管理（MySQL / PostgreSQL / SQLite）、FTP / SFTP 和 Docker。
- **工作区 → 邮局**：展开后可直接进入收件箱、草稿箱、发件队列、已发送、垃圾箱、账号管理或本机邮局（Postfix / Dovecot 虚拟域名管理）。
- **聚合邮箱**：多账号 IMAP / SMTP 接入、常用邮箱供应商预设、文件夹与邮件列表、全文搜索、已读/星标/删除、纯文本读信、附件下载与发送、草稿自动保存、10 秒撤销发送与发件队列重试；调试构建可通过 `ZAOOK_MAIL_FIXTURES=1` 启用确定性虚拟数据。
- **安全与维护**：「安全 → 网络与防火墙」合并网络概览与防火墙管理，SSH 管理单列；「维护 → 日志」在系统日志与审计日志之间切换。
- **备份与恢复**：按系统、网站或数据库分别备份；支持配置 S3 / WebDAV 远程备份目标（凭据加密存储、连通性测试、归档上传与远程拉取）。系统快照不包含主密钥和站点文件；请[单独保管原主密钥并演练恢复](docs/deployment.md#7-备份恢复与自检)。
- **恢复演练**：在隔离目录检查归档并生成报告；定时演练跟随同类型最新归档，健康中心按系统 / 站点 / 数据库汇总最近成功备份、远程副本与演练结果。MySQL、PostgreSQL 只校验备份文件，不执行真实导入。

### 枢纽中心：服务账号与运维 Bot

- **健康中心**：按权限汇总服务器、磁盘、服务及依赖、网站、备份、证书、容器、应用与账号状态。
- **资源中心与站内通知**：跨模块搜索、近 31 天运维日报、个人订阅，顶栏铃铛提示新审批、巡检和到期提醒。「服务器」标签支持按分组和状态筛选 SSH 节点、手动或定时只读巡检、查看最近 20 次指标趋势，健康中心汇总节点状态，节点异常或恢复时发送站内通知。
- **服务账号**：按用户管理多个 Cloudflare、邮箱、Muse、其他 Bot 和模型账号，支持额度周期、到期时间、资源范围与检查历史；凭据加密且永不回显。
- **连接器与工具清单**：统一声明只读、写入、敏感写入工具及所需权限和审批策略。
- **运维 Bot**：独立身份、会话、记忆、内部 Webhook、运行时间线与工具证据；固定流程包括日常巡检、服务诊断和备份检查。
- **外部渠道**：审核后向 Telegram、飞书、Slack 发送单条通知摘要；查看 GitHub 仓库摘要或导入 MCP 工具目录。
- **内置只读 MCP Server**：通过 `POST /api/v1/mcp` 与 scope 化 API Key 向 Claude / Cursor / VS Code 等客户端开放只读诊断工具并记录全量审计，详见 [MCP Server 指南](docs/mcp-server.md)。
- **审批中心**：模型分享与受控写操作逐次审批、参数绑定、过期失效与审计。

### 多 Agent 协作工作台

- **入口与开关**：先在「平台 → 应用中心」启用 `panel.agents`，再展开「工作区 → Agent」，在「Agent 设置」开启 `agents.enabled`。两个开关默认均关闭。
- **房间与隔离**：每个 Room 对应独立 Git worktree 与分支，支持仓库白名单、Room 成员与模型配置、文件所有权声明、工作树状态/差异查看与清理。
- **协作机制**：消息流（WebSocket）、`@mention` 接力、`#` 并行委派、`@!` 插话、`[[NO_REPLY]]` 静默、共享记忆与交接上下文打包。
- **供应商适配**：Antigravity、OMP 与 Codex CLI，部署前需在服务运行环境中配置并验证所选 CLI。
- **合并门禁**：按目标分支串行合并队列，运行仓库门禁命令（默认 `bash scripts/check.sh`）；通过后自动 `--no-ff` 合并，失败自动回滚并通知，可切换人工审批、驳回或重试。

## 技术栈

**后端**

- Rust `1.101.0`（Edition 2024）+ `tokio` + `axum`
- `rusqlite`（bundled SQLite，WAL 模式；单一 schema 快照 `SCHEMA_EPOCH=2`，旧库启动时归档并重建，不维护兼容迁移）
- `tracing` / `rust-i18n` / `portable-pty` / `argon2` / `ureq` / `libc`

**前端**

- 纯 Rust [longbridge/nsh](https://github.com/longbridge/nsh) `0.12.0`（编译为 WASM 静态产物，由后端 `rust-embed` 内嵌进单二进制，无 Node/React/TSX 业务代码）

## 目录结构

```text
crates/
  zaook-server/          后端服务（axum HTTP/WS API + 内嵌前端静态资源）
    src/apps/            统一应用中心（目录/计划/执行/APT/Docker/插件）
    src/website/         Nginx 网站管理模块
    src/certificate/     TLS 证书管理模块
    src/docker/          Docker 与 Compose 后端模块
    src/files/           文件操作后端模块
    src/metrics/         指标、历史与告警
    src/rbac.rs          多用户角色与权限矩阵
    src/secret.rs        AES-256-GCM 凭据加密共享底座
    src/database.rs      数据库管理模块
    src/mail.rs          本机邮局管理（Postfix/Dovecot 虚拟域名）
    src/mailagg/         聚合邮箱领域服务（IMAP/SMTP、同步、发件队列、虚拟后端）
    src/agents/          多 Agent 工作台（适配器、worktree、合并队列、编排）
    src/alert.rs         告警规则引擎与通知渠道
    src/ftp.rs           FTP 管理模块
    src/firewall.rs      防火墙管理模块
    src/ssh.rs           SSH 配置与公钥管理模块
    src/syslog.rs        系统日志查询模块
    src/backup_center.rs 备份中心模块
    src/toolbox.rs       系统工具箱模块
    assets/plugins/      内置示例插件
    locales/             后端国际化文案
  zaook-web/             前端应用（NSH 纯 Rust Web / WASM）
    src/apps_ui.rs       应用中心界面
    src/app_icons.rs     应用中心内置品牌图标
    src/ui_layout.rs     统一页面骨架与布局原语
    src/agents_ui.rs     多 Agent 协作页面（房间、成员、消息流、审批与交接）
    src/mail_ui/         邮局与聚合邮箱界面（mail_ui/aggregator.rs）
    src/desktop_ui/      WebOS 桌面模式界面（实验性）
    src/docker_ui/       Docker 管理界面
    src/files_ui/        文件管理与磁盘分析界面
    src/terminal_ui/     Web 终端界面
    locales/             前端国际化文案
docs/
  usage.md               面板使用指南与常见问题
  deployment.md          生产安装、配置、备份恢复与运维指南
  app-center-design.md   应用中心架构与产品设计
  architecture.md        架构与模块化说明
  plugin-spec.md         第三方插件规范
  external-module-spec.md 外部进程模块规范（v2）
  ui-spec.md             前端 UI 规范
  performance.md         性能与稳定性基线
  security-audit.md      安全自查报告
packaging/               systemd 单元文件与示例配置（zaook.service、config.example.toml）
scripts/                 安装/升级/卸载、发布打包与 WSL 开发辅助脚本
.github/                 CI 构建与发布工作流
```

## 安装与部署

zaook 以单个可执行文件交付，前端静态资源由 `rust-embed` 内嵌。数据库采用单一 schema 快照（当前 `SCHEMA_EPOCH=2`），不维护旧版本迁移链；启动遇到旧库或结构不完整的库会将其与 WAL 文件归档后直接从当前快照重建。也可手动运行 `zaook-server db reset --yes` 归档并重建。

支持两种安装方式：

- **在线安装**：在目标服务器上执行安装脚本，直接获取发布产物并注册 systemd 服务。
- **离线安装**：下载对应架构的离线发布包，在无外网环境中解压安装。

完整的安装步骤、配置项说明、备份恢复与日常运维请见 [部署与运维指南](docs/deployment.md)。`packaging/` 目录提供 systemd 单元文件 `zaook.service` 与示例配置 `config.example.toml`。

## 开发环境

推荐在 Linux（WSL / Debian / Ubuntu）中进行开发与构建。

### 依赖

| 组件 | 版本 / 说明 |
| --- | --- |
| Rust | `1.101.0`（见 `rust-toolchain.toml`），目标 `wasm32-unknown-unknown` |
| nsh | `0.12.0` |
| wasm-bindgen-cli | `0.2.131` |
| LLVM | 提供 `clang`、`llvm-ar` |
| Cargo | 使用 [huacnlee/cargo](https://github.com/huacnlee/cargo)，并设置 `CARGO_FORK_AUTO_UPDATE=0` |

NSH 的使用方式可参考 [NSH 文档](https://nsh.dev/llms.txt)。

### 构建与运行

前端产物编译后需拷贝到 `crates/zaook-server/dist/`（并清理该目录下的 `.br` / `.gz` 压缩文件），再由后端内嵌并提供服务：

```bash
# 1. 打包前端（输出到 .nsh/out/zaook）
nsh package crates/zaook-web --target web

# 2. 把前端产物放进 rust-embed 目录并清理预压缩文件
cp -r .nsh/out/zaook/* crates/zaook-server/dist/
find crates/zaook-server/dist -type f \( -name '*.br' -o -name '*.gz' \) -delete
cargo run --release -p zaook-server
```

前端热更新开发：

```bash
nsh run --target web --port 8790 --auto-reload crates/zaook-web
```

### WSL 开发与统一校验

在 WSL2 开发环境中，仓库主副本位于 `/root/zaook`，推荐使用以下脚本：

```bash
# 启动并复用常驻 systemd 服务（zaook-dev-server 8080、zaook-dev-nsh 8791、nginx 8790）
# 脚本会等待 8080 health ok 且 8791/8790 返回 200（跳过 nsh 编译过渡期的 502）
bash /root/zaook/scripts/wsl-dev.sh [--no-sync] [--restart-nsh]

# 单向同步源码镜像：WSL /root/zaook -> Windows /mnt/e/ROOT/zaook
# 严格保护 Windows 侧的 zaook-*.md 参考文档与 .workbuddy/
bash /root/zaook/scripts/wsl-sync.sh [--dry-run]

# 统一 6 项校验门禁（fmt、双端 --lib 单测、wasm check、双端 clippy -D warnings）
bash /root/zaook/scripts/check.sh
```

> **提示**：从 Windows 通过 UNC 路径（`\\wsl.localhost\Ubuntu\root\zaook\...`）直接修改前端文件不会触发 WSL `inotify`，若热更新未生效，请执行 `systemctl restart zaook-dev-nsh` 或 `bash /root/zaook/scripts/wsl-dev.sh --no-sync --restart-nsh`。

### 测试与检查

推荐直接运行 `bash /root/zaook/scripts/check.sh`（分阶段输出耗时与独立退出码），也可手动执行等价命令：

```bash
cargo fmt --all -- --check
cargo test --locked -p zaook-web --lib
cargo test --locked -p zaook-server --lib
cargo check --locked -p zaook-web --lib --target wasm32-unknown-unknown
cargo clippy --locked -p zaook-web --lib --target wasm32-unknown-unknown -- -D warnings
cargo clippy --locked -p zaook-server --all-targets -- -D warnings
```

### 发布打包

```bash
bash scripts/build-release.sh --portable  # 与 CI 一致，需 Docker；本机开发可省略 --portable
```

## 文档

- [使用指南](docs/usage.md)
- [MCP Server 指南](docs/mcp-server.md)
- [部署与运维指南](docs/deployment.md)
- [应用中心设计](docs/app-center-design.md)
- [插件规范](docs/plugin-spec.md)
- [架构与模块化说明](docs/architecture.md)
- [前端 UI 规范](docs/ui-spec.md)
- [外部进程模块规范（v2）](docs/external-module-spec.md)
- [性能与稳定性基线](docs/performance.md)
- [安全自查报告](docs/security-audit.md)
- [NSH 文档](https://nsh.dev/llms.txt)
