//! bmedia:// 自定义协议(Electron `protocol.handle('bmedia')` → Tauri 2 移植)。
//!
//! 路由(对应 audio.ts handleBMedia 的 hostname 派发):
//! - `bmedia://img/?url=…` 封面图代理(域名白名单 + UA/Referer + https→http 兜底)
//! - `bmedia://local/?path=…` 本地缓存文件(路径白名单 + 完整 Range 支持,含 bytes=-N)
//! - `bmedia://proxy/?url=&referer=` 远程流代理(转发 Range,回传 content-range/length)
//! - 其余 → 404
//!
//! 响应体说明:tauri 2.13 自定义协议的响应体只接受 `Into<Cow<'static, [u8]>>`
//! (见 tauri-2.13.0/src/app.rs `UriSchemeResponder::respond`),没有流式 Body API,
//! 因此本地/代理路径也采用一次性缓冲(与 P1 约定一致)。
//!
//! 请求 URI 形态兼容(见 [`route_from_request_uri`]):
//! - Electron 形态:`bmedia://img/?url=…`
//! - Tauri/WebView2 形态:`bmedia://localhost/img/?url=…`
//!   (Windows 会把自定义协议改写为 `http://bmedia.localhost/…`,wry 在分发给
//!   handler 前还原为 `bmedia://localhost/…`)

use std::sync::OnceLock;
use tauri::http::{self, Uri};

use super::cache;

/// 代理目标域名白名单(封面/音频 CDN):
/// bmedia://img 与 bmedia://proxy 不再是任意 URL 的开放转发通道,
/// 渲染层传入的 target 只允许命中这些后缀(各大平台音视频/图片 CDN)。
pub const PROXY_HOST_SUFFIXES: [&str; 16] = [
    // B站(视频 CDN + 图片 + 海外镜像)
    "bilivideo.com",
    "bilivideo.cn",
    "akamaized.net",
    "biliapi.net",
    "hdslb.com",
    // 网易云(音频/图片,126.net 覆盖 music.126.net)
    "music.126.net",
    "126.net",
    // QQ 音乐(vkey 流媒体 sip 主机在 qq.com 下)
    "qq.com",
    // 酷狗(音频与图片 CDN)
    "kugou.com",
    "kgimg.com",
    "kglink.cn",
    // 汽水音乐(字节):音频 CDN 在 365yg.com 下,封面在 douyinpic.com 下
    "365yg.com",
    "douyinvod.com",
    "zjcdn.com",
    "douyinpic.com",
    "byteimg.com",
];

/// 封面图代理请求头(对应 img 分支)
const IMG_UA: &str = "Mozilla/5.0";
const IMG_REFERER: &str = "https://www.bilibili.com/";
/// 音频流代理请求头(对应 proxy 分支)
const PROXY_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn http_client() -> &'static reqwest::Client {
    HTTP_CLIENT.get_or_init(reqwest::Client::new)
}

/// 协议内部错误(TS 侧由 handleBMedia 外层 try/catch 统一转 500 "error")。
#[derive(Debug)]
enum HandlerError {
    Net(reqwest::Error),
    Io(std::io::Error),
    Build(http::Error),
    Join(String),
}

impl std::fmt::Display for HandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandlerError::Net(e) => write!(f, "upstream fetch error: {e}"),
            HandlerError::Io(e) => write!(f, "io error: {e}"),
            HandlerError::Build(e) => write!(f, "response build error: {e}"),
            HandlerError::Join(e) => write!(f, "blocking task error: {e}"),
        }
    }
}

impl From<reqwest::Error> for HandlerError {
    fn from(e: reqwest::Error) -> Self {
        HandlerError::Net(e)
    }
}

impl From<std::io::Error> for HandlerError {
    fn from(e: std::io::Error) -> Self {
        HandlerError::Io(e)
    }
}

impl From<http::Error> for HandlerError {
    fn from(e: http::Error) -> Self {
        HandlerError::Build(e)
    }
}

/// 请求路由(bmedia 的 hostname 派发)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Img,
    Local,
    Proxy,
}

/// hostname 派发,兼容两种请求形态:
/// - Electron 形态:`bmedia://img/?url=…`(host 即路由名;macOS/Linux scheme handler 原样送达)
/// - Tauri 形态:`bmedia://localhost/img/?url=…`(host 是 localhost,
///   路由名在路径首段;Windows WebView2 场景由 wry 还原后送达)
fn route_from_request_uri(uri: &Uri) -> Option<Route> {
    let host = uri.host().unwrap_or("").to_ascii_lowercase();
    match host.as_str() {
        "img" => return Some(Route::Img),
        "local" => return Some(Route::Local),
        "proxy" => return Some(Route::Proxy),
        _ => {}
    }
    let localhost_style = host == "localhost" || host.ends_with(".localhost");
    if !localhost_style {
        return None;
    }
    let first_segment = uri
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("");
    match first_segment {
        "img" => Some(Route::Img),
        "local" => Some(Route::Local),
        "proxy" => Some(Route::Proxy),
        _ => None,
    }
}

