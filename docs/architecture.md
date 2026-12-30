# 架构与模块化说明

本文说明 zaook 的模块边界、共享组件分层，以及某个模块被停用、缺少系统依赖或未安装时的行为，供后续新增模块时对照。

## 1. 总体分层

```
crates/zaook-server/src
├── main.rs        路由注册、启动、安全响应头、备份/恢复 CLI
├── api.rs (+ api/) 组合层：HTTP 处理器、AppState、登录/CSRF/审计封装
├── modules.rs     声明式模块注册表、启停、依赖检查、路由守卫中间件
├── apps/          统一应用中心（目录/计划/执行/APT/Docker/插件）
├── rbac.rs        多用户角色与权限矩阵
├── secret.rs      AES-256-GCM 凭据加密共享底座
├── tasks.rs       后台任务进度、取消与持久化
├── alert.rs / notify.rs   规则告警、通知渠道与阈值告警通知
├── auth.rs / db.rs / audit.rs / error.rs / config.rs / backup.rs   基础设施
└── 领域模块（互不共享可变状态，只通过 api.rs 组合）
    ├── files.rs (+ files/{upload,extract,find,preview,batch_rename})
    ├── diskscan.rs (+ diskscan/)
    ├── ops.rs / cron.rs      进程 / 端口 / systemd / crontab
    ├── terminal.rs           PTY 会话、录制
    ├── metrics.rs (+ metrics/) /proc 指标采集、历史、阈值告警
    ├── agents/              多 Agent 工作台（适配器、worktree、合并队列、编排）
    ├── mailagg/             聚合邮箱（IMAP/SMTP、同步、发件队列、虚拟后端）
    ├── docker.rs (+ docker/{compose,logs,resources})
    ├── network.rs (+ network/{collect,connections,firewall,ufw,tests})
    ├── firewall.rs / ssh.rs / syslog.rs / backup_center.rs / toolbox.rs
    ├── website.rs (+ website/) / certificate.rs (+ certificate/)
    └── database.rs / mail.rs / ftp.rs

crates/zaook-web/src
├── lib.rs          外壳：鉴权门控、主题、侧栏、路由、共享请求层（api_send / decode_api）
├── ui.rs           共享 UI 原语：card、button_*、text_field、inline_alert、
│                   icon_button / icon_button_danger / label_button、modal
├── ui_layout.rs    统一页面骨架、分栏与表格布局原语
├── icons.rs        共享 Lucide 图标与文件类型图标
├── auth_pages.rs   登录与首次启动引导页（登录页复用桌面壁纸）
├── desktop_ui/     WebOS 桌面模式壳层与窗口状态机
├── apps_ui.rs / app_icons.rs   应用中心视图与内置品牌图标
├── agents_ui.rs    多 Agent 协作页面（房间、成员、消息流、审批与交接）
├── mail_ui/        邮局与聚合邮箱界面
├── firewall_ui/    防火墙页签（Docker 端口卫士、Fail2ban、GeoIP）
├── pages/          设置分区（访问防护、资源作用域、外部认证等）
├── monitor.rs / ops_ui.rs / docker_ui.rs / network_ui.rs / modules_ui.rs   各页面状态与视图
├── files_ui/       文件页（不含终端、Docker 内部实现）
└── terminal_ui/    终端页（WS 连接、分屏、回放）
```

> **共享底座说明**：`crates/zaook-server/src/secret.rs`（AES-256-GCM 凭据加密底座）为聚合邮箱账号、ACME/DNS 凭据与外部认证密钥提供加密存储；`auth.rs` 的 `agents.*` / `mail.*` 权限位与模块门禁分别保护多 Agent 工作台和聚合邮箱路由。安全模块由 `panel_access.rs`（安全入口/IP 白名单）、`resource_scope.rs`（资源作用域）、`ext_auth/`（OIDC/LDAP）、`security/`（Docker 端口卫士、Fail2ban、GeoIP）与 `firewall/`（UFW/firewalld/原生 nftables）组成，前端入口分别接入 `firewall_ui/` 与 `pages/`。

## 2. 模块声明

所有内置模块在 `modules.rs` 的 `static MODULES: &[&dyn PanelModule]` 中编译期注册。每个模块用 `ModuleDescriptor` 声明：

