//! 通过分享链接导入歌单的链接解析层(精确移植 Electron 端
//! `src/main/api/linkImport.ts`,249 行整文件)。
//!
//! - [`parse_playlist_link`] 是纯函数:从 URL 识别平台与歌单 id(不联网);
//! - [`fetch_playlist_by_link`] 负责跟随短链后解析并拉取歌单内容;
//! - 平台内容抓取(fetchQqPlaylist / fetchKugouPlaylist /
//!   fetchKugouCollectionPlaylist)在 [`super::importer`](qqkugou.ts 的移植),
//!   与 TS 的模块依赖方向一致(linkImport → qqkugou)。
//!
//! 对拍:`tests/import_duipai.rs` 用 esbuild 打包的 TS 原实现喂 23 条 URL,
//! 断言 Rust `parse_playlist_link` 输出与 TS `JSON.stringify(...)` 完全一致。
//!
//! 说明:Rust 侧无 `url` crate(Cargo.toml 冻结),[`Url`] 是按 WHATWG URL
//! 对本文件实际用到的字段(hostname/pathname/search/hash)做的最小等价实现:
//! 非法输入(空 host、host 含空白)与 JS `new URL` 一样返回 None。

use std::time::Duration;

use reqwest::header::{HeaderValue, ACCEPT, USER_AGENT};
use serde_json::Value;

use super::importer;
use super::http;

/// 需要跟随后再解析的短链域名(仅官方短链域名,避免对任意链接发起请求)。
const SHORT_LINK_HOSTS: [&str; 2] = ["163cn.tv", "163cn.cn"];

/// 短链跟随 UA(TS followShortLink 的固定 UA)。
const SHORT_LINK_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120.0.0.0";

/// 识别失败时的错误文案(TS 原文)。
const UNRECOGNIZED_MSG: &str = "无法识别歌单链接:支持网易云 music.163.com/163cn.tv、QQ音乐 y.qq.com、酷狗 kugou.com(含概念版 t1.kugou.com 短链)的歌单分享链接";

// ============ 最小 URL 解析(对齐 WHATWG URL 的 hostname/pathname/search/hash) ============

/// 手写 URL 分解结果。字段语义与 `new URL()` 一致:
/// - `hostname` 已小写、去端口/认证信息;
/// - `pathname` 恒以 `/` 开头(无路径时为 `/`);
/// - `search` 含前导 `?`(无 query 为空串);`hash` 含前导 `#`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub hostname: String,
    pub pathname: String,
    pub search: String,
    pub hash: String,
}

impl Url {
    /// `new URL(/^https?:\/\//i.test(raw) ? raw : `https://${raw}`)`;
    /// 解析失败(空 host / host 含空白或反斜杠)返回 None,等价 JS 抛 TypeError 的调用点。
    pub fn parse(raw: &str) -> Option<Url> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let with_scheme = if starts_with_http_scheme(trimmed) {
            trimmed.to_string()
        } else {
            format!("https://{trimmed}")
        };
        let after_scheme = with_scheme.split_once("://")?.1;
        // authority 截止于首个 '/'、'?'、'#'
        let auth_end = after_scheme
            .find(['/', '?', '#'])
            .unwrap_or(after_scheme.len());
        let mut authority = &after_scheme[..auth_end];
        // 去认证信息(user:pass@host)
        if let Some(at) = authority.rfind('@') {
            authority = &authority[at + 1..];
        }
        // 去端口
        let host = match authority.rfind(':') {
            Some(idx) if !authority[idx + 1..].contains(']') => &authority[..idx],
            _ => authority,
        };
        // JS URL 拒绝空白/反斜杠/控制字符出现在 host 里(空格是实测最主要的拒绝原因)
        if host.is_empty()
            || host
                .chars()
                .any(|c| c.is_whitespace() || c == '\\' || (c as u32) < 0x20)
        {
            return None;
        }
        let rest = &after_scheme[auth_end..];
        // hash 先切(它可能包含 '?')
        let (before_hash, hash) = match rest.find('#') {
            Some(i) => (&rest[..i], rest[i..].to_string()),
            None => (rest, String::new()),
        };
        let (path_raw, search) = match before_hash.find('?') {
            Some(i) => (&before_hash[..i], before_hash[i..].to_string()),
            None => (before_hash, String::new()),
        };
        let pathname = if path_raw.is_empty() {
            "/".to_string()
        } else {
            path_raw.to_string()
        };
        Some(Url {
            hostname: host.to_lowercase(),
            pathname,
            search,
            hash,
        })
    }
}

