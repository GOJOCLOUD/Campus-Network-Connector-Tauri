//! 全局快捷键的**平台无关**核心 —— macOS 与 Windows 跑的是**同一份**判定与状态机。
//!
//! ## 这个文件为什么单独拎出来
//!
//! 快捷键的行为有两半:
//!
//! 1. **判定**:「这次按键算不算 ⌃S / ⌃D」—— 纯逻辑,不碰系统;
//! 2. **观察**:「系统把这次按键告诉咱们了没有」—— 平台专属
//!    (macOS 是 CGEventTap 的只读事件,Windows 是 `RegisterHotKey` + 轮询 `GetAsyncKeyState`)。
//!
//! 第 1 半是**行为的核心**,必须能被单测直接验 —— 而单测不能碰系统
//! (CI 上没有「辅助功能」权限,构造事件源都可能失败,断言一旦依赖环境就会漂;
//!  2026-10-23 踩过这个坑)。所以第 1 半放这里,第 2 半各平台自己写。
//!
//! ## ⚠️ 这个文件**不许**出现平台专属的东西
//!
//! - 不许 `core_graphics`(macOS 的 CGEvent / CGEventFlags);
//! - 不许 `windows`(Win32 的 `GetAsyncKeyState` / `RegisterHotKey`);
//! - 不许 `#[cfg(target_os = ...)]`。
//!
//! 平台差异要表达成**数据**:各平台把自己的键码与修饰键翻译成这里的
//! [`PrimaryKey`] 与 [`Modifiers`],再交给这里的纯函数。
//!
//! 搬运说明(把本文件原样搬到 `mac` 分支时 mac 那边要改哪几行)见
//! `docs/06-决策/ADR-0025-Windows线与macOS线行为对齐.md`。
//!
//! ## ⚠️ 2026-10-26 起:哪些还有调用方、哪些没有
//!
//! macOS 线改成了**向系统登记**的全局热键(Carbon `RegisterEventHotKey`,
//! 与 Electron / Windows 同一条路)⇒ **匹配由系统精确完成**。
//!
//! | 本文件里的东西 | 当前状态 |
//! | --- | --- |
//! | [`Latch`] | **有调用方**(macOS 侧的只读观察器喂它,插件回调问它) |
//! | [`CtrlEdgeDetector`] | 有调用方(Windows 线的轮询观察) |
//! | [`match_hotkey`] / [`StickyModifiers`] / [`find_pending_hotkey`] | **当前没有调用方** —— 它们是「自己监听」那套机制用的宽松判定。**保留**是因为它们是「什么算命中」的**唯一定义** + 对应的单测;哪天要改回自己监听,直接用,不用重写一遍判定与它的真值表 |
//!
//! ⇒ 判定口径以本文件为准(键位 = ⌃S / ⌃D,只要 Control),**别只看实现里的
//! 字符串** —— 两边现在都是登记式,系统那边要求修饰键精确匹配。

use std::time::{Duration, Instant};

// ── 修饰键 ─────────────────────────────────────────────────────────

/// 修饰键掩码的位定义。
///
/// **故意与 Electron 版 `sendKey` 的 flags 位一致**(1=shift 2=control 4=alt 8=meta),
/// 这样「界面发的按键」与「快捷键的判定」用的是同一套约定,不用记两套。
pub const MOD_SHIFT: u8 = 1;
/// Control(⌃)。**快捷键只认它。**
pub const MOD_CONTROL: u8 = 2;
/// Alt / Option(⌥)。
pub const MOD_ALT: u8 = 4;
/// Command / Windows 键(⌘ / ⊞)。
pub const MOD_META: u8 = 8;

/// 两个修饰键集合取**并集**。
///
/// 为什么要取并集:
/// - **跟踪到的** ⇒ 解决「按下有先后、有偏差」的问题;
/// - **事件自带的** ⇒ 覆盖「App 启动之前用户就已经按着修饰键」的情况
///   (那一下我们根本没收到,跟踪不到)。
///
/// 两者取并集,**按键顺序就不再是问题**。
pub fn merge_mods(a: u8, b: u8) -> u8 {
    a | b
}

// ── 主键 ───────────────────────────────────────────────────────────

/// 平台无关的「主键」—— 只有字母 **S** 与 **D** 是快捷键。
///
/// 各平台把自己的键码翻译成这三个值(macOS: CGKeyCode;Windows: VK_*),
/// 核心逻辑只认这三个值,不用知道任何平台细节。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryKey {
    /// 字母 S —— 默认执行(回放选中的录制文件)
    S,
    /// 字母 D —— 读剪贴板并逐字键入
    D,
    /// 其它键:不是快捷键
    Other,
}

// ── 命中的快捷键 ───────────────────────────────────────────────────

/// 命中的快捷键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotkey {
    /// ⌃S:默认执行(回放选中的录制文件)
    Execute,
    /// ⌃D:读剪贴板并逐字键入
    Paste,
}

impl Hotkey {
    /// 界面/诊断里用的名字(⌃S / ⌃D)。
    pub fn label(&self) -> &'static str {
        match self {
            Hotkey::Execute => "⌃S",
            Hotkey::Paste => "⌃D",
        }
    }
}

