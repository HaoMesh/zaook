# 网站运行时托管（Website Runtime）

站点模块支持对标宝塔面板的项目托管能力，数据库表结构不变（`websites.kind` 为 TEXT），应用运行配置存放在既有 `settings` JSON 的 `app` 字段。

## 站点类型 `kind`

| kind | 说明 | 目录 / 上游 | Nginx 行为 |
| --- | --- | --- | --- |
| `static` | HTML 静态站点 | 需要 `root_dir` | `root` + `index.html index.htm`；配置 rewrite 时 `.php` 返回 404 |
| `php` | PHP-FPM 站点 | 需要 `root_dir`，`settings.php_fpm` 必填 | `index index.php ...` + `fastcgi_pass <php_fpm>` |
| `proxy` | 反向代理 | 需要 `upstream`（`host:port`） | `proxy_pass http://<upstream>`，无 `root` |
| `node` / `python` / `go` / `other` | 面板托管应用进程 + 反向代理 | 需要 `root_dir` 与 `settings.app` | 默认 `location /` 代理到 `http://127.0.0.1:<app.port>`，开启 WebSocket 头；无 `root` |

网页端将 7 种底层类型归并为 6 个独立分类页（页面顶部切换）：`传统网站`（`static` 与 `php` 统一管理，列表显示「HTML 静态」或「PHP <版本>」徽章）、`Node.js 项目`、`Python 项目`、`Go 项目`、`通用进程`、`反向代理`。每个分类只展示本分类站点与数量，右上角「新建」自动锁定当前分类；在「传统网站」添加站点时可选择 `HTML 静态` 或 `PHP 项目` 及 PHP-FPM 版本（优先使用本机探测结果，另提供常用版本快捷填入）；`#/website/<kind>` 可直接定位分类（旧 `static`/`php` 地址仍指向「传统网站」），编辑对话框内不再切换底层类型。

自定义 `proxies`（含 `path == "/"` 覆盖默认根代理）、`redirects`、`hotlink`、`extra`、日志开关对全部类型继续生效。

创建站点时可勾选「初始化默认首页」（`seed_index: bool`，默认不传为 false）：仅对 `static` / `php` 新站且目录中尚无同名 `index.html` / `index.php`（含符号链接）时尽力生成示例首页，绝不覆盖已有文件；列表支持按站点名/域名/目录搜索，已启用站点提供「访问」快捷入口（按 TLS 与监听端口生成链接，通配域名不生成）；行内「日志」直接打开该站点的「日志与流量」弹窗，「文件」跳转到文件管理器并定位到站点根目录（反向代理站点无目录入口）。

## 性能与上传优化

`settings` 额外提供以下结构化选项（网页端位于「配置」标签，均写入生成的 Nginx 配置）：

| 字段 | 类型 | 默认 | 行为 / 校验 |
| --- | --- | --- | --- |
| `gzip` | bool | `false` | 开启后注入 `gzip on`、`gzip_vary`、`gzip_comp_level 5`、`gzip_min_length 1024` 与常用文本/JSON/JS/SVG 类型 |
| `cache_days` | u16 | `0` | `0` 关闭；`1-365` 时对静态资源正则 location 设置 `expires <N>d;` 并关闭访问日志 |
| `client_max_body_mb` | u32 | `0` | `0` 沿用默认 64m（或 `extra` 显式值）；`1-4096` 渲染 `client_max_body_size <N>m;` |
| `autoindex` | bool | `false` | 本地站点（static/php）开启目录浏览 |
| `index_files` | string | `""` | 最多 8 个、每个 ≤64 字节，仅 `[A-Za-z0-9._-]` 且不得为 `..`；留空按类型使用默认 `index` 指令 |
| `http2` | bool | `false` | 配置 TLS 证书时输出 `http2 on;`；无证书时自动清空 |
| `force_https` | bool | `false` | 配置 TLS 证书且监听端口非 80 时，额外生成 80 端口 `return 301 https://$host...` 跳转块 |
| `hsts` | bool | `false` | 配置 TLS 证书时添加 `Strict-Transport-Security` 响应头 |

