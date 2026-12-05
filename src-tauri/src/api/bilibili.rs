//! Bilibili API 客户端 P1 播放核心(精确移植 `src/main/api/bilibili.ts` 的
//! cookie 状态 / wbi 搜索 / 播放地址解析部分)。
//!
//! 未移植(P2/P3):charts、QR 登录、评论、观看上报等。
//! 与 TS 的差异:TS `fetch` 对非 2xx 仍解析响应体,而共用 HTTP 层 `http::http_get_text`
//! 对非 2xx 直接报错——B 站这些接口正常路径都是 200 + JSON code,行为一致。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use reqwest::header::{HeaderMap, HeaderValue, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult};
use super::wbi;

// ============ cookie 状态(TS bilibili.ts 14-51) ============

/// 用户 cookie(登录后设置);TS `export let biliCookie` 的模块态。
static BILI_COOKIE: OnceLock<Mutex<String>> = OnceLock::new();
/// TS `deviceCookieReady`:cookie 变更后需重新补齐设备字段。
static DEVICE_COOKIE_READY: OnceLock<Mutex<bool>> = OnceLock::new();

fn bili_cookie_cell() -> &'static Mutex<String> {
    BILI_COOKIE.get_or_init(|| Mutex::new(String::new()))
}

fn device_ready_cell() -> &'static Mutex<bool> {
    DEVICE_COOKIE_READY.get_or_init(|| Mutex::new(false))
}

/// TS setBiliCookie:整体替换 cookie;设备字段需重新补齐。
/// (TS 的 cookieSaver 持久化回调由 ipc 层接 store,Rust 侧接线时再挂。)
pub fn set_cookie(c: &str) {
    *bili_cookie_cell().lock().unwrap_or_else(|e| e.into_inner()) = c.to_string();
    *device_ready_cell().lock().unwrap_or_else(|e| e.into_inner()) = false;
}

pub fn get_cookie() -> String {
    bili_cookie_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// TS collectSetCookie(bilibili.ts 690-697):每条 Set-Cookie 取 `;` 前第一段,
/// 含 `=` 的拼成 `"a=1; b=2"`。
pub fn collect_set_cookie(set_cookies: &[String]) -> String {
    set_cookies
        .iter()
        .map(|c| c.split(';').next().unwrap_or("").to_string())
        .filter(|c| c.contains('='))
        .collect::<Vec<_>>()
        .join("; ")
}

/// TS mergeCookieStrings(bilibili.ts 699-708):按名字合并,后者覆盖,
/// 保持首次出现的顺序(TS Map 语义)。
pub fn merge_cookie_strings(a: &str, b: &str) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, String> = HashMap::new();
    for part in a.split(';').chain(b.split(';')) {
        let t = part.trim();
        if !t.contains('=') {
            continue;
        }
        let idx = t.find('=').expect("contains '=' was checked");
        let key = t[..idx].to_string();
        let value = t[idx + 1..].to_string();
        if !map.contains_key(&key) {
            order.push(key.clone());
        }
        map.insert(key, value);
    }
    order
        .iter()
        .map(|k| format!("{}={}", k, map[k]))
        .collect::<Vec<_>>()
        .join("; ")
}

/// TS ensureBiliDeviceCookies(bilibili.ts 35-51):登录轮询只收集账号 cookie,
/// 缺设备字段(buvid3/buvid4/b_nut 等)的请求会被网页接口风控。
/// 访问主站抓 Set-Cookie 合并进 biliCookie,进程内只做一次;失败复位标记下次重试。
pub async fn ensure_device_cookie() {
    let already_ready = {
        let mut ready = device_ready_cell().lock().unwrap_or_else(|e| e.into_inner());
        if *ready {
            true
        } else {
            *ready = true;
            false
        }
    };
    if already_ready {
        return;
    }
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://www.bilibili.com/"));
    match http::http_get_text("https://www.bilibili.com/", &headers).await {
        Ok(resp) => {
            let collected = collect_set_cookie(&resp.set_cookies);
            if !collected.is_empty() {
                let mut current = bili_cookie_cell()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *current = merge_cookie_strings(&current, &collected);
            }
        }
        Err(e) => {
            eprintln!("[Bilibili] device cookie fetch failed, will retry: {e}");
            *device_ready_cell().lock().unwrap_or_else(|e| e.into_inner()) = false;
        }
    }
}

// ============ 请求助手(TS baseHeaders / getJson / wbiGetJson) ============

/// TS baseHeaders(bilibili.ts 53-61):UA/Referer/Origin,extra 覆盖同名头。
fn base_headers(extra: Option<&HeaderMap>) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    h.insert(REFERER, HeaderValue::from_static("https://www.bilibili.com/"));
    h.insert(ORIGIN, HeaderValue::from_static("https://www.bilibili.com"));
    if let Some(extra) = extra {
        for (k, v) in extra.iter() {
            h.insert(k.clone(), v.clone());
        }
    }
    h
}

/// TS getJson(bilibili.ts 63-75):补设备 cookie → 带 cookie 的 GET → JSON 解析,
/// 解析失败报 `B站响应解析失败 HTTP <status>`。
async fn get_json(url: &str, extra: Option<&HeaderMap>) -> HttpResult<Value> {
    ensure_device_cookie().await;
    let mut headers = base_headers(extra);
    let cookie = get_cookie();
    if !cookie.is_empty() && !headers.contains_key(COOKIE) {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.insert(COOKIE, value);
        }
    }
    let resp = http::http_get_text(url, &headers).await?;
    serde_json::from_str(&resp.text)
        .map_err(|_| HttpError(format!("B站响应解析失败 HTTP {}", resp.status)))
}

/// TS wbiGetJson(bilibili.ts 81-94):签名 → GET;仅当服务端判定签名失效
/// (-403/-352)时强制刷新密钥并重试一次。
pub async fn wbi_get(
    build_url: impl Fn(&[(String, String)]) -> String,
    params: &[(String, String)],
    extra: Option<&HeaderMap>,
) -> HttpResult<Value> {
    let signed = wbi::wbi_sign(params).await?;
    let mut json = get_json(&build_url(&signed.pairs), extra).await?;
    let code = json.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code == -403 || code == -352 {
        wbi::refresh_wbi_key().await?;
        let retry = wbi::wbi_sign(params).await?;
        json = get_json(&build_url(&retry.pairs), extra).await?;
    }
    Ok(json)
}

// ============ 搜索(TS searchVideos 129-167) ============

