# zaook 部署与运维指南

适用版本：`0.1.3`。当前开发分支采用单一 SQLite schema 快照（`SCHEMA_EPOCH = 2`），不维护旧版本迁移链；正式启动会保全已有数据库与主密钥，遇到结构不兼容或密钥不可用时中止并给出诊断，不会自动归档重建或静默生成新密钥。确需重建时执行显式 `zaook-server db reset --yes`（原库及 WAL 文件会归档保留）。下文的计划保留、扩展业务备份、主密钥预检和 Agent CLI 配置指当前源码，不代表旧发布包已包含这些变更。
仓库地址：<https://github.com/HaoMesh/zaook>

> 说明：`zaook` 当前处于 `0.1.x` 开发阶段；`v0.1.3` 已提供 GitHub Release 双架构资产，可通过 `install.sh --version v0.1.3` 在线安装，或使用 `--package` 离线安装本地构建包，详见[第 3 章](#3-安装)。

---

## 目录

1. [系统要求](#1-系统要求)
2. [产物与目录布局](#2-产物与目录布局)
3. [安装](#3-安装)
4. [配置说明](#4-配置说明)
5. [升级与回滚](#5-升级与回滚)
6. [卸载](#6-卸载)
7. [备份、恢复与自检](#7-备份恢复与自检)
8. [日志与轮转](#8-日志与轮转)
9. [安全响应头与 CSP 说明](#9-安全响应头与-csp-说明)
10. [排障指南](#10-排障指南)
11. [开发构建与 CI](#11-开发构建与-ci)

---

## 1. 系统要求

### 1.1 支持的操作系统与架构

| 项目 | 要求 |
| --- | --- |
| 操作系统 | Debian 12 (bookworm)、Debian 13 (trixie)、Ubuntu 24.04 LTS |
| CPU 架构 | `x86_64`（amd64）、`aarch64`（arm64） |
| 初始化系统 | systemd（使用 `zaook.service` 单元管理进程） |
| 权限 | 安装、升级、卸载与运行服务均需 `root` |
| 网络 | 默认监听 `8080/tcp`；在线安装方式需可访问 `github.com` |

> 其他发行版（如 RHEL、Alma、Rocky、Alpine、CentOS Stream）未做验证。若在这些系统上部署，需要自行适配；`zaook.service` 依赖 systemd，因此 Alpine 这类非 systemd 系统不适用。

### 1.2 交付形式

`zaook` 以**单二进制**形式交付：`zaook-server`。前端为 WASM，已在编译期通过 `rust-embed` 内嵌进二进制，运行时**不需要**额外的前端目录、静态资源目录或 Node 进程。

这意味着：

- 不存在“前端部署目录”，也不需要配置 Nginx 去 `root` 指向某个 `dist/` 目录；
- 不必另行备份面板前端资源；升级仍需考虑数据库迁移和服务配置。
- 面板备份不等于整机备份。原主密钥、业务数据和日志的保管要求见[第 7 章](#7-备份恢复与自检)。

### 1.3 为什么必须以 root 运行

`zaook` 是**单机服务器运维面板**，它的功能会直接操作宿主机，而不是只做反向代理的纯 Web 应用。因此 systemd 单元中使用 `User=root`，安装脚本也要求以 root 执行。原因如下：

1. **Docker 模块权限**：面板需要通过 `/var/run/docker.sock` 访问 Docker 守护进程。该套接字的属主是 `root:docker`，普通用户默认无权访问。
2. **系统服务管理**：面板需要启停、查看本机 systemd 服务，而普通用户默认无权对系统单元执行 `systemctl` 操作。
3. **文件与配置管理**：面板需要读写 `/etc`、`/var/lib`、`/var/log` 等 root 属主的系统路径，才能完成主机配置运维。
4. **固定路径与权限模型**：`/var/lib/zaook` 为 `0700`、`/etc/zaook/config.toml` 为 `0600`，只有 root 能正确读写；如果改用非 root 运行，这些权限位将导致服务无法启动或数据目录不可用。

> 安全建议：既然服务以 root 运行，请**不要将 8080 端口直接暴露到公网**。推荐做法是让 `zaook` 监听 `127.0.0.1`，通过 Nginx 或 Caddy 提供 HTTPS 反向代理，并设置 `secure_cookie = true`。详见[第 4 章](#4-配置说明)与[第 9 章](#9-安全响应头与-csp-说明)。

---

## 2. 产物与目录布局

### 2.1 发布包命名与内容

发布包命名规则：

```
zaook-<ver>-linux-<arch>.tar.gz
zaook-<ver>-linux-<arch>.tar.gz.sha256
```

其中 `<ver>` 形如 `0.1.3`，`<arch>` 为 `x86_64` 或 `aarch64`。每个压缩包在同一目录下都会提供对应的 `.sha256` 校验文件。

解包后的目录结构为：

```
zaook-<ver>-linux-<arch>/
├── zaook-server          # 单二进制可执行文件（前端 WASM 已内嵌）
├── zaook.service         # systemd 单元文件
├── config.example.toml   # 配置示例
├── SHA256SUMS            # 包内文件校验和
├── install.sh            # 安装脚本
├── upgrade.sh            # 升级脚本
├── uninstall.sh          # 卸载脚本
└── README.md
```

### 2.2 FHS 目录布局

默认安装的主要路径如下：

| # | 路径 | 用途 | 权限 |
| --- | --- | --- | --- |
| 1 | `/usr/local/bin/zaook-server` | 可执行二进制（单文件，含内嵌前端） | `0755` |
| 2 | `/etc/zaook/config.toml` | 主配置文件 | 文件 `0600`，目录 `/etc/zaook` 为 `0750` |
| 3 | `/var/lib/zaook/zaook.db` | SQLite 数据库（WAL 模式） | 目录 `/var/lib/zaook` 为 `0700` |
| 4 | `/var/lib/zaook/backups/` | 升级前自动备份目录 | `0700` |
| 5 | `/var/log/zaook/` | 按天切分的日志文件 `zaook.log.YYYY-MM-DD` | 目录 `0750` |
| 6 | `/etc/systemd/system/zaook.service` | systemd 单元文件 | `0644` |
| 7 | `/var/lib/zaook/master.key` | 未设置 `ZAOOK_MASTER_KEY` 时的主密钥，另行保管 | `0600` |

补充说明：

- **路径 1**：`--prefix` 默认 `/usr/local`，因此二进制定位于 `/usr/local/bin/zaook-server`。升级时旧二进制会保留为 `/usr/local/bin/zaook-server.old`，用于回滚。
- **路径 2**：`config.toml` 含敏感信息（会话策略、绑定地址等），因此收紧为 `0600`；目录为 `0750`，防止同机其他用户列出内容。
- **路径 3**：SQLite 使用 WAL 模式。除 `zaook.db` 外，同目录下还会出现 `-wal`、`-shm` 侧文件；它们由 SQLite 自行管理，**不要手动删除**，否则可能造成数据丢失。目录 `0700` 保证只有 root 可访问。
- **路径 4**：由升级流程写入 `pre-upgrade-<ts>` 备份目录，内容与 `backup` 子命令产出一致。
- **路径 5**：日志按天切分，文件名形如 `zaook.log.2025-01-31`。保留份数由 `logging.max_files` 控制。
- **路径 6**：单元文件为 `0644`，由 systemd 读取。其关键指令为：
  - `ExecStart=/usr/local/bin/zaook-server --config /etc/zaook/config.toml`
  - `Restart=on-failure`
  - `User=root`

  其余字段（如 `Description`、`[Install]` 段）以包内 `zaook.service` 实际内容为准。

> 用 `ls -ld` 与 `ls -l` 人工核对权限。`check` 不代替权限审计。

---

## 3. 安装

安装脚本支持以下参数（仓库内 `scripts/install.sh` 与解包目录内的 `install.sh` 用法一致）：

```text
scripts/install.sh [--version vX.Y.Z] [--package PATH] [--prefix /usr/local] [--no-start] [--force]
```

| 参数 | 说明 |
| --- | --- |
| `--version vX.Y.Z` | 从 GitHub Releases **在线下载**对应 `zaook-<ver>-linux-<arch>.tar.gz` 并校验安装 |
| `--package PATH` | 使用**本地**发布包（`.tar.gz`）安装，适用于离线环境或开发阶段自建包 |
| `--prefix /usr/local` | 安装前缀，默认 `/usr/local`，二进制落到 `<prefix>/bin/zaook-server` |
| `--no-start` | 完成安装与 systemd 注册（`enable`），但不立即启动服务，适合先改配置再启动的场景 |
| `--force` | 兼容选项；可重复执行覆盖二进制与单元文件，但**仍不会覆盖**已存在的 `/etc/zaook/config.toml` |

### 3.1 方式一：从 GitHub Releases 在线安装

> `v0.1.3` 起 Release 提供 `x86_64` 与 `aarch64` 两种资产及对应 `.sha256` 校验文件，可直接使用 `--version v0.1.3` 在线安装。

```bash
# 获取安装脚本（克隆仓库，或从 Release 资产中取安装脚本）
git clone https://github.com/HaoMesh/zaook.git
cd zaook

# 在线下载并安装指定版本（脚本会按当前架构自动选择 x86_64 / aarch64）
sudo ./scripts/install.sh --version v0.1.3
```

脚本按以下顺序执行：

1. 通过 `--version` 组装包名 `zaook-<ver>-linux-<arch>.tar.gz`；
2. 从 GitHub Releases 下载压缩包与同名 `.sha256` 校验文件；
3. 校验 sha256，校验失败则中止；
4. 解包并安装二进制、配置文件、systemd 单元；
5. 执行安装后自检（详见 3.4）。

### 3.2 方式二：使用 `--package` 本地离线包安装（当前开发阶段推荐）

适用于没有外网、使用内网镜像，或使用自建发布包的场景。

```bash
# 1) 准备发布包（本地构建产物或内网分发的 tar.gz）
ls -l zaook-0.1.3-linux-x86_64.tar.gz zaook-0.1.3-linux-x86_64.tar.gz.sha256

# 2) 校验完整性
sha256sum -c zaook-0.1.3-linux-x86_64.tar.gz.sha256
# 期望输出：zaook-0.1.3-linux-x86_64.tar.gz: OK

# 3) 解包
tar -xzf zaook-0.1.3-linux-x86_64.tar.gz
cd zaook-0.1.3-linux-x86_64

# 4) 可选：校验包内文件清单
sha256sum -c SHA256SUMS

# 5) 安装并启动
sudo ./install.sh --package ../zaook-0.1.3-linux-x86_64.tar.gz
```

若希望**先修改配置、再启动服务**（例如要把监听地址改为 `127.0.0.1`，或要配置反向代理）：

```bash
sudo ./install.sh --package ../zaook-0.1.3-linux-x86_64.tar.gz --no-start
sudo vi /etc/zaook/config.toml
sudo systemctl start zaook.service
```

若机器上已安装旧版本，并且要覆盖安装而不执行升级流程，可使用 `--force`：

```bash
sudo ./install.sh --package ../zaook-0.1.3-linux-x86_64.tar.gz --force
```

> 关于 `--package` 的路径：使用本地包安装时请始终显式传入 `.tar.gz` 压缩包路径（不传 `--package` 时脚本会尝试从 GitHub Releases 在线下载）。

### 3.3 安装脚本做了什么

1. 创建 `/etc/zaook`（`0750`）、`/var/lib/zaook`（`0700`）、`/var/lib/zaook/backups`（`0700`）、`/var/log/zaook`（`0750`）；
2. 若 `/etc/zaook/config.toml` 不存在，从 `config.example.toml` 生成并设权限 `0600`；**已存在的配置一律保留（即使传入 `--force` 也不覆盖）**；
3. 若旧服务正在运行则先停止，并对已有二进制按时间戳备份为 `zaook-server.bak-<ts>`，再安装新二进制到 `/usr/local/bin/zaook-server`（`0755`）；
4. 安装 `/etc/systemd/system/zaook.service`（`0644`），在具备 systemd 的环境中执行 `systemctl daemon-reload` 与 `systemctl enable zaook.service`；
5. 未指定 `--no-start` 时，执行 `systemctl restart zaook.service` 并轮询 `http://127.0.0.1:<port>/api/v1/health`（最多 15 秒）确认就绪；
6. 输出版本、访问地址及下一步操作提示。

### 3.4 安装后健康检查

```bash
# 1) 服务状态
systemctl status zaook.service --no-pager

# 2) 逐项自检（配置、数据库完整性、目录权限、监听端口）
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check
echo "exit=$?"
```

`check` 报告配置、目录可写性、数据库完整性及端口绑定情况。出现 `[fail]` 时自检失败。运行中的服务可能导致端口占用警告，需核对监听进程。

```bash
# 3) 确认端口监听
ss -lntp | grep 8080
```

### 3.5 首次浏览器初始化管理员

安装完成后，在浏览器中打开：

```
http://<服务器IP或域名>:8080
```

首次访问会进入**初始化引导**，按页面提示创建管理员账号与密码。请在此步骤即设置强密码，并妥善保存。

初始化完成后，建议按以下顺序处理：

1. **改监听地址**：若通过反向代理对外服务，将 `[server] host` 改为 `"127.0.0.1"`，执行 `systemctl restart zaook.service`，并在防火墙关闭到 8080 的公网放行；
2. **上 HTTPS**：配置 Nginx/Caddy 反向代理，并把 `[security] secure_cookie` 设为 `true`；
3. **确认会话策略**：`session_ttl_hours`（默认 168，即 7 天）、`session_idle_minutes`（默认 120）按需调整；
4. **确认备份路径可用**：`/var/lib/zaook/backups` 已由安装脚本创建。

> 首次初始化**不要**在公网直接暴露 8080 的情况下完成。已有过因“先暴露端口、后改配置”导致面板被他人抢先初始化的先例。稳妥做法是：安装时加 `--no-start`，先把 `host` 设为 `127.0.0.1`，再启动服务，然后通过 SSH 端口转发（`ssh -L 8080:127.0.0.1:8080 root@host`）在本机浏览器完成初始化。

---

## 4. 配置说明

主配置文件：`/etc/zaook/config.toml`（`0600`）。示例文件在发布包内为 `config.example.toml`。

### 4.1 完整示例（发布版默认值）

```toml
[server]
host = "0.0.0.0"
port = 8080

[storage]
db_path = "/var/lib/zaook/zaook.db"

[logging]
dir = "/var/log/zaook"
level = "info"
max_files = 30

[security]
cors_origins = []
session_ttl_hours = 168
session_idle_minutes = 120
secure_cookie = false
login_max_attempts = 5
login_lockout_minutes = 15
```

> 版本差异：发布版 `[server] host` 的默认值为 `"0.0.0.0"`；**开发版**（本地 `cargo run` 构建）为 `"127.0.0.1"`。如果你用的是本地开发构建产物，请注意这一点。

### 4.2 `[server]`

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `host` | `"0.0.0.0"` | 监听地址。反代场景建议改为 `"127.0.0.1"` |
| `port` | `8080` | 监听端口 |

覆盖方式：命令行参数 `--host` / `--port`，或环境变量 `ZAOOK_HOST` / `ZAOOK_PORT`。优先级为：**命令行参数 > 环境变量 > 配置文件**。

```bash
# 临时换个端口试跑（前台验证用）
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml --host 127.0.0.1 --port 18080 check
```

若需长期生效、又不想改 `config.toml`，可用 systemd drop-in 注入环境变量（标准 systemd 机制）：

```bash
sudo systemctl edit zaook.service
```

```ini
[Service]
Environment=ZAOOK_PORT=18080
```

```bash
sudo systemctl daemon-reload
sudo systemctl restart zaook.service
```

### 4.3 `[storage]`

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `db_path` | `"/var/lib/zaook/zaook.db"` | SQLite 数据库文件路径（WAL 模式） |

注意：

- 修改 `db_path` 后必须重启服务，且**不要**把新路径指到其他用户可写的目录；
- 迁移 `db_path` 时请用 `backup`/`restore` 导出和恢复一致性快照，并单独迁移原主密钥（见[第 7 章](#7-备份恢复与自检)）；
- 数据所在目录应保持 `0700`。

### 4.4 `[logging]`

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `dir` | `"/var/log/zaook"` | 日志输出目录 |
| `level` | `"info"` | 日志级别：`"trace"` \| `"debug"` \| `"info"` \| `"warn"` \| `"error"` |
| `max_files` | `30` | 按天切分日志的保留文件数，默认保留最近 30 天 |

`level` 调为 `debug` 或 `trace` 会显著增加日志量，排障结束后请恢复为 `info`。详见[第 8 章](#8-日志与轮转)。

### 4.5 `[security]`

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `cors_origins` | `[]` | 允许的跨域来源列表。**仅前后端分离开发使用，生产环境保持空数组** |
| `session_ttl_hours` | `168` | 会话绝对有效期（小时），默认 7 天 |
| `session_idle_minutes` | `120` | 会话空闲超时（分钟） |
| `secure_cookie` | `false` | 为 Cookie 加 `Secure` 标记。**通过 HTTPS 反向代理对外服务时建议设为 `true`** |
| `trusted_proxies` | `[]` | 可覆盖来源 IP 的直连反代 IP 列表（非网段）。默认只信任 TCP 对端，不信任转发头 |
| `login_max_attempts` | `5` | 连续登录失败次数上限 |
| `login_lockout_minutes` | `15` | 达到失败上限后的锁定时长（分钟） |

关于 `cors_origins`：

- 正常部署下，前端由 `zaook-server` 自己提供，与 API 同源，**不需要任何 CORS 配置**；
- 只有在本地开发时，用独立的 dev server（例如运行在 `5173` 端口的前端开发服务器）跨域调用后端，才需要把该源加入列表；
- 生产环境保持 `[]`。不要为了“方便”设置为 `["*"]`。

关于 `secure_cookie`：设为 `true` 后，浏览器只会在 HTTPS 连接中回传 Cookie。如果通过 HTTP 直连访问，就会因为 Cookie 不被发送而无法登录；这是预期行为，并非故障。

**发布二进制兼容性**：`scripts/build-release.sh --portable` 使用 `zaook-builder:debian12` 镜像在 Debian 12 基线环境构建发布包（glibc ≥ 2.36 可运行，覆盖 Debian 12/13、Ubuntu 24.04）；直接在当前开发发行版编译的二进制可能因 glibc 版本较新而无法在旧发行版运行。

**反代升级注意**：访问防护、登录限流和审计共用来源。仅当 TCP 对端在 `trusted_proxies` 中时，面板才读取由该反代覆盖的单个 `X-Real-IP`；不采信 `X-Forwarded-For`。受信代理缺少有效地址或重复传头时会被拒绝（未启用 IP 白名单的健康探测除外）。同机 Nginx 可在 `[security]` 下配置 `trusted_proxies = ["127.0.0.1"]` 并按下例覆盖请求头；确保同机其他进程可信。Caddy 请在 `reverse_proxy` 内设置 `header_up X-Real-IP {remote_host}`。不要信任未受控的转发器。修改后重启服务，先核对「设置 → 访问防护」中的来源 IP，再启用白名单。启用安全入口时还应避免在反代访问日志中记录入口路径。

### 4.6 HTTPS 反向代理示例（Nginx）

前提：`zaook` 监听 `127.0.0.1:8080`，并已启动服务。

```nginx
# /etc/nginx/conf.d/zaook.conf
server {
    listen 80;
    server_name zaook.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl;
    http2 on;
    server_name zaook.example.com;

    ssl_certificate     /etc/letsencrypt/live/zaook.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/zaook.example.com/privkey.pem;

    client_max_body_size 64m;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;

        proxy_set_header Host              $host;
        proxy_set_header X-Real-IP         $remote_addr;
        proxy_set_header X-Forwarded-For   $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;

        # WebSocket / 长连接转发
        proxy_set_header Upgrade    $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;

        # 不要在此处 add_header 添加 CSP / X-Frame-Options 等安全头，
        # 上游 zaook-server 已经输出，重复或冲突会破坏 WASM 加载。详见第 9 章。
    }
}
```

```bash
sudo nginx -t && sudo systemctl reload nginx
```

配合的 `config.toml`：

```toml
[server]
host = "127.0.0.1"
port = 8080

[security]
secure_cookie = true
cors_origins = []
```

注意：

- `proxy_http_version 1.1` 与 `Upgrade`/`Connection` 两个头是 WebSocket 打通的**必要条件**。缺少它们会导致面板内的实时输出类功能连接后立刻断开。
- 若同一台 Nginx 上还有别的长连接场景，`Connection` 头建议用 `map` 拆成“有 `Upgrade` 时使用 `Upgrade`，否则使用 `""`”，避免影响普通请求。

### 4.7 HTTPS 反向代理示例（Caddy）

```caddyfile
zaook.example.com {
    encode zstd gzip
    reverse_proxy 127.0.0.1:8080
}
```

Caddy 会自动处理证书签发和 WebSocket 转发，一般不需要额外配置。**不要**在 Caddy 中用 `header` 指令额外注入 `Content-Security-Policy` 或 `X-Frame-Options`；它会与上游响应头叠加，详见[第 9 章](#9-安全响应头与-csp-说明)。

同样需要配合：

```toml
[server]
host = "127.0.0.1"

[security]
secure_cookie = true
```

---

### 4.8 可选 Agent 供应商

新装默认关闭 Agent 模块和执行开关。在服务环境中配置可信的 CLI 路径，不要依赖交互式终端的 `PATH`。

- Antigravity：`ZAOOK_AGY_BIN`，默认 `agy`。
- OMP：`ZAOOK_OMP_BIN` 指定绝对路径；未指定时按 `PATH` 查找 `omp`、`omp.exe`。可设置 `OMP_MODEL`。原生 Linux 使用本地工作目录；WSL 使用 Windows 版时指定 `/mnt/c/.../omp.exe`，需要 `wslpath`。
- Codex：`ZAOOK_CODEX_BIN`，默认 `codex`，可选 `ZAOOK_CODEX_MODEL`。使用 `codex exec --json` 和 `workspace-write` 模式。

更改 systemd 单元后执行 `daemon-reload` 并重启服务。上线前在受控仓库人工验证登录、模型访问、任务执行与取消；程序可发现不代表生成成功。

## 5. 升级与回滚

升级脚本用法：

```text
scripts/upgrade.sh [--version vX.Y.Z | --package PATH]
```

| 参数 | 说明 |
| --- | --- |
| `--version vX.Y.Z` | 从 GitHub Releases 在线获取目标版本（如 `v0.1.3`） |
| `--package PATH` | 使用本地发布包升级（离线/开发阶段） |

### 5.1 `upgrade.sh` 执行流程

1. **下载或读取目标包**，校验 `.sha256`；
2. **停止运行中的服务**；
3. **升级前面板快照**：用旧二进制的 `backup` 在 `/var/lib/zaook/backups/pre-upgrade-<ts>/` 保存数据库、已有配置及清单。升级前另行保管主密钥并备份业务数据；
4. **保留旧二进制**：将现有 `/usr/local/bin/zaook-server` 备份为 `/usr/local/bin/zaook-server.old`；
5. **替换二进制**：写入新版本 `/usr/local/bin/zaook-server`（`0755`）；
6. **更新单元文件**：如果包内 `zaook.service` 有更新，就同步到 `/etc/systemd/system/zaook.service` 并 `daemon-reload`；
7. **启动服务**：`systemctl start zaook.service`；
8. **健康检查**：轮询回环地址的 `/api/v1/health`，最多 20 秒；除 HTTP 200 外，还要求 `data.status == "ok"`、`data.database == "ok"` 且 `data.version` 与新二进制版本一致，避免旧进程仍在监听或数据库异常时被误判为成功；
9. **失败回滚**：替换后若启动或健康检查失败，脚本尝试恢复旧二进制和单元，不自动降级数据库。

> 配置文件 `/etc/zaook/config.toml` 在升级过程中**不会被覆盖**，升级脚本保留你的既有配置。若新版本引入了新的配置项，请对照包内 `config.example.toml` 手动补齐。
>
> 安装脚本会把二进制、配置和单元路径记录到 `/etc/zaook/install.env`；升级与卸载优先读取该文件，因此 `--prefix` 自定义安装也能走完整生命周期。文件缺失时回退到默认 `/usr/local` 路径。

### 5.2 使用 `--package` 升级（当前阶段）

```bash
cd /path/to/zaook-0.7.1-linux-x86_64

# 校验后升级
sudo ./upgrade.sh --package ../zaook-0.7.1-linux-x86_64.tar.gz
```

升级后确认：

```bash
systemctl status zaook.service --no-pager
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check
ls -l /usr/local/bin/zaook-server.old
ls -l /var/lib/zaook/backups/ | tail
```

### 5.3 手动回滚步骤

若升级成功但业务异常，先核对迁移兼容性。若旧版本无法读取新库，需在启动旧版前恢复对应的升级前快照。

```bash
# 1) 停止服务
sudo systemctl stop zaook.service

# 2) 确认旧二进制仍在
sudo ls -l /usr/local/bin/zaook-server.old

# 3) 用旧二进制覆盖回去
sudo cp -a /usr/local/bin/zaook-server.old /usr/local/bin/zaook-server
sudo chmod 0755 /usr/local/bin/zaook-server

# 4) 启动服务
sudo systemctl start zaook.service

# 5) 自检 + 状态确认
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check
systemctl status zaook.service --no-pager
```

**若新版本对数据库做过不兼容的迁移**，仅替换二进制可能无法正常启动或数据异常。此时需要配合恢复升级前备份：

```bash
# 找到升级前的备份
ls -ld /var/lib/zaook/backups/pre-upgrade-*

# 将示例时间戳换成实际目录；恢复失败时不要启动服务
sudo systemctl stop zaook.service &&
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml \
    restore --from /var/lib/zaook/backups/pre-upgrade-1738294200 --yes &&
sudo systemctl start zaook.service
```

注意 `restore` 默认**不覆盖** `/etc/zaook/config.toml`，只有显式加上 `--restore-config` 才会恢复配置文件。回滚二进制时通常**不加** `--restore-config`，以免把配置回退掉。

> 回滚会使恢复点之后的所有数据变更丢失。`restore` 会把当前数据库备份为 `zaook.db.pre-restore-<ts>`，并清空 `sessions`（所有用户需重新登录）。请先评估影响面。

---

## 6. 卸载

卸载脚本用法：

```text
scripts/uninstall.sh [--purge]
```

### 6.1 默认卸载（保留配置、数据、日志）

```bash
sudo ./uninstall.sh
```

默认行为：

| 动作 | 影响路径 |
| --- | --- |
| 停止并禁用服务 | `systemctl disable --now zaook.service` |
| 删除 systemd 单元并 `daemon-reload` | `/etc/systemd/system/zaook.service` |
| 删除二进制（含回滚副本） | `/usr/local/bin/zaook-server`、`/usr/local/bin/zaook-server.old` |
| **保留**配置文件 | `/etc/zaook/config.toml` |
| **保留**数据与升级备份 | `/var/lib/zaook/zaook.db`、`/var/lib/zaook/backups/` |
| **保留**日志 | `/var/log/zaook/` |

适用场景：临时卸载重装、需要保留数据待日后恢复。

### 6.2 彻底清除（`--purge`）

```bash
sudo ./uninstall.sh --purge
```

`--purge` 会在默认动作基础上**一并删除**：

- `/etc/zaook/`（含 `config.toml`）
- `/var/lib/zaook/`（含 `zaook.db`、WAL 侧文件、`backups/` 内全部升级前备份）
- `/var/log/zaook/`

> `--purge` 不可逆，也会删除默认数据目录中的主密钥和本地备份。先将快照与原主密钥分开安全保存到异机，核实业务数据已另外备份。

卸载后自检：

```bash
systemctl status zaook.service   # 应提示 Unit could not be found
ss -lntp | grep 8080             # 应无输出
```

---

## 7. 备份、恢复与自检

所有子命令共用前置参数 `[--config PATH] [--data-dir DIR]`。

**系统备份不含主密钥。** `ZAOOK_MASTER_KEY`（64 位十六进制）优先于数据目录的 `master.key`（默认 `/var/lib/zaook/master.key`，`0600`）。单独安全保存原值；恢复前让恢复命令和服务都能读取同一原密钥。systemd 的环境不会自动传给独立运行的 CLI。系统快照可记录已初始化主密钥的 SHA-256 指纹，恢复前会核对；无指纹的旧快照如含加密凭据也需原密钥。新生成的密钥不能解密旧数据。

### 备份中心与业务数据

「维护 → 备份与恢复」按目标生成 `.tar.gz` 归档，默认位于 `/var/lib/zaook/backups/center/`，与 CLI 的快照目录格式不同。单项上限 512 MiB，总量上限 1 GiB。恢复前核对清单、目标、可用空间并停写业务。

| 目标 | 范围与限制 |
| --- | --- |
| 系统 | 面板 SQLite 快照、清单及存在的配置文件。不是整机镜像，不含主密钥、日志文件、业务目录、容器卷或外部数据库。 |
| 网站 | 站点定义与生成的 Nginx 配置。静态站另含已登记文档根下的普通文件和目录（含隐藏文件），不支持符号链接、硬链接或特殊文件；恢复会替换现有根目录。代理站不备份上游内容。 |
| SQLite | 实例配置及目录内 `.db`、`.sqlite`、`.sqlite3` 文件的一致性快照。恢复前停止写入。 |
| MySQL | 实例配置及账号可见的非系统库；需 `mysql` 和 `mysqldump` 或 `mariadb-dump`。恢复不是单一事务。 |
| PostgreSQL | 实例配置及非模板库（包括 `postgres`）；需 `psql`、`pg_dump`、`pg_restore`。角色、所有权和授权另行管理。 |

外部数据库恢复会重建缺失的库，不会清空无关对象。旧归档不能补出当时未导出的文件或数据。应在隔离环境实测客户端版本、导入权限、数据完整性、站点访问及凭据可用性；证书私钥、外部依赖、容器卷和日志另作备份。归档可能含敏感业务数据，请限制访问并加密保存异机副本。

「系统 → 计划任务」按备份计划和目标分别计算保留份数：`0` 不清理，`1–1000` 在新备份成功后清理超额旧份。不会清理其他计划、手动备份或 CLI 目录。

### 7.1 手动备份 `backup`

```text
zaook-server [--config PATH] [--data-dir DIR] backup --output DIR
```

```bash
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml \
    backup --output /root/zaook-backup-$(date +%Y%m%d-%H%M%S)
echo "exit=$?"
```

行为与注意事项：

- 向 `DIR` 导出面板快照：
  1. `zaook.db` 一致性快照（支持在线导出）；
  2. 若配置文件存在，复制为 `config.toml`；
  3. `manifest.json`，记录文件清单与 sha256 校验值。
- `DIR` **必须不存在或为空目录**。若 `DIR` 已存在且非空，会以非零退出码（`1`）失败。建议直接用带时间戳的新目录名。
- **成功退出码为 `0`，失败退出码为 `1`**。放在脚本里调用时，务必检查退出码，不要假设成功。
- 建议把备份目录放到**本机之外**（远程同步、对象存储等），否则磁盘故障、误删或系统重装时备份也会一起丢失。
- 长期高频备份前，可把备份目录先建好并设 `0700`，避免权限泄露。

自建 Crontab 调用 `backup` 时需自行安排清理、失败通知和异机复制。

### 7.2 恢复 `restore`

```text
zaook-server [--config PATH] [--data-dir DIR] restore --from DIR --yes [--restore-config]
```

先核对原主密钥与目标路径，将示例目录替换为实际 CLI 快照目录。仅恢复成功后启动服务：

```bash
sudo systemctl stop zaook.service &&
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml \
    restore --from /root/zaook-backup-20250131-033000 --yes &&
sudo systemctl start zaook.service &&
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check
```

关键约束与行为：

| 项目 | 说明 |
| --- | --- |
| 恢复前必须停止服务 | 必须先执行 `systemctl stop zaook.service`，否则恢复可能因数据库文件被占用而失败或产生不一致数据 |
| `--yes` | **必须显式传入**。未加 `--yes` 时 `restore` 会拒绝执行，以非零退出码退出。这是防止误操作的保护 |
| 校验 | 解析清单，核验数据库大小与 SHA-256；恢复配置时再校验配置摘要。摘要不证明备份来源可信。 |
| `--restore-config` | 默认保留当前配置。仅指定此参数且备份包含配置时才覆盖。 |
| 自动留档 | 恢复前会把现有数据库另存为 `zaook.db.pre-restore-<ts>`，便于反悔后二次恢复 |
| 会话失效 | 恢复后会清空 `sessions` 表，**所有旧会话全部失效**，所有用户必须重新登录 |
| 审计日志 | 恢复动作会写入审计日志，事件名为 `system.restore` |

使用建议：

- 只恢复数据、**沿用当前配置**：不加 `--restore-config`。这是常见场景，尤其是你已经在恢复前调整过监听地址、`secure_cookie` 等策略；
- 跨机器重建、需要**连配置一起还原**：加 `--restore-config`。注意备份里的 `host`/`port` 会一起被覆盖，请确认不会因此把 8080 暴露到公网或 `secure_cookie` 被改回 `false`；
- 如果恢复失败并中断，切勿反复重启服务，先确认 `zaook.db.pre-restore-<ts>` 是否已生成，再根据报错排查（见[第 10 章](#10-排障指南)）。

### 7.3 自检 `check`

```text
zaook-server [--config PATH] [--data-dir DIR] check
```

```bash
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check
```

逐项输出以下检查结果：

- 配置文件解析（语法、字段取值）；
- 数据库完整性；
- 数据库与日志目录是否可写；
- 本地监听地址及端口能否绑定（不检查外部可达性）。

每项以 `[ok]` / `[warn]` / `[fail]` 开头：

| 标记 | 含义 | 处理 |
| --- | --- | --- |
| `[ok]` | 正常 | — |
| `[warn]` | 端口占用、绑定失败或超时 | 核实是否为运行中的面板占用 |
| `[fail]` | 阻塞项 | **存在任何 `[fail]` 时退出码为 `1`**，必须修复 |

建议把所有自动化脚本（安装后、升级后、恢复后、每日巡检）都串上 `check`，并以退出码作为判定依据：

```bash
if sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check; then
    echo "zaook 自检通过"
else
    echo "zaook 自检存在 fail，请检查上面输出" >&2
fi
```

### 7.4 重置管理员密码 `reset-password`

```text
zaook-server [--config PATH] [--data-dir DIR] reset-password --username NAME --password PASSWORD
```

```bash
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml \
    reset-password --username admin --password 'YourNewStrongPassw0rd!'
```

行为说明：

- 重置指定用户名的管理员密码；
- **同时清空该用户的全部活跃会话**，因此所有已登录的旧会话立即失效；
- 该命令是末尾兜底手段，不依赖旧密码，也不需要走登录流程。

注意事项：

- 密码建议在命令里用**单引号**包裹，避免 shell 解释 `!`、`$` 等字符；
- 执行后建议 `sudo systemctl restart zaook.service` 并再次登录验证；
- 该命令会在 shell 历史中留下明文密码，敏感环境请用 `history -c` 清理，或改用交互式终端输入；
- 命令执行成功并不代表“登录链路没有问题”。如果设置密码后还登录不上，请检查 `login_max_attempts` / `login_lockout_minutes` 是否正处于锁定窗口，以及是否用了 HTTP 访问但设置了 `secure_cookie = true`。

---

## 8. 日志与轮转

系统日志页支持按时间范围（全部 / 近 15 分钟 / 近 1 小时 / 近 24 小时）、systemd 单元名、级别和关键词组合查询；限定范围后会显示范围提示，结果截断时保留“仅显示最后 N 行”的明确标记。

### 8.1 应用日志：按天切分

应用日志写入 `[logging] dir` 指定的目录（默认 `/var/log/zaook/`）。日志文件**按天切分**：

```
/var/log/zaook/zaook.log.2025-01-29
/var/log/zaook/zaook.log.2025-01-30
/var/log/zaook/zaook.log.2025-01-31
```

轮转由应用自身完成，**不需要**配置 `logrotate`。保留份数由 `logging.max_files` 控制（默认 `30`，即最近 30 天）；超过份数的旧文件会自动清理。

调节建议：

| 场景 | 建议 |
| --- | --- |
| 常规生产 | 保持 `level = "info"`、`max_files = 30` |
| 排障期间 | 临时 `level = "debug"`，**并在排障后改回 `info`** |
| 需要更长留存/合规留档 | 增大 `max_files`；或接入外部日志系统。不要需要更长留存时只靠调大 `max_files` |
| 磁盘紧张 | 减小 `max_files`，并确认总体磁盘余量 |

常用查看命令：

```bash
# 今天的日志
sudo tail -n 200 /var/log/zaook/zaook.log.$(date +%F)

# 实时跟踪
sudo tail -f /var/log/zaook/zaook.log.$(date +%F)

# 最近三天里包含 error 的行
sudo grep -h -i 'error\|fail' /var/log/zaook/zaook.log.$(date -d '2 days ago' +%F) \
    /var/log/zaook/zaook.log.$(date -d '1 day ago' +%F) \
    /var/log/zaook/zaook.log.$(date +%F)

# 查看保留了多少份
ls -lh /var/log/zaook/

# 统计日志占用
du -sh /var/log/zaook/
```

### 8.2 系统服务日志：`journalctl -u zaook`

进程 stdout/stderr、systemd 启停记录、崩溃重启信息都在 journal 中。**排查“服务起不来”类问题时，先看这里。**

```bash
# 服务日志（最近 200 行，并持续跟踪）
sudo journalctl -u zaook.service -n 200 -f

# 今天 09:00 之后的日志
sudo journalctl -u zaook.service --since "today 09:00"

# 特定时间窗
sudo journalctl -u zaook.service --since "2025-01-31 00:00" --until "2025-01-31 12:00"

# 只看错误级别
sudo journalctl -u zaook.service -p err

# 仅本次启动的日志
sudo journalctl -u zaook.service -b

# 上一轮启动的日志（用于定位“重启前为什么挂了”）
sudo journalctl -u zaook.service -b -1

# 内核层面与被拒信息（AppArmor/SELinux 相关）
sudo journalctl -k --since "1 hour ago" | grep -i -E 'denied|audit|apparmor|selinux'

# 服务当前关键状态
systemctl show zaook.service -p MainPID -p ExecMainStatus -p ActiveState -p SubState
```

判断经验：

- `Restart=on-failure` 生效后，服务会反复重启；`journalctl` 里能看到多轮启动的日志。此时应该先执行 `systemctl stop zaook.service`，再去定位原因，避免反复重启不断写入无效日志；
- 应用层异常（如数据库锁冲突、配置解析失败）通常两侧日志都有；端口占用、二进制权限、AppArmor 拒绝这类问题**只会出现在 journal**，不会进入应用日志。

---

## 9. 安全响应头与 CSP 说明

### 9.1 服务端已输出的安全头

`zaook-server` 在响应中已自行输出安全响应头，包括：

- `Content-Security-Policy`（CSP）；
- `X-Content-Type-Options: nosniff`；
- `frame-ancestors` 相关限制策略（用于防点击劫持）。

这些策略是**按内嵌 WASM 前端的实际加载与执行需求专门整定过**的（包括 WASM 的编译/执行、内联样式、WebSocket 连接等）。也就是说，默认配置下，浏览器可以正常加载并运行前端。

### 9.2 反代层的正确做法：透传，不要叠加

反向代理（Nginx、Caddy、云 LB、WAF）应让上游的这些响应头**原样返回给浏览器**。

**不要**在反代层再添加一个 `Content-Security-Policy`。多个 CSP 头并不表示“策略合并”，浏览器会**同时执行所有策略，并取其中最严格的交集**。典型后果是：

| 反代层多写的指令 | 典型故障现象 |
| --- | --- |
| 追加 `script-src 'self'` 但缺 `'wasm-unsafe-eval'` 一类必要来源 | WebAssembly 实例化被拒绝，前端白屏，控制台报 CSP 违规 |
| 追加 `connect-src 'self'` 但未包含 `ws:` / `wss:` | 页面能打开，但 WebSocket 连接被拦，实时功能无输出 |
| 追加 `default-src 'self'` | 内联样式/字体被拦，界面样式错乱 |
| 追加 `frame-ancestors 'none'` 与上游策略不一致 | 部分合法嵌入（若上游策略允许）被破坏 |
| 重复添加 `X-Content-Type-Options` 或 `X-Frame-Options`（`X-Frame-Options` 与 `frame-ancestors` 语义冲突时） | 行为不确定，浏览器告警 |

**排查方法**：打开浏览器开发者工具 → Network → 选中主文档请求 → 看 Response Headers 里是否出现了**两条以上**的 `Content-Security-Policy`。出现多条，基本可以确认是反代/网关注入了。

**Nginx 侧操作原则**：

- 不要在 `location` 里对 `zaook` 使用 `add_header Content-Security-Policy ...`、`add_header X-Frame-Options ...`、`add_header X-Content-Type-Options ...`；
- 如果 Nginx 存在全局的 `add_header`（在 `http` 层或 `server` 层统一注入安全头），需要在 `zaook` 的 `location` 里单独考虑如何处理。Nginx 的 `add_header` 是叠加语义，不会自动覆盖上游的同名头；
- 如果只想看上游的头是否被重复，可用：
  ```bash
  curl -sI -H 'Host: zaook.example.com' https://zaook.example.com/ | grep -i -E 'content-security-policy|x-content-type|frame'
  ```

**Caddy 侧操作原则**：Caddy 默认透传上游响应头，只要不在站点块里写 `header Content-Security-Policy ...` 就是安全的。

**其他中间层**：如果前面还有 WAF、CDN、云厂商 LB，也需要关闭它们的“安全头自动注入/策略改写”功能，尤其要避免“自动生成 CSP”。这类功能经常不了解 WASM 与 WebSocket 的需求。

### 9.3 其他与反代相关的注意点

- **不要剥掉 `Set-Cookie`**：登录态靠 Cookie 维持，任何缓存或 CDN 都应对 `zaook` 域名禁用响应缓存，并保证 Set-Cookie 透传。
- **`secure_cookie` 与 `X-Forwarded-Proto`**：使用 HTTPS 反代时，务必转发 `X-Forwarded-Proto`（Nginx 示例已包含），并设置 `secure_cookie = true`。
- **压缩**：可以开启 gzip/br，但不要让中间层改写响应体（如 HTML 注入、页面优化），改写会破坏 CSP 中的哈希/内容假设。
- **端口暴露**：反代已经监听 443 时，请把 `[server] host` 设为 `"127.0.0.1"`，并在防火墙关闭对 8080 的公网访问。

---

## 10. 排障指南

### 10.1 端口占用（服务起不来）

现象：`systemctl start zaook.service` 失败，journal 中出现端口绑定错误。

```bash
# 查看 8080 被谁占用
sudo ss -lntp | grep 8080
sudo lsof -i :8080

# 查服务失败原因
sudo journalctl -u zaook.service -n 50 --no-pager
```

处理方案（三选一）：

1. 停掉占用端口的进程（确认它不是重要服务）；
2. 修改 `/etc/zaook/config.toml` 的 `[server] port`，执行 `systemctl restart zaook.service`；
3. 用 `ZAOOK_PORT` 环境变量或 `--port` 临时覆盖验证。

改端口后记得同步修改防火墙与反向代理配置。

### 10.2 Docker 模块不可用

现象：面板能登录，但 Docker 相关页面报权限错误或连接失败。

原因：Docker 模块需要 **root 权限**，并且需要访问 **`/var/run/docker.sock`**。

逐项检查：

```bash
# 1) 服务是否以 root 运行
systemctl show zaook.service -p User
# 期望：User=root

# 2) Docker 守护进程是否存活
systemctl status docker --no-pager

# 3) 套接字是否存在、属主是谁
ls -l /var/run/docker.sock
# 期望：srw-rw---- 1 root docker ...

# 4) 以同一身份测试连通性
docker info >/dev/null && echo "docker ok" || echo "docker unreachable"
```

常见原因与处理：

| 原因 | 处理 |
| --- | --- |
| Docker 未安装或未启动 | `systemctl enable --now docker` |
| 服务被改成非 root 运行 | 恢复 `User=root`（`systemctl edit` 或直接改 `/etc/systemd/system/zaook.service` 后 `daemon-reload`） |
| Docker 使用了自定义 socket 路径或 rootless 模式 | 需要让 zaook 能访问对应 socket；rootless/自定义路径场景未做适配验证 |
| 存在 AppArmor/SELinux 限制 | 见 10.5 |

### 10.3 一切先跑 `check`

报障时的第一动作永远是：

```bash
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check
```

自检覆盖配置、数据库、目录可写性与端口绑定。出现 `[fail]` 时先修复，再重启服务：

```bash
sudo systemctl restart zaook.service
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check
```

### 10.4 备份/恢复失败排查

**`backup` 失败（退出码 1）**

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| 提示输出目录已存在且非空 | `--output DIR` 必须是**不存在或为空**的目录 | 换一个带时间戳的新目录名 |
| 提示权限不足 | 目标目录不可写 | 用 `sudo` 执行，或先 `mkdir` 并 `chmod 0700` |
| SQLite 相关错误 | 磁盘满、`db_path` 配置错误 | `df -h` 检查空间；核对 `[storage] db_path`；确认 `/var/lib/zaook` 权限为 `0700` |

```bash
df -h / /var/lib/zaook
ls -ld /var/lib/zaook /var/lib/zaook/backups
```

**`restore` 失败**

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| 直接拒绝执行 | 没有加 `--yes` | 加上 `--yes` |
| 提示服务仍在运行或数据库被锁 | 未停服务 | `sudo systemctl stop zaook.service` 后重试 |
| `manifest.json` 校验失败 / sha256 不匹配 | 备份不完整、传输中被截断、被改动 | 换一份备份；重新从上游同步原始备份目录，不要只拷贝部分文件 |
| 恢复后登录不上 | 会话被清空，所有旧 Cookie 失效 | **这是预期行为**，重新登录即可 |
| 恢复后配置不对 | 忘了加 `--restore-config` | 默认不覆盖配置；需要还原配置时再加该参数重新恢复 |
| 主密钥预检失败 | 原密钥缺失或不匹配 | 核对 CLI 与服务的密钥来源，恢复原密钥；不要生成新密钥替代 |
| 想撤销恢复 | 单个 `.pre-restore-*` 文件不是 CLI 快照目录 | 保留该文件；用恢复前另行导出的完整快照目录执行停服恢复 |

恢复出问题时的保命步骤：**先别反复尝试**，把 `/var/lib/zaook/zaook.db.pre-restore-<ts>` 和备份目录都原样保留；`ls -l /var/lib/zaook/` 确认文件都在，再按报错逐项处理。

### 10.5 SELinux / AppArmor 拦截提示

在 Debian/Ubuntu 上主要是 **AppArmor**；若系统启用了 SELinux（如自行加固），也可能是 SELinux。两者都会导致“`check` 看起来都 `ok`，但运行时某个操作一直失败”。

诊断：

```bash
# 内核侧被拒信息（最直接）
sudo journalctl -k --since "30 min ago" | grep -i -E 'denied|audit|apparmor|selinux'

# AppArmor 状态与 profile
sudo aa-status | head -n 40
cat /sys/module/apparmor/parameters/enabled

# SELinux 状态
getenforce 2>/dev/null || echo "selinux 未启用"
```

典型信号：

- 日志中出现 `apparmor="DENIED" operation="open" ... profile="..."`；
- SELinux 出现 `avc: denied { read } ... scontext=...`。

处理方向：

- 确认被拒的不是“本不该访问”的资源（例如面板去读其他用户的 home 目录）；
- 若是误拒，需为 `zaook-server` 的运行环境放宽对应 profile 或上下文策略，**不要**简单地把 AppArmor/SELinux 整体关闭；
- SELinux 上常遇到的是文件标签问题（新建目录或从别处复制进来的文件上下文不对），可对比同目录已有文件的上下文：`ls -Z /var/lib/zaook/`。

> 在 AppArmor 严格模式或 SELinux enforcing 的机器上，安装后如果出现“文件明明存在却读不到”、“Docker socket 连不上”，优先看内核对被拒绝操作的审计记录。

### 10.6 Docker 环境内的部署提示

如果把 `zaook` 放进容器运行，需要注意以下几点。这些情况并非标准验证场景，风险较高：

- `zaook` 需要以 root 运行，并需要访问 `/var/run/docker.sock`，容器需要挂载该 socket；
- systemd 单元在容器内通常不可用，`install.sh`/`zaook.service` 这套流程不适用，需要自行编排入口命令；
- 配置文件、数据、日志需要挂载到容器外，保证重启后不丢；
- 容器直通宿主 Docker socket 等同宿主机 root 权限，务必配合最小暴露面（仅监听 `127.0.0.1`、反代上 HTTPS、做好访问控制）。

单机服务器场景**推荐直接按本文档用 systemd 原生部署**，不建议容器化。

### 10.7 重置忘记的管理员密码

```bash
# 1) 重置密码（同时清空该用户全部活跃会话）
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml \
    reset-password --username admin --password 'NewStrongPassw0rd!'

# 2) 重启服务使状态干净
sudo systemctl restart zaook.service

# 3) 重新登录验证
```

如果重置后仍登录不上：

1. 查看 `/var/log/zaook/zaook.log.$(date +%F)` 与 `journalctl -u zaook.service -n 100`，确认请求是否到达后端；
2. 确认是否被登录锁定（`login_max_attempts` 默认 5 次、`login_lockout_minutes` 默认 15 分钟），等锁定窗口过去再试；
3. 确认用 HTTP 访问但配置里 `secure_cookie = true`。此时浏览器不会回传 Cookie，表现为“登录提交成功但立刻跳回登录页”；
4. 确认用户名是否正确（`--username` 传的是实际存在的账户名）；
5. 如果账号本身已损坏，需结合 `restore` 从前一天的备份恢复，或用 `backup` 导出后人工核对数据库。

---

## 11. 开发构建与 CI

### 11.1 本地构建发布包

打包脚本：

```text
scripts/build-release.sh [--skip-frontend] [--portable]
```

```bash
# 与 CI 一致：使用 Docker 的 Debian 12 基线，首次运行自动构建镜像。
bash scripts/build-release.sh --portable

# 前端产物已就绪，跳过前端构建（仅重编译后端并重新打包）
./scripts/build-release.sh --skip-frontend
```

`--skip-frontend` 的用途：你在迭代后端 Rust 代码时，前端 WASM 没有变化；跳过前端构建可以大幅缩短打包时间。**首次构建**或**前端代码有改动**时必须走完整构建，否则内嵌进二进制的前端会是旧的。

构建产物形态与正式发布一致：

```
zaook-<ver>-linux-<arch>.tar.gz
zaook-<ver>-linux-<arch>.tar.gz.sha256
```

> 开发阶段自建的包同样可以直接用 `install.sh --package PATH` 或 `upgrade.sh --package PATH` 走完整安装/升级流程。请始终用 `--package` 路径，不要指望 `--version`（见第 3 章）。

### 11.2 开发环境与构建命令

开发环境依赖、初始化步骤、本地运行命令与常用构建/检查命令，统一以仓库根目录的 **`README.md`** 为准。

本文档只强调部署相关的几点：

- 二进制名称为 `zaook-server`；前端 WASM 在编译期通过 `rust-embed` 内嵌，因此**最终交付物只有一个可执行文件**；
- 开发版 `[server] host` 默认 `"127.0.0.1"`，发布版默认 `"0.0.0.0"`。本地开发、从 `config.example.toml` 起步时请注意这一点；
- 前后端分离开发时才会用到 `[security] cors_origins`；一旦进入部署环节，请确保它恢复为 `[]`；
- 调试本地构建产物时，可用 `--config`、`--host`、`--port` 指向临时配置与端口，避免和系统里正在运行的服务冲突：
  ```bash
  ./target/debug/zaook-server --config ./dev-config.toml --host 127.0.0.1 --port 18080 check
  ```

### 11.3 GitHub Actions 多架构打包与发布流程

推送分支、提交 PR 或手动触发 CI 会在 `x86_64` 与 `aarch64` 的原生运行器上执行 `bash scripts/build-release.sh --portable`。两者均在 Debian 12 环境编译后端，解包校验 SHA-256、在 Debian 12 启动版本命令并执行 API 冒烟测试，再上传工作流产物。

CI **不自动发布**。正式发布时需把两个架构的 `.tar.gz` 和对应 `.sha256` 上传到同一版本的 Release，`scripts/install.sh --version vX.Y.Z` 才能获取。

> **版本节奏提醒**：`zaook` 当前为 `0.1.3`，处于 `0.1.x` 开发阶段。`v0.1.3` Release 已提供双架构资产，在线安装/升级可直接消费；后续迭代请同步更新版本号与 Release 资产。

---

## 附录：常用命令速查

```bash
# 状态与自检
systemctl status zaook.service --no-pager
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml check

# 启停
sudo systemctl start|stop|restart zaook.service

# 日志
sudo journalctl -u zaook.service -n 200 -f
sudo tail -f /var/log/zaook/zaook.log.$(date +%F)

# 安装 / 升级 / 卸载
sudo ./scripts/install.sh --package ../zaook-<ver>-linux-<arch>.tar.gz
sudo ./scripts/upgrade.sh --package ../zaook-<ver>-linux-<arch>.tar.gz
sudo ./scripts/uninstall.sh            # 保留配置与数据
sudo ./scripts/uninstall.sh --purge    # 彻底清除

# 备份 / 恢复 / 重置密码
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml backup --output /root/zaook-backup-$(date +%F-%H%M%S)
sudo systemctl stop zaook.service &&
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml restore --from /root/zaook-backup-20250131-033000 --yes &&
sudo systemctl start zaook.service
sudo /usr/local/bin/zaook-server --config /etc/zaook/config.toml reset-password --username admin --password 'NewStrongPassw0rd!'

# 端口与权限核对
sudo ss -lntp | grep 8080
ls -ld /etc/zaook /var/lib/zaook /var/lib/zaook/backups /var/log/zaook
ls -l /etc/zaook/config.toml /usr/local/bin/zaook-server /etc/systemd/system/zaook.service
```
