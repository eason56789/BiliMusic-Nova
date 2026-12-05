//! 汽水音乐(字节 / 抖音 "Luna" 车机协议)Rust 移植。
//!
//! 源:`node_modules/qishui-music-api/src/{protocol,auth,client,api,catalog,playback,feed,library}.cjs`
//! (上游 `qishui-music-api@0.2.2`,移植自 folia,AGPL-3.0)。消费侧:`src/main/api/qishui.ts`
//! 与 `src/main/audio.ts` 的 QISHUI 分支(564-573)。IPC 形状见 `src/main/ipc.ts` 的
//! `qishui:*` handler(1809-1871)。
//!
//! 结构:
//! - [`create_qishui_device_id`] / [`is_qishui_device_id`] / [`qishui_params`]
//! - [`create_qishui_guard`] / [`qishui_guard_headers`] / [`read_qishui_guard`] —— 车机
//!   ticket-guard 授权(每次登录现生成 P-256 密钥 + PKCS#10 CSR,绝不复用客户端身份)
//! - [`QishuiApi`]:client / auth / catalog / feed / library / playback 全量端点;
//!   [`QishuiApi::request`] 即 npm 包的 `api.request` 白名单分发(返回 `{ok,data}` /
//!   `{ok,error}` JSON,与 `QishuiBridgeResult` 逐字段一致)
//! - qishui.ts 的实体归一化:[`song_from_qishui`] / [`playlist_from_qishui`] +
//!   [`search_songs`] / [`get_playlist_tracks`] / [`get_account`] / [`get_audio_url`] /
//!   [`get_user_playlists`] / [`import_playlist_tracks`] / [`search_suggest`] / [`get_lyrics`]
//!
//! 与 Node 的差异(不影响协议字节):
//! - `node:crypto` 由 `p256` + `sha2`(RustCrypto)承担;CSR 的 DER 仍手工拼装,长度编码
//!   与 protocol.cjs 的 `der()` 逐字节一致。
//! - npm 包用 promise 缓存共享 client token;这里用 `tokio::sync::Mutex` 槽位串行化首次获取,
//!   并保留 28001008 过期重试一次(仅 [`RETRYABLE_READS`])。
//! - 歌单游标缓存(TS 5 分钟 TTL / 32 个歌单)用 arena(节点 + 父指针)表达 linked lineage。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use rand::RngCore;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::http::cover_proxy_url;

// ============================ 常量(protocol.cjs) ============================

/// 车机 SDK UA(`QISHUI_UA`)。
pub const QISHUI_UA: &str = "LunaOpenSDK/1.0.10";
/// `/api/luna/v1/platform`(`QISHUI_PREFIX`)。
pub const QISHUI_PREFIX: &str = "/api/luna/v1/platform";
/// 扫码授权 client_key(`QISHUI_CLIENT_KEY`)。
pub const QISHUI_CLIENT_KEY: &str = "aw4bbxfujo741d09";

/// `QISHUI_COMMON`(顺序即查询串顺序,不可调整)。
pub const QISHUI_COMMON: [(&str, &str); 18] = [
    ("aid", "765213"),
    ("app_id", "765213"),
    ("app_name", "byte_autoservice_lite"),
    ("version_code", "100010"),
    ("version_name", "1.0.10"),
    ("channel", "bydSong"),
    ("sdk_aid", "753999"),
    ("caller_name", "luna_open_sdk"),
    ("sdk_version_code", "100000100"),
    ("sdk_version_name", "0.0.1"),
    ("sdk_channel", "Test"),
    ("vehicle_type", "BYD"),
    ("device_brand", "BYD"),
    ("device_type", "BYD"),
    ("device_platform", "android"),
    ("resolution", "1920x1080"),
    ("os_version", "13"),
    ("ac", "wifi"),
];

/// 登录态失效的上游错误码(`AUTH_CODES`)。
const AUTH_CODES: [i64; 4] = [28001003, 28001007, 28001008, 10007];

/// 仅已知只读端点允许因 token 过期重放一次(`RETRYABLE_READS`)。
const RETRYABLE_READS: [&str; 8] = [
    "/search/",
    "/playlist/detail/",
    "/media/mget/",
    "/media/mcheck/",
    "/artist/detail/",
    "/artist/tracks/",
    "/feed/mode/",
    "/feed/song-tab/",
];

/// 可信媒体 CDN 主机(`HOSTS`)。
const MEDIA_HOSTS: [&str; 19] = [
    "365yg.com",
    "douyinvod.com",
    "douyinscdn.com",
    "bytefcdn.com",
    "bytecdn.cn",
    "byteicdn.com",
    "ibytedtos.com",
    "pstatp.com",
    "snssdk.com",
    "bytedance.com",
    "bytetos.com",
    "volcvideo.com",
    "volccdn.com",
    "volces.com",
    "volcengineapi.com",
    "douyin.com",
    "qishui.com",
    "zijieapi.com",
    "zjcdn.com",
];

/// 白名单操作(`QISHUI_OPERATIONS`,共 25 个)。
pub const QISHUI_OPERATIONS: [&str; 25] = [
    "login_status",
    "logout",
    "login_qr_key",
    "login_qr_create",
    "login_qr_check",
    "login_qr_cancel",
    "search",
    "search_playlists",
    "song_detail",
    "audio",
    "lyrics",
    "user_playlists",
    "playlist_detail",
    "playlist_tracks",
    "artist_detail",
    "artist_songs",
    "feed",
    "feed_modes",
    "liked_songs",
    "like_song",
    "playlist_add_tracks",
    "playlist_remove_tracks",
    "recent_played",
    "check_tracks",
    "dislike_song",
];

/// 是否白名单操作(`qishui.ts` `isQishuiOperation`)。
pub fn is_qishui_operation(operation: &str) -> bool {
    QISHUI_OPERATIONS.contains(&operation)
}

// ============================ JS 语义小工具 ============================

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn now_secs() -> u64 {
    now_ms() as u64 / 1000
}

/// `undefined`/`null` 视作缺失。
fn is_nullish(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}

/// JS `Number(x)`。
fn js_num(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Some(Value::Array(_)) | Some(Value::Object(_)) => f64::NAN,
    }
}

/// JS 真值(`!!x`)。
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(_) => true,
    }
}

/// `Number.isSafeInteger`(不做类型强转:非 number 一律 false)。
fn is_safe_integer_value(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Number(n)) => is_safe_int(n.as_f64().unwrap_or(f64::NAN)),
        _ => false,
    }
}

fn is_safe_int(f: f64) -> bool {
    f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0
}

/// JS `String(x)`(null/undefined → `''`)。
fn js_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                n.as_f64().map(|f| f.to_string()).unwrap_or_default()
            }
        }
        Some(Value::Array(_)) | Some(Value::Object(_)) => String::new(),
    }
}

/// `rec(raw)`:`raw && typeof raw === 'object' && !Array.isArray(raw)`。
fn rec(v: &Value) -> &Value {
    match v {
        Value::Object(_) => v,
        _ => &Value::Null,
    }
}

/// `rec(v).get(key)`(对象外一律 None)。
fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key)
}

/// 取嵌套字段:`a.b.c`(任一非对象 → None)。
fn path<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for key in keys {
        cur = cur.get(*key)?;
    }
    Some(cur)
}

/// `?.` 链后取对象字段:`v.a?.b`(中间是 null/非对象 → None)。
fn soft<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(|x| x.get(key))
}

/// URLSearchParams 的组件编码(application/x-www-form-urlencoded):
/// 仅 `A-Za-z0-9*-._` 不转义,空格 → `+`,其余 UTF-8 字节 `%XX`(大写)。
pub fn url_search_encode(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// 16 字节随机数的 UUID v4 字符串(`crypto.randomUUID()`)。
pub fn random_uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

// ============================ device id(protocol.cjs 4-6) ============================

/// `isQishuiDeviceId`:`^\d{19}$`。
pub fn is_qishui_device_id(value: &str) -> bool {
    value.len() == 19 && value.bytes().all(|b| b.is_ascii_digit())
}

/// `createQishuiDeviceId`:`randomBytes(8).readBigUInt64BE() % 9e18 + 1e18`。
///
/// 结果恒为 19 位十进制(区间 `[1e18, 1e19)`)。
pub fn create_qishui_device_id() -> String {
    let mut b = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut b);
    let value = u64::from_be_bytes(b);
    (value % 9_000_000_000_000_000_000 + 1_000_000_000_000_000_000).to_string()
}

/// `isAccountId`:非空、≤512、不含空白/控制字符。
pub fn is_account_id(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 512
        && !value
            .chars()
            .any(|c| c.is_whitespace() || (c as u32) < 0x20 || c as u32 == 0x7f)
}

// ============================ qishuiParams(protocol.cjs 30-40) ============================

/// 固定 `_timestamp` / `_nonce` 的查询串(对拍用)。
pub fn qishui_params_at(device_id: &str, timestamp: u64, nonce: u16) -> String {
    let mut pairs: Vec<(String, String)> = QISHUI_COMMON
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    for key in ["device_id", "did", "iid"] {
        pairs.push((key.to_string(), device_id.to_string()));
    }
    pairs.push(("vehicle_id".into(), format!("qishui-{device_id}")));
    pairs.push(("_timestamp".into(), timestamp.to_string()));
    pairs.push(("_nonce".into(), nonce.to_string()));
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", url_search_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `qishuiParams(deviceId)`(当前时间 + 随机 u16 nonce)。
pub fn qishui_params(device_id: &str) -> String {
    let mut nb = [0u8; 2];
    rand::rngs::OsRng.fill_bytes(&mut nb);
    qishui_params_at(device_id, now_secs(), u16::from_be_bytes(nb))
}

// ============================ DER + ticket-guard(protocol.cjs 41-107) ============================

/// 等价的 `der(tag, ...values)`:短长度 1 字节;<256 → `0x81,len`;否则 `0x82,hi,lo`。
///
/// 与 Node 实现逐字节一致(含 ≥65536 时截断为 `0x82` 两字节长度,与 `value.length >> 8`/
/// `& 255` 的位运算语义相同)。
pub fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let value: Vec<u8> = parts.concat();
    let n = value.len();
    let mut out = Vec::with_capacity(n + 4);
    out.push(tag);
    if n < 128 {
        out.push(n as u8);
    } else if n < 256 {
        out.push(0x81);
        out.push(n as u8);
    } else {
        // `value.length >> 8` / `value.length & 255`:JS 位运算取低 32 位 → 这里取 (n>>8)&0xff
        out.push(0x82);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    out.extend_from_slice(&value);
    out
}

/// 一次性的 ticket-guard 身份(登录时现生成)。
pub struct QishuiGuard {
    /// PKCS#8 PEM 私钥(`-----BEGIN PRIVATE KEY-----`;会话里原样存 `guardKey`)。
    pub guard_key: String,
    /// PEM 文本再做 base64 的 CSR(作为 `bd-ticket-guard-client-csr` 头)。
    pub csr: String,
}

fn pem_wrap(label: &str, der_bytes: &[u8]) -> String {
    let b64 = B64.encode(der_bytes);
    let mut out = format!("-----BEGIN {label}-----\n");
    let bytes = b64.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let end = (i + 64).min(bytes.len());
        out.push_str(std::str::from_utf8(&bytes[i..end]).unwrap_or(""));
        out.push('\n');
        i = end;
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn decode_b64_std(s: &str) -> Option<Vec<u8>> {
    B64.decode(s.trim()).ok()
}

/// `createQishuiGuard()`:生成 P-256 密钥对,按 protocol.cjs 的 DER 结构构造 PKCS#10 CSR。
///
/// 结构(逐字节):
/// ```text
/// subject   = SEQ[ SET[ SEQ[ OID 2.5.4.3,  UTF8String "bd-ticket-guard" ] ],
///                 SET[ SEQ[ OID 2.5.4.11, UTF8String "" ] ],
///                 SET[ SEQ[ OID 2.5.4.10, UTF8String "" ] ] ]
/// info      = SEQ[ INTEGER 0, subject, SPKI, [0] {} ]
/// algorithm = SEQ[ OID 1.2.840.10045.4.3.2 ]   (ecdsa-with-SHA256)
/// request   = SEQ[ info, algorithm, BIT STRING { 0x00 || DER-ECDSA-SHA256(info) } ]
/// ```
pub fn create_qishui_guard() -> Result<QishuiGuard, String> {
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;
    use p256::pkcs8::{EncodePrivateKey, LineEnding};

    let signing_key = SigningKey::random(&mut rand::rngs::OsRng);

    let attr = |oid_last: u8, value: &[u8]| -> Vec<u8> {
        let oid = der(0x06, &[&[0x55, 0x04, oid_last]]);
        let val = der(0x0c, &[value]);
        der(0x31, &[&der(0x30, &[&oid, &val])])
    };
    let subject = der(
        0x30,
        &[
            &attr(3, b"bd-ticket-guard"),
            &attr(11, b""),
            &attr(10, b""),
        ],
    );

    let verifying_key = p256::ecdsa::VerifyingKey::from(&signing_key);
    let spki_der = {
        use p256::pkcs8::EncodePublicKey;
        verifying_key
            .to_public_key_der()
            .map_err(|e| format!("spki: {e}"))?
            .as_bytes()
            .to_vec()
    };

    let info = der(
        0x30,
        &[
            &der(0x02, &[&[0u8]]),
            &subject,
            &spki_der,
            &der(0xa0, &[]),
        ],
    );

    // OID 1.2.840.10045.4.3.2 = 2a 86 48 ce 3d 04 03 02
    let algorithm = der(0x30, &[&der(0x06, &[&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]])]);

    // Node crypto.sign('sha256', data, key) → ECDSA-SHA256,DER 编码(r,s)
    let signature: p256::ecdsa::Signature = signing_key.sign(&info);
    let sig_bytes = signature.to_der();
    let mut bitstring = vec![0u8];
    bitstring.extend_from_slice(sig_bytes.as_bytes());

    let request = der(
        0x30,
        &[&info, &algorithm, &der(0x03, &[&bitstring])],
    );

    let pem = pem_wrap("CERTIFICATE REQUEST", &request);
    let guard_key = signing_key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| format!("pkcs8: {e}"))?
        .to_string();

    Ok(QishuiGuard {
        guard_key,
        csr: B64.encode(pem.as_bytes()),
    })
}