/// 这次按键算不算快捷键(**纯判定**)。
///
/// ## 规则(与 Electron 版、macOS 线同口径)
///
/// **只看「有没有 Control」**:
/// - 不要求 Shift —— 原来要「⌃⇧ + 字母」三根手指一起按,太别扭
///   (2026-10-23 用户要求:「只要按住 Ctrl 再点一下字母」);
/// - 多带一个 Shift **照样触发**(容错);
/// - 不认 Command / Windows 键 —— 界面文案写的就是 `Control+…`,以它为准;
/// - 其余修饰键(Alt 之类)一律忽略。
///
/// ## 键位(2026-10-26 用户口径)
///
/// > 「还原成 ctrl+D,容错大一点儿」
///
/// ⇒ **⌃D** = 剪贴板直入(只要 Control,**不要 Shift**);
/// **⌃S** = 默认执行(回放)。
/// 少一个必须同时按下的键 = 容错变大(⌃⇧D 要三根手指同时按)。
///
/// 拆成纯函数是为了让单测**不碰系统**。
pub fn match_hotkey(key: PrimaryKey, mods: u8) -> Option<Hotkey> {
    if mods & MOD_CONTROL == 0 {
        return None;
    }
    match key {
        PrimaryKey::S => Some(Hotkey::Execute),
        // **⌃D**(2026-10-26 用户口径:「还原成 ctrl+D,容错大一点儿」)
        // ⇒ 只要 Control。**多带一个 Shift 也照样触发**(容错)。
        PrimaryKey::D => Some(Hotkey::Paste),
        PrimaryKey::Other => None,
    }
}

// ── 修饰键的「粘滞窗口」────────────────────────────────────────────

/// 修饰键的**粘滞窗口**:一个修饰键在窗口内**按下过**就算数。
///
/// ## 为什么要有(用户 2026-10-25 的口径)
///
/// > 「这里我有一个策略的快捷键策略就是在一定时间内,三个按键只要同时按了
/// > 就可以触发就行了,别搞了非常严格的顺序,或者说时间间隔特别短,
/// > 这样太难触发了」
///
/// 三个手指按三个键,时间点不可能完全重合;而且「Shift 先松、Ctrl 后松、
/// D 最后按」这种顺序,按「此刻必须按住」来判就是**不触发**。
///
/// ⇒ 规则:**修饰键在窗口内按下过就算数**(哪怕此刻已经松开)。
/// 配合「跟踪到的修饰键 ∪ 事件自带的」并集,**按键顺序不再是问题**。
///
/// ## 为什么不制造假阳性
///
/// - 修饰键**此刻按着** ⇒ 一定算数(不管按了多久);
/// - 修饰键**已经松开** ⇒ 只有「窗口内按下过」才算数
///   ⇒ 十分钟前随手按过一下 Ctrl,不会让今天的一次 ⇧D 误触发。
///
/// 窗口取 2 秒(与「回头认」的窗口同值):人手三键连按的间隔远小于这个量级。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StickyModifiers {
    /// Control 最近一次**按下**的时刻
    ctrl_at: Option<Instant>,
    /// Shift 最近一次**按下**的时刻
    shift_at: Option<Instant>,
}

impl StickyModifiers {
    /// 新建(还没按过任何修饰键)。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记一次「这些修饰键被按下了」(掩码里带的那几个)。
    pub fn note_press(&mut self, mods: u8, at: Instant) {
        if mods & MOD_CONTROL != 0 {
            self.ctrl_at = Some(at);
        }
        if mods & MOD_SHIFT != 0 {
            self.shift_at = Some(at);
        }
    }

    /// 把「窗口内按下过」的修饰键并进 `held` ⇒ 得到「算数」的修饰键集合。
    pub fn effective(&self, held: u8, now: Instant, window: Duration) -> u8 {
        let mut mods = held;
        if mods & MOD_CONTROL == 0 {
            if let Some(at) = self.ctrl_at {
                if now.duration_since(at) <= window {
                    mods |= MOD_CONTROL;
                }
            }
        }
        if mods & MOD_SHIFT == 0 {
            if let Some(at) = self.shift_at {
                if now.duration_since(at) <= window {
                    mods |= MOD_SHIFT;
                }
            }
        }
        mods
    }
}

// ── latch(触发许可)─────────────────────────────────────────────────

/// 快捷键的**触发许可**(latch)。
///
/// ## 为什么要有
///
/// 用户的要求:
/// > 「触发之后 Ctrl+D 整个按键就不再会继续影响它了,
/// > 除非下一次重新按住 Ctrl,再点击相应的字母」
///
/// (2026-10-26 起剪贴板直入的键是 **⌃D**,规则本身不变。)
///
/// 也就是说:**触发一次就被"消费掉"** —— 之后 Control 还按着、字母再按
/// 也不触发;**必须松开 Control 再重新按住**,才重新武装。
///
/// (不这么做的话,按住 Ctrl 连按 D 会连着触发好几次 —— 而「默认执行」
/// 是**回放**,触发多次就是往屏幕上乱点。)
///
/// ## 规则(**Electron 版 / macOS 线同口径**)
///
/// - 触发 ⇒ `armed = false` 且 `blocked = true`;
/// - **Control 松开** ⇒ `blocked = false`、`armed = true`(彻底解锁);
/// - Control 按下 ⇒ **只有 `blocked == false` 时**才武装。
///
/// 最后一条是关键:主键的 keydown 可能**先于**修饰键事件到达
/// (ADR-0023 记的就是这个乱序)。那时的顺序是「先触发、后收到 Control 按下」——
/// 如果这一下"按下"能把 latch 解开,用户按住 Ctrl 连按就会连着触发,
/// 正好是 latch 要防的事。所以 `blocked` 只能由 **Control 松开**来清。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Latch {
    /// 当前允许触发吗
    armed: bool,
    /// 触发过了,在等 Control 松开
    blocked: bool,
}