| 字段 | 作用 |
|---|---|
| `id` / `name` / `description` / `category` / `version` | 模块中心展示与审计目标 |
| `core` | 核心模块（overview / auth / audit / settings）不可停用，始终加载 |
| `default_enabled` | 首次启动写入 `module_states` 的默认开关 |
| `dependencies` | 启停时校验的强依赖（必须已启用才能启用本模块，被依赖时禁止停用对方） |
| `route_prefixes` | 模块拥有的 API / WS 路径前缀，停用后中间件按前缀拒绝 |
| `page_slugs` | 前端页面标识，侧栏隐藏与页面守卫据此判断 |
| `supported_os` / `permissions` | 元数据，供模块中心展示 |

当前强依赖关系：

```
auth (core) ← overview / audit / settings / monitor / ops / files / terminal / docker / network
audit (core) ← settings / ops / files / terminal / docker / network
monitor ← sample（示例模块，演示依赖：monitor 停用时 sample 不能启用）
```

## 3. 停用与未安装时的隔离行为

### 3.1 后端守卫

- `modules::module_guard` 作为全局中间件挂在所有 `/api/v1` 路由上：请求路径命中某个非核心模块的 `route_prefixes` 且该模块已停用时，返回 `403 module_disabled`。
- 切换模块只影响**新请求**：不中断已建立的终端 WebSocket 会话，也不回收已有进程；重新启用后路由立即恢复。
- 强依赖：启用时若依赖未启用返回 `409 module_dependency_disabled`；停用被其他已启用模块依赖的模块返回 `409 module_has_dependents`；停用核心模块返回 `400 module_core_locked`。
- 可选跨模块能力不使用强依赖，而是在请求入口显式走守卫。例如 `POST /terminal/sessions` 带 `container` 时先 `modules.guard("/docker")` 再调用 Docker 探测，Docker 模块停用即返回 `403 module_disabled`，普通终端会话不受影响。
- 未知模块 id 返回 `404 module_not_found`。

### 3.2 前端守卫

- `ModulesState` 缓存模块列表；`is_page_enabled(slug)` 决定侧栏是否显示页面，并在页面渲染处用 `module_disabled_card` 兜底（显示停用说明与「前往模块中心」入口）。
- 跨页面跳转不直接调用对方模块函数，而是通过中性信号（`terminal_target.open_at(path)`、`files_target.request_path(path)`）+ 切换路由实现。目标模块被停用时，跳转后自然落在停用卡片，不会报错。
- Docker 页面整体受 `docker` 模块门控；Docker 不可用（未安装或守护进程停止）时 `GET /docker/summary` 返回 `available:false`，其余接口返回 `503 docker_unavailable`，前端展示引导态。
- 已知缺口：文件页「在此打开终端」与 Docker「终端」按钮在目标模块停用时仍可点击（分别落到停用卡片 / 403 提示），尚未按 `ModulesState` 直接置灰。

### 3.3 未安装 / 缺少外部依赖

- 当前所有内置模块都编译在单二进制内，不能单独卸载；「未安装」只涉及外部运行时依赖：
  - Docker：`docker` 可执行文件或 `/var/run/docker.sock` 缺失时模块健康检查为 `unavailable`，功能 API 返回 `503 docker_unavailable`，不影响其他模块。
  - systemd / crontab 等由 `ops` 在调用时探测，缺失返回对应模块错误。
- 外部进程模块（v2 规范见 `docs/external-module-spec.md`）尚未实现加载器，目前不存在运行期动态安装的模块。

## 4. 重复代码与共享组件处理

原则：

1. **基础设施只放一份**：会话/CSRF/错误包络/审计/数据库在 `lib.rs`、`api.rs`、`db.rs` 中集中实现，模块只调用。
2. **UI 原语统一在 `ui.rs`**：跨页面复用的按钮、卡片、输入框、模态层、图标按钮都从 `ui.rs` / `icons.rs` 引入，模块内不再各写一份。
3. **领域逻辑按模块独立**：文件、Docker、终端的操作和状态不互相复用内部函数；需要共享的数据类型（如 Docker Compose 校验复用的 `files::Directory`）仅共享纯数据结构。
4. **请求层保持单一出口**：所有前端请求经 `api_send`（自动带 Cookie/Bearer/CSRF、处理 401），模块只在错误码映射上有自己的包装。

