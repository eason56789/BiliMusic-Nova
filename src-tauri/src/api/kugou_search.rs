//! 酷狗匿名搜索 / 歌手歌曲·资料 / 高潮点(P3 切片:移植自 Electron 端
//! `src/main/api/kugou.ts` 的 `searchKugouSongs`(TS 58-99)/ `songFromKugouFileItem`
//! (TS 106-136)/ `getKugouArtistSongs`(TS 240-259)/ `getKugouArtistProfile`
//! (TS 212-237)/ `normalizeKugouCover`(TS 37-46)/ `fetchKugouSongInfo` 高潮段
//! 提取(TS 276-316)。消费形态:`src/main/ipc.ts` `api:kugouSearch`(TS 566,
//! pageSize 30)/ `api:kugouArtistSongs`(TS ~588,page 1 pageSize 50)/
//! `api:songClimax`(TS 671-683:hash = kugouHash 或 `kg-` 前缀 id)。
//!
//! - 搜索:songsearch.kugou.com `song_search_v2`(HTTPS)
//! - 歌手歌曲/资料:mobilecdnbj.kugou.com api/v3(**必须 HTTP** —— 该域名 HTTPS
//!   证书主机名不匹配 ERR_TLS_CERT_ALTNAME_INVALID,与 TS 一致走 HTTP)
//! - 高潮点:m.kugou.com `getSongInfo.php?cmd=playInfo` 的 `climax_info`
//!   `{ start_time, end_time }`(毫秒,实测为字符串数字)。
//!
//! 返回值即 TS 函数的返回(`Song[]` / KugouArtistProfile),归一化在本文件
//! 完成,渲染层字段形状与 TS 完全一致。

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use serde_json::{json, Value};

use super::http::{self, HttpResult, form_urlencode};

// ============ 基础 ============

/// 当前毫秒时间戳(TS Date.now(),Song.addedAt)。
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// www.kugou.com Referer(搜索/歌手接口,TS 一致)。
fn kg_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://www.kugou.com/"));
    headers
}

/// m.kugou.com Referer(getSongInfo,TS 一致)。
fn kg_m_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://m.kugou.com/"));
    headers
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

/// HTML 实体解码(TS decodeEntities,kugou.ts 21-29;顺序一致:&amp; 最先)。
fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