/// `/^https?:\/\//i`。
fn starts_with_http_scheme(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() >= 7 && b[..7].eq_ignore_ascii_case(b"http://") {
        return true;
    }
    b.len() >= 8 && b[..8].eq_ignore_ascii_case(b"https://")
}

/// `(^|\.)domain$`(host 已小写)。
fn host_is(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    match host.strip_suffix(domain) {
        Some(prefix) => prefix.ends_with('.'),
        None => false,
    }
}

/// 读 `i` 起的连续 ASCII 数字;至少一位才算命中。
fn digits_at(s: &str, i: usize) -> Option<&str> {
    let b = s.as_bytes();
    let mut j = i;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j > i {
        Some(&s[i..j])
    } else {
        None
    }
}

/// `[?&#]id=(\d+)`(首个命中)。
fn match_id_param(s: &str) -> Option<String> {
    match_after_sep(s, "id=")
}

/// 分隔符(`?` `&` `#`)后紧跟 `name` 再跟数字:用于 `[?&#]specialid=` 等。
fn match_after_sep(s: &str, name: &str) -> Option<String> {
    let bytes = s.as_bytes();
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'?' || c == b'&' || c == b'#' {
            let rest = &s[i + 1..];
            if let Some(tail) = rest.strip_prefix(name) {
                if let Some(d) = digits_at(tail, 0) {
                    return Some(d.to_string());
                }
            }
        }
    }
    None
}

/// 字面量 `needle` 后紧跟数字(无分隔符要求):用于 `disstid=` / `specialid=` / `global_specialid=`。
fn match_after_literal(s: &str, needle: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(pos) = s[from..].find(needle) {
        let start = from + pos + needle.len();
        if let Some(d) = digits_at(s, start) {
            return Some(d.to_string());
        }
        from = from + pos + needle.len();
        if from >= s.len() {
            break;
        }
    }
    None
}

/// `collection_[\d_]+` 从 `i` 开始读;要求至少一个数字或下划线。
fn collection_token_at(s: &str, i: usize) -> Option<(String, usize)> {
    let rest = s.get(i..)?;
    let tail = rest.strip_prefix("collection_")?;
    let b = tail.as_bytes();
    let mut j = 0;
    while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'_') {
        j += 1;
    }
    if j == 0 {
        return None;
    }
    Some((format!("collection_{}", &tail[..j]), i + "collection_".len() + j))
}

/// `/playlist\/(\d+)/`、`/\/special\/[^/]+\/(\d+)/` 这类"字面量后紧跟数字"的路径匹配。
fn path_after(s: &str, needle: &str) -> Option<String> {
    let pos = s.find(needle)?;
    digits_at(s, pos + needle.len()).map(str::to_owned)
}

/// `/\/special\/[^/]+\/(\d+)/`:
/// 依次找 "/special/" → 一个非 '/' 段 → '/' → 数字。
fn match_special_path(path: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(pos) = path[from..].find("/special/") {
        let after = from + pos + "/special/".len();
        let seg_end = match path[after..].find('/') {
            Some(i) => after + i,
            None => return None,
        };
        if seg_end > after {
            if let Some(d) = digits_at(path, seg_end + 1) {
                return Some(d.to_string());
            }
        }
        from = seg_end;
    }
    None
}

