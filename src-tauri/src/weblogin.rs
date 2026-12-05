//! 内嵌网页登录窗(`auth:biliWebLogin` / `auth:neWebLogin` / `auth:qqWebLogin`)
//! 与网易云 -462 风控验证窗(TS `ipc.ts` 的 `withNeteaseVerify`)。
//!
//! ## 为什么要单独一个模块
//!
//! 这几条通道机制相同:开一个 webview 窗口加载官方页面 → **轮询读取该窗口会话里的
//! cookie** → 凑齐登录态字段后回填 → 关窗。Electron 用 `session.cookies.get()`,
//! Tauri 侧对应 WebView2 的 `ICoreWebView2CookieManager::GetCookies`。
//!
//! ## Cookie 采集要点
//!
//! - `GetCookies` 是**异步回调**接口(`ICoreWebView2GetCookiesCompletedHandler`),
//!   直接 `.get()` 会死锁在 UI 线程,所以走 [`collect_cookies`] 的 `mpsc + spawn_blocking`。
//! - `GetCookies(uri)` 只返回该 URL 可见的 cookie。按 TS 的做法逐个域取一次再合并
//!   (全量 `GetCookies("")` 在 WebView2 下语义不稳定)。
//! - 必须能读到 **HttpOnly**(`SESSDATA` / `MUSIC_U` / `qm_keyst` 全是 HttpOnly),
//!   CookieManager 不受页面 JS 的 `document.cookie` 限制,这是必须走 COM 的原因。
//!
//! ## 窗口参数
//!
//! WebView2 同一 `userDataFolder` 只允许一个 environment,BrowserArgs 不一致会
//! HRESULT 0x8007139F。因此登录窗必须与主窗用**同一份** `additionalBrowserArgs`。

use std::time::Duration;

use serde_json::{json, Value};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

/// 与主窗口一致的 BrowserArgs(多窗口共用一个 WebView2 environment 的前提)。
/// 注意:主窗参数的调试端口只在 dev 配置里存在,此处跟随 `tauri::generate_context`
/// 的运行时配置,不做硬编码。
fn shared_browser_args(app: &tauri::AppHandle) -> Option<String> {
    // 从当前进程配置里取主窗口的 additionalBrowserArgs:
    // 同一份字符串才能落到同一个 WebView2 environment。
    app.config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .and_then(|w| w.additional_browser_args.clone())
}

/// 登录窗/验证窗统一用的浏览参数。
fn browser_args_for(app: &tauri::AppHandle) -> String {
    shared_browser_args(app).unwrap_or_else(|| {
        // 兜底:与 tauri.conf.json 主窗一致(不含调试端口)
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required"
            .to_string()
    })
}

/// 单个 cookie 记录(`name=value` 之外还带域,便于按平台过滤)。
#[derive(Debug, Clone)]
pub struct CookieEntry {
    pub name: String,
    pub value: String,
    pub domain: String,
}

