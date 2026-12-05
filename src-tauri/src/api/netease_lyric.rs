//! 网易云歌词接口(P2 移植自 Electron 端 `src/main/api/netease.ts` 的 getLyricNew,
//! TS 627-649)。
//!
//! - 端点:**EAPI** `POST /song/lyric/v1`(注意不是 weapi;TS getLyricNew 走 callEApi)
//! - 载荷键序与 TS `JSON.stringify`(插入序)一致:
//!   `{"id":"<songId>","cp":"false","lv":"0","tv":"1","rv":"0","yv":"1","ytv":"1","yrv":"0"}`
//! - 返回形状与 TS `NeteaseLyric` 一致:`{ lrc: string, yrc?: string, tlyric?: string }`
//!   (yrc/tlyric 缺省时键不存在,等价 TS undefined)
//!
//! 说明:netease.rs 的 `eapi_post`/`base_headers` 为私有(该文件冻结不可改),
//! 本文件用其公开导出(`netease::cookies` / `netease::has_login` /
//! `netease_crypto::eapi` / `http::*`)等价复刻请求封装;全局 cookie 状态与
//! netease.rs 共享(登录态、指纹 cookie 生效)。Set-Cookie 由 `http::send`
//! 自动合入通用 jar;netease.rs 私有 map 的响应侧合并在此路径不可见,但
//! getLyricNew 为匿名可用接口,不受影响。加密路径已由
//! `src-tauri/tests/netease_duipai.rs` 的 crypto::eapi 字节级对拍覆盖。

use serde_json::{Map, Value};

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, COOKIE, REFERER, USER_AGENT,
};

use super::http::{self, HttpError, HttpResult};
use super::netease as netease_api;
use super::netease_crypto as crypto;

/// PC 网页 UA(与 netease.rs 常量 UA 一致)
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

fn code_of(json: &Value) -> Option<i64> {
    json.get("code").and_then(Value::as_i64)
}

/// 公共请求头:UA / Referer / Accept / Accept-Language(TS request() 固定四项)。
fn base_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(UA));
    headers.insert(REFERER, HeaderValue::from_static("https://music.163.com"));
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static("zh-CN,zh-Hans;q=0.9"),
    );
    headers
}

/// 按需附加 Cookie 头(TS:cookie 非空才写入)。
fn add_cookie_header(headers: &mut HeaderMap) -> HttpResult<()> {
    let cookie: String = netease_api::cookies()
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    if !cookie.is_empty() {
        let value = HeaderValue::from_str(&cookie)
            .map_err(|e| HttpError(format!("invalid cookie header: {e}")))?;
        headers.insert(COOKIE, value);
    }
    Ok(())
}

/// TS callEApi(经 netease.rs `eapi_post` 同构复刻):EAPI POST
/// `https://interface.music.163.com/eapi{path}`,体为 `params=<大写hex>`。
async fn eapi_post(path: &str, payload_json: &str) -> HttpResult<Value> {
    let p = if let Some(stripped) = path.strip_prefix('/') {
        stripped.to_string()
    } else {
        path.to_string()
    };
    let url = format!("https://interface.music.163.com/eapi/{p}");
    let params = crypto::eapi(&format!("/eapi/{p}"), payload_json);
    let mut headers = base_headers();
    add_cookie_header(&mut headers)?;
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let body = format!("params={}", http::form_urlencode(&params));
    let resp = http::http_post_text(&url, body.as_bytes(), &headers).await?;
    serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}; body: {}", http::head(&resp.text, 200))))
}

/// TS ensureWeapiSession:GET `https://music.163.com/` 预热会话(HTML,忽略结果)。
async fn ensure_weapi_session() {
    let mut headers = base_headers();
    let _ = add_cookie_header(&mut headers);
    let _ = http::http_get_text("https://music.163.com/", &headers).await;
}

/// TS getLyricNew(627-649):EAPI `/song/lyric/v1` 拉歌词(lrc/yrc/tlyric)。
/// code 301 且已登录时预热会话后重试一次。返回 `{lrc, yrc?, tlyric?}`,
/// lrc 恒为字符串(缺省空串),yrc/tlyric 键仅在服务端给出时存在。
pub async fn get_netease_lyric(song_id: u64) -> HttpResult<Value> {
    let payload = format!(
        "{{\"id\":\"{song_id}\",\"cp\":\"false\",\"lv\":\"0\",\"tv\":\"1\",\"rv\":\"0\",\"yv\":\"1\",\"ytv\":\"1\",\"yrv\":\"0\"}}"
    );
    let call = || eapi_post("/song/lyric/v1", &payload);
    let mut json = call().await?;
    if code_of(&json) == Some(301) && netease_api::has_login() {
        ensure_weapi_session().await;
        json = call().await?;
    }
    let mut out = Map::new();
    out.insert(
        "lrc".to_string(),
        Value::String(
            json.pointer("/lrc/lyric")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
    );
    if let Some(yrc) = json.pointer("/yrc/lyric").and_then(Value::as_str) {
        out.insert("yrc".to_string(), Value::String(yrc.to_string()));
    }
    if let Some(tlyric) = json.pointer("/tlyric/lyric").and_then(Value::as_str) {
        out.insert("tlyric".to_string(), Value::String(tlyric.to_string()));
    }
    Ok(Value::Object(out))
}
