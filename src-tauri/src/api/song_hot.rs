//! 全网热度聚合(P3 切片:整体移植 Electron 端 `src/main/api/songHot.ts`)。
//!
//! 按歌名+歌手到三个平台查歌曲级数据(ipc.ts `api:songHot` 的 data 部分):
//! - 酷狗:搜索结果 OwnerCount 是真实的"收藏/使用人数" → metric "favorite"
//! - QQ:搜索接口无收藏数字段,DoSearchForQQMusicDesktop 的 hotness 热度指数 → metric "heat"
//! - 网易云:搜索结果不含 popularity,用 /api/song/detail 的 popularity(0~100)→ metric "heat"
//! 所以 result 里 hot 字段如实标注指标类型,绝不把热度冒充成收藏数。
//!
//! 三平台并发(tokio::join!),单平台失败不影响其它;结果形状
//! `{ items: PlatformHot[], errors: { platform, message }[] }` 与 TS 一致。

use serde_json::{json, Value};

use super::http::{self, HttpResult};
use super::kugou_search;
use super::qq_search;

/// songHot.ts 自用的请求 UA(TS 常量,与 http.rs 的 DEFAULT_USER_AGENT 不同:
/// 这里是 Chrome/120 简写串,按 TS 原样内联)。
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120 Safari/537.36";

// ============ JS 语义小助手 ============

/// JS `String(v)`:null/缺失 → "",字符串原样,数字按 JS 规则。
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