/// URLSearchParams 语义的百分号解码:`%XX`(十六进制大小写均可)与 `+ → 空格`,
/// 非法序列原样保留(与 WHATWG urlencoded 解析一致)。
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let high = hex_digit(bytes[i + 1]);
                let low = hex_digit(bytes[i + 2]);
                if let (Some(high), Some(low)) = (high, low) {
                    out.push((high << 4) | low);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// JS `encodeURIComponent` 的等价实现(Cargo.toml 冻结,不引入 percent crate):
/// 保留 `A-Z a-z 0-9 - _ . ! ~ * ' ( )`,其余按 UTF-8 字节转 `%XX`(大写十六进制)。
pub(crate) fn percent_encode_component(s: &str) -> String {
    const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &byte in s.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
            | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push(HEX_UPPER[(byte >> 4) as usize] as char);
                out.push(HEX_UPPER[(byte & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// 取单个查询参数(首个匹配;query 按 `&` 分隔,无 `=` 的键值视为空串,键值均解码)。
fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (name, value),
            None => (pair, ""),
        };
        if percent_decode(name) == key {
            return Some(percent_decode(value));
        }
    }
    None
}

/// 仅允许代理 http/https 远程资源,拦截 file:// 等本地协议。
fn is_http_url(u: &str) -> bool {
    matches!(
        u.parse::<Uri>(),
        Ok(uri) if matches!(uri.scheme_str(), Some("http" | "https"))
    )
}

/// 代理目标白名单(对应 audio.ts isAllowedProxyTarget):
/// http/https 且 host 恰为白名单后缀或以其子域结尾。
pub fn is_allowed_proxy_target(u: &str) -> bool {
    if !is_http_url(u) {
        return false;
    }
    let Ok(uri) = u.parse::<Uri>() else {
        return false;
    };
    let host = uri.host().unwrap_or("").to_ascii_lowercase();
    PROXY_HOST_SUFFIXES.iter().any(|suffix| {
        host == *suffix
            || (host.len() > suffix.len()
                && host.ends_with(suffix)
                // 仅按 ".suffix" 结尾才算子域,防 fakehdslb.com 这类拼接
                && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')
    })
}

/// CORS 响应头(对应 audio.ts corsHeaders)。
fn cors_headers(extra: Vec<(&'static str, String)>) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Access-Control-Allow-Origin", "*".to_string()),
        (
            "Access-Control-Allow-Headers",
            "Range, Content-Type".to_string(),
        ),
        (
            "Access-Control-Expose-Headers",
            "Content-Range, Content-Length, Accept-Ranges".to_string(),
        ),
    ];
    headers.extend(extra);
    headers
}

fn text_response(status: u16, body: &str) -> http::Response<Vec<u8>> {
    http::Response::builder()
        .status(status)
        .body(body.as_bytes().to_vec())
        .expect("静态响应构建不会失败")
}

fn build_response(
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
) -> Result<http::Response<Vec<u8>>, http::Error> {
    let mut builder = http::Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(body)
}

/// bmedia:// 协议入口。
///
/// wire-up 形态(lib.rs 后续接入):
/// ```ignore
/// tauri::Builder::default()
///     .register_asynchronous_uri_scheme_protocol("bmedia", |_ctx, request, responder| {
///         tauri::async_runtime::spawn(async move {
///             responder.respond(bilimusic_lib::media::handle_bmedia(request).await);
///         });
///     })
/// ```
pub async fn handle_bmedia(request: http::Request<Vec<u8>>) -> http::Response<Vec<u8>> {
    let uri = request.uri().clone();
    // TS 日志:console.error('[bmedia] error', hostname, url ?? req.url, e)
    let target_for_log = query_param(uri.query(), "url").unwrap_or_else(|| uri.to_string());
    let result = match route_from_request_uri(&uri) {
        Some(Route::Img) => handle_img(&uri).await,
        Some(Route::Local) => handle_local(&request, &uri).await,
        Some(Route::Proxy) => handle_proxy(&request, &uri).await,
        None => Ok(text_response(404, "not found")),
    };
    result.unwrap_or_else(|e| {
        eprintln!(
            "[bmedia] error {} {} {}",
            uri.host().unwrap_or(""),
            target_for_log,
            e
        );
        text_response(500, "error")
    })
}

/// 封面图代理:bmedia://img/?url=…(对应 audio.ts img 分支)。
async fn handle_img(uri: &Uri) -> Result<http::Response<Vec<u8>>, HandlerError> {
    let target = query_param(uri.query(), "url").unwrap_or_default();
    if target.is_empty() {
        return Ok(text_response(400, "missing url"));
    }
    if !is_allowed_proxy_target(&target) {
        return Ok(text_response(400, "bad url"));
    }
    let client = http_client();
    let mut resp = client
        .get(&target)
        .header("User-Agent", IMG_UA)
        .header("Referer", IMG_REFERER)
        .send()
        .await?;
    // 渲染层为了绕开 CSP 已把 http 封面升级成 https(见 renderer/lib/imageUrl);
    // 个别图床没有 https,主进程不受 CSP 约束,这里用原始 http 地址兜底再试一次。
    if !resp.status().is_success() && target.starts_with("https://") {
        let fallback = format!("http://{}", &target["https://".len()..]);
        if is_allowed_proxy_target(&fallback) {
            resp = client
                .get(&fallback)
                .header("User-Agent", IMG_UA)
                .header("Referer", IMG_REFERER)
                .send()
                .await?;
        }
    }
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| "image/jpeg".to_string());
    let body = resp.bytes().await?;
    Ok(build_response(
        status.as_u16(),
        cors_headers(vec![
            ("Content-Type", content_type),
            ("Cache-Control", "public, max-age=86400".to_string()),
        ]),
        body.to_vec(),
    )?)
}

/// 远程流代理:bmedia://proxy/?url=&referer=(对应 audio.ts proxy 分支)。
async fn handle_proxy(
    request: &http::Request<Vec<u8>>,
    uri: &Uri,
) -> Result<http::Response<Vec<u8>>, HandlerError> {
    let target = query_param(uri.query(), "url").unwrap_or_default();
    let referer = query_param(uri.query(), "referer").unwrap_or_default();
    if target.is_empty() {
        return Ok(text_response(400, "missing url"));
    }
    if !is_allowed_proxy_target(&target) {
        return Ok(text_response(400, "bad url"));
    }
    let mut upstream = http_client().get(&target).header("User-Agent", PROXY_UA);
    if !referer.is_empty() {
        upstream = upstream.header("Referer", referer);
    }
    // 转发渲染层的 Range(音频 seek 必须透传到上游)
    if let Some(range) = request
        .headers()
        .get("range")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
    {
        upstream = upstream.header("Range", range);
    }
    let resp = upstream.send().await?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let accept_ranges = resp
        .headers()
        .get("accept-ranges")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| "bytes".to_string());
    let content_range = resp
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let content_length = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp.bytes().await?;
    let mut extra = vec![("Content-Type", content_type), ("Accept-Ranges", accept_ranges)];
    if let Some(v) = content_range {
        extra.push(("Content-Range", v));
    }
    if let Some(v) = content_length {
        extra.push(("Content-Length", v));
    }
    Ok(build_response(status.as_u16(), cors_headers(extra), body.to_vec())?)
}

/// 本地缓存文件:bmedia://local/?path=…(对应 audio.ts serveLocalFile)。
async fn handle_local(
    request: &http::Request<Vec<u8>>,
    uri: &Uri,
) -> Result<http::Response<Vec<u8>>, HandlerError> {
    let path_param = query_param(uri.query(), "path").unwrap_or_default();
    let range = request
        .headers()
        .get("range")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    serve_local_file(&path_param, range.as_deref()).await
}

/// 本地文件读取结果(spawn_blocking 的产物)。
struct LocalFileOutcome {
    total: u64,
    mime: String,
    data: Vec<u8>,
    /// Some((start, end)) 表示按 Range 请求解析后的分片(对应 TS 的 206 分支)
    range_solved: Option<(u64, u64)>,
}

/// 对应 audio.ts serveLocalFile(流式读取改为一次性缓冲)。
async fn serve_local_file(
    p: &str,
    range: Option<&str>,
) -> Result<http::Response<Vec<u8>>, HandlerError> {
    // 白名单先于存在性检查:不放行的路径连是否存在都不外泄
    if !cache::is_local_allowed(p) {
        return Ok(text_response(403, "forbidden"));
    }
    let raw_path = p.to_string();
    let range = range.map(str::to_owned);
    // std::fs 阻塞操作挪进 blocking 线程池(tokio 未启用 fs feature)
    let outcome = tokio::task::spawn_blocking(move || read_local_file(&raw_path, range.as_deref()))
        .await
        .map_err(|e| HandlerError::Join(e.to_string()))??;
    match outcome {
        None => Ok(text_response(404, "not found")),
        Some(found) => {
            let base = cors_headers(vec![
                ("Content-Type", found.mime),
                ("Accept-Ranges", "bytes".to_string()),
                ("Cache-Control", "no-cache".to_string()),
            ]);
            match found.range_solved {
                Some((start, end)) => {
                    let mut headers = base;
                    headers.push(("Content-Range", format!("bytes {start}-{end}/{}", found.total)));
                    // Content-Length 用真实缓冲长度:常态等于 end - start + 1;
                    // 仅在 stat 与读取之间文件被改写的竞态下可能与 stat 值不同
                    headers.push(("Content-Length", found.data.len().to_string()));
                    Ok(build_response(206, headers, found.data)?)
                }
                None => {
                    let mut headers = base;
                    headers.push(("Content-Length", found.data.len().to_string()));
                    Ok(build_response(200, headers, found.data)?)
                }
            }
        }
    }
}

/// 存在性检查 + stat + 读文件(阻塞侧)。
/// 返回 None 表示文件不存在(对应 TS existsSync → 404)。
fn read_local_file(p: &str, range: Option<&str>) -> std::io::Result<Option<LocalFileOutcome>> {
    let path = std::path::Path::new(p);
    if !path.exists() {
        return Ok(None);
    }
    let total = std::fs::metadata(path)?.len();
    let mime = mime_for_path(p);
    match range {
        Some(r) => {
            let (start, end) = parse_range(r, total);
            let data = read_file_slice(path, start, end)?;
            Ok(Some(LocalFileOutcome {
                total,
                mime,
                data,
                range_solved: Some((start, end)),
            }))
        }
        None => {
            let data = std::fs::read(path)?;
            Ok(Some(LocalFileOutcome {
                total,
                mime,
                data,
                range_solved: None,
            }))
        }
    }
}

/// `range.match(/bytes=(\d*)-(\d*)/)` 的手工等价:非锚定,扫描整个值,
/// 找到第一处 `bytes=` 后紧跟「数字* '-' 数字*」的位置;返回 (m[1], m[2])(可能为空串)。
fn match_range_header(value: &str) -> Option<(&str, &str)> {
    let mut search_from = 0usize;
    while let Some(pos) = value[search_from..].find("bytes=") {
        let after = search_from + pos + "bytes=".len();
        let rest = &value[after..];
        let d1_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (d1, tail) = rest.split_at(d1_end);
        if let Some(after_dash) = tail.strip_prefix('-') {
            let d2_end = after_dash
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after_dash.len());
            return Some((d1, &after_dash[..d2_end]));
        }
        // 该处不构成匹配:从这个 bytes= 之后继续找(等价正则的逐位扫描)
        search_from = after;
    }
    None
}

