//! 登录通道对拍 + 联调测试(P4 auth)。
//!
//! 分四组:
//!
//! 1. **酷狗 Bs 签名对拍**:向 esbuild 打包的 TS 原实现(`.w/kglogin.cjs`)喂固定参数,
//!    取 `webSign()` 输出作断言向量,Rust [`kugou_login::web_sign`] 必须逐字节一致。
//!    向量采集脚本:`.w/auth_capture.cjs`(固定 `Date.now`/`Math.random` 后运行)。
//! 2. **网易云设备指纹对拍**:`cloudmusicDllEncodeId`(deviceId XOR + md5-base64)与
//!    `buildRiskCookies`(固定随机值)的输出,与同一脚本捕获的 TS 结果逐字节一致。
//! 3. **凭据存储往返**:keyring set → get → delete;测试环境不可用时优雅跳过。
//! 4. **真机二维码**:三平台 QR 起(不轮询、不登录),断言返回的 `imageDataUrl`
//!    以 `data:image/png;base64,` 开头且 key 非空。
//!
//! 运行:`cargo test --test auth_duipai`(在 src-tauri/ 下)。
//!
//! 说明:测试 crate 用 `#[path]` 直接 include 源文件,因此需要为 `api` 里
//! `crate::store` 的引用提供同名模块。store 用真实实现(登录落库路径要跑真实代码);
//! 头像代理等原先依赖 `media::protocol` 的部分已在 `api::auth::cover_proxy_url`
//! 自带实现,api 层不再依赖 media。

// 真实 store(登录落库、kugouMid 生成都要走它)
#[path = "../src/store.rs"]
mod store;

#[path = "../src/api/mod.rs"]
mod api;

use std::collections::HashMap;
use std::sync::Mutex;

use api::{auth, bilibili, kugou_login, netease, secrets};
use serde_json::Value;

/// 全局状态串行锁:store 与 netease 的内存 cookie 都是模块级单例,
/// 并发测试会互相污染(与 `netease_duipai.rs` 同样的处理)。
static STATE_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ============================ 对拍向量(TS 原样输出) ============================

/// TS 采集时固定的 `Date.now()`。
const FIXED_NOW_MS: u128 = 1_730_000_000_000;

/// --- 酷狗 Bs 签名 case 1:create(生成二维码) ---
const KG_CREATE_PARAMS: &[(&str, &str)] = &[
    ("dfid", "-"),
    ("mid", "123456789012345678901234567890123456789"),
    ("uuid", "123456789012345678901234567890123456789"),
    ("clientver", "11440"),
    ("clienttime", "1730000000"),
    ("appid", "1001"),
    ("type", "1"),
    ("plat", "4"),
    (
        "qrcode_txt",
        "https://h5.kugou.com/apps/loginQRCode/html/index.html?appid=3116&",
    ),
    ("srcappid", "2919"),
];
const KG_CREATE_SIGN: &str = "dc2d88ffbc116722083115460b5b147a";

/// --- 酷狗 Bs 签名 case 2:poll(轮询扫码状态) ---
const KG_POLL_PARAMS: &[(&str, &str)] = &[
    ("dfid", "-"),
    ("mid", "987654321098765432109876543210987654321"),
    ("uuid", "987654321098765432109876543210987654321"),
    ("clientver", "11440"),
    ("clienttime", "1730000000"),
    ("plat", "4"),
    ("appid", "3116"),
    ("srcappid", "2919"),
    ("qrcode", "ABCDEF0123456789ABCDEF0123456789"),
];
const KG_POLL_SIGN: &str = "19b8d8000a8142389195ae16dad912ef";

/// --- 酷狗 Bs 签名 case 3:边界(空值 / 含 '=' / 非 ASCII / 连字符键) ---
const KG_TRICKY_PARAMS: &[(&str, &str)] = &[
    ("b", "x=y"),
    ("a", ""),
    ("k-2", "中文值"),
    ("z", "-1"),
];
const KG_TRICKY_SIGN: &str = "ed9926c8c75585b5ffc2b28fae21c563";

/// --- 网易云 deviceId 签名(XOR + md5-base64) ---
const NE_DLL_CASES: &[(&str, &str)] = &[
    (
        "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123",
        "XkjHsj9vyWq5Q47Buv2Ucg==",
    ),
    (
        "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF",
        "GrKeeseCC7ec5ZiNfN/xtQ==",
    ),
    (
        "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCD",
        "S8IVVikK3rr/3RHvqLufIw==",
    ),
];