`settings.php_fpm` 接受 `host:port` 或 `unix:/绝对路径.sock`（路径不含 `..`、空白与控制字符，最长 200 字节）；非 `php` 类型保存时自动清空 `php_fpm`，非运行时类型自动清空 `app`。伪静态模板新增 `SPA`（`try_files $uri $uri/ /index.html;`），共 6 项。

## `settings.app` 字段

| 字段 | 类型 | 默认 | 校验 |
| --- | --- | --- | --- |
| `runtime` | string | `""` | trim 后为空或 ≤128 字节，仅 `[A-Za-z0-9_./+-]`，作为元数据并注入 `ZAOOK_RUNTIME` |
| `command` | string | `""` | trim 后非空、≤1024 字节、无控制字符/换行、首字符不为 `#`；由 `/bin/sh` 执行 |
| `port` | u16 | `0` | 运行时类型必须 1..=65535 且不等于站点 `listen_port` |
| `env` | string | `""` | ≤4096 字节、≤64 行非空，每行 `KEY=VALUE`（KEY 匹配 `[A-Za-z_][A-Za-z0-9_]*`，VALUE 允许 `=`、空值，不含控制字符） |
| `auto_restart` | bool | `true` | `true` → systemd `Restart=on-failure`，`false` → `Restart=no` |

## `settings.auth` 字段（目录保护 / Basic Auth）

对标宝塔面板「网站目录保护 / 密码访问」，对整站 server 块启用 HTTP Basic Auth：

| 字段 | 类型 | 默认 | 说明 / 校验 |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | `true` 时向 Nginx server 块注入 `auth_basic "zaook protected";` 与 `auth_basic_user_file <htpasswd_dir>/<name>.htpasswd;`；`false` 时清空 `username` 与 `password_hash`，配置不再引用 htpasswd |
| `username` | string | `""` | 启用时必填，1-64 字节，仅 `[A-Za-z0-9_.-]` 且不以 `-` 开头或结尾 |
| `password_hash` | string | `""` | 仅服务端保存 APR1 哈希（`$apr1$<salt>$<digest>`）；响应、数据库和审计日志绝不返回或记录明文密码 |
| `password` | string（仅写入） | `""` | 表单提交字段，`settings.auth.password` 经 stdin 传给 `openssl passwd -apr1 -salt <8 位随机字母数字> -stdin` 生成哈希后立即丢弃、不序列化；非空时须 8-128 字节且无控制字符；编辑时留空且已有 `password_hash` 则保留原哈希 |

## `settings.access` 字段（IP 黑白名单 / 访问限制）

对标宝塔面板「网站访问限制 / IP 黑白名单」，对整站 server 块控制客户端 IP 访问，网页端位于「配置」标签的「访问限制」区块（逗号、空白、换行或分号分隔输入，后端归一为规范 CIDR 文本后保存）：

| 字段 | 类型 | 默认 | 说明 / 校验 |
| --- | --- | --- | --- |
| `allow` | `Vec<String>` | `[]` | 允许访问的 IPv4、IPv6 或 CIDR；最多 64 条，非空时开启白名单模式 |
| `deny` | `Vec<String>` | `[]` | 拒绝访问的 IPv4、IPv6 或 CIDR；最多 64 条，非空且 `allow` 为空时开启黑名单模式 |

校验与归一化：纯 IP 自动补 `/32`（IPv4）或 `/128`（IPv6）；`<ip>/<prefix>` 的 prefix 为非负整数且 IPv4 ≤32、IPv6 ≤128；标准 `std::net::IpAddr` 解析 IP 并按规范格式输出（IPv6 压缩小写）。不允许空格、控制字符、注入分隔符、`all`/`any`/`*`，非法返回 400 `website_access_rule`。同列表内按规范文本去重、排序后归一保存。

Nginx 渲染顺序（紧跟 `auth_basic` 之后、正文 location 之前）：先输出全部 `deny <cidr>;`，再输出全部 `allow <cidr>;`；若 `allow` 非空则末尾输出 `deny all;`（白名单模式），否则若 `deny` 非空则末尾输出 `allow all;`（黑名单模式）；两者均为空时不输出任何 `allow`/`deny` 指令，保持原有配置字节级不变。Nginx 按首次匹配生效，重叠网段中 `deny` 优先。

