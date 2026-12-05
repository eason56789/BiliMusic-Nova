//! 网易云音乐 API 客户端核心(P1 移植自 Electron 端 `src/main/api/netease.ts`)。
//!
//! 本阶段只移植:
//! - cookie 状态(TS 24-30 的 setter/getter + TS 207-226 的默认指纹 cookie)
//! - 请求封装 `weapi_post` / `eapi_post` / `plain_get`(与 TS `request()` 的
//!   头/URL/体逐字段一致)
//! - `get_song_url`(EAPI `/song/enhance/player/url/v1`,TS 568-587)
//! - `search`(WEAPI `/search/get`,即 TS `neteaseSearch` 使用的接口;
//!   TS 注释说明桌面端 cloudsearch/get/web 会报 50000005 反爬,故用经典 search/get)
//!
//! 加密载荷使用手工构造的 JSON 字符串,键序与 TS `JSON.stringify`(插入序)一致。
//! cookie 为模块级全局状态(OnceLock,镜像 TS 的模块级变量),登录/人机验证等
//! 流程由后续阶段接入,通过 `set_cookies` 注入完整 cookie map。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, COOKIE, REFERER, USER_AGENT,
};
use serde_json::Value;

use rand::Rng;

use super::http::{self, HttpError, HttpResult};
use super::netease_crypto as crypto;

/// PC 网页 UA(TS netease.ts 常量 UA)。
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// 质量档位(与渲染层设置项顺序一致:`standard < higher < exhigh < lossless < hires`)。
pub const QUALITY_STANDARD: u32 = 0;
pub const QUALITY_HIGHER: u32 = 1;
pub const QUALITY_EXHIGH: u32 = 2;
pub const QUALITY_LOSSLESS: u32 = 3;
pub const QUALITY_HIRES: u32 = 4;

/// 搜索默认条数(TS `searchSongs` 的 limit 默认值)。
const SEARCH_LIMIT: u32 = 30;

// ============ cookie 状态(TS netease.ts 24-30 + 207-226) ============

/// 模块级 cookie 状态(name → value),镜像 TS `let cookies: Record<string, string>`。
static COOKIES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn cookie_lock() -> &'static Mutex<HashMap<String, String>> {
    COOKIES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 在 cookie 锁内执行 `f`;首次访问时种入默认反风控指纹 cookie。
fn with_cookies<T>(f: impl FnOnce(&mut HashMap<String, String>) -> T) -> T {
    let mut map = cookie_lock().lock().unwrap_or_else(|e| e.into_inner());
    if map.is_empty() {
        seed_fingerprint_cookies(&mut map);
    }
    f(&mut map)
}

/// TS `generateDeviceId()`:52 位大写十六进制设备 id。
fn generate_device_id() -> String {
    const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let mut rng = rand::thread_rng();
    (0..52)
        .map(|_| HEX_UPPER[rng.gen_range(0..16)] as char)
        .collect()
}

/// TS `randomHex32()`:16 字节 → 32 位 hex。
fn random_hex32() -> String {
    let mut rng = rand::thread_rng();
    let bytes: [u8; 16] = rng.gen();
    hex::encode(bytes)
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// TS `buildRiskCookies()`(207-226):完整反风控 cookie 指纹。
/// 字段集与 NeteaseCloudMusicApiEnhanced 的 processCookieObject 一致;
/// 本模块只在全局 cookie 为空时种入一次(deviceId 进程内保持不变)。
fn seed_fingerprint_cookies(map: &mut HashMap<String, String>) {
    let nuid = random_hex32();
    let now = now_millis();
    let mut rng = rand::thread_rng();
    let wn: String = (0..6).map(|_| (rng.gen_range(b'a'..=b'z')) as char).collect();
    let defaults = [
        ("os", "pc"),
        ("appver", "3.1.17.204416"),
        ("osver", "Microsoft-Windows-10-Professional-build-19045-64bit"),
        ("channel", "netease"),
    ];
    for (k, v) in defaults {
        map.insert(k.to_string(), v.to_string());
    }
    map.insert("deviceId".to_string(), generate_device_id());
    map.insert("_ntes_nuid".to_string(), nuid.clone());
    map.insert("_ntes_nnid".to_string(), format!("{nuid},{now}"));
    map.insert("WNMCID".to_string(), format!("{wn}.{now}.01.0"));
    map.insert("WEVNSM".to_string(), "1.0.0".to_string());
    map.insert("NMTID".to_string(), random_hex32());
}

/// TS `setNeteaseCookies(c)`:整体替换 cookie map;
/// 缺省时补 `os=pc` / `appver=8.10.35`(与 TS 一致)。
/// P3 登录后把解密出的完整用户 cookie map 喂进来即可。
pub fn set_cookies(c: HashMap<String, String>) {
    with_cookies(|map| {
        *map = c;
        map.entry("os".to_string())
            .or_insert_with(|| "pc".to_string());
        map.entry("appver".to_string())
            .or_insert_with(|| "8.10.35".to_string());
    });
}

/// TS `getNeteaseCookies()`:返回 cookie map 快照。
pub fn cookies() -> HashMap<String, String> {
    with_cookies(|map| map.clone())
}

/// TS `neteaseHasLogin()`。
pub fn has_login() -> bool {
    with_cookies(|map| {
        map.get("MUSIC_U")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
    })
}

/// TS `cookieHeader()`:全部 cookie 拼成 Cookie 头值。
fn cookie_header() -> String {
    with_cookies(|map| {
        map.iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// TS `mergeSetCookies(headers)`:把响应 Set-Cookie 合并进全局 cookie 状态。
fn merge_set_cookies(set_cookies: &[String]) {
    with_cookies(|map| {
        for sc in set_cookies {
            if let Some((name, value)) = http::parse_set_cookie(sc) {
                map.insert(name, value);
            }
        }
    });
}

// ============ 请求封装(TS `request()`,头/URL/体逐字段一致) ============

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
    let cookie = cookie_header();
    if !cookie.is_empty() {
        let value = HeaderValue::from_str(&cookie)
            .map_err(|e| HttpError(format!("invalid cookie header: {e}")))?;
        headers.insert(COOKIE, value);
    }
    Ok(())
}

/// TS `callWeApi`:WEAPI POST `https://music.163.com/weapi{path}`,
/// query 带 `csrf_token`,体为 `params=<b64>&encSecKey=<hex>`。
async fn weapi_post(path: &str, payload_json: &str) -> HttpResult<Value> {
    let p = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
    let csrf = with_cookies(|map| map.get("__csrf").cloned().unwrap_or_default());
    let url = format!(
        "https://music.163.com/weapi{p}?csrf_token={}",
        http::form_urlencode(&csrf)
    );
    let (params, enc_sec_key) = crypto::weapi(payload_json, None);
    let mut headers = base_headers();
    add_cookie_header(&mut headers)?;
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let body = format!(
        "params={}&encSecKey={}",
        http::form_urlencode(&params),
        http::form_urlencode(&enc_sec_key)
    );
    let resp = http::http_post_text(&url, body.as_bytes(), &headers).await?;
    merge_set_cookies(&resp.set_cookies);
    serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}; body: {}", http::head(&resp.text, 200))))
}

/// TS `callEApi`:EAPI POST `https://interface.music.163.com/eapi{path}`,
/// 体为 `params=<大写hex>`。
async fn eapi_post(path: &str, payload_json: &str) -> HttpResult<Value> {
    let p = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
    let url = format!("https://interface.music.163.com/eapi{p}");
    let params = crypto::eapi(&format!("/eapi{p}"), payload_json);
    let mut headers = base_headers();
    add_cookie_header(&mut headers)?;
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let body = format!("params={}", http::form_urlencode(&params));
    let resp = http::http_post_text(&url, body.as_bytes(), &headers).await?;
    merge_set_cookies(&resp.set_cookies);
    serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}; body: {}", http::head(&resp.text, 200))))
}

/// TS `getApi`/plainGet:明文 GET(无加密参数),带公共头 + Cookie。
async fn plain_get(url: &str) -> HttpResult<Value> {
    let mut headers = base_headers();
    add_cookie_header(&mut headers)?;
    let resp = http::http_get_text(url, &headers).await?;
    merge_set_cookies(&resp.set_cookies);
    serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}; body: {}", http::head(&resp.text, 200))))
}

