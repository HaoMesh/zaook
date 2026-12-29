#!/usr/bin/env bash
# zaook 端到端 API 冒烟：调用 scripts/smoke.py，参数见 --help。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exec python3 "$ROOT/scripts/smoke.py" "$@"