`settings.access` 为推荐配置方式；`settings.extra` 仍使用既有的指令白名单校验，不解析、不合并 allow/deny，若通过其他方式手写相关指令由用户自行负责。

## `settings.waf` 与 `settings.security_headers`（内置 WAF 基线与安全响应头）

对标 Nginx 安全基线（`server_tokens off`、安全响应头、常见攻击特征拦截），在站点 server 块内提供**固定、无用户正则注入**的轻量 WAF 与标准响应头；不引入额外依赖，也不替换 Nginx，可与外部 WAF 生态叠加使用。网页端位于「配置」标签的「WAF 与安全响应头」区块。

| 字段（`settings.waf`） | 类型 | 默认 | 说明 / 校验 |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | 开启后注入 `server_tokens off;` 与基础特征拦截规则 |
| `level` | string | `"normal"` | 仅 `normal` / `strict`（trim 后精确匹配），`strict` 额外限制请求方法；非法返回 400 `website_waf_level` |
| `block_scanners` | bool | `false` | 默认关闭，避免误伤 `curl`、监控探针等正常客户端；开启后按 UA 特征返回 403 |
| `block_ai_bots` | bool | `false` | 默认关闭；开启后按常见 AI 训练/抓取爬虫 UA（GPTBot / ClaudeBot / Bytespider / CCBot / PerplexityBot 等）返回 403 |
| `max_query_len` | u16 | `0` | `0` 不限制；启用时须为 `64..=8192`，越界返回 400 `website_waf_query_len` |
| `max_header_kb` | u16 | `0` | `0` 不额外设置；启用时须为 `4..=64`，越界返回 400 `website_waf_header_kb` |

| 字段（`settings.security_headers`） | 类型 | 默认 | 说明 |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | 总开关；仅在开启时按下列开关输出响应头 |
| `nosniff` | bool | `true` | `X-Content-Type-Options: nosniff` |
| `frame` | bool | `true` | `X-Frame-Options: SAMEORIGIN` |
| `referrer` | bool | `true` | `Referrer-Policy: strict-origin-when-cross-origin` |
| `permissions` | bool | `true` | `Permissions-Policy: camera=(), microphone=(), geolocation=()` |
| `csp` | bool | `false` | `Content-Security-Policy: default-src 'self' 'unsafe-inline' 'unsafe-eval' data: https:;`，默认关闭以免破坏内联脚本 |

关闭时的归一化：`waf.enabled == false` 时 `waf` 重置为默认值（`level = "normal"`、`block_scanners = false`、两个上限归 `0`），`security_headers.enabled == false` 时重置为默认值（除 `enabled`/`csp` 外各开关为 `true`），不因禁用状态残留脏配置报错或渲染。

Nginx 渲染顺序与规则（位于 `auth_basic` / `allow` / `deny` 之后、正文 location 之前，全部为固定字符串）：

- `waf.enabled`：`server_tokens off;`；
- 基础特征拦截（`normal` 与 `strict` 均输出）：
  - `if ($request_uri ~* "(\.\./|\.%2e|%2e%2e|/etc/passwd|/proc/self)") { return 403; }`
  - `if ($query_string ~* "(union[\+]?select|sleep\(|benchmark\(|<script|javascript:|into[\+]?outfile)") { return 403; }`
  - `if ($request_uri ~* "(\$\{jndi:|%24%7bjndi:|class\.module\.classloader|php://filter|php://input|169\.254\.169\.254|/\.git/config|/\.env)") { return 403; }`（虚拟补丁：Log4Shell 原始/URL 编码 / Spring4Shell / PHP 过滤器链 / 云元数据 SSRF / 敏感文件探测）