impl Latch {
    /// 新建:初始是**允许**触发的(用户第一次按住 Control 就该能触发)。
    pub fn new() -> Self {
        Latch {
            armed: true,
            blocked: false,
        }
    }

    /// Control 的状态变了(按下 / 松开)。
    pub fn on_ctrl_change(&mut self, ctrl_down: bool) {
        if ctrl_down {
            // 按下:有阻塞就不武装(迟到的"按下"不能解除 latch)。
            if !self.blocked {
                self.armed = true;
            }
        } else {
            // 松开:彻底解锁 —— 必须松开再重按,才能再触发。
            self.blocked = false;
            self.armed = true;
        }
    }

    /// 试一次触发:匹配得上 **且** 已武装 ⇒ 触发,并**消费掉**这次许可。
    ///
    /// 返回 `None` = 不触发(没匹配上,或者还锁着)。
    pub fn try_fire(&mut self, matched: Option<Hotkey>) -> Option<Hotkey> {
        let hotkey = matched?;
        if !self.try_fire_any() {
            return None;
        }
        Some(hotkey)
    }

    /// 试一次触发(**不关心命中的是哪个快捷键**)。
    ///
    /// 登记式的全局热键是在**回调里**才知道命中了哪个键 ⇒ latch 只需要
    /// 「能不能触发」这一个答案。
    ///
    /// 返回 `true` = 允许触发(这次许可已被消费掉);
    /// `false` = 还锁着(Control 一直没松开)⇒ 不触发。
    pub fn try_fire_any(&mut self) -> bool {
        if !self.armed {
            return false;
        }
        self.armed = false;
        self.blocked = true;
        true
    }

    /// 当前是不是允许触发(诊断用)。
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// 当前是不是「触发过了,在等 Control 松开」(诊断用)。
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    /// **兜底**:轮询「物理上 Control 现在按着没有」。
    ///
    /// ## 为什么需要它(2026-11-02 实测事故)
    ///
    /// 解锁原本**只有**一条路:事件边沿(只读 tap 送来的「Control 松开」)。
    /// 那一条路会丢:
    /// - 系统把 tap 关掉(超时 / 用户输入)—— 之后的边沿一个都没有;
    /// - tap 重建窗口内发生的按键收不到;
    /// - 安全输入(session 级 tap 收不到事件)期间一个事件都没有。
    ///
    /// 丢一次 ⇒ latch 永远锁着 ⇒ 快捷键**永久失灵**,界面一句提示都没有。
    /// 实测就是这个形态:`diag.json` 里 `tap.alive=true` 但 `latchArmed=false`,
    /// ⌃D 连着命中 14 次之后再按就没反应了(2026-11-01 13:14→13:16 命中 14 次,
    /// 之后 6 小时零命中)。
    ///
    /// 这一路是**直接问系统「现在按着没有」**,不依赖任何事件 ⇒ 丢不了。
    ///
    /// ## 规则
    ///
    /// - 物理上 Control **还按着** ⇒ 什么都不做(闩锁继续锁着,
    ///   「按住 Ctrl 连按不连发」的保护不能丢);
    /// - 物理上 Control **没按着** 且闩锁正锁着 ⇒ **强制解锁**。
    ///
    /// ## 为什么「锁着」这个前提是安全的
    ///
    /// 闩锁只在**触发过一次**之后才锁上,而触发意味着用户刚按下了
    /// Control+字母 ⇒ 「锁着」本身就说明「Control 刚才按着过」。
    /// 这时候物理状态说「没按着」,就是「用户已经松开了,而我们把那次
    /// 松开的事件丢了」⇒ 解锁是对的。
    ///
    /// ## 方向是**单向**的
    ///
    /// 轮询只负责「松开」,不负责「按下」——「按下」仍由事件边沿负责。
    /// 反过来做有两个坏处:
    /// ① 轮询读到「按着」不代表用户**刚**按过(也可能是别的 App 合成的修饰键);
    /// ② 那会把「按住 Ctrl 连按不连发」的保护弄丢。
    ///
    /// 返回 `true` = 这次兜底把闩锁解锁了。
    pub fn on_ctrl_poll(&mut self, held: bool) -> bool {
        if held {
            return false; // 还按着 ⇒ 什么都不做
        }
        if !self.blocked {
            return false; // 本来就没锁 ⇒ 没什么可解
        }
        self.blocked = false;
        self.armed = true;
        true
    }
}