// ============ parsePlaylistLink ============

/// TS `ParsedLink`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLink {
    pub platform: String,
    pub id: String,
    /// 酷狗概念版歌单 id(形如 collection_3_80905275_1614_0)
    pub global_id: Option<String>,
    /// 与 globalId 配套的旧版 specialid
    pub special_id: Option<String>,
}

impl ParsedLink {
    fn new(platform: &str, id: impl Into<String>) -> Self {
        ParsedLink {
            platform: platform.to_string(),
            id: id.into(),
            global_id: None,
            special_id: None,
        }
    }

    pub fn is_netease(&self) -> bool {
        self.platform == "netease"
    }

    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("platform".to_string(), Value::String(self.platform.clone()));
        obj.insert("id".to_string(), Value::String(self.id.clone()));
        if let Some(g) = &self.global_id {
            obj.insert("globalId".to_string(), Value::String(g.clone()));
        }
        if let Some(s) = &self.special_id {
            obj.insert("specialId".to_string(), Value::String(s.clone()));
        }
        Value::Object(obj)
    }
}

/// 从歌单分享链接解析平台与 id。无法识别时返回 None
/// (调用方可尝试跟随后再解析一次)。逐分支对照 TS 46-108。
pub fn parse_playlist_link(input: &str) -> Option<ParsedLink> {
    let u = Url::parse(input)?;
    let host = u.hostname.as_str();
    let path = u.pathname.as_str();
    // hash 路由(如 music.163.com/#/playlist?id=)也要参与匹配
    let all = format!("{}{}{}", path, u.search, u.hash);

    // ---- 网易云 ----
    if host_is(host, "music.163.com") {
        // 必须带 playlist 语境,避免 song?id= / album?id= 误判成歌单
        if !all.to_lowercase().contains("playlist") {
            return None;
        }
        let tail = format!("{}{}", u.search, u.hash);
        if let Some(id) = match_id_param(&tail).or_else(|| path_after(path, "playlist/")) {
            return Some(ParsedLink::new("netease", id));
        }
        return None;
    }

    // ---- QQ音乐 ----
    if host_is(host, "y.qq.com") || host_is(host, "qq.music.com") {
        let m = path_after(path, "/playlist/")
            .or_else(|| path_after(path, "/playlist_detail/"))
            .or_else(|| match_after_literal(&all, "disstid="))
            .or_else(|| {
                // taoge.html 是手机客户端分享歌单的标准页面(/n2/m/share/details/taoge.html?id=)
                let playlist_ctx = {
                    let low = all.to_lowercase();
                    low.contains("playlist") || low.contains("taoge")
                };
                if playlist_ctx || all.contains("type=cd") {
                    match_id_param(&all)
                } else {
                    None
                }
            });
        if let Some(id) = m {
            return Some(ParsedLink::new("qq", id));
        }
        // QQ音乐App短链(c6.y.qq.com/base/fcgi-bin/u?__=xxx):需跟随重定向,标记为待跟随
        if path.ends_with("/u") {
            return Some(ParsedLink::new("qq", ""));
        }
        return None;
    }

    // ---- 酷狗 ----
    if host_is(host, "kugou.com") {
        // 概念版分享页(activity.kugou.com/share/...):带 global_specialid + specialid
        if let Some((gid, _end)) = find_collection_after(&all, "global_specialid=")
            .or_else(|| find_collection_after(&all, "global_collection_id="))
        {
            let special = match_after_sep(&all, "specialid=");
            let mut p = ParsedLink::new("kugou", gid.clone());
            p.global_id = Some(gid);
            p.special_id = special;
            return Some(p);
        }
        let m = match_special_path(path) // www.kugou.com/yy/special/single/9277467.html
            .or_else(|| match_after_literal(&all, "specialid="))
            .or_else(|| {
                // 老式 #/playlist?id=(id 应为 specialid)
                if all.to_lowercase().contains("playlist") {
                    match_id_param(&all)
                } else {
                    None
                }
            });
        if let Some(id) = m {
            let mut p = ParsedLink::new("kugou", id.clone());
            p.special_id = Some(id);
            return Some(p);
        }
        // 短链(如 m.kugou.com/plist/list/xxx、t1.kugou.com/xxx):id 为空,调用方抓页面内嵌的 specialid
        if path.contains("/plist/") || path.contains("/playlist/") || is_kugou_t_host(host) {
            return Some(ParsedLink::new("kugou", ""));
        }
        return None;
    }

    // ---- 网易云短链(163cn.tv) ----
    if host_is(host, "163cn.tv") || host_is(host, "163cn.cn") {
        return Some(ParsedLink::new("netease", ""));
    }
    None
}

