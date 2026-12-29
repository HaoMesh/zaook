# zaook 外部进程模块规范 v2

本文约定将来的外部进程接口，不是 0.5.2 已提供的加载器。当前内置模块在编译时注册；外部模块不得作为动态库载入面板进程。

## 清单

每个模块包根目录必须有 UTF-8 编码的 `manifest.toml`。以下为完整示例：

```toml
spec_version = 2
id = "disk-report"
name = "磁盘日报"
description = "汇总采样数据"
version = "1.0.0"
entrypoint = "bin/disk-report"
supported_os = ["debian", "ubuntu"]
dependencies = ["monitor"]
permissions = ["metrics.read", "data.write"]
default_enabled = false

[rpc]
transport = "unix"
protocol = "jsonrpc-2.0"
path = "/rpc"
timeout_ms = 5000
```

- 字段均必填。只接受版本 2；`id` 匹配 `^[a-z][a-z0-9-]{0,63}$`，不得与内置或已安装模块重名。`version` 用 SemVer。入口必须是包内可执行文件，禁止绝对路径、父目录跳转和符号链接逃逸，不经 shell 启动。
- 安装前检查发行版、依赖存在性及依赖环。外部模块不能声明为核心模块；默认停用，启用前须获授权且依赖均已启用。仍有启用中的依赖方时拒绝停用。
- `permissions` 是请求而非授权。宿主按模块逐项批准，未知权限或权限不足时拒绝启动；升级新增权限必须重新确认。`metrics.read` 仅允许读取宿主提供的指标，`data.write` 仅允许写本模块数据目录。每次宿主调用都按身份和已授予权限检查，记录操作结果，不记录配置原文或令牌。

## Unix Socket 上的 HTTP / JSON-RPC

宿主为模块分配独立运行目录，通过 `ZAOOK_MODULE_SOCKET` 传入套接字路径（如 `/run/zaook/modules/disk-report/rpc.sock`）。模块监听该 Unix 流套接字，宿主是客户端。目录仅宿主和模块可访问，套接字模式 `0600`，双方校验对端进程凭据；不开放 TCP 或浏览器直连。

宿主发送 HTTP/1.1 `POST /rpc`，`Host: localhost`，`Content-Type: application/json`，用 `Content-Length` 指定 UTF-8 字节数。每次一个 JSON-RPC 2.0 对象，不用批量或通知。请求和响应各不超过 1 MiB；`timeout_ms` 为单次调用上限（1–30000 毫秒）。示例请求与响应：

```json
{"jsonrpc":"2.0","id":"42","method":"health","params":{}}
```

```json
{"jsonrpc":"2.0","id":"42","result":{"status":"healthy","message":"采样可用","checked_at":1798329600}}
```

成功或 RPC 错误均返回 HTTP 200，原样回传字符串 `id`，且 `result` 与 `error` 二选一。`error` 至少含整数 `code` 和字符串 `message`；未知方法用 -32601，参数错误用 -32602，模块错误用 -32000 至 -32099。非 200、超时、响应超限、协议错误或 ID 不匹配均视为调用失败，不能据此发布启用状态。

## 生命周期

宿主负责拉起受限进程、等待套接字就绪并按顺序调用以下方法。钩子须幂等；除 `health` 外成功结果为 `{"ok":true}`。

| 方法 | params | 约定 |
| --- | --- | --- |
| `install` | `{"version":"1.0.0"}` | 初始化或迁移私有数据；安装不等于启用。 |
| `start` | `{"config":{}}` | 校验配置、启动模块任务。成功后才开放业务路由。 |
| `health` | `{}` | 只读探测，返回上例结构；状态为 healthy、degraded 或 unavailable，时间为 Unix 秒。停用时由宿主直接返回 disabled。 |
| `stop` | `{}` | 先拒绝新业务请求，再排空任务、释放私有资源并退出。保留配置和历史，不停止宿主服务。 |
| `uninstall` | `{"purge":false}` | 仅在停用后调用，必要时短暂拉起维护进程。移除私有注册；仅经单独确认的 purge 才能清除本模块数据，不删除审计。 |

启动失败时关闭模块路由并回收进程。停止超时只终止该模块的进程组；进程退出后由宿主清理运行目录和套接字。管理接口始终由宿主处理。

## 沙箱边界

每个模块使用独立非特权 UID，默认无 Linux capabilities、无网络、无宿主 PID 视图。模块包只读；仅私有运行目录及获批的数据目录可写。不传递面板 Cookie、数据库、宿主根目录或 Docker/systemd 套接字。宿主通过命名空间、系统调用过滤和 cgroup 限制文件访问、CPU、内存与进程数；无法满足隔离条件时拒绝启动。