/// wbi 签名搜索,返回完整 JSON(调用方自行取 `data.result`)。
pub async fn search(keyword: &str, page: u32, order: &str) -> HttpResult<Value> {
    let params: Vec<(String, String)> = vec![
        ("search_type".to_string(), "video".to_string()),
        ("keyword".to_string(), keyword.to_string()),
        ("page".to_string(), page.to_string()),
        ("page_size".to_string(), "20".to_string()),
        ("platform".to_string(), "pc".to_string()),
        ("web_location".to_string(), "1430654".to_string()),
        ("order".to_string(), order.to_string()),
    ];
    let mut extra = HeaderMap::new();
    let referer = format!(
        "https://search.bilibili.com/video?keyword={}",
        wbi::ts_encode_component(keyword)
    );
    extra.insert(REFERER, HeaderValue::from_str(&referer).unwrap_or(HeaderValue::from_static("https://search.bilibili.com")));
    extra.insert(ORIGIN, HeaderValue::from_static("https://search.bilibili.com"));
    wbi_get(
        |q| {
            format!(
                "https://api.bilibili.com/x/web-interface/wbi/search/type?{}",
                wbi::build_query(q)
            )
        },
        &params,
        Some(&extra),
    )
    .await
}

// ============ 视频信息 / 分P(TS getVideoPages 199-219,cid 查找路径) ============

#[derive(Debug, Clone, serde::Serialize)]
pub struct BiliPage {
    pub cid: i64,
    pub page: i64,
    pub part: String,
    pub duration: i64,
}

/// 分P 列表(code != 0 或 data 非数组时返回空)。
pub async fn get_video_pages(bvid: &str) -> HttpResult<Vec<BiliPage>> {
    let json = get_json(
        &format!("https://api.bilibili.com/x/player/pagelist?bvid={bvid}"),
        None,
    )
    .await?;
    let is_ok = json.get("code").and_then(Value::as_i64) == Some(0)
        && json.get("data").is_some_and(Value::is_array);
    if !is_ok {
        return Ok(Vec::new());
    }
    Ok(json["data"]
        .as_array()
        .expect("is_array was checked")
        .iter()
        .map(|p| BiliPage {
            cid: p.get("cid").and_then(Value::as_i64).unwrap_or(0),
            page: p.get("page").and_then(Value::as_i64).unwrap_or(0),
            part: p.get("part").and_then(Value::as_str).unwrap_or("").to_string(),
            duration: p.get("duration").and_then(Value::as_i64).unwrap_or(0),
        })
        .collect())
}

/// 第 page 页的 cid(越界回退第 1 页,无则 0)。
pub async fn get_cid_for_page(bvid: &str, page: u32) -> HttpResult<i64> {
    let pages = get_video_pages(bvid).await?;
    let idx = if page >= 1 { (page as usize) - 1 } else { 0 };
    Ok(pages
        .get(idx)
        .or_else(|| pages.first())
        .map(|p| p.cid)
        .unwrap_or(0))
}

// ============ 播放地址(TS 259-394) ============

/// TS DashAudio(bilibili.ts 261-266)。
#[derive(Debug, Clone, PartialEq)]
pub struct DashAudio {
    pub id: i64,
    pub base_url: String,
    pub bandwidth: i64,
    pub size: i64,
}

/// TS AUDIO_ID_PRIORITY(bilibili.ts 292):dash.audio 取优顺序
/// 30280(320k) > 30232(132k) > 30216(64k)。
pub const AUDIO_ID_PRIORITY: [i64; 3] = [30280, 30232, 30216];

/// TS dashAudioQuality(bilibili.ts 269-284):quality id → 描述。
pub fn dash_audio_quality(id: i64) -> String {
    match id {
        30251 => "Hi-Res 无损".to_string(),
        30250 => "杜比全景声".to_string(),
        30280 => "320k".to_string(),
        30232 => "132k".to_string(),
        30216 => "64k".to_string(),
        _ => id.to_string(),
    }
}

/// TS pickBestDashAudio(bilibili.ts 295-311)纯函数移植:
/// 过滤有 `baseUrl`/`base_url` 的项,按 (优先级升序, bandwidth 降序) 稳定排序取首。
/// 为什么不能直接取第一条:接口返回顺序没有任何保证,曾出现低码率排在首位的情况;
/// 同一档位再按 bandwidth 降序兜一层。
pub fn pick_best_dash_audio(audios: &[Value]) -> Option<DashAudio> {
    let usable: Vec<&Value> = audios
        .iter()
        .filter(|a| {
            let has = |key: &str| {
                a.get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            };
            has("baseUrl") || has("base_url")
        })
        .collect();
    if usable.is_empty() {
        return None;
    }
    // TS rank:在 AUDIO_ID_PRIORITY 中的下标,不在表内(含 id 缺失)排到最后
    let mut sorted: Vec<&Value> = usable;
    sorted.sort_by_key(|a| {
        let id = a.get("id").and_then(Value::as_i64);
        let rank = id
            .and_then(|id| AUDIO_ID_PRIORITY.iter().position(|&x| x == id))
            .unwrap_or(AUDIO_ID_PRIORITY.len());
        // TS `?? 0`:bandwidth 缺失/非数值按 0;键取负实现降序(stable sort 保原序)
        let bandwidth = a.get("bandwidth").and_then(Value::as_i64).unwrap_or(0);
        (rank, -bandwidth)
    });
    let best = sorted[0];
    Some(DashAudio {
        id: best.get("id").and_then(Value::as_i64).unwrap_or(0),
        base_url: best
            .get("baseUrl")
            .and_then(Value::as_str)
            .or_else(|| best.get("base_url").and_then(Value::as_str))
            .unwrap_or("")
            .to_string(),
        bandwidth: best.get("bandwidth").and_then(Value::as_i64).unwrap_or(0),
        size: best.get("size").and_then(Value::as_i64).unwrap_or(0),
    })
}

/// TS fetchPlayUrl 的返回(bilibili.ts 355):dash 取优结果或 durl(整段 MP4)。
struct PlayUrlParts {
    dash_audio: Option<DashAudio>,
    durl: Option<String>,
}

/// TS fetchPlayUrl(bilibili.ts 351-373):wbi 签名的 playurl;失败返回 None 并继续兜底链。
async fn fetch_play_url(bvid: &str, cid: i64, fnval: &str) -> Option<PlayUrlParts> {
    let params: Vec<(String, String)> = vec![
        ("bvid".to_string(), bvid.to_string()),
        ("cid".to_string(), cid.to_string()),
        ("qn".to_string(), "80".to_string()),
        ("fnval".to_string(), fnval.to_string()),
        ("fourk".to_string(), "1".to_string()),
        ("fnver".to_string(), "0".to_string()),
    ];
    let mut extra = HeaderMap::new();
    let referer = format!("https://www.bilibili.com/video/{bvid}");
    extra.insert(
        REFERER,
        HeaderValue::from_str(&referer).unwrap_or(HeaderValue::from_static("https://www.bilibili.com/")),
    );
    let json = match wbi_get(
        |q| {
            format!(
                "https://api.bilibili.com/x/player/wbi/playurl?{}",
                wbi::build_query(q)
            )
        },
        &params,
        Some(&extra),
    )
    .await
    {
        Ok(json) => json,
        Err(e) => {
            eprintln!("[Bilibili] playurl error {e}");
            return None;
        }
    };
    if json.get("code").and_then(Value::as_i64) != Some(0)
        || json.get("data").is_none_or(Value::is_null)
    {
        return None;
    }
    let data = &json["data"];
    let dash_audio = data
        .get("dash")
        .and_then(|d| d.get("audio"))
        .and_then(Value::as_array)
        .and_then(|audios| pick_best_dash_audio(audios));
    let durl = data
        .get("durl")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|d| {
                d.get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
        });
    Some(PlayUrlParts { dash_audio, durl })
}

