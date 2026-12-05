//! QQ 音乐取流(P2 前置切片:移植自 Electron 端 `src/main/api/qqmusic.ts` 的
//! `postMusicu`(TS 55-70)与 `getQqSongUrl`(TS 321-348);消费侧形态参考
//! `src/main/audio.ts` QQMUSIC 分支(TS 461-480)。
//!
//! 与 TS 的差异(有意为之):
//! - 本切片只做匿名取流(uin 固定 `'0'`、`loginflag: 3`);登录 cookie
//!   (qm_keyst → 真实 uin + `loginflag: 1`)由后续全量移植的 `qqmusic.rs` 接入。
//! - `quality` 参数是音质档提示:TS 匿名请求不带 `filename`,由服务端按版权
//!   下发(响应 filename 形如 `C400*.m4a` / `M500*.mp3` / `M800*.flac` /
//!   `RS02*.flac`,音质标签按扩展名反推)。Rust 侧显式给定可映射档位时才在
//!   param 里附带 `filename` 请求该档;默认 `""` 走 TS 原样请求,逐字段一致。
//!
//! 完整 qqmusic(搜索/评论/榜单/扫码登录)由后续移植拥有 `qqmusic.rs` 命名,
//! 本文件只承载取流链路。

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, REFERER, USER_AGENT};
use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult};

/// 匿名取流 guid(TS `QQ_GUID`:CgiGetVkey 要求纯数字)。
const QQ_GUID: &str = "10000";

/// purl 相对路径的默认 sip 主机(TS getQqSongUrl 的 `?? 'http://aqqmusic.tc.qq.com/'`)。
const DEFAULT_SIP: &str = "http://aqqmusic.tc.qq.com/";

/// 无音源错误码(TS audio.ts QQMUSIC 分支的 `throw new Error('qq-no-source')`,
/// 渲染层按该字符串跨平台垫底)。
pub const QQ_NO_SOURCE: &str = "qq-no-source";

// ============ 纯函数:filename 前缀映射表(可单测) ============

/// 音质档 → vkey `filename` 的 (前缀, 扩展名)。
/// 社区通用档位约定:M500=mp3(128/320 由服务端按版权定档)、C400=m4a、
/// M800=flac 无损、RS02=Hi-Res 母带(同为 flac 扩展名)。
/// 返回 `None` 表示不带 `filename`(TS 匿名原样请求,`""`/未知档)。
pub fn qq_filename_parts(quality: &str) -> Option<(&'static str, &'static str)> {
    match quality.trim().to_ascii_lowercase().as_str() {
        "128" | "320" | "mp3" => Some(("M500", "mp3")),
        "m4a" | "aac" => Some(("C400", "m4a")),
        "flac" | "lossless" => Some(("M800", "flac")),
        "hires" | "rs02" => Some(("RS02", "flac")),
        _ => None,
    }
}

/// 音质档 + songmid → CgiGetVkey 的 `filename` 请求值(如 `M800xxx.flac`)。
pub fn qq_request_filename(songmid: &str, quality: &str) -> Option<String> {
    qq_filename_parts(quality).map(|(prefix, ext)| format!("{prefix}{songmid}.{ext}"))
}

/// 响应 filename → 音质标签(TS qqmusic.ts 346:按扩展名判断;
/// M800*/RS02* 等 flac 档同落 FLAC,C400* 落 M4A,其余 MP3)。
pub fn qq_quality_label(filename: &str) -> &'static str {
    if filename.ends_with(".flac") {
        "FLAC"
    } else if filename.ends_with(".m4a") {
        "M4A"
    } else {
        "MP3"
    }
}

// ============ 取流(TS getQqSongUrl,qqmusic.ts 321-348) ============

/// 匿名 vkey 取流。返回 `{ url, quality }`(quality 形如 `QQ音乐 MP3`,与
/// audio.ts 消费形态一致);purl 为空(VIP 专享/无版权)时返回
/// `Err(HttpError(QQ_NO_SOURCE))`(镜像 TS 返回 null → audio.ts throw)。
pub async fn get_qq_song_url(songmid: &str, quality: &str) -> HttpResult<Value> {
    let uin = "0"; // 匿名(TS getQqUin() 无登录态时返回 '0')
    let mut param = json!({
        "guid": QQ_GUID,
        "songmid": [songmid],
        "songtype": [0],
        "uin": uin,
        // TS:loginflag = qqCookie ? 1 : 3 —— 本切片恒匿名
        "loginflag": 3,
        "platform": "20",
    });
    // 显式音质档才附带 filename;默认 "" 与 TS 请求逐字段一致
    if let Some(filename) = qq_request_filename(songmid, quality) {
        param["filename"] = json!(filename);
    }
    let body = json!({
        // TS getQqSongUrl 的 comm 指纹(ct24/cv0,与搜索的 ct19/cv1859 不同)
        "comm": { "ct": "24", "cv": "0", "uin": uin, "format": "json" },
        "req": {
            "module": "vkey.GetVkeyServer",
            "method": "CgiGetVkey",
            "param": param,
        },
    });

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    let body_bytes =
        serde_json::to_vec(&body).map_err(|e| HttpError(format!("serialize error: {e}")))?;
    let json =
        http::http_post_json("https://u.y.qq.com/cgi-bin/musicu.fcg", body_bytes, &headers).await?;

    // TS:json?.req?.data?.midurlinfo?.[0]?.purl
    let data = json.pointer("/req/data");
    let purl = data
        .and_then(|d| d.pointer("/midurlinfo/0/purl"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if purl.is_empty() {
        return Err(HttpError(QQ_NO_SOURCE.to_string()));
    }
    // TS:sip?.[0] ?? 默认主机;空串按原样保留(与 ?? 只兜 null/undefined 一致)
    let sip = data
        .and_then(|d| d.get("sip"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_SIP);
    // purl 是相对路径带查询串,拼 sip 主机;http 主机既有 aqqmusic 也有流媒体域名
    let url = if purl.starts_with("http") {
        purl.to_string()
    } else {
        format!("{sip}{purl}")
    };
    let filename = data
        .and_then(|d| d.pointer("/midurlinfo/0/filename"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(json!({
        "url": url,
        "quality": format!("QQ音乐 {}", qq_quality_label(filename)),
    }))
}
