//! QQ 音乐匿名搜索(P3 切片:移植自 Electron 端 `src/main/api/qqmusic.ts` 的
//! `searchQqSongs`(TS 124-144)/ `searchQqPlaylists`(TS 173-211)/
//! `searchQqArtists`(TS 214-246)/ `getQqArtistSongs`(TS 249-266)。
//! 消费形态:`src/main/ipc.ts` 的 `api:qqSearch`(TS 538,pageSize 30)/
//! `api:qqSearchPlaylists`(TS 545,20)/ `api:qqSearchArtists`(TS 552,20)/
//! `api:qqArtistSongs`(TS 559,page 1 pageSize 50)。
//!
//! - 接口:musicu.fcg `DoSearchForQQMusicDesktop`(search_type 7=歌曲 3=歌单 1=歌手)
//! - 歌手歌曲:musicu.fcg `music.web_singer_info_svr get_singer_detail_info`(sort=5 热度)
//! - 返回值即 TS 函数的返回(`Song[]` / `SourcePlaylistBrief[]` /
//!   `SourceArtistBrief[]`),归一化(qqSongFromItem 等)在本文件内完成,
//!   渲染层拿到的字段形状与 TS 完全一致(serde_json::Value 数组)。
//!
//! 已知行为(与 TS 同款):QQ 匿名搜索偶发 `req.code 2001` 空结果,
//! 歌单/歌手段做了 `searchSectionWithRetry`(空结果短延迟重试 3 次);
//! 歌曲/歌手歌曲 TS 原样无重试,由调用方(渲染层)自行重试。
//!
//! 匿名请求:TS 侧 `qqCookie` 为空时同理,不带 Cookie。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, COOKIE, REFERER, USER_AGENT};
use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult};

// ============ 基础:postMusicu(TS 55-70) ============

/// 匿名 comm 指纹(TS 四个搜索函数都是 `{ ct: '19', cv: '1859', uin: '0', format: 'json' }`)。
fn comm() -> Value {
    json!({ "ct": "19", "cv": "1859", "uin": "0", "format": "json" })
}

/// musicu.fcg POST(无登录态 → 不带 Cookie,与 TS qqCookie 为空一致)。
async fn post_musicu(req: Value) -> HttpResult<Value> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let body = json!({ "comm": comm(), "req": req });
    let body_bytes =
        serde_json::to_vec(&body).map_err(|e| HttpError(format!("serialize error: {e}")))?;
    http::http_post_json("https://u.y.qq.com/cgi-bin/musicu.fcg", body_bytes, &headers).await
}

/// 当前毫秒时间戳(TS `Date.now()`,Song.addedAt)。
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ============ JS 语义小助手(与 TS 各文件一样内联在本文件) ============

/// JS `String(v)`:null/缺失 → "",字符串原样,数字按 JS 规则,布尔 → true/false。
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
        // 数组/对象:正常字段不会出现,兜底给 JSON 文本
        _ => v.to_string(),
    }
}

/// JS `Number(v)`:字符串 parse(空白串 → 0),null → 0,布尔 → 0/1,失败 → NaN。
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

/// 取字段,保持 JS `??` 语义:缺失或 null 视为 nullish。
fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| !x.is_null())
}

/// `String(it?.key ?? '')` 的直译。
fn str_field(v: &Value, key: &str) -> String {
    v.get(key).map(js_string).unwrap_or_default()
}

/// HTML 实体解码(TS decodeEntities,qqmusic.ts 72-80;顺序一致:&amp; 最先)。
fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

// ============ 歌曲归一化(TS qqSongFromItem,qqmusic.ts 93-121) ============

/// QQ 是否付费/无试听(TS qqUnplayable,qqmusic.ts 86-90):
/// pay.play === 1 需要会员;time_free > 0 表示前 N 秒可试听(可播)。
fn qq_unplayable(pay: Option<&Value>) -> bool {
    let Some(pay) = pay else { return false };
    // TS:pay.pay_play === 1(严格等号,字符串 "1" 不算)
    let pay_play_is_1 = get(pay, "pay_play")
        .and_then(Value::as_f64)
        .map(|f| f == 1.0)
        .unwrap_or(false);
    // TS:Number(pay.time_free) > 0(NaN 不大于 0)
    let time_free_gt_0 = get(pay, "time_free")
        .map(js_number)
        .map(|f| f > 0.0)
        .unwrap_or(false);
    pay_play_is_1 && !time_free_gt_0
}

