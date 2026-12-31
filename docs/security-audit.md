# 安全自查报告（历史基线）

- 审计日期：2026-12-27
- 审计对象：zaook `main`（0.1.0 基线，release 构建；内嵌前端）
- 方法：独立临时实例（随机端口、临时数据目录）自动化实测 + 代码走读；复现思路见第 6 节。
- 当次结果：42 项断言通过，在当时范围内未发现高危或中危缺陷。**这不是 `0.1.3` 或当前源码的安全验收结果。**

## 1. 未登录访问矩阵（24 个接口 + 3 个 WebSocket）

在未携带 Cookie/Token 的情况下对以下接口逐一发起请求，**全部返回 401**（含无 CSRF 头的写请求，认证先于 CSRF 校验）：

- `/system/info`、`/system/metrics`、`/settings`(GET/PUT)、`/audit/logs`
- `/processes`、`/ports`、`/services`、`/cron`(GET/PUT)
- `/files/list`、`/files/read`、`/files/write`、`/files/mkdir`、`/files/scan/start`
- `/terminal/sessions`(GET/POST)、`/terminal/recordings`
- `/modules`、`/docker/summary`、`/docker/containers`、`/docker/prune`
- `/auth/sessions`(GET/POST revoke-others)

补充断言：
- 401 响应同样携带 `X-Content-Type-Options: nosniff` 与 `Cache-Control: no-store`；
- 伪造 `Authorization: Bearer garbage` → 401；
- WebSocket 未登录：`/api/v1/ws/metrics`、`/api/v1/ws/terminal?id=x`、`/api/v1/ws/docker/logs/abc` 均被拒绝升级（非 101）；
- 初始化完成后再次调用 `/onboarding/setup` 被拒绝（400/403/409）；
- 功能模块禁用后其 API 返回 403 `module_disabled`，重新启用恢复；核心模块不可停用。

## 2. CSRF 与 Cookie

- 带 Cookie、不带 `x-csrf-token` 的 10 类写操作全部返回 403 `csrf_failed`：
  `PUT /settings`、`PUT /files/write`、`POST /files/mkdir`、`POST /terminal/sessions`、`PUT /modules/sample/config`、`POST /modules/sample/disable`、`POST /docker/containers/{id}/action`、`POST /auth/logout`、`POST /auth/sessions/revoke-others`、`PUT /cron`。
- 会话 Cookie 带 `HttpOnly` 与 `SameSite=Strict`（HTTPS 反代场景可在配置中开启 `security.secure_cookie = true`）。

## 3. 输入与注入面

| 用例 | 结果 |
|---|---|
| `/files/read?path=../../etc/passwd`（相对路径/穿越） | 400 |
| `/files/read?path=/tmp/a%00b`（NUL 注入） | 400 |
| `/files/list?path=relative`、`POST /files/mkdir {"path":"relative/dir"}` | 400 |
| `/docker/containers/abc%3Bid/action`（分号注入） | 400 |
| 超长（129 字符）容器 ID | 400 |
| `/services/..%2F..%2Fbin%2Fsh/unit`、`/services/foo%20bar/action`（unit 名校验） | 400/404/405 |
| `POST /terminal/sessions {"container":"; rm -rf /"}` | 400 |
| `/docker/compose/file?path=/etc/passwd`、含 `..` 路径 | 400（compose 白名单） |
| 静态资源路径穿越：`/../Cargo.toml`、`/..%2fCargo.toml`、`/%2e%2e/Cargo.toml`、`/static/../../etc/passwd`、`/api/v1/../../etc/passwd` | 均无泄漏、非 200 |
| 未知 API 路径 `/api/v1/nope` | JSON 404 |
| `/files/download?path=/etc/passwd` | 面板以 root 管理整机文件，绝对路径下载属设计能力（非穿越）；未出现 500 |

上述系统管理接口使用受控动作与参数校验；这些检查不涵盖可执行任意命令的终端、计划任务或 Agent 工作负载。

## 4. 限流、响应头与审计脱敏

- 登录限流：连续 5 次错误密码后第 6 次起返回 429，且限流窗口内正确密码同样被拒绝（防爆破）；默认 `login_max_attempts=5`、`login_lockout_minutes=15`。
- 首页 HTML 响应头：`Content-Security-Policy`（`default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' ws: wss:; object-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'`）、`X-Content-Type-Options: nosniff`、`X-Frame-Options: DENY`、`Referrer-Policy: no-referrer`、`Permissions-Policy: camera=(), microphone=(), geolocation=()`。
- API 响应：`Cache-Control: no-store` + `nosniff`。
- 审计脱敏：`/audit/logs` 全部记录中检索不到登录/初始化密码明文；`password*`/`token*`/`secret*`/`authorization`/`cookie` 字段在写入前由 `sanitize_json` 替换为 `***`。

## 5. 已接受的边界与后续建议

1. **权限模型**：当时的单管理员检查不能覆盖当前多用户 RBAC、资源作用域、外部认证与 TOTP。上线前需按角色验证实际授权范围。
2. **CSP 的 `style-src 'unsafe-inline'`**：NSH 运行时以内联样式渲染组件，暂不能去掉；脚本侧已无 `unsafe-inline`，仅允许 `wasm-unsafe-eval`（WASM 应用必需）。
3. **`connect-src ws: wss:`**：为兼容通过任意主机名/IP 访问时同源 WebSocket 而放开 scheme；如需更严格可在固定域名反代下收窄为 `'self'`。
4. **Docker 模块**：依赖 `/var/run/docker.sock`（等同 root 权限）；面板本身即以 root 运行。未启用 Docker 的宿主机不受影响。
5. **依赖风险**：发布前核对当前锁文件的依赖审计结果；历史接口断言不能替代依赖审计。

## 6. 复现方式

审计脚本为一次性测试脚本（未入库，避免携带测试凭据硬编码）。核心步骤：
1. `cargo build --release -p zaook-server`
2. 用临时 `--data-dir` 与随机 `--port` 启动实例；
3. 使用 Python 标准库对上述 24 个接口发送未登录请求、对 10 个写接口发送缺 CSRF 请求、对注入/穿越用例断言状态码、对 WebSocket 做未登录握手、对静态路径用原始 TCP 发送未规范化路径；
4. 查看首页响应头与 `/audit/logs` 原文。

## 7. 当前部署需单独验证的项目

- 在目标环境核对 HTTPS、可信代理、真实来源 IP、安全入口、会话与 WebSocket 授权，并保留独立管理通道。
- Agent 模块与执行开关默认关闭。启用前检查仓库、供应商 CLI、门禁命令和运行身份；Git worktree 不是操作系统沙箱。
- 在隔离环境用原主密钥演练面板恢复，另行验证网站文件、数据库导入和服务启动。备份范围与密钥保管见[部署指南](deployment.md#7-备份恢复与自检)。
