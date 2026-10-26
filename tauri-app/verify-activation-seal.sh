#!/usr/bin/env bash
# 激活状态密封：**Rust 版 vs Electron 版** 对拍
#
#   tauri-app/verify-activation-seal.sh
#
# 2026-10-26 用户口径:「tauri 暂时采用和 electron 一样的加密方式 激活码」。
# 这条脚本就是这句话的**可复核证据**:
#
#   ① 两边把**同一份状态**封成信封,信封必须**逐字节相同**;
#   ② Rust 封的,Electron 的算法必须**解得开**;
#   ③ Electron 封的,Rust 必须**解得开**;
#   ④ 改一个字节,Rust 必须**解不开**(防篡改确实在起作用)。
#
# Electron 那边的算法是**照抄** `electron/main.js` 的
# `sealActivationState` / `unsealActivationState` / `getStateSigningKey`。
# 脚本会先**核对 main.js 里那几行还在不在** —— 万一 Electron 那边改了口径,
# 这里会直接报「副本可能已过期」,而不是拿一份过期的副本自说自话。
set -euo pipefail
ROOT="$(cd "$(dirname "$0")" && pwd)"          # tauri-app
CARGO_DIR="$ROOT/src-tauri"
ELECTRON_REPO="${CNC_ELECTRON_REPO:-$ROOT/../../electron}"
MAIN_JS="$ELECTRON_REPO/main.js"

if [ ! -f "$MAIN_JS" ]; then
  echo "找不到 Electron 仓: $MAIN_JS"
  echo "可以用环境变量指定: CNC_ELECTRON_REPO=/path/to/electron"
  exit 1
fi

# ── Electron 的算法(main.js 的原样抄写)──────────────────
NODE_ALGO=$(cat <<'JS'
const crypto = require('crypto');
const SALT = 'campus-network-connector/offline-state/v2';
function getStateSigningKey(machineHash) {
  return crypto.createHash('sha256').update(`${SALT}:${machineHash}`).digest();
}
function normalizeActivationState(raw = {}) {
  return {
    installId: String(raw.installId || ''),
    deviceUuid: String(raw.deviceUuid || ''),
    machineHash: String(raw.machineHash || ''),
    trialUsed: raw.trialUsed === true,
    trialExpiresAt: Number(raw.trialExpiresAt || 0) || 0,
    license: String(raw.license || ''),
    firstSeenAt: Number(raw.firstSeenAt || 0) || 0,
    lastSeenAt: Number(raw.lastSeenAt || 0) || 0,
  };
}
function sealActivationState(state) {
  const normalized = normalizeActivationState(state);
  const payload = Buffer.from(JSON.stringify(normalized), 'utf-8');
  const mac = crypto.createHmac('sha256', getStateSigningKey(normalized.machineHash))
    .update(payload).digest('hex');
  return Buffer.from(JSON.stringify({
    v: 2,
    payload: payload.toString('base64'),
    mac,
  }), 'utf-8');
}
function unsealActivationState(buffer) {
  try {
    const envelope = JSON.parse(buffer.toString('utf-8') || '{}');
    if (Number(envelope.v || 0) !== 2) return null;
    const payload = Buffer.from(String(envelope.payload || ''), 'base64');
    const state = normalizeActivationState(JSON.parse(payload.toString('utf-8') || '{}'));
    if (!state.machineHash) return null;
    const expectedMac = crypto.createHmac('sha256', getStateSigningKey(state.machineHash))
      .update(payload).digest('hex');
    if (expectedMac !== String(envelope.mac || '')) return null;
    return state;
  } catch (_) { return null; }
}
JS
)

echo "── 核对 Electron 仓里的算法是不是还是这一套 ──"
stale=0
check() {
  if grep -qF "$1" "$MAIN_JS"; then
    echo "  ✔ $2"
  else
    echo "  ✘ $2 —— main.js 里找不到了,脚本里的副本可能已过期"
    stale=1
  fi
}
check "const ACTIVATION_STATE_SALT = 'campus-network-connector/offline-state/v2';" "盐值没变"
check "payload: payload.toString('base64')," "payload 用标准 base64"
check "createHmac('sha256', getStateSigningKey(normalized.machineHash))" "mac 用 HMAC-SHA256(状态密钥)"
check "v: 2," "信封版本是 2"
if [ "$stale" != "0" ]; then
  echo "⇒ Electron 那边改了口径:先同步 $MAIN_JS,再谈对拍。"
  exit 1