/// 从窗口的 WebView2 CookieManager 读取指定 URL 的 cookie。
///
/// `urls` 为要查询的页面地址:`GetCookies(uri)` 只吐该 uri 可见的项,
/// 所以调用方按平台把主域列全(例如 B 站要同时问 `www` 与 `passport`)。
///
/// ⚠️ 线程模型:`with_webview` 的闭包在 **UI 线程**上执行,而 `GetCookies` 的完成回调
/// 也由 UI 线程的消息循环派发。因此在闭包内阻塞等待一定会死锁——这里的做法是
/// 「闭包内只发起请求(立即返回),闭包外在调用线程轮询共享缓冲」。
#[cfg(windows)]
pub fn collect_cookies(win: &tauri::WebviewWindow, urls: &[&str]) -> Vec<CookieEntry> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2CookieList, ICoreWebView2_2,
    };
    use webview2_com::{take_pwstr, GetCookiesCompletedHandler};
    use windows::core::{Interface, PWSTR};

    if urls.is_empty() {
        return Vec::new();
    }

    let buf: Arc<Mutex<Vec<CookieEntry>>> = Arc::new(Mutex::new(Vec::new()));
    let pending = Arc::new(AtomicUsize::new(urls.len()));
    let buf_in = Arc::clone(&buf);
    let pending_in = Arc::clone(&pending);
    let urls_owned: Vec<String> = urls.iter().map(|u| u.to_string()).collect();

    let scheduled = win.with_webview(move |platform| {
        let controller = platform.controller();
        let Ok(webview) = (unsafe { controller.CoreWebView2() }) else {
            pending_in.store(0, Ordering::SeqCst);
            return;
        };
        // CookieManager 在 ICoreWebView2_2 上(运行时 WebView2 必然支持)
        let Ok(v2) = webview.cast::<ICoreWebView2_2>() else {
            pending_in.store(0, Ordering::SeqCst);
            return;
        };
        let Ok(manager) = (unsafe { v2.CookieManager() }) else {
            pending_in.store(0, Ordering::SeqCst);
            return;
        };
        for url in &urls_owned {
            let buf_cb = Arc::clone(&buf_in);
            let pending_cb = Arc::clone(&pending_in);
            let handler = GetCookiesCompletedHandler::create(Box::new(
                move |hr, list: Option<ICoreWebView2CookieList>| {
                    if hr.is_ok() {
                        if let Some(list) = list {
                            let mut count = 0u32;
                            if unsafe { list.Count(&mut count) }.is_ok() {
                                let mut batch = Vec::with_capacity(count as usize);
                                for i in 0..count {
                                    let Ok(cookie) = (unsafe { list.GetValueAtIndex(i) }) else {
                                        continue;
                                    };
                                    // 出参是 Com 分配的 PWSTR;take_pwstr 读完即释放
                                    let mut name = PWSTR::null();
                                    let mut value = PWSTR::null();
                                    let mut domain = PWSTR::null();
                                    unsafe {
                                        let _ = cookie.Name(&mut name);
                                        let _ = cookie.Value(&mut value);
                                        let _ = cookie.Domain(&mut domain);
                                    }
                                    batch.push(CookieEntry {
                                        name: take_pwstr(name),
                                        value: take_pwstr(value),
                                        domain: take_pwstr(domain),
                                    });
                                }
                                if let Ok(mut guard) = buf_cb.lock() {
                                    guard.extend(batch);
                                }
                            }
                        }
                    }
                    pending_cb.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                },
            ));
            // 入参 uri:分配 Com 内存,用完释放(GetCookies 只读)
            let uri = webview2_com::pwstr_from_str(url);
            if unsafe { manager.GetCookies(uri, &handler) }.is_err() {
                pending_in.fetch_sub(1, Ordering::SeqCst);
            }
            // pwstr_from_str 接管所有权后由 GetCookies 只读,这里手动释放
            unsafe {
                windows::Win32::System::Com::CoTaskMemFree(Some(uri.0 as *const _));
            }
        }
    });

    if scheduled.is_err() {
        return Vec::new();
    }

    // 闭包外等待:UI 线程此时已空闲,能正常派发完成回调
    let deadline = std::time::Instant::now() + Duration::from_millis(2000);
    while pending.load(Ordering::SeqCst) > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    buf.lock().map(|g| g.clone()).unwrap_or_default()
}

#[cfg(not(windows))]
pub fn collect_cookies(_win: &tauri::WebviewWindow, _urls: &[&str]) -> Vec<CookieEntry> {
    // 非 Windows 平台没有 CookieManager 等价物从 wry 层接出,
    // 返回空即可,调用方会给出「请改用扫码登录」的提示。
    Vec::new()
}