/// TS fetchHtml5Url(bilibili.ts 375-394):非 wbi 的 html5 整段 MP4 兜底
/// (不走 getJson:无 cookie 头、不触发设备 cookie 补齐)。
async fn fetch_html5_url(bvid: &str, cid: i64) -> Option<String> {
    let qs: Vec<(String, String)> = vec![
        ("bvid".to_string(), bvid.to_string()),
        ("cid".to_string(), cid.to_string()),
        ("qn".to_string(), "64".to_string()),
        ("fnval".to_string(), "0".to_string()),
        ("platform".to_string(), "html5".to_string()),
        ("high_quality".to_string(), "1".to_string()),
    ];
    // TS URLSearchParams(空格→+);实际取值(bvid/cid/常量)不含空格,与 %20 编码等价
    let query = qs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                http::form_urlencode(k),
                http::form_urlencode(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    let mut extra = HeaderMap::new();
    extra.insert(
        REFERER,
        HeaderValue::from_str(&format!("https://www.bilibili.com/video/{bvid}"))
            .unwrap_or(HeaderValue::from_static("https://www.bilibili.com/")),
    );
    let headers = base_headers(Some(&extra));
    let url = format!("https://api.bilibili.com/x/player/playurl?{query}");
    let resp = http::http_get_text(&url, &headers).await.ok()?;
    let json: Value = serde_json::from_str(&resp.text).ok()?;
    if json.get("code").and_then(Value::as_i64) != Some(0) || json.get("data").is_none() {
        return None;
    }
    json["data"]
        .get("durl")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|d| {
                d.get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
        })
}

/// TS resolvePlayUrl(bilibili.ts 323-349):fnval 80 → 16 → html5 兜底链。
///
/// `has_video` 是唯一可信的容器判据:`durl`(老接口 / html5 兜底)拿到的是整段 MP4
/// (视频轨+音频轨),只有 dash 音频才是纯音频。返回 JSON:
/// `{ url, fragmented, quality, quality_id?, has_video, bvid, cid }`。
/// `cid` 传 None 时走分P查找路径(取第 1 页 cid,见 TS getCidForPage)。
pub async fn resolve_play_url(bvid: &str, cid: Option<i64>, prefer_html5: bool) -> HttpResult<Value> {
    let cid = match cid {
        Some(cid) => cid,
        None => get_cid_for_page(bvid, 1).await?,
    };
    let decision = |url: &str, fragmented: bool, quality: &str, quality_id: Option<i64>, has_video: bool| {
        let mut obj = json!({
            "url": url,
            "fragmented": fragmented,
            "quality": quality,
            "has_video": has_video,
            "bvid": bvid,
            "cid": cid,
        });
        if let Some(qid) = quality_id {
            obj["quality_id"] = json!(qid);
        }
        obj
    };
    // html5 完整 mp4(兼容性最好,但体积最大:带视频轨)
    if prefer_html5 {
        if let Some(url) = fetch_html5_url(bvid, cid).await {
            return Ok(decision(&url, false, "标准 128k", None, true));
        }
    }
    // DASH 纯音频 fnval=80 → 16 → html5 兜底
    for fnval in ["80", "16"] {
        let Some(parts) = fetch_play_url(bvid, cid, fnval).await else {
            continue;
        };
        if let Some(audio) = &parts.dash_audio {
            return Ok(decision(
                &audio.base_url,
                true,
                &dash_audio_quality(audio.id),
                Some(audio.id),
                false,
            ));
        }
        // 没有 dash 音频却给了 durl:这是整段 MP4,必须让上层知道它有视频轨
        if let Some(durl) = &parts.durl {
            return Ok(decision(durl, false, "标准", None, true));
        }
    }
    if let Some(url) = fetch_html5_url(bvid, cid).await {
        return Ok(decision(&url, false, "标准 128k", None, true));
    }
    Err(HttpError(format!("无法获取播放地址 {bvid} (cid {cid})")))
}

// ============ 搜索归一化(TS searchVideos 129-165 + songFromVideo 105-124) ============

/// TS bilibili.ts 96-99:`songId.replace(/_p\d+$/, '')`——从歌曲 id 取 bvid。
pub fn bvid_from_song_id(song_id: &str) -> String {
    if let Some(idx) = song_id.rfind("_p") {
        let tail = &song_id[idx + 2..];
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            return song_id[..idx].to_string();
        }
    }
    song_id.to_string()
}

/// TS bilibili.ts 100-103:`_p(\d+)$` → 页码,缺省 1。
pub fn page_from_song_id(song_id: &str) -> u32 {
    if let Some(idx) = song_id.rfind("_p") {
        let tail = &song_id[idx + 2..];
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            return tail.parse().unwrap_or(1);
        }
    }
    1
}

/// TS `parseDuration`:"H:MM:SS"/"M:SS"/秒数 → 秒。
fn parse_duration_str(d: &str) -> i64 {
    let parts: Vec<i64> = d
        .split(':')
        .map(|p| p.trim().parse::<i64>().unwrap_or(0))
        .collect();
    match parts.len() {
        3 => parts[0] * 3600 + parts[1] * 60 + parts[2],
        2 => parts[0] * 60 + parts[1],
        _ => parts.first().copied().unwrap_or(0),
    }
}

/// TS `songFromVideo`:搜索/排行原始项 → 统一 Song 形状。
pub fn song_from_video(
    bvid: &str,
    title: &str,
    author: &str,
    cover_url: &str,
    duration: i64,
    page: u32,
) -> Value {
    let strip_html = |s: &str| -> String {
        let mut out = String::new();
        let mut in_tag = false;
        for ch in s.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => out.push(c),
                _ => {}
            }
        }
        out
    };
    let id = if page > 1 {
        format!("{bvid}_p{page}")
    } else {
        bvid.to_string()
    };
    let cover = if cover_url.starts_with("//") {
        format!("https:{cover_url}")
    } else {
        cover_url.to_string()
    };
    serde_json::json!({
        "id": id,
        "title": strip_html(title),
        "artist": if author.is_empty() { "未知".to_string() } else { author.to_string() },
        "coverUrl": if cover.is_empty() { Value::Null } else { Value::String(cover) },
        "duration": duration,
        "source": "BILIBILI",
        "bvid": bvid,
        "page": page,
        "addedAt": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
    })
}

