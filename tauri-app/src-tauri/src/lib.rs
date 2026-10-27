//! 模拟输入 · Tauri 版
//!
//! 与 Electron 版（仓库根目录）**并存**：这是同一产品的第二套实现，
//! 目标是把安装包从 231MB 压到个位数 MB。
//!
//! 字形引擎（`glyph`）是 TS 版的逐行移植，阈值与口径**必须两边同步**。
//! 用 `tauri-app/verify-engine.sh` 对拍验证过：与 TS 引擎映射表逐条一致。

pub mod commands;
pub mod glyph;
pub mod safari;

use commands::app as appcmd;
use commands::native as nativecmd;
use tauri::Manager;

/// 运行时自检:把前端看到的真实状态写进数据目录。
/// 用来回答"变量到底生效没有 / __TAURI__ 在不在"这类问题,而不是靠猜。
#[tauri::command]
fn diag_report(app: tauri::AppHandle, info: serde_json::Value) {
    use tauri::Manager;
    if let Ok(dir) = app.path().app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let mut payload = info;
        // Rust 侧知道的窗口状态也一并写进去
        if let Some(obj) = payload.as_object_mut() {
            let always_on_top = app
                .get_webview_window("main")
                .and_then(|w| w.is_always_on_top().ok());
            obj.insert(
                "nativeWindow".to_string(),
                serde_json::json!({
                    "transparent": native_window_transparent(&app),
                    "alwaysOnTop": always_on_top,
                    // 窗口实际层级(Electron 用的是 screen-saver = 1000;
                    // Tauri 的 alwaysOnTop 默认只有 floating = 3)
                    "level": native_window_level(&app),
                }),
            );
            // 全局快捷键:注册成功没有(Electron 版有 ⌃S / ⌃D 两个)
            // macOS 是自己监听事件(见 native::hotkey),那边还有 tap 的状态;
            // 其它平台是系统的全局热键。
            #[cfg(target_os = "macos")]
            let tap_state = nativecmd::hotkey::diagnostics();
            #[cfg(not(target_os = "macos"))]
            let tap_state = serde_json::Value::Null;
            // 最近一次「按一次快捷键会不会把 App 搞崩」的自检结果
            // (2026-10-23 那次事故的复现脚本;只有 macOS 有自建的事件监听)。
            #[cfg(target_os = "macos")]
            let hotkey_check = nativecmd::hotkey::diag_result();
            #[cfg(not(target_os = "macos"))]
            let hotkey_check = serde_json::Value::Null;
            obj.insert(
                "shortcuts".to_string(),
                serde_json::json!({
                    "registered": registered_shortcuts(),
                    // 全局热键归谁:'self' = 本版本;'other-edition' = 另一个版本在跑,
                    // 本版本**主动让出**(macOS 允许多个 App 登记同一个全局热键
                    // ⇒ 两个版本会同时响应 ⇒ 双回放)。
                    "owner": match HOTKEY_OWNER.load(std::sync::atomic::Ordering::SeqCst) {
                        1 => "self",
                        2 => "other-edition",
                        _ => "unknown",
                    },
                    "defaultExecute": SHORTCUT_DEFAULT_EXECUTE,
                    "paste": SHORTCUT_PASTE,
                    "tap": tap_state,
                    // 最近命中的几次:命中了哪个键、动作结果、当时输入源。
                    // "按了没反应"有好几种原因(系统没送来 / 动作失败 /
                    // 打进了中文输入法的候选框),光看注册成功分不出来。
                    "hits": commands::shortcuts::shortcut_hits(),
                    "hotkeyTriggerCheck": hotkey_check,
                }),
            );
            // Safari 修复的实际状态(失败原因最关键:权限/开关问题都体现在这里)
            #[cfg(target_os = "macos")]
            obj.insert(
                "safariRepair".to_string(),
                serde_json::json!({
                    "enabled": safari::repair::is_enabled(),
                    "injected": safari::repair::is_injected(),
                    "lastError": safari::repair::last_error(),
                    // 映射没建起来的原因(取字体失败/分析失败/映射为空)——
                    // 这些分支不报错,只看"enabled"会以为一切正常。
                    "mapping": safari::repair::mapping_note(),
                    // **逐个作用域**的映射结果 —— 只留"最后一次"会把
                    // 真正出问题的那条盖住(页面上常有五六个作用域)。
                    "mappingScopes": safari::repair::mapping_results(),
                    // 判活查询的原始结果 + Safari 在不在跑。
                    // 2026-10-23 真故障:判活查询问的是 System Events(要另一份
                    // 自动化授权,用户从没被提示过)→ 一直判成"Safari 未运行"
                    // → 整个功能静默停掉。这两个字段就是查这件事用的。
                    "safariRunning": safari::repair::safari_running_state(),
                    "runningProbe": safari::bridge::safari_running_probe(),
                    "poll": safari::repair::poll_diagnostics(),
                    // 快通道(200ms 一轮,只盯出现过混淆字体的标签)的状态 ——
                    // 查"切题后多久出明文"这件事专用。
                    "fastPoll": safari::repair::fast_diagnostics(),
                }),
            );
            // 原生能力状态:能不能发合成点击/按键(辅助功能权限)
            // 录制相关走 `native::rec` —— macOS 是真实现,其它平台是占位实现。
            obj.insert(
                "native".to_string(),
                serde_json::json!({
                    "accessibilityTrusted": commands::native::accessibility_trusted(),
                    "recording": commands::native::rec::is_recording(),
                    "recordingClicks": commands::native::rec::get_recording_clicks().len(),
                    "tapFailed": commands::native::rec::tap_failed(),
                    // 因「落在这个窗口上」被丢掉的点击次数 ——
                    // 让「为什么少」看得见(界面上也会显示这个数)。
                    "recordingExcludedClicks": commands::native::rec::excluded_click_count(),
                    // 录制时的「排除矩形」(自身窗口的屏幕坐标范围)——
                    // 落在它里面的点击不记。没它就没法查
                    // "点自己界面上的按钮为什么被记成一次点击"。
                    "recordingExcludeRect": commands::native::rec::exclude_rect(),
                    // 最近一次「点自己界面上的按钮会不会被记成一次点击」自检的结果
                    "recordingExclusionCheck": commands::native::rec::diag_result(),
                }),
            );
            // 最近一次回放:执行了几条、为什么没执行
            obj.insert(
                "playback".to_string(),
                match commands::play::last_status() {
                    Some(st) => serde_json::json!({
                        "file": st.file,
                        "clicks": st.clicks,
                        "executed": st.executed,
                        // 因为落点在自己窗口上而被丢掉的条数(没发出去)
                        "skipped": st.skipped,
                        "startedAtMs": st.started_at_ms,
                        "finishedAtMs": st.finished_at_ms,
                        "error": st.error,
                        // 正在回放吗 / 因为"已经在放了"被拒绝过几次
                        // (2026-10-23 T0:回放自激成无限循环,机器卡死)
                        "playing": commands::play::is_playing(),
                        "rejected": commands::play::rejected_count(),
                        // 最近一次「两道闸」自检的结果(零副作用)
                        "guardCheck": commands::play::guard_check(),
                    }),
                    None => serde_json::json!(null),
                },
            );
        }
        let _ = std::fs::write(
            dir.join("diag.json"),
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
        );
    }
}