/// 授权凭据(会话里的 ticket / guardKey / guardCert / guardTsSign 等)。
#[derive(Clone, Debug, Default)]
pub struct QishuiCredential {
    pub ticket: String,
    pub guard_key: String,
    pub guard_cert: String,
    pub guard_ts_sign: String,
}

/// `qishuiGuardHeaders(credential, path)`。
///
/// `bd-ticket-guard-client-data` = base64(JSON{ts_sign, req_content, req_sign, timestamp}),
/// 其中 `req_sign = base64(ECDSA-SHA256("ticket=…&path=/api/luna/v1/platform…&timestamp=…"))`。
pub fn qishui_guard_headers(
    credential: &QishuiCredential,
    path: &str,
) -> Result<HeaderMap, QishuiError> {
    for (key, value) in [
        ("ticket", &credential.ticket),
        ("guardKey", &credential.guard_key),
        ("guardCert", &credential.guard_cert),
        ("guardTsSign", &credential.guard_ts_sign),
    ] {
        if value.is_empty() || value.len() > 16_384 {
            return Err(QishuiError::new(
                "invalid-response",
                format!("invalid guard credential ({key})"),
            ));
        }
    }

    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;
    use p256::pkcs8::DecodePrivateKey;

    let key = SigningKey::from_pkcs8_pem(&credential.guard_key)
        .map_err(|_| QishuiError::new("invalid-response", "invalid guard key"))?;

    let timestamp = now_secs();
    let content = format!(
        "ticket={}&path={}{}&timestamp={}",
        credential.ticket, QISHUI_PREFIX, path, timestamp
    );
    let signature: p256::ecdsa::Signature = key.sign(content.as_bytes());
    // Node `sign('sha256', …).toString('base64')` 输出 DER(r,s),不是固定 r||s
    let req_sign = B64.encode(signature.to_der().as_bytes());

    // 手写 JSON:Node 的 JSON.stringify 保持插入序,serde_json 默认 Map 会按字母排序
    let client_data = format!(
        "{{\"ts_sign\":{},\"req_content\":\"ticket,path,timestamp\",\"req_sign\":{},\"timestamp\":{}}}",
        serde_json::to_string(&credential.guard_ts_sign).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(&req_sign).unwrap_or_else(|_| "\"\"".into()),
        timestamp
    );

    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("access-token"),
        HeaderValue::from_str(&credential.ticket)
            .map_err(|_| QishuiError::new("invalid-response", "invalid ticket"))?,
    );
    headers.insert(
        HeaderName::from_static("bd-ticket-guard-version"),
        HeaderValue::from_static("1"),
    );
    headers.insert(
        HeaderName::from_static("bd-ticket-guard-client-cert"),
        HeaderValue::from_str(&credential.guard_cert)
            .map_err(|_| QishuiError::new("invalid-response", "invalid guard cert"))?,
    );
    headers.insert(
        HeaderName::from_static("bd-ticket-guard-client-data"),
        HeaderValue::from_str(&B64.encode(client_data.to_string().as_bytes()))
            .map_err(|_| QishuiError::new("invalid-response", "invalid guard data"))?,
    );
    Ok(headers)
}

/// `readQishuiGuard(raw)`:解析响应头 `bd-ticket-guard-server-data`。
pub fn read_qishui_guard(raw: &str) -> Result<(String, String, String), QishuiError> {
    let invalid = || QishuiError::new("invalid-response", "invalid guard response");
    if raw.is_empty() || raw.len() > 65_536 {
        return Err(invalid());
    }
    let bytes = decode_b64_std(raw).ok_or_else(invalid)?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let mut out = Vec::new();
    for key in ["ticket", "ts_sign", "client_cert"] {
        let value = data.get(key).and_then(Value::as_str).unwrap_or("");
        if value.is_empty() || value.len() > 16_384 {
            return Err(invalid());
        }
        out.push(value.to_string());
    }
    let cert = out.pop().unwrap_or_default();
    let ts_sign = out.pop().unwrap_or_default();
    let ticket = out.pop().unwrap_or_default();
    let guard_cert = if cert.contains("-----BEGIN") {
        B64.encode(cert.as_bytes())
    } else {
        cert
    };
    Ok((ticket, ts_sign, guard_cert))
}

/// `qishuiCredentialExpiry(raw)` → 毫秒时间戳。
pub fn qishui_credential_expiry(raw: f64) -> Result<f64, QishuiError> {
    let value = if raw.is_finite() { raw } else { 0.0 };
    let now = now_ms();
    let expires = if value > 1e12 {
        value
    } else if value > 1e9 {
        value * 1000.0
    } else if value > 0.0 {
        now + value * 1000.0
    } else {
        now + 6.0 * 3_600_000.0
    };
    if !expires.is_finite() || expires <= now {
        return Err(QishuiError::new("invalid-response", "invalid credential expiry"));
    }
    Ok(expires)
}

// ============================ 错误(client.cjs 4-8) ============================

/// 协议错误:`code` 只取固定枚举,`upstreamCode` 是上游 err_no,`stage` 仅登录流程。
#[derive(Clone, Debug)]
pub struct QishuiError {
    pub code: &'static str,
    pub message: String,
    pub upstream_code: Option<String>,
    pub stage: Option<&'static str>,
}

impl QishuiError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        QishuiError {
            code,
            message: message.into(),
            upstream_code: None,
            stage: None,
        }
    }

    pub fn upstream(code: &'static str, message: impl Into<String>, upstream: impl Into<String>) -> Self {
        QishuiError {
            code,
            message: message.into(),
            upstream_code: Some(upstream.into()),
            stage: None,
        }
    }

    fn with_stage(mut self, stage: &'static str) -> Self {
        if self.stage.is_none() {
            self.stage = Some(stage);
        }
        self
    }

    /// 序列化为 npm 包的 `error` 形状(只含安全字段)。
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("code".into(), json!(self.code));
        map.insert("message".into(), json!(self.message));
        if let Some(upstream) = &self.upstream_code {
            map.insert("upstreamCode".into(), json!(upstream));
        }
        if let Some(stage) = self.stage {
            map.insert("stage".into(), json!(stage));
        }
        Value::Object(map)
    }
}

impl std::fmt::Display for QishuiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

pub type QishuiResult<T> = Result<T, QishuiError>;

// ============================ 会话存储接口(qishui.ts createSessionStore) ============================

/// 当前登录用户(auth.getUser 的输出)。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QishuiUser {
    pub id: String,
    #[serde(default)]
    pub nickname: String,
    /// 原始头像值(字符串 / `{urls,uri,...}`);消费侧归一化。
    #[serde(default)]
    pub avatar: Value,
    #[serde(default, rename = "isVip")]
    pub is_vip: bool,
}

/// 持久化会话(npm 包 `QishuiSession`,字段名 camelCase)。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QishuiSession {
    #[serde(default = "default_version")]
    pub version: u8,
    pub device_id: String,
    pub user_id: String,
    pub user: QishuiUser,
    pub ticket: String,
    pub guard_key: String,
    pub guard_cert: String,
    pub guard_ts_sign: String,
    pub access_code: String,
    pub open_id: String,
    /// 毫秒时间戳(JS number)。
    pub expires_at: f64,
}

fn default_version() -> u8 {
    1
}

impl QishuiSession {
    fn credential(&self) -> QishuiCredential {
        QishuiCredential {
            ticket: self.ticket.clone(),
            guard_key: self.guard_key.clone(),
            guard_cert: self.guard_cert.clone(),
            guard_ts_sign: self.guard_ts_sign.clone(),
        }
    }
}

/// 同步会话库(`get/set/clear` + `revision` + 惰性 deviceId)。
pub trait QishuiSessionStore: Send + Sync {
    fn device_id(&self) -> String;
    fn revision(&self) -> u64;
    fn get(&self) -> Option<QishuiSession>;
    fn set(&self, session: &QishuiSession);
    fn clear(&self);
}

/// 内存会话库(单测 / 无持久化场景)。
pub struct MemorySessions {
    device_id: String,
    revision: AtomicU64,
    current: Mutex<Option<QishuiSession>>,
}

impl MemorySessions {
    pub fn new() -> Self {
        MemorySessions::with_device_id(create_qishui_device_id())
    }

    pub fn with_device_id(device_id: String) -> Self {
        MemorySessions {
            device_id,
            revision: AtomicU64::new(0),
            current: Mutex::new(None),
        }
    }
}

impl Default for MemorySessions {
    fn default() -> Self {
        Self::new()
    }
}

impl QishuiSessionStore for MemorySessions {
    fn device_id(&self) -> String {
        self.device_id.clone()
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    fn get(&self) -> Option<QishuiSession> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, session: &QishuiSession) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.clone());
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    fn clear(&self) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}

// ============================ HTTP(client.cjs 35-48) ============================

/// 车机协议专用客户端:25s 超时、拒绝跟随重定向(`redirect: 'error'`)。
fn qishui_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("qishui reqwest client build failed")
    })
}

/// `checked(data)`:非对象 → invalid-response;`err_no` / `data.error_code` 非 0 → 拒绝。
fn checked(data: Value) -> QishuiResult<Value> {
    if !data.is_object() {
        return Err(QishuiError::new("invalid-response", "Invalid Qishui response"));
    }
    let code = match data.get("err_no") {
        Some(v) if !v.is_null() => js_num(Some(v)),
        _ => js_num(path(&data, &["data", "error_code"])),
    };
    if code.is_finite() && code != 0.0 {
        let code_int = if code.fract() == 0.0 {
            format!("{}", code as i64)
        } else {
            code.to_string()
        };
        let auth = AUTH_CODES.iter().any(|c| *c as f64 == code);
        return Err(QishuiError::upstream(
            if auth { "auth-required" } else { "unavailable" },
            "Qishui rejected the request",
            code_int,
        ));
    }
    Ok(data)
}

struct HttpResponse {
    data: Value,
    headers: HeaderMap,
}

/// 请求体:JSON(车机 platform/command)或表单(登录取 ticket)。
enum Body {
    None,
    Json(Value),
    /// 有序键值对(插入序即 `new URLSearchParams(body)` 的顺序)
    Form(Vec<(String, String)>),
}

/// `http(url, {body, headers, form})`。
async fn http_call(url: &str, body: Body, extra_headers: &HeaderMap) -> QishuiResult<HttpResponse> {
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        HeaderValue::from_static(QISHUI_UA),
    );
    let payload: Option<String> = match &body {
        Body::None => None,
        Body::Json(v) => {
            headers.insert(
                reqwest::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            Some(v.to_string())
        }
        Body::Form(pairs) => {
            headers.insert(
                reqwest::header::CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            );
            Some(
                pairs
                    .iter()
                    .map(|(k, v)| format!("{}={}", url_search_encode(k), url_search_encode(v)))
                    .collect::<Vec<_>>()
                    .join("&"),
            )
        }
    };
    for (k, v) in extra_headers.iter() {
        headers.insert(k.clone(), v.clone());
    }

    let mut req = match payload {
        Some(_) => qishui_client().post(url),
        None => qishui_client().get(url),
    };
    req = req.headers(headers);
    if let Some(payload) = payload {
        req = req.body(payload);
    }

    let resp = req
        .send()
        .await
        .map_err(|_| QishuiError::new("network", "Qishui service could not be reached"))?;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    if !(200..300).contains(&status) {
        let code = if status == 429 {
            "unavailable"
        } else if status == 401 || status == 403 {
            "auth-required"
        } else {
            "network"
        };
        return Err(QishuiError::new(code, format!("Qishui HTTP {status}")));
    }
    let text = resp
        .text()
        .await
        .map_err(|_| QishuiError::new("network", "Qishui service could not be reached"))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| QishuiError::new("invalid-response", "Qishui response is not JSON"))?;
    Ok(HttpResponse {
        data: checked(value)?,
        headers,
    })
}

// ============================ 实体归一化(catalog.cjs 4-15) ============================

/// `publicTrack(raw)`:只保留曲库/歌词字段(播放器模型可能携带加密物料,不外传)。
pub fn public_track(raw: &Value) -> QishuiResult<Value> {
    let track = path(raw, &["track_entity"])
        .or_else(|| path(raw, &["entity", "media", "track_entity"]))
        .or_else(|| path(raw, &["entity", "track"]))
        .or_else(|| raw.get("track"))
        .unwrap_or(raw);
    let base_id = path(track, &["base_info", "id"]);
    let id = base_id.or_else(|| track.get("id"));
    if !js_truthy(base_id) && !js_truthy(track.get("id")) {
        return Err(QishuiError::new(
            "invalid-response",
            "Qishui track identity is missing",
        ));
    }
    let id_text = js_text(id);
    Ok(json!({
        "id": id_text,
        "base_info": track.get("base_info").cloned().unwrap_or(Value::Null),
        "related_info": track.get("related_info").cloned().unwrap_or(Value::Null),
        "display_info": track.get("display_info").cloned().unwrap_or(Value::Null),
        "commerce_info": track.get("commerce_info").cloned().unwrap_or(Value::Null),
    }))
}

