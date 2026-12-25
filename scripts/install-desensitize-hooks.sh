#!/bin/sh
# 安装脱敏门禁 git hooks 到当前仓库的公共 hooks 目录（所有 worktree 共用）。
# 安装后每次 commit / commit --amend / push 都会先用同一套脱敏扫描；
# 私有禁词表默认读 ~/.config/workbuddy-shift/desensitize-denylist.txt（或用环境变量
# DESENSITIZE_DENYLIST_FILE / DESENSITIZE_DENYLIST 覆盖）。
set -eu
ROOT="$(git rev-parse --show-toplevel)"
HOOKS_DIR="$(cd "$ROOT" && git rev-parse --git-path hooks)"
case "$HOOKS_DIR" in
  /*) ;;
  *) HOOKS_DIR="$ROOT/$HOOKS_DIR" ;;
esac
if [ ! -f "$ROOT/scripts/check-desensitization.mjs" ] || [ ! -d "$ROOT/.githooks" ]; then
  echo "找不到 scripts/check-desensitization.mjs 或 .githooks/（请切到包含脱敏 CI 的分支再安装）" >&2
  exit 1
fi
mkdir -p "$HOOKS_DIR/desensitize"
cp "$ROOT/scripts/check-desensitization.mjs" "$HOOKS_DIR/desensitize/check-desensitization.mjs"
for hook in pre-commit commit-msg pre-push; do
  cp "$ROOT/.githooks/$hook" "$HOOKS_DIR/$hook"
  chmod +x "$HOOKS_DIR/$hook"
done
echo "已安装脱敏 hooks 到 ${HOOKS_DIR}（pre-commit / commit-msg / pre-push）"
