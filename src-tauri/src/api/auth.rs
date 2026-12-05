//! 登录通道编排与二维码渲染(P4 auth 通道)。
//!
//! 本模块承担两件事:
//!
//! 1. **二维码渲染**:Electron 用 `qrcode` npm 包的 `QRCode.toDataURL(text, {width:220, margin:1})`;
//!    这里用 `qrcode` crate 编码 + `image` 编码 PNG,再 base64 成
//!    `data:image/png;base64,...`。渲染层 `LoginDialogs.tsx` 直接把它塞进 `<img src>`。
//!    尺寸语义对齐:`width: 220` → 每个模块取整后铺满 ≥220px,`margin: 1` → 1 模块白边。
//!
//! 2. **平台登录编排**:bilibili / netease / kugou 的 QR 起止与轮询,以及登录成功后的
//!    落库(store + 凭据管理器)。具体协议细节仍在各平台模块
//!    (`bilibili::poll_login_qr` / `netease::poll_qr_json` / `kugou_login::poll_kugou_qr`)。
//!
//! 返回形状严格对齐 `src/main/ipc.ts`:
//! - QR 起: `{ imageDataUrl, key }`(失败 `null`)
//! - 轮询: `{ status, message }`
//! - 登录/登出: `{ ok, message }` / `true`

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

use super::{bilibili, kugou_login, netease};

/// 二维码输出边长(TS `QRCode.toDataURL(..., { width: 220 })`)。
const QR_WIDTH: u32 = 220;
/// 二维码白边模块数(TS `{ margin: 1 }`)。
const QR_MARGIN: u32 = 1;

/// 把文本渲染成 PNG data URL。
///
/// `width` 语义与 npm `qrcode` 的 `width` 一致:输出图**至少**这么宽,模块尺寸取整,
/// 因此实际尺寸通常是 220 上下的整数倍。返回 `None` 表示内容过长无法编码。
pub fn qr_data_url(text: &str, width: u32, margin: u32) -> Option<String> {
    use image::{ImageBuffer, Luma};
    use qrcode::{Color, QrCode};

    let code = QrCode::new(text.as_bytes()).ok()?;
    let modules = code.width() as u32;
    let total_modules = modules + margin * 2;
    // 每模块像素数(向上取整,保证 ≥ width;至少 1px)
    let scale = ((width + total_modules - 1) / total_modules).max(1);
    let size = total_modules * scale;

    let mut img: ImageBuffer<Luma<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(size, size, Luma([255u8]));
    let colors = code.to_colors();
    for y in 0..modules {
        for x in 0..modules {
            if colors[(y * modules + x) as usize] == Color::Dark {
                let px0 = (x + margin) * scale;
                let py0 = (y + margin) * scale;
                for dy in 0..scale {
                    for dx in 0..scale {
                        img.put_pixel(px0 + dx, py0 + dy, Luma([0u8]));
                    }
                }
            }
        }
    }

    let mut png: Vec<u8> = Vec::new();
    {
        use image::ImageFormat;
        let mut cursor = std::io::Cursor::new(&mut png);
        img.write_to(&mut cursor, ImageFormat::Png).ok()?;
    }
    Some(format!("data:image/png;base64,{}", STANDARD.encode(png)))
}

/// 便捷:按通道默认尺寸(220px / 1 模块白边)渲染。
pub fn qr_data_url_default(text: &str) -> Option<String> {
    qr_data_url(text, QR_WIDTH, QR_MARGIN)
}

/// 封面代理 URL(Electron `audio.ts coverProxyUrl` 的等价实现)。
///
/// 这里自带一份而不借用 `media::protocol::cover_proxy_url`:api 层在测试里以
/// `#[path]` 单独挂载时没有 media 模块,自带实现可让测试与生产共用同一函数。
/// 语义:已是 `bmedia://` / `data:` 的原样返回;空值 → `None`;其余包成
/// `bmedia://img/?url=<encodeURIComponent>`。
pub fn cover_proxy_url(cover: Option<&str>) -> Option<String> {
    let cover = cover?;
    if cover.is_empty() {
        return None;
    }
    if cover.starts_with("bmedia://") || cover.starts_with("data:") {
        return Some(cover.to_string());
    }
    // encodeURIComponent 未转义集:A-Za-z0-9 - _ . ! ~ * ' ( )
    let mut encoded = String::with_capacity(cover.len());
    for &b in cover.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~'
            | b'*' | b'\'' | b'(' | b')' => encoded.push(b as char),
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    Some(format!("bmedia://img/?url={encoded}"))
}

