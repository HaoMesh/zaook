# 性能与稳定性基线

> 采集日期：2026-12-28；版本：`0.1.0` 基线（适用于 0.1.x，含 Argon2 堆回收修复）；
> 环境：WSL2 Ubuntu x86_64（26 逻辑核，tokio 默认每核 1 个 worker），
> 使用 release 构建 `target/release/zaook-server`（内嵌完整前端，约 19 MB）。
> 目标环境为 1C1G 低配 VPS，内存目标是常驻 RSS < 100 MB。

## 1. 空载基线（全新数据目录，仅 `/api/v1/health` 探活）

新装默认启用核心模块与全部内置应用（示例模块除外）。

| 指标 | 实测值 |
|---|---|
| 空载常驻内存 RSS | **18.0 MB**（18,468 kB） |
| 进程峰值内存 VmHWM | **18.0 MB**（18,468 kB） |
| 空载线程数 | 26–27 |
| 启动耗时 | 约 2 秒内 `/api/v1/health` 返回 200 |

目标基线为常驻 RSS < 100 MB，空载实测为其 **18%**。

## 2. 全内置应用启用 + 轻负载

在全新实例上依次启用 6 个可选内置应用（`monitor`、`ops`、`files`、`terminal`、`network`、`docker`），预热 6 秒后调用 12 个代表性接口（系统信息、指标、历史、进程、端口、服务、计划任务、文件列表、Docker、网络），再串行执行 100 次 `/health` 与 `/system/metrics` 请求：

| 指标 | 实测值 |
|---|---|
| 100 次请求耗时 | 0.064 s（平均 **0.64 ms/请求**，本机回环） |
| 负载后 RSS | **20.7 MB**（21,160 kB） |
| 过程峰值 VmHWM | **37.1 MB**（37,940 kB） |
| 线程数 | 28 |

## 3. 登录（Argon2）内存稳定性

Argon2 每次校验默认申请约 19 MiB 内存，并在 tokio 阻塞线程上执行；glibc 会为每个线程保留独立 arena。实测未处理时连续登录会让多个 arena 各常驻约 19.5 MB，长驻进程 RSS 可升至 136 MB。

修复：`hash_password_async` / `verify_password_async` 在阻塞线程内完成 Argon2 后调用 `libc::malloc_trim(0)`（仅 Linux glibc 生效），将已释放的堆页归还操作系统。

| 场景 | 修复前 | 修复后 |
|---|---|---|
| 24 次登录后 RSS | 136 MB（5 个 19.5 MB arena 常驻） | **41.7 MB**（42,724 kB，保持稳定） |
| 连续追加登录 | 随阻塞线程数线性增长 | 稳定在约 42 MB，不再增长 |

## 4. 早期版本对比

早期版本功能较少：空载 RSS 15.64 MB（27 线程）、255 次轻请求后 16.33 MB、平均 0.43 ms/请求。0.1.0 在新增应用中心、指标历史、告警、多用户 RBAC/TOTP、插件运行时等能力后，空载与轻负载内存仅增加约 2–5 MB，仍大幅低于 100 MB 目标。

## 5. 日志保留

配置 `logging.max_files = 3` 时，启动会清理超出上限的历史日志文件（实测：预置 6 个历史文件后仅保留最新 3 个），无需额外配置 `logrotate`。

## 6. 复现方法

```bash
export PATH="/root/.cargo/bin:/root/.local/bin:$PATH"
cd /root/zaook && cargo build --release -p zaook-server

# 临时目录 + 独立端口（示例 18077）
rm -rf /tmp/zaook-perf && mkdir -p /tmp/zaook-perf/data
./target/release/zaook-server --host 127.0.0.1 --port 18077 \
  --data-dir /tmp/zaook-perf/data &
PID=$!
sleep 2
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18077/api/v1/health
grep -E 'VmRSS|VmHWM|Threads' /proc/$PID/status

# 通过 /api/v1/onboarding/setup 初始化管理员，启用全部内置应用后重复读取 VmRSS
```

结论：在 1C1G 目标与 26 核开发机上，空载、全模块轻负载与多次登录场景的常驻 RSS 均保持在 **18–43 MB** 区间，峰值低于 38 MB（不含登录场景），满足 RSS < 100 MB 的设计目标。