/// --- 网易云 buildRiskCookies(固定随机源;键序即 TS 对象字面量序) ---
const NE_RISK_VECTOR: &[(&str, &str)] = &[
    ("os", "pc"),
    ("appver", "3.1.17.204416"),
    (
        "osver",
        "Microsoft-Windows-10-Professional-build-19045-64bit",
    ),
    ("channel", "netease"),
    (
        "deviceId",
        "1FF3EC45355A9D44624599DEC272B2276B4A2792BC201B87A407",
    ),
    ("_ntes_nuid", "df8eb402fbb3772a5251c260a06a99b1"),
    (
        "_ntes_nnid",
        "df8eb402fbb3772a5251c260a06a99b1,1730000000000",
    ),
    ("WNMCID", "wogisb.1730000000000.01.0"),
    ("WEVNSM", "1.0.0"),
    ("NMTID", "7740d5d0ea788686e40441164b2b6da2"),
];

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

// ============================ 1. 酷狗 Bs 签名对拍 ============================

#[test]
fn duipai_kugou_bs_sign_create() {
    assert_eq!(
        kugou_login::web_sign(&pairs(KG_CREATE_PARAMS)),
        KG_CREATE_SIGN,
        "kugou create 二维码 Bs 签名与 TS 不一致"
    );
}

#[test]
fn duipai_kugou_bs_sign_poll() {
    assert_eq!(
        kugou_login::web_sign(&pairs(KG_POLL_PARAMS)),
        KG_POLL_SIGN,
        "kugou poll Bs 签名与 TS 不一致"
    );
}

#[test]
fn duipai_kugou_bs_sign_tricky_values() {
    assert_eq!(
        kugou_login::web_sign(&pairs(KG_TRICKY_PARAMS)),
        KG_TRICKY_SIGN,
        "kugou Bs 签名边界用例与 TS 不一致(空值/含=/非 ASCII/连字符键)"
    );
}

#[test]
fn kugou_sign_is_key_order_independent() {
    // TS 先拼 "k=v" 再整串排序 ⇒ 参数输入顺序不影响签名
    let mut reversed: Vec<(&str, &str)> = KG_CREATE_PARAMS.to_vec();
    reversed.reverse();
    assert_eq!(
        kugou_login::web_sign(&pairs(&reversed)),
        KG_CREATE_SIGN,
        "签名不应依赖参数传入顺序"
    );
}

// ============================ 2. 网易云设备指纹对拍 ============================

#[test]
fn duipai_netease_cloudmusic_dll_encode_id() {
    for (device_id, expected) in NE_DLL_CASES {
        assert_eq!(
            netease::cloudmusic_dll_encode_id(device_id),
            *expected,
            "cloudmusicDllEncodeId({device_id}) 与 TS 不一致"
        );
    }
}

#[test]
fn duipai_netease_build_risk_cookies_fixed_random() {
    // 用 TS 采集时的同一组随机值重建,必须逐字段一致
    let got: Vec<(String, String)> = netease::build_risk_cookies_with(
        "1FF3EC45355A9D44624599DEC272B2276B4A2792BC201B87A407",
        "df8eb402fbb3772a5251c260a06a99b1",
        FIXED_NOW_MS,
        "wogisb",
        "7740d5d0ea788686e40441164b2b6da2",
    );
    let want: Vec<(String, String)> = pairs(NE_RISK_VECTOR);
    assert_eq!(got, want, "buildRiskCookies 输出与 TS 不一致");
}

#[test]
fn netease_build_risk_cookies_shape() {
    let _g = lock();
    let map = netease::build_risk_cookies();
    assert_eq!(map.len(), 10, "指纹 cookie 字段数应与 TS 一致");
    for (k, _) in NE_RISK_VECTOR {
        assert!(map.contains_key(*k), "缺少字段 {k}");
    }
    let device_id = map.get("deviceId").expect("deviceId");
    assert_eq!(device_id.len(), 52, "deviceId 应为 52 位");
    assert!(
        device_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b)),
        "deviceId 应是大写十六进制"
    );
    let nnid = map.get("_ntes_nnid").expect("_ntes_nnid");
    let (nuid, ts) = nnid.rsplit_once(',').expect("_ntes_nnid 应含逗号");
    assert_eq!(nuid.len(), 32);
    assert!(ts.bytes().all(|b| b.is_ascii_digit()));
    let wnmcid = map.get("WNMCID").expect("WNMCID");
    let parts: Vec<&str> = wnmcid.split('.').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(parts[0].len(), 6);
    assert_eq!((parts[1], parts[2], parts[3]), (ts, "01", "0"));
}