fn id_of(value: Option<&Value>) -> QishuiResult<String> {
    let text = match value {
        Some(Value::String(s)) => s.clone(),
        _ => {
            return Err(QishuiError::new(
                "invalid-response",
                "Invalid Qishui media ID",
            ))
        }
    };
    if text.is_empty() || text.len() > 30 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(QishuiError::new(
            "invalid-response",
            "Invalid Qishui media ID",
        ));
    }
    Ok(text)
}

fn media_ids(value: Option<&Value>) -> QishuiResult<Vec<String>> {
    let arr = match value {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => {
            return Err(QishuiError::new(
                "invalid-response",
                "Qishui media IDs are required",
            ))
        }
    };
    if arr.len() > 100 {
        return Err(QishuiError::new(
            "unsupported",
            "Select at most 100 tracks per operation",
        ));
    }
    let mut out: Vec<String> = Vec::new();
    for item in arr {
        let id = id_of(Some(item))?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

// ============================ 播放(playback.cjs) ============================

/// `levels`:`video_meta.quality` → 平台档位名。
fn quality_level(raw: &str) -> &'static str {
    match raw {
        "medium" => "standard",
        "higher" => "high",
        "highest" => "high",
        "lossless" => "lossless",
        "hi_res" => "hires",
        _ => "standard",
    }
}

fn quality_rank(q: &str) -> i32 {
    match q {
        "standard" => 0,
        "high" => 1,
        "lossless" => 2,
        "hires" => 3,
        _ => -1,
    }
}

fn encrypted(item: &Value) -> bool {
    js_truthy(path(item, &["encrypt_info", "encrypt"]))
        || js_truthy(path(item, &["encrypt_info", "spade_a"]))
        || js_truthy(item.get("PlayAuth"))
        || item
            .get("Encrypt")
            .map(|v| js_num(Some(v)))
            .filter(|f| f.is_finite())
            .unwrap_or(0.0)
            != 0.0
}

/// `mediaUrl(raw)`:仅 https、无凭据、443/无端口、命中可信 CDN 后缀。
pub fn media_url(raw: &str) -> QishuiResult<String> {
    let invalid = || QishuiError::new("invalid-response", "Invalid Qishui media URL");
    let parsed = reqwest::Url::parse(raw).map_err(|_| invalid())?;
    if parsed.scheme() != "https" {
        return Err(invalid());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid());
    }
    if let Some(port) = parsed.port() {
        if port != 443 {
            return Err(invalid());
        }
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let trusted = MEDIA_HOSTS.iter().any(|h| {
        host == *h
            || (host.len() > h.len()
                && host.ends_with(h)
                && host.as_bytes()[host.len() - h.len() - 1] == b'.')
    });
    if !trusted {
        return Err(QishuiError::new(
            "invalid-response",
            "Untrusted Qishui media host",
        ));
    }
    Ok(parsed.to_string())
}

pub fn media_host(raw: &str) -> String {
    reqwest::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "invalid URL".to_string())
}

// ============================ 游标缓存(catalog.cjs 86-107) ============================

const CURSOR_TTL: Duration = Duration::from_secs(5 * 60);
const CURSOR_PLAYLISTS: usize = 32;

struct Lineage {
    cursor: String,
    previous: Option<usize>,
}

struct PlaylistCursors {
    /// 歌单 key(`id:ownerId`)→ 条目
    entries: HashMap<String, CursorEntry>,
    arena: Vec<Lineage>,
    account: Option<String>,
    order: Vec<String>,
}

struct CursorEntry {
    at: Instant,
    positions: Vec<(usize, usize)>, // (row count, arena index)
    collection: Option<Value>,
}

impl PlaylistCursors {
    fn new() -> Self {
        PlaylistCursors {
            entries: HashMap::new(),
            arena: Vec::new(),
            account: None,
            order: Vec::new(),
        }
    }

}

// ============================ 主 API ============================

struct AuthPending {
    id: u64,
    token: String,
    qr: String,
    expires: f64,
}

struct AuthState {
    pending: HashMap<String, AuthPending>,
    generation: u64,
    next_id: u64,
}

#[derive(Clone)]
struct FeedQueueState {
    count: u64,
    selected_at: f64,
}

struct FeedState {
    queues: HashMap<String, FeedQueueState>,
    total: f64,
    generation: u64,
    active_keys: HashMap<String, String>,
}

/// `ticket()` 的 guard 材料:新登录带新生成的 CSR,续期带已存的证书 + 私钥。
enum GuardMaterial<'a> {
    Fresh(&'a QishuiGuard),
    Stored {
        guard_key: &'a str,
        guard_cert: &'a str,
    },
}

/// 汽水音乐 API(对应 npm 包的 `createQishuiApi`)。
pub struct QishuiApi {
    sessions: Arc<dyn QishuiSessionStore>,
    token: tokio::sync::Mutex<Option<String>>,
    auth: Mutex<AuthState>,
    feed: tokio::sync::Mutex<FeedState>,
    /// TS `pending` promise chain:串行化 feed 请求,保证 total/count 单调。
    feed_pending: tokio::sync::Mutex<()>,
    cursors: tokio::sync::Mutex<PlaylistCursors>,
}

impl QishuiApi {
    pub fn new(sessions: Arc<dyn QishuiSessionStore>) -> Self {
        QishuiApi {
            sessions,
            token: tokio::sync::Mutex::new(None),
            auth: Mutex::new(AuthState {
                pending: HashMap::new(),
                generation: 0,
                next_id: 1,
            }),
            feed: tokio::sync::Mutex::new(FeedState {
                queues: HashMap::new(),
                total: 0.0,
                generation: 0,
                active_keys: HashMap::new(),
            }),
            feed_pending: tokio::sync::Mutex::new(()),
            cursors: tokio::sync::Mutex::new(PlaylistCursors::new()),
        }
    }

    pub fn sessions(&self) -> &Arc<dyn QishuiSessionStore> {
        &self.sessions
    }

    // ---------- 查询串 ----------

