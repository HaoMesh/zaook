#!/usr/bin/env bash
# zaook 卸载脚本
# 用法: scripts/uninstall.sh [--purge] [--help]
set -euo pipefail

readonly LOG_PREFIX="[zaook-uninstall]"
readonly SERVICE_NAME="zaook.service"
readonly SERVICE_FILE="/etc/systemd/system/zaook.service"
readonly KEEP_DIRS=("/etc/zaook" "/var/lib/zaook" "/var/log/zaook")

PURGE=0

log()  { printf '%s %s\n' "$LOG_PREFIX" "$*"; }
warn() { printf '%s [警告] %s\n' "$LOG_PREFIX" "$*" >&2; }
err()  { printf '%s [错误] %s\n' "$LOG_PREFIX" "$*" >&2; }
die()  { err "$*"; exit 1; }

usage() {
  cat <<'EOF'
用法: scripts/uninstall.sh [选项]

卸载 zaook：停止并禁用 systemd 服务、删除 systemd 单元文件、删除已安装的二进制文件。

选项:
  --purge       彻底卸载：额外删除 /etc/zaook、/var/lib/zaook、/var/log/zaook
  -h, --help    显示本帮助信息并退出

说明:
  * 不带 --purge 时，配置目录 /etc/zaook、数据目录 /var/lib/zaook、
    日志目录 /var/log/zaook 会被保留。
  * 本脚本必须以 root 身份运行（例如: sudo scripts/uninstall.sh）。
  * 仅删除明确列出的路径，不会递归扫描或删除其他文件。
EOF
}

# ---------- 参数解析 ----------
while [[ $# -gt 0 ]]; do
  case "$1" in
    --purge)
      PURGE=1
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      err "未知参数: $1"
      usage >&2
      exit 1
      ;;
  esac
  shift
done

# ---------- Root 检查 ----------
if [[ ${EUID:-$(id -u)} -ne 0 ]]; then
  die "需要 root 权限才能卸载 zaook，请使用 sudo 或切换到 root 用户后重新运行本脚本"
fi

# ---------- 工具函数 ----------
has_systemd() {
  command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]
}

stop_and_disable_service() {
  if has_systemd; then
    log "检测到可用的 systemd，将停止并禁用服务 ${SERVICE_NAME}（若服务不存在会自动忽略）"
    systemctl stop "${SERVICE_NAME}" 2>/dev/null || true
    systemctl disable "${SERVICE_NAME}" 2>/dev/null || true
    log "服务 ${SERVICE_NAME} 已停止并禁用"
  else
    warn "未检测到可用的 systemd（缺少 systemctl 或 /run/systemd/system 不存在），跳过停止/禁用服务"
  fi
}

remove_service_file() {
  if [[ -e "$SERVICE_FILE" || -L "$SERVICE_FILE" ]]; then
    log "将删除 systemd 单元文件: ${SERVICE_FILE}"
    rm -f -- "${SERVICE_FILE}"
    log "已删除: ${SERVICE_FILE}"
  else
    log "systemd 单元文件不存在，无需删除: ${SERVICE_FILE}"
  fi

  if has_systemd; then
    log "重新加载 systemd 配置: systemctl daemon-reload"
    systemctl daemon-reload 2>/dev/null || true
  else
    warn "systemd 不可用，跳过 systemctl daemon-reload"
  fi
}

remove_binaries() {
  log "开始清理二进制文件（仅限明确路径，不递归）"

  local -a targets=()
  local -a bak_files=()

  targets+=("/usr/local/bin/zaook-server")
  targets+=("/usr/local/bin/zaook-server.old")

  # 使用 nullglob 展开备份文件通配符，避免无匹配时保留字面量
  shopt -s nullglob
  bak_files=(/usr/local/bin/zaook-server.bak-*)
  shopt -u nullglob

  local f
  if (( ${#bak_files[@]} > 0 )); then
    for f in "${bak_files[@]}"; do
      if [[ -n "$f" ]]; then
        targets+=("$f")
      fi
    done
  fi

  local removed=0
  local skipped=0
  local path

  for path in "${targets[@]}"; do
    if [[ -z "$path" ]]; then
      warn "跳过空的文件路径（不应出现）"
      continue
    fi

    if [[ -e "$path" || -L "$path" ]]; then
      log "将删除二进制文件: ${path}"
      rm -f -- "$path"
      removed=$((removed + 1))
    else
      log "跳过（文件不存在）: ${path}"
      skipped=$((skipped + 1))
    fi
  done

  log "二进制文件清理完成：已删除 ${removed} 个，跳过不存在的 ${skipped} 个"
}

print_keep_summary() {
  log "以下目录已保留（未删除）："
  printf '  - %s\n' "/etc/zaook" "/var/lib/zaook" "/var/log/zaook"
  log "如需彻底清理，可执行以下任一方式："
  printf '  1) 重新运行本脚本并加上 --purge 参数: sudo %s --purge\n' "$0"
  printf '  2) 手动删除: sudo rm -rf /etc/zaook /var/lib/zaook /var/log/zaook\n'
  warn "提示：删除 /var/lib/zaook 会永久丢失数据库等用户数据，请谨慎操作！"
}

purge_data_dirs() {
  local d

  log "将彻底删除以下目录："
  for d in "${KEEP_DIRS[@]}"; do
    printf '  - %s\n' "$d"
  done

  # 严格白名单校验：逐项确认路径非空且与预期完全一致，绝不对空变量执行 rm
  for d in "${KEEP_DIRS[@]}"; do
    if [[ -z "$d" ]]; then
      die "内部错误：检测到空路径，已中止删除操作"
    fi
    case "$d" in
      /etc/zaook|/var/lib/zaook|/var/log/zaook)
        ;;
      *)
        die "内部错误：拒绝删除非预期路径: ${d}"
        ;;
    esac
  done

  local removed=0
  local skipped=0

  for d in "${KEEP_DIRS[@]}"; do
    if [[ -e "$d" || -L "$d" ]]; then
      log "将删除目录: $d"
      rm -rf -- "$d"
      removed=$((removed + 1))
    else
      log "跳过（目录不存在）: $d"
      skipped=$((skipped + 1))
    fi
  done

  log "目录清理完成：已删除 ${removed} 个，跳过不存在的 ${skipped} 个"
}

# ---------- 主流程 ----------
main() {
  log "开始卸载 zaook ..."
  stop_and_disable_service
  remove_service_file
  remove_binaries

  if (( PURGE == 1 )); then
    purge_data_dirs
    log "卸载完成（--purge 模式）：服务、systemd 单元、二进制文件以及配置/数据/日志目录均已清理"
  else
    print_keep_summary
    log "卸载完成：服务与二进制文件已移除，数据目录已保留"
  fi
}

main
