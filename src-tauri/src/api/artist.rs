//! 跨平台歌手主页统一入口(P3 切片:移植自 Electron 端 `src/main/api/artist.ts`
//! 全文件,把各平台歌手信息归一成同一个 UnifiedArtistDetail 模型)。
//!
//! 原函数对应关系(artist.ts 行号):
//! - `ARTIST_PLATFORM_LABEL`        (17-23)  → [`artist_platform_label`]
//! - `findArtistAcrossPlatforms`    (30-59)  → [`find_artist`](`pub`)
//! - `getUnifiedArtistDetail`       (62-122) → [`artist_detail`](`pub`)
//! - `getUnifiedArtistSongs`        (125-138)→ [`artist_songs`](`pub`)
//!
//! 内联补齐的 TS 平台函数(现有 Rust 模块未移植、又不值得为它们单开模块):
//! - netease.ts `searchArtists`      (697-705) → [`netease_search_artists`]
//! - netease.ts `findArtistIdByName` (711-723) → [`netease_find_artist_id_by_name`]
//!   (WEAPI /search/get type=100;netease.rs 未暴露 type=100 搜索与通用 weapi,
//!   这里用 netease_crypto::weapi + netease::cookies() 同构重建 weapi_post)
//! - qqmusic.ts `getQqArtistProfile` (277-309) → [`qq_artist_profile`]
//! - kugou.ts `searchKugouArtists`   (174-202) → [`kugou_search_artists`]
//!
//! 其余平台调用复用现有模块:
//! - netease:[`netease::artist_detail`] / [`netease::artist_songs`] +
//!   [`netease::song_from_netease`]
//! - qq:[`qq_search::qq_search_artists`] / [`qq_search::qq_artist_songs`]
//! - kugou:[`kugou_search::kugou_singer_info`] / [`kugou_search::kugou_artist_songs`] +
//!   [`kugou_search::normalize_kugou_cover`]
//!
//! 返回形状与 TS 一致:UnifiedArtistDetail 中 undefined 字段在 IPC 序列化时会被
//! 丢弃,这里同样「有值才带字段」。TS 侧三个入口全部 try/catch 兜底
//! (detail 失败 → null;songs 失败 → [];find 各平台失败 → 继续下一个),
//! 因此本模块错误也一律折算成 `Ok(Value::Null)` / `Ok(空数组)`,不向上抛。

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, COOKIE, REFERER, USER_AGENT,
};
use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult};
use super::{kugou_search, netease, netease_crypto, qq_search};

// ============ JS 语义小助手(与 TS 各文件一样内联在本文件) ============

/// JS `String(v ?? '')`:nullish → "",字符串原样,数字按 JS 规则,布尔 → true/false。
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

/// HTML 实体解码(TS decodeEntities,qqmusic.ts 72-80 / kugou.ts 21-29;顺序一致:&amp; 最先)。
fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

/// JSON 字符串字面量(带引号;netease.rs 同款,该 helper 私有故内联)。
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
    out
}

// ============ 平台中文名(TS ARTIST_PLATFORM_LABEL 17-23) ============

/// 平台中文名(歌手页顶部标识)。TS 为 `Record<ArtistPlatform, string>` 查找表,
/// 未知平台在 TS 里是 `undefined`,这里对应 `None`。
pub fn artist_platform_label(platform: &str) -> Option<&'static str> {
    match platform {
        "netease" => Some("网易云音乐"),
        "qq" => Some("QQ音乐"),
        "kugou" => Some("酷狗音乐"),
        "qishui" => Some("汽水音乐"),
        "bilibili" => Some("哔哩哔哩"),
        _ => None,
    }
}

// ============ 内联:网易云歌手搜索(TS netease.ts 697-723) ============

