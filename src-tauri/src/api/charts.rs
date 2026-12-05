//! 排行榜:目录 + 榜单曲目(P3 切片)。
//!
//! 移植自 Electron 端:
//! - `src/main/ipc.ts` `api:chartCatalog`(TS 706-713)/ `api:chartSongs`(TS 714-734)
//!   的派发 + 30 分钟目录缓存(`chartCatalogCache`,TS 691-704,只有成功结果进缓存)
//! - `src/main/api/netease.ts` `getChartCatalog`(TS 830-862)/ `getChartSongs`(TS 864-884)
//! - `src/main/api/bilibili.ts` `getChartCatalog`(TS 982-994)/ `getChartSongs`(TS 996-1022,
//!   含 BILI_RIDS 固定目录 / songFromVideo / parseDuration)
//! - `src/main/api/kugou.ts` `getChartCatalog`(TS 346-378)/ `getChartSongs`(TS 380-398)
//!
//! 范围说明:ipc.ts 的派发表还有 qq(qqmusic.ts 的 musicu.fcg 版),本切片按任务
//! 只移植 bilibili/kugou/netease 三平台;`qq` 与未知平台一样按 ipc.ts 的
//! 「未知平台」错误处理(返回 Err,由 ipc 包装层落 err)。
//!
//! 与 TS 的差异:共用 HTTP 层对非 2xx 直接报错(错误文案已按各平台 TS 原文案
//! 重组:网易云/B站/酷狗的状态码错误在 fetch 前自行检查 status,文案一致)。
//! 返回值即 ipc.ts `ok(...)` 的 data 部分(包装层由接线方负责)。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use serde_json::{json, Map, Value};

use super::bilibili;
use super::http::{self, HttpError, HttpResult};
use super::kugou_search;
use super::netease;

// ============ JS 语义小助手(与 TS 各文件一样内联在本文件) ============

/// 当前毫秒时间戳(TS Date.now(),Song.addedAt)。
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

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

/// JS `Number(v)`(酷狗 update_frequency 等字段的真值判断用)。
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

/// `String(obj?.key ?? '')` 的直译(缺失/null → "")。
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

/// 剥除 HTML 标签(TS title.replace(/<[^>]*>/g, ''),B站搜索结果标题高亮用)。
fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// TS parseDuration(bilibili.ts):"1:02:03" / "0:15" / "63" → 秒。
fn parse_duration(d: &str) -> i64 {
    if d.is_empty() {
        return 0;
    }
    let parts: Vec<&str> = d.split(':').collect();
    let n = |s: &str| -> f64 {
        s.trim().parse::<f64>().unwrap_or(f64::NAN)
    };
    if parts.len() == 3 {
        let (h, m, s) = (n(parts[0]), n(parts[1]), n(parts[2]));
        if h.is_nan() || m.is_nan() || s.is_nan() {
            return 0;
        }
        return (h * 3600.0 + m * 60.0 + s) as i64;
    }
    if parts.len() == 2 {
        let (m, s) = (n(parts[0]), n(parts[1]));
        if m.is_nan() || s.is_nan() {
            return 0;
        }
        return (m * 60.0 + s) as i64;
    }
    let v = n(d);
    if v.is_nan() {
        0
    } else {
        v as i64
    }
}

// ============ 目录缓存(TS chartCatalogCache,ipc.ts 691-704) ============

/// 目录缓存有效期:30 分钟(TS CHART_CATALOG_TTL = 30 * 60 * 1000)。
const CATALOG_TTL: Duration = Duration::from_secs(30 * 60);
/// 缓存条目上限(TS 用 Map 天然按平台收敛到 4 条;Rust 侧按任务要求给显式
/// 上限 + 挤出最旧条目的兜底,正常情况远用不到)。
const CATALOG_MAX_ENTRIES: usize = 16;

struct CatalogEntry {
    at: Instant,
    data: Value,
}

static CATALOG_CACHE: OnceLock<Mutex<HashMap<String, CatalogEntry>>> = OnceLock::new();

fn cache_cell() -> &'static Mutex<HashMap<String, CatalogEntry>> {
    CATALOG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// TS `currentCatalog(platform)`:命中(TTL 内且无 error)直接返回;