/// TS `ensureWeapiSession`:GET `https://music.163.com/` 预热会话
/// (响应是 HTML,不解析 JSON;失败忽略)。
async fn ensure_weapi_session() {
    let mut headers = base_headers();
    let _ = add_cookie_header(&mut headers);
    let _ = http::http_get_text("https://music.163.com/", &headers).await;
}

// ============ JSON 小工具 ============

/// JSON 字符串字面量(带引号;转义规则与 JSON.stringify 对 CJK 一样保持原样输出)。
fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn code_of(json: &Value) -> Option<i64> {
    json.get("code").and_then(Value::as_i64)
}

/// 质量档位 → 网易云 `level` 参数(未知值回落到 exhigh,即 TS getSongUrl 默认)。
pub fn level_from_quality(quality: u32) -> &'static str {
    match quality {
        QUALITY_STANDARD => "standard",
        QUALITY_HIGHER => "higher",
        QUALITY_EXHIGH => "exhigh",
        QUALITY_LOSSLESS => "lossless",
        QUALITY_HIRES => "hires",
        _ => "exhigh",
    }
}

// ============ 歌曲播放地址(TS getSongUrl,568-587) ============

/// 获取播放地址(EAPI `/song/enhance/player/url/v1`)。返回原始 JSON 响应
/// (`code` + `data[0].url/type/level/freeTrialInfo` 等)。
///
/// `quality`:[`QUALITY_STANDARD`]..[`QUALITY_HIRES`](0=standard, 1=higher,
/// 2=exhigh, 3=lossless, 4=hires;未知值回落 exhigh,与 TS 默认 level 一致)。
pub async fn get_song_url(song_id: u64, quality: u32) -> HttpResult<Value> {
    let level = level_from_quality(quality);
    let payload = format!(
        "{{\"ids\":\"[{song_id}]\",\"level\":\"{level}\",\"encodeType\":\"flac\"}}"
    );
    let call = || eapi_post("/song/enhance/player/url/v1", &payload);
    let mut json = call().await?;
    // TS:code 301 且已登录时预热会话后重试一次
    if code_of(&json) == Some(301) && has_login() {
        ensure_weapi_session().await;
        json = call().await?;
    }
    Ok(json)
}

// ============ 搜索(TS neteaseSearch 使用的接口) ============

/// 歌曲搜索:WEAPI `/search/get`(type=1)。
///
/// 注意:桌面端 cloudsearch/get/web 会返回 50000005 反爬拦截(TS 注释),
/// 故沿用经典 search/get。返回原始 JSON(`result.songs/songCount/more`)。
/// limit 固定 30(TS `searchSongs` 默认值)。
pub async fn search(keyword: &str, offset: u32) -> HttpResult<Value> {
    let payload = format!(
        "{{\"s\":{},\"type\":\"1\",\"limit\":\"{}\",\"offset\":\"{offset}\"}}",
        json_quote(keyword),
        SEARCH_LIMIT
    );
    weapi_post("/search/get", &payload).await
}

// ============ 明文 POST(TS callApi 的 'API' 模式,无加密) ============

/// TS `callApi`:明文 POST `https://music.163.com/api{path}`,体为
/// `URLSearchParams` 表单键值(不加密,默认带 Cookie)。仅本文件内部使用。
async fn api_post_form(path: &str, form: &[(&str, String)]) -> HttpResult<Value> {
    let p = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
    let url = format!("https://music.163.com/api{p}");
    let body = form
        .iter()
        .map(|(k, v)| format!("{k}={}", http::form_urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut headers = base_headers();
    add_cookie_header(&mut headers)?;
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let resp = http::http_post_text(&url, body.as_bytes(), &headers).await?;
    merge_set_cookies(&resp.set_cookies);
    serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}; body: {}", http::head(&resp.text, 200))))
}

// ============ 歌曲明细(TS getSongDetail 589-598 / getSongDetailRaw 599-626) ============

/// 批量歌曲明细:WEAPI `/v3/song/detail`,载荷
/// `{"c":"[{\"id\":...},...]","ids":"[...]"}`(与 TS getSongDetail 一致;
/// getSongDetailRaw 是单 id 特例,`song_detail(&[id])` 同样覆盖)。
/// 返回原始 JSON(`songs` 数组:al/ar album publishTime pop fee 等全量字段,
/// `api:songDetail` 弹窗所需的 专辑/发行时间/人气/付费标记 都在里面)。
pub async fn song_detail(ids: &[u64]) -> HttpResult<Value> {
    let c: Vec<String> = ids.iter().map(|id| format!("{{\\\"id\\\":{id}}}")).collect();
    let ids_csv: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    let payload = format!(
        "{{\"c\":\"[{}]\",\"ids\":\"[{}]\"}}",
        c.join(","),
        ids_csv.join(",")
    );
    weapi_post("/v3/song/detail", &payload).await
}

// ============ 歌单(TS getPlaylistDetail 670-674 / getPlaylistDetailWithMeta
// 675-696 / getPlaylistMeta 735-760) ============

/// 歌单曲目聚合单批条数(TS getPlaylistDetailWithMeta 的 batch = 500)。
const PLAYLIST_SONGS_BATCH: usize = 500;

/// 歌单全部曲目:明文 GET `/api/v6/playlist/detail?id={id}&n=100000&s=8`
/// 取 trackIds,再按 500/批 WEAPI `/v3/song/detail` 拉明细(TS 逐字段一致)。
/// 返回 TS-shaped 聚合对象 `{name, coverUrl, songs:[原始 v3 明文...]}`,
/// 即 TS getPlaylistDetailWithMeta 的形状(songs 不做 songFromNetease 映射,
/// 保留端点原始 JSON)。
pub async fn playlist_songs(playlist_id: u64) -> HttpResult<Value> {
    let url = format!(
        "https://music.163.com/api/v6/playlist/detail?id={playlist_id}&n=100000&s=8"
    );
    let json = plain_get(&url).await?;
    let name = json
        .pointer("/playlist/name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cover_url = json
        .pointer("/playlist/coverImgUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let track_ids: Vec<u64> = json
        .pointer("/playlist/trackIds")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|t| t.get("id").and_then(Value::as_u64))
                .collect()
        })
        .unwrap_or_default();
    let mut songs: Vec<Value> = Vec::with_capacity(track_ids.len());
    for batch in track_ids.chunks(PLAYLIST_SONGS_BATCH) {
        let part = song_detail(batch).await?;
        if let Some(arr) = part.get("songs").and_then(Value::as_array) {
            songs.extend(arr.iter().cloned());
        }
    }
    Ok(serde_json::json!({
        "name": name,
        "coverUrl": cover_url,
        "songs": songs,
    }))
}

/// 歌单元信息原始响应:明文 GET `/api/v6/playlist/detail?id={id}&n=10&s=8`
/// (TS getPlaylistMeta 的同一端点)。返回原始 JSON(`code` + `playlist`:
/// name/coverImgUrl/description/playCount/subscribedCount/shareCount/
/// commentCount/createTime/updateTime/creator.nickname/tags/trackCount),
/// TS 的 NeteasePlaylistMeta 扁平映射由调用方按需取字段。
pub async fn playlist_meta(playlist_id: u64) -> HttpResult<Value> {
    let url = format!("https://music.163.com/api/v6/playlist/detail?id={playlist_id}&n=10&s=8");
    plain_get(&url).await
}

// ============ 歌手(TS getArtistSongs 726-734 / getArtistDetail 761-787) ============

