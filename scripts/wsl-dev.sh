#!/usr/bin/env bash
# 确保 WSL（Ubuntu）内 zaook 开发环境可用：
#   1. 源码单向镜像同步到 Windows（/mnt/e/ROOT/zaook，可 --no-sync 跳过）
#   2. 复用常驻 systemd 服务：
#        zaook-dev-server(8080 debug 后端)
#        zaook-dev-nsh(8791 nsh 热更新)
#        nginx(8790 反代 8791，gzip + /ws Origin 改写)
#   3. 健康检查 8080 /api/v1/health（200 + status=ok）、8791 与 8790（200，避免 502 过渡期误判）
#
# WSL 需由 Windows 侧保活，避免空闲自动关机：
#   wsl -d Ubuntu -u root -e sleep infinity
#
# 用法（WSL 内）：
#   bash /root/zaook/scripts/wsl-dev.sh [--no-sync] [--no-build] [--restart-nsh] [--wait <seconds>]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export LANG="${LANG:-C.UTF-8}"

DO_SYNC=1
DO_BUILD=1
RESTART_NSH=0
WAIT_SECS="${WSL_DEV_WAIT_SECS:-90}"

usage() {
  cat <<'EOF'
Usage: wsl-dev.sh [--no-sync] [--no-build] [--restart-nsh] [--wait <seconds>] [-h|--help]

Options:
    --no-sync         跳过 WSL -> Windows (/mnt/e/ROOT/zaook) 源码镜像同步
    --no-build        跳过后端 cargo build（默认会重新编译并重启 zaook-dev-server）
    --restart-nsh     等待前先重启 zaook-dev-nsh（通过 Windows UNC 修改前端代码后建议加此项）
    --wait <seconds>  覆盖健康检查超时时间（默认 90 秒，也可用 WSL_DEV_WAIT_SECS 指定）
  -h, --help        显示帮助并退出
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-sync)
      DO_SYNC=0
      shift
      ;;
    --no-build)
      DO_BUILD=0
      shift
      ;;
    --restart-nsh)
      RESTART_NSH=1
      shift
      ;;
    --wait)
      if [ "$#" -lt 2 ]; then
        echo "[wsl-dev] ERROR: --wait requires a positive integer argument" >&2
        usage >&2
        exit 2
      fi
      WAIT_SECS="$2"
      shift 2
      ;;
    --wait=*)
      WAIT_SECS="${1#--wait=}"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "[wsl-dev] ERROR: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$WAIT_SECS" in
  ''|*[!0-9]*|0)
    echo "[wsl-dev] ERROR: invalid wait timeout: $WAIT_SECS (expected positive integer)" >&2
    exit 2
    ;;
esac

if [ "$DO_SYNC" -eq 1 ] && [ -d /mnt/e/ROOT/zaook ]; then
  bash "$SCRIPT_DIR/wsl-sync.sh" "$ROOT" /mnt/e/ROOT/zaook \
    || echo "[wsl-dev] mirror sync skipped" >&2
fi

if [ "$DO_BUILD" -eq 1 ]; then
  echo "[wsl-dev] building zaook-server..."
  (cd "$ROOT" && CARGO_NET_OFFLINE=true cargo build --locked --bin zaook-server)
fi

nsh_needs_restart="$RESTART_NSH"
if [ "$nsh_needs_restart" -eq 0 ] && systemctl is-active --quiet zaook-dev-nsh; then
  nsh_ts="$(journalctl -u zaook-dev-nsh -n 120 --no-pager -o short-unix 2>/dev/null \
    | grep 'open in a browser:' | tail -n 1 | awk '{print int($1)}' || true)"
  if [ -n "$nsh_ts" ] && [ "$nsh_ts" -gt 0 ] 2>/dev/null; then
    for p in "$ROOT/crates/zaook-web/src" "$ROOT/crates/zaook-web/locales"; do
      if [ -d "$p" ] && [ "$(find "$p" -type f -newermt "@$nsh_ts" -print -quit 2>/dev/null)" != "" ]; then
        nsh_needs_restart=1
        break
      fi
    done
  fi