/// 把 cookie 列表按名字合并成 `a=1; b=2`(后者覆盖前者,同名只留一个)。
/// TS 各登录通道都是这个语义(`cookies.map(c => `${c.name}=${c.value}`).join('; ')`)。
pub fn cookie_string(cookies: &[CookieEntry]) -> String {
    let mut seen: Vec<(String, String)> = Vec::new();
    for c in cookies {
        if c.name.is_empty() {
            continue;
        }
        if let Some(slot) = seen.iter_mut().find(|(n, _)| *n == c.name) {
            slot.1 = c.value.clone();
        } else {
            seen.push((c.name.clone(), c.value.clone()));
        }
    }
    seen.iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// 是否存在某名字且值非空的 cookie。
pub fn has_cookie(cookies: &[CookieEntry], name: &str) -> bool {
    cookies
        .iter()
        .any(|c| c.name == name && !c.value.is_empty())
}

/// 登录窗的通用返回体(与渲染层约定一致)。
pub fn ok_msg(message: impl Into<String>) -> Value {
    json!({ "ok": true, "message": message.into() })
}

pub fn cancel_msg() -> Value {
    json!({ "ok": false, "message": "已取消登录" })
}

pub fn busy_msg() -> Value {
    json!({ "ok": false, "message": "登录窗口已打开" })
}

pub fn error_msg(message: impl Into<String>) -> Value {
    json!({ "ok": false, "message": message.into() })
}

/// 开一个官方登录窗,并在 `detect` 判定登录完成后回调 `on_success`。
///
/// 阻塞到窗口关闭或登录成功(命令是 async,由 Tauri 放到线程池上跑,不占 UI 线程)。
///
/// - `label`:窗口 label(同时用作已开窗标记的 key)
/// - `title` / `width` / `height` / `url`
/// - `urls_for_cookies`:GetCookies 要查询的 URL 列表
/// - `detect`:拿到 cookie 后判断是否登录完成;`Some(回填结果)` 表示完成
pub struct LoginWindowSpec {
    pub label: &'static str,
    pub title: &'static str,
    pub width: f64,
    pub height: f64,
    pub url: &'static str,
    pub cookie_urls: &'static [&'static str],
}

/// 打开登录窗并轮询,直到登录完成 / 用户关窗 / 超时。
///
/// `detect` 收到 cookie 列表,返回 `Some(要回给渲染层的 message)` 表示登录成功。
/// 返回后窗口已销毁。
pub fn run_login_window<F>(
    app: &tauri::AppHandle,
    spec: LoginWindowSpec,
    detect: F,
) -> Value
where
    F: FnMut(&[CookieEntry]) -> Option<String> + Send + 'static,
{
    // ⚠️ 这里**绝不能**阻塞等待。
    //
    // Tauri 的 IPC 走自定义协议,处理函数运行在 WebView2 的 HTTP 线程上;
    // 而 `WebviewWindowBuilder::build()` 需要主线程跑事件循环。若在此处
    // join 等待子线程,两条线程互等 —— 窗口永远弹不出来(实测:点了没反应)。
    //
    // 正确形态:命令立刻返回「已打开登录窗口」,窗口与轮询全在后台线程进行,
    // 登录成功/失败通过 `event` 推给渲染层。
    if app.get_webview_window(spec.label).is_some() {
        return busy_msg();
    }

    let app = app.clone();
    let label = spec.label;
    let spawned = std::thread::Builder::new()
        .name(format!("login-{label}"))
        .spawn(move || {
            let result = run_login_window_inner(&app, spec, detect);
            // 后台结果推给所有窗口:渲染层按事件刷新并提示
            use tauri::Emitter;
            let _ = app.emit(
                "auth:webLoginResult",
                json!({
                    "label": label,
                    "ok": result.get("ok").and_then(Value::as_bool).unwrap_or(false),
                    "message": result.get("message").and_then(Value::as_str).unwrap_or(""),
                }),
            );
        });
    match spawned {
        Ok(_) => ok_msg("已打开登录窗口,请在窗口中完成登录"),
        Err(e) => error_msg(format!("启动登录线程失败: {e}")),
    }
}