/// 歌手热门歌曲:WEAPI `/artist/top/song`,载荷
/// `{"id":"{id}","order":"hot","limit":"{limit}","offset":"{offset}"}`。
/// TS getArtistSongs 只传 `{id, order:'hot'}`(limit/offset 走服务端默认);
/// NCMA artist_top_song 模块的标准参数是 `{order, id, limit, offset}`,
/// Rust 签名按任务要求带 offset/limit(`limit=0` 回落 NCMA 默认 100)。
/// 返回原始 JSON(`songs` 数组)。
pub async fn artist_songs(artist_id: u64, offset: u32, limit: u32) -> HttpResult<Value> {
    let limit = if limit == 0 { 100 } else { limit };
    let payload = format!(
        "{{\"id\":\"{artist_id}\",\"order\":\"hot\",\"limit\":\"{limit}\",\"offset\":\"{offset}\"}}"
    );
    weapi_post("/artist/top/song", &payload).await
}

/// 歌手详情:WEAPI `/v1/artist/{id}`(载荷 `{}`,带 name/picUrl/briefDesc/
/// alias/musicSize/albumSize/mvSize) + WEAPI `/artist/follow/count/get`
/// 取粉丝数(与 TS 一致:失败不影响主流程)。成功时把 `fansCount` 注入
/// 返回 JSON 的 `artist` 对象。neteaseWiki.ts 复用同一资料(briefDesc 在
/// 原始响应里,无需重复请求)。返回原始 JSON(`code` + `artist`)。
pub async fn artist_detail(artist_id: u64) -> HttpResult<Value> {
    let mut json = weapi_post(&format!("/v1/artist/{artist_id}"), "{}").await?;
    if let Ok(fans) = weapi_post(
        "/artist/follow/count/get",
        &format!("{{\"id\":\"{artist_id}\"}}"),
    )
    .await
    {
        let n = fans
            .pointer("/data/fansCnt")
            .and_then(Value::as_i64)
            .filter(|n| *n >= 0);
        if let (Some(n), Some(artist)) = (n, json.get_mut("artist")) {
            if artist.is_object() {
                artist["fansCount"] = Value::from(n);
            }
        }
    }
    Ok(json)
}

// ============ 个性化推荐(TS getPersonalizedPlaylists 803-829) ============

/// 推荐歌单条数(TS 默认 12;IPC api:neteasePersonalized 也传 12)。
const PERSONALIZED_LIMIT: u32 = 12;

/// 网易云推荐歌单(主页展示,无需登录)。与 TS 一致:先试明文公开接口
/// `POST /api/personalized/playlist`(form: limit=12&total=true),结果为空
/// 或请求失败再回落 WEAPI `/personalized`(limit=12)。返回原始 JSON
/// (`code` + `result` 数组:id/name/picUrl/playCount/creator 等)。
pub async fn personalized() -> HttpResult<Value> {
    let plain = api_post_form(
        "/personalized/playlist",
        &[
            ("limit", PERSONALIZED_LIMIT.to_string()),
            ("total", "true".to_string()),
        ],
    )
    .await;
    if let Ok(json) = plain {
        let list = json.get("result").and_then(Value::as_array);
        if list.map_or(false, |a| !a.is_empty()) {
            // 渲染层要的是映射后的数组(NeteasePlaylistBrief[]),不是接口原始 JSON。
            // 直接返回原始对象会让 recList.length 为 undefined,主页显示"加载失败"。
            return Ok(map_personalized(list.unwrap_or(&vec![])));
        }
    }
    let json = weapi_post(
        "/personalized",
        &format!("{{\"limit\":\"{PERSONALIZED_LIMIT}\"}}"),
    )
    .await?;
    let list = json.get("result").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(map_personalized(&list))
}

/// 推荐歌单 → `NeteasePlaylistBrief[]`(TS `getPersonalizedPlaylists` 的 map)。
/// 字段名必须与 TS 一致:`count` 取 `playCount`(原始接口里没有 `count`)。
fn map_personalized(list: &[Value]) -> Value {
    Value::Array(
        list.iter()
            .map(|p| {
                serde_json::json!({
                    // ⚠️ 接口把 playCount 当浮点发(如 5130204.0),
                    // `as_i64()` 对浮点返回 None —— 必须用 number_of 再取整,
                    // 否则 count 全是 0,UI 显示「0次播放」。
                    "id": p.get("id").map(number_of).unwrap_or(0.0) as i64,
                    "name": p.get("name").and_then(Value::as_str).unwrap_or(""),
                    "coverUrl": p.get("picUrl").and_then(Value::as_str).unwrap_or(""),
                    "count": p.get("playCount").map(number_of).unwrap_or(0.0).round() as i64,
                    "creator": p.pointer("/creator/nickname").and_then(Value::as_str).unwrap_or(""),
                })
            })
            .collect(),
    )
}


/// 临时探针(诊断 suggest 用,随 suggest 修复一并删除)
pub async fn weapi_post_for_probe(path: &str, payload: &str) -> HttpResult<Value> {
    weapi_post(path, payload).await
}

// ============ 登录辅助(P4 auth 通道追加) ============

/// TS `request(..., { useCookies: false })` 的 WEAPI 形态:不附加 Cookie 头、
/// `csrf_token` 固定为空串,但仍把响应 Set-Cookie 合并进全局 cookie 状态
/// (TS 的 `mergeSetCookies` 在 `useCookies` 为 false 时同样执行)。
///
/// 二维码 unikey / 轮询都用这个形态:未登录时带匿名指纹 cookie 反而会让服务端
/// 走另一条风控分支(TS 注释 "useCookies: false")。
pub async fn weapi_post_no_cookies(path: &str, payload_json: &str) -> HttpResult<Value> {
    let p = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url = format!("https://music.163.com/weapi{p}?csrf_token=");
    let (params, enc_sec_key) = crypto::weapi(payload_json, None);
    let mut headers = base_headers();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let body = format!(
        "params={}&encSecKey={}",
        http::form_urlencode(&params),
        http::form_urlencode(&enc_sec_key)
    );
    let resp = http::http_post_text(&url, body.as_bytes(), &headers).await?;
    merge_set_cookies(&resp.set_cookies);
    serde_json::from_str(&resp.text).map_err(|e| {
        HttpError(format!(
            "JSON parse error: {e}; body: {}",
            http::head(&resp.text, 200)
        ))
    })
}

/// TS `getNeteaseAccount()`:WEAPI `/w/nuser/account/get` → `{userId,nickname,avatarUrl}`。
/// 未登录/无 profile 时返回 `None`。
pub async fn get_account() -> HttpResult<Option<Value>> {
    let json = weapi_post_for_probe("/w/nuser/account/get", "{}").await?;
    if code_of(&json) != Some(200) {
        return Ok(None);
    }
    let Some(profile) = json.get("profile") else {
        return Ok(None);
    };
    if profile.is_null() {
        return Ok(None);
    }
    Ok(Some(serde_json::json!({
        "userId": profile.get("userId").and_then(Value::as_i64).unwrap_or(0),
        "nickname": profile.get("nickname").and_then(Value::as_str).unwrap_or(""),
        "avatar": profile.get("avatarUrl").and_then(Value::as_str).unwrap_or(""),
    })))
}

/// 把一批 cookie 合并进全局状态(TS `finishLogin` 的 `Object.assign(cookies, session.cookies)`)。
pub fn merge_cookies(extra: HashMap<String, String>) {
    let mut current = cookies();
    for (k, v) in extra {
        current.insert(k, v);
    }
    set_cookies(current);
}

// ============ 登录(TS netease.ts 150-480 的手机号/二维码流程) ============
//
// 移植要点(勿凭记忆改):
// - 登录请求走 WEAPI,但**不带** `?csrf_token=` query,而是把 csrf_token 放进密文载荷;
// - UA 换成 `LOGIN_UA`(Chrome 140),能显著降低"网络环境存在安全风险"风控;
// - 发码与登录必须复用同一个 cookie 会话(风控要求),10 分钟有效;
// - 登录成功以 Set-Cookie 里的 `MUSIC_U` 为准。

/// 登录专用 UA(TS `LOGIN_UA`,Chrome 140)。
const LOGIN_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
/// 登录会话有效期(TS `LOGIN_SESSION_TTL` = 10 分钟,毫秒)。
const LOGIN_SESSION_TTL_MS: u128 = 10 * 60_000;