/// TS `callWeApi` 同构重建(netease.rs 的 weapi_post 为私有):WEAPI POST
/// `https://music.163.com/weapi{path}?csrf_token=…`,体 `params=<b64>&encSecKey=<hex>`。
/// cookie 取自 netease::cookies()(首次访问自动种入反风控指纹,与 TS 一致)。
/// 差异:响应 Set-Cookie 不回流 netease 的 cookie 状态(歌手搜索为匿名调用,
/// 影响可忽略)。
async fn weapi_post(path: &str, payload_json: &str) -> HttpResult<Value> {
    let p = if let Some(stripped) = path.strip_prefix('/') {
        format!("/{stripped}")
    } else {
        path.to_string()
    };
    let cookies = netease::cookies();
    let csrf = cookies.get("__csrf").cloned().unwrap_or_default();
    let url = format!(
        "https://music.163.com/weapi{p}?csrf_token={}",
        http::form_urlencode(&csrf)
    );
    let (params, enc_sec_key) = netease_crypto::weapi(payload_json, None);
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://music.163.com"));
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static("zh-CN,zh-Hans;q=0.9"),
    );
    // TS cookieHeader():全部 cookie 拼成 Cookie 头值(非空才写)
    let cookie = cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    if !cookie.is_empty() {
        let value = HeaderValue::from_str(&cookie)
            .map_err(|e| HttpError(format!("invalid cookie header: {e}")))?;
        headers.insert(COOKIE, value);
    }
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
    serde_json::from_str(&resp.text).map_err(|e| {
        HttpError(format!(
            "JSON parse error: {e}; body: {}",
            http::head(&resp.text, 200)
        ))
    })
}

/// TS `searchArtists`(netease.ts 697-705,导出):歌手搜索(WEAPI /search/get,
/// type=100)。返回原始 `result.artists` 数组。
pub async fn netease_search_artists(keyword: &str, limit: u32) -> HttpResult<Value> {
    // 委托给 netease 模块的单一实现:共用同一套 cookie 会话与响应处理
    // (本文件内曾有一份重复 weapi_post,缺 merge_set_cookies 会拿到空体)
    netease::search_artists(keyword, limit).await
}

/// TS `findArtistIdByName`(netease.ts 711-723,导出):按歌手名解析网易云歌手 id
/// (全屏播放页点歌手名打开主页用)。优先精确同名,其次首条结果;找不到 → None。
/// TS 整体 try/catch,任何异常返回 null。
pub async fn netease_find_artist_id_by_name(name: &str) -> Option<u64> {
    let kw = name.trim();
    if kw.is_empty() {
        return None;
    }
    let list = netease_search_artists(kw, 10).await.ok()?;
    let artists = list.as_array()?;
    if artists.is_empty() {
        return None;
    }
    let exact = artists
        .iter()
        .find(|a| str_field(a, "name").trim() == kw)
        .unwrap_or(&artists[0]);
    // TS:Number(id);isFinite(id) && id > 0
    let id = js_number(get(exact, "id").unwrap_or(&Value::Null));
    if id.is_finite() && id > 0.0 {
        Some(id as u64)
    } else {
        None
    }
}

// ============ 内联:QQ 歌手资料(TS qqmusic.ts getQqArtistProfile 277-309) ============

