# zaook 枢纽中心：Bot 运维与免费服务管理规划

> 状态：下一阶段产品与工程基线。面向个人学习和自托管使用，不承诺旧版本数据库兼容。
>
> 目标：把 zaook 从单机服务器面板扩展为「服务器运维 + Bot 运维 + 外部服务账户管理」的本地控制平面。

## 1. 产品定义

zaook 不是单纯的聊天窗口，也不是只管理 Docker 的部署器。它是一个运行在个人服务器上的枢纽中心：

```text
服务器与本机资源
    ↓
运维页面、受控工具、健康检查
    ↓
Bot、Runbook、定时任务、事件规则
    ↓
Cloudflare、邮箱、AI/Muse、Git、通知渠道、备份目标等连接账户
    ↓
统一的会话、任务、审批、健康状态、额度和审计
```

核心价值：

1. **看得见**：一处查看服务器、网站、证书、容器、邮箱、Bot 和外部账户状态。
2. **管得住**：凭据、权限、工具调用和高风险动作有明确边界。
3. **做得完**：Bot 不是只给建议，能够通过受控工具完成可验证的运维流程。
4. **可复盘**：每次 Bot Run、工具调用、审批、执行证据和最终结果可追踪。
5. **适合个人**：优先管理一个人拥有的多个免费服务、多个账号和多个 Bot，不先引入团队计费与复杂多租户。

## 2. 参考项目与借鉴边界

借鉴的是产品结构、状态模型和交互流程，不复制源代码。涉及第三方代码时必须检查许可证并保留必要归属。