/// 搜索命中项(歌曲)→ Song:搜索结果与歌手歌曲列表结构一致,共用一份映射。
/// 缺 mid 或歌名的条目返回 None(TS 返回 null 后被 filter 掉)。
pub fn qq_song_from_item(it: &Value) -> Option<Value> {
    let mid = str_field(it, "mid");
    // TS:String(it.name ?? it.title ?? '').trim()(先 trim 再解码)
    let name_raw = get(it, "name")
        .or_else(|| get(it, "title"))
        .map(js_string)
        .unwrap_or_default();
    let name = decode_entities(name_raw.trim());
    if mid.is_empty() || name.is_empty() {
        return None;
    }
    // 歌手名列表(TS:singer 数组的 name 逐个解码 → filter(Boolean) → join(' / ') || '未知')
    let mut singer_names: Vec<String> = Vec::new();
    if let Some(singer) = it.get("singer").and_then(Value::as_array) {
        for s in singer {
            let n = decode_entities(&str_field(s, "name"));
            if !n.is_empty() {
                singer_names.push(n);
            }
        }
    }
    let artist = if singer_names.is_empty() {
        "未知".to_string()
    } else {
        singer_names.join(" / ")
    };
    let album_mid = it.get("album").map(|a| str_field(a, "mid")).unwrap_or_default();
    let album_name = it
        .get("album")
        .map(|a| decode_entities(&str_field(a, "name")))
        .unwrap_or_default();
    // interval 为秒;部分返回 int64 包装 {value}(TS:it.interval?.value ?? it.interval ?? 0)
    let iv = get(it, "interval")
        .and_then(|iv| get(iv, "value"))
        .map(js_number)
        .or_else(|| get(it, "interval").map(js_number))
        .unwrap_or(0.0);
    let duration = if iv.is_nan() { 0.0 } else { iv.round().max(0.0) } as i64;
    // TS:id = `qq-${it.id ?? mid}`(id 为数字时同样拼进字符串)
    let song_id = get(it, "id")
        .map(js_string)
        .unwrap_or_else(|| mid.clone());
    // TS:qqId = Number(it.id) || undefined(0/NaN 不带该字段)
    let qq_id = get(it, "id")
        .map(js_number)
        .filter(|f| !f.is_nan() && *f != 0.0)
        .map(|f| f as i64);
    let cover_url = if album_mid.is_empty() {
        Value::Null
    } else {
        Value::String(format!(
            "https://y.qq.com/music/photo_new/T002R500x500M000{album_mid}.jpg"
        ))
    };
    let mut song = json!({
        "id": format!("qq-{song_id}"),
        "title": name,
        "artist": artist,
        "album": album_name,
        "coverUrl": cover_url,
        "duration": duration,
        "source": "QQMUSIC",
        "page": 1,
        "addedAt": now_ms(),
        "qqMid": mid,
    });
    if let Some(qid) = qq_id {
        song["qqId"] = json!(qid);
    }
    song["vipOnly"] = json!(qq_unplayable(get(it, "pay")));
    Some(song)
}

// ============ 搜索(TS searchQqSongs / searchSectionWithRetry) ============

/// TS searchSectionWithRetry 的分段重试上限(3 次)。
const SECTION_ATTEMPTS: usize = 3;

/// DoSearchForQQMusicDesktop 单页拉取:返回指定路径下的原始条目列表
/// (路径即 TS pick 闭包:`/req/data/body/song/list` 等)。
async fn musicu_search_list(
    keyword: &str,
    page: u32,
    page_size: u32,
    search_type: i64,
    list_path: &str,
) -> HttpResult<Vec<Value>> {
    let param = json!({
        "num_per_page": page_size.to_string(),
        "page_num": page.max(1).to_string(),
        "query": keyword,
        "search_type": search_type,
    });
    let json = post_musicu(json!({
        "method": "DoSearchForQQMusicDesktop",
        "module": "music.search.SearchCgiService",
        "param": param,
    }))
    .await?;
    let empty = Vec::new();
    Ok(json
        .pointer(list_path)
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .clone())
}

