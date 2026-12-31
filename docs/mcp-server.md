# zaook 内置只读 MCP Server

zaook 内置了一个无状态、只读的 **MCP（Model Context Protocol）Server**（兼容 Streamable HTTP 简化 JSON-RPC 2.0 协议，协议版本 `2025-03-26`），端点位于：

```text
POST http://<host>:8080/api/v1/mcp
```

AI 客户端（如 Claude Desktop、Cursor、VS Code）可通过带权限作用域（scope）的 API Key 安全查询面板只读诊断信息，而无需暴露写操作或面板登录会话。

> 生产环境请勿直接把 `8080` 暴露到公网，建议通过 HTTPS 反向代理访问，并将 `zaook` 监听地址设为 `127.0.0.1`。

---

## 1. 创建最小权限只读 API Key

推荐使用内置 `viewer` 角色，并仅授予所需的只读 scope 与过期时间：

1. 使用管理员会话调用 `POST /api/v1/api-keys`（或在面板「设置 → API Key」中创建）：

```bash
curl -sS -X POST http://127.0.0.1:8080/api/v1/api-keys \
  -H "Authorization: Bearer <ADMIN_SESSION_TOKEN>" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "mcp-readonly",
    "role": "viewer",
    "scopes": ["system.read", "metrics.read", "ops.read"],
    "expires_at": 1893456000
  }'
```

2. 响应中的 `data.key`（格式 `zk_...`）**仅在创建时返回一次**，请妥善保存。
3. 支持通过以下任一请求头传入 API Key：
   - `Authorization: Bearer <API_KEY>`（推荐）
   - `X-API-Key: <API_KEY>`
4. 若密钥被吊销（revoke）或已过期（`expires_at <= now`），所有 MCP 请求将立即返回 `401 Unauthorized`。

---

## 2. 客户端配置示例

请将示例中的 `<host>` 替换为实际面板地址（生产环境改为 `https://<domain>`），`<API_KEY>` 替换为上一步生成的只读密钥。

### Claude Desktop

在 `claude_desktop_config.json` 中通过 `mcp-remote`（或支持 Streamable HTTP 的网关）接入：

```json
{
  "mcpServers": {
    "zaook": {
      "url": "http://<host>:8080/api/v1/mcp",
      "headers": {
        "Authorization": "Bearer <API_KEY>"
      }
    }
  }
}
```

### Cursor

在 `.cursor/mcp.json`（或全局 MCP 设置）中添加：

```json
{
  "mcpServers": {
    "zaook": {
      "type": "http",
      "url": "http://<host>:8080/api/v1/mcp",
      "headers": {
        "Authorization": "Bearer <API_KEY>"
      }
    }
  }
}
```

### VS Code

在工作区 `.vscode/mcp.json` 中添加：

```json
{
  "inputs": [
    {
      "id": "zaook-api-key",
      "type": "promptString",
      "description": "zaook read-only API Key",
      "password": true
    }
  ],
  "servers": {
    "zaook": {
      "type": "http",
      "url": "http://<host>:8080/api/v1/mcp",
      "headers": {
        "Authorization": "Bearer ${input:zaook-api-key}"
      }
    }
  }
}
```

---

## 3. 支持的方法与工具

### JSON-RPC 2.0 方法

| 方法 | 说明 |
| --- | --- |
| `initialize` | 返回 `protocolVersion: "2025-03-26"`、`capabilities.tools.listChanged: false` 与 `serverInfo` |
| `notifications/initialized` | 无 `id` 通知，返回 HTTP `202 Accepted`（空体） |
| `ping` | 返回 `{}` |
| `tools/list` | 仅返回当前 API Key 角色与 scope 允许且已启用的只读工具（含标准 JSON Schema `inputSchema`） |
| `tools/call` | 执行指定只读工具，返回 `content: [{"type": "text", "text": "..."}]` 与 `isError` |

`GET /api/v1/mcp` 返回 `405 Method Not Allowed`（未启用 SSE 流式通道）。

常见错误码：`-32700`（JSON 解析失败）、`-32600`（无效请求）、`-32601`（未知方法）、`-32602`（未知工具/参数错误/无权或写工具拒绝）、`-32603`（内部错误）。

### 只读工具与 scope 对照

| scope | 可用工具 |
| --- | --- |
| `system.read` | `system.health.read` |
| `metrics.read` | `metrics.read`、`disk.usage.read`、`disk.inodes.read` |
| `ops.read` | `services.list`、`services.dependencies.read`、`service.logs.read`、`processes.list`、`process.detail.read`（必填 `pid`） |
| `ports.read` | `ports.list` |
| `websites.read` | `website.health.read` |
| `docker.read` | `docker.usage.read` |
| `firewalls.read` | `firewall.status.read` |
| `ssh.read` | `ssh.status.read` |
| `backups.read` | `backup.status.read` |
| `certificates.read` | `certificates.expiry.read` |
| `apps.read` | `apps.status.read`、`apps.list` |
| `mail.read` | `mail.summary` |
| `agents.read` | `rooms.list`、`room.merge.preview` |

未授予对应权限或对应模块已停用时，工具不会出现在 `tools/list` 中，直接调用也会被拒绝。

---

## 4. 安全边界与审计

- **严格只读**：MCP 端点仅允许 `classification == "read"` 的工具；任何写入/敏感写入工具（如 `service.restart`、`backup.create`、`app.restart`、`mail.send`、`certificate.renew`、`room.merge.approve` 等）一律拒绝并返回错误，需在 zaook 面板审批执行。
- **隔离外部凭据**：`connections.list` 从 MCP 工具清单与调用中排除，避免跨账号凭据聚合。
- **大小限制与脱敏**：请求体上限 **64 KiB**（超限返回 HTTP `413`）；单次工具响应文本上限 **32 KiB**；输出自动清洗 `Bearer`/`password`/`token`/`secret`/`zk_...` 等敏感模式，绝不回显密钥或凭据。
- **全量审计**：每次 `tools/call` 均写入审计日志 `action = "mcp.tool.call"`，记录 `tool_id`、`auth_method`、`api_key_id`、`api_key_prefix`、`user`、`status`、`alert` 与耗时；**不记录请求参数明文**。同时，API Key 访问继续记录 `api_key.use` 审计项。
