//! macOS 录制:CGEventTap 监听左键点击。
//!
//! 忠实移植 Electron 版的 `mac-coregraphics/src/main.mm`:
//!   - `kCGSessionEventTap` + `kCGHeadInsertEventTap` + `kCGEventTapOptionDefault`
//!   - 只监听 `kCGEventLeftMouseDown`
//!   - 排除自身窗口矩形(不然"点开始录制"这个动作自己也会被录进去)
//!   - 每次点击记 `{x, y, timestamp}`,timestamp 是**距录制开始的秒数**
//!   - tap 建不起来 / 被系统禁用 → tapFailed
//!
//! ## 与 C++ 版的一处有意差异
//!
//! C++ 版 `startRecording` 立刻返回 `true`,tap 到底建没建起来要靠轮询 `tapFailed`
//! 才知道 —— 界面于是显示"录制已开始",但其实一个点击都录不到(**静默失败**)。
//!
//! 这里改成**同步等 tap 建好再返回**:建不起来就直接报错,让界面显示真实原因
//! (最常见的是系统没给「辅助功能」权限)。
//!
//! ## 为什么不用 `.node` 插件
//!
//! Tauri 没有 Node,也就没有 N-API;这块能力整个用 Rust 重写,
//! 不再需要 asarUnpack(见 ADR-0003)。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use core_foundation::runloop::CFRunLoop;
use core_foundation_sys::runloop::kCFRunLoopDefaultMode;
use core_graphics::event::{
    CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
};

/// 一次点击。
#[derive(Clone, Copy, Debug)]
pub struct ClickEvent {
    /// 屏幕全局坐标 x
    pub x: f64,
    /// 屏幕全局坐标 y
    pub y: f64,
    /// 距录制开始的秒数
    pub timestamp: f64,
}

struct Recorder {
    clicks: Mutex<Vec<ClickEvent>>,
    recording: AtomicBool,
    tap_failed: AtomicBool,
    /// 自身窗口矩形 `[left, top, right, bottom]`(屏幕全局坐标,
    /// **逻辑点**、左上角为原点),落在这个范围里的点击不记。
    ///
    /// **这个矩形必须始终是最新的**,不能只在开始录制时拍一张快照:
    /// ① Tauri 的窗口是**贴合内容**的 —— 录制列表一出现,内容变高,
    ///    窗口就**向上长**(Cocoa 的 setContentSize 固定的是左下角),
    ///    顶边跟着往上跑,「结束」按钮于是跑出了开始时那张快照;
    /// ② 窗口还能被用户拖走。
    /// 结果就是:点自己界面上的按钮(尤其「结束」)被当成一次外部点击记下来。
    ///
    /// 现在由 App 层在窗口**每次移动/变高**时刷新(见 lib.rs 的 on_window_event),
    /// 点击判定用的永远是当前这一张。
    exclude: Mutex<Option<[f64; 4]>>,
    /// 本 App 现在是不是**前台**(窗口有焦点)。
    ///
    /// 排除判定要用它 —— 见 `should_exclude`。
    window_active: AtomicBool,
    /// 最近一次成为前台的时刻(用来兜住「点击与置前台」的先后竞态)。
    focus_at: Mutex<Option<Instant>>,
    /// 因为「落在这个窗口上」被丢掉的点击次数(诊断用:让「为什么少」看得见)。
    excluded_clicks: AtomicUsize,
    /// 鼠标左键**此刻是不是按着**。
    ///
    /// 用来分辨「这次变前台是被鼠标点击引起的」还是「cmd-tab / 点 Dock 引起的」:
    /// 只有前者才可能是一次「点本窗口把 App 拉起来」的点击。
    mouse_down: AtomicBool,
    start: Mutex<Option<Instant>>,
    /// 最近一次「点自己界面上的按钮会不会被记成一次点击」自检的结果
    diag_result: Mutex<Option<serde_json::Value>>,
    /// 录制线程的 run loop —— 停止录制时从别的线程叫醒它
    run_loop: Mutex<Option<CFRunLoop>>,
}

impl Recorder {
    fn new() -> Self {
        Self {
            clicks: Mutex::new(Vec::new()),
            recording: AtomicBool::new(false),
            tap_failed: AtomicBool::new(false),
            exclude: Mutex::new(None),
            window_active: AtomicBool::new(true),
            focus_at: Mutex::new(None),
            excluded_clicks: AtomicUsize::new(0),
            mouse_down: AtomicBool::new(false),
            start: Mutex::new(None),
            diag_result: Mutex::new(None),
            run_loop: Mutex::new(None),
        }
    }
}

fn recorder() -> &'static Arc<Recorder> {
    static REC: OnceLock<Arc<Recorder>> = OnceLock::new();
    REC.get_or_init(|| Arc::new(Recorder::new()))
}