fi

for unit in zaook-dev-server zaook-dev-nsh nginx; do
  systemctl enable "$unit" >/dev/null 2>&1 || true
done
# Always restart the backend so the running process uses the freshly built binary.
systemctl restart zaook-dev-server
if [ "$nsh_needs_restart" -eq 1 ]; then
  echo "[wsl-dev] refreshing NSH translation cache and restarting zaook-dev-nsh..."
  rm -f "$ROOT/crates/zaook-web/.nsh/rust-describe/translations.json"
  systemctl restart zaook-dev-nsh
fi
for unit in zaook-dev-nsh nginx; do
  if ! systemctl is-active --quiet "$unit"; then
    systemctl start "$unit"
  fi
done

http_code() {
  local url="$1"
  local code=""
  code="$(curl -sS -m 2 -o /dev/null -w '%{http_code}' "$url" 2>/dev/null)" || true
  printf '%s' "${code:-000}"
}

backend_probe() {
  local resp=""
  resp="$(curl -sS -m 2 -w '\n%{http_code}' http://127.0.0.1:8080/api/v1/health 2>/dev/null)" || true
  if [ -z "$resp" ]; then
    PROBE_CODE="000"
    PROBE_BODY=""
    return 0
  fi
  PROBE_CODE="${resp##*$'\n'}"
  PROBE_BODY="${resp%$'\n'*}"
  if [ -z "$PROBE_CODE" ]; then
    PROBE_CODE="000"
  fi
}

echo "[wsl-dev] waiting for services (timeout ${WAIT_SECS}s)..."
code_8080="000"
code_8791="000"
code_8790="000"
backend_ok=0

for i in $(seq 1 "$WAIT_SECS"); do
  backend_probe
  code_8080="$PROBE_CODE"
  backend_ok=0
  if [ "$code_8080" = "200" ] && printf '%s' "$PROBE_BODY" | grep -Eq '"status"[[:space:]]*:[[:space:]]*"ok"'; then
    backend_ok=1
  fi

  code_8791="$(http_code http://127.0.0.1:8791/)"
  code_8790="$(http_code http://127.0.0.1:8790/)"

  # nginx 8790 在 nsh 启动/重编译期间会返回 502/503/504/000，属于过渡态，不视为就绪也不提前失败。
  if [ "$backend_ok" -eq 1 ] && [ "$code_8791" = "200" ] && [ "$code_8790" = "200" ]; then
    echo "[wsl-dev] backend  http://127.0.0.1:8080 (health ok)"
    echo "[wsl-dev] frontend http://127.0.0.1:8790 (HTTP 200 -> nsh 8791, auto-reload)"

    echo '[wsl-dev] tip: edits via Windows UNC (\\wsl.localhost\...) do not trigger WSL inotify — if frontend changes do not apply, run: bash scripts/wsl-dev.sh --no-sync --restart-nsh'

    exit 0
  fi

  if [ "$((i % 5))" -eq 0 ] || [ "$i" -eq 1 ]; then
    echo "[wsl-dev] waiting (${i}/${WAIT_SECS}s): backend=${code_8080} nsh(8791)=${code_8791} nginx(8790)=${code_8790} (502/000 means nsh is still building)"
  fi
  sleep 1
done

echo "[wsl-dev] services not ready after ${WAIT_SECS}s (backend=${code_8080} health_ok=${backend_ok}, nsh8791=${code_8791}, nginx8790=${code_8790})" >&2
for unit in zaook-dev-server zaook-dev-nsh nginx; do
  state="$(systemctl is-active "$unit" 2>/dev/null || echo unknown)"
  echo "[wsl-dev] unit ${unit}: ${state}" >&2
done
echo "[wsl-dev] diagnostics:" >&2
echo "  systemctl status zaook-dev-server zaook-dev-nsh nginx" >&2
echo "  journalctl -u zaook-dev-nsh -n 30 --no-pager" >&2
exit 1
