//! 全局快捷键触发的两个动作 —— 与 Electron 版 `main.js` 里的
//! `triggerDefaultExecute` / `triggerPinyinFromClipboard` **同口径**。
//!
//! - ⌃S:触发「默认执行」—— 回放选中的录制文件(没选中就回放名字最大的那个)
//! - ⌃D:读剪贴板(或输入框里固定的那段文本)并逐字键入(只有 macOS 有输入源切换这套打法)
//!
//! 走的是**后端**这条路,不是界面上那条:快捷键在界面没打开时也要能用。

use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use tauri::AppHandle;

/// 最近若干次快捷键命中的记录(给运行自检看)。
///
/// 为什么要有:**"按了没反应"有好几种完全不同的原因**
/// (系统没把组合键送来 / 送来了但动作失败 / 动作做完了但打进了中文输入法的候选框里),
/// 光看"注册成功"根本分不出来。这里每次命中都记一笔:
/// 命中了哪个键、动作结果是什么、当时系统输入源是谁。
static HITS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

/// 每条命中的自增编号(回填输入源时按编号找回来)。
static HIT_SEQ: AtomicU64 = AtomicU64::new(0);

/// 记一次快捷键命中。
///
/// ⚠️ **这里绝不能同步读输入源。**
///
/// 这个函数会被**事件 tap 的回调线程**(线程名 `cnc-hotkey`)调到 ——
/// 那是"按键被吞掉"的第一现场。两个坑:
/// ① tap 回调里做慢活,系统会直接把这个 tap 关掉(快捷键间歇性失灵);
/// ② 读输入源(Carbon TIS)在那个线程上会**把整个 App 崩掉**
///    (2026-10-23 真机事故:EXC_BREAKPOINT/SIGTRAP,栈底
///    `TSMGetInputSourceProperty` ← `processEventTapData`)。
///
/// 所以:先把命中记下来(输入源那一栏先空着),
/// 再把"读输入源"丢给主线程**异步**做,读完回填。
pub fn record_shortcut_hit(key: &str, outcome: &str) {
    record_shortcut_hit_detail(key, outcome, None)
}

/// 记一次快捷键命中(带诊断信息)。
///
/// `flags` 是那一下按键的事件标志位(只有事件 tap 回调拿得到)——
/// 记下来是为了回答"到底什么样的事件被当成了快捷键"。
pub fn record_shortcut_hit_detail(key: &str, outcome: &str, flags: Option<u64>) {
    let id = push_hit(key, outcome, flags, None);
    crate::commands::native::run_on_main_thread_detached(move || {
        let label = crate::commands::native::current_input_source_info()
            .map(|info| {
                format!(
                    "{}({})",
                    info.name,
                    if info.is_ascii { "ASCII" } else { "非ASCII" }
                )
            })
            .unwrap_or_else(|e| format!("读不到:{}", e));
        fill_hit_input_source(id, &label);
    });
}

/// 记一次快捷键命中(**带前台 App 名**)。
///
/// ## 为什么多这一栏
///
/// 合成按键往 **HID** 打 ⇒ 送给「当时最前面的那个 App」。
/// 命中记录里只有「已键入 N 个字符」的话,分不出来是
/// **送错了地方**还是**送到了但被丢事件**—— 这两者的修法完全不同。
/// ⇒ 把「前台是谁」记下来,下次一按就能定位。
pub fn record_shortcut_hit_front(key: &str, outcome: &str, front_app: &str) {
    let id = push_hit(key, outcome, None, Some(front_app));
    crate::commands::native::run_on_main_thread_detached(move || {
        let label = crate::commands::native::current_input_source_info()
            .map(|info| {
                format!(
                    "{}({})",
                    info.name,
                    if info.is_ascii { "ASCII" } else { "非ASCII" }
                )
            })
            .unwrap_or_else(|e| format!("读不到:{}", e));
        fill_hit_input_source(id, &label);
    });
}

/// 写 `shortcut-hits.json` 的锁(避免两次落盘互相覆盖)。
static FLUSH_LOCK: Mutex<()> = Mutex::new(());

