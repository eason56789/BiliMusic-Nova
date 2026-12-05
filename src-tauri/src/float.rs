//! 悬浮歌词窗(Electron `src/main/float.ts` 的 Rust 移植)。
//!
//! - 无边框 + 透明 + 置顶(floating 层级) + skipTaskbar + 不可调整大小
//! - 鼠标穿透:锁定态下用 `set_ignore_cursor_events(true)`,仅顶端中央热区可点
//! - 悬停检测:整窗是拖动区,渲染层收不到 mousemove → 主进程 120ms 轮询光标,
//!   状态翻转时向渲染层推 `float:hover`
//! - 位置记忆:`floatLyricBounds` 写 library.json,拖动只更新 x/y
//! - 歌词过长临时加宽(`fitFloatWidth`),不写盘
//!
//! 渲染层:同一个 index.html,路由 `#float`(由前端读取 hash 决定挂哪个入口)。

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

/// 与主窗口完全一致的浏览器参数:WebView2 同一用户数据目录下只允许一个环境,
/// 参数不同会被判为不同环境(HRESULT 0x8007139F)。多窗口必须共享同一份参数。
const FLOAT_BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --remote-debugging-port=9231";

/// 锁定态热区(顶端中央,像素)
const LOCK_HOT_W: i64 = 150;
const LOCK_HOT_H: i64 = 38;

static FLOAT_WIN: OnceLock<Mutex<Option<tauri::WebviewWindow>>> = OnceLock::new();
static BASE_BOUNDS: OnceLock<Mutex<Option<(i64, i64, i64, i64)>>> = OnceLock::new();
static HOVER_RUNNING: AtomicBool = AtomicBool::new(false);
/// 当前是否为锁定态(鼠标穿透)
static FLOAT_LOCKED: AtomicBool = AtomicBool::new(false);
static GEN: AtomicI64 = AtomicI64::new(0);

fn float_cell() -> &'static Mutex<Option<tauri::WebviewWindow>> {
    FLOAT_WIN.get_or_init(|| Mutex::new(None))
}

fn bounds_cell() -> &'static Mutex<Option<(i64, i64, i64, i64)>> {
    BASE_BOUNDS.get_or_init(|| Mutex::new(None))
}

/// 默认位置:屏幕底部居中(QQ 音乐式)
fn default_bounds(app: &tauri::AppHandle) -> (i64, i64, i64, i64) {
    let (sw, sh) = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let s = m.size();
            (s.width as i64, s.height as i64)
        })
        .unwrap_or((1920, 1080));
    let w = 720i64;
    let h = 110i64;
    ((sw - w) / 2, sh - h - 140, w, h)
}

/// 从设置读保存的位置;缺失用默认。
fn saved_bounds(app: &tauri::AppHandle) -> (i64, i64, i64, i64) {
    let s = crate::store::get_settings();
    let b = s.get("floatLyricBounds");
    let pick = |k: &str| b.and_then(|v| v.get(k)).and_then(Value::as_i64);
    match (pick("x"), pick("y"), pick("width"), pick("height")) {
        (Some(x), Some(y), Some(w), Some(h)) if w > 100 && h > 30 => (x, y, w, h),
        _ => default_bounds(app),
    }
}

fn persist_bounds(app: &tauri::AppHandle) {
    let b = *bounds_cell().lock().unwrap_or_else(|e| e.into_inner());
    let Some((x, y, w, h)) = b else { return };
    let _ = crate::store::set_setting(
        "floatLyricBounds",
        &json!({ "x": x, "y": y, "width": w, "height": h }),
    );
    let _ = app;
}

/// 相关设置的即时副作用(锁定态穿透)。
pub fn set_locked(locked: bool) {
    FLOAT_LOCKED.store(locked, Ordering::SeqCst);
    if let Some(win) = float_cell().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = win.set_ignore_cursor_events(locked);
    }
}

/// 创建/显示悬浮歌词窗。
/// 显示/隐藏悬浮歌词窗(同步部分:已存在则直接操作;创建走 [`create_async`])。
pub fn show(app: &tauri::AppHandle, show: bool) -> bool {
    let exists = float_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    if show && !exists {
        // 同步路径无法等待异步创建;由 async 命令(float_show)直接调 create_async
        return false;
    }
    show_inner(app, show)
}