/// 点是否落在排除矩形内。
///
/// 边界按**闭区间**算(和 Electron 版 `CGRectContainsPoint` 一致):
/// 正好点在窗口边上也算「在窗口里」,不记。
pub fn in_exclude(rect: &Option<[f64; 4]>, x: f64, y: f64) -> bool {
    // 判定只有一份 —— 见 `commands::native::in_exclude`。
    crate::commands::native::in_exclude(rect, x, y)
}

/// 「刚刚成为前台」还能算「点在自己身上」的宽限时间(毫秒)。
///
/// 为什么要这个宽限:用户点**自己窗口**上的按钮时,系统是**先**把点击交给
/// 事件 tap、**后**才把本 App 置为前台的。判定那一刻 `active` 可能还是
/// `false` ⇒ 不加宽限的话,「结束」按钮那一下会被当成外部点击录进去。
pub const FOCUS_GRACE_MS: f64 = 500.0;

/// 排除判定(**纯函数**,两仓同口径;C++ 侧同名同语义)。
///
/// - `in_rect` —— 点落在自己窗口的矩形内;
/// - `active` —— 自己现在是**前台** App;
/// - `focus_age_ms` —— 距上次成为前台过了多久(毫秒)。
///
/// **只在自己是前台时,落在自己窗口上的点击才算「点自己身上」。**
///
/// 为什么必须有 `active` 这一条(2026-10-26 用户判定:「录制功能为什么点击
/// 多次只能录上两个」):光按几何位置排除是**错的** —— 自己的窗口可能压在
/// 别的 App 上,用户在那个 App 里点到的坐标**恰好落在我们窗口的矩形内**,
/// 却**不是**点在我们的界面上。纯几何判定会把这些点击统统丢掉
/// (实测窗口摆在屏幕右侧 x=700..1220,在浏览器里点页面时大量点击被丢,
///  最后只剩零星几条 —— **「2」不是上限,是落点位置**)。
///
/// `focus_age_ms` 的宽限期:点自己窗口的按钮时,「置前台」发生在点击**之后**,
/// 判定那一刻 `active` 还没翻过来 ⇒ 宽限期内仍然算「点自己身上」。
pub fn should_exclude(in_rect: bool, active: bool, focus_age_ms: f64) -> bool {
    if !in_rect {
        return false;
    }
    if active {
        return true;
    }
    focus_age_ms <= FOCUS_GRACE_MS
}

/// 记下「本 App 现在是不是前台」。
///
/// 由 App 层在窗口 focus / blur 时调用(见 `lib.rs` 的窗口事件)。
pub fn set_window_active(active: bool) {
    recorder().set_window_active(active);
}

/// 「点本窗口把 App 拉到前台」的那一下点击,要不要撤掉(**纯函数**,两仓同口径)。
///
/// - `mouse_down`   —— 鼠标左键此刻**按着**吗;
/// - `recording`    —— 此刻正在录制吗;
/// - `last_in_rect` —— 最近一次录到的点击落在我们窗口矩形内吗;
/// - `last_age_ms`  —— 最近一次录到的点击是**多久之前**发生的(毫秒)。
///
/// 四个条件**缺一不可**,各自挡掉一种误撤:
///
/// - `mouse_down`   —— cmd-tab 也会让本 App 变前台,但那**不带鼠标**;
///   这种情况下最近一次点击是**别的 App** 的,撤了就是白撤。
/// - `recording`    —— 没在录制时不要动已有的记录(停止录制后记录还在,给「单条删除」用)。
/// - `last_in_rect` —— 要撤的必须是**我们窗口上**的那一下。
/// - `last_age_ms`  —— 而且必须**刚刚发生**:激活我们的那一下就在几毫秒之前;
///   更早的点击是别的 App 的,不能撤。
pub fn should_drop_activation_click(
    mouse_down: bool,
    recording: bool,
    last_in_rect: bool,
    last_age_ms: f64,
) -> bool {
    mouse_down && recording && last_in_rect && last_age_ms <= ACTIVATION_WINDOW_MS
}

/// 「激活我们的那一下」的时间窗(毫秒)。
///
/// 激活发生在鼠标按下后的几毫秒内 ⇒ 300ms 足够宽;
/// 又足够窄,不会把更早的点击误当成「激活我们的那一下」。
pub const ACTIVATION_WINDOW_MS: f64 = 300.0;