/// 把最近的命中记录写到磁盘(app 数据目录下的 `shortcut-hits.json`)。
///
/// ## 为什么要有
///
/// 命中记录原来**只存在内存里**,要等前端调 `diag_report` 才会落盘 ——
/// 而前端不调的时候(App 在后台、窗口没开)根本查不到。
/// 「按了快捷键没反应」就是这样查不出来的:得先把窗口打开、点一下界面,
/// 才看得到之前到底命中了没有、动作是哪一步失败的。
///
/// 落盘之后:**按一下就能查**。
///
/// ## ⚠️ 绝不能在 tap 回调线程里同步写
///
/// 文件 IO 是慢活,tap 回调慢一点系统会直接把这个 tap 关掉
/// (快捷键间歇性失灵)。所以丢给别的线程去做。
pub fn flush_hits_to_disk() {
    let Some(app) = crate::commands::native::app_handle() else {
        return;
    };
    thread::spawn(move || {
        use tauri::Manager;
        let Ok(dir) = app.path().app_data_dir() else {
            return;
        };
        // 串行化写:后一次落盘的快照一定包含前一次(命中先进内存,再排队写)。
        let _guard = FLUSH_LOCK.lock();
        let _ = std::fs::create_dir_all(&dir);
        let payload = serde_json::json!({
            "updatedAtMs": crate::commands::app::now_ms(),
            "hits": shortcut_hits(),
        });
        let _ = std::fs::write(
            dir.join("shortcut-hits.json"),
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
        );
    });
}

/// 先落一条命中(输入源待回填),返回它的编号。
fn push_hit(key: &str, outcome: &str, flags: Option<u64>, front_app: Option<&str>) -> u64 {
    let id = HIT_SEQ.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut v) = HITS.lock() {
        v.push(serde_json::json!({
            "id": id,
            "at": crate::commands::app::now_ms(),
            "key": key,
            "outcome": outcome,
            // 事件标志位(十六进制)——只有事件 tap 回调拿得到。
            "flags": flags.map(|f| format!("0x{:x}", f)),
            // **前台 App 名** —— 合成按键送给的是「当时最前面的那个 App」;
            // 这一栏是分「送错地方」与「被丢事件」的唯一依据。
            "frontApp": front_app.unwrap_or(""),
            // 主线程读完输入源后回填这一栏。
            "inputSource": "",
        }));
        if v.len() > 20 {
            let drop = v.len() - 20;
            v.drain(..drop);
        }
    }
    // 立刻落盘 —— 别等前端调 `diag_report`(它不调的时候根本查不到)。
    flush_hits_to_disk();
    id
}

/// 回填某条命中的输入源(在主线程上跑)。
fn fill_hit_input_source(id: u64, label: &str) {
    if let Ok(mut v) = HITS.lock() {
        for e in v.iter_mut() {
            if e.get("id").and_then(|x| x.as_u64()) == Some(id) {
                if let Some(obj) = e.as_object_mut() {
                    obj.insert("inputSource".to_string(), serde_json::json!(label));
                }
                break;
            }
        }
    }
    // 回填完了再落一次 —— 这次磁盘上带上了输入源。
    flush_hits_to_disk();
}

/// 最近 20 次快捷键命中(运行自检用)。
pub fn shortcut_hits() -> Vec<Value> {
    HITS.lock().map(|v| v.clone()).unwrap_or_default()
}

