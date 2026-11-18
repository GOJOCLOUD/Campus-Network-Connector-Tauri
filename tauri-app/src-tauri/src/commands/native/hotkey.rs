//! macOS 全局快捷键:**只读观察 Control 的按下/松开边沿**(给 latch 用)。
//!
//! ## 触发在哪:向系统登记(主流做法)
//!
//! 2026-10-26 用户口径:「主流怎么做,我就怎么做」
//! ⇒ macOS 线改成**向系统登记**全局热键 —— 和 Electron 版的
//! `globalShortcut.register('Ctrl+S' / 'Ctrl+D')`、Windows 的 `RegisterHotKey`
//! 是同一条路(系统维护一张全局热键表,先注册先得,后来者注册**失败**而不是"抢到")。
//!
//! 登记由 `tauri_plugin_global_shortcut` 做(见 `lib.rs` 的
//! `register_global_shortcuts`),本模块**不再负责触发**。
//!
//! ## 那本模块还管什么:latch(触发许可)
//!
//! 系统的全局热键**只在按下时回调**,不告诉你 Control 什么时候松开 ⇒
//! 靠它自己解不开 latch。按住 Ctrl 连按 D 会连着触发,而「默认执行」的动作是
//! **回放** —— 连着触发就是往用户屏幕上乱点一串合成点击。
//!
//! 所以这里另开一个 **ListenOnly** 的键盘 tap 观察 Control 的边沿:
//! Control 一松开就重新武装。
//!
//! ## 为什么 ListenOnly 就够、而且不要「辅助功能」权限
//!
//! - **ListenOnly**(会话级只读)**不改也不吞事件** —— 本模块只"看",不干预键盘。
//! - 会话级只读监听**不需要「辅助功能」权限**(Electron 版同一招在 ad-hoc 签名下
//!   实测可用:启动日志 `[shortcut] Ctrl+S=true Ctrl+D=true latch=true`)。
//! - 这也是改成登记式之后**顺带解掉的一个卡点**:登记式本身(Carbon
//!   `RegisterEventHotKey`)也不依赖辅助功能权限 ⇒ macOS 线的快捷键
//!   **不再因为重装 App 导致授权作废而整个失灵**。
//!
//! 口径与 Electron 版一致:**⌃S** = 默认执行,**⌃D** = 读剪贴板并键入
//! (只认 Control、不认 Command;详见 ADR-0024)。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use core_foundation::runloop::{CFRunLoop, CFRunLoopRunResult};
use core_foundation_sys::runloop::kCFRunLoopDefaultMode;
use core_graphics::event::{
    CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType,
};

use super::hotkey_core::Latch;

/// 兜底轮询的周期(毫秒):多久问一次系统「物理上 Control 现在按着没有」。
///
/// - 这是**解锁**的最坏延迟 —— 事件边沿丢了以后,用户最多多等这么久就能再触发;
/// - 100ms 一次的系统状态查询几乎不花钱(读的是当前硬件修饰键状态)。
///
/// 与 Electron 版 `main.js` 的 `CONTROL_POLL_MS` **同值**。
const CONTROL_POLL_MS: u64 = 100;

// ── 物理 Control 状态(兜底轮询用)────────────────────────────────
//
// `core-graphics` 没有导出 `CGEventSourceFlagsState`,自己声明。
//
// ⚠️ 用 **HIDSystemState**(硬件状态)而不是 CombinedSessionState(会话合并状态):
// 后者会把**别的 App 合成的**修饰键也算进去(我们自己回放时就在合成按键),
// 那会让「Control 没按着」这个判断**永远不成立** ⇒ 兜底解锁形同虚设。
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceFlagsState(state: u32) -> u64;
}

/// `kCGEventSourceStateHIDSystemState`(硬件状态)。
const CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: u32 = 1;