/// 分段搜索的"空结果短延迟重试"(TS searchSectionWithRetry,qqmusic.ts 150-170):
/// 空结果/报错各重试最多 3 次,间隔 350ms × (第几次);仍为空如实返回空,
/// 持续报错抛最后一个错误。
async fn search_section(
    keyword: &str,
    page: u32,
    page_size: u32,
    search_type: i64,
    list_path: &str,
    map: fn(&Value) -> Option<Value>,
) -> HttpResult<Value> {
    let mut last_error: Option<HttpError> = None;
    for attempt in 0..SECTION_ATTEMPTS {
        match musicu_search_list(keyword, page, page_size, search_type, list_path).await {
            Ok(list) => {
                let mapped: Vec<Value> = list.iter().filter_map(map).collect();
                if !mapped.is_empty() {
                    return Ok(Value::Array(mapped));
                }
                last_error = None;
            }
            Err(e) => last_error = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(350 * (attempt as u64 + 1))).await;
    }
    match last_error {
        Some(e) => Err(e),
        None => Ok(Value::Array(Vec::new())),
    }
}

/// 匿名搜索歌曲(每页 30 条上限;search_type 7 = 只搜歌曲 —— 见 TS 133-137
/// 注释:历史上 0 也表示歌曲,但 QQ 对 0 会稳定返回空列表 code 2001,不要改回 0)。
/// 返回 `Song[]` 形状(serde_json 数组)。
pub async fn qq_search(keyword: &str, page: u32) -> HttpResult<Value> {
    // TS:pageSize 30(ipc.ts api:qqSearch),num_per_page = String(min(60, max(1, 30)))
    let page_size = 30u32.min(60).max(1);
    let list = musicu_search_list(keyword, page, page_size, 7, "/req/data/body/song/list").await?;
    Ok(Value::Array(
        list.iter().filter_map(qq_song_from_item).collect(),
    ))
}

/// 歌单搜索(QQ 音乐分享/歌单广场,songlist 段;search_type 3,每页 20 条)。
/// 返回 `SourcePlaylistBrief[]` 形状。
pub async fn qq_search_playlists(keyword: &str, page: u32) -> HttpResult<Value> {
    let page_size = 20u32.min(50).max(1);
    search_section(keyword, page, page_size, 3, "/req/data/body/songlist/list", qq_playlist_from_item)
        .await
}

/// 歌手搜索(singer 段:mid 用于后续拉热门歌曲;search_type 1,每页 20 条)。
/// 返回 `SourceArtistBrief[]` 形状。
pub async fn qq_search_artists(keyword: &str, page: u32) -> HttpResult<Value> {
    let page_size = 20u32.min(50).max(1);
    search_section(keyword, page, page_size, 1, "/req/data/body/singer/list", qq_artist_from_item)
        .await
}

// ============ 分段归一化(TS 194-209 / 235-244) ============