fn parse_u64_clamped(s: &str) -> u64 {
    // parseInt 对超长数字串得到 float(不可能是 NaN,因为这里全是数字);
    // 用 u64 饱和解析等价:溢出 → u64::MAX,随后必然被 total 截断或 start>end 归零
    s.parse::<u64>().unwrap_or(u64::MAX)
}

/// Range 头解析(对应 audio.ts serveLocalFile 内的 range 分支,逐行保真):
/// - `bytes=-N` 后缀范围:取末尾 N 字节
/// - 起止超界截断;start > end 时 start 归零(整段回 0,状态仍是 206)
/// - 完全不匹配时也按全量返回(状态仍是 206)
/// 返回 (start, end) 闭区间;total 为文件大小。
fn parse_range(range: &str, total: u64) -> (u64, u64) {
    let mut start: u64 = 0;
    let mut end: u64 = total.saturating_sub(1);
    if let Some((m1, m2)) = match_range_header(range) {
        if m1.is_empty() && !m2.is_empty() {
            // suffix range(bytes=-N):取末尾 N 字节,而不是开头
            let n = parse_u64_clamped(m2).min(total);
            start = total.saturating_sub(n);
        } else {
            if !m1.is_empty() {
                start = parse_u64_clamped(m1);
            }
            if !m2.is_empty() {
                end = parse_u64_clamped(m2);
            }
            // isNaN 不可能(纯数字);end >= total 截断到末尾
            if end >= total {
                end = total.saturating_sub(1);
            }
            if start > end {
                start = 0;
            }
        }
    }
    (start, end)
}