impl Default for Latch {
    fn default() -> Self {
        Latch::new()
    }
}

// ── Control 的边沿检测 ─────────────────────────────────────────────

/// Control 的**边沿检测**。
///
/// ## 为什么要有
///
/// Windows 那边观察 Control 只能**轮询**(`GetAsyncKeyState` 给的是
/// 「现在按着没有」,不是「刚刚按下/松开」)。轮询每 20ms 一次,
/// 而 latch 只关心**状态变化**那一下 —— 每次轮询都回调一次的话,
/// latch 会被反复喂同一个状态(逻辑上没错,但白忙;更重要的是
/// 「松开」那一下必须被当成一次真正的松开,不能被漏掉)。
///
/// 所以这里把「采样 → 是不是边沿」做成**纯函数**:状态没变返回 `None`,
/// 变了才返回 `Some(新状态)`。
///
/// 同样是纯逻辑,所以单测可以在**任何平台**上验(Windows 那边的单测
/// 本机跑不了,但这段逻辑跟 Windows 无关)。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CtrlEdgeDetector {
    /// 上一次采样到的状态(初始 = 没按着)。
    last: bool,
}

impl CtrlEdgeDetector {
    /// 新建:假设 Control 没按着。
    pub fn new() -> Self {
        CtrlEdgeDetector { last: false }
    }

    /// 采样一次。
    ///
    /// 返回 `Some(ctrl_down)` = **状态变了**(按下或松开);
    /// 返回 `None` = 没变,什么都不用做。
    pub fn observe(&mut self, ctrl_down: bool) -> Option<bool> {
        if ctrl_down == self.last {
            return None;
        }
        self.last = ctrl_down;
        Some(ctrl_down)
    }

    /// 上一次采样到的状态。
    pub fn last(&self) -> bool {
        self.last
    }
}

// ── 回头认(顺序无关)────────────────────────────────────────────────

/// 已经按住的键里,有没有哪个**按现在的修饰键**凑成了快捷键。
///
/// 这是"顺序无关"的关键:修饰键**后补齐**时,回头把先按下的那个键认出来
/// (「先按 S,再补 ⌃」也能触发)。
///
/// 返回 `(键码, 命中的快捷键)` —— 键码要留着,调用方拿它去处理配套的 keyup。
///
/// `window` 是**时间窗**:只有"刚刚"(窗口内)按下的键才算 ——
/// 防止"按住 S 打字半分钟,后来按了 ⌃"被误判成快捷键、白白触发一次回放。
///
/// `to_primary` 把平台键码翻译成 [`PrimaryKey`] —— 各平台自己实现。
pub fn find_pending_hotkey<K: Copy>(
    pressed: &[(K, Instant)],
    to_primary: fn(K) -> PrimaryKey,
    mods: u8,
    now: Instant,
    window: Duration,
) -> Option<(K, Hotkey)> {
    pressed
        .iter()
        .filter(|(_, at)| now.duration_since(*at) <= window)
        .find_map(|(key, _)| match_hotkey(to_primary(*key), mods).map(|hk| (*key, hk)))
}

// ── 全局热键的归属仲裁 ────────────────────────────────────────────

/// 月份名 → 月份数(`ps -o lstart=` 输出的是英文月份缩写)。
const MONTHS: [(&str, i64); 12] = [
    ("Jan", 1),
    ("Feb", 2),
    ("Mar", 3),
    ("Apr", 4),
    ("May", 5),
    ("Jun", 6),
    ("Jul", 7),
    ("Aug", 8),
    ("Sep", 9),
    ("Oct", 10),
    ("Nov", 11),
    ("Dec", 12),
];

/// 把 `ps -o lstart=` 的输出解析成一个**可比较的整数**。
///
/// 形如 `Tue Oct 27 08:38:40 2026` ⇒ `20261027083840`。
///
/// ## 为什么用整数而不是字符串
///
/// 只比**先后**,不比绝对时刻 ⇒ 拼成「年+月+日+时分秒」的整数最省事,
/// 而且**不受时区/夏令时**影响(两边读的是同一台机器上 `ps` 吐的同一个
/// 字符串,只比大小)。
///
/// 解析不了 ⇒ `None`(调用方据此**保守让位**)。
pub fn parse_lstart(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let month = MONTHS
        .iter()
        .find(|(name, _)| *name == parts[1])
        .map(|(_, m)| *m)?;
    let day: i64 = parts[2].parse().ok()?;
    let year: i64 = parts[4].parse().ok()?;
    let time: Vec<&str> = parts[3].split(':').collect();
    if time.len() != 3 {
        return None;
    }
    let hour: i64 = time[0].parse().ok()?;
    let minute: i64 = time[1].parse().ok()?;
    let second: i64 = time[2].parse().ok()?;
    if day <= 0 || year <= 0 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(
        year * 10_000_000_000
            + month * 100_000_000
            + day * 1_000_000
            + hour * 10_000
            + minute * 100
            + second,
    )
}

