//! QQ 音乐评论(P3 切片:移植自 Electron 端 `src/main/api/qqmusic.ts` 的
//! `getQqComments`(TS 357-427)与 `stripQqCommentTags`(TS 357-365);
//! 消费形态:`src/main/ipc.ts` `api:comments`(TS ~761,fetchQq 分支传
//! `song.qqId / offset / 20 / order`)。
//!
//! - 接口:c.y.qq.com `fcg_global_comment_h5.fcg`(cmd=8 热评池,匿名可用;
//!   TS 注释实测:cmd=6/cmd=8 匿名态返回同一列表且 pagenum/pagesize 被忽略)。
//! - topid:TS `getQqComments(songId: number, ...)` 的 songId 是 QQ **数字**
//!   歌曲 id(评论区 topid;songmid 传进去实测恒返回空池,本端已实测确认)。
//! - 与 TS 的差异(有意为之):Rust 命令层可能只有 songmid(qqMid)。TS ipc.ts
//!   fetchQq 对"只有 mid"的数据用标题+歌手搜索解析数字 id(TS 790-797);
//!   本模块改为确定性解析 —— `fcg_play_single_song.fcg?songmid=` 取
//!   `data[0].id`(实测稳定,且不依赖标题匹配)。入参为纯数字时直接当作
//!   topid,与 TS 行为逐字段一致。
//! - offset > 0:TS 原样短路返回空(TS 377,无翻页能力)。

use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use serde_json::{json, Value};

use super::http::{self, HttpError, HttpResult, form_urlencode};