    fn query(&self, path: &str, extras: &[(&str, String)], device_id: Option<&str>) -> String {
        let device = device_id
            .map(str::to_owned)
            .unwrap_or_else(|| self.sessions.device_id());
        let mut values: Vec<(String, String)> = qishui_params(&device)
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                (k.to_string(), v.to_string())
            })
            .collect();
        for (key, value) in extras {
            // URLSearchParams.set:同名键原位替换,不存在则追加
            if let Some(slot) = values.iter_mut().find(|(k, _)| k == key) {
                slot.1 = url_search_encode(value);
            } else {
                values.push((key.to_string(), url_search_encode(value)));
            }
        }
        let qs = values
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        format!("{path}?{qs}")
    }

    // ---------- client token ----------

    async fn client_token(&self) -> QishuiResult<String> {
        let mut guard = self.token.lock().await;
        if let Some(token) = guard.as_ref() {
            return Ok(token.clone());
        }
        let url = self.query(
            &format!("https://open.qishui.com{QISHUI_PREFIX}/client/token/get/"),
            &[("trigger_type", "cold_start".to_string())],
            None,
        );
        let resp = http_call(&url, Body::None, &HeaderMap::new()).await?;
        let token = resp.data.get("client_token").and_then(Value::as_str).unwrap_or("");
        if token.is_empty() {
            return Err(QishuiError::new(
                "invalid-response",
                "Client token is missing",
            ));
        }
        *guard = Some(token.to_string());
        Ok(token.to_string())
    }

    async fn forget_token(&self, used: &str) {
        let mut guard = self.token.lock().await;
        if guard.as_deref() == Some(used) {
            *guard = None;
        }
    }

    // ---------- platform ----------

    /// `platform(path, body, credential)`:
    /// - 带凭据 → ticket-guard 头(账号流程,绝不走公共 client token)
    /// - 无凭据 → 公共 client token;28001008 过期时对只读端点重试一次
    async fn platform(
        &self,
        path: &str,
        body: &Value,
        credential: Option<&QishuiSession>,
        require_auth: bool,
    ) -> QishuiResult<Value> {
        // TS:`credential === true` 时取当前会话并走 guard;否则显式 credential 或会话(仅取
        // deviceId/userId,鉴权仍走公共 client token)。
        let explicit = credential.is_some() || require_auth;
        let session = if require_auth {
            let current = self.sessions.get();
            if current.is_none() {
                return Err(QishuiError::new("auth-required", "Sign in to Qishui first"));
            }
            current
        } else {
            credential.cloned().or_else(|| self.sessions.get())
        };

        let revision = self.sessions.revision();
        let mut payload = body.clone();
        if let Value::Object(map) = &mut payload {
            let mut common = Map::new();
            if let Some(user_id) = session.as_ref().map(|s| s.user_id.clone()) {
                if !user_id.is_empty() {
                    common.insert("user_id".into(), json!(user_id));
                }
            }
            map.insert("common_params".into(), Value::Object(common));
        }

        let device = session.as_ref().map(|s| s.device_id.clone());
        let url = self.query(
            &format!("https://open.douyin.com{QISHUI_PREFIX}{path}"),
            &[],
            device.as_deref(),
        );

        let request = |headers: HeaderMap| {
            let url = url.clone();
            let payload = payload.clone();
            async move {
                let resp = http_call(&url, Body::Json(payload.clone()), &headers).await?;
                match resp.data.get("data") {
                    Some(v) if v.is_object() => Ok(v.clone()),
                    _ => Err(QishuiError::new("invalid-response", "Qishui data is missing")),
                }
            }
        };

        if explicit {
            let credential = session.as_ref().map(|s| s.credential()).unwrap_or_default();
            let headers = qishui_guard_headers(&credential, path)?;
            return request(headers).await;
        }

        // 公共 token 分支
        let mut token = self.client_token().await?;
        let mut attempt = 0;
        loop {
            let mut headers = HeaderMap::new();
            headers.insert(
                HeaderName::from_static("access-token"),
                HeaderValue::from_str(&token)
                    .map_err(|_| QishuiError::new("invalid-response", "invalid client token"))?,
            );
            if attempt > 0 && revision != self.sessions.revision() {
                return Err(QishuiError::new(
                    "unavailable",
                    "Qishui account changed during the request",
                ));
            }
            match request(headers).await {
                Ok(data) => return Ok(data),
                Err(error) => {
                    if error.upstream_code.as_deref() != Some("28001008") {
                        return Err(error);
                    }
                    self.forget_token(&token).await;
                    if attempt > 0 || !RETRYABLE_READS.contains(&path) {
                        return Err(error);
                    }
                    attempt += 1;
                    token = self.client_token().await?;
                }
            }
        }
    }

    /// `command(path, body)`:账号写入(收藏/歌单/不喜欢),允许无 data。
    async fn command(&self, path: &str, body: &Value) -> QishuiResult<Value> {
        let session = self
            .sessions
            .get()
            .ok_or_else(|| QishuiError::new("auth-required", "Sign in to Qishui first"))?;
        let mut payload = body.clone();
        if let Value::Object(map) = &mut payload {
            let mut common = Map::new();
            if !session.user_id.is_empty() {
                common.insert("user_id".into(), json!(session.user_id));
            }
            map.insert("common_params".into(), Value::Object(common));
        }
        let url = self.query(
            &format!("https://open.douyin.com{QISHUI_PREFIX}{path}"),
            &[],
            Some(&session.device_id),
        );
        let headers = qishui_guard_headers(&session.credential(), path)?;
        let resp = http_call(&url, Body::Json(payload.clone()), &headers).await?;
        match resp.data.get("data") {
            Some(v) if v.is_object() => Ok(v.clone()),
            _ => Ok(json!({})),
        }
    }

    // ---------- auth(auth.cjs) ----------

    fn qr_params() -> Vec<(&'static str, String)> {
        use md5::{Digest, Md5};
        let identity = hex::encode(Md5::digest(b"com.luna.music.car"));
        vec![
            ("aid", "1128".into()),
            ("client_key", QISHUI_CLIENT_KEY.into()),
            (
                "scope",
                "user_info,luna.openapi.platform.interaction,luna.openapi.platform.me_tab,luna.commerce.openapi_platform.vip_info"
                    .into(),
            ),
            ("state", String::new()),
            ("next", String::new()),
            ("jump_type", "native".into()),
            ("optional_scope_check", String::new()),
            ("optional_scope_uncheck", String::new()),
            (
                "customize_params",
                r#"{"source":"pc_auth","not_skip_confirm":"true"}"#.into(),
            ),
            ("source_from", "native".into()),
            ("device_platform", "android".into()),
            ("app_identity", identity),
            ("signature", "cf9024ea72d9c71813238b13ea107a3d".into()),
        ]
    }

    fn qr_url(endpoint: &str, extra: &[(&'static str, String)]) -> String {
        let mut params = Self::qr_params();
        for (k, v) in extra {
            params.push((k, v.clone()));
        }
        let qs = params
            .iter()
            .map(|(k, v)| format!("{k}={}", url_search_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        format!("https://open.douyin.com/oauth/{endpoint}/?{qs}")
    }

    fn clean_pending(state: &mut AuthState) {
        let now = now_ms();
        state.pending.retain(|_, v| v.expires > now);
    }

    /// `auth.start()`:创建扫码会话,返回 `{key}`。
    pub async fn auth_start(&self) -> QishuiResult<Value> {
        let mine = {
            let mut state = self.auth.lock().unwrap_or_else(|e| e.into_inner());
            Self::clean_pending(&mut state);
            state.pending.clear();
            state.generation += 1;
            state.generation
        };
        let url = Self::qr_url("get_qrcode", &[]);
        let resp = http_call(&url, Body::None, &HeaderMap::new()).await?;
        // auth.cjs 78: `const data = result.data.data`(http 返回 {data: envelope})
        let data = resp.data.get("data");
        let token = data.and_then(|d| d.get("token")).and_then(Value::as_str).unwrap_or("");
        let qrcode = data
            .and_then(|d| d.get("qrcode"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if token.is_empty() || qrcode.is_empty() {
            return Err(QishuiError::new("invalid-response", "QR code is missing"));
        }
        let key = random_hex(16);
        let mut state = self.auth.lock().unwrap_or_else(|e| e.into_inner());
        // TS: if (mine !== generation) throw 'Sign-in was cancelled'
        if mine != state.generation {
            return Err(QishuiError::new("unavailable", "Sign-in was cancelled"));
        }
        let id = state.next_id;
        state.next_id += 1;
        state.pending.insert(
            key.clone(),
            AuthPending {
                id,
                token: token.to_string(),
                qr: format!("data:image/png;base64,{qrcode}"),
                expires: now_ms() + 300_000.0,
            },
        );
        Ok(json!({ "key": key }))
    }

    /// `auth.qr(key)`:取二维码 data URL。
    pub fn auth_qr(&self, key: &str) -> QishuiResult<Value> {
        let mut state = self.auth.lock().unwrap_or_else(|e| e.into_inner());
        Self::clean_pending(&mut state);
        match state.pending.get(key) {
            Some(value) => Ok(json!({ "imageUrl": value.qr })),
            None => Err(QishuiError::new("unavailable", "QR session expired")),
        }
    }

    pub fn auth_cancel(&self, key: &str) {
        let mut state = self.auth.lock().unwrap_or_else(|e| e.into_inner());
        state.pending.remove(key);
    }

    /// `auth.logout()`(同时清空二维码会话与流式队列)。
    pub async fn auth_logout(&self) {
        {
            let mut state = self.auth.lock().unwrap_or_else(|e| e.into_inner());
            state.generation += 1;
            state.pending.clear();
        }
        self.sessions.clear();
        self.feed_clear().await;
    }

    /// `getUser(credential)`:`/me/info/` → `{id,nickname,avatar,isVip}`。
    async fn get_user(&self, session: &QishuiSession) -> QishuiResult<QishuiUser> {
        let data = self
            .platform("/me/info/", &json!({}), Some(session), false)
            .await
            .map_err(|e| e.with_stage("account"))?;
        let user = data.get("my_info").cloned().unwrap_or(Value::Null);
        let id = js_text(user.get("id"));
        if !is_account_id(&id) {
            return Err(QishuiError::new(
                "invalid-response",
                "Qishui did not identify the account",
            ));
        }
        let avatar = user
            .get("medium_avatar_url")
            .filter(|v| js_truthy(Some(v)))
            .or_else(|| user.get("avatar_url").filter(|v| js_truthy(Some(v))))
            .or_else(|| user.get("thumb_avatar_url").filter(|v| js_truthy(Some(v))))
            .cloned()
            .unwrap_or(Value::Null);
        Ok(QishuiUser {
            id,
            nickname: js_text(user.get("nickname")),
            avatar,
            is_vip: user.get("is_vip").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// `ticket(access, guard, deviceId)`:用 access_code 换 ticket-guard 凭据。
    ///
    /// 新登录带 `bd-ticket-guard-client-csr`(base64(PEM CSR)),续期带已存
    /// `bd-ticket-guard-client-cert`(protocol.cjs / auth.cjs 的 guard.csr 分支)。
    async fn ticket(
        &self,
        access: &Value,
        guard: GuardMaterial<'_>,
        device_id: &str,
        fallback_open_id: &str,
    ) -> QishuiResult<QishuiSession> {
        let access_code = access.get("access_code").and_then(Value::as_str).unwrap_or("");
        if access_code.is_empty() {
            return Err(QishuiError::new("invalid-response", "Access code is missing"));
        }
        // access.open_id || access.open_uid || fallback(续期时用旧会话的 openId)
        let open_id = {
            let direct = js_text(
                access
                    .get("open_id")
                    .filter(|v| js_truthy(Some(v)))
                    .or_else(|| access.get("open_uid")),
            );
            if direct.is_empty() {
                fallback_open_id.to_string()
            } else {
                direct
            }
        };
        let qs = [
            ("aid", "1128".to_string()),
            ("client_key", QISHUI_CLIENT_KEY.to_string()),
            ("device_platform", "android".to_string()),
        ]
        .iter()
        .map(|(k, v)| format!("{k}={}", url_search_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
        let url = format!("https://open-client.douyin.com/passport/open/get_access_ticket/?{qs}");

        let (header_name, header_value) = match &guard {
            GuardMaterial::Fresh(g) => ("bd-ticket-guard-client-csr", g.csr.clone()),
            GuardMaterial::Stored { guard_cert, .. } => {
                ("bd-ticket-guard-client-cert", (*guard_cert).to_string())
            }
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("bd-ticket-guard-version"),
            HeaderValue::from_static("1"),
        );
        headers.insert(
            HeaderName::from_static(header_name),
            HeaderValue::from_str(&header_value)
                .map_err(|_| QishuiError::new("invalid-response", "invalid guard material"))?,
        );
        let resp = http_call(
            &url,
            Body::Form(vec![
                ("access_code".to_string(), access_code.to_string()),
                ("open_id".to_string(), open_id.clone()),
            ]),
            &headers,
        )
        .await?;
        let raw = resp
            .headers
            .get("bd-ticket-guard-server-data")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let (ticket, ts_sign, cert) =
            read_qishui_guard(raw).map_err(|e| e.with_stage("ticket"))?;
        let expires_raw = access
            .get("expires_time")
            .map(|v| js_num(Some(v)))
            .unwrap_or(0.0);
        let guard_key = match &guard {
            GuardMaterial::Fresh(g) => g.guard_key.clone(),
            GuardMaterial::Stored { guard_key, .. } => (*guard_key).to_string(),
        };
        Ok(QishuiSession {
            version: 1,
            device_id: device_id.to_string(),
            user_id: String::new(),
            user: QishuiUser {
                id: String::new(),
                nickname: String::new(),
                avatar: Value::Null,
                is_vip: false,
            },
            ticket,
            guard_key,
            guard_cert: cert,
            guard_ts_sign: ts_sign,
            access_code: access_code.to_string(),
            open_id,
            expires_at: qishui_credential_expiry(expires_raw)?,
        })
    }

    /// 用 access_code 走一轮 ticket-guard 交换(带新生成的 CSR),返回 strip 掉账号信息的凭据。
    ///
    /// 仅供登录流程与联调测试驱动;上游对失效 access_code 的拒绝会以
    /// `{code:'auth-required', upstreamCode:'10007'}` 原样透出,而**不是** guard 失败。
    pub async fn exchange_ticket(
        &self,
        access_code: &str,
        open_id: &str,
    ) -> QishuiResult<(QishuiSession, QishuiGuard)> {
        let guard = create_qishui_guard()
            .map_err(|e| QishuiError::new("invalid-response", e).with_stage("ticket"))?;
        let access = json!({ "access_code": access_code, "open_id": open_id });
        let device_id = self.sessions.device_id();
        // TS 在 `step('ticket', …)` 里调用,失败统一带 stage='ticket'
        let credential = self
            .ticket(&access, GuardMaterial::Fresh(&guard), &device_id, "")
            .await
            .map_err(|e| e.with_stage("ticket"))?;
        Ok((credential, guard))
    }

    /// `auth.check(key)`:轮询扫码状态;confirmed 时换取 access code → ticket → 账号。
    pub async fn auth_check(&self, key: &str) -> QishuiResult<Value> {
        let (pending_token, pending_id, revision) = {
            let mut state = self.auth.lock().unwrap_or_else(|e| e.into_inner());
            Self::clean_pending(&mut state);
            match state.pending.get(key) {
                Some(value) => (value.token.clone(), value.id, self.sessions.revision()),
                None => return Ok(json!({ "state": "expired" })),
            }
        };

        let url = Self::qr_url(
            "check_qrcode",
            &[
                ("token", pending_token),
                ("timestamp", format!("{}", now_ms() as u64)),
            ],
        );
        let resp = http_call(&url, Body::None, &HeaderMap::new()).await?;
        // auth.cjs 95: `const data = result.data.data`
        let data = resp.data.get("data").cloned().unwrap_or(Value::Null);
        let status = data.get("status").and_then(Value::as_str).unwrap_or("");
        if !["new", "scanned", "confirmed", "expired", "refused"].contains(&status) {
            return Err(QishuiError::new("invalid-response", "Invalid QR status"));
        }
        if status != "confirmed" {
            if status == "expired" || status == "refused" {
                self.auth
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending
                    .remove(key);
            }
            if status == "refused" {
                return Ok(json!({ "state": "error", "failure": { "case": "refused" } }));
            }
            return Ok(json!({ "state": if status == "new" { "waiting" } else { status } }));
        }

        let code = data
            .get("code")
            .filter(|v| js_truthy(Some(v)))
            .or_else(|| data.get("auth_code"))
            .map(|v| js_text(Some(v)))
            .unwrap_or_default();
        if code.is_empty() {
            return Err(QishuiError::new(
                "invalid-response",
                "QR authorization code is missing",
            ));
        }

        let url = self.query(
            &format!("https://open.qishui.com{QISHUI_PREFIX}/access/code/get/"),
            &[("auth_code", code)],
            None,
        );
        let access_resp = http_call(&url, Body::None, &HeaderMap::new())
            .await
            .map_err(|e| e.with_stage("access-code"))?;
        let access = match access_resp.data.get("data") {
            Some(v) if js_truthy(Some(v)) => v.clone(),
            _ => access_resp.data.clone(),
        };

        let guard = create_qishui_guard()
            .map_err(|e| QishuiError::new("invalid-response", e).with_stage("ticket"))?;
        let device_id = self.sessions.device_id();
        let credential = self
            .ticket(&access, GuardMaterial::Fresh(&guard), &device_id, "")
            .await
            .map_err(|e| e.with_stage("ticket"))?;
        let user = self.get_user(&credential).await?;

        let still_valid = {
            let state = self.auth.lock().unwrap_or_else(|e| e.into_inner());
            state.pending.get(key).map(|v| v.id) == Some(pending_id)
        };
        if !still_valid || self.sessions.revision() != revision {
            return Ok(json!({ "state": "expired" }));
        }

        let mut stored = credential;
        stored.user_id = user.id.clone();
        stored.user = user.clone();
        self.sessions.set(&stored);
        self.auth
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .remove(key);
        Ok(json!({ "state": "confirmed" }))
    }

    /// `auth.status()`:续期 + 校验账号身份(未登录 → null)。
    pub async fn auth_status(&self) -> QishuiResult<Option<QishuiUser>> {
        let Some(old) = self.sessions.get() else {
            return Ok(None);
        };
        let revision = self.sessions.revision();
        let result = self.renew(&old).await;
        match result {
            Ok(user) => {
                if revision != self.sessions.revision() {
                    return Ok(None);
                }
                let mut candidate = self.sessions.get().unwrap_or(old);
                candidate.user_id = user.id.clone();
                candidate.user = user.clone();
                self.sessions.set(&candidate);
                Ok(Some(user))
            }
            Err(error) => {
                if error.code == "auth-required" && error.upstream_code.is_some() {
                    self.sessions.clear();
                    self.feed_clear().await;
                }
                Err(error)
            }
        }
    }

    async fn renew(&self, old: &QishuiSession) -> QishuiResult<QishuiUser> {
        let mut candidate = old.clone();
        if old.expires_at < now_ms() + 3_600_000.0 {
            let url = self.query(
                &format!("https://open.qishui.com{QISHUI_PREFIX}/access/code/refresh/"),
                &[("access_code", old.access_code.clone())],
                Some(&old.device_id),
            );
            let resp = http_call(&url, Body::None, &HeaderMap::new()).await?;
            let access = match resp.data.get("data") {
                Some(v) if js_truthy(Some(v)) => v.clone(),
                _ => resp.data.clone(),
            };
            let mut access = access;
            if let Value::Object(map) = &mut access {
                let open_id = map
                    .get("open_id")
                    .filter(|v| js_truthy(Some(v)))
                    .or_else(|| map.get("open_uid"))
                    .cloned()
                    .unwrap_or_else(|| json!(old.open_id));
                map.insert("open_id".into(), open_id);
            }
            candidate = self
                .ticket(
                    &access,
                    GuardMaterial::Stored {
                        guard_key: &old.guard_key,
                        guard_cert: &old.guard_cert,
                    },
                    &old.device_id,
                    &old.open_id,
                )
                .await?;
        }
        let user = self.get_user(&candidate).await?;
        if user.id != old.user_id {
            self.sessions.clear();
            self.feed_clear().await;
            return Err(QishuiError::new(
                "auth-required",
                "Qishui account identity changed",
            ));
        }
        Ok(user)
    }

    // ---------- catalog ----------

    async fn search_page(
        &self,
        query: &str,
        kind: &str,
        limit: usize,
        offset: usize,
    ) -> QishuiResult<Value> {
        let mut items: Vec<Value> = Vec::new();
        let search_id = random_uuid_v4();
        let mut cursor = offset as f64;
        let mut more = false;
        while items.len() < limit {
            let body = json!({
                "q": query,
                "cursor": format!("{}", cursor as i64),
                "search_id": search_id,
                "from_search_id": search_id,
                "search_method": "input",
                "search_type": kind,
                "search_scene": "normal",
                "scene_name": "search",
                "ab_param": "",
                "last_viewed_media": {},
            });
            let data = self.platform("/search/", &body, None, false).await?;
            let groups = match data.get("result_groups") {
                Some(Value::Array(a)) => a.clone(),
                _ => {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Qishui search groups is missing",
                    ))
                }
            };
            let group = groups
                .iter()
                .find(|g| g.get("id").and_then(Value::as_str) == Some(&format!("{kind}s")))
                .or_else(|| groups.first())
                .cloned();
            let Some(group) = group else { break };
            let rows = match group.get("data") {
                Some(Value::Array(a)) => a.clone(),
                _ => {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Qishui search items is missing",
                    ))
                }
            };
            let batch: Vec<Value> = rows
                .iter()
                .filter_map(|value| value.get("entity").and_then(|e| e.get(kind)).cloned())
                .collect();
            let remaining = limit.saturating_sub(items.len());
            items.extend(batch.iter().take(remaining).cloned());
            more = batch.len() > remaining || group.get("has_more") == Some(&json!(true));
            if batch.is_empty() || !more || items.len() == limit {
                break;
            }
            let next = group.get("next_cursor").map(|v| js_num(Some(v))).unwrap_or(f64::NAN);
            if !is_safe_int(next) || next <= cursor {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Search cursor did not advance",
                ));
            }
            cursor = next;
        }

        let out: Vec<Value> = if kind == "track" {
            let mut mapped = Vec::with_capacity(items.len());
            for item in &items {
                mapped.push(public_track(item)?);
            }
            mapped
        } else {
            items
        };
        Ok(json!({
            "items": out,
            "hasMore": more && !out.is_empty(),
            "nextOffset": offset + out.len(),
        }))
    }

    async fn track(&self, id: &str) -> QishuiResult<Value> {
        let body = json!({
            "media_list": [{ "id": id, "type": "track" }],
            "card_context": {},
        });
        let data = self.platform("/media/mget/", &body, None, false).await?;
        let list = match data.get("media_list") {
            Some(Value::Array(a)) => a.clone(),
            _ => {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Qishui media list is missing",
                ))
            }
        };
        let media = list.iter().find(|item| {
            let media_id = js_text(item.get("media_id"));
            let entity_id = js_text(path(item, &["track_entity", "base_info", "id"]));
            let id_text = if media_id.is_empty() { entity_id } else { media_id };
            id_text == id
        });
        match media.and_then(|m| m.get("track_entity")) {
            Some(entity) if js_truthy(Some(entity)) => Ok(entity.clone()),
            _ => Err(QishuiError::new(
                "not-playable",
                "Qishui did not return the track",
            )),
        }
    }

    async fn playlist_page(
        &self,
        id: &str,
        owner_id: &str,
        limit: usize,
        offset: usize,
    ) -> QishuiResult<Value> {
        let key = format!("{id}:{owner_id}");
        let account = self
            .sessions
            .get()
            .map(|s| s.user_id)
            .unwrap_or_default();
        let mut cursors = self.cursors.lock().await;
        if cursors.account.as_deref() != Some(&account) {
            cursors.entries.clear();
            cursors.arena.clear();
            cursors.order.clear();
            cursors.account = Some(account);
        }

        // 取(或新建)条目
        let expired = match cursors.entries.get(&key) {
            Some(entry) => entry.at.elapsed() > CURSOR_TTL,
            None => true,
        };
        if expired {
            cursors.entries.remove(&key);
            cursors.order.retain(|k| k != &key);
        }
        if !cursors.entries.contains_key(&key) {
            cursors.entries.insert(
                key.clone(),
                CursorEntry {
                    at: Instant::now(),
                    positions: Vec::new(),
                    collection: None,
                },
            );
            cursors.order.push(key.clone());
        }
        while cursors.order.len() > CURSOR_PLAYLISTS {
            let oldest = cursors.order.remove(0);
            cursors.entries.remove(&oldest);
        }

        // 从最近的 mark 恢复 lineage
        let (mut lineage_index, mut consumed, mut collection, start_cursor) = {
            let entry = cursors.entries.get(&key).unwrap();
            let mut chosen: Option<usize> = None;
            let mut consumed = 0usize;
            for (position, index) in &entry.positions {
                if *position <= offset && *position > consumed {
                    consumed = *position;
                    chosen = Some(*index);
                }
            }
            let collection = if consumed > 0 {
                entry.collection.clone()
            } else {
                None
            };
            match chosen {
                Some(index) => (
                    Some(index),
                    consumed,
                    collection,
                    cursors.arena[index].cursor.clone(),
                ),
                None => (None, 0, collection, "0".to_string()),
            }
        };
        let _ = &mut lineage_index;

        let mut seen: Vec<String> = Vec::new();
        if let Some(mut index) = lineage_index {
            while let Some(node) = cursors.arena.get(index) {
                seen.push(node.cursor.clone());
                match node.previous {
                    Some(prev) => index = prev,
                    None => break,
                }
            }
        }

        let mut cursor = start_cursor;
        let mut items: Vec<Value> = Vec::new();
        let mut has_more = false;
        let mut pages = 0;
        while items.len() < limit && pages < 500 {
            pages += 1;
            seen.push(cursor.clone());
            let body = json!({
                "playlist_id": id,
                "owner_id": owner_id,
                "count": 100,
                "cursor": cursor,
                "type": Value::Null,
            });
            let data = self.platform("/playlist/detail/", &body, None, false).await?;
            // TS:`collection ||= data.playlist`(falsy 即赋值,含 JSON null)
            if !js_truthy(collection.as_ref()) {
                collection = data.get("playlist").cloned();
            }
            if cursor == "0" {
                cursors.entries.get_mut(&key).unwrap().collection = data.get("playlist").cloned();
            }
            let batch = match data.get("media_entities") {
                Some(Value::Array(a)) => a.clone(),
                _ => {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Qishui playlist tracks is missing",
                    ))
                }
            };
            let start = offset.saturating_sub(consumed);
            let remaining = limit.saturating_sub(items.len());
            for item in batch.iter().skip(start).take(remaining) {
                items.push(public_track(item)?);
            }
            consumed += batch.len();
            let next = js_text(data.get("next_cursor"));
            let upstream_more = data.get("has_more") == Some(&json!(true));
            let unused = consumed > offset + items.len();
            has_more = unused || upstream_more;
            if upstream_more && seen.contains(&next) {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Playlist cursor did not advance",
                ));
            }
            if upstream_more && !batch.is_empty() && !next.is_empty() {
                let previous = lineage_index;
                let node = Lineage {
                    cursor: next.clone(),
                    previous,
                };
                cursors.arena.push(node);
                let index = cursors.arena.len() - 1;
                let entry = cursors.entries.get_mut(&key).unwrap();
                // TS:`marks.positions.set(consumed, lineage)`(Map,同键覆盖)
                match entry.positions.iter_mut().find(|(pos, _)| *pos == consumed) {
                    Some(slot) => slot.1 = index,
                    None => entry.positions.push((consumed, index)),
                }
                lineage_index = Some(index);
            }
            if !upstream_more || items.len() == limit {
                break;
            }
            if batch.is_empty() || next.is_empty() || seen.contains(&next) {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Playlist cursor did not advance",
                ));
            }
            cursor = next;
        }
        if pages >= 500 && items.len() < limit && has_more {
            return Err(QishuiError::new(
                "invalid-response",
                "Playlist page limit reached",
            ));
        }

        // 丢弃过期条目(其余保持)
        let keys: Vec<String> = cursors
            .entries
            .iter()
            .filter(|(_, e)| e.at.elapsed() > CURSOR_TTL)
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            cursors.entries.remove(&k);
            cursors.order.retain(|x| x != &k);
        }

        Ok(json!({
            "items": items,
            "collection": collection.unwrap_or(Value::Null),
            "hasMore": has_more && !items.is_empty(),
            "nextOffset": offset + items.len(),
        }))
    }

    pub async fn playlist_tracks(
        &self,
        id: &str,
        owner_id: &str,
        limit: usize,
        offset: usize,
    ) -> QishuiResult<Value> {
        match self.playlist_page(id, owner_id, limit, offset).await {
            Ok(v) => Ok(v),
            Err(e) => {
                // 失败即丢弃该歌单游标(TS:cursors.forget(id))
                let mut cursors = self.cursors.lock().await;
                cursors
                    .entries
                    .retain(|k, _| !k.starts_with(&format!("{id}:")));
                cursors.order.retain(|k| !k.starts_with(&format!("{id}:")));
                Err(e)
            }
        }
    }

    async fn forget_playlist(&self, id: Option<&str>) {
        let mut cursors = self.cursors.lock().await;
        match id {
            Some(id) => {
                let prefix = format!("{id}:");
                cursors.entries.retain(|k, _| !k.starts_with(&prefix));
                cursors.order.retain(|k| !k.starts_with(&prefix));
            }
            None => {
                cursors.entries.clear();
                cursors.order.clear();
                cursors.arena.clear();
            }
        }
    }

    async fn user_playlists(&self, limit: usize, offset: usize) -> QishuiResult<Value> {
        let mut items: Vec<Value> = Vec::new();
        for (api_path, fieldname, owned) in [
            ("/me/playlist/", "playlists", true),
            ("/me/collection/mixed/", "mixed_collections", false),
        ] {
            let mut cursor = String::new();
            let mut seen: Vec<String> = Vec::new();
            for page in 0..500u32 {
                seen.push(cursor.clone());
                let body = json!({
                    "count": 100,
                    "cursor": cursor,
                    "item_types": ["playlist"],
                });
                let data = self.platform(api_path, &body, None, true).await?;
                let rows_value = data.get(fieldname).cloned().or_else(|| {
                    if api_path == "/me/playlist/" {
                        data.get("playlist_list").cloned()
                    } else {
                        None
                    }
                });
                let rows = match rows_value {
                    Some(Value::Array(a)) => a,
                    _ => {
                        return Err(QishuiError::new(
                            "invalid-response",
                            format!("Qishui {fieldname} is missing"),
                        ))
                    }
                };
                for row in &rows {
                    let playlist = match row.get("playlist") {
                        Some(p) if js_truthy(Some(p)) => p.clone(),
                        _ => row.clone(),
                    };
                    let base_id = js_text(path(&playlist, &["base_info", "id"]));
                    if base_id.is_empty() {
                        continue;
                    }
                    let mut item = playlist;
                    if let Value::Object(map) = &mut item {
                        map.insert("isOwned".into(), json!(owned));
                    }
                    items.push(item);
                }
                if !js_truthy(data.get("has_more")) {
                    break;
                }
                let next = js_text(data.get("next_cursor"));
                if next.is_empty() || seen.contains(&next) || rows.is_empty() || page == 499 {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Account playlist cursor did not advance",
                    ));
                }
                cursor = next;
            }
        }

        // 按 base_info.id 去重(保留首个),再切片
        let mut unique: Vec<Value> = Vec::new();
        let mut seen_ids: Vec<String> = Vec::new();
        for item in items {
            let id = js_text(path(&item, &["base_info", "id"]));
            if !seen_ids.contains(&id) {
                seen_ids.push(id);
                unique.push(item);
            }
        }
        let total = unique.len();
        let start = offset.min(total);
        let end = (offset + limit).min(total);
        let slice: Vec<Value> = unique[start..end].to_vec();
        Ok(json!({
            "items": slice,
            "total": total,
            "nextOffset": offset + (end - start),
            "hasMore": offset + limit < total,
        }))
    }

    async fn artist_detail(&self, id: &str) -> QishuiResult<Value> {
        let data = self
            .platform("/artist/detail/", &json!({ "artist_id": id }), None, false)
            .await?;
        Ok(data.get("artist_info").cloned().unwrap_or(Value::Null))
    }

    async fn artist_songs(&self, id: &str, limit: usize, offset: usize) -> QishuiResult<Value> {
        let body = json!({ "artist_id": id, "count": 50, "cursor": "0" });
        let data = self.platform("/artist/tracks/", &body, None, false).await?;
        let rows = match data.get("tracks") {
            Some(Value::Array(a)) => a.clone(),
            _ => {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Qishui artist tracks is missing",
                ))
            }
        };
        let mut tracks = Vec::with_capacity(rows.len());
        for row in &rows {
            tracks.push(public_track(row)?);
        }
        let total = tracks.len();
        let start = offset.min(total);
        let end = (offset + limit).min(total);
        let items: Vec<Value> = tracks[start..end].to_vec();
        Ok(json!({
            "items": items,
            "total": total,
            "nextOffset": end,
            "hasMore": offset + limit < total,
        }))
    }

    // ---------- playback ----------

    /// `resolveAudio(client, track, requested)`:只播明文资源,拒绝不可信 CDN。
    pub async fn resolve_audio(&self, track: &Value, requested: &str) -> QishuiResult<Value> {
        let player = track.get("player_info").cloned().unwrap_or(Value::Null);
        if !js_truthy(Some(&player)) {
            return Err(QishuiError::new(
                "not-playable",
                "Qishui returned no player information",
            ));
        }
        let mut refused: Vec<String> = Vec::new();

        for variant in ["full", "preview"] {
            let info = match path(&player, &[variant, "video_model_info"]) {
                Some(v) if js_truthy(Some(v)) => v.clone(),
                _ => continue,
            };
            let mut candidates: Vec<(String, &'static str, f64)> = Vec::new();
            let mut skipped = false;

            if let Some(model_value) = info.get("video_model") {
                if js_truthy(Some(model_value)) {
                    let model = match model_value {
                        Value::String(s) => serde_json::from_str::<Value>(s).map_err(|_| {
                            QishuiError::new("invalid-response", "Invalid Qishui player model")
                        })?,
                        other => other.clone(),
                    };
                    if let Some(list) = model.get("video_list").and_then(Value::as_array) {
                        for item in list {
                            if encrypted(item) || !js_truthy(item.get("main_url")) {
                                continue;
                            }
                            let raw = js_text(item.get("main_url"));
                            match media_url(&raw) {
                                Ok(url) => {
                                    let quality =
                                        quality_level(&js_text(path(item, &["video_meta", "quality"])));
                                    let bitrate =
                                        js_num(path(item, &["video_meta", "bitrate"])).max(0.0);
                                    candidates.push((url, quality, bitrate));
                                }
                                Err(_) => {
                                    refused.push(media_host(&raw));
                                    skipped = true;
                                }
                            }
                        }
                    }
                }
            }

            if candidates.is_empty() {
                if let Some(url_info) = info.get("url_player_info").filter(|v| js_truthy(Some(v))) {
                    let raw = js_text(Some(url_info));
                    match media_url(&raw) {
                        Ok(play_info) => {
                            let resp = http_call(&play_info, Body::None, &HeaderMap::new()).await?;
                            let data = resp.data;
                            let list = path(&data, &["Result", "Data", "PlayInfoList"])
                                .or_else(|| path(&data, &["data", "PlayInfoList"]))
                                .or_else(|| data.get("PlayInfoList"));
                            let list = match list {
                                Some(Value::Array(a)) => a.clone(),
                                _ => {
                                    return Err(QishuiError::new(
                                        "invalid-response",
                                        "Qishui PlayInfoList is missing",
                                    ))
                                }
                            };
                            for item in &list {
                                if encrypted(item) || !js_truthy(item.get("MainPlayUrl")) {
                                    continue;
                                }
                                let raw = js_text(item.get("MainPlayUrl"));
                                match media_url(&raw) {
                                    Ok(url) => {
                                        let quality =
                                            quality_level(&js_text(item.get("Quality")));
                                        let bitrate = js_num(item.get("Bitrate")).max(0.0);
                                        candidates.push((url, quality, bitrate));
                                    }
                                    Err(_) => {
                                        refused.push(media_host(&raw));
                                        skipped = true;
                                    }
                                }
                            }
                        }
                        Err(_) => {
                            skipped = true;
                        }
                    }
                }
            }

            if candidates.is_empty() {
                if skipped {
                    if !refused.is_empty() {
                        eprintln!("[Qishui] Skipped untrusted media hosts: {}", refused.join(", "));
                    }
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Untrusted Qishui media host",
                    ));
                }
                continue;
            }
            if !refused.is_empty() {
                eprintln!("[Qishui] Skipped untrusted media hosts: {}", refused.join(", "));
            }

            let requested_rank = quality_rank(requested);
            let allowed: Vec<&(String, &'static str, f64)> = candidates
                .iter()
                .filter(|(_, q, _)| quality_rank(q) <= requested_rank)
                .collect();
            let pool: Vec<&(String, &'static str, f64)> = if allowed.is_empty() {
                candidates.iter().collect()
            } else {
                allowed
            };
            let mut sorted = pool.clone();
            sorted.sort_by(|a, b| {
                quality_rank(b.1)
                    .cmp(&quality_rank(a.1))
                    .then(b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
            });
            let Some(source) = sorted.first() else { continue };

            let preview = variant == "preview";
            eprintln!(
                "[Qishui] Plaintext audio issued: quality={} preview={preview}",
                source.1
            );
            let clip_start_ms = if preview {
                js_num(path(&player, &["preview", "duration", "start_ms"]))
            } else {
                0.0
            };
            let expire_at = js_num(info.get("expire_at"));
            let mut out = json!({
                "url": source.0,
                "quality": source.1,
                "fetchedAt": now_ms() as u64,
                "preview": preview,
            });
            if expire_at > now_ms() / 1000.0 {
                if let Value::Object(map) = &mut out {
                    map.insert("expiresAt".into(), json!((expire_at * 1000.0) as u64));
                }
            }
            if clip_start_ms.is_finite() && clip_start_ms > 0.0 {
                if let Value::Object(map) = &mut out {
                    map.insert("clipStartMs".into(), json!(clip_start_ms as u64));
                }
            }
            return Ok(out);
        }

        Err(QishuiError::new(
            "unsupported",
            "Qishui returned protected audio only; decryption is disabled",
        ))
    }

    // ---------- feed ----------

    async fn feed_clear(&self) {
        let mut feed = self.feed.lock().await;
        feed.generation += 1;
        feed.queues.clear();
        feed.active_keys.clear();
        feed.total = 0.0;
    }

    pub async fn feed_modes(&self) -> QishuiResult<Value> {
        let data = self.platform("/feed/mode/", &json!({}), None, false).await?;
        let blocks = match data.get("feed_mode_block") {
            Some(Value::Array(a)) => a.clone(),
            _ => {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Qishui feed modes are missing",
                ))
            }
        };
        let mut out: Vec<Value> = Vec::new();
        for block in &blocks {
            let title = js_text(block.get("title"));
            let modes = match block.get("feed_mode").and_then(Value::as_array) {
                Some(a) => a.clone(),
                None => continue,
            };
            for item in &modes {
                let mode = match path(item, &["entity", "feed_mode"]) {
                    Some(m) if js_truthy(Some(m)) => m.clone(),
                    _ => continue,
                };
                let id = path(&mode, &["scene_mode", "scene_mode_id"])
                    .filter(|v| !v.is_null())
                    .map(|v| js_text(Some(v)));
                let Some(id) = id else { continue };
                out.push(json!({
                    "id": id,
                    "name": js_text(mode.get("text")),
                    "group": title,
                    "coverUrl": mode.get("url_info").cloned().unwrap_or(Value::Null),
                }));
            }
        }
        Ok(Value::Array(out))
    }

    /// `feed.songs({scene, preference, queue, first, count})`。
    pub async fn feed_songs(&self, options: &Value) -> QishuiResult<Value> {
        // 校验参数(纯函数,不需要状态)
        let scene = options.get("scene").cloned().filter(|v| !v.is_null());
        let preference = options.get("preference").cloned().filter(|v| !v.is_null());
        let queue = if options.get("queue").and_then(Value::as_str) == Some("explore") {
            "explore"
        } else {
            "fm"
        };
        let first = options.get("first") == Some(&json!(true));
        let count = match options.get("count") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or(20),
            _ => 20,
        };

        if let Some(pref) = &preference {
            // `preference_mode` 是短模式名(如 familiar / fresh),不接受对象或自由文本
            let ok = match pref {
                Value::String(text) => {
                    let b = text.as_bytes();
                    !b.is_empty()
                        && b[0].is_ascii_lowercase()
                        && b.len() <= 32
                        && b.iter().all(|c| c.is_ascii_lowercase() || *c == b'_')
                }
                _ => false,
            };
            if !ok {
                return Err(QishuiError::new("invalid-response", "Invalid preference"));
            }
        }
        if scene.is_some() && preference.is_some() {
            return Err(QishuiError::new(
                "invalid-response",
                "Scene and preference are mutually exclusive",
            ));
        }
        if let Some(scene) = &scene {
            let text = js_text(Some(scene));
            let numeric = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
            if !numeric || !is_safe_int(js_num(Some(scene))) {
                return Err(QishuiError::new("invalid-response", "Invalid scene"));
            }
        }

        let scene_key = match (&scene, &preference) {
            (Some(s), _) => js_text(Some(s)),
            (_, Some(p)) => js_text(Some(p)),
            _ => "default".to_string(),
        };
        let key = format!("{queue}:{scene_key}");

        // TS:`const result = pending.then(run, run); pending = result.catch(..)`
        // 串行化并发 feed 请求;guard 在函数返回(含错误)时释放
        let _serial = self.feed_pending.lock().await;

        // 1) 读/推进状态(短暂持锁,不跨 await)
        let (body, mine) = {
            let mut feed = self.feed.lock().await;
            let mine = feed.generation;
            if feed.queues.len() > 100 {
                feed.queues.clear();
            }
            let previous = feed.queues.get(&key).cloned();
            let reset = first || previous.is_none() || feed.active_keys.get(queue) != Some(&key);
            let state = if reset {
                FeedQueueState {
                    count: 0,
                    selected_at: now_ms(),
                }
            } else {
                previous.unwrap()
            };
            feed.total += 1.0;
            let body = json!({
                "played_media": [],
                "is_first_request": state.count == 0,
                "with_client_cache": state.count != 0,
                "is_did_first_request": false,
                "count": count,
                "feed_preference": {
                    "scene_mode_id": scene
                        .as_ref()
                        .map(|s| json!(js_num(Some(s)) as i64))
                        .unwrap_or(Value::Null),
                    "scene_mode_select_time": if scene.is_some() {
                        json!(state.selected_at)
                    } else {
                        Value::Null
                    },
                    "preference_mode": preference
                        .as_ref()
                        .map(|p| json!(js_text(Some(p))))
                        .unwrap_or(Value::Null),
                    "total_request_count": feed.total as i64,
                    "preference_mode_request_count": state.count as i64 + 1,
                    "current_mode_request_count": state.count as i64 + 1,
                },
            });
            // 提前落 pending 状态,后续成功才提交 count 递增
            (body, (mine, state))
        };

        let (mine, state) = mine;

        // 2) 网络请求(不持锁,feed_clear 可在此期间 bump generation)
        let data = self.platform("/feed/song-tab/", &body, None, false).await?;

        let rows = match data.get("items") {
            Some(Value::Array(a)) => a.clone(),
            _ => {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Qishui feed items is missing",
                ))
            }
        };

        // 3) 提交状态(TS:mine !== generation → unavailable)
        {
            let mut feed = self.feed.lock().await;
            if mine != feed.generation {
                return Err(QishuiError::new("unavailable", "Qishui account changed"));
            }
            feed.active_keys.insert(queue.to_string(), key.clone());
            let mut state = state;
            state.count += 1;
            feed.queues.insert(key, state);
        }

        let mut items = Vec::new();
        for row in &rows {
            let kind = row.get("type").and_then(Value::as_str);
            if kind.is_none() || kind == Some("track") {
                items.push(public_track(row)?);
            }
        }
        Ok(json!({
            "items": items,
            "hasMore": data.get("has_more") == Some(&json!(true)),
        }))
    }

    // ---------- library ----------

    /// 找"我喜欢的音乐"歌单(类型 1,id 不固定)。
    async fn liked_playlist(&self) -> QishuiResult<Option<(String, String)>> {
        let mut cursor = String::new();
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..20 {
            seen.push(cursor.clone());
            let body = json!({ "count": 100, "cursor": cursor });
            let data = self.platform("/me/playlist/", &body, None, true).await?;
            let rows = match data
                .get("playlists")
                .or_else(|| data.get("playlist_list"))
            {
                Some(Value::Array(a)) => a.clone(),
                _ => {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Qishui account playlists is missing",
                    ))
                }
            };
            for row in &rows {
                let playlist = match row.get("playlist") {
                    Some(p) if js_truthy(Some(p)) => p.clone(),
                    _ => row.clone(),
                };
                let base = playlist.get("base_info").cloned().unwrap_or(json!({}));
                let kind = js_num(base.get("type"));
                let id = js_text(base.get("id"));
                if kind == 1.0 && !id.is_empty() {
                    return Ok(Some((id, js_text(base.get("owner_id")))));
                }
            }
            if data.get("has_more") != Some(&json!(true)) {
                return Ok(None);
            }
            let next = js_text(data.get("next_cursor"));
            if next.is_empty() || seen.contains(&next) {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Account playlist cursor did not advance",
                ));
            }
            cursor = next;
        }
        Err(QishuiError::new(
            "invalid-response",
            "Account playlist page limit reached",
        ))
    }

    async fn liked_songs(&self) -> QishuiResult<Value> {
        let liked = self.liked_playlist().await?;
        let Some((id, owner_id)) = liked else {
            return Err(QishuiError::new(
                "invalid-response",
                "Qishui liked playlist was not found",
            ));
        };
        let mut ids: Vec<String> = Vec::new();
        let mut cursor = String::new();
        let mut whole = false;
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..500 {
            seen.push(cursor.clone());
            let body = json!({
                "playlist_id": id,
                "owner_id": owner_id,
                "count": 100,
                "cursor": cursor,
                "type": 1,
            });
            let data = self.platform("/playlist/detail/", &body, None, true).await?;
            let media = match data
                .get("media_entities")
                .or_else(|| data.get("media_list"))
            {
                Some(Value::Array(a)) => a.clone(),
                _ => {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Qishui liked playlist tracks is missing",
                    ))
                }
            };
            for item in &media {
                let track_id = public_track(item)?.get("id").cloned();
                let track_id = js_text(track_id.as_ref());
                if !track_id.is_empty() && !ids.contains(&track_id) {
                    ids.push(track_id);
                }
            }
            if data.get("has_more") != Some(&json!(true)) {
                whole = true;
                break;
            }
            let next = js_text(data.get("next_cursor"));
            if next.is_empty() || seen.contains(&next) {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Liked playlist cursor did not advance",
                ));
            }
            cursor = next;
        }
        Ok(json!({ "ids": ids, "whole": whole, "total": ids.len() }))
    }

    async fn recent_played(&self, limit: usize, offset: usize) -> QishuiResult<Value> {
        let mut items: Vec<Value> = Vec::new();
        let mut cursor = String::new();
        let mut consumed = 0usize;
        let mut has_more = false;
        for _ in 0..500 {
            let body = json!({
                "count": 100,
                "cursor": cursor,
                "media_type": "track",
                "scene": "me_tab",
            });
            let data = self.platform("/me/recent-played/", &body, None, true).await?;
            let rows_value = data.get("media");
            if rows_value.is_none() && data.get("has_more") == Some(&json!(true)) {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Qishui recent tracks is missing",
                ));
            }
            let rows = match rows_value {
                Some(Value::Array(a)) => a.clone(),
                _ => Vec::new(),
            };
            for row in &rows {
                let Some(media) = row.get("media").filter(|m| js_truthy(Some(m))) else {
                    continue;
                };
                if !js_truthy(media.get("track_entity")) {
                    continue;
                }
                let mut track = public_track(media)?;
                let raw_played = js_num(row.get("play_start_timestamp"));
                let played_at = if raw_played > 1e12 {
                    raw_played
                } else {
                    raw_played * 1000.0
                };
                if consumed >= offset && items.len() < limit {
                    if played_at.is_finite() && played_at > 0.0 {
                        if let Value::Object(map) = &mut track {
                            map.insert("playedAt".into(), json!(played_at as u64));
                        }
                    }
                    items.push(track);
                }
                consumed += 1;
            }
            let upstream_more = data.get("has_more") == Some(&json!(true));
            has_more = consumed > offset + items.len() || upstream_more;
            if !upstream_more || items.len() >= limit {
                break;
            }
            let next = js_text(data.get("next_cursor"));
            if next.is_empty() || next == cursor {
                return Err(QishuiError::new(
                    "invalid-response",
                    "Recent-played cursor did not advance",
                ));
            }
            cursor = next;
        }
        Ok(json!({
            "items": items,
            "hasMore": has_more && !items.is_empty(),
            "nextOffset": offset + items.len(),
        }))
    }

    async fn check_tracks(&self, ids: &[String]) -> QishuiResult<Value> {
        let media: Vec<Value> = ids
            .iter()
            .map(|id| json!({ "id": id, "type": "track" }))
            .collect();
        let data = self
            .platform("/media/mcheck/", &json!({ "media_list": media }), None, false)
            .await?;
        let rows = match data.get("media_status_list") {
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        let mut statuses = Vec::with_capacity(rows.len());
        for row in &rows {
            let risk = js_num(path(row, &["risk_info", "risk_result"]));
            let risk_result = if risk.is_finite() { risk as i64 } else { -1 };
            let status = js_num(path(row, &["risk_info", "status"]));
            let status_value = if status.is_finite() { status as i64 } else { 0 };
            statuses.push(json!({
                "id": js_text(row.get("id")),
                "riskResult": risk_result,
                "status": status_value,
            }));
        }
        Ok(json!({ "statuses": statuses }))
    }

    async fn like_song(&self, id: &str, liked: bool) -> QishuiResult<()> {
        if liked {
            self.command(
                "/media/collect/",
                &json!({ "media": [{ "id": id, "type": "track" }], "scene": "", "collect_action": 1 }),
            )
            .await?;
        } else {
            self.command(
                "/media/cancel/collect/",
                &json!({ "media": [{ "id": id, "type": "track" }] }),
            )
            .await?;
        }
        Ok(())
    }

    async fn edit_playlist(&self, operation: &str, id: &str, ids: &[String]) -> QishuiResult<()> {
        let path = match operation {
            "add" => "/playlist/append/",
            "remove" => "/playlist/delete/",
            _ => {
                return Err(QishuiError::new(
                    "unsupported",
                    "Unsupported playlist operation",
                ))
            }
        };
        let media: Vec<Value> = ids
            .iter()
            .map(|track| json!({ "id": track, "type": "track" }))
            .collect();
        self.command(
            path,
            &json!({ "playlist_id": id, "media": media }),
        )
        .await?;
        Ok(())
    }

    async fn dislike_song(&self, id: &str, disliked: bool) -> QishuiResult<()> {
        self.command(
            "/dislike/",
            &json!({
                "item_id": id,
                "author_ids": [],
                "dislike_item_type": "track",
                "action_type": if disliked { 0 } else { 1 },
            }),
        )
        .await?;
        Ok(())
    }

    // ---------- request 分发(api.cjs) ----------

    /// npm 包 `api.request(operation, params)` 的完整移植。
    ///
    /// 返回 `{"ok":true,"data":…}` 或 `{"ok":false,"error":{code,message,…}}`,
    /// 与 `QishuiBridgeResult` 逐字段一致(跨 IPC 只传安全字段)。
    pub async fn request(&self, operation: &str, raw: &Value) -> Value {
        match self.request_inner(operation, raw).await {
            Ok(data) => json!({ "ok": true, "data": data }),
            Err(error) => {
                if operation.starts_with("login") {
                    let mut tag = vec![error.code.to_string()];
                    if let Some(stage) = error.stage {
                        tag.push(stage.to_string());
                    }
                    if let Some(upstream) = &error.upstream_code {
                        tag.push(upstream.clone());
                    }
                    eprintln!("[Qishui] Sign-in operation failed: {}", tag.join(" "));
                }
                json!({ "ok": false, "error": error.to_json() })
            }
        }
    }

    async fn request_inner(&self, operation: &str, raw: &Value) -> QishuiResult<Value> {
        if !is_qishui_operation(operation) {
            return Err(QishuiError::new(
                "unsupported",
                "Unsupported Qishui operation",
            ));
        }
        if !raw.is_object() {
            return Err(QishuiError::new(
                "invalid-response",
                "Invalid Qishui parameters",
            ));
        }

        // TS: `Math.min(raw.limit ?? 30, 100)` —— Math.min 会做 Number() 强转
        let limit_value = match raw.get("limit") {
            Some(v) if !v.is_null() => js_num(Some(v)),
            _ => 30.0,
        }
        .min(100.0);
        if !is_safe_int(limit_value) || limit_value < 1.0 {
            return Err(QishuiError::new("invalid-response", "Invalid Qishui page"));
        }
        let limit = limit_value as usize;

        let offset_value = match raw.get("offset") {
            Some(v) if !v.is_null() => {
                if !is_safe_integer_value(Some(v)) {
                    return Err(QishuiError::new("invalid-response", "Invalid Qishui page"));
                }
                js_num(Some(v))
            }
            _ => 0.0,
        };
        if offset_value < 0.0 || offset_value > 50_000.0 {
            return Err(QishuiError::new("invalid-response", "Invalid Qishui page"));
        }
        let offset = offset_value as usize;

        let id_ops = [
            "song_detail",
            "audio",
            "lyrics",
            "playlist_detail",
            "playlist_tracks",
            "artist_detail",
            "artist_songs",
        ];
        let mut id = String::new();
        if id_ops.contains(&operation) {
            id = id_of(raw.get("id"))?;
        }
        let owner_id = raw
            .get("ownerId")
            .filter(|v| js_truthy(Some(v)))
            .map(|v| js_text(Some(v)))
            .unwrap_or_default();
        if !owner_id.is_empty() && !is_account_id(&owner_id) {
            return Err(QishuiError::new(
                "invalid-response",
                "Invalid Qishui owner ID",
            ));
        }
        let mut query_text: Option<String> = None;
        if operation.starts_with("search") {
            match raw.get("query") {
                Some(Value::String(s)) if s.len() <= 500 => {
                    query_text = Some(s.trim().to_string());
                }
                _ => {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Invalid Qishui search",
                    ))
                }
            }
        }
        if operation.starts_with("login_qr_") && operation != "login_qr_key" {
            let key = raw.get("key").and_then(Value::as_str).unwrap_or("");
            let valid = key.len() == 32
                && key
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            if !valid {
                return Err(QishuiError::new("invalid-response", "Invalid QR key"));
            }
        }

        let user_id_before = self.sessions.get().map(|s| s.user_id);
        let data: Value;

        match operation {
            "login_qr_key" => {
                data = self.auth_start().await?;
            }
            "login_qr_create" => {
                let key = js_text(raw.get("key"));
                data = self.auth_qr(&key)?;
            }
            "login_qr_check" => {
                let key = js_text(raw.get("key"));
                data = self.auth_check(&key).await?;
                if data.get("state").and_then(Value::as_str) == Some("confirmed") {
                    self.feed_clear().await;
                }
            }
            "login_qr_cancel" => {
                let key = js_text(raw.get("key"));
                self.auth_cancel(&key);
                data = Value::Null;
            }
            "login_status" => {
                data = match self.auth_status().await? {
                    Some(user) => serde_json::to_value(&user).unwrap_or(Value::Null),
                    None => Value::Null,
                };
            }
            "logout" => {
                self.auth_logout().await;
                data = Value::Null;
            }
            "song_detail" => {
                data = public_track(&self.track(&id).await?)?;
            }
            "lyrics" => {
                let track = self.track(&id).await?;
                data = track
                    .get("display_info")
                    .and_then(|d| d.get("lyric_info"))
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
            }
            "audio" => {
                let quality = raw.get("quality").and_then(Value::as_str).unwrap_or("");
                if !["standard", "high", "lossless", "hires"].contains(&quality) {
                    return Err(QishuiError::new(
                        "invalid-response",
                        "Invalid Qishui audio quality",
                    ));
                }
                let track = self.track(&id).await?;
                data = self.resolve_audio(&track, quality).await?;
            }
            "playlist_detail" | "playlist_tracks" => {
                let page = self.playlist_tracks(&id, &owner_id, limit, offset).await?;
                if operation == "playlist_detail" {
                    data = page
                        .get("collection")
                        .cloned()
                        .filter(|v| js_truthy(Some(v)))
                        .unwrap_or(Value::Null);
                } else {
                    data = page;
                }
            }
            "feed_modes" => {
                data = self.feed_modes().await?;
            }
            "feed" => {
                let mut options = Map::new();
                if let Some(v) = raw.get("scene") {
                    options.insert("scene".into(), v.clone());
                }
                if let Some(v) = raw.get("preference") {
                    options.insert("preference".into(), v.clone());
                }
                options.insert(
                    "queue".into(),
                    json!(if raw.get("queue").and_then(Value::as_str) == Some("explore") {
                        "explore"
                    } else {
                        "fm"
                    }),
                );
                options.insert("first".into(), json!(raw.get("first") == Some(&json!(true))));
                options.insert("count".into(), json!(limit));
                data = self.feed_songs(&Value::Object(options)).await?;
            }
            "liked_songs" => {
                data = self.liked_songs().await?;
            }
            "like_song" => {
                let song_id = id_of(raw.get("id"))?;
                let liked = raw.get("liked").and_then(Value::as_bool);
                let result = match liked {
                    Some(liked) => self.like_song(&song_id, liked).await,
                    None => Err(QishuiError::new(
                        "invalid-response",
                        "Invalid Qishui boolean",
                    )),
                };
                self.forget_playlist(None).await;
                result?;
                data = Value::Null;
            }
            "playlist_add_tracks" | "playlist_remove_tracks" => {
                let playlist_id = id_of(raw.get("id"))?;
                let ids = media_ids(raw.get("ids"));
                let result = match ids {
                    Ok(ids) => {
                        self.edit_playlist(
                            if operation == "playlist_add_tracks" {
                                "add"
                            } else {
                                "remove"
                            },
                            &playlist_id,
                            &ids,
                        )
                        .await
                    }
                    Err(e) => Err(e),
                };
                self.forget_playlist(Some(&playlist_id)).await;
                result?;
                data = Value::Null;
            }
            "recent_played" => {
                data = self.recent_played(limit, offset).await?;
            }
            "check_tracks" => {
                let ids = media_ids(raw.get("ids"))?;
                data = self.check_tracks(&ids).await?;
            }
            "dislike_song" => {
                let song_id = id_of(raw.get("id"))?;
                let disliked = raw.get("disliked").and_then(Value::as_bool).ok_or_else(|| {
                    QishuiError::new("invalid-response", "Invalid Qishui dislike")
                })?;
                self.dislike_song(&song_id, disliked).await?;
                data = Value::Null;
            }
            "user_playlists" => {
                data = self.user_playlists(limit, offset).await?;
            }
            _ => {
                // search / search_playlists 走 catalog(p.query 为空时直接空页)
                match query_text {
                    Some(q) if q.is_empty() => {
                        data = json!({ "items": [], "hasMore": false, "nextOffset": offset });
                    }
                    Some(q) => {
                        let kind = if operation == "search_playlists" {
                            "playlist"
                        } else {
                            "track"
                        };
                        data = self.search_page(&q, kind, limit, offset).await?;
                    }
                    None => {
                        data = json!({ "items": [], "hasMore": false, "nextOffset": offset });
                    }
                }
            }
        }

        if !["logout", "login_status", "login_qr_check"].contains(&operation)
            && self.sessions.get().map(|s| s.user_id) != user_id_before
        {
            return Err(QishuiError::new(
                "unavailable",
                "Qishui account changed during the request",
            ));
        }
        Ok(data)
    }
}