已有整理：

- `icon_button` / `icon_button_danger` / `label_button` / `modal` 从 `files_ui` 下沉到 `ui.rs`，文件页改为引用共享实现，后续新模块可直接使用。
- `ops_ui.rs` 中重复的 `fmt_bytes` 删除，统一使用 `monitor::fmt_bytes`。
- `modal` 原在 files_ui / docker_ui / modules_ui / terminal_ui 各有一份，统一为 `ui::modal`（Esc 与遮罩空白点击关闭，内容区不关闭）。

仍可继续收敛（不影响当前功能）：

- `files_ui::request`、`docker_ui`、`ops_ui` 各自的 `decode_api` 包装可合并为泛型 `ui`/`api` 辅助。
- `files_ui/browser.rs` 与 `terminal_ui/browser.rs` 的 `localStorage` / 下载锚点封装可合并为共享 `web.rs`。
- 后端文件、Docker、终端对子进程的 `Command` 超时/输出截断封装可抽到公共 helper。

## 5. WebOS 桌面模式（desktop_ui）

WebOS 桌面模式完全位于前端 `crates/zaook-web/src/desktop_ui/`，在不改变既有路由与业务组件的前提下提供多窗口桌面壳层。

### 5.1 目录与模块职责

| 文件 | 职责 |
|---|---|
| `state.rs` | 纯窗口状态机（`DesktopState` / `AppId` / `WindowId` / `Rect` / `WindowMode`），维护 `MAX_WINDOWS = 8` 上限及 `open` / `dock_toggle` / `close` / `focus` / `minimize` / `restore` / `toggle_maximize` / `move_to` / `resize_to` / `clamp_to_viewport` |
| `window.rs` | 浮动窗口外壳（标题栏拖拽、8 方向缩放、双击最大化/还原、最小化/关闭、点击置顶）；按 `(WindowId, AppId)` 键控列表，仅增删窗口时重排 |
| `topbar.rs` | 32px 顶栏（`TOPBAR_HEIGHT = 32`）：品牌、活动应用、切换经典、CPU/内存/网络速率、主题、壁纸、UTC+8 时钟、用户与退出 |
| `dock.rs` | 底部 Dock（6 固定应用 `DOCK_APPS` + 启动台全部 11 应用 `AppId::ALL`）与左侧桌面快捷图标 |
| `wallpaper.rs` | 6 套浅/深主题自适应纯矢量壁纸（`COUNT = 6`）与壁纸选择器，同时供 `auth_pages.rs` 毛玻璃登录页复用 |
| `widget.rs` | 右侧悬浮监控小组件，复用 `MonitorState::latest` 展示 CPU / 内存 / 网络 / 负载，可隐藏 |
| `mod.rs` | `Desktop` 句柄、`desktop_page` 总入口、桌面右键菜单（启动台 / 壁纸与外观 / 显隐监控小组件 / 打开终端 / 打开文件管理 / 切换经典）及 `localStorage` 读写 |

### 5.2 窗口状态与层级不变量

- 单应用单窗口实例：重复 `open` 同一应用仅恢复最小化窗口或置顶；并发上限 `MAX_WINDOWS = 8`（计入最小化窗口），超限返回 `DesktopError::WindowLimitReached`。
- `windows` 按创建顺序存放，切换焦点仅调整 `z_index` 而不重排视图节点；`z_index` 始终紧凑保持在 `1..=windows.len()`（移除或置顶时经 `lower_above` 补齐空档）。
- 层级分区：顶栏与 Dock 固定在 `CHROME_Z = MAX_WINDOWS + 1`（`9`），提示条在 `CHROME_Z + 1`，监控小组件位于壁纸层内（`CHROME_Z - 1`）以免抢占重叠窗口交互。
- 几何约束：窗口经 `Rect::clamped` 限制在 `TOPBAR_HEIGHT`（32px）与 `DOCK_RESERVE`（72px）之间，最大化时以 `restore_rect` 保存还原尺寸；点击空白壁纸置 `blurred = true` 并清空 `Desktop::active`。