/// 该不该拥有全局热键(**纯判定**)。
///
/// ## 规则
///
/// 1. **起得更早的拥有**(启动时刻小 = 早);
/// 2. 启动时刻**完全相同**(同一秒启动)⇒ **pid 小的拥有** ——
///    保证同一时刻**有且只有一个**拥有者,不会出现「都让 ⇒ 谁都不拥有」。
///
/// ## 为什么是「启动时刻」而不是「运行时长」
///
/// `ps -o etime=`(运行时长)是**活的** —— 每秒跳一次。两个版本各自读
/// 「我和对方」,两次读到的值可能差一秒 ⇒ **算出来的结论可能不一致** ⇒
/// 有一瞬间两边都以为该自己拥有 ⇒ 双回放。
///
/// `ps -o lstart=`(绝对启动时刻)是**死的** —— 一辈子不变 ⇒ 两个版本读到
/// 的是**同一组数** ⇒ 结论**必然一致**。
///
/// 与 Electron 版 `shortcut-ownership.cjs` 的 `decideHotkeyOwner` **同口径**
/// (见 ADR-0039)。
pub fn decide_hotkey_owner(
    mine_start_key: i64,
    theirs_start_key: i64,
    mine_pid: i32,
    theirs_pid: i32,
) -> bool {
    if mine_start_key < theirs_start_key {
        return true; // 我起得更早
    }
    if mine_start_key > theirs_start_key {
        return false; // 对方起得更早
    }
    mine_pid < theirs_pid // 同一秒 ⇒ pid 兜底
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: u8 = MOD_CONTROL;
    const SHIFT: u8 = MOD_SHIFT;
    const CMD: u8 = MOD_META;

    // ── 判定 ───────────────────────────────────────────────────────

    /// ⌃S 只要 Control;**⌃D 也只要 Control**(2026-10-26 改口径)。
    #[test]
    fn 认得出两个快捷键() {
        assert_eq!(match_hotkey(PrimaryKey::S, CTRL), Some(Hotkey::Execute));
        assert_eq!(match_hotkey(PrimaryKey::D, CTRL), Some(Hotkey::Paste));
        // 多带一个 Shift 也照样命中(容错)。
        assert_eq!(
            match_hotkey(PrimaryKey::D, SHIFT | CTRL),
            Some(Hotkey::Paste)
        );
    }

    /// **⌃D(光 Control)照样触发** —— 剪贴板直入是 **⌃D**。
    ///
    /// 用户原话(2026-10-26):「还原成 ctrl+D,容错大一点儿」。
    /// 少一个必须同时按下的键(Shift)= 容错变大。
    #[test]
    fn 光Control的D照样触发() {
        assert_eq!(match_hotkey(PrimaryKey::D, CTRL), Some(Hotkey::Paste));
    }

    /// ⌃S **多带一个 Shift 也照样触发**(容错),但**光有 Shift 不算**。
    #[test]
    fn 只认Control_Shift可有可无() {
        assert_eq!(
            match_hotkey(PrimaryKey::S, SHIFT | CTRL),
            Some(Hotkey::Execute)
        );
        assert_eq!(
            match_hotkey(PrimaryKey::D, SHIFT | CTRL),
            Some(Hotkey::Paste)
        );
        assert_eq!(match_hotkey(PrimaryKey::S, SHIFT), None);
        assert_eq!(match_hotkey(PrimaryKey::D, SHIFT), None);
    }

    // ── 粘滞窗口(顺序不限 / 间隔别太短)───────────────────────────────
    //
    // 窗口取模块末尾那个 `WINDOW`(两秒)—— 与「回头认」同一个值:
    // 人手三键连按的间隔远小于这个量级。

    /// 修饰键**在窗口内按下过**就算数 —— 哪怕它此刻已经松开。
    ///
    /// 这就是「三个键只要在一定时间内按了就能触发」的落点:
    /// 先按 Shift 松开、再按 Control、最后按 D ⇒ 照样触发。
    #[test]
    fn 窗口内按下过的修饰键算数() {
        let now = Instant::now();
        let mut sticky = StickyModifiers::new();
        sticky.note_press(SHIFT, now - Duration::from_millis(300));
        sticky.note_press(CTRL, now - Duration::from_millis(100));
        // 两个都松开了(此刻一个都没按住)
        let mods = sticky.effective(0, now, WINDOW);
        assert_eq!(mods & (CTRL | SHIFT), CTRL | SHIFT);
        assert_eq!(
            match_hotkey(PrimaryKey::D, mods),
            Some(Hotkey::Paste),
            "窗口内的 ⌃D 应该触发"
        );
    }

    /// **窗口外**按下过的修饰键**不算数** —— 十分钟前按过一下 Ctrl,
    /// 不该让今天的一次 ⇧D 误触发。
    #[test]
    fn 窗口外按下过的不算数() {
        let now = Instant::now();
        let mut sticky = StickyModifiers::new();
        sticky.note_press(SHIFT, now - Duration::from_millis(5000));
        let mods = sticky.effective(0, now, WINDOW);
        assert_eq!(mods & SHIFT, 0);
        assert_eq!(match_hotkey(PrimaryKey::D, mods), None);
    }

    /// **此刻按着**的修饰键**永远算数**(不管按了多久)。
    #[test]
    fn 按着的修饰键永远算数() {
        let now = Instant::now();
        let sticky = StickyModifiers::new();
        let mods = sticky.effective(CTRL | SHIFT, now, WINDOW);
        assert_eq!(mods & (CTRL | SHIFT), CTRL | SHIFT);
    }

    /// **不认 Command** —— ⌘S 是「保存」、⌘D 是「书签」,不能抢。
    #[test]
    fn 不认Command() {
        assert_eq!(match_hotkey(PrimaryKey::S, CMD), None);
        assert_eq!(match_hotkey(PrimaryKey::D, CMD), None);
        assert_eq!(match_hotkey(PrimaryKey::S, CMD | SHIFT), None);
    }

    /// 一个修饰键都没有 ⇒ 不算。
    ///
    /// 这正是"多打出一个 D"的机制:修饰键没被识别时,前台收到的是裸 D,
    /// 直接打出来。
    #[test]
    fn 没有修饰键的不算快捷键() {
        assert_eq!(match_hotkey(PrimaryKey::S, 0), None);
        assert_eq!(match_hotkey(PrimaryKey::D, 0), None);
    }

    /// 别的键一律不算(哪怕 Control 在位)。
    #[test]
    fn 别的键不算快捷键() {
        assert_eq!(match_hotkey(PrimaryKey::Other, CTRL), None);
    }

    /// 修饰键取并集。
    #[test]
    fn 有效修饰键取并集() {
        assert_eq!(merge_mods(0, CTRL), CTRL);
        assert_eq!(merge_mods(CTRL, 0), CTRL);
        assert_eq!(merge_mods(SHIFT, CTRL), SHIFT | CTRL);
    }

    // ── latch ──────────────────────────────────────────────────────

    /// **latch**:触发一次之后,Control 还按着也不许再触发;
    /// **必须松开 Control 再重新按住**才恢复。
    ///
    /// 用户原话:「触发之后 Ctrl+D 整个按键就不再会继续影响它了,
    /// 除非下一次重新按住 Ctrl,再点击相应的字母」。
    #[test]
    fn 触发一次后必须重新按住Control() {
        let mut latch = Latch::new();
        // 第一次:匹配上了 ⇒ 触发
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), Some(Hotkey::Paste));
        // Control 还按着,再按 D ⇒ **不触发**
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), None);
        // 别的字母也一样不触发
        assert_eq!(latch.try_fire(Some(Hotkey::Execute)), None);
        // Control 松开 ⇒ 彻底解锁
        latch.on_ctrl_change(false);
        assert!(latch.is_armed());
        // 重新按住 Control ⇒ 又是"武装"状态
        latch.on_ctrl_change(true);
        // 于是又可以触发了 —— 但仍然只能触发一次
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), Some(Hotkey::Paste));
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), None);
    }

    /// **迟到的「Control 按下」不能解除 latch。**
    ///
    /// 这正是 ADR-0023 描述的乱序场景:主键的 keydown **先于**修饰键事件
    /// 到达 ⇒ 顺序变成「先触发、后收到 Control 按下」。
    /// 如果那一下"按下"能把 latch 解开,用户按住 Control 连按就会连着触发
    /// —— 正好是 latch 要防的事(「默认执行」是回放,触发多次就是乱点)。
    #[test]
    fn 迟到的Control按下不解锁() {
        let mut latch = Latch::new();
        // 主键先到 ⇒ 触发
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), Some(Hotkey::Paste));
        // 修饰键事件随后才到 ⇒ **不能**重新武装
        latch.on_ctrl_change(true);
        assert!(!latch.is_armed(), "迟到的 Control 按下不该解除 latch");
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), None);
        // Control 松开 ⇒ 才能重新武装
        latch.on_ctrl_change(false);
        assert!(latch.is_armed());
        latch.on_ctrl_change(true);
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), Some(Hotkey::Paste));
    }

    /// 没匹配上就不触发(也不消费 latch)。
    #[test]
    fn 没匹配上不消费latch() {
        let mut latch = Latch::new();
        assert_eq!(latch.try_fire(None), None);
        assert!(latch.is_armed(), "没匹配上不该把许可消费掉");
        assert_eq!(latch.try_fire(Some(Hotkey::Execute)), Some(Hotkey::Execute));
    }

    /// latch 刚建好时是**武装**的 —— 用户第一次按住 Control 就该能触发。
    #[test]
    fn 初始是武装的() {
        let latch = Latch::new();
        assert!(latch.is_armed());
        assert!(!latch.is_blocked());
    }

    // ── Control 边沿检测 ───────────────────────────────────────────

    /// 状态没变就**不**报边沿(轮询每次都回调的话 latch 会被白喂)。
    #[test]
    fn 状态没变不报边沿() {
        let mut d = CtrlEdgeDetector::new();
        assert_eq!(d.observe(false), None);
        assert_eq!(d.observe(false), None);
        assert_eq!(d.observe(true), Some(true));
        assert_eq!(d.observe(true), None);
        assert_eq!(d.observe(false), Some(false));
        assert_eq!(d.observe(false), None);
    }

    /// 边沿检测出来的顺序,正好是 latch 需要的顺序:
    /// 「松开」必须被当成一次真正的松开(否则 latch 永远解不开)。
    #[test]
    fn 边沿顺序喂给latch能解锁() {
        let mut d = CtrlEdgeDetector::new();
        let mut latch = Latch::new();
        // 触发一次
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), Some(Hotkey::Paste));
        assert!(!latch.is_armed());

        // Control 按下 ⇒ **第一次**是边沿(之后按住不动就不再是边沿了)
        assert_eq!(d.observe(true), Some(true));
        for _ in 0..10 {
            assert_eq!(d.observe(true), None, "按住不动不该再报边沿");
        }
        assert!(!latch.is_armed(), "Control 没松开,latch 不该解锁");

        // 松开 ⇒ 有边沿 ⇒ 喂给 latch ⇒ 解锁
        if let Some(down) = d.observe(false) {
            latch.on_ctrl_change(down);
        }
        assert!(latch.is_armed());
        // 于是又能触发了 —— 但仍然只能触发一次
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), Some(Hotkey::Paste));
        assert_eq!(latch.try_fire(Some(Hotkey::Paste)), None);
    }

    // ── 回头认(顺序无关)────────────────────────────────────────────

    /// **顺序无关**:主键先按下、Control 后补齐 —— 也要认成快捷键。
    ///
    /// 这就是用户说的「非得三个同时一起按」的解药:
    /// 按下的先后顺序、人手造成的微小偏差,都不再影响触发。
    #[test]
    fn 修饰键后补齐也能触发() {
        let now = Instant::now();
        let to_primary = |k: u8| match k {
            b'S' => PrimaryKey::S,
            b'D' => PrimaryKey::D,
            _ => PrimaryKey::Other,
        };
        // 先按下了 S(那一刻 Control 还没到位)
        let pressed = vec![(b'S', now)];
        // 还没补上 Control ⇒ 认不出来
        assert_eq!(find_pending_hotkey(&pressed, to_primary, 0, now, WINDOW), None);
        // 补上 Control ⇒ 认出来了
        assert_eq!(
            find_pending_hotkey(&pressed, to_primary, CTRL, now, WINDOW),
            Some((b'S', Hotkey::Execute))
        );
        // D 同理(⌃D:只要 Control)
        let pressed_d = vec![(b'D', now)];
        assert_eq!(
            find_pending_hotkey(&pressed_d, to_primary, CTRL, now, WINDOW),
            Some((b'D', Hotkey::Paste))
        );
    }

    /// 太久以前按下的键不再认 —— 防止"按住 S 打字半分钟,后来按了 Control"
    /// 被误判成快捷键、白白触发一次回放。
    #[test]
    fn 太久的键不认() {
        let to_primary = |k: u8| match k {
            b'S' => PrimaryKey::S,
            _ => PrimaryKey::Other,
        };
        let old = Instant::now();
        let pressed = vec![(b'S', old)];
        let later = old + WINDOW + Duration::from_millis(1);
        assert_eq!(find_pending_hotkey(&pressed, to_primary, CTRL, later, WINDOW), None);
    }

    /// 回头认的时间窗(两秒足够覆盖"三个键连着按")。
    const WINDOW: Duration = Duration::from_millis(2000);

    // ── 归属仲裁 ──────────────────────────────────────────────

    /// `ps -o lstart=` 的输出要能解析成一个**可比较的整数**。
    #[test]
    fn lstart_解析成可比较的整数() {
        let key = parse_lstart("Tue Oct 27 08:38:40 2026").expect("解析不了");
        assert_eq!(key, 2026_10_27_08_38_40);
    }

    /// 日期是个位数时 `ps` 会打成两个空格("Oct  6")⇒ 也要认得出。
    #[test]
    fn lstart_日个位数带两个空格也认得出() {
        let key = parse_lstart("Mon Oct  6 22:00:31 2026").expect("解析不了");
        assert_eq!(key, 2026_10_06_22_00_31);
    }

    /// 解析不了 ⇒ `None`(调用方据此**保守让位**),不能瞎猜一个值。
    #[test]
    fn lstart_解析不了返回空() {
        assert!(parse_lstart("").is_none());
        assert!(parse_lstart("garbage").is_none());
        assert!(parse_lstart("Tue Zzz 27 08:38:40 2026").is_none());
    }

    /// **先后顺序必须对**:起得更早 ⇒ 整数更小。
    /// (2026-10-26 真的踩过:第一版用 `etime` 且比较方向写反了 ⇒
    ///  后起的那个反而拥有,与文档写的规则相反。)
    #[test]
    fn lstart_起得更早的整数更小() {
        let earlier = parse_lstart("Tue Oct 27 08:38:40 2026").unwrap();
        let later = parse_lstart("Tue Oct 27 08:39:40 2026").unwrap();
        assert!(earlier < later);
        let prev_day = parse_lstart("Mon Oct 26 23:59:59 2026").unwrap();
        assert!(prev_day < earlier);
    }

    /// 起得更早的拥有全局热键。
    #[test]
    fn 起得更早的拥有() {
        assert!(decide_hotkey_owner(100, 200, 10, 20));
    }

    /// 起得更晚的让位。
    #[test]
    fn 起得更晚的让位() {
        assert!(!decide_hotkey_owner(200, 100, 10, 20));
    }

    /// 同一秒启动 ⇒ 按 pid 兜底(小的赢)——
    /// 保证同一时刻**有且只有一个**拥有者,不会出现「都让 ⇒ 谁都不拥有」。
    #[test]
    fn 同一秒启动按pid兜底() {
        assert!(decide_hotkey_owner(100, 100, 10, 20));
        assert!(!decide_hotkey_owner(100, 100, 20, 10));
    }

    // ── 兜底解锁(2026-11-02 实测事故)──────────────────────────────
    //
    // 事故形态:⌃D 连着命中 14 次之后再按就没反应了。
    // App 自己落的 diag.json 里 `tap.alive=true` 但 `latchArmed=false`
    // ⇒ 观察器活着,闩锁锁着 ⇒ 插件回调照常触发,但被**静默拒掉**。
    //
    // 根因:解锁**只有**一条路(事件边沿),而那一条路会丢 ——
    // tap 被系统关掉 / 重建窗口内的按键 / 安全输入期间一个事件都没有。
    // 丢一次 ⇒ 永远锁着 ⇒ 快捷键**永久失灵**。
    //
    // 兜底:直接问系统「物理上 Control 现在按着没有」(轮询),不依赖任何事件。

    /// 事件边沿丢了一次「松开」,兜底轮询把闩锁解锁。
    #[test]
    fn 轮询能把卡住的闩锁解锁() {
        let mut latch = Latch::new();
        latch.on_ctrl_change(true); // Control 按下
        assert!(latch.try_fire_any(), "第一次应该放行");
        assert!(!latch.is_armed(), "触发之后就不该还武装着");
        assert!(latch.is_blocked(), "触发之后就是锁着的");

        // ⚠️ 这一下「Control 松开」的**事件边沿丢了** —— 什么都没来。
        // 兜底轮询看到物理上 Control 已经没按着 ⇒ 强制解锁。
        assert!(latch.on_ctrl_poll(false), "兜底轮询应该把闩锁解锁");
        assert!(latch.is_armed(), "解锁之后必须重新武装");
        assert!(!latch.is_blocked(), "解锁之后不该还锁着");
        assert!(latch.try_fire_any(), "再按一次必须还能触发 —— 这就是修复的那件事");
    }

    /// 物理上 Control 还按着时,轮询**不能**解锁。
    ///
    /// 这是「按住 Ctrl 连按不连发」的保护:轮询只负责松开方向。
    #[test]
    fn 物理上还按着时轮询不解锁() {
        let mut latch = Latch::new();
        latch.on_ctrl_change(true);
        assert!(latch.try_fire_any());
        assert!(!latch.on_ctrl_poll(true), "还按着就不该解锁");
        assert!(!latch.is_armed(), "还按着就必须继续锁着");
        assert!(!latch.try_fire_any(), "还按着就不许再触发");
    }

    /// 闩锁本来没锁时,轮询不动它。
    #[test]
    fn 没锁着时轮询不动闩锁() {
        let mut latch = Latch::new();
        assert!(!latch.on_ctrl_poll(false), "本来没锁,不用解锁");
        assert!(latch.is_armed(), "状态不能被改坏");
        assert!(!latch.is_blocked());
    }

    /// 「按住连按不连发」在加了兜底之后**仍然成立**。
    #[test]
    fn 加了兜底之后按住连按仍然只触发一次() {
        let mut latch = Latch::new();
        latch.on_ctrl_change(true);
        assert!(latch.try_fire_any(), "第一次放行");
        // 用户没松开 Control,又按了一次(迟到的「按下」边沿到了)
        latch.on_ctrl_change(true);
        assert!(!latch.try_fire_any(), "没松开就不许再触发");
        assert!(!latch.on_ctrl_poll(true), "物理上还按着,轮询也不许解锁");
        assert!(!latch.try_fire_any(), "还是不许再触发");
        // 松开了
        latch.on_ctrl_change(false);
        assert!(latch.is_armed(), "松开才重新武装");
        assert!(latch.try_fire_any(), "重新按住之后能再触发一次");
    }

    /// 边沿与轮询**同时**说「松开」也不会把状态弄坏(解锁是幂等的)。
    #[test]
    fn 边沿与轮询同时报松开不弄坏状态() {
        let mut latch = Latch::new();
        latch.on_ctrl_change(true);
        latch.try_fire_any();
        latch.on_ctrl_change(false);
        latch.on_ctrl_poll(false);
        assert!(latch.is_armed());
        assert!(!latch.is_blocked());
        assert!(latch.try_fire_any());
        // 再来一次「按住 → 触发」
        latch.on_ctrl_change(true);
        assert!(!latch.try_fire_any(), "触发过一次就该锁上");
        assert!(!latch.is_armed());
    }

    /// 兜底轮询不能把「刚触发」的状态改坏。
    #[test]
    fn 轮询不破坏刚触发的状态() {
        let mut latch = Latch::new();
        latch.on_ctrl_change(true);
        assert!(!latch.on_ctrl_poll(false), "没锁着就没什么可解");
        assert!(latch.is_armed(), "还武装着");
        assert!(latch.try_fire_any(), "该触发还是要触发");
    }
}