// ============================ qishui.ts 高层封装 ============================

/// 全局单例(凭据落 library.json,见 [`qishui_session`])。
pub fn global_api() -> &'static QishuiApi {
    static API: OnceLock<QishuiApi> = OnceLock::new();
    API.get_or_init(|| QishuiApi::new(crate::api::qishui_session::library_sessions()))
}

/// TS `qishuiRequest(operation, params)`:白名单外的操作返回固定文案的 unsupported。
pub async fn qishui_request(operation: &str, params: &Value) -> Value {
    if !is_qishui_operation(operation) {
        return json!({
            "ok": false,
            "error": { "code": "unsupported", "message": "不支持的汽水操作" }
        });
    }
    // ipc.ts:`qishuiRequest(operation, params ?? {})`;api.request 对非对象再报
    // invalid-response(array 也算非法)
    let params = if params.is_null() {
        json!({})
    } else {
        params.clone()
    };
    global_api().request(operation, &params).await
}

/// `qishuiImage(raw)`:`{urls:[https://…], uri, template_prefix}` → 完整图片地址。
pub fn qishui_image(raw: &Value) -> String {
    if let Value::String(s) = raw {
        return if s.starts_with("https://") {
            s.clone()
        } else {
            String::new()
        };
    }
    let value = rec(raw);
    let url = value
        .get("urls")
        .and_then(Value::as_array)
        .and_then(|urls| {
            urls.iter()
                .find_map(|u| u.as_str().filter(|s| s.starts_with("https://")))
        })
        .unwrap_or("");
    if url.is_empty() {
        return String::new();
    }
    let uri = js_text(value.get("uri"));
    if !uri.is_empty() && url.ends_with('/') {
        let prefix = js_text(value.get("template_prefix"));
        if prefix.is_empty() {
            format!("{url}{uri}")
        } else {
            format!("{url}{uri}~{prefix}-image.image")
        }
    } else {
        url.to_string()
    }
}