/// 字面量 needle 后按 `["'\s:=]+` 跳过修饰符,再取 `collection_[\d_]+`。
fn find_collection_after(s: &str, needle: &str) -> Option<(String, usize)> {
    let mut from = 0usize;
    while let Some(pos) = s[from..].find(needle) {
        let mut i = from + pos + needle.len();
        // `["'\s:=]+`
        let bytes = s.as_bytes();
        while i < bytes.len() {
            let c = bytes[i];
            if c == b'"' || c == b'\'' || c == b':' || c == b'=' || c.is_ascii_whitespace() {
                i += 1;
            } else {
                break;
            }
        }
        if let Some(tok) = collection_token_at(s, i) {
            return Some(tok);
        }
        from = from + pos + needle.len();
        if from >= s.len() {
            break;
        }
    }
    None
}

/// `/(^|\.)t\d*\.kugou\.com$/`。
fn is_kugou_t_host(host: &str) -> bool {
    let Some(prefix) = host.strip_suffix(".kugou.com") else {
        return false;
    };
    let Some(rest) = prefix.strip_prefix('t') else {
        return false;
    };
    rest.bytes().all(|b| b.is_ascii_digit())
}

// ============ LinkedPlaylist ============

/// TS `LinkedPlaylist`。
#[derive(Debug, Clone)]
pub struct LinkedPlaylist {
    pub platform: String,
    /// 远端歌单 id(网易云用于回填 neteasePlaylistId 以支持后续同步)
    pub playlist_id: String,
    pub name: String,
    pub cover_url: String,
    pub songs: Vec<Value>,
    pub description: Option<String>,
    pub creator: Option<String>,
    pub play_count: Option<i64>,
    pub fav_count: Option<i64>,
}

impl LinkedPlaylist {
    /// `api:sourcePlaylistSongs` 消费的形状(name/coverUrl/description/creator/
    /// playCount/favCount/songs;`coverUrl` 为空时按 TS `|| undefined` 省略)。
    pub fn meta_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("name".to_string(), Value::String(self.name.clone()));
        if !self.cover_url.is_empty() {
            obj.insert("coverUrl".to_string(), Value::String(self.cover_url.clone()));
        }
        if let Some(d) = &self.description {
            obj.insert("description".to_string(), Value::String(d.clone()));
        }
        if let Some(c) = &self.creator {
            obj.insert("creator".to_string(), Value::String(c.clone()));
        }
        if let Some(p) = self.play_count {
            obj.insert("playCount".to_string(), Value::from(p));
        }
        if let Some(f) = self.fav_count {
            obj.insert("favCount".to_string(), Value::from(f));
        }
        obj.insert("songs".to_string(), Value::Array(self.songs.clone()));
        Value::Object(obj)
    }
}

// ============ 短链跟随 ============

