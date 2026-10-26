/**
 * 录制链路的**接线**不变量(静态检查)。
 *
 * ## 为什么要有这条
 *
 * 「点多次只录上两个」的修复是**一串接线**:
 *
 *   窗口 focus/blur ──→ 原生层「我们是不是前台」 ──→ 排除判定
 *                                        └──→ 前端查 tapFailed、显示被排除数
 *
 * 前面那些用例(判定真值表 / 界面用例)各自只验一段:
 * 真值表验的是**判定本身**对不对,界面用例验的是**界面**会不会如实显示。
 * 但**中间那根线**没人验 —— 比如 `set_window_active` 压根没被调用,
 * 那原生层里的 `active` 永远是初始值,判定看着对、实际 bug 还在。
 *
 * 所以这条用例查的是**接线**:
 *   ① 桥(bridge)调用的每个录制命令,后端**真的注册了**
 *      (名字拼错 ⇒ `invoke` 抛错 ⇒ 被 `.catch(() => 0)` 吞掉 ⇒ 静默返回 0);
 *   ② 后端**真的**在窗口 Focused 事件里把前台状态推给判定;
 *   ③ 判定是**纯函数**、且宽限期是个常量(便于两边对拍);
 *   ④ 界面**真的**去查 `tapFailed`、**真的**去读被排除的点击数。
 *
 * 全部是**静态**检查 —— 不装 App、不需要「辅助功能」权限、秒级出结果。
 */
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..', '..');
const read = (rel) => fs.readFileSync(path.join(ROOT, rel), 'utf8');

const bridge = read('src/tauri-bridge.js');
const libRs = read('tauri-app/src-tauri/src/lib.rs');
const recordingRs = read('tauri-app/src-tauri/src/commands/native/recording.rs');
const appJsx = read('src/App.jsx');

/** 录制用到的全部命令(桥里 invoke 的名字 ⇒ 后端注册的函数名) */
const COMMANDS = [
  'start_recording',
  'stop_recording',
  'get_recording_clicks',
  'clear_recording_clicks',
  'remove_recording_click',
  'is_recording',
  'tap_failed',
  'excluded_click_count',
];

test('录制命令:桥里 invoke 的每个命令后端都注册了', () => {
  for (const cmd of COMMANDS) {
    assert.ok(
      bridge.includes(`invoke('${cmd}'`),
      `桥里没有调用 ${cmd}`
    );
    assert.ok(
      new RegExp(`nativecmd::${cmd}\\b`).test(libRs),
      `后端没有注册 ${cmd} —— 桥调它会抛错,然后被 .catch 吞掉(静默返回默认值)`
    );
  }
});

test('后端真的在窗口 Focused 事件里把前台状态推给判定', () => {
  const ok =
    /WindowEvent::Focused\([^)]*\)\s*=>\s*\{[^}]*set_window_active\(/.test(libRs);
  assert.ok(
    ok,
    '窗口 Focused 事件没有把「我们是不是前台」推给排除判定 —— 判定会一直用初始值'
  );
});

test('排除判定是纯函数,宽限期是个常量(便于两边对拍)', () => {
  assert.match(
    recordingRs,
    /pub fn should_exclude\(\s*in_rect:\s*bool\s*,\s*active:\s*bool\s*,\s*focus_age_ms:\s*f64\s*\)\s*->\s*bool/,
    '排除判定不是那个形状的纯函数 —— 与 Electron 侧对不上'
  );
  assert.match(
    recordingRs,
    /pub const FOCUS_GRACE_MS:\s*f64\s*=\s*([0-9.]+);/,
    '找不到宽限期常量 FOCUS_GRACE_MS'
  );
  const ms = Number(recordingRs.match(/pub const FOCUS_GRACE_MS:\s*f64\s*=\s*([0-9.]+);/)[1]);
  assert.strictEqual(
    ms,
    500.0,
    `宽限期是 ${ms}ms,Electron 那边是 500ms —— 两边必须一样(否则两边行为不一致)`
  );
});

test('自检期间的前台状态由守卫管着(跑完必须还原)', () => {
  // 只看 `diagnose_exclusion` 的**函数体** ——
  // 整个文件里搜会误命中测试模块里的同名写法。
  const start = recordingRs.indexOf('pub fn diagnose_exclusion');
  assert.ok(start >= 0, '找不到 diagnose_exclusion');
  const end = recordingRs.indexOf('\n#[cfg(test)]', start);
  const body = recordingRs.slice(start, end < 0 ? undefined : end);
  assert.match(
    body,
    /FrontmostGuard::take\(\)/,
    '自检没有用守卫包住前台状态 —— 自检跑完可能把状态留在假的上面'
  );
  assert.match(
    recordingRs,
    /impl Drop for FrontmostGuard[\s\S]{0,200}?restore\(\)/,
    '守卫没有在离开作用域时还原前台状态'
  );
});

test('界面真的去查 tapFailed、真的去读被排除的点击数', () => {
  assert.match(
    appJsx,
    /cnc\.tapFailed\(\)/,
    '界面从不查 tapFailed —— 监听失败时界面会一直显示「录制中」(静默失败)'
  );
  assert.match(
    appJsx,
    /cnc\.excludedClickCount\(/,
    '界面从不读被排除的点击数 —— 用户看不到「少的那几条去哪了」'
  );
});
