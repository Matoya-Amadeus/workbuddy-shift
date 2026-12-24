#!/bin/bash
# 构建 macOS .app（debug|release），随后执行 scripts/fix-app.sh 补前端资源与签名。
#
# - debug：自动更新签名是可选的。本机存在 updater 私钥（默认
#   ~/.workbuddy-shift/workbuddy-shift-updater.key，可用 WORKBUDDY_SHIFT_UPDATER_KEY 覆盖）时
#   正常签名 updater 产物；缺失时用 --config 覆盖 bundle.createUpdaterArtifacts=false，
#   只构建本地 .app（不生成 .sig），避免 `pnpm run build:app` 以退出码 1 结束。
# - release：必须提供私钥，缺失时直接报错退出（不产出无法自动更新的安装包）。
set -u
cd "$(dirname "$0")/.." || exit 1

MODE="${1:-debug}"
KEY_PATH="${WORKBUDDY_SHIFT_UPDATER_KEY:-$HOME/.workbuddy-shift/workbuddy-shift-updater.key}"
KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-workbuddy-shift-dev}"

if [ -s "$KEY_PATH" ]; then
  export TAURI_SIGNING_PRIVATE_KEY="$(cat "$KEY_PATH")"
  export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$KEY_PASSWORD"
  if [ "$MODE" = "release" ]; then
    pnpm run tauri build --bundles app
  else
    pnpm run tauri build --debug --bundles app
  fi
  rc=$?
else
  if [ "$MODE" = "release" ]; then
    echo "build-app: 缺少自动更新签名私钥：${KEY_PATH}（release 构建必须提供，或用 WORKBUDDY_SHIFT_UPDATER_KEY 指定）" >&2
    exit 1
  fi
  echo "build-app: 未找到自动更新签名私钥（${KEY_PATH}），debug 本地构建跳过 updater 签名产物（bundle.createUpdaterArtifacts=false）" >&2
  pnpm run tauri build --debug --bundles app --config '{"bundle":{"createUpdaterArtifacts":false}}'
  rc=$?
fi

sh scripts/fix-app.sh
fix_rc=$?
if [ "$rc" -ne 0 ]; then
  exit "$rc"
fi
exit "$fix_rc"