- `level == "strict"`：`if ($request_method !~ ^(GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)$) { return 405; }`；
- `block_scanners`：`if ($http_user_agent ~* "(sqlmap|nikto|masscan|acunetix|nessus|nmap|wpscan|dirbuster|gobuster|hydra)") { return 403; }`；
- `block_ai_bots`：`if ($http_user_agent ~* "(gptbot|claudebot|anthropic-ai|bytespider|ccbot|amazonbot|meta-externalagent|google-extended|perplexitybot|diffbot|oai-searchbot|applebot-extended)") { return 403; }`；
- `max_query_len > 0`：`if ($query_string ~ ".{<N>}") { return 414; }`；
- `max_header_kb > 0`：`large_client_header_buffers 4 <N>k;`；
- `security_headers.enabled`：按开关输出（均带 `always`）：
  - `add_header X-Content-Type-Options "nosniff" always;`
  - `add_header X-Frame-Options "SAMEORIGIN" always;`
  - `add_header Referrer-Policy "strict-origin-when-cross-origin" always;`
  - `add_header Permissions-Policy "camera=(), microphone=(), geolocation=()" always;`
  - `add_header Content-Security-Policy "default-src 'self' 'unsafe-inline' 'unsafe-eval' data: https:;" always;`

误报与注意事项：

- `max_query_len` 基于 Nginx 原始 `$query_string` 字节长度匹配（`{N}` 为重复次数），不解析解码后的参数；URL 百分号编码会使实际字符膨胀（单个中文或特殊字符可占 3-9 字节），请为真实业务参数预留余量，避免误伤正常长查询串。
- 基础特征对 `union select`、`sleep(`、`<script`、`javascript:` 等做宽松大小写不敏感匹配，正常业务若在查询串中合法传递这些字面量（如代码搜索、富文本预览）会被拦截，此时可关闭 WAF 或改用外部 WAF 的定制规则。
- 扫描器 UA 拦截默认关闭，避免误伤 `curl`、健康检查与自动化脚本；开启后仅按 UA 关键字匹配，不能替代基于行为的反爬方案。
- CSP 默认关闭；开启的预设允许 `'unsafe-inline'`、`'unsafe-eval'`、`data:` 与 `https:` 以兼容常见站点，但若站点仅自托管脚本可进一步收紧（通过 `settings.extra` 追加更严格的 `add_header` 时请注意 Nginx `add_header` 在子级 location 声明后会覆盖继承语义）。
- 启用 WAF 会输出 `server_tokens off;`，请勿在 `settings.extra` 中再写 `server_tokens`，避免 Nginx 报重复指令错误。
- 内置规则是站点级基线防护，不替代应用自身鉴权、输入校验与补丁管理。

## `settings.rate_limit` 字段（请求速率限制 / 防 CC）

对标 2026 Nginx 安全基线的请求速率限制（`limit_req_zone` + `limit_req`），用于缓解暴力探测与 CC 冲击；网页端位于「配置」标签的「WAF 与安全响应头」区块内的「请求速率限制」控件（开关 + `5 / 10 / 30 / 60 rps` 快捷芯片 + 自定义 rps 与 burst 输入）。

| 字段 | 类型 | 默认 | 说明 / 校验 |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | 仅当此项与站点 `enabled` 同时为真时渲染站点级 `limit_req` 指令 |
| `requests_per_sec` | u16 | `10` | 启用时须为 `1..=1000`，对应全局 `rate=<N>r/s`；非法返回 400 `website_rate_limit` |
| `burst` | u16 | `20` | 启用时须为 `0..=1000`，对应 `burst=<N> nodelay`；非法返回 400 `website_rate_limit` |

关闭时的归一化：`enabled == false` 时整个 `rate_limit` 重置为默认值（`requests_per_sec = 10`、`burst = 20`），不因禁用状态残留脏配置报错或渲染。

### 站点级指令渲染

在所有已启用且开启速率限制的站点 server 块内（`auth_basic` / `allow` / `deny` / WAF / 安全响应头之后、正文 location 之前）输出：

```nginx
limit_req zone=zaook_rl_<name> burst=<burst> nodelay;
limit_req_status 429;
```

zone 名为 `zaook_rl_<site_name>`，由已通过 `valid_name` 校验（`[a-z0-9-]`）的站点名将 `-` 替换为 `_` 得到，适配 Nginx zone 标识符；`nodelay` 表示突发请求立即处理而不排队，超过 `burst` 的请求直接返回 `429`。预览新站接口 `/website/preview` 使用同一渲染函数，可在保存前看到最终指令。