fn run_login_window_inner<F>(
    app: &tauri::AppHandle,
    spec: LoginWindowSpec,
    mut detect: F,
) -> Value
where
    F: FnMut(&[CookieEntry]) -> Option<String>,
{
    use tauri::Emitter;

    if app.get_webview_window(spec.label).is_some() {
        return busy_msg();
    }

    let url = match spec.url.parse() {
        Ok(u) => WebviewUrl::External(u),
        Err(e) => return error_msg(format!("登录页地址无效: {e}")),
    };

    let mut builder = WebviewWindowBuilder::new(app, spec.label, url)
        .title(spec.title)
        .inner_size(spec.width, spec.height)
        .resizable(true)
        .center()
        .additional_browser_args(&browser_args_for(app));

    // 网易云验证页会检查 UA:Electron/WebView2 默认 UA 会被判「请在 app 内打开」,
    // 纯浏览器 UA 又会被引导去官网下载。必须伪装成网易云 PC 客户端内嵌浏览器
    // (TS `withNeteaseVerify` 里同样的字符串)。
    if spec.label == "netease-verify" || spec.label == "netease-login" {
        builder = builder.user_agent(
            "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) \
             Safari/537.36 Chrome/91.0.4472.164 NeteaseMusicDesktop/3.1.17.204416",
        );
    }

    let win = match builder.build() {
        Ok(w) => w,
        Err(e) => return error_msg(format!("打开登录窗失败: {e}")),
    };

    // 关窗 = 用户放弃:用事件 + 原子标志判断
    let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let closed_flag = closed.clone();
    win.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            closed_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });

    let label = spec.label;
    let cookie_urls = spec.cookie_urls;
    let deadline = std::time::Instant::now() + Duration::from_secs(5 * 60);

    loop {
        if closed.load(std::sync::atomic::Ordering::SeqCst) {
            // 关窗前最后再采一次:有些平台登录成功后会自己关页
            if let Some(win) = app.get_webview_window(label) {
                let cookies = collect_cookies(&win, cookie_urls);
                if let Some(msg) = detect(&cookies) {
                    let _ = win.destroy();
                    return ok_msg(msg);
                }
            }
            return cancel_msg();
        }
        if std::time::Instant::now() > deadline {
            if let Some(win) = app.get_webview_window(label) {
                let _ = win.destroy();
            }
            let _ = app.emit("auth:webLoginTimeout", json!({ "label": label }));
            return error_msg("登录超时(5 分钟),请重试");
        }

        let Some(win) = app.get_webview_window(label) else {
            return cancel_msg();
        };
        let cookies = collect_cookies(&win, cookie_urls);
        if !cookies.is_empty() {
            if let Some(msg) = detect(&cookies) {
                let _ = win.destroy();
                return ok_msg(msg);
            }
        }
        std::thread::sleep(Duration::from_millis(700));
    }
}

// ============================ 各平台登录通道 ============================

/// B 站:cookie 里 `SESSDATA` + `DedeUserID` 齐备即视为登录成功
/// (TS `auth:biliWebLogin` 的 check 判据)。
pub fn bili_login(app: &tauri::AppHandle) -> Value {
    const URLS: &[&str] = &[
        "https://www.bilibili.com/",
        "https://passport.bilibili.com/",
        "https://api.bilibili.com/",
    ];
    let spec = LoginWindowSpec {
        label: "bili-login",
        title: "哔哩哔哩登录",
        width: 540.0,
        height: 700.0,
        url: "https://passport.bilibili.com/login",
        cookie_urls: URLS,
    };
    run_login_window(app, spec, move |cookies| {
        if !has_cookie(cookies, "SESSDATA") || !has_cookie(cookies, "DedeUserID") {
            return None;
        }
        let cookie_str = cookie_string(cookies);
        tauri::async_runtime::block_on(async {
            crate::api::bilibili::finish_bili_login(&cookie_str).await;
        });
        Some("登录成功".to_string())
    })
}

/// 网易云:cookie 里出现 `MUSIC_U` 且账号信息能拉回来才算成功
/// (TS 里 `MUSIC_U` 存在但 `getNeteaseAccount` 拿不到 profile 时会继续等下一轮)。
pub fn netease_login(app: &tauri::AppHandle) -> Value {
    const URLS: &[&str] = &[
        "https://music.163.com/",
        "https://interface.music.163.com/",
        "https://music.163.com/api/",
    ];
    let spec = LoginWindowSpec {
        label: "netease-login",
        title: "网易云音乐登录",
        width: 540.0,
        height: 700.0,
        url: "https://music.163.com/#/login",
        cookie_urls: URLS,
    };
    run_login_window(app, spec, move |cookies| {
        if !has_cookie(cookies, "MUSIC_U") {
            return None;
        }
        let mut map = std::collections::HashMap::new();
        for c in cookies {
            if !c.name.is_empty() && !c.value.is_empty() {
                map.insert(c.name.clone(), c.value.clone());
            }
        }
        crate::api::netease::set_cookies(map.clone());
        let acct = match tauri::async_runtime::block_on(crate::api::netease::get_account()) {
            Ok(Some(a)) => a,
            // MUSIC_U 有了但资料还没就绪:下一轮再确认
            _ => return None,
        };
        crate::api::secrets::save_netease_cookies(&map);
        let nickname = acct
            .get("nickname")
            .and_then(Value::as_str)
            .unwrap_or("网易云用户")
            .to_string();
        let avatar = crate::api::auth::cover_proxy_url(
            acct.get("avatarUrl").and_then(Value::as_str),
        )
        .unwrap_or_default();
        crate::store::mutate(|root| {
            if let Some(obj) = root.as_object_mut() {
                obj.insert(
                    "neteaseProfile".to_string(),
                    json!({
                        "uid": acct.get("userId").and_then(Value::as_i64).unwrap_or(0),
                        "nickname": nickname,
                        "avatar": avatar,
                    }),
                );
            }
        });
        Some(format!("登录成功:{nickname}"))
    })
}