/// 歌单段条目 → SourcePlaylistBrief(缺 dissid 的条目丢弃)。
pub fn qq_playlist_from_item(it: &Value) -> Option<Value> {
    let id = str_field(it, "dissid");
    if id.is_empty() {
        return None;
    }
    // TS:Number(it?.listennum ?? 0) / Number(it?.favnum ?? 0)
    let play = get(it, "listennum").map(js_number).unwrap_or(0.0);
    let fav = get(it, "favnum").map(js_number).unwrap_or(0.0);
    // TS:String(it?.dissname ?? '').trim() 解码后为空 → `QQ音乐歌单 {id}`
    let name = decode_entities(str_field(it, "dissname").trim());
    let name = if name.is_empty() {
        format!("QQ音乐歌单 {id}")
    } else {
        name
    };
    // TS:Number(it?.song_count ?? it?.songnum ?? 0)
    let count = get(it, "song_count")
        .or_else(|| get(it, "songnum"))
        .map(js_number)
        .unwrap_or(0.0);
    // TS:String(it?.creator?.name ?? it?.nick ?? '')
    let creator = get(it, "creator")
        .and_then(|c| get(c, "name"))
        .or_else(|| get(it, "nick"))
        .map(js_string)
        .map(|s| decode_entities(&s))
        .unwrap_or_default();
    let mut brief = json!({
        "id": id,
        "name": name,
        "count": if count.is_nan() { 0 } else { count as i64 },
        "creator": creator,
    });
    // TS:String(it?.imgurl ?? '') || undefined(空串不带字段)
    let cover = str_field(it, "imgurl");
    if !cover.is_empty() {
        brief["coverUrl"] = json!(cover);
    }
    if !play.is_nan() && play > 0.0 {
        brief["playCount"] = json!(play as i64);
    }
    // 匿名接口不返回收藏数(favnum 恒为 0),有则展示
    if !fav.is_nan() && fav > 0.0 {
        brief["favCount"] = json!(fav as i64);
    }
    Some(brief)
}

/// 歌手段条目 → SourceArtistBrief(缺 singerMID 的条目丢弃)。
pub fn qq_artist_from_item(it: &Value) -> Option<Value> {
    let id = str_field(it, "singerMID");
    if id.is_empty() {
        return None;
    }
    let name = decode_entities(str_field(it, "singerName").trim());
    let name = if name.is_empty() {
        format!("歌手 {id}")
    } else {
        name
    };
    let mut brief = json!({ "id": id, "name": name });
    let avatar = str_field(it, "singerPic");
    if !avatar.is_empty() {
        brief["avatar"] = json!(avatar);
    }
    // TS:Number(it?.songNum ?? 0) || undefined
    let music_count = get(it, "songNum").map(js_number).unwrap_or(0.0);
    if !music_count.is_nan() && music_count > 0.0 {
        brief["musicCount"] = json!(music_count as i64);
    }
    Some(brief)
}

// ============ 歌手热门歌曲(TS getQqArtistSongs,qqmusic.ts 249-266) ============

/// 歌手热门歌曲(music.web_singer_info_svr get_singer_detail_info,sort=5 按热度)。
/// TS 侧 ipc.ts 固定 pageSize 50:num = min(100, max(1, 50)),begin = (page-1)*num。
/// 返回 `Song[]` 形状。
pub async fn qq_artist_songs(artist_mid: &str, page: u32) -> HttpResult<Value> {
    let num = 50u32.min(100).max(1);
    let begin = (page.max(1) - 1) * num;
    let json = post_musicu(json!({
        "module": "music.web_singer_info_svr",
        "method": "get_singer_detail_info",
        "param": {
            "sort": 5,
            "singermid": artist_mid,
            "num": num.to_string(),
            "begin": begin.to_string(),
        },
    }))
    .await?;
    let empty = Vec::new();
    let list = json
        .pointer("/req/data/songlist")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    Ok(Value::Array(
        list.iter().filter_map(qq_song_from_item).collect(),
    ))
}

// ============ 播放记录(读 / 写;TS qqmusic.ts 930-1049) ============

/// 登录 cookie 提供者(默认空;由 lib.rs 启动时注入 `store` 读取实现)。
///
/// 用注入而非直接 `crate::store`:本模块会被独立测试挂载(不链接 store)。
static QQ_COOKIE_PROVIDER: std::sync::OnceLock<fn() -> String> = std::sync::OnceLock::new();

/// 安装登录 cookie 提供者(与 bilibili 的 subtitle hook 同款接线方式)。
pub fn set_cookie_provider(f: fn() -> String) {
    let _ = QQ_COOKIE_PROVIDER.set(f);
}

/// 登录 cookie(TS `qqCookie`;持久化在 library.qqAuth.cookie)。
fn login_cookie() -> String {
    QQ_COOKIE_PROVIDER
        .get()
        .map(|f| f())
        .unwrap_or_default()
}

