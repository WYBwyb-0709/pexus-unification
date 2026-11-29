#!/usr/bin/env bash
# 构建期预编译 + 预压缩 + base64 内联，降低运行时开销（§1.3.3）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/ui/wasm"
mkdir -p "$OUT"

echo "[1/4] cargo build (wasm32-unknown-unknown, release)"
cd "$ROOT"
cargo build --release -p pexus-motion --target wasm32-unknown-unknown

SRC="$ROOT/target/wasm32-unknown-unknown/release/pexus_motion.wasm"
DST="$OUT/pexus_motion.wasm"
cp "$SRC" "$DST"

if command -v wasm-opt >/dev/null 2>&1; then
  echo "[2/4] wasm-opt -Oz"
  wasm-opt -Oz "$DST" -o "$DST"
else
  echo "[2/4] wasm-opt 未安装，跳过（建议: brew install binaryen / apt install binaryen）"
fi

echo "[3/4] Brotli 预压缩"
if command -v brotli >/dev/null 2>&1; then
  brotli -q 11 -f "$DST"
  echo "  -> $DST.br ($(wc -c < "$DST.br") bytes)"
else
  python3 - <<'PY'
import brotli, pathlib
p = pathlib.Path("ui/wasm/pexus_motion.wasm")
(p.with_suffix(".wasm.br")).write_bytes(brotli.compress(p.read_bytes(), quality=11))
print("  ->", p.with_suffix(".wasm.br").stat().st_size, "bytes")
PY
fi

echo "[4/4] 生成 ui/src/wasm-inline.js"
python3 - <<'PY'
import base64, pathlib
p = pathlib.Path("ui/wasm/pexus_motion.wasm")
b64 = base64.b64encode(p.read_bytes()).decode("ascii")
out = pathlib.Path("ui/src/wasm-inline.js")
out.write_text(
    "// 构建期生成：内联 WASM 模块，避免运行时网络/磁盘往返。\n"
    "window.__PEXUS_WASM_BASE64__ = \"" + b64 + "\";\n"
)
print("  ->", out, f"({p.stat().st_size} bytes raw)")
PY

echo "完成。WASM 原始大小: $(wc -c < "$DST") bytes（预算 gzip < 60KB）"
