//! 平台歌单导入器(移植 Electron 端 `src/main/api/qqkugou.ts` 全量 +
//! `src/main/api/qqmusic.ts` 的 `getQqUserPlaylists` + `src/main/api/kugou.ts`
//! 的 `normalizeKugouCover`/`songFromKugouFileItem` + `src/main/api/bilibili.ts`
//! 的收藏夹/播放记录段 + `src/main/api/netease.ts` 的账号/用户歌单段),
//! 以及 `src/main/ipc.ts` 里这些 handler 用到的歌单落库编排(syncOnePlaylist /
//! findImportedPlaylist / importSourcePlaylist)。
//!
//! 覆盖的 ipc channel:
//! - `bili:favFolders` / `bili:favPage` / `bili:historyPage`
//! - `netease:userPlaylists` / `netease:importPlaylist`
//! - `qq:userPlaylists` / `qq:importPlaylist`
//! - `kugou:userPlaylists` / `kugou:importPlaylist`
//! - `api:sourcePlaylistSongs` / `library:importSourcePlaylist`
//! - `library:syncPlaylist` 的同步核心(syncOnePlaylist)
//!
//! 签名(必须逐字节一致,详见 `tests/import_duipai.rs` 的向量):
//! - 酷狗概念版歌单:android 盐 `md5(salt + sortKeykv + salt)`;
//! - 酷狗登录态主路径 Rs:`md5(liteSalt + sortKeykv + body + liteSalt)`;
//! - 酷狗登录态 fallback Bs:`md5(webSalt + sort(k=v) + webSalt)`。
//!
//! 已知差异/defer:`qishuiPlaylistId` 分支(汽水音乐)未移植 —— Rust 侧尚无
//! qishui 模块且相关 ipc 仍是 P0 桩,该分支在 Rust 侧不可达,遇到时按
//! 「不是同步导入的歌单」处理。

use std::collections::HashSet;
use std::time::Duration;

use md5::{Digest, Md5};
use num_bigint::BigInt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE};
use reqwest::Method;
use serde_json::{json, Map, Value};

use super::link_import::LinkedPlaylist;
use super::sync_delta;

// ============ 常量(与 TS 逐项一致) ============

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// 概念版歌单接口的 android 主盐(匿名分享接口两版盐值均可,固定用主盐)。
const KG_SALT: &str = "OIlwieks28dk2k092lksi2UIkp";
/// 概念版(lite)的 android 签名盐值。
const KG_SALT_LITE: &str = "LnT6xpN3khm36zse0QzvmgTZ3waWdRSA";
/// 概念版歌单分享页 UA。
const KG_SHARE_UA: &str = "Android9-1070-10597-18-0-Share-wifi";
/// 登录态 fallback 的 web 盐值。
const KG_WEB_SALT: &str = "NVPh5oo715z5DIWAeQlhMDsWXXQV4hwt";
const KG_LITE_SALT: &str = "LnT6xpN3khm36zse0QzvmgTZ3waWdRSA";
const KG_LITE_APPID: &str = "3116";
const KG_LITE_CLIENTVER: &str = "11440";
/// 网关请求 UA(听屿 G() 用的 Android 协议 UA,实测必需)。
const KG_GATEWAY_UA: &str = "Android15-1070-11083-46-0-DiscoveryDRADProtocol-wifi";
const KG_WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

// ============ JS 语义小助手 ============

/// JS `String(v)`。
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.abs() < 1e15 {
                    format!("{}", f as i64)
                } else {
                    format!("{f}")
                }
            } else {
                String::new()
            }
        }
        _ => v.to_string(),
    }
}

/// JS `Number(v)`(失败 → NaN)。
fn js_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        _ => f64::NAN,
    }
}

/// 字段取值(JS `??`:缺失或 null 视为 nullish)。
fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| !x.is_null())
}

/// `String(it.key ?? '')`。
fn str_field(v: &Value, key: &str) -> String {
    get(v, key).map(js_string).unwrap_or_default()
}

/// 首个非 nullish 的字段值。
fn first_field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| get(v, k))
}

/// `String(a ?? b ?? '')`。
fn str_field_or(v: &Value, keys: &[&str]) -> String {
    first_field(v, keys).map(js_string).unwrap_or_default()
}

/// HTML 实体解码(TS decodeEntities,顺序一致:`&amp;` 最先)。
fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&#x2F;", "/")
}

/// 当前毫秒时间戳(TS `Date.now()`)。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `encodeURIComponent`(与 wbi 模块同一实现,`!'()*` 保留)。
fn encode_component(s: &str) -> String {
    super::wbi::ts_encode_component(s)
}