/// TS `cloudmusicDllEncodeId`:deviceId 与固定密钥逐字节异或后取 MD5-Base64。
///
/// 注意按 **字符** 而不是字节异或(TS `c.charCodeAt(0)`):deviceId 恒为 ASCII,
/// 两者等价;这里按字节实现更直接,并对非 ASCII 输入按 UTF-8 字节处理。
pub fn cloudmusic_dll_encode_id(device_id: &str) -> String {
    const KEY: &[u8] = b"3go8&$8*3*3h0k(2)2";
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let xored: Vec<u8> = device_id
        .as_bytes()
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ KEY[i % KEY.len()])
        .collect();
    let mut hasher = md5::Md5::new();
    use md5::Digest;
    hasher.update(&xored);
    STANDARD.encode(hasher.finalize())
}

/// TS `buildRiskCookies()` 的纯函数形态(全部随机值显式传入,便于对拍)。
///
/// 返回**有序**键值对,顺序与 TS 对象字面量一致。
pub fn build_risk_cookies_with(
    device_id: &str,
    nuid: &str,
    now_ms: u128,
    wn: &str,
    nmtid: &str,
) -> Vec<(String, String)> {
    vec![
        ("os".to_string(), "pc".to_string()),
        ("appver".to_string(), "3.1.17.204416".to_string()),
        (
            "osver".to_string(),
            "Microsoft-Windows-10-Professional-build-19045-64bit".to_string(),
        ),
        ("channel".to_string(), "netease".to_string()),
        ("deviceId".to_string(), device_id.to_string()),
        ("_ntes_nuid".to_string(), nuid.to_string()),
        ("_ntes_nnid".to_string(), format!("{nuid},{now_ms}")),
        ("WNMCID".to_string(), format!("{wn}.{now_ms}.01.0")),
        ("WEVNSM".to_string(), "1.0.0".to_string()),
        ("NMTID".to_string(), nmtid.to_string()),
    ]
}

/// TS `buildRiskCookies()`:设备指纹 + 随机值。`deviceId` 复用全局 cookie 里的值
/// (首次生成后进程内保持不变,与 TS 的 `cookies.deviceId` 持久化语义一致)。
pub fn build_risk_cookies() -> HashMap<String, String> {
    let device_id = with_cookies(|map| {
        map.entry("deviceId".to_string())
            .or_insert_with(generate_device_id)
            .clone()
    });
    let nuid = random_hex32();
    let nmitd = random_hex32();
    let now = now_millis();
    let wn: String = {
        let mut rng = rand::thread_rng();
        (0..6).map(|_| (rng.gen_range(b'a'..=b'z')) as char).collect()
    };
    build_risk_cookies_with(&device_id, &nuid, now, &wn, &nmitd)
        .into_iter()
        .collect()
}

/// 登录会话(TS `LoginSession`)。
#[derive(Clone)]
struct LoginSession {
    cookies: HashMap<String, String>,
    expires_at: u128,
    phone: Option<String>,
    countrycode: Option<String>,
}

impl LoginSession {
    fn alive(&self) -> bool {
        self.expires_at > now_millis()
    }
}

static LOGIN_SESSION: OnceLock<Mutex<Option<LoginSession>>> = OnceLock::new();

fn login_session_cell() -> &'static Mutex<Option<LoginSession>> {
    LOGIN_SESSION.get_or_init(|| Mutex::new(None))
}

fn take_session() -> Option<LoginSession> {
    login_session_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn put_session(session: LoginSession) {
    *login_session_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
}

fn clear_session() {
    *login_session_cell().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 把 `__csrf` 插入已序列化的 JSON 对象末尾(等价 TS `{...data, csrf_token}`)。
fn json_with_csrf(base_json: &str, csrf: &str) -> String {
    let trimmed = base_json.trim_end();
    if let Some(body) = trimmed.strip_suffix('}') {
        if body.trim_end().ends_with('{') {
            return format!("{{\"csrf_token\":{}}}", json_quote(csrf));
        }
        return format!("{body},\"csrf_token\":{}}}", json_quote(csrf));
    }
    format!("{{\"csrf_token\":{}}}", json_quote(csrf))
}

/// TS `readLoginSetCookies`:响应 Set-Cookie → name/value map。
fn read_login_set_cookies(set_cookies: &[String]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for sc in set_cookies {
        if let Some((name, value)) = http::parse_set_cookie(sc) {
            out.insert(name, value);
        }
    }
    out
}

/// TS `loginRequest`:密文载荷含 csrf_token,UA 用 LOGIN_UA,会话 cookie 手动拼头;
/// 响应 Set-Cookie 回填会话。
async fn login_request(path: &str, base_json: &str, session: &mut LoginSession) -> HttpResult<Value> {
    let csrf = session.cookies.get("__csrf").cloned().unwrap_or_default();
    let payload = json_with_csrf(base_json, &csrf);
    let (params, enc_sec_key) = crypto::weapi(&payload, None);
    let p = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url = format!("https://music.163.com/weapi{p}");
    let cookie_str = session
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(LOGIN_UA));
    headers.insert(REFERER, HeaderValue::from_static("https://music.163.com/"));
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    if !cookie_str.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&cookie_str) {
            headers.insert(COOKIE, value);
        }
    }
    let body = format!(
        "params={}&encSecKey={}",
        http::form_urlencode(&params),
        http::form_urlencode(&enc_sec_key)
    );
    let resp = http::http_post_text(&url, body.as_bytes(), &headers).await?;
    for (k, v) in read_login_set_cookies(&resp.set_cookies) {
        session.cookies.insert(k, v);
    }
    serde_json::from_str(&resp.text).map_err(|e| {
        HttpError(format!(
            "JSON parse error: {e}; body: {}",
            http::head(&resp.text, 200)
        ))
    })
}

/// TS `ensureAnonymousToken`:注册匿名令牌(MUSIC_A),失败不阻断登录。
async fn ensure_anonymous_token() {
    if cookies().contains_key("MUSIC_A") {
        return;
    }
    let device_id = generate_device_id();
    let mut session = LoginSession {
        cookies: build_risk_cookies(),
        expires_at: now_millis() + LOGIN_SESSION_TTL_MS,
        phone: None,
        countrycode: None,
    };
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let encoded = STANDARD.encode(format!(
        "{device_id} {}",
        cloudmusic_dll_encode_id(&device_id)
    ));
    let body = format!("{{\"username\":{}}}", json_quote(&encoded));
    if let Ok(json) = login_request("register/anonimous", &body, &mut session).await {
        if code_of(&json) == Some(200) {
            merge_cookies(session.cookies.clone());
        }
    }
}

/// TS `freshLoginSession`:反风控指纹 + 匿名令牌(+ 人机验证窗口带来的额外 cookie)。
async fn fresh_login_session(
    phone: Option<&str>,
    countrycode: Option<&str>,
    extra_cookies: Option<&str>,
) -> LoginSession {
    ensure_anonymous_token().await;
    let mut cookies_map = build_risk_cookies();
    let global = cookies();
    if let Some(v) = global.get("MUSIC_A") {
        cookies_map.insert("MUSIC_A".to_string(), v.clone());
    }
    if let Some(v) = global.get("__csrf") {
        cookies_map.insert("__csrf".to_string(), v.clone());
    }
    if let Some(extra) = extra_cookies {
        for pair in extra.split(';') {
            if let Some(idx) = pair.find('=') {
                let name = pair[..idx].trim();
                let value = pair[idx + 1..].trim();
                if !name.is_empty() {
                    cookies_map.insert(name.to_string(), value.to_string());
                }
            }
        }
    }
    LoginSession {
        cookies: cookies_map,
        expires_at: now_millis() + LOGIN_SESSION_TTL_MS,
        phone: phone.map(str::to_string),
        countrycode: countrycode.map(str::to_string),
    }
}

/// 把 extraCookies 合并进已有会话(TS 每个入口都做的同名循环)。
fn merge_extra_cookies(session: &mut LoginSession, extra_cookies: Option<&str>) {
    if let Some(extra) = extra_cookies {
        for pair in extra.split(';') {
            if let Some(idx) = pair.find('=') {
                let name = pair[..idx].trim();
                let value = pair[idx + 1..].trim();
                if !name.is_empty() {
                    session.cookies.insert(name.to_string(), value.to_string());
                }
            }
        }
    }
}