// ============================ 3. 凭据存储(keyring)往返 ============================

#[test]
fn secrets_roundtrip_or_skip() {
    if !secrets::is_available() {
        eprintln!("SKIP: 系统凭据管理器不可用(无法测试 set/get/delete 往返)");
        return;
    }
    let key = "test:auth_duipai:roundtrip";
    let value = "SESSDATA=abc123; bili_jct=def456; 中文=值";

    assert!(secrets::set_secret(key, value), "set_secret 失败");
    assert_eq!(
        secrets::get_secret(key).as_deref(),
        Some(value),
        "get_secret 返回值与写入不一致"
    );
    // 覆盖写
    assert!(secrets::set_secret(key, "overwritten"));
    assert_eq!(secrets::get_secret(key).as_deref(), Some("overwritten"));
    // 删除
    assert!(secrets::delete_secret(key), "delete_secret 失败");
    assert_eq!(secrets::get_secret(key), None, "删除后仍能读到");
    // 幂等删除
    assert!(secrets::delete_secret(key), "重复删除应成功");
}

#[test]
fn secrets_service_name_is_bilimusic() {
    // 与 Electron userData 目录名一致;改动会导致老用户凭据找不到
    assert_eq!(secrets::SERVICE, "BiliMusic");
    assert_eq!(secrets::LEGACY_PREFIX, "legacy:");
    assert_eq!(secrets::LEGACY_FIELDS.len(), 4);
}

#[test]
fn legacy_migration_is_noop_without_enc_fields() {
    let _g = lock();
    let report = secrets::migrate_legacy_enc_fields();
    assert!(
        report.is_empty(),
        "空 library.json 不应触发迁移: {:?}",
        report
    );
}