/// 找首个 `/<3位数字>/` 段(TS /\/(\d{3})\// 只替换首个,无 /g)。
fn find_slash_3digits(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 5 <= b.len() {
        if b[i] == b'/'
            && b[i + 1].is_ascii_digit()
            && b[i + 2].is_ascii_digit()
            && b[i + 3].is_ascii_digit()
            && b[i + 4] == b'/'
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

// ============ 封面归一(TS normalizeKugouCover,kugou.ts 37-46) ============

/// 归一化酷狗封面 URL(default size 480):
/// - `imge.kugou.com/stdmusic/{size}/xxx.jpg`(占位符需替换成尺寸档,否则服务端给极小图)
/// - `singerimg.kugou.com/uploadpic/softhead/{size}/xxx.jpg`(歌手头像)
/// - 已带 /三位数字/ 尺寸段的统一换成目标档位(仅首个,与 JS replace 一致)
/// 空/无 → None。
pub fn normalize_kugou_cover(raw: &Value, size: u32) -> Option<String> {
    let s = js_string(raw);
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains("{size}") {
        return Some(s.replace("{size}", &size.to_string()));
    }
    if s.contains("kugou.com") {
        if let Some(pos) = find_slash_3digits(s) {
            let end = pos + 5; // "/ddd/" 共 5 字节
            return Some(format!("{}/{}/{}", &s[..pos], size, &s[end..]));
        }
    }
    Some(s.to_string())
}

/// 从搜索命中项里挑最可用的封面(Image → AlbumImage → trans_param.union_cover)。
fn cover_of(it: &Value) -> Value {
    normalize_kugou_cover(it.get("Image").unwrap_or(&Value::Null), 480)
        .or_else(|| normalize_kugou_cover(it.get("AlbumImage").unwrap_or(&Value::Null), 480))
        .or_else(|| {
            it.get("trans_param")
                .and_then(|tp| tp.get("union_cover"))
                .and_then(|c| normalize_kugou_cover(c, 480))
        })
        .map(Value::String)
        .unwrap_or(Value::Null)
}

// ============ 匿名搜索(TS searchKugouSongs,kugou.ts 58-99) ============

/// 匿名搜索歌曲(songsearch.kugou.com song_search_v2;TS ipc.ts 固定 pageSize 30,
/// pagesize = min(50, max(1, pageSize)))。返回 `Song[]` 形状(serde_json 数组)。
pub async fn kugou_search(keyword: &str, page: u32, limit: u32) -> HttpResult<Value> {
    let pagesize = limit.max(1).min(50);
    let url = format!(
        "https://songsearch.kugou.com/song_search_v2?keyword={}&page={}&pagesize={}&platform=WebFilter&format=json",
        form_urlencode(keyword),
        page.max(1),
        pagesize
    );
    let json = http::http_get_json(&url, &kg_headers()).await?;
    let empty = Vec::new();
    let list = json
        .pointer("/data/lists")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    Ok(Value::Array(
        list.iter().filter_map(kg_song_from_search_item).collect(),
    ))
}

/// 搜索命中项 → Song(TS kugou.ts 70-97;缺 hash/歌名的条目丢弃)。
pub fn kg_song_from_search_item(it: &Value) -> Option<Value> {
    // 优先无损/320k hash 作为取流 hash(TS:SQFileHash || HQFileHash || FileHash,
    // JS || 取首个非空字符串)
    let hash = ["SQFileHash", "HQFileHash", "FileHash"]
        .iter()
        .map(|k| str_field(it, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_uppercase();
    let name = decode_entities(str_field(it, "SongName").trim());
    if hash.is_empty() || name.is_empty() {
        return None;
    }
    // TS:String(it.SingerName ?? '未知') —— ?? 语义:空串保留,nullish 才 '未知'
    let artist = decode_entities(
        &get(it, "SingerName")
            .map(js_string)
            .unwrap_or_else(|| "未知".to_string())
            .trim()
            .to_string(),
    );
    let album = decode_entities(&str_field(it, "AlbumName"));
    let cover_url = cover_of(it);
    let duration = get(it, "Duration")
        .map(js_number)
        .unwrap_or(0.0)
        .round()
        .max(0.0) as i64;
    // TS:String(it.MixSongID ?? it.EMixSongID ?? '') || undefined
    let mix_id = get(it, "MixSongID")
        .or_else(|| get(it, "EMixSongID"))
        .map(js_string)
        .unwrap_or_default();
    let album_id = str_field(it, "AlbumID");
    let fav = get(it, "OwnerCount").map(js_number).unwrap_or(0.0);
    // 付费标记:Privilege 非 0 且 PayType 非 0 → 大概率 VIP 专享(播放时仍先试取流)
    let pay_type = get(it, "PayType").map(js_number).unwrap_or(0.0);
    let privilege = get(it, "Privilege").map(js_number).unwrap_or(0.0);
    let mut song = json!({
        "id": format!("kg-{hash}"),
        "title": name,
        "artist": artist,
        "album": album,
        "coverUrl": cover_url,
        "duration": duration,
        "source": "KUGOU",
        "page": 1,
        "addedAt": now_ms(),
        "kugouHash": hash,
    });
    if !mix_id.is_empty() {
        song["kugouMixId"] = json!(mix_id);
    }
    if !album_id.is_empty() {
        song["kugouAlbumId"] = json!(album_id);
    }
    if !fav.is_nan() && fav > 0.0 {
        song["favCount"] = json!(fav as i64);
    }
    song["vipOnly"] = json!(!pay_type.is_nan() && pay_type > 0.0 && privilege > 0.0);
    Some(song)
}

// ============ filename 拆分归一(TS songFromKugouFileItem,kugou.ts 106-136) ============

/// 歌单曲目 / 歌手曲目 → Song。这两类接口只给 `filename`(形如 "歌手 - 歌名")
/// 与 album_id/album_audio_id,没有结构化歌名歌手,按 " - " 拆分;
/// 封面取 trans_param.union_cover(缺失则回退 album_image/img)。
pub fn song_from_kugou_file_item(it: &Value, fallback_artist: &str) -> Option<Value> {
    // TS:it?.hash || it?.['320hash'] || it?.sqhash(JS || 取首个真值)
    let hash = ["hash", "320hash", "sqhash"]
        .iter()
        .map(|k| str_field(it, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_uppercase();
    let filename = decode_entities(str_field(it, "filename").trim());
    if hash.is_empty() || filename.is_empty() {
        return None;
    }
    let parts: Vec<&str> = filename.split(" - ").collect();
    let artist = if parts.len() > 1 {
        let joined = parts[..parts.len() - 1].join(" - ").trim().to_string();
        if joined.is_empty() {
            fallback_artist.to_string()
        } else {
            joined
        }
    } else if fallback_artist.is_empty() {
        "未知".to_string()
    } else {
        fallback_artist.to_string()
    };
    let title = if parts.len() > 1 {
        parts[parts.len() - 1].trim().to_string()
    } else {
        filename.clone()
    };
    if title.is_empty() {
        return None;
    }
    // TS 封面顺序:union_cover → album_image → img
    let cover_url = it
        .get("trans_param")
        .and_then(|tp| tp.get("union_cover"))
        .and_then(|c| normalize_kugou_cover(c, 480))
        .or_else(|| normalize_kugou_cover(it.get("album_image").unwrap_or(&Value::Null), 480))
        .or_else(|| normalize_kugou_cover(it.get("img").unwrap_or(&Value::Null), 480))
        .map(Value::String)
        .unwrap_or(Value::Null);
    let album = decode_entities(&str_field(it, "album_name"));
    let duration = get(it, "duration")
        .map(js_number)
        .unwrap_or(0.0)
        .round()
        .max(0.0) as i64;
    let mix_id = str_field(it, "album_audio_id");
    let album_id = str_field(it, "album_id");
    let priv_n = get(it, "privilege").map(js_number).unwrap_or(0.0);
    let pay = get(it, "pay_type").map(js_number).unwrap_or(0.0);
    let mut song = json!({
        "id": format!("kg-{hash}"),
        "title": title,
        "artist": artist,
        "album": album,
        "coverUrl": cover_url,
        "duration": duration,
        "source": "KUGOU",
        "page": 1,
        "addedAt": now_ms(),
        "kugouHash": hash,
    });
    if !mix_id.is_empty() {
        song["kugouMixId"] = json!(mix_id);
    }
    if !album_id.is_empty() {
        song["kugouAlbumId"] = json!(album_id);
    }
    song["vipOnly"] = json!(!pay.is_nan() && pay > 0.0 && priv_n > 0.0);
    Some(song)
}

// ============ 歌手歌曲 / 歌手资料(TS getKugouArtistSongs / getKugouArtistProfile) ============

/// 歌手热门歌曲(api/v3/singer/song,sort=1 按热度;TS ipc.ts 固定 pageSize 50,
/// pagesize = min(100, max(1, pageSize)))。返回 `Song[]` 形状。
pub async fn kugou_artist_songs(singer_id: &str, page: u32) -> HttpResult<Value> {
    let pagesize = 50u32.max(1).min(100);
    let url = format!(
        "http://mobilecdnbj.kugou.com/api/v3/singer/song?singerid={}&page={}&pagesize={}&sort=1&version=9108",
        form_urlencode(singer_id),
        page.max(1),
        pagesize
    );
    let json = http::http_get_json(&url, &kg_headers()).await?;
    let empty = Vec::new();
    let list = json
        .pointer("/data/info")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    Ok(Value::Array(
        list.iter()
            .filter_map(|it| song_from_kugou_file_item(it, ""))
            .collect(),
    ))
}

/// 歌手资料(歌手主页用):名称/头像/简介/歌曲数。返回 TS KugouArtistProfile 形状;
/// TS 侧任何失败返回 null → 这里返回 `Value::Null`。
pub async fn kugou_singer_info(singer_id: &str) -> HttpResult<Value> {
    let url = format!(
        "http://mobilecdnbj.kugou.com/api/v3/singer/info?singerid={}&version=9108",
        form_urlencode(singer_id)
    );
    let json = match http::http_get_json(&url, &kg_headers()).await {
        Ok(j) => j,
        // TS:try/catch 整体兜 null
        Err(_) => return Ok(Value::Null),
    };
    let d = json.get("data").unwrap_or(&Value::Null);
    let name = decode_entities(str_field(d, "singername").trim());
    if name.is_empty() {
        return Ok(Value::Null);
    }
    let song_count = get(d, "songcount").map(js_number).unwrap_or(0.0);
    // TS:normalizeKugouCover(d.imgurl ?? d.singerimg) ?? undefined
    let avatar = get(d, "imgurl")
        .or_else(|| get(d, "singerimg"))
        .and_then(|raw| normalize_kugou_cover(raw, 480));
    // TS:String(d.profile ?? '').trim() 解码后为空 → 不带字段
    let brief_raw = get(d, "profile")
        .map(js_string)
        .unwrap_or_default()
        .trim()
        .to_string();
    let brief_desc = if brief_raw.is_empty() {
        None
    } else {
        Some(decode_entities(&brief_raw))
    };
    let mut profile = json!({ "name": name });
    if let Some(avatar) = avatar {
        profile["avatar"] = json!(avatar);
    }
    if let Some(desc) = brief_desc {
        profile["briefDesc"] = json!(desc);
    }
    if !song_count.is_nan() && song_count > 0.0 {
        profile["musicCount"] = json!(song_count as i64);
    }
    Ok(profile)
}

// ============ 高潮点(TS fetchKugouSongInfo / getKugouClimax,kugou.ts 271-331) ============

/// getSongInfo 响应缓存(直链带签名,8 分钟过期;TS KG_INFO_TTL_MS / 上限 300 条)。
const KG_INFO_TTL: Duration = Duration::from_millis(8 * 60 * 1000);
const KG_INFO_CACHE_MAX: usize = 300;

/// (hash → 原始响应,写入时刻)线性缓存:与 TS Map 的 FIFO 淘汰一致。
static KG_INFO_CACHE: OnceLock<Mutex<Vec<(String, Value, Instant)>>> = OnceLock::new();

fn kg_info_cache() -> &'static Mutex<Vec<(String, Value, Instant)>> {
    KG_INFO_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// 拉取(或命中缓存的)酷狗曲目信息原始 JSON;失败返回 None(TS 返回 null)。
async fn fetch_kugou_song_info(hash: &str) -> Option<Value> {
    {
        let cache = kg_info_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((_, v, at)) = cache.iter().find(|(h, _, _)| h == hash) {
            if at.elapsed() < KG_INFO_TTL {
                return Some(v.clone());
            }
        }
    }
    let url = format!(
        "https://m.kugou.com/app/i/getSongInfo.php?cmd=playInfo&hash={}",
        form_urlencode(hash)
    );
    let json = http::http_get_json(&url, &kg_m_headers()).await.ok()?;
    // 只缓存成功结果;超上限按插入顺序淘汰最早一条(TS Map FIFO)
    let mut cache = kg_info_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = cache.iter_mut().find(|(h, _, _)| h == hash) {
        entry.1 = json.clone();
        entry.2 = Instant::now();
    } else {
        cache.push((hash.to_string(), json.clone(), Instant::now()));
        if cache.len() > KG_INFO_CACHE_MAX {
            cache.remove(0);
        }
    }
    Some(json)
}

/// 曲目高潮点提取(TS kugou.ts 292-299):climax_info 的 start_time/end_time 为
/// 毫秒(实测字符串数字,Number() 兼容);进度条只画一个点,取片段起点 ——
/// 有片段(end > start + 3000 且 start > 0)即认为高潮从此开始。
/// 无高潮段返回空数组(TS 返回 null,由命令层转 null)。
pub fn climax_points_from_info(info: &Value) -> Vec<Value> {
    let start = get(info, "climax_info")
        .and_then(|ci| get(ci, "start_time"))
        .map(js_number)
        .unwrap_or(0.0);
    let end = get(info, "climax_info")
        .and_then(|ci| get(ci, "end_time"))
        .map(js_number)
        .unwrap_or(0.0);
    // TS:isFinite(startMs) && isFinite(endMs) && endMs > startMs + 3000 && startMs > 0
    // (NaN 参与比较恒为 false,天然排除)
    if end > start + 3000.0 && start > 0.0 {
        let time_ms = if start.fract() == 0.0 {
            json!(start as i64)
        } else {
            json!(start)
        };
        vec![json!({ "timeMs": time_ms, "kind": "climax" })]
    } else {
        Vec::new()
    }
}

/// 曲目高潮点(TS getKugouClimax,hash 为酷狗 FileHash):取不到返回空数组。
pub async fn kugou_climax(hash: &str) -> HttpResult<Vec<Value>> {
    let Some(info) = fetch_kugou_song_info(hash).await else {
        return Ok(Vec::new());
    };
    Ok(climax_points_from_info(&info))
}

/// 曲目信息原始 JSON(getSongInfo.php 响应;缓存 8 分钟)。取流侧(wiring)可
/// 从中读 url / bitRate / extName 等,与 TS fetchKugouSongInfo 同源。
pub async fn kugou_song_info(hash: &str) -> HttpResult<Value> {
    match fetch_kugou_song_info(hash).await {
        Some(v) => Ok(v),
        None => Err(super::http::HttpError(format!(
            "酷狗曲目信息获取失败(hash={hash})"
        ))),
    }
}

// ============ 歌单 / 歌手搜索(TS kugou.ts 139-202) ============

/// 歌单搜索(TS `searchKugouPlaylists`,kugou.ts 139-171):
/// `mobilecdnbj.kugou.com/api/v3/search/special`(**必须 HTTP**,该域名 HTTPS
/// 证书主机名不匹配,与 TS 一致)。pagesize = min(50, max(1, pageSize))。
/// 返回 `SourcePlaylistBrief[]` 形状(serde_json 数组)。
pub async fn kugou_search_playlists(
    keyword: &str,
    page: u32,
    page_size: u32,
) -> HttpResult<Value> {
    let url = format!(
        "http://mobilecdnbj.kugou.com/api/v3/search/special?keyword={}&page={}&pagesize={}&showtype=1&version=9108",
        form_urlencode(keyword),
        page.max(1),
        page_size.max(1).min(50)
    );
    let json = http::http_get_json(&url, &kg_headers()).await?;
    // TS:list = json?.data?.info ?? []
    let empty: Vec<Value> = Vec::new();
    let items = json
        .pointer("/data/info")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    Ok(Value::Array(
        items.iter().filter_map(kg_playlist_brief_from_item).collect(),
    ))
}

/// 单条酷狗歌单搜索结果 → `SourcePlaylistBrief`(纯函数,便于对拍)。
/// 缺 `specialid` 返回 `None`(TS 里同样被过滤掉)。
pub fn kg_playlist_brief_from_item(it: &Value) -> Option<Value> {
    // TS:id = String(it?.specialid ?? '');空 → 丢弃
    let id = str_field(it, "specialid");
    if id.is_empty() {
        return None;
    }
    // TS:fav = Number(it?.collectcount ?? 0)
    let fav = get(it, "collectcount").map(js_number).unwrap_or(0.0);
    // TS:name = decodeEntities(String(it?.specialname ?? '').trim()) || `酷狗歌单 ${id}`
    let name = decode_entities(str_field(it, "specialname").trim());
    let name = if name.is_empty() {
        format!("酷狗歌单 {id}")
    } else {
        name
    };
    // TS:coverUrl = normalizeKugouCover(it?.imgurl) ?? undefined
    let cover = get(it, "imgurl").and_then(|raw| normalize_kugou_cover(raw, 480));
    // TS:count = Number(it?.songcount ?? 0)
    let count = get(it, "songcount").map(js_number).unwrap_or(0.0);
    // TS:creator = decodeEntities(String(it?.nickname ?? ''))
    let creator = decode_entities(&str_field(it, "nickname"));
    let mut brief = json!({
        "id": id,
        "name": name,
        "count": if count.is_nan() { 0 } else { count as i64 },
        "creator": creator,
    });
    if let Some(cover) = cover {
        brief["coverUrl"] = json!(cover);
    }
    // TS:playCount = Number(it?.playcount ?? 0) || undefined
    let play = get(it, "playcount").map(js_number).unwrap_or(0.0);
    if !play.is_nan() && play > 0.0 {
        brief["playCount"] = json!(play as i64);
    }
    // TS:favCount = fav > 0 ? fav : undefined
    if !fav.is_nan() && fav > 0.0 {
        brief["favCount"] = json!(fav as i64);
    }
    Some(brief)
}

/// 歌手搜索(TS `searchKugouArtists`,kugou.ts 174-202):
/// `mobilecdnbj.kugou.com/api/v3/search/singer`(**必须 HTTP**;
/// 该接口返回裸数组或 `data.info`,两种形态都兼容)。
/// 返回 `SourceArtistBrief[]` 形状(serde_json 数组)。
pub async fn kugou_search_artists(
    keyword: &str,
    page: u32,
    page_size: u32,
) -> HttpResult<Value> {
    let url = format!(
        "http://mobilecdnbj.kugou.com/api/v3/search/singer?keyword={}&page={}&pagesize={}&showtype=1&version=9108",
        form_urlencode(keyword),
        page.max(1),
        page_size.max(1).min(50)
    );
    let json = http::http_get_json(&url, &kg_headers()).await?;
    // TS:raw = Array.isArray(json) ? json : (json?.data?.info ?? json?.data ?? [])
    //     再 Array.isArray(raw) 兜底(非数组一律按空)
    let null_v = Value::Null;
    let raw = if json.is_array() {
        &json
    } else {
        json.pointer("/data/info")
            .filter(|v| !v.is_null())
            .or_else(|| json.get("data").filter(|d| !d.is_null()))
            .unwrap_or(&null_v)
    };
    let empty: Vec<Value> = Vec::new();
    let items = raw.as_array().unwrap_or(&empty);
    Ok(Value::Array(
        items.iter().filter_map(kg_artist_brief_from_item).collect(),
    ))
}

/// 单条酷狗歌手搜索结果 → `SourceArtistBrief`(纯函数,便于对拍)。
/// 缺 `singerid` 返回 `None`(TS 里同样被过滤掉)。
pub fn kg_artist_brief_from_item(it: &Value) -> Option<Value> {
    // TS:id = String(it?.singerid ?? '');空 → 丢弃
    let id = str_field(it, "singerid");
    if id.is_empty() {
        return None;
    }
    // TS:name = decodeEntities(String(it?.singername ?? '').trim()) || `歌手 ${id}`
    let name = decode_entities(str_field(it, "singername").trim());
    let name = if name.is_empty() {
        format!("歌手 {id}")
    } else {
        name
    };
    let mut brief = json!({ "id": id, "name": name });
    // TS:avatar = normalizeKugouCover(it?.imgurl ?? it?.singerimg) ?? undefined
    let avatar = get(it, "imgurl")
        .or_else(|| get(it, "singerimg"))
        .and_then(|raw| normalize_kugou_cover(raw, 480));
    if let Some(avatar) = avatar {
        brief["avatar"] = json!(avatar);
    }
    // TS:musicCount = Number(it?.songcount ?? it?.musiccount ?? 0) || undefined
    let music_count = get(it, "songcount")
        .or_else(|| get(it, "musiccount"))
        .map(js_number)
        .unwrap_or(0.0);
    if !music_count.is_nan() && music_count > 0.0 {
        brief["musicCount"] = json!(music_count as i64);
    }
    Some(brief)
}