/// `songFromQishui(raw)` → 本项目 `Song`(id 形如 `qishui-<64位数字>`)。
pub fn song_from_qishui(raw: &Value) -> Option<Value> {
    let song = rec(raw);
    let track = match song.get("track_entity") {
        Some(v) if js_truthy(Some(v)) => v,
        _ => song,
    };
    let base = track.get("base_info").map(rec).unwrap_or(&Value::Null);
    let id = {
        let from_base = js_text(base.get("id"));
        if from_base.is_empty() {
            js_text(track.get("id"))
        } else {
            from_base
        }
    };
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let related = track.get("related_info").map(rec).unwrap_or(&Value::Null);
    let album = related.get("album_link").map(rec).unwrap_or(&Value::Null);
    let artists: Vec<&Value> = match related.get("artist_links") {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => path(base, &["song_maker_team", "composers"])
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default(),
    };
    let artist_text = artists
        .iter()
        .map(|a| js_text(rec(a).get("name")))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    let cover = qishui_image(
        track
            .get("display_info")
            .and_then(|d| d.get("cover_url"))
            .unwrap_or(&Value::Null),
    );
    let duration_ms = js_num(base.get("duration_ms")).max(0.0).round();
    let raw_title = js_text(base.get("name"));
    let title = if raw_title.is_empty() {
        "未知".to_string()
    } else {
        raw_title
    };
    let artist = if artist_text.is_empty() {
        "未知".to_string()
    } else {
        artist_text
    };
    Some(json!({
        "id": format!("qishui-{id}"),
        "title": title,
        "artist": artist,
        "album": js_text(album.get("name")),
        "coverUrl": if cover.is_empty() { Value::Null } else { json!(cover) },
        "duration": duration_ms / 1000.0,
        "source": "QISHUI",
        "page": 1,
        "qishuiId": id,
        "addedAt": now_ms() as u64,
    }))
}

