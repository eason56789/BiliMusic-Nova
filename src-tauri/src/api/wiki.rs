//! 歌曲百科(P3 切片:整体移植 Electron 端 `src/main/api/neteaseWiki.ts`,
//! 数据来自网易云音乐,参考开源项目 NeriPlayer):
//! - `GET /api/song/play/about/block/page?songId=`  曲风/语种/BPM/奖项 + 相似歌曲 + 相关歌单
//! - `GET /api/song/detail?ids=[id]`                专辑/发行公司/发行时间(匿名端点,同名 WEAPI
//!   在 netease.rs 是 v3 形状、无 album.company,故按 TS 原样走匿名端点)
//! - `GET /api/song/creators?songId=`               创作团队(作词/作曲/编曲/制作人)
//! - `WEAPI /v1/artist/{id}`                        艺人资料(复用 netease.rs artist_detail,
//!   即 TS getSongWiki 直接 import getArtistDetail 的同一份实现)
//!
//! 前三个接口匿名可用(带 getNeteaseCookies 的 cookie/UA/Referer 头,TS wikiGet
//! 同款);不存在的歌曲同样返回 200,只是缺对应板块,解析层返回空。任一接口失败
//! 只降级对应板块,不影响其余数据。
//!
//! 跨平台歌曲先匹配网易云 id(ipc.ts api:songWiki:与评论的同一套匹配逻辑,
//! 复用 `crate::api::matching::find_netease_match`),再拉百科数据。
//! 返回值即 ipc.ts `ok(wiki)` 的 data 部分(NeteaseSongWiki 形状)。

use serde_json::{json, Map, Value};

use super::http::{self, HttpError, HttpResult};
use super::matching;
use super::netease;

/// wikiGet 的 UA(TS neteaseWiki.ts 常量,Chrome/126,与 netease.ts 的不同)。
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

const BLOCK_BASIC: &str = "SONG_PLAY_ABOUT_SONG_BASIC";
const BLOCK_SIMILAR: &str = "SONG_PLAY_ABOUT_SIMILAR_SONG";
const BLOCK_PLAYLIST: &str = "SONG_PLAY_ABOUT_RELATED_PLAYLIST";

// ============ 请求封装(TS wikiGet) ============

/// GET + 公共头(UA/Referer/Accept/Accept-Language + getNeteaseCookies 的 cookie,
/// cookie 非空才写头);非 2xx → `网易云百科 HTTP {status}: {text[:160]}`,
/// 非 JSON → `网易云百科响应不是 JSON`(与 TS 文案逐字一致)。
async fn wiki_get(url: &str) -> HttpResult<Value> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(UA),
    );
    headers.insert(
        reqwest::header::REFERER,
        reqwest::header::HeaderValue::from_static("https://music.163.com"),
    );
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("*/*"),
    );
    headers.insert(
        reqwest::header::ACCEPT_LANGUAGE,
        reqwest::header::HeaderValue::from_static("zh-CN,zh-Hans;q=0.9"),
    );
    let cookie_pairs: Vec<String> = netease::cookies()
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let cookie = cookie_pairs.join("; ");
    if !cookie.is_empty() {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&cookie) {
            headers.insert(reqwest::header::COOKIE, value);
        }
    }
    // 直接用共享 client(TS fetch 对非 2xx 仍取响应体组错误文案,故不经过
    // 会吞状态码的 http_get_text)
    let resp = http::client()
        .get(url)
        .headers(headers)
        .send()
        .await?;
    let status = resp.status().as_u16();
    let text = resp.text().await?;
    if !(200..300).contains(&status) {
        return Err(HttpError(format!(
            "网易云百科 HTTP {status}: {}",
            http::head(&text, 160)
        )));
    }
    serde_json::from_str(&text).map_err(|_| HttpError("网易云百科响应不是 JSON".to_string()))
}

// ============ 解析辅助(TS 91-142:缺失/null/空一律按"无数据"处理) ============

/// TS trimStr:仅接受字符串,trim 后非空才算"有数据"。
fn trim_str(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// TS positiveNum:Number(v) 且有限且 > 0 才算数。
fn positive_num(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => f64::NAN,
    };
    if n.is_finite() && n > 0.0 {
        Some(n)
    } else {
        None
    }
}

/// 整数值以整数落 JSON(JS Number 序列化无小数点)。
fn num_value(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn arr(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => Vec::new(),
    }
}