/// 否则拉目录,只有成功结果才进缓存(失败下次重试)。
async fn current_catalog(platform: &str) -> Value {
    {
        let cache = cache_cell().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(platform) {
            if hit.at.elapsed() < CATALOG_TTL && hit.data.get("error").is_none() {
                return hit.data.clone();
            }
        }
    }
    let data = match platform {
        "netease" => netease_chart_catalog().await,
        "bilibili" => bilibili_chart_catalog(),
        "kugou" => kugou_chart_catalog().await,
        _ => json!({
            "platform": platform,
            "label": "",
            "groups": [],
            "error": format!("未知平台 {platform}"),
        }),
    };
    // 只有成功结果才进缓存,失败下次重试
    if data.get("error").is_none() {
        let mut cache = cache_cell().lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= CATALOG_MAX_ENTRIES && !cache.contains_key(platform) {
            // 挤出最旧的一条(目录按平台收敛,实际触不到)
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, e)| e.at)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            platform.to_string(),
            CatalogEntry {
                at: Instant::now(),
                data: data.clone(),
            },
        );
    }
    data
}

// ============ 对外入口(TS ipc.ts api:chartCatalog / api:chartSongs) ============

/// 榜单目录。未知平台 → Err(TS `err(new Error(\`未知平台 ${platform}\`))`)。
pub async fn chart_catalog(platform: &str) -> HttpResult<Value> {
    let supported = matches!(platform, "netease" | "bilibili" | "kugou");
    if !supported {
        return Err(HttpError(format!("未知平台 {platform}")));
    }
    Ok(current_catalog(platform).await)
}

/// 榜单曲目。曲目接口缺榜名/封面/简介时,用目录缓存里的信息补齐
/// (TS ipc.ts api:chartSongs:酷狗 B站 的曲目接口都不带这些字段)。
pub async fn chart_songs(platform: &str, chart_id: &str) -> HttpResult<Value> {
    let supported = matches!(platform, "netease" | "bilibili" | "kugou");
    if !supported {
        return Err(HttpError(format!("未知平台 {platform}")));
    }
    let chart_id = chart_id.to_string();
    let mut detail = match platform {
        "netease" => netease_chart_songs(&chart_id).await?,
        "bilibili" => bilibili_chart_songs(&chart_id).await?,
        "kugou" => kugou_chart_songs(&chart_id).await?,
        _ => unreachable!("supported checked above"),
    };
    // TS:`if (!detail.name || !detail.coverUrl || !detail.intro)` —— 缺任一才查目录
    let needs_brief = ["name", "coverUrl", "intro"].iter().any(|k| {
        detail
            .get(k)
            .and_then(Value::as_str)
            .map(str::is_empty)
            .unwrap_or(true)
    });
    if needs_brief {
        // TS:currentCatalog(platform).catch(() => null) —— 拉不到就跳过回填
        let cat = current_catalog(platform).await;
        let brief = cat
            .get("groups")
            .and_then(Value::as_array)
            .map(|groups| {
                groups
                    .iter()
                    .filter_map(|g| g.get("charts").and_then(Value::as_array))
                    .flatten()
                    .find(|c| c.get("id").and_then(Value::as_str) == Some(chart_id.as_str()))
            })
            .flatten();
        if let Some(brief) = brief {
            let fill = |detail: &mut Value, key: &str| {
                let missing = detail
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::is_empty)
                    .unwrap_or(true);
                if missing {
                    if let Some(v) = brief.get(key).filter(|v| !v.is_null()) {
                        detail[key] = v.clone();
                    }
                }
            };
            fill(&mut detail, "name");
            fill(&mut detail, "coverUrl");
            fill(&mut detail, "intro");
            fill(&mut detail, "updateTip");
        }
    }
    Ok(detail)
}

// ============ 网易云(TS netease.ts getChartCatalog / getChartSongs) ============

/// 网易云公共 GET(TS getApi:明文 GET + 公共头 + Cookie;netease.rs 的
/// plain_get 是私有函数,这里按相同头内联实现)。
async fn netease_get(url: &str) -> HttpResult<Value> {
    let mut headers = HeaderMap::new();
    // netease.ts 的 UA 常量与 http.rs 的 DEFAULT_USER_AGENT 逐字一致
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://music.163.com"));
    let cookie_pairs: Vec<String> = netease::cookies()
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let cookie = cookie_pairs.join("; ");
    if !cookie.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.insert(reqwest::header::COOKIE, value);
        }
    }
    let resp = http::http_get_text(url, &headers).await?;
    serde_json::from_str(&resp.text)
        .map_err(|e| HttpError(format!("JSON parse error: {e}; body: {}", http::head(&resp.text, 200))))
}