// ============ 平台识别 ============

/// 酷狗平台名归一化(非法值一律回落到 `normal`,与 TS `platform === 'concept' ? ... : ...` 一致)。
pub fn normalize_kugou_platform(raw: Option<&str>) -> &'static str {
    match raw {
        Some("concept") => "concept",
        _ => "normal",
    }
}

// ============ Bilibili ============

/// `auth:biliQRStart` → `{imageDataUrl,key}`;失败 `null`。
pub async fn bili_qr_start() -> Value {
    match bilibili::get_login_qr_code().await {
        Some((url, key)) => match qr_data_url_default(&url) {
            Some(image) => json!({ "imageDataUrl": image, "key": key }),
            None => {
                eprintln!("[Auth] bili QR render failed");
                Value::Null
            }
        },
        None => Value::Null,
    }
}

/// `auth:biliQRPoll(key)` → `{status,message}`;成功时落库 cookie 与资料卡。
pub async fn bili_qr_poll(key: &str) -> Value {
    let state = bilibili::poll_login_qr(key).await;
    // TS 在 status === 'ok' && cookie 时调用 finishBiliLogin(同步写 store + 异步拉资料)
    if state.status == "ok" {
        if let Some(cookie) = state.cookie.as_deref().filter(|c| !c.is_empty()) {
            bilibili::finish_bili_login(cookie).await;
        }
    }
    json!({ "status": state.status, "message": state.message })
}

/// `auth:biliCookieLogin(rawCookie)` → `{ok,message}`。
pub async fn bili_cookie_login(raw_cookie: &str) -> Value {
    let Some(parsed) = bilibili::parse_bili_cookie_string(raw_cookie) else {
        return json!({
            "ok": false,
            "message": "未找到有效字段。请粘贴包含 SESSDATA=... 的完整 Cookie"
        });
    };
    bilibili::finish_bili_login(&parsed).await;
    match bilibili::get_user_info().await {
        Some(info) => {
            let nickname = info
                .get("nickname")
                .and_then(Value::as_str)
                .unwrap_or("");
            json!({ "ok": true, "message": format!("登录成功:{nickname}") })
        }
        // cookie 已保存但资料没拉回来:仍算成功(部分接口受限),提示用户
        None => json!({
            "ok": true,
            "message": "Cookie 已保存(资料拉取失败,可能已过期,请核对 SESSDATA)"
        }),
    }
}

/// `auth:biliLogout` → `true`。
pub fn bili_logout() -> Value {
    bilibili::logout_bili();
    json!(true)
}

// ============ Netease ============

/// `auth:neQRStart` → `{imageDataUrl,key}`;失败 `null`。
pub async fn ne_qr_start() -> Value {
    match netease::get_qr_key().await {
        Some(key) => {
            let content = format!("https://music.163.com/login?codekey={key}");
            match qr_data_url_default(&content) {
                Some(image) => json!({ "imageDataUrl": image, "key": key }),
                None => Value::Null,
            }
        }
        None => Value::Null,
    }
}

/// `auth:neQRPoll(key)` → `{status,message}`;成功时落库 cookie 与资料卡。
///
/// TODO(P4 后续):TS 侧 `withNeteaseVerify` 在风控(-462/8821)时弹出验证窗口,
/// 本实现直接把服务端返回的状态/消息透传(用户会看到"请完成验证操作"之类提示,
/// 需改用给网易云网页登录或接口登录)。
pub async fn ne_qr_poll(key: &str) -> Value {
    let json = netease::poll_qr_json(key, None).await;
    let (status, message) = netease::qr_state_from_json(&json);
    if status == "ok" {
        persist_netease_login().await;
    }
    json!({ "status": status, "message": message })
}

/// 登录成功收尾:凭据落库 + 资料卡(TS `setNeteaseCookieStore` + `setProfile`)。
async fn persist_netease_login() {
    let cookies = netease::cookies();
    super::secrets::save_netease_cookies(&cookies);
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            obj.insert(
                "neteaseCookies".to_string(),
                serde_json::to_value(&cookies).unwrap_or_else(|_| json!({})),
            );
        }
    });
    if let Some(acct) = netease::get_account().await.ok().flatten() {
        let avatar = cover_proxy_url(
            acct.get("avatar").and_then(Value::as_str),
        )
        .unwrap_or_default();
        crate::store::mutate(|root| {
            if let Some(obj) = root.as_object_mut() {
                obj.insert(
                    "neteaseProfile".to_string(),
                    json!({
                        "uid": acct.get("userId").and_then(Value::as_i64).unwrap_or(0),
                        "nickname": acct.get("nickname").and_then(Value::as_str).unwrap_or(""),
                        "avatar": avatar,
                    }),
                );
            }
        });
    }
}