### 全局 zone 文件与回滚

Debian/Ubuntu 默认 `/etc/nginx/nginx.conf` 的 `http { include /etc/nginx/conf.d/*.conf; }` 会加载全局 zone 文件 `<ZAOOK_WEBSITE_CONF_DIR>/zaook-rate-limits.conf`（默认 `/etc/nginx/conf.d/zaook-rate-limits.conf`）：

```nginx
# Managed by zaook website module (global limit_req_zone). Do not edit by hand.
limit_req_zone $binary_remote_addr zone=zaook_rl_blog:1m rate=10r/s;
limit_req_zone $binary_remote_addr zone=zaook_rl_api:1m rate=30r/s;
```

- 由面板根据数据库中最新站点集合（含本次候选站点）自动生成，按 zone 名排序去重；以 `$binary_remote_addr` 为键、每 IP 1 MiB 共享内存区。
- 写入采用同目录临时文件 + `rename` 原子替换（`0644`），捕获前拒绝软链接与非普通文件；全程在 `SITE_CHANGES` 锁内执行。
- `create` / `update` / `set_enabled`（启用、停用）/ `remove` 均先捕获 `zaook-rate-limits.conf` 与站点 conf 快照，再写全局 zone 文件、写站点 conf、`nginx -t`、`nginx -s reload`；任一步失败同时恢复全局 zone 文件与站点 conf 快照并回滚数据库事务（若已 reload 则对恢复后的配置再次校验并重载），保证 `nginx -t` 始终通过。
- 即使没有任何启用速率限制的站点，仍保留仅含注释头的空文件，绝不删除 nginx.conf 的 include 文件，避免 reload 风险。

### 规则自测与 403/405 命中统计

- **规则自测**：网页端「配置」标签的 WAF 区块下新增「规则自测」卡片，默认方法 `GET`、URI `/`，可填写查询串与 User-Agent；点击「测试规则」时以当前草稿的 `waf` 配置快照调用 `POST /api/v1/website/waf/test`，展示放行（`Tone::Success`）或拦截（`Tone::Danger` + 状态码 + 规则 key 文案，如 `website.waf_rule_injection`）。后端 `rules::evaluate_waf` 是纯函数，仅按与 `render_protection` 一致的固定规则本地计算首个命中项，**不发起真实 HTTP 请求**，也不编译用户提供的正则。
- **命中统计**：「日志与流量」标签顶部新增 WAF 拦截概要徽章（如「WAF 拦截 12 次（403/405 样本）」），从已读取的 `Logs.traffic` 汇总状态码 `403`（路径穿越、注入、扫描器）与 `405`（strict 方法限制）请求数，无命中时显示 0；**不新增网络请求**。访问日志采样自 `GET /website/{id}/logs` 的末尾 256 KiB、最多 200 行（跳过两端不完整记录，按 Nginx combined 日志解析状态码与响应字节数），因此该数字是样本统计而非全量计数；414（查询串过长）不纳入该徽章。
- **拦截来源 IP 与封禁联动**：`GET /website/{id}/logs` 另返回 `blocked_ips`（403/405/429 样本按命中次数排序，最多 10 个合法 IPv4/IPv6）；日志页展示来源 IP、命中次数与最近状态码，行内「封禁」按钮先以 `confirm: false` 调用 `POST /firewall/ip-bans` 预览防火墙计划并执行防误锁校验，二次确认后以 `confirm: true` 应用。源码 IP 仅来自 Nginx combined 日志首字段，反向代理后需由前置代理正确传递客户端 IP。

`POST /website/waf/test` 契约：

