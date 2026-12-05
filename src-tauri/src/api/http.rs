//! 通用 HTTP 基础层(与具体平台无关,供后续各平台 API 客户端共用)。
//!
//! - 全局懒初始化的 `reqwest::Client`:15s 超时、固定 Chrome UA、重定向限制 5 次。
//! - [`http_post_json`] / [`http_get_json`]:POST/GET 并解析 JSON 的便捷助手。
//! - Set-Cookie 解析进全局 cookie jar(`domain → name → value`),以及
//!   [`cookie_header_for`] 按域名组装 Cookie 头。

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use reqwest::header::{HeaderMap, SET_COOKIE};
use serde_json::Value;

/// 默认桌面 UA(与 Electron 端 netease.ts 的 UA 常量一致)。
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// 全局共享的 HTTP 客户端(懒初始化)。
pub fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(DEFAULT_USER_AGENT)
            // 重定向上限,避免意外跟随跳转或死循环(跨域重定向时敏感头按 reqwest 默认策略处理)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("reqwest::Client build failed")
    })
}

// ============ 错误类型 ============

#[derive(Debug)]
pub struct HttpError(pub String);

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP error: {}", self.0)
    }
}

impl std::error::Error for HttpError {}

impl From<reqwest::Error> for HttpError {
    fn from(e: reqwest::Error) -> Self {
        HttpError(e.to_string())
    }
}

pub type HttpResult<T> = Result<T, HttpError>;

// ============ 原始请求(响应附带 Set-Cookie 列表) ============

/// 原始文本响应:`set_cookies` 为响应中全部 Set-Cookie 头原值(供调用方自行合并)。
pub struct HttpResponse {
    pub status: u16,
    pub text: String,
    pub set_cookies: Vec<String>,
}

/// POST 原始字节,返回文本 + Set-Cookie 列表(超时/状态码检查与客户端一致)。
pub async fn http_post_text(url: &str, body: &[u8], headers: &HeaderMap) -> HttpResult<HttpResponse> {
    send(reqwest::Method::POST, url, body, headers).await
}

/// GET 原始请求,返回文本 + Set-Cookie 列表。
pub async fn http_get_text(url: &str, headers: &HeaderMap) -> HttpResult<HttpResponse> {
    send(reqwest::Method::GET, url, &[], headers).await
}

async fn send(
    method: reqwest::Method,
    url: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> HttpResult<HttpResponse> {
    let mut req = client().request(method, url).headers(headers.clone());
    if !body.is_empty() {
        req = req.body(body.to_vec());
    }
    let resp = req.send().await?;
    let status = resp.status().as_u16();
    let set_cookies: Vec<String> = resp
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(|s| s.to_string()))
        .collect();
    let text = resp.text().await?;
    // 顺带合并进通用 jar(按 URL host 归属),供不需要自管 cookie 的调用方直接使用
    let host = url_host(url);
    for sc in &set_cookies {
        merge_set_cookie(host, sc);
    }
    if !(200..300).contains(&status) {
        return Err(HttpError(format!("HTTP {status}: {}", head(&text, 200))));
    }
    Ok(HttpResponse {
        status,
        text,
        set_cookies,
    })
}

// ============ JSON 便捷封装 ============

/// POST 字节体并解析 JSON 响应。
pub async fn http_post_json(url: &str, body_bytes: Vec<u8>, headers: &HeaderMap) -> HttpResult<Value> {
    let resp = http_post_text(url, &body_bytes, headers).await?;
    serde_json::from_str(&resp.text).map_err(|e| HttpError(format!("JSON parse error: {e}")))
}

/// GET 并解析 JSON 响应。
pub async fn http_get_json(url: &str, headers: &HeaderMap) -> HttpResult<Value> {
    let resp = http_get_text(url, headers).await?;
    serde_json::from_str(&resp.text).map_err(|e| HttpError(format!("JSON parse error: {e}")))
}

// ============ 通用 cookie jar ============

/// 全局 cookie jar:domain(host)→ (name → value)。
static COOKIE_JAR: OnceLock<Mutex<HashMap<String, HashMap<String, String>>>> = OnceLock::new();

/// 解析单条 Set-Cookie 头:取 `;` 前第一段,按第一个 `=` 切 name/value。
pub fn parse_set_cookie(set_cookie: &str) -> Option<(String, String)> {
    let first = set_cookie.split(';').next().unwrap_or("");
    let idx = first.find('=')?;
    if idx == 0 {
        return None;
    }
    let name = first[..idx].trim();
    let value = first[idx + 1..].trim();
    if name.is_empty() || value.is_empty() {
        None
    } else {
        Some((name.to_string(), value.to_string()))
    }
}

/// 把一条 Set-Cookie 合并进 jar(归属到 `host`)。
pub fn merge_set_cookie(host: &str, set_cookie: &str) {
    let Some((name, value)) = parse_set_cookie(set_cookie) else {
        return;
    };
    let jar = COOKIE_JAR.get_or_init(|| Mutex::new(HashMap::new()));
    let mut jar = jar.lock().unwrap_or_else(|e| e.into_inner());
    jar.entry(host.to_string()).or_default().insert(name, value);
}

/// 按域名列表组装 Cookie 头(如 `&["music.163.com", "interface.music.163.com"]`)。
pub fn cookie_header_for(domains: &[&str]) -> String {
    let jar = COOKIE_JAR.get_or_init(|| Mutex::new(HashMap::new()));
    let jar = jar.lock().unwrap_or_else(|e| e.into_inner());
    let mut pairs = Vec::new();
    for domain in domains {
        if let Some(cookies) = jar.get(*domain) {
            for (k, v) in cookies {
                pairs.push(format!("{k}={v}"));
            }
        }
    }
    pairs.join("; ")
}

// ============ 小工具 ============

/// 从 URL 提取 host(不含端口)。
pub fn url_host(url: &str) -> &str {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    after_scheme
        .split(|c| c == '/' || c == ':' || c == '?')
        .next()
        .unwrap_or("")
}

/// 取字符串前 n 个字符(错误消息里截断响应体用,避免破坏 UTF-8 边界)。
pub fn head(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// application/x-www-form-urlencoded 百分号编码。
/// 本项目的取值(base64/hex/数字)不含空格;空格按 `%20` 处理足够安全。
pub fn form_urlencode(s: &str) -> String {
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

/// 封面代理 URL(与 media::protocol::cover_proxy_url 同语义的轻量版)。
/// api 层不依赖 media 模块,以免测试以  独立挂载时缺模块编不过。
pub fn cover_proxy_url(cover: Option<&str>) -> Option<String> {
    let cover = cover?;
    if cover.is_empty() {
        return None;
    }
    if cover.starts_with("bmedia://") || cover.starts_with("data:") {
        return Some(cover.to_string());
    }
    Some(format!("bmedia://img/?url={}", form_urlencode(cover)))
}
