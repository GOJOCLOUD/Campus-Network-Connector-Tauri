/**
 * 全局快捷键的**接线**不变量(静态检查)。
 *
 * ## 要盯住的行为
 *
 * 2026-10-26 用户口径:
 * > 「还原成 ctrl+D,容错大一点儿」
 * > 「主流怎么做,我就怎么做」
 *
 * ⇒ 键位是 **⌃S / ⌃D**;触发走**向系统登记**的全局热键
 *   (Carbon `RegisterEventHotKey`,与 Electron 版的 `globalShortcut.register`
 *   同一条路)。
 *
 * ## 为什么要有这条
 *
 * 快捷键这一层同时有三段:
 *
 *   登记(系统全局热键表) ──→ latch(触发许可) ──→ 动作(回放 / 剪贴板直入)
 *
 * 前面那些用例各自只验一段:Rust 单测验的是**判定与 latch 状态机**本身对不对。
 * 但**中间那根线**没人验 —— 比如:
 *   - `register_global_shortcuts` 还带着 `#[cfg(not(target_os = "macos"))]`
 *     ⇒ macOS 上压根没登记 ⇒ 按什么都没反应;
 *   - 插件的 handler 没过 latch ⇒ 按住 Ctrl 连按会连着回放(往屏幕上乱点);
 *   - 只读观察器没起来 ⇒ latch 卡在"锁着" ⇒ 快捷键只work第一次;
 *   - tap 写成了**主动**的(`Default`)⇒ 又依赖上「辅助功能」权限,
 *     而本机 ad-hoc 签名重装后授权会作废 ⇒ 整个失灵。
 *
 * 所以这条用例查的是**接线**:
 *   ① 键位是 `Control+S` / `Control+D`,**不是** `Control+Shift+D`;
 *   ② macOS 也走登记式(那条 cfg 限制不能还在);
 *   ③ 插件 handler 真的过了 latch;
 *   ④ Control 边沿观察器是 **ListenOnly**(不依赖辅助功能权限);
 *   ⑤ 判定:⌃D **只要 Control**。
 *
 * 全部是**静态**检查 —— 不装 App、不需要「辅助功能」权限、秒级出结果。
 */
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..', '..');
const read = (rel) => fs.readFileSync(path.join(ROOT, rel), 'utf8');

const libRs = read('tauri-app/src-tauri/src/lib.rs');
const hotkeyRs = read('tauri-app/src-tauri/src/commands/native/hotkey.rs');
const coreRs = read('tauri-app/src-tauri/src/commands/native/hotkey_core.rs');
const macosRs = read('tauri-app/src-tauri/src/commands/native/macos.rs');
const shortcutsRs = read('tauri-app/src-tauri/src/commands/shortcuts.rs');
const appJsx = read('src/App.jsx');
const guideJsx = read('src/panels/PermissionGuide.jsx');

test('键位是 Control+S / Control+D', () => {
  assert.match(
    libRs,
    /const SHORTCUT_DEFAULT_EXECUTE:\s*&str\s*=\s*"Control\+S";/,
    '默认执行不是 Control+S'
  );
  assert.match(
    libRs,
    /const SHORTCUT_PASTE:\s*&str\s*=\s*"Control\+D";/,
    '剪贴板直入不是 Control+D —— 2026-10-26 起键位是 ⌃D(只要 Control)'
  );
  assert.ok(
    !/const SHORTCUT_PASTE:\s*&str\s*=\s*"Control\+Shift\+D";/.test(libRs),
    '剪贴板直入还是 Control+Shift+D —— 那是 2026-10-25 的旧键位'
  );
});

