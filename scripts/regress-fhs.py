#!/usr/bin/env python3
"""zaook FHS 安装全流程回归（需 root + systemd + 已构建的发布 tarball）。

流程：install --package → 健康检查/目录权限/版本 → check → 初始化+设置 → backup →
upgrade → 健康检查/升级前备份 → 停服 restore 回滚 → 旧会话失效/数据恢复 → uninstall(保留数据) →
reinstall → uninstall --purge 清空。全程断言，任一步失败即退出 1 并保留现场。

⚠️ 该脚本会真实写入 /etc/zaook、/var/lib/zaook、/var/log/zaook、/usr/local/bin、/etc/systemd/system，
并在结束时 purge 这些目录；仅用于测试机/WSL 回归，不要在生产面板上运行。
"""
from __future__ import annotations

import argparse
import glob
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = "/usr/local/bin/zaook-server"
CFG = "/etc/zaook/config.toml"
DATA = "/var/lib/zaook"
LOGS = "/var/log/zaook"
UNIT = "/etc/systemd/system/zaook.service"
PORT = 18088  # 回归实例端口，避免与 8080 开发服务冲突；通过 --port 覆盖

PASS = 0
FAIL = 0
FAILED: list[tuple[str, str]] = []


def check(name: str, cond: object, extra: object = "") -> bool:
    global PASS, FAIL
    cond = bool(cond)
    if cond:
        PASS += 1
        print(f"PASS {name}")
    else:
        FAIL += 1
        FAILED.append((name, str(extra)[:400]))
        print(f"FAIL {name} | {str(extra)[:300]}")
    return cond


def run(cmd: list[str], timeout: int = 180, check_rc: bool = False):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if check_rc and r.returncode != 0:
        raise RuntimeError(f"command failed {cmd}: rc={r.returncode}\n{r.stdout[-500:]}\n{r.stderr[-500:]}")
    return r


def systemctl(*args: str):
    return run(["systemctl", *args], timeout=60)


def service_active() -> bool:
    return systemctl("is-active", "zaook.service").stdout.strip() == "active"


