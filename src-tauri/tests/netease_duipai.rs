//! NetEase 移植的交叉验证(对拍)+ 真机联调测试。
//!
//! - 对拍:向 esbuild 打包的 TS 原实现(`.w/nctest.cjs`,monkey-patch `crypto.randomInt`
//!   注入固定随机键 `AbCdEfGhIjKlMnOp`)喂固定输入,取其输出作断言向量,
//!   Rust 侧必须逐字节一致。
//! - 联调:`#[tokio::test]` 直连网易云(匿名访问)验证 search / get_song_url。
//!
//! 运行:`cargo test`(在 src-tauri/ 下)。
//! 向量采集脚本:`.w/capture.cjs`(输出即本文件常量)。

// importer.rs(api/mod.rs 的子模块)通过 crate::store 读登录态/写歌单;
// 测试二进制没有 tauri 上下文,用同一文件的最小实现满足符号解析。
#[path = "../src/store.rs"]
mod store;
#[path = "../src/api/mod.rs"]
mod api;

use std::collections::HashMap;

/// 网易云 -462 风控(外部因素)探测:命中时跳过依赖它的真机断言。
async fn netease_risk_guard() -> bool { netease::is_risk_control_active().await }

use api::netease;
use api::netease_crypto as crypto;
use serde_json::Value;

// ============================ 对拍向量(Node 原样输出) ============================

/// 注入的固定随机键(16 字节,均属 BASE62)。
const FIXED_KEY: &[u8; 16] = b"AbCdEfGhIjKlMnOp";

// --- weapi:JSON.stringify({ username: 'test' }) ---
const WEAPI_TEXT_1: &str = r#"{"username":"test"}"#;
const WEAPI_PARAMS_1: &str =
    "KpWYqHs4txT0or2V/78lbcwxtXDpHLkChAWqTVp96pgSpw8FHZFFvUeascF4SVPe";
const WEAPI_ENCKEY_1: &str = "aaed69aed9104b003aac024b0bd6db96a3c47226fe4b93ee57f8e4b49b7255a901e3cc4c675d1e358a8ceead84d1b0f079bfe02f10745216ed50961a5ebfd946c20f1698586a4d692ba4b932d1f0618f230d9b27ca10ee557ec9bab3d9cb8f14e2a97adbd67b237ec377f2375896f886bb86407acd611eb15aca2ea729902133";

// --- weapi:JSON.stringify({ s: '周杰伦', type: '1', limit: '30', offset: '0' }) ---
const WEAPI_TEXT_2: &str = r#"{"s":"周杰伦","type":"1","limit":"30","offset":"0"}"#;
const WEAPI_PARAMS_2: &str = "65EPoUwvaxtNEnZdETkrvkdCQXAOKAzESTZ/TtzefPIQ7kSsU7xWrk1KIPeoPl3PIK81iXp+34ScSRrVPQtigGhWZt54EoCkhbXvrOJg34XKfCviNZI6m9/7ZGN1/Xr0";

// --- eapi:/eapi/song/enhance/player/url/v1 + 歌曲地址载荷 ---
// (注意:URL 必须带 /eapi 前缀——与 netease.ts callEApi 传 reqUrl.pathname 一致,
//  内部 replace('/eapi','/api') 得到消息路径 /api/...。首批向量曾误用去前缀的
//  URL 捕获,导致 duipai_eapi 假失败;此处为修正后重捕获值。)
const EAPI_URL_1: &str = "/eapi/song/enhance/player/url/v1";
const EAPI_DATA_1: &str = r#"{"ids":"[347230]","level":"exhigh","encodeType":"flac"}"#;
const EAPI_PARAMS_1: &str = "FA90B329E9614F79E79598F37DC2EDB487F00D1BC4C9B24CD57E6C318B9073569338432CD7D98D1A3626E997A2C53121C461EE0E88D3D1BF3F42E78643807A299C2FC721B3DDEEEAF7AD2C922A208A3D3AF14D08BA832D5BE8390E493266BD176D25E1071E51EEF3361F325C78CC9F57CC9F1305547C4177643CE9AB0125E062BFDED0FBD74E2640F973BEEDA4AADC516AA3B102FBE7296AB0DB9EA5C46AD12B";

