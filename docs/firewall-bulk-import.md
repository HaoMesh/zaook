# 防火墙规则批量导入

批量导入用于一次性提交一批端口 / IP 规则，在写入系统防火墙前完成逐行校验、去重与预览（dry-run），确认后才按顺序应用。适用于 UFW、firewalld 与 nftables 三个后端，复用现有单条规则的校验器与串行化写锁。

## 行格式

每行一条规则，忽略空行与 `#` 开头的整行注释：

```text
<action> <protocol> <port> [source] [# comment]
```

- `action`：沿用单条规则校验器，仅支持 `allow`、`deny`。
- `protocol`：沿用单条规则校验器，仅支持 `tcp`、`udp`。
- `port`：单个端口（`1–65535`）或起止有序的范围，`a:b` 与 `a-b` 两种写法都会规范化为 `a:b` 内部表示；不接受 `any`、逗号分隔或越界端口。
- `source`：可选，省略或填 `any` / `*` 表示任意来源（Anywhere）；否则必须是 IPv4 / IPv6 地址或 CIDR 网段，校验规则与单条添加一致。
- `# comment`：可选备注，最多 64 个字符，不能包含控制字符。由于 firewalld 不保存备注，备注仅保留在 UFW / nftables 规则与面板审计日志中。

限制与安全校验：

- 单次最多 200 行；超过时接口返回 `400 bulk_too_many_lines`。
- 单行不超过 512 字节；超长行逐行拒绝，原因码 `line_too_long`。
- 禁止控制字符与 shell 元字符（`$`、`` ` ``、`;`、`|`、`&`、`\`、引号、尖括号、括号等），命中时整行拒绝，原因码 `shell_meta`。
- 仍复用防误锁校验：不限来源拒绝 SSH 或面板端口、拒绝覆盖本机 / 局域网 / 当前 SSH 来源的规则会在预览阶段被拒绝（`lockout_guard`）。
- 被拒绝行的 `raw` 会经审计脱敏并截断到最多 160 个字符（例如 `token=...` 变为 `token=***`）。

示例：

```text
# 放行 Web 与内部管理网段
allow tcp 80 0.0.0.0/0 # web
allow tcp 443 10.0.0.0/8 # secure
deny udp 53 198.51.100.0/24
allow tcp 8000-9000 any # range
```

## 接口

`POST /api/v1/firewalls/rules/bulk`

请求体：

```json
{
  "lines": ["allow tcp 80 0.0.0.0/0 # web"],
  "dry_run": true
}
```

- `dry_run` 缺省为 `true`（安全默认值）。
- `lines` 为空时即使 `dry_run = false` 也不会修改防火墙，响应中的 `dry_run` 仍为 `true`。
- 响应：

```json
{
  "dry_run": true,
  "accepted": [
    {"line": 1, "action": "allow", "protocol": "tcp", "port": "80", "source": "0.0.0.0/0", "comment": "web"}
  ],
  "rejected": [
    {"line": 2, "raw": "...", "reason": "invalid_port: ..."}
  ],
  "skipped_duplicates": 1,
  "applied": 0,
  "failed": []
}
```

`line` 为输入中从 1 开始的行号。`reason` 采用 `<错误码>: <说明>` 格式，便于界面展示与日志检索。

## 处理流程

1. **逐行解析与校验**：产出 `accepted` 候选与 `rejected` 列表；空行与整行注释不计入。
2. **去重**：对解析成功的规则按 `(action, protocol, port, source)` 去重（忽略备注与行号），同时与当前防火墙状态 `Status.rules` 中规范化后完全相同的规则去重，跳过的数量记入 `skipped_duplicates`。
3. **预览（dry-run）**：`dry_run = true` 或没有任何可解析规则时，只读取当前防火墙状态用于去重，绝不写入任何规则，`applied` 恒为 `0`、`failed` 为空。
4. **受控应用**：`dry_run = false` 且存在可应用规则时，在同一个写锁内逐条调用现有单条添加逻辑（同一后端），按输入顺序写入。
5. **失败语义**：任一条规则写入失败会立即停止继续尝试剩余规则，避免留下半套策略；此前已成功的规则保留。响应中 `applied` 为成功条数，`failed: [{ "line", "reason" }]` 指出失败行与原因；全部成功时 `applied = accepted.len()` 且 `failed` 为空。

## 前端确认流程

「端口规则」Tab 工具栏的「批量导入」按钮打开弹窗：

1. 在多行文本框粘贴规则，查看格式说明与 200 行限制。
2. 点击「校验预览」调用 `dry_run = true`，展示可导入 / 拒绝 / 重复统计以及拒绝行明细。
3. 仅当预览通过（无拒绝行且存在可导入规则）时「确认应用」可用；点击后弹出二次确认警告「将修改防火墙规则」，确认后才以 `dry_run = false` 提交。
4. 应用结果通过 inline alert 与失败行表格展示成功数、失败行与原因；只读角色无法打开或提交批量导入，请求期间界面处于 busy 状态防止重复提交。

## 权限与审计

- 权限沿用 `/firewalls/*`：读取状态需要 `firewalls.read`，`POST /firewalls/rules/bulk` 需要 `firewalls.manage`。
- 每次请求（包括 dry-run 与校验失败）都会写入审计动作 `firewall.rules.bulk`，`detail` 包含输入行数、是否 dry-run、accepted / rejected / skipped_duplicates / applied / failed 数量。

## 后端差异

- **UFW**：逐条执行现有 `ufw <action> proto <proto> from <source> to any port <port> [comment ...]` 命令。
- **firewalld**：启用状态下逐条写入永久规则并重载；停用时首条即失败并终止后续导入。
- **nftables**：逐条提交自管表 `inet zaook_filter`；首条规则建表建链后后续使用更新后的状态继续写入。备注同样受 nftables 121 字节限制约束。