/// Electron 用户升级路径的端到端验证:library.json 里带 `enc:` 密文时,
/// 迁移必须把密文原样搬进凭据管理器并删除 library.json 字段(不尝试解密)。
///
/// 注意:`store::init` 的 DATA_DIR 是进程级 OnceLock,本测试是唯一会初始化 store 的
/// 用例,其余用例都用未初始化的空 store(读到的仍是 empty_data)。为防并行,
/// 全程持 STATE_LOCK。
#[test]
fn legacy_migration_moves_dpapi_blobs_verbatim() {
    if !secrets::is_available() {
        eprintln!("SKIP: 凭据管理器不可用,迁移无法验证");
        return;
    }
    let _g = lock();
    let dir = std::env::temp_dir().join(format!(
        "bilimusic-auth-duipai-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("library.json");
    // 伪造 Electron 存档:两个明文结构字段 + 四个 enc:* DPAPI 密文
    let blob_bili = "enc:RFNJTXBsYWNlaG9sZGVyQklMSQ==";
    let blob_ne = "enc:RFNJTXBsYWNlaG9sZGVyTkU=";
    let blob_qq = "enc:RFNJTXBsYWNlaG9sZGVyUVE=";
    let blob_kg = "enc:RFNJTXBsYWNlaG9sZGVyS0c=";
    let seed = serde_json::json!({
        "settings": { "kugouMid": "123456789", "songRecognizeTokenEnc": "enc:RFNJTXJlY29nbml6ZQ==" },
        "biliCookie": "",
        "biliCookieEnc": blob_bili,
        "neteaseCookiesEnc": blob_ne,
        "qqAuthEnc": blob_qq,
        "kugouTokensEnc": blob_kg,
        "songs": {},
    });
    std::fs::write(&path, serde_json::to_string(&seed).unwrap()).expect("write seed");

    store::init(dir.clone()).expect("store init");

    // 兼容 Electron 同时写了明文字段的情况:迁移只搬 enc 字段,不碰明文
    assert_eq!(
        store::get_library()
            .get("biliCookieEnc")
            .and_then(Value::as_str),
        Some(blob_bili),
        "初始化后 enc 字段应还在"
    );

    let report = secrets::migrate_legacy_enc_fields();
    assert_eq!(report.kept_in_file, Vec::<String>::new(), "不应有字段滞留");
    let mut moved = report.moved.clone();
    moved.sort();
    assert_eq!(
        moved,
        vec![
            "biliCookieEnc",
            "kugouTokensEnc",
            "neteaseCookiesEnc",
            "qqAuthEnc",
            "songRecognizeTokenEnc",
        ],
        "四个 enc 字段 + settings.songRecognizeTokenEnc 都应被搬走"
    );

    // 凭据管理器里能原样读回(含 enc: 前缀,未被解密/改写)
    assert_eq!(
        secrets::get_secret("legacy:biliCookieEnc").as_deref(),
        Some(blob_bili)
    );
    assert_eq!(
        secrets::get_secret("legacy:neteaseCookiesEnc").as_deref(),
        Some(blob_ne)
    );
    assert_eq!(secrets::get_secret("legacy:qqAuthEnc").as_deref(), Some(blob_qq));
    assert_eq!(
        secrets::get_secret("legacy:kugouTokensEnc").as_deref(),
        Some(blob_kg)
    );

    // library.json 里字段已删除并落盘
    let persisted: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read library")).expect("json");
    for field in secrets::LEGACY_FIELDS {
        assert!(
            persisted.get(field).is_none(),
            "{field} 应从 library.json 删除: {persisted}"
        );
    }
    assert!(
        persisted
            .pointer("/settings/songRecognizeTokenEnc")
            .is_none(),
        "settings.songRecognizeTokenEnc 应被删除: {persisted}"
    );

    // 幂等:再跑一次不再搬运
    let again = secrets::migrate_legacy_enc_fields();
    assert!(again.is_empty(), "重复迁移应无操作: {again:?}");

    // 清理凭据条目与临时目录
    for field in secrets::LEGACY_FIELDS {
        secrets::delete_secret(&format!("legacy:{field}"));
    }
    secrets::delete_secret(&format!("legacy:{}", secrets::LEGACY_SETTINGS_FIELD));
    let _ = std::fs::remove_dir_all(&dir);
}

// ============================ 3b. B 站粘贴 cookie 解析(纯函数) ============================

#[test]
fn parse_bili_cookie_plain() {
    let parsed =
        bilibili::parse_bili_cookie_string("SESSDATA=abc%2C123; bili_jct=xyz; DedeUserID=42")
            .expect("应解析成功");
    assert!(parsed.contains("SESSDATA=abc%2C123"));
    assert!(parsed.contains("bili_jct=xyz"));
    assert!(parsed.contains("DedeUserID=42"));
    // 顺序保持输入顺序
    assert!(parsed.starts_with("SESSDATA="));
}

#[test]
fn parse_bili_cookie_from_browser_json() {
    let raw = r#"[{"name":"SESSDATA","value":"tok"},{"name":"DedeUserID","value":"7"},{"name":"bili_jct","value":"j"}]"#;
    let parsed = bilibili::parse_bili_cookie_string(raw).expect("JSON 片段应解析成功");
    assert_eq!(parsed, "SESSDATA=tok; DedeUserID=7; bili_jct=j");
}

#[test]
fn parse_bili_cookie_multiline_and_prefix() {
    let raw = "Cookie: SESSDATA=abc;\r\nbili_jct=def;\r\nDedeUserID=9;";
    let parsed = bilibili::parse_bili_cookie_string(raw).expect("多行应解析成功");
    assert_eq!(parsed, "SESSDATA=abc; bili_jct=def; DedeUserID=9");
}

#[test]
fn parse_bili_cookie_requires_sessdata() {
    assert!(bilibili::parse_bili_cookie_string("bili_jct=x").is_none());
    assert!(bilibili::parse_bili_cookie_string("").is_none());
    assert!(bilibili::parse_bili_cookie_string("   ").is_none());
    // 只给 SESSDATA 时补空 DedeUserID
    let parsed = bilibili::parse_bili_cookie_string("SESSDATA=only").expect("应解析成功");
    assert_eq!(parsed, "SESSDATA=only; DedeUserID=");
}

// ============================ 4. 真机二维码联调 ============================

fn assert_qr_payload(json: &Value, platform: &str) {
    assert!(!json.is_null(), "{platform} QR 返回 null");
    let image = json
        .get("imageDataUrl")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{platform} QR 缺少 imageDataUrl: {json}"));
    assert!(
        image.starts_with("data:image/png;base64,"),
        "{platform} imageDataUrl 前缀不对: {}",
        image.chars().take(40).collect::<String>()
    );
    // base64 负载应能解码成 PNG(魔数 \x89PNG)
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let bytes = STANDARD
        .decode(image.trim_start_matches("data:image/png;base64,"))
        .unwrap_or_else(|e| panic!("{platform} base64 解码失败: {e}"));
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "{platform} 不是 PNG");
    let key = json
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{platform} QR 缺少 key: {json}"));
    assert!(!key.is_empty(), "{platform} key 为空");
    println!(
        "{platform} QR ok: key={} png_bytes={}",
        &key.chars().take(8).collect::<String>(),
        bytes.len()
    );
}

#[tokio::test]
async fn live_qr_netease() {
    let _g = lock();
    let json = auth::ne_qr_start().await;
    assert_qr_payload(&json, "netease");
}

#[tokio::test]
async fn live_qr_bilibili() {
    let _g = lock();
    let json = auth::bili_qr_start().await;
    assert_qr_payload(&json, "bilibili");
}

#[tokio::test]
async fn live_qr_kugou() {
    let _g = lock();
    let json = auth::kg_qr_start("normal").await;
    assert_qr_payload(&json, "kugou");
}

// ============================ 5. 登录编排水位(不打真实凭据) ============================

#[test]
fn web_login_channels_are_implemented() {
    // 内嵌登录窗已接入(`crate::weblogin`):bili/ne/qq 三条通道都走
    // WebView2 CookieManager 采集 HttpOnly cookie,不再返回「待接入」占位。
    //
    // 这里只能做静态断言(真正的窗口行为要 GUI 环境,见 .w/ 下的 CDP 脚本):
    // 确认占位常量已从 auth 模块移除,避免有人误以为还是壳子。
    let src = include_str!("../src/api/auth.rs");
    assert!(
        !src.contains("WEB_LOGIN_PENDING"),
        "auth.rs 不应再有「待接入」占位"
    );
    assert!(
        include_str!("../src/commands.rs").contains("weblogin::bili_login"),
        "auth:biliWebLogin 必须接到 weblogin"
    );
    assert!(
        include_str!("../src/commands.rs").contains("weblogin::netease_login"),
        "auth:neWebLogin 必须接到 weblogin"
    );
    assert!(
        include_str!("../src/commands.rs").contains("weblogin::qq_login"),
        "auth:qqWebLogin 必须接到 weblogin"
    );
}

#[test]
fn netease_qr_state_mapping() {
    // qrStateFromJson 的五个分支与 TS 文案一致
    let cases = [
        (serde_json::json!({"code": 801}), "waiting", "等待扫码..."),
        (
            serde_json::json!({"code": 802}),
            "scanned",
            "已扫描,请在手机上确认",
        ),
        (serde_json::json!({"code": 803}), "ok", "登录成功"),
        (serde_json::json!({"code": 800}), "expired", "二维码已过期"),
        (
            serde_json::json!({"code": -462, "message": "需要验证"}),
            "error",
            "需要验证",
        ),
        (serde_json::json!({"code": 999}), "error", "状态: 999"),
    ];
    for (json, status, message) in cases {
        let (got_status, got_message) = netease::qr_state_from_json(&json);
        assert_eq!(got_status, status, "status mismatch for {json}");
        assert_eq!(got_message, message, "message mismatch for {json}");
    }
}

#[test]
fn kugou_qr_status_json_shape() {
    let st = kugou_login::KugouQrStatus {
        status: "ok",
        message: "登录成功".to_string(),
        token: Some("t".into()),
        userid: Some("1".into()),
        vip_type: Some("1".into()),
        vip_token: Some("v".into()),
    };
    let json = st.to_json();
    assert_eq!(json.get("status").and_then(Value::as_str), Some("ok"));
    assert_eq!(json.get("message").and_then(Value::as_str), Some("登录成功"));
    // 凭据不应出现在 IPC 形状里(commands 层只转发 status/message)
    assert!(json.get("token").is_none());
}

#[test]
fn cookie_map_roundtrip_through_secrets_helpers() {
    if !secrets::is_available() {
        eprintln!("SKIP: 凭据管理器不可用");
        return;
    }
    let _g = lock();
    let mut cookies = HashMap::new();
    cookies.insert("MUSIC_U".to_string(), "u-123".to_string());
    cookies.insert("__csrf".to_string(), "c-456".to_string());
    secrets::save_netease_cookies(&cookies);
    let loaded = secrets::load_netease_cookies();
    assert_eq!(loaded.get("MUSIC_U").map(String::as_str), Some("u-123"));
    assert_eq!(loaded.get("__csrf").map(String::as_str), Some("c-456"));
    // 空 map = 登出,条目不残留
    secrets::save_netease_cookies(&HashMap::new());
    assert!(secrets::load_netease_cookies().is_empty());
}
