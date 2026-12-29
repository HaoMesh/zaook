# zaook 统一应用中心架构与产品设计方案

> 适用基线：zaook 0.1.2+（Rust 1.101 / Edition 2024，Axum + SQLite + NSH 0.11.1 纯 Rust WASM 单二进制）
> 目标环境：Debian 12/13、Ubuntu 24.04，1C1G 低配 VPS，面板常驻内存目标 RSS < 100 MB。

---

## 一、总体设计结论

将 zaook 从「预装全部功能的运维面板」演进为：

> **轻量核心底座 + 按需启用的面板应用 + 按需安装的系统软件 + 按需部署的容器应用 + 可演进的第三方插件生态。**

**核心架构原则：统一产品入口、应用描述、依赖解析、任务调度与状态展示，严格隔离底层执行语义与安全边界。**

| 决策项 | 方案 |
|---|---|
| 应用中心 | 核心基础设施，始终可用，替代原「模块中心」（保留 `/#/modules` 兼容入口） |
| 现有非核心模块 | 全部作为内置面板应用（`panel.<module_id>`）纳入应用中心 |
| 新安装默认状态 | 默认启用核心与全部内置应用（示例模块 `sample` 除外），可通过 Profile 切换启用集合 |
| 已安装用户升级 | 完整保留原有 `module_states` 启用状态，零破坏迁移 |
| 双模应用 | 单一应用条目 + 多个部署方案（`Apt` / `Docker`），不拆分为重复条目 |
| 驱动模型 | 固定枚举分派：`BuiltinDriver` / `AptDriver` / `DockerDriver`，V1 预留 `Plugin` 契约位 |
| 变更协议 | 统一两阶段 `Plan -> Apply` + 幂等键，复用现有 `tasks.rs` 追踪进度与日志 |
| 状态存储 | 官方目录编译期 `rust-embed` 内置，SQLite 仅存实例、资源归属、计划与操作记录 |
| 前端架构 | NSH 0.11.1 纯 Rust WASM，新增 `apps_ui/`，**严格禁止修改 `files_ui/**`** |

---

## 二、统一领域模型与状态体系

### 2.1 四类部署驱动（V1–V3 落地前三类，V4 开放插件）

| 维度 | 内置面板应用（Builtin） | 系统软件（Apt） | Docker 应用（Docker） | 外部插件（Plugin，V4 预留） |
|---|---|---|---|---|
| 标签 | 内置功能 | 系统安装 | Docker 部署 | 扩展插件 |
| 示例 | 文件管理、网页终端、容器管理 | Nginx、Redis、Fail2ban、Docker Engine | Uptime Kuma、Gitea、双模容器版 | 第三方运维/监控/业务插件 |
| 来源 | 编译进 zaook 单二进制 | 受控 APT 仓库 + systemd | 受控镜像 / Compose 模板 | `.zpkg` 归档（`manifest.toml` + 可执行体） |
| 获取 / 移除 | 启用 / 停用 | 安装 / 卸载（默认保留数据） | 部署 / 移除实例（默认保留卷） | 安装启用 / 停用卸载 |
| 多实例 | 否（单例） | 否（V1–V2 单例） | 是（支持多实例及与宿主机共存） | 否（默认单例） |

**语义边界红线**：内置应用停用不等于卸载；停用「容器管理（`panel.docker`）」绝不卸载或停止宿主机上的 Docker Engine 与业务容器。

### 2.2 五层领域抽象

```text
AppDescriptor              应用定义（名称、分类、风险等级、标签）
  ├── AppVariant           部署方案（Builtin / Apt / Docker / Plugin）
  ├── AppInstance          实际运行/安装实例
  │     └── Resource       包、systemd 单元、容器、卷、网络、目录
  └── AppOperation         持久化生命周期操作
        └── Task           tasks.rs 后台任务
```

内置应用在应用中心使用 `panel.<module_id>` 命名空间，底层保持 `modules.rs` 原有模块 ID、API 路由和权限标识不变。

### 2.3 六维状态与资源归属

摒弃单一 `installed: bool`，拆分为六个正交维度：