/// 数值落 JSON:整数安全地以整数呈现(JS Number 序列化无小数点)。
fn num_value(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// 归一化标题:去括号后缀/空白,便于跨平台匹配
/// (TS:s.replace(/\([^)]*\)|（[^）]*）|\[[^\]]*\]/g, '').replace(/\s+/g, '').toLowerCase().trim())。
fn norm_title(s: &str) -> String {
    let mut stripped = String::with_capacity(s.len());
    let mut close: Option<char> = None;
    for c in s.chars() {
        match close {
            Some(end) => {
                if c == end {
                    close = None;
                }
            }
            None => match c {
                '(' => close = Some(')'),
                '（' => close = Some('）'),
                '[' => close = Some(']'),
                _ => stripped.push(c),
            },
        }
    }
    stripped
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

/// 归一化歌手:取第一个歌手(跨平台多歌手写法差异大)
/// (TS:s.split(/[\/,&、]/)[0].replace(/\s+/g, '').toLowerCase().trim())。
fn norm_artist(s: &str) -> String {
    let first = match s.find(|c| c == '/' || c == ',' || c == '&' || c == '、') {
        Some(idx) => &s[..idx],
        None => s,
    };
    first
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

/// TS `${song.title} ${song.artist.split(/[\/,&、]/)[0] || ''}`.trim()
fn search_keyword(title: &str, artist: &str) -> String {
    let first_artist = match artist.find(|c| c == '/' || c == ',' || c == '&' || c == '、') {
        Some(idx) => &artist[..idx],
        None => artist,
    };
    format!("{title} {first_artist}").trim().to_string()
}

/// 标题/歌手匹配打分(TS 同款):全等 +3,包含 +1。
fn score_pair(a: &str, b: &str) -> i32 {
    if a == b {
        3
    } else if a.contains(b) || b.contains(a) {
        1
    } else {
        0
    }
}

// ============ 酷狗(TS kugouHot):OwnerCount 即收藏量 ============

async fn kugou_hot(title: &str, artist: &str) -> HttpResult<Option<Value>> {
    let kw = search_keyword(title, artist);
    let list = kugou_search::kugou_search(&kw, 1, 20).await?;
    let empty = Vec::new();
    let arr = list.as_array().unwrap_or(&empty);
    if arr.is_empty() {
        return Ok(None);
    }
    let nt = norm_title(title);
    let na = norm_artist(artist);
    let mut best: Option<(&Value, i32)> = None;
    for s in arr {
        // TS:if (s.favCount == null) continue —— kg_song_from_search_item 仅在
        // OwnerCount > 0 时写入 favCount,缺失/null 一律跳过
        if s.get("favCount").map(|v| v.is_null()).unwrap_or(true) {
            continue;
        }
        let st = norm_title(&s.get("title").and_then(Value::as_str).unwrap_or(""));
        let sa = norm_artist(&s.get("artist").and_then(Value::as_str).unwrap_or(""));
        let mut score = score_pair(&st, &nt);
        score += score_pair(&sa, &na);
        if best.map_or(true, |(_, b)| score > b) {
            best = Some((s, score));
        }
    }
    // 至少要有点匹配度,避免把不相干的歌算进来(TS bestScore < 3 → null)
    let Some((best_song, best_score)) = best else { return Ok(None) };
    if best_score < 3 {
        return Ok(None);
    }
    // TS:`|| best.favCount == null` —— 用 best 的 favCount
    let fav_num = js_number(best_song.get("favCount").unwrap_or(&Value::Null));
    if !fav_num.is_finite() || fav_num <= 0.0 {
        return Ok(None);
    }
    let song_title = best_song
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(Some(json!({
        "platform": "kugou",
        "metric": "favorite",
        "value": num_value(fav_num),
        "title": song_title,
    })))
}

// ============ QQ(TS qqHot / fetchQqHotness):hotness 热度指数 ============

/// 直接请求 QQ 搜索拿 hotness(TS fetchQqHotness:它没进 Song 类型)。
async fn fetch_qq_hotness(keyword: &str) -> Option<f64> {
    let body = json!({
        "comm": { "ct": "19", "cv": "1859", "uin": "0", "format": "json" },
        "req": {
            "method": "DoSearchForQQMusicDesktop",
            "module": "music.search.SearchCgiService",
            "param": {
                "num_per_page": "5",
                "page_num": "1",
                "query": keyword,
                "search_type": 0
            }
        }
    });
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(UA),
    );
    headers.insert(
        reqwest::header::REFERER,
        reqwest::header::HeaderValue::from_static("https://y.qq.com/"),
    );
    // TS:AbortSignal.timeout(12_000) —— 共用 client 15s 超时,语义一致
    let resp = http::http_post_json(
        "https://u.y.qq.com/cgi-bin/musicu.fcg",
        serde_json::to_vec(&body).ok()?,
        &headers,
    )
    .await
    .ok()?;
    let empty = Vec::new();
    let list = resp
        .pointer("/req/data/body/song/list")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let hotness: Vec<f64> = list
        .iter()
        .map(|x| js_number(x.get("hotness").unwrap_or(&Value::Null)))
        .filter(|n| n.is_finite() && *n > 0.0)
        .collect();
    hotness.iter().cloned().reduce(f64::max)
}

async fn qq_hot(title: &str, artist: &str) -> HttpResult<Option<Value>> {
    let kw = search_keyword(title, artist);
    let list = qq_search::qq_search(&kw, 1).await?;
    let empty = Vec::new();
    let arr = list.as_array().unwrap_or(&empty);
    if arr.is_empty() {
        return Ok(None);
    }
    // QQ 的 hotness 不在 Song 里,重新请求一次拿原始字段
    let Some(raw) = fetch_qq_hotness(&kw).await else {
        return Ok(None);
    };
    let first_title = arr
        .first()
        .and_then(|s| s.get("title").and_then(Value::as_str))
        .unwrap_or(title)
        .to_string();
    Ok(Some(json!({
        "platform": "qq",
        "metric": "heat",
        "value": num_value(raw),
        "title": first_title,
    })))
}

// ============ 网易云(TS neteaseHot):/api/song/detail 的 popularity ============

/// TS neteaseHot 整体 try/catch → null(单平台失败只表现为"未查到",不进 errors)。
async fn netease_hot(title: &str, artist: &str) -> Option<Value> {
    let inner = async {
        let kw = search_keyword(title, artist);
        let url = format!(
            "https://music.163.com/api/search/get?s={}&type=1&limit=10&offset=0",
            http::form_urlencode(&kw)
        );
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static(UA),
        );
        headers.insert(
            reqwest::header::REFERER,
            reqwest::header::HeaderValue::from_static("https://music.163.com"),
        );
        let resp = http::http_get_json(&url, &headers).await.ok()?;
        let empty = Vec::new();
        let list = resp
            .pointer("/result/songs")
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        let nt = norm_title(title);
        let na = norm_artist(artist);
        // 先按标题+歌手挑最匹配的一条,再查它的详情拿 popularity
        let mut best: Option<(i64, String, i32)> = None;
        for s in list {
            let s_name = s
                .get("name")
                .map(js_string)
                .unwrap_or_default();
            let mut score = score_pair(&norm_title(&s_name), &nt);
            let artists: Vec<String> = s
                .get("artists")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.get("name").and_then(Value::as_str))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let s_artist = norm_artist(&artists.join("/"));
            score += score_pair(&s_artist, &na);
            let id = s.get("id").and_then(Value::as_i64).unwrap_or(0);
            if id > 0 && best.as_ref().map_or(true, |(_, _, b)| score > *b) {
                best = Some((id, s_name, score));
            }
        }
        let (best_id, best_name, best_score) = best?;
        if best_score < 3 {
            return None;
        }
        let detail_url = format!("https://music.163.com/api/song/detail?ids=[{best_id}]");
        let dr = http::http_get_json(&detail_url, &headers).await.ok()?;
        let pop = js_number(
            dr.pointer("/songs/0/popularity")
                .unwrap_or(&Value::Null),
        );
        if !pop.is_finite() || pop <= 0.0 {
            return None;
        }
        Some(json!({
            "platform": "netease",
            "metric": "heat",
            "value": num_value(pop),
            "title": best_name,
        }))
    };
    inner.await
}

// ============ 聚合入口(TS getSongHot) ============

/// 聚合查询:三平台并发,单平台失败不影响其它。永不 Err(TS getSongHot
/// 内部逐任务 try/catch;HttpResult 仅为接线方统一签名)。
pub async fn song_hot(song: &Value) -> HttpResult<Value> {
    let title = song.get("title").and_then(Value::as_str).unwrap_or("");
    let artist = song.get("artist").and_then(Value::as_str).unwrap_or("");
    let (kugou_res, qq_res, netease_res) = tokio::join!(
        kugou_hot(title, artist),
        qq_hot(title, artist),
        netease_hot(title, artist),
    );
    let mut items: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    match kugou_res {
        Ok(Some(item)) => items.push(item),
        Ok(None) => {}
        Err(e) => errors.push(json!({ "platform": "kugou", "message": e.0 })),
    }
    match qq_res {
        Ok(Some(item)) => items.push(item),
        Ok(None) => {}
        Err(e) => errors.push(json!({ "platform": "qq", "message": e.0 })),
    }
    if let Some(item) = netease_res {
        items.push(item);
    }
    Ok(json!({ "items": items, "errors": errors }))
}
