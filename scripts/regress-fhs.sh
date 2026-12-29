#!/usr/bin/env bash
# zaook FHS 安装全流程回归：install → check → backup → upgrade → restore → uninstall → --purge
# 仅用于测试机/WSL（需 root + systemd；会覆盖并最终清理 /etc/zaook、/var/lib/zaook、/var/log/zaook）。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exec python3 "$ROOT/scripts/regress-fhs.py" "$@"