/// TS `searchVideos`:wbi 搜索(type=video)→ Song[](过滤无 bvid 项;出错返回 [])。
pub async fn search_videos(keyword: &str, page: u32, order: &str) -> HttpResult<Value> {
    let json = search(keyword, page, order).await?;
    let result = json
        .pointer("/data/result")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let songs: Vec<Value> = result
        .iter()
        .filter(|it| it.get("bvid").and_then(Value::as_str).map(|b| !b.is_empty()).unwrap_or(false))
        .map(|it| {
            song_from_video(
                it.get("bvid").and_then(Value::as_str).unwrap_or(""),
                it.get("title").and_then(Value::as_str).unwrap_or(""),
                it.get("author").and_then(Value::as_str).unwrap_or("未知"),
                it.get("pic").and_then(Value::as_str).unwrap_or(""),
                parse_duration_str(it.get("duration").and_then(Value::as_str).unwrap_or("0:00")),
                1,
            )
        })
        .collect();
    Ok(Value::Array(songs))
}

// ============ 联想词(TS fetchSuggestions 178-195) ============

/// TS `String.prototype.replace(/<[^>]*>/g, '')`:剥掉 HTML 标签。
/// 与正则语义一致:从 `<` 剥到其后第一个 `>`;若 `>` 不存在则该 `<` 起的尾巴保留。
/// (`<`/`>` 为 ASCII,多字节 UTF-8 的后续字节恒 >= 0x80,按字节扫描不会切断字符)
fn strip_html_tags(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<' {
            // find '>' in b[i+1..]
            let mut j = i + 1;
            while j < b.len() && b[j] != b'>' {
                j += 1;
            }
            if j < b.len() {
                i = j + 1;
                continue;
            }
        }
        let start = i;
        i += 1;
        while i < b.len() && (b[i] & 0xC0) == 0x80 {
            i += 1;
        }
        out.push_str(&s[start..i]);
    }
    out
}

/// TS fetchSuggestions(bilibili.ts 178-195):搜索联想词,返回 string[](JSON 数组)。
/// TS 整体 try/catch,网络/解析失败返回 [] —— 这里同样折返回空数组,不报 Err。
pub async fn fetch_suggestions(keyword: &str) -> HttpResult<Value> {
    let url = format!(
        "https://s.search.bilibili.com/main/suggest?term={}&main_ver=v1",
        wbi::ts_encode_component(keyword)
    );
    // TS fetch(baseHeaders()):UA/Referer/Origin,不带 cookie
    let headers = base_headers(None);
    let json: Value = match http::http_get_text(&url, &headers).await {
        Ok(resp) => serde_json::from_str(&resp.text).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    // 接口现返回 { result: { tag: [...] } },兼容旧的纯数组结构
    let raw = match json.get("result") {
        Some(v) if v.is_array() => v.clone(),
        Some(v) => v.get("tag").cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let items = raw.as_array().cloned().unwrap_or_default();
    Ok(Value::Array(
        items
            .iter()
            .map(|it| strip_html_tags(it.get("value").and_then(Value::as_str).unwrap_or("")))
            .filter(|s| !s.trim().is_empty())
            .map(Value::String)
            .collect(),
    ))
}

// ============ 视频详情 aid(TS getVideoDetail 232-267 + aidOfBvid 813-822) ============

/// TS commentAidCache:评论翻页每页都需要 oid,避免每页都打一次 view 接口。
static COMMENT_AID_CACHE: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();

fn comment_aid_cache_cell() -> &'static Mutex<HashMap<String, i64>> {
    COMMENT_AID_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// TS getVideoDetail 仅取评论路径所需部分(code != 0 / data 缺失 / 网络失败 → None;
/// TS 内部 catch 返回 null,这里同样折返回 None 而非 Err)。
pub async fn get_video_detail_data(bvid: &str) -> Option<Value> {
    let json = get_json(
        &format!("https://api.bilibili.com/x/web-interface/view?bvid={bvid}"),
        None,
    )
    .await
    .ok()?;
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    let data = json.get("data")?;
    if data.is_null() {
        None
    } else {
        Some(data.clone())
    }
}

/// TS aidOfBvid(bilibili.ts 815-822):aid 缓存 + view 接口;失败返回 0。
async fn aid_of_bvid(bvid: &str) -> i64 {
    let hit = {
        let cache = comment_aid_cache_cell()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.get(bvid).copied().unwrap_or(0)
    };
    if hit > 0 {
        return hit;
    }
    let Some(data) = get_video_detail_data(bvid).await else {
        return 0;
    };
    let aid = data.get("aid").and_then(Value::as_i64).unwrap_or(0);
    if aid > 0 {
        comment_aid_cache_cell()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(bvid.to_string(), aid);
    }
    aid
}

// ============ 评论(TS getVideoComments 824-961,App gRPC 主路径 + Web 兜底) ============

/// 空评论页(各兜底路径的 `{ total: 0, hasMore: false, comments: [] }`)。
fn empty_comments() -> Value {
    json!({ "total": 0, "hasMore": false, "comments": [] })
}

/// Web 接口 ReplyInfo → CommentItem(TS legacy/ByTime 共用的 replies 映射)。
/// (rpid 走 serde_json 精确整数转字符串;TS `String(Number)` 对 >2^53 的大 rpid 有精度
/// 损失,id 仅作不透明键使用,无功能差异)
fn reply_to_comment(r: &Value) -> Value {
    let id = match r.get("rpid") {
        Some(v @ (Value::Number(_) | Value::String(_))) => v.to_string(),
        _ => "0".to_string(),
    };
    json!({
        "id": id,
        "user": r.pointer("/member/uname").and_then(Value::as_str).unwrap_or(""),
        "avatar": r.pointer("/member/avatar").and_then(Value::as_str).unwrap_or(""),
        "content": r.pointer("/content/message").and_then(Value::as_str).unwrap_or(""),
        // B站 ctime 是 Unix 秒,统一乘 1000 转毫秒(与网易云评论时间单位一致)
        "time": r.get("ctime").and_then(Value::as_i64).unwrap_or(0) * 1000,
        "likes": r.get("like").and_then(Value::as_i64).unwrap_or(0),
    })
}

/// TS grpcReplyCursors:gRPC 数值游标(按 bvid+order 记忆;offset=0 表示从头取)。
/// 值为游标十进制字符串或 "END"。
static GRPC_REPLY_CURSORS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn grpc_reply_cursors_cell() -> &'static Mutex<HashMap<String, String>> {
    GRPC_REPLY_CURSORS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// TS getVideoComments(bilibili.ts 827-867):主路径 App gRPC——匿名可拿全量评论,
/// "时间排序"不再被服务端降级为 3 条;失败兜底 Web 接口
/// (热度=legacy sort=2 每页 20;时间=wbi/main,匿名仅 3 条)。
///
/// 返回 ipc.ts `api:comments` 消费的形状:
/// `{ total, hasMore, comments: [{ id, user, avatar, content, time, likes }] }`
///
/// `bvid` 视频BV号;`offset` 已加载条数(0=第一页);`order` "hot"=综合热度 / "time"=按时间。
pub async fn get_video_comments(bvid: &str, offset: i64, order: &str) -> HttpResult<Value> {
    // 主路径:App gRPC——匿名可拿全量评论
    let aid = aid_of_bvid(bvid).await;
    if aid > 0 {
        let key = format!("{bvid}|{order}");
        let mut next: u64 = 0;
        if offset > 0 {
            let stored = grpc_reply_cursors_cell()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .cloned();
            match stored {
                None => {
                    return Ok(empty_comments());
                }
                Some(ref s) if s == "END" => return Ok(empty_comments()),
                Some(s) => next = s.parse().unwrap_or(0),
            }
        }
        let mode: u64 = if order == "time" { 2 } else { 3 };
        match bilibili_grpc::fetch_reply_main(
            aid as u64,
            mode,
            next,
            &bilibili_grpc::get_grpc_buvid(),
        )
        .await
        {
            Ok(page) => {
                if page.is_end || page.replies.is_empty() {
                    grpc_reply_cursors_cell()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key.clone(), "END".to_string());
                } else {
                    grpc_reply_cursors_cell()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key.clone(), page.next.to_string());
                }
                let comments: Vec<Value> = page
                    .replies
                    .iter()
                    .map(|r| {
                        json!({
                            "id": r.id,
                            "user": r.user,
                            "avatar": r.avatar,
                            "content": r.content,
                            // gRPC ctime 是 Unix 秒,统一乘 1000 转毫秒(与网易云评论时间单位一致)
                            "time": (r.time * 1000) as i64,
                            "likes": r.likes,
                        })
                    })
                    .collect();
                return Ok(json!({
                    "total": page.total,
                    "hasMore": !page.is_end && !comments.is_empty(),
                    "comments": comments,
                }));
            }
            Err(e) => {
                grpc_reply_cursors_cell()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                eprintln!("[Bilibili] grpc comments failed, fallback to web api: {e}");
            }
        }
    }
    // 兜底:Web 接口(热度=legacy sort=2 每页20;时间=wbi/main,匿名仅 3 条)
    if order == "time" {
        get_video_comments_by_time(bvid, offset).await
    } else {
        get_video_comments_legacy(bvid, offset).await
    }
}