- `Availability`：`supported` / `blocked` / `unsupported`
- `DesiredState`：`enabled` / `present` / `absent`
- `ObservedState`：`disabled` / `installed` / `running` / `stopped` / `missing` / `unknown`
- `Health`：`healthy` / `degraded` / `unhealthy` / `unknown`
- `Ownership`：`builtin`（内置）/ `managed`（zaook 创建并托管）/ `external`（宿主机已有，默认只读查看，不提供卸载）/ `adopted`（经用户显式授权接管，细分服务、配置、删除权限）
- `OperationState`：`idle` / `queued` / `running` / `failed`

---

## 三、核心底座、内置应用划分与资源释放

### 3.1 核心底座（始终启用，不可停用）

- 4 个核心模块：`overview`、`auth`、`audit`、`settings`
- 核心基础设施：应用中心与应用目录、`ModuleSupervisor`、`tasks.rs`、SQLite 数据层、权限与审计服务、环境能力检测与受控执行器。
- **`overview` 与 `monitor` 解耦**：概览页仅按需读取瞬时主机状态；历史趋势采集与曲线归属 `monitor`，未启用时提示按需开启，不常驻采集器。

### 3.2 可选内置应用（6 个）

> **0.1.1 / 0.1.2 实现现状说明**：下表保留最初设计阶段的 6 项基线清单与默认值方案；在当前 `0.1.1`/`0.1.2` 实际实现中，除示例模块 `sample` 外，全部内置应用在全新安装时均**默认启用**，并已纳入 `website`、`certificate`、`database`、`mail`、`ftp`、`ssh`、`firewall`、`syslog` 等内置服务模块；应用中心前端现已使用真实品牌图标展示并移除了风险等级标签。

| 原模块 ID | 应用中心 ID | 名称 | 分类 | 新装默认 | 风险等级 |
|---|---|---|---|---|---|
| `monitor` | `panel.monitor` | 系统监控 | 监控与诊断 | 停用 | low |
| `ops` | `panel.ops` | 系统运维 | 系统管理 | 停用 | high |
| `files` | `panel.files` | 文件管理 | 文件与存储 | 停用 | high |
| `terminal` | `panel.terminal` | 网页终端 | 系统管理 | 停用 | critical |
| `network` | `panel.network` | 网络与防火墙 | 网络与安全 | 停用 | critical |
| `docker` | `panel.docker` | 容器管理 | 容器与虚拟化 | 停用 | critical |

- `sample` 保持 `default_enabled = false`，生产环境默认隐藏。
- **`ops` 演进**：V1 保留完整 `ops` 模块；后续在详情页拆出 `ops.services` / `ops.cron` / `ops.processes` 子开关，并抽离共享 `SystemdProvider`，使应用中心在未启用 `ops` 时仍可管理受控 Nginx 等服务。

### 3.3 停用即真实释放资源（`ModuleSupervisor`）

`ModuleSupervisor` 统一管控可选内置模块的后台任务与长连接句柄：
1. 模块停用时：隐藏侧栏入口、Axum 中间件拦截 API/新 WebSocket（返回 404/403 模块未启用），并触发取消令牌停止该模块的后台采集/轮询任务（如 `monitor` 指标采集循环）与活跃会话。
2. 模块启用时：按需拉起对应后台任务，连续多次启停不产生句柄或任务泄漏。

### 3.4 新装场景预设（Profile）

首次初始化提供可选 Profile（**仅决定启用哪些内置应用，不隐式执行 APT 或 Docker 安装**）：

| Profile | 启用内置应用 | 说明 |
|---|---|---|
| 极简模式 | 无 | 适合 1C1G 低配 VPS |
| 基础运维 | `monitor`、`ops` | 常规 Linux 服务器运维 |
| 网站服务器 | `monitor`、`ops`、`files` | Web 运维，详情页推荐 Nginx 等 |
| 容器主机 | `docker`、`monitor` | 无 Docker 引擎时仅引导安装，不自动执行 APT |
| 自定义 | 自由勾选 | `terminal` 与 `network` 不默认勾选 |

---

## 四、信息架构与前端（NSH 纯 Rust WASM）