impl Recorder {
    /// 记下「本 App 现在是不是前台」。
    ///
    /// 「从后台变前台」这一刻要判断一下:刚才那一下点击是不是
    /// 「点本窗口把 App 拉起来」—— 那一一下**不算**外部点击,得撤掉。
    fn set_window_active(&self, active: bool) {
        if active {
            let was_active = self.window_active.swap(true, Ordering::SeqCst);
            *self.focus_at.lock().unwrap() = Some(Instant::now());
            if !was_active {
                self.drop_activation_click();
            }
        } else {
            self.window_active.store(false, Ordering::SeqCst);
        }
    }

    /// 本 App 从后台变前台时,撤掉「点本窗口把 App 拉起来」的那一下点击。
    ///
    /// **为什么要有这一步**(2026-10-26 用户判定):用户点「结束」按钮时,
    /// 本 App 还**在后台**(他刚在浏览器里点完)。点击事件**先**到事件监听、
    /// **后**才把本 App 置为前台 ⇒ 判定那一刻「我们是不是前台」还是 `false`
    /// ⇒ 那一下被当成外部点击记了进去 ⇒ **点结束也会被计入次数**。
    ///
    /// 撤掉它之后,用户在别的 App 里点的那些(哪怕坐标恰好落在我们窗口矩形内)
    /// 仍然照记 —— 那个场景是「我们一直是后台」,没有「变前台」这回事。
    fn drop_activation_click(&self) {
        let rect = {
            let guard = self.exclude.lock().unwrap();
            *guard
        };
        let mut clicks = self.clicks.lock().unwrap();
        let Some(last) = clicks.last() else { return };
        let last_in_rect = in_exclude(&rect, last.x, last.y);
        // 那一次点击是多久之前发生的?(timestamp 是「距录制开始的秒数」)
        let last_age_ms = match *self.start.lock().unwrap() {
            Some(started) => (started.elapsed().as_secs_f64() - last.timestamp) * 1000.0,
            None => f64::INFINITY,
        };
        if !should_drop_activation_click(
            self.mouse_down.load(Ordering::SeqCst),
            self.recording.load(Ordering::SeqCst),
            last_in_rect,
            last_age_ms,
        ) {
            return;
        }
        clicks.pop();
        // 撤掉的这一次也算「被排除」—— 界面上那行「已忽略 N 次」要把它算进去。
        self.excluded_clicks.fetch_add(1, Ordering::SeqCst);
    }
}

/// 本 App 现在是不是前台。
pub fn window_active() -> bool {
    recorder().window_active.load(Ordering::SeqCst)
}

