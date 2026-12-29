# zaook 第三方插件规范（V4）

## 1. 概述

插件由 **插件目录（或通过 `POST /api/v1/apps/plugins/install` 安装的清单与文件）** 组成，
每个插件拥有 `manifest.toml`、一个可执行入口，以及可选的数据文件。

运行方式：

- **独立子进程 + stdin/stdout 单行 JSON-RPC**：宿主每次调用拉起一个短生命周期插件进程，写入一行 JSON 请求，读取一行 JSON 响应；5 秒超时后终止进程。
- **宿主声明式 UI**：插件不注入 HTML/CSS/JavaScript，只返回结构化 UI Schema，由 zaook 前端（NSH 纯 Rust WASM）统一渲染。
- **默认拒绝的能力模型**：插件在 `manifest.toml` 声明所需能力（capabilities），安装时必须由操作者显式授予（grants）；仅已授予能力会通过环境变量 `ZAAOK_GRANTED_CAPABILITIES`（逗号分隔）传递给插件进程。

## 2. manifest.toml

```toml
id = "hello"                     # 小写字母/数字/-/_，≤32 字符，全局唯一
name = "Hello 示例插件"           # 展示名，≤64 字符
description = "演示第三方插件"     # 描述，≤256 字符
version = "1.0.0"                # 版本号（字母数字 . - _ +，≤32）
category = "tools"               # 小写分类（tools / monitor / security / system 等）
risk = "low"                     # low / medium / high / critical
executable = "run.sh"            # 插件目录内的安全相对路径（禁止绝对路径与 ..）
capabilities = ["notify.send"]   # 声明的宿主能力
```

### 支持的能力

| 能力 | 说明 |
|---|---|
| `notify.send` | 通过宿主告警通知通道发送消息 |
| `tasks.submit` | 提交后台任务 |
| `net.outbound` | 发起外部网络访问 |
| `fs.read:<绝对路径>` | 读取指定路径（示例：`fs.read:/var/log`） |
| `fs.write:<绝对路径>` | 写入指定路径（示例：`fs.write:/var/lib/zaook/plugins/demo`） |
| `systemd.read:<unit>` | 读取 systemd 单元状态 |
| `systemd.manage:<unit>` | 管理 systemd 单元 |

未声明或未授予的能力不会出现在 `ZAAOK_GRANTED_CAPABILITIES` 中。

## 3. 安装插件

`POST /api/v1/apps/plugins/install`（需要登录与 CSRF/双提交 Cookie）：

```json
{
  "manifest": "id = \"demo\"\nname = \"Demo\"\nversion = \"1.0.0\"\nexecutable = \"run.sh\"\ncapabilities = [\"notify.send\"]\n",
  "files": [
    { "path": "run.sh", "content": "#!/bin/sh\n...", "executable": true }
  ],
  "grants": ["notify.send"]
}
```

安全约束：

- 所有 `files[].path` 必须为相对安全路径（无 `..`、无绝对路径、无控制字符），单文件 ≤512 KiB，总计 ≤2 MiB。
- `manifest.executable` 必须对应 `files` 中 `executable = true` 的入口文件。
- `grants` 必须是 `manifest.capabilities` 的子集。
- 插件安装到 `${ZAAOK_PLUGINS_ROOT:-/var/lib/zaook/plugins}/<id>/`，权限：目录 755、普通文件 644、可执行文件 755、状态/授权文件 600。
- 示例插件可通过 `POST /api/v1/apps/plugins/sample` 安装内置的 `hello` 插件。

其他接口：

- `POST /api/v1/apps/plugins/{id}/invoke`：`{"action": "ping", "params": {}}` → 调用插件 `action` 方法。
- `POST /api/v1/apps/plugins/{id}/uninstall`：卸载插件并删除其目录。
- `GET /api/v1/apps/plugin.{id}`：详情接口，若插件已启用，宿主会调用 `ui` 方法并返回 `plugin_ui` 字段供前端渲染。

## 4. JSON-RPC 协议

宿主向插件进程 `stdin` 写入一行：

```json
{"jsonrpc":"2.0","id":1,"method":"ui","params":{}}
```

插件向 `stdout` 输出一行（≤64 KiB）：

```json
{"ok":true,"data":{...}}
```

错误响应：

```json
{"ok":false,"error":"错误码或说明"}
```

宿主允许的方法：

| method | 说明 |
|---|---|
| `health` | 返回 `{"status":"healthy","message":"..."}` |
| `ui` | 返回宿主渲染所需的 UI Schema |
| `action` | 宿主界面按钮触发的操作，`params` 为 `{"action": "ping", "params": {...}}` |

超时（5 秒）、非零退出码、非 JSON 输出都会被视为调用失败。

## 5. 宿主声明式 UI Schema

`ui` 方法返回：

```json
{
  "title": "Hello 插件",
  "sections": [
    {
      "kind": "text",
      "title": "欢迎",
      "text": "由宿主渲染的文本区块"
    },
    {
      "kind": "kv",
      "items": [
        { "label": "版本", "value": "1.0.0" }
      ]
    }
  ],
  "buttons": [
    { "label": "发送测试事件", "action": "ping" }
  ]
}
```

- `kind = "text"`：标题 + 纯文本段落。
- `kind = "kv"`：键值列表。
- `buttons`：宿主渲染为按钮，点击后调用 `POST /api/v1/apps/plugins/{id}/invoke`，`action` 为按钮声明的动作名。
- 未知 `kind` 或字段会被宿主忽略；插件不能注入 HTML、CSS、JavaScript 或 URL 跳转。

## 6. 生命周期与审计

插件在应用中心以 `plugin.<id>` 展示，驱动为 `plugin`，操作：

- **启用 / 停用**：通过统一应用中心 Plan → Apply 流程（`/api/v1/apps/plans` + `/apply`），持久化到插件目录 `.state.json`；停用后详情界面返回“插件当前已停用”，`invoke` 同样拒绝。
- **安装 / 卸载**：`apps.plugin.install` / `apps.plugin.uninstall` 审计事件。
- **调用**：每次 `invoke` 写入 `apps.plugin.invoke` 审计（含动作名与结果）。

## 7. 示例

仓库内置示例位于 `crates/zaook-server/assets/plugins/hello/`（由服务端嵌入，无需外部文件）：

- `manifest.toml`：Hello 插件清单（`notify.send` 能力）
- `run.sh`：处理 `health` / `ui` / `action` 三个方法的 shell 示例