### 5.3 状态上提与保活

- **会话级状态上提**：`DockerState` / `NetState` 在 `App` 根通过 `create_root` 按登录会话保活一份（`session_pages`），与 `MonitorState` / `TerminalState` / `FilesState` / `OpsState` 同级，不随模式切换或窗口开关重建；登出或 401 时统一调用 `reset()` 并延迟释放。
- **最小化暂停轮询**：`Docker` 与 `Network` 在模块门控内部通过 `desk.pause_on_minimize` 监听窗口可见性，驱动 `set_paused(!is_visible)`，最小化或关闭时暂停轮询。
- **终端输入门控**：`authed_shell` 根据 `terminal_active`（桌面模式为 `desk.active == Some(AppId::Terminal)`，经典模式为 `active == Page::Terminal`）调用 `TerminalState::set_keyboard_enabled`；失焦、最小化或打开遮罩菜单时不抢占键盘，且不断开既有 PTY 会话。

### 5.4 主线定位与 `localStorage` 键

- 主线为**经典侧栏面板**：顶栏复用 `MonitorState` 展示实时 CPU / 内存 / 网络速率，概览页常驻 `live_monitor_card(monitor)`，沿用桌面模式沉淀的监控与会话保活能力。
- WebOS 桌面定位为**实验性可选模式**：`desktop = computed(|| window().width.0 >= 760.0)`，启动时读取 `zaook.desktop.optin`（仅显式 `"1"` 时启用），生效条件为 `desk.enabled = desktop && desktop_mode`。宽屏经典顶栏的「桌面实验模式」按钮调用 `desk.switch_mode(true)` 写入同意标记；返回经典时清除。
- 视口宽度 `<760px` 时桌面模式自动回退经典响应式布局。
- 登录页开发凭据提示与「一键登录」在本地主机名（`127.0.0.1` / `localhost` 等）访问或后端为 debug 构建（开发环境）时渲染（`auth_pages::is_local_dev`），其它情况不展示。

| `localStorage` 键 | 取值 | 说明 |
|---|---|---|
| `zaook.desktop.optin` | `"1"` / `"0"` | 实验性桌面模式显式开关，缺省为经典面板 |
| `zaook.desktop.mode` | `"desktop"` / `"classic"` | 兼容旧版本的模式记录；不再作为默认判定依据 |
| `zaook.desktop.wallpaper` | `"0"`–`"5"` | 当前壁纸编号（同步用于登录页） |
| `zaook.desktop.widget` | `"1"` / `"0"` | 桌面悬浮监控小组件显隐状态 |
| `zaook.desktop.windows` | JSON | 桌面窗口几何记忆 |
| `zaook.files.scan_root` | 绝对路径 | 上次磁盘扫描根目录 |

### 5.5 与后端零耦合

桌面模式全部改动仅涉及 `crates/zaook-web`，后端无新增或修改路由、数据库表结构与配置项；所有窗口内容继续复用现有 `/api/v1`、WebSocket 推送与 `ModulesState` 门控。

## 6. 新增一个模块的检查清单

1. `modules.rs`：添加 `ModuleDescriptor`（`id`、`core:false`、`dependencies`、`route_prefixes`、`page_slugs`），如有外部依赖提供 `health_check`。
2. `main.rs`：注册路由（确保路径落在声明的 `route_prefixes` 内，否则守卫不会拦截）。
3. `api.rs`（或独立 handler 模块）：复用 `FileAccess` / `write_audit` / `AppError`，所有变更类接口写审计。
4. `lib.rs` 与 `desktop_ui/state.rs`：新增 `Page` 枚举项、路由与 `is_page_enabled` 守卫 + `module_disabled_card`，并在 `AppId` 中补充双向映射。
5. 前端页面：优先复用 `ui.rs` 的 `card`、`icon_button*`、`label_button`、`modal`、`api_send`，文案写入 `locales/zh-CN.yml`。
6. 若模块间有可选调用（如终端进容器），调用方加 `modules.guard("/other")`；需要强依赖则写进 `dependencies`。
7. 测试：补模块停用隔离用例（参见 `modules.rs` 的 `disabled_module_only_closes_its_own_routes`）。