- **入口收敛**：侧栏以「应用中心」（`/#/apps`）取代「模块中心」；原有 `/#/modules` 路由重定向或兼容映射到应用中心的「内置功能」筛选视图。
- **统一目录视图**：顶部提供搜索框、状态筛选（全部 / 已启用或已安装）、部署方式标签筛选（全部 / 内置功能 / 系统安装 / Docker 部署 / 扩展插件）以及分类筛选。
- **双模与降级**：双模应用卡片同时展示 `系统安装` / `Docker 部署` 标签；安装弹窗顶部切换部署方式并按受控 `FieldKind` 渲染表单。无 Docker 引擎时，双模默认切到系统安装，纯 Docker 应用显示环境缺失原因与安装引导。
- **前端目录**：新增 `crates/zaook-web/src/apps_ui/`（`mod.rs`、目录网格、详情与实例、Plan 确认弹窗、Profile 选择器），严格不改动 `files_ui/**`。

---

## 五、后端架构、API 与数据模型

### 5.1 与 `modules.rs` 零破坏衔接

通过 `BuiltinCatalogAdapter` 将 `modules.rs` 的 `ModuleDescriptor` 直接适配为 `AppDescriptor`，维持三个单一数据源：
- 内置模块元数据：`modules.rs`
- 内置模块启用状态：原有 `module_states` 表（新装按最小化种子初始化，旧库升级保持现有行不变）
- 外部应用配方与实例：内置 TOML 目录 + SQLite `app_*` 表

### 5.2 依赖拓扑与能力抽象

依赖分为四类：`Module`、`Capability`（`cap.docker.api` / `cap.docker.compose.v2` / `cap.systemd` / `cap.apt`）、`Application`、`Environment`（最低内存/磁盘），支持 `requires` / `recommends` / `conflicts` / `provides`。外部已装且健康的 Docker Engine 可直接满足 `cap.docker.api`。