/// 热度评论兜底:legacy /x/v2/reply sort=2(匿名每页 20 条)。(TS getVideoCommentsLegacy)
async fn get_video_comments_legacy(bvid: &str, offset: i64) -> HttpResult<Value> {
    match get_video_comments_legacy_inner(bvid, offset).await {
        Ok(v) => Ok(v),
        Err(e) => {
            eprintln!("[Bilibili] comments error {e}");
            Ok(empty_comments())
        }
    }
}

async fn get_video_comments_legacy_inner(bvid: &str, offset: i64) -> HttpResult<Value> {
    let Some(detail) = get_video_detail_data(bvid).await else {
        return Ok(empty_comments());
    };
    let aid = detail.get("aid").and_then(Value::as_i64).unwrap_or(0);
    // Math.max(1, Math.floor(offset / 20) + 1)
    let page = (offset / 20 + 1).max(1);
    let json = get_json(
        &format!("https://api.bilibili.com/x/v2/reply?type=1&oid={aid}&pn={page}&ps=20&sort=2"),
        None,
    )
    .await?;
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        return Ok(empty_comments());
    }
    let d = json.get("data").cloned().unwrap_or(Value::Null);
    let replies = d
        .get("replies")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // total = d.page?.count ?? replies.length
    let total = d
        .pointer("/page/count")
        .and_then(Value::as_i64)
        .unwrap_or(replies.len() as i64);
    let cmts: Vec<Value> = replies.iter().map(reply_to_comment).collect();
    let has_more = (offset + cmts.len() as i64) < total;
    let mut obj = serde_json::Map::new();
    obj.insert("total".to_string(), Value::from(total));
    obj.insert("hasMore".to_string(), Value::from(has_more));
    obj.insert("comments".to_string(), Value::Array(cmts));
    Ok(Value::Object(obj))
}

/// x/v2/reply/wbi/main 的按时间分页游标(存 pagination_reply.offset;offset=0 开新页时覆盖)。
static TIME_REPLY_CURSORS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn time_reply_cursors_cell() -> &'static Mutex<HashMap<String, String>> {
    TIME_REPLY_CURSORS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 按时间排序的评论:x/v2/reply/wbi/main,WBI 签名,mode=2=最新评论(实测 ctime 严格倒序;
/// legacy 端点的 sort=0 实测恒返回空)。参数与网页端发起的请求逐项一致
/// (无 ps/next,恒带 pagination_str/seek_rpid/web_location/locate-json)。
/// 分页用 cursor.pagination_reply.offset(与手机端一致)。
/// 注意:匿名访问服务端降级为"最新3条 + is_end=true"(浏览器满指纹 cookie 实测同样如此),
/// 登录(B站扫码)后应返回完整分页——降级结果如实返回,由 UI 提示登录。
/// (TS getVideoCommentsByTime)
async fn get_video_comments_by_time(bvid: &str, offset: i64) -> HttpResult<Value> {
    match get_video_comments_by_time_inner(bvid, offset).await {
        Ok(v) => Ok(v),
        Err(e) => {
            eprintln!("[Bilibili] time comments error {e}");
            Ok(empty_comments())
        }
    }
}

async fn get_video_comments_by_time_inner(bvid: &str, offset: i64) -> HttpResult<Value> {
    let Some(detail) = get_video_detail_data(bvid).await else {
        return Ok(empty_comments());
    };
    let aid = detail.get("aid").and_then(Value::as_i64).unwrap_or(0);
    let mut pagination_offset = String::new();
    if offset > 0 {
        let stored = time_reply_cursors_cell()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(bvid)
            .cloned();
        match stored {
            None => {
                return Ok(empty_comments());
            }
            Some(ref s) if s == "END" => return Ok(empty_comments()),
            Some(s) => pagination_offset = s,
        }
    }
    let params: Vec<(String, String)> = vec![
        ("oid".to_string(), aid.to_string()),
        ("type".to_string(), "1".to_string()),
        ("mode".to_string(), "2".to_string()),
        // JSON.stringify({ offset: paginationOffset })
        (
            "pagination_str".to_string(),
            json!({ "offset": pagination_offset }).to_string(),
        ),
        ("plat".to_string(), "1".to_string()),
        ("seek_rpid".to_string(), String::new()),
        ("web_location".to_string(), "1315875".to_string()),
        (
            "x-bili-locale-json".to_string(),
            "{\"c_locale\":{\"language\":\"zh\",\"script\":\"Hans\"},\"always_translate\":false}"
                .to_string(),
        ),
    ];
    let json = wbi_get(
        |q| {
            format!(
                "https://api.bilibili.com/x/v2/reply/wbi/main?{}",
                wbi::build_query(q)
            )
        },
        &params,
        None,
    )
    .await?;
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        return Ok(empty_comments());
    }
    let d = json.get("data").cloned().unwrap_or(Value::Null);
    let replies = d
        .get("replies")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cursor = d.get("cursor").cloned().unwrap_or(Value::Null);
    // TS: cursor.pagination_reply && cursor.pagination_reply.offset
    //     ? String(cursor.pagination_reply.offset) : ''
    let next_offset = cursor
        .pointer("/pagination_reply/offset")
        .filter(|v| !v.is_null())
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let is_end = cursor.get("is_end").and_then(Value::as_bool) == Some(true)
        || replies.is_empty()
        || next_offset.is_empty();
    if is_end {
        time_reply_cursors_cell()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(bvid.to_string(), "END".to_string());
    } else {
        time_reply_cursors_cell()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(bvid.to_string(), next_offset);
    }
    let comments: Vec<Value> = replies.iter().map(reply_to_comment).collect();
    let total = cursor.get("all_count").and_then(Value::as_i64).unwrap_or(0);
    Ok(json!({
        "total": total,
        "hasMore": !is_end,
        "comments": comments,
    }))
}