/// GET 并跟随重定向,返回(最终 URL, 响应文本)。失败/超时返回 None(TS catch → null)。
async fn fetch_follow(url: &str, timeout_secs: u64) -> Option<(String, String)> {
    let mut req = http::client()
        .get(url)
        .timeout(Duration::from_secs(timeout_secs))
        .header(ACCEPT, HeaderValue::from_static("*/*"));
    if let Ok(v) = HeaderValue::from_str(SHORT_LINK_UA) {
        req = req.header(USER_AGENT, v);
    }
    let resp = req.send().await.ok()?;
    let final_url = resp.url().to_string();
    let text = resp.text().await.ok()?;
    Some((final_url, text))
}

/// TS `followShortLink`:跟随重定向解析短链(仅允许的短链域名,10s 超时)。
async fn follow_short_link(url: &str) -> Option<ParsedLink> {
    let (final_url, _text) = fetch_follow(url, 10).await?;
    if final_url.is_empty() || final_url == url {
        return None;
    }
    let parsed = parse_playlist_link(&final_url)?;
    if parsed.id.is_empty() {
        return None;
    }
    Some(parsed)
}

/// 淘宝式 HTML 实体解码(TS decodeEntities;`&amp;` 最先)。本文件只用于标题清洗。
fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&#x2F;", "/")
}

/// `s.replace(/\s*[-|_].*$/, '').trim()`:从首个"可选空白 + [-|_] + 余串"处截断。
fn strip_site_suffix(s: &str) -> String {
    let bytes = s.as_bytes();
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'-' || c == b'|' || c == b'_' {
            // 回退吃掉的空白(JS \s* 贪婪但需紧邻该字符)
            let mut start = i;
            while start > 0 && bytes[start - 1].is_ascii_whitespace() {
                start -= 1;
            }
            return s[..start].trim().to_string();
        }
    }
    s.trim().to_string()
}

/// 酷狗短链页面提取结果(TS 用 JSON 字符串区分两种形态,Rust 用枚举)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KugouShortExtract {
    /// 概念版:`{ globalId, specialId, name? }`
    Collection {
        global_id: String,
        special_id: Option<String>,
        name: Option<String>,
    },
    /// 普通 specialid
    SpecialId(String),
}

/// TS `extractKugouSpecialId`:酷狗短链(m.kugou.com/plist/list/xxx)无重定向,
/// 页面内嵌 `specialid`;概念版短链(t1.kugou.com/xxx)是 302 跳到 activity.kugou.com
/// 分享页,需跟随重定向拿 global_specialid。仅允许 kugou.com 域名。
async fn extract_kugou_special_id(url: &str) -> Option<KugouShortExtract> {
    let u = Url::parse(url)?;
    if !host_is(&u.hostname, "kugou.com") {
        return None;
    }
    let href = if starts_with_http_scheme(url.trim()) {
        url.trim().to_string()
    } else {
        format!("https://{}", url.trim())
    };
    let (final_url, html) = fetch_follow(&href, 12).await?;
    let final_url = if final_url.is_empty() { href } else { final_url };

    if let Some((gid, _)) = find_collection_after(&final_url, "global_specialid=") {
        let sp = match_after_sep(&final_url, "specialid=");
        return Some(KugouShortExtract::Collection {
            global_id: gid,
            special_id: sp,
            name: None,
        });
    }

    // 分享页里常带 og:title / <title>,取歌单名(去站点后缀)
    let name = {
        let og = html_meta_content(&html, "og:title");
        let title = html_title(&html);
        let raw = og.or(title).unwrap_or_default();
        strip_site_suffix(&decode_entities(&raw))
    };

    if let Some((gid, _)) = find_collection_after(&html, "global_specialid") {
        let sp = match_after_sep(&html, "specialid=").or_else(|| find_param_loose(&html, "specialid"));
        return Some(KugouShortExtract::Collection {
            global_id: gid,
            special_id: sp,
            name: if name.is_empty() { None } else { Some(name) },
        });
    }
    if let Some(id) = find_param_loose(&html, "specialid") {
        return Some(KugouShortExtract::SpecialId(id));
    }
    if let Some(id) = match_special_path(&html) {
        return Some(KugouShortExtract::SpecialId(id));
    }
    None
}