/// 异步创建:async 命令上下文里 build() 由 Tauri 调度到主线程,
/// 不会像 run_on_main_thread 那样在命令线程同步等待主线程空闲而阻塞。
pub async fn create_async(app: &tauri::AppHandle) -> Result<(), String> {
    if float_cell().lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return Ok(());
    }
    let (x, y, w, h) = saved_bounds(app);
    *bounds_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y, w, h));
    let url = WebviewUrl::App("index.html#float".into());
    let win = WebviewWindowBuilder::new(app, "float", url)
        .title("BiliMusic 悬浮歌词")
        .inner_size(w as f64, h as f64)
        .position(x as f64, y as f64)
        .decorations(false)
        .transparent(true)
        .resizable(false)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .additional_browser_args(FLOAT_BROWSER_ARGS)
        .build()
        .map_err(|e| format!("float 窗口创建失败: {e}"))?;
    *float_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(win.clone());
    if FLOAT_LOCKED.load(Ordering::SeqCst) {
        let _ = win.set_ignore_cursor_events(true);
    }
    start_hover_watch(app.clone());
    Ok(())
}

fn show_inner(app: &tauri::AppHandle, show: bool) -> bool {
    if !show {
        if let Some(win) = float_cell().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = win.hide();
        }
        return true;
    }
    {
        let guard = float_cell().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(win) = guard.as_ref() {
            let _ = win.show();
            return true;
        }
    }
    // 走到这里只可能是 show=false(创建分支已在 show 里投递主线程)
    false
}

/// 关闭并清理(主窗口关闭时)。
pub fn destroy() {
    if let Some(win) = float_cell().lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = win.destroy();
    }
    HOVER_RUNNING.store(false, Ordering::SeqCst);
}

/// 120ms 光标轮询:判断是否在窗口内/热区,推 float:hover 并按需切换鼠标穿透。
fn start_hover_watch(app: tauri::AppHandle) {
    if HOVER_RUNNING.swap(true, Ordering::SeqCst) {
        return; // 已在轮询
    }
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn(async move {
        let mut last_hover = false;
        let mut last_ignore = false;
        loop {
            if GEN.load(Ordering::SeqCst) != gen || !HOVER_RUNNING.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
            let win = {
                let guard = float_cell().lock().unwrap_or_else(|e| e.into_inner());
                guard.as_ref().cloned()
            };
            let Some(win) = win else { break };
            let visible = win.is_visible().unwrap_or(false);
            if !visible {
                continue;
            }
            let Ok(pos) = win.outer_position() else { continue };
            let Ok(size) = win.outer_size() else { continue };
            let Ok(cursor) = win.cursor_position() else { continue };
            let (bx, by) = (pos.x as i64, pos.y as i64);
            let (bw, bh) = (size.width as i64, size.height as i64);
            let (cx, cy) = (cursor.x as i64, cursor.y as i64);
            let in_win = cx >= bx && cx < bx + bw && cy >= by && cy < by + bh;
            let locked = FLOAT_LOCKED.load(Ordering::SeqCst);
            // 锁定时悬停区收窄为顶端中央热区
            let hot_zone = locked
                && in_win
                && cx >= bx + bw / 2 - LOCK_HOT_W / 2
                && cx < bx + bw / 2 + LOCK_HOT_W / 2
                && cy >= by
                && cy < by + LOCK_HOT_H;
            let inside = in_win && (!locked || hot_zone);
            let ignore = locked && !hot_zone;
            if ignore != last_ignore {
                last_ignore = ignore;
                let _ = win.set_ignore_cursor_events(ignore);
            }
            if inside != last_hover {
                last_hover = inside;
                let _ = win.emit("float:hover", inside);
            }
        }
        HOVER_RUNNING.store(false, Ordering::SeqCst);
    });
}

/// 主窗口 → 悬浮窗转发状态(渲染层每 250ms 调 floatPostState)。
pub fn forward_state(app: &tauri::AppHandle, state: &Value) {
    if let Some(win) = float_cell().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = win.emit("float:state", state.clone());
    }
    let _ = app;
}

/// 悬浮窗 → 主窗口转发控制指令。
pub fn forward_control(app: &tauri::AppHandle, cmd: &Value) {
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.emit("float:control", cmd.clone());
    }
}

/// 应用用户拖动/缩放后的基准尺寸(落盘)。
pub fn apply_bounds(app: &tauri::AppHandle, b: &Value) {
    let pick = |k: &str| b.get(k).and_then(Value::as_i64);
    let (Some(x), Some(y), Some(w), Some(h)) =
        (pick("x"), pick("y"), pick("width"), pick("height"))
    else {
        return;
    };
    *bounds_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y, w, h));
    if let Some(win) = float_cell().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = win.set_size(tauri::PhysicalSize::new(w as u32, h as u32));
        let _ = win.set_position(tauri::PhysicalPosition::new(x as i32, y as i32));
    }
    persist_bounds(app);
}