/// 问原生窗口"你到底透不透明"。
///
/// 配置里 `transparent: true` 只是**要求**透明,真正透不透明得问 NSWindow。
/// 少了这个探针,就只能靠"看着像不像"来判断白圈有没有回来。
#[cfg(target_os = "macos")]
fn native_window_transparent(app: &tauri::AppHandle) -> Option<bool> {
    use objc2_app_kit::NSWindow;
    let w = app.get_webview_window("main")?;
    let ptr = w.ns_window().ok()?;
    if ptr.is_null() {
        return None;
    }
    unsafe {
        let ns_window: &NSWindow = &*(ptr as *const NSWindow);
        Some(!ns_window.isOpaque())
    }
}

#[cfg(not(target_os = "macos"))]
fn native_window_transparent(_app: &tauri::AppHandle) -> Option<bool> {
    None
}

/// 把窗口层级提到 **screen-saver**(与 Electron 的 `setAlwaysOnTop(true,'screen-saver')` 同口径)。
///
/// 层级常量(CoreGraphics):
/// - kCGFloatingWindowLevel = 3 —— Tauri `alwaysOnTop: true` 的默认层级
/// - kCGScreenSaverWindowLevel = 1000 —— Electron 用的那一档
///
/// 不提上去的差别:全屏 App(演示、视频)会盖住这个面板。
#[cfg(target_os = "macos")]
fn set_screen_saver_level(app: &tauri::AppHandle) {
    use objc2_app_kit::NSWindow;
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let Ok(ptr) = w.ns_window() else {
        return;
    };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let ns_window: &NSWindow = &*(ptr as *const NSWindow);
        ns_window.setLevel(1000);
    }
}

/// macOS 应用菜单。
///
/// Electron 版用的是**系统默认菜单**(⌘Q 退出、⌘C/⌘V 编辑、⌘M 最小化都在里面)。
/// Tauri 默认**没有任何菜单** → 用户没有 ⌘Q 可按;而窗口关闭我们又改成了
/// "隐藏"(为了保住 Safari 复制修复这类常驻能力)—— 结果就是**没法退出**。
/// 这里按 macOS 惯例把默认菜单补回来。
#[cfg(target_os = "macos")]
fn setup_macos_menu(app: &tauri::AppHandle) {
    use tauri::menu::{MenuBuilder, SubmenuBuilder};

    let built = (|| -> tauri::Result<()> {
        let app_menu = SubmenuBuilder::new(app, "模拟输入-Tauri")
            .separator()
            .services()
            .separator()
            .hide()
            .hide_others()
            .show_all()
            .separator()
            .quit()
            .build()?;

        let edit_menu = SubmenuBuilder::new(app, "编辑")
            .undo()
            .redo()
            .separator()
            .cut()
            .copy()
            .paste()
            .select_all()
            .build()?;

        let window_menu = SubmenuBuilder::new(app, "窗口")
            .minimize()
            .fullscreen()
            .separator()
            .close_window()
            .build()?;

        let menu = MenuBuilder::new(app)
            .items(&[&app_menu, &edit_menu, &window_menu])
            .build()?;
        app.set_menu(menu)?;
        Ok(())
    })();
    if let Err(e) = built {
        eprintln!("[menu] 建菜单失败: {}", e);
    }
}



/// 窗口的实际层级(macOS 才有)。
/// Electron 用的是 screen-saver(1000);Tauri 的 `alwaysOnTop` 默认只有 floating(3)。
#[cfg(target_os = "macos")]
fn native_window_level(app: &tauri::AppHandle) -> Option<i64> {
    use objc2_app_kit::NSWindow;
    let w = app.get_webview_window("main")?;
    let ptr = w.ns_window().ok()?;
    if ptr.is_null() {
        return None;
    }
    unsafe {
        let ns_window: &NSWindow = &*(ptr as *const NSWindow);
        Some(ns_window.level() as i64)
    }
}

#[cfg(not(target_os = "macos"))]
fn native_window_level(_app: &tauri::AppHandle) -> Option<i64> {
    None
}

/// 已注册的全局快捷键(自检用)。
static REGISTERED_SHORTCUTS: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> =
    std::sync::OnceLock::new();

fn registered_shortcuts() -> Vec<String> {
    REGISTERED_SHORTCUTS
        .get()
        .and_then(|m| m.lock().ok().map(|v| v.clone()))
        .unwrap_or_default()
}

