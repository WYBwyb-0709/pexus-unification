#!/usr/bin/env bash
# 本地验收门禁：编译、全量测试、WASM 包体预算。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
FAILED=0

run_step() {
  local name="$1"; shift
  echo "==> $name"
  if "$@"; then echo "    PASS"; else echo "    FAIL"; FAILED=1; fi
}

run_step "cargo fmt --check" cargo fmt --all -- --check
run_step "cargo test --workspace" cargo test --workspace --quiet

if [ -n "${POLLINATIONS_API_KEY:-}" ]; then
  echo "==> 真实模型外网测试（Pollinations）"
  POLLINATIONS_API_KEY="$POLLINATIONS_API_KEY" \
    cargo test -p pexus-runtime --test live_pollinations -- --ignored --quiet
else
  echo "==> Pollinations 外网测试：SKIP（未设置 POLLINATIONS_API_KEY）"
fi

if [ -n "${AGNES_API_KEY:-}" ]; then
  echo "==> 真实模型外网测试（Agnes 2.5 Flash）"
  AGNES_API_KEY="$AGNES_API_KEY" \
    cargo test -p pexus-runtime --test live_agnes -- --ignored --quiet
else
  echo "==> Agnes 外网测试：SKIP（未设置 AGNES_API_KEY）"
fi

echo "==> WASM 包体预算 (< 60KB)"
if [ -f ui/wasm/pexus_motion.wasm ]; then
  SIZE=$(wc -c < ui/wasm/pexus_motion.wasm)
  if [ "$SIZE" -lt 61440 ]; then
    echo "    PASS ($SIZE bytes)"
  else
    echo "    FAIL ($SIZE bytes)"; FAILED=1
  fi
else
  echo "    SKIP (未运行 scripts/build_wasm.sh)"
fi

echo "==> Lean 形式化源码存在性"
for f in lean/Pexus/Core.lean lean/Pexus/Registry.lean lean/Pexus/Policy.lean \
         lean/Pexus/Ledger.lean lean/Pexus/Causality.lean; do
  [ -f "$f" ] || { echo "    FAIL $f"; FAILED=1; }
done
[ "$FAILED" -eq 0 ] && echo "    PASS"

echo "==> Lean lake build"
if command -v lake >/dev/null 2>&1; then
  run_step "lake build" bash -c 'cd lean && lake build'
else
  run_step "lake build (elan)" bash -c 'cd lean && "$HOME/.elan/bin/lake" build'
fi

echo "==> 新增生产内核存在性"
for f in \
  crates/pexus-compat/src/quickjs_host.rs \
  crates/pexus-remote/src/russh_transport.rs \
  crates/pexus-ledger/src/sqlite_store.rs \
  crates/pexus-keyring/src/lib.rs \
  crates/pexus-desktop/src/lib.rs \
  crates/pexus-unifychat/src/formats.rs \
  ui/src/perf.js \
  ui/src/i18n.js \
  ui/styles/tokens.css \
  crates/pexus-runtime/tests/self_bootstrap.rs \
  crates/pexus-mesh/src/identity.rs \
  crates/pexus-mesh/src/message.rs \
  crates/pexus-mesh/src/p2p.rs \
  crates/pexus-mesh/src/nostr.rs \
  crates/pexus-mesh/src/node.rs \
  crates/pexus-mesh/tests/mesh_e2e.rs \
  mobile/index.html \
  mobile/manifest.webmanifest \
  mobile/sw.js \
  mobile/src/chat.js \
  mobile/src/i18n-mobile.js \
  mobile/styles/chat.css \
  scripts/ui-verify/motion.js \
  scripts/ui-verify/transport_stdio.py \
  scripts/ui-verify/transport_http.py; do
  [ -f "$f" ] || { echo "    FAIL $f"; FAILED=1; }
done
[ "$FAILED" -eq 0 ] && echo "    PASS"

echo "==> GUI 生产级静态门禁"
for panel in tools console ledger subagents unifychat; do
  grep -q "panel--$panel" ui/index.html || { echo "    FAIL 缺少面板 $panel"; FAILED=1; }
done
grep -q 'data-theme="dark"' ui/index.html || { echo "    FAIL 缺少深色主题"; FAILED=1; }
grep -q 'data-theme="light"' ui/styles/tokens.css || { echo "    FAIL 缺少浅色主题变量"; FAILED=1; }
grep -qE "^[[:space:]]*en:[[:space:]]*\{" ui/src/i18n.js || { echo "    FAIL 缺少英文字典"; FAILED=1; }
grep -qE "^[[:space:]]*zh:[[:space:]]*\{" ui/src/i18n.js || { echo "    FAIL 缺少中文字典"; FAILED=1; }
for js in ui/src/*.js; do node --check "$js" >/dev/null 2>&1 || { echo "    FAIL JS 语法 $js"; FAILED=1; }; done
grep -q 'ledger/query' crates/pexus-bridge/src/lib.rs || { echo "    FAIL 缺少账本溯源 RPC ledger/query"; FAILED=1; }
grep -q 'refreshLedger' ui/src/app.js || { echo "    FAIL UI 未接入账本溯源"; FAILED=1; }
[ "$FAILED" -eq 0 ] && echo "    PASS"

echo "==> 移动端 PWA 静态门禁"
for js in mobile/src/*.js mobile/sw.js; do
  node --check "$js" >/dev/null 2>&1 || { echo "    FAIL JS 语法 $js"; FAILED=1; }
done
grep -q '\[hidden\]' mobile/styles/chat.css || { echo "    FAIL 隐藏面板规则缺失"; FAILED=1; }
grep -q 'display: none' mobile/styles/chat.css || { echo "    FAIL 隐藏面板 display 规则缺失"; FAILED=1; }
grep -q 'flex: 1 1 0' mobile/styles/chat.css || { echo "    FAIL tabbar 等分规则缺失"; FAILED=1; }
grep -q '"display": "standalone"' mobile/manifest.webmanifest || { echo "    FAIL PWA standalone 缺失"; FAILED=1; }
for method in mesh/status mesh/identity mesh/send mesh/messages mesh/add_relay mesh/flush; do
  grep -q "$method" crates/pexus-bridge/src/lib.rs || { echo "    FAIL RPC $method 缺失"; FAILED=1; }
done
[ "$FAILED" -eq 0 ] && echo "    PASS"

if [ "$FAILED" -ne 0 ]; then
  echo "验收失败"
  exit 1
fi
echo "全部通过"