fn md5_hex(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

// ============ 通用 HTTP(错误文案对齐 TS `HTTP ${status}`) ============

async fn request_json(
    method: Method,
    url: &str,
    body: Option<String>,
    headers: HeaderMap,
    timeout: Duration,
) -> Result<Value, String> {
    let mut req = super::http::client()
        .request(method, url)
        .headers(headers)
        .timeout(timeout);
    if let Some(b) = body {
        req = req.body(b);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let text = resp.text().await.map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| format!("JSON 解析失败: {e}"))
}

fn header_map(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (k, v) in pairs {
        let name = HeaderName::from_bytes(k.as_bytes()).ok();
        let value = HeaderValue::from_str(v).ok();
        if let (Some(name), Some(value)) = (name, value) {
            headers.insert(name, value);
        }
    }
    headers
}

// ============ 登录态读取(只读 store,不写 auth 模块) ============

fn library_snapshot() -> Value {
    crate::store::get_library()
}

/// QQ 登录 cookie(TS `qqCookie`;Rust 侧持久化在 library.qqAuth.cookie)。
pub fn qq_cookie() -> String {
    library_snapshot()
        .pointer("/qqAuth/cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// TS `getQqUin`:uin → wx_uin → wxuin,去掉 'o' 前缀;无登录态 '0'。
fn qq_uin(cookie: &str) -> String {
    for name in ["uin", "wx_uin", "wxuin"] {
        if let Some(raw) = find_cookie_value(cookie, name) {
            if let Some(stripped) = raw.strip_prefix('o') {
                return stripped.to_string();
            }
            if !raw.is_empty() {
                return raw;
            }
        }
    }
    "0".to_string()
}

/// `(?:^|;\s*)name=(o?\d+)`:取 cookie 里指定名字的值(可选单个前导 'o' + 数字)。
fn find_cookie_value(cookie: &str, name: &str) -> Option<String> {
    for part in cookie.split(';') {
        let t = part.trim();
        let Some(tail) = t.strip_prefix(name) else {
            continue;
        };
        let Some(value) = tail.strip_prefix('=') else {
            continue;
        };
        // o?\d+:先尝试吃掉一个 'o',再要求至少一位数字
        let (prefix_o, digits_src) = match value.strip_prefix('o') {
            Some(rest) => ("o", rest),
            None => ("", value),
        };
        let digits: String = digits_src
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            continue;
        }
        return Some(format!("{prefix_o}{digits}"));
    }
    None
}

/// B站 cookie:优先模块内存态(登录命令写入),回退持久化字段。
fn bili_cookie() -> String {
    let mem = super::bilibili::get_cookie();
    if !mem.is_empty() {
        return mem;
    }
    library_snapshot()
        .get("biliCookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

// ============ B站:收藏夹 / 播放记录 ============

/// TS bilibili getJson(补设备 cookie + Cookie 头)。
async fn bili_get_json(url: &str) -> Result<Value, String> {
    super::bilibili::ensure_device_cookie().await;
    let cookie = bili_cookie();
    let mut header_pairs: Vec<(&str, &str)> = vec![
        ("User-Agent", super::http::DEFAULT_USER_AGENT),
        ("Referer", "https://www.bilibili.com/"),
        ("Origin", "https://www.bilibili.com"),
    ];
    if !cookie.is_empty() {
        header_pairs.push(("Cookie", cookie.as_str()));
    }
    let headers = header_map(&header_pairs);
    request_json(
        Method::GET,
        url,
        None,
        headers,
        Duration::from_secs(15),
    )
    .await
    .map_err(|e| format!("B站响应解析失败 {e}"))
}

/// 从 cookie 取当前用户 mid(收藏夹列表的 up_mid 必须是真实 uid,传 0 会 -400)。
fn bili_current_uid() -> String {
    for part in bili_cookie().split(';') {
        let t = part.trim();
        if let Some(v) = t.strip_prefix("DedeUserID=") {
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    "0".to_string()
}

/// TS getFavoriteFolders:出错返回 [](不抛)。
pub async fn bili_favorite_folders() -> Vec<Value> {
    let url = format!(
        "https://api.bilibili.com/x/v3/fav/folder/created/list?pn=1&ps=30&up_mid={}&platform=web",
        bili_current_uid()
    );
    let Ok(json) = bili_get_json(&url).await else {
        return Vec::new();
    };
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        return Vec::new();
    }
    let Some(list) = json
        .pointer("/data/list")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    list.iter()
        .filter(|it| get(it, "id").is_some())
        .map(|it| {
            let mut obj = Map::new();
            obj.insert("id".to_string(), it.get("id").cloned().unwrap_or(Value::Null));
            let title = it.get("title").and_then(Value::as_str).unwrap_or("");
            obj.insert(
                "title".to_string(),
                Value::String(if title.is_empty() { "未命名".into() } else { title.into() }),
            );
            if let Some(cover) = get(it, "cover") {
                obj.insert("coverUrl".to_string(), cover.clone());
            }
            obj.insert(
                "songCount".to_string(),
                get(it, "media_count").cloned().unwrap_or_else(|| Value::from(0)),
            );
            Value::Object(obj)
        })
        .collect()
}

/// 收藏夹单条媒体 → 歌曲(TS favMediaToSong;无 bvid 丢弃)。
fn fav_media_to_song(m: &Value) -> Option<Value> {
    let bvid = get(m, "bvid").and_then(Value::as_str)?;
    if bvid.is_empty() {
        return None;
    }
    let title = get(m, "title")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .unwrap_or("未知");
    let author = m
        .pointer("/upper/name")
        .and_then(Value::as_str)
        .unwrap_or("未知");
    let cover = get(m, "cover").and_then(Value::as_str).unwrap_or("");
    let duration = get(m, "duration").map(js_number).unwrap_or(0.0) as i64;
    Some(super::bilibili::song_from_video(
        bvid, title, author, cover, duration, 1,
    ))
}

/// TS getFavoriteResourcesPaged:出错返回 {songs:[],total:0,hasMore:false}。
pub async fn bili_favorite_resources_paged(
    media_id: u64,
    page: u32,
    page_size: u32,
) -> Value {
    let url = format!(
        "https://api.bilibili.com/x/v3/fav/resource/list?media_id={media_id}&pn={page}&ps={page_size}&platform=web"
    );
    let empty = || json!({ "songs": [], "total": 0, "hasMore": false });
    let Ok(json) = bili_get_json(&url).await else {
        return empty();
    };
    let code_ok = json.get("code").and_then(Value::as_i64) == Some(0);
    let Some(medias) = json.pointer("/data/medias").and_then(Value::as_array) else {
        return empty();
    };
    if !code_ok {
        return empty();
    }
    let songs: Vec<Value> = medias.iter().filter_map(fav_media_to_song).collect();
    // total 字段兼容两种布局(实测 data.page.total 恒 0,data.total 才是真实总数)
    let total = first_field(
        json.get("data").unwrap_or(&Value::Null),
        &["total"],
    )
    .map(js_number)
    .filter(|n| !n.is_nan())
    .or_else(|| {
        json.pointer("/data/page/total")
            .map(js_number)
            .filter(|n| !n.is_nan())
    })
    .unwrap_or(0.0) as i64;
    let has_more = if total > 0 {
        (page as i64) * (page_size as i64) < total
    } else {
        songs.len() >= page_size as usize
    };
    json!({ "songs": songs, "total": total, "hasMore": has_more })
}

/// TS getFavoriteResources:最多 50 页,中途出错 complete=false。
pub async fn bili_favorite_resources(media_id: u64) -> (Vec<Value>, bool) {
    let mut all: Vec<Value> = Vec::new();
    let mut page = 1u32;
    let mut has_more = true;
    let mut complete = true;
    while has_more && page < 50 {
        let r = bili_favorite_resources_paged(media_id, page, 20).await;
        let songs = r
            .get("songs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let more = r.get("hasMore").and_then(Value::as_bool).unwrap_or(false);
        if songs.is_empty() && !more {
            complete = false;
            break;
        }
        all.extend(songs);
        has_more = more;
        page += 1;
    }
    (all, complete)
}

/// TS bvidFromUri:`uri.match(/BV[0-9A-Za-z]{10}/)`。
fn bvid_from_uri(uri: &str) -> String {
    let b = uri.as_bytes();
    for i in 0..b.len() {
        if b[i] == b'B' && i + 2 < b.len() && b[i + 1] == b'V' {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_alphanumeric() {
                j += 1;
            }
            if j - (i + 2) >= 10 {
                return uri[i..i + 12].to_string();
            }
        }
    }
    String::new()
}

/// TS historyItemToSong(顶层字段与 history/archive 子对象两种布局都防御)。
fn history_item_to_song(it: &Value) -> Option<Value> {
    let history = it.get("history").unwrap_or(&Value::Null);
    let business = history
        .get("business")
        .or_else(|| it.get("business"))
        .and_then(Value::as_str)
        .unwrap_or("archive")
        .to_string();
    if business != "archive" {
        return None;
    }
    let bvid = history
        .get("bvid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            it.get("bvid")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| bvid_from_uri(str_field(it, "uri").as_str()));
    if bvid.is_empty() {
        return None;
    }
    // String(it.title ?? it.archive?.title ?? '').trim()
    let title = get(it, "title")
        .map(js_string)
        .or_else(|| it.pointer("/archive/title").map(js_string))
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    // Math.max(1, Number(it.history?.page ?? 1) || 1)
    let page = {
        let raw = history.get("page").map(js_number).unwrap_or(1.0);
        let p = if raw.is_nan() || raw == 0.0 { 1 } else { raw as i64 };
        p.max(1)
    };
    let part = history
        .get("part")
        .map(js_string)
        .unwrap_or_default()
        .trim()
        .to_string();
    let author = {
        let candidates = [
            it.get("author_name").and_then(Value::as_str),
            it.pointer("/owner/name").and_then(Value::as_str),
            it.get("author").and_then(Value::as_str),
            it.pointer("/archive/author").and_then(Value::as_str),
        ];
        candidates
            .iter()
            .flatten()
            .find(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "未知".to_string())
    };
    let raw_cover = {
        let candidates = [
            it.get("cover").and_then(Value::as_str),
            it.pointer("/covers/url").and_then(Value::as_str),
            it.pointer("/archive/cover").and_then(Value::as_str),
            it.get("pic").and_then(Value::as_str),
        ];
        candidates
            .iter()
            .flatten()
            .find(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    let cover = if raw_cover.starts_with("//") {
        format!("https:{raw_cover}")
    } else {
        raw_cover
    };
    let duration = get(it, "duration")
        .or_else(|| it.pointer("/archive/duration"))
        .map(js_number)
        .unwrap_or(0.0)
        .round()
        .max(0.0) as i64;
    let id = if page > 1 {
        format!("{bvid}_p{page}")
    } else {
        bvid.clone()
    };
    let title = if part.is_empty() {
        title
    } else {
        format!("{title} · {part}")
    };
    Some(json!({
        "id": id,
        "title": title,
        "artist": author,
        "coverUrl": if cover.is_empty() { Value::Null } else { Value::String(cover) },
        "duration": duration,
        "source": "BILIBILI",
        "bvid": bvid,
        "page": page,
        "addedAt": now_ms(),
    }))
}

/// TS getWatchHistoryPage 的返回(`notLoggedIn` / `error` 按需出现)。
pub struct WatchHistoryPage {
    pub songs: Vec<Value>,
    pub next_max: String,
    pub next_view_at: String,
    pub has_more: bool,
    pub not_logged_in: bool,
    pub error: bool,
}

impl WatchHistoryPage {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("songs".to_string(), Value::Array(self.songs.clone()));
        obj.insert("nextMax".to_string(), Value::String(self.next_max.clone()));
        obj.insert(
            "nextViewAt".to_string(),
            Value::String(self.next_view_at.clone()),
        );
        obj.insert("hasMore".to_string(), Value::Bool(self.has_more));
        obj.insert("notLoggedIn".to_string(), Value::Bool(self.not_logged_in));
        if self.error {
            obj.insert("error".to_string(), Value::Bool(true));
        }
        Value::Object(obj)
    }
}

/// TS getWatchHistoryPage(cursor 分页,20 条/页;type 必须传字符串 'archive')。
pub async fn bili_watch_history_page(max: &str, view_at: &str, ps: u32) -> WatchHistoryPage {
    let _ = ps; // TS 的 ps 参数未参与 URL 构造(接口固定 20)
    let url = format!(
        "https://api.bilibili.com/x/web-interface/history/cursor?type=archive&max={}&view_at={}",
        encode_component(max),
        encode_component(view_at)
    );
    let fail = |not_logged_in: bool, error: bool| WatchHistoryPage {
        songs: Vec::new(),
        next_max: max.to_string(),
        next_view_at: view_at.to_string(),
        has_more: false,
        not_logged_in,
        error,
    };
    let Ok(json) = bili_get_json(&url).await else {
        return fail(false, false);
    };
    let code = json.get("code").and_then(Value::as_i64);
    if code == Some(-101) {
        return fail(true, false);
    }
    let data_ok = json.get("data").map(|d| !d.is_null()).unwrap_or(false);
    if code != Some(0) || !data_ok {
        return fail(false, true);
    }
    let data = json.get("data").cloned().unwrap_or(Value::Null);
    let list = data
        .get("list")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let songs: Vec<Value> = list.iter().filter_map(history_item_to_song).collect();
    let cursor = data.get("cursor").cloned().unwrap_or(Value::Null);
    let next_max = cursor
        .get("max")
        .map(js_string)
        .unwrap_or_default();
    let next_view_at = cursor.get("view_at").map(js_string).unwrap_or_else(|| "0".into());
    let has_more = !list.is_empty()
        && !next_max.is_empty()
        && !(next_max == max && next_view_at == view_at);
    WatchHistoryPage {
        songs,
        next_max,
        next_view_at,
        has_more,
        not_logged_in: false,
        error: false,
    }
}

/// TS WatchHistoryResult。
pub struct WatchHistoryResult {
    pub songs: Vec<Value>,
    pub complete: bool,
    pub not_logged_in: bool,
}

/// TS getWatchHistory(pages=3):取最近 pages×20 条并去重。
pub async fn bili_watch_history(pages: u32) -> WatchHistoryResult {
    let mut songs: Vec<Value> = Vec::new();
    let mut complete = true;
    let mut not_logged_in = false;
    let mut max = "0".to_string();
    let mut view_at = "0".to_string();
    for _ in 0..pages {
        let r = bili_watch_history_page(&max, &view_at, 20).await;
        if r.not_logged_in {
            not_logged_in = true;
            complete = false;
            break;
        }
        if r.error {
            complete = false;
            break;
        }
        let more = r.has_more;
        let next_max = r.next_max.clone();
        let next_view_at = r.next_view_at.clone();
        songs.extend(r.songs);
        if !more {
            break;
        }
        max = next_max;
        view_at = next_view_at;
    }
    let mut seen: HashSet<String> = HashSet::new();
    let dedup: Vec<Value> = songs
        .into_iter()
        .filter(|s| {
            let id = s.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            seen.insert(id)
        })
        .collect();
    WatchHistoryResult {
        songs: dedup,
        complete,
        not_logged_in,
    }
}

// ============ 网易云:账号 / 用户歌单 / 歌单曲目 ============

/// TS getNeteaseAccount:weapi /w/nuser/account/get;code != 200 或没 profile → None。
pub async fn netease_account() -> Result<Option<Value>, String> {
    let json = super::netease::weapi_post_for_probe("/w/nuser/account/get", "{}")
        .await
        .map_err(|e| e.0)?;
    if json.get("code").and_then(Value::as_i64) != Some(200) {
        return Ok(None);
    }
    let Some(profile) = get(&json, "profile") else {
        return Ok(None);
    };
    Ok(Some(json!({
        "userId": profile.get("userId").cloned().unwrap_or(Value::Null),
        "nickname": profile.get("nickname").cloned().unwrap_or(Value::Null),
        "avatar": profile.get("avatarUrl").cloned().unwrap_or(Value::Null),
    })))
}

/// TS getUserPlaylists:weapi /user/playlist(uid/offset/limit=1000/includeVideo)。
pub async fn netease_user_playlists(user_id: &str) -> Result<Vec<Value>, String> {
    let uid = json_quote(user_id);
    let payload = format!(
        "{{\"uid\":{uid},\"offset\":\"0\",\"limit\":\"1000\",\"includeVideo\":\"true\"}}"
    );
    let json = super::netease::weapi_post_for_probe("/user/playlist", &payload)
        .await
        .map_err(|e| e.0)?;
    let list = json
        .get("playlist")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(list
        .iter()
        .map(|p| {
            let mut obj = Map::new();
            obj.insert("id".to_string(), p.get("id").cloned().unwrap_or(Value::Null));
            obj.insert(
                "name".to_string(),
                p.get("name").cloned().unwrap_or(Value::Null),
            );
            if let Some(cover) = get(p, "coverImgUrl") {
                obj.insert("coverUrl".to_string(), cover.clone());
            }
            obj.insert(
                "count".to_string(),
                first_field(p, &["trackCount"]).cloned().unwrap_or_else(|| Value::from(0)),
            );
            Value::Object(obj)
        })
        .collect())
}

/// JSON 字符串字面量(供手拼 WEAPI 载荷保持 TS 的键序)。
fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// TS getPlaylistDetail:歌单曲目(归一化为 Song)。
pub async fn netease_playlist_songs(playlist_id: u64) -> Result<Vec<Value>, String> {
    let detail = super::netease::playlist_songs(playlist_id)
        .await
        .map_err(|e| e.0)?;
    Ok(detail
        .get("songs")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(super::netease::song_from_netease)
                .collect()
        })
        .unwrap_or_default())
}

// ============ QQ 音乐:歌单曲目 / 用户歌单 ============

/// TS qqkugou decodeEntities(含 `&#x2F;`)。
fn decode_qq_entities(s: &str) -> String {
    decode_entities(s)
}

/// TS qqmusic.ts decodeEntities(不含 `&#x2F;`,getQqUserPlaylists 用)。
fn decode_qqmusic_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

/// TS fetchQqPlaylist(qzone 详情接口;公开歌单无需登录)。
pub async fn fetch_qq_playlist(id: &str) -> Result<LinkedPlaylist, String> {
    let cookie = qq_cookie();
    // TS: getQqCookie() ? (/(?:^|;\s*)uin=(o?\d+)/.exec(...)?.[1]?.replace(/^o/, '') ?? '0') : '0'
    let login_uin = if cookie.is_empty() {
        "0".to_string()
    } else {
        find_cookie_value(&cookie, "uin")
            .map(|raw| raw.strip_prefix('o').unwrap_or(&raw).to_string())
            .unwrap_or_else(|| "0".to_string())
    };
    let url = format!(
        "https://c.y.qq.com/qzone/fcg-bin/fcg_ucc_getcdinfo_byids_cp.fcg?type=1&json=1&utf8=1&onlysong=0&format=json&disstid={}&loginUin={}",
        encode_component(id),
        encode_component(&login_uin)
    );
    let mut headers = header_map(&[
        ("User-Agent", UA),
        ("Referer", "https://y.qq.com/"),
        ("Accept", "application/json, text/plain, */*"),
    ]);
    if !cookie.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            headers.insert(COOKIE, v);
        }
    }
    let json = request_json(Method::GET, &url, None, headers, Duration::from_secs(15)).await?;

    let cd = json
        .get("cdlist")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned();
    let list: Vec<Value> = cd
        .as_ref()
        .and_then(|c| c.get("songlist"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(cd) = cd else {
        return Err(qq_playlist_error(&json));
    };
    if list.is_empty() {
        return Err(qq_playlist_error(&json));
    }
    let songs: Vec<Value> = list.iter().filter_map(qq_playlist_song).collect();
    if songs.is_empty() {
        return Err("QQ音乐歌单解析失败".to_string());
    }
    let cover = first_field(&cd, &["logo", "dir_pic_url2", "headurl"])
        .map(js_string)
        .unwrap_or_default()
        .trim()
        .to_string();
    let play = get(&cd, "visitnum").map(js_number).unwrap_or(0.0);
    let fav = get(&cd, "favnum").map(js_number).unwrap_or(0.0);
    let name_raw = first_field(&cd, &["dissname"])
        .map(js_string)
        .unwrap_or_else(|| format!("QQ音乐歌单 {id}"));
    Ok(LinkedPlaylist {
        platform: "qq".to_string(),
        playlist_id: id.to_string(),
        name: decode_qq_entities(&name_raw),
        cover_url: cover,
        songs,
        description: Some(decode_qq_entities(
            first_field(&cd, &["desc"]).map(js_string).unwrap_or_default().as_str(),
        )),
        creator: Some(decode_qq_entities(
            first_field(&cd, &["nickname", "nick"])
                .map(js_string)
                .unwrap_or_default()
                .as_str(),
        )),
        play_count: if play > 0.0 { Some(play as i64) } else { None },
        fav_count: if fav > 0.0 { Some(fav as i64) } else { None },
    })
}

/// fetchQqPlaylist 的空/不可访问分支错误文案(TS 三层判断)。
fn qq_playlist_error(json: &Value) -> String {
    let subcode = json.get("subcode").and_then(Value::as_i64);
    let msg = str_field(json, "msg");
    if subcode == Some(4000) || msg.to_lowercase().contains("privacy") {
        return "该QQ歌单设置了隐私权限,无法匿名导入".to_string();
    }
    if json.get("code").and_then(Value::as_i64) == Some(10) {
        return "QQ歌单不存在或已失效".to_string();
    }
    "QQ音乐歌单为空或不可访问(可能需要登录或链接失效)".to_string()
}

/// TS fetchQqPlaylist 内的单曲映射。
fn qq_playlist_song(it: &Value) -> Option<Value> {
    let songid = first_field(it, &["songid", "songId"]).cloned();
    let songmid = str_field_or(it, &["songmid", "mid"]);
    let songid_truthy = songid.as_ref().map(|v| !is_falsy(v)).unwrap_or(false);
    if !songid_truthy && songmid.is_empty() {
        return None;
    }
    let name = decode_qq_entities(
        str_field_or(it, &["songname", "title"]).trim(),
    );
    if name.is_empty() {
        return None;
    }
    let singer_raw = first_field(it, &["singer", "singers"]).cloned();
    let artist = match &singer_raw {
        Some(Value::Array(items)) => items
            .iter()
            .map(|s| match s {
                Value::Object(_) => decode_qq_entities(&str_field(s, "name")),
                other => decode_qq_entities(&js_string(other)),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" / "),
        Some(other) => decode_qq_entities(&js_string(other)),
        None => String::new(),
    };
    let artist = if artist.is_empty() {
        "未知".to_string()
    } else {
        artist
    };
    let album_name = {
        let direct = first_field(it, &["albumname"]).map(js_string);
        match direct {
            Some(v) => v,
            None => it
                .pointer("/album/name")
                .map(js_string)
                .unwrap_or_default(),
        }
    };
    let albummid = get(it, "albummid").map(js_string).unwrap_or_default();
    let cover_url = if albummid.is_empty() {
        Value::Null
    } else {
        Value::String(format!(
            "https://y.qq.com/music/photo_new/T002R500x500M000{albummid}.jpg"
        ))
    };
    let duration = first_field(it, &["interval", "duration"])
        .map(js_number)
        .unwrap_or(0.0)
        .round()
        .max(0.0) as i64;
    // TS `qq-${songid ?? songmid}`:?? 语义 —— songid 非 nullish 就用它(含 0)
    let id_part = match &songid {
        Some(v) => js_string(v),
        None => songmid.clone(),
    };
    let qq_id = songid
        .as_ref()
        .map(js_number)
        .filter(|n| !n.is_nan() && *n != 0.0)
        .map(|n| n as i64);
    let mut song = json!({
        "id": format!("qq-{id_part}"),
        "title": name,
        "artist": artist,
        "album": decode_qq_entities(&album_name),
        "coverUrl": cover_url,
        "duration": duration,
        "source": "QQMUSIC",
        "page": 1,
        "addedAt": now_ms(),
    });
    if !songmid.is_empty() {
        song["qqMid"] = Value::String(songmid);
    }
    if let Some(qid) = qq_id {
        song["qqId"] = Value::from(qid);
    }
    Some(song)
}

/// JS truthiness(`!songid`):0/''/null/undefined/NaN/false 为 falsy;
/// 注意数组/对象恒为 truthy(空数组也是),与 Rust 的"空"语义不同。
fn is_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().map(|f| f == 0.0 || f.is_nan()).unwrap_or(true),
        Value::String(s) => s.is_empty(),
        Value::Array(_) | Value::Object(_) => false,
    }
}

/// TS getQqUserPlaylists(自建歌单 + 收藏歌单,按 id 去重)。
pub async fn qq_user_playlists() -> Result<Vec<Value>, String> {
    let cookie = qq_cookie();
    if cookie.is_empty() {
        return Err("未登录 QQ 音乐".to_string());
    }
    let uin = qq_uin(&cookie);
    let headers = header_map(&[
        ("User-Agent", UA),
        ("Referer", "https://y.qq.com/portal/profile.html"),
        ("Cookie", cookie.as_str()),
    ]);
    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();

    // 自建歌单(含"我喜欢")
    let created_url = format!(
        "https://c.y.qq.com/rsc/fcgi-bin/fcg_user_created_diss?hostUin=0&hostuin={uin}&sin=0&size=200&g_tk=5381&loginUin=0&format=json&inCharset=utf8&outCharset=utf-8&notice=0&platform=yqq.json&needNewCode=0"
    );
    let created = request_json(
        Method::GET,
        &created_url,
        None,
        headers.clone(),
        Duration::from_secs(15),
    )
    .await
    .ok();
    let created_code = created
        .as_ref()
        .and_then(|j| j.get("code"))
        .and_then(Value::as_i64);
    if created_code != Some(0) && created_code != Some(4000) {
        return Err(format!(
            "获取自建歌单失败({})",
            created_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "无响应".to_string())
        ));
    }
    let disslist = created
        .as_ref()
        .and_then(|j| j.pointer("/data/disslist"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for it in &disslist {
        let dirid = get(it, "dirid").map(js_number).unwrap_or(0.0);
        let id = if dirid == 201.0 {
            get(it, "tid").map(js_number).unwrap_or(0.0) as i64
        } else {
            dirid as i64
        };
        let name = decode_qqmusic_entities(
            str_field_or(it, &["diss_name", "dissname"]).trim(),
        );
        if id > 0 && !name.is_empty() && seen.insert(id) {
            out.push(json!({
                "id": id,
                "name": name,
                "coverUrl": str_field_or(it, &["diss_cover", "imgurl"]),
                "count": first_field(it, &["song_cnt", "song_count"]).map(js_number).unwrap_or(0.0) as i64,
            }));
        }
    }

    // 收藏歌单(失败不阻断,自建列表已可用)
    let fav_url = format!(
        "https://c.y.qq.com/fav/fcgi-bin/fcg_get_profile_order_asset.fcg?ct=20&cid=205360956&userid={uin}&reqtype=3&sin=0&ein=99"
    );
    let fav = request_json(
        Method::GET,
        &fav_url,
        None,
        headers,
        Duration::from_secs(15),
    )
    .await
    .ok();
    let cdlist = fav
        .as_ref()
        .and_then(|j| j.pointer("/data/cdlist"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for it in &cdlist {
        let id = first_field(it, &["disstid", "dissid", "tid"])
            .map(js_number)
            .unwrap_or(0.0) as i64;
        let name = decode_qqmusic_entities(
            str_field_or(it, &["dissname", "diss_name"]).trim(),
        );
        if id > 0 && !name.is_empty() && seen.insert(id) {
            out.push(json!({
                "id": id,
                "name": name,
                "coverUrl": str_field_or(it, &["imgurl", "diss_cover"]),
                "count": first_field(it, &["song_count", "song_cnt"]).map(js_number).unwrap_or(0.0) as i64,
            }));
        }
    }
    Ok(out)
}

// ============ 酷狗:签名 ============

/// `md5(salt + sort(keys).map(k=v).join('') + salt)`(android 签名 / Rs 无 body 时)。
fn sign_sorted_keys(params: &[(String, String)], salt: &str) -> String {
    let mut pairs: Vec<&(String, String)> = params.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let joined: String = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    md5_hex(&format!("{salt}{joined}{salt}"))
}

/// TS kgAndroidSign:平台盐值不同(普通=主盐,概念=lite 盐)。
pub fn kg_android_sign(params: &[(String, String)], platform: &str) -> String {
    let salt = if platform == "concept" { KG_SALT_LITE } else { KG_SALT };
    sign_sorted_keys(params, salt)
}

/// TS kgLiteSign:盐 + sort(keys) 拼接 + body + 盐。
pub fn kg_lite_sign(params: &[(String, String)], body: &str) -> String {
    let mut pairs: Vec<&(String, String)> = params.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let joined: String = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    md5_hex(&format!("{KG_LITE_SALT}{joined}{body}{KG_LITE_SALT}"))
}

/// TS kgWebSign:盐 + "k=v" 串排序后拼接 + 盐(注意 TS 是排序 "k=v" 而非键)。
pub fn kg_web_sign(params: &[(String, String)]) -> String {
    let mut joined_items: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    joined_items.sort();
    let joined: String = joined_items.concat();
    md5_hex(&format!("{KG_WEB_SALT}{joined}{KG_WEB_SALT}"))
}

// ============ 酷狗:设备 mid ============

/// TS getOrCreateKugouMid:随机 guid → md5 hex → 十进制大整数,持久化到 settings.kugouMid。
/// (store 的 set_setting 有默认键白名单,此处直接 mutate 写入,语义等价)
pub fn get_or_create_kugou_mid() -> String {
    let existing = crate::store::get_settings()
        .get("kugouMid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(mid) = existing {
        return mid;
    }
    let seed = format!("{:x}{:016x}", now_ms(), rand::random::<u64>());
    let mut guid = seed;
    while guid.len() < 32 {
        guid.push('0');
    }
    guid.truncate(32);
    let hex = md5_hex(&guid);
    let mid = BigInt::parse_bytes(hex.as_bytes(), 16)
        .map(|n| n.to_str_radix(10))
        .unwrap_or_else(|| "0".to_string());
    let mid_clone = mid.clone();
    crate::store::mutate(|root| {
        if let Some(Value::Object(settings)) = root.get_mut("settings") {
            settings.insert("kugouMid".to_string(), Value::String(mid_clone.clone()));
        }
    });
    mid
}

// ============ 酷狗:歌单曲目 ============

/// TS fetchKugouPlaylist(老版 specialid 走 v3 special;封面 trans_param.union_cover)。
pub async fn fetch_kugou_playlist(id: &str) -> Result<LinkedPlaylist, String> {
    let base = "http://mobilecdnbj.kugou.com/api/v3/special";
    let q = format!("?plateform=web&appid=1005&specialid={}", encode_component(id));
    let headers = header_map(&[("User-Agent", UA), ("Referer", "https://www.kugou.com/")]);

    // 歌单元信息(名称/封面/总数);失败不阻断(TS catch → null)
    let info_json = request_json(
        Method::GET,
        &format!("{base}/info{q}"),
        None,
        headers.clone(),
        Duration::from_secs(15),
    )
    .await
    .ok();
    let info = info_json
        .as_ref()
        .and_then(|j| j.get("data"))
        .cloned()
        .unwrap_or(Value::Null);
    let total = get(&info, "songcount").map(js_number).unwrap_or(0.0);

    let mut songs: Vec<Value> = Vec::new();
    let page_size = 50u32;
    let max_pages = 40u32;
    for page in 1..=max_pages {
        let json = request_json(
            Method::GET,
            &format!("{base}/song{q}&page={page}&pagesize={page_size}"),
            None,
            headers.clone(),
            Duration::from_secs(15),
        )
        .await?;
        let list = json
            .pointer("/data/info")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for it in &list {
            if let Some(song) = super::kugou_search::song_from_kugou_file_item(it, "") {
                songs.push(song);
            }
        }
        if list.is_empty() {
            break;
        }
        if total > 0.0 {
            if songs.len() as f64 >= total {
                break;
            }
        } else if (list.len() as u32) < page_size {
            break;
        }
        if (list.len() as u32) < page_size {
            break;
        }
    }
    if songs.is_empty() {
        return Err("酷狗歌单为空或不可访问(可能链接失效)".to_string());
    }
    let fav = get(&info, "collectcount").map(js_number).unwrap_or(0.0);
    let play = get(&info, "playcount").map(js_number).unwrap_or(0.0);
    let name_raw = first_field(&info, &["specialname"])
        .map(js_string)
        .unwrap_or_else(|| format!("酷狗歌单 {id}"));
    Ok(LinkedPlaylist {
        platform: "kugou".to_string(),
        playlist_id: id.to_string(),
        name: decode_entities(&name_raw),
        cover_url: normalize_cover(get(&info, "imgurl")),
        songs,
        description: Some(decode_entities(
            first_field(&info, &["intro"]).map(js_string).unwrap_or_default().as_str(),
        )),
        creator: Some(decode_entities(
            first_field(&info, &["nickname"])
                .map(js_string)
                .unwrap_or_default()
                .as_str(),
        )),
        play_count: if play > 0.0 { Some(play as i64) } else { None },
        fav_count: if fav > 0.0 { Some(fav as i64) } else { None },
    })
}

/// `normalizeKugouCover(raw) ?? ''`。
fn normalize_cover(raw: Option<&Value>) -> String {
    raw.and_then(|v| super::kugou_search::normalize_kugou_cover(v, 480))
        .unwrap_or_default()
}

/// TS fetchKugouCollectionPlaylist(概念版 collection_x_y_z 走 pubsongs v2 接口)。
pub async fn fetch_kugou_collection_playlist(
    global_id: &str,
    _special_id: Option<&str>,
) -> Result<LinkedPlaylist, String> {
    let page_size = 100u32;
    let max_pages = 50u32;
    let mut songs: Vec<Value> = Vec::new();
    let mut total = 0.0f64;
    let mut meta = Value::Object(Map::new());

    for page in 1..=max_pages {
        let mut params: Vec<(String, String)> = vec![
            ("appid".into(), "1005".into()),
            ("clientver".into(), "20489".into()),
            ("clienttime".into(), (now_ms() / 1000).to_string()),
            ("mid".into(), get_or_create_kugou_mid()),
            ("dfid".into(), "-".into()),
            ("uuid".into(), "-".into()),
            ("token".into(), "0".into()),
            ("userid".into(), "0".into()),
            ("global_collection_id".into(), global_id.to_string()),
            ("page".into(), page.to_string()),
            ("pagesize".into(), page_size.to_string()),
        ];
        // 匿名分享接口,两版盐值均可(实测),固定用主盐
        let signature = kg_android_sign(&params, "normal");
        params.push(("signature".into(), signature));
        let qs: Vec<String> = params
            .iter()
            .map(|(k, v)| format!("{k}={}", encode_component(v)))
            .collect();
        let url = format!(
            "http://pubsongs.kugou.com/v2/get_other_list_file_nofilt?{}",
            qs.join("&")
        );
        let headers = header_map(&[("User-Agent", KG_SHARE_UA)]);
        let json = request_json(
            Method::GET,
            &url,
            None,
            headers,
            Duration::from_secs(20),
        )
        .await
        .map_err(|e| {
            if e.starts_with("HTTP ") {
                format!("酷狗概念版歌单 {e}")
            } else {
                e
            }
        })?;
        if let Some(code) = json.get("error_code").and_then(Value::as_i64) {
            if code != 0 {
                let msg = json
                    .get("errmsg")
                    .map(js_string)
                    .unwrap_or_else(|| code.to_string());
                return Err(format!("酷狗概念版歌单接口错误:{msg}"));
            }
        }
        let list = json
            .pointer("/data/songs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if page == 1 {
            total = json
                .pointer("/data/count")
                .map(js_number)
                .unwrap_or(0.0);
            meta = json
                .pointer("/data/list_info")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
        }
        for it in &list {
            let filename = str_field_or(it, &["name", "filename"]).trim().to_string();
            let dash = filename.find(" - ");
            let (artist, title) = match dash {
                Some(idx) if idx > 0 => (
                    filename[..idx].trim().to_string(),
                    filename[idx + 3..].trim().to_string(),
                ),
                Some(_) => ("未知".to_string(), filename.clone()),
                None => ("未知".to_string(), filename.clone()),
            };
            let hash = str_field(it, "hash").to_uppercase();
            if hash.is_empty() || title.is_empty() {
                continue;
            }
            // timelen 为毫秒
            let duration = first_field(it, &["timelen", "duration"])
                .map(js_number)
                .unwrap_or(0.0)
                / 1000.0;
            let duration = duration.round().max(0.0) as i64;
            let cover = normalize_cover(first_field(it, &["cover", "album_image"]));
            let mut song = json!({
                "id": format!("kg-{hash}"),
                "title": title,
                "artist": artist,
                "coverUrl": if cover.is_empty() { Value::Null } else { Value::String(cover) },
                "duration": duration,
                "source": "KUGOU",
                "page": 1,
                "addedAt": now_ms(),
                "kugouHash": hash,
            });
            if let Some(audio_id) = get(it, "audio_id").filter(|v| !is_falsy(v)) {
                song["kugouMixId"] = Value::String(js_string(audio_id));
            }
            if let Some(album_id) = get(it, "album_id").filter(|v| !is_falsy(v)) {
                song["kugouAlbumId"] = Value::String(js_string(album_id));
            }
            songs.push(song);
        }
        if list.is_empty() {
            break;
        }
        if total > 0.0 && songs.len() as f64 >= total {
            break;
        }
        if (list.len() as u32) < page_size {
            break;
        }
    }
    if songs.is_empty() {
        return Err("酷狗概念版歌单为空或不可访问(可能链接失效)".to_string());
    }
    let name_raw = first_field(&meta, &["name"])
        .map(js_string)
        .unwrap_or_else(|| format!("酷狗歌单 {global_id}"));
    let collect = get(&meta, "collect_total").map(js_number).unwrap_or(0.0);
    Ok(LinkedPlaylist {
        platform: "kugou".to_string(),
        playlist_id: global_id.to_string(),
        name: decode_entities(&name_raw),
        cover_url: normalize_cover(first_field(&meta, &["pic", "imgurl"])),
        songs,
        description: Some(decode_entities(
            first_field(&meta, &["intro"]).map(js_string).unwrap_or_default().as_str(),
        )),
        creator: Some(decode_entities(
            first_field(&meta, &["list_create_username"])
                .map(js_string)
                .unwrap_or_default()
                .as_str(),
        )),
        play_count: None,
        fav_count: if collect > 0.0 { Some(collect as i64) } else { None },
    })
}

// ============ 酷狗:登录态歌单列表 ============

/// 登录态凭据子集。
struct KugouAuth {
    userid: String,
    token: String,
    vip_token: Option<String>,
}

/// TS kgAuthCookie:userid/KugooID/token/t,有 vip_token 再补。
fn kg_auth_cookie(cred: &KugouAuth, dfid: &str) -> String {
    let mut parts = vec![
        format!("userid={}", cred.userid),
        format!("KugooID={}", cred.userid),
        format!("token={}", cred.token),
        format!("t={}", cred.token),
    ];
    if dfid != "-" {
        parts.push(format!("dfid={dfid}"));
    }
    if let Some(vip) = &cred.vip_token {
        parts.push(format!("vip_token={vip}"));
    }
    parts.join("; ")
}

/// 酷狗登录凭据(读 library.kugouTokens[platform];缺失视为未登录)。
fn kugou_auth(platform: &str) -> Result<KugouAuth, String> {
    let tokens = library_snapshot()
        .get("kugouTokens")
        .cloned()
        .unwrap_or(Value::Null);
    let cred = tokens.get(platform).unwrap_or(&Value::Null);
    let token = get(cred, "token").map(js_string).unwrap_or_default();
    let userid = get(cred, "userid").map(js_string).unwrap_or_default();
    if token.is_empty() || userid.is_empty() {
        return Err("酷狗未登录".to_string());
    }
    Ok(KugouAuth {
        userid,
        token,
        vip_token: get(cred, "vipToken")
            .map(js_string)
            .filter(|s| !s.is_empty()),
    })
}

/// TS kgWebRequest:POST,签名 = Rs(query 全参数, body 字符串),kg-* 指纹头。
/// `body` 已是 JSON 文本(调用方按 TS 插入序手拼),None = 空体。
async fn kg_web_request(
    base: &str,
    path: &str,
    body: Option<&str>,
    extra_params: &[(&str, String)],
    extra_headers: &[(&str, &str)],
    cred: &KugouAuth,
) -> Result<Value, String> {
    let dfid = "-";
    let mid = get_or_create_kugou_mid();
    let clienttime = now_ms() / 1000;
    let body_str = body.unwrap_or("").to_string();
    let mut params: Vec<(String, String)> = vec![
        ("dfid".into(), dfid.into()),
        ("mid".into(), mid.clone()),
        ("uuid".into(), "-".into()),
        ("appid".into(), KG_LITE_APPID.into()),
        ("clientver".into(), KG_LITE_CLIENTVER.into()),
        ("clienttime".into(), clienttime.to_string()),
        ("token".into(), cred.token.clone()),
        ("userid".into(), cred.userid.clone()),
    ];
    // extraParams 覆盖同名键(保持原插入位置)或追加
    for (k, v) in extra_params {
        if let Some(slot) = params.iter_mut().find(|(key, _)| key == k) {
            slot.1 = v.clone();
        } else {
            params.push((k.to_string(), v.clone()));
        }
    }
    let signature = kg_lite_sign(&params, &body_str);
    params.push(("signature".into(), signature));
    let qs: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v)))
        .collect();
    let base = base.trim_end_matches('/');
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url = format!("{base}{path}?{}", qs.join("&"));

    let cookie = kg_auth_cookie(cred, dfid);
    let mut headers = header_map(&[
        ("Cookie", cookie.as_str()),
        ("User-Agent", KG_GATEWAY_UA),
        ("Content-Type", "application/json"),
        ("dfid", dfid),
        ("clienttime", &clienttime.to_string()),
        ("mid", mid.as_str()),
        ("kg-rc", "1"),
        ("kg-thash", "5d816a0"),
        ("kg-rec", "1"),
        ("kg-rf", "B9EDA08A64250DEFFBCADDEE00F8F25F"),
        ("Authorization", &format!("KugooToken {}", cred.token)),
    ]);
    for (k, v) in extra_headers {
        if let (Ok(name), Ok(value)) =
            (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v))
        {
            headers.insert(name, value);
        }
    }
    request_json(
        Method::POST,
        &url,
        Some(body_str),
        headers,
        Duration::from_secs(20),
    )
    .await
}

/// TS kgWebFallbackPage:web 端点 + Bs 签名 + GET。
async fn kg_web_fallback_page(
    base: &str,
    path: &str,
    r#type: u32,
    page: u32,
    cred: &KugouAuth,
) -> Result<Value, String> {
    let mid = get_or_create_kugou_mid();
    let mut params: Vec<(String, String)> = vec![
        ("appid".into(), "1014".into()),
        ("clientver".into(), "9003".into()),
        ("clienttime".into(), (now_ms() / 1000).to_string()),
        ("mid".into(), mid.clone()),
        ("uuid".into(), mid.clone()),
        ("dfid".into(), "-".into()),
        ("userid".into(), cred.userid.clone()),
        ("token".into(), cred.token.clone()),
        ("type".into(), r#type.to_string()),
        ("page".into(), page.to_string()),
        ("pagesize".into(), "100".into()),
        ("plat".into(), "1".into()),
    ];
    let signature = kg_web_sign(&params);
    params.push(("signature".into(), signature));
    let qs: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v)))
        .collect();
    let url = format!("{base}{path}?{}", qs.join("&"));
    let cookie = kg_auth_cookie(cred, "-");
    let headers = header_map(&[
        ("Referer", "https://www.kugou.com/"),
        ("Cookie", cookie.as_str()),
        ("User-Agent", KG_WEB_UA),
        ("Accept", "application/json, text/plain, */*"),
    ]);
    request_json(
        Method::GET,
        &url,
        None,
        headers,
        Duration::from_secs(20),
    )
    .await
}

/// TS kgRespOk:status===1,或 error_code===0 且 status 非 0。
fn kg_resp_ok(json: &Value) -> bool {
    let status = get(json, "status").map(js_number).unwrap_or(0.0);
    if status == 1.0 {
        return true;
    }
    let error_code = get(json, "error_code").map(js_number).unwrap_or(-1.0);
    error_code == 0.0 && get(json, "status").map(js_number).unwrap_or(1.0) != 0.0
}

/// TS pickKugouListArray:按听屿 Js() 的路径顺序取第一个非空数组。
fn pick_kugou_list_array(json: &Value) -> Vec<Value> {
    let data = json.get("data").cloned().unwrap_or(Value::Null);
    let nested = data.get("data").cloned().unwrap_or(Value::Null);
    // TS candidates 首项是 data 自身(兼容 data 直接是数组的响应)
    let mut candidates: Vec<Value> = vec![data.clone()];
    for key in [
        "info",
        "files",
        "songs",
        "list",
        "lists",
        "playlist",
        "playlists",
        "list_info",
        "listInfo",
        "info_list",
        "collection_list",
        "collections",
    ] {
        if let Some(v) = data.get(key) {
            candidates.push(v.clone());
        }
    }
    for key in ["info", "list", "files"] {
        if let Some(v) = nested.get(key) {
            candidates.push(v.clone());
        }
    }
    for key in ["info", "list", "lists", "files"] {
        if let Some(v) = json.get(key) {
            candidates.push(v.clone());
        }
    }
    for c in candidates {
        if let Some(arr) = c.as_array() {
            if !arr.is_empty() {
                return arr.clone();
            }
        }
    }
    Vec::new()
}

/// TS fetchKugouUserPlaylists:主路径 gateway Rs 签名,失败依次降级三个 web 端点。
pub async fn kugou_user_playlists(platform: &str) -> Result<Vec<Value>, String> {
    let platform = if platform == "concept" { "concept" } else { "normal" };
    let auth = kugou_auth(platform)?;
    let mut attempts: Vec<Value> = Vec::new();

    // 主路径单页:gateway /v7/get_all_list,分页参数在 body、身份参数在 query
    // body 手拼(键序与 TS JSON.stringify 的插入序一致:userid/token/total_ver/type/page/pagesize)
    let primary = |r#type: u32, page: u32, auth: KugouAuth| async move {
        let body_str = format!(
            "{{\"userid\":{},\"token\":{},\"total_ver\":979,\"type\":{},\"page\":{},\"pagesize\":100}}",
            json_quote(&auth.userid),
            json_quote(&auth.token),
            r#type,
            page
        );
        kg_web_request(
            "https://gateway.kugou.com",
            "/v7/get_all_list",
            Some(body_str.as_str()),
            &[
                ("plat", "1".to_string()),
                ("userid", numeric_or_string(&auth.userid)),
                ("token", auth.token.clone()),
            ],
            &[("x-router", "cloudlist.service.kugou.com")],
            &auth,
        )
        .await
    };

    // type∈[2,0,1] 翻页(每页 100,最多 10 页)
    let mut raw_list: Vec<Value> = Vec::new();
    'outer: for r#type in [2u32, 0, 1] {
        let mut items: Vec<Value> = Vec::new();
        let mut any_ok = false;
        for page in 1..=10u32 {
            match primary(r#type, page, clone_auth(&auth)).await {
                Err(e) => {
                    attempts.push(json!({"via":"gateway/v7/get_all_list","type":r#type,"page":page,"error":e}));
                    break;
                }
                Ok(json) => {
                    if !kg_resp_ok(&json) {
                        attempts.push(json!({
                            "via":"gateway/v7/get_all_list","type":r#type,"page":page,
                            "status":json.get("status").cloned().unwrap_or(Value::Null),
                            "error_code":json.get("error_code").cloned().unwrap_or(Value::Null),
                            "body":json.to_string().chars().take(300).collect::<String>(),
                        }));
                        break;
                    }
                    let list = pick_kugou_list_array(&json);
                    let count = list.len();
                    attempts.push(json!({"via":"gateway/v7/get_all_list","type":r#type,"page":page,"ok":true,"count":count}));
                    items.extend(list);
                    any_ok = true;
                    if count < 100 {
                        break;
                    }
                }
            }
        }
        if any_ok && !items.is_empty() {
            raw_list = items;
            break 'outer;
        }
    }

    if raw_list.is_empty() {
        let fallbacks = [
            ("https://wwwapi.kugou.com", "/cloudlist.service/v1/get_all_list"),
            ("https://wwwapi.kugou.com", "/cloudlist/v1/get_all_list"),
            ("https://gateway.kugou.com", "/cloudlist.service/v1/get_all_list"),
        ];
        for (base, path) in fallbacks {
            let via = format!("{base}{path}");
            let mut got: Vec<Value> = Vec::new();
            let mut any = false;
            'types: for r#type in [2u32, 0, 1] {
                let mut items: Vec<Value> = Vec::new();
                let mut any_ok = false;
                for page in 1..=10u32 {
                    match kg_web_fallback_page(base, path, r#type, page, &auth).await {
                        Err(e) => {
                            attempts.push(json!({"via":via,"type":r#type,"page":page,"error":e}));
                            break;
                        }
                        Ok(json) => {
                            if !kg_resp_ok(&json) {
                                attempts.push(json!({
                                    "via":via,"type":r#type,"page":page,
                                    "status":json.get("status").cloned().unwrap_or(Value::Null),
                                    "error_code":json.get("error_code").cloned().unwrap_or(Value::Null),
                                    "body":json.to_string().chars().take(300).collect::<String>(),
                                }));
                                break;
                            }
                            let list = pick_kugou_list_array(&json);
                            let count = list.len();
                            attempts.push(json!({"via":via,"type":r#type,"page":page,"ok":true,"count":count}));
                            items.extend(list);
                            any_ok = true;
                            if count < 100 {
                                break;
                            }
                        }
                    }
                }
                if any_ok && !items.is_empty() {
                    got = items;
                    any = true;
                    break 'types;
                }
            }
            if any {
                raw_list = got;
                break;
            }
        }
    }

    if raw_list.is_empty() {
        let attempts_json = Value::Array(attempts).to_string();
        let truncated: String = attempts_json.chars().take(1000).collect();
        return Err(format!("酷狗歌单列表失败(所有通道):{truncated}"));
    }

    let mut out: Vec<Value> = Vec::new();
    for it in &raw_list {
        let gcid = str_field_or(it, &["global_collection_id", "gcid"]).trim().to_string();
        let special = str_field_or(it, &["specialid", "special_id"]).trim().to_string();
        let id = if !gcid.is_empty() {
            gcid
        } else if !special.is_empty() && special != "0" {
            special
        } else {
            String::new()
        };
        let name = str_field_or(it, &["name", "specialname", "list_name"])
            .trim()
            .to_string();
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let cover = normalize_cover(first_field(it, &["imgurl", "pic", "img", "s_cover"]));
        let count = first_field(it, &["count", "songcount", "song_count"])
            .map(js_number)
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0) as i64;
        let mut obj = Map::new();
        obj.insert("id".to_string(), Value::String(id));
        obj.insert("name".to_string(), Value::String(decode_entities(&name)));
        if !cover.is_empty() {
            obj.insert("coverUrl".to_string(), Value::String(cover));
        }
        obj.insert("count".to_string(), Value::from(count));
        obj.insert("platform".to_string(), Value::String(platform.to_string()));
        out.push(Value::Object(obj));
    }
    if out.is_empty() {
        let first = raw_list
            .first()
            .map(|v| v.to_string().chars().take(200).collect::<String>())
            .unwrap_or_default();
        let attempts_json = Value::Array(attempts).to_string();
        let attempts_txt: String = attempts_json.chars().take(500).collect();
        return Err(format!(
            "酷狗歌单列表解析失败:{first} attempts={attempts_txt}"
        ));
    }
    Ok(out)
}

/// `Number(userid) || userid`(TS 里 userid 数字优先,非法回退字符串)。
fn numeric_or_string(s: &str) -> String {
    match s.parse::<f64>() {
        Ok(n) if n != 0.0 && !n.is_nan() => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", n as i64)
            } else {
                format!("{n}")
            }
        }
        _ => s.to_string(),
    }
}

fn clone_auth(auth: &KugouAuth) -> KugouAuth {
    KugouAuth {
        userid: auth.userid.clone(),
        token: auth.token.clone(),
        vip_token: auth.vip_token.clone(),
    }
}

// ============ 歌单落库编排(ipc.ts 内联逻辑) ============

/// TS upsertSongs:`songs[s.id] = s`(一次 mutate,等价 TS 的批量 + scheduleSave)。
pub fn upsert_songs(songs: &[Value]) {
    let pairs: Vec<(String, Value)> = songs
        .iter()
        .filter_map(|s| {
            s.get("id")
                .and_then(Value::as_str)
                .map(|id| (id.to_string(), s.clone()))
        })
        .collect();
    crate::store::mutate(|root| {
        if let Some(Value::Object(map)) = root.get_mut("songs") {
            for (id, song) in pairs {
                map.insert(id, song);
            }
        }
    });
}

/// TS findImportedPlaylist:按(来源 platform + 来源 id)找已导入的本地歌单。
/// 匹配顺序:通用 sourcePlatform/sourceId → 旧版专用 id 字段 → 名称完全相同。
pub fn find_imported_playlist(platform: &str, source_id: &str, name: Option<&str>) -> Option<Value> {
    let library = crate::store::get_library();
    let list = library
        .get("playlists")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let sid = source_id.to_string();
    let is_kugou = matches!(platform, "kugou" | "kugou-concept" | "normal" | "concept");
    let by_generic = |p: &Value| {
        p.get("sourcePlatform").and_then(Value::as_str) == Some(platform)
            && get(p, "sourceId")
                .map(|v| js_string(v) == sid)
                .unwrap_or(false)
    };
    let by_legacy = |p: &Value| -> bool {
        let matches_field = |key: &str| {
            get(p, key)
                .map(|v| js_string(v) == sid)
                .unwrap_or(false)
        };
        if platform == "netease" {
            matches_field("neteasePlaylistId")
        } else if platform == "qq" {
            matches_field("qqPlaylistId")
        } else if is_kugou {
            matches_field("kugouPlaylistId")
        } else if platform == "bili" {
            matches_field("favoriteFolderId")
        } else {
            false
        }
    };
    if let Some(p) = list.iter().find(|p| by_generic(p)) {
        return Some(p.clone());
    }
    if let Some(p) = list.iter().find(|p| by_legacy(p)) {
        return Some(p.clone());
    }
    if let Some(name) = name {
        return list
            .iter()
            .find(|p| {
                p.get("sourcePlatform").and_then(Value::as_str) == Some(platform)
                    && p.get("name").and_then(Value::as_str) == Some(name)
            })
            .cloned();
    }
    None
}

/// 新建歌单 + 写入导入来源字段(TS createPlaylist 后逐字段赋值,最后 saveStore 一次)。
///
/// `cover_url` 为 None 时保持 TS createPlaylist 的 `coverUrl: null`。
pub fn create_imported_playlist(
    name: &str,
    description: &str,
    songs: &[Value],
    cover_url: Option<&str>,
    fields: &[(&str, Value)],
) -> Value {
    let mut pl = crate::store::create_playlist(name, Some(description));
    // TS Playlist 恒带这三个 null 字段(createPlaylist 默认值)
    pl["favoriteFolderId"] = Value::Null;
    pl["favoriteFolderName"] = Value::Null;
    pl["neteasePlaylistId"] = Value::Null;
    let song_ids: Vec<Value> = songs
        .iter()
        .filter_map(|s| s.get("id").and_then(Value::as_str))
        .map(|id| Value::String(id.to_string()))
        .collect();
    pl["songIds"] = Value::Array(song_ids.clone());
    pl["syncedIds"] = Value::Array(song_ids);
    if let Some(cover) = cover_url.filter(|c| !c.is_empty()) {
        pl["coverUrl"] = Value::String(cover.to_string());
    }
    for (k, v) in fields {
        pl[*k] = v.clone();
    }
    crate::store::update_playlist(&pl);
    crate::store::save_now();
    pl
}

/// 歌单已导入时 ipc 返回的简短摘要(TS `{id, name, count}`)。
pub fn existing_playlist_summary(pl: &Value) -> Value {
    let count = pl
        .get("songIds")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
    json!({
        "id": pl.get("id").cloned().unwrap_or(Value::Null),
        "name": pl.get("name").cloned().unwrap_or(Value::Null),
        "count": count,
    })
}

/// TS `if (songs[0].coverUrl) pl.coverUrl = songs[0].coverUrl`:取首曲封面
/// (缺失/null/空串 → None,保持 createPlaylist 的 coverUrl: null)。
pub fn first_song_cover(songs: &[Value]) -> Option<String> {
    songs
        .first()
        .and_then(|s| s.get("coverUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// ============ 同步(syncOnePlaylist) ============

/// TS syncOnePlaylist 的返回:ok 数据或 `{ok:false,error}`;
/// 外层 Err = TS 抛出(handler 的 catch → err(e))。
pub enum SyncOutcome {
    Ok { added: usize, removed: usize, total: usize },
    Refused(String),
}

/// 按 syncedIds 快照增量更新;手动加入的歌曲不会被删除。
pub async fn sync_one_playlist(pl: &Value) -> Result<SyncOutcome, String> {
    // TS 各分支都是真值判断(`if (pl.favoriteFolderId)` 等):0/''/null 都算无来源
    let favorite_folder_id = get(pl, "favoriteFolderId")
        .filter(|v| !is_falsy(v))
        .map(js_number)
        .filter(|n| !n.is_nan() && *n != 0.0);
    let netease_id = get(pl, "neteasePlaylistId")
        .filter(|v| !is_falsy(v))
        .and_then(Value::as_u64)
        .filter(|n| *n != 0);
    let qq_id = get(pl, "qqPlaylistId")
        .filter(|v| !is_falsy(v))
        .map(js_string)
        .filter(|s| !s.is_empty());
    let qishui_id = get(pl, "qishuiPlaylistId")
        .filter(|v| !is_falsy(v))
        .map(js_string)
        .filter(|s| !s.is_empty());
    let kugou_id = get(pl, "kugouPlaylistId")
        .filter(|v| !is_falsy(v))
        .map(js_string)
        .filter(|s| !s.is_empty());
    let bili_history = pl.get("biliHistory").and_then(Value::as_bool).unwrap_or(false);

    // (远端歌曲, 是否完整拉取);各平台分支与 TS syncOnePlaylist 一一对应。
    let (remote, complete): (Vec<Value>, bool) = if let Some(folder) = favorite_folder_id {
        let (songs, done) = bili_favorite_resources(folder as u64).await;
        (songs, done)
    } else if let Some(id) = netease_id {
        (netease_playlist_songs(id).await?, true)
    } else if let Some(id) = qq_id {
        (fetch_qq_playlist(&id).await?.songs, true)
    } else if qishui_id.is_some() {
        // defer:汽水音乐模块未移植(相关 ipc 仍是 P0 桩),Rust 侧不可达
        return Ok(SyncOutcome::Refused(
            "该歌单不是同步导入的歌单,无法同步".to_string(),
        ));
    } else if let Some(id) = kugou_id {
        let linked = if id.starts_with("collection_") {
            fetch_kugou_collection_playlist(&id, None).await?
        } else {
            fetch_kugou_playlist(&id).await?
        };
        (linked.songs, true)
    } else if bili_history {
        let r = bili_watch_history(3).await;
        if r.not_logged_in {
            return Ok(SyncOutcome::Refused(
                "请先在「设置 → 账号」中登录哔哩哔哩".to_string(),
            ));
        }
        (r.songs, r.complete)
    } else {
        return Ok(SyncOutcome::Refused(
            "该歌单不是同步导入的歌单,无法同步".to_string(),
        ));
    };

    if remote.is_empty() {
        return Ok(SyncOutcome::Refused(if complete {
            "远端歌单为空(可能已被删除)".to_string()
        } else {
            "拉取失败(可能未登录或网络异常)".to_string()
        }));
    }

    upsert_songs(&remote);

    let current_ids: Vec<String> = pl
        .get("songIds")
        .and_then(Value::as_array)
        .map(|a| sync_delta::string_ids(a))
        .unwrap_or_default();
    // TS `pl.syncedIds ?? []`:null/缺失 → 空快照
    let prev_synced: Vec<String> = pl
        .get("syncedIds")
        .and_then(Value::as_array)
        .map(|a| sync_delta::string_ids(a))
        .unwrap_or_default();
    let remote_ids: Vec<String> = remote
        .iter()
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let plan = sync_delta::compute_sync_plan(&current_ids, &prev_synced, &remote_ids, complete);

    let pid = pl.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let song_ids: Vec<Value> = plan
        .song_ids
        .iter()
        .map(|s| Value::String(s.clone()))
        .collect();
    let synced: Vec<Value> = plan
        .synced_ids
        .iter()
        .map(|s| Value::String(s.clone()))
        .collect();
    let total = plan.song_ids.len();
    let updated = now_ms();
    crate::store::mutate(|root| {
        if let Some(Value::Array(list)) = root.get_mut("playlists") {
            if let Some(slot) = list
                .iter_mut()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(pid.as_str()))
            {
                slot["songIds"] = Value::Array(song_ids.clone());
                slot["syncedIds"] = Value::Array(synced.clone());
                slot["updatedAt"] = Value::from(updated);
            }
        }
    });
    crate::store::save_now();
    Ok(SyncOutcome::Ok {
        added: plan.added,
        removed: plan.removed,
        total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kugou_android_sign_matches_ts() {
        let params: Vec<(String, String)> = vec![
            ("appid".into(), "1005".into()),
            ("clientver".into(), "20489".into()),
            ("clienttime".into(), "1730000000".into()),
            ("mid".into(), "1234567890123456789".into()),
            ("dfid".into(), "-".into()),
            ("uuid".into(), "-".into()),
            ("token".into(), "0".into()),
            ("userid".into(), "0".into()),
            ("global_collection_id".into(), "collection_3_80905275_1614_0".into()),
            ("page".into(), "1".into()),
            ("pagesize".into(), "100".into()),
        ];
        assert_eq!(kg_android_sign(&params, "normal"), "20eaddfa90ac0651cd05fa20161a16ce");
        assert_eq!(kg_android_sign(&params, "concept"), "f97e6190bcfedd84f6298c88d0edae91");
    }

    #[test]
    fn kugou_lite_sign_matches_ts() {
        let params: Vec<(String, String)> = vec![
            ("dfid".into(), "-".into()),
            ("mid".into(), "1234567890123456789".into()),
            ("uuid".into(), "-".into()),
            ("appid".into(), "3116".into()),
            ("clientver".into(), "11440".into()),
            ("clienttime".into(), "1730000000".into()),
            ("token".into(), "TOKEN123".into()),
            ("userid".into(), "42".into()),
            ("plat".into(), "1".into()),
        ];
        let body = "{\"userid\":\"42\",\"token\":\"TOKEN123\",\"total_ver\":979,\"type\":2,\"page\":1,\"pagesize\":100}";
        assert_eq!(kg_lite_sign(&params, body), "48a512d5f62a54462307ed72e41f827b");
        assert_eq!(kg_lite_sign(&params, ""), "3027d2713c7c0b42401fd45a0f17a924");
    }

    #[test]
    fn kugou_web_sign_matches_ts() {
        let params: Vec<(String, String)> = vec![
            ("appid".into(), "1014".into()),
            ("clientver".into(), "9003".into()),
            ("clienttime".into(), "1730000000".into()),
            ("mid".into(), "1234567890123456789".into()),
            ("uuid".into(), "1234567890123456789".into()),
            ("dfid".into(), "-".into()),
            ("userid".into(), "42".into()),
            ("token".into(), "TOKEN123".into()),
            ("type".into(), "2".into()),
            ("page".into(), "1".into()),
            ("pagesize".into(), "100".into()),
            ("plat".into(), "1".into()),
        ];
        assert_eq!(kg_web_sign(&params), "9e7148258ad738267208eb577b4b066c");
        assert_eq!(kg_web_sign(&[]), "794103bf9ab4e62208d6cd94f7dee4fe");
    }

    #[test]
    fn kugou_mid_from_guid_matches_ts() {
        let hex = md5_hex("0123456789abcdef0123456789abcdef");
        let mid = BigInt::parse_bytes(hex.as_bytes(), 16)
            .map(|n| n.to_str_radix(10))
            .unwrap();
        assert_eq!(mid, "176905054734845483393488264506404844848");
    }
}