#[tauri::command]
fn window_quit(app: tauri::AppHandle) {
    // 退出前注销全局快捷键(Electron 版 before-quit 里 unregisterAll 同口径),
    // 不然系统里可能还占着这个组合键一阵子,用户重新注册别的软件会失败。
    {
        use tauri_plugin_global_shortcut::GlobalShortcutExt;
        let _ = app.global_shortcut().unregister_all();
    }
    app.exit(0);
}

#[tauri::command]
fn window_minimize(app: tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.minimize();
    }
}

#[tauri::command]
fn window_maximize(app: tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.maximize();
    }
}

/// 窗口贴合内容时**实际**改过几次原生窗口尺寸(诊断用)。
///
/// 改一次窗口尺寸 = 一次 WebView 整页重排(Windows 上还是透明+无边框+置顶窗口,
/// 代价更高)。这个数一多,就是肉眼可见的「切一步、窗口抖好几下」。
///
/// 出现在 `get_native_status` 的 `fitResizes` 字段里 —— 前端每 3 秒写一次的
/// `diag.json` 会带着它,排查「偏卡顿」时先看这个数。
pub static FIT_RESIZE_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 窗口贴合内容:把窗口**高度**收到前端报上来的内容实际高度。
///
/// 为什么要有这条:窗口比可见面板大一圈时,那一圈**看不见的地方照样吃鼠标事件**
/// (macOS 的透明窗口整块矩形都收事件,下面的 App 就点不动了),也白占着桌面。
/// 收窄之后,屏幕上就只剩"一块浮着的白色面板"——和 Electron 版的观感一致。
///
/// **只调高度**:宽度由布局定死(卡片 448px),动宽度会和前端测量互相追着跑
/// (窗口变窄 → 卡片变窄 → 再报一个更窄的宽度 → 无限缩小)。
///
/// 高度不许超过**屏幕**:超了窗口底边就跑到屏幕外,面板还是被切掉
/// (内容多的页面实测会要 747px,笔记本可用高度不够)。
/// 内容多到屏幕装不下时,界面那边会自己滚动,窗口停在这儿正好。
///
/// 差值小于 2px 就不动,免得和前端的测量抖动互相打转。
#[tauri::command]
fn window_fit_to_content(app: tauri::AppHandle, height: f64) -> Result<(), String> {
    if !height.is_finite() || height <= 0.0 {
        return Err("高度不合法".to_string());
    }
    let w = app.get_webview_window("main").ok_or("找不到主窗口")?;
    let scale = w.scale_factor().map_err(|e| e.to_string())?;
    let cur = w.inner_size().map_err(|e| e.to_string())?;
    let cur_logical = cur.height as f64 / scale;
    // 屏幕(逻辑像素)高度:窗口最高只能到这儿,再多底边就出屏了
    let screen_h = w
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| m.size().height as f64 / scale)
        .unwrap_or(f64::MAX);
    let want = height.round().min(screen_h);
    if (want - cur_logical).abs() < 2.0 {
        return Ok(());
    }
    let size = tauri::LogicalSize::new(cur.width as f64 / scale, want);
    w.set_size(size).map_err(|e| e.to_string())?;
    FIT_RESIZE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// 打开「系统设置 → 隐私与安全性 → 辅助功能」。
///
/// 界面上的小问号点一下就该把人送到能改的地方,而不是让人自己找路径。
#[tauri::command]
fn open_accessibility_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开系统设置失败:{}", e))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("只有 macOS 有「辅助功能」设置页".to_string())
    }
}

/// 打开「系统设置 → 隐私与安全性 → 自动化」。
///
/// Safari 复制修复靠 Apple Events 控制 Safari ⇒ macOS 的「自动化」授权是**第二道门**
/// (第一道是 Safari 自己的「允许来自 Apple Events 的 JavaScript」,那个没有 URL 可直达)。
/// 「权限指引」页要能把人直接送到这一页,所以单独给一个命令。
///
/// ⚠️ 这里只保证 URL 被系统接受并打开系统设置;具体落在哪个面板没法在程序里断言
/// —— 所以「权限指引」页同时写了**逐级的文字路径**,那是准绳,按钮只是省一步路。
#[tauri::command]
fn open_automation_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Automation")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开系统设置失败:{}", e))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("只有 macOS 有「自动化」设置页".to_string())
    }
}

/// 打开 Safari。
///
/// Safari 的「允许来自 Apple Events 的 JavaScript」在**菜单栏的「开发」**里,
/// 没有任何 URL 能直达那个菜单 ⇒ 只能把人送到 Safari 门口,
/// 剩下三步由「权限指引」页把路径写清楚(设置 → 高级 → 开发)。
#[tauri::command]
fn open_safari() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-a")
            .arg("Safari")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开 Safari 失败:{}", e))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("只有 macOS 有 Safari".to_string())
    }
}

/// Safari 复制修复 —— 只有 macOS 有(靠 Apple Events)。
/// 命令照样注册,Windows 上明确报"不支持",而不是让前端报"命令不存在"。
#[tauri::command]
fn safari_repair_check_now(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    #[cfg(target_os = "macos")]
    {
        safari::repair::check_now(&app, 0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("Safari 复制修复只有 macOS 有".to_string())
    }
}

/// Safari 修复开关 —— **只改运行态**(与 Electron 版 `safariRepair:setEnabled` 同语义)。
#[tauri::command]
fn safari_repair_set_enabled(enabled: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        safari::repair::set_enabled(enabled);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = enabled;
    }
    true
}

/// Safari 修复开关 —— **只落盘**(与 Electron 版 `safariRepair:setEnabledSetting` 同语义)。
///
/// 之前这里和 `setEnabled` 指向同一条命令:结果就是"只落盘"的那个接口其实改了
/// 运行态、而"该落盘"的那次调用没落盘 —— 开关重启后就丢了。
#[tauri::command]
fn safari_repair_set_enabled_setting(app: tauri::AppHandle, enabled: bool) -> bool {
    let _ = commands::app::set_feature_enabled_state(&app, "safari-repair", enabled);
    true
}