/// TS `getQqUin`:uin → wx_uin → wxuin,去掉 'o' 前缀;无登录态 '0'。
fn login_uin(cookie: &str) -> String {
    for name in ["uin", "wx_uin", "wxuin"] {
        if let Some(raw) = cookie_value(cookie, name) {
            let raw = raw.strip_prefix('o').unwrap_or(&raw);
            if !raw.is_empty() {
                return raw.to_string();
            }
        }
    }
    "0".to_string()
}

/// `(?:^|;\s*)name=(o?\d+)` 的宽松版:取 cookie 里指定名字的非空值。
fn cookie_value(cookie: &str, name: &str) -> Option<String> {
    for part in cookie.split(';') {
        let t = part.trim();
        let Some(tail) = t.strip_prefix(name) else {
            continue;
        };
        let Some(v) = tail.strip_prefix('=') else {
            continue;
        };
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

/// 带登录态的 musicu.fcg POST(TS `postMusicu`:有 cookie 才附加 Cookie 头)。
async fn post_musicu_login(req: Value, comm: Value) -> HttpResult<Value> {
    let cookie = login_cookie();
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if !cookie.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            headers.insert(COOKIE, v);
        }
    }
    let body = json!({ "comm": comm, "req": req });
    let body_bytes =
        serde_json::to_vec(&body).map_err(|e| HttpError(format!("serialize error: {e}")))?;
    http::http_post_json("https://u.y.qq.com/cgi-bin/musicu.fcg", body_bytes, &headers).await
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 上报「最近播放」(TS `reportRecently`,ReportPlayRecentlyInfo;无需签名通道)。
/// 歌曲实际播放 ≥30s 后由播放器调用。返回 `{ ok, code?, error? }`。
pub async fn report_recently(song_id: i64) -> Value {
    let cookie = login_cookie();
    let uin = login_uin(&cookie);
    if uin == "0" {
        return json!({ "ok": false, "error": "未登录QQ音乐" });
    }
    if song_id <= 0 {
        return json!({ "ok": false, "error": "缺少QQ音乐歌曲 id" });
    }
    let body = json!({
        "comm": { "ct": "19", "cv": "1859", "uin": uin, "format": "json" },
        "music.musicasset.PlayRecentlyWrite.ReportPlayRecentlyInfo": {
            "module": "music.musicasset.PlayRecentlyWrite",
            "method": "ReportPlayRecentlyInfo",
            "param": {
                "data": [
                    {
                        "id": song_id.to_string(),
                        "type": 2,
                        "lastTime": now_secs(),
                        "listenCnt": 1,
                        "auxillaryID": "0",
                        "auxillaryDict": { "vip": "1" }
                    }
                ]
            }
        }
    });
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        headers.insert(COOKIE, v);
    }
    let body_bytes = match serde_json::to_vec(&body) {
        Ok(b) => b,
        Err(e) => return json!({ "ok": false, "error": format!("serialize error: {e}") }),
    };
    match http::http_post_json(
        "https://u.y.qq.com/cgi-bin/musicu.fcg?cgiKey=ReportPlayRecentlyInfo",
        body_bytes,
        &headers,
    )
    .await
    {
        Ok(resp) => {
            let code = resp.get("code").and_then(Value::as_i64).or_else(|| {
                resp.pointer("/music.musicasset.PlayRecentlyWrite.ReportPlayRecentlyInfo/code")
                    .and_then(Value::as_i64)
            });
            match code {
                Some(0) => json!({ "ok": true, "code": 0 }),
                Some(c) => json!({ "ok": false, "code": c, "error": format!("code {c}") }),
                None => json!({ "ok": false, "error": "code null" }),
            }
        }
        Err(e) => json!({ "ok": false, "error": e.0 }),
    }
}