/// QQ 音乐:登录态核心是 `qm_keyst`(QQ / 微信登录都会种;`uin` 字段微信可能不同名,
/// 所以不强求,与 TS `harvestQqCookies` 一致)。
pub fn qq_login(app: &tauri::AppHandle, kind: &str) -> Value {
    const QQ_URL: &str = "https://graph.qq.com/oauth2.0/show?which=Login&display=pc&client_id=100497308&response_type=code&redirect_uri=https%3A%2F%2Fy.qq.com%2Fportal%2Fwx_redirect.html%3Flogin_type%3D1%26surl%3Dhttps%3A%2F%2Fy.qq.com%2F&scope=get_user_info%2Cget_app_friends&state=state";
    const WX_URL: &str = "https://open.weixin.qq.com/connect/qrconnect?appid=wx48db31d50e334801&response_type=code&scope=snsapi_login&state=STATE&redirect_uri=https%3A%2F%2Fy.qq.com%2Fportal%2Fwx_redirect.html%3Flogin_type%3D2%26surl%3Dhttps%3A%2F%2Fy.qq.com%2F";
    const URLS: &[&str] = &[
        "https://y.qq.com/",
        "https://c6.y.qq.com/",
        "https://graph.qq.com/",
        "https://open.weixin.qq.com/",
    ];

    let wx = kind == "wx";
    let spec = LoginWindowSpec {
        label: "qq-login",
        title: if wx { "QQ音乐登录(微信)" } else { "QQ音乐登录" },
        width: if wx { 500.0 } else { 640.0 },
        height: 620.0,
        url: if wx { WX_URL } else { QQ_URL },
        cookie_urls: URLS,
    };
    run_login_window(app, spec, move |cookies| {
        if !has_cookie(cookies, "qm_keyst") {
            return None;
        }
        // TS 只保留 qq.com 域(微信登录的 uin 可能不同名,不做强求)
        let qq_only: Vec<CookieEntry> = cookies
            .iter()
            .filter(|c| {
                let d = c.domain.trim_start_matches('.');
                d.ends_with("qq.com")
            })
            .cloned()
            .collect();
        let pool: &[CookieEntry] = if qq_only.is_empty() { cookies } else { &qq_only };
        let cookie_str = cookie_string(pool);
        if cookie_str.is_empty() {
            return None;
        }
        let auth = json!({
            "cookie": cookie_str,
            "musicid": "",
            "musickey": "",
            "refreshKey": "",
        });
        crate::api::secrets::save_qq_auth(&auth);
        crate::store::mutate(|root| {
            if let Some(obj) = root.as_object_mut() {
                obj.insert("qqAuth".to_string(), auth);
                obj.insert(
                    "qqProfile".to_string(),
                    json!({ "uid": 0, "nickname": "QQ音乐用户", "avatar": "" }),
                );
            }
        });
        Some("登录成功".to_string())
    })
}

// ============================ 网易云风控验证窗 ============================