/// `auth:neCaptcha(phone)` → `{ok,message}`。
///
/// TODO(P4 后续):同 `ne_qr_poll`,风控时需要验证窗口;当前不加 extraCookies。
pub async fn ne_captcha(phone: &str) -> Value {
    match netease::send_captcha(phone, "86", None).await {
        Ok(json) => {
            let code = json.get("code").and_then(Value::as_i64).unwrap_or(0);
            let message = json
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| if code == 200 { "已发送".to_string() } else { "发送失败".to_string() });
            json!({ "ok": code == 200, "message": message })
        }
        Err(e) => json!({ "ok": false, "message": e.0 }),
    }
}

/// `auth:neLoginCaptcha(phone,captcha)` → `{ok,message}`。
pub async fn ne_login_captcha(phone: &str, captcha: &str) -> Value {
    match netease::login_by_captcha(phone, captcha, "86", None).await {
        Ok(json) => {
            if json.get("code").and_then(Value::as_i64) == Some(200) {
                persist_netease_login().await;
                return json!({ "ok": true, "message": "登录成功" });
            }
            let code = json.get("code").and_then(Value::as_i64).unwrap_or(0);
            let message = json
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("错误码 {code}"));
            json!({ "ok": false, "message": message })
        }
        Err(e) => json!({ "ok": false, "message": e.0 }),
    }
}

/// `auth:neLoginPassword(phone,password)` → `{ok,message}`。
pub async fn ne_login_password(phone: &str, password: &str) -> Value {
    match netease::login_by_password(phone, password, "86", None).await {
        Ok(json) => {
            if json.get("code").and_then(Value::as_i64) == Some(200) {
                persist_netease_login().await;
                return json!({ "ok": true, "message": "登录成功" });
            }
            let code = json.get("code").and_then(Value::as_i64).unwrap_or(0);
            let message = json
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("错误码 {code}"));
            json!({ "ok": false, "message": message })
        }
        Err(e) => json!({ "ok": false, "message": e.0 }),
    }
}

/// `auth:neLogout` → `true`。
pub fn ne_logout() -> Value {
    netease::set_cookies(std::collections::HashMap::new());
    super::secrets::delete_secret(super::secrets::KEY_NETEASE_COOKIES);
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            obj.insert("neteaseCookies".to_string(), json!({}));
            obj.insert("neteaseProfile".to_string(), Value::Null);
        }
    });
    json!(true)
}

// ============ QQ ============

/// `auth:qqLogout` → `true`。
pub fn qq_logout() -> Value {
    super::secrets::delete_secret(super::secrets::KEY_QQ_AUTH);
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            obj.insert(
                "qqAuth".to_string(),
                json!({ "cookie": "", "musicid": "", "musickey": "", "refreshKey": "" }),
            );
            obj.insert("qqProfile".to_string(), Value::Null);
        }
    });
    json!(true)
}

// ============ 酷狗 ============

/// `auth:kgQRStart(platform)` → `{imageDataUrl,key}`;失败 `null`。
pub async fn kg_qr_start(platform: &str) -> Value {
    let platform = normalize_kugou_platform(Some(platform));
    match kugou_login::create_kugou_qr(platform).await {
        Ok(Some((key, content))) => match qr_data_url_default(&content) {
            Some(image) => json!({ "imageDataUrl": image, "key": key }),
            None => Value::Null,
        },
        Ok(None) => Value::Null,
        Err(e) => {
            eprintln!("[Auth] kugou QR start: {}", e.0);
            Value::Null
        }
    }
}

/// `auth:kgQRPoll(platform,key)` → `{status,message}`;成功时落库凭据与资料卡。
pub async fn kg_qr_poll(platform: &str, key: &str) -> Value {
    let platform = normalize_kugou_platform(Some(platform));
    match kugou_login::poll_kugou_qr(platform, key).await {
        Ok(state) => {
            if state.status == "ok" {
                kugou_login::store_kugou_credentials(platform, &state);
            }
            json!({ "status": state.status, "message": state.message })
        }
        Err(e) => json!({ "status": "error", "message": e.0 }),
    }
}

/// `auth:kgLogout(platform)` → `true`。
pub fn kg_logout(platform: &str) -> Value {
    kugou_login::logout_kugou(normalize_kugou_platform(Some(platform)));
    json!(true)
}