/// `<meta ... property="og:title" ... content="...">`(property/content 顺序固定,与 TS 正则一致)。
fn html_meta_content(html: &str, property: &str) -> Option<String> {
    let low = html.to_lowercase();
    let prop = format!("property=\"{}\"", property.to_lowercase());
    let prop_sq = format!("property='{}'", property.to_lowercase());
    let pos = low.find(&prop).or_else(|| low.find(&prop_sq))?;
    let tail_start = pos + prop.len().min(prop_sq.len());
    let tail = &html[tail_start..];
    let tail_low = &low[tail_start..];
    // content=["']([^"']+)
    let cpos = tail_low.find("content=")?;
    let after = &tail[cpos + "content=".len()..];
    let mut chars = after.chars();
    let first = chars.next()?;
    if first != '"' && first != '\'' {
        return None;
    }
    let end = after[1..].find(first)?;
    Some(after[1..1 + end].to_string())
}

/// `<title>([^<]+)</title>`(i)。
fn html_title(html: &str) -> Option<String> {
    let low = html.to_lowercase();
    let open = low.find("<title>")?;
    let start = open + "<title>".len();
    let rest = &html[start..];
    let end = rest.find('<')?;
    let inner = &rest[..end];
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_string())
    }
}

/// `specialid["'\s:=]+(\d+)`。
fn find_param_loose(s: &str, name: &str) -> Option<String> {
    let mut from = 0usize;
    let bytes = s.as_bytes();
    while let Some(pos) = s[from..].find(name) {
        let mut i = from + pos + name.len();
        while i < bytes.len() {
            let c = bytes[i];
            if c == b'"' || c == b'\'' || c == b':' || c == b'=' || c.is_ascii_whitespace() {
                i += 1;
            } else {
                break;
            }
        }
        if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
            i += 1;
        }
        if let Some(d) = digits_at(s, i) {
            return Some(d.to_string());
        }
        from = from + pos + name.len();
        if from >= s.len() {
            break;
        }
    }
    None
}

/// 从输入取 host(TS 内联的 `new URL(...).hostname` 包装)。
fn host_of_input(input: &str) -> String {
    Url::parse(input)
        .map(|u| u.hostname)
        .unwrap_or_default()
}