/// TS http→https 归一(图片域名证书原因)。
fn http_to_https(s: String) -> String {
    s.replace("http://", "https://")
}

/// TS findBlock:data.blocks[] 里 code 匹配的第一个。
fn find_block<'a>(json: &'a Value, code: &str) -> Option<&'a Value> {
    arr(json.get("data").and_then(|d| d.get("blocks"))).into_iter().find(|b| {
        trim_str(&b.get("code").cloned().unwrap_or(Value::Null)).as_deref() == Some(code)
    })
}

/// creative 按类型过滤后取每个 resource 的主标题(曲风/标签/影视节目共用)。
fn resource_titles(json: &Value, block_code: &str, creative_type: &str) -> Vec<String> {
    let mut out = Vec::new();
    let block = find_block(json, block_code);
    for creative in arr(block.and_then(|b| b.get("creatives"))) {
        if trim_str(&creative.get("creativeType").cloned().unwrap_or(Value::Null)).as_deref()
            != Some(creative_type)
        {
            continue;
        }
        for res in arr(creative.get("resources")) {
            let title = res
                .pointer("/uiElement/mainTitle/title")
                .and_then(trim_str);
            if let Some(title) = title {
                out.push(title);
            }
        }
    }
    out
}

fn first_creative<'a>(json: &'a Value, block_code: &str, creative_type: &str) -> Option<&'a Value> {
    let block = find_block(json, block_code)?;
    arr(block.get("creatives")).into_iter().find(|creative| {
        trim_str(&creative.get("creativeType").cloned().unwrap_or(Value::Null)).as_deref()
            == Some(creative_type)
    })
}

/// textLinks 的第一个 text(语种 / BPM 的取值处)。
fn first_text_link(creative: &Value) -> Option<String> {
    for link in arr(creative.pointer("/uiElement/textLinks")) {
        if let Some(text) = trim_str(&link.get("text").cloned().unwrap_or(Value::Null)) {
            return Some(text);
        }
    }
    None
}

// ============ 主流程(TS getSongWiki 149-303) ============