// --- eapi:/eapi/v3/song/detail(多块 + 内嵌转义引号) ---
const EAPI_URL_2: &str = "/eapi/v3/song/detail";
const EAPI_DATA_2: &str = r#"{"c":"[{\"id\":347230}]","ids":"[347230]"}"#;
const EAPI_PARAMS_2: &str = "11675D69CF25E0559750EF4BF81ECC680607C372872A3914F346ED123220A487F17612330D102063A0BD8603803A3567DBD5984148F4F29318B475B62F71BA40F4EEE87E86D1F8FA21ED9F9464D64A74ABC9924DED6D90AE0C4E2A957184D7448F4FE03096C5DF026D8186F72E01C9B692F24D510F859D5797FD4BAD4FF60F7C";

// --- linuxapi:JSON.stringify({ method, url, params }) ---
const LINUXAPI_DATA_1: &str = r#"{"method":"POST","url":"https://music.163.com/api/personalized/playlist","params":{"limit":"12","total":"true"}}"#;
const LINUXAPI_EPARAMS_1: &str = "a0d9583f4c5ff68de851d2893a49de98fafb24399f27b4f7e74c64b6fc49a965cfa972fa5ea3d6247cd6247c8198cb870fe2276e53578470393171c45c80e0447799be75f504ac4dc14fec6d6a27d82ca56f2cb78686061b0667860cb0c1904a0b02f06387dc052679c41453980fe87fe254137cd4dcfef7e51a9955d586b94f";

// --- md5Hex ---
const MD5_ABC: &str = "900150983cd24fb0d6963f7d28e17f72";
const MD5_CJK: &str = "e68d8d24fc32ac8d9afe236030134116"; // "周杰伦test"

// ============================ 对拍测试 ============================

#[test]
fn duipai_weapi_fixed_key() {
    let (params, enc_sec_key) = crypto::weapi(WEAPI_TEXT_1, Some(FIXED_KEY.as_slice()));
    assert_eq!(params, WEAPI_PARAMS_1, "weapi params (vector 1) mismatch");
    assert_eq!(enc_sec_key, WEAPI_ENCKEY_1, "weapi encSecKey (RSA) mismatch");

    let (params2, enc_sec_key2) = crypto::weapi(WEAPI_TEXT_2, Some(FIXED_KEY.as_slice()));
    assert_eq!(params2, WEAPI_PARAMS_2, "weapi params (vector 2, CJK) mismatch");
    // 同一固定键 → encSecKey 必然相同(TS 侧同样成立)
    assert_eq!(enc_sec_key2, WEAPI_ENCKEY_1, "weapi encSecKey (vector 2) mismatch");
}

#[test]
fn duipai_weapi_random_key_sanity() {
    // 随机键路径:结构完整性(params 可 base64 解码、encSecKey 为定长 hex)
    let (params, enc_sec_key) = crypto::weapi(WEAPI_TEXT_1, None);
    assert_ne!(params, WEAPI_PARAMS_1, "random key should differ from fixed vector");
    assert_eq!(enc_sec_key.len(), 256, "encSecKey must be 128 bytes hex");
    assert!(hex::decode(&enc_sec_key).is_ok());
    use base64::Engine as _;
    assert!(base64::engine::general_purpose::STANDARD.decode(&params).is_ok());
}

#[test]
fn duipai_eapi() {
    assert_eq!(crypto::eapi(EAPI_URL_1, EAPI_DATA_1), EAPI_PARAMS_1);
    assert_eq!(crypto::eapi(EAPI_URL_2, EAPI_DATA_2), EAPI_PARAMS_2);
}

#[test]
fn duipai_linuxapi() {
    assert_eq!(crypto::linuxapi(LINUXAPI_DATA_1), LINUXAPI_EPARAMS_1);
}

#[test]
fn duipai_md5() {
    assert_eq!(crypto::md5_hex("abc"), MD5_ABC);
    assert_eq!(crypto::md5_hex("周杰伦test"), MD5_CJK);
}

#[test]
fn duipai_random_secret_key_charset() {
    for _ in 0..8 {
        let key = crypto::random_secret_key();
        assert_eq!(key.len(), 16);
        assert!(
            key.bytes().all(|b| b.is_ascii_alphanumeric()),
            "random key must be BASE62: {key}"
        );
    }
}

// ============================ 真机联调(匿名) ============================