#[tauri::command]
fn safari_repair_get_status() -> serde_json::Value {
    #[cfg(target_os = "macos")]
    {
        serde_json::json!({
            "enabled": safari::repair::is_enabled(),
            "injected": safari::repair::is_injected(),
            "running": safari::repair::is_enabled(),
            // 问不到 Safari 状态时按"在跑"处理(与 Electron 版同口径)
            "safariRunning": safari::repair::safari_running_state().unwrap_or(true),
            "lastError": safari::repair::last_error(),
            "supported": true,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        serde_json::json!({
            "enabled": false,
            "injected": false,
            "running": false,
            "safariRunning": false,
            "lastError": "",
            "supported": false,
        })
    }
}

/// keepalive 开关状态(Electron 版默认 true)。
#[tauri::command]
fn keepalive_get_status(app: tauri::AppHandle) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        Ok(commands::keepalive::is_enabled(&app))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("keepalive 只有 macOS 实现".to_string())
    }
}

/// 改 keepalive 开关(落盘)。
#[tauri::command]
fn keepalive_set_enabled(app: tauri::AppHandle, enabled: bool) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        Ok(commands::keepalive::set_enabled(&app, enabled))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, enabled);
        Err("keepalive 只有 macOS 实现".to_string())
    }
}

pub fn run() {
    tauri::Builder::default()
        // 单实例:第二次启动不新开一份,而是把已有窗口叫回来。
        // (Electron 版 main.js 里 requestSingleInstanceLock + second-instance 同口径。
        //  没有它就能同时起两份 → 两个轮询线程、两个事件 tap,互相打架。)
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        // 全局快捷键:⌃S 默认执行 / ⌃D 剪贴板直输(macOS)。
        // 快捷键走的是**后端**这条路 —— 界面没打开时也要能用。
        .plugin(tauri_plugin_global_shortcut::Builder::new()
            .with_handler(|app, shortcut, event| {
                if event.state != tauri_plugin_global_shortcut::ShortcutState::Pressed {
                    return;
                }
                // **latch(触发许可)**:触发一次就被消费掉,必须松开 Control 再重新按住。
                // 规则定义在 `native::hotkey_core::Latch`,与 Electron 版**同口径**。
                //
                // ⚠️ 观察器没起来时**不碰 latch**(维持旧行为:按住 Ctrl 连按会连着触发)。
                // 否则 latch 会卡在"锁着" ⇒ 快捷键只work第一次,之后就再也不响了。
                #[cfg(target_os = "macos")]
                {
                    if nativecmd::hotkey::is_alive() && !nativecmd::hotkey::try_fire() {
                        return;
                    }
                }
                let id = shortcut.id();
                if id == shortcut_id(SHORTCUT_DEFAULT_EXECUTE) {
                    if let Err(e) = commands::shortcuts::trigger_default_execute(app) {
                        eprintln!("[shortcut] 默认执行失败: {}", e);
                    }
                } else if id == shortcut_id(SHORTCUT_PASTE) {
                    // 剪贴板直输:两个平台**同构**(读剪贴板 → 逐字键入),
                    // 只有「切输入源」那一步是 macOS 专属
                    // (Windows 靠 `send_text` 直接送 Unicode 字符,不需要切输入源)。
                    #[cfg(target_os = "macos")]
                    if let Err(e) = commands::shortcuts::trigger_pinyin_from_clipboard(app) {
                        eprintln!("[shortcut] 剪贴板直输失败: {}", e);
                    }
                }
            })
            .build())
        .invoke_handler(tauri::generate_handler![
            diag_report,
            window_quit,
            window_minimize,
            window_maximize,
            window_fit_to_content,
            open_accessibility_settings,
            open_automation_settings,
            open_safari,
            appcmd::get_activation_snapshot,
            appcmd::start_trial,
            appcmd::save_license,
            appcmd::clear_license,
            appcmd::migrate_legacy_activation,
            appcmd::get_settings,
            appcmd::set_settings,
            appcmd::list_files,
            appcmd::save_file,
            appcmd::rename_file,
            appcmd::delete_file,
            appcmd::read_file,
            appcmd::get_features,
            appcmd::get_feature_status,
            appcmd::set_feature_enabled,
            appcmd::set_feature_enabled_setting,
            appcmd::get_native_status,
            nativecmd::mouse_click,
            nativecmd::mouse_get_position,
            nativecmd::send_text,
            nativecmd::send_key,
            nativecmd::get_current_input_source,
            nativecmd::select_input_source,
            nativecmd::clipboard_read_text,
            nativecmd::clipboard_write_text,
            nativecmd::start_recording,
            nativecmd::stop_recording,
            nativecmd::get_recording_clicks,
            nativecmd::clear_recording_clicks,
            nativecmd::remove_recording_click,
            nativecmd::recording_exclude_rect,
            nativecmd::diagnose_recording_exclusion,
            nativecmd::is_recording,
            nativecmd::tap_failed,
            nativecmd::excluded_click_count,
            commands::play::play_file,
            commands::play::play_data,
            commands::play::diagnose_playback_guard,
            keepalive_get_status,
            keepalive_set_enabled,
            safari_repair_check_now,
            safari_repair_set_enabled,
            safari_repair_set_enabled_setting,
            safari_repair_get_status,
        ])
        .setup(|app| {
            // **第一件事**:记住 AppHandle 和主线程的线程号。
            //
            // Carbon 的文字输入源 API(TIS)只能在主线程调,在别的线程上
            // 会直接 SIGTRAP 把 App 崩掉(2026-10-23 真机事故)。
            // 这里记下来的线程号就是后面"到主线程去跑"的依据 ——
            // 必须在任何命令/线程起来**之前**记,记错了会自锁。
            nativecmd::init_main_thread(app.handle());
            // 自检模式:快捷键命中了也**不执行**真动作
            // (自检要真的按一次 ⌃S,而那个动作是"回放录制文件",
            //  会在用户屏幕上真的点来点去 —— 自检不能有这种副作用)。
            #[cfg(target_os = "macos")]
            if std::env::args().any(|a| a == "--diag-hotkey-trigger") {
                nativecmd::hotkey::set_diag_mode(true);
            }
            // 老用户升级过来:把 Electron 版的数据(录制文件、设置)补过来。
            // 两边的数据目录天生不同(Electron 用 package.json 的 name = "xyw",
            // Tauri 用 identifier),不补的话用户会"自己的录制文件全没了"。
            appcmd::migrate_electron_data(app.handle());
            // Safari 修复轮询只跟 macOS 有关(靠 osascript 驱动 Safari)
            #[cfg(target_os = "macos")]
            {
                safari::repair::spawn_poller(app.handle().clone());
                // **快通道**:200ms 一轮,只盯"出现过混淆字体的标签"。
                // 主通道是"每 2 轮"≈1 秒才看一眼目标标签 —— 用户切题后立刻复制,
                // 那 1 秒里映射还没下发 → 复制出来是密文(2026-10-23 真机故障,
                // 表现是"两三次里错一次")。Electron 版有这条独立通道,这边同口径。
                safari::repair::spawn_fast_poller(app.handle().clone());
                // 恢复上次的开关状态(Electron 版也是落盘的,重启后仍保持开启)
                if appcmd::feature_enabled(app.handle(), "safari-repair") {
                    safari::repair::set_enabled(true);
                }
                // keepalive:每 3 分钟一次 HTTPS 保活(Electron 版同口径)
                commands::keepalive::start(app.handle().clone());
            }
            // macOS:窗口不是 key window 时,`performDragOperation`(Tauri 的拖窗实现)
            // 会**直接失效** → 表现为"拖不动"。启动时主动抢一次焦点即可。
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_focus();
            }
            // 录制用的「排除矩形」必须**跟着窗口走**。
            //
            // 「点自己界面上的按钮不算一次点击」靠它实现:落在自己窗口范围内的
            // 点击不记。矩形不能只在开始录制时拍一张快照 ——
            // ① 窗口是**贴合内容**的:录制列表一出现,内容变高,窗口**向上长**
            //    (Cocoa 的 setContentSize 固定的是左下角),顶边跟着往上跑,
            //    「结束」按钮于是跑出了开始时那张快照 → 点「结束」自己被记一次;
            // ② 窗口还能被用户拖走。
            // 所以窗口**每次移动/变高**都刷新一次,点击判定用的永远是当前这张。
            //
            // (Electron 版同口径:主进程监听窗口的 move/resize 事件刷新矩形。)
            if let Some(w) = app.get_webview_window("main") {
                let handle = app.handle().clone();
                w.on_window_event(move |event| match event {
                    tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                        if let Some(rect) = nativecmd::window_exclude_rect(&handle) {
                            nativecmd::rec::set_exclude_rect(Some(rect));
                        }
                    }
                    // 窗口拿到/失去焦点 —— 排除判定要用它。
                    //
                    // **只在自己是前台时**,落在自己窗口上的点击才算「点自己身上」。
                    // 光按几何位置排除是错的:自己的窗口可能压在别的 App 上,
                    // 用户在那个 App 里点到的坐标**恰好落在我们窗口的矩形内**,
                    // 那种点击会被误丢 —— 这就是「点多次只录上两个」的根因
                    // (见 `commands/native/recording.rs` 的 `should_exclude`)。
                    //
                    // (Electron 版同口径:主进程监听窗口的 focus/blur 事件。)
                    tauri::WindowEvent::Focused(focused) => {
                        nativecmd::rec::set_window_active(*focused);
                    }
                    _ => {}
                });
            }
            // 启动参数带 `--diag-recording-exclusion` 时,跑一次
            // 「点自己界面上的按钮会不会被记成一次点击」的自检,
            // 结果写进 diag.json(native.recordingExclusionCheck)。
            //
            // 平时**不跑** —— 它会往自己窗口里发合成点击,
            // 不该在用户正常用的时候发生。要查这件事时再手动带这个参数启动。
            if std::env::args().any(|a| a == "--diag-recording-exclusion") {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    // 等窗口真的摆好(位置这时候才准)
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    let result =
                        nativecmd::diagnose_recording_exclusion(handle.clone()).unwrap_or_else(
                            |e| serde_json::json!({ "error": e }),
                        );
                    eprintln!("[diag] 录制排除自检: {}", result);
                    nativecmd::rec::set_diag_result(result);
                });
            }
            // 启动参数带 `--diag-playback-guard` 时,跑一次
            // 「回放的两道安全闸」的**零副作用**自检。
            //
            // 平时**不跑**。要查这件事时再手动带这个参数启动。
            if std::env::args().any(|a| a == "--diag-playback-guard") {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    // 等窗口真的摆好(位置这时候才准)
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    let result = commands::play::diagnose_playback_guard(handle.clone())
                        .unwrap_or_else(|e| serde_json::json!({ "error": e }));
                    eprintln!("[diag] 回放安全闸自检: {}", result);
                    commands::play::set_guard_check(result);
                });
            }
            // 注册全局快捷键 —— **两个平台都走系统的全局热键**
            // (2026-10-26 起 macOS 线也走这条;见 ADR-0024)。
            //
            // - **macOS**:Carbon `RegisterEventHotKey`。和 Electron 版的
            //   `globalShortcut.register('Ctrl+S' / 'Ctrl+D')` 是同一条路 ——
            //   系统维护一张全局热键表,先注册先得,后来者注册**失败**(而不是"抢到")。
            //   2026-10-26 之前 macOS 线是自己用事件 tap 监听(为了"只看有没有
            //   Control"的宽松匹配 + 把按键吃掉);现在按用户口径「主流怎么做,
            //   我就怎么做」改成登记式。**收益:不再依赖「辅助功能」权限**
            //   (登记式本身不依赖它)—— 这解掉了「重装 App ⇒ 授权作废 ⇒
            //   快捷键整个失灵」这个卡点。代价见 ADR-0024 的「代价」段。
            // - **Windows**:系统的全局热键(那边没有输入源切换这套打法,
            //   ⌃S 走同一条路)。
            // macOS 的 **latch** 需要知道 Control 什么时候松开 ⇒ 只读观察器。
            //
            // ⚠️ 顺序很重要:**观察器先起来**,再登记热键 ——
            // 否则热键先触发一次就把 latch 消费掉了,而观察器还没在跑 ⇒
            // latch 卡在"锁着" ⇒ 快捷键再也不响。
            #[cfg(target_os = "macos")]
            {
                match nativecmd::hotkey::start_control_watch() {
                    Ok(_) => nativecmd::hotkey::set_expected(true),
                    Err(e) => eprintln!("[shortcut] Control 边沿只读监听启动失败: {}", e),
                }
                // 启动参数带 `--diag-hotkey-trigger` 时,跑一次
                // 「按一次快捷键会不会把 App 搞崩」的自检。
                //
                // 平时**不跑** —— 它会往自己身上发一次 ⌃S。
                // 要查这件事时再手动带这个参数启动。
                if std::env::args().any(|a| a == "--diag-hotkey-trigger") {
                    std::thread::spawn(move || {
                        // 等观察器建好
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                        let result = nativecmd::hotkey::diagnose_hotkey_trigger()
                            .unwrap_or_else(|e| serde_json::json!({ "error": e }));
                        eprintln!("[diag] 快捷键自检: {}", result);
                        nativecmd::hotkey::set_diag_result(result);
                    });
                }
            }
            //
            // ⚠️ 所有权仲裁:两个版本同时跑时,**起得更早的那个**拥有全局热键
            // (macOS 允许多个 App 登记同一个全局热键 ⇒ 两个都登记 ⇒ 两个都响应
            //  ⇒ 「默认执行」回放两遍、「剪贴板直入」敲两遍)。
            // 详见 `should_own_hotkeys` / `sync_hotkey_ownership`。
            //
            // ⚠️ macOS **不在这里**登记 —— 登记交给 `sync_hotkey_ownership` 决定。
            // 先无条件登记、之后才让位的话,中间那一小段时间**两个版本都登记着**
            // ⇒ 那一瞬间按下快捷键会**双响应**。
            #[cfg(not(target_os = "macos"))]
            register_global_shortcuts(app.handle());
            #[cfg(target_os = "macos")]
            {
                sync_hotkey_ownership(app.handle());
                spawn_hotkey_ownership_poller(app.handle().clone());
            }
            // macOS:菜单(⌘Q 退出 / 编辑菜单)与窗口层级(screen-saver)
            #[cfg(target_os = "macos")]
            {
                setup_macos_menu(app.handle());
                set_screen_saver_level(app.handle());
            }
            Ok(())
        })
        // 关窗口 ≠ 退出 App(macOS 惯例)。
        //
        // 为什么必须这样:**Safari 复制修复是常驻能力**(要一直盯着浏览器、随时接管复制),
        // keepalive 也是常驻的。窗口一关进程就退 → 这两样能力当场消失,
        // 表现出来就是"随手点一下关闭,复制就再也不修复了"。
        // Electron 版 main.js 的 window-all-closed 就是这么处理的(macOS 不退出)。
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                #[cfg(target_os = "macos")]
                {
                    api.prevent_close();
                    let _ = window.hide();
                }
                #[cfg(not(target_os = "macos"))]
                {
                    // Windows 线没有常驻能力,关窗口就退出(和 Electron 版一致)
                    let _ = (window, api);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("构建 Tauri 应用失败")
        .run(|app, event| {
            // Dock 图标点一下 → 窗口已经被隐藏时重新显示(Electron 版 activate 同口径)
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { has_visible_windows, .. } = event {
                if !has_visible_windows {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

/// 全局热键归谁(0 = 未知;1 = 本版本;2 = 另一个版本)。
static HOTKEY_OWNER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// 当前是不是**登记着**全局热键。
static HOTKEYS_REGISTERED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 每隔多久重查一次全局热键的所有权(毫秒)。
const HOTKEY_OWNERSHIP_POLL_MS: u64 = 3000;

/// 另一个版本(Electron)的进程 id。
///
/// `None` = 没在跑;`Some(None)` = **查不了**(pgrep 出错)。
///
/// ## 为什么要在意
///
/// macOS 允许**多个 App 登记同一个全局热键** —— Carbon `RegisterEventHotKey`
/// 的文档原文:「The same hot key can, however, be registered by multiple
/// applications.」⇒ 两个版本都登记 ⌃S / ⌃D ⇒ **两个都会触发**:
/// 「默认执行」会**回放两遍**(往用户屏幕上点两遍)、
/// 「剪贴板直入」会把内容**敲两遍**。
///
/// ⇒ 同一台机器上两个版本同时跑时,**只能有一个拥有全局热键**。
///
/// ## 怎么查
///
/// 按**进程名**查:Electron 版的可执行文件在 `模拟输入.app` 里、叫「模拟输入」,
/// 与本版(`simuinput-tauri`)**不会互相误命中**。
///
/// `pgrep` 退出码:0 = 匹配到了;1 = 没有匹配(没在跑);2/3 = 出错 ⇒ 查不了。
#[cfg(target_os = "macos")]
fn other_edition_pid() -> Option<Option<i32>> {
    match std::process::Command::new("/usr/bin/pgrep")
        .args(["-f", "模拟输入\\.app/Contents/MacOS/模拟输入"])
        .output()
    {
        Ok(out) => match out.status.code() {
            Some(0) => {
                let first = out
                    .stdout
                    .split(|b| *b == b'\n')
                    .filter(|s| !s.is_empty())
                    .next()
                    .and_then(|s| std::str::from_utf8(s).ok())
                    .and_then(|s| s.trim().parse::<i32>().ok());
                Some(first)
            }
            Some(1) => Some(None), // 没有匹配 ⇒ 没在跑
            _ => None,             // 出错 ⇒ 查不了
        },
        Err(_) => None, // 连 pgrep 都跑不了 ⇒ 查不了
    }
}

/// 某个进程的**启动时刻**(`ps -o lstart=`)。
///
/// ## 为什么是 `lstart` 而不是 `etime`
///
/// `etime`(运行时长)是**活的** —— 每秒跳一次。两个版本各自读「我和对方」,
/// 两次读到的值可能差一秒 ⇒ **算出来的结论可能不一致** ⇒
/// 有一瞬间两边都以为该自己拥有 ⇒ 双回放。
///
/// `lstart` 是**死的** —— 启动时刻一辈子不变 ⇒ 两个版本读到的是**同一组数**
/// ⇒ 结论**必然一致** ⇒ 同一时刻有且只有一个拥有者。
///
/// **越小 = 起得越早。** 查不到 ⇒ `-1`。
#[cfg(target_os = "macos")]
fn process_start_key(pid: i32) -> i64 {
    let out = match std::process::Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
    {
        Ok(o) => o,
        Err(_) => return -1,
    };
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match nativecmd::hotkey_core::parse_lstart(&text) {
        Some(key) => key,
        None => -1,
    }
}

/// 本版本**该不该拥有**全局热键。
///
/// ## 规则
///
/// 同一台机器上两个版本同时跑时,**起得更早的那个拥有**:
/// - 另一个版本没在跑 ⇒ 本版本拥有;
/// - 两个都在跑 ⇒ **本版本启动得更早** ⇒ 本版本拥有;
/// - 同一秒启动 ⇒ 按 pid 兜底(保证**有且只有一个**拥有者);
/// - 查不了(进程查不到 / 启动时刻取不到)⇒ **让位** ——
///   宁可本版本不登记,也不要两个版本一起响应(双回放比「没反应」严重得多)。
///
/// ## 为什么要比「起得更早」而不是「谁先看到对方」
///
/// 「检测到对方在跑就让位」两边同时做 ⇒ **互相让位 ⇒ 谁都不拥有**
/// (实测踩过:两个 App 都开着时快捷键全哑)。比启动时间才有**仲裁**:
/// 同一时刻一定有一个更早 ⇒ 一定有且只有一个拥有者。
///
/// ## 判定本身在 `native::hotkey_core::decide_hotkey_owner`(纯函数,能单独测)
#[cfg(target_os = "macos")]
fn should_own_hotkeys() -> bool {
    match other_edition_pid() {
        Some(None) => true,  // 另一个版本没在跑 ⇒ 本版本拥有
        None => false,       // 查不了 ⇒ 保守让位
        Some(Some(other)) => {
            let mine = process_start_key(std::process::id() as i32);
            let theirs = process_start_key(other);
            if mine < 0 || theirs < 0 {
                return false; // 取不到启动时刻 ⇒ 保守让位
            }
            nativecmd::hotkey_core::decide_hotkey_owner(
                mine,
                theirs,
                std::process::id() as i32,
                other,
            )
        }
    }
}

/// 按「谁起得更早」同步全局热键的所有权。
///
/// 同一时刻**一定只有一个拥有者** —— 这靠 `should_own_hotkeys()` 的仲裁
/// (比进程启动时间),不靠「谁先看到对方」(那样两边会互相让位 ⇒ 谁都不拥有)。
#[cfg(target_os = "macos")]
fn sync_hotkey_ownership(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    let own = should_own_hotkeys();
    HOTKEY_OWNER.store(if own { 1 } else { 2 }, Ordering::SeqCst);
    if own && !HOTKEYS_REGISTERED.swap(true, Ordering::SeqCst) {
        register_global_shortcuts(app);
        eprintln!("[shortcut] 本版本拥有全局热键");
    } else if !own && HOTKEYS_REGISTERED.swap(false, Ordering::SeqCst) {
        unregister_global_shortcuts(app);
        eprintln!("[shortcut] 另一个版本起得更早 ⇒ 本版本让出全局热键");
    }
}

/// 每 3 秒重查一次所有权 —— 两个版本都在跑时「起得更早的那个」拥有;
/// **一方退出后,另一方在 3 秒内自动接管**(不用重开 App)。
#[cfg(target_os = "macos")]
fn spawn_hotkey_ownership_poller(app: tauri::AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(HOTKEY_OWNERSHIP_POLL_MS));
        sync_hotkey_ownership(&app);
    });
}

/// 注册全局快捷键(**系统的全局热键** —— 两个平台都在这条路上)。
///
/// - **macOS**:Carbon `RegisterEventHotKey`(2026-10-26 起走这条)。
/// - **Windows**:系统的全局热键(那边没有输入源切换这套打法,⌃S 走同一条路)。
///
/// ⚠️ 系统维护的是一张**全局热键表**:先注册先得,后来者注册**失败**
/// (返回 `Err`)—— 不存在"抢夺"。别的软件**应用内**的同名快捷键不在这张表里
/// ⇒ 各走各的,不打架。
fn register_global_shortcuts(app: &tauri::AppHandle) {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;

    let gs = app.global_shortcut();
    let keys = shortcut_keys();

    let mut ok_list: Vec<String> = Vec::new();
    for key in keys {
        let Some(shortcut) = parse_shortcut(key) else {
            eprintln!("[shortcut] 解析不了: {}", key);
            continue;
        };
        match gs.register(shortcut) {
            Ok(()) => ok_list.push(key.to_string()),
            Err(e) => eprintln!("[shortcut] 注册失败 {}: {}", key, e),
        }
    }
    let slot = REGISTERED_SHORTCUTS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(mut v) = slot.lock() {
        *v = ok_list.clone();
    }
    // 登记结果**打到日志上**(与 Electron 侧那一行同口径):
    // 「被别的进程抢走了」是全局热键最常见的故障,而 `register` 失败只返回
    // `Err`、**不抛异常** —— 不打出来就只剩「按了没反应」,无从判断原因。
    eprintln!("[shortcut] 已登记: {:?}(失败见上面那行)", ok_list);
}

/// 快捷键的组合键字符串。
///
/// ⚠️ **必须写 `Control`,不能写 `CmdOrControl`**:
/// Electron 版注册的是 `globalShortcut.register('Ctrl+S' / 'Ctrl+D')`
/// —— 也就是 **⌃S / ⌃D**。
/// 而 `CmdOrControl` 在 macOS 上会被解析成 **⌘(Command)**(global-hotkey 的
/// `CMDORCONTROL` 在 macOS 分支映射到 `Modifiers::SUPER`),
/// 结果就是:系统里监听的是 ⌘D,用户按 ⌃D **什么都不会发生**。
///
/// `Control` 在所有平台都是 Control,和 Electron 版完全同口径。
const SHORTCUT_DEFAULT_EXECUTE: &str = "Control+S";
/// **⌃D**(2026-10-26 用户口径:「还原成 ctrl+D,容错大一点儿」)。
///
/// 只要 **Control**,**不要 Shift** —— 少一个必须同时按下的键 = 容错变大
/// (⌃⇧D 要三根手指同时按,时间点很难完全重合)。
///
/// 之前是 **⌃⇧D**(2026-10-25 口径「你不要用 ctrl+D 了,直接 ctrl+shift+D 吧」):
/// 当时的理由是"⌃D 在别的软件里常常是退出软件那一族动作,抢它容易打架"。
/// 2026-10-26 更正:别的软件的 ⌃D 是**它自己应用内**的快捷键,
/// **不占系统全局热键表** ⇒ 各走各的,不打架(详见 ADR-0024)。
const SHORTCUT_PASTE: &str = "Control+D";

/// 注销全局热键(让位时)。
///
/// 让位不是「注销了就没了」—— 另一个版本退出后,归属轮询会把它**重新登记**。
fn unregister_global_shortcuts(app: &tauri::AppHandle) {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;

    let gs = app.global_shortcut();
    for key in shortcut_keys() {
        if let Some(shortcut) = parse_shortcut(key) {
            let _ = gs.unregister(shortcut);
        }
    }
    let slot = REGISTERED_SHORTCUTS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(mut v) = slot.lock() {
        *v = Vec::new();
    }
}

/// 本版本要登记哪些组合键。
///
/// macOS 有两个(⌃S / ⌃D);Windows 只有 ⌃S(那边不做「剪贴板直入」)。
fn shortcut_keys() -> Vec<&'static str> {
    let mut keys = vec![SHORTCUT_DEFAULT_EXECUTE];
    #[cfg(target_os = "macos")]
    keys.push(SHORTCUT_PASTE);
    keys
}

/// 把组合键字符串解析成插件的 Shortcut。
fn parse_shortcut(key: &str) -> Option<tauri_plugin_global_shortcut::Shortcut> {
    use std::str::FromStr;
    tauri_plugin_global_shortcut::Shortcut::from_str(key).ok()
}

/// 组合键的 id —— handler 里按 id 匹配(同一个键只有一个 id)。
fn shortcut_id(key: &str) -> u32 {
    parse_shortcut(key).map(|s| s.id()).unwrap_or(0)
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    use tauri_plugin_global_shortcut::Modifiers;

    /// 快捷键必须与 Electron 版**同口径**:⌃S / ⌃D(Control),不是 ⌘(Command)。
    ///
    /// 这条写死过:写成了 `CmdOrControl+Shift+D`,在 macOS 上被解析成 ⌘,
    /// 用户按(当时的)⌃⇧D 全程没反应 —— 而且"注册成功"的日志看起来一切正常。
    #[test]
    fn 全局快捷键是Control不是Command() {
        for key in [SHORTCUT_DEFAULT_EXECUTE, SHORTCUT_PASTE] {
            let s = parse_shortcut(key).unwrap_or_else(|| panic!("解析不了: {}", key));
            assert!(
                s.mods.contains(Modifiers::CONTROL),
                "{} 必须带 Control(⌃),实际 mods={:?}",
                key,
                s.mods
            );
            assert!(
                !s.mods.contains(Modifiers::SUPER),
                "{} 不能带 Command(⌘)—— macOS 上 CmdOrControl 就是 ⌘,和 Electron 版不一致",
                key
            );
        }
    }

    /// **⌃D 不带 Shift**(2026-10-26 用户口径:「还原成 ctrl+D,容错大一点儿」),
    /// **⌃S 也不带**(默认执行还是老样子)。
    ///
    /// 少一个必须同时按下的键 = 容错变大 ⇒ 这两个都只认 **Control**。
    /// 这条防的是「有人又把 Shift 加回来」—— 那会退回 2026-10-25 的 ⌃⇧D。
    #[test]
    fn 剪贴板直入只要Control不带Shift() {
        let paste = parse_shortcut(SHORTCUT_PASTE).unwrap();
        assert!(
            !paste.mods.contains(Modifiers::SHIFT),
            "⌃D 不该带 Shift(要的是容错大),实际 mods={:?}",
            paste.mods
        );
        let execute = parse_shortcut(SHORTCUT_DEFAULT_EXECUTE).unwrap();
        assert!(
            !execute.mods.contains(Modifiers::SHIFT),
            "⌃S(默认执行)不该带 Shift,实际 mods={:?}",
            execute.mods
        );
    }

    /// **⌃D 就是 `Control+D`** —— 键位本身钉死,防止有人手滑写成别的。
    #[test]
    fn 剪贴板直入的键位是Control加D() {
        assert_eq!(SHORTCUT_PASTE, "Control+D");
    }
}