/// QQ 歌手资料(musicu.fcg `music.web_singer_info_svr get_singer_detail_info`,
/// num=1 begin=0 一次取全名称/别名/粉丝数)。返回 TS `QqArtistProfile` 形状;
/// TS try/catch / singer_info 缺失 → null,这里对应 `None`。
async fn qq_artist_profile(singer_mid: &str) -> Option<Value> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    // 匿名 comm 指纹与 qq_search.rs 一致(TS 四个搜索/资料函数同款)
    let body = json!({
        "comm": { "ct": "19", "cv": "1859", "uin": "0", "format": "json" },
        "req": {
            "module": "music.web_singer_info_svr",
            "method": "get_singer_detail_info",
            "param": { "sort": 5, "singermid": singer_mid, "num": "1", "begin": "0" }
        }
    });
    let body_bytes = serde_json::to_vec(&body).ok()?;
    let json = http::http_post_json("https://u.y.qq.com/cgi-bin/musicu.fcg", body_bytes, &headers)
        .await
        .ok()?;
    let info = json.pointer("/req/data/singer_info")?;
    // TS:Number(info.fans ?? 0);fans > 0 才带字段
    let fans = js_number(get(info, "fans").unwrap_or(&Value::Null));
    // 别名:other_name 为「;&quot;」分隔的字符串
    let other = decode_entities(js_string(get(info, "other_name").unwrap_or(&Value::Null)).trim());
    let alias: Vec<String> = other
        .split([';', '；'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    // 字段名实测为 name(不是 singer_name)
    let name = decode_entities(js_string(get(info, "name").unwrap_or(&Value::Null)).trim());
    let mut p = json!({
        "name": name,
        // 歌手头像有固定规则:http://y.gtimg.cn/music/photo_new/T001R150x150M000{mid}.jpg
        "avatar": format!("https://y.gtimg.cn/music/photo_new/T001R150x150M000{singer_mid}.jpg"),
    });
    if !alias.is_empty() {
        p["alias"] = json!(alias);
    }
    if fans > 0.0 {
        p["fansCount"] = json!(fans as i64);
    }
    Some(p)
}

// ============ 内联:酷狗歌手搜索(TS kugou.ts searchKugouArtists 174-202) ============

/// www.kugou.com Referer(kugou_search.rs 同款,其 kg_headers 私有故内联)。
fn kg_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://www.kugou.com/"));
    headers
}

/// TS `searchKugouArtists`(kugou.ts 174-202):歌手搜索(mobilecdnbj.kugou.com
/// api/v3/search/singer;**必须 HTTP** —— 该域名 HTTPS 证书主机名不匹配,与 TS
/// 一致走 HTTP)。返回 `SourceArtistBrief[]` 形状(serde_json 数组)。
async fn kugou_search_artists(keyword: &str, page: u32, page_size: u32) -> HttpResult<Value> {
    let url = format!(
        "http://mobilecdnbj.kugou.com/api/v3/search/singer?keyword={}&page={}&pagesize={}&showtype=1&version=9108",
        http::form_urlencode(keyword),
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
        items
            .iter()
            .filter_map(|it| {
                let id = str_field(it, "singerid");
                if id.is_empty() {
                    return None;
                }
                let name = decode_entities(str_field(it, "singername").trim());
                let name = if name.is_empty() {
                    format!("歌手 {id}")
                } else {
                    name
                };
                let mut brief = json!({ "id": id, "name": name });
                // TS:normalizeKugouCover(it?.imgurl ?? it?.singerimg) ?? undefined
                let avatar = get(it, "imgurl")
                    .or_else(|| get(it, "singerimg"))
                    .and_then(|raw| kugou_search::normalize_kugou_cover(raw, 480));
                if let Some(avatar) = avatar {
                    brief["avatar"] = json!(avatar);
                }
                // TS:Number(it?.songcount ?? it?.musiccount ?? 0) || undefined
                let music_count = get(it, "songcount")
                    .or_else(|| get(it, "musiccount"))
                    .map(js_number)
                    .unwrap_or(0.0);
                if !music_count.is_nan() && music_count > 0.0 {
                    brief["musicCount"] = json!(music_count as i64);
                }
                Some(brief)
            })
            .collect(),
    ))
}

// ============ 跨平台查找(TS findArtistAcrossPlatforms 30-59) ============

