//! 酷狗取流 + 基础搜索(P2 前置切片:移植自 Electron 端 `src/main/api/kugou.ts`
//! 的 `fetchKugouSongInfo`/`getKugouSongUrl`(TS 261-325)与 `searchKugouSongs`
//! 的请求侧(TS 57-67);消费侧形态参考 `src/main/audio.ts` KUGOU 分支
//! (TS 483-501)。
//!
//! 与 TS 的差异(有意为之):
//! - TS 的 `kgInfoCache`(直链带签名,8 分钟过期)属播放器缓存层,归后续全量
//!   移植的 `kugou.rs`;本切片每次直连。
//! - `kugou_search_basic` 只作为测试助手取真实 hash(返回裁剪后的字段);
//!   完整搜索(Song→Song 映射、vipOnly/favCount 等)归 P2。
//! - 头图 `normalizeKugouCover` 的 `{size}` 与尺寸段归一在本文件内移植
//!   (手写扫描,不引 regex 依赖),供 album_img 字段直接可用。

use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult};

/// 无音源错误码(TS audio.ts KUGOU 分支的 `throw new Error('kugou-no-source')`,
/// 渲染层按该字符串跨平台垫底)。
pub const KUGOU_NO_SOURCE: &str = "kugou-no-source";

// ============ 请求头(TS:UA + Referer) ============

/// 取流走 `https://m.kugou.com/`,搜索走 `https://www.kugou.com/`(TS 各分支)。
fn kugou_headers(referer: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    if let Ok(v) = HeaderValue::from_str(referer) {
        headers.insert(REFERER, v);
    }
    headers
}

// ============ 纯函数:响应解析与封面归一(可单测) ============

/// TS `normalizeKugouCover`(kugou.ts 37-46):替换 `{size}` 占位;带 `/三位数字/`
/// 尺寸段的 kugou.com 链接统一换成 480 档(只替换第一处,与 `.replace(re, ..)` 一致)。
pub fn normalize_kugou_cover(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.contains("{size}") {
        return s.replace("{size}", "480");
    }
    if s.contains("kugou.com") {
        // 手写扫描第一个 "/ddd/" 段('/' 与 ASCII 数字均为单字节,多字节字符的
        // 连续字节 >= 0x80,不会误命中)
        let b = s.as_bytes();
        let mut i = 0;
        while i + 5 <= b.len() {
            if b[i] == b'/'
                && b[i + 1].is_ascii_digit()
                && b[i + 2].is_ascii_digit()
                && b[i + 3].is_ascii_digit()
                && b[i + 4] == b'/'
            {
                return format!("{}/480/{}", &s[..i], &s[i + 5..]);
            }
            i += 1;
        }
    }
    s.to_string()
}

/// getSongInfo.php 响应字段提取(TS fetchKugouSongInfo 的解析段):
/// 直链 / 音质标签 / 封面 / 扩展名 / 歌名 / 时长。
/// 返回 `None` 表示缺 url(VIP 专享/无版权,TS 的 null 分支)。
pub fn kugou_info_from_json(json: &Value) -> Option<Value> {
    let url = json
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if url.is_empty() {
        return None;
    }
    let br = json.get("bitRate").and_then(Value::as_f64).unwrap_or(0.0);
    let ext = json
        .get("extName")
        .and_then(Value::as_str)
        .unwrap_or("mp3")
        .to_ascii_lowercase();
    // TS 291:ext flac → 酷狗 FLAC,否则按 bitRate 分档
    let quality = if ext == "flac" {
        "酷狗 FLAC"
    } else if br >= 320.0 {
        "酷狗 320k"
    } else if br >= 192.0 {
        "酷狗 192k"
    } else {
        "酷狗 128k"
    };
    // 专辑/封面:albumImg → album_img → imgUrl → img(TS 的 img ?? imgUrl 兜底,
    // 响应实测两种键名都可能出现),过一遍 {size}/尺寸段归一
    let album_img = ["albumImg", "album_img", "imgUrl", "img"]
        .iter()
        .find_map(|k| json.get(*k).and_then(Value::as_str))
        .map(normalize_kugou_cover)
        .unwrap_or_default();
    let name = ["songName", "fileName", "title"]
        .iter()
        .find_map(|k| json.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    let time_length = json.get("timeLength").and_then(Value::as_i64).unwrap_or(0);
    Some(json!({
        "url": url,
        "quality": quality,
        "album_img": album_img,
        "ext": ext,
        "name": name,
        "time_length": time_length,
    }))
}

// ============ 取流(TS getKugouSongUrl,kugou.ts 319-325) ============

/// 酷狗取流:GET m.kugou.com getSongInfo.php,免费曲目返回 128k/320k mp3 或
/// flac 直链;VIP 专享/无版权/请求失败 → `Err(HttpError(KUGOU_NO_SOURCE))`
/// (镜像 TS 任一环节失败归 null → audio.ts KUGOU 分支 throw)。
pub async fn get_kugou_song_url(hash: &str) -> HttpResult<Value> {
    let url = format!(
        "https://m.kugou.com/app/i/getSongInfo.php?cmd=playInfo&hash={}",
        http::form_urlencode(hash)
    );
    match http::http_get_json(&url, &kugou_headers("https://m.kugou.com/")).await {
        Ok(json) => kugou_info_from_json(&json).ok_or_else(|| HttpError(KUGOU_NO_SOURCE.to_string())),
        Err(_) => Err(HttpError(KUGOU_NO_SOURCE.to_string())),
    }
}

// ============ 基础搜索(测试助手:取真实 hash 用) ============

/// 基础搜索(songsearch.kugou.com song_search_v2,公开匿名;完整搜索移植归
/// 后续 kugou.rs)。返回
/// `{ keyword, total, lists: [{ hash, sq_hash, hq_hash, name, singer, album, duration }] }`,
/// hash 一律大写(TS 73:SQFileHash || HQFileHash || FileHash 同序大写)。
pub async fn kugou_search_basic(keyword: &str) -> HttpResult<Value> {
    let url = format!(
        "https://songsearch.kugou.com/song_search_v2?keyword={}&page=1&pagesize=30&platform=WebFilter&format=json",
        http::form_urlencode(keyword)
    );
    let json = http::http_get_json(&url, &kugou_headers("https://www.kugou.com/")).await?;
    let lists = json
        .pointer("/data/lists")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total = json
        .pointer("/data/total")
        .and_then(Value::as_i64)
        .unwrap_or(lists.len() as i64);
    let items: Vec<Value> = lists
        .iter()
        .map(|it| {
            let upper = |k: &str| {
                it.get(k)
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_uppercase())
                    .unwrap_or_default()
            };
            json!({
                "hash": upper("FileHash"),
                "sq_hash": upper("SQFileHash"),
                "hq_hash": upper("HQFileHash"),
                "name": it.get("SongName").and_then(Value::as_str).unwrap_or(""),
                "singer": it.get("SingerName").and_then(Value::as_str).unwrap_or(""),
                "album": it.get("AlbumName").and_then(Value::as_str).unwrap_or(""),
                "duration": it.get("Duration").and_then(Value::as_i64).unwrap_or(0),
            })
        })
        .collect();
    Ok(json!({ "keyword": keyword, "total": total, "lists": items }))
}