test('macOS 也走登记式(那条 cfg 限制不能还在)', () => {
  // `register_global_shortcuts` 之前是 `#[cfg(not(target_os = "macos"))]` ——
  // macOS 走的是自己的事件 tap。现在两平台都登记 ⇒ 这条限制必须去掉,
  // 否则 macOS 上**压根没登记** ⇒ 按什么都没反应。
  //
  // ⚠️ 盯的是**函数定义前面**有没有那条 cfg(不是「文件里出现过 cfg」)——
  // 反向写过一次,结果变异在 cfg 之后时判据是绿的(变异自检真的漏过一次)。
  assert.ok(
    !/#\[cfg\(\s*not\s*\(\s*target_os\s*=\s*"macos"\s*\)\s*\)\]\s*(?:#\[[^\]]*\]\s*)*fn\s+register_global_shortcuts/.test(
      libRs
    ),
    'register_global_shortcuts 仍被 #[cfg(not(target_os = "macos"))] 挡着 —— macOS 上没登记'
  );
  // ⚠️ macOS 上的登记**必须走归属仲裁**(`sync_hotkey_ownership`):
  // 先无条件登记、之后才让位的话,中间那一小段时间**两个版本都登记着**
  // ⇒ 那一瞬间按下快捷键会**双响应**。
  assert.match(
    libRs,
    /fn sync_hotkey_ownership\([\s\S]{0,400}?register_global_shortcuts\(app\)/,
    'macOS 上的登记没有走归属仲裁 —— 有一段两个版本都登记着 ⇒ 会双响应'
  );
  // setup 里那条**直接**调用只给非 macOS 用。
  assert.match(
    libRs,
    /#\[cfg\(not\(target_os\s*=\s*"macos"\)\)\]\s*\n\s*register_global_shortcuts\(app\.handle\(\)\);/,
    'setup 里那条直接调用没限定在非 macOS —— macOS 会先无条件登记再让位 ⇒ 有一段双响应'
  );
});

test('登记的回调过了 latch(按住 Ctrl 连按不会连着回放)', () => {
  assert.match(
    libRs,
    /nativecmd::hotkey::try_fire\(\)/,
    '插件 handler 没有过 latch —— 按住 Ctrl 连按会连着触发「默认执行」(回放 ⇒ 乱点)'
  );
  // latch 只在**观察器活着**时才生效 —— 否则观察器一挂,latch 卡在"锁着",
  // 快捷键就只work第一次。
  assert.match(
    libRs,
    /is_alive\(\)\s*&&\s*!nativecmd::hotkey::try_fire\(\)/,
    'latch 没有在观察器不可用时降级 —— 观察器一挂快捷键就再也不响了'
  );
});

test('Control 边沿观察器是 ListenOnly(不依赖辅助功能权限)', () => {
  assert.match(
    hotkeyRs,
    /CGEventTapOptions::ListenOnly/,
    '观察器不是 ListenOnly —— 主动 tap 需要「辅助功能」权限,重装 App 后授权作废就整个失灵'
  );
  assert.match(
    hotkeyRs,
    /CGEventType::FlagsChanged/,
    '观察器不听 FlagsChanged —— 拿不到 Control 的按下/松开边沿'
  );
  assert.ok(
    !/CGEventTapOptions::Default/.test(hotkeyRs),
    'hotkey.rs 里还有主动 tap(Default)—— 触发已经交给系统登记,这里只该只读观察'
  );
});

test('观察器起来了才允许 latch 生效(否则只work第一次)', () => {
  // `start_control_watch` 必须在**登记热键之前**起来 ——
  // 否则热键先触发一次就把 latch 消费掉了,而观察器还没在跑 ⇒ latch 卡死。
  const watch = libRs.indexOf('start_control_watch()');
  const reg = libRs.indexOf('register_global_shortcuts(app.handle());');
  assert.ok(watch >= 0, '没有调用 start_control_watch() —— 拿不到 Control 边沿,latch 解不开');
  assert.ok(reg >= 0, '没有调用 register_global_shortcuts() —— 快捷键压根没登记');
  assert.ok(
    watch < reg,
    '观察器在登记热键**之后**才起来 —— 热键先触发一次就把 latch 消费掉了,latch 卡在"锁着"'
  );
});

test('判定:⌃D 只要 Control(多带 Shift 也照样触发)', () => {
  assert.match(
    coreRs,
    /PrimaryKey::D\s*=>\s*Some\(Hotkey::Paste\)/,
    '判定里 D 还带着条件 —— 键位已改成只要 Control'
  );
});

test('界面文案写的是 ⌃D', () => {
  assert.match(
    guideJsx,
    /剪贴板直入（⌃D）/,
    '权限指引里写的不是「剪贴板直入（⌃D）」—— 文案与实现对不上'
  );
  assert.match(
    appJsx,
    /e\.ctrlKey\s*&&\s*e\.code\s*===\s*'KeyD'/,
    "界面里没有 'e.ctrlKey && e.code === \\'KeyD\\'' 这条判定"
  );
  // 限定作用域:只看那条判定所在的这一行 —— 全文件搜 `shiftKey` 会误命中别的代码。
  const line = appJsx
    .split('\n')
    .find((l) => l.includes("e.code === 'KeyD'"));
  assert.ok(line, '找不到 KeyD 的判定那一行');
  assert.ok(
    !line.includes('shiftKey'),
    `KeyD 的判定里还带着 Shift: ${line.trim()} —— 键位已经改成只要 Control`
  );
});

