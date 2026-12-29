#!/usr/bin/env bash
# 确保 WSL（Ubuntu）内 zaook 开发环境可用：
#   1. 源码镜像同步到 Windows（/mnt/e/ROOT/zaook，可 --no-sync 跳过）
#   2. 常驻服务：zaook-dev-server(8080 debug 后端)、zaook-dev-nsh(8791 nsh 热更新)、
#      nginx(8790 反代 8791，gzip + /ws Origin 改写)
#   3. 健康检查 8080 /api/v1/health 与 8790
#
# WSL 需由 Windows 侧保活，避免空闲自动关机：
#   wsl -d Ubuntu -u root -e sleep infinity
#
# 用法（WSL 内）：bash /root/zaook/scripts/wsl-dev.sh [--no-sync]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export LANG="${LANG:-C.UTF-8}"

if [ "${1:-}" != "--no-sync" ] && [ -d /mnt/e/ROOT/zaook ]; then
  bash "$SCRIPT_DIR/wsl-sync.sh" "$ROOT" /mnt/e/ROOT/zaook \
    || echo "[wsl-dev] mirror sync skipped" >&2
fi

for unit in zaook-dev-server zaook-dev-nsh nginx; do
  systemctl enable "$unit" >/dev/null 2>&1 || true
  if ! systemctl is-active --quiet "$unit"; then
    systemctl start "$unit"
  fi
done

echo "[wsl-dev] waiting for services..."
for _ in $(seq 1 45); do
  if curl -fsS -m 2 http://127.0.0.1:8080/api/v1/health >/dev/null 2>&1 \
    && curl -fsS -m 2 -o /dev/null http://127.0.0.1:8790/; then
    echo "[wsl-dev] backend  http://127.0.0.1:8080 (health ok)"
    echo "[wsl-dev] frontend http://127.0.0.1:8790 (dev, auto-reload)"
    exit 0
  fi
  sleep 1
done

echo "[wsl-dev] services not ready; check: systemctl status zaook-dev-server zaook-dev-nsh nginx" >&2
exit 1