| 项目 | 说明 |
| --- | --- |
| 权限 | 沿用 `/website/*` 规则：`POST` 需要 `website.manage`；审计动作 `website.waf.test` |
| 请求体 | `{"waf": Waf, "method": "GET", "uri": "/", "query": "", "user_agent": ""}`；`method`/`uri`/`query`/`user_agent` 均 ≤4096 字节、无控制字符，`method` 仅 `[A-Za-z]{3,16}`；`waf` 需通过 `Waf::validate` 级别与上限校验，非法返回 400 `website_waf_test_invalid`（`waf` 本身非法返回对应 `website_waf_*` 错误码） |
| 响应体 | `ApiResponse<WafTestResult>`：`{"blocked": bool, "status": u16, "rule": String}`；放行时 `blocked=false, status=200, rule=""`；拦截时 `blocked=true`，`status` 为 `403`/`405`/`414`，`rule` 为 `path_traversal`、`injection`、`method_not_allowed`、`scanner`、`query_too_long` 之一 |
| 规则顺序 | 与 Nginx `if` 渲染顺序一致：`path_traversal` → `injection` → `method_not_allowed`（strict）→ `scanner`（block_scanners）→ `query_too_long`（max_query_len）；`waf.enabled == false` 时恒放行；`max_header_kb` 是缓冲区设置，不产生拦截命中 |

外部 WAF / 反爬生态参考（可作为独立服务或 Nginx 模块与本站点配置配合）：