/// `playlistFromQishui(raw)` → `{id,name,coverUrl,trackCount,ownerId}`。
pub fn playlist_from_qishui(raw: &Value) -> Option<Value> {
    let item = rec(raw);
    let base = item.get("base_info").map(rec).unwrap_or(&Value::Null);
    let id = js_text(base.get("id"));
    if id.is_empty() {
        return None;
    }
    let owner = path(item, &["relation_info", "owner"]).map(rec).unwrap_or(&Value::Null);
    let raw_name = {
        let t = js_text(base.get("title"));
        if t.is_empty() {
            js_text(base.get("name"))
        } else {
            t
        }
    };
    let cover = qishui_image(
        item.get("display_info")
            .and_then(|d| d.get("url_cover"))
            .unwrap_or(&Value::Null),
    );
    let track_count = item
        .get("resource_cnt")
        .and_then(|r| r.get("track_cnt"))
        .filter(|v| !v.is_null())
        .map(|v| js_num(Some(v)))
        .filter(|f| f.is_finite())
        .map(|f| f as i64);
    let owner_id = {
        let from_base = js_text(base.get("owner_id"));
        if from_base.is_empty() {
            js_text(owner.get("id"))
        } else {
            from_base
        }
    };
    let mut out = json!({
        "id": id,
        "name": if raw_name.is_empty() { "未命名歌单".to_string() } else { raw_name },
        "coverUrl": if cover.is_empty() { Value::Null } else { json!(cover) },
    });
    if let Value::Object(map) = &mut out {
        if let Some(count) = track_count {
            map.insert("trackCount".into(), json!(count));
        }
        if !owner_id.is_empty() {
            map.insert("ownerId".into(), json!(owner_id));
        }
    }
    Some(out)
}