fi

TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT

# ── 一份固定状态(两边用同一份)──────────────────────────
cat > "$TMP/state.json" <<'JSON'
{"installId":"11111111-2222-3333-4444-555555555555","deviceUuid":"abcdef01-2345-6789-abcd-ef0123456789","machineHash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","trialUsed":true,"trialExpiresAt":1700000000000,"license":"cs1.eyJ2IjoxLCJwcm9kdWN0IjoiY2FtcHVzLW5ldHdvcmstY29ubmVjdG9yIn0.sig","firstSeenAt":1690000000000,"lastSeenAt":1700000000000}
JSON
MH="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

echo "── Rust 封 ──"
( cd "$CARGO_DIR" && cargo run --quiet --example activation_seal -- seal "$MH" "$TMP/state.json" ) > "$TMP/rust.json"
echo "  $(cat "$TMP/rust.json" | head -c 90)…"

echo "── Electron 算法封 ──"
node -e "
$NODE_ALGO
const fs = require('fs');
const state = JSON.parse(fs.readFileSync('$TMP/state.json', 'utf-8'));
fs.writeFileSync('$TMP/node.json', sealActivationState(state));
"
echo "  $(head -c 90 "$TMP/node.json")…"

fail=0
# 归一化:去掉尾换行(Rust 的 println! 会带一个 \n,Node 写文件不带)
printf '%s' "$(cat "$TMP/rust.json")" > "$TMP/rust.norm"
printf '%s' "$(cat "$TMP/node.json")" > "$TMP/node.norm"
echo "── ① 逐字节比对 ──"
if cmp -s "$TMP/rust.norm" "$TMP/node.norm"; then
  echo "  ✔ 两边算出的信封逐字节相同"
else
  echo "  ✘ 两边算出的信封不一样:"
  echo "    rust: $(cat "$TMP/rust.json")"
  echo "    node: $(cat "$TMP/node.json")"
  fail=1
fi

echo "── ② Rust 封的,Electron 的算法解得开吗 ──"
node -e "
$NODE_ALGO
const fs = require('fs');
const st = unsealActivationState(fs.readFileSync('$TMP/rust.norm'));
if (!st) { console.log('  ✘ 解不开'); process.exit(1); }
const want = JSON.parse(fs.readFileSync('$TMP/state.json', 'utf-8'));
const ok = JSON.stringify(st) === JSON.stringify(want);
console.log(ok ? '  ✔ 解开了,内容一致' : '  ✘ 解开了但内容对不上');
process.exit(ok ? 0 : 1);
" || fail=1

echo "── ③ Electron 封的,Rust 解得开吗 ──"
if ( cd "$CARGO_DIR" && cargo run --quiet --example activation_seal -- unseal "$TMP/node.norm" ) > "$TMP/rust-unsealed.json" 2>"$TMP/rust-unseal.err"; then
  if cmp -s "$TMP/rust-unsealed.json" "$TMP/state.json"; then
    echo "  ✔ 解开了,内容逐字节一致"
  else
    echo "  ✘ 解开了但内容对不上"
    fail=1
  fi
else
  echo "  ✘ Rust 解不开: $(cat "$TMP/rust-unseal.err")"
  fail=1
fi

echo "── ④ 改一个字节,必须解不开 ──"
python3 - "$TMP/node.json" "$TMP/tampered.json" <<'PY'
import sys
src, dst = sys.argv[1], sys.argv[2]
s = open(src).read()
# 把 payload 里第一个字符换掉(mac 不动)
i = s.index('"payload":"') + len('"payload":"')
ch = 'A' if s[i] != 'A' else 'B'
open(dst, 'w').write(s[:i] + ch + s[i+1:])
PY
if ( cd "$CARGO_DIR" && cargo run --quiet --example activation_seal -- unseal "$TMP/tampered.json" ) >/dev/null 2>&1; then
  echo "  ✘ 改了一个字节还解得开 ⇒ 根本没在校验"
  fail=1
else
  echo "  ✔ 改了一个字节就解不开了"
fi

if [ "$fail" = "0" ]; then
  echo ""
  echo "✔ 激活状态密封:Rust 与 Electron 完全一致(逐字节相同、互读通过、篡改可识别)"
else
  echo ""
  echo "✘ 对拍没过"
fi
exit "$fail"
