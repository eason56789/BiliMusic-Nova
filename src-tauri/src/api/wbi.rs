//! Bilibili WBI 签名(精确移植 `src/main/api/wbi.ts`,该 TS 移植自安卓端 WbiSign.kt)。
//!
//! 参考: <https://github.com/SocialSisterYi/bilibili-API-collect/blob/master/docs/misc/sign/wbi.md>
//!
//! 对拍:`tests/bili_duipai.rs` 用 esbuild 打包的 TS 原实现(`.w/wbi.cjs`)喂固定
//! img_key/sub_key/参数,把 TS 产物(query+mixinKey 串、w_rid)作为常量逐字节断言。
//!
//! 与 TS 的差异(均不影响签名结果):
//! - `dayOfYear` TS 用本地时区,std 无本地时区 API,改用 UTC 日序——仅用于"按天缓存"
//!   的翻转时机;
//! - `getMixinKeyFromServer` / `refreshWbiKey` 的失败从"抛异常"改为 `HttpResult::Err`。

use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};
use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use serde_json::Value;

use super::http::{self, HttpError, HttpResult};

/// wbi.ts 的 MIXIN_KEY_ENC_TAB。
const MIXIN_KEY_ENC_TAB: [usize; 32] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13,
];

/// wbi.ts getMixinKey:按表重排 orig 的字符。
/// TS `orig[i]` 按 UTF-16 码元索引(越界得空串);密钥是 URL 文件名(ASCII hex),
/// 码元索引与字符索引一致,故用 `chars().nth(i)` 等价实现。
pub fn get_mixin_key(orig: &str) -> String {
    MIXIN_KEY_ENC_TAB
        .iter()
        .filter_map(|&i| orig.chars().nth(i))
        .collect()
}

/// md5 十六进制小写(TS `createHash('md5').update(input, 'utf8').digest('hex')`)。
pub fn md5_hex(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// TS `encodeURIComponent` 的精确移植:
/// 不转义 `A-Za-z0-9-_.!~*'()`,其余按 UTF-8 字节输出大写 `%XX`(空格 → `%20`)。
/// 注意 Rust 的 `form_urlencode` 会额外转义 `!'()*`,所以 wbi 侧必须用本函数。
pub fn ts_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*'
            | b'\'' | b'(' | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// wbi.ts urlEncode = `encodeURIComponent` 后再把 `!'()*` 替换为大写 `%XX`,
/// 等价于未转义集收窄为 `A-Za-z0-9-_.~`。
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// TS `value.replace(/[!'()*]/g, '')`:参与签名的取值剔除这五个字符(键不剔除)。
fn strip_sign_chars(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '!' | '\'' | '(' | ')' | '*'))
        .collect()
}

/// wbi.ts extractFileName:取 URL 最后一段,去掉最后一个 `.` 起的扩展名。
fn extract_file_name(url: &str) -> String {
    let last = url.rsplit('/').next().unwrap_or("");
    match last.rfind('.') {
        Some(dot) => last[..dot].to_string(),
        None => last.to_string(),
    }
}

/// 当天在年内的序号(TS dayOfYear)。见模块注释:UTC 近似,仅作缓存翻转依据。
fn day_of_year() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    // civil_from_days(Howard Hinnant 算法):unix 天数 → (y, m, d)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let d = doy - (153 * mp + 2) / 5 + 1;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let before_month: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let mut doy_year = before_month[(m - 1) as usize] + d;
    if leap && m > 2 {
        doy_year += 1;
    }
    doy_year
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ============ 密钥缓存(TS cachedMixinKey / cacheDay / lastGoodKey) ============

struct WbiCache {
    mixin_key: Option<String>,
    day: i64,
}

static WBI_CACHE: OnceLock<Mutex<WbiCache>> = OnceLock::new();
static LAST_GOOD_KEY: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn wbi_cache() -> &'static Mutex<WbiCache> {
    WBI_CACHE.get_or_init(|| Mutex::new(WbiCache { mixin_key: None, day: -1 }))
}

fn last_good_key() -> &'static Mutex<Option<String>> {
    LAST_GOOD_KEY.get_or_init(|| Mutex::new(None))
}

fn nav_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    h.insert(REFERER, HeaderValue::from_static("https://www.bilibili.com/"));
    h
}

