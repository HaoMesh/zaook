#!/usr/bin/env python3
"""zaook 端到端 API 冒烟测试（只依赖 Python 标准库 + 已构建的 zaook-server 二进制）。

用法：
  python3 scripts/smoke.py [--binary PATH] [--keep] [--port N]

流程：在临时数据目录启动一个隔离的 zaook 实例（随机空闲端口）→ 依次验证
安全响应头/认证/会话/设置/模块/运维/文件/磁盘扫描/终端/审计/Docker(可选)/CLI 备份自检 → 关闭并清理。
Docker 未安装或守护进程不可用时相关用例记为 SKIP，不算失败。
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

PASS = 0
FAIL = 0
SKIP = 0
FAILED: list[tuple[str, str]] = []


def check(name: str, cond: bool, extra: object = "") -> bool:
    global PASS, FAIL
    if cond:
        PASS += 1
        print(f"PASS {name}")
    else:
        FAIL += 1
        FAILED.append((name, str(extra)[:300]))
        print(f"FAIL {name} | {str(extra)[:200]}")
    return cond


def skip(name: str, reason: str) -> None:
    global SKIP
    SKIP += 1
    print(f"SKIP {name} | {reason}")


def free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class Client:
    def __init__(self, base: str):
        self.base = base
        self.token: str | None = None
        self.csrf: str | None = None

    def call(self, method: str, path: str, body: object = None, *, auth: bool = True,
             csrf: bool = True, timeout: int = 60):
        url = self.base + path
        data = None
        headers = {"Accept": "application/json"}
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        if auth and self.token:
            headers["Cookie"] = f"zaook_session={self.token}"
        if csrf and method not in ("GET", "HEAD") and self.csrf:
            headers["x-csrf-token"] = self.csrf
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                raw = resp.read()
                code = resp.status
                hdrs = dict(resp.headers.items())
        except urllib.error.HTTPError as e:
            raw = e.read()
            code = e.code
            hdrs = dict(e.headers.items())
        try:
            js = json.loads(raw.decode()) if raw else {}
        except Exception:
            js = {"_raw": raw.decode(errors="replace")}
        return code, js, hdrs


def wait_health(base: str, timeout: float = 20.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(base + "/health", timeout=1) as r:
                if r.status == 200:
                    return True
        except Exception:
            time.sleep(0.25)
    return False


def binary_version(binary: str) -> str | None:
    try:
        out = subprocess.check_output([binary, "--version"], text=True, timeout=5)
    except Exception:
        return None
    lines = out.splitlines()
    ver = lines[0].strip() if lines else ""
    if ver.startswith("zaook-server"):
        ver = ver[len("zaook-server"):].strip()
    return ver.lstrip("vV") or None


def health_status_ok(c: Client, expected_version: str | None = None) -> bool:
    code, js, _ = c.call("GET", "/health")
    data = js.get("data")
    if not isinstance(data, dict):
        data = {}
    verdict = (
        code == 200
        and data.get("status") == "ok"
        and data.get("database") == "ok"
        and isinstance(data.get("version"), str)
        and bool(data["version"])
        and (expected_version is None or data["version"] == expected_version)
    )
    return check("api health status/database/version ok", verdict, (code, data))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=os.path.join(ROOT, "target", "release", "zaook-server"))
    ap.add_argument("--port", type=int, default=0)
    ap.add_argument("--keep", action="store_true", help="保留临时目录便于排查")
    args = ap.parse_args()

    binary = os.path.abspath(args.binary)
    if not os.path.isfile(binary):
        print(f"未找到二进制：{binary}\n请先构建：cargo build --release -p zaook-server，或用 --binary 指定路径")
        return 2

    if not 0 <= args.port <= 65535:
        ap.error("--port 必须在 0 到 65535 之间")
    if args.port:
        with socket.socket() as probe:
            try:
                probe.bind(("127.0.0.1", args.port))
            except OSError as exc:
                ap.error(f"无法绑定端口 {args.port}：{exc}")
    port = args.port or free_port()
    temp = tempfile.mkdtemp(prefix="zaook-smoke-")
    data_dir = os.path.join(temp, "data")
    work_dir = os.path.join(temp, "files")
    os.makedirs(data_dir, exist_ok=True)
    os.makedirs(work_dir, exist_ok=True)
    base = f"http://127.0.0.1:{port}/api/v1"
    log_path = os.path.join(temp, "server.log")
    proc = None
    c = Client(base)
    try:
        with open(log_path, "wb") as log_file:
            proc = subprocess.Popen(
                [binary, "--data-dir", data_dir, "--host", "127.0.0.1", "--port", str(port)],
                stdout=log_file, stderr=subprocess.STDOUT, cwd=temp,
            )
        if not wait_health(base) or proc.poll() is not None:
            with open(log_path, "rb") as log_file:
                log_file.seek(max(0, os.fstat(log_file.fileno()).st_size - 300))
                check("server starts and /health ok", False, log_file.read().decode(errors="replace"))
            return 1
        check("server starts and /health ok", True)
        health_status_ok(c, binary_version(binary))

        # ---- 安全响应头 ----
        code, _, hdrs = c.call("GET", "/health")
        lower = {k.lower(): v for k, v in hdrs.items()}
        check("api health has nosniff/no-store",
              lower.get("x-content-type-options") == "nosniff" and lower.get("cache-control") == "no-store", lower)
        import urllib.request as ur
        with ur.urlopen(f"http://127.0.0.1:{port}/", timeout=5) as r:
            idx_headers = {k.lower(): v for k, v in r.headers.items()}
        check("index html has CSP and nosniff",
              "default-src 'self'" in idx_headers.get("content-security-policy", "")
              and "'wasm-unsafe-eval'" in idx_headers.get("content-security-policy", "")
              and idx_headers.get("x-content-type-options") == "nosniff", idx_headers)

        # ---- 未登录拒绝 ----
        code, js, _ = c.call("GET", "/system/info", auth=False)
        check("unauthenticated system/info -> 401", code == 401, (code, js))
        code, js, _ = c.call("GET", "/files/list?path=/", auth=False)
        check("unauthenticated files/list -> 401", code == 401, (code, js))
        code, js, _ = c.call("PUT", "/settings", {"ui.theme": "dark"}, auth=False)
        check("unauthenticated settings write -> 401", code == 401, (code, js))

        # ---- 初始化与认证 ----
        code, js, _ = c.call("GET", "/auth/status", auth=False)
        status = js.get("data", {})
        dev = status.get("dev") is True
        if not check("fresh database matches build mode", code == 200 and status.get("initialized") is dev, code):
            return 1
        password = "passw0rd!" if dev else "passw0rd!smoke"
        endpoint = "/auth/login" if dev else "/onboarding/setup"
        code, js, _ = c.call("POST", endpoint, {"username": "admin", "password": password}, auth=False)
        if not check("dev admin login" if dev else "onboarding setup", code == 200 and "token" in js.get("data", {}), code):
            return 1
        c.token = js["data"]["token"]
        c.csrf = js["data"]["csrf_token"]
        code, js, _ = c.call("GET", "/auth/status")
        check("auth status authenticated", code == 200 and js["data"].get("authenticated") is True, js)
        code, js, _ = c.call("POST", "/auth/login", {"username": "admin", "password": "wrong-password"}, auth=False)
        check("login wrong password -> 401", code == 401, (code, js))
        code, js, _ = c.call("POST", "/auth/login", {"username": "admin", "password": password}, auth=False)
        check("login ok returns csrf", code == 200 and js["data"].get("csrf_token"), (code, js))
        c.token = js["data"]["token"]
        c.csrf = js["data"]["csrf_token"]

        # ---- CSRF 与设置 ----
        code, js, _ = c.call("PUT", "/settings", {"ui.theme": "dark"}, csrf=False)
        check("missing csrf header -> 403 csrf_failed", code == 403 and js.get("error", {}).get("code") == "csrf_failed", (code, js))
        code, js, _ = c.call("PUT", "/settings", {"ui.theme": "dark"})
        check("settings update dark ok", code == 200 and js["data"].get("ui.theme") == "dark", (code, js))
        code, js, _ = c.call("PUT", "/settings", {"ui.theme": "bogus"})
        check("settings invalid theme -> 400", code == 400, (code, js))

        # ---- 系统与监控 ----
        code, js, _ = c.call("GET", "/system/info")
        check("system/info returns version", code == 200 and str(js["data"].get("panel_version", "")).startswith("0."), (code, js))
        code, js, _ = c.call("GET", "/system/metrics")
        check("system/metrics returns data", code == 200 and isinstance(js.get("data"), dict), (code, js))
        code, js, _ = c.call("GET", "/auth/sessions")
        check("sessions list ok", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
        code, js, _ = c.call("POST", "/auth/sessions/revoke-others")
        check("revoke other sessions ok", code == 200, (code, js))

        # ---- 枢纽：仅临时面板，本地只读运行与去重，不访问外部服务 ----
        code, js, _ = c.call("GET", "/health-center/daily")
        check("daily digest does not subscribe implicitly", code == 200 and js["data"]["subscribed"] is False, code)
        code, js, _ = c.call("POST", "/connections", {"kind": "muse", "name": "smoke-muse",
                                                       "quota_limit": 10, "quota_used": 9})
        check("quota threshold creates account", code == 200, code)
        code, js, _ = c.call("GET", "/health-center/resources?q=smoke-muse")
        resources = js.get("data", {}).get("items", [])
        check("account warning visible in inventory", code == 200 and len(resources) == 1
              and resources[0]["status"] == "warning", resources)
        code, js, _ = c.call("GET", "/events?unread=true")
        notices = js.get("data", {}).get("items", [])
        check("quota notice delivered once", code == 200 and len(notices) == 1
              and notices[0]["kind"] == "connection.quota", code)
        if notices:
            code, js, _ = c.call("POST", f"/events/{notices[0]['id']}/read", {})
            check("read removes badge", code == 200 and js["data"]["unread_count"] == 0, code)
        code, js, _ = c.call("POST", "/bots", {"name": "smoke-local", "tools": ["system.health.read"]})
        if not check("create local bot", code == 200, code):
            return 1
        bot_id = js["data"]["id"]
        code, js, _ = c.call("POST", f"/bots/{bot_id}/hooks", {"name": "smoke-hook"})
        if not check("create personal webhook", code == 200, code):
            return 1
        hook = f"/triggers/hooks/{js['data']['id']}/run"
        code, js, _ = c.call("POST", hook, {"event_id": "smoke-1"})
        run_id = js.get("data", {}).get("run_id")
        check("webhook starts one run", code == 200 and run_id and not js["data"]["duplicate"], code)
        code, js, _ = c.call("POST", hook, {"event_id": "smoke-1"})
        check("duplicate webhook returns same run", code == 200 and js["data"]["duplicate"]
              and js["data"]["run_id"] == run_id, code)

        # ---- 模块系统 ----
        code, js, _ = c.call("GET", "/modules")
        items = js.get("data", {}).get("items", [])
        check("modules list >= 10", code == 200 and len(items) >= 10, len(items))
        code, js, _ = c.call("POST", "/modules/sample/disable")
        check("sample module disable ok", code == 200, (code, js))
        code, js, _ = c.call("POST", "/modules/sample/enable")
        check("sample module enable ok", code == 200, (code, js))
        code, js, _ = c.call("PUT", "/modules/sample/config",
                             {"config": {"greeting": "hi", "interval_sec": 999999}})
        check("sample module invalid config -> 400", code == 400, (code, js))
        code, js, _ = c.call("PUT", "/modules/sample/config",
                             {"config": {"greeting": "hi", "interval_sec": 30}})
        check("sample module valid config ok", code == 200, (code, js))

        # ---- 运维 ----
        code, js, _ = c.call("GET", "/processes")
        check("processes list ok", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
        code, js, _ = c.call("GET", "/ports")
        check("ports list ok", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
        code, js, _ = c.call("GET", "/cron")
        check("cron read ok", code == 200, (code, js))
        code, js, _ = c.call("GET", "/services")
        check("services list responds", code == 200, (code, js))

        # ---- 文件管理 ----
        fpath = lambda *p: os.path.join(work_dir, *p)
        sub = fpath("sub")
        code, js, _ = c.call("POST", "/files/mkdir", {"path": sub})
        check("files mkdir", code == 200, (code, js))
        target = fpath("sub", "a.txt")
        content = "hello zaook smoke\n第二行\n"
        code, js, _ = c.call("PUT", "/files/write", {"path": target, "content": content, "confirm": True})
        check("files write", code == 200 and js.get("data", {}).get("sha256"), (code, js))
        sha = js.get("data", {}).get("sha256", "")
        code, js, _ = c.call("GET", "/files/read?path=" + urllib.parse.quote(target, safe=""))
        check("files read content matches", code == 200 and js["data"].get("content") == content, (code, js))
        code, js, _ = c.call("GET", "/files/stat?path=" + urllib.parse.quote(target, safe=""))
        check("files stat size matches", code == 200 and js["data"].get("size") == len(content.encode()), (code, js))
        code, js, _ = c.call("PUT", "/files/write",
                             {"path": target, "content": content + "x", "base_sha256": "0" * 64, "confirm": True})
        check("files write stale sha -> 409", code == 409, (code, js))
        code, js, _ = c.call("GET", "/files/list?path=" + urllib.parse.quote(sub, safe=""))
        names = [e.get("name") for e in js.get("data", {}).get("entries", [])]
        check("files list shows a.txt", code == 200 and "a.txt" in names, names)
        renamed = fpath("sub", "b.txt")
        code, js, _ = c.call("POST", "/files/rename", {"from": target, "to": renamed, "confirm": True})
        check("files rename", code == 200, (code, js))
        code, js, _ = c.call("POST", "/files/mkdir", {"path": fpath("dest")})
        code, js, _ = c.call("POST", "/files/copy", {"sources": [renamed], "dest_dir": fpath("dest"), "confirm": True})
        check("files copy", code == 200, (code, js))
        copied = fpath("dest", "b.txt")
        check("files copy exists", os.path.isfile(copied))
        code, js, _ = c.call("POST", "/files/delete-plan", {"paths": [copied]})
        plan_items = js.get("data", {}).get("items", [])
        check("files delete-plan returns stamp", code == 200 and plan_items and "mtime_ms" in plan_items[0], (code, js))
        if plan_items:
            code, js, _ = c.call("POST", "/files/delete",
                                 {"items": plan_items, "confirm": True, "recursive": False})
            check("files delete with stamp", code == 200 and not os.path.exists(copied), (code, js))
        code, js, _ = c.call("GET", "/files/read?path=" + urllib.parse.quote("relative/path", safe=""))
        check("files relative path -> 400", code == 400, (code, js))

        # ---- 磁盘扫描 ----
        code, js, _ = c.call("POST", "/files/scan/start", {"path": work_dir})
        check("disk scan start", code == 200 and js["data"].get("scan_id"), (code, js))
        scan_id = js["data"].get("scan_id", "")
        if scan_id:
            done = False
            for _ in range(60):
                code, js, _ = c.call("GET", "/files/scan/status?id=" + urllib.parse.quote(scan_id))
                st = js.get("data", {}).get("status") or js.get("data", {}).get("state")
                if st in ("done", "completed", "finished", "cancelled", "canceled", "error"):
                    done = True
                    break
                time.sleep(0.2)
            check("disk scan finishes", done, st)
            code, js, _ = c.call("GET", "/files/scan/result?id=" + urllib.parse.quote(scan_id))
            check("disk scan result ok", code == 200, (code, js))

        # ---- 终端 ----
        code, js, _ = c.call("POST", "/terminal/sessions", {"cols": 80, "rows": 24})
        check("terminal session create", code == 200 and js["data"].get("session_id"), (code, js))
        sid = js.get("data", {}).get("session_id", "")
        code, js, _ = c.call("GET", "/terminal/sessions")
        check("terminal sessions list has session", code == 200 and any(s.get("session_id") == sid for s in js["data"]["items"]), (code, js))
        if sid:
            code, js, _ = c.call("DELETE", "/terminal/sessions/" + urllib.parse.quote(sid))
            check("terminal session delete", code == 200, (code, js))

        # ---- 审计 ----
        code, js, _ = c.call("GET", "/audit/logs?page_size=100")
        actions = [e.get("action", "") for e in js.get("data", {}).get("items", [])]
        check("audit records files.write & settings update",
              "files.write" in actions and any(a.startswith("settings") for a in actions), actions[:10])

        # ---- Docker（可选） ----
        code, js, _ = c.call("GET", "/docker/summary")
        if code != 200:
            skip("docker suite", f"summary http {code}")
        elif not js.get("data", {}).get("available"):
            skip("docker suite", js.get("data", {}).get("message", "docker unavailable"))
        else:
            code, js, _ = c.call("GET", "/docker/containers")
            check("docker containers list", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
            code, js, _ = c.call("GET", "/docker/images")
            check("docker images list", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
            code, js, _ = c.call("GET", "/docker/networks")
            check("docker networks list", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
            code, js, _ = c.call("GET", "/docker/volumes")
            check("docker volumes list", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
            code, js, _ = c.call("GET", "/docker/compose")
            check("docker compose list", code == 200 and isinstance(js["data"].get("items"), list), (code, js))
            code, js, _ = c.call("GET", "/docker/compose/file?path=" + urllib.parse.quote("/etc/passwd", safe=""))
            check("docker compose path allowlist blocks /etc/passwd", code == 400, (code, js))

        # ---- CLI 备份与自检 ----
        backup_dir = os.path.join(temp, "backup-1")
        r = subprocess.run([binary, "--data-dir", data_dir, "backup", "--output", backup_dir],
                           capture_output=True, text=True, timeout=60)
        manifest = {}
        try:
            manifest = json.load(open(os.path.join(backup_dir, "manifest.json")))
        except Exception:
            pass
        check("cli backup creates db+manifest", r.returncode == 0 and manifest.get("format") == 1
              and os.path.isfile(os.path.join(backup_dir, "zaook.db")), (r.returncode, r.stdout, r.stderr))
        r = subprocess.run([binary, "--data-dir", data_dir, "check"], capture_output=True, text=True, timeout=60)
        check("cli check passes", r.returncode == 0 and "[fail]" not in r.stdout, (r.returncode, r.stdout, r.stderr))
        r = subprocess.run([binary, "--data-dir", data_dir, "restore", "--from", backup_dir],
                           capture_output=True, text=True, timeout=60)
        check("cli restore without --yes refused", r.returncode == 1, (r.returncode, r.stderr))

        # ---- 退出登录 ----
        code, js, _ = c.call("POST", "/auth/logout")
        check("logout ok", code == 200, (code, js))
        code, js, _ = c.call("GET", "/system/info")
        check("session invalid after logout -> 401", code == 401, (code, js))

    finally:
        if proc is not None:
            proc.send_signal(signal.SIGTERM)
            try:
                proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        if args.keep:
            print(f"临时目录保留：{temp}")
        else:
            shutil.rmtree(temp, ignore_errors=True)

    print(f"\n==== 结果：PASS {PASS} / FAIL {FAIL} / SKIP {SKIP} ====")
    for name, extra in FAILED:
        print(f"  FAIL {name}: {extra}")
    return 1 if FAIL else 0


if __name__ == "__main__":
    sys.exit(main())