// ============ 字幕(TS getVideoSubtitles 405-423 / fetchSubtitleContent 430-452) ============

/// 字幕轨道列表(x/player/wbi/v2,WBI 签名)。
/// 返回 `data.subtitle.subtitles` 原始数组(id/lan/lan_doc/subtitle_url/type 等);
/// code != 0 或网络失败返回空数组(TS catch → [])。
/// (TS 可选 aid 参数本端口未暴露:调用方仅传 bvid+cid,等价 aid 缺省)
pub async fn get_video_subtitles(bvid: &str, cid: i64) -> HttpResult<Value> {
    match get_video_subtitles_inner(bvid, cid).await {
        Ok(v) => Ok(v),
        Err(e) => {
            eprintln!("[Bilibili] subtitles error {e}");
            Ok(json!([]))
        }
    }
}

async fn get_video_subtitles_inner(bvid: &str, cid: i64) -> HttpResult<Value> {
    let params: Vec<(String, String)> = vec![
        ("bvid".to_string(), bvid.to_string()),
        ("cid".to_string(), cid.to_string()),
    ];
    let json = wbi_get(
        |q| {
            format!(
                "https://api.bilibili.com/x/player/wbi/v2?{}",
                wbi::build_query(q)
            )
        },
        &params,
        None,
    )
    .await?;
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        return Ok(json!([]));
    }
    Ok(json
        .pointer("/data/subtitle/subtitles")
        .filter(|v| v.is_array())
        .cloned()
        .unwrap_or_else(|| json!([])))
}

/// 字幕 JSON → 歌词行 `[{ timeMs, text }]`(lyrics.ts fetchSubtitleContent 消费的形状:
/// 按 from*1000 取整为毫秒,content 去首尾空白,空文本行过滤)。
/// `subtitle_url` 支持 `//` 开头(补 https:);解析/网络失败返回空数组(TS catch → [])。
pub async fn fetch_subtitle_content(subtitle_url: &str) -> HttpResult<Value> {
    match fetch_subtitle_content_inner(subtitle_url).await {
        Ok(v) => Ok(v),
        Err(e) => {
            eprintln!("[Bilibili] subtitle fetch error {e}");
            Ok(json!([]))
        }
    }
}

async fn fetch_subtitle_content_inner(subtitle_url: &str) -> HttpResult<Value> {
    let full = if subtitle_url.starts_with("//") {
        format!("https:{subtitle_url}")
    } else {
        subtitle_url.to_string()
    };
    // TS fetch(full, { headers: baseHeaders() }):不带 cookie
    let resp = http::http_get_text(&full, &base_headers(None)).await?;
    // TS: JSON.parse(text);arr = Array.isArray(parsed) ? parsed : (parsed.body ?? [])
    let parsed: Value = serde_json::from_str(&resp.text)
        .map_err(|_| HttpError("subtitle json parse failed".to_string()))?;
    let arr = if parsed.is_array() {
        parsed
    } else {
        parsed.get("body").cloned().unwrap_or(Value::Null)
    };
    let items = arr.as_array().cloned().unwrap_or_default();
    Ok(Value::Array(
        items
            .iter()
            .map(|item| {
                let from = item.get("from").and_then(Value::as_f64).unwrap_or(0.0);
                let text = item
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                json!({
                    // Math.round((item.from ?? 0) * 1000)
                    "timeMs": (from * 1000.0).round() as i64,
                    "text": text,
                })
            })
            .filter(|l| {
                l.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.is_empty())
            })
            .collect(),
    ))
}

// ============ App gRPC 评论模块(移植 src/main/api/bilibili-grpc.ts) ============
// 以 #[path] 挂载同级文件 src/api/bilibili_grpc.rs(不改动 api/mod.rs);
// 路径 `crate::api::bilibili::bilibili_grpc`。
#[path = "bilibili_grpc.rs"]
pub mod bilibili_grpc;

/// 注册给 lyrics 聚合层的 B站字幕 hook 实现:
/// 取 cid → 字幕轨道(中文优先/AI 其次)→ 抓字幕内容。
/// 返回 (行, "bilibili");任一环节失败 → None(歌词聚合继续走其它来源)。
pub fn bili_subtitle_hook(
    song: &Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Option<(Vec<Value>, &'static str)>> + Send>,
> {
    let song = song.clone();
    Box::pin(async move {
        let bvid_raw = song
            .get("bvid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| song.get("id").and_then(Value::as_str))?;
        let bvid = bvid_from_song_id(bvid_raw);
        let page = song
            .get("page")
            .and_then(Value::as_u64)
            .filter(|p| *p > 0)
            .map(|p| p as u32)
            .unwrap_or_else(|| page_from_song_id(bvid_raw));
        let cid = get_cid_for_page(&bvid, page).await.ok()?;
        if cid <= 0 {
            return None;
        }
        let subs = get_video_subtitles(&bvid, cid).await.ok()?;
        let empty: Vec<Value> = Vec::new();
        let list = subs.as_array().unwrap_or(&empty);
        // 优先中文字幕,其次 AI 字幕(type=1),再退第一条
        let pick = list
            .iter()
            .find(|s| {
                s.get("lan")
                    .and_then(Value::as_str)
                    .map(|l| l.starts_with("zh"))
                    .unwrap_or(false)
            })
            .or_else(|| list.iter().find(|s| s.get("type").and_then(Value::as_i64) == Some(1)))
            .or_else(|| list.first())?;
        let url = pick
            .get("subtitle_url")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())?;
        let lines = fetch_subtitle_content(url).await.ok()?;
        let arr = lines.as_array().cloned().unwrap_or_default();
        if arr.is_empty() {
            return None;
        }
        Some((arr, "bilibili"))
    })
}

// ============ 扫码登录(移植 src/main/api/bilibili.ts 710-780 的 QR 段) ============

/// TS `getLoginQRCode()`:passport 二维码生成接口。
/// 成功返回 `(url, qrcode_key)`;`code != 0` 或网络失败返回 `None`。
pub async fn get_login_qr_code() -> Option<(String, String)> {
    let headers = base_headers(None);
    let url =
        "https://passport.bilibili.com/x/passport-login/web/qrcode/generate?source=main-fe-header";
    let resp = match http::http_get_text(url, &headers).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[Bilibili] QR error: {e}");
            return None;
        }
    };
    let json: Value = match serde_json::from_str(&resp.text) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("[Bilibili] QR error: {e}");
            return None;
        }
    };
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    let url = json
        .pointer("/data/url")
        .and_then(Value::as_str)?
        .to_string();
    let key = json
        .pointer("/data/qrcode_key")
        .and_then(Value::as_str)?
        .to_string();
    Some((url, key))
}