/// 按歌手名跨平台找一位有资料的歌手,返回 `{platform, id}`;找不到返回 `Null`。
/// 顺序:网易云(资料最全)→ 酷狗 → QQ。
/// QQ 歌手搜索接口匿名常被风控(返回空),故放最后并允许失败(TS 同款)。
pub async fn find_artist(name: &str) -> HttpResult<Value> {
    let kw = name.trim();
    if kw.is_empty() {
        return Ok(Value::Null);
    }
    // 网易云:按名称查 id(命中即用,资料最全)
    if let Some(id) = netease_find_artist_id_by_name(kw).await {
        return Ok(json!({ "platform": "netease", "id": id.to_string() }));
    }
    // 酷狗:歌手搜索可用;`b.name === kw` 精确同名优先,否则首条
    if let Ok(list) = kugou_search_artists(kw, 1, 10).await {
        let arr = list.as_array().cloned().unwrap_or_default();
        let hit = arr
            .iter()
            .find(|b| str_field(b, "name") == kw)
            .or_else(|| arr.first())
            .cloned();
        if let Some(hit) = hit {
            let id = str_field(&hit, "id");
            if !id.is_empty() {
                return Ok(json!({ "platform": "kugou", "id": id }));
            }
        }
    }
    // QQ:歌手搜索接口常被风控,失败即放弃(忽略错误)
    if let Ok(list) = qq_search::qq_search_artists(kw, 1).await {
        let arr = list.as_array().cloned().unwrap_or_default();
        let hit = arr
            .iter()
            .find(|b| str_field(b, "name") == kw)
            .or_else(|| arr.first())
            .cloned();
        if let Some(hit) = hit {
            let id = str_field(&hit, "id");
            if !id.is_empty() {
                return Ok(json!({ "platform": "qq", "id": id }));
            }
        }
    }
    Ok(Value::Null)
}

// ============ 歌手详情(TS getUnifiedArtistDetail 62-122) ============

/// 归一化基底(platform/id/name 三字段恒有)。
fn unified_base(platform: &str, id: &str, name: &str) -> Value {
    json!({ "platform": platform, "id": id, "name": name })
}

/// 歌手详情(统一模型 UnifiedArtistDetail):`platform` 取
/// 'netease' | 'qq' | 'kugou' | 'qishui' | 'bilibili'(TS ArtistPlatform)。
/// TS 整体 try/catch → 失败返回 null,这里对应 `Ok(Value::Null)`。
pub async fn artist_detail(platform: &str, id: &str) -> HttpResult<Value> {
    if id.is_empty() {
        return Ok(Value::Null);
    }
    let detail = match platform {
        "netease" => {
            // TS:getArtistDetail(Number(id))(netease.rs 已移植,含 fansCount 注入)
            let Ok(id_num) = id.parse::<u64>() else {
                // TS:Number(id)=NaN → 请求失败/资料为空 → null
                return Ok(Value::Null);
            };
            let Ok(json) = netease::artist_detail(id_num).await else {
                return Ok(Value::Null);
            };
            let a = json.get("artist").cloned().unwrap_or(Value::Null);
            let name = str_field(&a, "name");
            if name.is_empty() {
                // TS:if (!d?.name) return null
                None
            } else {
                let mut u = unified_base(platform, id, &name);
                // TS:avatar: a.picUrl ?? undefined(nullish 才省略,空串保留)
                if let Some(avatar) = get(&a, "picUrl") {
                    u["avatar"] = json!(js_string(avatar));
                }
                // TS:alias: Array.isArray(a.alias) && a.alias.length > 0 ? a.alias : undefined
                if let Some(alias) = a.get("alias").and_then(Value::as_array).filter(|x| !x.is_empty()) {
                    u["alias"] = json!(alias);
                }
                // TS:briefDesc: a.briefDesc ?? undefined(nullish 才省略,空串保留)
                if let Some(bd) = get(&a, "briefDesc") {
                    u["briefDesc"] = bd.clone();
                }
                // TS:musicCount: d.musicSize / albumSize / mvSize / fansCount
                if let Some(mc) = get(&a, "musicSize") {
                    u["musicCount"] = mc.clone();
                }
                if let Some(ab) = get(&a, "albumSize") {
                    u["albumSize"] = ab.clone();
                }
                if let Some(mv) = get(&a, "mvSize") {
                    u["mvSize"] = mv.clone();
                }
                if let Some(fans) = get(&a, "fansCount") {
                    u["fansCount"] = fans.clone();
                }
                Some(u)
            }
        }
        "qq" => {
            // QQ 歌手详情接口一次给全:名称/头像/别名/粉丝数(TS getQqArtistProfile
            // catch → null,这里 unwrap_or(Null) 同义)
            let p = qq_artist_profile(id).await.unwrap_or(Value::Null);
            let name = str_field(&p, "name");
            // 歌曲数:QQ 详情接口不给,用名称回查搜索结果(按 mid 精确匹配)
            let mut music_count: Option<i64> = None;
            if !name.is_empty() {
                if let Ok(brief) = qq_search::qq_search_artists(&name, 1).await {
                    // TS:brief.find((b) => b.id === id)?.musicCount
                    music_count = brief
                        .as_array()
                        .and_then(|arr| {
                            arr.iter()
                                .find(|b| str_field(b, "id") == id)
                                .and_then(|b| get(b, "musicCount"))
                                .map(|m| js_number(m) as i64)
                        })
                        .filter(|n| *n > 0);
                }
            }
            let display_name = if name.is_empty() { format!("歌手 {id}") } else { name };
            let mut u = unified_base(platform, id, &display_name);
            if let Some(avatar) = get(&p, "avatar") {
                u["avatar"] = avatar.clone();
            }
            if let Some(alias) = get(&p, "alias") {
                u["alias"] = alias.clone();
            }
            if let Some(mc) = music_count {
                u["musicCount"] = json!(mc);
            }
            if let Some(fans) = get(&p, "fansCount") {
                u["fansCount"] = fans.clone();
            }
            Some(u)
        }
        "kugou" => {
            // kugou_singer_info 失败返回 Ok(Null)(TS catch → null 同义)
            let p = kugou_search::kugou_singer_info(id)
                .await
                .unwrap_or(Value::Null);
            let name = str_field(&p, "name");
            let display_name = if name.is_empty() { format!("歌手 {id}") } else { name };
            let mut u = unified_base(platform, id, &display_name);
            if let Some(avatar) = get(&p, "avatar") {
                u["avatar"] = avatar.clone();
            }
            if let Some(desc) = get(&p, "briefDesc") {
                u["briefDesc"] = desc.clone();
            }
            if let Some(mc) = get(&p, "musicCount") {
                u["musicCount"] = mc.clone();
            }
            Some(u)
        }
        "qishui" | "bilibili" => {
            // 这两个平台没有歌手详情接口:只给出 id,页面显示为「暂无资料」
            Some(unified_base(platform, id, &format!("歌手 {id}")))
        }
        _ => {
            // TS:不认识的 platform 走不到任何分支 → null
            None
        }
    };
    Ok(detail.unwrap_or(Value::Null))
}