| 参考项目 | 借鉴内容 | zaook 的改造 |
|---|---|---|
| [1Panel](https://github.com/1Panel-dev/1Panel) | 服务器管理、应用商店、AI 管理、Skills Hub、Metal-to-Agent 方向 | 将 AI/Bot 放入服务器运维控制平面，不另建独立 AI 门户 |
| [Coolify](https://github.com/coollabsio/coolify) | Control Plane / Traffic Plane、服务器资源、部署、健康检查、备份、通知 | zaook 先做单机 Control Plane，外部服务器放到后续版本 |
| [CasaOS AppManagement](https://github.com/ReCasaOS/CasaOS-AppManagement) | 应用目录、Compose 生命周期、`.env`、单容器动作、更新、备份、恢复扫描 | 应用实例统一进入 Resource，外部服务也使用同样的状态和健康模型 |
| [Open WebUI Tools](https://github.com/open-webui/docs) | Tool、MCP、OpenAPI、Native tool loop、Tool approval、Tool Search、Runs | 采用 Tool Broker；不让模型或 UI 直接执行危险系统命令 |
| [Dify](https://github.com/langgenius/dify) | Agent + 工具、Workflow、Webhook/定时触发、运行记录、发布/API | 先实现固定 Runbook，暂不做可视化工作流编辑器 |
| [n8n Credentials](https://github.com/n8n-io/n8n) | 加密凭据、项目归属、用户凭据与实例凭据区分、外部 Secret | Connection 只保存 SecretStore 引用，不随 Bot/Workflow 导出 |
| [LobeHub Agent](https://github.com/lobehub/lobehub) | Agent 的 Role、Model、Skills、Connectors、Resources、Memory、外部 Agent | Bot 配置拆成身份、Runtime、Connector、Resource、Memory，系统提示词不能授予权限 |

## 3. 直接修改与数据库策略

项目当前处于个人学习阶段，**不为旧版本保留大量兼容迁移代码**。

### 3.1 规则

- 以当前源码模型为准，直接修改表结构、DTO、路由和 UI。
- 不维护 `0.1.x` 的历史迁移链，不为旧字段保留兼容别名，不写双读双写。
- 新领域上线时可重建开发数据库；测试数据库全部从当前 schema 初始化。
- schema 采用一个当前快照，而不是不断追加历史迁移文件。
- 当前数据库版本不匹配时，开发环境明确提示 reset；不静默转换旧数据。
- 只有在将来明确要做正式稳定版升级时，才单独设计一次性导出/导入工具；这不属于当前 Bot 平台工作。

### 3.2 建议实现

```text
DB_SCHEMA_EPOCH = 当前开发快照

启动：
  当前 schema == DB_SCHEMA_EPOCH -> 正常运行
  schema 不匹配 -> 返回 schema_reset_required

开发命令：
  zaook-server db reset
  zaook-server db check
  zaook-server db export --format json
```

`db export` 只用于个人学习数据检查和手动迁移，不承担旧版本在线兼容职责。

## 4. 领域模型

```text
Hub
├── Server / Resource
├── Connection
├── Bot
│   ├── Runtime
│   ├── ConnectorBinding
│   ├── Session
│   ├── Run
│   ├── Memory
│   └── Trigger
├── Tool / ToolPolicy / Approval
├── Runbook / Operation
├── HealthCheck / Alert
└── Audit / Evidence
```

### 4.1 Resource

代表被管理或被观察的对象：

```text
server
website
certificate
container
compose_project
database
filesystem_path
systemd_unit
mailbox
backup_target
cloud_account
bot_account
```

每个 Resource 至少有：

```text
id
kind
name
owner / connection_ref
observed_state
health
last_checked_at
metadata
```

### 4.2 Connection

Connection 是一个外部服务账户、本机服务绑定或 API 连接，不是普通备注。

首批类型：

```text
cloudflare_account
email_imap_smtp
email_provider_oauth
muse_account
llm_provider
telegram_bot
feishu_app
slack_app
github_account
s3_storage
webdav_storage
ssh_server
webhook_endpoint
```

Connection 字段：

```text
id
kind
name
provider
status
health
credential_ref
scopes
resource_scope
quota
usage
last_health_at
expires_at
notes
```

安全规则：

- 密钥、Cookie、OAuth refresh token、SMTP 密码只存在 SecretStore。
- 数据库只存 `credential_ref` 和非敏感摘要。
- 连接导出默认不包含凭据。
- 连接共享只共享绑定，不复制 Secret。
- OAuth 失效、Token 过期、额度耗尽必须成为明确健康状态。
- 多个同类账户必须是多个 Connection，而不是一个 Connection 内塞数组。

### 4.3 Bot

```text
Bot
├── identity: name / slug / avatar / description
├── instructions: system_prompt / response_style
├── runtime: OMP / AGY / Codex / HTTP LLM
├── connectors: explicitly bound connectors and accounts
├── resources: allowed server/site/mail/backup scope
├── memory: bot/session/run namespaces
├── triggers: manual / cron / event / webhook
└── policy: tools / approval / limits / concurrency
```

Bot 不继承用户的全部权限，也不因系统提示词而获得权限。

### 4.4 Session、Run、Event

```sql
bot_sessions
- id, bot_id, owner_user_id
- channel_kind, channel_key_hash
- title, status, memory_json
- created_at, updated_at, expires_at

bot_runs
- id, bot_id, session_id, actor_user_id
- trigger_kind, input_hash, status
- started_at, finished_at
- error_code, error_message, usage_json

bot_run_events
- id, run_id, seq, kind
- tool_id, classification
- input_redacted_json, output_redacted_json
- evidence_json, created_at
```

Run 状态：

```text
queued -> running -> waiting_approval -> running
       -> needs_input
       -> succeeded
       -> failed
       -> unknown
       -> cancelled
       -> needs_attention
```

## 5. 隔离规范

### 5.1 必须隔离

所有 Bot 必须隔离：

- 身份：`user_id / bot_id / session_id / run_id`
- 上下文：Bot Memory、Session Memory、Run Context
- 连接账户：每个 Bot 显式绑定 Connection
- 工具：每个 Bot 显式绑定 Tool
- 资源：服务器、路径、服务、邮箱、区域范围
- 审批：绑定精确的参数哈希和资源范围
- 审计：每条事件都带 Bot、Run、Tool 和 Actor

### 5.2 不要求一 Bot 一容器

| 场景 | 逻辑隔离 | 独立进程 | 容器 |
|---|---:|---:|---:|
| 只读运维 Bot | 必须 | 可选 | 否 |
| 服务重启 Bot | 必须 | 建议 | 可选 |
| OMP / AGY / Codex | 必须 | 必须 | 建议 |
| HTTP LLM | 必须 | 连接池可共享 | 否 |
| 第三方插件 | 必须 | 必须 | 建议 |
| 任意脚本 | 必须 | 必须 | 必须 |
| 数据库恢复演练 | 必须 | 必须 | 建议独立 worker |

原则：

```text
所有 Bot：逻辑隔离
所有 Run：执行隔离
所有 CLI：进程隔离
不可信插件：容器隔离
高风险动作：审批隔离
```

## 6. Tool Broker 规范

Bot、页面、Cron、Webhook 都必须经过 Tool Broker，不能直接调用系统动作。

```text
入口
  -> 解析 ToolSpec
  -> 校验 Bot binding
  -> 校验用户权限
  -> 校验 resource_scope
  -> 校验 JSON schema
  -> 规范化参数并计算 arguments_hash
  -> 检查幂等键和冲突锁
  -> 检查审批
  -> Connector 执行
  -> 收集 Evidence
  -> 执行 Verify
  -> 写 RunEvent / Audit
  -> 返回 ToolResult
```

### 6.1 Tool 分类

```rust
enum ToolClassification {
    Read,
    Write,
    SensitiveWrite,
}

enum ApprovalPolicy {
    Never,
    AskFirst,
    AlwaysAsk,
}
```

规则：

- `Read` 可以自动执行，但仍检查 scope。
- `Write` 默认首次询问，可在明确范围内选择始终允许。
- `SensitiveWrite` 每次询问，禁止永久放行。
- Tool 描述必须声明副作用、输入、输出、超时和失败状态。
- Tool 输出必须截断并脱敏，不能把 Secret 返回给模型。

### 6.2 审批

审批绑定：

```text
approval_id
run_id
bot_id
tool_id
normalized_arguments_hash
resource_scope
expires_at
actor
```

服务名、路径、收件人、数据库、端口、版本或资源范围任意变化，都必须重新审批。

## 7. 首批内置 Connector

### 7.1 `zaook_ops`

只读工具：

```text
system.health.read
metrics.read
processes.list
process.detail.read
services.list
service.logs.read
services.dependencies.read
ports.list
disk.usage.read
disk.inodes.read
docker.usage.read
certificates.expiry.read
backup.status.read
backup.recovery_status.read
website.health.read
```

写入工具：

```text
service.restart
service.reload
backup.create
certificate.renew
app.restart
```

敏感写入：

```text
service.stop
firewall.rule.remove
files.delete
database.drop
backup.restore
app.uninstall
agents.merge.approve
```

### 7.2 `zaook_accounts`

用于枢纽账户管理：

```text
connections.list
connection.health.read
connection.quota.read
connection.expiry.read
connection.test
connection.rotate
```

`connection.rotate` 和删除连接是敏感写入。

### 7.3 `zaook_mail`

```text
mail.search
mail.read
mail.thread.read
mail.draft.create
mail.send
mail.reply
mail.delete
```

### 7.4 `zaook_apps`

```text
apps.list
app.health.read
app.plan.create
app.plan.apply
app.restart
app.update
app.uninstall
```

### 7.5 `zaook_agent_rooms`

```text
room.list
room.message.send
room.handoff.preview
room.merge.preview
room.merge.approve
```

`room.merge.approve` 必须每次审批。

## 8. 运维中心规划

## 8.1 Health Center

统一聚合：

```text
服务失败
CPU / 内存 / 磁盘 / inode
Docker 空间
证书到期
备份新鲜度和可恢复性
防火墙状态
SSH 暴露风险
网站 HTTP 状态
最近失败操作
连接账户过期和额度
```

每个 HealthCheck 返回：

```text
status
severity
evidence
impact
recommended_action
can_auto_fix
required_permission
verify_method
checked_at
```

## 8.2 服务闭环

```text
读取服务状态
 -> 读取依赖和 journal
 -> 配置预检
 -> 生成 restart plan
 -> 审批
 -> restart / reload
 -> 等待健康
 -> 检查端口 / HTTP / 进程
 -> 写证据
 -> succeeded 或 needs_attention
```

禁止让 Bot 直接拼接 `systemctl` 命令。

## 8.3 磁盘与文件治理

在当前文件浏览和扫描基础上补充：

- inode 使用率
- 大文件和大目录排名
- Docker overlay2 占用
- 日志占用
- 回收站 / 隔离区
- 删除前快照或清单
- 清理后空间验证
- 定期清理计划
- 路径风险等级

Bot 默认不能删除：

```text
/
/etc
/var/lib
/var/lib/docker
/var/lib/zaook
```

## 8.4 备份恢复

补充：

- 定时恢复到临时目录
- 最近一次恢复演练状态
- 归档损坏检测
- 备份目标健康
- 恢复前差异预览
- 恢复前审批
- 恢复后服务验证
- 可下载恢复报告

## 8.5 网络与安全

统一展示：

```text
监听端口 -> 进程 -> Docker 映射 -> 防火墙规则
SSH 配置 -> 公开地址 -> 登录风险
域名 -> 证书 -> 网站健康
Fail2ban -> GeoIP -> 最近封禁
```

## 9. UI 信息架构

```text
概览
├── 健康中心
├── 最近操作
└── 待审批

资源中心
├── 服务器
├── 网站与域名
├── 容器与应用
├── 数据库
├── 邮箱
└── 备份目标

Bot 中心
├── Bot 列表
├── 会话
├── 运行记录
├── 审批队列
├── Connectors
├── Connections
└── Agent Rooms

运维
├── 进程与端口
├── 服务与日志
├── 文件与磁盘
├── 网络与防火墙
├── 证书
├── 计划任务
└── Runbooks

系统
├── 用户与权限
├── SecretStore
├── 审计日志
├── 设置
└── 任务中心
```

Bot 页面必须展示：

- 当前 Bot 绑定的 Runtime、Connector、Connection
- 当前权限和资源范围
- Session 列表
- Run 时间线
- Tool call 输入摘要、结果、审批状态和证据
- 失败、未知和待人工处理状态

不要在第一阶段做复杂拖拽式工作流编辑器。

## 10. API 规划

### Bot

```text
GET    /api/v1/bots
POST   /api/v1/bots
GET    /api/v1/bots/{id}
PATCH  /api/v1/bots/{id}
DELETE /api/v1/bots/{id}
POST   /api/v1/bots/{id}/enable
POST   /api/v1/bots/{id}/disable
```

### Session / Run

```text
GET    /api/v1/bots/{id}/sessions
POST   /api/v1/bots/{id}/sessions
GET    /api/v1/bot-sessions/{id}
POST   /api/v1/bot-sessions/{id}/messages
GET    /api/v1/bot-runs/{id}
GET    /api/v1/bot-runs/{id}/events
POST   /api/v1/bot-runs/{id}/cancel
```

### Connection

```text
GET    /api/v1/connections
POST   /api/v1/connections
GET    /api/v1/connections/{id}
PATCH  /api/v1/connections/{id}
DELETE /api/v1/connections/{id}
POST   /api/v1/connections/{id}/test
POST   /api/v1/connections/{id}/rotate
PUT    /api/v1/bots/{id}/connections/{connection_id}
DELETE /api/v1/bots/{id}/connections/{connection_id}
```

### Tool / Approval

```text
GET    /api/v1/connectors
GET    /api/v1/connectors/{id}/tools
GET    /api/v1/approvals
GET    /api/v1/approvals/{id}
POST   /api/v1/approvals/{id}/approve
POST   /api/v1/approvals/{id}/deny
```

### Health / Operations

```text
GET  /api/v1/health-center
GET  /api/v1/health-center/checks
POST /api/v1/health-center/checks/{id}/run
GET  /api/v1/operations
GET  /api/v1/operations/{id}
POST /api/v1/operations/{id}/cancel
```

## 11. 版本路线

### 0.1.4：稳定当前工程

- 直接收敛当前分支改动，不保留旧字段兼容层。
- 完成真实 MySQL/PostgreSQL 恢复验证。
- 完成当前数据库快照和 reset 命令。
- CI、portable 包、邮箱、模块、Agent fake CLI 全绿。
- 不加入 Bot 平台新表。

### 0.2.0：Hub Core + Bot 基础

任务：

1. 当前 schema 重建为 Hub schema。
2. `connections`、`bots`、`bot_runtimes`、`bot_sessions`、`bot_runs`、`bot_run_events`、`bot_approvals`。
3. ToolSpec、Connector、ToolBroker 基础接口。
4. HTTP LLM Runtime。
5. CLI Runtime 适配统一事件流。
6. `zaook_accounts` Connection 管理。
7. `zaook_ops` 只读工具。
8. Bot Web Console。
9. API Key / 内部 Webhook。
10. 统一审计和 SecretStore 引用。

验收：

- 两个 Bot、两个 Session、两个 Run 数据不串。
- 未绑定 Tool、未授权 Resource、过期 Approval 全部拒绝。
- 只读 Bot 无法执行写 Tool。
- Secret 不出现在模型输入、响应、日志和导出。
- Run 取消、超时、未知结果都能正确收尾。

### 0.3.0：运维自动化

- Health Center
- 服务健康和重启验证
- 磁盘治理
- 备份恢复演练
- Runbook
- 事件规则
- 审批队列
- 运维日报
- 失败后的 `needs_attention`

### 0.4.0：外部连接器

- Cloudflare
- 多邮箱和通知渠道
- Telegram / 飞书 / Slack
- GitHub
- S3 / WebDAV
- MCP 只读连接器

### 0.5.0：多服务器和共享资源

- SSH 管理的远程服务器
- 每服务器独立 Resource namespace
- 跨服务器 Bot scope
- 资源组和批量健康检查
- 仍不引入团队计费和 SaaS 多租户。

## 12. 可并行工作流

| 工作流 | 文件边界 | 交付 |
|---|---|---|
| `HubSchema` | `db.rs`、`bots/` model/store | 当前 Hub schema，不做旧迁移 |
| `ConnectionVault` | `connections/`、SecretStore binding | Cloudflare/邮箱/Muse/LLM 账户模型 |
| `ToolBroker` | `connectors/`、ToolSpec、Approval、RunEvent | 统一工具执行层 |
| `HttpRuntime` | `agents/runtime_http.rs` | OpenAI-compatible Runtime |
| `OpsReadConnector` | `connectors/zaook_ops.rs` | 只读服务器工具 |
| `HealthCenter` | health service/API/UI | 统一健康页面 |
| `OpsLifecycle` | service、disk、backup runbook | 运维闭环 |
| `BotConsole` | 独立 `bot_ui/` | Bot、Session、Run、Approval 页面 |
| `ExternalChannels` | webhook、telegram、feishu、slack | 0.4.0 连接入口 |
| `SecurityReview` | 测试与只读审查 | 越权、泄密、审批重放测试 |

以下文件由主分支统一整合：

```text
Cargo.toml
crates/zaook-server/src/db.rs
crates/zaook-server/src/api.rs
crates/zaook-server/src/lib.rs
crates/zaook-server/src/auth.rs
crates/zaook-web/src/lib.rs
crates/zaook-web/locales/zh-CN.yml
```

## 13. 测试与发布门槛

### 隔离测试

```text
Bot A 不能读取 Bot B Session
Bot A 不能调用未绑定 Connection
Bot A 不能调用未绑定 Tool
Read Bot 不能调用 service.restart
Approval A 不能执行 service B
参数变化必须重新审批
过期 Approval 必须拒绝
```

### 可靠性测试

```text
Runtime 超时
Runtime 中断
HTTP 断线
Tool 返回未知结果
服务重启后 Run 恢复
Webhook 重放
重复事件去重
并发写冲突
Connector 凭据失效
```

### 发布门槛

- `cargo fmt --all -- --check`
- Server/Web 测试
- WASM check
- 两端 Clippy
- `cargo deny`
- `scripts/smoke.py`
- 真实备份恢复
- 当前 schema 初始化和 reset
- 浏览器桌面与 390px 验收
- Secret 泄露扫描
- RBAC 和 Tool scope 越权测试
- 所有敏感写入的审批测试

## 14. 不做事项

下一阶段明确不做：

- 任意 Shell Bot
- 无审批自动修复
- 开放插件市场
- Bot 默认继承管理员权限
- API key 进入 Prompt
- Room 破坏性改名为 Bot
- 一开始就做多服务器远程执行
- 复杂工作流拖拽编辑器
- 支付、金融、交易类 Connector
- 无容器沙箱的任意第三方执行器
- 为旧版本维护大量兼容迁移代码

## 15. 第一批可执行任务

1. 冻结 `HubSchema`：删除旧 Agent 扩展方向中的兼容字段，建立当前 schema 快照。
2. 建立 `connections` 和 `secret_ref` 绑定，不存明文凭据。
3. 建立 `bots`、`bot_runtimes`、`bot_sessions`、`bot_runs`、`bot_run_events`、`bot_approvals`。
4. 建立 `ToolSpec`、`ToolCall`、`ToolResult`、`ToolContext` 和 `Connector` trait。
5. 把现有 OMP/AGY/Codex 适配到统一 Runtime 事件。
6. 实现只读 `zaook_ops` Connector。
7. 实现 Bot 列表、Session、Run 时间线和 Tool 调用详情页面。
8. 实现最小审批弹窗，不接写入工具。
9. 实现 `Health Center` 的只读聚合检查。
10. 用 fake Runtime、fake Connector 和 fake SecretStore 完成全链路隔离测试。

完成第 10 项后，才允许接入 `service.restart`、`backup.create`、`mail.send` 等写工具。