// ============ 内嵌网页登录(P4 待接入) ============

/// 内嵌登录窗未接入时的统一文案(与任务约定一致)。
pub const WEB_LOGIN_PENDING: &str = "内嵌登录窗待接入(请使用扫码登录)";

/// 内嵌登录窗未接入时的统一返回体(commands 层的 bili/ne/qq web-login 共用)。
pub fn web_login_pending_json() -> Value {
    json!({ "ok": false, "error": WEB_LOGIN_PENDING })
}

// ============ 启动时凭据恢复 ============

/// 启动时的凭据恢复流程(由 `lib.rs` setup 在 `store::init` 之后调用)。
///
/// 步骤:
/// 1. **Electron 遗留迁移**:library.json 里的 `biliCookieEnc` / `neteaseCookiesEnc` /
///    `qqAuthEnc` / `kugouTokensEnc`(`enc:` + base64 的 DPAPI 密文)原样搬进凭据管理器
///    条目 `legacy:*`,并从 library.json 删除。DPAPI 密文**无法**在 Tauri 进程内解开
///    (entropy 由 Electron/Chromium 内部固定,格式无公开承诺),所以老用户必须重新登录;
///    原密文留档,方便将来做离线迁移。
/// 2. **可用凭据恢复**:凭据管理器里的 biliCookie / neteaseCookies 注入各平台客户端的
///    内存态,保证启动后收藏夹/歌单/播放地址等需要登录的接口立即可用。
///    QQ / 酷狗凭据由 `importer` 直接从 library.json 读取,这里不重复注入。
///
/// 失败一律降级为"未登录",不阻塞启动。
pub fn restore_credentials_at_startup() {
    // 1) Electron 遗留密文归档
    let migration = super::secrets::migrate_legacy_enc_fields();
    if !migration.is_empty() {
        eprintln!("[Auth] 凭据迁移:{}", migration.summary());
    }

    // 2) bilibili cookie → 内存态。凭据管理器优先,其次 library.json 的兜底明文
    //    (旧版 Tauri 存档 / 无 keyring 环境)。
    let managed = super::secrets::load_bili_cookie().filter(|c| !c.is_empty());
    let bili_cookie = managed.clone().or_else(|| {
        crate::store::get_library()
            .get("biliCookie")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
    });
    if let Some(cookie) = bili_cookie {
        super::bilibili::set_cookie(&cookie);
        // 明文存档 → 凭据管理器的一次性升级
        if managed.is_none() && super::secrets::is_available() {
            super::secrets::save_bili_cookie(&cookie);
        }
    }

    // 3) netease cookie → 内存态(同上,凭据管理器优先)
    let mut ne_cookies = super::secrets::load_netease_cookies();
    if ne_cookies.is_empty() {
        if let Some(Value::Object(map)) = crate::store::get_library().get("neteaseCookies") {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    if !s.is_empty() {
                        ne_cookies.insert(k.clone(), s.to_string());
                    }
                }
            }
        }
        if !ne_cookies.is_empty() && super::secrets::is_available() {
            super::secrets::save_netease_cookies(&ne_cookies);
        }
    }
    if !ne_cookies.is_empty() {
        super::netease::set_cookies(ne_cookies);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_png_data_url_shape() {
        let url = qr_data_url_default("https://example.com/login?k=1").expect("qr render");
        assert!(url.starts_with("data:image/png;base64,"));
        let b64 = url.trim_start_matches("data:image/png;base64,");
        let bytes = STANDARD.decode(b64).expect("valid base64");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "PNG magic");
    }

    #[test]
    fn qr_scale_is_at_least_requested_width() {
        // 1 模块白边 + 21/25/... 模块矩阵;scale 向上取整保证 ≥220
        for text in ["a", "https://music.163.com/login?codekey=abcdef0123456789abcdef0123456789"] {
            let url = qr_data_url_default(text).expect("qr render");
            let b64 = url.trim_start_matches("data:image/png;base64,");
            let bytes = STANDARD.decode(b64).unwrap();
            let img = image::load_from_memory(&bytes).expect("decode png");
            assert!(img.width() >= 220, "width {} < 220", img.width());
            assert_eq!(img.width(), img.height());
        }
    }

    #[test]
    fn kugou_platform_normalization() {
        assert_eq!(normalize_kugou_platform(Some("concept")), "concept");
        assert_eq!(normalize_kugou_platform(Some("normal")), "normal");
        assert_eq!(normalize_kugou_platform(Some("bogus")), "normal");
        assert_eq!(normalize_kugou_platform(None), "normal");
    }
}