/// 歌词过长时临时加宽(needed=None 回基准宽度,不写盘)。
pub fn fit_width(app: &tauri::AppHandle, needed: Option<i64>) {
    let Some(win) = float_cell().lock().unwrap_or_else(|e| e.into_inner()).as_ref().cloned() else {
        return;
    };
    let base = *bounds_cell().lock().unwrap_or_else(|e| e.into_inner());
    let Some((_, _, bw, _)) = base else { return };
    let Ok(pos) = win.outer_position() else { return };
    let Ok(size) = win.outer_size() else { return };
    let target = match needed {
        None => bw,
        Some(n) => bw.max(n),
    };
    if target == size.width as i64 {
        return;
    }
    let _ = win.set_size(tauri::PhysicalSize::new(target as u32, size.height));
    // 左边缘锚定:右侧放不下则整体左移
    let screen_w = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| m.size().width as i64)
        .unwrap_or(1920);
    let mut x = pos.x as i64;
    if x + target > screen_w {
        x = (screen_w - target).max(0);
    }
    let _ = win.set_position(tauri::PhysicalPosition::new(x as i32, pos.y));
}

/// 恢复默认位置/尺寸。
pub fn reset_bounds(app: &tauri::AppHandle) {
    let b = default_bounds(app);
    *bounds_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(b);
    if let Some(win) = float_cell().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = win.set_size(tauri::PhysicalSize::new(b.2 as u32, b.3 as u32));
        let _ = win.set_position(tauri::PhysicalPosition::new(b.0 as i32, b.1 as i32));
    }
    persist_bounds(app);
}

/// 唤回主窗口。
pub fn open_main(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.set_focus();
    }
}

/// 悬浮设置菜单窗(300×352,主窗右上附近;离开 1200ms 自动关)。
static MENU_WIN: OnceLock<Mutex<Option<tauri::WebviewWindow>>> = OnceLock::new();

fn menu_cell() -> &'static Mutex<Option<tauri::WebviewWindow>> {
    MENU_WIN.get_or_init(|| Mutex::new(None))
}

pub fn menu_open(app: &tauri::AppHandle) {
    {
        let guard = menu_cell().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(win) = guard.as_ref() {
            let _ = win.show();
            return;
        }
    }
    // 菜单挂在悬浮窗右上方
    let (x, y) = {
        let b = *bounds_cell().lock().unwrap_or_else(|e| e.into_inner());
        let (bx, by, bw, _) = b.unwrap_or_else(|| default_bounds(app));
        (bx + bw - 300, by - 360)
    };
    let url = WebviewUrl::App("index.html#floatmenu".into());
    let built = WebviewWindowBuilder::new(app, "floatmenu", url)
        .title("悬浮歌词设置")
        .inner_size(300.0, 352.0)
        .position(x as f64, y.max(0) as f64)
        .decorations(false)
        .transparent(true)
        .resizable(false)
        .shadow(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(true)
        .additional_browser_args(FLOAT_BROWSER_ARGS)
        .build();
    match built {
        Ok(win) => {
            *menu_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(win);
        }
        Err(e) => eprintln!("[FloatMenu] create failed: {e}"),
    }
}

pub fn menu_close() {
    if let Some(win) = menu_cell().lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = win.destroy();
    }
}

pub fn menu_state(app: &tauri::AppHandle) -> Value {
    // 菜单读取的悬浮相关设置
    let s = crate::store::get_settings();
    let pick = |k: &str| s.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "fontScale": pick("floatFontScale"),
        "showTrans": pick("floatShowTrans"),
        "showNextLine": pick("floatShowNextLine"),
        "locked": pick("floatLyricLocked")
    })
}

/// 推最新设置给已打开的菜单窗(避免菜单显示旧值)。
pub fn notify_menu_state(app: &tauri::AppHandle) {
    let state = menu_state(app);
    if let Some(win) = menu_cell().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = win.emit("float:menuState", state);
    }
}

/// 菜单内改设置 → 转发主窗口统一落盘。
pub fn forward_menu_set(app: &tauri::AppHandle, payload: &Value) {
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.emit("float:menuSet", payload.clone());
    }
}