/// 距上次成为前台过了多久(毫秒);从来没在前台过 = 无穷大。
fn focus_age_ms() -> f64 {
    recorder()
        .focus_at
        .lock()
        .unwrap()
        .map(|t| t.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(f64::INFINITY)
}

/// 因「落在这个窗口上」被丢掉的点击次数(诊断用)。
///
/// 让「为什么少」**看得见**:界面上会显示这个数,用户能自己核对
/// 「我点的那些到底有多少被当成点自己身上丢掉了」。
pub fn excluded_click_count() -> u64 {
    recorder().excluded_clicks.load(Ordering::SeqCst) as u64
}

/// 由窗口的**物理**位置/尺寸算出排除矩形,换算成**逻辑点**、左上角为原点。
///
/// 为什么必须换算:CGEvent 报的位置是**逻辑点**、左上角为原点;
/// 而 Tauri 报的窗口位置/尺寸是**物理像素**。不除以缩放系数的话,
/// Retina 屏(缩放 2)上矩形会大一倍 —— 半个屏幕的点击都会被当成"点在自己身上"。
///
/// `scale <= 0` 视为 1(缩放系数拿不到时不要把矩形算成空)。
pub fn rect_from_physical(x: f64, y: f64, width: f64, height: f64, scale: f64) -> [f64; 4] {
    let s = if scale > 0.0 { scale } else { 1.0 };
    let left = x / s;
    let top = y / s;
    [left, top, left + width / s, top + height / s]
}

/// 设置排除矩形(自身窗口的屏幕坐标范围)。
///
/// 由 App 层在窗口移动/变高时调用,保证矩形始终是当前的。
pub fn set_exclude_rect(rect: Option<[f64; 4]>) {
    *recorder().exclude.lock().unwrap() = rect;
}

/// 当前的排除矩形(诊断用:界面上看不出来,只能从这里查)。
pub fn exclude_rect() -> Option<[f64; 4]> {
    *recorder().exclude.lock().unwrap()
}

/// 从列表里删掉第 index 条(越界就什么都不做,返回有没有删掉)。
///
/// 单条删除:界面上每一条点击旁边有个「×」,点它只删这一条。
pub fn remove_at(clicks: &mut Vec<ClickEvent>, index: usize) -> bool {
    if index >= clicks.len() {
        return false;
    }
    clicks.remove(index);
    true
}

/// 删掉已录到的第 index 次点击。
pub fn remove_click(index: usize) -> bool {
    let mut clicks = recorder().clicks.lock().unwrap();
    remove_at(&mut clicks, index)
}

/// 开始录制。
///
/// 排除矩形(自身窗口的范围)**不在这里传**:它由 App 层用原生窗口位置算好,
/// 并在窗口每次移动/变高时刷新(见 `set_exclude_rect` 与 lib.rs 的窗口事件)。
/// 在这里拍快照的话,窗口一动快照就过期了 —— 见 `Recorder::exclude` 的说明。
pub fn start_recording() -> Result<bool, String> {
    let rec = recorder().clone();
    if rec.recording.load(Ordering::SeqCst) {
        return Err("已经在录制中".to_string());
    }

    rec.clicks.lock().unwrap().clear();
    rec.excluded_clicks.store(0, Ordering::SeqCst);
    *rec.start.lock().unwrap() = Some(Instant::now());
    rec.tap_failed.store(false, Ordering::SeqCst);

    // tap 必须挂在一个 run loop 上,所以录制跑在**独立线程**里(与 C++ 版一致)。
    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    let thread_rec = rec.clone();

    let handle = thread::Builder::new()
        .name("cnc-recorder".to_string())
        .spawn(move || {
            let tap = CGEventTap::new(
                CGEventTapLocation::Session,
                CGEventTapPlacement::HeadInsertEventTap,
                // **ListenOnly**:只读监听,不改也不吞事件。
                // 这一档**不需要「辅助功能」权限**(会话级只读鼠标事件监听是例外),
                // 所以"开始录制"不用先授权就能用 —— 比 Electron 版少一道坎。
                // (要发合成点击/按键的「模拟输入」仍然需要辅助功能权限。)
                CGEventTapOptions::ListenOnly,
                // 监听**按下**和**抬起** —— 按下用来记点击,抬起用来知道
                // 「鼠标此刻是不是按着」(见 `should_drop_activation_click`:
                // 只有被鼠标点击引起的变前台,才可能是「点本窗口把我们拉起来」)。
                vec![CGEventType::LeftMouseDown, CGEventType::LeftMouseUp],
                {
                    let rec = thread_rec.clone();
                    move |_proxy, etype, event| {
                        match etype {
                            CGEventType::LeftMouseUp => {
                                rec.mouse_down.store(false, Ordering::SeqCst);
                            }
                            CGEventType::LeftMouseDown => {
                                rec.mouse_down.store(true, Ordering::SeqCst);
                                let loc = event.location();
                                // 落在自己窗口的矩形内?
                                let in_rect = {
                                    let guard = rec.exclude.lock().unwrap();
                                    in_exclude(&guard, loc.x, loc.y)
                                };
                                // **只在自己是前台时**才算「点自己身上」——
                                // 否则会把「点在别的 App 上、坐标恰好落在我们窗口
                                // 矩形内」的点击误丢(见 `should_exclude`)。
                                let excluded = should_exclude(
                                    in_rect,
                                    rec.window_active.load(Ordering::SeqCst),
                                    focus_age_ms(),
                                );
                                if excluded {
                                    rec.excluded_clicks.fetch_add(1, Ordering::SeqCst);
                                } else {
                                    let elapsed = rec
                                        .start
                                        .lock()
                                        .unwrap()
                                        .map(|s| s.elapsed().as_secs_f64())
                                        .unwrap_or(0.0);
                                    rec.clicks.lock().unwrap().push(ClickEvent {
                                        x: loc.x,
                                        y: loc.y,
                                        timestamp: elapsed,
                                    });
                                }
                            }
                            // 系统把 tap 关了(超时 / 用户输入):后续事件收不到了,
                            // 必须把"失败"记下来,否则界面会一直以为还在录。
                            CGEventType::TapDisabledByTimeout
                            | CGEventType::TapDisabledByUserInput => {
                                rec.recording.store(false, Ordering::SeqCst);
                                rec.tap_failed.store(true, Ordering::SeqCst);
                                CFRunLoop::get_current().stop();
                            }
                            _ => {}
                        }
                        // 返回 None = 原样放行(既不吞事件也不改事件)
                        None
                    }
                },
            );

            let tap = match tap {
                Ok(t) => t,
                Err(_) => {
                    thread_rec.recording.store(false, Ordering::SeqCst);
                    thread_rec.tap_failed.store(true, Ordering::SeqCst);
                    let _ = tx.send(Err(
                        "无法创建事件监听(通常是系统没给「辅助功能」权限:\
                         系统设置 → 隐私与安全性 → 辅助功能 → 勾上本应用)"
                            .to_string(),
                    ));
                    return;
                }
            };

            let rl = CFRunLoop::get_current();
            let source = match tap.mach_port.create_runloop_source(0) {
                Ok(s) => s,
                Err(_) => {
                    thread_rec.recording.store(false, Ordering::SeqCst);
                    thread_rec.tap_failed.store(true, Ordering::SeqCst);
                    let _ = tx.send(Err("事件监听启动失败".to_string()));
                    return;
                }
            };
            rl.add_source(&source, unsafe { kCFRunLoopDefaultMode });
            *thread_rec.run_loop.lock().unwrap() = Some(rl.clone());
            tap.enable();

            // tap 起来了 → 告诉调用方"可以开始录了"
            let _ = tx.send(Ok(()));
            CFRunLoop::run_current();

            // run loop 退出 = 录制结束
            thread_rec.recording.store(false, Ordering::SeqCst);
            thread_rec.run_loop.lock().unwrap().take();
        })
        .map_err(|e| format!("启动录制线程失败: {}", e))?;

    // 等 tap 建好再返回 —— 建不起来就报错,不要"假装开始录制"
    let outcome = match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(r) => r,
        Err(_) => Err("事件监听启动超时".to_string()),
    };

    match outcome {
        Ok(()) => {
            rec.recording.store(true, Ordering::SeqCst);
            // 线程要一直活着(它跑着 run loop)。
            // Rust 里**丢弃 JoinHandle 就是脱离等待**,线程继续在后台跑,不会 join。
            drop(handle);
            Ok(true)
        }
        Err(e) => {
            let _ = handle.join();
            Err(e)
        }
    }
}