/// 当前**物理** Control 键是不是按着。
///
/// ## 为什么需要它
///
/// 事件边沿(tap)会**丢**:
/// - 系统把 tap 关掉(超时 / 用户输入)—— 那一刻之后的边沿都没了;
/// - tap 重建窗口内发生的按键收不到;
/// - 安全输入(session 级 tap 收不到事件)期间一个事件都没有。
///
/// 而 latch 的解锁**只有**这一条路 ⇒ 丢一次 ⇒ 快捷键**永久失灵**
/// (2026-11-02 实测事故:⌃D 连着命中 14 次之后再按就没反应了,
///  `diag.json` 里 `tap.alive=true` 但 `latchArmed=false`)。
///
/// 这一路是**直接问系统「现在按着没有」**,不依赖任何事件 ⇒ 丢不了。
fn control_key_held_physically() -> bool {
    let flags = unsafe { CGEventSourceFlagsState(CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE) };
    CGEventFlags::from_bits_truncate(flags).contains(CGEventFlags::CGEventFlagControl)
}

/// 只读观察器的状态。
struct WatchState {
    /// 观察器是否活着
    alive: bool,
    /// 起不来的原因
    error: String,
    /// **当前按住的 Control**(用来做边沿检测:只在状态变化时喂 latch)
    ctrl_down: bool,
    /// **最近一次轮询**读到的物理状态(诊断用)。
    ///
    /// 这一栏能一眼分清两种「没反应」:
    /// - `pollHeld=false` 而 `latchArmed=false` ⇒ **闩锁卡住了**
    ///   (物理上 Control 明明没按着,却还锁着 ⇒ 解锁的那次事件丢了);
    /// - `pollHeld=true` ⇒ 用户**正按着** Control,锁着是设计如此。
    poll_held: bool,
    /// tap 被系统关掉过几次(>0 = 观察源出过事,诊断用)。
    disable_count: u64,
    /// **触发许可(latch)** —— 见 [`Latch`]
    latch: Latch,
}

impl Default for WatchState {
    fn default() -> Self {
        WatchState {
            alive: false,
            error: String::new(),
            ctrl_down: false,
            poll_held: false,
            disable_count: 0,
            latch: Latch::new(),
        }
    }
}

impl WatchState {
    /// Control 的**边沿**:状态变了才喂 latch。
    ///
    /// 为什么要做边沿:`FlagsChanged` 是**每一个**修饰键的按下/松开都会发的事件
    /// —— 用户动一下 Shift/⌘,系统也会发一条,里面 Control 仍然标着"按着"。
    /// 无脑每次都喂 ⇒ latch 被同一个状态反复喂,「边沿」这个概念就没了。
    fn on_ctrl_flag(&mut self, ctrl_down: bool) {
        if self.ctrl_down != ctrl_down {
            self.ctrl_down = ctrl_down;
            self.latch.on_ctrl_change(ctrl_down);
        }
    }
}

/// 观察器的状态(全局 —— 触发发生在插件的回调线程,观察发生在 tap 回调线程)。
static STATE: OnceLock<Mutex<WatchState>> = OnceLock::new();

fn state() -> &'static Mutex<WatchState> {
    STATE.get_or_init(|| Mutex::new(WatchState::default()))
}

/// **自检模式**:命中了也**不执行**真动作。
///
/// 为什么要有:自检要真的按一次 ⌃S,而 ⌃S 的动作是"回放选中的录制文件"
/// —— 那会在用户屏幕上真的点来点去。自检不能有这种副作用。
static DIAG_MODE: AtomicBool = AtomicBool::new(false);

/// 最近一次「按快捷键会不会把 App 搞崩」的自检结果(给 diag.json 看)。
static DIAG_RESULT: OnceLock<Mutex<Option<serde_json::Value>>> = OnceLock::new();

fn diag_result_slot() -> &'static Mutex<Option<serde_json::Value>> {
    DIAG_RESULT.get_or_init(|| Mutex::new(None))
}

/// 打开/关闭自检模式。
pub fn set_diag_mode(v: bool) {
    DIAG_MODE.store(v, Ordering::SeqCst);
}