/// 网易云风控(-462「请完成验证操作」/ 8821「需要行为验证码」)的验证窗口。
///
/// 服务端在响应 `data.verifyUrl` 里给出加密验证页地址。这里开窗让用户完成滑块,
/// 期间把窗口会话里 `.163.com` 的 cookie 采出来供调用方重试
/// (TS `withNeteaseVerify` 的 3 分钟放宽到 5 分钟以匹配登录窗)。
///
/// 返回 `Some(cookie 串)` 表示采到了验证会话 cookie;`None` = 用户关窗/超时。
pub fn run_netease_verify(app: &tauri::AppHandle, verify_url: &str) -> Option<String> {
    const URLS: &[&str] = &[
        "https://music.163.com/",
        "https://interface.music.163.com/",
    ];
    if let Some(w) = app.get_webview_window("netease-verify") {
        let _ = w.set_focus();
        return None;
    }
    let Ok(url) = verify_url.parse() else {
        return None;
    };
    let win = WebviewWindowBuilder::new(app, "netease-verify", WebviewUrl::External(url))
        .title("安全验证")
        .inner_size(440.0, 580.0)
        .center()
        .user_agent(
            "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) \
             Safari/537.36 Chrome/91.0.4472.164 NeteaseMusicDesktop/3.1.17.204416",
        )
        .additional_browser_args(&browser_args_for(app))
        .build()
        .ok()?;

    let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = closed.clone();
    win.on_window_event(move |e| {
        if matches!(e, tauri::WindowEvent::Destroyed) {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5 * 60);
    let mut collected: Option<String> = None;
    while !closed.load(std::sync::atomic::Ordering::SeqCst)
        && std::time::Instant::now() < deadline
    {
        let Some(w) = app.get_webview_window("netease-verify") else {
            break;
        };
        let netease: Vec<CookieEntry> = collect_cookies(&w, URLS)
            .into_iter()
            .filter(|c| c.domain.trim_start_matches('.').ends_with("163.com"))
            .collect();
        if !netease.is_empty() {
            let s = cookie_string(&netease);
            if !s.is_empty() {
                collected = Some(s);
                // 采到验证会话 cookie:稍等用户完成滑块后关窗重试
                std::thread::sleep(Duration::from_secs(1));
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(700));
    }
    if let Some(w) = app.get_webview_window("netease-verify") {
        let _ = w.destroy();
    }
    collected
}

/// 响应里是否带风控标记(-462 / 8821)以及验证地址。
/// 返回 `Some(verifyUrl)` 表示需要弹验证窗。
pub fn risk_verify_url(json: &Value) -> Option<String> {
    let code = json.get("code").and_then(Value::as_i64)?;
    if code != -462 && code != 8821 {
        return None;
    }
    json.pointer("/data/verifyUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// 供 `api::netease_search_guarded` 调用的入口:需要 AppHandle,而 API 层没有。
/// 验证窗由命令层注入的句柄驱动——这里用全局 AppHandle 缓存。
static APP_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

/// 由 lib.rs 的 setup 调用一次,登记全局 AppHandle。
pub fn install_app_handle(app: tauri::AppHandle) {
    let _ = APP_HANDLE.set(app);
}

/// 风控验证窗(带全局句柄的便捷入口)。
pub fn run_netease_verify_url(verify_url: &str) -> Option<String> {
    let app = APP_HANDLE.get()?;
    run_netease_verify(app, verify_url)
}

// ============================ 网易云搜索(风控处理) ============================

/// 网易云搜索:撞风控(-462 / 8821)时返回**明确的错误**,而不是静默空列表。
///
/// ## 为什么这里不弹验证窗
///
/// 验证窗(`run_netease_verify`)只属于**登录**流程(Electron 原版同样如此:
/// `withNeteaseVerify` 只包了 neCaptcha / neLoginCaptcha / neQRPoll)。
/// 把它放到搜索里会让一次搜索阻塞数分钟等用户拖滑块——比原来的「静默空列表」更糟。
///
/// 用户报告的「网易云搜不了」,根因就是 -462 被吞成空数组、界面只显示「无结果」。
/// 这里改成把风控作为错误如实抛给渲染层,toast 会显示具体原因与建议。
///
/// 放在 `weblogin` 而不是 `api::netease`:后者会被测试用 `#[path]` 单独挂载(不链接 tauri)。
pub async fn netease_search_guarded(keyword: &str, offset: u32) -> serde_json::Value {
    let json = match crate::api::netease::search_get_raw(keyword, "1", 30, offset).await {
        Ok(j) => j,
        Err(e) => return json!({ "ok": false, "error": e.0 }),
    };

    let code = json.get("code").and_then(Value::as_i64);
    if code == Some(-462) || code == Some(8821) {
        let msg = json
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("请完成验证操作");
        let hint = if risk_verify_url(&json).is_some() {
            "可在设置里用「网页登录」完成一次安全验证后重试"
        } else {
            "请稍后重试,或改用扫码登录"
        };
        return json!({
            "ok": false,
            "error": format!("网易云风控:{msg}({hint})")
        });
    }

    let data = crate::api::netease::map_search_payload(&json).await;
    json!({ "ok": true, "data": data })
}