/// TS `withFriendlyMessage`:错误码 → 中文文案。
fn with_friendly_message(json: Value) -> Value {
    if code_of(&json) == Some(200) {
        return json;
    }
    let code = code_of(&json).unwrap_or(0);
    let known = match code {
        400 => Some("手机号或验证码无效"),
        501 => Some("手机号尚未注册"),
        502 => Some("登录凭证校验失败"),
        503 => Some("验证码错误或已过期"),
        405 => Some("操作过于频繁,请稍后重试"),
        _ => None,
    };
    let message = match known {
        Some(m) => m.to_string(),
        None => match json.get("message").and_then(Value::as_str) {
            Some(m) => format!("{m} ({code})"),
            None => format!("登录失败({code}),请尝试扫码登录"),
        },
    };
    let mut out = json;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("message".to_string(), Value::String(message));
    }
    out
}

/// TS `sendCaptcha(phone, ctcode='86', extraCookies)`:发送短信验证码。
pub async fn send_captcha(
    phone: &str,
    countrycode: &str,
    extra_cookies: Option<&str>,
) -> HttpResult<Value> {
    let reuse = take_session().filter(|s| {
        s.alive()
            && s.phone.as_deref() == Some(phone)
            && s.countrycode.as_deref() == Some(countrycode)
    });
    let mut session = match reuse {
        Some(s) => s,
        None => fresh_login_session(Some(phone), Some(countrycode), None).await,
    };
    merge_extra_cookies(&mut session, extra_cookies);
    let body = format!(
        "{{\"ctcode\":{},\"cellphone\":{},\"secrete\":\"music_middleuser_pclogin\"}}",
        json_quote(countrycode),
        json_quote(phone)
    );
    let json = login_request("sms/captcha/sent", &body, &mut session).await?;
    if code_of(&json) != Some(200) {
        clear_session();
        let message = json
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("验证码发送失败,请稍后重试")
            .to_string();
        let mut out = json;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("message".to_string(), Value::String(message));
        }
        return Ok(out);
    }
    if json.get("data").and_then(Value::as_bool) != Some(true) {
        let mut out = json;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("code".to_string(), Value::from(500));
            obj.insert(
                "message".to_string(),
                Value::String("网易云未确认发送验证码,请稍后重试".to_string()),
            );
        }
        return Ok(out);
    }
    session.expires_at = now_millis() + LOGIN_SESSION_TTL_MS;
    put_session(session);
    Ok(json)
}

/// TS `loginByCaptcha`:验证码登录(复用发码会话)。
pub async fn login_by_captcha(
    phone: &str,
    captcha: &str,
    countrycode: &str,
    extra_cookies: Option<&str>,
) -> HttpResult<Value> {
    let reuse = take_session().filter(|s| {
        s.alive() && s.phone.as_deref() == Some(phone)
    });
    let mut session = match reuse {
        Some(s) => s,
        None => fresh_login_session(Some(phone), Some(countrycode), None).await,
    };
    merge_extra_cookies(&mut session, extra_cookies);
    let body = format!(
        "{{\"type\":\"1\",\"https\":\"true\",\"phone\":{},\"countrycode\":{},\"captcha\":{},\"remember\":\"true\",\"secureCaptcha\":\"\"}}",
        json_quote(phone),
        json_quote(countrycode),
        json_quote(captcha)
    );
    let json = login_request("w/login/cellphone", &body, &mut session).await?;
    if code_of(&json) != Some(200) {
        return Ok(with_friendly_message(json));
    }
    if !session.cookies.contains_key("MUSIC_U") && !cookies().contains_key("MUSIC_U") {
        return Ok(serde_json::json!({ "code": 502, "message": "网易云未返回有效登录凭证" }));
    }
    merge_cookies(session.cookies.clone());
    clear_session();
    Ok(json)
}

/// TS `loginByPassword`:密码登录(md5 后再加密传输)。
pub async fn login_by_password(
    phone: &str,
    password: &str,
    countrycode: &str,
    extra_cookies: Option<&str>,
) -> HttpResult<Value> {
    let mut session =
        fresh_login_session(Some(phone), Some(countrycode), extra_cookies).await;
    let body = format!(
        "{{\"type\":\"0\",\"https\":\"true\",\"phone\":{},\"countrycode\":{},\"password\":{},\"remember\":\"true\",\"secureCaptcha\":\"\"}}",
        json_quote(phone),
        json_quote(countrycode),
        json_quote(&crypto::md5_hex(password))
    );
    let json = login_request("w/login/cellphone", &body, &mut session).await?;
    if code_of(&json) != Some(200) {
        return Ok(with_friendly_message(json));
    }
    if !session.cookies.contains_key("MUSIC_U") && !cookies().contains_key("MUSIC_U") {
        return Ok(serde_json::json!({ "code": 502, "message": "网易云未返回有效登录凭证" }));
    }
    merge_cookies(session.cookies.clone());
    clear_session();
    Ok(json)
}

