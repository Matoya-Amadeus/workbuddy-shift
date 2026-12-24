#!/bin/bash
# 构建 macOS .app（debug|release），随后执行 scripts/fix-app.sh 补前端资源与签名。
#
# - debug：自动更新签名是可选的。本机存在 updater 私钥（默认
#   ~/.workbuddy-shift/workbuddy-shift-updater.key，可用 WORKBUDDY_SHIFT_UPDATER_KEY 覆盖）时
#   正常签名 updater 产物；缺失时用 --config 覆盖 bundle.createUpdaterArtifacts=false，
#   只构建本地 .app（不生成 .sig），避免 `pnpm run build:app` 以退出码 1 结束。
# - release：优先使用生产私钥；若生产私钥缺失但存在本地开发密钥（默认
#   ~/.workbuddy-shift/workbuddy-shift-updater.dev.key，可用 WORKBUDDY_SHIFT_UPDATER_DEV_KEY
#   覆盖，配套 .pub 文件），则用开发密钥签名并通过 --config 临时覆盖
#   plugins.updater.pubkey，让本地 release 构建自洽可测（不修改仓库配置；正式发布仍走
#   CI secrets，不能用开发密钥发布的包冒充正式更新源）。
set -u
cd "$(dirname "$0")/.." || exit 1

MODE="${1:-debug}"
KEY_PATH="${WORKBUDDY_SHIFT_UPDATER_KEY:-$HOME/.workbuddy-shift/workbuddy-shift-updater.key}"
DEV_KEY_PATH="${WORKBUDDY_SHIFT_UPDATER_DEV_KEY:-$HOME/.workbuddy-shift/workbuddy-shift-updater.dev.key}"
KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-workbuddy-shift-dev}"

SIGN_KEY=""
PUBKEY_OVERRIDE=""
if [ -s "$KEY_PATH" ]; then
  SIGN_KEY="$KEY_PATH"
elif [ "$MODE" = "release" ] && [ -s "$DEV_KEY_PATH" ] && [ -s "${DEV_KEY_PATH}.pub" ]; then
  echo "build-app: 未找到生产签名私钥（${KEY_PATH}），release 本地构建改用开发签名密钥（${DEV_KEY_PATH}）并临时覆盖 plugins.updater.pubkey；仅用于本地验证，正式发布请走 CI secrets" >&2
  SIGN_KEY="$DEV_KEY_PATH"
  PUBKEY_OVERRIDE="$(tr -d '\r\n' < "${DEV_KEY_PATH}.pub")"
fi

if [ -n "$SIGN_KEY" ]; then
  export TAURI_SIGNING_PRIVATE_KEY="$(cat "$SIGN_KEY")"
  export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$KEY_PASSWORD"
  if [ "$MODE" = "release" ]; then
    if [ -n "$PUBKEY_OVERRIDE" ]; then
      pnpm run tauri build --bundles app --config "{\"plugins\":{\"updater\":{\"pubkey\":\"${PUBKEY_OVERRIDE}\"}}}"
    else
      pnpm run tauri build --bundles app
    fi
  else
    pnpm run tauri build --debug --bundles app
  fi
  rc=$?
else
  if [ "$MODE" = "release" ]; then
    echo "build-app: 缺少自动更新签名私钥：${KEY_PATH}（release 本地构建还可用开发密钥 ${DEV_KEY_PATH} + .pub；正式发布需仓库 secrets）" >&2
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