/// 识别链接并拉取歌单内容(TS `fetchPlaylistByLink`)。
pub async fn fetch_playlist_by_link(input: &str) -> Result<LinkedPlaylist, String> {
    let mut parsed = parse_playlist_link(input);
    // 概念版歌单:短链提取出的 globalId/specialId
    let mut kg_collection: Option<(String, Option<String>)> = None;
    // 概念版歌单名(分享页 og:title 抓到的,API 不返回时兜底)
    let mut kg_collection_name = String::new();

    let need_follow = parsed.as_ref().map(|p| p.id.is_empty()).unwrap_or(true);
    if need_follow {
        let host = host_of_input(input);
        if SHORT_LINK_HOSTS
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
        {
            if let Some(p) = follow_short_link(input).await {
                parsed = Some(p);
            }
        }
        let parsed_platform = parsed
            .as_ref()
            .map(|p| p.platform.clone())
            .unwrap_or_default();
        let parsed_id_empty = parsed.as_ref().map(|p| p.id.is_empty()).unwrap_or(true);
        // QQ音乐App短链(u?__=xxx):302 跳转到完整分享页后再解析
        if parsed_platform == "qq" && parsed_id_empty {
            if let Some(p) = follow_short_link(input).await {
                parsed = Some(p);
            }
        }
        // 酷狗短链:页面内嵌 specialid(概念版则内嵌 global_specialid)
        if parsed_platform == "kugou" && parsed_id_empty {
            if let Some(kg) = extract_kugou_special_id(input).await {
                match kg {
                    KugouShortExtract::Collection {
                        global_id,
                        special_id,
                        name,
                    } => {
                        kg_collection = Some((global_id.clone(), special_id.clone()));
                        kg_collection_name = name.unwrap_or_default();
                        let mut p = ParsedLink::new("kugou", global_id.clone());
                        p.global_id = Some(global_id);
                        p.special_id = special_id;
                        parsed = Some(p);
                    }
                    KugouShortExtract::SpecialId(id) => {
                        let mut p = ParsedLink::new("kugou", id.clone());
                        p.special_id = Some(id);
                        parsed = Some(p);
                    }
                }
            }
        }
    }
    let parsed = parsed.filter(|p| !p.id.is_empty()).ok_or_else(|| UNRECOGNIZED_MSG.to_string())?;

    match parsed.platform.as_str() {
        "netease" => {
            let id: u64 = parsed
                .id
                .parse()
                .map_err(|_| format!("网易云歌单 id 非法:{}", parsed.id))?;
            let detail = super::netease::playlist_songs(id)
                .await
                .map_err(|e| e.0)?;
            let songs = detail
                .get("songs")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(super::netease::song_from_netease)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if songs.is_empty() {
                return Err("网易云歌单为空或不可访问".to_string());
            }
            let name = detail
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Ok(LinkedPlaylist {
                platform: "netease".to_string(),
                playlist_id: parsed.id.clone(),
                name: if name.is_empty() {
                    format!("网易云歌单 {}", parsed.id)
                } else {
                    name
                },
                cover_url: detail
                    .get("coverUrl")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                songs,
                description: None,
                creator: None,
                play_count: None,
                fav_count: None,
            })
        }
        "qq" => importer::fetch_qq_playlist(&parsed.id).await,
        "kugou" => {
            // 概念版歌单(collection_xxx)走 v5 接口;普通歌单走 v3 special
            let gid = parsed
                .global_id
                .clone()
                .or_else(|| kg_collection.as_ref().map(|(g, _)| g.clone()))
                .or_else(|| {
                    if parsed.id.starts_with("collection_") {
                        Some(parsed.id.clone())
                    } else {
                        None
                    }
                });
            if let Some(gid) = gid {
                let sp = parsed
                    .special_id
                    .clone()
                    .or_else(|| kg_collection.as_ref().and_then(|(_, s)| s.clone()));
                let mut r = importer::fetch_kugou_collection_playlist(&gid, sp.as_deref()).await?;
                // API 不返回歌单名时用分享页标题兜底
                if (r.name.is_empty() || r.name.starts_with("酷狗歌单 ")) && !kg_collection_name.is_empty()
                {
                    r.name = kg_collection_name.clone();
                }
                return Ok(r);
            }
            importer::fetch_kugou_playlist(&parsed.id).await
        }
        other => Err(format!("未知平台:{other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netease_hash_route() {
        let p = parse_playlist_link("https://music.163.com/#/playlist?id=3778678").unwrap();
        assert_eq!(p.platform, "netease");
        assert_eq!(p.id, "3778678");
    }

    #[test]
    fn song_link_rejected() {
        assert!(parse_playlist_link("https://music.163.com/song?id=123456").is_none());
    }

    #[test]
    fn garbage_rejected() {
        assert!(parse_playlist_link("").is_none());
        assert!(parse_playlist_link("not a url at all").is_none());
    }

    #[test]
    fn kugou_concept_collection() {
        let p = parse_playlist_link(
            "https://activity.kugou.com/share/detail/index.html?global_specialid=collection_3_80905275_1614_0&specialid=80905275",
        )
        .unwrap();
        assert_eq!(p.platform, "kugou");
        assert_eq!(p.id, "collection_3_80905275_1614_0");
        assert_eq!(p.global_id.as_deref(), Some("collection_3_80905275_1614_0"));
        assert_eq!(p.special_id.as_deref(), Some("80905275"));
    }
}