/// 读取 [start, end] 闭区间字节;start > end 时返回空(对应 suffix bytes=-0 的空响应)。
fn read_file_slice(path: &std::path::Path, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    if start > end {
        return Ok(Vec::new());
    }
    let len = end - start + 1;
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    file.take(len).read_to_end(&mut buf)?;
    Ok(buf)
}

/// 按扩展名取 MIME(对应 audio.ts serveLocalFile 的 ext 三元链)。
/// 无点时 TS 取整段路径(仍无匹配)→ 统一 application/octet-stream。
fn mime_for_path(p: &str) -> String {
    let ext = match p.rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => p.to_ascii_lowercase(),
    };
    let mime = match ext.as_str() {
        "m4s" | "m4a" | "mp4" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    };
    mime.to_string()
}

/// 封面代理 URL 包装(对应 audio.ts coverProxyUrl):
/// 已是 bmedia:// 或 data: 的原样返回;空值 → None;其余包成 bmedia://img/?url=…
pub fn cover_proxy_url(cover: Option<&str>) -> Option<String> {
    let cover = cover?;
    if cover.is_empty() {
        return None;
    }
    if cover.starts_with("bmedia://") || cover.starts_with("data:") {
        return Some(cover.to_string());
    }
    Some(format!(
        "bmedia://img/?url={}",
        percent_encode_component(cover)
    ))
}