/// 停止录制。
pub fn stop_recording() -> bool {
    let rec = recorder();
    // 没在录就别等 run loop(否则会白等 1 秒)
    if !rec.recording.swap(false, Ordering::SeqCst) {
        return true;
    }

    // run loop 是录制线程起来之后才登记的;
    // 万一 stop 比 start 先到(界面连点),这里等一小会儿再放弃。
    for _ in 0..100 {
        let rl = rec.run_loop.lock().unwrap().take();
        match rl {
            Some(rl) => {
                rl.stop();
                break;
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    }
    true
}

/// 已录到的点击。
pub fn get_recording_clicks() -> Vec<ClickEvent> {
    recorder().clicks.lock().unwrap().clone()
}

/// 清空已录到的点击。
pub fn clear_recording_clicks() -> bool {
    recorder().clicks.lock().unwrap().clear();
    true
}

/// 是否正在录制。
pub fn is_recording() -> bool {
    recorder().recording.load(Ordering::SeqCst)
}

/// 事件监听有没有失败(权限不足 / 被系统禁用)。
pub fn tap_failed() -> bool {
    recorder().tap_failed.load(Ordering::SeqCst)
}

/// 往指定位置发一个**合成**的左键点击(自检用)。
///
/// 返回有没有真的发出去 —— 发不出去(系统没给「辅助功能」权限)时,
/// 这次自检**测不了**(别把它当成"通过")。
pub fn post_synthetic_click(x: f64, y: f64) -> bool {
    use core_graphics::event::{CGEvent, CGMouseButton, CGEventType};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;

    let source = match CGEventSource::new(CGEventSourceStateID::HIDSystemState) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let point = CGPoint::new(x, y);
    let down = match CGEvent::new_mouse_event(
        source.clone(),
        CGEventType::LeftMouseDown,
        point,
        CGMouseButton::Left,
    ) {
        Ok(e) => e,
        Err(_) => return false,
    };
    let up = match CGEvent::new_mouse_event(
        source,
        CGEventType::LeftMouseUp,
        point,
        CGMouseButton::Left,
    ) {
        Ok(e) => e,
        Err(_) => return false,
    };
    down.post(CGEventTapLocation::HID);
    up.post(CGEventTapLocation::HID);
    true
}

/// 自检专用:把前台状态**摆成**某个样子。
///
/// 自检要问「假如我们不是前台会怎样」,所以得能把状态摆过去。
/// 只给 `diagnose_exclusion` 用 —— 正常流程里的前台状态只由窗口事件改。
fn force_window_active(active: bool) {
    let rec = recorder();
    if active {
        *rec.focus_at.lock().unwrap() = Some(Instant::now());
    } else {
        // 「从来没在前台过」⇒ 宽限期不适用
        *rec.focus_at.lock().unwrap() = None;
    }
    rec.window_active.store(active, Ordering::SeqCst);
}

/// 前台状态的一份**快照**。
///
/// 自检会摆弄前台状态(要问「假如我们不是前台会怎样」),跑完**必须还原** ——
/// 否则自检一跑,这个 App 就以为自己**不是前台**、而且**从来没在前台过**:
/// 后面录制时,点自己界面上的「结束」按钮**不会**被排除 ⇒ 被记成一次外部点击。
#[derive(Clone, Copy)]
struct FrontmostSnapshot {
    active: bool,
    focus_at: Option<Instant>,
}

impl FrontmostSnapshot {
    /// 取当前状态。
    fn take() -> Self {
        let rec = recorder();
        Self {
            active: rec.window_active.load(Ordering::SeqCst),
            focus_at: *rec.focus_at.lock().unwrap(),
        }
    }

    /// 还原成取快照时的样子。
    fn restore(self) {
        let rec = recorder();
        *rec.focus_at.lock().unwrap() = self.focus_at;
        rec.window_active.store(self.active, Ordering::SeqCst);
    }
}

/// 自检期间的**前台状态守卫** —— 离开作用域时**自动还原**。
///
/// 用 RAII(而不是在函数末尾手动还原)是因为:自检函数里一旦多一条提前 `return`,
/// 手写的那句还原就会被跳过 ⇒ 前台状态被留在假的上面。守卫不存在这种可能。
struct FrontmostGuard {
    snapshot: FrontmostSnapshot,
}

impl FrontmostGuard {
    fn take() -> Self {
        Self {
            snapshot: FrontmostSnapshot::take(),
        }
    }
}

impl Drop for FrontmostGuard {
    fn drop(&mut self) {
        self.snapshot.restore();
    }
}

/// 自检:「点自己界面上的按钮,会不会被记成一次点击」。
///
/// 做的是一组**对照**,同一个位置、同一个合成点击,只换**排除矩形**和**前台状态**:
/// ① 把排除矩形**关掉** → 这个点击**应该**被记下来
///    (证明事件监听确实收到了合成点击;没收到 = 这次测不了,不是"通过");
/// ② 排除矩形 = 当前窗口,**并且我们假装是前台** → 这个点击**不应该**被记下来;
/// ③ 排除矩形 = 同一个窗口,但**我们不是前台**(点在别的 App 上)→ 这个点击
///    **应该**被记下来 —— **这条就是 2026-10-26「点多次只录上两个」的判据**。
///
/// 返回:
/// - `control`    = ①记下来的条数(正常 1;0 = 合成点击没被监听到,测不了)
/// - `excluded`   = ②记下来的条数(正常 0)
/// - `background` = ③记下来的条数(正常 1)
/// - `posted`     = 合成点击有没有真的发出去(需要「辅助功能」权限)
/// - `conclusive` = 这次自检**有没有结论**(control > 0 才有)
pub fn diagnose_exclusion(rect: Option<[f64; 4]>, point: (f64, f64)) -> serde_json::Value {
    let rec = recorder();

        // 守卫:离开本函数时**自动还原**前台状态。
    // 不还原的话:自检一跑,这个 App 就以为自己**不是前台**、而且**从来没在前台过**
    // ⇒ 后面录制时点「结束」按钮**不会**被排除 ⇒ 被记成一次外部点击。
    let _guard = FrontmostGuard::take();

    // ① 对照组:不排除 —— 合成点击应该被记下来
    set_exclude_rect(None);
    let _ = start_recording();
    thread::sleep(Duration::from_millis(120));
    let posted1 = post_synthetic_click(point.0, point.1);
    thread::sleep(Duration::from_millis(250));
    let control = rec.clicks.lock().unwrap().len();
    stop_recording();
    rec.clicks.lock().unwrap().clear();

    // ② 实验组:排除矩形 = 当前窗口,**并且我们是前台**(点自己界面上的按钮)
    set_exclude_rect(rect);
    force_window_active(true);
    let _ = start_recording();
    thread::sleep(Duration::from_millis(120));
    let posted2 = post_synthetic_click(point.0, point.1);
    thread::sleep(Duration::from_millis(250));
    let excluded = rec.clicks.lock().unwrap().len();
    stop_recording();
    rec.clicks.lock().unwrap().clear();
    set_exclude_rect(rect);

    // ③ 对照组:同一个窗口范围,但**我们不是前台**(点在别的 App 上)
    //    → **应该**被记下来。这一条直接验「点多次只录上两个」是否修好了。
    force_window_active(false);
    let _ = start_recording();
    thread::sleep(Duration::from_millis(120));
    let posted3 = post_synthetic_click(point.0, point.1);
    thread::sleep(Duration::from_millis(250));
    let background = rec.clicks.lock().unwrap().len();
    stop_recording();
    rec.clicks.lock().unwrap().clear();

    // (前台状态由上面的守卫在**离开函数时**自动还原)

    serde_json::json!({
        "control": control,
        "excluded": excluded,
        "background": background,
        "posted": posted1 && posted2 && posted3,
        "conclusive": control > 0,
        "rect": rect,
        "point": [point.0, point.1],
    })
}

/// 最近一次自检的结果(写进 diag.json,好让「界面上看不出来」的事有据可查)。
pub fn set_diag_result(value: serde_json::Value) {
    *recorder().diag_result.lock().unwrap() = Some(value);
}

/// 最近一次自检的结果。
pub fn diag_result() -> Option<serde_json::Value> {
    recorder().diag_result.lock().unwrap().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(x: f64, y: f64) -> ClickEvent {
        ClickEvent {
            x,
            y,
            timestamp: 0.0,
        }
    }

    #[test]
    fn 物理像素要换算成逻辑点() {
        // 缩放 1:原样
        assert_eq!(rect_from_physical(10.0, 20.0, 300.0, 400.0, 1.0), [10.0, 20.0, 310.0, 420.0]);
        // 缩放 2(Retina):物理像素是一倍,逻辑点不变
        assert_eq!(rect_from_physical(20.0, 40.0, 600.0, 800.0, 2.0), [10.0, 20.0, 310.0, 420.0]);
        // 缩放系数拿不到(0 或负数)时按 1 算,不能算成空矩形
        assert_eq!(rect_from_physical(10.0, 20.0, 300.0, 400.0, 0.0), [10.0, 20.0, 310.0, 420.0]);
    }

    #[test]
    fn 窗口范围内的点击要被排除() {
        let rect = Some([100.0, 200.0, 300.0, 400.0]);
        // 窗口里面
        assert!(in_exclude(&rect, 150.0, 250.0));
        // 正好在边上(闭区间,和 Electron 的 CGRectContainsPoint 一致)
        assert!(in_exclude(&rect, 100.0, 200.0));
        assert!(in_exclude(&rect, 300.0, 400.0));
        // 窗口外面
        assert!(!in_exclude(&rect, 99.0, 250.0));
        assert!(!in_exclude(&rect, 150.0, 401.0));
        // 没有矩形(拿不到窗口位置)时一律不排除
        assert!(!in_exclude(&None, 150.0, 250.0));
    }

    #[test]
    fn 只有自己是前台时才算点在自己身上() {
        // 落在窗口矩形内 + 自己是前台 ⇒ 排除(点自己界面上的按钮)
        assert!(should_exclude(true, true, 0.0));
        // 落在窗口矩形内 + **自己不是前台** ⇒ **不排除**
        // (点在别的 App 上、坐标恰好落在我们窗口矩形内 —— 那种点击必须录下来,
        //  纯几何判定会把它误丢,这就是「点多次只录上两个」的根因)
        assert!(!should_exclude(true, false, 10_000.0));
        // 刚成为前台(点自己窗口的按钮时,置前台发生在点击之后)⇒ 仍然排除
        assert!(should_exclude(true, false, 100.0));
        // 宽限期一过就不再算「点自己身上」
        assert!(!should_exclude(true, false, FOCUS_GRACE_MS + 1.0));
        // 不在矩形内 ⇒ 一律不排除(不管前台不前台)
        assert!(!should_exclude(false, true, 0.0));
        assert!(!should_exclude(false, false, 0.0));
    }

    #[test]
    fn 自检不许把前台状态留在假的上() {
        // 先摆成一个明确的状态
        force_window_active(true);
        {
            // 守卫:自检期间摆弄状态,离开作用域时**自动还原**
            let _guard = FrontmostGuard::take();
            force_window_active(false);
            assert!(!recorder().window_active.load(Ordering::SeqCst));
            assert!(recorder().focus_at.lock().unwrap().is_none());
        }
        // 出了作用域 ⇒ 已还原成真实值
        assert!(recorder().window_active.load(Ordering::SeqCst));
        assert!(recorder().focus_at.lock().unwrap().is_some());

        // 还原之后,「点自己界面上的按钮」照样会被排除
        assert!(should_exclude(true, recorder().window_active.load(Ordering::SeqCst), focus_age_ms()));
    }

    #[test]
    fn 激活时撤掉那一下点本窗口把App拉起来的点击() {
        let rec = Recorder::new();
        // 录制开始的时刻 —— 「那一下是多久之前」要靠它算
        *rec.start.lock().unwrap() = Some(Instant::now());
        // 造一次「刚录到、且落在我们窗口矩形内」的点击
        rec.clicks.lock().unwrap().push(click(150.0, 250.0));
        *rec.exclude.lock().unwrap() = Some([100.0, 200.0, 300.0, 400.0]);
        rec.recording.store(true, Ordering::SeqCst);
        rec.mouse_down.store(true, Ordering::SeqCst);

        rec.drop_activation_click();
        assert_eq!(
            rec.clicks.lock().unwrap().len(),
            0,
            "「点本窗口把 App 拉起来」的那一下没有被撤掉 ⇒ 点「结束」也会被计入次数"
        );
        assert_eq!(
            rec.excluded_clicks.load(Ordering::SeqCst),
            1,
            "撤掉的那一次也要算进「已忽略」里"
        );
    }

    #[test]
    fn 不是鼠标引起的变前台不许撤() {
        let rec = Recorder::new();
        *rec.start.lock().unwrap() = Some(Instant::now());
        rec.clicks.lock().unwrap().push(click(150.0, 250.0));
        *rec.exclude.lock().unwrap() = Some([100.0, 200.0, 300.0, 400.0]);
        rec.recording.store(true, Ordering::SeqCst);
        // cmd-tab / 点 Dock 也会让本 App 变前台,但**不带鼠标**
        rec.mouse_down.store(false, Ordering::SeqCst);

        rec.drop_activation_click();
        assert_eq!(
            rec.clicks.lock().unwrap().len(),
            1,
            "鼠标没按着却撤掉了 —— 最近一次点击可能是别的 App 的"
        );
    }

    #[test]
    fn 没在录制时不许动已有记录() {
        let rec = Recorder::new();
        *rec.start.lock().unwrap() = Some(Instant::now());
        rec.clicks.lock().unwrap().push(click(150.0, 250.0));
        *rec.exclude.lock().unwrap() = Some([100.0, 200.0, 300.0, 400.0]);
        rec.recording.store(false, Ordering::SeqCst);
        rec.mouse_down.store(true, Ordering::SeqCst);

        rec.drop_activation_click();
        assert_eq!(
            rec.clicks.lock().unwrap().len(),
            1,
            "没在录制却撤了记录 —— 停止录制后的记录是给「单条删除」用的"
        );
    }

    #[test]
    fn 变前台那一刻会撤掉那一下点本窗口的点击() {
        let rec = Recorder::new();
        *rec.start.lock().unwrap() = Some(Instant::now());
        rec.clicks.lock().unwrap().push(click(150.0, 250.0));
        *rec.exclude.lock().unwrap() = Some([100.0, 200.0, 300.0, 400.0]);
        rec.recording.store(true, Ordering::SeqCst);
        rec.mouse_down.store(true, Ordering::SeqCst);
        // 本 App 原本在后台
        rec.window_active.store(false, Ordering::SeqCst);

        // 变成前台 ⇒ 那一「点本窗口把我们拉起来」的点击要被撤掉
        rec.set_window_active(true);
        assert_eq!(
            rec.clicks.lock().unwrap().len(),
            0,
            "变前台时没有撤掉那一下 ⇒ 点「结束」也会被计入次数"
        );
        assert!(rec.window_active.load(Ordering::SeqCst));

        // 已经在前台时再调一次 ⇒ 不该再撤(没有新的点击)
        rec.clicks.lock().unwrap().push(click(150.0, 250.0));
        rec.set_window_active(true);
        assert_eq!(
            rec.clicks.lock().unwrap().len(),
            1,
            "已经在前台了还撤 —— 那是别的 App 的点击"
        );
    }

    #[test]
    fn 撤不撤的判定表() {
        // (mouse_down, recording, last_in_rect, last_age_ms) -> 撤不撤
        assert!(should_drop_activation_click(true, true, true, 0.0));
        // 鼠标没按着(cmd-tab)⇒ 不撤
        assert!(!should_drop_activation_click(false, true, true, 0.0));
        // 没在录制 ⇒ 不撤
        assert!(!should_drop_activation_click(true, false, true, 0.0));
        // 最近一次点击不在我们窗口矩形内 ⇒ 那是别的 App 的点击,不能撤
        assert!(!should_drop_activation_click(true, true, false, 0.0));
        // 那一下太久以前了 ⇒ 不是激活我们的那一下
        assert!(!should_drop_activation_click(true, true, true, ACTIVATION_WINDOW_MS + 1.0));
        // 时间窗边界(含)
        assert!(should_drop_activation_click(true, true, true, ACTIVATION_WINDOW_MS));
    }

    #[test]
    fn 单条删除只删那一条() {
        let mut clicks = vec![click(1.0, 1.0), click(2.0, 2.0), click(3.0, 3.0)];
        assert!(remove_at(&mut clicks, 1));
        assert_eq!(clicks.len(), 2);
        assert_eq!(clicks[0].x, 1.0);
        assert_eq!(clicks[1].x, 3.0);
        // 越界不删,也不能崩
        assert!(!remove_at(&mut clicks, 9));
        assert_eq!(clicks.len(), 2);
        // 空列表
        let mut empty: Vec<ClickEvent> = Vec::new();
        assert!(!remove_at(&mut empty, 0));
    }
}