// ============ 歌手热门歌曲(TS getUnifiedArtistSongs 125-138) ============

/// 歌手热门歌曲(跨平台),返回归一化 `Song[]`。
/// TS:qishui/bilibili 无实现 → [];id 为空 → [];整体 try/catch → 失败返回 []。
pub async fn artist_songs(platform: &str, id: &str) -> HttpResult<Value> {
    let empty = Value::Array(Vec::new());
    if id.is_empty() {
        return Ok(empty);
    }
    let songs = match platform {
        "netease" => {
            // TS:getArtistSongs(Number(id)) → /artist/top/song {id, order:'hot'}
            // → songFromNetease 映射。复用 netease::artist_songs(limit 0 → 默认
            // 100;TS 原样不带 limit,由服务端默认值兜底,行为等价)。
            let Ok(id_num) = id.parse::<u64>() else {
                return Ok(empty);
            };
            match netease::artist_songs(id_num, 0, 0).await {
                Ok(json) => {
                    let raw = json
                        .get("songs")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    Value::Array(raw.iter().map(netease::song_from_netease).collect())
                }
                Err(_) => empty,
            }
        }
        // TS:getQqArtistSongs(id, 1, 50);qq_artist_songs 内固定 pageSize 50
        "qq" => qq_search::qq_artist_songs(id, 1).await.unwrap_or(empty),
        // TS:getKugouArtistSongs(id, 1, 50);kugou_artist_songs 内固定 pageSize 50
        "kugou" => kugou_search::kugou_artist_songs(id, 1).await.unwrap_or(empty),
        _ => empty,
    };
    Ok(songs)
}