/// 现在是不是自检模式。
pub fn diag_mode() -> bool {
    DIAG_MODE.load(Ordering::SeqCst)
}

/// 记下最近一次自检结果。
pub fn set_diag_result(value: serde_json::Value) {
    if let Ok(mut slot) = diag_result_slot().lock() {
        *slot = Some(value);
    }
}

/// 最近一次自检结果。
pub fn diag_result() -> Option<serde_json::Value> {
    diag_result_slot().lock().ok().and_then(|s| s.clone())
}

/// 观察器是否活着。
pub fn is_alive() -> bool {
    state().lock().map(|s| s.alive).unwrap_or(false)
}

/// 起不来的原因(空串 = 没有问题)。
pub fn last_error() -> String {
    state().lock().map(|s| s.error.clone()).unwrap_or_default()
}

/// **试一次触发**:已武装 ⇒ 触发,并把这次许可**消费掉**。
///
/// 登记式的全局热键是在**回调里**才知道命中了哪个键 ⇒ latch 只需要
/// 「能不能触发」这一个答案(命中哪个键由调用方自己知道)。
///
/// 返回 `false` = 还锁着(Control 一直没松开)⇒ **不触发**。
pub fn try_fire() -> bool {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.latch.try_fire_any()
}

/// latch 当前是不是**武装着**(诊断用)。
///
/// 诊断口径:「按了快捷键没反应」有两种完全不同的原因 ——
/// ① 系统没把事件送来 / 修饰键不对 ⇒ latch 是武装的,但压根没匹配上;
/// ② latch 还锁着(Control 一直没松开)⇒ **这是设计如此**,等用户松开 Control。
/// 有了这一栏,一眼就能分清是哪一种。
pub fn latch_armed() -> bool {
    state()
        .lock()
        .map(|s| s.latch.is_armed())
        .unwrap_or(false)
}

/// latch 当前是不是**锁着**(诊断用)。
///
/// 与 `pollHeld` 一起看就是「为什么按了没反应」的答案:
/// `latchBlocked=true` 而 `pollHeld=false` ⇒ **闩锁卡住了**(2026-11-02 事故的形态)。
pub fn latch_blocked() -> bool {
    state()
        .lock()
        .map(|s| s.latch.is_blocked())
        .unwrap_or(false)
}

/// 最近一次轮询读到的**物理** Control 状态(诊断用)。
pub fn poll_held() -> bool {
    state().lock().map(|s| s.poll_held).unwrap_or(false)
}

/// tap 被系统关掉过几次(诊断用;>0 = 观察源出过事)。
pub fn disable_count() -> u64 {
    state().lock().map(|s| s.disable_count).unwrap_or(0)
}

/// 供运行自检读:当前状态。
pub fn diagnostics() -> serde_json::Value {
    serde_json::json!({
        "alive": is_alive(),
        "error": last_error(),
        "latchArmed": latch_armed(),
        "latchBlocked": latch_blocked(),
        "pollHeld": poll_held(),
        "disableCount": disable_count(),
    })
}

/// 原子开关(给上层看"我们期望它在跑")。
static EXPECTED: AtomicBool = AtomicBool::new(false);

/// **要停掉观察线程了**(App 退出时用)。
///
/// 观察线程的 run loop 是**定时唤醒**的(每 `CONTROL_POLL_MS` 一次),
/// 所以要停它得有个标志 —— 光把 `alive` 置 false 只会让诊断字段好看,
/// 线程还在跑。
static STOPPING: AtomicBool = AtomicBool::new(false);

/// 记录"我们期望观察器在跑"(启动时置 true)。
pub fn set_expected(v: bool) {
    EXPECTED.store(v, Ordering::SeqCst);
}

/// 是否期望观察器在跑。
pub fn expected() -> bool {
    EXPECTED.load(Ordering::SeqCst)
}