/// ⌃S:触发「默认执行」。
///
/// 口径(Electron 版 `triggerDefaultExecute`):
/// 1. 用设置里选中的录制文件;没选中就取**名字最大的**那个
/// 2. 读文件里的 clicks,按每步自带的 input_text 逐个补字
/// 3. 间隔 0.5 秒
pub fn trigger_default_execute(app: &AppHandle) -> Result<(), String> {
    let settings = crate::commands::app::get_settings(app.clone()).unwrap_or(serde_json::json!({}));
    let mut file_name = settings
        .get("selectedJson")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    if file_name.is_empty() {
        let files = crate::commands::app::list_files(app.clone()).unwrap_or_default();
        let mut names: Vec<String> = files
            .iter()
            .filter_map(|f| f.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
            .collect();
        names.sort();
        // 一个录制文件都没有 → 什么都不做(和 Electron 版一样,静默返回)
        match names.pop() {
            Some(n) => file_name = n,
            None => {
                record_shortcut_hit("⌃S", "一个录制文件都没有");
                return Ok(());
            }
        }
    }

    let data = crate::commands::app::read_file(app.clone(), file_name.clone())?
        .ok_or_else(|| format!("读取录制文件失败: {}", file_name))?;
    let clicks: Vec<Value> = data
        .get("clicks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if clicks.is_empty() {
        record_shortcut_hit("⌃S", &format!("{} 里没有可执行的点击", file_name));
        return Ok(());
    }
    let inputs = crate::commands::play::resolve_inputs(&clicks, None);
    // 重入保护在这里生效:上一次回放还没结束时,这次**不重复执行**
    // (2026-10-23 T0 事故:回放互相触发 ⇒ 无限循环 ⇒ 机器卡死)。
    if crate::commands::play::spawn_playback(Some(app.clone()), file_name.clone(), clicks, 0.5, inputs) {
        record_shortcut_hit("⌃S", &format!("开始回放 {}", file_name));
    } else {
        record_shortcut_hit("⌃S", "上一次回放还没结束,这次没有重复执行");
    }
    Ok(())
}

/// ⌃D:读剪贴板(或输入框里固定的那段文本)并逐字键入。
///
/// 只有 macOS 有这套打法(要切输入源);Windows 那边是直接送 Unicode 字符,
/// 没有等价物 —— 和 Electron 版一样,那边不注册这个快捷键。
///
/// ## ⚠️ 整个动作在**后台线程**里做
///
/// 逐字键入每字 30ms(Electron 版同口径),66 个字 ≈ **2 秒**。
/// 这个函数是被**全局热键回调**调用的(插件的回调跑在主线程上)——
/// 在主线程上干等 2 秒 ⇒ 窗口假死、看起来像 App 死了。
#[cfg(target_os = "macos")]
pub fn trigger_pinyin_from_clipboard(app: &AppHandle) -> Result<(), String> {
    let app = app.clone();
    thread::spawn(move || {
        if let Err(e) = do_pinyin_from_clipboard(&app) {
            eprintln!("[shortcut] 剪贴板直输失败: {}", e);
        }
    });
    Ok(())
}

/// ⌃D 的实际动作(跑在后台线程里)。
#[cfg(target_os = "macos")]
fn do_pinyin_from_clipboard(app: &AppHandle) -> Result<(), String> {
    // **先记下前台是哪个 App** —— 合成按键送给的是「当时最前面的那个 App」。
    // 不记这一栏的话,命中记录里只有「已键入 N 个字符」,
    // 分不出来是**送错了地方**还是**送到了但被丢事件**(两者的修法完全不同)。
    let front = crate::commands::native::frontmost_app_name();

    let settings = crate::commands::app::get_settings(app.clone()).unwrap_or(serde_json::json!({}));
    let source = settings
        .get("pinyinSources")
        .and_then(|v| v.get("shortcut"))
        .and_then(|v| v.as_str())
        .unwrap_or("clipboard");
    let text = if source == "textbox" {
        settings
            .get("pinyinText")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    } else {
        crate::commands::native::clipboard_read_text().unwrap_or_default()
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        record_shortcut_hit_front("⌃D", "剪贴板是空的", &front);
        return Ok(());
    }

    let auto_switch_ime = settings
        .get("autoSwitchIme")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if auto_switch_ime {
        // 切到 ASCII 输入源(配了才切),然后等一小会儿让切换生效
        if let Some(ascii_id) = settings.get("ascii_id").and_then(|v| v.as_str()) {
            if !ascii_id.is_empty() {
                let _ = crate::commands::native::select_input_source(ascii_id.to_string());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    // 每字间隔从设置里读(默认 30;**0 = 整串一次发**)。
    // ⚠️ 实测:间隔 0(背靠背连发)会被接收方 App **丢掉** ⇒ 0 反而是「不生效」。
    let interval_ms = settings
        .get("keyTypingIntervalMs")
        .and_then(|v| v.as_u64())
        .filter(|v| *v <= 100)
        .unwrap_or(crate::commands::native::KEY_TYPING_DEFAULT_INTERVAL_MS);

    match crate::commands::native::send_text(text.clone(), Some(interval_ms)) {
        Ok(_) => {
            record_shortcut_hit_front(
                "⌃D",
                &format!("已键入 {} 个字符", text.chars().count()),
                &front,
            );
            Ok(())
        }
        Err(e) => {
            record_shortcut_hit_front("⌃D", &format!("键入失败: {}", e), &front);
            Err(e)
        }
    }
}

/// Windows 那边没有等价动作(直接送 Unicode 字符就行,不需要"剪贴板直输"这套流程)。
#[cfg(not(target_os = "macos"))]
pub fn trigger_pinyin_from_clipboard(_app: &AppHandle) -> Result<(), String> {
    Ok(())
}