// ================= 单元测试 =================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{test_lock, unique_temp_dir};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn make_request(uri: &str, range: Option<&str>) -> http::Request<Vec<u8>> {
        let mut builder = http::Request::builder().uri(uri);
        if let Some(range) = range {
            builder = builder.header("range", range);
        }
        builder.body(Vec::new()).unwrap()
    }

    fn header<'a>(headers: &'a http::HeaderMap, name: &str) -> &'a str {
        headers.get(name).expect("header present").to_str().unwrap()
    }

    // ---------- 路由派发 ----------

    #[test]
    fn request_route_dispatch() {
        // Electron 形态:host 即路由名
        let img_electron: Uri = "bmedia://img/?url=x".parse().unwrap();
        assert_eq!(route_from_request_uri(&img_electron), Some(Route::Img));
        let local_electron: Uri = "bmedia://local/?path=x".parse().unwrap();
        assert_eq!(route_from_request_uri(&local_electron), Some(Route::Local));
        // Tauri/WebView2 形态:localhost + 路径首段
        let img_tauri: Uri = "bmedia://localhost/img/?url=x".parse().unwrap();
        assert_eq!(route_from_request_uri(&img_tauri), Some(Route::Img));
        let local_tauri: Uri = "bmedia://localhost/local/?path=x".parse().unwrap();
        assert_eq!(route_from_request_uri(&local_tauri), Some(Route::Local));
        let proxy_tauri: Uri = "bmedia://localhost/proxy/?url=x&referer=y".parse().unwrap();
        assert_eq!(route_from_request_uri(&proxy_tauri), Some(Route::Proxy));
        // wry 未还原时的 Windows 改写形态
        let win_workaround: Uri = "http://bmedia.localhost/local/?path=C%3A%5Cx".parse().unwrap();
        assert_eq!(route_from_request_uri(&win_workaround), Some(Route::Local));
        // 未知路由
        let root: Uri = "bmedia://localhost/?x=1".parse().unwrap();
        assert_eq!(route_from_request_uri(&root), None);
        let assets: Uri = "bmedia://localhost/assets/app.js".parse().unwrap();
        assert_eq!(route_from_request_uri(&assets), None);
        let other_host: Uri = "bmedia://whatever/x".parse().unwrap();
        assert_eq!(route_from_request_uri(&other_host), None);
    }

    // ---------- 编解码 ----------

    #[test]
    fn percent_decoding_matches_urlsearchparams() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("a+b"), "a b"); // URLSearchParams 的 + → 空格
        assert_eq!(percent_decode("%2B"), "+");
        assert_eq!(percent_decode("C%3A%5CUsers%5C%E9%9F%B3%E4%B9%90"), "C:\\Users\\音乐");
        assert_eq!(percent_decode("100%"), "100%"); // 非法序列原样保留
        assert_eq!(percent_decode("%2"), "%2");
        assert_eq!(percent_decode("plain"), "plain");
    }

    #[test]
    fn percent_encoding_matches_encodeuricomponent() {
        assert_eq!(percent_encode_component("a b"), "a%20b");
        assert_eq!(percent_encode_component("a+b"), "a%2Bb");
        assert_eq!(percent_encode_component("C:\\x"), "C%3A%5Cx");
        assert_eq!(percent_encode_component("a.b-c~d_e"), "a.b-c~d_e");
        assert_eq!(percent_encode_component("!*'()"), "!*'()");
        assert_eq!(percent_encode_component("音"), "%E9%9F%B3");
    }

    #[test]
    fn cover_proxy_url_wrapping() {
        assert_eq!(cover_proxy_url(None), None);
        assert_eq!(cover_proxy_url(Some("")), None);
        assert_eq!(
            cover_proxy_url(Some("bmedia://img/?url=x")),
            Some("bmedia://img/?url=x".to_string())
        );
        assert_eq!(
            cover_proxy_url(Some("data:image/png;base64,AAA=")),
            Some("data:image/png;base64,AAA=".to_string())
        );
        assert_eq!(
            cover_proxy_url(Some("https://i0.hdslb.com/a b.png?x=1&y=2")),
            Some(
                "bmedia://img/?url=https%3A%2F%2Fi0.hdslb.com%2Fa%20b.png%3Fx%3D1%26y%3D2"
                    .to_string()
            )
        );
    }

    // ---------- 代理目标白名单 ----------

    #[test]
    fn proxy_target_whitelist() {
        for allowed in [
            "https://i0.hdslb.com/x.jpg",
            "https://BILIVIDEO.COM/video.m4s", // host 大小写
            "https://bilivideo.com/",          // 恰为后缀本身
            "http://upos-sz-mirrorakam.akamaized.net/1.m4s",
            "https://biliapi.net/x",
            "https://p1.music.126.net/a.jpg",
            "https://music.126.net/a.mp3",
            "https://dl.stream.qqmusic.qq.com/M800xxx.mp3?guid=x",
            "https://imge.kugou.com/a.png",
            "https://lode.kgimg.com/a.png",
            "https://otherlink.kglink.cn/a",
            "https://v3-114.365yg.com/img",
            "https://www.douyinvod.com/x",
            "https://p3-sign.douyinpic.com/x",
            "https://p1-boke.byteimg.com/x",
            "https://zjcdn.com/x",
        ] {
            assert!(is_allowed_proxy_target(allowed), "should allow: {allowed}");
        }
        for denied in [
            "",                                 // 空
            "not a url",
            "file:///C:/secret.m4s",            // 本地协议拦截
            "ftp://hdslb.com/x",
            "https://www.bilibili.com/x",       // bilibili.com 不在 CDN 白名单
            "https://example.com/x",
            "https://fakehdslb.com/x",          // 拼接后缀
            "https://hdslb.com.evil.com/x",     // 后缀在后半段
            "https://music.163.com/x",          // 163.com 不在白名单(音频在 126.net)
            "https://i0.hdslb.com.attacker.io/x",
        ] {
            assert!(!is_allowed_proxy_target(denied), "should deny: {denied}");
        }
    }

    // ---------- MIME ----------

    #[test]
    fn mime_mapping() {
        assert_eq!(mime_for_path("/x/BV1.m4s"), "audio/mp4");
        assert_eq!(mime_for_path("/x/BV1.m4a"), "audio/mp4");
        assert_eq!(mime_for_path("/x/BV1.mp4"), "audio/mp4");
        assert_eq!(mime_for_path("/x/a.mp3"), "audio/mpeg");
        assert_eq!(mime_for_path("/x/a.flac"), "audio/flac");
        assert_eq!(mime_for_path("/x/a.jpg"), "image/jpeg");
        assert_eq!(mime_for_path("/x/a.jpeg"), "image/jpeg");
        assert_eq!(mime_for_path("/x/a.png"), "image/png");
        assert_eq!(mime_for_path("/x/a.webp"), "image/webp");
        assert_eq!(mime_for_path("/x/a.gif"), "image/gif");
        assert_eq!(mime_for_path("/x/a.bmp"), "image/bmp");
        assert_eq!(mime_for_path("/x/a.txt"), "application/octet-stream");
        assert_eq!(mime_for_path("noext"), "application/octet-stream");
        assert_eq!(mime_for_path("C:\\a.b\\song.M4A"), "audio/mp4"); // 大小写
        assert_eq!(mime_for_path("dir.v2/file"), "application/octet-stream");
    }

    // ---------- Range 解析(TS 逐行保真) ----------

    #[test]
    fn range_parsing_matches_ts_quirks() {
        let total = 256u64;
        assert_eq!(parse_range("bytes=0-3", total), (0, 3));
        assert_eq!(parse_range("bytes=10-", total), (10, 255));
        assert_eq!(parse_range("bytes=250-999", total), (250, 255)); // end 超界截断
        // suffix range(bytes=-N):取末尾 N 字节
        assert_eq!(parse_range("bytes=-3", total), (253, 255));
        assert_eq!(parse_range("bytes=-256", total), (0, 255));
        assert_eq!(parse_range("bytes=-9999", total), (0, 255)); // N 超长 → 全量
        // suffix bytes=-0 的 TS 原始行为:start=total,不归零(Content-Range start > end)
        assert_eq!(parse_range("bytes=-0", total), (256, 255));
        assert_eq!(parse_range("bytes=-", total), (0, 255));
        // start 超界 → start > end → start 归零(仍是 206 全量,TS 原始行为)
        assert_eq!(parse_range("bytes=1000-2000", total), (0, 255));
        // start 溢出 + end=0:end(0) 有效,start 归零 → bytes 0-0(TS 原始行为)
        assert_eq!(parse_range("bytes=99999999999999999999-0", total), (0, 0));
        assert_eq!(parse_range("bytes=-99999999999999999999", total), (0, 255));
        // start > end → start 归零(end 保持不变,返回前 3 字节,TS 原始行为)
        assert_eq!(parse_range("bytes=5-2", total), (0, 2));
        // 正则不匹配 → 全量 206
        assert_eq!(parse_range("bytes=abc", total), (0, 255));
        assert_eq!(parse_range("bytes=", total), (0, 255));
        assert_eq!(parse_range("bytes=abc-5", total), (0, 255));
        assert_eq!(parse_range("unit=1-2", total), (0, 255));
        assert_eq!(parse_range("", total), (0, 255));
        // m[2] 非数字 → end 保持 total-1
        assert_eq!(parse_range("bytes=5-abc", total), (5, 255));
        // 空文件(病态,不 panic)
        assert_eq!(parse_range("bytes=0-0", 0), (0, 0));
    }

    #[test]
    fn match_range_header_anchors_like_regex() {
        assert_eq!(match_range_header("bytes=1-2"), Some(("1", "2")));
        assert_eq!(match_range_header("bytes=-5"), Some(("", "5")));
        assert_eq!(match_range_header("x-bytes=1-2"), Some(("1", "2"))); // 非锚定:跳过 x-
        assert_eq!(match_range_header("bytesx=1-2 bytes=0-3"), Some(("0", "3"))); // 非锚定扫描
        assert_eq!(match_range_header("bytes=bytes=1-2"), Some(("1", "2"))); // 首处不构成匹配,继续扫描
    }

    // ---------- 本地路径白名单(含库 LOCAL 歌曲的 hook 规则) ----------

    #[test]
    fn local_path_whitelist_rules() {
        let _guard = test_lock();
        let app_data = unique_temp_dir("whitelist");
        let cache_root = cache::init(app_data.clone()).unwrap();

        // 1) 播放缓存目录子树放行(含目录本身;文件无需真实存在)
        assert!(cache::is_local_allowed(cache_root.join("BV1xx.m4s")));
        assert!(cache::is_local_allowed(cache_root.join("sub").join("a.flac")));
        assert!(cache::is_local_allowed(&cache_root));
        // 兄弟目录拒绝(cache/audio2 冒充 cache/audio)
        assert!(!cache::is_local_allowed(app_data.join("cache").join("audio2").join("x.m4s")));
        assert!(!cache::is_local_allowed(app_data.join("other.m4s")));
        // 目录穿越逃出缓存目录 → 拒绝
        assert!(!cache::is_local_allowed(cache_root.join("..").join("escape.m4s")));

        // 2) 运行时登记(prepareAudio 播放过的本地歌曲)
        let song = app_data.join("music").join("song.flac");
        assert!(!cache::is_local_allowed(&song));
        cache::register_local_path(&song);
        assert!(cache::is_local_allowed(&song));
        // 正反斜杠归一后等价(Windows)
        #[cfg(windows)]
        {
            let forward = PathBuf::from(song.to_string_lossy().replace('\\', "/"));
            assert!(cache::is_local_allowed(forward));
        }

        // 3) hook:库中登记的 LOCAL 歌曲 / 下载目录(由 prepare 阶段安装)
        let downloads = app_data.join("downloads");
        let dl_song = downloads.join("x.mp3");
        cache::set_local_allow_hook(Some(Arc::new(move |p: &std::path::Path| {
            p.starts_with(&downloads)
        })));
        assert!(cache::is_local_allowed(&dl_song));
        assert!(!cache::is_local_allowed(app_data.join("random.mp3")));
        // 移除 hook 后不再放行
        cache::set_local_allow_hook(None);
        assert!(!cache::is_local_allowed(&dl_song));

        let _ = std::fs::remove_dir_all(&app_data);
    }

    // ---------- 端到端(不走网络的路由) ----------

    #[tokio::test]
    async fn local_file_serving_with_ranges() {
        let _guard = test_lock();
        let app_data = unique_temp_dir("serve");
        let cache_root = cache::init(app_data.clone()).unwrap();
        let file_path = cache_root.join("BV1test.m4s");
        let content: Vec<u8> = (0..=255u8).collect();
        std::fs::write(&file_path, &content).unwrap();

        // Tauri/WebView2 请求形态
        let uri = format!(
            "bmedia://localhost/local/?path={}",
            percent_encode_component(&file_path.to_string_lossy())
        );

        // 200 全量
        let resp = handle_bmedia(make_request(&uri, None)).await;
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.body(), &content);
        assert_eq!(header(resp.headers(), "Content-Length"), "256");
        assert_eq!(header(resp.headers(), "Content-Type"), "audio/mp4");
        assert_eq!(header(resp.headers(), "Accept-Ranges"), "bytes");
        assert_eq!(header(resp.headers(), "Cache-Control"), "no-cache");
        assert_eq!(header(resp.headers(), "Access-Control-Allow-Origin"), "*");
        assert_eq!(
            header(resp.headers(), "Access-Control-Expose-Headers"),
            "Content-Range, Content-Length, Accept-Ranges"
        );

        // 206 中段
        let resp = handle_bmedia(make_request(&uri, Some("bytes=2-4"))).await;
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &content[2..=4]);
        assert_eq!(header(resp.headers(), "Content-Range"), "bytes 2-4/256");
        assert_eq!(header(resp.headers(), "Content-Length"), "3");

        // 206 开头到中段
        let resp = handle_bmedia(make_request(&uri, Some("bytes=0-9"))).await;
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &content[..10]);
        assert_eq!(header(resp.headers(), "Content-Range"), "bytes 0-9/256");

        // 206 后缀范围 bytes=-3
        let resp = handle_bmedia(make_request(&uri, Some("bytes=-3"))).await;
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &content[253..]);
        assert_eq!(header(resp.headers(), "Content-Range"), "bytes 253-255/256");
        assert_eq!(header(resp.headers(), "Content-Length"), "3");

        // 206 后缀超长 → 全量
        let resp = handle_bmedia(make_request(&uri, Some("bytes=-9999"))).await;
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &content);
        assert_eq!(header(resp.headers(), "Content-Range"), "bytes 0-255/256");

        // 206 start 超界 → start 归零(TS 原始行为)
        let resp = handle_bmedia(make_request(&uri, Some("bytes=1000-2000"))).await;
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &content);
        assert_eq!(header(resp.headers(), "Content-Range"), "bytes 0-255/256");

        // 非法 Range → 全量 206(TS 原始行为)
        let resp = handle_bmedia(make_request(&uri, Some("bytes=abc"))).await;
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &content);

        // Electron 请求形态(host 即路由名)同样可用
        let uri_electron = format!(
            "bmedia://local/?path={}",
            percent_encode_component(&file_path.to_string_lossy())
        );
        let resp = handle_bmedia(make_request(&uri_electron, Some("bytes=2-4"))).await;
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &content[2..=4]);

        // 未登记且不在白名单 → 403 forbidden
        let secret = app_data.join("secret.m4s");
        std::fs::write(&secret, b"top").unwrap();
        let uri_secret = format!(
            "bmedia://local/?path={}",
            percent_encode_component(&secret.to_string_lossy())
        );
        let resp = handle_bmedia(make_request(&uri_secret, None)).await;
        assert_eq!(resp.status(), 403);
        assert_eq!(resp.body(), b"forbidden");

        // 登记过但文件不存在 → 404 not found
        let ghost = app_data.join("ghost.m4s");
        cache::register_local_path(&ghost);
        let uri_ghost = format!(
            "bmedia://local/?path={}",
            percent_encode_component(&ghost.to_string_lossy())
        );
        let resp = handle_bmedia(make_request(&uri_ghost, None)).await;
        assert_eq!(resp.status(), 404);
        assert_eq!(resp.body(), b"not found");

        // 未知路由 → 404
        let resp = handle_bmedia(make_request("bmedia://localhost/whatever/?x=1", None)).await;
        assert_eq!(resp.status(), 404);
        let resp = handle_bmedia(make_request("bmedia://whatever/?x=1", None)).await;
        assert_eq!(resp.status(), 404);

        let _ = std::fs::remove_dir_all(&app_data);
    }

    #[tokio::test]
    async fn img_and_proxy_param_validation() {
        let _guard = test_lock();
        // img 缺 url → 400
        let resp = handle_bmedia(make_request("bmedia://img/", None)).await;
        assert_eq!(resp.status(), 400);
        assert_eq!(resp.body(), b"missing url");
        // img 坏 url(非白名单 host)→ 400
        let bad = format!(
            "bmedia://img/?url={}",
            percent_encode_component("https://evil.example.com/x.png")
        );
        let resp = handle_bmedia(make_request(&bad, None)).await;
        assert_eq!(resp.status(), 400);
        assert_eq!(resp.body(), b"bad url");
        // img 本地协议拦截
        let file_url = format!(
            "bmedia://img/?url={}",
            percent_encode_component("file:///C:/secret.png")
        );
        let resp = handle_bmedia(make_request(&file_url, None)).await;
        assert_eq!(resp.status(), 400);
        assert_eq!(resp.body(), b"bad url");

        // proxy 缺 url → 400
        let resp = handle_bmedia(make_request("bmedia://proxy/", None)).await;
        assert_eq!(resp.status(), 400);
        assert_eq!(resp.body(), b"missing url");
        // proxy 坏 url → 400
        let bad = format!(
            "bmedia://proxy/?url={}&referer={}",
            percent_encode_component("https://evil.example.com/a.m4s"),
            percent_encode_component("https://www.bilibili.com/")
        );
        let resp = handle_bmedia(make_request(&bad, None)).await;
        assert_eq!(resp.status(), 400);
        assert_eq!(resp.body(), b"bad url");
    }
}