/// TS getMixinKeyFromServer:按天缓存;未登录时 nav code=-101 但 wbi_img 依然存在;
/// 当天拉取失败时兜底沿用最近一次成功密钥(不写入当日缓存,保证自愈)。
pub async fn get_mixin_key_from_server() -> HttpResult<String> {
    let today = day_of_year();
    {
        let cache = wbi_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(key), &day) = (&cache.mixin_key, &cache.day) {
            if day == today {
                return Ok(key.clone());
            }
        }
    }
    let fallback_reason: String = match http::http_get_json("https://api.bilibili.com/x/web-interface/nav", &nav_headers()).await {
        Ok(json) => {
            let img_url = json
                .pointer("/data/wbi_img/img_url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let sub_url = json
                .pointer("/data/wbi_img/sub_url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let img_key = extract_file_name(img_url);
            let sub_key = extract_file_name(sub_url);
            if !img_key.is_empty() && !sub_key.is_empty() {
                let mixin_key = get_mixin_key(&format!("{img_key}{sub_key}"));
                {
                    let mut cache = wbi_cache().lock().unwrap_or_else(|e| e.into_inner());
                    cache.mixin_key = Some(mixin_key.clone());
                    cache.day = today;
                }
                *last_good_key().lock().unwrap_or_else(|e| e.into_inner()) = Some(mixin_key.clone());
                return Ok(mixin_key);
            }
            format!(
                "failed to get keys, code: {}",
                json.get("code").and_then(Value::as_i64).unwrap_or(0)
            )
        }
        Err(e) => e.0,
    };
    // 拉取失败:沿用最近一次成功的密钥(可能过期但大概率仍有效,服务端判失效会走 -403 重试)
    if let Some(key) = last_good_key().lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Ok(key);
    }
    Err(HttpError(format!("WBI 密钥获取失败(无法访问 B 站): {fallback_reason}")))
}

/// TS refreshWbiKey:清空当日缓存后重新拉取。
pub async fn refresh_wbi_key() -> HttpResult<String> {
    {
        let mut cache = wbi_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.mixin_key = None;
        cache.day = -1;
    }
    get_mixin_key_from_server().await
}

// ============ 签名核心 ============

/// TS wbiSign 的产物。
#[derive(Debug, Clone, PartialEq)]
pub struct SignedParams {
    /// 参与签名的规范化 query:键升序、`urlEncode(k)=urlEncode(值剔除 !'()*)`、含 wts。
    /// 服务端校验的就是 `md5(query + mixin_key)`。
    pub query: String,
    /// TS 返回对象 `{ ...p, w_rid }`:原参数顺序 + wts + w_rid(拼 GET URL 用)。
    pub pairs: Vec<(String, String)>,
    /// `md5(query + mixin_key)`。
    pub w_rid: String,
}

/// wbiSign 纯核心:注入固定 mixin_key/wts 供对拍(`tests/bili_duipai.rs`)。
pub fn wbi_sign_pairs(params: &[(String, String)], mixin_key: &str, wts: i64) -> SignedParams {
    let mut with_wts: Vec<(String, String)> = params.to_vec();
    with_wts.push(("wts".to_string(), wts.to_string()));
    // TS Object.keys(p).sort():UTF-16 码元字典序;键为 ASCII 时与 Rust 字节序一致,排序稳定
    let mut sorted = with_wts.clone();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let query = sorted
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(&strip_sign_chars(v))))
        .collect::<Vec<_>>()
        .join("&");
    let w_rid = md5_hex(&format!("{query}{mixin_key}"));
    let mut pairs = params.to_vec();
    pairs.push(("wts".to_string(), wts.to_string()));
    pairs.push(("w_rid".to_string(), w_rid.clone()));
    SignedParams { query, pairs, w_rid }
}

/// TS wbiSign(wts 取当前秒级时间戳,密钥走按天缓存)。
pub async fn wbi_sign(params: &[(String, String)]) -> HttpResult<SignedParams> {
    let mixin_key = get_mixin_key_from_server().await?;
    Ok(wbi_sign_pairs(params, &mixin_key, now_secs()))
}

/// wbi.ts buildQuery:`encodeURIComponent(k)=encodeURIComponent(v)` 直拼
/// (注意与 url_encode 不同,`!'()*` 保持字面量)。
pub fn build_query(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                ts_encode_component(k),
                ts_encode_component(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}