/// 当前毫秒时间戳(TS Date.now())。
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
        // TS String(数组) 是元素 String() 逗号连接;对象是 [object Object]
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Object(_) => "[object Object]".to_string(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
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
/// 注意 TS 侧 strip 前先解码(stripQqCommentTags(decodeEntities(content)));
/// 本函数 pub 仅供对拍测试复现该顺序。
pub fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

// ============ 富文本标签剥除(TS stripQqCommentTags,qqmusic.ts 357-365) ============
// TS 用四条顺序执行的正则;deps 冻结无 regex crate,以下为逐条手写等价实现
// (全部 ASCII 标记,按字节扫描不会切坏 UTF-8 字符)。

/// UTF-8 首字节 → 该字符的字节长度(非法字节按 1 容错跳过)。
fn utf8_len(lead: u8) -> usize {
    match lead {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// 从 b[i] 拷一个 UTF-8 字符进 out 并前移 i。
fn push_char(out: &mut Vec<u8>, b: &[u8], i: &mut usize) {
    let end = (*i + utf8_len(b[*i])).min(b.len());
    out.extend_from_slice(&b[*i..end]);
    *i = end;
}

/// case-insensitive 前缀匹配(TS /gi;标记全 ASCII,续字节 ≥0x80 不会误配)。
fn starts_with_ci(b: &[u8], i: usize, tag: &[u8]) -> bool {
    b.len() >= i + tag.len()
        && b[i..i + tag.len()]
            .iter()
            .zip(tag)
            .all(|(a, c)| a.eq_ignore_ascii_case(c))
}

/// 在 b[from..] 里找第一个 case-insensitive 的 tag,返回绝对下标。
fn find_ci(b: &[u8], from: usize, tag: &[u8]) -> Option<usize> {
    if tag.is_empty() || tag.len() > b.len() || from > b.len() - tag.len() {
        return None;
    }
    (from..=b.len() - tag.len()).find(|&j| starts_with_ci(b, j, tag))
}

/// TS 第 1/2 条:`\[em\][^[]*?\[\/em\]` 与 `\[face\][^[]*?\[\/face\]` ——
/// 成对剥除,中间内容不得含 `[`([^[]*?)。
fn remove_paired_tags(s: &str, open: &[u8], close: &[u8]) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if starts_with_ci(b, i, open) {
            let after = i + open.len();
            // find_ci 返回绝对下标;闭标签前不得出现 '['(TS [^[]*? 懒惰匹配)
            if let Some(end) = find_ci(b, after, close) {
                if !b[after..end].contains(&b'[') {
                    i = end + close.len();
                    continue;
                }
            }
        }
        push_char(&mut out, b, &mut i);
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// TS 第 3 条:`\[url[^\]]*\][^[]*?\[\/url\]` ——
/// 开标签为 `[url` + 任意不含 `]` 的内容 + `]`,闭合同上(内容不含 `[`)。
fn remove_url_tags(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if starts_with_ci(b, i, b"[url") {
            let after_open = i + 4;
            if let Some(bracket) = find_byte(b, after_open, b']') {
                let content_start = bracket + 1;
                if let Some(end) = find_ci(b, content_start, b"[/url]") {
                    if !b[content_start..end].contains(&b'[') {
                        i = end + b"[/url]".len();
                        continue;
                    }
                }
            }
        }
        push_char(&mut out, b, &mut i);
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// 在 b[from..] 找第一个指定字节。
fn find_byte(b: &[u8], from: usize, target: u8) -> Option<usize> {
    (from..b.len()).find(|&j| b[j] == target)
}

/// TS 第 4 条:`\[\/?[a-z]{2,8}\]`(/i)—— 独立富文本标签(如残留的 `[/b]`)。
fn remove_standalone_tags(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'[' {
            let mut j = i + 1;
            if j < b.len() && b[j] == b'/' {
                j += 1;
            }
            // {2,8} 个连续 ascii 字母
            let mut k = 0;
            while k < 8 && j + k < b.len() && b[j + k].is_ascii_alphabetic() {
                k += 1;
            }
            // 正则 {2,8}\] 的回溯等价:字母数 ≥2 且其后紧跟 ']' 才算命中
            if k >= 2 && j + k < b.len() && b[j + k] == b']' {
                i = j + k + 1;
                continue;
            }
        }
        push_char(&mut out, b, &mut i);
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// TS 第 5 条:`\s{2,}` → ' '(单个空白原样保留)。
fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            let mut run = 1;
            while chars.peek().map(|n| n.is_whitespace()).unwrap_or(false) {
                chars.next();
                run += 1;
            }
            if run >= 2 {
                out.push(' ');
            } else {
                out.push(c);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// QQ 评论正文里的表情码/富文本标签([em]e400824[/em] 等)对纯文本界面无意义,统一剥除。
pub fn strip_qq_comment_tags(input: &str) -> String {
    let s = remove_paired_tags(input, b"[em]", b"[/em]");
    let s = remove_paired_tags(&s, b"[face]", b"[/face]");
    let s = remove_url_tags(&s);
    let s = remove_standalone_tags(&s);
    collapse_whitespace(&s).trim().to_string()
}

// ============ songmid → 数字歌曲 id(ipc.ts fetchQq "只有 mid" 分支的确定性版本) ============

/// 解析 QQ 数字歌曲 id:入参本身是纯数字时原样返回(与 TS 直接传 number 一致);
/// 否则走 `fcg_play_single_song.fcg?songmid=` 取 `data[0].id`(实测稳定)。
pub async fn qq_resolve_song_id(songmid: &str) -> HttpResult<i64> {
    if !songmid.is_empty() && songmid.bytes().all(|b| b.is_ascii_digit()) {
        return songmid
            .parse::<i64>()
            .map_err(|_| HttpError(format!("歌曲 id 非法: {songmid}")));
    }
    if songmid.is_empty() {
        return Err(HttpError("缺少 QQ 歌曲标识(songmid)".to_string()));
    }
    let url = format!(
        "https://c.y.qq.com/v8/fcg-bin/fcg_play_single_song.fcg?songmid={}&format=json",
        form_urlencode(songmid)
    );
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static("https://y.qq.com/"));
    let json = http::http_get_json(&url, &headers).await?;
    let id = json
        .get("data")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|s| s.get("id"))
        .and_then(Value::as_i64);
    match id {
        Some(v) if v > 0 => Ok(v),
        _ => Err(HttpError(format!("未解析到歌曲数字 id(songmid={songmid})"))),
    }
}

// ============ 评论(TS getQqComments,qqmusic.ts 367-427) ============

/// QQ 评论。`songmid` 传 QQ 数字歌曲 id(qqId)或 songmid(qqMid,内部先解析
/// 数字 id);返回 TS 同款结构 `{ total, comments: [{ id, user, avatar, content,
/// time, likes }], hasMore }`(serde_json 对象,comments 为数组)。
/// order:`"hot"` 按接口原始顺序(热度)/ `"time"` 本地按时间倒序重排;
/// offset > 0 无翻页能力,直接返回空(TS 377 原样)。
pub async fn qq_comments(songmid: &str, offset: u32, limit: u32, order: &str) -> HttpResult<Value> {
    if offset > 0 {
        return Ok(json!({ "total": 0, "comments": [], "hasMore": false }));
    }
    let topid = qq_resolve_song_id(songmid).await?.to_string();
    // TS:pagesize = String(Math.min(30, Math.max(5, limit)))
    let pagesize = limit.max(5).min(30);
    // 参数键序与 TS URLSearchParams 一致;值全为安全 ASCII
    let pairs: [(&str, String); 18] = [
        ("g_tk", "5381".to_string()),
        ("format", "json".to_string()),
        ("inCharset", "utf8".to_string()),
        ("outCharset", "utf-8".to_string()),
        ("cmd", "8".to_string()),
        ("biztype", "1".to_string()),
        ("topid", topid.clone()),
        ("reqtype", "2".to_string()),
        ("pagenum", "0".to_string()),
        ("pagesize", pagesize.to_string()),
        ("needmusiccrit", "0".to_string()),
        ("lasthotcommentid", String::new()),
        ("domain", "qq.com".to_string()),
        ("platform", "yqq".to_string()),
        ("needNewCode", "0".to_string()),
        ("loginUin", "0".to_string()),
        ("hostUin", "0".to_string()),
        ("notice", "0".to_string()),
    ];
    let query: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", form_urlencode(v)))
        .collect();
    let url = format!(
        "https://c.y.qq.com/base/fcgi-bin/fcg_global_comment_h5.fcg?{}",
        query.join("&")
    );
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(http::DEFAULT_USER_AGENT));
    headers.insert(
        REFERER,
        HeaderValue::from_str(&format!("https://y.qq.com/n/ryqq/songDetail/{topid}"))
            .map_err(|e| HttpError(format!("Referer 非法: {e}")))?,
    );
    let json = http::http_get_json(&url, &headers).await?;

    // TS:const box = json?.hot_comment ?? json?.comment(?? 只兜 nullish)
    let box_ = get(&json, "hot_comment").or_else(|| get(&json, "comment"));
    let empty = Vec::new();
    let list: Vec<&Value> = box_
        .and_then(|b| get(b, "commentlist"))
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .iter()
        .collect();
    // TS:Number(box?.commenttotal ?? json?.comment?.commenttotal ?? 0)
    let total = box_
        .and_then(|b| get(b, "commenttotal"))
        .or_else(|| get(&json, "comment").and_then(|c| get(c, "commenttotal")))
        .map(js_number)
        .unwrap_or(0.0);
    let mut comments: Vec<Value> = list
        .iter()
        .map(|c| {
            let id = str_field(c, "commentid");
            // TS:String(c.nick ?? '未知')(nick 为空串时保留空串)
            let user = decode_entities(
                &get(c, "nick")
                    .map(js_string)
                    .unwrap_or_else(|| "未知".to_string()),
            );
            let avatar = str_field(c, "avatarurl");
            // 主评论内容在 rootcommentcontent;回复内容在 middlecommentcontent
            let content_raw = get(c, "rootcommentcontent")
                .or_else(|| get(c, "middlecommentcontent"))
                .or_else(|| get(c, "content"))
                .map(js_string)
                .unwrap_or_default();
            let content = strip_qq_comment_tags(&decode_entities(&content_raw));
            // QQ 该接口 time 为秒,统一成毫秒(TS:(Number(c.time) || 0) * 1000)
            let t = get(c, "time").map(js_number).unwrap_or(f64::NAN);
            let time_ms = if t.is_nan() { 0i64 } else { (t * 1000.0) as i64 };
            let likes = get(c, "praisenum").map(js_number).unwrap_or(0.0);
            json!({
                "id": id,
                "user": user,
                "avatar": avatar,
                "content": content,
                "time": time_ms,
                "likes": if likes.is_nan() { 0 } else { likes as i64 },
            })
        })
        .collect();
    if order == "time" {
        comments.sort_by(|a, b| b["time"].as_i64().cmp(&a["time"].as_i64()));
    }
    // commenttotal 实测为整数;非整数按 JS Number 语义截断展示
    let total_out = if total.is_nan() { 0 } else { total as i64 };
    Ok(json!({
        "total": total_out,
        "comments": comments,
        // TS:hasMore 恒为 false(热评池单页,无翻页能力)
        "hasMore": false,
    }))
}