/// 触碰全局 cookie 状态的测试(联调 + cookie 断言)必须串行执行:
/// 进程内 COOKIES 是共享的全局状态(镜像 TS 模块级变量)。
static STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn code_of(json: &Value) -> i64 {
    json.get("code").and_then(Value::as_i64).unwrap_or(-1)
}

#[tokio::test]
async fn live_search_jay() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = netease::search("周杰伦", 0).await.expect("search request failed");
    assert_eq!(code_of(&json), 200, "search code != 200: {}", json);
    let songs = json
        .pointer("/result/songs")
        .and_then(Value::as_array)
        .expect("result.songs missing");
    assert!(!songs.is_empty(), "search returned no songs");
    let first = &songs[0];
    println!(
        "live_search_jay: first = {} / {} (id = {}), total = {}",
        first["name"],
        first["ar"][0]["name"],
        first["id"],
        json.pointer("/result/songCount").unwrap_or(&Value::Null)
    );
}

#[tokio::test]
async fn live_get_song_url_known_free_id() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 347230:已知可匿名播放的免费歌曲
    let json = netease::get_song_url(347230, netease::QUALITY_EXHIGH)
        .await
        .expect("get_song_url request failed");
    assert_eq!(code_of(&json), 200, "song url code != 200: {}", json);
    let url = json
        .pointer("/data/0/url")
        .and_then(Value::as_str)
        .expect("data[0].url missing");
    assert!(!url.is_empty(), "data[0].url is empty");
    println!(
        "live_get_song_url_known_free_id: type={} level={} url_prefix={}",
        json.pointer("/data/0/type").unwrap_or(&Value::Null),
        json.pointer("/data/0/level").unwrap_or(&Value::Null),
        url.chars().take(60).collect::<String>()
    );
}

#[tokio::test]
async fn live_search_then_song_url() {
    if netease_risk_guard().await { eprintln!("[skip] 网易云风控生效"); return; }
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 搜索 → 取第一条结果 → 拉播放地址(标准音质,匿名)
    let json = netease::search("周杰伦", 0).await.expect("search request failed");
    assert_eq!(code_of(&json), 200);
    let song_id = json
        .pointer("/result/songs/0/id")
        .and_then(Value::as_u64)
        .expect("first song id missing");
    let url_json = netease::get_song_url(song_id, netease::QUALITY_STANDARD)
        .await
        .expect("get_song_url request failed");
    assert_eq!(code_of(&url_json), 200, "song url code != 200: {}", url_json);
    let url = url_json
        .pointer("/data/0/url")
        .and_then(Value::as_str)
        .unwrap_or("");
    println!("live_search_then_song_url: id={song_id} has_url={}", !url.is_empty());
}

// ============================ cookie 状态 ============================

#[test]
fn cookie_state_defaults_and_accessors() {
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 首次访问种入 TS 207-226 的指纹 cookie
    let c = netease::cookies();
    assert_eq!(c.get("os").map(String::as_str), Some("pc"));
    assert_eq!(c.get("appver").map(String::as_str), Some("3.1.17.204416"));
    assert_eq!(
        c.get("osver").map(String::as_str),
        Some("Microsoft-Windows-10-Professional-build-19045-64bit")
    );
    assert_eq!(c.get("channel").map(String::as_str), Some("netease"));
    assert_eq!(c.get("deviceId").map(String::as_str).unwrap_or("").len(), 52);
    assert_eq!(c.get("WEVNSM").map(String::as_str), Some("1.0.0"));
    assert!(c.get("_ntes_nnid").map(String::as_str).unwrap_or("").contains(','));
    assert!(!netease::has_login(), "anonymous by default");

    // set_cookies 整体替换 + os/appver 缺省回填(TS setNeteaseCookies 语义)
    let mut injected: HashMap<String, String> = HashMap::new();
    injected.insert("MUSIC_U".to_string(), "test-cookie-value".to_string());
    netease::set_cookies(injected);
    let c = netease::cookies();
    assert_eq!(c.get("MUSIC_U").map(String::as_str), Some("test-cookie-value"));
    assert_eq!(c.get("os").map(String::as_str), Some("pc"));
    assert_eq!(c.get("appver").map(String::as_str), Some("8.10.35"));
    assert_eq!(c.len(), 3, "set_cookies must replace wholesale");
    assert!(netease::has_login());

    // 恢复匿名(与 live 测试已通过 STATE_LOCK 串行,互不干扰)
    netease::set_cookies(HashMap::new());
}