/// 轮询结果(TS `QRLoginState` 的 Rust 形态)。
#[derive(Debug, Clone)]
pub struct QrLoginState {
    pub status: &'static str,
    pub message: String,
    /// 仅 `ok` 时有值:合并好的 cookie 串。
    pub cookie: Option<String>,
}

impl QrLoginState {
    fn simple(status: &'static str, message: &str) -> Self {
        Self {
            status,
            message: message.to_string(),
            cookie: None,
        }
    }
}

/// TS `pollLoginQR(key)`:
/// `data.code` 0=成功(收集 Set-Cookie + 跟随 SSO 跳转再收集)、86090=已扫、
/// 86101=等待、86038=过期,其余按 `状态: N` 报错。
///
/// 成功分支的 cookie 收集逻辑与 TS 逐条对应:
/// 1. 轮询响应自身的 Set-Cookie;
/// 2. 若响应带 `data.url`(SSO 跳转地址),GET 一次并收集其 Set-Cookie,与 1 合并;
/// 3. 若合并结果里仍没有 SESSDATA 而 sso url 的 query 里带 SESSDATA,
///    从 query 解析后合并(解码顺序与 TS 一致)。
pub async fn poll_login_qr(key: &str) -> QrLoginState {
    let headers = base_headers(None);
    let url = format!(
        "https://passport.bilibili.com/x/passport-login/web/qrcode/poll?qrcode_key={key}&source=main-fe-header"
    );
    let resp = match http::http_get_text(&url, &headers).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[Bilibili] QR poll error: {e}");
            return QrLoginState::simple("error", "网络错误");
        }
    };
    let json: Value = match serde_json::from_str(&resp.text) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("[Bilibili] QR poll error: {e}");
            return QrLoginState::simple("error", "网络错误");
        }
    };
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        let message = json
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("请求失败")
            .to_string();
        return QrLoginState::simple("error", &message);
    }
    let data = json.get("data").cloned().unwrap_or(Value::Null);
    let data_code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
    match data_code {
        0 => {
            let mut cookie = collect_set_cookie(&resp.set_cookies);
            let sso = data
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !sso.is_empty() {
                if let Ok(sso_resp) = http::http_get_text(&sso, &headers).await {
                    let c = collect_set_cookie(&sso_resp.set_cookies);
                    if !c.is_empty() {
                        cookie = merge_cookie_strings(&cookie, &c);
                    }
                }
            }
            if !cookie.contains("SESSDATA") && sso.contains("SESSDATA=") {
                let q = sso.split_once('?').map(|(_, q)| q).unwrap_or("");
                let extra = q
                    .split('&')
                    .filter(|kv| kv.contains('='))
                    .map(|kv| {
                        // TS: kv.split('=')[0] / kv.split('=')[1] —— 只取前两段
                        // (值里再含 '=' 会被丢弃;照抄以免与 TS 产出的 cookie 不一致)
                        let mut parts = kv.split('=');
                        let k = parts.next().unwrap_or("");
                        let v = parts.next().unwrap_or("");
                        // TS decodeURIComponent(此处是解码,不是编码)
                        format!("{}={}", percent_decode(k), percent_decode(v))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                cookie = merge_cookie_strings(&cookie, &extra);
            }
            QrLoginState {
                status: "ok",
                message: "登录成功".to_string(),
                cookie: Some(cookie),
            }
        }
        86090 => QrLoginState::simple("scanned", "已扫描,请在手机上确认"),
        86101 => QrLoginState::simple("waiting", "等待扫码..."),
        86038 => QrLoginState::simple("expired", "二维码已过期"),
        other => QrLoginState::simple("error", &format!("状态: {other}")),
    }
}

/// TS `getUserInfo()`:nav 接口(使用已设置的 cookie)。
/// 返回 `{uid,nickname,avatar}`;未登录/失败返回 `None`。
pub async fn get_user_info() -> Option<Value> {
    let mut headers = base_headers(None);
    let cookie = get_cookie();
    if !cookie.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.insert(COOKIE, value);
        }
    }
    let resp = http::http_get_text("https://api.bilibili.com/x/web-interface/nav", &headers)
        .await
        .ok()?;
    let json: Value = serde_json::from_str(&resp.text).ok()?;
    if json.get("code").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    let d = json.get("data")?;
    if d.get("isLogin").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(serde_json::json!({
        "uid": d.get("mid").and_then(Value::as_i64).unwrap_or(0),
        "nickname": d.get("uname").and_then(Value::as_str).unwrap_or(""),
        "avatar": d.get("face").and_then(Value::as_str).unwrap_or(""),
        "isLogin": true,
    }))
}