/// 目录失败对象(TS getChartCatalog 的 catch 分支:{ platform, label, groups: [], error })。
fn catalog_error(platform: &str, label: &str, error: &str) -> Value {
    json!({
        "platform": platform,
        "label": label,
        "groups": [],
        "error": error,
    })
}

/// 网易云榜单目录:`GET /api/toplist` 明文公开接口,全部榜单平铺成一组
/// (官方榜在前,其余分类榜按接口顺序排后)。失败/为空 → 带 error 的目录对象。
async fn netease_chart_catalog() -> Value {
    let label = "网易云音乐";
    let json = match netease_get("https://music.163.com/api/toplist").await {
        Ok(j) => j,
        Err(e) => return catalog_error("netease", label, &e.0),
    };
    let empty = Vec::new();
    let list = json
        .get("list")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    if list.is_empty() {
        return catalog_error("netease", label, "网易云榜单目录为空");
    }
    let mut charts: Vec<Value> = Vec::with_capacity(list.len());
    for c in list {
        let id = str_field(c, "id");
        let name = str_field(c, "name").trim().to_string();
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let mut item = Map::new();
        item.insert("id".into(), json!(id));
        item.insert("name".into(), json!(name));
        // coverUrl / updateTip:平台提供时才带(undefined → 键不落 JSON)
        let cover = str_field(c, "coverImgUrl");
        if !cover.is_empty() {
            item.insert("coverUrl".into(), json!(cover));
        }
        let tip = str_field(c, "updateFrequency");
        if !tip.is_empty() {
            item.insert("updateTip".into(), json!(tip));
        }
        charts.push(Value::Object(item));
    }
    json!({
        "platform": "netease",
        "label": label,
        "groups": [{ "name": "", "charts": charts }],
    })
}

/// 网易云榜单曲目:`GET /api/playlist/detail?id=<toplistId>`,result.tracks
/// 已含 ar/al/dt(老接口字段 artists/album/duration),songFromNetease 兼容读取;
/// 偶发只回 trackIds 时按 id 批量补详情(netease.rs 的 song_detail)。
async fn netease_chart_songs(chart_id: &str) -> HttpResult<Value> {
    let url = format!(
        "https://music.163.com/api/playlist/detail?id={}",
        http::form_urlencode(chart_id)
    );
    let json = netease_get(&url).await?;
    let result = json.get("result").cloned().unwrap_or(Value::Null);
    let empty = Vec::new();
    let tracks = result
        .get("tracks")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let mut songs: Vec<Value> = tracks.iter().map(netease::song_from_netease).collect();
    // 该接口偶发只回 trackIds(曲目明细被裁掉),此时按 id 批量补详情
    if songs.is_empty() {
        let track_ids = result
            .get("trackIds")
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        if !track_ids.is_empty() {
            let ids: Vec<u64> = track_ids
                .iter()
                .take(100)
                .filter_map(|t| t.get("id").and_then(Value::as_u64))
                .filter(|n| *n > 0)
                .collect();
            if !ids.is_empty() {
                // TS:getSongDetail(ids).catch(() => [] as Song[]) —— 失败留空
                if let Ok(details) = netease::song_detail(&ids).await {
                    if let Some(list) = details.get("songs").and_then(Value::as_array) {
                        songs = list.iter().map(netease::song_from_netease).collect();
                    }
                }
            }
        }
    }
    let total_track_count = result
        .get("trackCount")
        .map(js_number)
        .filter(|n| !n.is_nan() && *n > 0.0)
        .map(|n| n as i64);
    let mut detail = Map::new();
    detail.insert("id".into(), json!(chart_id));
    detail.insert("name".into(), json!(str_field(&result, "name")));
    detail.insert("platform".into(), json!("netease"));
    let cover = str_field(&result, "coverImgUrl");
    if !cover.is_empty() {
        detail.insert("coverUrl".into(), json!(cover));
    }
    let tip = str_field(&result, "updateFrequency");
    if !tip.is_empty() {
        detail.insert("updateTip".into(), json!(tip));
    }
    let intro_raw = str_field(&result, "description");
    if !intro_raw.is_empty() {
        let intro: String = intro_raw.chars().take(300).collect();
        detail.insert("intro".into(), json!(intro));
    }
    detail.insert("songs".into(), json!(songs));
    detail.insert(
        "total".into(),
        json!(total_track_count.unwrap_or(songs.len() as i64)),
    );
    Ok(Value::Object(detail))
}