- [CrowdSec](https://github.com/crowdsecurity/crowdsec)：Coraza/OWASP CRS AppSec 组件与众包 IP 情报
- [BunkerWeb](https://github.com/bunkerity/bunkerweb)：面向 Nginx 的安全 Web 服务器封装
- [Coraza](https://github.com/corazawaf/coraza)：Go 实现的 OWASP CRS 兼容 WAF 引擎
- [SafeLine](https://github.com/chaitin/SafeLine)：自托管 Web 应用防火墙
- [Anubis](https://github.com/TecharoHQ/anubis)：基于工作量证明（PoW）的 AI 爬虫防护

htpasswd 文件与环境变量：

- 目录：`ZAOOK_WEBSITE_HTPASSWD_DIR`，默认 `/etc/nginx/zaook-htpasswd`；文件路径 `<dir>/<name>.htpasswd`，权限 `0644`（仅保存 APR1 哈希、无明文密码，需供 nginx worker 读取），内容 `<username>:<password_hash>\n`，拒绝软链接。
- OpenSSL 可执行文件：`ZAOOK_OPENSSL_BIN`，默认 `openssl`；密码只经 stdin 传递，不进入 argv 或进程列表，命令失败/输出不符合 `$apr1$` 形式时返回 400 `website_auth_hash_failed`（错误信息经脱敏）。
- 保存/改名/启用时先捕获原 htpasswd 与 Nginx 配置快照，按需写入新 htpasswd，再 `nginx -t`、`nginx -s reload`；任一失败按快照恢复 htpasswd（或删除新建文件）与 Nginx 配置并回滚数据库事务。停用或关闭 Basic Auth 时可保留 htpasswd 文件但配置不引用；删除站点时删除对应 htpasswd 文件。
- 渲染接口 `render_config` 通过 `WebsitePaths::from_env().htpasswd_dir` 计算 htpasswd 路径；实际发布使用同一 `WebsitePaths` 实例。

保存站点时对需要 `root_dir` 的类型尽力执行 `create_dir_all`（无权限或卷未挂载时不阻断保存，Nginx/systemd 会如实暴露运行时错误）；若路径存在但不是目录，返回 400 `website_root_unavailable`。删除站点不删除站点目录。

## systemd 脚本与单元

- 单元目录：`ZAOOK_APP_UNIT_DIR`，默认 `/etc/systemd/system`。
- 单元文件：`zaook-app-<name>.service`（0644）。
- 启动脚本：`zaook-app-<name>.sh`（0755），由 `/bin/sh` 执行，原子写入：

```sh
#!/bin/sh
# Managed by zaook website module: <name>
cd '<root_dir>' || exit 1
export PORT='<app.port>'
export ZAOOK_SITE='<name>'
export ZAOOK_RUNTIME='<runtime>'
export KEY='VALUE'
<app.command 原文>
```

单元内容要点：`WorkingDirectory="<转义 root_dir>"`、`ExecStart=/bin/sh "<转义脚本路径>"`、`Restart=on-failure|no`、`RestartSec=3`、`KillMode=mixed`、`WantedBy=multi-user.target`。systemd 路径转义将 `%` 变为 `%%`，并转义双引号内的 `\` 和 `"`；shell 环境变量值按单引号转义。

站点保存、启用、重命名、禁用、删除时，在 nginx 校验/重载及数据库事务的提交闭包内同步 systemd：

- 启用且为运行时类型：写脚本与单元，依次 `daemon-reload`、`enable <unit>`、`restart <unit>`；任一步失败恢复旧文件并 best-effort `daemon-reload`（必要时重启旧单元），回滚 nginx 与数据库事务。
- 禁用、删除或不再为运行时类型：`disable --now <unit>`、删除脚本与单元、`daemon-reload`。
- 非运行时站点不调用 systemctl。

可执行文件路径环境变量：`ZAOOK_SYSTEMCTL_BIN`（默认 `systemctl`）、`ZAOOK_JOURNALCTL_BIN`（默认 `journalctl`）；另有 `ZAOOK_WEBSITE_CONF_DIR`、`ZAOOK_NGINX_BIN`、`ZAOOK_NGINX_PID`。

## 新增 API

| 方法 | 路径 | 权限 | 说明 |
| --- | --- | --- | --- |
| GET | `/website/runtimes` | `website.read` | 返回 `RuntimeInventory`：`php_fpm`、`node`、`python`、`go` 四组可用运行时 |
| POST | `/websites/{id}/app/{action}` | `websites.manage` | `start` / `stop` / `restart`，返回 `AppStateItem { id, state }` |
| GET | `/website/{id}/app/logs` | `website.read` | 可选 `?lines=`（默认 200，夹在 1..=500），返回 `AppLogs { unit, lines }` |
| POST | `/website/waf/test` | `website.manage` | 本地预览固定 WAF 规则命中，返回 `WafTestResult { blocked, status, rule }`，不发起真实请求 |
| DELETE | `/website/{id}/logs` | `website.manage` | 原地清空该站点访问与错误日志，返回 `{"access_bytes": u64, "error_bytes": u64}`（清理前字节数） |

`GET /websites` 的 `WebsiteList` 新增 `apps: Vec<AppStateItem>`，仅包含运行时站点，顺序与 `items` 一致。`systemctl is-active -- <unit...>` 批量查询，状态为 `active|inactive|failed|activating|deactivating|reloading|unknown|unavailable`；二进制缺失或执行失败时全部为 `unavailable`。`journalctl -u <unit> -n <lines> --no-pager -o short-iso` 输出截断 256 KiB、最多保留最后 500 行。

运行时探测环境变量：

- `ZAOOK_PHP_FPM_DIR`（默认 `/run/php`）：递归扫描 `php*fpm*.sock` 与 `php-fpm*.sock`，生成 `unix:<绝对路径>` 并按值排序去重，如 `PHP 8.3-FPM`、`PHP-FPM (www)`。
- `ZAOOK_BIN_DIRS`（冒号分隔，默认 `/usr/local/bin:/usr/bin:/bin:/opt/bin`）：扫描可执行文件生成 `label · <绝对路径>`，匹配 `node`/`nodejs`/`node[0-9]*`、`python3`/`python3.[0-9]*`/`python`、`go`/`go[0-9]*`，每类最多 12 项。

### 站点日志清空 `DELETE /website/{id}/logs`

对标宝塔面板的「清空日志」，用于在排查或处置 WAF 攻击后重置单个站点的访问与错误日志。`GET /website/{id}/logs` 仍需 `website.read`，`DELETE` 需 `website.manage`（只读角色不可清空），审计动作 `website.logs.clear`，target 为 `<站点名>/<id>`，detail 含清理前 `access_bytes`、`error_bytes` 与 `id`。

| 项目 | 说明 |
| --- | --- |
| 处理范围 | 仅 `/var/log/nginx/zaook-<id>-access.log` 与 `/var/log/nginx/zaook-<id>-error.log` 两个固定路径；`id` 先经 `get_site` 确认存在，不存在返回 404 `website_not_found` |
| 截断方式 | 以 `O_NOFOLLOW` 打开后 `set_len(0)` **原地截断**，不删除、不 `rename`；因此无需 `nginx -s reopen`，Nginx 持有旧 fd 仍继续写入同一 inode，不会写到已取消链接的隐藏文件 |
| 容错 | 日志不存在视为 0 字节，不报错；已存在文件保留原 inode 与权限 |
| 安全 | 符号链接或非普通文件（目录、FIFO 等）一律拒绝并返回 400 `website_log_path`，不跟随、不修改目标内容 |
| 并发 | 全程持有 `SITE_CHANGES` 锁，在 `spawn_blocking` 中执行，避免与站点发布/配置写入并发 |
| 响应体 | `ApiResponse<Cleared>`：`{"access_bytes": u64, "error_bytes": u64}`，为清理前字节数 |

网页端「日志与流量」工具栏提供「清空日志」按钮（只读角色或执行中禁用），点击后经 `modal_frame` 二次确认弹窗展示警告，确认才发起 `DELETE /api/v1/website/{id}/logs`；成功后立即调用现有日志 `fetch()` 刷新视图并提示 `website.logs_cleared`，失败展示 `error_state`。

## 错误码

| 错误码 | 场景 |
| --- | --- |
| `website_invalid_kind` | `kind` 不在 7 种允许值中 |
| `website_invalid_root` | 非 proxy 站点根目录不是合法绝对路径 |
| `website_invalid_upstream` | proxy 站点上游地址不合法 |
| `website_invalid_ssl` | 证书/私钥路径不成对或不合法 |
| `website_fpm` | `php_fpm` 不是 host:port 或合法 unix socket |
| `website_php_fpm_required` | `php` 站点未填写 `php_fpm` |
| `website_app_command` | 应用启动命令为空、超长、含控制字符或以 `#` 开头 |
| `website_app_port` | 应用端口为 0 或与站点监听端口相同 |
| `website_app_env` | 环境变量超长、超行或格式不合法 |
| `website_app_runtime` | 运行时标识超长或含非法字符 |
| `website_cache_days` | 静态缓存天数超过 365 |
| `website_body_limit` | 上传大小限制超过 4096 MB |
| `website_index_files` | 默认文档超过 8 个、超长或含非法字符 |
| `website_force_https_port` | 开启强制 HTTPS 时站点监听端口仍为 80 |
| `website_root_unavailable` | 站点根目录存在但不是目录 |
| `website_auth_username` | 目录保护用户名超长、为空、含非法字符或以 `-` 开头/结尾 |
| `website_auth_password` | 目录保护密码不足 8 字节、超过 128 字节或含控制字符 |
| `website_auth_password_required` | 启用目录保护时既未提交密码也无既有 APR1 哈希 |
| `website_auth_hash_failed` | OpenSSL APR1 调用失败或输出不是 `$apr1$` 形式 |
| `website_auth_path` | htpasswd 目录或文件路径为软链接/非普通文件 |
| `website_access_rule` | IP 访问规则不是合法 IPv4/IPv6/CIDR、前缀越界、含空格/控制字符/通配符，或单列表超过 64 条 |
| `website_waf_level` | WAF 级别不是 `normal` 或 `strict` |
| `website_waf_query_len` | 查询串长度上限不是 `0` 且不在 `64..=8192` |
| `website_waf_header_kb` | 请求头缓冲区不是 `0` 且不在 `4..=64` |
| `website_waf_test_invalid` | WAF 自测请求字段超长、含控制字符或 `method` 不匹配 `[A-Za-z]{3,16}` |
| `website_rate_limit` | 启用速率限制时 `requests_per_sec` 不在 `1..=1000` 或 `burst` 不在 `0..=1000` |
| `website_rate_limit_path` | 全局 `zaook-rate-limits.conf` 或其临时文件为软链接/非普通文件 |
| `app_invalid_action` | 应用操作不是 start/stop/restart |
| `website_not_runtime` | 对非托管应用站点执行应用操作或读取应用日志 |
| `website_disabled` | 站点已禁用时执行应用启停 |
| `app_unit_failed` | 单元写入/启用/移除或 systemctl 调用失败 |
| `app_control_failed` | 应用启停命令失败 |
| `app_logs_failed` | 应用日志读取失败 |