/// TS `parseBiliCookieString`(ipc.ts 178-217):解析粘贴的 B 站 cookie。
///
/// 支持裸值(`SESSDATA=x; bili_jct=y`)、多行、浏览器 JSON 片段(`[{name,value}]`
/// 或 `{name,value}`)。要求至少含 SESSDATA;缺 DedeUserID 时补空字段。
/// 解析失败返回 `None`。
pub fn parse_bili_cookie_string(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let mut src = text.to_string();
    // 兼容从浏览器复制 JSON(cookie 数组或 {name,value} 对象)
    if text.starts_with('[') || text.starts_with('{') {
        if let Ok(j) = serde_json::from_str::<Value>(text) {
            let arr: Vec<Value> = match j {
                Value::Array(a) => a,
                other => vec![other],
            };
            src = arr
                .iter()
                .filter_map(|c| {
                    let name = c.get("name")?.as_str()?;
                    let value = match c.get("value")? {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    if name.is_empty() {
                        None
                    } else {
                        Some(format!("{name}={value}"))
                    }
                })
                .collect::<Vec<_>>()
                .join("; ");
        }
    }
    // 去掉 "Cookie:" 前缀(TS /^\s*cookie\s*:\s*/i)
    let mut cleaned = src.trim().to_string();
    {
        let head: String = cleaned.chars().take(8).collect();
        let head_lower = head.to_lowercase();
        let head_trim = head_lower.trim_start();
        if head_trim.starts_with("cookie") && head_trim[6..].trim_start().starts_with(':') {
            if let Some(pos) = cleaned.find(':') {
                cleaned = cleaned[pos + 1..].to_string();
            }
        }
    }
    // 换行 → 分隔符
    let cleaned: String = cleaned
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ';' } else { c })
        .collect();
    // 连续分隔符 (;\s*)+ → "; "
    let mut normalized = String::with_capacity(cleaned.len());
    let mut iter = cleaned.chars().peekable();
    while let Some(c) = iter.next() {
        if c == ';' {
            normalized.push(';');
            while let Some(&n) = iter.peek() {
                if n == ';' || n.is_whitespace() {
                    iter.next();
                } else {
                    break;
                }
            }
            normalized.push(' ');
        } else {
            normalized.push(c);
        }
    }
    let mut pairs: Vec<String> = Vec::new();
    for seg in normalized.split(';') {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        let Some(eq) = s.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        let name = s[..eq].trim();
        let value = s[eq + 1..].trim();
        if name.is_empty() {
            continue;
        }
        // TS /^[A-Za-z0-9_.-]+$/
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
        {
            continue;
        }
        // 过滤掉粘贴 URL 时带出来的查询参数名
        let lower = name.to_lowercase();
        if matches!(lower.as_str(), "https" | "http" | "www") {
            continue;
        }
        pairs.push(format!("{name}={value}"));
    }
    let has = |n: &str| {
        let prefix = format!("{n}=");
        pairs.iter().any(|p| p.starts_with(&prefix))
    };
    // 必需字段:SESSDATA(登录态核心);bili_jct 用于写操作,能带就带
    if !has("SESSDATA") {
        return None;
    }
    if !has("DedeUserID") {
        // 部分用户只粘了 SESSDATA:补空 DedeUserID 让后续接口自行判断
        pairs.push("DedeUserID=".to_string());
    }
    Some(pairs.join("; "))
}

/// TS `decodeURIComponent` 的等价实现(query 串里出现在 SSO 回跳参数上)。
///
/// 注意 `decodeURIComponent` 不解码 `+` 为空格(那是 form 编码语义),这里保持一致;
/// 非法转义序列原样保留(JS 会抛 URIError,但该分支仅用于尽力补全 cookie,不应中断登录)。
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// TS `finishBiliLogin`:写入 cookie 状态 + 凭据管理器,并拉取资料卡。
///
/// 说明:`library.json` 里同样写入明文 `biliCookie` —— `api::importer` 的收藏夹/
/// 观看历史/在线歌单是直接读 `library.json` 的(任务约束不允许改它的语义),
/// 凭据管理器只作为额外的托管副本(safeStorage 等价物)。
pub async fn finish_bili_login(cookie: &str) {
    set_cookie(cookie);
    super::secrets::save_bili_cookie(cookie);
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            obj.insert("biliCookie".to_string(), Value::String(cookie.to_string()));
        }
    });
    if let Some(info) = get_user_info().await {
        let avatar = super::auth::cover_proxy_url(
            info.get("avatar").and_then(Value::as_str),
        )
        .unwrap_or_default();
        crate::store::mutate(|root| {
            if let Some(obj) = root.as_object_mut() {
                obj.insert(
                    "biliProfile".to_string(),
                    serde_json::json!({
                        "uid": info.get("uid").and_then(Value::as_i64).unwrap_or(0),
                        "nickname": info.get("nickname").and_then(Value::as_str).unwrap_or(""),
                        "avatar": avatar,
                    }),
                );
            }
        });
    }
}

/// TS `auth:biliLogout`:清 cookie / 凭据 / 资料卡。
pub fn logout_bili() {
    set_cookie("");
    super::secrets::delete_secret(super::secrets::KEY_BILI_COOKIE);
    crate::store::mutate(|root| {
        if let Some(obj) = root.as_object_mut() {
            obj.insert("biliCookie".to_string(), Value::String(String::new()));
            obj.insert("biliProfile".to_string(), Value::Null);
        }
    });
}

// ============ 观看进度上报(TS bilibili.ts reportWatch 1029-1070) ============

/// 上传播放记录到 B 站观看历史(heartbeat 接口):歌曲实际播放 ≥30s 后由播放器调用。
/// 需要 SESSDATA + bili_jct(登录 cookie);cid 用 `get_video_pages` / `get_cid_for_page` 取。
/// 返回 `{ ok, code?, error? }`。
pub async fn report_watch(bvid: &str, cid: i64, played_sec: i64) -> Value {
    let cookie = get_cookie();
    let csrf = cookie
        .split(';')
        .filter_map(|part| {
            let t = part.trim();
            t.strip_prefix("bili_jct=").map(str::to_string)
        })
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    if csrf.is_empty() {
        return json!({ "ok": false, "error": "未登录哔哩哔哩" });
    }
    if bvid.is_empty() || cid <= 0 {
        return json!({ "ok": false, "error": "缺少 bvid/cid" });
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let played = played_sec.max(0);
    let body = format!(
        "bvid={}&cid={}&played_time={}&realtime={}&start_time={}&type=3&dt=2&play_type=0&csrf={}",
        http::form_urlencode(bvid),
        cid,
        played,
        played,
        (now - played).max(0),
        http::form_urlencode(&csrf),
    );
    let mut extra = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        extra.insert(COOKIE, v);
    }
    extra.insert(
        reqwest::header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let headers = base_headers(Some(&extra));
    match http::http_post_text(
        "https://api.bilibili.com/x/click-interface/web/heartbeat",
        body.as_bytes(),
        &headers,
    )
    .await
    {
        Ok(resp) => match serde_json::from_str::<Value>(&resp.text) {
            Ok(j) => {
                let code = j.get("code").and_then(Value::as_i64);
                if code == Some(0) {
                    json!({ "ok": true, "code": 0 })
                } else {
                    let message = j
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("code {}", code.unwrap_or(-1)));
                    let mut out = json!({ "ok": false, "error": message });
                    if let Some(c) = code {
                        out["code"] = json!(c);
                    }
                    out
                }
            }
            Err(_) => json!({ "ok": false, "error": "B站响应解析失败" }),
        },
        Err(e) => json!({ "ok": false, "error": e.0 }),
    }
}