/// 建 tap:只听 `FlagsChanged`,用它判断 Control 按下/松开。
fn build_watch_tap() -> Result<CGEventTap<'static>, String> {
    CGEventTap::new(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        // **ListenOnly**:只读监听,不改也不吞事件 ⇒ 不需要「辅助功能」权限。
        CGEventTapOptions::ListenOnly,
        // 只听 `FlagsChanged`:每次修饰键按下/松开都会发它 ⇒ Control 的边沿
        // 就是从这里来的。
        vec![CGEventType::FlagsChanged],
        |_proxy, etype, event| match etype {
            CGEventType::FlagsChanged => {
                let ctrl_down = event
                    .get_flags()
                    .contains(CGEventFlags::CGEventFlagControl);
                if let Ok(mut s) = state().lock() {
                    s.on_ctrl_flag(ctrl_down);
                }
                None
            }
            // 系统把 tap 关了(超时/用户输入):退出 run loop,外层重建
            CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                CFRunLoop::get_current().stop();
                None
            }
            _ => None,
        },
    )
    .map_err(|_| "无法创建 Control 边沿只读监听".to_string())
}

/// 启动 Control 边沿观察(独立线程 + 自己的 run loop,和录制那一套一样)。
///
/// 返回 `Ok(true)` = tap 已经建好并且在跑。
pub fn start_control_watch() -> Result<bool, String> {
    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    let handle = thread::Builder::new()
        .name("cnc-hotkey-watch".to_string())
        .spawn(move || {
            loop {
                let tap = match build_watch_tap() {
                    Ok(t) => t,
                    Err(e) => {
                        if let Ok(mut s) = state().lock() {
                            s.alive = false;
                            s.error = e.clone();
                        }
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let rl = CFRunLoop::get_current();
                let source = match tap.mach_port.create_runloop_source(0) {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = tx.send(Err("Control 边沿只读监听启动失败".to_string()));
                        return;
                    }
                };
                rl.add_source(&source, unsafe { kCFRunLoopDefaultMode });
                tap.enable();
                if let Ok(mut s) = state().lock() {
                    s.alive = true;
                    s.error.clear();
                }
                let _ = tx.send(Ok(()));

                // ── 跑 run loop,每 CONTROL_POLL_MS 醒一次 ──
                //
                // ① tap 被系统关掉(超时 / 用户输入)⇒ run loop 被 stop
                //    ⇒ 退出这一段,外面重建它;
                // ② **兜底轮询**:直接问系统「物理上 Control 现在按着没有」——
                //    latch 的解锁不再只靠事件边沿。
                //
                //    为什么必须有这一路:事件边沿会丢(tap 被关掉 / 重建窗口内的
                //    按键 / 安全输入期间一个事件都没有),而解锁原本**只有**那一条路
                //    ⇒ 丢一次 latch 永远锁着 ⇒ 快捷键**永久失灵**
                //    (2026-11-02 实测事故:⌃D 连着命中 14 次之后再按就没反应了,
                //     `diag.json` 里 `tap.alive=true` 但 `latchArmed=false`)。
                loop {
                    let r = CFRunLoop::run_in_mode(
                        unsafe { kCFRunLoopDefaultMode },
                        Duration::from_millis(CONTROL_POLL_MS),
                        false,
                    );
                    if STOPPING.load(Ordering::SeqCst) {
                        break;
                    }
                    if r == CFRunLoopRunResult::Stopped {
                        // tap 被系统关掉了 ⇒ 出去重建它。
                        break;
                    }
                    // 兜底轮询:闩锁锁着、而物理上 Control 已经没按着 ⇒ 解锁。
                    let held = control_key_held_physically();
                    if let Ok(mut s) = state().lock() {
                        s.poll_held = held;
                        s.latch.on_ctrl_poll(held);
                    }
                }

                // run loop 退出 = 系统把 tap 关了(超时/用户输入)⇒ 重建它。
                // 不重建的话,latch 就"用着用着没了"(Control 再也观察不到松开)。
                if let Ok(mut s) = state().lock() {
                    s.alive = false;
                    s.disable_count += 1;
                    // 重建的 tap 会**漏掉**中间发生的事件 —— 可能正好包括
                    // Control 的那一下"松开"。带着旧状态继续跑 ⇒ 边沿检测的
                    // 基线不准(把"还按着"记成"没按着")⇒ 后面那一下真正的
                    // "松开"会被当成"没变化"丢掉 ⇒ latch 卡在"锁着"
                    // ⇒ 快捷键**彻底失灵**,用户怎么按都没反应。
                    // 所以重建时基线按**物理状态**校正。
                    s.ctrl_down = control_key_held_physically();
                    // ⚠️ **不要**把 latch 重置成 `Latch::new()` ——
                    // 那会在用户**还按着** Control 的时候把闩锁解锁
                    // ⇒「按住 Ctrl 连按不连发」的保护被弄丢。
                    // 解锁交给上面的兜底轮询:它在「闩锁锁着、而物理上
                    // Control 没按着」时才解锁(最多晚一个轮询周期)。
                }
                thread::sleep(Duration::from_millis(300));
            }
        })
        .map_err(|e| format!("启动 Control 边沿监听线程失败: {}", e))?;

    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => {
            // 线程要一直活着(它跑着 run loop);丢弃 JoinHandle = 脱离等待。
            drop(handle);
            Ok(true)
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err("Control 边沿监听启动超时".to_string()),
    }
}

/// 停止观察(退出 App 时用)。
pub fn stop() {
    STOPPING.store(true, Ordering::SeqCst);
    if let Ok(mut s) = state().lock() {
        s.alive = false;
    }
}

/// 自检:「按一次快捷键会不会把 App 搞崩」。
///
/// 2026-10-23 真机事故的复现脚本。分两步:
/// ① 从**非主线程**读一次当前输入源 —— 这正是当时崩掉的那一步
///    (Carbon TIS 在非主线程上调 → AppKit `dispatch_assert_queue` → SIGTRAP,
///     整个 App 当场消失);
/// ② 在**非主线程**记一次命中 —— 回调线程走的就是这条路。
///
/// ⚠️ **这个自检不发任何系统级键盘/鼠标事件。**
///
/// 上一版自检往系统里 post 了一个**真的快捷键组合**(当时是 ⌃⇧A,**现已改成 ⌃S**),结果:
/// 它被用户的前台 App 和 App 自己的界面一起接住 → 触发「默认执行」→
/// 回放录制文件 → 合成点击点回自己的「默认执行」按钮 → **无限自激循环** →
/// 疯狂敲键盘 → 整台机器卡死(用户被迫强制关机,2026-10-23 T0 事故)。
///
/// 自检必须**零副作用**:只在自己进程内走一遍那条会崩的代码路径。
///
/// 结果写进 diag.json 的 `shortcuts.hotkeyTriggerCheck`。
pub fn diagnose_hotkey_trigger() -> Result<serde_json::Value, String> {
    // ① 非主线程读输入源 —— 崩溃那一步的原样复现。
    //    修好之后这里应该**正常返回**(编排到主线程去读),不再把进程带走。
    let probe = thread::spawn(|| crate::commands::native::current_input_source_info())
        .join()
        .map_err(|_| "读输入源的那个线程死了(旧版就是这个症状:整个 App 崩)".to_string())?;
    // ② 非主线程记一次命中 —— 回调线程走的正是这条路。
    //    (同上:**只在自己进程内走一遍**,不发任何系统事件。)
    let hit = thread::spawn(|| {
        crate::commands::shortcuts::record_shortcut_hit_detail(
            "⌃S",
            "自检:非主线程记命中",
            None,
        );
    })
    .join()
    .map_err(|_| "记命中那个线程死了(旧版就是这个症状:整个 App 崩)".to_string());
    // 等主线程把输入源那一栏回填完
    thread::sleep(Duration::from_millis(300));
    let hits = crate::commands::shortcuts::shortcut_hits();
    Ok(serde_json::json!({
        "probeThreadRead": probe.is_ok(),
        "probeError": probe.as_ref().err().cloned(),
        "hitRecorded": hit.is_ok(),
        "lastHit": hits.last().cloned(),
        "tapAlive": is_alive(),
        "sideEffects": "无:不发任何系统级键盘/鼠标事件,只在自己进程内走一遍会崩的代码路径",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **重复喂「Control 还按着」不会把 latch 从锁着解开**。
    ///
    /// 这盯的是边沿检测真正防住的那条:`FlagsChanged` 是**每个**修饰键
    /// 的按下/松开都会发的事件 ⇒ 用户动一下 Shift,系统也会发一条
    /// 「Control 还按着」。这些重复上报**不能**被当成 Control 松开。
    #[test]
    fn 重复喂按下不解锁latch() {
        let mut s = WatchState::default();
        s.on_ctrl_flag(true); // Control 按下(第一次)
        assert!(s.latch.try_fire_any(), "第一次应该能触发");
        assert!(!s.latch.is_armed(), "触发过就不该还武装着");
        // Control 还按着,但 FlagsChanged 又来了几次(别的修饰键动了)
        s.on_ctrl_flag(true);
        s.on_ctrl_flag(true);
        assert!(
            !s.latch.try_fire_any(),
            "Control 没松开就不许再触发(重复上报不能改变这件事)"
        );
    }

    /// **Control 松开 ⇒ latch 重新武装** —— 用户 2026-10-23 的原话:
    /// 「触发之后 Ctrl+D 整个按键就不再会继续影响它了,
    /// 除非下一次重新按住 Ctrl,再点击相应的字母」。
    #[test]
    fn control松开就重新武装() {
        let mut s = WatchState::default();
        s.on_ctrl_flag(true); // Control 按下
        // 触发一次 ⇒ 消费掉许可
        assert!(s.latch.try_fire_any());
        assert!(!s.latch.is_armed(), "触发过就不该还武装着");
        // Control 还按着 ⇒ 还是不武装
        s.on_ctrl_flag(true);
        assert!(!s.latch.try_fire_any(), "Control 没松开就不许再触发");
        // Control 松开 ⇒ 重新武装
        s.on_ctrl_flag(false);
        assert!(s.latch.is_armed());
        assert!(s.latch.try_fire_any(), "重新按住 Control 之后应该能再触发");
    }

    /// **观察器这一层**:边沿丢了之后,兜底轮询要把闩锁解锁。
    ///
    /// 这是 2026-11-02 实测事故的那条路径:
    /// 「松开」的边沿没到(被丢掉了)⇒ 兜底轮询(物理上 Control 没按着)
    /// ⇒ 闩锁解锁 ⇒ 快捷键恢复。
    #[test]
    fn 观察器边沿丢了靠轮询解锁() {
        let mut s = WatchState::default();
        s.on_ctrl_flag(true); // Control 按下(边沿到了)
        assert!(s.latch.try_fire_any(), "第一次放行");
        assert!(!s.latch.is_armed());
        // ⚠️ 这一下「Control 松开」的**边沿丢了** —— 什么边沿都没来。
        // 兜底轮询:物理上 Control 已经没按着。
        assert!(s.latch.on_ctrl_poll(false), "兜底轮询应该把闩锁解锁");
        assert!(s.latch.is_armed(), "解锁之后必须重新武装");
        assert!(s.latch.try_fire_any(), "再按一次必须还能触发");
    }

    /// 观察器这一层:物理上 Control 还按着时,轮询**不能**解锁。
    ///
    /// 这条守住「按住 Ctrl 连按不连发」的保护 —— 兜底不能把它弄丢。
    #[test]
    fn 观察器层轮询不会误解锁() {
        let mut s = WatchState::default();
        s.on_ctrl_flag(true);
        assert!(s.latch.try_fire_any());
        assert!(!s.latch.on_ctrl_poll(true), "还按着就不该解锁");
        assert!(!s.latch.is_armed(), "还按着就必须继续锁着");
        assert!(!s.latch.try_fire_any(), "还按着就不许再触发");
    }
}