/// vecPlayRecord 条目 → Song(TS `qqSongFromRecord`;字段随端版本有差异,宽松映射)。
fn song_from_record(it: &Value) -> Option<Value> {
    let song = it.get("song_info").or_else(|| it.get("song")).unwrap_or(it);
    let numeric_id = get(song, "id")
        .or_else(|| get(it, "id"))
        .map(js_number)
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0) as i64;
    let mid = str_field(song, "mid");
    let mid = if mid.is_empty() { str_field(it, "mid") } else { mid };
    if numeric_id <= 0 && mid.is_empty() {
        return None;
    }
    let iv = song
        .get("interval")
        .and_then(|v| v.get("value"))
        .map(js_number)
        .or_else(|| song.get("interval").map(js_number))
        .or_else(|| it.get("interval").map(js_number))
        .unwrap_or(0.0);
    let singers: Vec<String> = song
        .get("singer")
        .and_then(Value::as_array)
        .or_else(|| it.get("singer").and_then(Value::as_array))
        .map(|a| {
            a.iter()
                .map(|s| decode_entities(&str_field(s, "name")))
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let artist = if singers.is_empty() {
        "未知".to_string()
    } else {
        singers.join(" / ")
    };
    let title = {
        let raw = get(song, "name")
            .or_else(|| get(song, "songname"))
            .or_else(|| get(it, "songname"))
            .map(js_string)
            .unwrap_or_default();
        let t = decode_entities(raw.trim());
        if t.is_empty() { "未知".to_string() } else { t }
    };
    let album = {
        let from_song = song
            .get("album")
            .map(|a| decode_entities(&str_field(a, "name")))
            .unwrap_or_default();
        if from_song.is_empty() {
            decode_entities(&str_field(it, "albumname"))
        } else {
            from_song
        }
    };
    let album_mid = song
        .get("album")
        .map(|a| str_field(a, "mid"))
        .unwrap_or_default();
    let cover = if !album_mid.is_empty() {
        Some(format!(
            "https://y.gtimg.cn/music/photo_new/T002R300x300M000{album_mid}.jpg"
        ))
    } else {
        let m = str_field(it, "albummid");
        if m.is_empty() {
            None
        } else {
            Some(format!(
                "https://y.gtimg.cn/music/photo_new/T002R300x300M000{m}.jpg"
            ))
        }
    };
    let mut song_obj = json!({
        "id": if numeric_id > 0 { format!("qq-{numeric_id}") } else { format!("qq-{mid}") },
        "title": title,
        "artist": artist,
        "album": album,
        "coverUrl": cover,
        "duration": if iv.is_nan() { 0 } else { iv.round() as i64 },
        "source": "QQMUSIC",
        "page": 1,
        "addedAt": now_ms(),
    });
    if !mid.is_empty() {
        song_obj["qqMid"] = json!(mid);
    }
    if numeric_id > 0 {
        song_obj["qqId"] = json!(numeric_id);
    }
    Some(song_obj)
}


/// 云端最近播放(TS `getRecentPlay`):musicu `RecentPlayList.GetRecentPlayList`。
/// 返回 `{ ok, notLoggedIn?, songs, error? }`。
pub async fn recent_play(limit: u32) -> Value {
    let cookie = login_cookie();
    let uin = login_uin(&cookie);
    if uin == "0" {
        return json!({ "ok": false, "notLoggedIn": true, "songs": [] });
    }
    let req = json!({
        "music.musichallSong.RecentPlayList": {
            "module": "music.musichallSong.RecentPlayList",
            "method": "GetRecentPlayList",
            "param": { "uin": uin, "begin": 0, "num": limit }
        }
    });
    let comm = json!({ "ct": "19", "cv": "1859", "uin": uin, "format": "json" });
    match post_musicu_login(req, comm).await {
        Ok(resp) => {
            let code = resp
                .get("code")
                .and_then(Value::as_i64)
                .or_else(|| resp.pointer("/req/code").and_then(Value::as_i64));
            if code != Some(0) {
                return json!({
                    "ok": false,
                    "songs": [],
                    "error": format!("code {}", code.unwrap_or(-1)),
                });
            }
            let items = resp
                .pointer("/req/data/vecPlayRecord")
                .or_else(|| resp.pointer("/req/data/list"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let songs: Vec<Value> = items.iter().filter_map(song_from_record).collect();
            json!({ "ok": true, "songs": songs })
        }
        Err(e) => json!({ "ok": false, "songs": [], "error": e.0 }),
    }
}
