# zaook 统一应用中心架构与产品设计方案

> 适用基线：zaook `0.1.3`（Rust 1.101 / Edition 2024，Axum + SQLite + NSH 0.11.1 纯 Rust WASM 单二进制）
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
| 新装默认状态 | `agents`、`sample` 关闭，其余内置模块开启；场景预设需另行应用 |
| 升级 | 沿用可选模块的已有状态；核心始终启用 |
| 双模应用 | 单一应用条目 + 多个部署方案（`Apt` / `Docker`），不拆分为重复条目 |
| 驱动模型 | 内置功能、APT、Docker、插件分别处理 |
| 变更协议 | 计划类操作先 Plan 再 Apply，复用 `tasks.rs` 追踪任务 |
| 状态存储 | SQLite 记录模块状态、应用实例、计划和操作；插件状态见[插件规范](plugin-spec.md) |
| 前端架构 | NSH 纯 Rust WASM，应用中心入口 `apps_ui.rs` |

---

## 二、统一领域模型与状态体系

### 2.1 四类部署驱动

| 类型 | 来源 | 操作 |
|---|---|---|
| 内置功能 | 面板二进制 | 启用 / 停用非核心模块 |
| 系统软件 | 受控 APT 配方与 systemd | 安装、管理、卸载 |
| Docker 应用 | 固定版本镜像与部署模板 | 部署、管理、移除实例 |
| 插件 | `manifest.toml` 与插件文件 | 安装、启停、调用、卸载 |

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

- 核心模块：`overview`、`auth`、`audit`、`settings`、`ops`、`files`。进程与端口、服务、计划任务和文件管理不受预设影响。
- 核心保持实时指标采集；`monitor` 控制历史持久化和告警。停用 `terminal` 会关闭已有终端会话。

### 3.2 可选应用与场景预设

新装默认值取自模块描述，不等同于应用「极简模式」。预设只调整可选模块，不安装系统软件或容器。

| 预设 | 启用项（不含核心） |
|---|---|
| 极简模式 | 无 |
| 基础运维、网站服务器 | `monitor` |
| 容器主机 | `monitor`、`docker` |
| 自定义 | 按选项启用 |

多 Agent 工作台不在固定预设中。启用 `panel.agents` 后，还需在「工作区 → Agent → Agent 设置」开启执行开关。

---

## 四、信息架构与前端（NSH 纯 Rust WASM）

- **入口**：「平台 → 应用中心」（`#/apps`），`#/modules` 兼容映射到同一页面。
- **统一目录视图**：顶部提供搜索框、状态筛选（全部 / 已启用或已安装）、部署方式标签筛选（全部 / 内置功能 / 系统安装 / Docker 部署 / 扩展插件）以及分类筛选。
- **双模与降级**：双模应用卡片同时展示 `系统安装` / `Docker 部署` 标签；安装弹窗顶部切换部署方式并按受控 `FieldKind` 渲染表单。无 Docker 引擎时，双模默认切到系统安装，纯 Docker 应用显示环境缺失原因与安装引导。
- **展示**：应用卡片采用品牌图标，不再展示风险等级标签。

---

## 五、后端架构、API 与数据模型

### 5.1 数据来源

- `modules.rs` 提供模块描述，`module_states` 保存开关与配置。
- `apps/catalog.rs` 提供目录适配、预设与宿主机能力探测。

### 5.2 依赖

模块依赖与运行环境分开判断：启用 Docker 管理页面并不保证宿主机引擎可用。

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

- `app_instances`：实例标识、部署方式、归属、版本及配置。
- `app_plans`：待确认计划（绑定操作者、摘要、过期时间）。
- `app_operations` 与 `app_operation_steps`：持久化操作记录、幂等键、与 `tasks.rs` 的 `task_id` 关联及重启对账证据。
- `app_metadata`：初始化 Profile 完成标记与迁移状态。

---

## 六、安全边界与 1C1G 性能控制

- 系统软件按审核配方执行；识别为外部安装的软件不等于由面板托管。
- Docker 模板使用固定镜像版本、默认回环绑定与归属标签。移除实例前核查持久化数据和备份。
- RSS < 100 MB 是设计目标，不能从[历史测量](performance.md)推断当前构建在生产负载下的用量。

## 七、第三方插件

插件作为独立子进程运行，通过标准输入输出进行 JSON-RPC 通信。宿主渲染声明式 UI，安装时需显式授权能力。能力声明不等于操作系统沙箱，只安装可信插件。具体协议和安装流程见[插件规范](plugin-spec.md)。