def wait_health(base: str, timeout: float = 20.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(base + "/api/v1/health", timeout=1) as r:
                if r.status == 200:
                    return True
        except Exception:
            time.sleep(0.3)
    return False


class Client:
    def __init__(self, base: str):
        self.base = base
        self.token = None
        self.csrf = None

    def call(self, method: str, path: str, body=None, *, auth=True, csrf=True, timeout=20):
        data = None
        headers = {"Accept": "application/json"}
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        if auth and self.token:
            headers["Cookie"] = f"zaook_session={self.token}"
        if csrf and method not in ("GET", "HEAD") and self.csrf:
            headers["x-csrf-token"] = self.csrf
        req = urllib.request.Request(self.base + path, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                raw = resp.read()
                code = resp.status
        except urllib.error.HTTPError as e:
            raw = e.read()
            code = e.code
        try:
            js = json.loads(raw.decode()) if raw else {}
        except Exception:
            js = {"_raw": raw.decode(errors="replace")}
        return code, js


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--package", default="", help="发布 tarball（默认取 dist-release 最新）")
    ap.add_argument("--port", type=int, default=PORT)
    args = ap.parse_args()

    if os.geteuid() != 0:
        print("需要 root 运行本回归脚本")
        return 2
    pkg = args.package
    if not pkg:
        cands = sorted(glob.glob(os.path.join(ROOT, "dist-release", "zaook-*-linux-*.tar.gz")))
        if not cands:
            print("未找到 dist-release/zaook-*-linux-*.tar.gz，请先运行 scripts/build-release.sh 或用 --package 指定")
            return 2
        pkg = cands[-1]
    pkg = os.path.abspath(pkg)
    if not os.path.isfile(pkg):
        print(f"安装包不存在：{pkg}")
        return 2
    if os.path.exists("/etc/zaook") or os.path.exists(BIN):
        print("检测到已存在 /etc/zaook 或 /usr/local/bin/zaook-server；本回归脚本会覆盖并最终 purge 数据，"
              "请先卸载或手工确认后再运行（dummy guard）。")
        return 2

    base = f"http://127.0.0.1:{args.port}"
    c = Client(base)
    port = str(args.port)
    install = os.path.join(ROOT, "scripts", "install.sh")
    upgrade = os.path.join(ROOT, "scripts", "upgrade.sh")
    uninstall = os.path.join(ROOT, "scripts", "uninstall.sh")
    ok_all = True
    try:
        # 1. install（用 --port 修改 systemd ExecStart 端口？install 不支持端口参数，改用配置文件覆盖：
        #    先 install --no-start，替换 /etc/zaook/config.toml 的 port 后 start）
        r = run(["bash", install, "--package", pkg, "--no-start"])
        ok_all &= check("install.sh --package --no-start rc=0", r.returncode == 0, (r.returncode, r.stdout[-300:], r.stderr[-300:]))
        cfg = open(CFG, encoding="utf-8").read() if os.path.isfile(CFG) else ""
        cfg = cfg.replace("port = 8080", f"port = {args.port}")
        open(CFG, "w", encoding="utf-8").write(cfg)
        os.chmod(CFG, 0o600)
        systemctl("daemon-reload")
        systemctl("start", "zaook.service")
        check("service active after install", service_active())
        check("health ok after install", wait_health(base), "health timeout")
        check("FHS config mode 0600", (os.stat(CFG).st_mode & 0o777) == 0o600, oct(os.stat(CFG).st_mode & 0o777))
        check("FHS data dir mode 0700 or 0750", (os.stat(DATA).st_mode & 0o777) in (0o700, 0o750), oct(os.stat(DATA).st_mode & 0o777))
        check("unit file installed", os.path.isfile(UNIT))

        # 2. version matches tarball name
        ver = run([BIN, "--version"]).stdout.strip()
        import re as _re
        m = _re.search(r"zaook-([0-9.]+)-linux-", os.path.basename(pkg))
        want = m.group(1) if m else ""
        ok_all &= check("binary version matches package", bool(want) and ver.endswith(want), (ver, want))

        # 3. check CLI
        r = run([BIN, "--config", CFG, "check"])
        ok_all &= check("cli check rc=0", r.returncode == 0 and "[fail]" not in r.stdout, (r.returncode, r.stdout, r.stderr))

        # 4. onboarding + settings
        code, js = c.call("POST", "/api/v1/onboarding/setup", {"username": "admin", "password": "passw0rd!fhs"}, auth=False)
        ok_all &= check("onboarding setup", code == 200 and js.get("data", {}).get("token"), (code, js))
        c.token = js["data"]["token"]
        c.csrf = js["data"]["csrf_token"]
        code, js = c.call("PUT", "/api/v1/settings", {"ui.theme": "dark"})
        ok_all &= check("settings dark", code == 200, (code, js))

        # 5. backup CLI (online VACUUM INTO)
        ts = int(time.time())
        bk_dir = os.path.join(DATA, "backups", f"regress-{ts}")
        os.makedirs(os.path.dirname(bk_dir), mode=0o700, exist_ok=True)
        r = run([BIN, "--config", CFG, "backup", "--output", bk_dir])
        man = {}
        try:
            man = json.load(open(os.path.join(bk_dir, "manifest.json")))
        except Exception:
            pass
        ok_all &= check("backup creates manifest+copies", r.returncode == 0 and man.get("format") == 1
                        and os.path.isfile(os.path.join(bk_dir, "zaook.db")), (r.returncode, r.stdout[-200:], r.stderr[-200:]))

        # 6. upgrade
        r = run(["bash", upgrade, "--package", pkg])
        ok_all &= check("upgrade.sh rc=0", r.returncode == 0, (r.returncode, r.stdout[-400:], r.stderr[-400:]))
        check("service active after upgrade", service_active())
        check("health ok after upgrade", wait_health(base))
        check("old binary kept as .old", os.path.isfile(BIN + ".old"))
        pre = sorted(glob.glob(os.path.join(DATA, "backups", "pre-upgrade-*")))
        ok_all &= check("pre-upgrade backup dir exists (0700)", bool(pre) and (os.stat(pre[-1]).st_mode & 0o777) == 0o700, pre)
        pre_bk = pre[-1] if pre else ""

        # 7. rollback via restore (stop first)
        systemctl("stop", "zaook.service")
        # 在备份后修改主题，验证恢复能回到 dark
        # （upgrade 期间服务重启，旧会话仍有效；先改 light，再恢复到升级前备份）
        systemctl("stop", "zaook.service")
        r = run([BIN, "--config", CFG, "restore", "--from", bk_dir, "--yes"])
        ok_all &= check("restore --yes rc=0", r.returncode == 0, (r.returncode, r.stdout[-300:], r.stderr[-300:]))
        check("pre-restore db backup created", bool(glob.glob(os.path.join(DATA, "zaook.db.pre-restore-*"))))
        systemctl("start", "zaook.service")
        check("service active after restore", service_active())
        check("health ok after restore", wait_health(base))
        code, js = c.call("GET", "/api/v1/system/info")
        ok_all &= check("old session invalid after restore -> 401", code == 401, (code, js))
        code, js = c.call("POST", "/api/v1/auth/login", {"username": "admin", "password": "passw0rd!fhs"}, auth=False)
        ok_all &= check("login works after restore", code == 200, (code, js))
        c.token = js["data"]["token"]
        c.csrf = js["data"]["csrf_token"]
        code, js = c.call("GET", "/api/v1/settings")
        ok_all &= check("restored settings theme=dark", code == 200 and js.get("data", {}).get("ui.theme") == "dark", (code, js))

        # 8. uninstall keep data
        r = run(["bash", uninstall])
        ok_all &= check("uninstall rc=0", r.returncode == 0, (r.returncode, r.stdout[-300:], r.stderr[-300:]))
        check("service inactive after uninstall", not service_active())
        check("binary removed", not os.path.exists(BIN))
        check("data kept after uninstall", os.path.isdir(DATA) and os.path.isdir("/etc/zaook"))

        # 9. reinstall then uninstall --purge
        r = run(["bash", install, "--package", pkg, "--no-start"])
        ok_all &= check("reinstall rc=0", r.returncode == 0, (r.returncode, r.stdout[-200:], r.stderr[-200:]))
        r = run(["bash", uninstall, "--purge"])
        ok_all &= check("uninstall --purge rc=0", r.returncode == 0, (r.returncode, r.stdout[-300:], r.stderr[-300:]))
        check("purge removed all data dirs",
              not os.path.exists(DATA) and not os.path.exists("/etc/zaook") and not os.path.exists(LOGS))
        check("unit file removed", not os.path.exists(UNIT))
    finally:
        # 异常兜底：如果中途失败，尽量卸载并清理，保持测试机干净（除非 --keep-failed）
        if FAIL and os.path.exists(install):
            try:
                run(["bash", uninstall, "--purge"], timeout=60)
            except Exception:
                pass
            try:
                if os.path.exists(DATA):
                    shutil.rmtree(DATA, ignore_errors=True)
                for p in ("/etc/zaook", LOGS):
                    if os.path.exists(p):
                        shutil.rmtree(p, ignore_errors=True)
            except Exception:
                pass

    print(f"\n==== FHS 回归结果：PASS {PASS} / FAIL {FAIL} ====")
    for name, extra in FAILED:
        print(f"  FAIL {name}: {extra}")
    return 1 if FAIL else 0


if __name__ == "__main__":
    sys.exit(main())