/// 组装歌曲百科:四个接口各自降级,任一失败不影响其余板块。
async fn get_song_wiki_by_id(song_id: i64) -> HttpResult<Value> {
    let mut wiki = Map::new();
    wiki.insert("songId".into(), json!(song_id));
    wiki.insert("genres".into(), json!([]));
    wiki.insert("tags".into(), json!([]));
    wiki.insert("awards".into(), json!([]));
    wiki.insert("appearances".into(), json!([]));
    wiki.insert("similarSongs".into(), json!([]));
    wiki.insert("relatedPlaylists".into(), json!([]));

    // 1) 百科主板块(曲风/语种/BPM/奖项 + 相似歌曲 + 相关歌单,同一份响应不重复请求)
    let summary = wiki_get(&format!(
        "https://music.163.com/api/song/play/about/block/page?songId={song_id}"
    ))
    .await
    .ok(); // 主板块失败时其余板块仍尝试
    if let Some(summary) = summary.filter(|s| s.get("code").and_then(Value::as_i64) == Some(200)) {
        let genres = resource_titles(&summary, BLOCK_BASIC, "songTag");
        let tags = resource_titles(&summary, BLOCK_BASIC, "songBizTag");
        wiki.insert("genres".into(), json!(genres));
        wiki.insert("tags".into(), json!(tags));

        if let Some(lang) = first_creative(&summary, BLOCK_BASIC, "language")
            .and_then(first_text_link)
        {
            wiki.insert("language".into(), json!(lang));
        }
        if let Some(bpm_num) = first_creative(&summary, BLOCK_BASIC, "bpm")
            .and_then(first_text_link)
            .and_then(|t| t.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n > 0.0)
        {
            wiki.insert("bpm".into(), json!(bpm_num.round() as i64));
        }

        // 奖项:主标题 + 副标题拼接
        let mut awards: Vec<Value> = Vec::new();
        let award_block = find_block(&summary, BLOCK_BASIC);
        for creative in arr(award_block.and_then(|b| b.get("creatives"))) {
            if trim_str(&creative.get("creativeType").cloned().unwrap_or(Value::Null)).as_deref()
                != Some("songAward")
            {
                continue;
            }
            for res in arr(creative.get("resources")) {
                let Some(title) = res.pointer("/uiElement/mainTitle/title").and_then(trim_str)
                else {
                    continue;
                };
                let detail = arr(res.pointer("/uiElement/subTitles"))
                    .into_iter()
                    .filter_map(|s| s.get("title").and_then(trim_str))
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut award = Map::new();
                award.insert("title".into(), json!(title));
                if !detail.is_empty() {
                    award.insert("detail".into(), json!(detail));
                }
                awards.push(Value::Object(award));
            }
        }
        wiki.insert("awards".into(), json!(awards));

        let appearances = resource_titles(&summary, BLOCK_BASIC, "entertainment");
        wiki.insert("appearances".into(), json!(appearances));

        // 相似歌曲
        let mut similar: Vec<Value> = Vec::new();
        let sim_block = find_block(&summary, BLOCK_SIMILAR);
        for creative in arr(sim_block.and_then(|b| b.get("creatives"))) {
            for res in arr(creative.get("resources")) {
                if trim_str(&res.get("resourceType").cloned().unwrap_or(Value::Null)).as_deref()
                    != Some("SONG")
                {
                    continue;
                }
                if res.get("valid").and_then(Value::as_bool) == Some(false) {
                    continue;
                }
                let Some(sim_id) = res.get("resourceId").and_then(positive_num) else {
                    continue;
                };
                let Some(name) = res.pointer("/uiElement/mainTitle/title").and_then(trim_str)
                else {
                    continue;
                };
                let artist = arr(res.pointer("/uiElement/subTitles"))
                    .into_iter()
                    .filter_map(|s| s.get("title").and_then(trim_str))
                    .next()
                    .unwrap_or_default();
                let mut sim = Map::new();
                sim.insert("songId".into(), num_value(sim_id));
                sim.insert("name".into(), json!(name));
                sim.insert("artist".into(), json!(artist));
                if let Some(cover) = res
                    .pointer("/uiElement/images/0/imageUrl")
                    .and_then(trim_str)
                {
                    sim.insert("coverUrl".into(), json!(http_to_https(cover)));
                }
                similar.push(Value::Object(sim));
            }
        }
        wiki.insert("similarSongs".into(), json!(similar));

        // 相关歌单
        let mut playlists: Vec<Value> = Vec::new();
        let pl_block = find_block(&summary, BLOCK_PLAYLIST);
        for creative in arr(pl_block.and_then(|b| b.get("creatives"))) {
            for res in arr(creative.get("resources")) {
                if trim_str(&res.get("resourceType").cloned().unwrap_or(Value::Null)).as_deref()
                    != Some("PLAYLIST")
                {
                    continue;
                }
                let Some(pl_id) = res.get("resourceId").and_then(positive_num) else {
                    continue;
                };
                let Some(name) = res.pointer("/uiElement/mainTitle/title").and_then(trim_str)
                else {
                    continue;
                };
                let mut pl = Map::new();
                pl.insert("playlistId".into(), num_value(pl_id));
                pl.insert("name".into(), json!(name));
                if let Some(cover) = res
                    .pointer("/uiElement/images/0/imageUrl")
                    .and_then(trim_str)
                {
                    pl.insert("coverUrl".into(), json!(http_to_https(cover)));
                }
                if let Some(play_count) = res
                    .pointer("/resourceExt/playCount")
                    .and_then(positive_num)
                {
                    pl.insert("playCount".into(), num_value(play_count));
                }
                playlists.push(Value::Object(pl));
            }
        }
        wiki.insert("relatedPlaylists".into(), json!(playlists));
    }

    // 2) 歌曲详情(专辑/发行公司/发行时间/艺人 id)—— 加分项,失败留空
    let mut detail_song: Option<Value> = None;
    if let Ok(detail) = wiki_get(&format!(
        "https://music.163.com/api/song/detail?ids=%5B{song_id}%5D"
    ))
    .await
    {
        let song0 = detail.pointer("/songs/0").cloned();
        if let Some(song0) = song0 {
            if let Some(album_name) = song0.pointer("/album/name").and_then(trim_str) {
                wiki.insert("albumName".into(), json!(album_name));
            }
            if let Some(pic) = song0.pointer("/album/picUrl").and_then(trim_str) {
                wiki.insert("albumPicUrl".into(), json!(http_to_https(pic)));
            }
            if let Some(company) = song0.pointer("/album/company").and_then(trim_str) {
                wiki.insert("albumCompany".into(), json!(company));
            }
            if let Some(publish_time) = song0.get("publishTime").and_then(positive_num) {
                wiki.insert("publishTime".into(), num_value(publish_time));
            }
            detail_song = Some(song0);
        }
    }

    // 3) 创作团队 —— 加分项,失败留空
    if let Ok(cr) = wiki_get(&format!(
        "https://music.163.com/api/song/creators?songId={song_id}"
    ))
    .await
    {
        let mut credits = Map::new();
        credits.insert("lyricists".into(), json!([]));
        credits.insert("composers".into(), json!([]));
        credits.insert("arrangers".into(), json!([]));
        credits.insert("producers".into(), json!([]));
        credits.insert("other".into(), json!([]));
        for role in arr(cr.get("data").and_then(|d| d.get("songCreatorsRoleVos"))) {
            let Some(role_name) = role.get("roleName").and_then(trim_str) else {
                continue;
            };
            let names: Vec<String> = arr(role.get("creatorMetaVOS"))
                .into_iter()
                .filter_map(|c| c.get("artistName").and_then(trim_str))
                .collect();
            if names.is_empty() {
                continue;
            }
            match role_name.as_str() {
                "作词" => {
                    credits.insert("lyricists".into(), json!(names));
                }
                "作曲" => {
                    credits.insert("composers".into(), json!(names));
                }
                "编曲" => {
                    credits.insert("arrangers".into(), json!(names));
                }
                "制作人" => {
                    credits.insert("producers".into(), json!(names));
                }
                _ => {
                    credits["other"]
                        .as_array_mut()
                        .expect("other initialized as array")
                        .push(json!({ "role": role_name, "names": names }));
                }
            }
        }
        let has_any = ["lyricists", "composers", "arrangers", "producers", "other"]
            .iter()
            .any(|k| {
                credits
                    .get(*k)
                    .and_then(Value::as_array)
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
            });
        if has_any {
            wiki.insert("credits".into(), Value::Object(credits));
        }
    }

    // 4) 艺人资料 —— 加分项,失败留空(复用 netease.rs artist_detail,含粉丝数)
    let artist_id = detail_song
        .as_ref()
        .and_then(|s| s.pointer("/artists/0/id"))
        .and_then(positive_num);
    if let Some(artist_id) = artist_id {
        if let Ok(a) = netease::artist_detail(artist_id as u64).await {
            let artist_obj = a.get("artist").cloned().unwrap_or(Value::Null);
            let mut artist = Map::new();
            artist.insert("id".into(), json!(artist_id as i64));
            // TS getArtistDetail:name ?? ''
            artist.insert(
                "name".into(),
                json!(artist_obj.get("name").and_then(Value::as_str).unwrap_or("")),
            );
            if let Some(avatar) = artist_obj.get("picUrl").filter(|v| !v.is_null()) {
                artist.insert("avatar".into(), avatar.clone());
            }
            if let Some(brief) = artist_obj.get("briefDesc").filter(|v| !v.is_null()) {
                artist.insert("briefDesc".into(), brief.clone());
            }
            for key in ["musicSize", "albumSize", "fansCount"] {
                if let Some(v) = artist_obj.get(key).filter(|v| !v.is_null()) {
                    artist.insert(key.to_string(), v.clone());
                }
            }
            wiki.insert("artist".into(), Value::Object(artist));
        }
    }

    Ok(Value::Object(wiki))
}

// ============ 对外入口(TS ipc.ts api:songWiki) ============

/// 歌曲百科:跨平台歌曲先匹配网易云 id(评论的同一套匹配逻辑),再拉百科数据。
/// 未匹配到 → Err("网易云未找到对应歌曲,暂无百科")(TS 返回
/// `{ ok: false, error: ... }`,包装层语义一致)。
pub async fn get_song_wiki(song: &Value) -> HttpResult<Value> {
    let direct_id = song
        .get("neteaseId")
        .map(|v| match v {
            Value::Number(n) => n.as_i64().unwrap_or(0),
            Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
            _ => 0,
        })
        .unwrap_or(0);
    let song_id = if direct_id > 0 {
        direct_id
    } else {
        let hit = matching::find_netease_match(song).await;
        let hit_id = hit
            .as_ref()
            .and_then(|h| h.get("neteaseId"))
            .map(|v| match v {
                Value::Number(n) => n.as_i64().unwrap_or(0),
                Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
                _ => 0,
            })
            .unwrap_or(0);
        if hit_id <= 0 {
            return Err(HttpError("网易云未找到对应歌曲,暂无百科".to_string()));
        }
        hit_id
    };
    get_song_wiki_by_id(song_id).await
}