### 5.3 REST API（`/api/v1/apps`）

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/api/v1/apps` | 查询统一应用目录（含当前状态与实例摘要） |
| GET | `/api/v1/apps/{id}` | 查询单个应用详情、方案与实例 |
| GET | `/api/v1/apps/instances` | 查询全部应用实例 |
| GET | `/api/v1/apps/capabilities` | 查询宿主机环境能力摘要（带缓存） |
| POST | `/api/v1/apps/refresh` | 按需刷新状态缓存（限流） |
| GET | `/api/v1/apps/profiles` | 查询初始化场景预设 |
| POST | `/api/v1/apps/profiles/apply` | 应用场景预设（批量启停内置应用） |
| POST | `/api/v1/apps/plans` | 生成只读操作计划（返回 `plan_id`、步骤、风险、冲突、`digest`） |
| GET | `/api/v1/apps/plans/{id}` | 查询计划详情 |
| POST | `/api/v1/apps/plans/{id}/apply` | 校验 `digest` 与 `Idempotency-Key`，提交 `tasks.rs` 执行 |
| GET | `/api/v1/apps/operations/{id}` | 查询持久化操作记录与步骤证据 |

### 5.4 SQLite 核心表

- `app_instances`：应用实例归属、期望/实际状态、健康度、配置快照。
- `app_resources` 与 `app_instance_resources`：多对多资源归属与引用计数，防止误删共享资源。
- `app_plans`：待确认计划（绑定操作者、摘要、过期时间）。
- `app_operations` 与 `app_operation_steps`：持久化操作记录、幂等键、与 `tasks.rs` 的 `task_id` 关联及重启对账证据。
- `app_metadata`：初始化 Profile 完成标记与迁移状态。

---

## 六、安全边界与 1C1G 性能控制

- **APT / systemd 边界**：按 Debian 12/13、Ubuntu 24.04 维护审核配方；禁止任意包名/单元名/Shell；安装前执行模拟变更；禁止自动 `autoremove` 与静默替换（如 MySQL→MariaDB）；卸载默认保留数据目录与配置备份，`dpkg` 配置阶段禁止强杀。
- **Docker 边界**：资源统一打 `io.zaook.*` 标签并与 SQLite 归属双校验；数据统一落 `/var/lib/zaook/apps/instances/<instance-id>/`；固定镜像版本、非 root、禁特权/挂 `docker.sock`/host 网络、默认绑定 `127.0.0.1`、带内存/CPU/日志限制；移除实例默认保留卷。
- **权限与审计**：细粒度权限（`apps.read`、`apps.builtin.*`、`apps.system.*`、`apps.docker.*`、`apps.data.delete`）；审计日志全程脱敏。
- **1C1G 性能预算**：常驻内存目标 85–90 MiB（RSS < 100 MB）；APT/重型安装/镜像拉取全局并发上限 1，资源锁固定顺序获取防死锁；目录列表优先读缓存并批量探测。

---

## 七、内置应用向插件系统演进（V4 预留契约）

内置面板应用是插件系统的零成本特例：V1 在领域模型与模块边界上直接按插件契约预留，V4 即可开放第三方插件开发而无需推翻架构。

### 7.1 契约预留（V1 起生效）

- `Delivery` 枚举预留 `Plugin { plugin_id: String, entrypoint: String }` 变体，`DriverKind` 预留 `Plugin`。
- `ModuleDescriptor` 字段（`id`、版本、分类、依赖、`permissions`、`route_prefixes`、`page_slugs`、健康检查、配置校验）对齐标准 `PluginManifest` 结构。
- 认证、审计、`tasks.rs`、告警通知（`notify.rs`）及插件隔离 KV 存储收拢为宿主能力接口（Host Broker），内置模块先行解耦。

### 7.2 外部插件运行时（V4）

- **进程隔离**：采用「独立子进程 + Unix Domain Socket / stdin-stdout JSON-RPC」（不采用无稳定 ABI 的 Rust `cdylib`，不强绑 WASI 限制运维能力），支持 Rust / Go / Python / Shell 编写。
- **低内存运行**：支持按需拉起 + 空闲自动休眠 + cgroup/rlimit 限额，确保主面板常驻 RSS < 100 MB。
- **权限模型（Default Deny）**：插件在 `manifest.toml` 声明能力（如 `fs.read:<path>`、`systemd.read:<unit>`、`net.outbound`、`tasks.submit`、`notify.send`），安装时用户显式授权，主进程 Broker 校验并审计每一次调用。
- **纯 Rust 前端渲染**：
  1. **主方案：宿主渲染声明式 UI（Schema / SDUI）**——插件返回页面 Schema（导航项、指标卡、数据表、表单、确认弹窗、日志流、动作按钮），由 zaook 内置 NSH 组件统一渲染，样式一致且无 XSS 风险。
  2. **高阶补充（可选）**：沙箱 `iframe`（`sandbox` + 严格 CSP + 受控 `postMessage` 桥接，禁止访问主站 Cookie/CSRF），用于强定制可视化。
- **分发格式**：`.zpkg`（带 `manifest.toml` + SHA-256 校验与可选签名），支持本地上传或指定仓库安装。

---

## 八、分阶段落地路线

1. **V1 · 统一应用中心与内置应用按需化（当前启动）**
   - 后端：`apps/` 领域模型（含 `Plugin` 契约预留）、`BuiltinCatalogAdapter`、`BuiltinDriver`、`ModuleSupervisor`（真实启停 `monitor` 采集等后台资源）、`Plan -> Apply` + 幂等与 `tasks.rs` 集成、SQLite 迁移（`app_plans` / `app_operations` / `app_metadata`）、新装最小化默认 + 旧库无损迁移、Profile API。
   - 前端：`apps_ui/` 统一应用中心（搜索、分类/部署方式标签筛选、启停 Plan 确认、详情、Profile 向导）、侧栏入口收敛与 `/#/modules` 兼容、`overview` 与 `monitor` 解耦提示。
2. **V2 · 系统软件市场**
   - `AptDriver`、`SystemdProvider`、`app_instances`/`app_resources` 归属与外部软件识别/接管、安全卸载与重启恢复。
   - 首批配方：P0（Nginx、Redis、Docker Engine）→ P1（Caddy、Fail2ban、MariaDB、PostgreSQL）→ P2（MySQL）。
3. **V3 · Docker 应用市场与双模部署**
   - 抽离 `DockerProvider`、实现 `DockerDriver`、双模安装向导与多实例管理、卷保留与重新关联、`ops` 子功能细化。
   - 首批目录：双模（Nginx、Caddy、Redis、MariaDB、PostgreSQL、MySQL）+ 纯容器（Uptime Kuma、ntfy、Gitea、FreshRSS）。
4. **V4 · 第三方插件生态**
   - 实现 `PluginDriver`（子进程 + JSON-RPC + 空闲休眠 + Host Broker 权限校验）与前端声明式 UI 渲染器，附带官方示例插件与开发文档。