/// `searchSongs(keyword, limit, offset)`(失败静默空列表)。
pub async fn search_songs(keyword: &str, limit: usize, offset: usize) -> Vec<Value> {
    let r = qishui_request(
        "search",
        &json!({ "query": keyword, "limit": limit, "offset": offset }),
    )
    .await;
    if r.get("ok") != Some(&json!(true)) {
        return Vec::new();
    }
    r.get("data")
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(song_from_qishui).collect())
        .unwrap_or_default()
}

/// `getPlaylistTracks(id, limit, offset, ownerId?)` → `{songs, hasMore}`。
pub async fn get_playlist_tracks(
    id: &str,
    limit: usize,
    offset: usize,
    owner_id: Option<&str>,
) -> Value {
    let mut params = json!({ "id": id, "limit": limit, "offset": offset });
    if let Some(owner) = owner_id.filter(|s| !s.is_empty()) {
        params["ownerId"] = json!(owner);
    }
    let r = qishui_request("playlist_tracks", &params).await;
    if r.get("ok") != Some(&json!(true)) {
        return json!({ "songs": [], "hasMore": false });
    }
    let songs: Vec<Value> = r
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(song_from_qishui).collect())
        .unwrap_or_default();
    json!({
        "songs": songs,
        "hasMore": r.get("data").and_then(|d| d.get("hasMore")).and_then(Value::as_bool).unwrap_or(false),
    })
}

/// `getAccount()`:未登录 / 身份缺失 → None。
pub async fn get_account() -> Option<Value> {
    let r = qishui_request("login_status", &json!({})).await;
    if r.get("ok") != Some(&json!(true)) {
        return None;
    }
    let user = rec(r.get("data").unwrap_or(&Value::Null));
    let id = js_text(user.get("id"));
    if id.is_empty() {
        return None;
    }
    Some(json!({
        "userId": id,
        "nickname": js_text(user.get("nickname")),
        "avatar": qishui_image(user.get("avatar").unwrap_or(&Value::Null)),
    }))
}

/// `getAudioUrl(trackId)`:明文直链 + 音质 + 是否试听片段。
pub async fn get_audio_url(track_id: &str) -> Option<Value> {
    let r = qishui_request(
        "audio",
        &json!({ "id": track_id, "quality": "standard" }),
    )
    .await;
    if r.get("ok") != Some(&json!(true)) {
        return None;
    }
    let data = rec(r.get("data").unwrap_or(&Value::Null));
    let url = js_text(data.get("url"));
    if url.is_empty() {
        return None;
    }
    let quality = data.get("quality").and_then(Value::as_str).unwrap_or("standard");
    Some(json!({
        "url": url,
        "quality": quality,
        "preview": data.get("preview").and_then(Value::as_bool).unwrap_or(false),
    }))
}

/// `getUserPlaylists(limit)` → `[{id,name,coverUrl?,count}]`。
pub async fn get_user_playlists(limit: usize) -> Vec<Value> {
    let r = qishui_request("user_playlists", &json!({ "limit": limit, "offset": 0 })).await;
    if r.get("ok") != Some(&json!(true)) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(items) = r
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
    {
        for item in items {
            if let Some(pl) = playlist_from_qishui(item) {
                let id = js_text(pl.get("id"));
                if id.is_empty() {
                    continue;
                }
                let mut entry = json!({
                    "id": id,
                    "name": js_text(pl.get("name")),
                    "count": pl.get("trackCount").and_then(Value::as_i64).unwrap_or(0),
                });
                if let Some(cover) = pl.get("coverUrl").filter(|v| v.is_string()) {
                    if let Value::Object(map) = &mut entry {
                        map.insert("coverUrl".into(), cover.clone());
                    }
                }
                out.push(entry);
            }
        }
    }
    out
}

/// `importPlaylistTracks(id)`:按 50 条分页拉全量(上限 2000)。
pub async fn import_playlist_tracks(id: &str) -> Vec<Value> {
    let mut songs: Vec<Value> = Vec::new();
    let mut offset = 0usize;
    while offset < 2000 {
        let page = get_playlist_tracks(id, 50, offset, None).await;
        let page_songs = page
            .get("songs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let has_more = page.get("hasMore").and_then(Value::as_bool).unwrap_or(false);
        let empty = page_songs.is_empty();
        songs.extend(page_songs);
        if !has_more || empty {
            break;
        }
        offset += 50;
    }
    songs
}

/// `searchSuggest(keyword)`:协议无联想接口,取真实搜索前 5 条作联想词。
pub async fn search_suggest(keyword: &str) -> Vec<String> {
    search_songs(keyword, 5, 0)
        .await
        .iter()
        .map(|s| {
            format!(
                "{} - {}",
                js_text(s.get("title")),
                js_text(s.get("artist"))
            )
        })
        .collect()
}

/// `getLyrics(trackId)`:逐字歌词 `[行起点,行时长]<字起点,字时长,?>字…`。
pub fn parse_qishui_lyrics(content: &str) -> Vec<Value> {
    let mut lines = Vec::new();
    for raw in content.split('\n') {
        let line = raw.trim();
        // /^\[(\d+),(\d+)\](.*)$/
        if !line.starts_with('[') {
            continue;
        }
        let Some(close) = line.find(']') else { continue };
        let header = &line[1..close];
        let Some((start_text, _dur_text)) = header.split_once(',') else {
            continue;
        };
        if start_text.is_empty()
            || !start_text.bytes().all(|b| b.is_ascii_digit())
            || _dur_text.is_empty()
            || !_dur_text.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let Ok(line_start) = start_text.parse::<i64>() else {
            continue;
        };
        let body = &line[close + 1..];
        let mut text = String::new();
        let mut word_times: Vec<i64> = Vec::new();
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'<' {
                i += 1;
                continue;
            }
            let Some(gt) = body[i..].find('>') else { break };
            let inner = &body[i + 1..i + gt];
            let parts: Vec<&str> = inner.split(',').collect();
            let ok = parts.len() >= 3
                && parts[0].bytes().all(|b| b.is_ascii_digit())
                && parts[1].bytes().all(|b| b.is_ascii_digit())
                && (parts[2].is_empty() || parts[2].bytes().all(|b| b.is_ascii_digit()))
                && !parts[0].is_empty()
                && !parts[1].is_empty();
            if !ok {
                i += gt + 1;
                continue;
            }
            let word_start = line_start + parts[0].parse::<i64>().unwrap_or(0);
            let rest_start = i + gt + 1;
            let rest_end = body[rest_start..]
                .find('<')
                .map(|off| rest_start + off)
                .unwrap_or(body.len());
            let chunk = &body[rest_start..rest_end];
            for ch in chunk.chars() {
                if !ch.is_whitespace() {
                    word_times.push(word_start);
                }
                text.push(ch);
            }
            i = rest_end;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        lines.push(json!({
            "timeMs": line_start,
            "text": trimmed,
            "wordTimes": word_times,
        }));
    }
    lines
}

/// `getLyrics(trackId)`(失败静默空列表)。
pub async fn get_lyrics(track_id: &str) -> Vec<Value> {
    let r = qishui_request("lyrics", &json!({ "id": track_id })).await;
    let content = if r.get("ok") == Some(&json!(true)) {
        js_text(path(r.get("data").unwrap_or(&Value::Null), &["lyric_entity", "content"]))
    } else {
        String::new()
    };
    if content.is_empty() {
        return Vec::new();
    }
    parse_qishui_lyrics(&content)
}

/// 头像写回资料(等价 ipc.ts `setProfile('qishui', …)`)。
pub fn profile_for_account(account: &Value) -> Value {
    let avatar = cover_proxy_url(
        account
            .get("avatar")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty()),
    )
    .unwrap_or_default();
    json!({
        "uid": js_text(account.get("userId")),
        "nickname": js_text(account.get("nickname")),
        "avatar": avatar,
    })
}