/// TS `getNeteaseQRKey`:WEAPI `/login/qrcode/unikey`(`{type:'1'}`,useCookies:false)。
/// 返回 unikey;失败/缺失返回 `None`。
pub async fn get_qr_key() -> Option<String> {
    let json = weapi_post_no_cookies("/login/qrcode/unikey", "{\"type\":\"1\"}")
        .await
        .ok()?;
    json.get("unikey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// TS `pollNeteaseQRJson`:WEAPI `/login/qrcode/client/login`(useCookies:false)。
/// 网络错误按 TS 返回 `{code:-1,message:'网络错误'}` 而不是冒泡。
pub async fn poll_qr_json(key: &str, extra_cookies: Option<&str>) -> Value {
    let body = format!("{{\"key\":{},\"type\":\"1\"}}", json_quote(key));
    match weapi_post_no_cookies("/login/qrcode/client/login", &body).await {
        Ok(json) => {
            let _ = extra_cookies; // useCookies=false;extra 仅用于风控验证窗口(见 commands 层 TODO)
            json
        }
        Err(_) => serde_json::json!({ "code": -1, "message": "网络错误" }),
    }
}

/// TS `qrStateFromJson`:802 已扫 / 803 成功 / 800 过期 / 801 等待 / 其他错误。
pub fn qr_state_from_json(json: &Value) -> (&'static str, String) {
    match code_of(json) {
        Some(802) => ("scanned", "已扫描,请在手机上确认".to_string()),
        Some(803) => ("ok", "登录成功".to_string()),
        Some(800) => ("expired", "二维码已过期".to_string()),
        Some(801) => ("waiting", "等待扫码...".to_string()),
        _ => {
            let message = json
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("状态: {}", code_of(json).unwrap_or(-1)));
            ("error", message)
        }
    }
}

// ============ Song 归一化(TS songFromNetease 492-510 + searchSongs 512-542) ============

/// TS `songFromNetease`:网易云 v3/搜索原始对象 → 应用统一 Song 形状。
/// fee=1 VIP / fee=4 数字专辑 / privilege.st<0 受限 → vipOnly。
pub fn song_from_netease(raw: &Value) -> Value {
    let fee = raw
        .get("fee")
        .and_then(Value::as_i64)
        .or_else(|| raw.pointer("/privilege/fee").and_then(Value::as_i64))
        .unwrap_or(0);
    let st = raw.pointer("/privilege/st").and_then(Value::as_i64);
    let blocked = matches!(st, Some(v) if v < 0);
    let ar = raw.get("ar").or_else(|| raw.get("artists"));
    let al = raw.get("al").or_else(|| raw.get("album"));
    let artist_names: Vec<String> = ar
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("name").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let id = raw.get("id").and_then(Value::as_i64).unwrap_or(0);
    let duration_ms = raw
        .get("dt")
        .or_else(|| raw.get("duration"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let duration_secs = ((duration_ms as f64) / 1000.0).round() as i64;
    let added_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    serde_json::json!({
        "id": format!("netease-{id}"),
        "title": raw.get("name").and_then(Value::as_str).unwrap_or("未知"),
        "artist": if artist_names.is_empty() { "未知".to_string() } else { artist_names.join(" / ") },
        "album": al.and_then(|a| a.get("name")).and_then(Value::as_str).unwrap_or(""),
        "coverUrl": al.and_then(|a| a.get("picUrl")).and_then(Value::as_str),
        "duration": duration_secs,
        "source": "NETEASE",
        "page": 1,
        "neteaseId": id,
        "addedAt": added_at,
        "vipOnly": fee == 1 || fee == 4 || blocked,
    })
}

/// TS `searchSongs(keyword, limit=30, offset)`:
/// search/get → songFromNetease 归一化 → 旧接口缺封面时用 song_detail 批量补齐。
/// 返回 `{songs, hasMore, total}`(TS searchSongs 返回形状)。
/// 把验证窗里采到的 cookie 串合并进全局 cookie 状态(风控验证的重试前调用)。
pub fn merge_verify_cookies(raw: &str) {
    if raw.trim().is_empty() {
        return;
    }
    with_cookies(|map| {
        for part in raw.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some((k, v)) = part.split_once('=') {
                let k = k.trim();
                if !k.is_empty() {
                    map.insert(k.to_string(), v.trim().to_string());
                }
            }
        }
    });
}

pub async fn search_songs(keyword: &str, limit: u32, offset: u32) -> HttpResult<Value> {
    let payload = search_payload(keyword, "1", limit, offset);
    let json = weapi_post("/search/get", &payload).await?;
    Ok(map_search_payload(&json).await)
}

/// `/search/get` 的 request body(键序与 TS 一致:`s,type,limit,offset`)。
pub fn search_payload(keyword: &str, kind: &str, limit: u32, offset: u32) -> String {
    format!(
        "{{\"s\":{},\"type\":\"{kind}\",\"limit\":\"{limit}\",\"offset\":\"{offset}\"}}",
        json_quote(keyword)
    )
}

/// `/search/get` 的原始响应(供 commands 层检测风控 -462 后弹验证窗重试)。
pub async fn search_get_raw(keyword: &str, kind: &str, limit: u32, offset: u32) -> HttpResult<Value> {
    weapi_post("/search/get", &search_payload(keyword, kind, limit, offset)).await
}

/// `/search/get` 原始响应 → `{songs,hasMore,total}`(含封面补齐)。
///
/// 风控(-462)时 `result` 为 null,这里自然得到空列表;调用方若需要区分风控,
/// 应先看 `search_get_raw` 的 code。
pub async fn map_search_payload(json: &Value) -> Value {
    let result = json.get("result").cloned().unwrap_or(Value::Null);
    let raw_songs = result.get("songs").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut songs: Vec<Value> = raw_songs.iter().map(song_from_netease).collect();
    // 旧版 search/get 不返回封面,用 song/detail 一次性补齐
    let need_cover = songs
        .iter()
        .any(|s| s.get("coverUrl").map(|c| c.is_null()).unwrap_or(true));
    if need_cover {
        let ids: Vec<u64> = songs
            .iter()
            .filter(|s| s.get("coverUrl").map(|c| c.is_null()).unwrap_or(true))
            .filter_map(|s| s.get("neteaseId").and_then(Value::as_u64))
            .collect();
        if !ids.is_empty() {
            if let Ok(details) = song_detail(&ids).await {
                use std::collections::HashMap;
                let mut cover_map: HashMap<u64, Option<String>> = HashMap::new();
                if let Some(list) = details.get("songs").and_then(Value::as_array) {
                    for d in list {
                        if let Some(id) = d.get("id").and_then(Value::as_u64) {
                            cover_map.insert(
                                id,
                                d.get("al")
                                    .or_else(|| d.get("album"))
                                    .and_then(|a| a.get("picUrl"))
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            );
                        }
                    }
                }
                for s in songs.iter_mut() {
                    let missing = s.get("coverUrl").map(|c| c.is_null()).unwrap_or(true);
                    if missing {
                        if let Some(id) = s.get("neteaseId").and_then(Value::as_u64) {
                            if let Some(Some(cover)) = cover_map.get(&id) {
                                s["coverUrl"] = Value::String(cover.clone());
                            }
                        }
                    }
                }
            }
        }
    }
    let has_more = result.get("more").and_then(Value::as_bool).unwrap_or(false);
    let total = result
        .get("songCount")
        .and_then(Value::as_i64)
        .unwrap_or(songs.len() as i64);
    serde_json::json!({
        "songs": songs,
        "hasMore": has_more,
        "total": total,
    })
}

/// TS `searchArtists`(netease.ts 697-705):歌手搜索,返回 `result.artists` 原始数组。
pub async fn search_artists(keyword: &str, limit: u32) -> HttpResult<Value> {
    let payload = format!(
        "{{\"s\":{},\"type\":\"100\",\"limit\":\"{limit}\",\"offset\":\"0\"}}",
        json_quote(keyword)
    );
    let json = weapi_post("/search/get", &payload).await?;
    Ok(json
        .pointer("/result/artists")
        .cloned()
        .unwrap_or(Value::Array(Vec::new())))
}

// ============ 官方搜索联想(TS searchSuggest 1023-1054) ============

/// TS `searchSuggest`:weapi search/suggest/keyword(limit 8)→ 热搜兜底。
/// 三段降级:1) suggest/keyword;2) 载荷带 csrf_token 变体;3) 热搜列表按包含关系过滤。
pub async fn search_suggest(keyword: &str) -> HttpResult<Value> {
    let kw = keyword.trim().to_string();
    let mut out: Vec<Value> = Vec::new();
    let mut push = |out: &mut Vec<Value>, v: &Value| {
        if let Some(s) = v.as_str() {
            let s = s.trim();
            if !s.is_empty() && !out.iter().any(|x| x.as_str() == Some(s)) {
                out.push(Value::String(s.to_string()));
            }
        }
    };
    // 解析 suggest 响应:orderMatch/usermatch/song/artists/albums/playlists/mvid 等段
    let parse = |out: &mut Vec<Value>, json: &Value| {
        if let Some(result) = json.get("result") {
            for key in ["orderMatch", "usermatch", "song", "artists", "albums", "playlists", "mvid"] {
                if let Some(list) = result.get(key).and_then(Value::as_array) {
                    for it in list {
                        // orderMatch 项是纯字符串,其余是对象
                        match it {
                            Value::String(_) => push(out, it),
                            _ => {
                                if let Some(name) = it.get("name").or_else(|| it.get("nickname")).and_then(Value::as_str) {
                                    push(out, &Value::String(name.to_string()));
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    let mut payload = format!(
        "{{\"keyword\":{},\"limit\":\"8\"}}",
        json_quote(&kw)
    );
    if cookies().get("__csrf").is_none() {
        // 预热会话(带默认指纹 cookie 的轻量请求)
        let _ = weapi_post("/search/get", "{\"s\":\" \",\"type\":\"1\",\"limit\":\"1\",\"offset\":\"0\"}").await;
    }
    let csrf = cookies().get("__csrf").cloned().unwrap_or_default();
    if !csrf.is_empty() {
        payload = format!(
            "{{\"keyword\":{},\"limit\":\"8\",\"csrf_token\":{}}}",
            json_quote(&kw),
            json_quote(&csrf)
        );
    }
    if let Ok(json) = weapi_post("/search/suggest/keyword", &payload).await {
        parse(&mut out, &json);
        if !out.is_empty() {
            return Ok(Value::Array(out.into_iter().take(8).collect()));
        }
    }
    // 变体:csrf 放载荷再试
    if let Ok(json) = weapi_post(
        "/search/suggest/keyword",
        &format!("{{\"keyword\":{},\"limit\":\"8\",\"csrf_token\":{}}}", json_quote(&kw), json_quote(&csrf)),
    )
    .await
    {
        parse(&mut out, &json);
        if !out.is_empty() {
            return Ok(Value::Array(out.into_iter().take(8).collect()));
        }
    }
    // 兜底:热搜列表按包含关系过滤
    if let Ok(hot) = weapi_post("/hotsearchlist/get", "{}").await {
        let mut words: Vec<String> = Vec::new();
        if let Some(list) = hot.pointer("/data").and_then(Value::as_array) {
            for it in list {
                if let Some(w) = it.get("searchWord").and_then(Value::as_str) {
                    words.push(w.to_string());
                }
            }
        }
        if words.is_empty() {
            if let Some(list) = hot.pointer("/result/hots").and_then(Value::as_array) {
                for it in list {
                    if let Some(w) = it.get("first").and_then(Value::as_str) {
                        words.push(w.to_string());
                    }
                }
            }
        }
        let kwl = kw.to_lowercase();
        for w in words {
            let wl = w.to_lowercase();
            if wl.contains(&kwl) || kwl.contains(&wl) {
                push(&mut out, &Value::String(w));
            }
        }
    }
    Ok(Value::Array(out.into_iter().take(8).collect()))
}

// ============ 歌曲评论(TS getMusicComments 901-932) ============

/// TS `getMusicComments`:公开接口 `api/v1/resource/comments/R_SO_4_{id}`(明文 GET)。
/// comments 恒为时间倒序(sortType 被服务端忽略);热度取响应内置 hotComments(仅首页)。
pub async fn get_music_comments(song_id: u64, offset: u32, limit: u32, order: &str) -> HttpResult<Value> {
    let url = format!(
        "https://music.163.com/api/v1/resource/comments/R_SO_4_{song_id}?limit={limit}&offset={offset}"
    );
    let json = plain_get(&url).await?;
    let map = |c: &Value| {
        serde_json::json!({
            "id": c.get("commentId").cloned().unwrap_or(Value::Null),
            "user": c.pointer("/user/nickname").and_then(Value::as_str).unwrap_or("未知"),
            "avatar": c.pointer("/user/avatarUrl").and_then(Value::as_str).unwrap_or(""),
            "content": c.get("content").and_then(Value::as_str).unwrap_or(""),
            "time": c.get("time").and_then(Value::as_i64).unwrap_or(0),
            "likedCount": c.get("likedCount").and_then(Value::as_i64).unwrap_or(0),
        })
    };
    if order == "hot" {
        if offset > 0 {
            return Ok(serde_json::json!({ "total": 0, "comments": [], "hasMore": false }));
        }
        let hot: Vec<Value> = json
            .get("hotComments")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(&map).collect())
            .unwrap_or_default();
        return Ok(serde_json::json!({ "total": hot.len(), "comments": hot, "hasMore": false }));
    }
    let comments: Vec<Value> = json
        .get("comments")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(&map).collect())
        .unwrap_or_default();
    let has_more = json.get("more").and_then(Value::as_bool).unwrap_or(false);
    let total = json.get("total").and_then(Value::as_i64).unwrap_or(0);
    Ok(serde_json::json!({ "total": total, "comments": comments, "hasMore": has_more }))
}

/// 探测当前环境是否处于网易云风控(-462 要求验证)。
/// 用于把依赖外部可用性的真机测试改为可跳过,避免把外部风控误报为代码缺陷。
pub async fn is_risk_control_active() -> bool {
    match get_song_url(347230, 2).await {
        Ok(v) => v.get("code").and_then(Value::as_i64) == Some(-462),
        Err(_) => false,
    }
}

// ============ 播放记录(读 / 写;TS netease.ts 933-1001) ============

/// 上传播放记录(打卡):WEAPI `/api/feedback/weblog`(TS `scrobble`)。
/// 网易云打卡的 WEAPI body(TS `scrobble` 里的 `logs: JSON.stringify([...])`)。
///
/// 手工拼字符串:键序必须与 TS `JSON.stringify`(插入序)逐字节一致,
/// 而 `serde_json::Map` 默认按字母序重排。
fn scrobble_payload(song_id: i64, time_played: i64) -> String {
    format!(
        concat!(
            "{{\"logs\":\"[{{\\\"action\\\":\\\"play\\\",\\\"json\\\":{{",
            "\\\"download\\\":0,\\\"end\\\":\\\"play\\\",\\\"id\\\":{song},",
            "\\\"sourceId\\\":\\\"\\\",\\\"sourceLoad\\\":\\\"\\\",\\\"time\\\":{time},",
            "\\\"type\\\":\\\"song\\\",\\\"wifi\\\":0,\\\"source\\\":\\\"list\\\"",
            "}}}}]\"}}"
        ),
        song = song_id,
        time = time_played,
    )
}

/// body 结构与网易云网页端一致。返回 `{ ok, code?, error? }`。
pub async fn scrobble(song_id: i64, time_played: i64) -> Value {
    if !has_login() {
        return serde_json::json!({ "ok": false, "error": "未登录网易云" });
    }
    if song_id <= 0 {
        return serde_json::json!({ "ok": false, "error": "缺少网易云歌曲 id" });
    }
    let payload = scrobble_payload(song_id, time_played);
    match weapi_post("/api/feedback/weblog", &payload).await {
        Ok(json) => {
            if code_of(&json) == Some(200) {
                serde_json::json!({ "ok": true, "code": 200 })
            } else {
                let code = code_of(&json);
                let error = json
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("code {}", code.unwrap_or(-1)));
                let mut out = serde_json::json!({ "ok": false, "error": error });
                if let Some(c) = code {
                    out["code"] = serde_json::json!(c);
                }
                out
            }
        }
        Err(e) => serde_json::json!({ "ok": false, "error": e.0 }),
    }
}

/// 云端播放记录(听歌排行):先取最近一周(type=0),为空再取累计(type=1)
/// (TS `getPlayRecord`)。需登录(拿 uid);条目走 `song_from_netease` 映射。
pub async fn get_play_record() -> Value {
    if !has_login() {
        return serde_json::json!({ "songs": [], "notLoggedIn": true });
    }
    // TS `getNeteaseAccount()`:WEAPI `/w/nuser/account/get` 取 profile.userId。
    // 这里内联,避免 netease 模块对 importer 的反向依赖(独立测试挂载时无 importer)。
    let account = match weapi_post("/w/nuser/account/get", "{}").await {
        Ok(json) if json.get("code").and_then(Value::as_i64) == Some(200) => {
            json.get("profile").cloned()
        }
        _ => None,
    };
    let Some(account) = account else {
        return serde_json::json!({ "songs": [], "notLoggedIn": true });
    };
    let uid = match account.get("userId") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    if uid.is_empty() {
        return serde_json::json!({ "songs": [], "notLoggedIn": true });
    }
    // TS:`fetchType = (type) => callWeApi('/api/play/record', { uid, type, limit: '50' })`
    async fn fetch_record(uid: &str, type_: &str) -> HttpResult<Value> {
        let payload = format!(
            "{{\"uid\":{},\"type\":{},\"limit\":\"50\"}}",
            json_quote(uid),
            json_quote(type_)
        );
        weapi_post("/api/play/record", &payload).await
    }
    let json = match fetch_record(&uid, "0").await {
        Ok(v) => v,
        Err(e) => {
            return serde_json::json!({ "songs": [], "notLoggedIn": false, "error": e.0 });
        }
    };
    let mut list = json
        .get("weekData")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if list.is_empty() {
        match fetch_record(&uid, "1").await {
            Ok(v) => {
                list = v
                    .get("allData")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
            }
            Err(e) => {
                return serde_json::json!({ "songs": [], "notLoggedIn": false, "error": e.0 });
            }
        }
    }
    let songs: Vec<Value> = list
        .iter()
        .map(|it| {
            let raw = it.get("song").unwrap_or(it);
            song_from_netease(raw)
        })
        .filter(|s| {
            s.get("neteaseId")
                .and_then(Value::as_i64)
                .map(|id| id > 0)
                .unwrap_or(false)
        })
        .collect();
    serde_json::json!({ "songs": songs, "notLoggedIn": false })
}

// ============ 歌单 / 歌手搜索(TS netease.ts 544-556 / 788-800 / ipc.ts 453-474) ============

/// JS `Number(v)` 语义(本文件此前只用到整数字段,这里为搜索归一化补一个)。
/// null → 0,空白串 → 0,布尔 → 0/1,解析失败 → NaN。
fn number_of(v: &Value) -> f64 {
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

/// TS `searchPlaylists(keyword, limit=30, offset=0)`(netease.ts 544-556):
/// WEAPI `/search/get`,type=1000,返回 `result.playlists` 原始数组。
pub async fn search_playlists(keyword: &str, limit: u32, offset: u32) -> HttpResult<Value> {
    let payload = format!(
        "{{\"s\":{},\"type\":\"1000\",\"limit\":\"{limit}\",\"offset\":\"{offset}\"}}",
        json_quote(keyword)
    );
    let json = weapi_post("/search/get", &payload).await?;
    Ok(json
        .pointer("/result/playlists")
        .cloned()
        .unwrap_or(Value::Array(Vec::new())))
}

/// TS `searchPlaylistBrief(keyword, limit=20)`(netease.ts 788-800):
/// 歌单搜索结果 → `NeteasePlaylistBrief[]`。TS 里 undefined 字段在 IPC 序列化
/// 时被丢弃,这里同样「有值才带字段」;`count` 恒为数字(缺省 0),`creator`
/// 恒为字符串(缺省 '')。
pub async fn search_playlist_brief(keyword: &str, limit: u32) -> HttpResult<Value> {
    let list = search_playlists(keyword, limit, 0).await?;
    let empty: Vec<Value> = Vec::new();
    let items = list.as_array().unwrap_or(&empty);
    Ok(Value::Array(items.iter().map(playlist_brief_from_item).collect()))
}

/// `Number(v) || undefined` 的直译:`0`/`NaN` → `None`,其余保留(负值也保留,
/// 与 JS `||` 一致)。整数优先输出整数字面量,避免 `123.0` 这类 JS 不会出现的形态。
fn truthy_number(v: Option<&Value>) -> Option<Value> {
    let n = v.map(number_of).unwrap_or(0.0);
    if n.is_nan() || n == 0.0 {
        return None;
    }
    Some(if n.fract() == 0.0 && n.abs() < 9.0e15 {
        serde_json::json!(n as i64)
    } else {
        serde_json::json!(n)
    })
}

/// 单条网易云歌单搜索结果 → `NeteasePlaylistBrief`(纯函数,便于对拍)。
pub fn playlist_brief_from_item(p: &Value) -> Value {
    // TS:count = p.trackCount ?? 0(TS 未做 Number 转换;实测为数字,
    // 这里仍按 Number() 归一,避免上游偶发字符串数字时 UI 拼出 "undefined")
    let count = p.get("trackCount").map(number_of).unwrap_or(0.0);
    let mut brief = serde_json::json!({
        "id": p.get("id").cloned().unwrap_or(Value::Null),
        "name": p.get("name").cloned().unwrap_or(Value::String(String::new())),
        "count": if count.is_nan() { 0 } else { count as i64 },
        "creator": p
            .get("creator")
            .and_then(|c| c.get("nickname"))
            .and_then(Value::as_str)
            .unwrap_or(""),
    });
    // TS:coverUrl = p.coverImgUrl(undefined → 丢弃)
    if let Some(cover) = p.get("coverImgUrl").filter(|v| !v.is_null()) {
        brief["coverUrl"] = cover.clone();
    }
    // TS:playCount = Number(p.playCount ?? 0) || undefined
    if let Some(play) = truthy_number(p.get("playCount")) {
        brief["playCount"] = play;
    }
    // TS:favCount = Number(p.bookCount ?? p.subscribedCount ?? 0) || undefined
    if let Some(fav) = truthy_number(p.get("bookCount").or_else(|| p.get("subscribedCount"))) {
        brief["favCount"] = fav;
    }
    brief
}

/// TS ipc.ts `api:neteaseSearchArtists`(453-474):`searchArtists` 的原始数组
/// 映射为 `NeteaseArtistBrief[]`。
/// - `avatar` = `img1v1Url ?? picUrl ?? ''`(注意是空串,不是丢弃)
/// - `musicCount` = `musicSize`(undefined → 丢弃)
pub async fn search_artist_briefs(keyword: &str, limit: u32) -> HttpResult<Value> {
    let list = search_artists(keyword, limit).await?;
    let empty: Vec<Value> = Vec::new();
    let items = list.as_array().unwrap_or(&empty);
    Ok(Value::Array(items.iter().map(artist_brief_from_item).collect()))
}

/// 单条网易云歌手搜索结果 → `NeteaseArtistBrief`(纯函数,便于对拍)。
pub fn artist_brief_from_item(a: &Value) -> Value {
    let avatar = a
        .get("img1v1Url")
        .filter(|v| !v.is_null())
        .or_else(|| a.get("picUrl").filter(|v| !v.is_null()))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut brief = serde_json::json!({
        "id": a.get("id").cloned().unwrap_or(Value::Null),
        "name": a.get("name").cloned().unwrap_or(Value::String(String::new())),
        "avatar": avatar,
    });
    if let Some(mc) = a.get("musicSize").filter(|v| !v.is_null()) {
        brief["musicCount"] = mc.clone();
    }
    brief
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    #[test]
    fn scrobble_payload_keeps_ts_key_order() {
        let body = scrobble_payload(347230, 30);
        assert_eq!(
            body,
            "{\"logs\":\"[{\\\"action\\\":\\\"play\\\",\\\"json\\\":{"
                .to_string()
                + "\\\"download\\\":0,\\\"end\\\":\\\"play\\\",\\\"id\\\":347230,"
                + "\\\"sourceId\\\":\\\"\\\",\\\"sourceLoad\\\":\\\"\\\",\\\"time\\\":30,"
                + "\\\"type\\\":\\\"song\\\",\\\"wifi\\\":0,\\\"source\\\":\\\"list\\\""
                + "}}]\"}"
        );

        // 外层是 JSON,logs 是「被字符串化的数组」——两层都要能解析
        let outer: Value = serde_json::from_str(&body).unwrap();
        let logs = outer.get("logs").and_then(Value::as_str).unwrap();
        let inner: Value = serde_json::from_str(logs).unwrap();
        assert_eq!(inner[0]["action"], "play");
        assert_eq!(inner[0]["json"]["id"], 347230);
        assert_eq!(inner[0]["json"]["time"], 30);
        assert_eq!(inner[0]["json"]["type"], "song");
        // 键序断言只能看原始字节:serde_json 解析成 Value 后会按字母序重排。
        let src = body.as_str();
        let order = [
            "download", "end", "id", "sourceId", "sourceLoad", "time", "type", "wifi", "source",
        ];
        let mut cursor = 0;
        for key in order {
            let needle = format!("\\\"{key}\\\"");
            let at = src[cursor..]
                .find(&needle)
                .unwrap_or_else(|| panic!("{key} 缺失或顺序错误: {src}"));
            cursor += at + needle.len();
        }
    }
}

#[cfg(test)]
mod personalized_tests {
    use super::*;

    #[test]
    fn maps_personalized_to_brief_shape() {
        // 接口原始形态:playCount / picUrl / creator.nickname
        let raw = serde_json::json!([
            {
                "id": 3778678,
                "name": "云音乐热歌榜",
                "picUrl": "https://p1.music.126.net/x.jpg",
                "playCount": 12345678.0,
                "creator": { "nickname": "云音乐官方" }
            },
            { "id": 2, "name": "无封面歌单", "playCount": 0.0 }
        ]);
        let list = raw.as_array().unwrap();
        let mapped = map_personalized(list);
        let arr = mapped.as_array().expect("必须是数组,渲染层按 length 遍历");
        assert_eq!(arr.len(), 2);

        // 字段名必须是渲染层用的那套
        assert_eq!(arr[0]["count"], serde_json::json!(12345678));
        assert_eq!(arr[0]["coverUrl"], serde_json::json!("https://p1.music.126.net/x.jpg"));
        assert_eq!(arr[0]["creator"], serde_json::json!("云音乐官方"));
        assert_eq!(arr[0]["name"], serde_json::json!("云音乐热歌榜"));

        // 缺字段时不 panic,给默认值(否则 UI 显示 undefined)
        assert_eq!(arr[1]["count"], serde_json::json!(0));
        assert_eq!(arr[1]["coverUrl"], serde_json::json!(""));
        assert_eq!(arr[1]["creator"], serde_json::json!(""));
    }
}