test('全局热键的归属有仲裁(否则两个版本会同时响应)', () => {
  // macOS 允许多个 App 登记同一个全局热键(Carbon `RegisterEventHotKey` 的文档:
  //「The same hot key can, however, be registered by multiple applications.」)
  // ⇒ 两个版本都登记 ⌃S / ⌃D ⇒ **两个都会触发**
  // ⇒ 「默认执行」回放两遍(往用户屏幕上点两遍)、「剪贴板直入」敲两遍。
  //
  // ⇒ 规则:**起得更早的那个拥有**。
  // ⚠️ 不能只做「检测到对方在跑就让位」—— 两边同时做会**互相让位**
  // ⇒ 谁都不拥有(实测踩过:两个 App 都开着时快捷键全哑)。
  // ⇒ 必须有**仲裁**:比进程启动时间(`ps -o etime=`),谁更早谁拥有。
  assert.match(
    libRs,
    /fn should_own_hotkeys\(\)\s*->\s*bool/,
    '没有归属判定 —— 两个版本会同时响应 ⌃S / ⌃D'
  );
  assert.match(
    libRs,
    /fn other_edition_pid\(\)/,
    '没有「另一个版本的进程 id」的检测'
  );
  // 检测按**进程名**查 Electron 版(与本版的进程名不会互相误命中)。
  assert.match(
    libRs,
    /pgrep[\s\S]{0,400}模拟输入/,
    '检测不是按 Electron 版的进程名查的 —— 认错了对象'
  );
  // 仲裁必须比**启动时刻**,而且判定得走**纯函数**——
  // 方向对不对只有这样才验得了(第一版就把方向写反了)。
  assert.match(
    libRs,
    /fn process_start_key\(pid:\s*i32\)\s*->\s*i64/,
    '没有取进程启动时刻的函数 —— 没法比「谁起得更早」'
  );
  assert.match(
    libRs,
    /decide_hotkey_owner\(\s*mine,\s*theirs,\s*std::process::id\(\) as i32,\s*other,?\s*\)/,
    '归属判定没有走统一的判定函数 —— 方向对不对没人验得了'
  );
  // ⚠️ 不能用 `etime`(运行时长):它是**活的**,每秒跳一次 ⇒
  // 两个版本各自读到的数可能不同 ⇒ 算出来的结论可能不一致 ⇒
  // 有一瞬间两边都以为该自己拥有 ⇒ 双响应。
  assert.doesNotMatch(
    libRs,
    /"etime="/,
    "还在用 `ps -o etime=`(运行时长)—— 两次读到的值可能不同 ⇒ 结论可能不一致 ⇒ 会双响应"
  );
  assert.match(
    libRs,
    /"lstart="/,
    '没有用 `ps -o lstart=`(绝对启动时刻)—— 两次读到的值必然相同'
  );
  // 纯判定在 `hotkey_core.rs` 里 ⇒ 方向由**单测**盯着(cargo test --lib 会跑)。
  assert.match(
    coreRs,
    /pub fn decide_hotkey_owner\(/,
    'hotkey_core.rs 里没有归属判定函数 —— 方向没人验'
  );
  assert.match(
    coreRs,
    /pub fn parse_lstart\(/,
    'hotkey_core.rs 里没有 lstart 解析函数 —— 解析不了会让归属判定瞎猜'
  );
  assert.match(
    coreRs,
    /fn 起得更早的拥有\(\)/,
    '归属判定没有「起得更早的拥有」的单测 —— 方向反了没人知道'
  );
  assert.match(
    coreRs,
    /fn 起得更晚的让位\(\)/,
    '归属判定没有「起得更晚的让位」的单测 —— 方向反了没人知道'
  );
  assert.match(
    coreRs,
    /fn 同一秒启动按pid兜底\(\)/,
    '归属判定没有「同一秒按 pid 兜底」的单测 —— 会同时拥有 ⇒ 双响应'
  );
  // 拿到所有权 ⇒ 登记;让位 ⇒ 注销(不然旧的还留着)。
  assert.match(
    libRs,
    /fn sync_hotkey_ownership\(/,
    '没有同步归属的函数 —— 登记/注销不会跟着所有权走'
  );
  assert.match(
    libRs,
    /own\s*&&\s*!HOTKEYS_REGISTERED\.swap\(true[\s\S]{0,200}?register_global_shortcuts\(app\)/,
    '拿到所有权时没有登记全局热键'
  );
  assert.match(
    libRs,
    /!own\s*&&\s*HOTKEYS_REGISTERED\.swap\(false[\s\S]{0,200}?unregister_global_shortcuts\(app\)/,
    '让位时没有注销全局热键 —— 两个版本仍会同时响应'
  );
  // 要能自愈:一方退出后另一方自动接管 ⇒ 得定期重查。
  assert.match(
    libRs,
    /fn spawn_hotkey_ownership_poller\(/,
    '没有定期重查归属的线程 —— 一方退出后另一个不会接管(得重开 App)'
  );
  // ⚠️ 光盯「线程函数**存在**」不够 —— 线程体里必须**真的在循环重查**。
  // (变异自检里真的漏过一次:把循环体改成直接 return,判据照样绿。)
  const poller = libRs.slice(libRs.indexOf('fn spawn_hotkey_ownership_poller'));
  assert.match(
    poller.slice(0, poller.indexOf('\n}')),
    /loop\s*\{[\s\S]{0,400}?sync_hotkey_ownership\(&app\)/,
    '归属轮询线程没有在循环里调 sync_hotkey_ownership —— 不会自愈'
  );
});

test('逐字键入**每字之间不留间隔**(延迟只加在第一个字之前)', () => {
  // 2026-10-30 用户口径(同 Electron 版):
  // > 「为什么每个字的延迟都出现了?你要加上也是用加第一个字之前的间隔呀」
  //
  // ⇒ 每字之间**不要间隔**;延迟**只加在第一个字之前**(切输入源后等 300ms)。
  //
  // ⚠️ 撤回「每字 30ms」的理由:那条「连发会被接收方丢事件」**从没 A/B 证实过**;
  //   真机实测(2026-10-30)证明真因是**目标输入框没有键盘焦点**,与间隔无关。
  //
  // ⚠️ 判据**限定在 send_text 的函数体里**(别处本来就有 sleep,全文件搜会误命中)。
  const sendText = macosRs.slice(macosRs.indexOf('pub fn send_text'));
  const body = sendText.slice(0, sendText.indexOf('\n}'));
  assert.doesNotMatch(
    body,
    /thread::sleep\s*\(/,
    'send_text 的循环里又有每字停顿了 —— 用户口径:延迟只加在第一个字之前'
  );
  // 「第一个字之前的间隔」必须还在:⌃D 路径切完 ASCII 输入源等 300ms。
  const doPinyin = shortcutsRs.slice(shortcutsRs.indexOf('fn do_pinyin_from_clipboard'));
  assert.match(
    doPinyin.slice(0, doPinyin.indexOf('\n}')),
    /thread::sleep\(std::time::Duration::from_millis\(300\)\)/,
    '切到 ASCII 输入源之后的 300ms 等待没了 —— 那才是「第一个字之前的间隔」'
  );
});

test('⌃D 的键入要跑在后台线程(切输入源 + 键入都不该占着主线程)', () => {
  // 这个动作是被**全局热键回调**调用的(插件回调跑在主线程上)⇒
  // 在主线程上干等(切输入源后的 300ms + 逐字键入)⇒ 窗口假死、看起来像 App 死了。
  assert.match(
    shortcutsRs,
    /pub fn trigger_pinyin_from_clipboard\([^)]*\)[^{]*\{[\s\S]{0,400}?thread::spawn\(/,
    '⌃D 的动作没有放到后台线程 —— 键入期间窗口会假死'
  );
});

test('命中记录里要带「前台是哪个 App」', () => {
  // 合成按键往 **HID** 打 ⇒ 送给「当时最前面的那个 App」。
  // 命中记录里只有「已键入 N 个字符」的话,分不出来是
  // **送错了地方**还是**送到了但被丢事件** —— 两者的修法完全不同。
  // ⇒ 「前台是谁」这一栏是定位的唯一依据(2026-10-30 就是靠它才定位到的)。
  assert.match(
    shortcutsRs,
    /"frontApp":\s*front_app\.unwrap_or\(""\)/,
    '命中记录里没有「前台 App」这一栏 —— 分不清送错地方还是被丢事件'
  );
  assert.match(
    shortcutsRs,
    /pub fn record_shortcut_hit_front\(/,
    '没有带前台 App 的命中记录函数'
  );
  assert.match(
    macosRs,
    /pub fn frontmost_app_name\(\)/,
    '没有读前台 App 的函数 —— 拿不到「前台是谁」'
  );
  assert.match(
    shortcutsRs,
    /frontmost_app_name\(\)/,
    '⌃D 的动作没有记下前台 App'
  );
});
