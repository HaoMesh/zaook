# CrowdSec 集成（只读状态与实时决策面板）

面板「网络与防火墙 → CrowdSec」页签提供 CrowdSec 的只读监控视图：查看 `cscli` 可用性、Security Engine 与 bouncer 的安装/服务状态，以及当前活跃封禁决策。页面不会修改 CrowdSec 配置、引擎状态或封禁列表。

## 检测与执行机制

CrowdSec 分为三层，面板只读取状态，不接管决策执行：

1. **Security Engine（日志与行为检测）**：采集 SSH、Nginx、系统日志与 AppSec 事件，通过场景（scenarios）识别扫描、爆破、爬虫等行为，生成带过期时间的 decision。
2. **AppSec / Coraza（OWASP CRS）**：基于 Coraza 执行 OWASP Core Rule Set，对 HTTP 请求做 WAF 层检测，并将命中结果送入 Security Engine。
3. **Bouncer（决策执行）**：Nginx bouncer 在反向代理层拦截请求，`cs-firewall-bouncer` 通过 nftables / iptables / ipset 等封禁 IP，并消费社区众包决策。

面板通过固定 argv 调用本机命令（**不经过 shell**）：

- `<cscli> --version` 与 `<crowdsec> --version`、`<bouncer> --version`：探测安装与版本号；找不到二进制时标记 `installed=false`，不报错。
- `<systemctl> is-active -- crowdsec`：Security Engine 服务状态；优先检查 `crowdsec-nginx-bouncer`，若为非活跃则回退检查 `crowdsec-firewall-bouncer`。状态归一化为 `active` / `inactive` / `unknown` / `unavailable`（systemctl 不存在时为 `unavailable`）。
- `<cscli> decisions list -o json`（超时 5 秒）：读取活跃决策并展平展示，默认最多 100 条、夹在 1..=200。

## 环境变量

仅影响面板读取命令的位置与展示条数，不涉及写操作：

| 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `ZAOOK_CROWDSEC_CLI_BIN` | `cscli` | `cscli` 可执行文件路径 |
| `ZAOOK_CROWDSEC_BIN` | `crowdsec` | `crowdsec` 可执行文件路径 |
| `ZAOOK_CROWDSEC_BOUNCER_BIN` | `cs-firewall-bouncer` | bouncer 可执行文件路径（用于安装探测） |
| `ZAOOK_SYSTEMCTL_BIN` | `systemctl` | `systemctl` 可执行文件路径 |
| `ZAOOK_CROWDSEC_DECISION_LIMIT` | `100` | 决策展示上限，夹在 `1..=200` |

面板进程需要对上述二进制有执行权限；若以非 root 运行，`cscli decisions list` 可能因数据库权限不足而失败，此时页面显示 `crowdsec_decisions_unavailable` 提示但组件状态仍可见。

## 接口与 JSON 决策字段

`GET /api/v1/security/crowdsec`（权限 `firewalls.read`，动作 `security.crowdsec.status`）：

```json
{
  "cscli_available": true,
  "engine": { "installed": true, "service": "active", "version": "1.7.8" },
  "bouncer": { "installed": true, "service": "active", "name": "crowdsec-nginx-bouncer" },
  "decisions": [
    {
      "id": 123,
      "value": "1.2.3.4",
      "type": "ban",
      "scope": "Ip",
      "reason": "crowdsecurity/http-probing",
      "until": "2026-12-31T12:00:00Z",
      "country": ""
    }
  ],
  "decisions_truncated": false,
  "decisions_error": null,
  "guide": ["..."]
}
```

`cscli decisions list -o json` 的顶层为数组，每项含 `id`、`reason`、`decisions: [{id, value, type, scope, until, country}]`。后端展平内层 `decisions` 并沿用所属项的 `reason`；超出上限时置 `decisions_truncated=true`。所有文本均做脱敏、去控制字符与单行 ≤200 字符截断。

当 `cscli` 缺失、命令超时或 JSON 非法时仍返回 200 与完整状态，`decisions: []`、`decisions_error: "crowdsec_decisions_unavailable"`，页面不会整页报错。

## 与面板内置防护的分工

| 层次 | 负责方 | 说明 |
| --- | --- | --- |
| HTTP 行为与 OWASP CRS | CrowdSec AppSec / Coraza + Nginx bouncer | 众包与行为分析，按场景产生 decision，可与 Nginx 层联动拦截 |
| 本机入侵防护 | Fail2ban | 基于本机日志 jail 的短周期封禁/解封，面板「Fail2ban」页签可管理 |
| 本机防火墙规则与防误锁 | 面板内置 IP 封禁、端口规则、Docker 端口卫士、GeoIP | 写操作前执行回环/内网/当前 SSH 客户端防误锁校验，默认只生成待确认计划 |
| 状态观测 | 本页 CrowdSec 面板 | 只读展示 CrowdSec 引擎、bouncer 与实时决策，无写操作 |

建议避免同一 IP 被多层重复封禁：CrowdSec 负责跨主机共享的行为情报，面板内置规则负责本机放行与防误锁基线。只读角色（viewer）可以正常查看本页。

## 参考链接

- CrowdSec 仓库：<https://github.com/crowdsecurity/crowdsec>
- Nginx bouncer 文档：<https://docs.crowdsec.net/u/bouncers/nginx>
- `cscli decisions list` 文档：<https://docs.crowdsec.net/docs/cscli/cscli_decisions_list>
- Coraza / OWASP CRS：<https://coraza.io/>、<https://github.com/coreruleset/coreruleset>