// ============ B 站(TS bilibili.ts BILI_RIDS / getChartCatalog / getChartSongs) ============

/// B站排行榜没有"榜名目录"接口,用音乐分区的固定 rid 列表自建目录
/// (TS BILI_RIDS,rid 与网页 /v/music 下的子分区一致)。
const BILI_RIDS: [(i64, &str); 10] = [
    (3, "音乐"),
    (28, "原创音乐"),
    (31, "翻唱"),
    (30, "VOCALOID·UTAU"),
    (194, "电音"),
    (59, "演奏"),
    (130, "音乐综合"),
    (29, "三次元音乐"),
    (26, "鬼畜调教"),
    (95, "数码"),
];

/// B站目录是固定表,永不失败(TS 同款,直接返回)。
fn bilibili_chart_catalog() -> Value {
    let label = "哔哩哔哩";
    let charts: Vec<Value> = BILI_RIDS
        .iter()
        .map(|(rid, name)| json!({ "id": rid.to_string(), "name": name, "updateTip": "三日排行" }))
        .collect();
    json!({
        "platform": "bilibili",
        "label": label,
        "groups": [{ "name": "", "charts": charts }],
    })
}

/// B站公共 GET(TS getJson:补设备 cookie → 带 cookie 的 GET → JSON 解析;
/// bilibili.rs 的 get_json 是私有函数,这里按相同头内联实现)。
async fn bili_get_json(url: &str) -> HttpResult<Value> {
    bilibili::ensure_device_cookie().await;
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://www.bilibili.com/"));
    headers.insert(
        reqwest::header::ORIGIN,
        HeaderValue::from_static("https://www.bilibili.com"),
    );
    let cookie = bilibili::get_cookie();
    if !cookie.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.insert(reqwest::header::COOKIE, value);
        }
    }
    let resp = http::http_get_text(url, &headers).await?;
    serde_json::from_str(&resp.text)
        .map_err(|_| HttpError(format!("B站响应解析失败 HTTP {}", resp.status)))
}

/// B站 songFromVideo(bilibili.ts):搜索/榜单视频条目 → Song(page 恒 1,
/// title 剥 HTML 高亮标签,coverUrl `//` 开头补 https:)。
fn song_from_video(bvid: &str, title: &str, author: &str, cover_url: &str, duration: i64) -> Value {
    let cover = if cover_url.starts_with("//") {
        json!(format!("https:{cover_url}"))
    } else if cover_url.is_empty() {
        Value::Null // TS:coverUrl || null
    } else {
        json!(cover_url)
    };
    json!({
        "id": bvid,
        "title": strip_html_tags(title),
        "artist": if author.is_empty() { "未知" } else { author },
        "coverUrl": cover,
        "duration": duration,
        "source": "BILIBILI",
        "bvid": bvid,
        "page": 1,
        "addedAt": now_ms(),
    })
}

/// B站榜单曲目:`GET x/web-interface/ranking/region`(legacy,无需 WBI 签名),
/// rid 为分区 id,day=3 即三日排行;rank 顺序即榜单顺序。
async fn bilibili_chart_songs(chart_id: &str) -> HttpResult<Value> {
    let rid = chart_id;
    let url = format!(
        "https://api.bilibili.com/x/web-interface/ranking/region?rid={}&day=3",
        http::form_urlencode(rid)
    );
    let json = bili_get_json(&url).await?;
    let code = json.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = str_field(&json, "message");
        return Err(HttpError(format!("B站排行接口返回 code={code} {message}")));
    }
    let empty = Vec::new();
    let list = json.get("data").and_then(Value::as_array).unwrap_or(&empty);
    let songs: Vec<Value> = list
        .iter()
        .filter(|it| !str_field(it, "bvid").is_empty())
        .map(|it| {
            song_from_video(
                &str_field(it, "bvid"),
                &str_field(it, "title"),
                &str_field(it, "author"),
                &str_field(it, "pic"),
                parse_duration(&str_field(it, "duration")),
            )
        })
        .collect();
    let name = BILI_RIDS
        .iter()
        .find(|(r, _)| r.to_string() == rid)
        .map(|(_, n)| *n)
        .unwrap_or("");
    let total = songs.len() as i64;
    Ok(json!({
        "id": rid,
        "name": name,
        "platform": "bilibili",
        "updateTip": "三日排行",
        "songs": songs,
        "total": total,
    }))
}

// ============ 酷狗(TS kugou.ts getChartCatalog / getChartSongs) ============

/// 酷狗榜单接口公共头(TS:UA + Referer www.kugou.com;kugou_search.rs 的
/// kg_headers 是私有函数,这里内联同款)。
fn kg_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://www.kugou.com/"));
    headers
}

/// 酷狗榜单 GET:mobilecdnbj.kugou.com 必须 HTTP(HTTPS 证书主机名不匹配),
/// 非 2xx → `酷狗 HTTP {status}`(与 TS 文案一致)。
async fn kg_get_json(url: &str) -> HttpResult<Value> {
    let resp = http::http_get_text(url, &kg_headers()).await?;
    serde_json::from_str(&resp.text).map_err(|e| HttpError(format!("JSON parse error: {e}; body: {}", http::head(&resp.text, 200))))
}

/// 酷狗榜单目录:`GET api/v3/rank/list`(56 个榜,含 TOP500/电音/纯音乐/国潮等)。
/// 该接口不返回榜单封面,取 update_frequency/简介文本作为副标题。
async fn kugou_chart_catalog() -> Value {
    let label = "酷狗音乐";
    let json = match kg_get_json("http://mobilecdnbj.kugou.com/api/v3/rank/list?version=9108&plat=0&showtype=2").await {
        Ok(j) => j,
        Err(e) => return catalog_error("kugou", label, &e.0),
    };
    let empty = Vec::new();
    let info = json
        .pointer("/data/info")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let mut charts: Vec<Value> = Vec::with_capacity(info.len());
    for r in info {
        let id = str_field(r, "rankid");
        let name = decode_entities(str_field(r, "rankname").trim());
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let mut item = Map::new();
        item.insert("id".into(), json!(id));
        item.insert("name".into(), json!(name));
        let tip_raw = r.get("update_frequency").unwrap_or(&Value::Null);
        // TS:r?.update_frequency ? `更新频率 ${...}` : undefined(真值判断)
        if !tip_raw.is_null() && js_number(tip_raw) != 0.0 && !js_string(tip_raw).is_empty() {
            item.insert(
                "updateTip".into(),
                json!(format!("更新频率 {}", js_string(tip_raw))),
            );
        }
        let intro_raw = str_field(r, "intro");
        if !intro_raw.is_empty() {
            let intro: String = decode_entities(&intro_raw).chars().take(80).collect();
            item.insert("intro".into(), json!(intro));
        }
        charts.push(Value::Object(item));
    }
    if charts.is_empty() {
        return catalog_error("kugou", label, "酷狗榜单目录为空");
    }
    json!({
        "platform": "kugou",
        "label": label,
        "groups": [{ "name": "", "charts": charts }],
    })
}

/// 酷狗榜单曲目:`GET api/v3/rank/song`。该接口给 filename("歌手 - 歌名")
/// + hash + album_id,没有结构化歌名歌手,复用 song_from_kugou_file_item 拆分
/// (TS 默认 fallbackArtist = '')。song 接口不返回榜单名,由 chart_songs
/// 用目录缓存的名称回填。
async fn kugou_chart_songs(chart_id: &str) -> HttpResult<Value> {
    let url = format!(
        "http://mobilecdnbj.kugou.com/api/v3/rank/song?version=9108&plat=0&pagesize=100&page=1&rankid={}",
        http::form_urlencode(chart_id)
    );
    let json = kg_get_json(&url).await?;
    let empty = Vec::new();
    let info = json
        .pointer("/data/info")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let songs: Vec<Value> = info
        .iter()
        .filter_map(|it| kugou_search::song_from_kugou_file_item(it, ""))
        .collect();
    let total_declared = json
        .pointer("/data/total")
        .map(js_number)
        .filter(|n| !n.is_nan() && *n > 0.0)
        .map(|n| n as i64);
    let total = total_declared.unwrap_or(songs.len() as i64);
    Ok(json!({
        "id": chart_id,
        "name": "",
        "platform": "kugou",
        "songs": songs,
        "total": total,
    }))
}
